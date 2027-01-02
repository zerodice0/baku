//! VRAM readings: free VRAM for GPU admission (config.gpu_min_free_mib) and the checks for GPU
//! worker pools.
//!
//! Before a session spawns more GPU workers it compares the card's free VRAM with a
//! per-worker estimate and starts only as many as fit, so a shared card never runs out
//! of memory because of the pool.
//!
//! NVML reads discrete NVIDIA memory; on Apple silicon, Mach VM statistics and process
//! physical footprints measure the shared CPU/GPU memory pool. Neither starts a helper process.
//! On unsupported hardware, GPU admission uses the slot queue alone and reports
//! [`crate::gpu_slot::VramCheck::Unknown`].

use std::collections::HashMap;
use std::ffi::{CStr, c_char, c_int, c_uint, c_ulonglong, c_void};
use std::sync::LazyLock;

/// Environment variable that turns VRAM readings off: `none` (tests of the unknown path).
pub const ENV_GPU_MEMORY_PROBE: &str = "BAKU_GPU_MEMORY_PROBE";

/// Where GPU memory readings come from.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum GpuMemoryBackend {
    /// NVML (NVIDIA driver present and its library loads): card memory and per-process usage.
    Nvml,
    /// Apple silicon: system memory and per-process physical footprints.
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    AppleUnified,
    /// No supported probe on this machine: every reading is unknown.
    None,
}

impl GpuMemoryBackend {
    pub fn name(self) -> &'static str {
        match self {
            Self::Nvml => "nvml",
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            Self::AppleUnified => "apple-unified",
            Self::None => "none",
        }
    }
}

/// The backend for this machine, chosen once per process.
pub fn backend() -> GpuMemoryBackend {
    static BACKEND: LazyLock<GpuMemoryBackend> = LazyLock::new(|| {
        if probe_disabled() {
            return GpuMemoryBackend::None;
        }
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        return GpuMemoryBackend::AppleUnified;
        #[cfg(not(all(target_os = "macos", target_arch = "aarch64")))]
        if nvml().is_some() {
            GpuMemoryBackend::Nvml
        } else {
            GpuMemoryBackend::None
        }
    });
    *BACKEND
}

fn probe_disabled() -> bool {
    std::env::var(ENV_GPU_MEMORY_PROBE).is_ok_and(|v| v.trim() == "none")
}

type Device = *mut c_void;
type Ret = c_int;

/// `nvmlMemory_t`.
#[repr(C)]
#[derive(Default)]
struct Memory {
    total: c_ulonglong,
    free: c_ulonglong,
    used: c_ulonglong,
}

/// `nvmlProcessInfo_t` (the v2/v3 layout of the `_v3` process queries).
#[repr(C)]
#[derive(Default, Clone, Copy)]
struct ProcessInfo {
    pid: c_uint,
    used_gpu_memory: c_ulonglong,
    gpu_instance_id: c_uint,
    compute_instance_id: c_uint,
}

const NVML_SUCCESS: Ret = 0;
const NVML_ERROR_INSUFFICIENT_SIZE: Ret = 7;
/// `NVML_VALUE_NOT_AVAILABLE`: a process whose usage the driver does not report.
const NOT_AVAILABLE: c_ulonglong = c_ulonglong::MAX;
const MIB: c_ulonglong = 1024 * 1024;

type ProcessQuery = unsafe extern "C" fn(Device, *mut c_uint, *mut ProcessInfo) -> Ret;

/// The NVML entry points ba uses, resolved once.
struct Nvml {
    device_count: unsafe extern "C" fn(*mut c_uint) -> Ret,
    device_by_index: unsafe extern "C" fn(c_uint, *mut Device) -> Ret,
    memory_info: unsafe extern "C" fn(Device, *mut Memory) -> Ret,
    graphics_processes: Option<ProcessQuery>,
    compute_processes: Option<ProcessQuery>,
    driver_version: Option<unsafe extern "C" fn(*mut c_char, c_uint) -> Ret>,
    cuda_driver_version: Option<unsafe extern "C" fn(*mut c_int) -> Ret>,
}

// SAFETY: NVML is thread-safe; the struct holds only function pointers into the loaded library,
// which is never unloaded.
unsafe impl Send for Nvml {}
unsafe impl Sync for Nvml {}

fn load_nvml() -> Option<Nvml> {
    #[cfg(windows)]
    unsafe fn symbol<T: Copy>(lib: *mut c_void, name: &[u8]) -> Option<T> {
        use windows_sys::Win32::System::LibraryLoader::GetProcAddress;
        let ptr = unsafe { GetProcAddress(lib, name.as_ptr()) }?;
        // SAFETY: T is the function pointer type of the named symbol.
        Some(unsafe { std::mem::transmute_copy(&ptr) })
    }
    #[cfg(unix)]
    unsafe fn symbol<T: Copy>(lib: *mut c_void, name: &[u8]) -> Option<T> {
        let ptr = unsafe { libc::dlsym(lib, name.as_ptr() as *const std::ffi::c_char) };
        // SAFETY: T is the function pointer type of the named symbol.
        (!ptr.is_null()).then(|| unsafe { std::mem::transmute_copy::<*mut c_void, T>(&ptr) })
    }
    // The driver's library; never unloaded (a reading may run on any thread at any time).
    #[cfg(windows)]
    let lib = {
        use windows_sys::Win32::System::LibraryLoader::{
            LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
        };
        let handle = unsafe {
            LoadLibraryExW(
                windows_sys::w!("nvml.dll"),
                std::ptr::null_mut(),
                LOAD_LIBRARY_SEARCH_SYSTEM32,
            )
        };
        if handle.is_null() {
            return None;
        }
        handle
    };
    #[cfg(unix)]
    let lib = [&b"libnvidia-ml.so.1\0"[..], &b"libnvidia-ml.so\0"[..]]
        .into_iter()
        .map(|name| unsafe {
            libc::dlopen(
                name.as_ptr() as *const std::ffi::c_char,
                libc::RTLD_NOW | libc::RTLD_LOCAL,
            )
        })
        .find(|lib| !lib.is_null())?;
    unsafe {
        let init: unsafe extern "C" fn() -> Ret = symbol(lib, b"nvmlInit_v2\0")?;
        if init() != NVML_SUCCESS {
            return None;
        }
        Some(Nvml {
            device_count: symbol(lib, b"nvmlDeviceGetCount_v2\0")?,
            device_by_index: symbol(lib, b"nvmlDeviceGetHandleByIndex_v2\0")?,
            memory_info: symbol(lib, b"nvmlDeviceGetMemoryInfo\0")?,
            graphics_processes: symbol(lib, b"nvmlDeviceGetGraphicsRunningProcesses_v3\0"),
            compute_processes: symbol(lib, b"nvmlDeviceGetComputeRunningProcesses_v3\0"),
            driver_version: symbol(lib, b"nvmlSystemGetDriverVersion\0"),
            cuda_driver_version: symbol(lib, b"nvmlSystemGetCudaDriverVersion_v2\0")
                .or_else(|| symbol(lib, b"nvmlSystemGetCudaDriverVersion\0")),
        })
    }
}

/// NVML, loaded and initialised on first use; None when unavailable or turned off with
/// BAKU_GPU_MEMORY_PROBE=none. Nothing is loaded on a machine without an NVIDIA driver.
fn nvml() -> Option<&'static Nvml> {
    static NVML: LazyLock<Option<Nvml>> = LazyLock::new(|| {
        if !probe_disabled() && ba_protocol::platform::nvidia_driver_present() {
            load_nvml()
        } else {
            None
        }
    });
    NVML.as_ref()
}

fn device(nvml: &Nvml, index: c_uint) -> Option<Device> {
    let mut handle: Device = std::ptr::null_mut();
    (unsafe { (nvml.device_by_index)(index, &mut handle) } == NVML_SUCCESS).then_some(handle)
}

/// VRAM kept free on top of the workers' estimate (other processes, render spikes).
pub const VRAM_HEADROOM_MIB: u64 = 1024;

/// Smallest per-worker estimate: a Blender process with a GPU context and a scene.
pub const MIN_WORKER_VRAM_MIB: u64 = 512;

/// Memory of the first GPU (the system pool on Apple silicon), in MiB.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct GpuMemory {
    pub total_mib: u64,
    pub used_mib: u64,
    pub free_mib: u64,
}

/// Memory available to the first GPU, or None when it cannot be measured.
pub fn query_gpu_memory() -> Option<GpuMemory> {
    match backend() {
        GpuMemoryBackend::Nvml => memory_on(nvml()?, 0),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        GpuMemoryBackend::AppleUnified => {
            let (total, free) = crate::residency::memory::system()?;
            Some(GpuMemory {
                total_mib: total / MIB,
                used_mib: total.saturating_sub(free) / MIB,
                free_mib: free / MIB,
            })
        }
        GpuMemoryBackend::None => None,
    }
}

// Cycles can use all NVIDIA adapters. Once NVML identifies a multi-card
// machine, never grant headroom on the strength of a partial reading.
#[cfg(feature = "farm")]
pub(crate) fn farm_free_mib() -> Option<u64> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if backend() == GpuMemoryBackend::AppleUnified {
        return query_gpu_memory().map(|memory| memory.free_mib);
    }
    let nvml = nvml()?;
    let mut count = 0;
    // SAFETY: writable count, initialized NVML library.
    if unsafe { (nvml.device_count)(&mut count) } != NVML_SUCCESS {
        return None;
    }
    adapter_floor(count, |i| memory_on(nvml, i).map(|m| m.free_mib))
}

#[cfg(any(feature = "farm", test))]
fn adapter_floor(count: u32, read: impl Fn(u32) -> Option<u64>) -> Option<u64> {
    if count <= 1 {
        return (count == 1).then(|| read(0)).flatten();
    }
    (0..count).map(|i| read(i).unwrap_or(0)).min()
}

#[test]
fn farm_headroom_is_limited_by_the_lowest_adapter() {
    assert_eq!(adapter_floor(2, |i| Some([8192, 50][i as usize])), Some(50));
    assert_eq!(adapter_floor(2, |i| (i == 0).then_some(8192)), Some(0));
    assert_eq!(adapter_floor(0, |_| unreachable!()), None);
}

fn memory_on(nvml: &Nvml, index: u32) -> Option<GpuMemory> {
    let handle = device(nvml, index)?;
    let mut memory = Memory::default();
    if unsafe { (nvml.memory_info)(handle, &mut memory) } != NVML_SUCCESS {
        return None;
    }
    Some(GpuMemory {
        total_mib: memory.total / MIB,
        used_mib: memory.used / MIB,
        free_mib: memory.free / MIB,
    })
}

/// One NVML process list (graphics or compute) of `handle`, growing the buffer as NVML asks.
fn processes(query: ProcessQuery, handle: Device) -> Option<Vec<ProcessInfo>> {
    let mut infos = vec![ProcessInfo::default(); 64];
    loop {
        let mut count = infos.len() as c_uint;
        match unsafe { query(handle, &mut count, infos.as_mut_ptr()) } {
            NVML_SUCCESS => {
                infos.truncate(count as usize);
                return Some(infos);
            }
            NVML_ERROR_INSUFFICIENT_SIZE => {
                infos.resize(count as usize + 16, ProcessInfo::default())
            }
            _ => return None,
        }
    }
}

/// GPU memory in MiB per process, or None when it cannot be measured. On Apple silicon
/// this is the physical footprint, including CPU memory. NVML counts a process listed
/// as both graphics and compute once per GPU, at its larger reading.
pub fn process_vram_mib() -> Option<HashMap<u32, u64>> {
    match backend() {
        GpuMemoryBackend::Nvml => nvml_process_vram_mib(nvml()?),
        #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
        GpuMemoryBackend::AppleUnified => {
            let mut out = HashMap::new();
            apple::footprints(apple::ALL_PIDS, 0, |pid, bytes| {
                out.insert(pid, bytes / MIB);
            })?;
            Some(out)
        }
        GpuMemoryBackend::None => None,
    }
}

/// Usage for known processes; unified memory can read their footprints without listing the host.
pub fn processes_vram_mib(pids: impl IntoIterator<Item = u32>) -> Option<u64> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if backend() == GpuMemoryBackend::AppleUnified {
        let bytes: u64 = pids
            .into_iter()
            .filter_map(|pid| apple::footprint(pid as libc::pid_t))
            .sum();
        return Some(bytes / MIB);
    }
    let by_pid = process_vram_mib()?;
    Some(pids.into_iter().filter_map(|pid| by_pid.get(&pid)).sum())
}

/// Usage charged to the processes still in this Unix process group.
#[cfg(unix)]
pub fn process_group_vram_mib(group: libc::pid_t) -> Option<u64> {
    #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
    if backend() == GpuMemoryBackend::AppleUnified {
        let mut total = 0u64;
        apple::footprints(apple::PGRP_ONLY, u32::try_from(group).ok()?, |_, bytes| {
            total = total.saturating_add(bytes);
        })?;
        return Some(total / MIB);
    }
    Some(
        process_vram_mib()?
            .into_iter()
            // SAFETY: getpgid takes a PID and returns -1 if the process has left.
            .filter(|(pid, _)| unsafe { libc::getpgid(*pid as libc::pid_t) } == group)
            .map(|(_, mib)| mib)
            .sum(),
    )
}

#[cfg(all(target_os = "macos", target_arch = "aarch64"))]
mod apple {
    // <sys/proc_info.h>; neither selector is exported by libc.
    pub(super) const ALL_PIDS: u32 = 1;
    pub(super) const PGRP_ONLY: u32 = 2;

    pub(super) fn footprints(
        selector: u32,
        id: u32,
        mut record: impl FnMut(u32, u64),
    ) -> Option<()> {
        let list = |pids: &mut [libc::pid_t]| {
            let len = i32::try_from(size_of_val(pids)).ok()?;
            // SAFETY: the kernel fills at most len bytes inside this slice.
            let bytes = unsafe { libc::proc_listpids(selector, id, pids.as_mut_ptr().cast(), len) };
            let count = usize::try_from(bytes).ok()? / size_of::<libc::pid_t>();
            Some(count.min(pids.len()))
        };
        let mut small = [0; 32];
        let mut count = list(&mut small)?;
        let mut large = Vec::new();
        let pids = if count < small.len() {
            &small[..count]
        } else {
            // SAFETY: with a null buffer this returns an estimate of the necessary byte count.
            let estimate = unsafe { libc::proc_listpids(selector, id, std::ptr::null_mut(), 0) };
            let mut len =
                (usize::try_from(estimate).ok()? / size_of::<libc::pid_t>()).max(small.len() * 2);
            loop {
                large.resize(len, 0);
                count = list(&mut large)?;
                if count < len {
                    break &large[..count];
                }
                len = len.checked_mul(2)?;
            }
        };
        for &pid in pids.iter().filter(|&&pid| pid > 0) {
            if let Some(bytes) = footprint(pid) {
                record(pid as u32, bytes);
            }
        }
        Some(())
    }

    pub(super) fn footprint(pid: libc::pid_t) -> Option<u64> {
        let mut usage = std::mem::MaybeUninit::<libc::rusage_info_v0>::uninit();
        // SAFETY: RUSAGE_INFO_V0 fills the matching structure on success. A PID may
        // exit before this call; a failed reading is not used.
        if unsafe { libc::proc_pid_rusage(pid, libc::RUSAGE_INFO_V0, usage.as_mut_ptr().cast()) }
            != 0
        {
            return None;
        }
        Some(unsafe { usage.assume_init() }.ri_phys_footprint)
    }
}

fn nvml_process_vram_mib(nvml: &Nvml) -> Option<HashMap<u32, u64>> {
    let mut count: c_uint = 0;
    if unsafe { (nvml.device_count)(&mut count) } != NVML_SUCCESS {
        return None;
    }
    let mut out = HashMap::new();
    for index in 0..count {
        let Some(handle) = device(nvml, index) else {
            continue;
        };
        let mut on_device: HashMap<u32, u64> = HashMap::new();
        for query in [nvml.graphics_processes, nvml.compute_processes]
            .into_iter()
            .flatten()
        {
            for info in processes(query, handle).unwrap_or_default() {
                if info.used_gpu_memory == NOT_AVAILABLE {
                    continue;
                }
                let mib = info.used_gpu_memory / MIB;
                let entry = on_device.entry(info.pid).or_insert(0);
                *entry = (*entry).max(mib);
            }
        }
        for (pid, mib) in on_device {
            *out.entry(pid).or_insert(0) += mib;
        }
    }
    Some(out)
}

/// The NVIDIA driver's version string and the CUDA driver API version it provides (for example
/// 12090), as NVML reports them; None when NVML is unavailable. Either part is None when this
/// NVML lacks the query or it fails.
pub fn nvidia_driver() -> Option<(Option<String>, Option<i32>)> {
    let nvml = nvml()?;
    let driver = nvml.driver_version.and_then(|query| {
        let mut buf = [0 as c_char; 96];
        (unsafe { query(buf.as_mut_ptr(), buf.len() as c_uint) } == NVML_SUCCESS).then(|| {
            // SAFETY: NVML writes a NUL-terminated string into the buffer on success.
            unsafe { CStr::from_ptr(buf.as_ptr()) }
                .to_string_lossy()
                .into_owned()
        })
    });
    let cuda = nvml.cuda_driver_version.and_then(|query| {
        let mut version: c_int = 0;
        (unsafe { query(&mut version) } == NVML_SUCCESS).then_some(version)
    });
    Some((driver, cuda))
}

/// How many of `wanted` new workers fit into `free_mib` when each needs
/// `per_worker_mib` and `headroom_mib` stays free.
pub fn workers_that_fit(
    wanted: usize,
    free_mib: u64,
    per_worker_mib: u64,
    headroom_mib: u64,
) -> usize {
    let per_worker = per_worker_mib.max(1);
    let fit = free_mib.saturating_sub(headroom_mib) / per_worker;
    wanted.min(usize::try_from(fit).unwrap_or(usize::MAX))
}

/// Host memory shortfall against the residency floor, independent of the GPU admission floor.
pub fn host_pressure_mib() -> Option<u64> {
    if probe_disabled() {
        return None;
    }
    // Offer caches first, in the final GiB *above* the hard retirement
    // floor. Below that floor the oldest process exits outright.
    let headroom = crate::residency::memory::headroom()?;
    let shortfall = u64::try_from(i128::from(VRAM_HEADROOM_MIB * MIB) - headroom).ok()?;
    (shortfall != 0).then(|| shortfall.div_ceil(MIB))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn fit_keeps_headroom() {
        // 15 GB free, 3 GB per worker, 1 GB headroom: 4 fit.
        assert_eq!(workers_that_fit(8, 15_000, 3_000, 1024), 4);
        assert_eq!(workers_that_fit(2, 15_000, 3_000, 1024), 2);
        assert_eq!(workers_that_fit(3, 900, 512, 1024), 0);
        assert_eq!(workers_that_fit(3, 5_000, 0, 0), 3);
    }

    /// The process struct matches NVML's nvmlProcessInfo_t (v2/v3): 4-byte pid, 8-byte usage,
    /// two 4-byte ids, 24 bytes in all.
    #[test]
    fn process_info_has_nvmls_layout() {
        assert_eq!(std::mem::size_of::<ProcessInfo>(), 24);
        assert_eq!(std::mem::offset_of!(ProcessInfo, used_gpu_memory), 8);
        assert_eq!(std::mem::size_of::<Memory>(), 24);
    }

    /// Switched off, nothing is read and every reading is unknown.
    #[test]
    fn readings_follow_the_backend() {
        match backend() {
            GpuMemoryBackend::None => {
                assert_eq!(query_gpu_memory(), None);
                assert_eq!(process_vram_mib(), None);
            }
            GpuMemoryBackend::Nvml => {
                let memory = query_gpu_memory().expect("NVML reads card memory");
                assert!(
                    memory.total_mib > 0 && memory.free_mib <= memory.total_mib,
                    "{memory:?}"
                );
            }
            #[cfg(all(target_os = "macos", target_arch = "aarch64"))]
            GpuMemoryBackend::AppleUnified => {
                let memory = query_gpu_memory().expect("Mach reads unified memory");
                assert!(
                    memory.total_mib > 0 && memory.free_mib <= memory.total_mib,
                    "{memory:?}"
                );
                let by_pid = process_vram_mib().expect("libproc reads process footprints");
                assert!(by_pid[&std::process::id()] > 0);
            }
        }
    }
}
