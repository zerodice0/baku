#![cfg(unix)]

use serde_json::Value;
use std::{
    fs::{self, File, FileTimes},
    io::Write,
    path::{Path, PathBuf},
    process::{Command, Output, Stdio},
    thread,
    time::{Duration, Instant, UNIX_EPOCH},
};

const BA: &str = env!("CARGO_BIN_EXE_ba");
const SIMPLE: &[&str] = &["script.run", "--code", "return 1"];

struct Runtime(tempfile::TempDir);

impl Runtime {
    fn new() -> Self {
        Self(tempfile::Builder::new().prefix("br").tempdir_in(ba_test_support::test_root()).unwrap())
    }

    fn exec_dir(&self) -> PathBuf {
        self.0.path().join("exec")
    }

    fn command(&self, name: &str, args: &[&str]) -> Command {
        self.command_with(Path::new(BA), name, args)
    }

    fn command_with(&self, exe: &Path, name: &str, args: &[&str]) -> Command {
        let mut cmd = self.environment(exe);
        cmd.args(["--native", "--session", name]).args(args);
        cmd
    }

    /// The default route: no engine flag.
    fn daemon_command(&self, name: &str, args: &[&str]) -> Command {
        let mut cmd = self.environment(Path::new(BA));
        cmd.args(["--session", name]).args(args);
        cmd
    }

    fn environment(&self, exe: &Path) -> Command {
        let mut cmd = Command::new(exe);
        cmd
            .current_dir(self.0.path())
            .env("BAKU_RUNTIME_DIR", self.0.path())
            .env("BAKU_CONFIG", self.0.path().join("config.json"))
            .env("HOME", self.0.path())
            .env("BAKU_GPU", "0")
            .env_remove("BAKU_SOCKET")
            .env_remove("BAKU_TOKEN")
            .env_remove("BA_DAEMON")
            .env_remove("BA_LEGACY_BLENDER");
        cmd
    }

    fn sockets(&self) -> Vec<PathBuf> {
        let mut sockets: Vec<_> = fs::read_dir(self.exec_dir()).into_iter().flatten().flatten()
            .map(|e| e.path()).filter(|p| p.extension().is_some_and(|ext| ext == "s")).collect();
        sockets.sort();
        sockets
    }

    fn wait_for_slots(&self, count: usize) -> Vec<PathBuf> {
        wait_until(|| self.sockets().len() == count);
        self.sockets()
    }
}

fn wait_until(mut ready: impl FnMut() -> bool) {
    let start = Instant::now();
    while !ready() {
        assert!(start.elapsed() < Duration::from_secs(10), "timed out waiting for executor state");
        thread::sleep(Duration::from_millis(10));
    }
}

fn value(out: Output) -> Value {
    assert!(out.status.success(), "{:?}: {}", out.status, String::from_utf8_lossy(&out.stderr));
    serde_json::from_slice(&out.stdout).unwrap()
}

/// Script replies differ only in how long the script took.
fn untimed(stdout: &[u8]) -> String {
    let text = String::from_utf8(stdout.to_vec()).unwrap();
    match text.split_once("\"elapsed_ms\":") {
        Some((head, tail)) => format!("{head}{}", &tail[tail.find('}').unwrap()..]),
        None => text,
    }
}

fn same_output(warm: Output, cold: Output) {
    assert_eq!(warm.status.code(), cold.status.code());
    assert_eq!(untimed(&warm.stdout), untimed(&cold.stdout));
    assert_eq!(warm.stderr, cold.stderr);
}

fn pipe(mut cmd: Command, text: &str) -> Output {
    let mut child = cmd.stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped()).spawn().unwrap();
    child.stdin.take().unwrap().write_all(text.as_bytes()).unwrap();
    child.wait_with_output().unwrap()
}

#[test]
fn warm_dispatch_matches_oneshot_and_replays_stdin_on_fallback() {
    let (resident, local) = (Runtime::new(), Runtime::new());
    // The session store is writable but a resident cannot create its private directory.
    fs::write(local.exec_dir(), b"not a directory").unwrap();
    for dir in [&resident, &local] {
        value(dir.command("hero", SIMPLE).output().unwrap());
    }
    let socket = resident.wait_for_slots(1).pop().unwrap();
    for args in [
        &[
            "script.run", "--code", "ba.mesh.cube({name:'Cube'}); return 4",
        ][..],
        &["mesh.inspect", "--object", "Cube"],
        &["script.run", "--code", "return 2"],
        &["script.run", "--code", "throw new Error('intentional')"],
    ] {
        same_output(resident.command("hero", args).output().unwrap(), local.command("hero", args).output().unwrap());
    }
    for (relative, number) in [("left", 23), ("right", 45)] {
        let script = format!("return {number}");
        let args = ["script", "-"];
        same_output(pipe(resident.command("hero", &args), &script), pipe(local.command("hero", &args), &script));
        let dir = resident.0.path().join(relative);
        fs::create_dir(&dir).unwrap();
        fs::write(dir.join("entry.js"), script).unwrap();
        assert_eq!(value(resident.command("hero", &["script", "entry.js"]).current_dir(dir).output().unwrap())["result"], number);
    }
    for dir in [&resident, &local] {
        let shot = dir.0.path().join("shots/s01");
        fs::create_dir_all(&shot).unwrap();
        fs::write(dir.0.path().join("project.json"), r#"{"schema":"baku.project/1"}"#).unwrap();
        fs::write(shot.join("main.blend"), b"other editor").unwrap();
    }
    let args = ["--native-strict", "script.run", "--json=-"];
    let payload = r#"{"code":"ba.mesh.cube(); ba.export.glb({path:'early.glb'});const save=ba['session']['save'];save({path:'shots/s01/main.blend'});"}"#;
    let warm = pipe(resident.command("hero", &args), payload);
    let error: Value = serde_json::from_slice(&warm.stderr).unwrap();
    assert_eq!(error["error"]["code"], "FallbackRequired");
    same_output(warm, pipe(local.command("hero", &args), payload));
    assert!(!resident.0.path().join("early.glb").exists());
    assert!(socket.exists());
    value(resident.command("hero", &["session.shutdown"]).output().unwrap());
    assert!(!socket.exists());
}

#[test]
fn disconnect_aborts_a_live_draft_and_the_next_command_works() {
    let rt = Runtime::new();
    let before = value(rt.command("a", &["script.run", "--code", "ba.mesh.cube({name:'Kept'}); return 1"]).output().unwrap());
    let socket = rt.wait_for_slots(1).pop().unwrap();
    let session = rt.0.path().join("native/session-a");
    let scene = session.join("scene.bin");
    let bytes = fs::read(&scene).unwrap();
    let writer = File::options().read(true).write(true).open(session.join("writer.lock")).unwrap();
    let mut blocked = rt.command("a", &[
        "script.run", "--timeout_ms", "60000", "--code",
        "ba.mesh.cube({name:'Discarded'}); for (;;) {}",
    ]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    let start = Instant::now();
    loop {
        match writer.try_lock() {
            Err(fs::TryLockError::WouldBlock) => break,
            Ok(()) => writer.unlock().unwrap(),
            Err(err) => panic!("{err}"),
        }
        if start.elapsed() >= Duration::from_secs(10) || blocked.try_wait().unwrap().is_some() {
            let _ = blocked.kill();
            let _ = blocked.wait();
            panic!("script never held the draft lock");
        }
        thread::sleep(Duration::from_millis(10));
    }
    blocked.kill().unwrap();
    blocked.wait().unwrap();
    wait_until(|| !socket.exists());
    assert_eq!(fs::read(scene).unwrap(), bytes);
    let next = value(rt.command("a", SIMPLE).output().unwrap());
    assert_eq!(next["result"], 1);
    assert_eq!(next["revision"], before["revision"]);
}

/// Stops the runtime's daemons however the test ends.
struct Daemons<'a>(&'a Runtime);

impl Drop for Daemons<'_> {
    fn drop(&mut self) {
        let _ = self.0.daemon_command("d", &["daemon", "stop", "--all", "--kill"]).output();
    }
}

#[test]
fn implicit_and_explicit_routes_keep_their_render_defaults() {
    if !Path::new(BA).with_file_name("ba-daemon").exists() {
        eprintln!("skipping: ba-daemon binary not built beside ba");
        return;
    }
    let rt = Runtime::new();
    let _daemons = Daemons(&rt);
    for (name, flags, engine) in [
        ("implicit", &[][..], "BLENDER_EEVEE"),
        ("daemon", &["--daemon"][..], "BLENDER_EEVEE"),
        ("native", &["--native"][..], "CYCLES"),
    ] {
        let run = |args: &[&str]| {
            let mut cmd = rt.environment(Path::new(BA));
            value(cmd.args(flags).args(["--session", name]).args(args).output().unwrap())
        };
        let read = ["script.run", "--code", "return [C.scene.render.engine, C.scene.cycles.samples]"];
        let expected = serde_json::json!([engine, 4096]);
        assert_eq!(run(&read)["result"], expected);
        run(&["session.reset"]);
        assert_eq!(run(&read)["result"], expected);
    }
}

#[test]
fn disconnect_cancels_a_daemon_script_and_the_next_command_works() {
    if !Path::new(BA).with_file_name("ba-daemon").exists() {
        eprintln!("skipping: ba-daemon binary not built beside ba");
        return;
    }
    let rt = Runtime::new();
    let _daemons = Daemons(&rt);
    let run = |code| value(rt.daemon_command("d", &["script.run", "--code", code]).output().unwrap());
    let running = || value(rt.daemon_command("d", &["session.ping"]).output().unwrap())["running"].clone();
    run("ba.mesh.cube({name:'Kept'}); return 1");
    let mut blocked = rt.daemon_command("d", &[
        "script.run", "--timeout_ms", "60000", "--code",
        "ba.mesh.cube({name:'Discarded'}); for (;;) {}",
    ]).stdout(Stdio::null()).stderr(Stdio::null()).spawn().unwrap();
    wait_until(|| running()["command"] == "script.run");
    blocked.kill().unwrap();
    blocked.wait().unwrap();
    wait_until(|| running().is_null());
    assert_eq!(
        run("return Array.from(D.objects, o => o.name)")["result"],
        serde_json::json!(["Camera", "Cube", "Kept", "Light"])
    );
}

#[test]
fn a_warm_process_forwards_to_a_live_daemon_and_leaves_starting_one_to_the_caller() {
    if !Path::new(BA).with_file_name("ba-daemon").exists() {
        eprintln!("skipping: ba-daemon binary not built beside ba");
        return;
    }
    let rt = Runtime::new();
    let _daemons = Daemons(&rt);
    let local = |args: &[&str]| {
        let mut cmd = rt.environment(Path::new(BA));
        cmd.args(["__resident_local", "--session", "d"]).args(args);
        cmd
    };
    // Starting the daemon does not need a warm process; the next command prepares one.
    value(rt.daemon_command("d", &["daemon", "start"]).output().unwrap());
    assert!(rt.sockets().is_empty());
    value(rt.daemon_command("d", &["script.run", "--code", "ba.mesh.cube({name:'Kept'}); return 1"]).output().unwrap());
    rt.wait_for_slots(1);
    let dir = rt.0.path().join("project");
    fs::create_dir(&dir).unwrap();
    fs::write(dir.join("entry.js"), "return D.objects.length").unwrap();
    for args in [
        &["script.run", "--code", "return Array.from(D.objects, o => o.name)"][..],
        &["script", "entry.js"],
        &["mesh.inspect", "--object", "Kept"],
        &["script.run", "--code", "throw new Error('intentional')"],
        &["script.run", "--unknown_flag", "1"],
        &["no.such_command"],
        &["job.status", "--job", "missing"],
    ] {
        let warm = rt.daemon_command("d", args).current_dir(&dir).output().unwrap();
        let cold = local(args).current_dir(&dir).output().unwrap();
        assert_eq!(warm.status.code(), cold.status.code());
        assert_eq!(untimed(&warm.stdout), untimed(&cold.stdout));
        let error = |out: &Output| {
            let mut reply: Value = serde_json::from_slice(&out.stderr).unwrap_or_default();
            reply.as_object_mut().map(|reply| reply.remove("ms"));
            reply["error"]["details"]["summary"] = Value::Null;
            reply
        };
        assert_eq!(error(&warm), error(&cold));
    }
    let args = ["script", "-"];
    same_output(pipe(rt.daemon_command("d", &args), "return 23"), pipe(local(&args), "return 23"));

    // A daemon that died is recovered by the caller: the warm process hands the command back.
    let pid = |out| value(out)["pid"].as_i64().unwrap();
    let ping = || rt.daemon_command("d", &["session.ping"]).output().unwrap();
    let first = pid(ping());
    // SAFETY: the test's own daemon.
    assert_eq!(unsafe { libc::kill(first as i32, libc::SIGKILL) }, 0);
    // SAFETY: signal 0 only asks whether the process is gone.
    wait_until(|| unsafe { libc::kill(first as i32, 0) } != 0);
    let mut caller = rt.daemon_command("d", &args);
    caller.env("RECOVERED_BY", "caller");
    assert_eq!(value(pipe(caller, "return 45"))["result"], 45);
    let second = pid(ping());
    assert_ne!(first, second);
    #[cfg(target_os = "linux")]
    assert!(
        fs::read(format!("/proc/{second}/environ")).unwrap()
            .split(|&b| b == 0).any(|entry| entry == b"RECOVERED_BY=caller"),
        "the daemon must start from the caller's environment"
    );
    // A stopped session starts again from the caller too.
    value(rt.daemon_command("d", &["daemon", "stop"]).output().unwrap());
    assert_eq!(value(rt.daemon_command("d", SIMPLE).output().unwrap())["result"], 1);
}

#[test]
fn independently_warm_sessions_do_not_block_or_share_documents() {
    let rt = Runtime::new();
    value(rt.command("a", &["script.run", "--code", "ba.mesh.cube({name:'A'}); return 1"]).output().unwrap());
    let a_socket = rt.wait_for_slots(1).pop().unwrap();
    value(rt.command("b", SIMPLE).output().unwrap());
    rt.wait_for_slots(2);

    let a = rt.command("a", &["status"]).stdout(Stdio::piped()).spawn().unwrap();
    let b = rt.command("b", &["status"]).stdout(Stdio::piped()).spawn().unwrap();
    assert_eq!(value(a.wait_with_output().unwrap())["entities"], 1);
    assert_eq!(value(b.wait_with_output().unwrap())["entities"], 0);
    value(rt.command("a", &["daemon", "stop"]).output().unwrap());
    assert!(!a_socket.exists());
    assert_eq!(rt.sockets().len(), 1);
}

#[test]
fn environment_and_executable_stamp_select_different_slots() {
    let rt = Runtime::new();
    let binary = rt.0.path().join("ba-copy");
    // A write descriptor of this process could leak into another test's child
    // and make the copy "text file busy".
    assert!(Command::new("cp").arg(BA).arg(&binary).status().unwrap().success());
    let cmd = || rt.command_with(&binary, "a", SIMPLE);
    value(cmd().output().unwrap());
    let first = rt.wait_for_slots(1).pop().unwrap();

    // Harnesses change variables ba never reads on every call; those share the slot.
    value(cmd().env("PI_TOOL_CALL_ID", "new").output().unwrap());
    assert_eq!(rt.sockets(), [first.clone()]);
    value(cmd().env("BAKU_TEST_VARIANT", "new").output().unwrap());
    let slots = rt.wait_for_slots(2);
    let changed_env = slots.into_iter().find(|p| p != &first).unwrap();
    fs::OpenOptions::new().read(true).open(&binary).unwrap()
        .set_times(FileTimes::new().set_modified(UNIX_EPOCH + Duration::from_secs(1))).unwrap();
    value(cmd().output().unwrap());
    wait_until(|| {
        let slots = rt.sockets();
        slots.len() == 1 && slots[0] != first && slots[0] != changed_env
    });
}
