struct RasterSurface { view: vec3f, material: u32, normal: vec3f, depth: f32 }
struct RasterTriangle {
    low: vec2u,
    high: vec2u,
    base: vec3f,
    material: u32,
    dx: vec4f,
    dy: vec4f,
    depth: vec3f,
    interpolated: u32,
    normals: array<vec4f,3>,
}
struct RasterParams {
    extent: vec2u,
    origin: vec2u,
    offset: vec2f,
    tiles_x: u32,
    perspective: u32,
    half_extent: vec4f,
    shift: vec4f,
    inverse: vec4f,
}
@group(0) @binding(0) var<storage,read_write> output: array<RasterSurface>;
@group(0) @binding(1) var<storage,read> triangles: array<RasterTriangle>;
@group(0) @binding(2) var<storage,read> bins: array<u32>;
@group(0) @binding(3) var<uniform> info: RasterParams;
@group(0) @binding(4) var<storage,read> fixed_edges: array<array<vec4i,3>>;

fn on_inside(edge: vec4i, p: vec2u) -> bool {
    // Fitted coordinates guarantee that the final signed result is in range.
    return bitcast<i32>(bitcast<u32>(edge.z)+bitcast<u32>(edge.x)*p.x+bitcast<u32>(edge.y)*p.y)>=0;
}

@compute @workgroup_size(8,8)
fn raster(@builtin(global_invocation_id) id: vec3u) {
    if any(id.xy>=info.extent) { return; }
    let p = id.xy+info.origin;
    let tile = id.x/16u+id.y/16u*info.tiles_x;
    var current = RasterSurface(vec3f(0.0),0u,vec3f(0.0),bitcast<f32>(0xff800000u));
    var bary = vec3f(0.0);
    var closest = 0xffffffffu;
    for (var row = bins[tile]; row < bins[tile+1u]; row++) {
        let index = bins[row];
        let t = triangles[index];
        if any(p<t.low) || any(p>=t.high) { continue; }
        let w = t.base+t.dy.xyz*(f32(p.y)+info.offset.y)+t.dx.xyz*info.offset.x+t.dx.xyz*f32(p.x);
        let snapped = t.dx.w != 0.0;
        let margin = select(vec3f(1e-6),(abs(t.dx.xyz)+abs(t.dy.xyz))/256.0,snapped);
        if any(w < -margin) { continue; }
        if snapped && any(w<=margin) {
            let edges = fixed_edges[index];
            if !(on_inside(edges[0],p) && on_inside(edges[1],p) && on_inside(edges[2],p)) { continue; }
        }
        let depth = dot(w,t.depth);
        if depth<=current.depth { continue; }
        current.depth = depth;
        closest = index;
        bary = w;
    }
    if closest!=0xffffffffu {
        let t = triangles[closest];
        let inv_w = select(1.0,1.0/current.depth,info.perspective!=0u);
        let ndc = (vec2f(p)+0.5+info.offset)/info.half_extent.xy-1.0;
        let screen = (vec2f(ndc.x,-ndc.y)+info.shift.xy)*inv_w;
        let inv_scale = mat2x2f(info.inverse.xy,info.inverse.zw);
        let z = select(current.depth,-inv_w,info.perspective!=0u);
        current.view = vec3f(inv_scale*screen,z);
        current.material = t.material;
        let n = select(t.normals[0].xyz,t.normals[0].xyz*bary.x+t.normals[1].xyz*bary.y+t.normals[2].xyz*bary.z,t.interpolated!=0u);
        let length2 = dot(n,n);
        if length2 > 0.0 { current.normal = n*inverseSqrt(length2); }
    }
    output[id.y*info.extent.x+id.x] = current;
}
