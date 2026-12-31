//! Transactional `ba run` for JavaScript and Blood 0.0.28, and `ba program.run` for Blood.
//! Blood programs compile into `<runtime>/blood-cache/` and execute in-place
//! on the session daemon's warm `NativeEngine` via `BaHostApi`.

use crate::{blood_compile, client, error::CliError, native, output, session};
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

pub(crate) struct Opts {
    pub(crate) script: String,
    pub(crate) blood: bool,
    pub(crate) inputs: Vec<PathBuf>,
    pub(crate) root: Option<PathBuf>,
    pub(crate) script_args: Vec<(String, String)>,
    pub(crate) render: Option<PathBuf>,
    pub(crate) preview: bool,
    pub(crate) preset: Option<String>,
    pub(crate) views: Option<String>,
    pub(crate) rulers: bool,
    pub(crate) at_frame: Option<u32>,
    pub(crate) targets: Vec<String>,
    pub(crate) steps: u32,
    pub(crate) columns: u32,
    pub(crate) size: Option<(u32, u32)>,
    pub(crate) spp: Option<u32>,
    pub(crate) device: String,
    pub(crate) device_explicit: bool,
    pub(crate) denoise: bool,
    pub(crate) out_glb: Option<PathBuf>,
    pub(crate) save_blend: Option<PathBuf>,
    pub(crate) frames: Option<u32>,
    pub(crate) frame_list: Vec<i32>,
    pub(crate) frame_start: Option<i32>,
    pub(crate) frame_end: Option<i32>,
    pub(crate) width: Option<u32>,
    pub(crate) height: Option<u32>,
    pub(crate) file_format: Option<String>,
    pub(crate) film_transparent: Option<bool>,
    pub(crate) frame_size: Option<(u32, u32)>,
    pub(crate) frame_spp: Option<u32>,
    pub(crate) out_dir: Option<PathBuf>,
    pub(crate) worker: Option<String>,
    pub(crate) remote_run: bool,
    pub(crate) pull_scene: Option<PathBuf>,
    pub(crate) ext_sources: Vec<String>,
    pub(crate) bake_actors: bool,
    pub(crate) qa: bool,
    pub(crate) reset: bool,
}

impl Default for Opts {
    fn default() -> Self {
        Self {
            script: String::new(),
            blood: false,
            inputs: Vec::new(),
            root: None,
            script_args: Vec::new(),
            render: None,
            preview: false,
            preset: None,
            views: None,
            rulers: false,
            at_frame: None,
            targets: Vec::new(),
            steps: 12,
            columns: 0,
            size: None,
            spp: None,
            device: "CPU".into(),
            device_explicit: false,
            denoise: true,
            out_glb: None,
            save_blend: None,
            frames: None,
            frame_list: Vec::new(),
            frame_start: None,
            frame_end: None,
            width: None,
            height: None,
            file_format: None,
            film_transparent: None,
            frame_size: None,
            frame_spp: None,
            out_dir: None,
            worker: None,
            remote_run: false,
            pull_scene: None,
            ext_sources: Vec::new(),
            bake_actors: false,
            qa: true,
            reset: false,
        }
    }
}

/// Canonical flags accepted by the run parser (aliases and global flags omitted).
const RUN_FLAGS: &str = "--render, --preview, --preset, --views, --size, --spp, --device, --denoise, --no-denoise, --at, --target, --steps, --columns, --rulers, --frames, --frame-start, --frame-end, --width, --height, --file-format, --film-transparent, --frame-size, --frame-spp, --out-dir, --out, --save, --in, --root, --arg, --blood, --qa, --no-qa, --reset, --worker, --remote-run, --pull-scene, --ext-source, --bake-actors";

pub(crate) fn parse_size(s: &str) -> Result<(u32, u32)> {
    s.split_once(['x', 'X'])
        .and_then(|(w, h)| Some((w.parse().ok()?, h.parse().ok()?)))
        .filter(|&(w, h): &(u32, u32)| w > 0 && h > 0)
        .with_context(|| format!("the render size is '{s}' | fix: pass width x height in pixels, such as 960x540"))
}

/// The whole number given to `flag`.
pub(crate) fn whole<T: std::str::FromStr>(flag: &str, raw: &str) -> Result<T> {
    let raw = raw.trim();
    raw.parse()
        .ok()
        .with_context(|| format!("{flag} is '{raw}' | fix: pass a whole number, such as {flag} 24"))
}

/// The whole number above 0 given to `flag`.
pub(crate) fn positive(flag: &str, raw: &str) -> Result<u32> {
    let raw = raw.trim();
    raw.parse()
        .ok()
        .filter(|&n| n > 0)
        .with_context(|| format!("{flag} is '{raw}' | fix: pass a whole number above 0, such as {flag} 12"))
}

pub(crate) fn parse_frame_arg(s: &str) -> Result<u32> {
    let digits = s.strip_prefix('f').or_else(|| s.strip_prefix('F')).unwrap_or(s);
    digits
        .parse::<u32>()
        .ok()
        .with_context(|| format!("--at is '{s}' | fix: pass a frame number of 0 or more, such as --at 6"))
}

pub(crate) fn parse_device(s: &str) -> Result<String> {
    let d = s.trim().to_ascii_uppercase();
    ensure!(
        matches!(d.as_str(), "CPU" | "GPU" | "AUTO" | "OPTIX" | "METAL"),
        "--device is '{s}' | fix: pass CPU, GPU, AUTO, OPTIX or METAL"
    );
    Ok(d)
}

pub(crate) fn parse_preset(s: &str) -> Result<String> {
    let p = s.trim().to_ascii_lowercase();
    ensure!(
        matches!(p.as_str(), "workbench" | "wireframe"),
        "--preset is '{s}' | fix: pass workbench or wireframe"
    );
    Ok(p)
}

impl Opts {
    fn params(&self) -> Map<String, Value> {
        self.script_args.iter().map(|(key, value)| {
            let value = serde_json::from_str(value).unwrap_or_else(|_| Value::String(value.clone()));
            (key.clone(), value)
        }).collect()
    }

    pub(crate) fn is_fast_preset(&self) -> bool {
        matches!(self.preset.as_deref(), Some("workbench" | "wireframe"))
    }

    pub(crate) fn effective_device(&self) -> &str {
        if self.is_fast_preset() && !self.device_explicit {
            "AUTO"
        } else {
            &self.device
        }
    }

    fn device_needs_gpu_slot(&self) -> bool {
        let dev = self.effective_device();
        if dev == "CPU" {
            return false;
        }
        if self.is_fast_preset()
            && (!self.device_explicit || dev == "AUTO")
            && std::env::var("BAKU_GPU").as_deref() == Ok("0")
        {
            return false;
        }
        true
    }
}

pub(crate) use blood_compile::parse_script_kv;
use blood_compile::parse_trailing_script_args;

fn parse_opts(args: &[String]) -> Result<Opts> {
    let mut opts = Opts::default();
    let mut i = 0;
    while i < args.len() {
        let a = args[i].as_str();
        let next = |i: &mut usize, flag: &str| -> Result<String> {
            *i += 1;
            args.get(*i)
                .cloned()
                .with_context(|| format!("{flag} has no value | fix: write the value after it, or leave {flag} out"))
        };
        match a {
            "-h" | "--help" => bail!("{}", crate::shape_guide::lookup("run").unwrap_or_default()),
            "--blood" => opts.blood = true,
            "--rulers" => opts.rulers = true,
            "--at" | "--frame" => opts.at_frame = Some(parse_frame_arg(&next(&mut i, a)?)?),
            "--target" => opts.targets.push(next(&mut i, "--target")?),
            "--steps" => {
                let v = next(&mut i, "--steps")?;
                opts.steps = positive("--steps", &v)?;
            }
            "--columns" => {
                let v = next(&mut i, "--columns")?;
                opts.columns = positive("--columns", &v)?;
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
            "--preset" => opts.preset = Some(parse_preset(&next(&mut i, "--preset")?)?),
            other if other.starts_with("--preset=") => {
                opts.preset = Some(parse_preset(&other["--preset=".len()..])?);
            }
            "--views" => opts.views = Some(next(&mut i, "--views")?),
            "--size" => opts.size = Some(parse_size(&next(&mut i, "--size")?)?),
            "--spp" | "--samples" => {
                let v = next(&mut i, a)?;
                opts.spp = Some(whole("--spp", &v)?);
            }
            "--device" => {
                opts.device = parse_device(&next(&mut i, "--device")?)?;
                opts.device_explicit = true;
            }
            "--denoise" => opts.denoise = true,
            "--no-denoise" => opts.denoise = false,
            "--out" => opts.out_glb = Some(PathBuf::from(next(&mut i, "--out")?)),
            "--save" => opts.save_blend = Some(PathBuf::from(next(&mut i, "--save")?)),
            "--frames" => {
                let v = next(&mut i, "--frames")?;
                #[cfg(feature = "farm")]
                parse_frames_spec(&v, &mut opts)?;
                #[cfg(not(feature = "farm"))]
                {
                    opts.frames = Some(whole("--frames", &v)?);
                }
            }
            other if other.starts_with("--frames=") => {
                let v = &other["--frames=".len()..];
                #[cfg(feature = "farm")]
                parse_frames_spec(v, &mut opts)?;
                #[cfg(not(feature = "farm"))]
                {
                    opts.frames = Some(whole("--frames", &v)?);
                }
            }
            "--frame_start" | "--frame-start" => {
                let v = next(&mut i, a)?;
                opts.frame_start = Some(whole("--frame_start", &v)?);
            }
            other if other.starts_with("--frame_start=") || other.starts_with("--frame-start=") => {
                let v = other.split_once('=').unwrap().1;
                opts.frame_start = Some(whole("--frame_start", v)?);
            }
            "--frame_end" | "--frame-end" => {
                let v = next(&mut i, a)?;
                opts.frame_end = Some(whole("--frame_end", &v)?);
            }
            other if other.starts_with("--frame_end=") || other.starts_with("--frame-end=") => {
                let v = other.split_once('=').unwrap().1;
                opts.frame_end = Some(whole("--frame_end", v)?);
            }
            "--width" => {
                let v = next(&mut i, a)?;
                opts.width = Some(positive("--width", &v)?);
            }
            other if other.starts_with("--width=") => {
                opts.width = Some(positive("--width", &other["--width=".len()..])?);
            }
            "--height" => {
                let v = next(&mut i, a)?;
                opts.height = Some(positive("--height", &v)?);
            }
            other if other.starts_with("--height=") => {
                opts.height = Some(positive("--height", &other["--height=".len()..])?);
            }
            "--file_format" | "--file-format" => {
                opts.file_format = Some(next(&mut i, a)?.to_ascii_uppercase());
            }
            other if other.starts_with("--file_format=") || other.starts_with("--file-format=") => {
                opts.file_format = Some(other.split_once('=').unwrap().1.to_ascii_uppercase());
            }
            "--film_transparent" | "--film-transparent" => {
                if let Some(peek) = args.get(i + 1)
                    && matches!(peek.to_ascii_lowercase().as_str(), "true" | "false" | "1" | "0" | "yes" | "no" | "on" | "off")
                {
                    i += 1;
                    opts.film_transparent = Some(matches!(peek.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"));
                } else {
                    opts.film_transparent = Some(true);
                }
            }
            other if other.starts_with("--film_transparent=") || other.starts_with("--film-transparent=") => {
                let v = other.split_once('=').unwrap().1;
                #[cfg(feature = "farm")]
                {
                    opts.film_transparent = Some(parse_bool_flag(v, "--film_transparent")?);
                }
                #[cfg(not(feature = "farm"))]
                {
                    opts.film_transparent = Some(matches!(v.to_ascii_lowercase().as_str(), "true" | "1" | "yes" | "on"));
                }
            }
            "--frame-size" => opts.frame_size = Some(parse_size(&next(&mut i, "--frame-size")?)?),
            "--frame-spp" => {
                let v = next(&mut i, "--frame-spp")?;
                opts.frame_spp =
                    Some(whole("--frame-spp", &v)?);
            }
            "--out-dir" | "--out_dir" => opts.out_dir = Some(PathBuf::from(next(&mut i, a)?)),
            other if other.starts_with("--out-dir=") || other.starts_with("--out_dir=") => {
                opts.out_dir = Some(PathBuf::from(other.split_once('=').unwrap().1));
            }
            "--worker" => opts.worker = Some(next(&mut i, a)?),
            other if other.starts_with("--worker=") => {
                opts.worker = Some(other["--worker=".len()..].to_owned());
            }
            "--remote-run" => opts.remote_run = true,
            "--pull-scene" => opts.pull_scene = Some(PathBuf::from(next(&mut i, a)?)),
            other if other.starts_with("--pull-scene=") => {
                opts.pull_scene = Some(PathBuf::from(&other["--pull-scene=".len()..]));
            }
            "--ext-source" => opts.ext_sources.push(next(&mut i, a)?),
            other if other.starts_with("--ext-source=") => {
                opts.ext_sources.push(other["--ext-source=".len()..].to_owned());
            }
            "--bake-actors" => opts.bake_actors = true,
            "--no-qa" => opts.qa = false,
            "--reset" => opts.reset = true,
            "--qa" | "--strict" | "--json" => {}
            other if other != "-" && other.starts_with('-') => {
                bail!(
                    "`ba run` has no flag '{other}' | fix: use one of {RUN_FLAGS}"
                );
            }
            pos => {
                ensure!(
                    opts.script.is_empty(),
                    "'{pos}' is a second script; `ba run` already has '{}' | fix: run one script at a time, and pass values to it as --arg name=value",
                    opts.script
                );
                opts.script = pos.to_owned();
            }
        }
        i += 1;
    }
    ensure!(
        !opts.script.is_empty() || !opts.inputs.is_empty(),
        "no script was given | fix: name a script, such as `ba run scene.blood --render hero.png`; use `-` for JavaScript stdin, `--blood -` for Blood stdin, or `--in file.blend` to open a scene"
    );
    Ok(opts)
}

fn abs_path(cwd: &Path, p: &Path) -> PathBuf {
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        cwd.join(p)
    }
}

use client::daemon_exchange;

const EPHEMERAL_IDLE_SHUTDOWN_SECS: u64 = 60;

static EPHEMERAL_SEQ: std::sync::atomic::AtomicU64 = std::sync::atomic::AtomicU64::new(0);

/// RAII guard that owns an ephemeral `ba-daemon` session created for a plain
/// `ba run` / `ba program.run` invocation (no `--session` / `--socket` / `--daemon`).
///
/// On drop (both success and error paths), cleanly stops the daemon via
/// `session.shutdown` (with SIGTERM/SIGKILL fallback if wedged) and removes its
/// socket, record, and lock files so zero daemons or stale sockets leak.
struct EphemeralDaemonGuard {
    paths: session::Paths,
    session_name: String,
}

impl EphemeralDaemonGuard {
    fn prepare(globals: &Globals) -> (Globals, Self) {
        Self::prepare_with_default_idle(globals, EPHEMERAL_IDLE_SHUTDOWN_SECS)
    }

    /// Prepare an ephemeral local session daemon for remote/cloud `ba run`,
    /// disabling idle auto-shutdown by default (`0`) so slow cloud pod
    /// provisioning / preset fallback (>60 s) never races the local daemon.
    /// `Drop` always stops and cleans up the daemon when `ba run` finishes.
    fn prepare_remote(globals: &Globals) -> (Globals, Self) {
        Self::prepare_with_default_idle(globals, 0)
    }

    fn prepare_with_default_idle(globals: &Globals, default_idle_secs: u64) -> (Globals, Self) {
        let nanos = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        let seq = EPHEMERAL_SEQ.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        let session_name = format!("run-{}-{nanos:x}-{seq}", std::process::id());
        let mut scoped = globals.clone();
        scoped.session = Some(session_name.clone());
        scoped.idle_shutdown_secs = Some(
            globals
                .idle_shutdown_secs
                .unwrap_or(default_idle_secs),
        );
        scoped.no_start = false;
        let paths = session::Paths::from_globals(&scoped);
        (scoped, Self { paths, session_name })
    }
}

impl Drop for EphemeralDaemonGuard {
    fn drop(&mut self) {
        let mgr = self.paths.manager();
        let life_lock = mgr.life_lock_path(&self.session_name).ok();
        let exited = match mgr.stop_with(&self.session_name, true) {
            Ok(outcome) if !outcome.was_running || outcome.stopped => true,
            _ => life_lock
                .as_deref()
                .is_some_and(|p| !ba_supervisor::probe(p).is_alive()),
        };
        if !exited {
            return;
        }
        let _ = session::tombstone(&self.paths, &self.session_name);
        if let Some(p) = life_lock {
            let _ = fs::remove_file(p);
        }
        if let Ok(p) = mgr.lock_path(&self.session_name) {
            let _ = fs::remove_file(p);
        }
        let sock = ba_supervisor::socket_path_for(&self.paths.runtime_root(), &self.session_name);
        let _ = fs::remove_file(sock);
    }
}

fn source_needs_gpu(device: &str, source: &str) -> bool {
    device != "CPU"
        || source.contains(".blood_jet(")
        || source.contains(".jet(")
        || source.contains(".blood_rain(")
        || source.contains(".rain(")
        || source.contains(".vdb_smoke(")
        || source.contains(".cloth(")
        || source.contains(".soft_body(")
        || source.contains(".hair(")
        || source.contains(".hair_groom(")
        || source.contains(".hair_groom_ex(")
        || source.contains(".hair_settle(")
        || source.contains(".hair_settle_ex(")
        || source.contains(".fur_children(")
        || source.contains(".rigid(")
}

fn exec_blood(globals: &Globals, opts: Opts) -> std::result::Result<Value, CliError> {
    let t_all = Instant::now();
    let cwd = std::env::current_dir().map_err(|e| CliError::internal(e.to_string()))?;

    let mut req_params = Map::new();
    let (source_for_gpu_hint, display_name, entry_for_modules) = if opts.script.is_empty() {
        let code = "use baku\npub fn run(s: baku.Scene) {\n    let _ = s\n}\n".to_owned();
        req_params.insert("code".into(), json!(code));
        (code, "<inline>".to_owned(), None)
    } else if opts.script == "-" {
        let mut buf = String::new();
        std::io::stdin()
            .read_to_string(&mut buf)
            .map_err(|e| CliError::validation(format!("cannot read stdin: {e}")))?;
        if buf.is_empty() {
            return Err(CliError::validation("cannot read stdin: empty input")
                .with_hint("Pass a Blood script on stdin, such as `ba run --blood - < scene.blood`."));
        }
        req_params.insert("code".into(), json!(buf));
        (buf, "<inline>".to_owned(), None)
    } else {
        let raw_path = abs_path(&cwd, Path::new(&opts.script));
        let is_dir = raw_path.is_dir();
        let entry = if is_dir {
            raw_path.join("main.blood")
        } else {
            raw_path.clone()
        };
        let text = fs::read_to_string(&entry).map_err(|e| {
            CliError::not_found(format!(
                "cannot read Blood script '{}': {e}",
                entry.display()
            ))
        })?;
        let display = entry.display().to_string();
        req_params.insert("path".into(), json!(raw_path));
        (text, display, Some((entry, is_dir)))
    };

    // When spawning an ephemeral daemon (which inherits this process's extension
    // environment), fail fast on uninstalled `use <ext>;` imports before starting
    // a daemon or acquiring a GPU slot.
    let use_existing_daemon =
        globals.has_explicit_session() || globals.socket.is_some() || globals.daemon;
    if !use_existing_daemon {
        let work_cwd = opts
            .root
            .as_deref()
            .map(|r| abs_path(&cwd, r))
            .unwrap_or_else(|| cwd.clone());
        let modules = match &entry_for_modules {
            Some((entry, is_dir)) => {
                blood_compile::collect_local_modules(entry, *is_dir).unwrap_or_default()
            }
            None => Vec::new(),
        };
        if let Some(ce) = blood_compile::check_missing_extension_imports_in(
            &source_for_gpu_hint,
            &display_name,
            &modules,
            Some(&work_cwd),
        ) {
            return Err(CliError::new("BLOOD_COMPILE_ERROR", ce.diagnostics).with_hint(ce.fix_hint));
        }
    }

    let needs_gpu = opts.device_needs_gpu_slot() || source_needs_gpu("CPU", &source_for_gpu_hint);
    exec_blood_inner(globals, &cwd, opts, req_params, None, None, None, needs_gpu, t_all)
}

/// Source to retry on an ephemeral `ba-daemon` when a pre-compiled direct plugin
/// is rejected with `BA_HOTLOAD_OTHER_BUILD` (for example, `BAKU_DAEMON_BIN`
/// points to a daemon built with a different host ABI).
pub(crate) enum FallbackSource {
    Path(PathBuf),
    Code(String),
}

fn is_hotload_other_build(err: &CliError) -> bool {
    err.details.as_ref().is_some_and(|d| {
        d.get("status").and_then(Value::as_i64) == Some(100)
            && d.get("entry_invoked").and_then(Value::as_bool) == Some(false)
    })
}

fn is_untrusted_plugin_root(err: &CliError) -> bool {
    err.code == "VALIDATION_ERROR"
        && (err
            .message
            .contains("PERMISSION_DENIED: program.run refuses plugin")
            || err.message.contains("trusted cache directory"))
}

fn apply_fallback_source(params: &mut Map<String, Value>, cwd: &Path, fb: &FallbackSource) {
    params.remove("plugin");
    match fb {
        FallbackSource::Path(p) => {
            params.insert("path".into(), json!(abs_path(cwd, p)));
        }
        FallbackSource::Code(c) => {
            params.insert("code".into(), json!(c));
        }
    }
}

/// `script` names a precompiled program in errors; its plugin does not carry the name.
fn exchange_program_run_with_fallback(
    script: &str,
    scoped_globals: &Globals,
    cwd: &Path,
    mut req_params: Map<String, Value>,
    allow_fallback: bool,
    fallback: Option<&FallbackSource>,
    expected_abi_tag: Option<u64>,
) -> std::result::Result<(Value, bool), CliError> {
    let run = |params| {
        daemon_exchange(scoped_globals, "program.run", Value::Object(params)).map_err(|mut err| {
            let place = format!("{}:", ba_commands::handlers::blood::SCRIPT_PLACEHOLDER);
            err.message = err.message.replace(&place, &format!("{script}:"));
            err
        })
    };
    if allow_fallback && let Some(fb) = fallback {
        use crate::host_bridge::{DirectHostProbe, cli_probe_direct_host};
        let needs_source_fallback = match cli_probe_direct_host(scoped_globals) {
            DirectHostProbe::Legacy => true,
            DirectHostProbe::Direct(tag) => {
                expected_abi_tag.is_some_and(|exp| exp != 0 && tag != exp)
            }
            DirectHostProbe::Unavailable | DirectHostProbe::AuthError(_) => false,
        };
        if needs_source_fallback {
            apply_fallback_source(&mut req_params, cwd, fb);
            let res = run(req_params)?;
            return Ok((res, true));
        }
    }
    let allow_socket_fallback = scoped_globals.socket.is_some() && fallback.is_some();
    let retry_params = if (allow_fallback || allow_socket_fallback) && fallback.is_some() {
        Some(req_params.clone())
    } else {
        None
    };
    match run(req_params) {
        Ok(res) => Ok((res, false)),
        Err(err) => {
            let should_retry = (allow_fallback && is_hotload_other_build(&err))
                || (allow_socket_fallback && is_untrusted_plugin_root(&err));
            if should_retry && let (Some(mut retry), Some(fb)) = (retry_params, fallback) {
                apply_fallback_source(&mut retry, cwd, fb);
                let res = run(retry)?;
                Ok((res, true))
            } else {
                Err(err)
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_compiled_blood(
    globals: &Globals,
    cwd: &Path,
    opts: Opts,
    compiled: blood_compile::CompiledBlood,
    fallback: Option<&FallbackSource>,
    expected_abi_tag: Option<u64>,
    source_needs_gpu: bool,
    t_all: Instant,
) -> std::result::Result<Value, CliError> {
    let mut req_params = Map::new();
    req_params.insert("plugin".into(), json!(compiled.plugin_path));
    let needs_gpu = opts.device_needs_gpu_slot() || source_needs_gpu;
    exec_blood_inner(
        globals,
        cwd,
        opts,
        req_params,
        Some(&compiled),
        fallback,
        expected_abi_tag,
        needs_gpu,
        t_all,
    )
}

#[allow(clippy::too_many_arguments)]
fn exec_blood_inner(
    globals: &Globals,
    cwd: &Path,
    opts: Opts,
    mut req_params: Map<String, Value>,
    precompiled: Option<&blood_compile::CompiledBlood>,
    fallback: Option<&FallbackSource>,
    expected_abi_tag: Option<u64>,
    needs_gpu: bool,
    t_all: Instant,
) -> std::result::Result<Value, CliError> {
    let cwd = cwd.to_path_buf();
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
        post_render.insert("device".into(), json!(opts.effective_device()));
        if let Some(ref render_preset) = opts.preset {
            post_render.insert("preset".into(), json!(render_preset));
        }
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

    let use_existing_daemon =
        globals.has_explicit_session() || globals.socket.is_some() || globals.daemon;
    let round2 = |v: f64| (v * 100.0).round() / 100.0;

    // Always execute Blood plugins inside `ba-daemon` (never in-process inside `bin/ba`,
    // which intentionally lacks `disable-library-validation` on notarized macOS builds).
    let (scoped_globals, _ephemeral_guard, _gpu_guard) = if use_existing_daemon {
        if globals.socket.is_none() {
            let session_name = globals.session_name();
            native::handoff_core_session_to_daemon(
                globals,
                &session_name,
                "Blood hot-load requires warm ba-daemon",
            )?;
        }
        (globals.clone(), None, None)
    } else {
        let slot_already_held =
            std::env::var_os("BA_GPU_SLOT_HELD").is_some_and(|s| !s.is_empty());
        let gpu_guard = if needs_gpu && !slot_already_held {
            crate::gpu_cmd::acquire(globals, "ba-run-blood")?
        } else {
            None
        };
        let (scoped, guard) = EphemeralDaemonGuard::prepare(globals);
        (scoped, Some(guard), gpu_guard)
    };

    let session_name = scoped_globals.session_name();
    if opts.reset && use_existing_daemon {
        daemon_exchange(&scoped_globals, "session.reset", json!({}))?;
    }
    let (mut daemon_res, used_fallback) = exchange_program_run_with_fallback(
        &opts.script,
        &scoped_globals,
        &cwd,
        req_params,
        !use_existing_daemon,
        fallback,
        expected_abi_tag,
    )?;
    let t_export = Instant::now();
    if let Some(ref glb) = abs_glb {
        daemon_exchange(&scoped_globals, "export.glb", json!({ "path": glb }))?;
        let bytes = fs::metadata(glb).map(|m| m.len()).unwrap_or(0);
        daemon_res["artifacts"]["glb"] = json!({ "path": glb, "bytes": bytes });
    }
    if let Some(ref blend) = abs_blend {
        daemon_exchange(&scoped_globals, "session.save", json!({ "path": blend }))?;
        let bytes = fs::metadata(blend).map(|m| m.len()).unwrap_or(0);
        daemon_res["artifacts"]["blend"] = json!({ "path": blend, "bytes": bytes });
    }
    let export_ms = round2(t_export.elapsed().as_secs_f64() * 1000.0);
    let (cache_hit, artifact_hash, plugin, compile_ms) =
        if let Some(c) = precompiled.filter(|_| !used_fallback) {
        (
            c.cache_hit,
            json!(c.artifact_hash),
            json!(c.plugin_path),
            c.compile_ms,
        )
    } else {
        (
            daemon_res["cache_hit"].as_bool().unwrap_or(false),
            daemon_res
                .get("artifact_hash")
                .cloned()
                .unwrap_or_else(|| json!("")),
            daemon_res
                .get("plugin")
                .cloned()
                .unwrap_or_else(|| json!("")),
            daemon_res["compile_ms"].as_f64().unwrap_or(0.0),
        )
    };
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
            "cache_hit": cache_hit,
            "artifact_hash": artifact_hash,
            "plugin": plugin,
            "compile_ms": compile_ms,
            "dlopen_exec_ms": dlopen_exec_ms,
            "sync_ms": sync_ms,
            "worker_pid": daemon_res["worker_pid"],
        },
        "elapsed_ms": {
            "compile": compile_ms,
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
    if let Some(stdout) = daemon_res
        .get("stdout")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
    {
        env["stdout"] = json!(stdout);
    }
    if let Some(warnings) = daemon_res.get("warnings") {
        env["warnings"] = warnings.clone();
    }
    Ok(env)
}

pub(crate) fn exec_program_run_command(globals: &Globals, params: &Value) -> i32 {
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
    if has_plugin {
        req_params.insert("plugin".into(), map["plugin"].clone());
    } else if has_code {
        req_params.insert("code".into(), map["code"].clone());
    } else {
        let raw_path = map["path"].as_str().unwrap();
        req_params.insert("path".into(), json!(abs_path(&cwd, Path::new(raw_path))));
    }
    exec_program_run_inner(globals, &cwd, map, req_params, None, None, None)
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn exec_program_run_with_plugin(
    globals: &Globals,
    cwd: &Path,
    map: &Map<String, Value>,
    plugin: Value,
    has_plugin: bool,
    compile_ms: f64,
    cache_hit: bool,
    fallback: Option<&FallbackSource>,
    expected_abi_tag: Option<u64>,
) -> i32 {
    let mut req_params = Map::new();
    req_params.insert("plugin".into(), plugin);
    let override_meta = (!has_plugin).then_some((compile_ms, cache_hit));
    let map_fallback = if !has_plugin && fallback.is_none() {
        if let Some(p) = map
            .get("path")
            .and_then(Value::as_str)
            .filter(|s| !s.is_empty())
        {
            Some(FallbackSource::Path(PathBuf::from(p)))
        } else {
            map.get("code")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .map(|c| FallbackSource::Code(c.to_owned()))
        }
    } else {
        None
    };
    let effective_fallback = if has_plugin {
        None
    } else {
        fallback.or(map_fallback.as_ref())
    };
    exec_program_run_inner(
        globals,
        cwd,
        map,
        req_params,
        override_meta,
        effective_fallback,
        if has_plugin { None } else { expected_abi_tag },
    )
}

fn exec_program_run_inner(
    globals: &Globals,
    cwd: &Path,
    map: &Map<String, Value>,
    mut req_params: Map<String, Value>,
    override_meta: Option<(f64, bool)>,
    fallback: Option<&FallbackSource>,
    expected_abi_tag: Option<u64>,
) -> i32 {
    let cwd = cwd.to_path_buf();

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
    if let Some(args) = map.get("args") {
        req_params.insert("args".into(), args.clone());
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
    if let Some(args) = map.get("args") {
        req_params.insert("args".into(), args.clone());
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

    let use_existing_daemon =
        globals.has_explicit_session() || globals.socket.is_some() || globals.daemon;
    let (scoped_globals, _ephemeral_guard) = if use_existing_daemon {
        (globals.clone(), None)
    } else {
        let (scoped, guard) = EphemeralDaemonGuard::prepare(globals);
        (scoped, Some(guard))
    };

    let script = match fallback {
        Some(FallbackSource::Path(path)) => path.display().to_string(),
        _ => "<inline>".to_owned(),
    };
    match exchange_program_run_with_fallback(
        &script,
        &scoped_globals,
        &cwd,
        req_params,
        !use_existing_daemon,
        fallback,
        expected_abi_tag,
    ) {
        Ok((mut res, used_fallback)) => {
            if !used_fallback && let Some((compile_ms, cache_hit)) = override_meta {
                res["compile_ms"] = json!(compile_ms);
                res["cache_hit"] = json!(cache_hit);
            }
            output::print_json(&res, globals.pretty);
            0
        }
        Err(e) => {
            output::print_error(&e, globals.pretty);
            e.exit
        }
    }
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
        "result": result["result"].take(),
        "logs": result.get_mut("logs").map(Value::take).unwrap_or_else(|| json!([])),
        "artifacts": artifacts,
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

#[cfg(feature = "farm")]
fn parse_frames_spec(raw: &str, opts: &mut Opts) -> Result<()> {
    if let Ok(n) = raw.parse::<u32>() {
        opts.frames = Some(n);
        return Ok(());
    }
    let mut list = Vec::new();
    for part in raw.split(',') {
        let p = part.trim();
        ensure!(!p.is_empty(), "--frames is '{raw}' | fix: pass a count such as 24, a range such as 1..48, or a list such as 1,12,24");
        if let Some((a, b)) = p.split_once("..=").or_else(|| p.split_once("..")) {
            let start: i32 = a
                .trim()
                .parse()
                .with_context(|| format!("--frames has '{a}' where a frame number belongs | fix: write a range as 1..48"))?;
            let end: i32 = b
                .trim()
                .parse()
                .with_context(|| format!("--frames has '{b}' where a frame number belongs | fix: write a range as 1..48"))?;
            ensure!(
                start <= end,
                "--frames runs from {start} back to {end} | fix: write the first frame first, such as {end}..{start}"
            );
            list.extend(start..=end);
        } else {
            let f: i32 = p
                .parse()
                .with_context(|| format!("--frames has '{p}' where a frame number belongs | fix: write a list as 1,12,24"))?;
            list.push(f);
        }
    }
    ensure!(!list.is_empty(), "--frames is empty | fix: pass a count such as 24 or a range such as 1..48");
    opts.frame_list = list;
    Ok(())
}

#[cfg(feature = "farm")]
fn parse_bool_flag(raw: &str, flag: &str) -> Result<bool> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => Ok(true),
        "0" | "false" | "no" | "off" => Ok(false),
        _ => bail!("{flag} is '{raw}' | fix: pass true or false"),
    }
}

#[cfg(feature = "farm")]
fn requested_remote_frames(opts: &Opts) -> Result<(Vec<i32>, bool)> {
    if !opts.frame_list.is_empty() {
        return Ok((opts.frame_list.clone(), true));
    }
    if opts.frame_start.is_some() || opts.frame_end.is_some() {
        let start = opts.frame_start.unwrap_or(1);
        let end = opts.frame_end.unwrap_or(start);
        ensure!(
            start <= end,
            "--frame_start is {start} but --frame_end is {end} | fix: pass an end at or after the start"
        );
        return Ok(((start..=end).collect(), true));
    }
    if let Some(n) = opts.frames {
        let end = i32::try_from(n)
            .ok()
            .filter(|&n| n > 0)
            .with_context(|| format!("--frames is {n} | fix: pass a count above 0, such as 24"))?;
        return Ok(((1..=end).collect(), true));
    }
    if opts.render.is_some() {
        let f = opts.at_frame.map(|v| v as i32).unwrap_or(1);
        return Ok((vec![f], false));
    }
    Ok((Vec::new(), false))
}

#[cfg(feature = "farm")]
fn exec_remote_blood(
    globals: &Globals,
    opts: Opts,
    cloud_args: Option<crate::cloud::RunCloudArgs>,
) -> std::result::Result<Value, CliError> {
    use ba_commands::remote_bundle::{PackInput, pack_input_bundle};
    use ba_protocol::farm::{
        ext::{ExtRunSpec, parse_ext_source_flag},
        remote_run::{RemoteRunResult, RemoteRunSpec},
    };
    use ba_ui_rpc::binary::{Call, Response as BinResp};

    let t_all = Instant::now();
    let cwd = std::env::current_dir()
        .map_err(|e| CliError::new("IO_ERROR", format!("cannot read current directory: {e}")))?;
    let work_cwd = opts
        .root
        .as_deref()
        .map(|r| abs_path(&cwd, r))
        .unwrap_or_else(|| cwd.clone());

    if cloud_args.is_some() && opts.worker.is_some() {
        return Err(CliError::validation(
            "cannot combine --worker with cloud --provider/--invite; cloud runs select a pod automatically",
        ));
    }
    if opts.views.is_some() {
        return Err(CliError::validation(
            "--views is not supported with remote/cloud-only `ba run`; use --render or --frames/--frame_start/--frame_end",
        ));
    }
    if opts.out_glb.is_some() {
        return Err(CliError::validation(
            "--out (.glb) is not supported with remote/cloud-only `ba run`; pass --pull-scene <path> to download the baked .blend",
        ));
    }
    if opts.save_blend.is_some() {
        return Err(CliError::validation(
            "use --pull-scene <path> instead of --save on remote/cloud-only `ba run` to explicitly download the baked .blend to Home",
        ));
    }
    if let Some(ref ca) = cloud_args
        && ca.is_dry_run()
    {
        return ca
            .estimate(globals)
            .map_err(|e| CliError::validation(format!("{e:#}")));
    }

    let (pack_frames, has_frame_range) = requested_remote_frames(&opts)
        .map_err(|e| CliError::new("SHAPE_ERROR", format!("{e:#}")))?;
    let explicit_session = globals.has_explicit_session();
    let wants_still = opts.render.is_some();
    let wants_sequence = opts.out_dir.is_some()
        || opts.frames.is_some()
        || (!explicit_session && has_frame_range);
    let wants_render = wants_sequence || wants_still;

    let inline_code: Option<String> = if opts.script.is_empty() {
        Some("use baku\npub fn run(s: baku.Scene) {\n    let _ = s\n}\n".to_owned())
    } else if opts.script == "-" {
        let mut src = String::new();
        std::io::stdin()
            .read_to_string(&mut src)
            .map_err(|e| CliError::new("IO_ERROR", format!("reading stdin: {e}")))?;
        Some(src)
    } else {
        None
    };

    let mut ext_sources = Vec::with_capacity(opts.ext_sources.len());
    for raw in &opts.ext_sources {
        ext_sources.push(parse_ext_source_flag(raw).map_err(CliError::validation)?);
    }

    let (scoped_globals, _ephemeral_guard) = if explicit_session {
        (globals.clone(), None)
    } else {
        let (sg, guard) = EphemeralDaemonGuard::prepare_remote(globals);
        (sg, Some(guard))
    };

    // Wake/start the local session daemon (metadata-only; never runs the Blood script).
    session::logical_dispatch(&scoped_globals, "session.info", &json!({}))?;
    native::handoff_to_daemon_if_native(&scoped_globals, "remote `ba run` requires ba-daemon")?;
    let sess = session::resolve_for_call(
        &scoped_globals,
        session::Start::for_command("program.run", scoped_globals.no_start),
    )?;
    session::check_protocol(&scoped_globals, &sess)?;

    let existing_pin = if explicit_session && !opts.reset {
        crate::cloud::query_remote_scene_info(&scoped_globals)
    } else {
        None
    };
    let preferred_seeder = existing_pin
        .as_ref()
        .and_then(crate::cloud::pinned_seeder_bytes);
    let require_preferred_seeder = preferred_seeder.is_some() && !opts.reset;

    let eff_width = opts
        .width
        .or_else(|| opts.frame_size.map(|(w, _)| w))
        .or_else(|| opts.size.map(|(w, _)| w))
        .or_else(|| opts.preview.then_some(400));
    let eff_height = opts
        .height
        .or_else(|| opts.frame_size.map(|(_, h)| h))
        .or_else(|| opts.size.map(|(_, h)| h))
        .or_else(|| opts.preview.then_some(400));
    let eff_samples = opts
        .frame_spp
        .or(opts.spp)
        .or_else(|| opts.preview.then_some(8));

    let spec = RemoteRunSpec {
        session_id: sess.session_id.clone(),
        // Retain the Home session and its CAS pin, not the process that executed Blood.
        keep_session: false,
        reset: opts.reset,
        args: opts.script_args.clone(),
        denoise: opts.denoise,
        include_qa: opts.qa,
        bake_actors: opts.bake_actors,
        frames: pack_frames,
        width: eff_width,
        height: eff_height,
        samples: eff_samples,
        file_format: opts.file_format.clone(),
        film_transparent: opts.film_transparent,
        engine: Some("CYCLES".to_owned()),
        preferred_seeder,
        require_preferred_seeder,
        provider: cloud_args
            .as_ref()
            .map(|c| c.provider_name().to_owned())
            .unwrap_or_default(),
        preset: cloud_args
            .as_ref()
            .map(|c| c.preset_name().to_owned())
            .unwrap_or_default(),
        volume_id: cloud_args
            .as_ref()
            .map(|c| c.volume_id().to_owned())
            .unwrap_or_default(),
        extensions: ExtRunSpec {
            required: Vec::new(),
            sources: ext_sources,
            bake_actors: opts.bake_actors,
        },
        ..Default::default()
    };

    // Pack the BRRB0001 input bundle before renting any cloud pods (fail fast).
    let tmp_dir = tempfile::tempdir()
        .map_err(|e| CliError::new("IO_ERROR", format!("creating temp bundle dir: {e}")))?;
    let bundle_path = tmp_dir.path().join("input.brrb");
    let result_path = tmp_dir.path().join("result.brrr");
    let asset_root = opts
        .root
        .as_deref()
        .map(|r| abs_path(&cwd, r))
        .or_else(|| {
            std::env::var_os("BAKU_FARM_ASSET_ROOT")
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        });
    let packed = pack_input_bundle(PackInput {
        script: &opts.script,
        inline_code: inline_code.as_deref(),
        work_cwd: &work_cwd,
        asset_root: asset_root.as_deref(),
        inputs: &opts.inputs,
        spec,
        out_path: &bundle_path,
    })
    .map_err(|e| {
        let mut ce = CliError::new(e.code.as_str(), e.message);
        if let Some(h) = e.fix_hint {
            ce = ce.with_hint(h);
        }
        ce
    })?;

    // Two-step build-only `--session` runs keep Pod 0 warm by default (`retire_on_drop = false`).
    let retire_on_drop = wants_render || !explicit_session;
    let mut cloud_handle = match &cloud_args {
        Some(ca) => Some(
            ca.acquire(&scoped_globals, retire_on_drop)
                .map_err(|e| CliError::new("INVALID_STATE", format!("{e:#}")))?,
        ),
        None => None,
    };

    let has_followup = opts.pull_scene.is_some() || wants_render;
    let run_permit = match (&cloud_handle, &cloud_args) {
        (Some(h), Some(ca)) => h
            .mint_permit(
                &scoped_globals,
                if has_followup {
                    ca.keep_warm_for_intermediate()
                } else {
                    None
                },
            )
            .map_err(|e| CliError::new("INVALID_STATE", format!("{e:#}")))?,
        _ => String::new(),
    };

    let worker_sel = opts.worker.clone().unwrap_or_default();
    let call = Call::RemoteRun {
        session: sess.session_id.clone(),
        permit: run_permit,
        worker: worker_sel.clone(),
        bundle_path: bundle_path.to_string_lossy().into_owned(),
        result_path: result_path.to_string_lossy().into_owned(),
    };
    let progress_guard = RemoteRunProgress::start(&scoped_globals);
    let remote_resp = crate::cloud::bku1_session_call(&scoped_globals, &call);
    drop(progress_guard);
    match remote_resp.map_err(|e| CliError::new("INTERNAL_ERROR", format!("{e:#}")))?
    {
        BinResp::RemoteRun { .. } => {}
        BinResp::Error {
            code,
            message,
            fix_hint,
        } => {
            let mut ce = CliError::new(static_error_code(&code), message);
            if !fix_hint.is_empty() {
                ce = ce.with_hint(fix_hint);
            }
            return Err(ce);
        }
        other => {
            return Err(CliError::new(
                "INTERNAL_ERROR",
                format!("unexpected BKU1 reply for RemoteRun: 0x{:02x}", other.op()),
            ));
        }
    }

    let result_raw = fs::read(&result_path)
        .map_err(|e| CliError::new("IO_ERROR", format!("reading remote-run result: {e}")))?;
    let result = RemoteRunResult::decode_le(&result_raw)
        .map_err(|e| CliError::new("INTERNAL_ERROR", format!("decoding BRRR0001 result: {e}")))?;
    let ok = match result {
        RemoteRunResult::Ok(ok) => *ok,
        RemoteRunResult::Err(err) => {
            let mut ce = CliError::new(static_error_code(&err.error_code), err.message);
            if !err.hint.is_empty() {
                ce = ce.with_hint(err.hint);
            }
            if !err.stdout.is_empty() {
                ce = ce.with_details(json!({ "stdout": err.stdout }));
            }
            return Err(ce);
        }
    };

    let mut pulled_scene: Option<Value> = None;
    let mut home_bake_bytes_recv: u64 = 0;
    if let Some(ref dest) = opts.pull_scene {
        let abs_dest = abs_path(&cwd, dest);
        let pull_permit = match (&cloud_handle, &cloud_args) {
            (Some(h), Some(ca)) => h
                .mint_permit(
                    &scoped_globals,
                    if wants_render {
                        ca.keep_warm_for_intermediate()
                    } else {
                        None
                    },
                )
                .map_err(|e| CliError::new("INVALID_STATE", format!("{e:#}")))?,
            _ => String::new(),
        };
        let pull_call = Call::PullScene {
            session: sess.session_id.clone(),
            permit: pull_permit,
            dest_path: abs_dest.to_string_lossy().into_owned(),
        };
        match crate::cloud::bku1_session_call(&scoped_globals, &pull_call)
            .map_err(|e| CliError::new("INTERNAL_ERROR", format!("{e:#}")))?
        {
            BinResp::PullScene { bytes, sha256_hex } => {
                home_bake_bytes_recv = bytes;
                pulled_scene = Some(json!({
                    "path": abs_dest.to_string_lossy(),
                    "bytes": bytes,
                    "sha256": sha256_hex,
                }));
            }
            BinResp::Error {
                code,
                message,
                fix_hint,
            } => {
                let mut ce = CliError::new(static_error_code(&code), message);
                if !fix_hint.is_empty() {
                    ce = ce.with_hint(fix_hint);
                }
                return Err(ce);
            }
            other => {
                return Err(CliError::new(
                    "INTERNAL_ERROR",
                    format!("unexpected BKU1 reply for PullScene: 0x{:02x}", other.op()),
                ));
            }
        }
    }

    let mut render_still_val: Option<Value> = None;
    let mut render_seq_val: Option<Value> = None;

    if let Some(ref still_path) = opts.render {
        let abs_still = abs_path(&cwd, still_path);
        let mut params = Map::new();
        params.insert("path".into(), json!(abs_still.to_string_lossy()));
        params.insert("farm".into(), json!(true));
        if let Some(f) = opts.at_frame {
            params.insert("frame".into(), json!(f as i32));
        }
        if let Some(w) = eff_width {
            params.insert("width".into(), json!(w));
        }
        if let Some(h) = eff_height {
            params.insert("height".into(), json!(h));
        }
        if let Some(s) = eff_samples {
            params.insert("samples".into(), json!(s));
        }
        if let Some(ref fmt) = opts.file_format {
            params.insert("file_format".into(), json!(fmt));
        }
        if let Some(ft) = opts.film_transparent {
            params.insert("film_transparent".into(), json!(ft));
        }
        if opts.device_explicit {
            params.insert("device".into(), json!(opts.device));
        }
        if !worker_sel.is_empty() {
            params.insert("worker".into(), json!(worker_sel));
        }
        let req_id = match (&cloud_handle, &cloud_args) {
            (Some(h), Some(ca)) => Some(
                h.mint_permit(
                    &scoped_globals,
                    if wants_sequence || opts.out_dir.is_some() {
                        ca.keep_warm_for_intermediate()
                    } else {
                        None
                    },
                )
                .map_err(|e| CliError::new("INVALID_STATE", format!("{e:#}")))?,
            ),
            _ => None,
        };
        let req = ba_protocol::Request {
            id: req_id,
            cmd: "render.frame".to_owned(),
            params: Value::Object(params),
            token: sess.token.clone(),
            protocol: ba_protocol::PROTOCOL_VERSION,
            extensions: None,
        };
        let resp = client::Client::connect(&sess.socket_path).and_then(|mut c| c.call(&req))?;
        if !resp.ok {
            return Err(response_to_cli_error(resp, "remote render.frame failed"));
        }
        render_still_val = resp.result;
    }

    if wants_sequence || (opts.out_dir.is_some() && !wants_still) {
        let out_dir = opts
            .out_dir
            .as_deref()
            .map(|d| abs_path(&cwd, d))
            .unwrap_or_else(|| cwd.join("frames"));
        let mut params = Map::new();
        params.insert("out_dir".into(), json!(out_dir.to_string_lossy()));
        if !opts.frame_list.is_empty() {
            params.insert("frames".into(), json!(opts.frame_list));
        } else if opts.frame_start.is_some() || opts.frame_end.is_some() {
            if let Some(a) = opts.frame_start {
                params.insert("frame_start".into(), json!(a));
            }
            if let Some(b) = opts.frame_end {
                params.insert("frame_end".into(), json!(b));
            }
        } else if let Some(n) = opts.frames {
            params.insert("frame_start".into(), json!(1));
            params.insert("frame_end".into(), json!(n as i32));
        }
        if let Some(w) = eff_width {
            params.insert("width".into(), json!(w));
        }
        if let Some(h) = eff_height {
            params.insert("height".into(), json!(h));
        }
        if let Some(s) = eff_samples {
            params.insert("samples".into(), json!(s));
        }
        if let Some(ref fmt) = opts.file_format {
            params.insert("file_format".into(), json!(fmt));
        }
        if let Some(ft) = opts.film_transparent {
            params.insert("film_transparent".into(), json!(ft));
        }
        if opts.device_explicit {
            params.insert("device".into(), json!(opts.device));
        }
        if !worker_sel.is_empty() {
            params.insert("worker".into(), json!(worker_sel));
        }
        if let Some(h) = cloud_handle.as_mut() {
            h.scale_out(&scoped_globals, retire_on_drop);
        }
        let req_id = match &cloud_handle {
            Some(h) => Some(
                h.mint_permit(&scoped_globals, None)
                    .map_err(|e| CliError::new("INVALID_STATE", format!("{e:#}")))?,
            ),
            None => None,
        };
        let req = ba_protocol::Request {
            id: req_id,
            cmd: "render.sequence".to_owned(),
            params: Value::Object(params),
            token: sess.token.clone(),
            protocol: ba_protocol::PROTOCOL_VERSION,
            extensions: None,
        };
        let resp = client::Client::connect(&sess.socket_path).and_then(|mut c| c.call(&req))?;
        if !resp.ok {
            return Err(response_to_cli_error(resp, "remote render.sequence failed"));
        }
        render_seq_val = resp.result;
    }

    drop(cloud_handle);

    let pin = &ok.pin;
    let mut out = json!({
        "schema": "baku.run/1",
        "ok": true,
        "remote": true,
        "session": sess.session_id,
        "seeder": pin.seeder_hex(),
        "manifest_sha256": pin.manifest_hex(),
        "scene_sha256": pin.raw_scene_hex(),
        "logical_bytes": pin.logical_bytes,
        "raw_scene_bytes": pin.meta.raw_scene_len,
        "blend_bytes": pin.meta.blend_bytes,
        "sim_bytes": pin.meta.sim_bytes,
        "has_sim_bundle": pin.meta.has_sim_bundle,
        "shared_volume": pin.shared_volume,
        "input_bundle_bytes": packed.bundle_bytes,
        "input_file_count": packed.file_count,
        "input_bytes_uploaded": pin.input_bytes_uploaded,
        "input_cache_hit_bytes": pin.input_cache_hit_bytes,
        "cas_new_bytes": pin.cas_new_bytes,
        "cas_reused_bytes": pin.cas_reused_bytes,
        "home_bake_bytes_sent": 0u64,
        "home_bake_bytes_recv": home_bake_bytes_recv,
        "artifact_hash": ok.artifact_hash,
        "cache_hit": ok.cache_hit,
        "compile_ms": ok.compile_ms,
        "exec_ms": ok.exec_ms,
        "pack_ms": ok.pack_ms,
        "total_ms": t_all.elapsed().as_millis() as u64,
        "stdout": ok.stdout,
    });
    if !ok.qa_summary.is_empty() {
        out["qa_summary"] = json!(ok.qa_summary);
    }
    if !pin.meta.warnings.is_empty() {
        out["warnings"] = json!(pin.meta.warnings);
    }
    if let Some(p) = pulled_scene {
        out["pulled_scene"] = p;
    }
    if let Some(r) = render_still_val {
        out["render"] = r;
    }
    if let Some(s) = render_seq_val {
        out["sequence"] = s;
    }
    Ok(out)
}

#[cfg(feature = "farm")]
struct RemoteRunProgress {
    stop: std::sync::Arc<std::sync::atomic::AtomicBool>,
    handle: Option<std::thread::JoinHandle<()>>,
}

#[cfg(feature = "farm")]
impl RemoteRunProgress {
    fn start(g: &Globals) -> Self {
        use std::io::IsTerminal;
        use std::sync::{
            Arc,
            atomic::{AtomicBool, Ordering},
        };
        let stop = Arc::new(AtomicBool::new(false));
        if !std::io::stderr().is_terminal() {
            return Self { stop, handle: None };
        }
        let root = session::runtime_root(g);
        let flag = stop.clone();
        let started = Instant::now();
        let handle = std::thread::spawn(move || {
            let mut last_stage = String::new();
            while !flag.load(Ordering::Acquire) {
                if let Some(snap) = ba_supervisor::farm::snapshot(&root, true)
                    && let Some(workers) = snap["workers"].as_array()
                    && let Some(w) = workers.iter().find(|w| {
                        w["id"] != "home"
                            && w["state"].as_str().is_some_and(|st| {
                                st == "staging"
                                    || ba_protocol::farm::remote_run::RemoteRunStage::is_active_worker_state(st)
                            })
                    })
                    && let Some(stage) = w["state"].as_str()
                    && stage != last_stage
                {
                    last_stage = stage.to_owned();
                    let uploaded_mb = w["input_bytes_sent"].as_u64().unwrap_or(0) / (1024 * 1024);
                    eprintln!(
                        "[ba] remote_run stage={stage} elapsed={}s uploaded={uploaded_mb}MB",
                        started.elapsed().as_secs()
                    );
                }
                std::thread::sleep(std::time::Duration::from_millis(200));
            }
        });
        Self {
            stop,
            handle: Some(handle),
        }
    }
}

#[cfg(feature = "farm")]
impl Drop for RemoteRunProgress {
    fn drop(&mut self) {
        self.stop
            .store(true, std::sync::atomic::Ordering::Release);
        if let Some(h) = self.handle.take() {
            let _ = h.join();
        }
    }
}

#[cfg(feature = "farm")]
fn static_error_code(code: &str) -> &'static str {
    for c in ba_protocol::ErrorCode::ALL {
        if c.as_str() == code {
            return c.as_str();
        }
    }
    match code {
        "BLOOD_COMPILE_ERROR" => "BLOOD_COMPILE_ERROR",
        "IO_ERROR" => "IO_ERROR",
        "UNSUPPORTED" => "INVALID_STATE",
        _ => "INTERNAL_ERROR",
    }
}

#[cfg(feature = "farm")]
fn response_to_cli_error(resp: ba_protocol::Response, fallback: &str) -> CliError {
    if let Some(body) = resp.error {
        let mut ce = CliError::new(body.code.as_str(), body.message);
        if let Some(h) = body.fix_hint {
            ce = ce.with_hint(h);
        }
        if let Some(d) = body.details {
            ce = ce.with_details(d);
        }
        ce
    } else {
        CliError::new("INTERNAL_ERROR", fallback)
    }
}

pub fn run(globals: &Globals, args: &[String]) -> i32 {
    if args.iter().take_while(|a| a.as_str() != "--").any(|a| a == "-h" || a == "--help") {
        output::print_text(crate::shape_guide::run_help());
        return 0;
    }
    #[cfg(feature = "farm")]
    let (cloud_args, rest_args) = match crate::cloud::split_run_flags(globals, args, true) {
        Ok(pair) => pair,
        Err(error) => {
            let error = CliError::validation(error.to_string());
            output::print_error(&error, globals.pretty);
            return error.exit;
        }
    };
    #[cfg(feature = "farm")]
    let args = rest_args.as_slice();
    let opts = match parse_opts(args) {
        Ok(opts) => opts,
        Err(err) => {
            let e = CliError::new("SHAPE_ERROR", format!("{err:#}"));
            output::print_error(&e, globals.pretty);
            return e.exit;
        }
    };

    let directory_entry = !matches!(opts.script.as_str(), "" | "-")
        && Path::new(&opts.script).is_dir();
    let blood = opts.blood || opts.script.ends_with(".blood") || directory_entry;
    let explicitly_remote = opts.remote_run
        || opts.pull_scene.is_some()
        || !opts.ext_sources.is_empty()
        || opts.bake_actors
        || opts.worker.is_some();
    #[cfg(not(feature = "farm"))]
    if explicitly_remote {
        let error = CliError::validation("remote `ba run` requires a farm-enabled build");
        output::print_error(&error, globals.pretty);
        return error.exit;
    }
    #[cfg(feature = "farm")]
    {
        let wants_remote = opts.remote_run
            || opts.worker.as_deref().is_some_and(|w| !ba_protocol::farm::is_home(w))
            || cloud_args.as_ref().is_some_and(|cloud| cloud.cloud_only);
        if wants_remote && blood {
            if crate::resident::reroute().is_err() {
                return crate::resident::REROUTE_EXIT;
            }
            return match exec_remote_blood(globals, opts, cloud_args) {
                Ok(value) => {
                    output::print_json(&value, globals.pretty);
                    0
                }
                Err(error) => {
                    output::print_error(&error, globals.pretty);
                    error.exit
                }
            };
        }
        if (explicitly_remote || cloud_args.is_some()) && (!blood || !wants_remote) {
            let error = CliError::validation(
                "remote flags require a Blood program and --cloud-only, --remote-run, or --worker <NAME|ID>",
            );
            output::print_error(&error, globals.pretty);
            return error.exit;
        }
    }
    if blood {
        let use_daemon = globals.has_explicit_session() || globals.socket.is_some() || globals.daemon;
        if use_daemon || opts.preset.is_some() {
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
        return match exec_blood(globals, opts) {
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
