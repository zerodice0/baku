//! `blender/exp/{gather,nodes,joints,skins,cameras,lights,light_spots}.py` and the
//! instancing and variant parts of `exporter.py` and `primitives.py`.

use super::material::{self, Gathered};
use super::mesh::{self, Skin};
use super::tree::{self, Type, axis_basis, decompose, inverse};
use super::{Exporter, Lighting, doc};
use ba_core::dom::{Handle, Kind};
use ba_protocol::CommandError;
use glam::{Mat4, Quat, Vec3};
use serde_json::{Map, Value, json};
use std::collections::{HashMap, HashSet};

/// A node before its children have document indices.
#[derive(Default)]
struct NodeData {
    json: Map<String, Value>,
    children: Vec<usize>,
    skin: Option<usize>,
    index: Option<usize>,
    vnode: Option<usize>,
}

struct SkinData {
    name: String,
    joints: Vec<usize>,
    inverse: Vec<f32>,
    index: Option<usize>,
}

#[derive(Default)]
struct Arena {
    nodes: Vec<NodeData>,
    skins: Vec<SkinData>,
    /// Node data of each gathered tree node.
    of: HashMap<usize, usize>,
    /// Skin of each armature tree node.
    skin_of: HashMap<usize, Option<usize>>,
}

pub(super) struct SceneOut {
    pub name: String,
    pub nodes: Vec<usize>,
    pub extras: Option<Value>,
}

/// The rotation and scale of a Blender value on glTF axes.
fn swizzle_location(v: Vec3, yup: bool) -> [f32; 3] {
    if yup { [v.x, v.z, -v.y] } else { v.to_array() }
}

/// (x, y, z, w).
fn swizzle_rotation(q: Quat, yup: bool) -> [f32; 4] {
    if yup {
        [q.x, q.z, -q.y, q.w]
    } else {
        [q.x, q.y, q.z, q.w]
    }
}

fn swizzle_scale(v: Vec3, yup: bool) -> [f32; 3] {
    if yup { [v.x, v.z, v.y] } else { v.to_array() }
}

fn round_near(v: f32, target: f32) -> f32 {
    if (v - target).abs() > 2.0e-6 { v } else { target }
}

fn set_trs(json: &mut Map<String, Value>, t: [f32; 3], r: [f32; 4], s: [f32; 3]) {
    for key in ["translation", "rotation", "scale"] {
        json.remove(key);
    }
    if t != [0.0; 3] {
        json.insert("translation".into(), json!(t));
    }
    if r != [0.0, 0.0, 0.0, 1.0] {
        json.insert("rotation".into(), json!(r));
    }
    if s != [1.0; 3] {
        json.insert("scale".into(), json!(s));
    }
}

fn decomposed(m: Mat4, yup: bool) -> ([f32; 3], [f32; 4], [f32; 3]) {
    let (t, r, s) = decompose(m);
    (
        swizzle_location(t, yup),
        swizzle_rotation(r, yup),
        swizzle_scale(s, yup),
    )
}

pub(super) fn gather_scene(x: &mut Exporter<'_>, scene: Handle) -> Result<SceneOut, CommandError> {
    tree::construct(x, scene)?;
    let mut arena = Arena::default();
    let roots = x.tree.roots.clone();
    let mut top = Vec::new();
    let mut joint_roots: Vec<usize> = Vec::new();
    for root in roots {
        if x.tree.remove_armatures && x.tree.nodes[root].kind == Type::Bone {
            top.push(joint(x, &mut arena, root)?);
            if let Some(armature) = x.tree.nodes[root].armature
                && !joint_roots.contains(&armature)
            {
                joint_roots.push(armature);
            }
        } else {
            top.push(node(x, &mut arena, root)?);
        }
    }
    for armature in joint_roots {
        bone_children(x, &mut arena, armature)?;
    }
    neutral_bones(x, &mut arena)?;

    let mut nodes = Vec::with_capacity(top.len());
    for data in top {
        nodes.push(emit(x, &mut arena, data));
    }
    // Armatures nothing is skinned to still have their skins.
    if x.o.skins {
        for armature in x.tree.all_of(Type::Armature) {
            let used = x.tree.nodes.iter().any(|n| {
                n.keep && n.kind == Type::Object && n.armature == Some(armature)
            });
            if !used && let Some(skin) = gather_skin(x, &mut arena, armature)? {
                for joint in arena.skins[skin].joints.clone() {
                    emit(x, &mut arena, joint);
                }
                emit_skin(x, &mut arena, skin);
            }
        }
    }

    let collection = (!x.o.collection.is_empty())
        .then(|| x.engine.find(Kind::Collection, &x.o.collection).ok())
        .flatten();
    let name = if x.o.collection.is_empty() {
        x.id_name(scene)
    } else {
        x.o.collection.clone()
    };
    let extras = x.extras(collection.unwrap_or(scene));
    Ok(SceneOut {
        name,
        nodes,
        extras,
    })
}

/// Children first, then the node itself, as the exporter's traversal numbers them.
fn emit(x: &mut Exporter<'_>, arena: &mut Arena, data: usize) -> usize {
    if let Some(index) = arena.nodes[data].index {
        return index;
    }
    let children: Vec<usize> = arena.nodes[data]
        .children
        .clone()
        .into_iter()
        .map(|c| emit(x, arena, c))
        .collect();
    let skin = arena.nodes[data].skin.map(|skin| {
        for joint in arena.skins[skin].joints.clone() {
            emit(x, arena, joint);
        }
        emit_skin(x, arena, skin)
    });
    let mut json = std::mem::take(&mut arena.nodes[data].json);
    if !children.is_empty() {
        json.insert("children".into(), json!(children));
    }
    if let Some(skin) = skin {
        json.insert("skin".into(), json!(skin));
    }
    let index = x.doc.nodes.len();
    x.doc.nodes.push(Value::Object(json));
    arena.nodes[data].index = Some(index);
    if let Some(vnode) = arena.nodes[data].vnode {
        x.tree.nodes[vnode].node = Some(index);
    }
    index
}

fn emit_skin(x: &mut Exporter<'_>, arena: &mut Arena, skin: usize) -> usize {
    if let Some(index) = arena.skins[skin].index {
        return index;
    }
    let joints: Vec<usize> = arena.skins[skin]
        .joints
        .iter()
        .map(|&j| arena.nodes[j].index.unwrap_or_default())
        .collect();
    let data = &arena.skins[skin];
    let inverse = x.doc.data(
        bytemuck::cast_slice(&data.inverse),
        None,
        doc::FLOAT,
        data.inverse.len() / 16,
        "MAT4",
    );
    let json = json!({"inverseBindMatrices": inverse, "joints": joints, "name": data.name});
    let index = x.doc.skins.len();
    x.doc.skins.push(json);
    arena.skins[skin].index = Some(index);
    index
}

fn push(arena: &mut Arena, data: NodeData) -> usize {
    arena.nodes.push(data);
    arena.nodes.len() - 1
}

/// A bone as a joint node.
fn joint(x: &mut Exporter<'_>, arena: &mut Arena, vnode: usize) -> Result<usize, CommandError> {
    if let Some(&found) = arena.of.get(&vnode) {
        return Ok(found);
    }
    let n = &x.tree.nodes[vnode];
    let matrix = match n.parent {
        Some(parent) => inverse(x.tree.nodes[parent].world) * n.world,
        None => n.world,
    };
    let mut json = Map::new();
    json.insert("name".into(), json!(x.tree.name(vnode)));
    let (t, r, s) = decomposed(matrix, x.o.yup);
    set_trs(&mut json, t, r, s);
    let handle = n
        .leaf_of
        .is_none()
        .then(|| {
            let object = n.object?;
            Some(x.tree.armatures.get(&object)?.bones[n.bone?].handle)
        })
        .flatten();
    if let Some(extras) = handle.and_then(|h| x.extras(h)) {
        json.insert("extras".into(), extras);
    }
    let bones: Vec<usize> = x.tree.nodes[vnode]
        .children
        .iter()
        .copied()
        .filter(|&c| x.tree.nodes[c].kind == Type::Bone)
        .collect();
    let mut children = Vec::with_capacity(bones.len());
    for child in bones {
        children.push(joint(x, arena, child)?);
    }
    let data = push(
        arena,
        NodeData {
            json,
            children,
            vnode: Some(vnode),
            ..NodeData::default()
        },
    );
    arena.of.insert(vnode, data);
    Ok(data)
}

/// Objects parented to the bones of an armature hang below their joints.
fn bone_children(x: &mut Exporter<'_>, arena: &mut Arena, armature: usize) -> Result<(), CommandError> {
    for bone in x.tree.nodes[armature].bones.clone() {
        let children: Vec<usize> = x.tree.nodes[bone]
            .children
            .iter()
            .copied()
            .filter(|&c| x.tree.nodes[c].kind != Type::Bone)
            .collect();
        for child in children {
            let parent = x.tree.nodes[child].parent_bone.unwrap_or(bone);
            let Some(&joint) = arena.of.get(&parent) else {
                continue;
            };
            let data = node(x, arena, child)?;
            let matrix = inverse(x.tree.nodes[parent].world) * x.tree.nodes[child].world;
            let (t, r, s) = decomposed(matrix, x.o.yup);
            set_trs(&mut arena.nodes[data].json, t, r, s);
            arena.nodes[joint].children.push(data);
        }
    }
    Ok(())
}

fn skin_of(
    x: &mut Exporter<'_>,
    arena: &mut Arena,
    vnode: usize,
) -> Result<Option<usize>, CommandError> {
    let n = &x.tree.nodes[vnode];
    if n.kind == Type::Collection || n.kind == Type::Instance {
        return Ok(None);
    }
    let (Some(info), Some(armature)) = (x.tree.info(vnode), n.armature) else {
        return Ok(None);
    };
    if info.kind == tree::OBJ_LATTICE {
        return Ok(None);
    }
    let Some(Some(target)) = info.armature_modifier else {
        return Ok(None);
    };
    let (handle, data) = (info.handle, info.data);
    // A mesh below a bone of its own armature would make a cycle.
    let mut ancestor = x.tree.by_old.get(&handle.old()).copied();
    let mut steps = 0;
    while let Some(at) = ancestor {
        let info = &x.tree.infos[at];
        if info.parent_type == 7 && info.parent == target.old() {
            return Ok(None);
        }
        steps += 1;
        if steps > x.tree.infos.len() {
            break;
        }
        ancestor = x.tree.by_old.get(&info.parent).copied();
    }
    // Some vertex must be in some group.
    let mut warnings = Vec::new();
    let weighted = data.is_some()
        && x.engine
            .object_polygon_mesh_in(handle, false, &mut warnings, None)?
            .is_some_and(|read| {
                !read.mesh.vertex_groups.is_empty() && read.mesh.weights.iter().any(|w| !w.is_empty())
            });
    if !weighted {
        return Ok(None);
    }
    gather_skin(x, arena, armature)
}

fn gather_skin(
    x: &mut Exporter<'_>,
    arena: &mut Arena,
    armature: usize,
) -> Result<Option<usize>, CommandError> {
    if let Some(&found) = arena.skin_of.get(&armature) {
        return Ok(found);
    }
    let mut found = None;
    let bones = x.tree.nodes[armature].bones.clone();
    let object = x.tree.nodes[armature].object;
    if x.o.skins
        && !bones.is_empty()
        && let Some(object) = object
    {
        // Every joint node exists before the skin lists it.
        let roots = x.tree.root_bones(armature, false);
        for root in roots {
            joint(x, arena, root)?;
        }
        let world = x.world(x.tree.infos[object].handle)?;
        let axis = axis_basis(x.o.yup);
        let mut joints = Vec::with_capacity(bones.len());
        let mut matrices = Vec::with_capacity(bones.len() * 16);
        for bone in bones {
            joints.push(joint(x, arena, bone)?);
            let n = &x.tree.nodes[bone];
            let Some(info) = n
                .bone
                .and_then(|b| Some(&x.tree.armatures.get(&object)?.bones[b]))
            else {
                continue;
            };
            // A leaf joint binds to its bone's tail, which already carries the
            // armature's transform and the axis change.
            let rest = match n.leaf_of {
                Some(leaf) => x.tree.nodes[leaf].tail_world,
                None => info.rest,
            };
            matrices.extend_from_slice(&inverse(axis * (world * rest)).to_cols_array());
        }
        arena.skins.push(SkinData {
            name: x.tree.infos[object].name.clone(),
            joints,
            inverse: matrices,
            index: None,
        });
        found = Some(arena.skins.len() - 1);
    }
    arena.skin_of.insert(armature, found);
    Ok(found)
}

/// The joint vertices without weights follow.
fn neutral_bones(x: &mut Exporter<'_>, arena: &mut Arena) -> Result<(), CommandError> {
    let mut added = HashSet::new();
    let needing: Vec<(usize, usize)> = (0..x.tree.nodes.len())
        .filter(|&v| x.tree.nodes[v].need_neutral_bone)
        .filter_map(|v| Some((v, x.tree.nodes[v].armature?)))
        .collect();
    for (mesh, armature) in needing {
        let Some(&data) = arena.of.get(&mesh) else {
            continue;
        };
        let Some(skin) = arena.nodes[data].skin else {
            x.warn(format!(
                "{} has no skin, skipping adding neutral bone data on it.",
                x.tree.name(mesh)
            ));
            continue;
        };
        if !added.insert(armature) {
            continue;
        }
        let Some(object) = x.tree.nodes[armature].object else {
            continue;
        };
        let axis = axis_basis(x.o.yup);
        let mut json = Map::new();
        json.insert("name".into(), json!("neutral_bone"));
        let (t, r, s) = decompose(axis);
        set_trs(&mut json, t.to_array(), [r.x, r.y, r.z, r.w], s.to_array());
        let bone = push(
            arena,
            NodeData {
                json,
                ..NodeData::default()
            },
        );
        let matrix = inverse(axis * x.world(x.tree.infos[object].handle)?);
        arena.skins[skin].joints.push(bone);
        arena.skins[skin]
            .inverse
            .extend_from_slice(&matrix.to_cols_array());
        if let Some(&parent) = arena.of.get(&armature) {
            arena.nodes[parent].children.push(bone);
        }
    }
    Ok(())
}

fn node_mesh(
    x: &mut Exporter<'_>,
    arena: &mut Arena,
    vnode: usize,
    skin: Option<usize>,
) -> Result<Option<usize>, CommandError> {
    let n = &x.tree.nodes[vnode];
    if n.kind == Type::Collection {
        return Ok(None);
    }
    let Some(object) = n.object else {
        return Ok(None);
    };
    if let Some(instance) = &n.instance {
        let entity = instance.entity;
        let scene = x.instance_scene()?;
        let Some(mesh) = scene
            .entities
            .get(&entity)
            .and_then(|e| scene.meshes.get(&e.geometry))
        else {
            return Ok(None);
        };
        return Ok(mesh::gather_instance(x, mesh, object)?.map(|b| b.mesh));
    }
    let info = &x.tree.infos[object];
    if !matches!(
        info.kind,
        tree::OBJ_MESH
            | tree::OBJ_CURVE
            | tree::OBJ_SURFACE
            | tree::OBJ_FONT
            | tree::OBJ_POINTCLOUD
    ) || n.force_empty
    {
        return Ok(None);
    }
    let skin = match skin {
        Some(skin) => {
            let armature = x.tree.nodes[vnode].armature.and_then(|a| x.tree.nodes[a].object);
            match armature {
                Some(armature) => Some(Skin {
                    armature_world: x.world(x.tree.infos[armature].handle)?,
                    joints: arena.skins[skin]
                        .joints
                        .iter()
                        .map(|&j| {
                            arena.nodes[j]
                                .json
                                .get("name")
                                .and_then(Value::as_str)
                                .unwrap_or_default()
                                .to_owned()
                        })
                        .collect(),
                }),
                None => None,
            }
        }
        None => None,
    };
    let built = mesh::gather(x, object, skin.as_ref())?;
    if built.as_ref().is_some_and(|b| b.neutral_bone) {
        x.tree.nodes[vnode].need_neutral_bone = true;
    }
    Ok(built.map(|b| b.mesh))
}

fn node(x: &mut Exporter<'_>, arena: &mut Arena, vnode: usize) -> Result<usize, CommandError> {
    if let Some(&found) = arena.of.get(&vnode) {
        return Ok(found);
    }
    let mut skin = skin_of(x, arena, vnode)?;
    x.tree.nodes[vnode].skin = skin;
    let mut json = Map::new();
    let n = &x.tree.nodes[vnode];
    let kind = n.kind;
    let collection = n.collection;
    let object = n.object;
    let is_instance = n.instance.is_some();
    let handle = match collection {
        Some(collection) => Some(collection),
        None if !is_instance => object.map(|o| x.tree.infos[o].handle),
        None => None,
    };
    let name = match collection {
        Some(collection) => x.id_name(collection),
        None if is_instance => "GN Instance".to_owned(),
        None => x.tree.name(vnode),
    };
    json.insert("name".into(), json!(name));
    if kind == Type::Camera
        && let Some(data) = object.and_then(|o| x.tree.infos[o].data)
        && let Some(camera) = camera(x, data)?
    {
        json.insert("camera".into(), json!(camera));
    }
    let children: Vec<usize> = x.tree.nodes[vnode].children.clone();
    let mut below = Vec::new();
    for child in children {
        if x.tree.nodes[child].kind != Type::Bone {
            below.push(node(x, arena, child)?);
        } else if x.tree.remove_armatures || kind == Type::Armature {
            below.push(joint(x, arena, child)?);
        }
    }
    if kind == Type::Armature {
        bone_children(x, arena, vnode)?;
    }
    if kind == Type::Light
        && let Some(object) = object
        && let Some(data) = x.tree.infos[object].data
    {
        let world = x.tree.nodes[vnode].world;
        if let Some(light) = light(x, data, world)? {
            json.insert(
                "extensions".into(),
                json!({"KHR_lights_punctual": {"light": light}}),
            );
        }
    }
    if let Some(extras) = handle.and_then(|h| x.extras(h)) {
        json.insert("extras".into(), extras);
    }
    let mesh = node_mesh(x, arena, vnode, skin)?;
    match mesh {
        Some(mesh) => {
            json.insert("mesh".into(), json!(mesh));
            x.tree.nodes[vnode].mesh = Some(mesh);
        }
        None => {
            skin = None;
            x.tree.nodes[vnode].skin = None;
        }
    }
    if skin.is_none() {
        transform(x, vnode, &mut json)?;
    }
    let data = push(
        arena,
        NodeData {
            json,
            children: below,
            skin,
            index: None,
            vnode: Some(vnode),
        },
    );
    arena.of.insert(vnode, data);
    Ok(data)
}

/// `__gather_trans_rot_scale`.
fn transform(
    x: &mut Exporter<'_>,
    vnode: usize,
    json: &mut Map<String, Value>,
) -> Result<(), CommandError> {
    let n = &x.tree.nodes[vnode];
    let world = n.world;
    let (mut t, mut r, s) = match n.parent {
        None => {
            let (mut t, r, s) = decompose(world);
            if !x.o.collection.is_empty() {
                t -= x.tree.center;
            }
            (t, r, s)
        }
        Some(parent) => {
            let p = &x.tree.nodes[parent];
            if p.skin.is_none() {
                decompose(inverse(p.world) * world)
            } else if p
                .parent
                .is_some_and(|g| x.tree.nodes[g].kind == Type::Armature)
                && let Some(armature) = p.armature
            {
                decompose(inverse(x.tree.nodes[armature].world) * world)
            } else {
                decompose(world)
            }
        }
    };
    r = r.normalize();
    let yup = x.o.yup;
    let mut location = swizzle_location(t, yup);
    let rotation = swizzle_rotation(r, yup);
    let scale = swizzle_scale(s, yup);
    // A collection instance places its offset at the object's origin.
    if let Some(info) = x.tree.info(vnode)
        && x.tree.nodes[vnode].kind != Type::Collection
        && let Some(collection) = info.instance.filter(|_| info.transflag & (1 << 8) != 0)
    {
        let value = x.engine.value(collection)?;
        let offset = Vec3::from_array(value.floats::<3>(
            if value.field("instance_offset").is_some() {
                "instance_offset"
            } else {
                "dupli_ofs"
            },
        ));
        let offset = Vec3::from_array(swizzle_location(-offset, yup));
        t = Vec3::from_array(location);
        let q = Quat::from_array(rotation);
        location = (t + q * (Vec3::from_array(scale) * offset)).to_array();
    }
    let location = location.map(|v| round_near(v, 0.0));
    let rotation = [
        round_near(rotation[0], 0.0),
        round_near(rotation[1], 0.0),
        round_near(rotation[2], 0.0),
        round_near(rotation[3], 1.0),
    ];
    let scale = scale.map(|v| round_near(v, 1.0));
    set_trs(json, location, rotation, scale);
    Ok(())
}

fn number(x: &Exporter<'_>, handle: Handle, key: &str, default: f64) -> f64 {
    x.engine
        .get_json(handle, key)
        .ok()
        .and_then(|v| v.as_f64().or_else(|| v.as_bool().map(|b| f64::from(u8::from(b)))))
        .unwrap_or(default)
}

fn text(x: &Exporter<'_>, handle: Handle, key: &str) -> String {
    x.engine
        .get_json(handle, key)
        .ok()
        .and_then(|v| v.as_str().map(str::to_owned))
        .unwrap_or_default()
}

fn vector(x: &Exporter<'_>, handle: Handle, key: &str, default: [f64; 3]) -> [f64; 3] {
    let Ok(Value::Array(list)) = x.engine.get_json(handle, key) else {
        return default;
    };
    let mut out = default;
    for (slot, item) in out.iter_mut().zip(list) {
        *slot = item.as_f64().unwrap_or(*slot);
    }
    out
}

/// `yfov_blender_to_gltf`.
pub(super) fn yfov(angle: f64, width: f64, height: f64, sensor_fit: &str) -> f64 {
    let aspect = width / height;
    let convert = || 2.0 * ((angle * 0.5).tan() / aspect).atan();
    if width >= height {
        if sensor_fit != "VERTICAL" { convert() } else { angle }
    } else if sensor_fit != "HORIZONTAL" {
        angle
    } else {
        convert()
    }
}

/// The output size in square pixels.
pub(super) fn render_size(x: &Exporter<'_>) -> (f64, f64) {
    let Ok(scene) = x.engine.active_scene() else {
        return (1920.0, 1080.0);
    };
    (
        number(x, scene, "render.resolution_x", 1920.0)
            * number(x, scene, "render.pixel_aspect_x", 1.0),
        number(x, scene, "render.resolution_y", 1080.0)
            * number(x, scene, "render.pixel_aspect_y", 1.0),
    )
}

fn camera(x: &mut Exporter<'_>, data: Handle) -> Result<Option<usize>, CommandError> {
    let kind = text(x, data, "type");
    let (width, height) = render_size(x);
    let near = number(x, data, "clip_start", 0.1);
    let far = number(x, data, "clip_end", 1000.0);
    let mut json = match kind.as_str() {
        "PERSP" => {
            let angle = number(x, data, "angle", 0.6911);
            json!({
                "type": "perspective",
                "perspective": {
                    "aspectRatio": width / height,
                    "yfov": yfov(angle, width, height, &text(x, data, "sensor_fit")),
                    "znear": near,
                    "zfar": far,
                },
            })
        }
        "ORTHO" => {
            let scale = number(x, data, "ortho_scale", 6.0);
            let square = width.max(height);
            json!({
                "type": "orthographic",
                "orthographic": {
                    "xmag": scale * (width / square) / 2.0,
                    "ymag": scale * (height / square) / 2.0,
                    "znear": near,
                    "zfar": far,
                },
            })
        }
        _ => return Ok(None),
    };
    json["name"] = json!(x.id_name(data));
    if let Some(extras) = x.extras(data) {
        json["extras"] = extras;
    }
    let index = doc::unique(&mut x.doc.cameras, json);
    x.cameras.push((index, data));
    Ok(Some(index))
}

/// The Emission node of a Cycles light's active output.
fn emission(x: &Exporter<'_>, data: Handle) -> Result<Option<([f64; 3], Option<f64>)>, CommandError> {
    let scene = x.engine.active_scene()?;
    if text(x, scene, "render.engine").starts_with("BLENDER_EEVEE") {
        return Ok(None);
    }
    material::light_emission(x.engine, data)
}

/// The glTF intensity of a light and its colour.
pub(super) fn light_values(
    x: &Exporter<'_>,
    data: Handle,
    world: Mat4,
) -> Result<([f64; 3], f64), CommandError> {
    let kind = text(x, data, "type");
    let (emission_color, emission_strength) =
        emission(x, data)?.map_or(([1.0; 3], None), |(c, s)| (c, s));
    let mut color = vector(x, data, "color", [1.0; 3]);
    for (c, e) in color.iter_mut().zip(emission_color) {
        *c *= e;
    }
    if number(x, data, "use_temperature", 0.0) != 0.0 {
        let temperature = vector(x, data, "temperature_color", [1.0; 3]);
        for (c, t) in color.iter_mut().zip(temperature) {
            *c *= t;
        }
    }
    let mut strength = if kind == "SUN" {
        emission_strength.unwrap_or(1.0)
    } else {
        1.0
    };
    let mut lamp = number(x, data, "energy", 10.0);
    if number(x, data, "normalize", 1.0) == 0.0 {
        let scale = world.x_axis.truncate().length();
        lamp *= if kind == "SUN" {
            let half = number(x, data, "angle", 0.009180) / 2.0;
            if half > 0.0 {
                std::f64::consts::PI * half.sin().powi(2)
            } else {
                1.0
            }
        } else {
            let radius = number(x, data, "shadow_soft_size", 0.0) * f64::from(scale);
            if radius > 0.0 {
                4.0 * std::f64::consts::PI * radius * radius
            } else {
                4.0
            }
        };
    }
    strength *= lamp;
    let exposure = 2f64.powf(number(x, data, "exposure", 0.0));
    let intensity = if x.o.lighting() == Lighting::Raw {
        strength * exposure
    } else {
        let mut luminous = if kind == "SUN" {
            strength
        } else {
            strength / (4.0 * std::f64::consts::PI)
        };
        if x.o.lighting() == Lighting::Spec {
            luminous *= 683.0;
        }
        luminous * exposure
    };
    Ok((color, intensity))
}

fn light(x: &mut Exporter<'_>, data: Handle, world: Mat4) -> Result<Option<usize>, CommandError> {
    let kind = text(x, data, "type");
    let gltf = match kind.as_str() {
        "POINT" => "point",
        "SUN" => "directional",
        "SPOT" => "spot",
        _ => return Ok(None),
    };
    let (color, intensity) = light_values(x, data, world)?;
    let mut json = json!({"color": color, "intensity": intensity, "type": gltf, "name": x.id_name(data)});
    if kind == "SPOT" {
        let angle = number(x, data, "spot_size", std::f64::consts::FRAC_PI_4) * 0.5;
        let blend = number(x, data, "spot_blend", 0.15);
        json["spot"] = json!({"innerConeAngle": angle - angle * blend, "outerConeAngle": angle});
    }
    if number(x, data, "use_custom_distance", 0.0) != 0.0 {
        json["range"] = json!(number(x, data, "cutoff_distance", 40.0));
    }
    if let Some(extras) = x.extras(data) {
        json["extras"] = extras;
    }
    x.doc.uses("KHR_lights_punctual", false);
    let index = doc::unique(&mut x.doc.lights, json);
    x.light_data.push((index, data));
    Ok(Some(index))
}

/// The `KHR_materials_variants` mappings of one material slot.
pub(super) fn variant_mappings(
    x: &mut Exporter<'_>,
    mesh: Option<Handle>,
    slot: i32,
    coords: &dyn Fn(&Gathered) -> Vec<u32>,
) -> Result<Option<Value>, CommandError> {
    let Some(mesh) = mesh else {
        return Ok(None);
    };
    if !x.variants_enabled()? {
        return Ok(None);
    }
    let rows = match x.engine.system_idprop_get(mesh, "gltf2_variant_mesh_data")? {
        Some(Value::Array(rows)) => rows,
        _ => return Ok(None),
    };
    let names: Vec<String> = match x.engine.items(Kind::Scene).first() {
        Some(&scene) => match x
            .engine
            .system_idprop_get(scene, "gltf2_KHR_materials_variants_variants")?
        {
            Some(Value::Array(rows)) => rows
                .iter()
                .map(|r| r["name"].as_str().unwrap_or_default().to_owned())
                .collect(),
            _ => Vec::new(),
        },
        None => Vec::new(),
    };
    if names.is_empty() {
        return Ok(None);
    }
    let mut in_use = HashSet::new();
    let mut mappings = Vec::new();
    for row in &rows {
        if row["material_slot_index"].as_i64() != Some(i64::from(slot)) {
            continue;
        }
        let mut variants = Vec::new();
        let mut seen = HashSet::new();
        for reference in row["variants"].as_array().into_iter().flatten() {
            let Some(index) = reference["variant"]["variant_idx"]
                .as_u64()
                .and_then(|i| usize::try_from(i).ok())
            else {
                continue;
            };
            if !seen.insert(index) {
                continue;
            }
            if !in_use.insert(index) {
                x.warn(format!(
                    "Variant {index} has 2 different materials for a single slot. Skipping it."
                ));
                continue;
            }
            let Some(name) = names.get(index) else {
                continue;
            };
            let at = x
                .doc
                .variants
                .iter()
                .position(|v| v == name)
                .unwrap_or_else(|| {
                    x.doc.variants.push(name.clone());
                    x.doc.variants.len() - 1
                });
            variants.push(at);
        }
        if variants.is_empty() {
            continue;
        }
        let mut mapping = json!({"variants": variants});
        let material = row["material"]
            .as_str()
            .and_then(|name| x.engine.find(Kind::Material, name).ok());
        if let Some(material) = material
            && let Some(gathered) = material::gather(x, material)?
        {
            let index = material::place(x, material, &gathered, coords(&gathered));
            mapping["material"] = json!(index);
        }
        mappings.push(mapping);
    }
    if mappings.is_empty() {
        return Ok(None);
    }
    x.doc.uses("KHR_materials_variants", false);
    Ok(Some(json!({"mappings": mappings})))
}

/// `manage_gpu_instancing_nodes`: children sharing a mesh become one instancer.
pub(super) fn gpu_instancing(x: &mut Exporter<'_>, scenes: &mut [SceneOut]) {
    let mut removed = HashSet::new();
    for scene in scenes.iter() {
        for &node in &scene.nodes {
            instance_children(x, node, &mut removed);
        }
    }
    if removed.is_empty() {
        return;
    }
    let mut new = vec![None; x.doc.nodes.len()];
    let mut next = 0;
    for (old, slot) in new.iter_mut().enumerate() {
        if !removed.contains(&old) {
            *slot = Some(next);
            next += 1;
        }
    }
    let map = |list: &mut Vec<Value>| {
        *list = list
            .iter()
            .filter_map(|v| new.get(v.as_u64()? as usize).copied().flatten())
            .map(|i| json!(i))
            .collect();
    };
    for node in &mut x.doc.nodes {
        if let Some(children) = node.get_mut("children").and_then(Value::as_array_mut) {
            map(children);
        }
    }
    for skin in &mut x.doc.skins {
        if let Some(joints) = skin.get_mut("joints").and_then(Value::as_array_mut) {
            map(joints);
        }
    }
    for scene in scenes.iter_mut() {
        scene.nodes = scene
            .nodes
            .iter()
            .filter_map(|&n| new.get(n).copied().flatten())
            .collect();
    }
    let animations = std::mem::take(&mut x.doc.animations);
    x.doc.animations = animations
        .into_iter()
        .filter_map(|mut animation| {
            let channels = animation.get_mut("channels")?.as_array_mut()?;
            channels.retain_mut(|channel| {
                let Some(node) = channel["target"].get("node").and_then(Value::as_u64) else {
                    return true;
                };
                match new.get(node as usize).copied().flatten() {
                    Some(at) => {
                        channel["target"]["node"] = json!(at);
                        true
                    }
                    None => false,
                }
            });
            (!channels.is_empty()).then_some(animation)
        })
        .collect();
    let nodes = std::mem::take(&mut x.doc.nodes);
    x.doc.nodes = nodes
        .into_iter()
        .enumerate()
        .filter(|(i, _)| !removed.contains(i))
        .map(|(_, n)| n)
        .collect();
}

fn instance_children(x: &mut Exporter<'_>, node: usize, removed: &mut HashSet<usize>) {
    let children: Vec<usize> = x.doc.nodes[node]["children"]
        .as_array()
        .into_iter()
        .flatten()
        .filter_map(|v| v.as_u64().map(|v| v as usize))
        .collect();
    let mut groups: Vec<(u64, Vec<usize>)> = Vec::new();
    for &child in &children {
        let c = &x.doc.nodes[child];
        if c.get("children").is_some() {
            continue;
        }
        let Some(mesh) = c.get("mesh").and_then(Value::as_u64) else {
            continue;
        };
        match groups.iter_mut().find(|(m, _)| *m == mesh) {
            Some((_, list)) => list.push(child),
            None => groups.push((mesh, vec![child])),
        }
    }
    groups.retain(|(_, list)| list.len() > 1);
    if groups.is_empty() {
        return;
    }
    let alone = groups.len() == 1 && x.doc.nodes[node].get("mesh").is_none();
    let name = x.doc.nodes[node]["name"].as_str().unwrap_or_default().to_owned();
    let mut holders = Vec::new();
    for (at, (mesh, instances)) in groups.into_iter().enumerate() {
        let mut translation = Vec::with_capacity(instances.len() * 3);
        let mut rotation = Vec::with_capacity(instances.len() * 4);
        let mut scale = Vec::with_capacity(instances.len() * 3);
        for &instance in &instances {
            let n = &x.doc.nodes[instance];
            let push = |out: &mut Vec<f32>, key: &str, default: &[f32]| match n.get(key).and_then(Value::as_array) {
                Some(list) => out.extend(list.iter().filter_map(|v| v.as_f64().map(|v| v as f32))),
                None => out.extend_from_slice(default),
            };
            push(&mut translation, "translation", &[0.0; 3]);
            push(&mut rotation, "rotation", &[0.0, 0.0, 0.0, 1.0]);
            push(&mut scale, "scale", &[1.0; 3]);
            removed.insert(instance);
        }
        let attributes = json!({
            "TRANSLATION": x.doc.floats(&translation, 3, false, None),
            "ROTATION": x.doc.floats(&rotation, 4, false, None),
            "SCALE": x.doc.floats(&scale, 3, false, None),
        });
        let holder = if alone {
            node
        } else {
            let index = x.doc.nodes.len();
            x.doc.nodes.push(json!({"name": format!("{name}.{at}")}));
            holders.push(index);
            index
        };
        x.doc.nodes[holder]["extensions"]["EXT_mesh_gpu_instancing"] =
            json!({"attributes": attributes});
        x.doc.nodes[holder]["mesh"] = json!(mesh);
        x.doc.uses("EXT_mesh_gpu_instancing", false);
    }
    let kept: Vec<usize> = children
        .into_iter()
        .filter(|c| !removed.contains(c))
        .chain(holders)
        .collect();
    if let Some(map) = x.doc.nodes[node].as_object_mut() {
        if kept.is_empty() {
            map.remove("children");
        } else {
            map.insert("children".into(), json!(kept));
        }
    }
}
