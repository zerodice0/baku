@group(1) @binding(0) var material_images: binding_array<texture_2d<f32>>;
@group(1) @binding(1) var repeat_linear: sampler;
@group(1) @binding(2) var repeat_nearest: sampler;
@group(1) @binding(3) var edge_linear: sampler;
@group(1) @binding(4) var edge_nearest: sampler;
@group(1) @binding(5) var border_linear: sampler;
@group(1) @binding(6) var border_nearest: sampler;
@group(1) @binding(7) var mirror_linear: sampler;
@group(1) @binding(8) var mirror_nearest: sampler;

fn surface_sample(id: u32, image: Image, uv: SampleUV) -> vec4f {
    let i = id & 0x0fffffffu;
    switch (id >> 28u) & 7u {
        case 0u: { return textureSampleGrad(material_images[i],repeat_linear,uv.point,uv.dx,uv.dy); }
        case 1u: { return textureSampleGrad(material_images[i],repeat_nearest,uv.point,uv.dx,uv.dy); }
        case 2u: { return textureSampleGrad(material_images[i],edge_linear,uv.point,uv.dx,uv.dy); }
        case 3u: { return textureSampleGrad(material_images[i],edge_nearest,uv.point,uv.dx,uv.dy); }
        case 4u: { return textureSampleGrad(material_images[i],border_linear,uv.point,uv.dx,uv.dy); }
        case 5u: { return textureSampleGrad(material_images[i],border_nearest,uv.point,uv.dx,uv.dy); }
        case 6u: { return textureSampleGrad(material_images[i],mirror_linear,uv.point,uv.dx,uv.dy); }
        default: { return textureSampleGrad(material_images[i],mirror_nearest,uv.point,uv.dx,uv.dy); }
    }
}
