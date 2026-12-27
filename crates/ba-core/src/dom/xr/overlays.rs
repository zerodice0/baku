use super::{Settings, vulkan::Eye};
use crate::{blend_bridge::BlendSidecar, dom::NativeEngine};
use ba_scene_graph::Id;
use bytemuck::{Pod, Zeroable};
use rustc_hash::{FxHashMap, FxHashSet};
use std::sync::Arc;
use wgpu as w;

pub(super) struct Display {
    source: Arc<BlendSidecar>,
    features: (i64, bool),
    pub materials: FxHashMap<Id, [f32; 3]>,
    pub selected: FxHashSet<Id>,
    pub active: Option<Id>,
    strokes: Vec<Stroke>,
}

impl Display {
    pub fn has_strokes(&self) -> bool { !self.strokes.is_empty() }
    fn features(settings: Settings) -> (i64, bool) {
        (settings.draw_flags & (super::DRAW_ANNOTATION | super::DRAW_SELECTION), !settings.realtime && settings.shade_color == 0)
    }

    pub fn matches(&self, engine: &NativeEngine, settings: Settings) -> bool {
        self.features == Self::features(settings) && Arc::ptr_eq(&self.source, &engine.doc.file)
    }

    pub fn capture(engine: &NativeEngine, settings: Settings) -> Self {
        let source = &engine.doc.file;
        let (flags, material) = Self::features(settings);
        let materials = if material {
            let ids = source.material_ids();
            source.blend().ids("MA").filter_map(|mat| {
                Some((*ids.get(&*mat.id_name())?, [mat.float("r"), mat.float("g"), mat.float("b")]))
            }).collect()
        } else { FxHashMap::default() };
        let (selected, active) = if flags & super::DRAW_SELECTION != 0 {
            (engine.selected_objects().unwrap_or_default().into_iter().map(|object| source.object_key(object.old())).collect(),
                engine.active_object().map(|object| source.object_key(object.old())))
        } else { (FxHashSet::default(), None) };
        let mut strokes = Vec::new();
        if flags & super::DRAW_ANNOTATION != 0 {
            if let Some(scene) = engine.active_scene().ok().and_then(|scene| engine.value(scene).ok()) {
                if let Some(data) = scene.follow("gpd") {
                    let frame = scene.int("r.cfra");
                    for layer in data.list("layers").filter(|layer| layer.int("flag") & 1 == 0) {
                        let Some(frame) = layer.list("frames").take_while(|v| v.int("framenum") <= frame).last() else { continue; };
                        let [r,g,b,_] = layer.floats::<4>("color");
                        let rgba = [r,g,b,layer.float("opacity")];
                        let width = layer.int("thickness").max(1) as f32;
                        for stroke in frame.list("strokes").filter(|stroke| stroke.int("flag") & 1 != 0) {
                            let Some(points) = stroke.follow("points") else { continue; };
                            let Some(first) = points.at(0) else { continue; };
                            let sample = |p: ba_blend::Value<'_>| [p.float("x"),p.float("y"),p.float("z"),p.float("pressure").max(0.01)*width];
                            let count = stroke.int("totpoints");
                            let mut previous = sample(first);
                            for i in 1..count as usize {
                                let Some(point) = points.at(i) else { break; };
                                let next = sample(point);
                                strokes.push(Stroke { start: previous, end: next, color: rgba });
                                previous = next;
                            }
                            if count == 1 || stroke.int("flag") & (1 << 7) != 0 {
                                strokes.push(Stroke { start: previous, end: sample(first), color: rgba });
                            }
                        }
                    }
                }
            }
        }
        Self { source: Arc::clone(source), features: (flags, material), materials, selected, active, strokes }
    }
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Stroke {
    start: [f32; 4],
    end: [f32; 4],
    color: [f32; 4],
}

const SHADER: &str = r#"
struct Eye { vp: mat4x4<f32>, inverse: mat4x4<f32>, preview: mat4x4<f32>, eye: vec4<f32>,
    pixel_grid: vec4<f32>, flags: vec4<u32> }
@group(0) @binding(0) var<uniform> eye: Eye;
struct Out { @builtin(position) clip: vec4<f32>, @location(0) color: vec4<f32> }
@vertex fn stroke(@builtin(vertex_index) i: u32, @location(0) a: vec4<f32>, @location(1) b: vec4<f32>,
    @location(2) color: vec4<f32>) -> Out {
    var start = eye.vp * vec4(a.xyz, 1.0);
    var end = eye.vp * vec4(b.xyz, 1.0);
    if start.z < 0.0 && end.z < 0.0 { return Out(vec4(2.0, 2.0, 2.0, 1.0), color); }
    if start.z < 0.0 { start = mix(start, end, start.z / (start.z - end.z)); }
    if end.z < 0.0 { end = mix(end, start, end.z / (end.z - start.z)); }
    let size = eye.pixel_grid.xy;
    let delta = (end.xy / end.w - start.xy / start.w) * size;
    let length_sq = dot(delta, delta);
    let tangent = select(vec2(1.0, 0.0), delta * inverseSqrt(max(length_sq, 0.000001)), length_sq > 0.000001);
    let normal = vec2(-tangent.y, tangent.x);
    let at_end = i == 1u || i == 2u || i == 4u;
    let side = select(-1.0, 1.0, i == 2u || i == 4u || i == 5u);
    let cap = select(-1.0, 1.0, at_end);
    let width = select(a.w, b.w, at_end);
    var clip = select(start, end, at_end);
    clip = vec4(clip.xy + (normal*side+tangent*cap) * width / size * clip.w, clip.zw);
    return Out(clip,color);
}
fn output(rgb: vec3<f32>) -> vec3<f32> {
    if eye.flags.z == 0u { return rgb; }
    return select(pow((rgb+0.055)/1.055,vec3(2.4)),rgb/12.92,rgb<=vec3(0.04045));
}
@fragment fn paint(in: Out) -> @location(0) vec4<f32> { return vec4(output(in.color.rgb),in.color.a); }
@group(1) @binding(0) var outline_ids: texture_2d<u32>;
@vertex fn fullscreen(@builtin(vertex_index) i: u32) -> @builtin(position) vec4<f32> {
    return vec4(vec2(f32(i >> 1u), f32(i & 1u))*4.0-1.0, 0.0, 1.0);
}
@fragment fn outline(@builtin(position) p: vec4<f32>) -> @location(0) vec4<f32> {
    let xy = vec2<i32>(p.xy);
    let id = textureLoad(outline_ids, xy, 0).r;
    let directions = array(vec2(0,1), vec2(1,0), vec2(-1,0), vec2(0,-1));
    var edge = 0u;
    for (var i = 0u; i < 4u; i++) {
        let other = textureLoad(outline_ids, xy + directions[i], 0).r;
        if other != id { edge = max(edge, max(other,id)); }
    }
    if edge == 0u { discard; }
    let rgb = select(vec3(0.94,0.39,0.11),vec3(1.0,0.65,0.31),(edge & 0x80000000u) != 0u);
    return vec4(output(rgb),1.0);
}
"#;

pub(super) struct Annotations {
    pipeline: w::RenderPipeline,
    vertices: Option<w::Buffer>,
    count: u32,
}

impl Annotations {
    pub fn new(device: &w::Device, base: &w::BindGroupLayout, format: w::TextureFormat) -> Self {
        let shader = device.create_shader_module(w::ShaderModuleDescriptor { label: Some("XR scene overlays"), source: w::ShaderSource::Wgsl(SHADER.into()) });
        let layout=device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("XR annotation"), bind_group_layouts: &[Some(base)], immediate_size:0,
        });
        let pipeline=device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label:Some("XR annotation"),layout:Some(&layout),vertex:w::VertexState {module:&shader,entry_point:Some("stroke"),
                buffers:&[Some(w::VertexBufferLayout {array_stride:48,step_mode:w::VertexStepMode::Instance,
                    attributes:&w::vertex_attr_array![0=>Float32x4,1=>Float32x4,2=>Float32x4]})], compilation_options:Default::default()},
            fragment:Some(w::FragmentState {module:&shader,entry_point:Some("paint"),compilation_options:Default::default(),
                targets:&[Some(w::ColorTargetState {format,blend:Some(w::BlendState::ALPHA_BLENDING),write_mask:w::ColorWrites::ALL})]}),
            primitive:Default::default(),depth_stencil:Some(w::DepthStencilState {format:w::TextureFormat::Depth32Float,
                depth_write_enabled:Some(false),depth_compare:Some(w::CompareFunction::LessEqual),stencil:Default::default(),bias:Default::default()}),
            multisample:Default::default(),multiview_mask:None,cache:None,
        });
        Self { pipeline, vertices: None, count: 0 }
    }

    pub fn refresh(&mut self, device: &w::Device, display: &Display) {
        self.count = display.strokes.len() as u32;
        self.vertices = (self.count != 0).then(|| super::viewport::buffer(device, bytemuck::cast_slice(&display.strokes), w::BufferUsages::VERTEX));
    }

    pub fn draw(&self, pass: &mut w::RenderPass<'_>) {
        if let Some(vertices) = &self.vertices {
            pass.set_pipeline(&self.pipeline);
            pass.set_vertex_buffer(0, vertices.slice(..));
            pass.draw(0..6, 0..self.count);
        }
    }
}

pub(super) struct Outlines {
    pub textures: [(w::TextureView, w::BindGroup);2],
    pub composite: w::RenderPipeline,
}

impl Outlines {
    pub fn new(device: &w::Device, eyes: &[Eye;2], base: &w::BindGroupLayout, format: w::TextureFormat) -> Self {
        let shader = device.create_shader_module(w::ShaderModuleDescriptor {label:Some("XR selection outline"),source:w::ShaderSource::Wgsl(SHADER.into())});
        let binding = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {label:Some("XR selection ID"),entries:&[
            w::BindGroupLayoutEntry {binding:0,visibility:w::ShaderStages::FRAGMENT,ty:w::BindingType::Texture {
                sample_type:w::TextureSampleType::Uint,view_dimension:w::TextureViewDimension::D2,multisampled:false,
            },count:None},
        ]});
        let layout=device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label:Some("XR selection outline"), bind_group_layouts:&[Some(base),Some(&binding)], immediate_size:0,
        });
        let composite=device.create_render_pipeline(&w::RenderPipelineDescriptor {
            label:Some("XR selection outline"),layout:Some(&layout),vertex:w::VertexState {module:&shader,entry_point:Some("fullscreen"),
                buffers:&[],compilation_options:Default::default()},
            fragment:Some(w::FragmentState {module:&shader,entry_point:Some("outline"),compilation_options:Default::default(),
                targets:&[Some(w::ColorTargetState {format,blend:Some(w::BlendState::ALPHA_BLENDING),write_mask:w::ColorWrites::ALL})]}),
            primitive:Default::default(),depth_stencil:None,multisample:Default::default(),multiview_mask:None,cache:None,
        });
        let textures=std::array::from_fn(|i| {
            let [width,height]=[eyes[i].rect.extent.width as u32, eyes[i].rect.extent.height as u32];
            let tex=device.create_texture(&w::TextureDescriptor {label:Some("XR selection ID"),size:w::Extent3d {width,height,depth_or_array_layers:1},
                mip_level_count:1,sample_count:1,dimension:w::TextureDimension::D2,format:w::TextureFormat::R32Uint,
                usage:w::TextureUsages::RENDER_ATTACHMENT|w::TextureUsages::TEXTURE_BINDING,view_formats:&[]});
            let view=tex.create_view(&Default::default());
            let bindings=device.create_bind_group(&w::BindGroupDescriptor {label:Some("XR selection ID"),layout:&binding,
                entries:&[w::BindGroupEntry {binding:0,resource:w::BindingResource::TextureView(&view)}]});
            (view,bindings)
        });
        Self { textures, composite }
    }
}
