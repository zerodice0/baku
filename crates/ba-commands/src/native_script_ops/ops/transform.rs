//! Non-modal transforms against the background context (no view region).

use super::mesh_edit::{edit_objects, edit_poll, object_world_dmat4};
use super::{Handle, NativeEngine, Op, Rna, ShimError, Targets, choice};
use ba_core::dom::{
    MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values,
};
use ba_core::dom::transform::{Affine as Change, Mode, Transform};
use glam::{DMat3, DMat4, DQuat, DVec3, EulerRot};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

mod value_modes;
use value_modes::ValueMode;
mod edge_slide;
mod editor;
mod explicit;
mod geometry;
pub(crate) mod interactive;
mod interactive_snap;
mod interactive_pan;
mod interactive_time;
mod mesh_space;
mod orientations;
mod pose;
mod reshape;
use reshape::{ShapeChange, reshape};
mod sculpt;
mod slide_rails;
mod snapping;
use snapping::{FaceSnap, Motion};

type Kw = Map<String, Value>;
const FINISHED: Rna<&str> = Ok("FINISHED");
const CANCELLED: Rna<&str> = Ok("CANCELLED");

macro_rules! transform {
    ($id:literal, $kind:ident, $poll:expr; $($key:literal),*) => {
        Op { id: concat!("transform.", $id),
            keys: &[$($key,)* "orient_type", "orient_matrix", "orient_matrix_type", "constraint_axis",
                "release_confirm", "use_accurate"],
            poll: $poll, run: |e, k, t, _| transform(e, k, t, Kind::$kind) }
    };
}
macro_rules! affine {
    ($id:literal, $kind:ident; $($key:literal),*) => {
        transform!($id, $kind, poll; $($key,)* "value", "mirror", "use_proportional_edit",
            "proportional_edit_falloff", "proportional_size", "use_proportional_connected",
            "use_proportional_projected", "snap", "snap_elements", "use_snap_project", "snap_target",
            "use_snap_self", "use_snap_edit", "use_snap_nonedit", "use_snap_selectable", "snap_point",
            "gpencil_strokes", "remove_on_cancel")
    };
}
macro_rules! weight {
    ($id:literal, $attribute:literal, $domain:expr, $column:literal) => {
        Op {
            id: concat!("transform.", $id),
            keys: &["value", "snap", "release_confirm", "use_accurate"],
            poll: edit_poll,
            run: |e, k, t, _| weight(e, k, t, $attribute, $domain, $column),
        }
    };
}

macro_rules! shape_change {
    ($name:literal,$kind:ident $(,$key:literal)*) => {
        Op {
            id: concat!("transform.",$name),
            keys: &[$($key,)* "value", "mirror", "use_proportional_edit", "proportional_edit_falloff",
                "proportional_size", "use_proportional_connected", "use_proportional_projected",
                "snap", "gpencil_strokes", "release_confirm", "use_accurate"],
            poll: |e, t, mode| match ShapeChange::$kind {
                ShapeChange::Shrink => edit_poll(e, t, mode),
                _ => poll(e, t, mode),
            },
            run: |e,k,t,_| reshape(e,k,t,ShapeChange::$kind),
        }
    };
}

pub(super) const OPS: &[Op] = &[
    affine!("translate", Translate; "snap_align", "snap_normal", "cursor_transform", "texture_space", "translate_origin", "use_automerge_and_split", "view2d_edge_pan", "use_duplicated_keyframes"),
    affine!("rotate", Rotate; "orient_axis", "center_override"),
    affine!("resize", Resize; "mouse_dir_constraint", "center_override", "texture_space", "use_duplicated_keyframes"),
    shape_change!("push_pull", PushPull,"center_override"),
    shape_change!("tosphere", Sphere,"center_override"),
    shape_change!("shrink_fatten", Shrink,"use_even_offset"),
    Op {
        id: "transform.transform",
        keys: &["mode", "value", "orient_axis", "orient_type", "orient_matrix", "orient_matrix_type",
            "constraint_axis", "mirror", "use_proportional_edit", "proportional_edit_falloff",
            "proportional_size", "use_proportional_connected", "use_proportional_projected",
            "snap", "snap_elements", "use_snap_project", "snap_target", "snap_point",
            "use_snap_self", "use_snap_edit", "use_snap_nonedit", "use_snap_selectable",
            "gpencil_strokes", "center_override", "release_confirm", "use_accurate", "use_automerge_and_split",
            "snap_align", "snap_normal", "texture_space", "remove_on_cancel", "use_duplicated_keyframes"],
        poll,
        run: |e,k,t,_| transform_mode(e,k,t),
    },
    transform!("mirror", Mirror, poll; "gpencil_strokes", "center_override"),
    transform!("bbone_resize", BoneSize, poll; "value", "mirror"),
    Op {
        id: "transform.trackball",
        keys: &[
            "value",
            "mirror",
            "use_proportional_edit",
            "proportional_edit_falloff",
            "proportional_size",
            "use_proportional_connected",
            "use_proportional_projected",
            "snap",
            "gpencil_strokes",
            "center_override",
            "release_confirm",
            "use_accurate",
        ],
        poll,
        run: |e, k, t, _| transform(e, k, t, Kind::Trackball),
    },
    weight!("edge_crease", "crease_edge", Domain::Edge, "edges"),
    weight!(
        "edge_bevelweight",
        "bevel_weight_edge",
        Domain::Edge,
        "edges"
    ),
    weight!("vert_crease", "crease_vert", Domain::Point, "vertices"),
    transform!("rotate_normal", RotateNormal, edit_poll; "value", "orient_axis", "mirror"),
    Op { id: "transform.vertex_random", keys: &["offset","uniform","normal","seed","wait_for_input"],
        poll: explicit::vertex_poll, run: |e,k,t,_| explicit::random(e,k,t) },
    Op { id: "transform.shear", keys: &["angle","orient_axis","orient_axis_ortho","orient_type","orient_matrix",
        "orient_matrix_type","mirror","use_proportional_edit","proportional_edit_falloff","proportional_size",
        "use_proportional_connected","use_proportional_projected","snap","gpencil_strokes","release_confirm","use_accurate"],
        poll: |e,t,_| t.area_space(e).is_some_and(|(kind, _)| kind != 12), run: |e,k,t,_| explicit::shear(e,k,t) },
    Op { id: "transform.edge_slide", keys: &["value","single_side","use_even","flipped","use_clamp","mirror",
        "snap","snap_elements","use_snap_project","snap_target","use_snap_self","use_snap_edit","use_snap_nonedit",
        "use_snap_selectable","snap_point","correct_uv","release_confirm","use_accurate"],
        poll: edit_poll, run: |e,k,t,_| edge_slide::slide(e,k,t,edge_slide::Slide::Edge) },
    Op { id: "transform.vert_slide", keys: &["value","use_even","flipped","use_clamp","direction","mirror",
        "snap","snap_elements","use_snap_project","snap_target","use_snap_self","use_snap_edit","use_snap_nonedit",
        "use_snap_selectable","snap_point","correct_uv","release_confirm","use_accurate"],
        poll: edit_poll, run: |e,k,t,_| explicit::vert_slide(e,k,t) },
    Op { id: "transform.create_orientation", keys: &["name","use_view","use","overwrite"],
        poll: orientations::create_poll, run: |e,k,t,_| orientations::create(e,k,t) },
    Op { id: "transform.select_orientation", keys: &["orientation"],
        poll: orientations::scene_poll, run: |e,k,t,_| orientations::select(e,k,t) },
    Op { id: "transform.delete_orientation", keys: &[],
        poll: orientations::delete_poll, run: |e,_,t,_| orientations::delete(e,t) },
    Op { id: "transform.tilt", keys: &["value","mirror","use_proportional_edit","proportional_edit_falloff",
        "proportional_size","use_proportional_connected","use_proportional_projected","snap","release_confirm","use_accurate"],
        poll: value_modes::tilt_poll, run: |e,k,t,_| value_modes::run(e,k,t,ValueMode::Tilt) },
    Op {
        id: "transform.vertex_warp",
        keys: &[
            "warp_angle",
            "offset_angle",
            "min",
            "max",
            "viewmat",
            "center",
        ],
        poll: explicit::vertex_poll,
        run: |e, k, t, _| explicit::warp(e, k, t),
    },
];

fn poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area.is_some() || t.active(e).is_some()
}

pub(super) fn unsupported(k: &Kw, key: &str, default: Value) -> Rna<()> {
    if let Some(v) = k.get(key)
        && v != &default
        && !(v.is_number() && default.is_number() && v.as_f64() == default.as_f64())
    {
        return Err(ShimError::unsupported(format!(
            "'{key}={v}' is not supported in the background context"
        )));
    }
    Ok(())
}

fn scalar(k: &Kw, key: &str, default: f64) -> Rna<f64> {
    k.get(key).map_or(Ok(default), |v| {
        v.as_f64()
            .filter(|n| (*n as f32).is_finite())
            .ok_or_else(|| ShimError::value(format!("'{key}={v}' expects a finite number")))
    })
}

fn flag(k: &Kw, key: &str) -> Rna<bool> {
    k.get(key).map_or(Ok(false), |v| {
        v.as_bool()
            .ok_or_else(|| ShimError::value(format!("'{key}={v}' expects a boolean")))
    })
}

fn numbers<const N: usize>(value: &Value, key: &str) -> Rna<[f64; N]> {
    let bad = || ShimError::value(format!("'{key}={value}' expects {N} finite numbers"));
    let row = value.as_array().filter(|a| a.len() == N).ok_or_else(bad)?;
    let mut out = [0.; N];
    for (x, v) in out.iter_mut().zip(row) {
        *x = v
            .as_f64()
            .filter(|n| (*n as f32).is_finite())
            .ok_or_else(bad)?;
    }
    Ok(out)
}

fn array<const N: usize>(k: &Kw, key: &str, default: [f64; N]) -> Rna<[f64; N]> {
    k.get(key).map_or(Ok(default), |v| numbers(v, key))
}

fn matrix<const N: usize>(v: &Value, key: &str) -> Rna<[[f64; N]; N]> {
    let input = v
        .as_array()
        .filter(|a| a.len() == N)
        .ok_or_else(|| ShimError::value(format!("'{key}={v}' expects a {N} x {N} matrix")))?;
    let mut columns = [[0.; N]; N];
    for (r, row) in input.iter().enumerate() {
        for (c, x) in numbers::<N>(row, key)?.into_iter().enumerate() {
            columns[c][r] = x;
        }
    }
    Ok(columns)
}

fn constraint(k: &Kw) -> Rna<[bool; 3]> {
    let Some(v) = k.get("constraint_axis") else {
        return Ok([false; 3]);
    };
    let bad = || ShimError::value(format!("'constraint_axis={v}' expects three booleans"));
    let a = v.as_array().filter(|a| a.len() == 3).ok_or_else(bad)?;
    Ok([
        a[0].as_bool().ok_or_else(bad)?,
        a[1].as_bool().ok_or_else(bad)?,
        a[2].as_bool().ok_or_else(bad)?,
    ])
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Kind {
    Translate,
    Rotate,
    Trackball,
    Resize,
    Mirror,
    BoneSize,
    RotateNormal,
}

#[derive(Clone, Copy)]
struct Options<'a> {
    change: Change,
    orientation: &'a str,
    explicit_frame: Option<DMat3>,
    center: Option<DVec3>,
    proportional: Option<(f64, &'a str)>,
    connected: bool,
    projected: bool,
    time_side: Option<(f64, bool)>,
    time_scale: bool,
    translate_origin: bool,
    auto_merge: Option<bool>,
    graph_align_auto: bool,
    duplicated_keys: bool,
    alignment: Option<(DVec3, Option<DVec3>)>,
    grease_only: bool,
    texture_space: bool,
    cursor: bool,
    mirror: bool,
    constrained: bool,
    trackball: bool,
    /// The `snap` and `snap_elements` arguments, read by the time editors.
    snap: bool,
    snap_elements: Option<u16>,
    /// Individual face snapping of the moved elements.
    face: Option<&'a FaceSnap>,
}

fn falloff_name(id: i64) -> &'static str {
    match id {
        1 => "SPHERE", 2 => "ROOT", 3 => "SHARP", 4 => "LINEAR",
        5 => "CONSTANT", 6 => "RANDOM", 7 => "INVERSE_SQUARE", _ => "SMOOTH",
    }
}

impl<'a> Options<'a> {
    /// Blender turns unconstrained 3D View and Image editor rotations about the reversed axis, so
    /// positive values follow the mouse.
    fn face_view_rotation(&mut self, kind: Kind, space: Option<i64>) {
        if kind == Kind::Rotate && !self.constrained && matches!(space, None | Some(1 | 6))
            && let Change::Rotate(axis, angle) = self.change
        {
            self.change = Change::Rotate(-axis, angle);
        }
    }
    fn parse(kind: Kind, k: &'a Kw) -> Rna<Self> {
        let grease_only = flag(k, "gpencil_strokes")?;
        let texture_space = flag(k, "texture_space")?;
        let cursor = flag(k, "cursor_transform")?;
        let mirror = k.get("mirror").map_or(Ok(true), |v| v.as_bool().ok_or_else(|| ShimError::value("mirror expects a boolean")))?;
        let _ = array(k, "mouse_dir_constraint", [0.; 3])?;
        let axes = constraint(k)?;
        let change = match kind {
            Kind::Translate => Change::Move(array(k, "value", [0.; 3])?.into()),
            Kind::Rotate | Kind::RotateNormal => {
                let default = match choice(k, "orient_axis", "Z", &["X", "Y", "Z"])? {
                    "X" => 0,
                    "Y" => 1,
                    _ => 2,
                };
                let axis = match axes.iter().filter(|&&on| on).count() {
                    1 => axes.iter().position(|&on| on).unwrap(),
                    2 => axes.iter().position(|&on| !on).unwrap(),
                    _ => default,
                };
                Change::Rotate(
                    [DVec3::X, DVec3::Y, DVec3::Z][axis],
                    scalar(k, "value", 0.)?,
                )
            }
            Kind::Trackball => {
                let [x, y] = array(k, "value", [0.; 2])?;
                let v = DVec3::new(x, y, 0.);
                Change::Rotate(v.try_normalize().unwrap_or(DVec3::Z), v.length())
            }
            Kind::Resize | Kind::BoneSize => {
                let mut value = array(k, "value", [0.; 3])?;
                if !k.contains_key("value") && axes.contains(&true) {
                    for (value, on) in value.iter_mut().zip(axes) {
                        if !on { *value = 1.; }
                    }
                }
                Change::Scale(value.into(), false)
            }
            Kind::Mirror => {
                Change::Scale(axes.map(|flip| if flip { -1. } else { 1. }).into(), true)
            }
        };
        let orientation = k.get("orient_type").map_or(Ok(if kind == Kind::Trackball { "VIEW" } else { "DEFAULT" }), |v| {
            v.as_str().ok_or_else(|| {
                ShimError::value(format!("'orient_type={v}' expects an orientation name"))
            })
        })?;
        let mut explicit_frame = None;
        if let Some(v) = k.get("orient_matrix") {
            let a = DMat3::from_cols_array_2d(&matrix(v, "orient_matrix")?);
            if a != DMat3::ZERO {
                if !a.determinant().is_finite() || a.determinant().abs() <= f64::EPSILON {
                    return Err(ShimError::value(format!(
                        "'orient_matrix={v}' must be invertible"
                    )));
                }
                let matrix_type = k.get("orient_matrix_type").and_then(Value::as_str);
                if orientation == "DEFAULT" || matrix_type == Some(orientation) {
                    explicit_frame = Some(a);
                }
            }
        }
        let center = k
            .get("center_override")
            .map(|v| numbers(v, "center_override").map(DVec3::from_array))
            .transpose()?;
        let proportional = if flag(k, "use_proportional_edit")? {
            let falloff = choice(
                k,
                "proportional_edit_falloff",
                "SMOOTH",
                &[
                    "SMOOTH",
                    "SPHERE",
                    "ROOT",
                    "INVERSE_SQUARE",
                    "SHARP",
                    "LINEAR",
                    "CONSTANT",
                    "RANDOM",
                ],
            )?;
            let radius = scalar(k, "proportional_size", 1.)?;
            Some((if radius > 1e-5 { radius } else { 1. }, falloff))
        } else {
            None
        };
        Ok(Self {
            change,
            orientation,
            explicit_frame,
            center,
            proportional,
            connected: flag(k, "use_proportional_connected")?,
            projected: flag(k, "use_proportional_projected")?,
            time_side: None,
            time_scale: false,
            translate_origin: kind == Kind::Translate && flag(k, "translate_origin")?,
            auto_merge: k.contains_key("use_automerge_and_split").then(|| flag(k, "use_automerge_and_split")).transpose()?,
            graph_align_auto: matches!(kind, Kind::Rotate | Kind::Resize | Kind::BoneSize),
            duplicated_keys: flag(k, "use_duplicated_keyframes")?,
            alignment: None,
            grease_only,
            texture_space,
            cursor,
            mirror,
            constrained: axes.contains(&true) || matches!(kind, Kind::Translate | Kind::Resize | Kind::BoneSize) && k.contains_key("value"),
            trackball: kind == Kind::Trackball,
            face: None,
            snap: flag(k, "snap")?,
            snap_elements: k.get("snap_elements").map(snapping::element_bits),
        })
    }
}

pub(super) fn translate_edit_delta(
    e: &NativeEngine, t: &Targets, o: Handle, k: &Kw,
) -> Rna<DVec3> {
    unsupported(k, "use_proportional_edit", json!(false))?;
    translate_edit_options(e,t,o,k).map(|(delta,_)|delta)
}

pub(super) fn translate_edit_options<'a>(
    e:&NativeEngine,t:&Targets,o:Handle,k:&'a Kw,
)->Rna<(DVec3,Option<(f64,&'a str)>)> {
    let keys = OPS.iter().find(|op| op.id == "transform.translate").unwrap().keys;
    if let Some((key, value)) = k.iter().find(|(key, _)| !keys.contains(&key.as_str())) {
        return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.{key}={value}' is not supported")));
    }
    let options=Options::parse(Kind::Translate,k)?;
    let basis=orientation(e,t,o,&options,true)?;
    let delta=inverse(object_world_dmat4(e,o)?)?.transform_vector3(options.change.offset(basis,1.));
    Ok((delta,options.proportional))
}

fn transform(e: &mut NativeEngine, k: &Kw, t: &Targets, kind: Kind) -> Rna<&'static str> {
    transform_with_snap(e, k, t, kind, None, None, false)
}

fn transform_with_snap(e: &mut NativeEngine, k: &Kw, t: &Targets, kind: Kind, snap: Option<(DVec3, DVec3)>, face: Option<&FaceSnap>, generic: bool) -> Rna<&'static str> {
    if kind == Kind::Translate && matches!(t.area_space(e), Some((12, _))) {
        return Err(ShimError::value("Error: Use 'Time_Translate' transform mode instead of 'Translation' mode for translating keyframes in Dope Sheet Editor"));
    }
    let k = &snapped_values(e, t, k, kind)?;
    let fresh;
    let face = if face.is_some() { face } else {
        fresh = match kind {
            Kind::Translate => FaceSnap::read(e, t, k, Motion::Translate, flag(k, "use_proportional_edit")?)?,
            Kind::Rotate => FaceSnap::read(e, t, k, Motion::Rotate, flag(k, "use_proportional_edit")?)?,
            Kind::Resize => FaceSnap::read(e, t, k, Motion::Resize, flag(k, "use_proportional_edit")?)?,
            _ => None,
        };
        fresh.as_ref()
    };
    let mut options = Options::parse(kind, k)?;
    if generic && k.contains_key("value")
        && let Change::Rotate(_, angle) = options.change
        && kind == Kind::Rotate
    {
        // The generic operator's RNA value is a vector, which enables all constraint axes.
        // Blender's rotation-axis callback leaves the axis zero for that combination.
        options.change = Change::Rotate(DVec3::ZERO, angle);
        options.constrained = true;
    }
    options.face = face;
    if kind == Kind::Translate && snap_align_edit(e, t, k)? {
        if let Some((source, normal)) = snap {
            options.alignment = normal.try_normalize().map(|n| (n, Some(source)));
        } else if let Some(source) = explicit_snap_source(e, t, k)? {
            let normal = DVec3::from_array(array(k, "snap_normal", [0.; 3])?);
            options.alignment = normal.try_normalize().map(|n| (n, Some(source)));
        }
    }
    resolve_proportional(e, t, k, &mut options)?;
    options.face_view_rotation(kind, t.area_space(e).map(|(space, _)| space));
    // Blender turns about the screen axes of the stored `persinv`, whatever the orientation is.
    if kind == Kind::Trackball && let Change::Rotate(axis, angle) = options.change
        && let Ok(view) = super::viewport::Viewport::from_context(e, t)
    {
        let inverse = view.inverse_perspective;
        let [x, y] = [inverse.x_axis, inverse.y_axis].map(|c| c.truncate().as_dvec3().normalize_or_zero());
        let turn = x * (axis.x * angle) + y * (axis.y * angle);
        options.change = Change::Rotate(turn.try_normalize().unwrap_or(DVec3::Z), turn.length());
        options.explicit_frame = Some(DMat3::IDENTITY);
    }
    if kind == Kind::RotateNormal { return rotate_normals(e, t, &options); }
    if kind == Kind::BoneSize {
        let Some(object) = t.active(e) else { return CANCELLED; };
        let mode = e.value(object)?.int("mode");
        if e.value(object)?.int("type") != 25 {
            return dispatch(e, t, &options, Mode::Affine(options.change));
        }
        if mode == 64 { return pose::width(e, t, object, &options); }
        if mode != 1 { return CANCELLED; }
        let frame = orientation(e, t, object, &options, true)?;
        let world = linear(object_world_dmat4(e, object)?);
        return Ok(if e.transform_bbone_width(object, world, options.change, frame)? { "FINISHED" } else { "CANCELLED" });
    }
    dispatch(e, t, &options, Mode::Affine(options.change))
}

/// Rotation and trackball increments are applied to the passed values; every other mode that
/// snaps does it in its own `apply`.
fn snapped_values<'a>(e: &NativeEngine, t: &Targets, k: &'a Kw, kind: Kind) -> Rna<std::borrow::Cow<'a, Kw>> {
    use std::borrow::Cow;
    let next = match (kind, k.get("value")) {
        (Kind::Rotate | Kind::RotateNormal, Some(value)) => {
            let Some(value) = value.as_f64() else { return Ok(Cow::Borrowed(k)); };
            let motion = if kind == Kind::Rotate { Motion::Rotate } else { Motion::Other };
            let next = snapping::angle(e, t, k, motion, value)?;
            if next == value { return Ok(Cow::Borrowed(k)); }
            json!(next)
        }
        (Kind::Trackball, Some(value)) => {
            let phi: [f64; 2] = numbers(value, "value")?;
            let step = 5_f64.to_radians();
            let next = [snapping::increment(e, t, k, Motion::Other, phi[0], step)?,
                snapping::increment(e, t, k, Motion::Other, phi[1], step)?];
            if next == phi { return Ok(Cow::Borrowed(k)); }
            json!(next)
        }
        _ => return Ok(Cow::Borrowed(k)),
    };
    let mut owned = k.clone();
    owned.insert("value".into(), next);
    Ok(Cow::Owned(owned))
}

/// A `snap_point` turns toward `snap_normal` only when the source is the active element, the one
/// source Blender computes before a confirmed transform runs.
fn explicit_snap_source(e: &NativeEngine, t: &Targets, k: &Kw) -> Rna<Option<DVec3>> {
    if !flag(k, "snap")? || !k.contains_key("snap_point") { return Ok(None); }
    let policy = match k.get("snap_target") {
        Some(value) => value.as_str() == Some("ACTIVE"),
        None => e.value(t.scene(e)?)?.follow("toolsettings").is_some_and(|s| s.int("snap_target") == 3),
    };
    if !policy { return Ok(None); }
    let Some(active) = t.active(e) else { return Ok(None); };
    let record = e.value(active)?;
    if record.int("mode") == 1 && record.int("type") == 1 {
        return mesh_space::active_pivot(e, t);
    }
    Ok(Some(object_world_dmat4(e, active)?.w_axis.truncate()))
}

fn snap_align_edit(e: &NativeEngine, t: &Targets, k: &Kw) -> Rna<bool> {
    if k.contains_key("snap_align") { return flag(k, "snap_align"); }
    Ok(e.value(t.scene(e)?)?.follow("toolsettings").is_some_and(|s| s.int("snap_flag") & (1 << 1) != 0))
}

fn align_rotation(axis: DVec3, target: DVec3) -> DQuat {
    axis.try_normalize().map_or(DQuat::IDENTITY, |axis| DQuat::from_rotation_arc(axis, target))
}

pub(super) fn bend_mesh(
    e: &mut NativeEngine, t: &Targets, k: &Kw, bend: impl Fn(glam::Vec3, f32) -> glam::Vec3,
) -> Rna<&'static str> {
    let mut props = k.clone();
    props.remove("value");
    props.remove("snap");
    let options = Options::parse(Kind::Resize, &props)?;
    let mut done = false;
    for object in edit_objects(e, t)? {
        let selection = e.mesh_edit_selection(object)?;
        if selection.domain_ids(0).next().is_none() { continue; }
        let world = object_world_dmat4(e, object)?;
        let inv = inverse(world)?;
        let mut values = e.foreach_get_floats(object, "vertices", "co", 3)?;
        let points = values.as_chunks_mut::<3>().0;
        let selected: Vec<_> = if options.proportional.is_some() {
            selection.domain_ids(0).map(|i| world.transform_point3(DVec3::from_array(points[i].map(f64::from)))).collect()
        } else { Vec::new() };
        for (i, p) in points.iter_mut().enumerate() {
            if selection.hidden[0][i] != 0 { continue; }
            let p_world = world.transform_point3(DVec3::from_array(p.map(f64::from)));
            let weight = influence(p_world, selection.flags[0][i] != 0, &selected, options.proportional);
            if weight == 0.0 { continue; }
            *p = inv.transform_point3(bend(p_world.as_vec3(), weight as f32).as_dvec3()).as_vec3().to_array();
        }
        e.foreach_set_floats(object, "vertices", "co", &values)?;
        done = true;
    }
    Ok(if done { "FINISHED" } else { "CANCELLED" })
}

pub(super) fn skin_resize(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    // Outside the 3D view the context has no skin radii to resize.
    if t.area_space(e).is_some_and(|(space, _)| space != 1) {
        return skin_scale(e, t, k);
    }
    const RADIUS:&str="skin_modifier_radius";
    // UVs carry no skin radius.
    if t.area_space(e).is_some_and(|(space,_)| space == 6) { return idle(e, t, k.clone()); }
    let mut options=Options::parse(Kind::Resize,k)?;
    let base=options.change.linear(DMat3::IDENTITY,1.);
    let scene=e.value(t.scene(e)?)?;
    let ts=scene.follow("toolsettings");
    let prop_flags=ts.map_or(0,|ts|ts.int("proportional_edit"));
    if !k.contains_key("use_proportional_edit") && prop_flags&1!=0 {
        options.proportional=Some((1.,"SMOOTH"));
        options.connected=prop_flags&2!=0;
        options.projected=prop_flags&4!=0;
    }
    if options.proportional.is_some() {
        let radius=scalar(k,"proportional_size",ts.map_or(1.,|ts|f64::from(ts.float("proportional_size"))))?;
        let falloff=choice(k,"proportional_edit_falloff",ts.map_or("SMOOTH",|ts|falloff_name(ts.int("prop_mode"))),
            &["SMOOTH","SPHERE","ROOT","INVERSE_SQUARE","SHARP","LINEAR","CONSTANT","RANDOM"])?;
        options.proportional=Some((if radius>1e-5 {radius}else{1.},falloff));
    }
    options.mirror&=k.contains_key("mirror")||matches!(t.area_space(e),Some((1,_)));
    let projected=if options.projected&&!options.connected&&options.proportional.is_some() {
        super::viewport::Viewport::from_context(e,t).ok().map(|v|v.inverse_view.z_axis.truncate().normalize_or_zero().as_dvec3())
    }else{None};
    let project=|p:DVec3|projected.map_or(p,|n|p-n*p.dot(n));
    let axes=constraint(k)?;
    let frame=if axes.contains(&true) {
        t.active(e).map(|o|orientation(e,t,o,&options,true)).transpose()?.map(|frame|(frame,frame.inverse()))
    }else{None};
    let mut work=Vec::new();
    let mut sources=Vec::new();
    for object in edit_objects(e,t)? {
        let Some(handle)=e.ptr(object,"data")?else{continue;};
        let selected=e.foreach_get_ints(handle,"vertices","select",1)?;
        let picked=selected.iter().any(|&v|v!=0);
        if !picked&&(options.proportional.is_none()||options.connected) {continue;}
        let attr=e.mesh_attributes(handle)?.iter().any(|a|a.name==RADIUS);
        let mesh=e.value(handle)?;
        let legacy=mesh.array("vert_data.layers").chain(mesh.array("vdata.layers")).any(|l|l.int("type")==36&&l.ptr("data")!=0);
        if !attr&&!legacy {continue;}
        let mirror=if options.mirror {mesh.int("symmetry") as u8&7}else{0};
        let topology=mirror!=0&&mesh.int("editflag")&16!=0;
        let world=object_world_dmat4(e,object)?;
        let hidden=e.foreach_get_ints(handle,"vertices","hide",1)?;
        let coords=if mirror!=0||options.proportional.is_some() {e.foreach_get_floats(handle,"vertices","co",3)?}else{Vec::new()};
        if options.proportional.is_some()&&!options.connected {
            sources.extend(coords.chunks_exact(3).zip(&selected).zip(&hidden).filter_map(|((p,&s),&h)| {
                (s!=0&&h==0).then(||project(world.transform_point3(self::coords(p))))
            }));
        }
        work.push((EditWork{object,handle,world,coords,selected,hidden,rows:None},attr,mirror,topology,picked));
    }
    if !work.iter().any(|w|w.4) {return Ok("CANCELLED");}
    for (mesh,attr,mirror,topology,_) in work {
        let model=linear(mesh.world);
        let deform=e.object_edit_deform_spaces(mesh.object,model,&mut Vec::new())?;
        let local_scale=|model:DMat3,deformed:bool| {
            let mut adjusted=if deformed {
                // Blender's deform-matrix branch uses the ordinary inverse.
                let [x,y,z]=model.to_cols_array_2d().map(DVec3::from_array);
                let inverse=DMat3::from_cols(y.cross(z),z.cross(x),x.cross(y)).transpose();
                let det=x.dot(y.cross(z));
                (if det!=0. {inverse*(1./det)}else{inverse})*base*model
            }else{mesh_space::skin_space_inverse(model)*base*model};
            if let Some((frame,inverse))=frame {
                for (j,on) in axes.into_iter().enumerate() {
                    if !on {adjusted.col_mut(j)[j]=1.;}
                }
                adjusted=frame*adjusted*inverse;
            }
            if !adjusted.is_finite() {return Err(ShimError::value("non-finite skin radius transform"));}
            Ok([adjusted.x_axis.length() as f32,adjusted.y_axis.length() as f32])
        };
        let factors=local_scale(model,false)?;
        let connected=if let Some((r,_))=options.proportional.filter(|_|options.connected) {
            let topology=e.mesh_read(mesh.handle)?;
            Some(mesh_space::connected(e,&mesh,&topology,r,false)?.0)
        }else{None};
        let topology=topology.then(||e.bmesh_read(mesh.object)).transpose()?;
        let mirror=(mirror!=0).then(||mesh_space::Mirror::for_skin(&mesh,topology.as_ref(),mirror,options.proportional.is_some()));
        let mut updates=Vec::new();
        for (i,(&selected,&hidden)) in mesh.selected.iter().zip(&mesh.hidden).enumerate() {
            if hidden!=0||mirror.as_ref().is_some_and(|m|m.is_destination(i)) {continue;}
            let weight=if selected!=0 {1.}else if let Some((radius,falloff))=options.proportional {
                let dist=if let Some(d)=&connected {d[i]*d[i]}else{
                    let pos=project(mesh.world.transform_point3(coords(&mesh.coords[i*3..i*3+3])));
                    sources.iter().map(|p|p.distance_squared(pos)).fold(f64::INFINITY,f64::min)
                };
                proportional_weight(dist,radius,falloff)
            }else{0.};
            if weight!=0. {
                let scale=if let Some(deform)=&deform {local_scale(deform[i],true)?}else{factors};
                updates.push((i,scale.map(|s|1.+(s-1.)*weight as f32)));
            }
        }
        let scale_row=|row:&mut [f32;2],scale:[f32;2]| {
            for (r,f) in row.iter_mut().zip(scale) {*r*=f;}
        };
        if attr && mirror.is_none() && updates.len().saturating_mul(64)<=mesh.selected.len() {
            e.transaction(|e| {
                for (i,w) in updates {
                    let mut radii=[0.;2];
                    e.mesh_float_row(mesh.handle,"attributes",RADIUS,i,&mut radii)?;
                    scale_row(&mut radii,w);
                    e.mesh_set_float_row(mesh.handle,"attributes",RADIUS,i,&radii)?;
                }
                Ok(())
            })?;
        }else if attr {
            let mut values=e.foreach_get_floats(mesh.handle,"attributes",RADIUS,2)?;
            let rows=values.as_chunks_mut::<2>().0;
            for (i,w) in updates {scale_row(&mut rows[i],w);}
            if let Some(mirror)=mirror {
                let copies=mirror.copies().map(|(dst,src)|(dst,rows[src])).collect::<Vec<_>>();
                for (dst,radius) in copies {rows[dst]=radius;}
            }
            e.foreach_set_floats(mesh.handle,"attributes",RADIUS,&values)?;
        }else {
            e.transform_legacy_skin_radii(mesh.object,&updates,mirror.iter().flat_map(|m|m.copies()))?;
        }
    }
    Ok("FINISHED")
}

/// A mode with no value to change in this context still converts the data and finishes.
fn idle(e: &mut NativeEngine, t: &Targets, mut props: Kw) -> Rna<&'static str> {
    props.remove("value");
    let options = Options::parse(Kind::Translate, &props)?;
    dispatch(e, t, &options, Mode::Affine(Change::Move(DVec3::ZERO)))
}

/// Blender's skin resize writes `loc.xy` of whatever the context transforms, scaled about
/// its own origin.
fn skin_scale(e: &mut NativeEngine, t: &Targets, k: &Kw) -> Rna<&'static str> {
    let mut options = Options::parse(Kind::Resize, k)?;
    let Change::Scale(values, _) = options.change else { return CANCELLED; };
    if t.area_space(e).is_some_and(|(space, _)| space != 1) {
        options.center = Some(DVec3::ZERO);
        options.graph_align_auto = false;
        return dispatch(e, t, &options, Mode::Affine(Change::Scale(DVec3::new(values.x.abs(), values.y.abs(), 1.), false)));
    }
    let Some(active) = t.active(e) else { return CANCELLED; };
    let record = e.value(active)?;
    let mode = record.int("mode");
    let rows: Vec<Handle> = match mode {
        0 => {
            let selected = t.selected(e)?;
            let set: HashSet<_> = selected.iter().copied().collect();
            let mut roots = Vec::with_capacity(selected.len());
            'objects: for object in selected {
                let mut parent = e.ptr(object, "parent")?;
                let mut seen = HashSet::new();
                while let Some(p) = parent.filter(|&p| seen.insert(p)) {
                    if set.contains(&p) { continue 'objects; }
                    parent = e.ptr(p, "parent")?;
                }
                roots.push(object);
            }
            roots
        }
        64 => e.pose_transform_rows(active, true)?.into_iter().map(|row| row.channel).collect(),
        1 if record.int("type") == 1 => return skin_resize(e, k, t),
        1 => return geometry::skin_geometry(e, t, active, values),
        _ => return CANCELLED,
    };
    if rows.is_empty() { return CANCELLED; }
    e.transaction(|e| {
        for row in rows {
            let [x, y, z] = e.value(row)?.floats::<3>("loc");
            let next = [x * values.x.abs() as f32, y * values.y.abs() as f32, z];
            if next != [x, y, z] { e.set_vec(row, "location", &next)?; }
        }
        FINISHED
    })
}

fn transform_mode(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let mode=k.get("mode").map_or(Ok("TRANSLATION"),|v|v.as_str().ok_or_else(||ShimError::value(format!("'mode={v}' expects a transform name"))))?;
    let value = k.get("value").map(|v| numbers::<4>(v, "value")).transpose()?;
    let mut special = k.clone();
    special.remove("mode");
    if let Some([x, _, _, _]) = value { special.insert("value".into(), json!(x)); }
    let space = t.area_space(e).map(|(space, _)| space);
    // Paint and sculpt-curves modes give the transform system no data.
    if matches!(space, None | Some(1))
        && t.active(e).is_some_and(|o| e.value(o).is_ok_and(|v| matches!(v.int("mode"), 4 | 8 | 16 | 512 | 1024 | 2048 | 4096)))
    {
        return CANCELLED;
    }
    match mode {
        "TOSPHERE" => return reshape(e, &special, t, ShapeChange::Sphere),
        "PUSHPULL" => return reshape(e, &special, t, ShapeChange::PushPull),
        "SHRINKFATTEN" => return reshape(e, &special, t, ShapeChange::Shrink),
        "TILT" => return value_modes::run(e, &special, t, ValueMode::Tilt),
        "CURVE_SHRINKFATTEN" => return value_modes::run(e, &special, t, ValueMode::CurveShrink),
        "GPENCIL_OPACITY" => return value_modes::run(e, &special, t, ValueMode::Opacity),
        // Graph keys and UV loops carry no bone roll value.
        "BONE_ROLL" if space == Some(2) || (space == Some(6)
            && t.area_space(e).is_some_and(|(_, h)| e.value(h).is_ok_and(|v| v.int("mode") == 3))) => return CANCELLED,
        "BONE_ROLL" | "BONE_ENVELOPE" | "BONE_ENVELOPE_DIST" => {
            let armature = t.active(e).filter(|&o| matches!(space, None | Some(1))
                && e.value(o).is_ok_and(|v| v.int("type") == 25 && matches!(v.int("mode"), 1 | 64)));
            // Pose channels carry only the envelope distance.
            if mode != "BONE_ENVELOPE_DIST" && armature.is_some_and(|o| e.value(o).is_ok_and(|v| v.int("mode") == 64)) {
                return idle(e, t, special);
            }
            let Some(object) = armature else {
                let value_mode = if mode == "BONE_ROLL" { ValueMode::Roll } else { ValueMode::Envelope };
                return value_modes::run(e, &special, t, value_mode);
            };
            let amount = scalar(&special, "value", 0.)? as f32;
            return if e.transform_bone_scalar(object, mode, amount)? { FINISHED } else { CANCELLED };
        }
        "MASK_SHRINKFATTEN" => {
            let mask = match t.area_space(e) {
                Some((6, space)) => e.value(space)?.int("mode") == 2,
                Some((20, space)) => e.value(space)?.int("mode") == 3,
                _ => false,
            };
            if !mask { return value_modes::run(e, &special, t, ValueMode::MaskShrink); }
            let ratio = scalar(&special, "value", 0.)?;
            special.remove("value");
            return editor::mask_feather(e, t, ratio, &Options::parse(Kind::Translate, &special)?);
        }
        "BEND" => {
            if value.is_none_or(|v| v[0] == 0.) { return idle(e, t, special); }
            let op = super::extension("transform.bend").ok_or_else(|| ShimError::missing("bend operator"))?;
            if !(op.poll)(e, t, "EDIT") { return CANCELLED; }
            return (op.run)(e, &special, t, &mut Vec::new());
        }
        "EDGESLIDE" => {
            if !edit_poll(e, t, "EDIT") { return Err(ShimError::value("edge slide is only supported in mesh edit mode")); }
            return edge_slide::slide(e, &special, t, edge_slide::Slide::Edge);
        }
        "CREASE" => return weight(e, &special, t, "crease_edge", Domain::Edge, "edges"),
        "VERTEX_CREASE" => {
            // Objects have no crease, but they are transform data.
            if matches!(space, None | Some(1)) && t.active(e).map_or(Ok(true), |o| e.value(o).map(|v| v.int("mode") == 0))? {
                return Ok(if t.selected(e)?.is_empty() { "CANCELLED" } else { "FINISHED" });
            }
            if matches!(space, None | Some(1)) && edit_poll(e, t, "EDIT") {
                return weight(e, &special, t, "crease_vert", Domain::Point, "vertices");
            }
            // The UV editor converts UVs, which carry no crease.
            if space == Some(6) { return idle(e, t, special); }
            return value_modes::run(e, &special, t, ValueMode::Crease);
        }
        "BWEIGHT" => return weight(e, &special, t, "bevel_weight_edge", Domain::Edge, "edges"),
        "SHEAR" => {
            if let Some(v) = special.remove("value") { special.insert("angle".into(), v); }
            return explicit::shear(e, &special, t);
        }
        "SKIN_RESIZE" => {
            if let Some([x, y, z, _]) = value { special.insert("value".into(), json!([x,y,z])); }
            return skin_scale(e, t, &special);
        }
        "SEQSLIDE" => {
            if let Some([x, y, _, _]) = value { special.insert("value".into(), json!([x,y])); }
            return editor::seq_slide(e, &special, t);
        }
        "ALIGN" => {
            special.remove("value");
            let options = Options::parse(Kind::Translate, &special)?;
            return dispatch(e, t, &options, Mode::Align);
        }
        "INIT" | "DUMMY" => {
            special.remove("value");
            let options = Options::parse(Kind::Translate, &special)?;
            return dispatch(e, t, &options, Mode::Affine(Change::Move(DVec3::ZERO)));
        }
        "TIME_SLIDE" => {
            let Some((12, space)) = t.area_space(e) else { return CANCELLED; };
            special.remove("value");
            let options = Options::parse(Kind::Translate, &special)?;
            return editor::time_slide(e, t, space, &options);
        }
        "TIME_TRANSLATE" | "TIME_SCALE" | "TIME_EXTEND" => {
            let Some((space, _)) = t.area_space(e) else { return CANCELLED; };
            let applicable = match mode {
                "TIME_TRANSLATE" => matches!(space, 8 | 12),
                "TIME_SCALE" => matches!(space, 12 | 13),
                _ => matches!(space, 2 | 8 | 12 | 13),
            };
            if !applicable {
                // The Graph editor's conversion has already released partial handles.
                if space == 2 { idle(e, t, special)?; }
                // Object conversion runs before time-mode initialization rejects the editor.
                if space == 1 && t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") == 0)) {
                    record_cancelled_object_conversion(e, t)?;
                }
                return CANCELLED;
            }
            let [x, y, _, _] = value.unwrap_or([if mode == "TIME_SCALE" { 1. } else { 0. }, 0., 0., 0.]);
            let transform = if mode == "TIME_SCALE" {
                Mode::Affine(Change::Scale(DVec3::new(x, 1., 1.), false))
            } else {
                let y = if mode == "TIME_EXTEND" && matches!(space, 2 | 13) { y } else { 0. };
                Mode::Affine(Change::Move(DVec3::new(x, y, 0.)))
            };
            special.remove("value");
            let mut options = Options::parse(Kind::Translate, &special)?;
            let cfra = e.value(t.scene(e)?)?.int("r.cfra") as f64;
            if mode == "TIME_SCALE" {
                options.time_scale = true;
                if options.center.is_none() { options.center = Some(DVec3::X * cfra); }
            }
            // Without a mouse the side follows `T_NO_MIRROR`, set unless `mirror` is passed on.
            if mode == "TIME_EXTEND" { options.time_side = Some((cfra, special.get("mirror") != Some(&Value::Bool(true)))); }
            return dispatch(e, t, &options, transform);
        }
        _ => (),
    }
    let (kind, len)=match mode {
        "TRANSLATION"=>(Kind::Translate,3),
        "ROTATION"=>(Kind::Rotate,1),
        "RESIZE"=>(Kind::Resize,3),
        "MIRROR"=>(Kind::Mirror,0),
        "TRACKBALL"=>(Kind::Trackball,2),
        "BONE_SIZE"=>(Kind::BoneSize,3),
        _=>return Err(ShimError::unsupported(format!("'mode={mode}' is not supported by the background transform dispatcher"))),
    };
    let mut options=k.clone();
    options.remove("mode");
    if let Some(row)=value {
        if len==0 {
            options.remove("value");
        } else {
            options.insert("value".into(),if len==1{json!(row[0])}else{json!(row[..len])});
        }
    }
    transform_with_snap(e, &options, t, kind, None, None, true)
}

fn linear(m: DMat4) -> DMat3 {
    DMat3::from_cols(
        m.x_axis.truncate(),
        m.y_axis.truncate(),
        m.z_axis.truncate(),
    )
}

fn frame(m: DMat3) -> Rna<DMat3> {
    let normalize = |v: DVec3| {
        v.try_normalize()
            .ok_or_else(|| ShimError::value("transform orientation has a zero-length axis"))
    };
    Ok(DMat3::from_cols(
        normalize(m.x_axis)?,
        normalize(m.y_axis)?,
        normalize(m.z_axis)?,
    ))
}

fn inverse(m: DMat4) -> Rna<DMat4> {
    let inverse = m.inverse();
    if inverse.is_finite() {
        Ok(inverse)
    } else {
        Err(ShimError::value("singular object transform"))
    }
}

fn object_frame(e: &NativeEngine, o: Handle) -> Rna<DMat3> {
    frame(linear(object_world_dmat4(e, o)?))
}

/// Axes of `calc_orientation_from_type_ex` around the active element of edit object `o`.
pub(super) fn active_element_frame(e: &NativeEngine, t: &Targets, o: Handle, name: &str) -> Rna<DMat3> {
    let parent = |o| e.ptr(o, "parent")?.map_or(Ok(DMat3::IDENTITY), |p| object_frame(e, p));
    match name {
        "NORMAL" => Ok(orientations::selection_frame(e, o, true)?.map_or(DMat3::IDENTITY, |(m, _)| m)),
        "GIMBAL" => match orientations::gimbal(e, o)? {
            Some(basis) => parent(o).map(|p| p * basis),
            None => parent(o),
        },
        "PARENT" => parent(o),
        name => orientation(e, t, o, &Options {
            change: Change::Move(DVec3::ZERO), orientation: name, explicit_frame: None, center: None,
            proportional: None, connected: false, projected: false, time_side: None, alignment: None,
            time_scale: false, translate_origin: false, auto_merge: None, graph_align_auto: false, duplicated_keys: false,
            grease_only: false, texture_space: false, cursor: false, mirror: false, constrained: false, trackball: false, face: None, snap: false, snap_elements: None,
        }, true),
    }
}

fn orientation(
    e: &NativeEngine,
    t: &Targets,
    o: Handle,
    options: &Options<'_>,
    in_edit: bool,
) -> Rna<DMat3> {
    if let Some(m) = options.explicit_frame {
        return Ok(m);
    }
    let scene = t.scene(e)?;
    let scene_value = e.value(scene)?;
    let current = scene_value.field("orientation_slots").and_then(|v| v.at(0));
    let names = ["GLOBAL", "LOCAL", "NORMAL", "VIEW", "GIMBAL", "CURSOR", "PARENT"];
    let name = if options.orientation == "DEFAULT" {
        current.and_then(|slot| {
            let ty = slot.int("type");
            if ty == 1024 {
                scene_value.list("transform_spaces").nth(slot.int("index_custom").max(0) as usize).map(|s| s.string("name"))
            } else { names.get(ty as usize).copied() }
        }).unwrap_or("GLOBAL")
    } else { options.orientation };
    match name {
        "GLOBAL" => Ok(DMat3::IDENTITY),
        "VIEW" => {
            if let Ok(viewport) = super::viewport::Viewport::from_context(e, t) {
                frame(linear(DMat4::from_cols_array(&viewport.inverse_view.to_cols_array().map(f64::from))))
            } else { Ok(DMat3::IDENTITY) }
        }
        "LOCAL" => object_frame(e, o),
        "PARENT" => e
            .ptr(o, "parent")?
            .map_or(Ok(DMat3::IDENTITY), |p| object_frame(e, p)),
        "NORMAL" if in_edit || e.value(o)?.int("mode") == 64 => {
            Ok(orientations::selection_frame(e, t.active(e).unwrap_or(o), pivot_kind(e, t)? == 4)?
                .map_or(DMat3::IDENTITY, |(m, _)| m))
        }
        "GIMBAL" if e.value(o)?.int("mode") != 64 => {
            let Some(basis) = orientations::gimbal(e, o)? else { return object_frame(e, o); };
            e.ptr(o, "parent")?.map_or(Ok(basis), |p| object_frame(e, p).map(|parent| parent * basis))
        }
        "NORMAL" | "GIMBAL" => object_frame(e, if in_edit { o } else { t.active(e).unwrap_or(o) }),
        "CURSOR" => {
            let v = e.get_json(scene, "cursor.matrix")?;
            Ok(linear(DMat4::from_cols_array(&numbers::<16>(
                &v,
                "cursor.matrix",
            )?)))
        }
        name => e.transform_orientation_matrix(scene,name)?
            .map(|mat|DMat3::from_cols_array(&mat.map(f64::from)))
            .ok_or_else(||ShimError::unsupported(format!("'orient_type={name}' is not supported for this transform"))),
    }
}

#[derive(Default)]
struct Bounds(Option<(DVec3, DVec3)>);
impl Bounds {
    fn add(&mut self, point: DVec3) {
        self.0 = Some(match self.0 {
            Some((min, max)) => (min.min(point), max.max(point)),
            None => (point, point),
        });
    }
    fn center(&self) -> Option<DVec3> {
        self.0.map(|(min, max)| (min + max) * 0.5)
    }
}

#[derive(Default)]
struct Centers {
    bounds: Bounds,
    sum: DVec3,
    count: usize,
}

impl Centers {
    fn add(&mut self, point: DVec3) {
        self.bounds.add(point);
        self.sum += point;
        self.count += 1;
    }

    fn resolve(&self, e: &NativeEngine, t: &Targets, center: Option<DVec3>, active: Option<DVec3>) -> Rna<Option<DVec3>> {
        if self.count == 0 { return Ok(None); }
        if center.is_some() { return Ok(center); }
        let p = match pivot_kind(e, t)? {
            0 => self.bounds.center().unwrap(),
            1 => DVec3::from_array(numbers::<3>(&e.get_json(t.scene(e)?, "cursor.location")?, "cursor.location")?),
            4 => active.unwrap_or(self.sum / self.count as f64),
            _ => self.sum / self.count as f64,
        };
        Ok(Some(p))
    }
}

fn pivot_kind(e: &NativeEngine, t: &Targets) -> Rna<i64> {
    Ok(e.value(t.scene(e)?)?.follow("toolsettings").map_or(3, |v| v.int("transform_pivot_point")))
}

/// Fills proportional radius and falloff from tool settings when the call omits them.
fn resolve_proportional(e: &NativeEngine, t: &Targets, k: &Kw, options: &mut Options<'_>) -> Rna<()> {
    if let Some((radius, falloff)) = options.proportional
        && let Some(settings) = e.value(t.scene(e)?)?.follow("toolsettings")
    {
        let radius = if k.contains_key("proportional_size") { radius } else { f64::from(settings.float("proportional_size")) };
        let falloff = if k.contains_key("proportional_edit_falloff") { falloff } else { falloff_name(settings.int("prop_mode")) };
        options.proportional = Some((if radius > 1e-5 { radius } else { 1. }, falloff));
    }
    Ok(())
}

fn dispatch(e: &mut NativeEngine, t: &Targets, options: &Options<'_>, transform: Mode) -> Rna<&'static str> {
    let space = t.area_space(e);
    if options.cursor {
        if let Some((6 | 8, space)) = space {
            let point = DVec3::from_array({
                let [x,y] = e.value(space)?.floats::<2>("cursor");
                [f64::from(x), f64::from(y), 0.]
            });
            let changed = Transform { mode: transform, pivot: options.center.unwrap_or(point), basis: DMat3::IDENTITY }.map_point(point, 1.);
            if changed != point { e.set_vec(space, "cursor_location", &[changed.x as f32, changed.y as f32])?; }
            return FINISHED;
        }
        return cursor(e, t, options, transform);
    }
    if options.texture_space {
        let Some(object) = t.active(e) else { return CANCELLED; };
        if let Mode::Affine(change) = transform {
            let basis = orientation(e, t, object, options, false)?;
            e.transform_texture_space(object, change, linear(object_world_dmat4(e, object)?), basis)?;
            return FINISHED;
        }
        return Err(ShimError::unsupported("texture-space transform mode"));
    }
    if options.grease_only {
        let Some(object) = t.active(e) else { return CANCELLED; };
        let value = e.value(object)?;
        return if value.int("type") == 30 && value.int("mode") == 1 {
            geometry::edit_geometry(e, t, object, options, transform)
        } else { CANCELLED };
    }
    if let Some((kind, space)) = space && kind != 1 {
        return editor::transform(e, t, kind, space, options, transform);
    }
    let Some(object) = t.active(e) else { return objects(e, t, options, transform); };
    let mode = e.value(object)?.int("mode");
    match mode {
        0 => objects(e, t, options, transform),
        1 if edit_poll(e, t, "EDIT") => edit(e, t, options, transform, None),
        1 => geometry::edit_geometry(e, t, object, options, transform),
        2 => {
            let basis = orientation(e, t, object, options, false)?;
            let scene = t.scene(e)?;
            let center = if pivot_kind(e, t)? == 1 && options.center.is_none() {
                Some(DVec3::from_array(e.value(scene)?.floats::<3>("cursor.location").map(f64::from)))
            } else { options.center };
            let radius = sculpt::elastic_radius(e, t, object, scene)?;
            if e.transform_sculpt(object, scene, basis, center, transform, radius.as_deref())? { FINISHED } else { CANCELLED }
        }
        32 => {
            let Some(system) = t.particle_system.or(e.active_particle_system(object)?) else { return CANCELLED; };
            let around = pivot_kind(e, t)?;
            let scene = t.scene(e)?;
            let center = if around == 1 && options.center.is_none() {
                Some(DVec3::from_array(numbers::<3>(&e.get_json(scene, "cursor.location")?, "cursor.location")?))
            } else { options.center };
            let basis = orientation(e, t, object, options, false)?;
            let face = options.face;
            let moved = e.transform_particle_hair(system, scene, basis, center, around == 3, transform, options.proportional,
                &|initial, current| face.map_or(current, |face| face.apply(initial, current)))?;
            Ok(if moved { "FINISHED" } else { "CANCELLED" })
        }
        64 => pose::pose(e, t, object, options, transform),
        4 | 8 | 16 | 512 | 1024 | 2048 | 4096 => CANCELLED,
        _ => Err(ShimError::unsupported(format!("transform object mode={mode}"))),
    }
}

fn cursor(e: &mut NativeEngine, t: &Targets, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let value = e.get_json(scene, "cursor.matrix")?;
    let current = DMat4::from_cols_array(&numbers::<16>(&value, "cursor.matrix")?);
    let position = current.w_axis.truncate();
    let basis = t.active(e).map(|object| orientation(e, t, object, options, false)).transpose()?.unwrap_or(DMat3::IDENTITY);
    let next = Transform { mode, pivot: options.center.unwrap_or(position), basis }.map_point(position, 1.);
    if let Mode::Affine(change @ Change::Rotate(_, angle)) = mode && angle != 0. {
        let mat = change.linear(basis, 1.) * linear(current);
        let matrix = DMat4::from_cols(mat.x_axis.extend(0.), mat.y_axis.extend(0.), mat.z_axis.extend(0.), next.extend(1.));
        e.set_json(scene, "cursor.matrix", json!(matrix.to_cols_array()))?;
    } else if next != position {
        e.set_vec(scene, "cursor.location", &float3(next)?)?;
    }
    FINISHED
}

/// Blender places an object without its constraints unless one of them has to be
/// compensated for (`constraints_list_needinv`).
fn constraints_need_inverse(object: ba_blend::Value<'_>, mode: Mode) -> bool {
    let rotating = matches!(mode, Mode::Affine(Change::Rotate(..)));
    let turning_or_moving = rotating || matches!(mode, Mode::Affine(Change::Move(_)));
    object.list("constraints").any(|constraint| {
        let kind = constraint.int("type");
        let flag = constraint.int("flag");
        // Disabled constraints count for nothing, except disabled IK.
        if flag & (1 << 9) != 0 || constraint.float("enforce") == 0. || flag & (1 << 2) != 0 && kind != 3 {
            return false;
        }
        let data = |field| constraint.follow("data").map_or(0, |data| data.int(field));
        match kind {
            4 | 18 | 26 | 28 | 30 => true,
            1 => data("flag") & 7 == 7,
            8 => rotating && matches!(data("mix_mode"), 1 | 3),
            12 => {
                let mix = data("mix_mode");
                turning_or_moving && matches!(mix, 2 | 3) || rotating && mix == 5
            }
            23 => {
                let mix = data("mix_mode");
                turning_or_moving && matches!(mix, 1 | 5) || rotating && mix == 3
            }
            19 => rotating && data("to") == 1 && data("mix_mode_rot") == 2,
            _ => false,
        }
    })
}

/// Where the object would be without its constraints; `None` keeps the evaluated matrix.
fn unconstrained_matrix(e: &NativeEngine, object: Handle, mode: Mode) -> Rna<Option<DMat4>> {
    let v = e.value(object)?;
    if v.list("constraints").next().is_none() || constraints_need_inverse(v, mode) { return Ok(None); }
    let local = DMat4::from_cols_array_2d(&ba_blend::scene::local_matrix(v).map(|r| r.map(f64::from)));
    let Some(parent) = e.ptr(object, "parent")? else { return Ok(Some(local)); };
    if v.int("partype") & 15 != 0 { return Ok(None); }
    let inverse = DMat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(v).map(|r| r.map(f64::from)));
    Ok(Some(object_world_dmat4(e, parent)? * inverse * local))
}

fn record_cancelled_object_conversion(e: &mut NativeEngine, t: &Targets) -> Rna<()> {
    let selected = t.selected(e)?.into_iter().collect::<HashSet<_>>();
    let mut matrices = std::collections::HashMap::new();
    for &object in &selected {
        if e.value(object)?.ptr("id.lib") != 0 { continue; }
        let Some(matrix) = unconstrained_matrix(e, object, Mode::Align)? else { continue; };
        let mut parent = e.ptr(object, "parent")?;
        let mut seen = HashSet::new();
        while let Some(ancestor) = parent.filter(|&p| seen.insert(p)) {
            if selected.contains(&ancestor) { break; }
            parent = e.ptr(ancestor, "parent")?;
        }
        if parent.is_none() {
            matrices.insert(object, matrix.to_cols_array().map(|x| x as f32));
        }
    }
    e.record_transform_original_matrices(matrices);
    Ok(())
}

struct Object {
    handle: Handle,
    world: DMat4,
    /// The position the transform moves.
    origin: DVec3,
    parent_inverse: DMat4,
    scale: DVec3,
    location: DVec3,
    rotation: Option<Rotation>,
    locks: i64,
    selected: bool,
}

struct Rotation {
    mode: i64,
    previous: DVec3,
    q: DQuat,
}

fn euler_order(mode: i64) -> (EulerRot, [usize; 3]) {
    match mode {
        2 => (EulerRot::YZX, [1, 2, 0]),
        3 => (EulerRot::ZXY, [2, 0, 1]),
        4 => (EulerRot::XZY, [0, 2, 1]),
        5 => (EulerRot::YXZ, [1, 0, 2]),
        6 => (EulerRot::XYZ, [0, 1, 2]),
        _ => (EulerRot::ZYX, [2, 1, 0]),
    }
}

impl Rotation {
    fn property(&self) -> &'static str {
        match self.mode {
            0 => "rotation_quaternion",
            -1 => "rotation_axis_angle",
            _ => "rotation_euler",
        }
    }

    fn read(e: &NativeEngine, h: Handle) -> Rna<Self> {
        let v = e.value(h)?;
        let mode = v.int("rotmode");
        let previous = DVec3::from_array(v.floats::<3>(if v.ty() == "bPoseChannel" { "eul" } else { "rot" }).map(f64::from));
        let q = match mode {
            0 => {
                let [w, x, y, z] = v.floats::<4>("quat").map(f64::from);
                let q = DQuat::from_xyzw(x, y, z, w);
                if q.length_squared() > 1e-20 {
                    q.normalize()
                } else {
                    DQuat::IDENTITY
                }
            }
            -1 => {
                let axis = DVec3::from_array(v.floats::<3>("rotAxis").map(f64::from));
                DQuat::from_axis_angle(
                    axis.try_normalize().unwrap_or(DVec3::Y),
                    f64::from(v.float("rotAngle")),
                )
            }
            _ => {
                let (order, [a, b, c]) = euler_order(mode);
                DQuat::from_euler(order, previous[a], previous[b], previous[c])
            }
        };
        Ok(Self { mode, q, previous })
    }
    fn write(&self, e: &mut NativeEngine, h: Handle, q: DQuat, locks: i64) -> Rna<()> {
        let q = if self.mode <= 0 && locks & (8 | 16 | 32) != 0 && locks & 1024 == 0 {
            let (x,y,z) = q.to_euler(EulerRot::XYZ);
            let (a,b,c) = self.q.to_euler(EulerRot::XYZ);
            let new = [if locks & 8 != 0 { a } else { x }, if locks & 16 != 0 { b } else { y }, if locks & 32 != 0 { c } else { z }];
            DQuat::from_euler(EulerRot::XYZ, new[0], new[1], new[2])
        } else { q };
        match self.mode {
            0 => {
                let q = if q.dot(self.q) < 0. { -q } else { q };
                let mut out = [q.w as f32, q.x as f32, q.y as f32, q.z as f32];
                if locks & 1024 != 0 {
                    let old = e.value(h)?.floats::<4>("quat");
                    for (i, bit) in [512, 8, 16, 32].into_iter().enumerate() {
                        if locks & bit != 0 { out[i] = old[i]; }
                    }
                }
                e.set_vec(h, "rotation_quaternion", &out)
            }
            -1 => {
                let (axis, angle) = q.to_axis_angle();
                let mut out = [angle as f32, axis.x as f32, axis.y as f32, axis.z as f32];
                if locks & 1024 != 0 {
                    let v = e.value(h)?;
                    let [x, y, z] = v.floats::<3>("rotAxis");
                    let old = [v.float("rotAngle"), x, y, z];
                    for (i, bit) in [512, 8, 16, 32].into_iter().enumerate() {
                        if locks & bit != 0 { out[i] = old[i]; }
                    }
                }
                e.set_vec(h, "rotation_axis_angle", &out)
            }
            _ => {
                let (order, [a, b, c]) = euler_order(self.mode);
                let (x, y, z) = q.to_euler(order);
                let nearby = |i: usize, v: f64| {
                    v + ((self.previous[i] - v) / std::f64::consts::TAU).round()
                        * std::f64::consts::TAU
                };
                let candidates = [
                    [nearby(a, x), nearby(b, y), nearby(c, z)],
                    [
                        nearby(a, x + std::f64::consts::PI),
                        nearby(b, std::f64::consts::PI - y),
                        nearby(c, z + std::f64::consts::PI),
                    ],
                ];
                let cost = |v: [f64; 3]| {
                    (v[0] - self.previous[a]).abs()
                        + (v[1] - self.previous[b]).abs()
                        + (v[2] - self.previous[c]).abs()
                };
                let v = if cost(candidates[0]) <= cost(candidates[1]) {
                    candidates[0]
                } else {
                    candidates[1]
                };
                let mut out = self.previous;
                for (i, value) in [a, b, c].into_iter().zip(v) {
                    if locks & (8 << i) == 0 {
                        out[i] = value;
                    }
                }
                e.set_vec(h, "rotation_euler", &out.as_vec3().to_array())
            }
        }
    }
}

fn objects(e: &mut NativeEngine, t: &Targets, options: &Options<'_>, mode: Mode) -> Rna<&'static str> {
    let flags = e.value(t.scene(e)?)?.follow("toolsettings").map_or(0, |s| s.int("transform_flag"));
    let axis_only = flags & 1 != 0;
    let origins = flags & 2 != 0;
    let skip_children = flags & 4 != 0;
    if origins || skip_children {
        e.transaction(|e| transform_objects(e, t, options, mode, axis_only, origins, skip_children))
    } else {
        transform_objects(e, t, options, mode, axis_only, false, false)
    }
}

/// The unselected objects Blender adds to a proportional object transform: visible and
/// selectable ones that are neither a parent nor, unless rotating about individual origins,
/// a child of the selection.
fn proportional_objects(e: &NativeEngine, t: &Targets, selected: &HashSet<Handle>, child_rotation: bool) -> Rna<HashSet<Handle>> {
    let Some(layer) = t.member("view_layer").or_else(|| e.view_layer().ok()) else { return Ok(HashSet::new()); };
    let excluded = match t.area_space(e) {
        Some((1, space)) => e.value(space)?.int("object_type_exclude_select") as u32,
        _ => 0,
    };
    let selectable: HashSet<u64> = e.value(layer)?.list("object_bases").filter(|base| base.int("flag") & (2 | 4) == 2 | 4
        && base.follow("object").is_some_and(|o| 1u32.checked_shl(o.int("type") as u32).unwrap_or(0) & excluded == 0))
        .map(|base| base.ptr("object")).collect();
    let mut parents = HashSet::new();
    if !child_rotation {
        for &object in selected {
            let mut current = e.ptr(object, "parent")?;
            while let Some(parent) = current.filter(|&p| parents.insert(p)) { current = e.ptr(parent, "parent")?; }
        }
    }
    let mut out = HashSet::new();
    for object in super::scene_objects(e)? {
        if selected.contains(&object) || parents.contains(&object) || !selectable.contains(&object.old()) { continue; }
        if !child_rotation {
            let mut seen = HashSet::new();
            let mut current = e.ptr(object, "parent")?;
            // `mark_children` reads Object.flag, not Base.flag. A selected base need
            // not have the legacy Object.SELECT bit set.
            while let Some(parent) = current.filter(|&p| seen.insert(p)) {
                if e.value(parent)?.int("flag") & (1 | 1 << 8) != 0 { break; }
                current = e.ptr(parent, "parent")?;
            }
            if current.is_some_and(|p| e.value(p).is_ok_and(|v| v.int("flag") & (1 | 1 << 8) != 0)) { continue; }
        }
        out.insert(object);
    }
    Ok(out)
}

fn transform_objects(e: &mut NativeEngine, t: &Targets, options: &Options<'_>, mode: Mode, axis_only: bool, origins: bool, skip_children: bool) -> Rna<&'static str> {
    let batch_move = matches!(mode, Mode::Affine(Change::Move(_)))
        && options.face.is_none() && options.alignment.is_none();
    // A translation has no center term. Unless falloff, basis conversion
    // through a parent, or origin maintenance needs it, don't evaluate it.
    let centerless_move = batch_move && options.proportional.is_none() && !origins && !skip_children;
    let selected_order = t.selected(e)?;
    let selected: HashSet<_> = selected_order.iter().copied().collect();
    let child_rotation = matches!(mode, Mode::Affine(Change::Rotate(..))) && options.center.is_none() && pivot_kind(e, t)? == 2;
    let companions = if options.proportional.is_some() {
        proportional_objects(e, t, &selected, child_rotation)?
    } else {
        HashSet::new()
    };
    let mut all = selected_order;
    if !companions.is_empty() {
        all.extend(super::scene_objects(e)?.into_iter().filter(|h| companions.contains(h)));
    }
    if selected.is_empty() {
        return CANCELLED;
    }
    let global_frame = || -> Rna<Option<DMat3>> {
        Ok(if options.explicit_frame.is_some() { options.explicit_frame }
        else if options.orientation == "GLOBAL" || options.orientation == "DEFAULT"
            && e.value(t.scene(e)?)?.field("orientation_slots").and_then(|slots| slots.at(0))
                .is_none_or(|slot| slot.int("type") == 0)
        { Some(DMat3::IDENTITY) } else { None })
    };
    let simple_move = if centerless_move && let Mode::Affine(change) = mode {
        Some((change, global_frame()?.map(|frame| change.offset(frame, 1.))))
    } else { None };
    let mut simple_locations = if simple_move.is_some() { Vec::with_capacity(all.len()) } else { Vec::new() };
    let mut work = Vec::new();
    let mut centers = Centers::default();
    let mut data_origins = Vec::new();
    for h in all {
        let chosen = selected.contains(&h);
        let v = e.value(h)?;
        let direct_parent = if v.ptr("parent") == 0 { None } else { e.ptr(h, "parent")? };
        let mut parent = direct_parent;
        let mut seen = HashSet::new();
        let mut inherited = false;
        while let Some(p) = parent.filter(|&p| seen.insert(p)) {
            if selected.contains(&p) {
                inherited = true;
                break;
            }
            parent = e.ptr(p, "parent")?;
        }
        if chosen && inherited && !child_rotation { continue; }
        if v.ptr("id.lib") != 0 { continue; }
        let world = if centerless_move && direct_parent.is_none() { DMat4::IDENTITY }
            else { object_world_dmat4(e, h)? };
        if origins {
            let Some(data) = e.ptr(h, "data")? else { continue; };
            let raw = e.value(data)?;
            if raw.ptr("id.lib") != 0 { continue; }
            if raw.ty() != "Mesh" || raw.int("id.us") > 1 || v.list("constraints").next().is_some() {
                return Err(ShimError::unsupported("origins-only transform requires unique writable Mesh data and unconstrained objects"));
            }
            data_origins.push((h, data, world));
        }
        let origin = if centerless_move { DVec3::ZERO }
            else { unconstrained_matrix(e, h, mode)?.unwrap_or(world).w_axis.truncate() };
        if chosen && !inherited { centers.add(origin); }
        let parent_inverse = if let Some(parent) = direct_parent {
            let parent_record = e.value(parent)?;
            let path = parent_record.int("type") == 2 && parent_record.follow("data").is_some_and(|c| c.int("flag") & 8 != 0);
            if v.int("partype") & 15 != 0 || path {
                if v.list("constraints").next().is_some() {
                    return Err(ShimError::unsupported("constrained bone, vertex, or curve-path parent"));
                }
                DMat4::from_cols_array_2d(&ba_blend::scene::local_matrix(v).map(|r| r.map(f64::from))) * inverse(world)?
            } else {
                inverse(object_world_dmat4(e, parent)? * DMat4::from_cols_array_2d(
                    &ba_blend::scene::read_parent_inverse(v).map(|r| r.map(f64::from)),
                ))?
            }
        } else { DMat4::IDENTITY };
        if let Some((change, shared_delta)) = simple_move {
            let delta = match shared_delta {
                Some(delta) => delta,
                None => change.offset(orientation(e, t, h, options, false)?, 1.),
            };
            let location = DVec3::from_array(v.floats::<3>("loc").map(f64::from));
            let locks = v.int("protectflag");
            let mut next = location + parent_inverse.transform_vector3(delta);
            for i in 0..3 {
                if locks & (1 << i) != 0 { next[i] = location[i]; }
            }
            if next != location { simple_locations.push((h, float3(next)?)); }
            continue;
        }
        work.push(Object {
            handle: h,
            world,
            origin,
            parent_inverse,
            selected: chosen,
            location: DVec3::from_array(v.floats::<3>("loc").map(f64::from)),
            scale: if batch_move { DVec3::ONE } else {
                DVec3::from_array(v.floats::<3>(if v.field("scale").is_some() { "scale" } else { "size" }).map(f64::from))
            },
            rotation: (!batch_move).then(|| Rotation::read(e, h)).transpose()?,
            locks: v.int("protectflag"),
        });
    }
    if simple_move.is_some() {
        if centers.count == 0 { return CANCELLED; }
        e.write_object_move_locations(&simple_locations)?;
        return FINISHED;
    }
    let active = if pivot_kind(e, t)? == 4 && options.center.is_none() {
        match t.active(e) {
            Some(h) => Some(match work.iter().find(|obj| obj.handle == h) {
                Some(obj) => obj.origin,
                None => object_world_dmat4(e, h)?.w_axis.truncate(),
            }),
            None => None,
        }
    } else { None };
    if centers.count == 0 { return CANCELLED; }
    let pivot = centers.resolve(e, t, options.center, active)?.unwrap();
    let individual = options.center.is_none() && pivot_kind(e, t)? == 2;
    let sources: Vec<_> = if options.proportional.is_some() {
        work.iter()
            .filter(|obj| obj.selected)
            .map(|obj| obj.origin)
            .collect()
    } else {
        Vec::new()
    };
    let mode = match mode {
        Mode::ToSphere { factor, .. } => {
            let (sum, weight) = work.iter().fold((0., 0.), |(sum, weight), obj| {
                let p = obj.origin;
                let w = influence(p, obj.selected, &sources, options.proportional);
                (sum + p.distance(pivot) * w, weight + w)
            });
            Mode::ToSphere { factor, radius: sum / weight }
        }
        _ => mode,
    };
    // Compute from the original transforms, not from already moved active/parent objects.
    let shared_frame = global_frame()?;
    let frames = shared_frame.is_none().then(|| work.iter()
        .map(|obj| orientation(e, t, obj.handle, options, false))
        .collect::<Rna<Vec<_>>>()).transpose()?;
    let center_frame =
        if options.orientation == "LOCAL" && matches!(mode, Mode::Affine(Change::Scale(..))) {
            t.active(e)
                .map(|a| orientation(e, t, a, options, false))
                .transpose()?
        } else {
            None
        };
    let mut children = Vec::new();
    if skip_children {
        let moving = work.iter().filter(|o| influence(o.origin, o.selected, &sources, options.proportional) != 0.)
            .map(|o| (o.handle, o.world)).collect::<std::collections::HashMap<_, _>>();
        for (&parent, &previous) in &moving {
            for child in e.collection_items(parent, "children")? {
                if selected.contains(&child) || moving.contains_key(&child) { continue; }
                let record = e.value(child)?;
                if record.ptr("id.lib") != 0 { continue; }
                if record.int("partype") & 15 != 0 || record.list("constraints").next().is_some() {
                    return Err(ShimError::unsupported("keeping a constrained or non-object child fixed"));
                }
                let parent_inverse = DMat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(record).map(|r| r.map(f64::from)));
                children.push((child, parent, previous, parent_inverse));
            }
        }
    }
    let mut locations = if batch_move { Vec::with_capacity(work.len()) } else { Vec::new() };
    let mut projection_offsets = std::collections::HashMap::new();
    for (i, obj) in work.into_iter().enumerate() {
        let frame = shared_frame.unwrap_or_else(|| frames.as_ref().unwrap()[i]);
        let world_pos = obj.origin;
        let w = influence(world_pos, obj.selected, &sources, options.proportional);
        if w == 0. {
            continue;
        }
        let mut new_pos = Transform {
            mode,
            pivot: if individual || matches!(mode, Mode::Align) { world_pos } else { pivot },
            basis: center_frame.unwrap_or(frame),
        }.map_point(world_pos, w);
        let rotation_snap = options.alignment.map(|(normal, source)| {
            let rotation = align_rotation(obj.world.z_axis.truncate(), normal);
            let offset = world_pos - source.unwrap_or(pivot);
            new_pos += (rotation * offset - offset) * w;
            rotation
        });
        let mut loc = obj.location + obj.parent_inverse.transform_vector3(new_pos - world_pos);
        for i in 0..3 {
            if obj.locks & (1 << i) != 0 {
                loc[i] = obj.location[i];
            }
        }
        // Individual snapping ignores the location locks.
        let mut surface_normal = None;
        if let Some(face) = options.face {
            let parent = obj.parent_inverse;
            let local_offset = inverse(parent)?.transform_vector3(loc - obj.location);
            let mut inherited_offset = DVec3::ZERO;
            if face.projects() && !companions.is_empty() && matches!(mode, Mode::Affine(Change::Move(_))) {
                let mut ancestor = e.ptr(obj.handle, "parent")?;
                while let Some(h) = ancestor {
                    if let Some(&offset) = projection_offsets.get(&h) {
                        inherited_offset = offset;
                        break;
                    }
                    ancestor = e.ptr(h, "parent")?;
                }
                // Projecting evaluates the parent before adding the correction to its location.
                projection_offsets.insert(obj.handle, inherited_offset + local_offset);
            }
            let current = world_pos + local_offset + inherited_offset;
            if let Some((hit, normal)) = face.project(current) {
                loc += parent.transform_vector3(hit - current);
                surface_normal = face.align.then_some(normal);
            } else if let Some(hit) = face.nearest(current, loc) {
                // Blender measures from the local location of a parented object.
                loc += parent.transform_vector3(hit - loc);
            }
        }
        if loc != obj.location {
            let position = float3(loc)?;
            if batch_move { locations.push((obj.handle, position)); }
            else { e.set_vec(obj.handle, "location", &position)?; }
        }
        if axis_only || batch_move { continue; }
        let rotation = obj.rotation.as_ref().unwrap();
        if let Some(turn) = rotation_snap {
            let parent_rotation = DQuat::from_mat3(&proper(frame_mat(linear(obj.parent_inverse))?));
            rotation.write(e, obj.handle, parent_rotation * turn * parent_rotation.conjugate() * rotation.q, obj.locks)?;
        }
        if let Some(normal) = surface_normal {
            // The projected object points its initial local Z along the face normal.
            let parent_rotation = DQuat::from_mat3(&proper(frame_mat(linear(obj.parent_inverse))?));
            let turn = align_rotation(obj.world.z_axis.truncate(), normal);
            rotation.write(e, obj.handle, parent_rotation * turn * parent_rotation.conjugate() * rotation.q, obj.locks)?;
        }
        match mode {
            Mode::Align => {
                let parent_rotation = proper(frame_mat(linear(obj.parent_inverse))?);
                let axis = proper(frame_mat(linear(obj.world))?);
                let delta = parent_rotation * proper(frame_mat(frame)?) * axis.transpose() * parent_rotation.transpose();
                let next = rotation.q.slerp(DQuat::from_mat3(&delta) * rotation.q, w);
                rotation.write(e, obj.handle, next, obj.locks)?;
            }
            Mode::Affine(change @ Change::Rotate(_, angle)) if angle != 0. && surface_normal.is_none() => {
                let parent_rotation = proper(frame_mat(linear(obj.parent_inverse))?);
                let turn = parent_rotation * change.linear(frame, w) * parent_rotation.transpose();
                rotation.write(e, obj.handle, DQuat::from_mat3(&turn) * rotation.q, obj.locks)?;
            }
            Mode::Affine(change @ Change::Scale(factors, mirrored)) if factors != DVec3::ONE => {
                let orient = change.linear(frame, w);
                let parent = linear(obj.parent_inverse);
                let basis = DMat3::from_quat(rotation.q);
                let to_world = parent.inverse() * basis;
                let mut scaled = basis.transpose() * parent * orient * to_world;
                let mut scale = obj.scale;
                if mirrored {
                    for i in 0..3 {
                        if factors[i] < 0. {
                            *scaled.col_mut(i) *= -1.;
                        }
                    }
                    rotation.write(
                        e,
                        obj.handle,
                        rotation.q * DQuat::from_mat3(&proper(frame_mat(scaled)?)),
                        obj.locks,
                    )?;
                }
                for i in 0..3 {
                    if obj.locks & (64 << i) == 0 {
                        let len = if mirrored {
                            factors[i]
                        } else {
                            let col = scaled.col(i);
                            col.length().copysign(col[i])
                        };
                        scale[i] *= len;
                    }
                }
                e.set_vec(obj.handle, "scale", &float3(scale)?)?;
            }
            _ => (),
        }
    }
    e.write_object_move_locations(&locations)?;
    for (child, parent, previous, parent_inverse) in children {
        let current = object_world_dmat4(e, parent)?;
        if current != previous {
            let inverse = inverse(current)? * previous * parent_inverse;
            e.set_vec(child, "matrix_parent_inverse", &inverse.as_mat4().to_cols_array())?;
        }
    }
    for (object, mesh, previous) in data_origins {
        let current = object_world_dmat4(e, object)?;
        if previous != current {
            e.api_mesh_transform(mesh, (inverse(current)? * previous).as_mat4(), true)?;
        }
    }
    FINISHED
}

fn frame_mat(m: DMat3) -> Rna<DMat3> {
    let r = frame(m)?;
    let y = (r.z_axis.cross(r.x_axis)).normalize_or_zero();
    if y == DVec3::ZERO {
        return Err(ShimError::value("singular transform orientation"));
    }
    Ok(DMat3::from_cols(y.cross(r.z_axis), y, r.z_axis))
}
fn proper(m: DMat3) -> DMat3 {
    if m.determinant() < 0. { -m } else { m }
}

fn float3(v: DVec3) -> Rna<[f32; 3]> {
    if v.as_vec3().is_finite() {
        Ok(v.as_vec3().to_array())
    } else {
        Err(ShimError::value(
            "transform produces non-finite coordinates",
        ))
    }
}

fn influence(
    pos: DVec3,
    selected: bool,
    sources: &[DVec3],
    proportional: Option<(f64, &str)>,
) -> f64 {
    if selected {
        return 1.;
    }
    let Some((radius, falloff)) = proportional else {
        return 0.;
    };
    let distance = sources
        .iter()
        .map(|p| p.distance_squared(pos))
        .fold(f64::INFINITY, f64::min);
    proportional_weight(distance,radius,falloff)
}

/// `drand48` seeded from the clock, as Blender's random falloff is.
fn random_unit() -> f64 {
    thread_local!(static STATE: std::cell::Cell<u64> = const { std::cell::Cell::new(0) });
    STATE.with(|state| {
        let mut x = state.get();
        if x == 0 {
            let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH)
                .map_or(0, |t| t.as_secs() as u32);
            x = (u64::from(seed) << 16) | 0x330e;
        }
        x = x.wrapping_mul(0x5deece66d).wrapping_add(0xb) & 0xffff_ffff_ffff;
        state.set(x);
        (x >> 17) as f64 / 2147483648.
    })
}

pub(super) fn proportional_weight(distance:f64,radius:f64,falloff:&str)->f64 {
    if distance > radius * radius {
        return 0.;
    }
    let x = 1. - distance.sqrt() / radius;
    match falloff {
        "SPHERE" => (2. * x - x * x).sqrt(),
        "ROOT" => x.sqrt(),
        "INVERSE_SQUARE" => x * (2. - x),
        "SHARP" => x * x,
        "LINEAR" => x,
        "CONSTANT" => 1.,
        "RANDOM" => x * random_unit(),
        _ => x * x * (3. - 2. * x),
    }
}

struct EditWork {
    object: Handle,
    handle: Handle,
    world: DMat4,
    coords: Vec<f32>,
    selected: Vec<i32>,
    hidden: Vec<i32>,
    /// The stored vertex of each entry, when only the selected ones were read.
    rows: Option<Vec<usize>>,
}

impl EditWork {
    #[inline]
    fn is_selected(&self, index: usize) -> bool {
        self.rows.is_some() || self.selected[index] != 0
    }

    #[inline]
    fn is_hidden(&self, index: usize) -> bool {
        self.rows.is_none() && self.hidden[index] != 0
    }
}

/// The vertex columns of each edited mesh. `sparse` carries the mirror option of a
/// transform that moves nothing but selected vertices, which then reads only those.
fn prepare_edit(e: &NativeEngine, t: &Targets, sparse: Option<bool>) -> Rna<Vec<EditWork>> {
    let mut work = Vec::new();
    for object in edit_objects(e, t)? {
        let Some(handle) = e.ptr(object, "data")? else {
            continue;
        };
        let value = e.value(handle)?;
        if let Some(mirror) = sparse
            && value.ptr("key") == 0
            && !(mirror && value.int("symmetry") & 7 != 0)
        {
            let rows = e.mesh_selected_rows(handle, "vertices", true)?;
            if rows.is_empty() {
                continue;
            }
            let coords = e.mesh_vertex_positions_at(handle, &rows)?;
            work.push(EditWork {
                object,
                handle,
                world: object_world_dmat4(e, object)?,
                coords,
                selected: Vec::new(),
                hidden: Vec::new(),
                rows: Some(rows),
            });
            continue;
        }
        let selected = e.foreach_get_ints(handle, "vertices", "select", 1)?;
        if !selected.iter().any(|&x| x != 0) {
            continue;
        }
        let coords = e.edit_transform_shape_coordinates(object, handle)?
            .map_or_else(|| e.foreach_get_floats(handle, "vertices", "co", 3), Ok)?;
        work.push(EditWork {
            object,
            handle,
            selected,
            world: object_world_dmat4(e, object)?,
            coords,
            hidden: e.foreach_get_ints(handle, "vertices", "hide", 1)?,
            rows: None,
        });
    }
    Ok(work)
}

fn coords(row: &[f32]) -> DVec3 {
    DVec3::new(row[0] as f64, row[1] as f64, row[2] as f64)
}

fn edit(e: &mut NativeEngine, t: &Targets, options: &Options<'_>, mode: Mode, shrink: Option<(f64, bool)>) -> Rna<&'static str> {
    let Some(plan) = MeshEditPlan::read(e, t, options, mode, shrink, options.alignment.is_some())? else { return CANCELLED; };
    let updates = plan.positions(mode, options.alignment, options.face)?;
    plan.write(e, &updates)
}

type MeshPositionRows = Vec<(u64, Vec<(usize, [f32; 3])>)>;

struct MeshEditPlan {
    rows: Vec<MeshEditRows>,
    pivot: DVec3,
    uv_flags: i64,
    auto_merge: Option<(f32, bool)>,
    align_face: bool,
    shrink: Option<(f64, bool)>,
}

struct MeshEditRows {
    mesh: EditWork,
    inverse: DMat4,
    basis: DMat3,
    islands: Option<Vec<DVec3>>,
    weights: Option<Vec<f64>>,
    mirror: Option<mesh_space::Mirror>,
    normals: Option<Vec<DVec3>>,
}

impl MeshEditPlan {
fn uniform_preview(&self, basis: DMat3) -> bool {
    self.rows.iter().all(|row| {
        row.basis == basis && row.islands.is_none() && row.weights.is_none()
            && row.mirror.is_none() && row.normals.is_none()
    })
}

fn read(e: &NativeEngine, t: &Targets, options: &Options<'_>, mode: Mode, shrink: Option<(f64, bool)>, align: bool) -> Rna<Option<Self>> {
    let pivot_kind = pivot_kind(e, t)?;
    let individual = options.center.is_none() && pivot_kind == 2 && !matches!(mode, Mode::Affine(Change::Move(_)));
    let settings = e.value(t.scene(e)?)?.follow("toolsettings");
    let uv_flags = settings.map_or(0, |s| s.int("uvcalc_flag"));
    let auto_merge = settings.and_then(|s| {
        let flags = s.int("automerge");
        options.auto_merge.or_else(|| (flags & 1 != 0).then_some(flags & 2 != 0))
            .filter(|&split| split || options.auto_merge.is_none())
            .map(|split| (s.float("doublimit"), split))
    });
    let selected_only = options.proportional.is_none() && shrink.is_none() && !align && !individual
        && uv_flags & (1 << 4) == 0 && auto_merge.is_none();
    let work = prepare_edit(e, t, selected_only.then_some(options.mirror))?;
    let mut centers = Centers::default();
    let mut sources = Vec::new();
    let projected = if options.projected && options.proportional.is_some() && !options.connected {
        super::viewport::Viewport::from_context(e, t).ok().map(|v| v.inverse_view.z_axis.truncate().normalize_or_zero().as_dvec3())
    } else { None };
    let project = |p: DVec3| projected.map_or(p, |axis| p - axis * p.dot(axis));
    for mesh in &work {
        for (i, p) in mesh.coords.chunks_exact(3).enumerate() {
            if mesh.is_selected(i) && !mesh.is_hidden(i) {
                let pos = mesh.world.transform_point3(coords(p));
                centers.add(pos);
                if options.proportional.is_some() && !options.connected {
                    sources.push(project(pos));
                }
            }
        }
    }
    let active = if options.center.is_none() && pivot_kind == 4 { mesh_space::active_pivot(e, t)? } else { None };
    let Some(pivot) = centers.resolve(e, t, options.center, active)? else { return Ok(None); };
    let align_face = matches!(mode, Mode::Align) && e.mesh_select_mode()? & 4 != 0;
    let radius = options.proportional.filter(|_| options.connected).map(|(r, _)| r);
    let source_tree = (sources.len() >= 32).then(|| {
        ba_core::dom::geom::bvh::BoxBvh::build(sources.iter().map(|p| {
            let point = p.to_array();
            (point, point)
        }))
    });
    let prepare = |mesh: EditWork| -> Rna<MeshEditRows> {
        let mut islands = None;
        let mut distances = None;
        let value = e.value(mesh.handle)?;
        let mirror = if options.mirror { value.int("symmetry") as u8 & 7 } else { 0 };
        let topology_mirror = mirror != 0 && value.int("editflag") & 16 != 0;
        let topology = (individual || radius.is_some() || topology_mirror || shrink.is_some() || align).then(|| e.mesh_read(mesh.handle)).transpose()?;
        if let Some(topology) = &topology {
            if let Some(radius) = radius {
                let (d, nearest) = mesh_space::connected(e, &mesh, topology, radius, individual)?;
                distances = Some(d);
                if individual { islands = Some(mesh_space::individual(e, &mesh, topology, Some(&nearest))?); }
            } else if individual {
                islands = Some(mesh_space::individual(e, &mesh, topology, None)?);
            }
        }
        let mirror = (mirror != 0).then(|| match &topology {
            Some(m) if topology_mirror => mesh_space::Mirror::topological(&mesh, mirror, options.proportional.is_some(), m),
            _ => mesh_space::Mirror::new(&mesh, mirror, options.proportional.is_some()),
        });
        let normals = if let Some((_, even)) = shrink {
            Some(reshape::shrink_normals(e, &mesh, topology.as_ref().unwrap(), even)?)
        } else if align {
            let topology = topology.as_ref().unwrap();
            Some(ba_blend::mesh::vertex_normals(mesh.coords.as_chunks::<3>().0, &topology.corner_verts, &topology.face_offsets, None)?
                .into_iter().map(|p| coords(&p)).collect())
        } else { None };
        let weights = options.proportional.map(|(radius, falloff)| {
            use rayon::prelude::*;
            let points = mesh.coords.as_chunks::<3>().0;
            let weight = |(i, p): (usize, &[f32; 3])| {
                if mesh.hidden[i] != 0 { return 0.; }
                if mesh.selected[i] != 0 { return 1.; }
                let distance = if let Some(d) = &distances {
                    d[i] * d[i]
                } else {
                    let point = project(mesh.world.transform_point3(coords(p)));
                    if let Some(tree) = &source_tree {
                        tree.nearest_distance_squared(point.to_array(), f64::INFINITY)
                    } else {
                        sources.iter().map(|p| p.distance_squared(point)).fold(f64::INFINITY, f64::min)
                    }
                };
                proportional_weight(distance, radius, falloff)
            };
            if points.len() >= 32_768 && falloff != "RANDOM" {
                points.par_iter().with_min_len(8_192).enumerate().map(weight).collect()
            } else {
                points.iter().enumerate().map(weight).collect()
            }
        });
        Ok(MeshEditRows {
            inverse: inverse(mesh.world)?,
            basis: orientation(e, t, mesh.object, options, true)?,
            mesh, islands, weights, mirror, normals,
        })
    };
    let rows = work.into_iter().map(prepare).collect::<Rna<Vec<_>>>()?;
    Ok(Some(Self { rows, pivot, uv_flags, auto_merge, align_face, shrink }))
}

fn positions(&self, mode: Mode, alignment: Option<(DVec3, Option<DVec3>)>, face: Option<&FaceSnap>) -> Rna<MeshPositionRows> {
    let deformed = if let Some(face) = face.filter(|snap| snap.tracks_edit_positions()) {
        let mut snap = face.clone();
        // These coordinates must precede both individual snapping and the mirror write-back.
        for (row, (_, positions)) in self.rows.iter().zip(self.positions_inner(mode, alignment, None, true)?) {
            snap.update_edit_positions(row.mesh.object.old(), &row.mesh.coords, &positions);
        }
        Some(snap)
    } else { None };
    self.positions_inner(mode, alignment, deformed.as_ref().or(face), false)
}

fn positions_inner(&self, mode: Mode, alignment: Option<(DVec3, Option<DVec3>)>, face: Option<&FaceSnap>, before_mirror: bool) -> Rna<MeshPositionRows> {
    let pivot = self.pivot;
    let weight = |i: usize, selected: bool, weights: Option<&[f64]>| {
        weights.map_or(if selected { 1. } else { 0. }, |w| w[i])
    };
    let mode = if let Mode::ToSphere { factor, .. } = mode {
        let (mut sum, mut count) = (0., 0usize);
        for MeshEditRows { mesh, inverse, islands, weights, mirror, .. } in &self.rows {
            let local_pivot = inverse.transform_point3(pivot);
            for (i, p) in mesh.coords.chunks_exact(3).enumerate() {
                if mesh.is_hidden(i) || mirror.as_ref().is_some_and(|m| m.is_destination(i)) { continue; }
                let p = coords(p);
                let w = weight(i, mesh.is_selected(i), weights.as_deref());
                if w == 0. { continue; }
                let local_pivot = islands.as_ref().map_or(local_pivot, |pivots| inverse.transform_point3(pivots[i]));
                sum += p.distance(local_pivot) * w;
                count += w as usize;
            }
        }
        Mode::ToSphere { radius: if count == 0 { sum } else { sum / count as f64 }, factor }
    } else { mode };
    let mut all = Vec::with_capacity(self.rows.len());
    for MeshEditRows { mesh, inverse, basis, islands, weights, mirror, normals } in &self.rows {
        let (inverse, basis) = (*inverse, *basis);
        let local = matches!(mode, Mode::PushPull { .. } | Mode::ToSphere { .. });
        let transform = Transform {
            mode,
            pivot: if local { inverse.transform_point3(pivot) } else { pivot },
            basis: if local { linear(inverse) * basis } else { basis },
        };
        let affine = if let Mode::Affine(change) = mode { Some((change.linear(basis, 1.), change.offset(basis, 1.))) } else { None };
        let map = |i: usize, p: DVec3, selected: bool| -> Rna<Option<DVec3>> {
            let w = weight(i, selected, weights.as_deref());
            if w == 0. { return Ok(None); }
            if let (Some((distance, _)), Some(normals)) = (self.shrink, normals) {
                let saved = coords(&mesh.coords[i * 3..]);
                let out = saved + normals[i] * distance * w;
                return Ok((out != saved).then_some(out));
            }
            let mut tx = transform;
            if let Some(islands) = islands { tx.pivot = if local { inverse.transform_point3(islands[i]) } else { islands[i] }; }
            let original = if local { inverse.transform_point3(p) } else { p };
            if self.align_face && islands.is_none() { tx.pivot = original; }
            let mut next = if w == 1. && let Some((matrix, delta)) = affine {
                if matches!(mode, Mode::Affine(Change::Move(_))) { original + delta }
                else { tx.pivot + matrix * (original - tx.pivot) }
            } else { tx.map_point(original, w) };
            if let (Some((normal, source)), Some(normals)) = (alignment, normals) {
                let rotation = align_rotation(mesh.world.transform_vector3(normals[i]), normal);
                let offset = original - source.unwrap_or(pivot);
                next += (rotation * offset - offset) * w;
            }
            if let Some(face) = face {
                let current = if local { mesh.world.transform_point3(next) } else { next };
                let snapped = face.apply(p, current);
                if snapped != current {
                    next = if local { inverse.transform_point3(snapped) } else { snapped };
                }
            }
            Ok((next != original).then(|| if local { next } else { inverse.transform_point3(next) }))
        };
        let output = if let Mode::Affine(change @ Change::Move(_)) = mode
            && let Some(weights) = weights
            && mirror.is_none() && self.shrink.is_none() && alignment.is_none() && face.is_none()
        {
            let delta = inverse.transform_vector3(change.offset(basis, 1.));
            use rayon::prelude::*;
            let points = mesh.coords.as_chunks::<3>().0;
            let moved = |(i, (&p, &w)): (usize, (&[f32; 3], &f64))| {
                if w == 0. { return None; }
                match float3(DVec3::from_array(p.map(f64::from)) + delta * w) {
                    Ok(next) if next == p => None,
                    next => Some(next.map(|p| (i, p))),
                }
            };
            if delta == DVec3::ZERO {
                Vec::new()
            } else if points.len() >= 32_768 {
                points.par_iter().zip(weights.par_iter()).with_min_len(8_192).enumerate()
                    .filter_map(moved).collect::<Rna<Vec<_>>>()?
            } else {
                points.iter().zip(weights).enumerate().filter_map(moved).collect::<Rna<Vec<_>>>()?
            }
        } else if let Some(mirrors) = mirror {
            let column = mesh.coords.as_chunks::<3>().0;
            let mut transformed = column.to_vec();
            for (i, p) in transformed.iter_mut().enumerate() {
                if mesh.hidden[i] != 0 || mirrors.is_destination(i) { continue; }
                if let Some(next) = map(i, mesh.world.transform_point3(coords(p)), mesh.selected[i] != 0)? { *p = float3(next)?; }
            }
            column.iter().enumerate().filter_map(|(i, p)| {
                if mesh.hidden[i] != 0 { return None; }
                let next = if !before_mirror && (mesh.selected[i] != 0 || mirrors.is_destination(i) || transformed[i] != *p) {
                    mirrors.destination(i, p, &transformed)
                } else { transformed[i] };
                (next != *p).then_some((i, next))
            }).collect::<Vec<_>>()
        } else {
            vertex_updates(mesh, map)?
        };
        let mut output = output;
        if let Some(rows) = &mesh.rows && !before_mirror {
            for (i, _) in &mut output {
                *i = rows[*i];
            }
        }
        all.push((mesh.object.old(), output));
    }
    Ok(all)
}

fn write_uniform(&self, e: &mut NativeEngine, change: Change) -> Rna<&'static str> {
    if self.rows.iter().all(|row| row.mesh.rows.is_some()) {
        // Sparse edit meshes here have no correction, automerge, mirror or shape keys.
        for row in &self.rows {
            let mesh = &row.mesh;
            let local = if matches!(change, Change::Move(_)) {
                DMat4::from_translation(row.inverse.transform_vector3(change.offset(row.basis, 1.)))
            } else {
                let transform = change.linear(row.basis, 1.);
                if transform == DMat3::IDENTITY { continue; }
                let offset = self.pivot - transform * self.pivot;
                row.inverse * DMat4::from_cols(
                    transform.x_axis.extend(0.), transform.y_axis.extend(0.), transform.z_axis.extend(0.), offset.extend(1.),
                ) * mesh.world
            };
            e.write_edit_affine_positions(mesh.handle, mesh.rows.as_ref().unwrap(), mesh.coords.as_chunks::<3>().0, local)?;
        }
        return FINISHED;
    }
    let positions = self.positions(Mode::Affine(change), None, None)?;
    self.write(e, &positions)
}

fn write(&self, e: &mut NativeEngine, updates: &MeshPositionRows) -> Rna<&'static str> {
    for (data, (_, output)) in self.rows.iter().zip(updates) {
        let mesh = &data.mesh;
        let column = mesh.coords.as_chunks::<3>().0;
        if self.uv_flags & (1 << 4) != 0 {
            e.correct_transform_uvs(mesh.handle, column, output, self.uv_flags & (1 << 5) != 0)?;
        }
        e.write_edit_transform_positions(mesh.object, mesh.handle, column, output)?;
        if let Some((threshold, split)) = self.auto_merge {
            let mirrored = data.mirror.as_ref().map(|mirror| {
                (0..column.len()).filter(|&i| mirror.is_destination(i)).collect::<Vec<_>>()
            });
            e.transform_mesh_automerge(mesh.object, threshold, split, mirrored.as_deref().unwrap_or(&[]))?;
        }
    }
    FINISHED
}
}

fn vertex_updates(
    m: &EditWork,
    mut effect: impl FnMut(usize, DVec3, bool) -> Rna<Option<DVec3>>,
) -> Rna<Vec<(usize, [f32; 3])>> {
    let original = m.coords.as_chunks::<3>().0;
    let mut updates = Vec::new();
    for (i, xyz) in original.iter().enumerate() {
        if m.is_hidden(i) { continue; }
        if let Some(out) = effect(i, m.world.transform_point3(coords(xyz)), m.is_selected(i))? {
            let out = float3(out)?;
            if out != *xyz { updates.push((i, out)); }
        }
    }
    Ok(updates)
}

fn apply_vertices(e: &mut NativeEngine, m: EditWork, effect: impl FnMut(usize, DVec3, bool) -> Rna<Option<DVec3>>) -> Rna<()> {
    let updates = vertex_updates(&m, effect)?;
    e.write_edit_transform_positions(m.object, m.handle, m.coords.as_chunks::<3>().0, &updates)
}

fn weight(
    e: &mut NativeEngine,
    k: &Kw,
    t: &Targets,
    name: &str,
    domain: Domain,
    column: &str,
) -> Rna<&'static str> {
    // The UV editor converts UVs for a vertex crease, which carry none.
    if domain == Domain::Point && t.area_space(e).is_some_and(|(space, _)| space == 6) {
        return idle(e, t, k.clone());
    }
    let amount = scalar(k, "value", 0.)?.min(1.);
    let amount = snapping::increment(e, t, k, Motion::Other, amount, 0.1)? as f32;
    let mut changed = false;
    for o in edit_objects(e, t)? {
        let Some(mesh) = e.ptr(o, "data")? else {
            continue;
        };
        let selected = e.foreach_get_ints(mesh, column, "select", 1)?;
        if !selected.iter().any(|&s| s != 0) {
            continue;
        }
        let hidden = e.foreach_get_ints(mesh, column, "hide", 1)?;
        let mut values = if e.mesh_attributes(mesh)?.iter().any(|a| a.name == name) {
            e.foreach_get_floats(mesh, "attributes", name, 1)?
        } else {
            vec![0.; selected.len()]
        };
        let mut any = false;
        for ((value, s), h) in values.iter_mut().zip(selected).zip(hidden) {
            if s != 0 && h == 0 {
                *value = (*value + amount).clamp(0., 1.);
                any = true;
            }
        }
        if any {
            e.mesh_attribute_set(mesh, name, domain, Ty::Float, Values::Floats(&values))?;
            changed = true;
        }
    }
    if changed { FINISHED } else { CANCELLED }
}

fn rotate_normals(e: &mut NativeEngine, t: &Targets, options: &Options<'_>) -> Rna<&'static str> {
    let work = prepare_edit(e, t, None)?;
    let mode = e.mesh_select_mode()?;
    for m in &work {
        let frame = orientation(e, t, m.object, options, true)?;
        let rotation =
            linear(inverse(m.world)?) * options.change.linear(frame, 1.) * linear(m.world);
        let mesh = e.mesh_read(m.handle)?;
        let state = e.mesh_edit_selection(m.object)?;
        let mut normals = ba_core::dom::api_mesh_normals(&mesh, "CORNER")?;
        for (face, offsets) in mesh.face_offsets.windows(2).enumerate() {
            let range = offsets[0] as usize..offsets[1] as usize;
            for l in range {
                if selected_normal_corner(&mesh, &state, mode, face, l) {
                    let n = &mut normals[l];
                    *n = float3(
                        (rotation * DVec3::from_array(n.map(f64::from))).normalize_or_zero(),
                    )?;
                }
            }
        }
        write_normals(e, m.object, &mesh, &normals)?;
    }
    if work.is_empty() { CANCELLED } else { FINISHED }
}

pub(super) fn selected_normal_corner(
    mesh: &ba_blend::mesh::Mesh,
    state: &ba_core::bmesh::EditSelection,
    mode: u8,
    face: usize,
    corner: usize,
) -> bool {
    if state.hidden[2][face] != 0 {
        return false;
    }
    let prev = if corner == mesh.face_offsets[face] as usize {
        mesh.face_offsets[face + 1] as usize - 1
    } else {
        corner - 1
    };
    let vertex = mesh.corner_verts[corner] as usize;
    (mode & 4 != 0 && state.flags[2][face] != 0)
        || (mode & 2 != 0 && [corner, prev].into_iter().any(|c| {
            let edge = mesh.corner_edges[c] as usize;
            state.flags[1][edge] != 0 && state.hidden[1][edge] == 0
        }))
        || (mode & 1 != 0 && state.flags[0][vertex] != 0 && state.hidden[0][vertex] == 0)
}

pub(super) fn write_normals(
    e: &mut NativeEngine,
    object: Handle,
    source: &ba_blend::mesh::Mesh,
    normals: &[[f32; 3]],
) -> Rna<()> {
    use ba_core::bmesh::attrs::{AttrElem, CornerDomainAttr};
    let (pairs, _) = source
        .encode_corner_normals(normals, false)
        .map_err(|err| ShimError::value(err.to_string()))?;
    let mut mesh = e.bmesh_read(object)?;
    let state = e.mesh_edit_selection(object)?;
    mesh.attrs.point_attrs.retain(|a| a.name != "custom_normal");
    mesh.attrs.face_attrs.retain(|a| a.name != "custom_normal");
    mesh.attrs
        .corner_attrs
        .retain(|a| a.name != "custom_normal");
    let mut pairs = pairs.into_iter();
    let values = mesh
        .faces
        .iter()
        .map(|face| {
            pairs
                .by_ref()
                .take(face.corners.len())
                .map(|v| AttrElem::Int2(v.map(i32::from)))
                .collect()
        })
        .collect();
    mesh.attrs.corner_attrs.push(CornerDomainAttr {
        name: "custom_normal".into(),
        data_type: 2,
        default: AttrElem::Int2([0; 2]),
        values,
    });
    e.mesh_write_edit_geometry(object, mesh, &state, false)
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::Kind as Id;

    #[test]
    fn parity_transform_vert_slide_uses_the_explicit_direction() -> Rna<()> {
        let mut e=NativeEngine::new()?;
        e.mesh_upload("Patch",&[0.,0.,0., 1.,0.,0., 0.,1.,0.],&[0,1,2],&[3],false)?;
        let object=e.find(Id::Object,"Patch")?;
        let mesh=e.ptr(object,"data")?.unwrap();
        e.set_i32(object,"mode",1)?;
        e.foreach_set_ints(mesh,"vertices","select",&[1,0,0])?;
        let target=Targets{override_active:Some(object),..Targets::default()};
        let args=json!({"value":0.25,"direction":[1,0,0],"correct_uv":false});
        assert_eq!(explicit::vert_slide(&mut e,args.as_object().unwrap(),&target)?,"FINISHED");
        assert_eq!(e.foreach_get_floats(mesh,"vertices","co",3)?,[0.25,0.,0.,1.,0.,0.,0.,1.,0.]);
        Ok(())
    }

    #[test]
    fn parity_transform_object_scale_and_mirror_preserve_channels() -> Rna<()> {
        let mut e = NativeEngine::new()?;
        let h = e.create_object("Actor", None)?;
        e.select(&[h], Some(h))?;
        e.set_vec(h, "location", &[1., 2., 3.])?;
        let target = Targets::default();
        let apply = |e: &mut NativeEngine, kind, k: Value| {
            transform(e, k.as_object().unwrap(), &target, kind)
        };
        apply(
            &mut e,
            Kind::Rotate,
            json!({"value":std::f64::consts::FRAC_PI_4}),
        )?;
        apply(
            &mut e,
            Kind::Resize,
            json!({"value":[2.,3.,4.],"constraint_axis":[false,true,false]}),
        )?;
        let scale = e.value(h)?.floats::<3>("size");
        for (actual, expected) in scale.into_iter().zip([2.54951, 2.54951, 4.]) {
            assert!((actual - expected).abs() <= 1e-5);
        }
        apply(
            &mut e,
            Kind::Mirror,
            json!({"orient_type":"LOCAL","constraint_axis":[true,false,false]}),
        )?;
        assert!(e.value(h)?.floats::<3>("size")[0] < 0.);
        assert_eq!(e.value(h)?.floats::<3>("loc"), [1., 2., 3.]);
        Ok(())
    }

    #[test]
    fn parity_transform_edit_proportional_and_edge_weights() -> Rna<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload(
            "Patch",
            &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
            &[0, 1, 2],
            &[3],
            false,
        )?;
        let object = e.find(Id::Object, "Patch")?;
        let mesh = e.ptr(object, "data")?.unwrap();
        e.set_i32(object, "mode", 1)?;
        e.set_vec(object, "scale", &[2., 1., 1.])?;
        e.foreach_set_ints(mesh, "vertices", "select", &[1, 0, 0])?;
        let target = Targets {
            override_active: Some(object),
            ..Targets::default()
        };
        let k = json!({"value":[0,0,1],"use_proportional_edit":true,"proportional_size":3});
        assert_eq!(
            transform(&mut e, k.as_object().unwrap(), &target, Kind::Translate)?,
            "FINISHED"
        );
        let pos = e.foreach_get_floats(mesh, "vertices", "co", 3)?;
        for (row, expected) in pos.chunks_exact(3).zip([1., 0.25925925, 0.7407407]) {
            assert!((row[2] - expected).abs() <= 1e-5);
        }
        e.foreach_set_ints(mesh, "edges", "select", &[1, 0, 1])?;
        let k = json!({"value":0.4});
        assert_eq!(
            weight(
                &mut e,
                k.as_object().unwrap(),
                &target,
                "crease_edge",
                Domain::Edge,
                "edges"
            )?,
            "FINISHED"
        );
        assert_eq!(
            e.foreach_get_floats(mesh, "attributes", "crease_edge", 1)?,
            [0.4, 0., 0.4]
        );
        Ok(())
    }
}
