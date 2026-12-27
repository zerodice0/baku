// Linked with the shared Surface, Light, normal, and incident definitions.
struct ShadowParams {
    world: mat4x4f,
    jitter: vec4f,
    nodes: vec4u,
}
@group(1) @binding(0) var<storage,read> geometry: array<vec4u>;
@group(1) @binding(1) var<storage,read> shadow_params: ShadowParams;
@group(1) @binding(2) var<storage,read_write> visibility: array<u32>;

fn shadow_box(lo: vec3f, hi: vec3f, p: vec3f, ray: vec3f, inverse: vec3f, limit: f32) -> bool {
    var enter = 0.0;
    var exit = limit;
    for (var k = 0u; k < 3u; k++) {
        if ray[k] == 0.0 {
            if p[k] < lo[k] || p[k] > hi[k] { return false; }
        } else {
            let a = (lo[k]-p[k])*inverse[k];
            let b = (hi[k]-p[k])*inverse[k];
            enter = max(enter,min(a,b));
            exit = min(exit,max(a,b));
        }
    }
    return enter <= exit;
}

fn shadow_triangle(p: vec3f, ray: vec3f, limit: f32, index: u32) -> bool {
    let begin = 2u*shadow_params.nodes.x+3u*index;
    let a = bitcast<vec3f>(geometry[begin].xyz);
    let e1 = bitcast<vec3f>(geometry[begin+1u].xyz);
    let e2 = bitcast<vec3f>(geometry[begin+2u].xyz);
    let h = cross(ray,e2);
    let det = dot(e1,h);
    if det == 0.0 || det*det <= 1e-30*dot(e1,e1)*dot(e2,e2) { return false; }
    let s = p-a;
    let q = cross(s,e1);
    let signum = sign(det);
    let u = dot(s,h)*signum;
    let v = dot(ray,q)*signum;
    let t = dot(e2,q)*signum;
    return u>=0.0 && v>=0.0 && u+v<=abs(det) && t>=0.0 && t/abs(det)<limit;
}

fn shadow_blocked(p: vec3f, ray: vec3f, limit: f32) -> bool {
    let inverse = vec3f(1.0)/ray;
    var i = 0u;
    loop {
        if i>=shadow_params.nodes.x { break; }
        let lo = geometry[2u*i];
        let hi = geometry[2u*i+1u];
        if !shadow_box(bitcast<vec3f>(lo.xyz),bitcast<vec3f>(hi.xyz),p,ray,inverse,limit) {
            i = hi.w;
            continue;
        }
        let count = lo.w>>28u;
        if count != 0u {
            let begin = lo.w&0x0fffffffu;
            for (var j=0u; j<count; j++) {
                if shadow_triangle(p,ray,limit,begin+j) { return true; }
            }
            i = hi.w;
        } else { i++; }
    }
    return false;
}

fn shadow_emitter_offset(n: vec3f, radius: f32) -> vec3f {
    let signum = bitcast<f32>((bitcast<u32>(n.z)&0x80000000u)|0x3f800000u);
    let a = -1.0/(signum+n.z);
    let b = n.x*n.y*a;
    let x = vec3f(1.0+signum*n.x*n.x*a,signum*b,-signum*n.x);
    let y = vec3f(b,signum+n.y*n.y*a,-n.y);
    return (x*shadow_params.jitter.y+y*shadow_params.jitter.x)*(shadow_params.jitter.z*radius);
}

@compute @workgroup_size(64)
fn render_shadows(@builtin(global_invocation_id) id: vec3u) {
    let i = id.x;
    if i>=arrayLength(&surfaces) { return; }
    let surface = surfaces[i];
    let p = surface.view;
    let view = select(-p,vec3f(0.0,0.0,1.0),options.orthographic!=0u);
    let n = select(surface.normal,-surface.normal,dot(surface.normal,view)<0.0);
    let epsilon = (1.0+max(abs(p.x),max(abs(p.y),abs(p.z))))/16384.0;
    let origin = (shadow_params.world*vec4f(p+n*epsilon,1.0)).xyz;
    for (var word=0u; word<options.shadow_words; word++) {
        var bits = 0u;
        if any(n!=vec3f(0.0)) {
            let end = min(word*32u+32u,options.light_count);
            for (var j=word*32u; j<end; j++) {
                let light = lights[j];
                if light.auxiliary.x==0.0 { continue; }
                let incoming = incident(light,p);
                if incoming.w==0.0 || dot(n,incoming.xyz)<=0.0 { continue; }
                let kind = u32(light.position.w);
                let emitter = select(incoming.xyz,light.direction.xyz,kind==4u);
                let offset = shadow_emitter_offset(emitter,light.auxiliary.y);
                let sample_ray = select(light.position.xyz-p,incoming.xyz,kind==2u)+offset;
                let ray_length = length(sample_ray);
                if ray_length<=epsilon { continue; }
                let ray = sample_ray/ray_length;
                let limit = select(ray_length-epsilon,3.402823e38,kind==2u);
                if dot(n,ray)<=0.0 || shadow_blocked(origin,(shadow_params.world*vec4f(ray,0.0)).xyz,limit) {
                    bits |= 1u<<(j%32u);
                }
            }
        }
        visibility[i*options.shadow_words+word] = bits;
    }
}
