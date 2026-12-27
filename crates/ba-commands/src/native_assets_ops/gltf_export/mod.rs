//! `export_scene.gltf`: the structure of Blender's `io_scene_gltf2` exporter over
//! the native document. The node tree, mesh primitives, materials and animations
//! follow the Python modules of the same names.

mod anim;
mod doc;
mod image;
mod material;
mod mesh;
mod nodes;
mod tree;

use super::files::Output;
use super::{NativeContext, failed};
use ba_core::dom::{Handle, Kind, NativeEngine};
use ba_protocol::{CommandError, ErrorCode};
use doc::Doc;
use glam::Mat4;
use serde_json::{Map, Value, json};
use std::collections::HashMap;
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Materials {
    Export,
    Placeholder,
    Viewport,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum VertexColor {
    Material,
    Active,
    Name,
    None,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum AnimationMode {
    Actions,
    ActiveActions,
    Broadcast,
    NlaTracks,
    Scene,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Lighting {
    Spec,
    Compat,
    Raw,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum CenterMode {
    WorldOrigin,
    CenterMass,
    ObjectPosition,
    InstanceOffset,
}

/// Every property of the stock operator that changes the written file.
pub(crate) struct Options {
    pub filepath: String,
    pub separate: bool,
    /// The legacy `GLTF_EMBEDDED` format: one text file holding its buffer.
    pub embedded: bool,
    pub copyright: String,
    /// `AUTO`, `JPEG`, `WEBP`, `KTX2` or `NONE`.
    pub image_format: String,
    pub add_compressed_images: bool,
    pub compressed_fallback: bool,
    pub compressed_type: String,
    pub ktx_compression: bool,
    pub ktx_zstd_level: i32,
    pub texture_dir: String,
    pub image_quality: u8,
    pub keep_originals: bool,
    pub texcoords: bool,
    pub normals: bool,
    pub tangents: bool,
    pub gn_mesh: bool,
    pub meshopt: bool,
    pub meshopt_extension: String,
    pub draco: bool,
    pub draco_settings: Map<String, Value>,
    materials: Materials,
    pub unused_images: bool,
    pub unused_textures: bool,
    vertex_color: VertexColor,
    pub vertex_color_name: String,
    pub all_vertex_colors: bool,
    pub color_without_material: bool,
    pub attributes: bool,
    pub loose_edges: bool,
    pub loose_points: bool,
    pub point_clouds: bool,
    pub cameras: bool,
    pub lights: bool,
    lighting: Lighting,
    pub selected: bool,
    pub visible: bool,
    pub renderable: bool,
    pub active_collection: bool,
    pub active_collection_nested: bool,
    pub active_scene: bool,
    pub collection: String,
    center_mode: CenterMode,
    pub center_object: String,
    pub extras: bool,
    pub yup: bool,
    pub apply: bool,
    pub shared_accessors: bool,
    pub animations: bool,
    pub frame_range: bool,
    pub frame_step: i32,
    pub force_sampling: bool,
    pub interpolation_fallback: &'static str,
    pub pointer_animation: bool,
    animation_mode: AnimationMode,
    pub merged_name: String,
    pub def_bones: bool,
    pub flatten_bones: bool,
    pub flatten_objects: bool,
    pub armature_object_remove: bool,
    pub leaf_bone: bool,
    pub optimize: bool,
    pub keep_armature_channels: bool,
    pub keep_object_channels: bool,
    pub negative_slide: bool,
    pub slide_to_zero: bool,
    pub bake_animation: bool,
    /// `ACTION`, `NLA_TRACK` or `NONE`.
    pub merge_animation: &'static str,
    pub single_armature: bool,
    pub reset_pose_bones: bool,
    pub current_frame: bool,
    pub rest_position: bool,
    pub scene_split_object: bool,
    pub skins: bool,
    pub influence_count: usize,
    pub all_influences: bool,
    pub morph: bool,
    pub morph_normal: bool,
    pub morph_tangent: bool,
    pub morph_animation: bool,
    pub reset_shape_keys: bool,
    pub sparse_shape_keys: bool,
    pub omit_sparse_shape_keys: bool,
    pub gpu_instances: bool,
    pub action_filter: bool,
    pub convert_to_pointer: bool,
    pub full_collections: bool,
    pub extra_animations: bool,
    pub gltfpack: bool,
    pub gltfpack_settings: Map<String, Value>,
    pub save_settings: bool,
    /// The keywords as passed, for `will_save_settings`.
    pub passed: Map<String, Value>,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            filepath: String::new(),
            separate: false,
            embedded: false,
            copyright: String::new(),
            image_format: "AUTO".into(),
            add_compressed_images: false,
            compressed_fallback: false,
            compressed_type: "WEBP".into(),
            ktx_compression: false,
            ktx_zstd_level: 1,
            texture_dir: String::new(),
            image_quality: 75,
            keep_originals: false,
            texcoords: true,
            normals: true,
            tangents: false,
            gn_mesh: false,
            meshopt: false,
            meshopt_extension: "EXT_meshopt_compression".into(),
            draco: false,
            draco_settings: Map::new(),
            materials: Materials::Export,
            unused_images: false,
            unused_textures: false,
            vertex_color: VertexColor::Material,
            vertex_color_name: "Color".into(),
            all_vertex_colors: true,
            color_without_material: true,
            attributes: false,
            loose_edges: false,
            loose_points: false,
            point_clouds: true,
            cameras: false,
            lights: false,
            lighting: Lighting::Spec,
            selected: false,
            visible: false,
            renderable: false,
            active_collection: false,
            active_collection_nested: true,
            active_scene: false,
            collection: String::new(),
            center_mode: CenterMode::WorldOrigin,
            center_object: String::new(),
            extras: false,
            yup: true,
            apply: false,
            shared_accessors: false,
            animations: true,
            frame_range: false,
            frame_step: 1,
            force_sampling: true,
            interpolation_fallback: "LINEAR",
            pointer_animation: false,
            animation_mode: AnimationMode::Actions,
            merged_name: "Animation".into(),
            def_bones: false,
            flatten_bones: false,
            flatten_objects: false,
            armature_object_remove: false,
            leaf_bone: false,
            optimize: true,
            keep_armature_channels: true,
            keep_object_channels: false,
            negative_slide: true,
            slide_to_zero: false,
            bake_animation: false,
            merge_animation: "ACTION",
            single_armature: true,
            reset_pose_bones: true,
            current_frame: false,
            rest_position: true,
            scene_split_object: true,
            skins: true,
            influence_count: 4,
            all_influences: false,
            morph: true,
            morph_normal: true,
            morph_tangent: false,
            morph_animation: true,
            reset_shape_keys: true,
            sparse_shape_keys: true,
            omit_sparse_shape_keys: false,
            gpu_instances: false,
            action_filter: false,
            convert_to_pointer: false,
            full_collections: false,
            extra_animations: false,
            gltfpack: false,
            gltfpack_settings: Map::new(),
            save_settings: false,
            passed: Map::new(),
        }
    }
}

const OP: &str = "export_scene.gltf";

fn invalid_option(key: &str, value: &Value) -> CommandError {
    let shown = value
        .as_str()
        .map(str::to_owned)
        .unwrap_or_else(|| value.to_string());
    CommandError::new(
        ErrorCode::ValidationError,
        format!("Operator '{OP}': the option '{key}' value '{shown}' is not supported"),
    )
    .with_details(json!({"op": OP, "unsupported": key, "value": value}))
}

impl Options {
    /// The operator's keywords, with the dependencies `execute` applies between them.
    pub(crate) fn parse(
        kwargs: &Map<String, Value>,
        allow_embedded: bool,
    ) -> Result<Self, CommandError> {
        let mut o = Self::default();
        o.passed = kwargs.clone();
        for (key, value) in kwargs {
            let bad = || invalid_option(key, value);
            let flag = || value.as_bool().ok_or_else(bad);
            let text = || value.as_str().ok_or_else(bad);
            let int = |min: i64, max: i64| {
                value
                    .as_i64()
                    .filter(|v| (min..=max).contains(v))
                    .ok_or_else(bad)
            };
            let item = |items: &[&'static str]| {
                let given = value.as_str().ok_or_else(bad)?;
                items.iter().copied().find(|i| *i == given).ok_or_else(bad)
            };
            match key.as_str() {
                "filepath" => o.filepath = text()?.to_owned(),
                "export_format" => match item(&["GLB", "GLTF_SEPARATE", "GLTF_EMBEDDED"])? {
                    "GLB" => (o.separate, o.embedded) = (false, false),
                    "GLTF_SEPARATE" => (o.separate, o.embedded) = (true, false),
                    _ if allow_embedded => (o.separate, o.embedded) = (false, true),
                    _ => return Err(bad()),
                },
                "export_copyright" => o.copyright = text()?.to_owned(),
                "export_image_format" => {
                    o.image_format = item(&["AUTO", "JPEG", "WEBP", "KTX2", "NONE"])?.into()
                }
                "export_image_add_compressed_images" => o.add_compressed_images = flag()?,
                "export_compressed_images_fallback" => o.compressed_fallback = flag()?,
                "export_compressed_images_type" => o.compressed_type = item(&["WEBP", "KTX2"])?.into(),
                "export_use_ktx_compression" => o.ktx_compression = flag()?,
                "export_ktx_zstd_level" => o.ktx_zstd_level = int(1, 22)? as i32,
                "export_texture_dir" => o.texture_dir = text()?.to_owned(),
                "export_jpeg_quality" => {
                    int(0, 100)?;
                }
                "export_image_quality" => o.image_quality = int(0, 100)? as u8,
                "export_keep_originals" => o.keep_originals = flag()?,
                "export_texcoords" => o.texcoords = flag()?,
                "export_normals" => o.normals = flag()?,
                "export_tangents" => o.tangents = flag()?,
                "export_gn_mesh" => o.gn_mesh = flag()?,
                "export_meshopt_compression_enable" => o.meshopt = flag()?,
                "export_meshopt_extension" => {
                    o.meshopt_extension =
                        item(&["EXT_meshopt_compression", "KHR_meshopt_compression"])?.into()
                }
                "export_draco_mesh_compression_enable" => o.draco = flag()?,
                "export_draco_mesh_compression_level"
                | "export_draco_position_quantization"
                | "export_draco_normal_quantization"
                | "export_draco_texcoord_quantization"
                | "export_draco_color_quantization"
                | "export_draco_generic_quantization" => {
                    int(0, 30)?;
                    o.draco_settings.insert(key.clone(), value.clone());
                }
                "export_materials" => {
                    o.materials = match item(&["EXPORT", "PLACEHOLDER", "VIEWPORT", "NONE"])? {
                        "EXPORT" => Materials::Export,
                        "PLACEHOLDER" => Materials::Placeholder,
                        "VIEWPORT" => Materials::Viewport,
                        _ => Materials::None,
                    }
                }
                "export_unused_images" => o.unused_images = flag()?,
                "export_unused_textures" => o.unused_textures = flag()?,
                "export_vertex_color" => {
                    o.vertex_color = match item(&["MATERIAL", "ACTIVE", "NAME", "NONE"])? {
                        "MATERIAL" => VertexColor::Material,
                        "ACTIVE" => VertexColor::Active,
                        "NAME" => VertexColor::Name,
                        _ => VertexColor::None,
                    }
                }
                "export_vertex_color_name" => o.vertex_color_name = text()?.to_owned(),
                "export_all_vertex_colors" => o.all_vertex_colors = flag()?,
                "export_active_vertex_color_when_no_material" => o.color_without_material = flag()?,
                "export_attributes" => o.attributes = flag()?,
                "use_mesh_edges" => o.loose_edges = flag()?,
                "use_mesh_vertices" => o.loose_points = flag()?,
                "export_pointclouds" => o.point_clouds = flag()?,
                "export_cameras" => o.cameras = flag()?,
                "export_lights" => o.lights = flag()?,
                "export_import_convert_lighting_mode" => {
                    o.lighting = match item(&["SPEC", "COMPAT", "RAW"])? {
                        "SPEC" => Lighting::Spec,
                        "COMPAT" => Lighting::Compat,
                        _ => Lighting::Raw,
                    }
                }
                "use_selection" => o.selected = flag()?,
                "use_visible" => o.visible = flag()?,
                "use_renderable" => o.renderable = flag()?,
                "use_active_collection" => o.active_collection = flag()?,
                "use_active_collection_with_nested" => o.active_collection_nested = flag()?,
                "use_active_scene" => o.active_scene = flag()?,
                "collection" => o.collection = text()?.to_owned(),
                "collection_center_mode" => {
                    o.center_mode = match item(&[
                        "WORLD_ORIGIN",
                        "CENTER_MASS",
                        "OBJECT_POSITION",
                        "INSTANCE_OFFSET",
                    ])? {
                        "WORLD_ORIGIN" => CenterMode::WorldOrigin,
                        "CENTER_MASS" => CenterMode::CenterMass,
                        "OBJECT_POSITION" => CenterMode::ObjectPosition,
                        _ => CenterMode::InstanceOffset,
                    }
                }
                "collection_center_object" => o.center_object = text()?.to_owned(),
                "export_extras" => o.extras = flag()?,
                "export_yup" => o.yup = flag()?,
                "export_apply" => o.apply = flag()?,
                "export_shared_accessors" => o.shared_accessors = flag()?,
                "export_animations" => o.animations = flag()?,
                "export_frame_range" => o.frame_range = flag()?,
                "export_frame_step" => o.frame_step = int(1, 120)? as i32,
                "export_force_sampling" => o.force_sampling = flag()?,
                "export_sampling_interpolation_fallback" => {
                    o.interpolation_fallback = item(&["LINEAR", "STEP"])?
                }
                "export_pointer_animation" => o.pointer_animation = flag()?,
                "export_convert_animation_pointer" => o.convert_to_pointer = flag()?,
                "export_animation_mode" => {
                    o.animation_mode = match item(&[
                        "ACTIONS",
                        "ACTIVE_ACTIONS",
                        "BROADCAST",
                        "NLA_TRACKS",
                        "SCENE",
                    ])? {
                        "ACTIONS" => AnimationMode::Actions,
                        "ACTIVE_ACTIONS" => AnimationMode::ActiveActions,
                        "BROADCAST" => AnimationMode::Broadcast,
                        "NLA_TRACKS" => AnimationMode::NlaTracks,
                        _ => AnimationMode::Scene,
                    }
                }
                "export_nla_strips_merged_animation_name" => o.merged_name = text()?.to_owned(),
                "export_def_bones" => o.def_bones = flag()?,
                "export_hierarchy_flatten_bones" => o.flatten_bones = flag()?,
                "export_hierarchy_flatten_objs" => o.flatten_objects = flag()?,
                "export_armature_object_remove" => o.armature_object_remove = flag()?,
                "export_leaf_bone" => o.leaf_bone = flag()?,
                "export_optimize_animation_size" => o.optimize = flag()?,
                "export_optimize_animation_keep_anim_armature" => o.keep_armature_channels = flag()?,
                "export_optimize_animation_keep_anim_object" => o.keep_object_channels = flag()?,
                "export_negative_frame" => o.negative_slide = item(&["SLIDE", "CROP"])? == "SLIDE",
                "export_anim_slide_to_zero" => o.slide_to_zero = flag()?,
                "export_bake_animation" => o.bake_animation = flag()?,
                "export_merge_animation" => {
                    o.merge_animation = item(&["ACTION", "NLA_TRACK", "NONE"])?
                }
                "export_anim_single_armature" => o.single_armature = flag()?,
                "export_reset_pose_bones" => o.reset_pose_bones = flag()?,
                "export_current_frame" => o.current_frame = flag()?,
                "export_rest_position_armature" => o.rest_position = flag()?,
                "export_anim_scene_split_object" => o.scene_split_object = flag()?,
                "export_skins" => o.skins = flag()?,
                "export_influence_nb" => o.influence_count = int(1, i64::from(i32::MAX))? as usize,
                "export_all_influences" => o.all_influences = flag()?,
                "export_morph" => o.morph = flag()?,
                "export_morph_normal" => o.morph_normal = flag()?,
                "export_morph_tangent" => o.morph_tangent = flag()?,
                "export_morph_animation" => o.morph_animation = flag()?,
                "export_morph_reset_sk_data" => o.reset_shape_keys = flag()?,
                "export_try_sparse_sk" => o.sparse_shape_keys = flag()?,
                "export_try_omit_sparse_sk" => o.omit_sparse_shape_keys = flag()?,
                "export_gpu_instances" => o.gpu_instances = flag()?,
                "export_action_filter" => o.action_filter = flag()?,
                "export_hierarchy_full_collections" => o.full_collections = flag()?,
                "export_extra_animations" => o.extra_animations = flag()?,
                "export_use_gltfpack" => o.gltfpack = flag()?,
                "export_gltfpack_tc" | "export_gltfpack_tq" | "export_gltfpack_si"
                | "export_gltfpack_sa" | "export_gltfpack_slb" | "export_gltfpack_vp"
                | "export_gltfpack_vt" | "export_gltfpack_vn" | "export_gltfpack_vc"
                | "export_gltfpack_vpi" | "export_gltfpack_noq" | "export_gltfpack_kn" => {
                    o.gltfpack_settings.insert(key.clone(), value.clone());
                }
                "will_save_settings" => o.save_settings = flag()?,
                // Read by the file browser and the logger only.
                // Hiding objects while exporting does not change what is written.
                "check_existing" | "filter_glob" | "ui_tab" | "gltf_export_id"
                | "export_loglevel" | "export_nla_strips" | "export_original_specular"
                | "export_optimize_disable_viewport" => {}
                _ => {
                    return Err(CommandError::new(
                        ErrorCode::ValidationError,
                        format!("Operator '{OP}': the keyword '{key}' is not recognized"),
                    )
                    .with_details(json!({"op": OP, "unsupported": key})));
                }
            }
        }
        o.tangents &= o.normals;
        if o.vertex_color == VertexColor::None {
            o.all_vertex_colors = false;
            o.color_without_material = false;
        }
        if o.materials != Materials::Export {
            o.unused_images = false;
            o.unused_textures = false;
        }
        if o.animations {
            if o.animation_mode == AnimationMode::NlaTracks {
                o.force_sampling = true;
            }
            if o.animation_mode != AnimationMode::Scene {
                o.scene_split_object = false;
            }
            if !o.pointer_animation {
                o.convert_to_pointer = false;
            }
            if o.animation_mode != AnimationMode::Actions {
                o.merge_animation = "NLA_TRACK";
                o.single_armature = false;
            }
        } else {
            o.pointer_animation = false;
            o.convert_to_pointer = false;
            o.frame_range = false;
            o.force_sampling = false;
            o.bake_animation = false;
            o.optimize = false;
            o.keep_armature_channels = false;
            o.keep_object_channels = false;
            o.single_armature = false;
            o.reset_pose_bones = false;
            o.reset_shape_keys = false;
            o.extra_animations = false;
        }
        if !o.skins {
            o.all_influences = false;
            o.def_bones = false;
        }
        if !o.force_sampling {
            o.def_bones = false;
            o.bake_animation = false;
        }
        if !o.morph {
            o.morph_normal = false;
            o.morph_tangent = false;
            o.morph_animation = false;
        }
        if !o.sparse_shape_keys {
            o.omit_sparse_shape_keys = false;
        }
        Ok(o)
    }

    pub(super) fn materials(&self) -> Materials {
        self.materials
    }
    pub(super) fn vertex_color(&self) -> VertexColor {
        self.vertex_color
    }
    pub(super) fn animation_mode(&self) -> AnimationMode {
        self.animation_mode
    }
    pub(super) fn lighting(&self) -> Lighting {
        self.lighting
    }
    pub(super) fn center_mode(&self) -> CenterMode {
        self.center_mode
    }
}

/// The state one export shares between its modules.
pub(super) struct Exporter<'a> {
    pub engine: &'a mut NativeEngine,
    pub files: &'a dyn super::files::FileHost,
    pub o: &'a Options,
    doc: Doc,
    pub warnings: Vec<String>,
    /// The glTF file's directory.
    pub directory: PathBuf,
    tree: tree::Tree,
    materials: material::Cache,
    meshes: HashMap<mesh::Key, Option<usize>>,
    images: image::Cache,
    udim_tile: Option<u32>,
    /// Names of the morph targets of each written mesh.
    pub mesh_shape_keys: HashMap<usize, Vec<String>>,
    /// Written cameras and lights with their datablocks.
    pub cameras: Vec<(usize, Handle)>,
    pub light_data: Vec<(usize, Handle)>,
    instances: Option<std::rc::Rc<ba_scene_graph::Scene>>,
}

impl Exporter<'_> {
    pub(super) fn warn(&mut self, message: impl Into<String>) {
        let message = message.into();
        if !self.warnings.contains(&message) {
            self.warnings.push(message);
        }
    }

    /// The world matrix an object has at the current frame. An object disabled in
    /// viewports is never evaluated, so Blender reads identity for it.
    pub(super) fn world(&self, object: Handle) -> Result<Mat4, CommandError> {
        if self
            .engine
            .get_json(object, "hide_viewport")
            .is_ok_and(|v| v.as_bool() == Some(true))
        {
            return Ok(Mat4::IDENTITY);
        }
        Ok(Mat4::from_cols_array(&self.engine.object_world_matrix(object)?))
    }

    pub(super) fn extras(&self, handle: Handle) -> Option<Value> {
        self.o
            .extras
            .then(|| super::export::collect_extras(self.engine, handle))
            .flatten()
    }

    pub(super) fn id_name(&self, handle: Handle) -> String {
        self.engine
            .value(handle)
            .map(|v| v.id_name().to_owned())
            .unwrap_or_default()
    }

    /// The evaluated scene at the current frame, for generated instances.
    pub(super) fn instance_scene(
        &mut self,
    ) -> Result<std::rc::Rc<ba_scene_graph::Scene>, CommandError> {
        if let Some(scene) = &self.instances {
            return Ok(scene.clone());
        }
        let snapshot = self.engine.snapshot();
        let scene = std::rc::Rc::new(
            ba_core::scene::rebuild(&snapshot)
                .map_err(|e| failed(format!("glTF export instances: {e}")))?,
        );
        self.instances = Some(scene.clone());
        Ok(scene)
    }

    /// `KHR_materials_variants_ui` of the add-on preferences.
    pub(super) fn variants_enabled(&self) -> Result<bool, CommandError> {
        Ok(self
            .engine
            .user_addon_bool("io_scene_gltf2", "KHR_materials_variants_ui")?
            .unwrap_or(false))
    }
}

pub(crate) struct Report {
    pub bytes: u64,
    pub objects: Vec<String>,
    pub warnings: Vec<String>,
}

/// Write the file. The document is left as it was found.
pub(crate) fn export(ctx: &mut NativeContext<'_>, o: &Options) -> Result<Report, CommandError> {
    let given = Path::new(&o.filepath);
    super::export::dangling(ctx, given)?;
    let path = ctx.files.destination(given)?;
    ctx.engine.depsgraph_update()?;
    let checkpoint = ctx.engine.checkpoint();
    let built = build(ctx.engine, &*ctx.files, o, &path);
    ctx.engine.restore(&checkpoint)?;
    let (doc, objects, mut warnings) = built?;
    let bytes = write(ctx, o, &path, doc, &mut warnings)?;
    if o.save_settings {
        let scene = ctx.engine.active_scene()?;
        let mut settings = o.passed.clone();
        settings.remove("filepath");
        ctx.engine
            .idprop_set(scene, "glTF2ExportSettings", Value::Object(settings))?;
    }
    Ok(Report {
        bytes,
        objects,
        warnings,
    })
}

fn build(
    engine: &mut NativeEngine,
    files: &dyn super::files::FileHost,
    o: &Options,
    path: &Path,
) -> Result<(Doc, Vec<String>, Vec<String>), CommandError> {
    let _extract = ba_core::dom::file_phase("gltf.extract");
    let original = engine.active_scene()?;
    let mut warnings = Vec::new();
    super::scene::append_warnings(&mut warnings, engine.warnings());
    // Applied geometry of a skinned mesh is written before its armature deforms it.
    if o.apply && o.skins {
        for object in engine.items(Kind::Object) {
            let armatures: Vec<Handle> = engine
                .collection_items(object, "modifiers")?
                .into_iter()
                .filter(|&m| {
                    engine
                        .get_json(m, "type")
                        .is_ok_and(|t| t.as_str() == Some("ARMATURE"))
                })
                .collect();
            for modifier in armatures {
                engine.set_json(modifier, "show_viewport", json!(false))?;
            }
        }
        engine.depsgraph_update()?;
    }
    if !o.current_frame {
        engine.frame_set(0)?;
    }
    let scenes = if !o.collection.is_empty() || o.active_scene {
        vec![original]
    } else {
        engine.items(Kind::Scene)
    };
    let mut x = Exporter {
        engine,
        files,
        o,
        doc: Doc::default(),
        warnings,
        directory: path.parent().unwrap_or(Path::new(".")).to_owned(),
        tree: tree::Tree::default(),
        materials: material::Cache::default(),
        meshes: HashMap::new(),
        images: image::Cache::default(),
        udim_tile: None,
        mesh_shape_keys: HashMap::new(),
        cameras: Vec::new(),
        light_data: Vec::new(),
        instances: None,
    };
    let mut scene_nodes = Vec::new();
    let mut active = None;
    let mut written = Vec::new();
    let mut animated = std::collections::HashSet::new();
    for scene in scenes {
        if x.engine.active_scene()? != scene {
            x.engine.activate_scene(scene)?;
            if !o.current_frame {
                x.engine.frame_set(0)?;
            }
        }
        if scene == original {
            active = Some(scene_nodes.len());
        }
        x.meshes.clear();
        x.instances = None;
        scene_nodes.push(nodes::gather_scene(&mut x, scene)?);
        written.extend(
            x.tree
                .objects()
                .into_iter()
                .filter(|&v| {
                    let n = &x.tree.nodes[v];
                    n.node.is_some() && n.object.is_some() && n.instance.is_none()
                })
                .map(|v| x.tree.name(v)),
        );
        if o.animations {
            anim::gather(&mut x, scene, &mut animated)?;
        }
    }
    if o.unused_images {
        image::unused(&mut x)?;
    }
    image::finish(&mut x)?;
    material::prune(&mut x, &animated);
    if o.gpu_instances {
        nodes::gpu_instancing(&mut x, &mut scene_nodes);
    }
    let scenes: Vec<Value> = scene_nodes
        .into_iter()
        .map(|scene| {
            let mut map = Map::new();
            map.insert("name".into(), json!(scene.name));
            if !scene.nodes.is_empty() {
                map.insert("nodes".into(), json!(scene.nodes));
            }
            if let Some(extras) = scene.extras {
                map.insert("extras".into(), extras);
            }
            Value::Object(map)
        })
        .collect();
    x.doc.scenes = scenes;
    x.doc.active_scene = active;
    Ok((x.doc, written, x.warnings))
}

fn write(
    ctx: &mut NativeContext<'_>,
    o: &Options,
    path: &Path,
    doc: Doc,
    warnings: &mut Vec<String>,
) -> Result<u64, CommandError> {
    let encode = ba_core::dom::file_phase("gltf.encode");
    let (mut root, mut bin, images) = doc.finish(&o.copyright);
    if o.draco && !bin.is_empty() {
        super::draco::compress(&mut root, &mut bin, &Value::Object(o.draco_settings.clone()))
            .map_err(|e| failed(format!("glTF draco compression failed: {e}")))?;
    }
    if o.meshopt && !bin.is_empty() {
        super::meshopt::compress_as(&mut root, &mut bin, &o.meshopt_extension)
            .map_err(|e| failed(format!("glTF meshopt compression failed: {e}")))?;
    }
    bin.resize(bin.len().next_multiple_of(4), 0);
    let io = |e: serde_json::Error| failed(format!("Could not write the exported glTF: {e}"));
    let mut outputs = Vec::new();
    let bytes;
    if o.separate {
        let directory = path.parent().unwrap_or(Path::new("."));
        for image in images {
            let target = directory.join(&image.file);
            super::export::dangling(ctx, &target)?;
            let target = ctx.files.destination(&target)?;
            if target == path || outputs.iter().any(|out: &Output| out.path == target) {
                return Err(failed(format!(
                    "'{}' names another output of this export",
                    image.file.display()
                )));
            }
            outputs.push(Output::bytes(target, image.data));
        }
        if !bin.is_empty() {
            let (bin_path, name) = super::export::sidecar(ctx, path, "bin")?;
            root["buffers"][0]["uri"] = json!(doc::uri(&name));
            outputs.push(Output::bytes(bin_path, bin));
        }
        let mut text = serde_json::to_vec_pretty(&root).map_err(io)?;
        text.push(b'\n');
        bytes = text.len() as u64;
        outputs.push(Output::bytes(path.to_owned(), text));
    } else if o.embedded {
        if !bin.is_empty() {
            use base64::Engine as _;
            let data = base64::engine::general_purpose::STANDARD.encode(&bin);
            root["buffers"][0]["uri"] =
                json!(format!("data:application/octet-stream;base64,{data}"));
        }
        let mut text = serde_json::to_vec_pretty(&root).map_err(io)?;
        text.push(b'\n');
        bytes = text.len() as u64;
        outputs.push(Output::bytes(path.to_owned(), text));
    } else {
        let mut text = serde_json::to_vec(&root).map_err(io)?;
        text.resize(text.len().next_multiple_of(4), b' ');
        let total = 12
            + 8
            + text.len()
            + if bin.is_empty() { 0 } else { 8 + bin.len() };
        let total = u32::try_from(total)
            .map_err(|_| failed("GLB export: the file would exceed 4 GiB"))?;
        let (output, len, ()) = super::export::stage_encoded(path, |out| {
            use std::io::Write as _;
            out.write_all(b"glTF")?;
            out.write_all(&2u32.to_le_bytes())?;
            out.write_all(&total.to_le_bytes())?;
            out.write_all(&(text.len() as u32).to_le_bytes())?;
            out.write_all(b"JSON")?;
            out.write_all(&text)?;
            if !bin.is_empty() {
                out.write_all(&(bin.len() as u32).to_le_bytes())?;
                out.write_all(b"BIN\0")?;
                out.write_all(&bin)?;
            }
            Ok(())
        })?;
        bytes = len;
        outputs.push(output);
    }
    drop(encode);
    let publish = ba_core::dom::file_phase("gltf.publish");
    ctx.files.publish(outputs)?;
    drop(publish);
    if o.gltfpack {
        gltfpack(ctx, o, path, warnings)?;
    }
    Ok(bytes)
}

/// `__postprocess_with_gltfpack`: run the program named by the add-on preference
/// into a `gltfpacked` folder beside the file.
fn gltfpack(
    ctx: &mut NativeContext<'_>,
    o: &Options,
    path: &Path,
    warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    let program = ctx
        .engine
        .user_addon_string("io_scene_gltf2", "gltfpack_path_ui")
        .map_err(CommandError::from)?
        .filter(|p| !p.is_empty())
        .ok_or_else(|| {
            CommandError::new(
                ErrorCode::ValidationError,
                format!(
                    "Operator '{OP}': export_use_gltfpack is not supported until the add-on preference gltfpack_path_ui names the gltfpack program; '{}' was written unpacked",
                    path.display()
                ),
            )
        })?;
    let packed = path
        .parent()
        .unwrap_or(Path::new("."))
        .join("gltfpacked")
        .join(path.file_name().unwrap_or_default());
    let packed = ctx.files.destination(&packed)?;
    if let Some(parent) = packed.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| failed(format!("Cannot create '{}': {e}", parent.display())))?;
    }
    let s = &o.gltfpack_settings;
    let flag = |key: &str, default: bool| s.get(key).and_then(Value::as_bool).unwrap_or(default);
    let number = |key: &str, default: i64| s.get(key).and_then(Value::as_i64).unwrap_or(default);
    let mut args: Vec<String> = Vec::new();
    if flag("export_gltfpack_tc", true) {
        args.push("-tc".into());
        let quality = number("export_gltfpack_tq", 8);
        if quality != 0 {
            args.extend(["-tq".into(), quality.to_string()]);
        }
    }
    let ratio = s.get("export_gltfpack_si").and_then(Value::as_f64).unwrap_or(1.0);
    if ratio != 1.0 {
        args.extend(["-si".into(), ratio.to_string()]);
    }
    for (key, default, switch) in [
        ("export_gltfpack_sa", false, "-sa"),
        ("export_gltfpack_slb", false, "-slb"),
        ("export_gltfpack_noq", true, "-noq"),
    ] {
        if flag(key, default) {
            args.push(switch.into());
        }
    }
    if flag("export_gltfpack_kn", false) {
        args.push("-kn".into());
    } else {
        for (key, default, switch) in [
            ("export_gltfpack_vp", 14, "-vp"),
            ("export_gltfpack_vt", 12, "-vt"),
            ("export_gltfpack_vn", 8, "-vn"),
            ("export_gltfpack_vc", 8, "-vc"),
        ] {
            args.extend([switch.into(), number(key, default).to_string()]);
        }
        args.push(
            match s.get("export_gltfpack_vpi").and_then(Value::as_str) {
                Some("Normalized") => "-vpn",
                Some("Floating-point") => "-vpf",
                _ => "-vpi",
            }
            .into(),
        );
    }
    let status = std::process::Command::new(&program)
        .args(&args)
        .arg("-i")
        .arg(path)
        .arg("-o")
        .arg(&packed)
        .status()
        .map_err(|e| failed(format!("Cannot run gltfpack '{program}': {e}")))?;
    if !status.success() {
        warnings.push("Calling gltfpack was not successful".into());
    }
    Ok(())
}
