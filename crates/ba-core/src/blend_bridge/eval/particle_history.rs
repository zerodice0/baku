//! Particle dynamics steps see the current evaluated cage; birth matrices
//! are evaluated at the particle's exact time, including its parent chain.
use super::super::super::{animation, constraints, matrix, rigs, shapes, world_transform};
use super::world;
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, mesh::Mesh, scene::Object};
use ba_scene_graph::{Entity, Id, Scene};
use glam::Mat4;
use std::{collections::HashMap, path::Path};

fn id(old: u64) -> Id {
    let mut id = [0; 16];
    id[..8].copy_from_slice(&old.to_le_bytes());
    id
}

pub(super) fn moving(file: &Blend<'_>, object: &Object) -> bool {
    file.get(object.old).is_some_and(|o| {
        o.ptr("adt") != 0 || o.ptr("parent") != 0 || o.list("constraints").next().is_some()
    })
}

pub(super) fn deforming(file: &Blend<'_>, object: &Object) -> bool {
    file.get(object.data).is_some_and(|m| m.ptr("key") != 0)
        || object
            .modifiers
            .iter()
            .any(|m| m.show_viewport && !super::super::skip_in_stack(&m.kind))
}

pub(super) struct History<'a> {
    file: &'a Blend<'a>,
    dir: &'a Path,
    raw: Vec<Object>,
    work: usize,
}

pub(super) struct Frame {
    objects: Vec<Object>,
    transforms: HashMap<u64, Mat4>,
    posed: rigs::Sample,
    time: f32,
}

impl<'a> History<'a> {
    pub(super) fn new(file: &'a Blend<'a>, dir: &'a Path) -> Self {
        Self {
            file,
            dir,
            raw: file.objects().collect(),
            work: 0,
        }
    }

    pub(super) fn sample(&mut self, time: f32, pose: bool) -> Result<Frame> {
        self.work = self.work.saturating_add(self.raw.len());
        ensure!(
            self.work <= 10_000_000,
            "particle animation sampling budget exceeded"
        );
        let mut objects = self.raw.clone();
        let influences = animation::sample(self.file, &mut objects, time);
        let posed = if pose
            || objects
                .iter()
                .any(|o| o.ty == ba_blend::scene::ObjectType::Armature)
        {
            rigs::evaluate_pose(self.file, self.dir, &objects, time)
        } else {
            rigs::Sample::default()
        };
        let mut graph = Scene::default();
        for object in &objects {
            let key = id(object.old);
            let mut entity = Entity::new(key);
            entity.transform = world_transform(object);
            graph.entities.insert(key, entity);
        }
        constraints::apply(
            self.file,
            self.dir,
            &mut graph,
            &posed.poses,
            &influences,
            id,
        );
        let transforms = objects
            .iter()
            .filter_map(|o| {
                graph
                    .entities
                    .get(&id(o.old))
                    .map(|e| (o.old, matrix(e.transform)))
            })
            .collect();
        Ok(Frame {
            objects,
            transforms,
            posed,
            time,
        })
    }
}

impl Frame {
    pub(super) fn world(&self, file: &Blend<'_>, old: u64) -> Mat4 {
        self.transforms
            .get(&old)
            .copied()
            .unwrap_or_else(|| world(file, old))
    }
    pub(super) fn cage(&self, file: &Blend<'_>, old: u64, stop: u64, stack: bool) -> Result<Mesh> {
        let object = self
            .objects
            .iter()
            .find(|o| o.old == old)
            .context("missing particle sampling object")?;
        let mut source = file.mesh(object.data)?;
        if !self.posed.skins.contains_key(&old)
            && file.get(source.old).is_some_and(|m| m.ptr("key") != 0)
        {
            source.positions = shapes::positions_for_object(file, old, &source, self.time)?;
            source.normals.clear();
            source.custom_normals = None;
        }
        if stop == 0 {
            return Ok(source);
        }
        let nodes = super::super::NodesContext::new(
            &self.objects,
            &self.posed.skins,
            &self.transforms,
            &self.posed.poses,
        );
        let (mesh, _) = super::super::hair_emitter_pair(
            file,
            &source,
            object,
            stop,
            stack,
            &mut 2_000_000,
            &nodes,
        )?;
        Ok(mesh)
    }
}
