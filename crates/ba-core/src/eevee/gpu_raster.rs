use super::{ComputePipeline,FilmStorage,GpuContext,Slot,Usage,upload};
use crate::preview_raster::{DeviceEdges,DeviceTriangle,SurfaceRaster};
use anyhow::Result;
use glam::Vec2;
use wgpu::util::DeviceExt;

static KERNEL: Slot<ComputePipeline> = Slot::new();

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
    edges: wgpu::Buffer,
    uniform: wgpu::Buffer,
    data: Vec<DeviceEdges>,
    edges_at: Vec2,
    min: [usize;2],
    max: [usize;2],
    params: Params,
}

impl Raster {
    pub(super) fn new(gpu: &GpuContext,film: &FilmStorage,raster: &SurfaceRaster,min: [usize;2],max: [usize;2],perspective: bool) -> Result<Option<Self>> {
        let mut bounds = raster.device_bounds(min,max).peekable();
        if bounds.peek().is_none() { return Ok(None); }
        let extent = [0,1].map(|axis| (max[axis]-min[axis]) as u32);
        let tiles = extent.map(|axis| axis.div_ceil(16));
        let count = (tiles[0]*tiles[1]) as usize;
        let max_storage = gpu.device.limits().max_storage_buffer_binding_size as usize;
        if (count+1)*size_of::<u32>()>max_storage { return Ok(None); }
        // Keep the old eligibility boundary so the same scenes use the same
        // raster backend (and its rounding) as before the buffers were split.
        let max_triangles = max_storage/(size_of::<DeviceTriangle>()+size_of::<DeviceEdges>());
        let tile_range = |(lo,hi): ([usize;2], [usize;2])| {
            let x0 = (lo[0]-min[0])/16;
            let x1 = (hi[0]-min[0]).div_ceil(16);
            let y0 = (lo[1]-min[1])/16;
            let y1 = (hi[1]-min[1]).div_ceil(16);
            (y0..y1).flat_map(move |y| (x0..x1).map(move |x| x+y*tiles[0] as usize))
        };
        // Build a packed, stable triangle list per tile without duplicating the vertex data.
        let mut offsets = vec![0u32;count+1];
        let mut triangles = 0;
        for b in bounds {
            triangles += 1;
            if triangles > max_triangles { return Ok(None); }
            for bin in tile_range(b) { offsets[bin+1] += 1; }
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
        for (i,b) in raster.device_bounds(min,max).enumerate() {
            for bin in tile_range(b) {
                bins[offsets[bin] as usize] = i as u32;
                offsets[bin] += 1;
            }
        }
        let mut fixed = Vec::with_capacity(triangles);
        if !raster.device_edges(Vec2::ZERO,min,max,&mut fixed) { return Ok(None); }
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
        let geometry = gpu.device.create_buffer(&wgpu::BufferDescriptor {
            label:Some("Realtime raster triangles"),size:(triangles*size_of::<DeviceTriangle>()) as u64,
            usage:Usage::STORAGE,mapped_at_creation:true,
        });
        {
            let mut mapped = geometry.slice(..).get_mapped_range_mut()
                .map_err(|e| anyhow::anyhow!("Realtime raster triangles: {e}"))?;
            for (index, triangle) in raster.device_triangles(min,max).enumerate() {
                let start = index*size_of::<DeviceTriangle>();
                mapped.slice(start..start+size_of::<DeviceTriangle>()).copy_from_slice(bytemuck::bytes_of(&triangle));
            }
        }
        geometry.unmap();
        let edges = gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label:Some("Realtime raster jittered edges"),contents:bytemuck::cast_slice(&fixed),
            usage:Usage::STORAGE|Usage::COPY_DST,
        });
        let bins = upload(gpu,"Realtime raster tiles",bytemuck::cast_slice(&bins));
        let uniform = gpu.device.create_buffer(&wgpu::BufferDescriptor { label:Some("Realtime raster parameters"),
            size:size_of::<Params>() as u64,usage:Usage::UNIFORM|Usage::COPY_DST,mapped_at_creation:false });
        let bind = super::bind(gpu,&kernel,&[&film.surfaces,&geometry,&bins,&uniform,&edges]);
        let params = Params { extent,origin:min.map(|axis| axis as u32),offset:[0.;2],tiles_x:tiles[0],
            perspective:u32::from(perspective),projection:raster.device_projection() };
        Ok(Some(Self { kernel,bind,edges,uniform,data:fixed,edges_at:Vec2::ZERO,min,max,params }))
    }

    pub(super) fn upload(&mut self,gpu: &GpuContext,raster: &SurfaceRaster,offset: Vec2) -> bool {
        if offset != self.edges_at {
            if !raster.device_edges(offset,self.min,self.max,&mut self.data) { return false; }
            gpu.queue.write_buffer(&self.edges,0,bytemuck::cast_slice(&self.data));
            self.edges_at = offset;
        }
        self.params.offset = offset.to_array();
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
