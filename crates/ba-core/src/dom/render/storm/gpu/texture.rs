use super::super::material::{Image, Library, unorm_byte};
use std::num::NonZeroU32;
use wgpu as w;

pub(super) struct ImageLayout {
    pub layout: w::BindGroupLayout,
    samplers: [w::Sampler; 8],
    dummy: w::TextureView,
}

pub(super) fn binding_count(device: &w::Device, library: &Library<'_>) -> Option<NonZeroU32> {
    let features = device.features();
    if !features.contains(w::Features::TEXTURE_BINDING_ARRAY
        | w::Features::SAMPLED_TEXTURE_AND_STORAGE_BUFFER_ARRAY_NON_UNIFORM_INDEXING
        | w::Features::ADDRESS_MODE_CLAMP_TO_BORDER) {
        return None;
    }
    let limits = device.limits();
    let images = &library.images;
    let count = NonZeroU32::new(u32::try_from(images.len()).ok()?)?;
    let max_count = limits.max_binding_array_elements_per_shader_stage.min(limits.max_sampled_textures_per_shader_stage.saturating_sub(2));
    if count.get() > max_count || limits.max_samplers_per_shader_stage < 9 {
        return None;
    }
    let mut material = images.iter().copied().filter(|image| image.is_material()).peekable();
    material.peek()?;
    let float_filtering = features.contains(w::Features::FLOAT32_FILTERABLE);
    if !material.all(|image| image.width.max(image.height) <= limits.max_texture_dimension_2d
        && (image.is_unorm8() || float_filtering)) { return None; }
    NonZeroU32::new(count.get().checked_next_power_of_two().unwrap_or(max_count).min(max_count))
}

impl ImageLayout {
    pub fn new(device: &w::Device, count: NonZeroU32) -> Self {
        let samplers = std::array::from_fn(|i| {
            let address = [w::AddressMode::Repeat, w::AddressMode::ClampToEdge,
                w::AddressMode::ClampToBorder, w::AddressMode::MirrorRepeat][i / 2];
            let nearest = i % 2 == 1;
            device.create_sampler(&w::SamplerDescriptor {
                label: Some("Storm material image sampler"),
                address_mode_u: address,
                address_mode_v: address,
                mag_filter: w::FilterMode::Linear,
                min_filter: if nearest { w::FilterMode::Nearest } else { w::FilterMode::Linear },
                mipmap_filter: if nearest { w::MipmapFilterMode::Nearest } else { w::MipmapFilterMode::Linear },
                anisotropy_clamp: if nearest { 1 } else { 16 },
                border_color: (address == w::AddressMode::ClampToBorder).then_some(w::SamplerBorderColor::TransparentBlack),
                ..Default::default()
            })
        });
        let entries = std::array::from_fn::<_, 9, _>(|i| w::BindGroupLayoutEntry {
            binding: i as u32,
            visibility: w::ShaderStages::FRAGMENT,
            ty: if i == 0 {
                w::BindingType::Texture { sample_type: w::TextureSampleType::Float { filterable: true },
                    view_dimension: w::TextureViewDimension::D2, multisampled: false }
            } else { w::BindingType::Sampler(w::SamplerBindingType::Filtering) },
            count: (i == 0).then_some(count),
        });
        let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("Storm material image layout"), entries: &entries,
        });
        let dummy = device.create_texture(&w::TextureDescriptor {
            label: Some("Storm unused material image"),
            size: w::Extent3d { width: 1, height: 1, depth_or_array_layers: 1 },
            mip_level_count: 1, sample_count: 1, dimension: w::TextureDimension::D2,
            format: w::TextureFormat::Rgba8Unorm, usage: w::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        }).create_view(&Default::default());
        Self { layout, samplers, dummy }
    }

    pub fn bind(&self, device: &w::Device, queue: &w::Queue, library: &Library<'_>, capacity: NonZeroU32) -> w::BindGroup {
        let mut bytes = Vec::new();
        let views: Vec<_> = library.images.iter().map(|&image| {
            if image.is_material() { upload_image(device, queue, image, &library.texels, &mut bytes) }
            else { self.dummy.clone() }
        }).collect();
        let mut resources = Vec::with_capacity(capacity.get() as usize);
        resources.extend(views.iter());
        resources.resize(capacity.get() as usize, &self.dummy);
        let entries = std::array::from_fn::<_, 9, _>(|i| w::BindGroupEntry {
            binding: i as u32,
            resource: if i == 0 { w::BindingResource::TextureViewArray(&resources) }
                else { w::BindingResource::Sampler(&self.samplers[i - 1]) },
        });
        device.create_bind_group(&w::BindGroupDescriptor {
            label: Some("Storm material images"), layout: &self.layout, entries: &entries,
        })
    }
}

fn upload_image(device: &w::Device, queue: &w::Queue, image: Image, texels: &[[f32; 4]], bytes: &mut Vec<[u8; 4]>) -> w::TextureView {
    let mut size = w::Extent3d { width: image.width, height: image.height, depth_or_array_layers: 1 };
    let byte = image.is_unorm8();
    let texture = device.create_texture(&w::TextureDescriptor {
        label: Some("Storm material image"), size, mip_level_count: image.levels,
        sample_count: 1, dimension: w::TextureDimension::D2,
        format: if byte { w::TextureFormat::Rgba8Unorm } else { w::TextureFormat::Rgba32Float },
        usage: w::TextureUsages::COPY_DST | w::TextureUsages::TEXTURE_BINDING, view_formats: &[],
    });
    let mut offset = image.offset as usize;
    for mip_level in 0..image.levels {
        let end = offset + size.width as usize * size.height as usize;
        let pixels = &texels[offset..end];
        let (data, stride) = if byte {
            bytes.clear();
            bytes.extend(pixels.iter().map(|&pixel| pixel.map(unorm_byte)));
            (bytemuck::cast_slice(bytes.as_slice()), 4)
        } else { (bytemuck::cast_slice(pixels), 16) };
        queue.write_texture(w::TexelCopyTextureInfo { texture: &texture, mip_level,
            origin: w::Origin3d::ZERO, aspect: w::TextureAspect::All }, data,
            w::TexelCopyBufferLayout { offset: 0, bytes_per_row: Some(size.width * stride), rows_per_image: None }, size);
        offset = end;
        size.width = (size.width / 2).max(1);
        size.height = (size.height / 2).max(1);
    }
    texture.create_view(&Default::default())
}
