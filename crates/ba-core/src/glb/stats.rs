//! Measure the emitted accessors, including seam splits. Weld only for
//! geometric edge incidence, and only within the current mesh node.
use glam::{DVec3, Vec3};
use serde_json::{Value, json};
use rustc_hash::FxHashMap;
use std::path::Path;

#[derive(Default)]
pub(super) struct Stats {
    objects: usize,
    vertices: usize,
    triangles: usize,
    degenerate: usize,
    non_manifold: usize,
    min: Vec3,
    max: Vec3,
}
#[derive(Default)]
pub(super) struct Weld {
    vertices: FxHashMap<[u32; 3], u32>,
    edges: FxHashMap<u64, u32>,
    ids: Vec<u32>,
}

impl Weld {
    pub fn new(vertices: usize, corners: usize) -> Self {
        Self {
            vertices: FxHashMap::with_capacity_and_hasher(vertices, Default::default()),
            edges: FxHashMap::with_capacity_and_hasher(corners, Default::default()),
            ids: Vec::with_capacity(vertices),
        }
    }
}

impl Stats {
    pub fn primitive(&mut self, weld: &mut Weld, positions: &[[f32; 3]], indices: &[u32]) {
        let Weld {
            vertices,
            edges,
            ids,
        } = weld;
        ids.clear();
        ids.reserve(positions.len());
        if self.vertices == 0 && let Some(&p) = positions.first() {
            self.min = Vec3::from_array(p);
            self.max = self.min;
        }
        self.vertices += positions.len();
        for &p in positions {
            let key = p.map(|v| if v == 0. { 0 } else { v.to_bits() });
            let next = vertices.len() as u32;
            let id = *vertices.entry(key).or_insert(next);
            ids.push(id);
            let v = Vec3::from_array(p);
            self.min = self.min.min(v);
            self.max = self.max.max(v);
        }
        for tri in indices.as_chunks::<3>().0 {
            let [a, b, c] = tri.map(|i| DVec3::from_array(positions[i as usize].map(f64::from)));
            let (ab, ac) = (b - a, c - a);
            let scale = ab
                .length_squared()
                .max(ac.length_squared())
                .max((b - c).length_squared());
            self.degenerate += usize::from(ab.cross(ac).length() <= 64. * f64::EPSILON * scale);
            let [a, b, c] = tri.map(|i| ids[i as usize]);
            let mut count_edge = |x: u32, y: u32| {
                let edge = (u64::from(x.min(y)) << 32) | u64::from(x.max(y));
                *edges.entry(edge).or_default() += 1;
            };
            // If a triangle collapses, count its one remaining edge only once.
            if a != b {
                count_edge(a, b);
                if a != c && b != c {
                    count_edge(b, c);
                    count_edge(c, a);
                }
            } else if a != c {
                count_edge(a, c);
            }
        }
        self.triangles += indices.len() / 3;
    }
    pub fn node(&mut self, weld: Weld) {
        self.objects += 1;
        self.non_manifold += weld.edges.values().filter(|&&n| n != 2).count();
    }
    pub fn merge(&mut self, mesh: &Self) {
        if self.vertices == 0 {
            self.min = mesh.min;
            self.max = mesh.max;
        } else if mesh.vertices != 0 {
            self.min = self.min.min(mesh.min);
            self.max = self.max.max(mesh.max);
        }
        self.vertices += mesh.vertices;
        self.objects += mesh.objects;
        self.triangles += mesh.triangles;
        self.degenerate += mesh.degenerate;
        self.non_manifold += mesh.non_manifold;
    }
    pub fn report(&self, path: &Path, bytes: u64) -> Value {
        json!({"path":path,"bytes":bytes,"objects":self.objects,"vertices":self.vertices,
            "triangles":self.triangles,"degenerate_tris":self.degenerate,"non_manifold_edges":self.non_manifold,
            "bounds_yup":{"min":self.min.to_array(),"max":self.max.to_array(),
                "size":(self.max.as_dvec3()-self.min.as_dvec3()).to_array()}})
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path;

    #[test]
    fn collapsed_triangle_does_not_double_count_edge() {
        let mut stats = Stats::default();
        let mut weld = Weld::default();
        // A single collapsed triangle (0, 0, 1) touches edge [0, 1] once (open boundary = 1),
        // NOT twice (which would falsely report 0 non-manifold edges!).
        let positions = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0]];
        stats.primitive(&mut weld, &positions, &[0, 0, 1]);
        stats.node(weld);
        let report = stats.report(Path::new("test.glb"), 0);
        assert_eq!(report["degenerate_tris"], json!(1));
        assert_eq!(report["non_manifold_edges"], json!(1));
    }
}
