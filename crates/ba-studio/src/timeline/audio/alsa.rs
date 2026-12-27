//! ALSA output. The library is opened when playback starts, never linked: `ba` also runs on
//! servers that have no libasound.
use super::{RATE, State};
use libloading::Library;
use std::{
    ffi::{CStr, c_char, c_int, c_long, c_uint, c_ulong, c_void},
    ptr::null_mut,
    sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}},
    thread::JoinHandle,
    time::{Duration, Instant},
};

const CHANNELS: usize = 2;
/// Frames handed over at a time, 10 ms.
const PERIOD: usize = 480;
const LATENCY_US: c_uint = 50_000;
const PLAYBACK: c_int = 0;
const FLOAT: c_int = if cfg!(target_endian = "little") { 14 } else { 15 };
const INTERLEAVED: c_int = 3;

struct Pcm {
    handle: *mut c_void,
    write: unsafe extern "C" fn(*mut c_void, *const c_void, c_ulong) -> c_long,
    delay: unsafe extern "C" fn(*mut c_void, *mut c_long) -> c_int,
    recover: unsafe extern "C" fn(*mut c_void, c_int, c_int) -> c_int,
    close: unsafe extern "C" fn(*mut c_void) -> c_int,
    message: unsafe extern "C" fn(c_int) -> *const c_char,
    // Dropped last: the functions above live in it.
    _library: Library,
}

// SAFETY: ALSA handles may move between threads; only the playback thread uses this one.
unsafe impl Send for Pcm {}

impl Pcm {
    fn open() -> Result<Self, String> {
        // SAFETY: The signatures are libasound's stable ABI (alsa/pcm.h), and every function
        // pointer is stored beside the library that holds it.
        unsafe {
            let library = Library::new("libasound.so.2").map_err(|e| format!("No audio output: {e}"))?;
            macro_rules! symbol {
                ($name:literal) => { *library.get($name).map_err(|e| e.to_string())? };
            }
            let open: unsafe extern "C" fn(*mut *mut c_void, *const c_char, c_int, c_int) -> c_int = symbol!(b"snd_pcm_open\0");
            let set: unsafe extern "C" fn(*mut c_void, c_int, c_int, c_uint, c_uint, c_int, c_uint) -> c_int = symbol!(b"snd_pcm_set_params\0");
            let mut pcm = Self {
                handle: null_mut(),
                write: symbol!(b"snd_pcm_writei\0"),
                delay: symbol!(b"snd_pcm_delay\0"),
                recover: symbol!(b"snd_pcm_recover\0"),
                close: symbol!(b"snd_pcm_close\0"),
                message: symbol!(b"snd_strerror\0"),
                _library: library,
            };
            let status = open(&mut pcm.handle, c"default".as_ptr(), PLAYBACK, 0);
            pcm.check(status)?;
            pcm.check(set(pcm.handle, FLOAT, INTERLEAVED, CHANNELS as c_uint, RATE as c_uint, 1, LATENCY_US))?;
            Ok(pcm)
        }
    }

    fn check(&self, status: c_int) -> Result<(), String> {
        if status >= 0 { return Ok(()); }
        // SAFETY: snd_strerror returns a static string for any code.
        Err(unsafe { CStr::from_ptr((self.message)(status)) }.to_string_lossy().into_owned())
    }

    /// The time until the next frame written is heard.
    fn delay(&self) -> Duration {
        let mut frames = 0;
        // SAFETY: The handle is open and `frames` outlives the call.
        let status = unsafe { (self.delay)(self.handle, &mut frames) };
        Duration::from_secs_f64(if status < 0 { 0. } else { frames.max(0) as f64 / RATE })
    }

    fn write(&self, mut samples: &[f32]) -> Result<(), String> {
        while !samples.is_empty() {
            // SAFETY: `samples` holds that many interleaved frames.
            let written = unsafe {
                (self.write)(self.handle, samples.as_ptr().cast(), (samples.len() / CHANNELS) as c_ulong)
            };
            if written < 0 {
                // SAFETY: The handle is open; recover restarts it after an underrun or suspend.
                self.check(unsafe { (self.recover)(self.handle, written as c_int, 1) })?;
            } else {
                samples = &samples[written as usize * CHANNELS..];
            }
        }
        Ok(())
    }
}

impl Drop for Pcm {
    fn drop(&mut self) {
        if !self.handle.is_null() {
            // SAFETY: The handle is open and never used again.
            unsafe { (self.close)(self.handle) };
        }
    }
}

pub(super) struct Stream {
    stop: Arc<AtomicBool>,
    thread: Option<JoinHandle<()>>,
}

impl Drop for Stream {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

pub(super) fn open(state: &Arc<Mutex<State>>) -> Result<Stream, String> {
    let pcm = Pcm::open()?;
    let stop = Arc::new(AtomicBool::new(false));
    let (stopped, state) = (Arc::clone(&stop), Arc::clone(state));
    let thread = std::thread::Builder::new().name("ba-studio-audio".into()).spawn(move || {
        let mut output = [0f32; PERIOD * CHANNELS];
        while !stopped.load(Ordering::Relaxed) {
            output.fill(0.);
            let play_at = Instant::now() + pcm.delay();
            if let Ok(mut state) = state.try_lock() {
                state.fill(&mut output, CHANNELS, RATE as u32, play_at, |v| v);
            }
            if let Err(error) = pcm.write(&output) {
                if let Ok(mut state) = state.lock() { state.error = Some(error); }
                return;
            }
        }
    }).map_err(|e| e.to_string())?;
    Ok(Stream { stop, thread: Some(thread) })
}
