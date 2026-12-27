use super::*;
use crate::{handlers::assets::{Journal, SessionFiles}, native_assets_ops::{self, NativeContext}};
use std::path::Path;

fn editable(e: &NativeEngine, collection: Handle) -> bool {
    e.value(collection).is_ok_and(|v| v.ty() == "Collection" && v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0)
}

pub(super) fn export_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    super::super::collection_author::io_collection(e, t).is_ok_and(|collection| editable(e, collection))
}

pub(super) fn import_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    super::super::collection_author::io_collection(e, t).is_ok_and(|collection| editable(e, collection)
        && e.collection_importer_path(collection).is_ok_and(|path| !path.is_empty()))
}

fn convert_options(r: &Run<'_>, slot: Handle, command: &str) -> Rna<Map<String, Value>> {
    let spec = ba_spec::SpecRegistry::find_command(command).ok_or_else(|| ShimError::missing(command))?;
    let mut params = Map::new();
    for key in r.engine.idprop_keys(slot)? {
        let native = match (command, key.as_str()) {
            (_, "filepath") => "path",
            ("asset.export", "use_mesh_modifiers" | "export_apply" | "apply_modifiers") => "apply_modifiers",
            ("asset.export", "export_animation" | "export_animations" | "bake_anim") => "export_animations",
            ("asset.export", "export_draco_mesh_compression_enable") => {
                if r.engine.idprop_get(slot, &key)?.as_bool() == Some(true) { params.insert("gltf_compression".into(), json!("draco")); }
                continue;
            }
            ("asset.export", "export_meshopt_compression_enable") => {
                if r.engine.idprop_get(slot, &key)?.as_bool() == Some(true) { params.insert("gltf_compression".into(), json!("meshopt")); }
                continue;
            }
            ("asset.export", "start_frame" | "frame_start") => "frame_start",
            ("asset.export", "end_frame" | "frame_end") => "frame_end",
            (_, key) => key,
        };
        if spec.params_schema["properties"].get(native).is_some() && !matches!(native, "objects" | "selected_only") {
            let mut value = r.engine.idprop_get(slot, &key)?;
            if spec.params_schema["properties"][native]["type"].as_str() == Some("boolean") && let Some(int) = value.as_i64() {
                value = json!(int != 0);
            }
            params.insert(native.into(), value);
        }
    }
    Ok(params)
}

fn extension(handler: &str) -> Option<&'static str> {
    match handler {
        "IO_FH_alembic" => Some("abc"), "IO_FH_fbx" => Some("fbx"), "IO_FH_gltf2" => Some("glb"),
        "IO_FH_obj" => Some("obj"), "IO_FH_ply" => Some("ply"), "IO_FH_stl" => Some("stl"),
        "IO_FH_usd" => Some("usd"), _ => None,
    }
}

fn exec_native(r: &mut Run<'_>, command: &str, params: Map<String, Value>) -> Rna<Value> {
    let mut files = SessionFiles::new(Journal::Run(r.commands.files()), Some(&r.jail));
    native_assets_ops::dispatch(&mut NativeContext { engine: &mut *r.engine, files: &mut files }, command, &Value::Object(params))
        .map_err(|error| ShimError::invalid(error.message))
}

fn export_slot(r: &mut Run<'_>, collection: Handle, slot: Handle, warnings: &mut Vec<String>) -> Rna<bool> {
    let record = r.engine.value(slot)?;
    let Some(extension) = extension(record.string("fh_idname")) else {
        warnings.push(format!("File handler '{}' not found", record.string("fh_idname")));
        return Ok(false);
    };
    let mut params = convert_options(r, slot, "asset.export")?;
    let name = r.engine.value(collection)?.id_name();
    let path = if let Some(path) = params.get("path").and_then(Value::as_str).filter(|p| !p.is_empty()) {
        if !Path::new(path).extension().is_some_and(|p| !p.is_empty()) { return Ok(false); }
        path.to_owned()
    } else {
        let ext = if extension == "glb" && r.engine.idprop_get(slot, "export_format").is_ok_and(|v| {
            v.as_str().is_some_and(|s| s.starts_with("GLTF"))
        }) { "gltf" } else { extension };
        let name = name.replace(['/', '\\'], "_");
        format!("//{name}.{ext}")
    };
    let objects = r.engine.collection_items(collection, "all_objects")?.into_iter()
        .map(|h| Ok(r.engine.value(h)?.id_name().to_owned())).collect::<Rna<Vec<_>>>()?;
    if objects.is_empty() { return Ok(false); }
    params.insert("objects".into(), json!(objects));
    params.insert("path".into(), json!(path));
    let result = exec_native(r, "asset.export", params)?;
    warnings.push(format!("Exported '{}'", result["path"].as_str().unwrap_or(&path)));
    Ok(true)
}

pub(super) fn export_one(r: &mut Run<'_>, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let collection = super::super::collection_author::io_collection(r.engine, t)?;
    let index = count(a, "index", 0, 0, i32::MAX as u32)?;
    let Some(slot) = r.engine.collection_items(collection, "exporters")?.get(index).copied() else { return Ok("CANCELLED"); };
    Ok(status(export_slot(r, collection, slot, warnings)?))
}

fn export_collection(r: &mut Run<'_>, collection: Handle, warnings: &mut Vec<String>) -> Rna<bool> {
    for slot in r.engine.collection_items(collection, "exporters")? {
        if !export_slot(r, collection, slot, warnings)? { return Ok(false); }
    }
    Ok(true)
}

pub(super) fn export_all(r: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let collection = super::super::collection_author::io_collection(r.engine, t)?;
    Ok(status(export_collection(r, collection, warnings)?))
}

pub(super) fn export_view_layer(r: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let root = r.engine.ptr(r.engine.view_layer()?, "layer_collection")?;
    let mut stack = root.into_iter().collect::<Vec<_>>();
    while let Some(layer) = stack.pop() {
        if r.engine.value(layer)?.int("flag") & (1 << 4) != 0 { continue; }
        let Some(collection) = r.engine.ptr(layer, "collection")? else { continue; };
        if !editable(r.engine, collection) { continue; }
        if !export_collection(r, collection, warnings)? { return Ok("CANCELLED"); }
        stack.extend(r.engine.collection_items(layer, "children")?.into_iter().rev());
    }
    Ok("FINISHED")
}

pub(super) fn import(r: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>, reload: bool) -> Rna<&'static str> {
    let collection = super::super::collection_author::io_collection(r.engine, t)?;
    let Some(slot) = r.engine.ptr(collection, "importer")? else { return Ok("CANCELLED"); };
    if extension(r.engine.value(slot)?.string("fh_idname")).is_none() { return Ok("CANCELLED"); }
    let Some(path) = convert_options(r, slot, "asset.import")?.get("path")
        .and_then(Value::as_str).filter(|p| !p.is_empty()).map(str::to_owned)
    else { return Ok("CANCELLED"); };
    if !Path::new(&path).extension().is_some_and(|extension| !extension.is_empty()) { return Ok("CANCELLED"); }
    if r.engine.collection_import_archive(collection)?.is_some() {
        if !reload { return Ok("CANCELLED"); }
        r.engine.collection_import_clear_archive(collection)?;
    }
    let before = r.engine.collection_import_ids();
    let selected = r.engine.selected_objects()?;
    let active = r.engine.active_object();
    let mut params = convert_options(r, slot, "asset.import")?;
    params.insert("set_frame_range".into(), json!(false));
    let result = exec_native(r, "asset.import", params)?;
    let path = result["path"].as_str().unwrap_or(&path);
    if !r.engine.collection_import_attach(collection, &before, path)? { return Ok("CANCELLED"); }
    r.engine.select(&selected, active)?;
    warnings.push(format!("Imported '{path}'"));
    Ok("FINISHED")
}
