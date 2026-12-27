//! Cloth hair uses a global filtered implicit solve with a banded matrix per strand.
use super::{DeformableFields, collisions::Collider, history, scene, world};
use super::super::cache_geometry::{CacheInputCapture, ExternalCacheInputs};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend, Value,
    hair::{
        particle_birth::psys_frand,
        particle_cloth_rest::{self, Strand},
    },
    scene::Object,
};
use glam::{Mat3, Mat4, Quat, Vec3};
use rayon::prelude::*;

#[path = "particle_hair_volume.rs"]
mod volume;

pub(crate) struct HairBake {
    pub generated: Option<Vec<Strand>>,
    pub frames: Vec<(i64, Vec<[Vec3; 3]>)>,
    pub notices: Vec<String>,
}

#[derive(Default)]
pub(in crate::blend_bridge) struct HairPlayback {
    state: Option<(i64, Vec<Chain>)>,
    rest: Option<Rest>,
    scratch: Scratch,
    frames: Vec<Vec<[Vec3; 2]>>,
    notices: Vec<String>,
    inputs: ExternalCacheInputs,
}

type RootFrame = ([[f32; 3]; 3], [f32; 3]);

struct Rest {
    strands: Vec<Strand>,
    roots: Vec<RootFrame>,
    world: Mat4,
}

#[derive(Default)]
struct Scratch {
    rows: Vec<Row>,
    anchors: Vec<Vec<Vec3>>,
    targets: Vec<Vec<Vec3>>,
    continuum: volume::Volume,
    contacts: Contacts,
}

struct Chain {
    x: Vec<Vec3>,
    v: Vec<Vec3>,
    anchors: Vec<Vec3>,
    lengths: Vec<f32>,
    rest_dirs: Vec<Vec3>,
    goals: Vec<f32>,
    bend: f32,
}

struct Settings {
    mass: f32,
    stiffness: f32,
    tension_damp: f32,
    bending: f32,
    bending_damp: f32,
    drag: f32,
    goal: f32,
    goal_damp: f32,
    gravity: Vec3,
    time_scale: f32,
    duration: f32,
    dt: f32,
    angular: bool,
    resist_compression: bool,
    compression: f32,
    compression_damp: f32,
    radius: f32,
    collision_clamp: f32,
    collision_loops: usize,
    velocity_smooth: f32,
    density_target: f32,
    density_strength: f32,
    voxel_size: f32,
}

fn transport(frame: &mut Mat3, new_dir: Vec3) {
    let prev = frame.z_axis;
    if new_dir != Vec3::ZERO && prev.dot(new_dir) < 1. - f32::EPSILON {
        *frame = Mat3::from_quat(Quat::from_rotation_arc(prev, new_dir)) * *frame;
    }
}
fn orientation(world: glam::Mat4, axes: [[f32; 3]; 3]) -> Mat3 {
    let [x, y, z] = axes.map(|v| world.transform_vector3(v.into()).normalize_or_zero());
    Mat3::from_cols(x, y, z)
}
fn outer(a: Vec3, b: Vec3) -> Mat3 {
    Mat3::from_cols(a * b.x, a * b.y, a * b.z)
}

// The assembled off-diagonal block maps the previous vertex to the next;
// Blender's implicit solver uses the transpose for the opposite direction.
struct Row {
    diag: Mat3,
    lower: Mat3,
    rhs: Vec3,
    residual: Vec3,
    direction: Vec3,
    product: Vec3,
    delta: Vec3,
}

fn solve_velocities(rows: &mut [Row]) -> Result<()> {
    let dot = |rows: &[Row]| rows.iter().fold(0., |sum, row| sum + row.residual.length_squared());
    let mut norm = dot(rows);
    let limit = 0.01 * 0.01 * norm;
    for _ in 0..100 {
        if !(norm > limit) { break; }
        for row in &mut *rows { row.product = row.diag * row.direction; }
        for i in 1..rows.len() {
            let lower = rows[i].lower;
            let (before, after) = rows.split_at_mut(i);
            let a = &mut before[i-1];
            let b = &mut after[0];
            b.product += lower * a.direction;
            a.product += lower.transpose() * b.direction;
        }
        let alpha = norm / rows.iter().fold(0., |sum, row| sum + row.direction.dot(row.product));
        for row in &mut *rows {
            row.delta += row.direction * alpha;
            row.residual -= row.product * alpha;
        }
        let next = dot(rows);
        let beta = next / norm;
        for row in &mut *rows { row.direction = row.residual + row.direction * beta; }
        norm = next;
    }
    ensure!(rows.iter().all(|row| row.delta.is_finite()), "unstable hair cloth matrix");
    Ok(())
}

fn bend_force(edge: Vec3, velocity: Vec3, target: Vec3, stiffness: f32, damping: f32) -> Vec3 {
    let direction = edge.normalize_or_zero();
    (target - edge) * stiffness - (velocity - direction * velocity.dot(direction)) * damping
}

fn derivative(force: impl Fn(Vec3) -> Vec3) -> Mat3 {
    const STEP: f32 = 0.00001;
    let column = |axis: Vec3| {
        let d = axis * (STEP * 0.5);
        (force(d) - force(-d)) / STEP
    };
    Mat3::from_cols(column(Vec3::X), column(Vec3::Y), column(Vec3::Z))
}

struct Contact {
    left: usize,
    t: f32,
    normal: Vec3,
    collider_motion: Vec3,
    depth: f32,
    friction: f32,
}

#[derive(Default)]
struct Contacts {
    positions: Vec<Vec3>,
    motion: Vec<Vec3>,
    impulse: Vec<Vec3>,
    pairs: Vec<Contact>,
}

impl Contacts {
    fn solve(&mut self, chain: &mut Chain, s: &Settings, t: f32, colliders: &[Collider<'_>]) {
        if colliders.is_empty() { return; }
        let time = [t, t + s.dt / s.duration];
        let clamp = s.collision_clamp * s.dt / s.duration;
        self.positions.clear();
        self.motion.clear();
        self.impulse.resize(chain.x.len(),Vec3::ZERO);
        for (&position,&velocity) in chain.x.iter().zip(&chain.v) {
            let advance = velocity*s.dt;
            self.motion.push(advance);
            self.positions.push(position+advance);
        }
        for _ in 0..s.collision_loops {
            self.pairs.clear();
            for collider in colliders {
                for (left, edge) in self.positions.windows(2).enumerate() {
                    collider.hair_contacts([edge[0],edge[1]], s.radius, time, |t, normal, collider_motion, depth, friction| {
                        self.pairs.push(Contact { left, t, normal, collider_motion, depth, friction });
                    });
                }
            }
            if self.pairs.is_empty() { break; }
            let mut changed = false;
            for _ in 0..2 {
                for contact in &self.pairs {
                    let i = contact.left;
                    let relative = contact.collider_motion - self.motion[i].lerp(self.motion[i+1],contact.t);
                    let Some(response) = ba_softcpu::contact::collision_impulse(relative,contact.normal,contact.depth,s.dt,contact.friction,false) else { continue; };
                    for (j,w) in [(i,1.-contact.t),(i+1,contact.t)] {
                        let force = response(w);
                        if clamp > 0. && force.length_squared() > clamp*clamp { continue; }
                        for axis in 0..3 {
                            if force[axis].abs() > self.impulse[j][axis].abs() { self.impulse[j][axis] = force[axis]; }
                        }
                    }
                }
                let mut applied = false;
                for (movement,impulse) in self.motion.iter_mut().zip(&mut self.impulse) {
                    if *impulse != Vec3::ZERO { *movement += std::mem::take(impulse); applied = true; }
                }
                changed |= applied;
                if !applied { break; }
            }
            if !changed { break; }
            for (i,p) in self.positions.iter_mut().enumerate() {
                if chain.goals[i] < 0.999 { *p = chain.x[i]+self.motion[i]; }
            }
        }
        for (i,v) in chain.v.iter_mut().enumerate() {
            if chain.goals[i] < 0.999 { *v = self.motion[i]/s.dt; }
        }
    }
}

impl Chain {
    fn new(x: Vec<Vec3>, mut root: Mat3, strand: &Strand, bend: f32, min_length: f32) -> Self {
        let lengths = x
            .windows(2)
            .map(|p| p[1].distance(p[0]))
            .collect::<Vec<_>>();
        let rest_dirs = x
            .windows(2)
            .skip(1)
            .map(|p| {
                let dir = (p[1] - p[0]).normalize_or_zero();
                let local = root.transpose() * dir;
                transport(&mut root, dir);
                local
            })
            .collect();
        let simulate = strand.keys.windows(2).all(|p| Vec3::from(p[0].co).distance(p[1].co.into()) >= min_length);
        let goals = std::iter::once(1.)
            .chain(strand.keys.iter().map(|k| if simulate { k.weight.powi(4) } else { 1. }))
            .collect();
        Self {
            v: vec![Vec3::ZERO; x.len()],
            anchors: x.clone(),
            x,
            lengths,
            rest_dirs,
            goals,
            bend,
        }
    }

    fn assemble(
        &self, s: &Settings, anchors: &[Vec3], targets: &[Vec3], t: f32,
        fields: &mut DeformableFields<'_>, rows: &mut Vec<Row>,
    ) {
        let dt = s.dt;
        let dt2 = dt * dt;
        let start = rows.len();
        for (i, &v) in self.v.iter().enumerate() {
            let (force, wind) = fields.sample(start + i, self.x[i], v, false);
            let mut acceleration = s.gravity * s.mass - v * s.drag + (force + wind) * 0.01;
            let mut dx = Mat3::ZERO;
            let mut dv = Mat3::IDENTITY * -s.drag;
            let goal = self.goals[i];
            if goal > f32::EPSILON && goal < 0.999 {
                let movement = anchors[i] - self.anchors[i];
                let offset = self.anchors[i].lerp(anchors[i], t) - self.x[i];
                let length = offset.length();
                if length > 1.0e-6 {
                    let dir = offset / length;
                    let k = goal * s.goal;
                    acceleration += dir * (k * length + s.goal_damp * (movement - v).dot(dir));
                    dx = Mat3::IDENTITY * -k;
                    dv -= outer(dir, dir) * s.goal_damp;
                }
            }
            rows.push(Row {
                diag: Mat3::IDENTITY * s.mass - dv * dt - dx * dt2,
                lower: Mat3::ZERO,
                rhs: acceleration * dt + dx * v * dt2,
                residual: Vec3::ZERO,
                direction: Vec3::ZERO,
                product: Vec3::ZERO,
                delta: Vec3::ZERO,
            });
        }
        let rows = &mut rows[start..];
        for i in 1..self.x.len() {
            let edge = self.x[i] - self.x[i - 1];
            let length = edge.length();
            let dir = if length > 1.0e-6 { edge / length } else { Vec3::ZERO };
            let along = outer(dir, dir);
            let rest = self.lengths[i - 1];
            let v = self.v[i] - self.v[i - 1];
            let (stretch, dx, damping) = if length > 0. && (length >= rest || s.resist_compression) {
                (s.stiffness * (length - rest),
                    ((Mat3::IDENTITY - along) * (rest / length) - Mat3::IDENTITY) * s.stiffness,
                    s.tension_damp)
            } else if s.angular && rest > 0. {
                let (f, derivative) = ba_softcpu::cloth::compression(length, rest, s.compression, s.compression);
                (f, along * derivative, s.compression_damp)
            } else { (0., Mat3::ZERO, 0.) };
            let dv = along * -damping;
            let f = -dir * (stretch + damping * v.dot(dir));
            let diag = -dv * dt - dx * dt2;
            let b = f * dt + (dx * v) * dt2;
            let [previous, current] = &mut rows[i - 1..=i] else { unreachable!() };
            previous.diag += diag;
            current.diag += diag;
            current.lower -= diag;
            previous.rhs -= b;
            current.rhs += b;
            if i >= 2 && self.bend != 0. {
                let target = targets[i - 2];
                let damping = self.bend * s.bending_damp;
                let force = |edge, v| bend_force(edge, v, target, self.bend, damping);
                let f = force(edge, v);
                let vk = self.v[i];
                let vj = self.v[i - 1];
                let dx = derivative(|d| force(edge + d, v));
                let dv = derivative(|d| force(edge, v + d));
                // The target is held constant while differentiating; the first vertex of the triple contributes no block.
                let diag = -dv * dt - dx * dt2;
                previous.diag += diag;
                current.diag += diag;
                current.lower -= diag;
                previous.rhs += -f * dt + (dx * vj - dx.transpose() * vk) * dt2;
                current.rhs += f * dt + (dx * v) * dt2;
            }
        }
        for i in 0..rows.len() {
            if self.goals[i] >= 0.999 {
                rows[i].lower = Mat3::ZERO;
                if let Some(next) = rows.get_mut(i + 1) { next.lower = Mat3::ZERO; }
            } else {
                rows[i].residual = rows[i].rhs;
                rows[i].direction = rows[i].rhs;
            }
        }
    }

    fn advance_positions(&mut self, s: &Settings, anchors: &[Vec3], t: f32) {
        for (i,x) in self.x.iter_mut().enumerate() {
            if self.goals[i] >= 0.999 {
                *x = self.anchors[i].lerp(anchors[i], t + s.dt / s.time_scale);
            } else {
                *x += self.v[i] * s.dt;
            }
        }
    }
}

/// Supply strand positions when no authoritative embedded cache is available.
pub(crate) fn playback(
    file: &Blend<'_>, dir: &std::path::Path, object: &Object, system: Value<'_>, part: Value<'_>,
    mesh: &ba_blend::mesh::Mesh, frame: f32, notices: &mut Vec<String>,
) -> Result<Option<Vec<[f32; 3]>>> {
    playback_retained(file, dir, object, system, part, mesh, frame, notices, &mut HairPlayback::default())
}

pub(in crate::blend_bridge) fn playback_in(
    file: &Blend<'_>, dir: &std::path::Path, object: &Object, system: Value<'_>, part: Value<'_>,
    mesh: &ba_blend::mesh::Mesh, frame: f32, notices: &mut Vec<String>,
    programs: Option<(u64, &std::sync::Mutex<super::super::cache_geometry::LivePhysics>)>,
) -> Result<Option<Vec<[f32; 3]>>> {
    if system.int("flag") & 6 != 4 { return Ok(None); }
    if let Some((revision, programs)) = programs {
        let mut physics = programs.lock().unwrap_or_else(|error| error.into_inner());
        physics.revise(revision, file.evaluation());
        return playback_retained(file, dir, object, system, part, mesh, frame, notices,
            physics.hair.entry(system.old()).or_default());
    }
    playback(file, dir, object, system, part, mesh, frame, notices)
}

pub(in crate::blend_bridge) fn playback_retained(
    file: &Blend<'_>, dir: &std::path::Path, object: &Object, system: Value<'_>, part: Value<'_>,
    mesh: &ba_blend::mesh::Mesh, frame: f32, notices: &mut Vec<String>, motion: &mut HairPlayback,
) -> Result<Option<Vec<[f32; 3]>>> {
    if system.int("flag") & 6 != 4 { return Ok(None); }
    let cloth_cache = system.follow("clmd").and_then(|c| c.follow("point_cache"));
    let system_cache = system.follow("pointcache");
    let flags = |c: Value<'_>| c.int("flag");
    let flags_current = |c: Value<'_>| flags(c) & 3 != 2;
    if [cloth_cache, system_cache].into_iter().flatten()
        .any(|c| flags_current(c) && c.ptr("mem_cache.first") != 0)
    { return Ok(None); }
    let cache = cloth_cache.or(system_cache);
    let start = cache.map_or(1, |c| c.int("startframe"));
    let end = cache.map_or(250, |c| c.int("endframe"));
    if frame <= start as f32 || end < start { return Ok(None); }
    let time = frame.min(end as f32);

    if let Some(cache) = cache.filter(|c| flags_current(*c) && flags(*c) & ((1 << 6) | (1 << 9)) != 0) {
        use super::super::cache_geometry::{candidate_point_cache_paths, read_external_cache};
        use ba_blend::mesh::cache::{PointCacheKind, parse_bphys_motion};
        ensure!(super::super::external_reads_allowed(), "external hair cache reads are disabled");
        let step = cache.int("step").max(1);
        let lower = start + (time.floor() as i64 - start) / step * step;
        let upper = (lower + step).min(end);
        let read = |n| candidate_point_cache_paths(cache, object, dir, None, n as i32).into_iter()
            .find_map(|path| parse_bphys_motion(&read_external_cache(&path)?, PointCacheKind::Cloth));
        if let Some((mut positions, velocities)) = read(lower) {
            if time > lower as f32 && upper > lower
                && let Some((to, speeds)) = read(upper)
                && positions.len() == to.len()
            {
                let t = (time - lower as f32) / (upper - lower) as f32;
                let t2 = t*t;
                let t3 = t2*t;
                let dt = (upper-lower) as f32;
                for (i, (a,b)) in positions.iter_mut().zip(to).enumerate() {
                    let p = Vec3::from(*a);
                    let q = Vec3::from(b);
                    *a = if let (Some(v), Some(w)) = (&velocities, &speeds) {
                        p*(2.*t3-3.*t2+1.) + q*(3.*t2-2.*t3) +
                            (Vec3::from(v[i])*(t3-2.*t2+t)+Vec3::from(w[i])*(t3-t2))*dt
                    } else { p.lerp(q,t) }.to_array();
                }
            }
            return Ok(Some(positions));
        }
    }
    ensure!(cache.is_none_or(|c| flags(c) & ((1 << 9) | 1) == 0),
        "missing baked hair cloth cache at frame {time}");

    if !motion.inputs.replay_if_current() {
        *motion = HairPlayback::default();
    }
    let from = time.floor() as i64;
    let to = time.ceil() as i64;
    let lower = (from-start) as usize;
    let upper = (to-start) as usize;
    if upper >= motion.frames.len() {
        if motion.state.is_none() { motion.frames.clear(); }
        let capture = CacheInputCapture::begin(true);
        let result = simulate(file, dir, object, system, part, mesh, [start,to,1], start, usize::MAX, || false, Some(motion))?;
        motion.notices = result.notices;
        motion.inputs.extend(capture.finish());
    }
    notices.extend_from_slice(&motion.notices);
    let from = motion.frames.get(lower).context("missing hair cloth frame")?;
    let to = motion.frames.get(upper).context("missing hair cloth frame")?;
    let t = time.fract();
    let t2 = t*t;
    let t3 = t2*t;
    Ok(Some(from.iter().zip(to).map(|(&[a,v], &[b,w])| {
        let p = if t == 0. { a }
            else { a*(2.*t3-3.*t2+1.) + b*(3.*t2-2.*t3) + v*(t3-2.*t2+t)+w*(t3-t2) };
        p.to_array()
    }).collect()))
}

pub(crate) fn bake(
    file: &Blend<'_>,
    dir: &std::path::Path,
    object: &Object,
    system: Value<'_>,
    part: Value<'_>,
    source: &ba_blend::mesh::Mesh,
    range: [i64; 3],
    budget: usize,
    cancelled: impl FnMut() -> bool,
) -> Result<HairBake> {
    simulate(file, dir, object, system, part, source, range, range[0], budget, cancelled, None)
}

#[allow(clippy::too_many_arguments)]
fn simulate(
    file: &Blend<'_>, dir: &std::path::Path, object: &Object, system: Value<'_>, part: Value<'_>,
    source: &ba_blend::mesh::Mesh, range: [i64; 3], capture_from: i64, budget: usize,
    mut cancelled: impl FnMut() -> bool,
    mut playback: Option<&mut HairPlayback>,
) -> Result<HairBake> {
    let [first, last, step] = range;
    let clmd = system.follow("clmd");
    let sim = clmd.and_then(|c| c.follow("sim_parms"));
    let coll = clmd.and_then(|c| c.follow("coll_parms"));
    let float = |key, default| sim.map_or(default, |v| v.float(key));
    let flags = sim.map_or(1 << 13, |v| v.int("flags"));
    let steps = sim.map_or(5, |v| v.int("stepsPerFrame")).clamp(1, 80) as usize;
    let time_scale = float("time_scale", 1.);
    let active = scene(file);
    let weights = part.follow("effector_weights");
    let gravity = active
        .filter(|v| v.int("physics_settings.flag") & 1 != 0)
        .map_or(Vec3::ZERO, |v| {
            Vec3::from(v.floats::<3>("physics_settings.gravity"))
        })
        * 0.001
        * weights.map_or(1., |v| v.float("global_gravity"));
    let moving = history::moving(file, object);
    let deform = history::deforming(file, object);
    let modifier = object
        .modifiers
        .iter()
        .find(|m| {
            file.get(m.old)
                .is_some_and(|v| v.ptr("psys") == system.old())
        })
        .map_or(0, |m| m.old);
    let mut notices = Vec::new();
    let members = active.and_then(crate::blend_bridge::members);
    let mut effectors = DeformableFields::new(
        file, object.old, weights,
        file.objects().filter(|o| members.as_ref().is_none_or(|set| set.contains(&o.old))),
        dir, &mut notices,
    );
    let mut history = (moving || deform || effectors.animated(file)).then(|| history::History::new(file, dir));
    let first_sample = history
        .as_mut()
        .map(|h| h.sample(first as f32, deform))
        .transpose()?;
    let rest = if let Some(rest) = playback.as_deref_mut().and_then(|motion| motion.rest.take()) {
        rest
    } else {
        let first_cage = first_sample
            .as_ref()
            .filter(|_| deform)
            .map(|f| f.cage(file, object.old, modifier, part.int("use_modifier_stack") != 0))
            .transpose()?;
        let first_mesh = first_cage.as_ref().unwrap_or(source);
        let first_world = first_sample
            .as_ref()
            .map_or_else(|| world(file, object.old), |f| f.world(file, object.old));
        let strands = particle_cloth_rest::rest_keys(first_mesh, system, part)
            .context("cloth hair root topology is not evaluated")?;
        let roots = particle_cloth_rest::root_transforms(first_mesh, &strands, part.int("from") == 0)
            .context("invalid cloth hair root topology")?;
        Rest { strands, roots, world: first_world }
    };
    let (strands, roots, first_world) = (&rest.strands, &rest.roots, rest.world);
    let points = strands.iter().map(|s| s.keys.len() + 1).sum::<usize>();
    let frame_count = ((last - capture_from) / step + 1) as usize;
    ensure!(
        points > 0
            && points
                .saturating_mul(frame_count)
                .saturating_mul(36)
                <= budget
            && points
                .saturating_mul((last - first) as usize)
                .saturating_mul(steps)
                <= 60_000_000,
        "cloth hair bake exceeds embedded cache budget"
    );
    let retained = playback.as_deref_mut().and_then(|motion| motion.state.take());
    let position_rows = retained.is_none().then(|| {
        strands.iter().zip(roots).map(|(strand, (axes, origin))| {
            strand.cloth_positions(axes, *origin).map(|p| first_world.transform_point3(p.into())).collect::<Vec<_>>()
        }).collect::<Vec<_>>()
    });
    let sum = match (&retained, &position_rows) {
        (Some((_, chains)), _) => chains.iter().flat_map(|chain| chain.lengths.iter().copied()).sum::<f32>(),
        (_, Some(positions)) => positions.iter().flat_map(|x| x.windows(2)).map(|p| p[0].distance(p[1])).sum(),
        _ => unreachable!(),
    };
    let avg = sum / (points-strands.len()) as f32 + f32::EPSILON;
    let angular = sim.is_none_or(|v| v.int("bending_model") == 1);
    let duration = time_scale * active.map_or(1., |scene| scene.float("r.framelen"));
    let fabric = Settings {
        mass: float("mass", 0.3),
        stiffness: float("tension", 15.) / avg,
        tension_damp: float("tension_damp", 5.),
        bending: float("bending", 0.5) / (20. * avg),
        bending_damp: float("bending_damping", 0.5),
        drag: float("Cvi", 1.) * 0.01,
        goal: float("goalspring", 0.) / avg,
        goal_damp: float("goalfrict", 0.) * 0.01,
        gravity,
        time_scale,
        duration,
        dt: (1. / steps as f32) * duration,
        angular,
        resist_compression: !angular && flags & (1 << 13) != 0,
        compression: float("compression", 15.) / avg,
        compression_damp: float("compression_damp", 5.),
        radius: coll.map_or(0.015, |v| v.float("epsilon")),
        collision_clamp: coll.map_or(0., |v| v.float("clamp")),
        collision_loops: coll.map_or(2, |v| v.int("loop_count").max(1) as usize),
        velocity_smooth: float("velocity_smooth", 0.),
        density_target: float("density_target", 1.),
        density_strength: float("density_strength", 0.),
        voxel_size: float("voxel_cell_size", 0.1),
    };
    ensure!(
        fabric.mass > 0. && fabric.dt > 0. && fabric.dt.is_finite(),
        "invalid cloth hair mass or time scale"
    );
    if coll.is_some_and(|v| v.int("flags") & 4 != 0) {
        notices.push("hair cloth self-collision is unsupported; hair uses segment primitives without a self-contact solver".into());
    }
    let mut colliders = Vec::new();
    let group = coll.and_then(|v| v.follow("group")).map(crate::dom::deformable::collection_objects);
    let bases = active
        .and_then(|sc| sc.list("view_layers").next())
        .map(|v| {
            v.list("object_bases")
                .map(|v| v.ptr("object"))
                .collect::<std::collections::HashSet<_>>()
        });
    for o in file.objects().filter(|o| {
        bases
            .as_ref()
            .is_none_or(|b| b.is_empty() || b.contains(&o.old))
    }) {
        let Some(pd) = file.get(o.old).and_then(|v| v.follow("pd")) else {
            continue;
        };
        if pd.int("deflect") == 0
            || coll.is_some_and(|v| v.int("flags") & 2 == 0)
            || !o
                .modifiers
                .iter()
                .any(|m| m.kind == "COLLISION" && super::super::modifier_visible(file, m))
            || group.as_ref().is_some_and(|g| !g.contains(&o.old))
        {
            continue;
        }
        if let Some(c) = Collider::new(file, &o, pd) {
            colliders.push(c.with_hair_tree());
        } else {
            notices.push(format!(
                "hair cloth collider '{}' has unsupported geometry",
                o.name
            ));
        }
    }
    let random = part.float("bending_random");
    let seed = system.int("seed");
    let (next_frame, mut chains) = if let Some((previous, chains)) = retained {
        (previous+1, chains)
    } else {
        let min_length = 0.1 * strands.iter().flat_map(|s| s.keys.windows(2))
            .map(|p| Vec3::from(p[0].co).distance(p[1].co.into())).fold(0., f32::max);
        let chains = position_rows.unwrap().into_iter().zip(roots).zip(strands).map(|((x, (axes, _)), strand)| {
            let bend = fabric.bending
                * (1. - random * psys_frand(seed, strand.particle as u32 + 666)).clamp(0., 1.);
            Chain::new(x, orientation(first_world, *axes), strand, bend, min_length)
        }).collect();
        (first, chains)
    };
    let mut last_sample = first_sample;
    if history.is_none() && colliders.iter().any(|c| c.motion_object().is_some()) {
        let motion = history.insert(history::History::new(file, dir));
        last_sample = Some(motion.sample(first as f32, deform)?);
    }
    if next_frame > first+1 && let Some(history) = &mut history {
        last_sample = Some(history.sample((next_frame-1) as f32, deform)?);
    }
    let mut frames = if playback.is_none() { Vec::with_capacity(frame_count) } else { Vec::new() };
    let mut scratch = playback.as_deref_mut().map_or_else(Scratch::default, |motion| std::mem::take(&mut motion.scratch));
    let Scratch { rows, anchors: current, targets, continuum, contacts } = &mut scratch;
    current.resize_with(chains.len(), Vec::new);
    targets.resize_with(chains.len(), Vec::new);
    for frame in next_frame..=last {
        if cancelled() { break; }
        if frame > first {
            let sample = history
                .as_mut()
                .map(|h| h.sample(frame as f32, deform))
                .transpose()?;
            if let Some(next) = &sample {
                effectors.update_worlds(file, next)?;
                if let Some(before) = &last_sample {
                    for collider in &mut colliders { collider.sample_motion(file, before, next, frame as f32)?; }
                }
            }
            effectors.prepare(frame as f32)?;
            let matrix = sample
                .as_ref()
                .map_or(first_world, |f| f.world(file, object.old));
            let new_roots = sample
                .as_ref()
                .filter(|_| deform)
                .map(|f| {
                    let cage = f.cage(
                        file,
                        object.old,
                        modifier,
                        part.int("use_modifier_stack") != 0,
                    )?;
                    particle_cloth_rest::root_transforms(&cage, strands, part.int("from") == 0)
                        .context("cloth hair root topology changed")
                })
                .transpose()?;
            for (index, ((chain, strand), (axes, origin))) in chains
                .iter_mut()
                .zip(strands)
                .zip(new_roots.as_ref().unwrap_or(roots))
                .enumerate()
            {
                let current = &mut current[index];
                current.clear();
                current.extend(
                    strand
                        .cloth_positions(axes, *origin)
                        .map(|p| matrix.transform_point3(p.into())),
                );
                let targets = &mut targets[index];
                targets.clear();
                let mut orient = orientation(matrix, *axes);
                for (i, (&local, p)) in chain
                    .rest_dirs
                    .iter()
                    .zip(chain.x.windows(2).skip(1))
                    .enumerate()
                {
                    targets.push(orient * local * chain.lengths[i]);
                    transport(&mut orient, (p[1] - p[0]).normalize_or_zero());
                }
            }
            for (chain, current) in chains.iter_mut().zip(current.iter()) {
                for (i, v) in chain.v.iter_mut().enumerate() {
                    if chain.goals[i] >= 0.999 { *v = (current[i] - chain.anchors[i]) / fabric.time_scale; }
                }
            }
            let mut time = 0.;
            while time < fabric.duration {
                let t = time / fabric.time_scale;
                rows.clear();
                for ((chain, current), targets) in chains.iter().zip(current.iter()).zip(targets.iter()) {
                    chain.assemble(&fabric, current, targets, t, &mut effectors, rows);
                }
                solve_velocities(rows)?;
                let mut changes = rows.iter();
                for chain in &mut chains {
                    for (velocity, row) in chain.v.iter_mut().zip(&mut changes) {
                        *velocity += row.delta;
                    }
                    contacts.solve(chain, &fabric, time / fabric.duration, &colliders);
                }
                if fabric.velocity_smooth > 0. || fabric.density_strength > 0. {
                    continuum.step(&mut chains, fabric.voxel_size, fabric.velocity_smooth, fabric.density_target, fabric.density_strength);
                }
                if points >= 16_384 && chains.len() >= 256 {
                    chains.par_iter_mut().zip(current.par_iter()).with_min_len(64).for_each(|(chain, anchors)| {
                        chain.advance_positions(&fabric, anchors, t);
                    });
                } else {
                    for (chain, anchors) in chains.iter_mut().zip(current.iter()) {
                        chain.advance_positions(&fabric, anchors, t);
                    }
                }
                time += fabric.dt;
            }
            for (chain, anchors) in chains.iter_mut().zip(current.iter()) { chain.anchors.copy_from_slice(anchors); }
            last_sample = sample;
        }
        if let Some(motion) = playback.as_deref_mut() {
            motion.frames.push(chains.iter().flat_map(|chain| {
                chain.x.iter().zip(&chain.v).map(|(&x,&v)| [x,v])
            }).collect());
        } else if frame >= capture_from && (frame == last || (frame - first) % step == 0) {
            frames.push((
                frame,
                chains
                    .iter()
                    .flat_map(|c| {
                        c.x.iter()
                            .zip(&c.v)
                            .zip(&c.anchors)
                            .map(|((&x, &v), &anchor)| [x, v, anchor])
                    })
                    .collect(),
            ));
        }
    }
    let generated = if let Some(motion) = playback {
        motion.state = Some((last, chains));
        motion.rest = Some(rest);
        motion.scratch = scratch;
        None
    } else {
        (capture_from == first && system.ptr("particles") == 0).then_some(rest.strands)
    };
    Ok(HairBake {
        generated,
        frames,
        notices,
    })
}
