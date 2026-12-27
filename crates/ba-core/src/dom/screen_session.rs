use super::{Handle, NativeEngine, Result};
use std::{collections::{HashMap, VecDeque}, sync::{Arc, Mutex, MutexGuard}, time::Instant};

#[derive(Clone, Debug)]
pub struct InfoReport {
    pub text: String,
    pub level: &'static str,
    pub selected: bool,
    pub operator: Option<(String, serde_json::Map<String, serde_json::Value>)>,
    pub script: Option<Arc<ScriptOperatorReplay>>,
}

#[derive(Debug)]
pub struct ScriptOperatorReplay {
    pub python: bool,
    pub context: serde_json::Value,
    pub arguments: serde_json::Value,
    pub records: HashMap<u64, ScriptOperatorTarget>,
}

#[derive(Debug)]
pub struct ScriptOperatorTarget {
    pub handle: Handle,
    pub id: Option<(super::Kind, String, Option<String>)>,
}

#[derive(Default)]
pub struct InfoReportState {
    pub reports: Vec<InfoReport>,
    pub revision: u64,
    pub banner: Option<(Instant, bool)>,
    pub banner_progress: Option<(f32, f32)>,
}

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum ScreenEditorRequestKind {
    Menu,
    MenuPie,
    Panel,
    Popover,
    Search,
    Url,
    Editor,
    FluidPreset,
}

#[derive(Clone, Debug, Default)]
pub enum ScreenEditorOptions {
    #[default]
    None,
    Panel { keep_open: bool, auto_keymap: bool },
    Search { initial_query: String },
    ClipboardText { text: String, primary: bool },
    Enum { owner: Handle, path: String, entries: Vec<(&'static str,i64)> },
    OperatorMenu { entries: Vec<(String,serde_json::Value)>, region: Option<Handle> },
    OperatorForm {
        title: &'static str,
        submit: &'static str,
        fields: Vec<OperatorFormField>,
        properties: serde_json::Map<String,serde_json::Value>,
        region: Option<Handle>,
        /// Asset the submitted operator must still act on.
        target: Option<Handle>,
    },
    OperatorFile {
        title: &'static str,
        properties: serde_json::Map<String,serde_json::Value>,
        region: Option<Handle>,
        target: Handle,
    },
    FluidPreset { object: Handle, name: String },
}

#[derive(Clone, Debug, serde::Serialize)]
pub struct OperatorFormField {
    pub key: &'static str,
    pub label: &'static str,
    pub choices: Vec<(String,String)>,
    pub multiline: bool,
}

/// One deferred editor action. Position, if supplied, is in window pixels.
#[derive(Clone, Debug)]
pub struct ScreenEditorRequest {
    pub kind: ScreenEditorRequestKind,
    pub name: String,
    pub position: Option<[i32; 2]>,
    pub area: Option<Handle>,
    pub options: ScreenEditorOptions,
}

#[derive(Clone, Copy)]
pub struct ScreenPlayback {
    pub scene: Handle,
    pub start_frame: i32,
    pub reverse: bool,
    pub sync: Option<bool>,
}

/// Authored view values saved when a modal gesture starts.
#[derive(Clone, Copy, Debug)]
pub struct ScreenViewStart {
    pub quat: [f32;4],
    pub offset: [f32;3],
    pub dist: f32,
    pub perspective: i64,
    pub axis: i64,
    pub roll: i64,
}

#[derive(Clone, Debug)]
pub enum ScreenSampleBinding {
    Property,
    Bone { search: Handle, target_type: Option<String> },
    Driver { component: i32, mapping: String },
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenNavigationCamera {
    pub camera: Handle,
    pub control: Handle,
    pub basis: [f32;16],
    pub previous_view: [f32;16],
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenWalkTeleport {
    pub from:[f32;3],
    pub target:[f32;3],
    pub elapsed:f32,
    pub duration:f32,
}

#[derive(Clone, Copy, Debug)]
pub struct ScreenPlacement {
    pub primitive: u8,
    pub stage: u8,
    pub origin: [f32;3],
    pub axes: [[f32;3];3],
    pub base: [f32;2],
    pub depth: f32,
    pub centered: [bool;2],
    pub fixed: [bool;2],
    pub center: [f32;3],
    pub half_extent: [f32;3],
}

#[derive(Clone,Debug,Default)]
pub struct ScreenViewItems {
    pub active:Option<String>,
    pub selected:Vec<String>,
    pub renaming:Option<String>,
    pub collapsed:HashMap<String,bool>,
}

#[derive(Clone, Debug)]
pub enum ScreenModalData {
    Radial(ScreenRadial),
    View(ScreenViewStart),
    Navigation { from: ScreenViewStart, vertical_speed: f32, camera: Option<ScreenNavigationCamera>, teleport:Option<ScreenWalkTeleport> },
    Ruler { scene: Handle, frame:i32, index: usize, point: usize, original: Option<ScreenRuler>, previous_active:Option<usize> },
    Placement(ScreenPlacement),
    CaptureReview { from:ScreenViewStart, lens:f32, lock:i64, dof:[f32;3] },
    ViewSelection { view:Handle, path:Option<String>, extend:bool, range:bool },
    Sample { target: Handle, path: String, original: serde_json::Value, binding: ScreenSampleBinding, sum: [f64;4], count: u64 },
    GreaseSample { object: Handle, mode: u8, material: u8, sum: [f64;3], count: u64 },
    RampSample { node: Handle, original: Vec<(f32,[f32;4])>, samples: Vec<[f32;4]>, applied:bool },
    Gizmo { id: String, target: Handle, path: String, original: serde_json::Value, applied:bool },
    EdgePan { enabled: bool, dwell: [f32;2], config: [f32;6] },
    Scroll { axis: usize, zone: i8, factor: f32, pixel_step: f32, thumb_span: f32 },
    Smooth2d { from: [f32;4], to: [f32;4], duration: f32, elapsed: f32 },
    Smooth3d { from: ScreenViewStart, to: ScreenViewStart, duration: f32, elapsed: f32 },
}

/// Project a visible interval onto an inclusive View2D scrollbar track.
pub fn scrollbar_thumb([lo,hi]:[f32;2],visible:[f32;2],total:[f32;2],minimum:f32)->[f32;2] {
    let span=(hi-lo).max(0.);
    let total_span=if total[1]==total[0]{1.}else{total[1]-total[0]};
    let [a,b]=visible.map(|v|(lo+(v-total[0])/total_span*span).trunc().clamp(lo,hi));
    let mut a=a.min(b);
    let minimum=minimum.min(span);
    let b=if b-a<minimum {
        let end=(a+minimum).clamp(lo+minimum,hi);
        a=a.min(hi-minimum);
        end
    }else{b};
    [a,b]
}

#[derive(Clone, Debug)]
pub struct ScreenRadial {
    pub target: Handle,
    pub path: String,
    pub initial: serde_json::Value,
    pub current: f64,
    pub center: [f64; 2],
    pub previous: [f64; 2],
    pub precision_anchor: Option<[f64; 2]>,
    pub zoom: [f64; 2],
    pub scale: f64,
    pub range: [f64; 2],
    pub subtype: u8,
    pub initial_event: String,
    pub release_confirm: bool,
    pub shifting: bool,
    pub snapping: bool,
    pub numeric: String,
}

#[derive(Clone, Debug)]
pub struct ScreenModal {
    pub operator: &'static str,
    pub initial_pixel: [f32;2],
    pub pixel: [f32;2],
    pub data: ScreenModalData,
}

#[derive(Clone, Copy, Debug, PartialEq)]
pub struct ScreenRuler {
    pub points: [[f32;3];3],
    pub is_angle: bool,
    pub active: bool,
}

#[derive(Clone, Default)]
pub(super) struct ScreenSession {
    attached: bool,
    requests: Arc<VecDeque<ScreenEditorRequest>>,
    playback: Arc<HashMap<Handle, ScreenPlayback>>,
    modal: Arc<HashMap<Handle, ScreenModal>>,
    rulers: Arc<HashMap<(Handle,i32),Vec<ScreenRuler>>>,
    gizmos: Arc<HashMap<Handle,Vec<String>>>,
    bone_menus: Arc<HashMap<Handle,Vec<(String,Handle)>>>,
    region_search: Arc<HashMap<Handle,String>>,
    panel_categories: Arc<HashMap<Handle, Vec<String>>>,
    widget_focus: Arc<HashMap<Handle,(Handle,&'static str)>>,
    view_items: Arc<HashMap<Handle,ScreenViewItems>>,
    info_reports: Arc<Mutex<InfoReportState>>,
    debug_value: i32,
    last_autosave_tick: Option<Instant>,
}

impl NativeEngine {
    /// Register an editor consumer before running any operator that needs a UI.
    pub fn set_screen_editor_attached(&mut self, attached: bool) {
        let screen = &mut self.editor_clipboard.screen;
        screen.attached = attached;
        if !attached { screen.requests = Arc::default(); }
    }

    /// Queues a request only when there is a desktop session to receive it.
    pub fn request_screen_editor(&mut self, request: ScreenEditorRequest) -> bool {
        let screen = &mut self.editor_clipboard.screen;
        if !screen.attached { return false; }
        Arc::make_mut(&mut screen.requests).push_back(request);
        true
    }

    /// Remove the oldest outstanding request after an operator call returns.
    pub fn take_screen_editor_request(&mut self) -> Option<ScreenEditorRequest> {
        Arc::make_mut(&mut self.editor_clipboard.screen.requests).pop_front()
    }

    pub fn screen_editor_attached(&self) -> bool {
        self.editor_clipboard.screen.attached
    }

    pub fn screen_modal(&self, region: Handle) -> Option<&ScreenModal> {
        self.editor_clipboard.screen.modal.get(&region)
    }

    pub fn screen_set_modal(&mut self, region: Handle, state: Option<ScreenModal>) {
        let modal=Arc::make_mut(&mut self.editor_clipboard.screen.modal);
        if let Some(state)=state {modal.insert(region,state);}else{modal.remove(&region);}
    }

    pub fn screen_selected_gizmos(&self, region: Handle) -> &[String] {
        self.editor_clipboard.screen.gizmos.get(&region).map_or(&[],Vec::as_slice)
    }

    pub fn screen_select_gizmo(&mut self, region: Handle, id: &str, extend:bool,deselect:bool,toggle:bool) {
        let map=Arc::make_mut(&mut self.editor_clipboard.screen.gizmos);
        let items=map.entry(region).or_default();
        if !extend&&!deselect&&!toggle {items.clear();}
        let before=items.iter().position(|item|item==id);
        if deselect||toggle&&before.is_some() {
            if let Some(index)=before {items.remove(index);}
        }else if before.is_none() {items.push(id.to_owned());}
        if items.is_empty() {map.remove(&region);}
    }

    pub fn screen_set_bone_menu(&mut self, region:Handle, candidates:Vec<(String,Handle)>) {
        let menus=Arc::make_mut(&mut self.editor_clipboard.screen.bone_menus);
        if candidates.is_empty() { menus.remove(&region); } else { menus.insert(region,candidates); }
    }

    pub fn screen_take_bone_menu(&mut self, region:Handle, key:&str)->Option<Handle> {
        Arc::make_mut(&mut self.editor_clipboard.screen.bone_menus).remove(&region)?
            .into_iter().find_map(|(name,h)|(name==key).then_some(h))
    }

    /// Categories from the region's last panel layout, not the saved MRU.
    pub fn screen_panel_categories(&self, region: Handle) -> Option<&[String]> {
        self.editor_clipboard.screen.panel_categories.get(&region).map(Vec::as_slice)
    }

    pub fn screen_set_panel_categories(&mut self, region: Handle, categories: Vec<String>) {
        if self.screen_panel_categories(region) != Some(categories.as_slice()) {
            Arc::make_mut(&mut self.editor_clipboard.screen.panel_categories).insert(region, categories);
        }
    }

    pub fn screen_region_search(&self, region:Handle)->&str {
        self.editor_clipboard.screen.region_search.get(&region).map_or("",String::as_str)
    }

    pub fn screen_set_region_search(&mut self, region:Handle, search:String) {
        let states=Arc::make_mut(&mut self.editor_clipboard.screen.region_search);
        if search.is_empty() {states.remove(&region);}else{states.insert(region,search);}
    }

    pub fn screen_focus_widget(&mut self,region:Handle,field:Option<(Handle,&'static str)>) {
        let fields=Arc::make_mut(&mut self.editor_clipboard.screen.widget_focus);
        if let Some(field)=field {fields.insert(region,field);}else{fields.remove(&region);}
    }

    pub fn screen_view_items(&self,view:Handle)->Option<&ScreenViewItems> {
        self.editor_clipboard.screen.view_items.get(&view)
    }

    pub fn screen_edit_view_items(&mut self,view:Handle,edit:impl FnOnce(&mut ScreenViewItems)) {
        edit(Arc::make_mut(&mut self.editor_clipboard.screen.view_items).entry(view).or_default());
    }

    pub fn screen_focused_widget(&self,region:Handle)->Option<(Handle,&'static str)> {
        self.editor_clipboard.screen.widget_focus.get(&region).copied()
    }

    pub fn screen_rulers(&self, scene: Handle) -> std::borrow::Cow<'_,[ScreenRuler]> {
        let frame=self.value(scene).ok().map_or(0,|v|v.int("r.cfra") as i32);
        self.screen_frame_rulers(scene,frame)
    }

    pub fn screen_frame_rulers(&self,scene:Handle,frame:i32)->std::borrow::Cow<'_,[ScreenRuler]> {
        if let Some(rulers)=self.editor_clipboard.screen.rulers.get(&(scene,frame)) {
            std::borrow::Cow::Borrowed(rulers)
        }else{
            std::borrow::Cow::Owned(self.annotation_rulers(scene,frame))
        }
    }

    pub fn screen_edit_rulers(&mut self,scene:Handle,frame:i32,edit: impl FnOnce(&mut Vec<ScreenRuler>)) {
        let key=(scene,frame);
        let preload=(!self.editor_clipboard.screen.rulers.contains_key(&key)).then(||self.annotation_rulers(scene,frame));
        edit(Arc::make_mut(&mut self.editor_clipboard.screen.rulers).entry(key).or_insert_with(||preload.unwrap_or_default()));
    }

    pub fn screen_save_rulers(&mut self,scene:Handle,frame:i32)->Result<()> {
        let states=self.editor_clipboard.screen.rulers.clone();
        let Some(rulers)=states.get(&(scene,frame)) else {return Ok(());};
        self.annotation_save_rulers(scene,frame,rulers)
    }
    /// Reports belong to the window session and are not rewound by document undo.
    pub fn info_reports(&self) -> MutexGuard<'_, InfoReportState> {
        self.editor_clipboard.screen.info_reports.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn record_info_report(&self, text: String, level: &'static str, operator: Option<(String, serde_json::Map<String, serde_json::Value>)>) {
        let mut state = self.info_reports();
        if level != "OPERATOR" {
            state.banner = Some((Instant::now(), level == "ERROR"));
            state.banner_progress = Some((1.0, 0.0));
        }
        state.reports.push(InfoReport { text, level, selected: false, operator, script: None });
        state.revision = state.revision.wrapping_add(1);
    }

    pub fn resolve_script_operator_id(&self,kind:super::Kind,name:&str,library:Option<&str>) -> Option<Handle> {
        self.document().ids(kind.code()).find(|v|v.id_name()==name
            && v.follow("id.lib").map(|lib|lib.string("filepath"))==library)
            .and_then(|v|self.handle(super::Key::id(v.old())).ok())
    }

    pub fn record_script_operator(
        &self, id: String, arguments: serde_json::Map<String, serde_json::Value>, replay: Arc<ScriptOperatorReplay>,
    ) {
        let mut state=self.info_reports();
        let text=format!("bpy.ops.{id}({})",serde_json::Value::Object(arguments.clone()));
        state.reports.push(InfoReport {text,level:"OPERATOR",selected:false,operator:Some((id,arguments)),script:Some(replay)});
        state.revision=state.revision.wrapping_add(1);
    }

    pub fn screen_autosave_due(&mut self) -> super::Result<bool> {
        let interval = self.with_user_preferences(|u| {
            let root=u.root();
            Ok((u.int(root,"flag").unwrap_or(1)&1!=0)
                .then(||std::time::Duration::from_secs(60*u.int(root,"savetime").unwrap_or(2).clamp(1,60) as u64)))
        })?;
        let stamp = &mut self.editor_clipboard.screen.last_autosave_tick;
        let Some(interval) = interval else { *stamp=None; return Ok(false); };
        let now=Instant::now();
        let Some(previous) = *stamp else { *stamp=Some(now); return Ok(false); };
        if now.duration_since(previous) < interval { return Ok(false); }
        *stamp=Some(now);
        Ok(true)
    }

    pub fn screen_debug_value(&self) -> i32 { self.editor_clipboard.screen.debug_value }
    pub fn screen_set_debug_value(&mut self, value: i32) { self.editor_clipboard.screen.debug_value = value; }

    pub fn screen_playback(&self, screen: Handle) -> Option<ScreenPlayback> {
        self.editor_clipboard.screen.playback.get(&screen).copied()
    }

    pub fn screen_set_playback(&mut self, screen: Handle, playback: Option<ScreenPlayback>) {
        let timers = Arc::make_mut(&mut self.editor_clipboard.screen.playback);
        if let Some(playback) = playback { timers.insert(screen, playback); }
        else { timers.remove(&screen); }
    }
}
