use super::*;
use super::edge_slide::{Plan as SlidePlan, Slide};

#[derive(Clone, Default)]
pub struct TransformContext {
    pub area: Option<Handle>,
    pub region: Option<Handle>,
    pub scene: Option<Handle>,
    pub active_object: Option<Handle>,
    pub selected_objects: Option<Vec<Handle>>,
    pub initial_ray: Option<TransformRay>,
}

#[derive(Clone, Copy, serde::Serialize, serde::Deserialize)]
pub struct TransformRay {
    pub origin: [f64; 3],
    pub direction: [f64; 3],
}

#[derive(Clone, serde::Serialize, serde::Deserialize)]
#[serde(tag = "kind", content = "data", rename_all = "snake_case")]
pub enum TransformInput {
    Values(Value),
    CursorRay(TransformRay),
}

#[derive(Clone, serde::Serialize)]
pub struct TransformPreview {
    pub operator: String,
    pub header: String,
    pub pivot: [f64; 3],
    pub orientation: [[f64; 3]; 3],
    pub constraint: [bool; 3],
    pub values: Value,
    pub matrix: [f64; 16],
    /// Sparse mesh-local positions grouped by Object's serialized ID address.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub mesh_positions: Vec<(u64, Vec<(usize, [f32; 3])>)>,
    /// Sparse UV positions grouped by Object's serialized ID address, with face-corner indices.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    pub uv_positions: Vec<(u64, Vec<(usize, [f32; 2])>)>,
    /// The detached viewport rectangle after edge panning: left, right, bottom, top.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub view2d_bounds: Option<[f32; 4]>,
    pub proportional_radius: Option<f64>,
    pub snap: bool,
}

pub struct InteractiveTransform {
    op: &'static super::super::Op,
    kind: Kind,
    targets: Targets,
    kwargs: Kw,
    generation: u64,
    frame: (i32, f32),
    pivot: DVec3,
    basis: DMat3,
    editor: i64,
    editor_scale: DVec3,
    ray_normal: DVec3,
    pointer: Option<PointerMotion>,
    snap_increment: f64,
    /// The step while the precision modifier is held.
    precision_increment: f64,
    precision: bool,
    absolute_grid: bool,
    geometry_snap: Option<super::interactive_snap::SnapGeometry>,
    align: bool,
    align_axis: Option<DVec3>,
    snap_alignment: Option<(DVec3, DVec3)>,
    mesh: Option<MeshEditPlan>,
    pan: Option<super::interactive_pan::ViewPan>,
    slide: Option<(SlidePreviewPlan, DVec3)>,
    time: Option<super::interactive_time::TimeDrag>,
    /// Frame snapping of Graph and NLA moves.
    frame_snap: Option<super::snapping::FrameSnap>,
    face: Option<FaceSnap>,
    preview: TransformPreview,
}

/// Dampen only new pointer motion, so a modifier change doesn't move the preview.
pub(super) struct PointerMotion {
    pub(super) start: DVec3,
    previous: DVec3,
    cursor: DVec3,
    angle: f64,
}

impl PointerMotion {
    pub(super) fn new(start: DVec3) -> Self {
        Self { start, previous: start, cursor: start, angle: 0. }
    }

    pub(super) fn sample(&mut self, point: DVec3, factor: f64) -> DVec3 {
        self.cursor += (point - self.previous) * factor;
        self.previous = point;
        self.cursor
    }

    fn turn(&mut self, point: DVec3, pivot: DVec3, scale: DVec3, normal: DVec3, factor: f64) -> f64 {
        let project = |p: DVec3| {
            let offset = (p - pivot) * scale;
            offset - normal * offset.dot(normal)
        };
        let (from, to) = (project(self.previous), project(point));
        if from.length_squared() > 1e-20 && to.length_squared() > 1e-20 {
            self.angle += signed_angle(from, to, normal) * factor;
            self.previous = point;
        } else if to.length_squared() > 1e-20 {
            self.previous = point;
        }
        self.angle
    }
}

fn signed_angle(from: DVec3, to: DVec3, normal: DVec3) -> f64 {
    normal.dot(from.cross(to)).atan2(from.dot(to) - from.dot(normal) * to.dot(normal))
}

enum SlidePreviewPlan {
    Mesh(SlidePlan),
    Uv(super::editor::UvSlidePlan),
}

impl SlidePreviewPlan {
    fn plan(&self) -> &SlidePlan {
        match self { Self::Mesh(plan) => plan, Self::Uv(uv) => &uv.plan }
    }
}

impl InteractiveTransform {
    pub fn begin(e: &NativeEngine, operator: &str, context: TransformContext, mut kwargs: Kw) -> Rna<Option<Self>> {
        let operator = operator.strip_prefix("bpy.ops.").unwrap_or(operator);
        let explicit_selected = context.selected_objects.is_some();
        let mut targets = Targets {
            area: context.area, region: context.region, scene: context.scene,
            override_active: context.active_object, selected: context.selected_objects,
            explicit_selected, ..Targets::default()
        };
        let space = targets.area_space(e);
        let editor = space.map_or(1, |(kind, _)| kind);
        let active = targets.active(e);
        if let Some(mode) = super::interactive_time::time_mode(operator, &kwargs, editor) {
            let Some((_, space)) = space else { return Ok(None); };
            if targets.selected.is_none() { targets.selected = Some(targets.selected(e)?); }
            let Some(drag) = super::interactive_time::TimeDrag::begin(e, &targets, mode, editor, space, &kwargs, context.initial_ray)? else { return Ok(None); };
            let op = super::super::extension("transform.transform").ok_or_else(|| ShimError::missing("transform.transform"))?;
            let value = scalar(&kwargs, "value", 0.).unwrap_or(if mode == super::interactive_time::TimeMode::Scale { 1. } else { 0. });
            let preview = drag.preview(op.id, value);
            let kwargs = drag.kwargs(value).as_object().unwrap().clone();
            return Ok(Some(Self {
                op, kind: Kind::Translate, targets, kwargs, generation: e.doc_generation(), frame: (e.frame(), e.subframe()),
                pivot: DVec3::from_array(preview.pivot), basis: DMat3::IDENTITY, editor, editor_scale: DVec3::ONE,
                ray_normal: DVec3::Z, pointer: None, snap_increment: 0., precision_increment: 0., precision: false, absolute_grid: false, geometry_snap: None,
                slide: None, time: Some(drag), frame_snap: None, face: None, preview, align: false, align_axis: None,
                snap_alignment: None, mesh: None, pan: None,
            }));
        }
        let slide = match operator {
            "transform.edge_slide" => Some(Slide::Edge),
            "transform.vert_slide" => Some(Slide::Vertex),
            _ => None,
        };
        let kind = match operator {
            "transform.translate" | "transform.edge_slide" | "transform.vert_slide" => Kind::Translate,
            "transform.rotate" => Kind::Rotate,
            "transform.resize" => Kind::Resize,
            "transform.trackball" => Kind::Trackball,
            _ => return Err(ShimError::unsupported(format!("interactive {operator}"))),
        };
        let op = super::super::extension(operator).ok_or_else(|| ShimError::missing(operator))?;
        if let Some(key) = kwargs.keys().find(|k| !op.keys.contains(&k.as_str())) {
            return Err(ShimError::unsupported(format!("{operator}.{key}")));
        }
        let raw = active.map(|h| e.value(h)).transpose()?;
        let flags = raw.map_or(0, |v| v.int("mode"));
        let edit = flags == 1;
        let object_mode = if edit { "EDIT" } else if flags == 64 { "POSE" } else { "OBJECT" };
        if !(op.poll)(e, &targets, object_mode) { return Ok(None); }
        if targets.selected.is_none() { targets.selected = Some(targets.selected(e)?); }
        targets.override_active = active;
        if let Some(slide) = slide {
            let (plan, pivot, editor_scale, ray_normal, ray_start) = if let Some((6, space)) = space
                && e.value(space)?.int("mode") == 3
            {
                let ray_start = context.initial_ray.map(|ray| ray_plane(ray, DVec3::ZERO, DVec3::Z)).transpose()?;
                let Some(plan) = super::editor::UvSlidePlan::read(e, &kwargs, &targets, space, slide, ray_start)? else { return Ok(None); };
                let (pivot, editor_scale) = (plan.pivot, plan.aspect.extend(1.));
                (SlidePreviewPlan::Uv(plan), pivot, editor_scale, DVec3::Z, ray_start)
            } else {
                if editor != 1 { return Ok(None); }
                let Some(active) = active else { return Ok(None); };
                let neutral = Kw::new();
                let options = Options::parse(Kind::Translate, &neutral)?;
                let Some(pivot) = pivot_3d(e, &targets, active, flags, &options)? else { return Ok(None); };
                let view = super::super::viewport::Viewport::from_context(e, &targets).ok();
                let ray_normal = view.map_or(DVec3::Z, |v| v.inverse_view.z_axis.truncate().normalize_or_zero().as_dvec3());
                let ray_start = context.initial_ray.map(|ray| ray_plane(ray, pivot, ray_normal)).transpose()?;
                let Some(plan) = SlidePlan::read(e, &kwargs, &targets, slide, ray_start, false)? else { return Ok(None); };
                (SlidePreviewPlan::Mesh(plan), pivot, DVec3::ONE, ray_normal, ray_start)
            };
            let value = plan.plan().clamp_value(scalar(&kwargs, "value", 0.)?);
            let direction = DVec3::from_array(array(&kwargs, "direction", [0.; 3])?) * editor_scale;
            let preview = slide_preview(op.id, pivot, &plan, value, direction)?;
            return Ok(Some(Self {
                op, kind, targets, kwargs, generation: e.doc_generation(), frame: (e.frame(), e.subframe()),
                pivot, basis: DMat3::IDENTITY, editor, editor_scale, ray_normal, pointer: ray_start.map(PointerMotion::new),
                snap_increment: 0., precision_increment: 0., precision: false, absolute_grid: false, geometry_snap: None, slide: Some((plan, direction)), preview,
                align: false, align_axis: None, snap_alignment: None, mesh: None, pan: None, time: None,
                frame_snap: None, face: None,
            }));
        }
        kwargs.entry("value").or_insert_with(|| match kind {
            Kind::Translate => json!([0., 0., 0.]),
            Kind::Resize => json!([1., 1., 1.]),
            Kind::Trackball => json!([0., 0.]),
            _ => json!(0.),
        });
        let tool = e.value(targets.scene(e)?)?.follow("toolsettings");
        if let Some(settings) = tool {
            if !kwargs.contains_key("use_proportional_edit") {
                let flags = settings.int("proportional_edit");
                let enabled = match editor {
                    2 => settings.int("proportional_fcurve") != 0,
                    12 => settings.int("proportional_action") != 0,
                    1 if object_mode == "OBJECT" => settings.int("proportional_objects") != 0,
                    1 => flags & 1 != 0,
                    _ => false,
                };
                if enabled {
                    kwargs.insert("use_proportional_edit".into(), json!(true));
                    kwargs.entry("use_proportional_connected").or_insert(json!(flags & 2 != 0));
                    kwargs.entry("use_proportional_projected").or_insert(json!(flags & 4 != 0));
                }
            }
            if flag(&kwargs, "use_proportional_edit")? {
                let radius = f64::from(settings.float("proportional_size"));
                kwargs.entry("proportional_size").or_insert(json!(if radius > 1e-5 { radius } else { 1. }));
                kwargs.entry("proportional_edit_falloff").or_insert(json!(falloff_name(settings.int("prop_mode"))));
            }
            let affected = match kind { Kind::Translate => 1, Kind::Rotate => 2, Kind::Resize => 4, _ => 0 };
            kwargs.entry("snap").or_insert(json!(settings.int("snap_flag") & 1 != 0 && settings.int("snap_transform_mode_flag") & affected != 0));
        }
        if editor == 1 && kind == Kind::Rotate && !constraint(&kwargs)?.contains(&true) && !kwargs.contains_key("orient_axis") && context.area.is_some() {
            kwargs.entry("orient_type").or_insert(json!("VIEW"));
        }
        // Graph and NLA moves snap to frames while animation snapping is on, as a modal move does.
        let frame_snap = if kind == Kind::Translate && matches!(editor, 2 | 13) {
            let drivers = editor == 2 && space.is_some_and(|(_, h)| e.value(h).is_ok_and(|v| v.int("mode") == 1));
            let elements = kwargs.get("snap_elements").map(super::snapping::element_bits);
            let enabled = kwargs.get("snap").and_then(Value::as_bool);
            let snap = if enabled == Some(false) { None } else {
                super::snapping::FrameSnap::read(e, targets.scene(e)?, 12, drivers, false, elements)?
            };
            if snap.is_some() && editor == 2 { kwargs.insert("snap".into(), json!(true)); }
            snap
        } else { None };
        let mut snap_trees = super::snapping::SnapTrees::default();
        let snap_motion = match kind {
            Kind::Translate => Some(Motion::Translate),
            Kind::Rotate => Some(Motion::Rotate),
            Kind::Resize => Some(Motion::Resize),
            _ => None,
        };
        let face = if let Some(motion) = snap_motion {
            FaceSnap::read_cached(e, &targets, &kwargs, motion, flag(&kwargs, "use_proportional_edit")?, &mut snap_trees)?
        } else { None };
        let mut options = Options::parse(kind, &kwargs)?;
        options.face = face.as_ref();
        options.face_view_rotation(kind, space.map(|(space, _)| space));
        // Trackball turns about the screen axes of `persinv`, as the committed operator does.
        if kind == Kind::Trackball && editor == 1
            && let Ok(view) = super::super::viewport::Viewport::from_context(e, &targets)
        {
            let inverse = view.inverse_perspective;
            let [x, y] = [inverse.x_axis, inverse.y_axis].map(|c| c.truncate().as_dvec3().normalize_or_zero());
            options.explicit_frame = Some(DMat3::from_cols(x, y, x.cross(y)));
        }
        let snap = flag(&kwargs, "snap")?;
        let align = editor == 1 && kind == Kind::Translate && (snap || kwargs.contains_key("snap_point"))
            && snap_align_edit(e, &targets, &kwargs)?;
        let mesh = if editor == 1 && edit_poll(e, &targets, object_mode)
            && !options.cursor && !options.texture_space && !options.grease_only
        {
            let Some(plan) = MeshEditPlan::read(e, &targets, &options, Mode::Affine(options.change), None, align)? else { return Ok(None); };
            Some(plan)
        } else { None };
        let view = if editor == 1 { super::super::viewport::Viewport::from_context(e, &targets).ok() } else { None };
        let (pivot, basis, view_normal, editor_scale) = if editor != 1 {
            let Some((pivot, scale)) = super::editor::interactive_transform_space(e, &targets, editor, space.unwrap().1, &options, kind)? else { return Ok(None); };
            (pivot, DMat3::IDENTITY, DVec3::Z, scale)
        } else {
            let Some(active) = active else { return Ok(None); };
            let basis = orientation(e, &targets, active, &options, edit)?;
            let normal = view.map_or(DVec3::Z, |v| v.inverse_view.z_axis.truncate().normalize_or_zero().as_dvec3());
            let pivot = if let Some(plan) = &mesh { plan.pivot }
            else {
                let Some(pivot) = pivot_3d(e, &targets, active, flags, &options)? else { return Ok(None); };
                pivot
            };
            (pivot, basis, normal, DVec3::ONE)
        };
        let ray_normal = if kind == Kind::Rotate && let Change::Rotate(axis, _) = options.change {
            if editor == 1 { (basis * axis).normalize() } else { view_normal * axis.element_sum().signum() }
        } else { view_normal };
        let ray_start = context.initial_ray.map(|ray| ray_plane(ray, pivot, ray_normal)).transpose()?;
        let mut pan = match space {
            Some((_, h)) => super::interactive_pan::ViewPan::read(e, &targets, editor, h, &kwargs)?,
            None => None,
        };
        if let (Some(pan), Some(start)) = (&mut pan, ray_start) { pan.sample(start); }
        let (increment, grid) = match kwargs.get("snap_elements").and_then(Value::as_array) {
            Some(elements) => (
                elements.iter().any(|v| v.as_str() == Some("INCREMENT")),
                elements.iter().any(|v| v.as_str() == Some("GRID")),
            ),
            None => {
                let flags = tool.map_or(1 << 8, |s| s.int("snap_mode"));
                (flags & (1 << 8) != 0, flags & (1 << 7) != 0)
            }
        };
        let absolute_grid = snap && (grid || tool.is_some_and(|s| s.int("snap_flag") & (1 << 5) != 0));
        let snap_increment = if snap && (increment || grid) {
            match kind {
                Kind::Translate => {
                    let grid = targets.area_space(e).and_then(|(_, h)| e.value(h).ok()).map_or(1., |s| f64::from(s.float("grid")));
                    if grid > 1e-10 { grid } else { 1. }
                }
                Kind::Rotate => {
                    let step = tool.map_or(0., |s| f64::from(s.float("snap_angle_increment_3d")));
                    if step > 1e-10 { step } else { 5_f64.to_radians() }
                }
                Kind::Resize => 0.1,
                _ => 0.,
            }
        } else { 0. };
        // Translation and scale steps shrink to a tenth; angles have their own precision setting.
        let precision_increment = if kind == Kind::Rotate && snap_increment > 0. {
            let step = tool.map_or(0., |s| f64::from(s.float("snap_angle_increment_3d_precision")));
            if step > 1e-10 { step } else { 1_f64.to_radians() }
        } else { snap_increment * 0.1 };
        let align_axis = if align && flags == 0 {
            active.map(|h| object_world_dmat4(e, h).map(|m| m.z_axis.truncate())).transpose()?
        } else { None };
        let mut preview = make_preview(op.id, kind, &kwargs, &options, basis, pivot, editor, editor_scale)?;
        if let Some(plan) = &mesh
            && (options.face.is_some() || !plan.uniform_preview(basis))
        {
            preview.mesh_positions = plan.positions(Mode::Affine(options.change), mesh_alignment(align, &kwargs, None)?, options.face)?;
        }
        Ok(Some(Self {
            op, kind, generation: e.doc_generation(), frame: (e.frame(), e.subframe()),
            pivot, basis, editor, editor_scale, ray_normal, pointer: ray_start.map(PointerMotion::new),
            snap_increment, precision_increment, precision: false, absolute_grid,
            geometry_snap: if let Some(view) = view {
                super::interactive_snap::SnapGeometry::read(e, &targets, view, &kwargs, pivot, kind, &mut snap_trees)?
            } else { None },
            preview,
            kwargs, targets, slide: None, align, align_axis, snap_alignment: None, mesh, pan,
            time: None, frame_snap, face,
        }))
    }

    pub fn state(&self) -> &TransformPreview { &self.preview }

    pub fn set_precision(&mut self, on: bool) { self.precision = on; }

    pub fn update(&mut self, input: TransformInput) -> Rna<&TransformPreview> {
        if let Some(drag) = &mut self.time {
            let value = match input {
                TransformInput::Values(value) => {
                    let value = value.as_f64().or_else(|| value.get(0).and_then(Value::as_f64))
                        .filter(|n| n.is_finite()).ok_or_else(|| ShimError::value("a time transform expects a finite value"))?;
                    drag.numeric(value);
                    value
                }
                TransformInput::CursorRay(ray) => {
                    let Some(value) = drag.pointer(ray, self.precision)? else { return Ok(&self.preview); };
                    value
                }
            };
            self.preview = drag.preview(self.op.id, value);
            self.kwargs = drag.kwargs(value).as_object().unwrap().clone();
            return Ok(&self.preview);
        }
        if let Some((plan, direction)) = &mut self.slide {
            let (value, dir) = match input {
                TransformInput::Values(value) => (
                    value.as_f64().filter(|n| n.is_finite())
                        .ok_or_else(|| ShimError::value("slide expects a finite numeric value"))?,
                    *direction,
                ),
                TransformInput::CursorRay(ray) => {
                    let raw = ray_plane(ray, self.pivot, self.ray_normal)?;
                    let Some(pointer) = &mut self.pointer else {
                        self.pointer = Some(PointerMotion::new(raw));
                        return Ok(&self.preview);
                    };
                    let next = pointer.sample(raw, if self.precision { 0.1 } else { 1. });
                    let explicit = DVec3::from_array(array(&self.kwargs, "direction", [0.; 3])?) * self.editor_scale;
                    plan.plan().cursor_value((next - pointer.start) * self.editor_scale, self.ray_normal, explicit)
                }
            };
            self.preview = slide_preview(self.op.id, self.pivot, plan, value, dir)?;
            *direction = dir;
            return Ok(&self.preview);
        }
        let mut alignment = None;
        let value = match input {
            TransformInput::Values(value) => value,
            TransformInput::CursorRay(ray) => {
                let axis = constraint(&self.kwargs)?;
                let plane = ray_plane(ray, self.pivot, self.ray_normal)?;
                let raw = self.pan.as_mut().map_or(plane, |pan| pan.sample(plane));
                let Some(pointer) = &mut self.pointer else {
                    self.pointer = Some(PointerMotion::new(raw));
                    return Ok(&self.preview);
                };
                let factor = if !self.precision { 1. }
                    else if matches!(self.kind, Kind::Rotate | Kind::Trackball) { 1. / 30. }
                    else { 0.1 };
                let start = pointer.start;
                let snap = self.geometry_snap.as_ref().and_then(|geometry| geometry.pair(raw));
                let quantize = |value: f64| {
                    let step = if self.precision { self.precision_increment } else { self.snap_increment };
                    if step > 0. { (value / step).round() * step } else { value }
                };
                match self.kind {
                    Kind::Translate => {
                        let next = pointer.sample(raw, factor);
                        let delta = if let Some((source, target, normal)) = snap {
                            if self.align { alignment = normal.try_normalize().map(|n| (source, n)); }
                            self.basis.inverse() * (target - source)
                        } else if self.absolute_grid && self.snap_increment > 0. {
                            self.basis.inverse() * ((self.pivot + next - start).map(quantize) - self.pivot)
                        } else {
                            (self.basis.inverse() * ((next - start) * self.editor_scale)).map(quantize)
                        };
                        let mut delta = std::array::from_fn::<_, 3, _>(|i| if !axis.contains(&true) || axis[i] { delta[i] } else { 0. });
                        if let Some(frames) = &self.frame_snap {
                            delta[0] = frames.apply(self.pivot.x, self.pivot.x + delta[0]) - self.pivot.x;
                        }
                        json!(delta)
                    }
                    Kind::Resize => {
                        let from = (start - self.pivot) * self.editor_scale;
                        let to = (pointer.sample(raw, factor) - self.pivot) * self.editor_scale;
                        let ratio = snap.and_then(|(source, target, _)| {
                            let v = target - self.pivot;
                            let u = source - self.pivot;
                            let dot = u.dot(v).abs();
                            (dot > 1e-20).then(|| v.length_squared() / dot)
                        }).unwrap_or_else(|| quantize(if from.length_squared() > 1e-20 { to.dot(from) / from.length_squared() } else { 1. }));
                        json!(axis.map(|a| if !axis.contains(&true) || a { ratio } else { 1. }))
                    }
                    Kind::Rotate => {
                        let angle = pointer.turn(raw, self.pivot, self.editor_scale, self.ray_normal, factor);
                        json!(snap.map_or_else(|| quantize(angle), |(source, target, _)|
                            signed_angle(source - self.pivot, target - self.pivot, self.ray_normal)))
                    }
                    Kind::Trackball => {
                        let delta = self.basis.transpose() * ((pointer.sample(raw, factor) - start) * self.editor_scale);
                        json!([delta.y.atan(), -delta.x.atan()])
                    }
                    _ => unreachable!(),
                }
            }
        };
        let initial = self.kwargs.insert("value".into(), value).unwrap();
        let face = self.face.as_ref();
        let preview = Options::parse(self.kind, &self.kwargs).and_then(|mut o| {
            o.face = face;
            o.face_view_rotation(self.kind, Some(self.editor));
            let mut preview = make_preview(self.op.id, self.kind, &self.kwargs, &o, self.basis, self.pivot, self.editor, self.editor_scale)?;
            if let Some(plan) = &self.mesh
                && (o.face.is_some() || !plan.uniform_preview(self.basis))
            {
                preview.mesh_positions = plan.positions(Mode::Affine(o.change), mesh_alignment(self.align, &self.kwargs, alignment)?, o.face)?;
            }
            Ok(preview)
        });
        match preview {
            Ok(mut preview) => {
                preview.view2d_bounds = self.pan.as_ref().and_then(|pan| pan.bounds());
                if let (Some((source, normal)), Some(axis)) = (alignment, self.align_axis) {
                    let rotation = align_rotation(axis, normal);
                    let mut matrix = DMat4::from_quat(rotation);
                    let translation = DMat4::from_cols_array(&preview.matrix).w_axis.truncate();
                    matrix.w_axis = (translation + source - rotation * source).extend(1.);
                    preview.matrix = matrix.to_cols_array();
                }
                self.snap_alignment = alignment;
                self.preview = preview;
                Ok(&self.preview)
            }
            Err(err) => { self.kwargs.insert("value".into(), initial); Err(err) }
        }
    }

    pub fn commit(self, e: &mut NativeEngine) -> Rna<&'static str> {
        if e.doc_generation() != self.generation || (e.frame(), e.subframe()) != self.frame {
            return Err(ShimError::invalid("the transform context changed before commit"));
        }
        let mut targets = self.targets;
        if let Some(event) = self.time.as_ref().and_then(|drag| drag.event()) {
            targets.members.insert("event".into(), super::super::Member::Value(event));
        }
        e.transaction(|e| {
            e.editor_undo_ensure_baseline()?;
            let before = e.checkpoint();
            let result = if let Some((plan, _)) = self.slide {
                match plan {
                    SlidePreviewPlan::Mesh(plan) => plan.write_positions(e, &self.preview.mesh_positions)?,
                    SlidePreviewPlan::Uv(plan) => plan.write(e, &self.preview.uv_positions)?,
                }
            } else if let Some(plan) = self.mesh {
                if self.face.is_none() && plan.uniform_preview(self.basis) {
                    // A uniform preview moves the existing selected vertices on the GPU.
                    // Build the local-space authored coordinates only once, on commit.
                    let change = Options::parse(self.kind, &self.kwargs)?.change;
                    plan.write_uniform(e, change)?
                } else {
                    plan.write(e, &self.preview.mesh_positions)?
                }
            } else if self.snap_alignment.is_some() || self.face.is_some() {
                transform_with_snap(e, &self.kwargs, &targets, self.kind, self.snap_alignment, self.face.as_ref(), false)?
            } else {
                (self.op.run)(e, &self.kwargs, &targets, &mut Vec::new())?
            };
            if result == "FINISHED" {
                if let Some(pan) = self.pan { pan.write(e)?; }
                if e.authored_changed_since(&before) {
                    if self.editor == 1 { e.editor_undo_push_deferred()?; }
                    else { e.editor_undo_push()?; }
                }
            }
            Ok(result)
        })
    }

    pub fn cancel(self) -> &'static str { "CANCELLED" }
}

fn mesh_alignment(align: bool, kwargs: &Kw, cursor: Option<(DVec3, DVec3)>) -> Rna<Option<(DVec3, Option<DVec3>)>> {
    if !align { return Ok(None); }
    if let Some((source, normal)) = cursor { return Ok(Some((normal, Some(source)))); }
    if !kwargs.contains_key("snap_point") { return Ok(None); }
    let normal = DVec3::from_array(array(kwargs, "snap_normal", [0.; 3])?);
    Ok(normal.try_normalize().map(|normal| (normal, None)))
}

fn slide_preview(id: &str, pivot: DVec3, plan: &SlidePreviewPlan, value: f64, direction: DVec3) -> Rna<TransformPreview> {
    let name = if id == "transform.edge_slide" { "Edge Slide" } else { "Vertex Slide" };
    let (mesh_positions, uv_positions) = match plan {
        SlidePreviewPlan::Mesh(plan) => (plan.positions(value, direction)?, Vec::new()),
        SlidePreviewPlan::Uv(plan) => (Vec::new(), plan.positions(value, direction)?),
    };
    Ok(TransformPreview {
        operator: id.into(), header: format!("{name}: {value:.4}"), pivot: pivot.to_array(),
        orientation: DMat3::IDENTITY.to_cols_array_2d(), constraint: [false; 3], values: json!(value),
        matrix: DMat4::IDENTITY.to_cols_array(), mesh_positions, uv_positions,
        view2d_bounds: None, proportional_radius: None, snap: false,
    })
}

fn pivot_3d(e: &NativeEngine, t: &Targets, active: Handle, flags: i64, options: &Options<'_>) -> Rna<Option<DVec3>> {
    let mut centers = Centers::default();
    let scene = t.scene(e)?;
    let world = object_world_dmat4(e, active)?;
    let active_center = if options.cursor {
        let p = DVec3::from_array(e.value(scene)?.floats::<3>("cursor.location").map(f64::from));
        centers.add(p);
        Some(p)
    } else if options.texture_space {
        let data = e.ptr(active, "data")?.ok_or_else(|| ShimError::missing("texture space data"))?;
        let p = world.transform_point3(DVec3::from_array(e.value(data)?.floats::<3>("texspace_location").map(f64::from)));
        centers.add(p);
        Some(p)
    } else if flags == 1 && e.value(active)?.int("type") == 1 {
        for mesh in prepare_edit(e, t, None)? {
            for (i, p) in mesh.coords.chunks_exact(3).enumerate() {
                if mesh.hidden[i] == 0 && mesh.selected[i] != 0 { centers.add(mesh.world.transform_point3(coords(p))); }
            }
        }
        mesh_space::active_pivot(e, t)?
    } else if flags == 1 {
        let mut seen = HashSet::new();
        for obj in std::iter::once(active).chain(t.selected(e)?) {
            if e.value(obj)?.int("mode") != 1 { continue; }
            let Some(data) = e.ptr(obj, "data")? else { continue; };
            if !seen.insert(data) { continue; }
            let world = object_world_dmat4(e, obj)?;
            for group in e.transform_geometry(obj, scene)? {
                let transform = world * group.local_to_object;
                for (index, p) in group.points.iter().enumerate() {
                    if !p.selected || p.hidden { continue; }
                    if let Some(center) = group.center_source(index) {
                        centers.add(transform.transform_point3(DVec3::from_array(group.points[center].position.map(f64::from))));
                    }
                }
            }
        }
        None
    } else if flags == 64 {
        for r in e.pose_transform_rows(active, true)? {
            let matrix = DMat4::from_cols_array(&r.matrix.to_cols_array().map(f64::from));
            centers.add((world * matrix).w_axis.truncate());
        }
        None
    } else if flags == 0 {
        for object in t.selected(e)? {
            let center = if object == active { world.w_axis.truncate() } else {
                DVec3::from_array(e.object_world_origin(object)?.map(f64::from))
            };
            centers.add(center);
        }
        Some(world.w_axis.truncate())
    } else {
        return Err(ShimError::unsupported("interactive transform selection conversion for this object mode"));
    };
    centers.resolve(e, t, options.center, active_center)
}

fn ray_plane(ray: TransformRay, pivot: DVec3, normal: DVec3) -> Rna<DVec3> {
    let origin = DVec3::from_array(ray.origin);
    let direction = DVec3::from_array(ray.direction);
    if !origin.is_finite() || !direction.is_finite() { return Err(ShimError::value("non-finite transform ray")); }
    let d = direction.dot(normal);
    if d.abs() < 1e-12 { return Err(ShimError::value("cursor ray is parallel to the transform plane")); }
    Ok(origin + direction * ((pivot - origin).dot(normal) / d))
}

fn make_preview(id: &str, kind: Kind, kwargs: &Kw, options: &Options<'_>, basis: DMat3, pivot: DVec3, editor: i64, scale: DVec3) -> Rna<TransformPreview> {
    let axes = constraint(kwargs)?;
    let values = kwargs["value"].clone();
    let number = |v: f64| format!("{v:.4}");
    let value_label = match options.change {
        Change::Move(v) | Change::Scale(v, _) => v.to_array().map(number).join(", "),
        Change::Rotate(_, angle) => format!("{:.2}°", angle.to_degrees()),
    };
    let name = match kind { Kind::Translate => "Move", Kind::Resize => "Scale", Kind::Trackball => "Trackball", _ => "Rotate" };
    let change = if editor != 1 {
        match options.change {
            Change::Rotate(axis, angle) if kind != Kind::Trackball => Change::Rotate(DVec3::Z, angle * axis.element_sum().signum()),
            Change::Rotate(axis, angle) => Change::Rotate(axis, angle),
            Change::Move(d) => Change::Move(DVec3::new(d.x, if matches!(editor, 12 | 13) { 0. } else { d.y }, 0.)),
            Change::Scale(d, mirror) => Change::Scale(DVec3::new(d.x, if matches!(editor, 12 | 13) { 1. } else { d.y }, 1.), mirror),
        }
    } else { options.change };
    let matrix = DMat3::from_diagonal(scale.recip()) * change.linear(basis, 1.) * DMat3::from_diagonal(scale);
    let translation = pivot - matrix * pivot + change.offset(basis, 1.) / scale;
    let matrix = DMat4::from_cols(matrix.x_axis.extend(0.), matrix.y_axis.extend(0.), matrix.z_axis.extend(0.), translation.extend(1.));
    Ok(TransformPreview {
        operator: id.into(), header: format!("{name}: {value_label}"), pivot: pivot.to_array(),
        orientation: basis.to_cols_array_2d(), constraint: axes, values, matrix: matrix.to_cols_array(),
        mesh_positions: Vec::new(), uv_positions: Vec::new(), view2d_bounds: None,
        proportional_radius: options.proportional.map(|(radius, _)| radius), snap: flag(kwargs, "snap")?,
    })
}
