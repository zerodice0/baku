struct View {
    vp: mat4x4<f32>,
    inverse: mat4x4<f32>,
    preview: mat4x4<f32>,
    eye: vec4<f32>,
    pixel_grid: vec4<f32>,
    flags: vec4<u32>,
    style: vec4<f32>,
    view_axes: mat3x3<f32>,
};

struct Instance {
    @location(2) world0: vec4<f32>,
    @location(3) world1: vec4<f32>,
    @location(4) world2: vec4<f32>,
    @location(5) world3: vec4<f32>,
    @location(6) color: vec4<f32>,
    @location(7) state: vec4<u32>,
};

struct Surface {
    @builtin(position) clip: vec4<f32>,
    @location(0) position: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) color: vec4<f32>,
    @location(3) @interpolate(flat) state: vec4<u32>,
};

struct Target {
    @location(0) color: vec4<f32>,
    @location(1) selection: u32,
};

@group(0) @binding(0) var<uniform> view: View;
@group(0) @binding(3) var<storage,read> replaced_elements: array<vec2<u32>>;
@group(1) @binding(0) var<storage, read> positions: array<f32>;
@group(1) @binding(1) var<storage, read> indices: array<u32>;
@group(1) @binding(2) var<storage, read> edge_masks_or_colors: array<u32>;

const TRANSFER = 0x80000000u;
const SELECTED = 0x80000000u;
const TRANSFER_COLOR = vec3(1.0,0.53,0.17);
const BACKGROUND = vec3(63.0/255.0);
const EDIT_VERTEX = vec3(1.0,122.0/255.0,0.0);
const EDIT_FACE = vec3(1.0,163.0/255.0,0.0);

fn surface_color(rgb:vec3<f32>, flags:u32) -> vec4<f32> {
    let alpha=select(0.0,view.eye.w,(flags&TRANSFER)!=0u);
    if (view.flags.y&32u)!=0u {return vec4(TRANSFER_COLOR*alpha,alpha);}
    let shaded=mix(BACKGROUND,rgb,view.style.x);
    return vec4(mix(shaded,TRANSFER_COLOR,alpha),1.0);
}

fn world(i: Instance) -> mat4x4<f32> {
    let m = mat4x4<f32>(i.world0, i.world1, i.world2, i.world3);
    if (i.state.x & SELECTED) != 0u && i.state.y == 0u && view.flags.w == 1u { return view.preview * m; }
    return m;
}

fn surface_vertex(p: vec3<f32>, n: vec3<f32>, i: Instance) -> Surface {
    let m = world(i);
    let x = m[0].xyz;
    let y = m[1].xyz;
    let z = m[2].xyz;
    let cofactor = mat3x3<f32>(cross(y, z), cross(z, x), cross(x, y));
    let q = m * vec4(p, 1.0);
    let normal = cofactor * n * sign(dot(x, cofactor[0]));
    return Surface(view.vp * q, q.xyz, normal, i.color, i.state);
}

@vertex fn mesh_vertex(@location(0) p: vec3<f32>, @location(1) n: vec3<f32>, i: Instance) -> Surface {
    return surface_vertex(p, n, i);
}

@vertex fn corner_mesh_vertex(@builtin(vertex_index) corner: u32, @location(1) normal: vec3<f32>, i: Instance) -> Surface {
    return surface_vertex(position(indices[corner]), normal, i);
}

@vertex fn xr_mesh_vertex(@location(0) p: vec3<f32>, i: Instance) -> Surface {
    return surface_vertex(p, vec3(0.0), i);
}

const LIGHT_DIRECTIONS = array(
    vec3(-0.352546,0.170931,-0.920051), vec3(-0.408163,0.346939,0.844415),
    vec3(0.521739,0.826087,0.212999), vec3(0.624519,-0.562067,-0.542269),
);
const LIGHT_DIFFUSE = array(
    vec3(0.033103), vec3(0.521083,0.538226,0.538226),
    vec3(0.038403,0.034357,0.049530), vec3(0.090838,0.082080,0.072255),
);
const LIGHT_SPECULAR = array(
    vec3(0.266761), vec3(0.599030),
    vec3(0.106102,0.125981,0.158523), vec3(0.106535,0.084771,0.066080),
);
const LIGHT_WRAP = array(0.526620,0.0,0.478261,0.2);

fn wrapped_light(cosine: f32, wrap: f32) -> f32 {
    return clamp((cosine + wrap) / ((1.0 + wrap)*(1.0 + wrap)),0.0,1.0);
}

// Workbench's default studio lights are fixed in view space.
fn studio_light(color: vec3<f32>, normal: vec3<f32>, eye: vec3<f32>) -> vec3<f32> {
    let roughness = sqrt(0.4);
    let reflected = -reflect(eye,normal);
    let spec_color = mix(0.05,1.0,exp2(-8.35*max(0.0,dot(normal,eye)))*(1.0-roughness));
    var diffuse = vec3(0.0);
    var specular = vec3(0.0);
    for (var i=0u; i<4u; i++) {
        let direction = LIGHT_DIRECTIONS[i];
        let wrap = LIGHT_WRAP[i];
        let cosine = dot(direction,normal);
        diffuse += LIGHT_DIFFUSE[i]*wrapped_light(cosine,wrap);
        let angle = max(dot(normalize(direction+eye),normal),0.0);
        let shine = exp2(10.0*(1.0-roughness)*(1.0-wrap)+1.0);
        let direct = pow(angle,shine)*max(cosine,0.0)*(shine*0.125+1.0);
        let env = wrapped_light(dot(direction,reflected),mix(wrap,1.0,roughness));
        specular += LIGHT_SPECULAR[i]*mix(direct,env,wrap*wrap);
    }
    let linear = color*diffuse*(1.0-spec_color)+specular*spec_color;
    return linear_to_srgb(linear);
}

fn linear_to_srgb(linear:vec3<f32>) -> vec3<f32> {
    return select(1.055*pow(max(linear,vec3(0.0)),vec3(1.0/2.4))-0.055,
                  linear*12.92,linear<=vec3(0.0031308));
}

fn srgb_to_linear(rgb:vec3<f32>) -> vec3<f32> {
    return select(pow((rgb+0.055)/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045));
}

fn mesh_rgb(in: Surface, front: bool) -> vec3<f32> {
    let v = normalize(view.eye.xyz - in.position);
    let geometric = normalize(cross(dpdx(in.position), dpdy(in.position)));
    var n = select(geometric, normalize(in.normal), dot(in.normal, in.normal) >= 1e-12);
    if !front && dot(n, v) < 0.0 { n = -n; }
    let light = normalize(vec3(-0.48, -0.63, 0.61));
    let diffuse = max(dot(light, n), 0.0);
    var rgb = BACKGROUND;
    if view.flags.x == 1u {
        let eye = select(normalize(view.view_axes*v),vec3(0.0,0.0,1.0),view.style.z!=0.0);
        rgb = studio_light(in.color.rgb,normalize(view.view_axes*n),eye);
    } else if view.flags.x == 2u {
        let sky = mix(vec3(0.17, 0.15, 0.13), vec3(0.56, 0.64, 0.78), 0.5 + n.z * 0.5);
        let fresnel = pow(1.0 - abs(dot(v, n)), 5.0);
        rgb = pow(max(in.color.rgb, vec3(0.0)), vec3(0.4545)) * (sky + diffuse * 0.43) + fresnel * 0.14;
    } else if view.flags.x == 3u {
        let gloss = pow(max(dot(normalize(light + v), n), 0.0), 40.0);
        let linear = in.color.rgb * (0.08 + diffuse * 1.35) + gloss * 0.15;
        rgb = pow(linear / (linear + 1.0), vec3(0.4545));
    }
    return rgb;
}

@fragment fn mesh_fragment(in: Surface, @builtin(front_facing) front: bool) -> Target {
    return Target(surface_color(mesh_rgb(in,front),in.state.z),in.state.x);
}

@fragment fn mesh_id(in: Surface) -> Target {
    return Target(vec4(0.0),in.state.x);
}

fn xr_output(color: vec4<f32>) -> vec4<f32> {
    if view.flags.z == 0u { return color; }
    let rgb = select(pow(max((color.rgb + 0.055) / 1.055, vec3(0.0)), vec3(2.4)),
        color.rgb / 12.92, color.rgb <= vec3(0.04045));
    return vec4(rgb, color.a);
}

@fragment fn xr_mesh_fragment(in: Surface, @builtin(front_facing) front: bool) -> @location(0) vec4<f32> {
    let rgb = select(mesh_rgb(in, front), pow(max(in.color.rgb, vec3(0.0)), vec3(1.0/2.2)), view.flags.x == 4u);
    return xr_output(vec4(rgb, 1.0));
}

@fragment fn xr_controller_fragment(in: Surface) -> @location(0) vec4<f32> {
    return xr_output(in.color);
}

@fragment fn xr_mask_fragment(in: Surface) -> @location(0) u32 {
    return in.state.x;
}

struct Line {
    @builtin(position) position: vec4<f32>,
    @location(0) @interpolate(flat) state: vec2<u32>,
};

fn position(index: u32) -> vec3<f32> {
    let j = index * 3u;
    return vec3(positions[j], positions[j + 1u], positions[j + 2u]);
}

fn clip_vertex(index: u32, i: Instance) -> vec4<f32> {
    var q = view.vp * world(i) * vec4(position(index), 1.0);
    q.z -= 0.00006 * q.w;
    return q;
}

@vertex fn edge_vertex(@builtin(vertex_index) index: u32, i: Instance) -> Line {
    let triangle = index / 6u;
    let side = (index / 2u) % 3u;
    let endpoint = (side + index % 2u) % 3u;
    let mask = (edge_masks_or_colors[triangle / 4u] >> ((triangle % 4u) * 8u)) & 7u;
    if (mask & (1u << side)) == 0u { return Line(vec4(2.0, 2.0, 2.0, 1.0), vec2(0u)); }
    return Line(clip_vertex(indices[triangle * 3u + endpoint], i), vec2(i.state.x, i.state.z&TRANSFER));
}

@group(1) @binding(3) var<storage, read> detail_triangles: array<vec4<u32>>;
@group(1) @binding(4) var<storage, read> detail_vertices_flags: array<u32>;
@group(1) @binding(5) var<storage, read> detail_edges_flags: array<u32>;
@group(1) @binding(6) var<storage, read> detail_faces_flags: array<u32>;

fn replaced(instance:Instance, domain:u32, element:u32) -> bool {
    let row=instance.state.x & 0x7fffffffu;
    let key=(row<<2u)|domain;
    var first=2u;
    let end=replaced_elements[0].x+2u;
    var last=end;
    while first<last {
        let mid=first+(last-first)/2u;
        let item=replaced_elements[mid];
        if item.x<key || item.x==key && item.y<element {first=mid+1u;}
        else {last=mid;}
    }
    return first<end && all(replaced_elements[first]==vec2(key,element));
}

fn sparse_row(start:u32,count:u32,stride:u32,row:u32,index:u32) -> u32 {
    var first=0u;
    var last=count;
    while first<last {
        let mid=first+(last-first)/2u;
        let key=replaced_elements[start+mid*stride];
        if key.x<row || key.x==row && key.y<index {first=mid+1u;}
        else {last=mid;}
    }
    if first<count {
        let i=start+first*stride;
        if all(replaced_elements[i]==vec2(row,index)) {return i;}
    }
    return 0u;
}

fn edit_position(instance:Instance,index:u32) -> vec3<f32> {
    let counts=replaced_elements[0];
    let i=sparse_row(2u+counts.x,counts.y,3u,instance.state.x&0x7fffffffu,index);
    if i!=0u {
        let xy=bitcast<vec2<f32>>(replaced_elements[i+1u]);
        return vec3(xy,bitcast<f32>(replaced_elements[i+2u].x));
    }
    return position(index);
}

fn get_vertex_flags(index: u32) -> u32 {
    if index / 4u >= arrayLength(&detail_vertices_flags) { return 0u; }
    return (detail_vertices_flags[index / 4u] >> ((index % 4u) * 8u)) & 255u;
}

fn detail_position(index: u32, instance: Instance, bias: f32) -> vec4<f32> {
    let flag = get_vertex_flags(index);
    var p = world(instance) * vec4(edit_position(instance,index),1.0);
    if view.flags.w == 2u && instance.state.y != 0u && (flag & 1u) != 0u {
        p = view.preview * p;
    }
    var q = view.vp * p;
    q.z -= bias * q.w;
    return q;
}

@vertex fn detail_edge_vertex(@builtin(vertex_index) index: u32, i: Instance) -> Line {
    let edge = index / 2u;
    var state = 0u;
    if edge / 4u < arrayLength(&detail_edges_flags) {
        state = (detail_edges_flags[edge / 4u] >> ((edge % 4u) * 8u)) & 255u;
    }
    if replaced(i,0u,edge) {state|=2u;}
    return Line(detail_position(indices[index], i, 0.00012), vec2(state|(i.state.z&TRANSFER), i.state.x));
}

const POINT_QUAD = array<vec2<f32>, 6>(vec2(-1.0,-1.0), vec2(1.0,-1.0), vec2(-1.0,1.0), vec2(-1.0,1.0), vec2(1.0,-1.0), vec2(1.0,1.0));

@vertex fn face_dot_vertex(@builtin(vertex_index) index: u32, i: Instance) -> Line {
    let c = index / 6u * 4u;
    var p = world(i) * vec4(bitcast<f32>(edge_masks_or_colors[c]),bitcast<f32>(edge_masks_or_colors[c+1u]),
                           bitcast<f32>(edge_masks_or_colors[c+2u]),1.0);
    var state = u32(bitcast<f32>(edge_masks_or_colors[c+3u]));
    if replaced(i,1u,index/6u) {state|=2u;}
    if view.flags.w == 2u && i.state.y != 0u && (state & 1u) != 0u { p = view.preview * p; }
    var q = view.vp * p;
    q.z -= 0.00016 * q.w;
    return Line(vec4(q.xy+POINT_QUAD[index%6u]*view.pixel_grid.xy*3.0*q.w,q.zw),vec2(state,i.state.x));
}

@vertex fn detail_point_vertex(@builtin(vertex_index) index: u32, i: Instance) -> Line {
    let vertex = index / 6u;
    let clip = detail_position(vertex, i, 0.00016);
    let n = select(3.0, 5.0, (i.state.z&~TRANSFER) == 28u);
    let p = clip.xy + POINT_QUAD[index % 6u] * view.pixel_grid.xy * n * clip.w;
    let hidden=select(0u,2u,replaced(i,2u,vertex));
    return Line(vec4(p, clip.zw), vec2(get_vertex_flags(vertex)|(i.state.z&TRANSFER)|hidden, i.state.x));
}

struct DetailFace {
    @builtin(position) clip: vec4<f32>,
    @location(0) @interpolate(flat) state: vec2<u32>,
    @location(1) color: vec4<f32>,
    @location(2) mask: f32,
};

@vertex fn detail_face_vertex(@builtin(vertex_index) index: u32, i: Instance) -> DetailFace {
    let face = detail_triangles[index / 3u];
    var state = 0u;
    if face.w / 4u < arrayLength(&detail_faces_flags) {
        state = (detail_faces_flags[face.w / 4u] >> ((face.w % 4u) * 8u)) & 255u;
    }
    if replaced(i,1u,face.w) {state|=2u;}
    if i.state.y != 0u { state |= 4u; }
    state |= i.state.z&TRANSFER;
    var color = vec4(i.color.rgb,0.0);
    var mask=0.0;
    let c = index * 4u;
    if (i.state.w&1u) != 0u && c + 3u < arrayLength(&edge_masks_or_colors) {
        color = vec4(bitcast<f32>(edge_masks_or_colors[c]),bitcast<f32>(edge_masks_or_colors[c+1u]),
                     bitcast<f32>(edge_masks_or_colors[c+2u]),1.0);
        if (i.state.w&2u)!=0u {mask=bitcast<f32>(edge_masks_or_colors[c+3u]);}
    }
    let vertex=face[index%3u];
    let ranges=replaced_elements[0];
    let paint=replaced_elements[1];
    let start=2u+ranges.x+ranges.y*3u;
    let row=i.state.x&0x7fffffffu;
    let override_color=sparse_row(start,paint.x,3u,row,vertex);
    if override_color!=0u {
        let rg=bitcast<vec2<f32>>(replaced_elements[override_color+1u]);
        color=vec4(rg,bitcast<f32>(replaced_elements[override_color+2u].x),1.0);
    }
    let override_mask=sparse_row(start+paint.x*3u,paint.y,2u,row,vertex);
    if override_mask!=0u {mask=bitcast<f32>(replaced_elements[override_mask+1u].x);}
    return DetailFace(detail_position(vertex,i,0.00008),vec2(state,i.state.x),color,mask);
}

@fragment fn detail_fragment(in: Line) -> Target {
    if (in.state.x & 2u) != 0u { discard; }
    let selected = (in.state.x & 1u) != 0u;
    let color=select(vec3(0.055),EDIT_VERTEX,selected||(in.state.y&SELECTED)!=0u);
    return Target(vec4(mix(color,TRANSFER_COLOR,select(0.0,view.eye.w,(in.state.x&TRANSFER)!=0u)),1.0),in.state.y);
}

fn detail_rgb(in: DetailFace) -> vec3<f32> {
    let ndc = (in.clip.xy * view.pixel_grid.xy) * vec2(2.0, -2.0) + vec2(-1.0, 1.0);
    let p = view.inverse * vec4(ndc, in.clip.z, 1.0);
    let xyz = p.xyz / p.w;
    var n = normalize(cross(dpdx(xyz), dpdy(xyz)));
    if view.flags.x==1u && in.color.a==0.0 {
        let direction=normalize(view.eye.xyz-xyz);
        if dot(n,direction)<0.0 { n=-n; }
        let eye=select(normalize(view.view_axes*direction),vec3(0.0,0.0,1.0),view.style.z!=0.0);
        var rgb=studio_light(in.color.rgb,normalize(view.view_axes*n),eye);
        if (view.flags.y&64u)!=0u && (in.state.x&1u)!=0u {
            rgb=linear_to_srgb(mix(srgb_to_linear(rgb),srgb_to_linear(EDIT_FACE),0.2));
        }
        return rgb;
    }
    let highlight = abs(dot(n,normalize(vec3(-0.48,-0.63,0.61))));
    let diffuse = 0.38+0.60*highlight;
    let paint = in.color.a > 0.0;
    let rgb = select(vec3(0.48,0.49,0.52),pow(max(in.color.rgb,vec3(0.0)),vec3(0.4545)),
        paint || view.flags.x >= 2u) * select(diffuse,0.63+0.37*highlight,paint);
    return rgb*(1.0-0.75*clamp(in.mask,0.0,1.0));
}

@fragment fn detail_solid(in: DetailFace) -> Target {
    let rgb=detail_rgb(in);
    if (in.state.x & 2u) != 0u { discard; }
    return Target(surface_color(rgb,in.state.x),in.state.y);
}

@fragment fn detail_id(in: DetailFace) -> Target {
    if (in.state.x & 2u) != 0u { discard; }
    return Target(vec4(0.0),in.state.y);
}

struct XRay {
    @location(0) accumulation: vec4<f32>,
    @location(1) weight: f32,
};

fn transparent(rgb:vec3<f32>, flags:u32, frag:vec4<f32>) -> XRay {
    let flash=select(0.0,view.eye.w,(flags&TRANSFER)!=0u);
    let color=mix(rgb,TRANSFER_COLOR,flash);
    let alpha=clamp(view.style.x,0.0,1.0);
    // Perspective clip W is linear view depth. Orthographic depth starts at the near plane.
    let z=select(1.0/frag.w,frag.z*view.style.y,view.style.y>0.0);
    let a=abs(z)/5.0;
    let b=abs(z)/200.0;
    let b2=b*b;
    let weight=alpha*clamp(10.0/(1e-5+a*a+b2*b2*b2),0.01,300.0);
    return XRay(vec4(color*weight,alpha),weight);
}

@fragment fn mesh_transparent(in:Surface, @builtin(front_facing) front:bool) -> XRay {
    return transparent(mesh_rgb(in,front),in.state.z,in.clip);
}

@fragment fn detail_transparent(in:DetailFace) -> XRay {
    let rgb=detail_rgb(in);
    if (in.state.x & 2u) != 0u { discard; }
    return transparent(rgb,in.state.x,in.clip);
}

@fragment fn detail_face_fragment(in: DetailFace) -> Target {
    if (in.state.x & 2u) != 0u { discard; }
    let selected = (in.state.x & 1u) != 0u;
    let edit = (in.state.x & 4u) != 0u;
    if edit && !selected { discard; }
    return Target(vec4(select(vec3(0.43, 0.44, 0.47),EDIT_FACE,selected),
        select(1.0,0.2,edit)), select(in.state.y,0u,edit));
}

@fragment fn element_fragment(in: Line) -> Target {
    if view.flags.x == 0u && (in.state.x&SELECTED)!=0u { return Target(vec4(0.98,0.53,0.18,1.0),in.state.x); }
    let color=mix(vec3(0.10,0.10,0.12),TRANSFER_COLOR,select(0.0,view.eye.w,(in.state.y&TRANSFER)!=0u));
    return Target(vec4(color,1.0),in.state.x);
}

@vertex fn draft_vertex(@location(0) position: vec3<f32>) -> @builtin(position) vec4<f32> {
    var q=view.vp*vec4(position,1.0);
    q.z-=0.00018*q.w;
    return q;
}

@fragment fn draft_fragment() -> Target {
    return Target(vec4(1.0,0.6,0.25,1.0),0u);
}

@vertex fn draft_dot_vertex(@builtin(vertex_index) vertex:u32,@location(0) position:vec3<f32>,
                            @location(1) selected:u32) -> Line {
    var q=view.vp*vec4(position,1.0);
    q.z-=0.0002*q.w;
    return Line(vec4(q.xy+POINT_QUAD[vertex]*view.pixel_grid.xy*3.0*q.w,q.zw),vec2(selected,0u));
}

@fragment fn draft_dot_fragment(in:Line) -> Target {
    return Target(vec4(select(vec3(0.68,0.68,0.70),TRANSFER_COLOR,in.state.x!=0u),1.0),0u);
}

struct DraftSurface {
    @builtin(position) clip:vec4<f32>,
    @location(0) position:vec3<f32>,
};

@vertex fn draft_surface_vertex(@location(0) position:vec3<f32>) -> DraftSurface {
    var q=view.vp*vec4(position,1.0);
    q.z-=0.00008*q.w;
    return DraftSurface(q,position);
}

fn draft_rgb(in:DraftSurface) -> vec3<f32> {
    let normal=normalize(cross(dpdx(in.position),dpdy(in.position)));
    let light=normalize(vec3(-0.48,-0.63,0.61));
    return vec3(0.48,0.49,0.52)*(0.38+0.60*abs(dot(normal,light)));
}

@fragment fn draft_surface_fragment(in:DraftSurface) -> Target {
    return Target(surface_color(draft_rgb(in),0u),0u);
}

@fragment fn draft_surface_transparent(in:DraftSurface) -> XRay {
    return transparent(draft_rgb(in),0u,in.clip);
}

@fragment fn draft_surface_depth() -> Target {
    return Target(vec4(0.0),0u);
}

struct Screen {
    @builtin(position) position: vec4<f32>,
    @location(0) ndc: vec2<f32>,
};

@vertex fn screen_vertex(@builtin(vertex_index) index: u32) -> Screen {
    let ndc = array<vec2<f32>, 3>(vec2(-1.0,-1.0), vec2(3.0,-1.0), vec2(-1.0,3.0))[index];
    return Screen(vec4(ndc, 0.0, 1.0), ndc);
}

@group(0) @binding(1) var xray_accumulation:texture_2d<f32>;
@group(0) @binding(2) var xray_weight:texture_2d<f32>;

@fragment fn resolve_transparency(in:Screen) -> Target {
    let pixel=vec2<i32>(in.position.xy);
    let accum=textureLoad(xray_accumulation,pixel,0);
    let weight=textureLoad(xray_weight,pixel,0).r;
    return Target(vec4(accum.rgb/clamp(weight,1e-4,5e4),1.0-accum.a),0u);
}

struct GridColor {
    @location(0) rgba: vec4<f32>,
    @location(1) selection: u32,
    @builtin(frag_depth) depth: f32,
};

fn grid_line(p: vec2<f32>, scale: f32) -> f32 {
    let uv = p / scale;
    let d = abs(fract(uv + 0.5) - 0.5) / max(fwidth(uv), vec2(1e-7));
    return 1.0 - min(min(d.x, d.y), 1.0);
}

@fragment fn grid_fragment(in: Screen) -> GridColor {
    let a = view.inverse * vec4(in.ndc, 0.0, 1.0);
    let b = view.inverse * vec4(in.ndc, 1.0, 1.0);
    let start = a.xyz / a.w;
    let delta = b.xyz / b.w - start;
    let plane = view.flags.z;
    let t = -start[plane] / delta[plane];
    let p = start + delta * t;
    let uv = vec2(p[(plane + 1u) % 3u], p[(plane + 2u) % 3u]);
    let scale = view.pixel_grid.z;
    let subdivisions = view.pixel_grid.w;
    let fine = grid_line(uv, scale);
    let coarse = grid_line(uv, scale * subdivisions);
    let footprint = length(fwidth(uv));
    let soft = smoothstep(0.04, 0.35, footprint / scale);
    var alpha = mix(fine * 0.27 + coarse * 0.18, coarse * 0.36, soft);
    alpha *= 1.0 - smoothstep(0.18, 0.6, footprint / (scale * subdivisions));
    if (view.flags.y & 1u) == 0u { alpha = 0.0; }
    var color = vec3(0.51, 0.51, 0.54);
    let colors = array<vec3<f32>, 3>(vec3(0.76,0.26,0.30), vec3(0.40,0.65,0.21), vec3(0.22,0.47,0.84));
    let d = abs(uv) / max(fwidth(uv), vec2(1e-7));
    let axis_u = (plane + 1u) % 3u;
    let axis_v = (plane + 2u) % 3u;
    if d.y < 1.0 && (view.flags.y & (2u << axis_u)) != 0u { color = colors[axis_u]; alpha = max(alpha, 0.75 * (1.0 - d.y)); }
    if d.x < 1.0 && (view.flags.y & (2u << axis_v)) != 0u { color = colors[axis_v]; alpha = max(alpha, 0.75 * (1.0 - d.x)); }
    if !(t > 0.0 && t < 1.0) || !(alpha > 0.001) { discard; }
    let z = view.vp * vec4(p, 1.0);
    return GridColor(vec4(color,alpha),0u,z.z/z.w);
}
