use super::{
    CommandError, HostIoCall, Map, Value, filepath, json, run, unsupported,
};
use ba_protocol::ErrorCode;

const IMPORT: &[&str] = &[
    "scale",
    "set_frame_range",
    "validate_meshes",
    "always_add_cache_reader",
    "is_sequence",
    "relative_path",
];
const EXPORT: &[&str] = &[
    "start",
    "end",
    "xsamples",
    "gsamples",
    "sh_open",
    "sh_close",
    "flatten",
    "uvs",
    "packuv",
    "normals",
    "vcolors",
    "face_sets",
    "subdiv_schema",
    "apply_subdiv",
    "curves_as_mesh",
    "global_scale",
    "triangulate",
    "export_hair",
    "export_particles",
    "evaluation_mode",
    "visible_objects",
    "visible_objects_only",
    "collection",
    "orcos",
    "use_instancing",
    "export_custom_properties",
    "quad_method",
    "ngon_method",
];

pub(crate) fn wm_alembic_import(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let op = "wm.alembic_import";
    let what = "the .abc to read";
    let mut params = Map::new();
    let mut directory = None;
    let mut files = None;
    for (key, value) in call.kwargs {
        match key.as_str() {
            "filepath" => {
                params.insert("path".into(), abc_filepath(op, value, what)?);
            }
            "directory" => directory = value.as_str(),
            "files" => files = value.as_array(),
            "filter_glob" | "as_background_job" => {}
            k if IMPORT.contains(&k) => {
                params.insert(key.clone(), value.clone());
            }
            k => {
                return Err(unsupported(
                    op,
                    k,
                    "filepath, directory, files, scale, set_frame_range, validate_meshes, always_add_cache_reader, is_sequence, relative_path",
                ));
            }
        }
    }
    if let Some(files) = files.filter(|f| !f.is_empty()) {
        let directory = directory
            .filter(|s| !s.is_empty())
            .ok_or_else(|| filepath(op, &Value::Null, what).unwrap_err())?;
        let mut paths = Vec::with_capacity(files.len());
        for file in files {
            let name = file
                .get("name")
                .and_then(Value::as_str)
                .filter(|name| !name.is_empty() && !name.contains(['/', '\\']))
                .ok_or_else(|| {
                    unsupported(op, "files", "each file must have a .abc basename in name")
                })?;
            let path = std::path::Path::new(directory).join(name);
            paths.push(abc_filepath(op, &json!(path), what)?);
        }
        let before = call.engine.checkpoint();
        let mut out = json!({"status":"FINISHED","files":[],"objects":[],"warnings":[]});
        for path in paths {
            params.insert("path".into(), path.clone());
            match run(call, op, "asset.import", params.clone(), what) {
                Ok(r) => {
                    out["files"].as_array_mut().unwrap().push(path);
                    for key in ["objects", "warnings"] {
                        if let Some(items) = r[key].as_array() {
                            out[key]
                                .as_array_mut()
                                .unwrap()
                                .extend(items.iter().cloned());
                        }
                    }
                }
                Err(e) => {
                    call.engine.restore(&before)?;
                    return Err(e);
                }
            }
        }
        return Ok(out);
    }
    run(call, op, "asset.import", params, what)
}

pub(crate) fn wm_alembic_export(call: &mut HostIoCall<'_>) -> Result<Value, CommandError> {
    let op = "wm.alembic_export";
    let what = "the .abc to write";
    let mut params = Map::new();
    params.insert("format".into(), json!("ALEMBIC"));
    for (key, value) in call.kwargs {
        match key.as_str() {
            "filepath" => {
                params.insert("path".into(), abc_filepath(op, value, what)?);
            }
            "selected" => {
                params.insert("selected_only".into(), value.clone());
            }
            // Blender reads the scene range only when the dialog opens.
            "filter_glob" | "check_existing" | "as_background_job" | "init_scene_frame_range" => {}
            k if EXPORT.contains(&k) => {
                params.insert(key.clone(), value.clone());
            }
            k => {
                return Err(unsupported(
                    op,
                    k,
                    "filepath, start, end, xsamples, gsamples, selected, visible_objects_only, collection, flatten, uvs, packuv, normals, vcolors, orcos, face_sets, subdiv_schema, apply_subdiv, curves_as_mesh, use_instancing, global_scale, triangulate, quad_method, ngon_method, export_hair, export_particles, export_custom_properties, sh_open, sh_close, evaluation_mode",
                ));
            }
        }
    }
    run(call, op, "asset.export", params, what)
}
fn abc_filepath(op: &str, value: &Value, what: &str) -> Result<Value, CommandError> {
    let path = filepath(op, value, what)?;
    if path
        .as_str()
        .is_some_and(|p| p.to_ascii_lowercase().ends_with(".abc"))
    {
        return Ok(path);
    }
    Err(CommandError::new(
        ErrorCode::ValidationError,
        format!("Operator '{op}' requires a path ending in .abc"),
    ))
}
