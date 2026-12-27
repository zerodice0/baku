//! Particle effectors and falloff, matching Blender's legacy effect.cc.
use super::{
    Particle, Rng, collisions,
    coupling::{Snapshots, Target},
    history,
    texture::{Texture, ValueAt},
    world,
};
use crate::blend_bridge::rigid::fluid_field;
use ba_blend::{Blend, Value, hair::particle_birth::turbulence, mesh::Mesh, scene::Object};
use glam::{Mat4, Quat, Vec3};

pub(super) struct Field<'a> {
    spec: Value<'a>,
    pub moving_object: Option<u64>,
    old: u64,
    weight: f32,
    rng: Option<Rng>,
    frame: Mat4,
    motion: Vec3,
    geometry: Geometry<'a>,
    texture: Option<Texture>,
    fluid: Option<Box<Fluid<'a>>>,
}

struct Fluid<'a> {
    source: fluid_field::Source<'a>,
    world: Mat4,
    grid: Option<fluid_field::Grid>,
    frame: Option<i32>,
}

enum Source<'a> {
    Own,
    Peer(Target<'a>),
}

enum Geometry<'a> {
    Analytic,
    Points(Vec<(Vec3, Vec3)>),
    Surface(Vec<[Vec3; 3]>),
    Guide(ba_blend::curves::DeformPath),
    Particles {
        source: Source<'a>,
        count: usize,
        amount: usize,
    },
}

impl Geometry<'_> {
    fn new(shape: i64, mesh: &Mesh) -> Option<Self> {
        if mesh.positions.len() > 100_000 || mesh.corner_verts.len() > 400_000 {
            return None;
        }
        if shape == 3 {
            return Some(Self::Points(
                mesh.positions
                    .iter()
                    .enumerate()
                    .map(|(i, &p)| {
                        (
                            p.into(),
                            mesh.normals.get(i).copied().unwrap_or([0., 0., 1.]).into(),
                        )
                    })
                    .collect(),
            ));
        }
        let mut tris = Vec::new();
        let mut local = Vec::new();
        for face in 0..mesh.face_count() {
            let vertices = mesh.face_verts(face)?;
            let point = |i: usize| mesh.positions[vertices[i] as usize];
            ba_blend::triangulate::triangles(vertices.len(), point, &mut local).ok()?;
            tris.extend(local.iter().map(|tri| tri.map(|i| Vec3::from(point(i)))));
        }
        Some(Self::Surface(tris))
    }
}

pub(super) struct Sample {
    pub index: usize,
    pub position: Vec3,
    pub velocity: Vec3,
    pub size: f32,
    pub charge: f32,
    pub timestep: f32,
    pub velocity_to_seconds: f32,
    pub rotation: Option<Quat>,
}

impl<'a> Field<'a> {
    pub(super) fn new(
        file: &Blend<'_>,
        object: &Object,
        spec: Value<'a>,
        weight: f32,
        dir: &std::path::Path,
        notices: &mut Vec<String>,
    ) -> Option<Self> {
        let kind = spec.int("forcefield");
        if kind == 13 && spec.ptr("f_source") == 0 {
            return None; // Blender's FLUID_FLOW field does nothing without a domain.
        }
        if !matches!(kind, 1..=13) {
            notices.push(format!("force field '{}' (type {kind}) is not evaluated", object.name));
            return None;
        }
        let fluid = if kind == 13 {
            let source = match fluid_field::Source::new(spec, dir) {
                Ok(source) => source?,
                Err(error) => {
                    notices.push(format!("force field '{}': {error}", object.name));
                    return None;
                }
            };
            Some(Box::new(Fluid { world: world(file, source.object.old()), source, grid: None, frame: None }))
        } else { None };
        let shape = spec.int("shape");
        let geometry = if kind == 5 {
            let curve = file.get(object.data)?;
            if curve.ty() != "Curve" || curve.int("flag") & (1 << 3) == 0 {
                return None;
            }
            let Some(path) = ba_blend::curves::DeformPath::read_for_constraints(file, object.old)
            else {
                notices.push(format!(
                    "particle GUIDE field '{}' has no evaluable path",
                    object.name
                ));
                return None;
            };
            if curve.ptr("adt") != 0
                || curve.ptr("taperobj") != 0
                || spec.int("kink") != 0
                || spec.int("flag") & (1 << 16) != 0
            {
                notices.push(format!("particle GUIDE field '{}' does not evaluate curve deformation, taper, kink or path weight",object.name));
            }
            Geometry::Guide(path)
        } else if matches!(shape, 2 | 3) && object.ty == ba_blend::scene::ObjectType::Mesh {
            let Some(geometry) = file
                .mesh(object.data)
                .ok()
                .and_then(|m| Geometry::new(shape, &m))
            else {
                notices.push(format!(
                    "particle force field '{}' has an unsupported mesh",
                    object.name
                ));
                return None;
            };
            if file.get(object.data).is_some_and(|m| m.ptr("key") != 0)
                || object.modifiers.iter().any(|m| {
                    m.show_viewport && m.kind != "SURFACE" && !super::super::skip_in_stack(&m.kind)
                })
            {
                notices.push(format!(
                    "particle force field '{}' uses its undeformed mesh",
                    object.name
                ));
            }
            geometry
        } else if shape == 3 {
            return None;
        } else {
            Geometry::Analytic
        };
        let texture = if kind == 6 {
            let tex = spec.follow("tex")?;
            let Some(texture) = Texture::from_tex(tex, Some(dir)) else {
                notices.push(format!(
                    "particle force field '{}' has an unsupported texture '{}'",
                    object.name,
                    tex.id_name()
                ));
                return None;
            };
            Some(texture)
        } else {
            None
        };
        Some(Self {
            spec,
            moving_object: history::moving(file, object).then_some(object.old),
            old: object.old,
            weight,
            rng: (spec.float("f_noise") > 0.).then(|| Rng::new(0)),
            frame: world(file, object.old),
            motion: Vec3::ZERO,
            geometry,
            texture,
            fluid,
        })
    }

    pub(super) fn from_particles(
        system: Value<'a>,
        part: Value<'a>,
        spec: Value<'a>,
        own: bool,
        old: u64,
        weight: f32,
        notices: &mut Vec<String>,
    ) -> Option<Self> {
        let name = system.string("name");
        let kind = spec.int("forcefield");
        if !matches!(kind,1..=4|7..=9|11|12) {
            notices.push(format!(
                "particle force field '{name}' uses an unsupported source field type ({kind})"
            ));
            return None;
        }
        let count = usize::try_from(part.int("totpart")).ok()?;
        let source = if own {
            Source::Own
        } else {
            Source::Peer(Target {
                owner: old,
                system,
                part,
            })
        };
        Some(Self {
            spec,
            moving_object: None,
            old,
            weight,
            rng: (spec.float("f_noise") > 0.).then(|| Rng::new(0)),
            frame: Mat4::IDENTITY,
            motion: Vec3::ZERO,
            texture: None,
            fluid: None,
            geometry: Geometry::Particles {
                source,
                count,
                amount: part.int("effector_amount").max(0) as usize,
            },
        })
    }

    pub(super) fn object(&self) -> u64 {
        self.old
    }

    pub(super) fn kind(&self) -> i64 {
        self.spec.int("forcefield")
    }

    pub(super) fn wind_factor(&self) -> f32 { self.spec.float("f_wind_factor") }

    pub(super) fn uses_visibility(&self) -> bool { self.spec.int("flag") & (1 << 13) != 0 }


    pub(super) fn is_guide(&self) -> bool {
        matches!(self.geometry, Geometry::Guide(_))
    }

    pub(super) fn own_source(&self) -> bool {
        matches!(
            self.geometry,
            Geometry::Particles {
                source: Source::Own,
                ..
            }
        )
    }

    pub(super) fn cost(&self) -> usize {
        match &self.geometry {
            Geometry::Analytic | Geometry::Guide(_) => 1,
            Geometry::Points(p) => p.len(),
            Geometry::Surface(t) => t.len(),
            Geometry::Particles { count, amount, .. } => {
                if *amount == 0 {
                    *count
                } else {
                    (*count).min(*amount)
                }
            }
        }
    }

    pub(super) fn transform(&mut self, world: Mat4) {
        self.motion = world.w_axis.truncate()-self.frame.w_axis.truncate();
        self.frame = world;
    }

    pub(super) fn surface_motion(&self) -> Vec3 {
        if matches!(self.geometry, Geometry::Surface(_)) { self.motion } else { Vec3::ZERO }
    }

    pub(super) fn peer(&self) -> Option<Target<'a>> {
        match &self.geometry {
            Geometry::Particles {
                source: Source::Peer(target),
                ..
            } => Some(*target),
            _ => None,
        }
    }

    pub(super) fn fluid_domain(&self) -> Option<u64> { self.fluid.as_ref().map(|f| f.source.object.old()) }

    pub(super) fn fluid_world(&mut self, world: Mat4) {
        if let Some(fluid) = &mut self.fluid && fluid.world != world {
            fluid.world = world;
            fluid.frame = None;
        }
    }

    pub(super) fn prepare(&mut self, frame: f32) {
        if let Some(fluid) = &mut self.fluid {
            let frame = (frame.ceil() as i32).saturating_sub(1);
            if fluid.frame != Some(frame) {
                fluid.grid = fluid.source.frame(frame, fluid.world, self.spec.int("flag") & (1 << 17) != 0);
                fluid.frame = Some(frame);
            }
        }
        if let Some(rng) = &mut self.rng {
            rng.seed((self.spec.int("seed") as u32).wrapping_add(frame.ceil().abs() as u32));
        }
    }

    pub(super) fn guide(&self, root: Vec3, age: f32) -> Option<(Vec3, f32)> {
        let Geometry::Guide(path) = &self.geometry else {
            return None;
        };
        let age = age / (1. - self.spec.float("free_end"));
        if !age.is_finite() || age > 1. {
            return None;
        }
        let eval = |t: f32| {
            let (co, _, rad) = path.sample(t)?;
            let a = Vec3::from(path.sample((t - 0.0001).max(0.))?.0);
            let b = Vec3::from(path.sample((t + 0.0001).min(1.))?.0);
            let tangent = self.frame.transform_vector3(a - b).try_normalize()?;
            Some((self.frame.transform_point3(co.into()), tangent, rad))
        };
        let (start, d0, _) = eval(0.)?;
        let mut offset = root - start;
        let strength = self.weight * falloff(self.spec, offset, d0, offset.length());
        if strength <= 0. {
            return None;
        }
        let t = if self.spec.int("flag") & 4 != 0 {
            age * strength
        } else {
            age
        };
        let (co, d1, radius) = eval(t)?;
        if t != 0. {
            offset = Quat::from_rotation_arc(d0, d1) * offset;
        }
        let clump = self.spec.float("clump_fac");
        let pow = self.spec.float("clump_pow");
        let pow = if pow < 0. { 1. + pow } else { 1. + 9. * pow };
        let fac = if clump < 0. {
            -clump * (1. - age).powf(pow)
        } else {
            clump * age.powf(pow)
        };
        Some((co + offset * radius * (1. - fac), strength))
    }

    pub(super) fn surface(&self, p: Vec3, object: Option<u64>) -> Option<(u64, Vec3, Vec3)> {
        if object.is_some_and(|old| old != self.old) {
            return None;
        }
        let Geometry::Surface(tris) = &self.geometry else {
            return None;
        };
        tris.iter()
            .filter_map(|tri| {
                let world = tri.map(|q| self.frame.transform_point3(q));
                let n = (world[1] - world[0])
                    .cross(world[2] - world[0])
                    .try_normalize()?;
                Some((self.old, collisions::closest(p, world).0, n))
            })
            .min_by(|&(_, a, _), &(_, b, _)| {
                p.distance_squared(a).total_cmp(&p.distance_squared(b))
            })
    }

    pub(super) fn signal(&self, s: &Sample, target: Option<u64>, sign: f32) -> Option<(Vec3, f32)> {
        let kind = self.spec.int("forcefield");
        if target.map_or(kind != 10, |old| old != self.old) {
            return None;
        }
        let center = self.frame.w_axis.truncate();
        let axis = self.frame.z_axis.truncate().normalize_or_zero();
        let offset = s.position - center;
        let axial = axis * offset.dot(axis);
        let point = match &self.geometry {
            Geometry::Guide(_) | Geometry::Particles { .. } => center,
            Geometry::Analytic => match self.spec.int("shape") {
                1 if kind != 2 => s.position - axial,
                1 | 4 => center + axial,
                _ => center,
            },
            Geometry::Points(points) => self.frame.transform_point3(points.first()?.0),
            Geometry::Surface(_) => self.surface(s.position, None)?.1,
        };
        let priority = if kind == 10 {
            sign * self.spec.float("f_strength")
                * self.weight
                * falloff(self.spec, offset, axis, (s.position - point).length())
        } else {
            1.
        };
        Some((point, priority))
    }

    pub(super) fn apply(
        &mut self,
        s: &Sample,
        own: &[Particle],
        peers: Option<&Snapshots<'_>>,
        colliders: &[collisions::Collider<'_>],
        angular: &mut Vec3,
    ) -> Vec3 {
        let pd = self.spec;
        let kind = pd.int("forcefield");
        let flags = pd.int("flag");
        if kind == 10 || flags & (1 << 14) == 0 && (flags & (1 << 15) == 0 || s.rotation.is_none())
        {
            return Vec3::ZERO;
        }
        let frame = self.frame;
        let center = frame.w_axis.truncate();
        let axis = frame.z_axis.truncate().normalize_or_zero();
        let offset = s.position - center;
        let axial = axis * offset.dot(axis);
        let shape = pd.int("shape");
        let mut force = Vec3::ZERO;
        let mut one = |location, normal, center, axis, source_size| {
            apply_at(
                pd,
                kind,
                flags,
                &mut self.rng,
                self.old,
                self.weight,
                s,
                colliders,
                location,
                normal,
                center,
                axis,
                angular,
                self.texture.as_ref(),
                self.fluid.as_ref().and_then(|fluid| fluid.grid.as_ref()),
                frame,
                source_size,
            )
        };
        match &self.geometry {
            Geometry::Guide(_) => {}
            Geometry::Particles { source, amount, .. } => {
                let (rows, self_effect) = match source {
                    Source::Own => (own, true),
                    Source::Peer(target) => (
                        peers
                            .and_then(|p| p.get(&target.system.old()))
                            .map_or(&[][..], |p| p.rows.as_slice()),
                        false,
                    ),
                };
                if rows.is_empty() {
                    return Vec3::ZERO;
                }
                let mut a = 0;
                let mut b = rows.len();
                if kind == 7 && flags & (1 << 7) == 0 {
                    a = s.index % rows.len();
                    b = a + 1;
                }
                let step = if *amount == 0 {
                    1
                } else {
                    rows.len().div_ceil(*amount)
                };
                for i in (a..b).step_by(step.max(1)) {
                    let other = rows[i];
                    if (self_effect && i == s.index) || other.alive != super::Alive::Alive {
                        continue;
                    }
                    let axis = other.rotation * Vec3::X;
                    force += one(other.position, axis, other.position, axis, other.size);
                }
            }
            Geometry::Analytic => {
                let point = match shape {
                    1 if kind != 2 => s.position - axial,
                    1 | 4 => center + axial,
                    _ => center,
                };
                force = one(point, axis, center, axis, 0.);
            }
            Geometry::Points(points) if kind == 7 && !points.is_empty() => {
                let (point, normal) = points[s.index % points.len()];
                force = one(
                    frame.transform_point3(point),
                    frame.transform_vector3(normal).normalize_or_zero(),
                    center,
                    axis,
                    0.,
                );
            }
            Geometry::Points(points) => {
                for &(point, normal) in points {
                    force += one(
                        frame.transform_point3(point),
                        frame.transform_vector3(normal).normalize_or_zero(),
                        center,
                        axis,
                        0.,
                    );
                }
            }
            Geometry::Surface(tris) => {
                let corrected = s.position + s.velocity * s.timestep;
                let mut nearest = None;
                for tri in tris {
                    let points = tri.map(|p| frame.transform_point3(p));
                    let point = collisions::closest(corrected, points).0;
                    let dist = corrected.distance_squared(point);
                    if nearest.is_none_or(|(old, _, _)| dist < old) {
                        let normal = (points[1] - points[0])
                            .cross(points[2] - points[0])
                            .normalize_or_zero();
                        nearest = Some((dist, point, normal));
                    }
                }
                if let Some((_, point, normal)) = nearest {
                    force = one(point, normal, center, axis, 0.);
                }
            }
        }
        force
    }
}

fn texture_force(
    texture: &Texture,
    pd: Value<'_>,
    p: Vec3,
    axis: Vec3,
    world: Mat4,
    weight: f32,
) -> Vec3 {
    let flags = pd.int("flag");
    let planar = flags & (1 << 7) != 0;
    let co = if flags & (1 << 6) != 0 {
        let mut q = world.inverse().transform_point3(p);
        if planar {
            q.z = 0.;
        }
        q
    } else if planar {
        p - axis * p.dot(axis)
    } else {
        p
    };
    let mode = pd.int("tex_mode");
    let a = texture.at(co);
    let strength = pd.float("f_strength") * weight;
    let nabla = pd.float("tex_nabla");
    let mut result = if let ValueAt::Rgb(rgb) = a
        && mode == 0
    {
        (Vec3::splat(0.5) - rgb) * strength
    } else if nabla != 0. {
        let next = [Vec3::X, Vec3::Y, Vec3::Z].map(|v| texture.at(co + v * nabla));
        if mode == 2
            && let ValueAt::Rgb(a) = a
            && let [ValueAt::Rgb(x), ValueAt::Rgb(y), ValueAt::Rgb(z)] = next
        {
            Vec3::new(
                y.z - a.z - (z.y - a.y),
                z.x - a.x - (x.z - a.z),
                x.y - a.y - (y.x - a.x),
            ) * (strength / nabla)
        } else {
            Vec3::from_array(next.map(|n| a.scalar() - n.scalar())) * (strength / nabla)
        }
    } else {
        Vec3::ZERO
    };
    if planar {
        result -= axis * result.dot(axis);
    }
    result
}

fn noise(rng: &mut Rng, strength: f32) -> f32 {
    let a = (rng.get_int32().wrapping_add(1) % 128) as f32;
    let b = rng.get_float() + 1.;
    (if a > 64. { 1. } else { -1. }) * (a / b) * strength / 128.
}

fn falloff(pd: Value<'_>, offset: Vec3, axis: Vec3, dist: f32) -> f32 {
    let flags = pd.int("flag");
    let z = offset.dot(axis);
    match pd.int("zdir") {
        1 if z < 0. => return 0.,
        2 if z > 0. => return 0.,
        _ => {}
    }
    let fall = |d: f32, p: f32, min: f32, max: f32, bits: (i64, i64)| {
        if flags & bits.1 != 0 && d > max {
            0.
        } else if flags & bits.0 != 0 && d < min {
            1.
        } else {
            f64::from(1. + d - if flags & bits.0 != 0 { min } else { 0. }).powf(-f64::from(p))
                as f32
        }
    };
    let mode = pd.int("falloff");
    let mut w = fall(
        if mode == 0 { dist } else { z.abs() },
        pd.float("f_power"),
        pd.float("mindist"),
        pd.float("maxdist"),
        (1 << 8, 1),
    );
    if mode != 0 {
        let r = if mode == 1 {
            (offset - axis * z).length()
        } else {
            (z / offset.length().max(f32::EPSILON))
                .clamp(-1., 1.)
                .acos()
                .to_degrees()
        };
        w *= fall(
            r,
            pd.float("f_power_r"),
            pd.float("minrad"),
            pd.float("maxrad"),
            (1 << 10, 1 << 9),
        );
    }
    w
}

#[allow(clippy::too_many_arguments)]
fn apply_at(
    pd: Value<'_>,
    kind: i64,
    flags: i64,
    rng: &mut Option<Rng>,
    old: u64,
    weight: f32,
    s: &Sample,
    colliders: &[collisions::Collider<'_>],
    location: Vec3,
    axis: Vec3,
    center: Vec3,
    center_axis: Vec3,
    angular: &mut Vec3,
    texture: Option<&Texture>,
    fluid: Option<&fluid_field::Grid>,
    world: Mat4,
    source_size: f32,
) -> Vec3 {
    let offset = s.position - center;
    let delta = s.position - location;
    let dist = delta.length();
    let mut w = weight * falloff(pd, offset, axis, dist);
    if w <= 0. {
        return Vec3::ZERO;
    }
    if flags & (1 << 13) != 0 {
        for c in colliders {
            if let Some(opacity) = c.obscures(s.position, location, old) {
                w *= opacity;
            }
        }
        if w <= 0. {
            return Vec3::ZERO;
        }
    }
    if let Some(texture) = texture {
        if flags & (1 << 14) == 0 {
            return Vec3::ZERO;
        }
        return texture_force(texture, pd, s.position, axis, world, w);
    }
    let mut strength = pd.float("f_strength");
    let mut damping = pd.float("f_damp");
    if let Some(rng) = rng {
        let magnitude = pd.float("f_noise");
        strength += noise(rng, magnitude);
        if matches!(kind, 7 | 12) {
            damping += noise(rng, magnitude);
        }
    }
    let shape = pd.int("shape");
    let velocity = s.velocity;
    let speed_scale = s.velocity_to_seconds;
    let normal = delta.normalize_or_zero();
    let force = match kind {
        1 => {
            let strength = if flags & (1 << 18) != 0 {
                if dist < f32::EPSILON {
                    0.
                } else {
                    strength / dist.powi(2)
                }
            } else {
                strength
            };
            normal * (strength * w)
        }
        2 if shape == 0 => axis.cross(delta).normalize_or_zero() * (strength * dist * w),
        2 => {
            let spin = center_axis.cross(offset) * (strength * w);
            center_axis.cross(spin) * (strength * w) + spin - velocity*speed_scale
        }
        3 => {
            let magnetic = if matches!(shape, 0 | 4) {
                axis.cross(delta).normalize_or_zero()
            } else {
                axis
            };
            velocity.cross(magnetic * (strength * w))*speed_scale
        }
        4 => axis * (strength * w),
        7 => {
            -normal * ((dist - pd.float("f_size")) * strength * w)
                - velocity * (damping * 2. * strength.abs().sqrt() * speed_scale)
        }
        8 => delta * (s.charge * strength * w),
        9 if dist > f32::EPSILON => {
            let ratio = ((s.size + source_size) / dist).powi(6);
            delta * (strength * (ratio * (ratio - 1.) / dist).min(2.))
        }
        11 => {
            let co = if flags & (1 << 6) != 0 {
                s.position
            } else {
                offset + center_axis
            };
            let size = pd.float("f_size");
            Vec3::from_array([
                turbulence(size, co.x, co.y, co.z, 2),
                turbulence(size, co.y, co.z, co.x, 2),
                turbulence(size, co.z, co.x, co.y, 2),
            ]) * 2.
                * (strength * w)
                - Vec3::splat(strength * w)
        }
        12 => -velocity * ((strength.min(2.) * velocity.length()*speed_scale + damping.min(2.)) * w * speed_scale),
        13 => {
            let Some((flow, density)) = fluid.and_then(|grid| grid.sample(s.position, flags & (1 << 17) != 0)) else {
                return Vec3::ZERO;
            };
            w *= strength * density;
            flow * w
        }
        _ => Vec3::ZERO,
    };
    let flow = pd.float("f_flow") * w;
    if flags & (1 << 15) != 0
        && let Some(rotation) = s.rotation
    {
        *angular += (rotation * Vec3::X).cross(force) - *angular * flow;
    }
    if flags & (1 << 14) == 0 {
        Vec3::ZERO
    } else if matches!(kind, 7 | 12) {
        force / speed_scale
    } else {
        force / speed_scale - velocity * flow
    }
}
