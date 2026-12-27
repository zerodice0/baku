use super::{Alive, Particle, Simulation};
use super::super::cache_geometry::{CacheInputCapture, ExternalCacheInputs};
use anyhow::{Context, Result};
use ba_blend::{Blend, hair::particle_birth::psys_frand};
use std::{collections::HashMap, path::PathBuf, sync::{Arc, Mutex}};

struct Source {
    file: Arc<Blend<'static>>,
    dir: PathBuf,
    object: u64,
    system: u64,
}

self_cell::self_cell! {
    struct Session {
        owner: Source,
        #[not_covariant]
        dependent: Playback,
    }
}

struct Playback<'a> {
    sim: Simulation<'a>,
    previous: Vec<[f32; 13]>,
    frame: Option<f32>,
    inputs: ExternalCacheInputs,
}

type Systems = HashMap<u64, Session>;
#[derive(Default)]
pub(crate) struct Cache(Mutex<(u64, Systems)>);

pub(crate) type PackedFrame = (Vec<u8>, Vec<String>);

impl Cache {
    pub(crate) fn frame(&self, revision: u64, file: impl FnOnce() -> Arc<Blend<'static>>, dir: PathBuf,
                        object: u64, system: u64, frame: f32) -> Result<PackedFrame> {
        let mut guard = self.0.lock().expect("particle playback lock");
        let (stored_revision, systems) = &mut *guard;
        if *stored_revision != revision {
            *stored_revision = revision;
            systems.clear();
        }
        if let Some(session) = systems.get_mut(&system) {
            let reusable = session.with_dependent(|source, p| source.dir == dir
                && p.frame.is_none_or(|last| last == frame || p.sim.substep_before(frame).is_some())
                && p.inputs.replay_if_current());
            if reusable { return session.with_dependent_mut(|_, p| p.frame(frame)); }
            systems.remove(&system);
        }
        let capture = CacheInputCapture::begin(true);
        let source = Source { file: file(), dir, object, system };
        let mut session = Session::try_new(source, |s| {
            let object = s.file.object(s.object).context("missing particle emitter")?;
            let ps = s.file.get(s.object).and_then(|owner| owner.local_get(s.system))
                .context("missing particle system")?;
            let mesh = s.file.mesh(object.data)?;
            let sim = Simulation::new(&s.file, &s.dir, &object, ps, &mesh)?;
            Ok::<_, anyhow::Error>(Playback { sim, previous: Vec::new(), frame: None, inputs: ExternalCacheInputs::default() })
        })?;
        let inputs = capture.finish();
        let packed = session.with_dependent_mut(|_, p| {
            p.inputs = inputs;
            p.frame(frame)
        })?;
        systems.insert(system, session);
        Ok(packed)
    }
}

impl Playback<'_> {
    fn frame(&mut self, frame: f32) -> Result<PackedFrame> {
        if self.frame != Some(frame) {
            let capture = CacheInputCapture::begin(true);
            self.previous.clear();
            if let Some(before) = self.sim.substep_before(frame) {
                self.previous.extend(self.sim.advance(before)?.iter().map(state));
            }
            self.sim.advance(frame)?;
            self.frame = Some(frame);
            self.inputs.extend(capture.finish());
        }
        let fraction = self.sim.part.int("disp") as f32 / 100.;
        let packed = pack_rows(self.sim.rows(), &self.previous, self.sim.seed, fraction);
        Ok((packed, self.sim.notices.clone()))
    }
}

pub(crate) fn pack_rows(rows: &[Particle], previous: &[[f32; 13]], seed: i64, fraction: f32) -> Vec<u8> {
    let mut packed = Vec::with_capacity(rows.len() * 128);
    for (i, row) in rows.iter().enumerate() {
        let alive = match row.alive { Alive::Unborn => 0., Alive::Alive => 1., Alive::Dying => 2., Alive::Dead => 3. };
        let values = [row.birth, row.death, (row.death - row.birth).max(0.), row.size, alive,
            if psys_frand(seed, row.index) <= fraction { 1. } else { 0. }];
        packed.extend_from_slice(bytemuck::cast_slice(&state(row)));
        packed.extend_from_slice(bytemuck::cast_slice(previous.get(i).unwrap_or(&[0.; 13])));
        packed.extend_from_slice(bytemuck::cast_slice(&values));
    }
    packed
}

fn state(p: &Particle) -> [f32; 13] {
    let (x, v, a, q) = (p.position, p.velocity, p.angular, p.rotation);
    [x.x, x.y, x.z, v.x, v.y, v.z, a.x, a.y, a.z, q.w, q.x, q.y, q.z]
}
