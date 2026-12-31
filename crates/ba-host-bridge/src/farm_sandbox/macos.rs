//! Darwin worker containment is installed before exec, so the dynamic loader
//! and renderer both run under Seatbelt. Only the installed runtime, one
//! immutable input and one private output tree cross this boundary.
use super::{Device, MAX_OUTPUT_BYTES, MAX_SCENE_BYTES, Mode, Policy};
use anyhow::{Context, Result, ensure};
use std::{
    ffi::{CString, c_char},
    fs, io,
    os::unix::{
        ffi::OsStrExt,
        fs::{DirBuilderExt, MetadataExt, PermissionsExt},
        process::CommandExt,
    },
    path::{Path, PathBuf},
    process::{Command, Stdio},
};

const EXEC: &str = "/usr/bin/sandbox-exec";
const BASE: &str = include_str!("macos.sb");
const METAL: &str = include_str!("metal.sb");

// Metal passes scoped extensions to its compiler service. Without the
// GPUArchiver extension macOS 26 crashes creating an archive; without the
// output extension it silently discards serialized pipelines. No account
// cache read/write permission is granted to the renderer itself.
fn compiler_cache() -> Option<PathBuf> {
    let mut buf = [0u8; libc::PATH_MAX as usize];
    // SAFETY: confstr writes at most buf.len() bytes including its NUL.
    let len = unsafe {
        libc::confstr(
            libc::_CS_DARWIN_USER_CACHE_DIR,
            buf.as_mut_ptr().cast(),
            buf.len(),
        )
    };
    if len < 2 || len > buf.len() {
        return None;
    }
    let path = Path::new(std::ffi::OsStr::from_bytes(&buf[..len - 1]));
    let root = path.canonicalize().ok()?;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    if root.symlink_metadata().ok()?.uid() != uid {
        return None;
    }
    // The compiler cannot obtain a scoped extension for a missing directory.
    for name in ["com.apple.gpuarchiver", "com.apple.metalfe"] {
        let dir = root.join(name);
        if let Err(e) = fs::DirBuilder::new().mode(0o700).create(&dir)
            && e.kind() != io::ErrorKind::AlreadyExists
        {
            return None;
        }
        let m = dir.symlink_metadata().ok()?;
        if !m.is_dir() || m.uid() != uid || m.mode() & 0o022 != 0 {
            return None;
        }
    }
    Some(root)
}

pub(super) fn available(device: Device) -> bool {
    matches!(device, Device::Cpu | Device::Metal)
        && fs::symlink_metadata(EXEC)
            .is_ok_and(|m| m.is_file() && m.uid() == 0 && m.mode() & 0o022 == 0)
}

pub(super) fn execute(exe: &Path, flag: &str, lib: &Path, mode: Mode, policy: &Policy) -> Result<i32> {
    ensure!(mode == Mode::Render, "remote Blood requires verified Linux namespaces");
    let output = policy.output.canonicalize()?;
    let input = policy.input.canonicalize()?;
    let mut cmd = prepare(exe, lib, &input, &output, policy.device, true, &policy.ext_dirs, true)?;
    cmd.arg(flag)
        .env("BA_RENDER_INPUT", input)
        .env("BA_RENDER_OUTPUT", &output)
        .env("BA_RENDER_SCRATCH", output.join("render"))
        .stdin(Stdio::inherit())
        .stdout(Stdio::inherit())
        .stderr(Stdio::inherit());
    ensure!(flag == "--render-child", "invalid Seatbelt farm child mode");
    Err(cmd.exec()).context("executing the verified Seatbelt sandbox")
}

#[cfg(test)]
pub fn command(
    exe: &Path,
    lib: &Path,
    scene: &Path,
    output: &Path,
    device: Device,
    cache: bool,
) -> Result<Command> {
    command_with_ext_dirs(exe, lib, scene, output, device, cache, &[])
}

#[cfg(test)]
pub fn command_with_ext_dirs(
    exe: &Path,
    lib: &Path,
    scene: &Path,
    output: &Path,
    device: Device,
    cache: bool,
    ext_dirs: &[PathBuf],
) -> Result<Command> {
    ensure!(
        exe.file_name().is_some_and(|n| n == "ba-daemon"),
        "expected installed renderer"
    );
    ensure!(
        fs::metadata(lib.join("ba-cycles-worker"))
            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
            && lib.join("colormanagement").join("config.ocio").is_file(),
        "missing Cycles runtime"
    );
    let mut cmd = launch(exe, lib, scene, output, device, cache, ext_dirs)?;
    cmd.arg("--render-child");
    Ok(cmd)
}

#[cfg(test)]
fn launch(exe: &Path, lib: &Path, scene: &Path, output: &Path, device: Device, cache: bool, ext_dirs: &[PathBuf]) -> Result<Command> {
    prepare(exe, lib, scene, output, device, cache, ext_dirs, false)
}

/// Create a directory only this account can open, or take one an earlier child
/// of the same slot or the broker left there, and close it to other accounts.
fn private_dir(dir: &Path) -> Result<()> {
    match fs::DirBuilder::new().mode(0o700).create(dir) {
        Err(error) if error.kind() != io::ErrorKind::AlreadyExists => return Err(error.into()),
        _ => {}
    }
    let meta = fs::symlink_metadata(dir)?;
    // SAFETY: geteuid takes no arguments.
    let uid = unsafe { libc::geteuid() };
    ensure!(meta.is_dir() && meta.uid() == uid,
        "Seatbelt directory {} does not belong to this account", dir.display());
    if meta.mode() & 0o077 != 0 {
        fs::set_permissions(dir, fs::Permissions::from_mode(0o700))?;
    }
    Ok(())
}

fn prepare(
    exe: &Path,
    lib: &Path,
    scene: &Path,
    output: &Path,
    device: Device,
    cache: bool,
    ext_dirs: &[PathBuf],
    native: bool,
) -> Result<Command> {
    ensure!(available(device), "no verified Seatbelt launcher");
    if native {
        ensure!(exe.file_name().is_some_and(|n| n == "ba-daemon"), "expected installed renderer");
        ensure!(fs::metadata(lib.join("ba-cycles-worker"))
            .is_ok_and(|m| m.is_file() && m.mode() & 0o111 != 0)
            && lib.join("colormanagement").join("config.ocio").is_file(),
            "missing Cycles runtime");
    }
    for path in [exe, lib, scene, output] {
        ensure!(
            path.is_absolute() && !path.is_symlink(),
            "invalid sandbox path"
        );
    }
    let scene = scene.canonicalize()?;
    let lib = lib.canonicalize()?;
    let exe = exe.canonicalize()?;
    let input = fs::symlink_metadata(&scene)?;
    ensure!(
        exe.is_file()
            && lib.is_dir()
            && input.is_file()
            && input.nlink() == 1
            && (1..=MAX_SCENE_BYTES).contains(&input.len()),
        "invalid sandbox input"
    );
    let parent = scene.parent().context("private job directory")?;
    ensure!(
        scene.file_name().is_some_and(|n| n == "scene.blend")
            && output.file_name().is_some_and(|n| n == "out")
            && output.parent().context("output parent")?.canonicalize()? == parent
            && !parent.starts_with(&lib)
            && !exe.starts_with(parent),
        "job must be a fresh private sibling of the sealed input"
    );
    let out = parent.join("out");
    private_dir(&out)?;
    let rpath = exe
        .parent()
        .and_then(Path::parent)
        .context("install layout")?
        .join("lib");
    let mut params = Vec::new();
    for (key, path) in [
        ("EXEC", &exe),
        ("LIB", &lib),
        ("INPUT", &scene),
        ("SIM", &parent.join("sim_slice.basim")),
        ("SLICES", &parent.join("slices")),
        ("LINKED", &parent.join("linked")),
        ("OUT", &out),
        ("RPATH", &rpath),
    ] {
        params.push((key.to_owned(), path.to_str().context("non-UTF8 trusted path")?.to_owned()));
    }
    let mut profile = BASE.to_owned();
    let mut extensions = Vec::with_capacity(ext_dirs.len());
    for (index, dir) in ext_dirs.iter().enumerate() {
        ensure!(dir.is_absolute() && fs::symlink_metadata(dir)?.is_dir(),
            "invalid extension input directory");
        let dir = dir.canonicalize()?;
        use std::fmt::Write as _;
        writeln!(profile, "(allow file-read-metadata (path-ancestors (param \"EXT{index}\")))")?;
        writeln!(profile, "(allow file-read* file-map-executable (subpath (param \"EXT{index}\")))")?;
        params.push((format!("EXT{index}"), dir.to_str().context("non-UTF8 extension path")?.to_owned()));
        extensions.push(dir);
    }
    let mut archives = false;
    if device == Device::Metal {
        profile.push_str(METAL);
        if cache
            && let Some(dir) = compiler_cache()
            && let Some(path) = dir.to_str()
        {
            params.push(("ARCHIVER".to_owned(), format!("{path}/com.apple.gpuarchiver")));
            params.push(("METALFE".to_owned(), format!("{path}/com.apple.metalfe")));
            profile.push_str(
                r#"
(allow file-read-metadata (path-ancestors (param "ARCHIVER")) (path-ancestors (param "METALFE")))
(allow file-issue-extension
    (require-all (extension-class "com.apple.app-sandbox.read-write")
        (require-any (subpath (param "ARCHIVER"))
                     (subpath (param "METALFE"))
                     (subpath (string-append (param "OUT") "/cache/cycles/kernels")))))
"#,
            );
            archives = true;
        }
    }
    let mut cmd = if native { Command::new(&exe) } else { Command::new(EXEC) };
    if !native {
        for (key, value) in &params {
            cmd.arg("-D").arg(format!("{key}={value}"));
        }
        cmd.arg("-p").arg(&profile).arg(&exe);
    }
    cmd.env_clear().current_dir(&out);
    for (var, sub) in [
        ("HOME", "home"),
        ("TMPDIR", "tmp"),
        ("XDG_CACHE_HOME", "cache"),
        ("XDG_CONFIG_HOME", "config"),
        ("XDG_DATA_HOME", "data"),
        ("XDG_RUNTIME_DIR", "run"),
    ] {
        let dir = out.join(sub);
        private_dir(&dir)?;
        cmd.env(var, &dir);
    }
    if !archives {
        cmd.env("CYCLES_METAL_DISABLE_BINARY_ARCHIVES", "1");
    }
    if !extensions.is_empty() {
        cmd.env("BA_EXTENSIONS_DIR", std::env::join_paths(&extensions)?);
    }
    cmd.env("CFFIXED_USER_HOME", out.join("home"))
        .env("BA_CYCLES_WORKER", lib.join("ba-cycles-worker"))
        .env("OCIO", lib.join("colormanagement").join("config.ocio"))
        .env("USER", "renderer")
        .env("LOGNAME", "renderer")
        .env("LANG", "en_US.UTF-8")
        .env("TZ", "UTC")
        .env("PATH", "/usr/bin:/bin")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    // SAFETY: only async-signal-safe operations between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::umask(0o077);
            let max = libc::getdtablesize();
            if max < 3 {
                return Err(io::Error::last_os_error());
            }
            for fd in 3..max {
                if libc::fcntl(fd, libc::F_SETFD, libc::FD_CLOEXEC) == -1
                    && io::Error::last_os_error().raw_os_error() != Some(libc::EBADF)
                {
                    return Err(io::Error::last_os_error());
                }
            }
            for (kind, cap) in [
                (libc::RLIMIT_FSIZE, MAX_OUTPUT_BYTES),
                (libc::RLIMIT_CORE, 0),
                (libc::RLIMIT_CPU, super::CPU_TIME_LIMIT_SECS),
            ] {
                let limit = libc::rlimit {
                    rlim_cur: cap,
                    rlim_max: cap,
                };
                if libc::setrlimit(kind, &limit) != 0 {
                    return Err(io::Error::last_os_error());
                }
            }
            Ok(())
        });
    }
    if native {
        install_profile(&profile, &params)?;
    }
    Ok(cmd)
}

fn install_profile(profile: &str, params: &[(String, String)]) -> Result<()> {
    type Init = unsafe extern "C" fn(*const c_char, u64, *const *const c_char, *mut *mut c_char) -> libc::c_int;
    type FreeError = unsafe extern "C" fn(*mut c_char);
    let profile = CString::new(profile)?;
    let entries = params.iter().flat_map(|(key, value)| [key.as_str(), value.as_str()])
        .map(CString::new).collect::<std::result::Result<Vec<_>, _>>()?;
    let mut keys: Vec<_> = entries.iter().map(|s| s.as_ptr()).collect();
    keys.push(std::ptr::null());

    // These are the same parameterized Seatbelt calls used by sandbox-exec.
    // Applying the profile here reports a setup failure with the trampoline's
    // refusal status rather than mistaking it for an exit from the renderer.
    let lib = unsafe { libc::dlopen(c"/usr/lib/libsandbox.1.dylib".as_ptr(), libc::RTLD_NOW | libc::RTLD_LOCAL) };
    ensure!(!lib.is_null(), "Apple Seatbelt library unavailable");
    let result = (|| -> Result<()> {
        let init = unsafe { libc::dlsym(lib, c"sandbox_init_with_parameters".as_ptr()) };
        let free = unsafe { libc::dlsym(lib, c"sandbox_free_error".as_ptr()) };
        ensure!(!init.is_null() && !free.is_null(), "parameterized Apple Seatbelt unavailable");
        // SAFETY: both symbols have the library's C signatures above; the
        // null-terminated parameter list and strings live through the call.
        let init: Init = unsafe { std::mem::transmute(init) };
        let free: FreeError = unsafe { std::mem::transmute(free) };
        let mut error = std::ptr::null_mut();
        let rc = unsafe { init(profile.as_ptr(), 0, keys.as_ptr(), &mut error) };
        let diagnostic = if error.is_null() {
            String::new()
        } else {
            let text = unsafe { std::ffi::CStr::from_ptr(error) }.to_string_lossy().into_owned();
            unsafe { free(error) };
            text
        };
        ensure!(rc == 0, "installing Apple Seatbelt: {diagnostic}");
        Ok(())
    })();
    unsafe { libc::dlclose(lib) };
    result
}

unsafe extern "C" {
    fn sandbox_check(
        pid: libc::pid_t,
        operation: *const c_char,
        filter: libc::c_int,
        ...
    ) -> libc::c_int;
}

fn permission(operation: &std::ffi::CStr, path: &Path, allow: bool) -> Result<()> {
    let path = CString::new(path.as_os_str().as_bytes())?;
    // SAFETY: SANDBOX_FILTER_PATH (1) takes one NUL-terminated C path.
    let result = unsafe { sandbox_check(libc::getpid(), operation.as_ptr(), 1, path.as_ptr()) };
    ensure!(
        result == i32::from(!allow),
        "unexpected file policy for {} (expected allow={allow}, observed {result})",
        operation.to_string_lossy()
    );
    Ok(())
}

/// Check the effective kernel policy, not a marker or an environment claim.
/// Only the broker selects the CWD. No path arrives over the task pipe.
pub fn child_paths() -> Result<(PathBuf, PathBuf)> {
    // SAFETY: a null operation asks whether the current process is sandboxed.
    ensure!(
        unsafe { sandbox_check(libc::getpid(), std::ptr::null(), 0) } == 1,
        "missing Seatbelt"
    );
    let out = std::env::current_dir()?;
    ensure!(
        out.file_name().is_some_and(|n| n == "out") && !out.is_symlink(),
        "invalid job directory"
    );
    let root = out.parent().context("job root")?;
    let scene = root.join("scene.blend");
    permission(c"file-read-data", &scene, true)?;
    permission(c"file-write-data", &scene, false)?;
    permission(c"file-read-data", &root.join("unrelated"), false)?;
    permission(c"file-write-create", &root.join("unrelated"), false)?;
    let probe = out.join(".write-test");
    fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&probe)?;
    permission(c"file-write-data", &probe, true)?;
    fs::remove_file(probe)?;
    for operation in [c"network-outbound", c"network-inbound"] {
        // SAFETY: filter zero takes no variadic arguments.
        ensure!(
            unsafe { sandbox_check(libc::getpid(), operation.as_ptr(), 0) } == 1,
            "missing {}",
            operation.to_string_lossy()
        );
    }
    permission(c"process-exec*", Path::new("/bin/sh"), false)?;
    let m = fs::symlink_metadata(&scene)?;
    ensure!(
        m.is_file() && m.nlink() == 1 && (1..=MAX_SCENE_BYTES).contains(&m.len()),
        "invalid sealed input"
    );
    Ok((scene, out))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    #[ignore = "only invoked inside the Seatbelt test launcher"]
    fn sentinel() {
        let (input, out) = child_paths().unwrap();
        if let Some(cache) = std::env::var_os("TEST_COMPILER_CACHE") {
            for name in ["com.apple.gpuarchiver", "com.apple.metalfe"] {
                let dir = Path::new(&cache).join(name);
                // The renderer can issue an extension to the compiler, but
                // cannot open or write the account-wide cache itself.
                permission(c"file-read-data", &dir, false).unwrap();
                permission(c"file-write-create", &dir.join("test"), false).unwrap();
            }
        }
        assert_eq!(fs::read(input).unwrap(), b"input");
        let outside = out.parent().unwrap().join("unrelated");
        assert!(fs::read(&outside).is_err());
        assert!(fs::write(&outside, b"overwrite").is_err());
        for link in ["absolute", "relative"] {
            assert!(fs::read(out.join(link)).is_err());
            assert!(fs::write(out.join(link), b"overwrite").is_err());
        }
        assert!(fs::hard_link(&outside, out.join("alias")).is_err());
        assert!(fs::read(out.join("../unrelated")).is_err());
        assert!(std::env::var_os("BAKU_TOKEN").is_none());
        assert!(fs::write(out.parent().unwrap().join("scene.blend"), b"overwrite").is_err());
        assert!(std::net::TcpListener::bind(("127.0.0.1", 0)).is_err());
        assert!(Command::new("/usr/bin/true").status().is_err());
        assert!(
            Command::new("/bin/sh")
                .arg("-c")
                .arg("true")
                .status()
                .is_err()
        );
        let worker = std::env::var_os("BA_CYCLES_WORKER").expect("BA_CYCLES_WORKER");
        let ocio = std::env::var_os("OCIO").expect("OCIO");
        assert!(Path::new(&worker).ends_with("ba-cycles-worker"));
        assert!(Path::new(&ocio).ends_with("colormanagement/config.ocio"));
        permission(c"process-exec*", Path::new(&worker), true).unwrap();
        assert!(Command::new(&worker).status().unwrap().success());
        let port = fs::read_to_string(out.join("port")).unwrap();
        assert!(std::net::TcpStream::connect(("127.0.0.1", port.parse::<u16>().unwrap())).is_err());
        fs::write(out.join("frame.png"), b"ok").unwrap();
    }

    #[test]
    fn seatbelt_denies_sibling_network_and_exec() {
        let listener = std::net::TcpListener::bind(("127.0.0.1", 0)).unwrap();
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let scene = root.join("scene.blend");
        let outside = root.join("unrelated");
        fs::write(&scene, b"input").unwrap();
        fs::write(&outside, b"outside").unwrap();
        let exe = std::env::current_exe().unwrap();
        let lib = root.join("lib");
        fs::create_dir(&lib).unwrap();
        let worker = lib.join("ba-cycles-worker");
        fs::copy("/usr/bin/true", &worker).unwrap();
        for (device, cache) in [
            (Device::Cpu, false),
            (Device::Metal, false),
            (Device::Metal, true),
        ] {
            let out = root.join("out");
            let mut cmd = launch(&exe, &lib, &scene, &out, device, cache, &[]).unwrap();
            if cache {
                cmd.env("TEST_COMPILER_CACHE", compiler_cache().unwrap());
            } else {
                assert!(
                    !cmd.get_args()
                        .any(|arg| arg.to_string_lossy().contains("file-issue-extension"))
                );
            }
            std::os::unix::fs::symlink(&outside, out.join("absolute")).unwrap();
            std::os::unix::fs::symlink("../unrelated", out.join("relative")).unwrap();
            fs::write(
                out.join("port"),
                listener.local_addr().unwrap().port().to_string(),
            )
            .unwrap();
            let result = cmd
                .args([
                    "--ignored",
                    "--exact",
                    "farm_sandbox::macos::tests::sentinel",
                    "--nocapture",
                    "--test-threads=1",
                ])
                .output()
                .unwrap();
            assert!(
                result.status.success(),
                "{:?} {}: {} {}",
                device,
                result.status,
                String::from_utf8_lossy(&result.stderr),
                String::from_utf8_lossy(&result.stdout)
            );
            assert_eq!(fs::read(out.join("frame.png")).unwrap(), b"ok");
            assert_eq!(fs::read(&outside).unwrap(), b"outside");
            fs::remove_dir_all(&out).unwrap();
        }
        assert!(child_paths().is_err());
    }

    #[test]
    fn command_requires_cycles_runtime_and_sets_env() {
        let temp = tempfile::tempdir().unwrap();
        let root = temp.path().canonicalize().unwrap();
        let exe = root.join("install").join("bin").join("ba-daemon");
        fs::create_dir_all(exe.parent().unwrap()).unwrap();
        fs::write(&exe, b"daemon").unwrap();
        fs::set_permissions(&exe, fs::Permissions::from_mode(0o755)).unwrap();
        let job = root.join("job");
        fs::create_dir(&job).unwrap();
        let scene = job.join("scene.blend");
        fs::write(&scene, b"scene").unwrap();
        let lib = root.join("install").join("lib").join("cycles");
        fs::create_dir_all(&lib).unwrap();

        let out = job.join("out");
        assert!(command(&exe, &lib, &scene, &out, Device::Cpu, false).is_err());

        let worker = lib.join("ba-cycles-worker");
        fs::write(&worker, b"worker").unwrap();
        let ocio_dir = lib.join("colormanagement");
        fs::create_dir(&ocio_dir).unwrap();
        fs::write(ocio_dir.join("config.ocio"), b"ocio").unwrap();
        // Not executable yet.
        assert!(command(&exe, &lib, &scene, &out, Device::Cpu, false).is_err());

        fs::set_permissions(&worker, fs::Permissions::from_mode(0o755)).unwrap();
        let cmd = command(&exe, &lib, &scene, &out, Device::Cpu, false).unwrap();
        let envs: std::collections::HashMap<_, _> = cmd
            .get_envs()
            .filter_map(|(k, v)| Some((k.to_str()?.to_owned(), v?.to_str()?.to_owned())))
            .collect();
        assert_eq!(
            envs.get("BA_CYCLES_WORKER").map(String::as_str),
            worker.to_str()
        );
        assert_eq!(
            envs.get("OCIO").map(String::as_str),
            ocio_dir.join("config.ocio").to_str()
        );
    }
}
