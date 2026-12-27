//! Brush stroke, dyntopo and mask kernels on flat mesh arrays.
mod filter_color;
pub use filter_color::*;
mod dyntopo;
pub use dyntopo::{DynamicTopology,DyntopoDab,DyntopoDetail,DyntopoEdit,DyntopoFace,DyntopoGeometry,DyntopoVertex};
mod mesh;
mod stroke;
mod stroke_brushes;
mod transform;
mod uv;
mod curves;
pub use curves::*;
pub use uv::*;
pub use mesh::*;
pub use stroke::*;

/// Time a sculpt phase when detailed stroke tracing is enabled.
#[doc(hidden)]
pub fn trace_sculpt(phase: &'static str) -> impl Drop {
    use std::{sync::LazyLock, time::Instant};

    static ENABLED: LazyLock<bool> = LazyLock::new(|| std::env::var_os("BAKU_TRACE_SCULPT").is_some());
    struct Phase {
        name: &'static str,
        start: Option<Instant>,
    }
    impl Drop for Phase {
        fn drop(&mut self) {
            if let Some(start) = self.start {
                eprintln!("[sculpt] {} {:.3} ms", self.name, start.elapsed().as_secs_f64() * 1000.);
            }
        }
    }
    Phase { name: phase, start: (*ENABLED).then(Instant::now) }
}
