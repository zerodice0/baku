use super::*;
use super::mesh_edit::{edit_objects, edit_poll, json_vec, object_world_dmat4};
use super::object_author::flag;
use ba_core::bmesh::{relax_selected_edges, space_selected_edges};
use glam::{DVec3, Vec3};

mod attributes;
mod extrude;
mod knife;
mod polybuild;
pub(super) mod primitive;
mod suzanne;
pub(super) mod view;

type Kw = Map<String, Value>;

pub(super) const RUN_OPS: &[RunOp] = &[];

macro_rules! polybuild_op {
    ($name:literal, $kind:ident $(, $key:literal)*) => {
        Op { id: concat!("mesh.polybuild_", $name), keys: &[$($key,)* "mirror",
            "use_proportional_edit", "proportional_edit_falloff", "proportional_size",
            "use_proportional_connected", "use_proportional_projected", "release_confirm", "use_accurate"],
            poll: view::edit_view_poll, run: |e, k, t, _| polybuild::apply(e, k, t, polybuild::Action::$kind) }
    };
}

pub(super) const OPS: &[Op] = &[
    Op { id: "geometry.geometry_randomization", keys: &["value"], poll: |_, _, _| true, run: |e, k, _, _| {
        e.set_geometry_randomization(flag(k, "value", false)?)?;
        Ok("FINISHED")
    } },
    Op { id: "mesh.attribute_set", keys: &["value_float", "value_float_vector_2d", "value_float_vector_3d", "value_float_vector_4d", "value_int", "value_int_vector_2d", "value_color", "value_bool"], poll: attributes::poll, run: |e, k, t, _| attributes::set(e, k, t) },
    Op { id: "mesh.colors_rotate", keys: &["use_ccw"], poll: edit_poll, run: |e, k, t, _| attributes::colors(e, k, t, false) },
    Op { id: "mesh.colors_reverse", keys: &[], poll: edit_poll, run: |e, k, t, _| attributes::colors(e, k, t, true) },
    Op { id: "mesh.beautify_fill", keys: &["angle_limit"], poll: edit_poll, run: |e, k, t, _| beautify(e, k, t) },
    Op { id: "mesh.relax_edge_loops", keys: &["iterations", "even_spacing", "interpolation"], poll: edit_poll, run: |e, k, t, _| edge_loops(e, k, t, true) },
    Op { id: "mesh.space_edge_loops_evenly", keys: &["factor", "interpolation", "lock"], poll: edit_poll, run: |e, k, t, _| edge_loops(e, k, t, false) },
    Op { id: "mesh.curve_edge_loops_between_selected", keys: &["factor", "clamp_elevation", "extend_loop", "regular", "lock", "interpolation"], poll: edit_poll, run: |e, k, t, _| curve_loops(e, k, t) },
    Op { id: "mesh.dupli_extrude_cursor", keys: &["rotate_source"], poll: view::edit_region_poll, run: |e, k, t, _| extrude::to_cursor(e, k, t) },
    Op { id: "mesh.fit_edge_loops_to_annotation", keys: &["factor", "method", "delete_strokes", "lock"], poll: edit_poll, run: |e, k, t, _| fit_annotation(e, k, t) },
    Op { id: "mesh.face_split_by_edges", keys: &[], poll: edit_poll, run: |e, _, t, _| face_split(e, t) },
    Op { id: "mesh.intersect", keys: &["mode", "separate_mode", "threshold", "solver"], poll: edit_poll, run: |e, k, t, r| intersect(e, k, t, r, false) },
    Op { id: "mesh.intersect_boolean", keys: &["operation", "use_swap", "use_self", "threshold", "solver"], poll: edit_poll, run: |e, k, t, r| intersect(e, k, t, r, true) },
    Op { id: "mesh.knife_tool", keys: &["use_occlude_geometry", "only_selected", "xray", "visible_measurements", "angle_snapping", "angle_snapping_increment", "wait_for_input"], poll: view::edit_view_poll, run: |e, k, t, _| knife::tool(e, k, t) },
    Op { id: "mesh.knife_project", keys: &["cut_through"], poll: view::edit_region_poll, run: knife::project },
    Op { id: "mesh.reorder_vertices_spatial", keys: &[], poll: mesh_poll, run: |e, _, t, _| reorder(e, t) },
    Op { id: "mesh.rip", keys: &["use_fill", "mirror", "use_proportional_edit", "proportional_edit_falloff", "proportional_size", "use_proportional_connected", "use_proportional_projected", "release_confirm", "use_accurate"], poll: view::edit_view_poll, run: |e, k, t, _| rip(e, k, t) },
    Op { id: "mesh.rip_move", keys: &["MESH_OT_rip", "TRANSFORM_OT_translate"], poll: view::edit_view_poll, run: |e, k, t, _| rip_move(e, k, t) },
    Op { id: "mesh.rip_edge", keys: &["location", "direction"], poll: view::edit_view_poll, run: |e, k, t, _| rip_edge(e, k, t) },
    Op { id: "mesh.rip_edge_move", keys: &["MESH_OT_rip_edge", "TRANSFORM_OT_translate"], poll: view::edit_view_poll, run: |e, k, t, _| rip_edge_move(e, k, t) },
    Op { id: "mesh.primitive_cube_add_gizmo", keys: &["calc_uvs", "enter_editmode", "align", "location", "rotation", "scale", "matrix"], poll: view::edit_view_poll, run: |e, k, t, _| cube_gizmo(e, k, t) },
    polybuild_op!("transform_at_cursor", Transform),
    polybuild_op!("delete_at_cursor", Delete),
    polybuild_op!("face_at_cursor", Face, "create_quads"),
    polybuild_op!("split_at_cursor", Split),
    Op { id: "mesh.polybuild_dissolve_at_cursor", keys: &[], poll: view::edit_view_poll, run: |e, k, t, _| polybuild::apply(e, k, t, polybuild::Action::Dissolve) },
    Op { id: "mesh.polybuild_face_at_cursor_move", keys: &["MESH_OT_polybuild_face_at_cursor", "TRANSFORM_OT_translate"], poll: view::edit_view_poll, run: |e, k, t, _| polybuild::drag(e, k, t, polybuild::Action::Face, false) },
    Op { id: "mesh.polybuild_split_at_cursor_move", keys: &["MESH_OT_polybuild_split_at_cursor", "TRANSFORM_OT_translate"], poll: view::edit_view_poll, run: |e, k, t, _| polybuild::drag(e, k, t, polybuild::Action::Split, false) },
    Op { id: "mesh.polybuild_transform_at_cursor_move", keys: &["MESH_OT_polybuild_transform_at_cursor", "TRANSFORM_OT_translate"], poll: view::edit_view_poll, run: |e, k, t, _| polybuild::drag(e, k, t, polybuild::Action::Transform, false) },
    Op { id: "mesh.polybuild_extrude_at_cursor_move", keys: &["MESH_OT_polybuild_transform_at_cursor", "MESH_OT_extrude_edges_indiv", "TRANSFORM_OT_translate"], poll: view::edit_view_poll, run: |e, k, t, _| polybuild::drag(e, k, t, polybuild::Action::Transform, true) },
    Op { id: "transform.skin_resize", keys: &["value", "orient_type", "orient_matrix", "orient_matrix_type", "constraint_axis", "use_proportional_edit", "proportional_edit_falloff", "proportional_size", "use_proportional_connected", "use_proportional_projected", "mirror", "snap", "snap_elements", "use_snap_project", "snap_target", "use_snap_self", "use_snap_edit", "use_snap_nonedit", "use_snap_selectable", "snap_point", "release_confirm", "use_accurate"], poll: edit_poll, run: |e, k, t, _| super::transform::skin_resize(e, k, t) },
    Op { id: "transform.bend", keys: &["value", "mirror", "use_proportional_edit", "proportional_edit_falloff", "proportional_size", "use_proportional_connected", "use_proportional_projected", "snap", "gpencil_strokes", "center_override", "release_confirm", "use_accurate"], poll: view::view_region_poll, run: |e, k, t, _| bend(e, k, t) },
    Op { id: "transform.from_gizmo", keys: &[], poll: |_, t, _| t.region.is_some(), run: |e, _, t, _| transform_from_gizmo(e, t) },
];

fn nested<'a>(k: &'a Kw, key: &str, empty: &'a Kw) -> Rna<&'a Kw> {
    k.get(key).map_or(Ok(empty), |value| value.as_object().ok_or_else(|| ShimError::value(format!("'{key}' expects operator properties"))))
}

fn compound_edit(
    e: &mut NativeEngine,
    apply: impl FnOnce(&mut NativeEngine) -> Rna<&'static str>,
) -> Rna<&'static str> {
    enum Aborted {
        Status(&'static str),
        Error(ShimError),
    }
    match e.transaction_with(|e| match apply(e).map_err(Aborted::Error)? {
        "FINISHED" => Ok("FINISHED"),
        status => Err(Aborted::Status(status)),
    }, Aborted::Error) {
        Ok(status) | Err(Aborted::Status(status)) => Ok(status),
        Err(Aborted::Error(error)) => Err(error),
    }
}

fn transform_call(e: &mut NativeEngine, id: &str, params: &Kw, t: &Targets) -> Rna<&'static str> {
    let op = super::transform::OPS.iter().find(|op| op.id == id).unwrap();
    (op.run)(e, params, t, &mut Vec::new())
}

fn drag_translation(e: &mut NativeEngine, params: &Kw, t: &Targets) -> Rna<&'static str> {
    if params.contains_key("value") || t.member_value("event").is_none() {
        return transform_call(e, "transform.translate", params, t);
    }
    let (start, end) = view::mouse(t, false).zip(view::mouse(t, true))
        .ok_or_else(|| ShimError::missing("translate value or a complete drag event"))?;
    let Some(center) = transform_center(e, t, true)? else { return Ok("CANCELLED"); };
    let projection = view::Projection::read(e, t)?;
    let delta = projection.at_depth(end, center) - projection.at_depth(start, center);
    let mut params = params.clone();
    params.insert("value".into(), serde_json::json!(delta.to_array()));
    transform_call(e, "transform.translate", &params, t)
}

fn transform_center(e: &NativeEngine, t: &Targets, edit: bool) -> Rna<Option<Vec3>> {
    let pivot = e.value(t.scene(e)?)?.follow("toolsettings").map_or(3, |v| v.int("transform_pivot_point"));
    if pivot == 1 { return view::cursor(e, t).map(Some); }
    let mut sum = Vec3::ZERO;
    let mut lo = Vec3::splat(f32::MAX);
    let mut hi = -lo;
    let mut count = 0;
    let mut add = |p: Vec3| { sum += p; lo = lo.min(p); hi = hi.max(p); count += 1; };
    if edit {
        for o in edit_objects(e, t)? {
            let state = e.mesh_edit_selection(o)?;
            if state.domain_ids(0).next().is_none() { continue; }
            let world = object_world_dmat4(e, o)?.as_mat4();
            if pivot == 4 && t.active(e) == Some(o) && let Some(&[d, i]) = state.history.last() {
                let mesh = e.bmesh_read(o)?;
                let local = match d {
                    0 => mesh.positions[i],
                    1 => mesh.edges[i].iter().map(|&v| mesh.positions[v]).sum::<Vec3>() * 0.5,
                    _ => mesh.faces[i].corners.iter().map(|c| mesh.positions[c.vertex]).sum::<Vec3>()
                        / mesh.faces[i].corners.len() as f32,
                };
                return Ok(Some(world.transform_point3(local)));
            }
            let points = e.foreach_get_floats(o, "vertices", "co", 3)?;
            let points = points.as_chunks::<3>().0;
            for v in state.domain_ids(0) { add(world.transform_point3(Vec3::from_array(points[v]))); }
        }
    } else {
        if pivot == 4 && let Some(o) = t.active(e) {
            return object_world_dmat4(e, o).map(|m| Some(m.w_axis.truncate().as_vec3()));
        }
        for o in t.selected(e)? { add(object_world_dmat4(e, o)?.w_axis.truncate().as_vec3()); }
    }
    Ok((count != 0).then(|| if pivot == 0 { (lo + hi) * 0.5 } else { sum / count as f32 }))
}

fn transform_from_gizmo(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let mode = t.active(e).and_then(|o| e.value(o).ok()).map_or(0, |v| v.int("mode"));
    let tool_mode = match mode { 1 => 0, 0 => 16, _ => return Ok("PASS_THROUGH") };
    let Some(tool) = view::active_tool(e, t, tool_mode).filter(|v| v.string("idname") == "builtin.transform") else {
        return Ok("PASS_THROUGH");
    };
    let action = tool.follow("properties")
        .and_then(|root| root.list("data.group").find(|p| p.string("name") == "VIEW3D_GGT_xform_gizmo"))
        .and_then(|group| group.list("data.group").find(|p| p.string("name") == "drag_action"))
        .map_or(1, |p| p.int("data.val"));
    if !(action == 1 || action == 2 || action == 4) { return Ok("PASS_THROUGH"); }
    let Some((start, end)) = view::mouse(t, false).zip(view::mouse(t, true)) else {
        return Ok("PASS_THROUGH");
    };
    let Some(center) = transform_center(e, t, mode == 1)? else { return Ok("CANCELLED"); };
    let projection = view::Projection::read(e, t)?;
    let mut params = Kw::new();
    let screen_center = projection.screen(center);
    let initial = start - screen_center;
    let final_pos = end - screen_center;
    let id = match action {
        1 => {
            let delta = projection.at_depth(end, center) - projection.at_depth(start, center);
            params.insert("value".into(), serde_json::json!(delta.to_array()));
            "transform.translate"
        }
        2 => {
            params.insert("value".into(), serde_json::json!(initial.perp_dot(final_pos).atan2(initial.dot(final_pos))));
            params.insert("orient_matrix".into(), serde_json::json!(projection.orientation()));
            params.insert("center_override".into(), serde_json::json!(center.to_array()));
            "transform.rotate"
        }
        _ => {
            let len = initial.length();
            let scale = if len == 0.0 { 1.0 } else { final_pos.length() / len };
            params.insert("value".into(), serde_json::json!([scale, scale, scale]));
            params.insert("center_override".into(), serde_json::json!(center.to_array()));
            "transform.resize"
        }
    };
    transform_call(e, id, &params, t)
}

fn mesh_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|object| e.value(object).is_ok_and(|ob| ob.int("type") == 1))
}

fn reorder(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let ob = t.active(e).ok_or_else(|| ShimError::missing("no active mesh"))?;
    let mut mesh = e.bmesh_read(ob)?;
    if mesh.faces.is_empty() || mesh.positions.is_empty() { return Ok("CANCELLED"); }
    let mut state = e.mesh_edit_selection(ob)?;
    if mesh.reorder_edit_mesh_spatially(&mut state) { e.mesh_write_edit_geometry(ob, mesh, &state, false)?; }
    Ok("FINISHED")
}

fn beautify(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let pi = std::f64::consts::PI;
    let angle = number(k, "angle_limit", pi, 0.0, pi)?;
    for ob in edit_objects(e, t)? {
        let mut state = e.mesh_edit_selection(ob)?;
        if state.domain_ids(2).next().is_none() { continue; }
        let mut mesh = e.bmesh_read(ob)?;
        if mesh.beautify_edit_triangles(&mut state, angle) { e.mesh_write_edit_geometry(ob, mesh, &state, false)?; }
    }
    Ok("FINISHED")
}

fn lock_axes(k: &Kw) -> Rna<[bool; 3]> {
    k.get("lock").map_or(Ok([false; 3]), |value| serde_json::from_value(value.clone())
        .map_err(|_| ShimError::value("'lock' expects three booleans")))
}

fn edge_loops(e: &mut NativeEngine, k: &Kw, t: &Targets, relax: bool) -> Rna<&'static str> {
    let cubic = choice(k, "interpolation", "CUBIC", &["CUBIC", "LINEAR"])? == "CUBIC";
    let iterations = count(k, "iterations", 1, 1, 25)?;
    let regular = flag(k, "even_spacing", true)?;
    let factor = number(k, "factor", 1.0, 0.0, 1.0)?;
    let lock = lock_axes(k)?;
    let mut changed = false;
    for ob in edit_objects(e, t)? {
        let selection = e.mesh_edit_selection(ob)?;
        if selection.domain_ids(2).next().is_some() { continue; }
        let selected: Vec<_> = selection.domain_ids(1).collect();
        if selected.len() < 2 { continue; }
        let mut flat = e.foreach_get_floats(ob, "vertices", "co", 3)?;
        let positions = flat.as_chunks_mut::<3>().0;
        let edges = e.foreach_get_ints(ob, "edges", "vertices", 2)?;
        let edges = edges.as_chunks::<2>().0;
        if relax {
            relax_selected_edges(positions, edges, &selected, cubic, iterations, regular);
        } else if !space_selected_edges(positions, edges, &selected, cubic, factor, lock) {
            continue;
        }
        e.foreach_set_floats(ob, "vertices", "co", positions.as_flattened())?;
        changed = true;
    }
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}

fn curve_loops(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    use ba_core::bmesh::{CurveOptions, Elevation, curve_selected_loops};
    let interpolation = choice(k, "interpolation", "CUBIC", &["CUBIC", "LINEAR"])?;
    let elevation = match choice(k, "clamp_elevation", "NONE", &["NONE", "RAISE", "LOWER"])? {
        "RAISE" => Elevation::Raise, "LOWER" => Elevation::Lower, _ => Elevation::None,
    };
    let factor = number(k, "factor", 1.0, 0.0, 1.0)?;
    let lock = lock_axes(k)?;
    let extend = flag(k, "extend_loop", false)?;
    let regular = flag(k, "regular", true)?;
    let mut done = false;
    for ob in edit_objects(e, t)? {
        let selection = e.mesh_edit_selection(ob)?;
        if selection.domain_ids(0).next().is_none() { continue; }
        let mut mesh = e.mesh_read_columns(ob)?;
        curve_selected_loops(&mut mesh, &selection, CurveOptions {
            cubic: interpolation == "CUBIC", extend, regular, factor, lock, elevation,
        });
        e.foreach_set_floats(ob, "vertices", "co", mesh.positions.as_flattened())?;
        done = true;
    }
    Ok(if done { "FINISHED" } else { "CANCELLED" })
}

fn fit_annotation(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    use ba_core::bmesh::AnnotationFit;
    let method = match choice(k, "method", "SPREAD", &["SPREAD", "SPREAD_EVENLY", "PROJECT"])? {
        "PROJECT" => AnnotationFit::Project,
        "SPREAD_EVENLY" => AnnotationFit::Even,
        _ => AnnotationFit::Spread,
    };
    let factor = number(k, "factor", 1.0, 0.0, 1.0)?;
    let lock = lock_axes(k)?;
    let delete = flag(k, "delete_strokes", false)?;
    let scene = e.value(t.scene(e)?)?;
    let data = if let Some(h) = t.member("annotation_data") { Some(e.value(h)?) }
        else if let Some((ty, h)) = t.area_space(e) {
            let space = e.value(h)?;
            match ty {
                1 | 4 | 21 => scene.follow("gpd"),
                6 | 8 => space.follow("gpd"),
                16 => space.follow("nodetree").and_then(|tree| tree.follow("gpd")),
                20 => space.follow("clip").and_then(|clip| {
                    if space.int("gpencil_src") == 1 {
                        let tracking = clip.field("tracking")?;
                        let active = tracking.list("objects").nth(tracking.int("objectnr").try_into().ok()?)?;
                        active.follow("active_track")?.follow("gpd")
                    } else { clip.follow("gpd") }
                }),
                _ => None,
            }
        } else { None };
    let mut strokes = Vec::new();
    let frame = data.and_then(|data| {
        let layer = data.list("layers").find(|v| v.int("flag") & (1 << 2) != 0)?;
        let frame = layer.follow("actframe")?;
        for stroke in frame.list("strokes") {
            let count = stroke.int("totpoints");
            if count < 2 || stroke.int("flag") & 1 == 0 { continue; }
            let points = stroke.ptr("points");
            let coords: Option<Vec<_>> = (0..count as usize).map(|i| {
                let v = stroke.owned_at(points, i)?;
                Some(Vec3::new(v.float("x"), v.float("y"), v.float("z")))
            }).collect();
            if let Some(coords) = coords { strokes.push(coords); }
        }
        Some((data.old(), frame.old()))
    });
    let mut local = Vec::new();
    let objects = edit_objects(e, t)?;
    for &ob in &objects {
        let selection = e.mesh_edit_selection(ob)?;
        if selection.domain_ids(1).next().is_none() { continue; }
        local.clear();
        if !strokes.is_empty() {
            let inverse = object_world_dmat4(e, ob)?.as_mat4().inverse();
            if !inverse.is_finite() { return Err(ShimError::value("singular edit object transform")); }
            local.extend(strokes.iter().map(|row| row.iter().map(|&v| inverse.transform_point3(v)).collect()));
        }
        let mut mesh = if method == AnnotationFit::Project { e.mesh_read(ob)? } else { e.mesh_read_columns(ob)? };
        ba_core::bmesh::fit_annotation(&mut mesh, &selection, &local, method, factor, lock);
        e.foreach_set_floats(ob, "vertices", "co", mesh.positions.as_flattened())?;
    }
    if !objects.is_empty() && delete && let Some((owner, frame)) = frame {
        e.mesh_delete_fit_annotation_strokes(owner, frame)?;
    }
    Ok(if objects.is_empty() { "CANCELLED" } else { "FINISHED" })
}

fn intersect(e: &mut NativeEngine, k: &Kw, t: &Targets, reports: &mut Vec<String>, boolean: bool) -> Rna<&'static str> {
    use ba_core::bmesh::{FloatIntersection as F, IntersectionSeparation as S};
    let exact = choice(k,"solver","EXACT",&["FLOAT","EXACT"])? == "EXACT";
    let eps = number(k,"threshold",1e-6,0.0,0.01)?;
    let swap = flag(k,"use_swap",false)?;
    let use_self = boolean && flag(k,"use_self",false)?;
    let action = if boolean {
        match choice(k,"operation","DIFFERENCE",&["INTERSECT","UNION","DIFFERENCE"])? {
            "INTERSECT" => F::Intersect,
            "UNION" => F::Union,
            _ => F::Difference,
        }
    } else {
        let self_intersect = choice(k,"mode","SELECT_UNSELECT",&["SELECT","SELECT_UNSELECT"])? == "SELECT";
        let separation = match choice(k,"separate_mode","CUT",&["ALL","CUT","NONE"])? {
            "NONE" => S::None,
            "CUT" if !self_intersect => S::Cut,
            _ => S::All,
        };
        F::Knife { self_intersect, separation }
    };
    let mode = e.mesh_select_mode()?;
    let objects = edit_objects(e,t)?;
    let untouched = e.transaction(|e| {
        let mut untouched = 0;
        for &ob in &objects {
            let mut state = e.mesh_edit_selection(ob)?;
            if state.domain_ids(2).next().is_none() { continue; }
            let mut mesh = e.bmesh_read(ob)?;
            let changed = if exact { mesh.intersect_edit_exact(&mut state, action, swap, use_self, mode) }
                else { mesh.intersect_edit_float(&mut state, action, swap, eps, mode) };
            if changed.map_err(|err| ShimError::invalid(err.to_string()))? {
                e.mesh_write_edit_geometry(ob,mesh,&state,false)?;
            } else { untouched += 1; }
        }
        Ok(untouched)
    })?;
    if untouched == objects.len() { reports.push("No intersections found".into()); }
    Ok("FINISHED")
}

fn face_split(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let mode = e.mesh_select_mode()?;
    e.transaction(|e| {
        for ob in edit_objects(e, t)? {
            let mut state = e.mesh_edit_selection(ob)?;
            if state.domain_ids(2).next().is_none() { continue; }
            let mut mesh = e.bmesh_read(ob)?;
            if mesh.split_faces_by_selected_wires(&mut state,mode).map_err(|err| ShimError::invalid(err.to_string()))? {
                e.mesh_write_edit_geometry(ob, mesh, &state, false)?;
            }
        }
        Ok("FINISHED")
    })
}

fn rip(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let Some(mouse) = view::mouse(t, false) else { return Ok("PASS_THROUGH"); };
    let projection = view::Projection::read(e, t)?;
    let fill = flag(k, "use_fill", false)?;
    let mut done = false;
    for ob in edit_objects(e, t)? {
        let mut state = e.mesh_edit_selection(ob)?;
        if state.domain_ids(0).next().is_none() || state.domain_ids(2).next().is_some() { continue; }
        let world = object_world_dmat4(e, ob)?.as_mat4();
        let mut mesh = e.bmesh_read(ob)?;
        if mesh.rip_mesh(&mut state, mouse, |p| projection.screen(world.transform_point3(p)), fill) {
            e.mesh_write_edit_geometry(ob, mesh, &state, false)?;
            done = true;
        }
    }
    Ok(if done { "FINISHED" } else { "CANCELLED" })
}

fn rip_move(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let empty = Kw::new();
    let translate = nested(k, "TRANSFORM_OT_translate", &empty)?;
    let args = nested(k, "MESH_OT_rip", &empty)?;
    compound_edit(e, |e| {
        if view::mouse(t,false).is_some() {
            let result = rip(e, args, t)?;
            if result != "FINISHED" { return Ok(result); }
        }
        drag_translation(e, translate, t)
    })
}

fn rip_edge(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let (origin, dir) = if let Some(mouse) = view::mouse(t, false) {
        let (origin, d) = view::Projection::read(e, t)?.ray(mouse);
        (origin - d * origin.dot(d), d)
    } else {
        (json_vec(k.get("location"), DVec3::ZERO)?.as_vec3(), json_vec(k.get("direction"), DVec3::ZERO)?.as_vec3())
    };
    let mode = e.mesh_select_mode()?;
    for ob in edit_objects(e, t)? {
        let mut state = e.mesh_edit_selection(ob)?;
        if state.domain_ids(0).next().is_none() { continue; }
        let world = object_world_dmat4(e, ob)?.as_mat4();
        let mut mesh = e.bmesh_read(ob)?;
        if mesh.rip_edit_edges(&mut state, world, origin, dir, mode) { e.mesh_write_edit_geometry(ob, mesh, &state, false)?; }
    }
    Ok("FINISHED")
}

fn rip_edge_move(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let empty = Kw::new();
    let translate = nested(k, "TRANSFORM_OT_translate", &empty)?;
    let rip = nested(k, "MESH_OT_rip_edge", &empty)?;
    compound_edit(e, |e| {
        rip_edge(e, rip, t)?;
        drag_translation(e, translate, t)
    })
}

fn bend(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let Some(mouse) = view::mouse(t, false) else { return Ok("PASS_THROUGH"); };
    let projection = view::Projection::read(e, t)?;
    let cursor = view::cursor(e, t)?;
    let center = json_vec(k.get("center_override"), cursor.as_dvec3())?.as_vec3();
    let plane = projection.at_depth(mouse, cursor) - cursor;
    let initial = plane.length();
    let Some(direction) = plane.try_normalize() else { return Ok("CANCELLED"); };
    let normal = projection.normal;
    let tangent = direction.cross(normal).normalize_or_zero();
    let [a, b] = [mouse, view::mouse(t, true).unwrap_or(mouse)].map(|xy| xy - projection.screen(center));
    let angular = -a.perp_dot(b).atan2(a.dot(b));
    let ratio = if a.length_squared() > 0.0 { b.length() / a.length() } else { 1.0 };
    let mut angle = -number(k, "value", f64::from(angular), -f64::from(f32::MAX), f64::from(f32::MAX))?;
    let mut distance = initial * ratio;
    if flag(k, "snap", false)? || t.member_value("event").and_then(|event| event.get("ctrl")).and_then(Value::as_bool).unwrap_or(false) {
        let step = 5.0f32.to_radians();
        angle = (angle / step).round() * step;
        distance = (distance * 10.0).round() * 0.1;
    }
    if distance == 0.0 || angle == 0.0 { return Ok("CANCELLED"); }
    let shell = std::f32::consts::FRAC_PI_2 - angle.abs();
    let pivot = cursor - tangent * angle.signum() * distance * if shell < 1e-8 { 1.0 } else { shell.cos().recip().abs() };
    let clamp = !t.member_value("event").and_then(|ev| ev.get("alt")).and_then(Value::as_bool).unwrap_or(false);
    super::transform::bend_mesh(e, t, k, |p, weight| {
        let mut f = (p - cursor).dot(direction) / distance;
        if clamp { f = f.clamp(0.0, 1.0); }
        let factor = f * weight;
        let turn = glam::Quat::from_axis_angle(normal, angle * factor);
        pivot + turn * (p - pivot - direction * distance * factor)
    })
}

fn cube_gizmo(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let Some(matrix) = k.get("matrix") else { return Ok("FINISHED"); };
    let matrix: [[f64; 4]; 4] = serde_json::from_value(matrix.clone()).map_err(|_| ShimError::value("'matrix' expects a 4 x 4 matrix"))?;
    let object = t.active(e).ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let world = object_world_dmat4(e, object)?;
    let matrix = glam::DMat4::from_cols_array_2d(&matrix).transpose();
    let placement = Placement {
        matrix: Some((world * world * matrix).to_cols_array()),
        location: None, rotation: None, scale: None, enter_editmode: true,
    };
    super::mesh_edit::add_edit_primitive(e, t, primitive::cube(1.0), &placement, flag(k, "calc_uvs", true)?)
}
