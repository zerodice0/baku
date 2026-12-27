//! Audio kernels used by the native Blender timeline.
use anyhow::{Context, Result, ensure};
use libloading::Library;
use rustfft::{FftPlanner, num_complex::Complex32 as C};
use std::{ffi::c_void, sync::LazyLock};

/// Apply Audaspace's minimum-phase graphic equalizer (20 Hz bins starting at DC).
pub fn equalize(samples: &[f32], hz: u32, channels: usize, db: &[f32; 1000]) -> Vec<f32> {
    const N: usize = 2048;
    const CEP: usize = 524288;
    let mut planner = FftPlanner::<f32>::new();
    let mut response = vec![C::ZERO; N];
    for i in 0..N / 2 - 1 {
        let f = i as f32 * hz as f32 / N as f32;
        let gain = 10_f32.powf(db[((f / 20.) as usize).min(db.len() - 1)] / 10.);
        let phase = -(N as f32 - 1.) * std::f32::consts::PI * f / hz as f32;
        response[i] = C::from_polar(gain, phase);
        if i != 0 {
            response[N - i] = response[i].conj();
        }
    }
    planner.plan_fft_inverse(N).process(&mut response);
    let mut cepstrum = vec![C::ZERO; CEP];
    for (i, (dst, src)) in cepstrum.iter_mut().zip(response).enumerate() {
        let hamming = 0.54 - 0.46 * (std::f32::consts::TAU * i as f32 / (N - 1) as f32).cos();
        dst.re = src.re * hamming / N as f32;
    }
    let forward = planner.plan_fft_forward(CEP);
    let inverse = planner.plan_fft_inverse(CEP);
    forward.process(&mut cepstrum);
    for x in &mut cepstrum {
        *x = C::new(0.5 * x.norm().max(1e-7).ln(), 0.);
    }
    inverse.process(&mut cepstrum);
    cepstrum[0] = C::new(cepstrum[0].re / CEP as f32, 0.);
    for x in &mut cepstrum[1..N / 2] {
        *x = C::new(x.re * 2. / CEP as f32, 0.);
    }
    cepstrum[N / 2..].fill(C::ZERO);
    forward.process(&mut cepstrum);
    for x in &mut cepstrum {
        *x = x.exp();
    }
    inverse.process(&mut cepstrum);

    // Overlap-add the causal 1024-tap response without a second copy of the stem.
    const BLOCK: usize = 2048;
    const FFT: usize = 4096;
    let forward = planner.plan_fft_forward(FFT);
    let inverse = planner.plan_fft_inverse(FFT);
    let mut filter = vec![C::ZERO; FFT];
    for (x, k) in filter[..N / 2].iter_mut().zip(&cepstrum) {
        x.re = k.re / (CEP * FFT) as f32;
    }
    forward.process(&mut filter);
    let mut work = vec![C::ZERO; FFT];
    let mut out = vec![0.; samples.len() + (N / 2 - 1) * channels];
    for (i, block) in samples.chunks(BLOCK * channels).enumerate() {
        for channel in (0..channels).step_by(2) {
            let paired = channel + 1 < channels;
            work.fill(C::ZERO);
            for (c, p) in work.iter_mut().zip(block.chunks_exact(channels)) {
                *c = C::new(p[channel], if paired { p[channel + 1] } else { 0. });
            }
            forward.process(&mut work);
            for (x, &k) in work.iter_mut().zip(&filter) {
                *x *= k;
            }
            inverse.process(&mut work);
            for (p, c) in out[i * BLOCK * channels..]
                .chunks_exact_mut(channels)
                .zip(&work[..block.len() / channels + N / 2 - 1])
            {
                p[channel] += c.re;
                if paired { p[channel + 1] += c.im; }
            }
        }
    }
    out
}

/// Apply the dry/wet echo while retaining the unmixed feedback signal.
pub fn echo(samples: &mut [f32], hz: u32, channels: usize, delay: f32, feedback: f32, mix: f32) {
    let skip = (delay * hz as f32) as usize * channels;
    if skip == 0 || skip >= samples.len() || feedback == 0. || mix == 0. {
        return;
    }
    let mut history = samples[..skip].to_vec();
    let mut index = 0;
    for x in &mut samples[skip..] {
        let wet = feedback * history[index];
        history[index] = *x + wet;
        *x = *x * (1. - mix) + history[index] * mix;
        index += 1;
        if index == skip {
            index = 0;
        }
    }
}

type State = *mut c_void;
type Format = u32;
struct RubberBand {
    _lib: Library,
    new: unsafe extern "C" fn(Format, Format, i32, f64, f64) -> State,
    delete: unsafe extern "C" fn(State),
    time_ratio: unsafe extern "C" fn(State, f64),
    pad: unsafe extern "C" fn(State) -> u32,
    latency: unsafe extern "C" fn(State) -> u32,
    required: unsafe extern "C" fn(State) -> u32,
    process: unsafe extern "C" fn(State, *const *const f32, u32, i32),
    available: unsafe extern "C" fn(State) -> i32,
    retrieve: unsafe extern "C" fn(State, *const *mut f32, u32) -> u32,
}
impl RubberBand {
    fn load() -> Result<Self> {
        let lib = [
            "librubberband.so.3",
            "librubberband.so",
            "librubberband.3.dylib",
            "librubberband.dylib",
            "rubberband.dll",
            "librubberband.dll",
        ]
        .into_iter()
        .find_map(|p| unsafe { Library::new(p).ok() })
        .context("Rubber Band 3 is not installed")?;
        macro_rules! symbol {
            ($name:literal) => {
                unsafe { *lib.get(concat!("rubberband_", $name, "\0").as_bytes())? }
            };
        }
        Ok(Self {
            new: symbol!("new"),
            delete: symbol!("delete"),
            time_ratio: symbol!("set_time_ratio"),
            pad: symbol!("get_preferred_start_pad"),
            latency: symbol!("get_start_delay"),
            required: symbol!("get_samples_required"),
            process: symbol!("process"),
            available: symbol!("available"),
            retrieve: symbol!("retrieve"),
            _lib: lib,
        })
    }
}
struct Stretcher<'a>(&'a RubberBand, State);
impl Drop for Stretcher<'_> {
    fn drop(&mut self) {
        unsafe { (self.0.delete)(self.1) }
    }
}

/// Time-stretch or shift pitch at reader block boundaries in the native channel layout.
pub fn stretch_reads(
    samples: &[f32],
    length: usize,
    rate: u32,
    channels: usize,
    pitch: f64,
    quality: i64,
    preserve_formant: bool,
    mut read: impl FnMut(usize) -> (f64, usize),
    cancelled: &dyn Fn() -> bool,
) -> Result<Vec<f32>> {
    static API: LazyLock<Result<RubberBand>> = LazyLock::new(RubberBand::load);
    let api = API
        .as_ref()
        .map_err(|e| anyhow::anyhow!("{e:#}"))?;
    let options = 1
        | 0x20000000
        | 0x10000000
        | match quality {
            1 => 0x00100000,
            2 => 0x04000000,
            _ => 0x02000000,
        }
        | if preserve_formant { 0x01000000 } else { 0 };
    let clamp = |x: f64| x.clamp(1. / 256., 256.);
    ensure!((1..=8).contains(&channels) && samples.len().is_multiple_of(channels), "invalid stretch channel layout");
    let initial = read(0);
    let state = unsafe { (api.new)(rate, channels as u32, options, clamp(initial.0), clamp(pitch)) };
    ensure!(!state.is_null(), "Rubber Band returned no stretcher");
    let _guard = Stretcher(api, state);
    let pad = unsafe { (api.pad)(state) } as usize;
    let mut drop = unsafe { (api.latency)(state) } as usize;
    let mut buffers = (0..channels).map(|_| Vec::<f32>::new()).collect::<Vec<_>>();
    if pad > 0 {
        buffers[0].resize(pad, 0.);
        let silence = [buffers[0].as_ptr(); 8];
        unsafe { (api.process)(state, silence.as_ptr(), pad as u32, 0) };
    }
    let mut out = Vec::with_capacity(length * channels);
    let mut input = 0;
    let mut stalls = 0;
    let mut end = initial.1.max(1).min(length);
    let mut eof = false;
    while out.len() / channels < length {
        ensure!(!cancelled(), "audio request cancelled");
        let pos = out.len() / channels;
        if pos == end {
            let (ratio, count) = read(pos);
            unsafe { (api.time_ratio)(state, clamp(ratio)) };
            end = pos.saturating_add(count.max(1)).min(length);
        }
        let request = unsafe { (api.required)(state) } as usize;
        let mut available = unsafe { (api.available)(state) };
        if request != 0 && !eof {
            let n = request.min(samples.len() / channels - input);
            eof = n < request;
            let mut pointers = [std::ptr::null(); 8];
            if channels == 1 {
                pointers[0] = samples[input..].as_ptr();
            } else {
                for (i, buffer) in buffers.iter_mut().enumerate() {
                    buffer.clear();
                    buffer.extend(samples[input * channels..(input + n) * channels].chunks_exact(channels).map(|row| row[i]));
                    pointers[i] = buffer.as_ptr();
                }
            }
            input += n;
            unsafe { (api.process)(state, pointers.as_ptr(), n as u32, i32::from(eof)) };
            available = unsafe { (api.available)(state) };
        }
        if available < 0 {
            break;
        }
        if available == 0 {
            stalls = if request == 0 || eof {
                stalls + 1
            } else {
                0
            };
            if stalls > 8 {
                break;
            }
            continue;
        }
        stalls = 0;
        let n = (available as usize).min(if drop != 0 {
            drop
        } else {
            end - pos
        });
        let mut pointers = [std::ptr::null_mut(); 8];
        for (ptr, buffer) in pointers.iter_mut().zip(&mut buffers) {
            buffer.resize(n, 0.);
            *ptr = buffer.as_mut_ptr();
        }
        let fetched = unsafe { (api.retrieve)(state, pointers.as_ptr(), n as u32) } as usize;
        if fetched == 0 {
            break;
        }
        if drop > 0 {
            drop -= fetched;
        } else {
            for i in 0..fetched {
                out.extend(buffers.iter().map(|buffer| buffer[i]));
            }
        }
    }
    out.resize(length * channels, 0.);
    Ok(out)
}
