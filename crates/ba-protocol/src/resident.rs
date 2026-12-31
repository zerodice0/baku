//! Private local transport for the native CLI executor. The rights message is the
//! commit point: a failure before it is safe to retry; a lost reply after it is not.
use crate::{platform, read_frame, transport, write_frame};
use rustix::net::{
    RecvAncillaryBuffer, RecvAncillaryMessage, RecvFlags, ReturnFlags, SendAncillaryBuffer,
    SendAncillaryMessage, SendFlags, recvmsg, sendmsg,
};
use serde::{Deserialize, Serialize};
use std::{
    env,
    ffi::OsString,
    fs::{self, DirBuilder, File},
    hash::{DefaultHasher, Hash, Hasher},
    io::{self, IoSlice, IoSliceMut, Seek, Write},
    mem::MaybeUninit,
    os::{
        fd::{AsFd, AsRawFd, BorrowedFd, OwnedFd},
        unix::{
            ffi::{OsStrExt, OsStringExt},
            fs::{DirBuilderExt, MetadataExt, OpenOptionsExt},
            process::CommandExt,
        },
    },
    path::{Path, PathBuf},
    process::{Child, Command, Stdio},
    sync::OnceLock,
    time::{Duration, SystemTime},
};

pub const SERVE: &str = "__resident_serve";
pub const LOCAL: &str = "__resident_local";
pub const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(1);
const EPHEMERAL_SLOTS: u8 = 8;
/// Forwarding holds no document, so concurrent daemon calls rarely need more warm processes.
const FORWARD_SLOTS: u8 = 2;

static PROCESS: OnceLock<(&str, libc::mode_t, u64)> = OnceLock::new();

/// Called at ba startup, before spawning threads or stripping cloud credentials.
/// Other executables embedding MCP do not opt into the private CLI protocol.
pub fn init(build: &'static str) {
    PROCESS.get_or_init(|| {
        // SAFETY: startup is single-threaded. Restore the mask before creating files.
        let mask = unsafe {
            let mask = libc::umask(0o777);
            libc::umask(mask);
            mask
        };
        (build, mask, hash_env(is_cloud_key))
    });
}

fn is_cloud_key(name: &[u8]) -> bool {
    name.starts_with(b"BAKU_") && name.ends_with(b"_API_KEY")
        && (14..=96).contains(&name.len())
        && name.iter().all(|b| b.is_ascii_uppercase() || b.is_ascii_digit() || *b == b'_')
}

fn hash_env(include: impl Fn(&[u8]) -> bool) -> u64 {
    let mut entries: Vec<_> = env::vars_os()
        .filter(|(name, _)| include(name.as_bytes()))
        .collect();
    entries.sort_unstable();
    hash(&entries)
}

/// What ba, its GPU drivers and the renderer read. Agent harnesses change unrelated
/// variables on every tool call, so hashing the whole environment would never reuse one.
fn affects_execution(name: &[u8]) -> bool {
    const PREFIXES: [&[u8]; 24] = [
        b"BA_", b"BAKU_", b"BLENDER_", b"XDG_", b"LC_", b"LD_", b"DYLD_", b"CUDA_", b"NVIDIA_",
        b"__GL", b"__NV", b"VK_", b"MESA_", b"RADV_", b"AMD_", b"ROC", b"HSA_", b"HIP_",
        b"ZE_", b"SYCL_", b"MTL_", b"RAYON_", b"RUST_", b"MALLOC_",
    ];
    const NAMES: [&[u8]; 13] = [
        b"HOME", b"USER", b"PATH", b"SHELL", b"TMPDIR", b"TZ", b"LANG", b"OCIO", b"TERM",
        b"NO_COLOR", b"DISPLAY", b"WAYLAND_DISPLAY", b"DBUS_SESSION_BUS_ADDRESS",
    ];
    !is_cloud_key(name)
        && (PREFIXES.iter().any(|prefix| name.starts_with(prefix)) || NAMES.contains(&name))
}

fn hash(value: &impl Hash) -> u64 {
    let mut hasher = DefaultHasher::new();
    value.hash(&mut hasher);
    hasher.finish()
}

#[derive(Hash, PartialEq, Eq)]
struct FileStamp {
    path: PathBuf,
    len: u64,
    modified: SystemTime,
    device: u64,
    inode: u64,
}

impl FileStamp {
    fn read(path: PathBuf, meta: fs::Metadata) -> io::Result<Self> {
        Ok(Self {
            path,
            len: meta.len(),
            modified: meta.modified()?,
            device: meta.dev(),
            inode: meta.ino(),
        })
    }

    fn unchanged(&self) -> bool {
        self.path.metadata().is_ok_and(|meta| {
            meta.len() == self.len && meta.dev() == self.device && meta.ino() == self.inode
                && meta.modified().is_ok_and(|modified| modified == self.modified)
        })
    }
}

#[derive(Hash, PartialEq, Eq)]
pub struct ExecutableStamp {
    exe: FileStamp,
    library: Option<FileStamp>,
}

impl ExecutableStamp {
    pub fn read(exe: &Path) -> io::Result<Self> {
        Self::from_path(exe.canonicalize()?)
    }

    fn from_path(path: PathBuf) -> io::Result<Self> {
        let library = library_stamp(&path)?;
        let meta = path.metadata()?;
        Ok(Self { exe: FileStamp::read(path, meta)?, library })
    }

    pub fn unchanged(&self) -> bool {
        self.exe.unchanged() && library_stamp(&self.exe.path).is_ok_and(|stamp| stamp == self.library)
    }
}

pub const HOST_LIBRARY: &str = if cfg!(target_os = "macos") { "libba_ffi.dylib" } else { "libba_ffi.so" };

/// Match the CLI package's install layout, from most to least specific.
pub fn host_library_candidates(exe: &Path) -> impl Iterator<Item = PathBuf> + '_ {
    exe.parent().into_iter().flat_map(|dir| {
        ["../lib", "lib", ""].into_iter().map(move |subdir| dir.join(subdir).join(HOST_LIBRARY))
    })
}

fn library_stamp(exe: &Path) -> io::Result<Option<FileStamp>> {
    for path in host_library_candidates(exe) {
        match path.metadata() {
            Ok(meta) if meta.is_file() => return FileStamp::read(path, meta).map(Some),
            Ok(_) => (),
            Err(err) if matches!(err.kind(), io::ErrorKind::NotFound | io::ErrorKind::NotADirectory) => (),
            Err(err) => return Err(err),
        }
    }
    Ok(None)
}

/// Parts of the slot key that are fixed after an MCP process configures its environment.
pub struct SlotIdentity {
    executable: ExecutableStamp,
    env: u64,
}

impl SlotIdentity {
    fn read(exe: &Path) -> io::Result<Self> {
        Ok(Self::new(ExecutableStamp::read(exe)?))
    }

    fn new(executable: ExecutableStamp) -> Self {
        Self { executable, env: hash_env(affects_execution) }
    }

    pub fn unchanged(&self) -> bool {
        self.executable.unchanged()
    }
}

struct Selection<'a> {
    command: &'a str,
    runtime: Option<&'a str>,
    session: String,
    explicit: bool,
    /// The session's daemon runs the command; the resident only forwards it.
    daemon: bool,
}

impl Selection<'_> {
    /// Any warm process serves these: none of them keeps a document.
    fn ephemeral(&self) -> bool {
        self.daemon || self.command == "run" && !self.explicit
    }
}

/// Commands whose default route is one request to the session's daemon. The others run in the
/// CLI itself, compile Blood scripts, or stop the daemon.
fn forwards(command: &str, argv: &[String]) -> bool {
    match command {
        "script" => !argv.iter().any(|arg| arg == "--blood" || arg.ends_with(".blood")),
        "session.list" | "session.shutdown" | "program.run" | "diff.visual" => false,
        _ => command.contains('.') && !command.starts_with("macro.") && !command.starts_with("image."),
    }
}

fn farm_flag(command: &str, arg: &str) -> bool {
    let flag = arg.split_once('=').map_or(arg, |(name, _)| name);
    match flag {
        "--provider" | "--invite" | "--cloud-image" | "--cloud-only" | "--force-cloud"
        | "--cloud-region" | "--cloud-volume" => {
            matches!(command, "render.frame" | "render.sequence" | "run" | "script")
        }
        "--region" | "--volume-id" | "--volume-mount" | "--keep-warm" | "--max-usd" | "--dry-run"
        | "--count" | "--worker" | "--remote-run" | "--pull-scene" | "--ext-source"
        | "--bake-actors" => matches!(command, "run" | "script"),
        _ => false,
    }
}

// This is only a conservative transport filter, never CLI validation. Preserve
// the global parser's payload pairing and -- boundary without reading stdin.
fn select(argv: &[String]) -> Option<Selection<'_>> {
    if ["BA_DAEMON", "BA_LEGACY_BLENDER"].iter().any(|key| env::var(key).as_deref() == Ok("1"))
        || ["BAKU_SOCKET", "BAKU_TOKEN"].iter().any(|key| env::var_os(key).is_some_and(|s| !s.is_empty()))
    {
        return None;
    }
    select_args(argv)
}

fn select_args(argv: &[String]) -> Option<Selection<'_>> {
    let mut tokens = argv.iter().map(String::as_str);
    let (mut command, mut runtime, mut session) = (None, None, None);
    let mut subcommand = None;
    let mut has_args = false;
    let mut native = env::var("BA_NATIVE").as_deref() == Ok("1");
    while let Some(arg) = tokens.next() {
        if arg == "--" {
            if let Some(cmd) = command {
                has_args = true;
                if matches!(cmd, "render.frame" | "render.sequence")
                    && tokens.any(|arg| farm_flag(cmd, arg))
                {
                    return None;
                }
            } else {
                command = tokens.next();
                subcommand = tokens.next();
                has_args = subcommand.is_some();
                if let Some(cmd) = command
                    && subcommand
                        .into_iter()
                        .chain(tokens.by_ref())
                        .take_while(|arg| {
                            *arg != "--" || matches!(cmd, "render.frame" | "render.sequence")
                        })
                        .any(|arg| farm_flag(cmd, arg))
                {
                    return None;
                }
            }
            break;
        }
        let (flag, inline) = arg.split_once('=').map_or((arg, None), |(k, v)| (k, Some(v)));
        match flag {
            "--daemon" | "--legacy-blender" | "--socket" | "--token" | "--request-key"
            | "--help" | "-h" | "--version" | "-V" => return None,
            "--session" => session = Some(inline.or_else(|| tokens.next())?),
            "--runtime-dir" => runtime = Some(inline.or_else(|| tokens.next())?),
            "--disable-extension" => { inline.or_else(|| tokens.next())?; }
            "--native" | "--native-strict" => native = true,
            "--pretty" | "-p" | "--no-start" | "--no-default-extensions" => {}
            _ if command.is_none() && !arg.starts_with('-') => command = Some(arg),
            _ if command.is_none() => return None,
            _ => {
                if command.is_some_and(|cmd| farm_flag(cmd, flag)) {
                    return None;
                }
                has_args = true;
                subcommand.get_or_insert(arg);
                if inline.is_none() && matches!(flag, "--json" | "--params" | "--file" | "-f") {
                    tokens.next();
                }
            }
        }
    }
    let command = command?;
    let daemon = !native && command != "run";
    if command == "spatial.visual_diff" {
        return None;
    }
    if daemon {
        if !forwards(command, argv) {
            return None;
        }
    } else if !(matches!(command, "run" | "script" | "script.run" | "export.glb" | "session.save"
        | "session.open" | "session.reset" | "session.info" | "asset.import" | "asset.export"
        | "render.frame" | "render.sequence"
        | "render.contact_sheet" | "bake")
        || command == "status" && !has_args
        || command == "mesh" && subcommand.is_some_and(|s| matches!(s, "from_buffers" | "compare"
            | "evaluate" | "inspect" | "remesh" | "boolean" | "decimate"))
        || ["mesh.", "scene.", "spatial.", "camera.", "snapshot."].into_iter().any(|p| command.starts_with(p)))
    {
        return None;
    }
    let session = session.map(str::to_owned)
        .or_else(|| env::var("BAKU_SESSION").ok().filter(|s| !s.is_empty()));
    let explicit = session.is_some();
    let session = session.unwrap_or_else(|| "default".to_owned());
    if !valid_name(&session) || runtime == Some("") {
        return None;
    }
    Some(Selection { command, runtime, session, explicit, daemon })
}

fn valid_name(name: &str) -> bool {
    name.len() <= 64 && name.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || matches!(c, b'.' | b'-' | b'_'))
}

fn session_prefix(name: &str) -> String {
    format!("s{:08x}-", hash(&name) as u32)
}

fn exec_dir(root: &Path) -> PathBuf {
    root.join("exec")
}

fn close_marker(dir: &Path, name: Option<&str>) -> PathBuf {
    match name {
        Some(name) => dir.join(format!("{:016x}.closed", hash(&name))),
        None => dir.join("all.closed"),
    }
}

fn generation_in(dir: &Path, name: &str) -> u64 {
    let stamp = |name| {
        let meta = close_marker(dir, name).metadata().ok()?;
        Some((meta.dev(), meta.ino(), meta.modified().ok()?))
    };
    hash(&(stamp(None), stamp(Some(name))))
}

pub fn generation(socket: &Path, name: &str) -> u64 {
    if name.is_empty() {
        0
    } else {
        socket.parent().map_or(0, |dir| generation_in(dir, name))
    }
}

pub fn private_dir(path: &Path) -> io::Result<()> {
    let meta = path.symlink_metadata()?;
    // SAFETY: geteuid() has no preconditions.
    if meta.is_dir() && meta.mode() & 0o777 == 0o700 && meta.uid() == unsafe { libc::geteuid() } {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

fn ensure_dir(dir: &Path) -> io::Result<()> {
    match private_dir(dir) {
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            DirBuilder::new().mode(0o700).recursive(true).create(dir)?;
            private_dir(dir)
        }
        result => result,
    }
}

pub fn claim(path: &Path) -> io::Result<File> {
    let file = File::options().read(true).write(true).create(true).truncate(false)
        .mode(0o600).custom_flags(libc::O_NOFOLLOW).open(path)?;
    file.try_lock().map_err(|e| match e {
        fs::TryLockError::WouldBlock => io::ErrorKind::WouldBlock.into(),
        fs::TryLockError::Error(e) => e,
    })?;
    Ok(file)
}

pub struct Slot {
    socket: PathBuf,
    name: Option<String>,
    generation: u64,
    _claim: File,
}

impl Slot {
    pub fn acquire(exe: &Path, argv: &[String], cwd: &Path) -> Option<Self> {
        let selection = select(argv)?;
        PROCESS.get()?;
        Self::for_selection(selection, cwd, &SlotIdentity::read(exe).ok()?)
    }

    fn acquire_current(
        argv: &[String], build: &'static str, require_host: bool,
    ) -> Option<(Self, PathBuf, PathBuf)> {
        let selection = select(argv)?;
        init(build);
        let exe = env::current_exe().ok()?;
        let cwd = env::current_dir().ok()?;
        // Linux's /proc/self/exe already supplies the resolved executable path.
        #[cfg(target_os = "linux")]
        let stamp = ExecutableStamp::from_path(exe.clone()).ok()?;
        #[cfg(not(target_os = "linux"))]
        let stamp = ExecutableStamp::read(&exe).ok()?;
        if require_host && stamp.library.is_none() {
            return None;
        }
        let identity = SlotIdentity::new(stamp);
        Some((Self::for_selection(selection, &cwd, &identity)?, exe, cwd))
    }

    pub fn acquire_cached(
        exe: &Path, argv: &[String], cwd: &Path, cache: &OnceLock<Option<SlotIdentity>>,
    ) -> Option<Self> {
        let selection = select(argv)?;
        PROCESS.get()?;
        let identity = cache.get_or_init(|| SlotIdentity::read(exe).ok()).as_ref()?;
        if !identity.unchanged() {
            return None;
        }
        Self::for_selection(selection, cwd, identity)
    }

    fn for_selection(selection: Selection<'_>, cwd: &Path, identity: &SlotIdentity) -> Option<Self> {
        let (build, umask, secrets) = *PROCESS.get()?;
        let ephemeral = selection.ephemeral();
        let Selection { runtime, session, daemon, .. } = selection;
        let root = runtime.map(|p| cwd.join(platform::expand_home(p))).unwrap_or_else(|| {
            [platform::ENV_RUNTIME_DIR, platform::ENV_STATE_DIR].into_iter().enumerate()
                .find_map(|(i, key)| env::var_os(key).filter(|s| !s.is_empty()).map(|dir| {
                    let path = cwd.join(dir);
                    if i == 0 { path } else { path.join("runtime") }
                }))
                .unwrap_or_else(platform::runtime_dir)
        });
        if daemon {
            if !daemon_serves(&root, &session, build) {
                return None;
            }
        } else if !ephemeral && daemon_owned(&root, &session) {
            return None;
        }
        let dir = exec_dir(&root);
        if dir.to_str()?.len() + 1 + (if ephemeral { 3 } else { 10 }) + 16 + 2
            > transport::MAX_ENDPOINT_PATH_BYTES
        {
            return None;
        }
        ensure_dir(&dir).ok()?;
        let generation = if ephemeral { 0 } else { generation_in(&dir, &session) };
        let named = (!ephemeral).then_some(session.as_str());
        let key = hash(&(&identity.executable, build, umask, secrets, identity.env, generation, named));
        let prefix = named.map(session_prefix).unwrap_or_default();
        for index in 0..if daemon { FORWARD_SLOTS } else if ephemeral { EPHEMERAL_SLOTS } else { 1 } {
            let name = if ephemeral { format!("e{index}-{key:016x}") } else { format!("{prefix}{key:016x}") };
            if let Ok(guard) = claim(&dir.join(format!("{name}.use"))) {
                return Some(Self {
                    socket: dir.join(format!("{name}.s")),
                    name: (!ephemeral).then_some(session),
                    generation,
                    _claim: guard,
                });
            }
        }
        None
    }

    pub fn connect(&self) -> io::Result<Client> {
        let stream = transport::connect(&self.socket)?;
        check_peer(&stream)?;
        stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT))?;
        Ok(Client(stream))
    }

    pub fn start(&self, exe: &Path) -> io::Result<Child> {
        let mut child = Command::new(exe);
        child.arg(SERVE).arg(&self.socket).arg(self.name.as_deref().unwrap_or_default())
            .arg(self.generation.to_string())
            .stdin(Stdio::null()).stdout(Stdio::null()).stderr(Stdio::null());
        // Blood can start the resident before the host has captured cloud keys. Only
        // the local CLI (which handles cloud reroutes) should keep those credentials.
        for (name, _) in env::vars_os().filter(|(name, _)| is_cloud_key(name.as_bytes())) {
            child.env_remove(name);
        }
        // SAFETY: the closure only calls async-signal-safe syscalls, and marks
        // inherited fds CLOEXEC without closing the standard library's exec-error pipe.
        unsafe {
            let max_fd = libc::sysconf(libc::_SC_OPEN_MAX);
            child.pre_exec(move || {
                if libc::setsid() == -1 {
                    return Err(io::Error::last_os_error());
                }
                #[cfg(target_os = "linux")]
                if libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 1u32 << 2) == 0 {
                    return Ok(());
                }
                for fd in 3..max_fd as libc::c_int {
                    libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC);
                }
                Ok(())
            });
        }
        child.spawn()
    }
}

/// A daemon of this build has recorded that it serves the session. The resident checks that it
/// is alive; any other session starts or resumes from the caller's own process.
fn daemon_serves(root: &Path, session: &str, build: &str) -> bool {
    fs::read(root.join("sessions").join(format!("{session}.json"))).ok()
        .and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|record| record["build"] == build)
}

fn daemon_owned(root: &Path, session: &str) -> bool {
    if root.join("sessions").join(format!("{session}.json")).is_file() {
        return true;
    }
    let record = root.join("native").join(format!("session-{session}/session.json"));
    fs::read(record).ok().and_then(|bytes| serde_json::from_slice::<serde_json::Value>(&bytes).ok())
        .is_some_and(|state| state["owner"] == "ba-daemon")
}

pub fn close(root: &Path, name: Option<&str>) {
    let dir = exec_dir(root);
    if private_dir(&dir).is_err() {
        return;
    }
    // Fence children still prewarming (and therefore not yet in the socket
    // listing) before asking already bound residents to close.
    let fenced = tempfile::NamedTempFile::new_in(&dir)
        .is_ok_and(|marker| marker.persist(close_marker(&dir, name)).is_ok());
    let prefix = name.map(session_prefix).unwrap_or_else(|| "s".to_owned());
    let Ok(entries) = fs::read_dir(dir) else { return };
    for entry in entries.flatten() {
        let file = entry.file_name();
        if !file.as_bytes().starts_with(prefix.as_bytes()) || !file.as_bytes().ends_with(b".s") {
            continue;
        }
        if let Ok(mut stream) = transport::connect(&entry.path())
            && check_peer(&stream).is_ok()
        {
            let _ = stream.set_write_timeout(Some(HANDSHAKE_TIMEOUT));
            let _ = stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT));
            let close = Request::Close { name: name.map(str::to_owned), fenced };
            if write_frame(&mut stream, &close).is_ok() {
                let _ = read_frame::<_, Reply>(&mut stream);
            }
        }
    }
}

#[derive(Serialize, Deserialize)]
pub enum Request {
    Run { argv: Vec<String>, cwd: Vec<u8>, pid: u32, replay: bool },
    Close { name: Option<String>, fenced: bool },
}

impl Request {
    pub fn check_slot(argv: &[String], name: Option<&str>) -> bool {
        select(argv).is_some_and(|s| {
            if s.ephemeral() { name.is_none() } else { name == Some(&s.session) }
        })
    }

    pub fn cwd(bytes: Vec<u8>) -> PathBuf {
        OsString::from_vec(bytes).into()
    }
}

#[derive(Serialize, Deserialize)]
pub enum Reply {
    Exit(i32),
    Refused,
    Reroute { replay: bool },
    Closed,
}

pub struct Client(transport::Stream);

impl Client {
    /// None means no request was executed. An error means its outcome is unknown.
    pub fn call(
        &self, argv: &[String], cwd: &Path, fds: [BorrowedFd<'_>; 3], replay: Option<BorrowedFd<'_>>,
    ) -> io::Result<Option<Reply>> {
        #[derive(Serialize)]
        enum BorrowedRequest<'a> {
            Run { argv: &'a [String], cwd: &'a [u8], pid: u32, replay: bool },
        }
        let request = BorrowedRequest::Run {
            argv, cwd: cwd.as_os_str().as_bytes(), pid: std::process::id(), replay: replay.is_some(),
        };
        let mut stream = &self.0;
        if write_frame(&mut stream, &request).is_err() {
            return Ok(None);
        }
        let sent = match replay {
            Some(replay) => send_fds(&self.0, &[fds[0], fds[1], fds[2], replay]),
            None => send_fds(&self.0, &fds),
        };
        if sent.is_err() {
            return Ok(None);
        }
        match read_frame(&mut stream)? {
            Some(Reply::Refused) => Ok(None),
            Some(reply) => Ok(Some(reply)),
            None => Err(io::ErrorKind::UnexpectedEof.into()),
        }
    }
}

/// Run a one-shot CLI request over the private transport, or fall through to
/// local execution. Both the Rust CLI and the standalone Blood launcher use it.
pub fn run_client(argv: &[String], build: &'static str, require_host: bool) -> Option<i32> {
    let (slot, exe, cwd) = Slot::acquire_current(argv, build, require_host)?;
    let client = match slot.connect() {
        Ok(client) => client,
        Err(error) => {
            if matches!(error.kind(), io::ErrorKind::NotFound | io::ErrorKind::ConnectionRefused) {
                let _ = slot.start(&exe);
            }
            return None;
        }
    };
    let mut replay = if argv.iter().any(|s| s == "-" || s.ends_with("=-")) {
        Some(capture_file().ok()?)
    } else {
        None
    };
    let (input, output, error) = (io::stdin(), io::stdout(), io::stderr());
    match client.call(
        argv, &cwd, [input.as_fd(), output.as_fd(), error.as_fd()], replay.as_ref().map(AsFd::as_fd),
    ) {
        Ok(Some(Reply::Exit(code))) => Some(code),
        Ok(None | Some(Reply::Reroute { replay: false })) => None,
        Ok(Some(Reply::Reroute { replay: true })) => {
            let restored = replay.as_mut().ok_or(io::ErrorKind::InvalidData.into()).and_then(|file| {
                file.rewind()?;
                replace_fd(file.as_raw_fd(), 0)
            });
            match restored {
                Ok(()) => None,
                Err(err) => Some(report_error("CONNECTION_ERROR", format!("cannot replay ba command stdin: {err}"), true)),
            }
        }
        Ok(Some(_)) => Some(report_error("OUTCOME_UNKNOWN", "invalid resident reply; command outcome is unknown", false)),
        Err(err) => Some(report_error("OUTCOME_UNKNOWN", format!("resident disconnected; command outcome is unknown: {err}"), false)),
    }
}

fn report_error(code: &str, message: impl AsRef<str>, retryable: bool) -> i32 {
    let value = serde_json::json!({"ok": false, "error": {
        "code": code, "message": message.as_ref(), "retryable": retryable,
    }});
    let mut out = io::stderr().lock();
    if serde_json::to_writer(&mut out, &value).is_ok() {
        let _ = out.write_all(b"\n");
    }
    let _ = out.flush();
    crate::error::EXIT_FAILURE
}

pub fn replace_fd(from: i32, to: i32) -> io::Result<()> {
    loop {
        // SAFETY: callers pass only descriptors valid for dup2.
        if unsafe { libc::dup2(from, to) } >= 0 {
            return Ok(());
        }
        let err = io::Error::last_os_error();
        if err.kind() != io::ErrorKind::Interrupted {
            return Err(err);
        }
    }
}

// serde's byte-array format is the same for &[u8] and Vec<u8>.
fn send_fds(stream: &transport::Stream, fds: &[BorrowedFd<'_>]) -> io::Result<()> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = SendAncillaryBuffer::new(&mut space);
    if !control.push(SendAncillaryMessage::ScmRights(fds))
        || rustix::io::retry_on_intr(|| sendmsg(stream, &[IoSlice::new(b"R")], &mut control, SendFlags::empty()))? != 1
    {
        return Err(io::ErrorKind::WriteZero.into());
    }
    Ok(())
}

pub fn recv_fds(stream: &transport::Stream, count: usize) -> io::Result<Vec<OwnedFd>> {
    let mut space = [MaybeUninit::uninit(); rustix::cmsg_space!(ScmRights(4))];
    let mut control = RecvAncillaryBuffer::new(&mut space);
    let mut marker = [0];
    #[cfg(target_os = "linux")]
    let flags = RecvFlags::CMSG_CLOEXEC;
    #[cfg(not(target_os = "linux"))]
    let flags = RecvFlags::empty();
    let msg = rustix::io::retry_on_intr(|| {
        recvmsg(stream, &mut [IoSliceMut::new(&mut marker)], &mut control, flags)
    })?;
    let invalid = || io::Error::from(io::ErrorKind::InvalidData);
    if msg.bytes != 1 || marker != *b"R" || msg.flags.contains(ReturnFlags::CTRUNC) {
        return Err(invalid());
    }
    let mut messages = control.drain();
    let Some(RecvAncillaryMessage::ScmRights(fds)) = messages.next() else { return Err(invalid()) };
    let fds: Vec<_> = fds.collect();
    if messages.next().is_some() || fds.len() != count {
        return Err(invalid());
    }
    #[cfg(not(target_os = "linux"))]
    for fd in &fds {
        rustix::io::fcntl_setfd(fd, rustix::io::FdFlags::CLOEXEC)?;
    }
    Ok(fds)
}

pub fn check_peer(stream: &transport::Stream) -> io::Result<()> {
    #[cfg(target_os = "linux")]
    let uid = rustix::net::sockopt::socket_peercred(stream)?.uid.as_raw();
    #[cfg(not(target_os = "linux"))]
    let uid = {
        use std::os::fd::AsRawFd;
        let (mut uid, mut gid) = (0, 0);
        // SAFETY: both output parameters point to initialized local storage.
        if unsafe { libc::getpeereid(stream.as_raw_fd(), &mut uid, &mut gid) } != 0 {
            return Err(io::Error::last_os_error());
        }
        uid
    };
    // SAFETY: geteuid() has no preconditions.
    if uid == unsafe { libc::geteuid() } {
        Ok(())
    } else {
        Err(io::ErrorKind::PermissionDenied.into())
    }
}

pub fn capture_file() -> io::Result<File> {
    #[cfg(target_os = "linux")]
    if let Ok(fd) = rustix::fs::memfd_create("baku-exec", rustix::fs::MemfdFlags::CLOEXEC) {
        return Ok(File::from(fd));
    }
    tempfile::tempfile()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn engine_replacement_invalidates_executable_stamp() -> io::Result<()> {
        let root = tempfile::tempdir()?;
        let bin = root.path().join("bin");
        let lib = root.path().join("lib");
        fs::create_dir(&bin)?;
        fs::create_dir(&lib)?;
        let exe = bin.join("ba");
        fs::write(&exe, b"launcher")?;
        let bundled = lib.join(HOST_LIBRARY);
        let sibling = bin.join(HOST_LIBRARY);
        fs::write(&sibling, b"fallback")?;
        let first = ExecutableStamp::read(&exe)?;
        assert!(first.unchanged());

        fs::write(&bundled, b"engine")?;
        assert!(!first.unchanged());
        let second = ExecutableStamp::read(&exe)?;
        assert!(second.unchanged());

        let replacement = lib.join("new-engine");
        fs::write(&replacement, b"engine")?;
        fs::rename(&replacement, &bundled)?;
        assert!(!second.unchanged());
        assert!(ExecutableStamp::read(&exe)?.unchanged());
        Ok(())
    }

    #[test]
    fn parity_session_asset_export_uses_named_resident() {
        let argv = ["--native", "--session", "shape", "asset.export", "--path", "result.glb"].map(str::to_owned);
        let selection = select_args(&argv).expect("asset export supports the resident");
        assert_eq!(selection.command, "asset.export");
        assert_eq!(selection.session, "shape");
        assert!(selection.explicit);
        let daemon = ["--daemon", "--session", "shape", "asset.export"].map(str::to_owned);
        assert!(select_args(&daemon).is_none());
    }

    #[test]
    fn farm_commands_bypass_the_resident() {
        for (cmd, local_args, flag) in [
            ("render.frame", &["--path=frame.png"][..], "--provider=studio"),
            ("render.sequence", &["--out_dir=frames"][..], "--cloud-image=image"),
            ("run", &["scene.blood"][..], "--remote-run"),
            ("script", &["scene.blood"][..], "--worker=linux"),
        ] {
            let mut argv: Vec<_> = ["--native", cmd]
                .into_iter()
                .chain(local_args.iter().copied())
                .map(str::to_owned)
                .collect();
            assert!(select_args(&argv).is_some(), "{cmd} should use the resident locally");
            argv.push(flag.to_owned());
            assert!(select_args(&argv).is_none(), "{cmd} {flag} must use the farm CLI");
        }

        let argv = ["run", "scene.blood", "--", "--worker=linux"].map(str::to_owned);
        assert!(select_args(&argv).is_some());
    }
}

