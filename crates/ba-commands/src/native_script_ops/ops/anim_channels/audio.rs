use super::*;
use std::collections::HashMap;
use std::path::Path;

struct Biquad {
    b: [f32; 3],
    a: [f32; 2],
    x: [f32; 2],
    y: [f32; 2],
}

impl Biquad {
    fn new(rate: u32, cutoff: f32, highpass: bool) -> Self {
        let omega = (std::f64::consts::TAU * f64::from(cutoff) / f64::from(rate)) as f32;
        let (s, c) = omega.sin_cos();
        let alpha = s * 0.5;
        let norm = 1. + alpha;
        let side = (1. + if highpass { c } else { -c }) / (2. * norm);
        let mid = if highpass { (-1. - c) / norm } else { (1. - c) / norm };
        Self { b: [side, mid, side], a: [-2. * c / norm, (1. - alpha) / norm], x: [0.; 2], y: [0.; 2] }
    }

    fn sample(&mut self, x: f32) -> f32 {
        let y = (0. - self.y[0] * self.a[0]) - self.y[1] * self.a[1]
            + x * self.b[0] + self.x[0] * self.b[1] + self.x[1] * self.b[2];
        self.x = [x, self.x[0]];
        self.y = [y, self.y[0]];
        y
    }
}

fn resample_envelope(input: &[f32], rate: u32, frame_rate: f64, mut output: impl FnMut(f32)) {
    let factor = (frame_rate / f64::from(rate)) as f32;
    if factor == 1. {
        input.iter().copied().for_each(output);
        return;
    }

    // Audaspace requests one second of destination samples at a time. Its
    // single-precision phase carries the last two source samples between reads.
    let chunk = (frame_rate as usize).max(1);
    let mut read = 0;
    let mut first = true;
    let mut phase = 1. - 1. / factor;
    loop {
        let prefix = if first { 1 } else { 2 };
        let need = ((chunk as f32 / factor + phase).ceil() as usize).saturating_sub(prefix - 1);
        let len = need.min(input.len() - read);
        if first && len == 0 { break; }
        let count = if len == need { chunk }
            else { (((len + prefix - 1) as f32 - phase) * factor).floor() as usize };
        if count == 0 { break; }

        let at = |slot: usize| {
            let index = read + slot;
            if index < prefix { 0. } else { input[(index - prefix).min(read + len - 1)] }
        };
        let mut position = 0.;
        for i in 1..=count {
            position = i as f32 / factor + phase;
            let lo = position.floor();
            let low = at(lo as usize);
            let high = at(position.ceil() as usize);
            output(low + (position - lo) * (high - low));
        }

        read += len;
        if len < need { break; }
        first = false;
        phase = if position == position.floor() { 1. } else { position - position.floor() };
    }
}

fn fps(raw: ba_blend::Value<'_>) -> Rna<f64> {
    let fps = raw.int("r.frs_sec") as f64 / f64::from(raw.float("r.frs_sec_base"));
    if !fps.is_finite() || fps <= 0. { return Err(ShimError::value("invalid scene frame rate")); }
    Ok(fps)
}

fn source(run: &Run<'_>, path: &str) -> Rna<Vec<u8>> {
    let missing = || ShimError::value(format!("Error: File not found '{path}'"));
    if path.is_empty() { return Err(missing()); }
    let resolved;
    let path = if let Some(relative) = path.strip_prefix("//") {
        let file = run.engine.file_path();
        let parent = Path::new(&file).parent().filter(|p| !p.as_os_str().is_empty()).ok_or_else(|| ShimError::missing("relative sound path requires a saved blend file"))?;
        resolved = parent.join(relative);
        resolved.to_str().ok_or_else(|| ShimError::value("sound path isn't UTF-8"))?
    } else { path };
    run.jail.read_bytes("animation_audio", path, 0, None, u64::MAX, u64::MAX).map_err(|e| {
        if e.code == ba_protocol::ErrorCode::NotFound || e.message.ends_with(" is not a file") {
            missing()
        } else { ShimError::invalid(e.to_string()) }
    })
}

pub(super) fn bake(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let filepath = operator_string(k, "filepath", "")?;
    if t.invoked() && filepath.is_empty() {
        let (Some(area), Some(region)) = (t.area, t.region) else { return Ok(CANCELLED); };
        run.engine.editor_bake_sound_picker(area, region, k.clone());
        return Ok("RUNNING_MODAL");
    }
    let scene = t.scene(run.engine)?;
    let space = require_space::<SPACE_GRAPH>(run.engine, t)?;
    let raw = run.engine.value(scene)?;
    let start = raw.int("r.cfra") as i32;
    let frame_rate = fps(raw)?;
    let mut curves = editor_curves(run.engine, t, space, SPACE_GRAPH, true)?;
    curves.retain(|&c| curve_selected(run.engine, c).unwrap_or(false));
    let bytes = source(run, filepath)?;
    let (rate, mut pcm) = ba_edit::decode_source_audio_sum(&bytes)
        .map_err(|_| ShimError::value("Error: Unsupported audio format"))?;
    let low = number(k, "low", 0.)?.clamp(0., 100000.);
    let high = number(k, "high", 100000.)?.clamp(0., 100000.);
    let attack = number(k, "attack", 0.005)?.clamp(0., 2.);
    let release = number(k, "release", 0.2)?.clamp(0., 5.);
    let threshold = number(k, "threshold", 0.)?.clamp(0., 1.);
    let square = operator_bool(k, "use_square", false)?;
    let square_threshold = number(k, "sthreshold", 0.1)?.clamp(0., 1.);
    let accumulate = operator_bool(k, "use_accumulate", false)?;
    let additive = operator_bool(k, "use_additive", false)?;
    let mut lowpass = (high < rate as f32).then(|| Biquad::new(rate, high, false));
    let mut highpass = (low > 0.).then(|| Biquad::new(rate, low, true));
    let coeff = |time| 0.1_f32.powf(1. / (rate as f32 * time));
    let coefficients = [coeff(release), coeff(attack)];
    if curves.is_empty() { return Ok(FINISHED); }
    let n = pcm.len();
    let mut prev = 0.;
    for sample in &mut pcm {
        let mut amp = *sample;
        if let Some(filter) = &mut lowpass { amp = filter.sample(amp); }
        if let Some(filter) = &mut highpass { amp = filter.sample(amp); }
        amp = amp.abs();
        if amp < threshold { amp = 0.; }
        prev = coefficients[usize::from(amp > prev)] * (prev - amp) + amp;
        *sample = prev;
    }
    let mut samples = Vec::with_capacity((n as f64 * frame_rate / f64::from(rate)).ceil() as usize);
    let mut total = 0.;
    let mut last = 0.;
    resample_envelope(&pcm, rate, frame_rate, |mut value| {
        if square { value = if value >= square_threshold { 1. } else if value <= -square_threshold { -1. } else { 0. }; }
        if accumulate {
            if additive { total = total + value - last; }
            if value > last { total += value - last; }
        } else if additive { total += value; }
        samples.push(if accumulate || additive { total } else { value });
        last = value;
    });
    if !samples.is_empty() { run.engine.editor_sound_to_samples(&curves, start, &samples)?; }
    Ok(FINISHED)
}

pub(super) fn speaker_strip(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(run.engine)?;
    let raw = run.engine.value(scene)?;
    let start = raw.int("r.cfra") as f32;
    let frame_rate = fps(raw)?;
    let mut lengths = HashMap::new();
    for (ad, track) in nla_edit_tracks(run.engine, t)? {
        let track_record = run.engine.value(track)?;
        if track_record.int("flag") & 2 == 0 { continue; }
        let Some(object) = track_record.file().get(track.owner()).filter(|v| v.ty() == "Object" && v.int("type") == 12) else { continue; };
        let Some(speaker) = object.follow("data").filter(|v| v.ty() == "Speaker") else { continue; };
        let duration = if let Some(sound) = speaker.follow("sound") {
            if let Some(&duration) = lengths.get(&sound.old()) { duration }
            else {
                let decoded = if let Some(data) = sound.follow("packedfile").and_then(|p| p.data("data").and_then(|bytes| bytes.get(..p.int("size").max(0) as usize))) {
                    ba_edit::decode_source_audio_stereo(data)
                } else {
                    let path = sound.string("filepath");
                    let bytes = source(run, path)?;
                    ba_edit::decode_source_audio_stereo(&bytes)
                };
                let duration = decoded.map_or(0., |(rate, _, pcm)| (pcm.len() as f64 / (2. * f64::from(rate)) * frame_rate).ceil() as f32);
                lengths.insert(sound.old(), duration);
                duration
            }
        } else { 10. };
        run.engine.editor_nla_add_sound_strip(ad, track, start, duration)?;
    }
    Ok(FINISHED)
}
