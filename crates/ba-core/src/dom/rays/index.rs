//! A refittable top-level BVH over objects with an authored polygon cage.
use super::{Handle, RayBounds, V3};
use crate::dom::geom::bvh::BoxBvh;
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
pub(super) struct Item {
    pub object: Handle,
    pub order: usize,
    pub rows: [f32; 16],
    pub bounds: RayBounds,
}

pub(in crate::dom) struct SceneIndex {
    layer: Handle,
    visibility: Option<([u16;2],u32)>,
    // Keep exactly the evaluated view layer's object order for ray ties.
    pub(super) items: Vec<Item>,
    tree: BoxBvh,
    by_object: HashMap<u64, usize>,
    pub(super) root_objects: HashSet<u64>,
    pub(super) has_instances: bool,
    pub(super) fallback: Vec<(usize, Handle)>,
    pub(super) incremental: bool,
}

impl SceneIndex {
    pub(super) fn new(
        layer: Handle,
        visibility: Option<([u16;2],u32)>,
        items: Vec<Item>,
        root_objects: HashSet<u64>,
        has_instances: bool,
        fallback: Vec<(usize, Handle)>,
        incremental: bool,
    ) -> Self {
        let tree = BoxBvh::build(items.iter().map(|item| item.bounds.arrays()));
        let by_object = if incremental {
            items.iter().enumerate().map(|(i, item)| (item.object.old(), i)).collect()
        } else {
            HashMap::new()
        };
        Self { layer, visibility, tree, by_object, items, root_objects, has_instances, fallback, incremental }
    }

    pub(super) fn refit(&mut self, old: u64, rows: [f32; 16], bounds: RayBounds) {
        let item = self.by_object[&old];
        self.items[item].rows = rows;
        self.items[item].bounds = bounds;
        self.tree.refit(item, bounds.arrays());
    }

    pub(super) fn can_refit(&self, old: u64) -> Option<Handle> {
        self.by_object.get(&old).map(|&item| self.items[item].object)
    }

    pub(super) fn candidates(&self, origin: V3, direction: V3, limit: f64) -> Vec<usize> {
        let mut out = Vec::new();
        self.tree.ray_candidates(origin, direction, limit, &mut out);
        out
    }
}

#[derive(Default)]
pub(in crate::dom) struct SceneCache {
    pub(super) scene: Option<SceneIndex>,
    pub(super) moved: HashSet<u64>,
    pub(super) generation: u64,
}

impl SceneCache {
    pub(in crate::dom) fn record_edit(
        &mut self, old: u64, new: u64, transforms_only: bool, owners: impl Iterator<Item = u64>,
    ) {
        if self.generation == old && self.scene.as_ref().is_some_and(|s| s.incremental) && transforms_only {
            self.generation = new;
            self.moved.extend(owners);
            if self.moved.len() <= 4096 { return; }
        }
        *self = Self::default();
    }

    pub(super) fn select(&mut self, generation: u64, layer: Handle, visibility: Option<([u16;2],u32)>) {
        if self.generation != generation || self.scene.as_ref().is_some_and(|scene| scene.layer != layer || scene.visibility != visibility) {
            *self = Self { generation, ..Self::default() };
        }
    }
}
