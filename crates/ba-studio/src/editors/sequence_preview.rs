//! Sequencer preview images, scopes and the overlay drawn over them: selected strip outlines,
//! the edited text's caret and the overlay frame.

use crate::editor::Cx;
use crate::timeline::MediaWorker;
use ba_ui_rpc::{bku2::{ActionCall,sequencer::Preview},qoi::QoiImage};
use egui::{Color32, Painter, Pos2, Rect, Shape, Stroke, StrokeKind, TextureHandle, TextureOptions, Ui, pos2, vec2};
use serde_json::Value;
use std::sync::mpsc;

/// Client revision, area, frame, subframe bits and pixel size of a requested image.
pub(super) type PreviewKey=(u64,u64,i32,u32,[u32;2]);
type PreviewResult=mpsc::Receiver<Result<(u64,QoiImage),String>>;

#[derive(Clone,Copy,Default,PartialEq,Eq)]
pub(super) enum Display { #[default] Image, Waveform, Parade, Vectorscope, Histogram }

impl Display {
    pub fn parse(mode:&str)->Self {
        match mode {"WAVEFORM"=>Self::Waveform,"RGB_PARADE"=>Self::Parade,"VECTOR_SCOPE"=>Self::Vectorscope,
            "HISTOGRAM"=>Self::Histogram,_=>Self::Image}
    }
}

/// One sequencer frame rendered by the daemon, kept until a different one is wanted.
#[derive(Default)]
pub(super) struct FrameImage {
    worker:Option<MediaWorker<QoiImage>>,
    pending:Option<(PreviewKey,PreviewResult)>,
    done:Option<PreviewKey>,
    pub texture:Option<TextureHandle>,
    pub error:Option<String>,
}

impl FrameImage {
    pub fn update(&mut self,ui:&Ui,cx:&mut Cx<'_>,name:&str,key:PreviewKey,display:Display) {
        if let Some((submitted,rx))=self.pending.take() {
            match rx.try_recv() {
                Ok(Ok((revision,image)))=>{
                    self.done=Some((revision,submitted.1,submitted.2,submitted.3,submitted.4));
                    let image=if display==Display::Image {
                        egui::ColorImage::from_rgba_unmultiplied([image.width as usize,image.height as usize],&image.pixels)
                    }else{scope(&image,display)};
                    if let Some(texture)=&mut self.texture {texture.set(image,TextureOptions::LINEAR);}
                    else{self.texture=Some(ui.ctx().load_texture(name,image,TextureOptions::LINEAR));}
                    self.error=None;
                }
                Ok(Err(error))=>{self.done=Some(submitted);self.error=Some(error);}
                Err(mpsc::TryRecvError::Empty)=>self.pending=Some((submitted,rx)),
                Err(mpsc::TryRecvError::Disconnected)=>{
                    self.done=Some(submitted);self.worker=None;
                    self.error=Some("Sequencer preview worker disconnected".into());
                }
            }
        }
        if self.pending.is_none()&&self.done!=Some(key)&&key.1!=0
            && let Some(socket)=cx.client.socket()
        {
            let worker=self.worker.get_or_insert_with(||MediaWorker::new(socket.clone(),
                |bytes|ba_ui_rpc::qoi::decode_rgba8(&bytes).map_err(|e|e.to_string())));
            let request=Preview{area_uid:key.1,frame:key.2,subframe:f32::from_bits(key.3),size:key.4};
            match worker.submit(ActionCall::SequencerPreview(request),ui.ctx()) {
                Ok(rx)=>self.pending=Some((key,rx)),
                Err(error)=>{self.done=Some(key);self.error=Some(error);}
            }
        }
    }
}

/// Plot a frame's pixels as a waveform, RGB parade, vectorscope or histogram.
fn scope(image:&QoiImage,display:Display)->egui::ColorImage {
    let width=image.width.max(1) as usize;
    let pixels=image.pixels.chunks_exact(4);
    let count=(image.pixels.len()/4).max(1);
    let [w,h]=match display {Display::Vectorscope=>[256,256],Display::Histogram=>[256,128],
        Display::Parade=>[768,256],_=>[512,256]};
    let mut sum=vec![[0u32;3];w*h];
    let mut put=|x:usize,y:usize,color:[u8;3]|{
        let cell=&mut sum[y.min(h-1)*w+x.min(w-1)];
        for (total,value) in cell.iter_mut().zip(color) {*total=total.saturating_add(u32::from(value));}
    };
    let level=|value:u8|h-1-usize::from(value)*(h-1)/255;
    match display {
        Display::Histogram=>{
            let mut bins=[[0u32;256];3];
            for px in pixels {for channel in 0..3 {bins[channel][usize::from(px[channel])]+=1;}}
            let peak=bins.iter().flatten().copied().max().unwrap_or(0).max(1);
            let mut out=vec![Color32::BLACK;w*h];
            for x in 0..w {
                let heights:[usize;3]=std::array::from_fn(|c|(u64::from(bins[c][x])*h as u64/u64::from(peak)) as usize);
                for y in 0..h {
                    let [r,g,b]=heights.map(|height|if h-y<=height{200}else{0});
                    out[y*w+x]=Color32::from_rgb(r,g,b);
                }
            }
            return egui::ColorImage::new([w,h],out);
        }
        Display::Vectorscope=>for px in pixels {
            let [r,g,b]=[px[0],px[1],px[2]].map(|v|f32::from(v)/255.);
            let u=-0.168_736*r-0.331_264*g+0.5*b;
            let v=0.5*r-0.418_688*g-0.081_312*b;
            put(((0.5+u)*(w-1) as f32) as usize,((0.5-v)*(h-1) as f32) as usize,[px[0],px[1],px[2]]);
        },
        Display::Parade=>for (i,px) in pixels.enumerate() {
            let x=(i%width)*(w/3)/width;
            for channel in 0..3 {
                let mut color=[64;3];
                color[channel]=255;
                put(channel*(w/3)+x,level(px[channel]),color);
            }
        },
        _=>for (i,px) in pixels.enumerate() {
            let luma=(u32::from(px[0])*54+u32::from(px[1])*183+u32::from(px[2])*19)>>8;
            put((i%width)*w/width,level(luma as u8),[px[0],px[1],px[2]]);
        },
    }
    // Sparse cells stay visible: the gain assumes samples spread over a tenth of a column.
    let gain=(w*h) as f32*0.1/count as f32;
    let out=sum.iter().map(|cell|{
        let [r,g,b]=cell.map(|v|(v as f32*gain).min(255.) as u8);
        Color32::from_rgb(r,g,b)
    }).collect();
    egui::ColorImage::new([w,h],out)
}

/// Draw a scope texture and its graticule into the image's screen rectangle.
pub(super) fn draw_scope(p:&Painter,shot:Rect,texture:&TextureHandle,display:Display) {
    let rect=if display==Display::Vectorscope {
        Rect::from_center_size(shot.center(),vec2(1.,1.)*shot.width().min(shot.height()))
    }else{shot};
    p.image(texture.id(),rect,Rect::from_min_max(Pos2::ZERO,pos2(1.,1.)),Color32::WHITE);
    let grid=Stroke::new(1.,Color32::from_gray(90));
    match display {
        Display::Vectorscope=>{
            p.circle_stroke(rect.center(),rect.width()*0.5,grid);
            p.line_segment([rect.center_top(),rect.center_bottom()],grid);
            p.line_segment([rect.left_center(),rect.right_center()],grid);
        }
        Display::Histogram=>{p.rect_stroke(rect,0.,grid,StrokeKind::Middle);}
        _=>for step in 0..=4 {
            let y=rect.bottom()-rect.height()*step as f32/4.;
            p.line_segment([pos2(rect.left(),y),pos2(rect.right(),y)],grid);
        },
    }
}

#[derive(Clone,Copy,PartialEq,Eq,Debug)]
pub(super) enum GizmoAction { Move, Rotate, Scale }

/// The 2D transform gizmo of the Move, Rotate, Scale and Transform tools.
#[derive(Clone,Copy)]
pub(super) struct Gizmo { pub pivot:Pos2, pub translate:bool, pub rotate:bool, pub scale:bool }

impl Gizmo {
    const ARROW:f32=60.;
    fn scale_reach(self)->f32 {if self.translate {85.}else{Self::ARROW}}
    fn ring(self)->f32 {if self.translate||self.scale {105.}else{70.}}

    fn end(self,axis:usize,length:f32)->Pos2 {
        self.pivot+if axis==0 {vec2(length,0.)}else{vec2(0.,-length)}
    }

    /// The handle under `at`, with its axis constraint.
    pub fn hit(self,at:Pos2)->Option<(GizmoAction,Option<usize>)> {
        if self.translate&&at.distance(self.pivot)<=10. {return Some((GizmoAction::Move,None));}
        for axis in 0..2 {
            if self.scale&&at.distance(self.end(axis,self.scale_reach()))<=8. {return Some((GizmoAction::Scale,Some(axis)));}
            let d=at-self.pivot;
            let (along,across)=if axis==0 {(d.x,d.y)}else{(-d.y,d.x)};
            if self.translate&&across.abs()<=6.&&(0. ..=Self::ARROW+6.).contains(&along) {
                return Some((GizmoAction::Move,Some(axis)));
            }
        }
        (self.rotate&&(at.distance(self.pivot)-self.ring()).abs()<=8.).then_some((GizmoAction::Rotate,None))
    }

    pub fn draw(self,p:&Painter) {
        let colors=[Color32::from_rgb(255,70,90),Color32::from_rgb(120,210,50)];
        for (axis,color) in colors.into_iter().enumerate() {
            let stroke=Stroke::new(2.,color);
            if self.translate {
                let (tip,base)=(self.end(axis,Self::ARROW+10.),self.end(axis,Self::ARROW));
                let side=if axis==0 {vec2(0.,5.)}else{vec2(5.,0.)};
                p.line_segment([self.pivot,base],stroke);
                p.add(Shape::convex_polygon(vec![tip,base+side,base-side],color,Stroke::NONE));
            }
            if self.scale {
                let end=self.end(axis,self.scale_reach());
                if !self.translate {p.line_segment([self.pivot,end],stroke);}
                p.rect_filled(Rect::from_center_size(end,vec2(9.,9.)),0.,color);
            }
        }
        if self.translate {p.circle_stroke(self.pivot,8.,Stroke::new(1.5,Color32::WHITE));}
        if self.rotate {p.circle_stroke(self.pivot,self.ring(),Stroke::new(1.5,Color32::WHITE));}
    }
}

/// Geometry from `Scene.studio_preview_overlay`, in canvas pixels from the center, y up.
#[derive(Default)]
pub(super) struct Outlines {
    quads:Vec<([Pos2;4],bool,Pos2)>,
    outlines:bool,
    caret:Option<[Pos2;2]>,
    selection:Vec<[Pos2;4]>,
    /// Frame offset of the shown overlay frame.
    pub offset:Option<i32>,
    /// Canvas fractions `[xmin, xmax, ymin, ymax]` of a rectangular overlay frame.
    pub rect:[f32;4],
}

fn point(v:&Value)->Pos2 {
    pos2(v[0].as_f64().unwrap_or(0.) as f32,v[1].as_f64().unwrap_or(0.) as f32)
}
fn quad(v:&Value)->[Pos2;4] {std::array::from_fn(|i|point(&v[i]))}

impl Outlines {
    pub fn parse(v:&Value,outlines:bool)->Self {
        let quads=v["quads"].as_array().into_iter().flatten()
            .map(|q|(quad(&q[0]),q[1]==true,point(&q[2]))).collect();
        let text=&v["text"];
        let frame=&v["frame"];
        Self {quads,outlines,
            caret:text["caret"].is_array().then(||[point(&text["caret"][0]),point(&text["caret"][1])]),
            selection:text["selection"].as_array().into_iter().flatten().map(quad).collect(),
            offset:(frame["show"]==true).then(||frame["offset"].as_i64().unwrap_or(0) as i32),
            rect:std::array::from_fn(|i|frame["rect"][i].as_f64().unwrap_or(0.) as f32),
        }
    }

    /// Screen position of the median origin of the selected strips.
    pub fn pivot(&self,center:Pos2,unit:f32)->Option<Pos2> {
        let sum=self.quads.iter().fold(egui::Vec2::ZERO,|sum,(_,_,origin)|sum+origin.to_vec2());
        let mean=sum/self.quads.len().max(1) as f32;
        (!self.quads.is_empty()).then(||center+vec2(mean.x,-mean.y)*unit)
    }

    /// `unit` is screen points per canvas pixel and `center` the canvas center on screen.
    pub fn draw(&self,p:&Painter,center:Pos2,unit:f32,selected:Color32) {
        let at=|v:Pos2|center+vec2(v.x,-v.y)*unit;
        for (corners,active,origin) in self.quads.iter().filter(|_|self.outlines) {
            let color=if *active {Color32::WHITE}else{selected};
            p.add(Shape::closed_line(corners.map(at).to_vec(),Stroke::new(2.,color)));
            p.circle(at(*origin),3.5,Color32::WHITE,Stroke::new(1.5,Color32::BLACK));
        }
        for span in &self.selection {
            p.add(Shape::convex_polygon(span.map(at).to_vec(),
                Color32::from_rgba_unmultiplied(120,170,255,80),Stroke::NONE));
        }
        if let Some(caret)=self.caret {
            // Blender's caret is ten canvas pixels wide.
            p.line_segment(caret.map(at),Stroke::new((10.*unit).max(1.),Color32::from_rgb(120,170,255)));
        }
    }
}
