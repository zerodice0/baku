//! FBX binary export as Blender's `io_scene_fbx` add-on writes it: the
//! operator's options, the objects each file holds and the batch modes.

mod anim;
mod document;
mod elements;
mod material;
mod math;
mod mesh;
mod props;
mod scene;

use crate::native_assets_ops::files::{FileHost, Output, Payload, normalized, stage_beside};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use ba_protocol::{CommandError, ErrorCode};
use document::{Media, PathMode, SceneInfo, clean_name};
use glam::Mat4;
use serde_json::Value;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};

#[derive(Clone, Copy, PartialEq)]
enum Smoothing {
    Off,
    Face,
    Edge,
    Group,
}

#[derive(Clone, Copy, PartialEq)]
enum ColorsType {
    None,
    Srgb,
    Linear,
}

#[derive(Clone, Copy)]
enum ArmatureNode {
    Null,
    Root,
    LimbNode,
}

#[derive(Clone, Copy, PartialEq)]
enum Batch {
    Off,
    Scene,
    Collection,
    SceneCollection,
    ActiveSceneCollection,
}

#[derive(Clone, Copy)]
struct Types {
    empty: bool,
    camera: bool,
    light: bool,
    armature: bool,
    mesh: bool,
    other: bool,
}

/// FBX joins a record's name and class with `\0\x01`.
trait NameClass {
    fn name_class(&self, class: &str) -> Vec<u8>;
}

impl NameClass for str {
    fn name_class(&self, class: &str) -> Vec<u8> {
        [self.as_bytes(), b"\x00\x01", class.as_bytes()].concat()
    }
}

/// The settings of one file, with the unit and axis conversion applied.
struct Settings {
    global_matrix: Mat4,
    global_matrix_inv: Mat4,
    unit_scale: f64,
    global_scale: f64,
    axis_up: String,
    axis_forward: String,
    bake_space_transform: bool,
    types: Types,
    use_mesh_modifiers: bool,
    smooth: Smoothing,
    colors: ColorsType,
    prioritize_active_color: bool,
    use_subsurf: bool,
    use_mesh_edges: bool,
    use_tspace: bool,
    use_triangles: bool,
    use_custom_props: bool,
    add_leaf_bones: bool,
    bone_correction: Option<(Mat4, Mat4)>,
    use_armature_deform_only: bool,
    armature_node: ArmatureNode,
    bake_anim: bool,
    bake_all_bones: bool,
    bake_nla: bool,
    bake_all_actions: bool,
    bake_force_startend: bool,
    bake_step: f64,
    bake_simplify: f64,
    embed_textures: bool,
}

/// `ExportFBX`'s properties with its defaults.
pub(crate) struct Options {
    use_selection: bool,
    use_visible: bool,
    use_active_collection: bool,
    collection: String,
    global_scale: f64,
    apply_unit_scale: bool,
    apply_scale_options: String,
    use_space_transform: bool,
    bake_space_transform: bool,
    types: Types,
    use_mesh_modifiers: bool,
    smooth: Smoothing,
    colors: ColorsType,
    prioritize_active_color: bool,
    use_subsurf: bool,
    use_mesh_edges: bool,
    use_tspace: bool,
    use_triangles: bool,
    use_custom_props: bool,
    add_leaf_bones: bool,
    primary_bone_axis: String,
    secondary_bone_axis: String,
    use_armature_deform_only: bool,
    armature_node: ArmatureNode,
    bake_anim: bool,
    bake_all_bones: bool,
    bake_nla: bool,
    bake_all_actions: bool,
    bake_force_startend: bool,
    bake_step: f64,
    bake_simplify: f64,
    path_mode: PathMode,
    embed_textures: bool,
    batch: Batch,
    use_batch_own_dir: bool,
    axis_forward: String,
    axis_up: String,
}

impl Default for Options {
    fn default() -> Self {
        Self {
            use_selection: false,
            use_visible: false,
            use_active_collection: false,
            collection: String::new(),
            global_scale: 1.0,
            apply_unit_scale: true,
            apply_scale_options: "FBX_SCALE_NONE".to_owned(),
            use_space_transform: true,
            bake_space_transform: false,
            types: Types { empty: true, camera: true, light: true, armature: true, mesh: true, other: true },
            use_mesh_modifiers: true,
            smooth: Smoothing::Off,
            colors: ColorsType::Srgb,
            prioritize_active_color: false,
            use_subsurf: false,
            use_mesh_edges: false,
            use_tspace: false,
            use_triangles: false,
            use_custom_props: false,
            add_leaf_bones: true,
            primary_bone_axis: "Y".to_owned(),
            secondary_bone_axis: "X".to_owned(),
            use_armature_deform_only: false,
            armature_node: ArmatureNode::Null,
            bake_anim: true,
            bake_all_bones: true,
            bake_nla: true,
            bake_all_actions: true,
            bake_force_startend: true,
            bake_step: 1.0,
            bake_simplify: 1.0,
            path_mode: PathMode::Auto,
            embed_textures: false,
            batch: Batch::Off,
            use_batch_own_dir: true,
            axis_forward: "-Z".to_owned(),
            axis_up: "Y".to_owned(),
        }
    }
}

const AXES: [&str; 6] = ["X", "Y", "Z", "-X", "-Y", "-Z"];

fn flag(value: &Value) -> Result<bool, String> {
    value.as_bool().or_else(|| value.as_i64().filter(|v| (0..=1).contains(v)).map(|v| v == 1)).ok_or_else(|| "expected a boolean".to_owned())
}

fn number(value: &Value, min: f64, max: f64) -> Result<f64, String> {
    let number = value.as_f64().ok_or_else(|| "expected a number".to_owned())?;
    // RNA clamps a float property to its range.
    Ok(number.clamp(min, max))
}

fn choice<'v>(value: &'v Value, items: &[&str]) -> Result<&'v str, String> {
    value
        .as_str()
        .filter(|text| items.contains(text))
        .ok_or_else(|| format!("expected one of {}", items.join(", ")))
}

impl Options {
    /// Set one operator keyword; `None` for a keyword the operator has not.
    pub(crate) fn set(&mut self, key: &str, value: &Value) -> Option<Result<(), String>> {
        let mut apply = || -> Result<bool, String> {
            match key {
                // Only the file selector's state.
                "check_existing" | "filter_glob" | "ui_tab" => {}
                "use_selection" => self.use_selection = flag(value)?,
                "use_visible" => self.use_visible = flag(value)?,
                "use_active_collection" => self.use_active_collection = flag(value)?,
                "collection" => {
                    self.collection = value.as_str().ok_or_else(|| "expected a string".to_owned())?.to_owned();
                }
                "global_scale" => self.global_scale = number(value, 0.001, 1000.0)?,
                "apply_unit_scale" => self.apply_unit_scale = flag(value)?,
                "apply_scale_options" => {
                    let items = ["FBX_SCALE_NONE", "FBX_SCALE_UNITS", "FBX_SCALE_CUSTOM", "FBX_SCALE_ALL"];
                    self.apply_scale_options = choice(value, &items)?.to_owned();
                }
                "use_space_transform" => self.use_space_transform = flag(value)?,
                "bake_space_transform" => self.bake_space_transform = flag(value)?,
                "object_types" => {
                    let items = ["EMPTY", "CAMERA", "LIGHT", "ARMATURE", "MESH", "OTHER"];
                    let list = value.as_array().ok_or_else(|| "expected a set".to_owned())?;
                    let mut types =
                        Types { empty: false, camera: false, light: false, armature: false, mesh: false, other: false };
                    for item in list {
                        match choice(item, &items)? {
                            "EMPTY" => types.empty = true,
                            "CAMERA" => types.camera = true,
                            "LIGHT" => types.light = true,
                            "ARMATURE" => types.armature = true,
                            "MESH" => types.mesh = true,
                            _ => types.other = true,
                        }
                    }
                    self.types = types;
                }
                "use_mesh_modifiers" => self.use_mesh_modifiers = flag(value)?,
                // The add-on evaluates the viewport depsgraph whatever this says.
                "use_mesh_modifiers_render" => {
                    flag(value)?;
                }
                "mesh_smooth_type" => {
                    self.smooth = match choice(value, &["OFF", "FACE", "EDGE", "SMOOTH_GROUP"])? {
                        "OFF" => Smoothing::Off,
                        "FACE" => Smoothing::Face,
                        "EDGE" => Smoothing::Edge,
                        _ => Smoothing::Group,
                    };
                }
                "colors_type" => {
                    self.colors = match choice(value, &["NONE", "SRGB", "LINEAR"])? {
                        "NONE" => ColorsType::None,
                        "SRGB" => ColorsType::Srgb,
                        _ => ColorsType::Linear,
                    };
                }
                "prioritize_active_color" => self.prioritize_active_color = flag(value)?,
                "use_subsurf" => self.use_subsurf = flag(value)?,
                "use_mesh_edges" => self.use_mesh_edges = flag(value)?,
                "use_tspace" => self.use_tspace = flag(value)?,
                "use_triangles" => self.use_triangles = flag(value)?,
                "use_custom_props" => self.use_custom_props = flag(value)?,
                "add_leaf_bones" => self.add_leaf_bones = flag(value)?,
                "primary_bone_axis" => self.primary_bone_axis = choice(value, &AXES)?.to_owned(),
                "secondary_bone_axis" => self.secondary_bone_axis = choice(value, &AXES)?.to_owned(),
                "use_armature_deform_only" => self.use_armature_deform_only = flag(value)?,
                "armature_nodetype" => {
                    self.armature_node = match choice(value, &["NULL", "ROOT", "LIMBNODE"])? {
                        "NULL" => ArmatureNode::Null,
                        "ROOT" => ArmatureNode::Root,
                        _ => ArmatureNode::LimbNode,
                    };
                }
                "bake_anim" | "use_anim" => self.bake_anim = flag(value)?,
                "bake_anim_use_all_bones" => self.bake_all_bones = flag(value)?,
                "bake_anim_use_nla_strips" => self.bake_nla = flag(value)?,
                "bake_anim_use_all_actions" => self.bake_all_actions = flag(value)?,
                "bake_anim_force_startend_keying" => self.bake_force_startend = flag(value)?,
                "bake_anim_step" => self.bake_step = number(value, 0.01, 100.0)?,
                "bake_anim_simplify_factor" => self.bake_simplify = number(value, 0.0, 100.0)?,
                "path_mode" => {
                    self.path_mode = match choice(value, &["AUTO", "ABSOLUTE", "RELATIVE", "MATCH", "STRIP", "COPY"])? {
                        "AUTO" => PathMode::Auto,
                        "ABSOLUTE" => PathMode::Absolute,
                        "RELATIVE" => PathMode::Relative,
                        "MATCH" => PathMode::Match,
                        "STRIP" => PathMode::Strip,
                        _ => PathMode::Copy,
                    };
                }
                "embed_textures" => self.embed_textures = flag(value)?,
                "batch_mode" => {
                    let items = ["OFF", "SCENE", "COLLECTION", "SCENE_COLLECTION", "ACTIVE_SCENE_COLLECTION"];
                    self.batch = match choice(value, &items)? {
                        "OFF" => Batch::Off,
                        "SCENE" => Batch::Scene,
                        "COLLECTION" => Batch::Collection,
                        "SCENE_COLLECTION" => Batch::SceneCollection,
                        _ => Batch::ActiveSceneCollection,
                    };
                }
                "use_batch_own_dir" => self.use_batch_own_dir = flag(value)?,
                // The add-on reads this option and writes the same file either way.
                "use_metadata" => {
                    flag(value)?;
                }
                "axis_forward" => self.axis_forward = choice(value, &AXES)?.to_owned(),
                "axis_up" => self.axis_up = choice(value, &AXES)?.to_owned(),
                _ => return Ok(false),
            }
            Ok(true)
        };
        match apply() {
            Ok(true) => Some(Ok(())),
            Ok(false) => None,
            Err(error) => Some(Err(error)),
        }
    }

    /// The settings of a scene's file (`ExportFBX.execute` and `save_single`).
    fn settings(&self, unit_system: i64, unit_length: f64) -> Result<Settings, CommandError> {
        let axes_error = || {
            CommandError::new(
                ErrorCode::ValidationError,
                "Invalid axis arguments passed, cannot use up/forward on the same axis",
            )
        };
        let mut global_matrix = if self.use_space_transform {
            math::axis_conversion(("Y", "Z"), (&self.axis_forward, &self.axis_up)).ok_or_else(axes_error)?
        } else {
            Mat4::IDENTITY
        };
        let unit = match self.apply_unit_scale {
            // `units_blender_to_fbx_factor`.
            true if unit_system != 0 => 100.0 * unit_length,
            _ => 100.0,
        };
        let scale = self.global_scale;
        // How much of the conversion the matrix applies and how much the file's unit declares.
        let (applied, unit_scale) = match self.apply_scale_options.as_str() {
            "FBX_SCALE_NONE" => (unit * scale, 1.0),
            "FBX_SCALE_UNITS" => (scale, unit),
            "FBX_SCALE_CUSTOM" => (unit, scale),
            _ => (1.0, unit * scale),
        };
        global_matrix = Mat4::from_scale(glam::Vec3::splat(applied as f32)) * global_matrix;
        let bone_correction = if (self.primary_bone_axis.as_str(), self.secondary_bone_axis.as_str()) != ("Y", "X") {
            let correction = math::axis_conversion(
                (&self.secondary_bone_axis, &self.primary_bone_axis),
                ("X", "Y"),
            )
            .ok_or_else(axes_error)?;
            Some((correction, math::inverted_safe(correction)))
        } else {
            None
        };
        Ok(Settings {
            global_matrix,
            global_matrix_inv: math::inverted_safe(global_matrix),
            unit_scale,
            global_scale: f64::from(math::median_scale(global_matrix)),
            axis_up: self.axis_up.clone(),
            axis_forward: self.axis_forward.clone(),
            bake_space_transform: self.bake_space_transform,
            types: self.types,
            use_mesh_modifiers: self.use_mesh_modifiers,
            smooth: self.smooth,
            colors: self.colors,
            prioritize_active_color: self.prioritize_active_color,
            use_subsurf: self.use_subsurf,
            use_mesh_edges: self.use_mesh_edges,
            use_tspace: self.use_tspace,
            use_triangles: self.use_triangles,
            use_custom_props: self.use_custom_props,
            add_leaf_bones: self.add_leaf_bones,
            bone_correction,
            use_armature_deform_only: self.use_armature_deform_only,
            armature_node: self.armature_node,
            bake_anim: self.bake_anim,
            bake_all_bones: self.bake_all_bones,
            bake_nla: self.bake_nla,
            bake_all_actions: self.bake_all_actions,
            bake_force_startend: self.bake_force_startend,
            bake_step: self.bake_step,
            bake_simplify: self.bake_simplify,
            embed_textures: self.embed_textures && self.path_mode == PathMode::Copy,
        })
    }
}

fn scene_info(engine: &NativeEngine, scene: Handle) -> Result<(SceneInfo, i64, f64), ShimError> {
    let value = engine.value(scene)?;
    let fps = value.int("r.frs_sec") as f64 / f64::from(value.float("r.frs_sec_base"));
    let ambient = match engine.ptr(scene, "world")? {
        Some(world) => {
            let color = engine.get_json(world, "color")?;
            std::array::from_fn(|i| color[i].as_f64().unwrap_or(0.0) as f32)
        }
        None => [0.0; 3],
    };
    let info = SceneInfo {
        name: value.id_name().to_owned(),
        width: value.int("r.xsch"),
        height: value.int("r.ysch"),
        pixel_x: value.float("r.xasp"),
        pixel_y: value.float("r.yasp"),
        fps,
        range: [value.int("r.sfra") as f64, value.int("r.efra") as f64],
        ambient,
    };
    let units = (value.int("unit.system"), f64::from(value.float("unit.scale_length")));
    Ok((info, units.0, units.1))
}

/// The objects of one collection and its children (`Collection.all_objects`).
fn collection_objects(engine: &NativeEngine, root: Handle) -> Result<Vec<Handle>, ShimError> {
    let by_address: HashMap<u64, Handle> = engine.items(Kind::Object).into_iter().map(|h| (h.old(), h)).collect();
    let mut seen = HashSet::new();
    let mut visited = HashSet::new();
    let mut out = Vec::new();
    let mut todo = vec![engine.value(root)?];
    while let Some(collection) = todo.pop() {
        if !visited.insert(collection.old()) {
            continue;
        }
        for entry in collection.list("gobject") {
            if let Some(&handle) = by_address.get(&entry.ptr("ob"))
                && seen.insert(handle.old())
            {
                out.push(handle);
            }
        }
        let children: Vec<_> = collection.list("children").filter_map(|c| c.follow("collection")).collect();
        todo.extend(children.into_iter().rev());
    }
    Ok(out)
}

fn master_collection(engine: &NativeEngine, scene: Handle) -> Result<Handle, ShimError> {
    engine.ptr(scene, "master_collection")?.ok_or_else(|| ShimError::missing("scene collection"))
}

/// The context objects of a single export (`save` without batch mode).
fn context_objects(
    engine: &mut NativeEngine,
    options: &Options,
    selected: Option<&[Handle]>,
) -> Result<Vec<Handle>, CommandError> {
    let source = if options.use_active_collection {
        Some(engine.active_collection()?)
    } else if !options.collection.is_empty() {
        let found = engine.items(Kind::Collection).into_iter().find(|&c| {
            engine
                .value(c)
                .is_ok_and(|v| v.id_name() == options.collection && v.ptr("id.lib") == 0)
        });
        let Some(found) = found else {
            return Err(CommandError::new(
                ErrorCode::ValidationError,
                format!("Collection '{}' was not found", options.collection),
            ));
        };
        Some(found)
    } else {
        None
    };
    // A collection's objects are tested with `select_get`, not the context's list.
    let layer_selected = if options.use_selection {
        Some(match selected.filter(|_| source.is_none()) {
            Some(list) => list.to_vec(),
            None => engine.selected_objects()?,
        })
    } else {
        None
    };
    let mut objects = match (source, layer_selected) {
        (Some(source), selected) => {
            let mut objects = collection_objects(engine, source)?;
            if let Some(selected) = selected {
                let selected: HashSet<u64> = selected.iter().map(|h| h.old()).collect();
                objects.retain(|h| selected.contains(&h.old()));
            }
            objects
        }
        (None, Some(selected)) => selected,
        (None, None) => {
            let by_address: HashMap<u64, Handle> =
                engine.items(Kind::Object).into_iter().map(|h| (h.old(), h)).collect();
            engine
                .value(engine.view_layer()?)?
                .list("object_bases")
                .filter_map(|base| by_address.get(&base.ptr("object")).copied())
                .collect()
        }
    };
    if options.use_visible {
        let mut visible = Vec::with_capacity(objects.len());
        for object in objects {
            if engine.api_object_visibility_get(object, None, "visible")? {
                visible.push(object);
            }
        }
        objects = visible;
    }
    let mut named = objects
        .into_iter()
        .map(|h| Ok((engine.value(h)?.id_name().to_owned(), h)))
        .collect::<Result<Vec<_>, ShimError>>()?;
    named.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(named.into_iter().map(|(_, h)| h).collect())
}

/// One data-block a batch export writes a file for.
struct BatchItem {
    name: String,
    objects: Vec<Handle>,
    /// The scene it is, or `None` for a collection in a temporary scene.
    scene: Option<Handle>,
}

fn named(engine: &NativeEngine, kind: Kind) -> Result<Vec<(String, Handle)>, ShimError> {
    let mut out = engine
        .items(kind)
        .into_iter()
        .map(|h| Ok((engine.value(h)?.id_name().to_owned(), h)))
        .collect::<Result<Vec<_>, ShimError>>()?;
    out.sort_by(|a, b| a.0.cmp(&b.0));
    Ok(out)
}

fn batch_items(engine: &NativeEngine, batch: Batch) -> Result<Vec<BatchItem>, ShimError> {
    let by_address: HashMap<u64, Handle> = engine.items(Kind::Object).into_iter().map(|h| (h.old(), h)).collect();
    let direct = |collection: Handle| -> Result<Vec<Handle>, ShimError> {
        Ok(engine
            .value(collection)?
            .list("gobject")
            .filter_map(|entry| by_address.get(&entry.ptr("ob")).copied())
            .collect())
    };
    let mut out = Vec::new();
    match batch {
        Batch::Off => {}
        Batch::Collection => {
            for (name, handle) in named(engine, Kind::Collection)? {
                let objects = direct(handle)?;
                if !objects.is_empty() {
                    out.push(BatchItem { name, objects, scene: None });
                }
            }
        }
        Batch::Scene => {
            for (name, handle) in named(engine, Kind::Scene)? {
                let objects = collection_objects(engine, master_collection(engine, handle)?)?;
                if !objects.is_empty() {
                    out.push(BatchItem { name, objects, scene: Some(handle) });
                }
            }
        }
        Batch::SceneCollection | Batch::ActiveSceneCollection => {
            let scenes = if batch == Batch::ActiveSceneCollection {
                vec![(String::new(), engine.active_scene()?)]
            } else {
                named(engine, Kind::Scene)?
            };
            let collections: HashMap<u64, Handle> =
                engine.items(Kind::Collection).into_iter().map(|h| (h.old(), h)).collect();
            for (_, scene) in scenes {
                let root = master_collection(engine, scene)?;
                if collection_objects(engine, root)?.is_empty() {
                    continue;
                }
                let scene_name = engine.value(scene)?.id_name().to_owned();
                let root_name = engine.value(root)?.id_name().to_owned();
                let mut todo = vec![(root, format!("{scene_name}_{root_name}"))];
                while let Some((collection, name)) = todo.pop() {
                    for child in engine.value(collection)?.list("children") {
                        let Some(&handle) = collections.get(&child.ptr("collection")) else { continue };
                        if !collection_objects(engine, handle)?.is_empty() {
                            todo.push((handle, engine.value(handle)?.id_name().to_owned()));
                        }
                    }
                    out.push(BatchItem { name, objects: collection_objects(engine, collection)?, scene: None });
                }
            }
        }
    }
    Ok(out)
}

/// The scene a collection batch's temporary scene takes its units from: the
/// one most of its objects belong to.
fn most_used_scene(engine: &NativeEngine, objects: &[Handle]) -> Result<Handle, ShimError> {
    let wanted: HashSet<u64> = objects.iter().map(|h| h.old()).collect();
    let mut best = (engine.active_scene()?, 0);
    for scene in engine.items(Kind::Scene) {
        let users = collection_objects(engine, master_collection(engine, scene)?)?
            .iter()
            .filter(|h| wanted.contains(&h.old()))
            .count();
        if users > best.1 {
            best = (scene, users);
        }
    }
    Ok(best.0)
}

struct Destination<'a> {
    files: &'a mut dyn FileHost,
    warnings: Vec<String>,
}

/// `save_single`: write one file of `context` seen from `scene`.
fn save_single(
    engine: &mut NativeEngine,
    target: &mut Destination<'_>,
    options: &Options,
    info: &SceneInfo,
    settings: &Settings,
    context: &[Handle],
    path: &Path,
) -> Result<(), CommandError> {
    let path = target.files.destination(path)?;
    let folder = path.parent().map(Path::to_owned).unwrap_or_default();
    let blend = engine.file_path();
    let base_src = if blend.is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        Path::new(&blend).parent().map(Path::to_owned).unwrap_or_default()
    };
    let stem = path.file_stem().map(|s| s.to_string_lossy().into_owned()).unwrap_or_default();
    let mut media = Media {
        files: &*target.files,
        path_mode: options.path_mode,
        base_src,
        base_dst: folder,
        subdir: format!("{stem}.fbm"),
        copies: Vec::new(),
        embedded: HashSet::new(),
    };
    let staged = stage_beside(&path)?;
    let file = std::fs::File::create(&staged).map_err(|e| super::failed(format!("Could not write FBX '{}': {e}", path.display())))?;
    let out = std::io::BufWriter::with_capacity(1 << 20, file);
    document::write(engine, settings, info, context, &mut media, &mut target.warnings, out)?;
    let copies = std::mem::take(&mut media.copies);
    let mut outputs = vec![Output { path, data: Payload::Staged(staged) }];
    if !settings.embed_textures {
        for (source, destination) in copies {
            if normalized(&source) == normalized(&destination) {
                continue;
            }
            match target.files.source(&source).and_then(|source| target.files.read(&source)) {
                Ok(bytes) => outputs.push(Output::bytes(target.files.destination(&destination)?, bytes)),
                Err(error) => target.warnings.push(format!("missing {}, not copying ({})", source.display(), error.message)),
            }
        }
    }
    let _publish = ba_core::dom::file_phase("fbx.publish");
    target.files.publish(outputs)
}

/// `io_scene_fbx.save`: every file the options ask for, returning the
/// warnings. The document is left as it was.
pub(crate) fn export(
    engine: &mut NativeEngine,
    files: &mut dyn FileHost,
    options: &Options,
    path: &str,
    selected: Option<&[Handle]>,
) -> Result<Vec<String>, CommandError> {
    let before = engine.checkpoint();
    let mut target = Destination { files, warnings: Vec::new() };
    let result = export_files(engine, &mut target, options, Path::new(path), selected);
    let restored = if engine.diff(&before).authored_changed { engine.restore(&before) } else { Ok(()) };
    result?;
    restored?;
    Ok(target.warnings)
}

fn export_files(
    engine: &mut NativeEngine,
    target: &mut Destination<'_>,
    options: &Options,
    path: &Path,
    selected: Option<&[Handle]>,
) -> Result<(), CommandError> {
    if options.batch == Batch::Off {
        let scene = engine.active_scene()?;
        let (info, system, length) = scene_info(engine, scene)?;
        let settings = options.settings(system, length)?;
        let context = context_objects(engine, options, selected)?;
        return save_single(engine, target, options, &info, &settings, &context, path);
    }
    let mut folder = PathBuf::from(path);
    let prefix = path.file_name().map(|n| n.to_string_lossy().into_owned()).unwrap_or_default();
    if !prefix.is_empty() {
        folder.pop();
    }
    for item in batch_items(engine, options.batch)? {
        let clean = clean_name(&item.name);
        let name = if prefix.is_empty() { clean } else { format!("{prefix}_{clean}") };
        let mut directory = folder.clone();
        if options.use_batch_own_dir {
            directory = folder.join(&name);
            while directory.is_file() {
                let mut text = directory.into_os_string();
                text.push("_dir");
                directory = PathBuf::from(text);
            }
        }
        let file = directory.join(format!("{name}.fbx"));
        let (info, system, length) = match item.scene {
            Some(scene) => {
                engine.activate_scene(scene)?;
                scene_info(engine, scene)?
            }
            None => {
                let source = most_used_scene(engine, &item.objects)?;
                engine.activate_scene(source)?;
                let (_, system, length) = scene_info(engine, source)?;
                // A new scene's settings, which the add-on exports through.
                let info = SceneInfo {
                    name: "FBX_Temp".to_owned(),
                    width: 1920,
                    height: 1080,
                    pixel_x: 1.0,
                    pixel_y: 1.0,
                    fps: 24.0,
                    range: [1.0, 250.0],
                    ambient: [0.0; 3],
                };
                engine.frame_set_subframe(1, 0.0)?;
                (info, system, length)
            }
        };
        let settings = options.settings(system, length)?;
        save_single(engine, target, options, &info, &settings, &item.objects, &file)?;
    }
    Ok(())
}
