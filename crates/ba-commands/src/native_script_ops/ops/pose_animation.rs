use super::armature_edit::{FINISHED, boolean, object_and_data};
use super::pose_edit::{poll as pose_poll, pose};
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, number};
use glam::{Quat, Vec3};
use std::collections::BTreeMap;

fn slide_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    if mode == "OBJECT" { t.active(e).is_some() } else { pose_poll(e, t, mode) }
}

fn update_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    pose_poll(e, t, mode) && t.active(e).and_then(|o| e.value(o).ok())
        .and_then(|o| o.follow("pose")).is_some_and(|p| p.int("avs.path_bakeflag") & 4 != 0)
}

fn key_bounds(kw: &Map<String, Value>, name: &str) -> Rna<f32> {
    match kw.get(name) {
        None => Ok(0.),
        Some(v) => v.as_i64().map(|n| n.clamp(-1_048_574, 1_048_574) as f32)
            .ok_or_else(|| ShimError::value(format!("'{name}' expects an integer"))),
    }
}

fn key_path(e: &NativeEngine, curve: Handle) -> Rna<&str> {
    let raw = e.value(curve)?;
    Ok(raw.string(if raw.field("rna_path_ptr").is_some() { "rna_path_ptr" } else { "rna_path" }))
}

struct Subject {
    object: Handle,
    target: Handle,
    prefix: String,
    curves: Vec<Handle>,
}

fn pose_objects(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, Handle)>> {
    let (active, arm) = object_and_data(e, t)?;
    let mut objects = vec![(active, arm)];
    for other in t.selected(e)? {
        if other != active && e.value(other)?.int("mode") & 64 != 0
            && let Some(data) = e.ptr(other, "data")?
            && e.value(data)?.ty() == "bArmature"
        {
            objects.push((other, data));
        }
    }
    Ok(objects)
}

fn subjects(e: &NativeEngine, t: &Targets) -> Rna<Vec<Subject>> {
    if t.active(e).is_none_or(|ob| e.value(ob).is_ok_and(|v| v.int("mode") == 0)) {
        let mut result = Vec::new();
        for object in t.selected(e)? {
            let curves = e.pose_action_curves(object)?;
            if !curves.is_empty() {
                result.push(Subject { object, target: object, prefix: String::new(), curves });
            }
        }
        return Ok(result);
    }
    let mut result = Vec::new();
    let mut selected = false;
    for (object, arm) in pose_objects(e, t)? {
        let curves = e.pose_action_curves(object)?;
        if curves.is_empty() { continue; }
        for bone in pose(e, object, arm)?.into_iter().filter(|b| b.visible) {
            let prefix = format!("pose.bones[{}]", serde_json::json!(bone.name));
            let mut matching = Vec::new();
            for &curve in &curves {
                if key_path(e, curve)?.strip_prefix(&prefix).is_some_and(|s| s.starts_with(['.', '['])) {
                    matching.push(curve);
                }
            }
            if !matching.is_empty() {
                selected |= bone.selected;
                result.push((Subject { object, target: bone.channel, prefix, curves: matching }, bone.selected));
            }
        }
    }
    Ok(result.into_iter().filter_map(|(item, sel)| (!selected || sel).then_some(item)).collect())
}

fn interpolate(a: f32, b: f32, t: f32) -> f32 { a * (1. - t) + b * t }

fn quat([w, x, y, z]: [f32; 4]) -> Quat {
    let q = Quat::from_xyzw(x,y,z,w);
    if q.length_squared() > 0. { q.normalize() } else { Quat::IDENTITY }
}

fn slide(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let factor = number(k, "factor", 0.5, 0., 1.)?;
    let channels = choice(k, "channels", "ALL", &["ALL", "LOC", "ROT", "SIZE", "BBONE", "CUSTOM"])?;
    let axis = match choice(k, "axis_lock", "FREE", &["FREE", "X", "Y", "Z"])? {
        "X" => Some(0), "Y" => Some(1), "Z" => Some(2), _ => None,
    };
    let mut prev = key_bounds(k, "prev_frame")?;
    let mut next = key_bounds(k, "next_frame")?;
    let auto_key = super::screen_view::snap::AutoKey::new(e, t.scene(e)?)?;
    let rest = op == "blend_with_rest";
    if prev == next { prev -= 1.; next += 1.; }
    let time = (e.frame() as f32 - prev) / (next - prev);
    let subjects = subjects(e, t)?;
    let mut updates = Vec::new();
    let mut data_updates = Vec::new();
    let mut key_paths = Vec::new();
    for Subject { object, target, prefix, curves } in &subjects {
        let raw = e.value(*target)?;
        let rotation = raw.int("rotmode");
        let rot_path = match rotation {
            0 => "rotation_quaternion",
            -1 => "rotation_axis_angle",
            _ => "rotation_euler",
        };
        let mapping = e.ptr(*object, "animation_data")?.map(|ad| e.nla_edit_time(ad)).transpose()?.flatten();
        let [prev, next] = [prev, next].map(|frame| mapping.map_or(frame, |map| map.action(frame)));
        let mut keyed: BTreeMap<&str, Vec<Handle>> = BTreeMap::new();
        for &curve in curves {
            let Some(path) = key_path(e, curve)?.strip_prefix(prefix) else { continue; };
            let path = path.strip_prefix('.').unwrap_or(path);
            keyed.entry(path).or_default().push(curve);
        }
        let mix = |current, a, b| match op {
            "breakdown" => interpolate(a, b, factor),
            "push" => interpolate(current, interpolate(a, b, time), -factor),
            "relax" => interpolate(current, interpolate(a, b, time), factor),
            "blend_to_neighbor" => interpolate(current, if factor < 0.5 { a } else { b }, (factor - 0.5).abs() * 2.),
            _ => interpolate(current, a, factor),
        };
        let mut keys = Vec::new();
        for (path, matching) in keyed {
            let kind = match path {
                "location" => "LOC",
                "scale" => "SIZE",
                path if path == rot_path => "ROT",
                path if path.starts_with("bbone_") => "BBONE",
                path if path.starts_with('[') => "CUSTOM",
                _ => continue,
            };
            keys.push(path.to_owned());
            if channels != "ALL" && channels != kind { continue; }
            if rest && matches!(kind, "BBONE" | "CUSTOM") || !rest && kind == "ROT" && rotation == -1 {
                continue;
            }
            let is_quat = kind == "ROT" && rotation == 0;
            let Ok(authored) = e.get_json(*target, path) else { continue; };
            let data = authored.as_array().map_or_else(|| std::slice::from_ref(&authored), Vec::as_slice);
            let mut current: Vec<_> = data.iter().filter_map(|v| v.as_f64().map(|n| n as f32)
                .or_else(|| v.as_bool().map(|b| if b { 1. } else { 0. }))).collect();
            if current.is_empty() || current.len() != data.len() { continue; }
            if let Some(sample) = e.animated_values(*target, path, current.len())? {
                for (value, sample) in current.iter_mut().zip(sample) {
                    if let Some(sample) = sample { *value = sample; }
                }
            }
            let mut a = current.clone();
            let mut b = current.clone();
            if rest {
                a.fill(if kind == "SIZE" { 1. } else { 0. });
                if is_quat { a[0] = 1.; }
            } else {
                for curve in matching {
                    let index = (e.value(curve)?.int("array_index").max(0)) as usize;
                    if index >= a.len() { continue; }
                    a[index] = e.fcurve_evaluate(curve, prev)?;
                    b[index] = e.fcurve_evaluate(curve, next)?;
                }
            }
            let updated = if is_quat {
                let (aa, bb, cc) = (quat(a.try_into().unwrap()), quat(b.try_into().unwrap()), quat(current.try_into().unwrap()));
                let v = match op {
                    "breakdown" => aa.slerp(bb, factor),
                    "push" => cc.slerp(aa.slerp(bb, time), -factor),
                    "relax" => cc.slerp(aa.slerp(bb, time), factor),
                    "blend_to_neighbor" => cc.slerp(if factor < 0.5 { aa } else { bb }, (factor - 0.5).abs() * 2.),
                    _ => cc.slerp(aa, factor),
                };
                vec![v.w, v.x, v.y, v.z]
            } else if kind == "ROT" && rotation == -1 {
                let axis = Vec3::new(current[1], current[2], current[3]);
                let from = if let Some(axis) = axis.try_normalize() {
                    Quat::from_axis_angle(axis, current[0])
                } else { Quat::IDENTITY };
                let result = from.slerp(Quat::IDENTITY, factor);
                let half = result.w.clamp(-1., 1.).acos();
                let sin = half.sin();
                let mut axis = Vec3::new(result.x, result.y, result.z) / if sin.abs() < 0.0005 { 1. } else { sin };
                if axis == Vec3::ZERO { axis = Vec3::Y; }
                vec![half * 2., axis.x, axis.y, axis.z]
            } else {
                (0..current.len()).map(|i| {
                    if matches!(kind, "BBONE" | "CUSTOM") || axis.is_none_or(|axis| axis == i) {
                        mix(current[i], a[i], b[i])
                    } else { current[i] }
                }).collect()
            };
            let value = |value: f32, original: &Value| {
                if original.is_boolean() { Value::Bool(value != 0.) }
                else if original.is_i64() { Value::from(value as i64) }
                else { Value::from(value) }
            };
            let field = if target != object {
                match path {
                    "location" => Some("loc"),
                    "scale" => Some(if raw.field("scale").is_some() { "scale" } else { "size" }),
                    "rotation_euler" => Some("eul"),
                    "rotation_quaternion" => Some("quat"),
                    _ => None,
                }
            } else { None };
            if let Some(field) = field {
                updates.push((*target, field, updated));
            } else {
                let output = if authored.is_array() {
                    Value::Array(updated.into_iter().zip(data).map(|(v, t)| value(v, t)).collect())
                } else { value(updated[0], &authored) };
                data_updates.push((*target, path.to_owned(), output));
            }
        }
        key_paths.push((*object, *target, keys));
    }
    if !updates.is_empty() { e.pose_slide_channels(&updates)?; }
    for (target, path, value) in data_updates {
        e.set_json(target, &path, value)?;
    }
    for (object, target, _) in key_paths {
        auto_key.apply(e, object, target)?;
    }
    Ok(FINISHED)
}

fn propagate(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let mode = choice(k, "mode", "NEXT_KEY", &["NEXT_KEY", "LAST_KEY", "BEFORE_FRAME", "BEFORE_END", "SELECTED_KEYS", "SELECTED_MARKERS"])?;
    let end = number(k, "end_frame", 250., f32::MIN.into(), f32::MAX.into())?;
    let subjects = subjects(e, t)?;
    if subjects.is_empty() { return Err(ShimError::value("No keyframed poses to propagate to")); }
    let current = e.frame() as f32 + e.subframe();
    let mut frames = Vec::new();
    let mut values = Vec::new();
    for curve in subjects.iter().flat_map(|subject| subject.curves.iter().copied()) {
        let raw = e.value(curve)?;
        if raw.ptr("bezt") == 0 { continue; }
        let points: Vec<_> = raw.array("bezt").map(|p| (p.floats::<9>("vec")[3],
            ["f1", "f2", "f3"].iter().any(|f| p.int(f) & 1 != 0))).collect();
        if points.is_empty() { continue; }
        match mode {
            "NEXT_KEY" => frames.push(points.iter().find(|p| p.0 > current + 0.01).unwrap_or_else(|| points.last().unwrap()).0),
            "LAST_KEY" => frames.push(points.last().unwrap().0),
            "BEFORE_END" | "BEFORE_FRAME" => frames.extend(points.iter().filter(|p| p.0 > current && (mode == "BEFORE_END" || p.0 <= end)).map(|p| p.0)),
            "SELECTED_KEYS" => frames.extend(points.iter().filter(|p| p.1).map(|p| p.0)),
            _ => {},
        }
        values.push((curve, e.fcurve_evaluate(curve, current)?));
    }
    if mode == "SELECTED_MARKERS" {
        frames.extend(e.value(t.scene(e)?)?.list("markers").filter(|m| m.int("flag") & 1 != 0).map(|m| m.int("frame") as f32));
    }
    frames.sort_unstable_by(|a, b| a.total_cmp(b));
    frames.dedup_by(|a, b| (*a - *b).abs() < 0.01);
    if mode == "NEXT_KEY" { frames.truncate(1); }
    if mode == "LAST_KEY" && frames.len() > 1 { frames.drain(..frames.len() - 1); }
    if !frames.is_empty() && !values.is_empty() { e.pose_propagate_keys(&values, &frames)?; }
    Ok(FINISHED)
}

fn paths(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (object, arm) = object_and_data(e, t)?;
    let scene = t.scene(e)?;
    match op {
        "clear" => e.pose_motion_paths_clear(object, boolean(k, "only_selected", false)?)?,
        "range" => e.pose_motion_paths_range_from_scene(object, scene)?,
        _ => {
            let settings = if op == "calculate" {
                let display = choice(k, "display_type", "RANGE", &["RANGE", "CURRENT_FRAME"])?;
                let range = match choice(k, "range", "SCENE", &["SCENE", "KEYS_SELECTED", "KEYS_ALL", "MANUAL"])? {
                    "KEYS_SELECTED" => 1, "KEYS_ALL" => 2, "MANUAL" => 3, _ => 0,
                };
                let bake = choice(k, "bake_location", "HEADS", &["HEADS", "TAILS"])?;
                Some((i64::from(display == "CURRENT_FRAME"), range, bake == "HEADS"))
            } else { None };
            let bones: Vec<_> = pose(e, object, arm)?.into_iter().filter(|b| b.visible)
                .map(|b| (b.channel, b.bone, b.selected)).collect();
            e.pose_motion_paths_bake(object, scene, &bones, settings)?;
        }
    }
    Ok(FINISHED)
}

fn constraints_copy(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let (object, arm) = object_and_data(e, t)?;
    let bones = pose(e, object, arm)?;
    let active = e.armature_active_bone(arm)?;
    let source = t.active_pose_bone.or_else(|| bones.iter().find(|b| b.visible && Some(b.bone) == active).map(|b| b.channel))
        .ok_or_else(|| ShimError::value("No active bone with constraints for copying"))?;
    let mut targets = Vec::new();
    for (object, arm) in pose_objects(e, t)? {
        targets.extend(pose(e, object, arm)?.into_iter()
            .filter(|b| b.visible && b.selected && b.channel != source).map(|b| b.channel));
    }
    e.pose_copy_constraints(source, &targets)?;
    Ok(FINISHED)
}

macro_rules! ops {
    ($($id:literal => [$($arg:literal),*] $poll:ident $exec:expr;)*) => {
        pub(super) const OPS: &[Op] = &[$(Op { id: concat!("pose.", $id), keys:&[$($arg),*], poll:$poll, run:$exec }),*];
    }
}

ops! {
    "breakdown" => ["factor","prev_frame","next_frame","channels","axis_lock"] slide_poll |e,k,t,_| slide(e,k,t,"breakdown");
    "push" => ["factor","prev_frame","next_frame","channels","axis_lock"] slide_poll |e,k,t,_| slide(e,k,t,"push");
    "relax" => ["factor","prev_frame","next_frame","channels","axis_lock"] slide_poll |e,k,t,_| slide(e,k,t,"relax");
    "blend_with_rest" => ["factor","prev_frame","next_frame","channels","axis_lock"] slide_poll |e,k,t,_| slide(e,k,t,"blend_with_rest");
    "blend_to_neighbor" => ["factor","prev_frame","next_frame","channels","axis_lock"] slide_poll |e,k,t,_| slide(e,k,t,"blend_to_neighbor");
    "propagate" => ["mode","end_frame"] pose_poll |e,k,t,_| propagate(e,k,t);
    "paths_calculate" => ["display_type","range","bake_location"] pose_poll |e,k,t,_| paths(e,k,t,"calculate");
    "paths_update" => [] update_poll |e,k,t,_| paths(e,k,t,"update");
    "paths_range_update" => [] pose_poll |e,k,t,_| paths(e,k,t,"range");
    "paths_clear" => ["only_selected"] pose_poll |e,k,t,_| paths(e,k,t,"clear");
    "constraints_copy" => [] pose_poll |e,_,t,_| constraints_copy(e,t);
}
