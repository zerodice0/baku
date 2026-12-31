use super::*;
use glam::{Quat, Vec3};

const REPLACE: i32 = 0;

pub(super) fn action_track(data: &AnimData, action: &Action, slot: i32, hold: bool) -> NlaStrip {
    let (start, end) = action_key_range(action);
    let end = if equalf(start, end) { start + 1. } else { end };
    NlaStrip {
        action: action.old, slot_handle: slot,
        start, end, actstart: start, actend: end, repeat: 1., scale: 1.,
        influence: data.influence, blend_mode: data.blend_mode,
        extend_mode: if hold { NLASTRIP_EXTEND_HOLD } else { data.extend_mode },
        flags: NLASTRIP_FLAG_USR_INFLUENCE | NLASTRIP_FLAG_NO_TIME_MAP,
        ..NlaStrip::default()
    }
}

fn quat([w, x, y, z]: [f32; 4]) -> Quat {
    let q = Quat::from_xyzw(x, y, z, w);
    if equalf(q.length_squared(), 0.) { Quat::IDENTITY } else { q.normalize() }
}

fn power(q: Quat, amount: f32) -> Quat {
    let (sin, cos) = (q.w.clamp(-1., 1.).acos() * amount).sin_cos();
    let xyz = Vec3::new(q.x, q.y, q.z).normalize_or_zero() * sin;
    Quat::from_xyzw(xyz.x, xyz.y, xyz.z, cos)
}

fn divide(value: f32, by: f32, indeterminate: f32) -> Option<f32> {
    if equalf(by, 0.) { equalf(value, 0.).then_some(indeterminate) } else { Some(value / by) }
}

fn remove_upper(mode: i32, mix: MixMode, value: f32, upper: f32, influence: f32, base: f32) -> Option<f32> {
    if equalf(influence, 0.) { return Some(value); }
    Some(match mode {
        NLASTRIP_MODE_ADD => value - upper * influence,
        NLASTRIP_MODE_SUBTRACT => value + upper * influence,
        NLASTRIP_MODE_MULTIPLY => divide(value, influence * upper + (1. - influence), 1.)?,
        NLASTRIP_MODE_COMBINE if matches!(mix, MixMode::Multiply) => divide(value, (upper / base).powf(influence), 1.)?,
        NLASTRIP_MODE_COMBINE => value - (upper - base) * influence,
        _ => {
            if equalf(influence, 1.) { return None; }
            (value - upper * influence) / (1. - influence)
        }
    })
}

fn remove_lower(mode: i32, mix: MixMode, value: f32, lower: f32, influence: f32, base: f32) -> Option<f32> {
    if equalf(influence, 0.) { return None; }
    Some(match mode {
        NLASTRIP_MODE_ADD => (value - lower) / influence,
        NLASTRIP_MODE_SUBTRACT => (lower - value) / influence,
        NLASTRIP_MODE_MULTIPLY if equalf(lower, 0.) => divide(value, lower, 1.)?,
        NLASTRIP_MODE_MULTIPLY => (value - lower) / (influence * lower) + 1.,
        NLASTRIP_MODE_COMBINE if matches!(mix, MixMode::Multiply) => {
            if equalf(lower, 0.) { divide(value, lower, base)? }
            else { base * (value / lower).powf(influence.recip()) }
        }
        NLASTRIP_MODE_COMBINE => base + (value - lower) / influence,
        _ => (value - lower * (1. - influence)) / influence,
    })
}

fn clip_channels(strip: &SelectedStrip, action: &Action, path: &str, keys: &mut [Option<f32>], stacks: &mut CurveStacks<'_>) -> Result<()> {
    keys.fill(None);
    let (time, offset) = fmodifier::evaluate_time(&strip.modifiers, None, strip.strip_time);
    for curve in nla_slot_fcurves(action, strip.slot_handle) {
        if curve.rna_path != path || !evaluatable(curve) { continue; }
        let Some(out) = keys.get_mut(curve.array_index.max(0) as usize) else { continue; };
        let mut value = curve_value(curve, time, stacks)?;
        if curve.flag & fmodifier::FCURVE_MOD_OFF == 0 {
            value = fmodifier::evaluate_value(&strip.modifiers, curve, value, strip.strip_time, offset);
        }
        *out = Some(value);
    }
    Ok(())
}

pub(super) enum EvaluatedStrip {
    Clip(SelectedStrip),
    Transition([Option<Box<EvaluatedStrip>>; 2], f32),
}

pub(super) fn evaluate_strip_at(strips: &[NlaStrip], frame: f32, stacks: &mut CurveStacks<'_>) -> Result<Option<EvaluatedStrip>> {
    let Some((index, frame)) = strip_at(strips, frame) else { return Ok(None); };
    evaluate_strip(strips, index, frame, &[], false, stacks)
}

fn evaluate_strip(
    strips: &[NlaStrip], index: usize, frame: f32, parent: &[ba_blend::rig::CurveModifier],
    endpoint: bool, stacks: &mut CurveStacks<'_>,
) -> Result<Option<EvaluatedStrip>> {
    let strip = &strips[index];
    if strip.strip_type == 3 { return Ok(None); }
    if let Some(warnings) = &mut stacks.warnings {
        fmodifier::warnings(&strip.modifiers, "NLA strip", warnings);
    }
    let (influence, time) = strip_controls(strip, frame, stacks)?;
    if !endpoint && influence <= 0. { return Ok(None); }
    let joined;
    let modifiers = if parent.is_empty() { &*strip.modifiers }
        else if strip.modifiers.is_empty() { parent }
        else {
            joined = strip.modifiers.iter().chain(parent).cloned().collect::<Vec<_>>();
            &joined
        };
    Ok(match strip.strip_type {
        0 if strip.action != 0 => {
            let mut selected = selected_clip(strip, influence, time);
            if !parent.is_empty() { selected.modifiers = modifiers.into(); }
            Some(EvaluatedStrip::Clip(selected))
        }
        1 if !endpoint && index > 0 && index + 1 < strips.len() => {
            let a = evaluate_strip(strips, index - 1, strip.start, modifiers, true, stacks)?.map(Box::new);
            let b = evaluate_strip(strips, index + 1, strip.end, modifiers, true, stacks)?.map(Box::new);
            let sides = if has_flag(strip.flags, NLASTRIP_FLAG_REVERSE) { [b, a] } else { [a, b] };
            Some(EvaluatedStrip::Transition(sides, time))
        }
        2 => {
            let at = strip.start + time * (strip.end - strip.start);
            if let Some((child, at)) = strip_at(&strip.strips, at) {
                evaluate_strip(&strip.strips, child, at, modifiers, false, stacks)?
            } else { None }
        }
        _ => None,
    })
}

fn read_quat(channels: &[Option<f32>], base: &[f32]) -> Quat {
    quat(std::array::from_fn(|i| channels[i].unwrap_or(base[i])))
}

fn write_quat(result: &mut [Option<f32>], q: Quat) {
    for (out, value) in result.iter_mut().zip([q.w, q.x, q.y, q.z]) { *out = Some(value); }
}

fn block_transition_channels(
    strip: &EvaluatedStrip, result: &mut [Option<f32>], channels: &mut [Option<f32>], quaternion: bool,
    load: &mut impl FnMut(&SelectedStrip, &mut [Option<f32>]) -> Result<()>,
) -> Result<()> {
    match strip {
        EvaluatedStrip::Clip(strip) => {
            load(strip, channels)?;
            if quaternion && channels.iter().any(Option::is_some) { result.fill(None); }
            else {
                for (out, sample) in result.iter_mut().zip(channels) {
                    if sample.is_some() { *out = None; }
                }
            }
        }
        EvaluatedStrip::Transition(sides, _) => {
            for side in sides.iter().flatten() { block_transition_channels(side, result, channels, quaternion, load)?; }
        }
    }
    Ok(())
}

fn forward_property(
    strip: &EvaluatedStrip, snapshot: &mut [f32], channels: &mut [Option<f32>],
    mix: MixMode, base: &[f32], quaternion: bool,
    load: &mut impl FnMut(&SelectedStrip, &mut [Option<f32>]) -> Result<()>,
) -> Result<()> {
    match strip {
        EvaluatedStrip::Clip(strip) => {
            load(strip, channels)?;
            if quaternion && strip.blend_mode == NLASTRIP_MODE_COMBINE && channels.iter().any(Option::is_some) {
                let q = quat(std::array::from_fn(|i| snapshot[i])) * power(read_quat(channels, base), strip.influence);
                snapshot.copy_from_slice(&[q.w, q.x, q.y, q.z]);
            } else {
                for (i, &upper) in channels.iter().enumerate() {
                    if let Some(upper) = upper {
                        snapshot[i] = blend_nla(strip.blend_mode, snapshot[i], upper, strip.influence, mix, base[i]);
                    }
                }
            }
        }
        EvaluatedStrip::Transition([a, b], factor) => {
            let mut next = snapshot.to_vec();
            if let Some(a) = a { forward_property(a, snapshot, channels, mix, base, quaternion, load)?; }
            if let Some(b) = b { forward_property(b, &mut next, channels, mix, base, quaternion, load)?; }
            for (left, right) in snapshot.iter_mut().zip(next) { *left = *left * (1. - *factor) + right * *factor; }
        }
    }
    Ok(())
}

/// Solve only the keyed property. `None` means no NLA correction is needed;
/// an empty list means the stack hides the property and cannot be inverted.
pub fn remap_nla_keyframe_values(
    ad: ba_blend::Value<'_>, frame: f32, path: &str, index: i32, values: &[f32], default: impl Fn(usize) -> Option<f32>,
) -> Result<Option<Vec<(i32, f32)>>> {
    let flag = ad.int("flag") as i32;
    let tweaking = has_flag(flag, ADT_NLA_EDIT_ON);
    if ad.ptr("action") == 0 || ad.ptr("nla_tracks.first") == 0 || has_flag(flag, ADT_NLA_EVAL_OFF)
        || !tweaking && ad.int("act_blendmode") == 0 && ad.float("act_influence") == 1.
            && !has_flag(flag, ADT_NLA_EVAL_UPPER_TRACKS)
    { return Ok(None); }
    let Some(data) = anim_data(ad) else { return Ok(None); };
    let active = tweaking.then(|| data.tracks.iter().position(|t| has_flag(t.flags, NLATRACK_DISABLED))).flatten();
    if has_flag(flag, ADT_NLA_SOLO_TRACK)
        && !ad.follow("act_track").is_some_and(|track| has_flag(track.int("flag") as i32, NLATRACK_SOLO))
    {
        return Ok(Some(Vec::new()));
    }
    let action = |id| ad.file().action(id).with_context(|| format!("missing NLA Action {id:x}"));
    let mut stacks = CurveStacks { warnings: None };
    let target = if let Some(i) = active {
        let owner_action = action(data.action)?;
        let Some(mut strip) = tweaked_strip(&data, &ActionSampler::loaded(slice::from_ref(&owner_action)), &data.tracks[i])? else {
            return Ok(Some(Vec::new()));
        };
        strip.extend_mode = NLASTRIP_EXTEND_HOLD;
        select_strip(slice::from_ref(&strip), frame, &mut stacks)?
    } else if tweaking {
        None
    } else {
        if !data.tracks.iter().any(|track| track_evaluatable(&data, track, false) && !track.strips.is_empty()) {
            return Ok(None);
        }
        let action = action(data.action)?;
        let strip = action_track(&data, &action, data.slot_handle, true);
        select_strip(slice::from_ref(&strip), frame, &mut stacks)?
    };
    let Some(target) = target else { return Ok(Some(Vec::new())); };
    let mut lower = Vec::new();
    let mut upper = Vec::new();
    let mut decoded = BTreeMap::new();
    let split = active.filter(|&i| track_enabled(&data, &data.tracks[i]));
    for (i, track) in data.tracks.iter().enumerate() {
        if active == Some(i) || !track_evaluatable(&data, track, false) { continue; }
        let above = split.is_some_and(|a| i > a);
        if above && !has_flag(flag, ADT_NLA_EVAL_UPPER_TRACKS) { continue; }
        if let Some(strip) = evaluate_strip_at(&track.strips, frame, &mut stacks)? {
            if above { upper.push(strip); } else { lower.push(strip); }
        }
    }
    if tweaking && has_flag(flag, ADT_NLA_EVAL_UPPER_TRACKS) && !has_flag(flag, ADT_NLA_SOLO_TRACK) {
        let temporary = data.temporary_action;
        if temporary != 0 {
            let action = action(temporary)?;
            let strip = action_track(&data, &action, data.temporary_slot, false);
            if let Some(strip) = select_strip(slice::from_ref(&strip), frame, &mut stacks)? { upper.push(EvaluatedStrip::Clip(strip)); }
            decoded.insert(temporary, action);
        }
    }
    if target.blend_mode == REPLACE && target.influence == 1. && upper.is_empty() { return Ok(None); }
    let mix = property_mix_mode(path);
    let quaternion = matches!(mix, MixMode::Quaternion) && values.len() == 4;
    let force_all = quaternion && matches!(target.blend_mode, REPLACE | NLASTRIP_MODE_COMBINE);
    let mut result: Vec<_> = values.iter().enumerate().map(|(i, &x)| {
        (force_all || index == -1 || i as i32 == index).then_some(x)
    }).collect();
    let mut channels = vec![None; values.len()];
    let base: Vec<_> = (0..values.len()).map(|i| {
        if quaternion || matches!(mix, MixMode::AxisAngle) { return property_default(path, i as i32, mix); }
        let value = default(i).unwrap_or_else(|| property_default(path, i as i32, mix));
        if value == 0. && matches!(mix, MixMode::Multiply) { 1. } else { value }
    }).collect();
    let mut snapshot = base.clone();
    let mut load = |strip: &SelectedStrip, channels: &mut [Option<f32>]| -> Result<()> {
        let action = match decoded.entry(strip.action) {
            std::collections::btree_map::Entry::Occupied(v) => v.into_mut(),
            std::collections::btree_map::Entry::Vacant(v) => v.insert(action(strip.action)?),
        };
        clip_channels(strip, action, path, channels, &mut stacks)
    };
    for strip in upper.iter().rev() {
        let EvaluatedStrip::Clip(strip) = strip else {
            block_transition_channels(strip, &mut result, &mut channels, quaternion, &mut load)?;
            continue;
        };
        load(strip, &mut channels)?;
        if quaternion && strip.blend_mode == NLASTRIP_MODE_COMBINE && channels.iter().any(Option::is_some) {
            if result.iter().any(Option::is_none) { result.fill(None); break; }
            let q = read_quat(&result, &base) * power(read_quat(&channels, &base), strip.influence).conjugate();
            write_quat(&mut result, q);
        } else {
            for (i, out) in result.iter_mut().enumerate() {
                if let (Some(value), Some(upper)) = (*out, channels[i]) {
                    *out = remove_upper(strip.blend_mode, mix, value, upper, strip.influence, base[i]);
                }
            }
        }
    }
    if result.iter().all(Option::is_none) { return Ok(Some(Vec::new())); }
    for strip in &lower {
        forward_property(strip, &mut snapshot, &mut channels, mix, &base, quaternion, &mut load)?;
    }
    if quaternion && target.blend_mode == NLASTRIP_MODE_COMBINE {
        if result.iter().any(Option::is_none) { return Ok(Some(Vec::new())); }
        let q = power(quat(std::array::from_fn(|i| snapshot[i])).conjugate() * read_quat(&result, &base), target.influence.recip());
        write_quat(&mut result, q);
    } else {
        for (i, out) in result.iter_mut().enumerate() {
            *out = out.and_then(|value| remove_lower(target.blend_mode, mix, value, snapshot[i], target.influence, base[i]));
        }
    }
    Ok(Some(result.into_iter().enumerate().filter_map(|(i, value)| {
        value.filter(|x| x.is_finite()).map(|x| (i as i32, x))
    }).collect()))
}
