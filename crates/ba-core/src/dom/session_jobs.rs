//! Background work of a session: tracking, solving, baking, downloads.
//! Workers own copies of their inputs. Results reach the document only on the engine thread.
use super::{NativeEngine, Result};
use std::sync::{Arc, atomic::{AtomicBool, AtomicU32, AtomicU64, Ordering}};

/// Shared between a worker thread and the session.
#[derive(Default)]
pub struct JobControl { cancelled: AtomicBool, progress: AtomicU32 }

impl JobControl {
    pub fn cancel(&self) { self.cancelled.store(true, Ordering::Relaxed); }
    pub fn cancelled(&self) -> bool { self.cancelled.load(Ordering::Relaxed) }
    pub fn set_progress(&self, value: f32) { self.progress.store(value.to_bits(), Ordering::Relaxed); }
    pub fn progress(&self) -> f32 { f32::from_bits(self.progress.load(Ordering::Relaxed)) }
}

pub enum JobPoll { Running, Finished }

pub trait SessionJob: Send {
    /// Apply results that are ready. Runs on the engine thread and never blocks.
    fn poll(&mut self, engine: &mut NativeEngine) -> Result<JobPoll>;
}

pub struct JobStatus { pub id: u64, pub operator: &'static str, pub progress: f32 }

struct Entry { id: u64, operator: &'static str, control: Arc<JobControl>, job: Box<dyn SessionJob> }

static NEXT: AtomicU64 = AtomicU64::new(1);

#[derive(Default)]
pub(super) struct SessionJobs { entries: Vec<Entry>, cleared: bool }

impl SessionJobs {
    /// Take over what a staged transaction did: jobs it started, and its request to drop the older ones.
    pub(super) fn commit(&mut self, mut staged: Self) {
        if staged.cleared { self.clear(); }
        self.entries.append(&mut staged.entries);
    }

    fn clear(&mut self) {
        self.cleared = true;
        self.entries.drain(..).for_each(|entry| entry.control.cancel());
    }
}

impl Drop for SessionJobs {
    fn drop(&mut self) { for entry in &self.entries { entry.control.cancel(); } }
}

impl NativeEngine {
    pub fn session_job_start(&mut self, operator: &'static str, control: Arc<JobControl>, job: Box<dyn SessionJob>) -> u64 {
        let id = NEXT.fetch_add(1, Ordering::Relaxed);
        self.session_jobs.entries.push(Entry { id, operator, control, job });
        id
    }

    pub fn session_job_running(&self, operator: &str) -> bool {
        self.session_jobs.entries.iter().any(|entry| entry.operator == operator)
    }

    pub fn session_jobs(&self) -> impl Iterator<Item = JobStatus> + '_ {
        self.session_jobs.entries.iter().map(|entry| JobStatus { id: entry.id, operator: entry.operator, progress: entry.control.progress() })
    }

    /// Ask a job to stop. It leaves the list when its next poll reports completion.
    pub fn session_job_cancel(&mut self, id: u64) -> bool {
        self.session_jobs.entries.iter().find(|entry| entry.id == id).map(|entry| entry.control.cancel()).is_some()
    }

    /// Called at the start of a script run, a daemon request and a TIMER event.
    pub fn session_jobs_poll(&mut self) -> Result<()> {
        let mut entries = std::mem::take(&mut self.session_jobs.entries);
        let mut outcome = Ok(());
        entries.retain_mut(|entry| match entry.job.poll(self) {
            Ok(JobPoll::Running) => true,
            Ok(JobPoll::Finished) => false,
            Err(error) => { if outcome.is_ok() { outcome = Err(error); } false }
        });
        entries.append(&mut self.session_jobs.entries);
        self.session_jobs.entries = entries;
        outcome
    }

    /// Drop every job, for example when another file is opened.
    pub fn session_jobs_clear(&mut self) { self.session_jobs.clear(); }
}
