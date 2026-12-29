use std::{io, path::Path};

pub(crate) const REROUTE_EXIT: i32 = -1;

#[derive(Debug)]
pub(crate) struct Reroute;

impl std::fmt::Display for Reroute {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("this command must run in the CLI process")
    }
}

impl std::error::Error for Reroute {}

pub(crate) fn reroute() -> Result<(), Reroute> {
    if scratch().is_some() { Err(Reroute) } else { Ok(()) }
}

pub(crate) fn require_local() -> anyhow::Result<()> {
    Ok(reroute()?)
}

#[cfg(not(unix))]
pub(crate) fn scratch() -> Option<&'static Path> {
    None
}

#[cfg(not(unix))]
pub(crate) fn stdin() -> impl io::Read {
    io::stdin()
}

#[cfg(not(unix))]
pub(crate) fn reported_pid() -> u32 {
    std::process::id()
}

#[cfg(not(unix))]
pub(crate) fn after_reply(cleanup: impl FnOnce() + 'static) {
    cleanup();
}

pub(crate) struct CommandTemp(Option<tempfile::TempDir>);

impl CommandTemp {
    pub(crate) fn new(dir: tempfile::TempDir) -> Self {
        Self(Some(dir))
    }

    pub(crate) fn path(&self) -> &Path {
        self.0.as_ref().unwrap().path()
    }
}

impl Drop for CommandTemp {
    fn drop(&mut self) {
        let dir = self.0.take();
        after_reply(move || drop(dir));
    }
}

#[cfg(unix)]
pub(crate) use unix::{after_reply, client, reported_pid, scratch, serve, stdin};

#[cfg(unix)]
mod unix {
    use super::{Path, REROUTE_EXIT, io};
    use ba_protocol::{read_frame, resident as wire, transport, write_frame};
    use std::{
        cell::{Cell, RefCell},
        fs::{self, File},
        io::{Read, Seek, Write},
        os::{
            fd::{AsFd, AsRawFd},
            unix::fs::{FileTypeExt, MetadataExt},
        },
        panic::catch_unwind,
        path::PathBuf,
        sync::OnceLock,
        time::{Duration, Instant},
    };

    static SCRATCH: OnceLock<PathBuf> = OnceLock::new();
    thread_local! {
        static CLIENT: Cell<Option<u32>> = const { Cell::new(None) };
        static REPLAY: RefCell<Option<File>> = const { RefCell::new(None) };
        static CLEANUP: RefCell<Vec<Box<dyn FnOnce()>>> = const { RefCell::new(Vec::new()) };
    }

    pub(crate) fn after_reply(cleanup: impl FnOnce() + 'static) {
        if scratch().is_some() {
            CLEANUP.with_borrow_mut(|pending| pending.push(Box::new(cleanup)));
        } else {
            cleanup();
        }
    }

    pub(crate) fn scratch() -> Option<&'static Path> {
        SCRATCH.get().map(PathBuf::as_path)
    }

    pub(crate) fn reported_pid() -> u32 {
        CLIENT.with(Cell::get).unwrap_or_else(std::process::id)
    }

    pub(crate) fn stdin() -> impl Read {
        Input
    }

    struct Input;

    impl Read for Input {
        fn read(&mut self, buf: &mut [u8]) -> io::Result<usize> {
            if scratch().is_none() {
                return io::stdin().read(buf);
            }
            // A global StdinLock buffers input beyond the request's lifetime.
            // Read directly from the current fd and retain only bytes actually read.
            // SAFETY: fd 0 remains assigned to this request throughout dispatch.
            let n = unsafe { libc::read(0, buf.as_mut_ptr().cast(), buf.len()) };
            if n < 0 {
                return Err(io::Error::last_os_error());
            }
            let n = n as usize;
            if n != 0 {
                REPLAY.with_borrow_mut(|replay| {
                    if let Some(replay) = replay {
                        replay.write_all(&buf[..n])?;
                    }
                    Ok::<_, io::Error>(())
                })?;
            }
            Ok(n)
        }
    }

    pub(crate) fn client(argv: &[String]) -> Option<i32> {
        let (slot, exe, cwd) = wire::Slot::acquire_current(argv, crate::output::cli_build())?;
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
            Some(wire::capture_file().ok()?)
        } else {
            None
        };
        let (input, output, error) = (io::stdin(), io::stdout(), io::stderr());
        match client.call(
            argv, &cwd, [input.as_fd(), output.as_fd(), error.as_fd()], replay.as_ref().map(AsFd::as_fd),
        ) {
            Ok(Some(wire::Reply::Exit(code))) => Some(code),
            Ok(None | Some(wire::Reply::Reroute { replay: false })) => None,
            Ok(Some(wire::Reply::Reroute { replay: true })) => {
                let restored = replay.as_mut().ok_or(io::ErrorKind::InvalidData.into()).and_then(|file| {
                    file.rewind()?;
                    replace_fd(file.as_raw_fd(), 0)
                });
                match restored {
                    Ok(()) => None,
                    Err(err) => Some(report_error(crate::error::CliError::connection(
                        format!("cannot replay ba command stdin: {err}"),
                    ))),
                }
            }
            Ok(Some(_)) => Some(outcome_unknown("invalid resident reply; command outcome is unknown")),
            Err(err) => Some(outcome_unknown(format!("resident disconnected; command outcome is unknown: {err}"))),
        }
    }

    fn outcome_unknown(message: impl Into<String>) -> i32 {
        report_error(crate::error::CliError::new(ba_mcp::client::CODE_OUTCOME_UNKNOWN, message)
            .with_retryable(false))
    }

    fn report_error(err: crate::error::CliError) -> i32 {
        crate::output::print_error(&err, false);
        err.exit
    }

    fn replace_fd(from: i32, to: i32) -> io::Result<()> {
        loop {
            // SAFETY: callers pass only open descriptors owned by this request or /dev/null.
            if unsafe { libc::dup2(from, to) } >= 0 {
                return Ok(());
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    struct Endpoint {
        path: PathBuf,
        dev: u64,
        ino: u64,
    }

    impl Endpoint {
        fn present(&self) -> bool {
            self.path.symlink_metadata().is_ok_and(|m| m.dev() == self.dev && m.ino() == self.ino)
        }

        fn remove(&self) {
            if self.present() {
                let _ = transport::remove_endpoint(&self.path);
            }
        }
    }

    impl Drop for Endpoint {
        fn drop(&mut self) {
            self.remove();
        }
    }

    struct Scratch(PathBuf);

    impl Drop for Scratch {
        fn drop(&mut self) {
            crate::native::warm::stop(&self.0);
            let _ = fs::remove_dir_all(&self.0);
            if let Some(parent) = self.0.parent() {
                let _ = fs::remove_dir(parent);
            }
        }
    }

    pub(crate) fn serve(socket: &Path, name: &str, generation: u64) -> io::Result<()> {
        let parent = socket.parent().ok_or(io::ErrorKind::InvalidInput)?;
        wire::private_dir(parent)?;
        let _lock = wire::claim(&socket.with_extension("lock"))?;
        if wire::generation(socket, name) != generation {
            return Ok(());
        }
        match socket.symlink_metadata() {
            Ok(meta) if meta.file_type().is_socket() => transport::remove_endpoint(socket)?,
            Err(error) if error.kind() == io::ErrorKind::NotFound => {}
            Ok(_) => return Err(io::ErrorKind::AlreadyExists.into()),
            Err(error) => return Err(error),
        }
        let exe = std::env::current_exe()?;
        let stamp = wire::ExecutableStamp::read(&exe)?;
        std::env::set_current_dir("/")?;
        let scratch_parent = socket.with_extension("scratch");
        if scratch_parent.is_dir() {
            // The slot lock excludes a living predecessor. Its client may have
            // cancelled with _exit, leaving the renderer endpoint and scratch behind.
            for entry in fs::read_dir(&scratch_parent)?.flatten() {
                let path = entry.path();
                if entry.file_type().is_ok_and(|ty| ty.is_dir()) {
                    crate::native::warm::stop(&path);
                    let _ = fs::remove_dir_all(path);
                }
            }
        } else {
            fs::create_dir(&scratch_parent)?;
        }
        let scratch = Scratch(tempfile::tempdir_in(&scratch_parent)?.keep());
        SCRATCH.set(scratch.0.clone()).map_err(|_| io::ErrorKind::AlreadyExists)?;
        {
            let warmup = tempfile::tempdir_in(&scratch.0)?;
            let _ = ba_native_script::execute(warmup.path(), "script.run", &serde_json::json!({"code":"return 1"}));
        }
        if wire::generation(socket, name) != generation {
            return Ok(());
        }
        let listener = transport::bind(socket)?;
        let meta = socket.symlink_metadata()?;
        let endpoint = Endpoint { path: socket.to_owned(), dev: meta.dev(), ino: meta.ino() };
        listener.set_nonblocking(true)?;
        let null = File::options().read(true).write(true).open("/dev/null")?;
        let name = (!name.is_empty()).then_some(name);
        let interval = Duration::from_secs(1);
        let mut last = Instant::now();
        let mut checked = last;
        let mut checked_rss = last;
        // The one-shot command that started this process usually leaves a new document.
        let mut unloaded = name.zip(parent.parent())
            .map(|(name, root)| root.join("native").join(format!("session-{name}")));
        loop {
            if checked.elapsed() >= interval {
                if last.elapsed() >= Duration::from_secs(120) || !endpoint.present()
                    || !stamp.unchanged()
                    || wire::generation(socket, name.unwrap_or_default()) != generation
                {
                    break;
                }
                reap_children();
                checked = Instant::now();
            }
            let (mut stream, _) = match listener.accept() {
                Ok(pair) => pair,
                Err(error) if error.kind() == io::ErrorKind::WouldBlock => {
                    let mut wait = interval.saturating_sub(checked.elapsed());
                    if let Some(directory) = &unloaded {
                        if last.elapsed() >= Duration::from_secs(10)
                            || ba_native_script::preload(directory).unwrap_or(true)
                        {
                            unloaded = None;
                            continue;
                        }
                        wait = wait.min(Duration::from_millis(20));
                    }
                    readable(&listener, wait.as_millis().clamp(1, 1000) as i32)?;
                    continue;
                }
                Err(error) if matches!(
                    error.kind(), io::ErrorKind::Interrupted | io::ErrorKind::ConnectionAborted
                ) => continue,
                Err(error) => return Err(error),
            };
            let setup = || {
                wire::check_peer(&stream)?;
                stream.set_nonblocking(false)?;
                stream.set_read_timeout(Some(wire::HANDSHAKE_TIMEOUT))?;
                stream.set_write_timeout(Some(wire::HANDSHAKE_TIMEOUT))
            };
            if setup().is_err() {
                continue;
            }
            match read_frame::<_, wire::Request>(&mut stream) {
                Ok(Some(wire::Request::Close { name: selected, fenced })) if name.is_some()
                    && (selected.is_none() || selected.as_deref() == name)
                    && (!fenced || wire::generation(socket, name.unwrap_or_default()) != generation) =>
                {
                    endpoint.remove();
                    let _ = write_frame(&mut stream, &wire::Reply::Closed);
                    break;
                }
                Ok(Some(wire::Request::Run { argv, cwd, pid, replay })) => {
                    let Ok(mut fds) = wire::recv_fds(&stream, if replay { 4 } else { 3 }) else { continue };
                    if !endpoint.present() || wire::generation(socket, name.unwrap_or_default()) != generation
                        || !wire::Request::check_slot(&argv, name)
                        || std::env::set_current_dir(wire::Request::cwd(cwd)).is_err()
                    {
                        let _ = write_frame(&mut stream, &wire::Reply::Refused);
                        continue;
                    }
                    let replay = replay.then(|| File::from(fds.pop().unwrap()));
                    let (reply, mut exit) = execute(&endpoint, &stream, fds, replay, pid, &argv)?;
                    last = Instant::now();
                    unloaded = None;
                    if checked_rss.elapsed() >= interval {
                        checked_rss = last;
                        exit |= rss_over_limit();
                    }
                    if exit {
                        endpoint.remove();
                    }
                    let _ = write_frame(&mut stream, &reply);
                    // No next request can start until its predecessor's descriptors, cwd
                    // and private scratch are clean. The completed client need not wait.
                    reset_stdio(&null)?;
                    CLEANUP.with_borrow_mut(|pending| {
                        for cleanup in pending.drain(..) {
                            cleanup();
                        }
                    });
                    std::env::set_current_dir("/")?;
                    reap_children();
                    if exit {
                        break;
                    }
                }
                _ => { let _ = write_frame(&mut stream, &wire::Reply::Refused); }
            }
        }
        endpoint.remove();
        drop(scratch);
        reap_children();
        Ok(())
    }

    fn execute(
        endpoint: &Endpoint, stream: &transport::Stream,
        fds: Vec<std::os::fd::OwnedFd>, replay: Option<File>, pid: u32, argv: &[String],
    ) -> io::Result<(wire::Reply, bool)> {
        let (watch, done) = transport::pair()?;
        for (to, from) in fds.iter().enumerate() {
            replace_fd(from.as_raw_fd(), to as i32)?;
        }
        drop(fds);
        CLIENT.set(Some(pid));
        REPLAY.set(replay);
        let result = std::thread::scope(|scope| {
            scope.spawn(move || watch_client(endpoint, stream, watch));
            let result = catch_unwind(|| crate::host_bridge::dispatch(argv));
            let _ = io::stdout().flush();
            let _ = io::stderr().flush();
            drop(done);
            result
        });
        CLIENT.set(None);
        let replay = REPLAY.take().is_some_and(|mut f| f.stream_position().is_ok_and(|n| n > 0));
        let reply = match result {
            Ok(REROUTE_EXIT) => (wire::Reply::Reroute { replay }, false),
            Ok(code) => (wire::Reply::Exit(code), false),
            Err(_) => (wire::Reply::Exit(101), true),
        };
        Ok(reply)
    }

    fn reset_stdio(null: &File) -> io::Result<()> {
        for fd in 0..=2 {
            replace_fd(null.as_raw_fd(), fd)?;
        }
        Ok(())
    }

    fn watch_client(endpoint: &Endpoint, stream: &transport::Stream, done: transport::Stream) {
        let mut fds = [
            libc::pollfd { fd: done.as_raw_fd(), events: libc::POLLIN, revents: 0 },
            libc::pollfd { fd: stream.as_raw_fd(), events: libc::POLLIN, revents: 0 },
        ];
        if poll(&mut fds, -1).is_ok() && fds[0].revents == 0 && fds[1].revents != 0 {
            endpoint.remove();
            // SAFETY: the command is still running: use the same abrupt termination
            // semantics as killing a one-shot CLI, without running shared destructors.
            unsafe { libc::_exit(1) }
        }
    }

    fn readable(fd: &impl AsRawFd, timeout_ms: i32) -> io::Result<()> {
        let mut fds = [libc::pollfd { fd: fd.as_raw_fd(), events: libc::POLLIN, revents: 0 }];
        poll(&mut fds, timeout_ms).map(|_| ())
    }

    fn poll(fds: &mut [libc::pollfd], timeout_ms: i32) -> io::Result<i32> {
        loop {
            // SAFETY: poll gets a valid array and cannot retain its address.
            let n = unsafe { libc::poll(fds.as_mut_ptr(), fds.len() as libc::nfds_t, timeout_ms) };
            if n >= 0 {
                return Ok(n);
            }
            let err = io::Error::last_os_error();
            if err.kind() != io::ErrorKind::Interrupted {
                return Err(err);
            }
        }
    }

    fn reap_children() {
        // SAFETY: called between requests with no Rust-owned child awaiting a status.
        while unsafe { libc::waitpid(-1, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
    }

    #[cfg(any(target_os = "linux", target_os = "macos"))]
    fn rss_over_limit() -> bool {
        ba_supervisor::residency::memory::rss().is_some_and(|bytes| bytes > 2 << 30)
    }

    #[cfg(not(any(target_os = "linux", target_os = "macos")))]
    fn rss_over_limit() -> bool {
        false
    }
}
