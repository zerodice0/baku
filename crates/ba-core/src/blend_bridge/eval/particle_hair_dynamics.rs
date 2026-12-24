//! Cloth strands are independent chains until contact. Each chain has a virtual
//! pinned root, and its linearized backward Euler system is block tridiagonal.
use super::{collisions::Collider, history, scene, world};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend, Value,
    hair::{
        particle_birth::psys_frand,
        particle_cloth_rest::{self, Strand},
    },
    scene::Object,
};
use glam::{Mat3, Quat, Vec3};

pub(crate) struct HairBake {
    pub generated: Option<Vec<Strand>>,
    pub frames: Vec<(i64, Vec<[Vec3; 3]>)>,
    pub notices: Vec<String>,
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
    dt: f32,
    steps: usize,
    radius: f32,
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
}
impl Chain {
    fn new(x: Vec<Vec3>, mut root: Mat3, strand: &Strand, bend: f32) -> Self {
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
        let goals = std::iter::once(1.)
            .chain(strand.keys.iter().map(|k| k.weight.clamp(0., 1.).powi(4)))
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

    fn step(
        &mut self,
        s: &Settings,
        anchors: &[Vec3],
        targets: &[Vec3],
        t: f32,
        colliders: &[Collider<'_>],
        rows: &mut Vec<Row>,
    ) -> Result<()> {
        let dt = s.dt;
        rows.clear();
        for (i, &v) in self.v.iter().enumerate() {
            let goal = self.goals[i];
            let k = goal * s.goal;
            let d = if goal > 0. { s.goal_damp } else { 0. };
            let delta = anchors[i] - self.anchors[i];
            let target = self.anchors[i] + delta * t;
            rows.push(Row {
                diag: Mat3::IDENTITY * (s.mass + dt * (s.drag + d + dt * k)),
                lower: Mat3::ZERO,
                rhs: (s.gravity * s.mass - v * (s.drag + d + dt * k)
                    + (target - self.x[i]) * k
                    + delta * d)
                    * dt,
            });
        }
        for i in 1..self.x.len() {
            let edge = self.x[i] - self.x[i - 1];
            let length = edge.length();
            if length <= f32::EPSILON {
                continue;
            }
            let dir = edge / length;
            let along = outer(dir, dir);
            let ortho = Mat3::IDENTITY - along;
            let rest = self.lengths[i - 1];
            let dv = self.v[i] - self.v[i - 1];
            let mut k = (Mat3::IDENTITY - ortho * (rest / length)) * s.stiffness;
            let mut c = along * s.tension_damp;
            let mut f = -dir * (s.stiffness * (length - rest) + s.tension_damp * dv.dot(dir));
            if i >= 2 {
                let damping = self.bend * s.bending_damp;
                f += (targets[i - 2] - edge) * self.bend - (ortho * dv) * damping;
                let jac = (outer(dir, ortho * dv) + ortho * dv.dot(dir)) * (damping / length);
                k += Mat3::IDENTITY * self.bend;
                k -= jac;
                c += ortho * damping;
            }
            let diag = (c + k * dt) * dt;
            let b = (f - k * dv * dt) * dt;
            rows[i].diag += diag;
            rows[i - 1].diag += diag;
            rows[i].lower = -diag;
            rows[i].rhs += b;
            rows[i - 1].rhs -= b;
        }
        for i in 0..rows.len() {
            if self.goals[i] >= 0.999 {
                rows[i] = Row {
                    diag: Mat3::IDENTITY,
                    lower: Mat3::ZERO,
                    rhs: Vec3::ZERO,
                };
                if let Some(next) = rows.get_mut(i + 1) {
                    next.lower = Mat3::ZERO;
                }
            }
            if i > 0 {
                let coeff = rows[i].lower * rows[i - 1].diag.inverse();
                let prev_b = rows[i - 1].rhs;
                let upper = rows[i].lower.transpose();
                rows[i].diag -= coeff * upper;
                rows[i].rhs -= coeff * prev_b;
            }
        }
        let mut next_delta = Vec3::ZERO;
        for i in (0..rows.len()).rev() {
            let correction = rows
                .get(i + 1)
                .map_or(Vec3::ZERO, |r| r.lower.transpose() * next_delta);
            next_delta = rows[i].diag.inverse() * (rows[i].rhs - correction);
            ensure!(next_delta.is_finite(), "unstable hair cloth matrix");
            self.v[i] += next_delta;
            if self.goals[i] >= 0.999 {
                self.x[i] = self.anchors[i].lerp(anchors[i], t + dt / s.time_scale);
                continue;
            }
            let start = self.x[i];
            let end = start + self.v[i] * dt;
            if let Some((fraction, n, friction)) = colliders
                .iter()
                .filter_map(|c| c.cloth_contact(start, end, s.radius))
                .min_by(|a, b| a.0.total_cmp(&b.0))
            {
                let velocity = self.v[i];
                let tangent = velocity - n * velocity.dot(n);
                let speed = tangent.length();
                self.v[i] = tangent.normalize_or_zero()
                    * (speed - friction * velocity.dot(n).abs()).max(0.);
                self.x[i] = start.lerp(end, fraction) + self.v[i] * dt * (1. - fraction);
            } else {
                self.x[i] = end;
            }
        }
        Ok(())
    }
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
    mut cancelled: impl FnMut() -> bool,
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
    let mut history = (moving || deform).then(|| history::History::new(file, dir));
    let first_sample = history
        .as_mut()
        .map(|h| h.sample(first as f32, deform))
        .transpose()?;
    let first_cage = first_sample
        .as_ref()
        .filter(|_| deform)
        .map(|f| {
            f.cage(
                file,
                object.old,
                modifier,
                part.int("use_modifier_stack") != 0,
            )
        })
        .transpose()?;
    let first_mesh = first_cage.as_ref().unwrap_or(source);
    let first_world = first_sample
        .as_ref()
        .map_or_else(|| world(file, object.old), |f| f.world(file, object.old));
    let strands = particle_cloth_rest::rest_keys(first_mesh, system, part)
        .context("cloth hair root topology is not evaluated")?;
    let roots = particle_cloth_rest::root_transforms(first_mesh, &strands, part.int("from") == 0)
        .context("invalid cloth hair root topology")?;
    let points = strands.iter().map(|s| s.keys.len() + 1).sum::<usize>();
    ensure!(
        points > 0
            && points
                .saturating_mul(((last - first) / step + 1) as usize)
                .saturating_mul(36)
                <= budget
            && points
                .saturating_mul((last - first) as usize)
                .saturating_mul(steps)
                <= 60_000_000,
        "cloth hair bake exceeds embedded cache budget"
    );
    let positions: Vec<Vec<Vec3>> = strands
        .iter()
        .zip(&roots)
        .map(|(strand, (axes, origin))| {
            strand
                .cloth_positions(axes, *origin)
                .map(|p| first_world.transform_point3(p.into()))
                .collect()
        })
        .collect();
    let avg = positions
        .iter()
        .flat_map(|x| x.windows(2))
        .map(|p| p[0].distance(p[1]))
        .sum::<f32>()
        / (points - strands.len()) as f32
        + f32::EPSILON;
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
        dt: time_scale / steps as f32,
        steps,
        radius: coll.map_or(0.015, |v| v.float("epsilon")),
    };
    ensure!(
        fabric.mass > 0. && fabric.dt > 0. && fabric.dt.is_finite(),
        "invalid cloth hair mass or time scale"
    );
    if sim.is_some_and(|v| v.int("bending_model") != 1) || flags & (1 << 13) == 0 {
        notices.push(
            "hair cloth uses angular bending and compression-resistant structural springs".into(),
        );
    }
    if sim.is_some_and(|v| v.float("velocity_smooth") != 0. || v.float("density_strength") != 0.) {
        notices.push(
            "hair cloth continuum velocity smoothing and density forces are not evaluated".into(),
        );
    }
    if coll.is_some_and(|v| v.int("flags") & 4 != 0) {
        notices.push("hair cloth self collision is not evaluated".into());
    }
    let mut colliders = Vec::new();
    let group = coll.map_or(0, |v| v.ptr("group"));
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
        let field = pd.int("forcefield") as usize;
        if (1..14).contains(&field)
            && weights.is_none_or(|v| {
                let w = v.floats::<14>("weight");
                w[0] * w[field] != 0.
            })
            && !notices
                .iter()
                .any(|n: &String| n.starts_with("hair cloth force"))
        {
            notices.push("hair cloth force fields other than gravity are not evaluated".into());
        }
        if o.old == object.old
            || coll.is_some_and(|v| v.int("flags") & 2 == 0)
            || !o
                .modifiers
                .iter()
                .any(|m| m.kind == "COLLISION" && m.show_viewport)
            || (group != 0
                && !file
                    .get(group)
                    .is_some_and(|c| c.list("gobject").any(|l| l.ptr("ob") == o.old)))
        {
            continue;
        }
        if history::moving(file, &o) || history::deforming(file, &o) {
            notices.push(format!(
                "animated hair cloth collider '{}' is not evaluated",
                o.name
            ));
            continue;
        }
        if let Some(c) = Collider::new(file, &o, pd) {
            colliders.push(c);
        } else {
            notices.push(format!(
                "hair cloth collider '{}' has unsupported geometry",
                o.name
            ));
        }
    }
    let random = part.float("bending_random");
    let seed = system.int("seed");
    let mut chains: Vec<_> = positions
        .into_iter()
        .zip(&roots)
        .zip(&strands)
        .map(|((x, (axes, _)), strand)| {
            let bend = fabric.bending
                * (1. - random * psys_frand(seed, strand.particle as u32 + 666)).clamp(0., 1.);
            Chain::new(x, orientation(first_world, *axes), strand, bend)
        })
        .collect();
    let mut frames = Vec::with_capacity(((last - first) / step + 1) as usize);
    let mut rows = Vec::new();
    let mut current = Vec::new();
    let mut targets = Vec::new();
    for frame in first..=last {
        ensure!(!cancelled(), "particle bake cancelled");
        if frame > first {
            let sample = history
                .as_mut()
                .map(|h| h.sample(frame as f32, deform))
                .transpose()?;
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
                    particle_cloth_rest::root_transforms(&cage, &strands, part.int("from") == 0)
                        .context("cloth hair root topology changed")
                })
                .transpose()?;
            for ((chain, strand), (axes, origin)) in chains
                .iter_mut()
                .zip(&strands)
                .zip(new_roots.as_ref().unwrap_or(&roots))
            {
                current.clear();
                current.extend(
                    strand
                        .cloth_positions(axes, *origin)
                        .map(|p| matrix.transform_point3(p.into())),
                );
                targets.clear();
                let mut orient = orientation(matrix, *axes);
                for (i, (&local, p)) in chain
                    .rest_dirs
                    .iter()
                    .zip(chain.x.windows(2).skip(1))
                    .enumerate()
                {
                    targets.push(orient * local * chain.lengths[i + 1]);
                    transport(&mut orient, (p[1] - p[0]).normalize_or_zero());
                }
                for (i, v) in chain.v.iter_mut().enumerate() {
                    if chain.goals[i] >= 0.999 {
                        *v = (current[i] - chain.anchors[i]) / fabric.time_scale;
                    }
                }
                for sub in 0..fabric.steps {
                    chain.step(
                        &fabric,
                        &current,
                        &targets,
                        sub as f32 / fabric.steps as f32,
                        &colliders,
                        &mut rows,
                    )?;
                }
                chain.anchors.copy_from_slice(&current);
            }
        }
        if (frame - first) % step == 0 {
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
    Ok(HairBake {
        generated: (system.ptr("particles") == 0).then_some(strands),
        frames,
        notices,
    })
}
