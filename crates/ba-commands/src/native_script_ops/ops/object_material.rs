use super::{Op, Rna, Targets, choice, object_author::require_active, object_edit::editable_selection};
use ba_core::dom::{Handle, NativeEngine, ShimError};

macro_rules! slot {
    ($name:literal, $poll:ident, $run:expr) => {
        Op { id: concat!("object.material_slot_", $name), keys: &[], poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    Op { id: "material.copy", keys: &[], poll: |e, t, _| t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("actcol") > 0)), run: |e, _, t, _| {
        let Some(material) = context_material(e, t)? else { return Ok("CANCELLED") };
        if !e.editor_copy_material(material)? { return Ok("CANCELLED") }
        Ok("FINISHED")
    } },
    Op { id: "material.paste", keys: &[], poll: |e, t, m| {
        editable(e, t, m) && t.active(e).is_some_and(|ob| {
            let slot = active_index(e, ob).ok();
            slot.is_some_and(|slot| e.material_slot_link(ob, slot).is_ok_and(|l| l == "OBJECT"))
                || e.value(ob).ok().and_then(|v| v.follow("data"))
                    .is_some_and(|data| data.ptr("id.lib") == 0 && data.ptr("id.override_library") == 0)
        })
    }, run: |e, _, t, reports| {
        let Some(material) = context_material(e, t)? else {
            reports.push("Cannot paste without a material".to_owned());
            return Ok("CANCELLED");
        };
        if !e.editor_has_material_clipboard() {
            reports.push("Internal clipboard is empty".to_owned());
            return Ok("CANCELLED");
        }
        e.editor_paste_material(material)?;
        Ok("FINISHED")
    } },
    slot!("add", supported, |e, _, t, _| {
        let ob = require_active(e, t)?;
        e.append_empty_material_slot(ob)?;
        let count = e.material_slots(ob)?.len();
        e.set_active_material_slot(ob, count - 1)?;
        Ok("FINISHED")
    }),
    slot!("copy", populated, |e, _, t, _| {
        let source = require_active(e, t)?;
        for target in editable_selection(e, t)? {
            if target != source { copy_slots(e, source, target)?; }
        }
        Ok("FINISHED")
    }),
    slot!("remove", removable, |e, _, t, _| {
        let ob = require_active(e, t)?;
        let index = active_index(e, ob)?;
        if index >= e.material_slots(ob)?.len() { return Ok("CANCELLED"); }
        e.remove_material_slot(ob, index)?;
        let count = e.material_slots(ob)?.len();
        if count > 0 { e.set_active_material_slot(ob, index.min(count - 1))?; }
        Ok("FINISHED")
    }),
    slot!("remove_all", removable, |e, _, t, _| {
        for ob in editable_selection(e, t)? {
            if supported_slots(e, ob) { e.clear_materials(ob)?; }
        }
        Ok("FINISHED")
    }),
    slot!("remove_unused", removable, |e, _, t, _| {
        for ob in editable_selection(e, t)? {
            if !supported_slots(e, ob) { continue; }
            let slots = e.material_slots(ob)?;
            if slots.is_empty() { continue; }
            if e.value(ob)?.int("type") != 1 {
                return Err(ShimError::unsupported("removing unused slots on non-mesh objects"));
            }
            let mut used = vec![false; slots.len()];
            for index in e.foreach_get_ints(ob, "polygons", "material_index", 1)? {
                if let Some(value) = used.get_mut(index as usize) { *value = true; }
            }
            for (index, used) in used.into_iter().enumerate().rev() {
                if !used { e.remove_material_slot(ob, index)?; }
            }
        }
        Ok("FINISHED")
    }),
    slot!("assign", supported, |e, _, t, _| assign(e, t)),
    slot!("select", anywhere, |e, _, t, _| select(e, t, true)),
    slot!("deselect", anywhere, |e, _, t, _| select(e, t, false)),
    Op { id: "object.material_slot_move", keys: &["direction"], poll: editable, run: |e, args, t, _| {
        let direction = choice(args, "direction", "UP", &["UP", "DOWN"])?;
        let ob = require_active(e, t)?;
        let index = active_index(e, ob)?;
        let count = e.material_slots(ob)?.len();
        let other = if direction == "DOWN" { index.checked_add(1) } else { index.checked_sub(1) };
        let Some(other) = other.filter(|&i| i < count) else { return Ok("CANCELLED"); };
        e.swap_material_slots(ob, index, other)?;
        Ok("FINISHED")
    } },
];

fn context_material(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    if let Some(material) = t.material { return Ok(material); }
    if !t.area_space(e).is_some_and(|(ty, space)| e.value(space).is_ok_and(|s| match ty {
        4 => s.int("mainb") == 5,
        16 => s.string("tree_idname") == "ShaderNodeTree" && s.int("shaderfrom") == 0,
        _ => false,
    }))
    {
        return Ok(None);
    }
    let Some(object) = t.active(e) else { return Ok(None); };
    Ok(e.material_slots(object)?.get(active_index(e, object)?).copied().flatten())
}

fn supported_slots(e: &NativeEngine, ob: Handle) -> bool { e.value(ob).is_ok_and(|v| matches!(v.int("type"), 1..=5 | 27..=30)) }

/// Select and Deselect define no poll: with nothing to act on they cancel.
fn anywhere(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| supported_slots(e, ob) && e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0))
}

/// `material_slot_remove_poll`: supported, outside edit mode, with a slot to remove.
fn removable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && supported(e, t, mode)
        && t.active(e).is_some_and(|ob| e.material_slots(ob).is_ok_and(|slots| !slots.is_empty()))
}

/// `object_materials_supported_poll`: any mode, a visible object whose slots are writable.
fn supported(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| {
        ba_blend::scene::object_restrict_bits(v) & 1 == 0 && v.ptr("id.override_library") == 0
    }))
}

fn populated(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("actcol") > 0))
}

/// The edit-mode objects a slot operator acts on, each data-block once, with the slot
/// holding the active object's material.
fn edit_objects_with_material(e: &mut NativeEngine, t: &Targets) -> Rna<Vec<(Handle, Handle, i64, usize)>> {
    let Some(active) = t.active(e).filter(|&ob| supported_slots(e, ob)) else { return Ok(Vec::new()); };
    let active_slot = active_index(e, active)?;
    let material = e.material_slots(active)?.get(active_slot).copied().flatten();
    let mut objects = editable_selection(e, t)?;
    if !objects.contains(&active) { objects.push(active); }
    let mut seen = std::collections::HashSet::new();
    let mut found = Vec::new();
    for ob in objects {
        let raw = e.value(ob)?;
        if raw.int("mode") & 1 == 0 || !supported_slots(e, ob) { continue; }
        let ty = raw.int("type");
        let slots = e.material_slots(ob)?;
        let slot = if slots.get(active_slot) == Some(&material) { Some(active_slot) }
            else { slots.iter().position(|&slot| slot == material) };
        let Some(slot) = slot else { continue; };
        let Some(data) = e.ptr(ob, "data")? else { continue; };
        if seen.insert(data) { found.push((ob, data, ty, slot)); }
    }
    Ok(found)
}

fn active_index(e: &NativeEngine, ob: Handle) -> Rna<usize> {
    Ok((e.value(ob)?.int("actcol") - 1).max(0) as usize)
}

pub(super) fn copy_slots(e: &mut NativeEngine, source: Handle, target: Handle) -> Rna<()> {
    if supported_slots(e, source) && supported_slots(e, target) {
        e.copy_material_slots(source, target)?;
        let count = e.material_slots(target)?.len();
        if count > 0 { e.set_active_material_slot(target, active_index(e, source)?.min(count - 1))?; }
    }
    Ok(())
}

fn assign(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let mut finished = false;
    for (_, data, ty, slot) in edit_objects_with_material(e, t)? {
        match ty {
            1 => {
                let selection = e.mesh_edit_selection(data)?;
                let mut materials = e.foreach_get_ints(data, "polygons", "material_index", 1)?;
                let mut any = false;
                let mut changed = false;
                for face in selection.domain_ids(2) {
                    any = true;
                    changed |= materials[face] != slot as i32;
                    materials[face] = slot as i32;
                }
                if changed { e.foreach_set_ints(data, "polygons", "material_index", &materials)?; }
                finished |= any;
            }
            2 | 3 => for handle in e.collection_items(data, "splines")? {
                let mut spline = e.legacy_edit_spline(handle)?;
                if !spline.points.iter().any(|p| p.selected()) { continue; }
                finished = true;
                if spline.material != slot as i64 {
                    spline.material = slot as i64;
                    e.legacy_write_edit_spline(data, Some(handle), &spline, false)?;
                }
            },
            4 => {
                let mut font = e.legacy_font_edit(data)?;
                let selected = font.selection();
                if !selected.is_empty() {
                    for character in &mut font.chars[selected] { character.material = slot as i64; }
                    e.legacy_write_font_edit(data, &font, true)?;
                    finished = true;
                }
            }
            _ => {}
        }
    }
    Ok(if finished { "FINISHED" } else { "CANCELLED" })
}

fn select(e: &mut NativeEngine, t: &Targets, on: bool) -> Rna<&'static str> {
    let mode = e.mesh_select_mode()?;
    let mut finished = false;
    for (_, data, ty, slot) in edit_objects_with_material(e, t)? {
        match ty {
            1 => {
                let values = e.foreach_get_ints(data, "polygons", "material_index", 1)?;
                let topology = e.bmesh_read(data)?;
                let mut selection = e.mesh_edit_selection(data)?;
                for (i, &material) in values.iter().enumerate() {
                    if material == slot as i32 && selection.hidden[2][i] == 0 {
                        finished = true;
                        selection.select_element(&topology, 2, i, on).map_err(|error| ShimError::invalid(error.to_string()))?;
                        if on { selection.history.pop(); }
                    }
                }
                selection.reconcile(&topology, mode);
                e.mesh_write_edit_selection(data, &selection)?;
            }
            2 | 3 => for handle in e.collection_items(data, "splines")? {
                let mut spline = e.legacy_edit_spline(handle)?;
                if spline.material != slot as i64 { continue; }
                let mut any = false;
                for point in spline.points.iter_mut().filter(|p| !p.hidden) {
                    point.select(on);
                    any = true;
                }
                if any {
                    finished = true;
                    e.legacy_write_edit_spline(data, Some(handle), &spline, false)?;
                }
            },
            _ => {}
        }
    }
    Ok(if finished { "FINISHED" } else { "CANCELLED" })
}
