use super::super::{camera::Camera,tools::Gesture};
use crate::{client::Client,timeline::stream::Worker};
use ba_ui_rpc::bku2::{self,ActionCall,transform::{Request,Result as Reply,StrokeDelta,StrokePoint,StrokeView}};
use egui::{Context,Event,Key,PointerButton,Pos2};
use std::{collections::BTreeMap,sync::{Arc,mpsc::{Receiver,TryRecvError}}};

pub(super) enum Outcome {Running,Finished(u64),Cancelled,Replay}

pub(super) struct Modal {
    worker:Worker<Reply>,
    pending:Option<Receiver<Result<(u64,Reply),String>>>,
    pub gesture:Gesture,
    start_camera:Camera,
    sent:usize,
    ending:Option<bool>,
    resolved:bool,
    replay:Option<bool>,
    positions:BTreeMap<u32,[f32;3]>,
    colors:BTreeMap<u32,[f32;4]>,
    masks:BTreeMap<u32,[f32;1]>,
    pub preview:Option<Arc<StrokeDelta>>,
}

fn point(camera:Camera,(pos,time,pressure):(Pos2,f64,f32))->StrokePoint {
    StrokePoint {mouse:[pos.x-camera.rect.left(),camera.rect.bottom()-pos.y],pressure,time:time as f32,tilt:[0.;2]}
}

impl Modal {
    pub(super) fn begin(client:&Client,ui:&Context,camera:Camera,gesture:Gesture,operator:&str,released:bool)->Result<Self,String> {
        let context=client.transform_context().ok_or("The brush region is not available")?;
        let socket=client.socket().ok_or("The session disconnected before the brush stroke")?;
        let worker=Worker::with_capability(socket.clone(),bku2::CAP_NATIVE_TRANSFORM,|bytes|
            Reply::decode(&bytes).map_err(|error|error.to_string()));
        let request=Request::StrokeBegin {context,operator:operator.to_owned(),view:camera.stroke_view(),
            invert:gesture.modifiers.ctrl,point:point(camera,gesture.path[0])};
        let pending=Some(worker.submit(ActionCall::NativeTransform(request),ui)?);
        Ok(Self {worker,pending,gesture,start_camera:camera,sent:1,ending:released.then_some(true),resolved:false,replay:None,
            positions:BTreeMap::new(),colors:BTreeMap::new(),masks:BTreeMap::new(),preview:None})
    }

    pub(super) fn status(&self)->Option<&'static str> {
        self.replay.map(|topology|if topology {"Topology preview unavailable; the stroke applies on release"}
            else {"Stroke preview unavailable; the stroke applies on release"})
    }

    fn input(&mut self,ui:&Context) {
        if self.resolved {return;}
        ui.input(|input| {
            let viewport=input.viewport().focused.unwrap_or(input.focused);
            if !viewport || input.key_pressed(Key::Escape) || input.pointer.button_pressed(PointerButton::Secondary) {
                self.ending=Some(false);
                return;
            }
            if self.ending.is_some() {return;}
            let mut pressure=self.gesture.path.last().map_or(1.0,|sample|sample.2);
            for event in &input.events {
                match *event {
                    Event::Touch {pos,force:Some(force),..}=>{
                        pressure=force;
                        self.gesture.sample(pos,input.time,pressure);
                    }
                    Event::PointerMoved(pos)=>{self.gesture.sample(pos,input.time,pressure);}
                    Event::PointerButton {button:PointerButton::Primary,pressed:false,pos,..}=>{
                        self.gesture.sample(pos,input.time,pressure);
                        self.ending=Some(true);
                        break;
                    }
                    _=>{}
                }
            }
        });
    }

    pub(super) fn step(&mut self,ui:&Context)->Result<Outcome,String> {
        self.input(ui);
        if let Some(receiver)=self.pending.take() {
            match receiver.try_recv() {
                Ok(reply)=>{
                    let (revision,reply)=reply?;
                    match reply {
                        Reply::Stroke(delta)=>{
                            if !(delta.positions.is_empty()&&delta.colors.is_empty()&&delta.masks.is_empty()) {
                                self.positions.extend(delta.positions);
                                self.colors.extend(delta.colors);
                                self.masks.extend(delta.masks);
                                self.preview=Some(Arc::new(StrokeDelta {object:delta.object,
                                    positions:self.positions.iter().map(|(&i,&p)|(i,p)).collect(),
                                    colors:self.colors.iter().map(|(&i,&c)|(i,c)).collect(),
                                    masks:self.masks.iter().map(|(&i,&m)|(i,m)).collect()}));
                            }
                        }
                        Reply::Finished=>return Ok(Outcome::Finished(revision)),
                        Reply::Cancelled=>return Ok(Outcome::Cancelled),
                        Reply::StrokeUnavailable{topology}=>self.replay=Some(topology),
                        Reply::Preview{..}=>return Err("Unexpected transform reply to brush stroke".into()),
                    }
                }
                Err(TryRecvError::Empty)=>{self.pending=Some(receiver);return Ok(Outcome::Running);}
                Err(TryRecvError::Disconnected)=>return Err("Brush stroke disconnected".into()),
            }
        }
        if self.replay.is_some() {
            return Ok(match self.ending {Some(true)=>Outcome::Replay,Some(false)=>Outcome::Cancelled,None=>Outcome::Running});
        }
        let request=if self.ending==Some(false) {Request::Cancel}
        else if self.sent<self.gesture.path.len() {
            let points=self.gesture.path[self.sent..].iter().map(|&p|point(self.start_camera,p)).collect();
            self.sent=self.gesture.path.len();
            Request::StrokeSamples(points)
        } else if self.ending==Some(true) {Request::Commit}
        else {return Ok(Outcome::Running);};
        self.resolved=matches!(request,Request::Commit|Request::Cancel);
        self.pending=Some(self.worker.submit(ActionCall::NativeTransform(request),ui)?);
        Ok(Outcome::Running)
    }
}
