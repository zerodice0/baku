//! Legacy particle dynamics, in Blender's frame and world-space convention.
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend, Value,
    hair::particle_birth::{MAX_PARTICLES, Rng, Root, psys_frand, psys_frand_vec, roots},
    mesh::Mesh,
};
use glam::{Mat3, Mat4, Quat, Vec3};
use std::path::Path;

#[path = "particle_boids.rs"]
mod boids;
#[path = "particle_collisions.rs"]
mod collisions;
#[path = "particle_coupling.rs"]
mod coupling;
#[path = "particle_fields.rs"]
mod fields;
#[path = "particle_hair_dynamics.rs"]
pub(crate) mod hair_dynamics;
#[path = "particle_history.rs"]
mod history;
#[path = "particle_influences.rs"]
pub(crate) mod influences;
#[path = "particle_paths.rs"]
pub(crate) mod paths;
#[path = "particle_sph.rs"]
mod sph;
#[path = "particle_texture.rs"]
mod texture;
use fields::{Field, Sample as FieldSample};

#[derive(Clone, Copy, Debug)]
pub struct Particle {
    pub index: u32,
    pub position: Vec3,
    pub velocity: Vec3,
    pub rotation: Quat,
    pub angular: Vec3,
    pub boid_acceleration: Vec3,
    pub boid_health: f32,
    pub boid_mode: i16,
    sph_density: f32,
    boid_down: Vec3,
    boid_ground: u64,
    pub birth: f32,
    pub death: f32,
    pub size: f32,
    pub alive: Alive,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Alive {
    Unborn,
    Alive,
    Dying,
    Dead,
}
impl Alive {
    pub fn name(self) -> &'static str {
        match self {
            Self::Unborn => "UNBORN",
            Self::Alive => "ALIVE",
            Self::Dying => "DYING",
            Self::Dead => "DEAD",
        }
    }
    pub fn visible(self, flag: i64) -> bool {
        match self {
            Self::Unborn => flag & (1 << 5) != 0,
            Self::Alive | Self::Dying => true,
            Self::Dead => flag & (1 << 6) != 0,
        }
    }
}

fn scene<'a>(file: &'a Blend<'a>) -> Option<Value<'a>> {
    file.ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .or_else(|| file.ids("SC").next())
}
fn world(file: &Blend<'_>, old: u64) -> Mat4 {
    file.object_world(old)
        .or_else(|| file.object(old).map(|o| o.matrix_world))
        .map_or(Mat4::IDENTITY, |m| Mat4::from_cols_array_2d(&m))
}

pub struct Simulation<'a> {
    part: Value<'a>,
    file: &'a Blend<'a>,
    dir: &'a Path,
    previous_positions: Option<(f32, Vec<Vec3>)>,
    history: Option<history::History<'a>>,
    emitter: Option<EmitterMotion>,
    frame_cage: Option<(f32, history::Frame)>,
    seed: i64,
    particles: Vec<Particle>,
    initial: Vec<Particle>,
    roots: Vec<Root>,
    texture: Option<(influences::Influences, Mesh)>,
    fields: Vec<Field<'a>>,
    own_fields: bool,
    has_guides: bool,
    colliders: Vec<collisions::Collider<'a>>,
    boids: Option<boids::Flock<'a>>,
    fluid: Option<sph::Fluid<'a>>,
    fluid_targets: Vec<coupling::Target<'a>>,
    timeline: Option<Box<coupling::Timeline<'a>>>,
    fluid_base_step: f32,
    keyed: Vec<(f32, f32, Vec<Vec3>)>,
    gravity: Vec3,
    boid_gravity: f32,
    damage: Vec<coupling::Damage>,
    charge: f32,
    timestep: f32,
    steps: usize,
    current: f32,
    pub notices: Vec<String>,
}

struct EmitterMotion {
    owner: u64,
    transform: bool,
    deform: bool,
    modifier: u64,
    mesh: Mesh,
    reference: Option<Mesh>,
    current: Option<Mesh>,
    count: usize,
}

impl EmitterMotion {
    fn sample(&self, mut root: Root, transform: Mat4, part: Value<'_>, seed: i64) -> Particle {
        let mesh = self
            .current
            .as_ref()
            .or(self.reference.as_ref())
            .unwrap_or(&self.mesh);
        if let (Some(mesh), Some(reference)) = (&self.current, &self.reference) {
            if part.int("from") == 0 {
                if let Some(p) = mesh.positions.get(root.element) {
                    root.position = *p;
                }
                if let Some(n) = mesh.normals.get(root.element) {
                    root.normal = *n;
                }
            } else if let (Some(vertices), Some(orig)) = (
                mesh.face_verts(root.element),
                reference.face_verts(root.element),
            ) {
                let mut position = Vec3::from(root.position);
                for ((&a, &b), w) in vertices.iter().zip(orig).zip(root.weights) {
                    position += (Vec3::from(mesh.positions[a as usize])
                        - Vec3::from(reference.positions[b as usize]))
                        * w;
                }
                root.position = position.into();
                let [a, b, c] = [vertices[0], vertices[1], vertices[2]]
                    .map(|i| Vec3::from(mesh.positions[i as usize]));
                let normal = if vertices.len() == 4 {
                    (c - a).cross(Vec3::from(mesh.positions[vertices[3] as usize]) - b)
                } else {
                    (b - a).cross(c - a)
                };
                root.normal = normal.normalize_or_zero().into();
            }
        }
        birth(root, mesh, transform, part, seed, self.count)
    }
}

impl<'a> Simulation<'a> {
    pub fn new(
        file: &'a Blend<'a>,
        dir: &'a Path,
        object: &ba_blend::scene::Object,
        system: Value<'a>,
        mesh: &Mesh,
    ) -> Result<Self> {
        let mut simulation = Self::new_inner(file, dir, object, system, mesh)?;
        simulation.timeline = coupling::Timeline::build(&mut simulation, system.old())?;
        Ok(simulation)
    }

    fn new_inner(
        file: &'a Blend<'a>,
        dir: &'a Path,
        object: &ba_blend::scene::Object,
        system: Value<'a>,
        mesh: &Mesh,
    ) -> Result<Self> {
        let owner = object.old;
        let part = system.follow("part").context("missing particle settings")?;
        ensure!(part.int("type") == 0, "not an emitter particle system");
        let physics = part.int("phystype");
        ensure!((0..=4).contains(&physics), "unknown particle physics type");
        let count = ba_blend::hair::particle_birth::distribution_count(part)
            .context("particle count or grid resolution exceeds the evaluation limit")?;
        let timestep = part.float("timetweak") * 0.04;
        ensure!(
            timestep.is_finite() && timestep >= 0.,
            "invalid particle timestep"
        );
        let steps = usize::try_from(part.int("subframes"))?
            .checked_add(1)
            .context("particle subframe overflow")?;
        ensure!(
            steps <= 1001,
            "particle subframes exceed the evaluation limit"
        );
        let mut notices = Vec::new();
        let modifier = object.modifiers.iter().position(|m| {
            m.kind == "PARTICLE_SYSTEM"
                && file
                    .get(m.old)
                    .is_some_and(|v| v.ptr("psys") == system.old())
        });
        let moving = history::moving(file, object);
        let deform = history::deforming(file, object);
        let source = mesh;
        let evaluated = modifier
            .filter(|i| {
                object.modifiers[..*i]
                    .iter()
                    .any(|m| m.show_render && !super::skip_in_stack(&m.kind))
            })
            .and_then(|i| {
                let (skins, worlds, poses) =
                    (Default::default(), Default::default(), Default::default());
                let nodes = super::NodesContext::new(&[], &skins, &worlds, &poses);
                match super::hair_emitter_pair(
                    file,
                    mesh,
                    object,
                    object.modifiers[i].old,
                    part.int("use_modifier_stack") != 0,
                    &mut 2_000_000,
                    &nodes,
                ) {
                    Ok((mesh, _)) => Some(mesh),
                    Err(e) => {
                        notices.push(format!(
                            "emitter modifier stack uses its undeformed cage: {e:#}"
                        ));
                        None
                    }
                }
            });
        let mesh = evaluated.as_ref().unwrap_or(mesh);
        let mut sample = roots(mesh, system, part, count)
            .context("particle emission distribution or topology is not evaluated")?;
        let transform = world(file, owner);
        let seed = system.int("seed");
        if part.int("time_flag") != 0 && physics != 4 {
            notices
                .push("adaptive particle subframes use the authored fixed subframe count".into());
        }
        let mapping = influences::Influences::new(part, mesh, &mut notices);
        let texture = mapping.any(influences::INIT | influences::VELOCITY | influences::PHYSICS);
        if part.ptr("adt") != 0 {
            notices.push("animated particle settings are sampled at the current frame".into());
        }
        let mut particles = Vec::with_capacity(sample.len());
        sample.retain(|&root| {
            let mut p = birth(root, mesh, transform, part, seed, count);
            if texture {
                let normalized_index = root.birth_index as f32 / count as f32;
                let mut values = [1.; 14];
                values[0] = normalized_index;
                let values = mapping.sample(
                    mesh,
                    root,
                    influences::Coordinate {
                        world: p.position,
                        age: 0.,
                        normalized_index,
                    },
                    influences::INIT | influences::VELOCITY,
                    values,
                );
                if values[2] < psys_frand(seed, root.birth_index as u32 + 125) {
                    return false;
                }
                let life = p.death - p.birth;
                p.birth = part.float("sta") + (part.float("end") - part.float("sta")) * values[0];
                p.death = p.birth + life * values[1];
                p.velocity *= values[5];
                p.size *= values[3];
            }
            particles.push(p);
            true
        });
        let emitter = (moving || deform).then(|| EmitterMotion {
            owner,
            transform: moving,
            deform,
            modifier: modifier.map_or(0, |i| object.modifiers[i].old),
            mesh: source.clone(),
            reference: deform.then(|| mesh.clone()),
            current: None,
            count,
        });
        let active = scene(file);
        let gravity = active
            .filter(|s| s.int("physics_settings.flag") & 1 != 0)
            .map_or(Vec3::ZERO, |s| {
                s.floats::<3>("physics_settings.gravity").into()
            })
            * part
                .follow("effector_weights")
                .map_or(1., |p| p.float("global_gravity"));
        let field_weights = part
            .follow("effector_weights")
            .map_or([1.; 14], |w| w.floats::<14>("weight"));
        let field_group = part
            .follow("effector_weights")
            .map_or(0, |w| w.ptr("group"));
        let collision_group = part.ptr("collision_group");
        let scoped = |target: u64, group: u64| {
            group == 0
                || file
                    .get(group)
                    .is_some_and(|c| c.list("gobject").any(|l| l.ptr("ob") == target))
        };
        let mut fields = Vec::new();
        let mut own_fields = false;
        let mut colliders = Vec::new();
        let weight = |pd: Value<'_>| {
            usize::try_from(pd.int("forcefield"))
                .ok()
                .and_then(|i| field_weights.get(i))
                .copied()
                .unwrap_or(0.)
                * field_weights[0]
        };
        if matches!(physics, 1 | 3 | 4) {
            let bases: std::collections::HashSet<_> = active
                .and_then(|sc| sc.list("view_layers").next())
                .map(|layer| {
                    layer
                        .list("object_bases")
                        .map(|b| b.ptr("object"))
                        .collect()
                })
                .unwrap_or_default();
            for ob in file
                .objects()
                .filter(|o| bases.is_empty() || bases.contains(&o.old))
            {
                let Some(raw) = file.get(ob.old) else {
                    continue;
                };
                if scoped(ob.old, field_group) {
                    for src in raw.list("particlesystem").take(256) {
                        let Some(src_part) = src.follow("part").filter(|p| p.int("type") == 0)
                        else {
                            continue;
                        };
                        let own = src.old() == system.old();
                        if own && part.int("flag") & (1 << 22) == 0 {
                            continue;
                        }
                        for key in ["pd", "pd2"] {
                            let Some(pd) =
                                src_part.follow(key).filter(|p| p.int("forcefield") != 0)
                            else {
                                continue;
                            };
                            let w = weight(pd);
                            if w > 0.
                                && let Some(field) = Field::from_particles(
                                    src,
                                    src_part,
                                    pd,
                                    own,
                                    ob.old,
                                    w,
                                    &mut notices,
                                )
                            {
                                own_fields |= field.own_source();
                                fields.push(field);
                            }
                        }
                    }
                }
                if ob.old == owner {
                    continue;
                }
                let Some(pd) = raw.follow("pd") else {
                    continue;
                };
                let kind = pd.int("forcefield");
                if kind != 0 && scoped(ob.old, field_group) {
                    let weight = weight(pd);
                    if weight > 0.
                        && let Some(field) = Field::new(file, &ob, pd, weight, &mut notices)
                    {
                        fields.push(field);
                    }
                }
                if pd.int("deflect") != 0
                    && scoped(ob.old, collision_group)
                    && ob
                        .modifiers
                        .iter()
                        .any(|m| m.kind == "COLLISION" && m.show_viewport)
                {
                    if let Some(collider) = collisions::Collider::new(file, &ob, pd) {
                        colliders.push(collider);
                    } else {
                        notices.push(format!(
                            "particle collision mesh '{}' is not evaluated",
                            ob.name
                        ));
                    }
                }
            }
        }
        let boids = if physics == 3 {
            ensure!(
                count <= 4096,
                "boid neighbor search exceeds the evaluation limit"
            );
            let flock = boids::Flock::new(file, system, owner, part, &mut notices)?;
            Some(flock)
        } else {
            None
        };
        let mut fluid_targets = Vec::new();
        let fluid = if physics == 4 {
            ensure!(count <= 16384, "particle fluid count exceeds SPH budget");
            for target in system.list("targets").take(9) {
                let Some(target) = coupling::Target::resolve(file, owner, target) else {
                    notices.push("SPH target chain stops at an unresolved particle system".into());
                    break;
                };
                if target.system.old() != system.old() {
                    fluid_targets.push(target);
                }
            }
            Some(sph::Fluid::new(part)?)
        } else {
            None
        };
        let keyed = if physics == 2 {
            keyed_targets(file, owner, system, count, &mut notices)
        } else {
            Vec::new()
        };
        let cache_start = system
            .follow("pointcache")
            .map_or(1., |c| c.int("startframe") as f32);
        let start = part.float("sta");
        ensure!(
            start.is_finite() && cache_start.is_finite(),
            "invalid particle frame range"
        );
        let current = start.trunc().min(cache_start);
        let initial = particles.clone();
        for p in &mut particles {
            if p.birth <= current {
                p.alive = Alive::Alive;
                if physics == 1 && part.int("flag") & (1 << 9) == 0 {
                    p.rotation = Quat::IDENTITY;
                }
            }
        }
        let history = (emitter.is_some()
            || fields.iter().any(|f| f.moving_object.is_some())
            || colliders.iter().any(|c| c.motion_object().is_some()))
        .then(|| history::History::new(file, dir));
        let mut sim = Self {
            part,
            file,
            dir,
            previous_positions: None,
            history,
            frame_cage: None,
            seed,
            particles,
            initial,
            roots: if texture || emitter.is_some() {
                sample
            } else {
                Vec::new()
            },
            texture: texture.then(|| (mapping, mesh.clone())),
            emitter,
            has_guides: fields.iter().any(Field::is_guide),
            fields,
            own_fields,
            colliders,
            boids,
            fluid,
            fluid_targets,
            timeline: None,
            fluid_base_step: 1. / steps as f32,
            keyed,
            gravity,
            boid_gravity: active
                .filter(|s| s.int("physics_settings.flag") & 1 != 0)
                .map_or(0., |s| s.floats::<3>("physics_settings.gravity")[2]),
            damage: Vec::new(),
            charge: ["pd", "pd2"]
                .into_iter()
                .filter_map(|key| part.follow(key))
                .filter(|pd| pd.int("forcefield") == 8)
                .map(|pd| pd.float("f_strength"))
                .sum(),
            timestep,
            steps,
            current,
            notices,
        };
        if sim.history.is_some() {
            sim.prepare_motion(current)?;
            for i in 0..sim.particles.len() {
                let mut sample = sim
                    .sample_emitter(i, current, current, 0.)?
                    .unwrap_or(sim.initial[i]);
                sample.alive = sim.particles[i].alive;
                sim.initial[i] = sample;
                sim.particles[i] = sample;
            }
        }
        Ok(sim)
    }

    pub(crate) fn rows(&self) -> &[Particle] {
        &self.particles
    }

    fn step_cost(&self) -> usize {
        let rows = self.particles.len();
        let neighbors = self
            .fields
            .iter()
            .map(Field::cost)
            .sum::<usize>()
            .max(if self.boids.is_some() { rows } else { 1 });
        rows.saturating_mul(neighbors).saturating_mul(self.steps)
    }

    fn dependencies(&self) -> impl Iterator<Item = coupling::Target<'a>> + '_ {
        self.fields
            .iter()
            .filter_map(Field::peer)
            .chain(self.fluid_targets.iter().copied())
            .chain(self.boids.iter().flat_map(boids::Flock::targets))
    }

    pub fn advance(&mut self, frame: f32) -> Result<&[Particle]> {
        if let Some(mut timeline) = self.timeline.take() {
            let result = timeline.advance(self, frame);
            self.timeline = Some(timeline);
            result?;
            Ok(&self.particles)
        } else {
            self.advance_inner(frame, None)
        }
    }

    fn advance_inner(
        &mut self,
        frame: f32,
        peers: Option<&coupling::Snapshots<'_>>,
    ) -> Result<&[Particle]> {
        ensure!(frame.is_finite(), "invalid particle evaluation frame");
        if frame < self.current {
            return Ok(&self.particles);
        }
        let passes = (frame - self.current).ceil() as usize;
        let adaptive = self.fluid.is_some() && self.part.int("time_flag") & 1 != 0;
        let work = passes
            .saturating_mul(if adaptive { 101 } else { self.steps })
            .saturating_mul(self.particles.len());
        ensure!(
            passes <= 100_000
                && work <= 100_000_000
                && work.saturating_mul(self.fields.iter().map(Field::cost).sum::<usize>().max(1))
                    <= 250_000_000
                && (self.boids.is_none()
                    || work.saturating_mul(self.particles.len()) <= 250_000_000),
            "particle evaluation step budget exceeded"
        );
        let mut at = self.current;
        while at < frame {
            let base = at.floor();
            let fraction = at - base;
            let next = if adaptive {
                if fraction > 0. && fraction + self.fluid_base_step * 1.5 >= 1. {
                    base + 1.
                } else {
                    (at + self.fluid_base_step).min(base + 1.)
                }
            } else {
                base + ((fraction * self.steps as f32 + 1e-4).floor() + 1.) / self.steps as f32
            }
            .min(frame);
            ensure!(next > at, "particle subframe precision exceeded");
            if let Some((sample, positions)) = &mut self.previous_positions
                && next == *sample
            {
                positions.extend(self.particles.iter().map(|p| p.position));
            }
            self.step(at, next, peers)?;
            at = next;
        }
        self.current = frame;
        Ok(&self.particles)
    }

    fn prepare_motion(&mut self, frame: f32) -> Result<()> {
        let Some(history) = &mut self.history else {
            return Ok(());
        };
        let end = frame.ceil();
        if self.frame_cage.as_ref().is_some_and(|(t, _)| *t == end) {
            return Ok(());
        }
        let stage = history.sample(end, true)?;
        if let Some(emitter) = &mut self.emitter
            && emitter.deform
        {
            let mesh = stage.cage(
                self.file,
                emitter.owner,
                emitter.modifier,
                self.part.int("use_modifier_stack") != 0,
            )?;
            let original = emitter.reference.as_ref().unwrap();
            ensure!(
                mesh.face_offsets == original.face_offsets
                    && mesh.corner_verts == original.corner_verts,
                "particle emitter modifier changes topology during simulation"
            );
            emitter.current = Some(mesh);
        }
        for f in &mut self.fields {
            if let Some(ob) = f.moving_object {
                f.transform(stage.world(self.file, ob));
            }
        }
        if self.colliders.iter().any(|c| c.motion_object().is_some()) {
            let before = if self
                .frame_cage
                .as_ref()
                .is_some_and(|(t, _)| *t == end - 1.)
            {
                self.frame_cage.take().unwrap().1
            } else {
                history.sample(end - 1., true)?
            };
            for c in &mut self.colliders {
                c.sample_motion(self.file, &before, &stage, end)?;
            }
        }
        self.frame_cage = Some((end, stage));
        Ok(())
    }

    fn sample_emitter(
        &mut self,
        i: usize,
        time: f32,
        frame: f32,
        dt: f32,
    ) -> Result<Option<Particle>> {
        let Some(em) = &self.emitter else {
            return Ok(None);
        };
        let matrix = if em.transform && time != frame.ceil() {
            self.history
                .as_mut()
                .unwrap()
                .sample(time, false)?
                .world(self.file, em.owner)
        } else {
            self.frame_cage
                .as_ref()
                .unwrap()
                .1
                .world(self.file, em.owner)
        };
        let mut sample = em.sample(self.roots[i], matrix, self.part, self.seed);
        if dt > 0. && self.part.int("phystype") != 3 && self.part.float("obfac") != 0. {
            sample.velocity +=
                (sample.position - self.particles[i].position) * (self.part.float("obfac") / dt);
        }
        if let Some((texture, mesh)) = &self.texture {
            let start = self.initial[i];
            sample.birth = start.birth;
            sample.death = start.death;
            sample.size = start.size;
            if texture.any(influences::VELOCITY) {
                let a = texture.sample(
                    mesh,
                    self.roots[i],
                    influences::Coordinate {
                        world: sample.position,
                        age: 0.,
                        normalized_index: i as f32 / self.particles.len() as f32,
                    },
                    influences::VELOCITY,
                    [1.; 14],
                );
                sample.velocity *= a[5];
            }
        }
        Ok(Some(sample))
    }

    fn step(
        &mut self,
        old: f32,
        frame: f32,
        peers: Option<&coupling::Snapshots<'_>>,
    ) -> Result<()> {
        self.prepare_motion(frame)?;
        let mut rng = Rng::from_random(
            31415926u32
                .wrapping_add(frame as u32)
                .wrapping_add(self.seed as u32),
        );
        let parameters = self.part;
        let physics = parameters.int("phystype");
        let flags = parameters.int("flag");
        for field in &mut self.fields {
            field.prepare(frame);
        }
        let prev = (self.boids.is_some() || self.fluid.is_some() || self.own_fields)
            .then(|| self.particles.clone());
        let own = if self.own_fields {
            prev.as_deref().unwrap_or(&[])
        } else {
            &[]
        };
        let count = self.particles.len();
        for i in 0..count {
            let state = self.particles[i];
            let factors = self.texture.as_ref().map_or([1.; 14], |(tx, mesh)| {
                tx.sample(
                    mesh,
                    self.roots[i],
                    influences::Coordinate {
                        world: state.position,
                        age: (frame - state.birth) / (state.death - state.birth).max(1e-8),
                        normalized_index: i as f32 / count as f32,
                    },
                    influences::SIZE | influences::PHYSICS,
                    [1.; 14],
                )
            });
            let born = state.birth > old && state.birth <= frame;
            let moving = if born
                || (physics == 0 && state.death > old)
                || (state.alive == Alive::Unborn
                    && (flags & (1 << 5) != 0 || state.birth < frame + 1.))
            {
                self.sample_emitter(
                    i,
                    if born { state.birth } else { frame.ceil() },
                    frame,
                    (frame - old) * self.timestep,
                )?
            } else {
                None
            };
            let (earlier, current) = self.particles.split_at_mut(i);
            let p = &mut current[0];
            if frame < p.birth || old >= p.death || p.alive == Alive::Dead {
                if old >= p.death {
                    p.alive = Alive::Dead;
                } else if p.alive == Alive::Unborn
                    && let Some(sample) = moving
                {
                    *p = sample;
                }
                continue;
            }
            if born || moving.is_some() {
                *p = moving.unwrap_or(self.initial[i]);
            }
            let end = frame.min(p.death);
            let dt = (end - old.max(p.birth)).max(0.) * self.timestep;
            p.alive = if end == p.death {
                Alive::Dying
            } else {
                Alive::Alive
            };
            if self
                .texture
                .as_ref()
                .is_some_and(|(t, _)| t.any(influences::SIZE))
            {
                p.size = parameters.float("size")
                    * (1. - parameters.float("randsize") * psys_frand(self.seed, i as u32 + 1))
                    * factors[3];
            }
            let previous = *p;
            let mass = (parameters.float("mass")
                * if flags & (1 << 16) != 0 { p.size } else { 1. })
            .max(1e-8);
            match physics {
                0 => {}
                1 | 4 => {
                    if dt > 0. {
                        let gravity = self.gravity * factors[10];
                        let radius = p.size;
                        let drag = parameters.float("dragfac") * radius * radius;
                        let brown = parameters.float("brownfac");
                        let mut angular = previous.angular;
                        let mut sample = FieldSample {
                            index: i,
                            position: p.position,
                            velocity: p.velocity,
                            size: radius,
                            charge: self.charge,
                            timestep: self.timestep,
                            rotation: (flags & (1 << 14) != 0).then_some(p.rotation),
                        };
                        let mut acceleration = |x: Vec3, v: Vec3, _stage: f32| {
                            let mut force = Vec3::ZERO;
                            sample.position = x;
                            sample.velocity = v;
                            for f in &mut self.fields {
                                force +=
                                    f.apply(&sample, own, peers, &self.colliders, &mut angular);
                            }
                            force = force * factors[6] - v * (drag * v.length());
                            if brown != 0. {
                                force += Vec3::new(
                                    rng.get_float() - 0.5,
                                    rng.get_float() - 0.5,
                                    rng.get_float() - 0.5,
                                ) * brown;
                            }
                            force * (1. / mass) + gravity
                        };
                        integrate(p, &mut acceleration, dt, parameters.int("integrator"), born);
                        p.angular = angular;
                        p.velocity *= 1. - parameters.float("dampfac") * factors[11] * 25. * dt;
                        if self.has_guides {
                            let age =
                                ((frame - p.birth) / (p.death - p.birth).max(1e-8)).clamp(0., 1.);
                            let root = self.initial[i].position;
                            let (guide, strength) = self
                                .fields
                                .iter()
                                .filter_map(|f| f.guide(root, age))
                                .fold((Vec3::ZERO, 0.), |(sum, total), (at, w)| {
                                    (sum + at * w, total + w)
                                });
                            if strength > 0. {
                                p.position =
                                    p.position.lerp(guide / strength.max(1.), strength.min(1.));
                                p.velocity = (p.position - state.position) / dt;
                            }
                        }
                        if physics == 4 {
                            continue;
                        }
                        let radius = if flags & (1 << 13) != 0 {
                            radius
                        } else {
                            0.001
                        };
                        collisions::check(
                            &self.colliders,
                            p,
                            previous,
                            radius,
                            dt,
                            old.max(p.birth),
                            end,
                            self.timestep,
                            flags,
                            &mut rng,
                        );
                    }
                    if flags & (1 << 9) == 0 {
                        p.rotation = Quat::IDENTITY;
                    } else if flags & (1 << 14) != 0 && dt > 0. {
                        rotate(p, previous, parameters, dt);
                    }
                }
                2 => {
                    if let Some(loc) =
                        sample_keyed(&self.keyed, i, *p, frame, parameters.int("keyed_loops"))
                    {
                        p.position = loc;
                    }
                }
                3 => {
                    if let (Some(b), Some(prev)) = (&self.boids, &prev) {
                        let dt = (frame - old) * self.timestep;
                        let sample = FieldSample {
                            index: i,
                            position: p.position,
                            velocity: p.velocity,
                            size: p.size,
                            charge: self.charge,
                            timestep: self.timestep,
                            rotation: None,
                        };
                        let mut angular = Vec3::ZERO;
                        let force = self
                            .fields
                            .iter_mut()
                            .map(|f| f.apply(&sample, own, peers, &self.colliders, &mut angular))
                            .sum();
                        b.step(
                            i,
                            p,
                            prev,
                            earlier,
                            dt,
                            frame,
                            self.seed,
                            force,
                            &self.fields,
                            &sample,
                            mass,
                            self.boid_gravity,
                            &mut rng,
                            &self.colliders,
                            peers,
                            &mut self.damage,
                            self.timestep,
                            frame,
                        );
                        if dt > 0. && p.alive != Alive::Dying {
                            let radius = p.size;
                            collisions::check(
                                &self.colliders,
                                p,
                                previous,
                                radius,
                                dt,
                                old,
                                frame,
                                self.timestep,
                                flags,
                                &mut rng,
                            );
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
        if let (Some(fluid), Some(previous)) = (&mut self.fluid, prev.as_deref()) {
            let adaptive = parameters.int("time_flag") & 1 != 0;
            let targets = self
                .fluid_targets
                .iter()
                .filter_map(|target| peers.and_then(|p| p.get(&target.system.old())));
            let mut ctx = fluid.step(previous, &self.particles, targets, adaptive, frame - old);
            for (i, (p, before)) in self.particles.iter_mut().zip(previous).enumerate() {
                if !matches!(p.alive, Alive::Alive | Alive::Dying) {
                    continue;
                }
                let start = old.max(p.birth);
                let end = frame.min(p.death);
                let dt = (end - start) * self.timestep;
                if dt <= 0. {
                    continue;
                }
                let external = (p.velocity - before.velocity) / dt;
                let alive = p.alive;
                let (birth, death, size) = (p.birth, p.death, p.size);
                *p = Particle {
                    birth,
                    death,
                    size,
                    alive,
                    sph_density: ctx.density(i),
                    ..*before
                };
                let state = *p;
                let mut acceleration = |co, v, stage| {
                    external
                        + fluid.force(
                            &mut ctx,
                            i,
                            state,
                            co,
                            v,
                            stage,
                            (frame - old) * self.timestep,
                            self.gravity,
                        )
                };
                integrate(
                    p,
                    &mut acceleration,
                    dt,
                    parameters.int("integrator"),
                    false,
                );
                let radius = if flags & (1 << 13) != 0 { size } else { 0.001 };
                collisions::check(
                    &self.colliders,
                    p,
                    state,
                    radius,
                    dt,
                    start,
                    end,
                    self.timestep,
                    flags,
                    &mut rng,
                );
                if flags & (1 << 9) == 0 {
                    p.rotation = Quat::IDENTITY;
                } else if flags & (1 << 14) != 0 {
                    rotate(p, state, parameters, dt);
                }
                ctx.update(i, p.position);
            }
            if adaptive {
                let base = 1. / self.steps as f32;
                let min = (1. / 101.0_f32).min(base);
                let target = if ctx.courant > 0. {
                    self.fluid_base_step * parameters.float("courant_target") / ctx.courant
                } else {
                    1.
                };
                let target = target.clamp(min, base);
                self.fluid_base_step = if target > self.fluid_base_step {
                    self.fluid_base_step + (target - self.fluid_base_step) * 0.1
                } else {
                    target
                };
            }
        }
        Ok(())
    }
}

fn birth(
    root: Root,
    mesh: &Mesh,
    transform: Mat4,
    part: Value<'_>,
    seed: i64,
    count: usize,
) -> Particle {
    let i = root.birth_index as u32;
    let frame = part.float("sta");
    let birth = frame + (part.float("end") - frame) * (i as f32 / count as f32);
    let death =
        birth + part.float("lifetime") * (1. - part.float("randlife") * psys_frand(seed, i + 21));
    let size = part.float("size") * (1. - part.float("randsize") * psys_frand(seed, i + 1));
    let normal = transform
        .transform_vector3(root.normal.into())
        .normalize_or_zero();
    let position = transform.transform_point3(root.position.into());
    if part.int("phystype") == 3 {
        let angular = if normal.z.abs() == 1. {
            (position - transform.w_axis.truncate()).normalize_or_zero()
        } else {
            normal
        };
        let random = transform
            .transform_vector3(Vec3::from(psys_frand_vec(seed, i + 10)) * 2. - Vec3::ONE)
            .normalize_or_zero();
        let forward = (angular - random * angular.dot(random)).normalize_or_zero();
        let rotation = if forward == Vec3::ZERO || random == Vec3::ZERO {
            Quat::IDENTITY
        } else {
            Quat::from_mat3(&Mat3::from_cols(forward, -random.cross(forward), -random)).normalize()
        };
        return Particle {
            index: i,
            position,
            velocity: Vec3::ZERO,
            rotation,
            angular,
            boid_acceleration: Vec3::ZERO,
            boid_health: part.follow("boids").map_or(1., |b| b.float("health")),
            boid_mode: 0,
            sph_density: 0.,
            boid_ground: 0,
            boid_down: random,
            birth,
            death,
            size,
            alive: Alive::Unborn,
        };
    }
    let axes = [transform.x_axis, transform.y_axis, transform.z_axis]
        .map(|v| v.truncate().normalize_or_zero());
    let mut tangent = Vec3::ZERO;
    if part.int("from") != 0
        && let Some(face) = mesh.face_verts(root.element)
        && face.len() >= 3
    {
        let points = [face[0], face[1], face[2]].map(|v| Vec3::from(mesh.positions[v as usize]));
        let v = (points[1] - points[2]).normalize_or_zero();
        let u = (points[0] - points[1]).normalize_or_zero();
        let angle = std::f32::consts::PI * part.float("tanphase");
        tangent = transform.transform_vector3(v * -angle.cos() - u * angle.sin());
        tangent = (tangent - normal * tangent.dot(normal)).normalize_or_zero();
    }
    let object_velocity = part.floats::<3>("ob_vel");
    let mut velocity = normal * part.float("normfac") + tangent * part.float("tanfac");
    for (axis, factor) in axes.into_iter().zip(object_velocity) {
        velocity += axis * factor;
    }
    if part.float("randfac") != 0. {
        let random = Vec3::from(psys_frand_vec(seed, i + 10)) * 2. - Vec3::ONE;
        velocity += transform.transform_vector3(random).normalize_or_zero() * part.float("randfac");
    }
    let rot_mode = part.int("rotmode");
    let orientation = match rot_mode {
        1 | 9 => normal,
        2 => velocity,
        3..=5 => [Vec3::X, Vec3::Y, Vec3::Z][rot_mode as usize - 3],
        6..=8 => axes[rot_mode as usize - 6],
        _ => Vec3::ZERO,
    };
    let mut rotation = track(orientation);
    if rot_mode != 0 {
        let random = part.float("randrotfac");
        if random != 0. {
            let q = (Quat::from_xyzw(
                psys_frand(seed, i + 17) * 2. - 1.,
                psys_frand(seed, i + 18) * 2. - 1.,
                psys_frand(seed, i + 19) * 2. - 1.,
                psys_frand(seed, i + 16) * 2. - 1.,
            ))
            .normalize();
            rotation = rotation.slerp(q, random);
        }
        rotation *= Quat::from_rotation_x(
            std::f32::consts::PI
                * (part.float("phasefac") + part.float("randphasefac") * psys_frand(seed, i + 20)),
        );
    }
    let angular = match part.int("avemode") {
        2 => transform
            .transform_vector3(Vec3::from(psys_frand_vec(seed, i + 13)) * 2. - Vec3::ONE)
            .normalize_or_zero(),
        mode => spin_axis(mode, velocity),
    } * part.float("avefac");
    Particle {
        index: i,
        position,
        velocity,
        rotation,
        angular,
        boid_acceleration: Vec3::ZERO,
        boid_health: 0.,
        boid_mode: 0,
        sph_density: 0.,
        boid_ground: 0,
        boid_down: Vec3::ZERO,
        birth,
        death,
        size,
        alive: Alive::Unborn,
    }
}

fn track(direction: Vec3) -> Quat {
    let x = -direction.normalize_or_zero();
    if x == Vec3::ZERO {
        return Quat::IDENTITY;
    }
    let mut y = Vec3::Z.cross(x).normalize_or_zero();
    if y == Vec3::ZERO {
        y = Vec3::Y;
    }
    Quat::from_mat3(&Mat3::from_cols(x, y, x.cross(y))).normalize()
}

fn spin_axis(mode: i64, velocity: Vec3) -> Vec3 {
    match mode {
        1 => velocity.normalize_or_zero(),
        3 => velocity.cross(Vec3::Z).normalize_or_zero(),
        4 | 7 => Vec3::Z,
        5 => Vec3::X,
        6 => Vec3::Y,
        _ => Vec3::ZERO,
    }
}
fn rotate(p: &mut Particle, previous: Particle, parameters: Value<'_>, dt: f32) {
    let omega = p.angular;
    let rotation = |axis: Vec3, angle: f32| {
        if let Some(axis) = axis.try_normalize() {
            Quat::from_axis_angle(axis, angle)
        } else {
            Quat::IDENTITY
        }
    };
    let mode = parameters.int("avemode");
    let mut spin = Quat::IDENTITY;
    if matches!(mode, 1 | 3 | 4) {
        let (a, b) = (
            previous.velocity.normalize_or_zero(),
            p.velocity.normalize_or_zero(),
        );
        p.angular = a.cross(b).normalize_or_zero() * (a.dot(b).clamp(-1., 1.).acos() / dt);
        spin = rotation(spin_axis(mode, p.velocity), dt * parameters.float("avefac"));
    }
    p.rotation = (spin
        * if omega == Vec3::ZERO {
            Quat::IDENTITY
        } else {
            rotation(p.angular, p.angular.length() * dt)
        }
        * previous.rotation)
        .normalize();
}
fn integrate(
    p: &mut Particle,
    a: &mut impl FnMut(Vec3, Vec3, f32) -> Vec3,
    dt: f32,
    integrator: i64,
    born: bool,
) {
    let (x, v) = (p.position, p.velocity);
    let dv = a(x, v, 0.);
    let half = dt * 0.5;
    match integrator {
        1 => {
            let mid = v + dv * half;
            p.position = x + mid * dt;
            p.velocity = v + a(x + v * half, mid, half) * dt;
        }
        2 => {
            let dv1 = dv * dt;
            let v2 = v + dv1 * 0.5;
            let dv2 = a(x + v * half, v2, half) * dt;
            let v3 = v + dv2 * 0.5;
            let dv3 = a(x + v2 * half, v3, half) * dt;
            let v4 = v + dv3;
            let dv4 = a(x + v3 * dt, v4, dt) * dt;
            p.position = x + v * (dt / 6.) + v2 * (dt / 3.) + v3 * (dt / 3.) + v4 * (dt / 6.);
            p.velocity = v + dv1 / 6. + dv2 / 3. + dv3 / 3. + dv4 / 6.;
        }
        3 if !born => {
            p.position = x + (v + dv * dt) * dt;
            p.velocity = (p.position - x) * (1. / dt);
        }
        _ => {
            p.position = x + v * dt;
            p.velocity = v + dv * dt;
        }
    }
}

fn keyed_targets(
    file: &Blend<'_>,
    owner: u64,
    system: Value<'_>,
    count: usize,
    notices: &mut Vec<String>,
) -> Vec<(f32, f32, Vec<Vec3>)> {
    let mut keys = Vec::new();
    for target in system.list("targets").take(256) {
        let old = target.follow("ob").map_or(owner, |o| o.old());
        let Some(ob) = file.get(old) else {
            continue;
        };
        let index = target.int("psys").max(1) as usize - 1;
        let Some(ps) = ob.list("particlesystem").nth(index) else {
            continue;
        };
        let Some(part) = ps.follow("part") else {
            continue;
        };
        let Some(mesh) = file.mesh(ob.ptr("data")).ok() else {
            continue;
        };
        let Ok(n) = usize::try_from(part.int("totpart")) else {
            continue;
        };
        if n == 0 || keys.len().saturating_mul(n.max(count)) > 2_000_000 {
            break;
        }
        let Some(samples) = roots(&mesh, ps, part, n) else {
            continue;
        };
        let mat = world(file, old);
        keys.push((
            target.float("time"),
            target.float("duration"),
            samples
                .into_iter()
                .map(|r| mat.transform_point3(r.position.into()))
                .collect(),
        ));
        if part.int("phystype") != 0 {
            notices.push(format!(
                "keyed target '{}' uses its emission positions rather than animated simulation",
                ob.id_name()
            ));
        }
    }
    if keys.is_empty() {
        notices.push("keyed particles have no evaluable targets".into());
    }
    keys
}
pub(super) fn render_states<'a>(
    file: &'a Blend<'a>,
    dir: &'a Path,
    owner: &ba_blend::scene::Object,
    system: Value<'a>,
    part: Value<'a>,
    frame: f32,
    warnings: &mut Vec<String>,
) -> Result<Option<Vec<Particle>>> {
    if let Some(cache) = system
        .follow("pointcache")
        .filter(|c| c.int("flag") & 1 != 0)
    {
        return from_cache(system, part, cache, frame).map(Some);
    }
    // Legacy rendered documents can carry a evaluated ParticleData snapshot,
    // including fields Baku cannot simulate. Keep that authoritative snapshot
    // for object instances at its own frame.
    if system.ptr("particles") != 0
        && system.int("totpart") > 0
        && matches!(part.int("ren_as"), 7 | 8)
        && (frame == system.float("cfra") || part.int("totpart") != system.int("totpart"))
    {
        return Ok(None);
    }
    simulate_states(file, dir, owner, system, frame, false, warnings)
        .map(|simulation| Some(simulation.particles))
}

pub(in crate::blend_bridge) fn simulate_states<'a>(
    file: &'a Blend<'a>,
    dir: &'a Path,
    owner: &ba_blend::scene::Object,
    system: Value<'a>,
    frame: f32,
    capture_previous: bool,
    warnings: &mut Vec<String>,
) -> Result<Simulation<'a>> {
    let mesh = file.mesh(owner.data)?;
    let mut simulation = Simulation::new(file, dir, owner, system, &mesh)?;
    if capture_previous {
        simulation.previous_positions = Some((frame, Vec::new()));
    }
    simulation.advance(frame)?;
    warnings.extend(simulation.notices.drain(..).map(|w| {
        format!(
            "Object '{}': particle system '{}': {w}",
            owner.name,
            system.string("name")
        )
    }));
    Ok(simulation)
}

impl Simulation<'_> {
    pub(in crate::blend_bridge) fn previous_position(&self, index: usize) -> Vec3 {
        self.previous_positions
            .as_ref()
            .and_then(|(_, positions)| positions.get(index).copied())
            .unwrap_or(self.particles[index].position)
    }
}

/// Read Blender's sparse PTCacheMem channels, including Baku's own bakes.
pub fn from_cache(
    system: Value<'_>,
    part: Value<'_>,
    cache: Value<'_>,
    frame: f32,
) -> Result<Vec<Particle>> {
    from_cache_indexed(system, part, cache, frame)
        .map(|rows| rows.into_iter().map(|(_, p)| p).collect())
}

pub(in crate::blend_bridge) fn from_cache_indexed(
    system: Value<'_>,
    part: Value<'_>,
    cache: Value<'_>,
    frame: f32,
) -> Result<Vec<(usize, Particle)>> {
    ensure!(
        cache.int("flag") & ((1 << 6) | (1 << 9)) == 0,
        "external particle point cache playback is not evaluated"
    );
    ensure!(frame.is_finite(), "invalid particle cache frame");
    let frame = frame.clamp(
        cache.int("startframe") as f32,
        cache.int("endframe").max(cache.int("startframe")) as f32,
    );
    let mut lower = None;
    let mut upper = None;
    for pm in cache
        .list("mem_cache")
        .take(100_000)
        .filter(|v| v.ty() == "PTCacheMem")
    {
        let t = pm.int("frame") as f32;
        if t <= frame && lower.is_none_or(|(lt, _)| lt < t) {
            lower = Some((t, pm));
        }
        if t >= frame && upper.is_none_or(|(ut, _)| ut > t) {
            upper = Some((t, pm));
        }
        if t == frame {
            break;
        }
    }
    let (start, entry) = lower
        .or(upper)
        .context("missing embedded particle cache frame")?;
    let mut data = decode_frame(system, part, entry, frame)?;
    if let Some((end, entry)) = upper
        && start < frame
        && frame < end
    {
        let next = decode_frame(system, part, entry, frame)?;
        let t = (frame - start) / (end - start);
        let dt = (end - start) * part.float("timetweak") * 0.04;
        for (id, p) in &mut data {
            if p.alive != Alive::Alive {
                continue;
            }
            let Ok(j) = next.binary_search_by_key(id, |(id, _)| *id) else {
                continue;
            };
            let q = next[j].1;
            let t2 = t * t;
            let t3 = t2 * t;
            p.position = p.position * (2. * t3 - 3. * t2 + 1.)
                + p.velocity * (dt * (t3 - 2. * t2 + t))
                + q.position * (-2. * t3 + 3. * t2)
                + q.velocity * (dt * (t3 - t2));
            p.velocity = p.velocity.lerp(q.velocity, t);
            p.rotation = p.rotation.slerp(q.rotation, t);
        }
    }
    Ok(data)
}
fn decode_frame(
    system: Value<'_>,
    part: Value<'_>,
    entry: Value<'_>,
    frame: f32,
) -> Result<Vec<(usize, Particle)>> {
    let n = usize::try_from(entry.int("totpoint"))?;
    ensure!(
        n <= MAX_PARTICLES,
        "particle cache row count exceeds evaluation limit"
    );
    if n == 0 {
        return Ok(Vec::new());
    }
    let endian = entry.header().endian;
    let mask = entry.int("data_types");
    let channel = |i: usize, size: usize| -> Result<Option<&[u8]>> {
        if mask & (1 << i) == 0 {
            return Ok(None);
        }
        let bytes = entry
            .field("data")
            .and_then(|v| v.at(i))
            .and_then(|v| v.data(""))
            .context("missing particle cache channel")?;
        ensure!(bytes.len() >= n * size, "short particle cache channel");
        Ok(Some(bytes))
    };
    let index = channel(0, 4)?;
    let loc = channel(1, 12)?.context("missing particle cache positions")?;
    let vel = channel(2, 12)?;
    let rot = channel(3, 16)?;
    let angular = channel(4, 12)?;
    let size = channel(5, 4)?;
    let times = channel(6, 12)?;
    let boids = channel(7, 20)?;
    let vec3 = |bytes: &[u8], i: usize| {
        Vec3::from_array(
            bytes[i * 12..i * 12 + 12]
                .as_chunks::<4>()
                .0
                .try_into()
                .map(|v: [[u8; 4]; 3]| v.map(|c| endian.f32(c)))
                .unwrap(),
        )
    };
    let seed = system.int("seed");
    let count = part.int("totpart").max(1) as f32;
    let mut out = Vec::with_capacity(n);
    for i in 0..n {
        let id = index.map_or(i, |b| {
            endian.u32(b[i * 4..i * 4 + 4].try_into().unwrap()) as usize
        });
        let def_birth =
            part.float("sta") + (part.float("end") - part.float("sta")) * (id as f32 / count);
        let def_death = def_birth
            + part.float("lifetime")
                * (1. - part.float("randlife") * psys_frand(seed, id as u32 + 21));
        let times = times.map_or(Vec3::new(def_birth, def_death, 0.), |b| vec3(b, i));
        let position = vec3(loc, i);
        let velocity = vel.map_or(Vec3::ZERO, |b| vec3(b, i));
        let rotation = if let Some(b) = rot {
            let at = i * 16;
            let q: [f32; 4] = std::array::from_fn(|j| {
                endian.f32(b[at + j * 4..at + j * 4 + 4].try_into().unwrap())
            });
            Quat::from_xyzw(q[1], q[2], q[3], q[0])
        } else if part.int("flag") & (1 << 9) != 0 {
            track(velocity)
        } else {
            Quat::IDENTITY
        };
        ensure!(
            position.is_finite()
                && velocity.is_finite()
                && rotation.is_finite()
                && times.is_finite(),
            "invalid particle cache state"
        );
        let size = size.map_or(
            part.float("size") * (1. - part.float("randsize") * psys_frand(seed, id as u32 + 1)),
            |b| endian.f32(b[i * 4..i * 4 + 4].try_into().unwrap()),
        );
        let angular = angular.map_or(Vec3::ZERO, |b| vec3(b, i));
        let alive = if frame < times.x {
            Alive::Unborn
        } else if frame >= times.y {
            Alive::Dead
        } else {
            Alive::Alive
        };
        let boid_acceleration = boids.map_or(Vec3::ZERO, |bytes| {
            Vec3::from_array(std::array::from_fn(|j| {
                endian.f32(
                    bytes[i * 20 + 4 + j * 4..i * 20 + 8 + j * 4]
                        .try_into()
                        .unwrap(),
                )
            }))
        });
        out.push((
            id,
            Particle {
                index: id as u32,
                position,
                velocity,
                rotation,
                angular,
                boid_acceleration,
                boid_health: boids.map_or_else(
                    || part.follow("boids").map_or(0., |b| b.float("health")),
                    |b| endian.f32(b[i * 20..i * 20 + 4].try_into().unwrap()),
                ),
                boid_mode: boids.map_or(0, |b| {
                    endian.u16(b[i * 20 + 18..i * 20 + 20].try_into().unwrap()) as i16
                }),
                boid_ground: 0,
                boid_down: -(rotation * Vec3::Z),
                sph_density: 0.,
                birth: times.x,
                death: times.y,
                size,
                alive,
            },
        ));
    }
    out.sort_unstable_by_key(|(id, _)| *id);
    Ok(out)
}

fn sample_keyed(
    keys: &[(f32, f32, Vec<Vec3>)],
    i: usize,
    particle: Particle,
    frame: f32,
    loops: i64,
) -> Option<Vec3> {
    let life = particle.death - particle.birth;
    let elapsed = (frame - particle.birth).max(0.);
    let timed = keys.iter().any(|k| k.0 != 0. || k.1 != 0.);
    let (left, t) = if timed {
        let index = keys.partition_point(|k| k.0 <= elapsed).saturating_sub(1);
        let key = keys.get(index)?;
        let next_time = keys.get(index + 1).map_or(life, |k| k.0);
        (
            index,
            (elapsed - key.0 - key.1).max(0.) / (next_time - key.0 - key.1).max(1e-5),
        )
    } else {
        let normalized = (elapsed / life.max(1e-5)).clamp(0., 1.);
        let factor = (if normalized == 1. {
            1.
        } else {
            (normalized * loops.max(1) as f32).fract()
        }) * keys.len().saturating_sub(1) as f32;
        (factor.floor() as usize, factor.fract())
    };
    let at = |k: usize| {
        let v = &keys[k].2;
        v[i % v.len()]
    };
    if left >= keys.len() {
        return None;
    }
    Some(at(left).lerp(at((left + 1).min(keys.len() - 1)), t.clamp(0., 1.)))
}
