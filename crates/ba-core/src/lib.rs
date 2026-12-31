//! Local coordinator. Construction, session capabilities and the
//! compiler backend belong to the host, never to a remote request.
#![deny(unsafe_op_in_unsafe_fn)]
pub mod blend_bridge;
pub mod bmesh;
pub mod brush_essentials;
pub mod cam_sidecar;
pub mod broker;
pub mod compiler;
pub mod compositor;
pub mod cycles_live;
pub mod dom;
pub mod file_source;
pub mod format_string;
mod eevee;

pub fn warm_realtime_gpu() -> Result<(), String> { eevee::warm_gpu() }
pub mod ply;
pub mod spz;
mod grease_pencil_curve_fit;
mod grease_pencil_potrace;
pub mod geonodes_bridge;
pub mod glb;
pub mod ipc;
pub mod lasso;
pub mod lightmap;
pub mod lint;
pub mod perf_ring;
pub mod preview_raster;
pub mod projection;
pub mod route;
pub mod scene;
pub mod schema_oracle;
pub mod session;
pub mod shader_limits;
mod store;
pub mod studio;
mod tandem;
mod triangulate;
pub mod viewport;
pub const VIEWPORT_SHADER_WGSL: &str = include_str!("viewport_shader.wgsl");

#[cfg(any(target_os = "linux", target_os = "windows"))]
mod xr_vulkan;

#[cfg_attr(unix, path = "unix.rs")]
#[cfg_attr(windows, path = "windows.rs")]
mod transport;

pub use ba_scene_graph::ActorRole;
pub use broker::CoreBroker;
pub use ipc::Client;
pub use session::{CommitRequest, ConflictError, Edit, Session};
pub use store::{SceneStore, Subscription};
pub use tandem::{AgentBatch, ExternalEdit};
