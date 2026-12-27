// SPDX-License-Identifier: GPL-2.0-or-later
use super::{Handle, Key, MeshAttributeColumn, NativeEngine, Result, ShimError, rig_heat_system::Heat};
use ba_blend::mesh::Mesh;
use glam::{Mat4, Vec3};
use std::{collections::HashMap, ops::Range};

struct BoneSource {
    group: Option<u32>,
    mirror: Option<u32>,
    segments: Range<usize>,
    envelope: [f32; 3],
}

impl NativeEngine {
    /// Recompute the deform groups without changing the modifier stack or parenting.
    pub fn weight_from_attached_bones(&mut self, object: Handle, armature: Handle, heat: bool, warnings: &mut Vec<String>) -> Result<()> {
        let mesh = self.value(object)?.follow("data").ok_or_else(|| ShimError::missing("mesh"))?;
        let mirror = mesh.int("symmetry") & 1 != 0;
        let world = Mat4::from_cols_array(&self.object_world_matrix(object)?);
        self.assign_armature_weights(object, armature, world, heat, mirror, true, warnings)
    }

    pub(super) fn assign_armature_weights(&mut self, object: Handle, armature: Handle, world: Mat4, heat: bool, mirror: bool, paint: bool, warnings: &mut Vec<String>) -> Result<()> {
        if self.value(armature)?.ptr("pose") == 0 { self.ensure_object_pose(armature)?; }
        let arm_old = self.value(armature)?.ptr("data");
        let data = self.document().armatures().find(|a| a.old == arm_old).ok_or_else(|| ShimError::missing("armature"))?;
        let arm_world = Mat4::from_cols_array(&self.object_world_matrix(armature)?);
        let envelope_scale = arm_world.transform_vector3(Vec3::splat(0.577_350_26)).length();
        let channels: HashMap<_, _> = self.pose_bones(armature)?.into_iter().map(|h| self.value(h).map(|v| (v.string("name"), h))).collect::<Result<_>>()?;
        let mut names = HashMap::new();
        for (index, group) in self.collection_items(object, "vertex_groups")?.into_iter().enumerate() {
            let g = self.value(group)?;
            names.insert(g.string("name").to_owned(), (index as u32, g.int("flag") & 1 != 0));
        }
        let initial_group_count = names.len();
        let mut new_names = Vec::new();
        let mut segments = Vec::new();
        let mut bones = Vec::new();
        let mut bone_names = Vec::new();
        for bone in data.bones {
            if bone.flag & (1 << 12) != 0 { continue; }
            let Some(&channel) = channels.get(bone.name.as_str()) else { continue; };
            let pose = self.value(channel)?;
            if paint && pose.int("drawflag") & 2 != 0 { continue; }
            let selected = !paint || pose.int("flag") & 64 != 0 && self.bone_visible_in_collections(self.handle(Key::data(arm_old, bone.old))?)?;
            let group = selected.then(|| {
                let (index, locked) = *names.entry(bone.name.clone()).or_insert_with(|| {
                    let i = (initial_group_count + new_names.len()) as u32;
                    new_names.push(bone.name.clone());
                    (i, false)
                });
                (!locked).then_some(index)
            }).flatten();
            let start = segments.len();
            let tip = arm_world.transform_point3(bone.arm_tail.into());
            if heat && bone.segments > 1 {
                let transform = arm_world * Mat4::from_cols_array_2d(&bone.rest);
                let joints = self.api_bbone_joints(channel, true)?;
                let mut samples = joints.iter().take(bone.segments as usize).map(|m| transform.transform_point3(m.w_axis.truncate())).chain(std::iter::once(tip));
                if let Some(mut root) = samples.next() {
                    for end in samples { segments.push((root, end)); root = end; }
                    segments[start..].reverse();
                }
            } else {
                segments.push((arm_world.transform_point3(bone.arm_head.into()), tip));
            }
            let v = self.value(self.handle(Key::data(arm_old, bone.old))?)?;
            bones.push(BoneSource {
                group, mirror: None, segments: start..segments.len(),
                envelope: [v.float("rad_head"), v.float("rad_tail"), v.float("dist")].map(|x| x * envelope_scale),
            });
            bone_names.push(bone.name);
        }
        if !bones.iter().any(|b| b.group.is_some()) { return Ok(()); }
        if mirror {
            for (bone, name) in bones.iter_mut().zip(&bone_names) {
                bone.mirror = bone.group.and_then(|_| names.get(&super::apimesh::flip_side(name)).map(|&(i, _)| i));
            }
        }
        let mut mesh = self.mesh_read_columns(object)?;
        let old = self.value(object)?.follow("data").ok_or_else(|| ShimError::missing("mesh"))?;
        let editflag = old.int("editflag");
        let mask = if paint && editflag & (8 | 32) != 0 {
            let by_vertex = editflag & 32 != 0 || !heat;
            let attribute = if by_vertex { ".select_vert" } else { ".select_poly" };
            let selection = match Self::mesh_attribute_column(old, attribute)? {
                Some(MeshAttributeColumn::Ints(values)) => values,
                _ => Vec::new(),
            };
            let mut selected = vec![false; mesh.positions.len()];
            if by_vertex && !heat {
                for (selected, &value) in selected.iter_mut().zip(&selection) { *selected = value != 0; }
            } else {
                for (fi, face) in mesh.face_offsets.windows(2).enumerate() {
                    for &v in &mesh.corner_verts[face[0] as usize..face[1] as usize] {
                        let i = if by_vertex { v as usize } else { fi };
                        selected[v as usize] |= selection.get(i).is_some_and(|&s| s != 0);
                    }
                }
            }
            Some(selected)
        } else { None };
        let mirrored = if mirror {
            if editflag & 16 != 0 { topology_mirror_vertices(&mesh) } else { spatial_mirror_vertices(&mesh.positions) }
        } else { Vec::new() };
        let subdivide = self.modifiers(object)?.into_iter().any(|m| self.value(m).is_ok_and(|v| v.ty() == "SubsurfModifierData"));
        let point = |p| world.transform_point3(Vec3::from_array(p));
        let points: Vec<_> = if subdivide && mesh.face_count() != 0 {
            crate::blend_bridge::coarse_limit_positions(&mesh).map_err(ShimError::invalid)?.into_iter().map(point).collect()
        } else { mesh.positions.iter().copied().map(point).collect() };
        let mut rows = std::mem::take(&mut mesh.weights);
        rows.resize_with(points.len(), Vec::new);
        let mut changed = false;
        let selected = |i: usize| mask.as_ref().is_none_or(|m| m[i]);
        let mirror_index = |i: usize| mirrored.get(i).copied().flatten();
        if heat {
            let triangles: Vec<_> = super::apimesh::api_mesh_triangles(&mesh)?.into_iter().map(|(corners, _)| corners.map(|c| mesh.corner_verts[c] as u32)).collect();
            let system = Heat::new(&points, &triangles, &segments);
            let mut solve = system.solver(bones.iter().filter(|b| b.group.is_some())
                .flat_map(|b| b.segments.clone()).collect());
            'bones: for bone in bones {
                let Some(group) = bone.group else { continue; };
                let split = bone.segments.len() > 1;
                if split {
                    for i in 0..rows.len() {
                        if !selected(i) { continue; }
                        changed |= weight(&mut rows[i], group, 0., false);
                        if let (Some(g), Some(j)) = (bone.mirror, mirror_index(i)) {
                            changed |= weight(&mut rows[j], g, 0., false);
                        }
                    }
                }
                for _ in bone.segments {
                    let Some(solution) = solve.next() else {
                        warnings.push("Bone Heat Weighting: failed to find solution for one or more bones".into());
                        break 'bones;
                    };
                    for (i, &s) in solution.iter().enumerate() {
                        if !selected(i) { continue; }
                        let s = s as f32;
                        let w = if split { s.max(0.) } else { heat_limit(s) };
                        if !split || w > 0. {
                            changed |= weight(&mut rows[i], group, w, split);
                            if let (Some(g), Some(j)) = (bone.mirror, mirror_index(i)) {
                                changed |= weight(&mut rows[j], g, w, split);
                            }
                        }
                    }
                }
                if split {
                    for i in 0..rows.len() {
                        if !selected(i) { continue; }
                        changed |= prune_heat(&mut rows[i], group);
                        if let (Some(g), Some(j)) = (bone.mirror, mirror_index(i)) {
                            changed |= prune_heat(&mut rows[j], g);
                        }
                    }
                }
            }
        } else {
            for (i, &p) in points.iter().enumerate() {
                if !selected(i) { continue; }
                for bone in &bones {
                    let Some(g) = bone.group else { continue; };
                    let (root, tip) = segments[bone.segments.start];
                    let w = envelope(p, root, tip, bone.envelope);
                    changed |= weight(&mut rows[i], g, w, false);
                    if let (Some(g), Some(j)) = (bone.mirror, mirror_index(i)) {
                        changed |= weight(&mut rows[j], g, w, false);
                    }
                }
            }
        }
        self.commit_armature_weights(object, &new_names, changed.then_some(rows.as_slice()))
    }
}

fn heat_limit(w: f32) -> f32 {
    if w < 0.025 { 0. } else if w < 0.05 { (w - 0.025) * 2. } else { w }
}

fn prune_heat(row: &mut Vec<(u32, f32)>, group: u32) -> bool {
    if let Some(i) = row.iter().position(|&(g, w)| g == group && heat_limit(w) <= 0.) {
        row.remove(i);
        true
    } else { false }
}

fn weight(row: &mut Vec<(u32, f32)>, group: u32, value: f32, add: bool) -> bool {
    if let Some(i) = row.iter().position(|&(g, _)| g == group) {
        let next = (if add { row[i].1 + value } else { value }).clamp(0., 1.);
        if next == row[i].1 { return false; }
        if next == 0. { row.remove(i); } else { row[i].1 = next; }
    } else if value > 0. {
        row.push((group, value.min(1.)));
    } else { return false; }
    true
}

fn envelope(p: Vec3, head: Vec3, tail: Vec3, [rh, rt, falloff]: [f32; 3]) -> f32 {
    let axis = tail - head;
    let len = axis.length();
    let offset = p - head;
    let height = if len > 0. { offset.dot(axis / len) } else { 0. };
    let (dist2, rad) = if height < 0. { (offset.length_squared(), rh) }
        else if height > len { (p.distance_squared(tail), rt) }
        else { (offset.length_squared() - height * height, if len > 0. { rh + (rt - rh) * (height / len) } else { rh }) };
    if dist2 < rad * rad { 1. }
    else if falloff == 0. || dist2 >= (rad + falloff) * (rad + falloff) { 0. }
    else { 1. - ((dist2.sqrt() - rad) / falloff).powi(2) }
}

pub fn topology_mirror_vertices(mesh: &Mesh) -> Vec<Option<usize>> {
    let n = mesh.positions.len();
    let mut hash = vec![0u32; n];
    for &[a, b] in &mesh.edges { hash[a as usize] += 1; hash[b as usize] += 1; }
    let mut prev = hash.clone();
    let mut sorted: Vec<_> = (0..n).collect();
    let (mut uniq, mut uniq_edges) = (0, 0);
    let mut pass = 1u32;
    loop {
        let mut different = 0;
        for &[a, b] in &mesh.edges {
            let (a, b) = (a as usize, b as usize);
            hash[a] = hash[a].wrapping_add(prev[b].wrapping_mul(pass));
            hash[b] = hash[b].wrapping_add(prev[a].wrapping_mul(pass));
            different += usize::from(hash[a] != hash[b]);
        }
        sorted.sort_unstable_by_key(|&i| hash[i]);
        let count = 1 + sorted.windows(2).filter(|pair| hash[pair[0]] != hash[pair[1]]).count();
        if count <= uniq && different <= uniq_edges { break; }
        (uniq, uniq_edges) = (count, different);
        pass = pass.wrapping_add(1);
        prev.copy_from_slice(&hash);
    }
    let mut mirrored = vec![None; n];
    for group in sorted.chunk_by(|&a, &b| hash[a] == hash[b]) {
        match group {
            &[a] => mirrored[a] = Some(a),
            &[a, b] => { mirrored[a] = Some(b); mirrored[b] = Some(a); }
            _ => {}
        }
    }
    mirrored
}

pub fn spatial_mirror_vertices(points: &[[f32; 3]]) -> Vec<Option<usize>> {
    const DIST: f32 = 0.00002;
    let cell = |p: [f32; 3]| p.map(|x| (x / DIST).floor() as i64);
    let mut grid = HashMap::<[i64; 3], Vec<usize>>::new();
    for (i, &p) in points.iter().enumerate() { grid.entry(cell(p)).or_default().push(i); }
    points.iter().map(|&[x, y, z]| {
        let target = Vec3::new(-x, y, z);
        let [a, b, c] = cell(target.to_array());
        let mut best = (DIST * DIST, None);
        for x in [-1, 0, 1] { for y in [-1, 0, 1] { for z in [-1, 0, 1] {
            if let Some(items) = grid.get(&[a.saturating_add(x), b.saturating_add(y), c.saturating_add(z)]) {
                for &i in items {
                    let d = target.distance_squared(Vec3::from_array(points[i]));
                    if d < best.0 || d == best.0 && best.1.is_some_and(|prev| i < prev) { best = (d, Some(i)); }
                }
            }
        } } }
        best.1
    }).collect()
}
