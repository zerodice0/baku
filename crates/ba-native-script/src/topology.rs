//! Script-side topology cache bindings.
use crate::{Object, Transform};
use ba_shape::MeshRef;
use glam::Vec3;
use serde_json::Value;

pub(crate) use ba_shape::topology::{Connectivity, PARALLEL_MESH, TriangleMetrics, World, from_buffers, index_topology, triangle_metrics};

impl Object {
    fn mesh_ref(&self) -> MeshRef<'_> {
        MeshRef { geometry: &self.geometry, transform: &self.transform }
    }

    fn with_world<T>(&self, f: impl FnOnce(&mut World) -> T) -> T {
        let key = self.transform.key();
        let mut cache = self.geometry.derived().world.lock().unwrap();
        if let Some(entry) = cache.iter_mut().find(|(k, _)| k == &key) {
            return f(&mut entry.1);
        }
        // A prototype can have many instances. Bound old transforms while
        // retaining enough entries for repeated instance queries.
        if cache.len() == 64 {
            cache.remove(0);
        }
        let mut world = World::default();
        let result = f(&mut world);
        cache.push((key, world));
        result
    }

    pub(crate) fn world_bounds(&self) -> (Vec3, Vec3) {
        let bounds = || self.geometry.local_bounds();
        self.with_world(|world| world.bounds(self.mesh_ref(), self.identity_geometry().then_some(&bounds)))
    }

    pub(crate) fn world_aabb(&self) -> Option<(Vec3, Vec3)> {
        let (lo, hi) = self.world_bounds();
        (lo.is_finite() && hi.is_finite()).then_some((lo, hi))
    }

    pub(crate) fn connectivity(&self) -> &Connectivity {
        self.geometry.index_topology()
    }

    fn identity_geometry(&self) -> bool {
        self.geometry.derived().shape_valid.get() == Some(&true)
            && self.transform.key() == Transform::default().key()
    }

    pub(crate) fn watertight(&self) -> bool {
        self.connectivity().closed && self.with_world(|world| {
            world.watertight(self.mesh_ref(), || {
                self.identity_geometry() || self.geometry.triangle_metrics().certifies_transform(
                    &self.transform,
                    || self.geometry.local_bounds(),
                )
            })
        })
    }
}

pub(crate) fn inspect(object: &Object) -> anyhow::Result<Value> {
    let connectivity = object.connectivity();
    let bounds = || object.geometry.local_bounds();
    Ok(object.with_world(|world| world.inspect(
        &object.name, object.mesh_ref(), connectivity, object.identity_geometry().then_some(&bounds),
    )))
}
