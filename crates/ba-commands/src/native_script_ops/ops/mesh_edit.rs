//! Native mesh editing and object mesh operators.

use super::{
    Handle, MeshGeometry, NativeEngine, Op, Placement, Rna, Shape, ShimError, Targets, delete,
};
use ba_core::bmesh::{EditSelection, Face, Mesh};
use glam::{DMat4, DQuat, DVec3, EulerRot, Vec2, Vec3};
use serde_json::{Map, Value, json};

macro_rules! mesh_op {
    ($name:literal $(,$key:literal)*) => {
        Op { id: concat!("mesh.",$name), keys: &[$($key),*], poll: edit_poll,
            run: |e,k,t,w| run_edit(e,$name,k,t,w) }
    }
}

pub(super) const OPS: &[Op] = &[
    mesh_op!("select_all", "action"),
    mesh_op!("select_mode", "type", "action", "use_extend", "use_expand"),
    mesh_op!(
        "select_non_manifold",
        "extend",
        "use_wire",
        "use_boundary",
        "use_multi_face",
        "use_non_contiguous",
        "use_verts"
    ),
    mesh_op!("select_linked", "delimit"),
    mesh_op!("select_more", "use_face_step"),
    mesh_op!("select_less", "use_face_step"),
    mesh_op!("select_loose", "extend"),
    mesh_op!("select_face_by_sides", "number", "type", "extend"),
    mesh_op!("region_to_loop"),
    mesh_op!("hide", "unselected"),
    mesh_op!("reveal", "select"),
    mesh_op!("faces_shade_smooth"),
    mesh_op!("faces_shade_flat"),
    mesh_op!("loop_multi_select", "ring", "edge_index"),
    mesh_op!("select_edge_loop_multi"),
    mesh_op!("select_edge_ring_multi"),
    mesh_op!("loop_select", "edge_index", "extend", "deselect", "toggle"),
    mesh_op!(
        "edgering_select",
        "edge_index",
        "extend",
        "deselect",
        "toggle"
    ),
    mesh_op!("select_next_item"),
    mesh_op!("select_prev_item"),
    mesh_op!("delete", "type"),
    mesh_op!("dissolve_verts", "use_face_split", "use_boundary_tear"),
    mesh_op!(
        "dissolve_edges",
        "use_verts",
        "use_face_split",
        "angle_threshold",
        "use_preserve_quads"
    ),
    mesh_op!("dissolve_faces", "use_verts"),
    mesh_op!(
        "dissolve_limited",
        "angle_limit",
        "use_dissolve_boundaries",
        "delimit"
    ),
    mesh_op!("dissolve_degenerate", "threshold"),
    mesh_op!("merge", "type", "uvs"),
    mesh_op!(
        "remove_doubles",
        "threshold",
        "use_centroid",
        "use_unselected",
        "use_sharp_edge_from_normals"
    ),
    mesh_op!(
        "bisect",
        "plane_co",
        "plane_no",
        "threshold",
        "clear_inner",
        "clear_outer",
        "use_fill",
        "xstart",
        "xend",
        "ystart",
        "yend",
        "flip"
    ),
    mesh_op!(
        "bridge_edge_loops",
        "type",
        "use_merge",
        "merge_factor",
        "twist_offset",
        "number_cuts",
        "interpolation",
        "smoothness",
        "profile_shape_factor",
        "profile_shape"
    ),
    mesh_op!("fill", "use_beauty"),
    mesh_op!("edge_face_add"),
    mesh_op!("grid_fill", "span", "offset", "use_interp_simple"),
    mesh_op!("fill_grid", "span", "offset", "use_interp_simple"),
    mesh_op!(
        "extrude_region",
        "use_normal_flip",
        "use_dissolve_ortho_edges",
        "mirror"
    ),
    mesh_op!(
        "extrude_context",
        "use_normal_flip",
        "use_dissolve_ortho_edges",
        "mirror"
    ),
    mesh_op!(
        "extrude_context_move",
        "MESH_OT_extrude_context",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!(
        "extrude_region_move",
        "MESH_OT_extrude_region",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!(
        "extrude_faces_move",
        "MESH_OT_extrude_faces_indiv",
        "TRANSFORM_OT_shrink_fatten"
    ),
    mesh_op!(
        "extrude_edges_move",
        "MESH_OT_extrude_edges_indiv",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!(
        "extrude_vertices_move",
        "MESH_OT_extrude_verts_indiv",
        "TRANSFORM_OT_translate"
    ),
    mesh_op!("extrude_faces_indiv", "mirror"),
    mesh_op!("extrude_edges_indiv", "use_normal_flip", "mirror"),
    mesh_op!("extrude_verts_indiv", "mirror"),
    mesh_op!(
        "inset",
        "thickness",
        "depth",
        "use_individual",
        "use_even_offset",
        "use_boundary",
        "use_outset",
        "use_select_inset",
        "use_relative_offset",
        "use_edge_rail",
        "use_interpolate",
        "release_confirm"
    ),
    mesh_op!(
        "subdivide",
        "number_cuts",
        "smoothness",
        "ngon",
        "quadcorner",
        "fractal",
        "fractal_along_normal",
        "seed",
        "smooth_falloff"
    ),
    mesh_op!(
        "loopcut",
        "number_cuts",
        "edge_index",
        "object_index",
        "smoothness",
        "falloff",
        "mesh_select_mode_init"
    ),
    mesh_op!(
        "loopcut_slide",
        "MESH_OT_loopcut",
        "TRANSFORM_OT_edge_slide",
        "edge_index",
        "number_cuts"
    ),
    mesh_op!(
        "bevel",
        "offset",
        "offset_type",
        "offset_pct",
        "segments",
        "profile",
        "affect",
        "clamp_overlap",
        "loop_slide",
        "mark_seam",
        "mark_sharp",
        "material",
        "harden_normals",
        "face_strength_mode",
        "miter_outer",
        "miter_inner",
        "spread",
        "vmesh_method",
        "profile_type",
        "release_confirm"
    ),
    mesh_op!(
        "spin",
        "steps",
        "angle",
        "center",
        "axis",
        "dupli",
        "use_auto_merge",
        "use_normal_flip"
    ),
    mesh_op!("solidify", "thickness"),
    mesh_op!("symmetrize", "direction", "threshold"),
    mesh_op!("mark_seam", "clear"),
    mesh_op!("mark_sharp", "clear", "use_verts"),
    mesh_op!("mark_freestyle_edge", "clear"),
    mesh_op!("mark_freestyle_face", "clear"),
    mesh_op!("normals_make_consistent", "inside"),
    mesh_op!("flip_normals"),
    mesh_op!("quads_convert_to_tris", "quad_method", "ngon_method"),
    mesh_op!("separate", "type"),
    Op {
        id: "object.convert",
        keys: &[
            "target",
            "keep_original",
            "merge_customdata",
            "thickness",
            "offset",
            "faces",
        ],
        poll: |e, t, mode| {
            mode == "OBJECT"
                && t.active(e).is_some_and(|o| {
                    e.value(o)
                        .is_ok_and(|v| matches!(v.int("type"), 1..=5 | 27 | 30))
                })
        },
        run: |e, k, t, w| convert_objects(e, k, t, w),
    },
    Op {
        id: "object.join",
        keys: &[],
        poll: |e, t, mode| {
            mode == "OBJECT"
                && t.active(e)
                    .is_some_and(|o| e.value(o).is_ok_and(|v| matches!(v.int("type"), 1 | 30)))
        },
        run: |engine, _, targets, warnings| {
            if let Some(ob) = targets
                .active(engine)
                .filter(|&o| engine.value(o).is_ok_and(|v| v.int("type") == 30))
            {
                let selected = targets.selected(engine)?;
                Ok(if engine.gp_join_objects(ob, &selected, warnings)? {
                    "FINISHED"
                } else {
                    "CANCELLED"
                })
            } else {
                join_objects(engine, targets)
            }
        },
    },
    Op {
        id: "object.shade_smooth",
        keys: &["keep_sharp_edges"],
        poll: |_, _, _| true,
        run: |engine, _, targets, _| shade(engine, targets, true),
    },
    Op {
        id: "object.shade_flat",
        keys: &["keep_sharp_edges"],
        poll: |_, _, _| true,
        run: |engine, _, targets, _| shade(engine, targets, false),
    },
];

pub(super) fn edit_poll(e: &NativeEngine, targets: &Targets, mode: &str) -> bool {
    mode == "EDIT"
        && targets
            .active(e)
            .is_some_and(|o| e.value(o).is_ok_and(|v| v.int("type") == 1))
}

pub(super) fn edit_objects(e: &NativeEngine, t: &Targets) -> Rna<Vec<Handle>> {
    let active = t
        .active(e)
        .ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let mut seen = std::collections::HashSet::new();
    let mut meshes = Vec::new();
    for o in std::iter::once(active).chain(t.selected(e)?) {
        if e.value(o)
            .is_ok_and(|v| v.int("mode") == 1 && v.int("type") == 1)
            && let Some(data) = e.ptr(o, "data")?
            && seen.insert(data)
        {
            meshes.push(o);
        }
    }
    Ok(meshes)
}

fn boolean(k: &Map<String, Value>, name: &str, default: bool) -> Rna<bool> {
    k.get(name).map_or(Ok(default), |x| {
        x.as_bool()
            .ok_or_else(|| ShimError::value(format!("{name} expects a boolean")))
    })
}

fn index(v: &Value, param: &str) -> Rna<usize> {
    v.as_f64()
        .filter(|&f| f >= 0. && f.fract() == 0. && f < usize::MAX as f64)
        .map(|f| f as usize)
        .ok_or_else(|| ShimError::value(format!("{param} expects a non-negative integer")))
}

fn reject(k: &Map<String, Value>, name: &str, default: Value) -> Rna<()> {
    if k.get(name)
        .is_some_and(|v| v != &default && !(v.is_number() && v.as_f64() == default.as_f64()))
    {
        return Err(ShimError::unsupported(format!(
            "non-default '{name}' is not supported by this edit operator"
        )));
    }
    Ok(())
}

pub(super) fn run_edit(
    e: &mut NativeEngine,
    name: &str,
    k: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    if let Some(value) = k.get("delimit") {
        let items = value.as_array().ok_or_else(|| {
            ShimError::expected_enum_flag_set(&format!("MESH_OT_{name}"), "delimit", value)
        })?;
        for item in items {
            let flag = item
                .as_str()
                .ok_or_else(|| ShimError::rna_type("expected enum flag string"))?;
            if !ba_core::bmesh::MESH_DELIMIT_FLAGS.contains(&flag) {
                return Err(ShimError::invalid_enum_flag(
                    flag,
                    ba_core::bmesh::MESH_DELIMIT_FLAGS,
                ));
            }
        }
    }
    let mut mode = e.mesh_select_mode()?;
    let old_mode = mode;
    if name == "select_mode" {
        let kind = super::choice(k, "type", "VERT", &["VERT", "EDGE", "FACE"])?;
        let bit = match kind {
            "VERT" => 1,
            "EDGE" => 2,
            _ => 4,
        };
        let extend = boolean(k, "use_extend", false)?;
        mode = match super::choice(k, "action", "TOGGLE", &["ENABLE", "DISABLE", "TOGGLE"])? {
            "ENABLE" => {
                if extend {
                    mode | bit
                } else {
                    bit
                }
            }
            "DISABLE" => mode & !bit,
            _ => {
                if extend {
                    mode ^ bit
                } else {
                    bit
                }
            }
        };
        if mode == 0 {
            return Ok("CANCELLED");
        }
        if mode != old_mode {
            e.mesh_set_select_mode(mode)?;
        }
    }
    if name == "select_non_manifold" && mode & 3 == 0 {
        return Err(ShimError::value(
            "select_non_manifold requires vertex or edge selection mode",
        ));
    }
    let mut opts = Value::Object(k.clone());
    if name == "select_linked" && !k.contains_key("delimit") {
        opts["delimit"] = json!(["SEAM"]);
    }
    let mut done = false;
    let mut boundary_changed = false;
    for o in edit_objects(e, targets)? {
        if name == "separate" && mode == 4
            && super::choice(k, "type", "SELECTED", &["SELECTED", "MATERIAL", "LOOSE"])? == "SELECTED"
            && e.mesh_separate_face_flat(o)?
        {
            done = true;
            continue;
        }
        if name == "bevel" {
            let mut local_warnings = Vec::new();
            if e.mesh_bevel_patch_flat(o, |e, flags| {
                edit_kernel_with_ids(e, o, name, k, || e.mesh_collection_len(o, "edges"),
                    flags, &[], &mut local_warnings)
            })? {
                warnings.extend(local_warnings);
                done = true;
                continue;
            }
        }
        let mut mesh = e.bmesh_read(o)?;
        let mut state = e.mesh_edit_selection(o)?;
        match name {
            "select_mode" => state.reconcile(
                &mesh,
                if boolean(k, "use_expand", false)? {
                    mode | old_mode
                } else {
                    mode
                },
            ),
            "select_all" => {
                let action = super::choice(
                    k,
                    "action",
                    "TOGGLE",
                    &["SELECT", "DESELECT", "INVERT", "TOGGLE"],
                )?;
                let on = action == "SELECT"
                    || (action == "TOGGLE" && !state.flags.iter().flatten().any(|&v| v != 0));
                for (flags, hidden) in state.flags.iter_mut().zip(&state.hidden) {
                    for (f, &h) in flags.iter_mut().zip(hidden) {
                        if h == 0 {
                            *f = i32::from(if action == "INVERT" { *f == 0 } else { on });
                        }
                    }
                }
                state.validate_history();
            }
            "select_linked" => state.linked(&mesh, &opts, mode).map_err(mesh_error)?,
            "select_more" | "select_less" => {
                let face_step = boolean(k, "use_face_step", true)?;
                state.step_region(&mesh, mode, face_step, name == "select_more");
            }
            "select_loose" => state.select_loose(&mesh, mode, boolean(k, "extend", false)?),
            "select_face_by_sides" => {
                let number = super::count(k, "number", 4, 3, i32::MAX as u32)?;
                let comparison = super::choice(k, "type", "EQUAL", &["LESS", "EQUAL", "GREATER", "NOTEQUAL"])?;
                let extend = boolean(k, "extend", true)?;
                state.select_face_sides(&mesh, mode, extend, |sides| match comparison {
                    "LESS" => sides < number,
                    "GREATER" => sides > number,
                    "NOTEQUAL" => sides != number,
                    _ => sides == number,
                });
            }
            "region_to_loop" => {
                let next_mode = mode & !4;
                boundary_changed |= state.region_boundary(&mesh, if next_mode == 0 { 2 } else { next_mode });
            }
            "hide" => {
                if !state.hide_region(&mesh, mode, boolean(k, "unselected", false)?) {
                    continue;
                }
            }
            "reveal" => state.reveal_region(&mesh, mode, boolean(k, "select", true)?),
            "faces_shade_smooth" | "faces_shade_flat" => {
                let mut selected = state.domain_ids(2).peekable();
                if selected.peek().is_some() {
                    let value = i32::from(name == "faces_shade_smooth");
                    let mut smooth = e.foreach_get_ints(o, "polygons", "use_smooth", 1)?;
                    for i in selected {
                        smooth[i] = value;
                    }
                    e.foreach_set_ints(o, "polygons", "use_smooth", &smooth)?;
                }
                done = true;
                continue;
            }
            "select_non_manifold" => {
                state.non_manifold(&mesh, &opts);
                state.reconcile(&mesh, mode);
            }
            "loop_multi_select"
            | "select_edge_loop_multi"
            | "select_edge_ring_multi"
            | "loop_select"
            | "edgering_select" => {
                if matches!(name, "loop_select" | "edgering_select") {
                    reject(k, "deselect", json!(false))?;
                    reject(k, "toggle", json!(false))?;
                    if !k.contains_key("edge_index") {
                        return Err(ShimError::value(
                            "an explicit edge_index is required without a viewport",
                        ));
                    }
                    if !boolean(k, "extend", false)? {
                        state.flags.iter_mut().for_each(|f| f.fill(0));
                    }
                }
                state
                    .loops(
                        &mesh,
                        matches!(name, "edgering_select" | "select_edge_ring_multi")
                            || boolean(k, "ring", false)?,
                        k.get("edge_index")
                            .map(|v| index(v, "edge_index"))
                            .transpose()?,
                    )
                    .map_err(mesh_error)?;
                state.reconcile(&mesh, 2);
            }
            "select_next_item" | "select_prev_item" => {
                if !state.step_history(&mesh, name == "select_next_item", mode) {
                    continue;
                }
            }
            "mark_freestyle_edge" | "mark_freestyle_face" => {
                let (domain, collection) = if name == "mark_freestyle_edge" {
                    (1, "edges")
                } else {
                    (2, "polygons")
                };
                let mut marked = state
                    .domain_ids(domain)
                    .filter(|&i| state.hidden[domain][i] == 0)
                    .peekable();
                if marked.peek().is_some() {
                    let mut column = e.foreach_get_ints(o, collection, "use_freestyle_mark", 1)?;
                    let on = i32::from(!boolean(k, "clear", false)?);
                    for i in marked {
                        column[i] = on;
                    }
                    e.foreach_set_ints(o, collection, "use_freestyle_mark", &column)?;
                }
                done = true;
                continue;
            }
            "mark_seam" | "mark_sharp" => {
                reject(k, "use_verts", json!(false))?;
                let attr = if name == "mark_seam" {
                    "use_seam"
                } else {
                    "use_edge_sharp"
                };
                let mut col = e.foreach_get_ints(o, "edges", attr, 1)?;
                let on = i32::from(!boolean(k, "clear", false)?);
                for i in state.domain_ids(1) {
                    col[i] = on;
                }
                e.foreach_set_ints(o, "edges", attr, &col)?;
                done = true;
                continue;
            }
            "separate" => {
                done |= separate_object(e, o, k, mesh, &state)?;
                continue;
            }
            _ => {
                let Some(op) = edit_kernel(e, o, name, k, &mesh, &state, warnings)? else {
                    continue;
                };
                let verts = mesh.positions.len();
                let faces = mesh.faces.len();
                let winding_only = matches!(op["op"].as_str(), Some("recalc_normals" | "flip_normals"));
                if op["op"] == "subdivide" {
                    // Subdivision propagates vertex flags and derives the
                    // other domains after rebuilding the topology.
                    state.attach_domains(&mut mesh, 1);
                } else if !winding_only {
                    state.attach(&mut mesh);
                }
                let preserve_active = matches!(
                    op["op"].as_str(),
                    Some(
                        "dissolve_degenerate"
                            | "dissolve_edges"
                            | "dissolve_faces"
                            | "dissolve_limited"
                            | "dissolve_verts"
                            | "extrude"
                            | "inset"
                            | "merge_by_distance"
                            | "subdivide"
                            | "triangulate"
                    )
                );
                let marker = preserve_active
                    .then_some(state.active_face)
                    .flatten()
                    .map(|active| {
                        use ba_core::bmesh::attrs::{AttrElem, DomainAttr};
                        let index = mesh.attrs.face_attrs.len();
                        let mut values = vec![AttrElem::Bool(false); faces];
                        values[active] = AttrElem::Bool(true);
                        // Internal provenance; removed from the evaluated cage before writing.
                        mesh.attrs.face_attrs.push(DomainAttr {
                            name: String::new(),
                            data_type: 0,
                            values,
                        });
                        index
                    });
                let history = state.capture_history(&mesh, marker.is_none());
                let mut output = mesh.apply_owned(std::slice::from_ref(&op)).map_err(mesh_error)?;
                let active = marker.map(|index| output.attrs.face_attrs.remove(index).values);
                let mut after = if winding_only { std::mem::take(&mut state) } else { EditSelection::from_mesh(&output) };
                if op["op"] == "loop_cut" {
                    after.flags.iter_mut().for_each(|a| a.fill(0));
                    for v in &mut after.flags[0][verts..] {
                        *v = 1;
                    }
                    after.reconcile(&output, 1);
                } else if op["op"] == "inset" {
                    after.flags[2][faces..].fill(0);
                    after.reconcile(&output, 4);
                } else if op["op"] == "subdivide" {
                    for v in &mut after.flags[0][verts..] {
                        *v = 1;
                    }
                    after.reconcile_rebuilt_vertices(&output);
                } else if op["op"] == "bevel" {
                    after.reconcile_rebuilt_vertices(&output);
                } else if op["op"] == "spin" {
                    let count = state.domain_ids(0).count();
                    let steps = op["steps"].as_f64().unwrap_or(12.) as usize;
                    let expected = verts + steps * count;
                    if output.positions.len() == expected {
                        after.flags[0].fill(0);
                        after.flags[0][expected - count..].fill(1);
                        after.reconcile(&output, 1);
                    }
                } else if op["op"] == "solidify" {
                    let copies = state.domain_ids(2).count();
                    after.flags[2].fill(0);
                    after.flags[2][faces..faces + copies].fill(1);
                    after.reconcile(&output, 4);
                } else if op["op"] == "bisect" {
                    after.flags.iter_mut().for_each(|a| a.fill(0));
                    let normal = json_vec(op.get("plane_no"), DVec3::Z)?.normalize();
                    let origin = json_vec(op.get("plane_co"), DVec3::ZERO)?;
                    let threshold = op["threshold"].as_f64().unwrap_or(0.0001).max(1e-7);
                    for (pos, flag) in output.positions.iter().zip(&mut after.flags[0]) {
                        *flag = i32::from(normal.dot(pos.as_dvec3() - origin).abs() <= threshold);
                    }
                    after.reconcile(&output, 1);
                } else if op["op"] == "extrude" {
                    if op["selection"].get("faces").is_some() {
                        after.reconcile(&output, 4);
                    } else {
                        after.flags.iter_mut().for_each(|a| a.fill(0));
                        for v in &mut after.flags[0][verts..] {
                            *v = 1;
                        }
                        after.reconcile(&output, 1);
                    }
                } else if matches!(
                    op["op"].as_str(),
                    Some("bridge_loops" | "fill" | "grid_fill")
                ) && output.faces.len() > faces
                {
                    for v in &mut after.flags[2][faces..] {
                        *v = 1;
                    }
                    after.reconcile(&output, mode | 4);
                } else if mode == 1 && (winding_only || op["op"] == "merge_by_distance" || op["op"] == "triangulate") {
                    after.reconcile_rebuilt_vertices(&output);
                } else {
                    after.reconcile(&output, mode);
                }
                after.remap_captured_history(&output, history);
                if let Some(active) = active {
                    use ba_core::bmesh::attrs::AttrElem;
                    let mut candidates = active
                        .iter()
                        .enumerate()
                        .filter_map(|(i, &item)| (item == AttrElem::Bool(true)).then_some(i));
                    let original = candidates.next();
                    after.active_face = if op["op"] == "extrude"
                        && op["individual"] == true
                        && state.active_face.is_some_and(|i| state.flags[2][i] != 0)
                    {
                        None
                    } else if matches!(op["op"].as_str(), Some("extrude" | "inset"))
                        && original.is_some_and(|i| after.flags[2][i] == 0)
                    {
                        candidates.find(|&i| after.flags[2][i] != 0).or(original)
                    } else {
                        original
                    };
                }
                if op["op"] == "solidify" && output.faces.len() > faces {
                    after.active_face = Some(faces);
                }
                e.mesh_write_edit_geometry(o, output, &after, false)?;
                done = true;
                continue;
            }
        }
        e.mesh_write_edit_selection(o, &state)?;
        done = true;
    }
    if boundary_changed && mode & 4 != 0 {
        let next_mode = mode & !4;
        e.mesh_set_select_mode(if next_mode == 0 { 2 } else { next_mode })?;
    }
    Ok(if done { "FINISHED" } else { "CANCELLED" })
}

fn mesh_error(error: anyhow::Error) -> ShimError {
    ShimError::value(format!("{error:#}"))
}

pub(super) fn json_vec(v: Option<&Value>, default: DVec3) -> Rna<DVec3> {
    v.map_or(Ok(default), |v| {
        serde_json::from_value::<[f64; 3]>(v.clone())
            .ok()
            .map(DVec3::from_array)
            .filter(|v| v.is_finite() && v.as_vec3().is_finite())
            .ok_or_else(|| ShimError::value("expected three finite coordinates"))
    })
}

pub(super) fn local_edit_candidate(op: &str, k: &Map<String, Value>) -> bool {
    matches!(op, "mesh.inset" | "mesh.extrude_region" | "mesh.extrude_region_move"
        | "mesh.extrude_faces_move" | "mesh.extrude_faces_indiv" | "mesh.extrude_context"
        | "mesh.extrude_context_move")
        || (op == "mesh.delete" && k.get("type").and_then(Value::as_str) == Some("ONLY_FACE"))
}

pub(super) fn run_local_edit(
    run: &mut super::super::scope::Run<'_>, op: &str, k: &Map<String, Value>, targets: &Targets,
) -> Rna<Option<&'static str>> {
    let e = &mut *run.engine;
    if e.mesh_select_mode()? != 4 {
        return Ok(None);
    }
    let objects = edit_objects(e, targets)?;
    let &[object] = objects.as_slice() else { return Ok(None); };
    if run.edit_cage.as_ref().is_some_and(|(target, _)| *target != object) {
        run.flush_edit_cage()?;
    }
    let e = &mut *run.engine;
    if run.edit_cage.is_none() {
        if op == "mesh.delete" && e.mesh_delete_selected_face_flat(object)? {
            return Ok(Some("FINISHED"));
        }
        // After the first write, batch same-script repeats in one cage.
        if op != "mesh.delete" && !run.flat_face_edited && let Some(done) = e.mesh_edit_face_region_flat(object, |e, face| {
            edit_kernel_with_ids(e, object, &op[5..], k, || e.mesh_collection_len(object, "edges"),
                [Vec::new(), Vec::new(), vec![face]], &[], &mut Vec::new())
        })? {
            run.flat_face_edited |= done;
            return Ok(Some(if done { "FINISHED" } else { "CANCELLED" }));
        }
        run.edit_cage = e.mesh_edit_cage(object)?.map(|cage| (object, cage));
    }
    let Some((_, cage)) = &mut run.edit_cage else { return Ok(None); };
    let Some(face) = cage.face() else { return Ok(Some("CANCELLED")); };
    let Some(kernel) = edit_kernel_with_ids(e, object, &op[5..], k, || Ok(cage.mesh().edges.len()),
        [Vec::new(), Vec::new(), vec![face]], &[], &mut Vec::new())? else {
        return Ok(Some("CANCELLED"));
    };
    Ok(cage.apply(&kernel).map_err(mesh_error)?.then_some("FINISHED"))
}

fn edit_kernel(
    e: &NativeEngine,
    o: Handle,
    name: &str,
    k: &Map<String, Value>,
    mesh: &Mesh,
    state: &EditSelection,
    warnings: &mut Vec<String>,
) -> Rna<Option<Value>> {
    edit_kernel_with_ids(e, o, name, k, || Ok(mesh.edges.len()),
        [0, 1, 2].map(|d| state.domain_ids(d).collect()), &state.history, warnings)
}

fn edit_kernel_with_ids(
    e: &NativeEngine, o: Handle, name: &str, k: &Map<String, Value>, edge_count: impl FnOnce() -> Rna<usize>,
    [v, edges, f]: [Vec<usize>; 3], history: &[[usize; 2]], warnings: &mut Vec<String>,
) -> Rna<Option<Value>> {
    let mut domain = "faces";
    let mut op = Value::Object(k.clone());
    let kernel = match name {
        "delete" => {
            let t = super::choice(
                k,
                "type",
                "VERT",
                &[
                    "VERT",
                    "EDGE",
                    "FACE",
                    "EDGE_FACE",
                    "ONLY_EDGE",
                    "ONLY_FACE",
                ],
            )?;
            domain = match t {
                "VERT" => "verts",
                "EDGE" | "EDGE_FACE" | "ONLY_EDGE" => "edges",
                _ => "faces",
            };
            "delete"
        }
        "dissolve_verts" => {
            domain = "verts";
            reject(k, "use_boundary_tear", json!(false))?;
            name
        }
        "dissolve_edges" => {
            domain = "edges";
            reject(k, "use_face_split", json!(false))?;
            reject(k, "use_preserve_quads", json!(true))?;
            if k.get("angle_threshold").is_some_and(|a| {
                a.as_f64()
                    .is_none_or(|f| (f - std::f64::consts::PI).abs() > 1e-6)
            }) {
                return Err(ShimError::unsupported(
                    "non-default dissolve edge angle threshold",
                ));
            }
            name
        }
        "dissolve_faces" => name,
        "dissolve_limited" => {
            domain = "verts";
            reject(k, "use_dissolve_boundaries", json!(false))?;
            if !k.contains_key("delimit") {
                op["delimit"] = json!(["NORMAL"]);
            }
            name
        }
        "dissolve_degenerate" | "remove_doubles" => {
            domain = "verts";
            reject(k, "use_unselected", json!(false))?;
            reject(k, "use_sharp_edge_from_normals", json!(false))?;
            op["distance"] = k.get("threshold").cloned().unwrap_or(json!(0.0001));
            if name == "remove_doubles" {
                op["use_centroid"] = json!(boolean(k, "use_centroid", true)?);
                "merge_by_distance"
            } else {
                name
            }
        }
        "merge" => {
            domain = "verts";
            let kind = super::choice(
                k,
                "type",
                "CENTER",
                &["CENTER", "CURSOR", "FIRST", "LAST", "COLLAPSE"],
            )?;
            reject(k, "uvs", json!(false))?;
            if matches!(kind, "FIRST" | "LAST") {
                let filter = |pair: &&[usize; 2]| pair[0] == 0 && v.contains(&pair[1]);
                let target = if kind == "FIRST" {
                    history.iter().find(filter)
                } else {
                    history.iter().rev().find(filter)
                };
                let Some(&[_, i]) = target else {
                    return Ok(None);
                };
                op["target"] = json!(i);
            } else if kind == "CURSOR" {
                let cursor = e.value(e.active_scene()?)?;
                let at = object_world_dmat4(e, o)?.inverse().transform_point3(
                    Vec3::from_array(cursor.floats::<3>("cursor.location")).as_dvec3(),
                );
                op["cursor"] = json!(at.to_array());
            }
            name
        }
        "bisect" => {
            domain = "verts";
            if !k.contains_key("plane_co") || !k.contains_key("plane_no") {
                return Err(ShimError::value(
                    "headless bisect requires plane_co and plane_no",
                ));
            }
            for key in ["xstart", "xend", "ystart", "yend"] {
                reject(k, key, json!(0))?;
            }
            reject(k, "flip", json!(false))?;
            name
        }
        "bridge_edge_loops" => {
            domain = "edges";
            reject(k, "number_cuts", json!(0))?;
            reject(k, "type", json!("SINGLE"))?;
            for (key, default) in [
                ("interpolation", json!("PATH")),
                ("smoothness", json!(1)),
                ("profile_shape_factor", json!(0)),
                ("profile_shape", json!("SMOOTH")),
            ] {
                reject(k, key, default)?;
            }
            "bridge_loops"
        }
        "fill" | "fill_grid" | "grid_fill" | "edge_face_add" => {
            domain = "edges";
            if name == "edge_face_add" {
                if edges.is_empty() && v.len() >= 2 {
                    return Ok(Some(
                        json!({"op":"contextual_create","selection":{"verts":v}}),
                    ));
                }
                op["edge_face_add"] = true.into();
            }
            if matches!(name, "grid_fill" | "fill_grid") {
                reject(k, "use_interp_simple", json!(false))?;
                "grid_fill"
            } else {
                reject(k, "use_beauty", json!(true))?;
                "fill"
            }
        }
        "extrude_region"
        | "extrude_region_move"
        | "extrude_region_shrink_fatten"
        | "extrude_region_repeat_step"
        | "extrude_context"
        | "extrude_context_move"
        | "extrude_faces_move"
        | "extrude_edges_move"
        | "extrude_vertices_move"
        | "extrude_faces_indiv"
        | "extrude_edges_indiv"
        | "extrude_verts_indiv" => {
            let face_only = name.starts_with("extrude_faces");
            let edge_only = name.starts_with("extrude_edges");
            let vert_only = name.starts_with("extrude_vert");
            domain = if vert_only {
                "verts"
            } else if edge_only {
                "edges"
            } else if face_only || !f.is_empty() {
                "faces"
            } else if !edges.is_empty() {
                "edges"
            } else {
                "verts"
            };
            reject(k, "use_normal_flip", json!(false))?;
            reject(k, "use_dissolve_ortho_edges", json!(false))?;
            reject(k, "mirror", json!(false))?;
            op["individual"] = json!(face_only);
            if matches!(name, "extrude_region_shrink_fatten" | "extrude_region_repeat_step") {
                op["blender_side_uv"] = json!(true);
            }
            if let Some(translate) = k.get("TRANSFORM_OT_translate") {
                let opts = translate
                    .as_object()
                    .ok_or_else(|| ShimError::value("TRANSFORM_OT_translate expects an object"))?;
                if opts
                    .keys()
                    .any(|k| !matches!(k.as_str(), "value" | "orient_type" | "constraint_axis"))
                {
                    return Err(ShimError::unsupported(
                        "unsupported extrude translation option",
                    ));
                }
                reject(opts, "orient_type", json!("GLOBAL"))?;
                if let Some(value) = opts.get("value") {
                    let offset = object_world_dmat4(e, o)?
                        .inverse()
                        .transform_vector3(json_vec(Some(value), DVec3::ZERO)?);
                    op["offset"] = json!(offset.to_array());
                }
            }
            if let Some(shrink) = k.get("TRANSFORM_OT_shrink_fatten") {
                let opts = shrink.as_object().ok_or_else(|| {
                    ShimError::value("TRANSFORM_OT_shrink_fatten expects an object")
                })?;
                if opts.keys().any(|k| k != "value") {
                    return Err(ShimError::unsupported("unsupported shrink/fatten option"));
                }
                op["normal_offset"] = opts.get("value").cloned().unwrap_or(json!(0.));
            }
            for key in [
                "MESH_OT_extrude_region",
                "MESH_OT_extrude_context",
                "MESH_OT_extrude_faces_indiv",
                "MESH_OT_extrude_edges_indiv",
                "MESH_OT_extrude_verts_indiv",
            ] {
                if let Some(opts) = k.get(key).and_then(Value::as_object) {
                    for (key, value) in opts {
                        if !matches!(
                            key.as_str(),
                            "use_normal_flip" | "use_dissolve_ortho_edges" | "mirror"
                        ) || value != &json!(false)
                        {
                            return Err(ShimError::unsupported(format!(
                                "unsupported extrude option '{key}'"
                            )));
                        }
                    }
                }
            }
            "extrude"
        }
        "inset" => {
            for (key, value) in [
                ("use_boundary", true),
                ("use_outset", false),
                ("use_relative_offset", false),
                ("use_edge_rail", false),
                ("use_select_inset", false),
                ("use_interpolate", true),
            ] {
                reject(k, key, json!(value))?;
            }
            op["thickness"] = k.get("thickness").cloned().unwrap_or(json!(0));
            op["individual"] = json!(boolean(k, "use_individual", false)?);
            name
        }
        "subdivide" => {
            domain = "edges";
            reject(k, "quadcorner", json!("STRAIGHT_CUT"))?;
            reject(k, "fractal_along_normal", json!(0))?;
            reject(k, "smooth_falloff", json!("SMOOTH"))?;
            op["cuts"] = k.get("number_cuts").cloned().unwrap_or(json!(1));
            op["ring_only"] = json!(boolean(k, "ngon", true)?);
            name
        }
        "loopcut" | "loopcut_slide" => {
            let nested = k
                .get("MESH_OT_loopcut")
                .and_then(Value::as_object)
                .unwrap_or(k);
            let edge = nested
                .get("edge_index")
                .or_else(|| k.get("edge_index"))
                .ok_or_else(|| ShimError::value("headless loop cut requires edge_index"))?;
            let i = index(edge, "edge_index")?;
            if i >= edge_count()? {
                return Err(ShimError::range("edge_index out of range"));
            }
            if nested
                .get("object_index")
                .is_some_and(|v| !matches!(v.as_f64(), Some(0.) | Some(-1.)))
            {
                return Err(ShimError::unsupported(
                    "loopcut object_index can only address the active object",
                ));
            }
            reject(nested, "falloff", json!("SMOOTH"))?;
            reject(nested, "mesh_select_mode_init", json!(false))?;
            let slide =
                if let Some(slide) = k.get("TRANSFORM_OT_edge_slide").and_then(Value::as_object) {
                    if slide.keys().any(|k| k != "value") {
                        return Err(ShimError::unsupported("unsupported edge slide option"));
                    }
                    super::number(slide, "value", 0., -1., 1.)?
                } else {
                    0.
                };
            return Ok(Some(
                json!({"op":"loop_cut","selection":{"edges":[i]},"cuts":nested.get("number_cuts").or_else(|| k.get("number_cuts")).cloned().unwrap_or(json!(1)),"smoothness":nested.get("smoothness").cloned().unwrap_or(json!(0)),"slide":slide}),
            ));
        }
        "bevel" => {
            domain = if op["affect"] == "VERTICES" {
                "verts"
            } else {
                "edges"
            };
            for (key, value) in [
                ("offset_type", json!("OFFSET")),
                ("offset_pct", json!(0)),
                ("loop_slide", json!(true)),
                ("mark_seam", json!(false)),
                ("mark_sharp", json!(false)),
                ("material", json!(-1)),
                ("harden_normals", json!(false)),
                ("face_strength_mode", json!("NONE")),
                ("miter_outer", json!("SHARP")),
                ("miter_inner", json!("SHARP")),
                ("spread", json!(0.1)),
                ("vmesh_method", json!("ADJ")),
                ("profile_type", json!("SUPERELLIPSE")),
            ] {
                reject(k, key, value)?;
            }
            op["offset"] = k.get("offset").cloned().unwrap_or(json!(0));
            op["segments"] = k.get("segments").cloned().unwrap_or(json!(1));
            op["clamp_overlap"] = k.get("clamp_overlap").cloned().unwrap_or(json!(false));
            warnings.push("bevel uses the native indexed bevel solver; vertex junctions can differ from Blender".into());
            name
        }
        "normals_make_consistent" => "recalc_normals",
        "quads_convert_to_tris" => {
            if op["quad_method"] == "FIXED_ALTERNATE" {
                op["quad_method"] = "ALTERNATE".into();
            }
            if op["ngon_method"] == "CLIP" {
                op["ngon_method"] = "EAR_CLIP".into();
            }
            "triangulate"
        }
        "spin" => {
            domain = "verts";
            reject(k, "use_normal_flip", json!(false))?;
            // The Edit Mode operator negates its angle before calling BMesh spin.
            op["angle"] = json!(-super::number(
                k,
                "angle",
                std::f64::consts::FRAC_PI_2,
                -f64::from(f32::MAX),
                f64::from(f32::MAX),
            )?);
            op["use_duplicate"] = json!(boolean(k, "dupli", false)?);
            let inverse = object_world_dmat4(e, o)?.inverse();
            op["center"] = json!(
                inverse
                    .transform_point3(json_vec(k.get("center"), DVec3::ZERO)?)
                    .to_array()
            );
            op["axis"] = json!(
                inverse
                    .transform_vector3(json_vec(k.get("axis"), DVec3::Z)?)
                    .to_array()
            );
            name
        }
        "symmetrize" => {
            domain = "verts";
            name
        }
        "solidify" => {
            op["thickness"] = k.get("thickness").cloned().unwrap_or(json!(0.01));
            name
        }
        "flip_normals" => name,
        _ => {
            return Err(ShimError::unsupported(format!(
                "edit mesh operator '{name}'"
            )));
        }
    };
    let ids = match domain {
        "verts" => v,
        "edges" => edges,
        _ => f,
    };
    if ids.is_empty() {
        return Ok(None);
    }
    op["op"] = kernel.into();
    op["selection"] = json!({(domain):ids});
    Ok(Some(op))
}

pub(super) fn add_edit_primitive(
    e: &mut NativeEngine,
    t: &Targets,
    shape: Shape,
    placement: &Placement,
    calc_uvs: bool,
) -> Rna<&'static str> {
    let target = t
        .active(e)
        .ok_or_else(|| ShimError::missing("active edit mesh"))?;
    let world = object_world_dmat4(e, target)?;
    if world.determinant().abs() < 1e-30 {
        return Err(ShimError::value("edit object matrix is singular"));
    }
    let scale = json_vec(placement.scale.as_ref(), DVec3::ONE)?;
    let placed = if let Some(cursor) = &placement.matrix {
        DMat4::from_cols_array(cursor) * DMat4::from_scale(scale)
    } else {
        let rot = json_vec(placement.rotation.as_ref(), DVec3::ZERO)?;
        DMat4::from_scale_rotation_translation(
            scale,
            DQuat::from_euler(EulerRot::ZYX, rot.z, rot.y, rot.x),
            json_vec(placement.location.as_ref(), DVec3::ZERO)?,
        )
    };
    let matrix = world.inverse() * placed;
    let mut mesh = e.bmesh_read(target)?;
    let starts = [mesh.positions.len(), mesh.edges.len(), mesh.faces.len()];
    let mut uv = shape.uvs.into_iter();
    let positions = shape
        .positions
        .into_iter()
        .map(|p| {
            matrix
                .transform_point3(Vec3::from_array(p).as_dvec3())
                .as_vec3()
        })
        .collect();
    let mut faces = Vec::with_capacity(shape.faces.len());
    for face in shape.faces {
        let mut f = Face::new(face.into_iter().map(|i| i as usize));
        if calc_uvs {
            for c in &mut f.corners {
                c.uv = uv.next().map_or(Vec2::ZERO, Vec2::from_array);
            }
        }
        faces.push(f);
    }
    mesh.append_geometry(Mesh {
        positions,
        edges: shape
            .edges
            .into_iter()
            .map(|[a, b]| [a as usize, b as usize])
            .collect(),
        faces,
        attrs: Default::default(),
    })
    .map_err(mesh_error)?;
    let mut selection = EditSelection::from_mesh(&mesh);
    for (flags, start) in selection.flags.iter_mut().zip(starts) {
        flags[..start].fill(0);
        flags[start..].fill(1);
    }
    e.mesh_write_edit_geometry(target, mesh, &selection, calc_uvs)?;
    Ok("FINISHED")
}

pub(super) fn select_primitive(e: &mut NativeEngine, mesh: Handle, active_face: Option<usize>) -> Rna<()> {
    let mut state = e.mesh_edit_selection(mesh)?;
    state.flags.iter_mut().for_each(|f| f.fill(1));
    state.active_face = active_face;
    e.mesh_write_edit_selection(mesh, &state)
}

fn separate_object(
    e: &mut NativeEngine,
    o: Handle,
    k: &Map<String, Value>,
    mesh: Mesh,
    selection: &EditSelection,
) -> Rna<bool> {
    let kind = super::choice(k, "type", "SELECTED", &["SELECTED", "MATERIAL", "LOOSE"])?;
    let mut groups = std::collections::BTreeMap::<usize, [Vec<usize>; 3]>::new();
    if kind == "SELECTED" {
        let mut parts = <[[Vec<usize>; 3]; 2]>::default();
        for (d, flags) in selection.flags.iter().enumerate() {
            for (i, &on) in flags.iter().enumerate() {
                parts[usize::from(on != 0)][d].push(i);
            }
        }
        let [retained, selected] = parts;
        if selected.iter().all(Vec::is_empty) { return Ok(false); }
        groups.extend([(0, retained), (1, selected)]);
    } else if kind == "MATERIAL" {
        let mut used = std::collections::BTreeSet::new();
        let mut verts = std::collections::BTreeSet::new();
        for (i, f) in mesh.faces.iter().enumerate() {
            groups.entry(f.material as usize).or_default()[2].push(i);
            for (a, b) in f.pairs() {
                used.insert([a.vertex.min(b.vertex), a.vertex.max(b.vertex)]);
                verts.insert(a.vertex);
            }
        }
        let loose = groups.first_entry().map(|first| first.into_mut());
        if let Some(loose) = loose {
            loose[1].extend(
                mesh.edges.iter().enumerate().filter_map(|(i, &[a, b])| {
                    (!used.contains(&[a.min(b), a.max(b)])).then_some(i)
                }),
            );
            loose[0].extend((0..mesh.positions.len()).filter(|v| !verts.contains(v)));
        }
    } else {
        let mut graph = vec![Vec::new(); mesh.positions.len()];
        for &[a, b] in &mesh.edges {
            graph[a].push(b);
            graph[b].push(a);
        }
        let mut ids = vec![usize::MAX; mesh.positions.len()];
        for i in 0..ids.len() {
            if ids[i] != usize::MAX {
                continue;
            }
            let mut queue = vec![i];
            ids[i] = i;
            let mut at = 0;
            while at < queue.len() {
                for &j in &graph[queue[at]] {
                    if ids[j] == usize::MAX {
                        ids[j] = i;
                        queue.push(j);
                    }
                }
                at += 1;
            }
            groups.entry(i).or_default()[0] = queue;
        }
        for (i, &[a, _]) in mesh.edges.iter().enumerate() {
            groups.entry(ids[a]).or_default()[1].push(i);
        }
        for (i, f) in mesh.faces.iter().enumerate() {
            groups.entry(ids[f.corners[0].vertex]).or_default()[2].push(i);
        }
    }
    if groups.len() < 2 {
        return Ok(false);
    }
    let data = e
        .ptr(o, "data")?
        .ok_or_else(|| ShimError::missing("Object.data"))?;
    if e.value(data)?.ptr("key") != 0 {
        return Err(ShimError::unsupported(
            "separate cannot copy shape-key IDs yet",
        ));
    }
    let mut parts = groups.into_values();
    let retained = parts.next().unwrap();
    let history = selection.capture_history(&mesh, true);
    for [v, ed, f] in parts {
        let part = mesh.extract_geometry(&v, &ed, &f);
        let mut state = EditSelection::from_mesh(&part);
        state.flags.iter_mut().for_each(|flags| flags.fill(1));
        e.mesh_write_separated_part(o, data, part, &state)?;
    }
    let [v, ed, f] = retained;
    let retained = mesh.retain_geometry(&v, &ed, &f);
    let mut state = EditSelection::from_mesh(&retained);
    state.remap_captured_history(&retained, history);
    e.mesh_write_edit_geometry(o, retained, &state, false)?;
    Ok(true)
}

fn convert_objects(
    e: &mut NativeEngine,
    k: &Map<String, Value>,
    targets: &Targets,
    warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = super::choice(
        k,
        "target",
        "MESH",
        &["MESH", "CURVE", "CURVES", "GREASEPENCIL"],
    )?;
    let keep = boolean(k, "keep_original", false)?;
    reject(k, "merge_customdata", json!(true))?;
    let active = targets.active(e);
    let mut made = Vec::new();
    let mut new_active = None;
    for o in targets.selected(e)? {
        let value = e.value(o)?;
        let ty = value.int("type");
        let object_name = value.id_name().to_owned();
        let gp_conversion = match (ty, kind) {
            (30, "MESH" | "CURVES") => Some(e.gp_convert_to(o, kind, warnings)?),
            (1 | 27, "GREASEPENCIL") => {
                let faces = boolean(k, "faces", true)?;
                let thickness = k
                    .get("thickness")
                    .and_then(Value::as_f64)
                    .unwrap_or(5.)
                    .clamp(1., 100.) as f32;
                let offset = k
                    .get("offset")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.01)
                    .max(0.) as f32;
                Some(e.gp_convert_from(o, faces, thickness, offset, warnings)?)
            }
            _ => None,
        };
        if let Some(data) = gp_conversion {
            let target = if keep { e.object_copy_linked(o)? } else { o };
            e.object_replace_geometry(target, data)?;
            for modifier in e.modifiers(target)? {
                e.remove_modifier(target, modifier)?;
            }
            made.push(target);
            if Some(o) == active {
                new_active = Some(target);
            }
            continue;
        }
        if kind == "GREASEPENCIL" || kind == "CURVES" || !matches!(ty, 1..=5) {
            continue;
        }
        if ty == 2 && kind == "CURVE" {
            if keep {
                let copy = e.object_copy_linked(o)?;
                made.push(copy);
                if Some(o) == active {
                    new_active = Some(copy);
                }
            } else {
                made.push(o);
            }
            continue;
        }
        let Some(mesh) = e.object_polygon_mesh(o, true, warnings)? else {
            return Err(ShimError::unsupported(format!(
                "{object_name}: no evaluated polygon mesh"
            )));
        };
        let materials = if matches!(ty, 2 | 3) && mesh.face_count() == 0 {
            Vec::new()
        } else {
            e.object_conversion_materials(o)?
        };
        let data = if kind == "MESH" {
            e.mesh_from_polygon_result(&object_name, &mesh, mesh.old, &materials)?
        } else {
            e.curve_from_polygon_result(&object_name, &mesh, &materials)?
        };
        let target = if keep { e.object_copy_linked(o)? } else { o };
        e.object_replace_geometry(target, data)?;
        for modifier in e.modifiers(target)? {
            e.remove_modifier(target, modifier)?;
        }
        made.push(target);
        if Some(o) == active {
            new_active = Some(target);
        }
    }
    if made.is_empty() {
        return Ok("CANCELLED");
    }
    if keep {
        e.select(&made, new_active.or_else(|| made.first().copied()))?;
    }
    Ok("FINISHED")
}

pub(super) fn object_world_dmat4(engine: &NativeEngine, handle: Handle) -> Rna<glam::DMat4> {
    let raw = engine.get_json(handle, "matrix_world")?;
    let arr = raw
        .as_array()
        .filter(|a| a.len() == 16)
        .ok_or_else(|| ShimError::invalid("invalid object matrix_world"))?;
    let mut cols = [0.0_f64; 16];
    for (slot, item) in cols.iter_mut().zip(arr) {
        *slot = item
            .as_f64()
            .filter(|v| v.is_finite())
            .ok_or_else(|| ShimError::invalid("non-finite object matrix_world"))?;
    }
    Ok(glam::DMat4::from_cols_array(&cols))
}

fn join_objects(engine: &mut NativeEngine, targets: &Targets) -> Rna<&'static str> {
    use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
    use std::collections::{HashMap, HashSet};

    let active = targets
        .active(engine)
        .ok_or_else(|| ShimError::invalid("object.join: no active mesh object to join into"))?;
    let active_val = engine.value(active)?;
    if active_val.int("type") != 1 {
        return Err(ShimError::invalid(
            "object.join: active object is not a mesh",
        ));
    }
    let active_mesh_handle = engine
        .ptr(active, "data")?
        .ok_or_else(|| ShimError::invalid("object.join: active object has no mesh data"))?;

    // If selected_objects was explicitly provided in context override, use it;
    // otherwise use the scene's current selected objects (even if only `object` /
    // `active_object` was overridden, matching Blender's temp_override).
    let selected_raw = if targets.explicit_selected {
        targets.selected(engine)?
    } else {
        engine.selected_objects()?
    };

    let mut mesh_objects: Vec<Handle> = Vec::new();
    let mut seen_objs: HashSet<Handle> = HashSet::new();
    // Ensure active is first if it is in the selected set or if selected_objects was overridden
    // without active, matching Blender: active must be selected (or explicit active_object).
    let mut selected_meshes: Vec<Handle> = Vec::new();
    for obj in selected_raw {
        if seen_objs.insert(obj)
            && engine.value(obj).is_ok_and(|v| v.int("type") == 1)
            && engine.ptr(obj, "data")?.is_some()
        {
            selected_meshes.push(obj);
        }
    }
    if selected_meshes.is_empty() {
        return Ok("CANCELLED");
    }
    if !selected_meshes.contains(&active) {
        if targets.override_active.is_some() {
            mesh_objects.push(active);
        } else {
            return Ok("CANCELLED");
        }
    } else {
        mesh_objects.push(active);
    }
    for obj in selected_meshes {
        if obj != active {
            mesh_objects.push(obj);
        }
    }
    if mesh_objects.len() == 1 {
        return Ok("FINISHED");
    }

    let active_world = object_world_dmat4(engine, active)?;
    let det = active_world.determinant();
    if !det.is_finite() || det.abs() <= 1e-30 {
        return Err(ShimError::value(
            "object.join: active object transform is not invertible",
        ));
    }
    let active_inv = active_world.inverse();

    #[derive(Clone)]
    enum AttrData {
        Floats(Vec<f32>),
        Ints(Vec<i32>),
    }

    struct SourceAttr {
        name: String,
        domain: MeshAttributeDomain,
        ty: MeshAttributeType,
        data: AttrData,
    }

    struct SourceSnapshot {
        object: Handle,
        rel: glam::DMat4,
        mesh: ba_blend::mesh::Mesh,
        materials: Vec<Option<Handle>>,
        uv_layers: Vec<(String, Vec<[f32; 2]>)>,
        attrs: Vec<SourceAttr>,
    }

    let active_mesh_val = engine.value(active_mesh_handle)?;
    let active_uv_attr = active_mesh_val.string("active_uv_map_attribute").to_owned();
    let default_uv_attr = active_mesh_val
        .string("default_uv_map_attribute")
        .to_owned();
    let active_color_attr = active_mesh_val.string("active_color_attribute").to_owned();
    let default_color_attr = active_mesh_val.string("default_color_attribute").to_owned();

    // Consumed objects which nothing references leave evaluation unchanged.
    let mut rewrite = mesh_objects[1..].iter().all(|&obj| engine.only_listed_in_scene(obj))
        .then(|| engine.begin_mesh_rewrite());

    let mut snapshots: Vec<SourceSnapshot> = Vec::with_capacity(mesh_objects.len());
    for &obj in &mesh_objects {
        let world = object_world_dmat4(engine, obj)?;
        let rel = if obj == active {
            glam::DMat4::IDENTITY
        } else {
            active_inv * world
        };
        let mesh = engine.mesh_read_columns(obj)?;
        let materials = engine.material_slots(obj)?;
        let uv_layers: Vec<(String, Vec<[f32; 2]>)> = mesh
            .uv_maps
            .iter()
            .map(|u| (u.name.clone(), u.values.as_ref().to_vec()))
            .collect();
        let uv_names: HashSet<&str> = uv_layers.iter().map(|(n, _)| n.as_str()).collect();
        let mut attrs = Vec::new();
        for info in engine.mesh_attributes(obj)? {
            let name = info.name.as_str();
            if name.starts_with('.')
                || matches!(
                    name,
                    "position" | "material_index" | "sharp_face" | "sharp_edge"
                )
                || uv_names.contains(name)
            {
                continue;
            }
            let Some(domain) = MeshAttributeDomain::from_name(info.domain) else {
                continue;
            };
            let Some(ty) = MeshAttributeType::from_name(info.data_type) else {
                continue;
            };
            let coll = format!("attributes.{name}");
            let data = match ty {
                MeshAttributeType::Int | MeshAttributeType::Bool => {
                    AttrData::Ints(engine.foreach_get_ints(obj, &coll, "value", 1)?)
                }
                MeshAttributeType::Float => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "value", 1)?)
                }
                MeshAttributeType::Float2 => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "vector", 2)?)
                }
                MeshAttributeType::FloatVector => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "vector", 3)?)
                }
                MeshAttributeType::Quaternion => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "value", 4)?)
                }
                MeshAttributeType::FloatColor | MeshAttributeType::ByteColor => {
                    AttrData::Floats(engine.foreach_get_floats(obj, &coll, "color", 4)?)
                }
            };
            attrs.push(SourceAttr {
                name: info.name,
                domain,
                ty,
                data,
            });
        }
        snapshots.push(SourceSnapshot {
            object: obj,
            rel,
            mesh,
            materials,
            uv_layers,
            attrs,
        });
    }

    // Merge materials (preserve active's slots first, deduplicate joined materials).
    let mut merged_materials: Vec<Option<Handle>> = snapshots[0].materials.clone();
    let mut slot_remaps: Vec<Vec<i32>> = Vec::with_capacity(snapshots.len());
    for (idx, snap) in snapshots.iter().enumerate() {
        if idx == 0 {
            slot_remaps.push((0..snap.materials.len() as i32).collect());
            continue;
        }
        let mut remap = Vec::with_capacity(snap.materials.len());
        for &mat_opt in &snap.materials {
            if let Some(existing) = merged_materials.iter().position(|&m| m == mat_opt) {
                remap.push(existing as i32);
            } else {
                let slot = merged_materials.len() as i32;
                merged_materials.push(mat_opt);
                remap.push(slot);
            }
        }
        slot_remaps.push(remap);
    }

    // Merge geometry: positions, edges, polygons, corners, sharp flags, material_indices.
    let mut positions: Vec<[f32; 3]> = Vec::new();
    let mut edges: Vec<[i32; 2]> = Vec::new();
    let mut sharp_edge: Vec<bool> = Vec::new();
    let mut corner_verts: Vec<i32> = Vec::new();
    let mut corner_edges: Vec<i32> = Vec::new();
    let mut face_offsets: Vec<i32> = Vec::new();
    let mut material_indices: Vec<i32> = Vec::new();
    let mut sharp_face: Vec<bool> = Vec::new();
    let any_sharp_edge = snapshots.iter().any(|s| !s.mesh.sharp_edge.is_empty());
    let any_sharp_face = snapshots.iter().any(|s| !s.mesh.sharp_face.is_empty());
    let any_materials = !merged_materials.is_empty();

    for (snap_idx, snap) in snapshots.iter().enumerate() {
        let v_offset = i32::try_from(positions.len())
            .map_err(|_| ShimError::range("object.join: too many vertices"))?;
        for &p in &snap.mesh.positions {
            let world_p =
                snap.rel
                    .transform_point3(glam::DVec3::new(p[0] as f64, p[1] as f64, p[2] as f64));
            positions.push([world_p.x as f32, world_p.y as f32, world_p.z as f32]);
        }
        let e_offset = i32::try_from(edges.len())
            .map_err(|_| ShimError::range("object.join: too many edges"))?;
        corner_edges.extend(snap.mesh.corner_edges.iter().map(|&edge| edge + e_offset));
        for &[a, b] in &snap.mesh.edges {
            edges.push([a + v_offset, b + v_offset]);
        }
        if any_sharp_edge {
            if snap.mesh.sharp_edge.len() == snap.mesh.edges.len() {
                sharp_edge.extend_from_slice(&snap.mesh.sharp_edge);
            } else {
                sharp_edge.resize(sharp_edge.len() + snap.mesh.edges.len(), false);
            }
        }
        let nfaces = snap.mesh.face_count();
        for face in 0..nfaces {
            if face_offsets.is_empty() {
                face_offsets.push(0);
            }
            let start = snap.mesh.face_offsets[face] as usize;
            let end = snap.mesh.face_offsets[face + 1] as usize;
            for &v in &snap.mesh.corner_verts[start..end] {
                corner_verts.push(v + v_offset);
            }
            face_offsets.push(
                i32::try_from(corner_verts.len())
                    .map_err(|_| ShimError::range("object.join: too many corners"))?,
            );
            if any_materials {
                let raw_mat = snap.mesh.material_indices.get(face).copied().unwrap_or(0);
                let remapped = slot_remaps[snap_idx]
                    .get(raw_mat.max(0) as usize)
                    .copied()
                    .unwrap_or(0);
                material_indices.push(remapped);
            }
            if any_sharp_face {
                sharp_face.push(snap.mesh.sharp_face.get(face).copied().unwrap_or(false));
            }
        }
    }

    // Collect union of UV layer names in order (active's first).
    let mut uv_order: Vec<String> = Vec::new();
    let mut uv_seen: HashSet<String> = HashSet::new();
    for snap in &snapshots {
        for (name, _) in &snap.uv_layers {
            if uv_seen.insert(name.clone()) {
                uv_order.push(name.clone());
            }
        }
    }
    let merged_uvs: Vec<(String, Vec<f32>)> = uv_order
        .iter()
        .map(|name| {
            let mut flat = Vec::with_capacity(corner_verts.len() * 2);
            for snap in &snapshots {
                let ncorners = snap.mesh.corner_verts.len();
                if let Some((_, vals)) = snap.uv_layers.iter().find(|(n, _)| n == name)
                    && vals.len() == ncorners
                {
                    for &[u, v] in vals {
                        flat.push(u);
                        flat.push(v);
                    }
                } else {
                    flat.resize(flat.len() + ncorners * 2, 0.0);
                }
            }
            (name.clone(), flat)
        })
        .collect();

    // Collect union of custom & color attributes by name (active's first).
    let mut attr_order: Vec<(String, MeshAttributeDomain, MeshAttributeType)> = Vec::new();
    let mut attr_index: HashMap<String, usize> = HashMap::new();
    for snap in &snapshots {
        for a in &snap.attrs {
            if !attr_index.contains_key(&a.name) {
                attr_index.insert(a.name.clone(), attr_order.len());
                attr_order.push((a.name.clone(), a.domain, a.ty));
            }
        }
    }

    // Apply merged materials to active mesh BEFORE mesh_replace so material_indices validate cleanly.
    if any_materials {
        engine.clear_materials(active_mesh_handle)?;
        for mat in merged_materials.iter().flatten() {
            engine.append_material(active_mesh_handle, *mat)?;
        }
    }

    // Replace geometry on active's mesh datablock.
    let geometry = MeshGeometry {
        positions,
        edges,
        corner_verts,
        face_offsets,
        uvs: Vec::new(),
        material_indices,
        sharp_face,
        sharp_edge,
    };
    match &mut rewrite {
        Some(rewrite) => engine.mesh_replace_within(rewrite, active_mesh_handle, &geometry, &corner_edges)?,
        None => engine.mesh_replace_dropping_attrs(active_mesh_handle, &geometry)?,
    }

    // Write merged UV layers.
    for (name, flat) in &merged_uvs {
        engine.mesh_attribute_set(
            active_mesh_handle,
            name,
            MeshAttributeDomain::Corner,
            MeshAttributeType::Float2,
            MeshAttributeValues::Floats(flat),
        )?;
    }
    if !active_uv_attr.is_empty() && uv_seen.contains(&active_uv_attr) {
        let _ = engine.set_json(
            active_mesh_handle,
            "active_uv_map_attribute",
            json!(active_uv_attr),
        );
    }
    if !default_uv_attr.is_empty() && uv_seen.contains(&default_uv_attr) {
        let _ = engine.set_json(
            active_mesh_handle,
            "default_uv_map_attribute",
            json!(default_uv_attr),
        );
    }

    // Write merged color & custom attributes across all domains.
    for (name, domain, ty) in &attr_order {
        let width = ty.width();
        let count_of = |snap: &SourceSnapshot| match domain {
            MeshAttributeDomain::Point => snap.mesh.positions.len(),
            MeshAttributeDomain::Edge => snap.mesh.edges.len(),
            MeshAttributeDomain::Face => snap.mesh.face_count(),
            MeshAttributeDomain::Corner => snap.mesh.corner_verts.len(),
        };
        match ty {
            MeshAttributeType::Int | MeshAttributeType::Bool => {
                let mut merged = Vec::new();
                for snap in &snapshots {
                    let n = count_of(snap);
                    if let Some(src) = snap
                        .attrs
                        .iter()
                        .find(|a| a.name == *name && a.domain == *domain)
                    {
                        match &src.data {
                            AttrData::Ints(vals) if vals.len() == n => {
                                merged.extend_from_slice(vals)
                            }
                            AttrData::Floats(vals) if vals.len() == n => {
                                merged.extend(vals.iter().map(|&f| f as i32));
                            }
                            _ => merged.resize(merged.len() + n, 0),
                        }
                    } else {
                        merged.resize(merged.len() + n, 0);
                    }
                }
                engine.mesh_attribute_set(
                    active_mesh_handle,
                    name,
                    *domain,
                    *ty,
                    MeshAttributeValues::Ints(&merged),
                )?;
            }
            _ => {
                let mut merged = Vec::new();
                for snap in &snapshots {
                    let n = count_of(snap) * width;
                    if let Some(src) = snap
                        .attrs
                        .iter()
                        .find(|a| a.name == *name && a.domain == *domain)
                    {
                        match &src.data {
                            AttrData::Floats(vals) if vals.len() == n => {
                                merged.extend_from_slice(vals);
                            }
                            AttrData::Ints(vals) if vals.len() == n => {
                                merged.extend(vals.iter().map(|&v| v as f32));
                            }
                            _ => merged.resize(merged.len() + n, 0.0),
                        }
                    } else {
                        merged.resize(merged.len() + n, 0.0);
                    }
                }
                engine.mesh_attribute_set(
                    active_mesh_handle,
                    name,
                    *domain,
                    *ty,
                    MeshAttributeValues::Floats(&merged),
                )?;
            }
        }
    }
    if !active_color_attr.is_empty() && attr_index.contains_key(&active_color_attr) {
        let _ = engine.set_json(
            active_mesh_handle,
            "active_color_attribute",
            json!(active_color_attr),
        );
    }
    if !default_color_attr.is_empty() && attr_index.contains_key(&default_color_attr) {
        let _ = engine.set_json(
            active_mesh_handle,
            "default_color_attribute",
            json!(default_color_attr),
        );
    }

    // Remove consumed non-active source objects and leave active selected.
    let consumed: Vec<Handle> = snapshots[1..].iter().map(|s| s.object).collect();
    delete(engine, &consumed)?;
    engine.select(&[active], Some(active))?;
    if let Some(mut rewrite) = rewrite {
        if !attr_order.is_empty() {
            engine.note_unchecked_columns(&mut rewrite, active_mesh_handle);
        }
        engine.finish_mesh_rewrite(rewrite);
    }
    Ok("FINISHED")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_mesh_edit_convert_keep_original_preserves_slot_links() -> Rna<()> {
        use ba_core::dom::Kind;
        let mut e = NativeEngine::new()?;
        e.mesh_upload(
            "Panel",
            &[0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.],
            &[0, 1, 2, 3],
            &[4],
            false,
        )?;
        let object = e.find(Kind::Object, "Panel")?;
        let mesh = e.ptr(object, "data")?.unwrap();
        let data_material = e.create(Kind::Material, "Data paint")?;
        let object_material = e.create(Kind::Material, "Override paint")?;
        e.append_material(mesh, data_material)?;
        e.set_material_slot_link(object, 0, "OBJECT")?;
        e.set_material_slot(object, 0, Some(object_material))?;
        e.create_modifier(object, "ARRAY", "Array")?;
        let previous_users = e.value(object_material)?.int("id.us");
        let targets = Targets {
            selected: Some(vec![object]),
            explicit_selected: true,
            override_active: Some(object),
            ..Default::default()
        };
        let opts = Map::from_iter([("keep_original".into(), Value::Bool(true))]);
        assert_eq!(
            convert_objects(&mut e, &opts, &targets, &mut Vec::new())?,
            "FINISHED"
        );
        let applied = e.active_object().unwrap();
        let data = e.ptr(applied, "data")?.unwrap();
        assert_eq!(e.mesh_read(object)?.positions.len(), 4);
        assert_eq!(e.mesh_read(applied)?.positions.len(), 8);
        assert_eq!(e.material_slots(data)?, [Some(data_material)]);
        assert_eq!(e.material_slots(applied)?, [Some(object_material)]);
        assert_eq!(e.material_slot_link(applied, 0)?, "OBJECT");
        assert_eq!(e.value(mesh)?.int("id.us"), 1);
        assert_eq!(e.value(data)?.int("id.us"), 1);
        assert_eq!(e.value(object_material)?.int("id.us"), previous_users + 1);
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_script_evaluated_array_and_temporary_lifetime() {
        use crate::{HandlerRegistry, SessionState};
        use ba_core::dom::ResetSpec;
        use ba_protocol::BaConfig;
        use ba_spec::SpecRegistry;

        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap();
        let mut engine = NativeEngine::from_bytes(&bytes).unwrap();
        let value = HandlerRegistry::new().dispatch(
            "script.run",
            &json!({"code": r#"
const object = D.objects.get("Cube");
object.modifiers.new("Array", "ARRAY");
const depsgraph = C.evaluated_depsgraph_get();
const evalOb = object.evaluated_get(depsgraph);
const temp = evalOb.to_mesh();
const result = {
    authored: object.data.vertices.length,
    evaluated: evalOb.data.vertices.length,
    quads: Array.from(evalOb.data.polygons).filter(p=>p.loop_total===4).length,
    temp: temp.vertices.length,
    idsDuring: D.meshes.length,
};
const authoredX = object.data.vertices[0].co.x;
const snapshotPositions = new Float32Array(temp.vertices.length * 3);
object.data.vertices[0].co.x += 7;
C.scene.frame_set(2);
temp.vertices.foreach_get("co", snapshotPositions);
if (snapshotPositions[0] !== authoredX || temp.vertices[0].co.x !== authoredX)
    throw new Error("temporary mesh read changed after frame and authored edits");
object.data.vertices[0].co.x = authoredX;
const vertex = temp.vertices[0];
vertex.co.x = authoredX + 3;
result.snapshotWrite = vertex.co.x - authoredX;
result.sourceUnchanged = object.data.vertices[0].co.x === authoredX;
const replacement = evalOb.to_mesh();
try { void vertex.co.x; result.replaced = false; } catch (error) {
    result.replaced = error.code === "RNA_REMOVED";
}
evalOb.to_mesh_clear();
result.cleared = false;
try { void replacement.vertices.length; } catch (error) { result.cleared = error.code === "RNA_REMOVED"; }
result.idsAfter = D.meshes.length;
const saved = D.meshes.new_from_object(evalOb);
result.permanent = saved.vertices.length;
result.idsPermanent = D.meshes.length;
return result;
"#}),
            &mut engine,
            &mut SessionState::new("parity-mesh-edit-temp"),
            &mut BaConfig::default(),
            &SpecRegistry::load_all(),
        ).unwrap();
        assert_eq!(
            value["result"],
            json!({
                "authored":8,"evaluated":16,"quads":12,"temp":16,"cleared":true,
                "idsDuring":1,"idsAfter":1,"permanent":16,"idsPermanent":2,
                "snapshotWrite":3,"sourceUnchanged":true,"replaced":true
            })
        );
    }
}

fn shade(engine: &mut NativeEngine, targets: &Targets, smooth: bool) -> Rna<&'static str> {
    let mut any = false;
    for object in targets.selected(engine)? {
        let is_mesh = engine.value(object)?.int("type") == 1;
        if is_mesh {
            engine.mesh_set_smooth_by_handle(object, smooth)?;
        }
        any |= is_mesh;
    }
    if !any {
        return Ok("CANCELLED");
    }
    Ok("FINISHED")
}
