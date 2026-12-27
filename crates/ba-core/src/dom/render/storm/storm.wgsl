diagnostic(off, derivative_uniformity);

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
struct Material {
    base: vec4f, specular: vec4f, emission: vec4f, pbr: vec4f,
    coat: vec4f, coat_tint: vec4f, tex_color: vec4u, tex_data: vec4u,
    closure: vec4u, contribution: vec4f,
    expressions: array<vec4u,4>,
}
struct Image { offset: u32, width: u32, height: u32, srgb: u32, levels: u32, format: u32 }
struct SampleUV { point: vec2f, dx: vec2f, dy: vec2f }
@group(0) @binding(0) var<uniform> frame: Frame;
@group(0) @binding(1) var<storage, read> lights: array<Light>;
@group(0) @binding(2) var<storage, read> materials: array<Material>;
@group(0) @binding(3) var<storage, read> images: array<Image>;
@group(0) @binding(4) var<storage, read> texels: array<vec4f>;
@group(0) @binding(5) var irradiance_map: texture_cube<f32>;
@group(0) @binding(6) var prefilter_map: texture_cube<f32>;
@group(0) @binding(7) var dome_sampler: sampler;

struct Varying {
    @builtin(position) clip: vec4f,
    @location(0) point: vec3f,
    @location(1) normal: vec3f,
    @location(2) uv: vec2f,
    @location(3) @interpolate(flat) index: u32,
}

@vertex fn vertex(@location(0) p: vec3f, @location(1) index: u32, @location(2) n: vec3f, @location(3) uv: vec2f) -> Varying {
    return Varying(frame.projection * vec4f(p, 1.), p, n, uv, index);
}

fn sq(x: f32) -> f32 { return x*x; }
fn unit(v: vec3f) -> vec3f { return v * inverseSqrt(max(dot(v, v), 1e-30)); }
fn period(x: i32, size: i32) -> i32 { return (x % size + size) % size; }
fn coord(x: i32, size: i32, extension: u32) -> i32 {
    if extension == 0u { return period(x, size); }
    if extension == 3u {
        let p = period(x, size*2);
        return min(p, size*2 - 1 - p);
    }
    return clamp(x, 0, size - 1);
}
fn texel(i: Image, point: vec2i, ext: u32) -> vec4f {
    let size = vec2i(i32(i.width), i32(i.height));
    if ext == 2u && (any(point < vec2i(0)) || any(point >= size)) { return vec4f(0.); }
    let x = u32(coord(point.x, size.x, ext));
    let y = u32(coord(point.y, size.y, ext));
    return texels[i.offset + x + i.width * y];
}
fn image_level(image: Image, level: u32) -> Image {
    var i = image;
    for (var n = 0u; n < level; n++) {
        i.offset += i.width*i.height;
        i.width = max(1u,i.width/2u);
        i.height = max(1u,i.height/2u);
    }
    return i;
}
fn filtered_texel(im: Image, uv: vec2f, ext: u32, nearest: bool) -> vec4f {
    let point = uv * vec2f(f32(im.width), f32(im.height));
    if nearest { return texel(im, vec2i(floor(point)), ext); }
    let corner = point - vec2f(0.5);
    let p = vec2i(floor(corner));
    let w = fract(corner);
    let row0 = mix(texel(im, p, ext), texel(im, p + vec2i(1, 0), ext), w.x);
    let row1 = mix(texel(im, p + vec2i(0, 1), ext), texel(im, p + vec2i(1, 1), ext), w.x);
    return mix(row0, row1, w.y);
}
fn decode_texel(image: Image, v: vec4f) -> vec4f {
    // MaterialX decodes color space after filtering encoded texture values.
    if image.srgb == 0u { return v; }
    let rgb = select(v.rgb/12.92,pow(max((v.rgb+0.055)/1.055,vec3f(0.)),vec3f(2.4)),v.rgb>vec3f(0.04045));
    return vec4f(rgb,v.a);
}
fn texture_value(id: u32, uv: SampleUV) -> vec4f {
    let image = images[id & 0x0fffffffu];
    return decode_texel(image, surface_sample(id, image, uv));
}
fn sample_color(id: u32, uv: SampleUV, fallback: vec3f) -> vec3f {
    if id == 0u { return fallback; }
    let value = texture_value(id, uv);
    return select(value.rgb, vec3f(value.a), id >= 0x80000000u);
}
fn sample_scalar(id: u32, uv: SampleUV, fallback: f32) -> f32 {
    if id == 0u { return fallback; }
    let value = texture_value(id, uv);
    if id >= 0x80000000u { return value.a; }
    return value.r;
}

fn dome_uv(v: vec3f) -> vec2f {
    return vec2f(0.5 - (atan2(v.y, v.x) + frame.dome.w) / (2. * PI), 1. - acos(clamp(v.z, -1., 1.)) / PI);
}
fn dome_direction(v: vec3f) -> vec3f {
    let s = sin(frame.dome.w);
    let c = cos(frame.dome.w);
    return vec3f(v.x*s+v.y*c,-v.z,v.x*c-v.y*s);
}
fn environment(v: vec3f, rough: f32, nv: f32) -> vec3f {
    if frame.options.y == 0u { return frame.irradiance.rgb; }
    let max_lod = f32(textureNumLevels(prefilter_map)-1u);
    let bias = mix(0., -1., nv)*sq(1.-rough);
    return textureSampleLevel(prefilter_map,dome_sampler,dome_direction(v),max_lod*rough+bias).rgb * frame.dome.rgb;
}
fn irradiance(n: vec3f) -> vec3f {
    // The constant dome's 64-ring cosine integral is stored in RGBA16F.
    if frame.options.y == 0u { return frame.irradiance.rgb*0.99951171875; }
    return textureSampleLevel(irradiance_map,dome_sampler,dome_direction(n),0.).rgb * frame.dome.rgb;
}

struct Screen { @builtin(position) clip: vec4f, @location(0) ndc: vec2f }
@vertex fn sky_vertex(@builtin(vertex_index) i: u32) -> Screen {
    let p = vec2f(f32((i << 1u) & 2u), f32(i & 2u)) * 2. - vec2f(1.);
    return Screen(vec4f(p, 1., 1.), p);
}
@fragment fn sky_color(in: Screen) -> @location(0) vec4f {
    let w = frame.inverse * vec4f(in.ndc, 1., 1.);
    let d = unit(w.xyz / w.w - frame.eye.xyz);
    let image = images[frame.options.y];
    return vec4f(decode_texel(image,filtered_texel(image,dome_uv(d),0u,false)).rgb*frame.dome.rgb,1.);
}

fn ggx_albedo(nv: f32, a: f32) -> vec2f {
    let n2 = nv*nv;
    let a2 = a*a;
    let r = vec4f(0.1003, 0.9345, 1., 1.) + vec4f(-0.6303, -2.323, -1.765, 0.2281)*nv
        + vec4f(9.748, 2.229, 8.263, 15.94)*a + vec4f(-2.038, -3.748, 11.53, -55.83)*(nv*a)
        + vec4f(29.34, 1.424, 28.96, 13.08)*n2 + vec4f(-8.245, -0.7684, -7.507, 41.26)*a2
        + vec4f(-26.44, 1.436, -36.11, 54.9)*(n2*a) + vec4f(19.99, 0.2913, 15.86, 300.2)*(nv*a2)
        + vec4f(-5.448, 0.6286, 33.37, -285.1)*(n2*a2);
    return clamp(r.xy / r.zw, vec2f(0.), vec2f(1.));
}
fn fresnel(c: f32, ior: f32) -> f32 {
    let g2 = ior*ior + c*c - 1.;
    if g2 < 0. { return 1.; }
    let g = sqrt(g2);
    return 0.5 * sq((g-c)/max(g+c, EPS)) * (1. + sq(((g+c)*c - 1.)/max((g-c)*c + 1., EPS)));
}
fn ggx_visibility(nl: f32, nv: f32, a: f32) -> f32 {
    let a2 = a*a;
    let l = sqrt(a2 + (1.-a2)*nl*nl);
    let v = sqrt(a2 + (1.-a2)*nv*nv);
    return (2.*nl*nv) / max(l*nv + v*nl, EPS);
}
fn ggx(nl: f32, nv: f32, nh: f32, a: f32) -> f32 {
    let a2 = a*a;
    let den = max((nh*nh) * (a2-1.) + 1., EPS);
    let d = a2 / (PI * den*den);
    let l = sqrt(a2 + (1.-a2)*nl*nl);
    let v = sqrt(a2 + (1.-a2)*nv*nv);
    return d * (0.5*nl) / (l*nv + v*nl);
}
fn oren_nayar(nv: f32, nl: f32, lv: f32, rough: f32) -> f32 {
    let r2 = rough*rough;
    let c = lv - nl*nv;
    let fit = select(0., c/max(max(nl,nv), EPS), c > 0.);
    return (1. - 0.5*r2/(r2+0.33) + (0.45*r2/(r2+0.09))*fit) * nl / PI;
}
fn fujii_dir(n: f32, rough: f32) -> f32 {
    let scale = 1. / (1. + 0.5 * rough - 2. * rough / (3. * PI));
    let s = sqrt(max(1. - n*n,0.));
    let g = s*(acos(n)-s*n) + (2./3.)*(s/n*(1. - s*s*s)-s);
    return scale*(1. + rough*g/PI);
}
fn fujii_avg(rough: f32) -> f32 {
    return (1. + rough*(2./3. - 28./(15.*PI))) / (1. + rough*(0.5 - 2./(3.*PI)));
}
fn compensated_diffuse(color: vec3f, nv: f32, nl: f32, lv: f32, rough: f32) -> vec3f {
    if rough <= 0. { return color * (nl/PI); }
    let alignment = lv-nl*nv;
    let projected = select(alignment, alignment/max(nl,nv), alignment > 0.);
    let single = color * (1. + rough*projected) / (1. + rough*(0.5 - 2./(3.*PI)));
    let average = fujii_avg(rough);
    let multi = (color*color)*average / (1.-color*max(1.-average,0.));
    let correction = max(1.-fujii_dir(nv,rough),EPS)*max(1.-fujii_dir(nl,rough),EPS) / max(1.-average,EPS);
    return (single+multi*correction) * (nl/PI);
}
fn schlick(c: f32, f0: vec3f, tint: vec3f) -> vec3f {
    let w = 1.-c;
    let r = mix(f0, vec3f(1.), w*w*w*w*w);
    let pivot = 1.-0.139173101;
    let a = (vec3f(1.) - tint) * (mix(f0, vec3f(1.), pow(pivot, 5.)) / (0.139173101 * pow(pivot, 6.)));
    return max(r - a * c * pow(w, 6.), vec3f(0.));
}
fn normal_map(texel_color: vec3f, n: vec3f, dp1: vec3f, dp2: vec3f, uv: SampleUV, strength: f32) -> vec3f {
    if all(texel_color==vec3f(-1.)) || all(texel_color==vec3f(0.)) { return n; }
    let det = uv.dx.x*uv.dy.y - uv.dx.y*uv.dy.x;
    let sign_det = select(1.,-1.,det<0.);
    let face_sign = select(1.,-1.,dot(dp2,cross(n,dp1))<0.);
    let x = dp1-dot(dp1,n)*n;
    let y = dp2-dot(dp2,n)*n;
    let raw_t = x*(sign_det*uv.dy.y)-y*(sign_det*uv.dx.y);
    let tangent = select(raw_t,unit(raw_t),det!=0.);
    let bitangent = (sign_det*face_sign)*cross(n,tangent);
    let bump = texel_color * 2. - vec3f(1.);
    return unit(tangent*bump.x*strength + bitangent*bump.y*strength + n*bump.z);
}

struct Reflected { rgb: vec3f, opacity: f32, transmission: vec3f }
fn material_surface(in: Varying, m: Material, fallback: bool, uv: SampleUV, dx: vec3f, dy: vec3f) -> Reflected {
    let inputs = material_inputs(m,uv);
    let base = max(inputs.base.rgb,vec3f(0.));
    let opacity = clamp(inputs.base.a,0.,1.);
    let matte = m.closure.z == 1u;
    let metallic = clamp(inputs.pbr.x,0.,1.);
    let rough = clamp(inputs.pbr.y,0.,1.);
    let tint = inputs.specular;
    let coat_tint = inputs.coat;
    let coat_weight = clamp(m.coat.x, 0., 1.);
    let a = max(mix(rough*rough, sqrt(min(1., pow(rough, 4.) + 2.*pow(m.coat.y, 4.))), coat_weight), EPS);
    let v = select(frame.view.xyz, unit(frame.eye.xyz - in.point), frame.view.w > 0.);
    let face = unit(cross(dy,dx));
    var n = select(unit(in.normal), face, dot(in.normal, in.normal) < 1e-15);
    n = select(n, -n, dot(n,v) < 0.);
    n = normal_map(inputs.normal_texel,n,dx,dy,uv,m.coat_tint.w);
    n = select(n, -n, dot(n,v) < 0.);
    let nv = clamp(dot(n,v), EPS, 1.);
    let coat_ratio = m.pbr.z/m.coat.z;
    let eta = mix(m.pbr.z, max(coat_ratio, 1./coat_ratio), coat_weight);
    let dielectric0 = clamp(sq((eta-1.)/(eta+1.))*m.specular.w, 0., 0.99999);
    let ior_term = sqrt(dielectric0)*sign(eta-1.);
    let ior = (1.+ior_term)/(1.-ior_term);
    let albedo = ggx_albedo(nv, a);
    let dielectric_albedo = dot(albedo,vec2f(dielectric0,1.));
    let ess = max(albedo.x + albedo.y, EPS);
    let energy_loss = (1.-ess)/ess;
    let fv = fresnel(nv,ior);
    let through = 1.-dielectric_albedo*(1.+fv*energy_loss);
    let diffuse = (1.-metallic)*(1.-m.emission.w);
    let coating = mix(vec3f(1.), coat_tint, coat_weight);
    var result = select(inputs.emission*m.contribution.z,vec3f(0.04),fallback);
    for (var i = 0u; i < frame.options.x; i++) {
        let light = lights[i];
        let d = light.position.xyz - in.point * light.position.w;
        let l = unit(d);
        let nl = dot(n,l);
        if nl <= 0. || (light.direction.w != 0. && dot(light.direction.xyz,l) < 0.) { continue; }
        let attenuation = select(1., 1./max(dot(d,d), EPS), light.position.w != 0.);
        let h = unit(v+l);
        let nh = clamp(dot(n,h), EPS, 1.);
        let vh = clamp(dot(v,h), EPS, 1.);
        if fallback {
            let classic = pow(clamp(dot(n, unit(l+frame.view.xyz)), 0., 1.), 32.);
            result += (base*nl*light.diffuse.rgb + classic*0.5*light.specular.rgb)*attenuation/3.1415;
            continue;
        }
        if matte {
            result += base*oren_nayar(nv,nl,max(dot(l,v),EPS),m.pbr.w)*light.diffuse.rgb*attenuation;
            continue;
        }
        let g = ggx(nl,nv,nh,a);
        let fd = fresnel(vh,ior);
        let fm = schlick(vh, base, tint*m.specular.w);
        let comp = 1.+fd*energy_loss;
        let dielectric = tint * (fd*comp);
        let metal = fm * (vec3f(1.) + fm*energy_loss)*m.specular.w;
        let diffuse_lobe = compensated_diffuse(base,nv,nl,dot(l,v),m.pbr.w);
        let specular_light = select(light.diffuse.rgb,light.specular.rgb,m.closure.z == 2u);
        var surface = diffuse_lobe * (diffuse*(1.-dielectric_albedo*comp)) * light.diffuse.rgb
            + mix(dielectric, metal, metallic) * g * specular_light;
        if coat_weight > 0. {
            let ca = max(sq(m.coat.y), EPS);
            let cf = fresnel(vh,m.coat.z);
            let lut = ggx_albedo(nv,ca);
            let compensation = 1.+cf*(1.-max(lut.x+lut.y,EPS))/max(lut.x+lut.y,EPS);
            let coat_through = 1.-dot(lut,vec2f(sq((m.coat.z-1.)/(m.coat.z+1.)),1.))*compensation*coat_weight;
            surface = surface*coat_through + specular_light*(cf*compensation*coat_weight*ggx(nl,nv,nh,ca));
        }
        result += coating * surface * attenuation;
    }
    if any(frame.irradiance.rgb != vec3f(0.)) {
        if fallback {
            let fs = mix(0.02,0.5,pow(1.-nv,5.));
            let brdf = ggx_albedo(nv,EPS);
            result += base*irradiance(n) + 0.5*(fs*brdf.x+brdf.y)*environment(reflect(-v,n),0.,nv);
            return Reflected(result,opacity,vec3f(0.));
        }
        if matte {
            let r = m.pbr.w;
            let fit = vec2f(1.) + vec2f(-0.4297,-0.6076)*r
                + vec2f(-0.7632,-0.4993)*(nv*r) + vec2f(1.4385,2.0315)*(r*r);
            result += base*clamp(fit.x/fit.y,0.,1.)*irradiance(n);
            return Reflected(result,opacity,vec3f(0.));
        }
        let fm = schlick(nv, base, tint*m.specular.w);
        let ling = ggx_visibility(nv,nv,a);
        let reflectance = mix(tint * (fv*(1.+fv*energy_loss)),
            fm*(vec3f(1.)+fm*energy_loss)*m.specular.w, metallic) * ling;
        let diffuse_average = fujii_avg(m.pbr.w);
        let diffuse_multi = base*base*diffuse_average/(1.-base*max(1.-diffuse_average,0.));
        let indirect_diffuse = mix(diffuse_multi,base,fujii_dir(nv,m.pbr.w));
        result += coating * (indirect_diffuse*diffuse*through*irradiance(n)
            + reflectance * environment(reflect(-v,n),rough,nv));
    }
    let transmission = base * ((1.-metallic)*m.emission.w*through);
    return Reflected(result,opacity,transmission);
}

@fragment fn shade(in: Varying) -> @location(0) vec4f {
    let uv = SampleUV(in.uv,dpdx(in.uv),dpdy(in.uv));
    let dx = dpdx(in.point);
    let dy = dpdy(in.point);
    if frame.options.z != 0u {
        for (var j = 0u; j < 6u; j++) { if dot(frame.clipping[j], vec4f(in.point, 1.)) < 0. { discard; } }
    }
    let m = materials[in.index];
    var result: Reflected;
    if m.closure.y == 0u {
        result = material_surface(in,m,in.index==0u,uv,dx,dy);
    } else {
        result = Reflected(vec3f(0.),0.,vec3f(0.));
        for (var i = 0u; i < m.closure.y; i++) {
            let leaf = materials[m.closure.x+i];
            let sample = material_surface(in,leaf,false,uv,dx,dy);
            let factor = closure_weight(leaf.closure.xy,uv);
            result.rgb += leaf.contribution.x*factor*sample.rgb;
            result.opacity += leaf.contribution.y*factor*sample.opacity;
            result.transmission += leaf.contribution.x*factor*sample.transmission;
        }
    }
    let trans = mix(vec3f(1.),result.transmission,result.opacity);
    let alpha = clamp(1.-dot(trans,vec3f(0.3333)),0.,1.);
    if alpha < 0.1 { discard; }
    return vec4f(result.rgb*result.opacity,alpha);
}
