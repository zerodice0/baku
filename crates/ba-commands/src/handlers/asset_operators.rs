//! The `bpy.ops` operators whose body is one of the session's own commands: the glTF and FBX
//! readers and writers behind `asset.import` and `asset.export`, called with the stock
//! keywords. Each is bound to its operator in `native_script_ops::host_io`.
//!
//! Unknown properties are rejected before the file operation. Files are read and written under
//! the program's roots and kept in the run's journal, as the program's `fs.write` is.

use super::assets::{Journal, SessionFiles};
use crate::native_assets_ops::{self, NativeContext};
use crate::native_script_ops::HostIoCall;
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Map, Value, json};

fn unknown_keyword(op: &str, key: &str) -> CommandError {
    CommandError::new(
        ErrorCode::ValidationError,
        format!("Converting py args to operator properties:: keyword {key:?} unrecognized"),
    )
    .with_details(json!({"op": op, "unsupported": key}))
}

/// Window Manager file-selector properties do not affect EXEC_DEFAULT.
fn file_browser_key(key: &str) -> bool {
    matches!(key, "check_existing" | "filter_blender" | "filter_backup" | "filter_image"
        | "filter_movie" | "filter_python" | "filter_font" | "filter_sound" | "filter_text"
        | "filter_archive" | "filter_btx" | "filter_alembic" | "filter_usd" | "filter_obj"
        | "filter_volume" | "filter_folder" | "filter_blenlib" | "filemode"
        | "display_type" | "sort_method")
}

/// The operator's `filepath`, which every one of these needs.
fn filepath(op: &str, value: &Value, what: &str) -> Result<Value, CommandError> {
    match value.as_str().filter(|path| !path.is_empty()) {
        Some(path) => Ok(json!(path)),
        None => Err(CommandError::new(
            ErrorCode::ValidationError,
            format!("Operator '{op}' needs a filepath"),
        )
        .with_hint(format!("Pass filepath: {what}."))),
    }
}

/// Run `command` with `params` as the operator's body: admitted against the command's spec,
/// its files the run's. A failure leaves the document as the operator found it.
fn run(
    call: &mut HostIoCall<'_>,
    op: &str,
    command: &str,
    params: Map<String, Value>,
    what: &str,
) -> Result<Value, CommandError> {
    run_extra(call, op, command, params, what, &[])
}

/// [`run`], allowing `extra` glTF option keys the command spec does not list yet.
fn run_extra(
    call: &mut HostIoCall<'_>,
    op: &str,
    command: &str,
    params: Map<String, Value>,
    what: &str,
    extra: &[&str],
) -> Result<Value, CommandError> {
    let named = |error: CommandError| CommandError {
        message: format!("Operator '{op}': {}", error.message),
        ..error
    };
    if !params.contains_key("path") {
        return Err(filepath(op, &Value::Null, what).unwrap_err());
    }
    let mut params = Value::Object(params);
    let (Some(spec), Some(handler)) = (
        ba_spec::SpecRegistry::find_command(command),
        native_assets_ops::handler(command),
    ) else {
        return Err(CommandError::new(
            ErrorCode::InternalError,
            format!("Operator '{op}': the session does not serve {command}"),
        ));
    };
    ba_spec::coerce_params(&mut params, &spec.params_schema);
    let mut checked = params.clone();
    if !extra.is_empty()
        && let Some(object) = checked.as_object_mut()
    {
        for key in extra {
            object.remove(*key);
        }
    }
    ba_spec::check(command, &checked, &spec.params_schema).map_err(|invalid| {
        named(
            CommandError::new(ErrorCode::ValidationError, invalid.message)
                .with_hint(invalid.hint)
                .with_details(invalid.details),
        )
    })?;
    crate::expand_path_params(command, &mut params, &call.engine.file_path()).map_err(named)?;
    let before = call.engine.checkpoint();
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let result = handler(
        &mut NativeContext {
            engine: &mut *call.engine,
            files: &mut files,
        },
        &params,
    );
    match result {
        Ok(result) => {
            let mut value = json!({"status": "FINISHED"});
            for key in ["path", "bytes", "files", "objects", "warnings", "imported"] {
                if let Some(item) = result.get(key).filter(|item| !item.is_null()) {
                    value[key] = item.clone();
                }
            }
            Ok(value)
        }
        Err(error) => {
            if call.engine.diff(&before).authored_changed
                && let Err(restore) = call.engine.restore(&before)
            {
                return Err(named(error).with_details(json!({"rollback_error": restore.message})));
            }
            Err(named(error))
        }
    }
}

/// `export_scene.gltf`: Blender's glTF exporter.
pub(crate) fn export_scene_gltf(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    use crate::native_assets_ops::gltf_export;
    const OP: &str = "export_scene.gltf";
    const WHAT: &str = "the .glb or .gltf to write";
    let named = |error: CommandError| CommandError {
        message: format!("Operator '{OP}': {}", error.message),
        ..error
    };
    let embedded = call
        .engine
        .user_addon_bool("io_scene_gltf2", "allow_embedded_format")?
        .unwrap_or(false);
    let mut options = gltf_export::Options::parse(call.kwargs, embedded)?;
    if options.filepath.is_empty() {
        return Err(filepath(OP, &Value::Null, WHAT).unwrap_err());
    }
    options.filepath =
        crate::expand_path(&options.filepath, &call.engine.file_path()).map_err(named)?;
    let before = call.engine.checkpoint();
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let result = gltf_export::export(
        &mut NativeContext {
            engine: &mut *call.engine,
            files: &mut files,
        },
        &options,
    );
    match result {
        Ok(report) => Ok(json!({
            "status": "FINISHED",
            "path": options.filepath,
            "bytes": report.bytes,
            "objects": report.objects,
            "warnings": report.warnings,
        })),
        Err(error) => {
            let error = if error.message.starts_with("Operator '") { error } else { named(error) };
            if call.engine.diff(&before).authored_changed
                && let Err(restore) = call.engine.restore(&before)
            {
                return Err(error.with_details(json!({"rollback_error": restore.message})));
            }
            Err(error)
        }
    }
}

/// `import_scene.gltf`: Blender's glTF importer.
pub(crate) fn import_scene_gltf(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    use crate::native_assets_ops::gltf_scene::{self, Heuristic, Lighting, Options, Shading};
    const OP: &str = "import_scene.gltf";
    const WHAT: &str = "the .glb or .gltf to read";
    let mut options = Options::default();
    let mut path = None;
    let mut directory = "";
    let mut names = Vec::new();
    for (key, value) in call.kwargs {
        let invalid = || {
            CommandError::new(
                ErrorCode::ValidationError,
                format!("Operator '{OP}': invalid value {value} for '{key}'"),
            )
        };
        let flag = || value.as_bool().ok_or_else(invalid);
        match key.as_str() {
            "filepath" => path = Some(filepath(OP, value, WHAT)?),
            "merge_vertices" | "import_merge_vertices" => options.merge_vertices = flag()?,
            "import_pack_images" => options.pack_images = flag()?,
            "import_merge_material_slots" => options.merge_material_slots = flag()?,
            "import_point_as_pointcloud" => options.point_cloud = flag()?,
            "disable_bone_shape" => options.disable_bone_shape = flag()?,
            "guess_original_bind_pose" => options.guess_original_bind_pose = flag()?,
            "import_webp_texture" => options.webp = flag()?,
            "import_ktx_texture" => options.ktx = flag()?,
            "import_unused_materials" => options.unused_materials = flag()?,
            "import_select_created_objects" => options.select_created = flag()?,
            "import_scene_extras" => options.scene_extras = flag()?,
            "import_scene_as_collection" => options.scene_as_collection = flag()?,
            "bone_shape_scale_factor" => {
                options.bone_shape_scale_factor = value.as_f64().ok_or_else(invalid)? as f32;
            }
            "bone_heuristic" => {
                options.bone_heuristic = match value.as_str() {
                    Some("BLENDER") => Heuristic::Blender,
                    Some("TEMPERANCE") => Heuristic::Temperance,
                    Some("FORTUNE") => Heuristic::Fortune,
                    _ => return Err(invalid()),
                };
            }
            "import_shading" => {
                options.shading = match value.as_str() {
                    Some("NORMALS") => Shading::Normals,
                    Some("FLAT") => Shading::Flat,
                    Some("SMOOTH") => Shading::Smooth,
                    _ => return Err(invalid()),
                };
            }
            "export_import_convert_lighting_mode" => {
                options.convert_lighting = match value.as_str() {
                    Some("SPEC") => Lighting::Spec,
                    Some("COMPAT") => Lighting::Compat,
                    Some("RAW") => Lighting::Raw,
                    _ => return Err(invalid()),
                };
            }
            "directory" => directory = value.as_str().ok_or_else(invalid)?,
            "files" => {
                for file in value.as_array().ok_or_else(invalid)? {
                    names.push(file["name"].as_str().ok_or_else(invalid)?);
                }
            }
            // Console output and file browser state.
            "loglevel" | "filter_glob" | "ui_tab" | "check_existing" => {}
            _ => return Err(unknown_keyword(OP, key)),
        }
    }
    let mut paths = Vec::new();
    for name in names.iter().filter(|name| !name.is_empty()) {
        paths.push(std::path::Path::new(directory).join(name).to_string_lossy().into_owned());
    }
    if paths.is_empty() {
        let path = path.ok_or_else(|| filepath(OP, &Value::Null, WHAT).unwrap_err())?;
        paths.push(path.as_str().unwrap_or_default().to_owned());
    }
    let before = call.engine.checkpoint();
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let result = paths.iter().try_fold(Vec::new(), |mut warnings, path| {
        use crate::native_assets_ops::files::FileHost;
        let path = crate::expand_path(path, &call.engine.file_path())?;
        let path = files.source(std::path::Path::new(&path))?;
        warnings.extend(gltf_scene::import(call.engine, &files, &path, options.clone()).map_err(|error| {
            CommandError::new(
                ErrorCode::ValidationError,
                format!("Operator '{OP}': cannot import '{}': {error}", path.display()),
            )
            .with_hint("Nothing was added to the scene.")
        })?);
        Ok::<_, CommandError>(warnings)
    });
    match result {
        Ok(warnings) => Ok(json!({"status": "FINISHED", "path": paths[0], "warnings": warnings})),
        Err(error) => {
            if call.engine.diff(&before).authored_changed
                && let Err(restore) = call.engine.restore(&before)
            {
                return Err(error.with_details(json!({"rollback_error": restore.message})));
            }
            Err(error)
        }
    }
}

/// `export_scene.fbx`: Blender's FBX exporter with its options.
pub(crate) fn export_scene_fbx(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    use crate::native_assets_ops::fbx_export;
    const OP: &str = "export_scene.fbx";
    const WHAT: &str = "the .fbx to write";
    let named = |error: CommandError| CommandError {
        message: format!("Operator '{OP}': {}", error.message),
        ..error
    };
    let mut options = fbx_export::Options::default();
    let mut path = None;
    for (key, value) in call.kwargs {
        if key == "filepath" {
            path = Some(filepath(OP, value, WHAT)?);
            continue;
        }
        match options.set(key, value) {
            Some(Ok(())) => {}
            Some(Err(expected)) => {
                return Err(CommandError::new(
                    ErrorCode::ValidationError,
                    format!("Operator '{OP}': invalid value {value} for '{key}': {expected}"),
                ));
            }
            None => return Err(unknown_keyword(OP, key)),
        }
    }
    let Some(path) = path else {
        return Err(filepath(OP, &Value::Null, WHAT).unwrap_err());
    };
    let path = crate::expand_path(path.as_str().unwrap_or_default(), &call.engine.file_path()).map_err(named)?;
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let warnings = fbx_export::export(call.engine, &mut files, &options, &path, call.selected_objects.as_deref())
        .map_err(named)?;
    Ok(json!({"status": "FINISHED", "path": path, "warnings": warnings}))
}

/// `import_scene.fbx`: the Python importer's options over the ported reader.
pub(crate) fn import_scene_fbx(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    fbx_import(call, "import_scene.fbx", true)
}

fn fbx_import(call: &mut HostIoCall<'_>, op: &str, image_search: bool) -> Result<Value, CommandError> {
    use crate::native_assets_ops::fbx_scene::{self, Colors, Options, axis};
    const WHAT: &str = "the .fbx to read";
    let mut options = Options { legacy: op == "import_scene.fbx", image_search, ..Options::default() };
    let mut path = None;
    let mut directory = "";
    let mut names = Vec::new();
    let mut manual = false;
    let (mut forward, mut up) = ("-Z", "Y");
    for (key, value) in call.kwargs {
        let invalid = || {
            CommandError::new(
                ErrorCode::ValidationError,
                format!("Operator '{op}': invalid value {value} for '{key}'"),
            )
        };
        let flag = || value.as_bool().ok_or_else(invalid);
        let number = || value.as_f64().ok_or_else(invalid);
        let text = || value.as_str().ok_or_else(invalid);
        let direction = || text().and_then(|name| axis(name).ok_or_else(invalid));
        match key.as_str() {
            "filepath" => path = Some(filepath(op, value, WHAT)?),
            "directory" => directory = value.as_str().ok_or_else(invalid)?,
            "files" => {
                for file in value.as_array().ok_or_else(invalid)? {
                    names.push(file["name"].as_str().ok_or_else(invalid)?);
                }
            }
            "global_scale" => {
                let scale = number()?;
                if !(scale.is_finite() && scale > 0.) {
                    return Err(invalid());
                }
                options.global_scale = scale;
            }
            "mtl_name_collision_mode" => {
                options.reuse_materials = match text()? {
                    "MAKE_UNIQUE" => false,
                    "REFERENCE_EXISTING" => true,
                    _ => return Err(invalid()),
                };
            }
            "import_colors" | "colors_type" => {
                options.colors = match text()? {
                    "NONE" => Colors::None,
                    "SRGB" => Colors::Srgb,
                    "LINEAR" => Colors::Linear,
                    _ => return Err(invalid()),
                };
            }
            "use_custom_normals" => options.custom_normals = flag()?,
            "use_custom_props" => options.custom_props = flag()?,
            "use_custom_props_enum_as_string" => options.enum_as_string = flag()?,
            "import_subdivision" | "use_subsurf" => options.subdivision = flag()?,
            "ignore_leaf_bones" => options.ignore_leaf_bones = flag()?,
            "validate_meshes" => options.validate_meshes = flag()?,
            "use_anim" => options.use_anim = flag()?,
            "anim_offset" => options.anim_offset = number()?,
            "use_manual_orientation" => manual = flag()?,
            "axis_forward" => {
                direction()?;
                forward = value.as_str().ok_or_else(invalid)?;
            }
            "axis_up" => {
                direction()?;
                up = value.as_str().ok_or_else(invalid)?;
            }
            "bake_space_transform" => options.bake_space_transform = flag()?,
            "use_image_search" => options.image_search = flag()?,
            "use_alpha_decals" => options.alpha_decals = flag()?,
            "decal_offset" => options.decal_offset = number()? as f32,
            "force_connect_children" => options.force_connect_children = flag()?,
            "automatic_bone_orientation" => options.automatic_bone_orientation = flag()?,
            "primary_bone_axis" => options.primary_bone_axis = direction()?,
            "secondary_bone_axis" => options.secondary_bone_axis = direction()?,
            "use_prepost_rot" => options.prepost_rotation = flag()?,
            // File browser state.
            "check_existing" | "filter_glob" | "ui_tab" => {}
            _ => return Err(unknown_keyword(op, key)),
        }
    }
    if manual {
        let (Some(forward), Some(up)) = (axis(forward), axis(up)) else { unreachable!("axis names were checked") };
        if forward.dot(up) != 0. {
            return Err(CommandError::new(
                ErrorCode::ValidationError,
                format!("Operator '{op}': axis_forward and axis_up share an axis"),
            ));
        }
        options.manual_axes = Some((forward, up));
    }
    let mut paths = Vec::new();
    for name in names.iter().filter(|name| !name.is_empty()) {
        paths.push(std::path::Path::new(directory).join(name).to_string_lossy().into_owned());
    }
    if paths.is_empty() {
        let path = path.ok_or_else(|| filepath(op, &Value::Null, WHAT).unwrap_err())?;
        paths.push(path.as_str().unwrap_or_default().to_owned());
    }
    let before = call.engine.checkpoint();
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let result = paths.iter().try_fold(Vec::new(), |mut warnings, path| {
        use crate::native_assets_ops::files::FileHost;
        let path = crate::expand_path(path, &call.engine.file_path())?;
        let path = files.source(std::path::Path::new(&path))?;
        warnings.extend(fbx_scene::import(call.engine, &files, &path, options.clone()).map_err(|error| {
            CommandError::new(
                ErrorCode::ValidationError,
                format!("Operator '{op}': cannot import '{}': {error}", path.display()),
            )
            .with_hint("Nothing was added to the scene.")
        })?);
        Ok::<_, CommandError>(warnings)
    });
    match result {
        Ok(warnings) => Ok(json!({"status": "FINISHED", "path": paths[0], "warnings": warnings})),
        Err(error) => {
            if call.engine.diff(&before).authored_changed
                && let Err(restore) = call.engine.restore(&before)
            {
                return Err(error.with_details(json!({"rollback_error": restore.message})));
            }
            Err(error)
        }
    }
}

/// `wm.obj_import`, `wm.stl_import` and `wm.ply_import` with every keyword
/// Blender's operators take.
fn mesh_import_operator(call: &mut HostIoCall<'_>, op: &str, what: &str) -> Result<Value, CommandError> {
    const SHARED: &[&str] = &["global_scale", "forward_axis", "up_axis"];
    let own: &[&str] = match op {
        "wm.obj_import" => &[
            "clamp_size", "use_split_objects", "use_split_groups", "import_vertex_groups",
            "mtl_name_collision_mode", "collection_separator", "close_spline_loops",
        ],
        "wm.stl_import" => &["use_scene_unit", "use_facet_normal"],
        _ => &["use_scene_unit", "import_colors", "import_attributes"],
    };
    let mut params = Map::new();
    let mut directory = "";
    let mut files = Vec::new();
    for (key, value) in call.kwargs {
        let key = key.as_str();
        let invalid = || {
            CommandError::new(
                ErrorCode::ValidationError,
                format!("Operator '{op}': invalid value {value} for '{key}'"),
            )
        };
        match key {
            "filepath" => {
                params.insert("path".into(), filepath(op, value, what)?);
            }
            "directory" => directory = value.as_str().ok_or_else(invalid)?,
            "files" => {
                for file in value.as_array().ok_or_else(invalid)? {
                    files.push(file["name"].as_str().ok_or_else(invalid)?);
                }
            }
            "merge_verts" if op == "wm.ply_import" => {
                params.insert("merge_vertices".into(), value.clone());
            }
            // The readers always validate indices.
            "validate_meshes" if op == "wm.obj_import" => {
                value.as_bool().ok_or_else(invalid)?;
            }
            "use_mesh_validate" if op == "wm.stl_import" => {
                value.as_bool().ok_or_else(invalid)?;
            }
            "filter_glob" => {}
            key if file_browser_key(key) => {}
            key if SHARED.contains(&key) || own.contains(&key) => {
                params.insert(key.into(), value.clone());
            }
            _ => return Err(unknown_keyword(op, key)),
        }
    }
    let extra: Vec<&str> = SHARED.iter().chain(own).copied().chain(["merge_vertices"]).collect();
    let paths: Vec<String> = files
        .iter()
        .filter(|name| !name.is_empty())
        .map(|name| std::path::Path::new(directory).join(name).to_string_lossy().into_owned())
        .collect();
    if paths.is_empty() {
        return run_extra(call, op, "asset.import", params, what, &extra);
    }
    let mut result = Value::Null;
    for path in paths {
        let mut params = params.clone();
        params.insert("path".into(), json!(path));
        result = run_extra(call, op, "asset.import", params, what, &extra)?;
    }
    Ok(result)
}

/// Generic `wm.<fmt>_import` handler delegating to `asset.import`.
fn wm_import(call: &mut HostIoCall<'_>, op: &str, what: &str) -> Result<Value, CommandError> {
    if matches!(op, "wm.obj_import" | "wm.stl_import" | "wm.ply_import") {
        return mesh_import_operator(call, op, what);
    }
    const EXTRA: &[&str]=&["global_scale","forward_axis","up_axis","use_scene_unit","use_facet_normal","import_colors",
        "read_mesh_uvs","read_mesh_colors","import_materials","use_split_objects","use_split_groups",
        "import_vertex_groups","clamp_size","mtl_name_collision_mode",
        "import_guide","import_proxy","import_render","import_visible_only","merge_parent_xform","prim_path_mask",
        "import_subdivision","import_meshes","import_points","import_curves","import_cameras","import_lights",
        "read_mesh_attributes","light_intensity_scale","scale","set_frame_range","create_collection",
        "import_volumes","import_shapes","import_skeletons","import_blendshapes","support_scene_instancing",
        "import_all_materials","import_usd_preview","set_material_blend","mtl_purpose","import_textures_mode",
        "import_textures_dir","tex_name_collision_mode","property_import_mode","create_world_material",
        "import_defined_only","apply_unit_conversion_scale","validate_meshes","relative_path"];
    let mut params = Map::new();
    for (key, value) in call.kwargs {
        match key.as_str() {
            "filepath" => {
                params.insert("path".into(), filepath(op, value, what)?);
            }
            "merge_vertices" | "merge_verts" => {
                params.insert("merge_vertices".into(), value.clone());
            }
            key if EXTRA.contains(&key) => {params.insert(key.into(),value.clone());}
            _ => {}
        }
    }
    run_extra(call, op, "asset.import", params, what, EXTRA)
}

/// `wm.obj_export`, `wm.stl_export` and `wm.ply_export` with every keyword
/// Blender's operators take.
fn mesh_export_operator(
    call: &mut HostIoCall<'_>,
    op: &str,
    format: Option<&str>,
    what: &str,
) -> Result<Value, CommandError> {
    const SHARED: &[&str] = &["forward_axis", "up_axis", "global_scale", "apply_modifiers", "collection"];
    let own: &[&str] = match op {
        "wm.obj_export" => &[
            "apply_transform", "export_eval_mode", "export_uv", "export_normals", "export_colors",
            "export_materials", "export_pbr_extensions", "path_mode", "export_triangulated_mesh",
            "export_curves_as_nurbs", "export_object_groups", "export_material_groups",
            "export_vertex_groups", "export_smooth_groups", "smooth_group_bitflags",
        ],
        "wm.stl_export" => &["ascii_format", "use_batch", "use_scene_unit", "evaluation_mode"],
        _ => &[
            "evaluation_mode", "export_uv", "export_normals", "export_colors", "export_attributes",
            "export_triangulated_mesh", "ascii_format",
        ],
    };
    let mut params = Map::new();
    if let Some(fmt) = format {
        params.insert("format".into(), json!(fmt));
    }
    if op == "wm.obj_export" {
        params.insert("path_mode".into(), json!("AUTO"));
    }
    params.insert("visible_only".into(), json!(true));
    let animation = op == "wm.obj_export"
        && call.kwargs.iter().any(|(key, value)| key.as_str() == "export_animation" && value.as_bool() == Some(true));
    params.insert("export_animations".into(), json!(animation));
    for (key, value) in call.kwargs {
        let key = key.as_str();
        match key {
            "filepath" => {
                params.insert("path".into(), filepath(op, value, what)?);
            }
            "export_selected_objects" => {
                params.insert("selected_only".into(), value.clone());
            }
            // The frame range only applies to an animation export.
            "export_animation" | "start_frame" | "end_frame" if op == "wm.obj_export" => {
                let bound = if key == "start_frame" { "frame_start" } else { "frame_end" };
                if animation && key != "export_animation" && value.as_i64() != Some(i64::from(i32::MIN))
                    && value.as_i64() != Some(i64::from(i32::MAX))
                {
                    params.insert(bound.into(), value.clone());
                }
            }
            "filter_glob" => {}
            key if file_browser_key(key) => {}
            key if SHARED.contains(&key) || own.contains(&key) => {
                params.insert(key.into(), value.clone());
            }
            _ => return Err(unknown_keyword(op, key)),
        }
    }
    let extra: Vec<&str> = SHARED
        .iter()
        .chain(own)
        .copied()
        .chain(["visible_only", "selected_only", "export_animations", "frame_start", "frame_end"])
        .collect();
    run_extra(call, op, "asset.export", params, what, &extra)
}

/// Generic `wm.<fmt>_export` handler delegating to `asset.export`.
fn wm_export(
    call: &mut HostIoCall<'_>,
    op: &str,
    format: Option<&str>,
    what: &str,
) -> Result<Value, CommandError> {
    const EXTRA: &[&str] = &["ascii","ascii_format","global_scale","forward_axis","up_axis","use_scene_unit",
        "export_uv","export_uvmaps","export_normals","export_colors","export_materials","export_mesh_colors","path_mode",
        "visible_only","collection","root_prim_path","export_custom_properties","author_blender_name",
        "meters_per_unit","convert_scene_units","export_meshes","export_lights","export_cameras","export_curves",
        "export_points","export_shapekeys","export_armatures","export_subdivision","triangulate_meshes",
        "quad_method","ngon_method","convert_orientation","export_global_forward_selection",
        "export_global_up_selection","relative_paths","export_textures_mode",
        "allow_unicode","custom_properties_namespace","accessibility_label","accessibility_description","export_volumes","only_deform_bones","rename_uvmaps","merge_parent_xform","xform_op_mode","generate_preview_surface","generate_materialx_network","convert_world_material","export_textures","overwrite_textures","usdz_downscale_size","usdz_downscale_custom_size","incremental_frames","export_hair","evaluation_mode","use_instancing"];
    if matches!(op, "wm.obj_export" | "wm.stl_export" | "wm.ply_export") {
        return mesh_export_operator(call, op, format, what);
    }
    let mut params = Map::new();
    if let Some(fmt) = format {
        params.insert("format".into(), json!(fmt));
    }
    if op == "wm.usd_export" {
        params.insert("visible_only".into(), json!(true));
    }
    for (key, value) in call.kwargs {
        match key.as_str() {
            "filepath" => {
                params.insert("path".into(), filepath(op, value, what)?);
            }
            "export_selected_objects" | "selected_objects_only" | "use_selection" => {
                params.insert("selected_only".into(), value.clone());
            }
            "apply_modifiers" | "use_mesh_modifiers" => {
                params.insert("apply_modifiers".into(), value.clone());
            }
            "export_animation" | "export_animations" => {
                params.insert("export_animations".into(), value.clone());
            }
            "ascii_format" | "ascii" => {
                params.insert("ascii_format".into(), value.clone());
            }
            "start_frame" | "frame_start" => {
                params.insert("frame_start".into(), value.clone());
            }
            "end_frame" | "frame_end" => {
                params.insert("frame_end".into(), value.clone());
            }
            key if EXTRA.contains(&key) => {params.insert(key.into(),value.clone());}
            _ => {}
        }
    }
    run_extra(call, op, "asset.export", params, what, EXTRA)
}

pub(crate) fn wm_ply_import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_import(call, "wm.ply_import", "the .ply to read")
}
pub(crate) fn wm_ply_export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_export(call, "wm.ply_export", None, "the .ply to write")
}
pub(crate) fn wm_obj_import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_import(call, "wm.obj_import", "the .obj to read")
}
pub(crate) fn wm_obj_export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_export(call, "wm.obj_export", Some("OBJ"), "the .obj to write")
}
pub(crate) fn wm_stl_import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_import(call, "wm.stl_import", "the .stl to read")
}
pub(crate) fn wm_stl_export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_export(call, "wm.stl_export", Some("STL"), "the .stl to write")
}
pub(crate) fn wm_fbx_import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    fbx_import(call, "wm.fbx_import", false)
}
pub(crate) fn wm_fbx_export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    export_scene_fbx(call)
}
pub(crate) fn wm_usd_import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_import(call, "wm.usd_import", "the .usd/.usda to read")
}
pub(crate) fn wm_usd_export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    wm_export(call, "wm.usd_export", Some("USD"), "the .usd/.usda to write")
}

#[path = "asset_operators/alembic.rs"]
mod alembic;
pub(crate) use alembic::{wm_alembic_export, wm_alembic_import};

fn library_type(group: &str) -> Option<&'static str> {
    Some(match group {
        "Action" => "actions",
        "Armature" => "armatures",
        "Brush" => "brushes",
        "Camera" => "cameras",
        "CacheFile" => "cache_files",
        "Collection" | "Group" => "collections",
        "Curve" => "curves",
        "Curves" => "hair_curves",
        "Font" | "VectorFont" => "fonts",
        "GreasePencil" | "Grease Pencil" => "grease_pencils",
        "Image" => "images",
        "Lattice" => "lattices",
        "Light" | "Lamp" => "lights",
        "LightProbe" => "lightprobes",
        "LineStyle" | "FreestyleLineStyle" => "linestyles",
        "Mask" => "masks",
        "Material" => "materials",
        "Mesh" => "meshes",
        "Metaball" | "MetaBall" => "metaballs",
        "MovieClip" => "movieclips",
        "NodeTree" => "node_groups",
        "Object" => "objects",
        "PaintCurve" => "paint_curves",
        "Palette" => "palettes",
        "ParticleSettings" => "particles",
        "PointCloud" => "pointclouds",
        "Scene" => "scenes",
        "Screen" => "screens",
        "Sound" => "sounds",
        "Speaker" => "speakers",
        "Text" => "texts",
        "Texture" => "textures",
        "Volume" => "volumes",
        "WorkSpace" | "Workspace" => "workspaces",
        "World" => "worlds",
        _ => return None,
    })
}

fn wm_library(call: &mut HostIoCall<'_>, link: bool) -> Result<Value, CommandError> {
    let op = if link { "wm.link" } else { "wm.append" };
    let kwargs = call.kwargs;
    let invalid = |why: &str| CommandError::new(ErrorCode::ValidationError, format!("{op}: {why}"));
    let boolean = |key: &str, default| kwargs.get(key).map_or(Ok(default), |v| v.as_bool()
        .ok_or_else(|| invalid(&format!("'{key}' must be a boolean"))));
    for (key, value) in kwargs {
        match key.as_str() {
            "filepath" | "directory" | "filename" | "files" | "relative_path" | "link" | "pack" |
            "autoselect" | "instance_collections" | "instance_object_data" | "active_collection" |
            "do_reuse_local_id" | "set_fake" | "clear_asset_data" | "use_recursive" => {}
            key if file_browser_key(key) => {}
            _ => return Err(unknown_keyword(op, key)),
        }
        if matches!(key.as_str(), "filepath" | "directory" | "filename") && !value.is_string() {
            return Err(invalid(&format!("'{key}' must be a string")));
        }
    }
    if boolean("link", link)? != link {
        return Err(invalid("call wm.link to link and wm.append to append"));
    }
    let raw = kwargs.get("directory").and_then(Value::as_str).filter(|p| !p.is_empty())
        .or_else(|| kwargs.get("filepath").and_then(Value::as_str))
        .ok_or_else(|| invalid("expected directory or filepath"))?;
    let normalized = raw.replace('\\', "/");
    let marker = normalized.to_ascii_lowercase().rfind(".blend/")
        .ok_or_else(|| invalid("expected a path ending in .blend/DataBlockType/Name or .blend/DataBlockType/"))?;
    let path = crate::expand_path(&normalized[..marker + 6], &call.engine.file_path())?;
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    use crate::native_assets_ops::files::FileHost;
    let path = files.source(std::path::Path::new(&path))?;
    let (group, tail) = normalized[marker + 7..].split_once('/')
        .unwrap_or((&normalized[marker + 7..], ""));
    let group = library_type(group)
        .ok_or_else(|| invalid("unknown Blender data-block type in library path"))?;
    if link && matches!(group, "screens" | "workspaces") {
        return Err(invalid("screens and workspaces can be appended but not linked"));
    }
    let names = if let Some(files) = kwargs.get("files") {
        files.as_array().ok_or_else(|| invalid("'files' must be an array"))?.iter()
            .map(|file| file["name"].as_str().filter(|name| !name.is_empty())
                .ok_or_else(|| invalid("each file needs a name")))
            .collect::<Result<Vec<_>, _>>()?
    } else {
        vec![kwargs.get("filename").and_then(Value::as_str).filter(|name| !name.is_empty())
            .or_else(|| (!tail.is_empty()).then_some(tail))
            .ok_or_else(|| invalid("expected at least one data-block name"))?]
    };
    let mut datablocks = Map::new();
    datablocks.insert(group.into(), json!(names));
    let placement = if boolean("instance_collections", link)? { "instance" } else { "scene" };
    let payload = json!({
        "path": path.to_string_lossy(),
        "datablocks": datablocks,
        "link": link,
        "pack": boolean("pack", false)?,
        "relative": boolean("relative_path", true)?,
        "reuse_local": boolean("do_reuse_local_id", false)?,
        "recursive": boolean("use_recursive", true)?,
        "placement": placement,
        "collection": call.overrides["collection"],
        "set_fake": boolean("set_fake", false)?,
        "autoselect": boolean("autoselect", true)?,
        "active_collection": boolean("active_collection", true)?,
        "instance_object_data": boolean("instance_object_data", true)?,
        "clear_asset_data": boolean("clear_asset_data", false)?,
        "require_all": true,
    });
    native_assets_ops::library::library_json(call.engine, &files, "load", &payload)?;
    Ok(json!({"status":"FINISHED"}))
}

pub(crate) fn wm_link(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> { wm_library(call, true) }
pub(crate) fn wm_append(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> { wm_library(call, false) }

pub(crate) fn wm_lib_reload(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    use crate::native_assets_ops::files::FileHost;
    use std::path::Path;
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let requested = call.kwargs.get("filepath").and_then(Value::as_str)
        .map(|path| crate::expand_path(path, &call.engine.file_path()))
        .transpose()?
        .map(|path| files.source(Path::new(&path))).transpose()?;
    let name = call.kwargs.get("library").or_else(|| call.overrides.get("library")).and_then(Value::as_str);
    let kind = ba_core::dom::Kind::Library;
    let handle = if let Some(name) = name {
        call.engine.find(kind, name)?
    } else {
        call.engine.items(kind).into_iter().find(|&id| {
            call.engine.library_path(id).ok().zip(requested.as_ref())
                .is_some_and(|(path, requested)| Path::new(&path) == requested)
        }).ok_or_else(|| CommandError::new(ErrorCode::ValidationError,
            "wm.lib_reload: pass the existing Library by name or filepath"))?
    };
    if requested.as_ref().is_some_and(|path| {
        call.engine.library_path(handle).ok().is_none_or(|old| Path::new(&old) != path)
    }) {
        return Err(CommandError::new(ErrorCode::ValidationError,
            "wm.lib_reload cannot relocate a Library; filepath must match the existing link"));
    }
    call.engine.library_reload(handle, |path| native_assets_ops::library::read_library_file(&files, path))?;
    Ok(json!({"status":"FINISHED"}))
}

fn override_object(
    engine: &ba_core::dom::NativeEngine, active: &Value,
) -> Option<ba_core::dom::Handle> {
    let object = engine.library_id(active.as_str()?).ok()?;
    object_make_override_poll(engine, Some(object)).then_some(object)
}

pub(crate) fn object_make_override_poll(
    engine: &ba_core::dom::NativeEngine, active: Option<ba_core::dom::Handle>,
) -> bool {
    active.is_some_and(|object| {
        let Ok(record) = engine.value(object) else { return false };
        record.ptr("id.lib") != 0 || record.ptr("id.override_library") != 0
            || engine.ptr(object, "instance_collection").ok().flatten()
                .and_then(|collection| engine.value(collection).ok())
                .is_some_and(|collection| collection.ptr("id.lib") != 0)
    })
}

fn directly_placed_object(
    engine: &ba_core::dom::NativeEngine,
    object: ba_core::dom::Handle,
) -> Result<bool, ba_core::dom::ShimError> {
    use ba_core::dom::Kind;
    for collection in engine.items(Kind::Collection) {
        if engine.value(collection)?.ptr("id.lib") == 0
            && engine.collection_items(collection, "objects")?.contains(&object)
        {
            return Ok(true);
        }
    }
    for scene in engine.items(Kind::Scene) {
        if engine.value(scene)?.ptr("id.lib") == 0
            && let Some(master) = engine.ptr(scene, "collection")?
            && engine.collection_items(master, "objects")?.contains(&object)
        {
            return Ok(true);
        }
    }
    Ok(false)
}

pub(crate) fn object_make_override(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    const OP: &str = "object.make_override_library";
    if let Some(key) = call.kwargs.keys().find(|&key| key != "collection") {
        return Err(unknown_keyword(OP, key));
    }
    let collection = call.kwargs.get("collection").map(|value| {
        value.as_i64().and_then(|number| i32::try_from(number).ok()).map(|number| u64::from(number as u32))
            .ok_or_else(|| CommandError::new(ErrorCode::ValidationError,
                "Converting py args to operator properties: collection expected an int type")
                .with_details(json!({"op": OP, "unsupported": "collection"})))
    }).transpose()?.unwrap_or(0);
    let object = override_object(call.engine, &call.overrides["active"])
        .ok_or_else(|| CommandError::new(ErrorCode::ValidationError,
            "object.make_override_library: select a linked object or collection instance"))?;
    let selected = call.overrides["selected"].as_array().into_iter().flatten()
        .filter_map(|value| call.engine.library_id(value.as_str()?).ok()).collect::<Vec<_>>();
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    call.engine.transaction(|engine| {
        for &selected in &selected {
            let record = engine.value(selected)?;
            if record.ptr("id.lib") == 0 && record.ptr("id.override_library") != 0 {
                engine.library_override_editable(selected)?;
            }
        }
        if engine.value(object)?.ptr("id.override_library") != 0 {
            return Ok(());
        }
        let instance = engine.value(object)?.ptr("id.lib") == 0;
        let root = if instance {
            engine.ptr(object, "instance_collection")?
                .ok_or_else(|| ba_core::dom::ShimError::value("missing instance collection"))?
        } else if directly_placed_object(engine, object)? {
            object
        } else {
            engine.library_find_session_uid(collection, Some("GR"))
                .filter(|root| engine.value(*root).is_ok_and(|value| value.ptr("id.lib") != 0))
                .ok_or_else(|| ba_core::dom::ShimError::value(format!(
                    "Could not find an overridable root hierarchy for object '{}'",
                    engine.value(object).map_or("", |value| value.id_name())
                )))?
        };
        let editable = if instance {
            let mut arms = Vec::new();
            let mut collections = vec![root];
            let mut visited = std::collections::HashSet::new();
            while let Some(c) = collections.pop() {
                if !visited.insert(c.old()) {
                    continue;
                }
                for member in engine.collection_items(c, "objects")? {
                    if engine.value(member)?.follow("data").is_some_and(|data| data.ty() == "bArmature") {
                        arms.push(member);
                    }
                }
                collections.extend(engine.collection_items(c, "children")?);
            }
            arms
        } else {
            selected
        };
        let local = engine.library_derive(root, ba_blend::linker::Mode::Override, !instance, false, false,
            |path| native_assets_ops::library::read_library_file(&files, path))?;
        engine.library_set_hierarchy_editability(local, &editable)?;
        if instance {
            engine.library_replace_collection_instance(object, local)?;
        } else {
            engine.library_place_override(local)?;
            if root == object {
                engine.select(&[local], Some(local))?;
            }
        }
        engine.record_override_operations(false)?;
        Ok(())
    })?;
    Ok(json!({"status":"FINISHED"}))
}

pub(crate) fn file_pack_libraries(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    native_assets_ops::library::pack(call.engine, &files)?;
    Ok(json!({"status":"FINISHED"}))
}

pub(crate) fn file_unpack_libraries(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let mut files = SessionFiles::new(Journal::Run(&mut *call.files), Some(call.jail));
    let libraries = call.engine.items(ba_core::dom::Kind::Library);
    let method = call.kwargs.get("method").map_or(Some("USE_ORIGINAL"), Value::as_str)
        .ok_or_else(|| CommandError::new(ErrorCode::ValidationError, "unpack method must be a string"))?;
    native_assets_ops::library::unpack(call.engine, &mut files, &libraries, method)?;
    Ok(json!({"status":"FINISHED"}))
}
