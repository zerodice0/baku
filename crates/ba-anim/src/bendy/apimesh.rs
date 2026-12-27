//! B-Bone parameter extraction and local deformation joints (BKE armature.cc).
use super::{Armature, Mat4, Result, Vec3, endpoint, ensure};
use crate::{action::Values, armature::convert_local, retarget::vec_roll_to_mat3};
use ba_blend::Value;
use glam::{Mat3, Quat};

const SCALARS: [(&str, &str); 8] = [
    ("ease1", "easein"),
    ("ease2", "easeout"),
    ("roll1", "rollin"),
    ("roll2", "rollout"),
    ("curveInX", "curveinx"),
    ("curveInY", "curveinz"),
    ("curveOutX", "curveoutx"),
    ("curveOutY", "curveoutz"),
];
#[derive(Clone, Copy)]
struct End {
    kind: i64,
    target: Option<usize>,
    flags: i64,
}
#[derive(Clone)]
pub(super) struct Settings {
    base: [f32; 8],
    offset: [f32; 8],
    scale: [Vec3; 2],
    pose_scale: [Vec3; 2],
    ends: [End; 2],
    flags: i64,
    paths: [(String, i32); 14],
}
impl Settings {
    pub fn read(arm: &Armature, i: usize, bone: Value<'_>, channel: Option<Value<'_>>) -> Self {
        let b = &arm.bones[i];
        let ends = std::array::from_fn(|j| {
            let (field, flags, handle) = if j == 0 {
                ("bbone_prev_type", "bbone_prev_flag", "bbone_prev")
            } else {
                ("bbone_next_type", "bbone_next_flag", "bbone_next")
            };
            let kind = bone.int(field);
            let target = if kind == 0 {
                if j == 0 {
                    b.parent.filter(|_| b.flag & super::CONNECTED != 0)
                } else {
                    b.children
                        .iter()
                        .copied()
                        .rev()
                        .find(|&c| arm.bones[c].flag & super::CONNECTED != 0)
                }
            } else {
                let old = bone.ptr(handle);
                arm.bones.iter().position(|b| b.old == old)
            };
            End {
                kind,
                target,
                flags: bone.int(flags),
            }
        });
        let base = SCALARS.map(|(f, _)| bone.float(f));
        let offset = SCALARS.map(|(f, _)| channel.map_or(0., |v| v.float(f)));
        let scale = ["scale_in", "scale_out"].map(|f| Vec3::from_array(bone.floats(f)));
        let pose_scale = ["scale_in", "scale_out"]
            .map(|f| channel.map_or(Vec3::ONE, |v| Vec3::from_array(v.floats(f))));
        let name = &b.name;
        let paths = std::array::from_fn(|j| {
            if j < 8 {
                (format!("pose.bones[{name:?}].bbone_{}", SCALARS[j].1), 0)
            } else {
                (
                    format!(
                        "pose.bones[{name:?}].bbone_scale{}",
                        if j < 11 { "in" } else { "out" }
                    ),
                    ((j - 8) % 3) as i32,
                )
            }
        });
        Self {
            base,
            offset,
            scale,
            pose_scale,
            ends,
            flags: bone.int("bbone_flag"),
            paths,
        }
    }
    pub(super) fn handle_bones<'a>(&'a self, arm: &'a Armature) -> impl Iterator<Item = usize> + 'a {
        self.ends.iter().flat_map(|end| {
            let parent = end.target.filter(|_| end.flags != 0).and_then(|handle| arm.bones[handle].parent);
            end.target.into_iter().chain(parent)
        })
    }
    pub(super) fn unchanged(
        &self, settings: &[Settings], arm: &Armature, matrices: &[Mat4], previous: &[Mat4],
        values: Option<&Values>, before: Option<&Values>,
    ) -> bool {
        if values.is_some() != before.is_some() { return false; }
        let path_equal = |path: &(String, i32)| values.and_then(|v| v.get(path)) == before.and_then(|v| v.get(path));
        self.paths.iter().all(path_equal) && self.ends.iter().enumerate().all(|(side, end)| {
            let Some(handle) = end.target else { return true; };
            matrices[handle] == previous[handle]
                && (end.flags == 0 || arm.bones[handle].parent.is_none_or(|p| matrices[p] == previous[p]))
                && (side != 0 || self.flags & 1 == 0 || path_equal(&settings[handle].paths[3]))
        })
    }

    fn offsets(&self, values: Option<&Values>) -> [f32; 8] {
        std::array::from_fn(|i| {
            self.base[i]
                + values.map_or(0., |v| {
                    v.get(&self.paths[i]).copied().unwrap_or(self.offset[i])
                })
        })
    }
}

pub(super) struct Params {
    pub length: f32,
    size: Vec3,
    ends: [Vec3; 2],
    rolls: [f32; 2],
    parameters: [f32; 8],
    scale: [Vec3; 2],
}

fn size(matrix: Mat4) -> Vec3 {
    Vec3::new(
        matrix.x_axis.truncate().length(),
        matrix.y_axis.truncate().length(),
        matrix.z_axis.truncate().length(),
    )
}
fn basis(axis: Vec3, roll: f32) -> Mat4 {
    Mat4::from_mat3(vec_roll_to_mat3(axis, roll))
}

pub(crate) fn roll(matrix: Mat3, axis: Vec3) -> f32 {
    let relative = vec_roll_to_mat3(axis, 0.).transpose() * matrix;
    // mat3_to_quat normalizes columns and then extracts a normalized quaternion.
    let m = Mat3::from_cols(
        relative.x_axis.normalize_or_zero(),
        relative.y_axis.normalize_or_zero(),
        relative.z_axis.normalize_or_zero(),
    );
    let mut q = Quat::from_mat3(&m).normalize();
    if q.w < 0. {
        q = -q;
    }
    2. * q.y.atan2(q.w)
}

pub(super) fn parameters(
    settings: &[Settings],
    arm: &Armature,
    matrices: &[Mat4],
    i: usize,
    values: Option<&Values>,
) -> Result<Params> {
    let bone = &arm.bones[i];
    let m = matrices[i];
    let s = &settings[i];
    let rest = values.is_none();
    ensure!(
        m.determinant().abs() > 1e-20 && bone.length > 0.,
        "singular bendy bone {}",
        bone.name
    );
    let matrix_scale = size(m);
    let size = if !rest
        && ((matrix_scale.x - matrix_scale.y).abs() > 1e-6
            || (matrix_scale.y - matrix_scale.z).abs() > 1e-6)
    {
        matrix_scale
    } else {
        Vec3::ONE
    };
    let length = bone.length * size.y;
    let inverse = (m * Mat4::from_scale(size.recip())).inverse();
    let head = m.w_axis.truncate();
    let tail = m.transform_point3(Vec3::Y * bone.length);
    let mut ends = [Vec3::Y; 2];
    let mut rolls = [0.; 2];
    let mut parameters = s.offsets(values);
    let mut scale = s.scale;
    if let Some(values) = values {
        for j in 0..2 {
            for c in 0..3 {
                scale[j][c] *= values
                    .get(&s.paths[8 + j * 3 + c])
                    .copied()
                    .unwrap_or(s.pose_scale[j][c]);
            }
        }
    }
    if s.flags & 2 != 0 {
        for j in 0..2 {
            parameters[j] *= scale[j].y;
            parameters[4 + j * 2] *= scale[j].y;
            parameters[5 + j * 2] *= scale[j].y;
        }
    }
    for j in 0..2 {
        let End {
            kind,
            target,
            flags,
        } = s.ends[j];
        let Some(k) = target else {
            continue;
        };
        let handle = &arm.bones[k];
        let t = matrices[k];
        let prev = j == 0;
        let chained = kind != 2 && kind != 3 && handle.segments > 1;
        let handle_head = t.w_axis.truncate();
        let handle_tail = t.transform_point3(Vec3::Y * handle.length);
        let mut point = match kind {
            2 if rest => {
                if prev {
                    Vec3::ZERO
                } else {
                    Vec3::Y * bone.length
                }
            }
            2 => inverse.transform_point3(if prev {
                head - (handle_head - Vec3::from_array(handle.arm_head))
            } else {
                tail + (handle_head - Vec3::from_array(handle.arm_head))
            }),
            3 => inverse.transform_point3(if prev {
                head - (handle_tail - handle_head)
            } else {
                tail + (handle_tail - handle_head)
            }),
            _ => inverse.transform_point3(if prev { handle_head } else { handle_tail }),
        };
        if (prev && chained) || (!prev && !chained) {
            point.y -= length;
        }
        if prev {
            point = -point;
        }
        let axis = if point.length() < 1e-5 * bone.length {
            Vec3::Y
        } else {
            point.normalize_or_zero()
        };
        if !prev || !chained {
            rolls[j] = roll(Mat3::from_mat4(inverse * t), axis);
        }
        ends[j] = axis;
        if prev && s.flags & 1 != 0 {
            parameters[2] += settings[k].offsets(values)[3];
        }
        if !rest && flags != 0 {
            let local = convert_local(arm, k, matrices, t, true)?;
            let handle_scale = self::size(local);
            if flags & 8 != 0 {
                parameters[j] *= handle_scale.y;
                parameters[4 + j * 2] *= handle_scale.y;
                parameters[5 + j * 2] *= handle_scale.y;
            }
            for c in 0..3 {
                if flags & (1 << c) != 0 {
                    scale[j][c] *= handle_scale[c];
                }
            }
        }
    }
    Ok(Params {
        length,
        size,
        ends,
        rolls,
        parameters,
        scale,
    })
}
impl Params {
    pub fn handles(&self, ease: bool, offsets: bool) -> [(Vec3, f32); 2] {
        let [mut a, mut b] = self.ends;
        let [mut r0, mut r1] = self.rolls;
        if ease || offsets {
            let cos = a.dot(b).clamp(-1., 1.);
            let radius = self.length / (1.5 * (1. + ((1. + cos) * 0.5).sqrt()));
            a *= radius * self.parameters[0];
            b *= -radius * self.parameters[1];
        }
        if offsets {
            r0 += self.parameters[2];
            r1 += self.parameters[3];
            a.x += self.parameters[4] * self.size.x;
            a.z += self.parameters[5] * self.size.z;
            b.x += self.parameters[6] * self.size.x;
            b.z += self.parameters[7] * self.size.z;
        }
        [(a, r0), (b, r1)]
    }
    pub fn joints(&self, n: usize) -> Vec<Mat4> {
        let [(p, r0), (q, r1)] = self.handles(true, true);
        let end = Vec3::Y * self.length;
        let q = q + end;
        let eval = |t: f32| {
            let mix = |a: Vec3, b: Vec3| a * (1. - t) + b * t;
            let mid = mix(p, q);
            let left = mix(p * t, mid);
            let right = mix(mid, mix(q, end));
            let tangent = right - left;
            (left + tangent * t, tangent)
        };
        let d = 1. / 32.;
        let d2 = d * d;
        let d3 = d2 * d;
        let d0 = 3. * p;
        let d1 = 3. * (q - 2. * p);
        let d2c = end - 3. * q + 3. * p;
        let mut x = Vec3::ZERO;
        let mut a = d0 * d + d1 * d2 + d2c * d3;
        let mut b = 2. * d1 * d2 + 6. * d2c * d3;
        let c = 6. * d2c * d3;
        let mut distances = [0f32; 33];
        for i in 1..=32 {
            let prev = x;
            x += a;
            a += b;
            b += c;
            distances[i] = distances[i - 1] + prev.distance(x);
        }
        let [lo, hi] = self.scale.map(|v| v.y.max(1e-4).ln());
        let weight = |i| {
            let f = i as f32 / (n - 1) as f32;
            (lo * (1. - f) + hi * f).exp()
        };
        let step = distances[32] / (0..n).map(weight).sum::<f32>();
        let mut out = Vec::with_capacity(n + 1);
        let mut distance = 0.;
        let mut hi = 1;
        for i in 0..=n {
            let f = i as f32 / n as f32;
            let (point, axis) = if i == 0 {
                (Vec3::ZERO, endpoint(p, q - 2. * p))
            } else if i == n {
                (end, endpoint(end - q, (q - p) - (end - q)))
            } else {
                distance += step * weight(i - 1);
                while hi < 32 && distance >= distances[hi] {
                    hi += 1;
                }
                let t = (hi as f32
                    - (distances[hi] - distance)
                        / (distances[hi] - distances[hi - 1]).max(f32::MIN_POSITIVE))
                    * d;
                eval(t)
            };
            let r = r0 * (1. - f) + r1 * f;
            let s = self.scale[0] * (1. - f) + self.scale[1] * f;
            let mut matrix = basis(axis, r);
            matrix.w_axis = point.extend(1.);
            if self.size != Vec3::ONE {
                matrix = Mat4::from_scale(self.size.recip()) * matrix * Mat4::from_scale(self.size);
            }
            matrix.x_axis *= s.x;
            matrix.z_axis *= s.z;
            out.push(matrix);
        }
        out
    }
}
