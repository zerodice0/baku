//! `bpy.ops.import_scene.gltf`: a port of Blender's glTF importer
//! (`io_scene_gltf2/blender/imp`), from the node tree to the data-blocks.
mod anim;
mod doc;
mod material;
mod mesh;
mod pointer;
mod vnode;

pub(super) use doc::Doc;
pub(super) use vnode::decompose;

use super::files::FileHost;
use super::scene::id_name;
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use glam::{Mat4, Vec3};
use serde_json::{Value, json};
use std::collections::HashMap;
use std::path::Path;
use vnode::{Kind as Node, ROOT, Tree};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Heuristic {
    Blender,
    Temperance,
    Fortune,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Shading {
    Normals,
    Flat,
    Smooth,
}

/// The operator's properties that change what is built.
#[derive(Clone)]
pub(crate) struct Options {
    pub merge_vertices: bool,
    pub shading: Shading,
    pub bone_heuristic: Heuristic,
    pub disable_bone_shape: bool,
    pub bone_shape_scale_factor: f32,
    pub guess_original_bind_pose: bool,
    pub merge_material_slots: bool,
    pub pack_images: bool,
    pub webp: bool,
    pub ktx: bool,
    pub unused_materials: bool,
    pub select_created: bool,
    pub scene_extras: bool,
    pub scene_as_collection: bool,
    /// `export_import_convert_lighting_mode` is `SPEC` rather than `COMPAT` or `RAW`.
    pub convert_lighting: Lighting,
    pub point_cloud: bool,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Lighting {
    Spec,
    Compat,
    Raw,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            merge_vertices: false,
            shading: Shading::Normals,
            bone_heuristic: Heuristic::Blender,
            disable_bone_shape: false,
            bone_shape_scale_factor: 1.,
            guess_original_bind_pose: true,
            merge_material_slots: true,
            pack_images: true,
            webp: false,
            ktx: false,
            unused_materials: false,
            select_created: true,
            scene_extras: true,
            scene_as_collection: true,
            convert_lighting: Lighting::Spec,
            point_cloud: false,
        }
    }
}

const BONE_SHAPE_COLLECTION: &str = "glTF_not_exported";

struct Import<'a> {
    engine: &'a mut NativeEngine,
    doc: Doc<'a>,
    options: Options,
    tree: Tree,
    /// The object of each vnode.
    objects: Vec<Option<Handle>>,
    bone_names: Vec<String>,
    /// The collection of each glTF scene, and of the orphan nodes.
    scene_collections: Vec<Vec<Handle>>,
    orphans: Option<Handle>,
    master: Handle,
    bone_shape: Option<Handle>,
    meshes: HashMap<(usize, Option<usize>, Vec<u32>), Handle>,
    mesh_extra_ids: HashMap<usize, Handle>,
    written_meshes: Vec<ba_core::dom::WrittenMesh>,
    materials: material::Materials,
    variants: Vec<i32>,
    /// The datablocks made for each glTF camera and light.
    cameras: HashMap<usize, Vec<Handle>>,
    lights: HashMap<usize, Vec<Handle>>,
}

/// Import the file at `path` (already resolved by the host) as Blender does.
pub(crate) fn import(
    engine: &mut NativeEngine,
    files: &dyn FileHost,
    path: &Path,
    options: Options,
) -> Result<Vec<String>, String> {
    let decode = ba_core::dom::file_phase("gltf.decode");
    let doc = Doc::load(engine, files, path)?;
    let tree = vnode::compute(&doc, &options)?;
    drop(decode);
    let _install = ba_core::dom::file_phase("gltf.install");
    let count = tree.nodes.len();
    engine
        .transaction(|engine| {
            engine.defer_edit_no_flush(|engine| {
                let scene = engine.active_scene()?;
                let master = engine.ptr(scene, "master_collection")?
                    .ok_or_else(|| ShimError::missing("scene collection"))?;
                let mut import = Import {
                    engine,
                    doc,
                    options,
                    tree,
                    objects: vec![None; count],
                    bone_names: vec![String::new(); count],
                    scene_collections: Vec::new(),
                    orphans: None,
                    master,
                    bone_shape: None,
                    meshes: HashMap::new(),
                    mesh_extra_ids: HashMap::new(),
                    written_meshes: Vec::new(),
                    materials: material::Materials::default(),
                    variants: Vec::new(),
                    cameras: HashMap::new(),
                    lights: HashMap::new(),
                };
                import.run(scene)?;
                import.engine.record_imported_meshes(import.written_meshes);
                Ok::<_, ShimError>(import.doc.warnings.into_inner())
            })
        })
        .map_err(|e| e.to_string())
}

impl Import<'_> {
    fn run(&mut self, scene: Handle) -> DomResult<()> {
        let default_scene = self.doc.json["scene"].as_u64().map(|s| s as usize);
        if self.options.scene_extras
            && let Some(index) = default_scene
        {
            let extras = self.doc.list("scenes").get(index).map(|s| s["extras"].clone());
            if let Some(extras) = extras {
                self.set_extras(scene, &extras, &[])?;
            }
        }
        let names: Vec<String> = self.doc.json["extensions"]["KHR_materials_variants"]["variants"]
            .as_array().into_iter().flatten().enumerate()
            .map(|(i, v)| v["name"].as_str().map_or_else(|| format!("variant_{i}"), str::to_owned))
            .collect();
        self.variants = super::variants::register_scene(self.engine, &names)?;
        self.create_collections(default_scene)?;

        let mut pending = vec![self.tree.root];
        while let Some(id) = pending.pop() {
            #[cfg(feature = "script")]
            if crate::native_script_ops::budget_expired() {
                return Err(ShimError::invalid("import timed out (timeout_ms budget exceeded)"));
            }
            match self.tree.get(id).kind {
                Node::Object | Node::Inst => {
                    self.create_object(id)?;
                    if self.tree.get(id).is_arma {
                        self.create_bones(id)?;
                    }
                }
                Node::Bone | Node::DummyRoot => {}
            }
            pending.extend(self.tree.get(id).children.iter().rev());
        }

        anim::create(self)?;

        if self.options.unused_materials {
            for index in 0..self.doc.list("materials").len() {
                if !self.materials.used(index) {
                    let material = material::create(self, Some(index), None)?;
                    self.engine.set_json(material, "use_fake_user", json!(true))?;
                }
            }
            for index in 0..self.doc.list("images").len() {
                if !self.materials.has_image(index)
                    && let Some(image) = material::image(self, index)?
                {
                    self.engine.set_json(image, "use_fake_user", json!(true))?;
                }
            }
        }

        let selected: Vec<Handle> = if self.options.select_created && self.options.scene_as_collection {
            (0..self.tree.nodes.len())
                .filter(|&id| self.tree.get(id).kind == Node::Object)
                .filter_map(|id| self.objects[id])
                .collect()
        } else {
            Vec::new()
        };
        let active = (!selected.is_empty()).then(|| self.first_root(default_scene)).flatten();
        self.engine.select(&selected, active)?;
        Ok(())
    }

    /// The object Blender makes active: the first node of the default scene.
    fn first_root(&self, default_scene: Option<usize>) -> Option<Handle> {
        let scenes = self.doc.list("scenes");
        let node = default_scene
            .and_then(|s| scenes.get(s))
            .into_iter()
            .chain(scenes)
            .find_map(|s| s["nodes"][0].as_u64());
        let mut id = match node {
            Some(node) => *self.tree.of_node.get(node as usize)?,
            None => *self.tree.get(self.tree.root).children.first()?,
        };
        if self.tree.get(id).kind == Node::Bone {
            id = self.tree.get(id).bone_arma;
        }
        self.objects.get(id).copied().flatten()
    }

    fn create_collections(&mut self, default_scene: Option<usize>) -> DomResult<()> {
        let scenes = self.doc.list("scenes").to_vec();
        let default = default_scene.unwrap_or(0);
        for (index, scene) in scenes.iter().enumerate() {
            let label = scene["name"].as_str().filter(|n| !n.is_empty())
                .map_or_else(|| format!("Scene {index}"), str::to_owned);
            let mut targets = Vec::new();
            let mut new_scene = None;
            if index != default {
                let name = id_name(self.engine, &label, "Scene");
                new_scene = Some(self.engine.create(Kind::Scene, &name)?);
            }
            if scenes.len() == 1 {
                targets.push(self.master);
            } else if self.options.scene_as_collection {
                let name = id_name(self.engine, &label, "Collection");
                let collection = self.engine.create(Kind::Collection, &name)?;
                self.engine.link_child(self.master, collection)?;
                targets.push(collection);
            } else if let Some(new_scene) = new_scene {
                targets.push(self.engine.ptr(new_scene, "master_collection")?
                    .ok_or_else(|| ShimError::missing("scene collection"))?);
            } else {
                targets.push(self.master);
            }
            self.scene_collections.push(targets);
        }
        if self.tree.nodes.iter().any(|n| n.scenes.is_empty() && n.kind != Node::DummyRoot) {
            let collection = self.engine.create(Kind::Collection, "Orphan Nodes")?;
            self.engine.link_child(self.master, collection)?;
            self.orphans = Some(collection);
        }
        Ok(())
    }

    fn set_extras(&mut self, handle: Handle, extras: &Value, exclude: &[&str]) -> DomResult<()> {
        let Some(extras) = extras.as_object() else { return Ok(()) };
        for (key, value) in extras {
            if matches!(key.as_str(), "cycles" | "cycles_visibility" | "cycles_curves" | "glTF2ExportSettings"
                | "gltf_tmp_data_animations")
                || exclude.contains(&key.as_str())
            {
                continue;
            }
            if self.engine.idprop_set(handle, key, value.clone()).is_err() {
                let text = value.as_str().map_or_else(|| value.to_string(), str::to_owned);
                if let Err(error) = self.engine.idprop_set(handle, key, Value::String(text)) {
                    self.doc.warn(format!("custom property '{key}' was not set: {error}"));
                }
            }
        }
        Ok(())
    }

    fn display_size(&self, id: usize) -> f32 {
        std::iter::once(id)
            .chain(self.tree.get(id).children.iter().copied())
            .map(|v| self.tree.get(v).trs().0.length() * 0.4)
            .fold(f32::INFINITY, f32::min)
            .max(0.001)
    }

    fn create_object(&mut self, id: usize) -> DomResult<()> {
        let vnode = self.tree.get(id);
        let (name, node) = (vnode.name.clone(), vnode.node);
        let (mesh_node, inst_mesh, camera_node, light_node) =
            (vnode.mesh_node, vnode.inst_mesh, vnode.camera_node, vnode.light_node);
        let (is_arma, arma_name, default_name) = (vnode.is_arma, vnode.arma_name.clone(), vnode.default_name.clone());
        let object = if let Some(mesh_node) = mesh_node {
            let pynode = &self.doc.list("nodes")[mesh_node];
            let mesh = pynode["mesh"].as_u64().unwrap_or(u64::MAX) as usize;
            let skin = pynode["skin"].as_u64().map(|s| s as usize);
            self.mesh_object(name.as_deref(), Some(mesh_node), mesh, skin)?
        } else if let Some(mesh) = inst_mesh {
            self.mesh_object(name.as_deref(), None, mesh, None)?
        } else if let Some(camera_node) = camera_node {
            let index = self.doc.list("nodes")[camera_node]["camera"].as_u64().unwrap_or(0) as usize;
            let data = self.camera(index)?;
            self.data_object(name.as_deref(), data)?
        } else if let Some(light_node) = light_node {
            let index = self.doc.list("nodes")[light_node]["extensions"]["KHR_lights_punctual"]["light"]
                .as_u64().unwrap_or(0) as usize;
            let data = self.light(index)?;
            self.data_object(name.as_deref(), data)?
        } else if is_arma {
            let unique = id_name(self.engine, &arma_name, "Armature");
            let data = self.engine.create(Kind::Armature, &unique)?;
            let object = self.data_object(name.as_deref(), data)?;
            if self.options.bone_heuristic == Heuristic::Blender {
                self.engine.set_json(object, "show_in_front", json!(true))?;
                self.engine.set_json(data, "relation_line_position", json!("HEAD"))?;
                if !self.options.disable_bone_shape {
                    self.create_bone_shape()?;
                }
            }
            object
        } else {
            let unique = id_name(self.engine, name.as_deref().unwrap_or(&default_name), "Node");
            let object = self.engine.create_unlinked_object(&unique, None)?;
            let size = self.display_size(id);
            self.engine.set_json(object, "empty_display_size", json!(size))?;
            object
        };
        self.objects[id] = Some(object);
        if let Some(node) = node {
            let extras = self.doc.list("nodes")[node]["extras"].clone();
            self.set_extras(object, &extras, &[])?;
        }

        let (mut location, rotation, scale) = self.tree.get(id).trs();
        if let Some(parent) = self.tree.get(id).parent {
            match self.tree.get(parent).kind {
                Node::Object => {
                    if let Some(target) = self.objects[parent] {
                        self.engine.set_ptr(object, "parent", Some(target))?;
                    }
                }
                Node::Bone => {
                    let arma = self.tree.get(parent).bone_arma;
                    if let Some(target) = self.objects.get(arma).copied().flatten() {
                        self.engine.set_ptr(object, "parent", Some(target))?;
                        self.engine.set_str(object, "parent_type", "BONE")?;
                        let bone = self.bone_names[parent].clone();
                        self.engine.set_str(object, "parent_bone", &bone)?;
                        location += Vec3::new(0., -self.tree.get(parent).bone_length, 0.);
                    }
                }
                Node::DummyRoot | Node::Inst => {}
            }
        }
        self.engine.set_str(object, "rotation_mode", "QUATERNION")?;
        self.engine.set_vec(object, "location", &location.to_array())?;
        self.engine.set_vec(object, "rotation_quaternion", &[rotation.w, rotation.x, rotation.y, rotation.z])?;
        self.engine.set_vec(object, "scale", &scale.to_array())?;

        let scenes = self.tree.get(id).scenes.clone();
        if scenes.is_empty() {
            if let Some(orphans) = self.orphans {
                self.engine.link_object(orphans, object)?;
            }
        } else {
            let mut linked: Vec<Handle> = Vec::new();
            for scene in scenes {
                for &collection in self.scene_collections.get(scene).into_iter().flatten() {
                    if !linked.contains(&collection) {
                        self.engine.link_object(collection, object)?;
                        linked.push(collection);
                    }
                }
            }
        }
        Ok(())
    }

    /// An unlinked object for `data`, named after the node or the data.
    fn data_object(&mut self, name: Option<&str>, data: Handle) -> DomResult<Handle> {
        let fallback = self.engine.value(data)?.id_name().to_owned();
        let unique = id_name(self.engine, name.unwrap_or(&fallback), "Object");
        self.engine.create_unlinked_object(&unique, Some(data))
    }

    fn camera(&mut self, index: usize) -> DomResult<Handle> {
        let camera = self.doc.list("cameras").get(index).cloned()
            .ok_or_else(|| ShimError::value("a node names a missing camera"))?;
        let name = id_name(self.engine, camera["name"].as_str().filter(|n| !n.is_empty()).unwrap_or("Camera"), "Camera");
        let data = self.engine.create(Kind::Camera, &name)?;
        self.cameras.entry(index).or_default().push(data);
        self.set_extras(data, &camera["extras"], &[])?;
        let number = |v: &Value| v.as_f64().map(|v| v as f32);
        if camera["type"] == "orthographic" {
            let ortho = &camera["orthographic"];
            self.engine.set_json(data, "type", json!("ORTHO"))?;
            let magnitude = number(&ortho["xmag"]).unwrap_or(1.).max(number(&ortho["ymag"]).unwrap_or(1.));
            self.engine.set_json(data, "ortho_scale", json!(magnitude * 2.))?;
            self.engine.set_json(data, "clip_start", json!(number(&ortho["znear"]).unwrap_or(0.1)))?;
            self.engine.set_json(data, "clip_end", json!(number(&ortho["zfar"]).unwrap_or(1000.)))?;
        } else {
            let perspective = &camera["perspective"];
            let yfov = number(&perspective["yfov"]).unwrap_or(0.7);
            self.engine.set_json(data, "lens_unit", json!("FOV"))?;
            self.engine.set_json(data, "sensor_fit", json!("VERTICAL"))?;
            let sensor = self.engine.get_json(data, "sensor_height")?.as_f64().unwrap_or(24.) as f32;
            self.engine.set_json(data, "lens", json!((sensor / 2.) / (yfov * 0.5).tan()))?;
            self.engine.set_json(data, "clip_start", json!(number(&perspective["znear"]).unwrap_or(0.1)))?;
            self.engine.set_json(data, "clip_end", json!(number(&perspective["zfar"]).unwrap_or(1e12)))?;
        }
        Ok(data)
    }

    fn light(&mut self, index: usize) -> DomResult<Handle> {
        let light = self.doc.json["extensions"]["KHR_lights_punctual"]["lights"][index].clone();
        let (kind, fallback) = match light["type"].as_str() {
            Some("directional") => ("SUN", "Sun"),
            Some("point") => ("POINT", "Point"),
            Some("spot") => ("SPOT", "Spot"),
            _ => return Err(ShimError::value("a node names a missing light")),
        };
        let name = id_name(self.engine, light["name"].as_str().unwrap_or(fallback), fallback);
        let data = self.engine.create(Kind::Light, &name)?;
        self.lights.entry(index).or_default().push(data);
        self.engine.set_json(data, "type", json!(kind))?;
        if let Some(intensity) = light["intensity"].as_f64() {
            let pointlike = if kind == "SUN" { 1. } else { 4. * std::f64::consts::PI };
            let energy = match self.options.convert_lighting {
                Lighting::Spec => intensity / 683. * pointlike,
                Lighting::Compat => intensity * pointlike,
                Lighting::Raw => intensity,
            };
            self.engine.set_json(data, "energy", json!(energy))?;
        }
        if kind == "SPOT" && light["spot"].is_object() {
            let outer = light["spot"]["outerConeAngle"].as_f64().unwrap_or(std::f64::consts::FRAC_PI_4);
            let inner = light["spot"]["innerConeAngle"].as_f64().unwrap_or(0.);
            self.engine.set_json(data, "spot_size", json!(outer * 2.))?;
            self.engine.set_json(data, "spot_blend", json!(1. - inner / outer))?;
        }
        if light["color"].is_array() {
            self.engine.set_json(data, "color", json!(vnode::floats(&light["color"], [1.; 3])))?;
        }
        self.set_extras(data, &light["extras"], &[])?;
        Ok(data)
    }

    /// The icosphere every bone of an imported armature is drawn with.
    fn create_bone_shape(&mut self) -> DomResult<()> {
        let existing = self.engine.find(Kind::Collection, BONE_SHAPE_COLLECTION).ok();
        let collection = match existing {
            Some(collection) => collection,
            None => {
                let collection = self.engine.create(Kind::Collection, BONE_SHAPE_COLLECTION)?;
                self.engine.link_child(self.master, collection)?;
                self.engine.set_json(collection, "hide_viewport", json!(true))?;
                self.engine.set_json(collection, "hide_render", json!(true))?;
                collection
            }
        };
        let name = id_name(self.engine, "Icosphere", "Icosphere");
        let data = self.engine.create(Kind::Mesh, &name)?;
        crate::primitive_mesh::icosphere_mesh(self.engine, data)?;
        let object = self.engine.create_unlinked_object(&name, Some(data))?;
        self.engine.link_object(collection, object)?;
        self.bone_shape = Some(object);
        Ok(())
    }

    fn create_bones(&mut self, arma: usize) -> DomResult<()> {
        let object = self.objects[arma].ok_or_else(|| ShimError::missing("armature object"))?;
        let armature = self.engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("armature data"))?;
        let mut bones = Vec::new();
        let mut pending: Vec<usize> = self.tree.get(arma).children.iter().rev().copied().collect();
        while let Some(id) = pending.pop() {
            if self.tree.get(id).kind == Node::Bone {
                bones.push(id);
                pending.extend(self.tree.get(id).children.iter().rev());
            }
        }
        let scale = self.tree.get(arma).trs().2;
        let largest = scale.x.max(scale.y).max(scale.z);
        let mut handles: HashMap<usize, Handle> = HashMap::new();
        let mut bounds = (Vec3::INFINITY, Vec3::NEG_INFINITY);
        for &id in &bones {
            let vnode = self.tree.get(id);
            let matrix: Mat4 = vnode.edit_arma;
            let head = matrix.transform_point3(Vec3::ZERO);
            let along = matrix.transform_vector3(Vec3::Y);
            let length = if self.options.bone_heuristic == Heuristic::Blender {
                vnode.bone_length / largest
            } else {
                vnode.bone_length
            };
            let tail = head + along.normalize_or_zero() * length;
            let z = matrix.transform_vector3(Vec3::Z).normalize_or_zero();
            let zero = glam::Mat3::from_cols_array(&NativeEngine::bone_rest_matrix((tail - head).to_array(), 0.));
            let local = zero.transpose() * z;
            let roll = local.x.atan2(local.z);
            let label = vnode.name.clone().unwrap_or_else(|| vnode.default_name.clone());
            let label = id_name(self.engine, &label, "Bone");
            let parent = vnode.parent.and_then(|p| handles.get(&p).copied());
            let node = vnode.node;
            let bone = self.engine.create_bone_with_roll(
                armature, &label, head.to_array(), tail.to_array(), parent, roll,
            )?;
            self.bone_names[id] = self.engine.value(bone)?.string("name").to_owned();
            handles.insert(id, bone);
            if let Some(node) = node {
                let extras = self.doc.list("nodes")[node]["extras"].clone();
                self.set_extras(bone, &extras, &[])?;
            }
            for point in [head, tail] {
                bounds = (bounds.0.min(point), bounds.1.max(point));
            }
        }
        if bones.is_empty() {
            return Ok(());
        }
        let pose = self.engine.ensure_object_pose(object)?.ok_or_else(|| ShimError::missing("armature pose"))?;
        let mut channels = HashMap::new();
        for channel in self.engine.collection_items(pose, "bones")? {
            channels.insert(self.engine.value(channel)?.string("name").to_owned(), channel);
        }
        let dimensions = bounds.1 - bounds.0;
        let smallest = dimensions.x.min(dimensions.y).min(dimensions.z);
        for &id in &bones {
            let vnode = self.tree.get(id);
            let (t, r, s) = vnode.trs();
            let inverse = vnode.edit_rot.conjugate();
            let location = inverse * (t - vnode.edit_trans);
            let rotation = inverse * r;
            let node = vnode.node;
            let channel = *channels.get(&self.bone_names[id]).ok_or_else(|| ShimError::missing("pose bone"))?;
            self.engine.set_vec(channel, "location", &location.to_array())?;
            self.engine.set_vec(channel, "rotation_quaternion", &[rotation.w, rotation.x, rotation.y, rotation.z])?;
            self.engine.set_vec(channel, "scale", &s.to_array())?;
            if let Some(node) = node {
                let extras = self.doc.list("nodes")[node]["extras"].clone();
                self.set_extras(channel, &extras, &[])?;
            }
            if self.options.bone_heuristic == Heuristic::Blender
                && !self.options.disable_bone_shape
                && let Some(shape) = self.bone_shape
            {
                self.engine.set_ptr(channel, "custom_shape", Some(shape))?;
                let size = smallest * 0.05 * self.options.bone_shape_scale_factor;
                self.engine.set_json(channel, "custom_shape_scale_xyz", json!([size, size, size]))?;
                self.engine.set_json(channel, "use_custom_shape_bone_size", json!(false))?;
            }
        }
        Ok(())
    }

    fn mesh_object(
        &mut self,
        name: Option<&str>,
        node: Option<usize>,
        mesh: usize,
        skin: Option<usize>,
    ) -> DomResult<Handle> {
        let Some(pymesh) = self.doc.list("meshes").get(mesh).cloned() else {
            let unique = id_name(self.engine, name.unwrap_or("Invalid Mesh Index"), "Node");
            return self.engine.create_unlinked_object(&unique, None);
        };
        let pynode = node.map(|n| self.doc.list("nodes")[n].clone()).unwrap_or(Value::Null);
        let keys = mesh::shape_key_names(&self.doc, &pymesh);
        // Instances of a Blender mesh share shape keys, so differing weights need separate meshes.
        let weights: Vec<u32> = pynode["weights"].as_array().into_iter().flatten()
            .map(|w| (w.as_f64().unwrap_or(0.) as f32).to_bits()).collect();
        let cache = if keys.is_empty() {
            Some((mesh, skin, Vec::new()))
        } else if node.is_some_and(|n| self.doc.weight_animated(n)) {
            None
        } else {
            Some((mesh, skin, weights))
        };
        let object = match cache.as_ref().and_then(|key| self.meshes.get(key).copied()) {
            Some(data) => self.data_object(name, data)?,
            None => {
                let label = pymesh["name"].as_str().filter(|n| !n.is_empty())
                    .map_or_else(|| format!("Mesh_{mesh}"), str::to_owned);
                let primitives = pymesh["primitives"].as_array().map_or(&[][..], Vec::as_slice);
                let cloud = if self.options.point_cloud {
                    primitives.iter().all(|p| p["mode"].as_u64() == Some(0))
                } else {
                    !primitives.is_empty()
                        && primitives.iter().all(|p| p["extensions"].get("KHR_gaussian_splatting").is_some())
                };
                let (data, object) = if cloud {
                    mesh::point_cloud(self, &pymesh, &label, name)?
                } else {
                    mesh::create(self, &pymesh, &label, name, skin, &keys)?
                };
                if pymesh["extras"].as_object().is_some_and(|extras| !extras.is_empty()) {
                    // Blender attaches the imported ID to the shared extras after
                    // copying them, so another variant sees the preceding ID.
                    if let Some(previous) = self.mesh_extra_ids.insert(mesh, data) {
                        self.engine.idprop_set_pointer(data, "blender_object_data", previous)?;
                    }
                }
                if let Some(key) = cache {
                    self.meshes.insert(key, data);
                }
                object
            }
        };
        if !keys.is_empty() {
            let weights = if pynode["weights"].is_array() { &pynode["weights"] } else { &pymesh["weights"] };
            mesh::set_morph_weights(self, object, &keys, weights)?;
        }
        if let Some(skin) = skin {
            let first = self.doc.list("skins")[skin]["joints"][0].as_u64().unwrap_or(0) as usize;
            let arma = self.tree.get(self.tree.of_node[first]).bone_arma;
            if arma != ROOT
                && let Some(armature) = self.objects.get(arma).copied().flatten()
            {
                let modifier = self.engine.create_modifier(object, "ARMATURE", "Armature")?;
                self.engine.set_ptr(modifier, "object", Some(armature))?;
            }
        }
        Ok(object)
    }
}
