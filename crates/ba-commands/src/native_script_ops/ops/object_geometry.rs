use super::{Op, Rna, Targets, choice, count, number, object_author::{flag, place, placement, require_active}, object_edit::editable_selection, object_transform::matrix};
use ba_core::dom::{Handle, Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine, ShimError};
use glam::{Mat4, Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.curves_random_add", keys: &["align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, _, _| curves_random(e, a) },
    Op { id: "object.curves_empty_hair_add", keys: &["align", "location", "rotation", "scale"], poll: |e, t, mode| {
        mode == "OBJECT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 1))
    }, run: empty_hair },
    Op { id: "object.pointcloud_random_add", keys: &["align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, _, _| pointcloud_random(e, a) },
    Op { id: "object.skin_loose_mark_clear", keys: &["action"], poll: skin_edit, run: |e, a, t, _| {
        let action = choice(a, "action", "MARK", &["MARK", "CLEAR"])?;
        let ob = require_active(e, t)?;
        let selection = e.mesh_edit_selection(ob)?;
        if !has_attribute(e, ob, SKIN_RADIUS)? {
            let changed = e.edit_legacy_skin_vertices(ob, |v, _, flags| {
                if selection.flags[0][v] != 0 && selection.hidden[0][v] == 0 {
                    *flags = (*flags & !2) | (u32::from(action == "MARK") << 1);
                }
            })?;
            return Ok(if changed { "FINISHED" } else { "CANCELLED" });
        }
        let mut loose = skin_bools(e, ob, "skin_modifier_loose", selection.flags[0].len())?;
        for v in selection.domain_ids(0) { loose[v] = i32::from(action == "MARK"); }
        write_skin_bools(e, ob, "skin_modifier_loose", &loose)?;
        Ok("FINISHED")
    } },
    Op { id: "object.skin_radii_equalize", keys: &[], poll: skin_edit, run: |e, _, t, _| {
        let ob = require_active(e, t)?;
        let selection = e.mesh_edit_selection(ob)?;
        if !has_attribute(e, ob, SKIN_RADIUS)? {
            let changed = e.edit_legacy_skin_vertices(ob, |v, radii, _| {
                if selection.flags[0][v] != 0 && selection.hidden[0][v] == 0 {
                    let average = (radii[0] + radii[1]) * 0.5;
                    radii.fill(average);
                }
            })?;
            return Ok(if changed { "FINISHED" } else { "CANCELLED" });
        }
        let mut radii = e.foreach_get_floats(ob, "attributes", SKIN_RADIUS, 2)?;
        for v in selection.domain_ids(0) {
            let avg = (radii[2*v] + radii[2*v+1]) * 0.5;
            radii[2*v..2*v+2].fill(avg);
        }
        write_skin_radii(e, ob, &radii)?;
        Ok("FINISHED")
    } },
    Op { id: "object.skin_root_mark", keys: &[], poll: skin_edit, run: |e, _, t, _| skin_roots(e, require_active(e, t)?) },
    Op { id: "object.multires_higher_levels_delete", keys: &["modifier"], poll: mesh_object, run: |e, a, t, _| {
        let object = require_active(e, t)?;
        let Some(modifier) = multires_modifier(e, object, a)? else { return Ok("CANCELLED"); };
        e.multires_delete_higher_levels(object, modifier)?;
        Ok("FINISHED")
    } },
    Op { id: "object.multires_base_apply", keys: &["modifier", "apply_heuristic"], poll: mesh_object, run: |e, a, t, _| {
        let object = require_active(e, t)?;
        let Some(modifier) = multires_modifier(e, object, a)? else { return Ok("CANCELLED"); };
        let heuristic = flag(a, "apply_heuristic", false)?;
        if e.value(modifier)?.int("totlvl") == 0 { return Ok("FINISHED"); }
        Err(ShimError::unsupported(format!("apply_heuristic={heuristic}: applying a displaced base requires Blender's Multires reshape and limit-surface reprojection")))
    } },
    Op { id: "object.skin_armature_create", keys: &["modifier"], poll: mesh_object, run: |e, a, t, _| {
        let object = require_active(e, t)?;
        let name = super::object_author::text(a, "modifier", "")?;
        let modifier = if name.is_empty() { e.active_modifier(object)? } else { Some(e.find_modifier(object, name)?) };
        let collection = super::object_author::current_collection(e)?;
        Ok(if e.skin_armature_create(object, modifier, collection)? { "FINISHED" } else { "CANCELLED" })
    } },
    Op { id: "object.lattice_add_to_selected", keys: &["fit_to_selected", "radius", "margin", "add_modifiers", "resolution_u", "resolution_v", "resolution_w", "enter_editmode", "align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, t, _| lattice(e, a, t) },
    Op { id: "object.shade_smooth_by_angle", keys: &["angle", "keep_sharp_edges"], poll: object_mode, run: |e, a, t, _| shade(e, a, t, false) },
    Op { id: "object.shade_auto_smooth", keys: &["use_auto_smooth", "angle"], poll: object_mode, run: |e, a, t, _| shade(e, a, t, true) },
    Op { id: "object.visual_geometry_to_objects", keys: &[], poll: object_mode, run: |e, _, t, _| visual(e, t) },
    Op { id: "object.duplicates_make_real", keys: &["use_base_parent", "use_hierarchy"], poll: object_mode, run: |e, a, t, _| realize(e, a, t) },
    Op { id: "object.correctivesmooth_bind", keys: &["modifier"], poll: mesh_object, run: |e, a, t, _| {
        let object = super::object_author::require_active(e, t)?;
        let name = super::object_author::text(a, "modifier", "")?;
        let modifier = if name.is_empty() { e.active_modifier(object)? } else { Some(e.find_modifier(object, name)?) };
        let Some(modifier) = modifier else { return Ok("CANCELLED"); };
        if e.modifier_kind(modifier)? != "CORRECTIVE_SMOOTH" {
            return Err(ShimError::value(format!("modifier={name:?}: expected a Corrective Smooth modifier")));
        }
        e.toggle_corrective_smooth_bind(object, modifier)?;
        Ok("FINISHED")
    } },
    Op { id: "object.laplaciandeform_bind", keys: &["modifier"], poll: mesh_object, run: |_, a, _, _| unsupported_bind(a, "the Laplacian anchor solver") },
    Op { id: "object.meshdeform_bind", keys: &["modifier"], poll: mesh_object, run: |_, a, _, _| unsupported_bind(a, "the harmonic cage binding solver") },
    Op { id: "object.surfacedeform_bind", keys: &["modifier"], poll: mesh_object, run: |_, a, _, _| unsupported_bind(a, "the surface polygon binding solver") },
    Op { id: "object.quadriflow_remesh", keys: &["use_mesh_symmetry", "use_preserve_sharp", "use_preserve_boundary", "preserve_attributes", "smooth_normals", "mode", "target_ratio", "target_edge_length", "target_faces", "seed"], poll: mesh_object, run: |_, _, _, _| {
        Err(ShimError::unsupported("the QuadriFlow solver and its attribute projection are not available"))
    } },
    Op { id: "object.voxel_remesh", keys: &[], poll: mesh_object, run: |_, _, _, _| {
        Err(ShimError::unsupported("OpenVDB voxel remeshing with Blender's surface attribute projection is not available"))
    } },
];

fn object_mode(e: &NativeEngine, _: &Targets, mode: &str) -> bool { mode == "OBJECT" && e.active_scene().is_ok() }

fn empty_hair(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let _ = choice(args,"align","WORLD",&["WORLD","VIEW","CURSOR"])?;
    for field in ["location","rotation","scale"] { let _ = super::vector3(args,field)?; }
    let surface = require_active(e,t)?;
    let record = e.value(surface)?;
    if record.ptr("id.lib") != 0 { return Err(ShimError::unsupported("Capture Rest Geometry cannot be added to a linked surface")); }
    let capture_name = "Capture Rest Geometry";
    let dynamics_name = "Hair Dynamics";
    let existing = record.list("modifiers").any(|modifier| {
        modifier.ty() == "NodesModifierData" && modifier.follow("node_group").is_some_and(|tree| tree.id_name() == capture_name)
    });
    let group = |name, library: &str| -> Rna<_> {
        e.items(Kind::ShaderNodeTree).into_iter().find(|&group| e.value(group).is_ok_and(|value| {
            value.id_name() == name && value.string("idname") == "GeometryNodeTree"
                && value.follow("id.lib").is_some_and(|lib| {
                    let path = lib.string(if lib.field("filepath").is_some() { "filepath" } else { "name" });
                    std::path::Path::new(path).file_name().is_some_and(|file| file == library)
                })
        })).ok_or_else(|| ShimError::unsupported(format!("the Blender Essentials {name:?} geometry node group must already be linked from {library}")))
    };
    let capture = if existing { None } else { Some(group(capture_name,"geometry_nodes_essentials.blend")?) };
    let dynamics = group(dynamics_name,"geometry_nodes_dynamics_assets.blend")?;
    let uv = record.follow("data").map(|mesh| mesh.string("active_uv_map_attribute").to_owned()).unwrap_or_default();
    let world = matrix(e,surface,"matrix_world")?;
    let data = e.create(Kind::Curves,"Curves")?;
    e.curves_attribute_set_floats(data,"position","POINT",3,&[])?;
    let curves = place(e,"Curves",Some(data),&super::Placement::of(&Map::new())?)?;
    e.set_vec(curves,"matrix_world",&world.to_cols_array())?;
    e.curves_set_surface(data,surface,&uv)?;
    e.set_object_parent(curves,surface,true)?;
    if let Some(group) = capture {
        let modifier = e.add_object_modifier(surface,"NODES",Some(capture_name))?;
        e.set_ptr(modifier,"node_group",Some(group))?;
        e.set_nodes_asset_visibility(modifier,true)?;
    }
    let modifier = e.add_object_modifier(curves,"NODES",Some(dynamics_name))?;
    e.set_ptr(modifier,"node_group",Some(dynamics))?;
    e.set_nodes_asset_visibility(modifier,true)?;
    e.set_modifier_pin_last(modifier,true)?;
    e.set_bool(surface,"add_rest_position_attribute",true)?;
    Ok("FINISHED")
}

fn multires_modifier(e: &NativeEngine, object: Handle, args: &Map<String, Value>) -> Rna<Option<Handle>> {
    let name = super::object_author::text(args, "modifier", "")?;
    let modifier = if name.is_empty() { e.active_modifier(object)? } else { e.modifier_named(object, name)? };
    Ok(modifier.filter(|&md| e.modifier_kind(md).is_ok_and(|kind| kind == "MULTIRES")))
}

const SKIN_RADIUS: &str = "skin_modifier_radius";
const SKIN_ROOT: &str = "skin_modifier_root";

fn skin_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && t.active(e).is_some_and(|ob| {
        e.value(ob).is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0
            && v.follow("data").is_some_and(|mesh| mesh.ptr("id.lib") == 0 && mesh.ptr("id.override_library") == 0))
            && e.collection_items(ob, "modifiers").is_ok_and(|modifiers| modifiers.into_iter().any(|m| e.modifier_kind(m).is_ok_and(|kind| kind == "SKIN")))
    })
}

fn has_attribute(e: &NativeEngine, ob: Handle, name: &str) -> Rna<bool> {
    Ok(e.mesh_attributes(ob)?.iter().any(|attr| attr.name == name))
}

fn skin_bools(e: &NativeEngine, ob: Handle, name: &str, len: usize) -> Rna<Vec<i32>> {
    if has_attribute(e, ob, name)? { e.foreach_get_ints(ob, "attributes", name, 1) } else { Ok(vec![0; len]) }
}

fn write_skin_bools(e: &mut NativeEngine, ob: Handle, name: &str, values: &[i32]) -> Rna<()> {
    e.mesh_attribute_set(ob, name, MeshAttributeDomain::Point, MeshAttributeType::Bool, MeshAttributeValues::Ints(values))
}

fn write_skin_radii(e: &mut NativeEngine, ob: Handle, radii: &[f32]) -> Rna<()> {
    e.mesh_attribute_set(ob, SKIN_RADIUS, MeshAttributeDomain::Point, MeshAttributeType::Float2, MeshAttributeValues::Floats(radii))
}

fn skin_roots(e: &mut NativeEngine, ob: Handle) -> Rna<&'static str> {
    let mesh = e.mesh_read(ob)?;
    let selection = e.mesh_edit_selection(ob)?;
    let n = mesh.positions.len();
    let mut marks = vec![None; n];
    let mut adjacency = vec![Vec::new(); n];
    for [a, b] in mesh.edges {
        adjacency[a as usize].push(b as usize);
        adjacency[b as usize].push(a as usize);
    }
    let mut pending = Vec::new();
    for root in selection.domain_ids(0) {
        if marks[root].is_some() { continue; }
        marks[root] = Some(true);
        pending.push(root);
        while let Some(v) = pending.pop() {
            for &neighbor in &adjacency[v] {
                if marks[neighbor].is_none() {
                    marks[neighbor] = Some(false);
                    pending.push(neighbor);
                }
            }
        }
    }
    if !has_attribute(e, ob, SKIN_RADIUS)? {
        if e.edit_legacy_skin_vertices(ob, |v, _, flags| {
            if let Some(mark) = marks[v] { *flags = (*flags & !1) | u32::from(mark); }
        })? { return Ok("FINISHED"); }
        write_skin_radii(e, ob, &vec![0.25; 2*n])?;
    }
    let has_root = has_attribute(e, ob, SKIN_ROOT)?;
    let mut roots = skin_bools(e, ob, SKIN_ROOT, n)?;
    if !has_root && n > 0 { roots[0] = 1; }
    for (root, flag) in roots.iter_mut().zip(marks) {
        if let Some(flag) = flag { *root = i32::from(flag); }
    }
    write_skin_bools(e, ob, SKIN_ROOT, &roots)?;
    Ok("FINISHED")
}

fn unsupported_bind(a: &Map<String, Value>, solver: &str) -> Rna<&'static str> {
    let modifier = super::object_author::text(a, "modifier", "")?;
    Err(ShimError::unsupported(format!("modifier={modifier:?}: {solver} is not available")))
}

fn mesh_object(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "OBJECT" | "SCULPT") && t.active(e).is_some_and(|h| e.value(h).is_ok_and(|r| r.int("type") == 1 && r.ptr("id.lib") == 0))
}

fn realize(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let base_parent = flag(a, "use_base_parent", false)?;
    let hierarchy = flag(a, "use_hierarchy", false)?;
    let mut selected: HashSet<_> = e.selected_objects()?.into_iter().collect();
    let active = e.active_object();
    for base in editable_selection(e, t)? {
        let instance_type = e.get_json(base, "instance_type")?;
        if e.value(base)?.ptr("particlesystem.first") != 0 {
            return Err(ShimError::unsupported("particle instances cannot be made real"));
        }
        if instance_type == "NONE" { continue; }
        if instance_type != "COLLECTION" {
            return Err(ShimError::unsupported(format!("instance_type={instance_type}: only collection instances can be made real")));
        }
        let Some(collection) = e.ptr(base, "instance_collection")? else { continue; };
        let owner = e.value(collection)?;
        let off = if owner.field("instance_offset").is_some() { "instance_offset" } else { "dupli_ofs" };
        let placement = matrix(e, base, "matrix_world")? * Mat4::from_translation(-Vec3::from_array(owner.floats(off)));
        let source = e.collection_items(collection, "all_objects")?;
        let master = e.ptr(e.active_scene()?, "collection")?;
        let mut targets = Vec::new();
        for container in master.into_iter().chain(e.items(Kind::Collection)) {
            if e.collection_items(container, "objects")?.contains(&base) { targets.push(container); }
        }
        let mut copies = HashMap::with_capacity(source.len());
        let mut worlds = Vec::with_capacity(source.len());
        for ob in source {
            if e.get_json(ob, "instance_type")? != "NONE" {
                return Err(ShimError::unsupported("nested collection instances cannot be made real"));
            }
            let world = placement * matrix(e, ob, "matrix_world")?;
            let copy = e.copy_id(ob)?;
            for &target in &targets { e.link_object(target, copy)?; }
            e.set_ptr(copy, "parent", None)?;
            e.set_ptr(copy, "instance_collection", None)?;
            e.set_str(copy, "parent_type", "OBJECT")?;
            e.set_str(copy, "parent_bone", "")?;
            e.set_vec(copy, "matrix_parent_inverse", &Mat4::IDENTITY.to_cols_array())?;
            worlds.push((ob, copy, world));
            copies.insert(ob, copy);
            selected.insert(copy);
        }
        // Resolve parents only after all copies exist.
        for (ob, copy, world) in worlds {
            let old_parent = e.ptr(ob, "parent")?;
            let local_parent = old_parent.and_then(|h| copies.get(&h).copied()).filter(|_| hierarchy);
            if let Some(parent) = local_parent.or(base_parent.then_some(base)) {
                e.set_ptr(copy, "parent", Some(parent))?;
                if local_parent.is_some() {
                    let kind = e.get_json(ob, "parent_type")?;
                    e.set_json(copy, "parent_type", kind)?;
                    let bone = e.get_json(ob, "parent_bone")?;
                    e.set_json(copy, "parent_bone", bone)?;
                    let inverse = matrix(e, ob, "matrix_parent_inverse")?;
                    e.set_vec(copy, "matrix_parent_inverse", &inverse.to_cols_array())?;
                }
            }
            e.set_vec(copy, "matrix_world", &world.to_cols_array())?;
        }
        e.set_ptr(base, "instance_collection", None)?;
        e.set_str(base, "instance_type", "NONE")?;
        selected.remove(&base);
    }
    e.select(&selected.into_iter().collect::<Vec<_>>(), active)?;
    Ok("FINISHED")
}

use super::blender_random::BlenderRandom;

impl BlenderRandom {
    fn cube(&mut self) -> [f32; 3] {
        // Blender draws the three constructor arguments in reverse order.
        let z = 2.0 * self.probability() - 1.0;
        let y = 2.0 * self.probability() - 1.0;
        let x = 2.0 * self.probability() - 1.0;
        [x, y, z]
    }

    fn sphere(&mut self) -> Vec3 {
        let phi = self.probability() * std::f32::consts::TAU;
        let z = 2.0 * self.probability() - 1.0;
        let ring = (1.0 - z * z).sqrt();
        let (sin, cos) = phi.sin_cos();
        Vec3::new(ring * sin, ring * cos, z)
    }
}

fn pointcloud_random(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    let mut p = placement(e, a)?;
    p.scale = None;
    let mut rng = BlenderRandom::new(0);
    let mut locations = [[0.0; 3]; 400];
    let mut radii = [0.0; 400];
    for (location, radius) in locations.iter_mut().zip(&mut radii) {
        *location = rng.cube();
        *radius = 0.05 * rng.probability();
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
    let mut rng = BlenderRandom::new(0);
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
    let mut rewrite = (!auto).then(|| e.begin_mesh_rewrite());
    for ob in editable_selection(e, t)? {
        let Some(mesh) = e.ptr(ob, "data")? else { continue; };
        if e.kind(mesh)? != Kind::Mesh {
            return Err(ShimError::unsupported("shading by angle on non-mesh geometry"));
        }
        if seen.insert(mesh) {
            let raw = e.mesh_read_columns(mesh)?;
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
                if let Some(rewrite) = &mut rewrite {
                    e.note_rewritten_flags(rewrite, mesh);
                }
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
    if let Some(rewrite) = rewrite {
        e.finish_mesh_rewrite(rewrite);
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
