//! A remote Blood request is compiled and executed by a fresh confined child.
//! Fetching/CAS and unpacking are done by the broker; only the staged input,
//! isolated scratch, and a single result inode are visible to the payload.
use anyhow::{Context, Result, anyhow, ensure};
use ba_farm::{CancellationToken, Device, worker::RemoteRunChildOutput};
use ba_protocol::farm::remote_run::RemoteRunErr;
use std::path::{Path, PathBuf};

pub(super) async fn run(
    launcher: &super::launcher::Launcher,
    bundle: PathBuf,
    ext_dirs: Vec<PathBuf>,
    progress: tokio::sync::mpsc::UnboundedSender<(u8, u64)>,
    stop: CancellationToken,
) -> std::result::Result<RemoteRunChildOutput, RemoteRunErr> {
    #[cfg(target_os = "linux")]
    if !launcher.isolation.direct() {
        let ctx = linux::RunContext {
            exe: launcher.exe.clone(),
            state: launcher.state.clone(),
            device: launcher.device,
            config: launcher.config.clone(),
            demand: launcher.demand.try_clone().map_err(|e| linux::failure(e.into()))?,
        };
        let _cancel = stop.clone().drop_guard();
        let reaping = launcher.reaping.clone().lock_owned().await;
        let running = launcher.running.clone();
        return tokio::spawn(async move {
            let _reaping = reaping;
            running.store(true, std::sync::atomic::Ordering::Release);
            let result = linux::run(&ctx, bundle, ext_dirs, progress, stop).await;
            running.store(false, std::sync::atomic::Ordering::Release);
            result
        })
        .await
        .map_err(|e| linux::failure(e.into()))?;
    }
    let _ = (launcher, bundle, ext_dirs, progress, stop);
    Err(RemoteRunErr {
        error_code: "UNSUPPORTED".into(),
        message: "Remote Blood requires a verified Linux namespace sandbox.".into(),
        hint: String::new(),
        stdout: String::new(),
    })
}

pub(super) fn serve() -> Result<()> {
    #[cfg(target_os = "linux")]
    return linux::serve();
    #[cfg(not(target_os = "linux"))]
    anyhow::bail!("remote Blood sandbox unavailable on this platform");
}

#[cfg(target_os = "linux")]
mod linux {
    use super::*;
    use ba_commands::{CommandContext, HandlerRegistry, NativeEngine, SessionState};
    use ba_farm::sandbox::linux::{RemotePaths, remote_command};
    use ba_protocol::BaConfig;
    use ba_protocol::farm::remote_run::{
        CHILD_HEADER_LEN, RemoteRunChildReq, RemoteRunChildResp, RemoteRunStage,
        decode_child_header, read_child_frame_sync, read_input_bundle_spec, unpack_input_bundle,
    };
    use ba_spec::SpecRegistry;
    use std::{fs, io::{self, Write}, os::fd::{AsRawFd, FromRawFd}, process::Stdio, time::Instant};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    const BUNDLE: &str = "/in/job.bundle";
    const PROJECT: &str = "/in/project";
    const RESULT: &str = "/out/scene";

    fn detach_stdout() -> Result<fs::File> {
        let null = fs::OpenOptions::new().write(true).open("/dev/null")?;
        // SAFETY: a fresh CLOEXEC duplicate keeps the control stream private
        // when the Blood compiler or Cycles worker execs.
        let fd = unsafe { libc::fcntl(libc::STDOUT_FILENO, libc::F_DUPFD_CLOEXEC, 3) };
        if fd < 0 {
            return Err(io::Error::last_os_error().into());
        }
        let out = unsafe { fs::File::from_raw_fd(fd) };
        if unsafe { libc::dup2(null.as_raw_fd(), libc::STDOUT_FILENO) } < 0 {
            return Err(io::Error::last_os_error().into());
        }
        Ok(out)
    }

    pub(super) fn serve() -> Result<()> {
        super::super::child::platform::prove_remote().context("remote child containment failed")?;
        let mut out = detach_stdout()?;
        let mut send = |resp: RemoteRunChildResp| -> Result<()> {
            out.write_all(&resp.encode_frame().map_err(anyhow::Error::msg)?)?;
            out.flush()?;
            Ok(())
        };
        let mut stdin = io::stdin().lock();
        let frame = read_child_frame_sync(&mut stdin)?.context("missing remote Blood request")?;
        drop(stdin);
        let RemoteRunChildReq::Run { bundle_path, out_scene_path } =
            RemoteRunChildReq::decode_body(&frame).map_err(anyhow::Error::msg)?
        else {
            return Ok(());
        };
        ensure!(bundle_path == BUNDLE && out_scene_path == RESULT, "invalid remote child paths");
        let spec = read_input_bundle_spec(Path::new(BUNDLE))?;
        if spec.keep_session {
            return send(RemoteRunChildResp::Error(RemoteRunErr {
                error_code: "REMOTE_WARM_UNSUPPORTED".into(),
                message: "This worker runs remote Blood in a fresh sandbox for each job.".into(),
                hint: "Keep the scene pin on Home instead of reusing the worker process.".into(),
                stdout: String::new(),
            }));
        }
        let device = std::env::var("BA_REMOTE_RUN_DEVICE").ok()
            .and_then(|s| Device::from_backend(&s)).context("missing remote Blood device")?;
        if device == Device::Cpu {
            let bytes = fs::metadata(BUNDLE)?.len();
            let limit = ba_farm::sandbox::render_memory_limit(bytes) as libc::rlim_t;
            let cap = libc::rlimit { rlim_cur: limit, rlim_max: limit };
            // SAFETY: resource identifier and pointer are valid; this only constrains the child.
            if unsafe { libc::setrlimit(libc::RLIMIT_AS, &cap) } != 0 {
                return Err(io::Error::last_os_error().into());
            }
        }
        ba_ffi::install_actors();
        let mut engine = NativeEngine::init_default(device != Device::Cpu)
            .map_err(|e| anyhow!("initializing the remote engine: {e}"))?;
        let mut config = BaConfig::default();
        let scratch = ba_supervisor::OwnedDir::create(Path::new("/jobs/run/scene"))?;
        let mut state = SessionState::in_dir("remote-farm", scratch);
        let names = HandlerRegistry::new();
        let specs = SpecRegistry::load_all();
        let names = names.names();
        let mut ctx = CommandContext {
            engine: &mut engine,
            state: &mut state,
            config: &mut config,
            registry: &specs,
            registered_commands: &names,
        };
        let started = Instant::now();
        let result = ba_commands::handlers::remote_run::execute_remote_run_local(
            &mut ctx, &spec, Path::new(PROJECT), Path::new(RESULT), Some(Path::new("/jobs/cache")),
            |stage| {
                let _ = send(RemoteRunChildResp::Progress {
                    stage,
                    elapsed_ms: u64::try_from(started.elapsed().as_millis()).unwrap_or(u64::MAX),
                });
            },
        );
        match result {
            Ok(done) => send(RemoteRunChildResp::Done {
                meta: Box::new(done.meta),
                stdout: done.stdout,
                artifact_hash: done.artifact_hash,
                cache_hit: done.cache_hit,
                compile_ms: done.compile_ms,
                exec_ms: done.exec_ms,
                pack_ms: done.pack_ms,
                qa_summary: done.qa_summary,
            }),
            Err(error) => send(RemoteRunChildResp::Error(RemoteRunErr {
                error_code: error.details.as_ref().and_then(|d| d["blood_code"].as_str())
                    .unwrap_or_else(|| error.code.as_str()).to_owned(),
                message: ba_farm::diagnostic::redact(&error.message),
                hint: error.fix_hint.as_deref().map(ba_farm::diagnostic::redact).unwrap_or_default(),
                stdout: String::new(),
            })),
        }
    }

    async fn read_response(stdout: &mut tokio::process::ChildStdout) -> Result<RemoteRunChildResp> {
        let mut header = [0; CHILD_HEADER_LEN];
        stdout.read_exact(&mut header).await?;
        let len = decode_child_header(&header).map_err(anyhow::Error::msg)?;
        let mut bytes = vec![0; len as usize];
        stdout.read_exact(&mut bytes).await?;
        RemoteRunChildResp::decode_body(&bytes).map_err(anyhow::Error::msg)
    }

    pub(super) struct RunContext {
        pub(super) exe: PathBuf,
        pub(super) state: PathBuf,
        pub(super) device: Device,
        pub(super) config: ba_protocol::BaConfig,
        pub(super) demand: fs::File,
    }

    pub(super) fn failure(err: anyhow::Error) -> RemoteRunErr {
        RemoteRunErr {
            error_code: "INTERNAL_ERROR".into(),
            message: ba_farm::diagnostic::redact_chain(&err),
            hint: "Remote Blood failed in the worker sandbox.".into(),
            stdout: String::new(),
        }
    }

    fn stopped() -> RemoteRunErr {
        RemoteRunErr {
            error_code: "JOB_CANCELLED".into(),
            message: "Remote Blood run was cancelled.".into(),
            hint: String::new(),
            stdout: String::new(),
        }
    }

    fn yielded() -> RemoteRunErr {
        RemoteRunErr {
            error_code: "LOCAL_PRIORITY".into(),
            message: "Worker capacity is reserved for local renders.".into(),
            hint: String::new(),
            stdout: String::new(),
        }
    }

    pub(super) async fn run(
        ctx: &RunContext,
        bundle: PathBuf,
        ext_dirs: Vec<PathBuf>,
        progress: tokio::sync::mpsc::UnboundedSender<(u8, u64)>,
        stop: CancellationToken,
    ) -> std::result::Result<RemoteRunChildOutput, RemoteRunErr> {
        use ba_supervisor::{farm, gpu_slot};
        use std::time::Duration;
        let dir = super::super::scratch::create(&ctx.state).context("staging remote job").map_err(failure)?;
        let project = dir.path().join("project");
        let staging = project.clone();
        let source = bundle.clone();
        let _ = progress.send((RemoteRunStage::Unpacking.code(), 0));
        tokio::task::spawn_blocking(move || unpack_input_bundle(&source, &staging))
            .await.context("joining remote input staging").map_err(failure)?
            .context("unpacking verified remote input").map_err(failure)?;
        let result = dir.path().join("scene");
        let lib = super::super::launcher::cycles_runtime_dir().map_err(failure)?;
        let blood = ba_commands::blood_compile::discover_blood().map_err(failure)?;
        let sdk = ba_commands::blood_compile::discover_blood_sdk().context("missing Blood SDK").map_err(failure)?;
        let launch = remote_command(&ctx.exe, &lib, ctx.device, &ext_dirs, RemotePaths {
            project: &project, bundle: &bundle, result: &result, blood: &blood, sdk: &sdk,
        }).context("launching remote Blood sandbox").map_err(failure)?;
        let mut command = tokio::process::Command::from(launch.command);
        command.kill_on_drop(true).stderr(Stdio::piped());
        let frame = RemoteRunChildReq::Run { bundle_path: BUNDLE.into(), out_scene_path: RESULT.into() }
            .encode_frame().map_err(|e| failure(anyhow!(e)))?;
        if stop.is_cancelled() {
            return Err(stopped());
        }
        let (mut child, _parent) = super::super::linux_pool::spawn(command).await.map_err(failure)?;
        drop(launch.info_write);
        let gpu = ctx.device != Device::Cpu;
        let admission = tokio::select! {
            biased;
            _ = stop.cancelled() => Err(stopped()),
            result = super::super::linux_pool::resolve_pid(&mut child, launch.info_read) => {
                result.map_err(failure).and_then(|pid| {
                    if farm::local_priority(&ctx.demand) {
                        return Err(yielded());
                    }
                    gpu_slot::farm_try_acquire(&ctx.config, gpu, pid)
                        .map_err(|err| failure(anyhow!(err)))?.ok_or_else(yielded)
                })
            }
        };
        let slot = match admission {
            Ok(slot) => slot,
            Err(err) => {
                super::super::launcher::kill_process_tree(&mut child).await;
                return Err(err);
            }
        };
        let stderr = child.stderr.take().map(super::super::child::StderrCapture::spawn);
        let exchange = async {
            let mut stdout = child.stdout.take().context("missing result pipe")?;
            let mut stdin = child.stdin.take().context("missing request pipe")?;
            stdin.write_all(&frame).await?;
            drop(stdin);
            loop {
                match read_response(&mut stdout).await? {
                    RemoteRunChildResp::Progress { stage, elapsed_ms } => {
                        let _ = progress.send((stage, elapsed_ms));
                    }
                    response => break Ok(response),
                }
            }
        };
        let pressure = async {
            loop {
                tokio::time::sleep(Duration::from_millis(250)).await;
                if farm::local_priority(&ctx.demand) || gpu_slot::farm_pressure(&ctx.config, gpu)
                {
                    break;
                }
            }
        };
        let response = tokio::select! {
            biased;
            _ = stop.cancelled() => Err(stopped()),
            _ = pressure => Err(yielded()),
            value = exchange => Ok(value),
        };
        // Never hand a result to CAS while untrusted code still has the inode open.
        super::super::launcher::kill_process_tree(&mut child).await;
        drop(slot);
        let response = match response? {
            Ok(response) => response,
            Err(error) => {
                let mut err = failure(error);
                if let Some(tail) = stderr {
                    let detail = ba_farm::diagnostic::redact(&String::from_utf8_lossy(&tail.finish().await));
                    if !detail.is_empty() {
                        err.message.push('\n');
                        err.message.push_str(&detail);
                    }
                }
                return Err(err);
            }
        };
        match response {
            RemoteRunChildResp::Done { meta, stdout, artifact_hash, cache_hit, compile_ms, exec_ms, pack_ms, qa_summary } => {
                let stat = fs::symlink_metadata(&result).context("inspecting remote result").map_err(failure)?;
                if !stat.is_file() || stat.len() == 0 || stat.len() > ba_farm::MAX_SCENE as u64
                    || stat.len() != meta.raw_scene_len
                {
                    return Err(failure(anyhow!("invalid remote result size")));
                }
                let sealed_scene_path = tempfile::NamedTempFile::new_in(&ctx.state)
                    .context("staging remote result").map_err(failure)?.into_temp_path();
                fs::rename(&result, &sealed_scene_path).context("promoting remote result").map_err(failure)?;
                Ok(RemoteRunChildOutput {
                    sealed_scene_path, meta: *meta, stdout, artifact_hash, cache_hit, compile_ms, exec_ms, pack_ms, qa_summary,
                })
            }
            RemoteRunChildResp::Error(error) => Err(ba_farm::diagnostic::redact_remote_error(error)),
            RemoteRunChildResp::Progress { .. } => unreachable!("exchange consumes progress"),
        }
    }
}
