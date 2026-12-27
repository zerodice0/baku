//! Native SDNA edits for Grease Pencil. Runtime pointers are reconstructed by Blender.
use super::super::{
    Edit, Handle, Key, Kind, NativeEngine, Result, ShimError,
    authoring::write_array_elem_uint as field,
};
use ba_blend::{
    Value,
    grease_pencil::{self as gp, AttrType, Frame},
};
use serde_json::{Value as Json, json};
use std::collections::{BTreeMap, HashSet};

#[path = "grease_pencil_attributes.rs"]
mod attrs;
#[path = "../grease_edit.rs"]
mod edit_strokes;
pub(in crate::dom) use edit_strokes::annotation::remove_frame as remove_annotation_frame;
pub use edit_strokes::{GpBakeSource,GpEvaluatedLayer,GpVectorAttribute,GpVectorGeometry};
#[path = "grease_pencil_clipboard.rs"]
mod clipboard;
pub(in crate::dom) use clipboard::GpClipboard;
#[path = "grease_pencil_conversion.rs"]
mod conversion;
#[path = "grease_pencil_convert_types.rs"]
mod convert_types;
#[path = "grease_pencil_effects.rs"]
mod effects;
#[path = "grease_pencil_weights.rs"]
mod grease_pencil_weights;
#[path = "grease_pencil_join_animation.rs"]
mod join_animation;
#[path = "grease_pencil_join_selection.rs"]
mod join_selection;
#[path = "grease_pencil_layers_ops.rs"]
mod layers_ops;
#[path = "grease_pencil_lineart_bake.rs"]
mod lineart_bake;
#[path = "grease_pencil_operators.rs"]
mod operators;
#[path = "grease_pencil_batch.rs"]
mod batch;
#[path = "grease_pencil_selection_ops.rs"]
mod selection_ops;
pub use selection_ops::GpSelectionEdit;
#[path = "grease_pencil_projection.rs"]
mod projection;
pub use projection::GpView;
pub(in crate::dom) use projection::outline_perimeter;
#[path = "grease_pencil_properties.rs"]
mod properties;
#[cfg(test)]
#[path = "grease_pencil_tests.rs"]
mod tests;
#[path = "grease_pencil_trace.rs"]
mod trace;
#[path = "grease_pencil_transfer.rs"]
mod transfer;

const ID: &str = "GreasePencil";
const STYLE: &str = "MaterialGPencilStyle";
const IDENTITY: [f32; 16] = [
    1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1., 0., 0., 0., 0., 1.,
];
const BLEND: &[&str] = &[
    "REGULAR",
    "HARDLIGHT",
    "ADD",
    "SUBTRACT",
    "MULTIPLY",
    "DIVIDE",
];
const KEYS: &[&str] = &[
    "KEYFRAME",
    "EXTREME",
    "BREAKDOWN",
    "JITTER",
    "MOVING_HOLD",
    "GENERATED",
];
const CURVE_TYPES: &[&str] = &["CATMULL_ROM", "POLY", "BEZIER", "NURBS"];

fn cname(e: &mut Edit<'_>, owner: u64, name: &str) -> Result<u64> {
    if name.contains('\0') || name.len() > 1024 {
        return Err(ShimError::value("invalid Grease Pencil text"));
    }
    let mut b = name.as_bytes().to_vec();
    b.push(0);
    Ok(e.raw(owner, &b)?.old)
}
fn expected<'a>(engine: &'a NativeEngine, handle: Handle, ty: &str) -> Result<Value<'a>> {
    let value = engine.value(handle)?;
    if value.ty() != ty {
        return Err(ShimError::value(format!("expected {ty}")));
    }
    Ok(value)
}
fn root(value: Value<'_>) -> Result<Value<'_>> {
    value
        .follow("root_group_ptr")
        .filter(|v| v.ty() == gp::GROUP)
        .ok_or_else(|| ShimError::missing("Grease Pencil root group"))
}
fn address_array(e: &mut Edit<'_>, owner: u64, addresses: &[u64]) -> Result<u64> {
    if addresses.is_empty() {
        return Ok(0);
    }
    Ok(e.raw(
        owner,
        &addresses
            .iter()
            .flat_map(|x| x.to_le_bytes())
            .collect::<Vec<_>>(),
    )?
    .old)
}
fn set_bit(e: &mut Edit<'_>, key: Key, field: &str, mask: i64, on: bool) -> Result<()> {
    let old = e.value(key)?.int(field);
    e.int(key, field, if on { old | mask } else { old & !mask })
}
fn gp_point_selection(attr: Option<gp::Attribute<'_>>, curve: usize, point: usize) -> bool {
    attr.and_then(|a| {
        let index = if a.domain == 4 { curve } else { point };
        a.int(index)
            .map(|v| v != 0)
            .or_else(|| a.float::<1>(index).map(|[v]| v != 0.))
    })
    .unwrap_or(true)
}
fn enum_in(value: &Json, names: &[&str]) -> Result<usize> {
    value
        .as_str()
        .and_then(|s| names.iter().position(|x| *x == s))
        .ok_or_else(|| ShimError::value(format!("expected one of {}", names.join(", "))))
}
fn enum_out(i: i64, names: &[&str]) -> Json {
    json!(names.get(i as usize).copied().unwrap_or(names[0]))
}
fn bool_in(v: &Json) -> Result<bool> {
    v.as_bool()
        .ok_or_else(|| ShimError::value("expected boolean"))
}
fn int_in(v: &Json) -> Result<i64> {
    v.as_i64()
        .ok_or_else(|| ShimError::value("expected integer"))
}
fn float_in(v: &Json) -> Result<f32> {
    v.as_f64()
        .map(|f| f as f32)
        .filter(|x| x.is_finite())
        .ok_or_else(|| ShimError::value("expected finite number"))
}
fn str_in(v: &Json) -> Result<&str> {
    v.as_str()
        .ok_or_else(|| ShimError::value("expected string"))
}
fn vec_in(v: &Json, n: usize) -> Result<Vec<f32>> {
    v.as_array()
        .filter(|a| a.len() == n)
        .ok_or_else(|| ShimError::value(format!("expected {n} numbers")))?
        .iter()
        .map(float_in)
        .collect()
}

pub(super) fn defaults(e: &mut Edit<'_>, gp: Key) -> Result<()> {
    let group = e.add(gp.owner, gp::GROUP, 1)?;
    e.int(group, "base.type", 1)?;
    e.int(group, "color_tag", -1)?;
    e.ptr(gp, "root_group_ptr", group.old)?;
    e.int(gp, "attributes_active_index", -1)?;
    e.int(gp, "flag", 1)?;
    e.floats(gp, "onion_skinning_settings.opacity", &[0.5])?;
    e.int(gp, "onion_skinning_settings.mode", 1)?;
    e.int(gp, "onion_skinning_settings.flag", 3)?;
    e.int(gp, "onion_skinning_settings.filter", 31)?;
    e.int(gp, "onion_skinning_settings.num_frames_before", 1)?;
    e.int(gp, "onion_skinning_settings.num_frames_after", 1)?;
    e.floats(
        gp,
        "onion_skinning_settings.color_before",
        &[0.145098, 0.419608, 0.137255],
    )?;
    e.floats(
        gp,
        "onion_skinning_settings.color_after",
        &[0.125490, 0.082353, 0.529412],
    )
}
fn layer_defaults(e: &mut Edit<'_>, layer: Key) -> Result<()> {
    e.int(layer, "base.flag", 16 | 128)?;
    e.floats(layer, "opacity", &[1.])?;
    e.floats(layer, "scale", &[1.; 3])?;
    e.floats(layer, "parentinv", &IDENTITY)
}
fn group_defaults(e: &mut Edit<'_>, group: Key) -> Result<()> {
    e.int(group, "base.type", 1)?;
    e.int(group, "color_tag", -1)
}
fn list(e: &mut Edit<'_>, parent: Key, list: &str, node_link: &str, items: &[u64]) -> Result<()> {
    e.ptr(
        parent,
        &format!("{list}.first"),
        items.first().copied().unwrap_or(0),
    )?;
    e.ptr(
        parent,
        &format!("{list}.last"),
        items.last().copied().unwrap_or(0),
    )?;
    for (i, &old) in items.iter().enumerate() {
        let node = Key::data(parent.owner, old);
        e.ptr(
            node,
            &format!("{node_link}prev"),
            i.checked_sub(1).map_or(0, |j| items[j]),
        )?;
        e.ptr(
            node,
            &format!("{node_link}next"),
            items.get(i + 1).copied().unwrap_or(0),
        )?;
    }
    Ok(())
}
fn layer_order(root: Value<'_>) -> Vec<u64> {
    gp::nodes(root)
        .into_iter()
        .filter(|v| v.ty() == gp::LAYER)
        .map(Value::old)
        .collect()
}
fn order_with(root: Value<'_>, overrides: &[(u64, &[u64])], new: Option<(u64, bool)>) -> Vec<u64> {
    let mut pending = vec![root.old()];
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    while let Some(addr) = pending.pop() {
        if !seen.insert(addr) || seen.len() > gp::MAX_RECORDS {
            continue;
        }
        if let Some((old, group)) = new
            && addr == old
        {
            if !group {
                result.push(addr);
            }
            continue;
        }
        let Some(v) = root.get(addr) else { continue };
        if v.ty() == gp::LAYER {
            result.push(addr);
            continue;
        }
        if v.ty() != gp::GROUP {
            continue;
        }
        if let Some((_, items)) = overrides.iter().find(|(key, _)| *key == addr) {
            pending.extend(items.iter().rev().copied());
        } else {
            let items: Vec<_> = v
                .list("children")
                .take(gp::MAX_RECORDS)
                .map(Value::old)
                .collect();
            pending.extend(items.into_iter().rev());
        }
    }
    result
}
fn remap_layers(
    e: &mut Edit<'_>,
    id: Key,
    root: Value<'_>,
    order: &[u64],
    duplicate: Option<(u64, u64)>,
) -> Result<()> {
    let previous: std::collections::HashMap<_, _> = layer_order(root)
        .into_iter()
        .enumerate()
        .map(|(i, addr)| (addr, i))
        .collect();
    let map: Vec<_> = order
        .iter()
        .map(|a| {
            previous
                .get(
                    &duplicate
                        .filter(|(_, new)| new == a)
                        .map_or(*a, |(old, _)| old),
                )
                .copied()
        })
        .collect();
    attrs::remap(e, id, gp::LAYER_ATTRIBUTES, &[(6, &map)])
}
fn node_name(root: Value<'_>, name: &str, except: u64) -> Result<String> {
    let name = if name.is_empty() { "Layer" } else { name };
    let nodes = gp::nodes(root);
    let used: HashSet<_> = nodes
        .iter()
        .filter(|n| n.old() != except)
        .map(|n| n.string("base.name"))
        .collect();
    if !used.contains(name) {
        return Ok(name.into());
    }
    let base = name
        .rsplit_once('.')
        .filter(|(_, s)| s.len() == 3 && s.bytes().all(|x| x.is_ascii_digit()))
        .map_or(name, |(n, _)| n);
    (1..=gp::MAX_RECORDS)
        .map(|i| format!("{base}.{i:03}"))
        .find(|x| !used.contains(x.as_str()))
        .ok_or_else(|| ShimError::range("no free layer name"))
}
fn current_node(v: Value<'_>) -> Result<Value<'_>> {
    v.follow("base.parent")
        .filter(|p| p.ty() == gp::GROUP)
        .ok_or_else(|| ShimError::missing("Grease Pencil parent group"))
}
fn data_key(h: Handle, old: u64) -> Key {
    Key::data(h.owner(), old)
}

impl NativeEngine {
    pub fn gp_owned(&self, owner: Handle, old: u64) -> Result<Handle> {
        self.handle(data_key(owner, old))
    }
    pub fn gp_id(&self, handle: Handle) -> Result<Handle> {
        self.handle(Key::id(handle.owner()))
    }
    pub fn gp_material_init(&mut self, material: Handle) -> Result<()> {
        if expected(self, material, "Material")?.ptr("gp_style") != 0 {
            return Ok(());
        }
        self.writable(material)?;
        self.edit(|e| {
            let style = e.add(material.owner(), STYLE, 1)?;
            e.floats(style, "stroke_rgba", &[0., 0., 0., 1.])?;
            e.floats(style, "fill_rgba", &[0., 0., 0., 1.])?;
            e.floats(style, "texture_scale", &[1., 1.])?;
            e.floats(style, "texture_offset", &[-0.5, 0.])?;
            e.floats(style, "texture_pixsize", &[100.])?;
            e.floats(style, "mix_factor", &[0.5])?;
            e.int(style, "placement_mode", 1)?;
            e.int(style, "placement_count", 1)?;
            e.floats(style, "placement_density", &[10.])?;
            e.floats(style, "placement_radius_spacing", &[100.])?;
            e.floats(style, "random_noise_scale", &[1.])?;
            e.ptr(material.key, "gp_style", style.old)
        })
    }
    pub fn gp_material_remove(&mut self, material: Handle) -> Result<()> {
        expected(self, material, "Material")?;
        self.writable(material)?;
        self.edit(|e| e.ptr(material.key, "gp_style", 0))
    }
    pub fn gp_nodes(&self, id: Handle, group: Option<Handle>, kind: &str) -> Result<Vec<Handle>> {
        let v = expected(self, id, ID)?;
        if let Some(group) = group {
            if group.owner() != id.old() {
                return Err(ShimError::value("foreign layer group"));
            }
            return expected(self, group, gp::GROUP)?
                .list("children")
                .take(gp::MAX_RECORDS)
                .map(|v| self.gp_owned(id, v.old()))
                .collect();
        }
        let r = root(v)?;
        let nodes = if kind == "roots" {
            r.list("children").take(gp::MAX_RECORDS).collect()
        } else {
            gp::nodes(r)
        };
        nodes
            .into_iter()
            .filter(|v| kind == "roots" || v.ty() == kind)
            .map(|v| self.gp_owned(id, v.old()))
            .collect()
    }
    pub fn gp_active_node(&self, id: Handle, group: bool) -> Result<Option<Handle>> {
        let v = expected(self, id, ID)?;
        Ok(v.follow("active_node")
            .filter(|v| v.ty() == if group { gp::GROUP } else { gp::LAYER })
            .and_then(|v| self.gp_owned(id, v.old()).ok()))
    }
    pub fn gp_set_active(&mut self, id: Handle, node: Option<Handle>) -> Result<()> {
        expected(self, id, ID)?;
        self.writable(id)?;
        if let Some(node) = node
            && (node.owner() != id.old()
                || !matches!(self.value(node)?.ty(), gp::LAYER | gp::GROUP))
        {
            return Err(ShimError::value("invalid active layer or group"));
        }
        self.edit(|e| e.ptr(id.key, "active_node", node.map_or(0, Handle::old)))
    }
    pub fn gp_add_node(
        &mut self,
        id: Handle,
        name: &str,
        group: bool,
        parent: Option<Handle>,
        active: bool,
    ) -> Result<Handle> {
        expected(self, id, ID)?;
        self.writable(id)?;
        if let Some(parent) = parent {
            if parent.owner() != id.old() {
                return Err(ShimError::value("foreign layer group"));
            }
            expected(self, parent, gp::GROUP)?;
        }
        let key = self.edit(|e| {
            let r = root(e.value(id.key)?)?;
            let p = parent.map_or(Ok(r), |h| e.value(h.key))?;
            let mut items: Vec<_> = p
                .list("children")
                .take(gp::MAX_RECORDS)
                .map(Value::old)
                .collect();
            let key = e.add(id.old(), if group { gp::GROUP } else { gp::LAYER }, 1)?;
            if group {
                group_defaults(e, key)?;
            } else {
                layer_defaults(e, key)?;
            }
            let name = cname(e, id.old(), &node_name(r, name, 0)?)?;
            e.ptr(key, "base.name", name)?;
            e.ptr(key, "base.parent", p.old())?;
            items.push(key.old);
            list(e, data_key(id, p.old()), "children", "base.", &items)?;
            if !group {
                remap_layers(
                    e,
                    id.key,
                    r,
                    &order_with(r, &[(p.old(), &items)], Some((key.old, false))),
                    None,
                )?;
            }
            if active {
                e.ptr(id.key, "active_node", key.old)?;
            }
            Ok(key)
        })?;
        self.handle(key)
    }
    pub fn gp_move_node(
        &mut self,
        node: Handle,
        how: &str,
        destination: Option<Handle>,
    ) -> Result<()> {
        let id = self.gp_id(node)?;
        let n = self.value(node)?;
        if !matches!(n.ty(), gp::LAYER | gp::GROUP) {
            return Err(ShimError::value("expected layer or group"));
        }
        self.writable(node)?;
        if let Some(d) = destination {
            expected(self, d, gp::GROUP)?;
            if d.owner() != id.old() {
                return Err(ShimError::value("foreign layer group"));
            }
        }
        self.edit(|e| {
            let r = root(e.value(id.key)?)?;
            let n = e.value(node.key)?;
            let p = current_node(n)?;
            let target = if how == "GROUP" {
                destination.map_or(Ok(r), |d| e.value(d.key))?
            } else {
                p
            };
            let mut ancestor = Some(target);
            let mut seen = HashSet::new();
            while let Some(a) = ancestor {
                if a.old() == node.old() || !seen.insert(a.old()) {
                    return Err(ShimError::value("layer group would contain itself"));
                }
                ancestor = a.follow("base.parent");
            }
            let mut items: Vec<_> = p
                .list("children")
                .take(gp::MAX_RECORDS)
                .map(Value::old)
                .collect();
            let i = items
                .iter()
                .position(|v| *v == node.old())
                .ok_or_else(|| ShimError::missing("layer in parent group"))?;
            items.remove(i);
            let mut others = Vec::new();
            if target.old() != p.old() {
                others = target
                    .list("children")
                    .take(gp::MAX_RECORDS)
                    .map(Value::old)
                    .collect();
                others.push(node.old());
                e.ptr(node.key, "base.parent", target.old())?;
                list(e, data_key(id, target.old()), "children", "base.", &others)?;
            } else {
                let pos = match how {
                    "UP" => (i + 1).min(items.len()),
                    "DOWN" => i.saturating_sub(1),
                    "TOP" | "GROUP" => items.len(),
                    "BOTTOM" => 0,
                    _ => return Err(ShimError::value("invalid layer move")),
                };
                items.insert(pos, node.old());
            }
            list(e, data_key(id, p.old()), "children", "base.", &items)?;
            let overrides = [
                (p.old(), items.as_slice()),
                (target.old(), others.as_slice()),
            ];
            let order = order_with(
                r,
                &overrides[..if p.old() == target.old() { 1 } else { 2 }],
                None,
            );
            remap_layers(e, id.key, r, &order, None)
        })
    }
    pub fn gp_remove_node(&mut self, node: Handle, keep: bool) -> Result<()> {
        let id = self.gp_id(node)?;
        self.writable(node)?;
        self.edit(|e| {
            let owner = e.value(id.key)?;
            let r = root(owner)?;
            let n = e.value(node.key)?;
            if !matches!(n.ty(), gp::LAYER | gp::GROUP) {
                return Err(ShimError::value("expected layer or group"));
            }
            let p = current_node(n)?;
            let mut items: Vec<_> = p
                .list("children")
                .take(gp::MAX_RECORDS)
                .map(Value::old)
                .collect();
            let pos = items
                .iter()
                .position(|&a| a == node.old())
                .ok_or_else(|| ShimError::missing("layer in parent group"))?;
            items.remove(pos);
            let mut removed = vec![n];
            if n.ty() == gp::GROUP {
                if keep {
                    let children: Vec<_> = n
                        .list("children")
                        .take(gp::MAX_RECORDS)
                        .map(Value::old)
                        .collect();
                    for &old in &children {
                        e.ptr(data_key(id, old), "base.parent", p.old())?;
                    }
                    items.splice(pos..pos, children);
                } else {
                    removed.extend(gp::nodes(n));
                }
            }
            list(e, data_key(id, p.old()), "children", "base.", &items)?;
            let order = order_with(r, &[(p.old(), &items)], None);
            remap_layers(e, id.key, r, &order, None)?;
            let names: HashSet<_> = removed
                .iter()
                .filter(|v| v.ty() == gp::LAYER)
                .map(|v| v.string("base.name"))
                .collect();
            if removed.iter().any(|n| n.old() == owner.ptr("active_node")) {
                e.ptr(id.key, "active_node", order.last().copied().unwrap_or(0))?;
            }
            for &old in &order {
                let Some(layer) = r.get(old) else { continue };
                let masks: Vec<_> = layer.list("masks").take(gp::MAX_RECORDS).collect();
                if masks.iter().any(|m| names.contains(m.string("layer_name"))) {
                    let addr: Vec<_> = masks
                        .iter()
                        .filter(|m| !names.contains(m.string("layer_name")))
                        .map(|m| m.old())
                        .collect();
                    list(e, data_key(id, old), "masks", "", &addr)?;
                }
            }
            for n in removed {
                e.delete(data_key(id, n.old()))?;
            }
            Ok(())
        })
    }
    pub fn gp_masks(&self, layer: Handle) -> Result<Vec<Handle>> {
        expected(self, layer, gp::LAYER)?
            .list("masks")
            .take(gp::MAX_RECORDS)
            .map(|m| self.gp_owned(layer, m.old()))
            .collect()
    }
    pub fn gp_add_mask(&mut self, layer: Handle, target: Handle) -> Result<Handle> {
        expected(self, layer, gp::LAYER)?;
        let target_name = expected(self, target, gp::LAYER)?
            .string("base.name")
            .to_owned();
        if layer == target || layer.owner() != target.owner() {
            return Err(ShimError::value("invalid layer mask target"));
        }
        self.writable(layer)?;
        let new = self.edit(|e| {
            let v = e.value(layer.key)?;
            let mut masks = Vec::new();
            for m in v.list("masks").take(gp::MAX_RECORDS) {
                if m.string("layer_name") == target_name {
                    return Err(ShimError::value("layer is already a mask"));
                }
                masks.push(m.old());
            }
            let key = e.add(layer.owner(), gp::MASK, 1)?;
            let name = cname(e, layer.owner(), &target_name)?;
            e.ptr(key, "layer_name", name)?;
            masks.push(key.old);
            list(e, layer.key, "masks", "", &masks)?;
            e.int(layer.key, "active_mask_index", (masks.len() - 1) as i64)?;
            Ok(key)
        })?;
        self.handle(new)
    }
    pub fn gp_move_active_mask(&mut self, layer: Handle, direction: i32) -> Result<bool> {
        self.writable(layer)?;
        let v = expected(self, layer, gp::LAYER)?;
        let mut masks = v
            .list("masks")
            .take(gp::MAX_RECORDS)
            .map(Value::old)
            .collect::<Vec<_>>();
        let index = v.int("active_mask_index");
        if index < 0 || index as usize >= masks.len() || masks.len() < 2 {
            return Ok(false);
        }
        let next = (index + i64::from(direction)).clamp(0, masks.len() as i64 - 1);
        if next != index {
            masks.swap(index as usize, next as usize);
            self.edit(|e| {
                list(e, layer.key, "masks", "", &masks)?;
                e.int(layer.key, "active_mask_index", next)
            })?;
        }
        Ok(true)
    }
    pub fn gp_remove_mask(&mut self, layer: Handle, mask: Handle) -> Result<()> {
        expected(self, mask, gp::MASK)?;
        self.writable(layer)?;
        let masks = self.gp_masks(layer)?;
        if !masks.contains(&mask) {
            return Err(ShimError::value("mask does not belong to layer"));
        }
        let items: Vec<_> = masks
            .into_iter()
            .filter(|m| *m != mask)
            .map(Handle::old)
            .collect();
        self.edit(|e| {
            list(e, layer.key, "masks", "", &items)?;
            let idx = e
                .value(layer.key)?
                .int("active_mask_index")
                .min(items.len().saturating_sub(1) as i64);
            e.int(layer.key, "active_mask_index", idx)?;
            e.delete(mask.key)
        })
    }
}

fn write_frames(e: &mut Edit<'_>, layer: Key, frames: &[Frame]) -> Result<()> {
    if frames.len() > gp::MAX_RECORDS {
        return Err(ShimError::range("too many Grease Pencil frames"));
    }
    let (keys, values) = if frames.is_empty() {
        (0, 0)
    } else {
        let keys = e.raw(
            layer.owner,
            &frames
                .iter()
                .flat_map(|f| f.number.to_le_bytes())
                .collect::<Vec<_>>(),
        )?;
        let vals = e.add(layer.owner, "GreasePencilFrame", frames.len())?;
        for (i, f) in frames.iter().enumerate() {
            field(
                e,
                vals,
                "GreasePencilFrame",
                i,
                "drawing_index",
                f.index as u32 as u64,
            )?;
            field(e, vals, "GreasePencilFrame", i, "flag", u64::from(f.flag))?;
            field(e, vals, "GreasePencilFrame", i, "type", u64::from(f.kind))?;
        }
        (keys.old, vals.old)
    };
    let old = e.value(layer).ok();
    e.ptr(layer, "frames_storage.keys", keys)?;
    e.ptr(layer, "frames_storage.values", values)?;
    e.int(layer, "frames_storage.size", frames.len() as i64)?;
    e.int(layer, "frames_storage.flag", 0)?;
    if let Some(old) = old {
        for name in ["frames_storage.keys", "frames_storage.values"] {
            let addr = old.ptr(name);
            if addr != 0 {
                e.delete(Key::data(layer.owner, addr))?;
            }
        }
    }
    Ok(())
}
fn erase_frame(frames: &mut BTreeMap<i32, Frame>, number: i32) {
    if frames.remove(&number).is_none() { return; }
    while let Some((&next, _)) = frames.range((std::ops::Bound::Excluded(number), std::ops::Bound::Unbounded))
        .next().filter(|(_, f)| f.index < 0)
    {
        frames.remove(&next);
    }
}

fn write_drawing_table(e: &mut Edit<'_>, id: Key, table: &[u64]) -> Result<()> {
    let old = e.value(id)?.ptr("drawing_array");
    let ptr = if table.is_empty() { 0 } else { address_array(e, id.owner, table)? };
    e.ptr(id, "drawing_array", ptr)?;
    e.int(id, "drawing_array_size", table.len() as i64)?;
    if old != 0 { e.delete(Key::data(id.owner, old))?; }
    Ok(())
}

fn prune_drawings(e: &mut Edit<'_>, id: Key, target: Key, frames: &mut [Frame], expanded: Option<Vec<u64>>) -> Result<()> {
    let raw = e.value(id)?;
    let grow = expanded.is_some();
    let table = expanded.unwrap_or_else(|| raw.pointers("drawing_array")
        .take(raw.int("drawing_array_size").clamp(0, gp::MAX_RECORDS as i64) as usize).collect());
    let Some(root) = raw.follow("root_group_ptr") else { return Ok(()); };
    let nodes = gp::nodes(root);
    let mut used = vec![false; table.len()];
    for frame in frames.iter() {
        if let Some(bit) = used.get_mut(frame.index as usize) { *bit = true; }
    }
    let layers = || nodes.iter().copied().filter(|v| v.ty() == gp::LAYER && v.old() != target.old);
    for layer in layers() {
        for frame in gp::frames(layer) {
            if let Some(bit) = used.get_mut(frame.index as usize) { *bit = true; }
        }
    }
    let mut retained = Vec::new();
    let mut remapped = Vec::with_capacity(table.len());
    let mut removed = Vec::new();
    for (old, used) in table.into_iter().zip(used) {
        if !used && raw.get(old).is_none_or(|v| v.ty() == gp::DRAWING) {
            removed.push(old);
            remapped.push(-1);
        } else {
            remapped.push(retained.len() as i32);
            retained.push(old);
        }
    }
    if removed.is_empty() {
        return if grow { write_drawing_table(e, id, &retained) } else { Ok(()) };
    }
    for frame in frames {
        if let Some(&new) = remapped.get(frame.index as usize) { frame.index = new; }
    }
    for layer in layers() {
        let key = Key::data(id.owner, layer.ptr("frames_storage.values"));
        for (i, frame) in gp::frames(layer).enumerate() {
            if let Some(&new) = remapped.get(frame.index as usize) && new != frame.index {
                field(e, key, "GreasePencilFrame", i, "drawing_index", new as u32 as u64)?;
            }
        }
    }
    write_drawing_table(e, id, &retained)?;
    for old in removed {
        e.delete(Key::data(id.owner, old))?;
    }
    Ok(())
}

fn new_drawing(e: &mut Edit<'_>, owner: u64, source: Option<Value<'_>>) -> Result<Key> {
    let key = e.add(owner, gp::DRAWING, 1)?;
    e.int(key, "geometry.attributes_active_index", -1)?;
    if let Some(source) = source {
        if source.ty() != gp::DRAWING {
            return Err(ShimError::unsupported(
                "Grease Pencil drawing reference copy",
            ));
        }
        let offsets = gp::offsets(source)
            .ok_or_else(|| ShimError::range("invalid Grease Pencil drawing offsets"))?;
        write_offsets(e, key, &offsets)?;
        attrs::copy(e, source, key, gp::GEOMETRY)?;
        let groups = grease_pencil_weights::names(source, false);
        if !groups.is_empty() {
            let weights = grease_pencil_weights::read(source, false, *offsets.last().unwrap(), groups.len());
            grease_pencil_weights::store(e, key, false, &groups, &weights)?;
        }
        let knots = source.int("geometry.custom_knot_num").max(0) as usize;
        if knots > 0 {
            let bytes = source.data("geometry.custom_knots").and_then(|data| data.get(..knots * 4))
                .ok_or_else(|| ShimError::range("truncated custom NURBS knot vector"))?;
            let raw = e.raw(owner, bytes)?;
            e.ptr(key, "geometry.custom_knots", raw.old)?;
            e.int(key, "geometry.custom_knot_num", knots as i64)?;
        }
    }
    Ok(key)
}
fn write_offsets(e: &mut Edit<'_>, drawing: Key, offsets: &[usize]) -> Result<()> {
    let count = offsets.len() - 1;
    let points = offsets[count];
    let raw = if count == 0 {
        0
    } else {
        e.raw(
            drawing.owner,
            &offsets
                .iter()
                .flat_map(|&i| (i as u32).to_le_bytes())
                .collect::<Vec<_>>(),
        )?
        .old
    };
    e.ptr(drawing, "geometry.curve_offsets", raw)?;
    e.int(drawing, "geometry.point_size", points as i64)?;
    e.int(drawing, "geometry.curve_size", count as i64)
}

impl NativeEngine {
    pub(in crate::dom) fn editor_gp_retime(&mut self, layer: Handle, map: impl Fn(i32) -> Option<i32>) -> Result<bool> {
        let raw = expected(self, layer, gp::LAYER)?;
        let mut frames: BTreeMap<_, _> = gp::frames(raw).map(|frame| (frame.number, frame)).collect();
        let moved: Vec<_> = frames.values().filter(|f| f.index >= 0 && f.flag & 1 != 0)
            .filter_map(|&f| {
                let dest = map(f.number);
                (dest != Some(f.number)).then_some((f, dest))
            }).collect();
        if moved.is_empty() { return Ok(false); }
        for &(frame, _) in &moved { erase_frame(&mut frames, frame.number); }
        for (mut frame, dest) in moved {
            if let Some(dest) = dest {
                frame.number = dest;
                erase_frame(&mut frames, dest);
                frames.insert(dest, frame);
            }
        }
        self.writable(layer)?;
        let id = self.gp_id(layer)?;
        self.edit(|e| {
            let mut frames: Vec<_> = frames.into_values().collect();
            prune_drawings(e, id.key, layer.key, &mut frames, None)?;
            write_frames(e, layer.key, &frames)
        })?;
        Ok(true)
    }

    pub(in crate::dom) fn editor_gp_duplicate_move(&mut self, layer: Handle, shift: i32) -> Result<bool> {
        let mut frames: BTreeMap<_, _> = gp::frames(expected(self, layer, gp::LAYER)?)
            .map(|frame| (frame.number, frame)).collect();
        if !frames.values().any(|f| f.index >= 0 && f.flag & 1 != 0) { return Ok(false); }
        let id = self.gp_id(layer)?;
        self.writable(layer)?;
        self.edit(|e| {
            let raw = e.value(id.key)?;
            let mut table: Vec<_> = raw.pointers("drawing_array")
                .take(raw.int("drawing_array_size").clamp(0, gp::MAX_RECORDS as i64) as usize)
                .collect();
            let mut copies = Vec::new();
            for frame in frames.values_mut().filter(|f| f.index >= 0 && f.flag & 1 != 0) {
                let Some(draw) = gp::drawing_at(raw, frame.index).filter(|v| v.ty() == gp::DRAWING) else { continue; };
                if table.len() >= gp::MAX_RECORDS { return Err(ShimError::range("too many Grease Pencil drawings")); }
                let copy = new_drawing(e, id.old(), Some(draw))?;
                copies.push(Frame { number: frame.number.saturating_add(shift), index: table.len() as i32, ..*frame });
                table.push(copy.old);
                frame.flag &= !1;
            }
            if copies.is_empty() { return Ok(false); }
            for frame in copies {
                erase_frame(&mut frames, frame.number);
                frames.insert(frame.number, frame);
            }
            let mut frames: Vec<_> = frames.into_values().collect();
            prune_drawings(e, id.key, layer.key, &mut frames, Some(table))?;
            write_frames(e, layer.key, &frames)?;
            Ok(true)
        })
    }

    pub fn gp_frames(&self, layer: Handle) -> Result<Vec<i32>> {
        Ok(gp::frames(expected(self, layer, gp::LAYER)?)
            .filter(|f| f.index >= 0)
            .map(|f| f.number)
            .collect())
    }
    /// Replace this frame's drawing with an empty one only when another frame also uses it.
    pub(in crate::dom) fn gp_detach_shared_frame(&mut self, layer: Handle, frame: i32) -> Result<Option<Handle>> {
        let source = expected(self, layer, gp::LAYER)?;
        let mut keys = gp::frames(source).collect::<Vec<_>>();
        let row = keys.binary_search_by_key(&frame, |f| f.number)
            .map_err(|_| ShimError::removed("Grease Pencil frame"))?;
        let drawing_index = keys[row].index;
        let id = self.gp_id(layer)?;
        let data = self.value(id)?;
        let Some(root) = data.follow("root_group_ptr") else { return Ok(None); };
        let shared = gp::nodes(root).into_iter().filter(|l| l.ty() == gp::LAYER).any(|l|
            gp::frames(l).any(|f| f.index == drawing_index && (l.old() != layer.old() || f.number != frame)));
        if !shared { return Ok(None); }
        self.writable(layer)?;
        let drawing = self.edit(|e| {
            let raw = e.value(id.key)?;
            let mut table = raw.pointers("drawing_array")
                .take(raw.int("drawing_array_size").clamp(0, gp::MAX_RECORDS as i64) as usize)
                .collect::<Vec<_>>();
            if table.len() >= gp::MAX_RECORDS { return Err(ShimError::range("too many Grease Pencil drawings")); }
            let drawing = new_drawing(e, id.old(), None)?;
            keys[row].index = table.len() as i32;
            table.push(drawing.old);
            let array = address_array(e, id.old(), &table)?;
            e.ptr(id.key, "drawing_array", array)?;
            e.int(id.key, "drawing_array_size", table.len() as i64)?;
            write_frames(e, layer.key, &keys)?;
            if raw.ptr("drawing_array") != 0 {
                e.delete(data_key(id, raw.ptr("drawing_array")))?;
            }
            Ok(drawing)
        })?;
        self.handle(drawing).map(Some)
    }

    pub fn gp_frame_at(&self, layer: Handle, number: i32) -> Result<Option<i32>> {
        Ok(gp::frame_at(expected(self, layer, gp::LAYER)?, number).map(|f| f.number))
    }
    pub fn gp_frame_drawing(&self, layer: Handle, number: i32) -> Result<Option<Handle>> {
        let v = expected(self, layer, gp::LAYER)?;
        let Some(f) = gp::frames(v).find(|f| f.number == number && f.index >= 0) else {
            return Err(ShimError::removed("Grease Pencil frame"));
        };
        let id = self.value(self.gp_id(layer)?)?;
        gp::drawing_at(id, f.index)
            .filter(|d| d.ty() == gp::DRAWING)
            .map(|d| self.gp_owned(layer, d.old()))
            .transpose()
    }
    pub fn gp_frame_property(&self, layer: Handle, number: i32, field: &str) -> Result<Json> {
        let f = gp::frames(expected(self, layer, gp::LAYER)?)
            .find(|f| f.number == number && f.index >= 0)
            .ok_or_else(|| ShimError::removed("Grease Pencil frame"))?;
        match field {
            "select" => Ok(json!(f.flag & 1 != 0)),
            "keyframe_type" => Ok(enum_out(i64::from(f.kind), KEYS)),
            _ => Err(ShimError::missing(field)),
        }
    }
    pub fn gp_set_frame(
        &mut self,
        layer: Handle,
        number: i32,
        field: &str,
        value: &Json,
    ) -> Result<()> {
        self.writable(layer)?;
        let mut frames: Vec<_> = gp::frames(expected(self, layer, gp::LAYER)?).collect();
        let frame = frames
            .iter_mut()
            .find(|f| f.number == number && f.index >= 0)
            .ok_or_else(|| ShimError::removed("Grease Pencil frame"))?;
        match field {
            "select" => frame.flag = (frame.flag & !1) | u32::from(bool_in(value)?),
            "keyframe_type" => frame.kind = enum_in(value, KEYS)? as u8,
            _ => return Err(ShimError::read_only(field)),
        }
        self.edit(|e| write_frames(e, layer.key, &frames))
    }
    pub fn gp_edit_frame(
        &mut self,
        layer: Handle,
        op: &str,
        number: i32,
        other: i32,
        instance: bool,
    ) -> Result<()> {
        self.writable(layer)?;
        let id = self.gp_id(layer)?;
        let mut frames: Vec<_> = gp::frames(expected(self, layer, gp::LAYER)?).collect();
        let index = frames.binary_search_by_key(&number, |f| f.number);
        if op == "remove" {
            let i = index.map_err(|_| ShimError::missing("Grease Pencil frame"))?;
            frames.remove(i);
            return self.edit(|e| write_frames(e, layer.key, &frames));
        }
        let source = if matches!(op, "copy" | "move") {
            Some(frames[index.map_err(|_| ShimError::missing("Grease Pencil source frame"))?])
        } else if op == "new" {
            None
        } else {
            return Err(ShimError::value("invalid Grease Pencil frame operation"));
        };
        let number = source.map_or(number, |_| other);
        if frames.binary_search_by_key(&number, |f| f.number).is_ok() {
            return Err(ShimError::value("Grease Pencil frame already exists"));
        }
        if op == "move" {
            frames.remove(index.unwrap());
        }
        self.edit(|e| {
            let idv = e.value(id.key)?;
            let mut addr: Vec<_> = idv
                .pointers("drawing_array")
                .take(
                    idv.int("drawing_array_size")
                        .clamp(0, gp::MAX_RECORDS as i64) as usize,
                )
                .collect();
            let drawing_index = if let Some(f) = source.filter(|_| instance || op == "move") {
                f.index
            } else {
                if addr.len() >= gp::MAX_RECORDS {
                    return Err(ShimError::range("too many Grease Pencil drawings"));
                }
                let from = source
                    .map(|f| {
                        gp::drawing_at(idv, f.index)
                            .ok_or_else(|| ShimError::missing("source drawing"))
                    })
                    .transpose()?;
                let draw = new_drawing(e, id.old(), from)?;
                let i = addr.len() as i32;
                addr.push(draw.old);
                let ptr = address_array(e, id.old(), &addr)?;
                e.ptr(id.key, "drawing_array", ptr)?;
                e.int(id.key, "drawing_array_size", addr.len() as i64)?;
                if idv.ptr("drawing_array") != 0 {
                    e.delete(data_key(id, idv.ptr("drawing_array")))?;
                }
                i
            };
            let pos = frames.partition_point(|f| f.number < number);
            frames.insert(
                pos,
                Frame {
                    number,
                    index: drawing_index,
                    flag: if op == "move" { source.unwrap().flag } else { 2 },
                    kind: source.map_or(0, |f| f.kind),
                },
            );
            write_frames(e, layer.key, &frames)
        })
    }
}
