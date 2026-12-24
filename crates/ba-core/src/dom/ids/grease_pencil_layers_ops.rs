use super::transfer::clone_layer_drawings;
use super::*;
use crate::dom::render::grease_pencil::record_transform;
use glam::{Mat4, Vec3};
use std::collections::{BTreeMap, BTreeSet, HashMap};

fn layer_matrix(v: Value<'_>) -> Mat4 {
    record_transform(v, "translation", "rotation", "scale")
}
fn drawing_table(v: Value<'_>) -> Vec<u64> {
    v.pointers("drawing_array")
        .take(v.int("drawing_array_size").clamp(0, gp::MAX_RECORDS as i64) as usize)
        .collect()
}
fn store_table(e: &mut Edit<'_>, id: Key, table: &[u64]) -> Result<()> {
    let ptr = address_array(e, id.owner, table)?;
    e.ptr(id, "drawing_array", ptr)?;
    e.int(id, "drawing_array_size", table.len() as i64)
}

/// Selected frames plus the held drawing at the scene frame. A shared drawing is only
/// processed once: editing an instance changes the other keys that reference it too.
impl NativeEngine {
    pub fn gp_layer_editable(&self, layer: Handle) -> Result<bool> {
        let mut node = Some(self.value(layer)?);
        for _ in 0..4096 {
            let Some(n) = node else { return Ok(true) };
            if n.int("base.flag") & 3 != 0 {
                return Ok(false);
            }
            node = n.follow("base.parent");
        }
        Err(ShimError::range("Grease Pencil layer group nesting budget"))
    }

    pub(super) fn gp_editable_layer_frames(
        &self,
        layer: Handle,
        frame: i32,
    ) -> Result<Vec<(i32, i32, Handle)>> {
        let scene = self.value(self.active_scene()?)?;
        let source = self.value(layer)?;
        let active = gp::frame_at(source, frame);
        let multi = scene
            .follow("toolsettings")
            .is_some_and(|t| t.int("gpencil_flags") & 1 != 0);
        let mut seen = HashSet::new();
        let mut out = Vec::new();
        let selected = gp::frames(source)
            .filter(|f| multi && f.flag & 1 != 0 && f.index >= 0)
            .map(|f| (f, f.number));
        for (f, output) in selected.chain(active.map(|f| (f, frame))) {
            if seen.insert(f.index)
                && let Some(d) = self.gp_frame_drawing(layer, f.number)?
            {
                out.push((f.number, output, d));
            }
        }
        Ok(out)
    }

    pub fn gp_duplicate_to_objects(
        &mut self,
        source: Handle,
        objects: &[Handle],
        only_active: bool,
        active_frame: bool,
    ) -> Result<()> {
        let layers = if only_active {
            self.gp_active_node(source, false)?.into_iter().collect()
        } else {
            self.gp_nodes(source, None, gp::LAYER)?
        };
        let frame = self.frame();
        let mut seen = HashSet::new();
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                for &ob in objects {
                    if e.value(ob)?.int("type") != 30 {
                        continue;
                    }
                    let Some(dest) = e.ptr(ob, "data")? else {
                        continue;
                    };
                    if dest == source || !seen.insert(dest) {
                        continue;
                    }
                    for &layer in &layers {
                        let name = e.value(layer)?.string("base.name").to_owned();
                        let target = e.gp_add_node(dest, &name, false, None, false)?;
                        e.edit(|edit| {
                            let src = edit.value(source.key)?;
                            let v = edit.value(layer.key)?;
                            let mut keys = gp::frames(v)
                                .filter(|f| f.index >= 0 && (!active_frame || f.number == frame))
                                .collect::<Vec<_>>();
                            for field in ["translation", "rotation", "scale"] {
                                edit.floats(target.key, field, &v.floats::<3>(field))?;
                            }
                            edit.floats(target.key, "opacity", &[v.float("opacity")])?;
                            edit.floats(target.key, "base.color", &v.floats::<3>("base.color"))?;
                            edit.floats(target.key, "parentinv", &v.floats::<16>("parentinv"))?;
                            for field in ["base.flag", "blend_mode", "active_mask_index"] {
                                edit.int(target.key, field, v.int(field))?;
                            }
                            edit.ptr(target.key, "parent", v.ptr("parent"))?;
                            for field in ["parsubstr", "viewlayername"] {
                                if v.ptr(field) != 0 {
                                    let text = cname(edit, dest.old(), v.string(field))?;
                                    edit.ptr(target.key, field, text)?;
                                }
                            }
                            let mut table = drawing_table(edit.value(dest.key)?);
                            let use_indices = keys
                                .iter()
                                .filter_map(|f| (f.index >= 0).then_some(f.index))
                                .collect::<BTreeSet<_>>();
                            let mapped = clone_layer_drawings(
                                edit,
                                src,
                                dest.key,
                                &[],
                                Mat4::IDENTITY,
                                &use_indices,
                                &mut table,
                            )?;
                            for f in &mut keys {
                                f.index = mapped[&f.index];
                                f.kind = 0;
                            }
                            write_frames(edit, target.key, &keys)?;
                            let mut masks = Vec::new();
                            for mask in v.list("masks").take(gp::MAX_RECORDS) {
                                let key = edit.add(dest.old(), gp::MASK, 1)?;
                                let text = cname(edit, dest.old(), mask.string("layer_name"))?;
                                edit.ptr(key, "layer_name", text)?;
                                edit.int(key, "flag", mask.int("flag"))?;
                                masks.push(key.old);
                            }
                            list(edit, target.key, "masks", "", &masks)?;
                            let (src_i, _) = layer_slot(src, layer.old())?;
                            let (dst_i, dst_len) = layer_slot(edit.value(dest.key)?, target.old())?;
                            copy_layer_attrs(edit, src, src_i, dest.key, dst_i, dst_len)?;
                            store_table(edit, dest.key, &table)
                        })?;
                    }
                }
                Ok(())
            })
        })
    }

    pub fn gp_merge_layers(&mut self, id: Handle, mode: &str) -> Result<bool> {
        let all = self.gp_nodes(id, None, gp::LAYER)?;
        let (sources, groups, name) = match mode {
            "ACTIVE" => {
                let Some(active) = self.gp_active_node(id, false)? else {
                    return Ok(false);
                };
                let v = self.value(active)?;
                let Some(prev) = v.follow("base.prev").filter(|p| p.ty() == gp::LAYER) else {
                    return Ok(false);
                };
                (
                    vec![self.gp_owned(id, prev.old())?, active],
                    Vec::new(),
                    None,
                )
            }
            "GROUP" => {
                let Some(group) = self.gp_active_node(id, true)? else {
                    return Ok(false);
                };
                let v = self.value(group)?;
                let nodes = gp::nodes(v);
                let src = nodes
                    .iter()
                    .filter(|v| v.ty() == gp::LAYER)
                    .map(|v| self.gp_owned(id, v.old()))
                    .collect::<Result<Vec<_>>>()?;
                let mut groups = nodes
                    .iter()
                    .filter(|v| v.ty() == gp::GROUP)
                    .map(|v| self.gp_owned(id, v.old()))
                    .collect::<Result<Vec<_>>>()?;
                groups.reverse();
                groups.push(group);
                (src, groups, Some(v.string("base.name").to_owned()))
            }
            "ALL" => {
                let mut groups = self.gp_nodes(id, None, gp::GROUP)?;
                groups.reverse();
                (all, groups, Some("Layer".to_owned()))
            }
            _ => return Err(ShimError::value("unknown layer merge mode")),
        };
        let Some(&dst) = sources.first() else {
            return Ok(false);
        };
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                for &group in &groups {
                    e.gp_remove_node(group, true)?;
                }
                if let Some(name) = &name {
                    e.gp_set(dst, "name", &json!(name))?;
                }
                if sources.len() > 1 {
                    e.edit(|edit| {
                        let data = edit.value(id.key)?;
                        let layers = sources
                            .iter()
                            .map(|h| edit.value(h.key))
                            .collect::<Result<Vec<_>>>()?;
                        let inverse = layer_matrix(layers[0]).inverse();
                        if !inverse.is_finite() {
                            return Err(ShimError::invalid("singular Grease Pencil merge target"));
                        }
                        let transforms = layers
                            .iter()
                            .map(|&v| inverse * layer_matrix(v))
                            .collect::<Vec<_>>();
                        let mut timeline = BTreeMap::<i32, Frame>::new();
                        let mut per_layer = Vec::new();
                        for &layer in &layers {
                            let keys = gp::frames(layer).collect::<Vec<_>>();
                            for f in keys.iter().copied().filter(|f| f.index >= 0) {
                                timeline
                                    .entry(f.number)
                                    .and_modify(|r| r.flag |= 2)
                                    .or_insert(f);
                            }
                            per_layer.push(keys);
                        }
                        let mut table = drawing_table(data);
                        let mut cached = HashMap::<Vec<(usize, i32)>, i32>::new();
                        for (&number, frame) in &mut timeline {
                            let uses = per_layer
                                .iter()
                                .enumerate()
                                .filter_map(|(layer, keys)| {
                                    let i = keys
                                        .partition_point(|f| f.number <= number)
                                        .checked_sub(1)?;
                                    (keys[i].index >= 0).then_some((layer, keys[i].index))
                                })
                                .collect::<Vec<_>>();
                            if let Some(&seen) = cached.get(&uses) {
                                frame.index = seen;
                                continue;
                            }
                            if table.len() >= gp::MAX_RECORDS {
                                return Err(ShimError::range("Grease Pencil merged drawings"));
                            }
                            let new = new_drawing(edit, id.old(), None)?;
                            let mut chunks = Vec::new();
                            for &(li, index) in &uses {
                                let d = gp::drawing_at(data, index)
                                    .filter(|v| v.ty() == gp::DRAWING)
                                    .ok_or_else(|| {
                                        ShimError::unsupported("layer merge drawing reference")
                                    })?;
                                chunks.push((
                                    d,
                                    if uses.len() == 1 {
                                        Mat4::IDENTITY
                                    } else {
                                        transforms[li]
                                    },
                                ));
                            }
                            combine(edit, new, &chunks)?;
                            frame.index = table.len() as i32;
                            cached.insert(uses, frame.index);
                            table.push(new.old);
                        }
                        write_frames(edit, dst.key, &timeline.into_values().collect::<Vec<_>>())?;
                        store_table(edit, id.key, &table)?;
                        mix_layer_attrs(edit, data, id.key, &sources)
                    })?;
                    for &src in &sources[1..] {
                        e.gp_remove_node(src, false)?;
                    }
                }
                e.gp_set_active(id, Some(dst))?;
                Ok(true)
            })
        })
    }
}

fn layer_slot(id: Value<'_>, old: u64) -> Result<(usize, usize)> {
    let order = layer_order(root(id)?);
    Ok((
        order
            .iter()
            .position(|&v| v == old)
            .ok_or_else(|| ShimError::missing("Grease Pencil layer index"))?,
        order.len(),
    ))
}
fn copy_layer_attrs(
    e: &mut Edit<'_>,
    source: Value<'_>,
    src: usize,
    dest: Key,
    dst: usize,
    len: usize,
) -> Result<()> {
    let t = e.value(dest)?;
    for a in gp::attributes(source, gp::LAYER_ATTRIBUTES).filter(|a| a.domain == 6) {
        let bytes = a
            .element(src)
            .ok_or_else(|| ShimError::range("source layer attribute element"))?;
        let width = bytes.len();
        let current = gp::attr(t, gp::LAYER_ATTRIBUTES, a.name);
        if current.is_some_and(|b| b.kind != a.kind) {
            continue;
        }
        let mut out = Vec::with_capacity(len * width);
        for i in 0..len {
            if i == dst {
                out.extend_from_slice(bytes);
            } else if let Some(value) = current.and_then(|a| a.element(i)) {
                out.extend_from_slice(value);
            } else {
                out.resize(out.len() + width, 0);
            }
        }
        attrs::store(e, dest, gp::LAYER_ATTRIBUTES, a.name, a.kind, 6, len, &out)?;
    }
    Ok(())
}
fn mix_layer_attrs(e: &mut Edit<'_>, v: Value<'_>, key: Key, sources: &[Handle]) -> Result<()> {
    let order = layer_order(root(v)?);
    let slots = sources
        .iter()
        .map(|h| {
            order
                .iter()
                .position(|&o| o == h.old())
                .ok_or_else(|| ShimError::missing("layer merge attribute index"))
        })
        .collect::<Result<Vec<_>>>()?;
    for a in gp::attributes(v, gp::LAYER_ATTRIBUTES).filter(|a| a.domain == 6 && !a.single()) {
        let val = match a.kind.0 {
            5 => json!(
                slots
                    .iter()
                    .map(|&i| a.float::<1>(i).unwrap_or_default()[0])
                    .sum::<f32>()
                    / slots.len() as f32
            ),
            6..=8 | 10 | 13 => {
                let n = a.kind.components();
                let mut values = [0.; 16];
                for &i in &slots {
                    let bytes = a.element(i).ok_or_else(|| {
                        ShimError::range("truncated Grease Pencil layer attribute")
                    })?;
                    for (sum, &b) in values.iter_mut().zip(bytes.as_chunks::<4>().0) {
                        *sum += f32::from_le_bytes(b);
                    }
                }
                json!(
                    values[..n]
                        .iter()
                        .map(|x| x / slots.len() as f32)
                        .collect::<Vec<_>>()
                )
            }
            3 => {
                let s = slots
                    .iter()
                    .map(|&i| i64::from(a.int(i).unwrap_or_default()))
                    .sum::<i64>();
                json!((s as f64 / slots.len() as f64).round() as i64)
            }
            0 => json!(
                slots
                    .iter()
                    .filter(|&&i| a.int(i).unwrap_or(0) != 0)
                    .count()
                    * 2
                    >= slots.len()
            ),
            _ => continue,
        };
        attrs::set(
            e,
            key,
            gp::LAYER_ATTRIBUTES,
            a.name,
            slots[0],
            order.len(),
            &val,
        )?;
    }
    Ok(())
}
fn combine(e: &mut Edit<'_>, out: Key, chunks: &[(Value<'_>, Mat4)]) -> Result<()> {
    let mut offsets = vec![0usize];
    let mut columns = BTreeMap::new();
    let mut counts = Vec::new();
    for &(d, _) in chunks {
        let src = gp::offsets(d).ok_or_else(|| ShimError::range("invalid merged offsets"))?;
        let at = *offsets.last().unwrap();
        let n = *src.last().unwrap();
        if offsets.len() + src.len() - 1 > gp::MAX_RECORDS + 1 || at + n > gp::MAX_POINTS {
            return Err(ShimError::range("Grease Pencil merged geometry budget"));
        }
        offsets.extend(src.iter().skip(1).map(|i| at + i));
        counts.push([n, src.len() - 1]);
        for a in gp::attributes(d, gp::GEOMETRY).filter(|a| matches!(a.domain, 0 | 4)) {
            if let Some(previous) = columns.insert(a.name, (a.kind, a.domain))
                && previous != (a.kind, a.domain)
            {
                return Err(ShimError::value(format!(
                    "conflicting Grease Pencil column {}",
                    a.name
                )));
            }
        }
    }
    write_offsets(e, out, &offsets)?;
    for (name, (kind, domain)) in columns {
        let width = kind
            .size()
            .filter(|&n| n > 0)
            .ok_or_else(|| ShimError::unsupported(format!("merge attribute {name}")))?;
        let col = usize::from(domain == 4);
        let total = if col == 0 {
            *offsets.last().unwrap()
        } else {
            offsets.len() - 1
        };
        let default = attrs::encode(
            kind,
            &match name {
                "radius" => json!(0.01),
                "opacity" => json!(1.),
                _ => attrs::zero(kind),
            },
        )?;
        let mut bytes = Vec::with_capacity(total * width);
        for (&(d, transform), &c) in chunks.iter().zip(&counts) {
            let source = gp::attr(d, gp::GEOMETRY, name);
            for i in 0..c[col] {
                if let Some(a) = source {
                    if transform != Mat4::IDENTITY
                        && matches!(name, "position" | "handle_left" | "handle_right")
                    {
                        let p = a
                            .float(i)
                            .ok_or_else(|| ShimError::range("malformed curve vector"))?;
                        for v in transform.transform_point3(Vec3::from_array(p)).to_array() {
                            bytes.extend_from_slice(&v.to_le_bytes());
                        }
                    } else {
                        bytes.extend_from_slice(
                            a.element(i).ok_or_else(|| {
                                ShimError::range("merged curve attribute element")
                            })?,
                        );
                    }
                } else {
                    bytes.extend_from_slice(&default);
                }
            }
        }
        attrs::store(e, out, gp::GEOMETRY, name, kind, domain, total, &bytes)?;
    }
    let mut names = Vec::new();
    let mut rows = Vec::new();
    if chunks
        .iter()
        .any(|(d, _)| !grease_pencil_weights::names(*d, false).is_empty())
    {
        for (&(d, _), &[n, _]) in chunks.iter().zip(&counts) {
            let groups = grease_pencil_weights::names(d, false);
            let map = groups
                .iter()
                .map(|g| {
                    names.iter().position(|name| name == g).unwrap_or_else(|| {
                        names.push(*g);
                        names.len() - 1
                    })
                })
                .collect::<Vec<_>>();
            rows.extend(
                grease_pencil_weights::read(d, false, n, groups.len())
                    .into_iter()
                    .map(|r| r.into_iter().map(|(i, w)| (map[i], w)).collect::<Vec<_>>()),
            );
        }
        if !names.is_empty() {
            grease_pencil_weights::store(e, out, false, &names, &rows)?;
        }
    }
    Ok(())
}
