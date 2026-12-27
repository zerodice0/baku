use super::{Pose, RUNTIME_UNAVAILABLE, Reply, Request, Tracking, actions::Actions, projection,
    surfaces::Surfaces, viewport::Renderer, vulkan::{self, Eye, Gpu}};
use crate::SceneStore;
use anyhow::{Context, Result, anyhow, bail};
use ba_scene_graph::Snapshot;
use glam::{Quat, Vec3};
use openxr as xr;
use std::{sync::{Arc, Mutex, atomic::{AtomicBool, Ordering}, mpsc}, thread, time::{Duration, Instant}};

const STEREO: xr::ViewConfigurationType = xr::ViewConfigurationType::PRIMARY_STEREO;
type Command = (Request, mpsc::SyncSender<Reply>);

pub(super) struct Worker {
    send: mpsc::Sender<Command>,
    stop: Arc<AtomicBool>,
    thread: Option<thread::JoinHandle<()>>,
}

impl Worker {
    pub fn new(scene: Arc<Snapshot>, revision: u64, store: SceneStore, tracking: Arc<Mutex<Tracking>>) -> Result<Self> {
        let (send, receive) = mpsc::channel();
        let (initialized, waiting) = mpsc::sync_channel(1);
        let stop = Arc::new(AtomicBool::new(false));
        let quitting = Arc::clone(&stop);
        let thread = thread::Builder::new().name("OpenXR viewport".into()).spawn(move || {
            let mut runtime = match Runtime::new() {
                Ok(runtime) => runtime,
                Err(error) => { let _ = initialized.send(Err(error)); return; }
            };
            if initialized.send(Ok(())).is_err() { return; }
            if let Err(error) = runtime.run(&receive, &quitting, &tracking, scene, revision, store) {
                eprintln!("OpenXR: {error:#}");
            }
        })?;
        let worker = Self { send, stop, thread: Some(thread) };
        waiting.recv().context("OpenXR viewport initialization stopped")??;
        Ok(worker)
    }

    pub fn running(&self) -> bool {
        !self.stop.load(Ordering::Relaxed) && self.thread.as_ref().is_some_and(|t| !t.is_finished())
    }

    pub fn request(&self, request: Request) -> Reply {
        let default = if matches!(request, Request::ActionState(..)) { Reply::State([0.; 2]) } else { Reply::Bool(false) };
        let (send, receive) = mpsc::sync_channel(1);
        if self.send.send((request, send)).is_err() { return default; }
        receive.recv().unwrap_or(default)
    }
}

impl Drop for Worker {
    fn drop(&mut self) {
        self.stop.store(true, Ordering::Relaxed);
        if let Some(thread) = self.thread.take() { let _ = thread.join(); }
    }
}

struct Runtime {
    eyes: [Eye; 2],
    renderer: Renderer,
    actions: Actions,
    reference: xr::Space,
    view: xr::Space,
    session: xr::Session<xr::Vulkan>,
    wait: xr::FrameWaiter,
    stream: xr::FrameStream<xr::Vulkan>,
    instance: xr::Instance,
    blend: xr::EnvironmentBlendMode,
    gpu: Gpu,
    state: xr::SessionState,
    requested: bool,
    begun: bool,
    surfaces: Surfaces,
    passthrough: Option<(xr::PassthroughLayerFB, xr::Passthrough)>,
    passthrough_supported: bool,
}

impl Runtime {
    fn new() -> Result<Self> {
        let entry = vulkan::load().map_err(|_| anyhow!(RUNTIME_UNAVAILABLE))?;
        let available = entry.enumerate_extensions().map_err(|_| anyhow!(RUNTIME_UNAVAILABLE))?;
        if !available.khr_vulkan_enable && !available.khr_vulkan_enable2 {
            bail!("No graphics binding available for the OpenXR runtime (Vulkan)");
        }
        let mut extensions = xr::ExtensionSet::default();
        extensions.khr_vulkan_enable2 = available.khr_vulkan_enable2;
        extensions.khr_vulkan_enable = !available.khr_vulkan_enable2 && available.khr_vulkan_enable;
        extensions.ext_local_floor = available.ext_local_floor;
        extensions.msft_controller_model = available.msft_controller_model;
        extensions.fb_passthrough = available.fb_passthrough;
        // Binding paths belonging to extended controller profiles are only legal when enabled.
        extensions.ext_hp_mixed_reality_controller = available.ext_hp_mixed_reality_controller;
        extensions.htc_vive_cosmos_controller_interaction = available.htc_vive_cosmos_controller_interaction;
        extensions.htc_vive_focus3_controller_interaction = available.htc_vive_focus3_controller_interaction;
        extensions.huawei_controller_interaction = available.huawei_controller_interaction;
        extensions.ext_samsung_odyssey_controller = available.ext_samsung_odyssey_controller;
        let app = xr::ApplicationInfo { application_name: "Baku", engine_name: "Baku", ..Default::default() };
        let instance = entry.create_instance(&app, &extensions, &[], &()).context("Failed to create the OpenXR instance")?;
        Self::open_session(instance, available.fb_passthrough)
            .map_err(|error| anyhow!(super::SessionUnavailable(error)))
    }

    fn open_session(instance: xr::Instance, passthrough_supported: bool) -> Result<Self> {
        let system = instance.system(xr::FormFactor::HEAD_MOUNTED_DISPLAY)
            .context("Failed to get device information. Is a device plugged in?")?;
        let gpu = Gpu::open(&instance, system)?;
        // Keep gpu and its queue alive until all XR images and the session have been destroyed.
        let (session, wait, stream) = gpu.create_session(&instance, system).context("Failed to create VR session")?;
        let modes = instance.enumerate_environment_blend_modes(system, STEREO)?;
        let blend = modes.first().copied().context("OpenXR stereo environment blend mode unavailable")?;
        let recommended: [xr::ViewConfigurationView; 2] = instance.enumerate_view_configuration_views(system, STEREO)?
            .try_into().map_err(|_| anyhow!("The OpenXR runtime did not return a stereo view configuration"))?;
        let format = vulkan::format(&session)?;
        let eyes = [Eye::new(&gpu, &session, recommended[0], format)?, Eye::new(&gpu, &session, recommended[1], format)?];
        let errors = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let renderer = Renderer::new(&gpu.device, format.1);
        if let Some(error) = pollster::block_on(errors.pop()) { bail!("OpenXR viewport GPU: {error}"); }
        let spaces = session.enumerate_reference_spaces()?;
        let kind = if spaces.contains(&xr::ReferenceSpaceType::STAGE)
            && session.reference_space_bounds_rect(xr::ReferenceSpaceType::STAGE).ok().flatten()
                .is_some_and(|bounds| bounds.width > 0. && bounds.height > 0.)
        { xr::ReferenceSpaceType::STAGE } else if spaces.contains(&xr::ReferenceSpaceType::LOCAL_FLOOR_EXT) {
            xr::ReferenceSpaceType::LOCAL_FLOOR_EXT
        } else { xr::ReferenceSpaceType::LOCAL };
        let reference = session.create_reference_space(kind, xr::Posef::IDENTITY)?;
        let view = session.create_reference_space(xr::ReferenceSpaceType::VIEW, xr::Posef::IDENTITY)?;
        Ok(Self { eyes, renderer, actions: Actions::default(), reference, view, session, wait, stream, instance,
            blend, gpu, state: xr::SessionState::UNKNOWN, requested: false, begun: false,
            surfaces: Surfaces::default(), passthrough: None, passthrough_supported })
    }

    fn command(&mut self, (command, send): Command) {
        let result = match command {
            Request::Begin => self.actions.attach(&self.instance, &self.session).map(|()| { self.requested = true; true }),
            Request::ActionSet(name) => self.actions.set_create(&self.instance, name),
            Request::Action(set, action) => self.actions.create(&self.instance, &set, action),
            Request::Binding(set, name, binding) => self.actions.bind(&self.instance, &self.session, &set, &name, binding),
            Request::ActiveSet(name) => Ok(self.actions.active_set(name)),
            Request::ControllerPoses(set, grip, aim) => Ok(self.actions.controller_poses(&set, grip, aim)),
            Request::ActionState(set, action, user) => {
                let _ = send.send(Reply::State(self.actions.state(&self.session, &set, &action, &user)));
                return;
            }
            Request::Haptic(set, action, user, effect) => self.actions.haptic(&self.session, &set, &action, &user, effect),
        };
        let result = result.unwrap_or_else(|error| { eprintln!("OpenXR action: {error}"); false });
        let _ = send.send(Reply::Bool(result));
    }

    fn run(&mut self, receive: &mpsc::Receiver<Command>, stop: &AtomicBool, tracking: &Mutex<Tracking>,
        initial: Arc<Snapshot>, initial_revision: u64, store: SceneStore) -> Result<()> {
        let mut event = xr::EventDataBuffer::new();
        let mut exit = None;
        loop {
            if stop.load(Ordering::Relaxed) && exit.is_none() {
                if !self.begun { break; }
                self.session.request_exit()?;
                exit = Some(Instant::now());
            }
            while let Some(event) = self.instance.poll_event(&mut event)? {
                match event {
                    xr::Event::InstanceLossPending(_) => {
                        tracking.lock().unwrap().sample.ready = false;
                        return Ok(());
                    }
                    xr::Event::SessionStateChanged(e) if e.session() == self.session.as_raw() => {
                        self.state = e.state();
                        match self.state {
                            xr::SessionState::STOPPING => {
                                self.session.end()?;
                                self.begun = false;
                                tracking.lock().unwrap().sample.ready = false;
                                if exit.is_some() { return Ok(()); }
                            }
                            xr::SessionState::EXITING | xr::SessionState::LOSS_PENDING => {
                                tracking.lock().unwrap().sample.ready = false;
                                return Ok(());
                            }
                            _ => (),
                        }
                    }
                    _ => (),
                }
            }
            while let Ok(command) = receive.try_recv() { self.command(command); }
            if self.state == xr::SessionState::READY && self.requested && !self.begun && exit.is_none() {
                self.session.begin(STEREO)?;
                self.begun = true;
            }
            if !self.begun {
                if exit.is_some() { break; }
                if let Ok(command) = receive.recv_timeout(Duration::from_millis(8)) { self.command(command); }
                continue;
            }
            let snapshot = store.head();
            let snapshot = if snapshot.revision() == initial_revision { &initial } else { &snapshot };
            self.frame(tracking, snapshot, stop, exit.is_some())?;
            if exit.is_some_and(|time| time.elapsed() > Duration::from_secs(2)) { break; }
        }
        Ok(())
    }

    fn frame(&mut self, tracking: &Mutex<Tracking>, scene: &Snapshot, stop: &AtomicBool, exiting: bool) -> Result<()> {
        let frame = self.wait.wait()?;
        self.stream.begin()?;
        let time = frame.predicted_display_time;
        if exiting {
            self.stream.end(time, self.blend, &[])?;
            return Ok(());
        }
        let start=Instant::now();
        let passthrough = self.prepare_passthrough(tracking);
        let result = self.draw(tracking, scene, stop, time, frame.should_render, passthrough);
        let drawn = match result {
            Ok(drawn) => drawn,
            Err(error) => { let _ = self.stream.end(time, self.blend, &[]); return Err(error); }
        };
        if let Some(views) = drawn {
            let layer_views = std::array::from_fn::<_, 2, _>(|i| xr::CompositionLayerProjectionView::new()
                .pose(views[i].pose).fov(views[i].fov)
                .sub_image(xr::SwapchainSubImage::new().swapchain(&self.eyes[i].chain).image_rect(self.eyes[i].rect).image_array_index(0)) );
            let projection = xr::CompositionLayerProjection::new().space(&self.reference).views(&layer_views);
            if let Some((layer, _)) = self.passthrough.as_ref().filter(|_| passthrough) {
                let background = vulkan::PassthroughComposition::new(layer);
                let projection = projection.layer_flags(xr::CompositionLayerFlags::BLEND_TEXTURE_SOURCE_ALPHA);
                self.stream.end(time, self.blend, &[background.header(), &projection])?;
            } else {
                self.stream.end(time, self.blend, &[&projection])?;
            }
            let mut state = tracking.lock().unwrap();
            state.sample.frames += 1;
            state.sample.eyes += 2;
            state.sample.eye_pair_ms = start.elapsed().as_secs_f64() * 1000.;
        } else if let Some((layer, _)) = self.passthrough.as_ref().filter(|_| passthrough) {
            self.stream.end(time, self.blend, &[vulkan::PassthroughComposition::new(layer).header()])?;
        } else { self.stream.end(time, self.blend, &[])?; }
        Ok(())
    }

    fn prepare_passthrough(&mut self, tracking: &Mutex<Tracking>) -> bool {
        if tracking.lock().unwrap().settings.draw_flags & super::DRAW_PASSTHROUGH == 0 {
            self.passthrough.take();
            return false;
        }
        if self.passthrough.is_none() && self.passthrough_supported {
            let flags = xr::PassthroughFlagsFB::IS_RUNNING_AT_CREATION;
            self.passthrough = self.session.create_passthrough(flags).and_then(|feature| {
                self.session.create_passthrough_layer(&feature, flags, xr::PassthroughLayerPurposeFB::RECONSTRUCTION)
                    .map(|layer| (layer, feature))
            }).ok();
            self.passthrough_supported = self.passthrough.is_some();
        }
        if !self.passthrough_supported {
            let mut tracking = tracking.lock().unwrap();
            tracking.settings.draw_flags &= !super::DRAW_PASSTHROUGH;
            tracking.passthrough_rejected = true;
            eprintln!("OpenXR: Passthrough not available");
        }
        self.passthrough_supported
    }

    fn draw(&mut self, tracking: &Mutex<Tracking>, scene: &Snapshot, stop: &AtomicBool,
        time: xr::Time, render: bool, passthrough: bool) -> Result<Option<[xr::View; 2]>> {
        if self.state == xr::SessionState::FOCUSED { self.actions.sync(&self.session)?; }
        let (flags, located) = self.session.locate_views(STEREO, time, &self.reference)?;
        let valid = xr::ViewStateFlags::POSITION_VALID | xr::ViewStateFlags::ORIENTATION_VALID;
        if !flags.contains(valid) { return Ok(None); }
        let views: [xr::View; 2] = located.try_into().map_err(|_| anyhow!("OpenXR returned a non-stereo frame"))?;
        let local = self.view.locate(&self.reference, time)?;
        let valid = xr::SpaceLocationFlags::POSITION_VALID | xr::SpaceLocationFlags::ORIENTATION_VALID;
        if !local.location_flags.contains(valid) { return Ok(None); }
        let [grip, aim] = if self.state == xr::SessionState::FOCUSED { self.actions.poses(&self.session, &self.reference, time) } else { [[None; 2]; 2] };
        let local = from_xr(local.pose);
        let eyes = views.map(|eye| from_xr(eye.pose));
        let focused = self.state == xr::SessionState::FOCUSED;
        let (world, settings, sample, preview, realtime_document, display) = {
            let mut state = tracking.lock().unwrap();
            state.sample.ready = matches!(self.state, xr::SessionState::READY | xr::SessionState::SYNCHRONIZED | xr::SessionState::VISIBLE | xr::SessionState::FOCUSED);
            state.sample.focal_length = 36. / ((views[0].fov.angle_right - views[0].fov.angle_left) / 2.).tan();
            let mut world = state.update(local, eyes, grip, aim);
            let before = (state.sample.navigation, state.sample.navigation_scale);
            let hidden = state.settings.hidden_types;
            let preview = if focused {
                self.actions.navigation(&self.session, &mut state, time,
                    |selectable, origin, direction, length| self.surfaces.cast(scene, hidden, selectable, origin, direction, length))
            } else { None };
            if before != (state.sample.navigation, state.sample.navigation_scale) {
                world = state.update(local, eyes, grip, aim);
            }
            let doc = render.then(|| state.realtime_document.take()).flatten();
            let display = render.then(|| state.display.clone()).flatten();
            (world, state.settings, state.sample, preview, doc, display)
        };
        if !render { return Ok(None); }
        let mut settings = settings;
        if !passthrough { settings.draw_flags &= !super::DRAW_PASSTHROUGH; }
        if let Some(display) = display { self.renderer.set_display(&self.gpu.device, &self.eyes, display); }
        let projection = views.map(|v| projection([v.fov.angle_left, v.fov.angle_right, v.fov.angle_up, v.fov.angle_down], settings.clip));
        if settings.realtime {
            self.renderer.prepare_realtime(realtime_document, scene, &self.gpu, &self.eyes, world, &views, settings, stop)?;
            if stop.load(Ordering::Relaxed) { return Ok(None); }
        } else {
            self.renderer.prepare(&self.gpu.device, scene, settings);
        }
        if settings.draw_flags & (1 << 4) != 0 {
            self.renderer.update_controllers(&self.session, &self.gpu, self.actions.controller_paths(), sample, settings);
        }
        let mut images = [0; 2];
        for (index, eye) in images.iter_mut().zip(&mut self.eyes) {
            *index = eye.chain.acquire_image()? as usize;
            eye.chain.wait_image(xr::Duration::INFINITE)?;
        }
        let rendered = self.renderer.frame(&self.gpu, &self.eyes, images, world, projection, sample, settings, preview.as_ref());
        for eye in &mut self.eyes { eye.chain.release_image()?; }
        rendered?;
        Ok(Some(views))
    }
}

impl Drop for Runtime {
    fn drop(&mut self) {
        self.passthrough.take();
        for eye in &mut self.eyes { eye.views.clear(); }
        let _ = self.gpu.device.poll(wgpu::PollType::wait_indefinitely());
    }
}

pub(super) fn from_xr(p: xr::Posef) -> Pose {
    Pose { position: Vec3::new(p.position.x, p.position.y, p.position.z),
        rotation: Quat::from_xyzw(p.orientation.x, p.orientation.y, p.orientation.z, p.orientation.w) }
}

pub(super) fn to_xr(p: Pose) -> xr::Posef {
    xr::Posef { position: xr::Vector3f { x: p.position.x, y: p.position.y, z: p.position.z },
        orientation: xr::Quaternionf { x: p.rotation.x, y: p.rotation.y, z: p.rotation.z, w: p.rotation.w } }
}
