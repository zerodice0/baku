use super::{Library, Usage, TextureFormat, TextureUsages, w};
use std::cell::{OnceCell, RefCell};
use w::util::DeviceExt;

const FORMAT: TextureFormat = TextureFormat::Rgba16Float;

#[derive(Clone)]
pub(super) struct Maps {
    pub irradiance: w::TextureView,
    pub prefilter: w::TextureView,
}

pub(super) struct Environment {
    compute: OnceCell<Compute>,
    cache: RefCell<Option<(Key, Maps)>>,
    empty_image: w::TextureView,
    empty_cube: w::TextureView,
    pub sampler: w::Sampler,
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) struct Key(blake3::Hash, [u32; 2], u32);

struct Compute {
    layout: w::BindGroupLayout,
    equirect: w::ComputePipeline,
    downsample: w::ComputePipeline,
    irradiance: w::ComputePipeline,
    prefilter: w::ComputePipeline,
}

fn cube(device: &w::Device, label: &str, width: u32, mips: u32) -> w::Texture {
    device.create_texture(&w::TextureDescriptor {
        label: Some(label), size: w::Extent3d { width,height:width,depth_or_array_layers:6 }, mip_level_count:mips,
        sample_count:1, dimension:w::TextureDimension::D2, format:FORMAT,
        usage:TextureUsages::TEXTURE_BINDING | TextureUsages::STORAGE_BINDING, view_formats:&[],
    })
}
fn sample_cube(texture: &w::Texture, first: u32, count: Option<u32>) -> w::TextureView {
    texture.create_view(&w::TextureViewDescriptor {
        dimension:Some(w::TextureViewDimension::Cube), usage:Some(TextureUsages::TEXTURE_BINDING),
        base_mip_level:first,mip_level_count:count, ..Default::default()
    })
}
fn write_cube(texture: &w::Texture, mip: u32) -> w::TextureView {
    texture.create_view(&w::TextureViewDescriptor {
        dimension:Some(w::TextureViewDimension::D2Array), usage:Some(TextureUsages::STORAGE_BINDING),
        base_mip_level:mip, mip_level_count:Some(1), ..Default::default()
    })
}

impl Compute {
    fn new(device: &w::Device) -> Self {
        let types = [
            w::BindingType::Texture { sample_type:w::TextureSampleType::Float { filterable:false }, view_dimension:w::TextureViewDimension::D2, multisampled:false },
            w::BindingType::Texture { sample_type:w::TextureSampleType::Float { filterable:true }, view_dimension:w::TextureViewDimension::Cube, multisampled:false },
            w::BindingType::StorageTexture { access:w::StorageTextureAccess::WriteOnly, format:FORMAT, view_dimension:w::TextureViewDimension::D2Array },
            w::BindingType::Sampler(w::SamplerBindingType::Filtering),
            w::BindingType::Buffer { ty:w::BufferBindingType::Uniform, has_dynamic_offset:false,min_binding_size:None },
        ];
        let entries = std::array::from_fn::<_,5,_>(|i| w::BindGroupLayoutEntry { binding:i as u32, visibility:w::ShaderStages::COMPUTE, ty:types[i], count:None });
        let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label:Some("Storm dome bindings"),entries:&entries });
        let state = device.create_pipeline_layout(&w::PipelineLayoutDescriptor { label:Some("Storm dome pipeline"), bind_group_layouts:&[Some(&layout)], immediate_size:0 });
        let shader = device.create_shader_module(w::ShaderModuleDescriptor { label:Some("Storm dome convolution"),source:w::ShaderSource::Wgsl(include_str!("../dome.wgsl").into()) });
        let pipeline = |entry| device.create_compute_pipeline(&w::ComputePipelineDescriptor {
            label:Some(entry),layout:Some(&state),module:&shader,entry_point:Some(entry),compilation_options:Default::default(),cache:None,
        });
        Self { layout,equirect:pipeline("from_equirectangular"),downsample:pipeline("downsample"),
            irradiance:pipeline("diffuse_irradiance"),prefilter:pipeline("specular_prefilter") }
    }
}

impl Environment {
    pub(super) fn new(device: &w::Device) -> Self {
        let dummy = device.create_texture(&w::TextureDescriptor {
            label:Some("Empty Storm dome image"), size:w::Extent3d { width:1,height:1,depth_or_array_layers:1 }, mip_level_count:1,
            sample_count:1,dimension:w::TextureDimension::D2,format:TextureFormat::Rgba32Float,usage:TextureUsages::TEXTURE_BINDING,view_formats:&[],
        });
        let empty_image = dummy.create_view(&Default::default());
        let empty_cube = sample_cube(&cube(device,"Empty Storm cube",1,1),0,None);
        let sampler = device.create_sampler(&w::SamplerDescriptor {
            label:Some("Storm dome sampler"), mag_filter:w::FilterMode::Linear,min_filter:w::FilterMode::Linear,
            mipmap_filter:w::MipmapFilterMode::Linear,..Default::default()
        });
        Self { compute:OnceCell::new(), cache:RefCell::default(),empty_image,empty_cube,sampler }
    }

    pub(super) fn prepare(&self, device: &w::Device, queue: &w::Queue, encoder: &mut w::CommandEncoder, material: &Library<'_>, id: u32) -> (Maps, Option<Key>) {
        if id == 0 { return (Maps { irradiance:self.empty_cube.clone(), prefilter:self.empty_cube.clone() },None); }
        let image = material.images[id as usize];
        let dimensions = [image.width,image.height];
        let size = w::Extent3d { width:image.width,height:image.height,depth_or_array_layers:1 };
        let count = image.width as usize * image.height as usize;
        let pixels = bytemuck::cast_slice(&material.texels[image.offset as usize..][..count]);
        let key = Key(blake3::hash(pixels),dimensions,image.srgb);
        if let Some((previous,result)) = self.cache.borrow().as_ref() && *previous == key {
            return (result.clone(),None);
        }
        let source = device.create_texture(&w::TextureDescriptor {
            label:Some("Storm lat-long dome"),size,mip_level_count:1,sample_count:1,dimension:w::TextureDimension::D2,format:TextureFormat::Rgba32Float,
            usage:TextureUsages::TEXTURE_BINDING | TextureUsages::COPY_DST,view_formats:&[],
        });
        queue.write_texture(source.as_image_copy(),pixels,w::TexelCopyBufferLayout { offset:0,bytes_per_row:Some(image.width*16),rows_per_image:Some(image.height) },size);
        let source_view = source.create_view(&Default::default());
        let nominal = (image.width/4).max(1);
        let mips = nominal.ilog2()+1;
        let radiance_size = nominal.next_multiple_of(8);
        let filtered_size = (radiance_size/2).next_multiple_of(8);
        let filtered_mips = mips.saturating_sub(1).max(1);
        let radiance = cube(device,"Storm environment",radiance_size,mips);
        let irradiance = cube(device,"Storm irradiance",filtered_size,1);
        let prefilter = cube(device,"Storm GGX prefilter",filtered_size,filtered_mips);
        let compute = self.compute.get_or_init(|| Compute::new(device));
        let mut pass = encoder.begin_compute_pass(&w::ComputePassDescriptor { label:Some("Storm dome lighting"),timestamp_writes:None });
        let mut dispatch = |pipeline:&w::ComputePipeline,input:&w::TextureView,cube:&w::TextureView,
                            output:&w::TextureView, size:u32,roughness:f32| {
            let uniform = device.create_buffer_init(&w::util::BufferInitDescriptor {
                label:Some("Storm dome level parameters"),contents:bytemuck::bytes_of(&[roughness,image.srgb as f32,0.,0.]),usage:Usage::UNIFORM,
            });
            let resources = [w::BindingResource::TextureView(input),w::BindingResource::TextureView(cube),
                w::BindingResource::TextureView(output),w::BindingResource::Sampler(&self.sampler),uniform.as_entire_binding()];
            let entries = std::array::from_fn::<_,5,_>(|i|w::BindGroupEntry { binding:i as u32,resource:resources[i].clone() });
            let group = device.create_bind_group(&w::BindGroupDescriptor { label:Some("Storm dome level"),layout:&compute.layout,entries:&entries });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0,&group,&[]);
            pass.dispatch_workgroups(size.div_ceil(8),size.div_ceil(8),6);
        };
        dispatch(&compute.equirect,&source_view,&self.empty_cube,&write_cube(&radiance,0),radiance_size,0.);
        for mip in 1..mips {
            dispatch(&compute.downsample,&self.empty_image,&sample_cube(&radiance,mip-1,Some(1)),
                &write_cube(&radiance,mip),(radiance_size>>mip).max(1),0.);
        }
        let view = sample_cube(&radiance,0,None);
        dispatch(&compute.irradiance,&self.empty_image,&view,&write_cube(&irradiance,0),filtered_size,0.);
        for mip in 0..filtered_mips {
            let roughness = if filtered_mips<=1 {0.} else {mip as f32/(filtered_mips-1) as f32};
            dispatch(&compute.prefilter,&self.empty_image,&view,&write_cube(&prefilter,mip),
                (filtered_size>>mip).max(1),roughness);
        }
        (Maps { irradiance:sample_cube(&irradiance,0,None),prefilter:sample_cube(&prefilter,0,None) },Some(key))
    }

    pub(super) fn remember(&self, key: Key, maps: Maps) {
        *self.cache.borrow_mut() = Some((key,maps));
    }
}
