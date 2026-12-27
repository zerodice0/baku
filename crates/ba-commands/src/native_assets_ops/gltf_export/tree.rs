//! `blender/exp/tree.py`: the hierarchy of everything that becomes a node.

use super::{CenterMode, Exporter};
use crate::native_assets_ops::failed;
use ba_core::dom::{Handle, Kind};
use ba_protocol::CommandError;
use glam::{Mat4, Quat, Vec3, Vec4};
use std::collections::{HashMap, HashSet};

pub(super) const OBJ_MESH: i64 = 1;
pub(super) const OBJ_CURVE: i64 = 2;
pub(super) const OBJ_SURFACE: i64 = 3;
pub(super) const OBJ_FONT: i64 = 4;
pub(super) const OBJ_LIGHT: i64 = 10;
pub(super) const OBJ_CAMERA: i64 = 11;
pub(super) const OBJ_LATTICE: i64 = 22;
pub(super) const OBJ_ARMATURE: i64 = 25;
pub(super) const OBJ_POINTCLOUD: i64 = 28;

const PARBONE: i64 = 7;
const DUPLI_VERTS: i64 = 1 << 4;
const DUPLI_COLLECTION: i64 = 1 << 8;
const DUPLI_FACES: i64 = 1 << 9;
const DUPLI_PARTS: i64 = 1 << 11;
const BONE_NO_DEFORM: i64 = 1 << 12;
const NOT_EXPORTED: &str = "glTF_not_exported";

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub(super) enum Type {
    Object,
    Armature,
    Bone,
    Light,
    Camera,
    Collection,
    /// An instance geometry nodes or a duplicator made.
    Instance,
    InstCollection,
}

/// The axis change of `export_yup`: (x, y, z) becomes (x, z, -y).
pub(super) fn axis_basis(yup: bool) -> Mat4 {
    if yup {
        Mat4::from_cols(Vec4::X, -Vec4::Z, Vec4::Y, Vec4::W)
    } else {
        Mat4::IDENTITY
    }
}

/// `inverted_safe`: singular matrices invert to identity after a nudge.
pub(super) fn inverse(m: Mat4) -> Mat4 {
    let det = m.determinant();
    if det.abs() > 1e-20 && det.is_finite() {
        return m.inverse();
    }
    let nudged = m + Mat4::from_diagonal(Vec4::new(1e-8, 1e-8, 1e-8, 1e-8));
    if nudged.determinant().abs() > 0.0 {
        nudged.inverse()
    } else {
        Mat4::IDENTITY
    }
}

/// Translation, rotation and scale as `Matrix.decompose` reads them.
pub(super) fn decompose(m: Mat4) -> (Vec3, Quat, Vec3) {
    let mut x = m.x_axis.truncate();
    let mut y = m.y_axis.truncate();
    let mut z = m.z_axis.truncate();
    let mut scale = Vec3::new(x.length(), y.length(), z.length());
    x = x.normalize_or_zero();
    y = y.normalize_or_zero();
    z = z.normalize_or_zero();
    if x.cross(y).dot(z) < 0.0 {
        scale = -scale;
        x = -x;
        y = -y;
        z = -z;
    }
    let mut q = Quat::from_mat3(&glam::Mat3::from_cols(x, y, z)).normalize();
    if !q.is_finite() {
        q = Quat::IDENTITY;
    }
    if q.w < 0.0 {
        q = -q;
    }
    (m.w_axis.truncate(), q, scale)
}

/// Blender's case-insensitive natural name order.
pub(super) fn natural(name: &str) -> Vec<(String, u128)> {
    let mut out = Vec::new();
    let mut chars = name.chars().peekable();
    while chars.peek().is_some() {
        let mut text = String::new();
        while let Some(c) = chars.peek().filter(|c| !c.is_ascii_digit()) {
            text.extend(c.to_lowercase());
            chars.next();
        }
        let mut number = 0u128;
        let mut digits = false;
        while let Some(d) = chars.peek().and_then(|c| c.to_digit(10)) {
            number = number.saturating_mul(10).saturating_add(u128::from(d));
            digits = true;
            chars.next();
        }
        out.push((text, if digits { number + 1 } else { 0 }));
    }
    out
}

pub(super) struct Info {
    pub handle: Handle,
    pub name: String,
    pub kind: i64,
    pub parent: u64,
    pub parent_type: i64,
    pub parent_bone: String,
    pub data: Option<Handle>,
    pub transflag: i64,
    pub instance: Option<Handle>,
    pub visibility: i64,
    pub duplicator: i64,
    /// The object an enabled or disabled Armature modifier names.
    pub armature_modifier: Option<Option<Handle>>,
    pub has_modifiers: bool,
}

impl Info {
    pub(super) fn is_instancer(&self) -> bool {
        self.transflag & (DUPLI_VERTS | DUPLI_COLLECTION | DUPLI_FACES | DUPLI_PARTS) != 0
    }
    fn instances_collection(&self) -> Option<Handle> {
        (self.transflag & DUPLI_COLLECTION != 0)
            .then_some(self.instance)
            .flatten()
    }
}

#[derive(Clone)]
pub(super) struct BoneInfo {
    pub handle: Handle,
    pub name: String,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    /// `matrix_local`: the rest matrix in armature space.
    pub rest: Mat4,
    pub pose: Mat4,
    pub length: f32,
    pub deform: bool,
}

pub(super) struct Armature {
    pub bones: Vec<BoneInfo>,
}

/// An evaluated instance: its transform and the entity that draws it.
#[derive(Clone)]
pub(super) struct Instance {
    pub entity: ba_scene_graph::Id,
    pub object: Option<usize>,
    pub world: Mat4,
}

pub(super) struct VNode {
    pub kind: Type,
    /// Index into [`Tree::infos`]; for a bone, its armature object.
    pub object: Option<usize>,
    pub collection: Option<Handle>,
    pub instance: Option<Instance>,
    pub bone: Option<usize>,
    pub parent: Option<usize>,
    pub children: Vec<usize>,
    pub world: Mat4,
    pub original_world: Mat4,
    pub tail_world: Mat4,
    pub armature: Option<usize>,
    armature_needed: Option<u64>,
    pub parent_bone: Option<usize>,
    pub leaf_of: Option<usize>,
    pub use_deform: bool,
    pub keep: bool,
    /// The child belongs to the instanced collection rather than to the object.
    pub in_collection: bool,
    pub force_empty: bool,
    pub instancer: bool,
    /// The bones of an armature node, in joint order.
    pub bones: Vec<usize>,
    pub node: Option<usize>,
    pub mesh: Option<usize>,
    pub skin: Option<usize>,
    pub need_neutral_bone: bool,
}

impl VNode {
    fn new(kind: Type) -> Self {
        Self {
            kind,
            object: None,
            collection: None,
            instance: None,
            bone: None,
            parent: None,
            children: Vec::new(),
            world: Mat4::IDENTITY,
            original_world: Mat4::IDENTITY,
            tail_world: Mat4::IDENTITY,
            armature: None,
            armature_needed: None,
            parent_bone: None,
            leaf_of: None,
            use_deform: true,
            keep: true,
            in_collection: false,
            force_empty: false,
            instancer: false,
            bones: Vec::new(),
            node: None,
            mesh: None,
            skin: None,
            need_neutral_bone: false,
        }
    }
}

#[derive(Default)]
pub(super) struct Tree {
    pub infos: Vec<Info>,
    pub by_old: HashMap<u64, usize>,
    /// Object children by parent address, in outliner order.
    children: HashMap<u64, Vec<usize>>,
    pub armatures: HashMap<usize, Armature>,
    pub nodes: Vec<VNode>,
    pub roots: Vec<usize>,
    pub remove_armatures: bool,
    pub center: Vec3,
    instances: HashMap<usize, Vec<Instance>>,
}

impl Tree {
    pub(super) fn info(&self, node: usize) -> Option<&Info> {
        self.nodes[node].object.map(|i| &self.infos[i])
    }

    pub(super) fn name(&self, node: usize) -> String {
        let n = &self.nodes[node];
        if let Some(leaf) = n.leaf_of {
            return format!("{}_leaf", self.name(leaf));
        }
        if let (Some(bone), Some(object)) = (n.bone, n.object) {
            return self.armatures[&object].bones[bone].name.clone();
        }
        self.info(node)
            .map_or_else(|| "GN Instance".into(), |i| i.name.clone())
    }

    /// Every node that is not a bone, in creation order.
    pub(super) fn objects(&self) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| {
                let n = &self.nodes[i];
                n.kind != Type::Bone && (n.keep || (self.remove_armatures && n.kind == Type::Armature))
            })
            .collect()
    }

    pub(super) fn all_of(&self, kind: Type) -> Vec<usize> {
        (0..self.nodes.len())
            .filter(|&i| self.nodes[i].kind == kind && (self.nodes[i].keep || (self.remove_armatures && kind == Type::Armature)))
            .collect()
    }

    fn bone_dfs(&self, node: usize, out: &mut Vec<usize>) {
        if self.nodes[node].kind == Type::Bone {
            out.push(node);
            for &child in &self.nodes[node].children {
                self.bone_dfs(child, out);
            }
        }
    }

    pub(super) fn root_bones(&self, armature: usize, deform_only: bool) -> Vec<usize> {
        self.nodes[armature]
            .children
            .iter()
            .copied()
            .filter(|&c| {
                self.nodes[c].kind == Type::Bone && (!deform_only || self.nodes[c].use_deform)
            })
            .collect()
    }
}

struct Walk<'x, 'a> {
    x: &'x mut Exporter<'a>,
}

#[derive(Clone, Copy)]
struct Step {
    parent: Option<usize>,
    collection_world: Mat4,
    delta: bool,
    armature: Option<usize>,
    in_collection: bool,
}

pub(super) fn construct(x: &mut Exporter<'_>, scene: Handle) -> Result<(), CommandError> {
    let mut tree = Tree::default();
    let objects = x.engine.items(Kind::Object);
    for handle in objects {
        let value = x.engine.value(handle)?;
        let parent_type = value.int("partype") & 15;
        let parent_bone = value.string("parsubstr").to_owned();
        let kind = value.int("type");
        let transflag = value.int("transflag");
        let visibility = value.int(if value.field("visibility_flag").is_some() {
            "visibility_flag"
        } else {
            "restrictflag"
        });
        let duplicator = if value.field("duplicator_visibility_flag").is_some() {
            value.int("duplicator_visibility_flag")
        } else {
            3
        };
        let parent = value.ptr("parent");
        let instance_old = if value.field("instance_collection").is_some() {
            value.ptr("instance_collection")
        } else {
            value.ptr("dup_group")
        };
        let name = value.id_name().to_owned();
        let data = x.engine.ptr(handle, "data")?;
        let instance = if instance_old == 0 {
            None
        } else {
            x.engine
                .items(Kind::Collection)
                .into_iter()
                .find(|c| c.old() == instance_old)
        };
        let modifiers = x.engine.modifiers(handle).unwrap_or_default();
        let mut armature_modifier = None;
        // A hidden modifier leaves the evaluated mesh, and its shape keys, as they are.
        let mut active_modifiers = false;
        for modifier in &modifiers {
            if x.engine.modifier_kind(*modifier)? == "ARMATURE" {
                armature_modifier = Some(x.engine.ptr(*modifier, "object")?);
            }
            active_modifiers |= x
                .engine
                .get_json(*modifier, "show_viewport")
                .is_ok_and(|v| v.as_bool() != Some(false));
        }
        tree.by_old.insert(handle.old(), tree.infos.len());
        tree.infos.push(Info {
            handle,
            name,
            kind,
            parent,
            parent_type,
            parent_bone,
            data,
            transflag,
            instance,
            visibility,
            duplicator,
            armature_modifier,
            has_modifiers: active_modifiers,
        });
    }
    let mut order: Vec<usize> = (0..tree.infos.len()).collect();
    order.sort_by_cached_key(|&i| natural(&tree.infos[i].name));
    for i in order {
        let parent = tree.infos[i].parent;
        if parent != 0 {
            tree.children.entry(parent).or_default().push(i);
        }
    }
    x.tree = tree;
    evaluated_instances(x)?;

    let master = x
        .engine
        .ptr(scene, "master_collection")?
        .ok_or_else(|| failed("the scene has no master collection"))?;
    let mut walk = Walk { x };
    let root = Step {
        parent: None,
        collection_world: Mat4::IDENTITY,
        delta: false,
        armature: None,
        in_collection: false,
    };
    if !walk.x.o.full_collections {
        let mut all = Vec::new();
        walk.collection_objects(master, true, &mut all)?;
        let tree = &walk.x.tree;
        all.retain(|&i| tree.infos[i].parent == 0);
        all.sort_by_cached_key(|&i| natural(&tree.infos[i].name));
        all.dedup();
        for i in all {
            walk.object(i, root, None)?;
        }
    } else {
        let start = if !walk.x.o.collection.is_empty() {
            walk.named_collection()?
        } else if walk.x.o.active_collection {
            walk.x.engine.active_collection()?
        } else {
            master
        };
        walk.collection(start, root)?;
    }
    search_missing_armature(x);
    if x.o.armature_object_remove {
        // A skeleton cannot lose its object while it has several roots.
        let mut possible = true;
        for armature in x.tree.all_of(Type::Armature) {
            if x.tree.root_bones(armature, x.o.def_bones).len() > 1 {
                possible = false;
                x.warn("We can't remove armature object because some armatures have multiple root bones.");
                break;
            }
        }
        x.tree.remove_armatures = possible;
    }
    filter(x)?;
    if x.o.flatten_bones {
        break_bone_hierarchy(&mut x.tree);
    }
    if x.o.leaf_bone {
        add_leaf_bones(&mut x.tree, x.o.yup, x.o.def_bones);
    }
    for armature in x.tree.all_of(Type::Armature) {
        let mut bones = Vec::new();
        for &child in &x.tree.nodes[armature].children {
            x.tree.bone_dfs(child, &mut bones);
        }
        x.tree.nodes[armature].bones = bones;
    }
    if x.o.flatten_objects {
        break_object_hierarchy(&mut x.tree);
    }
    if !x.o.collection.is_empty() {
        center(x)?;
    }
    Ok(())
}

/// The objects with a geometry nodes modifier, by index.
fn node_generators(x: &mut Exporter<'_>) -> Result<HashSet<usize>, CommandError> {
    let mut out = HashSet::new();
    for index in 0..x.tree.infos.len() {
        for modifier in x
            .engine
            .collection_items(x.tree.infos[index].handle, "modifiers")?
        {
            if x.engine
                .get_json(modifier, "type")
                .is_ok_and(|t| t.as_str() == Some("NODES"))
            {
                out.insert(index);
                break;
            }
        }
    }
    Ok(out)
}

/// Instances geometry nodes and vertex or face duplicators evaluate to.
fn evaluated_instances(x: &mut Exporter<'_>) -> Result<(), CommandError> {
    let wanted = x.o.gn_mesh
        || x.tree
            .infos
            .iter()
            .any(|i| i.transflag & (DUPLI_VERTS | DUPLI_FACES) != 0);
    if !wanted {
        return Ok(());
    }
    let generators = node_generators(x)?;
    let snapshot = x.engine.snapshot();
    let by_name: HashMap<&str, usize> = x
        .tree
        .infos
        .iter()
        .enumerate()
        .map(|(i, info)| (info.name.as_str(), i))
        .collect();
    let mut found: HashMap<usize, Vec<Instance>> = HashMap::new();
    for entity in ba_core::scene::entities(&snapshot) {
        if entity.geometry == [0; 16] || entity.visibility == 0 {
            continue;
        }
        let Some(name) = crate::native_assets_ops::scene::resource_name(snapshot.bytes(entity.name))
        else {
            continue;
        };
        if x.engine.object_entity_id(&name) == Some(entity.id) {
            continue;
        }
        let Some(&object) = by_name.get(name.as_str()) else {
            continue;
        };
        let info = &x.tree.infos[object];
        // A duplicated child lists under its duplicator, a geometry-nodes
        // instance under the object whose modifiers made it.
        let owner = x
            .tree
            .by_old
            .get(&info.parent)
            .copied()
            .filter(|&p| x.tree.infos[p].transflag & (DUPLI_VERTS | DUPLI_FACES) != 0)
            .unwrap_or(object);
        // A collection instance's copies are not geometry-nodes instances.
        if owner == object && !generators.contains(&object) {
            continue;
        }
        let a = entity.transform;
        let world = crate::native_assets_ops::model::matrix(&a);
        found.entry(owner).or_default().push(Instance {
            entity: entity.id,
            object: Some(object),
            world,
        });
    }
    x.tree.instances = found;
    Ok(())
}

impl Walk<'_, '_> {
    fn named_collection(&mut self) -> Result<Handle, CommandError> {
        let name = self.x.o.collection.clone();
        self.x
            .engine
            .find(Kind::Collection, &name)
            .map_err(|_| failed(format!("Collection '{name}' not found")))
    }

    fn members(&mut self, collection: Handle) -> Result<Vec<usize>, CommandError> {
        let mut out: Vec<usize> = self
            .x
            .engine
            .collection_items(collection, "objects")?
            .into_iter()
            .filter_map(|h| self.x.tree.by_old.get(&h.old()).copied())
            .collect();
        out.sort_by_cached_key(|&i| natural(&self.x.tree.infos[i].name));
        Ok(out)
    }

    fn child_collections(&mut self, collection: Handle) -> Result<Vec<Handle>, CommandError> {
        Ok(self.x.engine.collection_items(collection, "children")?)
    }

    fn collection_objects(
        &mut self,
        collection: Handle,
        recurse: bool,
        out: &mut Vec<usize>,
    ) -> Result<(), CommandError> {
        for i in self.members(collection)? {
            if !out.contains(&i) {
                out.push(i);
            }
        }
        if recurse {
            for child in self.child_collections(collection)? {
                self.collection_objects(child, true, out)?;
            }
        }
        Ok(())
    }

    /// The first collection an object is in, as `users_collection[0]`.
    fn home(&mut self, object: usize) -> Option<Handle> {
        let handle = self.x.tree.infos[object].handle;
        self.x.engine.object_collections(handle).ok()?.first().copied()
    }

    fn attach(&mut self, mut node: VNode, step: Step) -> usize {
        let index = self.x.tree.nodes.len();
        node.parent = step.parent;
        node.in_collection = step.in_collection;
        match step.parent {
            Some(parent) => self.x.tree.nodes[parent].children.push(index),
            None => self.x.tree.roots.push(index),
        }
        self.x.tree.nodes.push(node);
        index
    }

    fn collection(&mut self, collection: Handle, step: Step) -> Result<(), CommandError> {
        let mut node = VNode::new(Type::Collection);
        node.collection = Some(collection);
        node.world = step.collection_world;
        let world = node.world;
        let index = self.attach(node, step);
        self.collection_content(collection, index, world, step)
    }

    fn collection_content(
        &mut self,
        collection: Handle,
        index: usize,
        world: Mat4,
        step: Step,
    ) -> Result<(), CommandError> {
        for child in self.members(collection)? {
            let parent = self.x.tree.infos[child].parent;
            if let Some(&parent) = self.x.tree.by_old.get(&parent)
                && self.home(parent).is_some()
                && self.home(child) == self.home(parent)
            {
                continue;
            }
            self.object(
                child,
                Step {
                    parent: Some(index),
                    in_collection: false,
                    armature: None,
                    ..step
                },
                None,
            )?;
        }
        for child in self.child_collections(collection)? {
            self.collection(
                child,
                Step {
                    parent: Some(index),
                    collection_world: world,
                    in_collection: false,
                    armature: None,
                    ..step
                },
            )?;
        }
        Ok(())
    }

    /// `recursive_node_traverse` for an object node.
    fn object(
        &mut self,
        object: usize,
        step: Step,
        dupli_world: Option<Mat4>,
    ) -> Result<(), CommandError> {
        let info = &self.x.tree.infos[object];
        let kind = match info.kind {
            OBJ_ARMATURE => Type::Armature,
            OBJ_CAMERA => Type::Camera,
            OBJ_LIGHT => Type::Light,
            _ if info.instances_collection().is_some() => Type::InstCollection,
            _ => Type::Object,
        };
        let handle = info.handle;
        let armature_modifier = info.armature_modifier.flatten();
        let force_empty = info.is_instancer() && info.duplicator & 2 == 0;
        let parent_kind = step.parent.map(|p| self.x.tree.nodes[p].kind);
        let mut node = VNode::new(kind);
        node.object = Some(object);
        node.force_empty = force_empty;
        if kind == Type::Object
            && let Some(armature) = armature_modifier
        {
            if parent_kind != Some(Type::Armature) {
                self.x.warn("Armature must be the parent of skinned mesh");
                node.armature_needed = Some(armature.old());
            } else {
                node.armature = step.parent;
            }
        }
        if parent_kind == Some(Type::Bone) {
            node.parent_bone = step.parent;
        }
        node.world = match dupli_world {
            Some(world) => world,
            None => step.collection_world * self.x.world(handle)?,
        };
        let mut new_delta = false;
        if parent_kind == Some(Type::Bone) && self.x.o.rest_position {
            let parent = step.parent.unwrap_or_default();
            let (arma, bone) = self.bone_of(parent);
            let arma_world = self.x.world(self.x.tree.infos[arma].handle)?;
            let info = &self.x.tree.armatures[&arma].bones[bone];
            let axis = axis_basis(self.x.o.yup);
            let pose = arma_world * info.pose * axis;
            let rest = arma_world * info.rest * axis;
            let delta = inverse(pose) * node.world;
            node.original_world = node.world;
            node.world = rest * delta;
            new_delta = true;
        }
        if (kind == Type::Camera && self.x.o.cameras) || (kind == Type::Light && self.x.o.lights) {
            if self.x.o.yup {
                node.world *= Mat4::from_rotation_x(-std::f32::consts::FRAC_PI_2);
            }
        }
        if step.delta
            && let Some(parent) = step.parent
        {
            let parent = &self.x.tree.nodes[parent];
            let delta = inverse(parent.original_world) * node.world;
            let rest = parent.world;
            node.original_world = node.world;
            node.world = rest * delta;
        }
        let world = node.world;
        let index = self.attach(node, step);
        let below = Step {
            parent: Some(index),
            collection_world: step.collection_world,
            delta: new_delta || step.delta,
            armature: None,
            in_collection: false,
        };
        let info = &self.x.tree.infos[object];
        let instancer = info.is_instancer();
        let instanced = info.instances_collection();
        let children: Vec<usize> = self
            .x
            .tree
            .children
            .get(&handle.old())
            .cloned()
            .unwrap_or_default();

        if !instancer {
            for &child in &children {
                let c = &self.x.tree.infos[child];
                if c.parent_type == PARBONE && !c.parent_bone.is_empty() {
                    continue;
                }
                if self.x.o.full_collections
                    && let (Some(a), Some(b)) = (self.home(child), self.home(object))
                    && a != b
                {
                    continue;
                }
                self.object(child, below, None)?;
            }
        }

        if let Some(collection) = instanced {
            let inside = Step {
                collection_world: world,
                in_collection: true,
                ..below
            };
            let mut members = Vec::new();
            self.collection_objects(collection, !self.x.o.full_collections, &mut members)?;
            members.sort_by_cached_key(|&i| natural(&self.x.tree.infos[i].name));
            for member in members {
                let parent = self.x.tree.infos[member].parent;
                if let Some(&parent) = self.x.tree.by_old.get(&parent)
                    && self.home(parent).is_some()
                    && self.home(member) == self.home(parent)
                {
                    continue;
                }
                if !self.x.o.full_collections
                    && self.x.tree.infos[member].parent == 0
                    && self.home(member).is_some_and(|home| home != collection)
                {
                    continue;
                }
                self.object(member, inside, None)?;
            }
            for &child in &children {
                self.object(child, below, None)?;
            }
            for child in self.child_collections(collection)? {
                self.collection(
                    child,
                    Step {
                        collection_world: world,
                        in_collection: !self.x.o.full_collections,
                        ..below
                    },
                )?;
            }
        }

        if kind == Type::Armature {
            self.bones(object, index, step, new_delta)?;
        }

        if instancer && instanced.is_none() {
            let dupes = self.x.tree.instances.get(&object).cloned().unwrap_or_default();
            if dupes.is_empty() {
                for &child in &children {
                    let c = &self.x.tree.infos[child];
                    if c.parent_type != PARBONE || c.parent_bone.is_empty() {
                        self.object(child, below, None)?;
                    }
                }
            } else {
                for dupe in dupes {
                    if let Some(object) = dupe.object {
                        self.object(object, below, Some(dupe.world))?;
                    }
                }
            }
        }

        if self.x.o.gn_mesh && kind == Type::Object && !instancer {
            let instances = self.x.tree.instances.get(&object).cloned().unwrap_or_default();
            if !instances.is_empty() {
                self.x.tree.nodes[index].instancer = true;
            }
            for instance in instances {
                let mut node = VNode::new(Type::Instance);
                node.object = Some(object);
                node.world = instance.world;
                node.instance = Some(instance);
                self.attach(
                    node,
                    Step {
                        in_collection: true,
                        ..below
                    },
                );
            }
        }
        Ok(())
    }

    fn bone_of(&self, node: usize) -> (usize, usize) {
        let n = &self.x.tree.nodes[node];
        (n.object.unwrap_or_default(), n.bone.unwrap_or_default())
    }

    fn load_armature(&mut self, object: usize) -> Result<(), CommandError> {
        if self.x.tree.armatures.contains_key(&object) {
            return Ok(());
        }
        let handle = self.x.tree.infos[object].handle;
        let Some(data) = self.x.tree.infos[object].data else {
            self.x.tree.armatures.insert(object, Armature { bones: Vec::new() });
            return Ok(());
        };
        let rest: HashMap<String, Mat4> = self
            .x
            .engine
            .evaluated_rest_bone_matrices(handle)?
            .bones
            .into_iter()
            .map(|b| (b.name, b.matrix))
            .collect();
        let pose: HashMap<String, Mat4> = self
            .x
            .engine
            .evaluated_bone_matrices(handle)?
            .bones
            .into_iter()
            .map(|b| (b.name, b.matrix))
            .collect();
        let handles = self.x.engine.bones(data)?;
        let by_old: HashMap<u64, usize> = handles
            .iter()
            .enumerate()
            .map(|(i, h)| (h.old(), i))
            .collect();
        let mut bones = Vec::with_capacity(handles.len());
        for &bone in &handles {
            let value = self.x.engine.value(bone)?;
            let name = value.string("name").to_owned();
            let rest = rest.get(&name).copied().unwrap_or(Mat4::IDENTITY);
            bones.push(BoneInfo {
                handle: bone,
                parent: by_old.get(&value.ptr("parent")).copied(),
                children: Vec::new(),
                rest,
                pose: pose.get(&name).copied().unwrap_or(rest),
                length: value.float("length"),
                deform: value.int("flag") & BONE_NO_DEFORM == 0,
                name,
            });
        }
        let mut order: Vec<usize> = (0..bones.len()).collect();
        order.sort_by_cached_key(|&i| natural(&bones[i].name));
        for i in order {
            if let Some(parent) = bones[i].parent {
                bones[parent].children.push(i);
            }
        }
        self.x.tree.armatures.insert(object, Armature { bones });
        Ok(())
    }

    fn bones(
        &mut self,
        object: usize,
        armature: usize,
        step: Step,
        new_delta: bool,
    ) -> Result<(), CommandError> {
        self.load_armature(object)?;
        let bones = &self.x.tree.armatures[&object].bones;
        let mut roots: Vec<usize> = (0..bones.len()).filter(|&i| bones[i].parent.is_none()).collect();
        roots.sort_by_cached_key(|&i| natural(&bones[i].name));
        for root in roots {
            self.bone(
                object,
                root,
                Step {
                    parent: Some(armature),
                    armature: Some(armature),
                    collection_world: step.collection_world,
                    delta: new_delta || step.delta,
                    in_collection: false,
                },
            )?;
        }
        Ok(())
    }

    fn bone(&mut self, object: usize, bone: usize, step: Step) -> Result<(), CommandError> {
        let armature = step.armature.unwrap_or_default();
        let info = self.x.tree.armatures[&object].bones[bone].clone();
        let mut node = VNode::new(Type::Bone);
        node.object = Some(object);
        node.bone = Some(bone);
        node.armature = Some(armature);
        node.use_deform = info.deform;
        if step
            .parent
            .is_some_and(|p| self.x.tree.nodes[p].kind == Type::Bone)
        {
            node.parent_bone = step.parent;
        }
        // The armature node's own world already carries the collection offset.
        let arma_world = self.x.world(self.x.tree.infos[object].handle)?;
        let axis = axis_basis(self.x.o.yup);
        let matrix = if self.x.o.rest_position {
            info.rest
        } else {
            info.pose
        };
        let tail = matrix.transform_point3(Vec3::new(0.0, info.length, 0.0));
        node.tail_world = arma_world * Mat4::from_translation(tail) * axis;
        node.world = arma_world * matrix * axis;
        if step.delta
            && let Some(parent) = step.parent
        {
            let parent = &self.x.tree.nodes[parent];
            let delta = inverse(parent.original_world) * node.world;
            let rest = parent.world;
            node.original_world = node.world;
            node.world = rest * delta;
        }
        let index = self.attach(node, step);
        let below = Step {
            parent: Some(index),
            in_collection: false,
            ..step
        };
        for child in info.children.clone() {
            self.bone(object, child, below)?;
        }
        let handle = self.x.tree.infos[object].handle;
        let parented: Vec<usize> = self
            .x
            .tree
            .children
            .get(&handle.old())
            .into_iter()
            .flatten()
            .copied()
            .filter(|&c| {
                let c = &self.x.tree.infos[c];
                c.parent_type == PARBONE && c.parent_bone == info.name
            })
            .collect();
        for child in parented {
            self.object(
                child,
                Step {
                    armature: None,
                    ..below
                },
                None,
            )?;
        }
        Ok(())
    }
}

fn search_missing_armature(x: &mut Exporter<'_>) {
    for i in 0..x.tree.nodes.len() {
        let Some(old) = x.tree.nodes[i].armature_needed.take() else {
            continue;
        };
        let found = x.tree.nodes.iter().position(|n| {
            n.kind == Type::Armature
                && n.object.is_some_and(|o| x.tree.infos[o].handle.old() == old)
        });
        if found.is_some() {
            x.tree.nodes[i].armature = found;
        }
    }
}

struct Filter {
    selected: Vec<bool>,
    visible: Vec<bool>,
    renderable: Vec<bool>,
    limit: Option<Vec<bool>>,
}

fn filter(x: &mut Exporter<'_>) -> Result<(), CommandError> {
    let collections: HashMap<u64, i64> = x
        .engine
        .items(Kind::Collection)
        .into_iter()
        .map(|c| Ok::<_, CommandError>((c.old(), x.engine.value(c)?.int("flag"))))
        .collect::<Result<_, _>>()?;
    let count = x.tree.infos.len();
    let mut f = Filter {
        selected: vec![true; count],
        visible: vec![true; count],
        renderable: vec![true; count],
        limit: None,
    };
    let mut excluded = vec![false; count];
    for i in 0..count {
        let info = &x.tree.infos[i];
        let (handle, visibility) = (info.handle, info.visibility);
        if x.o.selected {
            f.selected[i] = x.engine.object_selected(handle)?;
        }
        if x.o.visible || x.o.renderable {
            let homes = x.engine.object_collections(handle)?;
            let all = |bit: i64| {
                !homes.is_empty()
                    && homes
                        .iter()
                        .all(|c| collections.get(&c.old()).is_some_and(|flag| flag & bit != 0))
            };
            if x.o.visible {
                f.visible[i] = visibility & 1 == 0 && !all(1);
                excluded[i] = !x.engine.api_object_visibility_get(handle, None, "visible_get")?;
            }
            if x.o.renderable {
                f.renderable[i] = visibility & 4 == 0 && !all(1 << 3);
            }
        }
    }
    let wanted_collection = if !x.o.collection.is_empty() {
        let found = x.engine.find(Kind::Collection, &x.o.collection).ok();
        match found {
            Some(c) => Some((c, true)),
            None => {
                f.limit = Some(vec![false; count]);
                None
            }
        }
    } else if x.o.active_collection {
        Some((x.engine.active_collection()?, x.o.active_collection_nested))
    } else {
        None
    };
    if let Some((collection, nested)) = wanted_collection {
        let mut keep = vec![false; count];
        let mut stack = vec![collection];
        while let Some(c) = stack.pop() {
            for object in x.engine.collection_items(c, "objects")? {
                if let Some(&i) = x.tree.by_old.get(&object.old()) {
                    keep[i] = true;
                }
            }
            if nested {
                stack.extend(x.engine.collection_items(c, "children")?);
            }
        }
        f.limit = Some(keep);
    }
    if let Ok(special) = x.engine.find(Kind::Collection, NOT_EXPORTED) {
        for object in x.engine.collection_items(special, "objects")? {
            if let Some(&i) = x.tree.by_old.get(&object.old()) {
                let limit = f.limit.get_or_insert_with(|| vec![true; count]);
                limit[i] = false;
            }
        }
    }
    let roots = x.tree.roots.clone();
    for root in &roots {
        tag(x, &f, &excluded, *root, None, false);
    }
    let roots = x.tree.roots.clone();
    for root in roots {
        perform(&mut x.tree, root, None);
    }
    remove_empty_collections(&mut x.tree);
    Ok(())
}

fn tag(
    x: &mut Exporter<'_>,
    f: &Filter,
    excluded: &[bool],
    node: usize,
    parent_keep: Option<bool>,
    in_instance: bool,
) {
    let n = &x.tree.nodes[node];
    let keep = if parent_keep == Some(false) {
        false
    } else {
        let own = match n.kind {
            Type::Camera => x.o.cameras,
            Type::Light => x.o.lights,
            Type::Bone => {
                !(x.o.def_bones && !n.use_deform)
                    || n.children.iter().any(|&c| x.tree.nodes[c].kind != Type::Bone)
            }
            _ => true,
        };
        let inherited = match (n.kind, n.object) {
            (Type::Collection, _) | (Type::Instance, _) | (_, None) => true,
            // Bones carry their armature object's state.
            (_, Some(i)) => {
                (in_instance || (f.selected[i] && !excluded[i]))
                    && f.visible[i]
                    && f.renderable[i]
                    && f.limit.as_ref().is_none_or(|l| l[i])
                    && !(x.tree.remove_armatures && n.kind == Type::Armature)
            }
        };
        own && inherited
    };
    x.tree.nodes[node].keep = keep;
    let splits =
        x.tree.nodes[node].kind == Type::InstCollection || x.tree.nodes[node].instancer;
    for child in x.tree.nodes[node].children.clone() {
        if splits && x.tree.nodes[child].in_collection {
            tag(x, f, excluded, child, Some(keep), true);
        } else {
            tag(x, f, excluded, child, parent_keep, in_instance);
        }
    }
    if !x.o.full_collections && x.tree.nodes[node].kind == Type::Collection {
        x.tree.nodes[node].keep = false;
    }
}

fn perform(tree: &mut Tree, node: usize, kept: Option<usize>) {
    let children = tree.nodes[node].children.clone();
    let next = if !tree.nodes[node].keep {
        match tree.nodes[node].parent {
            Some(parent) => {
                tree.nodes[parent].children.retain(|&c| c != node);
                if tree.nodes[node].kind == Type::Armature && tree.remove_armatures {
                    tree.nodes[node].parent = None;
                }
            }
            None => tree.roots.retain(|&r| r != node),
        }
        kept
    } else {
        let parent = tree.nodes[node].parent;
        if parent != kept
            && let Some(kept) = kept
        {
            tree.nodes[kept].children.push(node);
        }
        if parent.is_some() && kept.is_none() {
            tree.roots.push(node);
        }
        tree.nodes[node].parent = kept;
        Some(node)
    };
    for child in children {
        perform(tree, child, next);
    }
}

fn remove_empty_collections(tree: &mut Tree) {
    fn walk(tree: &mut Tree, node: usize) {
        if tree.nodes[node].kind != Type::Collection {
            return;
        }
        for child in tree.nodes[node].children.clone() {
            walk(tree, child);
        }
        if tree.nodes[node].children.is_empty() {
            match tree.nodes[node].parent {
                Some(parent) => tree.nodes[parent].children.retain(|&c| c != node),
                None => tree.roots.retain(|&r| r != node),
            }
            tree.nodes[node].keep = false;
        }
    }
    for root in tree.roots.clone() {
        walk(tree, root);
    }
}

fn break_bone_hierarchy(tree: &mut Tree) {
    for armature in tree.all_of(Type::Armature) {
        let mut bones = Vec::new();
        for &child in &tree.nodes[armature].children {
            tree.bone_dfs(child, &mut bones);
        }
        for bone in bones {
            if let Some(parent) = tree.nodes[bone].parent
                && parent != armature
            {
                tree.nodes[parent].children.retain(|&c| c != bone);
                tree.nodes[bone].parent = Some(armature);
                tree.nodes[armature].children.push(bone);
                tree.nodes[bone].parent_bone = None;
            }
        }
    }
}

fn add_leaf_bones(tree: &mut Tree, _yup: bool, deform_only: bool) {
    let leaves: Vec<usize> = (0..tree.nodes.len())
        .filter(|&i| {
            let n = &tree.nodes[i];
            n.keep
                && n.kind == Type::Bone
                && n.children.is_empty()
                && !(deform_only && !n.use_deform)
        })
        .collect();
    for bone in leaves {
        let mut leaf = VNode::new(Type::Bone);
        leaf.parent = Some(bone);
        leaf.parent_bone = Some(bone);
        leaf.object = tree.nodes[bone].object;
        leaf.bone = tree.nodes[bone].bone;
        leaf.armature = tree.nodes[bone].armature;
        leaf.leaf_of = Some(bone);
        leaf.world = tree.nodes[bone].tail_world;
        leaf.tail_world = leaf.world;
        let index = tree.nodes.len();
        tree.nodes[bone].children.push(index);
        tree.nodes.push(leaf);
    }
}

fn break_object_hierarchy(tree: &mut Tree) {
    for object in tree.objects() {
        let n = &tree.nodes[object];
        if n.armature.is_some() && n.parent == n.armature {
            continue;
        }
        if let Some(parent) = n.parent {
            tree.nodes[parent].children.retain(|&c| c != object);
            tree.nodes[object].parent = None;
            tree.roots.push(object);
        }
    }
}

fn center(x: &mut Exporter<'_>) -> Result<(), CommandError> {
    x.tree.center = match x.o.center_mode() {
        CenterMode::WorldOrigin => Vec3::ZERO,
        CenterMode::CenterMass => {
            let points: Vec<Vec3> = x
                .tree
                .nodes
                .iter()
                .filter(|n| {
                    n.keep
                        && n.parent.is_none()
                        && matches!(
                            n.kind,
                            Type::Object | Type::Armature | Type::Light | Type::Camera
                        )
                })
                .map(|n| n.world.w_axis.truncate())
                .collect();
            if points.is_empty() {
                Vec3::ZERO
            } else {
                points.iter().copied().sum::<Vec3>() / points.len() as f32
            }
        }
        CenterMode::ObjectPosition => match x.engine.find(Kind::Object, &x.o.center_object) {
            Ok(object) => x.world(object)?.w_axis.truncate(),
            Err(_) => Vec3::ZERO,
        },
        CenterMode::InstanceOffset => match x.engine.find(Kind::Collection, &x.o.collection) {
            Ok(collection) => {
                let value = x.engine.value(collection)?;
                Vec3::from_array(value.floats::<3>(if value.field("instance_offset").is_some() {
                    "instance_offset"
                } else {
                    "dupli_ofs"
                }))
            }
            Err(_) => Vec3::ZERO,
        },
    };
    Ok(())
}
