use super::{Op, Rna, Targets, object_author::{current_collection, flag, require_active, text}, object_transform::matrix};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use glam::Vec3;
use serde_json::{Map, Value};

macro_rules! hook {
    ($name:literal, $keys:expr, $run:expr) => { Op { id: concat!("object.hook_", $name), keys: $keys, poll: edit, run: $run } };
}

pub(super) const OPS: &[Op] = &[
    hook!("add_newob", &[], |e, a, t, _| add(e, a, t, true)),
    hook!("add_selob", &["use_bone"], |e, a, t, _| add(e, a, t, false)),
    hook!("assign", &["modifier"], |e, a, t, _| change(e, a, t, Change::Assign)),
    hook!("recenter", &["modifier"], |e, a, t, _| change(e, a, t, Change::Recenter)),
    hook!("remove", &["modifier"], |e, a, t, _| change(e, a, t, Change::Remove)),
    hook!("reset", &["modifier"], |e, a, t, _| change(e, a, t, Change::Reset)),
    hook!("select", &["modifier"], |e, a, t, _| change(e, a, t, Change::Select)),
];

fn edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| matches!(v.int("type"), 1..=3 | 22) && v.ptr("id.lib") == 0))
}

fn object(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    let object = require_active(e, t)?;
    if e.value(object)?.int("type") != 1 { return Err(ShimError::unsupported("only mesh Edit Mode hooks are supported")); }
    Ok(object)
}

fn indices(e: &NativeEngine, object: Handle) -> Rna<(Vec<i32>, Vec3)> {
    let state = e.mesh_edit_selection(object)?;
    let positions = e.foreach_get_floats(object, "vertices", "co", 3)?;
    let mut center = Vec3::ZERO;
    let mut indices = Vec::new();
    for (i, (&selected, &hidden)) in state.flags[0].iter().zip(&state.hidden[0]).enumerate() {
        if selected != 0 && hidden == 0 {
            indices.push(i as i32);
            center += Vec3::from_slice(&positions[3*i..3*i+3]);
        }
    }
    if indices.is_empty() { return Err(ShimError::value("Requires selected vertices or active vertex group")); }
    center /= indices.len() as f32;
    Ok((indices, center))
}

fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, new: bool) -> Rna<&'static str> {
    let object = object(e, t)?;
    let bone = flag(a, "use_bone", false)?;
    let world = matrix(e, object, "matrix_world")?;
    let (indices, mut center) = indices(e, object)?;
    let target = if new {
        let collection = current_collection(e)?;
        let empty = e.create_unlinked_object("Empty", None)?;
        e.link_object(collection, empty)?;
        e.set_vec(empty, "location", &world.transform_point3(center).to_array())?;
        e.select(&[empty], Some(object))?;
        empty
    } else {
        let Some(target) = t.selected(e)?.into_iter().find(|&other| other != object) else {
            return Err(ShimError::value("Cannot add hook with no other selected objects"));
        };
        if bone { return Err(ShimError::unsupported("use_bone=true: selecting an active target bone is not supported")); }
        center = world.inverse().transform_point3(matrix(e, target, "matrix_world")?.w_axis.truncate());
        target
    };
    let name = format!("Hook-{}", e.value(target)?.id_name());
    let modifier = e.create_modifier(object, "HOOK", &name)?;
    e.set_ptr(modifier, "object", Some(target))?;
    e.set_hook_vertex_indices(modifier, &indices)?;
    e.set_vec(modifier, "center", &center.to_array())?;
    Ok("FINISHED")
}

enum Change { Assign, Recenter, Remove, Reset, Select }

fn change(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, change: Change) -> Rna<&'static str> {
    let object = object(e, t)?;
    let name = text(a, "modifier", "")?;
    let modifier = if name.is_empty() {
        e.modifiers(object)?.into_iter().find(|&m| e.value(m).is_ok_and(|v| v.ty()=="HookModifierData"))
    } else { Some(e.find_modifier(object, name)?) };
    let Some(modifier) = modifier else { return Err(ShimError::missing("Could not find hook modifier")); };
    if e.value(modifier)?.ty() != "HookModifierData" { return Err(ShimError::value(format!("modifier={name:?}: expected a Hook modifier"))); }
    match change {
        Change::Remove => e.remove_modifier(object, modifier)?,
        Change::Assign => {
            let (indices, center) = indices(e, object)?;
            e.set_hook_vertex_indices(modifier, &indices)?;
            e.set_vec(modifier, "center", &center.to_array())?;
        }
        Change::Recenter => {
            let cursor = Vec3::from_array(e.value(e.active_scene()?)?.floats("cursor.location"));
            let center = matrix(e, object, "matrix_world")?.inverse().transform_point3(cursor);
            e.set_vec(modifier, "center", &center.to_array())?;
        }
        Change::Reset => e.reset_hook_bind(modifier)?,
        Change::Select => {
            let mut state = e.mesh_edit_selection(object)?;
            let members = e.get_json(modifier, "vertex_indices")?;
            if let Some(members) = members.as_array() {
                for row in members {
                    if let Some(i) = row.as_u64().map(|n| n as usize).filter(|&i| i < state.flags[0].len() && state.hidden[0][i] == 0) {
                        state.flags[0][i] = 1;
                    }
                }
            }
            let group = e.get_json(modifier, "vertex_group")?;
            if let Some(group) = group.as_str().filter(|s| !s.is_empty()) {
                let group = e.mesh_vertex_group_names(object)?.iter().position(|g| g == group);
                if let Some(group) = group {
                    for (i, weights) in e.mesh_read(object)?.weights.iter().enumerate() {
                        if state.hidden[0][i] == 0 && weights.iter().any(|&(index, w)| index == group as u32 && w > 0.0) { state.flags[0][i] = 1; }
                    }
                }
            }
            let mesh = e.mesh_read(object)?;
            for (i, &[a,b]) in mesh.edges.iter().enumerate() {
                if state.hidden[1][i] == 0 && state.flags[0][a as usize] != 0 && state.flags[0][b as usize] != 0 { state.flags[1][i] = 1; }
            }
            for i in 0..mesh.face_count() {
                if state.hidden[2][i] == 0 && mesh.face_verts(i).is_some_and(|verts| verts.iter().all(|&v| state.flags[0][v as usize] != 0)) { state.flags[2][i] = 1; }
            }
            e.mesh_write_edit_selection(object, &state)?;
        }
    }
    Ok("FINISHED")
}
