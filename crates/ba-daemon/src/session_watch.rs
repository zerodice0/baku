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
            let mask = WatchFlags::ONLYDIR | WatchFlags::CREATE | WatchFlags::DELETE
                | WatchFlags::MOVED_FROM | WatchFlags::MOVED_TO | WatchFlags::ATTRIB
                | WatchFlags::CLOSE_WRITE | WatchFlags::DELETE_SELF | WatchFlags::MOVE_SELF;
            let mut watching = false;
            for child in path.ancestors() {
                let (Some(parent), Some(name)) = (child.parent(), child.file_name()) else {
                    break;
                };
                match inotify::add_watch(&self.fd, parent, mask) {
                    Ok(wd) => {
                        watching = true;
                        self.names.push((wd, name.to_owned()));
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

#[cfg(not(target_os = "linux"))]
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
