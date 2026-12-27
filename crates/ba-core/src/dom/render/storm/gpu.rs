use super::{Result, ShimError, geometry::{Geometry, Vertex}, light::{Dome, Light}, material::Library, volume::Fields};
use crate::preview_raster::{Camera, Projection};
use anyhow::Context;
use ba_fluid_gpu::gpu_context::GpuContext;
use glam::{Mat4, Vec3, Vec4};
use std::{cell::{OnceCell, RefCell}, sync::Arc};
use wgpu::{self as w, BufferUsages as Usage, TextureFormat, TextureUsages, util::DeviceExt};

mod dome;
mod texture;

const COLOR: TextureFormat = TextureFormat::Rgba32Float;
const DEPTH: TextureFormat = TextureFormat::Depth32Float;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
struct Frame {
    projection: [[f32; 4]; 4],
    inverse: [[f32; 4]; 4],
    eye: [f32; 4],
    view: [f32; 4],
    irradiance: [f32; 4],
    dome: [f32; 4],
    options: [u32; 4],
    clipping: [[f32; 4]; 6],
}

struct Pipeline {
    gpu: Arc<GpuContext>,
    layout: w::BindGroupLayout,
    shaders: [OnceCell<w::ShaderModule>; 2],
    raster: OnceCell<Raster>,
    sampled: RefCell<Option<SampledRaster>>,
    volume: OnceCell<VolumePass>,
    depth_copy: OnceCell<w::ComputePipeline>,
    environment: dome::Environment,
}

struct Raster {
    layout: w::PipelineLayout,
    indexed: bool,
    surface: [OnceCell<w::RenderPipeline>; 2],
    curves: [OnceCell<w::RenderPipeline>; 2],
    sky: OnceCell<w::RenderPipeline>,
}

struct SampledRaster {
    count: std::num::NonZeroU32,
    images: texture::ImageLayout,
    raster: Raster,
}

struct VolumePass {
    layout: w::BindGroupLayout,
    pipeline: w::ComputePipeline,
}

impl VolumePass {
    fn new(gpu: &GpuContext, frame: &w::BindGroupLayout) -> Self {
        let device = &gpu.device;
        let types = [
            w::BindingType::Buffer { ty: w::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
            w::BindingType::Buffer { ty: w::BufferBindingType::Storage { read_only: true }, has_dynamic_offset: false, min_binding_size: None },
            w::BindingType::Texture { sample_type: w::TextureSampleType::Float { filterable: false }, view_dimension: w::TextureViewDimension::D2, multisampled: false },
            w::BindingType::Texture { sample_type: w::TextureSampleType::Depth, view_dimension: w::TextureViewDimension::D2, multisampled: false },
            w::BindingType::StorageTexture { access: w::StorageTextureAccess::WriteOnly, format: COLOR, view_dimension: w::TextureViewDimension::D2 },
            w::BindingType::StorageTexture { access: w::StorageTextureAccess::WriteOnly, format: TextureFormat::R32Float, view_dimension: w::TextureViewDimension::D2 },
        ];
        let entries = std::array::from_fn::<_, 6, _>(|i| w::BindGroupLayoutEntry {
            binding: i as u32, visibility: w::ShaderStages::COMPUTE, ty: types[i], count: None,
        });
        let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label: Some("Storm volume fields"), entries: &entries });
        let pipeline_layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("Storm volume pipeline"), bind_group_layouts: &[Some(frame), Some(&layout)], immediate_size: 0,
        });
        let shader = device.create_shader_module(w::ShaderModuleDescriptor {
            label: Some("Storm volume shader"),
            source: w::ShaderSource::Wgsl(concat!(include_str!("frame.wgsl"), "\n", include_str!("volume.wgsl")).into()),
        });
        const CACHE: &str = "storm-volume";
        let cache = gpu.pipeline_cache(CACHE);
        let pipeline = device.create_compute_pipeline(&w::ComputePipelineDescriptor {
            label: Some("Storm volumes"), module: &shader, layout: Some(&pipeline_layout), entry_point: Some("raymarch"),
            compilation_options: Default::default(), cache: cache.as_ref(),
        });
        gpu.save_pipeline_cache(CACHE);
        Self { layout, pipeline }
    }
}

thread_local! { static PIPELINE: RefCell<Option<Arc<Pipeline>>> = const { RefCell::new(None) }; }
pub(super) fn release() { let _ = PIPELINE.try_with(|slot| slot.borrow_mut().take()); }

impl Pipeline {
    fn acquire() -> Result<Arc<Self>> {
        PIPELINE.with(|slot| {
            if let Some(value) = slot.borrow().as_ref() { return Ok(value.clone()); }
            let gpu = GpuContext::acquire().map_err(anyhow::Error::from)?;
            let device = &gpu.device;
            if gpu.adapter_info.device_type == w::DeviceType::Cpu {
                return Err(ShimError::value("Storm requires a hardware wgpu adapter"));
            }
            let error = device.push_error_scope(w::ErrorFilter::Validation);
            let entries = [w::BufferBindingType::Uniform, w::BufferBindingType::Storage { read_only: true },
                w::BufferBindingType::Storage { read_only: true }, w::BufferBindingType::Storage { read_only: true },
                w::BufferBindingType::Storage { read_only: true }];
            let mut layout_entries = Vec::with_capacity(9);
            layout_entries.extend(entries.into_iter().enumerate().map(|(i,ty)| w::BindGroupLayoutEntry {
                binding: i as u32,
                visibility: match i {
                    0 => w::ShaderStages::VERTEX_FRAGMENT | w::ShaderStages::COMPUTE,
                    1 => w::ShaderStages::FRAGMENT | w::ShaderStages::COMPUTE,
                    _ => w::ShaderStages::FRAGMENT,
                },
                ty: w::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None }, count: None,
            }));
            for binding in [5,6] {
                layout_entries.push(w::BindGroupLayoutEntry { binding, visibility:w::ShaderStages::FRAGMENT,
                    ty:w::BindingType::Texture { sample_type:w::TextureSampleType::Float { filterable:true },
                        view_dimension:w::TextureViewDimension::Cube, multisampled:false }, count:None });
            }
            layout_entries.push(w::BindGroupLayoutEntry { binding:7,visibility:w::ShaderStages::FRAGMENT,
                ty:w::BindingType::Sampler(w::SamplerBindingType::Filtering),count:None });
            layout_entries.push(w::BindGroupLayoutEntry { binding:8,visibility:w::ShaderStages::FRAGMENT,
                ty:w::BindingType::Buffer { ty:w::BufferBindingType::Storage { read_only:true },
                    has_dynamic_offset:false,min_binding_size:None },count:None });
            let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label: Some("Storm film inputs"), entries: &layout_entries });
            let environment = dome::Environment::new(device);
            if let Some(error) = pollster::block_on(error.pop()) { return Err(ShimError::value(format!("Storm GPU: {error}"))); }
            let result = Arc::new(Self { gpu, layout, shaders: Default::default(), raster: OnceCell::new(), sampled: RefCell::new(None),
                volume: OnceCell::new(), depth_copy: OnceCell::new(), environment });
            *slot.borrow_mut() = Some(result.clone());
            Ok(result)
        })
    }

    fn shader(&self, indexed: bool) -> &w::ShaderModule {
        self.shaders[usize::from(indexed)].get_or_init(|| super::trace::phase("raster_shader", || {
            macro_rules! source {
                ($sampler:literal, $($extension:literal,)?) => {
                    concat!($($extension,)? "diagnostic(off, derivative_uniformity);\n",
                        include_str!("frame.wgsl"), "\n", include_str!("storm.wgsl"), "\n",
                        include_str!($sampler), "\n", include_str!("program.wgsl"))
                };
            }
            let source = if indexed { source!("sample_texture.wgsl", "enable wgpu_binding_array;\n",) }
                else { source!("sample_manual.wgsl",) };
            self.gpu.create_shader("Storm rasterizer", source)
        }))
    }
}

impl Raster {
    fn new(device: &w::Device, base: &w::BindGroupLayout, images: Option<&w::BindGroupLayout>) -> Self {
        let layouts = [Some(base), images];
        let pipeline_layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("Storm pipeline"), bind_group_layouts: &layouts[..1 + usize::from(images.is_some())], immediate_size: 0,
        });
        Self {
            layout: pipeline_layout, indexed: images.is_some(),
            surface: Default::default(), curves: Default::default(), sky: OnceCell::new(),
        }
    }

    fn draw(&self, state: &Pipeline, sky: bool, lines: bool, simple_inputs: bool) -> &w::RenderPipeline {
        let variant = usize::from(simple_inputs);
        let (pipeline, topology, label, phase) = if sky {
            (&self.sky, w::PrimitiveTopology::TriangleList, "Storm dome", "sky_pipeline")
        } else if lines {
            (&self.curves[variant], w::PrimitiveTopology::LineList, "Storm curves", "curves_pipeline")
        } else {
            (&self.surface[variant], w::PrimitiveTopology::TriangleList, "Storm surface", "surface_pipeline")
        };
        pipeline.get_or_init(|| {
            let module = state.shader(self.indexed);
            super::trace::phase(phase, || self.create(&state.gpu, module, sky, simple_inputs, topology, label))
        })
    }

    fn create(&self, gpu: &GpuContext, module: &w::ShaderModule, sky: bool, simple_inputs: bool,
        topology: w::PrimitiveTopology, label: &str) -> w::RenderPipeline {
        const CACHE: &str = "storm-raster";
        let cache = gpu.pipeline_cache(CACHE);
        let constants = [("STORM_SURFACE_INPUTS", 0.)];
        let attributes = w::vertex_attr_array![0 => Float32x3, 1 => Uint32, 2 => Float32x3, 3 => Float32x2];
        let vertex_layout = [Some(w::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64, step_mode: w::VertexStepMode::Vertex, attributes: &attributes,
        })];
        let pipeline = gpu.device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label: Some(label), layout: Some(&self.layout),
            vertex: w::VertexState {
                module, entry_point: Some(if sky { "sky_vertex" } else { "vertex" }), compilation_options: Default::default(),
                buffers: if sky { &[] } else { &vertex_layout },
            },
            primitive: w::PrimitiveState { topology, ..Default::default() },
            depth_stencil: Some(w::DepthStencilState { format: DEPTH,
                depth_write_enabled: Some(!sky), depth_compare: Some(if sky { w::CompareFunction::LessEqual } else { w::CompareFunction::Less }),
                stencil: Default::default(), bias: Default::default() }),
            multisample: Default::default(), multiview_mask: None, cache: cache.as_ref(),
            fragment: Some(w::FragmentState {
                module, entry_point: Some(if sky { "sky_color" } else { "shade" }),
                compilation_options: w::PipelineCompilationOptions {
                    constants: if simple_inputs && !sky { &constants } else { &[] },
                    ..Default::default()
                },
                targets: &[Some(w::ColorTargetState { format: COLOR, blend: None, write_mask: w::ColorWrites::ALL })],
            }),
        });
        gpu.save_pipeline_cache(CACHE);
        pipeline
    }
}

fn tiny(matrix: Mat4, [min, max]: [Vec3; 2], width: u32) -> bool {
    let p = |v: Vec3| {
        let clip = matrix * v.extend(1.);
        clip.truncate().truncate() / clip.w.max(1e-6)
    };
    let threshold = 2. / width as f32;
    p(min).distance(p(max)) <= threshold
        && p(Vec3::new(min.x, max.y, min.z)).distance(p(Vec3::new(max.x, min.y, max.z))) <= threshold
}

pub(super) fn render(size: [u32; 2], camera: Camera, clipping: Option<[Vec4; 6]>, tiny_cull: bool,
    dome: Dome, lights: &[Light], materials: &Library<'_>, geometry: &Geometry, volumes: &Fields, cancelled: &mut impl FnMut() -> bool,
) -> Result<(Vec<[f32; 4]>, Vec<f32>)> {
    let [width, height] = size;
    let pipe = super::trace::phase("pipeline", Pipeline::acquire)?;
    let device = &pipe.gpu.device;
    let error = device.push_error_scope(w::ErrorFilter::Validation);
    let count = texture::binding_count(device, materials);
    let mut sampled = pipe.sampled.borrow_mut();
    let raster = if let Some(count) = count {
        if sampled.as_ref().is_none_or(|p| p.count < count) {
            *sampled = Some(super::trace::phase("anisotropic_pipeline", || {
                let images = texture::ImageLayout::new(device, count);
                let raster = Raster::new(device, &pipe.layout, Some(&images.layout));
                SampledRaster { count, images, raster }
            }));
        }
        &sampled.as_ref().unwrap().raster
    } else {
        pipe.raster.get_or_init(|| Raster::new(device, &pipe.layout, None))
    };
    // Uniform-only materials do not need the texture sampler or bytecode interpreter.
    let simple = count.is_none() && materials.program.len() == 1 && !materials.images.iter().any(|im| im.is_material());
    let upload_timer = super::trace::Timer::start();
    let image_group = count.map(|_| {
        let sampled = sampled.as_ref().unwrap();
        sampled.images.bind(device, &pipe.gpu.queue, materials, sampled.count)
    });
    let matrix = super::view_projection(camera, size);
    let perspective = matches!(camera.projection, Projection::Perspective { .. });
    let uniform = Frame {
        projection: matrix.to_cols_array_2d(), inverse: matrix.inverse().to_cols_array_2d(),
        eye: camera.eye.extend(0.).to_array(), view: (camera.eye - camera.target).normalize_or_zero().extend(if perspective { 1. } else { 0. }).to_array(),
        irradiance: dome.illumination.extend(0.).to_array(), dome: dome.color.extend(dome.rotation).to_array(),
        options: [lights.len() as u32, dome.texture, u32::from(clipping.is_some()), 0],
        clipping: clipping.unwrap_or([Vec4::ZERO; 6]).map(|v| v.to_array()),
    };
    let upload = |contents, usage| device.create_buffer_init(&w::util::BufferInitDescriptor { label: Some("Storm upload"), contents, usage });
    let zero: Light = bytemuck::Zeroable::zeroed();
    let lights = if lights.is_empty() { std::slice::from_ref(&zero) } else { lights };
    // Indexed material images are uploaded as textures; the sky still uses its buffer image.
    let texels = if image_group.is_some() {
        let image = materials.images[dome.texture as usize];
        &materials.texels[..image.offset as usize + image.width as usize * image.height as usize]
    } else { &materials.texels };
    let buffers = [upload(bytemuck::bytes_of(&uniform), Usage::UNIFORM),
        upload(bytemuck::cast_slice(lights), Usage::STORAGE), upload(bytemuck::cast_slice(&materials.surfaces), Usage::STORAGE),
        upload(bytemuck::cast_slice(&materials.images), Usage::STORAGE), upload(bytemuck::cast_slice(texels), Usage::STORAGE),
        upload(bytemuck::cast_slice(&materials.program),Usage::STORAGE)];
    let mut encoder = device.create_command_encoder(&w::CommandEncoderDescriptor { label: Some("Storm film") });
    let (maps, dome_key) = pipe.environment.prepare(device,&pipe.gpu.queue,&mut encoder,materials,dome.texture);
    let entries = std::array::from_fn::<_, 9, _>(|i| w::BindGroupEntry {
        binding: i as u32, resource: match i {
            5 => w::BindingResource::TextureView(&maps.irradiance),
            6 => w::BindingResource::TextureView(&maps.prefilter),
            7 => w::BindingResource::Sampler(&pipe.environment.sampler),
            8 => buffers[5].as_entire_binding(),
            _ => buffers[i].as_entire_binding(),
        },
    });
    let group = device.create_bind_group(&w::BindGroupDescriptor { label: Some("Storm film"), layout: &pipe.layout, entries: &entries });
    let extent = w::Extent3d { width, height, depth_or_array_layers: 1 };
    let texture = |format, usage| device.create_texture(&w::TextureDescriptor {
        label: Some("Storm AOV"), size: extent, mip_level_count: 1, sample_count: 1,
        dimension: w::TextureDimension::D2, format, usage, view_formats: &[],
    });
    let has_volumes = !volumes.volumes.is_empty();
    let attachments = TextureUsages::RENDER_ATTACHMENT
        | if has_volumes { TextureUsages::TEXTURE_BINDING } else { TextureUsages::COPY_SRC };
    let color = texture(COLOR, attachments);
    let direct_depth = !has_volumes &&
        pipe.gpu.downlevel_flags.contains(w::DownlevelFlags::DEPTH_TEXTURE_AND_BUFFER_COPIES);
    let depth = texture(DEPTH, TextureUsages::RENDER_ATTACHMENT |
        if direct_depth { TextureUsages::COPY_SRC } else { TextureUsages::TEXTURE_BINDING });
    let color_view = color.create_view(&Default::default());
    let depth_view = depth.create_view(&Default::default());
    let buffers = (!geometry.indices.is_empty()).then(|| (
        upload(bytemuck::cast_slice(&geometry.vertices), Usage::VERTEX), upload(bytemuck::cast_slice(&geometry.indices), Usage::INDEX),
    ));
    upload_timer.end("upload_and_targets");
    let command_timer = super::trace::Timer::start();
    {
        let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
            label: Some("Storm raster"), color_attachments: &[Some(w::RenderPassColorAttachment {
                view: &color_view, depth_slice: None, resolve_target: None,
                ops: w::Operations { load: w::LoadOp::Clear(w::Color::TRANSPARENT), store: w::StoreOp::Store },
            })], depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment {
                view: &depth_view, depth_ops: Some(w::Operations { load: w::LoadOp::Clear(1.), store: w::StoreOp::Store }), stencil_ops: None,
            }), timestamp_writes: None, occlusion_query_set: None, multiview_mask: None,
        });
        pass.set_bind_group(0, &group, &[]);
        if let Some(images) = &image_group { pass.set_bind_group(1, images, &[]); }
        if dome.show && dome.texture != 0 {
            pass.set_pipeline(raster.draw(&pipe, true, false, false));
            pass.draw(0..3, 0..1);
        }
        if let Some((vertices, indices)) = &buffers {
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.set_index_buffer(indices.slice(..), w::IndexFormat::Uint32);
            let mut previous = None;
            for prim in &geometry.primitives {
                if tiny_cull && tiny(matrix,prim.bounds,width) { continue; }
                if previous != Some(prim.lines) {
                    pass.set_pipeline(raster.draw(&pipe, false, prim.lines, simple));
                    previous = Some(prim.lines);
                }
                pass.draw_indexed(prim.indices.clone(),0,0..1);
            }
        }
    }
    let integrated = if has_volumes {
        let volume = pipe.volume.get_or_init(|| VolumePass::new(&pipe.gpu, &pipe.layout));
        let usage = TextureUsages::STORAGE_BINDING | TextureUsages::COPY_SRC;
        let output_color = texture(COLOR, usage);
        let output_depth = texture(TextureFormat::R32Float, usage);
        let destination_color = output_color.create_view(&Default::default());
        let destination_depth = output_depth.create_view(&Default::default());
        let field_info = upload(bytemuck::cast_slice(&volumes.volumes), Usage::STORAGE);
        let field_data = upload(bytemuck::cast_slice(&volumes.voxels), Usage::STORAGE);
        let resources = [
            field_info.as_entire_binding(), field_data.as_entire_binding(),
            w::BindingResource::TextureView(&color_view), w::BindingResource::TextureView(&depth_view),
            w::BindingResource::TextureView(&destination_color), w::BindingResource::TextureView(&destination_depth),
        ];
        let entries = std::array::from_fn::<_, 6, _>(|i| w::BindGroupEntry { binding: i as u32, resource: resources[i].clone() });
        let fields = device.create_bind_group(&w::BindGroupDescriptor { label: Some("Storm volume fields"), layout: &volume.layout, entries: &entries });
        {
            let mut pass = encoder.begin_compute_pass(&w::ComputePassDescriptor { label: Some("Storm volume raymarch"), timestamp_writes: None });
            pass.set_pipeline(&volume.pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.set_bind_group(1, &fields, &[]);
            pass.dispatch_workgroups(width.div_ceil(8),height.div_ceil(8),1);
        }
        Some((output_color,output_depth))
    } else { None };
    // Some backends can sample the depth attachment but cannot copy it to a buffer.
    let depth_copy = (!has_volumes && !direct_depth).then(|| {
        let target = texture(TextureFormat::R32Float, TextureUsages::STORAGE_BINDING | TextureUsages::COPY_SRC);
        let view = target.create_view(&Default::default());
        let pipeline = pipe.depth_copy.get_or_init(|| super::trace::phase("depth_readback_pipeline", || {
            let module = pipe.gpu.create_shader("Storm depth readback", r#"
@group(0) @binding(0) var source: texture_depth_2d;
@group(0) @binding(1) var output_depth: texture_storage_2d<r32float, write>;

@compute @workgroup_size(8, 8) fn copy_depth(@builtin(global_invocation_id) pixel: vec3u) {
    if all(pixel.xy < textureDimensions(source)) {
        let point = vec2i(pixel.xy);
        textureStore(output_depth, point, vec4f(textureLoad(source, point, 0), 0., 0., 0.));
    }
}"#);
            device.create_compute_pipeline(&w::ComputePipelineDescriptor {
                label: Some("Storm depth readback"), layout: None, module: &module,
                entry_point: Some("copy_depth"), compilation_options: Default::default(), cache: None,
            })
        }));
        let group = device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("Storm depth readback"), layout: &pipeline.get_bind_group_layout(0),
            entries: &[
                w::BindGroupEntry { binding: 0, resource: w::BindingResource::TextureView(&depth_view) },
                w::BindGroupEntry { binding: 1, resource: w::BindingResource::TextureView(&view) },
            ],
        });
        let mut pass = encoder.begin_compute_pass(&w::ComputePassDescriptor {
            label: Some("Storm depth readback"), timestamp_writes: None,
        });
        pass.set_pipeline(pipeline);
        pass.set_bind_group(0, &group, &[]);
        pass.dispatch_workgroups(width.div_ceil(8), height.div_ceil(8), 1);
        target
    });
    let (render_color, render_depth) = integrated.as_ref()
        .map_or((&color, depth_copy.as_ref().unwrap_or(&depth)), |(a,b)| (a,b));
    let color_stride = width.checked_mul(16).ok_or_else(|| ShimError::range("Storm color row"))?.next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
    let depth_stride = width.checked_mul(4).ok_or_else(|| ShimError::range("Storm depth row"))?.next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
    let depth_offset = u64::from(color_stride) * u64::from(height);
    let staging = device.create_buffer(&w::BufferDescriptor {
        label: Some("Storm readback"), size: depth_offset + u64::from(depth_stride) * u64::from(height),
        usage: Usage::MAP_READ | Usage::COPY_DST, mapped_at_creation: false,
    });
    for (texture, offset, stride) in [(render_color, 0, color_stride), (render_depth, depth_offset, depth_stride)] {
        let mut src = texture.as_image_copy();
        if offset != 0 && direct_depth { src.aspect = w::TextureAspect::DepthOnly; }
        encoder.copy_texture_to_buffer(src, w::TexelCopyBufferInfo { buffer: &staging,
            layout: w::TexelCopyBufferLayout { offset, bytes_per_row: Some(stride), rows_per_image: Some(height) },
        }, extent);
    }
    let (send, receive) = std::sync::mpsc::sync_channel(1);
    encoder.map_buffer_on_submit(&staging, w::MapMode::Read, .., move |state| { let _ = send.send(state); });
    let commands = encoder.finish();
    if let Some(error) = pollster::block_on(error.pop()) { return Err(ShimError::value(format!("Storm film: {error}"))); }
    if cancelled() { return Err(ShimError::value("render cancelled")); }
    command_timer.end("commands");
    super::trace::phase("gpu_and_mapping", || {
        let until = pipe.gpu.queue.submit([commands]);
        device.poll(w::PollType::Wait { submission_index: Some(until), timeout: None }).context("waiting for Storm GPU")?;
        receive.try_recv().context("Storm readback notification")?.context("mapping Storm film")
    })?;
    let copy_timer = super::trace::Timer::start();
    if let Some(key) = dome_key { pipe.environment.remember(key,maps); }
    let rows = staging.slice(..).get_mapped_range().context("reading Storm film")?;
    let (rgba, z) = rows.split_at(depth_offset as usize);
    let pixels = width as usize * height as usize;
    let mut color = Vec::with_capacity(pixels);
    let mut depth = Vec::with_capacity(pixels);
    for row in rgba.chunks_exact(color_stride as usize) { color.extend_from_slice(bytemuck::cast_slice(&row[..width as usize * 16])); }
    for row in z.chunks_exact(depth_stride as usize) { depth.extend_from_slice(bytemuck::cast_slice(&row[..width as usize * 4])); }
    drop(rows);
    staging.unmap();
    copy_timer.end("readback_copy");
    Ok((color, depth))
}
