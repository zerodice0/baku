use super::*;
use rustfft::{Fft, FftPlanner, num_complex::Complex32};
use std::{borrow::Cow, io::Read, path::Path, sync::Arc};

struct Spectrum {
    rate: f32,
    channels: usize,
    samples: Vec<f32>,
    weights: Vec<f32>,
    gain: f32,
    fft: Arc<dyn Fft<f32>>,
    scratch: Vec<Complex32>,
    buffer: Vec<Complex32>,
    windows: HashMap<(usize, usize), Vec<f32>>,
}

fn spline([a, b, c, d]: [f32; 4], t: f32) -> f32 {
    let t2 = t * t;
    let t3 = t2 * t;
    let u = 1.0 - t;
    (u * u * u / 6.0) * a + ((3.0 * t3 - 6.0 * t2 + 4.0) / 6.0) * b
        + ((-3.0 * t3 + 3.0 * t2 + 3.0 * t + 1.0) / 6.0) * c + (t3 / 6.0) * d
}

impl Spectrum {
    fn new(rate: u32, channels: usize, samples: Vec<f32>, width: usize, function: i32) -> Self {
        let weights: Vec<f32> = (0..width).map(|i| {
            let t = std::f32::consts::TAU * i as f32 / (width - 1) as f32;
            match function {
                0 => 0.5 - 0.5 * t.cos(),
                1 => 0.54 - 0.46 * t.cos(),
                2 => 0.42 - 0.5 * t.cos() + 0.08 * (2.0 * t).cos(),
                _ => 1.0,
            }
        }).collect();
        let gain = weights.iter().sum::<f32>().recip();
        let fft = FftPlanner::new().plan_fft_forward(width);
        let scratch = vec![Complex32::default(); fft.get_inplace_scratch_len()];
        Self { rate: rate as f32, channels, samples, weights, gain, fft, scratch,
            buffer: vec![Complex32::default(); width], windows: HashMap::new() }
    }

    fn sample(&mut self, time: f32, channel: Option<usize>, low: f32, high: f32) -> f32 {
        if low >= high || self.samples.is_empty() || channel.is_some_and(|i| i >= self.channels) { return 0.0; }
        let width = self.weights.len();
        let stride = width / 8;
        let count = (self.samples.len() / self.channels).div_ceil(stride);
        let factor = width as f32 / self.rate;
        let x = ((time * self.rate - (width / 2) as f32) / stride as f32).max(0.0);
        let t = x.fract();
        let index = x as usize;
        let window_indices = [index.saturating_sub(1), index, index.saturating_add(1), index.saturating_add(2)];
        let values = window_indices.map(|index| {
            let index = index.min(count - 1);
            let key = (index, channel.unwrap_or(self.channels));
            let spectrum = self.windows.entry(key).or_insert_with(|| {
                let first = index * stride * self.channels;
                let samples = self.samples[first..].chunks_exact(self.channels);
                self.buffer.fill(Complex32::default());
                for ((sample, &weight), out) in samples.zip(&self.weights).zip(&mut self.buffer) {
                    let pcm = channel.map_or_else(|| sample.iter().sum::<f32>() / self.channels as f32, |i| sample[i]);
                    out.re = pcm * weight;
                }
                self.fft.process_with_scratch(&mut self.buffer, &mut self.scratch);
                let mut cumulative = Vec::with_capacity(width / 2 + 1);
                let mut sum = 0.0;
                for &x in &self.buffer[..width / 2] {
                    cumulative.push(sum);
                    sum += x.norm() * self.gain;
                }
                cumulative.push(sum);
                cumulative
            });
            let cumulative = |hz: f32| {
                let x = hz * factor;
                let max = spectrum.len() - 1;
                let i = (x.floor() as usize).min(max);
                let indices = [i.saturating_sub(1), i, (i + 1).min(max), (i + 2).min(max)];
                spline(indices.map(|k| spectrum[k]), x - x.floor())
            };
            cumulative(high) - cumulative(low)
        });
        spline(values, t)
    }
}

fn sound_bytes<'a>(sound: ba_blend::Value<'a>, dir: Option<&Path>) -> Result<Cow<'a, [u8]>> {
    if let Some(packed) = sound.follow("packedfile") {
        let length = usize::try_from(packed.int("size"))?;
        return Ok(Cow::Borrowed(packed.data("data").and_then(|data| data.get(..length)).context("invalid packed sound")?));
    }
    ensure!(super::super::external_reads_allowed(), "external sound access is disabled in file scripts");
    let path = sound.string("filepath").replace('\\', "/");
    let candidate = if let Some(relative) = path.strip_prefix("//") {
        dir.context("missing sound directory")?.join(relative)
    } else if Path::new(&path).is_absolute() { path.into() }
    else { dir.context("missing sound directory")?.join(path) };
    let resolved = crate::blend_bridge::external_path(&candidate)?.canonicalize()?;
    let base = sound.file().root_bound().or(dir);
    ensure!(base.is_none_or(|base| resolved.starts_with(base)), "sound outside document");
    let mut bytes = Vec::new();
    crate::blend_bridge::external_open(resolved)?.read_to_end(&mut bytes)?;
    Ok(Cow::Owned(bytes))
}

impl Interp<'_, '_> {
    pub(super) fn sample_sound(&mut self, frame: &Rc<Frame>, index: usize, out: &Socket) -> Result<Value> {
        let node = &frame.tree.nodes[index];
        let Value::Sound(old) = self.input(frame, index, find_input(node, &["Sound"])?)? else { bail!("expected a sound input"); };
        let Some(sound) = self.file.get(old) else { return default_value(out); };
        let directory = self.context.and_then(|context| context.simzone_dir);
        let Ok(bytes) = sound_bytes(sound, directory) else { return default_value(out); };
        let Ok((rate, channels, samples)) = ba_edit::decode_source_audio_layout(&bytes) else { return default_value(out); };
        if rate == 0 || channels == 0 || samples.len() < channels { return default_value(out); }
        charge(self.remaining, samples.len())?;
        let width = match self.int_input(frame, index, "FFT Size")? {
            n @ (128 | 256 | 512 | 1024 | 2048 | 4096 | 8192 | 16384 | 32768) => n as usize,
            _ => 4096,
        };
        let window = self.int_input(frame, index, "Window Function")?;
        let args = ["Time", "All Channels", "Channel", "Low", "High"].map(|name| self.field(frame, index, &[name]));
        let [time, all, channel, low, high] = args;
        let storage = RefCell::new(Spectrum::new(rate, channels, samples, width, window));
        Ok(Value::Field(gn_math::map_field(Kind::Float, vec![time?, all?, channel?, low?, high?], move |data, n| {
            let (time, low, high) = (floats(&data[0])?, floats(&data[3])?, floats(&data[4])?);
            let Data::Bool(all) = &*data[1] else { bail!("expected channel mixing flags"); };
            let channel = gn_math::ints(&data[2])?;
            let mut storage = storage.borrow_mut();
            Ok(Data::Float((0..n).map(|i| {
                let channel = (!all[i]).then_some(channel[i] as usize);
                storage.sample(time[i], channel, low[i], high[i])
            }).collect()))
        })))
    }
}
