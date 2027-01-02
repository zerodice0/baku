//! `ObjectWrapper`: objects, instances and bones as one kind of FBX model,
//! with their Blender matrices and their FBX-space transforms.

use super::Settings;
use super::math::{decompose, euler_xyz, inverted_safe};
use ba_blend::Value;
use ba_core::dom::{Handle, Kind, NativeEngine, Result, ShimError};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};

pub(super) const EMPTY: i64 = 0;
pub(super) const MESH: i64 = 1;
pub(super) const LIGHT: i64 = 10;
pub(super) const CAMERA: i64 = 11;
pub(super) const ARMATURE: i64 = 25;

/// `BLENDER_OBJECT_TYPES_MESHLIKE`: meshes, curves, surfaces, texts and metaballs.
pub(super) fn meshlike(ty: i64) -> bool {
    (1..=5).contains(&ty)
}

/// `get_bid_name`.
pub(super) fn bid_name(engine: &NativeEngine, handle: Handle) -> Result<String> {
    let value = engine.value(handle)?;
    let name = value.id_name().to_owned();
    Ok(match value.ptr("id.lib") {
        0 => name,
        address => match engine.document().get(address) {
            Some(library) => format!("{name}_L_{}", library.id_name()),
            None => name,
        },
    })
}

fn floats16(value: &serde_json::Value) -> Option<Mat4> {
    let items = value.as_array()?;
    let mut out = [0.0f32; 16];
    if items.len() != 16 {
        return None;
    }
    for (slot, item) in out.iter_mut().zip(items) {
        *slot = item.as_f64()? as f32;
    }
    Some(Mat4::from_cols_array(&out))
}

pub(super) struct Obj {
    pub handle: Handle,
    pub name: String,
    pub ty: i64,
    pub parent: Option<Handle>,
    /// `Object.partype`: object 0, armature 4, vertex 5/6, bone 7.
    pub partype: i64,
    pub parsubstr: String,
    pub data: Option<Handle>,
    pub hide_viewport: bool,
}

pub(super) struct Bone {
    pub name: String,
    pub parent: Option<usize>,
    /// Rest matrix in armature space (`Bone.matrix_local`).
    pub rest: Mat4,
    pub head_local: Vec3,
    pub tail_local: Vec3,
    pub length: f32,
    pub head_radius: f32,
    pub flag: i64,
    pub handle: Handle,
    pub pose: Option<Handle>,
}

#[derive(Clone, Copy, PartialEq)]
pub(super) enum Tag {
    Object,
    /// An instance made by the wrapper `instancer`.
    Dupli { instancer: usize },
    Bone { armature: usize, bone: usize },
}

pub(super) struct Wrapper {
    pub key: String,
    pub name: String,
    pub tag: Tag,
    /// The Blender object: the instanced one for a dupli, the armature for a bone.
    pub object: usize,
    pub parented_to_armature: bool,
    pub override_materials: Option<Vec<Option<Handle>>>,
}

/// One instance the evaluated scene adds.
pub(super) struct Instance {
    pub source: Handle,
    pub id: String,
    pub matrix: Mat4,
}

pub(super) struct Wrappers {
    pub objects: Vec<Obj>,
    by_handle: HashMap<u64, usize>,
    pub armatures: HashMap<usize, Vec<Bone>>,
    pub list: Vec<Wrapper>,
    by_key: HashMap<String, usize>,
    /// Objects the evaluated scene holds; others keep the identity matrix.
    pub enabled: HashSet<u64>,
    world: HashMap<usize, Mat4>,
    poses: HashMap<usize, Vec<Mat4>>,
    pub dupli_matrices: HashMap<usize, Mat4>,
    /// Exported wrappers in insertion order (`objects`).
    pub exported: Vec<usize>,
    exported_set: HashSet<usize>,
}

/// A member under its current name, or the one files still store it as.
pub(super) fn stored(value: Value<'_>, name: &'static str, old: &'static str) -> &'static str {
    if value.field(name).is_some() { name } else { old }
}

fn hidden_in_viewport(object: Value<'_>) -> bool {
    object.int(stored(object, "visibility_flag", "restrictflag")) & 1 != 0
}

/// The objects a viewport evaluation holds.
fn enabled_objects(engine: &NativeEngine) -> Result<HashSet<u64>> {
    let view = engine.value(engine.view_layer()?)?;
    let mut todo: Vec<_> = view.list("layer_collections").collect();
    let mut seen = HashSet::new();
    let mut out = HashSet::new();
    while let Some(node) = todo.pop() {
        if !seen.insert(node.old()) || node.int("flag") & 16 != 0 {
            continue;
        }
        let Some(collection) = node.follow("collection") else { continue };
        if collection.int("flag") & 1 != 0 {
            continue;
        }
        out.extend(collection.list("gobject").map(|entry| entry.ptr("ob")));
        todo.extend(node.list("layer_collections"));
    }
    out.retain(|&old| {
        engine.document().get(old).is_some_and(|object| !hidden_in_viewport(object))
    });
    Ok(out)
}

impl Wrappers {
    pub fn new(engine: &NativeEngine) -> Result<Self> {
        Ok(Self {
            objects: Vec::new(),
            by_handle: HashMap::new(),
            armatures: HashMap::new(),
            list: Vec::new(),
            by_key: HashMap::new(),
            enabled: enabled_objects(engine)?,
            world: HashMap::new(),
            poses: HashMap::new(),
            dupli_matrices: HashMap::new(),
            exported: Vec::new(),
            exported_set: HashSet::new(),
        })
    }

    pub fn contains(&self, w: usize) -> bool {
        self.exported_set.contains(&w)
    }

    pub fn export(&mut self, w: usize) {
        if self.exported_set.insert(w) {
            self.exported.push(w);
        }
    }

    /// Forget every evaluated matrix after the frame or an animation changed.
    pub fn clear_frame(&mut self) {
        self.world.clear();
        self.poses.clear();
    }

    pub fn cache_world(&mut self, object: usize, matrix: Mat4) {
        self.world.insert(object, matrix);
    }

    pub fn object(&mut self, engine: &NativeEngine, handle: Handle) -> Result<usize> {
        if let Some(&index) = self.by_handle.get(&handle.old()) {
            return Ok(index);
        }
        let value = engine.value(handle)?;
        let parent = engine.ptr(handle, "parent")?;
        let ty = value.int("type");
        let partype = value.int("partype") & 15;
        let parsubstr = value.string("parsubstr").to_owned();
        let hide_viewport = hidden_in_viewport(value);
        let data = engine.ptr(handle, "data")?;
        let index = self.objects.len();
        self.objects.push(Obj {
            handle,
            name: bid_name(engine, handle)?,
            ty,
            parent,
            partype,
            parsubstr,
            data,
            hide_viewport,
        });
        self.by_handle.insert(handle.old(), index);
        Ok(index)
    }

    fn push(&mut self, wrapper: Wrapper) -> usize {
        if let Some(&index) = self.by_key.get(&wrapper.key) {
            return index;
        }
        let index = self.list.len();
        self.by_key.insert(wrapper.key.clone(), index);
        self.list.push(wrapper);
        index
    }

    pub fn wrap(&mut self, engine: &NativeEngine, handle: Handle) -> Result<usize> {
        let object = self.object(engine, handle)?;
        let name = self.objects[object].name.clone();
        Ok(self.push(Wrapper {
            key: format!("Object#{name}"),
            name,
            tag: Tag::Object,
            object,
            parented_to_armature: false,
            override_materials: None,
        }))
    }

    pub fn wrap_instance(&mut self, engine: &NativeEngine, instancer: usize, instance: &Instance) -> Result<usize> {
        let object = self.object(engine, instance.source)?;
        let source = &self.objects[object].name;
        let parent = &self.objects[self.list[instancer].object].name;
        let wrapper = Wrapper {
            key: format!("Object#{parent}|Object#{source}|{}", instance.id),
            name: format!("{parent}|{source}|Dupli|{}", instance.id),
            tag: Tag::Dupli { instancer },
            object,
            parented_to_armature: false,
            override_materials: None,
        };
        let index = self.push(wrapper);
        self.dupli_matrices.insert(index, instance.matrix);
        Ok(index)
    }

    pub fn bones(&mut self, engine: &NativeEngine, object: usize) -> Result<&[Bone]> {
        if !self.armatures.contains_key(&object) {
            let mut bones = Vec::new();
            let obj = &self.objects[object];
            if let Some(data) = obj.data.filter(|_| obj.ty == ARMATURE) {
                let pose: HashMap<String, Handle> = engine
                    .pose_bones(obj.handle)?
                    .into_iter()
                    .map(|h| Ok((engine.value(h)?.string("name").to_owned(), h)))
                    .collect::<Result<_>>()?;
                let mut by_address = HashMap::new();
                for handle in engine.bones(data)? {
                    let value = engine.value(handle)?;
                    let name = value.string("name").to_owned();
                    by_address.insert(value.old(), bones.len());
                    bones.push(Bone {
                        parent: by_address.get(&value.ptr("parent")).copied(),
                        rest: Mat4::from_cols_array(&value.floats::<16>("arm_mat")),
                        head_local: Vec3::from(value.floats::<3>("arm_head")),
                        tail_local: Vec3::from(value.floats::<3>("arm_tail")),
                        length: value.float("length"),
                        head_radius: value.float("rad_head"),
                        flag: value.int("flag"),
                        handle,
                        pose: pose.get(&name).copied(),
                        name,
                    });
                }
            }
            self.armatures.insert(object, bones);
        }
        Ok(&self.armatures[&object])
    }

    /// The wrapper of bone `bone` of the armature object.
    pub fn wrap_bone(&mut self, engine: &NativeEngine, armature: usize, bone: usize) -> Result<usize> {
        let name = self.bones(engine, armature)?[bone].name.clone();
        let owner = &self.objects[armature].name;
        let key = format!("Bone#{owner}#{name}");
        Ok(self.push(Wrapper {
            key,
            name,
            tag: Tag::Bone { armature, bone },
            object: armature,
            parented_to_armature: false,
            override_materials: None,
        }))
    }

    pub fn ty(&self, w: usize) -> Option<i64> {
        let wrapper = &self.list[w];
        match wrapper.tag {
            Tag::Bone { .. } => None,
            _ => Some(self.objects[wrapper.object].ty),
        }
    }

    pub fn is_bone(&self, w: usize) -> bool {
        matches!(self.list[w].tag, Tag::Bone { .. })
    }

    /// `get_parent`.
    pub fn parent(&mut self, engine: &NativeEngine, w: usize) -> Result<Option<usize>> {
        match self.list[w].tag {
            Tag::Dupli { instancer } => Ok(Some(instancer)),
            Tag::Bone { armature, bone } => {
                match self.bones(engine, armature)?[bone].parent {
                    Some(parent) => self.wrap_bone(engine, armature, parent).map(Some),
                    None => self.wrap(engine, self.objects[armature].handle).map(Some),
                }
            }
            Tag::Object => {
                let object = self.list[w].object;
                let Some(parent) = self.objects[object].parent else { return Ok(None) };
                let parent_index = self.object(engine, parent)?;
                let obj = &self.objects[object];
                if self.objects[parent_index].ty == ARMATURE && obj.partype == 7 && !obj.parsubstr.is_empty() {
                    let name = obj.parsubstr.clone();
                    if let Some(bone) = self.bones(engine, parent_index)?.iter().position(|b| b.name == name) {
                        return self.wrap_bone(engine, parent_index, bone).map(Some);
                    }
                }
                self.wrap(engine, parent).map(Some)
            }
        }
    }

    pub fn world(&mut self, engine: &NativeEngine, object: usize) -> Result<Mat4> {
        if let Some(&world) = self.world.get(&object) {
            return Ok(world);
        }
        let handle = self.objects[object].handle;
        let world = if self.enabled.contains(&handle.old()) {
            Mat4::from_cols_array(&engine.object_world_matrix(handle)?)
        } else {
            Mat4::IDENTITY
        };
        self.world.insert(object, world);
        Ok(world)
    }

    /// Pose matrices in armature space, in the armature's bone order.
    fn pose(&mut self, engine: &NativeEngine, armature: usize) -> Result<&[Mat4]> {
        if !self.poses.contains_key(&armature) {
            let pose = engine.evaluated_bone_matrices(self.objects[armature].handle)?;
            let by_name: HashMap<&str, Mat4> = pose.bones.iter().map(|b| (b.name.as_str(), b.matrix)).collect();
            let matrices = self
                .bones(engine, armature)?
                .iter()
                .map(|bone| by_name.get(bone.name.as_str()).copied().unwrap_or(bone.rest))
                .collect();
            self.poses.insert(armature, matrices);
        }
        Ok(&self.poses[&armature])
    }

    /// `BKE_object_matrix_local_get` of an object wrapper.
    fn object_local(&mut self, engine: &NativeEngine, object: usize) -> Result<Mat4> {
        let world = self.world(engine, object)?;
        let Some(parent) = self.objects[object].parent else { return Ok(world) };
        let parent = self.object(engine, parent)?;
        let obj = &self.objects[object];
        let (partype, bone_name) = (obj.partype, obj.parsubstr.clone());
        if partype == 5 || partype == 6 {
            // Vertex parents keep the object's matrix relative to the vertex:
            // `parentinv @ basis`.
            let handle = obj.handle;
            let basis = floats16(&engine.get_json(handle, "matrix_basis")?)
                .ok_or_else(|| ShimError::missing("object basis matrix"))?;
            let inverse = engine.value(handle)?.floats::<16>("parentinv");
            let inverse = if inverse == [0.0; 16] { Mat4::IDENTITY } else { Mat4::from_cols_array(&inverse) };
            return Ok(inverse * basis);
        }
        let mut matrix = self.world(engine, parent)?;
        if partype == 7 {
            let bone = self.bones(engine, parent)?.iter().position(|b| b.name == bone_name);
            if let Some(bone) = bone {
                let info = &self.armatures[&parent][bone];
                let (flag, length, rest) = (info.flag, info.length, info.rest);
                let factor = match engine.value(self.objects[object].handle)?.field("parent_bone_head_tail_factor") {
                    Some(value) => value.float(""),
                    None => 1.0,
                };
                let mut posed = self.pose(engine, parent)?[bone];
                if flag & (1 << 23) != 0 {
                    posed = posed * inverted_safe(rest);
                } else {
                    let offset = posed.y_axis.truncate() * length * factor;
                    posed.w_axis += offset.extend(0.0);
                }
                matrix = matrix * posed;
            }
        }
        Ok(inverted_safe(matrix) * world)
    }

    pub fn matrix_local(&mut self, engine: &NativeEngine, w: usize) -> Result<Mat4> {
        match self.list[w].tag {
            Tag::Object => self.object_local(engine, self.list[w].object),
            Tag::Dupli { instancer } => {
                let parent = self.world(engine, self.list[instancer].object)?;
                Ok(inverted_safe(parent) * self.dupli_matrices[&w])
            }
            Tag::Bone { armature, bone } => {
                let parent = self.bones(engine, armature)?[bone].parent;
                let pose = self.pose(engine, armature)?;
                let inverse = parent.map_or(Mat4::IDENTITY, |p| inverted_safe(pose[p]));
                Ok(inverse * pose[bone])
            }
        }
    }

    pub fn matrix_global(&mut self, engine: &NativeEngine, w: usize) -> Result<Mat4> {
        match self.list[w].tag {
            Tag::Object => self.world(engine, self.list[w].object),
            Tag::Dupli { .. } => Ok(self.dupli_matrices[&w]),
            Tag::Bone { armature, bone } => Ok(self.world(engine, armature)? * self.pose(engine, armature)?[bone]),
        }
    }

    pub fn matrix_rest_local(&mut self, engine: &NativeEngine, w: usize) -> Result<Mat4> {
        match self.list[w].tag {
            Tag::Bone { armature, bone } => {
                let bones = self.bones(engine, armature)?;
                let inverse = bones[bone].parent.map_or(Mat4::IDENTITY, |p| inverted_safe(bones[p].rest));
                Ok(inverse * bones[bone].rest)
            }
            _ => self.matrix_local(engine, w),
        }
    }

    pub fn matrix_rest_global(&mut self, engine: &NativeEngine, w: usize) -> Result<Mat4> {
        match self.list[w].tag {
            Tag::Bone { armature, bone } => Ok(self.world(engine, armature)? * self.bones(engine, armature)?[bone].rest),
            _ => self.matrix_global(engine, w),
        }
    }

    pub fn has_valid_parent(&mut self, engine: &NativeEngine, w: usize) -> Result<bool> {
        let Some(parent) = self.parent(engine, w)? else { return Ok(false) };
        if !self.contains(parent) {
            return Ok(false);
        }
        Ok(match self.list[w].tag {
            Tag::Object => matches!(self.objects[self.list[w].object].partype, 0 | 7),
            _ => true,
        })
    }

    pub fn use_bake_space_transform(&self, settings: &Settings, w: usize) -> bool {
        settings.bake_space_transform
            && self.ty(w).is_some_and(|ty| meshlike(ty) || ty == EMPTY)
    }

    /// `fbx_object_matrix`.
    pub fn fbx_matrix(
        &mut self,
        engine: &NativeEngine,
        settings: &Settings,
        w: usize,
        rest: bool,
        local_space: bool,
        global_space: bool,
    ) -> Result<Mat4> {
        let tag = self.list[w].tag;
        let is_global = !local_space
            && (global_space || !(tag != Tag::Object || self.has_valid_parent(engine, w)?))
            || self.list[w].parented_to_armature;
        let mut matrix = if rest { self.matrix_rest_local(engine, w)? } else { self.matrix_local(engine, w)? };
        let parent = self.parent(engine, w)?;
        match (tag, self.ty(w)) {
            (Tag::Bone { .. }, _) => {
                if let Some((_, inverse)) = settings.bone_correction
                    && !is_global
                    && parent.is_some_and(|p| self.is_bone(p))
                {
                    matrix = inverse * matrix;
                }
                if let Some((correction, _)) = settings.bone_correction {
                    matrix = matrix * correction;
                }
            }
            (_, Some(LIGHT)) => matrix = matrix * Mat4::from_rotation_x(std::f32::consts::FRAC_PI_2),
            (_, Some(CAMERA)) => matrix = matrix * Mat4::from_rotation_y(std::f32::consts::FRAC_PI_2),
            _ => {}
        }
        if let Some(parent) = parent {
            if tag == Tag::Object || matches!(tag, Tag::Dupli { .. }) {
                if let Tag::Bone { armature, bone } = self.list[parent].tag {
                    // Bring the bone-tip space of bone parenting back to the bone's root.
                    let length = self.bones(engine, armature)?[bone].length;
                    matrix = Mat4::from_translation(Vec3::new(0.0, length, 0.0)) * matrix;
                }
            }
            if is_global {
                let parent_matrix = if rest {
                    self.matrix_rest_global(engine, parent)?
                } else {
                    self.matrix_global(engine, parent)?
                };
                matrix = parent_matrix * matrix;
            } else if self.use_bake_space_transform(settings, parent) {
                let parent_local = if rest {
                    self.matrix_rest_local(engine, parent)?
                } else {
                    self.matrix_local(engine, parent)?
                };
                matrix = parent_local * matrix;
                let fbx = self.fbx_matrix(engine, settings, parent, rest, true, false)?;
                matrix = inverted_safe(fbx) * matrix;
            }
        }
        if self.use_bake_space_transform(settings, w) {
            matrix = matrix * settings.global_matrix_inv;
        }
        if is_global {
            matrix = settings.global_matrix * matrix;
        }
        Ok(matrix)
    }

    /// `fbx_object_tx`: location, XYZ euler rotation in radians and scale.
    pub fn transform(
        &mut self,
        engine: &NativeEngine,
        settings: &Settings,
        w: usize,
        previous: Option<[f32; 3]>,
    ) -> Result<(Vec3, [f32; 3], Vec3, glam::Quat)> {
        let matrix = self.fbx_matrix(engine, settings, w, false, false, false)?;
        let (location, rotation, scale) = decompose(matrix);
        Ok((location, euler_xyz(rotation, previous), scale, rotation))
    }
}

/// Instances of the scene's instancing objects, keyed by instancer.
pub(super) fn instances(engine: &mut NativeEngine, warnings: &mut Vec<String>) -> Result<HashMap<u64, Vec<Instance>>> {
    let mut collections = HashSet::new();
    let mut others = HashSet::new();
    for handle in engine.items(Kind::Object) {
        let value = engine.value(handle)?;
        let flags = value.int("transflag");
        if flags & (1 << 8) != 0 && value.ptr(stored(value, "instance_collection", "dup_group")) != 0 {
            collections.insert(handle.old());
        } else if flags & ((1 << 4) | (1 << 9)) != 0
            || value.ptr("particlesystem.first") != 0
            || value.list("modifiers").any(|m| m.ty() == "NodesModifierData")
        {
            others.insert(handle.old());
        }
    }
    let mut out: HashMap<u64, Vec<Instance>> = HashMap::new();
    if !collections.is_empty() {
        let layer = engine.view_layer()?;
        for (source, parent, matrix, _, persistent, ..) in engine.apidata_graph_instances(layer)? {
            let Some(parent) = parent.filter(|p| collections.contains(&p.old())) else { continue };
            out.entry(parent.old()).or_default().push(Instance {
                source,
                id: persistent_id(&persistent),
                matrix: Mat4::from_cols_array(&matrix),
            });
        }
    }
    if !others.is_empty() {
        let mut names = HashMap::new();
        for handle in engine.items(Kind::Object) {
            names.insert(engine.value(handle)?.id_name().to_owned(), handle);
        }
        let mut entities = HashMap::new();
        engine.depsgraph_update()?;
        for (name, &handle) in &names {
            if let Some(id) = engine.object_entity_id(name) {
                entities.insert(id, handle);
            }
        }
        let snapshot = engine.snapshot();
        let mut unnamed = 0usize;
        for entity in ba_core::scene::entities(&snapshot) {
            if entities.contains_key(&entity.id) || entity.visibility == 0 || entity.geometry == [0; 16] {
                continue;
            }
            let Some(&instancer) = entities.get(&entity.parent).filter(|h| others.contains(&h.old())) else { continue };
            let name = crate::native_assets_ops::scene::resource_name(snapshot.bytes(entity.name)).unwrap_or_default();
            let Some(&source) = names.get(&name) else {
                unnamed += 1;
                continue;
            };
            let list = out.entry(instancer.old()).or_default();
            let at = list.len();
            list.push(Instance {
                source,
                id: if at == 0 { String::new() } else { at.to_string() },
                matrix: crate::native_assets_ops::model::matrix(&entity.transform),
            });
        }
        if unnamed > 0 {
            warnings.push(format!("{unnamed} instances of generated geometry have no source object and are not exported"));
        }
    }
    Ok(out)
}

/// `_get_dup_num_id`.
fn persistent_id(ids: &[i32; 8]) -> String {
    let count = ids.iter().rposition(|&i| i != i32::MAX && i != 0).map_or(0, |last| last + 1);
    ids[..count].iter().map(i32::to_string).collect::<Vec<_>>().join(".")
}
