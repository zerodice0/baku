use super::*;
use ba_edit::mix::{MixState, Stem, mix_block};
use ba_edit::vse_audio;
use ba_core::dom::vse::{AudioBake, AudioPose, SceneAudioBake};
use std::collections::BTreeMap;
mod spatial;
use spatial::Spatial;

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
        processed: BTreeMap::new(),
        nested: BTreeMap::new(),
        active: Vec::new(),
        spatial: Spatial::default(),
        bake: e.vse_audio_bake(),
        mixdown: false,
        accuracy: None,
        resolve: None,
        hz:48000.,
        channels:2,
        isolate:None,
    };
    mix.scene(
        scene,
        frames,
        f64::from(rate.0) / f64::from(rate.1),
        samples,
        None,
    )
}

pub(crate) fn scene_mixdown(
    e: &NativeEngine,
    scene: ba_core::dom::Handle,
    from: i32,
    to: i32,
    samples: usize,
    hz: i32,
    channels: usize,
    accuracy: usize,
    resolve: &dyn Fn(&Path) -> anyhow::Result<PathBuf>,
) -> anyhow::Result<Vec<f32>> {
    let scene = e.value(scene)?;
    let rate = fps(scene);
    let frames = (from..=to).collect::<Vec<_>>();
    let mut mixer = Audio {
        path: PathBuf::from(e.file_path()),
        decoded: BTreeMap::new(),
        processed: BTreeMap::new(),
        nested: BTreeMap::new(),
        active: Vec::new(),
        spatial: Spatial::default(),
        bake: e.vse_audio_bake(),
        mixdown: true,
        accuracy: Some(accuracy),
        resolve: Some(resolve),
        hz:f64::from(hz),
        channels,
        isolate:None,
    };
    let count=samples.checked_mul(channels).ok_or_else(||anyhow::anyhow!("audio size overflow"))?;
    Ok(mixer.scene(scene,&frames,rate,samples,None)?.unwrap_or_else(||vec![0.;count]))
}

#[derive(Default)]
pub(super) struct PlaybackAudio {
    revision: Option<(u64, u64)>,
    audio: Option<Audio<'static>>,
}

impl PlaybackAudio {
    pub(super) fn read(
        &mut self,
        engine: &NativeEngine,
        scene: Record<'_>,
        start: i64,
        frames: usize,
    ) -> anyhow::Result<Vec<f32>> {
        self.read_strip(engine,scene,start,frames,None)
    }

    pub(super) fn read_strip(&mut self,engine:&NativeEngine,scene:Record<'_>,start:i64,frames:usize,strip:Option<u64>)
        ->anyhow::Result<Vec<f32>>
    {
        let revision = (engine.doc_generation(), engine.authored_rev());
        if self.revision != Some(revision) {
            self.audio = None;
            self.revision = Some(revision);
        }
        let mixer = self.audio.get_or_insert_with(|| Audio {
            path: PathBuf::from(engine.file_path()),
            decoded: BTreeMap::new(),
            processed: BTreeMap::new(),
            nested: BTreeMap::new(),
            active: Vec::new(),
            spatial: Spatial::default(),
            bake: engine.vse_audio_bake(),
            mixdown: true,
            accuracy: None,
            resolve: None,
            hz: 48000.,
            channels: 2,
            isolate:None,
        });
        let sample_rate = fps(scene) / mixer.hz;
        let lo = (start as f64 * sample_rate).floor();
        let hi = (start.saturating_add(frames.saturating_sub(1) as i64) as f64 * sample_rate).floor();
        // RNA frames are i32. The interval is small even when starting after a seek.
        if lo < i32::MIN as f64 || hi >= i32::MAX as f64 {
            return Ok(vec![0.; frames * 2]);
        }
        let timeline: Vec<_> = (lo as i32..=hi as i32).collect();
        mixer.isolate=strip.map(|strip|(scene.old(),strip));
        let audio=mixer.scene(scene,&timeline,fps(scene),frames,Some(start as f64));
        mixer.isolate=None;
        mixer.trim_playback_caches();
        Ok(audio?.unwrap_or_else(||vec![0.;frames*2]))
    }
}

pub(crate) fn bake_animation(e: &NativeEngine, scene: ba_core::dom::Handle) -> anyhow::Result<()> {
    let mut bake = AudioBake::new();
    let mut seen = HashSet::new();
    let mut scenes = vec![e.value(scene)?];
    while let Some(scene) = scenes.pop() {
        if !seen.insert(scene.old()) { continue; }
        let mut strips = scene.follow("ed").into_iter().flat_map(|ed| ed.list("seqbase")).collect::<Vec<_>>();
        while let Some(strip) = strips.pop() {
            strips.extend(strip.list("seqbase"));
            if strip.int("type") == 2 { scenes.extend(strip.follow("scene")); }
        }
        let plan = scene_actions(scene);
        let audio_path = |path: &str| path == "audio_volume"
            || path.starts_with("sequence_editor.strips_all[")
                && [".volume", ".pan", ".pitch"].into_iter().any(|property| path.ends_with(property));
        let plan = plan.filter(|plan| plan.actions.iter().flat_map(|action| action.fcurves.iter()
            .chain(action.channelbags().flat_map(|bag| &bag.fcurves)))
            .any(|curve| audio_path(&curve.rna_path)));
        let speakers = spatial::speakers(scene).collect::<Vec<_>>();
        if plan.is_none() && speakers.is_empty() { continue; }
        let start = scene.int("r.sfra").saturating_sub(1).clamp(-1_048_574, 1_048_574) as i32;
        let end = scene.int("r.efra").saturating_add(1).clamp(-1_048_574, 1_048_575) as i32;
        let mut baked = SceneAudioBake { start, frames: Vec::new(), speakers: Default::default(), listener: Vec::new() };
        let mut spatial = Spatial::default();
        for frame in start..=end {
            if super::super::super::jobs::is_cancelled() { anyhow::bail!("audio animation bake cancelled"); }
            if let Some(plan) = &plan {
                let mut values = plan.evaluate(frame as f32);
                values.retain(|(path, _), _| audio_path(path));
                baked.frames.push(values);
            }
            if !speakers.is_empty() {
                baked.listener.push(spatial.listener(scene, frame));
                for &(object, speaker) in &speakers {
                    baked.speakers.entry(object.old()).or_default().push(spatial.pose(object, Some(speaker), frame));
                }
            }
        }
        bake.insert(scene.old(), baked);
    }
    e.vse_store_audio_bake(bake);
    Ok(())
}

type Pcm = Arc<Vec<f32>>;
#[derive(Clone)]
struct SourcePcm {
    data: Pcm,
    channels: usize,
    mono: bool,
    hz: f64,
}
type Resolve<'a> = &'a dyn Fn(&Path) -> anyhow::Result<PathBuf>;
struct Audio<'a> {
    path: PathBuf,
    decoded: BTreeMap<(u64,bool), anyhow::Result<SourcePcm>>,
    processed: BTreeMap<u64, (Pcm, bool)>,
    nested: BTreeMap<(u64,bool), Option<Pcm>>,
    active: Vec<u64>,
    spatial: Spatial,
    bake: Option<Arc<AudioBake>>,
    mixdown: bool,
    accuracy: Option<usize>,
    resolve: Option<Resolve<'a>>,
    hz:f64,
    channels:usize,
    isolate:Option<(u64,u64)>,
}

impl Audio<'_> {
    fn trim_playback_caches(&mut self) {
        fn fits() -> impl FnMut(usize) -> bool {
            let mut remaining = (64 << 20) / size_of::<f32>();
            move |len| {
                let Some(left) = remaining.checked_sub(len) else { return false; };
                remaining = left;
                true
            }
        }
        let mut decoded = fits();
        self.decoded.retain(|_, pcm| pcm.as_ref().is_ok_and(|pcm| decoded(pcm.data.len())));
        let mut processed = fits();
        self.processed.retain(|_, (pcm, _)| processed(pcm.len()));
        let mut nested = fits();
        self.nested.retain(|_, pcm| pcm.as_ref().is_none_or(|pcm| nested(pcm.len())));
    }

    fn decode(&mut self, sound: Record<'_>, source_rate: bool) -> anyhow::Result<SourcePcm> {
        let base = &self.path;
        let resolve = self.resolve;
        let pcm = self.decoded.entry((sound.old(), source_rate)).or_insert_with(|| {
            let file;
            let bytes = if let Some(data) = ba_core::dom::vse::packed_sound_bytes(sound) {
                data
            } else {
                let path = media_path(base, sound.string("filepath"));
                let path = if let Some(resolve) = resolve { resolve(&path)? } else { path };
                let path = super::super::file_scope::approved_input(path).map_err(anyhow::Error::msg)?;
                file = std::fs::read(path)?;
                &file
            };
            let (hz, source_channels, mut pcm) = ba_edit::decode_playback_audio(
                bytes, source_rate, &super::super::super::jobs::is_cancelled,
            )?;
            let force_mono = sound.int("flags") & (1 << 5) != 0;
            let mut channels=if source_rate {source_channels}else{2};
            if force_mono&&source_channels>1 {
                let lfe=channel_layout(source_channels).1;
                if source_rate {
                    let frames=pcm.len()/channels;
                    for i in 0..frames {
                        pcm[i]=pcm[i*channels..][..channels].iter().enumerate()
                            .filter_map(|(c,&sample)|(Some(c)!=lfe).then_some(sample)).sum();
                    }
                    pcm.truncate(frames);
                    channels=1;
                }else{
                    for frame in pcm.as_chunks_mut::<2>().0 {*frame=[frame[0]+frame[1];2];}
                }
            }
            Ok(SourcePcm { data: Arc::new(pcm), channels, mono: source_channels==1||force_mono, hz: f64::from(hz) })
        });
        pcm.as_ref().cloned().map_err(|err| anyhow::anyhow!("{err:#}"))
    }

    fn scene(
        &mut self,
        scene: Record<'_>,
        frames: &[i32],
        output_rate: f64,
        samples: usize,
        absolute_sample: Option<f64>,
    ) -> anyhow::Result<Option<Vec<f32>>> {
        use anyhow::ensure;
        let ed = scene.follow("ed");
        if ed.is_none() && !self.mixdown { return Ok(None); }
        let timeline_rate = fps(scene);
        if scene.int("audio.flag") & 1 != 0 && !self.isolate.is_some_and(|(id,_)|id==scene.old()) {
            return Ok(None);
        }
        ensure!(!self.active.contains(&scene.old()), "cyclic scene audio nesting");
        self.active.push(scene.old());
        let out = self.render_scene(ed, scene, frames, timeline_rate, output_rate, samples, absolute_sample);
        self.active.pop();
        out
    }
    fn render_scene(
        &mut self,
        ed: Option<Record<'_>>,
        scene: Record<'_>,
        frames: &[i32],
        timeline_rate: f64,
        output_rate: f64,
        samples: usize,
        absolute_sample: Option<f64>,
    ) -> anyhow::Result<Option<Vec<f32>>> {
        let mut found = Vec::new();
        let isolate=self.isolate.filter(|(id,_)|*id==scene.old()).map(|(_,strip)|strip);
        if let (Some(ed), Some(&lo), Some(&hi)) = (ed, frames.first(), frames.last()) {
            find(ed, scene, lo, hi.saturating_add(1), &mut found, 0,isolate);
        }
        if found.is_empty() && !self.mixdown { return Ok(None); }
        let mut animation = BTreeMap::new();
        let bake = self.bake.clone();
        let baked_scene = bake.as_ref().and_then(|bake| bake.get(&scene.old()));
        let mut plan = None;
        let mut values_at = |frame| {
            baked_scene.and_then(|bake| bake.frame(frame)).cloned().unwrap_or_else(|| {
                plan.get_or_insert_with(|| scene_actions(scene)).as_ref()
                    .map_or_else(Values::new, |plan| plan.evaluate(frame as f32))
            })
        };
        let mut stems = Vec::new();
        let mut assets = BTreeMap::new();
        let channels=self.channels;
        let mut direct=if self.mixdown{vec![0.;samples.checked_mul(channels).ok_or_else(||anyhow::anyhow!("audio size overflow"))?]}else{Vec::new()};
        let first=f64::from(frames.first().copied().unwrap_or_default());
        let origin=absolute_sample.unwrap_or_else(|| (first*self.hz/output_rate).trunc());
        let to_frame = timeline_rate / self.hz;
        let reads = self.accuracy.map(|accuracy| MixReads::new(origin, samples, self.hz, timeline_rate, accuracy));
        let clock = |sample: usize| reads.as_ref().and_then(|r| r.at(sample)).map_or_else(
            || ((origin + sample as f64) * to_frame) as f32, |r| r.frame);
        for (s, meta, l, r) in found {
            anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "audio request cancelled");
            let label = |problem: &str| {
                format!("Scene '{}' strip '{}': {problem}", scene.id_name(), name(s))
            };
            if s.int("streamindex") != 0 {
                passes::warn(label("non-default audio stream is not evaluated"));
                continue;
            }
            let base_speed = ba_core::dom::vse::rate(s, timeline_rate);
            let correct_pitch = s.int("type") == 4
                && s.int("flag") & (1 << 31) != 0
                && (base_speed != 1.0 || s.int("retiming_keys_num") > 0);
            let SourcePcm { data: pcm, mono, channels: source_channels, hz: source_hz } = if s.int("type") == 2 {
                let use_strips = s.int("flag") & (1 << 30) != 0;
                if !use_strips && !self.mixdown { continue; }
                let Some(source) = s.follow("scene") else {
                    passes::warn(label("source scene is missing"));
                    continue;
                };
                match self.child(source,use_strips) {
                    Ok(Some(pcm)) => SourcePcm { data: pcm, channels: 2, mono: false, hz: 48000.0 },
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
                match self.decode(sound, self.mixdown) {
                    Ok(pcm) => pcm,
                    Err(e) if self.mixdown => return Err(e.context(label("audio"))),
                    Err(e) => {
                        passes::warn(label(&format!("audio: {e:#}")));
                        continue;
                    }
                }
            };
            let lo = frames.partition_point(|&n| n < l);
            let hi = frames.partition_point(|&n| n < r);
            let sample_at=|index|{
                let clock=if self.mixdown{((first+index as f64)*self.hz/output_rate).ceil()-origin}
                    else{(index as f64/output_rate*self.hz).round()};
                (clock as usize).min(samples)
            };
            let timing = s.follow("sound").filter(|_| meta.is_none()).zip(reads.as_ref()).map(|(sound, reads)| {
                let offset = sound.field("offset_time").and_then(|v| v.bytes().try_into().ok())
                    .map(f64::from_le_bytes).unwrap_or(0.) + f64::from(s.float("sound_offset"));
                let frameskip = f64::from(s.float("startofs")) + s.int("anim_startofs") as f64;
                let delay = offset - frameskip / timeline_rate;
                let start = f64::from(l) / timeline_rate + delay.max(0.);
                let end = f64::from(r) / timeline_rate;
                let i = reads.0.partition_point(|b| b.time + 1. / 48000. < start);
                let j = reads.0.partition_point(|b| b.time - 1. / 48000. < end);
                let begin = reads.0.get(i).map_or(samples, |b| b.start);
                let end = reads.0.get(j).map_or(samples, |b| b.start);
                let skip = -delay.min(0.);
                let elapsed = reads.0.get(i).map_or(0., |b| (b.time - start).max(0.));
                // The software handle seeks in device samples, then the
                // resampler truncates the converted source position.
                (begin, end, elapsed * timeline_rate + skip * timeline_rate)
            });
            let (begin, end) = timing.map_or_else(|| (sample_at(lo), sample_at(hi)), |t| (t.0, t.1));
            if begin >= end {
                continue;
            }
            let path = strip_path(s);
            let (volume, pan_path) = (format!("{path}.volume"), format!("{path}.pan"));
            let needs_processing = correct_pitch || s.ptr("modifiers.first") != 0;
            let cached = needs_processing.then(|| self.processed.get(&s.old()).cloned()).flatten();
            let was_cached = cached.is_some();
            let (mut pcm, mut corrected) = cached.unwrap_or_else(|| {
                (if needs_processing { modulate(pcm, source_hz as u32, source_channels, s, &label) } else { pcm }, false)
            });
            if correct_pitch && !was_cached {
                let start = f64::from(s.float("start"));
                let content = ba_core::dom::vse::content_length(s, timeline_rate).max(1);
                let length = (f64::from(content) * source_hz / timeline_rate).ceil() as usize;
                let pitch = StripPitch::new(s, timeline_rate, 0., base_speed);
                let absolute_start = (start * self.hz / timeline_rate).ceil();
                let read = |offset| {
                    // The stretcher's animation is relative to its own reader.
                    // Convert to float before adding the timeline frame for the lookup.
                    let frame = (offset as f64 / source_hz * timeline_rate) as f32;
                    let ratio = audio_curve(frame, |f| {
                        let speed = pitch.read((start as i32).saturating_add(f));
                        if speed > 0. { speed.recip() } else { 1. }
                    });
                    let block = if let Some(accuracy) = self.accuracy {
                        let sample = absolute_start + offset as f64 * self.hz / source_hz;
                        let block = ((sample-origin) / accuracy as f64).floor() + 1.;
                        let q = (sample-origin).round() as usize;
                        if let Some(next) = reads.as_ref().and_then(|r| r.at(q)) {
                            (((next.end-q) as f64) * source_hz / self.hz).ceil().max(1.) as usize
                        } else {
                            let boundary = block * accuracy as f64 + origin;
                            ((boundary - sample).ceil() * source_hz / self.hz).ceil().max(1.) as usize
                        }
                    } else { 1024 };
                    (f64::from(ratio), block)
                };
                match vse_audio::stretch_reads(&pcm, length, source_hz as u32, source_channels, 1., 0, false,
                    read, &super::super::super::jobs::is_cancelled) {
                    Ok(out) => {
                        pcm = Arc::new(out);
                        corrected = true;
                    }
                    Err(e) if super::super::super::jobs::is_cancelled() => return Err(e),
                    Err(e) => passes::warn(label(&format!("pitch correction: {e:#}"))),
                }
            }
            if absolute_sample.is_some() && needs_processing && !was_cached {
                self.processed.insert(s.old(), (pcm.clone(), corrected));
            }
            let mvol = meta.map(|m| format!("{}.volume", strip_path(m)));
            let mut out = if self.mixdown{Vec::new()}else{vec![0.0; 2 * (end - begin)]};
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
            let mut balance=[1.;2];
            let mut matrix=[[0.;8];8];
            let retimed=s.int("retiming_keys_num")!=0;
            let source_step=source_hz/self.hz;
            let scale=source_hz/timeline_rate;
            let start=f64::from(s.float("start"));
            let trim=s.int("anim_startofs") as f64;
            // Unanimated strips already on the output sample grid need no resampler.
            if self.mixdown && !animated && !retimed && !needs_processing && base_speed == 1.
                && source_step == 1. && timeline_rate == output_rate
            {
                let (q, position) = if let Some((_, _, seek_frames)) = timing {
                    (begin, (seek_frames / timeline_rate * self.hz).trunc())
                } else {
                    let start_sample = (start * self.hz / timeline_rate) + offset * self.hz;
                    let q = begin.max((start_sample - origin).ceil() as usize);
                    (q, origin + q as f64 - start_sample + trim * scale)
                };
                let rounded = position.round();
                if (rounded - position).abs() < 1e-7 && rounded >= 0. {
                    let first = rounded as usize;
                    let count = end.saturating_sub(q).min((pcm.len() / source_channels).saturating_sub(first));
                    if count != 0 {
                        let volume = (s.float("volume") * meta.map_or(1., |m| m.float("volume"))).max(0.);
                        let matrix = channel_map(if mono { 1 } else { source_channels },
                            s.float("pan").clamp(-1., 1.) * 90., channels);
                        let input = &pcm[first * source_channels..(first + count) * source_channels];
                        let output = &mut direct[q * channels..(q + count) * channels];
                        for (input, output) in input.chunks_exact(source_channels).zip(output.chunks_exact_mut(channels)) {
                            for (&sample, row) in input.iter().zip(&matrix).take(if mono { 1 } else { source_channels }) {
                                let sample = sample * volume;
                                for (dst, &factor) in output.iter_mut().zip(row) {
                                    *dst += sample * factor;
                                }
                            }
                        }
                    }
                    continue;
                }
            }
            let mut segment_start = begin;
            let mut segment_end = begin;
            let pitch = (self.accuracy.is_some() && retimed && !corrected)
                .then(|| StripPitch::new(s, timeline_rate, (offset * timeline_rate).round(), base_speed));
            let mut phase = 0.;
            let mut resampler = RateRamp::default();
            for i in lo..hi {
                let at = frames[i];
                let next = frames.get(i + 1).copied().unwrap_or(at.saturating_add(1));
                let x0 = if i == lo { begin } else { sample_at(i).max(begin).min(end) };
                let x1 = if i + 1 == hi { end } else { sample_at(i + 1).max(begin).min(end) };
                let full_start = (f64::from(at) * self.hz / output_rate).ceil();
                let full_end = (f64::from(at.saturating_add(1)) * self.hz / output_rate).ceil();
                for q in x0..x1 {
                    if q % 1024 == 0 {
                        anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "audio request cancelled");
                    }
                    if q == segment_end {
                        // Blender updates the audio sequence when each video frame is rendered.
                        // AAC reads 1024 samples at a time; overlapping the next video frame
                        // does not expose its animation until the following audio read.
                        let packet_start = q / 1024 * 1024;
                        let available = (((packet_start as f64 + 0.5) * output_rate / 48000.0)
                            .ceil() as usize)
                            .saturating_sub(1)
                            .min(i);
                        let frame = if self.mixdown { at } else { frames[available] };
                        let action = animated.then(|| {
                            animation
                                .entry(frame)
                                .or_insert_with(|| values_at(frame))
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
                        let mut target = (property(&volume, "volume") * meta_gain).max(0.);
                        let mut pan = property(&pan_path, "pan").clamp(-1., 1.);
                        if animated && self.accuracy.is_some() {
                            let mut read = |frame: i32, prop: &str, field: &str, strip: Record<'_>| {
                                scalar(animation.entry(frame).or_insert_with(|| values_at(frame)), prop, strip, field)
                            };
                            let frame = clock(q);
                            target = audio_curve(frame, |f| read(f, &volume, "volume", s))
                                * meta.zip(mvol.as_deref()).map_or(1., |(m, path)| {
                                    audio_curve(frame, |f| read(f, path, "volume", m))
                                });
                            pan = audio_curve(frame, |f| read(f, &pan_path, "pan", s)).clamp(-1., 1.);
                        }
                        let prior = if self.accuracy.is_some() && target == 0. {
                            // SoftwareHandle::setVolume(0) clears both ends of the ramp.
                            0.
                        } else if absolute_sample.is_some() && animated && at > bounds(s, timeline_rate)[0]
                            && meta.is_none_or(|parent| at > bounds(parent, timeline_rate)[0])
                        {
                            let previous = at.saturating_sub(1);
                            let values = animation.entry(previous).or_insert_with(|| values_at(previous));
                            let meta_gain = meta.zip(mvol.as_deref()).map_or(1., |(m, path)| scalar(values, path, m, "volume"));
                            (scalar(values, &volume, s, "volume") * meta_gain).max(0.)
                        } else if q == begin { target } else { gain };
                        ramp = [prior, target];
                        gain = target;
                        if self.mixdown{matrix=channel_map(if mono{1}else{source_channels},pan*90.,channels);}
                        else{balance=[1.-pan.max(0.),1.+pan.min(0.)];}
                        segment_start = q;
                        segment_end = if let Some(read) = reads.as_ref().and_then(|r| r.at(q)) {
                            end.min(read.end)
                        } else if self.mixdown { x1 } else { x1.min(packet_start + 1024) };
                        if let Some(pitch) = &pitch {
                            if q == begin {
                                let skip = (f64::from(clock(q)) - pitch.start).max(0.);
                                let frames = timing.map_or_else(|| pitch.seek(skip, trim), |(_, _, count)| pitch.seek_count(count, trim));
                                let device_sample = (frames / timeline_rate * self.hz).trunc();
                                phase = (device_sample * source_step).floor();
                            }
                            let speed = f64::from(audio_curve(clock(q), |at| pitch.read(at)));
                            resampler.read(speed * source_step, segment_end - q);
                        }
                    }
                    let f = (q - x0) as f32 / (x1 - x0).max(1) as f32;
                    let t=if self.mixdown{(origin+q as f64)*timeline_rate/self.hz}
                        else{f64::from(at)+f64::from(f)*f64::from(next-at)};
                    let t=t-offset*timeline_rate;
                    if t < start && timing.is_none() {
                        continue;
                    }
                    let step = if pitch.is_some() { resampler.step(q - segment_start) } else { source_step };
                    let position = if pitch.is_some() {
                        let pos = phase;
                        phase += step;
                        pos
                    } else if let Some((_, _, count)) = timing.filter(|_| !retimed || corrected) {
                        let initial = ((count / timeline_rate * self.hz).trunc() * source_step).floor();
                        initial + (q - begin) as f64 * source_step * if corrected { 1. } else { base_speed }
                    } else {
                        (if corrected {t-start}
                            else if retimed {audio_frame(s,timeline_rate,t)}
                            else {(t-start)*base_speed+trim}) * scale
                    };
                    if position < 0.0 || position >= (pcm.len()/source_channels) as f64 {
                        continue;
                    }
                    let n = position.floor() as usize;
                    let frac = position.fract() as f32;
                    let blend = if absolute_sample.is_some() {
                        ((origin + q as f64 - full_start) / (full_end - full_start).max(1.)) as f32
                    } else {
                        (q - segment_start) as f32 / (segment_end - segment_start) as f32
                    };
                    let g = ramp[0] + (ramp[1] - ramp[0]) * blend;
                    if self.mixdown {
                        let step=if pitch.is_some(){step}else if corrected{source_step}else if retimed {
                            ((audio_frame(s,timeline_rate,t+timeline_rate/self.hz)*scale-position).abs()).max(f64::EPSILON)
                        }else{source_step*base_speed};
                        let source=resample_frame(&pcm,source_channels,position,step,
                            pitch.is_none() || resampler.direct());
                        let dst=&mut direct[q*channels..][..channels];
                        for (row,sample) in matrix.iter().zip(source).take(if mono{1}else{source_channels}) {
                            let v=sample*g;
                            for (dst,&factor) in dst.iter_mut().zip(row) {*dst+=v*factor;}
                        }
                    }else{
                        for c in 0..2 {
                            let a=pcm[n*2+c];
                            let b=pcm.get(n*2+2+c).copied().unwrap_or(0.0);
                            out[(q-begin)*2+c]=(a+(b-a)*frac)*g*balance[c];
                        }
                    }
                }
            }
            if self.mixdown{continue;}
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
        let count=samples.checked_mul(2).ok_or_else(||anyhow::anyhow!("audio size overflow"))?;
        let mut mixed = if self.mixdown{direct}else{Vec::with_capacity(count)};
        for start in (0..if self.mixdown{0}else{samples}).step_by(16384) {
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
        if self.mixdown && isolate.is_none() {
            if !frames.is_empty() {
                let speaker_start = absolute_sample.unwrap_or(first * self.hz / timeline_rate);
                self.speakers(scene, speaker_start, timeline_rate, reads.as_ref(), &mut mixed)?;
            }
            let mut gain = scene.float("audio.volume");
            if scene.int("audio.flag") & 8 != 0 {
                let mut current = i32::MIN;
                for (i, row) in mixed.chunks_exact_mut(channels).enumerate() {
                    let frame = ((origin + i as f64) * output_rate / self.hz).floor() as i32;
                    if frame != current {
                        current = frame;
                        gain = scalar(animation.entry(frame).or_insert_with(|| values_at(frame)),
                            "audio_volume", scene, "audio.volume");
                    }
                    row.iter_mut().for_each(|v| *v *= gain);
                }
            } else if gain != 1. {
                mixed.iter_mut().for_each(|v| *v *= gain);
            }
        }
        Ok(Some(mixed))
    }

    fn child(&mut self, source: Record<'_>, use_strips: bool) -> anyhow::Result<Option<Pcm>> {
        let key = (source.old(), use_strips);
        if let Some(pcm) = self.nested.get(&key) {
            return Ok(pcm.clone());
        }
        let start = source.int("r.sfra") as i32;
        let end = source.int("r.efra") as i32;
        let rate = fps(source);
        let count = i64::from(end) - i64::from(start) + 1;
        let samples = (count as f64 / rate * 48000.).round() as usize;
        anyhow::ensure!(count > 0, "invalid nested scene audio range");
        let frames = (start..=end).collect::<Vec<_>>();
        let hz=self.hz;let channels=self.channels;
        self.hz=48000.;self.channels=2;
        let pcm=if use_strips {
            self.scene(source,&frames,rate,samples,None).map(|pcm|pcm.map(Arc::new))
        }else{
            let mut pcm=vec![0.;samples*2];
            let sample = f64::from(start) * self.hz / rate;
            let read_start = if self.mixdown { sample.trunc() } else { sample };
            let reads = self.accuracy.map(|accuracy| MixReads::new(read_start, samples, self.hz, rate, accuracy));
            self.speakers(source,read_start,rate,reads.as_ref(),&mut pcm).map(|()|{
                let volume=source.float("audio.volume");
                pcm.iter_mut().for_each(|x|*x*=volume);
                Some(Arc::new(pcm))
            })
        };
        self.hz=hz;self.channels=channels;
        let pcm=pcm?;
        self.nested.insert(key, pcm.clone());
        Ok(pcm)
    }

    fn speakers(&mut self, scene: Record<'_>, start_sample: f64, rate: f64, reads: Option<&MixReads>, out: &mut [f32]) -> anyhow::Result<()> {
        let hz = self.hz;
        let channels = self.channels;
        let block_len = out.len() / channels;
        let period = hz / rate;
        for (object, sp) in spatial::speakers(scene) {
            let Some(sound) = sp.follow("sound") else { continue };
            let Some(adt) = object.follow("adt") else { continue };
            for entry in adt.list("nla_tracks").flat_map(|v| v.list("strips"))
                .filter(|v| v.int("type") == 3 && v.int("flag") & (1 << 12) == 0)
            {
                let begin = (f64::from(entry.float("start")) * period).ceil();
                let mut i = (begin - start_sample).ceil().max(0.) as usize;
                if i >= block_len { continue; }
                let SourcePcm { data, channels: source_channels, mono, hz: source_hz } = self.decode(sound, true)?;
                let source_frames = data.len() / source_channels;
                let duration = source_frames as f64 / source_hz;
                let baked = self.bake.as_ref().and_then(|scenes| scenes.get(&scene.old()));
                let mut phase = self.spatial.take_phase(scene.old(), entry.old(), hz);
                let mut poses = |frame| (
                    baked.and_then(|b| b.pose(Some(object.old()), frame))
                        .unwrap_or_else(|| self.spatial.pose(object, Some(sp), frame)),
                    baked.and_then(|b| b.pose(None, frame))
                        .unwrap_or_else(|| self.spatial.listener(scene, frame)),
                );
                let mut position = 0.;
                let mut resampler = RateRamp::default();
                let mut previous_gain = None;
                while i < block_len {
                    let sample = start_sample + i as f64;
                    let read = reads.and_then(|reads| reads.at(i));
                    let at = read.map_or_else(|| (sample * rate / hz) as f32, |r| r.frame);
                    let frame = at.floor() as i32;
                    if let Some(read) = read {
                        anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "audio request cancelled");
                        if previous_gain.is_none() && sample > begin {
                            let mut left = (sample - begin) * rate / hz;
                            let mut f = (begin * rate / hz).floor() as i32;
                            while left > 0. {
                                let count = left.min(1.);
                                position += count * f64::from(poses(f).0.pitch) / rate * source_hz;
                                left -= count;
                                f += 1;
                            }
                            position = position.trunc();
                        }
                        let (from, listener) = spatial::interpolated(at, &mut poses);
                        let (next, next_listener) = spatial::interpolated(at + 1., &mut poses);
                        let speed = if mono { spatial::doppler(scene, from, next, listener, next_listener, rate) }
                            else { f64::from(from.pitch) };
                        let (gain, angle) = speaker_gains(scene, sp, from, listener, mono);
                        let matrix = channel_map(source_channels, angle, channels);
                        let end = read.end.min(block_len);
                        let first_gain = previous_gain.unwrap_or(gain);
                        let delta = (gain - first_gain) / (end - i) as f32;
                        resampler.read(speed * source_hz / hz, end - i);
                        for (j, samples) in out[i*channels..end*channels].chunks_exact_mut(channels).enumerate() {
                            if position as usize >= source_frames { break; }
                            let step = resampler.step(j);
                            let gain = first_gain + delta * j as f32;
                            for (row, sample) in matrix.iter().zip(resample_frame(&data,source_channels,position,step,resampler.direct())).take(source_channels) {
                                for (dst, &factor) in samples.iter_mut().zip(row) { *dst += sample * gain * factor; }
                            }
                            position += step;
                        }
                        if position as usize >= source_frames { break; }
                        previous_gain = Some(gain);
                        i = end;
                        continue;
                    }
                    let Some((seconds, speed, boundary)) = phase.frame_phase(frame, begin, period, hz, duration, |frame| {
                        anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "audio request cancelled");
                        let (from, listener) = poses(frame);
                        if !mono { return Ok(f64::from(from.pitch)); }
                        let (next, next_listener) = poses(frame + 1);
                        Ok(spatial::doppler(scene, from, next, listener, next_listener, rate))
                    })? else { break };
                    let (from, listener) = poses(frame);
                    let (gain, angle) = speaker_gains(scene, sp, from, listener, mono);
                    let matrix = channel_map(source_channels, angle, channels);
                    let next_i = (((f64::from(frame) + 1.) * period).ceil() - start_sample).ceil() as usize;
                    let end = block_len.min(next_i.max(i + 1));
                    let step = speed * source_hz;
                    for (j, samples) in out[i*channels..end*channels].chunks_exact_mut(channels).enumerate() {
                        let pos = ((start_sample + (i+j) as f64 - boundary).mul_add(speed, seconds)) * source_hz;
                        if pos as usize >= source_frames { break; }
                        for (row, sample) in matrix.iter().zip(resample_frame(&data,source_channels,pos,step,true)).take(source_channels) {
                            for (dst, &factor) in samples.iter_mut().zip(row) { *dst += sample * gain * factor; }
                        }
                    }
                    i = end;
                }
                if self.accuracy.is_none() {
                    self.spatial.store_phase(scene.old(), entry.old(), hz, phase);
                }
            }
        }
        Ok(())
    }
}

fn speaker_gains(scene: Record<'_>, sp: Record<'_>, source: AudioPose, listener: AudioPose, mono: bool) -> (f32, f32) {
    let direction = source.location - listener.location;
    let mut distance = direction.length();
    let reference = sp.float("distance_reference");
    let maximum = sp.float("distance_max");
    let attenuation = sp.float("attenuation");
    let model = scene.int("audio.distance_model");
    if matches!(model, 2 | 4 | 6) { distance = distance.max(reference).min(maximum); }
    let mut gain = if mono && distance > 0. {
        match model {
            1 | 2 => reference/(reference + attenuation*(distance-reference)),
            3 | 4 => if maximum == reference { if distance <= reference { 1. } else { 0. } }
                else { 1. - attenuation*(distance-reference)/(maximum-reference) },
            5 | 6 => if reference == 0. { 0. } else { (distance/reference).powf(-attenuation) },
            _ => 1.,
        }
    } else { 1. };
    if mono && direction.length_squared() > 0. {
        let inner = sp.float("cone_angle_inner") * 0.5;
        let outer = sp.float("cone_angle_outer") * 0.5;
        let angle = spatial::look(source.rotation).angle_between(-direction).to_degrees();
        if angle > inner {
            let blend = if outer > inner { ((angle-inner)/(outer-inner)).clamp(0.,1.) } else { 1. };
            gain *= 1. + blend*(sp.float("cone_volume_outer")-1.);
        }
    }
    let gain = gain.max(sp.float("volume_min")).min(sp.float("volume_max")) * source.volume;
    let normal = spatial::up(listener.rotation);
    let look = spatial::look(listener.rotation);
    let plane = direction - normal * (direction.dot(normal) / normal.length_squared());
    let angle = if plane.length_squared() > 0. {
        let unsigned = look.angle_between(plane).to_degrees();
        if normal.cross(look).dot(plane) > 0. { -unsigned } else { unsigned }
    } else { 0. };
    (gain, angle)
}

fn channel_layout(channels:usize)->(&'static [f32],Option<usize>){
    match channels{
        1=>(&[0.],None),2=>(&[-90.,90.],None),3=>(&[-90.,90.,0.],Some(2)),
        4=>(&[-45.,45.,-135.,135.],None),5=>(&[-30.,30.,0.,-110.,110.],None),
        6=>(&[-30.,30.,0.,0.,-110.,110.],Some(3)),
        7=>(&[-30.,30.,0.,0.,180.,-110.,110.],Some(3)),
        _=>(&[-30.,30.,0.,0.,-110.,110.,-150.,150.],Some(3)),
    }
}

fn channel_map(source_channels:usize,angle:f32,channels:usize)->[[f32;8];8]{
    let (angles,lfe)=channel_layout(channels);
    let (sources,source_lfe)=channel_layout(source_channels);
    let sources=if source_channels==1{std::slice::from_ref(&angle)}else{sources};
    let mut result=[[0.;8];8];
    for (j,(row,&a)) in result.iter_mut().zip(sources).enumerate() {
        if Some(j)==source_lfe {
            if let Some(i)=lfe{row[i]=1.;}
            continue;
        }
        let (mut hi,mut lo)=(None,None);
        let (mut high,mut low)=(720.,-720.);
        for (i,&b) in angles.iter().enumerate(){
            if Some(i)==lfe{continue;}
            let delta=(b-a+180.).rem_euclid(360.)-180.;
            if delta<0.&&delta>low{lo=Some(i);low=delta;}
            if delta>=0.&&delta<high{hi=Some(i);high=delta;}
        }
        match (lo,hi){
            (Some(l),Some(r))=>{
                let span=high-low;
                row[l]=(std::f32::consts::FRAC_PI_2*low/span).cos();
                row[r]=(std::f32::consts::FRAC_PI_2*high/span).cos();
            },
            (Some(i),None)|(None,Some(i))=>row[i]=1.,
            _=>{},
        }
    }
    result
}

struct MixRead {
    start: usize,
    end: usize,
    time: f64,
    frame: f32,
}

// The sequence reader subdivides each file-writer read at frame boundaries.
struct MixReads(Vec<MixRead>);
impl MixReads {
    fn new(origin: f64, samples: usize, hz: f64, fps: f64, accuracy: usize) -> Self {
        let mut blocks = Vec::with_capacity(samples.div_ceil(accuracy));
        let fps = fps as f32;
        for start in (0..samples).step_by(accuracy) {
            let end = start.saturating_add(accuracy).min(samples);
            let mut time = (origin + start as f64) / hz;
            let mut pos = start;
            while pos < end {
                let frame = (time * f64::from(fps)) as f32;
                let boundary = (f64::from((frame.floor() + 1.) / fps) * hz).ceil();
                let len = (boundary - (origin + pos as f64)).max(1.) as usize;
                let len = len.min(end - pos);
                blocks.push(MixRead { start: pos, end: pos + len, time, frame });
                time += len as f64 / hz;
                pos += len;
            }
        }
        Self(blocks)
    }

    fn at(&self, sample: usize) -> Option<&MixRead> {
        self.0.get(self.0.partition_point(|b| b.end <= sample))
    }
}

#[derive(Default)]
struct RateRamp {
    last: f64,
    from: f64,
    to: f64,
    length: f64,
}
impl RateRamp {
    fn read(&mut self, step: f64, length: usize) {
        // PitchReader ignores non-positive values. JOS ramps its output/input
        // ratio, not its reciprocal, over the length of the next read.
        let target = if step > 0. { step.recip() } else if self.last > 0. { self.last } else { 1. };
        self.from = if self.last > 0. { self.last } else { target };
        self.to = target;
        self.last = target;
        self.length = length.max(1) as f64;
    }
    fn step(&self, i: usize) -> f64 {
        let i = i as f64 + 1.;
        ((self.from * (self.length - i) + self.to * i) / self.length).recip()
    }
    fn direct(&self) -> bool {
        self.from == 1. && self.to == 1.
    }
}

const SINC_PHASES:usize=500;
const SINC_LEN:usize=22909;

fn bessel0(x:f64)->f64 {
    let x=x*x*0.25;
    let mut term=1.;
    let mut sum=1.;
    for k in 1..=24 {term*=x/f64::from(k*k);sum+=term;}
    sum
}

fn resample_frame(pcm:&[f32],channels:usize,position:f64,step:f64,direct:bool)->[f32;8] {
    let index=position.floor() as usize;
    let mut out=[0.;8];
    if direct && (step-1.).abs()<1e-8 && position.fract().min(1.-position.fract())<1e-7 {
        let start=position.round() as usize*channels;
        if let Some(samples)=pcm.get(start..start+channels){out[..channels].copy_from_slice(samples);}
        return out;
    }
    // Audaspace's medium-quality window: 42 crossings, Kaiser beta 12.
    static COEFFICIENTS:std::sync::LazyLock<Vec<f32>>=std::sync::LazyLock::new(|| {
        let cutoff=42./(42.+12./std::f64::consts::PI);
        let norm=bessel0(12.);
        (0..=SINC_LEN).map(|i| {
            let x=i as f64/SINC_LEN as f64;
            let angle=std::f64::consts::PI*cutoff*i as f64/SINC_PHASES as f64;
            let sinc=if i==0{1.}else{angle.sin()/angle};
            (cutoff*sinc*bessel0(12.*(1.-x*x).sqrt())/norm) as f32
        }).collect()
    });
    let factor=step.recip().min(1.);
    let increment=(factor*SINC_PHASES as f64*4096.).round_ties_even().max(1.) as i64;
    let fraction = position.fract();
    let phase=(fraction*factor*SINC_PHASES as f64*4096.).round_ties_even() as i64;
    let last=(SINC_LEN as i64)*4096;
    let mut sum=[0.;8];
    let mut visit=|at:usize,phase:i64|{
        let i=(phase>>12) as usize;
        let frac=(phase&4095) as f64/4096.;
        let coef=f64::from(COEFFICIENTS[i])+frac*f64::from(COEFFICIENTS[i+1]-COEFFICIENTS[i]);
        for (total,&sample) in sum.iter_mut().zip(&pcm[at*channels..][..channels]){*total+=coef*f64::from(sample);}
    };
    let left = if factor == 1. { (SINC_LEN as f64 / SINC_PHASES as f64 - fraction).floor() as i64 }
        else { (last - phase) / increment };
    let left = left.max(0).min(index as i64 + 1) as usize;
    for i in (0..left).rev(){visit(index-i,phase+i as i64*increment);}
    let phase=increment-phase;
    let count=pcm.len()/channels;
    let right = if factor == 1. { ((SINC_LEN-1) as f64 / SINC_PHASES as f64 + fraction).floor() as i64 }
        else { (last - phase) / increment };
    let right = right.max(0).min(count.saturating_sub(index+1) as i64) as usize;
    for i in (0..right).rev(){visit(index+1+i,phase+i as i64*increment);}
    for (dst,total) in out.iter_mut().zip(sum){*dst=(total*factor) as f32;}
    out
}

fn modulate(mut pcm: Pcm, hz: u32, channels: usize, s: Record<'_>, label: &impl Fn(&str) -> String) -> Pcm {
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
                    pcm = Arc::new(vse_audio::equalize(&pcm, hz, channels, &db));
                }
            }
            10 => {
                let ratio = if md.int("mode") == 1 {
                    f64::from(md.float("ratio")).clamp(1. / 256., 256.)
                } else {
                    2.0_f64
                        .powf((md.int("semitones") as f64 + md.int("cents") as f64 / 100.0) / 12.0)
                };
                match vse_audio::stretch_reads(
                    &pcm,
                    pcm.len() / channels,
                    hz,
                    channels,
                    ratio,
                    md.int("quality"),
                    md.int("preserve_formant") != 0,
                    |_| (1., 1024),
                    &super::super::super::jobs::is_cancelled,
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
                    vse_audio::echo(Arc::make_mut(&mut pcm).as_mut_slice(), hz, channels, delay, feedback, mix);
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

// Audaspace interpolates four baked frames at the start of each read.
fn audio_curve(frame: f32, mut value: impl FnMut(i32) -> f32) -> f32 {
    let at = frame.floor() as i32;
    let t = frame - frame.floor();
    let a = value(at);
    if t == 0. {
        return a;
    }
    let b = value(at + 1);
    let m0 = (b - value(at - 1)) * 0.5;
    let m1 = (value(at + 2) - a) * 0.5;
    let t2 = t * t;
    let t3 = t2 * t;
    (2. * t3 - 3. * t2 + 1.) * a + (-2. * t3 + 3. * t2) * b
        + (t3 - 2. * t2 + t) * m0 + (t3 - t2) * m1
}

struct StripPitch<'a> {
    strip: Record<'a>,
    start: f64,
    fps: f64,
    default: f32,
    // A range starts at its left key and the next range owns the shared endpoint.
    ranges: Vec<(i32, f32, bool)>,
}

impl<'a> StripPitch<'a> {
    fn new(strip: Record<'a>, fps: f64, offset: f64, default: f64) -> Self {
        let start = f64::from(strip.float("start")) + offset;
        let len = strip.int("len") as f32;
        let mut prev: Option<(f64, f32, bool)> = None;
        let mut ranges = Vec::new();
        for key in strip.array("retiming_keys") {
            let index = key.field("strip_frame_index")
                .and_then(|v| v.bytes().try_into().ok()).map(f64::from_le_bytes).unwrap_or(0.);
            let frame = (key.float("retiming_factor") * len).round();
            if let Some((first, from, transition)) = prev
                && index > first
            {
                ranges.push(((start + first) as i32, (frame - from) / (index - first) as f32, transition));
            }
            prev = Some((index, frame, key.int("flag") & 1 != 0));
        }
        Self { strip, start, fps, default: default as f32, ranges }
    }

    fn read(&self, frame: i32) -> f32 {
        let n = self.ranges.partition_point(|&(start, _, _)| start <= frame);
        let Some(&(first, speed, transition)) = n.checked_sub(1).and_then(|i| self.ranges.get(i)) else {
            return self.ranges.first().map_or(self.default, |&(_, speed, _)| speed);
        };
        if !transition {
            return speed;
        }
        let start = f64::from(self.strip.float("start"));
        let at = start + (f64::from(frame.max(first)) - self.start);
        (audio_frame(self.strip, self.fps, at) - audio_frame(self.strip, self.fps, at - 1.)) as f32
    }

    fn seek(&self, count: f64, trim: f64) -> f64 {
        self.seek_count(count + trim, trim)
    }

    fn seek_count(&self, mut left: f64, trim: f64) -> f64 {
        let mut at = (self.start - trim) as i32;
        let mut position = 0.;
        while left > 0. {
            let frames = left.min(1.);
            let speed = if f64::from(at) < self.start { 1. } else { self.read(at) };
            position += frames * f64::from(speed);
            left -= frames;
            at += 1;
        }
        position
    }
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
    isolate:Option<u64>,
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
        .filter(|s| isolate.is_some() || (s.int("flag") & 32 == 0 && !muted.contains(&s.int("channel"))))
    {
        match s.int("type") {
            1 | 2 | 4 | 5 => {
                let [a, b] = bounds(s, fps(scene));
                let [a, b] = [l.max(a), r.min(b)];
                if a >= b {
                    continue;
                }
                if s.int("type") == 1 {
                    find(s, scene, a, b, out, depth + 1,isolate);
                } else if isolate.is_none_or(|old|old==s.old()) {
                    out.push((s, (record_type(parent) == "Strip").then_some(parent), a, b));
                }
            }
            _ => {}
        }
    }
}
