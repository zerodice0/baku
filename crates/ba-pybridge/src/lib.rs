//! A private binary pipe to an opt-in external Python interpreter.
mod wire;
mod bulk;
#[cfg(all(target_os = "linux", any(target_arch = "x86_64", target_arch = "aarch64")))]
mod sandbox;

pub use wire::Value;
use std::io;
use std::path::{Path, PathBuf};
use std::process::{Child, Command, Stdio};
use std::sync::mpsc::{self, Receiver, RecvTimeoutError, SyncSender, TrySendError};
use std::thread::{self, JoinHandle};
use std::time::Duration;

pub struct Python {
    child: Child,
    outgoing: Option<SyncSender<Value>>,
    incoming: Option<Receiver<io::Result<Value>>>,
    threads: Vec<JoinHandle<()>>,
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
            .stdin(Stdio::piped()).stdout(Stdio::piped()).stderr(Stdio::null());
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
        let (send, write) = mpsc::sync_channel(2);
        let (read, recv) = mpsc::sync_channel(1);
        let write_error = read.clone();
        let frame_limit = std::sync::Arc::new(std::sync::atomic::AtomicU64::new(frame_limit));
        let read_limit = frame_limit.clone();
        let mut host = Self { child, outgoing: Some(send), incoming: Some(recv), threads: Vec::new(), interpreter: name.into(), imports, scratch, frame_limit };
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
        host.send(Value::map(MODULES.iter().map(|&(k, v)| (k, Value::from(v)))))?;
        Ok(host)
    }

    fn send(&mut self, message: Value) -> io::Result<()> {
        self.outgoing.as_ref().expect("open Python pipe").try_send(message).map_err(|error| match error {
            TrySendError::Disconnected(_) => io::Error::new(io::ErrorKind::BrokenPipe, "Python worker exited"),
            TrySendError::Full(_) => io::Error::other("Python worker did not consume its replies"),
        })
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
        self.send(request)?;
        loop {
            let Some(left) = remaining() else {
                return Err(io::Error::new(io::ErrorKind::TimedOut, "Python call exceeded the script deadline or was cancelled"));
            };
            let message = match self.incoming.as_ref().expect("open Python pipe").recv_timeout(left.min(Duration::from_millis(25))) {
                Ok(message) => message?,
                Err(RecvTimeoutError::Timeout) => continue,
                Err(RecvTimeoutError::Disconnected) => return Err(io::Error::new(io::ErrorKind::BrokenPipe, "Python worker exited")),
            };
            let Value::List(mut values) = message else { return Err(io::Error::other("unexpected Python bridge message")); };
            if values.len() != 2 { return Err(io::Error::other("unexpected Python bridge message")); }
            let data = values.pop().unwrap();
            match values[0].text() {
                Some("callback") => self.send(callback(data))?,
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
    }
}
