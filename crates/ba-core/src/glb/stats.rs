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
    // Four forward neighbours fit the common low-valence case. The
    // remaining edges use a hash table; high-valence fans stay linear.
    adjacent: Vec<[u32; 4]>,
    overflow: FxHashMap<u64, u8>,
    ids: Vec<u32>,
    non_manifold: usize,
}

impl Weld {
    pub fn new(vertices: usize) -> Self {
        Self {
            vertices: FxHashMap::with_capacity_and_hasher(vertices, Default::default()),
            adjacent: Vec::with_capacity(vertices),
            ids: Vec::with_capacity(vertices),
            ..Self::default()
        }
    }

    #[inline]
    fn edge(&mut self, a: u32, b: u32) {
        let (a, b) = (a.min(b), a.max(b));
        if b <= u32::MAX >> 2 {
            let key = b << 2;
            for entry in &mut self.adjacent[a as usize] {
                if *entry == 0 {
                    *entry = key | 1;
                    self.non_manifold += 1;
                    return;
                }
                if *entry & !3 == key {
                    match *entry & 3 {
                        1 => { *entry += 1; self.non_manifold -= 1; }
                        2 => { *entry += 1; self.non_manifold += 1; }
                        _ => {}
                    }
                    return;
                }
            }
        }
        let count = self.overflow.entry((u64::from(a) << 32) | u64::from(b)).or_default();
        match *count {
            0 | 2 => { *count += 1; self.non_manifold += 1; }
            1 => { *count += 1; self.non_manifold -= 1; }
            _ => {}
        }
    }
}

impl Stats {
    pub fn primitive(&mut self, weld: &mut Weld, positions: &[[f32; 3]], indices: &[u32]) {
        weld.ids.clear();
        weld.ids.reserve(positions.len());
        if self.vertices == 0 && let Some(&p) = positions.first() {
            self.min = Vec3::from_array(p);
            self.max = self.min;
        }
        self.vertices += positions.len();
        for &p in positions {
            let key = p.map(|v| if v == 0. { 0 } else { v.to_bits() });
            let next = weld.vertices.len() as u32;
            let id = *weld.vertices.entry(key).or_insert_with(|| {
                weld.adjacent.push([0; 4]);
                next
            });
            weld.ids.push(id);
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
            let [a, b, c] = tri.map(|i| weld.ids[i as usize]);
            // If a triangle collapses, count its one remaining edge only once.
            if a != b {
                weld.edge(a, b);
                if a != c && b != c {
                    weld.edge(b, c);
                    weld.edge(c, a);
                }
            } else if a != c {
                weld.edge(a, c);
            }
        }
        self.triangles += indices.len() / 3;
    }
    pub fn node(&mut self, weld: Weld) {
        self.objects += 1;
        self.non_manifold += weld.non_manifold;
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
    pub fn has_triangles(&self) -> bool {
        self.triangles != 0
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
    fn repeated_fan_edges_cross_primitive_boundaries() {
        let mut stats = Stats::default();
        let mut weld = Weld::default();
        let positions = [
            [0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [-1., 0., 0.],
            [0., -1., 0.], [0., 0., 1.], [0., 0., -1.],
        ];
        let fan = [0, 1, 2, 0, 3, 4, 0, 5, 6];
        stats.primitive(&mut weld, &positions, &fan);
        stats.primitive(&mut weld, &positions, &fan);
        stats.primitive(&mut weld, &positions, &[0, 5, 6]);
        stats.node(weld);
        assert_eq!(stats.report(Path::new("fan.glb"), 0)["non_manifold_edges"], 3);
    }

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
