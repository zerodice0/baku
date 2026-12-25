//! Non-modal transforms against the background context (no view region).

use super::mesh_edit::{edit_objects, edit_poll, object_world_dmat4};
use super::{Handle, NativeEngine, Op, Rna, ShimError, Targets, choice};
use ba_core::dom::{
    MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values,
};
use glam::{DMat3, DMat4, DQuat, DVec3, EulerRot};
use serde_json::{Map, Value, json};
use std::collections::HashSet;

mod curve_tilt;
mod edge_slide;
mod explicit;
mod orientations;
mod reshape;
use reshape::{ShapeChange, reshape};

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
                "snap", "release_confirm", "use_accurate"],
            poll: edit_poll,
            run: |e,k,t,_| reshape(e,k,t,ShapeChange::$kind),
        }
    };
}

pub(super) const OPS: &[Op] = &[
    affine!("translate", Translate; "snap_align", "snap_normal", "cursor_transform", "texture_space"),
    affine!("rotate", Rotate; "orient_axis", "center_override"),
    affine!("resize", Resize; "mouse_dir_constraint", "center_override", "texture_space"),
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
            "gpencil_strokes", "center_override", "release_confirm", "use_accurate"],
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
        poll: edit_poll, run: |e,k,t,_| explicit::random(e,k,t) },
    Op { id: "transform.shear", keys: &["angle","orient_axis","orient_axis_ortho","orient_type","orient_matrix",
        "orient_matrix_type","mirror","use_proportional_edit","proportional_edit_falloff","proportional_size",
        "use_proportional_connected","use_proportional_projected","snap","gpencil_strokes","release_confirm","use_accurate"],
        poll: edit_poll, run: |e,k,t,_| explicit::shear(e,k,t) },
    Op { id: "transform.edge_slide", keys: &["value","single_side","use_even","flipped","use_clamp","mirror",
        "snap","snap_elements","use_snap_project","snap_target","use_snap_self","use_snap_edit","use_snap_nonedit",
        "use_snap_selectable","snap_point","correct_uv","release_confirm","use_accurate"],
        poll: edit_poll, run: |e,k,t,_| edge_slide::slide(e,k,t) },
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
        poll: curve_tilt::poll, run: |e,k,t,_| curve_tilt::run(e,k,t) },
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
        poll: edit_poll,
        run: |e, k, t, _| warp(e, k, t),
    },
];

fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "OBJECT" | "EDIT" | "POSE") && (mode != "EDIT" || t.active(e).is_some())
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
enum Change {
    Move(DVec3),
    Rotate(DVec3, f64),
    Scale(DVec3, bool),
}

impl Change {
    fn linear(self, orientation: DMat3, weight: f64) -> DMat3 {
        match self {
            Self::Move(_) => DMat3::IDENTITY,
            Self::Rotate(axis, angle) => {
                DMat3::from_axis_angle((orientation * axis).normalize(), angle * weight)
            }
            Self::Scale(value, _) => {
                orientation
                    * DMat3::from_diagonal(DVec3::ONE.lerp(value, weight))
                    * orientation.inverse()
            }
        }
    }

    fn offset(self, orientation: DMat3, weight: f64) -> DVec3 {
        match self {
            Self::Move(value) => orientation * value * weight,
            _ => DVec3::ZERO,
        }
    }
}

struct Options<'a> {
    change: Change,
    orientation: &'a str,
    explicit_frame: Option<DMat3>,
    center: Option<DVec3>,
    proportional: Option<(f64, &'a str)>,
}

impl<'a> Options<'a> {
    fn parse(kind: Kind, k: &'a Kw) -> Rna<Self> {
        for key in [
            "mirror",
            "snap",
            "gpencil_strokes",
            "texture_space",
            "cursor_transform",
            "snap_align",
            "remove_on_cancel",
        ] {
            unsupported(k, key, json!(false))?;
        }
        if let Some(value) = k.get("mouse_dir_constraint")
            && numbers::<3>(value, "mouse_dir_constraint")? != [0.; 3]
        {
            return Err(ShimError::unsupported(format!(
                "'mouse_dir_constraint={value}' needs a view region"
            )));
        }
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
                Change::Scale(array(k, "value", [0.; 3])?.into(), false)
            }
            Kind::Mirror => {
                Change::Scale(axes.map(|flip| if flip { -1. } else { 1. }).into(), true)
            }
        };
        let orientation = k.get("orient_type").map_or(Ok("GLOBAL"), |v| {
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
                if k.get("orient_matrix_type")
                    .and_then(Value::as_str)
                    .unwrap_or("GLOBAL")
                    == orientation
                {
                    explicit_frame = Some(a);
                }
            }
        }
        let center = k
            .get("center_override")
            .map(|v| numbers(v, "center_override").map(DVec3::from_array))
            .transpose()?;
        let proportional = if flag(k, "use_proportional_edit")? {
            unsupported(k, "use_proportional_connected", json!(false))?;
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
            if falloff == "RANDOM" {
                unsupported(k, "proportional_edit_falloff", json!("SMOOTH"))?;
            }
            Some((scalar(k, "proportional_size", 1.)?.max(1e-5), falloff))
        } else {
            None
        };
        Ok(Self {
            change,
            orientation,
            explicit_frame,
            center,
            proportional,
        })
    }
}

pub(super) fn translate_edit_delta(
    e: &NativeEngine, t: &Targets, o: Handle, k: &Kw,
) -> Rna<DVec3> {
    let keys = OPS.iter().find(|op| op.id == "transform.translate").unwrap().keys;
    if let Some((key, value)) = k.iter().find(|(key, _)| !keys.contains(&key.as_str())) {
        return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.{key}={value}' is not supported")));
    }
    unsupported(k, "use_proportional_edit", json!(false))?;
    let options = Options::parse(Kind::Translate, k)?;
    let basis = orientation(e, t, o, &options, true)?;
    Ok(inverse(object_world_dmat4(e, o)?)?.transform_vector3(options.change.offset(basis, 1.)))
}

fn transform(e: &mut NativeEngine, k: &Kw, t: &Targets, kind: Kind) -> Rna<&'static str> {
    let options = Options::parse(kind, k)?;
    let mode = t
        .active(e)
        .map(|h| e.value(h).map(|v| v.int("mode")))
        .transpose()?
        .unwrap_or(0);
    match mode {
        0 if kind != Kind::RotateNormal => objects(e, t, &options),
        1 if edit_poll(e, t, "EDIT") && kind == Kind::RotateNormal => {
            rotate_normals(e, t, &options)
        }
        1 if edit_poll(e, t, "EDIT") => edit(e, t, &options),
        _ => Err(ShimError::unsupported(format!(
            "transform object mode={mode} is not supported; use Object or Edit Mesh mode"
        ))),
    }
}

fn transform_mode(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let mode=k.get("mode").map_or(Ok("TRANSLATION"),|v|v.as_str().ok_or_else(||ShimError::value(format!("'mode={v}' expects a transform name"))))?;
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
    if let Some(v)=k.get("value") {
        let row=numbers::<4>(v,"value")?;
        if len==0 {
            options.remove("value");
        } else {
            options.insert("value".into(),if len==1{json!(row[0])}else{json!(row[..len])});
        }
    }
    transform(e,&options,t,kind)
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
    match options.orientation {
        "GLOBAL" | "VIEW" => Ok(DMat3::IDENTITY),
        "LOCAL" => object_frame(e, o),
        "PARENT" => e
            .ptr(o, "parent")?
            .map_or(Ok(DMat3::IDENTITY), |p| object_frame(e, p)),
        "NORMAL" if !in_edit => object_frame(e, t.active(e).unwrap_or(o)),
        "CURSOR" => {
            let v = e.get_json(e.active_scene()?, "cursor.matrix")?;
            Ok(linear(DMat4::from_cols_array(&numbers::<16>(
                &v,
                "cursor.matrix",
            )?)))
        }
        name => e.transform_orientation_matrix(e.active_scene()?,name)?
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

struct Object {
    handle: Handle,
    world: DMat4,
    parent_inverse: DMat4,
    scale: DVec3,
    location: DVec3,
    rotation: Rotation,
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
    fn read(e: &NativeEngine, h: Handle) -> Rna<Self> {
        let v = e.value(h)?;
        let mode = v.int("rotmode");
        let previous = DVec3::from_array(v.floats::<3>("rot").map(f64::from));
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
        match self.mode {
            0 => {
                let q = if q.dot(self.q) < 0. { -q } else { q };
                e.set_vec(
                    h,
                    "rotation_quaternion",
                    &[q.w as f32, q.x as f32, q.y as f32, q.z as f32],
                )
            }
            -1 => {
                let (axis, angle) = q.to_axis_angle();
                e.set_vec(
                    h,
                    "rotation_axis_angle",
                    &[angle as f32, axis.x as f32, axis.y as f32, axis.z as f32],
                )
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

fn objects(e: &mut NativeEngine, t: &Targets, options: &Options<'_>) -> Rna<&'static str> {
    let selected_order = t.selected(e)?;
    let selected: HashSet<_> = selected_order.iter().copied().collect();
    let all = if options.proportional.is_some() {
        super::scene_objects(e)?
    } else {
        selected_order
    };
    if selected.is_empty() {
        return CANCELLED;
    }
    let mut work = Vec::new();
    let mut bounds = Bounds::default();
    for h in all {
        let chosen = selected.contains(&h);
        let v = e.value(h)?;
        let mut parent = e.ptr(h, "parent")?;
        let mut seen = HashSet::new();
        let mut inherited = false;
        while let Some(p) = parent.filter(|&p| seen.insert(p)) {
            if selected.contains(&p) {
                inherited = true;
                break;
            }
            parent = e.ptr(p, "parent")?;
        }
        if inherited {
            continue;
        }
        if !chosen && v.int("visibility_flag") & 2 != 0 {
            continue;
        }
        let world = object_world_dmat4(e, h)?;
        if chosen {
            bounds.add(world.w_axis.truncate());
        }
        let parent_inverse = if let Some(parent) = e.ptr(h, "parent")? {
            if v.int("partype") & 15 != 0 {
                return Err(ShimError::unsupported(
                    "transform on a bone- or vertex-parented object",
                ));
            }
            inverse(
                object_world_dmat4(e, parent)?
                    * DMat4::from_cols_array_2d(
                        &ba_blend::scene::read_parent_inverse(v).map(|r| r.map(f64::from)),
                    ),
            )?
        } else {
            DMat4::IDENTITY
        };
        work.push(Object {
            handle: h,
            world,
            parent_inverse,
            selected: chosen,
            location: DVec3::from_array(v.floats::<3>("loc").map(f64::from)),
            scale: DVec3::from_array(
                v.floats::<3>(if v.field("scale").is_some() {
                    "scale"
                } else {
                    "size"
                })
                .map(f64::from),
            ),
            rotation: Rotation::read(e, h)?,
            locks: v.int("protectflag"),
        });
    }
    let Some(pivot) = options.center.or(bounds.center()) else {
        return CANCELLED;
    };
    let sources: Vec<_> = if options.proportional.is_some() {
        work.iter()
            .filter(|obj| obj.selected)
            .map(|obj| obj.world.w_axis.truncate())
            .collect()
    } else {
        Vec::new()
    };
    // Compute from the original transforms, not from already moved active/parent objects.
    let frames: Vec<_> = work
        .iter()
        .map(|obj| orientation(e, t, obj.handle, options, false))
        .collect::<Rna<_>>()?;
    let center_frame =
        if options.orientation == "LOCAL" && matches!(options.change, Change::Scale(..)) {
            t.active(e)
                .map(|a| orientation(e, t, a, options, false))
                .transpose()?
        } else {
            None
        };
    for (obj, frame) in work.into_iter().zip(frames) {
        let world_pos = obj.world.w_axis.truncate();
        let w = influence(world_pos, obj.selected, &sources, options.proportional);
        if w == 0. {
            continue;
        }
        let position_matrix = options.change.linear(center_frame.unwrap_or(frame), w);
        let new_pos =
            pivot + position_matrix * (world_pos - pivot) + options.change.offset(frame, w);
        let mut loc = obj.location + obj.parent_inverse.transform_vector3(new_pos - world_pos);
        for i in 0..3 {
            if obj.locks & (1 << i) != 0 {
                loc[i] = obj.location[i];
            }
        }
        if loc != obj.location {
            e.set_vec(obj.handle, "location", &float3(loc)?)?;
        }
        match options.change {
            Change::Move(_) => (),
            Change::Rotate(_, angle) if angle != 0. => {
                let parent_rotation = proper(frame_mat(linear(obj.parent_inverse))?);
                let rotation =
                    parent_rotation * options.change.linear(frame, w) * parent_rotation.transpose();
                if obj.rotation.mode <= 0 && obj.locks & 0x638 != 0 {
                    return Err(ShimError::unsupported(
                        "rotation locks on quaternion or axis-angle objects",
                    ));
                }
                obj.rotation.write(
                    e,
                    obj.handle,
                    DQuat::from_mat3(&rotation) * obj.rotation.q,
                    obj.locks,
                )?;
            }
            Change::Scale(factors, mirrored) if factors != DVec3::ONE => {
                let orient = options.change.linear(frame, w);
                let parent = linear(obj.parent_inverse);
                let basis = DMat3::from_quat(obj.rotation.q);
                let to_world = parent.inverse() * basis;
                let mut scaled = basis.transpose() * parent * orient * to_world;
                let mut scale = obj.scale;
                if mirrored {
                    for i in 0..3 {
                        if factors[i] < 0. {
                            *scaled.col_mut(i) *= -1.;
                        }
                    }
                    if obj.rotation.mode <= 0 && obj.locks & 0x638 != 0 {
                        return Err(ShimError::unsupported(
                            "rotation locks on quaternion or axis-angle objects",
                        ));
                    }
                    obj.rotation.write(
                        e,
                        obj.handle,
                        obj.rotation.q * DQuat::from_mat3(&proper(frame_mat(scaled)?)),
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
}

fn prepare_edit(e: &NativeEngine, t: &Targets) -> Rna<Vec<EditWork>> {
    let mut work = Vec::new();
    for object in edit_objects(e, t)? {
        let Some(handle) = e.ptr(object, "data")? else {
            continue;
        };
        let selected = e.foreach_get_ints(handle, "vertices", "select", 1)?;
        if !selected.iter().any(|&x| x != 0) {
            continue;
        }
        work.push(EditWork {
            object,
            handle,
            selected,
            world: object_world_dmat4(e, object)?,
            coords: e.foreach_get_floats(handle, "vertices", "co", 3)?,
            hidden: e.foreach_get_ints(handle, "vertices", "hide", 1)?,
        });
    }
    Ok(work)
}

fn coords(row: &[f32]) -> DVec3 {
    DVec3::new(row[0] as f64, row[1] as f64, row[2] as f64)
}

fn edit(e: &mut NativeEngine, t: &Targets, options: &Options<'_>) -> Rna<&'static str> {
    let mut work = prepare_edit(e, t)?;
    let mut bounds = Bounds::default();
    let mut sources = Vec::new();
    for mesh in &mut work {
        if let Some(key) = e.ptr(mesh.handle, "key")? {
            let keys = e.value(key)?;
            if e.value(mesh.object)?.int("shapenr") > 1 || keys.int("type") != 1 {
                return Err(ShimError::unsupported(
                    "transform of a non-basis or absolute shape key",
                ));
            }
        }
        for (i, p) in mesh.coords.chunks_exact(3).enumerate() {
            if mesh.selected[i] != 0 && mesh.hidden[i] == 0 {
                let pos = mesh.world.transform_point3(coords(p));
                bounds.add(pos);
                if options.proportional.is_some() {
                    sources.push(pos);
                }
            }
        }
    }
    let Some(center) = bounds.center() else {
        return CANCELLED;
    };
    let pivot = options.center.unwrap_or(center);
    for mesh in work {
        let frame = orientation(e, t, mesh.object, options, true)?;
        let inverse = inverse(mesh.world)?;
        let unweighted = options.change.linear(frame, 1.);
        let translation = options.change.offset(frame, 1.);
        apply_vertices(e, mesh, |_, p, selected| {
            let w = influence(p, selected, &sources, options.proportional);
            if w == 0. {
                return Ok(None);
            }
            let matrix = if w == 1. {
                unweighted
            } else {
                options.change.linear(frame, w)
            };
            Ok(Some(inverse.transform_point3(
                pivot + matrix * (p - pivot) + translation * w,
            )))
        })?;
    }
    FINISHED
}

fn apply_vertices(
    e: &mut NativeEngine,
    mut m: EditWork,
    mut effect: impl FnMut(usize, DVec3, bool) -> Rna<Option<DVec3>>,
) -> Rna<()> {
    if e.ptr(m.handle, "key")?.is_some() {
        let mut mesh = e.bmesh_read(m.object)?;
        for (i, p) in mesh.positions.iter_mut().enumerate() {
            if m.hidden[i] != 0 {
                continue;
            }
            if let Some(out) = effect(i, m.world.transform_point3(p.as_dvec3()), m.selected[i] != 0)? {
                let out = glam::Vec3::from_array(float3(out)?);
                *p = out;
            }
        }
        e.bmesh_write(m.object, &mesh)
    } else {
        for (i, xyz) in m.coords.chunks_exact_mut(3).enumerate() {
            if m.hidden[i] != 0 {
                continue;
            }
            if let Some(out) = effect(i, m.world.transform_point3(coords(xyz)), m.selected[i] != 0)? {
                xyz.copy_from_slice(&float3(out)?);
            }
        }
        e.foreach_set_floats(m.handle, "vertices", "co", &m.coords)
    }
}

fn weight(
    e: &mut NativeEngine,
    k: &Kw,
    t: &Targets,
    name: &str,
    domain: Domain,
    column: &str,
) -> Rna<&'static str> {
    unsupported(k, "snap", json!(false))?;
    let amount = scalar(k, "value", 0.)?.clamp(-1., 1.) as f32;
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
    let work = prepare_edit(e, t)?;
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

fn warp(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let angle = scalar(k, "warp_angle", std::f64::consts::TAU)?;
    let offset = scalar(k, "offset_angle", 0.)?;
    let view = k
        .get("viewmat")
        .map(|v| matrix(v, "viewmat").map(|v| DMat4::from_cols_array_2d(&v)))
        .transpose()?
        .unwrap_or(DMat4::IDENTITY);
    let view = DMat4::from_rotation_z(offset) * view;
    let center = view.transform_point3(DVec3::from_array(array(k, "center", [0.; 3])?));
    let work = prepare_edit(e, t)?;
    let mut bounds = Bounds::default();
    for m in &work {
        let projection = view * m.world;
        for (i, p) in m.coords.chunks_exact(3).enumerate() {
            if m.selected[i] != 0 && m.hidden[i] == 0 {
                bounds.add(projection.transform_point3(coords(p)));
            }
        }
    }
    let Some((min, max)) = bounds.0 else {
        return CANCELLED;
    };
    let (lo, hi) = if k.contains_key("min") || k.contains_key("max") {
        (
            scalar(k, "min", -1.)? + center.x,
            scalar(k, "max", 1.)? + center.x,
        )
    } else {
        (min.x, max.x)
    };
    if hi < lo {
        return Err(ShimError::value(format!("min={lo} exceeds max={hi}")));
    }
    let unproject = inverse(view)?;
    for m in work {
        let to_local = inverse(m.world)? * unproject;
        apply_vertices(e, m, |_, p, selected| {
            if !selected {
                return Ok(None);
            }
            let p = view.transform_point3(p);
            let x = p.x.clamp(lo, hi);
            let theta = if hi == lo {
                0.
            } else {
                ((lo + hi) * 0.5 - x) / (hi - lo) * angle
            };
            let p = DMat3::from_rotation_z(theta) * DVec3::new(p.x - x, p.y - center.y, 0.)
                + DVec3::new(center.x, center.y, p.z);
            Ok(Some(to_local.transform_point3(p)))
        })?;
    }
    FINISHED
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
