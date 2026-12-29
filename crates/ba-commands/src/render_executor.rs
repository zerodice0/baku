//! Actor-side render dispatch. The author owns the public job, session and
//! scratch. The lane owns device initialization, admission and rendering.
//! Local lanes use private exact-save files; a remote executor seals these into
//! an immutable bundle and materializes its results before returning.
use crate::CommandContext;
use crate::handlers::{gpu, jobs};
use ba_core::dom::NativeEngine;
use ba_protocol::{BaConfig, CommandError, ErrorCode, ProgressEvent};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::{
    cell::RefCell,
    path::PathBuf,
    sync::{
        Arc, Mutex,
        atomic::{AtomicBool, Ordering},
        mpsc,
    },
    time::{Duration, Instant},
};

#[derive(Clone, Copy, Debug, Serialize, Deserialize)]
pub enum Operation {
    Frame,
    Preview,
    Sequence,
    Sheet,
    Bake,
    BakeImage,
}

/// Frame-only incremental sync delta for a warm render replica whose authored
/// scene revision matches the author engine. Falls back to `Scene::Exact` via
/// `Outcome::NeedBase` on any base-revision or routing mismatch.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct Delta {
    pub base_revision: u64,
    pub revision: u64,
    pub frame: i32,
    pub subframe: f32,
    pub routing: Vec<Option<String>>,
}

/// Author-side record of the last scene base confirmed on the warm replica.
#[derive(Clone, Debug)]
pub(crate) struct ReplicaSync {
    pub revision: u64,
    pub authored_rev: u64,
    pub document_generation: u64,
}

#[derive(Serialize, Deserialize)]
pub enum Scene {
    Exact {
        revision: u64,
        digest: u64,
        routing: Vec<Option<String>>,
        #[serde(default, skip_serializing_if = "Option::is_none")]
        document_path: Option<PathBuf>,
    },
    Patch(Delta),
}

/// Integrity of the private transport file, distinct from the canonical
/// datablock digests used for persistent caches and recovery.
pub fn staged_digest(path: &std::path::Path) -> std::io::Result<u64> {
    let mut hash = blake3::Hasher::new();
    hash.update_reader(std::fs::File::open(path)?)?;
    Ok(u64::from_le_bytes(
        hash.finalize().as_bytes()[..8].try_into().unwrap(),
    ))
}

/// Also check the live scene after reopening on a replica. The byte digest
/// alone does not check which active scene, frame or camera was selected.
pub const ROUTING: &[&str] = &[
    "scene.name",
    "scene.frame_current",
    "scene.frame_subframe",
    "scene.camera.name",
    "scene.render.engine",
    "scene.render.resolution_x",
    "scene.render.resolution_y",
    "scene.render.resolution_percentage",
];

pub fn routing(engine: &NativeEngine) -> Vec<Option<String>> {
    ROUTING
        .iter()
        .map(|path| engine.rna_get_json(path).ok())
        .collect()
}

#[derive(Serialize, Deserialize)]
pub struct Task {
    #[cfg(feature = "farm")]
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub farm_job: Option<String>,
    pub op: Operation,
    pub params: Value,
    pub scene: Scene,
    pub scratch: PathBuf,
    pub config: BaConfig,
    /// The first frame and stride when the operation renders a regular range, so a stalled
    /// render can name the frame it stopped on.
    pub frames: Option<(i32, i32)>,
    /// Extensions the author has loaded, for scenes whose actors they evaluate.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub extensions: Vec<PathBuf>,
    /// Reactive macOS Metal Cycles tile-size cap applied only after an actual
    /// `ImpactingInteractivity` / `InnocentVictim` reset. `None` on normal renders.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub metal_tile_cap: Option<i32>,
}

pub enum Outcome {
    Rendered(Value),
    /// Sync succeeded but the handler rejected the parameters before rendering.
    Rejected(CommandError),
    /// The replica did not match before rendering started. Never retry
    /// after dispatching pixels or losing the renderer's reply.
    NeedBase,
}

impl Outcome {
    /// None is the only retryable outcome: no render has been submitted.
    /// A handler rejection still acknowledges the delivered revision.
    fn reply(self) -> Option<Result<Value, CommandError>> {
        match self {
            Self::Rendered(value) => Some(Ok(value)),
            Self::Rejected(err) => Some(Err(err)),
            Self::NeedBase => None,
        }
    }
}

/// Progress deadline of one direct render.
pub trait RenderWatch: Send {
    /// A progress report of the render; `queued` while it waits for GPU admission or kernels.
    fn progress(&mut self, event: &ProgressEvent, queued: bool);
    /// The frames the render still has to draw.
    fn plan(&mut self, frames: Vec<i32>);
    /// The error a render past its deadline fails with, None while it is within it.
    fn expired(&self, worker_pid: Option<u32>) -> Option<CommandError>;
}

/// A Cycles render this process runs itself, through the ba-cycles-worker child, instead of
/// sending the document to a renderer process.
pub struct Direct {
    /// A private copy of the author's document (`NativeEngine::render_candidate`), with GPU
    /// rendering enabled and the warm worker installed.
    pub engine: NativeEngine,
    pub watch: Box<dyn RenderWatch>,
}

/// The local implementation leases a process through the owning actor.
/// A remote backend maps the same revision and operation to a sealed
/// bundle; Task and its host paths are deliberately not a network protocol.
pub trait RenderExecutor {
    /// Discard the warm replica when its document is closed.
    fn reset(&mut self) {}
    /// Reserve a lane. True if it is warm for this connection.
    fn reserve(&mut self, config: &BaConfig) -> Result<bool, CommandError>;
    fn configure(&mut self, device: &str) -> Result<(), CommandError>;
    fn execute(&mut self, task: Task) -> Result<Outcome, CommandError>;
    fn tick(&mut self);
    /// Lease what a Cycles render of `author` needs to run in this process. None: render it
    /// through the lane (the default, and whenever a renderer process is already warm).
    fn begin_direct(
        &mut self,
        _author: &NativeEngine,
        _config: &BaConfig,
        _frames: Option<(i32, i32)>,
    ) -> Result<Option<Direct>, CommandError> {
        Ok(None)
    }
    /// Return the lease of [`Self::begin_direct`]. `keep_worker` is false when the worker's
    /// render was stopped or its GPU device failed, so it must not render again.
    fn end_direct(&mut self, _engine: NativeEngine, _keep_worker: bool) {}

    fn tick_with_engine(&mut self, _engine: &mut NativeEngine) {
        self.tick();
    }
    /// The identity of the renderer that last ran a task for this session (GPU, driver, compute
    /// runtimes, Cycles devices), as that renderer reported it; None before the first. Never
    /// reserves or starts a renderer.
    fn identity(&self) -> Option<Value>;
}

thread_local! {
    static EXECUTOR: RefCell<Option<Box<dyn RenderExecutor>>> = const { RefCell::new(None) };
}

pub fn install(executor: Option<Box<dyn RenderExecutor>>) {
    EXECUTOR.with_borrow_mut(|slot| *slot = executor);
}

pub fn enabled() -> bool {
    EXECUTOR.with_borrow(Option::is_some)
}

pub fn tick() {
    EXECUTOR.with_borrow_mut(|e| {
        if let Some(e) = e {
            e.tick();
        }
    });
}

pub fn tick_with_engine(engine: &mut NativeEngine) {
    EXECUTOR.with_borrow_mut(|e| {
        if let Some(e) = e {
            e.tick_with_engine(engine);
        }
    });
}


pub(crate) fn reset() {
    EXECUTOR.with_borrow_mut(|executor| {
        if let Some(executor) = executor {
            executor.reset();
        }
    });
}

fn using<T>(
    f: impl FnOnce(&mut dyn RenderExecutor) -> Result<T, CommandError>,
) -> Result<T, CommandError> {
    EXECUTOR.with_borrow_mut(|slot| {
        let executor = slot
            .as_deref_mut()
            .ok_or_else(|| CommandError::new(ErrorCode::InternalError, "renderer not installed"))?;
        let result = f(executor);
        // Also runs for a nested render, before the rest of a script.
        executor.tick();
        result
    })
}

/// [`RenderExecutor::identity`] of the installed executor; None in a session without one.
pub fn identity() -> Option<Option<Value>> {
    EXECUTOR.with_borrow(|e| e.as_ref().map(|e| e.identity()))
}

pub(crate) fn named_gpu_backend(device: &str) -> bool {
    matches!(device, "OPTIX" | "CUDA" | "HIP" | "ONEAPI" | "METAL")
}

fn render_device_preference<'a>(configured: &'a str, requested: &'a str) -> &'a str {
    if named_gpu_backend(requested) {
        requested
    } else if requested == "GPU" && configured == "CPU" {
        "AUTO"
    } else {
        configured
    }
}

fn configure_backend(executor: &mut dyn RenderExecutor, backend: &str) -> Result<(), CommandError> {
    let state = crate::handlers::gpu::state(false, true);
    if !named_gpu_backend(backend) || state["cycles_device"] != backend {
        executor.configure(backend)?;
    }
    Ok(())
}

/// Resolve the same preference that the next render task will apply.
#[cfg(feature = "farm")]
pub(crate) fn farm_device(config: &BaConfig, requested: &str) -> Result<Value, CommandError> {
    let preference = render_device_preference(&config.cycles_device, requested);
    let override_config = (preference != config.cycles_device).then(|| {
        let mut config = config.clone();
        config.cycles_device = preference.to_owned();
        config
    });
    let config = override_config.as_ref().unwrap_or(config);
    using(|executor| {
        let warm = executor.reserve(config)?;
        if warm {
            configure_backend(executor, preference)?;
        }
        Ok(crate::handlers::gpu::state(false, true))
    })
}

pub fn probe(config: &BaConfig) -> Result<(), CommandError> {
    using(|e| e.reserve(config).map(|_| ()))
}

pub fn configure(config: &BaConfig) -> Result<(), CommandError> {
    using(|e| e.configure(&config.cycles_device))
}

fn cleanup(result: std::io::Result<()>) {
    if let Err(err) = result
        && err.kind() != std::io::ErrorKind::NotFound
    {
        eprintln!("[baku] renderer scratch cleanup: {err}");
    }
}

#[derive(Default)]
struct Phases {
    inputs: f64,
    reserve: f64,
    patch: Option<f64>,
    stage: Option<f64>,
    worker: Option<f64>,
}

fn since(start: Instant) -> f64 {
    start.elapsed().as_secs_f64() * 1000.0
}

/// Run `render` under the job scope a renderer process would give it: progress reaches the
/// caller's job and the deadline, cancellation stops it, and a stall fails it. The second
/// value is that stall.
fn run_watched(
    watch: Box<dyn RenderWatch>,
    engine: &mut NativeEngine,
    render: impl FnOnce(&mut NativeEngine) -> Result<Value, CommandError>,
) -> (Result<Value, CommandError>, Option<CommandError>) {
    /// How often a cancellation or the deadline is looked at.
    const POLL: Duration = Duration::from_millis(20);
    let outer = jobs::current_scope();
    let cancelled = outer.as_ref().map(|job| job.cancel_handle());
    let is_set = |flag: &Option<Arc<AtomicBool>>| {
        flag.as_ref().is_some_and(|flag| flag.load(Ordering::SeqCst))
    };
    // Its own flag, so that a stall stops the render without cancelling the caller's job.
    let stop = Arc::new(AtomicBool::new(is_set(&cancelled)));
    let watch = Arc::new(Mutex::new(watch));
    let job_id = outer
        .as_ref()
        .map_or_else(|| "render".to_owned(), |job| job.job_id.clone());
    let (progress, plan) = (watch.clone(), watch.clone());
    let scope = jobs::JobScope::new(job_id, stop.clone(), move |event| {
        progress.lock().unwrap_or_else(|e| e.into_inner()).progress(
            &event,
            gpu::waiting().is_some() || event.stage == gpu::KERNEL_COMPILE,
        );
        let Some(job) = &outer else { return };
        if event.stage == "render" || event.stage == crate::handlers::render::CACHE_HIT_STAGE {
            job.record_frame_stage(
                event.frame,
                event.frames_done,
                event.total_frames,
                event.progress,
                &event.stage,
            );
        } else {
            job.record_progress(
                event.frames_done,
                event.total_frames,
                event.progress,
                &event.stage,
            );
        }
    })
    .with_frame_plan(move |pending| {
        plan.lock()
            .unwrap_or_else(|e| e.into_inner())
            .plan(pending.to_vec());
    });
    let token = engine.cancel_token();
    let (done, finished) = mpsc::channel::<()>();
    std::thread::scope(|threads| {
        let monitor = threads.spawn(move || {
            let mut stall = None;
            while finished.recv_timeout(POLL) == Err(mpsc::RecvTimeoutError::Timeout) {
                if stall.is_none() {
                    stall = watch
                        .lock()
                        .unwrap_or_else(|e| e.into_inner())
                        .expired(gpu::direct_worker_pid());
                }
                // Repeated: a render that starts after one cancel call does not see it.
                if stall.is_some() || is_set(&cancelled) {
                    stop.store(true, Ordering::SeqCst);
                    token.cancel();
                }
            }
            stall
        });
        let result = jobs::with_job_scope(Arc::new(scope), || render(engine));
        drop(done);
        let stall = monitor
            .join()
            .unwrap_or_else(|panic| std::panic::resume_unwind(panic));
        (result, stall)
    })
}

/// A running direct render. Returns its lease however the render ends; one that unwinds
/// leaves a worker nobody may use again.
struct Leased {
    engine: Option<NativeEngine>,
    observer: Option<fn(Option<u32>)>,
    keep_worker: bool,
}

impl Drop for Leased {
    fn drop(&mut self) {
        ba_core::dom::render::observe_cycles_worker(self.observer);
        let Some(engine) = self.engine.take() else {
            return;
        };
        EXECUTOR.with_borrow_mut(|slot| {
            if let Some(executor) = slot.as_deref_mut() {
                executor.end_direct(engine, self.keep_worker);
                executor.tick();
            }
        });
    }
}

/// Report whether a render was interrupted by session shutdown or job cancellation.
pub fn cancelled_error(shutdown: bool) -> CommandError {
    let message = if shutdown {
        "GPU render cancelled (session.shutdown)"
    } else {
        "GPU render cancelled"
    };
    CommandError::new(ErrorCode::JobCancelled, message)
}

/// Render a `CYCLES` call in this process against a private copy of the document, through
/// the isolated ba-cycles-worker child, without saving `.render.blend` for a renderer process
/// that would hold the scene a second time. The author engine is only read. None: the
/// executor renders this call through its lane.
pub fn dispatch_direct(
    ctx: &mut CommandContext<'_>,
    op: Operation,
    params: &Value,
    local: impl Fn(&mut CommandContext<'_>, &Value) -> Result<Value, CommandError>,
) -> Option<Result<Value, CommandError>> {
    let started = Instant::now();
    if let Err(error) = ctx
        .state
        .inputs
        .refresh(ctx.engine)
        .and_then(|()| ctx.state.inputs.verify_render())
    {
        return Some(Err(error));
    }
    let inputs_ms = since(started);

    let requested = params["device"].as_str().unwrap_or("AUTO").to_ascii_uppercase();
    let mut config = ctx.config.clone();
    config.cycles_device =
        render_device_preference(&ctx.config.cycles_device, &requested).to_owned();
    let frames = crate::handlers::render::frame_range(ctx.engine, op, params);

    let renderer_before = identity().flatten();
    let initial_tile_cap = ctx.state.metal_tile_cap;
    let mut active_tile_cap = initial_tile_cap;
    let scratch = ctx.state.scratch_dir.clone();
    crate::handlers::render::metal_watchdog::cleanup_resume(&scratch);
    let _device = crate::handlers::render::keep_cycles_device();

    let mut reserve_ms = 0.0f64;
    let mut worker_ms = 0.0f64;
    let mut retry_index = 0usize;
    let result = loop {
        // Renders are not charged to a script's budget: one that is spent now was spent before.
        if crate::handlers::script::budget_expired() {
            break Err(CommandError::new(
                ErrorCode::Timeout,
                "script.run exhausted its budget during GPU rendering",
            ));
        }
        let reserve_started = Instant::now();
        // Not through `using`: its tick could retire the lease it just took.
        let begun = EXECUTOR.with_borrow_mut(|slot| {
            slot.as_deref_mut()
                .map_or(Ok(None), |e| e.begin_direct(ctx.engine, &config, frames))
        });
        reserve_ms += since(reserve_started);
        let Direct { engine, watch } = match begun {
            Ok(Some(direct)) => direct,
            Ok(None) => return None,
            Err(error) => break Err(error),
        };
        // The render runs with the executor free, so a nested render can reach it.
        let run_started = Instant::now();
        let mut lease = Leased {
            engine: Some(engine),
            observer: ba_core::dom::render::observe_cycles_worker(Some(gpu::direct_worker)),
            keep_worker: false,
        };
        let Some(engine) = lease.engine.as_mut() else {
            unreachable!("installed above")
        };
        let mut state = crate::SessionState::render_replica(scratch.clone());
        // Keyed by content and by revision, so what one render kept serves the next one's
        // private state.
        state.producer_generation = ctx.state.producer_generation;
        state.shot_tiles = std::mem::take(&mut ctx.state.shot_tiles);
        state.digest_cache = std::mem::take(&mut ctx.state.digest_cache);
        let (outcome, stall) = match crate::render_flush::prepare(engine) {
            Err(error) => (Err(error), None),
            Ok(()) => run_watched(watch, engine, |engine| {
                let mut config = config.clone();
                let settings = gpu::settings(&config, true);
                let mut inner = CommandContext {
                    engine,
                    state: &mut state,
                    config: &mut config,
                    registry: ctx.registry,
                    registered_commands: ctx.registered_commands,
                };
                crate::handlers::render::metal_watchdog::with_tile_cap(active_tile_cap, || {
                    gpu::run_isolated(settings, || local(&mut inner, params))
                })
            }),
        };
        ctx.state.shot_tiles = std::mem::take(&mut state.shot_tiles);
        ctx.state.digest_cache = std::mem::take(&mut state.digest_cache);
        worker_ms += since(run_started);

        let cancelled = jobs::is_cancelled();
        let watchdog = outcome
            .as_ref()
            .err()
            .is_some_and(crate::handlers::render::metal_watchdog::is_metal_watchdog_error);
        lease.keep_worker = !watchdog && !cancelled && stall.is_none();
        drop(lease);
        match outcome {
            Ok(value) => break Ok(value),
            Err(_) if cancelled => break Err(cancelled_error(jobs::stopping())),
            Err(error) => {
                if let Some(stall) = stall {
                    // Logged here: the render captured this process's stderr.
                    eprintln!("[baku] {}", stall.message);
                    break Err(stall);
                }
                if watchdog
                    && let Some(cap) = crate::handlers::render::metal_watchdog::retry_tile_cap(
                        initial_tile_cap,
                        retry_index,
                    )
                {
                    eprintln!(
                        "[baku] macOS Metal watchdog reset detected; respawning fresh \
                         worker with tile_size={cap} (retry {})",
                        retry_index + 1
                    );
                    active_tile_cap = Some(cap);
                    retry_index += 1;
                    continue;
                }
                break Err(error);
            }
        }
    };

    crate::handlers::render::metal_watchdog::cleanup_resume(&scratch);
    if renderer_before.is_some() && identity().flatten() != renderer_before {
        ctx.state.producer_generation = ctx.state.producer_generation.wrapping_add(1);
    }
    eprintln!(
        "[baku] render {op:?} {}: inputs {inputs_ms:.2} reserve {reserve_ms:.2} patch - stage - \
         worker {worker_ms:.2} ms",
        if result.is_ok() { "direct" } else { "failed" },
    );
    Some(match result {
        Ok(value) => {
            ctx.state.metal_tile_cap = active_tile_cap;
            Ok(value)
        }
        Err(error) => {
            sweep_frames(op, params);
            Err(error)
        }
    })
}

/// Drop what a failed sequence left unpublished.
fn sweep_frames(op: Operation, params: &Value) {
    if !matches!(op, Operation::Sequence) {
        return;
    }
    if let Some(dir) = params["out_dir"].as_str().filter(|s| !s.is_empty()) {
        ba_frames::sweep(std::path::Path::new(dir));
    }
    if let Some(store) = ba_frames::Store::from_env() {
        store.sweep();
    }
}

pub fn dispatch(
    ctx: &mut CommandContext<'_>,
    op: Operation,
    params: &Value,
) -> Result<Value, CommandError> {
    let mut phases = Phases::default();
    let result = dispatch_timed(ctx, op, params, &mut phases);
    let fmt = |ms: Option<f64>| ms.map_or_else(|| "-".to_owned(), |ms| format!("{ms:.2}"));
    eprintln!(
        "[baku] render {op:?} {}: inputs {:.2} reserve {:.2} patch {} stage {} worker {} ms",
        match (&result, phases.stage) {
            (Err(_), _) => "failed",
            (Ok(_), Some(_)) => "exact",
            (Ok(_), None) => "patch",
        },
        phases.inputs,
        phases.reserve,
        fmt(phases.patch),
        fmt(phases.stage),
        fmt(phases.worker),
    );
    result
}

fn dispatch_timed(
    ctx: &mut CommandContext<'_>,
    op: Operation,
    params: &Value,
    phases: &mut Phases,
) -> Result<Value, CommandError> {
    if matches!(op, Operation::Preview) {
        let frame = ctx.engine.frame();
        crate::handlers::render::ensure_live_snow_frames(ctx, &[frame])?;
    }
    let started = Instant::now();
    ctx.state.inputs.refresh(ctx.engine)?;
    let bake = matches!(op, Operation::Bake | Operation::BakeImage);
    let verify = |inputs: &crate::render_inputs::Inputs, engine: &NativeEngine| {
        if bake {
            inputs.verify_bake(engine, &params["targets"])
        } else {
            inputs.verify_render()
        }
    };
    verify(&ctx.state.inputs, ctx.engine)?;
    phases.inputs = since(started);

    let renderer = identity().flatten();
    let initial_tile_cap = ctx.state.metal_tile_cap;
    let mut active_tile_cap = initial_tile_cap;
    let scratch_for_cleanup = ctx.state.scratch_dir.clone();
    crate::handlers::render::metal_watchdog::cleanup_resume(&scratch_for_cleanup);

    let mut synced_next: Option<ReplicaSync> = None;
    let prev_sync = ctx.state.replica_sync.clone();
    let requested = params["device"].as_str().unwrap_or("AUTO").to_ascii_uppercase();
    let preference = render_device_preference(&ctx.config.cycles_device, &requested);
    let override_config = (preference != ctx.config.cycles_device).then(|| {
        let mut config = ctx.config.clone();
        config.cycles_device = preference.to_owned();
        config
    });
    let config = override_config.as_ref().unwrap_or(ctx.config);
    let result = using(|executor| {
        let started = Instant::now();
        let same = executor.reserve(config)?;
        if same && named_gpu_backend(&requested) {
            configure_backend(executor, &requested)?;
        }
        phases.reserve = since(started);
        let scratch = ctx.state.scratch_dir.clone();
        let frames = crate::handlers::render::frame_range(ctx.engine, op, params);
        let task = |scene, metal_tile_cap| Task {
            #[cfg(feature = "farm")]
            farm_job: if config.farm {
                crate::handlers::jobs::current_job_id()
            } else {
                None
            },
            op,
            params: params.clone(),
            scene,
            scratch: scratch.clone(),
            config: config.clone(),
            frames,
            extensions: ba_ffi::loaded_extension_paths(),
            metal_tile_cap,
        };
        let next_retry_cap = |err: &CommandError, retry_index: usize| -> Option<i32> {
            if bake
                || crate::handlers::jobs::is_cancelled()
                || !crate::handlers::render::metal_watchdog::is_metal_watchdog_error(err)
            {
                return None;
            }
            crate::handlers::render::metal_watchdog::retry_tile_cap(initial_tile_cap, retry_index)
        };
        let mut retry_index = 0usize;

        // Incremental frame-only patch path: when the warm replica already holds
        // this exact authored document revision and no painted images are dirty,
        // send a tiny frame-seek delta instead of staging & reloading .render.blend.
        let cur_authored_rev = ctx.engine.authored_rev();
        let cur_generation = ctx.engine.file_generation();
        if same
            && !bake
            && !ctx.engine.has_dirty_images()
            && let Some(prev) = &prev_sync
            && prev.authored_rev == cur_authored_rev
            && prev.document_generation == cur_generation
        {
            let revision = ctx.engine.snapshot().revision();
            let delta = Delta {
                base_revision: prev.revision,
                revision,
                frame: ctx.engine.frame(),
                subframe: ctx.engine.subframe(),
                routing: routing(ctx.engine),
            };
            let started = Instant::now();
            let outcome = executor.execute(task(Scene::Patch(delta), active_tile_cap));
            phases.patch = Some(since(started));
            match outcome {
                Ok(outcome) => {
                    if let Some(reply) = outcome.reply() {
                        if reply.is_ok() {
                            synced_next = Some(ReplicaSync {
                                revision,
                                authored_rev: cur_authored_rev,
                                document_generation: cur_generation,
                            });
                        }
                        return Ok(reply);
                    }
                    // Outcome::NeedBase -> fall through cleanly to Scene::Exact.
                }
                Err(err) => {
                    if let Some(cap) = next_retry_cap(&err, retry_index) {
                        eprintln!(
                            "[baku] macOS Metal watchdog reset detected; respawning fresh \
                             worker with tile_size={cap} (retry {})",
                            retry_index + 1
                        );
                        active_tile_cap = Some(cap);
                        retry_index += 1;
                    } else {
                        return Err(err);
                    }
                }
            }
        }

        let started = Instant::now();
        let path = scratch.join(".render.blend");
        let pixels = scratch.join(".render-pixels");
        let staged = (|| {
            std::fs::create_dir_all(&scratch).map_err(|e| {
                CommandError::new(
                    ErrorCode::InternalError,
                    format!("create render scratch: {e}"),
                )
            })?;
            crate::render_flush::prepare(ctx.engine)?;
            ctx.state.inputs.refresh(ctx.engine)?;
            ctx.engine
                .file_save_exact(&path)
                .map_err(crate::handlers::session::map_shim_err)?;
            let digest = staged_digest(&path).map_err(|e| {
                CommandError::new(ErrorCode::InternalError, format!("stage render scene: {e}"))
            })?;
            if bake {
                crate::render_bake::capture_bake_inputs(ctx.engine, &pixels, &params["targets"])?;
            } else {
                crate::render_bake::capture_scoped(ctx.engine, &pixels)?;
            }
            verify(&ctx.state.inputs, ctx.engine)?;
            phases.stage = Some(since(started));
            let routing = routing(ctx.engine);
            let revision = ctx.engine.snapshot().revision();
            let doc_path_str = ctx.engine.file_path();
            let document_path = (!doc_path_str.is_empty()).then(|| PathBuf::from(doc_path_str));
            let exact_authored_rev = ctx.engine.authored_rev();
            let exact_generation = ctx.engine.file_generation();
            loop {
                if retry_index > 0 {
                    executor.reserve(config)?;
                }
                let started = Instant::now();
                let outcome = executor.execute(task(
                    Scene::Exact {
                        revision,
                        digest,
                        routing: routing.clone(),
                        document_path: document_path.clone(),
                    },
                    active_tile_cap,
                ));
                phases.worker = Some(phases.worker.unwrap_or(0.0) + since(started));
                match outcome {
                    Ok(outcome) => {
                        let reply = outcome.reply().ok_or_else(|| {
                            CommandError::new(
                                ErrorCode::InternalError,
                                "Renderer refused exact scene",
                            )
                        })?;
                        if !bake && reply.is_ok() {
                            synced_next = Some(ReplicaSync {
                                revision,
                                authored_rev: exact_authored_rev,
                                document_generation: exact_generation,
                            });
                        }
                        return Ok(reply);
                    }
                    Err(err) => {
                        if let Some(cap) = next_retry_cap(&err, retry_index) {
                            eprintln!(
                                "[baku] macOS Metal watchdog reset detected; respawning fresh \
                                 worker with tile_size={cap} (retry {})",
                                retry_index + 1
                            );
                            active_tile_cap = Some(cap);
                            retry_index += 1;
                            continue;
                        }
                        return Err(err);
                    }
                }
            }
        })();
        cleanup(std::fs::remove_file(&path));
        cleanup(std::fs::remove_dir_all(&pixels));
        staged
    });
    crate::handlers::render::metal_watchdog::cleanup_resume(&scratch_for_cleanup);
    if renderer.is_some() && identity().flatten() != renderer {
        ctx.state.producer_generation = ctx.state.producer_generation.wrapping_add(1);
    }
    ctx.state.replica_sync = if bake { None } else { synced_next };
    match result {
        Ok(reply) => {
            if reply.is_ok() {
                ctx.state.metal_tile_cap = active_tile_cap;
            }
            reply
        }
        Err(err) => {
            sweep_frames(op, params);
            Err(err)
        }
    }
}

pub fn bake(
    ctx: &mut CommandContext<'_>,
    name: &str,
    args: &Value,
    overrides: &Value,
) -> Result<Value, CommandError> {
    let op = match name {
        "object.bake" => Operation::Bake,
        "object.bake_image" => Operation::BakeImage,
        _ => {
            return Err(CommandError::new(
                ErrorCode::ValidationError,
                "Unknown bake operation",
            ));
        }
    };
    let targets = crate::render_bake::plan(ctx.engine, name, args, overrides, true)?;
    let dir = ctx.state.scratch_dir.join(".baked-pixels");
    if dir.exists() {
        std::fs::remove_dir_all(&dir)
            .map_err(|e| CommandError::new(ErrorCode::InternalError, e.to_string()))?;
    }
    let raw = dispatch(
        ctx,
        op,
        &serde_json::json!({"args": args, "overrides": overrides, "targets": targets}),
    );
    let result = raw.and_then(|raw| {
        if crate::render_bake::finished(&raw) {
            crate::render_bake::restore_baked(ctx.engine, &dir, &targets)?;
        }
        Ok(raw)
    });
    if dir.exists() {
        cleanup(std::fs::remove_dir_all(&dir));
    }
    result
}

#[cfg(test)]
mod metal_watchdog_tests {
    use super::*;
    use std::sync::{Arc, Mutex};

    struct ClearExecutor;
    impl Drop for ClearExecutor {
        fn drop(&mut self) {
            install(None);
        }
    }

    struct ScriptedExecutor {
        events: Arc<Mutex<Vec<String>>>,
        outcomes: std::collections::VecDeque<Result<Outcome, CommandError>>,
        reserves: usize,
    }

    impl RenderExecutor for ScriptedExecutor {
        fn reserve(&mut self, _config: &BaConfig) -> Result<bool, CommandError> {
            self.reserves += 1;
            self.events
                .lock()
                .unwrap()
                .push(format!("reserve#{}", self.reserves));
            Ok(false)
        }
        fn configure(&mut self, _device: &str) -> Result<(), CommandError> {
            Ok(())
        }
        fn execute(&mut self, task: Task) -> Result<Outcome, CommandError> {
            self.events
                .lock()
                .unwrap()
                .push(format!("exec:{:?}", task.metal_tile_cap));
            self.outcomes
                .pop_front()
                .unwrap_or_else(|| Ok(Outcome::Rendered(serde_json::json!({"ok": true}))))
        }
        fn tick(&mut self) {}
        fn identity(&self) -> Option<Value> {
            None
        }
    }

    const IMPACTING: &str = "Command buffer not completed. status = 5. \
        (PSO_GENERIC.integrator_queued_shadow_paths_array): Error Domain=MTLCommandBufferErrorDomain \
        Code=1 \"Impacting Interactivity (0000000e:kIOGPUCommandBufferCallbackErrorImpactingInteractivity)\"";
    const VICTIM: &str = "Command buffer not completed. status = 5. \
        (PSO_GENERIC.integrator_intersect_shadow): Error Domain=MTLCommandBufferErrorDomain \
        Code=1 \"Discarded (victim of GPU error/recovery) (00000005:kIOGPUCommandBufferCallbackErrorInnocentVictim)\"";

    struct NoDeadline;
    impl RenderWatch for NoDeadline {
        fn progress(&mut self, _: &ProgressEvent, _: bool) {}
        fn plan(&mut self, _: Vec<i32>) {}
        fn expired(&self, _: Option<u32>) -> Option<CommandError> {
            None
        }
    }

    /// Expires once the render has reported a frame.
    #[derive(Default)]
    struct AfterFirstFrame(bool);
    impl RenderWatch for AfterFirstFrame {
        fn progress(&mut self, _: &ProgressEvent, _: bool) {
            self.0 = true;
        }
        fn plan(&mut self, _: Vec<i32>) {}
        fn expired(&self, _: Option<u32>) -> Option<CommandError> {
            self.0
                .then(|| CommandError::new(ErrorCode::Timeout, "stalled"))
        }
    }

    /// Runs renders in this process; its lane must never be used.
    struct DirectMock {
        events: Arc<Mutex<Vec<String>>>,
        watch: fn() -> Box<dyn RenderWatch>,
    }
    impl DirectMock {
        fn new(events: &Arc<Mutex<Vec<String>>>) -> Self {
            Self {
                events: events.clone(),
                watch: || Box::new(NoDeadline),
            }
        }
    }
    impl RenderExecutor for DirectMock {
        fn begin_direct(
            &mut self,
            author: &NativeEngine,
            _config: &BaConfig,
            _frames: Option<(i32, i32)>,
        ) -> Result<Option<Direct>, CommandError> {
            let mut engine = author.render_candidate(&mut Default::default()).unwrap();
            engine.set_gpu_enabled(true);
            self.events.lock().unwrap().push("begin".into());
            Ok(Some(Direct {
                engine,
                watch: (self.watch)(),
            }))
        }
        fn end_direct(&mut self, _engine: NativeEngine, keep_worker: bool) {
            self.events.lock().unwrap().push(format!("end:{keep_worker}"));
        }
        fn reserve(&mut self, _config: &BaConfig) -> Result<bool, CommandError> {
            panic!("a direct render must not reserve a renderer process");
        }
        fn configure(&mut self, _device: &str) -> Result<(), CommandError> {
            Ok(())
        }
        fn execute(&mut self, _task: Task) -> Result<Outcome, CommandError> {
            panic!("a direct render must not execute a staged task");
        }
        fn tick(&mut self) {}
        fn identity(&self) -> Option<Value> {
            None
        }
    }

    #[test]
    fn direct_cycles_skips_render_blend_acquires_gpu_slot_and_retries_watchdog() {
        let tmp = tempfile::tempdir().unwrap();
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let mut state = crate::SessionState::new("direct-cycles-test");
        state.scratch_dir = tmp.path().join("scratch");
        let mut config = BaConfig {
            gpu_slots: 1,
            gpu_min_free_mib: 0,
            gpu_slot_prefix: Some(tmp.path().join("slot")),
            ..Default::default()
        };
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(DirectMock::new(&events))));

        let attempts = std::cell::Cell::new(0usize);
        // Inside an outer CPU-author scope, as `HandlerRegistry` dispatch is.
        let out = gpu::run_command(None, || {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state: &mut state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            dispatch_direct(&mut ctx, Operation::Frame, &serde_json::json!({}), |ctx, _| {
                assert!(ctx.engine.gpu_enabled());
                assert!(ctx.state.render_replica);
                gpu::acquire()?;
                let n = attempts.get();
                attempts.set(n + 1);
                if n == 0 {
                    Err(CommandError::new(ErrorCode::BlenderError, IMPACTING))
                } else {
                    Ok(serde_json::json!({"ok": true}))
                }
            })
            .expect("the executor takes direct renders")
        })
        .unwrap();
        assert_eq!(out["ok"], true);
        assert!(out.get("gpu_slot").is_some(), "{out}");
        assert!(out.get("gpu_wait_ms").is_some(), "{out}");
        assert!(!eng.gpu_enabled(), "the author stays CPU-only");
        assert!(!state.scratch_dir.join(".render.blend").exists());
        assert_eq!(state.metal_tile_cap, Some(512));
        assert_eq!(
            *events.lock().unwrap(),
            vec!["begin", "end:false", "begin", "end:true"]
        );

        // Cancellation stops at once, without the watchdog's retry.
        let flag = Arc::new(std::sync::atomic::AtomicBool::new(true));
        let tries = std::cell::Cell::new(0usize);
        let err = jobs::with_request_cancel(flag, || {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state: &mut state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            dispatch_direct(&mut ctx, Operation::Frame, &serde_json::json!({}), |_, _| {
                tries.set(tries.get() + 1);
                Err(CommandError::new(ErrorCode::BlenderError, IMPACTING))
            })
            .expect("the executor takes direct renders")
        })
        .unwrap_err();
        assert_eq!(err.code, ErrorCode::JobCancelled);
        assert_eq!(tries.get(), 1);
    }

    #[test]
    fn direct_renders_keep_their_shot_tiles_and_return_the_lease_when_they_panic() {
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let mut state = crate::SessionState::new("direct-tiles-test");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(DirectMock::new(&events))));
        let mut ctx = CommandContext {
            engine: &mut eng,
            state: &mut state,
            config: &mut config,
            registry: &specs,
            registered_commands: &registered,
        };
        for kept in 0..2 {
            dispatch_direct(&mut ctx, Operation::Sheet, &serde_json::json!({}), |ctx, _| {
                assert_eq!(ctx.state.shot_tiles.len(), kept);
                crate::native_core_ops::session::cached_sequence_digest(ctx.engine, ctx.state, None)
                    .unwrap();
                let digests = &ctx.state.digest_cache;
                assert_eq!((digests.hits, digests.misses), (kept as u64, 1));
                let tile = crate::shots::CachedTile {
                    width: 1,
                    height: 1,
                    rgba: vec![0; 4],
                };
                ctx.state.shot_tiles.insert(kept as u64, tile);
                Ok(Value::Null)
            })
            .expect("the executor takes direct renders")
            .unwrap();
        }
        let unwound = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            dispatch_direct(&mut ctx, Operation::Frame, &serde_json::json!({}), |_, _| {
                panic!("a defect in the renderer")
            })
        }));
        assert!(unwound.is_err());
        assert_eq!(
            *events.lock().unwrap(),
            ["begin", "end:true", "begin", "end:true", "begin", "end:false"]
        );
        assert!(ba_core::dom::render::observe_cycles_worker(None).is_none());
    }

    #[test]
    fn a_direct_render_leaves_the_author_document_as_it_was() {
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        eng.frame_set_subframe(3, 0.25).unwrap();
        let before = eng.checkpoint();
        let authored = eng.authored_rev();
        let cache = eng.eval_cache_stats();
        let bytes = eng.file_save_exact_bytes("unused.blend").unwrap();
        let mut state = crate::SessionState::new("direct-isolation-test");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(DirectMock::new(&events))));
        for fails in [false, true] {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state: &mut state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            let result =
                dispatch_direct(&mut ctx, Operation::Frame, &serde_json::json!({}), |ctx, _| {
                    // What a render does to its engine, left unrestored.
                    ctx.engine.frame_set_for_render(7).unwrap();
                    ctx.engine
                        .rna_set_bool("scene.render.film_transparent", true)
                        .unwrap();
                    ctx.engine.flush_deferred().unwrap();
                    ctx.state.dirty = true;
                    if fails {
                        Err(CommandError::new(ErrorCode::BlenderError, "device lost"))
                    } else {
                        Ok(serde_json::json!({"ok": true}))
                    }
                })
                .expect("the executor takes direct renders");
            assert_eq!(result.is_err(), fails);
            assert!(!eng.changed_since(&before));
            assert_eq!(eng.authored_rev(), authored);
            assert_eq!((eng.frame(), eng.subframe()), (3, 0.25));
            assert_eq!(eng.eval_cache_stats(), cache);
            assert_eq!(eng.file_save_exact_bytes("unused.blend").unwrap(), bytes);
            assert!(!state.dirty);
        }
    }

    #[test]
    fn a_direct_render_sees_deferred_edits_without_publishing_them_for_the_author() {
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let published = eng.snapshot().root();
        eng.defer_edit_no_flush(|e| e.rna_set_bool("scene.render.film_transparent", true))
            .unwrap();
        eng.defer_edit_no_flush(|e| e.frame_set_for_render(5)).unwrap();
        let mut state = crate::SessionState::new("direct-deferred-test");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(DirectMock::new(&events))));
        let pending = eng.is_dirty();
        let mut ctx = CommandContext {
            engine: &mut eng,
            state: &mut state,
            config: &mut config,
            registry: &specs,
            registered_commands: &registered,
        };
        let seen = dispatch_direct(&mut ctx, Operation::Frame, &serde_json::json!({}), |ctx, _| {
            Ok(serde_json::json!({
                "frame": ctx.engine.snapshot().root_record().frame,
                "transparent": ctx.engine.rna_get_json("scene.render.film_transparent").unwrap(),
            }))
        })
        .expect("the executor takes direct renders")
        .unwrap();
        assert_eq!(seen["frame"], 5);
        assert_eq!(seen["transparent"], "true");
        assert_eq!(eng.is_dirty(), pending);
        let after = eng.snapshot();
        assert_eq!(after.root_record().frame, 5);
        assert_ne!(after.root(), published);
    }

    #[test]
    fn a_stalled_or_cancelled_direct_render_stops_and_drops_its_worker() {
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let mut state = crate::SessionState::new("direct-stall-test");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        let progress = Arc::new(Mutex::new(Vec::new()));
        let seen = progress.clone();
        let job_cancel = Arc::new(AtomicBool::new(false));
        let job = Arc::new(jobs::JobScope::new("job", job_cancel.clone(), move |e| {
            seen.lock().unwrap().push((e.stage, e.frame));
        }));
        // A renderer that never answers again: only the stop ends the wait.
        let hang = |_: &mut CommandContext<'_>, _: &Value| {
            jobs::current_scope()
                .unwrap()
                .record_frame_stage(4, 1, 2, 0.5, "render");
            let deadline = Instant::now() + Duration::from_secs(60);
            while !jobs::is_cancelled() {
                assert!(Instant::now() < deadline, "the render was never stopped");
                std::thread::sleep(Duration::from_millis(1));
            }
            Err(CommandError::new(ErrorCode::BlenderError, "stopped"))
        };
        let mut run = |state: &mut crate::SessionState| {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            dispatch_direct(&mut ctx, Operation::Sheet, &serde_json::json!({}), hang)
                .expect("the executor takes direct renders")
        };

        install(Some(Box::new(DirectMock {
            events: events.clone(),
            watch: || Box::new(AfterFirstFrame::default()),
        })));
        let err = jobs::with_job_scope(job.clone(), || run(&mut state)).unwrap_err();
        assert_eq!(err.code, ErrorCode::Timeout, "{err:?}");
        assert!(!job.cancel_flag(), "a stall is not a cancellation");
        assert_eq!(*progress.lock().unwrap(), vec![("render".to_owned(), 4)]);

        install(Some(Box::new(DirectMock::new(&events))));
        let canceller = std::thread::spawn(move || {
            std::thread::sleep(Duration::from_millis(50));
            job_cancel.store(true, Ordering::SeqCst);
        });
        let err = jobs::with_job_scope(job, || run(&mut state)).unwrap_err();
        canceller.join().unwrap();
        assert_eq!(err.code, ErrorCode::JobCancelled, "{err:?}");
        assert_eq!(
            *events.lock().unwrap(),
            vec!["begin", "end:false", "begin", "end:false"]
        );
    }

    #[test]
    fn metal_watchdog_retries_with_fresh_worker_ladder_and_remembers_tile_cap() {
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let mut state = crate::SessionState::new("metal-watchdog-ladder");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(ScriptedExecutor {
            events: events.clone(),
            outcomes: [
                Err(CommandError::new(ErrorCode::BlenderError, IMPACTING)),
                Err(CommandError::new(ErrorCode::BlenderError, VICTIM)),
                Ok(Outcome::Rendered(serde_json::json!({"ok": true}))),
                Ok(Outcome::Rendered(serde_json::json!({"ok": true}))),
            ]
            .into_iter()
            .collect(),
            reserves: 0,
        })));
        let mut ctx = CommandContext {
            engine: &mut eng,
            state: &mut state,
            config: &mut config,
            registry: &specs,
            registered_commands: &registered,
        };
        let first = dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap();
        assert_eq!(first["ok"], true);
        assert_eq!(ctx.state.metal_tile_cap, Some(256));
        let second = dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap();
        assert_eq!(second["ok"], true);
        install(None);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "reserve#1",
                "exec:None",
                "reserve#2",
                "exec:Some(512)",
                "reserve#3",
                "exec:Some(256)",
                "reserve#4",
                "exec:Some(256)",
            ]
        );
    }

    #[test]
    fn metal_watchdog_retries_are_strictly_bounded_and_ignore_non_watchdog_errors() {
        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let mut state = crate::SessionState::new("metal-watchdog-bound");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();

        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(ScriptedExecutor {
            events: events.clone(),
            outcomes: [
                Err(CommandError::new(ErrorCode::BlenderError, IMPACTING)),
                Err(CommandError::new(ErrorCode::BlenderError, IMPACTING)),
                Err(CommandError::new(ErrorCode::BlenderError, IMPACTING)),
                Ok(Outcome::Rendered(serde_json::json!({"unreachable": true}))),
            ]
            .into_iter()
            .collect(),
            reserves: 0,
        })));
        {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state: &mut state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            let err = dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap_err();
            assert_eq!(err.code, ErrorCode::BlenderError);
            assert_eq!(ctx.state.metal_tile_cap, None);
        }
        install(None);
        assert_eq!(
            *events.lock().unwrap(),
            vec![
                "reserve#1",
                "exec:None",
                "reserve#2",
                "exec:Some(512)",
                "reserve#3",
                "exec:Some(256)",
            ]
        );

        let events = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(ScriptedExecutor {
            events: events.clone(),
            outcomes: [Err(CommandError::new(
                ErrorCode::BlenderError,
                "Error Domain=MTLCommandBufferErrorDomain Code=8 \"Out of memory\"",
            ))]
            .into_iter()
            .collect(),
            reserves: 0,
        })));
        {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state: &mut state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            assert!(dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).is_err());
        }
        install(None);
        assert_eq!(*events.lock().unwrap(), vec!["reserve#1", "exec:None"]);
    }


    #[test]
    fn incremental_frame_patch_need_base_fallback_and_mutation_invalidation() {
        struct RecordingExecutor {
            warm: bool,
            kinds: Arc<Mutex<Vec<String>>>,
            outcomes: std::collections::VecDeque<Result<Outcome, CommandError>>,
        }
        impl RenderExecutor for RecordingExecutor {
            fn reserve(&mut self, _config: &BaConfig) -> Result<bool, CommandError> {
                let was_warm = self.warm;
                self.warm = true;
                Ok(was_warm)
            }
            fn configure(&mut self, _device: &str) -> Result<(), CommandError> {
                Ok(())
            }
            fn execute(&mut self, task: Task) -> Result<Outcome, CommandError> {
                let tag = match &task.scene {
                    Scene::Exact { .. } => "exact".to_owned(),
                    Scene::Patch(d) => format!("patch:f{}", d.frame),
                };
                self.kinds.lock().unwrap().push(tag);
                self.outcomes
                    .pop_front()
                    .unwrap_or_else(|| Ok(Outcome::Rendered(serde_json::json!({"ok": true}))))
            }
            fn tick(&mut self) {}
            fn identity(&self) -> Option<Value> {
                None
            }
        }

        let mut eng = NativeEngine::new().unwrap();
        eng.file_reset(64, 64, 1, 24).unwrap();
        let mut state = crate::SessionState::new("patch-delta-test");
        let mut config = BaConfig::default();
        let specs = ba_spec::SpecRegistry::load_all();
        let registered: Vec<String> = Vec::new();
        let kinds = Arc::new(Mutex::new(Vec::new()));
        let _clear = ClearExecutor;
        install(Some(Box::new(RecordingExecutor {
            warm: false,
            kinds: kinds.clone(),
            outcomes: [
                // 1) Frame 1 -> Exact -> Rendered
                Ok(Outcome::Rendered(serde_json::json!({"ok": true}))),
                // 2) Frame 2 -> Patch -> Rendered
                Ok(Outcome::Rendered(serde_json::json!({"ok": true}))),
                // 3) Frame 3 -> Patch -> NeedBase -> Exact -> Rendered
                Ok(Outcome::NeedBase),
                Ok(Outcome::Rendered(serde_json::json!({"ok": true}))),
                // 4) After scene mutation -> Exact -> Rendered
                Ok(Outcome::Rendered(serde_json::json!({"ok": true}))),
            ]
            .into_iter()
            .collect(),
        })));

        {
            let mut ctx = CommandContext {
                engine: &mut eng,
                state: &mut state,
                config: &mut config,
                registry: &specs,
                registered_commands: &registered,
            };
            dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap();
            ctx.engine.frame_set(2).unwrap();
            dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap();
            ctx.engine.frame_set(3).unwrap();
            dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap();
            // Mutate scene -> authored_rev changes -> must send Exact
            let scene = ctx.engine.active_scene().unwrap();
            ctx.engine
                .set_json(scene, "cycles.samples", serde_json::json!(8))
                .unwrap();
            dispatch(&mut ctx, Operation::Frame, &serde_json::json!({})).unwrap();
        }
        install(None);
        assert_eq!(
            *kinds.lock().unwrap(),
            vec!["exact", "patch:f2", "patch:f3", "exact", "exact"]
        );
    }
}