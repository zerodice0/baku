//! Armature poses as the scene evaluator solves them.

use super::edit::{Edit, Key};
use super::frame_data;
use super::nested::armature_bone_records;
use super::{Handle, Kind, NativeEngine, Result, ShimError};
use ba_anim::rig::Rig;
use glam::Mat4;
use rustc_hash::FxHashMap;

#[path = "pose_mirror.rs"]
mod pose_mirror;

#[derive(Clone, Copy)]
struct PoseBoneSpec<'a> {
    old: u64,
    parent: u64,
    name: &'a str,
    selection: i64,
}

fn pose_bone_specs(armature: ba_blend::Value<'_>, selection: bool) -> impl Iterator<Item = Result<PoseBoneSpec<'_>>> {
    armature_bone_records(armature).map(move |bone| {
        let bone = bone?;
        Ok(PoseBoneSpec {
            old: bone.old(), parent: bone.ptr("parent"), name: bone.string("name"),
            selection: if selection { (bone.int("flag") & 7) << 6 } else { 0 },
        })
    })
}

const ARM_RESTPOS: i64 = 1;
const BBONE_OFFSETS: [&str;8]=["curve_in_x","curve_in_z","curve_out_x","curve_out_z","roll1","roll2","ease1","ease2"];
const BBONE_SCALES: [&str;2]=["scale_in","scale_out"];

#[derive(Clone, Copy)]
pub struct BendyBoneRestDelta {
    offsets:[f32;BBONE_OFFSETS.len()],
    scales:[[f32;3];BBONE_SCALES.len()],
}

/// One bone of an evaluated armature.
#[derive(Clone, Debug)]
pub struct EvaluatedBone {
    pub name: String,
    /// The bone's matrix in armature space.
    pub matrix: Mat4,
}

/// The pose of an armature object at one frame.
#[derive(Clone, Debug)]
pub struct EvaluatedPose {
    /// The armature object's world matrix.
    pub world: Mat4,
    /// In the armature's bone order: parents before children.
    pub bones: Vec<EvaluatedBone>,
}

fn unsolved(name: &str, error: impl std::fmt::Display) -> ShimError {
    ShimError::unsupported(format!("armature '{name}' cannot be posed: {error}"))
}

#[derive(Clone, Copy)]
pub struct PoseClipboardTransform {
    pub location: [f32; 3],
    pub scale: [f32; 3],
    pub rotation: [f32; 4],
    pub rotation_mode: i64,
    pub bendy: BendyBoneRestDelta,
}

const IDENTITY4: [f32; 16] = [
    1.0, 0.0, 0.0, 0.0,
    0.0, 1.0, 0.0, 0.0,
    0.0, 0.0, 1.0, 0.0,
    0.0, 0.0, 0.0, 1.0,
];

impl NativeEngine {
    /// Store the evaluated Child Of inverse (or clear it to identity).
    pub fn constraint_child_of_inverse(&mut self, owner: Handle, constraint: Handle, clear: bool) -> Result<()> {
        self.writable(constraint)?;
        let value = self.value(constraint)?;
        if value.ty() != "bConstraint" || value.int("type") != i64::from(ba_blend::pose::CHILD_OF) {
            return Err(ShimError::invalid("expected a Child Of constraint"));
        }
        let index = self.constraints(owner)?.iter().position(|c| *c == constraint)
            .ok_or_else(|| ShimError::invalid("constraint does not belong to its owner"))?;
        let inverse = if clear {
            Mat4::IDENTITY
        } else {
            let raw = self.value(owner)?;
            let constraints = ba_blend::pose::constraints(raw).map_err(|err| {
                ShimError::invalid(format!("invalid Child Of constraint: {err}"))
            })?;
            let path = self.file_path();
            let dir = std::path::Path::new(&path).parent().unwrap_or_else(|| std::path::Path::new("."));
            let frame = self.frame() as f32 + self.subframe();
            crate::blend_bridge::rigs::child_of_inverse(
                self.document(), dir, frame, owner.owner(), raw.ty() == "bPoseChannel", &constraints[index],
            ).map_err(|err| ShimError::value(format!("{err:#}")))?
        };
        let cols = inverse.to_cols_array_2d();
        let rows: [[f32; 4]; 4] = std::array::from_fn(|r| std::array::from_fn(|c| cols[c][r]));
        self.set_json(constraint, "inverse_matrix", serde_json::json!(rows))
    }

    /// Reorder constraints without replacing records or changing their names.
    pub fn move_constraint(&mut self, owner: Handle, from: usize, to: usize) -> Result<()> {
        self.writable(owner)?;
        let list = self.constraints(owner)?;
        if from >= list.len() || to >= list.len() {
            return Err(ShimError::range("constraint index"));
        }
        if from == to {
            return Ok(());
        }
        let mut ordered: Vec<_> = list.iter().map(|h| h.key).collect();
        let moved = ordered.remove(from);
        ordered.insert(to, moved);
        self.edit(move |e| {
            for h in list {
                e.unlink(owner.key, "constraints", h.key)?;
            }
            for key in ordered {
                e.push(owner.key, "constraints", key)?;
            }
            Ok(())
        })
    }

    fn constraint_targets_key(&self, constraint: Handle) -> Result<Key> {
        let raw = self.value(constraint)?;
        let data = raw.follow("data")
            .filter(|data| raw.ty() == "bConstraint" && data.ty() == "bArmatureConstraint")
            .ok_or_else(|| ShimError::invalid("expected an Armature constraint"))?;
        Ok(Key::data(constraint.owner(), data.old()))
    }

    /// Append one target bone entry to an Armature constraint.
    pub fn create_constraint_target(&mut self, constraint: Handle) -> Result<Handle> {
        self.writable(constraint)?;
        let data = self.constraint_targets_key(constraint)?;
        let owner = constraint.owner();
        let key = self.edit(move |e| {
            let target = e.add(owner, "bConstraintTarget", 1)?;
            e.floats(target, "weight", &[1.])?;
            e.push(data, "targets", target)?;
            Ok(target)
        })?;
        self.handle(key)
    }

    /// Delete one bone target from its Armature constraint.
    pub fn remove_constraint_target(&mut self, constraint: Handle, target: Handle) -> Result<()> {
        self.writable(constraint)?;
        let data = self.constraint_targets_key(constraint)?;
        if !self.collection_items(constraint, "targets")?.contains(&target) {
            return Err(ShimError::missing("target is not on this constraint"));
        }
        self.edit(move |e| {
            e.unlink(data, "targets", target.key)?;
            e.delete(target.key)
        })
    }

    /// Ensure an armature Object owns a `bPose` whose `chanbase` matches its `bArmature`'s
    /// bones in depth-first order. Does not touch the document when the pose already matches.
    pub fn ensure_object_pose(&mut self, object: Handle) -> Result<Option<Handle>> {
        let raw = self.value(object)?;
        let Some(armature) = raw.follow("data").filter(|data| raw.ty() == "Object" && data.ty() == "bArmature") else {
            return Ok(None);
        };
        if let Some(pose) = raw.follow("pose").filter(|data| data.ty() == "bPose")
            && Self::pose_channels_match(armature, pose)?
        {
            return self.ptr(object, "pose");
        }
        self.writable(object)?;
        self.edit(|edit| {
            let raw = edit.value(object.key)?;
            let armature = raw.follow("data").ok_or_else(|| ShimError::missing("armature"))?;
            Self::rewrite_pose_channels(edit, raw, pose_bone_specs(armature, false), false)
        })?;
        self.ptr(object, "pose")
    }

    fn pose_channels_match(
        armature: ba_blend::Value<'_>,
        pose: ba_blend::Value<'_>,
    ) -> Result<bool> {
        let mut bones = armature_bone_records(armature);
        let mut channels = pose.list("chanbase");
        let mut addresses = FxHashMap::default();
        loop {
            let (bone, channel) = match (bones.next().transpose()?, channels.next()) {
                (Some(bone), Some(channel)) => (bone, channel),
                (None, None) => return Ok(true),
                _ => return Ok(false),
            };
            let parent = addresses.get(&bone.ptr("parent")).copied().unwrap_or(0);
            if channel.ty() != "bPoseChannel"
                || channel.string("name") != bone.string("name")
                || (channel.field("bone").is_some() && channel.ptr("bone") != bone.old())
                || channel.ptr("parent") != parent
            {
                return Ok(false);
            }
            addresses.insert(bone.old(), channel.old());
        }
    }

    // Reuse the existing channels by name. Only patch links at boundaries
    // where the armature order changed, leaving unrelated payloads untouched.
    fn rewrite_pose_channels<'a>(
        edit: &mut Edit<'_>,
        object: ba_blend::Value<'_>,
        bones: impl Iterator<Item = Result<PoseBoneSpec<'a>>>,
        sync_selection: bool,
    ) -> Result<()> {
        let owner = object.old();
        let pose = object.follow("pose").filter(|pose| pose.ty() == "bPose");
        let pose_key = if let Some(pose) = pose {
            Key::data(owner, pose.old())
        } else if object.ptr("pose") == 0 {
            let pose = edit.add(owner, "bPose", 1)?;
            edit.ptr(Key::id(owner), "pose", pose.old)?;
            pose
        } else {
            return Err(ShimError::invalid("invalid object pose"));
        };
        let mut reusable = FxHashMap::default();
        let mut duplicate = Vec::new();
        if let Some(pose) = pose {
            let mut expected = pose.ptr("chanbase.first");
            let mut prev = 0;
            for channel in pose.list("chanbase") {
                if channel.ty() != "bPoseChannel" || channel.old() != expected || channel.ptr("prev") != prev {
                    return Err(ShimError::invalid("invalid pose channel list"));
                }
                expected = channel.ptr("next");
                prev = channel.old();
                match reusable.entry(channel.string("name")) {
                    std::collections::hash_map::Entry::Vacant(slot) => { slot.insert(channel); }
                    std::collections::hash_map::Entry::Occupied(_) => duplicate.push(channel),
                }
            }
            if expected != 0 || prev != pose.ptr("chanbase.last") {
                return Err(ShimError::invalid("invalid pose channel list"));
            }
        }

        let dna = edit.file.dna();
        let schema = dna.find("bPoseChannel");
        let has = |field| schema.is_some_and(|s| dna.field(s, field).is_some());
        let saves_bone_ptr = has("bone");
        let mut first = 0;
        let mut previous: Option<(Key, Option<ba_blend::Value<'_>>)> = None;
        let mut addresses = FxHashMap::default();
        for bone in bones {
            let bone = bone?;
            let old = reusable.remove(bone.name);
            let channel = if let Some(old) = old {
                Key::data(owner, old.old())
            } else {
                let channel = edit.add(owner, "bPoseChannel", 1)?;
                edit.string(channel, "name", bone.name)?;
                edit.floats(channel, if has("scale") { "scale" } else { "size" }, &[1.; 3])?;
                edit.floats(channel, "quat", &[1., 0., 0., 0.])?;
                edit.floats(channel, "rotAxis", &[0., 1., 0.])?;
                if has("custom_scale") { edit.floats(channel, "custom_scale", &[1.])?; }
                for field in ["custom_scale_xyz", "scale_in", "scale_out"] {
                    if has(field) { edit.floats(channel, field, &[1.; 3])?; }
                }
                if has("limitmin") {
                    let p = std::f32::consts::PI;
                    edit.floats(channel, "limitmin", &[-p; 3])?;
                    edit.floats(channel, "limitmax", &[p; 3])?;
                }
                for field in ["chan_mat", "pose_mat", "constinv"] {
                    edit.floats(channel, field, &IDENTITY4)?;
                }
                channel
            };
            let old_ptr = |field| old.map_or(0, |channel| channel.ptr(field));
            let parent = addresses.get(&bone.parent).copied().unwrap_or(0);
            if saves_bone_ptr && old_ptr("bone") != bone.old {
                edit.ptr(channel, "bone", bone.old)?;
            }
            if old_ptr("parent") != parent {
                edit.ptr(channel, "parent", parent)?;
            }
            if sync_selection {
                let flag = old.map_or(0, |channel| channel.int("flag"));
                let wanted = (flag & !(7 << 6)) | bone.selection;
                if flag != wanted {
                    edit.int(channel, "flag", wanted)?;
                }
            }
            let prev = previous.map_or(0, |(key, _)| key.old);
            if old_ptr("prev") != prev {
                edit.ptr(channel, "prev", prev)?;
            }
            if let Some((prev, raw)) = previous {
                if raw.map_or(0, |raw| raw.ptr("next")) != channel.old {
                    edit.ptr(prev, "next", channel.old)?;
                }
            } else {
                first = channel.old;
            }
            previous = Some((channel, old));
            addresses.insert(bone.old, channel.old);
        }

        let last = previous.map_or(0, |(key, _)| key.old);
        if let Some((key, Some(raw))) = previous
            && raw.ptr("next") != 0
        {
            edit.ptr(key, "next", 0)?;
        }
        if pose.map_or(0, |raw| raw.ptr("chanbase.first")) != first {
            edit.ptr(pose_key, "chanbase.first", first)?;
        }
        if pose.map_or(0, |raw| raw.ptr("chanbase.last")) != last {
            edit.ptr(pose_key, "chanbase.last", last)?;
        }
        for channel in duplicate.into_iter().chain(reusable.into_values()) {
            for constraint in channel.list("constraints") {
                let data = constraint.ptr("data");
                if data != 0 {
                    let _ = edit.delete(Key::data(owner, data));
                }
                let _ = edit.delete(Key::data(owner, constraint.old()));
            }
            let _ = edit.delete(Key::data(owner, channel.old()));
        }
        Ok(())
    }

    /// Set the rotation mode of several pose channels in one edit.
    pub fn set_pose_rotation_modes(&mut self, channels: &[Handle], modes: &[i64]) -> Result<()> {
        if channels.len() != modes.len() {
            return Err(ShimError::value("rotation mode count does not match channels"));
        }
        for &channel in channels {
            self.writable(channel)?;
        }
        self.edit(|e| {
            for (&channel, &mode) in channels.iter().zip(modes) {
                e.int(channel.key, "rotmode", mode)?;
            }
            Ok(())
        })
    }

    pub fn pose_copy_to_clipboard(&mut self, channels: &[Handle]) -> Result<()> {
        let mut values = std::collections::HashMap::with_capacity(channels.len());
        for &channel in channels {
            let record=self.value(channel)?;
            let rotation_mode=record.int("rotmode");
            let rotation=match rotation_mode {
                0=>record.floats::<4>("quat"),
                -1=>{
                    let [x,y,z]=record.floats::<3>("rotAxis");
                    [record.float("rotAngle"),x,y,z]
                }
                _=>{
                    let [x,y,z]=record.floats::<3>("eul");
                    [x,y,z,0.]
                }
            };
            values.insert(record.string("name").to_owned(),PoseClipboardTransform {
                location:record.floats("loc"),
                scale:record.floats(if record.field("scale").is_some(){"scale"}else{"size"}),
                rotation,rotation_mode,
                bendy: BendyBoneRestDelta {
                    offsets: BBONE_OFFSETS.map(|field| record.float(field)),
                    scales: BBONE_SCALES.map(|field| record.floats(field)),
                },
            });
        }
        self.editor_clipboard.pose=Some(std::sync::Arc::new(values));
        Ok(())
    }

    pub fn pose_clipboard(&self)->Option<&std::collections::HashMap<String,PoseClipboardTransform>> {
        self.editor_clipboard.pose.as_deref()
    }

    pub fn pose_blend_bendy_clipboard(
        &mut self, channel: Handle, bendy: BendyBoneRestDelta, factor: f32, flipped: bool,
    ) -> Result<()> {
        let pose = self.value(channel)?;
        let offsets = BBONE_OFFSETS.map(|field| pose.float(field));
        let scales = BBONE_SCALES.map(|field| pose.floats::<3>(field));
        let offsets = std::array::from_fn::<_, {BBONE_OFFSETS.len()}, _>(|i| {
            let target = if flipped && matches!(i, 0 | 2 | 4 | 5) { -bendy.offsets[i] } else { bendy.offsets[i] };
            factor * target + (1.0 - factor) * offsets[i]
        });
        let scales = scales.into_iter().zip(bendy.scales).map(|(from, to)| {
            std::array::from_fn::<_, 3, _>(|i| factor * to[i] + (1.0 - factor) * from[i])
        });
        self.edit(|edit| {
            for (field, value) in BBONE_OFFSETS.into_iter().zip(offsets) {
                edit.floats(channel.key, field, &[value])?;
            }
            for (field, value) in BBONE_SCALES.into_iter().zip(scales) {
                edit.floats(channel.key, field, &value)?;
            }
            Ok(())
        })
    }

    pub fn restore_pose_channels_from_animation(
        &mut self, object: Handle, channels: &[Handle],
    ) -> Result<bool> {
        let record = self.value(object)?;
        if record.follow("adt").is_none_or(|adt| adt.ptr("action") == 0) {
            return Ok(false);
        }
        let frame = self.frame() as f32;
        let Some((mut values, drivers)) = crate::blend_bridge::eval_owner_channels(self.document(), record, frame) else {
            return Ok(true);
        };
        values.extend(drivers);
        let mut updates = Vec::new();
        for &channel in channels {
            let v = self.value(channel)?;
            let name = serde_json::to_string(v.string("name")).map_err(ShimError::invalid)?;
            let scale = if v.field("scale").is_some() { "scale" } else { "size" };
            let mut axis_angle = [0.; 4];
            axis_angle[0] = v.float("rotAngle");
            axis_angle[1..].copy_from_slice(&v.floats::<3>("rotAxis"));
            for (prop, data) in [
                ("location", &mut v.floats::<3>("loc")[..]),
                ("scale", &mut v.floats::<3>(scale)[..]),
                ("rotation_euler", &mut v.floats::<3>("eul")[..]),
                ("rotation_quaternion", &mut v.floats::<4>("quat")[..]),
                ("rotation_axis_angle", &mut axis_angle[..]),
            ] {
                let path = format!("pose.bones[{name}].{prop}");
                let mut changed = false;
                for (i, component) in data.iter_mut().enumerate() {
                    if let Some(&value) = values.get(&(path.clone(), i as i32))
                        && value != *component
                    {
                        *component = value;
                        changed = true;
                    }
                }
                if changed { updates.push((channel, prop, data.to_vec())); }
            }
        }
        for (channel, prop, data) in updates {
            self.set_vec(channel, prop, &data)?;
        }
        Ok(true)
    }

    pub fn evaluated_bendy_bone_rest_delta(&self,bone:Handle,channel:Handle)->Result<Option<BendyBoneRestDelta>> {
        if self.value(bone)?.int("segments")<=1{return Ok(None);}
        let pose=self.evaluated_value(channel)?;
        Ok(Some(BendyBoneRestDelta {
            offsets:BBONE_OFFSETS.map(|field|pose.float(field)),
            scales:BBONE_SCALES.map(|field|pose.floats(field)),
        }))
    }

    pub fn apply_pose_channel_rest_properties(
        &mut self,bone:Handle,channel:Handle,delta:Option<&BendyBoneRestDelta>,
    ) -> Result<()> {
        self.writable(bone)?;
        self.writable(channel)?;
        self.edit(|e| {
            let bone_record=e.value(bone.key)?;
            let pose=e.value(channel.key)?;
            if let Some(delta)=delta {
                for (key,value) in BBONE_OFFSETS.into_iter().zip(delta.offsets) {
                    if bone_record.field(key).is_some()&&pose.field(key).is_some() {
                        e.floats(bone.key,key,&[bone_record.float(key)+value])?;
                        e.floats(channel.key,key,&[0.])?;
                    }
                }
                for (key,value) in BBONE_SCALES.into_iter().zip(delta.scales) {
                    if bone_record.field(key).is_some()&&pose.field(key).is_some() {
                        let scale=glam::Vec3::from(bone_record.floats::<3>(key))*glam::Vec3::from(value);
                        e.floats(bone.key,key,&scale.to_array())?;
                        e.floats(channel.key,key,&[1.;3])?;
                    }
                }
            }
            let scale=if pose.field("scale").is_some(){"scale"}else{"size"};
            e.floats(channel.key,"loc",&[0.;3])?;
            e.floats(channel.key,"eul",&[0.;3])?;
            e.floats(channel.key,"quat",&[1.,0.,0.,0.])?;
            e.floats(channel.key,"rotAxis",&[0.,1.,0.])?;
            e.floats(channel.key,"rotAngle",&[0.])?;
            e.floats(channel.key,scale,&[1.;3])
        })?;
        for path in ["location","rotation_euler","rotation_quaternion","rotation_axis_angle","scale"] {
            self.note_animated_write(channel,path,-1);
        }
        Ok(())
    }

    pub fn copy_pose_channel_configuration(&mut self, source: Handle, destination: Handle) -> Result<()> {
        self.writable(destination)?;
        self.edit(|e| {
            let raw = e.value(source.key)?;
            for field in ["protectflag", "rotmode", "agrp_index", "ikflag", "drawflag", "color.palette_index", "color.custom.flag"] {
                let Some(value) = raw.field(field) else { continue };
                e.int(destination.key, field, value.int(""))?;
            }
            for field in [
                "limitmin", "limitmax", "stiffness", "custom_scale_xyz", "custom_translation", "custom_rotation_euler",
            ] {
                if raw.field(field).is_some() { e.floats(destination.key, field, &raw.floats::<3>(field))?; }
            }
            for field in ["ikstretch", "ikrotweight", "iklinweight", "custom_shape_wire_width"] {
                if raw.field(field).is_some() { e.floats(destination.key, field, &[raw.float(field)])?; }
            }
            for field in ["color.custom.solid", "color.custom.select", "color.custom.active"] {
                if let Some(value) = raw.field(field) {
                    e.field(destination.key,field)?.copy_from_slice(value.bytes());
                }
            }
            for field in ["custom", "bbone_next", "bbone_prev"] {
                if raw.field(field).is_some() && (field == "custom" || source.owner() == destination.owner()) {
                    e.ptr(destination.key, field, raw.ptr(field))?;
                }
            }
            Ok(())
        })?;
        let keys = self.idprop_keys(source)?;
        for key in self.idprop_keys(destination)? {
            if !keys.contains(&key) { self.idprop_remove(destination, &key)?; }
        }
        for key in keys {
            let value = self.idprop_get(source, &key)?;
            self.idprop_set(destination, &key, value)?;
        }
        for constraint in self.constraints(destination)? { self.remove_constraint(destination, constraint)?; }
        for constraint in self.constraints(source)? { self.duplicate_rig_constraint(constraint, &[destination], false)?; }
        Ok(())
    }

    /// Mirror the custom shape placement and swap to the flipped shape object when present.
    pub fn mirror_duplicated_pose_custom_shape(&mut self, destination: Handle) -> Result<()> {
        let (has_translation, has_rotation, has_scale, has_custom, mut translation, mut rotation, mut scale, old) = {
            let value = self.value(destination)?;
            let has_translation = value.field("custom_translation").is_some();
            let has_rotation = value.field("custom_rotation_euler").is_some();
            let has_scale = value.field("custom_scale_xyz").is_some();
            let has_custom = value.field("custom").is_some();
            (
                has_translation,
                has_rotation,
                has_scale,
                has_custom,
                if has_translation { value.floats::<3>("custom_translation") } else { [0.; 3] },
                if has_rotation { value.floats::<3>("custom_rotation_euler") } else { [0.; 3] },
                if has_scale { value.floats::<3>("custom_scale_xyz") } else { [0.; 3] },
                if has_custom { value.ptr("custom") } else { 0 },
            )
        };
        translation[0] = -translation[0];
        rotation[1] = -rotation[1];
        rotation[2] = -rotation[2];
        let mut custom = old;
        let mut needs_scale = true;
        if old != 0 {
            if let Ok(shape) = self.handle(Key::id(old)) {
                let name = self.value(shape)?.string("name").to_owned();
                let flipped = super::apimesh::flip_side(&name);
                if flipped != name {
                    if let Some(found) = self
                        .items(Kind::Object)
                        .into_iter()
                        .find(|&h| h.old() != old && self.value(h).is_ok_and(|o| o.string("name") == flipped))
                    {
                        custom = found.old();
                        needs_scale = false;
                    }
                }
            }
        }
        if needs_scale {
            scale[0] = -scale[0];
        }
        self.writable(destination)?;
        self.edit(|e| {
            if has_translation {
                e.floats(destination.key, "custom_translation", &translation)?;
            }
            if has_rotation {
                e.floats(destination.key, "custom_rotation_euler", &rotation)?;
            }
            if has_scale {
                e.floats(destination.key, "custom_scale_xyz", &scale)?;
            }
            if has_custom && custom != old {
                e.ptr(destination.key, "custom", custom)?;
            }
            Ok(())
        })
    }

    /// Repair internal B-Bone, custom-shape, and constraint references after edit-bone copies.
    pub fn remap_duplicated_bone_links(
        &mut self, object: Handle, copies: &std::collections::HashMap<Handle,Handle>, mirrored: bool,
    ) -> Result<()> {
        use std::collections::HashMap;
        if copies.is_empty(){return Ok(());}
        let arm=self.ptr(object,"data")?.ok_or_else(||ShimError::missing("armature"))?;
        self.writable(arm)?;
        self.writable(object)?;
        let rest=self.bones(arm)?;
        let world=if mirrored{Mat4::from_cols_array(&self.object_world_matrix(object)?)}else{Mat4::IDENTITY};
        let armature=mirrored.then(||self.document().armatures().find(|data|data.old==arm.old())).flatten();
        let rest_frames=armature.iter().flat_map(|arm|&arm.bones).map(|b|(b.name.as_str(),b)).collect::<HashMap<_,_>>();
        let actions=self.edit(|e|{
            let mut actions=std::collections::BTreeSet::new();
            let bones=rest.iter().map(|bone|Ok((e.value(bone.key)?.string("name"),bone.old())))
                .collect::<Result<HashMap<_,_>>>()?;
            let channels:HashMap<_,_>=e.value(object.key)?.follow("pose").into_iter()
                .flat_map(|p|p.list("chanbase")).map(|p|(p.string("name"),p)).collect();
            let mirror=pose_mirror::ConstraintMirror{world,object:object.old(),bones:&rest_frames,channels:&channels};
            let renamed=copies.iter().map(|(source,dest)|Ok((
                e.value(source.key)?.string("name"),e.value(dest.key)?.string("name"),
            ))).collect::<Result<HashMap<_,_>>>()?;
            let local_map=|name:&str,by_name:&HashMap<&str,u64>|{
                renamed.get(name).and_then(|&name|by_name.get(name).copied()).or_else(||
                    mirrored.then(||super::apimesh::flip_side(name)).and_then(|name|by_name.get(name.as_str()).copied()))
            };
            for (source,dest) in copies {
                let from=e.value(source.key)?;
                let to=e.value(dest.key)?;
                for field in ["bbone_prev","bbone_next"] {
                    if from.field(field).is_none(){continue;}
                    let address=from.follow(field).map_or(0,|h|
                        local_map(h.string("name"),&bones).unwrap_or(h.old()));
                    if to.ptr(field)!=address {e.ptr(dest.key,field,address)?;}
                }
                let (Some(from),Some(to))=(channels.get(from.string("name")),channels.get(to.string("name")))else{continue;};
                let chan_key=Key::data(object.old(),to.old());
                for field in ["custom_tx","bbone_prev","bbone_next"]{
                    if from.field(field).is_none(){continue;}
                    let addr=from.follow(field).map_or(0,|link|{
                        let name=link.string("name");
                        if let Some(target)=renamed.get(name).and_then(|&name|channels.get(name)){
                            target.old()
                        }else if mirrored {
                            channels.get(super::apimesh::flip_side(name).as_str()).map_or(link.old(),|target|target.old())
                        }else{link.old()}
                    });
                    if to.ptr(field)!=addr{e.ptr(chan_key,field,addr)?;}
                }
                if mirrored {
                    let mut min=to.floats::<3>("limitmin");
                    let mut max=to.floats::<3>("limitmax");
                    (min[2],max[2])=(-max[2],-min[2]);
                    e.floats(chan_key,"limitmin",&min)?;
                    e.floats(chan_key,"limitmax",&max)?;
                }
                for constraint in to.list("constraints") {
                    let Some(data)=constraint.follow("data")else{continue;};
                    let mut mapped_target=std::borrow::Cow::Borrowed(data.string("subtarget"));
                    for row in std::iter::once(data).chain(data.list("targets")) {
                        for (link,field) in [("tar","subtarget"),("poletar","polesubtarget"),("target","subtarget")]{
                            let name=row.string(field);
                            if name.is_empty(){continue;}
                            let Some(target)=row.follow(link).filter(|target|target.int("type")==25)else{continue;};
                            if target.old()==object.old()&&let Some(&name)=renamed.get(name){
                                e.string(Key::data(object.old(),row.old()),field,name)?;
                                if row.old()==data.old()&&field=="subtarget"{mapped_target=std::borrow::Cow::Borrowed(name);}
                            }else if mirrored {
                                let alternate=super::apimesh::flip_side(name);
                                if alternate!=name&&target.follow("pose").is_some_and(|p|
                                    p.list("chanbase").any(|p|p.string("name")==alternate)){
                                    e.string(Key::data(object.old(),row.old()),field,&alternate)?;
                                    if row.old()==data.old()&&field=="subtarget"{mapped_target=std::borrow::Cow::Owned(alternate);}
                                }
                            }
                        }
                    }
                    if mirrored{
                        mirror.apply(e,*to,constraint,data,&mapped_target)?;
                        if data.ty()=="bActionConstraint"&&data.ptr("act")!=0{
                            actions.insert((data.ptr("act"),data.int("action_slot_handle"),
                                from.string("name").to_owned(),to.string("name").to_owned()));
                        }
                    }
                }
            }
            Ok(actions)
        })?;
        for (action,slot,source,destination) in actions{
            self.edit(|e|{
                let action=e.value(Key::id(action))?;
                super::animation::mirror_action_slot(e,action,slot,&source,&destination)
            })?;
        }
        Ok(())
    }

    pub fn remove_separated_pose_drivers(&mut self, object: Handle, names: &std::collections::HashSet<&str>, move_names: bool) -> Result<()> {
        let Some(adt) = self.ptr(object, "animation_data")? else { return Ok(()) };
        let field = super::animation::fcurve_path_field(self.document())?;
        let dead = self.value(adt)?.list("drivers").filter_map(|driver| {
            let path = driver.data(field).and_then(|bytes| std::ffi::CStr::from_bytes_until_nul(bytes).ok())?.to_str().ok()?;
            let (name, _) = super::apimesh::animation::pose_path(path)?;
            (names.contains(name.as_str()) == move_names).then(|| (path.to_owned(), driver.int("array_index") as i32))
        }).collect::<Vec<_>>();
        for (path, index) in dead { self.driver_remove(object, &path, index)?; }
        Ok(())
    }

    pub fn retarget_separated_bones(
        &mut self, source: Handle, destination: Handle, names: &std::collections::HashSet<&str>,
    ) -> Result<()> {
        let mut links = Vec::new();
        for object in self.items(Kind::Object) {
            let v = self.value(object)?;
            if v.ptr("id.lib") != 0 { continue }
            if v.ptr("parent") == source.old() && v.int("partype") & 15 == 7 && names.contains(v.string("parsubstr")) {
                links.push((object.key, "parent", destination.old()));
            }
            let pose = v.follow("pose").into_iter().flat_map(|p| p.list("chanbase")).flat_map(|b| b.list("constraints"));
            for constraint in v.list("constraints").filter(|_| object != source).chain(pose) {
                let Some(data) = constraint.follow("data") else { continue };
                for (target, subtarget) in [("tar", "subtarget"), ("poletar", "polesubtarget"), ("target", "subtarget")] {
                    let name = data.string(subtarget);
                    if name.is_empty() { continue }
                    let old = data.ptr(target);
                    if old == source.old() && names.contains(name) {
                        links.push((Key::data(object.old(), data.old()), target, destination.old()));
                    } else if old == destination.old() && !names.contains(name) {
                        links.push((Key::data(object.old(), data.old()), target, source.old()));
                    }
                }
                for row in data.list("targets") {
                    let name = row.string("subtarget");
                    if name.is_empty() { continue }
                    let old = row.ptr("tar");
                    if old == source.old() && names.contains(name) {
                        links.push((Key::data(object.old(), row.old()), "tar", destination.old()));
                    } else if old == destination.old() && !names.contains(name) {
                        links.push((Key::data(object.old(), row.old()), "tar", source.old()));
                    }
                }
            }
        }
        if links.is_empty() { return Ok(()) }
        self.edit(|e| {
            for (key, field, target) in links { e.ptr(key, field, target)?; }
            Ok(())
        })
    }

    pub fn pose_bones(&self, object: Handle) -> Result<Vec<Handle>> {
        match self.ptr(object, "pose")? {
            Some(pose) => self.collection_items(pose, "bones"),
            None => Ok(Vec::new()),
        }
    }

    pub fn find_pose_bone(&self, object: Handle, name: &str) -> Result<Handle> {
        self.pose_bones(object)?.into_iter()
            .find(|&h| self.value(h).is_ok_and(|v| v.string("name") == name))
            .ok_or_else(|| ShimError::missing(format!("pose bone {name:?}")))
    }

    pub(super) fn sync_edit_pose_selection(&mut self, object: Handle, entering: bool) -> Result<()> {
        let armature = self.ptr(object, "data")?.ok_or_else(|| ShimError::missing("armature"))?;
        let bones = self.bones(armature)?;
        let mut channels = std::collections::HashMap::new();
        for channel in self.pose_bones(object)? {
            let v = self.value(channel)?;
            channels.insert(v.string("name").to_owned(), (channel.key, v.int("flag")));
        }
        let mut changes = Vec::new();
        for &bone in &bones {
            let v = self.value(bone)?;
            let flags = v.int("flag");
            let Some(&(channel, pose_flags)) = channels.get(v.string("name")) else { continue };
            let (key, old, new) = if entering {
                let selected = (pose_flags >> 6) & 7;
                let bits = if selected & 1 != 0 { 7 } else if flags & 16 != 0 { selected & !2 } else { selected };
                (bone.key, flags, (flags & !7) | bits)
            } else {
                (channel, pose_flags, (pose_flags & !(7 << 6)) | ((flags & 7) << 6))
            };
            if old != new { changes.push((key, new)); }
        }
        if entering {
            let mut tail_selected = std::collections::HashSet::new();
            for &bone in &bones {
                let v = self.value(bone)?;
                if v.int("flag") & 16 != 0
                    && channels.get(v.string("name")).is_some_and(|(_, flags)| flags & 64 != 0)
                    && v.ptr("parent") != 0
                {
                    tail_selected.insert(v.ptr("parent"));
                }
            }
            for (key, flags) in &mut changes {
                if tail_selected.remove(&key.old) { *flags |= 4; }
            }
            for old in tail_selected {
                let key = Key::data(armature.old(), old);
                let flags = self.value(self.handle(key)?)?.int("flag");
                if flags & 4 == 0 { changes.push((key, flags | 4)); }
            }
        }
        if changes.is_empty() { return Ok(()) }
        self.edit(|edit| {
            for (key, flag) in changes { edit.int(key, "flag", flag)?; }
            Ok(())
        })
    }

    /// Sync `bPose` on every editable Object referencing `armature`.
    pub fn sync_armature_poses(&mut self, armature: Handle) -> Result<()> {
        let raw = self.value(armature)?;
        if raw.ty() != "bArmature" {
            return Err(ShimError::invalid("expected an armature"));
        }
        self.edit(|edit| Self::write_armature_poses(edit, armature.key, None))
    }

    pub(super) fn write_armature_poses(
        edit: &mut Edit<'_>,
        armature: Key,
        appended_root: Option<(Key, &str, i64)>,
    ) -> Result<()> {
        let extra = appended_root.map(|(bone, name, flag)| PoseBoneSpec {
            old: bone.old, parent: 0, name, selection: (flag & 7) << 6,
        });
        let data = edit.value(armature)?;
        let file = edit.file;
        for old in file.object_data_users(armature.old) {
            let Some(object) = file.get(old).filter(|object| object.ptr("id.lib") == 0) else {
                continue;
            };
            let sync_selection = object.int("mode") == 1;
            let specs = pose_bone_specs(data, sync_selection).chain(extra.iter().copied().map(Ok));
            Self::rewrite_pose_channels(edit, object, specs, sync_selection)?;
        }
        Ok(())
    }

    /// Mirror armature-space matrices into the matching Blender pose channels.
    pub fn set_pose_channel_matrices(
        &mut self,
        object: Handle,
        matrices: &frame_data::BoneMatrices,
    ) -> Result<()> {
        if matrices.values().any(|matrix| !matrix.is_finite()) {
            return Err(ShimError::value("non-finite pose channel matrix"));
        }
        let pose = self.ensure_object_pose(object)?
            .ok_or_else(|| ShimError::invalid("expected an armature object"))?;
        self.writable(object)?;
        let changes: Vec<_> = self.value(pose)?.list("chanbase")
            .filter_map(|channel| {
                let matrix = matrices.get(channel.string("name"))?;
                Some((Key::data(object.owner(), channel.old()), matrix.to_cols_array()))
            })
            .collect();
        if changes.is_empty() {
            return Ok(());
        }
        self.edit(move |e| {
            for (key, matrix) in changes {
                e.floats(key, "pose_mat", &matrix)?;
            }
            Ok(())
        })
    }

    /// Replace the evaluator-owned bone pose attached to an armature object
    /// with `BAB1` bytes (`ba_actor_bones`). Passing the same bytes is a no-op.
    pub fn set_actor_bones(
        &mut self,
        object: Handle,
        bones: &[(String, [f32; 12])],
    ) -> Result<()> {
        let value = self.value(object)?;
        if value.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        if bones.iter().any(|(_, rows)| rows.iter().any(|x| !x.is_finite())) {
            return Err(ShimError::value("non-finite actor bone matrix"));
        }
        let bytes = frame_data::encode_actor_bones(bones);
        if frame_data::actor_bones(value) == Some(bytes.as_slice()) {
            return Ok(());
        }
        self.writable(object)?;
        self.idprop_set_bytes(object, frame_data::ACTOR_BONES_KEY, &bytes)
    }

    /// Replace the evaluator-owned bone pose attached to an armature object
    /// with a decoded bone-name map (`ba_actor_bones`).
    pub fn set_actor_bone_matrices(
        &mut self,
        object: Handle,
        bones: &frame_data::BoneMatrices,
    ) -> Result<()> {
        let value = self.value(object)?;
        if value.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        if bones.values().any(|m| !m.is_finite()) {
            return Err(ShimError::value("non-finite actor bone matrix"));
        }
        let bytes = frame_data::encode_bone_matrices(bones);
        if frame_data::actor_bones(value) == Some(bytes.as_slice()) {
            return Ok(());
        }
        self.writable(object)?;
        self.idprop_set_bytes(object, frame_data::ACTOR_BONES_KEY, &bytes)
    }

    /// Remove a stored `ba_actor_bones` override from an armature object.
    pub fn clear_actor_bones(&mut self, object: Handle) -> Result<()> {
        let value = self.value(object)?;
        if value.ty() != "Object" {
            return Err(ShimError::invalid("expected an Object"));
        }
        if frame_data::actor_bones(value).is_none() {
            return Ok(());
        }
        self.writable(object)?;
        self.idprop_remove(object, frame_data::ACTOR_BONES_KEY)
    }

    /// The bones of armature object `armature` at the scene's frame, subframe included:
    /// its stored channels, then actions, drivers, bone constraints and IK, as the scene
    /// evaluator poses the rig for skinning. An armature in rest position is at rest.
    ///
    /// Fails with the evaluator's reason when it cannot solve the rig: a constraint kind
    /// or space it does not know, a missing target, or a transform that is no number.
    pub fn evaluated_bone_matrices(&self, armature: Handle) -> Result<EvaluatedPose> {
        self.bone_sampler(armature, false)?(self.frame() as f32 + self.subframe())
    }

    /// Evaluate a rig at an explicit frame without changing the scene frame.
    pub fn evaluated_bone_matrices_at(&self, object: u64, frame: f32) -> Result<EvaluatedPose> {
        self.pose_sampler(self.handle(Key::id(object))?)?(frame)
    }

    /// Samples an armature at any frame without changing the scene's current one. The rig and
    /// its curves are read once.
    pub fn pose_sampler(&self, armature: Handle) -> Result<impl Fn(f32) -> Result<EvaluatedPose>> {
        self.bone_sampler(armature, false)
    }

    /// The same evaluated armature space, with the bones in their rest pose.
    pub fn evaluated_rest_bone_matrices(&self, armature: Handle) -> Result<EvaluatedPose> {
        self.bone_sampler(armature, true)?(self.frame() as f32 + self.subframe())
    }

    fn bone_sampler(&self, armature: Handle, at_rest: bool) -> Result<impl Fn(f32) -> Result<EvaluatedPose>> {
        let object = self.value(armature)?;
        let data = object
            .follow("data")
            .filter(|data| object.ty() == "Object" && data.ty() == "bArmature")
            .ok_or_else(|| ShimError::invalid("expected an armature object"))?;
        let name = object.id_name();
        let file = self.document();
        // The evaluator binds the rig by name.
        if file
            .ids("OB")
            .find(|other| other.id_name() == name)
            .is_none_or(|first| first.old() != object.old())
        {
            return Err(unsolved(name, "another object has its name"));
        }
        // Give the evaluator an empty pose for an unposed armature, without
        // changing the live document or copying the file.
        let staged = if object.ptr("pose") == 0 {
            let mut edit = Edit::new(file);
            let pose = edit.add(object.old(), "bPose", 1)?;
            edit.ptr(armature.key, "pose", pose.old)?;
            Some(file.with_delta(edit.finish_meta()?.delta)?)
        } else {
            None
        };
        let posed = staged.as_ref().unwrap_or(file);
        let rig = Rig::read(posed, name, &[]).map_err(|error| unsolved(name, format!("{error:#}")))?;
        let dir = self.doc.path.parent().unwrap_or_else(|| std::path::Path::new("."));
        let rest = at_rest || data.int("flag") & ARM_RESTPOS != 0;
        Ok(move |frame: f32| {
            if !frame.is_finite() {
                return Err(ShimError::value("non-finite bone evaluation frame"));
            }
            let overrides = if at_rest {
                None
            } else if let Some(bones) = frame_data::sample_bones_for(file, &[object.old()], frame)
                .remove(&object.old())
            {
                Some(bones)
            } else {
                frame_data::actor_bones(object).map(|bytes| {
                    frame_data::decode_actor_bones(bytes).map(std::sync::Arc::new)
                        .map_err(|error| unsolved(name, error))
                }).transpose()?
            };
            let posed = staged.as_ref().unwrap_or(file);
            let frame = crate::blend_bridge::rigs::evaluate_rig_with_path(posed, dir, &rig, object.old(), frame)
                .map_err(|error| unsolved(name, format!("{error:#}")))?;
            if !rest && let Some(warning) = frame.warnings.iter().find(|w| w.starts_with("using the saved pose:")) {
                return Err(unsolved(name, warning));
            }
            let bones = &rig.pose().armature().bones;
            if bones.len() != frame.bones.len() {
                return Err(unsolved(name, "the evaluator returned another bone count"));
            }
            Ok(EvaluatedPose {
                world: frame.world,
                bones: bones
                    .iter()
                    .zip(frame.bones)
                    .map(|(bone, matrix)| EvaluatedBone {
                        name: bone.name.clone(),
                        matrix: overrides.as_ref().and_then(|bones| bones.get(&bone.name).copied())
                            .unwrap_or_else(|| if rest {
                                Mat4::from_cols_array_2d(&bone.rest)
                            } else {
                                matrix
                            }),
                    })
                    .collect(),
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::Kind;

    fn rig() -> Result<(NativeEngine, Handle)> {
        let mut engine = NativeEngine::new()?;
        let armature = engine.create(Kind::Armature, "Rig")?;
        let object = engine.create_object("Rig", Some(armature))?;
        let root = engine.create_bone(armature, "Root", [0., 0., 0.], [0., 0., 1.], None)?;
        engine.create_bone(armature, "Tip", [0., 0., 1.], [0., 0., 2.], Some(root))?;
        Ok((engine, object))
    }

    #[test]
    fn set_pose_rotation_modes_updates_every_channel() -> Result<()> {
        let (mut engine, object) = rig()?;
        let pose = engine.ensure_object_pose(object)?.unwrap();
        let channels = engine.collection_items(pose, "bones")?;
        assert!(engine.set_pose_rotation_modes(&channels, &[1]).is_err());
        engine.set_pose_rotation_modes(&channels, &[1, 6])?;
        for (channel, mode) in channels.iter().zip([1, 6]) {
            assert_eq!(engine.value(*channel)?.int("rotmode"), mode);
        }
        Ok(())
    }

    #[test]
    fn parity_animation_unposed_rig_is_at_rest() -> Result<()> {
        let (engine, object) = rig()?;
        let before = engine.document().as_bytes().to_vec();
        let pose = engine.evaluated_bone_matrices(object)?;
        assert_eq!(engine.document().as_bytes(), before);
        assert!(pose.world.abs_diff_eq(Mat4::IDENTITY, 1e-6));
        let names: Vec<_> = pose.bones.iter().map(|bone| bone.name.as_str()).collect();
        assert_eq!(names, ["Root", "Tip"]);
        let file = engine.document();
        let armature = file.armatures().next().unwrap();
        for (bone, rest) in pose.bones.iter().zip(&armature.bones) {
            assert!(
                bone.matrix
                    .abs_diff_eq(Mat4::from_cols_array_2d(&rest.rest), 1e-6),
                "{}",
                bone.name
            );
        }
        // The tip stands on the root's tail.
        assert!(
            pose.bones[1]
                .matrix
                .w_axis
                .truncate()
                .abs_diff_eq(glam::Vec3::Z, 1e-6)
        );
        Ok(())
    }

    #[test]
    fn parity_animation_child_of_inverse_persists_for_a_muted_pose_bone() -> Result<()> {
        use serde_json::json;
        let (mut engine, object) = rig()?;
        let pose = engine.ensure_object_pose(object)?.unwrap();
        let bone = engine.collection_items(pose, "bones")?[0];
        let target = engine.create_object("Parent", None)?;
        engine.set_json(target, "location", json!([3., 0., 0.]))?;
        engine.set_json(bone, "location", json!([2., 0., 0.]))?;
        let c = engine.create_constraint(bone, "CHILD_OF", "Parenting")?;
        engine.set_ptr(c, "target", Some(target))?;
        engine.set_json(c, "mute", json!(true))?;
        engine.constraint_child_of_inverse(bone, c, false)?;
        engine.set_json(c, "mute", json!(false))?;
        let bytes = engine.document().as_bytes().to_vec();
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let object = engine.find(crate::dom::Kind::Object, "Rig")?;
        let bone = engine.collection_items(engine.ptr(object, "pose")?.unwrap(), "bones")?[0];
        let c = engine.constraints(bone)?[0];
        let x = |engine: &NativeEngine| -> Result<f32> {
            Ok(engine.evaluated_bone_matrices(object)?.bones[0].matrix.w_axis.x)
        };
        assert!((x(&engine)? - 2.).abs() < 1e-6);
        let target = engine.find(crate::dom::Kind::Object, "Parent")?;
        engine.set_json(target, "location", json!([4., 0., 0.]))?;
        assert!((x(&engine)? - 3.).abs() < 1e-6);
        engine.constraint_child_of_inverse(bone, c, true)?;
        assert!((x(&engine)? - 6.).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn parity_animation_moving_shrinkwrap_pose_round_trip() -> Result<()> {
        use serde_json::json;
        let mut engine = NativeEngine::new()?;
        let armature = engine.create(Kind::Armature, "Rig")?;
        let object = engine.create_object("Rig", Some(armature))?;
        engine.create_bone(armature, "Root", [0., 0., 0.], [0., 1., 0.], None)?;
        let pose = engine.ensure_object_pose(object)?.unwrap();
        let bone = engine.collection_items(pose, "bones")?[0];
        engine.set_json(bone, "location", json!([0.2, 0.3, 1.2]))?;
        engine.mesh_upload("Plane", &[-5., -5., 0., 5., -5., 0., 5., 5., 0., -5., 5., 0.],
            &[0, 1, 2, 3], &[4], false)?;
        let plane = engine.find(Kind::Object, "Plane")?;
        engine.keyframes_insert(plane, "location", &[(1., vec![0., 0., 0.2]), (19., vec![0., 0., 0.8])])?;
        let c = engine.create_constraint(bone, "SHRINKWRAP", "Surface")?;
        engine.set_ptr(c, "target", Some(plane))?;
        engine.set_json(c, "distance", json!(0.11))?;
        engine.keyframes_insert(c, "influence", &[(1., vec![0.45]), (19., vec![0.9])])?;
        engine.frame_set(10)?;
        let bytes = engine.document().as_bytes().to_vec();
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let object = engine.find(Kind::Object, "Rig")?;
        let pose = engine.ptr(object, "pose")?.unwrap();
        let bone = engine.collection_items(pose, "bones")?[0];
        let c = engine.constraints(bone)?[0];
        // Blender 5.3.1, with the same keyed plane and constraint influence.
        for (frame, z) in [(5, 0.783_833_44), (10, 0.801_750_06), (15, 0.861_333_37)] {
            engine.frame_set(frame)?;
            for (mute, expected_z) in [(false, z), (true, 1.2)] {
                engine.set_json(c, "mute", json!(mute))?;
                let m = engine.evaluated_bone_matrices(object)?.bones[0].matrix;
                assert!(m.abs_diff_eq(Mat4::from_translation(glam::Vec3::new(0.2, 0.3, expected_z)), 2e-5),
                    "{frame}, mute={mute}: {m:?}");
            }
        }
        Ok(())
    }

    #[test]
    fn parity_animation_constraint_target_round_trip() -> Result<()> {
        use serde_json::json;
        let (mut engine, rig) = rig()?;
        let owner = engine.create_object("Owner", None)?;
        let first = engine.create_constraint(owner, "LIMIT_SCALE", "Limit")?;
        let armature = engine.create_constraint(owner, "ARMATURE", "Weighted")?;
        let target = engine.create_constraint_target(armature)?;
        engine.set_ptr(target, "target", Some(rig))?;
        engine.set_str(target, "subtarget", "Tip")?;
        engine.set_json(target, "weight", json!(0.375))?;
        engine.move_constraint(owner, 1, 0)?;
        assert_eq!(engine.constraints(owner)?, [armature, first]);
        let bytes = engine.document().as_bytes().to_vec();
        let mut reloaded = NativeEngine::from_bytes(&bytes)?;
        let owner = reloaded.find(Kind::Object, "Owner")?;
        let constraints = reloaded.constraints(owner)?;
        let target = reloaded.collection_items(constraints[0], "targets")?[0];
        assert_eq!(reloaded.get_json(target, "weight")?, json!(0.375));
        assert_eq!(reloaded.get_json(target, "subtarget")?, json!("Tip"));
        assert_eq!(reloaded.ptr(target, "target")?, Some(reloaded.find(Kind::Object, "Rig")?));
        reloaded.remove_constraint(owner, constraints[0])?;
        assert!(reloaded.value(target).is_err());
        assert_eq!(reloaded.constraint_kind(reloaded.constraints(owner)?[0])?, "LIMIT_SCALE");
        Ok(())
    }

    #[test]
    fn pose_bone_assigns_its_rest_bone_to_a_collection() -> Result<()> {
        let (mut engine, object) = rig()?;
        let armature = engine.find(Kind::Armature, "Rig")?;
        let collection = engine.bone_collection_new(armature, "Deform", None)?;
        let tip = engine.find_bone(armature, "Tip")?;
        engine.ensure_object_pose(object)?;
        let channel = engine.find_pose_bone(object, "Tip")?;
        assert!(engine.bone_collection_assign(collection, channel, true)?);
        assert_eq!(engine.bone_collection_items(collection, "bones")?, vec![tip]);
        Ok(())
    }

    #[test]
    fn only_an_armature_object_has_a_pose() -> Result<()> {
        let (mut engine, object) = rig()?;
        let armature = engine.find(Kind::Armature, "Rig")?;
        assert!(engine.evaluated_bone_matrices(armature).is_err());
        let mesh = engine.create(Kind::Mesh, "M")?;
        let plain = engine.create_object("Plain", Some(mesh))?;
        assert!(engine.evaluated_bone_matrices(plain).is_err());
        assert!(engine.evaluated_bone_matrices(object).is_ok());
        Ok(())
    }

    #[test]
    fn armature_put_converts_replaces_and_cleans_pose_channels() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("ActorRig", None)?;
        let specs = [
            frame_data::BoneSpec {
                name: "Root".into(),
                parent: None,
                head: [0., 0., 0.],
                tail: [0., 0., 1.],
                roll: 0.5,
            },
            frame_data::BoneSpec {
                name: "Tip".into(),
                parent: Some(0),
                head: [0., 0., 1.],
                tail: [0., 0., 2.],
                roll: -0.25,
            },
        ];
        engine.armature_put(object.old(), &specs)?;
        let pose = engine.evaluated_bone_matrices_at(object.old(), 12.5)?;
        assert_eq!(
            pose.bones.iter().map(|b| b.name.as_str()).collect::<Vec<_>>(),
            ["Root", "Tip"]
        );
        assert!(pose.bones.iter().all(|b| b.matrix.is_finite()));
        engine.keyframe_insert(object, "pose.bones[\"Root\"].location", -1, Some(5.0))?;
        fn key_count(engine: &NativeEngine) -> usize {
            engine
                .document()
                .actions()
                .map(|a| {
                    a.all_fcurves()
                        .filter(|c| c.rna_path == "pose.bones[\"Root\"].location")
                        .count()
                })
                .sum()
        }
        assert!(key_count(&engine) > 0);
        engine.armature_put(object.old(), &specs)?;
        assert!(key_count(&engine) > 0);
        engine.armature_put(object.old(), &specs[..1])?;
        let file = engine.document();
        let value = file.get(object.old()).unwrap();
        let names: Vec<_> = value
            .follow("pose")
            .unwrap()
            .list("chanbase")
            .map(|channel| channel.string("name").to_owned())
            .collect();
        assert_eq!(names, ["Root"]);
        let armature_old = value.ptr("data");
        let armature = file.armatures().find(|a| a.old == armature_old).unwrap();
        assert_eq!(armature.bones.len(), 1);
        Ok(())
    }

    #[test]
    fn actor_bone_override_replaces_evaluated_matrices() -> Result<()> {
        let (mut engine, object) = rig()?;
        let matrix = Mat4::from_rotation_z(0.4) * Mat4::from_translation(glam::Vec3::new(1., 2., 3.));
        engine.set_actor_bones(
            object,
            &[(
                "Root".into(),
                frame_data::mat4_to_row3x4(matrix),
            )],
        )?;
        let pose = engine.evaluated_bone_matrices_at(object.old(), 3.5)?;
        assert!(pose.bones[0].matrix.abs_diff_eq(matrix, 1e-5));
        let restored = frame_data::mat4_from_row3x4(frame_data::mat4_to_row3x4(matrix));
        assert!(restored.abs_diff_eq(matrix, 1e-5));
        let mut mirrored = frame_data::BoneMatrices::new();
        mirrored.insert("Root".into(), matrix);
        engine.set_pose_channel_matrices(object, &mirrored)?;
        {
            let file = engine.document();
            let channel = file
                .get(object.old())
                .unwrap()
                .follow("pose")
                .unwrap()
                .list("chanbase")
                .next()
                .unwrap();
            assert_eq!(channel.floats::<16>("pose_mat"), matrix.to_cols_array());
        }
        engine.clear_actor_bones(object)?;
        let pose = engine.evaluated_bone_matrices_at(object.old(), 3.5)?;
        assert!(!pose.bones[0].matrix.abs_diff_eq(matrix, 1e-3));
        Ok(())
    }
}
