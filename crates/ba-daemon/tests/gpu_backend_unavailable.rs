//! A daemon asked for the GPU (BAKU_GPU=1) on a machine where no GPU backend comes up reports
//! policy permission at boot, then refuses its first GPU work cleanly instead of crashing:
//! session.open of a saved .blend, a Cycles render on the CPU (when the worker binary exists),
//! then a GPU render request (`device: "GPU"`), whose isolated renderer probe fails cleanly with
//! `INVALID_STATE`. After that `session.info` says the GPU is off (`enabled: false`, `backend:
//! "NONE"`, non-empty `reason`), `session.ping {"init_gpu": true}` refuses with `INVALID_STATE`,
//! and the editor process holds no GPU device (`assert_gpu_free`).
//!
//! Two failure modes of the isolated Cycles worker:
//! 1. The worker binary path (`BA_CYCLES_WORKER`) is unavailable on disk.
//! 2. The worker binary runs `--version --features` and `--device CPU` normally, but refuses
//!    GPU compute backends (`METAL` / `OPTIX` / `CUDA` / `HIP`).
//!
//! The tests run in parallel: each has its own root, runtime folder and sockets (named after the
//! root), and every wait is bounded, so a hang fails the test and its daemons are ended.

mod common;
use ba_supervisor::{SessionClient, SupervisorError};
use serde_json::{Value, json};
use std::ffi::OsString;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

/// How long any one step may take before the test calls it hung: failure detection, not a timing
/// check.
const HUNG: Duration = Duration::from_secs(180);

struct Daemon {
    child: Child,
    client: SessionClient,
    log: PathBuf,
}

impl Drop for Daemon {
    /// A daemon left by a failed step is ended, never left running (--idle-shutdown 0).
    fn drop(&mut self) {
        if let Ok(None) = self.child.try_wait() {
            let _ = self.child.kill();
            let _ = self.child.wait();
        }
    }
}

fn log_of(log: &Path) -> String {
    std::fs::read_to_string(log).unwrap_or_default()
}

/// ba-daemon for `session` under `root` (one per test: its socket is named after it), with `env`
/// added and `args`, answering.
fn start(root: &Path, session: &str, env: &[(&str, OsString)], args: &[&str]) -> Daemon {
    // Short: socket paths must fit in 100 bytes.
    let tag = root.file_name().unwrap().to_string_lossy();
    let socket = std::env::temp_dir().join(format!("ba-gpuu-{tag}-{session}.sock"));
    let log = root.join(format!("{session}.log"));
    let file = std::fs::File::create(&log).unwrap();
    let mut command = Command::new(daemon_bin());
    command
        .env("BAKU_RUNTIME_DIR", root.join("rt"))
        .env("BAKU_TOKEN", "t")
        .env_remove("BAKU_GPU")
        .env_remove("BA_CORE_CYCLES_WORKER")
        .env_remove("BA_CCL_WORKER")
        .args(["--session", session, "--idle-shutdown", "0", "--socket"])
        .arg(&socket)
        .args(args)
        .stdin(Stdio::null())
        .stdout(file.try_clone().unwrap())
        .stderr(file);
    for (key, value) in env {
        command.env(key, value);
    }
    let mut daemon = Daemon {
        child: command.spawn().expect("start ba-daemon"),
        client: SessionClient::new(socket, "t"),
        log,
    };
    let started = Instant::now();
    while daemon.client.ping().is_err() {
        if let Ok(Some(status)) = daemon.child.try_wait() {
            panic!(
                "ba-daemon exited during boot ({status}): {}",
                log_of(&daemon.log)
            );
        }
        if started.elapsed() > HUNG {
            panic!("ba-daemon never answered: {}", log_of(&daemon.log));
        }
        std::thread::sleep(Duration::from_millis(50));
    }
    daemon
}

impl Daemon {
    /// `cmd`'s reply, waited for on a helper thread so a hung daemon fails the test (Drop then
    /// ends it).
    fn try_call(&self, cmd: &str, params: Value) -> Result<Value, SupervisorError> {
        let (client, command) = (self.client.clone(), cmd.to_string());
        let (reply, answer) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = reply.send(client.call(&command, params));
        });
        answer
            .recv_timeout(HUNG)
            .unwrap_or_else(|_| panic!("{cmd} did not answer: {}", log_of(&self.log)))
    }

    fn call(&self, cmd: &str, params: Value) -> Value {
        self.try_call(cmd, params)
            .unwrap_or_else(|e| panic!("{cmd}: {e}; log: {}", log_of(&self.log)))
    }

    fn stop(mut self) {
        self.call("session.shutdown", json!({}));
        let started = Instant::now();
        let status = loop {
            if let Some(status) = self.child.try_wait().unwrap() {
                break status;
            }
            if started.elapsed() > HUNG {
                panic!(
                    "ba-daemon did not exit after session.shutdown: {}",
                    log_of(&self.log)
                );
            }
            std::thread::sleep(Duration::from_millis(50));
        };
        assert!(
            status.success(),
            "ba-daemon exited with {status}: {}",
            log_of(&self.log)
        );
    }
}

/// A saved .blend with a Cycles scene (a cube, a camera, a light), made by a GPU-free daemon.
fn saved_blend(root: &Path) -> PathBuf {
    let blend = root.join("scene.blend");
    let daemon = start(root, "make", &[], &["--no-gpu"]);
    daemon.call(
        "script.run",
        json!({"code": "const sc = C.scene;
for (const o of [...D.objects]) D.objects.remove(o, {do_unlink: true});
await bpy.ops.mesh.primitive_cube_add({size: 2});
const cam = D.objects.new('Cam', D.cameras.new('Cam'));
sc.collection.objects.link(cam);
cam.location = [4, -4, 3];
cam.rotation_euler = [1.1, 0, 0.785];
sc.camera = cam;
sc.collection.objects.link(D.objects.new('Key', D.lights.new('Key', 'SUN')));
sc.render.engine = 'CYCLES';
sc.cycles.samples = 1;
sc.render.resolution_x = 32;
sc.render.resolution_y = 18;"}),
    );
    daemon.call("session.save", json!({"path": blend}));
    daemon.stop();
    blend
}

fn assert_lazy_boot_and_gpu_refusal(daemon: &Daemon, root: &Path, check_cpu_render: bool) {
    // Policy permission before any GPU work: the renderer has not been asked for yet.
    let info = daemon.call("session.info", json!({}));
    let gpu = &info["gpu"];
    assert_eq!(
        gpu["enabled"], true,
        "policy permission before init: {info}"
    );
    assert_eq!(gpu["backend"], "lazy", "{info}");
    assert_eq!(gpu["authoring_enabled"], false, "{info}");
    let device = gpu["cycles_device"].as_str().unwrap_or_default();
    assert!(
        !matches!(device, "" | "NONE" | "lazy"),
        "the uninitialised renderer reports AUTO or the configured device: {info}"
    );
    assert!(
        gpu.get("worker_pid").is_some_and(Value::is_null),
        "no renderer yet: {info}"
    );
    let editor = daemon.child.id();
    common::assert_gpu_free(editor);

    if check_cpu_render {
        let png = root.join("frame.png");
        let frame = daemon.call("render.frame", json!({"path": png, "device": "CPU"}));
        assert_eq!(frame["device"], "CPU", "{frame}");
        assert!(png.is_file(), "{frame}");
    }

    // First GPU work: isolated renderer probe fails cleanly with INVALID_STATE and turns GPU off.
    let gpu_render = daemon
        .try_call(
            "render.frame",
            json!({"path": root.join("gpu.png"), "device": "GPU"}),
        )
        .unwrap_err();
    match &gpu_render {
        SupervisorError::Remote(body) => {
            assert_eq!(
                body.code,
                ba_supervisor::ba_protocol::ErrorCode::InvalidState,
                "{gpu_render:?}"
            );
            assert!(
                !body.message.trim().is_empty(),
                "a clean refusal says what failed: {body:?}"
            );
        }
        other => panic!("GPU render without a GPU backend: {other:?}"),
    }
    let info = daemon.call("session.info", json!({}));
    assert_eq!(info["gpu"]["enabled"], false, "{info}");
    assert_eq!(info["gpu"]["backend"], "NONE", "{info}");
    assert!(
        info["gpu"]["reason"]
            .as_str()
            .is_some_and(|r| !r.is_empty()),
        "a GPU-free session says why: {info}"
    );
    assert_eq!(info["gpu"]["authoring_enabled"], false, "{info}");
    assert!(
        info["gpu"].get("worker_pid").is_some_and(Value::is_null),
        "{info}"
    );

    // init_gpu fails with INVALID_STATE as well.
    let retry = daemon
        .try_call("session.ping", json!({"init_gpu": true}))
        .unwrap_err();
    assert!(
        matches!(&retry, SupervisorError::Remote(body) if body.code == ba_supervisor::ba_protocol::ErrorCode::InvalidState),
        "{retry:?}"
    );

    // The editor still holds no GPU device after the failed attempt.
    common::assert_gpu_free(editor);
}

fn temp_root(tag: &str) -> PathBuf {
    let root =
        PathBuf::from(env!("CARGO_TARGET_TMPDIR")).join(format!("{tag}-{}", std::process::id()));
    let _ = std::fs::remove_dir_all(&root);
    std::fs::create_dir_all(&root).unwrap();
    root
}

#[test]
fn a_gpu_daemon_without_a_cycles_worker_runs_gpu_free() {
    let root = temp_root("noworker");
    let blend = saved_blend(&root);
    let missing_worker = root.join("missing-ba-cycles-worker");
    let daemon = start(
        &root,
        "gpu",
        &[
            ("BAKU_GPU", "1".into()),
            ("BA_CYCLES_WORKER", missing_worker.into()),
        ],
        &[],
    );
    daemon.call("session.open", json!({"path": blend}));
    assert_lazy_boot_and_gpu_refusal(&daemon, &root, false);
    daemon.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[test]
fn a_gpu_daemon_whose_gpu_backend_fails_runs_gpu_free() {
    use std::os::unix::fs::PermissionsExt;

    let root = temp_root("badgpu");
    let real_worker = ba_core::cycles_live::discover_binary(Path::new(""))
        .expect("discover real ba-cycles-worker");
    assert!(
        real_worker.is_file(),
        "real ba-cycles-worker not found at {}",
        real_worker.display()
    );
    let wrapper = root.join("failing-gpu-worker.sh");
    let probes = root.join("gpu-probes");
    let escaped = real_worker.to_string_lossy().replace('\'', "'\\''");
    let probe_log = probes.to_string_lossy().replace('\'', "'\\''");
    let script = format!(
        "#!/bin/sh\nprev=\"\"\nfor arg in \"$@\"; do\n  if [ \"$prev\" = \"--device\" ]; then\n    case \"$arg\" in\n      METAL|OPTIX|CUDA|HIP)\n        echo \"$arg\" >> '{probe_log}'\n        echo \"GPU backend unavailable\" >&2\n        exit 1\n        ;;\n    esac\n  fi\n  prev=\"$arg\"\ndone\nexec '{escaped}' \"$@\"\n"
    );
    std::fs::write(&wrapper, script).unwrap();
    let mut perms = std::fs::metadata(&wrapper).unwrap().permissions();
    perms.set_mode(0o755);
    std::fs::set_permissions(&wrapper, perms).unwrap();

    let blend = saved_blend(&root);
    let daemon = start(
        &root,
        "gpu",
        &[
            ("BAKU_GPU", "1".into()),
            ("BA_CYCLES_WORKER", wrapper.into()),
        ],
        &[],
    );
    daemon.call("session.open", json!({"path": blend}));
    assert_lazy_boot_and_gpu_refusal(&daemon, &root, true);
    std::fs::remove_file(&probes).unwrap();

    // Adding an armature in a fresh CLI session selects the daemon's default EEVEE
    // scene rather than the native CLI's default Cycles scene.
    daemon.call(
        "script.run",
        json!({"code":"bpy.ops.object.armature_add(); C.scene.render.engine = 'BLENDER_EEVEE';"}),
    );
    for (command, mut params) in [
        ("render.frame", json!({"path":root.join("rig.png")})),
        (
            "render.sequence",
            json!({"out_dir":root.join("rig-seq"),"frame_start":1,"frame_end":2}),
        ),
        (
            "render.contact_sheet",
            json!({"path":root.join("rig-sheet.png"),"frames":[1,2],"tile_width":32,"tile_height":18}),
        ),
    ] {
        params["device"] = json!("CPU");
        params["samples"] = json!(1);
        let result = daemon.call(command, params);
        assert_eq!(result["device"], "CPU", "{command}: {result}");
        assert!(result.get("device_fallback_reason").is_none(), "{result}");
    }
    assert!(!probes.exists(), "an explicit CPU render probed the GPU");

    let rig = root.join("rig.blend");
    daemon.call("session.save", json!({"path":rig}));
    daemon.call("session.open", json!({"path":rig}));
    for (command, mut params, output) in [
        (
            "render.frame",
            json!({"path":root.join("rig-auto.png")}),
            root.join("rig-auto.png"),
        ),
        (
            "render.sequence",
            json!({"out_dir":root.join("rig-auto-seq"),"frame_start":1,"frame_end":2}),
            root.join("rig-auto-seq/frame_0002.png"),
        ),
        (
            "render.contact_sheet",
            json!({"path":root.join("rig-auto-sheet.png"),"frames":[1,2],"tile_width":32,"tile_height":18}),
            root.join("rig-auto-sheet.png"),
        ),
    ] {
        params["samples"] = json!(1);
        let result = daemon.call(command, params);
        assert_eq!(result["device"], "CPU", "{command}: {result}");
        let reason = result["device_fallback_reason"]
            .as_str()
            .expect("AUTO fallback reason");
        assert!(reason.contains("No usable GPU backend"), "{result}");
        assert!(result["warnings"].as_array().unwrap().contains(&json!(reason)));
        assert!(output.is_file(), "{command}: {result}");
    }
    let scene = daemon.call(
        "script.run",
        json!({"code":"return [C.scene.render.engine, D.objects.get('Armature').type];"}),
    );
    assert_eq!(scene["result"], json!(["BLENDER_EEVEE", "ARMATURE"]));

    daemon.call(
        "script.run",
        json!({"code":"C.scene.render.engine = 'CYCLES'; C.scene.cycles.device = 'GPU';"}),
    );
    let cycles = daemon.call(
        "render.frame",
        json!({"path":root.join("cycles-auto.png"),"samples":1}),
    );
    assert_eq!(cycles["device"], "CPU", "{cycles}");
    assert!(
        cycles["device_fallback_reason"]
            .as_str()
            .unwrap()
            .contains("No usable GPU backend")
    );

    if !cfg!(target_os = "macos") {
        for device in ["OPTIX", "CUDA", "HIP"] {
            daemon.call(
                "config.set",
                json!({"cycles_device":device,"apply_engine":false,"persist": false}),
            );
            let err = daemon
                .try_call("render.frame", json!({"path":root.join("named-gpu.png")}))
                .unwrap_err();
            assert!(
                matches!(&err, SupervisorError::Remote(body)
                    if body.code == ba_supervisor::ba_protocol::ErrorCode::InvalidState
                        && body.message.contains(&format!("No usable GPU backend for Cycles device '{device}'"))),
                "{err:?}"
            );
        }
    }
    daemon.call(
        "config.set",
        json!({"cycles_device":"CPU","apply_engine":false,"persist": false}),
    );
    let before = std::fs::read(&probes).unwrap();
    let status = daemon.call("session.ping", json!({"init_gpu": true}));
    assert_eq!(status["gpu"]["cycles_device"], "CPU");
    assert_eq!(std::fs::read(&probes).unwrap(), before, "CPU preference probed a GPU");
    daemon.stop();
    let _ = std::fs::remove_dir_all(&root);
}

#[allow(dead_code)]
fn daemon_bin() -> std::path::PathBuf {
    std::env::var_os("BAKU_TEST_DAEMON_BIN")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("BAKU_DAEMON_BIN").filter(|v| !v.is_empty()))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_BIN_EXE_ba-daemon")))
}
