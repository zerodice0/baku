//! ParticleSettings legacy MTex stack, including Blender's scalar blend math.
use super::{
    texture::{Texture, ValueAt},
    world,
};
use ba_blend::{Value, hair::particle_birth::Root, mesh::Mesh};
use glam::{Mat4, Vec3};

pub(in crate::blend_bridge) const INIT: i64 = 0b1111;
pub(in crate::blend_bridge) const VELOCITY: i64 = 1 << 5;
pub(in crate::blend_bridge) const SIZE: i64 = 1 << 3;
pub(in crate::blend_bridge) const PHYSICS: i64 = (1 << 6) | (1 << 10) | (1 << 11);
const MASKS: [(&str, usize); 14] = [
    ("timefac", 0),
    ("lifefac", 1),
    ("padensfac", 2),
    ("sizefac", 3),
    ("lengthfac", 4),
    ("ivelfac", 5),
    ("fieldfac", 6),
    ("clumpfac", 7),
    ("kinkfac", 8),
    ("roughfac", 9),
    ("gravityfac", 10),
    ("dampfac", 11),
    ("kinkampfac", 12),
    ("twistfac", 13),
];

struct Slot {
    texture: Texture,
    mapping: i64,
    uv: Option<usize>,
    object: Mat4,
    offset: [f32; 3],
    scale: [f32; 3],
    axes: [Option<usize>; 3],
    mode: i64,
    mask: i64,
    weights: [f32; 14],
    default: f32,
}

pub(crate) struct Influences {
    slots: Vec<Slot>,
    origin: Vec3,
    scale: Vec3,
    mask: i64,
}

pub(in crate::blend_bridge) struct Coordinate {
    pub world: Vec3,
    pub age: f32,
    pub normalized_index: f32,
}

impl Influences {
    pub(crate) fn new(part: Value<'_>, mesh: &Mesh, dir: Option<&std::path::Path>, notices: &mut Vec<String>) -> Self {
        let mut slots = Vec::new();
        let mut mask = 0;
        for i in 0..18 {
            let Some(v) = part
                .field("mtex")
                .and_then(|m| m.at(i))
                .and_then(|v| v.follow(""))
            else {
                continue;
            };
            let Some(tex) = v.follow("tex") else {
                continue;
            };
            let bits = v.int("mapto");
            if bits == 0 {
                continue;
            }
            let Some(texture) = Texture::from_tex(tex, dir) else {
                notices.push(format!(
                    "particle texture slot {} ('{}') uses an unsupported texture",
                    i + 1,
                    tex.id_name()
                ));
                continue;
            };
            let mapping = match v.int("texco") {
                16 if part.int("from") == 0 || part.int("distr") == 2 => 8,
                1 | 8 | 16 | 32 | 8192 => v.int("texco"),
                _ => {
                    notices.push(format!(
                        "particle texture slot {} uses unsupported coordinates",
                        i + 1
                    ));
                    continue;
                }
            };
            let mapping_kind = v.int("mapping");
            if tex.int("type") == 8 && mapping_kind != 0 {
                notices.push(format!(
                    "particle texture slot {} uses unsupported image mapping",
                    i + 1
                ));
                continue;
            }
            let uv = mesh
                .uv_maps
                .iter()
                .position(|uv| uv.name == v.string("uvname"));
            let object = v
                .follow("object")
                .map_or(Mat4::IDENTITY, |o| world(part.file(), o.old()).inverse());
            let axes = ["projx", "projy", "projz"].map(|name| match v.int(name) {
                1 => Some(0),
                2 => Some(1),
                3 => Some(2),
                _ => None,
            });
            slots.push(Slot {
                texture,
                mapping,
                uv,
                object,
                offset: v.floats::<3>("ofs"),
                scale: v.floats::<3>("size"),
                axes,
                mode: v.int("blendtype"),
                mask: bits,
                weights: MASKS.map(|(field, _)| v.float(field)),
                default: v.float("def_var"),
            });
            mask |= bits;
        }
        let mut min = Vec3::splat(f32::INFINITY);
        let mut max = Vec3::splat(f32::NEG_INFINITY);
        if !slots.is_empty() {
            for &co in &mesh.positions {
                min = min.min(co.into());
                max = max.max(co.into());
            }
        }
        let (origin, scale) = if min.is_finite() && max.is_finite() {
            (
                (min + max) * 0.5,
                ((max - min) * 0.5).map(|v| if v == 0. { 1. } else { v }),
            )
        } else {
            (Vec3::ZERO, Vec3::ONE)
        };
        Self {
            slots,
            origin,
            scale,
            mask,
        }
    }

    pub(crate) fn hair_add_velocity(&self,mesh:&Mesh,root:Root,world:Vec3,count:usize)->f32 {
        let normalized_index=root.birth_index as f32/count.max(1) as f32;
        self.sample(mesh,root,Coordinate {world,age:0.,normalized_index},VELOCITY,[1.;14])[5]
    }

    const HAIR_MASK: i64 =
        (1 << 2) | (1 << 4) | (1 << 7) | (1 << 8) | (1 << 9) | (1 << 12) | (1 << 13);

    pub(crate) fn has_hair(&self) -> bool {
        self.any(Self::HAIR_MASK)
    }

    pub(crate) fn hair(
        &self,
        mesh: &Mesh,
        world: Mat4,
        face: usize,
        corners: [u32; 4],
        weights: &[f32; 4],
        length: f32,
    ) -> ba_blend::hair::HairTexture {
        let position = corners.into_iter().zip(weights)
            .filter_map(|(corner, &weight)| {
                let vertex = *mesh.corner_verts.get(corner as usize)?;
                Some(Vec3::from(mesh.positions[vertex as usize]) * weight)
            })
            .sum::<Vec3>();
        let mut out = [1.; 14];
        out[4] = length;
        let out = self.sample(
            mesh,
            Root {
                element: face,
                weights: *weights,
                corners,
                position: position.to_array(),
                normal: [0.; 3],
                birth_index: 0,
            },
            Coordinate {
                world: world.transform_point3(position),
                age: 0.,
                normalized_index: 0.5,
            },
            Self::HAIR_MASK,
            out,
        );
        ba_blend::hair::HairTexture {
            exist: out[2],
            length: out[4],
            clump: out[7],
            kink_freq: out[8],
            rough: out[9],
            kink_amp: out[12],
            twist: out[13],
        }
    }

    pub(in crate::blend_bridge) fn any(&self, mask: i64) -> bool {
        self.mask & mask != 0
    }

    pub(in crate::blend_bridge) fn sample(
        &self,
        mesh: &Mesh,
        root: Root,
        co: Coordinate,
        mask: i64,
        mut out: [f32; 14],
    ) -> [f32; 14] {
        if !self.any(mask) {
            return out;
        }
        let mut first_time = true;
        let orco = (Vec3::from(root.position) - self.origin) / self.scale;
        for slot in &self.slots {
            let use_mask = slot.mask & mask;
            if use_mask == 0 {
                continue;
            }
            let coordinate = match slot.mapping {
                8 => co.world,
                32 => slot.object.transform_point3(co.world),
                8192 => Vec3::new(co.age * 2. - 1., co.normalized_index * 2. - 1., 0.),
                16 => {
                    let uv = slot
                        .uv
                        .and_then(|i| mesh.uv_maps.get(i))
                        .map_or(&*mesh.uvs, |v| v.values.as_ref());
                    if uv.get(root.corners[0] as usize).is_some() {
                        let mut sum = [0.; 2];
                        for (corner, w) in root.corners.into_iter().zip(root.weights) {
                            if let Some(p) = uv.get(corner as usize) {
                                sum[0] += p[0] * w;
                                sum[1] += p[1] * w;
                            }
                        }
                        Vec3::new(sum[0] * 2. - 1., sum[1] * 2. - 1., 0.)
                    } else {
                        orco
                    }
                }
                _ => orco,
            };
            let tex = slot.texture.at(Vec3::from_array(std::array::from_fn(|i| {
                slot.scale[i] * (slot.axes[i].map_or(0., |j| coordinate[j]) + slot.offset[i])
            })));
            let value = match tex {
                ValueAt::Scalar(x) => x,
                ValueAt::Rgb(c) => c.dot(Vec3::new(0.2126, 0.7152, 0.0722)),
            };
            for (i, out) in out.iter_mut().enumerate() {
                if use_mask & (1 << i) == 0 {
                    continue;
                }
                let weight = slot.weights[i];
                if i == 0 && first_time {
                    *out = *out * (1. - weight.abs())
                        + weight.abs() * if weight < 0. { 1. - value } else { value };
                    first_time = false;
                } else {
                    *out = blend(slot.default, *out, value, weight, slot.mode);
                }
            }
        }
        for (i, v) in out.iter_mut().enumerate() {
            if mask & (1 << i) == 0 {
                continue;
            }
            if matches!(i, 0 | 1 | 2 | 7 | 8 | 9 | 11 | 12) && *v < 0. {
                *v += 1.;
            }
            *v = v.clamp(if matches!(i, 5 | 6 | 10) { -1. } else { 0. }, 1.);
        }
        out
    }
}

fn blend(tex: f32, out: f32, value: f32, weight: f32, mode: i64) -> f32 {
    let weight_abs = weight.abs();
    let mut a = value * weight_abs;
    let mut b = 1. - a;
    if weight < 0. {
        std::mem::swap(&mut a, &mut b);
    }
    match mode {
        0 => a * tex + b * out,
        1 => (1. - weight_abs + a * tex) * out,
        2 => a * tex + out,
        3 => out - a * tex,
        4 if tex != 0. => b * out + a * out / tex,
        5 => out.min(tex) * a + out * b,
        6 => b * out + a * (tex - out).abs(),
        7 => out.max(tex) * a + out * b,
        8 => 1. - (1. - weight_abs + a * (1. - tex)) * (1. - out),
        9 if out < 0.5 => out * (1. - weight_abs + 2. * a * tex),
        9 => 1. - (1. - weight_abs + 2. * a * (1. - tex)) * (1. - out),
        15 => b * out + a * ((1. - out) * tex * out) + out * (1. - (1. - tex) * (1. - out)),
        16 => out + a * (2. * tex - 1.),
        _ => 0.,
    }
}
