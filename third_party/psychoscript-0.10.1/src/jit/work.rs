//! The machine code of units is made on threads of its own, while the interpreter goes on: what a unit is worth is not
//! known before it ran, and making one takes milliseconds.
//!
//! A job holds nothing of the VM's: the function it compiles names what it uses by address, and only running the code
//! reads those.

use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Condvar, LazyLock, Mutex, PoisonError};

use cranelift_codegen::Context;
use cranelift_codegen::control::ControlPlane;
use cranelift_module::{FuncId, ModuleReloc};

/// The machine code of a unit, before it is placed.
pub(super) struct Made {
    pub cell: usize,
    pub need: u32,
    pub id: FuncId,
    /// Its bytes, their alignment and what is patched in them; `None` when there can be none.
    pub code: Option<(Vec<u8>, u64, Vec<ModuleReloc>)>,
}

pub(super) struct Job {
    pub cell: usize,
    pub need: u32,
    pub id: FuncId,
    pub ctx: Context,
    /// How often the interpreter came by meanwhile: the most wanted is made first.
    pub wanted: Arc<AtomicU32>,
    pub to: Arc<Mail>,
}

/// Where a VM's units arrive.
#[derive(Default)]
pub(super) struct Mail {
    /// How many are in `made`.
    ready: AtomicUsize,
    made: Mutex<Vec<Made>>,
    /// Nobody waits any more.
    closed: AtomicBool,
}

/// A VM's end of its `Mail`. Dropping it calls the rest off.
#[derive(Default)]
pub(super) struct Inbox(pub Arc<Mail>);

impl Drop for Inbox {
    fn drop(&mut self) {
        self.0.closed.store(true, Ordering::Relaxed);
    }
}

impl Inbox {
    #[inline(always)]
    pub(super) fn any(&self) -> bool {
        self.0.ready.load(Ordering::Acquire) != 0
    }

    pub(super) fn take(&self) -> Vec<Made> {
        let mut made = self.0.made.lock().unwrap_or_else(PoisonError::into_inner);
        self.0.ready.store(0, Ordering::Relaxed);
        std::mem::take(&mut made)
    }
}

struct Pool {
    jobs: Mutex<Vec<Job>>,
    wake: Condvar,
}

/// The most threads that compile at a time.
const THREADS: usize = 4;

/// Hands `job` to the threads; gives it back when there are none.
pub(super) fn submit(job: Job) -> Result<(), Box<Job>> {
    static POOL: Pool = Pool {
        jobs: Mutex::new(Vec::new()),
        wake: Condvar::new(),
    };
    static STARTED: LazyLock<bool> = LazyLock::new(|| {
        let n = std::thread::available_parallelism().map_or(1, |n| n.get() / 4);
        let made = (0..n.clamp(1, THREADS)).filter(|_| {
            std::thread::Builder::new()
                .name("ba-script-jit".into())
                .stack_size(4 << 20)
                .spawn(|| run(&POOL))
                .is_ok()
        });
        made.count() != 0
    });
    if !*STARTED {
        return Err(Box::new(job));
    }
    let mut jobs = POOL.jobs.lock().unwrap_or_else(PoisonError::into_inner);
    jobs.push(job);
    drop(jobs);
    POOL.wake.notify_one();
    Ok(())
}

fn run(pool: &'static Pool) {
    let mut jobs = pool.jobs.lock().unwrap_or_else(PoisonError::into_inner);
    loop {
        jobs.retain(|j| !j.to.closed.load(Ordering::Relaxed));
        // The first of the most wanted.
        let next = (0..jobs.len())
            .rev()
            .max_by_key(|&i| jobs[i].wanted.load(Ordering::Relaxed));
        let Some(next) = next else {
            jobs = pool.wake.wait(jobs).unwrap_or_else(PoisonError::into_inner);
            continue;
        };
        let job = jobs.remove(next);
        drop(jobs);
        let to = job.to.clone();
        let (cell, need, id) = (job.cell, job.need, job.id);
        // A compiler that fails leaves the function to the interpreter.
        let made = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| make(job)));
        let made = made.unwrap_or(Made {
            cell,
            need,
            id,
            code: None,
        });
        let mut there = to.made.lock().unwrap_or_else(PoisonError::into_inner);
        there.push(made);
        to.ready.store(there.len(), Ordering::Release);
        drop(there);
        jobs = pool.jobs.lock().unwrap_or_else(PoisonError::into_inner);
    }
}

/// Makes the code, as `JITModule::define_function` does up to where it is placed.
pub(super) fn make(mut job: Job) -> Made {
    let (cell, need, id) = (job.cell, job.need, job.id);
    let code = (|| {
        let isa = super::compile::isa()?;
        let made = job.ctx.compile(&*isa, &mut ControlPlane::default());
        debug_assert!(made.is_ok(), "{:?}", made.err().map(|e| e.inner));
        let align = u64::from(made.ok()?.buffer.min_alignment)
            .max(u64::from(isa.function_alignment().minimum))
            .max(isa.symbol_alignment());
        let made = job.ctx.compiled_code()?;
        if made.constants.is_some() {
            return None;
        }
        let relocs = made.buffer.relocs().iter();
        let relocs = relocs.map(|r| ModuleReloc::from_mach_reloc(r, &job.ctx.func, id));
        Some((made.code_buffer().to_vec(), align, relocs.collect()))
    })();
    Made {
        cell,
        need,
        id,
        code,
    }
}
