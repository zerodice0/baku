use crate::{Geometry, Transform, topology};
use glam::Vec3;
use serde::{Deserialize, Deserializer, Serialize, Serializer};
use std::{
    collections::{BTreeMap, HashMap},
    hash::Hash,
    ops::{Deref, DerefMut},
    sync::{Arc, Mutex, OnceLock},
};

#[derive(Clone, Debug, Default)]
pub(crate) struct Mesh(Arc<Storage>);

#[derive(Debug, Default)]
struct Storage {
    geometry: Geometry,
    derived: Derived,
}

#[derive(Debug, Default)]
pub(crate) struct Derived {
    pub hash: OnceLock<[u8; 32]>,
    pub export: Mutex<crate::export::MeshExportCache>,
    pub topology: OnceLock<Arc<topology::Connectivity>>,
    pub triangle_metrics: OnceLock<topology::TriangleMetrics>,
    // Set after shape validation without repair; value certifies bit-identical identity baking.
    pub shape_valid: OnceLock<bool>,
    pub op_identity: OnceLock<[u8; 32]>,
    pub bounds: OnceLock<(Vec3, Vec3)>,
    pub uv: [OnceLock<Vec<[f32; 2]>>; 2],
    pub projection: Mutex<Vec<(crate::graph::MeshKey, ba_scene_graph::PreparedMesh)>>,
    pub world: Mutex<Vec<([u32; 9], topology::World)>>,
    evaluations: Mutex<Vec<Evaluation>>,
}

#[derive(Debug)]
struct Evaluation {
    font: bool,
    args: serde_json::Value,
    result: Mesh,
}

impl Clone for Storage {
    fn clone(&self) -> Self {
        Self {
            geometry: self.geometry.clone(),
            derived: Derived::default(),
        }
    }
}

impl Mesh {
    pub(crate) fn derived(&self) -> &Derived {
        &self.0.derived
    }

    pub(crate) fn index_topology(&self) -> &Arc<topology::Connectivity> {
        self.derived().topology.get_or_init(|| topology::index_topology(self))
    }

    pub(crate) fn with_positions(&self, positions: Vec<[f32; 3]>, mirrored: bool) -> Self {
        debug_assert_eq!(positions.len(), self.positions.len());
        let mut indices = self.indices.clone();
        if mirrored {
            for face in &mut indices {
                face.swap(1, 2);
            }
        }
        let result = Self::from(Geometry { positions, indices });
        if !mirrored && let Some(topology) = self.derived().topology.get() {
            let _ = result.derived().topology.set(Arc::clone(topology));
        }
        result
    }

    pub(crate) fn triangle_metrics(&self) -> &topology::TriangleMetrics {
        self.derived().triangle_metrics.get_or_init(|| topology::triangle_metrics(self))
    }

    pub(crate) fn op_id(&self) -> [u8; 32] {
        self.derived().op_identity.get().copied().unwrap_or_else(|| self.hash())
    }

    #[cfg(test)]
    pub(crate) fn same_storage(&self, other: &Self) -> bool {
        Arc::ptr_eq(&self.0, &other.0)
    }

    pub(crate) fn local_bounds(&self) -> (Vec3, Vec3) {
        *self.derived().bounds.get_or_init(|| crate::shape::bounds(self))
    }

    pub(crate) fn evaluate(
        &self,
        font: bool,
        args: &serde_json::Value,
        run: impl FnOnce() -> anyhow::Result<Self>,
    ) -> anyhow::Result<Self> {
        let mut cache = self.derived().evaluations.lock().unwrap();
        if let Some(entry) = cache.iter().find(|e| e.font == font && &e.args == args) {
            return Ok(entry.result.clone());
        }
        let result = run()?;
        if cache.len() == 4 {
            cache.remove(0);
        }
        debug_assert!(!Arc::ptr_eq(&self.0, &result.0));
        cache.push(Evaluation { font, args: args.clone(), result: result.clone() });
        Ok(result)
    }

    pub(crate) fn into_geometry(self) -> Geometry {
        Arc::unwrap_or_clone(self.0).geometry
    }
}

impl Deref for Mesh {
    type Target = Geometry;
    fn deref(&self) -> &Geometry {
        &self.0.geometry
    }
}

impl DerefMut for Mesh {
    fn deref_mut(&mut self) -> &mut Geometry {
        let mesh = Arc::make_mut(&mut self.0);
        mesh.derived = Derived::default();
        &mut mesh.geometry
    }
}

impl From<Geometry> for Mesh {
    fn from(geometry: Geometry) -> Self {
        Self(Arc::new(Storage {
            geometry,
            derived: Derived::default(),
        }))
    }
}

impl Serialize for Mesh {
    fn serialize<S: Serializer>(&self, serializer: S) -> Result<S::Ok, S::Error> {
        self.0.geometry.serialize(serializer)
    }
}

impl<'de> Deserialize<'de> for Mesh {
    fn deserialize<D: Deserializer<'de>>(deserializer: D) -> Result<Self, D::Error> {
        Geometry::deserialize(deserializer).map(Self::from)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::Object;

    #[test]
    fn mutable_geometry_invalidates_bounds_and_topology() {
        let mesh: Mesh = Geometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            indices: vec![[0, 1, 2]],
        }.into();
        let original = Object { geometry: mesh, ..Default::default() };
        let mut edited = original.clone();
        assert_eq!(original.geometry.local_bounds().1, Vec3::new(1., 1., 0.));
        assert_eq!(original.connectivity().boundary_edges, 3);
        let moved = original.geometry.with_positions(vec![[0., 0., 1.], [1., 0., 1.], [0., 1., 1.]], false);
        assert!(Arc::ptr_eq(original.geometry.index_topology(), moved.index_topology()));
        let independent = Mesh::from(Geometry { positions: moved.positions.clone(), indices: moved.indices.clone() });
        assert!(Arc::ptr_eq(original.geometry.index_topology(), independent.index_topology()));
        assert_eq!(original.world_aabb(), Some((Vec3::ZERO, Vec3::new(1., 1., 0.))));
        edited.geometry.positions[1][0] = 4.;
        edited.geometry.indices.clear();
        assert_eq!(edited.geometry.local_bounds().1, Vec3::new(4., 1., 0.));
        assert_eq!(edited.connectivity().boundary_edges, 0);
        assert!(!Arc::ptr_eq(original.geometry.index_topology(), edited.geometry.index_topology()));
        assert_eq!(edited.world_aabb(), Some((Vec3::ZERO, Vec3::new(4., 1., 0.))));
        assert_eq!(original.connectivity().boundary_edges, 3);
    }
}

/// Process-wide caches account for both entry count and retained payload bytes.
pub(crate) struct Lru<K, V> {
    entries: HashMap<K, (usize, u64, V)>,
    age: BTreeMap<u64, K>,
    clock: u64,
    bytes: usize,
    max_entries: usize,
    max_bytes: usize,
}

impl<K: Copy + Eq + Hash, V: Clone> Lru<K, V> {
    pub(crate) fn new(max_entries: usize, max_bytes: usize) -> Self {
        Self {
            entries: HashMap::new(),
            age: BTreeMap::new(),
            clock: 0,
            bytes: 0,
            max_entries,
            max_bytes,
        }
    }

    pub(crate) fn get(&mut self, key: &K) -> Option<V> {
        let (_, age, value) = self.entries.get_mut(key)?;
        self.age.remove(age);
        self.clock += 1;
        *age = self.clock;
        self.age.insert(*age, *key);
        Some(value.clone())
    }

    pub(crate) fn insert(&mut self, key: K, value: V, bytes: usize) {
        if bytes > self.max_bytes || self.get(&key).is_some() {
            return;
        }
        while self.entries.len() >= self.max_entries || bytes > self.max_bytes - self.bytes {
            let (_, oldest) = self.age.pop_first().expect("nonempty cache");
            let (size, _, _) = self.entries.remove(&oldest).expect("indexed cache entry");
            self.bytes -= size;
        }
        self.clock += 1;
        self.age.insert(self.clock, key);
        self.entries.insert(key, (bytes, self.clock, value));
        self.bytes += bytes;
    }
}

impl Transform {
    pub(crate) fn key(&self) -> [u32; 9] {
        let [x, y, z] = self.location.map(f32::to_bits);
        let [rx, ry, rz] = self.rotation.map(f32::to_bits);
        let [sx, sy, sz] = self.scale.map(f32::to_bits);
        [x, y, z, rx, ry, rz, sx, sy, sz]
    }
}
