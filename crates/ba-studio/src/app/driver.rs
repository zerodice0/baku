use super::{Action,Studio};
use crate::native_input::{Mark,NativeInput};
use egui::{Context,Event,Key,Modifiers,MouseWheelUnit,PointerButton,RawInput,ViewportCommand,ViewportId,pos2,vec2};
use serde::Deserialize;
use std::{collections::VecDeque,path::{Path,PathBuf},sync::{Arc,Mutex,mpsc},time::{Duration,Instant}};

pub(crate) type Completion=Arc<Mutex<Option<Result<(),String>>>>;

#[derive(Clone,Copy,Default,Deserialize)]
#[serde(rename_all="snake_case")]
enum Button {#[default] Left,Right,Middle}
impl From<Button> for PointerButton {
    fn from(button:Button)->Self{match button{Button::Left=>Self::Primary,Button::Right=>Self::Secondary,Button::Middle=>Self::Middle}}
}

#[derive(Clone,Copy,Default,Deserialize)]
#[serde(default,deny_unknown_fields)]
struct Mods {ctrl:bool,alt:bool,shift:bool,command:bool}
impl From<Mods> for Modifiers {
    fn from(m:Mods)->Self{Self{ctrl:m.ctrl,alt:m.alt,shift:m.shift,mac_cmd:cfg!(target_os="macos")&&m.command,
        command:if cfg!(target_os="macos"){m.command}else{m.ctrl||m.command}}}
}
fn quiet_ms()->u64{250}
#[derive(Default,Deserialize)]
#[serde(rename_all="snake_case")]
enum WheelUnit { #[default] Point, Line }

#[derive(Deserialize)]
#[serde(tag="op",rename_all="snake_case",deny_unknown_fields)]
enum Step {
    Open {path:PathBuf,#[serde(default)] discard_dirty:bool},
    Move {at:[f32;2]},
    Click {at:[f32;2],#[serde(default)] button:Button,#[serde(default)] mods:Mods},
    PointerDown {at:[f32;2],#[serde(default)] button:Button,#[serde(default)] mods:Mods},
    PointerUp {at:[f32;2],#[serde(default)] button:Button,#[serde(default)] mods:Mods},
    Key {key:String,#[serde(default)] mods:Mods},
    KeyDown {key:String,#[serde(default)] mods:Mods},
    KeyUp {key:String,#[serde(default)] mods:Mods},
    Wheel {delta:[f32;2],#[serde(default)] mods:Mods,#[serde(default)] unit:WheelUnit},
    Text {text:String},
    WaitIdle {#[serde(default="quiet_ms")] quiet_ms:u64},
    Screenshot {path:PathBuf},
    /// Create a marker after the editor settles; resume when the caller removes it.
    Checkpoint {path:PathBuf},
}

struct Input {event:Option<Event>,mark:Option<Mark>,mods:Modifiers}
impl From<Event> for Input {
    fn from(event:Event)->Self {
        let mods=match &event{Event::PointerButton{modifiers,..}|Event::MouseWheel{modifiers,..}|Event::Key{modifiers,..}=>*modifiers,
            _=>Modifiers::default()};
        Self{event:Some(event),mark:None,mods}
    }
}

pub(crate) struct Driver {
    steps:VecDeque<Step>,
    input:VecDeque<Input>,
    base:PathBuf,
    next:usize,
    deadline:Instant,
    idle:Option<((u64,u64),Instant)>,
    opened:Option<PathBuf>,
    open_serial:Option<u64>,
    open_error:Option<String>,
    screenshot:Option<mpsc::Receiver<Result<(),String>>>,
    checkpoint:Option<PathBuf>,
    completion:Completion,
}

impl Driver {
    pub(crate) fn read(path:&Path,completion:Completion)->std::io::Result<Self> {
        let path=path.canonicalize()?;
        let steps=serde_json::from_reader(std::io::BufReader::new(std::fs::File::open(&path)?))?;
        Ok(Self{steps,input:VecDeque::new(),base:path.parent().unwrap_or(Path::new(".")).to_owned(),next:0,
            deadline:Instant::now()+Duration::from_secs(120),idle:None,opened:None,open_serial:None,open_error:None,
            screenshot:None,checkpoint:None,completion})
    }

    pub(super) fn report(&mut self,serial:u64,result:&Result<serde_json::Value,String>){
        if self.open_serial!=Some(serial){return;}
        self.open_error=match result {
            Err(error)=>Some(error.clone()),
            Ok(value) if value["status"].as_array().is_some_and(|status|status.iter().any(|s|s=="FINISHED"))=>None,
            Ok(value)=>Some(format!("Open returned {}",value["status"])),
        };
    }

    pub(crate) fn raw(&mut self,ctx:&Context,raw:&mut RawInput,input:&NativeInput){
        if raw.viewport_id!=ViewportId::ROOT{return;}
        if let Some(Input{event,mark,mods})=self.input.pop_front(){
            raw.focused=true;
            if let Some(view)=raw.viewports.get_mut(&raw.viewport_id){view.focused=Some(true);}
            raw.events.push(Event::ModifiersChanged(mods));
            if let Some(event)=event{raw.events.push(event);}
            if let Some(mark)=mark{input.inject(mark);}
            ctx.request_repaint_of(ViewportId::ROOT);
        }
    }

    fn push_key(&mut self,key:&str,mods:Mods,pressed:bool)->Result<(),String>{
        let mods=Modifiers::from(mods);
        let event=|key|Event::Key{key,physical_key:Some(key),pressed,repeat:false,modifiers:mods};
        if let Some((key,keypad))=crate::native_input::named_keypad(key){
            self.input.push_back(Input{event:key.map(event),mark:Some(Mark{key,pressed,repeat:false,keypad}),mods});
        }else{
            let key=Key::from_name(key).ok_or_else(||format!("Unknown key {key:?}"))?;
            self.input.push_back(event(key).into());
        }
        Ok(())
    }

    fn pointer(&mut self,at:[f32;2],button:Button,mods:Mods,pressed:bool){
        let pos=pos2(at[0],at[1]);
        self.input.push_back(Event::PointerMoved(pos).into());
        self.input.push_back(Event::PointerButton{pos,button:button.into(),pressed,modifiers:mods.into()}.into());
    }

    fn settled(&mut self,studio:&Studio,ctx:&Context,quiet:u64)->bool {
        let now=Instant::now();
        if !studio.driver_ready(ctx){self.idle=None;return false;}
        let stamp=(studio.client.revision(),studio.client.reply_serial());
        let (_,since)=*self.idle.get_or_insert((stamp,now));
        if self.idle.is_some_and(|(old,_)|old!=stamp){self.idle=Some((stamp,now));return false;}
        now.duration_since(since)>=Duration::from_millis(quiet)
    }

    fn advance(&mut self,studio:&mut Studio,ctx:&Context)->Result<bool,String>{
        if studio.client.is_disconnected(){return Err(studio.client.connection_error().unwrap_or("Session disconnected").to_owned());}
        if studio.screen_serial!=0 && studio.screen.areas.is_empty() && studio.status_error {
            return Err(studio.status.clone());
        }
        if Instant::now()>=self.deadline{
            let reason=if let Some(path)=&self.checkpoint {format!("the caller to remove {}",path.display())}
                else if self.screenshot.is_some() {"the window screenshot".to_owned()}
                else if let Some(path)=&self.opened {format!("Studio to open {}",path.display())}
                else if studio.screen_serial==0 {"the first screen layout".to_owned()}
                else if !studio.pending_ops.is_empty() {"the active operator".to_owned()}
                else if studio.client.queries_pending() {"editor queries".to_owned()}
                else if !studio.redraw_timers.is_empty() {"the redraw timer".to_owned()}
                else if !studio.driver_ready(ctx) {"the current scene in the viewport".to_owned()}
                else {"the edited screen to become idle".to_owned()};
            return Err(format!("Timed out waiting for {reason}"));
        }
        if !self.input.is_empty(){ctx.request_repaint();return Ok(false);}
        if let Some(path)=&self.checkpoint {
            match path.try_exists() {
                Ok(false)=>self.checkpoint=None,
                Ok(true)=>{ctx.request_repaint_after(Duration::from_millis(20));return Ok(false);}
                Err(error)=>return Err(format!("{}: {error}",path.display())),
            }
        }
        if let Some(image)=&self.screenshot {
            match image.try_recv(){
                Ok(result)=>{result?;self.screenshot=None;}
                Err(mpsc::TryRecvError::Empty)=>{ctx.request_repaint_after(Duration::from_millis(20));return Ok(false);}
                Err(mpsc::TryRecvError::Disconnected)=>return Err("The window did not return a screenshot".into()),
            }
        }
        if let Some(path)=&self.opened {
            if let Some(error)=self.open_error.take(){return Err(format!("{}: {error}",path.display()));}
            if self.open_serial.is_some_and(|serial|studio.pending_ops.contains_key(&serial))
                || Path::new(&studio.screen.filepath)!=path {
                ctx.request_repaint_after(Duration::from_millis(20));return Ok(false);
            }
            self.opened=None;
            self.open_serial=None;
        }
        let Some(step)=self.steps.front()else{return Ok(true);};
        let quiet=match step{Step::WaitIdle{quiet_ms}=>*quiet_ms,Step::Screenshot{..}|Step::Checkpoint{..}=>250,_=>0};
        let ready=if matches!(step,Step::Open{..}) {
            studio.screen_serial!=0 && studio.pending_ops.is_empty()
        } else {
            self.settled(studio,ctx,quiet)
        };
        if !ready {ctx.request_repaint_after(Duration::from_millis(20));return Ok(false);}
        let step=self.steps.pop_front().unwrap();
        self.idle=None;
        self.deadline=Instant::now()+Duration::from_secs(120);
        match step {
            Step::Open{path,discard_dirty}=>{
                if studio.screen.dirty&&!discard_dirty {
                    return Err("Cannot open a new file over unsaved edits; use a clean Studio session".into());
                }
                let path=self.base.join(path);
                let path=path.canonicalize().map_err(|e|format!("Cannot open {}: {e}",path.display()))?;
                let text=path.to_str().ok_or("The file path cannot be represented as text")?;
                studio.splash=false;
                self.open_serial=studio.dispatch(Action::new("wm.open_mainfile",serde_json::json!({"filepath":text}),studio.active_area,"EXEC_DEFAULT"),None,false);
                self.opened=Some(path);
            }
            Step::Move{at}=>self.input.push_back(Event::PointerMoved(pos2(at[0],at[1])).into()),
            Step::Click{at,button,mods}=>{self.pointer(at,button,mods,true);self.pointer(at,button,mods,false);}
            Step::PointerDown{at,button,mods}=>self.pointer(at,button,mods,true),
            Step::PointerUp{at,button,mods}=>self.pointer(at,button,mods,false),
            Step::Key{key,mods}=>{self.push_key(&key,mods,true)?;self.push_key(&key,mods,false)?;}
            Step::KeyDown{key,mods}=>self.push_key(&key,mods,true)?,
            Step::KeyUp{key,mods}=>self.push_key(&key,mods,false)?,
            Step::Wheel{delta,mods,unit}=>{
                let (unit,source)=match unit {
                    WheelUnit::Point=>(MouseWheelUnit::Point,egui::MouseWheelSource::Trackpad),
                    WheelUnit::Line=>(MouseWheelUnit::Line,egui::MouseWheelSource::Wheel),
                };
                self.input.push_back(Event::MouseWheel{unit,delta:vec2(delta[0],delta[1]),
                    modifiers:mods.into(),phase:egui::TouchPhase::Move,source}.into());
            }
            Step::Text{text}=>self.input.push_back(Event::Text(text).into()),
            Step::WaitIdle{..}=>{},
            Step::Checkpoint{path}=>{
                let path=self.base.join(path);
                std::fs::OpenOptions::new().write(true).create_new(true).open(&path)
                    .map_err(|error|format!("{}: {error}",path.display()))?;
                self.checkpoint=Some(path);
            }
            Step::Screenshot{path}=>{
                let path=self.base.join(path);
                let (send,receive)=mpsc::channel();
                let wake=ctx.clone();
                ctx.request_screenshot(move|image|{
                    std::thread::spawn(move||{
                        let [width,height]=image.size();
                        let mut rgba=Vec::with_capacity(image.pixels().len()*4);
                        for pixel in image.pixels(){rgba.extend_from_slice(&pixel.to_srgba_unmultiplied());}
                        let result=image::save_buffer_with_format(&path,&rgba,width as u32,height as u32,
                            image::ColorType::Rgba8,image::ImageFormat::Png).map_err(|e|format!("{}: {e}",path.display()));
                        let _=send.send(result);
                        wake.request_repaint_of(ViewportId::ROOT);
                    });
                });
                self.screenshot=Some(receive);
            }
        }
        self.next+=1;
        ctx.request_repaint();
        Ok(false)
    }

    pub(super) fn frame(mut self,studio:&mut Studio,ctx:&Context)->Option<Self>{
        let result=match self.advance(studio,ctx){
            Ok(false)=>return Some(self),
            Ok(true)=>Ok(()),
            Err(error)=>{
                let step=self.next+usize::from(self.opened.is_none()&&self.screenshot.is_none()&&self.checkpoint.is_none());
                Err(format!("Studio script step {}: {error}",step.max(1)))
            },
        };
        *self.completion.lock().unwrap_or_else(|error|error.into_inner())=Some(result);
        studio.closing_root=true;
        ctx.send_viewport_cmd_to(ViewportId::ROOT,ViewportCommand::Close);
        None
    }
}
