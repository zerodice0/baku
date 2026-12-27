use super::camera::Camera;
use crate::{client::Client,timeline::stream::Worker};
use ba_ui_rpc::bku2::{self,ActionCall,transform::{Context,Kind,MeshPositions,Ray,Request,Result as Reply}};
use egui::{Event,Key,Pos2};
use glam::Mat4;
use std::sync::{Arc,mpsc::{Receiver,TryRecvError}};

type Pending=Receiver<Result<(u64,Reply),String>>;

pub(super) enum Outcome {Running,Finished(u64),Cancelled}

pub(super) fn kind(id:&str)->Option<Kind> {
    Some(match id {
        "transform.translate"=>Kind::Translate,"transform.rotate"=>Kind::Rotate,
        "transform.resize"=>Kind::Resize,"transform.trackball"=>Kind::Trackball,
        "transform.edge_slide"=>Kind::EdgeSlide,"transform.vert_slide"=>Kind::VertexSlide,
        _=>return None,
    })
}

pub(super) struct Modal {
    worker:Worker<Reply>,
    context:Context,
    kind:Kind,
    origin:Pos2,
    pointer:Pos2,
    constraint:Option<(usize,bool)>,
    local:bool,
    numeric:String,
    pending:Option<Pending>,
    begin:bool,
    release:bool,
    precision:bool,
    correct_uv:bool,
    last:Option<Request>,
    ending:Option<bool>,
    commit_sent:Option<std::time::Instant>,
    pub matrix:Mat4,
    pub mesh_positions:Option<Arc<MeshPositions>>,
    pub header:String,
}

impl Modal {
    pub(super) fn new(client:&Client,kind:Kind,origin:Pos2,axis:Option<usize>,release:bool,correct_uv:bool)->Result<Self,String> {
        let context=client.transform_context().ok_or("The transform area is not available")?;
        let socket=client.socket().ok_or("The session disconnected before the transform")?;
        Ok(Self{worker:Worker::with_capability(socket.clone(),bku2::CAP_NATIVE_TRANSFORM,|bytes|
            Reply::decode(&bytes).map_err(|error|error.to_string())),context,kind,origin,pointer:origin,
            constraint:axis.map(|axis|(axis,false)),local:false,numeric:String::new(),pending:None,
            begin:true,release,precision:false,correct_uv,last:None,ending:None,commit_sent:None,
            matrix:Mat4::IDENTITY,mesh_positions:None,header:String::new()})
    }

    fn constraint(&self)->[bool;3] {
        self.constraint.map_or([false;3],|(axis,plane)|{
            let mut result=[plane;3];result[axis]=!plane;result
        })
    }

    fn ray(camera:Camera,pos:Pos2)->Ray {
        let origin=camera.unproject(pos,0.0);
        let direction=(camera.unproject(pos,0.5)-origin).normalize_or_zero();
        Ray{origin:origin.as_dvec3().to_array(),direction:direction.as_dvec3().to_array()}
    }

    fn input(&mut self,events:&[Event]) {
        if self.ending.is_some(){return;}
        for event in events {
            match event {
                Event::PointerMoved(pos)=>self.pointer=*pos,
                Event::PointerButton{button:egui::PointerButton::Primary,pressed,pos,..} if *pressed!=self.release=>{
                    self.pointer=*pos;self.ending=Some(true);break;
                }
                Event::PointerButton{button:egui::PointerButton::Secondary,pressed:true,..}|Event::WindowFocused(false)=>{
                    self.ending=Some(false);break;
                }
                Event::Key{pressed:true,repeat:false,key,modifiers,..}=> match key {
                    Key::Escape=>{self.ending=Some(false);break;}
                    Key::Enter=>{self.ending=Some(true);break;}
                    Key::X|Key::Y|Key::Z if !matches!(self.kind,Kind::EdgeSlide|Kind::VertexSlide)=>{
                        let axis=if *key==Key::X{0}else if *key==Key::Y{1}else{2};
                        let next=(axis,modifiers.shift);
                        if self.constraint==Some(next) {
                            if self.local{self.constraint=None;self.local=false;}else{self.local=true;}
                        } else {self.constraint=Some(next);self.local=false;}
                        self.begin=true;
                    }
                    Key::R if self.kind==Kind::Rotate&&!self.begin=>{self.kind=Kind::Trackball;self.begin=true;}
                    Key::Backspace=>{self.numeric.pop();}
                    _=>{}
                },
                Event::Text(text) if text.chars().all(|ch|ch.is_ascii_digit()||matches!(ch,'-'|'+'|'.'))=>{
                    self.numeric.push_str(text);
                }
                _=>{}
            }
        }
    }

    fn sample(&self,camera:Camera)->Request {
        let Some(value)=self.numeric.parse::<f64>().ok().filter(|n|n.is_finite()) else{
            return Request::Ray(Self::ray(camera,self.pointer),self.precision);
        };
        let constraint=self.constraint();
        let values=match self.kind {
            Kind::Translate=>std::array::from_fn(|i|if constraint[i]||!constraint.contains(&true)&&i==0{value}else{0.0}),
            Kind::Resize=>constraint.map(|axis|if axis||!constraint.contains(&true){value}else{1.0}),
            Kind::Rotate|Kind::Trackball=>[value.to_radians(),0.0,0.0],
            Kind::EdgeSlide|Kind::VertexSlide|Kind::TimeTranslate|Kind::TimeScale|Kind::TimeExtend|Kind::TimeSlide=>[value,0.0,0.0],
        };
        Request::Values(values)
    }

    pub(super) fn confirming(&self)->bool {self.ending==Some(true)}

    pub(super) fn step(&mut self,ui:&egui::Ui,camera:Camera)->Result<Outcome,String> {
        ui.input(|input|{self.precision=input.modifiers.shift;self.input(&input.events)});
        if let Some(receive)=self.pending.take() {
            match receive.try_recv() {
                Ok(reply)=>{
                    let (revision,reply)=reply?;
                    match reply {
                        Reply::Preview{matrix,header,mesh_positions}=>{
                            self.matrix=Mat4::from_cols_array(&matrix.map(|v|v as f32));
                            self.mesh_positions=(!mesh_positions.is_empty()).then(||Arc::new(mesh_positions));
                            self.header=header;
                        }
                        Reply::Finished=>{
                            if let Some(sent)=self.commit_sent.take() {
                                eprintln!("BA_STUDIO_COMMIT ack_rev={revision} us={}",sent.elapsed().as_micros());
                            }
                            return Ok(Outcome::Finished(revision));
                        }
                        Reply::Cancelled=>return Ok(Outcome::Cancelled),
                        Reply::Stroke(_)|Reply::StrokeUnavailable{..}=>return Err("Unexpected brush reply to transform".into()),
                    }
                }
                Err(TryRecvError::Empty)=>{self.pending=Some(receive);return Ok(Outcome::Running);}
                Err(TryRecvError::Disconnected)=>return Err("Native transform disconnected".into()),
            }
        }
        let request=if self.ending==Some(false) {Request::Cancel}
        else if self.begin {
            self.begin=false;
            self.last=None;
            Request::Begin{context:self.context,kind:self.kind,ray:Self::ray(camera,self.origin),
                constraint:self.constraint(),orientation:self.local.then(||"LOCAL".to_owned()),correct_uv:self.correct_uv}
        } else {
            let sample=self.sample(camera);
            if self.last.as_ref()!=Some(&sample) {self.last=Some(sample.clone());sample}
            else if self.ending==Some(true){Request::Commit}
            else {return Ok(Outcome::Running);}
        };
        if matches!(request,Request::Commit) && super::perf_enabled() {
            self.commit_sent=Some(std::time::Instant::now());
            eprintln!("BA_STUDIO_COMMIT submit");
        }
        self.pending=Some(self.worker.submit(ActionCall::NativeTransform(request),ui.ctx())?);
        Ok(Outcome::Running)
    }
}
