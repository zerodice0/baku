use super::{Op, Rna, Targets, choice, count, number, object_author::{flag, place, placement, require_active}, object_edit::editable_selection, object_transform::matrix};
use ba_core::dom::{Handle, Kind, MeshAttributeDomain, MeshAttributeType, MeshAttributeValues, NativeEngine, ShimError, mesh::{QuadRemeshOptions, QuadRemeshOutcome}};
use glam::{Mat3, Mat4, Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

pub(super) const OPS: &[Op] = &[
    Op { id: "object.curves_random_add", keys: &["align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, t, _| curves_random(e, a, t) },
    Op { id: "object.curves_empty_hair_add", keys: &["align", "location", "rotation", "scale"], poll: |e, t, mode| {
        mode == "OBJECT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 1))
    }, run: empty_hair },
    Op { id: "object.pointcloud_random_add", keys: &["align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, t, _| pointcloud_random(e, a, t) },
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
    Op { id: "object.multires_higher_levels_delete", keys: &["modifier"], poll: multires_poll, run: |e, a, t, _| {
        let object = require_active(e, t)?;
        let Some(modifier) = multires_modifier(e, object, a,t)? else { return Ok("CANCELLED"); };
        e.multires_delete_higher_levels(object, modifier)?;
        Ok("FINISHED")
    } },
    Op { id: "object.multires_base_apply", keys: &["modifier", "apply_heuristic"], poll: multires_poll, run: |e, a, t, _| {
        let object = require_active(e, t)?;
        let Some(modifier) = multires_modifier(e, object, a,t)? else { return Ok("CANCELLED"); };
        let heuristic = flag(a, "apply_heuristic", false)?;
        if e.value(modifier)?.int("totlvl") == 0 { return Ok("FINISHED"); }
        Err(ShimError::unsupported(format!("apply_heuristic={heuristic}: applying a displaced base requires Blender's Multires reshape and limit-surface reprojection")))
    } },
    Op { id: "object.skin_armature_create", keys: &["modifier"], poll: skin_mesh, run: |e, a, t, _| {
        let object = require_active(e, t)?;
        let name = super::object_author::text(a, "modifier", "")?;
        let modifier = if name.is_empty() { e.active_modifier(object)? } else { Some(e.find_modifier(object, name)?) };
        let collection = super::object_author::current_collection(e)?;
        Ok(if e.skin_armature_create(object, modifier, collection)? { "FINISHED" } else { "CANCELLED" })
    } },
    Op { id: "object.lattice_add_to_selected", keys: &["fit_to_selected", "radius", "margin", "add_modifiers", "resolution_u", "resolution_v", "resolution_w", "enter_editmode", "align", "location", "rotation", "scale"], poll: object_mode, run: |e, a, t, _| lattice(e, a, t) },
    Op { id: "object.shade_smooth_by_angle", keys: &["angle", "keep_sharp_edges"], poll: shade_poll, run: |e, a, t, _| shade(e, a, t, Shade::ByAngle) },
    Op { id: "object.shade_auto_smooth", keys: &["use_auto_smooth", "angle"], poll: shade_poll, run: |e, a, t, _| shade_auto(e, a, t) },
    Op { id: "object.visual_geometry_to_objects", keys: &[], poll: visible_active, run: |e, _, t, _| visual(e, t) },
    Op { id: "object.duplicates_make_real", keys: &["use_base_parent", "use_hierarchy"], poll: object_mode, run: |e, a, t, _| realize(e, a, t) },
    Op { id: "object.correctivesmooth_bind", keys: &["modifier"], poll: modifier_poll, run: |e, a, t, _| {
        let object = super::object_author::require_active(e, t)?;
        let Some(modifier) = bind_target(e, object, a, "CORRECTIVE_SMOOTH")? else { return Ok("CANCELLED"); };
        e.toggle_corrective_smooth_bind(object, modifier)?;
        Ok("FINISHED")
    } },
    Op { id: "object.laplaciandeform_bind", keys: &["modifier"], poll: |e, t, m| m != "EDIT" && modifier_poll(e, t, m), run: |e, a, t, _| unsupported_bind(e, a, t, "LAPLACIAN_DEFORM", "the Laplacian anchor solver") },
    Op { id: "object.meshdeform_bind", keys: &["modifier"], poll: modifier_poll, run: |e, a, t, _| unsupported_bind(e, a, t, "MESH_DEFORM", "the harmonic cage binding solver") },
    Op { id: "object.surfacedeform_bind", keys: &["modifier"], poll: modifier_poll, run: |e, a, t, _| unsupported_bind(e, a, t, "SURFACE_DEFORM", "the surface polygon binding solver") },
    Op { id: "object.quadriflow_remesh", keys: &["use_mesh_symmetry", "use_preserve_sharp", "use_preserve_boundary", "preserve_attributes", "smooth_normals", "mode", "target_ratio", "target_edge_length", "target_faces", "mesh_area", "seed"], poll: quadriflow_poll, run: quadriflow },
    Op { id: "object.voxel_remesh", keys: &[], poll: quadriflow_poll, run: |e, _, t, _| {
        let object = require_active(e, t)?;
        Ok(if e.mesh_voxel_remesh(object)? { "FINISHED" } else { "CANCELLED" })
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
    let uv = record.follow("data").map(|mesh| mesh.string("active_uv_map_attribute").to_owned()).unwrap_or_default();
    let world = matrix(e,surface,"matrix_world")?;
    let capture = if existing { None } else { Some(e.object_essentials_node_group(capture_name)?) };
    let dynamics = e.object_essentials_node_group(dynamics_name)?;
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

pub(super) fn multires_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).is_some_and(|object|e.value(object).is_ok_and(|ob|{
        ob.int("type")==1 && ob.ptr("id.lib")==0 && (ob.ptr("id.override_library")==0 ||
            t.member("modifier").or_else(||e.active_modifier(object).ok().flatten())
                .is_none_or(|modifier|e.value(modifier).is_ok_and(|md|md.int("modifier.flag")&1!=0)))
    }))
}

pub(super) fn multires_modifier(e:&NativeEngine,object:Handle,args:&Map<String,Value>,t:&Targets)->Rna<Option<Handle>> {
    let name=super::object_author::text(args,"modifier","")?;
    let modifier=if !name.is_empty(){e.modifier_named(object,name)?}
        else if t.invoked(){t.member("modifier")}
        else{None};
    Ok(modifier.filter(|&md| e.modifier_kind(md).is_ok_and(|kind| kind=="MULTIRES")))
}

const SKIN_RADIUS: &str = "skin_modifier_radius";
const SKIN_ROOT: &str = "skin_modifier_root";

fn skin_mesh(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 1
        && v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0
        && v.follow("data").is_some_and(|mesh| mesh.ptr("id.lib") == 0 && mesh.ptr("id.override_library") == 0)))
}

fn skin_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && skin_mesh(e, t, mode)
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

/// The modifier a bind operator's `modifier` property names, when it has the operator's type.
fn bind_target(e: &NativeEngine, object: Handle, a: &Map<String, Value>, kind: &str) -> Rna<Option<Handle>> {
    let name = super::object_author::text(a, "modifier", "")?;
    let Some(modifier) = e.modifier_named(object, name)? else { return Ok(None); };
    Ok((e.modifier_kind(modifier)? == kind).then_some(modifier))
}

fn unsupported_bind(e: &NativeEngine, a: &Map<String, Value>, t: &Targets, kind: &str, solver: &str) -> Rna<&'static str> {
    let object = super::object_author::require_active(e, t)?;
    if bind_target(e, object, a, kind)?.is_none() { return Ok("CANCELLED"); }
    Err(ShimError::unsupported(format!("{solver} is not available")))
}

/// `edit_modifier_poll_generic`: an editable active object in any mode.
fn modifier_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|r| r.ptr("id.lib") == 0))
}

/// `shade_poll`: not in Edit or Sculpt Mode, and the active object's data is editable.
pub(super) fn shade_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    !matches!(mode, "EDIT" | "SCULPT") && e.active_scene().is_ok()
        && t.active(e).is_none_or(|h| e.value(h).is_ok_and(|r| {
            r.ptr("id.lib") == 0 && r.follow("data").is_some_and(|d| d.ptr("id.lib") == 0)
        }))
}

fn visible_active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|r| ba_blend::scene::object_restrict_bits(r) & 1 == 0))
}

fn mesh_object(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "OBJECT" | "SCULPT") && t.active(e).is_some_and(|h| e.value(h).is_ok_and(|r| r.int("type") == 1 && r.ptr("id.lib") == 0))
}

fn quadriflow_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).and_then(|ob| e.value(ob).ok()).is_some_and(|ob| {
        ob.int("type") == 1 && ob.int("mode") & 1 == 0
            && ba_blend::scene::object_restrict_bits(ob) & 1 == 0 && ob.ptr("id.lib") == 0
            && !ob.list("modifiers").any(|modifier| {
                modifier.ty() == "MultiresModifierData" && modifier.int("totlvl") != 0
            })
            && ob.follow("data").is_some_and(|mesh| {
                mesh.ty() == "Mesh" && mesh.ptr("id.lib") == 0 && mesh.ptr("id.override_library") == 0
                    && !(ob.int("mode") == 2 && mesh.int("flag") & (1 << 10) != 0)
            })
    })
}

fn quadriflow(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    // Ratio and length only update the face count in Blender's popup check callback.
    choice(a, "mode", "FACES", &["FACES", "RATIO", "EDGE"])?;
    for key in ["target_ratio", "target_edge_length", "mesh_area"] {
        if a.get(key).is_some_and(|value| !value.is_number()) {
            return Err(ShimError::value(format!("'{key}' expects a number")));
        }
    }
    let integer = |key: &str, default: i32, min: i32| -> Rna<i32> {
        let Some(value) = a.get(key) else { return Ok(default) };
        let value = value.as_i64().ok_or_else(|| ShimError::value(format!("'{key}' expects an integer")))?;
        let value = i32::try_from(value).map_err(|_| ShimError::range(format!("'{key}' is outside the integer range")))?;
        Ok(value.max(min))
    };
    let options = QuadRemeshOptions {
        target_faces: integer("target_faces", 4000, 1)?,
        seed: integer("seed", 0, 0)? as u32,
        symmetry: flag(a, "use_mesh_symmetry", true)?,
        sharp: flag(a, "use_preserve_sharp", false)?,
        boundary: flag(a, "use_preserve_boundary", false)?,
        preserve_attributes: flag(a, "preserve_attributes", false)?,
        smooth_normals: flag(a, "smooth_normals", false)?,
    };
    if t.invoked() { return Ok("INTERFACE"); }
    let object = require_active(e, t)?;
    match e.mesh_quadriflow(object, options)? {
        QuadRemeshOutcome::Complete => {
            reports.push("QuadriFlow: Remeshing completed".into());
            Ok("FINISHED")
        }
        QuadRemeshOutcome::NonManifold => {
            reports.push("QuadriFlow: The mesh needs to be manifold and have face normals that point in a consistent direction".into());
            Ok("CANCELLED")
        }
        QuadRemeshOutcome::Failed => Err(ShimError::value("QuadriFlow: Remeshing failed")),
    }
}

fn realize(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let base_parent = flag(a, "use_base_parent", false)?;
    let hierarchy = flag(a, "use_hierarchy", false)?;
    let mut selected: HashSet<_> = e.selected_objects()?.into_iter().collect();
    let active = e.active_object();
    for base in editable_selection(e, t)? {
        let instance_type = e.get_json(base, "instance_type")?;
        if instance_type != "NONE" && instance_type != "COLLECTION" {
            return Err(ShimError::unsupported(format!("instance_type={instance_type}: only collection instances can be made real")));
        }
        let collection = if instance_type == "COLLECTION" { e.object_collection_instances([base])? } else { Vec::new() };
        let particles = e.object_particle_instances(base)?;
        let count = collection.len() + particles.len();
        if count == 0 { continue; }
        let scene_root = e.ptr(t.scene(e)?, "collection")?;
        let mut targets = Vec::new();
        for target in e.object_collections(base)? {
            if let Some(root) = scene_root && e.object_collection_contains_collection(root, target)? {
                targets.push(target);
            }
        }
        let mut copies = HashMap::with_capacity(if hierarchy { count } else { 0 });
        let mut instancers = HashMap::new();
        let mut worlds = Vec::with_capacity(count);
        let collection = collection.into_iter().map(|(ob, _, world, _, path, _, _)| (ob, world, path, true));
        let particles = particles.into_iter().map(|(ob, world, path)| (ob, world, path, false));
        for (ob, world, path, collection) in collection.chain(particles) {
            let copy = e.copy_id(ob)?;
            for &target in &targets { e.link_object(target, copy)?; }
            e.apidata_animation_clear(copy)?;
            for constraint in e.constraints(copy)? { e.remove_constraint(copy, constraint)?; }
            e.set_ptr(copy, "parent", None)?;
            e.set_ptr(copy, "instance_collection", None)?;
            e.set_str(copy, "instance_type", "NONE")?;
            e.set_str(copy, "parent_type", "OBJECT")?;
            e.set_str(copy, "parent_bone", "")?;
            e.set_vec(copy, "matrix_parent_inverse", &Mat4::IDENTITY.to_cols_array())?;
            e.set_vec(copy, "matrix_basis", &world)?;
            let ancestry = if collection {
                std::array::from_fn(|i| path.get(i + 1).copied().unwrap_or(i32::MAX))
            } else { path };
            if hierarchy {
                copies.insert((ob, collection, ancestry), copy);
                if collection && base_parent && e.ptr(ob, "instance_collection")?.is_some() {
                    instancers.insert(path, copy);
                }
            }
            worlds.push((ob, copy, world, collection, ancestry));
            selected.insert(copy);
        }
        // Resolve parents only after every copy has its world transform.
        for (ob, copy, world, collection, ancestry) in worlds {
            let local_parent = if hierarchy {
                e.ptr(ob, "parent")?.and_then(|h| copies.get(&(h, collection, ancestry)).copied())
            } else { None };
            let enclosing = base_parent.then(|| {
                if collection { instancers.get(&ancestry).copied().unwrap_or(base) } else { base }
            });
            if let Some(parent) = local_parent.or(enclosing) {
                e.set_ptr(copy, "parent", Some(parent))?;
                if local_parent.is_some() {
                    for property in ["parent_type", "parent_bone", "parent_vertices"] {
                        e.set_json(copy, property, e.get_json(ob, property)?)?;
                    }
                    e.set_vec(copy, "matrix_parent_inverse", &matrix(e, ob, "matrix_parent_inverse")?.to_cols_array())?;
                }
                e.set_vec(copy, "matrix_world", &world)?;
            }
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

fn pointcloud_random(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let mut p = placement(e, a, t)?;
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

fn curves_random(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    const STRANDS: usize = 500;
    const POINTS: usize = 8;
    let mut p = placement(e, a, t)?;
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
    let mut p = placement(e, a, t)?;
    let mut objects = editable_selection(e, t)?;
    objects.retain(|&object| e.value(object).is_ok_and(|row| matches!(row.int("type"), 1..=4 | 22 | 27 | 30)));
    p.scale = Some(json!([radius, radius, radius]));
    if fit && !objects.is_empty() {
        let orientation = if let Some(active) = t.active(e) {
            let world = Mat4::from_cols_array(&e.object_world_matrix(active)?);
            Mat3::from_cols(world.x_axis.truncate().normalize_or_zero(), world.y_axis.truncate().normalize_or_zero(),
                world.z_axis.truncate().normalize_or_zero())
        } else { Mat3::IDENTITY };
        let inverse = if orientation.determinant() == 0.0 { Mat3::IDENTITY } else { orientation.inverse() };
        let mut low = Vec3::splat(f32::INFINITY);
        let mut high = Vec3::splat(f32::NEG_INFINITY);
        for &ob in &objects {
            let row = e.value(ob)?;
            // Files name the vertex count `totvert`; a mesh without geometry has no bounds.
            if row.follow("data").is_none_or(|data| data.ty() == "Mesh" && data.int("totvert").max(data.int("verts_num")) == 0) { continue; }
            let transform = Mat4::from_cols_array(&e.object_world_matrix(ob)?);
            for point in e.object_bound_box(ob, true)? {
                let point = inverse * transform.transform_point3(Vec3::from_array(point));
                low = low.min(point);
                high = high.max(point);
            }
        }
        if low.is_finite() && high.is_finite() {
            let center = orientation * (low + high) * 0.5;
            let size = high - low + Vec3::splat(2.0 * margin);
            let orient = if orientation.determinant() == 0.0 { Quat::IDENTITY } else { Quat::from_mat3(&orientation).normalize() };
            let (x, y, z) = orient.to_euler(glam::EulerRot::XYZEx);
            p.location = Some(json!(center.to_array()));
            p.rotation = Some(json!([x, y, z]));
            p.scale = Some(json!(size.to_array().map(|s| if !s.is_finite() || s <= f32::EPSILON { 1.0 } else { s })));
        }
    }
    let data = e.create(Kind::Lattice, "Lattice")?;
    let lattice = place(e, "Lattice", Some(data), &p)?;
    // Resizing a lattice that an object uses samples the old unit-sized shape.
    e.apidata_lattice_resize(data, dims)?;
    if add_modifiers {
        for ob in objects {
            let kind = if e.value(ob)?.int("type") == 30 { "GREASE_PENCIL_LATTICE" } else { "LATTICE" };
            if e.accepts_object_modifier(ob, kind) {
                let modifier = e.add_object_modifier(ob, kind, None)?;
                e.set_ptr(modifier, "object", Some(lattice))?;
            }
        }
    }
    Ok("FINISHED")
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Shade { Flat, Smooth, ByAngle }

/// `shade_smooth_exec`: flat, smooth and smooth-by-angle on the data of the selected objects,
/// or of the active object alone in a paint mode.
pub(super) fn shade(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, kind: Shade) -> Rna<&'static str> {
    let keep = flag(a, "keep_sharp_edges", true)?;
    let angle = number(a, "angle", f64::from(std::f32::consts::FRAC_PI_6), 0.0, f64::from(std::f32::consts::PI))?;
    let paint = t.active(e).filter(|&ob| e.value(ob).is_ok_and(|v| v.int("mode") & (2 | 4 | 8 | 16) != 0));
    let objects = match paint {
        Some(object) => vec![object],
        None => editable_selection(e, t)?,
    };
    let mut seen = HashSet::new();
    let mut data = Vec::new();
    for ob in objects {
        let Some(item) = e.ptr(ob, "data")? else { continue; };
        if seen.insert(item) { data.push(item); }
        if kind != Shade::ByAngle && e.value(ob)?.int("type") == 1
            && let Some(modifier) = smooth_modifier(e, ob)?
        {
            e.remove_object_modifier(ob, modifier)?;
        }
    }
    let mut changed = false;
    let mut rewrite = e.begin_mesh_rewrite();
    for item in data {
        if e.value(item)?.ptr("id.lib") != 0 { continue; }
        match e.kind(item)? {
            Kind::Mesh => {
                mesh_smooth_set(e, item, kind != Shade::Flat, keep)?;
                if kind == Shade::ByAngle { sharp_from_angle(e, item, angle, keep)?; }
                e.note_rewritten_flags(&mut rewrite, item);
            }
            Kind::Curve => {
                for spline in e.collection_items(item, "splines")? {
                    e.set_bool(spline, "use_smooth", kind == Shade::Smooth)?;
                }
            }
            _ => continue,
        }
        changed = true;
    }
    e.finish_mesh_rewrite(rewrite);
    Ok(if changed { "FINISHED" } else { "CANCELLED" })
}

/// `bke::mesh_smooth_set`: smooth faces carry no `sharp_face` attribute at all.
fn mesh_smooth_set(e: &mut NativeEngine, mesh: Handle, smooth: bool, keep_sharp_edges: bool) -> Rna<()> {
    let names = e.mesh_attributes(mesh)?;
    let has = |name: &str| names.iter().any(|a| a.name == name);
    if !keep_sharp_edges && has("sharp_edge") { e.mesh_attribute_remove(mesh, "sharp_edge")?; }
    if has("sharp_face") { e.mesh_attribute_remove(mesh, "sharp_face")?; }
    if !smooth {
        let row = e.value(mesh)?;
        let faces = row.int("totpoly").max(row.int("faces_num")).max(0) as usize;
        if faces != 0 {
            e.mesh_attribute_set(mesh, "sharp_face", MeshAttributeDomain::Face, MeshAttributeType::Bool,
                MeshAttributeValues::Ints(&vec![1; faces]))?;
        }
    }
    Ok(())
}

/// `bke::mesh_sharp_edges_set_from_angle` on a mesh already made smooth.
fn sharp_from_angle(e: &mut NativeEngine, mesh: Handle, angle: f32, keep: bool) -> Rna<()> {
    if angle >= std::f32::consts::PI { return Ok(()); }
    if angle == 0.0 { return mesh_smooth_set(e, mesh, false, keep); }
    let raw = e.mesh_read_columns(mesh)?;
    if raw.edges.is_empty() { return Ok(()); }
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
        i32::from(raw.sharp_edge.get(i) == Some(&true) || a < normals.len() && b < normals.len()
            && Vec3::from_array(normals[a]).dot(Vec3::from_array(normals[b])) < cos)
    }).collect();
    e.mesh_attribute_set(mesh, "sharp_edge", MeshAttributeDomain::Edge, MeshAttributeType::Bool,
        MeshAttributeValues::Ints(&sharp))?;
    Ok(())
}

/// The object's first "Smooth by Angle" modifier.
fn smooth_modifier(e: &NativeEngine, object: Handle) -> Rna<Option<Handle>> {
    for modifier in e.modifiers(object)? {
        if e.value(modifier)?.ty() != "NodesModifierData" { continue; }
        let Some(tree) = e.ptr(modifier, "node_group")? else { continue; };
        if smooth_asset_angle(e, tree)?.is_some() { return Ok(Some(modifier)); }
    }
    Ok(None)
}

/// `shade_auto_smooth_exec`: add or retune the pinned "Smooth by Angle" modifier, or remove it.
fn shade_auto(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let angle = number(a, "angle", f64::from(std::f32::consts::FRAC_PI_6), 0.0, f64::from(std::f32::consts::PI))?;
    let enable = flag(a, "use_auto_smooth", true)?;
    let mut asset = None;
    for ob in editable_selection(e, t)? {
        if !enable {
            if let Some(modifier) = smooth_modifier(e, ob)? { e.remove_object_modifier(ob, modifier)?; }
            continue;
        }
        if e.value(ob)?.int("type") == 1 && let Some(mesh) = e.ptr(ob, "data")? {
            mesh_smooth_set(e, mesh, true, true)?;
        }
        if !e.accepts_object_modifier(ob, "NODES") { continue; }
        let (tree, socket) = match &asset {
            Some(pair) => pair,
            None => &*asset.insert(smooth_asset(e)?),
        };
        let modifier = match smooth_modifier(e, ob)? {
            Some(modifier) => modifier,
            None => {
                let modifier = e.add_object_modifier(ob, "NODES", Some("Smooth by Angle"))?;
                e.set_ptr(modifier, "node_group", Some(*tree))?;
                e.set_json(modifier, "use_pin_to_last", Value::Bool(true))?;
                modifier
            }
        };
        e.set_f64(modifier, socket, f64::from(angle))?;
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
    let tree = e.object_essentials_node_group(SMOOTH_ASSET)?;
    let angle = smooth_asset_angle(e, tree)?.ok_or_else(|| ShimError::missing("Smooth by Angle input"))?;
    Ok((tree, angle))
}

fn visual(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let active = t.active(e);
    let objects = t.selected(e)?;
    let master = e.ptr(t.scene(e)?, "collection")?;
    let mut next = Vec::new();
    for source in objects {
        let raw = e.value(source)?;
        let ty = raw.int("type");
        let name = raw.id_name().to_owned();
        let basis = matrix(e, source, "matrix_basis")?;
        let object = if ty == 0 {
            let Some(collection) = e.ptr(source, "instance_collection")? else { continue; };
            let name = e.value(collection)?.id_name().to_owned();
            let object = e.create_unlinked_object(&name, None)?;
            e.set_ptr(object, "instance_collection", Some(collection))?;
            e.set_str(object, "instance_type", "COLLECTION")?;
            object
        } else {
            let Some(data) = visual_component(e, source, ty, &name)? else { continue; };
            e.create_unlinked_object(&name, Some(data))?
        };
        for collection in e.object_collections(source)? {
            if let Some(master) = master
                && e.object_collection_contains_collection(master, collection)?
            {
                e.link_object(collection, object)?;
            }
        }
        e.set_vec(object, "matrix_basis", &basis.to_cols_array())?;
        if let Some(parent) = e.ptr(source, "parent")? {
            let inverse = matrix(e, source, "matrix_parent_inverse")?;
            e.set_ptr(object, "parent", Some(parent))?;
            e.set_vec(object, "matrix_parent_inverse", &inverse.to_cols_array())?;
        }
        next.push(object);
    }
    e.select(&next, next.first().copied().or(active))?;
    Ok("FINISHED")
}

fn visual_component(e: &mut NativeEngine, source: Handle, ty: i64, name: &str) -> Rna<Option<Handle>> {
    let Some(data) = e.ptr(source, "data")? else { return Ok(None); };
    let record = e.value(data)?;
    let has_gn = e.modifiers(source)?.into_iter().any(|m| {
        e.value(m).is_ok_and(|v| v.ty() == "NodesModifierData" && v.int("modifier.mode") & 1 != 0)
    });
    let copy = match ty {
        2 if !has_gn && (record.int("flag") & 1 != 0 || record.int("flag") & 6 == 0)
            && (record.int("bevel_mode") != 1 || record.ptr("bevobj") == 0)
            && record.float("extrude") == 0.0 && record.float("bevel_radius") == 0.0 =>
            return e.legacy_curves_component(data, name),
        27 if e.curves_curve_count(data)? != 0 => Some(e.copy_id(data)?),
        28 if e.pointcloud_point_count(data)? != 0 => Some(e.copy_id(data)?),
        30 if !e.collection_items(data, "layers")?.is_empty() => Some(e.copy_id(data)?),
        1..=5 => None,
        _ => return Ok(None),
    };
    if let Some(copy) = copy {
        e.set_str(copy, "name", name)?;
        return Ok(Some(copy));
    }
    let plain_mesh = ty == 1 && e.modifiers(source)?.into_iter()
        .all(|modifier| e.value(modifier).is_ok_and(|v| matches!(v.ty(), "ParticleSystemModifierData" | "CollisionModifierData")));
    let mut materials = Vec::new();
    let mut warnings = Vec::new();
    let evaluate = !plain_mesh || e.value(source)?.int("mode") & 1 == 0;
    let Some(polygon) = e.object_polygon_mesh_in(source, evaluate, &mut warnings, Some(&mut materials))?
    else { return Ok(None); };
    if let Some(warning) = warnings.into_iter().next() { return Err(ShimError::invalid(warning)); }
    if polygon.mesh.positions.is_empty() { return Ok(None); }
    let used = if polygon.mesh.face_count() == 0 { 0 } else {
        polygon.mesh.material_indices.iter().copied().max().map_or(1, |i| i.max(0) as usize + 1)
    };
    if plain_mesh { materials = e.material_slots(source)?; }
    materials.resize(used, None);
    if plain_mesh {
        let copy = e.copy_id(data)?;
        e.mesh_detach_shape_keys(copy)?;
        if e.mesh_read(copy)?.positions != polygon.mesh.positions {
            e.foreach_set_floats(copy, "vertices", "co", polygon.mesh.positions.as_flattened())?;
        }
        if e.material_slots(copy)? != materials { e.set_mesh_materials(copy, &materials)?; }
        e.set_str(copy, "name", name)?;
        Ok(Some(copy))
    } else {
        Ok(Some(e.mesh_from_polygon_result(name, &polygon.mesh, polygon.source_old, &materials)?))
    }
}
