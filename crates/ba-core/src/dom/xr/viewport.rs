use super::{Pose, Sample, Settings, controller::Controller, overlays::{Annotations, Display, Outlines}, vulkan::{Eye, Gpu}};
use ba_scene_graph::{Id, MeshView, Snapshot, H};
use bytemuck::{Pod, Zeroable};
use glam::{Mat4, Vec2, Vec3, Vec4};
use super::{navigation::{TeleportHit, TeleportPreview}, surfaces};
use rustc_hash::FxHashMap;
use std::{ops::Range, sync::Arc};
use wgpu::{self as w, BufferUsages as Usage, util::DeviceExt};

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniform {
    projection: [[f32; 4]; 4],
    inverse: [[f32; 4]; 4],
    preview: [[f32; 4]; 4],
    eye: [f32; 4],
    pixel_grid: [f32; 4],
    flags: [u32; 4],
    style: [f32; 4],
    axes: [[f32; 4]; 3],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
pub(super) struct Instance {
    world: [[f32; 4]; 4],
    color: [f32; 4],
    state: [u32; 4],
}

impl Instance {
    pub(super) fn new(world: Mat4, color: [f32; 4]) -> Self {
        Self { world: world.to_cols_array_2d(), color, state: [0; 4] }
    }
}

type MeshKey = (H, H, H, H);

struct Mesh {
    points: w::Buffer,
    normals: Option<w::Buffer>,
    indices: w::Buffer,
    slots: Vec<(usize, Range<u32>)>,
    used: bool,
}

pub(super) fn buffer(device: &w::Device, bytes: &[u8], usage: Usage) -> w::Buffer {
    device.create_buffer_init(&w::util::BufferInitDescriptor { label: Some("XR viewport stream"), contents: bytes, usage })
}

impl Mesh {
    fn new(device: &w::Device, view: &MeshView<'_>) -> Self {
        let material = |word: &[u8; 4]| u32::from_le_bytes(*word) as usize;
        let (indices, slots) = if view.slots.len() <= 1 || view.tri_material.is_empty() {
            (buffer(device, bytemuck::cast_slice(view.indices), Usage::INDEX), vec![(0, 0..view.record.triangles * 3)])
        } else {
            let mut counts = vec![0_u32; view.slots.len()];
            for slot in view.tri_material.iter().map(material) { counts[slot] += 3; }
            let mut end = 0;
            let mut starts: Vec<_> = counts.iter().map(|count| { let a = end; end += count; a }).collect();
            let slots = starts.iter().zip(counts).enumerate().filter_map(|(slot, (&start, count))|
                (count != 0).then_some((slot, start..start + count))).collect();
            let mut sorted = vec![[0_u8; 12]; view.indices.len()];
            for (triangle, slot) in view.indices.iter().zip(view.tri_material.iter().map(material)) {
                sorted[(starts[slot] / 3) as usize] = *triangle;
                starts[slot] += 3;
            }
            (buffer(device, bytemuck::cast_slice(&sorted), Usage::INDEX), slots)
        };
        Self {
            points: buffer(device, bytemuck::cast_slice(view.positions), Usage::VERTEX),
            normals: view.normals.filter(|n| n.len() == view.positions.len())
                .map(|n| buffer(device, bytemuck::cast_slice(n), Usage::VERTEX)),
            indices, slots, used: true,
        }
    }
}

struct Draw { key: MeshKey, object: Id, indices: Range<u32>, instance: u32 }

const PREVIEW_POINTS: usize = 6 * (23 + 64 * 2);

struct View {
    uniform: w::Buffer,
    bindings: w::BindGroup,
    teleport: w::Buffer,
}

fn preview_mesh(preview: &TeleportPreview, vp: Mat4, inverse: Mat4, extent: [f32; 2], positions: &mut [[f32; 3]; PREVIEW_POINTS]) -> u32 {
    let mut count = 0;
    let mut segment = |a: Vec3, b: Vec3| {
        let a = vp * a.extend(1.);
        let b = vp * b.extend(1.);
        if a.w <= 0. || b.w <= 0. { return; }
        let extent = Vec2::from_array(extent);
        let delta = ((b.truncate()/b.w - a.truncate()/a.w).truncate() * extent).normalize_or_zero();
        let normal = delta.perp() * (preview.width / extent);
        let project = |p: Vec4, sign: f32| {
            let offset = (normal * (sign * p.w)).extend(0.).extend(0.);
            let world = inverse * (p + offset);
            (world.truncate() / world.w).to_array()
        };
        let [a0, a1, b0, b1] = [project(a,-1.),project(a,1.),project(b,-1.),project(b,1.)];
        positions[count..count+6].copy_from_slice(&[a0,b0,b1,a0,b1,a1]);
        count += 6;
    };
    if preview.width <= 0. { return 0; }
    for points in preview.points[..=preview.end].windows(2) { segment(points[0], points[1]); }
    let center = preview.points[preview.end];
    if preview.radius > 0. && preview.hit != TeleportHit::Miss {
        for scale in [1., 0.65] {
            let point = |i| {
                let angle = i as f32 * (std::f32::consts::TAU / 64.);
                center + Vec3::new(angle.cos(), angle.sin(), 0.) * (preview.radius * scale)
            };
            for i in 0..64 { segment(point(i), point(i+1)); }
        }
    }
    count as u32
}

pub(super) struct Renderer {
    viewport: [View; 2],
    layout: w::BindGroupLayout,
    display: Option<Arc<Display>>,
    annotations: Option<Annotations>,
    outlines: Option<Outlines>,
    mask: w::RenderPipeline,
    flat: w::RenderPipeline,
    smooth: w::RenderPipeline,
    controllers: w::RenderPipeline,
    axes: w::RenderPipeline,
    controller_models: [Controller; 2],
    realtime: super::realtime::Realtime,
    ray: w::RenderPipeline,
    teleport: w::RenderPipeline,
    floor: w::Buffer,
    sphere: (w::Buffer, u32),
    line: w::Buffer,
    axis_lines: w::Buffer,
    controller_instances: w::Buffer,
    format: w::TextureFormat,
    meshes: FxHashMap<MeshKey, Mesh>,
    instances: Option<w::Buffer>,
    draws: Vec<Draw>,
    scene_key: Option<(H, H, H, u32, i64, [f32; 3])>,
}

impl Renderer {
    pub fn new(device: &w::Device, format: w::TextureFormat) -> Self {
        let shader = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("Realtime XR viewport"), source: w::ShaderSource::Wgsl(crate::VIEWPORT_SHADER_WGSL.into()),
        });
        let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("XR eye uniforms"), entries: &[w::BindGroupLayoutEntry {
                binding: 0, visibility: w::ShaderStages::VERTEX_FRAGMENT,
                ty: w::BindingType::Buffer { ty: w::BufferBindingType::Uniform, has_dynamic_offset: false, min_binding_size: None }, count: None,
            }],
        });
        let pipe_layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("XR viewport layout"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
        });
        let viewport = std::array::from_fn(|_| {
            let uniform = device.create_buffer(&w::BufferDescriptor { label: Some("XR eye uniform"),
                size: std::mem::size_of::<Uniform>() as u64, usage: Usage::COPY_DST | Usage::UNIFORM, mapped_at_creation: false });
            let bindings = device.create_bind_group(&w::BindGroupDescriptor { label: Some("XR eye uniform"), layout: &layout,
                entries: &[w::BindGroupEntry { binding: 0, resource: uniform.as_entire_binding() }] });
            let teleport = device.create_buffer(&w::BufferDescriptor { label: Some("XR teleport overlay"),
                size: (PREVIEW_POINTS * 12) as u64, usage: Usage::VERTEX | Usage::COPY_DST, mapped_at_creation: false });
            View { uniform, bindings, teleport }
        });
        const POINT: [w::VertexAttribute; 1] = w::vertex_attr_array![0 => Float32x3];
        const NORMAL: [w::VertexAttribute; 1] = w::vertex_attr_array![1 => Float32x3];
        const INSTANCE: [w::VertexAttribute; 6] = w::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Uint32x4];
        let point = w::VertexBufferLayout { array_stride: 12, step_mode: w::VertexStepMode::Vertex, attributes: &POINT };
        let normal = w::VertexBufferLayout { array_stride: 12, step_mode: w::VertexStepMode::Vertex, attributes: &NORMAL };
        let instance = w::VertexBufferLayout { array_stride: std::mem::size_of::<Instance>() as u64, step_mode: w::VertexStepMode::Instance, attributes: &INSTANCE };
        let flat_layout = [Some(point.clone()), Some(instance.clone())];
        let smooth_layout = [Some(point), Some(normal), Some(instance)];
        let pipeline = |smooth, fragment, topology, depth, blend| device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: Some(fragment), layout: Some(&pipe_layout),
            vertex: w::VertexState { module: &shader, entry_point: Some(if smooth { "mesh_vertex" } else { "xr_mesh_vertex" }),
                buffers: if smooth { &smooth_layout } else { &flat_layout }, compilation_options: Default::default() },
            fragment: Some(w::FragmentState { module: &shader, entry_point: Some(fragment), compilation_options: Default::default(),
                targets: &[Some(w::ColorTargetState { format, blend, write_mask: w::ColorWrites::ALL })] }),
            primitive: w::PrimitiveState { topology, ..Default::default() },
            depth_stencil: Some(w::DepthStencilState { format: w::TextureFormat::Depth32Float, depth_write_enabled: Some(blend.is_none()),
                depth_compare: Some(depth), stencil: Default::default(), bias: Default::default() }),
            multisample: Default::default(), multiview_mask: None, cache: None,
        });
        let mask = device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label:Some("XR selection mask"),layout:Some(&pipe_layout),
            vertex:w::VertexState {module:&shader,entry_point:Some("xr_mesh_vertex"),buffers:&flat_layout,compilation_options:Default::default()},
            fragment:Some(w::FragmentState {module:&shader,entry_point:Some("xr_mask_fragment"),compilation_options:Default::default(),
                targets:&[Some(w::ColorTargetState {format:w::TextureFormat::R32Uint,blend:None,write_mask:w::ColorWrites::ALL})]}),
            primitive:Default::default(),depth_stencil:Some(w::DepthStencilState {format:w::TextureFormat::Depth32Float,
                depth_write_enabled:Some(false),depth_compare:Some(w::CompareFunction::LessEqual),stencil:Default::default(),bias:Default::default()}),
            multisample:Default::default(),multiview_mask:None,cache:None,
        });
        let solid = |smooth| pipeline(smooth, "xr_mesh_fragment", w::PrimitiveTopology::TriangleList, w::CompareFunction::LessEqual, None);
        let overlay = |topology, depth| pipeline(false, "xr_controller_fragment", topology, depth, Some(w::BlendState::ALPHA_BLENDING));
        let vertices = sphere();
        let line = buffer(device, bytemuck::cast_slice(&[Vec3::ZERO, Vec3::NEG_Z].map(|p| p.to_array())), Usage::VERTEX);
        let axis_lines = buffer(device, bytemuck::cast_slice(
            &[Vec3::ZERO,Vec3::X,Vec3::ZERO,Vec3::Y,Vec3::ZERO,Vec3::Z].map(|p| p.to_array())), Usage::VERTEX);
        let controller_instances = device.create_buffer(&w::BufferDescriptor { label: Some("XR controller instances"),
            size: (std::mem::size_of::<Instance>() * 15) as u64, usage: Usage::VERTEX | Usage::COPY_DST, mapped_at_creation: false });
        let floor = buffer(device, bytemuck::cast_slice(&floor_lines()), Usage::VERTEX);
        Self { viewport, layout, display: None, annotations: None, outlines: None, mask, flat: solid(false), smooth: solid(true),
            controllers: overlay(w::PrimitiveTopology::TriangleList, w::CompareFunction::Always),
            axes: overlay(w::PrimitiveTopology::LineList, w::CompareFunction::Always),
            controller_models: Default::default(),
            realtime: Default::default(),
            ray: overlay(w::PrimitiveTopology::LineList, w::CompareFunction::LessEqual),
            teleport: overlay(w::PrimitiveTopology::TriangleList, w::CompareFunction::LessEqual),
            floor, sphere: (buffer(device, bytemuck::cast_slice(&vertices), Usage::VERTEX), vertices.len() as u32),
            line, axis_lines, controller_instances, format, meshes: FxHashMap::default(), instances: None, draws: Vec::new(), scene_key: None }
    }

    pub fn set_display(&mut self, device: &w::Device, eyes: &[Eye;2], display: Arc<Display>) {
        if self.display.as_ref().is_some_and(|previous| Arc::ptr_eq(previous, &display)) { return; }
        if display.has_strokes() && self.annotations.is_none() {
            self.annotations = Some(Annotations::new(device, &self.layout, self.format));
        }
        if let Some(annotations) = &mut self.annotations { annotations.refresh(device, &display); }
        if !display.selected.is_empty() && self.outlines.is_none() {
            self.outlines = Some(Outlines::new(device, eyes, &self.layout, self.format));
        }
        if self.display.as_ref().is_none_or(|previous| previous.materials != display.materials || previous.active != display.active) {
            self.scene_key = None;
        }
        self.display = Some(display);
    }

    pub fn prepare(&mut self, device: &w::Device, scene: &Snapshot, settings: Settings) {
        self.realtime = Default::default();
        self.prepare_geometry(device, scene, settings);
    }

    fn prepare_geometry(&mut self, device: &w::Device, scene: &Snapshot, settings: Settings) {
        let root = scene.root_record();
        let key = (root.pages, root.geometry, root.materials, settings.hidden_types, settings.shade_color, settings.single_color);
        if self.scene_key == Some(key) { return; }
        self.scene_key = Some(key);
        self.draws.clear();
        for mesh in self.meshes.values_mut() { mesh.used = false; }
        let mut instances = Vec::new();
        let mut geometry = FxHashMap::default();
        let visible = crate::scene::entities(scene).filter(|e| e.visibility & 1 != 0 && e.geometry != [0; 16]);
        for (entity_index, entity) in visible.enumerate() {
            let Some(view) = geometry.entry(entity.geometry).or_insert_with(|| scene.mesh_view(entity.geometry)).as_ref() else { continue; };
            if view.indices.is_empty() || view.positions.is_empty() || settings.hidden_types & (1 << 1) != 0 { continue; }
            let record = &view.record;
            let key = (record.positions, record.indices, record.tri_material, record.normals);
            let mesh = self.meshes.entry(key).or_insert_with(|| Mesh::new(device, view));
            mesh.used = true;
            let slots = super::super::render::entity_slot_ids(scene, &entity, view.slots);
            let world = surfaces::world(&entity);
            let outline_id = (entity_index as u32 + 1) | if self.display.as_ref().and_then(|d|d.active) == Some(entity.id) { 1 << 31 } else { 0 };
            for (slot, indices) in &mesh.slots {
                let id = slots.get(*slot).copied().unwrap_or([0; 16]);
                let color = match settings.shade_color {
                    1 => {
                        let name = scene.bytes(entity.name).and_then(|bytes| bytes.get(8..))
                            .and_then(|bytes| std::str::from_utf8(bytes).ok()).unwrap_or("");
                        crate::eevee::workbench::random_color(name, None)
                    }
                    2 => settings.single_color,
                    _ => self.display.as_ref().and_then(|d| d.materials.get(&id)).copied().unwrap_or([0.8;3]),
                };
                let index = instances.len() as u32;
                let mut instance = Instance::new(world, [color[0], color[1], color[2], 1.]);
                instance.state[0] = outline_id;
                instances.push(instance);
                self.draws.push(Draw { key, object: entity.id, indices: indices.clone(), instance: index });
            }
        }
        self.meshes.retain(|_, mesh| mesh.used);
        self.instances = (!instances.is_empty()).then(|| buffer(device, bytemuck::cast_slice(&instances), Usage::VERTEX));
    }

    pub fn prepare_realtime(&mut self, document: Option<crate::dom::Document>, scene: &Snapshot, gpu: &Gpu, eyes: &[Eye;2],
        world: [Mat4;2], views: &[openxr::View;2], settings: Settings, stop: &std::sync::atomic::AtomicBool) -> anyhow::Result<()> {
        if settings.draw_flags & super::DRAW_SELECTION != 0 && self.display.as_ref().is_some_and(|d| !d.selected.is_empty()) {
            self.prepare_geometry(&gpu.device, scene, settings);
        } else if !self.meshes.is_empty() {
            self.scene_key = None;
            self.instances = None;
            self.draws.clear();
            self.meshes.clear();
        }
        self.realtime.prepare(document, gpu, eyes, self.format, world, views, settings, stop)
    }

    pub fn update_controllers(&mut self, session: &openxr::Session<openxr::Vulkan>, gpu: &Gpu,
        paths: [Option<openxr::Path>; 2], sample: Sample, settings: Settings) {
        let scale = sample.viewer_scale * settings.base_scale;
        let color = controller_color(settings.controller_style);
        for ((model, path), pose) in self.controller_models.iter_mut().zip(paths).zip(sample.grip) {
            if let (Some(path), Some(pose)) = (path, pose) { model.update(session, gpu, path, pose, scale, color); }
        }
    }

    pub fn frame(&self, gpu: &Gpu, eyes: &[Eye; 2], image: [usize; 2], world: [Mat4; 2],
        projection: [Mat4; 2], sample: Sample, settings: Settings, preview: Option<&TeleportPreview>) -> Result<(), w::PollError> {
        let mut encoder = gpu.device.create_command_encoder(&w::CommandEncoderDescriptor { label: Some("OpenXR stereo viewport") });
        let color = controller_color(settings.controller_style);
        let controller = if settings.draw_flags & (1 << 4) != 0 { sample.grip } else { [None; 2] };
        let draw_ray = settings.controller_style >= 2;
        let preview = preview.filter(|_| settings.draw_flags & super::DRAW_CUSTOM_OVERLAYS != 0);
        let mut instances = [Instance::zeroed(); 15];
        let floor = settings.draw_flags & super::DRAW_FLOOR != 0;
        let scale = sample.viewer_scale * settings.base_scale;
        for (i, pose) in controller.iter().enumerate() {
            if let Some(pose) = pose {
                instances[i] = Instance::new(pose.scaled(scale * 0.05), color);
                if let Some(aim) = sample.aim[i] {
                    if draw_ray {
                        instances[i + 2] = Instance::new(aim.scaled(settings.clip[1]), [0.33, 0.33, 1., 0.5]);
                    } else {
                        for (axis, rgb) in [[255, 51, 82], [139, 220, 0], [40, 144, 255]].into_iter().enumerate() {
                            let [r,g,b] = rgb.map(|c| f32::from(c as u8) / 255.);
                            instances[6 + 3*i + axis] = Instance::new(aim.scaled(scale * 0.01), [r,g,b,1.]);
                        }
                    }
                }
            }
        }
        if let Some(preview) = preview {
            instances[4] = Instance::new(Mat4::IDENTITY, preview.color);
            instances[5] = Instance::new(Mat4::from_scale_rotation_translation(
                Vec3::splat(preview.radius * 0.4), glam::Quat::IDENTITY, preview.points[preview.end]), preview.color);
        }
        if floor {
            instances[12] = Instance::new(Mat4::IDENTITY, [0.48, 0.48, 0.48, 0.5]);
            instances[13] = Instance::new(Mat4::IDENTITY, [0.86, 0.25, 0.32, 0.8]);
            instances[14] = Instance::new(Mat4::IDENTITY, [0.4, 0.75, 0.1, 0.8]);
        }
        if preview.is_some() || controller.iter().any(Option::is_some) || floor {
            gpu.queue.write_buffer(&self.controller_instances, 0, bytemuck::cast_slice(&instances));
        }
        let selected = self.display.as_ref().map(|d| &d.selected)
            .filter(|d| settings.draw_flags & super::DRAW_SELECTION != 0 && !d.is_empty());
        let outline = selected.zip(self.outlines.as_ref()).zip(self.instances.as_ref());
        for i in 0..2 {
            let eye = &eyes[i];
            let view = &self.viewport[i];
            let pose = Pose::from_matrix(world[i]);
            let axes = Mat4::from_quat(pose.rotation.conjugate());
            let vp = projection[i] * world[i].inverse();
            let inverse = vp.inverse();
            let mut preview_count = 0;
            if let Some(preview) = preview {
                let mut points = [[0.;3]; PREVIEW_POINTS];
                preview_count = preview_mesh(preview, vp, inverse,
                    [eye.rect.extent.width as f32, eye.rect.extent.height as f32], &mut points);
                if preview_count != 0 {
                    gpu.queue.write_buffer(&view.teleport, 0, bytemuck::cast_slice(&points[..preview_count as usize]));
                }
            }
            let light = match settings.shade_light { 0 => 4, 1 => 1, _ => 1 };
            let uniform = Uniform {
                projection: vp.to_cols_array_2d(), inverse: inverse.to_cols_array_2d(), preview: Mat4::IDENTITY.to_cols_array_2d(),
                eye: pose.position.extend(0.).to_array(), pixel_grid: [eye.rect.extent.width as f32,eye.rect.extent.height as f32,0.,0.],
                flags: [light, 0, u32::from(self.format.is_srgb()), 0],
                style: [1., 0., 0., 0.], axes: [axes.x_axis, axes.y_axis, axes.z_axis].map(|axis| axis.to_array()),
            };
            gpu.queue.write_buffer(&view.uniform, 0, bytemuck::bytes_of(&uniform));
            let passthrough = settings.draw_flags & super::DRAW_PASSTHROUGH != 0;
            let [r, g, b] = if passthrough { [0.;3] } else { settings.background.map(f64::from) };
            let background = w::Color { r, g, b, a: if passthrough { 0. } else { 1. } };
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("OpenXR eye"), color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: &eye.views[image[i]], depth_slice: None, resolve_target: None,
                    ops: w::Operations { load: w::LoadOp::Clear(background), store: w::StoreOp::Store },
                })], depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment {
                    view: &eye.depth, depth_ops: Some(w::Operations { load: w::LoadOp::Clear(1.),
                        store: if outline.is_some() { w::StoreOp::Store } else { w::StoreOp::Discard } }), stencil_ops: None,
                }), timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
            });
            self.realtime.draw(&mut pass, i);
            pass.set_bind_group(0, &view.bindings, &[]);
            if let Some(instances) = self.instances.as_ref().filter(|_| !settings.realtime) {
                let mut mode = None;
                for draw in &self.draws {
                    let mesh = &self.meshes[&draw.key];
                    let smooth = mesh.normals.is_some();
                    if mode != Some(smooth) {
                        pass.set_pipeline(if smooth { &self.smooth } else { &self.flat });
                        pass.set_vertex_buffer(if smooth { 2 } else { 1 }, instances.slice(..));
                        mode = Some(smooth);
                    }
                    pass.set_vertex_buffer(0, mesh.points.slice(..));
                    if let Some(normals) = &mesh.normals { pass.set_vertex_buffer(1, normals.slice(..)); }
                    pass.set_index_buffer(mesh.indices.slice(..), w::IndexFormat::Uint32);
                    pass.draw_indexed(draw.indices.clone(), 0, draw.instance..draw.instance + 1);
                }
            }
            if floor {
                pass.set_pipeline(&self.ray);
                pass.set_vertex_buffer(0, self.floor.slice(..));
                pass.set_vertex_buffer(1, self.controller_instances.slice(..));
                pass.draw(0..64, 12..13);
                pass.draw(64..66, 13..14);
                pass.draw(66..68, 14..15);
            }
            if settings.draw_flags & super::DRAW_ANNOTATION != 0 {
                if let Some(annotations) = &self.annotations { annotations.draw(&mut pass); }
            }
            if let Some(preview) = preview {
                pass.set_pipeline(&self.teleport);
                pass.set_vertex_buffer(1, self.controller_instances.slice(..));
                if preview_count != 0 {
                    pass.set_vertex_buffer(0, view.teleport.slice(..));
                    pass.draw(0..preview_count, 4..5);
                }
                if preview.hit == TeleportHit::Miss && preview.radius > 0. {
                    pass.set_vertex_buffer(0, self.sphere.0.slice(..));
                    pass.draw(0..self.sphere.1, 5..6);
                }
            }
            if controller.iter().any(Option::is_some) {
                pass.set_pipeline(&self.controllers);
                for (index, pose) in controller.iter().enumerate() {
                    if pose.is_some() && !self.controller_models[index].draw(&mut pass) {
                        pass.set_vertex_buffer(0, self.sphere.0.slice(..));
                        pass.set_vertex_buffer(1, self.controller_instances.slice(..));
                        pass.draw(0..self.sphere.1, index as u32..index as u32 + 1);
                    }
                }
                pass.set_pipeline(if draw_ray { &self.ray } else { &self.axes });
                pass.set_vertex_buffer(0, if draw_ray { &self.line } else { &self.axis_lines }.slice(..));
                pass.set_vertex_buffer(1, self.controller_instances.slice(..));
                for (index, pose) in controller.iter().enumerate() {
                    if pose.is_none() || sample.aim[index].is_none() { continue; }
                    if draw_ray {
                        pass.draw(0..2, index as u32 + 2..index as u32 + 3);
                    } else {
                        for axis in 0..3 {
                            let instance = 6 + 3 * index as u32 + axis;
                            pass.draw(2 * axis..2 * axis + 2, instance..instance + 1);
                        }
                    }
                }
            }
            drop(pass);
            if let Some(((selected, outlines), instances)) = outline {
                let (ids, bindings) = &outlines.textures[i];
                let mut mask = encoder.begin_render_pass(&w::RenderPassDescriptor {
                    label:Some("XR selection ID"),color_attachments:&[Some(w::RenderPassColorAttachment {
                        view:ids,depth_slice:None,resolve_target:None,ops:w::Operations {load:w::LoadOp::Clear(w::Color::TRANSPARENT),store:w::StoreOp::Store},
                    })],depth_stencil_attachment:Some(w::RenderPassDepthStencilAttachment {view:&eye.depth,
                        depth_ops:Some(w::Operations {load:w::LoadOp::Load,store:w::StoreOp::Discard}),stencil_ops:None}),
                    timestamp_writes:None,occlusion_query_set:None,multiview_mask:None,
                });
                mask.set_pipeline(&self.mask);
                mask.set_bind_group(0,&view.bindings,&[]);
                mask.set_vertex_buffer(1,instances.slice(..));
                for draw in self.draws.iter().filter(|d| selected.contains(&d.object)) {
                    let mesh=&self.meshes[&draw.key];
                    mask.set_vertex_buffer(0,mesh.points.slice(..));
                    mask.set_index_buffer(mesh.indices.slice(..),w::IndexFormat::Uint32);
                    mask.draw_indexed(draw.indices.clone(),0,draw.instance..draw.instance+1);
                }
                drop(mask);
                let mut composite = encoder.begin_render_pass(&w::RenderPassDescriptor {
                    label:Some("XR selection outline"),color_attachments:&[Some(w::RenderPassColorAttachment {
                        view:&eye.views[image[i]],depth_slice:None,resolve_target:None,
                        ops:w::Operations {load:w::LoadOp::Load,store:w::StoreOp::Store},
                    })],depth_stencil_attachment:None,timestamp_writes:None,occlusion_query_set:None,multiview_mask:None,
                });
                composite.set_pipeline(&outlines.composite);
                composite.set_bind_group(0,&view.bindings,&[]);
                composite.set_bind_group(1,bindings,&[]);
                composite.draw(0..3,0..1);
            }
        }
        let submission = gpu.queue.submit([encoder.finish()]);
        gpu.device.poll(w::PollType::Wait { submission_index: Some(submission), timeout: None })?;
        Ok(())
    }
}

fn floor_lines() -> [[f32; 3]; 68] {
    let mut lines = [[0.; 3]; 68];
    for (n, coordinate) in (-8..=8).filter(|&i| i != 0).enumerate() {
        let x = coordinate as f32;
        lines[4*n..4*n+4].copy_from_slice(&[[-8.,x,0.],[8.,x,0.],[x,-8.,0.],[x,8.,0.]]);
    }
    lines[64..].copy_from_slice(&[[-8.,0.,0.],[8.,0.,0.],[0.,-8.,0.],[0.,8.,0.]]);
    lines
}

fn controller_color(style: i64) -> [f32; 4] {
    if style & 1 == 0 { [0., 0., 0., 0.4] } else { [0.422, 0.438, 0.446, 0.4] }
}

fn sphere() -> Vec<[f32; 3]> {
    let mut vertices = Vec::new();
    let segment = |u: i32, v: i32| {
        let a = std::f32::consts::TAU * u as f32 / 12.;
        let b = std::f32::consts::PI * v as f32 / 8.;
        [(a.cos() * b.sin()), (a.sin() * b.sin()), b.cos()]
    };
    for v in 0..8 {
        for u in 0..12 {
            let a = segment(u, v);
            let b = segment(u + 1, v);
            let c = segment(u, v + 1);
            let d = segment(u + 1, v + 1);
            if v != 0 { vertices.extend([a, b, c]); }
            if v != 7 { vertices.extend([c, b, d]); }
        }
    }
    vertices
}
