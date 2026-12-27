const PI = 3.141592653589793;
const EPS = 0.000001;

struct Frame {
    projection: mat4x4<f32>,
    inverse: mat4x4<f32>,
    eye: vec4f,
    view: vec4f,
    irradiance: vec4f,
    dome: vec4f,
    options: vec4u,
    clipping: array<vec4f, 6>,
}
struct Light { position: vec4f, direction: vec4f, diffuse: vec4f, specular: vec4f }
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<storage, read> lights: array<Light>;

fn unit(v: vec3f) -> vec3f { return v * inverseSqrt(max(dot(v, v), 1e-30)); }
