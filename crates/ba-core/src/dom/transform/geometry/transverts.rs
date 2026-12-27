//! Blender's `TransVertStore` view of non-mesh edit data, used by vertex warp and randomize.

use super::{Geometry, Storage};
use crate::dom::{Handle, NativeEngine, Result};
use glam::Vec3;

impl NativeEngine {
    /// Edit points with the selection Blender's edit-vertex operators use. With `skip_handles`,
    /// Bezier handles of a selected control point follow it instead of moving on their own.
    pub fn transvert_geometry(&self, object: Handle, scene: Handle, skip_handles: bool) -> Result<Vec<Geometry>> {
        let mut groups = self.transform_geometry(object, scene)?;
        for group in &mut groups {
            match &group.storage {
                Storage::Spline { spline, bezier, .. } => {
                    for (i, p) in spline.points.iter().enumerate() {
                        if *bezier {
                            let handle = |side: usize| p.selection[side] && !(skip_handles && p.selection[1]);
                            for (k, selected) in [handle(0), p.selection[1], handle(2)].into_iter().enumerate() {
                                group.points[3 * i + k].selected = selected;
                                group.points[3 * i + k].hidden = p.hidden;
                            }
                        } else {
                            group.points[i].selected = p.selection[0];
                        }
                    }
                }
                Storage::Meta(_) => group.points.iter_mut().for_each(|p| p.hidden = false),
                Storage::Attribute { .. } if skip_handles => {
                    group.points.iter_mut().for_each(|p| p.selected &= p.center);
                }
                Storage::Bones(bones) => {
                    for (i, &(bone, _)) in bones.iter().enumerate() {
                        let flag = self.value(bone)?.int("flag");
                        let (.., connected, parent) = self.edit_bone_info(bone)?;
                        let follows_parent = connected && match parent {
                            Some(parent) => self.value(parent)?.int("flag") & 4 != 0 && self.bone_visible_in_collections(parent)?,
                            None => false,
                        };
                        group.points[2 * i].selected = flag & 2 != 0 && !follows_parent;
                        group.points[2 * i + 1].selected = flag & 4 != 0;
                    }
                }
                _ => {}
            }
        }
        Ok(groups)
    }

    /// The handle plane Blender randomizes a Bezier point along.
    pub fn transvert_normal(data: &Geometry, point: usize) -> Option<Vec3> {
        let Storage::Spline { spline, bezier: true, .. } = &data.storage else { return None; };
        let n = spline.points.len();
        let i = point / 3;
        let p = &spline.points[i];
        let cyclic = spline.flags[0] & 1 != 0;
        let prev = (i > 0).then(|| i - 1).or_else(|| cyclic.then(|| n - 1));
        let next = (i + 1 < n).then(|| i + 1).or_else(|| cyclic.then_some(0));
        let mut before = (p.handles[0] - p.co).normalize_or_zero();
        let mut after = (p.co - p.handles[1]).normalize_or_zero();
        let mut plane = before.cross(after);
        if plane.length() < f32::EPSILON {
            if let Some(j) = prev { before = (spline.points[j].co - p.co).normalize_or_zero(); }
            if let Some(j) = next { after = (p.co - spline.points[j].co).normalize_or_zero(); }
            plane = before.cross(after);
        }
        Some(plane.cross(before + after).normalize_or_zero())
    }

    /// Stores positions moved through [`Self::transvert_geometry`] with Blender's follow rules.
    /// `armature` is the object data owning bone points.
    pub fn write_transvert_geometry(&mut self, armature: Handle, data: Geometry, mut positions: Vec<Option<[f32; 3]>>, skip_handles: bool) -> Result<()> {
        match &data.storage {
            Storage::Bones(bones) => {
                let visible: Vec<_> = bones.iter().map(|&(bone, _)| bone).collect();
                return self.write_transvert_bones(armature, &visible, &data, &positions);
            }
            Storage::Spline { spline, bezier: true, .. } if skip_handles => {
                for (i, p) in spline.points.iter().enumerate() {
                    let Some(knot) = positions[3 * i + 1] else { continue; };
                    let delta = Vec3::from_array(knot) - p.co;
                    for side in [0, 2] {
                        if !data.points[3 * i + side].selected && !p.hidden {
                            positions[3 * i + side] = Some((Vec3::from_array(data.points[3 * i + side].position) + delta).to_array());
                        }
                    }
                }
            }
            _ => {}
        }
        self.write_transform_geometry(data, &positions, None)
    }

    fn write_transvert_bones(&mut self, armature: Handle, visible: &[Handle], data: &Geometry, positions: &[Option<[f32; 3]>]) -> Result<()> {
        struct Bone {
            handle: Handle,
            ends: [Vec3; 2],
            original: [Vec3; 2],
            roll: f32,
            flag: i64,
            connected: bool,
            parent: Option<usize>,
            visible: bool,
        }
        let handles = self.bones(armature)?;
        let mut bones = Vec::with_capacity(handles.len());
        for &handle in &handles {
            let (head, tail, roll, _, connected, parent) = self.edit_bone_info(handle)?;
            let ends = [Vec3::from_array(head), Vec3::from_array(tail)];
            bones.push(Bone {
                handle, ends, original: ends, roll, connected,
                flag: self.value(handle)?.int("flag"),
                parent: parent.and_then(|p| handles.iter().position(|&h| h == p)),
                visible: visible.contains(&handle),
            });
        }
        let index = |handle: Handle| handles.iter().position(|&h| h == handle);
        let mut verts = Vec::new();
        for (i, &handle) in visible.iter().enumerate() {
            let Some(b) = index(handle) else { continue; };
            for end in 0..2 {
                if !data.points[2 * i + end].selected { continue; }
                verts.push((b, end));
                if let Some(next) = positions[2 * i + end] { bones[b].ends[end] = Vec3::from_array(next); }
            }
        }
        // Blender adds a moved edit vertex to the tail of every fully selected bone, advancing
        // through its vertex array once per such bone.
        let mut at = 0;
        for i in 0..bones.len() {
            if !bones[i].visible || bones[i].flag & 6 != 6 || verts.is_empty() { continue; }
            let (b, end) = verts[at];
            let delta = bones[b].ends[end] - bones[b].original[end];
            bones[i].ends[1] += delta;
            if at + 1 < verts.len() { at += 1; }
        }
        for i in 0..bones.len() {
            let Some(parent) = bones[i].parent.filter(|_| bones[i].connected) else { continue; };
            if bones[parent].visible && bones[parent].flag & 4 != 0 {
                bones[i].ends[0] = bones[parent].ends[1];
            } else {
                bones[parent].ends[1] = bones[i].ends[0];
            }
        }
        for bone in bones {
            if bone.ends != bone.original {
                self.set_edit_bone_geometry(bone.handle, bone.ends[0].to_array(), bone.ends[1].to_array(), bone.roll)?;
            }
        }
        Ok(())
    }
}
