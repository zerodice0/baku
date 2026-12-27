use super::{Pose, Settings, vulkan::{Eye, Gpu}};
use crate::{dom::{Document, Kind, NativeEngine}, preview_raster::{Camera, Projection}};
use anyhow::{Context, Result, ensure};
use glam::{Mat4, Vec2, Vec3};
use std::sync::atomic::{AtomicBool, Ordering};
use wgpu as w;

#[derive(Default)]
pub(super) struct Realtime {
    document: Option<(NativeEngine, crate::dom::Handle)>,
    film: Option<Film>,
}

fn camera(world: Mat4, angles: openxr::Fovf, [width,height]: [u32; 2], clip: [f32; 2]) -> Camera {
    let pole = Pose::from_matrix(world);
    let [left, right, bottom, top] = [angles.angle_left, angles.angle_right, angles.angle_down, angles.angle_up].map(f32::tan);
    let size = Vec2::new(right-left,top-bottom);
    let scale = world.x_axis.truncate().length();
    Camera { eye: pole.position, target: pole.position + pole.rotation*Vec3::NEG_Z, up: pole.rotation*Vec3::Y,
        projection: Projection::Perspective { vertical_fov: 2.*(size.y*0.5).atan() },
        shift: Vec2::new(right+left,top+bottom) / (2. * size),
        pixel_aspect: (height as f32 / width as f32) * (size.x/size.y),
        near: clip[0]*scale, far: clip[1]*scale }
}

impl Realtime {
    pub fn prepare(&mut self, doc: Option<Document>, gpu: &Gpu, eyes: &[Eye;2], format: w::TextureFormat,
        world: [Mat4;2], views: &[openxr::View;2], settings: Settings, stop: &AtomicBool) -> Result<()> {
        if !settings.realtime { *self=Self::default(); return Ok(()); }
        if let Some(doc) = doc {
            let engine = NativeEngine::from_document(doc);
            let manager = engine.items(Kind::WindowManager).into_iter().next().context("XR window manager disappeared")?;
            self.document = Some((engine, manager));
        }
        let (engine, manager) = self.document.as_ref().context("XR realtime scene unavailable")?;
        let film = self.film.get_or_insert_with(|| Film::new(&gpu.device, eyes, format));
        for (index, target) in film.eyes.iter().enumerate() {
            if stop.load(Ordering::Relaxed) { break; }
            let [width,height]=target.size;
            let camera = camera(world[index], views[index].fov, target.size, settings.clip);
            let transparent = settings.draw_flags & super::DRAW_PASSTHROUGH != 0;
            let frame = engine.render_xr_realtime_output(target.size, camera, *manager, transparent,
                || stop.load(Ordering::Relaxed))?;
            let pixels = width as usize * height as usize;
            ensure!(frame.linear.len() == pixels && frame.depth.len() == pixels, "Incomplete EEVEE eye frame");
            target.upload(&gpu.queue,&frame.linear,&frame.depth,[camera.near,camera.far]);
        }
        Ok(())
    }

    pub fn draw(&self, pass: &mut w::RenderPass<'_>, eye: usize) {
        let Some(film) = &self.film else { return; };
        pass.set_pipeline(&film.pipeline);
        pass.set_bind_group(0, &film.eyes[eye].bindings, &[]);
        pass.draw(0..3,0..1);
    }
}

struct Film {
    pipeline: w::RenderPipeline,
    eyes: [Target;2],
}

struct Target {
    size: [u32;2],
    color: w::Texture,
    depth: w::Texture,
    projection: w::Buffer,
    bindings: w::BindGroup,
    srgb: f32,
}

const SHADER: &str = r#"
struct Projection { near: f32, far: f32, srgb: f32, unused: f32 }
@group(0) @binding(0) var film: texture_2d<f32>;
@group(0) @binding(1) var depth: texture_2d<f32>;
@group(0) @binding(2) var<uniform> project: Projection;
@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4(vec2<f32>(f32(i >> 1u), f32(i & 1u)) * 4.0 - 1.0, 0.0, 1.0);
}
struct Output { @location(0) color: vec4<f32>, @builtin(frag_depth) z: f32 }
@fragment fn composite(@builtin(position) p: vec4<f32>) -> Output {
    let at = vec2<i32>(p.xy);
    let pixel = textureLoad(film, at, 0);
    let linear = max(pixel.rgb, vec3(0.0));
    let rgb = select(select(1.055 * pow(linear, vec3(1.0 / 2.4)) - 0.055, 12.92 * linear, linear <= vec3(0.0031308)),
        linear, project.srgb != 0.0);
    let distance = textureLoad(depth, at, 0).r;
    let z = project.far * (1.0 - project.near / max(distance, project.near)) / (project.far - project.near);
    return Output(vec4(rgb, pixel.a), select(1.0, clamp(z, 0.0, 1.0), pixel.a > 0.0));
}
"#;

impl Film {
    fn new(device: &w::Device, eyes: &[Eye;2], format: w::TextureFormat) -> Self {
        let shader = device.create_shader_module(w::ShaderModuleDescriptor { label: Some("XR EEVEE film"), source: w::ShaderSource::Wgsl(SHADER.into()) });
        let texture_binding = |binding| w::BindGroupLayoutEntry { binding, visibility:w::ShaderStages::FRAGMENT,
            ty:w::BindingType::Texture { sample_type:w::TextureSampleType::Float {filterable:false},
                view_dimension:w::TextureViewDimension::D2, multisampled:false }, count:None };
        let bindings = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label:Some("XR EEVEE film"), entries:&[
            texture_binding(0),texture_binding(1),
            w::BindGroupLayoutEntry {binding:2,visibility:w::ShaderStages::FRAGMENT,
                ty:w::BindingType::Buffer {ty:w::BufferBindingType::Uniform, has_dynamic_offset:false,min_binding_size:None},count:None },
        ]});
        let layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor { label:Some("XR EEVEE film"), bind_group_layouts:&[Some(&bindings)], immediate_size:0 });
        let pipeline = device.create_render_pipeline(&w::RenderPipelineDescriptor { label:Some("XR EEVEE film"), layout:Some(&layout),
            vertex:w::VertexState {module:&shader,entry_point:Some("fullscreen"),buffers:&[],compilation_options:Default::default()},
            fragment:Some(w::FragmentState {module:&shader,entry_point:Some("composite"),compilation_options:Default::default(),
                targets:&[Some(w::ColorTargetState {format,blend:Some(w::BlendState::PREMULTIPLIED_ALPHA_BLENDING),write_mask:w::ColorWrites::ALL})]}),
            primitive:Default::default(), depth_stencil:Some(w::DepthStencilState {format:w::TextureFormat::Depth32Float,
                depth_write_enabled:Some(true),depth_compare:Some(w::CompareFunction::Always),stencil:Default::default(),bias:Default::default()}),
            multisample:Default::default(),multiview_mask:None,cache:None });
        Self { pipeline, eyes: std::array::from_fn(|i| Target::new(device,[eyes[i].rect.extent.width as u32,eyes[i].rect.extent.height as u32],&bindings,format.is_srgb())) }
    }
}

impl Target {
    fn new(device: &w::Device, [width,height]: [u32;2], layout: &w::BindGroupLayout, srgb: bool) -> Self {
        use w::util::DeviceExt;
        let make = |format| device.create_texture(&w::TextureDescriptor { label: Some("XR EEVEE film input"),
            size:w::Extent3d {width,height,depth_or_array_layers:1}, mip_level_count:1,sample_count:1,dimension:w::TextureDimension::D2,
            format,usage:w::TextureUsages::COPY_DST | w::TextureUsages::TEXTURE_BINDING,view_formats:&[] });
        let color = make(w::TextureFormat::Rgba32Float);
        let depth = make(w::TextureFormat::R32Float);
        let srgb = f32::from(u8::from(srgb));
        let projection = device.create_buffer_init(&w::util::BufferInitDescriptor {label:Some("XR EEVEE film projection"),
            contents:bytemuck::cast_slice(&[0.,1.,srgb,0.]),usage:w::BufferUsages::UNIFORM|w::BufferUsages::COPY_DST });
        let bindings = device.create_bind_group(&w::BindGroupDescriptor {label:Some("XR EEVEE film"),layout,entries:&[
            w::BindGroupEntry { binding:0,resource:w::BindingResource::TextureView(&color.create_view(&Default::default())) },
            w::BindGroupEntry { binding:1,resource:w::BindingResource::TextureView(&depth.create_view(&Default::default())) },
            w::BindGroupEntry { binding:2,resource:projection.as_entire_binding() },
        ]});
        Self {size:[width,height],color,depth,projection,bindings,srgb}
    }

    fn upload(&self, queue: &w::Queue, color: &[[f32;4]], depth: &[f32], clip: [f32;2]) {
        let [width,height]=self.size;
        let size=w::Extent3d {width,height,depth_or_array_layers:1};
        for (target,data,stride) in [(&self.color,bytemuck::cast_slice(color),16),(&self.depth,bytemuck::cast_slice(depth),4)] {
            queue.write_texture(w::TexelCopyTextureInfo {texture:target,mip_level:0,origin:w::Origin3d::ZERO,aspect:w::TextureAspect::All},
                data,w::TexelCopyBufferLayout {offset:0,bytes_per_row:Some(width*stride),rows_per_image:Some(height)},size);
        }
        queue.write_buffer(&self.projection,0,bytemuck::cast_slice(&[clip[0],clip[1],self.srgb,0.]));
    }
}
