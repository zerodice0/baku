use super::*;
use std::collections::HashMap;

fn escaped(s: &str) -> String {
    s.replace('\\', "\\\\").replace('"', "\\\"")
}
fn renamed(path: &str, names: &HashMap<String, String>) -> Option<String> {
    for (old, next) in names {
        for prefix in ["layers", "layer_groups"] {
            let key = format!("{prefix}[\"{}\"]", escaped(old));
            if let Some(rest) = path.strip_prefix(&key) {
                return Some(format!("{prefix}[\"{}\"]{rest}", escaped(next)));
            }
        }
    }
    None
}

// Animation records own a graph of DATA blocks. Do not clone referenced Action IDs,
// driver object IDs, or unrelated allocations in the same datablock.
struct CopyRecords<'a> {
    blocks: HashMap<u64, ba_blend::Block>,
    seen: HashMap<u64, Key>,
    names: &'a HashMap<String, String>,
    owner: u64,
    total: usize,
}
impl<'a> CopyRecords<'a> {
    fn new(
        e: &Edit<'_>,
        source: u64,
        owner: u64,
        names: &'a HashMap<String, String>,
    ) -> Result<Self> {
        let blocks = e.file.blocks();
        let start = blocks
            .iter()
            .position(|b| b.old == source && b.code != *b"DATA")
            .ok_or_else(|| ShimError::missing("animation owner"))?;
        let blocks = blocks[start + 1..]
            .iter()
            .take_while(|b| b.code == *b"DATA")
            .map(|b| (b.old, *b))
            .collect();
        Ok(Self {
            blocks,
            seen: HashMap::new(),
            names,
            owner,
            total: 0,
        })
    }
    fn clone(&mut self, e: &mut Edit<'_>, addr: u64, depth: usize) -> Result<u64> {
        if self.seen.len() >= gp::MAX_RECORDS || depth >= 512 {
            return Err(ShimError::range(
                "Grease Pencil animation data nesting budget",
            ));
        }
        if let Some(k) = self.seen.get(&addr) {
            return Ok(k.old);
        }
        let Some(b) = self.blocks.get(&addr).copied() else {
            return Ok(addr);
        };
        let payload = e.file.payload(&b);
        self.total = self
            .total
            .checked_add(payload.len())
            .filter(|&n| n <= 128 << 20)
            .ok_or_else(|| ShimError::range("Grease Pencil animation data budget"))?;
        if b.sdna == 0 {
            let k = e.raw(self.owner, payload)?;
            self.seen.insert(addr, k);
            return Ok(k.old);
        }
        let dna = e.file.dna();
        let st = dna
            .structure(b.sdna)
            .ok_or_else(|| ShimError::invalid("missing animation DNA"))?;
        let key = e.add(self.owner, &st.name, b.count)?;
        if e.bytes(key)?.len() != payload.len() {
            return Err(ShimError::invalid("truncated animation record"));
        }
        e.bytes_mut(key)?.copy_from_slice(payload);
        self.seen.insert(addr, key);
        let value = e
            .file
            .get(addr)
            .ok_or_else(|| ShimError::missing("animation record"))?;
        let ptr = 8;
        let mut offsets = Vec::new();
        for i in 0..b.count {
            pointer_offsets(dna, b.sdna, i * st.size, ptr, &mut offsets);
        }
        for (offset, field) in offsets {
            let bytes = &payload[offset..offset + ptr];
            let old = u64::from_le_bytes(bytes.try_into().unwrap());
            if old == 0 {
                continue;
            }
            let new = if matches!(field, "runtime" | "driver_array" | "expr_comp" | "curve") {
                0
            } else if matches!(field, "rna_path" | "rna_path_ptr")
                && value.ty() == "FCurve"
                && b.count == 1
            {
                let path = value.string(field);
                if let Some(new) = renamed(path, self.names) {
                    cname(e, self.owner, &new)?
                } else {
                    self.clone(e, old, depth + 1)?
                }
            } else {
                self.clone(e, old, depth + 1)?
            };
            let bytes = &mut e.bytes_mut(key)?[offset..offset + ptr];
            bytes.copy_from_slice(&new.to_le_bytes());
        }
        Ok(key.old)
    }
}
fn pointer_offsets<'a>(
    dna: &'a ba_blend::Dna,
    sdna: usize,
    base: usize,
    ptr: usize,
    out: &mut Vec<(usize, &'a str)>,
) {
    let Some(st) = dna.structure(sdna) else {
        return;
    };
    for f in &st.fields {
        if f.pointer {
            let field = dna.field_name(f).trim_start_matches('*');
            let field = field.split_once('[').map_or(field, |(name, _)| name);
            out.extend((0..f.count).map(|i| (base + f.offset + i * ptr, field)));
        } else if let Some(sub) = dna
            .find(dna.type_name(f.ty))
            .and_then(|i| dna.structure(i).map(|s| (i, s.size)))
        {
            for i in 0..f.count {
                pointer_offsets(dna, sub.0, base + f.offset + i * sub.1, ptr, out);
            }
        }
    }
}
fn curve_paths(action: Value<'_>, slot: i32) -> Result<Vec<(u64, String, i32)>> {
    let parsed = ba_blend::rig::action(action)
        .ok_or_else(|| ShimError::invalid("invalid Grease Pencil Action data"))?;
    let curves: Vec<_> = if parsed.layers.is_empty() {
        parsed.fcurves.iter().collect()
    } else {
        parsed.slot_fcurves(slot).collect()
    };
    Ok(curves
        .into_iter()
        .map(|f| (f.old, f.rna_path.clone(), f.array_index))
        .collect())
}
fn nla_actions(strip: Value<'_>, depth: usize, out: &mut Vec<(u64, u64, i32)>) -> Result<()> {
    if depth >= 64 || out.len() >= gp::MAX_RECORDS {
        return Err(ShimError::range("Grease Pencil NLA data budget"));
    }
    if strip.ptr("act") != 0 {
        out.push((
            strip.old(),
            strip.ptr("act"),
            strip.int("action_slot_handle") as i32,
        ));
    }
    for nested in strip.list("strips").take(gp::MAX_RECORDS) {
        nla_actions(nested, depth + 1, out)?;
    }
    Ok(())
}
impl NativeEngine {
    fn gp_join_action_paths(
        &mut self,
        action: Handle,
        slot: i32,
        names: &HashMap<String, String>,
    ) -> Result<Handle> {
        if names.is_empty() {
            return Ok(action);
        }
        let curves = curve_paths(self.value(action)?, slot)?;
        let paths = curves
            .iter()
            .filter_map(|(_, p, _)| renamed(p, names))
            .collect::<Vec<_>>();
        if paths.is_empty() {
            return Ok(action);
        }
        let copy = self.copy_id(action)?;
        let copied = curve_paths(self.value(copy)?, slot)?;
        self.edit(|e| {
            for (old, path, _) in copied {
                if let Some(text) = renamed(&path, names) {
                    let value = e
                        .file
                        .get(old)
                        .ok_or_else(|| ShimError::missing("Grease Pencil Action curve"))?;
                    let attr = if value.field("rna_path").is_some() {
                        "rna_path"
                    } else {
                        "rna_path_ptr"
                    };
                    let raw = cname(e, copy.old(), &text)?;
                    e.ptr(Key::data(copy.old(), old), attr, raw)?;
                }
            }
            Ok(())
        })?;
        Ok(copy)
    }

    pub(super) fn gp_merge_join_animation(
        &mut self,
        from: Handle,
        to: Handle,
        nodes: &HashMap<String, Handle>,
    ) -> Result<()> {
        let mut names = HashMap::new();
        for (old, dst) in nodes {
            let next = self.value(*dst)?.string("base.name");
            if old != next {
                names.insert(old.clone(), next.to_owned());
            }
        }
        let source = self.value(from)?;
        let is_data = source.ty() == ID;
        let Some(adt) = source.follow("adt") else {
            return if is_data {
                self.gp_join_remap_drivers(from, to, &names)
            } else {
                Ok(())
            };
        };
        let dst_adt = self.value(to)?.follow("adt").map(|v| v.old());
        let source_adt = adt.old();
        let drivers = adt
            .list("drivers")
            .take(gp::MAX_RECORDS)
            .map(|v| v.old())
            .collect::<Vec<_>>();
        let tracks = adt
            .list("nla_tracks")
            .take(gp::MAX_RECORDS)
            .map(|v| v.old())
            .collect::<Vec<_>>();
        let mut strips = Vec::new();
        if !names.is_empty() {
            for track in adt.list("nla_tracks").take(gp::MAX_RECORDS) {
                for strip in track.list("strips").take(gp::MAX_RECORDS) {
                    nla_actions(strip, 0, &mut strips)?;
                }
            }
        }
        let mut nla_overrides = Vec::new();
        let mut copies = HashMap::new();
        for (strip, old, slot) in strips {
            let action = match copies.get(&(old, slot)) {
                Some(&h) => h,
                None => {
                    let h = self.gp_join_action_paths(self.handle(Key::id(old))?, slot, &names)?;
                    copies.insert((old, slot), h);
                    h
                }
            };
            if old != action.old() {
                nla_overrides.push((strip, action.old()));
            }
        }
        let assign = if dst_adt.is_none() {
            if let Some((action, slot)) = self.bound_action(from)? {
                let action = if let Some(&copied) = copies.get(&(action.old(), slot)) {
                    copied
                } else {
                    self.gp_join_action_paths(action, slot, &names)?
                };
                Some((action, slot))
            } else {
                None
            }
        } else {
            None
        };
        self.edit(|e| {
            let mut copy = CopyRecords::new(e, from.old(), to.old(), &names)?;
            if let Some(dst) = dst_adt {
                let dst = Key::data(to.old(), dst);
                // Blender's ADT_MERGECOPY_KEEP_DST keeps the destination Action ID.
                // Source tracks/drivers append, while binding metadata follows the source.
                let source = e.value(Key::data(from.old(), source_adt))?;
                for field in ["slot_handle", "action_slot_handle", "tmp_slot_handle"] {
                    if source.field(field).is_some() {
                        e.int(dst, field, source.int(field))?;
                    }
                }
                for field in ["last_slot_identifier", "tmp_last_slot_identifier"] {
                    if source.field(field).is_some() {
                        e.string(dst, field, source.string(field))?;
                    }
                }
                for (field, items) in [("drivers", drivers), ("nla_tracks", tracks)] {
                    for old in &items {
                        copy.clone(e, *old, 0)?;
                    }
                    // The source list is already cloned. Clear its links before appending it.
                    for old in items {
                        let key = copy.seen[&old];
                        e.ptr(key, "next", 0)?;
                        e.ptr(key, "prev", 0)?;
                        e.push(dst, field, key)?;
                    }
                }
            } else {
                let old = copy.clone(e, source_adt, 0)?;
                e.ptr(to.key, "adt", old)?;
            }
            for (strip, act) in nla_overrides {
                e.ptr(copy.seen[&strip], "act", act)?;
            }
            Ok(())
        })?;
        if let Some(bound) = assign {
            self.bind_action(to, Some(bound))?;
        }
        if is_data {
            self.gp_join_remap_drivers(from, to, &names)
        } else {
            Ok(())
        }
    }

    fn gp_join_remap_drivers(
        &mut self,
        from: Handle,
        to: Handle,
        names: &HashMap<String, String>,
    ) -> Result<()> {
        let mut changes = Vec::new();
        for b in self
            .document()
            .blocks()
            .iter()
            .filter(|b| b.code != *b"DATA")
        {
            let Some(adt) = self.document().get(b.old).and_then(|v| v.follow("adt")) else {
                continue;
            };
            for f in adt.list("drivers").take(gp::MAX_RECORDS) {
                let Some(driver) = f.follow("driver") else {
                    continue;
                };
                for v in driver.list("variables").take(gp::MAX_RECORDS) {
                    let Some(t) = v.field("targets") else {
                        continue;
                    };
                    for i in 0..8 {
                        if let Some(t) = t.at(i)
                            && t.ptr("id") == from.old()
                        {
                            let path = t.string("rna_path");
                            changes.push((
                                b.old,
                                v.old(),
                                i,
                                renamed(path, names).unwrap_or_else(|| path.to_owned()),
                            ));
                        }
                    }
                }
            }
        }
        for (owner, var, index, path) in changes {
            let var = self.handle(Key::data(owner, var))?;
            self.driver_set_target(var, index, Some(to), &path)?;
        }
        Ok(())
    }
}
