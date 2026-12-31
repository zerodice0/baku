use std::{path::PathBuf, thread, time::Duration};

/// Poll only where native file notifications are unavailable or a bind needs retrying.
const RETRY: Duration = Duration::from_millis(200);

pub(crate) struct Watch {
    stop: Stop,
    thread: thread::JoinHandle<()>,
}

impl Watch {
    pub(crate) fn stop(self) {
        drop(self.stop);
        let _ = self.thread.join();
    }
}

#[cfg(target_os = "linux")]
mod platform {
    use super::*;
    use rustix::{
        event::{PollFd, PollFlags, Timespec, poll},
        fd::OwnedFd,
        fs::inotify::{self, CreateFlags, WatchFlags},
        io::Errno,
    };
    use std::{
        ffi::OsString, mem::MaybeUninit, os::unix::ffi::OsStrExt,
        os::unix::net::UnixStream, path::Path,
    };

    pub(super) type Stop = UnixStream;

    struct Files {
        fd: OwnedFd,
        names: Vec<(i32, OsString)>,
    }

    impl Files {
        fn new(paths: &[PathBuf]) -> rustix::io::Result<Self> {
            let fd = inotify::init(CreateFlags::CLOEXEC | CreateFlags::NONBLOCK)?;
            let mut out = Self { fd, names: Vec::new() };
            for path in paths {
                out.add(path)?;
                // A config file may be a symlink to a separately edited file.
                if let Ok(target) = path.canonicalize()
                    && target != *path
                {
                    out.add(&target)?;
                }
            }
            Ok(out)
        }

        fn add(&mut self, path: &Path) -> rustix::io::Result<()> {
            let path = std::path::absolute(path).map_err(|_| Errno::INVAL)?;
            let self_mask = WatchFlags::ONLYDIR | WatchFlags::MASK_ADD
                | WatchFlags::DELETE_SELF | WatchFlags::MOVE_SELF;
            let children = WatchFlags::CREATE | WatchFlags::DELETE | WatchFlags::MOVED_FROM
                | WatchFlags::MOVED_TO | WatchFlags::ATTRIB | WatchFlags::CLOSE_WRITE;
            let mut watching = false;
            for child in path.ancestors() {
                let (Some(parent), Some(name)) = (child.parent(), child.file_name()) else {
                    break;
                };
                // Only the closest existing directory needs child events. At
                // higher levels, watch the directory's own removal or rename
                // without waking for unrelated siblings (e.g. writes in /).
                let mask = if watching { self_mask } else { self_mask | children };
                match inotify::add_watch(&self.fd, parent, mask) {
                    Ok(wd) => {
                        if !watching {
                            self.names.push((wd, name.to_owned()));
                            watching = true;
                        }
                    }
                    // A missing directory can be created, and a directory above an
                    // existing watch can be moved with the watched inode still alive.
                    Err(Errno::NOENT) => continue,
                    Err(error) => return Err(error),
                }
            }
            if watching { Ok(()) } else { Err(Errno::INVAL) }
        }

        fn changed(&self) -> rustix::io::Result<bool> {
            let mut buffer = [MaybeUninit::uninit(); 4096];
            let mut reader = inotify::Reader::new(&self.fd, &mut buffer);
            loop {
                match reader.next() {
                    Ok(event) => {
                        if event.file_name().is_none_or(|name| {
                            self.names.iter().any(|(wd, child)| {
                                *wd == event.wd() && child.as_bytes() == name.to_bytes()
                            })
                        }) {
                            return Ok(true);
                        }
                    }
                    Err(Errno::INTR) => continue,
                    Err(Errno::AGAIN) => return Ok(false),
                    Err(error) => return Err(error),
                }
            }
        }
    }

    fn wait(stop: &UnixStream, files: Option<&Files>, retry: bool) -> rustix::io::Result<bool> {
        let timeout = (retry || files.is_none()).then_some(Timespec {
            tv_sec: 0,
            tv_nsec: RETRY.subsec_nanos().into(),
        });
        loop {
            let mut fds = [PollFd::new(stop, PollFlags::IN), PollFd::new(stop, PollFlags::IN)];
            let count = if let Some(files) = files {
                fds[1].set_fd(&files.fd);
                2
            } else {
                1
            };
            match poll(&mut fds[..count], timeout.as_ref()) {
                Ok(0) => return Ok(true),
                Ok(_) if !fds[0].revents().is_empty() => return Ok(false),
                Ok(_) => {
                    if let Some(files) = files && files.changed()? {
                        return Ok(true);
                    }
                }
                Err(Errno::INTR) => continue,
                Err(error) => return Err(error),
            }
        }
    }

    pub(super) fn spawn(
        paths: &[PathBuf],
        poll_always: bool,
        mut check: impl FnMut() -> bool + Send + 'static,
    ) -> std::io::Result<Watch> {
        let (stop, signal) = UnixStream::pair()?;
        let paths = paths.to_vec();
        let thread = thread::Builder::new().name("ba-daemon-watch".into()).spawn(move || {
            let mut native = !poll_always;
            loop {
                // Re-arm before checking, in case a watched directory or symlink moved.
                let files = native.then(|| Files::new(&paths).ok()).flatten();
                let retry = !check();
                match wait(&signal, files.as_ref(), retry) {
                    Ok(true) => continue,
                    Ok(false) => break,
                    Err(_) if native => native = false,
                    Err(_) => break,
                }
            }
        })?;
        Ok(Watch { stop, thread })
    }
}

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use rustix::{
        event::kqueue::{Event, EventFilter, EventFlags, VnodeEvents, kevent, kqueue},
        fd::OwnedFd,
        io::{Errno, FdFlags, fcntl_setfd},
    };
    use std::{
        collections::HashMap,
        fs::{File, Metadata, OpenOptions},
        io::{ErrorKind, Read},
        os::unix::{
            fs::{FileTypeExt, MetadataExt, OpenOptionsExt},
            io::AsRawFd,
            net::UnixStream,
        },
        path::Path,
        ptr,
    };

    pub(super) type Stop = UnixStream;

    // The kqueue must be dropped before the vnode descriptors it watches.
    struct Files {
        queue: OwnedFd,
        _watched: Vec<File>,
    }

    impl Files {
        fn new(paths: &[PathBuf], stop: &UnixStream) -> std::io::Result<Self> {
            let queue = kqueue()?;
            fcntl_setfd(&queue, FdFlags::CLOEXEC)?;
            let mut watched = Vec::new();
            let mut changes = vec![Event::new(
                EventFilter::Read(stop.as_raw_fd()),
                EventFlags::ADD,
                ptr::null_mut(),
            )];
            let mut nodes = HashMap::<PathBuf, (File, VnodeEvents)>::new();
            let self_flags = VnodeEvents::DELETE | VnodeEvents::RENAME | VnodeEvents::REVOKE;
            let write_flags = VnodeEvents::WRITE | VnodeEvents::EXTEND | VnodeEvents::ATTRIBUTES;
            for path in paths {
                let path = std::path::absolute(path)?;
                let target = path.canonicalize().ok().filter(|target| *target != path);
                for file in std::iter::once(path.as_path()).chain(target.as_deref()) {
                    // Watch the vnode for in-place config writes, and ancestors
                    // for replacements or re-creation of a missing path.
                    let mut nearest_parent = true;
                    for ancestor in file.ancestors() {
                        let flags = if nearest_parent || ancestor == file {
                            self_flags | write_flags
                        } else {
                            self_flags
                        };
                        if let Some((_, registered)) = nodes.get_mut(ancestor) {
                            *registered |= flags;
                        } else {
                            let fd = match OpenOptions::new().read(true)
                                .custom_flags(libc::O_EVTONLY).open(ancestor)
                            {
                                Ok(fd) => fd,
                                Err(e) if e.kind() == ErrorKind::NotFound => continue,
                                Err(_) if ancestor == file && file.metadata()
                                    .is_ok_and(|meta| meta.file_type().is_socket()) =>
                                {
                                    // Some filesystems refuse opens on socket vnodes.
                                    // Their parent still reports unlink and rename.
                                    continue;
                                }
                                Err(e) => return Err(e),
                            };
                            nodes.insert(ancestor.to_owned(), (fd, flags));
                        }
                        if ancestor != file {
                            nearest_parent = false;
                        }
                    }
                }
            }
            for (fd, flags) in nodes.into_values() {
                changes.push(Event::new(
                    EventFilter::Vnode { vnode: fd.as_raw_fd(), flags },
                    EventFlags::ADD | EventFlags::CLEAR,
                    ptr::null_mut(),
                ));
                watched.push(fd);
            }
            let mut no_events: [Event; 0] = [];
            // SAFETY: both the owned vnodes and the borrowed stop socket outlive the queue.
            unsafe { kevent(&queue, &changes, &mut no_events, Some(Duration::ZERO)) }?;
            Ok(Self { queue, _watched: watched })
        }

        fn wait(&self, stop: &UnixStream, retry: bool) -> rustix::io::Result<bool> {
            let mut event = [Event::new(
                EventFilter::Read(stop.as_raw_fd()), EventFlags::empty(), ptr::null_mut(),
            )];
            loop {
                // SAFETY: the registered descriptors are still open.
                match unsafe { kevent(&self.queue, &[], &mut event, retry.then_some(RETRY)) } {
                    Ok(0) => return Ok(true),
                    Ok(_) if event[0].flags().contains(EventFlags::ERROR) => return Err(Errno::IO),
                    Ok(_) => return Ok(!matches!(event[0].filter(), EventFilter::Read(_))),
                    Err(Errno::INTR) => continue,
                    Err(e) => return Err(e),
                }
            }
        }
    }

    fn stamp(path: &Path) -> [Option<(u64, u64, i64, i64, i64, i64)>; 2] {
        fn id(meta: Metadata) -> (u64, u64, i64, i64, i64, i64) {
            (meta.dev(), meta.ino(), meta.mtime(), meta.mtime_nsec(), meta.ctime(), meta.ctime_nsec())
        }
        let link = path.symlink_metadata().ok();
        let target = if link.as_ref().is_some_and(|meta| meta.is_symlink()) {
            path.metadata().ok().map(id)
        } else {
            None
        };
        [link.map(id), target]
    }

    pub(super) fn spawn(
        paths: &[PathBuf],
        poll_always: bool,
        mut check: impl FnMut() -> bool + Send + 'static,
    ) -> std::io::Result<Watch> {
        let (stop, mut signal) = UnixStream::pair()?;
        signal.set_read_timeout(Some(RETRY))?;
        let paths = paths.to_vec();
        let thread = thread::Builder::new().name("ba-daemon-watch".into()).spawn(move || {
            let mut previous = Vec::new();
            let mut retry = false;
            loop {
                let files = (!poll_always).then(|| Files::new(&paths, &signal).ok()).flatten();
                let current: Vec<_> = paths.iter().map(|p| stamp(p)).collect();
                if retry || files.is_none() || current != previous {
                    retry = !check();
                    previous = current;
                }
                if let Some(files) = files {
                    match files.wait(&signal, retry) {
                        Ok(true) => continue,
                        Ok(false) => break,
                        Err(_) => {}
                    }
                }
                match signal.read(&mut [0]) {
                    Err(e) if matches!(e.kind(), ErrorKind::WouldBlock | ErrorKind::TimedOut
                        | ErrorKind::Interrupted) => {}
                    _ => break,
                }
                retry = true;
            }
        })?;
        Ok(Watch { stop, thread })
    }
}

#[cfg(not(any(target_os = "linux", target_os = "macos")))]
mod platform {
    use super::*;
    use std::sync::mpsc;

    pub(super) type Stop = mpsc::Sender<()>;

    pub(super) fn spawn(
        _paths: &[PathBuf],
        _poll_always: bool,
        mut check: impl FnMut() -> bool + Send + 'static,
    ) -> std::io::Result<Watch> {
        let (stop, signal) = mpsc::channel();
        let thread = thread::Builder::new().name("ba-daemon-watch".into()).spawn(move || {
            while let Err(mpsc::RecvTimeoutError::Timeout) = signal.recv_timeout(RETRY) {
                check();
            }
        })?;
        Ok(Watch { stop, thread })
    }
}

use platform::Stop;

pub(crate) fn spawn(
    paths: &[PathBuf],
    poll_always: bool,
    check: impl FnMut() -> bool + Send + 'static,
) -> std::io::Result<Watch> {
    platform::spawn(paths, poll_always, check)
}
