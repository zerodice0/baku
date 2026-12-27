use crate::client::Client;
use egui::{Context,Key};
use serde_json::{Value,json};
use std::time::{Duration,Instant};

pub(super) const TYPES:[(&str,&str);7]=[
    ("DRAW","Draw Region"),("DRAW_SWAP","Draw Region & Swap"),
    ("DRAW_WIN","Draw Window"),("DRAW_WIN_SWAP","Draw Window & Swap"),
    ("ANIM_STEP","Animation Step"),("ANIM_PLAY","Animation Play"),("UNDO","Undo/Redo"),
];

pub(super) struct Timer {
    pub area:u64,
    pub header:bool,
    mode:usize,
    iterations:u64,
    limit:f64,
    count:u64,
    measurements:u64,
    elapsed:Duration,
    started:Instant,
    last_draw:Option<(u64,Instant)>,
    origin:i32,
    range:[i32;2],
    frame:i32,
    remaining:u64,
    pub pending:Option<u64>,
    pub failure:Option<String>,
    cancelled:bool,
    original_scene:u64,
}

impl Timer {
    pub fn new(data:&Value,area:u64,scene:&super::Snapshot)->Option<Self>{
        let mode=TYPES.iter().position(|&(kind,_)|kind==data["type"].as_str().unwrap_or("DRAW"))?;
        Some(Self{area,header:data["region"]==1,mode,iterations:data["iterations"].as_u64().unwrap_or(10).max(1),
            limit:data["time_limit"].as_f64().unwrap_or(0.).max(0.),count:0,measurements:0,elapsed:Duration::ZERO,
            started:Instant::now(),last_draw:None,origin:scene.frame,range:scene.frame_range,frame:scene.frame,
            remaining:0,pending:None,failure:None,cancelled:false,original_scene:scene.scene})
    }

    pub fn area_draw(&self)->bool{self.mode==0}

    pub fn advance(&mut self,ctx:&Context,client:&mut Client,scene:&super::Snapshot,cpu:Duration,
        area_cpu:Duration,viewport_ready:bool)->Option<Result<String,String>> {
        if let Some(error)=self.failure.take(){return Some(Err(error));}
        if scene.scene!=self.original_scene||!scene.areas.iter().any(|area|area.id==self.area){
            return Some(Err("Redraw Timer: the original scene or area was closed".into()));
        }
        self.cancelled|=ctx.input(|input|input.key_pressed(Key::Escape));
        if self.pending.is_some(){return None;}
        if self.cancelled {
            if matches!(self.mode,4|5)&&self.frame!=self.origin {
                self.set_frame(client,self.origin);
                return None;
            }
            return Some(Err("Redraw Timer cancelled".into()));
        }
        if self.mode==5&&(scene.frame!=self.frame||!viewport_ready){return None;}
        let now=Instant::now();
        let pass=ctx.cumulative_frame_nr();
        if let Some((previous,start))=self.last_draw {
            if previous==pass{ctx.request_repaint();return None;}
            self.last_draw=Some((pass,now));
            self.elapsed+=match self.mode{0=>area_cpu,2=>cpu,_=>now.duration_since(start)};
            self.measurements+=1;
            match self.mode {
                5=>{
                    if self.remaining>0{self.remaining-=1;}
                    if self.remaining==0{self.count+=1;}
                }
                _=>self.count+=1,
            }
        } else {
            self.started=now;
            self.last_draw=Some((pass,now));
        }
        let finished=if self.limit>0.{self.count>0&&now.duration_since(self.started).as_secs_f64()>=self.limit}
            else{self.count>=self.iterations};
        if finished {
            let ms=self.elapsed.as_secs_f64()*1000.;
            let units=if self.mode==5{" across drawn frames"}else if matches!(self.mode,1|3){" between Studio frames"}else{""};
            return Some(Ok(format!("{} × {}: {:.4} ms, average: {:.8} ms{units}",
                self.count,TYPES[self.mode].1,ms,ms/(self.measurements.max(1) as f64))));
        }
        match self.mode {
            4=>{
                let frame=if self.frame==self.origin{self.origin.saturating_add(1)}else{self.origin};
                self.set_frame(client,frame);
            }
            5=>{
                let [first,last]=self.range;
                let count=i64::from(last)-i64::from(first)+1;
                if count<=0{return Some(Err("Redraw Timer: empty animation range".into()));}
                if self.remaining==0{self.remaining=count as u64;}
                self.set_frame(client,if self.frame>=last||self.frame<first{first}else{self.frame+1});
            }
            6=>{
                self.pending=Some(client.submit("Redraw Timer undo/redo",
                    "if(![...bpy.ops.ed.undo()].includes('FINISHED'))throw Error('No edit to undo');\nif(![...bpy.ops.ed.redo()].includes('FINISHED'))throw Error('The edit could not be restored');return true;",
                    Value::Null,None));
            }
            _=>ctx.request_repaint(),
        }
        None
    }

    fn set_frame(&mut self,client:&mut Client,frame:i32) {
        self.frame=frame;
        self.pending=Some(client.submit("Redraw Timer animation frame",
            "if(C.scene.session_uid!==params.scene)throw Error('Redraw Timer scene changed');C.scene.frame_current=params.frame;return true;",
            json!({"frame":frame,"scene":self.original_scene}),None));
    }
}
