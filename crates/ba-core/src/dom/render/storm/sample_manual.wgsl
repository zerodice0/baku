fn surface_sample(id: u32, image: Image, uv: SampleUV) -> vec4f {
    let flags = id >> 28u;
    let ext = (flags >> 1u) & 3u;
    let size = vec2f(f32(image.width), f32(image.height));
    let x = uv.dx * size;
    let y = uv.dy * size;
    let lod = 0.5 * log2(max(dot(x,x),dot(y,y)));
    let level = clamp(lod, 0., f32(image.levels - 1u));
    if (flags & 1u) != 0u {
        return filtered_texel(image_level(image,u32(round(level))),uv.point,ext,lod > 0.5);
    }
    let a = image_level(image,u32(level));
    let v = filtered_texel(a,uv.point,ext,false);
    if fract(level) == 0. { return v; }
    return mix(v,filtered_texel(image_level(a,1u),uv.point,ext,false),fract(level));
}
