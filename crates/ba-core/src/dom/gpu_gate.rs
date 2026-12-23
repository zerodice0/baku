//! Machine GPU admission for solvers that run inside a host process.
//!
//! The process that hosts a solver knows how the machine queues GPU work; the solver does
//! not. Every solve enters the host's current gate before touching the GPU and holds
//! what it gets until it is done. Without a gate a solve runs at once.
use std::{any::Any, sync::{Arc, RwLock}};

/// What a solve holds while it uses the GPU. Dropping it gives the slot back.
pub type Guard = Box<dyn Any>;

type Gate = Arc<dyn Fn(&str) -> anyhow::Result<Option<Guard>> + Send + Sync>;

static GATE: RwLock<Option<Gate>> = RwLock::new(None);

/// Installs the gate for the next host invocation. In-flight solvers retain their guards.
pub fn install(gate: impl Fn(&str) -> anyhow::Result<Option<Guard>> + Send + Sync + 'static) {
    *GATE.write().unwrap_or_else(|e| e.into_inner()) = Some(Arc::new(gate));
}

/// Waits for the GPU on behalf of `workload`. None when nothing has to be held.
pub fn enter(workload: &str) -> anyhow::Result<Option<Guard>> {
    let gate = GATE.read().unwrap_or_else(|e| e.into_inner()).clone();
    gate.map_or(Ok(None), |gate| gate(workload))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::{
        Arc,
        atomic::{AtomicUsize, Ordering},
    };

    struct Held(Arc<AtomicUsize>);

    impl Drop for Held {
        fn drop(&mut self) {
            self.0.fetch_sub(1, Ordering::SeqCst);
        }
    }

    #[test]
    fn a_solve_holds_what_the_gate_gives_until_it_is_done() {
        let held = Arc::new(AtomicUsize::new(0));
        let counter = Arc::clone(&held);
        install(move |workload| {
            anyhow::ensure!(workload != "refused", "no slot");
            if workload == "unlimited" {
                return Ok(None);
            }
            counter.fetch_add(1, Ordering::SeqCst);
            Ok(Some(Box::new(Held(Arc::clone(&counter)))))
        });
        let guard = enter("cloth.solve").unwrap();
        assert!(guard.is_some());
        assert_eq!(held.load(Ordering::SeqCst), 1);
        drop(guard);
        assert_eq!(held.load(Ordering::SeqCst), 0);
        assert!(enter("unlimited").unwrap().is_none());
        assert!(enter("refused").is_err());
        install(|_| anyhow::bail!("replaced"));
        assert!(enter("cloth.solve").is_err());
    }
}