use egui::{Event, Key, Modifiers, Pos2, Rect, Vec2};
use serde_json::{Value, json};
use std::{collections::HashMap,sync::{Arc,LazyLock}};

// Blender's factory `Blender.py` preset, including the platform's modifier additions.
#[cfg(not(target_os="macos"))]
const DEFAULT: &str = include_str!("keymap_data.tsv");
#[cfg(target_os="macos")]
const DEFAULT: &str = include_str!("keymap_macos.tsv");

#[derive(Clone, Copy)]
pub(crate) struct Binding<'a> {
    pub group:&'a str,
    space:&'a str,
    region:&'a str,
    modal:bool,
    pub id:&'a str,
    key:&'a str,
    state:&'a str,
    chord:Chord<'a>,
    modifier:&'a str,
    direction:&'a str,
    properties:Properties<'a>,
    order:(u8,usize,usize),
}

#[derive(Clone,Copy)]
enum Properties<'a>{Factory(&'a str),User(&'a Value)}

#[derive(Clone,Copy)]
enum Chord<'a>{Factory(&'a str),User(&'a Value)}

impl Chord<'_>{
    fn any(self)->bool{match self{Self::Factory(mask)=>mask.contains('*'),Self::User(event)=>event["any"]==true}}
    fn repeat(self)->bool{match self{Self::Factory(mask)=>mask.contains('R'),Self::User(event)=>event["repeat"]==true}}
    fn modifier(self,index:usize)->i8 {
        let (name,code)=[("alt",'A'),("shift",'S'),("ctrl",'C'),("oskey",'M'),("hyper",'H')][index];
        match self {
            Self::Factory(mask)=>if mask.contains(code.to_ascii_lowercase()){-1}else{i8::from(mask.contains(code))},
            Self::User(event)=>event[name].as_i64().map_or_else(||i8::from(event[name]==true),|n|n.clamp(-1,1) as i8),
        }
    }
}

impl Binding<'_> {
    pub fn args(self)->Value {match self.properties {
        Properties::Factory(json)=>serde_json::from_str(json).expect("authored key map"),
        Properties::User(data)=>Value::Object(data["properties"].as_array().into_iter().flatten()
            .filter_map(|pair|Some((pair[0].as_str()?.to_owned(),pair[1].clone()))).collect()),
    }}
    fn matches(self, event: Stroke) -> bool {
        (self.state == "ANY" || self.state == event.state)
            && (!event.repeat || self.chord.repeat())
            && (self.modifier.is_empty() || self.modifier == event.held)
            && (self.direction.is_empty() || self.direction == event.direction)
            && (self.chord.any()||[event.mods.alt,event.mods.shift,event.mods.ctrl,event.mods.mac_cmd,false]
                .into_iter().enumerate().all(|(i,active)|match self.chord.modifier(i){-1=>true,0=>!active,_=>active}))
    }

    pub fn shortcut(self) -> String {
        let mut out=String::new();
        for (modifier,name) in [(2,"Ctrl+"),(1,"Shift+"),(0,"Alt+"),(3,"Cmd+"),(4,"Hyper+")] {
            if self.chord.modifier(modifier)==1{out.push_str(name);}
        }
        out.push_str(match self.key {
            "RET"=>"Enter","ESC"=>"Esc","SPACE"=>"Space","LEFT_ARROW"=>"Left", "RIGHT_ARROW"=>"Right",
            "UP_ARROW"=>"Up","DOWN_ARROW"=>"Down",other=>other,
        });
        out
    }
}

struct Keymap {by_key:HashMap<&'static str,Vec<Binding<'static>>>,by_op:HashMap<&'static str,Vec<Binding<'static>>>}
static KEYS: LazyLock<Keymap> = LazyLock::new(|| {
        let mut by_key:HashMap<_,Vec<_>>=HashMap::new();
        let mut by_op=HashMap::new();
        for (index,row) in DEFAULT.lines().enumerate() {
            let mut fields=row.split('\t');
            let group=fields.next().unwrap(); let space=fields.next().unwrap(); let region=fields.next().unwrap();
            let modal=fields.next()==Some("modal"); let id=fields.next().unwrap(); let key=fields.next().unwrap();
            let state=fields.next().unwrap(); let mods=fields.next().unwrap(); let modifier=fields.next().unwrap();
            let direction=fields.next().unwrap(); let properties=fields.next().unwrap();
            let binding=Binding {group,space,region,modal,id,key,state,chord:Chord::Factory(mods),modifier,direction,
                properties:Properties::Factory(properties),order:(1,index,0)};
            by_key.entry(key).or_default().push(binding);
            if !modal && state=="PRESS" && !key.contains("MOUSE") && !key.starts_with("ACTIONZONE") {
                by_op.entry(id).or_insert_with(Vec::new).push(binding);
            }
        }
        Keymap{by_key,by_op}
});

type Row=(usize,usize);

#[derive(Default)]
pub(crate) struct UserKeymap {
    data:Value,
    by_key:HashMap<String,Vec<Row>>,
    by_op:HashMap<String,Vec<Row>>,
    maps:HashMap<String,Vec<usize>>,
    invert_wheel_zoom:bool,
}

impl UserKeymap {
    pub fn new(data:Value,invert_wheel_zoom:bool)->Self {
        let mut this=Self{data,invert_wheel_zoom,..Self::default()};
        for (map,row) in this.data.as_array().into_iter().flatten().enumerate(){
            let Some(group)=row[0].as_str()else{continue;};
            this.maps.entry(group.to_owned()).or_default().push(map);
            for (index,item) in row[2]["items"].as_array().into_iter().flatten().enumerate(){
                let (Some(op),Some(key))=(item[0].as_str(),item[1]["type"].as_str())else{continue;};
                if item[2]["active"]==false{continue;}
                this.by_key.entry(key.to_owned()).or_default().push((map,index));
                if row[1]["modal"]!=true&&item[1]["value"]=="PRESS"&&!key.contains("MOUSE")&&!key.starts_with("ACTIONZONE") {
                    this.by_op.entry(op.to_owned()).or_default().push((map,index));
                }
            }
        }
        this
    }

    fn binding(&self,(map,index):Row)->Option<Binding<'_>>{
        let row=&self.data[map];let item=&row[2]["items"][index];let event=&item[1];
        let named=|key:&str,none:&str|event[key].as_str().filter(|value|*value!=none).unwrap_or("");
        Some(Binding{group:row[0].as_str()?,space:row[1]["space_type"].as_str()?,region:row[1]["region_type"].as_str()?,
            modal:row[1]["modal"]==true,id:item[0].as_str()?,key:event["type"].as_str()?,state:event["value"].as_str()?,
            chord:Chord::User(event),modifier:named("key_modifier","NONE"),direction:named("direction","ANY"),
            properties:Properties::User(&item[2]),order:(0,map,index)})
    }

    fn shadows(&self,binding:Binding<'_>)->bool {
        self.maps.get(binding.group).into_iter().flatten().any(|&map|{
            let row=&self.data[map][1];
            row["space_type"]==binding.space&&row["region_type"]==binding.region&&(row["modal"]==true)==binding.modal
        })
    }

    fn candidates(&self,key:&str)->impl Iterator<Item=Binding<'_>> {
        self.by_key.get(key).into_iter().flatten().filter_map(move |row|self.binding(*row))
            .chain(KEYS.by_key.get(key).into_iter().flatten().copied().filter(move |&b|!self.shadows(b)))
    }
}

fn view_key()->egui::Id{egui::Id::new("baku.studio.user_keymap")}
pub(crate) fn install(ctx:&egui::Context,user:Arc<UserKeymap>){
    ctx.data_mut(|data|data.insert_temp(view_key(),user));
}
pub(crate) fn shortcut(ctx:&egui::Context,id:&str)->Option<String>{
    let user=ctx.data(|data|data.get_temp::<Arc<UserKeymap>>(view_key()));
    if let Some(binding)=user.as_ref().and_then(|user|user.by_op.get(id).and_then(|rows|rows.iter().find_map(|&row|user.binding(row)))){
        return Some(binding.shortcut());
    }
    KEYS.by_op.get(id)?.iter().find(|&&b|user.as_ref().is_none_or(|user|!user.shadows(b))).map(|b|b.shortcut())
}

#[derive(Clone,Copy)]
pub(crate) struct Stroke {
    pub key:&'static str,
    pub state:&'static str,
    pub mods:Modifiers,
    repeat:bool,
    held:&'static str,
    direction:&'static str,
}

impl Stroke {
    pub fn native(key:&'static str,pressed:bool,repeat:bool,mods:Modifiers,held:&'static str)->Self {
        Self{key,state:if pressed{"PRESS"}else{"RELEASE"},mods,repeat,held,direction:""}
    }

    pub fn gesture(self,state:&'static str)->Self {
        Self{state,repeat:false,..self}
    }

    pub fn pointer(button:egui::PointerButton,state:&'static str,mods:Modifiers,held:&'static str,direction:&'static str)->Self {
        let key=match button {
            egui::PointerButton::Primary=>"LEFTMOUSE",egui::PointerButton::Secondary=>"RIGHTMOUSE",
            egui::PointerButton::Middle=>"MIDDLEMOUSE",egui::PointerButton::Extra1=>"BUTTON4MOUSE",
            egui::PointerButton::Extra2=>"BUTTON5MOUSE",
        };
        Self{key,state,mods,repeat:false,held,direction}
    }

    /// A press from a device egui does not report, such as a 3D mouse.
    pub fn device(key:&'static str,mods:Modifiers)->Self {
        Self{key,state:"PRESS",mods,repeat:false,held:"",direction:""}
    }

    pub fn event(event:&Event, held:&'static str)->Option<Self> {
        let (key,pressed,repeat,mods)=match *event {
            Event::Key{key,pressed,repeat,modifiers,..}=>(key_name(key)?,pressed,repeat,modifiers),
            Event::PointerButton{button,pressed,modifiers,..}=>(match button {
                egui::PointerButton::Primary=>"LEFTMOUSE",egui::PointerButton::Secondary=>"RIGHTMOUSE",
                egui::PointerButton::Middle=>"MIDDLEMOUSE",egui::PointerButton::Extra1=>"BUTTON4MOUSE",
                egui::PointerButton::Extra2=>"BUTTON5MOUSE",
            },pressed,false,modifiers),
            Event::MouseWheel{delta,modifiers,..} if delta.y!=0.0 =>(if delta.y>0.0 {"WHEELUPMOUSE"} else {"WHEELDOWNMOUSE"},true,false,modifiers),
            _=>return None,
        };
        Some(Self{key,state:if pressed {"PRESS"} else {"RELEASE"},mods,repeat,held,direction:""})
    }
}

pub(crate) fn key_name(key:Key)->Option<&'static str> {
    use Key::*;
    Some(match key {
        ArrowDown=>"DOWN_ARROW",ArrowLeft=>"LEFT_ARROW",ArrowRight=>"RIGHT_ARROW",ArrowUp=>"UP_ARROW",
        Escape=>"ESC",Tab=>"TAB",Backspace=>"BACK_SPACE",Enter=>"RET",Space=>"SPACE",Insert=>"INSERT",
        Delete=>"DEL",Home=>"HOME",End=>"END",PageUp=>"PAGE_UP",PageDown=>"PAGE_DOWN",
        Comma=>"COMMA",Backslash=>"BACK_SLASH",Slash=>"SLASH",OpenBracket=>"LEFT_BRACKET",
        CloseBracket=>"RIGHT_BRACKET",Backtick=>"ACCENT_GRAVE",Minus=>"MINUS",Period=>"PERIOD",
        Plus|Equals=>"EQUAL",Semicolon=>"SEMI_COLON",Quote=>"QUOTE",
        Num0=>"ZERO",Num1=>"ONE",Num2=>"TWO",Num3=>"THREE",Num4=>"FOUR",Num5=>"FIVE",
        Num6=>"SIX",Num7=>"SEVEN",Num8=>"EIGHT",Num9=>"NINE",
        A=>"A",B=>"B",C=>"C",D=>"D",E=>"E",F=>"F",G=>"G",H=>"H",I=>"I",J=>"J",K=>"K",L=>"L",M=>"M",
        N=>"N",O=>"O",P=>"P",Q=>"Q",R=>"R",S=>"S",T=>"T",U=>"U",V=>"V",W=>"W",X=>"X",Y=>"Y",Z=>"Z",
        F1=>"F1",F2=>"F2",F3=>"F3",F4=>"F4",F5=>"F5",F6=>"F6",F7=>"F7",F8=>"F8",F9=>"F9",F10=>"F10",
        F11=>"F11",F12=>"F12",F13=>"F13",F14=>"F14",F15=>"F15",F16=>"F16",F17=>"F17",F18=>"F18",
        F19=>"F19",F20=>"F20",F21=>"F21",F22=>"F22",F23=>"F23",F24=>"F24",_=>return None,
    })
}

fn priority(b:Binding<'_>, space:&str, subtype:&str, mode:&str, object:&str, region:&str)->Option<u8> {
    if b.modal { return None; }
    if b.space!="EMPTY" && b.space!=space { return None; }
    if b.region!="WINDOW" && b.region!=region { return None; }
    // Blender registers these in Screen but polls for an active file browser.
    // Studio file-selection modals consume their keys before dispatching the editor map.
    match b.id {
        "file.execute" if space!="FILE_BROWSER" || subtype=="ASSETS" => return None,
        "file.cancel" => return None,
        _ => {}
    }
    let active_mode=match mode {
        "OBJECT"=>"Object Mode", "POSE"=>"Pose", "EDIT_MESH"=>"Mesh", "EDIT_ARMATURE"=>"Armature",
        "EDIT_CURVE"|"EDIT_SURFACE"=>"Curve", "EDIT_CURVES"=>"Curves", "EDIT_METABALL"=>"Metaball",
        "EDIT_LATTICE"=>"Lattice", "EDIT_TEXT"=>"Font", "EDIT_POINT_CLOUD"=>"Point Cloud",
        "PARTICLE"=>"Particle", "SCULPT"=>"Sculpt", "SCULPT_CURVES"=>"Sculpt Curves",
        "PAINT_WEIGHT"=>"Weight Paint", "PAINT_VERTEX"=>"Vertex Paint", "PAINT_TEXTURE"=>"Image Paint",
        "EDIT_GREASE_PENCIL"=>"Grease Pencil Edit Mode", "PAINT_GREASE_PENCIL"=>"Grease Pencil Draw Mode",
        "SCULPT_GREASE_PENCIL"=>"Grease Pencil Sculpt Mode", "WEIGHT_GREASE_PENCIL"=>"Grease Pencil Weight Paint",
        "VERTEX_GREASE_PENCIL"=>"Grease Pencil Vertex Paint", _=>"",
    };
    let group=b.group;
    match group {
        "UV Editor" if space=="IMAGE_EDITOR" && subtype=="UV" => Some(0),
        "Mask Editing" if subtype=="MASK" => Some(0),
        "Image Paint" if space=="IMAGE_EDITOR" && subtype=="PAINT" => Some(0),
        "Animation Channels" if region=="CHANNELS" => Some(0),
        "NLA Tracks"|"Sequencer Channels" if region=="CHANNELS" => Some(0),
        "Clip Graph Editor" if space=="CLIP_EDITOR"&&subtype=="GRAPH" => Some(0),
        "Clip Dopesheet Editor" if space=="CLIP_EDITOR"&&subtype=="DOPESHEET" => Some(0),
        "Clip Editor" if space=="CLIP_EDITOR"&&matches!(subtype,"GRAPH"|"DOPESHEET")=>None,
        "Preview" if region=="PREVIEW" || subtype=="PREVIEW" => Some(0),
        "Image" if subtype=="UV" => None,
        "Animation Channels"|"NLA Tracks"|"Sequencer Channels"|"Preview"|"Clip Graph Editor"|"Clip Dopesheet Editor"|"Mask Editing"=>None,
        "Grease Pencil"|"Grease Pencil Selection" if space=="VIEW_3D" && object=="GREASEPENCIL" => Some(1),
        group if space=="VIEW_3D" && group==active_mode => Some(2),
        "Object Non-modal" if space=="VIEW_3D" => Some(3),
        _ if b.space!="EMPTY" && !group.contains("Tool:") => Some(4),
        "Animation"|"Markers" if matches!(space,"GRAPH_EDITOR"|"DOPESHEET_EDITOR"|"NLA_EDITOR"|"SEQUENCE_EDITOR"|"CLIP_EDITOR") => Some(5),
        "View2D" if region!="HEADER" && space!="VIEW_3D" => Some(6),
        "Frames" | "Screen" | "Window" | "User Interface" => Some(7),
        _ => None,
    }
}

pub(crate) fn bindings<'a>(user:&'a UserKeymap,stroke:Stroke,space:&str,subtype:&str,mode:&str,object:&str,region:&str,tool:Option<&str>)->Vec<Binding<'a>>{
    matching_bindings(user.candidates(stroke.key),stroke,space,subtype,mode,object,region,tool)
}

pub(crate) fn wheel_bindings<'a>(user:&'a UserKeymap,stroke:Stroke,space:&str,subtype:&str,mode:&str,object:&str,region:&str,zoom:bool)->Vec<Binding<'a>>{
    let alias=if zoom {match (stroke.key,user.invert_wheel_zoom) {
        ("WHEELUPMOUSE",false)|("WHEELDOWNMOUSE",true)=>Some("WHEELINMOUSE"),
        ("WHEELDOWNMOUSE",false)|("WHEELUPMOUSE",true)=>Some("WHEELOUTMOUSE"),
        _=>None,
    }} else {None};
    matching_bindings(user.candidates(stroke.key).chain(alias.into_iter().flat_map(|key|user.candidates(key))),
        stroke,space,subtype,mode,object,region,None)
}

fn matching_bindings<'a>(candidates:impl Iterator<Item=Binding<'a>>,stroke:Stroke,space:&str,subtype:&str,mode:&str,object:&str,region:&str,tool:Option<&str>)->Vec<Binding<'a>>{
    let mut matches:Vec<_>=candidates.filter(|&b|b.matches(stroke))
        .filter_map(|b|if tool==Some(b.group) && !b.modal && (b.space=="EMPTY"||b.space==space) && b.region==region {
            Some((0,b))
        } else {priority(b,space,subtype,mode,object,region).map(|p|(p+1,b))}).collect();
    matches.sort_unstable_by_key(|&(priority,b)|(priority,b.order));
    matches.into_iter().map(|(_,b)|b).collect()
}

pub(crate) fn tool_binding<'a>(user:&'a UserKeymap,stroke:Stroke,group:&str)->Option<Binding<'a>>{
    user.candidates(stroke.key).find(|b|b.group==group&&b.region=="WINDOW"&&b.matches(stroke))
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub(crate) enum TransformKind { Move, Rotate, Scale, Trackball }

impl TransformKind {
    pub fn from_id(op: &str) -> Option<Self> {
        Some(match op { "transform.translate"=>Self::Move,"transform.rotate"=>Self::Rotate,
            "transform.resize"=>Self::Scale,"transform.trackball"=>Self::Trackball,_=>return None })
    }
    pub fn id(self)->&'static str { match self { Self::Move=>"transform.translate", Self::Rotate=>"transform.rotate",
        Self::Scale=>"transform.resize",Self::Trackball=>"transform.trackball" } }
    pub fn label(self)->&'static str { match self { Self::Move=>"Move",Self::Rotate=>"Rotate",Self::Scale=>"Scale",Self::Trackball=>"Trackball" } }
}

pub(crate) enum ModalResult { Pending, Confirm, Cancel }

pub(crate) fn modal_binding<'a>(user:Option<&'a UserKeymap>,event:&Event,group:&str)->Option<&'a str> {
    let stroke=Stroke::event(event,"")?;
    let matches=|b:&Binding<'_>|b.modal&&b.group==group&&b.matches(stroke);
    if let Some(user)=user {user.candidates(stroke.key).find(matches).map(|b|b.id)}
    else{KEYS.by_key.get(stroke.key).into_iter().flatten().find(|b|matches(b)).map(|b|b.id)}
}

pub(crate) fn modal_action(event:&Event,group:&str)->Option<&'static str> {
    modal_binding(None,event,group)
}

pub(crate) fn active_user_keymap(ctx:&egui::Context)->Option<Arc<UserKeymap>> {
    ctx.data(|data|data.get_temp(view_key()))
}

pub(crate) fn viewport_pointer_binding<'a>(user:Option<&'a UserKeymap>,event:&Event,tool:Option<&str>)->Option<&'a str> {
    let stroke=Stroke::event(event,"")?;
    let matches=|b:&Binding<'_>|b.group=="3D View" && b.space=="VIEW_3D" && b.region=="WINDOW" && !b.modal && b.matches(stroke);
    if let Some(user)=user {
        tool.and_then(|group|tool_binding(user,stroke,group)).or_else(||user.candidates(stroke.key).find(matches)).map(|b|b.id)
    }else{
        KEYS.by_key.get(stroke.key)?.iter().find(|binding|matches(binding)).map(|b|b.id)
    }
}

#[cfg(test)]
mod viewport_tests {
    use super::*;

    #[test]
    fn viewport_navigation_uses_user_pan_and_alt_orbit_over_factory_bindings() {
        use egui::PointerButton::{Middle,Primary};
        let button=|button,mods| Event::PointerButton {pos:Pos2::ZERO,button,pressed:true,modifiers:mods};
        let middle=button(Middle,Modifiers::NONE);
        let alt_primary=button(Primary,Modifiers::ALT);
        assert_eq!(viewport_pointer_binding(None,&middle,None),Some("view3d.rotate"));
        let blender=UserKeymap::new(json!([["3D View",{"space_type":"VIEW_3D","region_type":"WINDOW"},
            {"items":[["view3d.move",{"type":"MIDDLEMOUSE","value":"PRESS"},null],
                ["view3d.rotate",{"type":"MIDDLEMOUSE","value":"PRESS","shift":true},null]]}]]),false);
        let industry=UserKeymap::new(json!([["3D View",{"space_type":"VIEW_3D","region_type":"WINDOW"},
            {"items":[["view3d.rotate",{"type":"LEFTMOUSE","value":"PRESS","alt":true},null]]}]]),false);
        assert_eq!(viewport_pointer_binding(Some(&blender),&middle,None),Some("view3d.move"));
        assert_eq!(viewport_pointer_binding(Some(&industry),&middle,None),None);
        assert_eq!(viewport_pointer_binding(Some(&industry),&alt_primary,None),Some("view3d.rotate"));
    }
}

pub(crate) struct Transform {
    pub kind: TransformKind,
    pub area:usize,
    pub origin:Pos2,
    pub pointer:Pos2,
    center:Pos2,
    axis:Option<(usize,bool)>,
    orientation:&'static str,
    numeric:String,
    snap:bool,
    mods:Modifiers,
}

impl Transform {
    pub fn new(kind:TransformKind,area:usize,origin:Pos2,rect:Rect)->Self {
        let center=rect.center();
        Self {kind,area,origin,pointer:origin,center,axis:None,orientation:"GLOBAL",numeric:String::new(),snap:false,mods:Modifiers::NONE}
    }

    pub fn event(&mut self,event:&Event,user:&UserKeymap)->ModalResult {
        match *event {
            Event::PointerMoved(pos)=>{self.pointer=pos;}
            Event::ModifiersChanged(mods)=>{self.mods=mods;}
            Event::Key{key:Key::Backspace,pressed:true,..}=>{self.numeric.pop();}
            _=>{}
        }
        if let Event::Text(text)=event {
            if text.chars().all(|c| c.is_ascii_digit() || matches!(c,'.'|'-'|'+')) { self.numeric.push_str(text); }
        }
        let Some(stroke)=Stroke::event(event,"") else {return ModalResult::Pending;};
        self.mods=stroke.mods;
        let action=modal_binding(Some(user),event,"Transform Modal Map");
        match action {
            Some("CONFIRM")=>return ModalResult::Confirm,Some("CANCEL")=>return ModalResult::Cancel,
            Some("CONS_OFF")=>{self.axis=None;self.orientation="GLOBAL";}
            Some("SNAP_TOGGLE")=>self.snap=!self.snap,
            Some("TRANSLATE")=>self.kind=TransformKind::Move,
            Some("ROTATE")=>self.kind=if self.kind==TransformKind::Rotate {TransformKind::Trackball}else{TransformKind::Rotate},
            Some("RESIZE")=>self.kind=TransformKind::Scale,
            Some(v) if v.starts_with("AXIS_")||v.starts_with("PLANE_")=>{
                let axis=(usize::from(v.as_bytes()[v.len()-1]-b'X'),v.starts_with("PLANE_"));
                if self.axis==Some(axis) {
                    if self.orientation=="LOCAL" {self.axis=None;self.orientation="GLOBAL";} else {self.orientation="LOCAL";}
                } else {self.axis=Some(axis); self.orientation="GLOBAL";}
            }
            _=>{}
        }
        ModalResult::Pending
    }

    pub fn value(&self)->Value {
        let mut mask=[false;3];
        if let Some((axis,plane))=self.axis { mask=[plane;3]; mask[axis]=!plane; }
        let delta=self.pointer-self.origin;
        let precision=if self.mods.shift {0.1} else {1.0};
        let snap=self.snap!=self.mods.ctrl;
        let input=self.numeric.parse::<f32>().ok().filter(|v|v.is_finite());
        let rounded=|value:f32,step:f32| if snap {(value/step).round()*step}else{value};
        let a=self.origin-self.center; let b=self.pointer-self.center;
        let mut properties=json!({"orient_type":self.orientation});
        let value=match self.kind {
            TransformKind::Move=>{
                let xy=Vec2::new(delta.x,-delta.y)*precision/80.0;
                let mut v=[rounded(xy.x,1.0),rounded(xy.y,1.0),0.0];
                if let Some((axis,false))=self.axis {
                    v[axis]=input.unwrap_or_else(||rounded(if axis==0 {xy.x}else{xy.y},1.0));
                } else if let Some(n)=input {v=[n,0.0,0.0];}
                if self.axis.is_some() { for i in 0..3 { if !mask[i] {v[i]=0.0;} } }
                json!(v)
            }
            TransformKind::Scale=>{
                let factor=input.unwrap_or_else(|| rounded(1.0+(b.length()/a.length().max(1.0)-1.0)*precision,0.1));
                json!(std::array::from_fn::<_,3,_>(|i| if self.axis.is_none()||mask[i] {factor}else{1.0}))
            }
            TransformKind::Rotate=>{
                let angle=(a.x*b.y-a.y*b.x).atan2(a.dot(b))*precision;
                if let Some((axis,false))=self.axis { properties["orient_axis"]=json!(["X","Y","Z"][axis]); }
                json!(input.map(f32::to_radians).unwrap_or_else(||rounded(-angle,5.0_f32.to_radians())))
            }
            TransformKind::Trackball=>json!([delta.y*precision/80.0,delta.x*precision/80.0]),
        };
        if self.axis.is_some() && self.kind!=TransformKind::Trackball { properties["constraint_axis"]=json!(mask); }
        properties["value"]=value;
        properties
    }

    pub fn status(&self)->String {
        let axis=self.axis.map_or("".to_owned(),|(axis,plane)|format!(" · {}{} {}",if plane {"Plane "}else{""},["X","Y","Z"][axis],self.orientation));
        format!("{}{}  {}   •   Enter Confirm   Esc Cancel",self.kind.label(),axis,self.numeric)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn wheel_zoom_follows_preference_without_reversing_scroll() {
        let match_wheel=|inverted,mods| {
            let keys=UserKeymap::new(Value::Null,inverted);
            let stroke=Stroke::device("WHEELUPMOUSE",mods);
            wheel_bindings(&keys,stroke,"GRAPH_EDITOR","","OBJECT","MESH","WINDOW",true)
                .first().map(|binding|binding.id.to_owned())
        };
        assert_eq!(match_wheel(false,Modifiers::NONE).as_deref(),Some("view2d.zoom_in"));
        assert_eq!(match_wheel(true,Modifiers::NONE).as_deref(),Some("view2d.zoom_out"));
        for inverted in [false,true] {
            assert_eq!(match_wheel(inverted,Modifiers::CTRL).as_deref(),Some("view2d.scroll_left"));
            assert_eq!(match_wheel(inverted,Modifiers::SHIFT).as_deref(),Some("view2d.scroll_up"));
        }
    }

    #[test]
    fn screen_file_execution_requires_a_file_browser() {
        let keys=UserKeymap::default();
        let enter=Stroke::device("RET",Modifiers::NONE);
        let select=|space,subtype|bindings(&keys,enter,space,subtype,"OBJECT","MESH","WINDOW",None)
            .iter().any(|binding|binding.id=="file.execute");
        assert!(!select("DOPESHEET_EDITOR","DOPESHEET"));
        assert!(!select("FILE_BROWSER","ASSETS"));
        assert!(select("FILE_BROWSER",""));
    }
}
