use super::{AudioPose, Record, SceneActions, scalar, scene_actions};
use glam::{Mat4, Vec3};
use std::collections::{HashMap, HashSet};

#[derive(Default)]
pub(super) struct Spatial {
    actions: HashMap<u64, Option<SceneActions>>,
    phase: HashMap<(u64, u64, u64), Phase>,
}

impl Spatial {
    fn world(&mut self, object: Record<'_>, frame: i32, depth: u32) -> Option<Mat4> {
        if depth == 64 { return None; }
        let values = self.actions.entry(object.old()).or_insert_with(|| scene_actions(object))
            .as_ref().map(|plan| plan.evaluate(frame as f32));
        let local = ba_core::blend_bridge::vse_audio_local_matrix(object, values.as_ref())?;
        match object.follow("parent") {
            Some(parent) => Some(self.world(parent, frame, depth + 1)? * local),
            None => Some(local),
        }
    }

    pub(super) fn pose(&mut self, object: Record<'_>, speaker: Option<Record<'_>>, frame: i32) -> AudioPose {
        let mut pose = self.world(object, frame, 0).map(|world| {
            let (_, rotation, location) = world.to_scale_rotation_translation();
            let rotation = if !rotation.is_finite() {
                glam::Quat::IDENTITY
            } else if rotation.w < 0. {
                -rotation
            } else {
                rotation
            };
            AudioPose { location, rotation, ..Default::default() }
        }).unwrap_or_default();
        if let Some(speaker) = speaker {
            let values = self.actions.entry(speaker.old()).or_insert_with(|| scene_actions(speaker));
            let values = values.as_ref().map(|plan| plan.evaluate(frame as f32));
            let get = |key| values.as_ref().map_or_else(|| speaker.float(key), |v| scalar(v, key, speaker, key));
            pose.pitch = get("pitch").clamp(0.1, 10.);
            pose.volume = get("volume");
        }
        pose
    }

    pub(super) fn listener(&mut self, scene: Record<'_>, frame: i32) -> AudioPose {
        let camera = scene.list("markers").filter(|m| m.int("frame") <= i64::from(frame) && m.ptr("camera") != 0)
            .max_by_key(|m| m.int("frame")).and_then(|m| m.follow("camera")).or_else(|| scene.follow("camera"));
        camera.map_or_else(AudioPose::default, |camera| self.pose(camera, None, frame))
    }

    pub(super) fn take_phase(&mut self, scene: u64, entry: u64, hz: f64) -> Phase {
        self.phase.remove(&(scene, entry, hz.to_bits())).unwrap_or_default()
    }

    pub(super) fn store_phase(&mut self, scene: u64, entry: u64, hz: f64, phase: Phase) {
        // Retaining prefixes makes backward seeks cheap, but a playback session
        // must not keep every speaker's entire timeline in memory.
        const MAX_FRAMES: usize = (16 << 20) / std::mem::size_of::<(f64, f64)>();
        if phase.frames.capacity() > MAX_FRAMES { return; }
        let retained = self.phase.values().map(|p| p.frames.capacity()).sum::<usize>();
        if self.phase.len() >= 64 || retained + phase.frames.capacity() > MAX_FRAMES { self.phase.clear(); }
        self.phase.insert((scene, entry, hz.to_bits()), phase);
    }
}

pub(super) fn speakers<'a>(scene: Record<'a>) -> impl Iterator<Item = (Record<'a>, Record<'a>)> {
    let mut seen = HashSet::new();
    scene.list("view_layers").flat_map(|v| v.list("object_bases")).filter_map(move |base| {
        let object = base.follow("object")?;
        if object.int("type") != 12 || !seen.insert(object.old()) || object.ptr("adt") == 0 { return None; }
        let sp = object.follow("data").filter(|v| v.int("flag") & 2 == 0 && v.ptr("sound") != 0)?;
        Some((object, sp))
    })
}

#[derive(Default)]
pub(super) struct Phase {
    // Per-frame input position and step, both measured in source seconds.
    first: i32,
    frames: Vec<(f64, f64)>,
}

impl Phase {
    pub(super) fn frame_phase(
        &mut self, frame: i32, begin: f64, per_frame: f64, hz: f64, duration: f64,
        mut pitch: impl FnMut(i32) -> anyhow::Result<f64>,
    ) -> anyhow::Result<Option<(f64, f64, f64)>> {
        let origin = (begin / per_frame).floor() as i32;
        let index = usize::try_from(i64::from(frame) - i64::from(origin))?;
        if self.frames.is_empty() { self.first = origin; }
        debug_assert_eq!(origin, self.first);
        let boundary = |f: i32| (f64::from(f) * per_frame).ceil().max(begin);
        while self.frames.len() <= index {
            let current = origin + self.frames.len() as i32;
            let source_time = self.frames.last().map_or(0., |&(phase, speed)| {
                phase + speed * ((boundary(current) - boundary(current - 1)) / hz)
            });
            if source_time >= duration { return Ok(None); }
            self.frames.push((source_time, pitch(current)?));
        }
        let (phase, speed) = self.frames[index];
        Ok(Some((phase, speed / hz, boundary(frame))))
    }
}

pub(super) fn interpolated(frame: f32, poses: &mut impl FnMut(i32) -> (AudioPose, AudioPose)) -> (AudioPose, AudioPose) {
    let floor = frame.floor();
    let f = floor as i32;
    let t = frame - floor;
    if t == 0. { return poses(f); }
    let p = [poses(f - 1), poses(f), poses(f + 1), poses(f + 2)];
    let t2 = t * t;
    let t3 = t2 * t;
    let read = |values: [f32;4]| {
        let [p0,p1,p2,p3] = values;
        (2.*t3-3.*t2+1.)*p1 + (-2.*t3+3.*t2)*p2
            + (t3-2.*t2+t)*(p2-p0)*0.5 + (t3-t2)*(p3-p1)*0.5
    };
    let pose = |p: [AudioPose; 4]| {
        let location = Vec3::from_array(std::array::from_fn(|i| read(p.map(|p| p.location[i]))));
        let rotation = glam::Quat::from_array(std::array::from_fn(|i| read(p.map(|p| p.rotation.to_array()[i]))));
        // Audaspace interpolates the four stored components, then uses its
        // look/up equations without normalizing the interpolated quaternion.
        AudioPose { location, rotation, pitch: read(p.map(|p| p.pitch)), volume: read(p.map(|p| p.volume)) }
    };
    (pose(p.map(|pair| pair.0)), pose(p.map(|pair| pair.1)))
}

pub(super) fn look(q: glam::Quat) -> Vec3 {
    Vec3::new(-2. * (q.w*q.y + q.x*q.z), 2. * (q.x*q.w - q.z*q.y),
        2. * (q.x*q.x + q.y*q.y) - 1.)
}

pub(super) fn up(q: glam::Quat) -> Vec3 {
    Vec3::new(2. * (q.x*q.y - q.w*q.z), 1. - 2. * (q.x*q.x + q.z*q.z),
        2. * (q.w*q.x + q.y*q.z))
}

pub(super) fn doppler(scene: Record<'_>, from: AudioPose, next: AudioPose,
    listener: AudioPose, next_listener: AudioPose, rate: f64) -> f64 {
    let ray = listener.location - from.location;
    let factor = scene.float("audio.doppler_factor");
    let speed = scene.float("audio.speed_of_sound");
    if ray == Vec3::ZERO || factor <= 0. || speed <= 0. { return f64::from(from.pitch); }
    let axis = ray.normalize();
    let v_source = axis.dot(next.location - from.location) * rate as f32 * factor;
    let v_listener = axis.dot(next_listener.location - listener.location) * rate as f32 * factor;
    f64::from(((speed - v_listener).max(0.) / (speed - v_source).max(speed * 0.001) * from.pitch).clamp(0.1, 10.))
}
