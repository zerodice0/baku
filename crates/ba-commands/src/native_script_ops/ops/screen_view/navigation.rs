use super::*;
use ba_core::dom::Kind;
use super::super::{data_blocks::{operator_bool, operator_int}, viewport::{self, Viewport}};
use glam::{Mat3, Mat4, Quat, Vec3};
use std::f32::consts::{PI, TAU};

const ROTATION: i64 = 1;
const LOCATION: i64 = 8;
const ZOOM: i64 = 16;
const FLIP_X: i64 = 1 << 8;
const CAMERA_LOCK: i64 = 1 << 5;
const KEYPAD_ANGLE: f32 = PI / 12.;

pub(super) fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).filter(|(ty, _)| *ty == 1).map(|(_, handle)| handle)
}

fn handles(e: &NativeEngine, t: &Targets) -> Option<(Handle, Handle)> {
    let s = space(e, t)?;
    let r = match t.region {
        Some(r) => r,
        None => e.editor_animation_window(t.area?).ok()??,
    };
    let rv = e.ptr(r, "regiondata").ok()??;
    (e.value(r).ok()?.int("regiontype") == 0 && e.value(rv).ok()?.ty() == "RegionView3D").then_some((s, rv))
}

pub(super) fn space_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { space(e, t).is_some() }
pub(super) fn view_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { handles(e, t).is_some() }
pub(super) fn lock(rv: ba_blend::Value<'_>) -> i64 { rv.int("viewlock") | rv.int("runtime_viewlock") }
fn unlocked(e: &NativeEngine, t: &Targets, flags: i64) -> bool {
    handles(e, t).and_then(|(_, rv)| e.value(rv).ok()).is_some_and(|rv| lock(rv) & flags == 0)
}
pub(super) fn location_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { unlocked(e, t, LOCATION) }
pub(super) fn zoom_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { unlocked(e, t, ZOOM) }
pub(super) fn dolly_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { unlocked(e, t, ZOOM | ROTATION) }
pub(super) fn camera_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    handles(e, t).and_then(|(_, rv)| e.value(rv).ok()).is_some_and(|rv| rv.int("persp") == 2)
}
fn offset_locked(s: ba_blend::Value<'_>, rv: ba_blend::Value<'_>) -> bool {
    rv.int("persp") != 2 && (s.ptr("ob_center") != 0 || s.int("ob_center_cursor") != 0)
}
pub(super) fn offset_lock_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    handles(e, t).and_then(|(s, v)| Some((e.value(s).ok()?, e.value(v).ok()?))).is_some_and(|(s, v)| offset_locked(s, v))
}
pub(super) fn require(e: &NativeEngine, t: &Targets) -> Rna<(Handle, Handle)> {
    handles(e, t).ok_or_else(|| ShimError::missing("3D view window region"))
}

pub(super) fn quat(values: [f32; 4]) -> Quat {
    let [w, x, y, z] = values;
    let q = Quat::from_xyzw(x, y, z, w);
    if q.length_squared() == 0. { Quat::IDENTITY } else { q.normalize() }
}
pub(super) fn components(q: Quat) -> [f32; 4] { [q.w, q.x, q.y, q.z] }
fn axis_quat(view: i64, roll: i64) -> Quat {
    let k = std::f32::consts::FRAC_1_SQRT_2;
    let rows = [[k,-k,0.,0.],[0.,0.,-k,-k],[0.5,-0.5,0.5,0.5],[0.5,-0.5,-0.5,-0.5],
        [1.,0.,0.,0.],[0.,-1.,0.,0.]];
    Quat::from_rotation_z(roll as f32 * PI * 0.5) * quat(rows[(view - 1) as usize])
}
fn nearest_axis(q: Quat, align: Quat) -> (i64, i64) {
    let mut best = (0., 1, 0);
    for view in 1..=6 {
        for roll in 0..4 {
            let dot = q.dot(axis_quat(view, roll) * align).abs();
            if dot > best.0 { best = (dot, view, roll); }
        }
    }
    (best.1, best.2)
}
fn radians(k: &Map<String, Value>, key: &str, default: f32) -> Rna<f32> {
    number(k, key, f64::from(default), f32::MIN.into(), f32::MAX.into())
}
fn wrap(angle: f32) -> f32 { (angle + PI).rem_euclid(TAU) - PI }

fn refresh(e: &mut NativeEngine, t: &Targets, rv: Handle) -> Rna<()> {
    e.screen_clear_view_matrices(rv)?;
    let Ok(v) = Viewport::from_authored_context(e, t) else { return Ok(()); };
    let flags = e.value(rv)?.int("rflag");
    let rows = [v.view, v.inverse_view, v.window, v.perspective, v.inverse_perspective].map(|m| m.to_cols_array());
    e.screen_fields(&[(rv, &[
        Field::Floats("viewmat", &rows[0]), Field::Floats("viewinv", &rows[1]), Field::Floats("winmat", &rows[2]),
        Field::Floats("persmat", &rows[3]), Field::Floats("persinv", &rows[4]),
        Field::Int("is_persp", i64::from(v.is_perspective)), Field::Int("rflag", flags),
    ])])
}

/// `RegionView3D.update`: recompute the saved view matrices from the view settings.
pub(in crate::native_script_ops) fn update_region_view(e: &mut NativeEngine, rv: Handle) -> Rna<()> {
    for screen in e.items(Kind::Screen).into_iter().filter(|screen| screen.owner() == rv.owner()) {
        for area in e.collection_items(screen, "areas")? {
            for region in e.collection_items(area, "regions")? {
                if e.value(region)?.ptr("regiondata") == rv.old() {
                    let t = Targets { area: Some(area), region: Some(region), ..Default::default() };
                    return refresh(e, &t, rv);
                }
            }
        }
    }
    Err(ShimError::value("RegionView3D is not on a screen"))
}

pub(super) fn view_edit(e: &mut NativeEngine, t: &Targets, rv: Handle, fields: &[Field<'_>]) -> Rna<&'static str> {
    e.screen_fields(&[(rv, fields)])?;
    refresh(e, t, rv)?;
    Ok(FINISHED)
}

pub(super) fn axis(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    let value = e.value(rv)?;
    let mut view = match choice(k, "type", "LEFT", &["LEFT", "RIGHT", "TOP", "BOTTOM", "FRONT", "BACK"])? {
        "LEFT" => 3, "RIGHT" => 4, "TOP" => 5, "BOTTOM" => 6, "FRONT" => 1, _ => 2,
    };
    let align = if operator_bool(k, "align_active", false)? {
        t.active(e).map(|h| e.object_world_matrix(h)).transpose()?.map(|mat| {
            let (_, q, _) = Mat4::from_cols_array(&mat).to_scale_rotation_translation();
            q.conjugate()
        })
    } else { None };
    let orientation = quat(value.floats("viewquat"));
    let mut axis_roll = 0;
    if operator_bool(k, "relative", false)? {
        let (axis, angle) = match view {
            3 => (Vec3::Y, -PI/2.), 4 => (Vec3::Y, PI/2.), 5 => (Vec3::X, -PI/2.),
            6 => (Vec3::X, PI/2.), 2 => (Vec3::X, PI), _ => (Vec3::X, 0.),
        };
        (view, axis_roll) = nearest_axis(Quat::from_axis_angle(axis, angle) * orientation, align.unwrap_or(Quat::IDENTITY));
        if view < 5 { axis_roll = 0; }
    }
    if lock(value) & ROTATION != 0 {
        return view_edit(e, t, rv, &[Field::Int("view", view), Field::Int("view_axis_roll", axis_roll)]);
    }
    let q = axis_quat(view, axis_roll) * align.unwrap_or(Quat::IDENTITY);
    let persp = if align.is_none() { 0 } else if value.int("persp") == 2 { value.int("lpersp") } else { 1 };
    let q = components(q);
    view_edit(e, t, rv, &[Field::Floats("viewquat", &q), Field::Int("persp", persp),
        Field::Int("view", if align.is_some() { 0 } else { view }), Field::Int("view_axis_roll", if align.is_some() { 0 } else { axis_roll })])
}

pub(super) fn orbit(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (s, rv) = require(e, t)?;
    let v = e.value(rv)?;
    let angle = radians(k, "angle", KEYPAD_ANGLE)?;
    let opposite = if angle.abs() == PI && (1..=6).contains(&v.int("view")) { ((v.int("view") - 1) ^ 1) + 1 } else { 0 };
    if (lock(v) & ROTATION != 0 && opposite == 0) || (v.int("persp") == 2 && e.value(s)?.int("flag2") & CAMERA_LOCK == 0) {
        return Ok(CANCELLED);
    }
    let q = quat(v.floats("viewquat"));
    let q = if opposite != 0 { axis_quat(opposite, v.int("view_axis_roll")) } else {
        match choice(k, "type", "ORBITLEFT", &["ORBITLEFT", "ORBITRIGHT", "ORBITUP", "ORBITDOWN"])? {
            "ORBITLEFT" => q * Quat::from_rotation_z(angle), "ORBITRIGHT" => q * Quat::from_rotation_z(-angle),
            "ORBITUP" => Quat::from_rotation_x(angle) * q, _ => Quat::from_rotation_x(-angle) * q,
        }
    };
    let q = components(q.normalize());
    view_edit(e, t, rv, &[Field::Floats("viewquat", &q), Field::Int("view", opposite)])
}

pub(super) fn pan_step(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let d = match choice(k, "type", "PANLEFT", &["PANLEFT", "PANRIGHT", "PANUP", "PANDOWN"])? {
        "PANLEFT" => Vec2::new(32., 0.), "PANRIGHT" => Vec2::new(-32., 0.),
        "PANUP" => Vec2::new(0., -25.), _ => Vec2::new(0., 25.),
    };
    apply_pan(e, t, d)
}
pub(super) fn pan(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(delta) = drag(t) else { return Ok("PASS_THROUGH"); };
    apply_pan(e, t, delta)
}
fn apply_pan(e: &mut NativeEngine, t: &Targets, delta: Vec2) -> Rna<&'static str> {
    let (s, r) = require(e, t)?;
    let (s, rv) = (e.value(s)?, e.value(r)?);
    let view = Viewport::from_context(e, t)?;
    if rv.int("persp") == 2 && s.int("flag2") & CAMERA_LOCK == 0 {
        let scale = zoom_factor(rv.float("camzoom")) * 2.;
        let mut delta = delta / (view.size * scale);
        if rv.int("rflag") & FLIP_X != 0 { delta.x = -delta.x; }
        let (sin, cos) = rv.float("camroll").sin_cos();
        delta = Vec2::new(cos * delta.x + sin * delta.y, cos * delta.y - sin * delta.x);
        let [x, y] = (Vec2::new(rv.float("camdx"), rv.float("camdy")) + delta).clamp(Vec2::splat(-1.), Vec2::ONE).to_array();
        return view_edit(e, t, r, &[Field::Float("camdx", x), Field::Float("camdy", y)]);
    }
    if offset_locked(s, rv) {
        let offset = (Vec2::from_array(rv.floats("ofs_lock")) + delta * 2. / view.size).to_array();
        return view_edit(e, t, r, &[Field::Floats("ofs_lock", &offset)]);
    }
    let old = Vec3::from_array(rv.floats("ofs"));
    let center = view.size * 0.5;
    let new = (old + (view.world_at(center + delta, -old) - view.world_at(center, -old))).to_array();
    view_edit(e, t, r, &[Field::Floats("ofs", &new)])
}
fn zoom_factor(zoom: f32) -> f32 { (std::f32::consts::SQRT_2 + zoom / 50.).powi(2) * 0.25 }
fn camera_zoom(factor: f32) -> f32 { ((2. * factor.sqrt() - std::f32::consts::SQRT_2) * 50.).clamp(-30., 600.) }

pub(super) fn zoom(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (space, rv) = require(e, t)?;
    let (space, value) = (e.value(space)?, e.value(rv)?);
    let factor = if let Some(d) = drag(t).filter(|_| t.invoked() && !k.contains_key("delta")) {
        let size = Viewport::from_context(e, t)?.size;
        let start = event_point(t, false).unwrap_or_default();
        let old = 5. + (size.x - start.x).abs();
        let next = 5. + (size.x - start.x - d.x).abs();
        2. * (next / old - 1.) + 1.
    } else if operator_int(k, "delta", 0)? < 0 { 1.2 } else { 1. / 1.2 };
    if value.int("persp") == 2 && (value.int("is_persp") == 0 || space.int("flag2") & CAMERA_LOCK == 0) {
        let zoom = camera_zoom(zoom_factor(value.float("camzoom")) / factor.max(f32::MIN_POSITIVE));
        return view_edit(e, t, rv, &[Field::Float("camzoom", zoom)]);
    }
    let old = value.float("dist");
    if (factor > 1. && old >= space.float("clip_end") * 10.) || (factor < 1. && old <= space.float("grid") * 0.001) {
        return Ok(FINISHED);
    }
    view_edit(e, t, rv, &[Field::Float("dist", old * factor.max(f32::MIN_POSITIVE))])
}

pub(super) fn zoom_border(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let (space,rv)=require(e,t)?;
    let view=Viewport::from_context(e,t)?;
    let polygon=|x,y|->Rna<Vec2>{Ok(Vec2::new(operator_int(k,x,0)? as f32,operator_int(k,y,0)? as f32))};
    let mut a=polygon("xmin","ymin")?;
    let mut b=polygon("xmax","ymax")?;
    if !k.contains_key("xmin") && t.invoked() {
        let (Some(first),Some(last))=(event_point(t,false),event_point(t,true)) else {return Ok("PASS_THROUGH");};
        a=first.min(last);
        b=first.max(last);
    }
    if b.cmple(a).any() {return Ok(CANCELLED);}
    let lo=a.clamp(Vec2::ZERO,view.size);
    let hi=b.clamp(Vec2::ZERO,view.size);
    if hi.cmple(lo).any() {return Ok(CANCELLED);}
    let (lo,hi)=(lo/view.size*2.-Vec2::ONE,hi/view.size*2.-Vec2::ONE);
    let objects=super::selection::objects(e,t,Some(&view),false)?;
    let depth=e.viewport_nearest_depth(&objects,view.perspective.to_cols_array(),[lo.x,hi.x,lo.y,hi.y],view.clip_planes)?;
    let value=e.value(rv)?;
    let sv=e.value(space)?;
    let mut ratio=(b-a)/view.size;
    ratio=Vec2::splat(ratio.max_element());
    let center=(a+b)*0.5;
    let corner=center-ratio*view.size*0.5;
    let old_offset=Vec3::from_array(value.floats("ofs"));
    let old_dist=value.float("dist");
    let (mut offset,mut dist)=if view.is_perspective {
        let Some(depth)=depth else {reports.push("Depth too large".into());return Ok(CANCELLED);};
        let center=view.unproject(center,depth);
        (-center,center.distance(view.unproject(corner,depth))*sv.float("lens")/36.)
    }else{
        let world=depth.map_or_else(||view.world_at(center,-old_offset),|z|view.unproject(center,z));
        (-world,old_dist*ratio.x)
    };
    if operator_bool(k,"zoom_out",false)? {
        if dist<=0. {return Ok(CANCELLED);}
        dist=old_dist*old_dist/dist;
        offset=old_offset*2.-offset;
    }
    let low=if view.is_perspective {sv.float("clip_start")*1.5}else{sv.float("grid")*0.001};
    dist=dist.clamp(low,low.max(sv.float("clip_end")*10.));
    let old_persp=value.int("persp");
    let camera_lock=old_persp==2&&sv.int("flag2")&CAMERA_LOCK!=0;
    let new_persp=if old_persp==2&&!camera_lock {1}else{old_persp};
    let mut rotation=value.floats("viewquat");
    if old_persp==2 {
        let (_,q,_)=view.inverse_view.to_scale_rotation_translation();
        rotation=components(q.conjugate());
        if camera_lock && let Some(camera)=view.camera {
            let mut world=Mat4::from_cols_array(&e.object_world_matrix(camera)?);
            let locks=e.value(camera)?.int("protectflag");
            let p=-offset+q*Vec3::Z*dist;
            let prior=world.w_axis;
            world.w_axis=Vec3::from_array(std::array::from_fn(|i|if locks&(1<<i)==0 {p[i]}else{prior[i]})).extend(1.);
            e.set_json(camera,"matrix_world",json!(world.to_cols_array()))?;
        }
    }
    view_edit(e,t,rv,&[Field::Floats("ofs",&offset.to_array()),Field::Float("dist",dist),
        Field::Int("persp",new_persp),Field::Floats("viewquat",&rotation)])
}

pub(super) fn dolly(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    let old = Vec3::from_array(e.value(rv)?.floats("ofs"));
    let q = quat(e.value(rv)?.floats("viewquat"));
    let step = if operator_int(k, "delta", 0)? < 0 { -0.8 } else { 0.8 };
    let new = (old + q.conjugate() * Vec3::Z * step).to_array();
    view_edit(e, t, rv, &[Field::Floats("ofs", &new)])
}

pub(super) fn roll<const ABS: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (s, rv) = require(e, t)?;
    let value = e.value(rv)?;
    let mut angle = if ABS { radians(k, "angle", 0.)? } else {
        match choice(k, "type", "ANGLE", &["ANGLE", "LEFT", "RIGHT"])? {
            "LEFT" => -KEYPAD_ANGLE, "RIGHT" => KEYPAD_ANGLE, _ => radians(k, "angle", 0.)?,
        }
    };
    if value.int("persp") == 2 && e.value(s)?.int("flag2") & CAMERA_LOCK == 0 {
        if value.int("rflag") & FLIP_X != 0 && !ABS { angle = -angle; }
        let new = if ABS { angle } else { value.float("camroll") - angle };
        return view_edit(e, t, rv, &[Field::Float("camroll", wrap(new))]);
    }
    let old = quat(value.floats("viewquat"));
    let new = if ABS {
        let z = old.conjugate() * Vec3::Z;
        let x = Vec3::Z.cross(z).try_normalize().unwrap_or(Vec3::X);
        let level = Quat::from_mat3(&Mat3::from_cols(x, z.cross(x), z)).conjugate();
        Quat::from_rotation_z(-angle) * level
    } else { Quat::from_rotation_z(-angle) * old };
    let (view, roll) = if !ABS && (1..=6).contains(&value.int("view")) && angle.abs() == PI * 0.5 {
        nearest_axis(new, Quat::IDENTITY)
    } else { (0, value.int("view_axis_roll")) };
    let q = components(if view != 0 { axis_quat(view, roll) } else { new.normalize() });
    view_edit(e, t, rv, &[Field::Floats("viewquat", &q), Field::Int("view", view), Field::Int("view_axis_roll", roll)])
}

pub(super) fn perspective(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    let v = e.value(rv)?;
    if lock(v) & (ROTATION | LOCATION | ZOOM) != 0 { return Ok(FINISHED); }
    let next = i64::from(v.int("persp") == 0);
    let flags = v.int("rflag") & !(1 << 7);
    view_edit(e, t, rv, &[Field::Int("persp", next), Field::Int("rflag", flags)])
}

pub(super) fn camera(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (s, rv) = require(e, t)?;
    let v = e.value(rv)?;
    if lock(v) & (ROTATION | LOCATION | ZOOM) != 0 { return Ok(FINISHED); }
    if v.int("persp") == 2 {
        let last = v.floats::<4>("lviewquat");
        let (p, dir, roll) = (v.int("lpersp"), v.int("lview"), v.int("lview_axis_roll"));
        return view_edit(e, t, rv, &[Field::Floats("viewquat", &last), Field::Int("persp", p), Field::Int("view", dir), Field::Int("view_axis_roll", roll)]);
    }
    let scene = t.scene(e)?;
    let locked = e.value(s)?.int("scenelock") != 0;
    let scene_cam = e.ptr(scene, "camera")?;
    let camera = if locked { None } else { e.ptr(s, "camera")? }.or(scene_cam)
        .or_else(|| t.active(e).filter(|&h| e.value(h).is_ok_and(|o| o.int("type") == 11)))
        .or_else(|| e.view_layer().ok().and_then(|l| e.collection_items(l, "objects").ok()).and_then(|objects| objects.into_iter().find(|&h| e.value(h).is_ok_and(|o| o.int("type") == 11))));
    let Some(camera) = camera else { return Ok(CANCELLED); };
    let q = v.floats::<4>("viewquat");
    let (persp, view, roll) = (v.int("persp"), v.int("view"), v.int("view_axis_roll"));
    let r = [Field::Floats("lviewquat", &q), Field::Int("lpersp", persp), Field::Int("lview", view), Field::Int("lview_axis_roll", roll), Field::Int("persp", 2)];
    e.screen_fields(&[(s, &[Field::Ptr("camera", Some(camera))]), (rv, &r)])?;
    if locked && scene_cam != Some(camera) { e.set_ptr(scene, "camera", Some(camera))?; }
    refresh(e, t, rv)?;
    Ok(FINISHED)
}

pub(super) fn flip(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    let value = e.value(rv)?;
    let roll = if choice(k, "direction", "HORIZONTAL", &["HORIZONTAL", "VERTICAL"])? == "VERTICAL" {
        wrap(value.float("camroll") + PI)
    } else { value.float("camroll") };
    let flags = value.int("rflag") ^ FLIP_X;
    view_edit(e, t, rv, &[Field::Float("camroll", roll), Field::Int("rflag", flags)])
}

pub(super) fn frame_camera<const ONE_TO_ONE: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    let v = Viewport::from_context(e, t)?;
    let Some([lo, hi]) = v.camera_frame else { return Ok(CANCELLED); };
    let size = (hi - lo) / zoom_factor(e.value(rv)?.float("camzoom"));
    let factor = if ONE_TO_ONE { e.value(t.scene(e)?)?.int("r.xsch") as f32 / size.x } else {
        let flag = e.value(rv)?.int("rflag") & !FLIP_X;
        e.screen_fields(&[(rv, &[Field::Float("camdx", 0.), Field::Float("camdy", 0.), Field::Float("camroll", 0.), Field::Int("rflag", flag)])])?;
        (v.size / (size + Vec2::splat(4.))).min_element()
    };
    view_edit(e, t, rv, &[Field::Float("camzoom", camera_zoom(factor))])
}

pub(super) fn center_cursor(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    let offset = e.value(t.scene(e)?)?.floats::<3>("cursor.location").map(|x| -x);
    view_edit(e, t, rv, &[Field::Floats("ofs", &offset)])
}

pub(super) fn center_pick(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(pixel) = event_point(t, false) else { return Ok("PASS_THROUGH"); };
    let (_, rv) = require(e, t)?;
    let v = Viewport::from_context(e, t)?;
    let at = match super::selection::ray(e, t, &v, pixel)? {
        Some(hit) => Vec3::from_array(hit.position),
        None => v.world_at(pixel, -Vec3::from_array(e.value(rv)?.floats("ofs"))),
    };
    view_edit(e, t, rv, &[Field::Floats("ofs", &(-at).to_array())])
}

pub(super) fn center_lock(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, rv) = require(e, t)?;
    view_edit(e, t, rv, &[Field::Floats("ofs_lock", &[0., 0.])])
}

pub(super) fn view_lock<const ACTIVE: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (s, rv) = require(e, t)?;
    let flag = e.value(s)?.int("flag2") & !CAMERA_LOCK;
    let object = if ACTIVE { t.active(e) } else { None };
    let bone = if object.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("type") == 25)) {
        t.active_pose_bone.and_then(|h| e.value(h).ok()).map_or("", |v| v.string("name"))
    } else { "" }.to_owned();
    e.screen_fields(&[(s, &[Field::Ptr("ob_center", object), Field::String("ob_center_bone", &bone),
        Field::Int("ob_center_cursor", 0), Field::Int("flag2", flag)])])?;
    refresh(e, t, rv)?;
    Ok(FINISHED)
}

pub(super) fn shading(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(s) = space(e, t) else { return Ok(CANCELLED); };
    let v = e.value(s)?;
    let old = v.int("shading.type");
    let requested = match choice(k, "type", "WIREFRAME", &["WIREFRAME", "SOLID", "MATERIAL", "RENDERED"])? {
        "WIREFRAME" => 2, "SOLID" => 3, "MATERIAL" => 4, _ => 6,
    };
    if requested == 3 {
        e.screen_fields(&[(s, &[Field::Int("shading.type", if old == 3 { 2 } else { 3 })])])?;
    } else {
        let field = if requested == 2 { "shading.prev_type_wire" } else { "shading.prev_type" };
        let previous = v.int(field);
        let (next, previous) = if old == requested {
            let p = if matches!(previous, 2 | 3 | 4 | 6) && previous != requested { previous } else { 3 };
            (p, p)
        } else { (requested, old) };
        e.screen_fields(&[(s, &[Field::Int("shading.type", next), Field::Int(field, previous)])])?;
    }
    Ok(FINISHED)
}

pub(super) fn xray(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let Some(s) = space(e, t) else { return Ok(CANCELLED); };
    let v = e.value(s)?;
    let mode = t.active(e).and_then(|h| e.value(h).ok()).map_or(0, |v| v.int("mode"));
    let ty = v.int("shading.type");
    let (field, mask) = if mode & (1 << 6) != 0 { ("overlay.flag", 1 << 2) } else {
        if mode & 1 == 0 && !matches!(ty, 2 | 3) { reports.push("X-Ray not available in current mode".into()); }
        ("shading.flag", if ty == 2 { 1 << 8 } else { 1 << 1 })
    };
    let flag = v.int(field) ^ mask;
    e.screen_fields(&[(s, &[Field::Int(field, flag)])])?;
    Ok(FINISHED)
}

pub(super) fn matcap(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (handle, path) = match space(e, t) { Some(s) => (s, "shading.flag"), None => (t.scene(e)?, "display.shading.flag") };
    let flags = e.value(handle)?.int(path) ^ (1 << 6);
    e.screen_fields(&[(handle, &[Field::Int(path, flags)])])?;
    Ok(FINISHED)
}

pub(super) fn rotation_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { unlocked(e,t,ROTATION) }

pub(super) fn quad(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some(area)=t.area else {return Ok(CANCELLED);};
    let region=if let Some(r)=t.region {Some(r)}else{e.editor_animation_window(area)?};
    let Some(region)=region else {return Ok(CANCELLED);};
    let axes=[1,5,4].map(|axis|(axis,components(axis_quat(axis,0))));
    if !e.screen_quad_view(area,region,&axes)? {
        reports.push("Only the last window region can be split into four views".into());
        return Ok(CANCELLED);
    }
    Ok(FINISHED)
}

pub(super) fn rotate(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(delta)=drag(t) else {return Ok("PASS_THROUGH");};
    let (space,rv)=require(e,t)?;
    let v=e.value(rv)?;
    let old=quat(v.floats("viewquat"));
    let view=Viewport::from_context(e,t)?;
    let mut reverse=if view.perspective.z_axis.y<0. {-1.}else{1.};
    if v.int("persp")==2&&v.int("rflag")&FLIP_X!=0 {reverse=-reverse;}
    let preferences=t.member_value("event");
    let sensitivity=preferences.and_then(|ev|ev.get("turntable_sensitivity")).and_then(Value::as_f64)
        .map_or(0.4_f32.to_radians(),|v|v as f32);
    let scale=preferences.and_then(|ev|ev.get("ui_scale")).and_then(Value::as_f64)
        .filter(|v|*v>0.).map_or(1.,|v|v as f32);
    let sensitivity=sensitivity/scale;
    let inv=old.conjugate();
    let (right,back)=(inv*Vec3::X,inv*Vec3::Z);
    let pitch_axis=if back.distance_squared(Vec3::Z)>0.001 {
        let mut horizon=Vec3::Z.cross(back);
        if horizon.dot(right)<0. {horizon=-horizon;}
        let blend=((Vec3::Z.dot(back).clamp(-1.,1.).acos()/PI-0.5).abs()*2.).powi(2);
        horizon.lerp(right,blend).try_normalize().unwrap_or(right)
    }else{right};
    let pitch=Quat::from_axis_angle(pitch_axis,-delta.y*sensitivity);
    let q=(old*pitch*Quat::from_rotation_z(delta.x*sensitivity*reverse)).normalize();
    let q=components(q);
    let persp=if v.int("persp")==2 && e.value(space)?.int("flag2")&CAMERA_LOCK!=0 {2}else{1};
    view_edit(e,t,rv,&[Field::Int("persp",persp),Field::Int("view",0),Field::Floats("viewquat",&q)])
}

pub(super) fn clip_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    view_poll(e,t,mode) && space(e,t).and_then(|s|e.value(s).ok()).is_some_and(|s|matches!(s.int("shading.type"),2|3))
}

pub(super) fn clip_border(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let (_,rv)=require(e,t)?;
    let flag=e.value(rv)?.int("rflag");
    if t.invoked() && flag&4!=0 {e.screen_view_clip(rv,None)?;return Ok(FINISHED);}
    let v=Viewport::from_context(e,t)?;
    let mut points=[Vec2::ZERO;4];
    let (start,end)=(event_point(t,false).unwrap_or_default(),event_point(t,true).unwrap_or_default());
    let lo=start.min(end);
    let hi=start.max(end);
    let coords=[operator_int(k,"xmin",lo.x as i32)?,operator_int(k,"xmax",hi.x as i32)?,operator_int(k,"ymin",lo.y as i32)?,operator_int(k,"ymax",hi.y as i32)?].map(|i|i as f32);
    for (i,p) in points.iter_mut().enumerate() { *p=Vec2::new(coords[usize::from(i==1||i==2)],coords[2+usize::from(i>=2)]); }
    let near=points.map(|p|v.unproject(p,-1.));
    let far=points.map(|p|v.unproject(p,1.));
    let center=v.unproject((points[0]+points[2])*0.5,0.);
    let mut planes=[0.;24];
    for i in 0..4 {
        let mut n=(near[(i+1)%4]-near[i]).cross(far[i]-near[i]).normalize_or_zero();
        if n.dot(center-near[i])<0. {n=-n;}
        planes[i*4..i*4+4].copy_from_slice(&n.extend(-n.dot(near[i])).to_array());
    }
    let mut bounds=[0.;24];
    for (point,out) in near.into_iter().chain(far).zip(bounds.chunks_exact_mut(3)) {out.copy_from_slice(&point.to_array());}
    e.screen_view_clip(rv,Some((&planes,&bounds)))?;
    Ok(FINISHED)
}

pub(super) fn cursor(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(pixel)=event_point(t,false) else {return Ok("PASS_THROUGH");};
    let (_,rv)=require(e,t)?;
    let scene=t.scene(e)?;
    let view=Viewport::from_context(e,t)?;
    let orientation=choice(k,"orientation","VIEW",&["NONE","VIEW","XFORM","GEOM"])?;
    let use_depth=operator_bool(k,"use_depth",true)?;
    let hit=if use_depth||orientation=="GEOM" { super::selection::ray(e,t,&view,pixel)? } else {None};
    let old=Vec3::from_array(e.value(scene)?.floats("cursor.location"));
    let location=if let Some(hit)=hit.as_ref().filter(|_|use_depth) {Vec3::from_array(hit.position)}else{view.world_at(pixel,old)};
    let q=quat(e.value(rv)?.floats("viewquat")).conjugate();
    let orient=match orientation {
        "NONE"=>None,
        "XFORM"=>{
            let name=e.get_json(scene,"transform_orientation_slots[0].type").ok();
            let name=name.as_ref().and_then(Value::as_str).unwrap_or("GLOBAL");
            Some(match name {
                "VIEW"=>q,
                "LOCAL"|"NORMAL"|"GIMBAL"=>t.active(e).map(|o|e.object_world_matrix(o)).transpose()?
                    .map_or(Quat::IDENTITY,|m|Mat4::from_cols_array(&m).to_scale_rotation_translation().1),
                "CURSOR"=>quat(e.value(scene)?.floats("cursor.rotation_quaternion")),
                "GLOBAL"=>Quat::IDENTITY,
                name=>e.transform_orientation_matrix(scene,name)?.map_or(Quat::IDENTITY,|m|Quat::from_mat3(&Mat3::from_cols_array(&m))),
            })
        }
        "GEOM"=>Some(hit.map_or(q,|hit|{
            let normal=Vec3::from_array(hit.normal);
            Quat::from_rotation_arc(q*Vec3::Z,normal)*q
        })),
        _=>Some(q),
    };
    e.set_json(scene,"cursor.location",json!(location.to_array()))?;
    if let Some(q)=orient {
        let matrix=Mat4::from_rotation_translation(q,location);
        e.set_json(scene,"cursor.matrix",json!(matrix.to_cols_array()))?;
    }
    Ok("FINISHED|PASS_THROUGH")
}

pub(super) fn scene_editable(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.scene(e).ok().and_then(|h|e.value(h).ok()).is_some_and(|v|v.ptr("id.lib")==0)
}
pub(super) fn id_from_operator(e:&NativeEngine,k:&Map<String,Value>,kind:Kind)->Rna<Option<Handle>> {
    let uid=operator_int(k,"session_uid",0)?;
    if uid!=0 {return Ok(e.id_from_session_uid(kind,uid as u64));}
    let id=super::super::data_blocks::operator_string(k,"name","")?;
    Ok(e.find(kind,id).ok())
}
pub(super) fn drop_world(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(world)=id_from_operator(e,k,Kind::World)? else {return Ok(CANCELLED);};
    e.set_ptr(t.scene(e)?,"world",Some(world))?;
    Ok(FINISHED)
}
pub(super) fn gizmo(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let s=space(e,t).ok_or_else(||ShimError::missing("3D viewport"))?;
    let mut requested=0;
    let add=|requested:&mut i64,id:&Value|->Rna<()> {
        *requested |= match id.as_str() {
            Some("TRANSLATE")=>1,Some("ROTATE")=>2,Some("SCALE")=>4,
            _=>return Err(ShimError::value("unknown transform gizmo type")),
        };
        Ok(())
    };
    match k.get("type") {
        Some(Value::Array(items))=>{for id in items {add(&mut requested,id)?;}},
        Some(value)=>add(&mut requested,value)?,
        None=>{},
    }
    let svalue=e.value(s)?;
    let extend=t.invoked() && t.member_value("event").and_then(|event|event.get("shift")).and_then(Value::as_bool).unwrap_or(false);
    let old=svalue.int("gizmo_show_object");
    let flag=svalue.int("gizmo_flag")&!1;
    let next=if operator_bool(k,"extend",extend)? {old|requested}else{old&!7|requested};
    e.screen_fields(&[(s,&[Field::Int("gizmo_flag",flag),Field::Int("gizmo_show_object",next)])])?;
    Ok(FINISHED)
}

fn bounds(e:&NativeEngine, t:&Targets, space:Handle, selected:bool, whole:bool)->Rna<Option<(Vec3,Vec3)>> {
    let s=e.value(space)?;
    let objects=if selected {t.selected(e)?}else{super::selection::objects(e,t,Some(&Viewport::from_context(e,t)?),false)?};
    let editing=selected && !whole && t.active(e).is_some_and(|o|e.value(o).is_ok_and(|v|v.int("mode")&1!=0));
    let mut lo=Vec3::splat(f32::INFINITY);
    let mut hi=Vec3::splat(f32::NEG_INFINITY);
    let mut point=|p:Vec3|{lo=lo.min(p);hi=hi.max(p);};
    for h in objects {
        let object=e.value(h)?;
        let world=Mat4::from_cols_array(&e.object_world_matrix(h)?);
        if editing {
            if object.int("mode")&1==0 || object.int("type")!=1 {continue;}
            let state=e.mesh_edit_selection(h)?;
            let mesh=e.mesh_read_columns(h)?;
            for i in state.domain_ids(0) {point(world.transform_point3(Vec3::from_array(mesh.positions[i])));}
        } else if s.ptr("camera")!=h.old() || selected {
            match e.object_bound_box(h,true) {
                Ok(bb)=>{for p in bb {point(world.transform_point3(Vec3::from_array(p)));}},
                Err(_)=>point(world.w_axis.truncate()),
            }
        }
    }
    Ok(lo.is_finite().then_some((lo,hi)))
}

pub(super) fn local(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let (s,rv)=require(e,t)?;
    let area=t.area.ok_or_else(||ShimError::missing("3D view area"))?;
    let layer=e.view_layer()?;
    let entering=e.value(s)?.int("local_view_uid")==0;
    let frame=operator_bool(k,"frame_selected",true)?;
    let framing=if entering&&frame {bounds(e,t,s,true,true)?}else{None};
    let members=if entering {
        if t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|o|o.int("mode")&1!=0) {
            super::selection::objects(e,t,None,false)?.into_iter().filter(|&h|e.value(h).is_ok_and(|o|o.int("mode")&1!=0)).collect()
        } else {t.selected(e)?}
    } else {Vec::new()};
    if !e.screen_local_view(area,s,layer,&members,frame)? {
        if !members.is_empty() {reports.push("No more than 16 local views".into());}
        return Ok(CANCELLED);
    }
    if let Some((lo,hi))=framing {frame_bounds(e,t,lo,hi,false)?;}
    else if !entering&&frame {refresh(e,t,rv)?;}
    Ok(FINISHED)
}
pub(super) fn remove_local_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    view_poll(e,t,mode) && space(e,t).and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("local_view_uid")!=0)
        && t.active(e).and_then(|h|e.value(h).ok()).is_none_or(|o|o.int("mode")&1==0)
}
pub(super) fn remove_local(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let (s,rv)=require(e,t)?;
    let area=t.area.ok_or_else(||ShimError::missing("3D view area"))?;
    let layer=e.view_layer()?;
    let bit=e.value(s)?.int("local_view_uid") as u16;
    let selected=t.selected(e)?;
    let (changed,remains)=e.screen_remove_local_members(layer,bit,&selected)?;
    if !changed {reports.push("No object selected".into());return Ok(CANCELLED);}
    if !remains {e.screen_local_view(area,s,layer,&[],true)?;refresh(e,t,rv)?;}
    Ok(FINISHED)
}

pub(super) fn frame<const SELECTED:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let (space,_)=require(e,t)?;
    let center=!SELECTED && operator_bool(k,"center",false)?;
    let bounds=bounds(e,t,space,SELECTED,false)?;
    if center {
        e.set_json(t.scene(e)?,"cursor.matrix",json!(Mat4::IDENTITY.to_cols_array()))?;
    }
    let Some((mut lo,mut hi))=bounds else {return Ok(FINISHED);};
    if center {lo=lo.min(Vec3::ZERO);hi=hi.max(Vec3::ZERO);}
    frame_bounds(e,t,lo,hi,operator_bool(k,"use_all_regions",false)?)
}
fn frame_bounds(e:&mut NativeEngine,t:&Targets,lo:Vec3,hi:Vec3,all:bool)->Rna<&'static str> {
    let (space,_)=require(e,t)?;
    let offset=(-(lo+hi)*0.5).to_array();
    let size=(hi-lo).max_element();
    let mut regions=Vec::new();
    if all {
        if let Some(area)=t.area {
            regions=e.collection_items(area,"regions")?.into_iter().filter(|&h|e.value(h).is_ok_and(|r|r.int("regiontype")==0)).map(Some).collect();
        }
    } else {regions.push(t.region);}
    for region in regions {
        let context=Targets { area:t.area,region,scene:t.scene,sequencer_scene:t.sequencer_scene,..Default::default() };
        let (_,region_view)=require(e,&context)?;
        let v=e.value(region_view)?;
        let v3d=e.value(space)?;
        let persp=v.int("persp");
        if all && persp==2 {continue;}
        let projection=Viewport::from_context(e,&context)?;
        let aspect=(projection.size.x/projection.size.y).max(projection.size.y/projection.size.x);
        let lens=v3d.float("lens");
        let dist=if !projection.is_perspective && size<0.0001 {v.float("dist")}else{
            let fit=size*0.7*lens/36.*aspect;
            if projection.is_perspective {fit.max(v3d.float("clip_start")*1.5)}else{fit}
        };
        let persp=if persp==2 && v3d.int("flag2")&CAMERA_LOCK==0 {1}else{persp};
        view_edit(e,&context,region_view,&[Field::Floats("ofs",&offset),Field::Float("dist",dist),Field::Int("persp",persp)])?;
    }
    Ok(FINISHED)
}

pub(super) fn camera_object_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    unlocked(e,t,ROTATION|LOCATION|ZOOM) && !camera_poll(e,t,"") && space(e,t).and_then(|s|e.ptr(s,"camera").ok().flatten())
        .and_then(|c|e.value(c).ok()).is_some_and(|c|c.ptr("id.lib")==0)
}
pub(super) fn align_camera(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let (s,r)=require(e,t)?;
    let Some(camera)=e.ptr(s,"camera")? else {return Ok(CANCELLED);};
    let v=e.value(r)?;
    let q=quat(v.floats("viewquat")).conjugate();
    let origin=-Vec3::from_array(v.floats("ofs"))+q*Vec3::Z*v.float("dist");
    let old=e.value(camera)?;
    let (of,op,ov,or,flags)=(v.floats::<4>("viewquat"),v.int("persp"),v.int("view"),v.int("view_axis_roll"),v.int("rflag")&!FLIP_X);
    let locks=old.int("protectflag");
    let existing=Mat4::from_cols_array(&e.object_world_matrix(camera)?);
    let (scale,orig_q,orig_p)=existing.to_scale_rotation_translation();
    let p=Vec3::from_array(std::array::from_fn(|i|if locks&(1<<i)!=0{orig_p[i]}else{origin[i]}));
    let q=if locks&56==0 {q}else{
        let a=orig_q.to_euler(glam::EulerRot::XYZ);
        let b=q.to_euler(glam::EulerRot::XYZ);
        Quat::from_euler(glam::EulerRot::XYZ,if locks&8!=0{a.0}else{b.0},if locks&16!=0{a.1}else{b.1},if locks&32!=0{a.2}else{b.2})
    };
    let world=Mat4::from_scale_rotation_translation(scale,q,p);
    e.set_json(camera,"matrix_world",json!(world.to_cols_array()))?;
    view_edit(e,t,r,&[Field::Floats("lviewquat",&of),Field::Int("lpersp",op),Field::Int("lview",ov),
        Field::Int("lview_axis_roll",or),Field::Int("persp",2),Field::Int("rflag",flags),Field::Float("camroll",0.)])
}
pub(super) fn fit_camera_selection(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let scene=t.scene(e)?;
    let camera=if let Some(s)=space(e,t){e.ptr(s,"camera")?}else{e.ptr(scene,"camera")?};
    let Some(camera)=camera else {reports.push("No active camera".into());return Ok(CANCELLED);};
    let mut points=Vec::new();
    for object in t.selected(e)? {
        if object==camera {continue;}
        let world=Mat4::from_cols_array(&e.object_world_matrix(object)?);
        if let Some(geometry)=e.object_polygon_columns(object,true,reports,None)? {
            points.extend(geometry.mesh.positions.iter().map(|&p|world.transform_point3(Vec3::from_array(p)).to_array()));
        } else if let Some(data)=e.ptr(object,"data")?
            &&matches!(e.value(data)?.ty(),"Curves"|"PointCloud"|"GreasePencil")
        {
            for geometry in e.transform_geometry(object,scene)? {
                let to_world=world.as_dmat4()*geometry.local_to_object;
                points.extend(geometry.points.iter()
                    .map(|p|to_world.transform_point3(Vec3::from_array(p.position).as_dvec3()).as_vec3().to_array()));
            }
        }
    }
    if points.len()<2 {return Ok(CANCELLED);}
    let (p,scale)=e.api_camera_fit(camera,&points)?;
    let mut mat=Mat4::from_cols_array(&e.object_world_matrix(camera)?);
    mat.w_axis=Vec3::from_array(p).extend(1.);
    e.set_json(camera,"matrix_world",json!(mat.to_cols_array()))?;
    if let Some(data)=e.ptr(camera,"data")?.filter(|&h|e.value(h).is_ok_and(|v|v.int("type")==1)) {
        e.set_json(data,"ortho_scale",json!(scale))?;
    }
    Ok(FINISHED)
}

fn background_camera(e:&NativeEngine,t:&Targets)->Option<Handle> {
    if let Some(s)=space(e,t) {
        return e.ptr(s,"camera").ok().flatten().filter(|&c|e.value(c).is_ok_and(|o|o.int("type")==11))
            .and_then(|camera| e.ptr(camera,"data").ok().flatten());
    }
    t.member("camera").filter(|&h|e.kind(h).ok()==Some(Kind::Camera))
}
pub(super) fn background_add_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {background_camera(e,t).is_some()}
pub(super) fn background_remove_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.member("camera").is_some_and(|c|e.value(c).is_ok_and(|v|v.ty()=="Camera"&&v.ptr("id.lib")==0))
}
pub(super) fn background_add(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(camera)=background_camera(run.engine,t) else {return Ok(CANCELLED);};
    let path=super::super::data_blocks::operator_string(k,"filepath","")?;
    let mut image=id_from_operator(run.engine,k,Kind::Image)?;
    if image.is_none() && !path.is_empty() {
        use std::path::Path;
        let blend=run.engine.file_path();
        let resolved=crate::expand_path(path,&blend).map_err(|e|ShimError::value(e.message))?;
        let resolved=run.jail.resolve("camera background",&resolved,false).map_err(ShimError::value)?;
        let Some(filename)=resolved.to_str() else {return Err(ShimError::value("image path is not UTF-8"));};
        let stored=if operator_bool(k,"relative_path",true)? && !blend.is_empty() {
            Path::new(&blend).parent().and_then(|p|resolved.strip_prefix(p).ok())
                .map_or_else(||filename.to_owned(),|p|format!("//{}",p.display()))
        }else{filename.to_owned()};
        image=run.engine.items(Kind::Image).into_iter().find(|&i|
            run.engine.image_filepath(i).is_ok_and(|current|current==stored||current==filename));
        if image.is_none() {
            let bytes=run.jail.read_bytes("camera background",filename,0,None,run.max_array_length,run.max_heap_bytes)
                .map_err(|e|ShimError::value(e.message))?;
            let pixels=ba_core::dom::media::decode_bounded_image_pixels(&bytes)?;
            let id=run.engine.create(Kind::Image,resolved.file_name().and_then(|p|p.to_str()).unwrap_or("Image"))?;
            run.engine.set_image_external_meta(id,&stored,pixels.width,pixels.height)?;
            run.engine.apidata_remember_pixels(id,0,Some(resolved.clone()),pixels);
            run.commands.media_imported(run.engine,Some(&resolved));
            image=Some(id);
        }
    }
    run.engine.screen_camera_background_add(camera,image)?;
    Ok(FINISHED)
}
pub(super) fn background_remove(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(c)=t.member("camera") else {return Ok(CANCELLED);};
    let index=operator_int(k,"index",0)?.max(0) as usize;
    Ok(if e.screen_camera_background_remove(c,index)? {FINISHED}else{CANCELLED})
}

pub(super) fn render_border<const CLEAR: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (s, rv) = require(e, t)?;
    let camera = e.value(rv)?.int("persp") == 2;
    let (record, paths, flag, mask) = if camera {
        (t.scene(e)?, ["r.border.xmin", "r.border.xmax", "r.border.ymin", "r.border.ymax"], "r.mode", 1 << 9)
    } else { (s, ["render_border.xmin", "render_border.xmax", "render_border.ymin", "render_border.ymax"], "flag2", 1 << 11) };
    let rect = if CLEAR { [0., 1., 0., 1.] } else {
        let v = Viewport::from_context(e, t)?;
        let [lo, hi] = v.camera_frame.unwrap_or([Vec2::ZERO, v.size]);
        let a = Vec2::new(operator_int(k, "xmin", 0)? as f32, operator_int(k, "ymin", 0)? as f32);
        let b = Vec2::new(operator_int(k, "xmax", 0)? as f32, operator_int(k, "ymax", 0)? as f32);
        let rv = e.value(rv)?;
        let roll = if camera { rv.float("camroll") } else { 0. };
        let flipped = camera && rv.int("rflag") & FLIP_X != 0;
        let (sin, cos) = (-roll).sin_cos();
        let pivot = v.size * 0.5;
        let mut min = Vec2::ONE;
        let mut max = Vec2::ZERO;
        for mut p in [a, b, Vec2::new(a.x, b.y), Vec2::new(b.x, a.y)] {
            if flipped { p.x = v.size.x - p.x; }
            let p = p - pivot;
            let p = ((Vec2::new(cos*p.x - sin*p.y, sin*p.x + cos*p.y) + pivot - lo) / (hi-lo)).clamp(Vec2::ZERO, Vec2::ONE);
            min = min.min(p);
            max = max.max(p);
        }
        [min.x, max.x, min.y, max.y]
    };
    let flags = e.value(record)?.int(flag);
    let flags = if CLEAR || rect[0] == rect[1] || rect[2] == rect[3] { flags & !mask } else { flags | mask };
    let [a,b,c,d] = paths;
    e.screen_fields(&[(record, &[Field::Float(a, rect[0]), Field::Float(b, rect[1]), Field::Float(c, rect[2]), Field::Float(d, rect[3]), Field::Int(flag, flags)])])?;
    Ok(FINISHED)
}
