//! Local commands share the same priority queue and lock prefix as daemon renders.
use ba_cli::{args::Globals, error::CliError};
use ba_protocol::BaConfig;
use ba_supervisor::gpu_slot::{self, Admission, SlotRequest, VramCheck};
use ba_supervisor::vram;
use serde_json::{Value, json};
use std::process::Command;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::time::{Duration, Instant};

/// How many GPU slots this process holds.
static HELD: AtomicUsize = AtomicUsize::new(0);

/// A slot this process holds. Dropping it gives the slot back.
pub struct Held(Admission);

impl Held {
    fn new(admission: Admission) -> Self {
        HELD.fetch_add(1, Ordering::SeqCst);
        Self(admission)
    }
}

impl Drop for Held {
    fn drop(&mut self) {
        HELD.fetch_sub(1, Ordering::SeqCst);
    }
}

impl std::ops::Deref for Held {
    type Target = Admission;

    fn deref(&self) -> &Admission {
        &self.0
    }
}

fn config() -> Result<BaConfig, CliError> {
    BaConfig::load().map_err(|e| CliError::validation(e.to_string()))
}

fn prefix(globals: &Globals, cfg: &BaConfig) -> std::path::PathBuf {
    let root = ba_supervisor::resolve_runtime_root(globals.runtime_dir.as_deref());
    ba_supervisor::paths::gpu_slot_prefix_in(cfg, &root)
}

pub fn acquire(globals: &Globals, workload: &str) -> Result<Option<Held>, CliError> {
    acquire_configured(globals, workload, &config()?, None, || false)
}

fn acquire_configured(
    globals: &Globals,
    workload: &str,
    cfg: &BaConfig,
    expected_mib: Option<u64>,
    cancelled: impl FnMut() -> bool,
) -> Result<Option<Held>, CliError> {
    if cfg.gpu_slots == 0 {
        return Ok(None);
    }
    if std::env::var_os("BA_GPU_SLOT_HELD").is_some_and(|s| !s.is_empty()) {
        return Err(CliError::validation(
            "Nested GPU reservation: run Baku directly outside gpu run",
        ));
    }
    let session = if globals.has_explicit_session() {
        globals.session_name()
    } else {
        workload.into()
    };
    let request = SlotRequest {
        priority: cfg.gpu_priority_of(&session),
        holder: Some(session.clone()),
        expected_mib: expected_mib.unwrap_or_default(),
        require_expected_mib: expected_mib.is_some(),
        ..SlotRequest::new(cfg.gpu_slots, cfg.gpu_min_free_mib, prefix(globals, cfg))
    };
    let mut last_state: Option<(&'static str, usize, Instant)> = None;
    let waiting = |w: gpu_slot::Waiting| {
        let now = Instant::now();
        let reason = w.reason.as_str();
        let emit = match last_state {
            None => true,
            Some((r, pos, t)) => {
                r != reason || pos != w.position || now.duration_since(t) >= Duration::from_secs(5)
            }
        };
        if emit {
            last_state = Some((reason, w.position, now));
            let mut event = json!({
                "stage": "gpu_wait", "session": session, "waiting_for": reason,
                "position": w.position, "queued": w.queued
            });
            if let Some(memory) = w.memory {
                event["free_mib"] = json!(memory.free_mib);
                event["required_mib"] = json!(memory.required_mib);
            }
            eprintln!("{event}");
        }
    };
    gpu_slot::acquire(&request, &mut gpu_slot::system_free_mib, cancelled, waiting)
        .map(|admission| Some(Held::new(admission)))
        .map_err(|e| CliError::new("GPU_BUSY", e.to_string()))
}

/// A slot for a solver that runs inside this process: scripted physics and the solve
/// commands. None when slots are unlimited, and when this process or the `ba gpu run`
/// that started it already holds one.
pub fn enter(globals: &Globals, workload: &str) -> Result<Option<Held>, CliError> {
    // What this process holds is counted here: a lock file may keep no record of its holder.
    if HELD.load(Ordering::SeqCst) > 0
        || std::env::var_os("BA_GPU_SLOT_HELD").is_some_and(|s| !s.is_empty())
    {
        return Ok(None);
    }
    acquire(globals, workload)
}

pub fn wait_ms(admission: &Option<Held>) -> f64 {
    admission
        .as_ref()
        .map_or(0., |a| a.waited.as_secs_f64() * 1000.)
}

fn holder(h: Option<gpu_slot::Holder>) -> Value {
    h.map(|h| json!({"session":h.session,"pid":h.pid,"elapsed_s":h.held_s}))
        .unwrap_or(Value::Null)
}

fn external(
    globals: &Globals,
    expected_mib: Option<u64>,
    program: &str,
    args: &[String],
) -> Result<i32, CliError> {
    if std::path::Path::new(program)
        .file_stem()
        .is_some_and(|s| s == "ba" || s == "ba-daemon")
    {
        return Err(CliError::validation(
            "Run Baku directly: renders and fluid solves already take a GPU slot",
        ));
    }
    let signals = RunSignals::install()
        .map_err(|e| CliError::internal(format!("Cannot listen for signals: {e}")))?;
    let result = (|| {
        let cfg = config()?;
        let memory = expected_mib.and_then(|_| vram::query_gpu_memory());
        if let (Some(expected), Some(memory)) = (expected_mib, memory)
            && expected
                .checked_add(cfg.gpu_min_free_mib)
                .is_none_or(|required| required > memory.total_mib)
        {
            return Err(CliError::validation(format!(
                "Expected GPU memory ({expected} MiB) plus gpu_min_free_mib ({} MiB) exceeds total GPU memory ({} MiB)",
                cfg.gpu_min_free_mib, memory.total_mib,
            )));
        }
        let admission = acquire_configured(globals, "external", &cfg, expected_mib, || {
            signals.exit_code().is_some()
        })?;
        if let Some(code) = signals.exit_code() {
            return Ok(code);
        }
        if expected_mib.is_some()
            && admission
                .as_ref()
                .map_or(memory.is_none(), |a| a.vram_check == VramCheck::Unknown)
        {
            eprintln!(
                "[baku] warning: cannot check --expected-mib: GPU memory could not be measured"
            );
        }
        let path = admission
            .as_ref()
            .map(|a| a.slot.path.as_os_str())
            .unwrap_or_default();
        eprintln!(
            "{}",
            json!({"stage":"running","gpu_wait_ms":wait_ms(&admission),"slot":admission.as_ref().map(|a|a.slot.index)})
        );
        let mut command = Command::new(program);
        command.args(args).env("BA_GPU_SLOT_HELD", path);
        let reservation = admission
            .as_ref()
            .and_then(|a| a.reservation.as_deref())
            .zip(expected_mib);
        run_child(&mut command, reservation)
            .map_err(|e| CliError::internal(format!("Cannot run {program}: {e}")))
    })();
    signals.exit_code().map_or(result, Ok)
}

type Reservation<'a> = Option<(&'a gpu_slot::Reservation, u64)>;

struct ReservationSample<'a> {
    reservation: &'a gpu_slot::Reservation,
    expected: u64,
    outstanding: u64,
    next: Instant,
}

impl<'a> ReservationSample<'a> {
    fn new(reservation: Reservation<'a>) -> Option<Self> {
        reservation.map(|(reservation, expected)| Self {
            reservation,
            expected,
            outstanding: expected,
            next: Instant::now(),
        })
    }

    fn update(&mut self, measure: impl FnOnce() -> Option<u64>) {
        if Instant::now() < self.next {
            return;
        }
        if let Some(used) = measure() {
            let outstanding = self.expected.saturating_sub(used);
            if outstanding != self.outstanding {
                self.reservation.update(outstanding);
                self.outstanding = outstanding;
            }
        }
        self.next = Instant::now() + Duration::from_millis(250);
    }
}

#[cfg(not(unix))]
struct RunSignals;

#[cfg(not(unix))]
impl RunSignals {
    fn install() -> std::io::Result<Self> {
        Ok(Self)
    }

    fn exit_code(&self) -> Option<i32> {
        None
    }
}

#[cfg(not(unix))]
fn run_child(command: &mut Command, reservation: Reservation<'_>) -> std::io::Result<i32> {
    let Some(mut sample) = ReservationSample::new(reservation) else {
        return Ok(command.status()?.code().unwrap_or(1));
    };
    let mut child = command.spawn()?;
    let pid = child.id();
    loop {
        if let Some(status) = child.try_wait()? {
            return Ok(status.code().unwrap_or(1));
        }
        sample.update(|| vram::processes_vram_mib([pid]));
        std::thread::sleep(Duration::from_millis(250));
    }
}

#[cfg(unix)]
use unix::{RunSignals, run_child};

#[cfg(unix)]
mod unix {
    use super::{Command, Reservation, ReservationSample, gpu_slot, vram};
    use std::io;
    use std::os::unix::process::{CommandExt, ExitStatusExt};
    use std::sync::atomic::{AtomicBool, AtomicI32, Ordering};

    const SIGNALS: [libc::c_int; 3] = [libc::SIGINT, libc::SIGTERM, libc::SIGHUP];
    static FIRST: AtomicI32 = AtomicI32::new(0);
    static ESCALATE: AtomicBool = AtomicBool::new(false);

    extern "C" fn signal_received(signal: libc::c_int) {
        if FIRST
            .compare_exchange(0, signal, Ordering::Relaxed, Ordering::Relaxed)
            .is_err()
        {
            ESCALATE.store(true, Ordering::Relaxed);
        }
    }

    pub(super) struct RunSignals {
        previous: [libc::sigaction; SIGNALS.len()],
        installed: usize,
    }

    impl RunSignals {
        pub(super) fn install() -> io::Result<Self> {
            FIRST.store(0, Ordering::Relaxed);
            ESCALATE.store(false, Ordering::Relaxed);
            // SAFETY: sigaction contains only integer fields and a signal set. Only entries
            // the kernel successfully fills are read back.
            let mut settings = Self {
                previous: unsafe { std::mem::zeroed() },
                installed: 0,
            };
            let action = action(signal_received as *const () as libc::sighandler_t);
            for (i, signal) in SIGNALS.into_iter().enumerate() {
                if unsafe { libc::sigaction(signal, &action, &mut settings.previous[i]) } != 0 {
                    return Err(io::Error::last_os_error());
                }
                settings.installed += 1;
            }
            Ok(settings)
        }

        pub(super) fn exit_code(&self) -> Option<i32> {
            let signal = FIRST.load(Ordering::Relaxed);
            (signal != 0).then_some(128 + signal)
        }
    }

    impl Drop for RunSignals {
        fn drop(&mut self) {
            for (signal, previous) in SIGNALS.into_iter().zip(&self.previous[..self.installed]) {
                unsafe { libc::sigaction(signal, previous, std::ptr::null_mut()) };
            }
        }
    }

    fn action(handler: libc::sighandler_t) -> libc::sigaction {
        // SAFETY: sigaction contains only integer fields and a signal set.
        let mut action: libc::sigaction = unsafe { std::mem::zeroed() };
        action.sa_sigaction = handler;
        action.sa_flags = libc::SA_RESTART;
        unsafe { libc::sigemptyset(&mut action.sa_mask) };
        action
    }

    struct Foreground(libc::pid_t);

    impl Foreground {
        fn current() -> Option<Self> {
            // A background job must not take the terminal from its shell or another job.
            let group = unsafe { libc::getpgrp() };
            (unsafe { libc::tcgetpgrp(libc::STDIN_FILENO) } == group).then_some(Self(group))
        }
    }

    impl Drop for Foreground {
        fn drop(&mut self) {
            let _ = set_foreground(self.0);
        }
    }

    // Called in the child before exec, so its very first stdin read is in the foreground.
    // On return from the group, ba is itself a background process and needs the same mask.
    fn set_foreground(group: libc::pid_t) -> io::Result<()> {
        // SAFETY: use only async-signal-safe POSIX calls and restore the calling thread's mask.
        unsafe {
            let mut blocked = std::mem::zeroed();
            let mut previous = std::mem::zeroed();
            libc::sigemptyset(&mut blocked);
            libc::sigaddset(&mut blocked, libc::SIGTTOU);
            let ret = libc::pthread_sigmask(libc::SIG_BLOCK, &blocked, &mut previous);
            if ret != 0 {
                return Err(io::Error::from_raw_os_error(ret));
            }
            let result = if libc::tcsetpgrp(libc::STDIN_FILENO, group) == 0 {
                Ok(())
            } else {
                Err(io::Error::last_os_error())
            };
            libc::pthread_sigmask(libc::SIG_SETMASK, &previous, std::ptr::null_mut());
            result
        }
    }

    pub(super) fn run_child(
        command: &mut Command,
        reservation: Reservation<'_>,
    ) -> io::Result<i32> {
        // Reap orphaned grandchildren ourselves on Linux; container PID 1 might never do so.
        #[cfg(target_os = "linux")]
        if unsafe { libc::prctl(libc::PR_SET_CHILD_SUBREAPER, 1, 0, 0, 0) } != 0 {
            return Err(io::Error::last_os_error());
        }
        let foreground = Foreground::current();
        let take_terminal = foreground.is_some();
        // SAFETY: the setup uses only async-signal-safe calls and stack data before exec.
        unsafe {
            command.pre_exec(move || {
                if libc::setpgid(0, 0) != 0 {
                    return Err(io::Error::last_os_error());
                }
                let default = action(libc::SIG_DFL);
                for signal in SIGNALS {
                    if libc::sigaction(signal, &default, std::ptr::null_mut()) != 0 {
                        return Err(io::Error::last_os_error());
                    }
                }
                if take_terminal {
                    set_foreground(libc::getpid())?;
                }
                Ok(())
            });
        }
        let mut child = command.spawn()?;
        let group = child.id() as libc::pid_t;
        let mut status = None;
        let mut forwarded = false;
        let mut escalated = false;
        let mut sample = ReservationSample::new(reservation);
        loop {
            let first = FIRST.load(Ordering::Relaxed);
            if first != 0 && !forwarded {
                // SAFETY: a negative PID targets the child's entire process group.
                unsafe { libc::kill(-group, first) };
                forwarded = true;
            }
            if forwarded && !escalated && ESCALATE.load(Ordering::Relaxed) {
                unsafe { libc::kill(-group, libc::SIGKILL) };
                escalated = true;
            }
            if status.is_none() {
                status = child.try_wait()?;
            }
            if let Some(status) = status {
                #[cfg(target_os = "linux")]
                // The direct child has already been reaped; only adopted group members remain.
                while unsafe { libc::waitpid(-group, std::ptr::null_mut(), libc::WNOHANG) } > 0 {}
                if unsafe { libc::kill(-group, 0) } != 0
                    && io::Error::last_os_error().raw_os_error() == Some(libc::ESRCH)
                {
                    return Ok(status
                        .code()
                        .or_else(|| status.signal().map(|s| 128 + s))
                        .unwrap_or(1));
                }
            }
            if let Some(sample) = &mut sample {
                sample.update(|| vram::process_group_vram_mib(group));
            }
            std::thread::sleep(gpu_slot::SLOT_POLL);
        }
    }
}

fn execute(globals: &Globals, args: &[String]) -> Result<i32, CliError> {
    match args {
        [cmd] if cmd == "status" => {
            let cfg = config()?;
            let prefix = prefix(globals, &cfg);
            let slots: Vec<_> = gpu_slot::slot_states(&prefix, cfg.gpu_slots)
                .into_iter()
                .map(|slot| {
                    json!({"slot":slot.index, "taken":slot.taken, "holder":holder(slot.holder)})
                })
                .collect();
            let queue: Vec<_> = gpu_slot::queue_holders(&prefix)
                .map_err(|e| CliError::internal(e.to_string()))?
                .into_iter()
                .map(holder)
                .collect();
            crate::output::print_json(&json!({"slots":slots,"queue":queue}), globals.pretty);
            Ok(0)
        }
        [cmd, sep, program, rest @ ..] if cmd == "run" && sep == "--" => {
            external(globals, None, program, rest)
        }
        [cmd, flag, mib, sep, program, rest @ ..]
            if cmd == "run" && flag == "--expected-mib" && sep == "--" =>
        {
            let mib = mib.parse().map_err(|_| {
                CliError::parse("--expected-mib needs a non-negative integer in MiB")
            })?;
            external(globals, Some(mib), program, rest)
        }
        _ => Err(CliError::parse(
            "Usage: ba gpu status | ba gpu run [--expected-mib N] -- PROGRAM [ARG...]",
        )),
    }
}

pub fn run(globals: &Globals, args: &[String]) -> i32 {
    execute(globals, args).unwrap_or_else(|e| {
        crate::output::print_error(&e, globals.pretty);
        e.exit
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn measuring_the_child_allocation_makes_room_for_the_next_request() {
        let dir = tempfile::tempdir().unwrap();
        let request = SlotRequest {
            expected_mib: 128,
            require_expected_mib: true,
            ..SlotRequest::new(2, 32, dir.path().join("slot"))
        };
        let first = gpu_slot::acquire(&request, &mut || Some(288), || false, |_| {}).unwrap();
        let reservation = first.reservation.as_deref().unwrap();
        let mut sample = ReservationSample::new(Some((reservation, request.expected_mib))).unwrap();
        // The first group has allocated 64 MiB of its 128 MiB estimate, so system free
        // and its outstanding reservation both fall by 64 MiB.
        sample.update(|| Some(64));
        let second = gpu_slot::acquire(
            &request,
            &mut || Some(224),
            || false,
            |w| panic!("already allocated memory was counted twice: {w:?}"),
        )
        .unwrap();
        assert_eq!(second.others_reserved_mib, Some(64));
    }

    #[test]
    fn a_process_that_holds_a_slot_enters_without_another() {
        let dir = tempfile::tempdir().unwrap();
        let slot = gpu_slot::try_acquire(&dir.path().join("slot"), 1)
            .unwrap()
            .unwrap();
        let held = Held::new(Admission {
            slot,
            slots: 1,
            waited: std::time::Duration::ZERO,
            waited_for: None,
            free_mib: None,
            others_reserved_mib: None,
            vram_check: gpu_slot::VramCheck::Off,
            reservation: None,
        });
        assert_eq!(held.slot.index, 1);
        // Nothing is read back from lock files: the queue is never joined a second time.
        assert!(enter(&Globals::default(), "cloth.solve").unwrap().is_none());
        assert_eq!(wait_ms(&Some(held)), 0.);
        assert_eq!(HELD.load(Ordering::SeqCst), 0);
    }
}
