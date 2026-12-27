override STORM_SURFACE_INPUTS: bool = true;
struct Instruction { data: vec3u, code: u32 }
@group(0) @binding(8) var<storage,read> program: array<Instruction>;

fn smooth_min(a: f32,b: f32,k: f32) -> f32 {
    let lo = min(a,b);
    if k == 0. { return lo; }
    let h = max(k-abs(a-b),0.)/k;
    return lo-h*h*h*k/6.;
}
fn math_node(op: u32,x: f32,y: f32,z: f32) -> f32 {
    switch op {
        case 0u: { return x+y; }
        case 1u: { return x-y; }
        case 2u: { return x*y; }
        case 3u: { return x/y; }
        case 4u: { return sin(x); }
        case 5u: { return cos(x); }
        case 6u: { return tan(x); }
        case 7u: { return asin(x); }
        case 8u: { return acos(x); }
        case 9u: { return atan(x); }
        case 10u: { return pow(x,y); }
        case 11u: { return log(x)/log(y); }
        case 12u: { return min(x,y); }
        case 13u: { return max(x,y); }
        case 14u: { return floor(x+0.5); }
        case 15u: { return select(0.,1.,x<y); }
        case 16u: { return select(0.,1.,x>y); }
        case 17u: { return x%y; }
        case 18u: { return abs(x); }
        case 19u: { return atan2(x,y); }
        case 20u: { return floor(x); }
        case 21u: { return ceil(x); }
        case 22u: { return x%1.; }
        case 23u: { return sqrt(x); }
        case 24u: { return inverseSqrt(x); }
        case 25u: { return sign(x); }
        case 26u: { return exp(x); }
        case 27u: { return radians(x); }
        case 28u: { return degrees(x); }
        case 29u: { return sinh(x); }
        case 30u: { return cosh(x); }
        case 31u: { return tanh(x); }
        case 32u: { return trunc(x); }
        case 33u: { return floor(x/y)*y; }
        case 34u: { let r = y-z; return select(x-r*floor((x-z)/r),z,r==0.); }
        case 35u: { return select(0.,1.,z<abs(x-y)); }
        case 36u: { return x*y+z; }
        case 37u: { return select(abs(fract((x-y)/(2.*y))*2.*y-y),0.,y==0.); }
        case 38u: { return smooth_min(x,y,z); }
        case 39u: { return -smooth_min(-x,-y,-z); }
        case 40u: { return select(x-floor(x/y)*y,0.,y==0.); }
        default: { return x; }
    }
}
fn evaluate(expr: vec2u, uv: SampleUV) -> vec3f {
    var stack: array<vec3f,64>;
    var top = 0u;
    for (var i=expr.x; i<expr.x+expr.y; i++) {
        let op = program[i];
        switch (op.code & 255u) {
            case 0u: { stack[top] = bitcast<vec3f>(op.data); top++; }
            case 1u: { stack[top] = sample_color(op.data.x,uv,vec3f(0.)); top++; }
            case 2u: {
                let a = stack[top-3u];
                let b = stack[top-2u];
                var t = stack[top-1u];
                if (op.code&1024u)==0u { t = vec3f(t.x); }
                if (op.code&256u)!=0u { t = clamp(t,vec3f(0.),vec3f(1.)); }
                var output = mix(a,b,t);
                if (op.code&512u)!=0u { output = clamp(output,vec3f(0.),vec3f(1.)); }
                if (op.code&2048u)!=0u { output = vec3f(output.x); }
                top -= 2u;
                stack[top-1u] = output;
            }
            case 3u: { stack[top-2u] = mix(stack[top-2u],1.-stack[top-2u],stack[top-1u].x); top--; }
            case 4u: {
                let color = stack[top-2u];
                stack[top-2u] = select(color,pow(max(color,vec3f(0.)),vec3f(stack[top-1u].x)),color>vec3f(0.));
                top--;
            }
            case 5u: { stack[top-1u] = vec3f(dot(stack[top-1u],vec3f(0.2126,0.7152,0.0722))); }
            case 6u: { stack[top-3u] = vec3f(stack[top-3u].x,stack[top-2u].x,stack[top-1u].x); top-=2u; }
            case 7u: { stack[top-1u] = vec3f(stack[top-1u][op.code>>8u]); }
            case 8u: {
                let count = (op.code>>16u)&3u;
                top -= count;
                let y = stack[top+min(1u,count-1u)].x;
                let z = stack[top+count-1u].x;
                var result = math_node((op.code>>8u)&255u,stack[top].x,y,z);
                if (op.code&262144u)!=0u { result = clamp(result,0.,1.); }
                stack[top] = vec3f(result);
                top++;
            }
            default: {}
        }
    }
    return stack[0];
}

fn closure_weight(expr: vec2u, uv: SampleUV) -> f32 {
    if !STORM_SURFACE_INPUTS { return 1.; }
    var weight = 1.;
    for (var i=expr.x; i<expr.x+expr.y; i++) {
        let input = program[i];
        var x = bitcast<f32>(input.data.z);
        if input.data.y != 0u { x = evaluate(input.data.xy,uv).x; }
        let t = clamp(x,0.,1.);
        weight *= select(1.-t,t,input.code!=0u);
    }
    return weight;
}

struct Inputs {
    base: vec4f,
    pbr: vec2f,
    normal_texel: vec3f,
    emission: vec3f,
    specular: vec3f,
    coat: vec3f,
}
fn material_inputs(m: Material,uv: SampleUV) -> Inputs {
    if !STORM_SURFACE_INPUTS {
        return Inputs(m.base, m.pbr.xy, vec3f(-1.), m.emission.rgb, m.specular.rgb, m.coat_tint.rgb);
    }
    var inputs = Inputs(vec4f(sample_color(m.tex_color.x,uv,m.base.rgb),sample_scalar(m.tex_color.w,uv,m.base.a)),
        vec2f(sample_scalar(m.tex_color.y,uv,m.pbr.x),sample_scalar(m.tex_color.z,uv,m.pbr.y)),
        sample_color(m.tex_data.x,uv,vec3f(-1.)),sample_color(m.tex_data.y,uv,m.emission.rgb),
        sample_color(m.tex_data.z,uv,m.specular.rgb),sample_color(m.tex_data.w,uv,m.coat_tint.rgb));
    if m.closure.w != 0u {
        for (var i=0u; i<8u; i++) {
            let block = m.expressions[i/2u];
            let expr = select(block.xy,block.zw,(i&1u)!=0u);
            if expr.y==0u { continue; }
            let v = evaluate(expr,uv);
            switch i {
                case 0u: { inputs.base = vec4f(v,inputs.base.a); }
                case 1u: { inputs.pbr.x = v.x; }
                case 2u: { inputs.pbr.y = v.x; }
                case 3u: { inputs.base.a = v.x; }
                case 4u: { inputs.normal_texel = v; }
                case 5u: { inputs.emission = v; }
                case 6u: { inputs.specular = v; }
                default: { inputs.coat = v; }
            }
        }
    }
    return inputs;
}
