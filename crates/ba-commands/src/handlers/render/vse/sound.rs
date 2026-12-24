use super::*;
use ba_edit::mix::{MixState, Stem, mix_block};
use ba_edit::vse_audio;
use std::collections::BTreeMap;

pub(in crate::handlers::render) fn mix(
    e: &NativeEngine,
    frames: &[i32],
    rate: (i32, f32),
    samples: usize,
) -> anyhow::Result<Option<Vec<f32>>> {
    let scene = e.value(e.active_scene()?)?;
    let mut mix = Audio {
        path: PathBuf::from(e.file_path()),
        decoded: BTreeMap::new(),
        nested: BTreeMap::new(),
        active: Vec::new(),
    };
    mix.scene(
        scene,
        frames,
        f64::from(rate.0) / f64::from(rate.1),
        samples,
    )
}

type Pcm = Arc<Vec<f32>>;
struct Audio {
    path: PathBuf,
    decoded: BTreeMap<PathBuf, anyhow::Result<Pcm>>,
    nested: BTreeMap<u64, Option<Pcm>>,
    active: Vec<u64>,
}

impl Audio {
    fn scene(
        &mut self,
        scene: Record<'_>,
        frames: &[i32],
        output_rate: f64,
        samples: usize,
    ) -> anyhow::Result<Option<Vec<f32>>> {
        use anyhow::ensure;
        let Some(ed) = scene.follow("ed") else {
            return Ok(None);
        };
        let timeline_rate = fps(scene);
        if scene.int("audio.flag") & 1 != 0 {
            return Ok(None);
        }
        ensure!(
            self.active.len() < 32 && !self.active.contains(&scene.old()),
            "cyclic or excessive scene audio nesting"
        );
        self.active.push(scene.old());
        let out = self.render_scene(ed, scene, frames, timeline_rate, output_rate, samples);
        self.active.pop();
        out
    }
    fn render_scene(
        &mut self,
        ed: Record<'_>,
        scene: Record<'_>,
        frames: &[i32],
        timeline_rate: f64,
        output_rate: f64,
        samples: usize,
    ) -> anyhow::Result<Option<Vec<f32>>> {
        use anyhow::ensure;
        let mut found = Vec::new();
        if let (Some(&lo), Some(&hi)) = (frames.first(), frames.last()) {
            find(ed, scene, lo, hi.saturating_add(1), &mut found, 0);
        }
        if found.is_empty() {
            return Ok(None);
        }
        ensure!(samples <= 48_000 * 3600, "sequencer audio exceeds one hour");
        let mut animation = BTreeMap::new();
        let mut stems = Vec::new();
        let mut assets = BTreeMap::new();
        for (s, meta, l, r) in found {
            let label = |problem: &str| {
                format!("Scene '{}' strip '{}': {problem}", scene.id_name(), name(s))
            };
            if s.int("streamindex") != 0 {
                passes::warn(label("non-default audio stream is not evaluated"));
                continue;
            }
            let pcm = if s.int("type") == 2 {
                if s.int("flag") & (1 << 30) == 0 {
                    continue;
                }
                let Some(source) = s.follow("scene") else {
                    passes::warn(label("source scene is missing"));
                    continue;
                };
                match self.child(source) {
                    Ok(Some(pcm)) => pcm,
                    Ok(None) => continue,
                    Err(e) => {
                        passes::warn(label(&format!("nested audio: {e:#}")));
                        continue;
                    }
                }
            } else {
                let Some(sound) = s.follow("sound") else {
                    passes::warn(label("missing audio ID"));
                    continue;
                };
                let path = media_path(&self.path, sound.string("filepath"));
                match self.decoded.entry(path.clone()).or_insert_with(|| {
                    ensure!(
                        std::fs::metadata(&path)?.len() <= 512 << 20,
                        "sound file exceeds 512 MiB"
                    );
                    ba_edit::decode_audio_48k_stereo(&path).map(Arc::new)
                }) {
                    Ok(pcm) => Arc::clone(pcm),
                    Err(e) => {
                        passes::warn(label(&format!("audio: {e:#}")));
                        continue;
                    }
                }
            };
            let lo = frames.partition_point(|&n| n < l);
            let hi = frames.partition_point(|&n| n < r);
            let sample_at =
                |index| ((index as f64 / output_rate * 48000.0).round() as usize).min(samples);
            let begin = sample_at(lo);
            let end = sample_at(hi);
            if begin >= end {
                continue;
            }
            let path = strip_path(s);
            let (volume, pan) = (format!("{path}.volume"), format!("{path}.pan"));
            let mut pcm = modulate(pcm, s, &label);
            let mut corrected = false;
            let base_speed = ba_core::dom::vse::rate(s, timeline_rate);
            if s.int("type") == 4
                && s.int("flag") & (1 << 31) != 0
                && (base_speed != 1.0 || s.int("retiming_keys_num") > 0)
            {
                let speed = |frame| {
                    (audio_frame(s, timeline_rate, frame + 1.)
                        - audio_frame(s, timeline_rate, frame))
                    .abs()
                };
                let start = f64::from(s.float("start"));
                let content = ba_core::dom::vse::content_length(s, timeline_rate).max(1);
                let length = ((f64::from(content) * 48000. / timeline_rate).ceil() as usize)
                    .min(48000 * 3600);
                match vse_audio::stretch(&pcm, length, 1., 0, false, |offset| {
                    let at = start + (offset as f64 * timeline_rate / 48000.).floor();
                    let rate = speed(at);
                    if rate > f64::EPSILON {
                        rate.recip()
                    } else {
                        1.
                    }
                }) {
                    Ok(out) => {
                        pcm = Arc::new(out);
                        corrected = true;
                    }
                    Err(e) => passes::warn(label(&format!("pitch correction: {e:#}"))),
                }
            }
            let mvol = meta.map(|m| format!("{}.volume", strip_path(m)));
            let mut out = vec![0.0; 2 * (end - begin)];
            let animated = scene.ptr("adt") != 0;
            let offset = if let Some(child) = s.follow("scene") {
                // A child audio sequence uses absolute time. Top-level scene strips
                // seek to the child's start; meta bounds use only the strip offset.
                let start = child.int("r.sfra") as f64;
                start / fps(child)
                    - if meta.is_none() {
                        start / timeline_rate
                    } else {
                        0.
                    }
            } else {
                let f = s
                    .follow("sound")
                    .and_then(|sound| sound.field("offset_time"))
                    .and_then(|d| d.bytes().try_into().ok())
                    .map(f64::from_le_bytes)
                    .unwrap_or(0.0);
                f + f64::from(s.float("sound_offset"))
            };
            let mut gain = s.float("volume");
            let mut ramp = [gain; 2];
            let mut balance = [1.; 2];
            let mut segment_start = begin;
            let mut segment_end = begin;
            for i in lo..hi {
                let at = frames[i];
                let next = frames.get(i + 1).copied().unwrap_or(at.saturating_add(1));
                let x0 = sample_at(i);
                let x1 = sample_at(i + 1);
                for q in x0..x1 {
                    if q == segment_end {
                        // Blender updates the audio sequence when each video frame is rendered.
                        // AAC reads 1024 samples at a time; overlapping the next video frame
                        // does not expose its animation until the following audio read.
                        let packet_start = q / 1024 * 1024;
                        let available = (((packet_start as f64 + 0.5) * output_rate / 48000.0)
                            .ceil() as usize)
                            .saturating_sub(1)
                            .min(i);
                        let frame = frames[available];
                        let action = animated.then(|| {
                            animation
                                .entry(frame)
                                .or_insert_with(|| scene_action(scene, frame as f32))
                        });
                        let property = |path, field| {
                            action
                                .as_ref()
                                .map_or_else(|| s.float(field), |a| scalar(a, path, s, field))
                        };
                        let meta_gain = meta.zip(mvol.as_deref()).map_or(1., |(m, path)| {
                            action
                                .as_ref()
                                .map_or_else(|| m.float("volume"), |a| scalar(a, path, m, "volume"))
                        });
                        let target = (property(&volume, "volume") * meta_gain).max(0.);
                        ramp = [if q == begin { target } else { gain }, target];
                        gain = target;
                        let pan = property(&pan, "pan").clamp(-1., 1.);
                        balance = [1. - pan.max(0.), 1. + pan.min(0.)];
                        segment_start = q;
                        segment_end = x1.min(packet_start + 1024);
                    }
                    let f = (q - x0) as f32 / (x1 - x0).max(1) as f32;
                    let t = f64::from(at) + f64::from(f) * f64::from(next - at)
                        - offset * timeline_rate;
                    if t < f64::from(s.float("start")) {
                        continue;
                    }
                    let position = if corrected {
                        t - f64::from(s.float("start"))
                    } else {
                        audio_frame(s, timeline_rate, t)
                    } * 48000.0
                        / timeline_rate;
                    if position < 0.0 || position >= ((pcm.len() / 2) as f64) {
                        continue;
                    }
                    let n = position.floor() as usize;
                    let frac = position.fract() as f32;
                    let t = (q - segment_start) as f32 / (segment_end - segment_start) as f32;
                    let g = ramp[0] + (ramp[1] - ramp[0]) * t;
                    for (c, balance) in balance.into_iter().enumerate() {
                        let a = pcm[n * 2 + c];
                        let b = pcm.get(n * 2 + 2 + c).copied().unwrap_or(0.0);
                        out[(q - begin) * 2 + c] = (a + (b - a) * frac) * g * balance;
                    }
                }
            }
            let id = format!("{:016x}", s.old());
            stems.push(Stem {
                id: id.clone(),
                at: begin as i64,
                samples: (end - begin) as u64,
                ..Stem::default()
            });
            assets.insert(id, out);
        }
        let mut state = MixState::default();
        let mut mixed = Vec::with_capacity(
            samples
                .checked_mul(2)
                .ok_or_else(|| anyhow::anyhow!("audio size overflow"))?,
        );
        for start in (0..samples).step_by(16384) {
            let block = mix_block(
                &stems,
                &assets,
                start as u64,
                (samples - start).min(16384),
                &mut state,
            )?;
            let volume = scene.float("audio.volume");
            mixed.extend(block.pcm.into_iter().map(|x| (x * volume).clamp(-1.0, 1.0)));
        }
        Ok(Some(mixed))
    }

    fn child(&mut self, source: Record<'_>) -> anyhow::Result<Option<Pcm>> {
        if let Some(pcm) = self.nested.get(&source.old()) {
            return Ok(pcm.clone());
        }
        let start = source.int("r.sfra") as i32;
        let end = source.int("r.efra") as i32;
        let rate = fps(source);
        let count = i64::from(end) - i64::from(start) + 1;
        let samples = (count as f64 / rate * 48000.).round() as usize;
        anyhow::ensure!(
            count > 0 && samples <= 48_000 * 3600,
            "invalid nested scene audio range"
        );
        let frames = (start..=end).collect::<Vec<_>>();
        let pcm = self.scene(source, &frames, rate, samples)?.map(Arc::new);
        self.nested.insert(source.old(), pcm.clone());
        Ok(pcm)
    }
}

fn modulate(mut pcm: Pcm, s: Record<'_>, label: &impl Fn(&str) -> String) -> Pcm {
    for md in s
        .list("modifiers")
        .filter(|m| m.int("modifier.flag") & 1 == 0)
    {
        let kind = md.int("modifier.type");
        match kind {
            8 => {
                let mut db = [0.; 1000];
                for band in md.list("graphics") {
                    let xmin = band.float("curve_mapping.curr.xmin");
                    let xmax = band.float("curve_mapping.curr.xmax");
                    let Some(curve) = band
                        .field("curve_mapping")
                        .and_then(|m| super::super::compositor::Curve::mapping(m, 0))
                    else {
                        continue;
                    };
                    let l = ((xmin / 20.).ceil() as usize).min(db.len());
                    let r = (((xmax / 20.).floor() as usize).saturating_add(1)).min(db.len());
                    if l >= r {
                        continue;
                    }
                    for (i, gain) in db.iter_mut().enumerate().take(r).skip(l) {
                        *gain = curve.eval(i as f32 * 20.).clamp(-35., 35.);
                    }
                    if l > 2 {
                        db[l - 1] = 0.5 * (db[l] + db[l - 1]);
                    }
                    if r < db.len() {
                        db[r] = 0.5 * (db[r] + db[r - 1]);
                    }
                }
                if db.iter().any(|&v| v != 0.) {
                    pcm = Arc::new(vse_audio::equalize(&pcm, &db));
                }
            }
            10 => {
                let ratio = if md.int("mode") == 1 {
                    f64::from(md.float("ratio")).clamp(1. / 256., 256.)
                } else {
                    2.0_f64
                        .powf((md.int("semitones") as f64 + md.int("cents") as f64 / 100.0) / 12.0)
                };
                if ratio == 1. {
                    continue;
                }
                match vse_audio::stretch(
                    &pcm,
                    pcm.len() / 2,
                    ratio,
                    md.int("quality"),
                    md.int("preserve_formant") != 0,
                    |_| 1.,
                ) {
                    Ok(out) => pcm = Arc::new(out),
                    Err(e) => passes::warn(label(&format!(
                        "modifier '{}': {e:#}",
                        md.string("modifier.name")
                    ))),
                }
            }
            11 => {
                let delay = md.float("delay").clamp(0., 10.);
                let feedback = md.float("feedback").clamp(0., 1.);
                let mix = md.float("mix").clamp(0., 1.);
                if delay > 0. && feedback > 0. && mix > 0. {
                    vse_audio::echo(Arc::make_mut(&mut pcm).as_mut_slice(), delay, feedback, mix);
                }
            }
            _ => passes::warn(label(&format!(
                "audio modifier '{}' is preserved but not evaluated",
                md.string("modifier.name"),
            ))),
        }
    }
    pcm
}

fn audio_frame(s: Record<'_>, fps: f64, t: f64) -> f64 {
    if s.int("retiming_keys_num") == 0 {
        // Unlike video, audio must run through the last source frame at sample precision.
        let start = f64::from(s.float("start"));
        (t - start) * ba_core::dom::vse::rate(s, fps) + s.int("anim_startofs") as f64
    } else {
        source_frame(s, fps, t)
    }
}
fn find<'a>(
    parent: Record<'a>,
    scene: Record<'a>,
    l: i32,
    r: i32,
    out: &mut Vec<(Record<'a>, Option<Record<'a>>, i32, i32)>,
    depth: usize,
) {
    if depth > 64 {
        return;
    }
    let muted = parent
        .list("channels")
        .filter(|c| c.int("flag") & 2 != 0)
        .map(|c| c.int("index"))
        .collect::<HashSet<_>>();
    for s in parent
        .list("seqbase")
        .filter(|s| s.int("flag") & 32 == 0 && !muted.contains(&s.int("channel")))
    {
        match s.int("type") {
            1 | 2 | 4 | 5 => {
                let [a, b] = bounds(s, fps(scene));
                let [a, b] = [l.max(a), r.min(b)];
                if a >= b {
                    continue;
                }
                if s.int("type") == 1 {
                    find(s, scene, a, b, out, depth + 1);
                } else {
                    out.push((s, (record_type(parent) == "Strip").then_some(parent), a, b));
                }
            }
            _ => {}
        }
    }
}
