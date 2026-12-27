struct View {
    center: vec2<f32>,
    scale: vec2<f32>,
    texel: vec2<f32>,
    _pad: vec2<f32>,
};
@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(1) var glyphs: texture_2d<f32>;
@group(0) @binding(2) var glyph_sampler: sampler;

struct Raster {
    @builtin(position) position: vec4<f32>,
    @location(0) xy: vec2<f32>,
    @location(1) uv: vec2<f32>,
    @location(2) color: vec4<f32>,
    @location(3) @interpolate(flat) clip: vec4<f32>,
};

@vertex fn vertex(@location(0) xy: vec2<f32>, @location(1) uv: vec2<f32>,
                  @location(2) clip: vec4<f32>, @location(3) color: vec4<f32>) -> Raster {
    return Raster(vec4<f32>((xy - view.center) * view.scale, 0., 1.), xy, uv * view.texel, color, clip);
}

fn color_at(v: Raster) -> vec4<f32> {
    let color = v.color * textureSample(glyphs, glyph_sampler, v.uv);
    if any(v.xy < v.clip.xy) || any(v.xy > v.clip.zw) { discard; }
    return color;
}

@fragment fn fragment_gamma(v: Raster) -> @location(0) vec4<f32> { return color_at(v); }

@fragment fn fragment_srgb(v: Raster) -> @location(0) vec4<f32> {
    let c = color_at(v);
    let rgb = select(pow((c.rgb + 0.055) / 1.055, vec3<f32>(2.4)), c.rgb / 12.92, c.rgb < vec3<f32>(0.04045));
    return vec4<f32>(rgb, c.a);
}
