use super::{ComputePipeline,FilmStorage,GpuContext,Usage,storage,upload};
use crate::preview_raster::{DeviceTriangle,SurfaceRaster};
use anyhow::Result;
use glam::Vec2;
use std::cell::RefCell;

thread_local! {
    static KERNEL: RefCell<Option<ComputePipeline>> = const { RefCell::new(None) };
}

pub(super) fn release() { KERNEL.with_borrow_mut(|cache| { cache.take(); }); }

#[repr(C)]
#[derive(Clone,Copy,bytemuck::Pod,bytemuck::Zeroable)]
struct Params {
    extent: [u32;2],
    origin: [u32;2],
    offset: [f32;2],
    tiles_x: u32,
    perspective: u32,
    projection: [[f32;4];3],
}

pub(super) struct Raster {
    kernel: ComputePipeline,
    bind: wgpu::BindGroup,
    geometry: wgpu::Buffer,
    uniform: wgpu::Buffer,
    data: Vec<DeviceTriangle>,
    min: [usize;2],
    max: [usize;2],
    params: Params,
}

impl Raster {
    pub(super) fn new(gpu: &GpuContext,film: &FilmStorage,raster: &SurfaceRaster,min: [usize;2],max: [usize;2],perspective: bool) -> Result<Option<Self>> {
        let mut data = Vec::new();
        if !raster.device_triangles(Vec2::ZERO,min,max,&mut data) || data.is_empty() { return Ok(None); }
        let extent = [0,1].map(|axis| (max[axis]-min[axis]) as u32);
        let tiles = extent.map(|axis| axis.div_ceil(16));
        let count = (tiles[0]*tiles[1]) as usize;
        let max_storage = gpu.device.limits().max_storage_buffer_binding_size as usize;
        let geometry_bytes = data.len()*size_of::<DeviceTriangle>();
        if geometry_bytes>max_storage { return Ok(None); }
        let tile_range = |t: &DeviceTriangle| {
            let x0 = (t.min[0]-min[0] as u32)/16;
            let x1 = (t.max[0]-min[0] as u32).div_ceil(16);
            let y0 = (t.min[1]-min[1] as u32)/16;
            let y1 = (t.max[1]-min[1] as u32).div_ceil(16);
            (y0..y1).flat_map(move |y| (x0..x1).map(move |x| (x+y*tiles[0]) as usize))
        };
        // Build a packed, stable triangle list per tile without one allocation per tile.
        let mut offsets = vec![0u32;count+1];
        for t in &data {
            for bin in tile_range(t) { offsets[bin+1] += 1; }
        }
        offsets[0] = count as u32+1;
        for bin in 1..=count {
            let Some(end) = offsets[bin].checked_add(offsets[bin-1]) else { return Ok(None); };
            offsets[bin] = end;
        }
        let words = offsets[count] as usize;
        if words*4 > max_storage { return Ok(None); }
        let mut bins = vec![0u32;words];
        bins[..=count].copy_from_slice(&offsets);
        for (i,t) in data.iter().enumerate() {
            for bin in tile_range(t) {
                bins[offsets[bin] as usize] = i as u32;
                offsets[bin] += 1;
            }
        }
        let kernel = KERNEL.with_borrow_mut(|cache| -> Result<_> {
            if let Some(kernel) = cache { return Ok(kernel.clone()); }
            let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label:Some("Realtime triangle raster"),source:wgpu::ShaderSource::Wgsl(include_str!("gpu_raster.wgsl").into()),
            });
            let kernel = gpu.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label:Some("Realtime triangle raster"),
                layout:None,module:&module,entry_point:Some("raster"),compilation_options:Default::default(),cache:None });
            if let Some(error) = pollster::block_on(scope.pop()) { anyhow::bail!("Realtime raster: {error}"); }
            *cache = Some(kernel.clone());
            Ok(kernel)
        })?;
        let geometry = storage(gpu,"Realtime raster triangles",geometry_bytes,Usage::COPY_DST);
        let bins = upload(gpu,"Realtime raster tiles",bytemuck::cast_slice(&bins));
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor { label:Some("Realtime raster parameters"),
            size:size_of::<Params>() as u64,usage:Usage::UNIFORM|Usage::COPY_DST,mapped_at_creation:false });
        let bind = super::bind(gpu,&kernel,&[&film.surfaces,&geometry,&bins,&uniform]);
        let params = Params { extent,origin:min.map(|axis| axis as u32),offset:[0.;2],tiles_x:tiles[0],
            perspective:u32::from(perspective),projection:raster.device_projection() };
        Ok(Some(Self { kernel,bind,geometry,uniform,data,min,max,params }))
    }

    pub(super) fn upload(&mut self,gpu: &GpuContext,raster: &SurfaceRaster,offset: Vec2) -> bool {
        if !raster.device_triangles(offset,self.min,self.max,&mut self.data) { return false; }
        self.params.offset = offset.to_array();
        gpu.queue.write_buffer(&self.geometry,0,bytemuck::cast_slice(&self.data));
        gpu.queue.write_buffer(&self.uniform,0,bytemuck::bytes_of(&self.params));
        true
    }

    pub(super) fn dispatch(&self,encoder: &mut wgpu::CommandEncoder) {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&self.kernel);
        pass.set_bind_group(0,&self.bind,&[]);
        pass.dispatch_workgroups(self.params.extent[0].div_ceil(8),self.params.extent[1].div_ceil(8),1);
    }
}
