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
#[path = "particle_cache_read.rs"]
mod cache_read;
pub use cache_read::from_cache;
pub(crate) use cache_read::cache_storage;
pub(crate) use cache_read::from_cache_indexed;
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
#[path = "particle_playback.rs"]
pub(crate) mod playback;
#[path = "particle_paths.rs"]
pub(crate) mod paths;
#[path = "particle_sph.rs"]
mod sph;
#[path = "particle_texture.rs"]
mod texture;
pub(in crate::blend_bridge) use texture::{Texture as LegacyTexture, ValueAt as LegacyTextureValue};
use fields::{Field, Sample as FieldSample};

pub(crate) struct PhysicsHistory<'a>(history::History<'a>);
pub(crate) struct PhysicsFrame(history::Frame);

pub(crate) fn evaluate_texture(tex: Value<'_>, dir: Option<&Path>, p: [f32; 3]) -> Option<[f32; 4]> {
    texture::Texture::from_tex(tex, dir)?.evaluate(Vec3::from_array(p))
}

pub(crate) fn preview_texture_graph(tree: Value<'_>, dir: Option<&Path>, node: Option<u64>, size: usize) -> Option<Vec<f32>> {
    texture::preview_graph(tree,dir,node,size)
}

pub(crate) fn paint_texture(tex: Value<'_>, dir: &Path) -> Option<impl Fn(Vec3) -> glam::Vec4 + use<>> {
    let texture = texture::Texture::from_tex(tex, Some(dir))?;
    Some(move |point| {
        let sample = texture.at(point);
        let alpha = sample.scalar();
        match sample {
            texture::ValueAt::Scalar(_) => Vec3::splat(alpha),
            texture::ValueAt::Rgb(rgb) => rgb,
        }.extend(alpha)
    })
}

impl<'a> PhysicsHistory<'a> {
    pub(crate) fn bake_deformable(
        file: &Blend<'_>, dir: &Path, scene: Value<'_>, object: &ba_blend::scene::Object,
        modifier: Value<'_>, range: [i32;3], cancelled: impl FnMut() -> bool,
        write: impl FnMut(i32, &[Vec3], &[Vec3], &[[f32;3]]),
    ) -> Result<()> {
        super::cache_geometry::bake_deformable(file, dir, scene, object, modifier, range, cancelled, write)
    }

    pub(crate) fn new(file: &'a Blend<'a>, dir: &'a Path) -> Self {
        Self(history::History::new(file, dir))
    }
    pub(crate) fn sample(&mut self, time: f32) -> Result<PhysicsFrame> {
        self.0.sample_unbounded(time, false).map(PhysicsFrame)
    }
}

impl PhysicsFrame {
    pub(crate) fn world(&self, file: &Blend<'_>, old: u64) -> Mat4 {
        self.0.world(file, old)
    }
    pub(crate) fn scale(&self, old: u64) -> Vec3 {
        self.0.objects().find(|o| o.old == old).map_or(Vec3::ONE, |o| o.scale.into())
    }

    pub(crate) fn cloth_rest(
        &self, file: &Blend<'_>, old: u64, modifier: Value<'_>,
    ) -> Result<Option<Vec<[f32; 3]>>> {
        let Some(index) = cloth_rest_index(modifier) else { return Ok(None); };
        self.0.cloth_rest(file, old, modifier.old(), index)
    }

    pub(crate) fn cage(&self, file: &Blend<'_>, old: u64, modifier: u64) -> Result<Mesh> {
        let mut remaining = usize::MAX;
        self.0.cage_with_budget(file, old, modifier, true, &mut remaining)
    }
    pub(crate) fn objects(&self) -> impl Iterator<Item = ba_blend::scene::Object> + '_ {
        self.0.objects().cloned()
    }
}

pub(crate) fn cloth_rest_index(modifier: Value<'_>) -> Option<usize> {
    let settings = modifier.follow("sim_parms")?;
    if settings.int("flags") & (1 << 15) != 0 { return None; }
    usize::try_from(settings.int("shapekey_rest")).ok().filter(|&index| index != 0)
}

/// A paint brush can borrow particle states from an authored cache or keep its
/// emitter simulation alive between consecutive frames of an image bake.
pub(crate) struct PhysicsParticles<'a> {
    file: &'a Blend<'a>,
    dir: &'a Path,
    owner: ba_blend::scene::Object,
    system: Value<'a>,
    simulation: Option<Simulation<'a>>,
}

impl<'a> PhysicsParticles<'a> {
    pub(crate) fn new(file: &'a Blend<'a>, dir: &'a Path, owner: ba_blend::scene::Object, system: Value<'a>) -> Self {
        Self { file, dir, owner, system, simulation: None }
    }

    pub(crate) fn sample(&mut self, frame: f32, accept: impl FnOnce(&[Particle])) -> Result<()> {
        let part = self.system.follow("part").context("missing paint brush particle settings")?;
        if let Some(cache) = cache_storage(self.system)
            && let Some(particles) = from_cache(self.system, part, cache, frame, (&self.owner, self.dir))?
        {
            accept(&particles);
            return Ok(());
        }
        if self.simulation.as_ref().is_some_and(|s| s.current > frame) {
            self.simulation = None;
        }
        let simulation = if let Some(s) = &mut self.simulation { s } else {
            let mesh = self.file.mesh(self.owner.data)?;
            self.simulation.insert(Simulation::new(self.file, self.dir, &self.owner, self.system, &mesh)?)
        };
        accept(simulation.advance(frame)?);
        Ok(())
    }
}

pub(crate) struct DeformableFields<'a> {
    fields: Vec<Field<'a>>,
    occluders: Vec<collisions::Collider<'a>>,
    sources: std::collections::BTreeMap<u64, PhysicsParticles<'a>>,
    snapshots: coupling::Snapshots<'a>,
    fps: f32,
}

impl<'a> DeformableFields<'a> {
    pub(crate) fn new(
        file: &'a Blend<'_>,
        owner: u64,
        weights: Option<Value<'a>>,
        objects: impl Iterator<Item = ba_blend::scene::Object>,
        dir: &'a Path,
        notices: &mut Vec<String>,
    ) -> Self {
        Self::new_impl(file, Some(owner), weights, objects, dir, notices,false)
    }

    pub(in crate::blend_bridge) fn particle_emitters(
        file: &'a Blend<'a>, weights: Option<Value<'a>>,
        objects: impl Iterator<Item = ba_blend::scene::Object>,
        dir: &'a Path, notices: &mut Vec<String>,
    ) -> Self {
        Self::new_impl(file, None, weights, objects, dir, notices,false)
    }

    pub(crate) fn fluid(
        file:&'a Blend<'a>,owner:u64,weights:Option<Value<'a>>,
        objects:impl Iterator<Item=ba_blend::scene::Object>,dir:&'a Path,notices:&mut Vec<String>,
    )->Self {
        Self::new_impl(file,Some(owner),weights,objects,dir,notices,true)
    }

    fn new_impl(
        file: &'a Blend<'a>, owner: Option<u64>, weights: Option<Value<'a>>,
        objects: impl Iterator<Item = ba_blend::scene::Object>,
        dir: &'a Path, notices: &mut Vec<String>, fluid:bool,
    ) -> Self {
        let collection = weights.and_then(|w| w.follow("group"));
        let weights = weights.map_or([1.; 14], |w| w.floats::<14>("weight"));
        let filter = collection.map(crate::dom::deformable::collection_objects);
        let strength = |pd: Value<'_>| {
            let kind = pd.int("forcefield") as usize;
            if kind == 0 || (fluid && kind==13) { 0. } else { weights.get(kind).copied().unwrap_or(0.) * weights[0] }
        };
        let mut fields = Vec::new();
        let mut sources = std::collections::BTreeMap::new();
        let mut snapshots = coupling::Snapshots::new();
        for o in objects.filter(|o| Some(o.old) != owner && filter.as_ref().is_none_or(|set| set.contains(&o.old))) {
            let Some(raw) = file.get(o.old) else { continue; };
            if owner.is_some() && let Some(pd) = raw.follow("pd") && strength(pd) != 0.
                && let Some(mut field) = Field::new(file, &o, pd, strength(pd), dir, notices)
            {
                field.transform(Mat4::from_cols_array_2d(&o.matrix_world));
                fields.push(field);
            }
            for modifier in &o.modifiers {
                if modifier.kind != "PARTICLE_SYSTEM" || !super::modifier_visible(file, modifier) { continue; }
                let Some(system) = file.get(modifier.old).and_then(|m| m.follow("psys")) else { continue; };
                let Some(part) = system.follow("part").filter(|p| p.int("type") == 0) else { continue; };
                let mut used = false;
                for pd in [part.follow("pd"), part.follow("pd2")].into_iter().flatten() {
                    if strength(pd) != 0. && let Some(field) = Field::from_particles(system, part, pd, false, o.old, strength(pd), notices) {
                        fields.push(field);
                        used = true;
                    }
                }
                if used {
                    sources.entry(system.old()).or_insert_with(|| PhysicsParticles::new(file, dir, o.clone(), system));
                    snapshots.entry(system.old()).or_insert_with(|| coupling::Snapshot { part, rows: Vec::new() });
                }
            }
        }
        let occluders = if fields.iter().any(Field::uses_visibility) {
            let members = scene(file).and_then(crate::blend_bridge::members);
            file.objects().filter(|o| members.as_ref().is_none_or(|set| set.contains(&o.old))
                && o.modifiers.iter().any(|m| m.kind == "COLLISION" && super::modifier_visible(file, m)))
                .filter_map(|o| {
                    let pd = file.get(o.old)?.follow("pd")?;
                    if pd.float("absorption") <= 0. { return None; }
                    collisions::Collider::new(file, &o, pd)
                }).collect()
        } else { Vec::new() };
        let fps = scene(file).map_or(24., |s| {
            let fps=s.int("r.frs_sec").max(1) as f32;
            if fluid {fps/s.float("r.frs_sec_base").max(f32::EPSILON)}else{fps}
        });
        Self { fields, occluders, sources, snapshots, fps }
    }

    pub(crate) fn has_effectors(&self)->bool {
        !self.fields.is_empty()
    }

    pub(crate) fn sample_fluid(&mut self,index:usize,position:Vec3,velocity:Vec3)->Vec3 {
        let point=FieldSample{index,position,velocity,size:0.,charge:0.,timestep:0.,rotation:None,velocity_to_seconds:self.fps};
        let mut angular=Vec3::ZERO;
        self.fields.iter_mut().map(|field|field.apply(&point,&[],Some(&self.snapshots),&self.occluders,&mut angular)).sum()
    }

    pub(crate) fn prepare(&mut self, frame: f32) -> Result<()> {
        for field in &mut self.fields { field.prepare(frame); }
        for (id, source) in &mut self.sources {
            let snapshot = self.snapshots.get_mut(id).expect("registered particle effector");
            source.sample(frame, |rows| {
                snapshot.rows.clear();
                snapshot.rows.extend_from_slice(rows);
            })?;
        }
        Ok(())
    }

    pub(crate) fn prepare_at(&mut self, file: &Blend<'_>, pose: &PhysicsFrame, frame: f32) -> Result<()> {
        self.update_worlds(file, &pose.0)?;
        self.prepare(frame)
    }

    pub(super) fn update_worlds(&mut self, file: &Blend<'_>, frame: &history::Frame) -> Result<()> {
        for field in &mut self.fields {
            if field.peer().is_none() { field.transform(frame.world(file, field.object())); }
            if let Some(domain) = field.fluid_domain() { field.fluid_world(frame.world(file, domain)); }
        }
        for occluder in &mut self.occluders { occluder.sample_occluder(file, frame)?; }
        Ok(())
    }

    pub(crate) fn animated(&self, file: &Blend<'_>) -> bool {
        self.fields.iter().any(|field| field.moving_object.is_some() || field.fluid_domain().is_some_and(|id| {
            file.object(id).is_some_and(|o| history::moving(file, &o))
        })) || self.occluders.iter().any(|collider| collider.motion_object().is_some())
    }

    pub(in crate::blend_bridge) fn has_particle_sources(&self) -> bool { !self.sources.is_empty() }

    pub(in crate::blend_bridge) fn rigid_force(&mut self, owner: u64, p: Vec3, v: Vec3) -> Vec3 {
        let point = FieldSample {
            index: 0, position: p, velocity: v, size: 0., charge: 0., timestep: 1., rotation: None, velocity_to_seconds: self.fps,
        };
        let mut angular = Vec3::ZERO;
        self.fields.iter_mut().filter(|field| field.object() != owner)
            .map(|field| field.apply(&point, &[], Some(&self.snapshots), &self.occluders, &mut angular)).sum()
    }

    /// Cloth splits fields into total and surface-normal forces. Soft body
    /// receives the full force and an inverted legacy moving-media impulse.
    pub(crate) fn sample(&mut self, index: usize, position: Vec3, velocity: Vec3, soft: bool) -> (Vec3, Vec3) {
        let point = FieldSample {
            index, position, velocity, size: 0., charge: 0., timestep: 0., rotation: None, velocity_to_seconds: self.fps,
        };
        let mut force = Vec3::ZERO;
        let mut wind = Vec3::ZERO;
        let mut angular = Vec3::ZERO;
        for field in &mut self.fields {
            let f = field.apply(&point, &[], Some(&self.snapshots), &self.occluders, &mut angular);
            if soft {
                force += f;
                if field.kind() != 6 { wind -= f; }
            } else {
                let fraction = field.wind_factor();
                force += f * (1. - fraction);
                wind += f * fraction;
            }
        }
        (force, wind)
    }
}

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
    boid_wander: Vec3,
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
    birth: BirthSettings,
    particles: Vec<Particle>,
    step_snapshot: Vec<Particle>,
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
    path_births: Option<Vec<Option<Particle>>>,
}

struct EmitterMotion {
    owner: u64,
    transform: bool,
    deform: bool,
    modifier: u64,
    mesh: Mesh,
    reference: Option<Mesh>,
    current: Option<Mesh>,
}

impl EmitterMotion {
    fn sample(&self, mut root: Root, transform: Mat4, settings: &BirthSettings) -> Particle {
        let mesh = self
            .current
            .as_ref()
            .or(self.reference.as_ref())
            .unwrap_or(&self.mesh);
        if let (Some(mesh), Some(reference)) = (&self.current, &self.reference) {
            if settings.from_vertex {
                if let Some(p) = mesh.positions.get(root.element) {
                    root.position = *p;
                }
                if let Some(n) = mesh.normals.get(root.element) {
                    root.normal = *n;
                }
            } else {
                let surface = |mesh: &Mesh| root.corners.map(|i| {
                    mesh.corner_verts.get(i as usize)
                        .and_then(|&v| mesh.positions.get(v as usize)).copied().map(Vec3::from)
                });
                let points = surface(mesh);
                let original = surface(reference);
                let mut position = Vec3::from(root.position);
                for ((a, b), w) in points.iter().zip(original).zip(root.weights) {
                    if let (Some(a), Some(b)) = (a, b) { position += (*a - b) * w; }
                }
                root.position = position.into();
                if let [Some(a), Some(b), Some(c), d] = points {
                    let normal = if let Some(d) = d { (c - a).cross(d - b) } else { (b - a).cross(c - a) };
                    root.normal = normal.normalize_or_zero().into();
                }
            }
        }
        birth(root, mesh, transform, settings)
    }
}

/// The emitter as the particle modifier at `index` sees it, when modifiers before it change
/// the mesh.
pub(crate) fn emitter_mesh(
    file: &Blend<'_>,
    object: &ba_blend::scene::Object,
    part: Value<'_>,
    mesh: &Mesh,
    index: usize,
    notices: &mut Vec<String>,
) -> Option<Mesh> {
    if !object.modifiers[..index]
        .iter()
        .any(|m| m.show_render && !super::skip_in_stack(&m.kind))
    {
        return None;
    }
    let (skins, worlds, poses) = (Default::default(), Default::default(), Default::default());
    let nodes = super::NodesContext::new(&[], &skins, &worlds, &poses);
    match super::hair_emitter_pair(
        file,
        mesh,
        object,
        object.modifiers[index].old,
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
            .and_then(|i| emitter_mesh(file, object, part, mesh, i, &mut notices));
        let mesh = evaluated.as_ref().unwrap_or(mesh);
        let mut sample = roots(mesh, system, part, count)
            .context("particle emission distribution or topology is not evaluated")?;
        let transform = world(file, owner);
        let seed = system.int("seed");
        if part.int("time_flag") != 0 && physics != 4 {
            notices
                .push("adaptive particle subframes use the authored fixed subframe count".into());
        }
        let mapping = influences::Influences::new(part, mesh, Some(dir), &mut notices);
        let texture = mapping.any(influences::INIT | influences::VELOCITY | influences::PHYSICS);
        if part.ptr("adt") != 0 {
            notices.push("animated particle settings are sampled at the current frame".into());
        }
        let birth_settings = BirthSettings::new(part, seed, count, physics);
        let mut particles = Vec::with_capacity(sample.len());
        sample.retain(|&root| {
            let mut p = birth(root, mesh, transform, &birth_settings);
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
                        && let Some(field) = Field::new(file, &ob, pd, weight, dir, &mut notices)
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
            Some(boids::Flock::new(file, system, owner, part, &mut notices)?)
        } else {
            None
        };
        let mut fluid_targets = Vec::new();
        let fluid = if physics == 4 {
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
            || boids.as_ref().is_some_and(boids::Flock::animated_targets)
            || fields.iter().any(|f| f.moving_object.is_some() || f.fluid_domain().is_some())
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
            birth: birth_settings,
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
            step_snapshot: Vec::new(),
            path_births: None,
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

    /// The time one substep before `frame`, when the simulation has a step to take to it.
    pub(crate) fn substep_before(&self, frame: f32) -> Option<f32> {
        let before = frame - 1. / self.steps as f32;
        (before >= self.current).then_some(before)
    }

    pub(crate) fn rows(&self) -> &[Particle] {
        &self.particles
    }

    pub(crate) fn into_rows(self) -> Vec<Particle> {
        self.particles
    }

    pub(crate) fn visit_keyed_emission(
        &mut self,
        frame: f32,
        mut visit: impl FnMut(usize, Particle),
    ) -> Result<()> {
        self.prepare_motion(frame)?;
        for i in 0..self.particles.len() {
            let source = self.sample_emitter(i, frame.ceil(), frame, 0.)?.unwrap_or(self.initial[i]);
            visit(i, source);
        }
        Ok(())
    }

    fn step_cost(&self) -> usize {
        let rows = self.particles.len();
        let neighbors = self
            .fields
            .iter()
            .map(Field::cost)
            .sum::<usize>()
            .max(1);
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
                    <= 250_000_000,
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
            if let Some(domain) = f.fluid_domain() {
                f.fluid_world(stage.world(self.file, domain));
            }
        }
        let moving_boids = self.boids.as_ref().is_some_and(boids::Flock::animated_targets);
        if moving_boids || self.colliders.iter().any(|c| c.motion_object().is_some()) {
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
            if moving_boids && let Some(flock) = &mut self.boids {
                flock.update_targets(self.file, &before, &stage);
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
        let mut sample = em.sample(self.roots[i], matrix, &self.birth);
        if dt > 0. && !self.birth.boid && self.birth.inherit_velocity != 0. {
            sample.velocity +=
                (sample.position - self.particles[i].position) * (self.birth.inherit_velocity / dt);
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
        let base_mass = parameters.float("mass");
        let base_size = parameters.float("size");
        let random_size = parameters.float("randsize");
        let drag_factor = parameters.float("dragfac");
        let brown = parameters.float("brownfac");
        let damping = parameters.float("dampfac");
        let integrator = parameters.int("integrator");
        for field in &mut self.fields {
            field.prepare(frame);
        }
        let mut snapshot = std::mem::take(&mut self.step_snapshot);
        let prev = if self.boids.is_some() || self.fluid.is_some() || self.own_fields {
            snapshot.clear();
            snapshot.extend_from_slice(&self.particles);
            Some(snapshot.as_slice())
        } else {
            None
        };
        if let (Some(flock), Some(previous)) = (&mut self.boids, prev) {
            flock.index_neighbors(previous);
        }
        let own = if self.own_fields {
            prev.unwrap_or(&[])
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
            if born && let Some(births) = &mut self.path_births {
                births[i] = Some(*p);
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
                p.size = base_size
                    * (1. - random_size * psys_frand(self.seed, i as u32 + 1))
                    * factors[3];
            }
            let previous = *p;
            let mass = (base_mass
                * if flags & (1 << 16) != 0 { p.size } else { 1. })
            .max(1e-8);
            match physics {
                0 => {}
                1 | 4 => {
                    if dt > 0. {
                        let gravity = self.gravity * factors[10];
                        let radius = p.size;
                        let drag = drag_factor * radius * radius;
                        let mut angular = previous.angular;
                        let mut sample = FieldSample {
                            index: i,
                            position: p.position,
                            velocity: p.velocity,
                            size: radius,
                            charge: self.charge,
                            timestep: self.timestep,
                            velocity_to_seconds: 1.,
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
                            force *= factors[6];
                            if drag != 0. { force -= v * (drag * v.length()); }
                            if brown != 0. {
                                force += Vec3::new(
                                    rng.get_float() - 0.5,
                                    rng.get_float() - 0.5,
                                    rng.get_float() - 0.5,
                                ) * brown;
                            }
                            force * (1. / mass) + gravity
                        };
                        integrate(p, &mut acceleration, dt, integrator, born);
                        p.angular = angular;
                        p.velocity *= 1. - damping * factors[11] * 25. * dt;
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
                            None,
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
                    if let (Some(b), Some(prev)) = (&self.boids, prev) {
                        let dt = (frame - old) * self.timestep;
                        let sample = FieldSample {
                            index: i,
                            position: p.position,
                            velocity: p.velocity,
                            size: p.size,
                            charge: self.charge,
                            timestep: self.timestep,
                            velocity_to_seconds: 1.,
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
                            self.gravity,
                            &mut rng,
                            &self.colliders,
                            peers,
                            &mut self.damage,
                            self.timestep,
                            frame,
                        );
                        if dt > 0. && p.alive != Alive::Dying {
                            let radius = p.size;
                            let landed = b.landing_collision(p);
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
                                landed,
                                &mut rng,
                            );
                        }
                    }
                }
                _ => unreachable!(),
            }
        }
        if let (Some(fluid), Some(previous)) = (&mut self.fluid, prev) {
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
                let external = (p.velocity - before.velocity) * dt.recip();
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
                    integrator,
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
                    None,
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
        for p in &mut self.particles {
            if p.alive == Alive::Dying {
                p.alive = Alive::Dead;
            }
        }
        self.step_snapshot = snapshot;
        Ok(())
    }
}

struct BirthSettings {
    seed: i64,
    from_vertex: bool,
    boid: bool,
    count: f32,
    frame: f32,
    span: f32,
    lifetime: f32,
    random_lifetime: f32,
    size: f32,
    random_size: f32,
    boid_health: f32,
    rotation_mode: i64,
    tangent: f32,
    tangent_cos: f32,
    tangent_sin: f32,
    object_velocity: [f32; 3],
    inherit_velocity: f32,
    normal_velocity: f32,
    random_velocity: f32,
    random_rotation: f32,
    phase: f32,
    random_phase: f32,
    angular_mode: i64,
    angular_factor: f32,
}

impl BirthSettings {
    fn new(part: Value<'_>, seed: i64, count: usize, physics: i64) -> Self {
        let frame = part.float("sta");
        let tangent = part.float("tanfac");
        let rotation_mode = part.int("rotmode");
        let boid = physics == 3;
        let (tangent_cos, tangent_sin) = if !boid && (tangent != 0. || rotation_mode == 9) {
            let angle = std::f32::consts::PI * part.float("tanphase");
            (angle.cos(), angle.sin())
        } else { (0., 0.) };
        Self {
            seed, from_vertex: part.int("from") == 0, boid, count: count as f32,
            frame, span: part.float("end") - frame,
            lifetime: part.float("lifetime"), random_lifetime: part.float("randlife"),
            size: part.float("size"), random_size: part.float("randsize"),
            boid_health: if boid { part.follow("boids").map_or(1., |b| b.float("health")) } else { 0. },
            rotation_mode, tangent, tangent_cos, tangent_sin, object_velocity: part.floats("ob_vel"),
            inherit_velocity: part.float("obfac"), normal_velocity: part.float("normfac"),
            random_velocity: part.float("randfac"), random_rotation: part.float("randrotfac"),
            phase: part.float("phasefac"), random_phase: part.float("randphasefac"),
            angular_mode: part.int("avemode"), angular_factor: part.float("avefac"),
        }
    }
}

fn birth(root: Root, mesh: &Mesh, transform: Mat4, settings: &BirthSettings) -> Particle {
    let i = root.birth_index as u32;
    let seed = settings.seed;
    let birth = settings.frame + settings.span * (i as f32 / settings.count);
    let death = birth + settings.lifetime * (1. - settings.random_lifetime * psys_frand(seed, i + 21));
    let size = settings.size * (1. - settings.random_size * psys_frand(seed, i + 1));
    let normal = transform
        .transform_vector3(root.normal.into())
        .normalize_or_zero();
    let position = transform.transform_point3(root.position.into());
    if settings.boid {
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
            boid_health: settings.boid_health,
            boid_mode: 0,
            sph_density: 0.,
            boid_ground: 0,
            boid_down: random,
            boid_wander: Vec3::ZERO,
            birth,
            death,
            size,
            alive: Alive::Unborn,
        };
    }
    let axes = [transform.x_axis, transform.y_axis, transform.z_axis]
        .map(|v| v.truncate().normalize_or_zero());
    let rot_mode = settings.rotation_mode;
    let mut tangent = Vec3::ZERO;
    if (settings.tangent != 0. || rot_mode == 9)
        && let [Some(a), Some(b), Some(c), _] = root.corners.map(|i| mesh.corner_verts
            .get(i as usize).and_then(|&v| mesh.positions.get(v as usize)).copied())
    {
        let points = [a, b, c].map(Vec3::from);
        let v = (points[1] - points[2]).normalize_or_zero();
        let u = (points[0] - points[1]).normalize_or_zero();
        tangent = transform.transform_vector3(v * -settings.tangent_cos - u * settings.tangent_sin);
        tangent = (tangent - normal * tangent.dot(normal)).normalize_or_zero();
    }
    let mut velocity = normal * settings.normal_velocity + tangent * settings.tangent;
    for (axis, factor) in axes.into_iter().zip(settings.object_velocity) {
        velocity += axis * factor;
    }
    if settings.random_velocity != 0. {
        let random = Vec3::from(psys_frand_vec(seed, i + 10)) * 2. - Vec3::ONE;
        velocity += transform.transform_vector3(random).normalize_or_zero() * settings.random_velocity;
    }
    let mut rotation = Quat::IDENTITY;
    if rot_mode != 0 {
        let object_rotation = transform.to_scale_rotation_translation().1;
        let local = matches!(rot_mode, 1 | 6..=9);
        let aligned = match rot_mode {
            1 => normal,
            2 => velocity,
            3..=5 => [Vec3::X, Vec3::Y, Vec3::Z][rot_mode as usize - 3],
            6..=8 => axes[rot_mode as usize - 6],
            _ => Vec3::ZERO,
        };
        rotation = if rot_mode == 9 {
            // Normal-Tangent keeps the normal as it is; the others point it backwards.
            let along = object_rotation.inverse() * normal;
            let side = object_rotation.inverse() * tangent;
            let up = side.cross(along);
            Quat::from_mat3(&Mat3::from_cols(
                along.normalize_or_zero(),
                up.cross(along).normalize_or_zero(),
                up.normalize_or_zero(),
            ))
        } else if local {
            vec_to_quat((object_rotation.inverse() * -aligned).normalize_or_zero())
        } else {
            vec_to_quat(-aligned)
        };
        let random = settings.random_rotation;
        if random != 0. {
            let mut q = Quat::from_xyzw(
                psys_frand(seed, i + 17) * 2. - 1.,
                psys_frand(seed, i + 18) * 2. - 1.,
                psys_frand(seed, i + 19) * 2. - 1.,
                psys_frand(seed, i + 16) * 2. - 1.,
            )
            .normalize();
            if local {
                q *= object_rotation.inverse();
            }
            rotation = rotation.slerp(q, random);
        }
        if local {
            rotation = object_rotation * rotation;
        }
        rotation *= Quat::from_rotation_x(
            std::f32::consts::PI
                * (settings.phase + settings.random_phase * psys_frand(seed, i + 20)),
        );
    }
    let angular = match settings.angular_mode {
        2 => transform
            .transform_vector3(Vec3::from(psys_frand_vec(seed, i + 13)) * 2. - Vec3::ONE)
            .normalize_or_zero(),
        mode => spin_axis(mode, velocity),
    } * settings.angular_factor;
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
        boid_wander: Vec3::ZERO,
        birth,
        death,
        size,
        alive: Alive::Unborn,
    }
}

/// Blender's `vec_to_quat(q, vec, OB_POSX, OB_POSZ)`: point the X axis along `vec`, Z up.
fn vec_to_quat(vec: Vec3) -> Quat {
    let length = vec.length();
    if length == 0. {
        return Quat::IDENTITY;
    }
    let target = -vec;
    let mut axis = Vec3::new(0., -target.z, target.y);
    if target.y.abs() + target.z.abs() < 1e-4 {
        axis.y = 1.;
    }
    let angle = (target.x / length).clamp(-1., 1.).acos();
    let q = Quat::from_axis_angle(axis.normalize(), angle);
    let up = q * Vec3::Z;
    let (sin, cos) = (-0.5 * up.y.atan2(up.z)).sin_cos();
    let side = target * (sin / length);
    Quat::from_xyzw(side.x, side.y, side.z, cos) * q
}

fn track(direction: Vec3) -> Quat {
    vec_to_quat(-direction)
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
            let dx1 = v * dt;
            let dv1 = dv * dt;
            let v2 = v + dv1 * 0.5;
            let dx2 = v2 * dt;
            let dv2 = a(x + dx1 * 0.5, v2, half) * dt;
            let v3 = v + dv2 * 0.5;
            let dx3 = v3 * dt;
            let dv3 = a(x + dx2 * 0.5, v3, half) * dt;
            let v4 = v + dv3;
            let dx4 = v4 * dt;
            let dv4 = a(x + dx3, v4, dt) * dt;
            p.position = x + dx1 * (1. / 6.) + dx2 * (1. / 3.) + dx3 * (1. / 3.) + dx4 * (1. / 6.);
            p.velocity = v + dv1 * (1. / 6.) + dv2 * (1. / 3.) + dv3 * (1. / 3.) + dv4 * (1. / 6.);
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
pub(super) fn stored_instance_states(system:Value<'_>)->Result<Vec<Particle>>{
    let count=usize::try_from(system.int("totpart"))?;
    ensure!(count<=u32::MAX as usize,"stored particle index overflow");
    let mut rows=Vec::new();
    for (i,p) in system.array("particles").take(count).enumerate(){
        ensure!(p.ty()=="ParticleData","invalid stored emitter particle");
        let [w,x,y,z]=p.floats::<4>("state.rot");
        let q=Quat::from_xyzw(x,y,z,w);
        let position=Vec3::from_array(p.floats("state.co"));
        let valid=p.int("flag")&1==0 && p.int("alive")!=0 && q.is_finite()
            && q.length_squared()>f32::EPSILON*f32::EPSILON && position.is_finite();
        let alive=match p.int("alive"){2=>Alive::Unborn,3=>Alive::Alive,4=>Alive::Dying,_=>Alive::Dead};
        rows.push(Particle{
            index:i as u32,position,rotation:if valid{q.normalize()}else{Quat::IDENTITY},
            velocity:Vec3::from_array(p.floats("state.vel")),
            angular:Vec3::ZERO,boid_acceleration:Vec3::ZERO,boid_health:0.,boid_mode:0,
            sph_density:0.,boid_down:Vec3::ZERO,boid_ground:0,boid_wander:Vec3::ZERO,
            birth:p.float("time"),death:p.float("dietime"),size:if valid{p.float("size")}else{f32::NAN},
            alive,
        });
    }
    ensure!(rows.len()==count,"truncated stored emitter particles");
    Ok(rows)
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
    if let Some(cache) = cache_storage(system) {
        match from_cache(system, part, cache, frame, (owner, dir)) {
            Ok(Some(rows)) => return Ok(Some(rows)),
            Ok(None) => {}
            Err(error) => warnings.push(format!(
                "Object '{}': particle system '{}': cache playback unavailable ({error:#}); evaluating live",
                owner.name,
                system.string("name"),
            )),
        }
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
