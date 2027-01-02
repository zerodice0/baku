//! Local, disposable GPU lanes. Affinity is the author's private socket;
//! the machine-wide Permit bounds the number of warm replicas and retires
//! the LRU one when another document needs a lane. No public worker server.
#[cfg(feature = "farm")]
use crate::actor_support::CloudPermit;
use ba_commands::{
    HandlerRegistry, NativeEngine, SessionState,
    handlers::{config, gpu, jobs, render},
    render_executor::{
        Direct, Operation, Outcome, ROUTING, RenderExecutor, RenderWatch as Deadline, Scene, Task,
        cancelled_error, routing, staged_digest,
    },
};
use ba_core::{cycles_live::LiveRenderer, dom::render::RenderCache};
use ba_protocol::{
    BaConfig, CommandError, ErrorBody, ErrorCode, ProgressEvent, read_frame, write_frame,
};
use ba_spec::SpecRegistry;
use ba_supervisor::residency::memory;
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    collections::BTreeMap,
    process::{Child, Command, Stdio},
    sync::{Arc, atomic::Ordering},
    time::{Duration, Instant},
};

use ba_protocol::transport::Stream;
mod output;
mod parent;
mod stall;
#[cfg(any(target_os = "linux", target_os = "macos"))]
mod stream;
mod worker_log;
use output::Output;
use stall::{Clock, Watch};
const CANCEL_POLL_MS: i32 = 20;
const IDLE_POLL_MS: i32 = 100;
const REAP_GRACE: Duration = Duration::from_secs(4);
const REAP_POLL: Duration = Duration::from_millis(5);

#[derive(Clone, Serialize, Deserialize)]
struct Owner {
    session: String,
    lock: std::path::PathBuf,
    idle: Option<Duration>,
}

#[cfg(unix)]
use std::io;
#[cfg(windows)]
mod windows;
#[cfg(unix)]
use std::os::fd::{AsFd, AsRawFd, OwnedFd};
#[cfg(target_os = "linux")]
use std::os::unix::process::CommandExt;
#[cfg(windows)]
use windows::readable;

#[derive(Serialize, Deserialize)]
#[cfg_attr(not(feature = "farm"), serde(transparent))]
struct ExecuteContext {
    overrides: BTreeMap<String, Value>,
    // Per execution, never installed as a persistent session override.
    #[cfg(feature = "farm")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    permit: Option<CloudPermit>,
}

#[cfg(feature = "farm")]
fn cloud_task(task: &Task) -> bool {
    task.config.farm
        && (matches!(task.op, Operation::Sequence)
            || (matches!(task.op, Operation::Frame) && task.params["farm"] == true))
        && task.farm_job.is_none()
        && task.params["worker"].is_null()
}

#[derive(Serialize, Deserialize)]
enum Request {
    Start(Owner, String, u64),
    Reserve,
    Device(String),
    Execute(Box<Task>, ExecuteContext),
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    External(Box<Task>, ExecuteContext, Box<stream::Transfer>),
    Idle,
}

impl Request {
    fn execute(task: Task) -> Self {
        let context = ExecuteContext {
            overrides: config::session_overrides(),
            // NeedBase retries the same execution before any pixels were
            // requested. The replica takes the permit only at broker start.
            #[cfg(feature = "farm")]
            permit: CloudPermit::current().filter(|_| cloud_task(&task)),
        };
        Self::Execute(Box::new(task), context)
    }
}

#[derive(Serialize, Deserialize)]
enum Message {
    Heartbeat,
    Ready(Value),
    Status(Value),
    Progress(ProgressEvent, Option<Value>),
    /// Authoritative cache misses, replaced before a retry. Private wire;
    /// this can be sparse even when the public request has unit stride.
    FramePlan(Vec<i32>),
    NeedBase,
    Done(Value, Value),
    Rejected(ErrorBody, Value),
    Failed(ErrorBody),
}
fn failure(e: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::BlenderError, format!("GPU render worker: {e}"))
        .with_hint("The authoring scene is intact. Retry the render to start a fresh worker.")
}
fn remote(e: ErrorBody) -> CommandError {
    CommandError {
        code: e.code,
        message: e.message,
        details: e.details,
        fix_hint: e.fix_hint,
    }
}
#[cfg(unix)]
fn readable(s: &Stream, ms: i32) -> io::Result<bool> {
    let mut fd = libc::pollfd {
        fd: s.as_raw_fd(),
        events: libc::POLLIN,
        revents: 0,
    };
    // SAFETY: the stream outlives poll and the array has one element.
    let n = unsafe { libc::poll(&mut fd, 1, ms) };
    if n < 0 && io::Error::last_os_error().kind() != io::ErrorKind::Interrupted {
        return Err(io::Error::last_os_error());
    }
    Ok(n > 0)
}

struct Lane {
    child: Child,
    socket: Stream,
    #[cfg(windows)]
    _job: windows::Job,
    timeout: Duration,
    clock: Clock,
    /// Where this renderer's stderr goes ([`worker_log`]).
    log: Option<worker_log::Destination>,
}
impl Lane {
    fn start(logs: &Logs, runtime: &std::path::Path) -> Result<Self, CommandError> {
        let mut cmd = Command::new(std::env::current_exe().map_err(failure)?);
        cmd.env("BAKU_CONFIG", config::config_path())
            .env("BAKU_RUNTIME_DIR", runtime);
        cmd.arg("--render-worker")
            .env_remove("BAKU_TOKEN")
            .env_remove("BAKU_REQUIRE_CHECKPOINT")
            .stdout(Stdio::null());
        Self::spawn(cmd, Some(logs))
    }
    /// Spawn a renderer; with `logs` its stderr goes to a log of its own.
    fn spawn(mut cmd: Command, logs: Option<&Logs>) -> Result<Self, CommandError> {
        if logs.is_some() {
            cmd.stderr(Stdio::piped());
        }
        #[cfg(target_os = "linux")]
        {
            let parent = std::process::id();
            // SAFETY: the post-fork closure only makes async-signal-safe system calls.
            unsafe {
                cmd.pre_exec(move || {
                    if libc::prctl(libc::PR_SET_PDEATHSIG, libc::SIGKILL) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                    if libc::getppid() as u32 != parent {
                        return Err(io::ErrorKind::Interrupted.into());
                    }
                    Ok(())
                });
            }
        }
        #[cfg(unix)]
        let (mut child, socket) = {
            let (socket, peer) = ba_protocol::transport::pair().map_err(failure)?;
            let child = cmd
                .stdin(Stdio::from(OwnedFd::from(peer)))
                .spawn()
                .map_err(failure)?;
            (child, socket)
        };
        #[cfg(windows)]
        let (mut child, socket, job) = windows::spawn(&mut cmd).map_err(failure)?;
        let log = logs.and_then(|logs| {
            let pipe = child.stderr.take()?;
            Some(worker_log::capture(
                pipe,
                &logs.dir,
                &logs.session,
                child.id(),
            ))
        });
        Ok(Self {
            child,
            socket,
            #[cfg(windows)]
            _job: job,
            timeout: ba_protocol::silence_limit(),
            clock: Clock::wall(),
            log,
        })
    }
    /// The next answer. Heartbeats prove the process lives; with `watch` (a render) written
    /// frames must also keep coming, or the render is stalled and the renderer is stopped.
    fn receive(&mut self, mut watch: Option<&mut Watch>) -> Result<Message, CommandError> {
        let mut admission = gpu::RendererWait::default();
        let mut activity = Instant::now();
        loop {
            // The frame and transport watchdogs below run independently.
            if let Some(error) = stopped() {
                self.terminate();
                return Err(error);
            }
            if let Some(watch) = watch.as_deref()
                && watch.expired(self.clock.now())
            {
                let error = watch.stalled(self.clock.now(), self.child.id(), self.log.as_ref());
                crate::actor_support::log(&error.message);
                self.terminate();
                return Err(error);
            }
            if !readable(&self.socket, CANCEL_POLL_MS).map_err(failure)? {
                if activity.elapsed() < self.timeout {
                    continue;
                }
                self.terminate();
                let mut error =
                    CommandError::new(ErrorCode::Timeout, "GPU renderer stopped responding");
                if let Some(frame) = watch.as_deref().and_then(Watch::frame) {
                    error.message.push_str(&format!(" on frame {frame}"));
                    error = error.with_details(json!({"frame":frame}));
                }
                return Err(error);
            }
            let msg = read_frame(&mut self.socket)
                .map_err(failure)?
                .ok_or_else(|| failure("process exited before replying"))?;
            activity = Instant::now();
            match msg {
                Message::Heartbeat => self.clock.beat(),
                Message::Status(status) => gpu::renderer_state(status, Some(self.child.id())),
                Message::FramePlan(frames) => {
                    if let Some(watch) = watch.as_deref_mut() {
                        watch.plan(frames);
                    }
                }
                Message::Progress(e, queue) => {
                    if let Some(watch) = watch.as_deref_mut() {
                        watch.progress(
                            self.clock.now(),
                            &e,
                            queue.is_some() || e.stage == gpu::KERNEL_COMPILE,
                        );
                    }
                    admission.progress(&e.stage, queue);
                    if let Some(scope) = jobs::current_scope() {
                        if e.stage == "render" || e.stage == render::CACHE_HIT_STAGE {
                            scope.record_frame_stage(
                                e.frame,
                                e.frames_done,
                                e.total_frames,
                                e.progress,
                                &e.stage,
                            )
                        } else {
                            scope.record_progress(
                                e.frames_done,
                                e.total_frames,
                                e.progress,
                                &e.stage,
                            )
                        }
                    }
                }
                other => return Ok(other),
            }
        }
    }
    fn terminate(&mut self) {
        if let Err(e) = self.child.kill()
            && !matches!(self.child.try_wait(), Ok(Some(_)))
        {
            crate::actor_support::log(&format!("terminate renderer: {e}"));
        }
        if let Err(e) = self.child.wait() {
            crate::actor_support::log(&format!("reap renderer: {e}"))
        }
    }
    fn call(
        &mut self,
        req: Request,
        mut watch: Option<&mut Watch>,
    ) -> Result<Message, CommandError> {
        if let Some(watch) = watch.as_deref_mut() {
            watch.begin(self.clock.now());
        }
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        if let Request::External(_, _, transfer) = &req {
            let result = (|| {
                write_frame(&mut self.socket, &req).map_err(failure)?;
                transfer.send(&self.socket).map_err(failure)?;
                self.receive(watch)
            })();
            if result.is_err() {
                self.terminate();
            }
            return result;
        }
        write_frame(&mut self.socket, &req).map_err(failure)?;
        self.receive(watch)
    }
}
fn shutdown(s: &Stream, how: std::net::Shutdown) {
    if let Err(e) = s.shutdown(how)
        && e.kind() != std::io::ErrorKind::NotConnected
    {
        crate::actor_support::log(&format!("renderer shutdown: {e}"))
    }
}
impl Drop for Lane {
    fn drop(&mut self) {
        shutdown(&self.socket, std::net::Shutdown::Both);
        let deadline = Instant::now() + REAP_GRACE;
        loop {
            match self.child.try_wait() {
                Ok(Some(_)) => return,
                Ok(None) if Instant::now() < deadline => std::thread::sleep(REAP_POLL),
                Err(e) => {
                    crate::actor_support::log(&format!("renderer exit check: {e}"));
                    break;
                }
                _ => break,
            }
        }
        self.terminate()
    }
}

/// Where renderers' stderr logs go: the session's log directory.
struct Logs {
    dir: std::path::PathBuf,
    session: String,
}

thread_local! {
    static LOCAL_WORKER: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };
}

pub(crate) fn local_worker_active() -> bool {
    LOCAL_WORKER.get()
}

/// The stall deadline of a render in this process.
struct DirectWatch {
    watch: Watch,
    clock: Clock,
}

impl Deadline for DirectWatch {
    fn progress(&mut self, event: &ProgressEvent, queued: bool) {
        self.watch.progress(self.clock.now(), event, queued);
    }
    fn plan(&mut self, frames: Vec<i32>) {
        self.watch.plan(frames);
    }
    fn expired(&self, worker_pid: Option<u32>) -> Option<CommandError> {
        let now = self.clock.now();
        self.watch
            .expired(now)
            .then(|| self.watch.stalled(now, worker_pid.unwrap_or(0), None))
    }
}

/// What this process keeps to render Cycles itself ([`RenderExecutor::begin_direct`]): the
/// residency permit, the probed device and the warm ba-cycles-worker. Never held together
/// with a lane.
struct Lease {
    /// Tells this lease's watcher from a later one's.
    id: u64,
    permit: ba_supervisor::Permit,
    worker: std::path::PathBuf,
    /// The `config.cycles_device` that `probe` answered.
    requested: String,
    probe: WorkerProbe,
    info: Value,
    /// Of the render in flight or the last one, as a renderer process would report it.
    identity: Value,
    config: BaConfig,
    /// None while a render has it, and after the worker was stopped.
    live: Option<LiveRenderer>,
    cache: RenderCache,
    working: bool,
    advertised: bool,
    last: Instant,
    render_data: Option<ba_supervisor::gpu_slot::IdleHolder>,
    pressure_read: Instant,
}

impl Lease {
    fn status(&self) -> Value {
        let mut state = self.info.clone();
        state["cycles_device"] = json!(self.probe.device);
        let kernels = render::cycles_kernels_state();
        if kernels != "none" {
            state["cycles_kernels"] = json!(kernels);
        }
        let released = gpu::last_release();
        if !released.is_null() {
            state["released"] = released;
        }
        if let Some(mib) = gpu::process_vram_mib() {
            state["vram_mib"] = json!(mib);
        }
        state
    }
    fn pid(&self) -> Option<u32> {
        self.live.as_ref().and_then(LiveRenderer::worker_pid)
    }
    fn publish(&self) {
        let pid = self.pid();
        gpu::renderer_state(self.status(), pid);
        gpu::direct_worker(pid);
    }
    /// Like [`Replica::release_under_pressure`]: an idle worker gives its memory back.
    fn release_under_pressure(&mut self, idle: Duration) {
        if self.live.is_none() {
            self.render_data = None;
            return;
        }
        let Some((missing, vram)) = release_due(
            &self.config,
            idle,
            &mut self.render_data,
            &mut self.pressure_read,
        ) else {
            return;
        };
        let before = gpu::process_vram_mib();
        let started = Instant::now();
        self.live = None;
        gpu::direct_worker(None);
        released(before, started, missing, vram);
        self.render_data = None;
        self.publish();
    }
    /// The idle policy a renderer process applies to itself. False when the lease is to be
    /// given up.
    fn idle_tick(&mut self, owner_idle: Option<Duration>) -> bool {
        if self.working {
            return true;
        }
        let idle = self.last.elapsed();
        if !self.advertised
            && (idle >= Duration::from_millis(IDLE_POLL_MS as u64) || self.permit.contended())
        {
            self.permit.idle(true);
            self.advertised = true;
        }
        let limit = owner_idle
            .unwrap_or_else(|| Duration::from_secs(self.config.idle_shutdown_secs));
        if self.permit.requested()
            || (!limit.is_zero() && idle >= limit)
            || retire_for_memory(|| {
                if !self.advertised {
                    self.permit.idle(true);
                    self.advertised = true;
                }
                self.permit.oldest_idle(self.config.max_gpu_sessions)
            })
        {
            return false;
        }
        self.release_under_pressure(idle);
        true
    }
}

/// The lease of a session, shared with the thread that watches it while idle.
type DirectSlot = Arc<std::sync::Mutex<Option<Lease>>>;

fn locked(slot: &DirectSlot) -> std::sync::MutexGuard<'_, Option<Lease>> {
    slot.lock().unwrap_or_else(|e| e.into_inner())
}

/// Stop the worker and give the permit up.
fn release_lease(slot: &mut Option<Lease>) {
    let Some(lease) = slot.take() else { return };
    let device = lease.requested.clone();
    drop(lease);
    gpu::direct_worker(None);
    gpu::renderer_state(
        json!({"enabled":true,"backend":"lazy","cycles_device":device}),
        None,
    );
}

/// Apply the idle policy of lease `id` on a thread of its own: like a renderer process, it
/// must give the permit and its memory back while the author is busy with a long command.
fn watch_lease(slot: &DirectSlot, id: u64, owner_idle: Option<Duration>) -> std::io::Result<()> {
    let slot = Arc::downgrade(slot);
    std::thread::Builder::new()
        .name("direct-lease".into())
        .spawn(move || {
            loop {
                std::thread::sleep(Duration::from_millis(IDLE_POLL_MS as u64));
                let Some(slot) = slot.upgrade() else { break };
                // The author holds the lock only while it starts or ends a render.
                let Ok(mut lease) = slot.try_lock() else {
                    continue;
                };
                let Some(current) = lease.as_mut().filter(|lease| lease.id == id) else {
                    break;
                };
                if !current.idle_tick(owner_idle) {
                    release_lease(&mut lease);
                    break;
                }
            }
        })?;
    Ok(())
}

pub struct Local {
    runtime: std::path::PathBuf,
    owner: Owner,
    lane: Option<Lane>,
    direct: DirectSlot,
    /// Leases taken so far.
    leases: u64,
    cycles: String,
    working: bool,
    /// The identity the last renderer that ran a task reported; kept when its lane retires.
    identity: Option<Value>,
    logs: Logs,
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    pending: Option<stream::Transfer>,
}

impl Local {
    pub fn new(opts: &crate::ServerOptions) -> Self {
        Self {
            runtime: opts.runtime_root.clone(),
            owner: Owner {
                session: opts.session_id.clone(),
                lock: ba_supervisor::life_lock_path(&opts.runtime_root, &opts.session_id),
                idle: opts.idle_shutdown,
            },
            lane: None,
            direct: DirectSlot::default(),
            leases: 0,
            cycles: String::new(),
            working: false,
            identity: None,
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            pending: None,
            logs: Logs {
                dir: ba_supervisor::logs_dir(&opts.runtime_root),
                session: opts.session_id.clone(),
            },
        }
    }
    fn retire(&mut self) {
        self.lane = None;
        LOCAL_WORKER.set(false);
        self.working = false;
        gpu::renderer_state(
            json!({"enabled":true,"backend":"lazy","cycles_device":self.cycles}),
            None,
        );
    }
    fn broken(&mut self, why: &str) -> CommandError {
        self.retire();
        failure(why)
    }
    fn send(
        &mut self,
        request: Request,
        watch: Option<&mut Watch>,
    ) -> Result<Message, CommandError> {
        let Some(lane) = self.lane.as_mut() else {
            return Err(failure("lane not reserved"));
        };
        match lane.call(request, watch) {
            // An answered error is not a broken connection, unless macOS Metal
            // reset the GPU command buffer (ImpactingInteractivity / InnocentVictim)
            // and left this worker's Cycles Metal device wedged.
            Ok(Message::Failed(e)) => {
                if render::metal_watchdog::is_metal_watchdog_body(&e) {
                    if let Some(lane) = self.lane.as_mut() {
                        lane.terminate();
                    }
                    self.retire();
                }
                Err(remote(e))
            }
            Ok(msg) => Ok(msg),
            Err(e) => {
                self.retire();
                Err(e)
            }
        }
    }
    fn status(&self, state: Value) {
        gpu::renderer_state(state, self.lane.as_ref().map(|l| l.child.id()))
    }
    /// Give up rendering in this process: the permit, and the worker with it.
    fn release_direct(&mut self) {
        release_lease(&mut locked(&self.direct));
        if self.lane.is_none() {
            LOCAL_WORKER.set(false);
        }
    }
    fn lease_direct(
        &mut self,
        author: &NativeEngine,
        config: &BaConfig,
        frames: Option<(i32, i32)>,
    ) -> Result<Direct, CommandError> {
        let shared = self.direct.clone();
        let mut slot = locked(&shared);
        if slot
            .as_ref()
            .is_some_and(|d| d.advertised && d.permit.requested())
        {
            // A producer queued for the permit goes first.
            release_lease(&mut slot);
        }
        let lease = match slot.take() {
            Some(lease) => slot.insert(lease),
            None => {
                let permit = ba_supervisor::Permit::acquire_renderer(
                    config.max_gpu_sessions,
                    &ba_supervisor::gpu_slot_prefix(config),
                    // No second copy of the scene is loaded beside the author's.
                    0,
                    &|| stopped().is_some(),
                )
                .map_err(|message| stopped().unwrap_or_else(|| admission_error(message)))?;
                let worker = crate::cycles_runtime().map_err(gpu_unavailable)?.worker;
                let probe = probe_worker_for_device(&worker, &config.cycles_device)?;
                self.leases += 1;
                watch_lease(&shared, self.leases, self.owner.idle).map_err(failure)?;
                LOCAL_WORKER.set(true);
                slot.insert(Lease {
                    id: self.leases,
                    permit,
                    worker,
                    requested: config.cycles_device.clone(),
                    probe,
                    info: Value::Null,
                    identity: Value::Null,
                    config: config.clone(),
                    live: None,
                    cache: RenderCache::default(),
                    working: false,
                    advertised: false,
                    last: Instant::now(),
                    render_data: None,
                    pressure_read: Instant::now(),
                })
            }
        };
        // An error below leaves the lease idle, its worker stopped.
        lease.last = Instant::now();
        if lease.requested != config.cycles_device {
            lease.probe = probe_worker_for_device(&lease.worker, &config.cycles_device)?;
            lease.requested = config.cycles_device.clone();
        }
        if lease.advertised {
            lease.permit.idle(false);
            lease.advertised = false;
        }
        lease.config = config.clone();
        let mut engine = author
            .render_candidate(&mut lease.cache)
            .map_err(failure)?;
        engine.set_gpu_enabled(true);
        let device = &lease.probe.device;
        render::activate_cycles_device(&mut engine, device).map_err(|err| {
            gpu_unavailable(format!("Cycles device '{device}' was rejected: {err}"))
        })?;
        lease.info = build_gpu_info(&engine, &lease.probe)?;
        // Taken without the worker, as a renderer process reports it.
        lease.identity = identity_of(&engine);
        lease.publish();
        engine.set_live_renderer(lease.live.take());
        lease.working = true;
        let clock = Clock::wall();
        let mut watch = Watch::new(Duration::from_secs(config.render_stall_secs), frames);
        watch.begin(clock.now());
        Ok(Direct {
            engine,
            watch: Box::new(DirectWatch { watch, clock }),
        })
    }
}

impl Drop for Local {
    fn drop(&mut self) {
        if self.lane.is_some() || locked(&self.direct).is_some() {
            LOCAL_WORKER.set(false);
        }
        release_lease(&mut locked(&self.direct));
    }
}

impl RenderExecutor for Local {
    fn reset(&mut self) {
        self.release_direct();
        if self.lane.is_some() {
            self.retire();
        }
    }

    fn begin_direct(
        &mut self,
        author: &NativeEngine,
        config: &BaConfig,
        frames: Option<(i32, i32)>,
    ) -> Result<Option<Direct>, CommandError> {
        // Collect a lane that retired on its own.
        if self.lane.is_some() && !self.working {
            self.tick();
        }
        // A warm renderer process is reused; a CPU device renders through one.
        if self.lane.is_some() || config.cycles_device.trim().eq_ignore_ascii_case("CPU") {
            return Ok(None);
        }
        self.cycles = config.cycles_device.clone();
        match self.lease_direct(author, config, frames) {
            Ok(direct) => Ok(Some(direct)),
            Err(err) => {
                if err.code == ErrorCode::InvalidState {
                    self.release_direct();
                    gpu::renderer_state(
                        json!({"enabled":false,"backend":"NONE","cycles_device":"CPU","reason":err.message}),
                        None,
                    );
                }
                Err(err)
            }
        }
    }

    fn end_direct(&mut self, mut engine: NativeEngine, keep_worker: bool) {
        let live = engine.take_live_renderer();
        drop(engine);
        if let Some(lease) = locked(&self.direct).as_mut() {
            lease.live = live.filter(|live| keep_worker && !live.is_closed());
            lease.working = false;
            lease.last = Instant::now();
            if keep_worker {
                self.identity = Some(lease.identity.clone());
            }
            lease.publish();
        }
        crate::actor_support::trim_heap();
    }

    fn reserve(&mut self, config: &BaConfig) -> Result<bool, CommandError> {
        // The lane takes the permit and the device over.
        self.release_direct();
        self.cycles = config.cycles_device.clone();
        if !self.working {
            self.tick()
        }
        if let Some(lane) = &mut self.lane {
            // Idle eviction can race the handshake. No render has been
            // submitted; only a lost reservation may reconnect.
            match lane.call(Request::Reserve, None) {
                Ok(Message::Ready(status)) => {
                    self.working = true;
                    self.status(status);
                    return Ok(true);
                }
                Ok(Message::Failed(err)) => return Err(remote(err)),
                Ok(_) => return Err(self.broken("unexpected reservation reply")),
                Err(e) if matches!(e.code, ErrorCode::JobCancelled | ErrorCode::Timeout) => {
                    self.retire();
                    return Err(e);
                }
                Err(_) => self.retire(),
            }
        }
        let mut lane = Lane::start(&self.logs, &self.runtime)?;
        match lane.call(
            Request::Start(
                self.owner.clone(),
                config.cycles_device.clone(),
                memory::rss().unwrap_or(0),
            ),
            None,
        )? {
            Message::Ready(status) => {
                self.lane = Some(lane);
                LOCAL_WORKER.set(true);
                self.working = true;
                self.status(status);
                Ok(false)
            }
            Message::Failed(err) => {
                if err.code == ErrorCode::InvalidState {
                    gpu::renderer_state(
                        json!({"enabled":false,"backend":"NONE","cycles_device":"CPU","reason":err.message}),
                        None,
                    );
                }
                Err(remote(err))
            }
            _ => Err(failure("unexpected renderer greeting")),
        }
    }
    fn configure(&mut self, device: &str) -> Result<(), CommandError> {
        // Configuration never leases a renderer. Validate on the running
        // device if there is one, otherwise resolve the preference at boot.
        // A reserved lane must stay reserved across a preflight override.
        if !self.working {
            self.tick();
        }
        if self.lane.is_none() {
            let mut slot = locked(&self.direct);
            if !matches!(device, "AUTO" | "CPU") {
                let Some(lease) = slot.as_mut() else {
                    return Err(CommandError::new(ErrorCode::InvalidState,format!("No running renderer to verify Cycles backend '{device}'"))
                        .with_hint("Warm it with session.ping init_gpu:true first, or use apply_engine:false without persist to store only a session preference."));
                };
                lease.probe = probe_worker_for_device(&lease.worker, device)?;
                lease.requested = device.to_owned();
                self.cycles = device.to_owned();
                lease.publish();
                return Ok(());
            }
            self.cycles = device.to_owned();
            let pid = slot.as_ref().and_then(Lease::pid);
            gpu::renderer_state(
                json!({"enabled":true,"backend":"lazy","cycles_device":device}),
                pid,
            );
            return Ok(());
        }
        self.working = true;
        match self.send(Request::Device(device.into()), None)? {
            Message::Ready(status) => {
                self.status(status);
                self.cycles = device.into();
                Ok(())
            }
            _ => Err(self.broken("unexpected device reply")),
        }
    }
    fn execute(&mut self, task: Task) -> Result<Outcome, CommandError> {
        let mut watch = matches!(
            task.op,
            Operation::Frame | Operation::Preview | Operation::Sequence | Operation::Sheet
        )
        .then(|| {
            Watch::new(
                Duration::from_secs(task.config.render_stall_secs),
                task.frames,
            )
        });
        #[cfg(feature = "farm")]
        let publishing = task.config.farm && matches!(task.op, Operation::Sequence);
        let request = Request::execute(task);
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let request = match (request, self.pending.take()) {
            (Request::Execute(task, overrides), Some(frame)) => {
                Request::External(task, overrides, Box::new(frame))
            }
            (request, _) => request,
        };
        let result = self.send(request, watch.as_mut());
        // send retires and reaps a broken child before returning. Finish
        // its transaction before the caller observes failure/cancellation.
        #[cfg(feature = "farm")]
        if publishing && result.is_err() && self.lane.is_none() {
            ba_supervisor::farm::publication::recover(&ba_protocol::platform::runtime_dir())
                .map_err(|e| failure(format!("recovering farm publication: {e}")))?;
        }
        match result? {
            Message::Done(value, status) => {
                self.identity = Some(status["identity"].clone());
                self.status(status);
                Ok(Outcome::Rendered(value))
            }
            Message::Rejected(e, status) => {
                self.status(status);
                Ok(Outcome::Rejected(remote(e)))
            }
            Message::NeedBase => Ok(Outcome::NeedBase),
            _ => Err(self.broken("unexpected render reply")),
        }
    }
    fn identity(&self) -> Option<Value> {
        self.identity.clone()
    }
    fn tick(&mut self) {
        let Some(lane) = self.lane.as_mut() else {
            if let Ok(mut slot) = self.direct.try_lock() {
                match slot.as_mut() {
                    // The watcher gave the lease up.
                    None => LOCAL_WORKER.set(false),
                    // As for a lane, a tick ends the work: a render that unwound
                    // never returned its engine.
                    Some(lease) => {
                        if std::mem::take(&mut lease.working) {
                            lease.last = Instant::now();
                        }
                    }
                }
            }
            return;
        };
        if std::mem::take(&mut self.working)
            && write_frame(&mut lane.socket, &Request::Idle).is_err()
        {
            return self.retire();
        }
        if !matches!(lane.child.try_wait(), Ok(None)) {
            return self.retire();
        }
        loop {
            match readable(&lane.socket, 0) {
                Ok(false) => break,
                Err(e) => {
                    crate::actor_support::log(&format!("renderer poll: {e}"));
                    return self.retire();
                }
                Ok(true) => match read_frame(&mut lane.socket) {
                    Ok(Some(Message::Status(state))) => {
                        gpu::renderer_state(state, Some(lane.child.id()))
                    }
                    _ => return self.retire(),
                },
            }
        }
    }
}

/// Render-worker callback opcodes matching `ba_eng_install_hooks`.
const RENDER_CB_CALL: u32 = 1;
const RENDER_CB_TICK: u32 = 2;
const RENDER_CB_SHUTDOWN: u32 = 3;

/// Sub-modes for `RENDER_CB_CALL` (`op = 1`).
const RENDER_MODE_ENSURE_SEND: u8 = 0;
const RENDER_MODE_SEND_ONLY: u8 = 1;
const RENDER_MODE_RECV_ONE: u8 = 2;
const RENDER_MODE_KILL_REAP: u8 = 3;
const RENDER_MODE_IS_ALIVE: u8 = 4;

fn encode_be_frame<T: Serialize>(value: &T) -> Result<Vec<u8>, CommandError> {
    let mut buf = Vec::new();
    write_frame(&mut buf, value).map_err(failure)?;
    Ok(buf)
}

fn push_lp_u32(out: &mut Vec<u8>, bytes: &[u8]) {
    let len = u32::try_from(bytes.len()).unwrap_or(u32::MAX);
    out.extend_from_slice(&len.to_le_bytes());
    out.extend_from_slice(&bytes[..len as usize]);
}

/// Stateless-process `RenderExecutor` that delegates `--render-worker` child
/// spawn, socketpair IPC, polling, idle-release, and reaping to the Blood-owned
/// `render_cb` installed via `ba_eng_install_hooks`.
///
/// Blood never parses any frame payload: all `Request` and `Message` frames are
/// opaque 4-byte-big-endian-length-prefixed byte blobs.
pub(crate) struct CallbackExecutor {
    cb: crate::engine_ops::HookCb,
    ctx: u64,
    runtime: std::path::PathBuf,
    owner: Owner,
    cycles: String,
    working: bool,
    alive_pid: Option<u32>,
    identity: Option<Value>,
    timeout: Duration,
    clock: Clock,
}

impl CallbackExecutor {
    pub(crate) fn new(
        opts: &crate::ServerOptions,
        cb: crate::engine_ops::HookCb,
        ctx: u64,
    ) -> Self {
        Self {
            cb,
            ctx,
            runtime: opts.runtime_root.clone(),
            owner: Owner {
                session: opts.session_id.clone(),
                lock: ba_supervisor::life_lock_path(&opts.runtime_root, &opts.session_id),
                idle: opts.idle_shutdown,
            },
            cycles: String::new(),
            working: false,
            alive_pid: None,
            identity: None,
            timeout: ba_protocol::silence_limit(),
            clock: Clock::wall(),
        }
    }

    fn invoke(&self, op: u32, payload: &[u8]) -> (i32, Vec<u8>) {
        crate::engine_ops::invoke_hook(self.cb, self.ctx, op, payload)
    }

    fn kill_reap(&mut self) {
        let _ = self.invoke(RENDER_CB_CALL, &[RENDER_MODE_KILL_REAP]);
        self.alive_pid = None;
        self.working = false;
    }

    fn retire(&mut self) {
        let _ = self.invoke(RENDER_CB_SHUTDOWN, &[]);
        self.alive_pid = None;
        self.working = false;
        gpu::renderer_state(
            json!({"enabled":true,"backend":"lazy","cycles_device":self.cycles}),
            None,
        );
    }

    fn broken(&mut self, why: &str) -> CommandError {
        self.retire();
        failure(why)
    }

    fn is_alive(&mut self) -> bool {
        let (rc, out) = self.invoke(RENDER_CB_CALL, &[RENDER_MODE_IS_ALIVE]);
        if rc == 1 {
            if out.len() >= 4 {
                self.alive_pid = Some(u32::from_le_bytes(out[0..4].try_into().unwrap()));
            }
            true
        } else {
            self.alive_pid = None;
            false
        }
    }

    /// Returns `Ok(None)` when `rc == 2` (write to a previously-live idle worker
    /// failed and Blood already shut down/reaped it; caller may retry once).
    fn ensure_send(
        &mut self,
        start_frame: &[u8],
        req_frame: &[u8],
    ) -> Result<Option<(bool, u32)>, CommandError> {
        let cfg_path = config::config_path();
        let cfg_s = cfg_path.to_string_lossy();
        let rt_s = self.runtime.to_string_lossy();
        let mut buf = Vec::with_capacity(
            1 + 16 + cfg_s.len() + rt_s.len() + start_frame.len() + req_frame.len(),
        );
        buf.push(RENDER_MODE_ENSURE_SEND);
        push_lp_u32(&mut buf, cfg_s.as_bytes());
        push_lp_u32(&mut buf, rt_s.as_bytes());
        push_lp_u32(&mut buf, start_frame);
        push_lp_u32(&mut buf, req_frame);
        let (rc, out) = self.invoke(RENDER_CB_CALL, &buf);
        if rc == 2 {
            self.alive_pid = None;
            self.working = false;
            return Ok(None);
        }
        if rc != 0 {
            let msg = String::from_utf8_lossy(&out);
            return Err(failure(if msg.is_empty() {
                format!("render_cb ensure_send failed (rc={rc})")
            } else {
                msg.into_owned()
            }));
        }
        let spawned = out.first().copied().unwrap_or(0) != 0;
        let pid = if out.len() >= 5 {
            u32::from_le_bytes(out[1..5].try_into().unwrap())
        } else {
            0
        };
        self.alive_pid = (pid != 0).then_some(pid);
        Ok(Some((spawned, pid)))
    }

    fn send_only(&mut self, req_frame: &[u8]) -> Result<u32, CommandError> {
        let mut buf = Vec::with_capacity(1 + 4 + req_frame.len());
        buf.push(RENDER_MODE_SEND_ONLY);
        push_lp_u32(&mut buf, req_frame);
        let (rc, out) = self.invoke(RENDER_CB_CALL, &buf);
        if rc == 2 {
            self.alive_pid = None;
            return Err(failure("lane not reserved"));
        }
        if rc != 0 {
            let msg = String::from_utf8_lossy(&out);
            return Err(failure(if msg.is_empty() {
                format!("render_cb send_only failed (rc={rc})")
            } else {
                msg.into_owned()
            }));
        }
        let pid = if out.len() >= 5 {
            u32::from_le_bytes(out[1..5].try_into().unwrap())
        } else {
            self.alive_pid.unwrap_or(0)
        };
        self.alive_pid = (pid != 0).then_some(pid);
        Ok(pid)
    }

    fn recv_one(&mut self, poll_ms: u32) -> Result<Option<(u32, Message)>, CommandError> {
        let mut buf = [0u8; 5];
        buf[0] = RENDER_MODE_RECV_ONE;
        buf[1..5].copy_from_slice(&poll_ms.to_le_bytes());
        let (rc, out) = self.invoke(RENDER_CB_CALL, &buf);
        match rc {
            0 => {
                if out.len() < 4 {
                    return Err(failure("truncated render_cb recv_one reply"));
                }
                let pid = u32::from_le_bytes(out[0..4].try_into().unwrap());
                if pid != 0 {
                    self.alive_pid = Some(pid);
                }
                let msg: Message = serde_json::from_slice(&out[4..]).map_err(failure)?;
                Ok(Some((pid, msg)))
            }
            1 => Ok(None),
            2 => {
                self.alive_pid = None;
                Err(failure("process exited before replying"))
            }
            _ => {
                let msg = String::from_utf8_lossy(&out);
                Err(failure(if msg.is_empty() {
                    format!("render_cb recv_one failed (rc={rc})")
                } else {
                    msg.into_owned()
                }))
            }
        }
    }

    fn receive(&mut self, mut watch: Option<&mut Watch>) -> Result<Message, CommandError> {
        let mut admission = gpu::RendererWait::default();
        let mut activity = Instant::now();
        loop {
            if jobs::is_cancelled() {
                self.kill_reap();
                return Err(cancelled_error(jobs::stopping()));
            }
            if let Some(watch) = watch.as_deref()
                && watch.expired(self.clock.now())
            {
                let pid = self.alive_pid.unwrap_or(0);
                let error = watch.stalled(self.clock.now(), pid, None);
                crate::actor_support::log(&error.message);
                self.kill_reap();
                return Err(error);
            }
            let Some((pid, msg)) = self.recv_one(CANCEL_POLL_MS as u32)? else {
                if activity.elapsed() < self.timeout {
                    continue;
                }
                self.kill_reap();
                let mut error =
                    CommandError::new(ErrorCode::Timeout, "GPU renderer stopped responding");
                if let Some(frame) = watch.as_deref().and_then(Watch::frame) {
                    error.message.push_str(&format!(" on frame {frame}"));
                    error = error.with_details(json!({"frame":frame}));
                }
                return Err(error);
            };
            activity = Instant::now();
            match msg {
                Message::Heartbeat => self.clock.beat(),
                Message::Status(status) => {
                    gpu::renderer_state(status, (pid != 0).then_some(pid));
                }
                Message::FramePlan(frames) => {
                    if let Some(watch) = watch.as_deref_mut() {
                        watch.plan(frames);
                    }
                }
                Message::Progress(e, queue) => {
                    if let Some(watch) = watch.as_deref_mut() {
                        watch.progress(
                            self.clock.now(),
                            &e,
                            queue.is_some() || e.stage == gpu::KERNEL_COMPILE,
                        );
                    }
                    admission.progress(&e.stage, queue);
                    if let Some(scope) = jobs::current_scope() {
                        if e.stage == "render" || e.stage == render::CACHE_HIT_STAGE {
                            scope.record_frame_stage(
                                e.frame,
                                e.frames_done,
                                e.total_frames,
                                e.progress,
                                &e.stage,
                            );
                        } else {
                            scope.record_progress(
                                e.frames_done,
                                e.total_frames,
                                e.progress,
                                &e.stage,
                            );
                        }
                    }
                }
                other => return Ok(other),
            }
        }
    }

    fn send(
        &mut self,
        request: Request,
        mut watch: Option<&mut Watch>,
    ) -> Result<Message, CommandError> {
        if let Some(watch) = watch.as_deref_mut() {
            watch.begin(self.clock.now());
        }
        let frame = encode_be_frame(&request)?;
        let res = self.send_only(&frame).and_then(|_| self.receive(watch));
        match res {
            Ok(Message::Failed(e)) => {
                if render::metal_watchdog::is_metal_watchdog_body(&e) {
                    self.kill_reap();
                    self.retire();
                }
                Err(remote(e))
            }
            Ok(msg) => Ok(msg),
            Err(e) => {
                self.retire();
                Err(e)
            }
        }
    }

    fn status(&self, state: Value) {
        gpu::renderer_state(state, self.alive_pid);
    }
}

impl Drop for CallbackExecutor {
    fn drop(&mut self) {
        let _ = self.invoke(RENDER_CB_SHUTDOWN, &[]);
    }
}

impl RenderExecutor for CallbackExecutor {
    fn reset(&mut self) {
        if self.alive_pid.is_some() || self.is_alive() {
            self.retire();
        }
    }

    fn reserve(&mut self, config: &BaConfig) -> Result<bool, CommandError> {
        self.cycles = config.cycles_device.clone();
        if !self.working {
            self.tick();
        }
        let start_frame = encode_be_frame(&Request::Start(
            self.owner.clone(),
            config.cycles_device.clone(),
            memory::rss().unwrap_or(0),
        ))?;
        let reserve_frame = encode_be_frame(&Request::Reserve)?;
        let (spawned, _pid) = match self.ensure_send(&start_frame, &reserve_frame)? {
            Some(pair) => pair,
            None => {
                // Previously-live worker exited while idle; spawn a fresh worker once.
                self.ensure_send(&start_frame, &[])?
                    .ok_or_else(|| failure("process exited while idle"))?
            }
        };
        if !spawned {
            match self.receive(None) {
                Ok(Message::Ready(status)) => {
                    self.working = true;
                    self.status(status);
                    return Ok(true);
                }
                Ok(Message::Failed(err)) => return Err(remote(err)),
                Ok(_) => return Err(self.broken("unexpected reservation reply")),
                Err(e) if matches!(e.code, ErrorCode::JobCancelled | ErrorCode::Timeout) => {
                    self.retire();
                    return Err(e);
                }
                Err(_) => {
                    // Idle eviction raced the handshake; spawn a fresh worker once.
                    self.retire();
                    self.ensure_send(&start_frame, &[])?
                        .ok_or_else(|| failure("process exited while idle"))?;
                }
            }
        }
        let greeting = match self.receive(None) {
            Ok(msg) => msg,
            Err(e) => {
                self.retire();
                return Err(e);
            }
        };
        match greeting {
            Message::Ready(status) => {
                self.working = true;
                self.status(status);
                Ok(false)
            }
            Message::Failed(err) => {
                if err.code == ErrorCode::InvalidState {
                    gpu::renderer_state(
                        json!({"enabled":false,"backend":"NONE","cycles_device":"CPU","reason":err.message}),
                        None,
                    );
                    let _ = self.invoke(RENDER_CB_SHUTDOWN, &[]);
                    self.alive_pid = None;
                    self.working = false;
                } else {
                    self.retire();
                }
                Err(remote(err))
            }
            _ => Err(self.broken("unexpected renderer greeting")),
        }
    }

    fn configure(&mut self, device: &str) -> Result<(), CommandError> {
        if !self.working {
            self.tick();
        }
        if !self.is_alive() {
            if !matches!(device, "AUTO" | "CPU") {
                return Err(CommandError::new(
                    ErrorCode::InvalidState,
                    format!("No running renderer to verify Cycles backend '{device}'"),
                )
                .with_hint("Warm it with session.ping init_gpu:true first, or use apply_engine:false without persist to store only a session preference."));
            }
            self.cycles = device.to_owned();
            gpu::renderer_state(
                json!({"enabled":true,"backend":"lazy","cycles_device":device}),
                None,
            );
            return Ok(());
        }
        self.working = true;
        match self.send(Request::Device(device.into()), None)? {
            Message::Ready(status) => {
                self.status(status);
                self.cycles = device.into();
                Ok(())
            }
            _ => Err(self.broken("unexpected device reply")),
        }
    }

    fn execute(&mut self, task: Task) -> Result<Outcome, CommandError> {
        let mut watch = matches!(
            task.op,
            Operation::Frame | Operation::Preview | Operation::Sequence | Operation::Sheet
        )
        .then(|| {
            Watch::new(
                Duration::from_secs(task.config.render_stall_secs),
                task.frames,
            )
        });
        #[cfg(feature = "farm")]
        let publishing = task.config.farm && matches!(task.op, Operation::Sequence);
        let request = Request::execute(task);
        let result = self.send(request, watch.as_mut());
        #[cfg(feature = "farm")]
        if publishing && result.is_err() && self.alive_pid.is_none() {
            ba_supervisor::farm::publication::recover(&ba_protocol::platform::runtime_dir())
                .map_err(|e| failure(format!("recovering farm publication: {e}")))?;
        }
        match result? {
            Message::Done(value, status) => {
                self.identity = Some(status["identity"].clone());
                self.status(status);
                Ok(Outcome::Rendered(value))
            }
            Message::Rejected(e, status) => {
                self.status(status);
                Ok(Outcome::Rejected(remote(e)))
            }
            Message::NeedBase => Ok(Outcome::NeedBase),
            _ => Err(self.broken("unexpected render reply")),
        }
    }

    fn identity(&self) -> Option<Value> {
        self.identity.clone()
    }

    fn tick(&mut self) {
        let mut payload = Vec::new();
        if std::mem::take(&mut self.working) {
            match encode_be_frame(&Request::Idle) {
                Ok(frame) => push_lp_u32(&mut payload, &frame),
                Err(_) => return self.retire(),
            }
        } else {
            push_lp_u32(&mut payload, &[]);
        }
        let (rc, _) = self.invoke(RENDER_CB_TICK, &payload);
        if rc != 1 {
            if self.alive_pid.is_some() {
                self.alive_pid = None;
                gpu::renderer_state(
                    json!({"enabled":true,"backend":"lazy","cycles_device":self.cycles}),
                    None,
                );
            }
            return;
        }
        loop {
            match self.recv_one(0) {
                Ok(None) => break,
                Ok(Some((pid, Message::Status(state)))) => {
                    gpu::renderer_state(state, (pid != 0).then_some(pid));
                }
                _ => return self.retire(),
            }
        }
    }
}

struct Replica {
    #[cfg(any(target_os = "linux", target_os = "macos"))]
    external: Option<Box<stream::Transfer>>,
    worker: std::path::PathBuf,
    engine: NativeEngine,
    commands: HandlerRegistry,
    specs: SpecRegistry,
    state: SessionState,
    config: BaConfig,
    revision: Option<u64>,
    changed: Option<usize>,
    render_data: Option<ba_supervisor::gpu_slot::IdleHolder>,
    pressure_read: Instant,
    /// [`render::renderer_identity`], refreshed when the Cycles device changes; an error is
    /// carried as {"error"} so a recipe refuses to key on it.
    identity: Value,
}
fn identity_of(engine: &NativeEngine) -> Value {
    render::renderer_identity(engine).unwrap_or_else(|error| {
        crate::actor_support::log(&format!("renderer identity: {error}"));
        json!({ "error": error })
    })
}
impl Replica {
    fn status(&self) -> Value {
        let mut info = gpu::state(true, false);
        info["identity"] = self.identity.clone();
        if let Some(revision) = self.revision {
            info["mirror"] = json!({"revision":revision,"changed_ids":self.changed});
        }
        info
    }

    /// After the author sends Idle, the oldest replica surrenders caches for
    /// a blocked GPU request, or after three quiet seconds near the system
    /// RAM floor. Back-to-back stills keep their data.
    fn release_under_pressure(&mut self, idle: Duration) {
        if !gpu::holds_render_data() {
            self.render_data = None;
            return;
        }
        let Some((missing, vram)) = release_due(
            &self.config,
            idle,
            &mut self.render_data,
            &mut self.pressure_read,
        ) else {
            return;
        };
        let before = gpu::process_vram_mib();
        let started = Instant::now();
        match self.engine.gpu_release() {
            Ok(()) => {
                released(before, started, missing, vram);
                self.render_data = None;
            }
            Err(error) => crate::actor_support::log(&format!("could not release GPU render data: {error}")),
        }
    }

    fn set_device(&mut self, device: &str) -> Result<(), CommandError> {
        if device != "AUTO" && render::last_cycles_device().as_deref() == Some(device) {
            self.config.cycles_device = device.to_owned();
            return Ok(());
        }
        let probe = probe_configured_device(&self.worker, device)?;
        let target = probe.as_ref().map_or("CPU", |probe| probe.device.as_str());
        render::activate_cycles_device(&mut self.engine, target).map_err(|e| {
            gpu_unavailable(format!("Cycles device '{device}' was rejected: {e}")).with_hint(
                "Use AUTO or CPU, or apply_engine: false to store the preference without activating it.",
            )
        })?;
        if let Some(probe) = &probe {
            gpu::remember_info(&build_gpu_info(&self.engine, probe)?);
        }
        self.config.cycles_device = device.to_owned();
        self.identity = identity_of(&self.engine);
        Ok(())
    }

    fn render(&mut self, task: Task) -> Result<Message, CommandError> {
        #[cfg(feature = "farm")]
        if task.config.farm
            && let Some(session) = gpu::owner_session()
            && let Err(error) =
                crate::farm_client::install(&ba_protocol::platform::runtime_dir(), session)
        {
            crate::actor_support::log(&format!("renderer farm install failed: {error}"));
        }
        ba_ffi::load_extension_paths(&task.extensions).map_err(failure)?;
        self.state.scratch_dir = task.scratch;
        let dir = self.state.scratch_dir.clone();
        let (rev, changes) = match task.scene {
            Scene::Exact {
                revision,
                digest,
                routing: expected,
                document_path,
            } => {
                self.revision = None;
                let path = dir.join(".render.blend");
                let got = staged_digest(&path).map_err(failure)?;
                if got != digest {
                    return Err(reload_mismatch(
                        ".render.blend",
                        json!(format!("{digest:016x}")),
                        json!(format!("{got:016x}")),
                    ));
                }
                self.engine
                    .file_open_copy_with_home(&path, document_path.as_deref())
                    .map_err(failure)?;
                verify_routing(&expected, &routing(&self.engine))?;
                crate::actor_support::trim_heap();
                self.state.shot_tiles = Default::default();
                ba_commands::render_bake::restore_worker(
                    &mut self.engine,
                    &dir.join(".render-pixels"),
                )?;
                (revision, None)
            }
            Scene::Patch(delta) => {
                if self.revision != Some(delta.base_revision) {
                    self.revision = None;
                    return Ok(Message::NeedBase);
                }
                self.engine
                    .frame_set_subframe(delta.frame, delta.subframe)
                    .map_err(failure)?;
                if verify_routing(&delta.routing, &routing(&self.engine)).is_err() {
                    self.revision = None;
                    return Ok(Message::NeedBase);
                }
                (delta.revision, Some(1))
            }
        };
        self.revision = Some(rev);
        self.changed = changes;
        if self.config.cycles_device != task.config.cycles_device {
            self.set_device(&task.config.cycles_device)?;
        }
        self.config = task.config;
        let cmd = match task.op {
            Operation::Preview => None,
            Operation::Frame => Some("render.frame"),
            Operation::Sequence => Some("render.sequence"),
            Operation::Sheet => Some("render.contact_sheet"),
            Operation::Bake | Operation::BakeImage => {
                self.revision = None;
                let op = if matches!(task.op, Operation::Bake) {
                    "object.bake"
                } else {
                    "object.bake_image"
                };
                let raw = gpu::run_command(gpu::settings(&self.config, true), || {
                    gpu::acquire()?;
                    ba_commands::render_bake::execute_worker(
                        &mut self.engine,
                        op,
                        &task.params["args"],
                        &task.params["overrides"],
                        &dir.join(".baked-pixels"),
                    )
                })?;
                return Ok(Message::Done(raw, self.status()));
            }
        };
        // Only this closed operation set can reach the engine. The worker
        // itself takes the fair render slot and measures its actual VRAM.
        let before_revision = self.engine.snapshot().revision();
        let result = render::metal_watchdog::with_tile_cap(task.metal_tile_cap, || {
            if let Some(cmd) = cmd {
                #[cfg(any(target_os = "linux", target_os = "macos"))]
                if let Some(mut transfer) = self.external.take() {
                    let export = transfer
                        .export
                        .take()
                        .ok_or_else(|| failure("missing GPU export"))?;
                    let commands = &self.commands;
                    let params = &task.params;
                    let state = &mut self.state;
                    let config = &mut self.config;
                    let specs = &self.specs;
                    // SAFETY: the author prepares only one immutable, exact proxy
                    // frame via execute_external. The private socket owns the FDs
                    // through the synchronous render; no command data names them.
                    unsafe {
                        ba_commands::external::with_surface(
                            &mut self.engine,
                            transfer.surface(),
                            export,
                            |engine| {
                                Ok(commands.dispatch(cmd, params, engine, state, config, specs))
                            },
                        )
                    }
                    .map_err(failure)?
                    .ok_or_else(|| failure("external surface unsupported"))?
                } else {
                    self.commands.dispatch(
                        cmd,
                        &task.params,
                        &mut self.engine,
                        &mut self.state,
                        &mut self.config,
                        &self.specs,
                    )
                }
                #[cfg(not(any(target_os = "linux", target_os = "macos")))]
                self.commands.dispatch(
                    cmd,
                    &task.params,
                    &mut self.engine,
                    &mut self.state,
                    &mut self.config,
                    &self.specs,
                )
            } else {
                // Keep previews inside the same revision fence, even on error.
                let samples = task.params["samples"]
                    .as_u64()
                    .and_then(|n| u8::try_from(n).ok())
                    .unwrap_or_default();
                render::watch_preview_options(
                    &mut self.engine,
                    &self.config,
                    samples,
                    &task.params,
                )
                    .map(|png| {
                        json!({
                            "png":base64::Engine::encode(&base64::engine::general_purpose::STANDARD,png)
                        })
                    })
            }
        });
        if self.engine.snapshot().revision() != before_revision {
            // A handler failed to put back a render override. The pixels
            // already produced cannot be retried; fence the next revision.
            self.revision = None;
            crate::actor_support::log("render settings changed during rendering; requiring a fresh base");
        }
        let reply = match result {
            Ok(value) => Ok(Message::Done(value, self.status())),
            Err(e) if e.code == ErrorCode::ValidationError => {
                Ok(Message::Rejected(e.to_body(), self.status()))
            }
            Err(e) => {
                self.revision = None;
                Err(e)
            }
        };
        crate::actor_support::trim_heap();
        reply
    }
}

/// Keep this process listed as holding GPU render data while it idles for `idle`. The MiB
/// shortfall it should release that data for, and whether it is VRAM (else host memory); None
/// while nothing waits for memory or another process idled longer.
fn release_due(
    config: &BaConfig,
    idle: Duration,
    render_data: &mut Option<ba_supervisor::gpu_slot::IdleHolder>,
    pressure_read: &mut Instant,
) -> Option<(u64, bool)> {
    let now_ms = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0, |d| d.as_millis() as u64);
    let last_work_ms = now_ms.saturating_sub(idle.as_millis() as u64);
    match render_data {
        Some(holder) => holder.set_last_work(last_work_ms),
        None => {
            let prefix = ba_supervisor::gpu_slot_prefix(config);
            match ba_supervisor::gpu_slot::IdleHolder::register(&prefix, last_work_ms) {
                Ok(holder) => *render_data = Some(holder),
                Err(error) => {
                    crate::actor_support::log(&format!(
                        "cannot register as keeping GPU render data: {error}"
                    ));
                    return None;
                }
            }
        }
    }
    if pressure_read.elapsed() < ba_supervisor::gpu_slot::VRAM_POLL {
        return None;
    }
    *pressure_read = Instant::now();
    let vram = gpu::vram_pressure(config);
    let missing = vram.or_else(|| {
        (idle >= Duration::from_secs(3))
            .then(ba_supervisor::vram::host_pressure_mib)
            .flatten()
    })?;
    let longest = render_data.as_ref().is_some_and(|holder| {
        holder.longest_idle().unwrap_or_else(|e| {
            crate::actor_support::log(&format!("inspect idle renderers: {e}"));
            false
        })
    });
    longest.then_some((missing, vram.is_some()))
}

fn retire_for_memory(oldest: impl FnOnce() -> bool) -> bool {
    let Some(reason) = memory::retire(oldest) else {
        return false;
    };
    crate::actor_support::log(&format!("retiring renderer for host memory: {reason}"));
    true
}

/// Report render data given back since `started`, for [`release_due`]'s shortfall.
fn released(before: Option<u64>, started: Instant, missing: u64, vram: bool) {
    let ms = started.elapsed().as_secs_f64() * 1000.0;
    let freed = before
        .zip(gpu::process_vram_mib())
        .map(|(before, after)| before.saturating_sub(after));
    gpu::note_release(freed, ms, missing);
    crate::actor_support::log(&format!(
        "released GPU render data: {missing} MiB {} shortfall; freed {} MiB in {ms:.0} ms (the next render here rebuilds it)",
        if vram { "VRAM" } else { "host memory" },
        freed.map_or_else(|| "unmeasured".to_string(), |mib| mib.to_string()),
    ));
}

fn verify_routing(
    expected: &[Option<String>],
    actual: &[Option<String>],
) -> Result<(), CommandError> {
    for (i, field) in ROUTING.iter().enumerate() {
        if expected.get(i) != actual.get(i) {
            return Err(reload_mismatch(
                field,
                json!(expected.get(i)),
                json!(actual.get(i)),
            ));
        }
    }
    Ok(())
}

fn reload_mismatch(field: &str, expected: Value, actual: Value) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, format!("render base differs after load: {field} changed"))
        .with_details(json!({"reason":"reload_digest_mismatch","first_difference":{"section":field},
                             "expected":expected,"actual":actual}))
        .with_hint("Inspect details.first_difference and run scene.validate. Check the field after save/reopen.")
}

#[derive(Debug, Clone, PartialEq, Eq)]
struct WorkerProbe {
    device: String,
    version: String,
    renderer: Option<String>,
    vendor: Option<String>,
}

fn gpu_unavailable(message: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, message)
        .with_hint("Use a host with a supported GPU and Cycles worker, or render on CPU.")
}

fn infer_vendor(renderer: &str) -> Option<&'static str> {
    if renderer.contains("Apple") {
        Some("Apple")
    } else if renderer.contains("NVIDIA") {
        Some("NVIDIA")
    } else if renderer.contains("AMD") || renderer.contains("Radeon") {
        Some("AMD")
    } else if renderer.contains("Intel") {
        Some("Intel")
    } else {
        None
    }
}

fn parse_device_line(output: &str) -> Option<String> {
    output.lines().rev().find_map(|line| {
        let rest = line.trim().strip_prefix("device=")?;
        let desc = rest.split_once(" id=").map_or(rest, |(d, _)| d).trim();
        (!desc.is_empty()).then(|| desc.to_owned())
    })
}

/// GPU backends accepted by `activate_cycles_device` on this platform.
fn probe_candidates(requested: &str) -> Vec<&'static str> {
    match requested.trim().to_ascii_uppercase().as_str() {
        "AUTO" | "" => ba_protocol::CYCLES_AUTO_ORDER
            .iter()
            .copied()
            .filter(|&d| match d {
                "METAL" => cfg!(target_os = "macos"),
                "OPTIX" | "CUDA" | "HIP" => cfg!(not(target_os = "macos")),
                _ => false,
            })
            .collect(),
        "METAL" if cfg!(target_os = "macos") => vec!["METAL"],
        "OPTIX" if cfg!(not(target_os = "macos")) => vec!["OPTIX"],
        "CUDA" if cfg!(not(target_os = "macos")) => vec!["CUDA"],
        "HIP" if cfg!(not(target_os = "macos")) => vec!["HIP"],
        _ => Vec::new(),
    }
}

/// Why the caller of a render on this thread no longer wants it. The script owns its per-call
/// timeout_ms; that clock excludes renders and GPU waits.
fn stopped() -> Option<CommandError> {
    if jobs::is_cancelled() {
        return Some(cancelled_error(jobs::stopping()));
    }
    ba_commands::handlers::script::budget_expired().then(|| {
        CommandError::new(
            ErrorCode::Timeout,
            "script.run exhausted its budget during GPU rendering",
        )
    })
}

/// `Command::output` with an empty stdin that kills the child once this render is [`stopped`].
/// `failed` describes a child that could not be run.
fn probe_output(
    command: &mut Command,
    failed: impl Fn(std::io::Error) -> CommandError,
) -> Result<std::process::Output, CommandError> {
    fn drain(mut pipe: impl std::io::Read) -> std::io::Result<Vec<u8>> {
        let mut bytes = Vec::new();
        pipe.read_to_end(&mut bytes).map(|_| bytes)
    }
    let mut child = command
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped())
        .spawn()
        .map_err(&failed)?;
    let (out, err) = (child.stdout.take(), child.stderr.take());
    let (Some(out), Some(err)) = (out, err) else {
        unreachable!("both pipes were requested")
    };
    std::thread::scope(|scope| {
        let out = scope.spawn(|| drain(out));
        let err = scope.spawn(|| drain(err));
        let status = loop {
            if let Some(status) = child.try_wait().map_err(&failed)? {
                break status;
            }
            if let Some(error) = stopped() {
                let _ = child.kill();
                let _ = child.wait();
                return Err(error);
            }
            std::thread::sleep(REAP_POLL);
        };
        let read = |pipe: std::thread::ScopedJoinHandle<'_, std::io::Result<Vec<u8>>>| {
            pipe.join()
                .unwrap_or_else(|panic| std::panic::resume_unwind(panic))
                .map_err(&failed)
        };
        Ok(std::process::Output {
            status,
            stdout: read(out)?,
            stderr: read(err)?,
        })
    })
}

fn probe_worker_for_device(
    worker: &std::path::Path,
    requested: &str,
) -> Result<WorkerProbe, CommandError> {
    let candidates = probe_candidates(requested);
    if candidates.is_empty() {
        return Err(gpu_unavailable(format!(
            "Unsupported Cycles compute device '{requested}'"
        )));
    }
    let version_out = probe_output(
        Command::new(worker)
            .args(["--version", "--features"])
            .env_remove("LD_LIBRARY_PATH")
            .env_remove("DYLD_LIBRARY_PATH"),
        |e| {
            gpu_unavailable(format!(
                "Cycles worker '{}' failed to start: {e}",
                worker.display()
            ))
        },
    )?;
    if !version_out.status.success() {
        let stderr = String::from_utf8_lossy(&version_out.stderr);
        return Err(gpu_unavailable(format!(
            "Cycles worker '{}' exited with {}: {}",
            worker.display(),
            version_out.status,
            stderr.trim()
        )));
    }
    let stdout = String::from_utf8_lossy(&version_out.stdout);
    let version = stdout
        .lines()
        .map(str::trim)
        .find(|l| !l.is_empty() && !l.starts_with("features="))
        .unwrap_or("")
        .to_owned();
    let has_serve = stdout.lines().any(|line| {
        line.trim()
            .strip_prefix("features=")
            .is_some_and(|list| list.split(',').any(|f| f.trim() == "serve"))
    });
    if version.is_empty() || !has_serve {
        return Err(gpu_unavailable(format!(
            "Cycles worker '{}' does not report a valid version with 'serve' feature",
            worker.display()
        )));
    }
    let mut errors = Vec::new();
    for device in candidates {
        let out = probe_output(
            Command::new(worker)
                .args(["--serve", "stdio", "--device", device])
                .env_remove("LD_LIBRARY_PATH")
                .env_remove("DYLD_LIBRARY_PATH"),
            |e| {
                gpu_unavailable(format!(
                    "Cycles worker '{}' failed during {device} probe: {e}",
                    worker.display()
                ))
            },
        )?;
        let stderr = String::from_utf8_lossy(&out.stderr);
        let stdout = String::from_utf8_lossy(&out.stdout);
        if out.status.success() {
            let renderer = parse_device_line(&stderr).or_else(|| parse_device_line(&stdout));
            let vendor = renderer
                .as_deref()
                .and_then(infer_vendor)
                .map(str::to_owned);
            return Ok(WorkerProbe {
                device: device.to_owned(),
                version,
                renderer,
                vendor,
            });
        }
        let detail = if stderr.trim().is_empty() {
            stdout.trim()
        } else {
            stderr.trim()
        };
        errors.push(if detail.is_empty() {
            format!("{device}: exited with {}", out.status)
        } else {
            format!("{device}: {detail}")
        });
    }
    Err(gpu_unavailable(format!(
        "No usable GPU backend for Cycles device '{requested}': {}",
        errors.join("; ")
    ))
    .with_details(json!({"reason":"cycles_gpu_unavailable"})))
}

fn probe_configured_device(
    worker: &std::path::Path,
    requested: &str,
) -> Result<Option<WorkerProbe>, CommandError> {
    if requested.trim().eq_ignore_ascii_case("CPU") {
        Ok(None)
    } else {
        probe_worker_for_device(worker, requested).map(Some)
    }
}

fn build_gpu_info(engine: &NativeEngine, probe: &WorkerProbe) -> Result<Value, CommandError> {
    let mut info: Value =
        serde_json::from_str(&engine.gpu_info_json().map_err(failure)?).map_err(failure)?;
    if let Some(map) = info.as_object_mut() {
        map.insert("backend".into(), json!(probe.device));
        map.insert("device".into(), json!(probe.device));
        map.insert("version".into(), json!(probe.version));
        if let Some(renderer) = &probe.renderer {
            map.insert("renderer".into(), json!(renderer));
        }
        if let Some(vendor) = &probe.vendor {
            map.insert("vendor".into(), json!(vendor));
        }
    }
    Ok(info)
}

fn admission_error(message: String) -> CommandError {
    if let Some(reason) = message.strip_prefix("SESSION_CAPACITY:") {
        CommandError::new(ErrorCode::SessionCapacity, reason.trim())
            .with_details(json!({"retryable":true}))
    } else {
        CommandError::new(ErrorCode::InternalError, message)
    }
}

fn inherited() -> Result<Stream, String> {
    #[cfg(windows)]
    let input = windows::inherited().map_err(|e| e.to_string())?;
    #[cfg(unix)]
    let input = Stream::from(
        std::io::stdin()
            .as_fd()
            .try_clone_to_owned()
            .map_err(|e| e.to_string())?,
    );
    Ok(input)
}
pub fn serve() -> Result<(), String> {
    crate::install_build_identity();
    let mut input = inherited()?;
    // No listener or user-facing command mode: the parent must own the inherited
    // duplex socket and reserve a lane before Blender is initialized.
    let Some(Request::Start(owner, device, author_rss)) =
        read_frame(&mut input).map_err(|e| e.to_string())?
    else {
        return Err("missing renderer reservation".into());
    };
    let watcher = parent::watch(&input).map_err(|e| e.to_string())?;
    let (output, _writer) = Output::start(
        &input,
        watcher.cancel_flag(),
        ba_protocol::KEEPALIVE_INTERVAL,
    )?;
    let (mut cfg, _) = config::live_start(Default::default());
    cfg.cycles_device = device;
    gpu::remember_session(owner.session, owner.lock);
    let startup = (|| {
        let permit = ba_supervisor::Permit::acquire_renderer(
            cfg.max_gpu_sessions,
            &ba_supervisor::gpu_slot_prefix(&cfg),
            author_rss,
            &|| watcher.lost(),
        )
        .map_err(admission_error)?;
        if watcher.lost() {
            return Err(failure("author exited during admission"));
        }
        let runtime = crate::cycles_runtime().map_err(gpu_unavailable)?;
        let worker = runtime.worker;
        let probe = probe_configured_device(&worker, &cfg.cycles_device)?;
        let mut engine = NativeEngine::init_default(true).map_err(failure)?;
        let active_device = probe.as_ref().map_or("CPU", |probe| probe.device.as_str());
        render::activate_cycles_device(&mut engine, active_device).map_err(|err| {
            gpu_unavailable(format!(
                "Cycles device '{active_device}' was rejected: {err}"
            ))
        })?;
        if let Some(probe) = &probe {
            gpu::remember_info(&build_gpu_info(&engine, probe)?);
        }
        Ok((permit, engine, worker))
    })();
    let (permit, engine, worker) = match startup {
        Ok(ok) => ok,
        Err(err) => {
            return output.send(Message::Failed(err.to_body()));
        }
    };
    let mut replica = Replica {
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        external: None,
        worker,
        identity: identity_of(&engine),
        engine,
        config: cfg,
        commands: HandlerRegistry::new(),
        specs: SpecRegistry::load_all(),
        state: {
            let mut state = SessionState::new("render");
            state.render_replica = true;
            state
        },
        revision: None,
        changed: None,
        render_data: None,
        pressure_read: Instant::now(),
    };
    // Enable the orphan watcher's in-frame cancellation only during the
    // lifetime of this engine.
    struct Ready;
    impl Drop for Ready {
        fn drop(&mut self) {
            jobs::set_engine_ready(false)
        }
    }
    jobs::set_engine_ready(true);
    let _ready = Ready;
    // Renders here run in this process's own Cycles worker: its memory is this slot's.
    ba_core::dom::render::observe_cycles_worker(Some(gpu::direct_worker));
    output.send(Message::Ready(gpu::state(true, false)))?;
    let mut last = Instant::now();
    let mut ram_check: Option<Instant> = None;
    let mut working = true;
    let mut advertised = false;
    let mut last_status = replica.status();
    loop {
        if watcher.lost() {
            break;
        }
        if !readable(&input, IDLE_POLL_MS).map_err(|e| e.to_string())? {
            if !working {
                // Do not churn durable LRU records for every frame of
                // a warm preview burst. Only an idle lane is a victim.
                if !advertised {
                    permit.idle(true);
                    advertised = true
                }
                let idle = owner
                    .idle
                    .unwrap_or_else(|| Duration::from_secs(replica.config.idle_shutdown_secs));
                if permit.requested()
                    || (!idle.is_zero() && last.elapsed() >= idle)
                    || retire_for_memory(|| permit.oldest_idle(replica.config.max_gpu_sessions))
                {
                    break;
                }
                replica.release_under_pressure(last.elapsed());
                // No periodic writes: an author doing CPU work cannot drain
                // this socket. Only a pressure release or kernel transition
                // can change the idle state.
                let kernels = render::cycles_kernels_state();
                if (last_status["cycles_kernels"].as_str().unwrap_or("none") != kernels)
                    || (replica.render_data.is_none()
                        && last_status["released"] != gpu::last_release())
                {
                    last_status = replica.status();
                    output.send(Message::Status(last_status.clone()))?;
                }
            }
            continue;
        }
        let Some(request) = read_frame::<_, Request>(&mut input).map_err(|e| e.to_string())? else {
            break;
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        let mut request = request;
        if matches!(request, Request::Idle) {
            last = Instant::now();
            working = false;
            // Back-to-back warm frames don't need a probe per frame.
            if ram_check.is_none_or(|t| t.elapsed() >= Duration::from_millis(IDLE_POLL_MS as u64)) {
                ram_check = Some(last);
                if retire_for_memory(|| {
                    permit.idle(true);
                    advertised = true;
                    permit.oldest_idle(replica.config.max_gpu_sessions)
                }) {
                    break;
                }
            }
            if !advertised && permit.contended() {
                permit.idle(true);
                advertised = true;
            }
            continue;
        }
        if advertised {
            // An already queued producer wins over a new burst from
            // this lane. The parent can reconnect before it sends work.
            if permit.requested() {
                break;
            }
            permit.idle(false);
            advertised = false;
        }
        working = true;
        output.working()?;
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        {
            replica.external = None;
            if let Request::External(task, overrides, mut transfer) = request {
                if !matches!(task.op, Operation::Frame)
                    || !matches!(task.scene, Scene::Exact { .. })
                {
                    return Err("external request needs an exact frame".into());
                }
                transfer.receive(&input).map_err(|e| e.to_string())?;
                replica.external = Some(transfer);
                request = Request::Execute(task, overrides);
            }
        }
        let result = match request {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            Request::External(..) => unreachable!(),
            Request::Start(..) | Request::Idle => return Err("unexpected renderer request".into()),
            Request::Device(device) => replica
                .set_device(&device)
                .map(|_| Message::Ready(replica.status())),
            Request::Reserve => Ok(Message::Ready(replica.status())),
            Request::Execute(task, context) => (|| {
                // Admission refreshes the file while queued. Preserve the
                // author's non-persisted settings above those live values,
                // including removal of an override after a persisted write.
                if context.overrides != config::session_overrides() {
                    config::restore_session_overrides(context.overrides)
                        .map_err(|e| CommandError::new(ErrorCode::ValidationError, e))?;
                }
                let sender = output.clone();
                let cancelled = watcher.cancel_flag();
                let schedule = output.clone();
                let disconnected = watcher.cancel_flag();
                #[cfg(feature = "farm")]
                let job = task.farm_job.as_deref().unwrap_or("render");
                #[cfg(not(feature = "farm"))]
                let job = "render";
                let scope = jobs::JobScope::new(job, watcher.cancel_flag(), move |e| {
                    if sender.send(Message::Progress(e, gpu::waiting())).is_err() {
                        cancelled.store(true, Ordering::SeqCst)
                    }
                })
                .with_frame_plan(move |pending| {
                    if schedule.send(Message::FramePlan(pending.to_vec())).is_err() {
                        disconnected.store(true, Ordering::SeqCst)
                    }
                });
                #[cfg(feature = "farm")]
                let _cloud = CloudPermit::enter(context.permit.filter(|_| cloud_task(&task)));
                jobs::with_job_scope(Arc::new(scope), || replica.render(*task))
            })(),
        };
        #[cfg(any(target_os = "linux", target_os = "macos"))]
        drop(replica.external.take());
        let reply = result.unwrap_or_else(|e| Message::Failed(e.to_body()));
        if let Message::Done(_, state) | Message::Rejected(_, state) | Message::Ready(state) =
            &reply
        {
            last_status = state.clone()
        }
        if watcher.lost() {
            break;
        }
        output.send(reply)?;
    }
    Ok(())
}

#[cfg(feature = "farm")]
#[test]
fn private_execution_carries_the_permit_only_for_its_sequence() {
    fn transfer(op: Operation, farm_job: Option<String>) -> Option<CloudPermit> {
        let request = Request::execute(Task {
            op,
            farm_job,
            params: json!({}),
            scene: Scene::Exact {
                revision: 1,
                digest: 0,
                routing: vec![],
                document_path: None,
            },
            scratch: "scratch".into(),
            config: BaConfig {
                farm: true,
                ..Default::default()
            },
            frames: None,
            extensions: Vec::new(),
            metal_tile_cap: None,
        });
        let mut wire = Vec::new();
        write_frame(&mut wire, &request).unwrap();
        let Some(Request::Execute(_, context)) = read_frame(&mut wire.as_slice()).unwrap() else {
            panic!("expected renderer execution");
        };
        context.permit
    }

    let id = "0123456789abcdef".repeat(2);
    {
        let _cloud = CloudPermit::enter(Some(CloudPermit::try_from(id.clone()).unwrap()));
        assert!(transfer(Operation::Sheet, None).is_none());
        assert!(transfer(Operation::Sequence, Some("job".into())).is_none());
        // An unanswered patch that needs a base may be submitted again.
        for _ in 0..2 {
            let permit = transfer(Operation::Sequence, None).unwrap();
            assert!(permit.id_hex() == id.as_str());
        }
    }
    assert!(transfer(Operation::Sequence, None).is_none());
}

#[cfg(test)]
mod tests {
    //! Drive the real author, frame codec, renderer connection and exact scene
    //! exporter on CPU. Only the process on the other side of the socket is fake.
    use super::*;
    use ba_commands::handlers::render::{ENCODE_STAGE, ENCODED_STAGE};
    use std::sync::atomic::AtomicBool;

    fn next(s: &mut Stream) -> Request {
        read_frame(s).unwrap().unwrap()
    }
    fn ready(s: &mut Stream) {
        write_frame(s, &Message::Ready(json!({"enabled":true}))).unwrap()
    }
    /// One frame from the renderer. Waiting first only turns a broken heartbeat
    /// policy into a failed test instead of a hung gate: nothing measures the wait
    /// and nothing asserts its duration.
    fn frame(s: &mut Stream) -> Message {
        const WAIT_MS: i32 = 60_000;
        assert!(readable(s, WAIT_MS).unwrap(), "renderer went silent");
        read_frame(s).unwrap().unwrap()
    }
    /// A lane with a request in flight that makes no progress sends nothing but
    /// heartbeats, so waiting for one is waiting for a frame that must arrive.
    fn heartbeat(s: &mut Stream) {
        assert!(matches!(frame(s), Message::Heartbeat))
    }
    /// The next frame that answers, skipping the heartbeats before it.
    fn answer(s: &mut Stream) -> Message {
        loop {
            match frame(s) {
                Message::Heartbeat => continue,
                msg => return msg,
            }
        }
    }

    fn peer() {
        let mut s = inherited().unwrap();
        assert!(matches!(next(&mut s), Request::Reserve));
        ready(&mut s);
        let Request::Execute(task, _) = next(&mut s) else {
            panic!("expected exact scene")
        };
        let Scene::Exact { digest, .. } = task.scene else {
            panic!("expected exact scene");
        };
        let path = task.scratch.join(".render.blend");
        assert_eq!(staged_digest(&path).unwrap(), digest);
        let mut file = std::fs::OpenOptions::new().write(true).open(&path).unwrap();
        std::io::Write::write_all(&mut file, b"corrupt").unwrap();
        assert_ne!(staged_digest(&path).unwrap(), digest);
        // A cached frame precedes the remaining write. The private plan
        // must not appear as an answer or as an extra public progress event.
        write_frame(
            &mut s,
            &Message::Progress(
                ProgressEvent::new(
                    "local",
                    5,
                    1,
                    2,
                    ba_commands::handlers::render::CACHE_HIT_STAGE,
                ),
                None,
            ),
        )
        .unwrap();
        write_frame(&mut s, &Message::FramePlan(vec![2])).unwrap();
        write_frame(
            &mut s,
            &Message::Progress(
                ProgressEvent {
                    job_id: "local".into(),
                    frame: 2,
                    frames_done: 2,
                    total_frames: 2,
                    progress: 1.,
                    stage: "render".into(),
                },
                None,
            ),
        )
        .unwrap();
        let invalid = CommandError::new(ErrorCode::ValidationError, "bad camera");
        write_frame(
            &mut s,
            &Message::Rejected(invalid.to_body(), json!({"enabled":true})),
        )
        .unwrap();
        // The caller is still inside the operation's enclosing command.
        assert!(matches!(next(&mut s), Request::Idle));
        assert!(matches!(next(&mut s), Request::Reserve));
        ready(&mut s);
        let Request::Execute(task, _) = next(&mut s) else {
            panic!("expected reusable lane")
        };
        assert!(matches!(task.scene, Scene::Exact { .. }));
        std::thread::sleep(Duration::from_millis(5));
        write_frame(
            &mut s,
            &Message::Done(
                json!({"device":"fake","elapsed_ms":4.0,"queue_wait_ms":1.0,
                "gpu_wait_ms":1.0,"eval_ms":1.0,"exec_ms":2.0}),
                json!({"enabled":true}),
            ),
        )
        .unwrap();
        assert!(matches!(next(&mut s), Request::Idle));
        assert!(matches!(next(&mut s), Request::Reserve));
        ready(&mut s);
        assert!(matches!(next(&mut s), Request::Execute(..)));
        let prefix = task.scratch.join("limited");
        let _held = ba_supervisor::Permit::acquire_with_prefix(1, &prefix).unwrap();
        let refused = ba_supervisor::Permit::acquire_until(1, &prefix, Instant::now()).unwrap_err();
        write_frame(&mut s, &Message::Failed(admission_error(refused).to_body())).unwrap();
        assert!(matches!(next(&mut s), Request::Idle));
        // Unexpected out-of-order answer: the author must discard this connection.
        assert!(matches!(next(&mut s), Request::Reserve));
        write_frame(&mut s, &Message::NeedBase).unwrap();
    }

    #[test]
    fn resync_progress_rejection_and_capacity_cross_the_private_protocol() {
        use ba_commands::render_executor;
        // This entry exists only in the unit-test binary, never in ba-daemon.
        if std::env::var_os("RENDER_PROTOCOL_PEER").is_some() {
            return peer();
        }
        const NAME: &str = "resync_progress_rejection_and_capacity_cross_the_private_protocol";
        // Other daemon unit tests deliberately set process-wide STOPPING.
        // Give the real Blender author its own process just like production.
        if std::env::var_os("RENDER_PROTOCOL_AUTHOR").is_none() {
            let status = Command::new(std::env::current_exe().unwrap())
                .env("RENDER_PROTOCOL_AUTHOR", "1")
                .arg(NAME)
                .arg("--nocapture")
                .status()
                .unwrap();
            assert!(status.success(), "renderer protocol author: {status}");
            return;
        }
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(32, 32, 1, 24).unwrap();
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.env("RENDER_PROTOCOL_PEER", "1")
            .arg(NAME)
            .arg("--nocapture")
            .stdout(Stdio::null());
        let lane = Lane::spawn(cmd, None).unwrap();
        let mut local = Local::new(&Default::default());
        local.lane = Some(lane);
        render_executor::install(Some(Box::new(local)));
        let mut state = SessionState::new("protocol");
        let cfg = &mut BaConfig::default();
        let specs = SpecRegistry::load_all();
        let handlers = HandlerRegistry::new();
        let progress = Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen = progress.clone();
        let job = Arc::new(jobs::JobScope::new(
            "author",
            Arc::new(AtomicBool::new(false)),
            move |e| {
                seen.lock()
                    .unwrap()
                    .push((e.stage, e.frame, e.frames_done, e.total_frames));
            },
        ));
        // Realtime engines render in the author. Request the Cycles GPU lane to
        // exercise the production private protocol with the test peer.
        let mut run = |state: &mut SessionState, cfg: &mut BaConfig| {
            handlers.dispatch(
                "render.frame",
                &json!({"engine":"CYCLES","device":"GPU","view":{"location":[0,-5,2],"target":[0,0,0]}}),
                &mut eng,
                state,
                cfg,
                &specs,
            )
        };
        let err = jobs::with_job_scope(job, || run(&mut state, cfg)).unwrap_err();
        assert_eq!(err.code, ErrorCode::ValidationError, "{err:?}");
        assert_eq!(
            *progress.lock().unwrap(),
            [("cache_hit".into(), 5, 1, 2), ("render".into(), 2, 2, 2)]
        );
        assert!(!state.scratch_dir.join(".render.blend").exists());
        let receipt = run(&mut state, cfg).unwrap();
        assert_eq!(receipt["device"], "fake");
        assert_eq!(receipt["queue_wait_ms"], 1.0);
        assert_eq!(receipt["exec_ms"], 2.0);
        let elapsed = receipt["elapsed_ms"].as_f64().unwrap();
        assert!((elapsed - receipt["eval_ms"].as_f64().unwrap() - 3.0).abs() < 0.01);
        let err = run(&mut state, cfg).unwrap_err();
        assert_eq!(err.code, ErrorCode::SessionCapacity, "{err:?}");
        assert!(err.code.is_retryable());
        assert!(
            render_executor::probe(cfg)
                .unwrap_err()
                .message
                .contains("unexpected reservation")
        );
        assert!(gpu::state(true, false)["worker_pid"].is_null());
        render_executor::install(None);
    }

    #[cfg(unix)]
    #[test]
    fn a_warm_lane_takes_cycles_renders_instead_of_this_process() {
        let author = NativeEngine::new().unwrap();
        let mut cmd = Command::new("cat");
        cmd.stdout(Stdio::null());
        let mut local = Local::new(&Default::default());
        local.lane = Some(Lane::spawn(cmd, None).unwrap());
        let direct = local.begin_direct(&author, &BaConfig::default(), None);
        assert!(direct.unwrap().is_none());
        assert!(local.lane.is_some() && locked(&local.direct).is_none());
    }

    #[cfg(unix)]
    #[test]
    fn a_cancelled_render_stops_waiting_for_a_permit_and_for_a_probe() {
        let tmp = tempfile::tempdir().unwrap();
        let author = NativeEngine::new().unwrap();
        let cancel_soon = |run: &mut dyn FnMut()| {
            let flag = Arc::new(std::sync::atomic::AtomicBool::new(false));
            let canceller = {
                let flag = flag.clone();
                std::thread::spawn(move || {
                    std::thread::sleep(Duration::from_millis(100));
                    flag.store(true, Ordering::SeqCst);
                })
            };
            let started = Instant::now();
            jobs::with_request_cancel(flag, run);
            canceller.join().unwrap();
            assert!(started.elapsed() < Duration::from_secs(20));
        };

        // Another process's render holds the only permit.
        let config = BaConfig {
            max_gpu_sessions: 1,
            gpu_slot_prefix: Some(tmp.path().join("slot")),
            cycles_device: "AUTO".into(),
            ..Default::default()
        };
        let _held =
            ba_supervisor::Permit::acquire_with_prefix(1, &ba_supervisor::gpu_slot_prefix(&config))
                .unwrap();
        let mut local = Local::new(&Default::default());
        cancel_soon(&mut || {
            let err = local.begin_direct(&author, &config, None).err().unwrap();
            assert_eq!(err.code, ErrorCode::JobCancelled, "{err:?}");
        });
        assert!(locked(&local.direct).is_none());

        // A worker that never answers, holding its pipes open.
        cancel_soon(&mut || {
            let err = probe_output(Command::new("sleep").arg("60"), failure).unwrap_err();
            assert_eq!(err.code, ErrorCode::JobCancelled, "{err:?}");
        });
        let out = probe_output(
            Command::new("sh").args(["-c", "echo out; echo err >&2; exit 3"]),
            failure,
        )
        .unwrap();
        assert_eq!((&out.stdout[..], &out.stderr[..]), (&b"out\n"[..], &b"err\n"[..]));
        assert_eq!(out.status.code(), Some(3));
    }

    /// A live lane is silent from Blender's side while it reserves, waits behind
    /// another render or works on one long sample. Drive the real writer and the
    /// real reader over the private socket through each of those states, then
    /// prove that genuine silence is what the reader gives up on. No sleep and no
    /// wall-clock assertion: every wait is for a frame that must arrive, and the
    /// limit is dropped to zero only once the peer is known to have stopped.
    #[test]
    fn a_live_but_silent_render_is_not_a_hung_connection() {
        const NAME: &str = "a_live_but_silent_render_is_not_a_hung_connection";
        // Prompt heartbeats, so a wait is short; nothing asserts on their timing.
        const INTERVAL: Duration = Duration::from_millis(1);
        match std::env::var("RENDER_TEST_ROLE").as_deref() {
            Ok("peer") => {
                let mut s = inherited().unwrap();
                let (out, writer) =
                    Output::start(&s, Arc::new(AtomicBool::new(false)), INTERVAL).unwrap();
                // Reserving, before any answer: the writer is active from startup.
                assert!(matches!(next(&mut s), Request::Reserve));
                // The author sends its next request only after a heartbeat, so
                // nothing may be written in between.
                assert!(matches!(next(&mut s), Request::Reserve));
                out.send(Message::Ready(json!({"enabled":true}))).unwrap();
                // One long sample on that request, with no renderer progress.
                out.working().unwrap();
                assert!(matches!(next(&mut s), Request::Reserve));
                // Queued behind another render: the position does not change.
                out.send(Message::Progress(
                    ProgressEvent {
                        job_id: "job".into(),
                        frame: 0,
                        frames_done: 0,
                        total_frames: 1,
                        progress: 0.,
                        stage: "gpu_wait".into(),
                    },
                    Some(json!({"position":1})),
                ))
                .unwrap();
                assert!(matches!(next(&mut s), Request::Reserve));
                out.send(Message::Done(
                    json!({"device":"fake"}),
                    json!({"enabled":true}),
                ))
                .unwrap();
                // Stop heartbeating but keep the connection open: silence, not exit.
                drop(writer);
                let _: Result<Option<Request>, _> = read_frame(&mut s);
            }
            Ok("author") => {
                let mut peer = Command::new(std::env::current_exe().unwrap());
                peer.arg(NAME)
                    .env("RENDER_TEST_ROLE", "peer")
                    .stdout(Stdio::null());
                let mut lane = Lane::spawn(peer, None).unwrap();
                // Reserved but unanswered: only a heartbeat may arrive.
                write_frame(&mut lane.socket, &Request::Reserve).unwrap();
                heartbeat(&mut lane.socket);
                write_frame(&mut lane.socket, &Request::Reserve).unwrap();
                assert!(matches!(lane.receive(None), Ok(Message::Ready(_))));
                // Working on a long frame, with no progress of its own.
                heartbeat(&mut lane.socket);
                write_frame(&mut lane.socket, &Request::Reserve).unwrap();
                // Queued: an unchanged position, still no progress.
                assert!(matches!(answer(&mut lane.socket), Message::Progress(..)));
                heartbeat(&mut lane.socket);
                write_frame(&mut lane.socket, &Request::Reserve).unwrap();
                assert!(matches!(lane.receive(None), Ok(Message::Done(..))));
                // The peer never writes again, so a zero limit is already exceeded
                // by the silence on the wire; no clock is involved.
                lane.timeout = Duration::ZERO;
                assert!(matches!(lane.receive(None), Err(e) if e.code == ErrorCode::Timeout));
            }
            _ => {
                let status = Command::new(std::env::current_exe().unwrap())
                    .arg(NAME)
                    .env("RENDER_TEST_ROLE", "author")
                    .arg("--nocapture")
                    .status()
                    .unwrap();
                assert!(status.success());
            }
        }
    }

    // --- The stall deadline -------------------------------------------------------------------
    //
    // The author counts heartbeats instead of seconds (`Clock::Beats`, one second each) and the
    // fake renderer writes every frame itself, so a stall is a number of frames on the wire: no
    // sleep, no wall-clock assertion. config.render_stall_secs = 2 makes the floor 2 beats between
    // frames; nothing before the first frame is timed.
    const STALL_ROLE: &str = "RENDER_STALL_ROLE";
    /// Heartbeats a stalled peer sends before it gives up and answers anyway: without a deadline
    /// the render then succeeds, which fails the test instead of hanging it.
    const GIVE_UP: u32 = 1000;

    fn written(frame: i32, done: i32) -> Message {
        written_of(frame, done, 9)
    }
    fn written_of(frame: i32, done: i32, total: i32) -> Message {
        Message::Progress(
            ProgressEvent {
                job_id: "local".into(),
                frame,
                frames_done: done,
                total_frames: total,
                progress: done as f32 / 9.,
                stage: "render".into(),
            },
            None,
        )
    }
    fn admission(queued: bool) -> Message {
        Message::Progress(
            ProgressEvent {
                job_id: "local".into(),
                frame: 0,
                frames_done: 0,
                total_frames: 9,
                progress: 0.,
                stage: if queued { "gpu_wait" } else { "running" }.into(),
            },
            queued.then(|| json!({"position":1})),
        )
    }
    /// Progress that is not a frame: the stats and encode steps after the last one.
    fn step(stage: &str) -> Message {
        Message::Progress(
            ProgressEvent {
                job_id: "local".into(),
                frame: 9,
                frames_done: 3,
                total_frames: 3,
                progress: 1.,
                stage: stage.into(),
            },
            None,
        )
    }
    /// Frames 7 to 9 of a three-frame render, a beat apart.
    fn last_frames(s: &mut Stream) {
        for frame in 7..=9 {
            beats(s, 1).unwrap();
            write_frame(s, &written_of(frame, frame - 6, 3)).unwrap();
        }
    }
    fn beats(s: &mut Stream, n: u32) -> std::io::Result<()> {
        for _ in 0..n {
            write_frame(s, &Message::Heartbeat)?;
        }
        Ok(())
    }
    fn done(s: &mut Stream) {
        write_frame(
            s,
            &Message::Done(json!({"device":"fake"}), json!({"enabled":true})),
        )
        .unwrap()
    }

    /// The renderer side of each scenario, after the author sent its render.
    fn stall_peer(role: &str) {
        let mut s = inherited().unwrap();
        assert!(matches!(next(&mut s), Request::Execute(..)));
        match role {
            "sparse" | "all_hits" => {
                let cached = if role == "sparse" { 6 } else { 9 };
                write_frame(
                    &mut s,
                    &Message::Progress(
                        ProgressEvent::new(
                            "job",
                            15,
                            cached,
                            9,
                            ba_commands::handlers::render::CACHE_HIT_STAGE,
                        ),
                        None,
                    ),
                )
                .unwrap();
                let plan = if role == "sparse" {
                    vec![7, 12, 14]
                } else {
                    vec![]
                };
                write_frame(&mut s, &Message::FramePlan(plan)).unwrap();
                if role == "sparse" {
                    // The first actual frame can still take arbitrarily long.
                    beats(&mut s, GIVE_UP).unwrap();
                    write_frame(&mut s, &written(7, 7)).unwrap();
                }
                if beats(&mut s, GIVE_UP * 11).is_ok() {
                    done(&mut s);
                }
                let _: Result<Option<Request>, _> = read_frame(&mut s);
            }
            "stuck" => {
                eprintln!("stuck renderer: waiting for a pipeline nobody builds");
                // One frame after a beat, then only heartbeats: alive, never progressing.
                beats(&mut s, 1).unwrap();
                write_frame(&mut s, &written(7, 1)).unwrap();
                if beats(&mut s, GIVE_UP).is_ok() {
                    done(&mut s);
                }
                // Killed: the author stops reading. Wait for the end without writing.
                let _: Result<Option<Request>, _> = read_frame(&mut s);
            }
            "steady" => {
                // An hour queued for GPU admission counts for nothing.
                write_frame(&mut s, &admission(true)).unwrap();
                beats(&mut s, 3600).unwrap();
                write_frame(&mut s, &admission(false)).unwrap();
                // Frames slower than the floor, each within 10x the slowest before it.
                let mut frame = 7;
                for gap in [5, 3, 9, 40, 90] {
                    beats(&mut s, gap).unwrap();
                    frame += 1;
                    write_frame(&mut s, &written(frame, frame - 7)).unwrap();
                }
                done(&mut s);
            }
            "long_first" => {
                // Kernels compile and an 8K first frame renders, with nothing to report.
                beats(&mut s, GIVE_UP).unwrap();
                write_frame(&mut s, &written(1, 1)).unwrap();
                done(&mut s);
            }
            "still" => {
                // An in-memory render.frame reports no frame at all.
                beats(&mut s, GIVE_UP).unwrap();
                done(&mut s);
            }
            "tail" => {
                // All three frames, fast (limit: the floor or 10 beats), then 4K frame stats far
                // longer in all, each step within the limit, then an MP4 encode that reports nothing
                // for far longer than the limit.
                last_frames(&mut s);
                for _ in 0..20 {
                    beats(&mut s, 9).unwrap();
                    write_frame(&mut s, &step("stats")).unwrap();
                }
                write_frame(&mut s, &step(ENCODE_STAGE)).unwrap();
                beats(&mut s, GIVE_UP).unwrap();
                write_frame(&mut s, &step(ENCODED_STAGE)).unwrap();
                done(&mut s);
            }
            "stats_stall" => {
                // All three frames, two frames' stats, then nothing but heartbeats.
                last_frames(&mut s);
                for _ in 0..2 {
                    beats(&mut s, 1).unwrap();
                    write_frame(&mut s, &step("stats")).unwrap();
                }
                if beats(&mut s, GIVE_UP).is_ok() {
                    done(&mut s);
                }
                let _: Result<Option<Request>, _> = read_frame(&mut s);
            }
            "bystander" => done(&mut s),
            _ => unreachable!("{role}"),
        }
    }

    fn stall_lane(name: &str, role: &str, logs: Option<&Logs>) -> Lane {
        let mut cmd = Command::new(std::env::current_exe().unwrap());
        cmd.arg(name)
            .args(["--exact", "--nocapture"])
            .env(STALL_ROLE, role)
            .stdout(Stdio::null());
        let mut lane = Lane::spawn(cmd, logs).unwrap();
        lane.clock = Clock::Beats(0, Duration::from_secs(1));
        lane
    }

    fn render(
        local: &mut Local,
        op: Operation,
        frames: Option<(i32, i32)>,
    ) -> Result<Outcome, CommandError> {
        local.execute(Task {
            #[cfg(feature = "farm")]
            farm_job: None,
            op,
            params: json!({}),
            scene: Scene::Exact {
                revision: 1,
                digest: 0,
                routing: vec![],
                document_path: None,
            },
            scratch: std::env::temp_dir(),
            config: BaConfig {
                render_stall_secs: 2,
                ..Default::default()
            },
            frames,
            extensions: Vec::new(),
            metal_tile_cap: None,
        })
    }

    /// Run `author` in a process of its own, as production does: other daemon unit tests set
    /// process-wide STOPPING, which cancels every render. Each renderer is a process too.
    fn stall_test(name: &str, author: impl FnOnce()) {
        match std::env::var(STALL_ROLE).as_deref() {
            Ok("author") => author(),
            Ok(role) => stall_peer(role),
            Err(_) => {
                let status = Command::new(std::env::current_exe().unwrap())
                    .arg(name)
                    .args(["--exact", "--nocapture"])
                    .env(STALL_ROLE, "author")
                    .status()
                    .unwrap();
                assert!(status.success(), "stall test author: {status}");
            }
        }
    }

    #[test]
    fn a_heartbeating_renderer_that_writes_no_frame_is_stopped_as_stalled() {
        const NAME: &str =
            "renderer::tests::a_heartbeating_renderer_that_writes_no_frame_is_stopped_as_stalled";
        stall_test(NAME, || {
            let dir = std::env::temp_dir().join(format!("ba-stall-logs-{}", std::process::id()));
            let _ = std::fs::remove_dir_all(&dir);
            let logs = Logs {
                dir: dir.clone(),
                session: "shot".into(),
            };
            let mut local = Local::new(&Default::default());
            let stuck = stall_lane(NAME, "stuck", Some(&logs));
            let pid = stuck.child.id();
            let log = dir.join(format!("shot.renderer-{pid}.log"));
            assert_eq!(stuck.log, Some(worker_log::Destination::File(log.clone())));
            local.lane = Some(stuck);
            // Another session's renderer, alive through all of this.
            let mut other = Local::new(&Default::default());
            other.lane = Some(stall_lane(NAME, "bystander", None));

            let err = match render(&mut local, Operation::Sequence, Some((6, 1))) {
                Ok(_) => panic!("a renderer that stopped writing frames rendered"),
                Err(err) => err,
            };
            assert_eq!(err.code, ErrorCode::Timeout, "{err:?}");
            // Frame 7 was written; the next one of the range stalled.
            assert!(
                err.message.starts_with("GPU render stalled on frame 8:"),
                "{}",
                err.message
            );
            assert!(
                err.message.contains("last frame written: 7 (1 of 9)"),
                "{}",
                err.message
            );
            assert!(
                err.message.contains(&log.display().to_string()),
                "{}",
                err.message
            );
            let details = err.details.unwrap();
            assert_eq!(details["frame"], 8);
            assert_eq!(details["worker_pid"], pid);
            assert_eq!(details["worker_log"], json!(log));
            // The lane is gone and its process ended by pid; the other renderer still works.
            assert!(local.lane.is_none());
            assert!(gpu::state(true, false)["worker_pid"].is_null());
            assert!(matches!(
                render(&mut other, Operation::Sequence, Some((6, 1))),
                Ok(Outcome::Rendered(_))
            ));
            // The same executor serves the next render on a fresh renderer.
            local.lane = Some(stall_lane(NAME, "bystander", None));
            assert!(matches!(
                render(&mut local, Operation::Sequence, Some((6, 1))),
                Ok(Outcome::Rendered(_))
            ));
            // The stuck renderer's stderr is in its log. Its copier finishes once the pipe closes;
            // the wait only guards against a hung gate, nothing measures it.
            let deadline = Instant::now() + Duration::from_secs(60);
            while !std::fs::read_to_string(&log)
                .unwrap_or_default()
                .contains("waiting for a pipeline nobody builds")
            {
                assert!(
                    Instant::now() < deadline,
                    "no renderer stderr in {}",
                    log.display()
                );
                std::thread::yield_now();
            }
            std::fs::remove_dir_all(&dir).unwrap();
        });
    }

    #[test]
    fn slow_steady_frames_and_admission_waits_are_never_a_stall() {
        const NAME: &str = "renderer::tests::slow_steady_frames_and_admission_waits_are_never_a_stall";
        stall_test(NAME, || {
            let mut local = Local::new(&Default::default());
            local.lane = Some(stall_lane(NAME, "steady", None));
            assert!(matches!(
                render(&mut local, Operation::Sequence, Some((7, 1))),
                Ok(Outcome::Rendered(_))
            ));
            assert!(local.lane.is_some());
        });
    }

    #[test]
    fn a_long_first_frame_is_never_timed() {
        const NAME: &str = "renderer::tests::a_long_first_frame_is_never_timed";
        stall_test(NAME, || {
            let mut local = Local::new(&Default::default());
            local.lane = Some(stall_lane(NAME, "long_first", None));
            assert!(matches!(
                render(&mut local, Operation::Sequence, Some((1, 1))),
                Ok(Outcome::Rendered(_))
            ));
            assert!(local.lane.is_some());
        });
    }

    #[test]
    fn a_single_frame_without_progress_is_never_timed() {
        const NAME: &str = "renderer::tests::a_single_frame_without_progress_is_never_timed";
        stall_test(NAME, || {
            let mut local = Local::new(&Default::default());
            local.lane = Some(stall_lane(NAME, "still", None));
            assert!(matches!(
                render(&mut local, Operation::Frame, Some((1, 1))),
                Ok(Outcome::Rendered(_))
            ));
            assert!(local.lane.is_some());
        });
    }

    #[test]
    fn watchdog_tracks_sparse_repairs_and_fully_cached_jobs() {
        const NAME: &str = "renderer::tests::watchdog_tracks_sparse_repairs_and_fully_cached_jobs";
        stall_test(NAME, || {
            for role in ["sparse", "all_hits"] {
                let mut local = Local::new(&Default::default());
                local.lane = Some(stall_lane(NAME, role, None));
                let Err(error) = render(&mut local, Operation::Sequence, Some((7, 1))) else {
                    panic!("missed {role} stall")
                };
                assert_eq!(error.code, ErrorCode::Timeout);
                let details = error.details.unwrap();
                if role == "sparse" {
                    assert!(
                        error.message.starts_with("GPU render stalled on frame 12:"),
                        "{}",
                        error.message
                    );
                    assert_eq!(details["frame"], 12);
                    assert_eq!(details["last_frame"], 7);
                    assert_eq!(details["frames_done"], 7);
                } else {
                    assert!(
                        error
                            .message
                            .starts_with("GPU render stalled after its last frame:"),
                        "{}",
                        error.message
                    );
                    assert_eq!(details["frame"], Value::Null);
                    assert_eq!(details["frames_done"], 9);
                }
                assert!(local.lane.is_none());
            }
        });
    }

    #[test]
    fn a_stall_in_the_frame_stats_is_stopped() {
        const NAME: &str = "renderer::tests::a_stall_in_the_frame_stats_is_stopped";
        stall_test(NAME, || {
            let mut local = Local::new(&Default::default());
            local.lane = Some(stall_lane(NAME, "stats_stall", None));
            let err = match render(&mut local, Operation::Sequence, Some((7, 1))) {
                Ok(_) => panic!("a renderer stuck in its frame stats rendered"),
                Err(err) => err,
            };
            assert_eq!(err.code, ErrorCode::Timeout, "{err:?}");
            assert!(
                err.message
                    .starts_with("GPU render stalled after its last frame:"),
                "{}",
                err.message
            );
            assert!(local.lane.is_none());
        });
    }

    #[test]
    fn work_after_the_last_frame_is_progress() {
        const NAME: &str = "renderer::tests::work_after_the_last_frame_is_progress";
        stall_test(NAME, || {
            let mut local = Local::new(&Default::default());
            local.lane = Some(stall_lane(NAME, "tail", None));
            assert!(matches!(
                render(&mut local, Operation::Sequence, Some((7, 1))),
                Ok(Outcome::Rendered(_))
            ));
            assert!(local.lane.is_some());
        });
    }

    #[test]
    fn changed_camera_refuses_a_byte_identical_stage() {
        let mut expected = vec![None; ROUTING.len()];
        let index = ROUTING
            .iter()
            .position(|p| *p == "scene.camera.name")
            .unwrap();
        expected[index] = Some("Hero".into());
        let mut actual = expected.clone();
        actual[index] = Some("Cutaway".into());
        let err = verify_routing(&expected, &actual).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidState);
        assert_eq!(
            err.details.unwrap()["first_difference"]["section"],
            "scene.camera.name"
        );
    }

    #[cfg(feature = "farm")]
    #[test]
    fn cancelled_publisher_rolls_back_before_returning_to_author() {
        use ba_commands::handlers::render::PUBLISH_STAGE;
        use std::fs;
        const NAME: &str = "renderer::tests::cancelled_publisher_rolls_back_before_returning_to_author";
        let root = ba_protocol::platform::runtime_dir();
        match std::env::var(STALL_ROLE).as_deref() {
            Ok("publisher") => {
                let mut socket = inherited().unwrap();
                assert!(matches!(next(&mut socket), Request::Execute(..)));
                let files = ["one", "two"].map(|name| (root.join("src"), root.join(name)));
                ba_supervisor::farm::publication::publish(&root, &files, || {
                    if fs::read(root.join("one")).unwrap() == b"new" {
                        write_frame(&mut &socket, &step(PUBLISH_STAGE)).unwrap();
                        // The author must kill this process between renames.
                        let _: Result<Option<Request>, _> = read_frame(&mut &socket);
                    }
                    false
                })
                .unwrap();
            }
            Ok("author") => {
                fs::write(root.join("src"), b"new").unwrap();
                for name in ["one", "two"] {
                    fs::write(root.join(name), b"old").unwrap();
                }
                let cancel = Arc::new(AtomicBool::new(false));
                let scope = Arc::new(jobs::JobScope::new("test", cancel.clone(), move |e| {
                    if e.stage == PUBLISH_STAGE {
                        cancel.store(true, std::sync::atomic::Ordering::SeqCst);
                    }
                }));
                let mut local = Local::new(&Default::default());
                local.lane = Some(stall_lane(NAME, "publisher", None));
                let result = jobs::with_job_scope(scope, || {
                    local.execute(Task {
                        farm_job: None,
                        op: Operation::Sequence,
                        params: json!({}),
                        scene: Scene::Exact {
                            revision: 1,
                            digest: 0,
                            routing: vec![],
                            document_path: None,
                        },
                        scratch: root.clone(),
                        config: BaConfig {
                            farm: true,
                            ..Default::default()
                        },
                        frames: Some((1, 1)),
                        extensions: Vec::new(),
                        metal_tile_cap: None,
                    })
                });
                assert!(matches!(result,Err(e) if e.code==ErrorCode::JobCancelled));
                for name in ["one", "two"] {
                    assert_eq!(fs::read(root.join(name)).unwrap(), b"old");
                }
                assert!(!root.join("farm/finish.journal").exists());
            }
            _ => {
                let dir = tempfile::tempdir().unwrap();
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([NAME, "--exact", "--nocapture"])
                    .env(STALL_ROLE, "author")
                    .env("BAKU_RUNTIME_DIR", dir.path())
                    .status()
                    .unwrap();
                assert!(status.success());
            }
        }
    }
    #[test]
    fn metal_watchdog_failure_retires_wedged_renderer_immediately() {
        const ROLE: &str = "RENDER_WATCHDOG_RETIRE_ROLE";
        const NAME: &str =
            "renderer::tests::metal_watchdog_failure_retires_wedged_renderer_immediately";
        match std::env::var(ROLE).as_deref() {
            Ok("peer") => {
                let mut s = inherited().unwrap();
                // 1. Generic BlenderError: lane stays alive for the next request.
                let _ = next(&mut s);
                write_frame(
                    &mut s,
                    &Message::Failed(
                        CommandError::new(ErrorCode::BlenderError, "generic shader warning").to_body(),
                    ),
                )
                .unwrap();
                // 2. macOS Metal ImpactingInteractivity watchdog error: parent must retire & kill us.
                let _ = next(&mut s);
                write_frame(
                    &mut s,
                    &Message::Failed(
                        CommandError::new(
                            ErrorCode::BlenderError,
                            "Command buffer not completed. status = 5. Error Domain=MTLCommandBufferErrorDomain Code=1 \"Impacting Interactivity (0000000e:kIOGPUCommandBufferCallbackErrorImpactingInteractivity)\"",
                        )
                        .to_body(),
                    ),
                )
                .unwrap();
                // Block until terminated by parent.
                let _ = read_frame::<_, Request>(&mut s);
            }
            Ok("author") => {
                let mut cmd = Command::new(std::env::current_exe().unwrap());
                cmd.env(ROLE, "peer")
                    .args([NAME, "--exact", "--nocapture"])
                    .stdout(Stdio::null());
                let lane = Lane::spawn(cmd, None).unwrap();
                let mut local = Local::new(&Default::default());
                local.lane = Some(lane);

                let err1 = local.send(Request::Reserve, None).err().unwrap();
                assert_eq!(err1.code, ErrorCode::BlenderError);
                assert!(
                    local.lane.is_some(),
                    "non-watchdog error must keep warm lane alive"
                );

                let err2 = local.send(Request::Reserve, None).err().unwrap();
                assert_eq!(err2.code, ErrorCode::BlenderError);
                assert!(
                    render::metal_watchdog::is_metal_watchdog_error(&err2),
                    "expected Metal watchdog error: {err2:?}"
                );
                assert!(
                    local.lane.is_none(),
                    "Metal watchdog error must immediately retire wedged renderer lane"
                );
            }
            _ => {
                let status = Command::new(std::env::current_exe().unwrap())
                    .args([NAME, "--exact", "--nocapture"])
                    .env(ROLE, "author")
                    .status()
                    .unwrap();
                assert!(
                    status.success(),
                    "metal watchdog retire test failed: {status}"
                );
            }
        }
    }

    #[test]
    fn gpu_info_json_and_probe_info_match_session_schema() {
        let cpu = NativeEngine::init_default(false).unwrap();
        let cpu_info: Value = serde_json::from_str(&cpu.gpu_info_json().unwrap()).unwrap();
        assert_eq!(cpu_info["enabled"], false);
        assert_eq!(cpu_info["backend"], "NONE");

        let gpu_eng = NativeEngine::init_default(true).unwrap();
        let gpu_info: Value = serde_json::from_str(&gpu_eng.gpu_info_json().unwrap()).unwrap();
        assert_eq!(gpu_info["enabled"], true);
        assert_eq!(gpu_info["backend"], "lazy");

        let probe = WorkerProbe {
            device: "METAL".into(),
            version: "ba-cycles-worker BSG1 Cycles 5.3.0".into(),
            renderer: Some("Apple M5 Max (GPU - 40 cores)".into()),
            vendor: Some("Apple".into()),
        };
        let merged = build_gpu_info(&gpu_eng, &probe).unwrap();
        assert_eq!(merged["enabled"], true);
        assert_eq!(merged["backend"], "METAL");
        assert_eq!(merged["renderer"], "Apple M5 Max (GPU - 40 cores)");
        assert_eq!(merged["vendor"], "Apple");
        assert_eq!(merged["version"], "ba-cycles-worker BSG1 Cycles 5.3.0");

        // Verify all required gpu fields in session.info / session.ping specs are covered.
        let specs = SpecRegistry::load_all();
        let mut state = merged.clone();
        state["cycles_device"] = json!("METAL");
        for cmd in ["session.ping", "session.info"] {
            let schema = &specs.get(cmd).unwrap().result_schema["properties"]["gpu"];
            for req in schema["required"].as_array().unwrap() {
                let key = req.as_str().unwrap();
                assert!(
                    !state[key].is_null(),
                    "{cmd} gpu required field '{key}' missing from {state}"
                );
            }
            assert!(state["backend"].is_string());
        }
    }

    #[cfg(unix)]
    fn platform_gpu() -> &'static str {
        if cfg!(target_os = "macos") {
            "METAL"
        } else {
            "OPTIX"
        }
    }

    #[test]
    fn probe_candidates_match_supported_gpu_backends() {
        let expected = if cfg!(target_os = "macos") {
            vec!["METAL"]
        } else {
            vec!["OPTIX", "CUDA", "HIP"]
        };
        for req in ["AUTO", "", "auto"] {
            assert_eq!(probe_candidates(req), expected, "{req}");
        }
        assert!(probe_candidates("CPU").is_empty());
        assert!(probe_candidates("ONEAPI").is_empty());
        if cfg!(target_os = "macos") {
            assert!(probe_candidates("OPTIX").is_empty());
            assert!(probe_candidates("CUDA").is_empty());
            assert!(probe_candidates("HIP").is_empty());
        } else {
            assert!(probe_candidates("METAL").is_empty());
            assert_eq!(probe_candidates("HIP"), ["HIP"]);
        }
    }

    #[cfg(unix)]
    #[test]
    fn probe_worker_rejects_missing_or_unusable_gpu_and_parses_device() {
        use std::os::unix::fs::PermissionsExt;
        let dir = std::env::temp_dir().join(format!("ba-probe-test-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        std::fs::create_dir_all(&dir).unwrap();

        // Missing executable -> InvalidState.
        let err = probe_worker_for_device(&dir.join("missing"), "AUTO").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidState, "{err:?}");

        let write_script = |name: &str, body: &str| {
            let path = dir.join(name);
            std::fs::write(&path, format!("#!/bin/sh\n{body}\n")).unwrap();
            std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
            path
        };

        // Missing 'serve' feature -> InvalidState.
        let no_serve = write_script(
            "no-serve",
            "echo 'ba-cycles-worker 5.3.0'\necho 'features=aovs,bake'",
        );
        let err = probe_worker_for_device(&no_serve, "AUTO").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidState, "{err:?}");

        // Probing CPU or an unsupported backend must not spawn the worker.
        let marker = dir.join("invoked");
        let spy = write_script("spy", &format!("touch '{}'\nexit 1", marker.display()));
        for unsupported in ["CPU", "ONEAPI"] {
            let err = probe_worker_for_device(&spy, unsupported).unwrap_err();
            assert_eq!(err.code, ErrorCode::InvalidState, "{unsupported}: {err:?}");
            assert!(!marker.exists(), "{unsupported} must not spawn worker");
        }

        // No usable GPU device -> InvalidState with a reason the author can
        // distinguish from an unrelated replica failure.
        let no_gpu = write_script(
            "no-gpu",
            r#"if [ "$1" = "--version" ]; then
      echo 'ba-cycles-worker 5.3.0'
      echo 'features=serve'
      exit 0
    fi
    echo "ba-cycles-worker: requested device unavailable: $4" >&2
    exit 1"#,
        );
        let err = probe_worker_for_device(&no_gpu, "AUTO").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidState, "{err:?}");
        assert_eq!(err.details.unwrap()["reason"], "cycles_gpu_unavailable");

        // Usable GPU device -> parsed renderer, vendor and version.
        let gpu = write_script(
            "ok-gpu",
            r#"if [ "$1" = "--version" ]; then
      echo 'ba-cycles-worker BSG1 Cycles 5.3.0'
      echo 'features=aovs,serve'
      exit 0
    fi
    if [ "$4" = "METAL" ]; then
      echo 'device=Apple M5 Max (GPU - 40 cores) id=METAL_0' >&2
    else
      echo "device=NVIDIA RTX 5090 id=${4}_0" >&2
    fi"#,
        );
        let backend = platform_gpu();
        let found = probe_worker_for_device(&gpu, backend).unwrap();
        assert_eq!(found.device, backend);
        assert_eq!(found.version, "ba-cycles-worker BSG1 Cycles 5.3.0");
        if cfg!(target_os = "macos") {
            assert_eq!(found.vendor.as_deref(), Some("Apple"));
            assert_eq!(
                found.renderer.as_deref(),
                Some("Apple M5 Max (GPU - 40 cores)")
            );
        } else {
            assert_eq!(found.vendor.as_deref(), Some("NVIDIA"));
            assert_eq!(found.renderer.as_deref(), Some("NVIDIA RTX 5090"));
        }

        // Replica::set_device probes the worker for non-CPU devices, refuses with
        // InvalidState leaving config untouched on failure, and skips probing for CPU.
        let make_replica = |session: &str, worker: std::path::PathBuf, initial: &str| Replica {
            #[cfg(any(target_os = "linux", target_os = "macos"))]
            external: None,
            worker,
            engine: NativeEngine::init_default(true).unwrap(),
            commands: HandlerRegistry::new(),
            specs: SpecRegistry::load_all(),
            state: SessionState::new(session),
            config: BaConfig {
                cycles_device: initial.to_owned(),
                ..Default::default()
            },
            revision: None,
            changed: None,
            render_data: None,
            pressure_read: Instant::now(),
            identity: json!({}),
        };

        let mut failing = make_replica("set-device-failing", no_gpu.clone(), "CPU");
        let err = failing.set_device(backend).unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidState, "{err:?}");
        assert_eq!(failing.config.cycles_device, "CPU");
        let err = failing.set_device("HIP").unwrap_err();
        assert_eq!(err.code, ErrorCode::InvalidState, "{err:?}");
        assert_eq!(failing.config.cycles_device, "CPU");
        drop(failing);

        let mut spy_replica = make_replica("set-device-cpu", spy, backend);
        spy_replica.set_device("CPU").unwrap();
        assert_eq!(spy_replica.config.cycles_device, "CPU");
        assert!(!marker.exists(), "set_device(CPU) must not spawn worker");
        drop(spy_replica);

        let mut working = make_replica("set-device-working", gpu, "CPU");
        working.set_device(backend).unwrap();
        assert_eq!(working.config.cycles_device, backend);
        drop(working);

        let _ = std::fs::remove_dir_all(&dir);
    }
}
