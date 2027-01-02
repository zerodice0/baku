//! Physical memory in bytes. Missing counters leave count-based admission intact.
use std::sync::atomic::{AtomicU32, Ordering};

const MIB: u64 = 1 << 20;
const GIANT: u64 = 8192 * MIB;
static WORKER_PID: AtomicU32 = AtomicU32::new(0);

pub fn set_worker_pid(pid: Option<u32>) {
    WORKER_PID.store(pid.unwrap_or(0), Ordering::SeqCst);
}

pub fn worker_pid() -> Option<u32> {
    let pid = WORKER_PID.load(Ordering::SeqCst);
    (pid != 0).then_some(pid)
}

fn availability() -> Option<(u64, u64)> {
    let (total, available) = system()?;
    let floor = std::env::var("BAKU_RENDERER_MIN_FREE_MIB")
        .ok()
        .and_then(|s| s.parse::<u64>().ok()?.checked_mul(MIB))
        .unwrap_or_else(|| GIANT.max(total / 100 * 15));
    Some((available, floor))
}

pub(crate) fn headroom() -> Option<i128> {
    let (available, floor) = availability()?;
    Some(i128::from(available) - i128::from(floor))
}

pub(super) fn pressure(reserve: u64) -> bool {
    headroom().is_some_and(|free| free < i128::from(reserve))
}

pub struct Retirement {
    available: u64,
    floor: u64,
    rss: Option<u64>,
}

impl std::fmt::Display for Retirement {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(
            f,
            "{} MiB available, {} MiB floor",
            self.available / MIB,
            self.floor / MIB
        )?;
        if let Some(rss) = self.rss {
            write!(f, ", {} MiB resident", rss / MIB)?;
        }
        Ok(())
    }
}

/// Under system pressure retire in LRU order. Above the floor, only
/// retire a giant replica that would leave no room for another like it.
pub fn retire(oldest: impl FnOnce() -> bool) -> Option<Retirement> {
    let (available, floor) = availability()?;
    let rss = if let Some(free) = available.checked_sub(floor) {
        Some(rss().filter(|&bytes| bytes >= GIANT && bytes > free)?)
    } else if oldest() {
        None
    } else {
        return None;
    };
    Some(Retirement {
        available,
        floor,
        rss,
    })
}

pub fn rss() -> Option<u64> {
    let own = process_rss(std::process::id())?;
    Some(own.saturating_add(worker_pid().and_then(process_rss).unwrap_or(0)))
}

#[cfg(target_os = "linux")]
fn system() -> Option<(u64, u64)> {
    let text = std::fs::read_to_string("/proc/meminfo").ok()?;
    let bytes = |key| {
        text.lines()
            .find_map(|line| line.strip_prefix(key))?
            .split_whitespace()
            .next()?
            .parse::<u64>()
            .ok()?
            .checked_mul(1024)
    };
    Some((bytes("MemTotal:")?, bytes("MemAvailable:")?))
}

#[cfg(target_os = "linux")]
fn process_rss(pid: u32) -> Option<u64> {
    let statm = if pid == std::process::id() {
        std::fs::read_to_string("/proc/self/statm")
    } else {
        std::fs::read_to_string(format!("/proc/{pid}/statm"))
    }
    .ok()?;
    let pages = statm
        .split_whitespace()
        .nth(1)?
        .parse::<u64>()
        .ok()?;
    // SAFETY: sysconf takes a constant selector and no pointers.
    pages.checked_mul(u64::try_from(unsafe { libc::sysconf(libc::_SC_PAGESIZE) }).ok()?)
}

#[cfg(target_os = "macos")]
pub(crate) fn system() -> Option<(u64, u64)> {
    // mach_host_self returns a send right. Reuse one for the process lifetime.
    static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
    // SAFETY: the VM_INFO64 count is in integer_t units for this exact
    // structure. The kernel fills it synchronously; no pointer escapes.
    unsafe {
        unsafe extern "C" {
            fn mach_host_self() -> libc::mach_port_t;
        }
        let host = *HOST.get_or_init(|| mach_host_self());
        let mut vm: libc::vm_statistics64 = std::mem::zeroed();
        let mut count = libc::HOST_VM_INFO64_COUNT;
        if libc::host_statistics64(host, libc::HOST_VM_INFO64, (&raw mut vm).cast(), &mut count)
            != 0
        {
            return None;
        }
        let page = u64::try_from(libc::sysconf(libc::_SC_PAGESIZE)).ok()?;
        let total = u64::try_from(libc::sysconf(libc::_SC_PHYS_PAGES)).ok()?;
        let available = u64::from(vm.free_count) + u64::from(vm.inactive_count);
        Some((total.checked_mul(page)?, available.checked_mul(page)?))
    }
}

#[cfg(target_os = "macos")]
fn process_rss(pid: u32) -> Option<u64> {
    let pid = libc::pid_t::try_from(pid).ok()?;
    // SAFETY: PROC_PIDTASKINFO writes a proc_taskinfo of the supplied size.
    unsafe {
        let mut info: libc::proc_taskinfo = std::mem::zeroed();
        let size = size_of_val(&info) as i32;
        (libc::proc_pidinfo(
            pid,
            libc::PROC_PIDTASKINFO,
            0,
            (&raw mut info).cast(),
            size,
        ) == size)
            .then_some(info.pti_resident_size)
    }
}

#[cfg(windows)]
fn system() -> Option<(u64, u64)> {
    use windows_sys::Win32::System::SystemInformation::{GlobalMemoryStatusEx, MEMORYSTATUSEX};
    let mut info = MEMORYSTATUSEX {
        dwLength: size_of::<MEMORYSTATUSEX>() as u32,
        ..Default::default()
    };
    // SAFETY: dwLength matches the writable structure.
    (unsafe { GlobalMemoryStatusEx(&mut info) } != 0)
        .then_some((info.ullTotalPhys, info.ullAvailPhys))
}

#[cfg(windows)]
fn process_rss(pid: u32) -> Option<u64> {
    use windows_sys::Win32::{
        Foundation::CloseHandle,
        System::{
            ProcessStatus::{GetProcessMemoryInfo, PROCESS_MEMORY_COUNTERS},
            Threading::{GetCurrentProcess, OpenProcess, PROCESS_QUERY_LIMITED_INFORMATION},
        },
    };
    let current = pid == std::process::id();
    // SAFETY: each call returns a process handle or null. Only the real handle is owned.
    unsafe {
        let process = if current {
            GetCurrentProcess()
        } else {
            OpenProcess(PROCESS_QUERY_LIMITED_INFORMATION, 0, pid)
        };
        if process.is_null() {
            return None;
        }
        let mut info = PROCESS_MEMORY_COUNTERS::default();
        let size = size_of_val(&info) as u32;
        let ok = GetProcessMemoryInfo(process, &mut info, size) != 0;
        if !current {
            CloseHandle(process);
        }
        ok.then_some(info.WorkingSetSize as u64)
    }
}

#[cfg(test)]
#[test]
fn local_counters_report_bytes() {
    let (total, available) = system().unwrap();
    assert!(total >= MIB && available <= total);
    assert!(rss().unwrap() > 0);
}
