//! Scene exchange through OpenUSD's USDA, crate and package codecs.

mod cache;
mod geometry;
mod native;
mod reader;
mod shading;
mod skel;
mod skel_write;
mod writer;
mod xform;

#[cfg(test)]
mod tests;

use super::model::Target;
use glam::Mat4;

#[derive(Clone, Debug, Default, PartialEq)]
pub(super) struct SceneData {
    pub nodes: Vec<Node>,
    pub cameras: Vec<CameraData>,
    pub lights: Vec<LightData>,
    pub fps: Option<f64>,
    pub range: Option<(i64, i64)>,
    pub cache_path: Option<std::path::PathBuf>,
    pub cache_sources: std::collections::HashMap<usize, cache::Source>,
    pub mesh_samples: std::collections::HashMap<usize, Vec<(i64, cache::Frame)>>,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) struct Node {
    pub name: String,
    pub parent: Option<usize>,
    pub target: Option<Target>,
    pub local: Mat4,
    pub reset: bool,
    pub samples: Vec<(f64, Mat4)>,
    pub purpose: String,
    pub geometry: Geometry,
}

#[derive(Clone, Debug, PartialEq)]
pub(super) enum Geometry {
    Polygon { subdivision: Option<&'static str> },
    Points { widths: Vec<f32> },
    Curves { counts: Vec<i32>, cyclic: bool, widths: Vec<f32> },
}

impl Default for Geometry {
    fn default() -> Self { Self::Polygon { subdivision: None } }
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct CameraData {
    pub focal: f32,
    pub sensor: [f32; 2],
    pub shift: [f32; 2],
    pub focus: f32,
    pub f_stop: f32,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(super) struct LightData {
    pub shape: &'static str,
    pub size: [f32; 2],
    pub radius: f32,
    pub angle: f32,
    pub spread: f32,
    pub normalize: bool,
    pub exposure: f32,
    pub use_temperature: bool,
    pub temperature: f32,
    pub diffuse: f32,
    pub specular: f32,
}

pub(super) use native::{attach, collect_hierarchy, create_nonmesh, set_camera, set_light};
pub(super) use shading::capture as capture_materials;
pub(super) use writer::write;

pub(super) fn read(
    bytes: Vec<u8>, origin: impl AsRef<std::path::Path>, load: &impl Fn(&str) -> Result<Vec<u8>, String>, fps: f32,
) -> Result<super::model::Model, String> {
    let origin = origin.as_ref();
    let mut model = ba_blend::mesh::usd::with_stage(bytes, origin, load, |stage, registry| {
        reader::read(stage, registry, fps)
    })?;
    cache::set_path(&mut model.usd, origin);
    Ok(model)
}
