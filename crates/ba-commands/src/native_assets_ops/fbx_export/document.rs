//! `fbx_data_from_scene` and the top-level records of the file.

use super::anim::{self, KTIME, Take};
use super::material::{self, Principled};
use super::mesh::MeshStore;
use super::props::{self, P, V};
use super::scene::{stored, ARMATURE, CAMERA, EMPTY, LIGHT, MESH, Tag, Wrappers, instances, meshlike};
use super::{NameClass, Settings};
use crate::native_assets_ops::files::{FileHost, normalized};
use ba_core::dom::{Handle, NativeEngine, Result, ShimError};
use glam::Mat4;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use ufbx_write::tree::{Elem, FILE_ID, TIME_ID};

const CREATOR: &str = "Blender (stable FBX IO) - 5.3.1 - 5.15.0";

/// The scene settings the file records.
#[derive(Clone)]
pub(super) struct SceneInfo {
    pub name: String,
    pub width: i64,
    pub height: i64,
    pub pixel_x: f32,
    pub pixel_y: f32,
    pub fps: f64,
    pub range: [f64; 2],
    /// The world color, black without a world.
    pub ambient: [f32; 3],
}

/// Unique positive ids for the keys of the file's records.
#[derive(Default)]
pub(super) struct Uuids {
    by_key: HashMap<String, i64>,
    used: HashSet<i64>,
}

impl Uuids {
    pub fn get(&mut self, key: &str) -> i64 {
        if let Some(&id) = self.by_key.get(key) {
            return id;
        }
        // FNV-1a, shortened as Blender shortens its Python hashes.
        let hash = key.bytes().fold(0xcbf2_9ce4_8422_2325u64, |h, b| (h ^ u64::from(b)).wrapping_mul(0x100_0000_01b3));
        let mut id = (hash % 1_000_000_000) as i64;
        while id == 0 || !self.used.insert(id) {
            id += 1;
        }
        self.by_key.insert(key.to_owned(), id);
        id
    }
}

pub(super) struct ShapeEntry {
    pub block: usize,
    pub name: String,
    pub vgroup: String,
    pub value: f32,
    pub channel: String,
    pub geometry: String,
    pub positions: Vec<f64>,
    pub normals: Vec<f64>,
    pub indices: Vec<i32>,
}

pub(super) struct ShapeData {
    pub mesh: usize,
    pub key: String,
    pub shapes: Vec<ShapeEntry>,
}

pub(super) struct SkinMesh {
    pub mesh: usize,
    pub object: usize,
    pub key: String,
    /// Bone wrapper and cluster key.
    pub clusters: Vec<(usize, String)>,
}

pub(super) struct Skin {
    pub armature: usize,
    pub meshes: Vec<SkinMesh>,
}

pub(super) struct LeafBone {
    pub name: String,
    pub parent: usize,
    pub node_key: String,
    pub attr_key: String,
    pub matrix: Mat4,
    pub hide: bool,
    pub size: f64,
}

pub(super) struct CameraData {
    pub wrapper: usize,
    pub data: Handle,
    pub key: String,
}

pub(super) struct TextureData {
    pub material: usize,
    /// Index into the material's textures.
    pub slot: usize,
    pub property: &'static str,
    pub fbx: &'static str,
    pub key: String,
}

pub(super) struct Video {
    pub image: Handle,
    pub textures: Vec<usize>,
}

#[derive(Default)]
pub(super) struct Gathered {
    pub empties: Vec<usize>,
    pub lights: Vec<(Handle, String)>,
    pub cameras: Vec<CameraData>,
    /// Object wrapper to mesh, in Blender's `data_meshes` order.
    pub meshes: Vec<(usize, usize)>,
    pub shapes: Vec<ShapeData>,
    pub skins: Vec<Skin>,
    pub bones: Vec<usize>,
    pub leaf_bones: Vec<LeafBone>,
    pub materials: Vec<(Handle, Principled)>,
    pub textures: Vec<TextureData>,
    pub videos: Vec<Video>,
    /// Mesh index to `(material address, FBX material index)`.
    pub mesh_materials: HashMap<usize, Vec<(u64, i32)>>,
    /// `(material, object wrapper)` connections.
    material_links: Vec<(usize, usize)>,
    /// `(armature wrapper, object wrapper)` bindings.
    armature_parents: HashSet<(usize, usize)>,
}

pub(super) fn material_key(name: &str) -> String {
    format!("Material#{name}")
}

pub(super) fn video_key(name: &str) -> String {
    format!("Video#{name}")
}

/// Where image files are referenced from (`FBXExportSettingsMedia`).
pub(super) struct Media<'f> {
    pub files: &'f dyn FileHost,
    pub path_mode: PathMode,
    pub base_src: PathBuf,
    pub base_dst: PathBuf,
    pub subdir: String,
    /// `(source, destination)` files to copy beside the export.
    pub copies: Vec<(PathBuf, PathBuf)>,
    pub embedded: HashSet<String>,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum PathMode {
    Auto,
    Absolute,
    Relative,
    Match,
    Strip,
    Copy,
}

/// `os.path.relpath` of two absolute paths.
fn relative_path(path: &Path, base: &Path) -> String {
    let (mut path_parts, mut base_parts) = (path.components().peekable(), base.components().peekable());
    while path_parts.peek().is_some() && path_parts.peek() == base_parts.peek() {
        path_parts.next();
        base_parts.next();
    }
    let mut out = PathBuf::new();
    for _ in base_parts {
        out.push("..");
    }
    out.extend(path_parts);
    if out.as_os_str().is_empty() { ".".to_owned() } else { out.to_string_lossy().into_owned() }
}

/// `bpy.path.clean_name`.
pub(super) fn clean_name(name: &str) -> String {
    name.chars()
        .map(|c| if c.is_ascii_alphanumeric() || c == '-' || c == '_' || c > '\u{ff}' { c } else { '_' })
        .collect()
}

pub(super) struct Exporter<'a, 'f> {
    pub engine: &'a NativeEngine,
    pub settings: &'a Settings,
    pub render: &'a SceneInfo,
    pub wrappers: Wrappers,
    pub store: &'a MeshStore,
    pub data: &'a Gathered,
    pub templates: &'a props::Templates,
    pub uuids: Uuids,
    pub animated: HashSet<(String, &'static str)>,
    pub warnings: Vec<String>,
    pub media: &'a mut Media<'f>,
}

fn object_materials(engine: &NativeEngine, wrappers: &Wrappers, w: usize) -> Result<Vec<Option<Handle>>> {
    let wrapper = &wrappers.list[w];
    if let Some(materials) = &wrapper.override_materials {
        return Ok(materials.clone());
    }
    if matches!(wrapper.tag, Tag::Bone { .. }) {
        return Ok(Vec::new());
    }
    engine.material_slots(wrappers.objects[wrapper.object].handle)
}

impl Exporter<'_, '_> {
    pub(super) fn materials_of(&mut self, w: usize) -> Result<Vec<Option<Handle>>> {
        object_materials(self.engine, &self.wrappers, w)
    }

    fn image_abspath(&self, image: Handle, raw: &str) -> Result<PathBuf> {
        let library = self.engine.value(image)?.ptr("id.lib");
        let start = match self.engine.document().get(library) {
            Some(library) => {
                let path = library.string(stored(library, "filepath", "name"));
                let path = match path.strip_prefix("//") {
                    Some(rest) => self.media.base_src.join(rest),
                    None => PathBuf::from(path),
                };
                path.parent().map(Path::to_owned).unwrap_or_default()
            }
            _ => self.media.base_src.clone(),
        };
        Ok(normalized(&match raw.strip_prefix("//") {
            Some(rest) => start.join(rest),
            None => PathBuf::from(raw),
        }))
    }

    fn image_path_text(&self, image: Handle) -> Result<String> {
        let path = self.engine.image_filepath(image)?;
        if !path.is_empty() {
            return Ok(path);
        }
        // A packed image without a path gets one unlikely to collide.
        let value = self.engine.value(image)?;
        let mut folder = PathBuf::from("textures/packed");
        if let Some(library) = self.engine.document().get(value.ptr("id.lib")) {
            folder.push(clean_name(library.id_name()));
        }
        folder.push(clean_name(value.id_name()));
        Ok(format!("//{}", folder.display()))
    }

    /// `_gen_vid_path`: the absolute and the referenced file name of an image.
    pub(super) fn media_path(&mut self, image: Handle) -> Result<(String, String)> {
        let raw = self.image_path_text(image)?;
        let absolute = self.image_abspath(image, &raw)?;
        let mut mode = self.media.path_mode;
        if mode == PathMode::Match {
            mode = if raw.starts_with("//") { PathMode::Relative } else { PathMode::Absolute };
        }
        if mode == PathMode::Auto {
            let inside = absolute != self.media.base_dst && absolute.starts_with(&self.media.base_dst);
            mode = if inside { PathMode::Relative } else { PathMode::Absolute };
        }
        let file_name = |path: &Path| path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
        let reference = match mode {
            PathMode::Copy => {
                let destination = self.media.base_dst.join(&self.media.subdir).join(file_name(&absolute));
                let pair = (absolute.clone(), destination.clone());
                if !self.media.copies.contains(&pair) {
                    self.media.copies.push(pair);
                }
                relative_path(&destination, &self.media.base_dst)
            }
            PathMode::Relative => {
                if absolute.is_absolute() {
                    relative_path(&absolute, &self.media.base_dst)
                } else {
                    absolute.to_string_lossy().into_owned()
                }
            }
            PathMode::Strip => file_name(&absolute),
            _ => absolute.to_string_lossy().into_owned(),
        };
        let full = normalized(&self.media.base_dst.join(&reference));
        Ok((full.to_string_lossy().into_owned(), reference))
    }

    /// The `Content` of a video, once per file.
    pub(super) fn embedded_content(&mut self, image: Handle, absolute: &str) -> Result<Option<Vec<u8>>> {
        let value = self.engine.value(image)?;
        if value.ptr("packedfiles.first") != 0 || value.ptr("packedfile") != 0 {
            if self.media.embedded.contains(absolute) {
                return Ok(None);
            }
            let content = self.engine.image_packed_bytes(image)?;
            self.media.embedded.insert(absolute.to_owned());
            return Ok(content);
        }
        let raw = self.engine.image_filepath(image)?;
        let path = self.image_abspath(image, &raw)?;
        let key = path.to_string_lossy().into_owned();
        if !self.media.embedded.insert(key) {
            return Ok(None);
        }
        let read = self.media.files.source(&path).and_then(|path| self.media.files.read(&path));
        Ok(Some(match read {
            Ok(bytes) => bytes,
            Err(error) => {
                self.warnings.push(format!("embedding file {} failed ({})", path.display(), error.message));
                Vec::new()
            }
        }))
    }
}

fn allowed(settings: &Settings, ty: i64, dupli: bool) -> bool {
    let types = &settings.types;
    match ty {
        EMPTY => types.empty,
        CAMERA => types.camera,
        LIGHT => types.light,
        ARMATURE => types.armature && !dupli,
        MESH => types.mesh,
        2..=5 => types.other,
        _ => false,
    }
}

/// `fbx_data_mesh_shapes_elements` data: the shape keys' differences.
fn shape_data(settings: &Settings, store: &MeshStore, mesh: usize) -> Result<Option<ShapeData>> {
    let data = &store.meshes[mesh];
    let Some(keys) = &data.keys else { return Ok(None) };
    let geometry = &*data.mesh;
    let bake_co = settings.bake_space_transform.then_some(settings.global_matrix);
    let bake_no = settings.bake_space_transform.then(|| super::mesh::normal_matrix(settings));
    let cos_nors = |block: usize| -> Result<(Vec<f64>, Vec<f64>)> {
        let positions: &[[f32; 3]] = if block == 0 { &geometry.positions } else { &keys.blocks[block].positions };
        if positions.len() != geometry.positions.len() {
            return Err(ShimError::value(format!("shape key of mesh {} has another vertex count", data.name)));
        }
        let normals = ba_blend::mesh::vertex_normals(positions, &geometry.corner_verts, &geometry.face_offsets, None)
            .map_err(|e| ShimError::value(e.to_string()))?;
        Ok((
            super::mesh::positions_array(positions, bake_co),
            normals.iter().flat_map(|&n| super::mesh::normal_value(n, bake_no)).collect(),
        ))
    };
    let mut cache: HashMap<usize, (Vec<f64>, Vec<f64>)> = HashMap::new();
    let mut shapes = Vec::new();
    for (index, block) in keys.blocks.iter().enumerate().skip(1) {
        let relative = if block.relative < keys.blocks.len() { block.relative } else { 0 };
        let mut positions = Vec::new();
        let mut normals = Vec::new();
        let mut indices = Vec::new();
        if relative != index {
            for wanted in [index, relative] {
                if !cache.contains_key(&wanted) {
                    let value = cos_nors(wanted)?;
                    cache.insert(wanted, value);
                }
            }
            let (co, no) = &cache[&index];
            let (ref_co, ref_no) = &cache[&relative];
            if co != ref_co {
                for v in 0..co.len() / 3 {
                    let at = v * 3..v * 3 + 3;
                    let similar = at.clone().all(|i| (co[i] - ref_co[i]).abs() <= 1e-6 * ref_co[i].abs())
                        && at.clone().all(|i| (no[i] - ref_no[i]).abs() <= 1e-4 + 1e-6 * ref_no[i].abs());
                    if !similar {
                        indices.push(v as i32);
                        positions.extend(at.clone().map(|i| co[i] - ref_co[i]));
                        normals.extend(at.map(|i| no[i] - ref_no[i]));
                    }
                }
            }
        }
        // An empty shape crashes some readers: keep it with one unmoved vertex.
        if indices.is_empty() {
            positions = vec![0.0; 3];
            normals = vec![0.0; 3];
            indices = vec![0];
        }
        shapes.push(ShapeEntry {
            block: index,
            name: block.name.clone(),
            vgroup: block.vgroup.clone(),
            value: block.value,
            channel: format!("{}|Shape|{}", data.key(), block.name),
            geometry: format!("{}|Geometry|{}", data.key(), block.name),
            positions,
            normals,
            indices,
        });
    }
    Ok(Some(ShapeData { mesh, key: format!("{}|Shape", data.key()), shapes }))
}

fn skeleton(
    engine: &NativeEngine,
    settings: &Settings,
    wrappers: &mut Wrappers,
    data: &mut Gathered,
    meshes: &HashMap<usize, usize>,
    store: &MeshStore,
    arm: usize,
) -> Result<()> {
    data.empties.push(arm);
    let arm_object = wrappers.list[arm].object;
    let arm_handle = wrappers.objects[arm_object].handle;
    let bones = wrappers.bones(engine, arm_object)?;
    let mut used = vec![!settings.use_armature_deform_only; bones.len()];
    if settings.use_armature_deform_only {
        for (i, bone) in bones.iter().enumerate() {
            // `BONE_NO_DEFORM`; deforming bones keep their ancestors.
            if bone.flag & (1 << 12) == 0 {
                used[i] = true;
                let mut parent = bone.parent;
                while let Some(p) = parent {
                    used[p] = true;
                    parent = bones[p].parent;
                }
            }
        }
    }
    let mut list = Vec::new();
    for (i, used) in used.iter().enumerate() {
        if *used {
            list.push(wrappers.wrap_bone(engine, arm_object, i)?);
        }
    }
    if list.is_empty() {
        return Ok(());
    }
    data.bones.extend(&list);
    let arm_name = wrappers.objects[arm_object].name.clone();
    let mut skin = Skin { armature: arm, meshes: Vec::new() };
    for w in wrappers.exported.clone() {
        let wrapper = &wrappers.list[w];
        if wrapper.tag != Tag::Object {
            continue;
        }
        let object = &wrappers.objects[wrapper.object];
        if object.ty != MESH {
            continue;
        }
        let mut deformed = object.partype == 4 && object.parent.is_some_and(|p| p.old() == arm_handle.old());
        let mut grouped = false;
        for modifier in engine.modifiers(object.handle)? {
            let value = engine.value(modifier)?;
            if value.ty() == "ArmatureModifierData" && value.ptr("object") == arm_handle.old() {
                deformed = true;
                // `ARM_DEF_VGROUP`: only vertex group binding exports.
                grouped |= value.int("deformflag") & 1 != 0;
            }
        }
        if !deformed || !grouped {
            continue;
        }
        let Some(&mesh) = meshes.get(&w) else { continue };
        let mesh_key = store.meshes[mesh].key();
        let clusters = list
            .iter()
            .map(|&bone| (bone, format!("{arm_name}|{mesh_key}|{}|Cluster", wrappers.list[bone].key)))
            .collect();
        let entry = SkinMesh { mesh, object: w, key: format!("{arm_name}|{mesh_key}|Skin"), clusters };
        match skin.meshes.iter_mut().find(|m| m.mesh == mesh) {
            Some(existing) => *existing = entry,
            None => skin.meshes.push(entry),
        }
        data.armature_parents.insert((arm, w));
        wrappers.list[w].parented_to_armature = true;
    }
    if !skin.meshes.is_empty() {
        data.skins.push(skin);
    }
    for bone in list {
        wrappers.export(bone);
    }
    Ok(())
}

pub(super) struct Built {
    pub wrappers: Wrappers,
    pub store: MeshStore,
    pub data: Gathered,
    pub takes: Vec<Take>,
}

/// Everything the file is written from. The document is left as it was.
pub(super) fn gather(
    engine: &mut NativeEngine,
    settings: &Settings,
    scene: &SceneInfo,
    context: &[Handle],
    warnings: &mut Vec<String>,
) -> Result<Built> {
    let found = instances(engine, warnings)?;
    let mut wrappers = Wrappers::new(engine)?;
    let mut data = Gathered::default();
    for &handle in context {
        let value = engine.value(handle)?;
        if !allowed(settings, value.int("type"), false) {
            continue;
        }
        let w = wrappers.wrap(engine, handle)?;
        wrappers.export(w);
        for instance in found.get(&handle.old()).into_iter().flatten() {
            if allowed(settings, engine.value(instance.source)?.int("type"), true) {
                let dupli = wrappers.wrap_instance(engine, w, instance)?;
                wrappers.export(dupli);
            }
        }
    }
    let mut light_seen = HashSet::new();
    for &w in &wrappers.exported {
        let object = &wrappers.objects[wrappers.list[w].object];
        match object.ty {
            LIGHT => {
                if let Some(lamp) = object.data
                    && light_seen.insert(lamp.old())
                {
                    data.lights.push((lamp, format!("Light#{}", engine.value(lamp)?.id_name())));
                }
            }
            CAMERA => {
                if let Some(camera) = object.data {
                    data.cameras.push(CameraData {
                        wrapper: w,
                        data: camera,
                        key: format!("Camera#{}", engine.value(camera)?.id_name()),
                    });
                }
            }
            EMPTY => data.empties.push(w),
            _ => {}
        }
    }

    let mut store = MeshStore::new(engine)?;
    let mut mesh_of: HashMap<usize, usize> = HashMap::new();
    for w in wrappers.exported.clone() {
        let object = wrappers.list[w].object;
        if !meshlike(wrappers.objects[object].ty) {
            continue;
        }
        let dupli = matches!(wrappers.list[w].tag, Tag::Dupli { .. });
        let original = match dupli {
            true => Some(wrappers.wrap(engine, wrappers.objects[object].handle)?),
            false => None,
        };
        if let Some(original) = original
            && let Some(&mesh) = mesh_of.get(&original)
        {
            mesh_of.insert(w, mesh);
            data.meshes.push((w, mesh));
            wrappers.list[w].override_materials = wrappers.list[original].override_materials.clone();
            continue;
        }
        let enabled = wrappers.enabled.contains(&wrappers.objects[object].handle.old());
        let (mesh, materials) = match mesh_of.get(&w) {
            Some(&mesh) => (mesh, None),
            None => store.acquire(engine, settings, &wrappers.objects[object], enabled, warnings)?,
        };
        if materials.is_some() {
            wrappers.list[w].override_materials = materials;
        }
        if mesh_of.insert(w, mesh).is_none() {
            data.meshes.push((w, mesh));
        }
        if let Some(original) = original
            && mesh_of.insert(original, mesh).is_none()
        {
            data.meshes.push((original, mesh));
        }
    }

    let mut shaped = HashSet::new();
    for &(_, mesh) in &data.meshes {
        if shaped.insert(mesh)
            && let Some(shapes) = shape_data(settings, &store, mesh)?
        {
            data.shapes.push(shapes);
        }
    }

    for w in wrappers.exported.clone() {
        if wrappers.list[w].tag == Tag::Object && wrappers.objects[wrappers.list[w].object].ty == ARMATURE {
            skeleton(engine, settings, &mut wrappers, &mut data, &mesh_of, &store, w)?;
        }
    }

    if settings.add_leaf_bones {
        let with_children: HashSet<usize> = {
            let mut set = HashSet::new();
            for &bone in &data.bones {
                if let Some(parent) = wrappers.parent(engine, bone)?
                    && wrappers.is_bone(parent)
                {
                    set.insert(parent);
                }
            }
            set
        };
        for &w in data.bones.clone().iter().filter(|w| !with_children.contains(w)) {
            let Tag::Bone { armature, bone } = wrappers.list[w].tag else { continue };
            let info = &wrappers.bones(engine, armature)?[bone];
            let (hide, radius, length) =
                (info.flag & (1 << 10) != 0, info.head_radius, (info.tail_local - info.head_local).length());
            let mut matrix = Mat4::from_translation(glam::Vec3::new(0.0, length, 0.0));
            if let Some((correction, inverse)) = settings.bone_correction {
                matrix = inverse * matrix * correction;
            }
            let wrapper = &wrappers.list[w];
            data.leaf_bones.push(LeafBone {
                name: format!("{}_end", wrapper.name),
                parent: w,
                node_key: format!("{}_end_node", wrapper.key),
                attr_key: format!("{}_end_nodeattr", wrapper.key),
                matrix,
                hide,
                size: f64::from(radius) * settings.global_scale * 33.0,
            });
        }
    }

    // Materials, their textures and images.
    let mut material_at: HashMap<u64, usize> = HashMap::new();
    for &w in &wrappers.exported {
        for material in object_materials(engine, &wrappers, w)?.into_iter().flatten() {
            if !material_at.contains_key(&material.old()) {
                material_at.insert(material.old(), data.materials.len());
                data.materials.push((material, material::principled(engine, material)?));
            }
        }
    }
    let mut video_at: HashMap<u64, usize> = HashMap::new();
    for (index, (material, wrap)) in data.materials.iter().enumerate() {
        let name = engine.value(*material)?.id_name();
        let mut keyed: HashMap<&str, usize> = HashMap::new();
        for (slot, &(property, fbx, ref texture)) in wrap.textures.iter().enumerate() {
            let at = match keyed.get(property) {
                Some(&at) => {
                    data.textures[at].fbx = fbx;
                    data.textures[at].slot = slot;
                    at
                }
                None => {
                    keyed.insert(property, data.textures.len());
                    data.textures.push(TextureData {
                        material: index,
                        slot,
                        property,
                        fbx,
                        key: format!("{}|{property}|Texture", material_key(name)),
                    });
                    data.textures.len() - 1
                }
            };
            let video = *video_at.entry(texture.image.old()).or_insert_with(|| {
                data.videos.push(Video { image: texture.image, textures: Vec::new() });
                data.videos.len() - 1
            });
            data.videos[video].textures.push(at);
        }
    }

    // Material indices follow the order of the material-to-model connections.
    for &w in &wrappers.exported {
        let mesh = meshlike(wrappers.ty(w).unwrap_or(-1)).then(|| mesh_of.get(&w).copied()).flatten();
        let mut done = HashSet::new();
        let mut index = 0;
        for material in object_materials(engine, &wrappers, w)?.into_iter().flatten() {
            if !done.insert(material.old()) {
                continue;
            }
            data.material_links.push((material_at[&material.old()], w));
            let Some(mesh) = mesh else { continue };
            let slots = data.mesh_materials.entry(mesh).or_default();
            if !slots.iter().any(|(old, _)| *old == material.old()) {
                slots.push((material.old(), index));
            }
            index += 1;
        }
    }

    let takes = if settings.bake_anim {
        let inputs = anim::Inputs {
            settings,
            store: &store,
            shapes: &data.shapes,
            cameras: &data.cameras,
            scene_name: &scene.name,
            fps: scene.fps,
        };
        anim::collect(engine, &mut wrappers, &inputs, scene.range, warnings)?
    } else {
        Vec::new()
    };
    wrappers.clear_frame();
    Ok(Built { wrappers, store, data, takes })
}

fn templates(settings: &Settings, wrappers: &Wrappers, data: &Gathered, takes: &[Take]) -> props::Templates {
    let gscale = settings.global_scale;
    let mut out = props::Templates::default();
    out.add("GlobalSettings", 1, gscale);
    let mut add = |key: &'static str, users: usize, always: bool| {
        if users > 0 || always {
            out.add(key, users, gscale);
        }
    };
    add("Null", data.empties.len(), false);
    add("Light", data.lights.len(), false);
    add("Camera", data.cameras.len(), false);
    add("Bone", data.bones.len(), false);
    let meshes: HashSet<usize> = data.meshes.iter().map(|&(_, mesh)| mesh).collect();
    let shape_count: usize = data.shapes.iter().map(|s| s.shapes.len()).sum();
    add("Geometry", meshes.len() + shape_count, !data.meshes.is_empty());
    add("Model", wrappers.exported.len(), false);
    add("BindPose", data.armature_parents.len(), false);
    let mut deformers = 0;
    deformers += data.skins.len();
    deformers += data.skins.iter().flat_map(|s| &s.meshes).map(|m| m.clusters.len()).sum::<usize>();
    deformers += data.shapes.len() + shape_count;
    add("Deformers", deformers, false);
    add("Material", data.materials.len(), false);
    add("TextureFile", data.textures.len(), false);
    add("Video", data.videos.len(), false);
    if !takes.is_empty() {
        let nodes: usize = takes.iter().flat_map(|t| &t.elements).map(|(_, n)| n.len()).sum();
        let curves = takes
            .iter()
            .flat_map(|t| &t.elements)
            .flat_map(|(_, n)| n)
            .flat_map(|n| &n.curves)
            .filter(|c| !c.times.is_empty())
            .count();
        add("AnimationStack", takes.len(), true);
        add("AnimationLayer", takes.len(), true);
        add("AnimationCurveNode", nodes, true);
        add("AnimationCurve", curves, true);
    }
    out
}

/// `RIGHT_HAND_AXES`: `(axis, sign)` of up, front and coordinate.
fn right_hand_axes(up: &str, forward: &str) -> Option<[(i64, i64); 3]> {
    const TABLE: [(&str, &str, [(i64, i64); 3]); 24] = [
        ("X", "-Y", [(0, 1), (1, 1), (2, 1)]),
        ("X", "Y", [(0, 1), (1, -1), (2, -1)]),
        ("X", "-Z", [(0, 1), (2, 1), (1, -1)]),
        ("X", "Z", [(0, 1), (2, -1), (1, 1)]),
        ("-X", "-Y", [(0, -1), (1, 1), (2, -1)]),
        ("-X", "Y", [(0, -1), (1, -1), (2, 1)]),
        ("-X", "-Z", [(0, -1), (2, 1), (1, 1)]),
        ("-X", "Z", [(0, -1), (2, -1), (1, -1)]),
        ("Y", "-X", [(1, 1), (0, 1), (2, -1)]),
        ("Y", "X", [(1, 1), (0, -1), (2, 1)]),
        ("Y", "-Z", [(1, 1), (2, 1), (0, 1)]),
        ("Y", "Z", [(1, 1), (2, -1), (0, -1)]),
        ("-Y", "-X", [(1, -1), (0, 1), (2, 1)]),
        ("-Y", "X", [(1, -1), (0, -1), (2, -1)]),
        ("-Y", "-Z", [(1, -1), (2, 1), (0, -1)]),
        ("-Y", "Z", [(1, -1), (2, -1), (0, 1)]),
        ("Z", "-X", [(2, 1), (0, 1), (1, 1)]),
        ("Z", "X", [(2, 1), (0, -1), (1, -1)]),
        ("Z", "-Y", [(2, 1), (1, 1), (0, -1)]),
        ("Z", "Y", [(2, 1), (1, -1), (0, 1)]),
        ("-Z", "-X", [(2, -1), (0, 1), (1, -1)]),
        ("-Z", "X", [(2, -1), (0, -1), (1, 1)]),
        ("-Z", "-Y", [(2, -1), (1, 1), (0, 1)]),
        ("-Z", "Y", [(2, -1), (1, -1), (0, -1)]),
    ];
    TABLE.iter().find(|(u, f, _)| *u == up && *f == forward).map(|(_, _, axes)| *axes)
}

/// `FBX_FRAMERATES`: the matching time mode and rate, else a custom one.
fn time_mode(fps: f64) -> (i64, f64) {
    const RATES: [(f64, i64); 17] = [
        (120.0, 1),
        (100.0, 2),
        (60.0, 3),
        (50.0, 4),
        (48.0, 5),
        (30.0, 6),
        (30.0, 7),
        (30.0 / 1.001, 9),
        (30.0 / 1.001, 8),
        (25.0, 10),
        (24.0, 11),
        (24.0 / 1.001, 13),
        (96.0, 15),
        (72.0, 16),
        (60.0 / 1.001, 17),
        (120.0 / 1.001, 18),
        (-1.0, 14),
    ];
    for (rate, mode) in RATES {
        if fps == rate || (fps - rate).abs() / fps.abs().max(rate.abs()) <= 1e-6 {
            return (mode, rate);
        }
    }
    (14, fps)
}

/// Year, month, day, hour, minute, second and millisecond of now, in UTC.
fn now() -> [i32; 7] {
    let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default();
    let seconds = since.as_secs() as i64;
    let (days, rest) = (seconds.div_euclid(86_400), seconds.rem_euclid(86_400));
    // Civil date from days since 1970-01-01.
    let z = days + 719_468;
    let era = z.div_euclid(146_097);
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1460 + doe / 36_524 - doe / 146_096) / 365;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = doy - (153 * mp + 2) / 5 + 1;
    let month = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = yoe + era * 400 + i64::from(month <= 2);
    [year, month, day, rest / 3600, rest / 60 % 60, rest % 60, i64::from(since.subsec_millis())].map(|v| v as i32)
}

impl Exporter<'_, '_> {
    fn header(&mut self) -> Result<Vec<Elem>> {
        const VENDOR: &str = "Blender Foundation";
        const APP: &str = "Blender (stable FBX IO)";
        const VERSION: &str = "5.3.1";
        let mut header = Elem::new("FBXHeaderExtension");
        header.child_i32("FBXHeaderVersion", 1003);
        header.child_i32("FBXVersion", 7400);
        header.child_i32("EncryptionType", 0);
        let stamp = header.child("CreationTimeStamp");
        stamp.child_i32("Version", 1000);
        for (id, value) in ["Year", "Month", "Day", "Hour", "Minute", "Second", "Millisecond"].into_iter().zip(now()) {
            stamp.child_i32(id, value);
        }
        header.child_str("Creator", CREATOR);
        let info = header.child_str("SceneInfo", "GlobalInfo".name_class("SceneInfo"));
        info.add_str("UserData");
        info.child_str("Type", "UserData");
        info.child_i32("Version", 100);
        let meta = info.child("MetaData");
        meta.child_i32("Version", 100);
        for id in ["Title", "Subject", "Author", "Keywords", "Revision", "Comment"] {
            meta.child_str(id, "");
        }
        let mut items = Vec::new();
        props::set(&mut items, P::Url, "DocumentUrl", "/foobar.fbx");
        props::set(&mut items, P::Url, "SrcDocumentUrl", "/foobar.fbx");
        for (compound, last) in [("Original", false), ("LastSaved", true)] {
            props::compound(&mut items, compound);
            let name = |member: &str| format!("{compound}|{member}");
            props::set(&mut items, P::KString, &name("ApplicationVendor"), VENDOR);
            props::set(&mut items, P::KString, &name("ApplicationName"), APP);
            props::set(&mut items, P::KString, &name("ApplicationVersion"), VERSION);
            props::set(&mut items, P::DateTime, &name("DateTime_GMT"), "01/01/1970 00:00:00.000");
            if !last {
                props::set(&mut items, P::KString, &name("FileName"), "/foobar.fbx");
            }
        }
        props::set(&mut items, P::KString, "Original|ApplicationNativeFile", self.engine.file_path().as_str());
        info.children.push(props::properties(items));

        let mut file_id = Elem::new("FileId");
        file_id.add_bytes(&FILE_ID);
        let mut created = Elem::new("CreationTime");
        created.add_str(TIME_ID);
        let mut creator = Elem::new("Creator");
        creator.add_str(CREATOR);

        let mut global = Elem::new("GlobalSettings");
        global.child_i32("Version", 1000);
        let axes = right_hand_axes(&self.settings.axis_up, &self.settings.axis_forward)
            .ok_or_else(|| ShimError::value("forward and up cannot use the same axis"))?;
        let [up, front, coordinate] = axes;
        let (mode, rate) = time_mode(self.render.fps);
        let mut items = Vec::new();
        for (name, value) in [
            ("UpAxis", up.0),
            ("UpAxisSign", up.1),
            ("FrontAxis", front.0),
            ("FrontAxisSign", front.1),
            ("CoordAxis", coordinate.0),
            ("CoordAxisSign", coordinate.1),
            ("OriginalUpAxis", -1),
            ("OriginalUpAxisSign", 1),
        ] {
            props::set(&mut items, P::Integer, name, V::I(value));
        }
        props::set(&mut items, P::Double, "UnitScaleFactor", self.settings.unit_scale);
        props::set(&mut items, P::Double, "OriginalUnitScaleFactor", self.settings.unit_scale);
        props::set(&mut items, P::ColorRgb, "AmbientColor", [0.0; 3]);
        props::set(&mut items, P::KString, "DefaultCamera", "Producer Perspective");
        props::set(&mut items, P::Enum, "TimeMode", V::I(mode));
        props::set(&mut items, P::KTime, "TimeSpanStart", V::I(0));
        props::set(&mut items, P::KTime, "TimeSpanStop", V::I(KTIME as i64));
        props::set(&mut items, P::Double, "CustomFrameRate", rate);
        global.children.push(props::properties(items));

        let mut documents = Elem::new("Documents");
        documents.child_i32("Count", 1);
        let uuid = self.uuids.get(&format!("__FBX_Document__{}", self.render.name));
        let document = documents.child_i64("Document", uuid);
        document.add_str(&self.render.name).add_str(&self.render.name);
        let mut items = Vec::new();
        props::set(&mut items, P::Object, "SourceObject", V::None);
        props::set(&mut items, P::KString, "ActiveAnimStackName", "");
        document.children.push(props::properties(items));
        document.child_i64("RootNode", 0);

        Ok(vec![header, file_id, created, creator, global, documents, Elem::new("References")])
    }

    fn objects(&mut self) -> Result<Elem> {
        let data = self.data;
        let mut objects = Elem::new("Objects");
        for &w in &data.empties {
            self.empty_element(&mut objects, w)?;
        }
        for (lamp, key) in &data.lights {
            self.light_element(&mut objects, *lamp, key)?;
        }
        for camera in &data.cameras {
            self.camera_element(&mut objects, camera.wrapper, &camera.key)?;
        }
        let mut done = HashSet::new();
        for &(w, mesh) in &data.meshes {
            if done.insert(mesh) {
                self.mesh_element(&mut objects, w, mesh)?;
            }
        }
        for w in self.wrappers.exported.clone() {
            if matches!(self.wrappers.list[w].tag, Tag::Dupli { .. }) {
                continue;
            }
            self.model_element(&mut objects, w)?;
            let duplis: Vec<usize> = self
                .wrappers
                .exported
                .iter()
                .copied()
                .filter(|&d| matches!(self.wrappers.list[d].tag, Tag::Dupli { instancer } if instancer == w))
                .collect();
            for dupli in duplis {
                self.model_element(&mut objects, dupli)?;
            }
        }
        for w in self.wrappers.exported.clone() {
            if self.wrappers.list[w].tag == Tag::Object && self.wrappers.ty(w) == Some(ARMATURE) {
                self.armature_elements(&mut objects, w)?;
            }
        }
        self.leaf_bone_elements(&mut objects)?;
        for at in 0..data.materials.len() {
            self.material_element(&mut objects, at)?;
        }
        for at in 0..data.textures.len() {
            self.texture_element(&mut objects, at)?;
        }
        for at in 0..data.videos.len() {
            self.video_element(&mut objects, at)?;
        }
        Ok(objects)
    }

    fn animation_elements(&mut self, objects: &mut Elem, takes: &[Take]) {
        for take in takes {
            let mut stack = Elem::new("AnimationStack");
            stack.add_i64(self.uuids.get(&take.key)).add_str(take.name.as_str().name_class("AnimStack")).add_str("");
            let start = (take.start / self.render.fps * KTIME) as i64;
            let end = (take.end / self.render.fps * KTIME) as i64;
            let mut element = self.templates.element("AnimationStack");
            element.set(P::KTime, "LocalStart", V::I(start));
            element.set(P::KTime, "LocalStop", V::I(end));
            element.set(P::KTime, "ReferenceStart", V::I(start));
            element.set(P::KTime, "ReferenceStop", V::I(end));
            stack.children.push(props::properties(element.finalize()));
            objects.children.push(stack);
            let mut layer = Elem::new("AnimationLayer");
            layer.add_i64(self.uuids.get(&take.layer)).add_str(take.name.as_str().name_class("AnimLayer")).add_str("");
            objects.children.push(layer);
            for (_, nodes) in &take.elements {
                for node in nodes {
                    let mut record = Elem::new("AnimationCurveNode");
                    record.add_i64(self.uuids.get(&node.key)).add_str(node.name.as_str().name_class("AnimCurveNode")).add_str("");
                    let mut element = self.templates.element("AnimationCurveNode");
                    let mut curves = Vec::new();
                    for curve in &node.curves {
                        element.put(P::Number, &curve.item, &V::D(curve.default), true, false);
                        if curve.times.is_empty() {
                            continue;
                        }
                        let mut out = Elem::new("AnimationCurve");
                        out.add_i64(self.uuids.get(&curve.key)).add_str("".name_class("AnimCurve")).add_str("");
                        out.child_f64("Default", curve.default);
                        out.child_i32("KeyVer", 4008);
                        out.child("KeyTime").add_i64_array(&curve.times);
                        let values: Vec<f32> = curve.values.iter().map(|&v| v as f32).collect();
                        out.child("KeyValueFloat").add_f32_array(&values);
                        // Linear interpolation with Blender's fixed key attributes.
                        out.child("KeyAttrFlags").add_i32_array(&[1 << 2 | 1 << 8 | 1 << 13 | 1 << 14]);
                        out.child("KeyAttrDataFloat").add_f32_array(&[0.0, 0.0, 9.419_963e-30, 0.0]);
                        out.child("KeyAttrRefCount").add_i32_array(&[curve.times.len() as i32]);
                        curves.push(out);
                    }
                    record.children.push(props::properties(element.finalize()));
                    objects.children.push(record);
                    objects.children.append(&mut curves);
                }
            }
        }
    }

    fn connections(&mut self) -> Result<Elem> {
        let data = self.data;
        let store = self.store;
        let mut out = Elem::new("Connections");
        let mut link = |kind: &str, source: i64, destination: i64, property: Option<&str>| {
            let record = out.child_str("C", kind);
            record.add_i64(source).add_i64(destination);
            if let Some(property) = property {
                record.add_str(property);
            }
        };
        for w in self.wrappers.exported.clone() {
            if self.wrappers.is_bone(w) {
                continue;
            }
            let parent = self.wrappers.parent(self.engine, w)?;
            let id = self.uuids.get(&self.wrappers.list[w].key);
            let destination = match parent {
                Some(parent)
                    if self.wrappers.has_valid_parent(self.engine, w)? && !data.armature_parents.contains(&(parent, w)) =>
                {
                    self.uuids.get(&self.wrappers.list[parent].key)
                }
                _ => 0,
            };
            link("OO", id, destination, None);
        }
        for &bone in &data.bones {
            let Some(parent) = self.wrappers.parent(self.engine, bone)? else { continue };
            if !self.wrappers.contains(parent) {
                continue;
            }
            let source = self.uuids.get(&self.wrappers.list[bone].key);
            let destination = self.uuids.get(&self.wrappers.list[parent].key);
            link("OO", source, destination, None);
        }
        let mesh_of: HashMap<usize, usize> = data.meshes.iter().copied().collect();
        for &w in &self.wrappers.exported {
            let wrapper = &self.wrappers.list[w];
            let source = if self.wrappers.is_bone(w) {
                format!("Data#{}", wrapper.key)
            } else {
                let object = &self.wrappers.objects[wrapper.object];
                match object.ty {
                    LIGHT => match object.data {
                        Some(lamp) => format!("Light#{}", self.engine.value(lamp)?.id_name()),
                        None => continue,
                    },
                    CAMERA => match object.data {
                        Some(camera) => format!("Camera#{}", self.engine.value(camera)?.id_name()),
                        None => continue,
                    },
                    EMPTY | ARMATURE => format!("Empty#{}", wrapper.key),
                    ty if meshlike(ty) => match mesh_of.get(&w) {
                        Some(&mesh) => store.meshes[mesh].key(),
                        None => continue,
                    },
                    _ => continue,
                }
            };
            let destination = self.uuids.get(&wrapper.key);
            link("OO", self.uuids.get(&source), destination, None);
        }
        for leaf in &data.leaf_bones {
            let node = self.uuids.get(&leaf.node_key);
            link("OO", node, self.uuids.get(&self.wrappers.list[leaf.parent].key), None);
            link("OO", self.uuids.get(&leaf.attr_key), node, None);
        }
        for shapes in &data.shapes {
            let deformer = self.uuids.get(&shapes.key);
            link("OO", deformer, self.uuids.get(&store.meshes[shapes.mesh].key()), None);
            for shape in &shapes.shapes {
                let channel = self.uuids.get(&shape.channel);
                link("OO", channel, deformer, None);
                link("OO", self.uuids.get(&shape.geometry), channel, None);
            }
        }
        for skin in &data.skins {
            for entry in &skin.meshes {
                let deformer = self.uuids.get(&entry.key);
                link("OO", deformer, self.uuids.get(&store.meshes[entry.mesh].key()), None);
                for (bone, key) in &entry.clusters {
                    let cluster = self.uuids.get(key);
                    link("OO", cluster, deformer, None);
                    link("OO", self.uuids.get(&self.wrappers.list[*bone].key), cluster, None);
                }
            }
        }
        for &(material, w) in &data.material_links {
            let name = self.engine.value(data.materials[material].0)?.id_name();
            let source = self.uuids.get(&material_key(name));
            link("OO", source, self.uuids.get(&self.wrappers.list[w].key), None);
        }
        for texture in &data.textures {
            let name = self.engine.value(data.materials[texture.material].0)?.id_name();
            let material = self.uuids.get(&material_key(name));
            link("OP", self.uuids.get(&texture.key), material, Some(texture.fbx));
        }
        for video in &data.videos {
            let id = self.uuids.get(&video_key(self.engine.value(video.image)?.id_name()));
            for &texture in &video.textures {
                link("OO", id, self.uuids.get(&data.textures[texture].key), None);
            }
        }
        Ok(out)
    }

    fn animation_connections(&mut self, out: &mut Elem, takes: &[Take]) {
        let mut link = |kind: &str, source: i64, destination: i64, property: Option<&str>| {
            let record = out.child_str("C", kind);
            record.add_i64(source).add_i64(destination);
            if let Some(property) = property {
                record.add_str(property);
            }
        };
        for take in takes {
            let stack = self.uuids.get(&take.key);
            let layer = self.uuids.get(&take.layer);
            link("OO", layer, stack, None);
            for (element, nodes) in &take.elements {
                let element = self.uuids.get(element);
                for node in nodes {
                    let id = self.uuids.get(&node.key);
                    link("OO", id, layer, None);
                    link("OP", id, element, Some(&node.property));
                    for curve in &node.curves {
                        if !curve.times.is_empty() {
                            link("OP", self.uuids.get(&curve.key), id, Some(&curve.item));
                        }
                    }
                }
            }
        }
    }

    fn take_elements(&self, out: &mut Elem, takes: &[Take]) {
        for take in takes {
            let start = (take.start / self.render.fps * KTIME) as i64;
            let end = (take.end / self.render.fps * KTIME) as i64;
            let record = out.child_str("Take", &take.name);
            record.child_str("FileName", format!("{}.tak", take.name));
            record.child_i64("LocalTime", start).add_i64(end);
            record.child_i64("ReferenceTime", start).add_i64(end);
        }
    }
}

/// `save_single` after the settings: serialize the records in file order.
pub(super) fn write(
    engine: &mut NativeEngine,
    settings: &Settings,
    scene: &SceneInfo,
    context: &[Handle],
    media: &mut Media<'_>,
    warnings: &mut Vec<String>,
    out: impl std::io::Write + std::io::Seek,
) -> Result<()> {
    let extract = ba_core::dom::file_phase("fbx.extract");
    let built = gather(engine, settings, scene, context, warnings)?;
    drop(extract);
    let _encode = ba_core::dom::file_phase("fbx.encode");
    let Built { wrappers, store, data, takes } = built;
    let mut templates = templates(settings, &wrappers, &data, &takes);
    let mut definitions = Elem::new("Definitions");
    definitions.child_i32("Version", 100);
    definitions.child_i32("Count", templates.total_users() as i32);
    templates.generate(&mut definitions);
    let mut animated = HashSet::new();
    for (element, nodes) in takes.iter().flat_map(|t| &t.elements) {
        for node in nodes {
            for property in ["Lcl Translation", "Lcl Rotation", "Lcl Scaling"] {
                if node.property == property {
                    animated.insert((element.clone(), property));
                }
            }
        }
    }
    let mut exporter = Exporter {
        engine,
        settings,
        render: scene,
        wrappers,
        store: &store,
        data: &data,
        templates: &templates,
        uuids: Uuids::default(),
        animated,
        warnings: Vec::new(),
        media,
    };
    let mut roots = exporter.header()?;
    roots.push(definitions);
    let encode = |e: std::io::Error| ShimError::value(e.to_string());
    let mut writer = ufbx_write::tree::Encoder::new(out, 7400).map_err(encode)?;
    writer.roots(roots, false).map_err(encode)?;
    // Keep a batch large enough to compress in parallel without retaining
    // every animation record and its duplicated properties in memory.
    let batches = takes.chunks(1024);
    let mut objects = exporter.objects()?;
    writer.group("Objects", |group| {
        group.append(std::mem::take(&mut objects.children))?;
        for batch in batches.clone() {
            exporter.animation_elements(&mut objects, batch);
            group.append(std::mem::take(&mut objects.children))?;
        }
        Ok(())
    }).map_err(encode)?;
    let mut connections = exporter.connections()?;
    writer.group("Connections", |group| {
        group.append(std::mem::take(&mut connections.children))?;
        for batch in batches.clone() {
            exporter.animation_connections(&mut connections, batch);
            group.append(std::mem::take(&mut connections.children))?;
        }
        Ok(())
    }).map_err(encode)?;
    writer.group("Takes", |group| {
        let mut records = Elem::new("");
        records.child_str("Current", "");
        for batch in batches {
            exporter.take_elements(&mut records, batch);
            group.append(std::mem::take(&mut records.children))?;
        }
        group.append(records.children)
    }).map_err(encode)?;
    warnings.append(&mut exporter.warnings);
    writer.finish().map(|_| ()).map_err(encode)
}
