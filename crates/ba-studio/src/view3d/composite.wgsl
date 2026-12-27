struct View {
    vp: mat4x4<f32>, inverse: mat4x4<f32>, preview: mat4x4<f32>,
    eye: vec4<f32>, pixel_grid: vec4<f32>, flags: vec4<u32>, style: vec4<f32>, view_axes: mat3x3<f32>,
};
@group(0) @binding(0) var image: texture_2d<f32>;
@group(0) @binding(1) var selection: texture_2d<u32>;
@group(0) @binding(2) var<uniform> view: View;
struct Instance {
    world:mat4x4<f32>,
    color:vec4<f32>,
    state:vec4<u32>,
};
@group(0) @binding(3) var<storage,read> instances:array<Instance>;
const ID_MASK=0x7fffffffu;
const SELECTED=0x80000000u;
const NO_OUTLINE=4u;

fn id_selected(id:u32) -> bool {
    if id==0u || id>arrayLength(&instances) {return false;}
    let state=instances[id-1u].state;
    return (state.x&SELECTED)!=0u && (state.w&NO_OUTLINE)==0u;
}

struct Screen {
    @builtin(position) position: vec4<f32>,
    @location(0) uv: vec2<f32>,
};
@vertex fn screen_vertex(@builtin(vertex_index) index: u32) -> Screen {
    let p = array<vec2<f32>, 3>(vec2(-1.0,-1.0), vec2(3.0,-1.0), vec2(-1.0,3.0))[index];
    return Screen(vec4(p, 0.0, 1.0), p * vec2(0.5, -0.5) + 0.5);
}
fn composite(uv: vec2<f32>) -> vec4<f32> {
    let size = vec2<i32>(textureDimensions(image));
    let p = clamp(vec2<i32>(uv * vec2<f32>(size)), vec2(0), size - 1);
    if (view.flags.y & 16u) != 0u {
        let center = textureLoad(selection, p, 0).x&ID_MASK;
        let selected = id_selected(center);
        for (var i = 0u; i < 4u; i += 1u) {
            let offset = array<vec2<i32>, 4>(vec2(1,0),vec2(-1,0),vec2(0,1),vec2(0,-1))[i];
            let adjacent = clamp(p + offset, vec2(0), size - 1);
            let id = textureLoad(selection, adjacent, 0).x&ID_MASK;
            if center != id && (selected || id_selected(id)) { return vec4(1.0, 0.54, 0.18, 1.0); }
        }
    }
    return textureLoad(image, p, 0);
}
@fragment fn composite_gamma(in: Screen) -> @location(0) vec4<f32> { return composite(in.uv); }
@fragment fn composite_linear(in: Screen) -> @location(0) vec4<f32> {
    let color = composite(in.uv);
    let srgb = color.rgb / max(color.a, 1e-6);
    let linear = select(srgb / 12.92, pow((srgb + 0.055) / 1.055, vec3(2.4)), srgb > vec3(0.04045));
    return vec4(linear * color.a, color.a);
}
