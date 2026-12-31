//! B-Bone spline evaluation and rest-space mapping.
//! Expand a group weight into adjacent spline rings at bind time. The GPU
//! consumes ordinary palette indices, without another vertex pass.
mod apimesh;
mod handles;
use crate::rig::matrix::{invert_m4_m4, mul_m4_m4m4};
use anyhow::{Context, Result, ensure};
use ba_blend::rig::Armature;
use glam::{Mat4, Vec3};

const CONNECTED: i32 = 1 << 4;

#[derive(Default)]
struct Palette {
    bones: Vec<Mat4>,
    values: Option<crate::action::Values>,
    matrices: Vec<Mat4>,
}

pub(super) struct Segments {
    ranges: Vec<(usize, usize)>,
    settings: Vec<apimesh::Settings>,
    mapping: std::collections::HashMap<usize, handles::Mapping>,
    rest: Vec<Mat4>,
    inverse: Vec<Mat4>,
    cached: std::sync::Mutex<Palette>,
}

/// One segmented bone's slice of the deform palette and its rest-space
/// segment lookup, for consumers that blend segments themselves.
pub struct BBone {
    /// First ring in the palette; `segments + 1` rings follow.
    pub start: usize,
    pub segments: usize,
    inverse: Mat4,
    length: f32,
    mapping: Option<handles::Mapping>,
}

impl BBone {
    /// The lower segment ring around the armature-space point and the blend
    /// towards the next one.
    pub fn index(&self, co: Vec3) -> (usize, f32) {
        let n = self.segments;
        let position = if let Some(mapping) = &self.mapping {
            mapping.index(co)
        } else {
            let y = self.inverse.transform_point3(co).y;
            (y / self.length).clamp(0., 1.) * n as f32
        };
        let lower = (position as usize).min(n - 1);
        (lower, position - lower as f32)
    }
}

fn endpoint(first: Vec3, second: Vec3) -> Vec3 {
    let d = second.length_squared();
    let mut axis = first;
    if d > 0. {
        let ratio = first.length_squared() / d;
        if ratio < 0.01 {
            axis += second * (0.1 - ratio.sqrt());
        }
    }
    axis.try_normalize().unwrap_or(Vec3::Y)
}

impl Segments {
    pub fn new(
        arm: &Armature,
        data: ba_blend::Value<'_>,
        owner: ba_blend::Value<'_>,
    ) -> Result<Self> {
        let mut mapping = std::collections::HashMap::new();
        let settings = if arm.bones.iter().any(|b| b.segments > 1) {
            let channels: std::collections::HashMap<_, _> = owner.follow("pose").into_iter()
                .flat_map(|pose| pose.list("chanbase")).map(|ch| (ch.string("name"), ch)).collect();
            arm.bones.iter().enumerate().map(|(i, b)| {
                let bone = data.get(b.old).filter(|v| v.ty() == "Bone").context("missing B-Bone data")?;
                Ok(apimesh::Settings::read(arm, i, bone, channels.get(b.name.as_str()).copied()))
            }).collect::<Result<Vec<_>>>()?
        } else { Vec::new() };
        let mut rest: Vec<_> = arm
            .bones
            .iter()
            .map(|b| Mat4::from_cols_array_2d(&b.rest))
            .collect();
        let mut ranges = Vec::new();
        for (i, b) in arm.bones.iter().enumerate() {
            if b.segments > 1 {
                let n = (b.segments as usize).min(32);
                ranges.push((rest.len(), n));
                let bone = data
                    .get(b.old)
                    .filter(|v| v.ty() == "Bone")
                    .context("missing B-Bone data")?;
                let rings = apimesh::parameters(&settings, arm, &rest, i, None)?.joints(n);
                let matrix = rest[i];
                let rings = rings.into_iter().map(|ring| matrix * ring);
                let start = rest.len();
                rest.extend(rings);
                if bone.int("bbone_mapping_mode") == 1 {
                    mapping.insert(i, handles::Mapping::new(&rest[start..])?);
                }
            } else {
                ranges.push((i, 0))
            }
        }
        // A bone's deform matrix is Blender's pose_mat * inverse(arm_mat).
        let bones = arm.bones.len();
        let inverse = rest
            .iter()
            .enumerate()
            .map(|(i, m)| {
                (i < bones)
                    .then(|| invert_m4_m4(*m))
                    .flatten()
                    .unwrap_or_else(|| m.inverse())
            })
            .collect();
        Ok(Self {
            ranges,
            settings,
            mapping,
            rest,
            inverse,
            cached: std::sync::Mutex::default(),
        })
    }

    pub fn enabled(&self) -> bool {
        self.rest.len() != self.ranges.len()
    }
    pub fn rest(&self) -> &[Mat4] {
        &self.rest
    }
    pub fn index(&self, arm: &Armature, i: usize, co: Vec3) -> Result<(usize, f32)> {
        let (_, n) = self.ranges[i];
        ensure!(n > 0, "bone '{}' is not a B-Bone", arm.bones[i].name);
        let position = if let Some(mapping) = self.mapping.get(&i) {
            mapping.index(co)
        } else {
            let y = self.inverse[i].transform_point3(co).y;
            (y / arm.bones[i].length).clamp(0., 1.) * n as f32
        };
        let lower = (position as usize).min(n - 1);
        Ok((lower, position - lower as f32))
    }
    pub fn bbone(&self, arm: &Armature, i: usize) -> Option<BBone> {
        let &(start, segments) = self.ranges.get(i)?;
        (segments > 0).then(|| BBone {
            start,
            segments,
            inverse: self.inverse[i],
            length: arm.bones[i].length,
            mapping: self.mapping.get(&i).cloned(),
        })
    }
    pub fn joints(&self, arm: &Armature, pose: &[Mat4], i: usize, values: Option<&crate::action::Values>) -> Result<Vec<Mat4>> {
        let (start, n) = self.ranges[i];
        ensure!(n > 0, "bone '{}' is not a B-Bone", arm.bones[i].name);
        if values.is_none() {
            return Ok(self.rest[start..=start+n].iter().map(|&m| self.inverse[i] * m).collect());
        }
        Ok(apimesh::parameters(&self.settings, arm, pose, i, values)?.joints(n))
    }
    /// Bones whose pose shapes B-Bone `i`: its handles, and their parents
    /// when a handle reads the local scale or ease.
    pub fn handle_bones<'a>(&'a self, arm: &'a Armature, i: usize) -> impl Iterator<Item = usize> + 'a {
        self.settings.get(i).into_iter().flat_map(move |settings| settings.handle_bones(arm))
    }
    /// `(deform, rest, share)` of the two segment rings of B-Bone `i` around
    /// the armature-space point, at `pose`.
    pub fn rings_at(
        &self, arm: &Armature, pose: &[Mat4], i: usize, co: Vec3, values: &crate::action::Values,
    ) -> Result<[(Mat4, Mat4, f32); 2]> {
        let (lower, blend) = self.index(arm, i, co)?;
        let joints = self.joints(arm, pose, i, Some(values))?;
        let (start, _) = self.ranges[i];
        let ring = |k: usize, share: f32| {
            (mul_m4_m4m4(mul_m4_m4m4(pose[i], joints[k]), self.inverse[start + k]), self.rest[start + k], share)
        };
        Ok([ring(lower, 1. - blend), ring(lower + 1, blend)])
    }
    pub fn handle_vectors(&self, arm: &Armature, pose: &[Mat4], i: usize, values: Option<&crate::action::Values>, ease: bool, offsets: bool) -> Result<[(Vec3, f32);2]> {
        ensure!(!self.settings.is_empty(), "bone '{}' has no B-Bone parameters", arm.bones[i].name);
        let pose = if values.is_none() { &self.rest } else { pose };
        Ok(apimesh::parameters(&self.settings, arm, pose, i, values)?.handles(ease, offsets))
    }

    pub fn split(
        &self,
        arm: &Armature,
        to_armature: Mat4,
        basis: &[Vec3],
        weights: &ba_blend::mesh::DeformWeights,
    ) -> ba_blend::mesh::DeformWeights {
        ba_blend::mesh::DeformWeights::try_from_rows(weights.len(), weights.entry_count(), |vertex, out| {
            let entries = &weights[vertex];
            let Some(&point) = basis.get(vertex) else {
                out.extend_from_slice(entries);
                return Ok(());
            };
            let co = to_armature.transform_point3(point);
            for &(i, w) in entries {
                let (start, n) = self.ranges[i as usize];
                if n == 0 {
                    out.push((i, w));
                    continue;
                }
                let (lower, frac) = self.index(arm, i as usize, co).expect("segmented bone");
                out.push(((start + lower) as u32, w * (1. - frac)));
                out.push(((start + lower + 1) as u32, w * frac));
            }
            Ok(())
        }).unwrap_or_else(|x: std::convert::Infallible| match x {})
    }
    pub fn matrices(
        &self,
        arm: &Armature,
        bones: &[Mat4],
        values: Option<&crate::action::Values>,
    ) -> Result<Vec<Mat4>> {
        let mut retained = self.cached.try_lock().ok();
        let mut previous = retained.as_mut().map_or_else(Palette::default, |r| std::mem::take(&mut **r));
        let reuse = previous.bones.len() == bones.len() && previous.matrices.len() == self.rest.len();
        previous.matrices.resize(self.rest.len(), Mat4::IDENTITY);
        for (i, (&bone, &inv)) in bones.iter().zip(&self.inverse).enumerate() {
            if !reuse || previous.bones[i] != bone {
                previous.matrices[i] = mul_m4_m4m4(bone, inv);
            }
        }
        if self.enabled() {
            for (i, &(start, n)) in self.ranges.iter().enumerate() {
                if n == 0 || reuse && bones[i] == previous.bones[i]
                    && self.settings[i].unchanged(&self.settings, arm, bones, &previous.bones, values, previous.values.as_ref())
                {
                    continue;
                }
                let segments = self.joints(arm, bones, i, values)?;
                for (j, m) in segments.into_iter().enumerate() {
                    previous.matrices[start+j] = bones[i] * m * self.inverse[start+j];
                }
            }
        }
        if let Some(mut retained) = retained {
            previous.bones.clear();
            previous.bones.extend_from_slice(bones);
            match (values, &mut previous.values) {
                (Some(values), Some(last)) => last.clone_from(values),
                _ => previous.values = values.cloned(),
            }
            let result = previous.matrices.clone();
            *retained = previous;
            Ok(result)
        } else {
            Ok(previous.matrices)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn zero_ease_follows_the_next_control_point() {
        let tangent = Vec3::new(1., 2., 0.);
        assert!(endpoint(Vec3::ZERO, tangent).abs_diff_eq(tangent.normalize(), 1e-6));
    }
}
