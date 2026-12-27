use std::collections::HashMap;
use std::sync::mpsc;
use crate::client::Socket;
use super::stream::Worker;
use ba_ui_rpc::{bku2::{ActionCall,sequencer::{Overview,WAVEFORM_BINS}},qoi};

use egui::{ColorImage, Context, TextureHandle, TextureOptions};
use ba_track::{Distortion,Intrinsics};
use glam::DVec2;
use serde::Deserialize;
use serde_json::Value;

#[derive(Clone,Copy,Debug)]
pub(crate) struct Lens(Intrinsics);

impl Lens {
    pub(crate) fn parse(v:&Value)->Option<Self> {
        let [focal,aspect]=<[f64;2]>::deserialize(&v[0]).ok()?;
        let principal=<[f64;2]>::deserialize(&v[1]).ok()?;
        let image_size=<[usize;2]>::deserialize(&v[2]).ok()?;
        let distortion=match v[3][0].as_u64()? {
            0=>Distortion::Polynomial,1=>Distortion::Division,2=>Distortion::Nuke,3=>Distortion::Brown,
            _=>return None,
        };
        let radial=<[f64;4]>::deserialize(&v[4]).ok()?;
        let tangential=<[f64;2]>::deserialize(&v[5]).ok()?;
        if focal<=0.||aspect<=0.||image_size.contains(&0)||(radial==[0.;4]&&tangential==[0.;2]){return None;}
        Some(Self(Intrinsics{focal,aspect,principal,image_size,distortion,radial,tangential}))
    }

    pub(crate) fn map(self,point:[f32;2],undistort:bool)->[f32;2] {
        self.0.map_normalized(DVec2::from_array(point.map(f64::from)),undistort).as_vec2().to_array()
    }
}


pub(crate) type MediaStamp=(u64,u64,u64);
type Key=(MediaStamp,Overview);
type Pending=mpsc::Receiver<Result<(u64,Data),String>>;

enum Data {
    Thumbnail(ColorImage),
    Waveform(Vec<[f32;2]>,bool),
}

enum Cached {
    Texture(TextureHandle),
    /// Peaks and whether the daemon has read all of them.
    Waveform(Vec<[f32;2]>,bool),
    Missing(String),
}

#[derive(Default)]
pub(crate) struct Media {
    cache: HashMap<Key,(Cached,u64)>,
    worker:Option<Worker<Data>>,
    pending:Option<(Key,Pending)>,
    epoch:u64,
}

impl Media {
    pub fn begin(&mut self,ctx:&Context,socket:Option<&Socket>){
        self.epoch+=1;
        let Some(socket)=socket else{
            self.worker=None;
            self.pending=None;
            return;
        };
        if self.worker.is_none(){self.worker=Some(Worker::new(socket.clone(),decode));}
        if let Some((key,rx))=self.pending.take(){
            match rx.try_recv() {
                Ok(Ok((_,data)))=>{
                    let value=match data{
                        Data::Thumbnail(image)=>Cached::Texture(ctx.load_texture("sequencer thumbnail",image,TextureOptions::LINEAR)),
                        Data::Waveform(peaks,complete)=>Cached::Waveform(peaks,complete),
                    };
                    self.cache.insert(key,(value,self.epoch));
                }
                Ok(Err(error))=>{self.cache.insert(key,(Cached::Missing(error),self.epoch));}
                Err(mpsc::TryRecvError::Empty)=>{self.pending=Some((key,rx));}
                Err(mpsc::TryRecvError::Disconnected)=>self.worker=None,
            }
        }
    }

    pub fn end(&mut self){
        self.cache.retain(|_,(_,used)|*used>=self.epoch.saturating_sub(8));
    }

    pub fn error(&self)->Option<&str> {
        self.cache.values().find_map(|(value,epoch)|match value{
            Cached::Missing(error) if *epoch==self.epoch=>Some(error.as_str()),
            _=>None,
        })
    }

    fn get(&mut self,ctx:&Context,stamp:MediaStamp,request:Overview)->Option<&Cached> {
        let key=(stamp,request);
        let partial=matches!(self.cache.get(&key),Some((Cached::Waveform(_,false),_)));
        if (partial||!self.cache.contains_key(&key)) && self.pending.is_none() && let Some(worker)=self.worker.as_ref()
            && let Ok(receiver)=worker.submit(ActionCall::SequencerOverview(request),ctx)
        {
            self.pending=Some((key,receiver));
        }
        let (result,used)=self.cache.get_mut(&key)?;
        *used=self.epoch;
        Some(result)
    }

    pub fn image(&mut self,ctx:&Context,stamp:MediaStamp,request:Overview)->Option<&TextureHandle> {
        match self.get(ctx,stamp,request)?{Cached::Texture(image)=>Some(image),_=>None}
    }

    pub fn peaks(&mut self,ctx:&Context,stamp:MediaStamp,request:Overview)->Option<&[[f32;2]]> {
        match self.get(ctx,stamp,request)?{Cached::Waveform(peaks,_)=>Some(peaks),_=>None}
    }
}

fn decode(bytes:Vec<u8>)->Result<Data,String> {
    let Some((kind,data))=bytes.split_last() else{return Err("Empty sequencer overview reply".into());};
    match kind {
        0=>{
            let image=qoi::decode_rgba8(data).map_err(|error|error.to_string())?;
            Ok(Data::Thumbnail(ColorImage::from_rgba_unmultiplied([image.width as usize,image.height as usize],&image.pixels)))
        }
        1|2 if data.len()==WAVEFORM_BINS as usize*8=>{
            Ok(Data::Waveform(data.chunks_exact(8).map(|v|{
                [f32::from_le_bytes(v[..4].try_into().unwrap()),f32::from_le_bytes(v[4..].try_into().unwrap())]
            }).collect(),*kind==1))
        }
        _=>Err("Invalid sequencer overview reply".into()),
    }
}
