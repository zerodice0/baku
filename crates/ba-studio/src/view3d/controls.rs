use super::{Session, camera::{Camera, Orbit}, edit_preview::Cage, gpu::{ColorPath,Pick,Preview,ViewUniform}, placement, rendered::Rendered,
    tools::{self, Gesture, Tool}, transport::{Detail, Endpoint, Scene}};
use crate::{client::OpContext,editor::Cx,layout_data::icons};
use ba_ui_rpc::bku2::{transform::{MeshPositions,StrokeDelta},viewport::{ACTIVE, SELECTED, VISIBLE, SavedView, overlay}};
use egui::{Align, Align2, Button, Color32, ComboBox, DragValue, FontId, Layout, Painter, PointerButton,
    Pos2, Rect, Sense, Stroke, Ui, UiBuilder, Vec2, pos2, vec2};
use glam::{Mat3, Mat4, Vec3};
use serde_json::{Value,json};
use std::{sync::Arc, time::Duration};

fn blend_rect(mut rect:Rect,align:u8,alpha:f32)->Rect {
    match align {
        1=>rect.max.y=rect.min.y+rect.height()*alpha,
        2=>rect.min.y=rect.max.y-rect.height()*alpha,
        3=>rect.max.x=rect.min.x+rect.width()*alpha,
        4=>rect.min.x=rect.max.x-rect.width()*alpha,
        _=>{}
    }
    rect
}
const PIVOTS: [&str;5] = ["MEDIAN_POINT","BOUNDING_BOX_CENTER","CURSOR","INDIVIDUAL_ORIGINS","ACTIVE_ELEMENT"];
/// The frames the gizmo can align to; other orientations draw as Global.
const ORIENTATIONS: [&str;4] = ["GLOBAL","LOCAL","VIEW","CURSOR"];
const SNAP_ELEMENTS: [&str;5] = ["INCREMENT","VERTEX","EDGE","FACE","VOLUME"];
const TOOL_SETTINGS: &str = r#"
const t=C.scene.tool_settings;
return [t.use_snap,Array.from(t.snap_elements??[]),t.transform_pivot_point,C.scene.transform_orientation_slots?.[0]?.type];
"#;
const SCENE_LABEL: &str = r#"
const layer=C.view_layer, object=layer?.objects?.active, scene=C.scene;
if (!scene || !layer) return null;
const parts=[`(${scene.frame_current})`];
if (!object || object.mode==='OBJECT') {
    const collection=layer.active_layer_collection?.collection;
    if (collection) parts.push(' '+collection.name);
    if (object) parts.push(' | '+object.name);
} else {
    parts.push(' '+object.name);
    if (object.data?.name) parts.push(' | '+object.data.name);
}
const marker=Array.from(scene.timeline_markers??[]).find(m=>m.frame===scene.frame_current);
if (marker) parts.push(' <'+marker.name+'>');
return parts.join('');
"#;

const VIEW_BACKGROUND: u8 = 63;

const EDIT_WEIGHTS: &str = r#"
const object=D.objects.get(params.name);
if (object?.mode!=='EDIT') return null;
const mesh=object.data;
return [['vertices','bevel_weight_vert'],['vertices','crease_vert'],
        ['edges','bevel_weight_edge'],['edges','crease_edge']].map(([domain,name])=>{
    const attribute=mesh.attributes.get(name);
    if (!attribute) return 0;
    const collection=mesh[domain], flags=new Int32Array(collection.length);
    const values=new Float32Array(collection.length);
    collection.foreach_get('select',flags);
    attribute.data.foreach_get('value',values);
    let sum=0,count=0;
    for(let i=0;i<flags.length;i++) if(flags[i]) {sum+=values[i]; count++;}
    return count ? sum/count : 0;
});
"#;

const EDIT_WEIGHT_SET: &str = r#"
const object=D.objects.get(params.name);
if (object?.mode!=='EDIT') throw Error('The edit mesh changed');
const mesh=object.data, collection=mesh[params.domain], count=collection.length;
const flags=new Int32Array(count);
collection.foreach_get('select',flags);
if (!flags.some(value=>value)) return;
const attribute=mesh.attributes.get(params.weight) ?? mesh.attributes.new(params.weight,'FLOAT',params.domain==='edges'?'EDGE':'POINT');
const values=new Float32Array(count);
attribute.data.foreach_get('value',values);
let sum=0, selected=0;
for(let i=0;i<count;i++) if(flags[i]) {sum+=values[i]; selected++;}
const before=sum/selected, after=params.value;
for(let i=0;i<count;i++) if(flags[i]) {
    values[i]=selected===1||after===0||after===1 ? after :
        after<=before ? values[i]*after/before : 1-(1-values[i])*(1-after)/(1-before);
}
attribute.data.foreach_set('value',values);
"#;

struct Overlays {
    enabled: bool,
    floor: bool,
    axes: [bool;3],
    cursor: bool,
    origins: bool,
    extras: bool,
    outline: bool,
    scale: f32,
    subdivisions: u32,
    ortho_grid: bool,
    face_dots: bool,
    bones: bool,
    text: bool,
    origins_all: bool,
}
impl Default for Overlays {
    fn default() -> Self {
        Self { enabled:true,floor:true,axes:[true,true,false],cursor:true,origins:true,extras:true,outline:true,
            scale:1.0,subdivisions:10,ortho_grid:true,face_dots:true,bones:true,text:true,origins_all:false }
    }
}

enum PickAction {
    Select(Gesture),
    Eyedropper {operator:String,point:Pos2,modifiers:egui::Modifiers},
}

struct PendingPick {
    sample:Arc<Pick>,
    action:PickAction,
    revision:u64,
    camera:Camera,
}

struct PressPick {
    sample:Arc<Pick>,
    point:Pos2,
    camera:Camera,
    revision:u64,
}

impl PressPick {
    fn matches(&self,camera:Camera,revision:u64) -> bool {
        self.revision==revision && self.camera.vp==camera.vp && self.camera.rect==camera.rect
    }
}

pub(crate) struct Viewport {
    orbit: Orbit,
    tool: Tool,
    shading: u32,
    xray: bool,
    overlays: Overlays,
    gizmos: bool,
    shelf: bool,
    brush_shelf: brush_shelf::BrushShelf,
    sidebar: bool,
    sidebar_tab: String,
    /// `Object.mode` of the active object, to follow mode switches.
    mode: u32,
    snap: bool,
    snap_element: &'static str,
    pivot_id: usize,
    orientation: usize,
    radius: f32,
    scene: Arc<Scene>,
    pivot: Option<Vec3>,
    dirty_pivot: bool,
    gesture: Option<Gesture>,
    navigation_drag: Option<NavigationDrag>,
    endpoint: Option<Arc<Endpoint>>,
    rendered: Rendered,
    transfer_event: Option<(u64,u64)>,
    saved_view: Option<SavedView>,
    xray_alpha: f32,
    modal_pointer: Option<Pos2>,
    nav_request: Option<&'static str>,
    modal_input: bool,
    ruler_drag: bool,
    pending_pick: Option<PendingPick>,
    press_pick: Option<PressPick>,
    ramp_capture: Option<RampCapture>,
    ramp_readback:Option<(u64,Pos2,Arc<ColorPath>)>,
    placement: placement::Input,
    transform_request: Option<ba_ui_rpc::bku2::transform::Kind>,
    native_transform: Option<super::native_transform::Modal>,
    python_draw: crate::python_draw::Sample,
    native_preview: Option<CommittedPreview>,
    native_stroke: Option<native_stroke::Modal>,
    brush_preview: Option<(u64,Arc<StrokeDelta>)>,
    object_gizmo: Option<object_gizmo::Drag>,
    driver_source: Option<u64>,
    slide_correct_uv: bool,
    knife_requested: bool,
    box_requested: bool,
    box_press: Option<(Pos2,egui::Modifiers)>,
}
 
#[path="native_stroke.rs"]
mod native_stroke;
#[path="object_gizmo.rs"]
mod object_gizmo;
#[path="brush_shelf.rs"]
mod brush_shelf;

struct RampCapture {
    revision:u64,
    points:Vec<Pos2>,
}

#[derive(Clone,Copy)]
enum Navigation { Orbit, Pan, Zoom, Dolly }

struct NavigationDrag {
    kind:Navigation,
    button:PointerButton,
    pointer:Pos2,
}

struct CommittedPreview {
    revision:u64,
    matrix:Mat4,
    mesh_positions:Option<Arc<MeshPositions>>,
}

impl Default for Viewport {
    fn default() -> Self {
        Self { orbit:Orbit::default(), tool:Tool::Box, shading:1, xray:false, overlays:Overlays::default(), gizmos:true,
            shelf:true,brush_shelf:Default::default(),sidebar:false,sidebar_tab:String::new(),mode:0,snap:false,snap_element:"INCREMENT",pivot_id:0,orientation:0,radius:25.,
            scene:Arc::new(Scene::default()),pivot:None,dirty_pivot:true,gesture:None,navigation_drag:None,
            endpoint:None,rendered:Rendered::default(),transfer_event:None,
            saved_view:None,xray_alpha:0.5,modal_pointer:None,nav_request:None,modal_input:false,ruler_drag:false,
            pending_pick:None,press_pick:None,ramp_capture:None,ramp_readback:None,placement:placement::Input::default(),
            transform_request:None,native_transform:None,native_preview:None,python_draw:Default::default(),native_stroke:None,brush_preview:None,
            object_gizmo:None,driver_source:None,
            slide_correct_uv:true,knife_requested:false,box_requested:false,box_press:None }
    }
}

fn active(scene: &Scene) -> Option<&Detail> { scene.details.iter().find(|p| p.object.flags & ACTIVE != 0) }

fn can_place(active:Option<&Detail>)->bool {
    active.is_none_or(|a|a.object.mode==0 || a.object.kind==1 && a.object.mode==1)
}

fn transform_frame(orientation: usize, camera: Camera, object: Option<&Detail>) -> Mat3 {
    let matrix = match orientation {
        1 => object.map_or(Mat4::IDENTITY, |p|Mat4::from_cols_array(&p.object.world)),
        2 => camera.view.inverse(),
        _ => Mat4::IDENTITY,
    };
    let m = Mat3::from_mat4(matrix);
    let x = m.x_axis.try_normalize().unwrap_or(Vec3::X);
    let y = (m.y_axis - x*x.dot(m.y_axis)).try_normalize().unwrap_or(Vec3::Y);
    Mat3::from_cols(x,y,x.cross(y))
}

fn modal_members(camera:Camera,point:Pos2,phase:&str,mut event:Value)->Value {
    let [x,y]=camera.region(point);
    event["phase"]=json!(phase);
    event["mouse_region_x"]=json!(x);
    event["mouse_region_y"]=json!(y);
    json!({"event":event,"viewport":camera.context()})
}

fn modal_op(cx:&mut Cx<'_>,id:&str,camera:Camera,point:Pos2,phase:&str,event:Value) {
    cx.client.op_in(id,json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",
        members:modal_members(camera,point,phase,event)});
}

fn srgb_to_linear(v:f32)->f32 {
    if v<=0.04045 {v/12.92} else {((v+0.055)/1.055).powf(2.4)}
}

impl Viewport {
    pub(crate) fn active_tool_keymap(&self)->Option<&'static str> {self.tool.keymap()}

    pub(crate) fn owns_pointer_binding(&self,id:&str)->bool {
        matches!(id,"view3d.select"|"view3d.select_box"|"view3d.select_circle"|"view3d.select_lasso"|
            "view3d.cursor3d"|"view3d.ruler_add"|"view3d.interactive_add"|"view3d.rotate"|"view3d.move"|"view3d.zoom"|
            "view3d.dolly"|"view3d.transform_gizmo_set"|"gizmogroup.gizmo_tweak"|"mesh.knife_tool"|
            "mesh.loopcut"|"mesh.loopcut_slide"|"mesh.bevel"|"mesh.inset"|"mesh.extrude_region_move"|
            "transform.translate"|"transform.rotate"|"transform.resize"|"transform.edge_slide"|"transform.vert_slide")
            || active(&self.scene).and_then(|a|tools::brush_operator(a.object.mode))==Some(id)
    }

    pub(crate) fn begin_transform(&mut self,id:&str)->bool {
        if id=="view3d.select_box" {
            if self.placement.active() || self.ruler_drag || self.transform_active() {return false;}
            self.box_requested=true;
            return true;
        }
        if id=="mesh.knife_tool" {
            if self.placement.active() || self.ruler_drag || self.native_transform.is_some() {return false;}
            self.knife_requested=true;
            return true;
        }
        let navigation=["view3d.fly","view3d.walk","view3d.navigate","view3d.vr_location_scouting_capture_review"];
        if let Some(operator)=navigation.into_iter().find(|&operator|operator==id) {
            self.nav_request=Some(operator);
            return true;
        }
        let Some(kind)=super::native_transform::kind(id)else{return false;};
        if !self.placement.active() && !self.ruler_drag && self.native_transform.is_none() {
            self.transform_request=Some(kind);
        }
        true
    }

    pub(crate) fn transform_active(&self)->bool {
        self.transform_request.is_some()||self.native_transform.is_some()||self.native_stroke.is_some()
            ||self.box_requested||self.gesture.as_ref().is_some_and(|gesture|gesture.tool==Tool::Box)
            ||self.object_gizmo.is_some()||self.knife_requested||self.modal_input
            ||self.gesture.as_ref().is_some_and(|g|g.tool==Tool::Knife)
    }

    fn sync_tool_settings(&mut self,cx:&mut Cx<'_>) {
        let Some(Ok(settings))=cx.client.panel_query("view3d:tool-settings",TOOL_SETTINGS,json!({}),crate::client::PanelReadScope::SelectionInvariant) else{return;};
        self.snap=settings[0]==true;
        let element=settings[1][0].as_str();
        self.snap_element=SNAP_ELEMENTS.into_iter().find(|&e|Some(e)==element).unwrap_or(SNAP_ELEMENTS[0]);
        let pivot=PIVOTS.into_iter().position(|p|settings[2]==p).unwrap_or(0);
        self.dirty_pivot|=pivot!=self.pivot_id;
        self.pivot_id=pivot;
        self.orientation=ORIENTATIONS.into_iter().position(|o|settings[3]==o).unwrap_or(0);
    }

    pub(crate) fn body(&mut self, ui: &mut Ui, cx: &mut Cx<'_>) {
        crate::layout_data::tool_header(ui,cx);
        self.sync_tool_settings(cx);
        let session=Session::get(ui.ctx(),cx.client.window());
        let area_token=cx.client.transform_context().map(|context|context.area);
        let area_index=cx.area;
        let area_matches=|area:&ba_ui_rpc::bku2::viewport::Area|area.token.map_or(area.index as usize==area_index,|token|
            area_token==Some(token));
        if let Some(session)=&session && !self.endpoint.as_ref().is_some_and(|current|Arc::ptr_eq(current,&session.endpoint)) {
            self.endpoint=Some(session.endpoint.clone());
            self.scene=Arc::new(Scene::default());
            self.rendered=Rendered::default();
            self.brush_shelf=Default::default();
            self.transfer_event=None;
            self.saved_view=None;
            self.modal_pointer=None;
            self.ruler_drag=false;
            self.nav_request=None;
            self.modal_input=false;
            self.transform_request=None;
            self.knife_requested=false;
            self.box_requested=false;
            self.box_press=None;
            self.navigation_drag=None;
            self.pending_pick=None;
            self.press_pick=None;
            self.ramp_capture=None;
            self.placement=placement::Input::default();
            self.native_transform=None;
            self.native_preview=None;
            self.native_stroke=None;
            self.brush_preview=None;
            self.object_gizmo=None;
            self.driver_source=None;
            self.dirty_pivot=true;
            self.gesture=None;
        }
        let (snapshot,error)=session.as_ref().map_or((None,None),|s|s.sample(ui.ctx()));
        if let Some(snapshot)=snapshot.filter(|s|!Arc::ptr_eq(s,&self.scene)) {
            self.dirty_pivot|=!snapshot.same_geometry(&self.scene)||snapshot.cursor!=self.scene.cursor;
            self.scene=snapshot;
            if let Some(area)=self.scene.areas.iter().find(|area|area_matches(area)) {
                if self.saved_view!=area.view {
                    self.saved_view=area.view;
                    if let Some(view)=area.view {self.orbit.load(view);}
                }
                self.shading=u32::from(area.shading);
                self.xray=area.xray.is_some();
                self.xray_alpha=area.xray.unwrap_or(1.0).clamp(0.0,1.0);
                let flag=|bit|area.overlay&bit!=0;
                self.gizmos=flag(overlay::GIZMOS);
                self.overlays=Overlays {enabled:flag(overlay::ENABLED),floor:flag(overlay::FLOOR),axes:overlay::AXES.map(flag),
                    cursor:flag(overlay::CURSOR),origins:flag(overlay::ORIGINS),extras:flag(overlay::EXTRAS),
                    outline:flag(overlay::OUTLINE),scale:area.grid,subdivisions:area.subdivisions,
                    ortho_grid:flag(overlay::ORTHO_GRID),face_dots:flag(overlay::FACE_DOTS),bones:flag(overlay::BONES),
                    text:flag(overlay::TEXT),origins_all:flag(overlay::ORIGINS_ALL)};
            }
        }
        let scene=self.scene.clone();
        let mode=active(&scene).map_or(0,|a|a.object.mode);
        if mode!=self.mode {
            self.mode=mode;
            self.gesture=None;
            self.tool=if tools::brush_operator(mode).is_some() {Tool::Brush} else {Tool::Box};
        }
        let area=scene.areas.iter().find(|area|area_matches(area));
        let modal=area.and_then(|a|a.modal.as_deref());
        if modal!=Some("ui.eyedropper_colorramp") {
            self.ramp_capture=None;
            self.ramp_readback=None;
        }
        self.modal_input=modal.is_some_and(|id|matches!(id,"view3d.fly"|"view3d.walk"|"view3d.navigate"|
            "view3d.vr_location_scouting_capture_review"|"gizmogroup.gizmo_tweak")||id.starts_with("ui.eyedropper_"));
        let mut flash=0.0;
        if let Some((transfer,received))=scene.mode_transfer {
            let event=(transfer.object,transfer.event);
            if self.transfer_event!=Some(event) {
                self.transfer_event=Some(event);
                if let Some(pivot)=transfer.pivot {self.orbit.center=Vec3::from_array(pivot);}
            }
            if transfer.duration>0.0 {
                flash=(1.0-(transfer.age+received.elapsed().as_secs_f32())/transfer.duration).clamp(0.0,1.0);
                if flash>0.0 && self.overlays.enabled {ui.ctx().request_repaint();}
            }
        } else {self.transfer_event=None;}
        let active=active(&scene);
        let available=ui.available_rect_before_wrap();
        let brush_assets=self.brush_shelf.visible(mode,cx);
        let shelf_height=brush_assets.as_ref().map_or(0.,|_|brush_shelf::HEIGHT.min((available.height()-1.).max(0.)));
        let (rect,response)=ui.allocate_exact_size((available.size()-vec2(0.,shelf_height)).max(Vec2::ZERO),Sense::click_and_drag());
        if rect.width()<1.0||rect.height()<1.0 {
            self.pending_pick=None;
            self.press_pick=None;
            return;
        }
        if let Some((bundle,selected))=brush_assets {
            let shelf_bounds=Rect::from_min_max(pos2(rect.left(),rect.bottom()),available.right_bottom());
            self.brush_shelf.draw(ui,cx,shelf_bounds,bundle,&selected);
        }
        let painter=ui.painter().with_clip_rect(rect.intersect(ui.clip_rect()));
        let area_bounds=cx.client.area_bounds().unwrap_or(available);
        let camera=self.orbit.clipped_camera(area_bounds,rect,&scene);
        if let Some(request)=&self.pending_pick {
            if let Some(result)=request.sample.take() {
                let request=self.pending_pick.take().unwrap();
                let still_current=request.revision==scene.revision && request.camera.vp==camera.vp
                    && request.camera.rect==camera.rect;
                let result=result.ok().filter(|_|still_current);
                let picked=result.as_ref().and_then(|pixel|pixel.object)
                    .and_then(|id|scene.details.iter().find(|d|d.object.id==id)).map(|d|d.object.name.as_str());
                match request.action {
                    PickAction::Select(gesture) if still_current=>{
                        gesture.commit_picked(request.camera,cx,active,result.as_ref().map(|_|picked));
                    }
                    PickAction::Eyedropper {operator,point,modifiers} if scene.areas.iter()
                        .any(|a|area_matches(a) && a.modal.as_deref()==Some(operator.as_str()))=>{
                        if let Some(pixel)=&result {
                            let mut args=json!({"ctrl":modifiers.ctrl,"shift":modifiers.shift,"alt":modifiers.alt});
                            if operator!="ui.eyedropper_id" {
                                let [r,g,b,a]=pixel.rgba.map(|c|f32::from(c)/255.0);
                                let background=self.rendered.pixel(request.camera,point).unwrap_or([f32::from(VIEW_BACKGROUND)/255.;3]);
                                let components=[r,g,b];
                                let [r,g,b]=std::array::from_fn(|i|srgb_to_linear(components[i]+background[i]*(1.0-a)));
                                args["color"]=json!([r,g,b,1.0]);
                            }
                            let phase=if operator=="ui.eyedropper_colorramp_point" {"UPDATE"} else {"CONFIRM"};
                            let mut members=modal_members(request.camera,point,phase,args);
                            if operator=="ui.eyedropper_id" && let Some(name)=picked {
                                members["sampled_id"]=json!({"$rna":format!("D.objects[{}]",json!(name))});
                            }
                            cx.client.op_in(&operator,json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",members});
                        }
                    }
                    _=>{}
                }
            } else {ui.ctx().request_repaint_after(Duration::from_millis(16));}
        }
        if matches!(self.tool,Tool::Extrude|Tool::Bevel|Tool::Inset|Tool::Loop|Tool::Knife|Tool::EdgeSlide|Tool::VertexSlide)
            && active.is_none_or(|object|object.object.kind!=1 || object.object.mode&1==0)
            || self.tool==Tool::Brush && active.and_then(|object|tools::brush_operator(object.object.mode)).is_none() {
            self.tool=Tool::Box;
            self.gesture=None;
        }
        if self.dirty_pivot {
            self.pivot=tools::pivot(&scene,active,PIVOTS[self.pivot_id]);
            self.dirty_pivot=false;
        }
        if self.press_pick.as_ref().is_some_and(|pick|!pick.matches(camera,scene.revision))
            || response.drag_started_by(PointerButton::Primary)
        {
            self.press_pick=None;
        }
        if modal.is_none() && matches!(self.tool,Tool::Select|Tool::Box) && !self.box_requested
            && scene.ready && active.is_none_or(|a|a.object.mode==0) && response.is_pointer_button_down_on()
            && let Some(point)=ui.input(|input|input.events.iter().find_map(|event|match event {
                egui::Event::PointerButton{button:PointerButton::Primary,pressed:true,pos,modifiers}
                    if !modifiers.alt && !modifiers.ctrl && rect.contains(*pos)=>Some(*pos),
                _=>None
            }))
        {
            self.press_pick=Some(PressPick {sample:Pick::new(ui.ctx(),rect,point,false),point,camera,revision:scene.revision});
        }
        if self.native_preview.as_ref().is_some_and(|preview|scene.revision>=preview.revision){self.native_preview=None;}
        if let Some(kind)=self.transform_request.take() {
            let origin=ui.ctx().pointer_hover_pos().filter(|pos|rect.contains(*pos)).unwrap_or(rect.center());
            self.gesture=None;
            match super::native_transform::Modal::new(cx.client,kind,origin,None,false,self.slide_correct_uv) {
                Ok(modal)=>self.native_transform=Some(modal),
                Err(error)=>cx.client.reports.push(("Transform".into(),Err(error))),
            }
        }
        if self.brush_preview.as_ref().is_some_and(|(revision,_)|scene.revision>=*revision) {self.brush_preview=None;}
        let had_stroke=self.native_stroke.is_some();
        if let Some(mut stroke)=self.native_stroke.take() {
            use native_stroke::Outcome;
            match stroke.step(ui.ctx()) {
                Ok(Outcome::Running)=>self.native_stroke=Some(stroke),
                Ok(Outcome::Finished(revision))=>{
                    if revision>scene.revision && let Some(preview)=stroke.preview {self.brush_preview=Some((revision,preview));}
                    cx.client.reports.push(("Brush Stroke".into(),Ok(json!(["FINISHED"]))));
                }
                Ok(Outcome::Replay)=>stroke.gesture.commit(camera,cx,active),
                Ok(Outcome::Cancelled)=>{},
                Err(error)=>cx.client.reports.push(("Brush Stroke".into(),Err(error))),
            }
        }
        let had_transform=self.native_transform.is_some();
        if let Some(mut modal)=self.native_transform.take() {
            use super::native_transform::Outcome;
            match modal.step(ui,camera) {
                Ok(Outcome::Running)=>self.native_transform=Some(modal),
                Ok(Outcome::Finished(revision))=>{
                    if revision>scene.revision {
                        self.native_preview=Some(CommittedPreview {revision,matrix:modal.matrix,mesh_positions:modal.mesh_positions});
                    }
                    cx.client.reports.push(("Transform".into(),Ok(json!(["FINISHED"]))));
                }
                Ok(Outcome::Cancelled)=>{},
                Err(error)=>cx.client.reports.push(("Transform".into(),Err(error))),
            }
        }
        // A redraw query can make the actor evaluate the whole edit mesh before the
        // authored positions have reached the viewport. Draw the confirmed edit first.
        if self.native_preview.is_some() || self.native_transform.as_ref().is_some_and(|modal|modal.confirming()) {
            cx.client.prioritize_viewport_frame();
        }
        if let Some(s)=&session {
            let (preview,mesh_positions)=if let Some(modal)=&self.native_transform {(modal.matrix,modal.mesh_positions.clone())}
                else if let Some(committed)=&self.native_preview {(committed.matrix,committed.mesh_positions.clone())}
                else {(Mat4::IDENTITY,None)};
            let preview_mode=if preview==Mat4::IDENTITY||mesh_positions.is_some(){0}
                else if scene.details.iter().any(|d|d.object.mode&1!=0){2}else{1};
            let overlays=&self.overlays;
            let plane=self.orbit.grid_plane();
            let overlay_flags=if overlays.enabled {
                u32::from(if plane!=0 {overlays.ortho_grid} else {overlays.floor}) |
                    overlays.axes.into_iter().enumerate().fold(0,|bits,(i,a)|bits|u32::from(a)<<(i+1))
            } else {0};
            let brush=self.native_stroke.as_ref().and_then(|stroke|stroke.preview.clone())
                .or_else(||self.brush_preview.as_ref().map(|(_,preview)|preview.clone()));
            let moving=response.dragged()&&modal!=Some("ui.eyedropper_colorramp")
                ||self.gesture.is_some()||had_transform||had_stroke||self.native_preview.is_some()||self.placement.active();
            let mut render_error=None;
            let mut rendered=false;
            use ba_ui_rpc::bku2::viewport::RenderMode;
            let render_mode=match self.shading {
                1 if mode&16!=0=>Some(RenderMode::TexturePaint),
                2=>Some(RenderMode::Material),
                3=>Some(RenderMode::Scene),
                _=>None,
            };
            if let Some(render_mode)=render_mode && scene.ready
                && !had_transform && (!had_stroke||render_mode==RenderMode::TexturePaint)
                && brush.is_none() && self.native_preview.is_none()
                && self.gesture.as_ref().is_none_or(|g|g.draft.is_none()) {
                // The overlays and pick buffer use the clipped window, but the
                // shading image must retain the full camera projection behind it.
                let raster_camera=self.orbit.camera(area_bounds,&scene);
                if let Some(image)=self.rendered.image(ui.ctx(),s,raster_camera,scene.revision,cx.area,
                    area_token,render_mode,moving) {
                    match image {
                        Ok(image)=>{
                            painter.image(image.texture.id(),raster_camera.rect,Rect::from_min_max(Pos2::ZERO,pos2(1.,1.)),Color32::WHITE);
                            rendered=true;
                        }
                        Err(error)=>render_error=Some(error),
                    }
                }
            }
            let python=self.python_draw.update(ui,cx,"VIEW_3D",rect,||camera.context());
            painter.add(eframe::egui_wgpu::Callback::new_paint_callback(rect,Preview { id:response.id, format:s.format, size:rect.size(),scene:scene.clone(),
                view:ViewUniform {vp:camera.vp.to_cols_array_2d(),inverse:camera.inverse.to_cols_array_2d(),preview:preview.to_cols_array_2d(),
                    eye:camera.eye.extend(if overlays.enabled {flash} else {0.0}).to_array(),
                    pixel_grid:[0.,0.,overlays.scale,overlays.subdivisions as f32],
                    flags:[self.shading,overlay_flags|if rendered {32} else {0},plane as u32,preview_mode],
                    style:[if self.xray {self.xray_alpha} else {1.0},
                        if self.xray && camera.orthographic {1.0/camera.projection.z_axis.z.abs()} else {0.0},
                        f32::from(u8::from(camera.orthographic)),0.0],
                    view_axes:[camera.view.x_axis.to_array(),camera.view.y_axis.to_array(),camera.view.z_axis.to_array()]},
                outline:overlays.enabled&&overlays.outline,wire:self.shading==0,select_mode:scene.select_mode,xray:self.xray,
                overlays:overlays.enabled,extras:overlays.enabled&&overlays.extras,face_dots:overlays.face_dots,bones:overlays.enabled&&overlays.bones,
                draft:self.gesture.as_ref().and_then(|g|g.draft.clone()),mesh_positions,brush,
                pick:self.pending_pick.as_ref().map(|p|p.sample.clone()).or_else(||self.press_pick.as_ref().map(|p|p.sample.clone())),
                color_path:self.ramp_readback.as_ref().filter(|(revision,_,_)|*revision==scene.revision).map(|(_,_,path)|path.clone()),
                python:python.clone(),
            }));
            if let Some(python)=python{python.overlay(&painter,rect,response.id,s.format);}
            if let Some(error)=render_error {
                painter.text(rect.center_bottom()-vec2(0.,9.),Align2::CENTER_BOTTOM,error,FontId::proportional(12.),Color32::LIGHT_RED);
            }
            self.extras(&painter,camera,&scene,preview);
        } else {
            painter.rect_filled(rect,0.,Color32::from_gray(VIEW_BACKGROUND));
        }
        if self.overlays.enabled&&self.overlays.text {
            let label=if self.orbit.camera {"Camera Perspective"} else if camera.orthographic {"User Orthographic"} else {"User Perspective"};
            let tools=cx.client.side_region_style("TOOLS").map_or(self.shelf,|(_,_,alpha)|alpha>0.);
            let left=if tools {64.} else {8.};
            painter.text(rect.left_top()+vec2(left,7.),Align2::LEFT_TOP,label,FontId::proportional(12.0),Color32::WHITE);
            if let Some(label)=cx.client.panel_query("view3d.scene_label",SCENE_LABEL,Value::Null,crate::client::PanelReadScope::MeshSelectionInvariant)
                .and_then(|result|result.as_ref().ok()).and_then(Value::as_str) {
                painter.text(rect.left_top()+vec2(left,24.),Align2::LEFT_TOP,label,FontId::proportional(12.0),Color32::WHITE);
            }
        }
        if let Some(error)=error {
            painter.text(rect.center(),Align2::CENTER_CENTER,error,FontId::proportional(14.),Color32::LIGHT_RED);
        } else if session.is_none() || !scene.ready {
            let text=if session.is_none() {"No session connected"} else {"Loading scene…"};
            painter.text(rect.center(),Align2::CENTER_CENTER,text,FontId::proportional(14.),Color32::LIGHT_GRAY);
        }
        if had_stroke {
            if let Some(status)=self.native_stroke.as_ref().and_then(native_stroke::Modal::status) {
                painter.text(rect.center_bottom()-vec2(0.,12.),Align2::CENTER_BOTTOM,status,FontId::proportional(13.),Color32::WHITE);
            }
            return;
        }
        if had_transform {
            if let Some(modal)=&self.native_transform {
                let text=if modal.header.is_empty(){"Transform"}else{modal.header.as_str()};
                painter.text(rect.center_bottom()-vec2(0.,10.),Align2::CENTER_BOTTOM,text,FontId::proportional(12.),Color32::WHITE);
            }
            return;
        }
        let driver_sampling=modal==Some("ui.eyedropper_driver");
        if driver_sampling {self.sidebar=true;} else {self.driver_source=None;}
        let tool_style=cx.client.side_region_style("TOOLS").unwrap_or((!self.shelf,3,f32::from(u8::from(self.shelf))));
        let side_style=cx.client.side_region_style("UI").unwrap_or((!self.sidebar,4,f32::from(u8::from(self.sidebar))));
        let tool_rect=Rect::from_min_size(rect.left_top()+vec2(4.,4.),vec2(33.,rect.height()-8.));
        let side_width=cx.client.side_region_width("UI").unwrap_or(280.);
        let side_rect=Rect::from_min_max(pos2((rect.right()-side_width).max(rect.center().x),rect.top()),rect.right_bottom());
        let bar=(tool_style.2>0.&&tool_rect.is_positive()).then(||blend_rect(tool_rect,tool_style.1,tool_style.2));
        let side=(side_style.2>0.&&side_rect.is_positive()).then(||blend_rect(side_rect,side_style.1,side_style.2));
        if let Some(bar)=bar {
            cx.register_region("TOOLS",bar);
            self.toolbar(ui,tool_rect,bar,tool_style.2,active);
        }
        if let Some(side)=side {
            cx.register_region("UI",side);
            self.side(ui,side_rect,side,side_style.2,active,&scene,cx,camera,driver_sampling);
        }
        let nav_right=side.map_or(rect.right(),|r|r.left());
        let nav=Rect::from_min_size(pos2(nav_right-79.,rect.top()+6.),vec2(75.,184.));
        if self.gizmos {self.navigation(ui,&painter,nav,rect.size());}
        let interact=response.interact_pointer_pos().or_else(||ui.ctx().pointer_hover_pos());
        let gizmos=self.gizmos;
        let unobstructed=|p:&Pos2|rect.contains(*p)&&!bar.is_some_and(|r|r.contains(*p))
            && !side.is_some_and(|r|r.contains(*p)) && (!gizmos||!nav.contains(*p));
        let pointer=interact.filter(unobstructed);
        let primary_drag=response.drag_started_by(PointerButton::Primary);
        let anchor=interact.map(|p|if primary_drag {p-response.total_drag_delta().unwrap_or(Vec2::ZERO)} else {p}).filter(unobstructed);
        let axis_frame=transform_frame(self.orientation,camera,active);
        let hit=if self.gizmos&&self.tool.transform() {self.pivot.and_then(|pivot|tools::gizmo(&painter,camera,pivot,axis_frame,self.tool,anchor))} else {None};
        if let Some(gesture)=&self.gesture {gesture.paint(&painter,camera);}
        else if let Some(pos)=pointer.filter(|_|self.box_requested) {
            let stroke=Stroke::new(1.0,Color32::from_white_alpha(128));
            painter.hline(rect.x_range(),pos.y,stroke);
            painter.vline(pos.x,rect.y_range(),stroke);
            ui.ctx().set_cursor_icon(egui::CursorIcon::Crosshair);
        }
        else if let Some(pos)=pointer.filter(|_|self.tool==Tool::Circle) {
            painter.circle_stroke(pos,self.radius,Stroke::new(1.0,Color32::WHITE));
        }
        let (modifiers,time,escape,scroll,pressure)=ui.input(|input| {
            let pressure=input.events.iter().rev().find_map(|event| match event {
                egui::Event::Touch {force,..} => *force, _=>None,
            }).unwrap_or(1.0);
            (input.modifiers,input.time,input.key_pressed(egui::Key::Escape),input.smooth_scroll_delta.y,pressure)
        });
        let cancel=escape||response.clicked_by(PointerButton::Secondary);
        let enter=ui.input(|i|i.key_pressed(egui::Key::Enter));
        if let Some(mut drag)=self.object_gizmo.take() {
            let finished=drag.step(cx,camera,&painter,interact,enter||response.drag_stopped_by(PointerButton::Primary),
                cancel,modifiers.shift);
            if !finished {self.object_gizmo=Some(drag);}
            return;
        }
        if modal==Some("gizmogroup.gizmo_tweak") {
            if cancel {modal_op(cx,"gizmogroup.gizmo_tweak",camera,interact.unwrap_or(rect.center()),"CANCEL",json!({}));}
            return;
        }
        if let Some(operator)=modal.filter(|&id|id=="ui.eyedropper_colorramp") {
            if cancel {
                self.ramp_capture=None;
                self.ramp_readback=None;
                modal_op(cx,operator,camera,pointer.unwrap_or(rect.center()),"CANCEL",json!({}));
                return;
            }
            let linear=|[r,g,b]:[f32;3]|[srgb_to_linear(r),srgb_to_linear(g),srgb_to_linear(b),1.0];
            if let Some((revision,point,path))=self.ramp_readback.take() {
                if revision==scene.revision {
                    match path.take() {
                        Some(Ok(pixels))=>{
                            let colors=pixels.into_iter().map(|[r,g,b,_]|linear([r,g,b].map(|v|f32::from(v)/255.0))).collect::<Vec<_>>();
                            modal_op(cx,operator,camera,point,"CONFIRM",json!({"colors":colors}));
                        }
                        Some(Err(()))=>{
                            cx.client.reports.push(("Color Ramp".into(),Err("Viewport pixel readback failed".into())));
                            modal_op(cx,operator,camera,point,"CANCEL",json!({}));
                        }
                        None=>{self.ramp_readback=Some((revision,point,path));}
                    }
                }
                return;
            }
            let image=(self.shading>=2).then(||self.rendered.current(camera,scene.revision)).flatten();
            let ready=image.is_some()||self.shading<2&&scene.ready&&session.is_some();
            if self.ramp_capture.as_ref().is_some_and(|capture|capture.revision!=scene.revision)||!ready {
                self.ramp_capture=None;
            }
            if ready {
                let capture=ui.input(|i| {
                    for event in &i.events {
                        let (point,release)=match *event {
                            egui::Event::PointerButton {button:PointerButton::Primary,pressed,pos,..}=>{
                                if pressed&&unobstructed(&pos) {
                                    self.ramp_capture=Some(RampCapture {revision:scene.revision,points:Vec::new()});
                                }
                                (pos,!pressed)
                            }
                            egui::Event::PointerMoved(pos)=>(pos,false),
                            _=>continue,
                        };
                        let Some(capture)=&mut self.ramp_capture else {continue;};
                        if capture.points.last()!=Some(&point) {capture.points.push(point);}
                        if release {return self.ramp_capture.take().map(|capture|(point,capture.points));}
                    }
                    None
                });
                if let Some((point,points))=capture {
                    if let Some(image)=image {
                        let mut colors=Vec::new();
                        let mut last=None;
                        for position in points {
                            last=Some(image.color_line(rect,last,position,|rgb|colors.push(linear(rgb))));
                        }
                        modal_op(cx,operator,camera,point,"CONFIRM",json!({"colors":colors}));
                    } else {
                        self.ramp_readback=Some((scene.revision,point,ColorPath::new(ui.ctx(),rect,points)));
                        ui.ctx().request_repaint();
                    }
                }
            }
            painter.text(rect.center_bottom()-vec2(0.,12.),Align2::CENTER_BOTTOM,
                if ready {"Drag across the viewport to sample the color ramp · Esc to cancel"}
                else {"Waiting for the viewport to finish drawing · Esc to cancel"},
                FontId::proportional(13.0),Color32::WHITE);
            return;
        }
        if driver_sampling {
            if cancel {modal_op(cx,"ui.eyedropper_driver",camera,pointer.unwrap_or(rect.center()),"CANCEL",json!({}));}
            painter.text(rect.center_bottom()-vec2(0.,12.),Align2::CENTER_BOTTOM,
                "Choose a source property in the Item sidebar · Esc to cancel",
                FontId::proportional(13.0),Color32::WHITE);
            return;
        }
        if let Some(operator)=modal.filter(|id|id.starts_with("ui.eyedropper_")) {
            let at=pointer.unwrap_or(rect.center());
            if cancel {
                self.pending_pick=None;
                modal_op(cx,operator,camera,at,"CANCEL",json!({}));
            } else if self.pending_pick.is_none() && operator=="ui.eyedropper_colorramp_point"
                && (enter || ui.input(|i|i.key_pressed(egui::Key::Backspace))) {
                let (phase,event)=if enter {("CONFIRM",json!({}))} else {("UPDATE",json!({"remove_last":true}))};
                modal_op(cx,operator,camera,at,phase,event);
            } else if (enter||response.clicked_by(PointerButton::Primary))&&self.pending_pick.is_none() {
                match operator {
                    "ui.eyedropper_depth"|"ui.eyedropper_bone"=>modal_op(cx,operator,camera,at,"CONFIRM",json!({})),
                    "ui.eyedropper_id"|"ui.eyedropper_color"|"ui.eyedropper_grease_pencil_color"|"ui.eyedropper_colorramp_point"=>{
                        self.pending_pick=Some(PendingPick {sample:Pick::new(ui.ctx(),rect,at,operator!="ui.eyedropper_id"),revision:scene.revision,camera,
                            action:PickAction::Eyedropper {operator:operator.to_owned(),point:at,modifiers}});
                        ui.ctx().request_repaint();
                    }
                    _=>{}
                }
            }
            return;
        }
        if let Some(operator)=self.nav_request.take() {
            let at=pointer.unwrap_or(rect.center());
            self.modal_pointer=Some(at);
            self.modal_input=true;
            modal_op(cx,operator,camera,at,"BEGIN",json!({}));
            return;
        }
        if let Some(operator)=modal.filter(|&id|id=="view3d.vr_location_scouting_capture_review") {
            let leaving=interact.is_some_and(|at|!rect.contains(at));
            let action=if cancel||leaving {Some("EXIT")} else {
                ui.input(|i| {
                    use egui::Key::{ArrowDown,ArrowUp,C,M};
                    [(ArrowUp,"PREVIOUS"),(ArrowDown,"NEXT"),(C,"ADD_CAMERA"),(M,"ADD_MARKER")]
                        .into_iter().find_map(|(key,action)|i.key_pressed(key).then_some(action))
                })
            };
            if let Some(action)=action {
                modal_op(cx,operator,camera,interact.unwrap_or(rect.center()),"UPDATE",json!({"action":action,"region_leave":leaving}));
            }
            let frame=Rect::from_center_size(rect.center(),rect.size()*0.85);
            painter.rect_stroke(frame,0.0,Stroke::new(1.0,Color32::WHITE),egui::StrokeKind::Inside);
            painter.text(frame.center_bottom()-vec2(0.,8.),Align2::CENTER_BOTTOM,
                "↑ / ↓ Previous / Next  ·  C Add Camera  ·  M Add Marker  ·  Esc Exit",
                FontId::proportional(13.0),Color32::WHITE);
            if let Some([enabled,distance,fstop])=area.and_then(|a|a.review_dof) && enabled!=0.0 {
                painter.text(frame.left_top()+vec2(8.,8.),Align2::LEFT_TOP,format!("Focus {distance:.2} m · f/{fstop:.1}"),
                    FontId::proportional(13.0),Color32::WHITE);
            }
            return;
        }
        if let Some(operator)=modal.filter(|&id|matches!(id,"view3d.fly"|"view3d.walk"|"view3d.navigate")) {
            let at=interact.or(self.modal_pointer).unwrap_or(rect.center());
            let delta=interact.zip(self.modal_pointer).map_or(Vec2::ZERO,|(next,last)|next-last);
            self.modal_pointer=Some(at);
            let phase=if cancel {"CANCEL"} else if enter||response.clicked_by(PointerButton::Primary) {"CONFIRM"} else {"UPDATE"};
            let walk=operator!="view3d.fly";
            let (motion,dt,teleport,jump)=ui.input(|i| {
                use egui::Key::*;
                let key=|positive,negative|i32::from(i.key_down(positive)) as f32-i32::from(i.key_down(negative)) as f32;
                let teleport=walk&&(i.key_pressed(Space)||i.pointer.button_pressed(PointerButton::Middle));
                ([key(D,A),if walk {key(E,F)} else {key(E,Q)},key(W,S)],i.stable_dt.min(0.1),teleport,walk&&i.key_pressed(V))
            });
            let teleporting=area.is_some_and(|a|a.teleporting);
            if phase!="UPDATE" || motion!=[0.0;3] || delta!=Vec2::ZERO || teleport || teleporting || jump {
                modal_op(cx,operator,camera,at,phase,json!({"look":[delta.x,-delta.y],"motion":motion,"time_delta":dt,
                    "shift":modifiers.shift,"alt":modifiers.alt,"teleport":teleport,"jump":jump}));
            }
            if phase=="UPDATE" && (motion!=[0.0;3]||teleporting) {ui.ctx().request_repaint_after(Duration::from_millis(16));}
            painter.text(rect.center_bottom()-vec2(0.,12.),Align2::CENTER_BOTTOM,
                if walk {"WASD to move · E/F to raise/lower · Space to teleport · Enter to confirm · Esc to cancel"}
                else {"WASD to move · E/Q to raise/lower · Enter to confirm · Esc to cancel"},
                FontId::proportional(13.0),Color32::WHITE);
            return;
        }
        if self.overlays.enabled {
            tools::paint_rulers(&painter,camera,&scene.rulers);
        }
        let add=match self.tool {Tool::Add(shape) if can_place(active)=>Some(shape),_=>None};
        if self.placement.update(ui,cx,&painter,camera,add,modal==Some(placement::OP),
            area.and_then(|a|a.placement),pointer,interact,modifiers,enter,cancel) {
            return;
        }
        if self.tool==Tool::Measure && self.gesture.is_none() && !self.knife_requested && !self.box_requested {
            let id="view3d.ruler_add";
            if self.ruler_drag || modal==Some(id) {
                let at=interact.or(self.modal_pointer).unwrap_or(rect.center());
                if cancel || enter || response.drag_stopped_by(PointerButton::Primary) {
                    modal_op(cx,id,camera,at,if cancel {"CANCEL"} else {"CONFIRM"},json!({"snap":modifiers.ctrl}));
                    self.ruler_drag=false;
                } else if self.modal_pointer!=Some(at) {
                    self.modal_pointer=Some(at);
                    modal_op(cx,id,camera,at,"UPDATE",json!({"snap":modifiers.ctrl}));
                }
            } else if (primary_drag||response.clicked_by(PointerButton::Primary)) && let Some(at)=anchor {
                let hit=tools::ruler_hit(camera,&scene.rulers,at,modifiers.shift);
                let mut event=json!({});
                if let Some((index,point))=hit {event["ruler_index"]=json!(index);event["point_index"]=json!(point);}
                if primary_drag || hit.is_some() {
                    modal_op(cx,id,camera,at,"BEGIN",event);
                    self.modal_pointer=Some(at);
                    self.ruler_drag=primary_drag;
                    if !primary_drag {modal_op(cx,id,camera,at,"CONFIRM",json!({}));}
                }
            } else if response.hovered() && ui.input(|i|i.key_pressed(egui::Key::Delete)) {
                modal_op(cx,"view3d.ruler_remove",camera,pointer.unwrap_or(rect.center()),"CONFIRM",json!({}));
            }
            return;
        }
        if escape {
            self.knife_requested=false;
            self.gesture=None;
            return;
        }
        if self.gesture.as_ref().is_some_and(|g|g.tool==Tool::Knife) {
            let (through,angle,undo,confirm)=ui.input(|i| {
                use egui::Key::{A,C,Space,Z};
                (i.key_pressed(C),i.key_pressed(A),i.modifiers.ctrl&&i.key_pressed(Z),enter||i.key_pressed(Space))
            });
            if confirm {
                let gesture=self.gesture.take().unwrap();
                gesture.commit(camera,cx,active);
            } else {
                let gesture=self.gesture.as_mut().unwrap();
                gesture.xray^=through;
                let mut changed=through||angle||gesture.modifiers!=modifiers;
                gesture.modifiers=modifiers;
                if angle {gesture.knife.angle=(gesture.knife.angle+1)%3;}
                if undo {changed|=gesture.knife.undo();}
                if response.clicked_by(PointerButton::Secondary) {changed|=gesture.knife.end(false);}
                if let Some(point)=pointer {
                    if response.double_clicked_by(PointerButton::Primary) {
                        changed|=gesture.knife.push(tools::KnifePoint::new(point,modifiers));
                        changed|=gesture.knife.end(true);
                    } else if response.clicked_by(PointerButton::Primary)||response.dragged_by(PointerButton::Primary)||
                        response.drag_stopped_by(PointerButton::Primary) {
                        changed|=gesture.knife.push(tools::KnifePoint::new(point,modifiers));
                    }
                    changed|=gesture.end!=point;
                    gesture.end=point;
                }
                if changed {
                    let tentative=pointer.filter(|_|gesture.knife.current().is_some_and(|p|!p.is_empty()))
                        .is_some_and(|p|gesture.knife.push(tools::KnifePoint::new(p,modifiers)));
                    gesture.update_draft(camera,&scene);
                    if tentative {gesture.knife.paths.last_mut().unwrap().pop();}
                    ui.ctx().request_repaint();
                }
                painter.text(rect.center_bottom()-vec2(0.,12.),Align2::CENTER_BOTTOM,
                    format!("Knife · C: Cut Through {} · A: Angle {} · Right Click: New Cut · Enter: Confirm",
                        if gesture.xray {"On"} else {"Off"},["Off","Screen","Relative"][gesture.knife.angle as usize]),
                    FontId::proportional(13.0),Color32::WHITE);
            }
            return;
        }
        if self.pointer_navigation(ui,rect.size(),unobstructed,modal.is_none()) {self.box_press=None;return;}
        if cancel {self.gesture=None;self.box_requested=false;self.box_press=None;return;}
        // egui may collapse a complete drag into one frame during a busy redraw.
        // Retain its raw press and release so the box command is still submitted.
        if (self.box_requested || self.tool==Tool::Box) && self.gesture.as_ref().is_none_or(|g|g.tool==Tool::Box) {
            let complete=ui.input(|input| {
                let mut complete=None;
                for event in &input.events {
                    match *event {
                        egui::Event::PointerButton{button:PointerButton::Primary,pressed:true,pos,modifiers}=>{
                            self.box_press=unobstructed(&pos).then_some((pos,modifiers));
                        }
                        egui::Event::PointerButton{button:PointerButton::Primary,pressed:false,pos,..}=>{
                            if let Some((start,modifiers))=self.box_press.take().filter(|(start,_)|start.distance_sq(pos)>=16.) {
                                complete=Some((start,pos,modifiers));
                            }
                        }
                        egui::Event::PointerGone|egui::Event::WindowFocused(false)=>self.box_press=None,
                        _=>{}
                    }
                }
                complete
            });
            if let Some((start,end,modifiers))=complete {
                tools::commit_box(camera,cx,start,end,modifiers,self.xray);
                self.gesture=None;
                self.box_requested=false;
                self.press_pick=None;
                return;
            }
        } else {self.box_press=None;}
        if scroll!=0.0 && pointer.is_some() && response.hovered() {
            if self.tool==Tool::Circle&&modifiers.shift {self.radius=(self.radius+scroll*0.2).max(1.0);}
            else {self.orbit.zoom(scroll);}
            ui.ctx().request_repaint();
        }
        if self.gizmos&&self.overlays.extras&&self.gesture.is_none()&&!self.knife_requested&&!self.box_requested
            && let Some(active)=active
            && let Some(drag)=object_gizmo::begin(cx,camera,&painter,active,pointer,if primary_drag {anchor} else {None}) {
            self.object_gizmo=Some(drag);
            ui.ctx().request_repaint();
            return;
        }
        let keyboard_knife=std::mem::take(&mut self.knife_requested);
        let begin=keyboard_knife||primary_drag||!self.box_requested&&response.clicked_by(PointerButton::Primary);
        let points=anchor.zip(interact).or_else(||keyboard_knife.then(||(rect.center(),rect.center())));
        if begin && let Some((start,end))=points {
            let mut tool=if keyboard_knife {Tool::Knife} else if std::mem::take(&mut self.box_requested) {Tool::Box}
                else {hit.map_or(self.tool,|g|g.operation)};
            if tool==Tool::Transform {tool=Tool::Move;}
            if tool==Tool::Box && !primary_drag {tool=Tool::Select;}
            use ba_ui_rpc::bku2::transform::Kind;
            let kind=match tool {Tool::Move=>Some(Kind::Translate),Tool::Rotate=>Some(Kind::Rotate),Tool::Scale=>Some(Kind::Resize),
                Tool::EdgeSlide=>Some(Kind::EdgeSlide),Tool::VertexSlide=>Some(Kind::VertexSlide),_=>None};
            if let Some(kind)=kind {
                if primary_drag {
                    match super::native_transform::Modal::new(cx.client,kind,start,hit.and_then(|g|g.axis),true,self.slide_correct_uv) {
                        Ok(modal)=>{self.native_transform=Some(modal);ui.ctx().request_repaint();}
                        Err(error)=>cx.client.reports.push(("Transform".into(),Err(error))),
                    }
                }
                return;
            }
            if !tool.transform()||self.pivot.is_some() {
                let cage=if matches!(tool,Tool::Extrude|Tool::Bevel|Tool::Inset|Tool::Loop) {
                    active.and_then(|d|Cage::new(d,d.edit_index()?,tool,camera,start))
                } else {None};
                let mut gesture=Gesture {tool,axis:hit.and_then(|h|h.axis),start,end,pivot:self.pivot.unwrap_or(self.orbit.center),frame:axis_frame,
                    modifiers,radius:self.radius,path:vec![(start,0.0,pressure)],knife:Default::default(),started:time,
                    snap:self.snap||modifiers.ctrl&&tool.transform(),
                    snap_element:self.snap_element,xray:self.xray,cage,draft:None};
                if tool==Tool::Brush && let Some(operator)=active.and_then(|d|tools::brush_operator(d.object.mode)) {
                    gesture.sample(end,time,pressure);
                    match native_stroke::Modal::begin(cx.client,ui.ctx(),camera,gesture,operator,response.clicked_by(PointerButton::Primary)) {
                        Ok(stroke)=>self.native_stroke=Some(stroke),
                        Err(error)=>cx.client.reports.push(("Brush Stroke".into(),Err(error))),
                    }
                    return;
                }
                if tool==Tool::Knife {
                    if !keyboard_knife {
                        gesture.knife.push(tools::KnifePoint::new(start,modifiers));
                        if primary_drag {gesture.knife.push(tools::KnifePoint::new(end,modifiers));}
                    }
                    gesture.update_draft(camera,&scene);
                    self.gesture=Some(gesture);
                    ui.ctx().request_repaint();
                    return;
                }
                if response.clicked_by(PointerButton::Primary) {
                    if tool==Tool::Select && !modifiers.ctrl && !modifiers.alt && active.is_none_or(|a|a.object.mode==0)
                        && !scene.details.is_empty() && session.is_some()
                    {
                        let sample=self.press_pick.take().filter(|pick|pick.point==end && pick.matches(camera,scene.revision))
                            .map_or_else(||Pick::new(ui.ctx(),rect,end,false),|pick|pick.sample);
                        if let Some(result)=sample.take() {
                            let picked=result.as_ref().ok().and_then(|pixel|pixel.object)
                                .and_then(|id|scene.details.iter().find(|d|d.object.id==id)).map(|d|d.object.name.as_str());
                            gesture.commit_picked(camera,cx,active,result.ok().map(|_|picked));
                        } else {
                            self.pending_pick=Some(PendingPick {sample,revision:scene.revision,camera,action:PickAction::Select(gesture)});
                            ui.ctx().request_repaint();
                        }
                    } else {gesture.commit(camera,cx,active);}
                } else {gesture.update_draft(camera,&scene);self.gesture=Some(gesture);}
            }
        }
        if let Some(gesture)=&mut self.gesture {
            if let Some(end)=response.interact_pointer_pos() {
                if gesture.sample(end,time,pressure) {gesture.update_draft(camera,&scene);}
            }
            if response.drag_stopped_by(PointerButton::Primary) {
                let gesture=self.gesture.take().unwrap();
                gesture.commit(camera,cx,active);
            }
            ui.ctx().request_repaint();
        }
    }

    fn pointer_navigation(&mut self,ui:&Ui,size:Vec2,inside:impl Fn(&Pos2)->bool,available:bool)->bool {
        if !available {
            self.navigation_drag=None;
            return false;
        }
        let mut owned=self.navigation_drag.is_some();
        let user=ui.input(|input|input.events.iter().any(|event|matches!(event,egui::Event::PointerButton{pressed:true,..})))
            .then(||crate::keymap::active_user_keymap(ui.ctx())).flatten();
        let mut redraw=false;
        ui.input(|input| {
            for event in &input.events {
                match *event {
                    egui::Event::PointerMoved(point)=>if let Some(drag)=&mut self.navigation_drag {
                        let delta=point-drag.pointer;
                        drag.pointer=point;
                        match drag.kind {
                            Navigation::Orbit=>self.orbit.orbit(delta),
                            Navigation::Pan=>self.orbit.pan(delta,size),
                            Navigation::Zoom=>self.orbit.zoom(-4.0*delta.y),
                            Navigation::Dolly=>self.orbit.dolly(delta.y),
                        }
                        redraw=true;
                    },
                    egui::Event::PointerButton { button,pressed:false,.. } if
                        self.navigation_drag.as_ref().is_some_and(|drag|drag.button==button)=>{
                        self.navigation_drag=None;
                    }
                    egui::Event::PointerButton { button,pressed:true,pos,.. } if !owned
                        && self.gesture.is_none() && !self.box_requested && inside(&pos)=>{
                        let kind=match crate::keymap::viewport_pointer_binding(user.as_deref(),event,self.tool.keymap()) {
                            Some("view3d.rotate")=>Navigation::Orbit,
                            Some("view3d.move")=>Navigation::Pan,
                            Some("view3d.zoom")=>Navigation::Zoom,
                            Some("view3d.dolly")=>Navigation::Dolly,
                            _=>continue,
                        };
                        self.press_pick=None;
                        self.navigation_drag=Some(NavigationDrag {kind,button,pointer:pos});
                        owned=true;
                    }
                    egui::Event::WindowFocused(false)|egui::Event::PointerGone=>self.navigation_drag=None,
                    _=>{}
                }
            }
        });
        if redraw {ui.ctx().request_repaint();}
        owned
    }

    fn toolbar(&mut self,ui:&mut Ui,rect:Rect,clip:Rect,alpha:f32,active:Option<&Detail>) {
        let mode=active.map_or(0,|a|a.object.mode);
        // Layout site: VIEW3D_PT_tools_active, TOOLS region of the header's area.
        let mut region=ui.new_child(UiBuilder::new().id_salt("v3d-toolbar").max_rect(rect).layout(Layout::top_down(Align::Min)));
        region.set_clip_rect(clip.intersect(ui.clip_rect()));
        region.multiply_opacity(alpha);
        region.spacing_mut().item_spacing.y=1.;
        region.spacing_mut().button_padding=vec2(2.,2.);
        let select=[Tool::Box,Tool::Circle,Tool::Lasso,Tool::Select];
        let transforms=[Tool::Move,Tool::Rotate,Tool::Scale,Tool::Transform];
        let editing=[Tool::Extrude,Tool::Inset,Tool::Bevel,Tool::Loop,Tool::Knife];
        let add=placement::Shape::ALL.map(Tool::Add);
        let mut show=|ui:&mut Ui, group:&[Tool], default:Tool| {
            let current=if group.contains(&self.tool){self.tool}else{default};
            let active=current==self.tool;
            let label=current.label();
            let button=Button::new(icons::tool(ui,current.icon(),label)).selected(active)
                .fill(if active {Color32::from_rgb(55, 91, 135)} else {Color32::from_gray(0x32)})
                .stroke(Stroke::NONE).min_size(Vec2::splat(31.)).sense(Sense::click_and_drag());
            let response=ui.add(button).on_hover_text(label);
            if group.len()==1 {
                if response.clicked() {self.tool=current;}
                return;
            }
            let corner=response.rect.right_bottom()-vec2(3.,3.);
            ui.painter().add(egui::Shape::convex_polygon(
                vec![corner,corner-vec2(5.,0.),corner-vec2(0.,5.)],
                ui.visuals().text_color(),Stroke::NONE));
            let id=response.id.with("hold");
            let time=ui.input(|i|i.time);
            let held=ui.data_mut(|data|{
                if !response.is_pointer_button_down_on() {data.remove::<f64>(id);return false;}
                let start=*data.get_temp_mut_or_insert_with(id,||time);
                time-start>=0.4
            });
            if response.is_pointer_button_down_on()&&!held {ui.ctx().request_repaint_after(Duration::from_millis(40));}
            let popup=egui::Popup::menu(&response).open_memory((held||response.secondary_clicked()).then_some(true.into()));
            if response.clicked()&&!egui::Popup::is_id_open(ui.ctx(),popup.get_id()) {self.tool=current;}
            popup.show(|ui| {
                for &tool in group {
                    if ui.selectable_label(self.tool==tool,tool.label()).clicked() {self.tool=tool;ui.close();}
                }
            });
        };
        let brush=tools::brush_operator(mode).is_some();
        if brush {show(&mut region,&[Tool::Brush],Tool::Brush);}
        if !brush || mode==256 {
            show(&mut region,&select,Tool::Box);
            show(&mut region,&[Tool::Cursor],Tool::Cursor);
        }
        if !brush || mode==2 {
            for tool in transforms {show(&mut region,&[tool],tool);}
        }
        if !brush {show(&mut region,&[Tool::Measure],Tool::Measure);}
        if can_place(active) {
            region.add_space(3.);
            show(&mut region,&add,Tool::Add(placement::Shape::Cube));
        }
        if mode==1&&active.is_some_and(|a|a.object.kind==1) {
            region.add_space(3.);
            for tool in editing {show(&mut region,&[tool],tool);}
            show(&mut region,&[Tool::EdgeSlide,Tool::VertexSlide],Tool::EdgeSlide);
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn side(&mut self,ui:&mut Ui,rect:Rect,clip:Rect,alpha:f32,active:Option<&Detail>,scene:&Scene,cx:&mut Cx<'_>,camera:Camera,driver_sampling:bool) {
        let mut region=ui.new_child(UiBuilder::new().id_salt("v3d-sidebar").max_rect(rect).layout(Layout::top_down(Align::Min)));
        region.set_clip_rect(clip.intersect(ui.clip_rect()));
        region.multiply_opacity(alpha);
        if driver_sampling {
            self.driver_source_panel(&mut region,active,scene,cx,camera);
            return;
        }
        let edit_mesh=active.filter(|a|a.object.kind==1 && a.object.mode&1!=0);
        let request=crate::layout_data::Request {
            skip:if edit_mesh.is_some(){&["VIEW3D_PT_transform"]}else{&[]},
            ..crate::layout_data::Request::region("UI")
        };
        let mut category=std::mem::take(&mut self.sidebar_tab);
        crate::layout_data::sidebar_with(&mut region,cx,request,&mut category,&["Item","Tool"],|ui,cx,tab| match tab {
            "Item"=>if let Some(object)=edit_mesh {Self::edit_mesh_panel(ui,object,scene,cx);},
            "Tool"=>self.tool_options(ui),
            _=>{}
        });
        self.sidebar_tab=category;
    }

    fn edit_mesh_panel(ui:&mut Ui,active:&Detail,scene:&Scene,cx:&mut Cx<'_>) {
        #[derive(Clone)]
        struct Stats { revision:u64, object:u64, count:u32, median:Vec3, bounds:[Vec3;2], world_bounds:[Vec3;2], edges:bool }
        let matrix=Mat4::from_cols_array(&active.object.world);
        let panel=ui.id().with("mesh-transform");
        let stats=ui.data_mut(|data| {
            let stats=data.get_temp_mut_or_insert_with(panel,||Stats {
                revision:u64::MAX,object:0,count:0,median:Vec3::ZERO,bounds:[Vec3::ZERO;2],world_bounds:[Vec3::ZERO;2],edges:false
            });
            if stats.revision==scene.revision && stats.object==active.object.id {return stats.clone();}
            let mut sum=glam::DVec3::ZERO;
            let mut count=0;
            let mut bounds=[Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY)];
            let mut world_bounds=bounds;
            for (flag,co) in active.columns[4].iter().zip(active.columns[0].as_chunks::<12>().0) {
                if flag&3!=1 {continue;}
                let pos=Vec3::from_array(co.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes));
                let world=matrix.transform_point3(pos);
                sum+=pos.as_dvec3();
                count+=1;
                bounds=[bounds[0].min(pos),bounds[1].max(pos)];
                world_bounds=[world_bounds[0].min(world),world_bounds[1].max(world)];
            }
            *stats=Stats {revision:scene.revision,object:active.object.id,count,
                median:if count==0 {Vec3::ZERO}else{(sum/f64::from(count)).as_vec3()},
                bounds,world_bounds,edges:active.columns[5].iter().any(|flag|flag&3==1)};
            stats.clone()
        });
        ui.strong("Transform");
        if stats.count==0 {ui.label("Nothing selected");return;}
        let global_id=panel.with("global");
        let mut global=ui.data(|data|data.get_temp::<bool>(global_id).unwrap_or(false));
        let median=if global {matrix.transform_point3(stats.median)} else {stats.median};
        let [min,max]=if global {stats.world_bounds}else{stats.bounds};
        let dimensions=max-min;
        ui.label(if stats.count==1 {"Vertex:"} else {"Median:"});
        let field=|ui:&mut Ui,label:&str,value:&mut f32,length:bool,dimension:bool|{
            let scratch=ui.next_auto_id().with("mesh-field-drag");
            if let Some(draft)=ui.data(|data|data.get_temp::<f32>(scratch)) {*value=draft;}
            let mut field=DragValue::new(value).prefix(format!("{label}   ")).speed(if length {0.025}else{0.01});
            if length {field=field.max_decimals(4).suffix(" m");}else{field=field.fixed_decimals(2).range(0.0..=1.0);}
            if dimension {field=field.range(0.0..=f32::MAX);}
            let response=ui.add_sized([ui.available_width(),18.],field);
            if response.dragged() {
                ui.data_mut(|data|data.insert_temp(scratch,*value));
                false
            } else {
                ui.data_mut(|data|data.remove::<f32>(scratch));
                response.drag_stopped()||response.changed()
            }
        };
        let mut new_median=median.to_array();
        for (axis,label) in ["X","Y","Z"].iter().enumerate() {
            if field(ui,label,&mut new_median[axis],true,false) {
                let delta=Vec3::from_array(new_median)-median;
                let delta=if global {delta}else{matrix.transform_vector3(delta)};
                cx.client.op("transform.translate",json!({"value":delta.to_array(),"orient_type":"GLOBAL","use_proportional_edit":false}),cx.area);
            }
        }
        if stats.count>1 {
            ui.label("Dimensions:");
            let mut new_dimensions=dimensions.to_array();
            for (axis,label) in ["X","Y","Z"].iter().enumerate() {
                ui.add_enabled_ui(dimensions[axis]>0.0,|ui| {
                    if field(ui,label,&mut new_dimensions[axis],true,true) {
                        let mut ratio=[1.;3];
                        ratio[axis]=new_dimensions[axis]/dimensions[axis];
                        cx.client.op("transform.resize",json!({"value":ratio,"orient_type":if global {"GLOBAL"}else{"LOCAL"},"use_proportional_edit":false}),cx.area);
                    }
                });
            }
        }
        ui.horizontal(|ui| {
            ui.selectable_value(&mut global,true,"Global");
            ui.selectable_value(&mut global,false,"Local");
        });
        ui.data_mut(|data|data.insert_temp(global_id,global));
        let name=&active.object.name;
        let weights=cx.client.panel_query(&format!("view3d.weights.{}",active.object.id),EDIT_WEIGHTS,json!({"name":name}),
            crate::client::PanelReadScope::Contextual)
            .and_then(|result|result.as_ref().ok()).and_then(Value::as_array)
            .map(|rows|std::array::from_fn::<_,4,_>(|i|rows.get(i).and_then(Value::as_f64).map_or(0.,|x|x as f32)));
        if let Some(mut weights)=weights {
            for (domain,header,rows,enabled) in [
                ("vertices","Vertices Data:",[("Bevel Weight","bevel_weight_vert"),("Vertex Crease","crease_vert")],true),
                ("edges","Edges Data:",[("Bevel Weight","bevel_weight_edge"),("Crease","crease_edge")],stats.edges),
            ] {
                if !enabled {continue;}
                ui.label(header);
                for (i,(label,weight)) in rows.into_iter().enumerate() {
                    let index=i+2*usize::from(domain=="edges");
                    let label=if stats.count>1 {format!("Mean {label}")}else{label.to_owned()};
                    if field(ui,&label,&mut weights[index],false,false) {
                        cx.client.perform(&label,EDIT_WEIGHT_SET,json!({"name":name,"domain":domain,"weight":weight,"value":weights[index]}));
                    }
                }
            }
        }
    }

    fn driver_source_panel(&mut self,ui:&mut Ui,active:Option<&Detail>,scene:&Scene,cx:&mut Cx<'_>,camera:Camera) {
        ui.strong("Transform");
        let current=self.driver_source.and_then(|id|scene.details.iter().find(|d|d.object.id==id)).or(active);
        ComboBox::from_label("Source Object").selected_text(current.map_or("Select Object",|d|d.object.name.as_str())).show_ui(ui,|ui| {
            for object in scene.details.iter().filter(|d|d.object.flags&VISIBLE!=0) {
                ui.selectable_value(&mut self.driver_source,Some(object.object.id),&object.object.name);
            }
        });
        let Some(target)=self.driver_source.and_then(|id|scene.details.iter().find(|d|d.object.id==id)).or(active)
            else {return;};
        let owner=format!("D.objects[{}]",json!(target.object.name));
        for (label,property) in [("Location","location"),("Rotation","rotation_euler"),("Scale","scale")] {
            ui.label(label);
            for (j,axis) in ["X","Y","Z"].into_iter().enumerate() {
                let select=ui.button(format!("Use {label} {axis}"));
                if select.clicked() {
                    let mut members=modal_members(camera,select.rect.center(),"CONFIRM",json!({}));
                    members["sampled_pointer"]=crate::client::Client::rna_path(&owner);
                    members["sampled_prop"]=json!(property);
                    members["sampled_array_index"]=json!(j);
                    cx.client.op_in("ui.eyedropper_driver",json!({}),OpContext {area:cx.area,region:"WINDOW",exec:"INVOKE_DEFAULT",members});
                }
            }
        }
    }

    /// Settings of the studio's own tools.
    fn tool_options(&mut self,ui:&mut Ui) {
        if self.tool == Tool::Circle {ui.horizontal(|ui|{ui.label("Radius");ui.add(DragValue::new(&mut self.radius).range(1.0..=f32::MAX).suffix(" px"));});}
        if matches!(self.tool,Tool::EdgeSlide|Tool::VertexSlide) {ui.checkbox(&mut self.slide_correct_uv,"Correct UVs");}
    }

    fn navigation(&mut self,ui:&mut Ui,painter:&Painter,rect:Rect,size:Vec2) {
        let origin=rect.center_top()+vec2(0.,36.);
        let rotation=self.orbit.rotation.conjugate();
        let axes=[Vec3::X,Vec3::Y,Vec3::Z];
        let mut handles:Vec<_>=(0..6).map(|i|(i,rotation*(axes[i%3]*if i<3{1.0}else{-1.0}))).collect();
        handles.sort_by(|a,b|a.1.z.total_cmp(&b.1.z));
        for (i,point) in handles {
            let at=origin+vec2(point.x,-point.y)*23.;
            let color=tools::AXIS_COLORS[i%3];
            let r=ui.interact(Rect::from_center_size(at,Vec2::splat(16.0)),ui.id().with(("orbit-axis",i)),Sense::click());
            if r.clicked() { self.orbit.axis(axes[i%3]*if i<3{1.0}else{-1.0}); }
            r.on_hover_text(["Right (+X)","Back (+Y)","Top (+Z)","Left (−X)","Front (−Y)","Bottom (−Z)"][i]);
            painter.line_segment([origin,at],Stroke::new(1.,color));
            painter.circle_filled(at,8.,if i<3{color}else{color.gamma_multiply(0.42)});
            if i<3 {painter.text(at,Align2::CENTER_CENTER,["X","Y","Z"][i],FontId::proportional(11.),Color32::BLACK);}
        }
        let pointer_delta=ui.input(|i|i.pointer.delta());
        for (i,(icon,label)) in [
            ("VIEW_ZOOM","Zoom View"),("VIEW_PAN","Pan View"),("VIEW_CAMERA","Toggle Camera View"),
            (if self.orbit.orthographic{"VIEW_PERSPECTIVE"}else{"VIEW_ORTHO"},"Toggle Perspective / Orthographic"),
        ].into_iter().enumerate() {
            let center=rect.right_top()+vec2(-15.,83.+i as f32*25.);
            let r=Rect::from_center_size(center,Vec2::splat(23.));
            let response=ui.put(r,Button::new(icons::rich(ui,icon,"")).min_size(r.size())
                .fill(Color32::from_black_alpha(65)).stroke(Stroke::NONE).corner_radius(12)
                .sense(if i<2{Sense::drag()}else{Sense::click()})).on_hover_text(label);
            match i {
                0 if response.dragged()=>self.orbit.zoom(-pointer_delta.y*4.0),
                1 if response.dragged()=>self.orbit.pan(pointer_delta,size),
                2 if response.clicked()&&self.scene.camera.is_some()=>self.orbit.camera=!self.orbit.camera,
                3 if response.clicked()=>{self.orbit.camera=false;self.orbit.orthographic=!self.orbit.orthographic;},
                _=>{},
            }
        }
    }

    fn extras(&self,painter:&Painter,camera:Camera,scene:&Scene,preview:Mat4) {
        if !self.overlays.enabled {return;}
        if self.overlays.cursor && let Some(p)=camera.project(scene.cursor) {
            let stroke=Stroke::new(1.0,Color32::WHITE);
            painter.line_segment([p-vec2(11.,0.),p+vec2(11.,0.)],stroke);
            painter.line_segment([p-vec2(0.,11.),p+vec2(0.,11.)],stroke);
            for i in 0..16 {let a=i as f32*std::f32::consts::TAU/16.;let b=(i+1) as f32*std::f32::consts::TAU/16.;
                painter.line_segment([p+vec2(a.cos(),a.sin())*7.,p+vec2(b.cos(),b.sin())*7.],Stroke::new(2.,if i%2==0{Color32::WHITE}else{Color32::RED}));}
        }
        for detail in &scene.details {
            let object=&detail.object;
            if object.flags&VISIBLE==0 {continue;}
            let selected=object.flags&SELECTED!=0;
            let origin_overlay=self.overlays.origins&&(self.overlays.origins_all||selected);
            let light_overlay=self.overlays.extras&&object.kind==10&&detail.columns[0].is_empty();
            if !origin_overlay&&!light_overlay {continue;}
            let mut origin=Vec3::from_slice(&object.world[12..15]);
            if selected&&object.mode&1==0&&preview!=Mat4::IDENTITY {origin=preview.transform_point3(origin);}
            let Some(origin)=camera.project(origin) else {continue;};
            let color=if selected {Color32::from_rgb(255,151,78)} else {Color32::LIGHT_GRAY};
            if origin_overlay {painter.circle_filled(origin,3.,color);}
            if light_overlay {
                let pen=Stroke::new(1.,color);
                painter.circle_stroke(origin,7.,pen);
                for i in 0..8 {
                    let a=i as f32*std::f32::consts::TAU/8.;
                    let d=vec2(a.cos(),a.sin());
                    painter.line_segment([origin+d*9.,origin+d*13.],pen);
                }
            }
        }
        if self.overlays.axes[2] && self.orbit.grid_plane()==2 {
            let extent = self.orbit.distance * 6.0;
            if let (Some(a),Some(b))=(camera.project(-Vec3::Z*extent),camera.project(Vec3::Z*extent)) {painter.line_segment([a,b],Stroke::new(1.,tools::AXIS_COLORS[2]));}
        }
    }
}
