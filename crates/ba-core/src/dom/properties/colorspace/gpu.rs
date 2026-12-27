use ba_fluid_gpu::gpu_context::GpuContext;
use ba_imaging::ocio::{GpuColorLutData, Processor};
use std::{cell::OnceCell, sync::{Arc, mpsc}};
use wgpu as w;

thread_local! {
    static DEVICE: OnceCell<Option<Arc<GpuContext>>> = const { OnceCell::new() };
}

pub(super) fn evaluate(processor: &Processor, [width, height]: [u32; 2], pixels: &[[f32; 4]]) -> Option<Vec<[f32; 4]>> {
    DEVICE.with(|slot| {
        let gpu = slot.get_or_init(|| GpuContext::acquire().ok()).as_ref()?;
        dispatch(gpu, processor, width, height, pixels)
    })
}

fn dispatch(gpu: &GpuContext, processor: &Processor, width: u32, height: u32, pixels: &[[f32; 4]]) -> Option<Vec<[f32; 4]>> {
    let device = &gpu.device;
    let limits = device.limits();
    let row = width.checked_mul(16)?;
    let stride = row.next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
    let bytes = u64::from(stride) * u64::from(height);
    if width.max(height) > limits.max_texture_dimension_2d || bytes > limits.max_buffer_size { return None; }
    let filterable = device.features().contains(w::Features::FLOAT32_FILTERABLE);
    let program = processor.gpu_color_program(limits.max_texture_dimension_2d, filterable)?;
    if program.luts.len() + 1 > limits.max_sampled_textures_per_shader_stage as usize { return None; }
    let validation = device.push_error_scope(w::ErrorFilter::Validation);
    let texture = |width, height, format, usage| device.create_texture(&w::TextureDescriptor {
        label: Some("OCIO color conversion"), size: extent(width, height), mip_level_count: 1,
        sample_count: 1, dimension: w::TextureDimension::D2, format, usage, view_formats: &[],
    });
    let rgba = w::TextureFormat::Rgba32Float;
    let input = texture(width, height, rgba, w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST);
    let output = texture(width, height, rgba, w::TextureUsages::STORAGE_BINDING | w::TextureUsages::COPY_SRC);
    let upload = |texture: &w::Texture, width, height, pixel_size, data: &[u8]| {
        gpu.queue.write_texture(texture.as_image_copy(), data, w::TexelCopyBufferLayout {
            offset: 0, bytes_per_row: Some(width * pixel_size), rows_per_image: Some(height),
        }, extent(width, height));
    };
    upload(&input, width, height, 16, bytemuck::cast_slice(pixels));
    let mut views = vec![input.create_view(&Default::default()), output.create_view(&Default::default())];
    let sampled = |filterable| w::BindingType::Texture {
        sample_type: w::TextureSampleType::Float { filterable }, view_dimension: w::TextureViewDimension::D2, multisampled: false,
    };
    let entry = |binding, ty| w::BindGroupLayoutEntry { binding, visibility: w::ShaderStages::COMPUTE, ty, count: None };
    let mut layout_entries = vec![entry(0, sampled(false)), entry(1, w::BindingType::StorageTexture {
        access: w::StorageTextureAccess::WriteOnly, format: rgba, view_dimension: w::TextureViewDimension::D2,
    })];
    let sampler = (filterable && !program.luts.is_empty()).then(|| device.create_sampler(&w::SamplerDescriptor {
        min_filter: w::FilterMode::Linear, mag_filter: w::FilterMode::Linear, ..Default::default()
    }));
    if sampler.is_some() { layout_entries.push(entry(2, w::BindingType::Sampler(w::SamplerBindingType::Filtering))); }
    for (i, lut) in program.luts.into_iter().enumerate() {
        let (format, pixel_size, data) = match &lut.data {
            GpuColorLutData::Mono(data) => (w::TextureFormat::R32Float, 4, bytemuck::cast_slice(data)),
            GpuColorLutData::Rgb(data) => (rgba, 16, bytemuck::cast_slice(data)),
        };
        let table = texture(lut.width, lut.height, format, w::TextureUsages::TEXTURE_BINDING | w::TextureUsages::COPY_DST);
        upload(&table, lut.width, lut.height, pixel_size, data);
        views.push(table.create_view(&Default::default()));
        layout_entries.push(entry(i as u32 + 3, sampled(filterable)));
    }
    let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label: Some("OCIO"), entries: &layout_entries });
    let pipeline_layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
        label: Some("OCIO"), bind_group_layouts: &[Some(&layout)], immediate_size: 0,
    });
    let shader = device.create_shader_module(w::ShaderModuleDescriptor {
        label: Some("OCIO color conversion"), source: w::ShaderSource::Wgsl(program.source.into()),
    });
    let pipeline = device.create_compute_pipeline(&w::ComputePipelineDescriptor {
        label: Some("OCIO color conversion"), layout: Some(&pipeline_layout), module: &shader,
        entry_point: Some("main"), compilation_options: Default::default(), cache: None,
    });
    let mut entries: Vec<_> = views.iter().enumerate().map(|(i, view)| w::BindGroupEntry {
        binding: (i + usize::from(i >= 2)) as u32, resource: w::BindingResource::TextureView(view),
    }).collect();
    if let Some(sampler) = &sampler { entries.push(w::BindGroupEntry { binding: 2, resource: w::BindingResource::Sampler(sampler) }); }
    let bindings = device.create_bind_group(&w::BindGroupDescriptor { label: Some("OCIO"), layout: &layout, entries: &entries });
    let download = device.create_buffer(&w::BufferDescriptor {
        label: Some("OCIO readback"), size: bytes, usage: w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST, mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&w::CommandEncoderDescriptor { label: Some("OCIO") });
    {
        let mut pass = encoder.begin_compute_pass(&w::ComputePassDescriptor { label: Some("OCIO"), timestamp_writes: None });
        pass.set_pipeline(&pipeline);
        pass.set_bind_group(0, &bindings, &[]);
        pass.dispatch_workgroups(width.div_ceil(16), height.div_ceil(16), 1);
    }
    encoder.copy_texture_to_buffer(output.as_image_copy(), w::TexelCopyBufferInfo {
        buffer: &download, layout: w::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(stride), rows_per_image: Some(height) },
    }, extent(width, height));
    let (tx, rx) = mpsc::sync_channel(1);
    encoder.map_buffer_on_submit(&download, w::MapMode::Read, .., move |result| { let _ = tx.send(result); });
    let work = encoder.finish();
    if let Some(error) = pollster::block_on(validation.pop()) {
        eprintln!("OCIO GPU: {error}");
        return None;
    }
    let submitted = gpu.queue.submit([work]);
    device.poll(w::PollType::Wait { submission_index: Some(submitted), timeout: None }).ok()?;
    rx.try_recv().ok()?.ok()?;
    let mut result = Vec::with_capacity(pixels.len());
    let mapped = download.slice(..).get_mapped_range().ok()?;
    for padded in mapped.chunks_exact(stride as usize) {
        result.extend_from_slice(bytemuck::cast_slice(&padded[..row as usize]));
    }
    drop(mapped);
    download.unmap();
    Some(result)
}

fn extent(width: u32, height: u32) -> w::Extent3d {
    w::Extent3d { width, height, depth_or_array_layers: 1 }
}
