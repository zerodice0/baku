// Same LTC integration and texture layout as ltc_light.rs.
fn ltc_axes(n: vec3f) -> mat2x3f {
    let s = select(-1.0, 1.0, n.z >= 0.0);
    let a = -1.0 / (s + n.z);
    let b = n.x * n.y * a;
    return mat2x3f(vec3f(1.0 + s*n.x*n.x*a, s*b, -s*n.x), vec3f(b, s+n.y*n.y*a, -n.y));
}
fn ltc_texel(uv: vec2u, disk: bool) -> vec4f {
    let i = uv.y*64u + uv.x;
    if disk { return vec4f(matcap_pixels[4096u+i/4u][i%4u]); }
    return matcap_pixels[i];
}
fn ltc_lookup(u: f32, v: f32, disk: bool) -> vec4f {
    let xy = clamp(vec2f(u,v),vec2f(0.0),vec2f(1.0))*63.0;
    let lo = vec2u(xy);
    let hi = min(lo+1u,vec2u(63u));
    let f = fract(xy);
    let a = mix(ltc_texel(lo,disk),ltc_texel(vec2u(hi.x,lo.y),disk),f.x);
    let b = mix(ltc_texel(vec2u(lo.x,hi.y),disk),ltc_texel(hi,disk),f.x);
    return mix(a,b,f.y);
}
fn ltc_edge(v: vec3f, w: vec3f) -> vec3f {
    let d = dot(v,w);
    let y = abs(d);
    let a = 0.8543985+(0.4965155+0.0145206*y)*y;
    let b = 3.417594+(4.1616724+y)*y;
    let t = a/b;
    return cross(v,w)*select(0.5*inverseSqrt(max(1e-7,1.0-d*d))-t,t,d>0.0);
}
fn ltc_cubic(k: vec3f) -> vec3f {
    let d = k.x;
    let c = k.y/3.0;
    let b = k.z/3.0;
    let dx = c-b*b;
    let dy = d-c*b;
    let dz = b*d-c*c;
    let disc = sqrt(max(0.0,4.0*dx*dz-dy*dy));
    let turn = 2.0943951023931953;
    let ta = atan2(disc,2.0*b*dx-dy)/3.0;
    let ra = 2.0*sqrt(max(0.0,-dx));
    let a1 = ra*cos(ta);
    let a3 = ra*cos(ta+turn);
    let xl = select(a3,a1,a1+a3>2.0*b)-b;
    let td = atan2(d*disc,d*dy-2.0*c*dz)/3.0;
    let rd = 2.0*sqrt(max(0.0,-dz));
    let d1 = rd*cos(td);
    let d3 = rd*cos(td+turn);
    let xs = select(d3,d1,d1+d3<2.0*c)+c;
    let f = d-xl*xs;
    let g = -xl*d;
    let roots = vec3f(-d/xs,(c*f-b*g)/(-b*f+c*xs),xl);
    if roots.x < roots.y && roots.x < roots.z { return roots.yxz; }
    if roots.z < roots.x && roots.z < roots.y { return roots.xzy; }
    return roots;
}
fn ltc_disk(center: vec3f, u: vec3f, v: vec3f) -> vec4f {
    var x = u;
    var y = v;
    let xx = dot(x,x);
    let yy = dot(y,y);
    let xy = dot(x,y);
    var a: f32;
    var inv_b: f32;
    if abs(xy) > 0.0007*sqrt(xx*yy) {
        let tr = xx+yy;
        let det = sqrt(max(0.0,xx*yy-xy*xy));
        let p = 0.5*sqrt(max(0.0,tr-2.0*det));
        let q = 0.5*sqrt(tr+2.0*det);
        let big = (p+q)*(p+q);
        let small = (p-q)*(p-q);
        x = normal(select(xy*v+(big-yy)*u,xy*u+(big-xx)*v,xx>yy));
        y = normal(select(xy*v+(small-yy)*u,xy*u+(small-xx)*v,xx>yy));
        a = 1.0/big;
        inv_b = small;
    } else {
        a = 1.0/xx;
        inv_b = yy;
        x *= sqrt(a);
        y *= inverseSqrt(inv_b);
    }
    var z = normal(cross(x,y));
    if dot(center,z) < 0.0 { z = -z; }
    let inv_l = 1.0/dot(z,center);
    let x0 = dot(center,x)*inv_l;
    let y0 = dot(center,y)*inv_l;
    let ab = a*inv_b;
    inv_b *= inv_l*inv_l;
    let t = 1.0+x0*x0;
    let c0 = ab*inv_b;
    let c1 = ab*(t+y0*y0)-c0-inv_b;
    let c2 = inv_b-ab*t-(1.0+y0*y0);
    let roots = ltc_cubic(vec3f(c0,c1,c2));
    let avg = normal(x*(ab*x0/(ab-roots.y))+y*(y0/(1.0-roots.y))+z);
    let q1 = inverseSqrt(-roots.z/roots.y);
    let q2 = inverseSqrt(-roots.x/roots.y);
    return vec4f(avg,clamp(q1*q2*inverseSqrt((1.0+q1*q1)*(1.0+q2*q2)),0.0,1.0));
}
fn ltc_evaluate(center: vec3f, u: vec3f, w: vec3f, n: vec3f, eye: vec3f, roughness: f32, rectangle: bool) -> f32 {
    let distance = length(center);
    if distance == 0.0 || !any(u != vec3f(0.0)) || !any(w != vec3f(0.0)) { return 0.0; }
    let cosine = dot(n,eye);
    let tangent = normal(eye-n*cosine);
    var axes = ltc_axes(n);
    if cosine <= 0.999999 && any(tangent != vec3f(0.0)) {
        axes = mat2x3f(tangent,cross(n,tangent));
    }
    var transform = transpose(mat3x3f(axes[0],axes[1],n));
    var horizon = 1.0;
    if roughness >= 0.0 {
        let m = ltc_lookup(roughness,sqrt(clamp(1.0-cosine,0.0,1.0)),false);
        let fit = mat3x3f(vec3f(m.x,0.0,m.y),vec3f(0.0,1.0,0.0),vec3f(m.z,0.0,m.w));
        transform = fit*transform;
        horizon = clamp((roughness-0.15)*2.5,0.0,1.0);
    }
    var disk: vec4f;
    var radius: f32;
    if rectangle {
        let a = normal(transform*(center+u-w));
        let b = normal(transform*(center+u+w));
        let c = normal(transform*(center-u+w));
        let d = normal(transform*(center-u-w));
        let sum = ltc_edge(a,b)+ltc_edge(b,c)+ltc_edge(c,d)+ltc_edge(d,a);
        disk = vec4f(normal(sum),min(length(sum),1.0));
        radius = length(u-w)/distance;
    } else {
        disk = ltc_disk(transform*center,transform*(-w),transform*u);
        radius = max(length(u),length(w))/distance;
    }
    if !(disk.w > 0.0) { return 0.0; }
    let direction = center/distance;
    let plane = normal(cross(u,w));
    let rows = transpose(transform);
    let adjoint_z = normal(cross(rows[0],rows[1]));
    let t = normal(adjoint_z*dot(direction,plane)-direction*dot(adjoint_z,plane));
    let td = dot(t,adjoint_z);
    let divisor = 1.0-td*td;
    var x = 0.0;
    if divisor != 0.0 { x = (dot(adjoint_z,direction)*td-dot(t,direction))/divisor; }
    var factor = disk.w;
    if x < 0.0 || x >= radius {
        let h = clamp(normal(transform*(direction+t*min(abs(x),radius))).z*2.0,0.0,1.0);
        let fit = clamp((h*0.15+h)/(0.15+h),0.0,1.0);
        factor *= fit+(1.0-fit)*horizon;
    }
    return factor*ltc_lookup(0.5+disk.z*0.5,factor,true).x;
}
fn ltc_reflected(light: Light, point: vec3f, n: vec3f, v: vec3f, diffuse: vec3f, glossy: vec3f, roughness: f32) -> vec3f {
    let kind = u32(light.position.w);
    let params = light.parameters;
    var direction = light.direction.xyz;
    var distance = 1.0;
    var attenuation = 1.0;
    if kind != 2u {
        let delta = light.position.xyz-point;
        let d2 = dot(delta,delta);
        if d2 == 0.0 { return vec3f(0.0); }
        distance = sqrt(d2);
        direction = delta/distance;
        let axis = dot(direction,light.direction.xyz);
        if kind == 4u && axis <= 0.0 { return vec3f(0.0); }
        if kind == 3u {
            if axis <= 0.0 { return vec3f(0.0); }
            let local = vec2f(dot(params[2].xyz,direction),dot(params[3].xyz,direction))/axis;
            let ellipse = inverseSqrt(1.0+dot(local,local));
            let fade = clamp((ellipse-light.power.w)/max(1e-8,light.auxiliary.w),0.0,1.0);
            attenuation = fade*fade*(3.0-2.0*fade);
        }
        let cutoff = d2*params[0].w;
        let falloff = max(0.0,1.0-cutoff*cutoff);
        attenuation *= falloff*falloff;
    }
    if attenuation < 1e-6 { return vec3f(0.0); }
    let power = params[5].xyz*attenuation;
    let d = diffuse*params[4].x;
    let g = glossy*params[4].y;
    if !any(d != vec3f(0.0)) && !any(g != vec3f(0.0)) { return vec3f(0.0); }
    let radius = params[1].w;
    let sphere = params[4].w != 0.0;
    if sphere && distance < radius { return power*(d+g); }
    var u = params[0].xyz;
    var w = params[1].xyz;
    if kind != 4u {
        let axes = ltc_axes(direction);
        let r = radius/distance;
        let scale = select(radius,radius*inverseSqrt(max(1e-8,1.0-r*r)),sphere);
        u = axes[0]*scale;
        w = axes[1]*scale;
    }
    let center = direction*distance;
    let rectangle = params[3].w != 0.0;
    var result = vec3f(0.0);
    if any(d != vec3f(0.0)) { result += d*ltc_evaluate(center,u,w,n,v,-1.0,rectangle); }
    if any(g != vec3f(0.0)) { result += g*ltc_evaluate(center,u,w,n,v,roughness,rectangle); }
    return power*result;
}
