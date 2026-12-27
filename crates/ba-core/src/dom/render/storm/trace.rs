use std::{sync::LazyLock, time::Instant};

pub(super) struct Timer(Option<(Instant, Option<u64>)>);

impl Timer {
    pub fn start() -> Self {
        static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("BAKU_TRACE_RENDER_PHASES").is_some());
        Self(ENABLED.then(|| (Instant::now(), process_cpu_ticks())))
    }

    pub fn end(self, phase: &str) {
        let Some((start, cpu)) = self.0 else { return };
        let ms = start.elapsed().as_secs_f64() * 1e3;
        if let Some(ticks) = cpu.zip(process_cpu_ticks()).map(|(a,b)| b.saturating_sub(a)) {
            eprintln!("render_phase storm.{phase} {ms:.3} ms ({ticks} CPU ticks)");
        } else {
            eprintln!("render_phase storm.{phase} {ms:.3} ms");
        }
    }
}

pub(super) fn phase<T>(name: &str, run: impl FnOnce() -> T) -> T {
    let timer = Timer::start();
    let result = run();
    timer.end(name);
    result
}

fn process_cpu_ticks() -> Option<u64> {
    if !cfg!(target_os = "linux") { return None; }
    let stat = std::fs::read_to_string("/proc/self/stat").ok()?;
    let mut fields = stat.rsplit_once(')')?.1.split_ascii_whitespace().skip(11);
    Some(fields.next()?.parse::<u64>().ok()? + fields.next()?.parse::<u64>().ok()?)
}
