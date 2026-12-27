use crate::{editor::Space, layout_data::rects::Metrics};
use egui::{Pos2, Rect, pos2};
use serde::Deserialize;

pub(super) const WORKSPACES:[&str;11]=["Layout","Modeling","Sculpting","UV Editing","Texture Paint",
    "Shading","Animation","Rendering","Compositing","Geometry Nodes","Scripting"];

pub(super) const WINDOWS:&str=r#"
const manager=C.window_manager;
return {active:C.window?.session_uid,
    windows:Array.from(manager?.windows??[],w=>({
        id:w.session_uid, parent:w.parent?.session_uid??null,
        bounds:[w.x??0,w.y??0,w.width??0,w.height??0],
        title:w.screen?.areas[0]?.type==='PREFERENCES'?'Preferences':
              w.screen?.areas[0]?.type==='INFO'?'Info Log':w.workspace?.name??'Baku Studio'
    }))};"#;

#[derive(Clone,Deserialize)]
pub(super) struct WindowRecord {
    pub id:u64,
    pub parent:Option<u64>,
    pub bounds:[i32;4],
    pub title:String,
}

#[derive(Deserialize)]
pub(super) struct Windows {
    pub active:Option<u64>,
    pub windows:Vec<WindowRecord>,
}

pub(super) const SCREEN:&str=r#"
const w=C.window,s=w?.screen,scene=C.scene;
function safe(f,v) { try { return f()??v; } catch (_) { return v; } }
return {workspace:w?.workspace?.name??'',screen:s?.name??'',workspaces:Array.from(D.workspaces,w=>w.name),
    file_generation:D._studio_file_generation,
    mode:C.mode??'OBJECT',object:C.object?.type??'',
    active:C.object?.name??'',filepath:D.filepath??'',
    filename:scene?.name??'',scene:scene?.session_uid??0,frame:scene?.frame_current??1,
    range:scene?.use_preview_range?[scene.frame_preview_start,scene.frame_preview_end]:[scene?.frame_start??1,scene?.frame_end??250],
    frame_range:[scene?.frame_start??1,scene?.frame_end??250],
    fps:(scene?.render.fps??24)/(scene?.render.fps_base??1),
    playback:safe(()=>s._studio_playback,null),sync_mode:safe(()=>scene.sync_mode,'NONE'),
    fullscreen:safe(()=>s.show_fullscreen,false),focus:safe(()=>s._studio_screen_state,0)===2,
    statusbar:safe(()=>s.show_statusbar,true), developer:safe(()=>C.preferences.view.show_developer_ui,false),
    show_splash:safe(()=>C.preferences.view.show_splash,true),
    multiview:safe(()=>scene.render.use_multiview,false), lock_interface:safe(()=>scene.render.use_lock_interface,false),
    lock_mode:safe(()=>C.tool_settings.lock_object_mode,false), dirty:safe(()=>D.is_dirty,false),
    autosave:safe(()=>C.preferences.filepaths.use_auto_save_temporary_files?C.preferences.filepaths.auto_save_time:0,0),
    python_draw_spaces:bpy.utils.python_draw_spaces(),
    areas:Array.from(s?.areas??[],a=>{
        const p=a.spaces.active??a.spaces[0];
        const type=a.type??p?.type??p?.bl_rna?.identifier??'VIEW_3D';
        let subtype=safe(()=>a.ui_type,'');
        if (type==='CLIP_EDITOR') {
            subtype=safe(()=>p.mode,'')==='MASK'?'MASK':safe(()=>p.view,'CLIP');
        } else if (type==='SEQUENCE_EDITOR') {
            subtype=safe(()=>p.view,subtype);
        } else if (!subtype||subtype===type) {
            subtype=safe(()=>p.tree_type,null)??safe(()=>p.ui_type,null)??safe(()=>p.mode,null)??
                    safe(()=>p.browse_mode,null)??safe(()=>p.view,null)??'';
        }
        const regions=Array.from(a.regions,r=>({kind:r.type,id:r.session_uid,...safe(()=>r._studio_region_layout,{})}));
        const header=regions.find(r=>r.kind==='HEADER');
        return {id:a.session_uid,type:String(type),subtype:String(subtype??''),extent:[a.x??0,a.y??0,a.width??0,a.height??0],
            vertices:safe(()=>a._studio_area_vertices,null),
            header:header!=null && !header.hidden,
            header_bottom:header?.alignment===2, regions};
    })};"#;

#[derive(Default,Deserialize)]
#[serde(default)]
pub(super) struct Snapshot {
    pub workspace:String,
    pub screen:String,
    pub file_generation:u64,
    pub workspaces:Vec<String>,
    pub areas:Vec<Surface>,
    pub mode:String,
    pub object:String,
    pub active:String,
    pub filepath:String,
    pub filename:String,
    pub scene:u64,
    pub range:[i32;2],
    pub frame_range:[i32;2],
    pub frame:i32,
    pub fps:f64,
    pub playback:Option<Playback>,
    pub sync_mode:String,
    pub fullscreen:bool,
    pub focus:bool,
    pub statusbar:bool,
    pub show_splash:bool,
    pub developer:bool,
    pub multiview:bool,
    pub lock_interface:bool,
    pub lock_mode:bool,
    pub dirty:bool,
    pub autosave:u64,
    pub python_draw_spaces:Vec<String>,
}

#[derive(Clone,Copy,Deserialize,PartialEq,Eq)]
pub(super) struct Playback {
    pub reverse:bool,
    pub sync:Option<bool>,
}

#[derive(Deserialize)]
pub(super) struct Surface {
    pub id:u64,
    #[serde(rename="type")]
    pub kind:String,
    pub subtype:String,
    pub extent:[i32;4],
    pub vertices:Option<[i32;4]>,
    pub header:bool,
    pub header_bottom:bool,
    pub regions:Vec<Region>,
}

#[derive(Deserialize)]
pub(super) struct Region {
    pub id:u64,
    pub kind:String,
    pub bounds:Option<[i32;4]>,
    #[serde(default)]
    pub alignment:u8,
    #[serde(default)]
    pub sizex:i16,
    #[serde(default)]
    pub hidden:bool,
}

impl Surface {
    pub fn space(&self)->Space { space(&self.kind,&self.subtype) }
    pub fn raw_rect(&self)->Rect {
        let [x,y,width,height]=self.extent;
        let [left,bottom,right,top]=self.vertices.unwrap_or([x,y,x+width-1,y+height-1]);
        Rect::from_min_max(pos2(left as f32,bottom as f32),pos2(right as f32,top as f32))
    }
}

pub(super) fn label(space:Space)->&'static str {
    match space { Space::View3d=>"3D Viewport",Space::Image=>"Image Editor",Space::Uv=>"UV Editor",
        Space::Node=>"Node Editor",Space::Sequence=>"Video Sequencer",Space::Clip=>"Movie Clip Editor",
        Space::DopeSheet=>"Dope Sheet",Space::Graph=>"Graph Editor",Space::Nla=>"Nonlinear Animation",
        Space::Text=>"Text Editor",Space::Console=>"Python Console",Space::Info=>"Info",Space::Outliner=>"Outliner",
        Space::Properties=>"Properties",Space::FileBrowser=>"File Browser",Space::AssetBrowser=>"Asset Browser",
        Space::Spreadsheet=>"Spreadsheet",Space::Preferences=>"Preferences",Space::Project=>"Project" }
}

pub(super) fn rna(space:Space)->&'static str {
    match space {
        Space::View3d=>"VIEW_3D",Space::Image=>"IMAGE_EDITOR",Space::Uv=>"UV",Space::Node=>"NODE_EDITOR",
        Space::Sequence=>"SEQUENCE_EDITOR",Space::Clip=>"CLIP_EDITOR",Space::DopeSheet=>"DOPESHEET",
        Space::Graph=>"FCURVES",Space::Nla=>"NLA_EDITOR",Space::Text=>"TEXT_EDITOR",Space::Console=>"CONSOLE",
        Space::Info=>"INFO",Space::Outliner=>"OUTLINER",Space::Properties=>"PROPERTIES",Space::FileBrowser=>"FILES",
        Space::AssetBrowser=>"ASSETS",Space::Spreadsheet=>"SPREADSHEET",Space::Preferences=>"PREFERENCES",Space::Project=>"PROJECT",
    }
}

fn space(kind:&str,subtype:&str)->Space {
    match kind {
        "UV"=>Space::Uv,"IMAGE_EDITOR"|"SpaceImageEditor" if subtype=="UV"=>Space::Uv,
        "IMAGE_EDITOR"|"SpaceImageEditor"=>Space::Image,"NODE_EDITOR"|"SpaceNodeEditor"=>Space::Node,
        "SEQUENCE_EDITOR"|"SpaceSequenceEditor"=>Space::Sequence,"CLIP_EDITOR"|"SpaceClipEditor"=>Space::Clip,
        "DOPESHEET_EDITOR"|"TIMELINE"|"SpaceDopeSheetEditor"=>Space::DopeSheet,"GRAPH_EDITOR"|"SpaceGraphEditor"=>Space::Graph,
        "NLA_EDITOR"|"SpaceNLA"=>Space::Nla,"TEXT_EDITOR"|"SpaceTextEditor"=>Space::Text,
        "CONSOLE"|"SpaceConsole"=>Space::Console,"INFO"|"SpaceInfo"=>Space::Info,"OUTLINER"|"SpaceOutliner"=>Space::Outliner,
        "PROPERTIES"|"SpaceProperties"=>Space::Properties,
        "ASSETS"=>Space::AssetBrowser,"FILE_BROWSER"|"SpaceFileBrowser" if subtype=="ASSETS"=>Space::AssetBrowser,
        "FILE_BROWSER"|"SpaceFileBrowser"=>Space::FileBrowser,"SPREADSHEET"|"SpaceSpreadsheet"=>Space::Spreadsheet,
        "PREFERENCES"|"SpacePreferences"=>Space::Preferences,"PROJECT"|"SpaceProject"=>Space::Project,_=>Space::View3d,
    }
}

pub(super) fn header_controls(header: Rect, inset: f32, metrics: Metrics) -> Rect {
    let inset = metrics.points(metrics.spacing(inset));
    let (top, height) = metrics.header_contents(metrics.size(header.height()));
    let left = header.left() + inset;
    let y = header.top() + metrics.points(top);
    Rect::from_min_max(pos2(left, y), pos2((header.right() - inset).max(left), y + metrics.points(height)))
}

pub(super) fn topbar_columns(rect: Rect, metrics: Metrics) -> [Rect; 2] {
    let controls = header_controls(rect, 4.0, metrics);
    let right_start = (controls.right() - 330.0).max(controls.left());
    [
        Rect::from_min_max(controls.min, pos2(right_start, controls.bottom())),
        Rect::from_min_max(pos2(right_start, controls.top()), controls.max),
    ]
}

pub(super) fn area_label(area:&Surface)->&'static str {
    crate::layout_data::SPACES.iter().find(|space|space.1==area.subtype).map_or_else(||label(area.space()),|space|space.0)
}

#[derive(Clone,Copy)]
pub(super) struct Projection { raw:Rect, widget:Rect, pixel:f32, metrics:Metrics }

impl Projection {
    pub fn new(areas:&[Surface], widget:Rect, metrics:Metrics, topbar:bool, statusbar:bool)->Option<Self> {
        let raw=areas.iter().map(Surface::raw_rect).filter(|r|r.is_positive()).reduce(|a,b|a.union(b))?;
        let pixel=metrics.points(1);
        // The screen vertices use inclusive pixel coordinates. Each visible global
        // area shares its inside edge pixel with the screen rectangle.
        let widget=Rect::from_min_max(
            pos2(widget.left(), widget.top()-if topbar {pixel} else {0.0}),
            pos2(widget.right()-pixel, widget.bottom()-if statusbar {0.0} else {pixel}),
        );
        widget.is_positive().then_some(Self{raw,widget,pixel,metrics})
    }
    pub fn header_height(self)->f32 {
        self.metrics.points(self.metrics.header)
    }
    pub fn point(self,raw:Pos2)->Pos2 {
        pos2(self.widget.left()+(raw.x-self.raw.left())*self.widget.width()/self.raw.width(),
             self.widget.bottom()-(raw.y-self.raw.top())*self.widget.height()/self.raw.height())
    }
    pub fn area(self,area:&Surface)->Rect {
        let r=area.raw_rect();
        let snap=|pos:egui::Pos2| pos2((pos.x/self.pixel).round()*self.pixel, (pos.y/self.pixel).round()*self.pixel);
        Rect::from_two_pos(snap(self.point(r.min)),snap(self.point(r.max)))
    }
    pub fn area_content(self,area:&Surface, border_width:f32, bordered:bool)->Rect {
        let body=self.area(area);
        let last=egui::vec2(self.pixel,self.pixel);
        if !bordered {return Rect::from_min_max(body.min,body.max+last);}
        let px=(border_width.max(1.0)/self.pixel).floor()*self.pixel;
        let edge=(border_width.min(2.0)/self.pixel).floor()*self.pixel;
        let raw=area.raw_rect();
        let left=if raw.left()>self.raw.left(){px}else{edge};
        let right=if raw.right()<self.raw.right(){px}else{edge};
        let top=if raw.bottom()<self.raw.bottom(){px}else{self.metrics.points(self.metrics.line)};
        let bottom=if raw.top()>self.raw.top(){px}else{edge};
        Rect::from_min_max(body.min+egui::vec2(left,top),body.max+last-egui::vec2(right,bottom))
    }
    pub fn inverse(self,p:Pos2)->[i32;2] {
        [(self.raw.left()+(p.x-self.widget.left())*self.raw.width()/self.widget.width()).round() as i32,
         (self.raw.top()+(self.widget.bottom()-p.y)*self.raw.height()/self.widget.height()).round() as i32]
    }
}

#[derive(Clone,Copy)]
pub(super) struct Seam { pub a:usize,pub b:usize,pub vertical:bool,pub raw:Rect }
impl Seam {
    pub fn cursor(self)->[i32;2] {let p=self.raw.center();[p.x.round() as i32,p.y.round() as i32]}
}

pub(super) fn seams(areas:&[Surface])->Vec<Seam> {
    let mut seams=Vec::new();
    for (a,left) in areas.iter().enumerate() {
        let l=left.raw_rect();
        for (b,right) in areas.iter().enumerate().skip(a+1) {
            let r=right.raw_rect();
            let close=|x:f32,y:f32| (x-y).abs()<=2.0;
            if close(l.right(),r.left())||close(r.right(),l.left()) {
                let x=l.right().min(r.right()).max(l.left().max(r.left()));
                let low=l.top().max(r.top()); let high=l.bottom().min(r.bottom());
                if low<high {seams.push(Seam{a,b,vertical:true,raw:Rect::from_min_max(pos2(x,low),pos2(x,high))});}
            } else if close(l.bottom(),r.top())||close(r.bottom(),l.top()) {
                let y=l.bottom().min(r.bottom()).max(l.top().max(r.top()));
                let low=l.left().max(r.left()); let high=l.right().min(r.right());
                if low<high {seams.push(Seam{a,b,vertical:false,raw:Rect::from_min_max(pos2(low,y),pos2(high,y))});}
            }
        }
    }
    seams
}
