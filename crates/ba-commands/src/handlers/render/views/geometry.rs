//! Measure evaluated world-space bounds for framing `render.contact_sheet` targets.
use ba_core::dom::NativeEngine;
use glam::{DMat4, DVec3};
use std::collections::HashSet;

pub(super) struct Bounds {
    pub min: DVec3,
    pub max: DVec3,
    pub triangles: usize,
}

impl Bounds {
    pub fn measure(eng: &NativeEngine, name: &str, _simplify: i32) -> Result<Self, String> {
        let meshes = eng.evaluated_meshes().map_err(|e| e.to_string())?;
        let mut min = DVec3::splat(f64::INFINITY);
        let mut max = DVec3::splat(f64::NEG_INFINITY);
        let mut triangles = 0usize;
        let mut hidden = false;
        for mesh in meshes {
            if mesh.name != name {
                continue;
            }
            // A target must be visible to camera rays, not merely to shadow or
            // reflection rays. A zero-scale helper is not a hidden object.
            if mesh.visibility & 1 == 0 {
                hidden |= mesh.visibility != 0
                    || mesh.flags & ba_scene_graph::Entity::AUTHORED_HIDDEN != 0;
                continue;
            }
            if mesh.triangles.is_empty() {
                continue;
            }
            let a = mesh.transform.map(f64::from);
            let world = DMat4::from_cols_array(&[
                a[0], a[4], a[8], 0.0, a[1], a[5], a[9], 0.0, a[2], a[6], a[10], 0.0, a[3], a[7],
                a[11], 1.0,
            ]);
            for p in &mesh.positions {
                let wp = world.transform_point3(DVec3::from(p.map(f64::from)));
                if wp.is_finite() {
                    min = min.min(wp);
                    max = max.max(wp);
                }
            }
            triangles += mesh.triangles.len();
        }
        if triangles == 0 || !min.is_finite() || !max.is_finite() {
            return Err(if hidden {
                "object is hidden from the camera"
            } else {
                "object has no visible triangles"
            }
            .into());
        }
        Ok(Self {
            min,
            max,
            triangles,
        })
    }
}

pub(super) fn instance_sources(_eng: &NativeEngine, _name: &str, _out: &mut HashSet<String>) {}