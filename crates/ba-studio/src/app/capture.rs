use super::{Action,theme};
use base64::{Engine,engine::general_purpose::STANDARD};
use egui::{Align2,Area,ColorImage,Context,FontId,Id,Key,Order,PointerButton,Pos2,Rect,Sense,Stroke,StrokeKind,vec2};
use serde_json::json;
use std::{path::PathBuf,sync::{Arc,mpsc::{Receiver,TryRecvError,channel}}};

pub(super) enum Capture {
    Select(Action),
    Window(Action,Option<PathBuf>),
    Waiting { action:Action, root:Option<PathBuf>, image:Receiver<Arc<ColorImage>>, crop:Option<([Pos2;2],Rect)> },
}

pub(super) enum Outcome {
    Pending(Capture),
    Ready(Action,Option<PathBuf>),
    Cancelled,
    Failed(String),
}

impl Capture {
    pub fn new(action:Action)->Self {Self::Select(action)}

    pub fn window(action:Action,root:Option<PathBuf>)->Self {Self::Window(action,root)}

    fn wait(ctx:&Context,action:Action,root:Option<PathBuf>,crop:Option<([Pos2;2],Rect)>)->Outcome {
        let (send,image)=channel();
        let wake=ctx.clone();
        let viewport=ctx.viewport_id();
        ctx.request_screenshot(move|pixels|{
            if send.send(pixels).is_ok(){
                wake.request_repaint_of(viewport);
                wake.request_repaint_of(egui::ViewportId::ROOT);
            }
        });
        Outcome::Pending(Self::Waiting{action,root,image,crop})
    }

    pub fn show(self,ctx:&Context)->Outcome {
        if ctx.input(|input|input.key_pressed(Key::Escape)){return Outcome::Cancelled;}
        match self {
            Self::Select(action)=>{
                let viewport=ctx.viewport_rect();
                let points=Area::new(Id::new("studio.asset.capture")).order(Order::Foreground)
                    .fixed_pos(viewport.min).default_size(viewport.size()).show(ctx,|ui| {
                        let (_,response)=ui.allocate_exact_size(viewport.size(),Sense::drag());
                        let response=response.on_hover_cursor(egui::CursorIcon::Crosshair);
                        let origin=Id::new("studio.asset.capture.origin");
                        if response.drag_started_by(PointerButton::Primary) {
                            let press=ui.input(|input|input.pointer.press_origin());
                            if let Some(press)=press {ui.data_mut(|data|data.insert_temp(origin,press));}
                        }
                        if response.drag_stopped_by(PointerButton::Primary) {
                            let start=ui.data_mut(|data|data.remove_temp::<Pos2>(origin));
                            if let Some(pair)=start.zip(response.interact_pointer_pos().or_else(||ui.input(|input|input.pointer.latest_pos()))) {
                                return Some([pair.0,pair.1]);
                            }
                        }
                        if response.dragged_by(PointerButton::Primary) {
                            let start=ui.data(|data|data.get_temp::<Pos2>(origin));
                            if let Some((a,b))=start.zip(response.interact_pointer_pos()) {
                                let b=square_endpoint(a,b,viewport,&action);
                                ui.painter().rect_stroke(Rect::from_two_pos(a,b),0.,Stroke::new(1.,theme::SELECTED),StrokeKind::Inside);
                            }
                        } else {
                            ui.painter().text(viewport.center_top()+vec2(0.,18.),Align2::CENTER_TOP,
                                "Drag to select the asset preview  ·  Esc Cancel",FontId::proportional(13.),theme::FOREGROUND);
                        }
                        None
                    }).inner;
                let Some(points)=points else {return Outcome::Pending(Self::Select(action));};
                Self::wait(ctx,action,None,Some((points,viewport)))
            }
            Self::Window(action,root)=>Self::wait(ctx,action,root,None),
            Self::Waiting{action,root,image,crop}=>match image.try_recv() {
                Ok(image)=>match request(action,&image,crop) {
                    Ok(action)=>Outcome::Ready(action,root),
                    Err(message)=>Outcome::Failed(message),
                },
                Err(TryRecvError::Empty)=>Outcome::Pending(Self::Waiting{action,root,image,crop}),
                Err(TryRecvError::Disconnected)=>Outcome::Failed("The window did not return a screenshot".into()),
            },
        }
    }
}

fn square_endpoint(a:Pos2,b:Pos2,view:Rect,action:&Action)->Pos2 {
    if !action.args["force_square"].as_bool().unwrap_or(true){return b;}
    let delta=b-a;
    let (x_limit,y_limit)=(if delta.x<0. {a.x-view.left()}else{view.right()-a.x},
        if delta.y<0. {a.y-view.top()}else{view.bottom()-a.y});
    let side=delta.x.abs().max(delta.y.abs()).min(x_limit.min(y_limit)).max(0.);
    a+vec2(side.copysign(delta.x),side.copysign(delta.y))
}

fn request(mut action:Action,image:&ColorImage,crop:Option<([Pos2;2],Rect)>)->Result<Action,String> {
    let [width,height]=image.size();
    if width==0||height==0{return Err("The window has no visible pixels".into());}
    if let Some((points,viewport))=crop {
        if !viewport.is_positive(){return Err("The window has no visible pixels".into());}
        let [p1,p2]=points.map(|p|{
            let x=((p.x-viewport.left())/viewport.width()*width as f32).round().clamp(0.,(width-1) as f32) as usize;
            let y=((p.y-viewport.top())/viewport.height()*height as f32).round().clamp(0.,(height-1) as f32) as usize;
            [x,height-1-y]
        });
        if !action.args.is_object(){action.args=json!({});}
        action.args["p1"]=json!(p1);action.args["p2"]=json!(p2);
    }
    let bytes=image.pixels().len()*4;
    if bytes.div_ceil(3)*4>=ba_protocol::MAX_FRAME_BYTES {
        return Err("The window screenshot exceeds the session transport's frame size".into());
    }
    let mut rgba=Vec::with_capacity(bytes);
    for pixel in image.pixels() {rgba.extend_from_slice(&pixel.to_srgba_unmultiplied());}
    if !action.members.is_object(){action.members=json!({});}
    action.members["window_capture"]=json!({"width":width,"height":height,"rgba":STANDARD.encode(rgba)});
    action.exec="EXEC_DEFAULT";
    Ok(action)
}
