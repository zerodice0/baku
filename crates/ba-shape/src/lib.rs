//! Pure-Rust geometry, solid modeling, CSG boolean, modifier, and topology helpers.
//!
//! Zero script VM dependency; consumed directly by `ba-ffi` (and Blood programs via
//! `bindings/blood/model.blood`).
#![forbid(unsafe_code)]

pub mod boolean;
pub mod cache;
pub mod modifiers;
pub mod primitives;
pub mod shape;
pub mod text;
pub mod topology;

pub use shape::model;

use anyhow::{Context, Result};
use glam::{EulerRot, Mat4, Quat};
use serde::{Deserialize, Serialize};
use serde_json::Value;

#[derive(Debug, thiserror::Error)]
#[error("FallbackRequired: {reason}")]
pub struct FallbackRequired {
    pub reason: String,
}

impl FallbackRequired {
    /// API identifier used by script callers when reporting a fallback.
    pub fn api(&self) -> &str {
        self.reason
            .split_once(": ")
            .map_or(&self.reason, |(api, _)| api)
    }
}

pub fn fallback(reason: impl Into<String>) -> anyhow::Error {
    FallbackRequired {
        reason: reason.into(),
    }
    .into()
}

pub fn only(p: &Value, keys: &[&str]) -> Result<()> {
    for key in p.as_object().context("expected an options object")?.keys() {
        if !keys.contains(&key.as_str()) {
            return Err(fallback(format!("unsupported option: {key}")));
        }
    }
    Ok(())
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Geometry {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<[u32; 3]>,
}

/// A borrowed scene mesh. Callers keep ownership of their scene state and
/// lend kernels only the geometry and transform they need.
#[derive(Clone, Copy)]
pub struct MeshRef<'a> {
    pub geometry: &'a Geometry,
    pub transform: &'a Transform,
}

pub type MeshLookup<'a> = dyn Fn(&str) -> Option<MeshRef<'a>> + 'a;

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Document {
    pub(crate) meshes: Vec<Object>,
}

#[cfg(test)]
impl Document {
    fn mesh(&self, name: &str) -> Option<MeshRef<'_>> {
        self.meshes.iter().find(|mesh| mesh.name == name).map(|mesh| MeshRef {
            geometry: &mesh.geometry,
            transform: &mesh.transform,
        })
    }
}

#[cfg(test)]
#[derive(Default)]
pub(crate) struct Object {
    pub(crate) name: String,
    pub(crate) transform: Transform,
    pub(crate) geometry: Geometry,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
pub struct Transform {
    pub location: [f32; 3],
    #[serde(alias = "rotation_euler")]
    pub rotation: [f32; 3],
    pub scale: [f32; 3],
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            location: [0.; 3],
            rotation: [0.; 3],
            scale: [1.; 3],
        }
    }
}

impl Transform {
    pub fn matrix(&self) -> Mat4 {
        let [x, y, z] = self.rotation;
        Mat4::from_scale_rotation_translation(
            self.scale.into(),
            Quat::from_euler(EulerRot::ZYX, z, y, x),
            self.location.into(),
        )
    }

    pub fn key(&self) -> [u32; 9] {
        let [x, y, z] = self.location.map(f32::to_bits);
        let [rx, ry, rz] = self.rotation.map(f32::to_bits);
        let [sx, sy, sz] = self.scale.map(f32::to_bits);
        [x, y, z, rx, ry, rz, sx, sy, sz]
    }
}

pub const CUBE_QUADS: [[u32; 4]; 6] = [
    [0, 3, 2, 1],
    [4, 5, 6, 7],
    [0, 1, 5, 4],
    [1, 2, 6, 5],
    [2, 3, 7, 6],
    [3, 0, 4, 7],
];

fn unit_cube() -> Geometry {
    cube(0.5)
}

fn cube(s: f32) -> Geometry {
    let positions = vec![
        [-s, -s, -s],
        [s, -s, -s],
        [s, s, -s],
        [-s, s, -s],
        [-s, -s, s],
        [s, -s, s],
        [s, s, s],
        [-s, s, s],
    ];
    let indices = CUBE_QUADS
        .iter()
        .flat_map(|&[a, b, c, d]| [[a, b, c], [a, c, d]])
        .collect();
    Geometry { positions, indices }
}

fn unit_plane() -> Geometry {
    plane(0.5)
}

fn plane(s: f32) -> Geometry {
    Geometry {
        positions: vec![[-s, -s, 0.], [s, -s, 0.], [s, s, 0.], [-s, s, 0.]],
        indices: vec![[0, 1, 2], [0, 2, 3]],
    }
}
