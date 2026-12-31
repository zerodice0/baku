use anyhow::{Context, Result, bail, ensure};
use ba_protocol::farm::{Device, MAX_SCENE_BYTES};
use std::io::Read;
use std::path::{Component, Path, PathBuf};

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

pub(super) const RT_FARM_SANDBOX_EXEC: u32 = 62;
pub(super) const REFUSED: i32 = 125;
const MAX_POLICY: usize = 256 * 1024;
const MAX_OUTPUT_BYTES: u64 = isize::MAX as u64;
const CPU_TIME_LIMIT_SECS: u64 = 3_600;
const FRAME_FILE: &str = "frame.png";
#[cfg(target_os = "linux")]
const SCRATCH_BYTES: u64 = ba_protocol::farm::WORKER_SCRATCH_BYTES;

fn render_memory_limit(bytes: u64) -> u64 {
    (16 << 30) + 3 * bytes.min(MAX_SCENE_BYTES).next_multiple_of(1 << 20)
}

#[derive(Clone, Copy, Eq, PartialEq)]
enum Mode {
    Render,
    Remote,
}

struct Policy {
    device: Device,
    cwd: PathBuf,
    scratch: PathBuf,
    input: PathBuf,
    output: PathBuf,
    ext_dirs: Vec<PathBuf>,
    input_bytes: u64,
}

impl Policy {
    fn frame(&self) -> PathBuf {
        self.output.join(FRAME_FILE)
    }

    fn validate(&self, mode: Mode, lib: &Path) -> Result<()> {
        ensure!(self.input_bytes <= MAX_SCENE_BYTES, "invalid farm input length");
        let input = std::fs::symlink_metadata(&self.input)?;
        ensure!(input.is_file() && (1..=MAX_SCENE_BYTES).contains(&input.len()), "invalid sealed farm input");
        ensure!(std::fs::symlink_metadata(&self.cwd)?.is_dir(), "invalid farm working directory");
        ensure!(std::fs::symlink_metadata(&self.scratch)?.is_dir(), "invalid farm scratch directory");
        let destination = match mode {
            Mode::Render => {
                ensure!(std::fs::symlink_metadata(&self.output)?.is_dir(), "invalid render output directory");
                self.frame()
            }
            Mode::Remote => self.output.clone(),
        };
        ensure!(destination != self.input && !destination.starts_with(lib), "farm output overlaps read-only input or runtime");
        for path in &self.ext_dirs {
            ensure!(std::fs::symlink_metadata(path)?.is_dir() && !destination.starts_with(path), "invalid farm extension directory");
        }
        Ok(())
    }
}

fn take<'a>(body: &mut &'a [u8], len: usize) -> Result<&'a [u8]> {
    let (field, rest) = body.split_at_checked(len).context("truncated farm sandbox field")?;
    *body = rest;
    Ok(field)
}

fn word(body: &mut &[u8]) -> Result<u32> {
    Ok(u32::from_le_bytes(take(body, 4)?.try_into()?))
}

fn text<'a>(body: &mut &'a [u8]) -> Result<&'a str> {
    let len = word(body)? as usize;
    let value = std::str::from_utf8(take(body, len)?)?;
    ensure!(!value.contains('\0'), "invalid farm sandbox text");
    Ok(value)
}

fn path(value: &str) -> Result<PathBuf> {
    let path = PathBuf::from(value);
    ensure!(path.is_absolute() && path.file_name().is_some() && !path.components().any(|c| c == Component::ParentDir), "farm sandbox paths must be absolute and cannot contain '..'");
    Ok(path)
}

fn decode(mut body: &[u8]) -> Result<Policy> {
    let input_bytes = u64::from_le_bytes(take(&mut body, 8)?.try_into()?);
    let device = Device::from_backend(text(&mut body)?).context("unknown farm sandbox device")?;
    let cwd = path(text(&mut body)?)?;
    let scratch = path(text(&mut body)?)?;
    let input = path(text(&mut body)?)?;
    let output = path(text(&mut body)?)?;
    let count = word(&mut body)?;
    ensure!(count <= 64, "too many farm sandbox extension directories");
    let mut ext_dirs = Vec::with_capacity(count as usize);
    for _ in 0..count {
        ext_dirs.push(path(text(&mut body)?)?);
    }
    ensure!(body.is_empty(), "trailing farm sandbox policy bytes");
    Ok(Policy { device, cwd, scratch, input, output, ext_dirs, input_bytes })
}

fn read_prefix(input: &mut impl Read) -> Result<Vec<u8>> {
    let mut header = [0; 12];
    input.read_exact(&mut header).context("reading farm sandbox policy header")?;
    ensure!(header[..4] == *b"BAFS", "invalid farm sandbox magic");
    let mut fields = &header[4..];
    ensure!(word(&mut fields)? == 1, "unsupported farm sandbox policy version");
    let len = word(&mut fields)? as usize;
    ensure!(len <= MAX_POLICY, "farm sandbox policy exceeds the size limit");
    let mut body = vec![0; len];
    input.read_exact(&mut body).context("reading farm sandbox policy body")?;
    Ok(body)
}

// A Rust Stdin lock uses a buffered reader and could consume the first real
// request. Borrow the raw OS endpoint instead; never close it in the wrapper.
#[cfg(unix)]
fn read_stdin_prefix() -> Result<Vec<u8>> {
    use std::os::fd::FromRawFd;
    let mut input = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_fd(libc::STDIN_FILENO) });
    read_prefix(&mut *input)
}

#[cfg(windows)]
fn read_stdin_prefix() -> Result<Vec<u8>> {
    use std::os::windows::io::FromRawHandle;
    use windows_sys::Win32::System::Console::{GetStdHandle, STD_INPUT_HANDLE};
    let handle = unsafe { GetStdHandle(STD_INPUT_HANDLE) };
    ensure!(!handle.is_null() && handle != windows_sys::Win32::Foundation::INVALID_HANDLE_VALUE, "missing farm stdin pipe");
    let mut input = std::mem::ManuallyDrop::new(unsafe { std::fs::File::from_raw_handle(handle) });
    read_prefix(&mut *input)
}

fn cycles_runtime() -> Result<PathBuf> {
    Ok(crate::support::cycles_runtime_dir().map_err(anyhow::Error::msg)?.canonicalize()?)
}

#[cfg(any(target_os = "linux", windows))]
fn find_ba_ffi(program: &Path) -> Option<PathBuf> {
    let dir = program.parent()?;
    let name = if cfg!(windows) { "ba_ffi.dll" } else { "libba_ffi.so" };
    [dir.join(name), dir.join("lib").join(name), dir.join("../lib").join(name)]
        .iter().find_map(|p| p.canonicalize().ok().filter(|p| p.is_file()))
}

#[cfg(windows)]
fn random<const N: usize>() -> Result<[u8; N]> {
    let mut bytes = [0; N];
    getrandom::fill(&mut bytes).map_err(|error| anyhow::anyhow!("OS random generator unavailable: {error}"))?;
    Ok(bytes)
}

#[cfg(all(windows, test))]
fn read_output(output: &Path) -> Result<Vec<u8>> {
    let (mut file, len) = windows::open_frame(output)?;
    let mut bytes = Vec::new();
    file.read_to_end(&mut bytes)?;
    ensure!(bytes.len() as u64 == len, "output length changed");
    Ok(bytes)
}

pub(super) fn run(mut argv: &[u8]) -> Result<i32> {
    let first = text(&mut argv)?;
    if first == "--extension-compile" {
        ensure!(argv.is_empty(), "unexpected extension compiler arguments");
        #[cfg(target_os = "linux")]
        return linux::execute_extension(&read_stdin_prefix()?);
        #[cfg(not(target_os = "linux"))]
        bail!("remote extension source compilation requires verified Linux namespaces");
    }
    #[cfg(target_os = "linux")]
    if first == "--promote-extension" {
        let artifact = path(text(&mut argv)?)?;
        let dest = path(text(&mut argv)?)?;
        ensure!(argv.is_empty(), "unexpected extension promotion arguments");
        return linux::promote_extension(&artifact, &dest);
    }
    if first == "--stage-scene" {
        let src = path(text(&mut argv)?)?;
        let dst = path(text(&mut argv)?)?;
        ensure!(argv.is_empty() && std::fs::symlink_metadata(&src)?.is_file(),
            "invalid sealed input staging path");
        ensure!(matches!(std::fs::symlink_metadata(&dst), Err(e) if e.kind() == std::io::ErrorKind::NotFound),
            "sealed scene destination is not fresh");
        // std::fs::copy uses APFS clonefile or Linux copy_file_range when
        // available and falls back to copying on filesystems without cloning.
        std::fs::copy(src, dst).context("staging a private sealed scene copy")?;
        return Ok(0);
    }
    #[cfg(target_os = "linux")]
    if first == "--cycles-proxy" {
        return linux::proxy(argv);
    }
    let exe = path(first)?.canonicalize()?;
    let arg = text(&mut argv)?;
    ensure!(argv.is_empty(), "unexpected farm sandbox child arguments");
    ensure!(exe == std::env::current_exe()?.canonicalize()?, "farm child must be the installed ba-daemon");
    let mode = match arg {
        "--render-child" => Mode::Render,
        "--remote-run-child" => Mode::Remote,
        _ => bail!("invalid farm sandbox child mode"),
    };
    #[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
    bail!("farm process isolation is unavailable on this platform");
    #[cfg(not(target_os = "linux"))]
    ensure!(mode == Mode::Render, "remote Blood requires verified Linux namespaces");
    #[cfg(any(target_os = "linux", target_os = "macos", windows))]
    {
        let policy = decode(&read_stdin_prefix()?)?;
        let lib = cycles_runtime()?;
        policy.validate(mode, &lib)?;
        #[cfg(target_os = "linux")]
        return linux::execute(&exe, arg, &lib, mode, &policy);
        #[cfg(target_os = "macos")]
        return macos::execute(&exe, arg, &lib, mode, &policy);
        #[cfg(windows)]
        return windows::execute(&exe, arg, &lib, mode, &policy);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn read_policy(input: &mut impl Read) -> Result<Policy> {
        decode(&read_prefix(input)?)
    }

    fn packet(out: &str) -> Vec<u8> {
        let mut body = 42u64.to_le_bytes().to_vec();
        let prefix = if cfg!(windows) { "C:/" } else { "/" };
        for value in ["CPU".into(), format!("{prefix}work"), format!("{prefix}scratch"), format!("{prefix}in"), out.into()] {
            body.extend((value.len() as u32).to_le_bytes());
            body.extend(value.as_bytes());
        }
        body.extend(0u32.to_le_bytes());
        let mut packet = b"BAFS\x01\0\0\0".to_vec();
        packet.extend((body.len() as u32).to_le_bytes());
        packet.extend(body);
        packet
    }

    #[test]
    fn reads_exactly_the_policy_prefix() {
        let mut bytes = packet(if cfg!(windows) { "C:/out" } else { "/out" });
        bytes.extend(b"first request");
        let mut stream = &bytes[..];
        let policy = read_policy(&mut stream).unwrap();
        assert_eq!(policy.device, Device::Cpu);
        assert_eq!(policy.input_bytes, 42);
        assert_eq!(stream, b"first request");
    }

    #[test]
    fn rejects_relative_paths_oversize_and_truncation() {
        assert!(read_policy(&mut &packet("out")[..]).is_err());
        let mut bytes = packet(if cfg!(windows) { "C:/out" } else { "/out" });
        assert!(read_policy(&mut &bytes[..bytes.len() - 1]).is_err());
        bytes[8..12].copy_from_slice(&((MAX_POLICY + 1) as u32).to_le_bytes());
        assert!(read_policy(&mut &bytes[..]).is_err());
    }
}
