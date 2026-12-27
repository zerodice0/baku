//! Transform modes that edit a point channel (tilt, radius, opacity) instead of positions.

use super::*;
use ba_core::dom::transform::{GeometryPoint, ValueTarget};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum ValueMode {
    Tilt,
    CurveShrink,
    MaskShrink,
    Opacity,
    Envelope,
    Roll,
    Crease,
}

impl ValueMode {
    fn channel(self, target: ValueTarget) -> Option<&'static str> {
        use ValueTarget::*;
        Some(match (target, self) {
            (Knot | SplinePoint | Curves | GreasePencil, Self::CurveShrink) => "radius",
            (Knot | Curves | GreasePencil, Self::Tilt) => "tilt",
            (GreasePencil, Self::Opacity) => "opacity",
            // Poly and NURBS points expose tilt to every other value mode.
            (SplinePoint, _) => "tilt",
            // Curves, Grease Pencil and knots have no crease value.
            (Knot | Curves | GreasePencil, Self::Crease) => return None,
            // Metaball elements expose their radius (or stiffness) to every value mode.
            (Meta, _) => "radius",
            _ => return None,
        })
    }

    /// Envelope and roll apply to every transformed point regardless of its falloff weight.
    fn ignores_weight(self) -> bool {
        matches!(self, Self::Envelope | Self::Roll)
    }

    fn apply(self, value: f32, amount: f32, weight: f32, from_zero: bool) -> f32 {
        let blend = |next: f32| value + (next - value) * weight;
        match self {
            Self::Tilt => value + amount * weight,
            Self::CurveShrink => blend(if value == 0. && amount > 1. { amount - 1. } else { value * amount }).max(0.),
            Self::MaskShrink => {
                let next = blend(if from_zero { value + (amount - 1.) * 0.01 } else { value * amount });
                if next <= 0. { 0.001 } else { next }
            }
            Self::Opacity => blend(value * amount).clamp(0., 1.),
            Self::Envelope => if value != 0. { value * amount } else { amount },
            Self::Roll => value - amount,
            Self::Crease => blend((value + amount).clamp(0., 1.)),
        }
    }

    /// The new start frame of a sequencer strip.
    fn strip_frame(self, frame: f64, amount: f64) -> f64 {
        match self {
            Self::Tilt => frame + amount,
            Self::CurveShrink | Self::Envelope => frame * amount,
            Self::MaskShrink => if frame == 0. { amount } else { frame * amount },
            Self::Opacity => (frame * amount).clamp(0., 1.),
            Self::Roll => frame - amount,
            Self::Crease => (frame + amount).clamp(0., 1.),
        }
    }
}

pub(super) fn tilt_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && t.active(e).is_some_and(|o| e.value(o).is_ok_and(|v| match v.int("type") {
        2 => v.follow("data").is_some_and(|d| d.int("flag") & 1 != 0),
        _ => true,
    }))
}

/// Cumulative distance from the nearest selected control point along one spline.
fn chain_distances(points: &[DVec3], selected: &[bool], cyclic: bool) -> Vec<f64> {
    let n = points.len();
    let mut distance: Vec<_> = selected.iter().map(|&s| if s { 0. } else { f64::INFINITY }).collect();
    let steps = if cyclic { 2 * n } else { n };
    for step in 1..steps {
        let (i, previous) = (step % n, (step - 1) % n);
        distance[i] = f64::min(distance[i], distance[previous] + points[i].distance(points[previous]));
    }
    for step in (0..steps.saturating_sub(1)).rev() {
        let (i, next) = (step % n, (step + 1) % n);
        distance[i] = f64::min(distance[i], distance[next] + points[i].distance(points[next]));
    }
    distance
}

pub(super) fn run(e: &mut NativeEngine, k: &Kw, t: &Targets, mode: ValueMode) -> Rna<&'static str> {
    let amount = scalar(k, "value", 0.)?;
    let amount = match mode {
        ValueMode::Tilt | ValueMode::Roll => snapping::angle(e, t, k, Motion::Other, amount)?,
        ValueMode::Crease => snapping::increment(e, t, k, Motion::Other, amount.min(1.), 0.1)?,
        _ => snapping::increment(e, t, k, Motion::Other, amount, 0.1)?,
    } as f32;
    let mut args = k.clone();
    args.remove("value");
    let mut options = Options::parse(Kind::Translate, &args)?;
    let still = Mode::Affine(Change::Move(DVec3::ZERO));
    if let Some((space, _)) = t.area_space(e) && space != 1 {
        if space == 8 {
            return editor::strip_frames(e, t, |frame| mode.strip_frame(frame, f64::from(amount)));
        }
        // The dope sheet treats tilt as a frame offset; other editors have no value channel.
        let shift = if mode == ValueMode::Tilt && space == 12 { f64::from(amount) } else { 0. };
        return dispatch(e, t, &options, Mode::Affine(Change::Move(DVec3::X * shift)));
    }
    let Some(active) = t.active(e) else { return dispatch(e, t, &options, still); };
    let record = e.value(active)?;
    let typ = record.int("type");
    if record.int("mode") & 1 == 0 { return dispatch(e, t, &options, still); }
    if typ == 1 {
        return if prepare_edit(e, t, None)?.is_empty() { CANCELLED } else { FINISHED };
    }
    resolve_proportional(e, t, k, &mut options)?;
    let connected = flag(k, "use_proportional_connected")?;
    let scene = t.scene(e)?;
    let mut batches = Vec::new();
    let mut seen = HashSet::new();
    for object in std::iter::once(active).chain(t.selected(e)?) {
        let v = e.value(object)?;
        if v.int("type") != typ || v.int("mode") & 1 == 0 { continue; }
        if let Some(data) = e.ptr(object, "data")? && !seen.insert(data) { continue; }
        let world = object_world_dmat4(e, object)?;
        for group in e.transform_geometry(object, scene)? {
            batches.push((world * group.local_to_object, group));
        }
    }
    if !batches.iter().any(|(_, g)| g.points.iter().any(|p| p.selected && !p.hidden)) { return CANCELLED; }
    let place = |world: DMat4, p: &GeometryPoint| world.transform_point3(DVec3::from_array(p.position.map(f64::from)));
    let sources: Vec<_> = if options.proportional.is_some() {
        batches.iter().flat_map(|(world, g)| g.points.iter().filter(|p| p.selected && !p.hidden).map(|p| place(*world, p))).collect()
    } else { Vec::new() };
    let mut edits = Vec::with_capacity(batches.len());
    for (world, group) in &batches {
        let mut channel = None;
        let mut points = Vec::new();
        for i in 0..group.points.len() {
            if let Some(name) = mode.channel(group.value_target(e, i)?) {
                channel = Some(name);
                points.push(i);
            }
        }
        let Some(channel) = channel else { continue; };
        let chain = if connected && options.proportional.is_some() && group.stride() * points.len() == group.points.len() {
            let positions: Vec<_> = points.iter().map(|&i| place(*world, &group.points[i])).collect();
            let selected: Vec<_> = points.iter().map(|&i| group.points[i].selected).collect();
            Some(chain_distances(&positions, &selected, group.is_cyclic()))
        } else { None };
        let weighted: Vec<_> = points.iter().enumerate().filter_map(|(row, &i)| {
            let p = &group.points[i];
            if p.hidden || !p.selected && options.proportional.is_none() { return None; }
            let weight = match &chain {
                Some(chain) => influence(DVec3::X * chain[row], p.selected, &[DVec3::ZERO], options.proportional),
                None => influence(place(*world, p), p.selected, &sources, options.proportional),
            };
            (weight > 0. || mode.ignores_weight()).then_some((i, weight as f32))
        }).collect();
        edits.push((group, channel, e.transform_values(group, channel)?, weighted));
    }
    let from_zero = mode == ValueMode::MaskShrink && amount > 1.
        && edits.iter().all(|(_, _, values, weighted)| weighted.iter().all(|&(i, _)| values[i] < 0.001));
    for (group, channel, values, weighted) in edits {
        let updates: Vec<_> = weighted.into_iter().filter_map(|(i, weight)| {
            let next = mode.apply(values[i], amount, weight, from_zero);
            (next != values[i]).then_some((i, next))
        }).collect();
        e.write_transform_values(group, channel, &updates)?;
    }
    FINISHED
}
