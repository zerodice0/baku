//! Stage opens out of view. Only publish a new authoring head after its
//! re-encoded SDNA matches the source: lowering alone may omit modifiers,
//! animation, unsupported shader inputs or data blocks this host does not model.
use super::{fallback, write_atomic};
use anyhow::{Context, Result, anyhow};
use ba_commands::{
    HandlerRegistry, SessionState,
    handlers::{config, render},
    native_assets_ops::{self, NativeContext, files::DirectFiles},
    native_core_ops::NativeRegistry,
};
use ba_core::{
    blend_bridge,
    dom::{Kind, NativeEngine},
    studio,
};
use ba_native_script::{RawBlendDocument, Staged, execute};
use ba_spec::{ResetSpec, SpecRegistry};
use serde_json::{Value, json};
use std::{fs, path::Path, sync::LazyLock};
use tempfile::TempPath;

pub(super) fn can_open(p: &Value) -> bool {
    p["path"].as_str().is_some_and(|path| {
        Path::new(path).is_file() && path.to_ascii_lowercase().ends_with(".blend")
    }) && p.as_object().is_some_and(|m| {
        m.iter().all(|(k, v)| {
            k == "path"
                || (k == "read_only" && v.is_boolean())
                || (k == "run_scripts" && v == false)
                || (k == "load_ui" && v == true)
        })
    })
}

pub(super) fn temp_blend(dir: &Path) -> Result<TempPath> {
    Ok(tempfile::Builder::new()
        .suffix(".blend")
        .tempfile_in(dir)?
        .into_temp_path())
}

pub(super) fn checkpoint(dir: &Path) -> Result<TempPath> {
    Ok(checkpoint_impl(dir, false)?.0)
}

pub(super) fn checkpoint_with_selection(dir: &Path) -> Result<(TempPath, Value)> {
    checkpoint_impl(dir, true)
}

fn checkpoint_impl(dir: &Path, keep_stacks: bool) -> Result<(TempPath, Value)> {
    let mut draft = ba_native_script::open(dir)?;
    let (raw, _) = if keep_stacks {
        draft.blend_document_with_stacks_raw()?
    } else {
        draft.blend_document_raw()?
    };
    let state = select_staged(&mut draft, dir)?;
    let mut settings = state["settings"].clone();
    settings["placeholders"] = state["placeholders"].clone();
    Ok((write_private_export(raw, dir, &settings)?, state))
}

fn write_private_export(raw: RawBlendDocument, dir: &Path, settings: &Value) -> Result<TempPath> {
    let bytes = blend_bridge::studio_export(raw, settings, false)?;
    let tmp = temp_blend(dir)?;
    fs::write(&tmp, bytes)?;
    Ok(tmp)
}

/// Read the same checkpoint a hand-over would use, without publishing a head
/// or starting an actor. The template devices are not part of the draft.
pub(super) fn draft_engine(dir: &Path, gpu: bool) -> Result<(NativeEngine, Value, Value)> {
    let mut draft = ba_native_script::open(dir)?;
    let (raw, report) = draft.blend_document_with_stacks_raw()?;
    let state = select_staged(&mut draft, dir)?;
    let mut settings = state["settings"].clone();
    if let Some(fields) = settings.as_object_mut() {
        fields.remove("placeholders");
    }
    let bytes = blend_bridge::studio_export(raw, &settings, false)?;
    let path = settings["filepath"].as_str().unwrap_or_default().into();
    let mut engine = NativeEngine::from_bytes_at(&bytes, path, gpu)?;
    drop(bytes);
    engine.with_deferred_eval(|engine| {
        let scene = engine.active_scene()?;
        let camera = state["camera"].as_str().map(|name| engine.find(Kind::Object, name)).transpose()?;
        if engine.ptr(scene, "camera")? != camera {
            engine.set_ptr(scene, "camera", camera)?;
        }
        if let Some(placeholders) = state["placeholders"].as_array().filter(|names| !names.is_empty()) {
            for object in engine.items(Kind::Object) {
                let is_scaffold = engine.document().object(object.old()).is_some_and(|obj| {
                    placeholders.iter().any(|name| {
                        name == obj.name.as_str()
                            && (obj.name == "Camera" && obj.kind == "CAMERA"
                                || obj.name == "Light" && obj.kind == "LIGHT")
                    })
                });
                if is_scaffold {
                    engine.remove(object)?;
                }
            }
        }
        let active = state["active"].as_str().map(|name| engine.find(Kind::Object, name)).transpose()?;
        let selected = state["selected"].as_array().into_iter().flatten().filter_map(Value::as_str)
            .map(|name| engine.find(Kind::Object, name))
            .collect::<ba_core::dom::Result<Vec<_>>>()?;
        engine.select(&selected, active)?;
        if let Some(samples) = settings["samples"].as_i64() {
            engine.set_json(scene, "cycles.samples", json!(samples))?;
        }
        if let Some(device @ ("CPU" | "GPU")) = settings["device"].as_str() {
            engine.set_json(scene, "cycles.device", json!(device))?;
        }
        for (key, value) in [
            ("render.film_transparent", &state["render"]["film_transparent"]),
            ("render.image_settings.file_format", &state["render"]["file_format"]),
            ("render.image_settings.color_mode", &state["render"]["color_mode"]),
        ] {
            if !value.is_null() {
                engine.set_json(scene, key, value.clone())?;
            }
        }
        Ok(())
    })?;
    engine.flush_deferred_eval()?;
    Ok((engine, state, report))
}

fn report_draft(mut value: Value, report: Value, revision: bool) -> Value {
    if value["engine"].is_null() {
        value["engine"] = json!("ba-core");
    }
    if revision {
        value["revision"] = report["revision"].clone();
    }
    if let Some(warnings) = report["warnings"].as_array() {
        if !value["warnings"].is_array() {
            value["warnings"] = json!([]);
        }
        let output = value["warnings"].as_array_mut().unwrap();
        for warning in warnings {
            if !output.contains(warning) {
                output.push(warning.clone());
            }
        }
    }
    value
}

pub(super) fn asset_export(dir: &Path, p: &Value) -> Result<Value> {
    let specs = SpecRegistry::load_all();
    let admitted = HandlerRegistry::shared().admit("asset.export", p, &specs)?;
    let (mut engine, _, report) = draft_engine(dir, false)?;
    let mut params = admitted.params().clone();
    ba_commands::expand_path_params("asset.export", &mut params, &engine.file_path())?;
    let value = native_assets_ops::dispatch(
        &mut NativeContext { engine: &mut engine, files: &mut DirectFiles },
        "asset.export",
        &params,
    )?;
    Ok(report_draft(value, report, true))
}

pub(super) fn query(dir: &Path, cmd: &str, p: &Value) -> Result<Value> {
    static REGISTRY: LazyLock<NativeRegistry> = LazyLock::new(NativeRegistry::new);
    let specs = SpecRegistry::load_all();
    let admitted = REGISTRY.admit(cmd, p, &specs)?;
    if specs.get(cmd).is_some_and(|spec| spec.writes_scene(admitted.params())) {
        return Err(fallback(format!("{cmd} with these options writes new scene data")));
    }
    let (mut engine, _, report) = draft_engine(dir, false)?;
    let value = REGISTRY.run(
        &admitted,
        &mut engine,
        &mut SessionState::new("shape-query"),
        &mut ba_protocol::BaConfig::default(),
        &specs,
    )?;
    Ok(report_draft(value, report, true))
}

const FRAME_OUTPUT: &str = "frame-output";

pub(super) fn render_frame(dir: &Path, p: &Value) -> Result<Value> {
    let registry = HandlerRegistry::shared();
    let specs = SpecRegistry::load_all();
    let admitted = registry.admit("render.frame", p, &specs)?;
    let (mut config, _) = config::load_config();
    let gpu = admitted.params()["device"] != "CPU"
        && config.gpu_decision(ba_protocol::platform::usable_gpu_device).enabled;
    let (mut engine, state, report) = draft_engine(dir, gpu)?;
    let (mut params, camera) =
        render_parameters("render.frame", admitted.params(), &state, &state["settings"]);
    if params["denoise"].is_null()
        && let Some(denoise) = state["cycles"]["use_denoising"].as_bool()
    {
        params["denoise"] = json!(denoise);
    }
    if p["path"].as_str().is_none_or(|path| path.contains('#'))
        || p["view_layer"].is_string()
        || p["all_view_layers"] == true
        || state["render"]["film_transparent"] == true
        || state["render"]["color_mode"].as_str().is_some_and(|mode| mode != "RGBA")
        || p["file_format"].is_null() && state["render"]["file_format"].as_str().is_some_and(|format| format != "PNG")
        || p["engine"].is_null() && state["engine"].as_str().is_some_and(|engine| engine != "CYCLES")
        || render::requires_full_frame_pipeline(&engine)
        || super::frame::check_options("render.frame", &params, camera.as_ref()).is_err()
        || camera.as_ref().is_none_or(|meta| meta.auto_selected)
    {
        // Keep automatic files and preview attachments alive for the named session.
        let mut state = SessionState::new("shape-render");
        state.scratch_dir = dir.join(FRAME_OUTPUT);
        fs::create_dir_all(&state.scratch_dir)?;
        if gpu && params["device"] != "CPU" {
            render::init_cycles_device(&mut engine, &config);
        }
        let value = registry.run(&admitted, &mut engine, &mut state, &mut config, &specs)?;
        return Ok(report_draft(value, report, false));
    }

    ba_commands::expand_path_params("render.frame", &mut params, &engine.file_path())?;
    let binary = super::run_worker()?;
    let blend = temp_blend(dir)?;
    fs::write(&blend, engine.exact_save())?;
    Ok(report_draft(
        super::warm::run(dir, &binary, &blend, "render.frame", params, camera)?,
        report,
        false,
    ))
}

pub(super) fn render_job(
    dir: &Path,
    cmd: &str,
    p: &Value,
) -> Result<(TempPath, Value, Option<super::warm::CameraMeta>)> {
    render_job_staged(&mut ba_native_script::open(dir)?, dir, cmd, p)
}

pub(super) fn render_job_staged(
    staged: &mut Staged,
    settings_dir: &Path,
    cmd: &str,
    p: &Value,
) -> Result<(TempPath, Value, Option<super::warm::CameraMeta>)> {
    let (raw, _) = staged.blend_document_raw()?;
    let mut state = select_staged(staged, settings_dir)?;
    let settings = state["settings"].take();
    finish_render_job(raw, settings_dir, cmd, p, state, settings)
}

pub(super) fn render_job_with_selection(
    staged: &mut Staged,
    settings_dir: &Path,
    cmd: &str,
    p: &Value,
    state: Value,
) -> Result<(TempPath, Value, Option<super::warm::CameraMeta>)> {
    let (raw, _) = staged.blend_document_raw()?;
    finish_render_job(raw, settings_dir, cmd, p, state, settings(settings_dir)?)
}

fn finish_render_job(
    raw: RawBlendDocument,
    settings_dir: &Path,
    cmd: &str,
    p: &Value,
    state: Value,
    mut settings: Value,
) -> Result<(TempPath, Value, Option<super::warm::CameraMeta>)> {
    if state["placeholders"]
        .as_array()
        .is_some_and(|v| v.iter().any(|s| s == "Camera"))
    {
        return Err(fallback(
            "a render without an authored camera requires ba-daemon",
        ));
    }
    if p["engine"].is_null()
        && state["engine"]
            .as_str()
            .is_some_and(|engine| engine != "CYCLES")
    {
        return Err(fallback(format!(
            "{cmd} engine {} requires ba-daemon",
            state["engine"]
        )));
    }
    settings["placeholders"] = state["placeholders"].clone();
    let tmp = write_private_export(raw, settings_dir, &settings)?;
    let (params, camera) = render_parameters(cmd, p, &state, &settings);
    Ok((tmp, params, camera))
}

fn render_parameters(
    cmd: &str,
    p: &Value,
    state: &Value,
    settings: &Value,
) -> (Value, Option<super::warm::CameraMeta>) {
    let mut params = p.clone();
    let render = &state["render"];
    for key in ["width", "height"] {
        if params[key].is_null() {
            if settings[key].as_i64().is_some_and(|n| n > 0) {
                params[key] = settings[key].clone();
            } else if render[key].as_i64().is_some_and(|n| n > 0) {
                params[key] = render[key].clone();
            }
        }
    }
    if params["samples"].is_null() {
        if settings["samples"].as_i64().is_some_and(|n| n > 0) {
            params["samples"] = settings["samples"].clone();
        } else if state["cycles"]["samples"].as_i64().is_some_and(|n| n > 0) {
            params["samples"] = state["cycles"]["samples"].clone();
        }
    }
    if params["device"].is_null()
        && let Some(device) = settings["device"].as_str().or_else(|| state["cycles"]["device"].as_str())
    {
        params["device"] = json!(device);
    }
    if params["percentage"].is_null() {
        let override_size =
            cmd == "render.frame" && (!p["width"].is_null() || !p["height"].is_null());
        if override_size {
            params["percentage"] = json!(100);
        } else if render["percentage"].as_i64().is_some_and(|n| n > 0) {
            params["percentage"] = render["percentage"].clone();
        }
    }
    if cmd == "render.frame" {
        if params["frame"].is_null() && !render["frame"].is_null() {
            params["frame"] = render["frame"].clone();
        }
    } else {
        for key in ["frame_start", "frame_end"] {
            if params[key].is_null() && !render[key].is_null() {
                params[key] = render[key].clone();
            }
        }
    }
    let scene_path = settings["filepath"]
        .as_str()
        .and_then(ba_core::cam_sidecar::normalize_scene_path);
    let camera = if let Some(name) = state["camera"].as_str() {
        Some(super::warm::CameraMeta {
            name: name.to_owned(),
            source: "scene".into(),
            auto_selected: false,
            scene_path,
        })
    } else {
        state["cameras"]
            .as_array()
            .and_then(|list| list.first())
            .and_then(Value::as_str)
            .map(|name| super::warm::CameraMeta {
                name: name.to_owned(),
                source: "override".into(),
                auto_selected: true,
                scene_path,
            })
    };
    (params, camera)
}

pub(super) fn open(dir: &Path, p: &Value) -> Result<Value> {
    if !can_open(p) {
        return Err(fallback(
            "session.open requires ba-daemon (NativeDocument)",
        ));
    }
    let path = std::path::absolute(p["path"].as_str().context("missing path")?)?;
    // An explicit read-only open needs no editable SDNA round trip. Pin the
    // evaluated frame, including linked data, for subsequent native exports.
    if p["read_only"] == true {
        let result = execute(dir, "session.open", &json!({"path":path}))?;
        let mut settings =
            json!({"filepath":path,"read_only":true,"clean_revision":result["revision"]});
        if let Some(warnings) = result.get("warnings") {
            settings["export_warnings"] = warnings.clone();
        }
        write_atomic(&dir.join("settings.json"), &serde_json::to_vec(&settings)?)?;
        return Ok(result);
    }
    let draft = tempfile::tempdir_in(dir)?;
    // Keep the revision monotone even when replacing a populated document.
    let head = dir.join("scene.bin");
    if head.try_exists()? {
        ba_native_script::fork(dir, draft.path())?;
        if settings(dir)?["read_only"] == true {
            execute(draft.path(), "session.reset", &json!({}))?;
        }
    }
    let load = || -> Result<(Value, Value)> {
        let (params, source) = studio::import(&path)?;
        let mut staged = ba_native_script::stage(
            draft.path(),
            None,
            "script.run",
            &json!({"code":studio::IMPORT_SCRIPT,"params":params}),
        )?;
        let (raw, _) = staged.blend_document_raw()?;
        let settings = source.settings()?;
        let bytes = blend_bridge::studio_export(raw, &settings, false)?;
        anyhow::ensure!(
            source.equivalent(&bytes)?,
            "authoring round trip would change the file's data"
        );
        let info = staged.take_reply();
        staged.commit()?;
        Ok((info, settings))
    };
    let (info, mut settings) = load().map_err(|e| {
        fallback(format!(
            "session.open requires ba-daemon (NativeDocument: {e:#})"
        ))
    })?;
    settings["filepath"] = json!(path);
    settings["clean_revision"] = info["revision"].clone();
    ba_native_script::fork(draft.path(), dir)?;
    write_atomic(&dir.join("settings.json"), &serde_json::to_vec(&settings)?)?;
    Ok(
        json!({"object_count":info["entities"],"path":path,"dirty":false,"revision":info["revision"]}),
    )
}

pub(super) fn save(dir: &Path, p: &Value) -> Result<Value> {
    let Some(path) = p["path"]
        .as_str()
        .filter(|path| path.to_ascii_lowercase().ends_with(".blend"))
    else {
        return Err(fallback(
            "session.save to a file other than .blend requires ba-daemon",
        ));
    };
    let path = std::path::absolute(path)?;
    let mut staged = ba_native_script::open(dir)?;
    let (raw, mut result) = staged.blend_document_with_stacks_raw()?;
    let mut state = select_staged(&mut staged, dir)?;
    let mut settings = state["settings"].take();
    settings["placeholders"] = state["placeholders"].take();
    let bytes = blend_bridge::studio_export(raw, &settings, p["compress"] == true)?;
    fs::create_dir_all(path.parent().context("missing parent directory")?)?;
    write_atomic(&path, &bytes)?;
    if p["copy"] != true {
        settings.as_object_mut().unwrap().remove("placeholders");
        settings["filepath"] = json!(path);
        settings["clean_revision"] = result["revision"].clone();
        write_atomic(&dir.join("settings.json"), &serde_json::to_vec(&settings)?)?;
    }
    result["path"] = json!(path);
    result["bytes"] = json!(bytes.len());
    Ok(result)
}

/// The objects a checkpoint restores to: what its file holds, less the
/// placeholders [`RESTORE_SELECTION`] removes. The evaluated scene does not
/// count an armature, so its entity count will not do.
pub(super) fn object_count(checkpoint: &Path, state: &Value) -> Result<usize> {
    let engine = NativeEngine::open(checkpoint).map_err(|e| anyhow!("{}", e.message))?;
    let placeholders = state["placeholders"].as_array().map_or(0, Vec::len);
    Ok(engine.items(Kind::Object).len().saturating_sub(placeholders))
}

/// `export.glb`. An armature lives only in the document's `.blend` form, so a
/// rigged scene is exported from that form by the writer that carries skins.
pub(super) fn export_glb(dir: &Path, p: &Value) -> Result<Value> {
    let Some(mut staged) = ba_native_script::open_rigged(dir)? else {
        let mut report = execute(dir, "export.glb", p)?;
        let mut state = settings(dir)?;
        if state["read_only"] == true && state["clean_revision"] == report["revision"] {
            let warnings = state["export_warnings"].take();
            if warnings.is_array() {
                report["warnings"] = warnings;
            }
        }
        return Ok(report);
    };
    let (raw, _) = staged.blend_document_raw()?;
    let mut state = select_staged(&mut staged, dir)?;
    let mut settings = state["settings"].take();
    settings["placeholders"] = state["placeholders"].take();
    let bytes = blend_bridge::studio_export(raw, &settings, false)?;
    let mut engine = NativeEngine::from_bytes(&bytes).map_err(|e| anyhow!("{}", e.message))?;
    let mut params = p.clone();
    for (placeholder, option) in [("Camera", "export_cameras"), ("Light", "export_lights")] {
        let stands_in = settings["placeholders"]
            .as_array()
            .is_some_and(|names| names.iter().any(|name| name == placeholder));
        if stands_in {
            params[option] = json!(false);
        }
    }
    let handler = native_assets_ops::handler("export.glb").context("export.glb has no handler")?;
    Ok(handler(
        &mut NativeContext {
            engine: &mut engine,
            files: &mut DirectFiles,
        },
        &params,
    )?)
}

pub(super) fn reset(dir: &Path, p: &Value) -> Result<Value> {
    let settings = ResetSpec::from_params(p);
    if settings.clear_snapshots {
        return Err(fallback("clear_snapshots requires ba-daemon"));
    }
    if settings.factory_startup {
        return Err(fallback("factory_startup requires ba-daemon"));
    }
    let info = execute(dir, "session.reset", &json!({}))?;
    let mut params = p.clone();
    params["clean_revision"] = info["revision"].clone();
    write_atomic(&dir.join("settings.json"), &serde_json::to_vec(&params)?)?;
    let mut result = settings.result();
    result["revision"] = info["revision"].clone();
    result["engine"] = json!("ba-core");
    Ok(result)
}

fn clear_settings(dir: &Path) -> Result<()> {
    let settings = dir.join("settings.json");
    if settings.try_exists()? {
        fs::remove_file(settings)?;
    }
    Ok(())
}

/// Ends a session served in this process.
pub(super) fn close(dir: &Path) -> Result<()> {
    retire(dir)?;
    super::store::release(dir)
}

/// Removes the in-process document; the store's owner record is not touched.
pub(super) fn retire(dir: &Path) -> Result<()> {
    let head = dir.join("scene.bin");
    if head.try_exists()? {
        fs::remove_file(head)?;
    }
    let frames = dir.join(FRAME_OUTPUT);
    if frames.try_exists()? {
        fs::remove_dir_all(frames)?;
    }
    clear_settings(dir)
}

pub(super) fn settings(dir: &Path) -> Result<Value> {
    let path = dir.join("settings.json");
    if path.try_exists()? {
        Ok(serde_json::from_slice(&fs::read(path)?)?)
    } else {
        Ok(json!({}))
    }
}

pub(crate) const RENDER_SELECTION: &str = r#"(() => {
    const objects=Array.from(C.scene.objects);
    const cameras=objects.filter(o=>o.type==="CAMERA").map(o=>o.name).sort();
    const render=C.scene.render, cycles=C.scene.cycles;
    return {active:C.active_object?.name ?? null,
            selected:C.selected_objects.map(o=>o.name),
            camera:C.scene.camera?.name ?? null,
            cameras,
            render:{width:render.resolution_x,height:render.resolution_y,
                    percentage:render.resolution_percentage, film_transparent:render.film_transparent,
                    file_format:render.image_settings?.file_format??"PNG",
                    color_mode:render.image_settings?.color_mode??"RGBA",
                    frame:C.scene.frame_current,frame_start:C.scene.frame_start,frame_end:C.scene.frame_end},
            engine:render.engine,
            cycles:{samples:cycles.samples,device:cycles.device,
                    use_denoising:cycles.use_denoising,max_bounces:cycles.max_bounces},
            placeholders:[...(cameras.length === 0 ? ["Camera"] : []),
                          ...(objects.some(o=>o.type==="LIGHT") ? [] : ["Light"])]};
})()"#;

fn select_staged(staged: &mut Staged, dir: &Path) -> Result<Value> {
    let mut info = staged.run("script.run", &json!({"code":format!("return {RENDER_SELECTION};")}))?;
    let mut state = info["result"].take();
    state["entities"] = info["entities"].take();
    state["revision"] = info["revision"].take();
    state["settings"] = settings(dir)?;
    Ok(state)
}

// The typed studio writer emits a default camera and light even when
// absent from the draft, and sets the camera active. Undo that scaffolding
// before running the first user command on the new owner.
pub(super) const RESTORE_SELECTION: &str = r#"
for (const name of params.placeholders)
    D.objects.remove(D.objects.get(name),{do_unlink:true});
if(params.engine) C.scene.render.engine=params.engine;
if(params.cycles){
    C.scene.cycles.samples=params.cycles.samples;
    C.scene.cycles.device=params.cycles.device;
    C.scene.cycles.use_denoising=params.cycles.use_denoising;
    C.scene.cycles.max_bounces=params.cycles.max_bounces;
}
if(params.camera!==undefined) C.scene.camera=params.camera===null ? null : D.objects.get(params.camera);
const target=params.active===null ? null : D.objects.get(params.active);
if(params.active!==null && !target) throw new Error("missing active object");
C.view_layer.objects.active=target;
if(params.selected) {
    for(const object of C.scene.objects) object.select_set(params.selected.includes(object.name));
} else if(target) target.select_set(true);
if(params.use_gpu) C.scene.cycles.device="GPU";
return Array.from(D.objects).length;
"#;

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_session_save_preserves_render_settings() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path();
        execute(dir, "script.run", &json!({"code":r#"
            ba.shape.box(1, 1, 1).put("Subject");
        "#}))?;
        let path = dir.join("default.blend");
        save(dir, &json!({"path":path,"copy":true}))?;
        let engine = NativeEngine::open(path)?;
        assert_eq!(engine.get_json(engine.active_scene()?, "render.engine")?, "CYCLES");
        execute(dir, "script.run", &json!({"code":r#"
            const s = C.scene;
            s.render.engine = "CYCLES";
            s.render.resolution_x = 160;
            s.render.resolution_y = 96;
            s.render.resolution_percentage = 75;
            s.frame_start = 2;
            s.frame_end = 9;
            s.frame_set(3);
            s.cycles.samples = 17;
            s.cycles.use_denoising = false;
            s.cycles.max_bounces = 6;
            s.cycles.use_adaptive_sampling = false;
            s.cycles.adaptive_threshold = 0.025;
            s.cycles.adaptive_min_samples = 3;
            s.view_settings.view_transform = "AgX";
            s.view_settings.look = "AgX - Medium High Contrast";
            s.view_settings.exposure = 0.75;
            s.view_settings.gamma = 1.25;
        "#}))?;
        let path = dir.join("settings.blend");
        save(dir, &json!({"path":path,"compress":true}))?;
        let engine = NativeEngine::open(path)?;
        let scene = engine.active_scene()?;
        for (name, expected) in [
            ("render.engine", json!("CYCLES")),
            ("render.resolution_x", json!(160)),
            ("render.resolution_y", json!(96)),
            ("render.resolution_percentage", json!(75)),
            ("frame_current", json!(3)),
            ("frame_start", json!(2)),
            ("frame_end", json!(9)),
            ("cycles.samples", json!(17)),
            ("cycles.use_denoising", json!(false)),
            ("cycles.max_bounces", json!(6)),
            ("cycles.use_adaptive_sampling", json!(false)),
            ("cycles.adaptive_threshold", json!(0.025)),
            ("cycles.adaptive_min_samples", json!(3)),
            ("view_settings.view_transform", json!("AgX")),
            ("view_settings.look", json!("AgX - Medium High Contrast")),
            ("view_settings.exposure", json!(0.75)),
            ("view_settings.gamma", json!(1.25)),
        ] {
            assert_eq!(engine.get_json(scene, name)?, expected, "{name}");
        }
        assert!(!engine.idprop_keys(scene)?.iter().any(|name| name == "cycles"));
        Ok(())
    }

    #[test]
    fn parity_session_animated_exports_keep_selection_and_draft() -> Result<()> {
        let root = tempfile::tempdir()?;
        let dir = root.path().join("draft");
        fs::create_dir(&dir)?;
        let made = super::super::execute(&dir, "script.run", &json!({"code":r#"
            const s = ba.shape;
            s.box(1, 1, 1).put("Hero");
            s.box(1, 1, 1).at([5, 0, 0]).put("Other");
            s.camera({name:"Lens", at:[0, -6, 0], look:[0, 0, 0]});
            s.timeline({start:1,end:3});
            s.key("Hero", 1, {at:[0,0,0]});
            s.key("Hero", 3, {at:[1,0,0]}, {ease:"linear"});
            for (const ob of C.selected_objects) ob.select_set(false);
            D.objects["Hero"].select_set(true);
            C.view_layer.objects.active=D.objects["Other"];
        "#}))?;
        let original = fs::read(dir.join("scene.bin"))?;
        let glb = root.path().join("animated.glb");
        let fbx = root.path().join("animated.fbx");
        for path in [&glb, &fbx] {
            let result = asset_export(&dir, &json!({"path": path, "selected_only": true}))?;
            assert_eq!(result["objects"], json!(["Hero"]));
            assert_eq!(result["revision"], made["revision"]);
        }
        let glb = fs::read(glb)?;
        let len = u32::from_le_bytes(glb[12..16].try_into()?) as usize;
        let gltf: Value = serde_json::from_slice(&glb[20..20 + len])?;
        assert_eq!(gltf["animations"][0]["channels"][0]["target"]["path"], "translation");
        assert!(fs::read(fbx)?.windows(b"AnimationCurveNode".len())
            .any(|bytes| bytes == b"AnimationCurveNode"));
        assert_eq!(original, fs::read(dir.join("scene.bin"))?);
        let selection = super::super::execute(&dir, "script.run", &json!({"code":
            "return [C.active_object.name,C.selected_objects.map(o=>o.name),C.scene.frame_current];"
        }))?;
        assert_eq!(selection["result"], json!(["Other", ["Hero"], 1]));
        assert_eq!(selection["revision"], made["revision"]);
        Ok(())
    }

    #[test]
    #[ignore = "requires an installed native Cycles worker"]
    fn parity_session_reference_round_trip_cpu() -> Result<()> {
        for strict in [false, true] {
            let root = tempfile::tempdir()?;
            let g = ba_cli::args::Globals {
                runtime_dir: Some(root.path().into()),
                session: Some("shape-render-parity".into()),
                native_strict: strict,
                ..Default::default()
            };
            let dir = super::super::directory(&g);
            let request = |cmd, p: &Value| -> Result<()> {
                let exit = super::super::route(&g, cmd, p, false, || panic!("unexpected daemon hand-over"))?;
                assert_eq!(exit, 0, "{cmd}");
                Ok(())
            };
            request("script.run", &json!({"code":r#"
                const s=ba.shape;
                s.box(1,1,1).mat("matte_plastic").put("Hero");
                s.studio("product");
                s.frame("all");
                s.timeline({start:1,end:3});
                s.key("Hero",1,{at:[0,0,0]});
                s.key("Hero",3,{at:[0.25,0,0]});
                C.scene.cycles.use_denoising=false;
            "#}))?;
            for ext in ["glb", "fbx"] {
                request("asset.export", &json!({"path":root.path().join(format!("hero.{ext}"))}))?;
            }

            let reference = root.path().join("reference.jpg");
            request("render.frame", &json!({
                "path":reference,"file_format":"JPEG","width":64,"height":64,
                "samples":1,"frame":1,"device":"CPU","attach":"none"
            }))?;
            request("script.run", &json!({"code":
                "ba.shape.box(.3,.3,.3).at([.4,.1,.2]).put('Detail');"
            }))?;

            let checked = root.path().join("checked.png");
            let params = json!({
                "path":checked,"reference":reference,"width":64,"height":64,
                "samples":1,"frame":1,"device":"CPU"
            });
            let before = fs::read(dir.join("scene.bin"))?;
            request("render.frame", &params)?;
            assert!(checked.is_file());
            assert_eq!(before, fs::read(dir.join("scene.bin"))?);

            request("script.run", &json!({"code":
                "ba.shape.box(.1,.1,.1).at([.3,0,.3]).put('After');"
            }))?;
            request("camera.project", &json!({"objects":["After"],"exact":true,"frame":1}))?;
            request("session.save", &json!({"path":root.path().join("final.blend")}))?;
        }
        Ok(())
    }

    #[test]
    fn parity_session_queries_and_rejected_render_do_not_handover() -> Result<()> {
        for strict in [false, true] {
            let root = tempfile::tempdir()?;
            let g = ba_cli::args::Globals {
                runtime_dir: Some(root.path().to_path_buf()),
                session: Some("shape-query-parity".into()),
                native_strict: strict,
                ..Default::default()
            };
            let dir = super::super::directory(&g);
            fs::create_dir_all(&dir)?;
            super::super::execute(&dir, "script.run", &json!({"code":r#"
                ba.shape.box(1, 1, 1).put("Subject");
                ba.shape.camera({name:"Lens", at:[0,-6,0], look:[0,0,0]});
                C.scene.render.resolution_x=80;
                C.scene.render.resolution_y=40;
                const m=D.objects["Subject"].modifiers.new("Two","ARRAY");
                m.count=2;
                const base=D.objects["Subject"];
                const view=base.evaluated_get(C.evaluated_depsgraph_get());
                if (base.data.vertices.length !== 8 || view.data.vertices.length !== 16)
                    throw new Error("original and evaluated meshes must differ");
            "#}))?;
            let original = fs::read(dir.join("scene.bin"))?;
            let project = json!({"objects":["Subject"],"exact":true,"include_children":true,"frame":1});
            let probe = query(&dir, "camera.project", &project)?;
            assert_eq!(probe["camera"], "Lens");
            assert_eq!(probe["resolution"], json!([80, 40]));
            assert_eq!(probe["objects"][0]["included_count"], 1);
            assert_eq!(probe["objects"][0]["in_frame"], true);
            let request = |cmd, p: &Value| {
                super::super::route(&g, cmd, p, false, || panic!("unexpected daemon hand-over"))
            };
            assert_eq!(request("camera.project", &project)?, 0);
            let evaluated = query(&dir, "mesh.evaluate", &json!({"objects":["Subject"],"solver":"BLENDER"}))?;
            assert_eq!(evaluated["results"][0]["positions"].as_array().unwrap().len(), 16);
            let apply = json!({"objects":["Subject"],"apply":true});
            assert!(query(&dir, "mesh.evaluate", &apply).unwrap_err().is::<ba_native_script::FallbackRequired>());
            if strict {
                assert!(request("mesh.evaluate", &apply).is_err());
            }

            let image = root.path().join("reference.png");
            image::RgbaImage::from_pixel(8, 8, image::Rgba([45, 78, 107, 255])).save(&image)?;
            let reference = fs::read(&image)?;
            let err = request("render.frame", &json!({
                "path":image,"reference":image,"device":"CPU"
            })).unwrap_err();
            assert!(err.to_string().contains("overwrite its reference image"), "{err:#}");
            assert_eq!(reference, fs::read(&image)?);
            assert_eq!(original, fs::read(dir.join("scene.bin"))?);
            assert_eq!(super::super::store::owner(&dir)?, super::super::store::Owner::Core);

            super::super::execute(&dir, "script.run", &json!({"code":r#"
                ba.shape.box(0.25, 0.25, 0.25).at([3,0,0]).put("After");
                C.scene.camera.data.type="ORTHO";
                C.scene.camera.data.ortho_scale=8;
            "#}))?;
            assert_eq!(query(&dir, "camera.project", &project)?["camera_info"]["type"], "ORTHO");
            let path = root.path().join("saved.blend");
            save(&dir, &json!({"path":path}))?;
            let engine = NativeEngine::open(path)?;
            let mesh = engine.find(Kind::Object, "Subject")?;
            let record = engine.document().object(mesh.old()).context("missing saved object")?;
            assert_eq!(record.modifiers.len(), 1);
            assert_eq!(engine.document().mesh(record.data)?.positions.len(), 8);
            assert!(engine.find(Kind::Object, "After").is_ok());
        }
        Ok(())
    }
}
