use super::{Pose, Sample};
use glam::{Mat4, Quat, Vec3};

#[derive(Clone, Copy, Debug, Default)]
pub struct Grab {
    pub location: bool,
    pub elevation: bool,
    pub rotation: bool,
    pub upright: bool,
    pub scale: bool,
}

fn coordinate(pose: Pose, second: Option<Pose>, locks: Grab) -> Option<Mat4> {
    let Some(other) = second else {
        return Some(Mat4::from_rotation_translation(if locks.rotation { Quat::IDENTITY } else { pose.rotation }, pose.position));
    };
    let delta = pose.position - other.position;
    let center = (pose.position + other.position) * 0.5;
    let scale = if locks.scale { 1. } else { delta.length() };
    if scale < f32::EPSILON { return None; }
    if locks.rotation { return Some(Pose { position: center, rotation: Quat::IDENTITY }.scaled(scale)); }
    let x = delta.try_normalize()?;
    let z = x.cross(pose.rotation * Vec3::Y + other.rotation * Vec3::Y).try_normalize()?;
    let y = z.cross(x);
    Some(Mat4::from_cols((x * scale).extend(0.), (y * scale).extend(0.), (z * scale).extend(0.), center.extend(1.)))
}

fn upright(mat: &mut Mat4) {
    let x = mat.x_axis.truncate();
    let scale = x.length();
    let y = Vec3::Z.cross(x).try_normalize().unwrap_or(Vec3::Y);
    mat.x_axis = (y.cross(Vec3::Z) * scale).extend(0.);
    mat.y_axis = (y * scale).extend(0.);
    mat.z_axis = (Vec3::Z * scale).extend(0.);
}

pub fn grab(sample: Sample, previous: [Option<Pose>; 2], current: [Option<Pose>; 2], locks: Grab) -> Option<(Pose, f32)> {
    if previous[1].is_some() != current[1].is_some() { return None; }
    let mut previous = coordinate(previous[0]?, previous[1], locks)?;
    let mut current = coordinate(current[0]?, current[1], locks)?;
    let navigation = sample.navigation.scaled(sample.navigation_scale);
    if locks.location || locks.elevation || locks.upright {
        let inverse = navigation.inverse();
        previous = inverse * previous;
        current = inverse * current;
        if locks.upright { upright(&mut previous); upright(&mut current); }
        if locks.location { current.w_axis = previous.w_axis; }
        else if locks.elevation { current.w_axis.z = previous.w_axis.z; }
        previous = navigation * previous;
        current = navigation * current;
    }
    let result = previous * current.inverse() * navigation;
    let (scale, rotation, position) = result.to_scale_rotation_translation();
    if !scale.x.is_finite() || !(sample.clip[0]..=sample.clip[1]).contains(&scale.x) { return None; }
    Some((Pose { position, rotation: if locks.rotation { sample.navigation.rotation } else { rotation } }, scale.x))
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum FlyDirection {
    Forward, Back, Left, Right, Up, Down, TurnLeft, TurnRight, #[default] ViewerForward,
    ViewerBack, ViewerLeft, ViewerRight, ControllerForward,
}

impl FlyDirection {
    pub fn parse(name: &str) -> Option<Self> {
        Some(match name {
            "FORWARD" => Self::Forward, "BACK" => Self::Back, "LEFT" => Self::Left, "RIGHT" => Self::Right,
            "UP" => Self::Up, "DOWN" => Self::Down, "TURNLEFT" => Self::TurnLeft, "TURNRIGHT" => Self::TurnRight,
            "VIEWER_FORWARD" => Self::ViewerForward, "VIEWER_BACK" => Self::ViewerBack,
            "VIEWER_LEFT" => Self::ViewerLeft, "VIEWER_RIGHT" => Self::ViewerRight,
            "CONTROLLER_FORWARD" => Self::ControllerForward, _ => return None,
        })
    }
}

#[derive(Clone, Copy, Debug)]
pub struct Fly {
    pub direction: FlyDirection,
    pub lock_elevation: bool,
    pub lock_direction: bool,
    pub frame_based: bool,
    pub turn_factor: f32,
    pub fly_factor: f32,
    pub interpolation: Option<[f32; 2]>,
    pub threshold: f32,
    pub snap_threshold: f32,
    pub turn_amount: f32,
    pub turn_speed: f32,
    pub snap: bool,
    pub invert: bool,
}

impl Fly {
    pub fn movement(self, sample: Sample, controller: Pose, begin_view: Quat, input: f32, dt: f32,
        snap_done: &mut bool) -> Pose {
        use FlyDirection::*;
        let turning = matches!(self.direction, TurnLeft | TurnRight);
        let (max, factor) = if turning {
            if self.snap { (self.turn_amount, 1.) } else { (self.turn_speed, self.turn_factor) }
        } else { (sample.fly_speed, self.fly_factor) };
        let min = max * factor;
        let t = if self.threshold < 1. { (input - self.threshold) / (1. - self.threshold) } else { 1. };
        let curve = self.interpolation.map_or(t, |[p, q]| {
            3. * (1. - t).powi(2) * t * p + 3. * (1. - t) * t.powi(2) * q + t.powi(3)
        });
        let speed = min + curve * (max - min);
        let mut nav = sample.navigation;
        let up = nav.rotation * Vec3::Z;
        if turning {
            if self.lock_direction || self.snap && (*snap_done || input < self.snap_threshold) { return nav; }
            let turn = speed * (if self.snap { 1. } else { dt }) * if (self.direction == TurnLeft) != self.invert { 1. } else { -1. };
            let rotate = Quat::from_axis_angle(up, turn);
            nav.position = sample.viewer.position + rotate * (nav.position - sample.viewer.position);
            nav.rotation = rotate * nav.rotation;
            *snap_done = self.snap;
            return nav;
        }
        let speed = speed * sample.base_scale * sample.viewer_scale * if self.frame_based { 1. } else { dt };
        let base = nav.rotation * Quat::from_rotation_z(sample.base_yaw);
        let view = if self.lock_direction { begin_view } else { sample.viewer.rotation };
        let (mut direction, projected) = match self.direction {
            Forward => (base * Vec3::Y, false), Back => (base * Vec3::NEG_Y, false),
            Left => (base * Vec3::NEG_X, false), Right => (base * Vec3::X, false),
            Up | Down if self.lock_elevation => (Vec3::ZERO, false),
            Up => (base * Vec3::Z, false), Down => (base * Vec3::NEG_Z, false),
            ViewerForward => (view * Vec3::NEG_Z, true), ViewerBack => (view * Vec3::Z, true),
            ViewerLeft => (view * Vec3::NEG_X, true), ViewerRight => (view * Vec3::X, true),
            ControllerForward => (controller.rotation * Vec3::NEG_Z, true),
            TurnLeft | TurnRight => unreachable!(),
        };
        if projected && self.lock_elevation { direction = (direction - up * direction.dot(up)).normalize_or_zero(); }
        nav.position += direction * speed;
        nav
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum TeleportHit { Miss, Surface, Ground }

#[derive(Clone, Copy, Debug, Default)]
pub enum Axis { #[default] Any, Positive, Negative }

impl Axis {
    pub(super) fn parse(name: Option<&str>) -> Self {
        match name { Some("POSITIVE") => Self::Positive, Some("NEGATIVE") => Self::Negative, _ => Self::Any }
    }
    fn contains(self, x: f32) -> bool {
        match self { Self::Any => true, Self::Positive => x >= 0., Self::Negative => x <= 0. }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct InputRegion {
    pub threshold: f32,
    pub axes: [Axis; 2],
}

impl InputRegion {
    pub fn pressed(self, [x,y]: [f32; 2], vector: bool) -> bool {
        self.axes[0].contains(x) && if vector { self.axes[1].contains(y) && x.hypot(y) > self.threshold }
            else { x.abs() > self.threshold }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum Trigger { #[default] Press, Release, Modal }

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum HapticMode { #[default] Press, Release, Both, Repeat }

#[derive(Clone, Debug)]
pub struct Haptic {
    pub action: String,
    pub use_input_path: bool,
    pub effect: [f32; 3],
    pub mode: HapticMode,
}

#[derive(Clone, Copy, Debug)]
pub struct TeleportOptions {
    pub selectable: bool,
    pub force: f32,
    pub range: f32,
    pub line_width: f32,
    pub dest_width: f32,
    pub colors: [[f32; 4]; 3],
}

#[derive(Clone, Copy, Debug, Default)]
pub enum Motion {
    #[default] None,
    Grab(Grab),
    Fly([Fly; 2]),
    Teleport(TeleportOptions),
    Swap,
    Reset([bool; 3]),
}

#[derive(Clone, Debug, Default)]
pub struct Operation {
    pub trigger: Trigger,
    pub bimanual: bool,
    pub motion: Motion,
    pub haptic: Option<Haptic>,
}

#[derive(Clone, Copy)]
pub(super) struct TeleportPreview {
    pub points: [Vec3; 24],
    pub end: usize,
    pub hit: TeleportHit,
    pub color: [f32; 4],
    pub width: f32,
    pub radius: f32,
}

pub struct Teleport {
    pub points: [Vec3; 24],
    pub end: usize,
    pub hit: TeleportHit,
    pub location: Vec3,
}

pub fn teleport<E>(sample: Sample, pose: Pose, force: f32, range: f32,
    mut cast: impl FnMut(Vec3, Vec3, f32) -> Result<Option<(Vec3, Vec3)>, E>) -> Result<Teleport, E> {
    let direction = pose.rotation * Vec3::NEG_Z;
    let mut points = std::array::from_fn(|index| {
        let t = index as f32 * range;
        pose.position + (direction * (force * t) + Vec3::NEG_Z * (0.5 * 9.81 * t * t)) * sample.viewer_scale
    });
    let mut end = points.len() - 1;
    let mut hit = TeleportHit::Miss;
    let mut blocked = false;
    for i in 1..points.len() {
        let delta = points[i] - points[i - 1];
        let length = delta.length();
        let Some(direction) = delta.try_normalize() else { continue; };
        let origin = if i > 1 { points[i - 1] - direction * (length * 0.25) } else { points[0] };
        if let Some((point, mut normal)) = cast(origin, direction, length * 1.5)? {
            points[i] = point;
            end = i;
            if direction.dot(normal) > 0. { normal = -normal; }
            if normal.z >= 3_f32.sqrt() * 0.5 { hit = TeleportHit::Surface; }
            blocked = true;
            break;
        }
    }
    if !blocked {
        for i in 1..points.len() {
            let [start, next] = [points[i - 1], points[i]];
            if start.z > 0. && next.z < 0. {
                points[i] = start.lerp(next, start.z / (start.z - next.z));
                end = i;
                hit = TeleportHit::Ground;
                break;
            }
        }
    }
    let location = sample.navigation.position + points[end] + Vec3::Z * (sample.head_height * sample.viewer_scale) - sample.viewer.position;
    Ok(Teleport { points, end, hit, location })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn xr_fly_speed_uses_frame_step_or_elapsed_time() {
        let fly = Fly { direction: FlyDirection::Forward, lock_elevation: false, lock_direction: false,
            frame_based: false, turn_factor: 1., fly_factor: 0.25, interpolation: None, threshold: 0.2,
            snap_threshold: 0., turn_amount: 0., turn_speed: 0., snap: false, invert: false };
        let travel = |fly: Fly, frames: u8| {
            let mut sample = Sample { fly_speed: 3., ..Sample::default() };
            for _ in 0..frames {
                sample.navigation = fly.movement(sample, Pose::default(), Quat::IDENTITY, 0.6,
                    1. / f32::from(frames), &mut false);
            }
            sample.navigation.position
        };
        for frames in [30, 90] {
            assert!(travel(fly, frames).abs_diff_eq(Vec3::Y * 1.875, 2e-5));
            assert!(travel(Fly { frame_based: true, ..fly }, frames)
                .abs_diff_eq(Vec3::Y * (1.875 * f32::from(frames)), 2e-4));
        }
    }

    #[test]
    fn xr_vector_axis_threshold_uses_signed_region_and_radial_magnitude() {
        let binding=InputRegion {threshold:0.5,axes:[Axis::Positive,Axis::Negative]};
        assert!(binding.pressed([0.4,-0.4],true));
        assert!(!binding.pressed([-0.4,-0.4],true));
        assert!(!binding.pressed([0.4,0.4],true));
        assert!(!binding.pressed([0.3,-0.4],true));
        assert!(!binding.pressed([0.4,-0.4],false));
    }

    #[test]
    fn xr_grab_keeps_the_grabbed_controller_point_fixed_in_world_space() {
        let left=|x| Some(Pose {position:Vec3::new(x,0.,0.),rotation:Quat::IDENTITY});
        let sample=Sample::default();
        let (pose,scale)=grab(sample,[left(1.),None],[left(1.4),None],Grab::default()).unwrap();
        assert!((pose.position.x+0.4).abs()<1e-6);
        assert_eq!(scale,1.);
        let anchored=Sample {navigation:pose,..sample};
        let (next,_)=grab(anchored,[left(1.),None],[left(1.),None],Grab::default()).unwrap();
        assert_eq!(next,pose);
    }

    #[test]
    fn xr_teleport_rejects_wall_before_fallback_ground() {
        let pose=Pose {position:Vec3::Z,rotation:Quat::from_rotation_x(std::f32::consts::FRAC_PI_2)};
        let state=Sample {head_height:1.5,viewer:Pose {position:Vec3::Z*1.5,..Pose::default()},..Sample::default()};
        let ground=teleport(state,pose,8.5,0.15,|_,_,_|Ok::<_,()>(None)).unwrap();
        assert!(matches!(ground.hit,TeleportHit::Ground));
        assert!(ground.points[ground.end].z.abs()<1e-6 && ground.location.y > 3.);
        let wall=teleport(state,pose,8.5,0.15,|_,_,_|Ok::<_,()>(Some((Vec3::Z+Vec3::Y,Vec3::NEG_Y)))).unwrap();
        assert!(matches!(wall.hit,TeleportHit::Miss));
        assert_eq!(wall.end,1);
    }
}
