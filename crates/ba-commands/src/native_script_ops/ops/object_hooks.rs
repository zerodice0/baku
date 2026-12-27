use super::{Op, Rna, Targets, object_author::{current_collection, flag, require_active, text}, object_transform::matrix};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use glam::Vec3;
use serde_json::{Map, Value};

const BEZIER: i64 = 1;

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

/// What `object_hook_index_array` hands a hook: the selected point indices, or
/// (mesh only) the active vertex group, plus their centre in object space.
struct Points {
    indices: Vec<i32>,
    group: String,
    center: Vec3,
}

fn points(e: &NativeEngine, object: Handle) -> Rna<Points> {
    let mut indices = Vec::new();
    let mut sum = Vec3::ZERO;
    let mut group = String::new();
    let count;
    match e.value(object)?.int("type") {
        1 => {
            let state = e.mesh_edit_selection(object)?;
            let positions = e.foreach_get_floats(object, "vertices", "co", 3)?;
            let at = |i: usize| Vec3::from_slice(&positions[3 * i..3 * i + 3]);
            for (i, (&selected, &hidden)) in state.flags[0].iter().zip(&state.hidden[0]).enumerate() {
                if selected != 0 && hidden == 0 {
                    indices.push(i as i32);
                    sum += at(i);
                }
            }
            let mut members = indices.len();
            if indices.is_empty() {
                if let Some(active) = usize::try_from(e.vertex_group_active_index(object)?).ok()
                    && let Some(name) = e.mesh_vertex_group_names(object)?.into_iter().nth(active)
                {
                    for (i, weights) in e.mesh_read(object)?.weights.iter().enumerate() {
                        if weights.iter().any(|&(index, w)| index == active as u32 && w > 0.0) {
                            sum += at(i);
                            members += 1;
                        }
                    }
                    group = name;
                }
            }
            count = members;
        }
        2 | 3 => {
            // Bezier points count their two handles as points of their own.
            let mut index = 0;
            for spline in splines(e, object)? {
                let spline = e.legacy_edit_spline(spline)?;
                for point in &spline.points {
                    if spline.kind == BEZIER {
                        for (side, co) in [point.handles[0], point.co, point.handles[1]].into_iter().enumerate() {
                            if point.selection[side] {
                                indices.push(index);
                                sum += co;
                            }
                            index += 1;
                        }
                    } else {
                        if point.selection[0] {
                            indices.push(index);
                            sum += point.co;
                        }
                        index += 1;
                    }
                }
            }
            count = indices.len();
        }
        _ => {
            let data = data(e, object)?;
            for (i, point) in e.value(data)?.array("def").enumerate() {
                if point.int("f1") & 1 != 0 && point.int("hide") == 0 {
                    indices.push(i as i32);
                    sum += Vec3::from_slice(&point.floats::<4>("vec")[..3]);
                }
            }
            count = indices.len();
        }
    }
    if count == 0 { return Err(ShimError::value("Requires selected vertices or active vertex group")); }
    Ok(Points { indices, group, center: sum / count as f32 })
}

fn data(e: &NativeEngine, object: Handle) -> Rna<Handle> {
    e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("object data"))
}

fn splines(e: &NativeEngine, object: Handle) -> Rna<Vec<Handle>> {
    Ok(e.collection_items(data(e, object)?, "splines")?)
}

fn assign(e: &mut NativeEngine, modifier: Handle, points: &Points) -> Rna<()> {
    e.set_hook_vertex_indices(modifier, &points.indices)?;
    e.set_vec(modifier, "center", &points.center.to_array())?;
    Ok(())
}

/// Select the hooked points in the edit data (`object_hook_select`).
fn select(e: &mut NativeEngine, object: Handle, modifier: Handle) -> Rna<()> {
    let members: std::collections::HashSet<usize> = e.get_json(modifier, "vertex_indices")?.as_array().into_iter().flatten()
        .filter_map(|row| row.as_u64().map(|n| n as usize)).collect();
    match e.value(object)?.int("type") {
        1 => {
            let mut state = e.mesh_edit_selection(object)?;
            for &i in &members {
                if i < state.flags[0].len() && state.hidden[0][i] == 0 { state.flags[0][i] = 1; }
            }
            let group = e.get_json(modifier, "vertex_group")?;
            if members.is_empty()
                && let Some(group) = group.as_str().filter(|s| !s.is_empty())
                && let Some(group) = e.mesh_vertex_group_names(object)?.iter().position(|g| g == group)
            {
                for (i, weights) in e.mesh_read(object)?.weights.iter().enumerate() {
                    if state.hidden[0][i] == 0 && weights.iter().any(|&(index, w)| index == group as u32 && w > 0.0) { state.flags[0][i] = 1; }
                }
            }
            let mesh = e.mesh_read(object)?;
            for (i, &[a, b]) in mesh.edges.iter().enumerate() {
                if state.hidden[1][i] == 0 && state.flags[0][a as usize] != 0 && state.flags[0][b as usize] != 0 { state.flags[1][i] = 1; }
            }
            for i in 0..mesh.face_count() {
                if state.hidden[2][i] == 0 && mesh.face_verts(i).is_some_and(|verts| verts.iter().all(|&v| state.flags[0][v as usize] != 0)) { state.flags[2][i] = 1; }
            }
            e.mesh_write_edit_selection(object, &state)?;
        }
        2 | 3 => {
            let curve = data(e, object)?;
            let mut index = 0usize;
            for handle in splines(e, object)? {
                let mut spline = e.legacy_edit_spline(handle)?;
                let bezier = spline.kind == BEZIER;
                let mut changed = false;
                for point in &mut spline.points {
                    for side in 0..if bezier { 3 } else { 1 } {
                        if members.contains(&index) {
                            if bezier { point.selection[side] = true; } else { point.selection = [true; 3]; }
                            changed = true;
                        }
                        index += 1;
                    }
                }
                if changed { e.legacy_write_edit_spline(curve, Some(handle), &spline, false)?; }
            }
        }
        _ => {
            let lattice = data(e, object)?;
            let rows: Vec<_> = e.value(lattice)?.array("def").enumerate()
                .map(|(i, point)| (None, members.contains(&i) || point.int("f1") & 1 != 0)).collect();
            e.lattice_write_edit_points(lattice, &rows)?;
        }
    }
    Ok(())
}

fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, new: bool) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let use_bone = flag(a, "use_bone", false)?;
    let world = matrix(e, object, "matrix_world")?;
    let points = points(e, object)?;
    let mut center = points.center;
    let mut bone = String::new();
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
        let target_world = matrix(e, target, "matrix_world")?;
        let mut anchor = target_world.w_axis.truncate();
        if use_bone {
            let value = e.value(target)?;
            if value.int("type") != 25 { return Err(ShimError::value("Cannot add hook bone for a non armature object")); }
            let active = value.follow("data").and_then(|armature| armature.follow("act_bone")).map(|b| b.string("name").to_owned());
            if let Some(active) = active {
                let head = value.follow("pose").and_then(|pose| pose.list("chanbase").find(|c| c.string("name") == active))
                    .map(|channel| glam::Mat4::from_cols_array(&channel.floats("pose_mat")).w_axis.truncate());
                if let Some(head) = head { anchor = target_world.transform_point3(head); }
                bone = active;
            }
        }
        center = world.inverse().transform_point3(anchor);
        target
    };
    let name = format!("Hook-{}", e.value(target)?.id_name());
    let modifier = e.create_modifier(object, "HOOK", &name)?;
    e.set_ptr(modifier, "object", Some(target))?;
    if !bone.is_empty() { e.set_str(modifier, "subtarget", &bone)?; }
    e.set_hook_vertex_indices(modifier, &points.indices)?;
    if !points.group.is_empty() { e.set_str(modifier, "vertex_group", &points.group)?; }
    e.set_vec(modifier, "center", &center.to_array())?;
    e.reset_hook_bind(modifier)?;
    Ok("FINISHED")
}

enum Change { Assign, Recenter, Remove, Reset, Select }

fn change(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, change: Change) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let name = text(a, "modifier", "")?;
    let modifier = if name.is_empty() {
        e.modifiers(object)?.into_iter().find(|&m| e.value(m).is_ok_and(|v| v.ty()=="HookModifierData"))
    } else { Some(e.find_modifier(object, name)?) };
    let Some(modifier) = modifier else { return Err(ShimError::missing("Could not find hook modifier")); };
    if e.value(modifier)?.ty() != "HookModifierData" { return Err(ShimError::value(format!("modifier={name:?}: expected a Hook modifier"))); }
    match change {
        Change::Remove => e.remove_modifier(object, modifier)?,
        Change::Assign => {
            let points = points(e, object)?;
            assign(e, modifier, &points)?;
        }
        Change::Recenter => {
            let cursor = Vec3::from_array(e.value(e.active_scene()?)?.floats("cursor.location"));
            let center = matrix(e, object, "matrix_world")?.inverse().transform_point3(cursor);
            e.set_vec(modifier, "center", &center.to_array())?;
        }
        Change::Reset => e.reset_hook_bind(modifier)?,
        Change::Select => select(e, object, modifier)?,
    }
    Ok("FINISHED")
}
