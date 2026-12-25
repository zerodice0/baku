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
    }, run: |e, _, t, _| {
        let Some(material) = context_material(e, t)? else { return Ok("CANCELLED") };
        e.editor_paste_material(material)?;
        Ok("FINISHED")
    } },
    slot!("add", editable, |e, _, t, _| {
        let ob = require_active(e, t)?;
        e.append_empty_material_slot(ob)?;
        let count = e.material_slots(ob)?.len();
        e.set_active_material_slot(ob, count - 1)?;
        Ok("FINISHED")
    }),
    slot!("copy", object_mode, |e, _, t, _| {
        let source = require_active(e, t)?;
        for target in editable_selection(e, t)? {
            if target != source { copy_slots(e, source, target)?; }
        }
        Ok("FINISHED")
    }),
    slot!("remove", object_mode, |e, _, t, _| {
        let ob = require_active(e, t)?;
        let index = active_index(e, ob)?;
        if index >= e.material_slots(ob)?.len() { return Ok("CANCELLED"); }
        e.remove_material_slot(ob, index)?;
        let count = e.material_slots(ob)?.len();
        if count > 0 { e.set_active_material_slot(ob, index.min(count - 1))?; }
        Ok("FINISHED")
    }),
    slot!("remove_all", object_mode, |e, _, t, _| {
        for ob in editable_selection(e, t)? {
            if supported_slots(e, ob) { e.clear_materials(ob)?; }
        }
        Ok("FINISHED")
    }),
    slot!("remove_unused", object_mode, |e, _, t, _| {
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
    slot!("assign", edit_mesh, |e, _, t, _| assign(e, t)),
    slot!("select", edit_mesh, |e, _, t, _| select(e, t, true)),
    slot!("deselect", edit_mesh, |e, _, t, _| select(e, t, false)),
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
    let Some(object) = t.active(e) else { return Ok(None); };
    Ok(e.material_slots(object)?.get(active_index(e, object)?).copied().flatten())
}

fn supported_slots(e: &NativeEngine, ob: Handle) -> bool { e.value(ob).is_ok_and(|v| matches!(v.int("type"), 1..=5 | 27 | 29)) }

fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| supported_slots(e, ob) && e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0))
}

fn object_mode(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode != "EDIT" && editable(e, t, mode)
}

fn edit_mesh(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && editable(e, t, mode)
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
    let active = require_active(e, t)?;
    let mut objects = editable_selection(e, t)?;
    if !objects.contains(&active) { objects.push(active); }
    let mut seen = std::collections::HashSet::new();
    for ob in objects {
        let raw = e.value(ob)?;
        if raw.int("mode") != 1 { continue; }
        if raw.int("type") != 1 { return Err(ShimError::unsupported("material slot assignment on non-mesh objects")); }
        let Some(mesh) = e.ptr(ob, "data")? else { continue; };
        if !seen.insert(mesh) { continue; }
        let index = active_index(e, ob)?;
        if index >= e.material_slots(ob)?.len() { continue; }
        let selection = e.mesh_edit_selection(mesh)?;
        let mut materials = e.foreach_get_ints(mesh, "polygons", "material_index", 1)?;
        let mut changed = false;
        for face in selection.domain_ids(2) {
            changed |= materials[face] != index as i32;
            materials[face] = index as i32;
        }
        if changed { e.foreach_set_ints(mesh, "polygons", "material_index", &materials)?; }
    }
    Ok("FINISHED")
}

fn select(e: &mut NativeEngine, t: &Targets, on: bool) -> Rna<&'static str> {
    let active = require_active(e, t)?;
    let mut objects = editable_selection(e, t)?;
    if !objects.contains(&active) { objects.push(active); }
    let mode = e.mesh_select_mode()?;
    let mut seen = std::collections::HashSet::new();
    for ob in objects {
        let raw = e.value(ob)?;
        if raw.int("mode") != 1 { continue; }
        if raw.int("type") != 1 { return Err(ShimError::unsupported("material slot selection on non-mesh objects")); }
        let Some(mesh) = e.ptr(ob, "data")? else { continue; };
        if !seen.insert(mesh) { continue; }
        let index = active_index(e, ob)? as i32;
        let values = e.foreach_get_ints(mesh, "polygons", "material_index", 1)?;
        let topology = e.bmesh_read(mesh)?;
        let mut selection = e.mesh_edit_selection(mesh)?;
        for (i, &material) in values.iter().enumerate() {
            if material == index && selection.hidden[2][i] == 0 {
                selection.select_element(&topology, 2, i, on).map_err(|error| ShimError::invalid(error.to_string()))?;
                if on { selection.history.pop(); }
            }
        }
        selection.reconcile(&topology, mode);
        e.mesh_write_edit_selection(mesh, &selection)?;
    }
    Ok("FINISHED")
}
