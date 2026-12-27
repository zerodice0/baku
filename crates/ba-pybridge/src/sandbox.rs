use std::fs::{File, OpenOptions};
use std::io;
use std::os::fd::{AsRawFd, FromRawFd};
use std::os::unix::{fs::OpenOptionsExt, process::CommandExt};
use std::path::{Path, PathBuf};
use std::process::Command;

const EXECUTE: u64 = 1;
const READ: u64 = 1 << 2;
const LIST: u64 = 1 << 3;

pub(super) fn install(command: &mut Command, interpreter: &Path, imports: &[PathBuf], scratch: &Path, heap: u64,bulk_fd:i32) -> io::Result<()> {
    let rules = ruleset(interpreter, imports, scratch)?;
    let filter = filter();
    let mut address_space = libc::rlimit { rlim_cur: 0, rlim_max: 0 };
    if unsafe { libc::getrlimit(libc::RLIMIT_AS, &mut address_space) } != 0 {
        return Err(io::Error::last_os_error());
    }
    address_space.rlim_cur = address_space.rlim_cur.min(heap);
    address_space.rlim_max = address_space.rlim_cur;
    // The creating Rust thread need not live as long as a session. The other ends of the
    // private pipes close on parent death; the child also monitors the parent's process ID.
    unsafe {
        command.pre_exec(move || {
            if libc::setrlimit(libc::RLIMIT_AS, &address_space) != 0
                || libc::prctl(libc::PR_SET_NO_NEW_PRIVS, 1, 0, 0, 0) != 0
                || libc::syscall(libc::SYS_close_range, 3u32, u32::MAX, 4u32) < 0
                || libc::fcntl(bulk_fd,libc::F_SETFD,0)<0
                || libc::syscall(libc::SYS_landlock_restrict_self, rules.as_raw_fd(), 0) < 0
            {
                return Err(io::Error::last_os_error());
            }
            let program = libc::sock_fprog {
                len: filter.len() as u16,
                filter: filter.as_ptr().cast_mut(),
            };
            if libc::prctl(libc::PR_SET_SECCOMP, libc::SECCOMP_MODE_FILTER, &program) != 0 {
                return Err(io::Error::last_os_error());
            }
            Ok(())
        });
    }
    Ok(())
}

fn ruleset(interpreter: &Path, imports: &[PathBuf], scratch: &Path) -> io::Result<File> {
    let abi = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, std::ptr::null::<u8>(), 0, 1) };
    // ABI 3 also mediates truncate; a read-only rule must not silently grant truncation.
    if abi < 3 {
        return Err(io::Error::other("the Python sandbox requires Linux Landlock ABI 3 or newer"));
    }
    let handled = (1u64 << 15) - 1;
    let fd = unsafe { libc::syscall(libc::SYS_landlock_create_ruleset, &handled, size_of::<u64>(), 0) };
    if fd < 0 { return Err(io::Error::last_os_error()); }
    let rules = unsafe { File::from_raw_fd(fd as i32) };

    #[repr(C, packed)]
    struct PathRule { rights: u64, fd: i32 }
    let allow = |path: &Path, rights| -> io::Result<()> {
        let file = OpenOptions::new().read(true).custom_flags(libc::O_PATH | libc::O_CLOEXEC).open(path)?;
        let rule = PathRule { rights, fd: file.as_raw_fd() };
        if unsafe { libc::syscall(libc::SYS_landlock_add_rule, rules.as_raw_fd(), 1, &rule, 0) } < 0 {
            return Err(io::Error::last_os_error());
        }
        Ok(())
    };
    let executable = interpreter.canonicalize()?;
    allow(&executable, EXECUTE | READ)?;
    allow(scratch, handled & !(EXECUTE | (1 << 6) | (1 << 9) | (1 << 10) | (1 << 11)))?;
    let prefix = executable.parent().and_then(Path::parent);
    let requested = interpreter.parent().and_then(Path::parent).filter(|p|Some(*p)!=prefix);
    if let Some(path) = requested.map(|p|p.join("pyvenv.cfg")).filter(|p|p.is_file()) {
        allow(&path,READ)?;
    }
    let brew_root = executable.ancestors().find(|p| p.file_name().is_some_and(|name| name == "Cellar"))
        .and_then(Path::parent);
    if let Some(brew) = brew_root {
        allow(&brew.join("Cellar"),READ | LIST)?;
    }
    for lib in ["/lib", "/lib64", "/usr/lib", "/usr/lib64", "/usr/local/lib"].into_iter().map(PathBuf::from)
        .chain(prefix.into_iter().chain(requested).chain(brew_root).map(|p| p.join("lib")))
    {
        if !lib.is_dir() { continue; }
        allow(&lib, READ | LIST)?;
        for entry in std::fs::read_dir(&lib)? {
            let entry = entry?;
            let name = entry.file_name();
            if name.as_encoded_bytes().starts_with(b"ld-linux") || name.as_encoded_bytes().starts_with(b"ld-musl") {
                allow(&entry.path(), EXECUTE | READ)?;
            }
        }
    }
    for path in ["/etc/ld.so.cache", "/etc/localtime", "/dev/urandom", "/dev/null", "/proc/cpuinfo"] {
        let path = Path::new(path);
        if path.exists() { allow(path, READ)?; }
    }
    for path in imports {
        allow(path, READ | if path.is_dir() { LIST } else { 0 })?;
    }
    Ok(rules)
}

fn filter() -> Vec<libc::sock_filter> {
    const LOAD: u16 = 0x20;
    const EQ: u16 = 0x15;
    const GE: u16 = 0x35;
    const AND_SET: u16 = 0x45;
    const RET: u16 = 0x06;
    const KILL: u32 = 0x8000_0000;
    const ERRNO: u32 = 0x0005_0000;
    const ALLOW: u32 = 0x7fff_0000;
    #[cfg(target_arch = "x86_64")]
    const ARCH: u32 = 0xc000_003e;
    #[cfg(target_arch = "aarch64")]
    const ARCH: u32 = 0xc000_00b7;
    let insn = |code, jt, jf, k| libc::sock_filter { code, jt, jf, k };
    let deny = insn(RET, 0, 0, ERRNO | libc::EPERM as u32);
    let mut out = vec![
        insn(LOAD, 0, 0, 4), // seccomp_data.arch
        insn(EQ, 1, 0, ARCH),
        insn(RET, 0, 0, KILL),
        insn(LOAD, 0, 0, 0), // seccomp_data.nr
        insn(GE, 0, 1, 0x4000_0000),
        insn(RET, 0, 0, KILL),
        insn(EQ, 0, 1, libc::SYS_clone3 as u32),
        insn(RET, 0, 0, ERRNO | libc::ENOSYS as u32),
        insn(EQ, 0, 3, libc::SYS_clone as u32),
        insn(LOAD, 0, 0, 16), // clone flags (low word)
        insn(AND_SET, 1, 0, libc::CLONE_THREAD as u32),
        deny,
        insn(LOAD, 0, 0, 0),
    ];
    #[cfg(target_arch = "x86_64")]
    let fork = [libc::SYS_fork, libc::SYS_vfork];
    #[cfg(target_arch = "aarch64")]
    let fork = [];
    for nr in [libc::SYS_socket, libc::SYS_socketpair, libc::SYS_ptrace, libc::SYS_process_vm_readv,
        libc::SYS_process_vm_writev, libc::SYS_pidfd_getfd, libc::SYS_pidfd_send_signal,
        libc::SYS_kill, libc::SYS_tkill, libc::SYS_tgkill, libc::SYS_rt_sigqueueinfo,
        libc::SYS_rt_tgsigqueueinfo, libc::SYS_bpf, libc::SYS_perf_event_open,
        libc::SYS_io_uring_setup, libc::SYS_unshare, libc::SYS_setns,
        libc::SYS_keyctl, libc::SYS_add_key, libc::SYS_request_key]
        .into_iter().chain(fork)
    {
        out.extend([insn(EQ, 0, 1, nr as u32), deny]);
    }
    out.push(insn(RET, 0, 0, ALLOW));
    out
}
