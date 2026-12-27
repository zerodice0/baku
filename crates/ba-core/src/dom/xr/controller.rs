use super::{Pose, runtime::from_xr, viewport::{Instance, buffer}, vulkan::{self, ControllerJoints, ControllerKey, Gpu}};
use anyhow::{Context, Result, ensure};
use glam::Mat4;
use openxr as xr;
use std::ops::Range;
use wgpu::{self as w, BufferUsages as Usage};

type Session = xr::Session<xr::Vulkan>;

#[derive(Default)]
pub(super) struct Controller {
    key: Option<ControllerKey>,
    model: Option<Model>,
}

struct Node {
    parent: Option<usize>,
    joint: Option<usize>,
    local: Mat4,
    world: Mat4,
    indices: Range<u32>,
}

struct Geometry {
    positions: Vec<[f32; 3]>,
    indices: Vec<u32>,
    nodes: Vec<Node>,
    joints_claimed: Vec<bool>,
}

impl Geometry {
    fn read(bytes: &[u8], names: &[(String, String)]) -> Result<Self> {
        let asset = gltf::Gltf::from_slice(bytes)?;
        let blob = asset.blob.as_deref().context("Controller model has no binary buffer")?;
        let scene = asset.default_scene().or_else(||asset.scenes().next()).context("Controller model has no scene")?;
        let mut geometry = Self { positions: Vec::new(), indices: Vec::new(), nodes: Vec::new(), joints_claimed: vec![false; names.len()] };
        let mut todo: Vec<_> = scene.nodes().map(|node| (node, None, "")).collect();
        while let Some((node, parent, parent_name)) = todo.pop() {
            let start = geometry.indices.len();
            if let Some(mesh) = node.mesh() {
                for part in mesh.primitives().filter(|p| p.mode() == gltf::mesh::Mode::Triangles) {
                    let reader = part.reader(|buf| matches!(buf.source(), gltf::buffer::Source::Bin).then_some(blob));
                    let Some(positions) = reader.read_positions() else { continue; };
                    let len = positions.len() as u32;
                    let offset = u32::try_from(geometry.positions.len())?;
                    offset.checked_add(len).context("Controller model index overflow")?;
                    match reader.read_indices() {
                        Some(indices) => {
                            let indices = indices.into_u32();
                            ensure!(indices.len().is_multiple_of(3), "Incomplete triangle in controller model");
                            for index in indices {
                                ensure!(index < len, "Controller model index outside primitive");
                                geometry.indices.push(offset + index);
                            }
                        }
                        None => {
                            ensure!(len.is_multiple_of(3), "Incomplete triangle in controller model");
                            geometry.indices.extend(offset..offset + len);
                        }
                    }
                    geometry.positions.extend(positions);
                }
            }
            let name = node.name().unwrap_or_default();
            let joint = names.iter().zip(&mut geometry.joints_claimed).position(|((p, n), used)| {
                if *used || p != parent_name || n != name { return false; }
                *used = true;
                true
            });
            let index = geometry.nodes.len();
            geometry.nodes.push(Node { parent, joint, local: Mat4::from_cols_array_2d(&node.transform().matrix()),
                world: Mat4::IDENTITY, indices: u32::try_from(start)?..u32::try_from(geometry.indices.len())? });
            todo.extend(node.children().map(|child| (child, Some(index), name)));
        }
        ensure!(!geometry.indices.is_empty(), "Controller model has no triangles");
        Ok(geometry)
    }
}

struct Model {
    joints: ControllerJoints,
    poses: Vec<Mat4>,
    nodes: Vec<Node>,
    data: Vec<Instance>,
    positions: w::Buffer,
    indices: w::Buffer,
    instances: w::Buffer,
}

impl Model {
    fn load(session: &Session, gpu: &Gpu, key: ControllerKey) -> Result<Self> {
        let (bytes, names) = vulkan::controller_data(session, key)?;
        let Geometry { positions, indices, nodes, .. } = Geometry::read(&bytes, &names)?;
        let count = nodes.iter().filter(|n| !n.indices.is_empty()).count();
        let positions = buffer(&gpu.device, bytemuck::cast_slice(&positions), Usage::VERTEX);
        let indices = buffer(&gpu.device, bytemuck::cast_slice(&indices), Usage::INDEX);
        let instances = gpu.device.create_buffer(&w::BufferDescriptor { label: Some("OpenXR controller model transforms"),
            size: (count * std::mem::size_of::<Instance>()) as u64, usage: Usage::VERTEX | Usage::COPY_DST, mapped_at_creation: false });
        Ok(Self { joints: ControllerJoints::new(names.len()), poses: Vec::with_capacity(names.len()), nodes,
            data: Vec::with_capacity(count), positions, indices, instances })
    }

    fn update(&mut self, session: &Session, gpu: &Gpu, key: ControllerKey, grip: Mat4, color: [f32; 4]) {
        self.poses.clear();
        if let Ok(poses) = self.joints.locate(session, key) {
            self.poses.extend(poses.map(|p| from_xr(p).scaled(1.)));
        }
        self.data.clear();
        for index in 0..self.nodes.len() {
            let node = &self.nodes[index];
            let parent = node.parent.map_or(grip, |i| self.nodes[i].world);
            let local = node.joint.and_then(|i| self.poses.get(i)).copied().unwrap_or(node.local);
            let world = parent * local;
            if !node.indices.is_empty() { self.data.push(Instance::new(world, color)); }
            self.nodes[index].world = world;
        }
        gpu.queue.write_buffer(&self.instances, 0, bytemuck::cast_slice(&self.data));
    }
}

impl Controller {
    pub fn update(&mut self, session: &Session, gpu: &Gpu, path: xr::Path, pose: Pose, scale: f32, color: [f32; 4]) {
        let key = vulkan::controller_key(session, path).ok().flatten();
        if key != self.key {
            self.key = key;
            self.model = key.and_then(|key| Model::load(session, gpu, key)
                .inspect_err(|error| eprintln!("OpenXR controller model: {error:#}")).ok());
        }
        if let (Some(model), Some(key)) = (&mut self.model, key) {
            model.update(session, gpu, key, pose.scaled(scale), color);
        }
    }

    pub fn draw(&self, pass: &mut w::RenderPass<'_>) -> bool {
        let Some(model) = &self.model else { return false; };
        pass.set_vertex_buffer(0, model.positions.slice(..));
        pass.set_vertex_buffer(1, model.instances.slice(..));
        pass.set_index_buffer(model.indices.slice(..), w::IndexFormat::Uint32);
        for (instance, node) in model.nodes.iter().filter(|n| !n.indices.is_empty()).enumerate() {
            let instance = instance as u32;
            pass.draw_indexed(node.indices.clone(), 0, instance..instance+1);
        }
        true
    }
}
