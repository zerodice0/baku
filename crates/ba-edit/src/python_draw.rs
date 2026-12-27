//! Replays validated Python GPU batches on the host's wgpu device.
use std::collections::HashMap;
use std::time::Duration;
use anyhow::{Result,ensure};
use serde::Deserialize;
use wgpu as w;
use wgpu::util::DeviceExt;

#[repr(C)]
#[derive(Clone,Copy,Deserialize,bytemuck::Zeroable,bytemuck::Pod)]
pub struct Vertex {
    position:[f32;4],
    color:[f32;4],
    uv:[f32;2],
}

#[derive(Clone,Copy,Deserialize,Hash,Eq,PartialEq)]
#[serde(rename_all="SCREAMING_SNAKE_CASE")]
enum Blend { None, Alpha, AlphaPremult, Additive, AdditivePremult, Multiply, Subtract }

#[derive(Clone,Copy,Deserialize,Hash,Eq,PartialEq)]
#[serde(rename_all="SCREAMING_SNAKE_CASE")]
enum Depth { None, Always, Less, LessEqual, Equal, Greater, GreaterEqual }

#[derive(Clone,Copy,Deserialize,Hash,Eq,PartialEq)]
#[serde(rename_all="SCREAMING_SNAKE_CASE")]
enum Cull { None, Front, Back }

#[derive(Deserialize)]
struct Texture { width:u32,height:u32,rgba:Vec<u8> }

#[derive(Deserialize)]
pub struct Batch {
    vertices:Vec<Vertex>,
    blend:Blend,
    depth:Depth,
    depth_mask:bool,
    cull:Cull,
    flat:bool,
    texture:Option<Texture>,
    viewport:[u32;4],
    scissor:Option<[u32;4]>,
}

#[derive(Deserialize)]
pub struct Frame {
    pub size:[u32;2],
    clear:[f64;4],
    depth:f32,
    pub batches:Vec<Batch>,
}

#[derive(Clone,Copy,Hash,Eq,PartialEq)]
struct State { blend:Blend,depth:Depth,write_depth:bool,cull:Cull,flat:bool,textured:bool }

pub struct Draw {
    vertices:w::Buffer,
    texture:Option<w::BindGroup>,
    pipeline:w::RenderPipeline,
    rows:u32,
    viewport:[u32;4],
    scissor:[u32;4],
}

pub struct Renderer {
    format:w::TextureFormat,
    depth:Option<w::TextureFormat>,
    shader:w::ShaderModule,
    plain:w::PipelineLayout,
    textured:w::PipelineLayout,
    texture_group:w::BindGroupLayout,
    sampler:w::Sampler,
    pipelines:HashMap<State,w::RenderPipeline>,
}

const SHADER:&str=r"
struct VertexOut {
 @builtin(position) position:vec4f,
 @location(0) color:vec4f,
 @location(1) uv:vec2f,
 @location(2) @interpolate(flat) flat_color:vec4f,
}
@vertex fn main_vert(@location(0) p:vec4f,@location(1) c:vec4f,@location(2) uv:vec2f)->VertexOut {
 return VertexOut(vec4f(p.x,p.y,(p.z+p.w)*0.5,p.w),c,uv,c);
}
@fragment fn smooth_color(v:VertexOut)->@location(0) vec4f { return v.color; }
@fragment fn flat_color(v:VertexOut)->@location(0) vec4f { return v.flat_color; }
@group(0) @binding(0) var picture:texture_2d<f32>;
@group(0) @binding(1) var linear_sampler:sampler;
@fragment fn image_color(v:VertexOut)->@location(0) vec4f { return textureSample(picture,linear_sampler,v.uv)*v.color; }
";

impl Renderer {
    pub fn new(device:&w::Device,format:w::TextureFormat,depth:Option<w::TextureFormat>)->Self {
        let shader=device.create_shader_module(w::ShaderModuleDescriptor{label:Some("Python GPU batches"),source:w::ShaderSource::Wgsl(SHADER.into())});
        let texture_group=device.create_bind_group_layout(&w::BindGroupLayoutDescriptor{label:None,entries:&[
            w::BindGroupLayoutEntry{binding:0,visibility:w::ShaderStages::FRAGMENT,ty:w::BindingType::Texture{sample_type:w::TextureSampleType::Float{filterable:true},view_dimension:w::TextureViewDimension::D2,multisampled:false},count:None},
            w::BindGroupLayoutEntry{binding:1,visibility:w::ShaderStages::FRAGMENT,ty:w::BindingType::Sampler(w::SamplerBindingType::Filtering),count:None},
        ]});
        let plain=device.create_pipeline_layout(&w::PipelineLayoutDescriptor{label:None,bind_group_layouts:&[],immediate_size:0});
        let textured=device.create_pipeline_layout(&w::PipelineLayoutDescriptor{label:None,bind_group_layouts:&[Some(&texture_group)],immediate_size:0});
        let sampler=device.create_sampler(&w::SamplerDescriptor{mag_filter:w::FilterMode::Linear,min_filter:w::FilterMode::Linear,..Default::default()});
        Self{format,depth,shader,plain,textured,texture_group,sampler,pipelines:HashMap::new()}
    }

    pub fn prepare(&mut self,device:&w::Device,queue:&w::Queue,batches:&[Batch],size:[u32;2],budget:u64)->Result<Vec<Draw>> {
        let supported=device.limits();
        let mut prepared=Vec::new();
        let mut used=0u64;
        for batch in batches {
            if batch.vertices.is_empty(){continue;}
            let [x,y,width,height]=batch.viewport;
            ensure!(width!=0 && height!=0 && x.checked_add(width).is_some_and(|v|v<=size[0]) && y.checked_add(height).is_some_and(|v|v<=size[1]),"Python GPU viewport exceeds its target");
            let [sx,sy,sw,sh]=batch.scissor.unwrap_or([0,0,size[0],size[1]]);
            let sw=sw.min(size[0].saturating_sub(sx));
            let sh=sh.min(size[1].saturating_sub(sy));
            if sw==0 || sh==0 {continue;}
            ensure!(batch.vertices.len()%3==0,"incomplete Python GPU triangle");
            ensure!(batch.vertices.iter().all(|v|v.position.iter().chain(&v.color).chain(&v.uv).all(|f|f.is_finite())),"nonfinite GPU vertex");
            let bytes=bytemuck::cast_slice(&batch.vertices);
            let n=bytes.len() as u64;
            used=used.checked_add(n).ok_or_else(||anyhow::anyhow!("GPU buffer size overflow"))?;
            ensure!(used<=budget && n<=supported.max_buffer_size,"Python GPU buffers exceed the memory budget");
            let texture=if let Some(data)=&batch.texture {
                let Texture{width,height,rgba}=data;
                ensure!(*width>0 && *height>0 && *width<=supported.max_texture_dimension_2d && *height<=supported.max_texture_dimension_2d,"invalid Python GPU texture dimensions");
                ensure!(u64::from(*width)*u64::from(*height)*4==rgba.len() as u64,"invalid Python GPU texture length");
                used=used.checked_add(rgba.len() as u64).ok_or_else(||anyhow::anyhow!("GPU texture size overflow"))?;
                ensure!(used<=budget,"Python GPU textures exceed the memory budget");
                let size=w::Extent3d{width:*width,height:*height,depth_or_array_layers:1};
                let texture=device.create_texture(&w::TextureDescriptor{label:None,size,mip_level_count:1,sample_count:1,dimension:w::TextureDimension::D2,format:w::TextureFormat::Rgba8Unorm,usage:w::TextureUsages::COPY_DST|w::TextureUsages::TEXTURE_BINDING,view_formats:&[]});
                queue.write_texture(texture.as_image_copy(),rgba,w::TexelCopyBufferLayout{offset:0,bytes_per_row:Some(width*4),rows_per_image:Some(*height)},size);
                let view=texture.create_view(&Default::default());
                Some(device.create_bind_group(&w::BindGroupDescriptor{label:None,layout:&self.texture_group,entries:&[
                    w::BindGroupEntry{binding:0,resource:w::BindingResource::TextureView(&view)},
                    w::BindGroupEntry{binding:1,resource:w::BindingResource::Sampler(&self.sampler)},
                ]}))
            }else{None};
            let state=State{blend:batch.blend,depth:batch.depth,write_depth:batch.depth_mask,cull:batch.cull,flat:batch.flat,textured:texture.is_some()};
            let pipeline=self.pipelines.entry(state).or_insert_with(|| {
                let blend=match state.blend {
                    Blend::None=>None,
                    Blend::Alpha=>Some(w::BlendState::ALPHA_BLENDING),
                    Blend::AlphaPremult=>Some(w::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    Blend::Additive|Blend::AdditivePremult|Blend::Multiply|Blend::Subtract=>{
                        use w::BlendFactor::*;
                        let (src_factor,dst_factor,operation)=match state.blend {
                            Blend::Additive=>(SrcAlpha,One,w::BlendOperation::Add),
                            Blend::AdditivePremult=>(One,One,w::BlendOperation::Add),
                            Blend::Multiply=>(Dst,Zero,w::BlendOperation::Add),
                            _=>(SrcAlpha,One,w::BlendOperation::ReverseSubtract),
                        };
                        Some(w::BlendState{color:w::BlendComponent{src_factor,dst_factor,operation},alpha:w::BlendState::ALPHA_BLENDING.alpha})
                    }
                };
                let compare=match state.depth {
                    Depth::None|Depth::Always=>w::CompareFunction::Always,
                    Depth::Less=>w::CompareFunction::Less,
                    Depth::LessEqual=>w::CompareFunction::LessEqual,
                    Depth::Equal=>w::CompareFunction::Equal,
                    Depth::Greater=>w::CompareFunction::Greater,
                    Depth::GreaterEqual=>w::CompareFunction::GreaterEqual,
                };
                let depth_stencil=self.depth.map(|format|w::DepthStencilState{format,depth_write_enabled:Some(state.write_depth&&state.depth!=Depth::None),depth_compare:Some(compare),stencil:Default::default(),bias:Default::default()});
                device.create_render_pipeline(&w::RenderPipelineDescriptor {
                    label:Some("Python GPU batch"),layout:Some(if state.textured{&self.textured}else{&self.plain}),
                    vertex:w::VertexState{module:&self.shader,entry_point:Some("main_vert"),compilation_options:Default::default(),buffers:&[
                        Some(w::VertexBufferLayout{array_stride:std::mem::size_of::<Vertex>() as u64,step_mode:w::VertexStepMode::Vertex,attributes:&w::vertex_attr_array![0=>Float32x4,1=>Float32x4,2=>Float32x2]})
                    ]},
                    primitive:w::PrimitiveState{cull_mode:match state.cull{Cull::None=>None,Cull::Front=>Some(w::Face::Front),Cull::Back=>Some(w::Face::Back)},..Default::default()},
                    depth_stencil,multisample:Default::default(),
                    fragment:Some(w::FragmentState{module:&self.shader,entry_point:Some(if state.textured{"image_color"}else if state.flat{"flat_color"}else{"smooth_color"}),compilation_options:Default::default(),targets:&[Some(w::ColorTargetState{format:self.format,blend,write_mask:w::ColorWrites::ALL})]}),
                    multiview_mask:None,cache:None,
                })
            }).clone();
            let vertices=device.create_buffer_init(&w::util::BufferInitDescriptor{label:None,contents:bytes,usage:w::BufferUsages::VERTEX});
            prepared.push(Draw{vertices,texture,pipeline,rows:u32::try_from(batch.vertices.len())?,viewport:[x,size[1]-y-height,width,height],scissor:[sx,size[1]-sy-sh,sw,sh]});
        }
        Ok(prepared)
    }
}

pub fn paint(pass:&mut w::RenderPass<'_>,draws:&[Draw],origin:[u32;2]) {
    paint_clipped(pass,draws,origin,None);
}

pub fn paint_clipped(pass:&mut w::RenderPass<'_>,draws:&[Draw],origin:[u32;2],clip:Option<[u32;4]>) {
    for draw in draws {
        let [x,y,width,height]=draw.viewport;
        let [sx,sy,sw,sh]=draw.scissor;
        let (left,top)=(origin[0]+sx,origin[1]+sy);
        let (right,bottom)=(left+sw,top+sh);
        let (left,top,right,bottom)=clip.map_or((left,top,right,bottom),|[x,y,w,h]|
            (left.max(x),top.max(y),right.min(x+w),bottom.min(y+h)));
        if right<=left || bottom<=top{continue;}
        pass.set_viewport((origin[0]+x) as f32,(origin[1]+y) as f32,width as f32,height as f32,0.,1.);
        pass.set_scissor_rect(left,top,right-left,bottom-top);
        pass.set_pipeline(&draw.pipeline);
        if let Some(texture)=&draw.texture {pass.set_bind_group(0,texture,&[]);}
        pass.set_vertex_buffer(0,draw.vertices.slice(..));
        pass.draw(0..draw.rows,0..1);
    }
}

pub struct Offscreen {
    gpu:std::sync::Arc<ba_fluid_gpu::gpu_context::GpuContext>,
    renderer:Renderer,
}

impl Offscreen {
    pub fn new()->Result<Self> {
        let gpu=ba_fluid_gpu::gpu_context::GpuContext::acquire()?;
        let renderer=Renderer::new(&gpu.device,w::TextureFormat::Rgba8Unorm,Some(w::TextureFormat::Depth32Float));
        Ok(Self{gpu,renderer})
    }

    pub fn read(&mut self,frame:&Frame,budget:u64,timeout:Duration)->Result<Vec<u8>> {
        let [width,height]=frame.size;
        let device=&self.gpu.device;
        let queue=&self.gpu.queue;
        let limits=device.limits();
        ensure!(width>0 && height>0 && width<=limits.max_texture_dimension_2d&&height<=limits.max_texture_dimension_2d,"invalid Python GPU target dimensions");
        ensure!(frame.clear.iter().all(|v|v.is_finite()) && (0.0..=1.0).contains(&frame.depth),"invalid GPU clear values");
        let stride=(width*4).next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
        let staging_size=u64::from(stride)*u64::from(height);
        let target_bytes=u64::from(width)*u64::from(height)*12+staging_size;
        ensure!(target_bytes<=budget && staging_size<=limits.max_buffer_size,"Python GPU target exceeds the memory budget");
        let draws=self.renderer.prepare(device,queue,&frame.batches,frame.size,budget-target_bytes)?;
        let extent=w::Extent3d{width,height,depth_or_array_layers:1};
        let base=w::TextureDescriptor{label:None,size:extent,mip_level_count:1,sample_count:1,dimension:w::TextureDimension::D2,format:w::TextureFormat::Rgba8Unorm,usage:w::TextureUsages::RENDER_ATTACHMENT|w::TextureUsages::COPY_SRC,view_formats:&[]};
        let color=device.create_texture(&base);
        let depth=device.create_texture(&w::TextureDescriptor{format:w::TextureFormat::Depth32Float,usage:w::TextureUsages::RENDER_ATTACHMENT,..base});
        let view=color.create_view(&Default::default());
        let depth_view=depth.create_view(&Default::default());
        let mut encoder=device.create_command_encoder(&Default::default());
        let [r,g,b,a]=frame.clear;
        {
            let mut pass=encoder.begin_render_pass(&w::RenderPassDescriptor{label:Some("Python GPU offscreen"),color_attachments:&[
                Some(w::RenderPassColorAttachment{view:&view,depth_slice:None,resolve_target:None,ops:w::Operations{load:w::LoadOp::Clear(w::Color{r,g,b,a}),store:w::StoreOp::Store}})
            ],depth_stencil_attachment:Some(w::RenderPassDepthStencilAttachment{view:&depth_view,depth_ops:Some(w::Operations{load:w::LoadOp::Clear(frame.depth),store:w::StoreOp::Discard}),stencil_ops:None}),timestamp_writes:None,occlusion_query_set:None,multiview_mask:None});
            paint(&mut pass,&draws,[0,0]);
        }
        let staging=device.create_buffer(&w::BufferDescriptor{label:None,size:staging_size,usage:w::BufferUsages::COPY_DST|w::BufferUsages::MAP_READ,mapped_at_creation:false});
        encoder.copy_texture_to_buffer(color.as_image_copy(),w::TexelCopyBufferInfo{buffer:&staging,layout:w::TexelCopyBufferLayout{offset:0,bytes_per_row:Some(stride),rows_per_image:Some(height)}},extent);
        let (send,recv)=std::sync::mpsc::sync_channel(1);
        encoder.map_buffer_on_submit(&staging,w::MapMode::Read,..,move|result|{let _=send.send(result);});
        let index=queue.submit([encoder.finish()]);
        device.poll(w::PollType::Wait{submission_index:Some(index),timeout:Some(timeout)})?;
        recv.try_recv()??;
        let mut bytes=Vec::with_capacity((width*height*4) as usize);
        {
            let mapped=staging.slice(..).get_mapped_range()?;
            for row in mapped.chunks_exact(stride as usize).rev() {bytes.extend_from_slice(&row[..width as usize*4]);}
        }
        staging.unmap();
        Ok(bytes)
    }
}
