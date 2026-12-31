use super::{CaptureGeometry, Light, Material, NodeLight, Settings, ShaderSlots, Surface, timings::{Phase,Timings}, workbench::Matcap};
use glam::Mat4;
use anyhow::{Result, ensure};
use ba_fluid_gpu::gpu_context::GpuContext;
use std::sync::{Arc, LazyLock, Mutex, Weak};
use wgpu::{Buffer, BufferUsages as Usage, ComputePipeline, util::DeviceExt};

#[path="gpu_shadows.rs"]
mod shadow;
#[path="gpu_raster.rs"]
mod raster;

static KERNEL: LazyLock<Mutex<Option<(Arc<GpuContext>, ComputePipeline)>>> = LazyLock::new(|| Mutex::new(None));

fn film_kernel() -> Result<(Arc<GpuContext>, ComputePipeline)> {
    let mut slot = KERNEL.lock().unwrap_or_else(|e| e.into_inner());
    if let Some(kernel) = slot.as_ref() { return Ok(kernel.clone()); }
    let gpu = GpuContext::acquire()?;
    ensure!(gpu.adapter_info.device_type != wgpu::DeviceType::Cpu, "no hardware wgpu adapter for rendering");
    if std::env::var_os("BA_EEVEE_TRACE_PHASES").is_some() {
        let adapter = &gpu.adapter_info;
        eprintln!("EEVEE film adapter: {} ({:?}, {:?})",adapter.name,adapter.backend,adapter.device_type);
    }
    let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
    let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some("Realtime film lighting"), source: wgpu::ShaderSource::Wgsl(SHADER.into()),
    });
    let pipeline = gpu.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
        label: Some("Realtime film lighting"), layout: None, module: &module, entry_point: Some("main"),
        compilation_options: Default::default(), cache: None,
    });
    if let Some(error) = pollster::block_on(scope.pop()) { anyhow::bail!("Realtime film lighting: {error}"); }
    *slot = Some((gpu.clone(), pipeline.clone()));
    Ok((gpu, pipeline))
}

pub(in crate::eevee) fn warm() -> Result<()> {
    film_kernel()?;
    Ok(())
}

/// One reusable GPU resource on the process-wide device. Not thread-local: dropping a wgpu buffer
/// in a thread-local destructor can touch wgpu state that is already destroyed.
struct Slot<T>(Mutex<Option<T>>);

impl<T> Slot<T> {
    const fn new() -> Self { Self(Mutex::new(None)) }
    fn with_borrow_mut<R>(&self, run: impl FnOnce(&mut Option<T>) -> R) -> R {
        run(&mut self.0.lock().unwrap_or_else(|e| e.into_inner()))
    }
}

static FILTER: Slot<(ComputePipeline, ComputePipeline)> = Slot::new();
static ANGLES: Slot<(Weak<ShaderSlots>,Buffer)> = Slot::new();
static LTC_TABLE: Slot<Buffer> = Slot::new();
static FILM_STORAGE: Slot<FilmStorage> = Slot::new();

pub(in crate::eevee) fn release_transient() {
    FILM_STORAGE.with_borrow_mut(|cache| { cache.take(); });
    ANGLES.with_borrow_mut(|cache| { cache.take(); });
    LTC_TABLE.with_borrow_mut(|cache| { cache.take(); });
    raster::release();
    shadow::release();
    FILTER.with_borrow_mut(|cache| { cache.take(); });
}

pub(in crate::eevee) fn release() {
    *KERNEL.lock().unwrap_or_else(|e| e.into_inner()) = None;
    release_transient();
}

#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
#[repr(C)]
struct FilmLight {
    base: Light,
    parameters: [[f32;4];6],
}

pub(super) struct FilmBackend {
    context: Arc<GpuContext>,
    kernel: ComputePipeline,
    materials: Buffer,
    lights: Buffer,
    settings: Buffer,
    matcap: Buffer,
    words: usize,
    per_pixel: bool,
}

#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
#[repr(C)]
struct FilterParams {
    size: [u32; 2],
    tap_count: u32,
    mode: u32,
    exposure: f32,
    scale: f32,
    first: u32,
    padding: u32,
}

#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
#[repr(C)]
struct Tap { offset: [i32;2], weight: f32, padding: f32 }

#[derive(Clone,Copy,PartialEq,Eq)]
struct FilmKey {
    count: usize,
    words: usize,
    per_pixel: bool,
    taps: usize,
}

struct FilmStorage {
    key: FilmKey,
    surfaces: Buffer,
    mask: Buffer,
    evaluated: Option<Buffer>,
    shaded: Buffer,
    params: Buffer,
    taps: Buffer,
    accumulate_bind: wgpu::BindGroup,
    resolve_bind: wgpu::BindGroup,
}

pub(super) struct Frame {
    storage: FilmStorage,
    context: Arc<GpuContext>,
    shade: ComputePipeline,
    accumulate: ComputePipeline,
    resolve: ComputePipeline,
    shade_bind: wgpu::BindGroup,
    shadow: Option<shadow::Pass>,
    raster: Option<raster::Raster>,
    config: FilterParams,
    tap_data: Vec<Tap>,
}

fn storage(gpu: &GpuContext, label: &str, size: usize, usage: Usage) -> Buffer {
    gpu.device.create_buffer(&wgpu::BufferDescriptor {
        label:Some(label), size:size as u64, usage:Usage::STORAGE | usage, mapped_at_creation:false,
    })
}

fn bind(gpu: &GpuContext, pipeline: &ComputePipeline, buffers: &[&Buffer]) -> wgpu::BindGroup {
    let entries: Vec<_> = buffers.iter().enumerate().map(|(i,b)| wgpu::BindGroupEntry {
        binding:i as u32,resource:b.as_entire_binding(),
    }).collect();
    gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
        label:None,layout:&pipeline.get_bind_group_layout(0),entries:&entries,
    })
}

// One material header and 64 angular LUT entries (five vec4s per record).
const ANGLES_STRIDE: usize = 1+64_usize.div_ceil(5);

fn angle_materials(gpu: &GpuContext, slots: &Arc<ShaderSlots>) -> Option<Buffer> {
    ANGLES.with_borrow_mut(|cache| {
        if let Some((old,buffer)) = cache.as_ref()
            && old.as_ptr()==Arc::as_ptr(slots) && old.strong_count()>0
        { return Some(buffer.clone()); }
        let count = slots.dynamic.iter().filter(|slot| slot.is_some()).count();
        let elements = slots.materials.len().checked_add(count.checked_mul(ANGLES_STRIDE)?)?;
        let limits = gpu.device.limits();
        if elements.checked_mul(size_of::<Material>())? as u64
            > limits.max_buffer_size.min(u64::from(limits.max_storage_buffer_binding_size))
        { return None; }
        let mut packed = Vec::with_capacity(elements);
        packed.extend_from_slice(&slots.materials);
        for (slot,program) in slots.dynamic.iter().enumerate() {
            let Some(id) = program else { packed[slot].transmission[0] = 0.; continue; };
            let p = slots.programs[*id].uniform_opaque()?;
            packed[slot].transmission[0] = packed.len() as f32;
            packed.push(Material {
                diffuse:p.base.extend(p.metallic).to_array(),
                specular:p.metal_bias.extend(p.roughness).to_array(),
                emission:p.emission.extend(1.).to_array(),
                transmission:p.f0.extend(p.f90).to_array(),
                translucent:[p.dielectric_f0,u8::from(p.multiscatter) as f32,u8::from(p.interface) as f32,0.],
            });
            packed.extend(p.table.chunks(5).map(|values| {
                let [diffuse,specular,emission,transmission,translucent] =
                    std::array::from_fn(|i| values.get(i).map_or([0.;4],|v| v.to_array()));
                Material { diffuse,specular,emission,transmission,translucent }
            }));
        }
        let buffer = upload(gpu,"Realtime uniform material angles",bytemuck::cast_slice(&packed));
        *cache = Some((Arc::downgrade(slots),buffer.clone()));
        Some(buffer)
    })
}

impl FilmBackend {
    pub fn new(materials: &[Material], lights: &[Light], shapes: &[NodeLight], settings: Settings, matcap: Option<&Matcap>) -> Result<Self> {
        Self::for_scene(materials,lights,shapes,settings,matcap,None).map(|backend| backend.expect("ordinary graphics bindings"))
    }

    pub fn uniform(slots: &Arc<ShaderSlots>,lights: &[Light],shapes: &[NodeLight],settings: Settings) -> Result<Option<Self>> {
        Self::for_scene(&slots.materials,lights,shapes,settings,None,Some(slots))
    }

    fn for_scene(materials: &[Material],lights: &[Light],shapes: &[NodeLight],settings: Settings,matcap: Option<&Matcap>,
        slots: Option<&Arc<ShaderSlots>>,
    ) -> Result<Option<Self>> {
        let (context, kernel) = film_kernel()?;
        let lights = context.device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label:Some("Realtime lights"), usage:Usage::STORAGE,
            contents:bytemuck::cast_slice(&if lights.is_empty() {
                vec![bytemuck::Zeroable::zeroed()]
            } else {
                lights.iter().enumerate().map(|(i,&base)| FilmLight {
                    base, parameters:shapes.get(i).map_or([[0.;4];6],NodeLight::gpu_parameters),
                }).collect()
            }),
        });
        // Workbench matcap and EEVEE's LTC table never share a draw.
        let matcap = if settings.mode == 0 && !shapes.is_empty() {
            LTC_TABLE.with_borrow_mut(|cache| cache.get_or_insert_with(||
                upload(&context,"EEVEE LTC table",super::ltc_light::LUT)).clone())
        } else {
            let texels = matcap.map_or(&[[[0.; 4]; 2]][..], |image| image.pixels.as_slice());
            let texels = bytemuck::cast_slice(texels);
            let limits = context.device.limits();
            ensure!(texels.len() as u64 <= limits.max_buffer_size.min(u64::from(limits.max_storage_buffer_binding_size)),
                "matcap is too large for this wgpu device");
            upload(&context,"Workbench matcap",texels)
        };
        let materials = if let Some(slots) = slots {
            let Some(buffer) = angle_materials(&context,slots) else { return Ok(None); };
            buffer
        } else { upload(&context,"Realtime materials",bytemuck::cast_slice(materials)) };
        Ok(Some(Self {
            materials,
            lights,
            settings: upload(&context, "Realtime film settings", bytemuck::bytes_of(&settings)),
            matcap,
            words: settings.shadow_words as usize, per_pixel:settings.per_pixel_material != 0, context, kernel,
        }))
    }

    /// Reuse every staging binding and keep the film on the GPU across samples
    /// when no intermediate full-resolution CPU effect observes the shaded pixels.
    pub fn frame(&self, size: [usize; 2], exposure: f32, mode: u32, scale: f32, max_taps: usize,
        shadows: Option<(&CaptureGeometry,Mat4)>,
    ) -> Result<Option<Frame>> {
        let gpu = &*self.context;
        let limits = gpu.device.limits();
        let count = size[0]*size[1];
        let stride = if self.per_pixel { size_of::<Material>() } else { size_of::<Surface>() };
        let max = limits.max_buffer_size.min(u64::from(limits.max_storage_buffer_binding_size));
        if (count * stride.max(self.words*4)) as u64 > max
            || count.div_ceil(64) as u64 > u64::from(limits.max_compute_workgroups_per_dimension)
            || (max_taps * size_of::<Tap>()) as u64 > max
        { return Ok(None); }
        let (accumulate,resolve) = FILTER.with_borrow_mut(|cache| -> Result<_> {
            if let Some(kernels) = cache.as_ref() { return Ok(kernels.clone()); }
            let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let module = gpu.device.create_shader_module(wgpu::ShaderModuleDescriptor {
                label:Some("Realtime film filter"),source:wgpu::ShaderSource::Wgsl(FILM.into()),
            });
            let compile = |entry| gpu.device.create_compute_pipeline(&wgpu::ComputePipelineDescriptor {
                label:Some(entry),layout:None,module:&module,entry_point:Some(entry),
                compilation_options:Default::default(),cache:None,
            });
            let kernels = (compile("accum"),compile("finish"));
            if let Some(error) = pollster::block_on(scope.pop()) { anyhow::bail!("Realtime film filter: {error}"); }
            *cache = Some(kernels.clone());
            Ok(kernels)
        })?;
        let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
        let key = FilmKey { count,words:self.words,per_pixel:self.per_pixel,taps:max_taps.max(1) };
        let storage = FILM_STORAGE.with_borrow_mut(Option::take).filter(|old| old.key==key).unwrap_or_else(|| {
            let surfaces = storage(gpu,"Realtime surfaces",count*size_of::<Surface>(),Usage::COPY_DST);
            let mask = storage(gpu,"Realtime shadow visibility",4*(count*self.words).max(1),Usage::COPY_DST);
            let evaluated = self.per_pixel.then(|| storage(gpu,"Realtime evaluated materials",count*size_of::<Material>(),Usage::COPY_DST));
            let shaded = storage(gpu,"Realtime shaded sample",count*16,Usage::COPY_SRC);
            let params = storage(gpu,"Realtime film parameters",size_of::<FilterParams>(),Usage::COPY_DST);
            let taps = storage(gpu,"Realtime filter taps",key.taps*size_of::<Tap>(),Usage::COPY_DST);
            let sum = storage(gpu,"Realtime accumulated film",count*16,Usage::empty());
            let weights = storage(gpu,"Realtime accumulated filter weights",count*4,Usage::empty());
            let accumulate_bind = bind(gpu,&accumulate,&[&shaded,&params,&taps,&sum,&weights]);
            let resolve_bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label:None,layout:&resolve.get_bind_group_layout(0),entries:&[
                    wgpu::BindGroupEntry { binding:0,resource:shaded.as_entire_binding() },
                    wgpu::BindGroupEntry { binding:1,resource:params.as_entire_binding() },
                    wgpu::BindGroupEntry { binding:3,resource:sum.as_entire_binding() },
                    wgpu::BindGroupEntry { binding:4,resource:weights.as_entire_binding() },
                ],
            });
            FilmStorage { key,surfaces,mask,evaluated,shaded,params,taps,accumulate_bind,resolve_bind }
        });
        let shade_bind = bind(gpu,&self.kernel,&[&storage.surfaces,storage.evaluated.as_ref().unwrap_or(&self.materials),
            &self.lights,&self.settings,&storage.shaded,&storage.mask,&self.matcap]);
        if let Some(error) = pollster::block_on(scope.pop()) { anyhow::bail!("Realtime film bindings: {error}"); }
        let shadow = shadows.map(|(geometry,world)| shadow::Pass::new(self,&storage,geometry,world)).transpose()?.flatten();
        Ok(Some(Frame {
            storage,context:self.context.clone(),shade:self.kernel.clone(),accumulate,resolve,shade_bind,shadow,raster:None,
            config:FilterParams { size:size.map(|axis| axis as u32),tap_count:0,mode,exposure,scale,first:1,padding:0 },
            tap_data:Vec::with_capacity(max_taps.max(1)),
        }))
    }

    pub fn accumulate(&self, input: &[Surface], dst: &mut [[f32; 4]], shadow: &[u32], materials: &[Material]) -> Result<()> {
        let gpu = &*self.context;
        let limits = gpu.device.limits();
        let bytes = limits.max_buffer_size.min(u64::from(limits.max_storage_buffer_binding_size));
        let stride = std::mem::size_of::<Surface>().max(self.words * std::mem::size_of::<u32>())
            .max(if materials.is_empty() { 0 } else { std::mem::size_of::<Material>() });
        let chunk_len = (bytes / stride as u64)
            .min(u64::from(limits.max_compute_workgroups_per_dimension) * 64) as usize;
        ensure!(chunk_len > 0, "wgpu adapter cannot store a surface sample");
        for (chunk, (input, dst)) in input.chunks(chunk_len).zip(dst.chunks_mut(chunk_len)).enumerate() {
            let scope = gpu.device.push_error_scope(wgpu::ErrorFilter::Validation);
            let input_buffer = upload(gpu, "Realtime surfaces", bytemuck::cast_slice(input));
            let begin = chunk * chunk_len * self.words;
            let mask = if self.words == 0 { &[0u32][..] } else { &shadow[begin..begin + input.len() * self.words] };
            let mask = upload(gpu, "Realtime shadow visibility", bytemuck::cast_slice(mask));
            let output = gpu.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("Realtime shaded film"), size: std::mem::size_of_val(dst) as u64,
                usage: Usage::STORAGE | Usage::COPY_SRC, mapped_at_creation: false,
            });
            let per_pixel;
            let materials = if materials.is_empty() { &self.materials } else {
                let start = chunk * chunk_len;
                per_pixel = upload(gpu, "Realtime evaluated materials", bytemuck::cast_slice(&materials[start..start + input.len()]));
                &per_pixel
            };
            let entries = [&input_buffer, materials, &self.lights, &self.settings, &output, &mask, &self.matcap]
                .map(|buffer| buffer.as_entire_binding());
            let entries = std::array::from_fn::<_, 7, _>(|i| wgpu::BindGroupEntry { binding: i as u32, resource: entries[i].clone() });
            let bind = gpu.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("Realtime film bindings"), layout: &self.kernel.get_bind_group_layout(0), entries: &entries,
            });
            let mut encoder = gpu.device.create_command_encoder(&Default::default());
            {
                let mut pass = encoder.begin_compute_pass(&Default::default());
                pass.set_pipeline(&self.kernel);
                pass.set_bind_group(0, &bind, &[]);
                pass.dispatch_workgroups(input.len().div_ceil(64) as u32, 1, 1);
            }
            let commands = encoder.finish();
            if let Some(error) = pollster::block_on(scope.pop()) { anyhow::bail!("Realtime shading: {error}"); }
            gpu.queue.submit([commands]);
            let shaded = gpu.read_buffer_typed::<[f32; 4]>(&output, input.len())?;
            for (value, sample) in dst.as_flattened_mut().iter_mut().zip(shaded.as_flattened()) { *value += sample; }
        }
        Ok(())
    }
}

impl Frame {
    pub fn shadows_on_device(&self) -> bool { self.shadow.is_some() }

    pub fn prepare_raster(&mut self,scene: &crate::preview_raster::SurfaceRaster,region: super::taa::Region,
        perspective: bool,
    ) -> Result<()> {
        self.raster = raster::Raster::new(&self.context,&self.storage,scene,region.min,region.max,perspective)?;
        Ok(())
    }

    pub fn raster_sample(&mut self,scene: &crate::preview_raster::SurfaceRaster,offset: glam::Vec2,
        step: u32,filter: Option<&super::taa::Sample>,timings: &Timings,
    ) -> bool {
        let Some(raster) = &mut self.raster else { return false; };
        let _upload = timings.phase(Phase::Upload);
        if !raster.upload(&self.context,scene,offset) { return false; }
        drop(_upload);
        self.add_inner(None,&[],&[],step,filter,timings);
        true
    }

    pub fn add(&mut self,samples: &[Surface],shadow: &[u32],materials: &[Material],step: u32,
        filter: Option<&super::taa::Sample>,timings: &Timings,
    ) {
        self.add_inner(Some(samples),shadow,materials,step,filter,timings);
    }

    fn add_inner(&mut self, samples: Option<&[Surface]>, shadow: &[u32], materials: &[Material],
        step: u32,filter: Option<&super::taa::Sample>,timings: &Timings,
    ) {
        let copy = timings.phase(Phase::Upload);
        let gpu = &self.context;
        let storage = &self.storage;
        if let Some(samples) = samples { gpu.queue.write_buffer(&storage.surfaces,0,bytemuck::cast_slice(samples)); }
        if let Some(device_shadows) = &mut self.shadow { device_shadows.upload(gpu,step); }
        else if !shadow.is_empty() { gpu.queue.write_buffer(&storage.mask,0,bytemuck::cast_slice(shadow)); }
        if let Some(evaluated) = &storage.evaluated { gpu.queue.write_buffer(evaluated,0,bytemuck::cast_slice(materials)); }
        self.tap_data.clear();
        if let Some(filter) = filter {
            self.tap_data.extend(filter.taps.iter().map(|&(x,y,w)| Tap { offset:[x as i32,y as i32],weight:w,padding:0. }));
        } else { self.tap_data.push(Tap { offset:[0,0],weight:1.,padding:0. }); }
        self.config.tap_count = self.tap_data.len() as u32;
        gpu.queue.write_buffer(&storage.params,0,bytemuck::bytes_of(&self.config));
        gpu.queue.write_buffer(&storage.taps,0,bytemuck::cast_slice(&self.tap_data));
        self.config.first = 0;
        drop(copy);
        let _phase = timings.phase(Phase::Submit);
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        let groups = storage.key.count.div_ceil(64) as u32;
        if samples.is_none() {
            self.raster.as_ref().expect("prepared raster pass").dispatch(&mut encoder);
        }
        if let Some(shadow) = &self.shadow { shadow.dispatch(&mut encoder,groups); }
        for (kernel,bind) in [(&self.shade,&self.shade_bind),(&self.accumulate,&storage.accumulate_bind)] {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(kernel);
            pass.set_bind_group(0,bind,&[]);
            pass.dispatch_workgroups(groups,1,1);
        }
        gpu.queue.submit([encoder.finish()]);
    }

    pub fn finish(self,timings: &Timings) -> Result<Vec<[f32;4]>> {
        let phase = timings.phase(Phase::Submit);
        let gpu = &self.context;
        let mut encoder = gpu.device.create_command_encoder(&Default::default());
        {
            let mut pass = encoder.begin_compute_pass(&Default::default());
            pass.set_pipeline(&self.resolve);
            pass.set_bind_group(0,&self.storage.resolve_bind,&[]);
            pass.dispatch_workgroups(self.storage.key.count.div_ceil(64) as u32,1,1);
        }
        gpu.queue.submit([encoder.finish()]);
        drop(phase);
        let _phase = timings.phase(Phase::Read);
        let pixels = gpu.read_buffer_typed(&self.storage.shaded,self.storage.key.count)?;
        FILM_STORAGE.with_borrow_mut(|cache| *cache=Some(self.storage));
        Ok(pixels)
    }
}

const FILM: &str = r#"
struct Params { size: vec2u, taps: u32, mode: u32, exposure: f32, scale: f32, first: u32, padding: u32 }
struct Tap { offset: vec2i, weight: f32, padding: f32 }
@group(0) @binding(0) var<storage,read_write> shaded: array<vec4f>;
@group(0) @binding(1) var<storage,read> params: Params;
@group(0) @binding(2) var<storage,read> taps: array<Tap>;
@group(0) @binding(3) var<storage,read_write> sum: array<vec4f>;
@group(0) @binding(4) var<storage,read_write> weight: array<f32>;

@compute @workgroup_size(64)
fn accum(@builtin(global_invocation_id) tid: vec3u) {
    let i = tid.x;
    if i >= arrayLength(&shaded) { return; }
    let size = params.size;
    let xy = vec2i(i32(i % size.x),i32(i / size.x));
    var color = vec4f(0.0);
    var total = 0.0;
    if params.first == 0u {
        color = sum[i];
        total = weight[i];
    }
    for (var j = 0u; j < params.taps; j++) {
        let tap = taps[j];
        let p = vec2u(clamp(xy+tap.offset,vec2i(0),vec2i(size)-vec2i(1)));
        var c = shaded[p.y*size.x+p.x];
        var w = tap.weight;
        if params.mode == 1u {
            let luma = c.r + 2.0*c.g + c.b;
            w /= 4.0 + luma * params.exposure;
            total += w;
        } else if params.mode >= 2u {
            c = vec4f(log2(1.0 + clamp(c.rgb,vec3f(0.0),vec3f(1e10))),c.a);
        }
        color += c*w;
    }
    sum[i] = color;
    weight[i] = total;
}

@compute @workgroup_size(64)
fn finish(@builtin(global_invocation_id) tid: vec3u) {
    let i = tid.x;
    if i >= arrayLength(&shaded) { return; }
    var color = sum[i];
    if params.mode == 1u {
        color *= 1.0 / weight[i];
    } else {
        color *= params.scale;
        if params.mode == 2u {
            color = vec4f(exp2(color.rgb)-1.0,select(color.a,1.0,color.a > 0.999));
        }
    }
    shaded[i] = color;
}
"#;

fn upload(gpu: &GpuContext, label: &str, bytes: &[u8]) -> Buffer {
    gpu.device.create_buffer_init(&wgpu::util::BufferInitDescriptor { label: Some(label), contents: bytes, usage: Usage::STORAGE })
}

const SHADER: &str = concat!(r#"
struct Surface { view: vec3f, material: u32, normal: vec3f, depth: f32 }
struct Material { diffuse: vec4f, specular: vec4f, emission: vec4f, transmission: vec4f, translucent: vec4f }
struct Light { position: vec4f, direction: vec4f, power: vec4f, auxiliary: vec4f, parameters: array<vec4f, 6> }
struct Settings { background: vec4f, probe: vec4f, mode: u32, specular: u32, light_count: u32, orthographic: u32, shadow_words: u32, matcap_width: u32, matcap_height: u32, matcap_flipped: u32, per_pixel_material: u32, uniform_angles: u32 }
@group(0) @binding(0) var<storage, read> surfaces: array<Surface>;
@group(0) @binding(1) var<storage, read> materials: array<Material>;
@group(0) @binding(2) var<storage, read> lights: array<Light>;
@group(0) @binding(3) var<storage, read> options: Settings;
@group(0) @binding(4) var<storage, read_write> film: array<vec4f>;
@group(0) @binding(5) var<storage, read> shadow: array<u32>;
@group(0) @binding(6) var<storage, read> matcap_pixels: array<vec4f>;

fn normal(v: vec3f) -> vec3f {
    let len = dot(v, v);
    if len > 0.0 { return v * inverseSqrt(len); }
    return vec3f(0.0);
}
fn wrapped(nl: f32, w: f32) -> f32 {
    let square = (1.0 + w) * (1.0 + w);
    return clamp((nl + w) * bitcast<f32>(0x7eef370bu - bitcast<u32>(square)), 0.0, 1.0);
}
fn gbuffer_normal(n: vec3f) -> vec3f {
    let p = sqrt(n.z * 8.0 + 8.0);
    if p == 0.0 { return n; }
    let encoded = clamp(n.xy / p + 0.5, vec2f(0.0), vec2f(1.0));
    let f = unpack2x16float(pack2x16float(encoded)) * 4.0 - 2.0;
    let d = dot(f, f);
    return vec3f(f * sqrt(max(1.0 - d * 0.25, 0.0)), 1.0 - d * 0.5);
}
fn studio(m: Material, n: vec3f, v: vec3f) -> vec3f {
    var diffuse = options.probe.xyz;
    var spec = options.probe.xyz;
    var f0 = vec3f(0.0);
    let r = n * (2.0 * dot(n, v)) - v;
    let rough = m.specular.w;
    if options.specular != 0u {
        f0 = mix(m.specular.xyz, vec3f(1.0), exp2(-8.35 * clamp(dot(n, v), 0.0, 1.0)) * (1.0 - rough));
    }
    for (var i = 0u; i < options.light_count; i++) {
        let light = lights[i];
        let l = light.direction.xyz;
        let nl = dot(n, l);
        let w = light.direction.w;
        diffuse += light.power.xyz * wrapped(nl, w);
        if options.specular != 0u {
            let h = normal(l + v);
            let shine = exp2(10.0 * (1.0 - rough) * (1.0 - w) + 1.0);
            let blinn = pow(clamp(dot(n, h), 0.0, 1.0), shine) * clamp(nl, 0.0, 1.0) * (shine * 0.125 + 1.0);
            let env = wrapped(dot(l, r), w + (1.0 - w) * rough);
            spec += light.auxiliary.xyz * mix(blinn, env, w * w);
        }
    }
    let base = select(m.emission.xyz, m.diffuse.xyz, options.specular != 0u);
    return diffuse * base * (1.0 - dot(f0, vec3f(0.33333))) + spec * f0;
}
fn matcap_texel(p: vec2u, base: vec3f) -> vec3f {
    let i = 2u * (p.y * options.matcap_width + p.x);
    return matcap_pixels[i].xyz * base + select(vec3f(0.0), matcap_pixels[i + 1u].xyz, options.specular != 0u);
}
fn matcap(m: Material, n: vec3f, v: vec3f) -> vec3f {
    let inv = 1.0 / (1.0 + v.z);
    let c = -v.x * v.y * inv;
    let u = dot(n, vec3f(1.0 - v.x * v.x * inv, c, -v.x));
    let t = dot(n, vec3f(c, 1.0 - v.y * v.y * inv, -v.y));
    let uv = vec2f(select(u, -u, options.matcap_flipped != 0u), -t) * 0.496 + 0.5;
    let size = vec2u(options.matcap_width, options.matcap_height);
    let pixel = clamp(uv * vec2f(size) - 0.5, vec2f(0.0), vec2f(size) - 1.0);
    let lo = vec2u(floor(pixel));
    let hi = min(lo + 1u, size - 1u);
    let f = fract(pixel);
    let base = m.emission.xyz;
    let upper = mix(matcap_texel(lo, base), matcap_texel(vec2u(hi.x, lo.y), base), f.x);
    let lower = mix(matcap_texel(vec2u(lo.x, hi.y), base), matcap_texel(hi, base), f.x);
    return mix(upper, lower, f.y);
}
fn incident(light: Light, point: vec3f) -> vec4f {
    let kind = u32(light.position.w);
    if kind == 2u { return vec4f(light.direction.xyz, 1.0); }
    let delta = light.position.xyz - point;
    let d2 = dot(delta, delta);
    if d2 <= 1.17549435e-38 { return vec4f(0.0); }
    let d = sqrt(d2);
    let l = delta / d;
    let radius = light.direction.w;
    let f = d2 + radius * radius;
    let falloff = 2.0 / (f + d * sqrt(f));
    let axis = dot(light.direction.xyz, l);
    var angular = 1.0;
    if kind == 3u {
        if light.auxiliary.w <= 0.0 { angular = select(0.0, 1.0, axis >= light.power.w); }
        else {
            let x = clamp((axis - light.power.w) / light.auxiliary.w, 0.0, 1.0);
            angular = x * x * (3.0 - 2.0 * x);
        }
    } else if kind == 4u { angular = max(0.0, axis); }
    return vec4f(l, falloff * angular);
}
"#, include_str!("gpu_ltc.wgsl"), r#"

fn surface_light(m: Material, n: vec3f, v: vec3f, p: vec3f, pixel: u32) -> vec3f {
    let diffuse = m.diffuse.xyz;
    let glossy = m.specular.xyz;
    var value = m.emission.xyz + options.probe.xyz * (diffuse + glossy);
    if !any(diffuse != vec3f(0.0)) && !any(glossy != vec3f(0.0)) { return value; }
    for (var i = 0u; i < options.light_count; i++) {
        if options.shadow_words != 0u && (shadow[pixel * options.shadow_words + i / 32u] & (1u << (i % 32u))) != 0u { continue; }
        value += ltc_reflected(lights[i], p, n, v, diffuse, glossy, m.specular.w);
    }
    return value;
}

fn angular_lut(begin: u32, row: u32) -> vec4f {
    let record = materials[begin+1u+row/5u];
    switch row%5u {
        case 0u: { return record.diffuse; }
        case 1u: { return record.specular; }
        case 2u: { return record.emission; }
        case 3u: { return record.transmission; }
        default: { return record.translucent; }
    }
}
fn opaque_principled(begin: u32, cosine: f32) -> Material {
    let p = materials[begin];
    let x = sqrt(1.0-clamp(cosine,0.0,1.0))*63.0;
    let lo = u32(x);
    let lut = mix(angular_lut(begin,lo),angular_lut(begin,min(lo+1u,63u)),fract(x));
    let metallic = p.diffuse.w;
    let multi = p.translucent.y != 0.0;
    var reflection = vec3f(0.0);
    if metallic > 0.0 {
        let metal_f0 = min(p.diffuse.xyz,vec3f(1.0));
        var single = metal_f0*lut.x+lut.y;
        if multi {
            let average = metal_f0+(vec3f(1.0)-metal_f0)/21.0;
            single /= vec3f(1.0)-(1.0-lut.x-lut.y)*average;
        }
        reflection = (single-p.specular.xyz*lut.z)*metallic;
    }
    let f0 = p.transmission.xyz;
    let f90 = p.transmission.w;
    var reflectance = vec3f(0.0);
    if p.translucent.z != 0.0 {
        reflectance = f0*lut.x+f90*lut.y;
        if multi {
            let dielectric = p.translucent.x;
            let energy = dielectric*lut.x+lut.y+(1.0-dielectric)*lut.w;
            reflectance /= vec3f(1.0)-(1.0-energy)*(f0+(vec3f(f90)-f0)/21.0);
        }
    }
    let weight = 1.0-metallic;
    let diffuse = p.diffuse.xyz*(weight*max(0.0,1.0-max(reflectance.x,max(reflectance.y,reflectance.z))));
    return Material(vec4f(diffuse,1.0),vec4f(reflection+weight*reflectance,p.specular.w),p.emission,vec4f(0.0),vec4f(0.0));
}

@compute @workgroup_size(64)
fn main(@builtin(global_invocation_id) id: vec3u) {
    let i = id.x;
    if i >= arrayLength(&surfaces) { return; }
    let pixel = surfaces[i];
    var n = pixel.normal;
    if all(n == vec3f(0.0)) { film[i] = options.background; return; }
    let v = select(normal(-pixel.view), vec3f(0.0, 0.0, 1.0), options.orthographic != 0u);
    var material = materials[select(pixel.material, i, options.per_pixel_material != 0u)];
    if options.uniform_angles != 0u && material.transmission.x >= 1.0 {
        material = opaque_principled(u32(material.transmission.x),abs(dot(normal(n),v)));
    }
    if options.mode == 0u && dot(n, v) < 0.0 { n = -n; }
    var rgb: vec3f;
    if options.mode == 1u {
        if material.diffuse.w == 1.0 { n = gbuffer_normal(n); }
        rgb = studio(material, n, v);
    }
    else if options.mode == 2u { rgb = material.emission.xyz; }
    else if options.mode == 3u { rgb = matcap(material, n, v); }
    else { rgb = surface_light(material, n, v, pixel.view, i); }
    let alpha = material.diffuse.w;
    film[i] = vec4f(rgb, 1.0) * alpha + options.background * (1.0 - alpha);
}
"#);
