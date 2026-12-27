use std::{cell::RefCell,rc::Rc,sync::mpsc};
use winit::{application::ApplicationHandler,event::{DeviceEvent,DeviceId,StartCause,WindowEvent},
    event_loop::ActiveEventLoop,keyboard::{Key as WKey,KeyCode,NamedKey,PhysicalKey},window::WindowId};

#[derive(Default)]
struct State {
    window:Option<WindowId>,
    marks:Vec<Mark>,
    ndof:Option<mpsc::Receiver<Ndof>>,
}

/// 3D mouse input from spacenavd, in Blender's axis convention.
pub(crate) enum Ndof {
    Motion{translation:[f32;3],time_delta:f32},
    Fit,
}

#[cfg(unix)]
fn read_spacenav(tx:mpsc::Sender<Ndof>,ctx:egui::Context) {
    use std::io::Read;
    let path=std::env::var_os("SPNAV_SOCKET").unwrap_or_else(||"/var/run/spnav.sock".into());
    let Ok(mut socket)=std::os::unix::net::UnixStream::connect(path) else{return;};
    let mut packet=[0_u8;32];
    while socket.read_exact(&mut packet).is_ok() {
        let word=|i:usize|i32::from_ne_bytes(packet[4*i..4*i+4].try_into().unwrap());
        let event=match word(0) {
            0=>Ndof::Motion{translation:[word(1),word(2),-word(3)].map(|v|v as f32/350.),
                time_delta:(word(7).max(0) as f32/1000.).min(0.25)},
            // Button 1 is "Fit" on the 3Dconnexion devices Blender maps.
            1 if word(1)==1=>Ndof::Fit,
            _=>continue,
        };
        if tx.send(event).is_err(){return;}
        ctx.request_repaint();
    }
}

#[derive(Clone,Default)]
pub(crate) struct NativeInput(Rc<RefCell<State>>);

pub(crate) struct Mark {
    pub key:Option<egui::Key>,
    pub pressed:bool,
    pub repeat:bool,
    pub keypad:Option<&'static str>,
}

impl NativeInput {
    pub(crate) fn inject(&self,mark:Mark) {self.0.borrow_mut().marks.push(mark);}

    pub(crate) fn start_ndof(&self,ctx:egui::Context) {
        #[cfg(unix)]
        {
            let (tx,rx)=mpsc::channel();
            std::thread::spawn(move||read_spacenav(tx,ctx));
            self.0.borrow_mut().ndof=Some(rx);
        }
        #[cfg(not(unix))]
        let _=ctx;
    }

    pub(crate) fn ndof(&self,focused:bool)->Vec<Ndof> {
        let state=self.0.borrow();
        let events:Vec<_>=state.ndof.iter().flat_map(|rx|rx.try_iter()).collect();
        if focused{events}else{Vec::new()}
    }

    pub(crate) fn take(&self,focused:bool)->Vec<Mark> {
        if focused {std::mem::take(&mut self.0.borrow_mut().marks)}else{Vec::new()}
    }

    fn record(&self,window:WindowId,event:&WindowEvent) {
        let mut state=self.0.borrow_mut();
        match event {
            WindowEvent::Focused(true)=>{state.window=Some(window);state.marks.clear();}
            WindowEvent::Focused(false) if state.window==Some(window)=>{state.window=None;state.marks.clear();}
            WindowEvent::KeyboardInput{event,is_synthetic:false,..} if state.window==Some(window)=>{
                let PhysicalKey::Code(code)=event.physical_key else{return;};
                let Some((physical,keypad))=collapse(code) else{return;};
                let key=physical.or_else(||match &event.logical_key {
                    WKey::Character(s)=>egui::Key::from_name(s.as_str()),
                    WKey::Named(NamedKey::Delete)=>Some(egui::Key::Delete),
                    WKey::Named(NamedKey::Clear)=>None,
                    _=>None,
                });
                state.marks.push(Mark{key,keypad,pressed:event.state.is_pressed(),repeat:event.repeat});
            }
            _=>{}
        }
    }
}

pub(crate) fn named_keypad(name:&str)->Option<(Option<egui::Key>,Option<&'static str>)> {
    use KeyCode::*;
    collapse(match name {
        "Numpad0"=>Numpad0,"Numpad1"=>Numpad1,"Numpad2"=>Numpad2,"Numpad3"=>Numpad3,
        "Numpad4"=>Numpad4,"Numpad5"=>Numpad5,"Numpad6"=>Numpad6,"Numpad7"=>Numpad7,
        "Numpad8"=>Numpad8,"Numpad9"=>Numpad9,"NumpadEnter"=>NumpadEnter,"NumpadAdd"=>NumpadAdd,
        "NumpadSubtract"=>NumpadSubtract,"NumpadDivide"=>NumpadDivide,"NumpadMultiply"=>NumpadMultiply,
        "NumpadDecimal"=>NumpadDecimal,"NumpadComma"=>NumpadComma,
        "AltLeft"=>AltLeft,"AltRight"=>AltRight,_=>return None,
    })
}

fn collapse(code:KeyCode)->Option<(Option<egui::Key>,Option<&'static str>)> {
    use KeyCode::*;
    use egui::Key;
    let (key,keypad)=match code {
        Numpad0=>(Some(Key::Num0),"NUMPAD_0"),Numpad1=>(Some(Key::Num1),"NUMPAD_1"),
        Numpad2=>(Some(Key::Num2),"NUMPAD_2"),Numpad3=>(Some(Key::Num3),"NUMPAD_3"),
        Numpad4=>(Some(Key::Num4),"NUMPAD_4"),Numpad5=>(Some(Key::Num5),"NUMPAD_5"),
        Numpad6=>(Some(Key::Num6),"NUMPAD_6"),Numpad7=>(Some(Key::Num7),"NUMPAD_7"),
        Numpad8=>(Some(Key::Num8),"NUMPAD_8"),Numpad9=>(Some(Key::Num9),"NUMPAD_9"),
        NumpadEnter=>(Some(Key::Enter),"NUMPAD_ENTER"),NumpadAdd=>(Some(Key::Plus),"NUMPAD_PLUS"),
        NumpadSubtract=>(Some(Key::Minus),"NUMPAD_MINUS"),NumpadDivide=>(Some(Key::Slash),"NUMPAD_SLASH"),
        NumpadMultiply=>(None,"NUMPAD_ASTERIX"),NumpadDecimal|NumpadComma=>(None,"NUMPAD_PERIOD"),
        MediaPlayPause=>(None,"MEDIA_PLAY"),MediaStop=>(None,"MEDIA_STOP"),
        MediaTrackPrevious=>(None,"MEDIA_FIRST"),MediaTrackNext=>(None,"MEDIA_LAST"),
        ContextMenu=>(None,"APP"),
        AltLeft=>(None,"LEFT_ALT"),AltRight=>(None,"RIGHT_ALT"),
        Digit0=>return Some((Some(Key::Num0),None)),Digit1=>return Some((Some(Key::Num1),None)),
        Digit2=>return Some((Some(Key::Num2),None)),Digit3=>return Some((Some(Key::Num3),None)),
        Digit4=>return Some((Some(Key::Num4),None)),Digit5=>return Some((Some(Key::Num5),None)),
        Digit6=>return Some((Some(Key::Num6),None)),Digit7=>return Some((Some(Key::Num7),None)),
        Digit8=>return Some((Some(Key::Num8),None)),Digit9=>return Some((Some(Key::Num9),None)),
        Enter=>return Some((Some(Key::Enter),None)),Minus=>return Some((Some(Key::Minus),None)),
        Slash=>return Some((Some(Key::Slash),None)),Period=>return Some((Some(Key::Period),None)),
        Comma=>return Some((Some(Key::Comma),None)),Delete=>return Some((Some(Key::Delete),None)),
        _=>return None,
    };
    Some((key,Some(keypad)))
}

pub(crate) struct EventLoop<'a> {
    pub inner:eframe::EframeWinitApplication<'a>,
    pub input:NativeInput,
}

impl ApplicationHandler<eframe::UserEvent> for EventLoop<'_> {
    fn new_events(&mut self,loop_:&ActiveEventLoop,cause:StartCause){self.inner.new_events(loop_,cause);}
    fn resumed(&mut self,loop_:&ActiveEventLoop){self.inner.resumed(loop_);}
    fn window_event(&mut self,loop_:&ActiveEventLoop,id:WindowId,event:WindowEvent){
        self.input.record(id,&event);
        self.inner.window_event(loop_,id,event);
    }
    fn device_event(&mut self,loop_:&ActiveEventLoop,id:DeviceId,event:DeviceEvent){self.inner.device_event(loop_,id,event);}
    fn user_event(&mut self,loop_:&ActiveEventLoop,event:eframe::UserEvent){self.inner.user_event(loop_,event);}
    fn about_to_wait(&mut self,loop_:&ActiveEventLoop){self.inner.about_to_wait(loop_);}
    fn suspended(&mut self,loop_:&ActiveEventLoop){self.inner.suspended(loop_);}
    fn exiting(&mut self,loop_:&ActiveEventLoop){self.inner.exiting(loop_);}
    fn memory_warning(&mut self,loop_:&ActiveEventLoop){self.inner.memory_warning(loop_);}
}
