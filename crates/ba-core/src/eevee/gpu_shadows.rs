use super::{Buffer, ComputePipeline, FilmBackend, FilmStorage, GpuContext, Usage, storage, upload};
use crate::eevee::{CaptureGeometry,radical_inverse};
use anyhow::Result;
use glam::Mat4;
use std::cell::RefCell;

thread_local! {
    static KERNEL: RefCell<Option<ComputePipeline>> = const { RefCell::new(None) };
    static GEOMETRY: RefCell<Option<(u64,u32,Buffer)>> = const { RefCell::new(None) };
}

pub(super) fn release() {
    GEOMETRY.with_borrow_mut(|cache| { cache.take(); });
    KERNEL.with_borrow_mut(|cache| { cache.take(); });
}

#[derive(Clone,Copy,bytemuck::Pod,bytemuck::Zeroable)]
#[repr(C)]
struct Params {
    world: [[f32;4];4],
    jitter: [f32;4],
    nodes: u32,
    pad: [u32;3],
}

pub(super) struct Pass {
    kernel: ComputePipeline,
    inputs: wgpu::BindGroup,
    outputs: wgpu::BindGroup,
    buffer: Buffer,
    params: Params,
}

fn geometry_buffer(gpu: &GpuContext, geometry: &CaptureGeometry) -> Option<(u32,Buffer)> {
    GEOMETRY.with_borrow_mut(|cache| {
        if let Some((id,nodes,buffer)) = cache
            && *id==geometry.1
        { return Some((*nodes,buffer.clone())); }
        let tree = &geometry.0;
        let (lo,hi) = tree.bounds()?;
        // The float kernel is not used for geometry outside the stable range
        // of its dot products. Software uses the double precision hierarchy.
        if lo.into_iter().chain(hi).any(|v| v.abs()>1e8) { return None; }
        let tris = tree.leaf_triangles();
        let max = gpu.device.limits().max_storage_buffer_binding_size as usize;
        let bytes = tris.len().checked_mul(3*16)?;
        if bytes>max { return None; }
        let mut words = Vec::new();
        let pack = |v: [f64;3],w: u32| [(v[0] as f32).to_bits(),(v[1] as f32).to_bits(),(v[2] as f32).to_bits(),w];
        tree.visit_linear_nodes(|lo,hi,escape,range| {
            let leaf = range.map_or(0,|leaf| leaf.start|((leaf.end-leaf.start)<<28));
            words.extend([pack(lo,leaf),pack(hi,escape)]);
        });
        let nodes = (words.len()/2) as u32;
        if words.len().checked_mul(16)?.checked_add(bytes)?>max { return None; }
        words.reserve_exact(tris.len()*3);
        for &[a,b,c] in tris {
            let edge = |b: [f64;3]| std::array::from_fn(|i| b[i]-a[i]);
            words.extend([pack(a,0),pack(edge(b),0),pack(edge(c),0)]);
        }
        let buffer = upload(gpu,"Realtime shadow hierarchy",bytemuck::cast_slice(&words));
        *cache = Some((geometry.1,nodes,buffer.clone()));
        Some((nodes,buffer))
    })
}

impl Pass {
    pub(super) fn new(backend: &FilmBackend, film: &FilmStorage, geometry: &CaptureGeometry, world: Mat4) -> Result<Option<Self>> {
        let gpu = &backend.context;
        let Some((nodes,geometry)) = geometry_buffer(gpu,geometry) else { return Ok(None); };
        let kernel = KERNEL.with_borrow_mut(|cached| -> Result<_> {
            if let Some(kernel) = cached { return Ok(kernel.clone()); }
            let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor { label:Some("Realtime BVH shadows"),
                source:wgpu::ShaderSource::Wgsl(format!("{}\n{}",super::SHADER,include_str!("gpu_shadows.wgsl")).into()) });
            let kernel = gpu.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor { label:Some("Realtime BVH shadows"),
                layout:None,module:&module,entry_point:Some("render_shadows"),compilation_options:Default::default(),cache:None });
            if let Some(error) = pollster::block_on(scope.pop()) { anyhow::bail!("Realtime shadows: {error}"); }
            *cached = Some(kernel.clone());
            Ok(kernel)
        })?;
        let buffer = storage(gpu,"Realtime shadow parameters",size_of::<Params>(),Usage::COPY_DST);
        let bind = |group,buffers: &[(u32,&Buffer)]| {
            let entries: Vec<_> = buffers.iter().map(|&(binding,buffer)| wgpu::BindGroupEntry { binding,resource:buffer.as_entire_binding() }).collect();
            gpu.device.create_bind_group(&wgpu::BindGroupDescriptor { label:None,layout:&kernel.get_bind_group_layout(group),entries:&entries })
        };
        let inputs = bind(0,&[(0,&film.surfaces),(2,&backend.lights),(3,&backend.settings)]);
        let outputs = bind(1,&[(0,&geometry),(1,&buffer),(2,&film.mask)]);
        Ok(Some(Self { kernel,inputs,outputs,buffer,params:Params { world:world.to_cols_array_2d(),jitter:[0.;4],nodes,pad:[0;3] } }))
    }

    pub(super) fn upload(&mut self,gpu: &GpuContext,step: u32) {
        let (sin,cos) = (radical_inverse(step,11)*std::f32::consts::TAU).sin_cos();
        self.params.jitter = [sin,cos,radical_inverse(step,13).sqrt(),0.];
        gpu.queue.write_buffer(&self.buffer,0,bytemuck::bytes_of(&self.params));
    }

    pub(super) fn dispatch(&self,encoder: &mut wgpu::CommandEncoder,groups: u32) {
        let mut pass = encoder.begin_compute_pass(&Default::default());
        pass.set_pipeline(&self.kernel);
        pass.set_bind_group(0,&self.inputs,&[]);
        pass.set_bind_group(1,&self.outputs,&[]);
        pass.dispatch_workgroups(groups,1,1);
    }
}
