//! Transient XR state belongs to the window manager, not the saved scene.
use super::{Handle, Key, NativeEngine};
use glam::{EulerRot, Mat4, Quat, Vec3, Vec4};
use std::sync::{Arc, Mutex};

pub mod maps;
pub mod navigation;

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod runtime;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod realtime;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod actions;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod controller;
#[cfg(any(target_os = "linux", target_os = "windows"))]
use crate::xr_vulkan as vulkan;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod viewport;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod surfaces;
#[cfg(any(target_os = "linux", target_os = "windows"))]
mod overlays;

pub const SUPPORTED: bool = cfg!(any(target_os = "linux", target_os = "windows"));
pub const RUNTIME_UNAVAILABLE: &str = "Failed to query OpenXR runtime information. Do you have an active runtime set up?";

/// A runtime was created, but its device could not start the session.
#[derive(Debug)]
pub struct SessionUnavailable(anyhow::Error);
impl std::fmt::Display for SessionUnavailable {
    fn fmt(&self, fmt: &mut std::fmt::Formatter<'_>) -> std::fmt::Result { std::fmt::Display::fmt(&self.0, fmt) }
}
impl std::error::Error for SessionUnavailable {}
const DRAW_ANNOTATION: i64 = 1 << 0;
const DRAW_FLOOR: i64 = 1 << 2;
const DRAW_SELECTION: i64 = 1 << 3;
const DRAW_CUSTOM_OVERLAYS: i64 = 1 << 5;
const DRAW_PASSTHROUGH: i64 = 1 << 7;

#[derive(Clone, Copy, Debug, Default, PartialEq)]
pub struct Pose {
    pub position: Vec3,
    pub rotation: Quat,
}

impl Pose {
    fn scaled(self, s: f32) -> Mat4 {
        Mat4::from_scale_rotation_translation(Vec3::splat(s), self.rotation, self.position)
    }
    fn from_matrix(m: Mat4) -> Self {
        let (_, rotation, position) = m.to_scale_rotation_translation();
        Self { position, rotation }
    }
    pub fn rotation_wxyz(self) -> [f32; 4] {
        [self.rotation.w, self.rotation.x, self.rotation.y, self.rotation.z]
    }
}

#[derive(Clone, Copy)]
struct Settings {
    base: Pose,
    base_scale: f32,
    base_type: i64,
    base_object: u64,
    base_yaw: f32,
    fly_speed: f32,
    positional: bool,
    absolute: bool,
    view_scale: f32,
    scene_scale: f32,
    clip: [f32; 2],
    draw_flags: i64,
    controller_style: i64,
    hidden_types: u32,
    realtime: bool,
    shade_flags: i64,
    shade_light: i64,
    shade_color: i64,
    single_color: [f32; 3],
    background: [f32; 3],
}

#[derive(Clone, Copy, Debug)]
pub struct Sample {
    pub ready: bool,
    pub viewer: Pose,
    pub grip: [Option<Pose>; 2],
    pub aim: [Option<Pose>; 2],
    pub navigation: Pose,
    pub navigation_scale: f32,
    pub viewer_scale: f32,
    pub frames: u64,
    pub eyes: u64,
    pub eye_pair_ms: f64,
    pub focal_length: f32,
    pub head_height: f32,
    pub swap_hands: bool,
    pub base_yaw: f32,
    pub base_scale: f32,
    pub fly_speed: f32,
    pub clip: [f32; 2],
}

impl Default for Sample {
    fn default() -> Self {
        Self { ready: false, viewer: Pose::default(), grip: [None; 2], aim: [None; 2],
            navigation: Pose::default(), navigation_scale: 1., viewer_scale: 1., frames: 0,
            eyes: 0, eye_pair_ms: 0., focal_length: 0., head_height: 0., swap_hands: false,
            base_yaw: 0., base_scale: 1., fly_speed: 2., clip: [0.01, 1000.] }
    }
}

struct Tracking {
    settings: Settings,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    realtime_document: Option<super::Document>,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    display: Option<Arc<overlays::Display>>,
    previous: Option<Settings>,
    eye_offset: Vec3,
    reset: bool,
    swap_hands: bool,
    passthrough_rejected: bool,
    sample: Sample,
}

impl Tracking {
    fn new(settings: Settings) -> Self {
        Self { settings, previous: None, eye_offset: Vec3::ZERO, reset: false,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            realtime_document: None,
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            display: None,
            swap_hands: false, passthrough_rejected: false, sample: Sample::default() }
    }

    fn reset_navigation(&mut self, location: bool, rotation: bool, scale: bool) {
        let state = &mut self.sample;
        let base = self.previous.unwrap_or(self.settings).base.position;
        let offset = base * (state.viewer_scale - 1.);
        if location {
            state.navigation.position = if scale { Vec3::ZERO } else { -(state.navigation.rotation * offset) };
        }
        if rotation { state.navigation.rotation = Quat::IDENTITY; }
        if scale {
            if !location {
                state.navigation.position += state.navigation.rotation * offset;
                let up = state.navigation.rotation * Vec3::Z;
                state.navigation.position -= up * state.navigation.position.dot(up);
            }
            state.navigation_scale = 1.;
        }
    }

    fn update(&mut self, local: Pose, eye: [Pose; 2], grip: [Option<Pose>; 2], aim: [Option<Pose>; 2]) -> [Mat4; 2] {
        let settings = self.settings;
        let state = &mut self.sample;
        let reset = self.reset || self.previous.is_some_and(|previous| !settings.positional &&
            (settings.base_type != previous.base_type || settings.base_object != previous.base_object));
        if reset {
            state.navigation = Pose::default();
            state.navigation_scale = 1.;
            self.reset = false;
        }
        if self.previous.is_none() || reset {
            self.eye_offset = if settings.positional { local.position } else { Vec3::ZERO };
        } else if !settings.positional {
            self.eye_offset = Vec3::ZERO;
        }
        if let Some(previous) = self.previous.filter(|p| p.view_scale != settings.view_scale) {
            let delta = (state.viewer.position - state.navigation.position) * (1. - settings.view_scale / previous.view_scale);
            state.navigation.position += Vec3::new(delta.x, delta.y, 0.);
            state.navigation.position.z *= settings.view_scale / previous.view_scale;
        }
        state.viewer_scale = state.navigation_scale * settings.view_scale * settings.scene_scale;
        let base = state.navigation.scaled(state.viewer_scale) * settings.base.scaled(settings.base_scale);
        let offset = if settings.positional {
            if settings.absolute { Vec3::ZERO } else { self.eye_offset }
        } else { local.position };
        let world = |mut pose: Pose| {
            pose.position -= offset;
            base * pose.scaled(1.)
        };
        state.viewer = Pose::from_matrix(world(local));
        let controller = |pose: Pose| Pose::from_matrix(world(pose));
        state.grip = grip.map(|p| p.map(controller));
        state.aim = aim.map(|p| p.map(controller));
        state.head_height = local.position.y;
        state.swap_hands = self.swap_hands;
        state.base_yaw = settings.base_yaw;
        state.base_scale = settings.base_scale;
        state.fly_speed = settings.fly_speed;
        state.clip = settings.clip;
        self.previous = Some(settings);
        eye.map(world)
    }
}

fn projection(fov: [f32; 4], [near, far]: [f32; 2]) -> Mat4 {
    let [l, r, u, d] = fov.map(f32::tan);
    let z = far / (near - far);
    Mat4::from_cols(
        Vec4::new(2. / (r - l), 0., 0., 0.),
        Vec4::new(0., 2. / (u - d), 0., 0.),
        Vec4::new((r + l) / (r - l), (u + d) / (u - d), z, -1.),
        Vec4::new(0., 0., z * near, 0.),
    )
}

#[derive(Clone, Copy, PartialEq, Eq, Debug)]
pub enum ActionType { Boolean, Float, Vector, Pose, Vibration }

#[derive(Clone, Debug)]
pub struct Action {
    pub name: String,
    pub kind: ActionType,
    pub user_paths: Vec<String>,
    pub operation: navigation::Operation,
}

#[derive(Clone, Debug)]
pub struct Binding {
    pub profile: String,
    pub components: Vec<String>,
    pub pose_location: [f32; 3],
    pub pose_rotation: [f32; 3],
    pub input: navigation::InputRegion,
}

#[derive(Debug)]
pub enum Request {
    Begin,
    ActionSet(String),
    Action(String, Action),
    Binding(String, String, Binding),
    ActiveSet(String),
    ControllerPoses(String, String, String),
    ActionState(String, String, String),
    Haptic(String, String, String, Option<[f32; 3]>),
}

pub enum Reply { Bool(bool), State([f32; 2]) }

pub(super) struct Session {
    tracking: Arc<Mutex<Tracking>>,
    maps: maps::Maps,
    #[cfg(any(target_os = "linux", target_os = "windows"))]
    worker: runtime::Worker,
}

impl Session {
    fn running(&self) -> bool {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        return self.worker.running();
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        false
    }
    fn request(&self, request: Request) -> Reply {
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        return self.worker.request(request);
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        match request { Request::ActionState(..) => Reply::State([0.; 2]), _ => Reply::Bool(false) }
    }
}

impl NativeEngine {
    fn xr_settings(&self) -> super::Result<Settings> {
        let scene = self.value(self.active_scene()?)?;
        let settings = self.document().ids("WM").next()
            .and_then(|wm| wm.field("xr.session_settings"))
            .ok_or_else(|| super::ShimError::missing("WindowManager.xr_session_settings"))?;
        let base_type = settings.int("base_pose_type");
        let base_object = settings.ptr("base_pose_object");
        let (position, yaw) = if base_type == 2 {
            (Vec3::from_array(settings.floats("base_pose_location")), settings.float("base_pose_angle"))
        } else {
            let object = if base_type == 1 && base_object != 0 { base_object } else { scene.ptr("camera") };
            if let Some(world) = self.handle(Key::id(object)).ok()
                .and_then(|h| self.object_world_matrix(h).ok()) {
                let world = Mat4::from_cols_array(&world);
                let (_, rotation, position) = world.to_scale_rotation_translation();
                (position, rotation.to_euler(EulerRot::ZYX).0)
            } else { (Vec3::ZERO, 0.) }
        };
        let shade = settings.field("shading").unwrap_or(settings);
        let realtime = match scene.string("r.engine") {
            "BLENDER_EEVEE" => matches!(shade.int("type"), 4 | 6),
            "CYCLES" => shade.int("type") == 4,
            _ => false,
        };
        let background = match shade.int("background_type") {
            1 => scene.follow("world").map_or([0.; 3], |w| [w.float("horr"), w.float("horg"), w.float("horb")]),
            2 => shade.floats("background_color"),
            _ => [0.045; 3],
        };
        let flag = settings.int("flag");
        let near = settings.float("clip_start").max(1e-6);
        Ok(Settings {
            base: Pose { position, rotation: Quat::from_rotation_z(yaw) * Quat::from_rotation_x(std::f32::consts::FRAC_PI_2) },
            base_scale: if settings.float("base_scale") >= f32::EPSILON { settings.float("base_scale") } else { 1. },
            base_type, base_object, base_yaw: yaw, fly_speed: settings.float("fly_speed"),
            positional: flag & 1 != 0, absolute: flag & 2 != 0,
            view_scale: settings.float("view_scale").max(1e-6), scene_scale: scene.float("unit.scale_length").max(1e-6),
            clip: [near, settings.float("clip_end").max(near.next_up())],
            draw_flags: settings.int("draw_flags"), controller_style: settings.int("controller_draw_style"),
            hidden_types: settings.int("object_type_exclude_viewport") as u32,
            realtime, shade_flags: shade.int("flag"), shade_light: shade.int("light"), shade_color: shade.int("color_type"),
            single_color: shade.floats("single_color"), background,
        })
    }

    /// Poll includes a session that is initializing, as Blender's `is_running` does.
    pub fn xr_is_running(&self) -> bool { self.xr.as_ref().is_some_and(Session::running) }

    pub fn xr_sample(&self) -> Sample {
        self.xr.as_ref().filter(|s| s.running()).map_or_else(Sample::default, |s| s.tracking.lock().unwrap().sample)
    }

    pub fn xr_toggle(&mut self) -> anyhow::Result<()> {
        self.xr_reconcile_passthrough()?;
        if self.xr.take().is_some_and(|s| s.running()) { return Ok(()); }
        #[cfg(any(target_os = "linux", target_os = "windows"))]
        {
            let settings = self.xr_settings()?;
            let mut tracking = Tracking::new(settings);
            tracking.display = Some(Arc::new(overlays::Display::capture(self, settings)));
            if settings.realtime { tracking.realtime_document = Some(self.doc.clone()); }
            let tracking = Arc::new(Mutex::new(tracking));
            let scene = self.snapshot();
            let revision = self.store.head().revision();
            let worker = runtime::Worker::new(scene, revision, self.store.clone(), Arc::clone(&tracking))?;
            self.xr = Some(Session { tracking, maps: maps::Maps::default(), worker });
            Ok(())
        }
        #[cfg(not(any(target_os = "linux", target_os = "windows")))]
        anyhow::bail!(RUNTIME_UNAVAILABLE)
    }

    pub fn xr_reconcile_passthrough(&mut self) -> super::Result<()> {
        let Some(session) = self.xr.as_ref() else { return Ok(()); };
        if !std::mem::take(&mut session.tracking.lock().unwrap().passthrough_rejected) { return Ok(()); }
        if let Some(manager) = self.items(super::Kind::WindowManager).into_iter().next() {
            let path = "xr.session_settings.draw_flags";
            let flags = self.value(manager)?.int(path);
            self.screen_fields(&[(manager, &[super::screen_fields::ScreenField::Int(path, flags & !DRAW_PASSTHROUGH)])])?;
        }
        Ok(())
    }

    pub fn xr_refresh_settings(&self) {
        if let Some(session) = self.xr.as_ref().filter(|s| s.running()) && let Ok(settings) = self.xr_settings() {
            let mut tracking = session.tracking.lock().unwrap();
            let mut settings = settings;
            if tracking.passthrough_rejected { settings.draw_flags &= !DRAW_PASSTHROUGH; }
            tracking.settings = settings;
            #[cfg(any(target_os = "linux", target_os = "windows"))]
            {
                tracking.realtime_document = settings.realtime.then(|| self.doc.clone());
                if tracking.display.as_ref().is_none_or(|d| !d.matches(self, settings)) {
                    tracking.display = Some(Arc::new(overlays::Display::capture(self, settings)));
                }
            }
        }
    }

    pub fn xr_actionmaps(&mut self) -> Option<&mut maps::Maps> {
        self.xr.as_mut().filter(|session| session.running()).map(|session| &mut session.maps)
    }

    pub fn xr_request(&self, request: Request) -> Reply {
        if let Some(session) = self.xr.as_ref().filter(|session| session.running()) {
            session.request(request)
        } else {
            match request { Request::ActionState(..) => Reply::State([0.; 2]), _ => Reply::Bool(false) }
        }
    }

    pub fn xr_reset_to_base(&mut self) {
        if let Some(s) = &self.xr { s.tracking.lock().unwrap().reset = true; }
    }

    pub fn xr_reset_navigation(&mut self, location: bool, rotation: bool, scale: bool) {
        if let Some(s) = &self.xr { s.tracking.lock().unwrap().reset_navigation(location, rotation, scale); }
    }

    pub fn xr_set_navigation(&mut self, position: Option<Vec3>, rotation: Option<Quat>, scale: Option<f32>) {
        if let Some(s) = &self.xr {
            let mut t = s.tracking.lock().unwrap();
            if let Some(value) = position { t.sample.navigation.position = value; }
            if let Some(value) = rotation {
                t.sample.navigation.rotation = if value.length_squared() > f32::EPSILON { value.normalize() } else { Quat::IDENTITY };
            }
            if let Some(value) = scale { t.sample.navigation_scale = value.max(1e-6); }
        }
    }

    pub fn xr_swap_hands(&mut self, swap: bool) {
        if let Some(s) = &self.xr { s.tracking.lock().unwrap().swap_hands = swap; }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn asymmetric_projection_maps_each_eye_frustum_to_clip_bounds() {
        let fov = [-0.9_f32, 0.65, 0.8, -0.7];
        let transform = projection(fov, [0.1, 100.]);
        for (x, y, z, expected) in [
            (fov[0], fov[3], 0.1, Vec3::new(-1., -1., 0.)),
            (fov[1], fov[2], 100., Vec3::ONE),
        ] {
            let projected = transform * Vec4::new(x.tan() * z, y.tan() * z, -z, 1.);
            assert!((projected.truncate() / projected.w).abs_diff_eq(expected, 1e-5));
        }
    }
}
