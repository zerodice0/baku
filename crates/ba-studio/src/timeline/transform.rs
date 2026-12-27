use crate::keymap::{self,ModalResult};
use egui::{Event,Key,PointerButton,Pos2,Ui};

pub(crate) struct ModalDrag {
    origin:Option<Pos2>,
    release:Option<PointerButton>,
    axis:Option<usize>,
    number:String,
    snap:bool,
}

pub(crate) struct ModalSample {
    pub origin:Pos2,
    pub pointer:Pos2,
    pub axis:Option<usize>,
    pub number:Option<f32>,
    pub snap:bool,
    pub result:ModalResult,
}

impl ModalDrag {
    pub fn new(origin:Option<Pos2>,release:Option<PointerButton>)->Self {
        Self{origin,release,axis:None,number:String::new(),snap:false}
    }

    /// Start with an axis already constrained, as a gizmo handle does.
    pub fn along(mut self,axis:Option<usize>)->Self {
        self.axis=axis;
        self
    }

    pub fn sample(&mut self,ui:&Ui,fallback:Pos2)->ModalSample {
        let user=keymap::active_user_keymap(ui.ctx());
        ui.input(|i|{
            let pointer=i.pointer.latest_pos().unwrap_or(fallback);
            let origin=*self.origin.get_or_insert(pointer);
            let mut result=if i.focused{ModalResult::Pending}else{ModalResult::Cancel};
            for event in &i.events {
                if !matches!(result,ModalResult::Pending){break;}
                if let Event::PointerButton{button,pressed:false,..}=event&&self.release==Some(*button){
                    result=ModalResult::Confirm;
                    break;
                }
                match event {
                    Event::Text(text) if text.chars().all(|c|c.is_ascii_digit()||matches!(c,'.'|'+'|'-'))=>self.number.push_str(text),
                    Event::Key{key:Key::Backspace,pressed:true,..}=>{self.number.pop();}
                    _=>{}
                }
                match keymap::modal_binding(user.as_deref(),event,"Transform Modal Map") {
                    Some("CONFIRM") if self.release.is_none()||!matches!(event,Event::PointerButton{..})=>result=ModalResult::Confirm,
                    Some("CANCEL")=>result=ModalResult::Cancel,
                    Some("CONS_OFF")=>self.axis=None,
                    Some(axis @ ("AXIS_X"|"AXIS_Y"))=>{
                        let axis=usize::from(axis=="AXIS_Y");
                        self.axis=(self.axis!=Some(axis)).then_some(axis);
                    }
                    Some("SNAP_TOGGLE")=>self.snap=!self.snap,
                    _=>{}
                }
            }
            let pointer=if i.modifiers.shift{origin+(pointer-origin)*0.1}else{pointer};
            ModalSample{origin,pointer,axis:self.axis,number:self.number.parse().ok().filter(|v:&f32|v.is_finite()),
                snap:self.snap!=i.modifiers.ctrl,result}
        })
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub(crate) enum TimeMode { Translate, Scale, Slide, Extend }

impl TimeMode {
    pub fn parse(id:&str,args:&serde_json::Value)->Option<Self> {
        if id!="transform.transform"{return None;}
        Some(match args["mode"].as_str()? {
            "TRANSLATION"|"TIME_TRANSLATE"=>Self::Translate,
            "TIME_SCALE"=>Self::Scale,
            "TIME_SLIDE"=>Self::Slide,
            "TIME_EXTEND"=>Self::Extend,
            _=>return None,
        })
    }

    pub fn id(self)->&'static str {
        match self{Self::Translate=>"TIME_TRANSLATE",Self::Scale=>"TIME_SCALE",Self::Slide=>"TIME_SLIDE",Self::Extend=>"TIME_EXTEND"}
    }

    pub fn label(self)->&'static str {
        match self{Self::Translate=>"Move",Self::Scale=>"Scale Time",Self::Slide=>"Slide Time",Self::Extend=>"Extend Time"}
    }
}
