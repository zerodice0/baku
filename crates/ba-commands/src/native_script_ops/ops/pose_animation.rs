use super::armature_edit::{FINISHED, boolean, is_armature, object_and_data};
use super::pose_edit::{PoseBone, poll as pose_poll, pose};
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, number};
use glam::Quat;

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

fn prefix(bone: &PoseBone) -> String {
    format!("pose.bones[{}]", serde_json::json!(bone.name))
}

fn subjects(e: &NativeEngine, t: &Targets) -> Rna<Vec<(PoseBone, Vec<Handle>)>> {
    let (object, arm) = object_and_data(e, t)?;
    if e.value(object)?.follow("adt").is_some_and(|v| v.int("flag") & 4 != 0) {
        return Err(ShimError::unsupported("pose sliding and propagation in NLA tweak mode are not supported"));
    }
    for other in t.selected(e)? {
        if other != object && e.value(other).is_ok_and(|v| v.int("mode") & 64 != 0) {
            return Err(ShimError::unsupported("pose control across several objects is not supported"));
        }
    }
    let curves = e.pose_action_curves(object)?;
    if curves.is_empty() { return Ok(Vec::new()); }
    let bones = pose(e, object, arm)?;
    let selected = bones.iter().any(|b| b.visible && b.selected);
    let mut result = Vec::new();
    for bone in bones.into_iter().filter(|b| b.visible && (!selected || b.selected)) {
        let prefix = prefix(&bone);
        let mut matches = Vec::new();
        for &curve in &curves {
            if key_path(e, curve)?.strip_prefix(&prefix).is_some_and(|s| s.starts_with(['.', '['])) {
                matches.push(curve);
            }
        }
        if !matches.is_empty() { result.push((bone, matches)); }
    }
    Ok(result)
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
    if !is_armature(e, t) {
        return Err(ShimError::unsupported("background pose slides require an armature"));
    }
    if e.value(t.scene(e)?)?.follow("toolsettings").is_some_and(|s| s.int("autokey_mode") & 1 != 0) {
        return Err(ShimError::unsupported("pose slides with auto-key enabled are not supported"));
    }
    let rest = op == "blend_with_rest";
    if prev == next { prev -= 1.; next += 1.; }
    let time = (e.frame() as f32 - prev) / (next - prev);
    let subjects = subjects(e, t)?;
    let mut updates = Vec::new();
    for (bone, curves) in &subjects {
        let raw = e.value(bone.channel)?;
        let rotation = raw.int("rotmode");
        let (rot_path, rot_field) = match rotation {
            0 => ("rotation_quaternion", "quat"),
            -1 => ("rotation_axis_angle", "rotAxis"),
            _ => ("rotation_euler", "eul"),
        };
        let scale = if raw.field("scale").is_some() { "scale" } else { "size" };
        let prefix = prefix(bone);
        if !rest && matches!(channels, "ALL" | "BBONE" | "CUSTOM") {
            for &curve in curves {
                let leaf = &key_path(e, curve)?[prefix.len()..];
                if (matches!(channels, "ALL" | "BBONE") && leaf.starts_with(".bbone_"))
                    || (matches!(channels, "ALL" | "CUSTOM") && !matches!(leaf,
                        ".location" | ".scale" | ".rotation_euler" | ".rotation_quaternion" | ".rotation_axis_angle")
                        && !leaf.starts_with(".bbone_"))
                {
                    return Err(ShimError::unsupported(format!("pose slide channels={channels:?} with {leaf:?} are not supported")));
                }
            }
        }
        let mix = |current, a, b| match op {
            "breakdown" => interpolate(a, b, factor),
            "push" => interpolate(current, interpolate(a, b, time), -factor),
            "relax" => interpolate(current, interpolate(a, b, time), factor),
            "blend_to_neighbor" => interpolate(current, if factor < 0.5 { a } else { b }, (factor - 0.5).abs() * 2.),
            _ => interpolate(current, a, factor),
        };
        for (kind, path, field, identity) in [
            ("LOC", "location", "loc", 0.), ("SIZE", "scale", scale, 1.),
            ("ROT", rot_path, rot_field, 0.),
        ] {
            if channels != "ALL" && channels != kind { continue; }
            let mut matching = Vec::new();
            for &curve in curves {
                if key_path(e, curve)?.strip_prefix(&prefix).and_then(|s| s.strip_prefix('.')) == Some(path) {
                    matching.push(curve);
                }
            }
            if matching.is_empty() { continue; }
            if kind == "ROT" && rotation == -1 {
                if rest { return Err(ShimError::unsupported("blending axis-angle rotation with rest is not supported")); }
                continue;
            }
            let is_quat = kind == "ROT" && rotation == 0;
            if is_quat && rest && axis.is_some() {
                return Err(ShimError::unsupported("axis_locked rest blending for a quaternion is not supported"));
            }
            let mut current = [0.; 4];
            if is_quat { current = raw.floats::<4>(field); }
            else { current[..3].copy_from_slice(&raw.floats::<3>(field)); }
            if let Some(sample) = e.animated_values(bone.channel, path, if is_quat { 4 } else { 3 })? {
                for (value, sample) in current.iter_mut().zip(sample) {
                    if let Some(sample) = sample { *value = sample; }
                }
            }
            let mut a = current;
            let mut b = current;
            if rest {
                a = if is_quat { [1., 0., 0., 0.] } else { [identity; 4] };
            } else {
                let size = if is_quat { 4 } else { 3 };
                for curve in matching {
                    let index = e.value(curve)?.int("array_index");
                    if !(0..size).contains(&index) { return Err(ShimError::invalid("pose transform F-Curve index")); }
                    a[index as usize] = e.fcurve_evaluate(curve, prev)?;
                    b[index as usize] = e.fcurve_evaluate(curve, next)?;
                }
            }
            let updated = if is_quat {
                let (aa, bb, cc) = (quat(a), quat(b), quat(current));
                let v = match op {
                    "breakdown" => aa.slerp(bb, factor),
                    "push" => cc.slerp(aa.slerp(bb, time), -factor),
                    "relax" => cc.slerp(aa.slerp(bb, time), factor),
                    "blend_to_neighbor" => cc.slerp(if factor < 0.5 { aa } else { bb }, (factor - 0.5).abs() * 2.),
                    _ => cc.slerp(aa, factor),
                };
                vec![v.w, v.x, v.y, v.z]
            } else {
                (0..3).map(|i| if axis.is_none_or(|axis| axis == i) { mix(current[i], a[i], b[i]) } else { current[i] }).collect()
            };
            updates.push((bone.channel, field, updated));
        }
    }
    if !updates.is_empty() { e.pose_slide_channels(&updates)?; }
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
    for curve in subjects.iter().flat_map(|(_, curves)| curves.iter().copied()) {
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
    for other in t.selected(e)? {
        if other != object && e.value(other).is_ok_and(|v| v.int("mode") & 64 != 0) {
            return Err(ShimError::unsupported("copying constraints across multiple pose objects is not supported"));
        }
    }
    let targets: Vec<_> = bones.into_iter().filter(|b| b.visible && b.selected && b.channel != source).map(|b| b.channel).collect();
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
