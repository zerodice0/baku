use crate::dom::{Handle, NativeEngine, Result, ShimError};
use ba_anim::{armature::convert_bone_space, rig::Rig};
use glam::{Mat3, Mat4, Vec3};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
struct TargetlessIk {
    limit: usize,
    include_tip: bool,
    stretch: bool,
}

fn targetless_ik(channel: ba_blend::Value<'_>) -> Option<TargetlessIk> {
    channel.list("constraints").find_map(|constraint| {
        if constraint.int("type") != i64::from(ba_blend::pose::IK)
            || constraint.int("flag") & (1 << 9) != 0 || constraint.float("enforce") == 0.
        { return None; }
        let data = constraint.follow("data")?;
        if data.follow("tar").is_some_and(|target| target.int("type") != 25 || !data.string("subtarget").is_empty()) {
            return None;
        }
        let flags = data.int("flag");
        Some(TargetlessIk { limit: data.int("rootbone").max(0) as usize, include_tip: flags & 1 != 0, stretch: flags & (1 << 4) != 0 })
    })
}

pub struct PoseTransform {
    pub channel: Handle,
    pub matrix: Mat4,
    pub local_to_pose: Mat4,
    pub location_space: Mat4,
    pub connected: bool,
}

impl NativeEngine {
    /// Rest bones whose pose channel is selected and visible. Pose selection and
    /// hiding live on the channel, not on the armature's bone.
    pub(in crate::dom) fn selected_pose_rest_bones(&self, object: Handle, arm: Handle) -> Result<Vec<Handle>> {
        let mut names = HashSet::new();
        for channel in self.pose_bones(object)? {
            let v = self.value(channel)?;
            if v.int("flag") & (1 << 6) != 0 && v.int("drawflag") & (1 << 1) == 0 {
                names.insert(v.string("name"));
            }
        }
        let mut out = Vec::with_capacity(names.len());
        if names.is_empty() { return Ok(out); }
        for bone in self.bones(arm)? {
            if names.contains(self.value(bone)?.string("name")) && self.bone_visible_in_collections(bone)? {
                out.push(bone);
            }
        }
        Ok(out)
    }

    pub fn pose_transform_rows(&self, object: Handle, skip_selected_children: bool) -> Result<Vec<PoseTransform>> {
        let Some(arm) = self.ptr(object, "data")? else { return Ok(Vec::new()); };
        let selected: HashSet<_> = self.selected_pose_rest_bones(object, arm)?.into_iter().map(|h| h.old()).collect();
        if selected.is_empty() { return Ok(Vec::new()); }
        let channels = self.pose_bones(object)?.into_iter().map(|h| Ok((self.value(h)?.string("name"), h))).collect::<Result<HashMap<_, _>>>()?;
        let owner = self.value(object)?;
        let rig = Rig::read(self.document(), owner.id_name(), &[]).map_err(|e| ShimError::invalid(e.to_string()))?;
        let frame = crate::blend_bridge::rigs::evaluate_rig(self.document(), &rig, object.old(), self.frame() as f32 + self.subframe()).map_err(|e| ShimError::unsupported(e.to_string()))?;
        let bones = &rig.pose().armature().bones;
        let rest = |i: usize| Mat4::from_cols_array_2d(&bones[i].rest);
        let mut out = Vec::new();
        for (i, b) in bones.iter().enumerate() {
            if !selected.contains(&b.old) { continue; }
            let Some(&channel) = channels.get(b.name.as_str()) else { continue; };
            let mut p = b.parent;
            let mut inherited = false;
            while let Some(parent) = p {
                if selected.contains(&bones[parent].old) { inherited = true; break; }
                p = bones[parent].parent;
            }
            if skip_selected_children && inherited { continue; }
            let parent = b.parent.map(|p| (frame.bones[p], rest(p)));
            let basis = |m| convert_bone_space(b, m, rest(i), parent, false).map_err(|e| ShimError::invalid(e.to_string()));
            let local_to_pose = basis(Mat4::IDENTITY)?;
            let origin = local_to_pose.w_axis.truncate();
            let [x, y, z] = [Vec3::X, Vec3::Y, Vec3::Z].map(|axis| basis(Mat4::from_translation(axis)).map(|m| (m.w_axis.truncate() - origin).extend(0.)));
            let location_space = Mat4::from_cols(x?, y?, z?, origin.extend(1.));
            let connected = b.flag & (1 << 4) != 0;
            out.push(PoseTransform { channel, matrix: frame.bones[i], local_to_pose, location_space, connected });
        }
        Ok(out)
    }

    pub fn pose_channel_uses_targetless_ik(&self, channel: Handle) -> Result<bool> {
        Ok(targetless_ik(self.value(channel)?).is_some())
    }

    /// Applies auto-IK and explicitly targetless constraints to a pose drag. A mirrored
    /// constraint takes the reflection of the source grab point, not a reflected delta.
    pub fn solve_pose_transform_ik(
        &self, object: Handle, translations: &[(Handle, Vec3)], mirrored: &[(Handle, Handle)],
    ) -> Result<Vec<(Handle, Mat3, Option<Vec3>)>> {
        if translations.is_empty() { return Ok(Vec::new()); }
        let owner = self.value(object)?;
        let rig = Rig::read(self.document(), owner.id_name(), &[]).map_err(|e| ShimError::invalid(e.to_string()))?;
        let mut frame = crate::blend_bridge::rigs::evaluate_rig(self.document(), &rig, object.old(),
            self.frame() as f32 + self.subframe()).map_err(|e| ShimError::unsupported(e.to_string()))?.bones;
        let armature = rig.pose().armature();
        let bones = &armature.bones;
        let channels: HashMap<_, _> = self.pose_bones(object)?.into_iter()
            .map(|h| Ok((self.value(h)?.string("name"), h))).collect::<Result<_>>()?;
        let index: HashMap<_, _> = bones.iter().enumerate().map(|(i, b)| (b.name.as_str(), i)).collect();
        let mut children = vec![Vec::new(); bones.len()];
        for (i, b) in bones.iter().enumerate() {
            if b.flag & (1 << 4) != 0 && let Some(parent) = b.parent { children[parent].push(i); }
        }
        let mut tips = Vec::new();
        let mut requests = Vec::new();
        let mut explicit = Vec::new();
        let grab = |i: usize, include_tip: bool| {
            if include_tip { frame[i].transform_point3(Vec3::Y * bones[i].length) } else { frame[i].w_axis.truncate() }
        };
        for &(channel, delta) in translations {
            let value = self.value(channel)?;
            let Some(&bone) = index.get(value.string("name")) else { continue; };
            let authored = targetless_ik(value);
            let target = authored.map_or_else(|| frame[bone].transform_point3(delta), |ik| grab(bone, ik.include_tip) + delta);
            requests.push((channel, target));
            if let Some(ik) = authored {
                explicit.push((bone, target, ik));
            } else if bones[bone].flag & (1 << 4) != 0 && bones[bone].parent.is_some() {
                tips.push((bone, delta));
            } else if !children[bone].is_empty() {
                let mut pending = vec![bone];
                while let Some(i) = pending.pop() {
                    if children[i].is_empty() { tips.push((i, delta)); }
                    else { pending.extend(children[i].iter().rev().copied()); }
                }
            }
        }
        let chain_limit = self.value(self.active_scene()?)?.follow("toolsettings").map_or(0, |s| s.int("autoik_chainlen").max(0) as usize);
        let mut done = HashSet::new();
        let mut tasks = Vec::new();
        for (tip, delta) in tips {
            if !done.insert(tip) { continue; }
            let Some(&channel) = channels.get(bones[tip].name.as_str()) else { continue; };
            let value = self.value(channel)?;
            if let Some(ik) = targetless_ik(value) {
                explicit.push((tip, grab(tip, ik.include_tip) + delta, ik));
            } else if !value.list("constraints").any(|c| {
                c.int("type") == i64::from(ba_blend::pose::IK)
                    && c.int("flag") & ((1 << 2) | (1 << 9)) == 0 && c.float("enforce") != 0.
            }) {
                tasks.push((tip, grab(tip, true) + delta, chain_limit, false, false));
            }
        }
        // A background exec evaluates the temporary IK pose only if auto-IK added a chain.
        if tasks.is_empty() { return Ok(Vec::new()); }
        let mut mirrored_channels = HashSet::new();
        for &(source, target) in mirrored {
            if mirrored_channels.contains(&source) { continue; }
            let value = self.value(target)?;
            if let (Some(ik), Some(&bone), Some(&(_, grab))) = (targetless_ik(value),
                index.get(value.string("name")), requests.iter().find(|&&(channel, _)| channel == source))
            {
                explicit.retain(|&(tip, ..)| tip != bone);
                explicit.push((bone, grab * Vec3::new(-1., 1., 1.), ik));
            }
            mirrored_channels.insert(target);
        }
        for (tip, target, ik) in explicit {
            let end = if ik.include_tip { Some(tip) } else { bones[tip].parent };
            if let Some(end) = end { tasks.push((end, target, ik.limit, true, ik.stretch)); }
        }
        let rest: Vec<_> = bones.iter().map(|b| Mat4::from_cols_array_2d(&b.rest)).collect();
        let mut local = bones.iter().enumerate().map(|(i, b)| {
            convert_bone_space(b, frame[i], rest[i], b.parent.map(|p| (frame[p], rest[p])), true)
                .map_err(|e| ShimError::invalid(e.to_string()))
        }).collect::<Result<Vec<_>>>()?;
        let mut changed = vec![false; bones.len()];
        let mut out = Vec::new();
        for (tip, target, limit, authored, stretch) in tasks {
            let mut chain = vec![tip];
            let mut i = tip;
            while (authored || bones[i].flag & (1 << 4) != 0) && (limit == 0 || chain.len() < limit) {
                let Some(parent) = bones[i].parent else { break; };
                chain.push(parent);
                i = parent;
            }
            chain.reverse();
            let locked = chain.iter().map(|&i| {
                let channel = channels.get(bones[i].name.as_str()).copied()
                    .ok_or_else(|| ShimError::invalid("pose channel missing for an IK bone"))?;
                let value = self.value(channel)?;
                let protect = if authored { 0 } else { value.int("protectflag") };
                // `BONE_IK_NO_?DOF_TEMP` from the rotation locks.
                let locks = [8, 16, 32].iter().enumerate()
                    .fold(0, |bits, (axis, &lock)| if protect & lock != 0 { bits | 1 << (10 + axis) } else { bits });
                Ok((value, locks))
            }).collect::<Result<Vec<_>>>()?;
            let solved = ba_anim::pose::solve_auto_ik(armature, &frame, &chain, &locked, target, stretch)
                .map_err(|e| ShimError::invalid(e.to_string()))?;
            changed.fill(false);
            for (&i, m) in chain.iter().zip(solved) {
                frame[i] = m;
                changed[i] = true;
            }
            // An off-chain descendant must use its newly solved parent for the next IK tree.
            for (i, bone) in bones.iter().enumerate().skip(chain[0] + 1) {
                if !changed[i] && let Some(p) = bone.parent.filter(|&p| changed[p]) {
                    frame[i] = convert_bone_space(bone, local[i], rest[i], Some((frame[p], rest[p])), false)
                        .map_err(|e| ShimError::invalid(e.to_string()))?;
                    changed[i] = true;
                }
            }
            for &i in &chain {
                let b = &bones[i];
                local[i] = convert_bone_space(b, frame[i], rest[i], b.parent.map(|p| (frame[p], rest[p])), true)
                    .map_err(|e| ShimError::invalid(e.to_string()))?;
                let local = local[i];
                let [x, y, z] = [local.x_axis, local.y_axis, local.z_axis].map(|c| c.truncate().normalize_or_zero());
                let rotation = Mat3::from_cols(x, y, z);
                if let Some(&channel) = channels.get(b.name.as_str()) && rotation.is_finite() {
                    let scale = stretch.then(|| Vec3::new(local.x_axis.length(), local.y_axis.length(), local.z_axis.length()));
                    out.push((channel, rotation, scale));
                }
            }
        }
        Ok(out)
    }
}
