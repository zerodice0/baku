//! Central forces for Blender's non-particle effected points (effect.cc).
use crate::blend_bridge::{
    eval::clouds::turbulence,
    rigid_solver::{Body, Pose},
};
use ba_blend::{Blend, Value, hair::improved_turbulence, mesh::Mesh};
use glam::{Mat4, Vec3};
use parry3d::{math::Vector, query::PointQuery, shape::Triangle};
use std::{collections::HashMap, path::Path};

pub(super) struct FieldMesh {
    points: Vec<(Vec3, Vec3)>,
    triangles: Vec<[Vec3; 3]>,
}

impl FieldMesh {
    pub fn new(
        file: &Blend<'_>,
        dir: &Path,
        object: Value<'_>,
        pd: Value<'_>,
        world: Mat4,
        frame: f32,
        warnings: &mut Vec<String>,
    ) -> Option<Self> {
        let mesh = super::geometry::mesh(file, dir, object, pd, frame, warnings)?;
        Self::from_mesh(&mesh, world, pd.int("shape") == 3)
    }

    fn from_mesh(mesh: &Mesh, world: Mat4, vertices: bool) -> Option<Self> {
        let indices = super::geometry::triangles(mesh)?;
        let positions: Vec<_> = mesh
            .positions
            .iter()
            .copied()
            .map(Vec3::from_array)
            .collect();
        let points = if vertices {
            let mut normals = vec![Vec3::ZERO; positions.len()];
            for tri in &indices {
                let [a, b, c] = tri.map(|i| positions[i as usize]);
                let n = (b - a).cross(c - a).normalize_or_zero();
                for corner in 0..3 {
                    let i = tri[corner] as usize;
                    let a = positions[tri[(corner + 1) % 3] as usize] - positions[i];
                    let b = positions[tri[(corner + 2) % 3] as usize] - positions[i];
                    let length = a.length() * b.length();
                    if length > f32::EPSILON {
                        normals[i] += n * (a.dot(b) / length).clamp(-1., 1.).acos();
                    }
                }
            }
            positions
                .iter()
                .zip(normals)
                .map(|(&p, n)| {
                    (
                        world.transform_point3(p),
                        world.transform_vector3(n).normalize_or_zero(),
                    )
                })
                .collect()
        } else {
            Vec::new()
        };
        let triangles = if vertices {
            Vec::new()
        } else {
            indices
                .into_iter()
                .map(|tri| tri.map(|i| world.transform_point3(positions[i as usize])))
                .collect()
        };
        Some(Self { points, triangles })
    }

    fn surface(&self, near: Vec3) -> Option<(Vec3, Vec3)> {
        self.triangles
            .iter()
            .filter_map(|&[a, b, c]| {
                let normal = (b - a).cross(c - a).try_normalize()?;
                let triangle = Triangle::new(
                    Vector::from_array(a.to_array()),
                    Vector::from_array(b.to_array()),
                    Vector::from_array(c.to_array()),
                );
                let projected =
                    triangle.project_local_point(Vector::from_array(near.to_array()), true);
                let point = Vec3::from_array(projected.point.to_array());
                Some(((near - point).length_squared(), point, normal))
            })
            .min_by(|a, b| a.0.total_cmp(&b.0))
            .map(|(_, p, n)| (p, n))
    }

    fn intersects(&self, origin: Vec3, segment: Vec3) -> bool {
        self.triangles.iter().any(|&[a, b, c]| {
            let (e1, e2) = (b - a, c - a);
            let p = segment.cross(e2);
            let det = e1.dot(p);
            if det.abs() <= f32::EPSILON {
                return false;
            }
            let t = origin - a;
            let u = t.dot(p) / det;
            if !(0. ..=1.).contains(&u) {
                return false;
            }
            let q = t.cross(e1);
            let v = segment.dot(q) / det;
            v >= 0. && u + v <= 1. && (0. ..=1.).contains(&(e2.dot(q) / det))
        })
    }
}

pub(super) struct Blocker {
    object: u64,
    absorption: f32,
    mesh: FieldMesh,
}

pub(super) fn blockers(
    file: &Blend<'_>,
    dir: &Path,
    objects: &[Value<'_>],
    worlds: &HashMap<u64, Mat4>,
    frame: f32,
    warnings: &mut Vec<String>,
    out: &mut Vec<Blocker>,
) {
    out.clear();
    for &object in objects {
        let Some(pd) = object
            .follow("pd")
            .filter(|pd| pd.int("deflect") != 0 && pd.float("absorption") > 0.)
        else {
            continue;
        };
        let Some(&world) = worlds.get(&object.old()) else {
            continue;
        };
        if let Some(mesh) = super::geometry::mesh(file, dir, object, pd, frame, warnings)
            .and_then(|mesh| FieldMesh::from_mesh(&mesh, world, false))
        {
            out.push(Blocker {
                object: object.old(),
                absorption: pd.float("absorption").clamp(0., 1.),
                mesh,
            });
        }
    }
}

pub(super) struct Field<'a> {
    pub object: u64,
    pub data: Value<'a>,
    pub pose: Pose,
    pub world: Mat4,
    pub geometry: Option<FieldMesh>,
    pub fluid: Option<super::fluid_field::Grid>,
    pub frame: i32,
    pub strength: f32,
    pub damping: f32,
    pub flow: f32,
    pub weight: f32,
}

struct Random(u64);
impl Random {
    fn next(&mut self) -> u32 {
        self.0 = (self.0.wrapping_mul(0x5deece66d) + 11) & 0xffffffffffff;
        (self.0 >> 17) as u32
    }
    fn noise(&mut self, strength: f32) -> f32 {
        let r = ((self.next() + 1) % 128) as f32;
        let f = self.next() as f32 / 2147483648. + 1.;
        let sign = if r > 64. { 1. } else { -1. };
        sign * (r / f) * strength / 128.
    }
}

impl Field<'_> {
    pub fn unsupported(data: Value<'_>) -> Option<&'static str> {
        match data.int("forcefield") {
            1..=5 | 7..=12 => None,
            6 => data.follow("tex").and_then(|tex| {
                (tex.int("type") != 0
                    && (tex.int("type") != 1
                        || !matches!(tex.int("noisebasis"), 1 | 2)
                        || tex.int("flag") & 1 != 0))
                    .then_some("texture field with a non-Perlin-Clouds texture or color ramp")
            }),
            13 => None,
            _ => Some("unknown field type"),
        }
    }

    pub fn force(&self, body: &Body, fps: f32, blockers: &[Blocker]) -> Vec3 {
        let pd = self.data;
        let kind = pd.int("forcefield");
        let shape = pd.int("shape");
        if pd.int("flag") & (1 << 14) == 0 || kind == 10 {
            return Vec3::ZERO;
        }
        if kind == 6 && pd.ptr("tex") == 0 {
            return Vec3::ZERO;
        }
        let seed = (pd.int("seed") as u32).wrapping_add(self.frame.unsigned_abs());
        let mut random = Random((u64::from(seed) << 16) | 0x330e);
        let normal = self
            .world
            .z_axis
            .truncate()
            .try_normalize()
            .unwrap_or(self.pose.q * Vec3::Z);
        let center = body.pose.p - self.pose.p;
        let z = center.dot(normal);
        let sample =
            |p, n, rng: &mut Random| self.sample(body, fps, blockers, p, n, center, normal, rng);
        match (shape, &self.geometry) {
            (3, Some(mesh)) => mesh
                .points
                .iter()
                .take(if kind == 7 { 1 } else { usize::MAX })
                .map(|&(p, n)| sample(p, n, &mut random))
                .sum(),
            (3, None) => Vec3::ZERO,
            (2, Some(mesh)) => mesh
                .surface(body.pose.p + body.v)
                .map_or(Vec3::ZERO, |(p, n)| sample(p, n, &mut random)),
            (4, _) | (1, _) if shape == 4 || kind == 2 => {
                sample(self.pose.p + normal * z, normal, &mut random)
            }
            (1, _) => sample(body.pose.p - normal * z, normal, &mut random),
            _ => sample(self.pose.p, normal, &mut random),
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn sample(
        &self,
        body: &Body,
        fps: f32,
        blockers: &[Blocker],
        point: Vec3,
        normal: Vec3,
        center: Vec3,
        axis: Vec3,
        random: &mut Random,
    ) -> Vec3 {
        let pd = self.data;
        let kind = pd.int("forcefield");
        let flag = pd.int("flag");
        let mut delta = body.pose.p - point;
        let dist = delta.length();
        let z = center.dot(normal);
        if (pd.int("zdir") == 1 && z < 0.) || (pd.int("zdir") == 2 && z > 0.) {
            return Vec3::ZERO;
        }
        let fade = |x: f32, min, max, power, min_bit, max_bit| {
            if flag & max_bit != 0 && x > pd.float(max) {
                return 0.;
            }
            let base = if flag & min_bit != 0 {
                pd.float(min)
            } else {
                0.
            };
            (1. + (x - base).max(0.)).powf(-pd.float(power))
        };
        let fol = pd.int("falloff");
        let mut fall = self.weight
            * fade(
                if fol == 0 { dist } else { z.abs() },
                "mindist",
                "maxdist",
                "f_power",
                1 << 8,
                1,
            );
        if fol != 0 {
            let r = if fol == 1 {
                (center - normal * z).length()
            } else {
                (z / center.length().max(f32::EPSILON))
                    .clamp(-1., 1.)
                    .acos()
                    .to_degrees()
            };
            fall *= fade(r, "minrad", "maxrad", "f_power_r", 1 << 10, 1 << 9);
        }
        if fall > 0. && flag & (1 << 13) != 0 {
            for blocker in blockers {
                if blocker.object != self.object && blocker.mesh.intersects(body.pose.p, -delta) {
                    fall *= 1. - blocker.absorption;
                    if fall <= 0. {
                        break;
                    }
                }
            }
        }
        if fall <= 0. {
            return Vec3::ZERO;
        }
        if kind == 6 {
            return self.texture(body.pose.p, normal, fall);
        }
        let mut strength = self.strength;
        let mut damping = self.damping;
        let noise = pd.float("f_noise");
        if noise > 0. {
            strength += random.noise(noise);
            if matches!(kind, 7 | 12) {
                damping += random.noise(noise);
            }
        }
        let shape = pd.int("shape");
        let size = pd.float("f_size");
        let force = match kind {
            1 => {
                let distance = if flag & (1 << 18) == 0 {
                    1.
                } else if dist < f32::EPSILON {
                    0.
                } else {
                    dist.powi(-2)
                };
                delta.normalize_or_zero() * (strength * fall * distance)
            }
            2 if shape == 0 => normal.cross(delta).normalize_or_zero() * (strength * dist * fall),
            2 => {
                let tangent = axis.cross(center) * (strength * fall);
                axis.cross(tangent) * (strength * fall) + tangent - body.v * fps
            }
            3 => {
                let field = if matches!(shape, 0 | 4) {
                    normal.cross(delta)
                } else {
                    normal
                };
                body.v.cross(field.normalize_or_zero() * (strength * fall)) * fps
            }
            4 => normal * (strength * fall),
            // Guides only follow their curve in the separate particle guide path.
            // The central-force switch uses the default displacement vector.
            5 => delta,
            7 => {
                if size != 0. && dist > f32::EPSILON {
                    delta *= (dist - size) / dist;
                }
                -delta * (strength * fall) - body.v * (damping * 2. * strength.abs().sqrt() * fps)
            }
            // The rigid point has no particle charge or particle radius.
            8 | 9 => Vec3::ZERO,
            11 => {
                let p = if flag & (1 << 6) != 0 {
                    body.pose.p
                } else {
                    center + axis
                };
                let noise = |v: Vec3| 2. * improved_turbulence(size, v.to_array(), 2, false) - 1.;
                Vec3::new(
                    noise(p),
                    noise(Vec3::new(p.y, p.z, p.x)),
                    noise(Vec3::new(p.z, p.x, p.y)),
                ) * (strength * fall)
            }
            12 => {
                let speed = body.v.length() * fps;
                -body.v * (fall * (strength.min(2.) * speed + damping.min(2.)) * fps)
            }
            13 => {
                let Some((velocity, density)) = self
                    .fluid
                    .as_ref()
                    .and_then(|grid| grid.sample(body.pose.p, flag & (1 << 17) != 0))
                else {
                    return Vec3::ZERO;
                };
                let influence = strength * fall * density;
                return velocity * (influence / fps) - body.v * (self.flow * influence);
            }
            _ => Vec3::ZERO,
        };
        force / fps
            - if matches!(kind, 7 | 12) {
                Vec3::ZERO
            } else {
                body.v * (self.flow * fall)
            }
    }

    fn texture(&self, mut p: Vec3, normal: Vec3, fall: f32) -> Vec3 {
        let pd = self.data;
        let Some(tex) = pd.follow("tex").filter(|tex| tex.int("type") == 1) else {
            return Vec3::ZERO;
        };
        let flag = pd.int("flag");
        if flag & (1 << 6) != 0 {
            p = self.world.inverse().transform_point3(p);
        }
        if flag & (1 << 7) != 0 {
            if flag & (1 << 6) != 0 {
                p.z = 0.;
            } else {
                p -= normal * p.dot(normal);
            }
        }
        let rgb = tex.int("stype") == 1;
        let size = tex.float("noisesize");
        let scale = if size == 0. { 1. } else { size.recip() };
        let detail = tex.int("noisedepth").clamp(0, 16) as u32;
        let hard = tex.int("noisetype") != 0;
        let raw = |v: Vec3| {
            if tex.int("noisebasis") == 2 {
                improved_turbulence(size, v.to_array(), detail as i32, hard)
            } else {
                turbulence(v.to_array(), scale, detail, hard)
            }
        };
        let correct = |v: f32| (v - 0.5) * tex.float("contrast") + tex.float("bright") - 0.5;
        let sample = |v: Vec3| {
            if rgb {
                let c = Vec3::new(
                    raw(v),
                    raw(Vec3::new(v.y, v.x, v.z)),
                    raw(Vec3::new(v.y, v.z, v.x)),
                );
                let dark = Vec3::new(tex.float("rfac"), tex.float("gfac"), tex.float("bfac"));
                let mut c = Vec3::from_array(c.to_array().map(correct)) * dark;
                let clamp = tex.int("flag") & (1 << 10) == 0;
                if clamp {
                    c = c.max(Vec3::ZERO);
                }
                let saturation = tex.float("saturation");
                if saturation != 1. {
                    let value = Vec3::splat(c.max_element());
                    c = value + (c - value) * saturation;
                    if clamp {
                        c = c.max(Vec3::ZERO);
                    }
                }
                c
            } else {
                let v = correct(raw(v));
                Vec3::splat(if tex.int("flag") & (1 << 10) != 0 {
                    v
                } else {
                    v.clamp(0., 1.)
                })
            }
        };
        let base = sample(p);
        let mode = pd.int("tex_mode");
        let strength = self.strength * fall;
        let nabla = pd.float("tex_nabla");
        let mut f = if rgb && mode == 0 {
            (Vec3::splat(0.5) - base) * strength
        } else if nabla != 0. {
            let dx = sample(p + Vec3::X * nabla) - base;
            let dy = sample(p + Vec3::Y * nabla) - base;
            let dz = sample(p + Vec3::Z * nabla) - base;
            let force = if rgb && mode == 2 {
                Vec3::new(dy.z - dz.y, dz.x - dx.z, dx.y - dy.x)
            } else {
                -Vec3::new(dx.element_sum(), dy.element_sum(), dz.element_sum()) / 3.
            };
            force * (strength / nabla)
        } else {
            Vec3::ZERO
        };
        if flag & (1 << 7) != 0 {
            f -= normal * f.dot(normal);
        }
        f
    }
}
