use super::*;
use glam::{Mat3, Quat, Vec3};

const ROTATION_PATHS: [&str; 3] = ["rotation_axis_angle", "rotation_quaternion", "rotation_euler"];

fn rotation_kind(mode: i32) -> usize { (mode + 1).min(2) as usize }
fn rotation_width(mode: i32) -> usize { if mode > 0 { 3 } else { 4 } }

fn convert_rotation(value: [f32; 4], from: i32, to: i32, previous: Option<[f32; 4]>) -> [f32; 4] {
    if from == to { return value; }
    let [a, b, c, d] = value;
    let q = match from {
        -1 => Vec3::new(b, c, d).try_normalize().map_or(Quat::IDENTITY, |axis| Quat::from_axis_angle(axis, a)),
        0 => Quat::from_xyzw(b, c, d, a),
        _ => {
            let x = Quat::from_rotation_x(a);
            let y = Quat::from_rotation_y(b);
            let z = Quat::from_rotation_z(c);
            match from {
                2 => y * z * x, 3 => z * x * y, 4 => x * z * y,
                5 => y * x * z, 6 => x * y * z, _ => z * y * x,
            }
        }
    };
    let q = if q.length_squared() > 0. { q.normalize() } else { Quat::IDENTITY };
    match to {
        -1 => {
            let length = (1. - q.w * q.w).max(0.).sqrt();
            if length < 0.0001 { [2. * q.w.clamp(-1., 1.).acos(), 0., 1., 0.] }
            else { [2. * q.w.clamp(-1., 1.).acos(), q.x / length, q.y / length, q.z / length] }
        }
        0 => [q.w, q.x, q.y, q.z],
        _ => {
            let previous = previous.map(|[x, y, z, _]| [x, y, z]);
            let [x, y, z] = ba_anim::constraints::rotation_matrix_to_euler(Mat3::from_quat(q), to, previous);
            [x, y, z, 0.]
        }
    }
}

fn write_rotation(e: &mut Edit<'_>, target: Key, mode: i32, values: [f32; 4]) -> Result<()> {
    match mode {
        -1 => {
            e.floats(target, "rotAngle", &values[..1])?;
            e.floats(target, "rotAxis", &values[1..])
        }
        0 => e.floats(target, "quat", &values),
        _ => {
            let field = if e.value(target)?.ty() == "bPoseChannel" { "eul" } else { "rot" };
            e.floats(target, field, &values[..3])
        }
    }
}

fn read_rotation(v: Value<'_>) -> [[f32; 4]; 3] {
    let [x, y, z] = v.floats::<3>(if v.ty() == "bPoseChannel" { "eul" } else { "rot" });
    let [a, b, c] = v.floats::<3>("rotAxis");
    [[v.float("rotAngle"), a, b, c], v.floats::<4>("quat"), [x, y, z, 0.]]
}

struct RotationCurve {
    curve: ba_blend::rig::FCurve,
    keys: Vec<KeyData>,
    baked: Option<(i32, i32)>,
}

impl RotationCurve {
    fn range_frames(&self, start: f32, end: f32, out: &mut Vec<f32>) {
        if let Some((lo, hi)) = self.baked {
            let lo = lo.max(start.ceil() as i32);
            let hi = hi.min((end.ceil() as i32).saturating_sub(1));
            out.extend((lo..=hi).map(|frame| frame as f32));
        } else {
            let at = self.keys.partition_point(|key| key.frame < start);
            out.extend(self.keys[at..].iter().take_while(|key| key.frame < end).map(|key| key.frame));
        }
    }

    fn sample(&self, frame: f32) -> Result<f32> {
        ba_anim::fcurve::evaluate(&self.curve, frame).map_err(|err| ShimError::value(err.to_string()))
    }
}

impl NativeEngine {
    pub fn editor_convert_rotation_modes(&mut self, objects: &[Handle], pose: bool, to: i32, bake: bool) -> Result<()> {
        let mut visited = HashSet::new();
        for &object in objects {
            let raw = self.value(object)?;
            if raw.ptr("id.lib") != 0 { continue; }
            let mut uses = Vec::new();
            let mut seen = HashSet::new();
            for (block, _) in self.document().owned_data(object.old()) {
                let Some(record) = raw.get(block.old) else { continue; };
                if !matches!(record.ty(), "AnimData" | "NlaStrip" | "bActionConstraint") { continue; }
                let (action_field, slot_field) = animation_binding_fields(record)?;
                for (action_field, slot_field) in [(action_field, slot_field), ("tmpact", "tmp_slot_handle")] {
                    if action_field == "tmpact" && record.ty() != "AnimData" { continue; }
                    let action = record.ptr(action_field);
                    let slot = record.int(slot_field);
                    if action != 0 && slot != 0 && seen.insert((action, slot)) {
                        let action = self.handle(Key::id(action))?;
                        if self.value(action)?.ptr("id.lib") == 0 { uses.push((action, slot)); }
                    }
                }
            }
            let subjects = if pose {
                if raw.int("mode") & (1 << 6) == 0 { continue; }
                let Some(pose) = self.ptr(object, "pose")? else { continue; };
                self.collection_items(pose, "bones")?.into_iter().filter(|&bone| {
                    self.value(bone).is_ok_and(|v| v.int("flag") & (1 << 6) != 0)
                }).collect::<Vec<_>>()
            } else { vec![object] };
            for subject in subjects {
                let raw = self.value(subject)?;
                let from = raw.int("rotmode") as i32;
                if !(-1..=6).contains(&from) { return Err(ShimError::invalid("invalid rotation mode")); }
                let values = read_rotation(raw);
                let frame = self.frame() as f32 + self.subframe();
                let mut current = values[rotation_kind(from)];
                if !uses.is_empty()
                    && let Some(sample) = self.animated_values_at(subject, ROTATION_PATHS[rotation_kind(from)], rotation_width(from), frame)?
                {
                    for (component, value) in current.iter_mut().zip(sample) {
                        if let Some(value) = value { *component = value; }
                    }
                }
                let (prefix, group) = if pose {
                    let name = raw.string("name");
                    (format!("pose.bones[\"{}\"].", escape_rna_name(name)), name.to_owned())
                } else { (String::new(), "Object Transforms".to_owned()) };
                let paths = ROTATION_PATHS.map(|path| format!("{prefix}{path}"));
                let mode_path = format!("{prefix}rotation_mode");
                for &(action, slot) in &uses {
                    if !visited.insert((action, slot, prefix.clone())) { continue; }
                    for bag in self.collection_items(action, "channelbags")? {
                        if self.value(bag)?.int("slot_handle") == slot {
                            self.convert_rotation_bag(bag, &paths, &mode_path, &group, values, from, to, bake)?;
                        }
                    }
                }
                let mut result = convert_rotation(current, from, to, None);
                if !uses.is_empty()
                    && let Some(sample) = self.animated_values_at(subject, ROTATION_PATHS[rotation_kind(to)], rotation_width(to), frame)?
                {
                    for (component, value) in result.iter_mut().zip(sample) {
                        if let Some(value) = value { *component = value; }
                    }
                }
                self.writable(subject)?;
                self.edit(|e| {
                    e.int(subject.key, "rotmode", i64::from(to))?;
                    if rotation_kind(from) != rotation_kind(to) && current != values[rotation_kind(from)] {
                        write_rotation(e, subject.key, from, current)?;
                    }
                    write_rotation(e, subject.key, to, result)
                })?;
            }
        }
        Ok(())
    }

    fn convert_rotation_bag(&mut self, bag: Handle, paths: &[String; 3], mode_path: &str, group: &str,
                            values: [[f32; 4]; 3], from: i32, to: i32, bake: bool) -> Result<()> {
        let mut channels: [[Option<RotationCurve>; 4]; 3] = std::array::from_fn(|_| std::array::from_fn(|_| None));
        let mut old_curves = Vec::new();
        let mut mode = None;
        for curve in self.collection_items(bag, "fcurves")? {
            let raw = self.value(curve)?;
            let path = raw.string(fcurve_path_field(raw.file())?);
            let kind = paths.iter().position(|candidate| candidate == path);
            if kind.is_none() && path != mode_path { continue; }
            let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid rotation F-Curve"))?;
            if raw.ptr("fpt") != 0 {
                return Err(ShimError::unsupported(format!("mode={to}, bake={bake}: sampled rotation curve {path:?}")));
            }
            let keys: Vec<_> = decoded_keys(Some(raw), &data).collect();
            if let Some(kind) = kind {
                let index = raw.int("array_index") as usize;
                if index >= if kind == 2 { 3 } else { 4 } {
                    return Err(ShimError::invalid(format!("invalid rotation channel {path}[{index}]")));
                }
                let baked = if bake { keys.first().zip(keys.last()).map(|(a, b)| (a.frame as i32, b.frame as i32)) } else { None };
                channels[kind][index] = Some(RotationCurve { curve: data, keys, baked });
                old_curves.push(curve);
            } else { mode = Some((curve, keys)); }
        }
        let mut ranges = Vec::new();
        if let Some((_, keys)) = &mode {
            for key in keys {
                let mode = key.value as i32;
                if !(-1..=6).contains(&mode) { return Err(ShimError::invalid("invalid animated rotation mode")); }
                if ranges.last().is_none_or(|&(_, last)| mode != last) {
                    ranges.push((if ranges.is_empty() { 0. } else { key.frame }, mode));
                }
            }
        } else { ranges.push((0., from)); }
        let mut output = Vec::new();
        let mut modified = false;
        for (i, &(start, from)) in ranges.iter().enumerate() {
            let end = ranges.get(i + 1).map_or(f32::MAX, |&(frame, _)| frame);
            let kind = rotation_kind(from);
            let curves = &channels[kind];
            if curves.iter().all(Option::is_none) { continue; }
            modified = true;
            let mut frames = Vec::new();
            for curve in curves.iter().flatten() { curve.range_frames(start, end, &mut frames); }
            frames.sort_unstable_by(f32::total_cmp);
            frames.dedup();
            if i > 0 && frames.first().is_some_and(|&frame| frame > start) { frames.insert(0, start); }
            let sample = |frame| -> Result<[f32; 4]> {
                let mut result = values[kind];
                for (index, curve) in curves.iter().enumerate() {
                    if let Some(curve) = curve { result[index] = curve.sample(frame)?; }
                }
                Ok(result)
            };
            let mut previous = convert_rotation(sample(start)?, from, to, None);
            for frame in frames {
                let sample = sample(frame)?;
                let result = convert_rotation(sample, from, to, Some(previous));
                let template = if bake { None } else {
                    curves.iter().flatten().find_map(|curve| {
                        let at = curve.keys.partition_point(|key| key.frame < frame);
                        curve.keys.get(at).filter(|key| key.frame == frame).copied()
                    })
                };
                output.push((frame, result, template));
                previous = result;
            }
        }
        if modified {
            for curve in old_curves { self.action_channelbag_fcurve_remove(bag, curve)?; }
            let existing = self.collection_items(bag, "fcurves")?;
            let path = &paths[rotation_kind(to)];
            let new = self.edit(|e| {
                let mut container = Container { namespace_owner: bag.owner(), owner_key: bag.key, layered: true,
                    alias_curves: HashSet::new(), curves: Vec::new() };
                let minimal_spec = |addr| CurveSpec { addr, path_old: 0, bezt_old: 0, path: String::new(), array_index: 0, keys: Vec::new() };
                container.curves.extend(existing.iter().map(|h| minimal_spec(h.old())));
                let mut new = Vec::new();
                let mut keys = Vec::with_capacity(output.len());
                for index in 0..rotation_width(to) {
                    keys.clear();
                    keys.extend(output.iter().map(|&(frame, values, template)| {
                        let mut key = KeyData::new(frame, values[index]);
                        if let Some(template) = template {
                            key.interpolation = template.interpolation;
                            key.handle_left_type = template.handle_left_type;
                            key.handle_right_type = template.handle_left_type;
                            key.key_type = template.key_type;
                        }
                        key
                    }));
                    let curve = create_fcurve(e, bag.owner(), path, index as i32, &keys)?.key;
                    container.curves.push(minimal_spec(curve.old));
                    new.push(curve);
                }
                let at = extend_channel_group(
                    e, bag.key, existing.len(), new.iter().map(|curve| curve.old), group,
                )?;
                container.curves[at..].rotate_right(new.len());
                finalize_container(e, &container)?;
                Ok(new)
            })?;
            for key in new { self.editor_recalculate_handles(self.handle(key)?)?; }
        }
        if let Some((curve, mut keys)) = mode {
            for key in &mut keys { key.value = to as f32; }
            let rows: Vec<_> = keys.into_iter().enumerate().collect();
            if !rows.is_empty() {
                self.editor_write_keys(curve, &rows)?;
                self.editor_recalculate_handles(curve)?;
            }
        }
        Ok(())
    }
}
