//! Opt-in wall timings for the realtime render path. GPU readback includes
//! time waiting for commands already queued on the device.
use std::{cell::Cell, sync::LazyLock, time::{Duration,Instant}};

pub(crate) fn enabled() -> bool {
    static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("BA_EEVEE_TRACE_PHASES").is_some());
    *ENABLED
}

pub(crate) fn start() -> Option<Instant> { enabled().then(Instant::now) }

pub(crate) fn report(phase: &str, started: Option<Instant>) {
    if let Some(started) = started {
        eprintln!("REALTIME {phase}_ms={:.3}",started.elapsed().as_secs_f64()*1000.);
    }
}

#[derive(Clone,Copy)]
pub(super) enum Phase { Shader, Probe, Project, ShadowsSetup, Device, Raster, Shadows, Material, Submit, Upload, Read, Filter }
const NAMES: [&str;12] = ["shader", "probe", "project", "shadow_setup", "device", "raster", "shadows", "material",
    "submit", "upload", "read_wait", "filter"];

pub(super) struct Timings {
    enabled: bool,
    sums: [Cell<Duration>;NAMES.len()],
}

impl Timings {
    pub fn new(enabled: bool) -> Self { Self { enabled,sums:Default::default() } }
    pub fn phase(&self,phase: Phase) -> Option<Timer<'_>> {
        self.enabled.then(|| Timer { started:Instant::now(),total:&self.sums[phase as usize] })
    }
    pub fn emit(&self,gpu: bool,pixels: usize,samples: u32) {
        if !self.enabled { return; }
        let record = NAMES.iter().zip(&self.sums).map(|(name,duration)|
            format!("{name}_ms={:.3}",duration.get().as_secs_f64()*1000.)).collect::<Vec<_>>().join(" ");
        eprintln!("REALTIME gpu={gpu} pixels={pixels} samples={samples} {record}");
    }
}

pub(super) struct Timer<'a> { started: Instant, total: &'a Cell<Duration> }
impl Drop for Timer<'_> {
    fn drop(&mut self) { self.total.set(self.total.get()+self.started.elapsed()); }
}
