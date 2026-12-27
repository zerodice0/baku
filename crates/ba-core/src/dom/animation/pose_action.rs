//! Pose application samples an action without changing its binding or the scene time.

use super::{
    Handle, Key, NativeEngine, Result, RnaStep, ShimError, custom_property_key, parse_rna_steps,
};
use ba_anim::armature::Transform;
use glam::{Mat4, Quat, Vec3};
use serde_json::{Value, json};
use ba_blend::rig::{Action, ActionSlot};
use std::collections::{BTreeMap, HashSet};

const FCURVE_MUTED_OR_DISABLED: i32 = (1 << 4) | (1 << 10);
const ACTION_GROUP_MUTED: i64 = 1 << 4;
const POSE_SELECTED: i64 = 1 << 6;

fn rotation_mode(path: &str) -> Option<i32> {
    match path {
        "rotation_axis_angle" => Some(-1),
        "rotation_quaternion" => Some(0),
        "rotation_euler" => Some(1),
        _ => None,
    }
}

fn rotation_matrix(source: i32, values: &[f32]) -> Result<Mat4> {
    let mut transform = Transform {
        rotation_mode: source,
        ..Transform::default()
    };
    match (source, values) {
        (-1, [angle, x, y, z]) => {
            transform.angle = *angle;
            transform.axis = Vec3::new(*x, *y, *z);
        }
        (0, [w, x, y, z]) => transform.rotation_quaternion = Quat::from_xyzw(*x, *y, *z, *w),
        (1, [x, y, z]) => transform.rotation_euler = Vec3::new(*x, *y, *z),
        _ => return Err(ShimError::invalid("invalid action rotation channels")),
    }
    transform.matrix().map_err(|error| ShimError::value(error.to_string()))
}

fn rotation_json(matrix: &Mat4, mode: i32) -> Result<(&'static str, Value)> {
    let (_, _, euler, quat, (axis, angle)) = crate::dom::properties::decompose_matrix(matrix, mode)?;
    Ok(match mode {
        -1 => (
            "rotation_axis_angle",
            json!([angle, axis[0], axis[1], axis[2]]),
        ),
        0 => (
            "rotation_quaternion",
            json!([quat.w, quat.x, quat.y, quat.z]),
        ),
        _ => ("rotation_euler", json!(euler)),
    })
}

fn sample_components(current: &mut Value, samples: &[(i32, f32)], factor: f32) {
    for &(index, value) in samples {
        let Ok(index) = usize::try_from(index) else {
            continue;
        };
        let component = match current {
            Value::Array(items) => items.get_mut(index),
            _ if index == 0 => Some(&mut *current),
            _ => None,
        };
        if let Some(component) = component {
            let base = component.as_f64().map(|v| v as f32).or_else(|| component.as_bool().map(|v| u8::from(v) as f32));
            let Some(base) = base else { continue; };
            let value = base + (value - base) * factor;
            *component = match component {
                Value::Bool(_) => json!(value.round() >= 1.),
                Value::Number(number) if number.is_i64() => json!(value.round() as i64),
                Value::Number(number) if number.is_u64() => json!(value.round() as u64),
                Value::Number(_) => json!(value),
                _ => continue,
            };
        }
    }
}

pub(crate) fn best_slot<'a>(action: &'a Action, owner_name: &str) -> Option<&'a ActionSlot> {
    let owner_name = format!("OB{owner_name}");
    action.slot_named(&owner_name)
        .filter(|slot| slot.idtype == 0 || slot.idtype == i16::from_le_bytes(*b"OB"))
        .or_else(|| action.slots.first())
}

fn pose_name(path: &str) -> Option<String> {
    let steps = parse_rna_steps(path).ok()?;
    match steps.as_slice() {
        [RnaStep::Field(pose), RnaStep::Field(bones), RnaStep::Key(name), ..] if pose == "pose" && bones == "bones" => Some(name.clone()),
        _ => None,
    }
}

fn sample_array<const N: usize>(value: &Value) -> [f32; N] {
    std::array::from_fn(|i| value.get(i).and_then(Value::as_f64).unwrap_or_default() as f32)
}

fn slerp(a: Quat, mut b: Quat, t: f32) -> Quat {
    let mut dot = a.dot(b);
    if dot < 0. { b = -b; dot = -dot; }
    if dot >= 0.999_99 { return a * (1. - t) + b * t; }
    let angle = dot.acos();
    (a * ((1. - t) * angle).sin() + b * (t * angle).sin()) * angle.sin().recip()
}

pub fn decode_pose_action(raw: ba_blend::Value<'_>) -> Option<Action> {
    let mut action = ba_blend::rig::action(raw)?;
    for curve in action.layers.iter_mut().flat_map(|layer| &mut layer.strips)
        .flat_map(|strip| &mut strip.channelbags).flat_map(|bag| &mut bag.fcurves)
    {
        if raw.get(curve.old).and_then(|v| v.follow("grp")).is_some_and(|g| g.int("flag") & ACTION_GROUP_MUTED != 0) {
            curve.flag |= FCURVE_MUTED_OR_DISABLED;
        }
    }
    Some(action)
}

type Samples = BTreeMap<String, Vec<(i32, f32)>>;

fn mirrored_samples(e: &NativeEngine, owner: Handle, mut source: Samples) -> Result<Samples> {
    let Some(arm) = e.ptr(owner, "data")? else { return Ok(source); };
    let mut bones = BTreeMap::new();
    for bone in e.bones(arm)? {
        let raw = e.value(bone)?;
        bones.insert(raw.string("name"), (Mat4::from_cols_array(&raw.floats("arm_mat")), raw.int("flag") & 16 != 0));
    }
    let pose = e.value(owner)?.follow("pose");
    let reflect = Mat4::from_scale(Vec3::new(-1., 1., 1.));
    for channel in pose.into_iter().flat_map(|pose| pose.list("chanbase")) {
        let name = channel.string("name");
        let Some(&(rest, connected)) = bones.get(name) else { continue; };
        let opposite = super::super::apimesh::flip_side(name);
        let dst = bones.get(opposite.as_str()).filter(|_| opposite != name);
        let frame = dst.map_or(rest, |(m, _)| *m);
        let prefix = format!("pose.bones[{}].", json!(name));
        let names = ["location", "scale", "rotation_quaternion", "rotation_euler", "rotation_axis_angle"];
        let mode = channel.int("rotmode") as i32;
        if !names.iter().any(|p| source.contains_key(&format!("{prefix}{p}"))) { continue; }
        let mut loc = channel.floats::<3>("loc");
        let mut scale = channel.floats::<3>(if channel.field("scale").is_some() { "scale" } else { "size" });
        let mut eul = channel.floats::<3>("eul");
        let mut quat = channel.floats::<4>("quat");
        let [x, y, z] = channel.floats::<3>("rotAxis");
        let mut aa = [channel.float("rotAngle"), x, y, z];
        for (property, values) in names.into_iter().zip([loc.as_mut_slice(), scale.as_mut_slice(), quat.as_mut_slice(), eul.as_mut_slice(), aa.as_mut_slice()]) {
            if let Some(samples) = source.get(&format!("{prefix}{property}")) {
                for &(i, value) in samples { if let Some(x) = values.get_mut(i as usize) { *x = value; } }
            }
        }
        let mut transform = Transform {
            location: if connected { Vec3::ZERO } else { loc.into() },
            scale: scale.into(),
            rotation_mode: mode,
            rotation_euler: eul.into(),
            rotation_quaternion: Quat::from_xyzw(quat[1], quat[2], quat[3], quat[0]),
            axis: Vec3::new(aa[1], aa[2], aa[3]),
            angle: aa[0],
            ..Transform::default()
        }.matrix().map_err(|err| ShimError::value(err.to_string()))?;
        transform = frame.inverse() * reflect * rest * transform * reflect;
        if dst.is_none() && rest.x_axis.x.abs() <= 1e-6 { transform = Mat4::from_scale(Vec3::new(-1.,1.,-1.)) * transform; }
        let (loc, scale, eul, quat, (axis, angle)) = crate::dom::properties::decompose_matrix(&transform, mode)?;
        let quat = [quat.w, quat.x, quat.y, quat.z];
        let aa = [angle, axis[0], axis[1], axis[2]];
        for (property, values) in names.into_iter().zip([loc.as_slice(),scale.as_slice(),quat.as_slice(),eul.as_slice(),aa.as_slice()]) {
            if rotation_mode(property).is_some_and(|r| r != mode && !(r > 0 && mode > 0)) { continue; }
            if let Some(samples) = source.get_mut(&format!("{prefix}{property}")) {
                for (i, value) in samples { if let Some(&x) = values.get(*i as usize) { *value = x; } }
            }
        }
    }
    Ok(source.into_iter().map(|(path, values)| {
        let new_path = pose_name(&path).map_or_else(|| path.clone(), |name| {
            let prefix = format!("pose.bones[{}]", json!(name));
            path.strip_prefix(&prefix).map_or_else(|| path.clone(), |rest| {
                format!("pose.bones[{}]{rest}", json!(super::super::apimesh::flip_side(&name)))
            })
        });
        (new_path, values)
    }).collect())
}

pub(crate) struct PoseChannelBackup {
    channel: Handle,
    fields: Vec<(String, Vec<u8>)>,
    properties: Vec<(String, serde_json::Value)>,
}

impl NativeEngine {
    /// `Pose.apply_pose_from_action` (`factor` 1) and `Pose.blend_pose_from_action`: onto the
    /// selected bones, or every bone when none is selected.
    pub fn apply_pose_from_action(
        &mut self,
        pose: Handle,
        action: Handle,
        time: f32,
        factor: f32,
    ) -> Result<()> {
        if !time.is_finite() {
            return Err(ShimError::value("evaluation_time must be finite"));
        }
        let value = self.value(pose)?;
        if value.ty() != "bPose" {
            return Err(ShimError::value("expected a Pose"));
        }
        let owner = self.handle(Key::id(pose.owner()))?;
        self.writable(owner)?;
        let action = decode_pose_action(self.value(action)?).ok_or_else(|| ShimError::value("expected an Action"))?;
        let mask = value.list("chanbase").any(|ch| ch.int("flag") & POSE_SELECTED != 0);
        self.apply_pose_action(owner, &action, time, factor, mask, false).map(|_| ())
    }

    /// `BKE_pose_backup_create_on_object`: copy every channel the Action's best slot animates.
    pub fn pose_backup_create(&mut self, pose: Handle, action: Handle) -> Result<()> {
        let value = self.value(pose)?;
        if value.ty() != "bPose" {
            return Err(ShimError::value("expected a Pose"));
        }
        let owner = self.handle(Key::id(pose.owner()))?;
        let action = decode_pose_action(self.value(action)?).ok_or_else(|| ShimError::value("expected an Action"))?;
        let mut bones = HashSet::new();
        if let Some(slot) = best_slot(&action, self.value(owner)?.id_name()) {
            for curve in action.slot_fcurves(slot.handle) {
                if let Some(name) = curve.path().strip_prefix("pose.bones[")
                    .and_then(|rest| serde_json::Deserializer::from_str(rest).into_iter::<String>().next())
                    .and_then(|name| name.ok())
                {
                    bones.insert(name);
                }
            }
        }
        let mut channels = Vec::new();
        let dna = value.file().dna();
        for channel in value.list("chanbase") {
            if !bones.contains(channel.string("name")) {
                continue;
            }
            let layout = dna.find(channel.ty()).and_then(|sdna| dna.structure(sdna))
                .ok_or_else(|| ShimError::missing("bPoseChannel layout"))?;
            let fields = layout.fields.iter()
                .filter(|field| !field.pointer)
                .filter_map(|field| {
                    let name = dna.field_name(field);
                    let name = &name[..name.find('[').unwrap_or(name.len())];
                    let member = channel.field(name)?;
                    (member.ty() != "ListBase").then(|| (name.to_owned(), member.bytes().to_vec()))
                })
                .collect();
            let properties = match channel.follow("prop") {
                Some(root) => root.list("data.group")
                    .filter_map(|p| Some((p.string("name").to_owned(), crate::dom::custom::prop_to_json(p, 0).ok()?)))
                    .collect(),
                None => Vec::new(),
            };
            let handle = self.handle(Key::data(pose.owner(), channel.old()))?;
            channels.push(PoseChannelBackup { channel: handle, fields, properties });
        }
        self.pose_backups.insert(owner, std::sync::Arc::new(channels));
        Ok(())
    }

    /// Returns false when the object has no backup.
    pub fn pose_backup_restore(&mut self, pose: Handle) -> Result<bool> {
        let owner = self.handle(Key::id(pose.owner()))?;
        let Some(channels) = self.pose_backups.get(&owner).cloned() else { return Ok(false) };
        self.writable(owner)?;
        self.transaction(|engine| {
            for backup in channels.iter() {
                if engine.value(backup.channel).is_err() {
                    continue;
                }
                engine.edit(|e| {
                    for (name, bytes) in &backup.fields {
                        e.field(backup.channel.key, name)?.copy_from_slice(bytes);
                    }
                    Ok(())
                })?;
                // `IDP_SyncGroupValues`: only properties the channel still has.
                for (name, value) in &backup.properties {
                    if engine.idprop_get(backup.channel, name).is_ok() {
                        engine.idprop_set(backup.channel, name, value.clone())?;
                    }
                }
            }
            Ok(())
        })?;
        Ok(true)
    }

    pub fn pose_backup_clear(&mut self, pose: Handle) -> Result<()> {
        let owner = self.handle(Key::id(pose.owner()))?;
        self.pose_backups.remove(&owner);
        Ok(())
    }

    pub fn apply_pose_action(
        &mut self, owner: Handle, action: &Action, time: f32, factor: f32, mask: bool, flipped: bool,
    ) -> Result<HashSet<Handle>> {
        self.writable(owner)?;
        let raw = self.value(owner)?;
        let Some(slot) = best_slot(action, raw.id_name()) else { return Ok(HashSet::new()); };
        let mut samples = Samples::new();
        for curve in action.slot_fcurves(slot.handle) {
            if curve.flag & FCURVE_MUTED_OR_DISABLED != 0 || !ba_anim::fcurve::can_evaluate(curve) { continue; }
            let value = ba_anim::fcurve::evaluate(curve, time)
                .map_err(|error| ShimError::value(error.to_string()))?;
            samples
                .entry(curve.path().to_owned())
                .or_default()
                .push((curve.array_index, value));
        }

        if flipped { samples = mirrored_samples(self, owner, samples)?; }
        self.apply_pose_samples(owner, samples, factor, mask, true)
    }

    /// Freeze the active object's current animation channels in the temporary
    /// preview document, before overlaying the asset Action at time zero.
    /// The caller restores the preview checkpoint after rendering.
    pub fn apply_action_preview_pose(&mut self, owner: Handle, source: Handle) -> Result<bool> {
        self.writable(owner)?;
        let Some(action) = decode_pose_action(self.value(source)?).filter(|action| !action.slots.is_empty()) else {
            return Ok(false);
        };
        let record = self.value(owner)?;
        let time = self.frame() as f32 + self.subframe();
        let animation = crate::blend_bridge::eval_owner_channels(self.document(), record, time);
        self.transaction(|engine| {
            if let Some((mut values, drivers)) = animation {
                // The preview writes the evaluated values as a temporary pose.
                // Detach first so the driver lock does not reject those writes.
                engine.edit(|edit| edit.ptr(owner.key, "adt", 0))?;
                values.extend(drivers);
                let mut samples = Samples::new();
                for ((path, index), value) in values {
                    samples.entry(path).or_default().push((index, value));
                }
                engine.apply_pose_samples(owner, samples, 1., false, false)?;
            }
            engine.apply_pose_action(owner, &action, 0., 1., false, false)?;
            Ok(true)
        })
    }

    fn apply_pose_samples(&mut self, owner: Handle, samples: Samples, factor: f32, mask: bool,
        convert_rotation: bool,
    ) -> Result<HashSet<Handle>> {
        let mut writes = Vec::with_capacity(samples.len());
        let mut touched = HashSet::new();
        for (path, samples) in samples {
            // Blender skips channels whose paths cannot resolve on the destination.
            let Ok((target, property)) = self.resolve_record(owner, &path) else { continue; };
            let data = self.value(target)?;
            if data.ty() == "bPoseChannel" {
                if mask && data.int("flag") & POSE_SELECTED == 0 { continue; }
                touched.insert(target);
            }
            if factor == 0. { continue; }
            let custom = custom_property_key(&property);
            let Ok(mut value) = (match &custom {
                Some(key) => self.idprop_get(target, key),
                None => self.get_json(target, &property),
            }) else {
                continue;
            };
            let mut property = property;
            if convert_rotation && matches!(data.ty(), "bPoseChannel" | "Object")
                && let Some(source) = rotation_mode(&property)
            {
                let mode = data.int("rotmode") as i32;
                if mode != source && !(mode > 0 && source > 0) {
                    let mut angles = match source {
                        0 => [1., 0., 0., 0.],
                        _ => [0.; 4],
                    };
                    for (index, value) in samples {
                        if let Some(component) = angles.get_mut(index as usize) {
                            *component = value;
                        }
                    }
                    let matrix = rotation_matrix(source, &angles[..if source > 0 { 3 } else { 4 }])?;
                    let (field, _) = rotation_json(&Mat4::IDENTITY, mode)?;
                    let current = self.get_json(target, field)?;
                    let a = if mode > 0 { rotation_matrix(mode, &sample_array::<3>(&current))? }
                        else { rotation_matrix(mode, &sample_array::<4>(&current))? };
                    let rotation = slerp(Quat::from_mat4(&a), Quat::from_mat4(&matrix), factor).normalize();
                    let (_, converted) = rotation_json(&Mat4::from_quat(rotation), mode)?;
                    property = field.into();
                    value = converted;
                } else if source == 0 {
                    let mut components = [1., 0., 0., 0.];
                    for &(index, sample) in &samples {
                        if let Some(component) = components.get_mut(index as usize) {
                            *component = sample;
                        }
                    }
                    if samples.len() < 4 {
                        let norm = components.iter().map(|x| x * x).sum::<f32>().sqrt();
                        components = if norm > 0. {
                            components.map(|component| component / norm)
                        } else {
                            [0., 1., 0., 0.]
                        };
                    }
                    let [w, x, y, z] = sample_array(&value);
                    let [q, i, j, k] = components;
                    let result = slerp(Quat::from_xyzw(x,y,z,w), Quat::from_xyzw(i,j,k,q), factor);
                    value = json!([result.w,result.x,result.y,result.z]);
                } else {
                    sample_components(&mut value, &samples, factor);
                }
            } else {
                sample_components(&mut value, &samples, factor);
            }
            writes.push((target, property, custom, value));
        }
        if writes.is_empty() { return Ok(touched); }
        // Batch the common pose channel writes into one edit instead of
        // creating one delta transaction per property.
        let mut simple = Vec::new();
        let mut other = Vec::new();
        for (target, property, custom, value) in writes {
            let field_len = if custom.is_none() && self.value(target)?.ty() == "bPoseChannel" {
                match property.as_str() {
                    "location" => Some(("loc", 3)),
                    "rotation_euler" => Some(("eul", 3)),
                    "rotation_quaternion" => Some(("quat", 4)),
                    "scale" => Some(("size", 3)),
                    _ => None,
                }
            } else { None };
            if let Some((field, len)) = field_len {
                if let Some(items) = value.as_array() {
                    let mut values = Vec::with_capacity(len);
                    for index in 0..len {
                        let Some(number) = items.get(index).and_then(Value::as_f64) else { break; };
                        values.push(number as f32);
                    }
                    if values.len() == len {
                        self.check_driven_indexed(target, &property, None)?;
                        simple.push((target.key, field, values));
                        continue;
                    }
                }
            }
            other.push((target, property, custom, value));
        }
        self.transaction(|engine| {
            engine.defer_evaluation(|engine| {
                if !simple.is_empty() {
                    engine.edit(|edit| {
                        for (key, field, values) in &simple {
                            edit.floats(*key, field, values)?;
                        }
                        Ok(())
                    })?;
                }
                for (target, property, custom, value) in other {
                    if let Some(key) = custom {
                        engine.idprop_set(target, &key, value)?;
                    } else {
                        engine.set_json(target, &property, value)?;
                    }
                }
                Ok(())
            })
        })?;
        Ok(touched)
    }
}
