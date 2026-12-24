use super::*;

pub(super) struct Lights {
    ambient: Vec3,
    local: Vec<Light>,
}
struct Light {
    color: Vec3,
    origin: Vec3,
    direction: Vec3,
    space: glam::Mat3,
    cone: Option<(f32, f32)>,
    sun: bool,
}
impl Lights {
    pub(super) fn read(side: &BlendSidecar, snapshot: &Snapshot) -> Self {
        let file = side.blend();
        let world = file.ids("SC").next().and_then(|s| s.follow("world"));
        let ambient = world.map_or(Vec3::ZERO, |w| {
            Vec3::new(w.float("horr"), w.float("horg"), w.float("horb"))
        });
        let local = file
            .ids("OB")
            .filter(|o| o.int("type") == 10 && o.int("restrictflag") & 4 == 0)
            .filter_map(|o| {
                let mat = entity_matrix(side, snapshot, o.old())?;
                let l = o.follow("data")?;
                let kind = l.int("type");
                let pi = std::f32::consts::PI;
                let norm = glam::Mat3::from_cols(
                    mat.x_axis.truncate().normalize_or_zero(),
                    mat.y_axis.truncate().normalize_or_zero(),
                    mat.z_axis.truncate().normalize_or_zero(),
                );
                let power = match kind {
                    4 => 0.25 / pi,
                    0 | 2 => 0.25 / (pi * pi),
                    _ => 1. / pi,
                };
                let cos = (l.float("spotsize") * 0.5).cos();
                let cone = match kind {
                    2 => Some((cos, (1. - cos) * l.float("spotblend"))),
                    4 => Some((0., 1.)),
                    _ => None,
                };
                Some(Light {
                    color: Vec3::new(l.float("r"), l.float("g"), l.float("b"))
                        * l.float("energy")
                        * power,
                    origin: mat.w_axis.truncate(),
                    direction: norm.z_axis,
                    space: if kind == 4 {
                        norm.inverse()
                    } else {
                        glam::Mat3::from_mat4(mat.inverse())
                    },
                    cone,
                    sun: kind == 1,
                })
            })
            .take(128 - usize::from(world.is_some()))
            .collect();
        Self { ambient, local }
    }
    pub(super) fn at(&self, world: Vec3, normal: Vec3) -> Vec3 {
        let mut sum = self.ambient;
        for light in &self.local {
            if light.sun {
                sum += light.color * normal.dot(light.direction).max(0.);
                continue;
            }
            let d = light.origin - world;
            let total = d.length_squared();
            if total <= f32::MIN_POSITIVE {
                continue;
            }
            let diffuse = normal.dot(d / total.sqrt()).max(0.);
            if diffuse == 0. {
                continue;
            }
            let spot = if let Some((size, blend)) = light.cone {
                let v = light.space * d;
                if v.z <= 0. {
                    continue;
                }
                let cos = v.z / v.length();
                if blend == 0. {
                    if cos >= size { 1. } else { 0. }
                } else {
                    smoothstep((cos - size) / blend)
                }
            } else {
                1.
            };
            sum += light.color * (diffuse * spot / total);
        }
        sum.clamp(Vec3::ZERO, Vec3::splat(1e10))
    }
}

pub(super) fn smoothstep(t: f32) -> f32 {
    let t = t.clamp(0., 1.);
    t * t * (3. - 2. * t)
}

pub(super) fn object_normal(model: Mat4, min: Vec3, max: Vec3, project: Project) -> Vec3 {
    let center = (min + max) * 0.5;
    let size = (max - min) * 0.5 + Vec3::splat(1e-8);
    let view = if project.perspective {
        project.inverse_view.w_axis.truncate() - model.transform_point3(center)
    } else {
        project.inverse_view.z_axis.truncate()
    };
    let inv = glam::Mat3::from_mat4(model).inverse();
    (inv.transpose() * (inv * view / (size * size))).normalize_or_zero()
}
