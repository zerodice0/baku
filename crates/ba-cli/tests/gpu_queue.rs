//! Both slots are held with the real supervisor API. A solver must queue
//! before touching wgpu, so this test never needs a graphics adapter.
#![cfg(unix)]

use ba_supervisor::gpu_slot;
use serde_json::Value;
use std::io::{BufRead, BufReader, Write};
use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::sync::mpsc;
use std::time::Duration;

// The first process can pay for macOS to validate the freshly linked CLI binary.
const STARTUP_TIMEOUT: Duration = Duration::from_secs(30);
const SIGNAL_TIMEOUT: Duration = Duration::from_secs(5);

fn test_dir() -> tempfile::TempDir {
    tempfile::tempdir_in(env!("CARGO_TARGET_TMPDIR")).unwrap()
}

fn isolated_command(root: &Path) -> Command {
    let mut cmd = Command::new(ba_bin());
    cmd.env("BAKU_CONFIG", root.join("config.json"))
        .env("BAKU_RUNTIME_DIR", root.join("runtime"))
        .env("BAKU_GPU_SLOT_PREFIX", root.join("slot"))
        .env("BAKU_GPU_SLOTS", "1")
        .env("BAKU_GPU_MIN_FREE_MIB", "0")
        .env_remove("BA_GPU_SLOT_HELD");
    cmd
}

#[test]
fn solver_and_external_command_share_the_render_queue() {
    let root = test_dir();
    let prefix = root.path().join("slot");
    let command = |session: &str| {
        let mut cmd = isolated_command(root.path());
        cmd.args(["--session", session])
            .env("BAKU_GPU_SLOTS", "2")
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        cmd
    };
    let queued = |session: &str, args: &[&str]| {
        let mut child = command(session).args(args).spawn().unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let wait: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
        assert_eq!(wait["stage"], "gpu_wait");
        child
    };
    let first = gpu_slot::try_acquire_as(&prefix, 2, Some("render-a"), None)
        .unwrap()
        .unwrap();
    let second = gpu_slot::try_acquire_as(&prefix, 2, Some("render-b"), None)
        .unwrap()
        .unwrap();
    let mut solver = queued("solver", &["fluid", "solve", "--frames", "1"]);
    let external = queued(
        "inference",
        &[
            "gpu",
            "run",
            "--",
            "sh",
            "-c",
            r#"test -f "$BA_GPU_SLOT_HELD" && echo "$1" && exit 23"#,
            "sh",
            "--session",
        ],
    );
    let status = command("watch").args(["gpu", "status"]).output().unwrap();
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["slots"][0]["holder"]["session"], "render-a");
    assert_eq!(report["slots"][1]["holder"]["session"], "render-b");
    assert_eq!(report["queue"][0]["session"], "solver");
    assert_eq!(report["queue"][1]["session"], "inference");
    solver.kill().unwrap();
    solver.wait().unwrap();
    drop(first);
    let done = external.wait_with_output().unwrap();
    assert_eq!(done.status.code(), Some(23));
    assert_eq!(done.stdout, b"--session\n");
    assert!(gpu_slot::queue_holders(&prefix).unwrap().is_empty());
    drop(second);
    assert!(
        gpu_slot::slot_states(&prefix, 2)
            .iter()
            .all(|slot| !slot.taken)
    );
}

/// Physics solved inside the CLI process takes a machine slot like a render does, and a
/// script without physics takes none.
#[test]
fn in_process_solves_queue_before_touching_the_gpu() {
    let root = test_dir();
    let prefix = root.path().join("slot");
    let command = |session: &str| {
        let mut cmd = isolated_command(root.path());
        cmd.args(["--native", "--session", session])
            .env("BAKU_DAEMON_BIN", root.path().join("no-daemon"))
            .env_remove("BA_NATIVE")
            .env_remove("BA_DAEMON")
            .stderr(Stdio::piped())
            .stdout(Stdio::piped());
        cmd
    };
    let render = gpu_slot::try_acquire_as(&prefix, 1, Some("render"), None)
        .unwrap()
        .unwrap();
    // Modeling needs no GPU: it finishes while the only slot is taken.
    let modeled = command("rigid")
        .args([
            "script",
            "--code",
            r#"ba.shape.box(0.1).z0(0.6).put("Drop");"#,
        ])
        .output()
        .unwrap();
    assert!(
        modeled.status.success() && modeled.stderr.is_empty(),
        "{}",
        String::from_utf8_lossy(&modeled.stderr)
    );
    let queued = |session: &str, code: &str| {
        let mut child = command(session)
            .args(["script", "--code", code])
            .spawn()
            .unwrap();
        let mut line = String::new();
        BufReader::new(child.stderr.as_mut().unwrap())
            .read_line(&mut line)
            .unwrap();
        let wait: Value = serde_json::from_str(&line).unwrap_or_else(|_| panic!("{line}"));
        assert_eq!(wait["stage"], "gpu_wait", "{wait}");
        assert_eq!(wait["session"], session);
        child
    };
    let cloth = queued(
        "cloth",
        r#"const {plane, cloth} = ba.shape; plane(0.4, 0.4, {segs: 12}).z0(0.24).put("Drape");
           return cloth("Drape", {preset: "linen", frames: 2});"#,
    );
    let rigid = queued(
        "rigid",
        r#"return ba.shape.rigid([{name: "Drop", mass: 1}], {frames: 2, floorZ: 0});"#,
    );
    let status = command("watch").args(["gpu", "status"]).output().unwrap();
    let report: Value = serde_json::from_slice(&status.stdout).unwrap();
    assert_eq!(report["slots"][0]["holder"]["session"], "render");
    assert_eq!(report["queue"][0]["session"], "cloth");
    assert_eq!(report["queue"][1]["session"], "rigid");
    drop(render);
    // Each solve ran once it had the slot. Without a graphics adapter it then says so.
    for solve in [cloth, rigid] {
        let done = solve.wait_with_output().unwrap();
        let stderr = String::from_utf8_lossy(&done.stderr);
        assert!(
            done.status.success() || stderr.contains("wgpu adapter"),
            "{stderr}"
        );
        if done.status.success() {
            let result: Value = serde_json::from_slice(&done.stdout).unwrap();
            assert!(
                result["result"]["engine"]
                    .as_str()
                    .is_some_and(|engine| engine.ends_with("-gpu")),
                "{result}"
            );
        }
    }
    assert!(gpu_slot::queue_holders(&prefix).unwrap().is_empty());
    assert!(
        gpu_slot::slot_states(&prefix, 1)
            .iter()
            .all(|slot| !slot.taken)
    );
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
#[test]
fn an_expectation_that_cannot_fit_is_rejected_before_starting() {
    let root = test_dir();
    let total = ba_supervisor::vram::query_gpu_memory()
        .expect("Apple silicon has unified memory")
        .total_mib
        .to_string();
    let mark = root.path().join("ran");
    let output = isolated_command(root.path())
        .env_remove(ba_supervisor::vram::ENV_GPU_MEMORY_PROBE)
        .env("BAKU_GPU_MIN_FREE_MIB", "1")
        .args(["gpu", "run", "--expected-mib", &total, "--", "touch"])
        .arg(&mark)
        .output()
        .unwrap();
    assert!(!output.status.success());
    assert!(!mark.exists(), "the impossible workload ran");
    assert!(
        String::from_utf8_lossy(&output.stderr).contains("exceeds total GPU memory"),
        "{output:?}"
    );
    assert!(
        gpu_slot::queue_holders(&root.path().join("slot"))
            .unwrap()
            .is_empty()
    );
}

struct Workload {
    ba: Child,
    group: Option<libc::pid_t>,
    grandchild: Option<libc::pid_t>,
}

impl Drop for Workload {
    fn drop(&mut self) {
        if let Some(group) = self.group {
            unsafe { libc::kill(-group, libc::SIGKILL) };
        }
        if let Some(grandchild) = self.grandchild {
            unsafe { libc::kill(grandchild, libc::SIGKILL) };
        }
        if matches!(self.ba.try_wait(), Ok(None)) {
            let _ = self.ba.kill();
            let _ = self.ba.wait();
        }
    }
}

fn reported_lines(pipe: impl std::io::Read + Send + 'static) -> mpsc::Receiver<String> {
    let (send, receive) = mpsc::channel();
    std::thread::spawn(move || {
        for line in BufReader::new(pipe).lines().map_while(Result::ok) {
            if send.send(line).is_err() {
                break;
            }
        }
    });
    receive
}

#[test]
fn term_keeps_the_slot_until_the_grandchild_releases_it() {
    let root = test_dir();
    let prefix = root.path().join("slot");
    let mut workload = Workload {
        ba: isolated_command(root.path())
            .args([
                "gpu",
                "run",
                "--",
                "sh",
                "-c",
                r#"
                    echo "$$"
                    exec 3<&0
                    sh -c '
                        echo "$$"
                        trap "echo term; read release; exit 0" TERM
                        while kill -0 "$1" 2>/dev/null; do sleep 0.02; done
                        sleep 30 &
                        echo ready
                        wait "$!"
                    ' sh "$$" <&3 &
                "#,
            ])
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .unwrap(),
        group: None,
        grandchild: None,
    };
    let lines = reported_lines(workload.ba.stdout.take().unwrap());
    let group = lines
        .recv_timeout(STARTUP_TIMEOUT)
        .unwrap()
        .parse()
        .unwrap();
    let line = || lines.recv_timeout(SIGNAL_TIMEOUT).unwrap();
    let grandchild = line().parse().unwrap();
    workload.group = Some(group);
    workload.grandchild = Some(grandchild);
    assert_eq!(line(), "ready");
    assert_eq!(
        unsafe { libc::kill(workload.ba.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    assert_eq!(line(), "term", "the grandchild did not receive TERM");
    assert!(gpu_slot::slot_states(&prefix, 1)[0].taken);
    assert!(workload.ba.try_wait().unwrap().is_none());
    writeln!(workload.ba.stdin.take().unwrap(), "release").unwrap();
    assert_eq!(
        lines.recv_timeout(SIGNAL_TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(
        workload.ba.wait().unwrap().code(),
        Some(128 + libc::SIGTERM)
    );
    assert_eq!(unsafe { libc::kill(-group, 0) }, -1);
    assert_eq!(
        std::io::Error::last_os_error().raw_os_error(),
        Some(libc::ESRCH)
    );
    workload.grandchild = None;
    workload.group = None;
    assert!(!gpu_slot::slot_states(&prefix, 1)[0].taken);
}

#[test]
fn term_while_queued_removes_the_ticket_without_starting() {
    let root = test_dir();
    let prefix = root.path().join("slot");
    let mark = root.path().join("ran");
    let _slot = gpu_slot::try_acquire(&prefix, 1).unwrap().unwrap();
    let mut workload = Workload {
        ba: isolated_command(root.path())
            .env(ba_supervisor::vram::ENV_GPU_MEMORY_PROBE, "none")
            .args(["gpu", "run", "--expected-mib", "64", "--", "touch"])
            .arg(&mark)
            .stderr(Stdio::piped())
            .spawn()
            .unwrap(),
        group: None,
        grandchild: None,
    };
    let lines = reported_lines(workload.ba.stderr.take().unwrap());
    let waiting: Value =
        serde_json::from_str(&lines.recv_timeout(STARTUP_TIMEOUT).unwrap()).unwrap();
    assert_eq!(waiting["stage"], "gpu_wait");
    assert_eq!(
        unsafe { libc::kill(workload.ba.id() as libc::pid_t, libc::SIGTERM) },
        0
    );
    assert_eq!(
        lines.recv_timeout(SIGNAL_TIMEOUT),
        Err(mpsc::RecvTimeoutError::Disconnected)
    );
    assert_eq!(
        workload.ba.wait().unwrap().code(),
        Some(128 + libc::SIGTERM)
    );
    assert!(!mark.exists());
    assert!(gpu_slot::queue_holders(&prefix).unwrap().is_empty());
}

#[allow(dead_code)]
fn ba_bin() -> std::path::PathBuf {
    std::env::var_os("BAKU_TEST_BA_BIN")
        .filter(|v| !v.is_empty())
        .or_else(|| std::env::var_os("BAKU_BIN").filter(|v| !v.is_empty()))
        .map(std::path::PathBuf::from)
        .unwrap_or_else(|| std::path::PathBuf::from(env!("CARGO_BIN_EXE_ba")))
}
