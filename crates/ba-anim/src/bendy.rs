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

pub(super) struct Segments {
    ranges: Vec<(usize, usize)>,
    settings: Vec<apimesh::Settings>,
    mapping: std::collections::HashMap<usize, handles::Mapping>,
    rest: Vec<Mat4>,
    inverse: Vec<Mat4>,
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
    pub fn joints(&self, arm: &Armature, pose: &[Mat4], i: usize, values: Option<&crate::action::Values>) -> Result<Vec<Mat4>> {
        let (start, n) = self.ranges[i];
        ensure!(n > 0, "bone '{}' is not a B-Bone", arm.bones[i].name);
        if values.is_none() {
            return Ok(self.rest[start..=start+n].iter().map(|&m| self.inverse[i] * m).collect());
        }
        Ok(apimesh::parameters(&self.settings, arm, pose, i, values)?.joints(n))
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
        weights: &mut [Vec<(u32, f32)>],
    ) {
        for (&point, entries) in basis.iter().zip(weights) {
            let co = to_armature.transform_point3(point);
            let mut out = Vec::new();
            for &(i, w) in entries.iter() {
                let (start, n) = self.ranges[i as usize];
                if n == 0 {
                    out.push((i, w));
                    continue;
                }
                let (lower, frac) = self.index(arm, i as usize, co).expect("segmented bone");
                out.push(((start + lower) as u32, w * (1. - frac)));
                out.push(((start + lower + 1) as u32, w * frac));
            }
            *entries = out;
        }
    }
    pub fn matrices(
        &self,
        arm: &Armature,
        bones: &[Mat4],
        values: Option<&crate::action::Values>,
    ) -> Result<Vec<Mat4>> {
        let mut palette = Vec::with_capacity(self.rest.len());
        palette.extend(
            bones
                .iter()
                .zip(&self.inverse)
                .map(|(&bone, &inv)| mul_m4_m4m4(bone, inv)),
        );
        if self.enabled() {
            for (i, &(start, n)) in self.ranges.iter().enumerate() {
                if n == 0 {
                    continue;
                }
                let segments = self.joints(arm, bones, i, values)?;
                palette.extend(segments.into_iter().zip(&self.inverse[start..]).map(|(m, &inv)| bones[i] * m * inv));
            }
        }
        Ok(palette)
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
