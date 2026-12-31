use super::{edit_preview::{Dot,Draft},transport::{Detail, Mesh, Scene}};
use ba_ui_rpc::bku2::{transform::{MeshPositions,StrokeDelta},viewport::{SELECTED,VISIBLE}};
use ba_ui_rpc::bku2::H;
use bytemuck::{Pod, Zeroable};
use eframe::{egui_wgpu as bridge, wgpu as w};
use glam::{Mat4, Vec3, Vec4};
use std::collections::HashMap;
use std::cell::Cell;
use std::time::Instant;
use std::ops::Range;
use std::sync::{Arc,Mutex,atomic::{AtomicBool,Ordering}};

const COLOR: w::TextureFormat = w::TextureFormat::Rgba8Unorm;
const MASK: w::TextureFormat = w::TextureFormat::R32Uint;
const DEPTH: w::TextureFormat = w::TextureFormat::Depth32Float;
const ACCUMULATION: w::TextureFormat = w::TextureFormat::Rgba16Float;
const WEIGHT: w::TextureFormat = w::TextureFormat::R16Float;

#[derive(Clone,Copy)]
enum UploadClass { Slabs, Instances, Uniform, Sparse, Draft }

struct FrameStats {
    start:Instant,
    bytes:Cell<[usize;5]>,
    draws:Cell<usize>,
}

impl FrameStats {
    fn start()->Option<Self> {
        super::perf_enabled().then(||Self {start:Instant::now(),bytes:Cell::default(),draws:Cell::default()})
    }
    fn finish(&self,revision:u64,preview:u32) {
        let [slabs,instances,uniform,sparse,draft]=self.bytes.get();
        let draws=self.draws.get()+1; // The pane is composited even when its geometry is cached.
        let cpu_us=self.start.elapsed().as_micros();
        eprintln!("BA_VIEWPORT_FRAME rev={revision} cpu_us={cpu_us} draws={draws} slabs={slabs} instances={instances} uniform={uniform} sparse={sparse} draft={draft} preview={preview}");
    }
}

#[derive(Clone,Copy)]
struct Upload<'a> {
    queue:&'a w::Queue,
    stats:Option<&'a FrameStats>,
    class:UploadClass,
}

impl Upload<'_> {
    fn scope(self,class:UploadClass)->Self {Self {class,..self}}
    fn write_buffer(&self,buffer:&w::Buffer,offset:u64,bytes:&[u8]) {
        if let Some(stats)=self.stats {
            let mut counts=stats.bytes.get();
            counts[self.class as usize]+=bytes.len();
            stats.bytes.set(counts);
        }
        self.queue.write_buffer(buffer,offset,bytes);
    }
}

struct CountedPass<'a,'s> {
    pass:w::RenderPass<'a>,
    stats:Option<&'s FrameStats>,
}

impl<'a> std::ops::Deref for CountedPass<'a,'_> {
    type Target=w::RenderPass<'a>;
    fn deref(&self)->&Self::Target {&self.pass}
}

impl std::ops::DerefMut for CountedPass<'_,'_> {
    fn deref_mut(&mut self)->&mut Self::Target {&mut self.pass}
}

impl CountedPass<'_,'_> {
    fn draw(&mut self,vertices:Range<u32>,instances:Range<u32>) {
        if let Some(stats)=self.stats {stats.draws.set(stats.draws.get()+1);}
        self.pass.draw(vertices,instances);
    }
    fn draw_indexed(&mut self,indices:Range<u32>,base:i32,instances:Range<u32>) {
        if let Some(stats)=self.stats {stats.draws.set(stats.draws.get()+1);}
        self.pass.draw_indexed(indices,base,instances);
    }
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Pod, Zeroable)]
pub(super) struct ViewUniform {
    pub vp: [[f32; 4]; 4],
    pub inverse: [[f32; 4]; 4],
    pub preview: [[f32; 4]; 4],
    pub eye: [f32; 4],
    pub pixel_grid: [f32; 4],
    pub flags: [u32; 4],
    pub style: [f32;4],
    pub view_axes: [[f32; 4]; 3],
}

#[repr(C)]
#[derive(Clone, Copy, PartialEq, Pod, Zeroable)]
struct Instance {
    world: [[f32; 4]; 4],
    color: [f32; 4],
    state: [u32; 4],
}

pub(super) struct Pick {
    uv:[f32;2],
    color:bool,
    issued:AtomicBool,
    result:Mutex<Option<Result<Pixel,()>>>,
    context:egui::Context,
}

pub(super) struct Pixel {
    pub object:Option<u64>,
    pub rgba:[u8;4],
}

impl Pick {
    pub fn new(context:&egui::Context,rect:egui::Rect,point:egui::Pos2,color:bool)->Arc<Self> {
        let uv=[(point.x-rect.left())/rect.width(),(point.y-rect.top())/rect.height()];
        Arc::new(Self {uv,color,issued:AtomicBool::new(false),result:Mutex::new(None),context:context.clone()})
    }

    pub fn take(&self)->Option<Result<Pixel,()>> {self.result.lock().unwrap().take()}

    fn read(self:&Arc<Self>,pane:&Pane,device:&w::Device,encoder:&mut w::CommandEncoder) {
        if self.issued.swap(true,Ordering::Relaxed) {
            let _=device.poll(w::PollType::Poll);
            return;
        }
        let size=pane.size;
        let [x,y]=std::array::from_fn(|i|((self.uv[i]*size[i] as f32) as u32).min(size[i]-1));
        let staging=device.create_buffer(&w::BufferDescriptor {label:Some("Viewport pick pixel"),
            size:if self.color {8}else{4},usage:w::BufferUsages::MAP_READ|w::BufferUsages::COPY_DST,mapped_at_creation:false});
        for (offset,view) in [(0,&pane.mask),(4,&pane.color)].into_iter().take(1+usize::from(self.color)) {
            encoder.copy_texture_to_buffer(w::TexelCopyTextureInfo {
                origin:w::Origin3d {x,y,z:0},..view.texture().as_image_copy()
            },w::TexelCopyBufferInfo {buffer:&staging,layout:w::TexelCopyBufferLayout {
                offset,bytes_per_row:None,rows_per_image:None,
            }},w::Extent3d {width:1,height:1,depth_or_array_layers:1});
        }
        let pick=self.clone();
        let ids=pane.ids.clone();
        let mapped=staging.clone();
        encoder.map_buffer_on_submit(&staging,w::MapMode::Read,..,move |status| {
            let result=status.map_err(|_|()).and_then(|()| {
                let bytes=mapped.slice(..).get_mapped_range().map_err(|_|())?;
                let id=u32::from_le_bytes(bytes[..4].try_into().unwrap())&0x7fff_ffff;
                let object=id.checked_sub(1).and_then(|i|ids.get(i as usize).copied()).filter(|&id|id!=0);
                Ok(Pixel {object,rgba:if pick.color {bytes[4..8].try_into().unwrap()} else {[0;4]}})
            });
            mapped.unmap();
            *pick.result.lock().unwrap()=Some(result);
            pick.context.request_repaint();
        });
    }
}

pub(super) struct ColorPath {
    rect:egui::Rect,
    points:Vec<egui::Pos2>,
    issued:AtomicBool,
    result:Mutex<Option<Result<Vec<[u8;4]>,()>>>,
    context:egui::Context,
}

impl ColorPath {
    pub fn new(context:&egui::Context,rect:egui::Rect,points:Vec<egui::Pos2>)->Arc<Self> {
        Arc::new(Self {rect,points,issued:AtomicBool::new(false),result:Mutex::new(None),context:context.clone()})
    }

    pub fn take(&self)->Option<Result<Vec<[u8;4]>,()>> {self.result.lock().unwrap().take()}

    fn read(self:&Arc<Self>,pane:&Pane,device:&w::Device,encoder:&mut w::CommandEncoder) {
        if self.issued.swap(true,Ordering::Relaxed) {
            let _=device.poll(w::PollType::Poll);
            return;
        }
        let pixel=|point:egui::Pos2| {
            let uv=[(point.x-self.rect.left())/self.rect.width(),(point.y-self.rect.top())/self.rect.height()];
            std::array::from_fn(|i|((uv[i]*pane.size[i] as f32) as u32).min(pane.size[i]-1))
        };
        let Some((&first,rest))=self.points.split_first() else {return;};
        let mut pixels=vec![pixel(first)];
        let mut previous=pixels[0];
        for &point in rest {
            let next=pixel(point);
            super::rendered::pixel_line(previous,next,|p|pixels.push(p));
            previous=next;
        }
        let staging=device.create_buffer(&w::BufferDescriptor {label:Some("Viewport color path"),
            size:pixels.len() as u64*4,usage:w::BufferUsages::MAP_READ|w::BufferUsages::COPY_DST,mapped_at_creation:false});
        for (i,[x,y]) in pixels.into_iter().enumerate() {
            encoder.copy_texture_to_buffer(w::TexelCopyTextureInfo {
                origin:w::Origin3d {x,y,z:0},..pane.color.texture().as_image_copy()
            },w::TexelCopyBufferInfo {buffer:&staging,layout:w::TexelCopyBufferLayout {
                offset:i as u64*4,bytes_per_row:None,rows_per_image:None,
            }},w::Extent3d {width:1,height:1,depth_or_array_layers:1});
        }
        let path=self.clone();
        let mapped=staging.clone();
        encoder.map_buffer_on_submit(&staging,w::MapMode::Read,..,move |status| {
            let result=status.map_err(|_|()).and_then(|()| {
                let bytes=mapped.slice(..).get_mapped_range().map_err(|_|())?;
                Ok(bytes.as_chunks::<4>().0.to_vec())
            });
            mapped.unmap();
            *path.result.lock().unwrap()=Some(result);
            path.context.request_repaint();
        });
    }
}

pub(super) struct Preview {
    pub id: egui::Id,
    pub format: w::TextureFormat,
    pub size: egui::Vec2,
    pub scene: Arc<Scene>,
    pub view: ViewUniform,
    pub outline: bool,
    pub wire: bool,
    pub select_mode: u8,
    pub xray: bool,
    pub overlays: bool,
    pub extras: bool,
    pub face_dots: bool,
    pub bones: bool,
    pub draft: Option<Arc<Draft>>,
    pub mesh_positions: Option<Arc<MeshPositions>>,
    pub brush: Option<Arc<StrokeDelta>>,
    pub pick: Option<Arc<Pick>>,
    pub color_path:Option<Arc<ColorPath>>,
    pub python: Option<Arc<crate::python_draw::Layers>>,
}

struct Pane {
    size: [u32; 2],
    color: w::TextureView,
    mask: w::TextureView,
    depth: w::TextureView,
    composite: w::BindGroup,
    uniform: w::Buffer,
    uniform_group: w::BindGroup,
    last_view: Option<ViewUniform>,
    scene: Option<Arc<Scene>>,
    overlays: [bool; 5],
    rows: Vec<Instance>,
    batches: Vec<(H,Range<u32>,bool)>,
    authored: Vec<(u64,u32,u16,bool)>,
    instances: Option<w::Buffer>,
    draft: Option<Arc<Draft>>,
    mesh_positions: Option<Arc<MeshPositions>>,
    brush: Option<Arc<StrokeDelta>>,
    draft_buffer: Option<w::Buffer>,
    draft_ends: [u32;2],
    draft_dots:Option<w::Buffer>,
    draft_dot_ends:[u32;2],
    edit_mask: w::Buffer,
    mask_rows: Vec<[u32;2]>,
    mask_scratch: Vec<[u32;2]>,
    ids: Arc<[u64]>,
    transparency: Option<Transparency>,
    python:Option<Arc<crate::python_draw::Layers>>,
}

struct Transparency {
    accumulation:w::TextureView,
    weight:w::TextureView,
    resolve:w::BindGroup,
}

impl Transparency {
    fn new(device:&w::Device,size:[u32;2],layout:&w::BindGroupLayout)->Self {
        let accumulation=texture(device,size,ACCUMULATION,true);
        let weight=texture(device,size,WEIGHT,true);
        let resolve=device.create_bind_group(&w::BindGroupDescriptor {label:Some("Viewport X-ray"),layout,entries:&[
            w::BindGroupEntry {binding:1,resource:w::BindingResource::TextureView(&accumulation)},
            w::BindGroupEntry {binding:2,resource:w::BindingResource::TextureView(&weight)},
        ]});
        Self {accumulation,weight,resolve}
    }
}

struct GpuMesh {
    source: Arc<Mesh>,
    columns: [w::Buffer; 4],
    storage: w::BindGroup,
}

impl GpuMesh {
    fn draw(
        &self, pass: &mut CountedPass<'_, '_>, instances: &w::Buffer, range: Range<u32>,
        point_pipeline: &w::RenderPipeline, corner_pipeline: &w::RenderPipeline,
    ) {
        if self.source.corner_normals {
            pass.set_pipeline(corner_pipeline);
            pass.set_bind_group(1, &self.storage, &[]);
            pass.set_vertex_buffer(0, self.columns[1].slice(..));
            pass.set_vertex_buffer(1, instances.slice(..));
            pass.draw(0..self.source.indices, range);
        } else {
            pass.set_pipeline(point_pipeline);
            pass.set_vertex_buffer(0, self.columns[0].slice(..));
            pass.set_vertex_buffer(1, self.columns[1].slice(..));
            pass.set_vertex_buffer(2, instances.slice(..));
            pass.set_index_buffer(self.columns[2].slice(..), w::IndexFormat::Uint32);
            pass.draw_indexed(0..self.source.indices, 0, range);
        }
    }
}

const DETAIL_COLUMNS: [usize; 7] = [0, 1, 7, 8, 4, 5, 6];

struct GpuDetail {
    hashes: [H; 7],
    source: [super::transport::Bytes; 7],
    buffers: [w::Buffer; 7],
    bindings: w::BindGroup,
    bounds: [Vec3; 2],
}

struct Gpu {
    scene: Option<Arc<Scene>>,
    meshes: HashMap<H, GpuMesh>,
    group: w::BindGroupLayout,
    slab_group: w::BindGroupLayout,
    detail_group: w::BindGroupLayout,
    image_group: w::BindGroupLayout,
    details: HashMap<u64, GpuDetail>,
    surface: [w::RenderPipeline;2],
    corner_surface: [w::RenderPipeline;2],
    transparent_surface:w::RenderPipeline,
    transparent_corner_surface: w::RenderPipeline,
    transparent_detail:w::RenderPipeline,
    transparency_group:w::BindGroupLayout,
    resolve_transparency:w::RenderPipeline,
    edges: w::RenderPipeline,
    edges_xray: w::RenderPipeline,
    grid: w::RenderPipeline,
    detail_edges: [w::RenderPipeline; 2],
    detail_points: [w::RenderPipeline; 2],
    face_dots: [w::RenderPipeline;2],
    detail_faces: [w::RenderPipeline;2],
    selection_faces: [w::RenderPipeline; 2],
    draft: [w::RenderPipeline;2],
    draft_dot:[w::RenderPipeline;2],
    draft_surface:[w::RenderPipeline;2],
    transparent_draft:w::RenderPipeline,
    composite: w::RenderPipeline,
    panes: HashMap<egui::Id, Pane>,
    python_renderer:Option<ba_edit::python_draw::Renderer>,
}

fn buffer_entry(binding: u32, ty: w::BufferBindingType) -> w::BindGroupLayoutEntry {
    w::BindGroupLayoutEntry { binding, visibility: w::ShaderStages::VERTEX_FRAGMENT,
        ty: w::BindingType::Buffer { ty, has_dynamic_offset: false, min_binding_size: None }, count: None }
}

fn view_group(device:&w::Device,layout:&w::BindGroupLayout,uniform:&w::Buffer,mask:&w::Buffer)->w::BindGroup {
    device.create_bind_group(&w::BindGroupDescriptor {label:None,layout,entries:&[
        w::BindGroupEntry {binding:0,resource:uniform.as_entire_binding()},
        w::BindGroupEntry {binding:3,resource:mask.as_entire_binding()},
    ]})
}

fn texture_entry(binding: u32, sample_type: w::TextureSampleType) -> w::BindGroupLayoutEntry {
    w::BindGroupLayoutEntry { binding, visibility: w::ShaderStages::FRAGMENT,
        ty: w::BindingType::Texture { sample_type, view_dimension: w::TextureViewDimension::D2, multisampled: false }, count: None }
}

fn buffer(device: &w::Device, size: usize, usage: w::BufferUsages) -> w::Buffer {
    device.create_buffer(&w::BufferDescriptor { label: None, size: (size as u64).max(4).next_multiple_of(4),
        usage: usage | w::BufferUsages::COPY_DST, mapped_at_creation: false })
}

fn texture(device: &w::Device, size: [u32; 2], format: w::TextureFormat, sampled: bool) -> w::TextureView {
    device.create_texture(&w::TextureDescriptor { label: None,
        size: w::Extent3d { width: size[0], height: size[1], depth_or_array_layers: 1 },
        mip_level_count: 1, sample_count: 1, dimension: w::TextureDimension::D2, format,
        usage: w::TextureUsages::RENDER_ATTACHMENT | if sampled { w::TextureUsages::TEXTURE_BINDING|w::TextureUsages::COPY_SRC } else { w::TextureUsages::empty() },
        view_formats: &[], }).create_view(&Default::default())
}

fn depth(write: bool, compare: w::CompareFunction) -> w::DepthStencilState {
    w::DepthStencilState { format: DEPTH, depth_write_enabled: Some(write), depth_compare: Some(compare),
        stencil: w::StencilState::default(), bias: w::DepthBiasState::default() }
}

fn target(format: w::TextureFormat, blend: Option<w::BlendState>) -> Option<w::ColorTargetState> {
    Some(w::ColorTargetState { format, blend, write_mask: w::ColorWrites::ALL })
}

fn preserve_mask() -> Option<w::ColorTargetState> {
    Some(w::ColorTargetState { format: MASK, blend: None, write_mask: w::ColorWrites::empty() })
}

struct Pass<'a> {
    entries: (&'a str, &'a str),
    buffers: &'a [Option<w::VertexBufferLayout<'a>>],
    topology: w::PrimitiveTopology,
    depth: Option<w::DepthStencilState>,
    targets: &'a [Option<w::ColorTargetState>],
}

fn layout(device: &w::Device, groups: &[Option<&w::BindGroupLayout>]) -> w::PipelineLayout {
    device.create_pipeline_layout(&w::PipelineLayoutDescriptor { label: None, bind_group_layouts: groups, immediate_size: 0 })
}

fn pipeline(device: &w::Device, shader: &w::ShaderModule, layout: &w::PipelineLayout, p: Pass<'_>) -> w::RenderPipeline {
    device.create_render_pipeline(&w::RenderPipelineDescriptor { label: Some(p.entries.0), layout: Some(layout),
        vertex: w::VertexState { module: shader, entry_point: Some(p.entries.0), buffers: p.buffers, compilation_options: Default::default() },
        fragment: Some(w::FragmentState { module: shader, entry_point: Some(p.entries.1), targets: p.targets, compilation_options: Default::default() }),
        primitive: w::PrimitiveState { topology: p.topology, ..Default::default() }, depth_stencil: p.depth,
        multisample: Default::default(), multiview_mask: None, cache: None })
}

impl Gpu {
    fn new(device: &w::Device, format: w::TextureFormat) -> Self {
        let group = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("Viewport view"), entries: &[buffer_entry(0, w::BufferBindingType::Uniform),
                buffer_entry(3,w::BufferBindingType::Storage {read_only:true})] });
        let slab_group = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label: Some("Viewport slabs"),
            entries: &[0, 1, 2].map(|i| buffer_entry(i, w::BufferBindingType::Storage { read_only: true })) });
        let detail_group = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label: Some("Viewport authored slabs"),
            entries: &[0, 1, 2, 3, 4, 5, 6].map(|i| buffer_entry(i, w::BufferBindingType::Storage { read_only: true })) });
        let image_group = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor { label: Some("Viewport composite"),
            entries: &[texture_entry(0, w::TextureSampleType::Float { filterable: false }), texture_entry(1, w::TextureSampleType::Uint),
                buffer_entry(2, w::BufferBindingType::Uniform),buffer_entry(3,w::BufferBindingType::Storage {read_only:true})] });
        let shader = device.create_shader_module(w::ShaderModuleDescriptor { label: Some("Viewport"), source: w::ShaderSource::Wgsl(ba_core::VIEWPORT_SHADER_WGSL.into()) });
        let image = device.create_shader_module(w::ShaderModuleDescriptor { label: Some("Viewport composite"), source: w::ShaderSource::Wgsl(include_str!("composite.wgsl").into()) });
        const INSTANCE_ATTRIBUTES: [w::VertexAttribute; 6] = w::vertex_attr_array![2 => Float32x4, 3 => Float32x4, 4 => Float32x4, 5 => Float32x4, 6 => Float32x4, 7 => Uint32x4];
        let instance = || Some(w::VertexBufferLayout { array_stride: size_of::<Instance>() as u64, step_mode: w::VertexStepMode::Instance, attributes: &INSTANCE_ATTRIBUTES });
        let view_layout = layout(device, &[Some(&group)]);
        let element_layout = layout(device, &[Some(&group), Some(&slab_group)]);
        let detail_layout = layout(device, &[Some(&group), Some(&detail_group)]);
        let mesh_pass=|fragment,depth,targets|pipeline(device,&shader,&view_layout,Pass {
            entries:("mesh_vertex",fragment),topology:w::PrimitiveTopology::TriangleList,
            buffers:&[Some(w::VertexBufferLayout {array_stride:12,step_mode:w::VertexStepMode::Vertex,attributes:&w::vertex_attr_array![0=>Float32x3]}),
                Some(w::VertexBufferLayout {array_stride:12,step_mode:w::VertexStepMode::Vertex,attributes:&w::vertex_attr_array![1=>Float32x3]}),instance()],
            depth,targets,
        });
        let corner_pass = |fragment, depth, targets| pipeline(device, &shader, &element_layout, Pass {
            entries: ("corner_mesh_vertex", fragment), topology: w::PrimitiveTopology::TriangleList,
            buffers: &[Some(w::VertexBufferLayout { array_stride: 12, step_mode: w::VertexStepMode::Vertex,
                attributes: &w::vertex_attr_array![1=>Float32x3] }), instance()],
            depth, targets,
        });
        let main_targets=[target(COLOR,None),target(MASK,None)];
        let id_targets=[Some(w::ColorTargetState {format:COLOR,blend:None,write_mask:w::ColorWrites::empty()}),target(MASK,None)];
        let solid_depth=||Some(depth(true,w::CompareFunction::LessEqual));
        let surface=[mesh_pass("mesh_fragment",solid_depth(),&main_targets),mesh_pass("mesh_id",solid_depth(),&id_targets)];
        let corner_surface = [corner_pass("mesh_fragment", solid_depth(), &main_targets),
            corner_pass("mesh_id", solid_depth(), &id_targets)];
        let additive=w::BlendComponent {src_factor:w::BlendFactor::One,dst_factor:w::BlendFactor::One,operation:w::BlendOperation::Add};
        let reveal=w::BlendComponent {src_factor:w::BlendFactor::Zero,dst_factor:w::BlendFactor::OneMinusSrcAlpha,operation:w::BlendOperation::Add};
        let transparent_targets=[target(ACCUMULATION,Some(w::BlendState {color:additive,alpha:reveal})),
            target(WEIGHT,Some(w::BlendState {color:additive,alpha:additive}))];
        let transparent_surface=mesh_pass("mesh_transparent",None,&transparent_targets);
        let transparent_corner_surface = corner_pass("mesh_transparent", None, &transparent_targets);
        let transparency_group=device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {label:Some("Viewport X-ray"),
            entries:&[texture_entry(1,w::TextureSampleType::Float {filterable:false}),texture_entry(2,w::TextureSampleType::Float {filterable:false})]});
        let resolve_transparency=pipeline(device,&shader,&layout(device,&[Some(&transparency_group)]),Pass {
            entries:("screen_vertex","resolve_transparency"),buffers:&[],topology:w::PrimitiveTopology::TriangleList,
            depth:Some(depth(false,w::CompareFunction::Always)),
            targets:&[target(COLOR,Some(w::BlendState::ALPHA_BLENDING)),preserve_mask()],
        });
        let make_element = |vertex, topology, xray| pipeline(device, &shader, &element_layout, Pass { entries: (vertex, "element_fragment"),
            topology, buffers: &[instance()], depth: Some(depth(false, if xray { w::CompareFunction::Always } else { w::CompareFunction::LessEqual })), targets: &[target(COLOR, None), target(MASK,None)] });
        let edges = make_element("edge_vertex", w::PrimitiveTopology::LineList, false);
        let edges_xray = make_element("edge_vertex", w::PrimitiveTopology::LineList, true);
        let grid = pipeline(device, &shader, &view_layout, Pass { entries: ("screen_vertex", "grid_fragment"), buffers: &[],
            topology: w::PrimitiveTopology::TriangleList, depth: Some(depth(false, w::CompareFunction::LessEqual)),
            targets: &[target(COLOR, Some(w::BlendState::ALPHA_BLENDING)), preserve_mask()] });
        let make_detail = |entry, topology, compare| pipeline(device, &shader, &detail_layout, Pass {
            entries: (entry, "detail_fragment"), buffers: &[instance()], topology, depth: Some(depth(false, compare)),
            targets: &[target(COLOR, None), target(MASK,None)] });
        let detail_edges = [w::CompareFunction::LessEqual, w::CompareFunction::Always].map(|c| make_detail("detail_edge_vertex", w::PrimitiveTopology::LineList, c));
        let detail_points = [w::CompareFunction::LessEqual, w::CompareFunction::Always].map(|c| make_detail("detail_point_vertex", w::PrimitiveTopology::TriangleList, c));
        let face_dots=[w::CompareFunction::LessEqual,w::CompareFunction::Always]
            .map(|c|make_detail("face_dot_vertex",w::PrimitiveTopology::TriangleList,c));
        let detail_pass=|fragment,depth,targets|pipeline(device,&shader,&detail_layout,Pass {
            entries:("detail_face_vertex",fragment),buffers:&[instance()],topology:w::PrimitiveTopology::TriangleList,depth,targets,
        });
        let detail_faces=[detail_pass("detail_solid",solid_depth(),&main_targets),detail_pass("detail_id",solid_depth(),&id_targets)];
        let transparent_detail=detail_pass("detail_transparent",None,&transparent_targets);
        let selection_faces = [w::CompareFunction::LessEqual, w::CompareFunction::Always].map(|c| pipeline(device, &shader, &detail_layout,
            Pass { entries: ("detail_face_vertex", "detail_face_fragment"), buffers: &[instance()], topology: w::PrimitiveTopology::TriangleList,
                depth: Some(depth(false, c)), targets: &[target(COLOR, Some(w::BlendState::ALPHA_BLENDING)), preserve_mask()] }));
        let draft=[w::CompareFunction::LessEqual,w::CompareFunction::Always].map(|compare|pipeline(device,&shader,&view_layout,Pass {
            entries:("draft_vertex","draft_fragment"),topology:w::PrimitiveTopology::LineList,
            buffers:&[Some(w::VertexBufferLayout {array_stride:12,step_mode:w::VertexStepMode::Vertex,attributes:&w::vertex_attr_array![0=>Float32x3]})],
            depth:Some(depth(false,compare)),targets:&[target(COLOR,None),preserve_mask()],
        }));
        let draft_dot=[w::CompareFunction::LessEqual,w::CompareFunction::Always].map(|compare|pipeline(device,&shader,&view_layout,Pass {
            entries:("draft_dot_vertex","draft_dot_fragment"),topology:w::PrimitiveTopology::TriangleList,
            buffers:&[Some(w::VertexBufferLayout {array_stride:size_of::<Dot>() as u64,step_mode:w::VertexStepMode::Instance,
                attributes:&w::vertex_attr_array![0=>Float32x3,1=>Uint32]})],
            depth:Some(depth(false,compare)),targets:&[target(COLOR,None),preserve_mask()],
        }));
        let draft_faces=|fragment,depth,targets:&[Option<w::ColorTargetState>]|pipeline(device,&shader,&view_layout,Pass {
            entries:("draft_surface_vertex",fragment),topology:w::PrimitiveTopology::TriangleList,
            buffers:&[Some(w::VertexBufferLayout {array_stride:12,step_mode:w::VertexStepMode::Vertex,attributes:&w::vertex_attr_array![0=>Float32x3]})],
            depth,targets,
        });
        let draft_surface=[
            draft_faces("draft_surface_fragment",solid_depth(),&[target(COLOR,None),preserve_mask()]),
            draft_faces("draft_surface_depth",solid_depth(),&[id_targets[0].clone(),preserve_mask()]),
        ];
        let transparent_draft=draft_faces("draft_surface_transparent",None,&transparent_targets);
        let composite = pipeline(device, &image, &layout(device, &[Some(&image_group)]), Pass { entries: ("screen_vertex", if format.is_srgb() { "composite_linear" } else { "composite_gamma" }),
            buffers: &[], topology: w::PrimitiveTopology::TriangleList, depth: None,
            targets: &[target(format, Some(w::BlendState::PREMULTIPLIED_ALPHA_BLENDING))] });
        Self { meshes: HashMap::new(), details: HashMap::new(), scene: None, group, slab_group, detail_group, image_group,
            surface, corner_surface, transparent_surface, transparent_corner_surface, transparent_detail, transparency_group, resolve_transparency,
            edges, edges_xray, grid, detail_edges, detail_points, face_dots, detail_faces, selection_faces, draft,draft_dot,draft_surface,transparent_draft,
            composite, panes: HashMap::new(),python_renderer:None }
    }

    fn update_meshes(&mut self, device: &w::Device, queue: &Upload<'_>, scene: &Arc<Scene>) {
        // Camera, cursor and area packets can share the previous geometry.
        if self.scene.as_ref().is_some_and(|old| old.same_geometry(scene)) { return; }
        let mut candidates = None;
        for object in &scene.objects {
            if self.meshes.contains_key(&object.mesh) { continue; }
            let old = candidates.get_or_insert_with(|| {
                self.scene.iter().flat_map(|old| &old.objects)
                    .map(|object| (object.name.as_str(), object.mesh)).collect::<HashMap<_, _>>()
            }).get(object.name.as_str()).filter(|hash| !scene.meshes.contains_key(*hash))
                .and_then(|hash| self.meshes.remove(hash));
            let mesh = &scene.meshes[&object.mesh];
            let usage = [w::BufferUsages::VERTEX | w::BufferUsages::STORAGE, w::BufferUsages::VERTEX,
                w::BufferUsages::INDEX | w::BufferUsages::STORAGE, w::BufferUsages::STORAGE];
            let columns = std::array::from_fn(|i| {
                let bytes = &mesh.columns[i];
                if let Some(old) = old.as_ref().filter(|old| old.source.columns[i].len() == bytes.len()) {
                    if old.source.hashes[i] != mesh.hashes[i] {
                        let base = &old.source.columns[i];
                        const PAGE: usize = ba_ui_rpc::bku2::viewport::COLUMN_PATCH_PAGE;
                        let mut a = [0; PAGE];
                        let mut b = [0; PAGE];
                        let complete = bytes.visit_dirty_pages(base, |page| {
                            let len = page.len();
                            base.read_at(page.start, &mut a[..len]).expect("validated mesh page");
                            bytes.read_at(page.start, &mut b[..len]).expect("validated mesh page");
                            changed_pages(&a[..len], &b[..len], |r|
                                write_tail(queue, &old.columns[i], page.start + r.start, &b[r]));
                            true
                        });
                        if complete.is_none() {
                            update_ranges(queue, &old.columns[i], base, bytes);
                        }
                    }
                    old.columns[i].clone()
                } else {
                    let out = buffer(device, bytes.len(), usage[i]);
                    write_tail(queue, &out, 0, bytes);
                    out
                }
            });
            let storage = if let Some(old) = old.filter(|old| [0,2,3].into_iter().all(|i| old.columns[i] == columns[i])) {
                old.storage
            } else {
                device.create_bind_group(&w::BindGroupDescriptor { label: Some("Viewport mesh slabs"), layout: &self.slab_group,
                    entries: &[0, 2, 3].map(|i| w::BindGroupEntry { binding: match i { 0 => 0, 2 => 1, _ => 2 }, resource: columns[i].as_entire_binding() }) })
            };
            self.meshes.insert(object.mesh, GpuMesh { source: mesh.clone(), columns, storage });
        }
        self.meshes.retain(|hash, _| scene.meshes.contains_key(hash));
        let mut details = std::mem::take(&mut self.details);
        for object in scene.details.iter().filter(|d| !d.columns[0].is_empty()) {
            let id = object.object.id;
            let key = DETAIL_COLUMNS.map(|i| object.object.columns[i].hash);
            let previous = details.remove(&id);
            let entry = match previous {
                Some(entry) if entry.hashes == key => entry,
                previous => GpuDetail::update(device, queue, &self.detail_group, object, previous.as_ref()),
            };
            self.details.insert(id, entry);
        }
        self.scene = Some(scene.clone());
    }
}

impl GpuDetail {
    fn update(device: &w::Device, queue: &Upload<'_>, group: &w::BindGroupLayout, detail: &Detail, previous: Option<&Self>) -> Self {
        let hashes = DETAIL_COLUMNS.map(|i| detail.object.columns[i].hash);
        let source = DETAIL_COLUMNS.map(|i| detail.columns[i].clone());
        let buffers = std::array::from_fn(|i| {
            if let Some(old) = previous.filter(|o| o.source[i].len() == source[i].len()) {
                if old.hashes[i] != hashes[i] { update_ranges(queue, &old.buffers[i], &old.source[i], &source[i]); }
                old.buffers[i].clone()
            } else {
                let size = source[i].len().max(if i == 2 || i == 3 { 16 } else { 4 });
                let out = buffer(device, size, w::BufferUsages::STORAGE);
                write_tail(queue, &out, 0, &source[i]);
                out
            }
        });
        let bindings = if let Some(old) = previous.filter(|old| old.buffers == buffers) {
            old.bindings.clone()
        } else {
            device.create_bind_group(&w::BindGroupDescriptor { label: Some("Viewport authored object"), layout: group,
                entries: &std::array::from_fn::<_, 7, _>(|i| w::BindGroupEntry { binding: i as u32, resource: buffers[i].as_entire_binding() }) })
        };
        let bounds = previous.filter(|old| old.hashes[0] == hashes[0]).map_or_else(|| {
            let mut bounds = [Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)];
            for bytes in source[0].chunks_exact(12) {
                let xyz = Vec3::from_array(std::array::from_fn(|i| f32::from_le_bytes(bytes[i*4..i*4+4].try_into().unwrap())));
                bounds = [bounds[0].min(xyz), bounds[1].max(xyz)];
            }
            bounds
        }, |old| old.bounds);
        Self { hashes, source, buffers, bindings, bounds }
    }
}

fn write_tail(queue: &Upload<'_>, buffer: &w::Buffer, offset: usize, bytes: &[u8]) {
    let aligned = bytes.len() & !3;
    if aligned != 0 { queue.write_buffer(buffer, offset as u64, &bytes[..aligned]); }
    if aligned != bytes.len() {
        let mut tail = [0; 4];
        tail[..bytes.len() - aligned].copy_from_slice(&bytes[aligned..]);
        queue.write_buffer(buffer, (offset + aligned) as u64, &tail);
    }
}

fn update_ranges(queue: &Upload<'_>, buffer: &w::Buffer, old: &[u8], new: &[u8]) {
    changed_pages(old,new,|range|write_tail(queue,buffer,range.start,&new[range]));
}

// A staging write costs more than copying a few unchanged words. Trim each
// dirty page to its first and last changed word, then join nearby ranges.
// Translating one component of every vertex produces one write, not one per vertex.
fn changed_pages(old:&[u8],new:&[u8],mut write:impl FnMut(Range<usize>)) {
    const PAGE:usize=4096;
    const MERGE_GAP:usize=256;
    debug_assert_eq!(old.len(),new.len());
    let mut pending:Option<Range<usize>>=None;
    for (page,(a,b)) in old.chunks(PAGE).zip(new.chunks(PAGE)).enumerate() {
        if a==b {continue;}
        let words=||a.chunks(4).zip(b.chunks(4));
        let first=words().position(|(a,b)|a!=b).unwrap();
        let last=words().rposition(|(a,b)|a!=b).unwrap();
        let start=page*PAGE+4*first;
        let end=page*PAGE+(4*(last+1)).min(b.len());
        if let Some(range)=pending.as_mut().filter(|range|start-range.end<=MERGE_GAP) {
            range.end=end;
        }else if let Some(range)=pending.replace(start..end) {
            write(range);
        }
    }
    if let Some(range)=pending {write(range);}
}

#[cfg(test)]
mod range_tests {
    use super::changed_pages;

    #[test]
    fn position_updates_coalesce_dense_changes_and_keep_sparse_pages_disjoint() {
        let old=vec![0; 16_387];
        let mut new=old.clone();
        for position in new.chunks_exact_mut(12) {position[4]=1;}
        let mut patches=Vec::new();
        changed_pages(&old,&new,|range|patches.push(range));
        assert_eq!(patches,[4..16_376]);

        new.fill(0);
        new[1]=1;
        new[16_386]=1;
        patches.clear();
        changed_pages(&old,&new,|range|patches.push(range));
        assert_eq!(patches,[0..4,16_384..16_387]);
    }
}

fn composite_group(device:&w::Device,layout:&w::BindGroupLayout,color:&w::TextureView,mask:&w::TextureView,
    uniform:&w::Buffer,instances:&w::Buffer) -> w::BindGroup
{
    device.create_bind_group(&w::BindGroupDescriptor {label:Some("Viewport composite"),layout,entries:&[
        w::BindGroupEntry {binding:0,resource:w::BindingResource::TextureView(color)},
        w::BindGroupEntry {binding:1,resource:w::BindingResource::TextureView(mask)},
        w::BindGroupEntry {binding:2,resource:uniform.as_entire_binding()},
        w::BindGroupEntry {binding:3,resource:instances.as_entire_binding()},
    ]})
}

impl Pane {
    fn new(gpu: &Gpu, device: &w::Device, size: [u32; 2]) -> Self {
        let color = texture(device, size, COLOR, true);
        let mask = texture(device, size, MASK, true);
        let depth = texture(device, size, DEPTH, false);
        let uniform = buffer(device, size_of::<ViewUniform>(), w::BufferUsages::UNIFORM);
        let edit_mask=buffer(device,16,w::BufferUsages::STORAGE);
        let uniform_group=view_group(device,&gpu.group,&uniform,&edit_mask);
        let instances=buffer(device,size_of::<Instance>(),w::BufferUsages::VERTEX|w::BufferUsages::STORAGE);
        let composite=composite_group(device,&gpu.image_group,&color,&mask,&uniform,&instances);
        Self { size, color, mask, depth, composite, uniform, uniform_group, last_view: None, scene:None,
            overlays:[false;5], rows:Vec::new(),batches:Vec::new(),authored:Vec::new(),instances:Some(instances),
            draft:None,mesh_positions:None,brush:None,draft_buffer:None,draft_ends:[0;2],
            draft_dots:None,draft_dot_ends:[0;2],
            edit_mask,mask_rows:Vec::new(),mask_scratch:Vec::new(),ids:Arc::from([]),transparency:None,python:None }
    }

    fn update_draft(&mut self,device:&w::Device,upload:Upload<'_>,layout:&w::BindGroupLayout,next:Option<&Arc<Draft>>,
        positions:Option<&Arc<MeshPositions>>,brush:Option<&Arc<StrokeDelta>>,objects:usize,
        same_draft:bool,same_positions:bool,same_brush:bool,same_rows:bool) {
        let masks_unchanged=same_rows&&same_positions&&same_brush&&match (self.draft.as_ref(),next) {
            (None,None)=>true,
            (Some(old),Some(new))=>old.len()==new.len()&&old.iter().zip(new.iter()).all(|(a,b)|Arc::ptr_eq(&a.mask,&b.mask)),
            _=>false,
        };
        if !masks_unchanged {
            let queue=upload.scope(UploadClass::Sparse);
            let rows=&mut self.mask_scratch;
            let object_row=|object|self.ids[objects..].binary_search(&object).ok().map(|i|(objects+i+1) as u32);
            let paint=brush.and_then(|brush|object_row(brush.object).map(|row|(brush,row)));
            rows.clear();
            rows.extend([[0,0],[0,0]]);
            for patch in next.into_iter().flat_map(|draft|draft.iter()) {
                // Draw rows for detail geometry keep the subscription's object ID order.
                let Some(row)=object_row(patch.mask.object).map(|row|row<<2) else {continue;};
                rows.extend(patch.mask.edges.iter().map(|&edge|[row,edge]));
                rows.extend(patch.mask.faces.iter().map(|&face|[row|1,face]));
                rows.extend(patch.mask.points.iter().map(|&point|[row|2,point]));
            }
            rows[2..].sort_unstable();
            let start=rows.len();
            rows[0][0]=(start-2) as u32;
            for (object,vertices) in positions.into_iter().flat_map(|positions|positions.iter()) {
                let Some(row)=object_row(*object) else {continue;};
                for &(index,[x,y,z]) in vertices {
                    rows.extend([[row,index],[x.to_bits(),y.to_bits()],[z.to_bits(),0]]);
                }
            }
            if let Some((brush,row))=paint {
                for &(index,[x,y,z]) in &brush.positions {
                    rows.extend([[row,index],[x.to_bits(),y.to_bits()],[z.to_bits(),0]]);
                }
            }
            let (positions,_)=rows[start..].as_chunks_mut::<3>();
            positions.sort_unstable_by_key(|r|r[0]);
            rows[0][1]=positions.len() as u32;
            if let Some((brush,row))=paint {
                rows[1]=[brush.colors.len() as u32,brush.masks.len() as u32];
                for &(index,[r,g,b,a]) in &brush.colors {
                    rows.extend([[row,index],[r.to_bits(),g.to_bits()],[b.to_bits(),a.to_bits()]]);
                }
                for &(index,[mask]) in &brush.masks {
                    rows.extend([[row,index],[mask.to_bits(),0]]);
                }
            }
            let bytes=bytemuck::cast_slice(rows.as_slice());
            if self.edit_mask.size()<bytes.len() as u64 {
                self.edit_mask=buffer(device,bytes.len().next_power_of_two(),w::BufferUsages::STORAGE);
                self.uniform_group=view_group(device,layout,&self.uniform,&self.edit_mask);
                queue.write_buffer(&self.edit_mask,0,bytes);
            } else {
                let previous=bytemuck::cast_slice(&self.mask_rows);
                let shared=bytes.len().min(previous.len());
                update_ranges(&queue,&self.edit_mask,&previous[..shared],&bytes[..shared]);
                if shared<bytes.len() {queue.write_buffer(&self.edit_mask,shared as u64,&bytes[shared..]);}
            }
            std::mem::swap(&mut self.mask_rows,&mut self.mask_scratch);
        }
        self.mesh_positions=positions.cloned();
        self.brush=brush.cloned();
        if same_draft {return;}
        self.draft=next.cloned();
        let queue=upload.scope(UploadClass::Draft);
        let Some(draft)=next else {
            self.draft_ends=[0;2];
            self.draft_dot_ends=[0;2];
            return;
        };
        let points=draft.iter().map(|p|p.dots[0].len() as u32).sum::<u32>();
        let dots=points+draft.iter().map(|p|p.dots[1].len() as u32).sum::<u32>();
        self.draft_dot_ends=[points,dots];
        if dots!=0 {
            let size=dots as usize*size_of::<Dot>();
            if self.draft_dots.as_ref().is_none_or(|b|b.size()<size as u64) {
                self.draft_dots=Some(buffer(device,size.next_power_of_two(),w::BufferUsages::VERTEX));
            }
            let target=self.draft_dots.as_ref().unwrap();
            let mut offset=0;
            for domain in 0..2 {
                for patch in draft.iter() {
                    let bytes:&[u8]=bytemuck::cast_slice(&patch.dots[domain]);
                    if bytes.is_empty() {continue;}
                    queue.write_buffer(target,offset,bytes);
                    offset+=bytes.len() as u64;
                }
            }
        }
        let face_count=draft.iter().map(|patch|patch.face_end).sum::<u32>();
        let vertex_count=draft.iter().map(|patch|patch.vertices.len() as u32).sum::<u32>();
        self.draft_ends=[face_count,vertex_count];
        if vertex_count==0 {return;}
        let size=vertex_count as usize*12;
        if self.draft_buffer.as_ref().is_none_or(|b|b.size()<size as u64) {
            self.draft_buffer=Some(buffer(device,size.next_power_of_two(),w::BufferUsages::VERTEX));
        }
        let target=self.draft_buffer.as_ref().unwrap();
        let (mut face,mut edge)=(0,face_count);
        for patch in draft.iter() {
            let (triangles,edges)=patch.vertices.split_at(patch.face_end as usize);
            if !triangles.is_empty() {queue.write_buffer(target,u64::from(face)*12,bytemuck::cast_slice(triangles));}
            if !edges.is_empty() {queue.write_buffer(target,u64::from(edge)*12,bytemuck::cast_slice(edges));}
            face+=patch.face_end;
            edge+=edges.len() as u32;
        }
    }

    fn update_only_selection(&mut self,queue:&Upload<'_>,scene:&Scene) {
        let Some(output)=&self.instances else {return;};
        for (i,(row,object)) in self.rows.iter_mut().zip(&scene.objects).enumerate() {
            let selected=object.mode&1==0 && object.flags&SELECTED!=0;
            let previous=row.state[0];
            let next=(previous&0x7fff_ffff)|(u32::from(selected)<<31);
            if previous!=next {
                row.state[0]=next;
                let offset=(i*size_of::<Instance>()+std::mem::offset_of!(Instance,state)) as u64;
                queue.write_buffer(output,offset,bytemuck::bytes_of(&next));
            }
        }
    }

    fn update_rows(&mut self, device: &w::Device, queue: &Upload<'_>, layout:&w::BindGroupLayout, rows: Vec<Instance>) {
        if rows == self.rows { return; }
        let bytes: &[u8] = bytemuck::cast_slice(&rows);
        if self.instances.as_ref().is_none_or(|b| b.size() < bytes.len() as u64) {
            let output = buffer(device, bytes.len(), w::BufferUsages::VERTEX|w::BufferUsages::STORAGE);
            if !bytes.is_empty() { queue.write_buffer(&output, 0, bytes); }
            self.composite=composite_group(device,layout,&self.color,&self.mask,&self.uniform,&output);
            self.instances = Some(output);
        } else if let Some(out) = &self.instances {
            let old = bytemuck::cast_slice(&self.rows);
            let shared = bytes.len().min(old.len());
            update_ranges(queue, out, &old[..shared], &bytes[..shared]);
            if shared != bytes.len() { queue.write_buffer(out, shared as u64, &bytes[shared..]); }
        }
        self.rows = rows;
    }
}

// Edit, sculpt and paint modes draw their own selection overlays.
fn outline_flag(mode:u32) -> u32 {
    const EDIT_PAINT_SCULPT:u32=0b11111 | (0b1_1111<<8);
    u32::from(mode&EDIT_PAINT_SCULPT!=0)<<2
}

fn inside(m: Mat4, [lo, hi]: [Vec3; 2]) -> bool {
    let r = m.transpose();
    let center = (lo + hi) * 0.5;
    let extent = (hi - lo) * 0.5;
    let visible = |plane: Vec4| plane.truncate().dot(center) + plane.w + plane.truncate().abs().dot(extent) >= 0.0;
    [r.w_axis + r.x_axis, r.w_axis - r.x_axis, r.w_axis + r.y_axis, r.w_axis - r.y_axis, r.z_axis, r.w_axis - r.z_axis].into_iter().all(visible)
}

fn python_view_pass(encoder:&mut w::CommandEncoder,pane:&Pane,draws:&[ba_edit::python_draw::Draw],color:w::LoadOp<w::Color>,depth:w::LoadOp<f32>) {
    let mut pass=encoder.begin_render_pass(&w::RenderPassDescriptor{label:Some("Python View3D drawing"),
        color_attachments:&[Some(w::RenderPassColorAttachment{view:&pane.color,depth_slice:None,resolve_target:None,
            ops:w::Operations{load:color,store:w::StoreOp::Store}})],
        depth_stencil_attachment:Some(w::RenderPassDepthStencilAttachment{view:&pane.depth,
            depth_ops:Some(w::Operations{load:depth,store:w::StoreOp::Store}),stencil_ops:None}),
        timestamp_writes:None,occlusion_query_set:None,multiview_mask:None});
    ba_edit::python_draw::paint(&mut pass,draws,[0,0]);
}

impl bridge::CallbackTrait for Preview {
    fn prepare(&self, device: &w::Device, queue: &w::Queue, screen: &bridge::ScreenDescriptor,
        encoder: &mut w::CommandEncoder, resources: &mut bridge::CallbackResources) -> Vec<w::CommandBuffer> {
        if resources.get::<Gpu>().is_none() { resources.insert(Gpu::new(device, self.format)); }
        let gpu = resources.get_mut::<Gpu>().unwrap();
        let stats=FrameStats::start();
        let upload=Upload {queue,stats:stats.as_ref(),class:UploadClass::Slabs};
        gpu.update_meshes(device, &upload, &self.scene);
        let size = [self.size.x, self.size.y].map(|p| (p * screen.pixels_per_point).round().max(1.0) as u32);
        if gpu.panes.get(&self.id).is_none_or(|p| p.size != size) {
            gpu.panes.insert(self.id, Pane::new(gpu, device, size));
        }
        let pane = gpu.panes.get_mut(&self.id).unwrap();
        let mut view = self.view;
        view.pixel_grid[..2].copy_from_slice(&size.map(|s| 1.0 / s as f32));
        if self.outline { view.flags[1] |= 16; }
        let overlays=[self.overlays,self.extras,self.xray,self.face_dots,self.bones];
        if self.overlays && !self.xray && self.view.flags[0]==1 { view.flags[1] |= 64; }
        let transfer_id=self.scene.mode_transfer.map(|(transfer,_)|transfer.object);
        let same_scene=pane.scene.as_ref().is_some_and(|old| old.same_geometry(&self.scene)
            && old.select_mode==self.scene.select_mode
            && old.mode_transfer.map(|(transfer,_)|transfer.object)==transfer_id);
        let same_draft=match (&pane.draft,&self.draft) {
            (Some(a),Some(b))=>Arc::ptr_eq(a,b),(None,None)=>true,_=>false,
        };
        let same_python=match (&pane.python,&self.python) {
            (Some(a),Some(b))=>Arc::ptr_eq(a,b),(None,None)=>true,_=>false,
        };
        let same_positions=match (&pane.mesh_positions,&self.mesh_positions) {
            (Some(a),Some(b))=>Arc::ptr_eq(a,b),(None,None)=>true,_=>false,
        };
        let same_brush=match (&pane.brush,&self.brush) {
            (Some(a),Some(b))=>Arc::ptr_eq(a,b),(None,None)=>true,_=>false,
        };
        let selection_only=!same_scene && view.flags[0]==1 && view.flags[3]==0 && !self.xray
            && self.mesh_positions.is_none() && self.brush.is_none() && self.draft.is_none()
            && pane.scene.as_ref().is_some_and(|scene|scene.same_solid_image(&self.scene));
        if pane.last_view==Some(view) && pane.overlays==overlays && (same_scene||selection_only) && same_draft && same_positions && same_brush && same_python {
            if selection_only {
                pane.update_only_selection(&upload.scope(UploadClass::Instances),&self.scene);
                pane.scene=Some(self.scene.clone());
            }
            if let Some(pick)=&self.pick {pick.read(pane,device,encoder);}
            if let Some(path)=&self.color_path {path.read(pane,device,encoder);}
            if let Some(stats)=&stats {stats.finish(self.scene.revision,view.flags[3]);}
            return Vec::new();
        }
        pane.python=self.python.clone();
        let python=self.python.as_ref().filter(|layers|layers.matches(size));
        let (pre,post)=python.map_or_else(||(Vec::new(),Vec::new()),|layers|{
            if layers.pre.is_empty()&&layers.post.is_empty(){return (Vec::new(),Vec::new());}
            let renderer=gpu.python_renderer.get_or_insert_with(||ba_edit::python_draw::Renderer::new(device,COLOR,Some(DEPTH)));
            let mut prepare=|batches:&[ba_edit::python_draw::Batch]|renderer.prepare(device,queue,batches,size,64*1024*1024)
                .unwrap_or_else(|error|{layers.remember_error(error);Vec::new()});
            (prepare(&layers.pre),prepare(&layers.post))
        });
        let rebuild_rows=!same_scene || pane.overlays[1]!=overlays[1] || pane.overlays[4]!=overlays[4];
        pane.overlays=overlays;
        if !same_scene {pane.scene=Some(self.scene.clone());}
        if pane.last_view != Some(view) {
            upload.scope(UploadClass::Uniform).write_buffer(&pane.uniform,0,bytemuck::bytes_of(&view));
            pane.last_view = Some(view);
        }
        let vp = Mat4::from_cols_array_2d(&view.vp);
        let preview = Mat4::from_cols_array_2d(&view.preview);
        let mut rows=rebuild_rows.then(||Vec::with_capacity(self.scene.objects.len()+self.scene.details.len()));
        let mut ids=rebuild_rows.then(||Vec::with_capacity(self.scene.objects.len()+self.scene.details.len()));
        let mut batches=std::mem::take(&mut pane.batches);
        batches.clear();
        let transfer_bit=|id|u32::from(transfer_id==Some(id))<<31;
        for (index, object) in self.scene.objects.iter().enumerate() {
            let selected = object.flags&SELECTED!=0;
            let authored=object.mode&(1|2|4|8)!=0;
            let edit=object.mode&1!=0;
            let row=index as u32;
            if let Some(rows)=&mut rows {
                let state=(row+1)|(u32::from(selected&&!edit)<<31);
                ids.as_mut().unwrap().push(object.id);
                rows.push(Instance {world:object.world.to_cols_array_2d(),color:object.color,
                    state:[state,u32::from(edit),transfer_bit(object.id),outline_flag(object.mode)]});
            }
            let model = if selected && !edit && view.flags[3] == 1 { preview * object.world } else { object.world };
            if !inside(vp * model, gpu.meshes[&object.mesh].source.bounds) { continue; }
            match batches.last_mut() {
                Some((mesh,range,mode)) if *mesh==object.mesh && *mode==authored && range.end==row=>range.end+=1,
                _=>batches.push((object.mesh,row..row+1,authored)),
            }
        }
        let mut authored=std::mem::take(&mut pane.authored);
        authored.clear();
        let mut row=self.scene.objects.len() as u32;
        for detail in &self.scene.details {
            let object = &detail.object;
            let Some(g) = gpu.details.get(&object.id) else { continue; };
            if object.flags & VISIBLE == 0 {continue;}
            let edit = object.mode & 1 != 0;
            if object.kind==25 && !self.bones || matches!(object.kind,0|10|11|29) && !self.extras && object.mode==0 {continue;}
            let world = Mat4::from_cols_array(&object.world);
            let index=row;
            row+=1;
            let selected = object.flags & SELECTED != 0 && !edit;
            let model = if selected && view.flags[3] == 1 { preview * world } else { world };
            if let Some(rows)=&mut rows {
                let id=(index+1)|(u32::from(selected)<<31);
                ids.as_mut().unwrap().push(object.id);
                rows.push(Instance {world:world.to_cols_array_2d(),color:object.color,
                    state:[id,u32::from(edit),u32::from(object.kind)|transfer_bit(object.id),
                        u32::from(!edit&&!g.source[2].is_empty())|u32::from(object.mode&2!=0)<<1|outline_flag(object.mode)]});
            }
            let previewed=edit&&(view.flags[3]==2||self.mesh_positions.is_some()) ||
                self.brush.as_ref().is_some_and(|brush|brush.object==object.id);
            if !previewed && !inside(vp*model,g.bounds) {continue;}
            authored.push((object.id,index,object.kind,edit));
        }
        if let Some((rows,ids))=rows.zip(ids) {
            pane.update_rows(device,&upload.scope(UploadClass::Instances),&gpu.image_group,rows);
            pane.ids=ids.into();
        }
        if !same_draft || !same_positions || !same_brush || rebuild_rows {
            pane.update_draft(device,upload,&gpu.group,self.draft.as_ref(),self.mesh_positions.as_ref(),self.brush.as_ref(),self.scene.objects.len(),
                same_draft,same_positions,same_brush,!rebuild_rows);
        }
        let [draft_face_end,draft_end]=pane.draft_ends;
        fn attachment<'a>(view: &'a w::TextureView, color: w::Color) -> Option<w::RenderPassColorAttachment<'a>> {
            Some(w::RenderPassColorAttachment { view, depth_slice: None, resolve_target: None,
                ops: w::Operations { load: w::LoadOp::Clear(color), store: w::StoreOp::Store } })
        }
        let layered=self.xray && view.flags[0]==1 && view.flags[1]&32==0;
        if layered {
            let buffers=pane.transparency.get_or_insert_with(||Transparency::new(device,size,&gpu.transparency_group));
            let pass=encoder.begin_render_pass(&w::RenderPassDescriptor {label:Some("3D viewport X-ray layers"),
                color_attachments:&[attachment(&buffers.accumulation,w::Color {a:1.0,..w::Color::TRANSPARENT}),
                    attachment(&buffers.weight,w::Color::TRANSPARENT)],
                depth_stencil_attachment:None,timestamp_writes:None,occlusion_query_set:None,multiview_mask:None,
            });
            let mut pass=CountedPass {pass,stats:stats.as_ref()};
            pass.set_bind_group(0,&pane.uniform_group,&[]);
            if let Some(instances)=&pane.instances {
                for (hash,range,authored) in &batches {
                    if *authored {continue;}
                    gpu.meshes[hash].draw(&mut pass, instances, range.clone(), &gpu.transparent_surface, &gpu.transparent_corner_surface);
                }
                pass.set_pipeline(&gpu.transparent_detail);
                pass.set_vertex_buffer(0,instances.slice(..));
                for &(id,row,_,_) in &authored {
                    let detail=&gpu.details[&id];
                    if detail.source[3].is_empty() {continue;}
                    pass.set_bind_group(1,&detail.bindings,&[]);
                    pass.draw(0..(detail.source[3].len()/16*3) as u32,row..row+1);
                }
            }
            if draft_face_end>0 && let Some(vertices)=&pane.draft_buffer {
                pass.set_pipeline(&gpu.transparent_draft);
                pass.set_vertex_buffer(0,vertices.slice(..));
                pass.draw(0..draft_face_end,0..1);
            }
        }
        let shade=63.0/255.0; // Blender's default World viewport background, in display space.
        let background=if view.flags[1]&32!=0 {w::Color::TRANSPARENT} else {w::Color {r:shade,g:shade,b:shade,a:1.0}};
        if !pre.is_empty() {
            python_view_pass(encoder,pane,&pre,w::LoadOp::Clear(background),w::LoadOp::Clear(1.));
        }
        let load_color=if pre.is_empty(){w::LoadOp::Clear(background)}else{w::LoadOp::Load};
        let load_depth=if pre.is_empty(){w::LoadOp::Clear(1.)}else{w::LoadOp::Load};
        let pass = encoder.begin_render_pass(&w::RenderPassDescriptor { label: Some("3D viewport"),
            color_attachments: &[Some(w::RenderPassColorAttachment {view:&pane.color,depth_slice:None,resolve_target:None,
                ops:w::Operations{load:load_color,store:w::StoreOp::Store}}), attachment(&pane.mask,w::Color::TRANSPARENT)],
            depth_stencil_attachment: Some(w::RenderPassDepthStencilAttachment { view: &pane.depth,
                depth_ops: Some(w::Operations {load:load_depth,store:if post.is_empty(){w::StoreOp::Discard}else{w::StoreOp::Store}}), stencil_ops: None }),
            timestamp_writes: None, occlusion_query_set: None, multiview_mask: None });
        let mut pass=CountedPass {pass,stats:stats.as_ref()};
        pass.set_bind_group(0, &pane.uniform_group, &[]);
        if let Some(instances) = &pane.instances {
            if !(self.xray && view.flags[0] == 0) {
                let style = usize::from(layered);
                for (hash, range, edit) in &batches {
                    if *edit {continue;}
                    gpu.meshes[hash].draw(&mut pass, instances, range.clone(), &gpu.surface[style], &gpu.corner_surface[style]);
                }
            }
        }
        if let Some(instances) = &pane.instances {
            pass.set_vertex_buffer(0, instances.slice(..));
            for &(id,row,_,_) in &authored {
                let g=&gpu.details[&id];
                if g.source[3].is_empty() {continue;}
                pass.set_bind_group(1,&g.bindings,&[]);
                let vertices=0..(g.source[3].len()/16*3) as u32;
                if !self.wire {
                    pass.set_pipeline(&gpu.detail_faces[usize::from(layered)]);
                    pass.draw(vertices,row..row+1);
                }
            }
        }
        if !self.wire && draft_face_end>0 && let Some(vertices)=&pane.draft_buffer {
            pass.set_pipeline(&gpu.draft_surface[usize::from(layered)]);
            pass.set_vertex_buffer(0,vertices.slice(..));
            pass.draw(0..draft_face_end,0..1);
        }
        if layered && let Some(buffers)=&pane.transparency {
            pass.set_pipeline(&gpu.resolve_transparency);
            pass.set_bind_group(0,&buffers.resolve,&[]);
            pass.draw(0..3,0..1);
            pass.set_bind_group(0,&pane.uniform_group,&[]);
        }
        if self.overlays && view.flags[1]&64 == 0 && let Some(instances)=&pane.instances {
            pass.set_pipeline(&gpu.selection_faces[usize::from(self.xray)]);
            pass.set_vertex_buffer(0,instances.slice(..));
            for &(id,row,_,edit) in &authored {
                let g=&gpu.details[&id];
                if !edit || g.source[3].is_empty() {continue;}
                pass.set_bind_group(1,&g.bindings,&[]);
                pass.draw(0..(g.source[3].len()/16*3) as u32,row..row+1);
            }
        }
        if view.flags[1] & 15 != 0 {
            pass.set_pipeline(&gpu.grid);
            pass.draw(0..3, 0..1);
        }
        if let Some(instances) = &pane.instances {
            for (hash, range, edit) in &batches {
                if !self.wire || *edit { continue; }
                let m = &gpu.meshes[hash];
                pass.set_pipeline(if self.xray { &gpu.edges_xray } else { &gpu.edges });
                pass.set_bind_group(1, &m.storage, &[]);
                pass.set_vertex_buffer(0, instances.slice(..));
                if let Some(len) = m.source.indices.checked_mul(2) { pass.draw(0..len, range.clone()); }
            }
            let xray = usize::from(self.xray);
            for &(id,row,kind,edit) in &authored {
                if edit && !self.overlays && !self.wire {continue;}
                let g=&gpu.details[&id];
                pass.set_bind_group(1,&g.bindings,&[]);
                let lines = !g.source[1].is_empty() && (self.wire || edit || g.source[3].is_empty());
                if lines {
                    pass.set_pipeline(&gpu.detail_edges[xray]);
                    pass.draw(0..(g.source[1].len()/4) as u32,row..row+1);
                }
                if edit && kind==1 && self.select_mode&4!=0 && (self.face_dots || self.xray)
                    && let Some(count)=(g.source[2].len()/16).checked_mul(6).and_then(|n|u32::try_from(n).ok()) {
                    pass.set_pipeline(&gpu.face_dots[xray]);
                    pass.draw(0..count,row..row+1);
                }
                if kind == 28 || edit && (self.select_mode&1!=0 || kind != 1) || !lines && g.source[3].is_empty() {
                    if let Some(count)=(g.source[0].len()/12).checked_mul(6).and_then(|n|u32::try_from(n).ok()) {
                        pass.set_pipeline(&gpu.detail_points[xray]);
                        pass.draw(0..count,row..row+1);
                    }
                }
            }
        }
        if draft_end>draft_face_end && let Some(vertices)=&pane.draft_buffer {
            pass.set_pipeline(&gpu.draft[usize::from(self.xray)]);
            pass.set_vertex_buffer(0,vertices.slice(..));
            pass.draw(draft_face_end..draft_end,0..1);
        }
        if (self.overlays||self.wire) && let Some(dots)=&pane.draft_dots {
            let [points,faces]=pane.draft_dot_ends;
            let show_points=points!=0&&self.select_mode&1!=0;
            let show_faces=faces>points&&self.select_mode&4!=0&&(self.face_dots||self.xray);
            if show_points||show_faces {
                pass.set_pipeline(&gpu.draft_dot[usize::from(self.xray)]);
                pass.set_vertex_buffer(0,dots.slice(..));
                let first=if show_points {0}else{points};
                let last=if show_faces {faces}else{points};
                pass.draw(0..6,first..last);
            }
        }
        drop(pass);
        if !post.is_empty(){python_view_pass(encoder,pane,&post,w::LoadOp::Load,w::LoadOp::Load);}
        pane.batches=batches;
        pane.authored=authored;
        if let Some(pick)=&self.pick {pick.read(pane,device,encoder);}
        if let Some(path)=&self.color_path {path.read(pane,device,encoder);}
        if let Some(stats)=&stats {stats.finish(self.scene.revision,view.flags[3]);}
        Vec::new()
    }

    fn paint(&self, _: egui::PaintCallbackInfo, pass: &mut w::RenderPass<'static>, resources: &bridge::CallbackResources) {
        let Some(gpu) = resources.get::<Gpu>() else { return; };
        let Some(pane) = gpu.panes.get(&self.id) else { return; };
        pass.set_pipeline(&gpu.composite);
        pass.set_bind_group(0, &pane.composite, &[]);
        pass.draw(0..3, 0..1);
    }
}
