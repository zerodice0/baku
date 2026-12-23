//! Stage opens out of view. Only publish a new authoring head after its
//! re-encoded SDNA matches the source: lowering alone may omit modifiers,
//! animation, unsupported shader inputs or data blocks this host does not model.
use super::{fallback, write_atomic};
use anyhow::{Context, Result, anyhow};
use ba_commands::native_assets_ops::{self, NativeContext, files::DirectFiles};
use ba_core::{
    blend_bridge,
    dom::{Kind, NativeEngine},
    studio,
};
use ba_native_script::{RawBlendDocument, Staged, execute};
use ba_spec::ResetSpec;
use serde_json::{Value, json};
use std::{fs, path::Path};
use tempfile::TempPath;

pub(super) fn can_open(p: &Value) -> bool {
    p["path"].as_str().is_some_and(|path| {
        Path::new(path).is_file() && path.to_ascii_lowercase().ends_with(".blend")
    }) && p.as_object().is_some_and(|m| {
        m.iter().all(|(k, v)| {
            k == "path"
                || (k == "read_only" && v.is_boolean())
                || (k == "run_scripts" && v == false)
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
    Ok(checkpoint_with_selection(dir)?.0)
}

pub(super) fn checkpoint_with_selection(dir: &Path) -> Result<(TempPath, Value)> {
    let mut draft = ba_native_script::open(dir)?;
    let (raw, _) = draft.blend_document_raw()?;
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
        } else if render["samples"].as_i64().is_some_and(|n| n > 0) {
            params["samples"] = render["samples"].clone();
        }
    }
    if params["device"].is_null()
        && let Some(device) = settings["device"].as_str()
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
    Ok((tmp, params, camera))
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
        let settings =
            json!({"filepath":path,"read_only":true,"clean_revision":result["revision"]});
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
    let (raw, mut result) = staged.blend_document_raw()?;
    let mut state = select_staged(&mut staged, dir)?;
    let mut settings = state["settings"].take();
    settings["placeholders"] = state["placeholders"].take();
    let bytes = blend_bridge::studio_export(raw, &settings, p["compress"] == true)?;
    fs::create_dir_all(path.parent().context("missing parent directory")?)?;
    write_atomic(&path, &bytes)?;
    if p["copy"] != true {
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
        return execute(dir, "export.glb", p);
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
            camera:C.scene.camera?.name ?? null,
            cameras,
            render:{width:render.resolution_x,height:render.resolution_y,
                    percentage:render.resolution_percentage,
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
if(target) target.select_set(true);
if(params.use_gpu) C.scene.cycles.device="GPU";
return Array.from(D.objects).length;
"#;
