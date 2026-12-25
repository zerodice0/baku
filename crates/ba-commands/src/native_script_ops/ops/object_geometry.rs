use super::{Op, Rna, Targets, count, number, object_author::{flag, place, placement}, object_edit::editable_selection, object_transform::matrix};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use glam::{Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

pub(super) const OPS: &[Op] = &[
    Op { id: "object.curves_random_add", keys: &["align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, _, _| curves_random(e, a) },
    Op { id: "object.pointcloud_random_add", keys: &["align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, _, _| pointcloud_random(e, a) },
    Op { id: "object.lattice_add_to_selected", keys: &["fit_to_selected", "radius", "margin", "add_modifiers", "resolution_u", "resolution_v", "resolution_w", "enter_editmode", "align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, t, _| lattice(e, a, t) },
    Op { id: "object.shade_smooth_by_angle", keys: &["angle", "keep_sharp_edges"], poll: object_mode, run: |e, a, t, _| shade(e, a, t, false) },
    Op { id: "object.shade_auto_smooth", keys: &["use_auto_smooth", "angle"], poll: object_mode, run: |e, a, t, _| shade(e, a, t, true) },
    Op { id: "object.visual_geometry_to_objects", keys: &[], poll: object_mode, run: |e, _, t, _| visual(e, t) },
];

fn object_mode(e: &NativeEngine, _: &Targets, mode: &str) -> bool { mode == "OBJECT" && e.active_scene().is_ok() }

struct GeometryRng(u64);

impl GeometryRng {
    fn new() -> Self { Self(0x330e) }

    fn unit(&mut self) -> f32 {
        self.0 = self.0.wrapping_mul(0x5deece66d).wrapping_add(11) & 0xffff_ffff_ffff;
        (self.0 >> 17) as f32 / 2_147_483_648.0
    }

    fn cube(&mut self) -> [f32; 3] {
        // Blender draws the three constructor arguments in reverse order.
        let z = 2.0 * self.unit() - 1.0;
        let y = 2.0 * self.unit() - 1.0;
        let x = 2.0 * self.unit() - 1.0;
        [x, y, z]
    }

    fn sphere(&mut self) -> Vec3 {
        let phi = self.unit() * std::f32::consts::TAU;
        let z = 2.0 * self.unit() - 1.0;
        let ring = (1.0 - z * z).sqrt();
        let (sin, cos) = phi.sin_cos();
        Vec3::new(ring * sin, ring * cos, z)
    }
}

fn pointcloud_random(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    let mut p = placement(e, a)?;
    p.scale = None;
    let mut rng = GeometryRng::new();
    let mut locations = [[0.0; 3]; 400];
    let mut radii = [0.0; 400];
    for (location, radius) in locations.iter_mut().zip(&mut radii) {
        *location = rng.cube();
        *radius = 0.05 * rng.unit();
    }
    let data = e.create(Kind::PointCloud, "PointCloud")?;
    e.pointcloud_upload(data, &locations, &[], &[("radius", &radii)], None)?;
    place(e, "PointCloud", Some(data), &p)?;
    Ok("FINISHED")
}

fn curves_random(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    const STRANDS: usize = 500;
    const POINTS: usize = 8;
    let mut p = placement(e, a)?;
    p.scale = None;
    let mut rng = GeometryRng::new();
    let mut locations = Vec::with_capacity(STRANDS * POINTS);
    let mut radii = Vec::with_capacity(STRANDS * POINTS);
    let tip = (POINTS - 1) as f32;
    for _ in 0..STRANDS {
        let direction = rng.sphere();
        let mut point = direction;
        for i in 0..POINTS {
            locations.push(point.to_array());
            radii.push(0.02 * (1.0 - i as f32 / tip));
            point += (direction + Vec3::from_array(rng.cube())) / POINTS as f32;
        }
    }
    let data = e.create(Kind::Curves, "Curves")?;
    e.curves_add(data, &[POINTS as i32; STRANDS])?;
    e.curves_attribute_set_floats(data, "position", "POINT", 3, locations.as_flattened())?;
    e.curves_attribute_set_floats(data, "radius", "POINT", 1, &radii)?;
    place(e, "Curves", Some(data), &p)?;
    Ok("FINISHED")
}

fn lattice(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let fit = flag(a, "fit_to_selected", true)?;
    let add_modifiers = flag(a, "add_modifiers", true)?;
    let margin = number(a, "margin", 0.0, 0.0, f32::MAX as f64)?;
    let radius = number(a, "radius", 1.0, 0.0, super::SIZE_MAX)?;
    let dims = [count(a, "resolution_u", 2, 1, 64)?, count(a, "resolution_v", 2, 1, 64)?, count(a, "resolution_w", 2, 1, 64)?];
    let mut p = placement(e, a)?;
    let objects = editable_selection(e, t)?;
    p.scale = Some(json!([radius, radius, radius]));
    if fit && !objects.is_empty() {
        let mut supported = objects.iter().copied().filter(|&h| e.value(h).is_ok_and(|v| matches!(v.int("type"), 1..=5 | 22)));
        if let Some(first) = supported.next() {
            let second = supported.next();
            let rotation = if second.is_none() { matrix(e, first, "matrix_world")?.to_scale_rotation_translation().1 } else { Quat::IDENTITY };
            let inverse = rotation.inverse();
            let mut low = Vec3::splat(f32::INFINITY);
            let mut high = Vec3::splat(f32::NEG_INFINITY);
            for ob in std::iter::once(first).chain(second).chain(supported) {
                let m = matrix(e, ob, "matrix_world")?;
                let mut warnings = Vec::new();
                let mesh = e.object_polygon_mesh_in(ob, true, &mut warnings, None)?;
                if let Some(mesh) = mesh {
                    if let Some(first) = warnings.first() { return Err(ShimError::unsupported(first.clone())); }
                    for &point in &mesh.mesh.positions {
                        let point = inverse * m.transform_point3(Vec3::from_array(point));
                        low = low.min(point);
                        high = high.max(point);
                    }
                } else { return Err(ShimError::unsupported("fit_to_selected=true: selected geometry has no supported bounds")); }
            }
            if low.is_finite() && high.is_finite() {
                let center = rotation * (low + high) * 0.5;
                let size = high - low + Vec3::splat(2.0 * margin);
                let (x, y, z) = rotation.to_euler(glam::EulerRot::XYZEx);
                p.location = Some(json!(center.to_array()));
                p.rotation = Some(json!([x, y, z]));
                p.scale = Some(json!(size.to_array().map(|s| if s <= 1e-6 { 1.0 } else { s })));
            }
        }
    }
    let data = e.create(Kind::Lattice, "Lattice")?;
    e.apidata_lattice_resize(data, dims)?;
    let lattice = place(e, "Lattice", Some(data), &p)?;
    if add_modifiers {
        for ob in objects {
            if e.accepts_object_modifier(ob, "LATTICE") {
                let modifier = e.add_object_modifier(ob, "LATTICE", None)?;
                e.set_ptr(modifier, "object", Some(lattice))?;
            }
        }
    }
    Ok("FINISHED")
}

fn shade(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, auto: bool) -> Rna<&'static str> {
    let angle = number(a, "angle", f64::from(std::f32::consts::FRAC_PI_6), 0.0, f64::from(std::f32::consts::PI))?;
    let keep = flag(a, "keep_sharp_edges", true)?;
    let enable = auto && flag(a, "use_auto_smooth", true)?;
    let mut asset = None;
    let mut seen = HashSet::new();
    for ob in editable_selection(e, t)? {
        let Some(mesh) = e.ptr(ob, "data")? else { continue; };
        if e.kind(mesh)? != Kind::Mesh {
            return Err(ShimError::unsupported("shading by angle on non-mesh geometry"));
        }
        if seen.insert(mesh) {
            let raw = e.mesh_read(mesh)?;
            if auto {
                e.foreach_set_ints(mesh, "polygons", "use_smooth", &vec![i32::from(enable); raw.face_count()])?;
            } else {
                let normals = ba_core::dom::api_mesh_normals(&raw, "FACE")?;
                let mut face_pair = vec![[usize::MAX; 2]; raw.edges.len()];
                for (face, range) in raw.face_offsets.windows(2).enumerate() {
                    for &edge in &raw.corner_edges[range[0] as usize..range[1] as usize] {
                        let pair = &mut face_pair[edge as usize];
                        if pair[0] == usize::MAX { pair[0] = face; }
                        else if pair[1] == usize::MAX { pair[1] = face; }
                        else { pair[0] = usize::MAX - 1; }
                    }
                }
                let cos = angle.cos();
                let sharp: Vec<_> = face_pair.iter().enumerate().map(|(i, &[a, b])| {
                    i32::from((keep && raw.sharp_edge.get(i) == Some(&true)) || a < normals.len() && b < normals.len()
                        && Vec3::from_array(normals[a]).dot(Vec3::from_array(normals[b])) < cos)
                }).collect();
                e.foreach_set_ints(mesh, "polygons", "use_smooth", &vec![1; raw.face_count()])?;
                e.foreach_set_ints(mesh, "edges", "use_edge_sharp", &sharp)?;
            }
        }
        if auto {
            let mut retained = false;
            for modifier in e.modifiers(ob)? {
                if e.value(modifier)?.ty() != "NodesModifierData" { continue; }
                let Some(tree) = e.ptr(modifier, "node_group")? else { continue; };
                let Some(socket) = smooth_asset_angle(e, tree)? else { continue; };
                if enable {
                    e.set_f64(modifier, &socket, f64::from(angle))?;
                    retained = true;
                } else {
                    e.remove_object_modifier(ob, modifier)?;
                }
            }
            if enable && !retained {
                let (tree, socket) = match &asset {
                    Some(pair) => pair,
                    None => &*asset.insert(smooth_asset(e)?),
                };
                let modifier = e.add_object_modifier(ob, "NODES", Some("Smooth by Angle"))?;
                e.set_ptr(modifier, "node_group", Some(*tree))?;
                e.set_f64(modifier, socket, f64::from(angle))?;
                e.set_json(modifier, "use_pin_to_last", Value::Bool(true))?;
            }
        }
    }
    Ok("FINISHED")
}

const SMOOTH_ASSET: &str = "Smooth by Angle";
const SMOOTH_CATALOG: &str = "9e98eca8-e987-44d3-88a1-6633d0a8ad82";

fn smooth_asset_angle(e: &NativeEngine, tree: Handle) -> Rna<Option<String>> {
    let raw = e.value(tree)?;
    if !raw.id_name().starts_with(SMOOTH_ASSET) || raw.string("idname") != "GeometryNodeTree" {
        return Ok(None);
    }
    let Some(meta) = e.ptr(tree, "asset_data")? else { return Ok(None); };
    if e.get_json(meta, "catalog_id")? != SMOOTH_CATALOG { return Ok(None); }
    Ok(e.tree_interface_sockets(tree)?.into_iter().find_map(|(id, name, ty, _, output)| {
        (!output && name == "Angle" && ty == "NodeSocketFloat").then_some(id)
    }))
}

fn smooth_asset(e: &mut NativeEngine) -> Rna<(Handle, String)> {
    for tree in e.items(Kind::ShaderNodeTree) {
        if let Some(angle) = smooth_asset_angle(e, tree)? { return Ok((tree, angle)); }
    }
    let tree = e.create_node_group(SMOOTH_ASSET, "GeometryNodeTree")?;
    let interface = |e: &mut NativeEngine, name, ty, output| {
        e.geometry_interface_new(tree, None, name, "", Some((ty, output)), false)
    };
    let mesh_out = interface(e, "Mesh", "NodeSocketGeometry", true)?;
    let mesh_in = interface(e, "Mesh", "NodeSocketGeometry", false)?;
    let angle = interface(e, "Angle", "NodeSocketFloat", false)?;
    let ignore = interface(e, "Ignore Sharpness", "NodeSocketBool", false)?;
    e.set_f64(angle, "default_value", f64::from(std::f32::consts::FRAC_PI_6))?;
    e.set_f64(angle, "min_value", 0.0)?;
    e.set_f64(angle, "max_value", f64::from(std::f32::consts::PI))?;
    let identifier = |h| -> Rna<String> { Ok(e.value(h)?.string("identifier").to_owned()) };
    let (mesh_out, mesh_in, angle, ignore) =
        (identifier(mesh_out)?, identifier(mesh_in)?, identifier(angle)?, identifier(ignore)?);

    let mut node = |ty, name| e.create_node(tree, ty, name);
    let edge_smooth = node("GeometryNodeSetShadeSmooth", "Set Shade Smooth")?;
    let face_smooth = node("GeometryNodeSetShadeSmooth", "Set Shade Smooth")?;
    let output = node("NodeGroupOutput", "Group Output")?;
    let edge_angle = node("GeometryNodeInputMeshEdgeAngle", "Edge Angle")?;
    let input = node("NodeGroupInput", "Group Input")?;
    let was_edge_smooth = node("GeometryNodeInputEdgeSmooth", "Is Edge Smooth")?;
    let was_face_smooth = node("GeometryNodeInputShadeSmooth", "Is Shade Smooth")?;
    let compare = node("FunctionNodeCompare", "Compare")?;
    e.sync_group_node_sockets(input, Some(tree))?;
    e.sync_group_node_sockets(output, Some(tree))?;
    let smooth_edge_if = e.create_node(tree, "FunctionNodeBooleanMath", "Boolean Math")?;
    let select_edge_if = e.create_node(tree, "FunctionNodeBooleanMath", "Boolean Math")?;
    let smooth_face_if = e.create_node(tree, "FunctionNodeBooleanMath", "Boolean Math")?;
    for (node, field, value) in [
        (edge_smooth, "domain", "EDGE"), (face_smooth, "domain", "FACE"),
        (compare, "operation", "LESS_EQUAL"), (smooth_edge_if, "operation", "AND"),
        (select_edge_if, "operation", "OR"), (smooth_face_if, "operation", "OR"),
    ] {
        e.set_str(node, field, value)?;
    }
    for (from, out, to, input) in [
        (input, mesh_in.as_str(), edge_smooth, "Geometry"),
        (edge_angle, "Unsigned Angle", compare, "A"),
        (input, &angle, compare, "B"),
        (compare, "Result", smooth_edge_if, "Boolean"),
        (was_face_smooth, "Smooth", smooth_face_if, "Boolean"),
        (input, &ignore, smooth_face_if, "Boolean_001"),
        (smooth_face_if, "Boolean", smooth_edge_if, "Boolean_001"),
        (was_edge_smooth, "Smooth", select_edge_if, "Boolean"),
        (input, &ignore, select_edge_if, "Boolean_001"),
        (select_edge_if, "Boolean", edge_smooth, "Selection"),
        (smooth_edge_if, "Boolean", edge_smooth, "Shade Smooth"),
        (edge_smooth, "Geometry", face_smooth, "Geometry"),
        (face_smooth, "Geometry", output, &mesh_out),
    ] {
        let find = |sockets: Vec<Handle>, identifier| {
            sockets.into_iter().find(|&socket| e.value(socket).is_ok_and(|v| v.string("identifier") == identifier))
                .ok_or_else(|| ShimError::missing(format!("Smooth by Angle socket {identifier}")))
        };
        let from_socket = find(e.outputs(from)?, out)?;
        let to_socket = find(e.inputs(to)?, input)?;
        e.create_link(tree, from, from_socket, to, to_socket)?;
    }
    e.set_json(tree, "is_modifier", Value::Bool(true))?;
    e.asset_assign_catalog(tree, SMOOTH_CATALOG, "Normals")?;
    if let Some(meta) = e.ptr(tree, "asset_data")? {
        e.set_str(meta, "description", "Set the sharpness of mesh edges based on the angle between the neighboring faces")?;
    }
    Ok((tree, angle))
}

fn visual(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let active = t.active(e);
    let mut next_active = None;
    let mut next = Vec::new();
    let objects = editable_selection(e, t)?;
    if objects.is_empty() { return Ok("CANCELLED"); }
    let mut pending = Vec::new();
    for ob in objects {
        let raw = e.value(ob)?;
        if raw.int("type") == 0 && raw.ptr("instance_collection") == 0 { continue; }
        if raw.int("type") != 1 {
            return Err(ShimError::unsupported("visual geometry with non-mesh components or collection instances"));
        }
        if raw.int("partype") & 15 != 0 {
            return Err(ShimError::unsupported("visual geometry from bone- or vertex-parented objects"));
        }
        pending.push((ob, raw.id_name().to_owned(), matrix(e, ob, "matrix_basis")?));
    }
    let collection = super::object_author::current_collection(e)?;
    for (source, name, basis) in pending {
        let mut materials = Vec::new();
        let mut warnings = Vec::new();
        let polygon = e.object_polygon_mesh_in(source, true, &mut warnings, Some(&mut materials))?
            .ok_or_else(|| ShimError::unsupported("evaluated object has no polygon mesh"))?;
        if let Some(warning) = warnings.into_iter().next() { return Err(ShimError::unsupported(warning)); }
        let source_data = e.ptr(source, "data")?.ok_or_else(|| ShimError::missing("source mesh data"))?;
        let data_name = e.value(source_data)?.id_name().to_owned();
        let mesh = e.mesh_from_polygon_result(&data_name, &polygon.mesh, polygon.source_old, &materials)?;
        let ob = e.create_unlinked_object(&name, Some(mesh))?;
        e.link_object(collection, ob)?;
        e.set_vec(ob, "matrix_basis", &basis.to_cols_array())?;
        if let Some(parent) = e.ptr(source, "parent")? {
            let inverse = matrix(e, source, "matrix_parent_inverse")?;
            e.set_ptr(ob, "parent", Some(parent))?;
            e.set_vec(ob, "matrix_parent_inverse", &inverse.to_cols_array())?;
        }
        if Some(source) == active { next_active = Some(ob); }
        next.push(ob);
    }
    if next.is_empty() { return Ok("CANCELLED"); }
    e.select(&next, next_active.or(active).or_else(|| next.first().copied()))?;
    Ok("FINISHED")
}
