//! Single-command transactional `ba run <script|->` workflow.
//! Supports both confined Psychoscript JS (`scene.js`) and warm-session hot-loaded
//! Blood 0.0.20 (`scene.blood` via `dlopen` + `BaHostApi` vtable on `ba-daemon`).

use crate::{blood_compile, client::daemon_exchange, error::CliError, native, output, session};
use anyhow::{Context, Result, bail, ensure};
use ba_cli::args::Globals;
use image::{GenericImage, ImageBuffer, Rgba, RgbaImage};
use serde_json::{Map, Value, json};
use std::{
    fs,
    io::Read,
    path::{Path, PathBuf},
    time::Instant,
};

struct Opts {
    script: String,
    blood: bool,
    inputs: Vec<PathBuf>,
    root: Option<PathBuf>,
    script_args: Vec<(String, String)>,
    render: Option<PathBuf>,
    preview: bool,
    views: Option<String>,
    rulers: bool,
    at_frame: Option<u32>,
    targets: Vec<String>,
    steps: u32,
    columns: u32,
    size: Option<(u32, u32)>,
    spp: Option<u32>,
    device: String,
    denoise: bool,
    out_glb: Option<PathBuf>,
    save_blend: Option<PathBuf>,
    frames: Option<u32>,
    frame_size: Option<(u32, u32)>,
    frame_spp: Option<u32>,
    out_dir: Option<PathBuf>,
    qa: bool,
}

impl Opts {
    /// Script arguments for JavaScript. A value that is JSON keeps its type; any other value is a string.
    fn params(&self) -> Map<String, Value> {
        self.script_args
            .iter()
            .map(|(key, value)| {
                let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.clone()));
                (key.clone(), value)
            })
            .collect()
    }
}

fn parse_size(s: &str) -> Result<(u32, u32)> {
    let (w, h) = s
        .split_once('x')
        .or_else(|| s.split_once('X'))
        .context("error[BA404]: --size expects WxH (e.g. 960x960)")?;
    let w: u32 = w.parse().context("error[BA404]: invalid width in --size")?;
    let h: u32 = h.parse().context("error[BA404]: invalid height in --size")?;
    ensure!(w > 0 && h > 0, "error[BA404]: --size must be positive");
    Ok((w, h))
}

fn parse_frame_arg(s: &str) -> Result<u32> {
    let digits = s.strip_prefix('f').or_else(|| s.strip_prefix('F')).unwrap_or(s);
    digits
        .parse::<u32>()
        .context("error[BA404]: --at/--frame expects a non-negative frame integer (e.g. 6 or f6)")
}

fn parse_script_kv(raw: &str) -> Result<(String, String)> {
    let (k, v) = raw
        .split_once('=')
        .with_context(|| format!("error[BA404]: expected key=value argument, got '{raw}'"))?;
    let key = k.trim();
    ensure!(!key.is_empty(), "error[BA404]: argument key cannot be empty");
    Ok((key.to_owned(), v.to_owned()))
}

fn parse_trailing_script_args(tokens: &[String], out: &mut Vec<(String, String)>) -> Result<()> {
    let mut i = 0;
    while i < tokens.len() {
        let tok = tokens[i].as_str();
        if let Some(rest) = tok.strip_prefix("--") {
            if let Some((k, v)) = rest.split_once('=') {
                ensure!(!k.is_empty(), "error[BA404]: argument key cannot be empty");
                out.push((k.to_owned(), v.to_owned()));
            } else {
                ensure!(!rest.is_empty(), "error[BA404]: empty '--' script argument");
                let next_is_val = tokens.get(i + 1).is_some_and(|n| !n.starts_with("--"));
                if next_is_val {
                    i += 1;
                    out.push((rest.to_owned(), tokens[i].clone()));
                } else {
                    out.push((rest.to_owned(), "true".to_owned()));
                }
            }
        } else {
            out.push(parse_script_kv(tok)?);
        }
        i += 1;
    }
    Ok(())
}

fn parse_opts(args: &[String]) -> Result<Option<Opts>> {
    let mut opts = Opts {
        script: String::new(),
        blood: false,
        inputs: Vec::new(),
        root: None,
        script_args: Vec::new(),
        render: None,
        preview: false,
        views: None,
        rulers: false,
        at_frame: None,
        targets: Vec::new(),
        steps: 12,
        columns: 0,
        size: None,
        spp: None,
        device: "CPU".into(),
        denoise: true,
        out_glb: None,
        save_blend: None,
        frames: None,
        frame_size: None,
        frame_spp: None,
        out_dir: None,
        qa: true,
    };
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |i: &mut usize, flag: &str| -> Result<String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .with_context(|| format!("error[BA404]: {flag} expects a value"))
        };
        match a {
            "-h" | "--help" => return Ok(None),
            "--blood" => opts.blood = true,
            "--rulers" => opts.rulers = true,
            "--at" | "--frame" => opts.at_frame = Some(parse_frame_arg(&next(&mut i, a)?)?),
            "--target" => opts.targets.push(next(&mut i, "--target")?),
            "--steps" => {
                let v = next(&mut i, "--steps")?;
                let n: u32 = v.parse().context("error[BA404]: --steps expects a positive integer")?;
                ensure!(n > 0, "error[BA404]: --steps must be positive");
                opts.steps = n;
            }
            "--columns" => {
                let v = next(&mut i, "--columns")?;
                let n: u32 = v.parse().context("error[BA404]: --columns expects a positive integer")?;
                ensure!(n > 0, "error[BA404]: --columns must be positive");
                opts.columns = n;
            }
            "--in" | "--open" => opts.inputs.push(PathBuf::from(next(&mut i, a)?)),
            "--root" => opts.root = Some(PathBuf::from(next(&mut i, "--root")?)),
            "--arg" | "--set" => {
                let kv = next(&mut i, a)?;
                opts.script_args.push(parse_script_kv(&kv)?);
            }
            "--" => {
                parse_trailing_script_args(&args[i + 1..], &mut opts.script_args)?;
                break;
            }
            "--render" | "--sheet" | "--still" => {
                opts.render = Some(PathBuf::from(next(&mut i, a)?))
            }
            "--preview" => opts.preview = true,
            "--views" => opts.views = Some(next(&mut i, "--views")?),
            "--size" => opts.size = Some(parse_size(&next(&mut i, "--size")?)?),
            "--spp" | "--samples" => {
                let v = next(&mut i, a)?;
                opts.spp = Some(v.parse().context("error[BA404]: --spp expects an integer")?);
            }
            "--device" => {
                let d = next(&mut i, "--device")?.to_ascii_uppercase();
                ensure!(
                    matches!(d.as_str(), "CPU" | "GPU" | "AUTO" | "OPTIX" | "METAL"),
                    "error[BA404]: --device expects CPU, GPU, AUTO, OPTIX, or METAL"
                );
                opts.device = d;
            }
            "--denoise" => opts.denoise = true,
            "--no-denoise" => opts.denoise = false,
            "--out" => opts.out_glb = Some(PathBuf::from(next(&mut i, "--out")?)),
            "--save" => opts.save_blend = Some(PathBuf::from(next(&mut i, "--save")?)),
            "--frames" => {
                let v = next(&mut i, "--frames")?;
                opts.frames = Some(v.parse().context("error[BA404]: --frames expects an integer")?);
            }
            "--frame-size" => opts.frame_size = Some(parse_size(&next(&mut i, "--frame-size")?)?),
            "--frame-spp" => {
                let v = next(&mut i, "--frame-spp")?;
                opts.frame_spp =
                    Some(v.parse().context("error[BA404]: --frame-spp expects an integer")?);
            }
            "--out-dir" => opts.out_dir = Some(PathBuf::from(next(&mut i, "--out-dir")?)),
            "--no-qa" => opts.qa = false,
            "--qa" | "--strict" | "--json" => {}
            other if other != "-" && other.starts_with('-') => {
                bail!(
                    "error[BA404]: unknown flag '{other}' for `ba run`\n  help: run `ba guide run` for valid flags"
                );
            }
            pos => {
                ensure!(
                    opts.script.is_empty(),
                    "error[BA404]: unexpected extra argument '{pos}'"
                );
                opts.script = pos.to_owned();
            }
        }
        i += 1;
    }
    ensure!(
        !opts.script.is_empty() || !opts.inputs.is_empty(),
        "error[BA404]: missing script path (or `-` for stdin / `--in file.blend`)\n  fix:  ba run scene.blood --render hero.png"
    );
    Ok(Some(opts))
}

type ViewSpec = (&'static str, f64, f64);

fn view_angles(preset: &str) -> Result<(usize, Vec<ViewSpec>)> {
    match preset.to_ascii_lowercase().as_str() {
        "four_angles" | "4" => Ok((
            2,
            vec![
                ("hero", 32., 20.),
                ("front", 0., 8.),
                ("right", 90., 8.),
                ("top_iso", 45., 48.),
            ],
        )),
        "orbit" | "8" => Ok((
            4,
            vec![
                ("0", 0., 18.),
                ("45", 45., 18.),
                ("90", 90., 18.),
                ("135", 135., 18.),
                ("180", 180., 18.),
                ("225", 225., 18.),
                ("270", 270., 18.),
                ("315", 315., 18.),
            ],
        )),
        "ortho3" | "3" => Ok((3, vec![("front", 0., 0.), ("right", 90., 0.), ("top", 0., 88.)])),
        other => bail!(
            "error[BA404]: unknown --views preset '{other}'\n  help: use four_angles, orbit, or ortho3\n  fix:  --views four_angles"
        ),
    }
}

pub(crate) fn compose_sheet(tiles: &[PathBuf], cols: usize, out: &Path) -> Result<(u32, u32)> {
    compose_sheet_named(tiles, None, cols, out)
}

pub(crate) fn compose_sheet_named(
    tiles: &[PathBuf],
    panel_names: Option<&[&str]>,
    cols: usize,
    out: &Path,
) -> Result<(u32, u32)> {
    let first = image::open(tiles.first().context("contact sheet requires at least one tile")?)?
        .into_rgba8();
    let (tw, th) = first.dimensions();
    let rows = tiles.len().div_ceil(cols);
    let gutter = 4u32;
    let cw = cols as u32 * tw + gutter * (cols as u32 - 1);
    let ch = rows as u32 * th + gutter * (rows as u32 - 1);
    let mut canvas: RgbaImage = ImageBuffer::from_pixel(cw, ch, Rgba([18, 20, 24, 255]));
    let mut panels = Vec::new();
    let mut scene_path = None;
    let mut sheet_frame = 1;
    let mut first = Some(first);
    for (idx, path) in tiles.iter().enumerate() {
        let img = match first.take() {
            Some(img) => img,
            None => image::open(path)?.into_rgba8(),
        };
        let r = (idx / cols) as u32;
        let c = (idx % cols) as u32;
        let px = c * (tw + gutter);
        let py = r * (th + gutter);
        canvas.copy_from(&img, px, py)?;
        if let Some(sc_path) = ba_core::cam_sidecar::discover_cam_sidecar(path)
            && let Ok(bytes) = fs::read(sc_path)
            && let Ok(tile_sc) = serde_json::from_slice::<ba_core::cam_sidecar::CamSidecar>(&bytes)
        {
            if idx == 0 {
                sheet_frame = tile_sc.frame;
            }
            if scene_path.is_none() {
                scene_path = tile_sc.scene_path;
            }
            if let Some(mut panel) = tile_sc.panels.into_iter().next() {
                panel.rect_px = [px, py, img.width(), img.height()];
                if let Some(label) = panel_names.and_then(|names| names.get(idx)).copied()
                    && !label.trim().is_empty()
                {
                    panel.name = label.to_owned();
                }
                panels.push(panel);
            }
        }
    }
    if let Some(parent) = out.parent().filter(|p| !p.as_os_str().is_empty()) {
        fs::create_dir_all(parent)?;
    }
    canvas.save(out)?;
    if !panels.is_empty() {
        let sidecar = ba_core::cam_sidecar::CamSidecar {
            version: ba_core::cam_sidecar::CAM_SIDECAR_VERSION,
            width: cw,
            height: ch,
            scene_path,
            frame: sheet_frame,
            panels,
        };
        ba_core::cam_sidecar::write_cam_sidecar(out, &sidecar);
    }
    Ok((cw, ch))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_custom_sheet(
    renderer_dir: &Path,
    dir: &Path,
    root: &Path,
    scripts: &[String],
    panel_names: Option<&[&str]>,
    cols: usize,
    out_path: &Path,
    tile_size: (u32, u32),
    spp: u32,
    device: &str,
    denoise: bool,
) -> Result<Value> {
    ensure!(!scripts.is_empty(), "error[BA301]: contact sheet requires at least one tile");
    // The caller holds routing.lock. All tiles see the preceding draft edits,
    // but none publish a camera or frame change to the author's document.
    let mut staged = open_for_script(dir)?;
    let tile_tmp = crate::resident::CommandTemp::new(
        tempfile::Builder::new().prefix("baku-sheet-").tempdir()?,
    );
    let (tw, th) = tile_size;
    let mut tile_paths = Vec::with_capacity(scripts.len());
    for (idx, code) in scripts.iter().enumerate() {
        staged.run(
            "script.run",
            &json!({ "code": format!("ba.shape._setRes({tw},{th});{code}"), "root": root }),
        )?;
        // `ba.shape.frame` creates its camera when the script finishes, so the
        // selection has to be read by a following one.
        let mut reply = staged.run(
            "script.run",
            &json!({ "code": format!("return {};", native::RENDER_SELECTION), "root": root }),
        )?;
        let path = tile_tmp.path().join(format!("tile_{idx}.png"));
        native::render_staged_with_selection(
            renderer_dir,
            &mut staged,
            dir,
            "render.frame",
            &json!({ "path": path, "width": tw, "height": th, "samples": spp, "device": device, "denoise": denoise }),
            reply["result"].take(),
        )?;
        tile_paths.push(path);
    }
    let default_names;
    let name_refs;
    let names = if let Some(names) = panel_names {
        names
    } else {
        default_names = (1..=tile_paths.len()).map(|i| format!("View {i}")).collect::<Vec<_>>();
        name_refs = default_names.iter().map(String::as_str).collect::<Vec<_>>();
        &name_refs
    };
    let (cw, ch) =
        compose_sheet_named(&tile_paths, Some(names), cols.clamp(1, tile_paths.len()), out_path)?;
    Ok(json!({ "path": out_path, "width": cw, "height": ch, "tiles": tile_paths.len(), "spp": spp, "denoise": denoise }))
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn render_contact_sheet(
    renderer_dir: &Path,
    dir: &Path,
    root: &Path,
    views_name: &str,
    out_path: &Path,
    tile_size: (u32, u32),
    spp: u32,
    device: &str,
    denoise: bool,
) -> Result<Value> {
    let (cols, angles) = view_angles(views_name)?;
    let scripts: Vec<_> = angles.iter()
        .map(|(_, az, el)| format!("ba.shape.frame('all', {{ azimuth: {az}, elevation: {el}, fill: 0.82 }});"))
        .collect();
    let names: Vec<_> = angles.iter().map(|&(label, _, _)| label).collect();
    let mut sheet = render_custom_sheet(
        renderer_dir, dir, root, &scripts, Some(&names), cols, out_path, tile_size, spp, device,
        denoise,
    )?;
    sheet["views"] = json!(views_name);
    Ok(sheet)
}

fn open_for_script(dir: &Path) -> Result<ba_native_script::Staged> {
    ba_native_script::open(dir).map_err(|err| {
        if err.to_string().starts_with("snapshot session is read-only:") {
            anyhow::anyhow!("snapshot session is read-only: script.run requires reset or reopen")
        } else {
            err
        }
    })
}

fn abs_path(cwd: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

fn exec_blood(
    globals: &Globals,
    opts: Opts,
    directory_entry: bool,
    use_daemon: bool,
) -> std::result::Result<Value, CliError> {
    let t_all = Instant::now();
    let cwd = std::env::current_dir().map_err(|e| CliError::internal(e.to_string()))?;

    let (source, display_name, modules) = if opts.script.is_empty() {
        (
            "use baku\npub fn run(s: baku.Scene) {\n    let _ = s\n}\n".to_owned(),
            "<empty>".to_owned(),
            Vec::new(),
        )
    } else if opts.script == "-" {
        let mut buf = String::new();
        crate::resident::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliError::validation(format!("cannot read stdin: {e}")))?;
        (buf, "<stdin>".to_owned(), Vec::new())
    } else {
        let raw_path = PathBuf::from(&opts.script);
        let entry = if directory_entry {
            raw_path.join("main.blood")
        } else {
            raw_path
        };
        let text = fs::read_to_string(&entry).map_err(|e| {
            CliError::not_found(format!("cannot read Blood script '{}': {e}", entry.display()))
        })?;
        let mods = blood_compile::collect_local_modules(&entry, directory_entry)
            .map_err(|e| CliError::validation(format!("{e:#}")))?;
        let disp = if directory_entry {
            entry.display().to_string()
        } else {
            opts.script.clone()
        };
        (text, disp, mods)
    };

    let runtime_root = session::runtime_root(globals);
    let compiled = match blood_compile::compile_or_cached_with_modules(
        &runtime_root,
        &source,
        &display_name,
        &modules,
    ) {
        Ok(c) => c,
        Err(err) => {
            if let Some(te) = err.downcast_ref::<blood_compile::BloodToolchainError>() {
                return Err(
                    CliError::new("BLOOD_COMPILE_ERROR", te.message.clone())
                        .with_hint(te.fix_hint.clone()),
                );
            }
            if let Some(ce) = err.downcast_ref::<blood_compile::BloodCompileError>() {
                return Err(CliError::new("BLOOD_COMPILE_ERROR", ce.diagnostics.clone()));
            }
            return Err(CliError::new("BLOOD_COMPILE_ERROR", format!("{err:#}")));
        }
    };

    let work_cwd = opts
        .root
        .as_deref()
        .map(|r| abs_path(&cwd, r))
        .unwrap_or_else(|| cwd.clone());
    let abs_inputs: Vec<String> = opts
        .inputs
        .iter()
        .map(|inp| abs_path(&cwd, inp).display().to_string())
        .collect();

    let spp = opts.spp.unwrap_or(if opts.preview { 8 } else { 32 });
    let (w, h) = opts
        .size
        .unwrap_or(if opts.preview { (400, 400) } else { (960, 960) });
    let abs_render = opts.render.as_deref().map(|p| abs_path(&cwd, p));
    let abs_out_dir = opts.out_dir.as_deref().map(|p| abs_path(&cwd, p));
    let abs_glb = opts.out_glb.as_deref().map(|p| abs_path(&cwd, p));
    let abs_blend = opts.save_blend.as_deref().map(|p| abs_path(&cwd, p));

    let mut post_render = Map::new();
    if opts.views.is_some() || abs_render.is_some() || opts.frames.is_some() {
        post_render.insert("device".into(), json!(opts.device));
        if let Some(ref preset) = opts.views {
            let (tw, th) = opts
                .size
                .unwrap_or(if opts.preview { (320, 320) } else { (480, 480) });
            let out_sheet = abs_render
                .clone()
                .unwrap_or_else(|| cwd.join("contact_sheet.png"));
            let mut vmap = Map::new();
            vmap.insert("preset".into(), json!(preset));
            vmap.insert("path".into(), json!(out_sheet));
            vmap.insert("width".into(), json!(tw));
            vmap.insert("height".into(), json!(th));
            vmap.insert("samples".into(), json!(spp));
            vmap.insert("columns".into(), json!(opts.columns));
            vmap.insert("rulers".into(), json!(opts.rulers));
            vmap.insert("steps".into(), json!(opts.steps));
            vmap.insert("targets".into(), json!(opts.targets));
            if let Some(f) = opts.at_frame {
                vmap.insert("frame".into(), json!(f));
            }
            post_render.insert("views".into(), Value::Object(vmap));
        } else if let Some(ref still_path) = abs_render {
            let mut smap = Map::new();
            smap.insert("path".into(), json!(still_path));
            smap.insert("width".into(), json!(w));
            smap.insert("height".into(), json!(h));
            smap.insert("samples".into(), json!(spp));
            if let Some(f) = opts.at_frame {
                smap.insert("frame".into(), json!(f));
            }
            post_render.insert("still".into(), Value::Object(smap));
        }
        if let Some(frames) = opts.frames {
            let (fw, fh) = opts.frame_size.unwrap_or((w, h));
            let fspp = opts.frame_spp.unwrap_or(spp);
            let out_dir = abs_out_dir.unwrap_or_else(|| cwd.join("frames"));
            post_render.insert(
                "sequence".into(),
                json!({
                    "out_dir": out_dir,
                    "frames": frames,
                    "width": fw,
                    "height": fh,
                    "samples": fspp,
                }),
            );
        }
    }

    let mut req_params = Map::new();
    req_params.insert("plugin".into(), json!(compiled.plugin_path));
    req_params.insert("cwd".into(), json!(work_cwd));
    req_params.insert("denoise".into(), json!(opts.denoise));
    req_params.insert("include_qa".into(), json!(opts.qa));
    if !abs_inputs.is_empty() {
        req_params.insert("inputs".into(), json!(abs_inputs));
    }
    if !opts.script_args.is_empty() {
        let encoded: Vec<String> = opts
            .script_args
            .iter()
            .map(|(k, v)| format!("{k}={v}"))
            .collect();
        req_params.insert("args".into(), json!(encoded));
    }
    if !post_render.is_empty() {
        req_params.insert("post_render".into(), Value::Object(post_render));
    }
    let req_value = Value::Object(req_params);

    let round2 = |v: f64| (v * 100.0).round() / 100.0;

    if use_daemon {
        let session_name = globals.session_name();
        if globals.socket.is_none() {
            native::handoff_core_session_to_daemon(
                globals,
                &session_name,
                "Blood hot-load requires warm ba-daemon",
            )?;
        }
        let mut daemon_res = daemon_exchange(globals, "program.run", req_value)?;
        let t_export = Instant::now();
        if let Some(ref glb) = abs_glb {
            let mut report = daemon_exchange(globals, "export.glb", json!({ "path": glb }))?;
            let bytes = fs::metadata(glb).map(|m| m.len()).unwrap_or(0);
            let mut artifact = json!({ "path": glb, "bytes": bytes });
            if let Some(warnings) = report.as_object_mut().and_then(|r| r.remove("warnings")) {
                artifact["warnings"] = warnings;
            }
            daemon_res["artifacts"]["glb"] = artifact;
        }
        if let Some(ref blend) = abs_blend {
            daemon_exchange(globals, "session.save", json!({ "path": blend }))?;
            let bytes = fs::metadata(blend).map(|m| m.len()).unwrap_or(0);
            daemon_res["artifacts"]["blend"] = json!({ "path": blend, "bytes": bytes });
        }
        let export_ms = round2(t_export.elapsed().as_secs_f64() * 1000.0);
        let dlopen_exec_ms = daemon_res["dlopen_exec_ms"].as_f64().unwrap_or(0.0);
        let sync_ms = daemon_res["sync_ms"].as_f64().unwrap_or(0.0);
        let flush_ms = daemon_res["flush_ms"].as_f64().unwrap_or(sync_ms);
        let render_ms = daemon_res["render_ms"].as_f64().unwrap_or(0.0);
        let mut env = json!({
            "ok": true,
            "schema": "baku.run/1",
            "engine": "ba-daemon",
            "backend": daemon_res.get("backend").cloned().unwrap_or(json!("direct-engine")),
            "language": "blood",
            "session": session_name,
            "libbaku_loaded": false,
            "flush_ms": flush_ms,
            "blood": {
                "cache_hit": compiled.cache_hit,
                "artifact_hash": compiled.artifact_hash,
                "plugin": compiled.plugin_path,
                "compile_ms": compiled.compile_ms,
                "dlopen_exec_ms": dlopen_exec_ms,
                "sync_ms": sync_ms,
                "worker_pid": daemon_res["worker_pid"],
            },
            "elapsed_ms": {
                "compile": compiled.compile_ms,
                "script": dlopen_exec_ms,
                "sync": sync_ms,
                "render": render_ms,
                "export": export_ms,
                "total": round2(t_all.elapsed().as_secs_f64() * 1000.0),
            },
            "artifacts": daemon_res["artifacts"],
        });
        if let Some(worker_render_ms) = daemon_res
            .get("worker_render_ms")
            .filter(|value| !value.is_null())
            .cloned()
        {
            env["worker_render_ms"] = worker_render_ms;
        }
        if opts.qa && !daemon_res["qa"].is_null() {
            env["qa"] = daemon_res["qa"].take();
        }
        if let Some(previews) = daemon_res
            .get("previews")
            .and_then(Value::as_array)
            .filter(|previews| !previews.is_empty())
            .cloned()
        {
            env["previews"] = Value::Array(previews);
        }
        Ok(env)
    } else {
        let slot_already_held =
            std::env::var_os("BA_GPU_SLOT_HELD").is_some_and(|s| !s.is_empty());
        let needs_gpu = opts.device != "CPU"
            || source.contains(".blood_jet(")
            || source.contains(".jet(")
            || source.contains(".blood_rain(")
            || source.contains(".rain(")
            || source.contains(".vdb_smoke(")
            || source.contains(".cloth(")
            || source.contains(".soft_body(")
            || source.contains(".hair(")
            || source.contains(".rigid(");
        let _gpu_guard = if needs_gpu && !slot_already_held {
            crate::gpu_cmd::acquire(globals, "ba-run-blood")?
        } else {
            None
        };
        let mut res = ba_commands::handlers::blood::execute_ephemeral(
            globals.runtime_dir.as_deref(),
            &req_value,
            abs_glb.as_deref(),
            abs_blend.as_deref(),
        )
        .map_err(|e| {
            let mut ce = CliError::new(e.code.as_str(), e.message);
            if let Some(h) = e.fix_hint {
                ce = ce.with_hint(h);
            }
            if let Some(d) = e.details {
                ce = ce.with_details(d);
            }
            ce
        })?;
        let dlopen_exec_ms = res["dlopen_exec_ms"].as_f64().unwrap_or(0.0);
        let sync_ms = res["sync_ms"].as_f64().unwrap_or(0.0);
        let flush_ms = res["flush_ms"].as_f64().unwrap_or(sync_ms);
        let render_ms = res["render_ms"].as_f64().unwrap_or(0.0);
        let export_ms = res["export_ms"].as_f64().unwrap_or(0.0);
        let mut env = json!({
            "ok": true,
            "schema": "baku.run/1",
            "engine": "ba-core",
            "backend": res.get("backend").cloned().unwrap_or(json!("direct-engine")),
            "language": "blood",
            "libbaku_loaded": false,
            "flush_ms": flush_ms,
            "blood": {
                "cache_hit": compiled.cache_hit,
                "artifact_hash": compiled.artifact_hash,
                "plugin": compiled.plugin_path,
                "compile_ms": compiled.compile_ms,
                "dlopen_exec_ms": dlopen_exec_ms,
                "sync_ms": sync_ms,
                "worker_pid": res["worker_pid"],
            },
            "elapsed_ms": {
                "compile": compiled.compile_ms,
                "script": dlopen_exec_ms,
                "sync": sync_ms,
                "render": render_ms,
                "export": export_ms,
                "total": round2(t_all.elapsed().as_secs_f64() * 1000.0),
            },
            "artifacts": res["artifacts"],
        });
        if let Some(worker_render_ms) = res
            .get("worker_render_ms")
            .filter(|value| !value.is_null())
            .cloned()
        {
            env["worker_render_ms"] = worker_render_ms;
        }
        if opts.qa && !res["qa"].is_null() {
            env["qa"] = res["qa"].take();
        }
        if let Some(previews) = res
            .get("previews")
            .and_then(Value::as_array)
            .filter(|previews| !previews.is_empty())
            .cloned()
        {
            env["previews"] = Value::Array(previews);
        }
        Ok(env)
    }
}

fn exec_js(globals: &Globals, opts: Opts) -> Result<Value> {
    let t_all = Instant::now();
    struct StopOnDrop(Option<PathBuf>);
    impl Drop for StopOnDrop {
        fn drop(&mut self) {
            if let Some(d) = &self.0 {
                native::run_stop(d);
            }
        }
    }
    let ephemeral;
    let named = globals.has_explicit_session().then(|| {
        (session::runtime_root(globals), globals.session_name())
    });
    let (dir, scratch) = if let Some((root, name)) = &named {
        let dir = root.join("native").join(format!("session-{name}"));
        fs::create_dir_all(&dir)?;
        (dir, None)
    } else {
        ephemeral = crate::resident::CommandTemp::new(
            tempfile::Builder::new().prefix("baku-run-").tempdir()?,
        );
        (ephemeral.path().to_path_buf(), crate::resident::scratch())
    };
    let renderer_dir = scratch.unwrap_or(&dir);
    let _stop_guard = StopOnDrop(if named.is_none() && scratch.is_none() {
        Some(dir.clone())
    } else {
        None
    });

    let (code, default_root) = if opts.script.is_empty() {
        (String::new(), std::env::current_dir()?)
    } else if opts.script == "-" {
        let mut buf = String::new();
        crate::resident::stdin().read_to_string(&mut buf)?;
        (buf, std::env::current_dir()?)
    } else {
        let p = PathBuf::from(&opts.script);
        let text = fs::read_to_string(&p)
            .with_context(|| format!("error[BA404]: cannot read script '{}'", p.display()))?;
        let parent = p
            .parent()
            .filter(|x| !x.as_os_str().is_empty())
            .map(Path::to_path_buf)
            .unwrap_or_else(|| PathBuf::from("."));
        (text, parent)
    };
    let daemon = globals.daemon
        || globals.socket.is_some()
        || (named.is_some() && native::reserved(globals)?);
    let explicit_root = opts.root.clone();
    let root = opts.root.clone().unwrap_or(default_root);
    let cwd = std::env::current_dir()?;
    if daemon {
        return exec_js_daemon(globals, &opts, &code, &root, &cwd, true, t_all);
    }
    for inp in &opts.inputs {
        let abs = if inp.is_absolute() {
            inp.clone()
        } else {
            cwd.join(inp)
        };
        let import_root = explicit_root.clone().unwrap_or_else(|| {
            abs.parent()
                .map(Path::to_path_buf)
                .unwrap_or_else(|| cwd.clone())
        });
        let quoted = serde_json::to_string(&abs.display().to_string())?;
        if let Err(err) = native::run_script(
            &dir,
            &json!({
                "code": format!("ba.shape.import({quoted});"),
                "root": import_root,
            }),
        ) {
            if named.is_some() && err.is::<ba_native_script::FallbackRequired>() && !globals.native_strict {
                return exec_js_daemon(globals, &opts, &code, &root, &cwd, true, t_all);
            }
            return Err(err);
        }
    }

    let slot_already_held = std::env::var_os("BA_GPU_SLOT_HELD").is_some_and(|s| !s.is_empty());
    let uses_gpu_physics = code.contains("cloth(")
        || code.contains("fluid(")
        || code.contains("rigid(")
        || code.contains("cloth.solve")
        || code.contains("fluid.solve")
        || code.contains("rigid.solve")
        || code.contains("physics(");
    let needs_gpu_render = opts.device != "CPU"
        && (opts.views.is_some() || opts.render.is_some() || opts.frames.is_some());
    let mut gpu_admission = if uses_gpu_physics && !slot_already_held {
        crate::gpu_cmd::acquire(globals, "ba-run-physics")
            .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?
    } else {
        None
    };
    let mut gpu_wait_ms = crate::gpu_cmd::wait_ms(&gpu_admission);

    let (rw, rh) = opts
        .size
        .unwrap_or(if opts.preview { (400, 400) } else { (960, 960) });
    let mut wrapped = format!("ba.shape._setRes({rw},{rh});\n");
    wrapped.push_str(&code);
    let t_script = Instant::now();
    let mut script_res = match native::run_script(
        &dir,
        &json!({
            "code": wrapped,
            "root": root,
            "params": opts.params(),
        }),
    ) {
        Ok(result) => result,
        Err(err) if named.is_some()
            && err.is::<ba_native_script::FallbackRequired>()
            && !globals.native_strict =>
        {
            drop(gpu_admission);
            return exec_js_daemon(globals, &opts, &code, &root, &cwd, false, t_all);
        }
        Err(err) => return Err(err),
    };
    let script_ms = t_script.elapsed().as_secs_f64() * 1000.0;
    if let Some((root, name)) = &named && !code.trim().is_empty() {
        crate::macro_cmd::record_native_journal(root, name, "script.run", &json!({ "code": &code, "params": opts.params() }));
    }
    if !needs_gpu_render {
        gpu_admission = None;
    } else if gpu_admission.is_none() && !slot_already_held {
        gpu_admission = crate::gpu_cmd::acquire(globals, "ba-run")
            .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?;
        gpu_wait_ms += crate::gpu_cmd::wait_ms(&gpu_admission);
    }

    let (w, h) = opts
        .size
        .unwrap_or(if opts.preview { (400, 400) } else { (960, 960) });
    let spp = opts.spp.unwrap_or(if opts.preview { 8 } else { 32 });
    let mut artifacts = Map::new();

    let t_render = Instant::now();
    if let Some(ref views_name) = opts.views {
        let out_path = opts
            .render
            .clone()
            .unwrap_or_else(|| PathBuf::from("contact_sheet.png"));
        let _guard = native::lock(&dir)?;
        let sheet = render_contact_sheet(
            renderer_dir,
            &dir,
            &root,
            views_name,
            &out_path,
            opts.size.unwrap_or((480, 480)),
            spp,
            &opts.device,
            opts.denoise,
        )?;
        artifacts.insert("contact_sheet".into(), sheet);
    } else if let Some(ref render_path) = opts.render {
        let r = native::run_render_in(
            renderer_dir,
            &dir,
            "render.frame",
            &json!({
                "path": render_path,
                "width": w,
                "height": h,
                "samples": spp,
                "device": opts.device,
                "denoise": opts.denoise,
            }),
        )?;
        artifacts.insert(
            "render".into(),
            json!({
                "path": render_path, "width": w, "height": h, "samples": spp,
                "device": r["device"], "denoise": opts.denoise,
                "render_ms": r["render_ms"], "clipped_pct": r["stats"]["clipped_pct"],
            }),
        );
    }
    if let Some(frames) = opts.frames {
        let out_dir = opts
            .out_dir
            .clone()
            .unwrap_or_else(|| PathBuf::from("frames"));
        fs::create_dir_all(&out_dir)?;
        let (fw, fh) = opts.frame_size.unwrap_or((w, h));
        let fspp = opts.frame_spp.unwrap_or(spp);
        let mut rendered = Vec::with_capacity(frames as usize);
        let mut animated = false;
        if frames > 0 {
            let _guard = native::lock(&dir)?;
            let mut staged = open_for_script(&dir)?;
            let result = (|| -> Result<()> {
                for f in 1..=frames {
                    let code = format!(
                        "ba.shape._setRes({fw},{fh}); const animated=ba.shape._evalFrame({f}); return {{animated, selection:{}}};",
                        native::RENDER_SELECTION,
                    );
                    let mut ev = staged.run("script.run", &json!({ "code": code, "root": root }))?;
                    animated |= ev["result"]["animated"] == true;
                    let path = out_dir.join(format!("frame_{f:04}.png"));
                    native::render_staged_with_selection(
                        renderer_dir,
                        &mut staged,
                        &dir,
                        "render.frame",
                        &json!({
                            "path": path, "frame": f, "width": fw, "height": fh,
                            "samples": fspp, "device": opts.device, "denoise": opts.denoise,
                        }),
                        ev["result"]["selection"].take(),
                    )?;
                    rendered.push(path);
                }
                if animated {
                    let _ = staged.run("script.run", &json!({ "code": "ba.shape._evalFrame(1);", "root": root }));
                }
                Ok(())
            })();
            // As before, render errors leave any successful frame evaluations
            // (including the one just rendered) in the session.
            staged.commit()?;
            result?;
        }
        artifacts.insert(
            "sequence".into(),
            json!({ "out_dir": out_dir, "frames": frames, "animated": animated, "files": rendered }),
        );
    }
    let render_ms = t_render.elapsed().as_secs_f64() * 1000.0;
    drop(gpu_admission);

    let t_export = Instant::now();
    if let Some(ref glb) = opts.out_glb {
        let report = native::run_export(&dir, "export.glb", glb)?;
        let bytes = fs::metadata(glb).map(|m| m.len()).unwrap_or(0);
        let mut artifact = json!({ "path": glb, "bytes": bytes });
        if let Some(warnings) = report.get("warnings") {
            artifact["warnings"] = warnings.clone();
        }
        artifacts.insert("glb".into(), artifact);
    }
    if let Some(ref blend) = opts.save_blend {
        native::run_export(&dir, "session.save", blend)?;
        let bytes = fs::metadata(blend).map(|m| m.len()).unwrap_or(0);
        artifacts.insert("blend".into(), json!({ "path": blend, "bytes": bytes }));
        if let Some(norm_blend) = ba_core::cam_sidecar::normalize_scene_path(&blend.to_string_lossy()) {
            let rendered_out = if opts.views.is_some() {
                Some(opts.render.clone().unwrap_or_else(|| PathBuf::from("contact_sheet.png")))
            } else {
                opts.render.clone()
            };
            if let Some(img_out) = rendered_out {
                let sc_file = ba_core::cam_sidecar::cam_sidecar_path(&img_out);
                if let Ok(raw) = fs::read(&sc_file)
                    && let Ok(mut sc) = serde_json::from_slice::<ba_core::cam_sidecar::CamSidecar>(&raw)
                    && sc.scene_path.as_deref() != Some(norm_blend.as_str())
                {
                    sc.scene_path = Some(norm_blend);
                    ba_core::cam_sidecar::write_cam_sidecar(&img_out, &sc);
                }
            }
        }
    }
    let export_ms = t_export.elapsed().as_secs_f64() * 1000.0;

    let round2 = |v: f64| (v * 100.0).round() / 100.0;
    let mut env = json!({
        "ok": true,
        "schema": "baku.run/1",
        "engine": "ba-core",
        "libbaku_loaded": false,
        "elapsed_ms": {
            "script": round2(script_ms),
            "gpu_wait": round2(gpu_wait_ms),
            "render": round2(render_ms),
            "export": round2(export_ms),
            "total": round2(t_all.elapsed().as_secs_f64() * 1000.0),
        },
    });
    env["result"] = script_res["result"].take();
    env["logs"] = script_res["logs"].take();
    env["artifacts"] = Value::Object(artifacts);
    if opts.qa && !script_res["qa"].is_null() {
        env["qa"] = script_res["qa"].take();
    }
    Ok(env)
}

fn exec_js_daemon(
    globals: &Globals,
    opts: &Opts,
    code: &str,
    root: &Path,
    cwd: &Path,
    open_inputs: bool,
    started: Instant,
) -> Result<Value> {
    ensure!(!globals.native_strict, "--native-strict forbids running JavaScript in ba-daemon");
    ensure!(
        opts.render.is_none() && opts.views.is_none() && opts.frames.is_none() && !opts.preview,
        "This script requires ba-daemon; use script.run and a separate render command instead of shape render options"
    );
    if open_inputs {
        ensure!(
            opts.inputs.len() <= 1 && opts.inputs.iter().all(|path| {
                path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("blend"))
            }),
            "A daemon run can open one .blend with --in; use a separate import command for other assets"
        );
    }
    crate::resident::require_local()?;
    let call = |cmd, args| {
        daemon_exchange(globals, cmd, args)
            .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))
    };
    let name = globals.session_name();
    if globals.socket.is_none() {
        native::handoff_core_session_to_daemon(globals, &name, "JavaScript requires ba-daemon")
            .map_err(|e| anyhow::anyhow!("{}: {}", e.code, e.message))?;
    }
    if open_inputs && let Some(input) = opts.inputs.first() {
        call("session.open", json!({"path": cwd.join(input)}))?;
    }
    let t_script = Instant::now();
    let mut result = call("script.run", json!({
        "code": code,
        "root": root.canonicalize()?,
        "params": opts.params(),
    }))?;
    let script_ms = t_script.elapsed().as_secs_f64() * 1000.;
    let t_export = Instant::now();
    let mut artifacts = Map::new();
    for (kind, path, cmd) in [
        ("blend", &opts.save_blend, "session.save"),
        ("glb", &opts.out_glb, "export.glb"),
    ] {
        if let Some(path) = path {
            let mut report = call(cmd, json!({"path": cwd.join(path)}))?;
            let bytes = fs::metadata(path).map(|meta| meta.len()).unwrap_or(0);
            let mut artifact = json!({"path": path, "bytes": bytes});
            if let Some(warnings) = report.as_object_mut().and_then(|report| report.remove("warnings")) {
                artifact["warnings"] = warnings;
            }
            artifacts.insert(kind.into(), artifact);
        }
    }
    let round = |elapsed: f64| (elapsed * 100.).round() / 100.;
    let mut envelope = json!({
        "ok": true, "schema": "baku.run/1", "engine": "ba-daemon", "session": name,
        "result": result["result"].take(), "logs": result["logs"].take(), "artifacts": artifacts,
        "elapsed_ms": {
            "script": round(script_ms), "gpu_wait": 0, "render": 0,
            "export": round(t_export.elapsed().as_secs_f64() * 1000.),
            "total": round(started.elapsed().as_secs_f64() * 1000.),
        }
    });
    if opts.qa && !result["qa"].is_null() {
        envelope["qa"] = result["qa"].take();
    }
    Ok(envelope)
}

pub(crate) fn exec_program_run_command(globals: &Globals, params: &Value) -> i32 {
    let t_all = Instant::now();
    let cwd = match std::env::current_dir() {
        Ok(d) => d,
        Err(e) => {
            let err = CliError::internal(e.to_string());
            output::print_error(&err, globals.pretty);
            return err.exit;
        }
    };
    let Some(map) = params.as_object() else {
        let err = CliError::validation("program.run parameters must be a JSON object");
        output::print_error(&err, globals.pretty);
        return err.exit;
    };
    let has_plugin = map.get("plugin").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let has_code = map.get("code").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    let has_path = map.get("path").and_then(Value::as_str).is_some_and(|s| !s.is_empty());
    if has_plugin && (has_code || has_path) {
        let err = CliError::validation("program.run accepts either plugin or code/path, not both");
        output::print_error(&err, globals.pretty);
        return err.exit;
    }
    if has_code && has_path {
        let err = CliError::validation("program.run accepts either code or path, not both");
        output::print_error(&err, globals.pretty);
        return err.exit;
    }
    if !has_plugin && !has_code && !has_path {
        let err = CliError::validation("program.run requires one of code, path or plugin");
        output::print_error(&err, globals.pretty);
        return err.exit;
    }

    let mut req_params = Map::new();
    let (compile_ms, cache_hit) = if has_plugin {
        req_params.insert("plugin".into(), map["plugin"].clone());
        (0.0, false)
    } else {
        let (source, display_name) = if let Some(code) = map.get("code").and_then(Value::as_str) {
            (code.to_owned(), "<inline>".to_owned())
        } else {
            let raw_path = map["path"].as_str().unwrap();
            let p = PathBuf::from(raw_path);
            match fs::read_to_string(&p) {
                Ok(text) => (text, raw_path.to_owned()),
                Err(e) => {
                    let err = CliError::not_found(format!(
                        "cannot read Blood program '{}': {e}",
                        p.display()
                    ));
                    output::print_error(&err, globals.pretty);
                    return err.exit;
                }
            }
        };
        let runtime_root = session::runtime_root(globals);
        let compiled = match blood_compile::compile_or_cached(&runtime_root, &source, &display_name) {
            Ok(c) => c,
            Err(err) => {
                let ce = if let Some(te) = err.downcast_ref::<blood_compile::BloodToolchainError>() {
                    CliError::new("BLOOD_COMPILE_ERROR", te.message.clone())
                        .with_hint(te.fix_hint.clone())
                } else if let Some(b) = err.downcast_ref::<blood_compile::BloodCompileError>() {
                    CliError::new("BLOOD_COMPILE_ERROR", b.diagnostics.clone())
                } else {
                    CliError::new("BLOOD_COMPILE_ERROR", format!("{err:#}"))
                };
                output::print_error(&ce, globals.pretty);
                return ce.exit;
            }
        };
        req_params.insert("plugin".into(), json!(compiled.plugin_path));
        (compiled.compile_ms, compiled.cache_hit)
    };

    let work_cwd = map
        .get("cwd")
        .or_else(|| map.get("root"))
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(|s| abs_path(&cwd, Path::new(s)))
        .unwrap_or_else(|| cwd.clone());
    req_params.insert("cwd".into(), json!(work_cwd));
    if let Some(denoise) = map.get("denoise") {
        req_params.insert("denoise".into(), denoise.clone());
    }
    if let Some(include_qa) = map.get("include_qa") {
        req_params.insert("include_qa".into(), include_qa.clone());
    }
    if let Some(inputs) = map.get("inputs").and_then(Value::as_array) {
        let abs_inputs: Vec<String> = inputs
            .iter()
            .filter_map(Value::as_str)
            .map(|s| abs_path(&cwd, Path::new(s)).display().to_string())
            .collect();
        if !abs_inputs.is_empty() {
            req_params.insert("inputs".into(), json!(abs_inputs));
        }
    }
    if let Some(post_render) = map.get("post_render") {
        req_params.insert("post_render".into(), post_render.clone());
    } else if map.get("render").is_some() || map.get("views").is_some() {
        let mut post_render = Map::new();
        let device = map.get("device").and_then(Value::as_str).unwrap_or("CPU");
        post_render.insert("device".into(), json!(device));
        let spp = map.get("spp").and_then(Value::as_u64).unwrap_or(32) as u32;
        let (w, h) = match map.get("size").and_then(Value::as_str) {
            Some(sz) => match parse_size(sz) {
                Ok(wh) => wh,
                Err(e) => {
                    let err = CliError::validation(format!("{e:#}"));
                    output::print_error(&err, globals.pretty);
                    return err.exit;
                }
            },
            None => (960, 960),
        };
        if let Some(preset) = map.get("views").and_then(Value::as_str) {
            let out_sheet = map
                .get("render")
                .and_then(Value::as_str)
                .map(|p| abs_path(&cwd, Path::new(p)))
                .unwrap_or_else(|| cwd.join("contact_sheet.png"));
            post_render.insert(
                "views".into(),
                json!({
                    "preset": preset,
                    "path": out_sheet,
                    "width": w,
                    "height": h,
                    "samples": spp,
                }),
            );
        } else if let Some(still) = map.get("render").and_then(Value::as_str) {
            post_render.insert(
                "still".into(),
                json!({
                    "path": abs_path(&cwd, Path::new(still)),
                    "width": w,
                    "height": h,
                    "samples": spp,
                }),
            );
        }
        req_params.insert("post_render".into(), Value::Object(post_render));
    }

    match daemon_exchange(globals, "program.run", Value::Object(req_params)) {
        Ok(mut res) => {
            if !has_plugin {
                res["compile_ms"] = json!(compile_ms);
                res["cache_hit"] = json!(cache_hit);
            }
            let _ = t_all;
            output::print_json(&res, globals.pretty);
            0
        }
        Err(e) => {
            output::print_error(&e, globals.pretty);
            e.exit
        }
    }
}

pub fn run(globals: &Globals, args: &[String]) -> i32 {
    let opts = match parse_opts(args) {
        Ok(Some(opts)) => opts,
        Ok(None) => {
            output::print_text(crate::shape_guide::run_help());
            return 0;
        }
        Err(err) => {
            let e = CliError::new("SHAPE_ERROR", format!("{err:#}"));
            output::print_error(&e, globals.pretty);
            return e.exit;
        }
    };

    let directory_entry = !matches!(opts.script.as_str(), "" | "-")
        && Path::new(&opts.script).is_dir();
    if opts.blood || opts.script.ends_with(".blood") || directory_entry {
        let use_daemon = globals.has_explicit_session() || globals.socket.is_some() || globals.daemon;
        if use_daemon {
            if globals.native_strict {
                let err = CliError::new(
                    "FallbackRequired",
                    "FallbackRequired: Blood hot-load requires warm ba-daemon",
                );
                output::print_error(&err, globals.pretty);
                return err.exit;
            }
            // Reroute before reading stdin or compiling: a named session may
            // need a native-to-daemon handoff, which can only run locally.
            if crate::resident::reroute().is_err() {
                return crate::resident::REROUTE_EXIT;
            }
        }
        return match exec_blood(globals, opts, directory_entry, use_daemon) {
            Ok(val) => {
                output::print_json(&val, globals.pretty);
                0
            }
            Err(e) => {
                output::print_error(&e, globals.pretty);
                e.exit
            }
        };
    }

    // Imports are separate transactions: a subsequent daemon fallback must not
    // replay them after the resident CLI has already changed the named scene.
    if globals.has_explicit_session() && !opts.inputs.is_empty() && !globals.native_strict
        && crate::resident::reroute().is_err()
    {
        return crate::resident::REROUTE_EXIT;
    }
    match exec_js(globals, opts) {
        Ok(val) => {
            output::print_json(&val, globals.pretty);
            0
        }
        Err(err) if err.is::<crate::resident::Reroute>() => crate::resident::REROUTE_EXIT,
        Err(err) => {
            let msg = format!("{err:#}");
            let e = CliError::new("SHAPE_ERROR", msg);
            output::print_error(&e, globals.pretty);
            e.exit
        }
    }
}