use super::{NativeEngine, Rna, Run, ShimError, Targets};
use crate::native_script_ops::fs::Jail;
use ba_core::dom::session_jobs::{JobControl, JobPoll, SessionJob};
use std::{path::Path, sync::{Arc, mpsc}};

pub(in crate::native_script_ops::ops) fn interactive(run: &Run<'_>, target: &Targets) -> bool {
    target.invoked() && run.engine.screen_editor_attached()
        && !run.policy.confined() && !run.policy.rollback
}

struct BakeJob<T, A> {
    result: mpsc::Receiver<Rna<T>>,
    apply: Option<A>,
}

impl<T: Send, A: FnOnce(T, &mut NativeEngine) -> Rna<()> + Send> SessionJob for BakeJob<T, A> {
    fn poll(&mut self, engine: &mut NativeEngine) -> Rna<JobPoll> {
        match self.result.try_recv() {
            Ok(result) => {
                self.apply.take().expect("unfinished bake job")(result?, engine)?;
                Ok(JobPoll::Finished)
            }
            Err(mpsc::TryRecvError::Empty) => Ok(JobPoll::Running),
            Err(mpsc::TryRecvError::Disconnected) => Err(ShimError::value("Bake worker stopped without a result")),
        }
    }
}

pub(in crate::native_script_ops::ops) fn start<T: Send + 'static>(
    engine: &mut NativeEngine,
    operator: &'static str,
    work: impl FnOnce(&JobControl) -> Rna<T> + Send + 'static,
    apply: impl FnOnce(T, &mut NativeEngine) -> Rna<()> + Send + 'static,
) -> Rna<&'static str> {
    if engine.session_job_running(operator) {
        return Err(ShimError::value("A bake job is already running"));
    }
    let control = Arc::new(JobControl::default());
    let worker = Arc::clone(&control);
    let (tx, result) = mpsc::sync_channel(1);
    std::thread::Builder::new().name(operator.into()).spawn(move || {
        let _ = tx.send(work(&worker));
    }).map_err(ShimError::value)?;
    engine.session_job_start(operator, control, Box::new(BakeJob { result, apply: Some(apply) }));
    Ok("RUNNING_MODAL")
}

pub(in crate::native_script_ops::ops) fn write(jail: &Jail, op: &str, path: &Path, bytes: &[u8]) -> Rna<()> {
    let path = path.to_str().ok_or_else(|| ShimError::value("Invalid bake output path"))?;
    jail.write(op, path, bytes, &mut |_| Ok(()))
        .map_err(|error| ShimError::invalid(error.message))?;
    Ok(())
}

pub(in crate::native_script_ops::ops) fn confined<T>(jail: Arc<Jail>, run: impl FnOnce() -> T) -> T {
    ba_core::blend_bridge::with_external_read_resolver(Arc::new(move |path| {
        let path = path.to_str().ok_or_else(|| std::io::Error::other("Invalid bake input path"))?;
        jail.resolve("read", path, false).map_err(std::io::Error::other)
    }), run)
}
