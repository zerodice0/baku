use super::{Action, ActionType, Binding, Pose, Tracking, navigation::{self, HapticMode, InputRegion,
    Motion, Operation, TeleportHit, TeleportPreview, Trigger}, runtime::{from_xr, to_xr}};
use glam::{EulerRot, Quat, Vec3};
use openxr as xr;
use std::{collections::BTreeMap, convert::Infallible, time::Instant};

enum Handle {
    Boolean(xr::Action<bool>),
    Float(xr::Action<f32>),
    Vector(xr::Action<xr::Vector2f>),
    Pose(xr::Action<xr::Posef>),
    Vibration(xr::Action<xr::Haptic>),
}

impl Handle {
    fn new(set: &xr::ActionSet, action: &Action, paths: &[xr::Path]) -> xr::Result<Self> {
        let name = &action.name;
        Ok(match action.kind {
            ActionType::Boolean => Self::Boolean(set.create_action(name, name, paths)?),
            ActionType::Float => Self::Float(set.create_action(name, name, paths)?),
            ActionType::Vector => Self::Vector(set.create_action(name, name, paths)?),
            ActionType::Pose => Self::Pose(set.create_action(name, name, paths)?),
            ActionType::Vibration => Self::Vibration(set.create_action(name, name, paths)?),
        })
    }
    fn bind(&self, path: xr::Path) -> xr::Binding<'_> {
        match self {
            Self::Boolean(a) => xr::Binding::new(a, path),
            Self::Float(a) => xr::Binding::new(a, path),
            Self::Vector(a) => xr::Binding::new(a, path),
            Self::Pose(a) => xr::Binding::new(a, path),
            Self::Vibration(a) => xr::Binding::new(a, path),
        }
    }
    fn state(&self, session: &Session, path: xr::Path) -> [f32; 2] {
        match self {
            Self::Boolean(a) => a.state(session, path).ok().filter(|s| s.is_active)
                .map_or([0.; 2], |s| [f32::from(s.current_state), 0.]),
            Self::Float(a) => a.state(session, path).ok().filter(|s| s.is_active)
                .map_or([0.; 2], |s| [s.current_state, 0.]),
            Self::Vector(a) => a.state(session, path).ok().filter(|s| s.is_active)
                .map_or([0.; 2], |s| [s.current_state.x, s.current_state.y]),
            _ => [0.; 2],
        }
    }
}

type Session = xr::Session<xr::Vulkan>;

struct Input {
    handle: Handle,
    users: Vec<(String, xr::Path)>,
    profiles: BTreeMap<xr::Path, Profile>,
    operation: Operation,
    history: Vec<Gesture>,
    primary: Option<usize>,
}

struct Profile {
    bindings: Vec<xr::Path>,
    spaces: Vec<xr::Space>,
    region: InputRegion,
}

#[derive(Clone, Copy, Default)]
struct Gesture {
    pressed: bool,
    snapped: bool,
    initial_view: Quat,
    previous: Option<Pose>,
    fly_time: Option<Instant>,
    vibration_until: i64,
}

impl Input {
    fn user(&self, name: &str) -> Option<xr::Path> {
        self.users.iter().find_map(|(n, path)| (n == name).then_some(*path))
    }
}

struct Set {
    handle: xr::ActionSet,
    actions: BTreeMap<String, Input>,
    controllers: Option<[String; 2]>,
}

#[derive(Default)]
pub(super) struct Actions {
    sets: BTreeMap<String, Set>,
    active: Option<String>,
    sealed: bool,
}

impl Actions {
    pub fn set_create(&mut self, instance: &xr::Instance, name: String) -> xr::Result<bool> {
        if self.sealed || self.sets.contains_key(&name) { return Ok(false); }
        let handle = instance.create_action_set(&name, &name, 0)?;
        self.sets.insert(name, Set { handle, actions: BTreeMap::new(), controllers: None });
        Ok(true)
    }
    pub fn create(&mut self, instance: &xr::Instance, set: &str, action: Action) -> xr::Result<bool> {
        if self.sealed || action.user_paths.is_empty() { return Ok(false); }
        let Some(set) = self.sets.get_mut(set) else { return Ok(false); };
        if set.actions.contains_key(&action.name) { return Ok(false); }
        let paths: Vec<_> = action.user_paths.iter().map(|s| instance.string_to_path(s)).collect::<xr::Result<_>>()?;
        let handle = Handle::new(&set.handle, &action, &paths)?;
        let history = vec![Gesture::default(); paths.len()];
        set.actions.insert(action.name, Input { handle, users: action.user_paths.into_iter().zip(paths).collect(),
            profiles: BTreeMap::new(), operation: action.operation, history, primary: None });
        Ok(true)
    }
    pub fn bind(&mut self, instance: &xr::Instance, session: &Session, set: &str, name: &str, binding: Binding) -> xr::Result<bool> {
        if self.sealed || binding.components.is_empty() { return Ok(false); }
        let Some(set) = self.sets.get_mut(set) else { return Ok(false); };
        let Some(action) = set.actions.get_mut(name) else { return Ok(true); };
        if action.users.len() != binding.components.len() { return Ok(false); }
        let path = instance.string_to_path(&binding.profile)?;
        if action.profiles.contains_key(&path) { return Ok(true); }
        let bindings = action.users.iter().zip(binding.components).map(|((user, _), suffix)| {
            instance.string_to_path(&(user.clone() + &suffix))
        }).collect::<xr::Result<Vec<_>>>()?;
        let spaces = if let Handle::Pose(pose) = &action.handle {
            let [x, y, z] = binding.pose_rotation;
            let offset = to_xr(Pose { position: Vec3::from_array(binding.pose_location),
                rotation: Quat::from_euler(EulerRot::XYZ, x, y, z) });
            action.users.iter().map(|(_, subpath)| pose.create_space(session, *subpath, offset)).collect::<xr::Result<_>>()?
        } else { Vec::new() };
        action.profiles.insert(path, Profile { bindings, spaces, region: binding.input });
        Ok(true)
    }
    pub fn attach(&mut self, instance: &xr::Instance, session: &Session) -> xr::Result<()> {
        if self.sealed { return Ok(()); }
        let mut profiles: BTreeMap<_, Vec<_>> = BTreeMap::new();
        for set in self.sets.values() {
            for action in set.actions.values() {
                for (&profile, bound) in &action.profiles {
                    profiles.entry(profile).or_default().extend(bound.bindings.iter().map(|&path| action.handle.bind(path)));
                }
            }
        }
        for (profile, bindings) in profiles {
            match instance.suggest_interaction_profile_bindings(profile, &bindings) {
                Err(xr::sys::Result::ERROR_PATH_UNSUPPORTED) => continue,
                result => result?,
            }
        }
        if !self.sets.is_empty() {
            session.attach_action_sets(&self.sets.values().map(|set| &set.handle).collect::<Vec<_>>())?;
        }
        self.sealed = true;
        Ok(())
    }
    pub fn active_set(&mut self, set: String) -> bool {
        if !self.sets.contains_key(&set) { return false; }
        self.active = Some(set);
        true
    }
    pub fn controller_poses(&mut self, set: &str, grip: String, aim: String) -> bool {
        let Some(set) = self.sets.get_mut(set) else { return false; };
        let pose = |name: &str| set.actions.get(name).filter(|input| matches!(input.handle, Handle::Pose(_)));
        let Some(first) = pose(&grip) else { return false; };
        let Some(second) = pose(&aim) else { return false; };
        if first.users != second.users { return false; }
        set.controllers = Some([grip, aim]);
        true
    }
    pub fn controller_paths(&self) -> [Option<xr::Path>; 2] {
        let Some(set) = self.active.as_ref().and_then(|name| self.sets.get(name)) else { return [None; 2]; };
        let Some(grip) = set.controllers.as_ref().and_then(|names|set.actions.get(&names[0])) else { return [None; 2]; };
        std::array::from_fn(|i|grip.users.get(i).map(|(_, path)| *path))
    }
    pub fn sync(&self, session: &Session) -> xr::Result<()> {
        if let Some(set) = self.active.as_ref().and_then(|name| self.sets.get(name)) {
            session.sync_actions(&[xr::ActiveActionSet::new(&set.handle)])?;
        }
        Ok(())
    }
    pub fn state(&self, session: &Session, set: &str, action: &str, user: &str) -> [f32; 2] {
        self.sets.get(set).and_then(|set| set.actions.get(action)).and_then(|action| {
            Some(action.handle.state(session, action.user(user)?))
        }).unwrap_or([0.; 2])
    }
    pub fn poses(&self, session: &Session, reference: &xr::Space, time: xr::Time) -> [[Option<Pose>; 2]; 2] {
        let Some(set) = self.active.as_ref().and_then(|name| self.sets.get(name)) else { return [[None; 2]; 2]; };
        let Some(controllers) = &set.controllers else { return [[None; 2]; 2]; };
        std::array::from_fn(|controller| {
            let action = &set.actions[&controllers[controller]];
            let Handle::Pose(handle) = &action.handle else { return [None; 2]; };
            std::array::from_fn(|i| {
                let (_, path) = action.users.get(i)?;
                if !handle.is_active(session, *path).ok()? { return None; }
                let profile = session.current_interaction_profile(*path).ok()?;
                let space = action.profiles.get(&profile)?.spaces.get(i)?;
                let loc = space.locate(reference, time).ok()?;
                loc.location_flags.contains(xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID)
                    .then(|| from_xr(loc.pose))
            })
        })
    }
    pub fn navigation(&mut self, session: &Session, state: &mut Tracking, time: xr::Time,
        mut cast: impl FnMut(bool, Vec3, Vec3, f32) -> Option<(Vec3, Vec3)>) -> Option<TeleportPreview> {
        let set = self.active.as_ref().and_then(|name| self.sets.get_mut(name))?;
        let aim = set.controllers.as_ref().and_then(|names| set.actions.get(&names[1]));
        let pose_paths = aim.map_or([None; 2], |aim| std::array::from_fn(|i| aim.users.get(i).map(|(_, path)| *path)));
        let mut haptics = Vec::new();
        let mut preview = None;
        let now = time.as_nanos();
        let event_time = Instant::now();
        for action in set.actions.values_mut() {
            let vector = match action.handle { Handle::Vector(_) => true, Handle::Float(_) | Handle::Boolean(_) => false, _ => continue };
            if matches!(action.operation.motion, Motion::None) && action.operation.haptic.is_none() { continue; }
            let mut values = [[0.; 2]; 2];
            let mut regions = [InputRegion::default(); 2];
            let mut current = [false; 2];
            let mut poses = [None; 2];
            let mut previous = [None; 2];
            let mut rebase = [false; 2];
            for (i, (_, path)) in action.users.iter().take(2).enumerate() {
                let profile = session.current_interaction_profile(*path).ok()
                    .and_then(|profile| action.profiles.get(&profile));
                if let Some(profile) = profile {
                    values[i] = action.handle.state(session, *path);
                    regions[i] = profile.region;
                    current[i] = profile.region.pressed(values[i], vector);
                }
                let pose = pose_paths.iter().position(|candidate| *candidate == Some(*path));
                poses[i] = pose.and_then(|i| state.sample.aim[i]);
                let history = &action.history[i];
                previous[i] = history.previous;
                if let Some(haptic) = &action.operation.haptic {
                    let apply = match haptic.mode {
                        HapticMode::Press => current[i] && !history.pressed,
                        HapticMode::Release => !current[i] && history.pressed,
                        HapticMode::Both => current[i] != history.pressed,
                        HapticMode::Repeat => current[i] && (!history.pressed || now >= history.vibration_until),
                    };
                    let stop = haptic.mode == HapticMode::Repeat && !current[i] && history.pressed;
                    if apply || stop {
                        let user = if haptic.use_input_path { action.users[i].0.clone() } else { String::new() };
                        haptics.push((haptic.action.clone(), user, apply.then_some(haptic.effect)));
                    }
                    if apply { action.history[i].vibration_until = now.saturating_add((haptic.effect[0] as f64 * 1e9) as i64); }
                }
            }
            let selected = action.primary.or_else(|| current.iter().position(|&pressed| pressed));
            if let Some(i) = selected {
                let was_pressed = action.history[i].pressed;
                let pressed = current[i];
                let release = was_pressed && !pressed;
                let start = pressed && !was_pressed;
                if start {
                    action.history[i].initial_view = state.sample.viewer.rotation;
                    action.history[i].snapped = false;
                    action.history[i].fly_time = Some(event_time);
                    rebase[i]=true;
                }
                let dispatched = match action.operation.trigger {
                    Trigger::Press => start,
                    Trigger::Release => release,
                    Trigger::Modal => pressed || release,
                };
                if dispatched {
                    match action.operation.motion {
                        Motion::Swap => {
                            state.swap_hands = pressed;
                            state.sample.swap_hands = pressed;
                        }
                        Motion::Reset([location, rotation, scale]) => state.reset_navigation(location, rotation, scale),
                        Motion::Grab(options) if was_pressed && pressed => {
                            let j = 1 - i;
                            let bimanual = action.operation.bimanual && current[j];
                            let was_bimanual = action.operation.bimanual && action.history.get(j).is_some_and(|h| h.pressed);
                            let both=bimanual && was_bimanual;
                            if bimanual != was_bimanual {
                                rebase[i]=true;
                                rebase[j]=bimanual;
                            }
                            if bimanual || !was_bimanual {
                                let old = [previous[i], if both { previous[j] } else { None }];
                                let new = [poses[i], if both { poses[j] } else { None }];
                                if let Some((pose, scale)) = navigation::grab(state.sample, old, new, options) {
                                    state.sample.navigation = pose;
                                    state.sample.navigation_scale = scale;
                                }
                            }
                        }
                        Motion::Fly(options) if pressed && !start => {
                            let mut options = options[usize::from(state.swap_hands)];
                            options.threshold = regions[i].threshold;
                            let [x,y] = values[i];
                            let history = &mut action.history[i];
                            let elapsed = history.fly_time.replace(event_time)
                                .map_or(0., |previous| event_time.duration_since(previous).as_secs_f32());
                            state.sample.navigation = options.movement(state.sample, poses[i].unwrap_or_default(),
                                history.initial_view, x.hypot(y), elapsed, &mut history.snapped);
                        }
                        Motion::Teleport(options) => if let Some(pose) = poses[i] {
                            let result = navigation::teleport(state.sample, pose, options.force, options.range,
                                |origin, direction, length| Ok::<_, Infallible>(cast(options.selectable, origin, direction, length)))
                                .expect("infallible scene cast");
                            if release {
                                if result.hit != TeleportHit::Miss { state.sample.navigation.position = result.location; }
                            } else {
                                preview = Some(TeleportPreview { points: result.points, end: result.end, hit: result.hit,
                                    color: options.colors[match result.hit { TeleportHit::Miss => 0, TeleportHit::Surface => 1, TeleportHit::Ground => 2 }],
                                    width: options.line_width, radius: options.dest_width * state.sample.viewer_scale });
                            }
                        },
                        _ => (),
                    }
                }
                action.primary = pressed.then_some(i);
            }
            for (i, history) in action.history.iter_mut().take(2).enumerate() {
                history.pressed = current[i];
                if rebase[i] || !current[i] { history.previous = poses[i]; }
            }
        }
        for (name, user, effect) in haptics {
            let _ = Self::feedback(session, set.actions.get(&name), &user, effect);
        }
        preview
    }

    pub fn haptic(&self, session: &Session, set: &str, action: &str, user: &str, effect: Option<[f32; 3]>) -> xr::Result<bool> {
        Self::feedback(session, self.sets.get(set).and_then(|s| s.actions.get(action)), user, effect)
    }

    fn feedback(session: &Session, action: Option<&Input>, user: &str, effect: Option<[f32; 3]>) -> xr::Result<bool> {
        let Some(action) = action else { return Ok(false); };
        let Handle::Vibration(vibration) = &action.handle else { return Ok(false); };
        for (name, path) in &action.users {
            if !user.is_empty() && name != user { continue; }
            if let Some([seconds, frequency, amplitude]) = effect {
                // Blender truncates to milliseconds, then forwards that integer as XrDuration.
                let duration = (seconds * 1000.) as i64;
                let duration = if duration == 0 { xr::Duration::MIN_HAPTIC } else { xr::Duration::from_nanos(duration) };
                vibration.apply_feedback(session, *path, &xr::HapticVibration::new().duration(duration).frequency(frequency).amplitude(amplitude))?;
            } else { vibration.stop_feedback(session, *path)?; }
        }
        Ok(true)
    }
}
