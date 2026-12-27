use crate::editor::Cx;
use ba_edit::python_draw::{Batch,Draw,Renderer};
use eframe::{egui_wgpu as bridge,wgpu as w};
use egui::{Align2,Color32,FontId,Painter,Rect,pos2,vec2};
use serde::Deserialize;
use serde_json::{Value,json};
use std::sync::{Arc,Mutex};
use std::time::{Duration,Instant};

const SAMPLE:&str=r#"
const result={serial:params.serial,frames:[]};
if (!bpy.utils.python_draw_spaces().includes(params.space)) return result;
const area=C.window?.screen?.areas[params.area];
if (!area || area.type!==params.space) return result;
const region=area.regions.values().find(r=>r.type==='WINDOW');
if (region) result.frames=bpy.utils.python_draw(params.space,params.view,{window:C.window,screen:C.window.screen,area,region,space_data:area.spaces.active});
return result;
"#;

const INTERVAL:Duration=Duration::from_millis(34);
const BUFFER_BUDGET:u64=64*1024*1024;

#[derive(Deserialize)]
struct Text {
    text:String,
    position:[f32;3],
    size:f32,
    color:[f32;4],
}

#[derive(Deserialize)]
struct Layer {
    phase:String,
    #[serde(default)]
    batches:Vec<Batch>,
    #[serde(default)]
    text:Vec<Text>,
    error:Option<String>,
}

#[derive(Default)]
pub(crate) struct Layers {
    pub(crate) pre:Vec<Batch>,
    pub(crate) post:Vec<Batch>,
    pixel:Vec<Batch>,
    text:Vec<Text>,
    size:[u32;2],
    error:Arc<Mutex<Option<String>>>,
}

#[derive(Default)]
pub(crate) struct Sample {
    last:Value,
    next:u64,
    reply:u64,
    last_poll:Option<Instant>,
    layers:Option<Arc<Layers>>,
}

impl Sample {
    pub fn update(&mut self,ui:&egui::Ui,cx:&mut Cx<'_>,space:&str,rect:Rect,view:impl FnOnce()->Value)->Option<Arc<Layers>> {
        if !cx.client.has_python_draw(space) {
            if !self.last.is_null() {*self=Self::default();}
            return None;
        }
        let mut view=view();
        let key=format!("python.draw.{}",cx.area);
        let size=rect.size()*ui.ctx().pixels_per_point();
        let size=[size.x,size.y].map(|n|n.round().max(1.) as u32);
        view["size"]=json!(size);
        let now=Instant::now();
        if self.last!=view {
            self.last=view;
            self.next=self.next.wrapping_add(1);
            self.layers=None;
            cx.client.invalidate(&key);
        } else if self.layers.is_some() && self.last_poll.is_none_or(|then|now.duration_since(then)>=INTERVAL) {
            self.last_poll=Some(now);
            cx.client.invalidate(&key);
        }
        let params=json!({"serial":self.next,"space":space,"area":cx.area,"view":self.last});
        if let Some((reply,result))=cx.client.query_serial(&key,SAMPLE,params) && reply!=self.reply {
            self.reply=reply;
            match result {
                Ok(value) if value["serial"].as_u64()==Some(self.next)=>{
                    let mut output=Layers{size,..Layers::default()};
                    match serde_json::from_value::<Vec<Layer>>(value["frames"].clone()) {
                        Ok(layers) if layers.is_empty()=>{self.layers=None;return None;}
                        Ok(layers)=>for layer in layers {
                            if let Some(error)=layer.error {*output.error.lock().unwrap()=Some(error);}
                            match layer.phase.as_str(){
                                "PRE_VIEW"=>output.pre.extend(layer.batches),
                                "POST_VIEW"=>output.post.extend(layer.batches),
                                "POST_PIXEL"=>output.pixel.extend(layer.batches),
                                _=>{},
                            }
                            output.text.extend(layer.text);
                        },
                        Err(error)=>{*output.error.lock().unwrap()=Some(error.to_string());}
                    }
                    self.layers=Some(Arc::new(output));
                    self.last_poll=Some(now);
                }
                Err(error)=>{
                    let output=Layers{size,..Layers::default()};
                    *output.error.lock().unwrap()=Some(error.clone());
                    self.layers=Some(Arc::new(output));
                }
                _=>{cx.client.invalidate(&key);}
            }
        }
        if self.layers.is_some(){ui.ctx().request_repaint_after(INTERVAL);}
        self.layers.clone()
    }
}

impl Layers {
    pub(crate) fn matches(&self,size:[u32;2])->bool {self.size==size}

    pub(crate) fn remember_error(&self,error:impl ToString){*self.error.lock().unwrap()=Some(error.to_string());}

    pub fn overlay(self:&Arc<Self>,painter:&Painter,rect:Rect,id:egui::Id,format:w::TextureFormat) {
        if !self.pixel.is_empty() {
            painter.add(bridge::Callback::new_paint_callback(rect,Overlay{id,format,layers:self.clone()}));
        }
        let ratio=vec2(rect.width()/self.size[0] as f32,rect.height()/self.size[1] as f32);
        for text in &self.text {
            let [x,y,_]=text.position;
            let [r,g,b,a]=text.color.map(|v|(v.clamp(0.,1.)*255.).round() as u8);
            if !x.is_finite() || !y.is_finite() || !text.size.is_finite(){continue;}
            painter.text(pos2(rect.left()+x*ratio.x,rect.bottom()-y*ratio.y),Align2::LEFT_BOTTOM,
                &text.text,FontId::proportional((text.size*ratio.y).max(1.)),Color32::from_rgba_unmultiplied(r,g,b,a));
        }
        if let Some(error)=self.error.lock().unwrap().as_deref(){
            painter.text(rect.left_bottom()+vec2(8.,-8.),Align2::LEFT_BOTTOM,error,FontId::proportional(12.),Color32::LIGHT_RED);
        }
    }
}

struct Overlay { id:egui::Id,format:w::TextureFormat,layers:Arc<Layers> }
struct Gpu {
    renderer:Renderer,
    frames:std::collections::HashMap<egui::Id,(std::sync::Weak<Layers>,Vec<Draw>)>,
}

impl bridge::CallbackTrait for Overlay {
    fn prepare(&self,device:&w::Device,queue:&w::Queue,_:&bridge::ScreenDescriptor,_:&mut w::CommandEncoder,resources:&mut bridge::CallbackResources)->Vec<w::CommandBuffer> {
        if resources.get::<Gpu>().is_none(){resources.insert(Gpu{renderer:Renderer::new(device,self.format,None),frames:Default::default()});}
        let gpu=resources.get_mut::<Gpu>().unwrap();
        gpu.frames.retain(|_,(layers,_)|layers.strong_count()>0);
        if !gpu.frames.get(&self.id).is_some_and(|(layers,_)|layers.ptr_eq(&Arc::downgrade(&self.layers))) {
            let draws=gpu.renderer.prepare(device,queue,&self.layers.pixel,self.layers.size,BUFFER_BUDGET)
                .unwrap_or_else(|error|{self.layers.remember_error(error);Vec::new()});
            gpu.frames.insert(self.id,(Arc::downgrade(&self.layers),draws));
        }
        Vec::new()
    }

    fn paint(&self,info:egui::PaintCallbackInfo,pass:&mut w::RenderPass<'static>,resources:&bridge::CallbackResources){
        let viewport=info.viewport_in_pixels();
        let clip=info.clip_rect_in_pixels();
        if !self.layers.matches([viewport.width_px as u32,viewport.height_px as u32]){return;}
        if let Some(gpu)=resources.get::<Gpu>() && let Some((_,draws))=gpu.frames.get(&self.id){
            ba_edit::python_draw::paint_clipped(pass,draws,[viewport.left_px as u32,viewport.top_px as u32],
                Some([clip.left_px as u32,clip.top_px as u32,clip.width_px as u32,clip.height_px as u32]));
        }
    }
}
