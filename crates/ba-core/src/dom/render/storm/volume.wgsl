struct Field {
    inverse: mat4x4<f32>,
    index_min: vec4f,
    index_max: vec4f,
    grid: vec4u,
}
struct Volume { density: Field, emission: Field, steps: vec4f }
@group(1) @binding(0) var<storage, read> volumes: array<Volume>;
@group(1) @binding(1) var<storage, read> voxels: array<f32>;
@group(1) @binding(2) var opaque_color: texture_2d<f32>;
@group(1) @binding(3) var opaque_depth: texture_depth_2d;
@group(1) @binding(4) var volume_color: texture_storage_2d<rgba32float, write>;
@group(1) @binding(5) var volume_depth: texture_storage_2d<r32float, write>;

const MAX_STEPS = 10000u;
const MIN_TRANSMITTANCE = 0.002;
const MIN_SCATTERING = 0.002;
const PHASE = 1. / (4. * PI);

fn field_interval(field: Field, origin: vec3f, direction: vec3f) -> vec2f {
    if field.grid.x == 0u { return vec2f(1., 0.); }
    let point = (field.inverse * vec4f(origin, 1.)).xyz;
    let delta = (field.inverse * vec4f(direction, 0.)).xyz;
    var near = 0.;
    var far = 3.402823466e38;
    for (var i = 0u; i < 3u; i++) {
        if delta[i] == 0. {
            if point[i] < field.index_min[i] || point[i] > field.index_max[i] { return vec2f(1., 0.); }
        } else {
            let a = (field.index_min[i] - point[i]) / delta[i];
            let b = (field.index_max[i] - point[i]) / delta[i];
            near = max(near, min(a, b));
            far = min(far, max(a, b));
        }
    }
    return vec2f(near, far);
}

fn field_value(field: Field, p: vec3i) -> f32 {
    if any(p < vec3i(0)) || any(p >= vec3i(field.grid.xyz)) { return 0.; }
    let i = vec3u(p);
    return voxels[field.grid.w + i.x + field.grid.x * (i.y + field.grid.y*i.z)];
}
fn field_sample(field: Field, world: vec3f) -> f32 {
    if field.grid.x == 0u { return 0.; }
    let extent = field.index_max.xyz - field.index_min.xyz;
    if any(extent <= vec3f(0.)) { return 0.; }
    let index = (field.inverse * vec4f(world, 1.)).xyz;
    // Map the proxy to the full normalized 3D texture, including its black border.
    let p = (index - field.index_min.xyz) / extent * vec3f(field.grid.xyz) - 0.5;
    let floor_p = floor(p);
    let t = p - floor_p;
    let a = vec3i(floor_p);
    let b = a + 1;
    let x0 = mix(field_value(field, a), field_value(field, vec3i(b.x,a.yz)), t.x);
    let x1 = mix(field_value(field, vec3i(a.x,b.y,a.z)), field_value(field, vec3i(b.xy,a.z)), t.x);
    let x2 = mix(field_value(field, vec3i(a.xy,b.z)), field_value(field, vec3i(b.x,a.y,b.z)), t.x);
    let x3 = mix(field_value(field, vec3i(a.x,b.yz)), field_value(field,b), t.x);
    return mix(mix(x0,x1,t.y), mix(x2,x3,t.y), t.z);
}

fn volume_irradiance(volume: Volume, point: vec3f) -> vec3f {
    var result = vec3f(0.);
    for (var i = 0u; i < frame.options.x; i++) {
        let light = lights[i];
        let d = light.position.xyz - point * light.position.w;
        let l = unit(d);
        if light.direction.w != 0. && dot(light.direction.xyz,l) < 0. { continue; }
        let attenuation = select(1., 1. / max(dot(d,d), EPS), light.position.w != 0.);
        var optical_depth = 0.;
        let step_size = volume.steps.y;
        if step_size > 0. {
            let t = field_interval(volume.density, point, l);
            let count = min(u32(max((t.y-t.x)/step_size,0.)), MAX_STEPS);
            for (var j = 1u; j < count; j++) {
                optical_depth += field_sample(volume.density, point + l * (f32(j) * step_size));
            }
            optical_depth *= step_size;
        }
        result += light.diffuse.rgb * (attenuation * exp(-optical_depth) * PHASE);
    }
    return result;
}

struct Contribution { color: vec3f, transmission: f32 }
fn volume_integrate(volume: Volume, eye: vec3f, direction: vec3f, interval: vec2f) -> Contribution {
    var result = Contribution(vec3f(0.), 1.);
    let step_size = volume.steps.x;
    let count = min(u32((interval.y - interval.x)/step_size),MAX_STEPS);
    for (var j = 1u; j < count; j++) {
        let from_eye = interval.x + f32(j)*step_size;
        let p = eye + direction * from_eye;
        let density = max(field_sample(volume.density,p),0.);
        let emission = field_sample(volume.emission,p);
        let scattering = density * 0.18;
        var source = vec3f(emission);
        if scattering * step_size >= MIN_SCATTERING { source += scattering * volume_irradiance(volume,p); }
        result.color += (step_size * result.transmission) * source;
        result.transmission *= exp(-density * step_size);
        if result.transmission < MIN_TRANSMITTANCE { break; }
    }
    return result;
}

fn unproject(xy: vec2f, depth: f32) -> vec3f {
    let point = frame.inverse * vec4f(xy,depth,1.);
    return point.xyz/point.w;
}
@compute @workgroup_size(8, 8) fn raymarch(@builtin(global_invocation_id) pixel: vec3u) {
    let size = textureDimensions(opaque_depth);
    if any(pixel.xy >= size) { return; }
    let texel_position = vec2i(pixel.xy);
    let xy = ((vec2f(pixel.xy) + 0.5) / vec2f(size) * 2. - 1.) * vec2f(1.,-1.);
    var depth = textureLoad(opaque_depth,texel_position,0);
    let opaque = textureLoad(opaque_color,texel_position,0);
    let near = unproject(xy,0.);
    let visible = unproject(xy,depth);
    let eye = select(near,frame.eye.xyz,frame.view.w > 0.);
    let direction = unit(visible-eye);
    let ray_begin = distance(eye,near);
    let ray_end = distance(eye,visible);
    var previous = vec2f(-1.,-1.);
    var rgb = vec3f(0.);
    var trans = 1.;
    for (var layer = 0u; layer < arrayLength(&volumes); layer++) {
        var chosen = arrayLength(&volumes);
        var hit = vec2f(ray_end,ray_end);
        for (var i = 0u; i < arrayLength(&volumes); i++) {
            let density = field_interval(volumes[i].density,eye,direction);
            let emission = field_interval(volumes[i].emission,eye,direction);
            var t = density;
            if emission.x < emission.y {
                if density.x < density.y { t = vec2f(min(t.x, emission.x), max(t.y, emission.y)); }
                else { t = emission; }
            }
            if t.x >= t.y { continue; }
            t = vec2f(max(t.x,ray_begin),min(t.y,ray_end));
            if t.x >= t.y || t.x < previous.x || (t.x == previous.x && f32(i) <= previous.y) || t.x >= hit.x { continue; }
            hit = t;
            chosen = i;
        }
        if chosen == arrayLength(&volumes) { break; }
        previous = vec2f(hit.x,f32(chosen));
        let contribution = volume_integrate(volumes[chosen],eye,direction,hit);
        // The volume proxy draws back faces; the depth AOV records the exit.
        let clip = frame.projection * vec4f(eye + direction*hit.y,1.);
        depth = min(depth,clamp(clip.z/clip.w,0.,1.));
        rgb += contribution.color * trans;
        trans *= contribution.transmission;
        if trans < MIN_TRANSMITTANCE { break; }
    }
    textureStore(volume_color,texel_position,vec4f(rgb + opaque.rgb*trans,1. - (1. - opaque.a)*trans));
    textureStore(volume_depth,texel_position,vec4f(depth,0.,0.,0.));
}
