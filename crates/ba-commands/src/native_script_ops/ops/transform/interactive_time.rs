//! Cursor gestures of the time editors: `TIME_*` modes and Graph/NLA moves with frame snapping.

use super::*;
use super::snapping::FrameSnap;
use super::interactive::{PointerMotion, TransformContext, TransformPreview, TransformRay};

#[derive(Clone, Copy, PartialEq)]
pub(super) enum TimeMode {
    Translate,
    Scale,
    Extend,
    Slide,
}

impl TimeMode {
    fn name(self) -> &'static str {
        match self {
            Self::Translate => "TIME_TRANSLATE",
            Self::Scale => "TIME_SCALE",
            Self::Extend => "TIME_EXTEND",
            Self::Slide => "TIME_SLIDE",
        }
    }
}

pub(super) struct TimeDrag {
    pub(super) mode: TimeMode,
    cfra: f64,
    /// Scene time of the element the header and snapping follow.
    anchor: f64,
    /// The frame range a time slide stretches.
    range: (f64, f64),
    pointer: Option<PointerMotion>,
    end: f64,
    pub(super) snap: Option<FrameSnap>,
}

/// The time mode of a gesture, when the operator and editor make one.
pub(super) fn time_mode(operator: &str, kwargs: &Kw, editor: i64) -> Option<TimeMode> {
    let mode = match operator {
        "transform.transform" => match kwargs.get("mode").and_then(Value::as_str)? {
            "TIME_TRANSLATE" => TimeMode::Translate,
            "TIME_SCALE" => TimeMode::Scale,
            "TIME_EXTEND" => TimeMode::Extend,
            "TIME_SLIDE" => TimeMode::Slide,
            _ => return None,
        },
        // The dope sheet's move and scale keys run the time modes.
        "transform.translate" if editor == 12 => TimeMode::Translate,
        "transform.resize" if editor == 12 => TimeMode::Scale,
        _ => return None,
    };
    let applies = match mode {
        TimeMode::Translate => matches!(editor, 8 | 12),
        TimeMode::Scale => matches!(editor, 12 | 13),
        TimeMode::Extend => matches!(editor, 2 | 8 | 12 | 13),
        TimeMode::Slide => editor == 12,
    };
    applies.then_some(mode)
}

impl TimeDrag {
    pub(super) fn begin(e: &NativeEngine, t: &Targets, mode: TimeMode, editor: i64, space: Handle, kwargs: &Kw, initial_ray: Option<TransformRay>) -> Rna<Option<Self>> {
        let scene = t.scene(e)?;
        let cfra = f64::from(e.value(scene)?.int("r.cfra") as i32);
        let neutral = Kw::new();
        let options = Options::parse(Kind::Translate, &neutral)?;
        let Some((pivot, _)) = super::editor::interactive_transform_space(e, t, editor, space, &options, Kind::Translate)? else { return Ok(None); };
        let range = if mode == TimeMode::Slide { super::editor::selected_time_range(e, t, space)? } else { (0., 0.) };
        let drivers = editor == 2 && e.value(space)?.int("mode") == 1;
        let elements = kwargs.get("snap_elements").map(snapping::element_bits);
        let snap = FrameSnap::read(e, scene, 12, drivers, false, elements)?;
        let start = initial_ray.map(frame_of).transpose()?;
        Ok(Some(Self { mode, cfra, anchor: pivot.x, range,
            pointer: start.map(|frame| PointerMotion::new(DVec3::X * frame)), end: start.unwrap_or(0.), snap }))
    }

    /// The operator value of a pointer position, snapped as the gesture's header shows it.
    pub(super) fn pointer(&mut self, ray: TransformRay, precision: bool) -> Rna<Option<f64>> {
        let raw = frame_of(ray)?;
        let Some(pointer) = &mut self.pointer else {
            self.pointer = Some(PointerMotion::new(DVec3::X * raw));
            self.end = raw;
            return Ok(None);
        };
        let start = pointer.start.x;
        // Translate, Extend and Slide read the unscaled event coordinate.
        let factor = if precision && self.mode == TimeMode::Scale { 0.1 } else { 1. };
        let x = pointer.sample(DVec3::X * raw, factor).x;
        self.end = x;
        Ok(Some(match self.mode {
            TimeMode::Translate | TimeMode::Extend => self.snapped_delta(x - start),
            TimeMode::Scale => {
                let base = start - self.cfra;
                if base.abs() > 1e-6 { (x - self.cfra) / base } else { 1. }
            }
            TimeMode::Slide => {
                let (low, high) = self.range;
                if high > low { (2. * (x - start) / (high - low)).clamp(-1., 1.) } else { 0. }
            }
        }))
    }

    pub(super) fn numeric(&mut self, value: f64) {
        if self.mode == TimeMode::Slide {
            let start = self.pointer.get_or_insert_with(|| PointerMotion::new(DVec3::X * self.end)).start.x;
            self.end = start + (self.range.1 - self.range.0) * value / 2.;
        }
    }

    pub(super) fn snapped_delta(&self, delta: f64) -> f64 {
        self.snap.as_ref().map_or(delta, |snap| snap.apply(self.anchor, self.anchor + delta) - self.anchor)
    }

    pub(super) fn kwargs(&self, value: f64) -> Value {
        json!({"mode": self.mode.name(), "value": [value, 0., 0., 0.]})
    }

    /// The pointer positions a committed time slide reads.
    pub(super) fn event(&self) -> Option<Value> {
        (self.mode == TimeMode::Slide).then(|| {
            let start = self.pointer.as_ref().map_or(self.end, |motion| motion.start.x);
            json!({"mouse_view_x": start, "end_mouse_view_x": self.end})
        })
    }

    pub(super) fn preview(&self, operator: &str, value: f64) -> TransformPreview {
        let (name, matrix) = match self.mode {
            TimeMode::Translate => ("DeltaX", DMat4::from_translation(DVec3::X * value)),
            TimeMode::Extend => ("DeltaX", DMat4::from_translation(DVec3::X * value)),
            TimeMode::Scale => ("ScaleX", DMat4::from_translation(DVec3::X * self.cfra * (1. - value))
                * DMat4::from_scale(DVec3::new(value, 1., 1.))),
            TimeMode::Slide => ("TimeSlide", DMat4::IDENTITY),
        };
        TransformPreview {
            operator: operator.into(), header: format!("{name}: {value:.4}"), pivot: [self.cfra, 0., 0.],
            orientation: DMat3::IDENTITY.to_cols_array_2d(), constraint: [false; 3], values: json!(value),
            matrix: matrix.to_cols_array(), mesh_positions: Vec::new(), uv_positions: Vec::new(),
            view2d_bounds: None, proportional_radius: None, snap: self.snap.is_some(),
        }
    }
}

/// Time editor rays are given in view space, whose X is the frame.
fn frame_of(ray: TransformRay) -> Rna<f64> {
    let origin = DVec3::from_array(ray.origin);
    let direction = DVec3::from_array(ray.direction);
    if !origin.is_finite() || !direction.is_finite() { return Err(ShimError::value("non-finite transform ray")); }
    let t = if direction.z.abs() > 1e-12 { -origin.z / direction.z } else { 0. };
    Ok(origin.x + direction.x * t)
}
