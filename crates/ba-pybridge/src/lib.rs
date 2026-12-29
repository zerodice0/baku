//! A private binary pipe to an opt-in external Python interpreter.
mod wire;
mod bulk;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod sandbox;

pub use wire::Value;
use std::collections::VecDeque;
use std::io::{self, Read};
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

const PIPE_POLL: Duration = Duration::from_millis(25);
const STDERR_TAIL_BYTES: usize = 16 * 1024;

pub struct Python {
    child: Child,
    outgoing: Option<SyncSender<Value>>,
    incoming: Option<Receiver<io::Result<Value>>>,
    threads: Vec<JoinHandle<()>>,
    stderr: Option<JoinHandle<VecDeque<u8>>>,
    scratch: tempfile::TempDir,
    frame_limit: std::sync::Arc<std::sync::atomic::AtomicU64>,
    pub interpreter: String,
    pub imports: Vec<PathBuf>,
}

const MODULES: &[(&str, &str)] = &[
    ("bpy", include_str!("../py/bpy.py")),
    ("bmesh", include_str!("../py/bmesh.py")),
    ("mathutils", include_str!("../py/mathutils.py")),
    ("_ba_worker", include_str!("../py/worker.py")),
    ("_ba_compat", include_str!("../py/compat.py")),
    ("_ba_gpu", include_str!("../py/gpu_compat.py")),
];

fn executable(name: &str) -> io::Result<PathBuf> {
    let raw = Path::new(name);
    if raw.is_absolute() && raw.is_file() { return Ok(raw.to_owned()); }
    if raw.components().count() == 1 && let Some(paths) = std::env::var_os("PATH") {
        for directory in std::env::split_paths(&paths).filter(|p| p.is_absolute()) {
            let candidate = directory.join(raw);
            if candidate.is_file() { return Ok(candidate); }
        }
    }
    Err(io::Error::new(io::ErrorKind::NotFound, format!("python_interpreter: executable {name:?} was not found")))
}

impl Python {
    pub fn start(name: &str, imports: Vec<PathBuf>, session_scratch: &Path, frame_limit: u64) -> io::Result<Self> {
        if name.is_empty() { return Err(io::Error::other("Python is disabled; set python_interpreter")); }
        let path = executable(name)?;
        let scratch = tempfile::Builder::new().prefix("python-").tempdir_in(session_scratch)?;
        let mut command = Command::new(&path);
        command.args(["-I", "-S", "-B", "-u", "-c", include_str!("../py/bootstrap.py")])
            .arg(std::process::id().to_string())
            .env_clear().env("TMPDIR",scratch.path()).current_dir(scratch.path())
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::piped());
        #[allow(unused_variables)]
        let bulk:Option<bulk::Bulk>;
        #[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
        {
            bulk=Some(bulk::Bulk::new(frame_limit)?);
            let bulk=bulk.as_ref().unwrap();
            command.arg(bulk.fd().to_string()).arg(bulk.size.to_string());
            sandbox::install(&mut command, &path, &imports, scratch.path(), frame_limit,bulk.fd())?;
        }
        #[cfg(not(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64"))))]
        return Err(io::Error::new(io::ErrorKind::Unsupported, "no Python process sandbox is available on this platform"));
        #[allow(unreachable_code)]
        let mut child = command.spawn()?;
        let mut input = child.stdin.take().expect("piped Python stdin");
        let mut output = child.stdout.take().expect("piped Python stdout");
        let stderr = child.stderr.take().expect("piped Python stderr");
        let (send, write) = mpsc::sync_channel(2);
        let (read, recv) = mpsc::sync_channel(1);
        let write_error = read.clone();
        let frame_limit = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(frame_limit));
        let read_limit = frame_limit.clone();
        let mut host = Self { child, outgoing: Some(send), incoming: Some(recv), threads: Vec::new(), stderr: None, interpreter: name.into(), imports, scratch, frame_limit };
        host.stderr = Some(thread::Builder::new().name("python-pipe-stderr".into()).spawn(move || {
            capture_stderr(stderr)
        })?);
        let write_bulk=bulk.clone();
        host.threads.push(thread::Builder::new().name("python-pipe-write".into()).spawn(move || {
            while let Ok(message) = write.recv() {
                if let Err(error) = wire::write_frame(&mut input, &message,write_bulk.as_ref()) {
                    let _ = write_error.send(Err(error));
                    break;
                }
            }
        })?);
        host.threads.push(thread::Builder::new().name("python-pipe-read".into()).spawn(move || {
            loop {
                let result = wire::read_frame(&mut output, &read_limit,bulk.as_ref());
                let eof = result.is_err();
                if read.send(result).is_err() || eof { break; }
            }
        })?);
        host.send(Value::map(MODULES.iter().map(|&(k, v)| (k, Value::from(v)))))
            .map_err(|e| host.pipe_error(e, PIPE_POLL))?;
        Ok(host)
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        self.outgoing.as_ref().expect("open Python pipe").try_send(message).map_err(|error| match error {
            TrySendError::Disconnected(_) => io::Error::new(io::ErrorKind::BrokenPipe, "Python worker exited"),
            TrySendError::Full(_) => io::Error::other("Python worker did not consume its replies"),
        })
    }

    fn pipe_error(&mut self, error: io::Error, remaining: Duration) -> io::Error {
        // Closing the pipe may wake the reader just before the kernel posts the
        // child's exit status. Give it one poll interval, not an unbounded wait:
        // an interpreter can also close a protocol descriptor while still alive.
        let until = Instant::now() + remaining.min(PIPE_POLL);
        loop {
            match self.child.try_wait() {
                Ok(Some(status)) => {
                    let tail = self.stderr.take().and_then(|thread| thread.join().ok());
                    let mut message = format!("Python worker exited ({status}): {error}");
                    if let Some(mut tail) = tail {
                        let stderr = String::from_utf8_lossy(tail.make_contiguous());
                        if !stderr.trim_end().is_empty() {
                            message.push_str("\nPython worker stderr (tail):\n");
                            message.push_str(stderr.trim_end());
                        }
                    }
                    return io::Error::new(error.kind(), message);
                }
                Ok(None) if Instant::now() < until => thread::sleep(Duration::from_millis(1)),
                _ => return error,
            }
        }
    }

    pub fn scratch(&self) -> &Path { self.scratch.path() }

    pub fn run(
        &mut self,
        request: Value,
        frame_limit: u64,
        mut remaining: impl FnMut() -> Option<Duration>,
        mut callback: impl FnMut(Value) -> Value,
    ) -> io::Result<Value> {
        self.frame_limit.store(frame_limit,std::sync::atomic::Ordering::Relaxed);
        self.send(request).map_err(|e| self.pipe_error(e, remaining().unwrap_or_default()))?;
        loop {
            let Some(left) = remaining() else {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Python call exceeded the script deadline or was cancelled"));
            };
            let message = match self.incoming.as_ref().expect("open Python pipe").recv_timeout(left.min(PIPE_POLL)) {
                Ok(message) => message,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => Err(io::Error::new(io::ErrorKind::BrokenPipe, "Python bridge pipe disconnected")),
            }.map_err(|e| self.pipe_error(e, remaining().unwrap_or_default()))?;
            let Value::List(mut values) = message else { return Err(io::Error::other("unexpected Python bridge message")); };
            if values.len() != 2 { return Err(io::Error::other("unexpected Python bridge message")); }
            let data = values.pop().unwrap();
            match values[0].text() {
                Some("callback") => self.send(callback(data))
                    .map_err(|e| self.pipe_error(e, remaining().unwrap_or_default()))?,
                Some("done") => return Ok(data),
                Some("error") => return Err(io::Error::other(data.text().unwrap_or("Python exception"))),
                _ => return Err(io::Error::other("unexpected Python bridge message tag")),
            }
        }
    }
}

impl Drop for Python {
    fn drop(&mut self) {
        self.outgoing.take();
        self.incoming.take();
        let _ = self.child.kill();
        let _ = self.child.wait();
        for thread in self.threads.drain(..) { let _ = thread.join(); }
        if let Some(thread) = self.stderr.take() { let _ = thread.join(); }
    }
}

fn capture_stderr(mut stderr: impl Read) -> VecDeque<u8> {
    let mut tail = VecDeque::new();
    let mut buf = [0; 4096];
    loop {
        let count = match stderr.read(&mut buf) {
            Ok(0) => break,
            Ok(count) => count,
            Err(e) if e.kind() == io::ErrorKind::Interrupted => continue,
            Err(_) => break,
        };
        let excess = (tail.len() + count).saturating_sub(STDERR_TAIL_BYTES);
        tail.drain(..excess);
        tail.extend(&buf[..count]);
    }
    tail
}

#[cfg(all(test, target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
#[test]
#[ignore = "requires a local Python interpreter, Linux Landlock, and seccomp"]
fn worker_exit_preserves_stderr() -> io::Result<()> {
    let scratch = tempfile::tempdir()?;
    let limit = 128 * 1024 * 1024;
    let mut worker = Python::start("python3", Vec::new(), scratch.path(), limit)?;
    let request = Value::List(vec![
        Value::map([
            ("action", "exec".into()),
            ("filename", "<test>".into()),
            ("source", "import os\nos.write(2, b'worker diagnostic\\n')\nos._exit(23)".into()),
        ]),
        Value::Map(Default::default()),
        Value::Map(Default::default()),
        worker.scratch().to_string_lossy().as_ref().into(),
        Value::List(Vec::new()),
    ]);
    let until = Instant::now() + Duration::from_secs(15);
    let error = worker.run(request, limit, || until.checked_duration_since(Instant::now()), |_| {
        // The script does not use the Blender context; only binding initializes it.
        Value::List(vec!["ok".into(), Value::Null])
    }).unwrap_err().to_string();
    assert!(error.contains("exit status: 23"), "{error}");
    assert!(error.contains("worker diagnostic"), "{error}");
    Ok(())
}
