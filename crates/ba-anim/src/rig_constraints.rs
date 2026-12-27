//! Action, Locked Track, Limit Distance and Floor pose constraints.
//!
//! `ba_blend::pose::Constraint` carries only the common fields for these
//! kinds, so the binder reads their data blocks from the raw constraint.
//! The solvers mirror `actcon_get_tarmat`/`actcon_evaluate`,
//! `locktrack_evaluate`, `distlimit_evaluate` and `minmax_evaluate` in
//! Blender's constraint.cc.

use super::{mat3_of, mat4_to_eul_ordered, mat4_to_size, mul_aligned_scale, mul_split_channels};
use crate::{action::Values, armature::Transform, binding};
use anyhow::{Context, Result, bail, ensure};
use ba_blend::{
    Value,
    pose::{Constraint, Pose},
    rig::{Action, FCurve},
};
use glam::{Mat3, Mat4, Quat, Vec3, Vec4};

/// Blender constraint type code for Action.
pub const ACTION: i32 = 12;
/// Blender constraint type code for Locked Track.
pub const LOCKED_TRACK: i32 = 13;
/// Blender constraint type code for Limit Distance.
pub const LIMIT_DISTANCE: i32 = 14;
/// Blender constraint type code for Floor.
pub const FLOOR: i32 = 16;
pub const MAINTAIN_VOLUME: i32 = 24;
pub const PIVOT: i32 = 25;
pub const FOLLOW_PATH: i32 = 4;
pub const CLAMP_TO: i32 = 18;
pub const SPLINE_IK: i32 = 22;
pub const ARMATURE: i32 = 30;
pub const SHRINKWRAP: i32 = 20;
pub const FOLLOW_TRACK: i32 = 26;
pub const CAMERA_SOLVER: i32 = 27;
pub const OBJECT_SOLVER: i32 = 28;
pub const TRANSFORM_CACHE: i32 = 29;

#[derive(Debug, Clone, Copy, PartialEq)]
pub(crate) struct IkSettings {
    pub(crate) flags: i32,
    pub(crate) position_weight: f32,
    pub(crate) rotation_weight: f32,
    /// `bKinematicConstraint.type`: 0 Copy Pose, 1 Distance.
    pub(crate) kind: i32,
    /// `LIMITDIST_*` and the distance of a Distance constraint.
    pub(crate) mode: i32,
    pub(crate) distance: f32,
}

#[derive(Debug, Default, Clone, Copy)]
pub(crate) struct IkJoint {
    pub(crate) flags: i64,
    pub(crate) stiffness: [f32; 3],
    pub(crate) stretch: f32,
    pub(crate) limit_min: [f32; 3],
    pub(crate) limit_max: [f32; 3],
    /// `ikrotweight` of the rotation target (`use_ik_rotation_control`).
    pub(crate) rot_weight: f32,
}

impl IkJoint {
    pub(crate) fn read(raw: Value<'_>) -> Self {
        Self {
            flags: raw.int("ikflag"),
            stiffness: raw.floats("stiffness"),
            stretch: raw.float("ikstretch"),
            limit_min: raw.floats("limitmin"),
            limit_max: raw.floats("limitmax"),
            rot_weight: raw.float("ikrotweight"),
        }
    }

    pub(crate) fn active(self, stretch: bool) -> bool {
        // Locks, limits and the transform-only temporary locks.
        self.flags & (63 | (7 << 10)) != 0 || self.stiffness.iter().any(|&v| v != 0.)
            || stretch && self.stretch > 0.
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct SurfaceSettings {
    pub kind: i64,
    pub mode: i64,
    pub flags: i64,
    pub distance: f32,
    pub project_axis: i64,
    pub project_space: i64,
    pub project_limit: f32,
    pub track_axis: i32,
}

impl SurfaceSettings {
    pub fn read(data: Value<'_>) -> Result<Self> {
        ensure!(data.ty() == "bShrinkwrapConstraint", "invalid Shrinkwrap data");
        Ok(Self {
            kind: data.int("shrinkType"),
            mode: data.int("shrinkMode"),
            flags: data.int("flag"),
            distance: float(data, "dist")?,
            project_axis: data.int("projAxis"),
            project_space: data.int("projAxisSpace"),
            project_limit: float(data, "projLimit")?,
            track_axis: int(data, "trackAxis")?,
        })
    }
}

pub const GEOMETRY_ATTRIBUTE: i32 = 31;

/// `bGeometryAttributeConstraint`: which element of the target mesh is read and
/// how it combines with the owner.
#[derive(Debug, Clone, PartialEq)]
pub struct AttributeSettings {
    pub name: String,
    pub domain: i8,
    pub data_type: i64,
    pub sample_index: i64,
    pub mix_mode: i64,
    pub flags: i64,
    pub apply_target_transform: bool,
}

impl AttributeSettings {
    pub fn read(data: Value<'_>) -> Result<Self> {
        ensure!(data.ty() == "bGeometryAttributeConstraint", "invalid Geometry Attribute data");
        let name = data.data("attribute_name").unwrap_or_default();
        let name = std::str::from_utf8(name.split(|&b| b == 0).next().unwrap_or_default())
            .context("invalid attribute name")?;
        Ok(Self {
            name: name.to_owned(),
            domain: i8::try_from(data.int("domain")).context("invalid attribute domain")?,
            data_type: data.int("data_type"),
            sample_index: data.int("sample_index"),
            mix_mode: data.int("mix_mode"),
            flags: data.int("flags"),
            apply_target_transform: data.int("apply_target_transform") != 0,
        })
    }
}

/// Dependencies that must be sampled by the scene evaluator.
pub enum GeometryRequest<'a> {
    ObjectWorld { object: u64 },
    SceneConstraint { bone: &'a str, constraint: &'a str, owner: Mat4 },
    Surface { object: u64, settings: SurfaceSettings, owner: Mat4, world: Mat4 },
    Attribute { object: u64, settings: &'a AttributeSettings, owner: Mat4, world: Mat4 },
    VertexGroup { object: u64, name: &'a str, world: Mat4 },
}

pub type GeometryQuery<'a> = dyn Fn(GeometryRequest<'_>) -> Result<Mat4> + 'a;


pub struct CurvePath {
    pub path: ba_blend::curves::DeformPath,
    time: f32,
    duration: f32,
    clamp: bool,
    bounds: ([f32; 3], [f32; 3]),
    animation: Option<(ba_blend::rig::AnimData, Vec<Action>, crate::fmodifier::Stacks)>,
}

impl CurvePath {
    pub fn read(target: Value<'_>) -> Result<Self> {
        let file = target.file();
        let curve = target.follow("data").context("missing constraint curve")?;
        let path = ba_blend::curves::DeformPath::read_for_constraints(file, target.old())
            .context("unsupported constraint curve geometry")?;
        let mut animation = None;
        if let Some(adt) = curve.follow("adt") {
            ensure!(adt.ptr("drivers.first") == 0, "unsupported constraint curve drivers");
            let data = crate::action::anim_data(adt).context("invalid curve animation")?;
            let mut actions: Vec<Action> = Vec::new();
            let bindings = [(data.action, data.slot_handle), (data.temporary_action, data.temporary_slot)]
                .into_iter().chain(data.strips().map(|s| (s.action, s.slot_handle)));
            for (id, slot) in bindings.filter(|&(id, _)| id != 0) {
                let action = if let Some(index) = actions.iter().position(|a| a.old == id) {
                    &actions[index]
                } else {
                    let raw = file.get(id).context("missing curve action")?;
                    actions.push(ba_blend::rig::action(raw).context("invalid curve action")?);
                    actions.last().unwrap()
                };
                ensure!(action.fcurves.iter().chain(action.slot_fcurves(slot))
                    .all(|curve| curve.rna_path == "eval_time"), "unsupported animated constraint curve geometry");
            }
            let stacks = crate::fmodifier::stacks(file, &actions);
            animation = Some((data, actions, stacks));
        }
        Ok(Self {
            path,
            time: curve.float("ctime"),
            duration: curve.int("pathlen") as f32,
            clamp: curve.int("flag") & (1 << 5) != 0,
            bounds: ba_blend::curves::DeformPath::constraint_bounds(curve)
                .context("missing constraint curve bounds")?,
            animation,
        })
    }

    pub fn parent_transform(&self, frame: f32, flags: i64, track: i64, up: i64) -> Result<Mat4> {
        let mut time = self.time(frame)?;
        if self.duration != 0. { time /= self.duration; }
        if self.clamp { time = time.clamp(0.,1.); }
        self.frame_transform(time, flags & 16 != 0, flags & 4096 != 0, track, up)
    }

    fn frame_transform(&self, time: f32, follow: bool, radius: bool, track: i64, up: i64) -> Result<Mat4> {
        let (co, [w, x, y, z], radius) = self.path.sample_radius(time, radius)
            .context("cannot sample curve path")?;
        let rotation = if follow {
            let q = std::f32::consts::FRAC_1_SQRT_2;
            let track = track.clamp(0, 5) as usize;
            let [w0, x0, y0, z0] = [
                [q, 0., -q, 0.], [0.5, 0.5, 0.5, 0.5], [q, 0., 0., q],
                [q, 0., q, 0.], [0.5, -0.5, -0.5, 0.5], [0., q, q, 0.],
            ][track];
            let mut rotation = Quat::from_xyzw(x, y, z, w) * Quat::from_xyzw(x0, y0, z0, w0);
            let axis = track % 3;
            if up.clamp(0, 2) as usize != (2 - axis) >> 1 {
                let mut v = Vec3::ZERO;
                v[axis] = if axis == 1 { q } else { -q };
                rotation *= Quat::from_xyzw(v.x, v.y, v.z, q);
            }
            rotation.normalize()
        } else {
            Quat::IDENTITY
        };
        Ok(Mat4::from_scale_rotation_translation(Vec3::splat(radius), rotation, co.into()))
    }

    fn time(&self, frame: f32) -> Result<f32> {
        let Some((animation, actions, stacks)) = &self.animation else {
            return Ok(self.time);
        };
        let key = ("eval_time".to_owned(), 0);
        let base = Values::from([(key.clone(), self.time)]);
        let values = crate::action::evaluate_with(animation, actions, frame, &base, stacks)?;
        Ok(values.get(&key).copied().unwrap_or(self.time))
    }
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum CurveConstraint {
    Follow { flags: i64, offset: f32, factor: f32, track: i64, up: i64 },
    Clamp { axis: i64, cyclic: bool },
}

impl CurveConstraint {
    pub fn read(kind: i32, raw: Value<'_>) -> Result<Option<Self>> {
        Ok(Some(match kind {
            FOLLOW_PATH => {
                let data = raw.follow("data").context("missing Follow Path data")?;
                ensure!(data.ty() == "bFollowPathConstraint", "invalid Follow Path data");
                Self::Follow { flags: data.int("followflag"), offset: float(data, "offset")?,
                    factor: float(data, "offset_fac")?, track: data.int("trackflag"), up: data.int("upflag") }
            }
            CLAMP_TO => {
                let data = raw.follow("data").context("missing Clamp To data")?;
                ensure!(data.ty() == "bClampToConstraint", "invalid Clamp To data");
                Self::Clamp { axis: data.int("flag"), cyclic: data.int("flag2") & 1 != 0 }
            }
            _ => return Ok(None),
        }))
    }

    pub fn evaluate(self, curve: &CurvePath, frame: f32, owner: Mat4, target: Mat4) -> Result<Mat4> {
        match self {
            Self::Follow { flags, offset, factor, track, up } => {
                let mut time = factor;
                if flags & 2 == 0 {
                    ensure!(curve.duration > 0., "invalid Follow Path duration");
                    time = (curve.time(frame)? - offset) / curve.duration;
                    if curve.clamp && !curve.path.is_cyclic() {
                        time = time.clamp(0., 1.);
                    }
                }
                let mut out = target * curve.frame_transform(time, flags & 1 != 0, flags & 4 != 0, track, up)? * owner;
                if flags & 4 == 0 {
                    let (before, after) = (mat4_to_size(owner), mat4_to_size(out));
                    for i in 0..3 {
                        if after[i] != 0. {
                            *out.col_mut(i) *= before[i] / after[i];
                        }
                    }
                }
                Ok(out)
            }
            Self::Clamp { axis, cyclic } => {
                let (min, max) = curve.bounds;
                let size: [f32; 3] = std::array::from_fn(|i| max[i] - min[i]);
                let axis = match axis {
                    0 if size[2] > size[0] && size[2] > size[1] => 2,
                    0 if size[1] > size[0] && size[1] > size[2] => 1,
                    0 => 0,
                    1..=3 => axis as usize - 1,
                    _ => bail!("invalid Clamp To axis"),
                };
                let time = if size[axis] <= f32::EPSILON {
                    0.
                } else {
                    let t = (owner.w_axis[axis] - min[axis]) / size[axis];
                    if cyclic && !(0. ..=1.).contains(&t) { t.rem_euclid(1.) } else { t.clamp(0., 1.) }
                };
                let (co, _, _) = curve.path.sample(time).context("cannot sample Clamp To")?;
                Ok(Mat4 { w_axis: target.transform_point3(Vec3::from_array(co)).extend(1.), ..owner })
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq)]
pub struct SplineIk {
    flags: i64,
    y_scale: i64,
    xz_scale: i64,
    bulge: f32,
    bulge_min: f32,
    bulge_max: f32,
    bulge_smooth: f32,
    points: Vec<f32>,
}

impl SplineIk {
    fn read(data: Value<'_>) -> Result<Self> {
        let flags = data.int("flag");
        let count = data.int("numpoints");
        let points = if flags & 1 != 0 && count > 0 {
            let array = data.follow("points").context("missing Spline IK bindings")?;
            ensure!(count <= 256 && array.bytes().len() >= count as usize * 4, "invalid Spline IK bindings");
            array.bytes().chunks_exact(4).take(count as usize).map(|b| {
                let b = b.try_into().unwrap();
                match data.header().endian {
                    ba_blend::Endian::Little => f32::from_le_bytes(b),
                    ba_blend::Endian::Big => f32::from_be_bytes(b),
                }
            }).collect()
        } else {
            Vec::new()
        };
        Ok(Self {
            flags,
            y_scale: data.int("yScaleMode"),
            xz_scale: data.int("xzScaleMode"),
            bulge: float(data, "bulge")?,
            bulge_min: float(data, "bulge_min")?,
            bulge_max: float(data, "bulge_max")?,
            bulge_smooth: float(data, "bulge_smooth")?,
            points,
        })
    }

    pub(crate) fn evaluate(
        &self,
        chain: &[usize],
        bones: &[ba_blend::rig::Bone],
        pose: &mut [Mat4],
        path: &ba_blend::curves::DeformPath,
        world_inv: Mat4,
        target_world: Mat4,
        influence: f32,
    ) -> Result<()> {
        ensure!((0..=2).contains(&self.y_scale) && (0..=3).contains(&self.xz_scale),
            "invalid Spline IK scaling modes");
        let length: f32 = chain.iter().map(|&i| bones[i].length).sum();
        let geometry = world_inv * if self.flags & 2 == 0 { target_world } else { Mat4::IDENTITY };
        let mut start: f32 = 0.;
        let mut parent_offset = Mat4::IDENTITY;
        for (i, &bone) in chain.iter().enumerate() {
            let old = pose[bone];
            let base = parent_offset * old;
            let from = base.w_axis.truncate();
            let len = bones[bone].length;
            if start >= 1. {
                pose[bone] = base;
                continue;
            }
            let span = if self.points.len() > chain.len() {
                let tip = chain.len() - 1 - i;
                self.points[tip] - self.points[tip + 1].max(0.)
            } else if self.flags & 8 != 0 || length == 0. {
                1. / chain.len() as f32
            } else {
                len / length
            };
            let y_scale = old.y_axis.truncate().length();
            let end = if self.y_scale == 1 {
                start + span
            } else {
                let chord = if self.y_scale == 2 { y_scale * len } else { len };
                path.chord_end(start, chord).context("cannot find Spline IK chord")?
            };
            let (head, _, r0) = path.sample_radius(start, true).context("invalid Spline IK head")?;
            let (tail, _, r1) = path.sample_radius(end, true).context("invalid Spline IK tail")?;
            let head = geometry.transform_point3(Vec3::from_array(head));
            let tail = geometry.transform_point3(Vec3::from_array(tail));
            let goal = tail - head;
            let partial = if end >= 1. && end > start { (1. - start) / (end - start) } else { 1. };
            let mix = influence * partial;
            let mut out = base;
            let basis = [base.x_axis, base.y_axis, base.z_axis].map(|v| v.truncate().normalize_or_zero());
            let mut rotation = Mat4::IDENTITY;
            if len > f32::EPSILON && goal.length_squared() > f32::EPSILON * f32::EPSILON {
                let y = goal.normalize();
                let mut axis = basis[1].cross(y);
                if axis.length_squared() < f32::EPSILON * f32::EPSILON {
                    let mut order = [0, 1, 2];
                    order.sort_by(|&a, &b| y[a].abs().total_cmp(&y[b].abs()));
                    let mut other = Vec3::ZERO;
                    other[order[1]] = 1.;
                    axis = other.cross(y);
                }
                let angle = basis[1].dot(y).clamp(-1., 1.).acos() * mix;
                if let Some(axis) = axis.try_normalize() {
                    rotation = Mat4::from_axis_angle(axis, angle);
                }
                let sy = goal.length() / len;
                let original = self.xz_scale == 1 || self.xz_scale != 0 && self.flags & 128 != 0;
                let relative_y = if original && y_scale != 0. { sy / y_scale } else { sy };
                let bulge = match self.xz_scale {
                    2 if relative_y != 0. => relative_y.recip().clamp(0.0001, 100000.),
                    3 if relative_y != 0. => {
                        let mut v = relative_y.recip().powf(self.bulge);
                        let bound = if v > 1. && self.flags & 64 != 0 {
                            Some(self.bulge_max.max(1.))
                        } else if v < 1. && self.flags & 32 != 0 {
                            Some(self.bulge_min.clamp(0., 1.))
                        } else {
                            None
                        };
                        if let Some(bound) = bound {
                            let range = bound - 1.;
                            let hard = if range > 0. { v.min(bound) } else { v.max(bound) };
                            let soft = if range == 0. { 1. } else {
                                1. + range * ((v - 1.) / range).atan() / std::f32::consts::FRAC_PI_2
                            };
                            v = hard + (soft - hard) * self.bulge_smooth;
                        }
                        v.sqrt()
                    }
                    _ => 1.,
                };
                let radius = if self.flags & 16 == 0 { (r0 + r1) * 0.5 } else { 1. };
                for (axis, unit) in basis.into_iter().enumerate() {
                    let old_size = old.col(axis).truncate().length();
                    let scale = if axis == 1 { sy } else {
                        (if original { old_size } else { 1. }) * radius * bulge
                    };
                    let base_axis = rotation.transform_vector3(base.col(axis).truncate());
                    let bound_axis = rotation.transform_vector3(unit) * scale;
                    *out.col_mut(axis) = base_axis.lerp(bound_axis, mix).extend(0.);
                }
            }
            let location = if self.flags & 2 != 0 || i > 0 && influence < 1. {
                from
            } else if len <= f32::EPSILON {
                head
            } else {
                from.lerp(head, influence)
            };
            out.w_axis = location.extend(1.);
            pose[bone] = out;
            start = end;
            parent_offset = rotation * parent_offset;
            let old_tail = old.w_axis.truncate() + old.y_axis.truncate() * len;
            let new_tail = out.w_axis.truncate() + out.y_axis.truncate() * len;
            parent_offset.w_axis = (new_tail - parent_offset.transform_vector3(old_tail)).extend(1.);
        }
        Ok(())
    }
}

/// `geometry_attribute_evaluate`: `target` holds the sampled value (identity
/// when the attribute is missing); `data_type` is vector, quaternion or
/// matrix, `flags` the mixed matrix channels (bits 1..3).
pub fn geometry_attribute(data_type: i64, mix: i64, flags: i64, owner: Mat4, target: Mat4) -> Mat4 {
    let base = if mix == 0 { owner } else { Mat4::IDENTITY };
    let split = |m: Mat4| {
        let size = mat4_to_size(m);
        let size = if m.determinant() < 0. { -size } else { size };
        // A mirrored matrix keeps a proper rotation and negates all sizes.
        let rotation = Mat3::from_cols(
            (m.x_axis.truncate() / size.x).normalize_or_zero(),
            (m.y_axis.truncate() / size.y).normalize_or_zero(),
            (m.z_axis.truncate() / size.z).normalize_or_zero(),
        );
        (m.w_axis.truncate(), rotation, size)
    };
    let (mut loc, mut rot, mut size) = split(base);
    let (next_loc, next_rot, next_size) = split(target);
    let mut combined = None;
    match data_type {
        0 => loc = next_loc,
        1 => rot = next_rot,
        _ if flags & 14 == 14 => combined = Some(target),
        _ => {
            if flags & 2 != 0 { loc = next_loc; }
            if flags & 4 != 0 { rot = next_rot; }
            if flags & 8 != 0 { size = next_size; }
        }
    }
    let value = combined.unwrap_or_else(|| {
        let basis = Mat3::from_cols(rot.x_axis * size.x, rot.y_axis * size.y, rot.z_axis * size.z);
        let mut out = Mat4::from_mat3(basis);
        out.w_axis = loc.extend(1.);
        out
    });
    match mix {
        0 => value,
        3 => value * owner,
        4 => owner * value,
        1 => mul_split_channels(value, owner),
        _ => mul_split_channels(owner, value),
    }
}

/// One Armature constraint target bone, sampled at the constraint's pivot.
#[derive(Clone, Copy, Debug)]
pub struct ArmatureSample {
    /// Envelope multiplier of the target's weight.
    pub factor: f32,
    /// `(world deform, world rest, share)` for the bone, or for the two
    /// B-bone segments around the pivot.
    pub parts: [(Mat4, Mat4, f32); 2],
}

impl ArmatureSample {
    pub fn bone(factor: f32, deform: Mat4, rest: Mat4) -> Self {
        Self { factor, parts: [(deform, rest, 1.), (Mat4::IDENTITY, Mat4::IDENTITY, 0.)] }
    }
}

/// `armdef_evaluate`: blend the target deforms (linearly, or as dual
/// quaternions with scale when `CONSTRAINT_ARMATURE_QUATERNION` is set).
pub fn armature(
    flags: i64,
    pivot: Vec3,
    owner: Mat4,
    targets: impl IntoIterator<Item = (f32, Option<ArmatureSample>)>,
) -> Result<Mat4> {
    let mut total = 0.;
    let mut sum = Mat4::ZERO;
    let mut quat = DualQuat::default();
    for (weight, sample) in targets {
        ensure!(weight.is_finite(), "invalid Armature weight");
        if weight <= 0. {
            continue;
        }
        let Some(sample) = sample else { return Ok(owner) };
        let weight = weight * sample.factor;
        for (deform, rest, share) in sample.parts {
            let w = weight * share;
            if w == 0. {
                continue;
            }
            if flags & 1 == 0 {
                sum += deform * w;
            } else {
                let mut base = rest;
                super::orthogonalize_m4_stable(&mut base, 1, true);
                quat.accumulate(&DualQuat::new(base, deform), pivot, w);
            }
        }
        total += weight;
    }
    if !(total > 0.) {
        return Ok(owner);
    }
    if flags & 1 == 0 {
        return Ok((sum * total.recip()) * owner);
    }
    Ok(quat.matrix(total) * owner)
}

/// Blender's `DualQuat` with its separate scale/shear matrix.
#[derive(Clone, Copy)]
struct DualQuat {
    /// `w, x, y, z`
    real: Vec4,
    dual: Vec4,
    scale: Mat4,
    scale_weight: f32,
}

impl Default for DualQuat {
    fn default() -> Self {
        Self { real: Vec4::ZERO, dual: Vec4::ZERO, scale: Mat4::ZERO, scale_weight: 0. }
    }
}

impl DualQuat {
    /// `mat4_to_dquat`
    fn new(base: Mat4, mat: Mat4) -> Self {
        let base_rs = mat * base;
        let size = mat4_to_size(base_rs) - Vec3::ONE;
        let basis = mat3_of(mat);
        let orthonormal = (basis.transpose() * basis).abs_diff_eq(Mat3::IDENTITY, 2e-5);
        let mut scale = Mat4::ZERO;
        let mut scale_weight = 0.;
        let rotation = if !orthonormal || mat.determinant() < 0. || size.length_squared() > 1e-8 {
            let y = base_rs.y_axis.truncate().normalize_or_zero();
            let z = base_rs.x_axis.truncate().cross(y).normalize_or_zero();
            let x = y.cross(z);
            let tmp = Mat4::from_mat3(Mat3::from_cols(x, y, z));
            let [w, qx, qy, qz] = super::mat4_to_quat_blender(tmp);
            let mut base_r = Mat4::from_quat(Quat::from_xyzw(qx, qy, qz, w));
            base_r.w_axis = base_rs.w_axis;
            let base_inv = base.inverse();
            scale = base * (base_r.inverse() * base_rs) * base_inv;
            scale_weight = 1.;
            base_r * base_inv
        } else {
            mat
        };
        let [w, x, y, z] = super::mat4_to_quat_blender(rotation);
        let t = rotation.w_axis;
        Self {
            real: Vec4::new(w, x, y, z),
            dual: 0.5 * Vec4::new(
                -(t.x * x + t.y * y + t.z * z),
                t.x * w + t.y * z - t.z * y,
                -t.x * z + t.y * w + t.z * x,
                t.x * y - t.y * x + t.z * w,
            ),
            scale,
            scale_weight,
        }
    }

    /// `add_weighted_dq_dq_pivot` with the scale matrix.
    fn accumulate(&mut self, dq: &Self, pivot: Vec3, weight: f32) {
        let mut dq = *dq;
        if dq.scale_weight != 0. {
            let dst = dq.scale.transform_point3(pivot) - pivot;
            let [w, x, y, z] = dq.real.to_array();
            dq.dual += 0.5 * Vec4::new(
                -(x * dst.x + y * dst.y + z * dst.z),
                w * dst.x + y * dst.z - z * dst.y,
                w * dst.y + z * dst.x - x * dst.z,
                w * dst.z + x * dst.y - y * dst.x,
            );
            dq.scale.w_axis -= dst.extend(0.);
        }
        let signed = if dq.real.dot(self.real) < 0. { -weight } else { weight };
        self.real += dq.real * signed;
        self.dual += dq.dual * signed;
        if dq.scale_weight != 0. {
            self.scale += dq.scale * weight;
            self.scale_weight += weight;
        }
    }

    /// `normalize_dq` then `dquat_to_mat4`
    fn matrix(mut self, total: f32) -> Mat4 {
        let inv = total.recip();
        self.real *= inv;
        self.dual *= inv;
        let len = self.real.length();
        let len = if len != 0. { len.recip() } else { 0. };
        let [w, x, y, z] = (self.real * len).to_array();
        let mut out = Mat4::from_quat(Quat::from_xyzw(x, y, z, w));
        let [qw, qx, qy, qz] = [w, x, y, z];
        let [t0, t1, t2, t3] = self.dual.to_array();
        out.w_axis = Vec4::new(
            2. * (-t0 * qx + t1 * qw - t2 * qz + t3 * qy) * len,
            2. * (-t0 * qy + t1 * qz + t2 * qw - t3 * qx) * len,
            2. * (-t0 * qz - t1 * qy + t2 * qx + t3 * qw) * len,
            1.,
        );
        if self.scale_weight != 0. {
            let extra = total - self.scale_weight;
            let mut scale = self.scale;
            if extra != 0. {
                scale.x_axis.x += extra;
                scale.y_axis.y += extra;
                scale.z_axis.z += extra;
                scale.w_axis.w += extra;
            }
            out *= scale * inv;
        }
        out
    }
}

const ACTCON_BONE_USE_OBJECT_ACTION: i32 = 1 << 0;
const ACTCON_USE_EVAL_TIME: i32 = 1 << 1;
const ACTCON_MIX_AFTER_FULL: i32 = 0;
const ACTCON_MIX_AFTER: i32 = 1;
const ACTCON_MIX_BEFORE: i32 = 2;
const ACTCON_MIX_BEFORE_FULL: i32 = 3;
const ACTCON_MIX_AFTER_SPLIT: i32 = 4;
const ACTCON_MIX_BEFORE_SPLIT: i32 = 5;
const ACTCON_MIX_REPLACE: i32 = 6;

const MINMAX_USEROT: i32 = 1 << 2;

const LIMITDIST_USESOFT: i32 = 1 << 0;
const LIMITDIST_INSIDE: i32 = 0;
const LIMITDIST_OUTSIDE: i32 = 1;

const FCURVE_MUTED: i32 = 1 << 4;
const FCURVE_DISABLED: i32 = 1 << 10;
const AGRP_MUTED: i64 = 1 << 4;
const FCURVE_MOD_OFF: i64 = 1 << 6;

/// `bActionConstraint`, with the action as an index into the decoded list.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ActionData {
    /// Target channel: 0..=2 rotation, 10..=12 scale, 20..=22 location.
    pub channel: i32,
    pub start: i32,
    pub end: i32,
    pub min: f32,
    pub max: f32,
    pub flag: i32,
    pub mix_mode: i32,
    pub eval_time: f32,
    pub action: Option<usize>,
    pub slot: i32,
    /// The owner's channel group is muted or holds no curve, so the
    /// action leaves the channel at rest.
    pub muted: bool,
}

/// Type-specific constraint fields.
#[derive(Debug, Clone, PartialEq)]
pub enum Data {
    Kinematic { flags: i32, position_weight: f32, rotation_weight: f32, kind: i32, mode: i32, distance: f32 },
    Action(ActionData),
    Curve(CurveConstraint),
    Spline(SplineIk),
    Surface { target: u64, settings: SurfaceSettings },
    Attribute { target: u64, settings: AttributeSettings },
    LockedTrack {
        track: i32,
        lock: i32,
    },
    LimitDistance {
        distance: f32,
        soft: f32,
        flag: i32,
        mode: i32,
    },
    Floor {
        axis: i32,
        offset: f32,
        flag: i32,
    },
    MaintainVolume { axis: i32, mode: i32, volume: f32 },
    Pivot { axis: i32, offset: Vec3, absolute: bool },
}

/// One decoded constraint in pose-channel order.
#[derive(Debug, Clone, PartialEq)]
pub struct Decoded {
    /// Serialized target Object address from the data block's `tar`.
    pub target: u64,
    /// Target bone or vertex group name.
    pub subtarget: String,
    pub data: Data,
}

/// The pose channel an Action constraint evaluates its action for.
pub struct Owner<'a> {
    pub name: &'a str,
    pub rotation_mode: i32,
    /// `BONE_CONNECTED`: the action cannot move the bone.
    pub connected: bool,
}

fn float(data: Value<'_>, name: &str) -> Result<f32> {
    ensure!(
        data.field(name).is_some(),
        "missing constraint field {name}"
    );
    let value = data.float(name);
    ensure!(value.is_finite(), "non-finite constraint field {name}");
    Ok(value)
}

fn int(data: Value<'_>, name: &str) -> Result<i32> {
    ensure!(
        data.field(name).is_some(),
        "missing constraint field {name}"
    );
    i32::try_from(data.int(name)).with_context(|| format!("invalid constraint field {name}"))
}

/// Decode the constraints of a pose that this module evaluates, aligned with
/// `pose.channels` and each channel's constraint list. `action` maps the raw
/// `bActionConstraint.act` value to the action datablock it stands for.
/// Actions are appended to `actions` once each.
pub fn decode_pose<'a>(
    owner: Value<'a>,
    pose: &Pose,
    action: impl Fn(Value<'a>) -> Result<Value<'a>>,
    actions: &mut Vec<Action>,
) -> Result<Vec<Vec<Option<Decoded>>>> {
    let wanted = |c: &Constraint| {
        matches!(c.kind, ba_blend::pose::IK | ACTION | LOCKED_TRACK | LIMIT_DISTANCE | FLOOR | MAINTAIN_VOLUME
            | PIVOT | FOLLOW_PATH | CLAMP_TO | SPLINE_IK | SHRINKWRAP | GEOMETRY_ATTRIBUTE)
            && c.flags & ((1 << 2) | (1 << 9)) == 0
    };
    if !pose
        .channels
        .iter()
        .any(|channel| channel.constraints.iter().any(wanted))
    {
        return Ok(Vec::new());
    }
    let pose_raw = owner
        .follow("pose")
        .context("missing pose block for constraint decoding")?;
    ensure!(pose_raw.ty() == "bPose", "not a pose block");
    let raw_channels: Vec<_> = pose_raw.list("chanbase").collect();
    ensure!(
        raw_channels.len() == pose.channels.len(),
        "pose channel list mismatch"
    );
    let mut sources = Vec::new();
    let mut out = Vec::with_capacity(pose.channels.len());
    for (raw_channel, channel) in raw_channels.into_iter().zip(&pose.channels) {
        ensure!(
            raw_channel.string("name") == channel.name,
            "pose channel order mismatch"
        );
        let raw_constraints: Vec<_> = raw_channel.list("constraints").collect();
        ensure!(
            raw_constraints.len() == channel.constraints.len(),
            "constraint list mismatch for {}",
            channel.name
        );
        let mut row = Vec::with_capacity(channel.constraints.len());
        for (raw, c) in raw_constraints.into_iter().zip(&channel.constraints) {
            if !wanted(c) {
                row.push(None);
                continue;
            }
            row.push(decode(raw, c.kind, &channel.name, &action, actions, &mut sources)?);
        }
        out.push(row);
    }
    // The first `actions` entries belong to earlier callers.
    debug_assert!(actions.len() >= sources.len());
    Ok(out)
}

/// Decode a constraint for either owner type; an empty owner name selects object channels.
pub fn decode_object<'a>(raw: Value<'a>, kind: i32, actions: &mut Vec<Action>) -> Result<Option<Decoded>> {
    if matches!(kind, ba_blend::pose::IK | FOLLOW_PATH | CLAMP_TO | SPLINE_IK | SHRINKWRAP | GEOMETRY_ATTRIBUTE) {
        return Ok(None);
    }
    decode(raw, kind, "", &Ok, actions, &mut Vec::new())
}

fn decode<'a>(
    raw: Value<'a>,
    kind: i32,
    name: &str,
    resolve: &impl Fn(Value<'a>) -> Result<Value<'a>>,
    actions: &mut Vec<Action>,
    sources: &mut Vec<((usize, u64), usize)>,
) -> Result<Option<Decoded>> {
    if let Some(curve) = CurveConstraint::read(kind, raw)? {
        return Ok(Some(Decoded {
            target: raw.follow("data").context("missing constraint curve")?.ptr("tar"),
            subtarget: String::new(),
            data: Data::Curve(curve),
        }));
    }
    let expected = match kind {
        ba_blend::pose::IK => "bKinematicConstraint",
        ACTION => "bActionConstraint",
        LOCKED_TRACK => "bLockTrackConstraint",
        LIMIT_DISTANCE => "bDistLimitConstraint",
        FLOOR => "bMinMaxConstraint",
        MAINTAIN_VOLUME => "bSameVolumeConstraint",
        PIVOT => "bPivotConstraint",
        SPLINE_IK => "bSplineIKConstraint",
        SHRINKWRAP => "bShrinkwrapConstraint",
        GEOMETRY_ATTRIBUTE => "bGeometryAttributeConstraint",
        _ => return Ok(None),
    };
    let data = raw.follow("data").context("missing constraint data")?;
    ensure!(data.ty() == expected, "wrong constraint data type");
    let decoded = match kind {
        // The legacy solver ignores the axis locks and the Distance type.
        ba_blend::pose::IK => Data::Kinematic {
            flags: int(data, "flag")?,
            position_weight: float(data, "weight")?,
            rotation_weight: float(data, "orientweight")?,
            kind: int(data, "type")?,
            mode: int(data, "mode")?,
            distance: float(data, "dist")?,
        },
        ACTION => {
            let slot = int(data, "action_slot_handle").unwrap_or(0);
            let flag = int(data, "flag")?;
            let mut muted = false;
            let index = if data.ptr("act") == 0 {
                None
            } else {
                let source = resolve(data.follow("act").context("missing constraint action")?)?;
                let key = (std::ptr::from_ref(source.file()) as usize, source.old());
                let index = if let Some(&(_, index)) = sources.iter().find(|(id, _)| *id == key) {
                    index
                } else {
                    let decoded = ba_blend::rig::action(source).context("expected constraint action")?;
                    ensure!(decoded.all_fcurves().all(|curve| unmodified(source, curve)),
                            "unsupported Action constraint F-Modifier");
                    let index = actions.len();
                    actions.push(decoded);
                    sources.push((key, index));
                    index
                };
                if !name.is_empty() && flag & ACTCON_BONE_USE_OBJECT_ACTION == 0 {
                    muted = group_muted(source, &actions[index], slot, name)?;
                }
                Some(index)
            };
            Data::Action(ActionData {
                channel: int(data, "type")?,
                start: int(data, "start")?,
                end: int(data, "end")?,
                min: float(data, "min")?,
                max: float(data, "max")?,
                flag,
                mix_mode: int(data, "mix_mode").unwrap_or(0),
                eval_time: float(data, "eval_time").unwrap_or(0.0),
                action: index,
                slot,
                muted,
            })
        }
        LOCKED_TRACK => Data::LockedTrack { track: int(data, "trackflag")?, lock: int(data, "lockflag")? },
        LIMIT_DISTANCE => Data::LimitDistance {
            distance: float(data, "dist")?,
            soft: float(data, "soft")?,
            flag: int(data, "flag")?,
            mode: int(data, "mode")?,
        },
        FLOOR => Data::Floor { axis: int(data, "minmaxflag")?, offset: float(data, "offset")?, flag: int(data, "flag")? },
        MAINTAIN_VOLUME => Data::MaintainVolume {
            axis: int(data, if data.field("free_axis").is_some() { "free_axis" } else { "flag" })?,
            mode: int(data, "mode")?,
            volume: float(data, "volume")?,
        },
        PIVOT => Data::Pivot {
            axis: int(data, "rotAxis")?,
            offset: Vec3::from_array(data.floats("offset")),
            absolute: int(data, "flag")? & 1 != 0,
        },
        SPLINE_IK => Data::Spline(SplineIk::read(data)?),
        SHRINKWRAP => Data::Surface { target: data.ptr("target"), settings: SurfaceSettings::read(data)? },
        GEOMETRY_ATTRIBUTE => Data::Attribute { target: data.ptr("target"), settings: AttributeSettings::read(data)? },
        _ => unreachable!(),
    };
    Ok(Some(Decoded {
        target: if matches!(kind, SHRINKWRAP | GEOMETRY_ATTRIBUTE) { data.ptr("target") } else { data.ptr("tar") },
        subtarget: data.string("subtarget").to_owned(),
        data: decoded,
    }))
}

/// Whether Blender evaluates `curve` of the action `source` from its keys
/// alone: it has no F-Modifier, or the curve switches its modifiers off.
fn unmodified(source: Value<'_>, curve: &FCurve) -> bool {
    source
        .file()
        .get(curve.old)
        .filter(|raw| {
            raw.ty() == "FCurve" && raw.int("array_index") == i64::from(curve.array_index)
        })
        .is_some_and(|raw| {
            raw.int("flag") & FCURVE_MOD_OFF != 0 || raw.list("modifiers").next().is_none()
        })
}

/// Whether `what_does_obaction` evaluates nothing for the channel group
/// `group`: the group is muted or empty. Without such a group the action
/// runs through the whole animation system; that is only the plain curve
/// list of [`curves`] for one unbounded strip without muted or disabled
/// channels, and anything else is declined.
fn group_muted(source: Value<'_>, action: &Action, slot: i32, group: &str) -> Result<bool> {
    let muted = |raw: Value<'_>| raw.int("flag") & AGRP_MUTED != 0;
    let enabled = |curves: &[FCurve]| curves.iter().all(|c| c.flag & FCURVE_DISABLED == 0);
    if action.layers.is_empty() {
        return Ok(false);
    }
    let [layer] = action.layers.as_slice() else {
        bail!("unsupported layered constraint action");
    };
    let [strip] = layer.strips.as_slice() else {
        bail!("unsupported layered constraint action");
    };
    ensure!(
        strip.strip_type == 0,
        "unsupported layered constraint action"
    );
    let Some(bag) = strip
        .channelbags
        .iter()
        .find(|bag| bag.slot_handle == slot)
        .filter(|_| slot != 0)
    else {
        return Ok(false);
    };
    let raw = |old: u64| {
        source
            .file()
            .get(old)
            .filter(|raw| raw.ty() == "bActionGroup")
            .context("missing channel group of a constraint action")
    };
    let mut named = bag.groups.iter().filter(|g| g.name == group);
    match (named.next(), named.next()) {
        (Some(g), None) => Ok(muted(raw(g.old)?) || g.fcurve_range_length <= 0),
        (None, _) => {
            ensure!(
                strip.frame_start == f32::NEG_INFINITY
                    && strip.frame_end == f32::INFINITY
                    && strip.frame_offset == 0.0
                    && layer.influence == 1.0,
                "unsupported layered constraint action"
            );
            for g in &bag.groups {
                ensure!(
                    !muted(raw(g.old)?),
                    "unsupported muted channels in a constraint action"
                );
            }
            ensure!(
                enabled(&bag.fcurves),
                "unsupported muted channels in a constraint action"
            );
            Ok(false)
        }
        _ => bail!("ambiguous channel group in a constraint action"),
    }
}

/// F-Curves `what_does_obaction` evaluates for a pose channel: its channel
/// group in the slot's channel bag, or every curve of the slot without one.
fn curves<'a>(action: &'a Action, slot: i32, group: &str) -> Vec<&'a FCurve> {
    if slot == 0 {
        return Vec::new();
    }
    let bag = action
        .layers
        .iter()
        .flat_map(|layer| &layer.strips)
        .filter(|strip| strip.strip_type == 0)
        .find_map(|strip| strip.channelbags.iter().find(|bag| bag.slot_handle == slot));
    let Some(bag) = bag else {
        return Vec::new();
    };
    match bag.groups.iter().find(|g| g.name == group) {
        Some(g) => {
            let start = usize::try_from(g.fcurve_range_start).unwrap_or(usize::MAX);
            let length = usize::try_from(g.fcurve_range_length).unwrap_or(0);
            bag.fcurves.iter().skip(start).take(length).collect()
        }
        None => bag.fcurves.iter().collect(),
    }
}

/// The owner's channel matrix after evaluating `action` at `time` on a pose
/// that holds nothing but a fresh channel of the same name.
pub fn action_matrix(action: &Action, slot: i32, owner: &Owner<'_>, time: f32) -> Result<Mat4> {
    channel_matrix(&curves(action, slot, owner.name), owner, time)
}

fn channel_matrix(curves: &[&FCurve], owner: &Owner<'_>, time: f32) -> Result<Mat4> {
    let mut values = Values::new();
    for curve in curves {
        if curve.flag & FCURVE_MUTED != 0 || curve.keyframes.is_empty() {
            continue;
        }
        let property = if owner.name.is_empty() {
            let property = curve.rna_path.as_str();
            if !matches!(property.strip_prefix("delta_").unwrap_or(property),
                "location" | "rotation_euler" | "rotation_quaternion" | "rotation_axis_angle" | "scale") {
                continue;
            }
            property
        } else {
            let Ok(Some((name, rest))) = binding::parse_named(&curve.rna_path, "pose.bones") else {
                continue;
            };
            if name != owner.name {
                continue;
            }
            let Some(property) = rest.strip_prefix('.') else {
                continue;
            };
            property
        };
        values.insert(
            (property.to_owned(), curve.array_index),
            crate::fcurve::evaluate(curve, time)?,
        );
    }
    let mut channel = Transform {
        rotation_mode: owner.rotation_mode,
        axis: Vec3::Y,
        ..Transform::default()
    };
    let mut delta = channel;
    for ((property, index), &value) in &values {
        if let Some(property) = property.strip_prefix("delta_") {
            binding::apply_transform(&mut delta, property, *index, value)?;
        } else {
            binding::apply_transform(&mut channel, property, *index, value)?;
        }
    }
    let mut matrix = if owner.name.is_empty() {
        crate::rig::object_matrix(channel, delta)?
    } else {
        channel.matrix()?
    };
    if owner.connected {
        matrix.w_axis = Vec4::W;
    }
    Ok(matrix)
}

impl ActionData {
    /// Action time selected by the target transform (`actcon_get_tarmat`).
    pub fn time(&self, target: Option<Mat4>) -> f32 {
        let mut s = if self.flag & ACTCON_USE_EVAL_TIME != 0 {
            self.eval_time
        } else {
            let target = target.unwrap_or(Mat4::IDENTITY);
            let (vector, axis) = if self.channel < 10 {
                let euler = mat4_to_eul_ordered(target, 1);
                let degrees = 180.0 / std::f32::consts::PI;
                (
                    Vec3::new(euler[0] * degrees, euler[1] * degrees, euler[2] * degrees),
                    self.channel,
                )
            } else if self.channel < 20 {
                (mat4_to_size(target), self.channel - 10)
            } else {
                (target.w_axis.truncate(), self.channel - 20)
            };
            let range = self.max - self.min;
            if range == 0.0 || !(0..=2).contains(&axis) {
                0.0
            } else {
                (vector[axis as usize] - self.min) / range
            }
        };
        s = s.clamp(0.0, 1.0);
        s * (self.end.wrapping_sub(self.start)) as f32 + self.start as f32
    }

    fn evaluate(
        &self,
        actions: &[Action],
        bone: &Owner<'_>,
        owner: Mat4,
        target: Option<Mat4>,
    ) -> Result<Mat4> {
        let timed = self.flag & ACTCON_USE_EVAL_TIME != 0;
        if target.is_none() && !timed {
            return Ok(owner);
        }
        let matrix = match self.action {
            None => Mat4::IDENTITY,
            Some(index) => {
                let action = actions.get(index).context("missing constraint action")?;
                if self.muted {
                    channel_matrix(&[], bone, 0.0)?
                } else if self.flag & ACTCON_BONE_USE_OBJECT_ACTION != 0 {
                    action_matrix(action, self.slot, &Owner { name: "", rotation_mode: bone.rotation_mode, connected: false }, self.time(target))?
                } else {
                    action_matrix(action, self.slot, bone, self.time(target))?
                }
            }
        };
        Ok(match self.mix_mode {
            ACTCON_MIX_REPLACE => matrix,
            ACTCON_MIX_BEFORE_FULL => matrix * owner,
            ACTCON_MIX_AFTER_FULL => owner * matrix,
            ACTCON_MIX_BEFORE => mul_aligned_scale(matrix, owner),
            ACTCON_MIX_AFTER => mul_aligned_scale(owner, matrix),
            ACTCON_MIX_BEFORE_SPLIT => mul_split_channels(matrix, owner),
            ACTCON_MIX_AFTER_SPLIT => mul_split_channels(owner, matrix),
            other => bail!("invalid Action constraint mix mode {other}"),
        })
    }
}

fn normalized(v: Vec3) -> Vec3 {
    let d = v.dot(v);
    if d > 1.0e-35 {
        v / d.sqrt()
    } else {
        Vec3::ZERO
    }
}

fn locked_track(track: i32, lock: i32, owner: Mat4, target: Mat4) -> Mat4 {
    let vector = target.w_axis.truncate() - owner.w_axis.truncate();
    let axes = [
        owner.x_axis.truncate(),
        owner.y_axis.truncate(),
        owner.z_axis.truncate(),
    ];
    let mut total = [Vec3::X, Vec3::Y, Vec3::Z];
    if (0..3).contains(&lock) && (0..6).contains(&track) && track % 3 != lock {
        let lock = lock as usize;
        let tracked = (track % 3) as usize;
        let fixed = axes[lock];
        // project_v3_v3v3
        let projected = fixed * (vector.dot(fixed) / fixed.dot(fixed));
        total[tracked] = normalized(vector - projected);
        if track >= 3 {
            total[tracked] = -total[tracked];
        }
        total[lock] = normalized(fixed);
        let third = 3 - lock - tracked;
        total[third] = total[(third + 1) % 3].cross(total[(third + 2) % 3]);
    }
    // Keep the owner's heading: totmat * inverse(normalized owner).
    let basis = Mat3::from_cols(
        normalized(axes[0]),
        normalized(axes[1]),
        normalized(axes[2]),
    );
    let mut rotation = Mat3::from_cols(total[0], total[1], total[2]) * invert_m3(basis);
    if rotation.determinant() == 0.0 {
        rotation = Mat3::IDENTITY;
    }
    let rotated = rotation * mat3_of(owner);
    Mat4::from_cols(
        rotated.x_axis.extend(owner.x_axis.w),
        rotated.y_axis.extend(owner.y_axis.w),
        rotated.z_axis.extend(owner.z_axis.w),
        owner.w_axis,
    )
}

/// `invert_m3_m3`: adjoint scaled by the reciprocal determinant, or the bare
/// adjoint of a singular matrix.
fn invert_m3(m: Mat3) -> Mat3 {
    let [[m00, m01, m02], [m10, m11, m12], [m20, m21, m22]] = m.to_cols_array_2d();
    let adjoint = [
        m11 * m22 - m12 * m21,
        -m01 * m22 + m02 * m21,
        m01 * m12 - m02 * m11,
        -m10 * m22 + m12 * m20,
        m00 * m22 - m02 * m20,
        -m00 * m12 + m02 * m10,
        m10 * m21 - m11 * m20,
        -m00 * m21 + m01 * m20,
        m00 * m11 - m01 * m10,
    ];
    let det = m00 * (m11 * m22 - m12 * m21) - m10 * (m01 * m22 - m02 * m21)
        + m20 * (m01 * m12 - m02 * m11);
    if det == 0.0 {
        return Mat3::from_cols_array(&adjoint);
    }
    let det = 1.0 / det;
    Mat3::from_cols_array(&adjoint.map(|x| x * det))
}

fn limit_distance(
    distance: f32,
    soft: f32,
    flag: i32,
    mode: i32,
    owner: Mat4,
    target: Mat4,
) -> Mat4 {
    let own = owner.w_axis.truncate();
    let tar = target.w_axis.truncate();
    let delta = own - tar;
    let dist = delta.dot(delta).sqrt();
    // A zero radius is first set to the current distance.
    let radius = if distance == 0.0 { dist } else { distance };
    let mut factor = 1.0f32;
    let mut clamp = false;
    if mode == LIMITDIST_OUTSIDE {
        if dist <= radius {
            clamp = true;
            if dist != 0.0 {
                factor = radius / dist;
            }
        }
    } else if mode == LIMITDIST_INSIDE {
        if dist >= radius {
            clamp = true;
            if dist != 0.0 {
                factor = radius / dist;
            }
        } else if flag & LIMITDIST_USESOFT != 0 && dist >= radius - soft {
            factor = soft * (1.0 - (-(dist - radius) / soft).exp()) + radius;
            if dist != 0.0 {
                factor /= dist;
            }
            clamp = true;
        }
    } else if (dist - radius).abs() >= f32::EPSILON {
        clamp = true;
        if dist != 0.0 {
            factor = radius / dist;
        }
    }
    if !clamp {
        return owner;
    }
    // interp_v3_v3v3(target, owner, factor)
    let location = tar * (1.0 - factor) + own * factor;
    Mat4 {
        w_axis: location.extend(owner.w_axis.w),
        ..owner
    }
}

fn floor(axis: i32, offset: f32, flag: i32, owner: Mat4, target: Mat4) -> Result<Mat4> {
    if !(0..6).contains(&axis) {
        return Ok(owner);
    }
    let rotated = flag & MINMAX_USEROT != 0;
    let (mut obmat, tarmat) = if rotated {
        ensure!(
            target.determinant().abs() > 1e-20,
            "singular Floor constraint target"
        );
        (target.inverse() * owner, Mat4::IDENTITY)
    } else {
        (owner, target)
    };
    let index = (axis % 3) as usize;
    let (value1, value2) = if axis < 3 {
        (tarmat.w_axis[index], obmat.w_axis[index] - offset)
    } else {
        (obmat.w_axis[index] - offset, tarmat.w_axis[index])
    };
    if value1 <= value2 {
        return Ok(owner);
    }
    obmat.w_axis[index] = tarmat.w_axis[index] + offset;
    Ok(if rotated {
        target * obmat
    } else {
        Mat4 {
            w_axis: obmat.w_axis,
            ..owner
        }
    })
}

#[cfg(test)]
mod parity_tests {
    use super::*;

    #[test]
    fn parity_animation_maintain_volume_uses_column_lengths() -> Result<()> {
        let owner = Owner { name: "", rotation_mode: 1, connected: false };
        let base = Mat4::from_scale_rotation_translation(Vec3::new(2., 3., 4.),
            Quat::from_rotation_z(0.37), Vec3::new(1., 2., 3.));
        let data = Data::MaintainVolume { axis: 1, mode: 0, volume: 1. };
        let got = data.evaluate(&[], &owner, base, None)?;
        let expected = Vec3::new(0.408_248_3, 3., 0.816_496_6);
        assert!(mat4_to_size(got).abs_diff_eq(expected, 2e-6));
        assert_eq!(got.w_axis, base.w_axis);
        Ok(())
    }

    #[test]
    fn parity_animation_pivot_keeps_owner_rotation_and_rotates_location() -> Result<()> {
        let owner = Owner { name: "", rotation_mode: 1, connected: false };
        let base = Mat4::from_rotation_z(std::f32::consts::FRAC_PI_2);
        let data = Data::Pivot { axis: -1, offset: Vec3::X, absolute: false };
        let target = Mat4::from_translation(Vec3::X);
        let got = data.evaluate(&[], &owner, base, Some(target))?;
        assert!(got.w_axis.truncate().abs_diff_eq(Vec3::new(2., -2., 0.), 2e-6));
        assert_eq!(got.x_axis, base.x_axis);
        Ok(())
    }

    #[test]
    fn parity_animation_normalizes_armature_target_weights() -> Result<()> {
        let owner = Mat4::from_translation(Vec3::new(1., 2., 3.));
        let a = Mat4::from_translation(Vec3::X * 4.);
        let b = Mat4::from_translation(Vec3::Z * 8.);
        let sample = |m| Some(ArmatureSample::bone(1., m, Mat4::IDENTITY));
        let targets = [(0.5, sample(a)), (1.5, sample(b))];
        let out = Mat4::from_translation(Vec3::new(2., 2., 9.));
        assert!(armature(0, Vec3::ZERO, owner, targets)?.abs_diff_eq(out, 1e-6));
        assert!(armature(1, Vec3::ZERO, owner, targets)?.abs_diff_eq(out, 1e-6));
        Ok(())
    }
}

impl Data {
    /// Evaluate on `owner` and `target`, both already in the constraint's
    /// owner and target space. Without a target the owner is returned.
    pub fn evaluate(
        &self,
        actions: &[Action],
        bone: &Owner<'_>,
        owner: Mat4,
        target: Option<Mat4>,
    ) -> Result<Mat4> {
        if let Some(target) = target {
            ensure!(target.is_finite(), "non-finite constraint target");
        }
        let result = match (self, target) {
            (Self::Action(data), _) => data.evaluate(actions, bone, owner, target)?,
            (Self::Kinematic { .. } | Self::Curve(_) | Self::Spline(_) | Self::Surface { .. }
                | Self::Attribute { .. }, _) => {
                bail!("constraint requires evaluated geometry")
            }
            (&Self::MaintainVolume { axis, mode, volume }, _) => {
                ensure!((0..3).contains(&axis) && volume >= 0., "invalid Maintain Volume settings");
                let scale = mat4_to_size(owner);
                let axis = axis as usize;
                let total = match mode {
                    0 => scale.x * scale.y * scale.z,
                    1 => scale[axis] * scale[axis] * scale[axis],
                    2 => scale[axis],
                    _ => bail!("invalid Maintain Volume mode {mode}"),
                };
                let mut out = owner;
                if total != 0. {
                    let factor = (volume / total).sqrt();
                    for i in (0..3).filter(|&i| i != axis) {
                        *out.col_mut(i) *= factor;
                    }
                }
                out
            }
            (&Self::Pivot { axis, offset, absolute }, target) => {
                ensure!((-1..6).contains(&axis) && offset.is_finite(), "invalid Pivot settings");
                let order = bone.rotation_mode.clamp(1, 6);
                let euler = mat4_to_eul_ordered(owner, order);
                if axis >= 0 && euler[axis as usize % 3] * if axis < 3 { 1. } else { -1. } > 0. {
                    return Ok(owner);
                }
                let origin = owner.w_axis.truncate();
                let rotation = Mat3::from_cols(
                    normalized(owner.x_axis.truncate()),
                    normalized(owner.y_axis.truncate()),
                    normalized(owner.z_axis.truncate()),
                );
                let pivot = target.map_or(if absolute { Vec3::ZERO } else { origin }, |m| m.w_axis.truncate()) + offset;
                Mat4 { w_axis: (pivot + rotation * (origin - pivot)).extend(owner.w_axis.w), ..owner }
            }
            (_, None) => owner,
            (&Self::LockedTrack { track, lock }, Some(target)) => {
                locked_track(track, lock, owner, target)
            }
            (
                &Self::LimitDistance {
                    distance,
                    soft,
                    flag,
                    mode,
                },
                Some(target),
            ) => limit_distance(distance, soft, flag, mode, owner, target),
            (&Self::Floor { axis, offset, flag }, Some(target)) => {
                floor(axis, offset, flag, owner, target)?
            }
        };
        ensure!(
            result.is_finite(),
            "constraint produced a non-finite transform"
        );
        Ok(result)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn limit_distance_modes_match_blender() {
        let target = Mat4::from_translation(Vec3::new(2., 3., 4.));
        let owner = Mat4::from_translation(Vec3::new(5., 3., 4.));
        let at = |distance, mode| {
            limit_distance(distance, 0., 0, mode, owner, target)
                .w_axis
                .truncate()
        };
        assert!(at(1., LIMITDIST_INSIDE).distance(Vec3::new(3., 3., 4.)) < 1e-5);
        assert!(at(5., LIMITDIST_OUTSIDE).distance(Vec3::new(7., 3., 4.)) < 1e-5);
        assert_eq!(at(5., LIMITDIST_INSIDE), Vec3::new(5., 3., 4.));
    }
}
