use super::{Session, camera::Camera, transport::{self, Endpoint}};
use ba_ui_rpc::{bku2::viewport::{Render,RenderMode}, qoi::QoiImage};
use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use glam::Vec3;
use std::{sync::{Arc, mpsc},time::{Duration, Instant}};

#[derive(Clone, PartialEq)]
struct Key {
    revision: u64,
    request: Render,
}

pub(super) struct Image {
    pub texture: TextureHandle,
    pixels: QoiImage,
}

#[derive(Default)]
pub(super) struct Rendered {
    endpoint: Option<Arc<Endpoint>>,
    desired: Option<(Key, Instant)>,
    pending: Option<(Key, mpsc::Receiver<Result<(u64, QoiImage), String>>)>,
    last: Option<(Key, Result<Image, String>)>,
    raster_rect: Option<egui::Rect>,
}

fn image_point(image:&QoiImage,rect:egui::Rect,point:egui::Pos2)->[u32;2] {
    let x=(point.x-rect.left())/rect.width();
    let y=(point.y-rect.top())/rect.height();
    [((x*image.width as f32) as u32).min(image.width-1),((y*image.height as f32) as u32).min(image.height-1)]
}

fn rgb(image:&QoiImage,[x,y]:[u32;2])->[f32;3] {
    let index=(y as usize*image.width as usize+x as usize)*4;
    std::array::from_fn(|i|f32::from(image.pixels[index+i])/255.0)
}

pub(super) fn pixel_line(from:[u32;2],end:[u32;2],mut emit:impl FnMut([u32;2])) {
    let [mut x,mut y]=from.map(i64::from);
    let [last_x,last_y]=end.map(i64::from);
    let dx=(last_x-x).abs();
    let dy=-(last_y-y).abs();
    let sx=(last_x-x).signum();
    let sy=(last_y-y).signum();
    let mut err=dx+dy;
    // The first pixel belongs to the preceding segment.
    while x!=last_x||y!=last_y {
        let both=err*2;
        if both>=dy {err+=dy;x+=sx;}
        if both<=dx {err+=dx;y+=sy;}
        emit([x as u32,y as u32]);
    }
}

impl Image {
    pub(super) fn color_line(&self,rect:egui::Rect,from:Option<[u32;2]>,to:egui::Pos2,mut emit:impl FnMut([f32;3]))->[u32;2] {
        let end=image_point(&self.pixels,rect,to);
        if let Some(from)=from {pixel_line(from,end,|point|emit(rgb(&self.pixels,point)));}
        else {emit(rgb(&self.pixels,end));}
        end
    }
}

impl Rendered {
    pub(super) fn current(&self,camera:Camera,revision:u64)->Option<&Image> {
        let (key,image)=self.last.as_ref()?;
        if key.revision!=revision||self.desired.as_ref().is_none_or(|(desired,_)|desired!=key)||
            key.request.camera_to_world!=camera.view.inverse().to_cols_array() {return None;}
        image.as_ref().ok()
    }

    pub fn pixel(&self,camera:Camera,point:egui::Pos2)->Option<[f32;3]> {
        let (key,_)=self.last.as_ref()?;
        let image=&self.current(camera,key.revision)?.pixels;
        Some(rgb(image,image_point(image,self.raster_rect?,point)))
    }

    pub fn image(&mut self,context:&Context,session:&Session,camera:Camera,revision:u64,area:usize,area_token:Option<u64>,
        mode:RenderMode,moving:bool)->Option<&Result<Image,String>>{
        if !self.endpoint.as_ref().is_some_and(|old| Arc::ptr_eq(old,&session.endpoint)) {
            *self=Self {endpoint:Some(session.endpoint.clone()),..Self::default()};
        }
        self.raster_rect=Some(camera.rect);
        let scale=context.pixels_per_point();
        let size=[camera.rect.width(),camera.rect.height()].map(|v|(v*scale).round() as u32);
        let inverse = camera.projection.inverse();
        let clip = [0.0,1.0].map(|z| -inverse.project_point3(Vec3::new(0.0,0.0,z)).z);
        let vertical_fov=if camera.orthographic {42.0} else {2.0 * camera.projection.y_axis.y.recip().atan().to_degrees()};
        let ortho_scale=camera.orthographic.then(||2.0*camera.projection.x_axis.x.recip().max(camera.projection.y_axis.y.recip()));
        let key=Key {revision,request:Render {size,camera_to_world:camera.view.inverse().to_cols_array(),clip,vertical_fov,
            ortho_scale,mode,area:u32::try_from(area).ok(),window:session.window,area_token:area_token.filter(|_|session.window.is_some())}};
        if moving || self.desired.as_ref().is_none_or(|(previous,_)|previous!=&key) {self.desired=Some((key.clone(),Instant::now()));}
        if let Some((key, job))=&self.pending {
            let completed=match job.try_recv() {
                Ok(result)=>Some(result),
                Err(mpsc::TryRecvError::Disconnected)=>Some(Err("Viewport render connection closed".to_owned())),
                Err(mpsc::TryRecvError::Empty)=>None,
            };
            if let Some(result)=completed {
                if key==&self.desired.as_ref().unwrap().0 {
                    let output=result.and_then(|(rev,image)| {
                        if rev!=key.revision {return Err("Scene changed during rendering".to_owned());}
                        let rgba=ColorImage::from_rgba_unmultiplied([image.width as usize,image.height as usize],&image.pixels);
                        let texture=context.load_texture("Viewport render",rgba,TextureOptions::LINEAR);
                        if super::perf_enabled() {
                            eprintln!("BA_STUDIO_RENDER_READY mode={:?} rev={rev}",key.request.mode);
                        }
                        Ok(Image {texture,pixels:image})
                    });
                    self.last=Some((key.clone(),output));
                }
                self.pending=None;
            }
        }
        if let Some((_,ready))=self.last.as_ref().filter(|(last,_)|last==&key) {
            return (!moving||mode==RenderMode::TexturePaint).then_some(ready);
        }
        let delay=Duration::from_millis(180);
        if !moving && self.pending.is_none() && size.into_iter().all(|p|p>0) {
            let elapsed=self.desired.as_ref().unwrap().1.elapsed();
            if elapsed>=delay {self.pending=Some((key.clone(),transport::render(session.endpoint.clone(),key.request,context.clone())));}
            else {context.request_repaint_after(delay-elapsed);}
        }
        None
    }
}
