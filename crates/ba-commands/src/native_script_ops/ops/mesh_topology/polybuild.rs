use super::{view::{self, Projection}, *};
use ba_core::bmesh::{EditSelection, Mesh};
use glam::Vec2;

#[derive(Clone, Copy)]
pub(super) enum Action { Face, Split, Transform, Delete, Dissolve }

fn active(state: &EditSelection) -> Option<[usize; 2]> { state.history.last().copied() }

fn clear_selection(e: &mut NativeEngine, t: &Targets, active: Handle) -> Rna<()> {
    for ob in edit_objects(e, t)? {
        if ob == active { continue; }
        let mut state = e.mesh_edit_selection(ob)?;
        if state.flags[0].iter().all(|&v| v == 0) { continue; }
        state.flags.iter_mut().for_each(|f| f.fill(0));
        state.history.clear();
        e.mesh_write_edit_selection(ob, &state)?;
    }
    Ok(())
}

fn pick(e: &NativeEngine, t: &Targets, mouse: Vec2) -> Rna<Option<(Handle, [usize; 2])>> {
    let view = Projection::read(e, t)?;
    let clip = view::ViewClip::read(e,t)?;
    let Some((origin,direction,limit))=clip.ray_segment(&view,mouse) else { return Ok(None); };
    let visible = |p:Vec3| (0.0..=limit).contains(&(p-origin).dot(direction)) && clip.contains(p);
    let distance = |p: Vec3| {
        let offset = p - origin;
        (offset - direction * offset.dot(direction)).length_squared()
    };
    let pressed = |key: &str| t.member_value("event").and_then(|v| v.get(key)).and_then(Value::as_bool) == Some(true);
    let delete = pressed("shift") && !pressed("ctrl");
    let mut best = [(f32::INFINITY, None); 3];
    let mut vertex_preferred = false;
    for object in edit_objects(e, t)? {
        let state = e.mesh_edit_selection(object)?;
        let mesh = e.mesh_read_columns(object)?;
        let world = object_world_dmat4(e, object)?.as_mat4();
        let cage=e.object_edit_cage_positions(object,&mesh)?;
        let positions = cage.as_deref().unwrap_or(&mesh.positions);
        let world_pos = |v:i32| world.transform_point3(Vec3::from_array(positions[v as usize]));
        let mut incidence = vec![0u32; mesh.edges.len()];
        for &i in &mesh.corner_edges { incidence[i as usize] += 1; }
        let mut boundary = vec![false; mesh.positions.len()];
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            if incidence[i] != 1 { continue; }
            boundary[a as usize] = true;
            boundary[b as usize] = true;
            if !delete && state.hidden[1][i] == 0 {
                let p=(world_pos(a)+world_pos(b))*0.5;
                if !visible(p) { continue; }
                let score=distance(p);
                if score < best[1].0 { best[1] = (score, Some((object, [1, i]))); }
            }
        }
        for (i, &hidden) in state.hidden[0].iter().enumerate() {
            if hidden != 0 { continue; }
            let p = world_pos(i as i32);
            if !visible(p) { continue; }
            let score = distance(p);
            if score < best[0].0 {
                vertex_preferred = (!delete && !boundary[i]) || view.screen(p).distance_squared(mouse) < 35.0 * 35.0;
                best[0] = (score, Some((object, [0, i])));
            }
        }
        if delete {
            for (i, span) in mesh.face_offsets.windows(2).enumerate() {
                if state.hidden[2][i] != 0 { continue; }
                let face = &mesh.corner_verts[span[0] as usize..span[1] as usize];
                let center=face.iter().map(|&v| world_pos(v)).sum::<Vec3>()/face.len() as f32;
                if !visible(center) { continue; }
                let score=distance(center);
                if score < best[2].0 { best[2] = (score, Some((object, [2, i]))); }
            }
        }
    }
    Ok(if vertex_preferred { best[0].1 } else { best[if delete { 2 } else { 1 }].1 })
}

fn select_element(state: &mut EditSelection, mesh: &Mesh, element: [usize; 2], mode: u8) {
    state.flags.iter_mut().for_each(|f| f.fill(0));
    let [domain, index] = element;
    match domain {
        0 => state.flags[0][index] = 1,
        1 => {
            for v in mesh.edges[index] { state.flags[0][v] = 1; }
            state.flags[1][index] = 1;
        }
        _ => {
            let face = &mesh.faces[index];
            for c in &face.corners { state.flags[0][c.vertex] = 1; }
            let uses = mesh.edit_edge_uses();
            for (i, &[a, b]) in mesh.edges.iter().enumerate() {
                if uses.get(&[a.min(b), a.max(b)]).is_some_and(|row| row.iter().any(|&(i, _)| i == index)) {
                    state.flags[1][i] = 1;
                }
            }
            state.flags[2][index] = 1;
        }
    }
    state.history.clear();
    state.history.push(element);
    state.reconcile(mesh, mode);
}

pub(super) fn apply(e: &mut NativeEngine, k: &Kw, t: &Targets, action: Action) -> Rna<&'static str> {
    let Some(mouse) = view::mouse(t, false) else { return Ok("PASS_THROUGH"); };
    let active_object = t.active(e).ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let tool = view::active_tool(e, t, 0).is_some_and(|tool| tool.string("idname") == "builtin.poly_build");
    let picked = if tool { pick(e, t, mouse)? } else { None };
    let ob = picked.map_or(active_object, |(object, _)| object);
    let mut mesh = e.bmesh_read(ob)?;
    let mut state = e.mesh_edit_selection(ob)?;
    let element = if tool { picked.map(|(_, hit)| hit) } else { active(&state) };
    let mut mode = e.mesh_select_mode()?;
    if !matches!(action, Action::Dissolve) && mode & 1 == 0 {
        mode |= 1;
        e.mesh_set_select_mode(mode)?;
    }
    match action {
        Action::Transform => {
            let Some(element) = element else { return Ok("CANCELLED"); };
            select_element(&mut state, &mesh, element, mode);
            clear_selection(e, t, ob)?;
            e.mesh_write_edit_selection(ob, &state)?;
        }
        Action::Face | Action::Split => {
            if matches!(action, Action::Split) {
                match element {
                    Some([0, _]) => return Ok("FINISHED"),
                    Some([1, _]) => {},
                    _ => return Ok("PASS_THROUGH"),
                }
            }
            let projection = Projection::read(e, t)?;
            let world = object_world_dmat4(e, ob)?.as_mat4();
            let inverse = world.inverse();
            if !inverse.is_finite() { return Err(ShimError::invalid("singular object transform")); }
            let center = match element {
                Some([0, index]) => {
                    let p = mesh.positions[index];
                    if mesh.polybuild_vertex_pair(&state, index).is_some() { world.transform_point3(p) } else { p }
                }
                Some([1, index]) => {
                    let [a, b] = mesh.edges[index];
                    world.transform_point3((mesh.positions[a] + mesh.positions[b]) * 0.5)
                }
                _ => world.transform_point3(view::cursor(e, t)?),
            };
            let position = inverse.transform_point3(projection.at_depth(mouse, center));
            let (v, clear) = if matches!(action, Action::Split) {
                let [_, i] = element.unwrap();
                let [a, b] = mesh.edges[i];
                let offset = mesh.positions[b] - mesh.positions[a];
                let t = if offset.length_squared() != 0.0 { offset.dot(position - mesh.positions[a]) / offset.length_squared() } else { 0.0 };
                (mesh.split_editor_edge(i, a, t.clamp(0.0, 1.0), position), true)
            } else { mesh.polybuild_face(&state, element, position, flag(k, "create_quads", true)?) };
            let mut after = EditSelection::from_mesh(&mesh);
            after.active_face = state.active_face;
            if !clear {
                for (dst, src) in after.flags.iter_mut().zip(&state.flags) { dst[..src.len()].copy_from_slice(src); }
                after.flags[0][v] = 1;
                after.history = state.history;
                after.history.push([0, v]);
                after.reconcile(&mesh, mode);
            } else {
                select_element(&mut after, &mesh, [0, v], mode);
                clear_selection(e, t, ob)?;
            }
            e.mesh_write_edit_geometry(ob, mesh, &after, false)?;
        }
        Action::Delete | Action::Dissolve => {
            let Some([domain, index]) = element else { return Ok("CANCELLED"); };
            let before = [mesh.positions.len(), mesh.edges.len(), mesh.faces.len()];
            state.attach(&mut mesh);
            if !mesh.polybuild_remove(domain, index, matches!(action, Action::Dissolve)).map_err(|err| ShimError::invalid(err.to_string()))? {
                return Ok("CANCELLED");
            }
            if before == [mesh.positions.len(), mesh.edges.len(), mesh.faces.len()] { return Ok("CANCELLED"); }
            let mut after = EditSelection::from_mesh(&mesh);
            if matches!(action, Action::Dissolve) {
                after.flags.iter_mut().for_each(|f| f.fill(0));
                clear_selection(e, t, ob)?;
            }
            e.mesh_write_edit_geometry(ob, mesh, &after, false)?;
        }
    }
    if ob != active_object {
        let layer = e.view_layer()?;
        e.set_view_layer_active_object(layer, Some(ob))?;
    }
    Ok("FINISHED")
}

pub(super) fn drag(e: &mut NativeEngine, k: &Kw, t: &Targets, action: Action, extrude: bool) -> Rna<&'static str> {
    let empty = Kw::new();
    let name = match action {
        Action::Face => "MESH_OT_polybuild_face_at_cursor",
        Action::Split => "MESH_OT_polybuild_split_at_cursor",
        _ => "MESH_OT_polybuild_transform_at_cursor",
    };
    let props = nested(k, name, &empty)?;
    let translate = nested(k, "TRANSFORM_OT_translate", &empty)?;
    let extrude = extrude.then(|| nested(k, "MESH_OT_extrude_edges_indiv", &empty)).transpose()?;
    compound_edit(e, |e| {
        if view::mouse(t,false).is_some() {
            let result = apply(e, props, t, action)?;
            if result != "FINISHED" { return Ok(result); }
        }
        if let Some(props) = extrude {
            let result = super::super::mesh_edit::run_edit(e, "extrude_edges_indiv", props, t, &mut Vec::new())?;
            if result != "FINISHED" { return Ok(result); }
        }
        drag_translation(e, translate, t)
    })
}
