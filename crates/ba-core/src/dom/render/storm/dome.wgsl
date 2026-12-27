const PI = 3.141592653589793;
@group(0) @binding(0) var source_image: texture_2d<f32>;
@group(0) @binding(1) var source_cube: texture_cube<f32>;
@group(0) @binding(2) var destination: texture_storage_2d_array<rgba16float,write>;
@group(0) @binding(3) var linear_sampler: sampler;
@group(0) @binding(4) var<uniform> parameters: vec4f;

fn face_direction(pixel: vec3u, size: vec2u) -> vec3f {
    let p = (vec2f(pixel.xy)+vec2f(0.5))/vec2f(size)*2.-vec2f(1.);
    var direction: vec3f;
    switch pixel.z {
        case 0u: { direction = vec3f(1.,-p.y,-p.x); }
        case 1u: { direction = vec3f(-1.,-p.y,p.x); }
        case 2u: { direction = vec3f(p.x,1.,p.y); }
        case 3u: { direction = vec3f(p.x,-1.,-p.y); }
        case 4u: { direction = vec3f(p.x,-p.y,1.); }
        default: { direction = vec3f(-p.x,-p.y,-1.); }
    }
    return normalize(direction);
}
fn image_load(p: vec2i, size: vec2i) -> vec4f {
    let x = (p.x % size.x + size.x) % size.x;
    let v = textureLoad(source_image,vec2i(x,clamp(p.y,0,size.y-1)),0);
    if parameters.y==0. { return v; }
    let rgb = select(v.rgb/12.92,pow(max((v.rgb+0.055)/1.055,vec3f(0.)),vec3f(2.4)),v.rgb>vec3f(0.04045));
    return vec4f(rgb,v.a);
}
fn sample_image(uv: vec2f) -> vec4f {
    let size = vec2i(textureDimensions(source_image));
    let tex = uv*vec2f(size)-vec2f(0.5);
    let p = vec2i(floor(tex));
    let w = fract(tex);
    return mix(mix(image_load(p,size),image_load(p+vec2i(1,0),size),w.x),
        mix(image_load(p+vec2i(0,1),size),image_load(p+vec2i(1,1),size),w.x),w.y);
}
fn cube_sample(direction: vec3f, lod: f32) -> vec3f {
    let sampled = textureSampleLevel(source_cube,linear_sampler,direction,lod).rgb;
    return select(vec3f(0.),sampled,abs(sampled) <= vec3f(65504.));
}
@compute @workgroup_size(8,8) fn from_equirectangular(@builtin(global_invocation_id) pixel: vec3u) {
    let size = textureDimensions(destination);
    if any(pixel.xy >= size) { return; }
    let direction = face_direction(pixel,size);
    let uv = vec2f((atan2(direction.z,direction.x)+PI*0.5)/(2.*PI),acos(direction.y)/PI);
    textureStore(destination,vec2i(pixel.xy),i32(pixel.z),sample_image(uv));
}
@compute @workgroup_size(8,8) fn downsample(@builtin(global_invocation_id) pixel: vec3u) {
    let size = textureDimensions(destination);
    if any(pixel.xy >= size) { return; }
    let direction = face_direction(pixel,size);
    textureStore(destination,vec2i(pixel.xy),i32(pixel.z),vec4f(cube_sample(direction,0.),1.));
}
@compute @workgroup_size(8,8) fn diffuse_irradiance(@builtin(global_invocation_id) pixel: vec3u) {
    let size = textureDimensions(destination);
    if any(pixel.xy >= size) { return; }
    let n = face_direction(pixel,size);
    let up = select(vec3f(0.,1.,0.),vec3f(0.,0.,1.),pixel.z==2u || pixel.z==3u);
    let right = normalize(cross(up,n));
    let north = cross(n,right);
    let delta_phi = (2.*PI)/180.;
    let delta_theta = (0.5*PI)/64.;
    let lod = ceil(log2(4.*f32(textureDimensions(source_cube).x)*delta_phi/(2.*PI))+2.);
    var rgb = vec3f(0.);
    for (var i=0u; i<180u; i++) {
        let phi = f32(i)*delta_phi;
        let direction = cos(phi)*right+sin(phi)*north;
        for (var j=0u; j<64u; j++) {
            let theta = f32(j)*delta_theta;
            let cos_theta = cos(theta);
            let sin_theta = sin(theta);
            rgb += cube_sample(n*cos_theta+direction*sin_theta,lod)*(cos_theta*sin_theta);
        }
    }
    textureStore(destination,vec2i(pixel.xy),i32(pixel.z),vec4f((PI/(180.*64.))*rgb,1.));
}
@compute @workgroup_size(8,8) fn specular_prefilter(@builtin(global_invocation_id) pixel: vec3u) {
    let size = textureDimensions(destination);
    if any(pixel.xy >= size) { return; }
    let n = face_direction(pixel,size);
    let roughness = parameters.x;
    if roughness == 0. {
        textureStore(destination,vec2i(pixel.xy),i32(pixel.z),vec4f(cube_sample(n,0.),1.));
        return;
    }
    let up = select(vec3f(1.,0.,0.),vec3f(0.,0.,1.),abs(n.z)<0.999);
    let tangent = normalize(cross(up,n));
    let bitangent = normalize(cross(n,tangent));
    let a = roughness*roughness;
    let a2 = a*a;
    let width = f32(textureDimensions(source_cube).x);
    let texel_omega = 4.*PI/(6.*width*width);
    var color = vec3f(0.);
    var weight = 0.;
    for (var i=0u; i<1024u; i++) {
        let phi = (2.*PI)*(f32(i)/1024.);
        let radical = f32(reverseBits(i))*2.3283064365386963e-10;
        let cos_theta = min(1.,sqrt((1.-radical)/(1.+(a2-1.)*radical)));
        let sin_theta = sqrt(1.-cos_theta*cos_theta);
        let h = normalize(sin_theta*(cos(phi)*tangent+sin(phi)*bitangent)+cos_theta*n);
        let nh = clamp(dot(n,h),0.,1.);
        let l = 2.*nh*h-n;
        let nl = clamp(dot(n,l),0.,1.);
        if nl > 0. {
            let d = (nh*nh)*(a2-1.)+1.;
            let pdf = (a2/(PI*d*d))*0.25+0.0001;
            let sample_omega = 1./(1024.*pdf);
            let lod = max(0.5*log2(sample_omega/texel_omega)+1.,0.);
            color += cube_sample(l,lod)*nl;
            weight += nl;
        }
    }
    textureStore(destination,vec2i(pixel.xy),i32(pixel.z),vec4f(color/weight,1.));
}
