use super::{Canvas,Graph,LabelCache,node_wire,paint_card};
use bytemuck::{Pod,Zeroable};
use eframe::{egui_wgpu as bridge,wgpu as w};
use egui::{Color32,ColorImage,Id,LayerId,Order,Painter,Rect,Vec2,Visuals,epaint::{Primitive,tessellator::{TessellationOptions,Tessellator}},pos2};
use std::{collections::HashMap,sync::{Arc,Weak}};
use w::util::DeviceExt;

#[derive(Clone,Copy,Pod,Zeroable)]
#[repr(C)]
struct Vertex { xy:[f32;2],uv:[f32;2],clip:[f32;4],color:[u8;4] }

#[derive(Default)]
struct Geometry { vertices:Vec<Vertex>,indices:Vec<u32> }
impl Geometry {
    fn append(&mut self,other:&Self){
        let base=self.vertices.len() as u32;
        self.vertices.extend_from_slice(&other.vertices);
        self.indices.extend(other.indices.iter().map(|i|base+i));
    }
    fn bytes(&self)->usize {self.vertices.len()*size_of::<Vertex>()+self.indices.len()*size_of::<u32>()}
}

#[derive(Default)]
pub(super) struct Cards {
    owner:Arc<()>,
    style:Option<Style>,
    order:Vec<(u64,bool)>,
    nodes:HashMap<(u64,bool),Geometry>,
    batch:Option<Arc<Batch>>,
    seen:u64,
    font_fill:f32,
}

#[derive(PartialEq)]
struct Style {
    ink:[Color32;8],
    scale:f32,
    overlays:bool,
    timing:bool,
    text:bool,
    preview:bool,
    badges:bool,
}
const PAGE:usize=512;
struct Batch { pages:Vec<Arc<Geometry>>,atlas:Arc<ColorImage> }

impl Cards {
    pub(super) fn draw(&mut self,c:&Canvas,g:&Graph,v:&Visuals,labels:&mut LabelCache)->bool {
        let ctx=c.painter.ctx();
        let Some(format)=ctx.data(|d|d.get_temp::<w::TextureFormat>(Id::new("studio-gpu-format")))else{return false;};
        let zoom=c.view.zoom;
        let style=Style {ink:[v.widgets.noninteractive.bg_stroke.color,v.widgets.noninteractive.bg_fill,v.extreme_bg_color,
                v.widgets.inactive.bg_fill,v.text_color(),v.selection.stroke.color,v.warn_fg_color,v.weak_text_color()],
            scale:ctx.pixels_per_point(),overlays:g.overlays,timing:g.timing,text:zoom>0.2,preview:zoom>=0.45,badges:zoom>=0.4};
        let mut rebuilt=0;
        let font_fill=ctx.fonts(|f|f.font_atlas_fill_ratio());
        let atlas_reset=style.text&&font_fill<self.font_fill;
        let altered=self.style.as_ref()!=Some(&style)||atlas_reset;
        if atlas_reset {labels.galleys.clear();labels.count=0;}
        if altered {self.nodes.clear();self.order.clear();self.batch=None;}
        if self.seen!=g.snapshot_epoch||altered||self.batch.is_none(){
            self.seen=g.snapshot_epoch;
            let layer=LayerId::new(Order::Background,c.response.id.with("node-mesh-capture"));
            let painter=Painter::new(ctx.clone(),layer,Rect::EVERYTHING);
            let mut order=Vec::with_capacity(g.cards.len());
            for selected in [false,true] {
                for (i,card) in g.cards.iter().enumerate().filter(|(_,card)|!card.frame()) {
                    let active=g.active==Some(i);
                    if selected!=(card.selected||active){continue;}
                    let key=(g.card_epochs[i],active);
                    order.push(key);
                    self.nodes.entry(key).or_insert_with(||{
                        paint_card(&painter,1.,card,|p|pos2(p.x,-p.y),active,style.overlays,style.timing,v,labels,None,
                            style.text,style.preview,style.badges);
                        let shapes=ctx.graphics_mut(|layers|std::mem::take(layers.entry(layer)).all_entries().cloned().collect::<Vec<_>>());
                        let atlas=ctx.fonts(|fonts|fonts.font_image_resolution());
                        let mut options=TessellationOptions::default();
                        options.prerasterized_discs=false;
                        let mut tess=Tessellator::new(style.scale,options,atlas,Vec::new());
                        let mut geometry=Geometry::default();
                        for primitive in tess.tessellate_shapes(shapes) {
                            let Primitive::Mesh(mesh)=primitive.primitive else{continue;};
                            let r=primitive.clip_rect;
                            let limit=[r.min.x,r.min.y,r.max.x,r.max.y].map(|x|x.clamp(-f32::MAX,f32::MAX));
                            let base=geometry.vertices.len() as u32;
                            geometry.vertices.extend(mesh.vertices.iter().map(|p|Vertex{
                                xy:[p.pos.x,p.pos.y],uv:[p.uv.x*atlas[0] as f32,p.uv.y*atlas[1] as f32],clip:limit,color:p.color.to_array(),
                            }));
                            geometry.indices.extend(mesh.indices.iter().map(|i|base+i));
                        }
                        rebuilt+=1;
                        geometry
                    });
                }
            }
            if self.order!=order||self.batch.is_none() {
                let previous=self.batch.as_deref();
                let pages=order.chunks(PAGE).enumerate().map(|(i,keys)|{
                    if let Some(before)=previous
                        && self.order.chunks(PAGE).nth(i)==Some(keys) {
                        return Arc::clone(&before.pages[i]);
                    }
                    let mut geometry=Geometry::default();
                    geometry.vertices.reserve_exact(keys.iter().map(|key|self.nodes[key].vertices.len()).sum());
                    geometry.indices.reserve_exact(keys.iter().map(|key|self.nodes[key].indices.len()).sum());
                    for key in keys {geometry.append(&self.nodes[key]);}
                    Arc::new(geometry)
                }).collect();
                let atlas=if let Some(batch)=previous&&(!style.text||rebuilt==0) {
                    Arc::clone(&batch.atlas)
                } else {
                    let image=ctx.fonts(|fonts|fonts.image());
                    previous.filter(|b|*b.atlas==image).map_or_else(||Arc::new(image),|b|Arc::clone(&b.atlas))
                };
                self.batch=Some(Arc::new(Batch{pages,atlas}));
                let present=order.iter().copied().collect::<std::collections::HashSet<_>>();
                self.nodes.retain(|k,_|present.contains(k));
                self.order=order;
            }
        }
        self.style=Some(style);
        self.font_fill=ctx.fonts(|f|f.font_atlas_fill_ratio());
        let Some(batch)=self.batch.as_ref().filter(|b|!b.pages.is_empty())else{return false;};
        submit(c,format,batch,&self.owner,"cards",self.order.len(),rebuilt)
    }
}

#[derive(Default)]
pub(super) struct Wires {
    owner:Arc<()>,
    state:Option<(u64,f32,Vec2,[Color32;4])>,
    batch:Option<Arc<Batch>>,
}

impl Wires {
    pub(super) fn draw(&mut self,c:&Canvas,g:&Graph,v:&Visuals)->bool {
        let Some(format)=c.painter.ctx().data(|d|d.get_temp::<w::TextureFormat>(Id::new("studio-gpu-format")))else{return false;};
        let zoom=c.view.zoom;
        let extent=c.response.rect.size();
        let state=(g.wire_epoch,zoom,extent,[v.selection.stroke.color,v.error_fg_color,v.extreme_bg_color,v.weak_text_color()]);
        let rebuilt=if Some(state)!=self.state||self.batch.is_none() {
            let mut order=[Vec::new(),Vec::new()];
            let visible=c.visible();
            for link in &g.links {
                if let Some((wire,raised))=node_wire(g,link,|_|Vec2::ZERO,visible,v) {
                    order[usize::from(raised)].push(wire);
                }
            }
            let atlas=self.batch.as_ref().map_or_else(||Arc::new(ColorImage::filled([1,1],Color32::WHITE)),|b|Arc::clone(&b.atlas));
            let mut pages=Vec::new();
            let mut mesh=egui::Mesh::default();
            let center=c.view.center;
            let map=|p:egui::Pos2|pos2((p.x-center.x)*zoom,(center.y-p.y)*zoom);
            let mut count=0;
            for wire in order.into_iter().flatten() {
                wire.mesh(zoom,extent.length(),map,&mut mesh);
                count+=1;
                if count%PAGE==0{pages.push(wire_page(&mut mesh,center,zoom));}
            }
            if !mesh.indices.is_empty(){pages.push(wire_page(&mut mesh,center,zoom));}
            self.batch=Some(Arc::new(Batch{pages,atlas}));
            self.state=Some(state);
            count
        }else{0};
        let Some(batch)=&self.batch else{return true;};
        batch.pages.is_empty()||submit(c,format,batch,&self.owner,"wires",g.links.len(),rebuilt)
    }
}

fn wire_page(mesh:&mut egui::Mesh,center:egui::Pos2,zoom:f32)->Arc<Geometry> {
    let vertices=mesh.vertices.drain(..).map(|p|Vertex{
        xy:[p.pos.x/zoom+center.x,p.pos.y/zoom-center.y],uv:[0.5;2],
        clip:[-f32::MAX,-f32::MAX,f32::MAX,f32::MAX],color:p.color.to_array(),
    }).collect();
    Arc::new(Geometry{vertices,indices:std::mem::take(&mut mesh.indices)})
}

fn submit(c:&Canvas,format:w::TextureFormat,batch:&Arc<Batch>,owner:&Arc<()>,kind:&'static str,items:usize,rebuilt:usize)->bool {
    let r=c.response.rect;
    let extent=r.size();
    if extent.x<=0.||extent.y<=0.{return false;}
    let zoom=c.view.zoom;
    let uniform=[c.view.center.x,-c.view.center.y,2.*zoom/extent.x,-2.*zoom/extent.y,
        1./batch.atlas.size()[0] as f32,1./batch.atlas.size()[1] as f32,0.,0.];
    c.painter.add(bridge::Callback::new_paint_callback(r,Draw{key:c.response.id.with(kind),format,uniform,
        batch:Arc::clone(batch),owner:Arc::downgrade(owner),kind,items,rebuilt,frame:c.painter.ctx().cumulative_frame_nr()}));
    true
}

fn metrics_enabled()->bool {
    static METRICS:std::sync::LazyLock<bool>=std::sync::LazyLock::new(||std::env::var_os("BAKU_STUDIO_NODE_METRICS").is_some());
    *METRICS
}

struct Draw { key:Id,format:w::TextureFormat,uniform:[f32;8],batch:Arc<Batch>,owner:Weak<()>,kind:&'static str,items:usize,rebuilt:usize,frame:u64 }
struct Program { pipeline:w::RenderPipeline,group:w::BindGroupLayout,sampler:w::Sampler }
struct DeviceMesh { owner:Weak<()>,atlas:Weak<ColorImage>,group:w::BindGroup,view:w::Buffer,pages:Vec<Option<DevicePage>> }
struct DevicePage { source:Weak<Geometry>,vertex:w::Buffer,index:w::Buffer,count:u32 }
#[derive(Default)]
struct Cache { programs:HashMap<w::TextureFormat,Program>, meshes:HashMap<Id,DeviceMesh> }

impl bridge::CallbackTrait for Draw {
    fn prepare(&self,device:&w::Device,queue:&w::Queue,_:&bridge::ScreenDescriptor,_:&mut w::CommandEncoder,
        resources:&mut bridge::CallbackResources)->Vec<w::CommandBuffer> {
        if resources.get::<Cache>().is_none(){resources.insert(Cache::default());}
        let cache=resources.get_mut::<Cache>().expect("node render cache");
        let program=cache.programs.entry(self.format).or_insert_with(||Program::new(device,self.format));
        cache.meshes.retain(|_,m|m.owner.strong_count()!=0);
        let mut atlas_bytes=0;
        let mut mesh_bytes=0;
        let mesh=cache.meshes.entry(self.key).or_insert_with(||{
            atlas_bytes=self.batch.atlas.pixels().len()*size_of::<Color32>();
            DeviceMesh::new(device,queue,program,&self.batch.atlas,self.owner.clone())
        });
        if !mesh.atlas.ptr_eq(&Arc::downgrade(&self.batch.atlas)) {
            atlas_bytes=self.batch.atlas.pixels().len()*size_of::<Color32>();
            mesh.group=DeviceMesh::atlas_group(device,queue,program,&mesh.view,&self.batch.atlas);
            mesh.atlas=Arc::downgrade(&self.batch.atlas);
        }
        mesh.pages.resize_with(self.batch.pages.len(),||None);
        for (p,geometry) in mesh.pages.iter_mut().zip(&self.batch.pages) {
            if geometry.indices.is_empty(){*p=None;continue;}
            let id=Arc::downgrade(geometry);
            if p.as_ref().is_none_or(|page|!page.source.ptr_eq(&id)) {
                mesh_bytes+=geometry.bytes();
                *p=Some(DevicePage::new(device,geometry));
            }
        }
        queue.write_buffer(&mesh.view,0,bytemuck::cast_slice(&self.uniform));
        if metrics_enabled() {
            let draws=mesh.pages.iter().flatten().count();
            eprintln!("studio_node_frame frame={} kind={} items={} draws={draws} uniform_bytes={} mesh_bytes={mesh_bytes} atlas_bytes={atlas_bytes} retessellations={}",
                self.frame,self.kind,self.items,size_of::<[f32;8]>(),self.rebuilt);
        }
        Vec::new()
    }
    fn paint(&self,_:egui::PaintCallbackInfo,pass:&mut w::RenderPass<'static>,resources:&bridge::CallbackResources){
        let Some(cache)=resources.get::<Cache>()else{return;};
        let (Some(program),Some(mesh))=(cache.programs.get(&self.format),cache.meshes.get(&self.key))else{return;};
        pass.set_pipeline(&program.pipeline);
        pass.set_bind_group(0,&mesh.group,&[]);
        for page in mesh.pages.iter().flatten() {
            pass.set_vertex_buffer(0,page.vertex.slice(..));
            pass.set_index_buffer(page.index.slice(..),w::IndexFormat::Uint32);
            pass.draw_indexed(0..page.count,0,0..1);
        }
    }
}

impl Program {
    fn new(device:&w::Device,format:w::TextureFormat)->Self {
        let entry=|binding,visibility,ty|w::BindGroupLayoutEntry{binding,visibility,ty,count:None};
        let group=device.create_bind_group_layout(&w::BindGroupLayoutDescriptor{label:Some("Studio node card inputs"),entries:&[
            entry(0,w::ShaderStages::VERTEX,w::BindingType::Buffer{ty:w::BufferBindingType::Uniform,has_dynamic_offset:false,min_binding_size:None}),
            entry(1,w::ShaderStages::FRAGMENT,w::BindingType::Texture{sample_type:w::TextureSampleType::Float{filterable:true},
                view_dimension:w::TextureViewDimension::D2,multisampled:false}),
            entry(2,w::ShaderStages::FRAGMENT,w::BindingType::Sampler(w::SamplerBindingType::Filtering)),
        ]});
        let layout=device.create_pipeline_layout(&w::PipelineLayoutDescriptor{label:None,bind_group_layouts:&[Some(&group)],immediate_size:0});
        let shader=device.create_shader_module(w::ShaderModuleDescriptor{label:Some("Studio node cards"),
            source:w::ShaderSource::Wgsl(include_str!("retained.wgsl").into())});
        let pipeline=device.create_render_pipeline(&w::RenderPipelineDescriptor{label:Some("Studio node cards"),layout:Some(&layout),
            vertex:w::VertexState{module:&shader,entry_point:Some("vertex"),buffers:&[Some(w::VertexBufferLayout{
                array_stride:size_of::<Vertex>() as u64,step_mode:w::VertexStepMode::Vertex,
                attributes:&w::vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x4,3=>Unorm8x4],
            })],compilation_options:Default::default()},
            fragment:Some(w::FragmentState{module:&shader,entry_point:Some(if format.is_srgb(){"fragment_srgb"}else{"fragment_gamma"}),
                targets:&[Some(w::ColorTargetState{format,blend:Some(w::BlendState::PREMULTIPLIED_ALPHA_BLENDING),write_mask:w::ColorWrites::ALL})],
                compilation_options:Default::default()}),
            primitive:Default::default(),depth_stencil:None,multisample:Default::default(),multiview_mask:None,cache:None,
        });
        let sampler=device.create_sampler(&w::SamplerDescriptor{mag_filter:w::FilterMode::Linear,min_filter:w::FilterMode::Linear,..Default::default()});
        Self{pipeline,group,sampler}
    }
}

impl DeviceMesh {
    fn new(device:&w::Device,queue:&w::Queue,program:&Program,atlas:&Arc<ColorImage>,owner:Weak<()>)->Self {
        let view=device.create_buffer(&w::BufferDescriptor{label:Some("Studio node view"),size:size_of::<[f32;8]>() as u64,
            usage:w::BufferUsages::UNIFORM|w::BufferUsages::COPY_DST,mapped_at_creation:false});
        let group=Self::atlas_group(device,queue,program,&view,atlas);
        Self{owner,atlas:Arc::downgrade(atlas),group,view,pages:Vec::new()}
    }

    fn atlas_group(device:&w::Device,queue:&w::Queue,program:&Program,view:&w::Buffer,image:&ColorImage)->w::BindGroup {
        let [width,height]=image.size().map(|n|n as u32);
        let size=w::Extent3d{width,height,depth_or_array_layers:1};
        let tex=device.create_texture(&w::TextureDescriptor{label:Some("Studio node glyph atlas"),size,mip_level_count:1,sample_count:1,
            dimension:w::TextureDimension::D2,format:w::TextureFormat::Rgba8Unorm,usage:w::TextureUsages::TEXTURE_BINDING|w::TextureUsages::COPY_DST,
            view_formats:&[]});
        let atlas=image.pixels().iter().flat_map(|p|p.to_array()).collect::<Vec<_>>();
        queue.write_texture(w::TexelCopyTextureInfo{texture:&tex,mip_level:0,origin:w::Origin3d::ZERO,aspect:w::TextureAspect::All},
            &atlas,w::TexelCopyBufferLayout{offset:0,bytes_per_row:Some(width*4),rows_per_image:Some(height)},size);
        let atlas=tex.create_view(&Default::default());
        device.create_bind_group(&w::BindGroupDescriptor{label:Some("Studio node cards"),layout:&program.group,entries:&[
            w::BindGroupEntry{binding:0,resource:view.as_entire_binding()},
            w::BindGroupEntry{binding:1,resource:w::BindingResource::TextureView(&atlas)},
            w::BindGroupEntry{binding:2,resource:w::BindingResource::Sampler(&program.sampler)},
        ]})
    }
}

impl DevicePage {
    fn new(device:&w::Device,geometry:&Arc<Geometry>)->Self {
        let buffer=|label,contents,usage|device.create_buffer_init(&w::util::BufferInitDescriptor{label:Some(label),contents,usage});
        let vertex=buffer("Studio node card vertices",bytemuck::cast_slice(&geometry.vertices),w::BufferUsages::VERTEX);
        let index=buffer("Studio node card indices",bytemuck::cast_slice(&geometry.indices),w::BufferUsages::INDEX);
        Self{source:Arc::downgrade(geometry),vertex,index,count:geometry.indices.len() as u32}
    }
}
