use super::*;
use crate::dom::properties::decompose_matrix;
use ba_anim::rig::Rig;
use glam::Mat4;
use std::collections::BTreeMap;

#[path = "animation_world_clipboard.rs"]
mod world_clipboard;
pub(in crate::dom) use world_clipboard::WorldClipboard;

/// Blender's bake adds points and sets only their coordinates and LINEAR interpolation: the
/// handles stay at the origin.
fn reset_baked_keys(e: &mut Edit<'_>, curves: &[Handle]) -> Result<()> {
    let layout = bez_layout(e.file)?;
    let endian = e.file.header().endian;
    for curve in curves {
        let raw = e.value(curve.key)?;
        if raw.string(fcurve_path_field(raw.file())?).ends_with("\"]") {
            continue;
        }
        let total = raw.int("totvert").max(0) as usize;
        let points = Key::data(curve.owner(), raw.ptr("bezt"));
        if total == 0 { continue; }
        for row in e.bytes_mut(points)?.chunks_exact_mut(layout.size).take(total) {
            for axis in [0, 1, 6, 7] {
                put_f32(row, layout.vec.offset + axis * 4, 0., endian)?;
            }
            put_optional_uint(row, 0, layout.ipo, 1, endian)?;
        }
    }
    Ok(())
}

fn from_json(value: serde_json::Value) -> Result<Mat4> {
    let m: [f32; 16] = serde_json::from_value(value)?;
    Ok(Mat4::from_cols_array(&m))
}

fn inverse(matrix: Mat4) -> Result<Mat4> {
    if matrix.determinant().abs() <= 1e-20 || !matrix.is_finite() {
        return Err(ShimError::value(
            "visual bake requires an invertible parent transform",
        ));
    }
    Ok(matrix.inverse())
}

fn rotation_path(mode: i32) -> &'static str {
    match mode {
        0 => "rotation_quaternion",
        -1 => "rotation_axis_angle",
        _ => "rotation_euler",
    }
}

fn visual_channels(matrix: Mat4, mode: i32) -> Result<[(&'static str, Vec<f32>); 3]> {
    let (translation, scale, euler, q, (axis, angle)) = decompose_matrix(&matrix, mode)?;
    let rotation = match mode {
        0 => vec![q.w, q.x, q.y, q.z],
        -1 => vec![angle, axis[0], axis[1], axis[2]],
        _ => euler.to_vec(),
    };
    Ok([
        ("location", translation.to_vec()),
        (rotation_path(mode), rotation),
        ("scale", scale.to_vec()),
    ])
}

fn adjust_rotation(path: &str, previous: &[f32], value: &mut [f32]) {
    if path == "rotation_quaternion" {
        if previous
            .iter()
            .zip(value.iter())
            .map(|(a, b)| a * b)
            .sum::<f32>()
            < 0.0
        {
            for x in value {
                *x = -*x;
            }
        }
    } else if path == "rotation_euler" {
        let period = std::f32::consts::TAU;
        for (old, new) in previous.iter().zip(value) {
            *new += ((*old - *new) / period).round() * period;
        }
    }
}

struct BakeSubject {
    handle: Handle,
    bone: Option<usize>,
    mode: i32,
    channels: BTreeMap<String, Vec<(f64, Vec<f32>)>>,
}

impl BakeSubject {
    fn add(&mut self, path: &str, frame: i32, mut value: Vec<f32>) {
        let channel = self.channels.entry(path.to_owned()).or_default();
        if let Some((_, previous)) = channel.last() {
            adjust_rotation(path, previous, &mut value);
        }
        channel.push((f64::from(frame), value));
    }
}

impl NativeEngine {
    /// Insert the available transform channels of the selected object or pose bone.
    pub fn native_anim_keying_set(
        &mut self,
        objects: &[Handle],
        pose: bool,
        kind: &str,
        editor: bool,
    ) -> Result<bool> {
        let use_channel = |names: &[&str]| names.contains(&kind);
        let loc = use_channel(&[
            "DEFAULT",
            "Location",
            "BUILTIN_KSI_Location",
            "LocRotScale",
            "BUILTIN_KSI_LocRotScale",
            "Location & Rotation",
            "BUILTIN_KSI_LocRot",
        ]);
        let rot = use_channel(&[
            "DEFAULT",
            "Rotation",
            "BUILTIN_KSI_Rotation",
            "LocRotScale",
            "BUILTIN_KSI_LocRotScale",
            "Location & Rotation",
            "BUILTIN_KSI_LocRot",
        ]);
        let scale = use_channel(&[
            "DEFAULT",
            "Scaling",
            "BUILTIN_KSI_Scaling",
            "LocRotScale",
            "BUILTIN_KSI_LocRotScale",
        ]);
        if !loc && !rot && !scale {
            return Err(ShimError::unsupported(format!(
                "animation keying set '{kind}'"
            )));
        }
        let mut any = false;
        let frame = Some(f64::from(self.frame()) + f64::from(self.subframe()));
        for &ob in objects {
            let subjects = if pose {
                let Some(pose) = self.ptr(ob, "pose")? else {
                    continue;
                };
                self.collection_items(pose, "bones")?
                    .into_iter()
                    .filter(|&h| self.value(h).is_ok_and(|v| v.int("flag") & (1 << 6) != 0))
                    .collect()
            } else {
                vec![ob]
            };
            for h in subjects {
                let mode = self.value(h)?.int("rotmode") as i32;
                for (write, path) in [
                    (loc, "location"),
                    (rot, rotation_path(mode)),
                    (scale, "scale"),
                ] {
                    if write {
                        any |= self.keyframe_insert_in_group(h, path, -1, frame, (editor && !pose).then_some("Object Transforms"), editor)?;
                    }
                }
            }
        }
        Ok(any)
    }

    pub fn native_absolute_keying_set(&mut self, scene: Handle, name: &str) -> Result<Option<bool>> {
        self.native_apply_absolute_keying_set(scene, name, true)
    }

    pub fn native_apply_absolute_keying_set(&mut self, scene: Handle, name: &str, insert: bool) -> Result<Option<bool>> {
        let raw = self.value(scene)?;
        let active = raw.int("active_keyingset");
        let set = if name == "__ACTIVE__" {
            if active < 1 { return Ok(None); }
            raw.list("keyingsets").nth(active as usize - 1)
        } else {
            raw.list("keyingsets").find(|set| set.string("idname") == name)
        };
        let Some(set) = set else { return Ok(None); };
        if set.int("flag") & 2 == 0 || insert && set.int("keyingflag") != 0 {
            return Err(ShimError::unsupported(format!("type={name:?}: non-absolute or configured keying set")));
        }
        let mut paths = Vec::new();
        for path in set.list("paths") {
            let id = path.ptr("id");
            if id == 0 { continue; }
            if insert && path.int("keyingflag") != 0 {
                return Err(ShimError::unsupported(format!("type={name:?}: configured keying set path")));
            }
            let index = if path.int("flag") & 1 != 0 { -1 } else { path.int("array_index") as i32 };
            let rna_path = path.data("rna_path").and_then(|bytes| bytes.split(|&b| b == 0).next())
                .and_then(|bytes| std::str::from_utf8(bytes).ok())
                .ok_or_else(|| ShimError::value(format!("type={name:?}: invalid RNA path")))?;
            let group = match path.int("groupmode") {
                0 => Some(path.string("group")),
                2 => Some(set.string("name")),
                _ => None,
            };
            paths.push((self.handle(Key::id(id))?, rna_path.to_owned(), index, group.map(str::to_owned)));
        }
        let frame = Some(f64::from(self.frame()) + f64::from(self.subframe()));
        let mut changed = false;
        for (id, path, index, group) in &paths {
            changed |= if insert {
                self.keyframe_insert_in_group(*id, path, *index, frame, group.as_deref(), true)?
            } else {
                self.keyframe_delete(*id, path, *index, frame)?
            };
        }
        Ok(Some(changed))
    }

    /// Sample the shared scene evaluator first, then write the sampled channels as ordinary action keys.
    pub fn native_nla_bake(
        &mut self,
        objects: &[Handle],
        range: [i32; 3],
        flags: u32,
        channels: u32,
    ) -> Result<bool> {
        let [start, end, step] = range;
        if start > end
            || step < 1
            || (i64::from(end) - i64::from(start)) / i64::from(step) > 100_000
        {
            return Err(ShimError::range("invalid NLA bake range"));
        }
        let bake_object = flags & 1 != 0;
        let bake_pose = flags & 2 != 0;
        let only_bones = flags & 4 != 0;
        let visual = flags & 8 != 0;
        let clear_constraints = flags & 16 != 0;
        let clear_parents = flags & 32 != 0;
        let current = flags & 64 != 0;
        let clean = flags & 128 != 0;
        if clear_parents && !visual && bake_object {
            return Err(ShimError::unsupported(
                "clearing parents during NLA bake requires visual_keying",
            ));
        }
        let original = (self.frame(), self.subframe());
        let mut seek = visual || bake_pose;
        let mut plan = Vec::new();
        for &object in objects {
            let raw = self.value(object)?;
            let mut subjects = Vec::new();
            if bake_object
                && (raw.int("partype") & 15 != 0)
                && raw.ptr("parent") != 0
                && (visual || clear_parents)
            {
                return Err(ShimError::unsupported(
                    "visual baking for bone or vertex parent attachments",
                ));
            }
            if bake_object {
                subjects.push(BakeSubject {
                    handle: object,
                    bone: None,
                    mode: raw.int("rotmode") as i32,
                    channels: BTreeMap::new(),
                });
            }
            let rig = if bake_pose && let Some(pose) = self.ptr(object, "pose")? {
                let rig = Rig::read(self.document(), raw.id_name(), &[])
                    .map_err(|e| ShimError::unsupported(e.to_string()))?;
                for handle in self.collection_items(pose, "bones")? {
                    let v = self.value(handle)?;
                    if only_bones && v.int("flag") & (1 << 6) == 0 {
                        continue;
                    }
                    if channels & 8 != 0 && v.follow("bone").is_some_and(|b| b.int("segments") > 1)
                    {
                        return Err(ShimError::unsupported("B-Bone shape channel baking"));
                    }
                    let index = *rig
                        .pose()
                        .names()
                        .get(v.string("name"))
                        .ok_or_else(|| ShimError::missing("pose bake bone"))?;
                    subjects.push(BakeSubject {
                        handle,
                        bone: Some(index),
                        mode: v.int("rotmode") as i32,
                        channels: BTreeMap::new(),
                    });
                }
                Some(rig)
            } else {
                None
            };
            if !subjects.is_empty() {
                seek |= raw.follow("adt").is_some_and(|ad| ad.ptr("drivers.first") != 0);
                plan.push((object, subjects, rig, ba_blend::rig::anim_data(raw)));
            }
        }
        if plan.is_empty() || channels == 0 {
            return Ok(false);
        }
        let actions = self.document().actions().collect::<Vec<_>>();
        let result: Result<()> = (|| {
            for frame in (start..=end).step_by(step as usize) {
                // Raw object channels below use the Action/NLA sampler with an
                // explicit time. Only visual, pose and driven property reads
                // need the full scene to advance to the frame.
                if seek {
                    self.frame_set(frame)?;
                    self.flush_deferred_eval()?;
                }
                for (object, subjects, rig, data) in &mut plan {
                    let pose = if visual && subjects.iter().any(|s| s.bone.is_some()) {
                        self.evaluated_bone_matrices(*object)?
                            .bones
                            .into_iter()
                            .map(|bone| bone.matrix)
                            .collect::<Vec<_>>()
                    } else {
                        Vec::new()
                    };
                    let parent = if visual && !clear_parents {
                        self.ptr(*object, "parent")?
                    } else {
                        None
                    };
                    let mut raw_channels = Vec::with_capacity(subjects.len());
                    let mut base = ba_anim::action::Values::new();
                    for subject in subjects.iter() {
                        let prefix = if subject.bone.is_some() {
                            let bone = self.value(subject.handle)?;
                            format!("pose.bones[\"{}\"].", escape_rna_name(bone.string("name")))
                        } else {
                            String::new()
                        };
                        let mut values = Vec::new();
                        if !visual {
                            for (i, path) in ["location", rotation_path(subject.mode), "scale"]
                                .into_iter()
                                .enumerate()
                            {
                                if channels & (1 << i) != 0 {
                                    values.push((
                                        path.to_owned(),
                                        self.property_values(subject.handle, path)?,
                                    ));
                                }
                            }
                        }
                        if channels & 16 != 0 {
                            for name in self.idprop_keys(subject.handle)? {
                                if let Ok(value) =
                                    json_components(&self.idprop_get(subject.handle, &name)?)
                                    && !value.is_empty()
                                {
                                    values
                                        .push((format!("[\"{}\"]", escape_rna_name(&name)), value));
                                }
                            }
                        }
                        for (path, value) in &values {
                            let rna = if path.starts_with('[') {
                                format!("{}{path}", prefix.trim_end_matches('.'))
                            } else {
                                format!("{prefix}{path}")
                            };
                            for (i, &v) in value.iter().enumerate() {
                                base.insert((rna.clone(), i as i32), v);
                            }
                        }
                        raw_channels.push((prefix, values));
                    }
                    let sampled = if base.is_empty() {
                        ba_anim::action::Values::new()
                    } else if let Some(data) = data {
                        let mut warnings = Vec::new();
                        let values = ba_anim::action::evaluate_with_warnings(
                            data,
                            &actions,
                            frame as f32,
                            &base,
                            &Default::default(),
                            &mut warnings,
                        )?;
                        if let Some(warning) = warnings.first() {
                            return Err(ShimError::unsupported(warning.clone()));
                        }
                        values
                    } else {
                        ba_anim::action::Values::new()
                    };
                    for (subject, (prefix, raw_values)) in subjects.iter_mut().zip(raw_channels) {
                        let matrix = if visual {
                            if let Some(index) = subject.bone {
                                Some(
                                    rig.as_ref()
                                        .unwrap()
                                        .pose()
                                        .bone_local(index, &pose, pose[index])
                                        .map_err(|e| ShimError::value(e.to_string()))?,
                                )
                            } else {
                                let world = from_json(self.get_json(*object, "matrix_world")?)?;
                                if let Some(parent) = parent {
                                    let parent_inv = self.value(*object)?.floats::<16>("parentinv");
                                    let parent = from_json(self.get_json(parent, "matrix_world")?)?;
                                    let parent_inv = if parent_inv == [0.; 16] {
                                        Mat4::IDENTITY
                                    } else {
                                        Mat4::from_cols_array(&parent_inv)
                                    };
                                    Some(inverse(parent * parent_inv)? * world)
                                } else {
                                    Some(world)
                                }
                            }
                        } else {
                            None
                        };
                        if let Some(matrix) = matrix {
                            for (index, (path, values)) in visual_channels(matrix, subject.mode)?
                                .into_iter()
                                .enumerate()
                            {
                                if channels & (1 << index) != 0 {
                                    subject.add(path, frame, values);
                                }
                            }
                        }
                        for (path, mut value) in raw_values {
                            let rna = if path.starts_with('[') {
                                format!("{}{path}", prefix.trim_end_matches('.'))
                            } else {
                                format!("{prefix}{path}")
                            };
                            for (index, component) in value.iter_mut().enumerate() {
                                if let Some(&x) = sampled.get(&(rna.clone(), index as i32)) {
                                    *component = x;
                                }
                            }
                            subject.add(&path, frame, value);
                        }
                    }
                }
            }
            Ok(())
        })();
        // Stock restores the original frame before attaching the baked action.
        // Even the direct sampler must end pending manual animation overrides.
        let restore = if seek || result.is_ok() {
            self.frame_set_subframe(original.0, original.1)
        } else {
            Ok(())
        };
        result?;
        restore?;
        let mut baked = false;
        for (object, mut subjects, _, _) in plan {
            if subjects.iter().all(|s| s.channels.is_empty()) {
                continue;
            }
            baked = true;
            let adt = self.animation_data_create(object)?;
            let new_action = if !current || self.action_binding_get(adt, false)?.is_none() {
                if self.get_json(adt, "use_tweak_mode")?.as_bool() == Some(true) {
                    self.nla_tweak(adt, false, true)?;
                }
                let action = self.create(Kind::Action, "Action")?;
                self.action_binding_set(adt, Some(action), false)?;
                Some(action)
            } else {
                None
            };
            let mut groups = Vec::new();
            for subject in &mut subjects {
                if clear_constraints {
                    for constraint in self.constraints(subject.handle)? {
                        self.remove_constraint(subject.handle, constraint)?;
                    }
                }
                if clear_parents && subject.bone.is_none() {
                    self.set_ptr(object, "parent", None)?;
                }
                let group = if subject.bone.is_some() {
                    self.value(subject.handle)?.string("name").to_owned()
                } else {
                    "Action Bake".to_owned()
                };
                let mut count = 0;
                for (path, keys) in &mut subject.channels {
                    let custom = path.starts_with('[');
                    let mut keys = std::mem::take(keys);
                    if clean && !custom {
                        clean_keys(&mut keys);
                    }
                    if new_action.is_some() {
                        count += keys.first().map_or(0, |(_, values)| values.len());
                    }
                    self.keyframes_insert_with_group(subject.handle, path, &keys,
                        custom, (custom && new_action.is_none()).then_some(group.as_str()))?;
                }
                if count != 0 {
                    groups.push((group, count));
                }
            }
            if let Some(action) = new_action {
                let first = |h, key| self.collection_items(h, key)?.into_iter().next()
                    .ok_or_else(|| ShimError::missing(format!("baked action {key}")));
                let layer = first(action, "layers")?;
                let strip = first(layer, "strips")?;
                let bag = first(strip, "channelbags")?;
                self.group_new_action_curves(bag, &groups)?;
                let curves = self.collection_items(bag, "fcurves")?;
                self.edit(|e| reset_baked_keys(e, &curves))?;
            }
            let frame = original.0 as f32 + original.1;
            for subject in subjects {
                let paths = ["location", rotation_path(subject.mode), "scale"];
                for path in paths {
                    if !subject.channels.contains_key(path) {
                        continue;
                    }
                    let mut values = self.property_values(subject.handle, path)?;
                    if let Some(sample) = self.animated_values_at(subject.handle, path, values.len(), frame)? {
                        for (value, sample) in values.iter_mut().zip(sample) {
                            if let Some(sample) = sample {
                                *value = sample;
                            }
                        }
                        self.set_animated_sample_for_keyframe(subject.handle, path, serde_json::json!(values))?;
                    }
                }
            }
        }
        Ok(baked)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn parity_animation_nla_bake_samples_before_replacing_action() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = engine.create_object("Bake", None)?;
        engine.keyframes_insert(
            object,
            "location",
            &[(1., vec![0., 0., 0.]), (5., vec![8., 4., 0.])],
        )?;
        let adt = engine.ptr(object, "animation_data")?.unwrap();
        engine.frame_set_subframe(2, 0.25)?;
        let original = engine.action_binding_get(adt, false)?;
        assert!(engine.native_nla_bake(&[object], [1, 5, 2], 1, 1)?);
        assert_eq!((engine.frame(), engine.subframe()), (2, 0.25));
        assert_ne!(engine.action_binding_get(adt, false)?, original);
        engine.frame_set(3)?;
        assert_eq!(engine.get_json(object, "matrix_world")?[12], json!(4.0));
        engine.frame_set(5)?;
        assert_eq!(engine.get_json(object, "matrix_world")?[13], json!(4.0));
        Ok(())
    }
}

fn clean_keys(keys: &mut Vec<(f64, Vec<f32>)>) {
    let mut write = 1;
    for i in 1..keys.len().saturating_sub(1) {
        let a = &keys[write - 1].1;
        let b = &keys[i].1;
        let c = &keys[i + 1].1;
        if a.iter()
            .zip(b)
            .zip(c)
            .any(|((a, b), c)| (a - b).abs() + (b - c).abs() >= 0.0001)
        {
            keys.swap(write, i);
            write += 1;
        }
    }
    if keys.len() > 1 {
        let end = keys.len() - 1;
        keys.swap(write, end);
        keys.truncate(write + 1);
    }
}
