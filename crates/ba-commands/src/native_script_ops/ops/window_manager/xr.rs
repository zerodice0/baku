use super::{super::*, CANCEL, DONE, MODAL, PASS, flag, text};
use ba_core::dom::xr::{self, Pose, navigation::{self, Fly, FlyDirection, Grab, TeleportHit}};
use glam::{Quat, Vec3};

pub(super) fn poll_session(engine: &NativeEngine, _: &Targets, _: &str) -> bool { engine.xr_sample().ready }

pub(super) fn toggle(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() { return Err(ShimError::unsupported("Embedded scripts may not toggle an XR session")); }
    match run.engine.xr_toggle() {
        Ok(()) => Ok(DONE),
        Err(error) => {
            let report = error.to_string();
            run.engine.record_info_report(report.clone(), "ERROR", None);
            warnings.push(report);
            Ok(if error.is::<xr::SessionUnavailable>() { DONE } else { CANCEL })
        }
    }
}

pub(super) fn reset(run: &mut Run<'_>, kwargs: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    run.engine.xr_reset_navigation(flag(kwargs, "location", true)?, flag(kwargs, "rotation", true)?, flag(kwargs, "scale", true)?);
    Ok(DONE)
}

fn event(targets: &Targets) -> Option<&Value> {
    let event = targets.member_value("event")?;
    let kind = event.get("type")?.as_str()?;
    if matches!(kind, "XR_ACTION" | "EVT_XR_ACTION") { Some(event) } else { None }
}

fn release(event: &Value) -> bool { event.get("value").and_then(Value::as_str) == Some("RELEASE") }
fn status(event: &Value) -> &'static str { if release(event) { DONE } else { MODAL } }

fn vector<const N: usize>(value: &Value) -> Option<[f32; N]> {
    let array = value.as_array()?;
    if array.len() != N { return None; }
    let mut output = [0.; N];
    for (out, v) in output.iter_mut().zip(array) { *out = v.as_f64()? as f32; }
    Some(output)
}

fn rotation(value: &Value) -> Option<Quat> {
    let [w, x, y, z] = vector(value)?;
    let rotation = Quat::from_xyzw(x, y, z, w);
    (rotation.length_squared() > f32::EPSILON).then(|| rotation.normalize())
}

fn pose(event: &Value, loc: &str, rot: &str) -> Option<Pose> {
    Some(Pose { position: Vec3::from_array(vector(event.get(loc)?)?), rotation: rotation(event.get(rot)?)? })
}

fn live_pose(sample: xr::Sample, event: &Value) -> Option<Pose> {
    pose(event, "controller_location", "controller_rotation").or_else(|| {
        let index = event.get("controller_index").and_then(Value::as_u64).unwrap_or(0) as usize;
        sample.aim.get(index).copied().flatten()
    })
}

fn number(value: Option<&Value>, default: f32) -> f32 { value.and_then(Value::as_f64).map_or(default, |x| x as f32) }

pub(super) fn grab(run: &mut Run<'_>, k: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !targets.invoked() { return Ok(CANCEL); }
    let Some(event) = event(targets) else { return Ok(PASS); };
    let state = run.engine.xr_sample();
    let previous = [pose(event, "previous_controller_location", "previous_controller_rotation"),
        pose(event, "previous_controller_location_other", "previous_controller_rotation_other")];
    let current = [live_pose(state, event), pose(event, "controller_location_other", "controller_rotation_other")];
    let options = Grab { location: flag(k, "lock_location", false)?, elevation: flag(k, "lock_location_z", false)?,
        rotation: flag(k, "lock_rotation", false)?, upright: flag(k, "lock_rotation_z", false)?, scale: flag(k, "lock_scale", false)? };
    if let Some((pose, scale)) = navigation::grab(state, previous, current, options) {
        run.engine.xr_set_navigation(Some(pose.position), Some(pose.rotation), Some(scale));
    }
    Ok(status(event))
}

pub(super) fn fly(run: &mut Run<'_>, k: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !targets.invoked() { return Ok(CANCEL); }
    let Some(event) = event(targets) else { return Ok(PASS); };
    if release(event) { return Ok(DONE); }
    let state = run.engine.xr_sample();
    let key = |standard, alt| if state.swap_hands { alt } else { standard };
    let mode = text(k, key("mode", "alt_mode"), "VIEWER_FORWARD")?;
    let direction = FlyDirection::parse(mode).ok_or_else(|| ShimError::value(format!("Invalid XR fly mode {mode:?}")))?;
    let p = k.get("speed_interpolation0").and_then(vector::<2>);
    let q = k.get("speed_interpolation1").and_then(vector::<2>);
    let options = Fly { direction, lock_elevation: flag(k, key("lock_location_z", "alt_lock_location_z"), false)?,
        lock_direction: flag(k, key("lock_direction", "alt_lock_direction"), false)?, frame_based: flag(k, "speed_frame_based", false)?,
        turn_factor: number(k.get("turn_speed_factor"), 1. / 3.).clamp(0., 1.),
        fly_factor: number(k.get("fly_speed_factor"), 1. / 3.).clamp(0., 1.),
        interpolation: (p.is_some() || q.is_some()).then(|| [p.unwrap_or([0., 0.])[1], q.unwrap_or([1., 1.])[1]]),
        snap_threshold: number(k.get("snap_turn_threshold"), 0.95), threshold: number(event.get("float_threshold"), 0.),
        snap: event.get("snap_turn").and_then(Value::as_bool).unwrap_or(true),
        invert: event.get("invert_rotation").and_then(Value::as_bool).unwrap_or(false),
        turn_amount: number(event.get("turn_amount"), std::f32::consts::FRAC_PI_6),
        turn_speed: number(event.get("turn_speed"), std::f32::consts::FRAC_PI_2),
    };
    let input = event.get("state").and_then(vector::<2>).map_or(1., |[x, y]| x.hypot(y));
    let begin = event.get("initial_viewer_rotation").and_then(rotation).unwrap_or(state.viewer.rotation);
    let mut snapped = event.get("snap_done").and_then(Value::as_bool).unwrap_or(false);
    let pose = options.movement(state, live_pose(state, event).unwrap_or_default(), begin, input,
        number(event.get("delta_time"), 0.).max(0.), &mut snapped);
    run.engine.xr_set_navigation(Some(pose.position), Some(pose.rotation), None);
    Ok(MODAL)
}

pub(super) fn teleport(run: &mut Run<'_>, k: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !targets.invoked() { return Ok(CANCEL); }
    let Some(event) = event(targets) else { return Ok(PASS); };
    let state = run.engine.xr_sample();
    let Some(controller) = live_pose(state, event) else { return Ok(CANCEL); };
    let selectable = flag(k, "selectable_only", true)?;
    let engine = &mut *run.engine;
    let layer = targets.member("view_layer").map_or_else(|| engine.view_layer(), Ok)?;
    let result = navigation::teleport(state, controller, number(k.get("force"), 8.5).max(0.), number(k.get("range"), 0.15).max(0.),
        |from, direction, distance| engine.scene_ray_cast_layer_filtered(layer, from.to_array(), direction.to_array(), distance, |object| {
            !selectable || engine.value(object).is_ok_and(|v| v.int("visibility_flag") & 2 == 0)
        }).map(|hit| hit.map(|h| (Vec3::from_array(h.position), Vec3::from_array(h.normal)))))?;
    if release(event) && result.hit != TeleportHit::Miss { engine.xr_set_navigation(Some(result.location), None, None); }
    Ok(status(event))
}

pub(super) fn swap(run: &mut Run<'_>, _: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !targets.invoked() { return Ok(CANCEL); }
    let Some(event) = event(targets) else { return Ok(PASS); };
    run.engine.xr_swap_hands(!release(event));
    Ok(status(event))
}
