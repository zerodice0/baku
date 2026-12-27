mod capture;
mod dialog;
pub(crate) mod driver;
mod layout;
pub(crate) mod menus;
mod pie;
mod redraw;
mod splash;

use crate::backend::Daemon;
use crate::client::{Client, EditorRequest, OpContext, PanelReadScope, SideRegionLayout};
use crate::editor::{Cx, Editor, Space};
use crate::{editors,keymap,theme};
use crate::editor::HostRequest;
use crate::layout_data::pie::Pick;
use base64::{Engine,engine::general_purpose::STANDARD};
use dialog::{Dialog,Mode};
use egui::{Align,Align2,Button,Color32,Context,CursorIcon,Event,FontId,Id,Key,Layout,Modal,
    Panel,PointerButton,Pos2,Rect,Sense,Stroke,Ui,UiBuilder,ViewportCommand, pos2, vec2};
use layout::{Projection,Seam,Snapshot};
use serde_json::{Value,json};
use std::{collections::{HashMap,VecDeque},path::PathBuf,sync::Arc,time::{Duration,Instant}};

const KEY:&str="studio.screen";
const SEARCH_POLL:&str=r#"
const w=C.window,a=w?.screen?.areas[params.area],r=a?.regions.find(r=>r.type==='WINDOW');
const over={};if(w)over.window=w;if(a)over.area=a;if(r)over.region=r;
return C.temp_override(over,()=>params.ids.filter(id=>{
    const [module,name]=id.split('.');
    try {return bpy.ops[module][name].poll();} catch (_) { return false; }
}));"#;
#[derive(Clone)]
struct Action {
    id:String, args:Value, area:usize, region:&'static str, exec:&'static str, members:Value,
}
impl Action {
    fn new(id:&str,args:Value,area:usize,exec:&'static str)->Self {
        Self{id:id.to_owned(),args,area,region:"WINDOW",exec,members:Value::Null}
    }
}

struct Pane { space:Space,editor:Box<dyn Editor>,regions:Vec<(&'static str,Rect)> }
struct Search {
    query:String, row:usize, focus:bool, developer:bool,
    results:Vec<(Action,String)>, matches:Vec<usize>,
    available:Option<std::collections::HashSet<String>>, params:Value, at:Pos2,
}
impl Search {
    fn filter(&mut self) {
        let q=self.query.to_ascii_lowercase();
        let terms:Vec<_>=q.split_whitespace().collect();
        self.matches.clear();
        let Some(available)=&self.available else {return;};
        self.matches.extend(self.results.iter().enumerate().filter_map(|(i,(action,label))| {
            if !available.contains(&action.id) {return None;}
            let name=label.to_ascii_lowercase();
            terms.iter().all(|term|action.id.contains(term)||name.contains(term)).then_some(i)
        }));
        self.matches.sort_by_key(|&i|{
            let full=&self.results[i].1;
            let name=full.rsplit_once(" › ").map_or(full.as_str(),|(_,name)|name);
            (!name.to_ascii_lowercase().starts_with(&q),i)
        });
        self.row=0;
    }
}
struct Popup { name:String,kind:String,area:usize,at:Option<Pos2>,data:Value }
/// The last operator, the arguments being adjusted and the layout last shown for them.
struct Redo { original:Action, change:Action, baseline:Value, shown:crate::layout_data::Shown }
struct FluidPreset { name:String, object:u64, area:usize, focus:bool }
#[derive(Clone,Copy)]
struct PointerPress { area:usize, position:Pos2, dragged:bool }

#[derive(Clone,Copy)]
struct KeyGesture { stroke:keymap::Stroke, area:usize, position:Pos2, drag:bool, click:bool }

struct SmoothScroll {timer:u64,interval:Duration,next:Instant,pending:Option<u64>}
enum RegionBlend { Transition{start:Instant,hide:bool}, Sample(f32) }
impl RegionBlend {
    fn alpha(&self,now:Instant)->f32{
        match *self{
            Self::Sample(alpha)=>alpha,
            Self::Transition{start,hide}=>{
                let step=now.duration_since(start).as_secs_f32()/0.22;
                let alpha=(if hide{0.9-1./60.-step}else{step}).clamp(0.,1.);
                alpha*(2.-alpha)
            }
        }
    }
}
struct Radial {area:u64,args:Value,anchor:Pos2,path:String,value:f64,last:Option<([i32;2],bool,bool)>,
    pending:Option<u64>,ending:Option<&'static str>}

#[derive(Clone,Copy,PartialEq)]
struct AudioSchedule {scene:u64,area:u64,fps:f64,range:[i32;2],reverse:bool}
struct AudioClock {
    schedule:AudioSchedule,
    observed_frame:i32,
    submitted_frame:Option<i32>,
}

#[derive(Default)]
struct WindowUi {
    screen: Snapshot,
    screen_serial:u64,
    panes:HashMap<String,Vec<Pane>>,
    projection:Option<Projection>,
    seams:Vec<Seam>,
    active_area:usize,
    popup:Option<Popup>,
    search:Option<Search>,
    file:Option<Dialog>,
    waiting_dialogs:VecDeque<EditorRequest>,
    redo:Option<Redo>,
    capture:Option<capture::Capture>,
    transform:Option<keymap::Transform>,
    held:&'static str,
    fluid_preset:Option<FluidPreset>,
    pointer_presses:[Option<PointerPress>;5],
    key_gesture:Option<KeyGesture>,
}


pub(crate) struct Studio {
    client:Client,
    input:crate::native_input::NativeInput,
    driver:Option<driver::Driver>,
    appearance:theme::Appearance,
    blends:HashMap<u64,RegionBlend>,
    redraw_timers:HashMap<Option<u64>,redraw::Timer>,
    timed_area:Duration,
    user_keys:Arc<keymap::UserKeymap>,
    prefs_revision:Option<u64>,
    keys_revision:Option<u64>,
    language_revision:Option<u64>,
    revisions:Option<crate::revisions::Subscription>,
    viewport_wake:Option<std::sync::Arc<egui::Context>>,
    root:PathBuf,
    session:String,
    gpu:Option<eframe::wgpu::TextureFormat>,
    screen:Snapshot,
    screen_serial:u64,
    panes:HashMap<String,Vec<Pane>>,
    projection:Option<Projection>,
    seams:Vec<Seam>,
    active_area:usize,
    observed_reports:usize,
    pending_ops:HashMap<u64,Action>,
    last_operator:Option<Action>,
    last_revision:u64,
    status:String,
    status_error:bool,
    startup_splash:bool,
    quick_setup:bool,
    splash:bool,
    popup:Option<Popup>,
    search:Option<Search>,
    file:Option<Dialog>,
    waiting_dialogs:VecDeque<EditorRequest>,
    redo:Option<Redo>,
    root_window:Option<u64>,
    closing_root:bool,
    windows_serial:u64,
    windows:Vec<layout::WindowRecord>,
    windows_ui:HashMap<u64,WindowUi>,
    pointer_presses:[Option<PointerPress>;5],
    key_gesture:Option<KeyGesture>,
    fluid_preset:Option<FluidPreset>,
    capture:Option<capture::Capture>,
    transform:Option<keymap::Transform>,
    held:&'static str,
    recent:Arc<Vec<String>>,
    paused_by_error:bool,
    next_frame:Option<Instant>,
    playback_owner:Option<Option<u64>>,
    audio:crate::timeline::audio::Playback,
    audio_clock:Option<AudioClock>,
    next_job_update:Option<Instant>,
    scroll:HashMap<(Option<u64>,u64),SmoothScroll>,
    radial:HashMap<Option<u64>,Radial>,
    autosave:Option<(u64,Instant)>,
}

impl Studio {
    pub(super) fn new(cc:&eframe::CreationContext<'_>,name:String,root:PathBuf,daemon:Daemon,
        input:crate::native_input::NativeInput,driver:Option<driver::Driver>)->Self {
        if let Some(state)=&cc.wgpu_render_state {
            if crate::view3d::perf_enabled() {
                let adapter=state.adapter.get_info();
                eprintln!("BA_STUDIO_ADAPTER backend={:?} device={}",adapter.backend,adapter.name);
            }
            cc.egui_ctx.data_mut(|d|d.insert_temp(egui::Id::new("studio-gpu-format"),state.target_format));
        }
        theme::apply(&cc.egui_ctx);
        let wake=cc.egui_ctx.clone();let mut client=Client::new(daemon,move||wake.request_repaint());
        input.start_ndof(cc.egui_ctx.clone());
        client.sync();
        Self{client,input,driver,appearance:theme::Appearance::default(),user_keys:Arc::new(keymap::UserKeymap::default()),
            prefs_revision:None,keys_revision:None,language_revision:None,
            blends:HashMap::new(),redraw_timers:HashMap::new(),timed_area:Duration::ZERO,
            revisions:None,viewport_wake:None,root,session:name,gpu:cc.wgpu_render_state.as_ref().map(|state|state.target_format),
            screen:Snapshot{statusbar:true,..Default::default()},screen_serial:0,panes:HashMap::new(),projection:None,seams:Vec::new(),
            active_area:0,observed_reports:0,pending_ops:HashMap::new(),last_operator:None,last_revision:0,
            status:"Connecting to session…".into(),status_error:false,startup_splash:true,
            quick_setup:!ba_protocol::platform::config_dir().join("userpref.blend").is_file(),
            splash:false,popup:None,search:None,file:None,
            waiting_dialogs:VecDeque::new(),redo:None,root_window:None,closing_root:false,windows_serial:0,windows:Vec::new(),
            windows_ui:HashMap::new(),pointer_presses:[None;5],key_gesture:None,fluid_preset:None,capture:None,transform:None,held:"",recent:Default::default(),
            paused_by_error:false,next_frame:None,playback_owner:None,audio:Default::default(),
            audio_clock:None,next_job_update:None,scroll:HashMap::new(),radial:HashMap::new(),autosave:None}
    }

    fn status(&mut self,text:impl Into<String>,error:bool) {self.status=text.into();self.status_error=error;}

    fn live_preferences(&mut self,ctx:&Context) {
        let Some(Ok(revisions))=self.client.panel_query("studio.settings.revisions",
            "const p=C.preferences;return [p._studio_preferences_revision,p._studio_translation_revision];",Value::Null,
            PanelReadScope::SelectionInvariant)
        else{return;};
        let (prefs,lang)=(revisions[0].as_u64(),revisions[1].as_u64());
        if let Some(revision)=prefs {
            if self.prefs_revision!=Some(revision)
                && let Some(Ok(value))=self.client.query_epoch("studio.settings.appearance","return C.preferences._studio_appearance",revision) {
                self.appearance=theme::Appearance::read(value);
                self.appearance.install(ctx);
                self.prefs_revision=Some(revision);
            }
            if self.keys_revision!=Some(revision)
                && let Some(Ok(value))=self.client.query_epoch("studio.settings.keymaps",
                    "return [C.window_manager.keyconfigs._studio_overrides,C.preferences.inputs.invert_zoom_wheel]",revision) {
                self.user_keys=Arc::new(keymap::UserKeymap::new(value[0].clone(),value[1]==true));
                keymap::install(ctx,self.user_keys.clone());
                self.keys_revision=Some(revision);
            }
        }
        if let Some(revision)=lang
            && self.language_revision!=Some(revision)
            && let Some(Ok(value))=self.client.query_epoch("studio.settings.language","return C.preferences._studio_translation",revision) {
            theme::Translations::install(ctx,value);
            self.language_revision=Some(revision);
        }
    }

    fn ingest(&mut self,ctx:&Context) {
        self.client.poll();
        if let Some(socket)=self.client.take_socket() {
            self.session.clone_from(&socket.session);
            match crate::revisions::Subscription::open(&socket,self.client.revision(),ctx.clone()) {
                Ok(subscription)=>self.revisions=Some(subscription),
                Err(error)=>{
                    self.revisions=None;
                    self.client.transport_lost(format!("Scene revision subscription: {error}"));
                }
            }
            if let Some(format)=self.gpu {
                self.viewport_wake=Some(crate::view3d::configure(ctx,format,socket.path,socket.token,socket.session));
            }
            self.stop_playback();
            self.screen_serial=0;
            self.root_window=None;
            self.windows_serial=0;
            self.windows.clear();
            self.windows_ui.clear();
            self.panes.clear();self.seams.clear();self.transform=None;self.last_operator=None;self.redo=None;self.capture=None;
            self.file=None;self.waiting_dialogs.clear();self.popup=None;self.search=None;self.fluid_preset=None;
            self.scroll.clear();self.radial.clear();self.blends.clear();self.redraw_timers.clear();self.autosave=None;
            self.prefs_revision=None;self.keys_revision=None;self.language_revision=None;
            self.client.set_python_draw_spaces(Vec::new());
            self.status("Connected",false);
        }
        if let Some(subscription)=&self.revisions {
            self.client.observe_revision(subscription.revision());
            if let Some(error)=subscription.take_error() {
                self.client.transport_lost(error);
                self.revisions=None;
            }
        }
        if self.client.is_disconnected(){self.stop_playback();self.redraw_timers.clear();}
        while self.observed_reports<self.client.reports.len() {
            let n=self.observed_reports;self.observed_reports+=1;
            let report=self.client.take_report_id(n);
            if let Some((serial,_))=report {
                let result=&self.client.reports[n].1;
                if let Some(driver)=&mut self.driver {driver.report(serial,result);}
                let running=result.as_ref().ok().and_then(|v|v["status"].as_array()).is_some_and(|s|s.iter().any(|v|v=="RUNNING_MODAL"));
                if let Some(timer)=self.redraw_timers.values_mut().find(|timer|timer.pending==Some(serial)){
                    timer.pending=None;
                    timer.failure=result.as_ref().err().cloned();
                    continue;
                }
                if let Some(id)=self.scroll.iter().find_map(|(id,t)|(t.pending==Some(serial)).then_some(*id)) {
                    if running {self.scroll.get_mut(&id).unwrap().pending=None;}else{self.scroll.remove(&id);}
                    if result.is_ok(){continue;}
                }
                if let Some(owner)=self.radial.iter().find_map(|(owner,r)|(r.pending==Some(serial)).then_some(*owner)) {
                    if running {self.radial.get_mut(&owner).unwrap().pending=None;}else{self.radial.remove(&owner);}
                    if result.is_ok(){continue;}
                }
            }
            let (mut pending,revision)=report.map_or((None,0),|(serial,revision)|(self.pending_ops.remove(&serial),revision));
            let (reported,result)=&self.client.reports[n];
            let value=result.as_ref().ok();
            let id=value.and_then(|v|v["operator"].as_str()).unwrap_or(reported);
            if let Some(action)=&mut pending && action.id!=id {
                action.id=id.to_owned();
                action.args=value.map_or(Value::Null,|v|v["args"].clone());
            }
            let error=result.as_ref().err().cloned();
            let label=menus::operator_title(id);
            let status=value.and_then(|v|v.as_array().or_else(||v["status"].as_array()));
            let finished=status.is_some_and(|status|status.iter().any(|s|s=="FINISHED"));
            let cancelled=status.is_some_and(|status|status.iter().any(|s|s=="CANCELLED"));
            let refresh=id.starts_with("screen.")||id.starts_with("workspace.")||id.starts_with("wm.");
            let playback=id=="Playback";
            let saves_preferences=matches!(id,"wm.save_userpref"|"preferences.copy_prev");
            let adjustable=value.and_then(|v|v["history"].as_bool()).unwrap_or(false);
            if pending.is_none()&&adjustable&&finished&&let Some(value)=value {
                let context=&value["context"];
                let mut action=Action::new(id,value["args"].clone(),context["area"].as_u64().unwrap_or(0) as usize,"EXEC_DEFAULT");
                action.region=match context["region"].as_str() {
                    Some("CHANNELS")=>"CHANNELS",Some("HEADER")=>"HEADER",Some("UI")=>"UI",
                    Some("PREVIEW")=>"PREVIEW",Some("TOOLS")=>"TOOLS",_=>"WINDOW",
                };
                action.members=context["members"].clone();
                pending=Some(action);
            }
            if id=="screen.animation_play"&&finished {self.paused_by_error=false;}
            if refresh {self.client.invalidate(KEY);}
            if let Some(error)=error {
                if playback{self.paused_by_error=true;}
                self.status(error,true);
            } else if finished {
                if saves_preferences {
                    self.quick_setup=false;
                    self.splash=false;
                }
                if let Some(action)=pending {
                    match action.id.as_str() {
                        "wm.open_mainfile"=>{
                            if let Some(path)=action.args["filepath"].as_str(){
                                let recent=Arc::make_mut(&mut self.recent);recent.retain(|item|item!=path);recent.insert(0,path.to_owned());
                            }
                        }
                        "screen.animation_play"|"screen.animation_cancel"|"screen.animation_pause"=>{
                            self.paused_by_error=false;
                        }
                        _ if adjustable=>{
                            self.last_operator=Some(action);self.last_revision=revision;
                        }
                        _=>{}
                    }
                }
                self.status(label,false);
            } else if cancelled {
                self.status(format!("{label}: cancelled"),false);
            }
        }
        self.client.scope(None);
        self.live_preferences(ctx);
        if let Some((serial,Ok(value)))=self.client.query_serial("studio.windows",layout::WINDOWS,Value::Null)
            && serial!=self.windows_serial
            && let Ok(windows)=layout::Windows::deserialize(value)
        {
            self.windows_serial=serial;
            if self.root_window.is_none_or(|id|!windows.windows.iter().any(|window|window.id==id)) {
                self.root_window=windows.active.or_else(||windows.windows.first().map(|window|window.id));
                self.screen_serial=0;
                self.panes.clear();
            }
            self.windows=windows.windows;
            if self.playback_owner.flatten().is_some_and(|id|!self.windows.iter().any(|window|window.id==id)) {
                self.stop_playback();
            }
            self.windows_ui.retain(|id,_|self.windows.iter().any(|window|window.id==*id));
            let active=|id:Option<u64>|id.is_none_or(|id|self.windows.iter().any(|window|window.id==id));
            self.scroll.retain(|(window,_),_|active(*window));
            self.radial.retain(|window,_|active(*window));
            self.redraw_timers.retain(|window,_|active(*window));
            self.client.retain_windows(|id|self.windows.iter().any(|window|window.id==id));
            crate::view3d::retain_windows(ctx,|id|self.windows.iter().any(|window|window.id==id));
        }
        self.client.scope(self.root_window);
        self.ingest_window(ctx);
    }

    fn ingest_window(&mut self,ctx:&Context) {
        if let Some((serial,result))=self.client.panel_query_serial(KEY,layout::SCREEN,Value::Null,PanelReadScope::Contextual)
            && serial!=self.screen_serial {
            self.screen_serial=serial;
            match result.as_ref().map_err(Clone::clone).and_then(|v|Snapshot::deserialize(v).map_err(|e|e.to_string())) {
                Ok(mut screen)=>{
                    self.client.set_python_draw_spaces(std::mem::take(&mut screen.python_draw_spaces));
                    if self.startup_splash && !screen.screen.is_empty() {
                        self.startup_splash=false;
                        self.splash=screen.show_splash && screen.filepath.is_empty() && !screen.dirty;
                        if self.status=="Connected" {self.status("",false);}
                    }
                    let reopened=self.screen.file_generation!=screen.file_generation;
                    let changed=reopened||self.screen.screen!=screen.screen||self.screen.workspace!=screen.workspace;
                    let geometry_changed=changed||!self.screen.areas.iter().map(|a|a.raw_rect()).eq(screen.areas.iter().map(|a|a.raw_rect()));
                    if reopened {
                        self.panes.clear();
                        self.projection=None;
                        self.blends.clear();
                        self.pointer_presses=[None;5];
                        self.key_gesture=None;
                        self.last_operator=None;
                    }
                    if !changed {
                        let now=Instant::now();
                        for (old,new) in self.screen.areas.iter().zip(&screen.areas).filter(|(a,b)|a.id==b.id){
                            for (old,new) in old.regions.iter().zip(&new.regions) {
                                if old.id==new.id&&old.hidden!=new.hidden&&matches!(new.kind.as_str(),"UI"|"TOOLS"){
                                    self.blends.insert(new.id,RegionBlend::Transition{start:now,hide:new.hidden});
                                }
                            }
                        }
                    }
                    self.screen=screen;
                    if changed {self.transform=None;self.active_area=0;self.redo=None;}
                    if geometry_changed {self.seams=layout::seams(&self.screen.areas);}
                }
                Err(error)=>self.status(error,true),
            }
        }
        for request in self.client.take_editor_requests("screen").collect::<Vec<_>>() {self.screen_request(ctx,request);}
        for request in self.client.take_editor_requests("image").collect::<Vec<_>>() {
            if request.kind=="COPY_CLIPBOARD" {
                let image=request.data["png"].as_str().ok_or_else(||"Missing clipboard image".to_owned())
                    .and_then(|png|STANDARD.decode(png).map_err(|e|e.to_string()))
                    .and_then(|bytes|image::load_from_memory_with_format(&bytes,image::ImageFormat::Png).map_err(|e|e.to_string()));
                match image {
                    Ok(image)=>{
                        let image=image.into_rgba8();
                        ctx.copy_image(egui::ColorImage::from_rgba_unmultiplied(
                            [image.width() as usize,image.height() as usize],image.as_raw()));
                    }
                    Err(error)=>self.status(error,true),
                }
            }
        }
        self.waiting_dialogs.extend(self.client.take_editor_requests("file"));
        self.waiting_dialogs.extend(self.client.take_editor_request_kind("animation","BAKE_SOUND").map(|mut request|{
            request.name="graph.sound_to_samples".to_owned();
            request.data["title"]="Bake Sound to Samples".into();
            request.data["mode"]="open".into();
            request
        }));
        if self.file.is_none() && let Some(request)=self.waiting_dialogs.pop_front() {
            let data=request.data;
            let title=data["properties"]["title"].as_str().or_else(||data["title"].as_str())
                .unwrap_or(&request.name).to_owned();
            let mode=if request.kind=="SAVE_DISCARD"{Mode::SaveDiscard}
                else{Mode::from_request(data["mode"].as_str().unwrap_or("open"))};
            let default=data["filepath"].as_str().filter(|p|!p.is_empty()).unwrap_or(&self.screen.filepath);
            let area=request.area.and_then(|id|self.screen.areas.iter().position(|area|area.id==id))
                .unwrap_or(self.active_area);
            let python=request.name=="script.python_operator";
            let args=if python{json!({"dialog":data["properties"]["dialog"]})}else{data["properties"].clone()};
            let mut action=Action::new(&request.name,args,area,"EXEC_DEFAULT");
            if request.kind=="BAKE_SOUND" {
                let Some(region)=self.screen.areas.get(area).filter(|a|Some(a.id)==request.area&&a.kind=="GRAPH_EDITOR")
                    .and_then(|a|a.regions.iter().find(|r|Some(r.id)==data["region"].as_u64()))
                    else {return;};
                action.region=if region.kind=="CHANNELS"{"CHANNELS"}else{"WINDOW"};
                action.members=json!({"__studioArea":request.area,"__studioRegion":region.id});
            }
            if request.kind=="OPERATOR_FILE" {
                action.members=json!({"__studioArea":request.area,"__studioRegion":data["region"],
                    "brush_asset_uid":data["target"]});
            }
            let mut dialog=Dialog::new(action,title,mode,default,&self.root);
            if python {dialog.python_options(&data["properties"]);}
            self.file=Some(dialog);
        }
    }

    fn screen_request(&mut self,ctx:&Context,request:EditorRequest) {
        if request.kind=="OPERATOR_FILE" {
            self.waiting_dialogs.push_back(request);
            return;
        }
        let at=request.position.and_then(|p|self.projection.map(|map|map.point(pos2(p[0] as f32,p[1] as f32))));
        let area=request.area.and_then(|id|self.screen.areas.iter().position(|area|area.id==id))
            .or(request.area_index).or_else(||at.and_then(|p|self.area_at(p))).unwrap_or(self.active_area);
        match request.kind.as_str() {
            "COPY_TEXT"=>if let Some(text)=request.data["text"].as_str(){
                if request.data["primary"].as_bool()==Some(true) {
                    #[cfg(target_os="linux")]
                    if let Err(error)=crate::backend::set_primary_selection(text) {
                        self.status(format!("Primary selection: {error}"),true);
                    }
                }else{ctx.copy_text(text.to_owned());}
            },
            "URL"=>ctx.open_url(egui::OpenUrl::new_tab(request.name)),
            "SEARCH"=>{
                let developer=request.name=="wm.search_operator";
                let menu=(!matches!(request.name.as_str(),"wm.search_menu"|"wm.search_operator")).then_some(request.name.as_str());
                let anchor=at.or_else(||ctx.input(|i|i.pointer.hover_pos())).unwrap_or_else(||ctx.content_rect().center());
                self.open_search(area,developer,menu,anchor);
                if let Some(search)=&mut self.search
                    && let Some(query)=request.data["initial_query"].as_str()
                {search.query=query.to_owned();}
            }
            "EDITOR" if request.name.split_once(':').is_some_and(|(name,_)|matches!(name,"screen.screenshot"|"screen.screenshot_area"))=>{
                let (name,parameters)=request.name.split_once(':').unwrap();
                let Ok(args)=serde_json::from_str::<Value>(parameters)else{
                    self.status("Invalid screenshot request",true);return;
                };
                let mut action=Action::new(name,args,area,"EXEC_DEFAULT");
                if name=="screen.screenshot_area"{
                    let Some(id)=request.area.filter(|id|self.screen.areas.get(area).is_some_and(|a|a.id==*id))else{
                        self.status("The screenshot area no longer exists",true);return;
                    };
                    action.members=json!({"__studioArea":id});
                }
                let title=if name=="screen.screenshot_area"{"Save Area Screenshot"}else{"Save Screenshot"};
                let path=action.args["filepath"].as_str().filter(|p|!p.is_empty()).unwrap_or("Screenshot.png").to_owned();
                self.file=Some(Dialog::new(action,title.to_owned(),Mode::Save,&path,&self.root));
            }
            "EDITOR"|"MENU_PIE" if request.name.split_once(':').is_some_and(|(name,_)|matches!(name,"wm.toolbar"|"wm.toolbar_prompt"|"wm.toolbar_fallback_pie"))=>{
                let (name,tools)=request.name.split_once(':').unwrap();
                let Ok(tools)=serde_json::from_str::<Value>(tools)else{
                    self.status("Invalid toolbar request",true);return;
                };
                self.popup=Some(Popup{name:name.to_owned(),kind:request.kind,area,
                    at:at.or_else(||ctx.pointer_hover_pos()),data:json!({"tools":tools,"area":request.area,"pie_key":self.held})});
            }
            "EDITOR"|"MENU"|"MENU_PIE" if request.name.split_once(':').is_some_and(|(name,_)|matches!(name,
                "file.smoothscroll"|"wm.radial_control"|"wm.set_stereo_3d"|"wm.operator_pie_enum"|"screen.repeat_history"|"screen.region_blend"|"wm.redraw_timer"))=>{
                let (name,payload)=request.name.split_once(':').unwrap();
                let Ok(data)=serde_json::from_str::<Value>(payload)else{
                    self.status(format!("Invalid {} request",menus::operator_title(name)),true);return;
                };
                let owner=self.client.window();
                match name{
                    "wm.redraw_timer" if data["configure"]==true=>{
                        self.popup=Some(Popup{name:name.to_owned(),kind:request.kind,area,at,
                            data:json!({"value":data,"area":request.area})});
                    }
                    "wm.redraw_timer"=>{
                        if let Some(timer)=self.screen.areas.get(area).and_then(|area|redraw::Timer::new(&data,area.id,&self.screen)){
                            self.redraw_timers.insert(owner,timer);
                            ctx.request_repaint();
                        }else{self.status("Redraw Timer requires an open editor area",true);}
                    }
                    "screen.region_blend"=>{
                        if let Some((region,alpha))=data[0].as_u64().zip(data[1].as_f64()){
                            if alpha>0.&&alpha<1.{self.blends.insert(region,RegionBlend::Sample(alpha as f32));}
                            else{self.blends.remove(&region);}
                        }
                    }
                    "file.smoothscroll"=>{
                        if let Some((id,timer))=request.area.zip(data["timer_id"].as_u64()){
                            let seconds=data["interval"].as_f64().unwrap_or(0.01).clamp(0.01,1.0);
                            self.scroll.insert((owner,id),SmoothScroll{timer,interval:Duration::from_secs_f64(seconds),
                                next:Instant::now(),pending:None});
                        }
                    }
                    "wm.radial_control"=>{
                        if let (Some(id),Some(value),Some(anchor))=(request.area,data["value"].as_f64(),at.or_else(||ctx.pointer_hover_pos())){
                            self.radial.insert(owner,Radial{area:id,args:data["properties"].clone(),value,anchor,
                                path:data["path"].as_str().unwrap_or("").to_owned(),last:None,pending:None,ending:None});
                        } else {self.status("No interactive radial control context",true);}
                    }
                    _=>self.popup=Some(Popup{name:name.to_owned(),kind:request.kind,area,
                        at:at.or_else(||ctx.pointer_hover_pos()),data:json!({"value":data,"area":request.area,"pie_key":self.held})}),
                }
            }
            "EDITOR" if request.name.starts_with("info.report_copy:")=>{
                if let Some(text)=request.name.strip_prefix("info.report_copy:"){ctx.copy_text(text.to_owned());}
            }
            "EDITOR" if matches!(request.name.as_str(),"wm.quit_blender"|"wm.window_close")=>{
                self.closing_root=true;
                ctx.send_viewport_cmd_to(egui::ViewportId::ROOT,ViewportCommand::Close);
            }
            "EDITOR" if matches!(request.name.as_str(),"wm.window_close_confirm"|"wm.quit_blender_confirm")=>{
                self.popup=Some(Popup{name:request.name,kind:"CONFIRM".to_owned(),area,at:None,data:Value::Null});
            }
            "EDITOR" if request.name.starts_with("wm.window_focus:") || request.name.starts_with("wm.window_lower:")=>{
                if let Some((command,id))=request.name.split_once(':')
                    && let Ok(window)=id.parse::<u64>()
                {
                    let viewport=if self.root_window==Some(window){egui::ViewportId::ROOT}
                        else{egui::ViewportId::from_hash_of(("studio.wmWindow",window))};
                    if command=="wm.window_lower" {
                        ctx.send_viewport_cmd_to(viewport,ViewportCommand::WindowLevel(egui::WindowLevel::AlwaysOnBottom));
                    } else {
                        ctx.send_viewport_cmd_to(viewport,ViewportCommand::WindowLevel(egui::WindowLevel::Normal));
                        ctx.send_viewport_cmd_to(viewport,ViewportCommand::Focus);
                    }
                }
            }
            "EDITOR" if request.name=="wm.window_fullscreen_toggle"=>{
                let old=ctx.input(|i|i.viewport().fullscreen.unwrap_or(false));
                ctx.send_viewport_cmd(ViewportCommand::Fullscreen(!old));
            }
            "FLUID_PRESET"=>{
                if let Some(object)=request.data["object"].as_u64() {
                    self.fluid_preset=Some(FluidPreset{name:request.data["name"].as_str().unwrap_or("").to_owned(),
                        object,area,focus:true});
                }
            }
            "PANEL" if request.name=="wm.splash"=>{self.splash=true;self.popup=None;ctx.request_repaint();}
            "PANEL" if request.name.contains("redo")||request.name.contains("last_operator")=>self.open_redo(),
            "MENU"|"MENU_PIE"|"PANEL"|"POPOVER"|"OPERATOR_MENU"|"OPERATOR_FORM"=>{
                let mut data=request.data;
                if let Some(id)=request.area {data["area"]=id.into();}
                if request.kind=="MENU_PIE" {data["pie_key"]=self.held.into();}
                self.popup=Some(Popup{name:request.name,kind:request.kind,area,
                    at:at.or_else(||ctx.input(|input|input.pointer.hover_pos())),data});
            }
            _=>self.status(format!("{} is not available in this window",menus::operator_title(&request.name)),true),
        }
    }

    fn area_at(&self,p:Pos2)->Option<usize> {
        let map=self.projection?;
        self.screen.areas.iter().position(|area|map.area(area).contains(p))
    }

    fn event_members(&self,ctx:&Context,area:usize,region:&str)->Value {
        let (p,mods)=ctx.input(|i|(i.pointer.hover_pos(),i.modifiers));
        let Some((map,p,surface))=self.projection.zip(p).and_then(|(map,p)|self.screen.areas.get(area).map(|s|(map,p,s))) else {return Value::Null;};
        let point=map.inverse(p);
        let origin=surface.regions.iter().find(|r|r.kind==region).and_then(|r|r.bounds)
            .filter(|r|r[0]<r[2]&&r[1]<r[3]).unwrap_or(surface.extent);
        json!({"event":{"x":point[0],"y":point[1],"mouse_region_x":point[0]-origin[0],
            "mouse_region_y":point[1]-origin[1],"shift":mods.shift,"ctrl":mods.ctrl,"alt":mods.alt,"oskey":mods.mac_cmd}})
    }

    fn dispatch(&mut self,mut action:Action,root:Option<PathBuf>,redo:bool)->Option<u64> {
        if self.client.is_disconnected(){return None;}
        let id=action.id.clone();
        let root=root.or_else(||action.args["filepath"].as_str().map(std::path::Path::new).filter(|path|path.is_absolute())
            .and_then(|path|path.parent().map(PathBuf::from)));
        let members=if matches!(id.as_str(),"asset.screenshot_preview"|"screen.screenshot"|"screen.screenshot_area"){
            action.members.take()
        }else{action.members.clone()};
        let ctx=OpContext { area:action.area,region:action.region,exec:action.exec,members };
        let serial=self.client.queue_operator(&id,json!([{"id":id,"args":action.args}]),ctx,root,redo.then_some(self.last_revision));
        self.pending_ops.insert(serial,action);
        Some(serial)
    }

    fn command(&mut self,ctx:&Context,mut action:Action) {
        if action.members.get("event").is_none() {
            let event=self.event_members(ctx,action.area,action.region);
            if action.members.is_null() { action.members=event; }
            else if let Some(event)=event.get("event") { action.members["event"]=event.clone(); }
        }
        match action.id.as_str() {
            "screen.redo_last"=>{self.open_redo();return;}
            "asset.screenshot_preview"=>{
                self.capture=Some(capture::Capture::new(action));ctx.request_repaint();return;
            }
            _=>{}
        }
        self.dispatch(action,None,false);
    }

    fn workspace(&mut self,ctx:&Context,name:&str) {
        if name==self.screen.workspace{return;}
        if self.screen.workspaces.iter().any(|w|w==name) {
            let mut action=Action::new("screen.workspace_cycle",json!({"direction":"NEXT"}),self.active_area,"EXEC_DEFAULT");
            action.members=json!({"workspace_name":name});self.command(ctx,action);
        } else {
            match crate::workspace_template() {
                Ok(path)=>{
                    let action=Action::new("workspace.append_activate",json!({"filepath":path,"idname":name}),self.active_area,"EXEC_DEFAULT");
                    let parent=path.parent().map(PathBuf::from);
                    self.dispatch(action,parent,false);
                }
                Err(error)=>self.status(format!("Workspace template: {error}"),true),
            }
        }
    }

    /// Runs an operator the studio performs itself: an editor's own, or a
    /// modal transform, which the daemon cannot drive.
    fn modal(&mut self,ctx:&Context,area:usize,region:&'static str,id:&str,args:&Value)->bool {
        let pointer=ctx.input(|i|i.pointer.hover_pos());
        if self.panes.get_mut(&self.screen.screen).and_then(|panes|panes.get_mut(area))
            .is_some_and(|pane|pane.editor.begin_editor_transform(id,args,region,pointer,None))
        {
            ctx.request_repaint();
            return true;
        }
        if let Some(kind)=keymap::TransformKind::from_id(id)
            && let Some(surface)=self.screen.areas.get(area)
            && let Some(rect)=self.projection.map(|p|p.area(surface))
        {
            self.transform=Some(keymap::Transform::new(kind,area,pointer.unwrap_or_else(||rect.center()),rect));
            return true;
        }
        false
    }

    /// What the layouts of `area` asked for.
    fn serve(&mut self,ctx:&Context,area:usize,requests:Vec<HostRequest>) {
        for request in requests {
            match request {
                HostRequest::ChangeType(subtype)=>self.client.set(&format!("C.window.screen.areas[{area}]"),"ui_type",subtype.into()),
                HostRequest::Workspace(name)=>self.workspace(ctx,&name),
                HostRequest::Operator{id,args,exec,region,members}=>{
                    if exec.starts_with("INVOKE")&&self.modal(ctx,area,region,&id,&args) {continue;}
                    self.command(ctx,Action{id,args,area,region,exec,members});
                }
            }
        }
    }

    /// The two halves of `TOPBAR_HT_upper_bar`.
    fn topbar(&mut self,ui:&mut Ui) {
        if self.screen.fullscreen{return;}
        let area=self.active_area;
        let mut cx=Cx{client:&mut self.client,area,host:Vec::new()};
        let metrics=crate::layout_data::rects::Metrics::new(ui.pixels_per_point(),self.appearance.line_width_adjustment);
        Panel::top("TOPBAR_HT_upper_bar").resizable(false).exact_size(metrics.points(metrics.global_heights()[0])).frame(theme::bar(self.appearance.top))
            .show_inside(ui,|ui| {
                let [left,right]=layout::topbar_columns(ui.available_rect_before_wrap(),metrics);
                for (alignment,bounds) in [("LEFT",left),("RIGHT",right)] {
                    let mut head=ui.new_child(UiBuilder::new().id_salt(alignment).max_rect(bounds)
                        .layout(Layout::left_to_right(Align::Center)));
                    head.set_clip_rect(bounds);
                    let mut half=crate::layout_data::Request::header();
                    half.space="TOPBAR";half.alignment=alignment;
                    crate::layout_data::scroll_header(&mut head,&mut cx,half,alignment);
                }
            });
        let host=cx.host;
        self.serve(ui.ctx(),area,host);
    }

    fn statusbar(&mut self,ui:&mut Ui) {
        if !self.screen.statusbar||self.screen.fullscreen{return;}
        let area=self.active_area;
        let mut host=Vec::new();
        let metrics=crate::layout_data::rects::Metrics::new(ui.pixels_per_point(),self.appearance.line_width_adjustment);
        Panel::bottom("STATUSBAR_HT_header").resizable(false).exact_size(metrics.points(metrics.global_heights()[1])).frame(theme::bar(self.appearance.status))
            .show_inside(ui,|ui| {
                let panel=ui.available_rect_before_wrap();
                let bounds=layout::header_controls(panel,4.0,metrics);
                let mut bar=ui.new_child(UiBuilder::new().id_salt("status-contents").max_rect(bounds)
                    .layout(Layout::left_to_right(Align::Center)));
                bar.set_clip_rect(panel);
                bar.visuals_mut().weak_text_color=Some(self.appearance.status_text);
                // A running modal operator or a lost session takes the whole bar.
                if let Some(transform)=&self.transform {bar.label(transform.status());}
                else if let Some(error)=self.client.connection_error() {bar.colored_label(bar.visuals().error_fg_color,error);}
                else {
                    if self.status_error {bar.colored_label(bar.visuals().error_fg_color,&self.status);}
                    let mut request=crate::layout_data::Request::header();
                    request.space="STATUSBAR";
                    let mut cx=Cx{client:&mut self.client,area,host:Vec::new()};
                    let width=bar.available_width();
                    crate::layout_data::draw_header(&mut bar,&mut cx,request,width);
                    host=cx.host;
                }
            });
        self.serve(ui.ctx(),area,host);
    }

    fn service_jobs(&mut self,ctx:&Context) {
        if self.client.running_jobs().is_empty() {self.next_job_update=None;return;}
        let now=Instant::now();
        if self.next_job_update.is_none_or(|next|now>=next) {
            self.client.refresh_jobs();
            self.next_job_update=Some(now+Duration::from_millis(150));
        }
        if let Some(next)=self.next_job_update {ctx.request_repaint_after(next.saturating_duration_since(now));}
    }

    fn draw_areas(&mut self,ui:&mut Ui,rect:Rect) {
        let now=Instant::now();
        self.timed_area=Duration::ZERO;
        let timed=self.redraw_timers.get(&self.client.window()).filter(|timer|timer.area_draw()).map(|timer|(timer.area,timer.header));
        self.blends.retain(|_,blend|!matches!(blend,RegionBlend::Transition{start,..} if now.duration_since(*start).as_secs_f32()>=0.22));
        if self.blends.values().any(|blend|matches!(blend,RegionBlend::Transition{..})){
            ui.ctx().request_repaint_after(Duration::from_secs_f32(1./60.));
        }
        ui.painter().rect_filled(rect,0.0,self.appearance.border);
        let topbar=!self.screen.fullscreen;
        let metrics=crate::layout_data::rects::Metrics::new(ui.pixels_per_point(),self.appearance.line_width_adjustment);
        self.projection=Projection::new(&self.screen.areas,rect,metrics,
            topbar,topbar&&self.screen.statusbar);
        let Some(map)=self.projection else {
            let message=self.client.connection_error().unwrap_or("Waiting for the session’s screen…").to_owned();
            ui.vertical_centered(|ui|{ui.label(message);if self.client.is_disconnected()&&ui.button("Reconnect").clicked(){self.client.sync();}});
            return;
        };
        if let Some(mouse)=ui.input(|i|i.pointer.hover_pos())&&let Some(area)=self.area_at(mouse){self.active_area=area;}
        let screen=&self.screen;
        let mut changes=Vec::new();let mut actions=Vec::new();let mut workspace=None;
        let pane_set=self.panes.entry(screen.screen.clone()).or_default();
        for (index,area) in screen.areas.iter().enumerate() {
            let bordered=screen.areas.len()>1 && !screen.fullscreen && !screen.focus;
            let display=map.area_content(area,self.appearance.area_border_width,bordered);
            if !display.is_positive(){continue;}
            let space=area.space();
            if pane_set.len()<=index {
                pane_set.resize_with(index+1,||Pane{space,editor:editors::open(space),regions:Vec::new()});
            } else if pane_set[index].space!=space {
                pane_set[index]=Pane{space,editor:editors::open(space),regions:Vec::new()};
            }
            ui.painter().rect_filled(display,0.0,self.appearance.background(space));
            let show_header=area.header&&!screen.focus;
            let header_height=if show_header{metrics.points(metrics.header).min(display.height())}else{0.};
            let (header,body)=if area.header_bottom {
                let y=display.bottom()-header_height;
                (Rect::from_min_max(pos2(display.left(),y),display.max),Rect::from_min_max(display.min,pos2(display.right(),y)))
            }else{
                let y=display.top()+header_height;
                (Rect::from_min_max(display.min,pos2(display.right(),y)),Rect::from_min_max(pos2(display.left(),y),display.max))
            };
            let header_id=Id::new((&screen.screen,index,"header"));
            let region_style=|kind:&str|area.regions.iter().find(|region|region.kind==kind).map(|region|{
                let alpha=self.blends.get(&region.id).map_or(if region.hidden{0.}else{1.},|blend|blend.alpha(now));
                SideRegionLayout{hidden:region.hidden,alignment:region.alignment,alpha,sizex:region.sizex}
            });
            self.client.set_side_region_styles([region_style("TOOLS"),region_style("UI")]);
            let mut cx=Cx{client:&mut self.client,area:index,host:Vec::new()};
            if show_header {
                let started=(timed==Some((area.id,true))).then(Instant::now);
                let alpha=region_style("HEADER").map_or(1.,|region|region.alpha);
                let mut paint=ui.painter().with_clip_rect(header);
                paint.set_opacity(alpha);
                paint.rect_filled(header,0.0,theme::region_header(space));
                let controls=layout::header_controls(header,8.0,metrics);
                let mut head=ui.new_child(UiBuilder::new().id(header_id).max_rect(controls).layout(Layout::left_to_right(Align::Center)));
                head.set_clip_rect(header);
                head.multiply_opacity(alpha);
                crate::layout_data::scroll_header(&mut head,&mut cx,crate::layout_data::Request::header(),header_id.with("scroll"));
                let interaction=ui.interact(header,header_id.with("context"),Sense::hover());
                if interaction.hovered()&&ui.input(|i|i.pointer.secondary_pressed()) {
                    let mut action=Action::new("screen.region_context_menu",json!({}),index,"INVOKE_DEFAULT");
                    action.region="HEADER";actions.push(action);
                }
                if let Some(started)=started {self.timed_area=started.elapsed();}
            }
            if body.is_positive(){
                let timer=timed==Some((area.id,false));
                let trace=space==Space::View3d&&crate::view3d::perf_enabled();
                let started=(timer||trace).then(Instant::now);
                let mut main=ui.new_child(UiBuilder::new().id(Id::new((&screen.screen,index,"body"))).max_rect(body).layout(Layout::top_down(Align::Min)));
                main.set_clip_rect(body);
                if self.transform.is_some(){main.disable();}
                cx.client.set_transform_region(area.regions.iter().find(|r|r.kind=="WINDOW").map(|r|(area.id,r.id)));
                cx.client.set_area_bounds(Some(display));
                let pane=&mut pane_set[index];
                pane.regions.clear();
                cx.client.swap_regions(&mut pane.regions);
                pane.editor.body(&mut main,&mut cx);
                cx.client.swap_regions(&mut pane.regions);
                cx.client.set_transform_region(None);
                cx.client.set_area_bounds(None);
                if let Some(started)=started {
                    let elapsed=started.elapsed();
                    if trace {eprintln!("BA_REGION_FRAME area={} kind={} cpu_us={}",area.id,area.kind,elapsed.as_micros());}
                    if timer {self.timed_area=elapsed;}
                }
            }
            for request in std::mem::take(&mut cx.host) {
                match request {
                    HostRequest::ChangeType(subtype)=>changes.push((index,subtype)),
                    HostRequest::Workspace(name)=>workspace=Some(name),
                    HostRequest::Operator{id,args,exec,region,members}=>actions.push(Action{id,args,area:index,region,exec,members}),
                }
            }
            cx.client.set_side_region_styles([None,None]);
            let zone=Rect::from_min_size(pos2(display.right()-9.0,display.top()),vec2(9.0,9.0));
            let corner=ui.interact(zone,Id::new((&screen.screen,index,"corner")),Sense::click_and_drag()).on_hover_cursor(CursorIcon::Crosshair);
            corner.context_menu(|ui|area_menu(ui,index,&mut actions));
            if corner.drag_stopped() && let Some(p)=corner.interact_pointer_pos().or_else(||ui.input(|i|i.pointer.latest_pos())) {
                let shift=ui.input(|i|i.modifiers.shift);let ctrl=ui.input(|i|i.modifiers.ctrl);
                if shift {
                    actions.push(Action::new("screen.area_dupli",json!({}),index,"EXEC_DEFAULT"));
                } else if let Some(other)=screen.areas.iter().enumerate().find(|(_,a)|map.area(a).contains(p)).map(|(i,_)|i) {
                    if index!=other {
                        if ctrl {
                            if let Some(seam)=self.seams.iter().find(|s|(s.a==index&&s.b==other)||(s.b==index&&s.a==other)) {
                                actions.push(Action::new("screen.area_swap",json!({"cursor":seam.cursor()}),index,"EXEC_DEFAULT"));
                            }
                        } else {actions.push(join(index,other,screen));}
                    } else {
                        let delta=p-display.right_top();let bounds=area.raw_rect();let xy=map.inverse(p);
                        let vertical=delta.x.abs()>delta.y.abs();
                        let factor=if vertical{(xy[0] as f32-bounds.left())/bounds.width()}else{(xy[1] as f32-bounds.top())/bounds.height()};
                        if factor>0.0&&factor<1.0 {actions.push(split(index,vertical,factor));}
                    }
                }
            }
        }
        for (idx,&seam) in self.seams.iter().enumerate() {
            draw_seam(ui,map,seam,idx,screen,&mut actions);
        }
        for (index,subtype) in changes {
            self.client.set(&format!("C.window.screen.areas[{index}]"),"ui_type",subtype.into());
        }
        if let Some(name)=workspace{self.workspace(ui.ctx(),&name);}
        for action in actions {self.command(ui.ctx(),action);}
    }

    fn open_search(&mut self,area:usize,developer:bool,menu:Option<&str>,at:Pos2) {
        let results=menus::search_entries(area,&self.screen,menu,developer);
        let ids:std::collections::BTreeSet<_>=results.iter().map(|(action,_)|action.id.as_str()).collect();
        let params=json!({"area":area,"ids":ids});
        self.client.invalidate("studio.search.poll");
        self.search=Some(Search{query:String::new(),row:0,focus:true,developer,results,
            matches:Vec::new(),available:None,params,at});
    }

    fn open_redo(&mut self) {
        if self.last_revision!=self.client.revision(){return;}
        if let Some(original)=self.last_operator.clone() {
            let mut change=original.clone();
            let mut defaults=menus::operator_schema(&original.id).1;
            if let (Some(to),Some(from))=(defaults.as_object_mut(),original.args.as_object()) {
                for (name,value) in from {
                    // A macro's operators are adjusted as `MESH_OT_x.property`.
                    let Some((module,step))=name.split_once("_OT_") else {to.insert(name.clone(),value.clone());continue;};
                    let mut values=menus::operator_schema(&format!("{}.{step}",module.to_ascii_lowercase())).1;
                    if let (Some(values),Some(given))=(values.as_object_mut(),value.as_object()) {values.extend(given.clone());}
                    for (property,value) in values.as_object().into_iter().flatten() {
                        to.insert(format!("{name}.{property}"),value.clone());
                    }
                }
            }
            change.args=defaults.clone();change.exec="EXEC_DEFAULT";
            self.redo=Some(Redo{original,change,baseline:defaults,shown:None});
        }
    }

    fn overlay(&mut self,ctx:&Context) {
        if self.splash {
            let area=self.active_area;
            let mut cx=Cx{client:&mut self.client,area,host:Vec::new()};
            let (closed,action)=splash::show(ctx,&mut cx,self.quick_setup,&self.recent);
            let host=cx.host;
            self.splash=!closed;
            self.serve(ctx,area,host);
            if let Some(action)=action {self.command(ctx,action);}
            return;
        }
        if let Some(mut preset)=self.fluid_preset.take() {
            let response=Modal::new(Id::new("studio.fluid_preset")).show(ctx,|ui|{
                ui.heading("Add Preset");
                let edit=ui.horizontal(|ui|{
                    ui.label("Name");
                    ui.text_edit_singleline(&mut preset.name)
                }).inner;
                if preset.focus {edit.request_focus();preset.focus=false;}
                ui.horizontal(|ui|{
                    let cancel=ui.button("Cancel").clicked();
                    let add=ui.add_enabled(!preset.name.trim().is_empty(),Button::new("Add")).clicked();
                    (cancel,add)
                }).inner
            });
            let (cancel,accept)=response.inner;
            if accept {
                let mut action=Action::new("fluid.preset_add",json!({"name":preset.name}),preset.area,"EXEC_DEFAULT");
                action.members=json!({"active_object":Client::rna_path(&format!(
                    "D.objects.find(o=>o.session_uid==={})??(()=>{{throw Error('The fluid domain no longer exists')}})()",preset.object))});
                self.dispatch(action,None,false);
            } else if !cancel&&!response.should_close(){self.fluid_preset=Some(preset);}
            return;
        }
        if let Some(mut dialog)=self.file.take() {
            let area=dialog.action.area;
            let mut cx=Cx{client:&mut self.client,area,host:Vec::new()};
            let outcome=dialog.show(ctx,&mut cx);
            let host=cx.host;
            self.serve(ctx,area,host);
            match outcome {
                dialog::Outcome::Pending=>self.file=Some(dialog),
                dialog::Outcome::Cancel if dialog.action.id=="script.python_operator"=>{
                    let mut action=dialog.action;
                    action.args["cancel"]=true.into();
                    self.dispatch(action,None,false);
                }
                dialog::Outcome::Cancel if !matches!(dialog.action.id.as_str(),"graph.sound_to_samples"|"screen.screenshot"|"screen.screenshot_area")=>
                    self.client.cancel_file(&dialog.action.id),
                dialog::Outcome::Cancel=>{},
                dialog::Outcome::Accept(action,root) if matches!(action.id.as_str(),"screen.screenshot"|"screen.screenshot_area")=>{
                    self.capture=Some(capture::Capture::window(action,root));ctx.request_repaint();
                }
                dialog::Outcome::Accept(action,root)=>{self.dispatch(action,root,false);}
            }
            return;
        }
        if let Some(mut search)=self.search.take() {
            let mut picked=None;
            if search.available.is_none()
                && let Some(result)=self.client.query("studio.search.poll",SEARCH_POLL,search.params.clone())
            {
                match result {
                    Ok(value)=>{
                        search.available=Some(value.as_array().into_iter().flatten().filter_map(Value::as_str).map(str::to_owned).collect());
                        search.filter();
                    }
                    Err(error)=>{let error=error.clone();self.status(error,true);return;}
                }
            }
            let screen=ctx.content_rect();
            let unit=theme::UNIT;
            let width=490.0_f32.min((screen.width()-12.).max(1.));
            let list_height=(unit*10.).min((screen.height()-unit*2.).max(unit));
            let height=list_height+unit+24.;
            let corner=pos2((search.at.x-6.).clamp(screen.left(),(screen.right()-width).max(screen.left())),
                (search.at.y-6.).clamp(screen.top(),(screen.bottom()-height).max(screen.top())));
            let id=Id::new("studio.search");
            let area=egui::Area::new(id).kind(egui::UiKind::Modal).order(egui::Order::Foreground).fixed_pos(corner);
            let modal=Modal::new(id).area(area).backdrop_color(Color32::TRANSPARENT)
                .frame(egui::Frame::popup(&ctx.global_style()).inner_margin(egui::Margin::same(6)))
                .show(ctx,|ui| {
                ui.set_width(width-12.);
                let input=ui.horizontal(|ui| {
                    crate::layout_data::icons::label(ui,"VIEWZOOM","");
                    ui.add(egui::TextEdit::singleline(&mut search.query).desired_width(ui.available_width()))
                }).inner.on_hover_text(if search.developer{"Operator Search"}else{"Menu Search"});
                if search.focus{input.request_focus();search.focus=false;}
                if input.changed(){search.filter();}
                let key=|k|ui.input(|i|i.key_pressed(k));
                let mut scroll=false;
                if key(Key::ArrowDown) {search.row=(search.row+1).min(search.matches.len().saturating_sub(1));scroll=true;}
                if key(Key::ArrowUp) {search.row=search.row.saturating_sub(1);scroll=true;}
                if key(Key::Enter) {picked=search.matches.get(search.row).map(|&i|i);}
                let row_height=unit-ui.spacing().item_spacing.y;
                let mut list=egui::ScrollArea::vertical().max_height(list_height).auto_shrink([false,false]);
                if scroll {list=list.vertical_scroll_offset((search.row as f32*unit-list_height*0.5).max(0.));}
                list.show_rows(ui,row_height,search.matches.len(),|ui,rows| {
                    for row in rows {
                        let (_,label)=&search.results[search.matches[row]];
                        let mut atoms=egui::Atoms::default();
                        if let Some((parent,item))=label.rsplit_once(" › "){
                            atoms.push_right(egui::RichText::new(format!("{parent} ›")).weak());
                            atoms.push_right(item);
                        }else{atoms.push_right(label.as_str());}
                        let response=ui.add_sized([ui.available_width(),row_height],egui::Button::selectable(row==search.row,atoms)
                            .frame_when_inactive(false).shortcut_text("").truncate());
                        if response.clicked(){picked=Some(search.matches[row]);}
                    }
                });
                if search.available.is_none(){ui.weak("Checking available commands…");}
                else if search.matches.is_empty(){ui.weak("No matching commands");}
            });
            if let Some(index)=picked {self.command(ctx,search.results.swap_remove(index).0);}
            else if !modal.should_close(){self.search=Some(search);}
            return;
        }
        if let Some(mut popup)=self.popup.take() {
            if popup.kind=="MENU_PIE"{
                let mut cx=Cx{client:&mut self.client,area:popup.area,host:Vec::new()};
                let Some((title,mut choices,menu))=menus::pie_choices(&popup.name,popup.area,&mut cx,&popup.data) else{
                    // The menu's record is on its way.
                    self.popup=Some(popup);
                    return;
                };
                for (_,pick) in choices.iter_mut().flatten(){
                    if let Pick::Run(action)=pick && let Some(id)=popup.data["area"].as_u64(){
                        if !action.context.is_object(){action.context=json!({});}
                        action.context["__studioArea"]=id.into();
                    }
                }
                if choices.is_empty(){
                    self.status(format!("{} is unavailable in this editor context",title),true);
                    return;
                }
                let shading=if popup.name.starts_with("VIEW3D_MT_shading") {
                    cx.client.query(&format!("studio.pie.shading:{}",popup.area),
                        "return C.window.screen.areas[params.area]?.spaces.active?.shading?.type",json!({"area":popup.area}))
                        .and_then(|value|value.as_ref().ok()).and_then(Value::as_str).unwrap_or_default().to_owned()
                }else{String::new()};
                let mut page=popup.data["pie_page"].as_u64().unwrap_or(0) as usize;
                let (pick,closed)=pie::show(ctx,&popup.name,&title,popup.at,self.appearance.pie_radius,
                    popup.data["pie_key"].as_str().filter(|key|!key.is_empty()),&mut page,choices,&shading,|ui,slot|{
                        if let Some(menu)=&menu {crate::layout_data::pie::draw_slot(ui,&mut cx,menu,slot);}
                    });
                let host=std::mem::take(&mut cx.host);
                let ran=!host.is_empty();
                self.serve(ctx,popup.area,host);
                match pick {
                    Some(Pick::Run(action))=>self.command(ctx,Action{id:action.id,args:action.args,area:popup.area,
                        region:"WINDOW",exec:action.exec,members:action.context}),
                    Some(Pick::Write(write))=>{
                        let label=write.property.clone();
                        self.client.write(&label,vec![write]);
                    }
                    _ if !closed&&!ran=>{
                        popup.data["pie_page"]=page.into();
                        self.popup=Some(popup);
                    }
                    _=>{}
                }
                return;
            }
            if popup.kind=="OPERATOR_FORM" {
                let mut submitted=false;
                let mut cancelled=false;
                let title=popup.data["title"].as_str().unwrap_or("Operator").to_owned();
                let submit=popup.data["submit"].as_str().unwrap_or("Apply").to_owned();
                let focus=popup.data["focus"].as_bool().unwrap_or(false);
                let fields=popup.data["fields"].take();
                let form=egui::Modal::new(Id::new("studio.operator.form")).show(ctx,|ui|{
                    ui.heading(title);
                    let mut focus_next=focus;
                    for field in fields.as_array().into_iter().flatten() {
                        let (Some(key),Some(label))=(field["key"].as_str(),field["label"].as_str()) else{continue;};
                        let value=&mut popup.data["properties"][key];
                        let mut text=value.as_str().unwrap_or("").to_owned();
                        let choices=field["choices"].as_array().filter(|rows|!rows.is_empty());
                        if let Some(choices)=choices {
                            let caption=choices.iter().find(|row|row[1].as_str()==Some(text.as_str()))
                                .and_then(|row|row[0].as_str()).unwrap_or(&text).to_owned();
                            egui::ComboBox::from_id_salt(key).selected_text(caption).show_ui(ui,|ui|{
                                for row in choices {
                                    if let (Some(label),Some(value))=(row[0].as_str(),row[1].as_str()) {
                                        ui.selectable_value(&mut text,value.to_owned(),label);
                                    }
                                }
                            }).response.labelled_by(ui.label(label).id);
                        }else{
                            let label=ui.label(label);
                            let input=if field["multiline"].as_bool()==Some(true) {egui::TextEdit::multiline(&mut text).desired_rows(3)}
                                else{egui::TextEdit::singleline(&mut text)};
                            let response=ui.add(input.desired_width(320.)).labelled_by(label.id);
                            if focus_next {response.request_focus();focus_next=false;}
                        }
                        *value=text.into();
                    }
                    ui.horizontal(|ui|{
                        cancelled=ui.button("Cancel").clicked();
                        submitted=ui.button(submit).clicked();
                    });
                });
                popup.data["fields"]=fields;
                popup.data["focus"]=false.into();
                if submitted {
                    let mut action=Action::new(&popup.name,popup.data["properties"].take(),popup.area,"EXEC_DEFAULT");
                    action.members=json!({"__studioArea":popup.data["area"],"__studioRegion":popup.data["region"],
                        "brush_asset_uid":popup.data["target"]});
                    self.command(ctx,action);
                }else if !cancelled && !form.should_close() { self.popup=Some(popup); }
                return;
            }
            let mut picked=None;
            let mut open=true;
            let title=if popup.name=="paint.weight_group_menu" {"Vertex Groups"}else{crate::layout_data::label(&popup.name).unwrap_or(&popup.name)};
            let mut window=egui::Window::new(title).id(Id::new("studio.op.popup")).open(&mut open)
                .resizable(false).collapsible(false);
            if let Some(at)=popup.at{window=window.default_pos(at);}
            let mut workspace=None;
            let mut stereo=None;
            let mut hosted=Vec::new();
            window.show(ctx,|ui| {
                match popup.name.as_str() {
                    id if popup.kind=="OPERATOR_MENU"=>{
                        for entry in popup.data["entries"].as_array().into_iter().flatten() {
                            let Some(label)=entry[0].as_str() else{continue;};
                            if ui.button(label).clicked() {
                                let mut action=Action::new(id,entry[1].clone(),popup.area,"EXEC_DEFAULT");
                                action.members=json!({"__studioArea":popup.data["area"],"__studioRegion":popup.data["region"]});
                                picked=Some(action);
                            }
                        }
                    }
                    "wm.toolbar"|"wm.toolbar_prompt"=>{
                        egui::ScrollArea::vertical().max_height(400.).show(ui,|ui|{
                            let slots=popup.data["tools"].as_array().into_iter().flatten();
                            let mut select=|ui:&mut Ui,entry:&Value|{
                                let (Some(id),Some(label))=(entry[0].as_str(),entry[1].as_str())else{return;};
                                if ui.button(label).clicked(){
                                    let mut action=Action::new("wm.tool_set_by_id",json!({"name":id}),popup.area,"EXEC_DEFAULT");
                                    action.members=json!({"__studioArea":popup.data["area"]});
                                    picked=Some(action);
                                }
                            };
                            for slot in slots {
                                if let Some(group)=slot.as_array().filter(|group|group.first().is_some_and(Value::is_array)){
                                    ui.horizontal_wrapped(|ui|for tool in group{select(ui,tool);});
                                } else {select(ui,slot);}
                            }
                        });
                    }
                    "wm.redraw_timer"=>{
                        let config=&mut popup.data["value"];
                        let mode=config["type"].as_str().unwrap_or("DRAW").to_owned();
                        egui::ComboBox::from_label("Type").selected_text(redraw::TYPES.iter().find_map(|&(id,label)|(id==mode).then_some(label)).unwrap_or("Draw Region"))
                            .show_ui(ui,|ui|for (id,label) in redraw::TYPES{
                                if ui.selectable_label(mode==id,label).clicked(){config["type"]=id.into();}
                            });
                        let mut iterations=config["iterations"].as_i64().unwrap_or(10);
                        let mut limit=config["time_limit"].as_f64().unwrap_or(0.);
                        ui.horizontal(|ui|{
                            ui.label("Iterations");
                            if ui.add(egui::DragValue::new(&mut iterations).range(1..=i32::MAX as i64)).changed(){config["iterations"]=iterations.into();}
                        });
                        ui.horizontal(|ui|{
                            ui.label("Time Limit");
                            if ui.add(egui::DragValue::new(&mut limit).range(0.0..=f64::from(f32::MAX)).suffix(" s")).changed(){config["time_limit"]=limit.into();}
                        });
                        let target=config["region"].as_i64().unwrap_or(0);
                        let supported=matches!(target,0|1)||!matches!(config["type"].as_str(),Some("DRAW"|"DRAW_SWAP"));
                        if !supported{ui.label("Region timing is available for the editor body and header.");}
                        if ui.add_enabled(supported,Button::new("Run")).clicked(){
                            let mut action=Action::new("wm.redraw_timer",json!({"type":config["type"],"iterations":iterations,"time_limit":limit}),
                                popup.area,"EXEC_DEFAULT");
                            action.region=if target==1 {"HEADER"}else{"WINDOW"};
                            picked=Some(action);
                        }
                    }
                    "wm.set_stereo_3d"=>{
                        let mut filters=popup.data["value"].clone();
                        for (key,label,choices) in [
                            ("display_mode","Display Mode",&["ANAGLYPH","INTERLACE","TIMESEQUENTIAL","SIDEBYSIDE","TOPBOTTOM"][..]),
                            ("anaglyph_type","Anaglyph",&["RED_CYAN","GREEN_MAGENTA","YELLOW_BLUE"][..]),
                            ("interlace_type","Interlace",&["ROW_INTERLEAVED","COLUMN_INTERLEAVED","CHECKERBOARD"][..]),
                        ]{
                            if key=="anaglyph_type"&&filters["display_mode"]!="ANAGLYPH"||key=="interlace_type"&&filters["display_mode"]!="INTERLACE"{continue;}
                            egui::ComboBox::new(key,label).selected_text(filters[key].as_str().unwrap_or("")).show_ui(ui,|ui|{
                                for &choice in choices{ui.selectable_value(&mut filters[key],Value::from(choice),choice.replace('_'," "));}
                            });
                        }
                        for (key,label,mode) in [("use_interlace_swap","Swap Eyes","INTERLACE"),("use_sidebyside_crosseyed","Cross-Eyed","SIDEBYSIDE")]{
                            if filters["display_mode"]==mode{
                                let mut selected=filters[key].as_bool().unwrap_or(false);
                                if ui.checkbox(&mut selected,label).changed(){filters[key]=selected.into();}
                            }
                        }
                        if filters!=popup.data["value"]{stereo=Some(filters.clone());}
                        if ui.button("Apply").clicked(){picked=Some(Action::new("wm.set_stereo_3d",filters,popup.area,"EXEC_DEFAULT"));}
                    }
                    "screen.repeat_history"=>{
                        for item in popup.data["value"].as_array().into_iter().flatten(){
                            let Some((index,id))=item[0].as_u64().zip(item[1].as_str())else{continue;};
                            if ui.button(menus::operator_title(id)).clicked(){
                                picked=Some(Action::new("screen.repeat_history",json!({"index":index}),popup.area,"EXEC_DEFAULT"));
                            }
                        }
                    }
                    "wm.window_close_confirm"|"wm.quit_blender_confirm"=>{
                        let quit=popup.name=="wm.quit_blender_confirm";
                        let operator=if quit{"wm.quit_blender"}else{"wm.window_close"};
                        ui.label(if quit{"Save changes before quitting?"}else{"Save changes before closing this window?"});
                        ui.horizontal(|ui|{
                            for (label,option) in [("Save","SAVE"),("Discard","DISCARD"),("Cancel","CANCEL")] {
                                if ui.button(label).clicked() {
                                    picked=Some(Action::new(operator,json!({"action":option}),popup.area,"EXEC_DEFAULT"));
                                }
                            }
                        });
                    }
                    "workspace.add"=>{
                        for name in layout::WORKSPACES {
                            if ui.button(name).clicked(){
                                if self.screen.workspaces.iter().any(|w|w==name) {
                                    let mut action=Action::new("workspace.duplicate",json!({}),popup.area,"EXEC_DEFAULT");
                                    action.members=json!({"workspace_name":name});picked=Some(action);
                                } else {workspace=Some(name);}
                            }
                        }
                        ui.separator();
                        if ui.button("Duplicate Current").clicked(){picked=Some(Action::new("workspace.duplicate",json!({}),popup.area,"EXEC_DEFAULT"));}
                    }
                    "paint.weight_group_menu"=>{
                        if let Some(object)=popup.data["object"].as_u64() {
                            for group in popup.data["groups"].as_array().into_iter().flatten().filter_map(Value::as_str) {
                                if ui.button(group).clicked() {
                                    let mut action=Action::new("object.vertex_group_set_active",json!({"group":group}),popup.area,"EXEC_DEFAULT");
                                    let target=Client::rna_path(&format!(
                                        "Array.from(D.objects).find(x=>x.session_uid==={object})??(()=>{{throw Error('The source object no longer exists')}})()"));
                                    action.members=json!({"object":target,"active_object":target});
                                    picked=Some(action);
                                }
                            }
                        }
                    }
                    "screen.area_options"=>{
                        let mut actions=Vec::new();
                        area_menu(ui,popup.area,&mut actions);
                        picked=actions.pop();
                    }
                    "screen.region_context_menu"=>{
                        for (title,id,args) in [
                            ("Hide Header","screen.region_toggle",json!({"region_type":"HEADER"})),
                            ("Flip Header","screen.region_flip",json!({})),
                            ("Show/Hide Menus","screen.header_toggle_menus",json!({})),
                        ] {
                            if ui.button(title).clicked() {
                                let mut action=Action::new(id,args,popup.area,"EXEC_DEFAULT");
                                action.region="HEADER";picked=Some(action);
                            }
                        }
                    }
                    _ if popup.kind=="PANEL"||popup.kind=="POPOVER"=>{
                        let mut cx=Cx{client:&mut self.client,area:popup.area,host:Vec::new()};
                        crate::layout_data::draw(ui,&mut cx,crate::layout_data::Request::class(&popup.name));
                        hosted=cx.host;
                    }
                    _=>menus::menu(ui,&popup.name,popup.area,&mut self.client,&mut picked),
                }
            });
            if let Some(value)=stereo{popup.data["value"]=value;}
            let area=popup.area;
            self.serve(ctx,area,hosted);
            if let Some(name)=workspace{self.workspace(ctx,name);}
            else if let Some(action)=picked{self.command(ctx,action);}
            else if open&&!ctx.input(|i|i.key_pressed(Key::Escape)){self.popup=Some(popup);}
        }
        if let Some(mut redo)=self.redo.take() {
            let mut open=true;let mut apply=false;
            egui::Window::new("Adjust Last Operation").id(Id::new("studio.redo")).open(&mut open).anchor(Align2::LEFT_BOTTOM,vec2(8.,-8.))
                .resizable(false).show(ctx,|ui| {
                    ui.label(menus::operator_title(&redo.original.id));
                    egui::ScrollArea::vertical().max_height((ctx.content_rect().height()-140.).max(theme::UNIT)).show(ui,|ui| {
                        if let Some(args)=redo.change.args.as_object_mut() {
                            let mut cx=Cx{client:&mut self.client,area:redo.original.area,host:Vec::new()};
                            crate::layout_data::operator(ui,&mut cx,&redo.original.id,args,&mut redo.shown);
                        }
                    });
                    apply=ui.add_enabled(self.last_revision==self.client.revision()&&redo.change.args!=redo.baseline,Button::new("Apply")).clicked();
                });
            if apply {
                let mut action=redo.original;
                action.exec="EXEC_DEFAULT";
                if !action.args.is_object(){action.args=json!({});}
                if let Some(args)=redo.change.args.as_object_mut() {
                    for (name,value) in args {
                        if *value==redo.baseline[name] {continue;}
                        match name.split_once('.') {
                            Some((step,property))=>action.args[step][property]=value.take(),
                            None=>action.args[name]=value.take(),
                        }
                    }
                }
                self.dispatch(action,None,true);
            } else if open{self.redo=Some(redo);}
        }
    }

    fn input(&mut self,ctx:&Context) {
        let (events,focused,mods)=ctx.input(|i|(i.events.clone(),i.viewport().focused.unwrap_or(i.focused),i.modifiers));
        let mut native=self.input.take(focused);
        for event in self.input.ndof(focused){self.ndof(ctx,event);}
        if self.client.is_disconnected()||self.splash||self.file.is_some()||self.fluid_preset.is_some()||self.search.is_some()||self.popup.is_some()
            ||self.redraw_timers.contains_key(&self.client.window()) {
            self.held="";
            self.pointer_presses=[None;5];
            self.key_gesture=None;
            return;
        }
        if self.panes.get(&self.screen.screen).and_then(|panes|panes.get(self.active_area))
            .is_some_and(|pane|pane.editor.transform_active()) {return;}
        if let Some(mut transform)=self.transform.take() {
            for event in &events {
                match transform.event(event,&self.user_keys) {
                    keymap::ModalResult::Pending=>{},keymap::ModalResult::Cancel=>return,
                    keymap::ModalResult::Confirm=>{
                        self.command(ctx,Action::new(transform.kind.id(),transform.value(),transform.area,"EXEC_DEFAULT"));return;
                    }
                }
            }
            self.transform=Some(transform);return;
        }
        let area=self.active_area;
        let Some(surface)=self.screen.areas.get(area)else{return;};
        if let Some(focused)=ctx.memory(|memory|memory.focused()) {
            // egui can assign a focus target for Tab before the editor keymap sees it.
            // Keep real text input focused and defer to egui when no Blender binding is active.
            let editor_tab=egui::TextEdit::load_state(ctx,focused).is_none()
                && ctx.pointer_hover_pos().is_some_and(|position|self.region_at(area,position)=="WINDOW")
                && events.iter().filter(|event|matches!(event,Event::Key{key:egui::Key::Tab,pressed:true,..}))
                    .filter_map(|event|keymap::Stroke::event(event,self.held))
                    .any(|stroke|!keymap::bindings(&self.user_keys,stroke,&surface.kind,&surface.subtype,
                        &self.screen.mode,&self.screen.object,"WINDOW",None).is_empty());
            if !editor_tab {self.held="";self.key_gesture=None;return;}
            ctx.memory_mut(|memory|memory.surrender_focus(focused));
        }
        if surface.kind=="IMAGE_EDITOR" {
            let clipboard=events.iter().find_map(|event|match event {
                Event::Copy=>Some("image.clipboard_copy"),
                Event::PasteImage(_)=>Some("image.clipboard_paste"),
                _=>None,
            });
            if let Some(operator)=clipboard {self.command(ctx,Action::new(operator,json!({}),area,"EXEC_DEFAULT"));return;}
        }
        if surface.kind=="VIEW_3D" && self.screen.mode=="EDIT_TEXT" && !ctx.input(|i|i.pointer.hover_pos()).is_some_and(|p|self.header_at(area,p))
            && let Some(op)=events.iter().find_map(|event|match event{
                Event::Copy=>Some("font.text_copy"),
                Event::Cut=>Some("font.text_cut"),
                Event::Paste(_)=>Some("font.text_paste"),
                _=>None,
            })
        {
            self.command(ctx,Action::new(op,json!({}),area,"EXEC_DEFAULT"));
            return;
        }
        for event in &events {
            let Event::Key{key,physical_key,pressed,repeat,modifiers}=*event else {
                if self.pointer_event(ctx,event,mods){return;}
                continue;
            };
            let flattened=physical_key.unwrap_or(key);
            let keypad=native.iter().position(|mark|mark.key==Some(flattened)&&mark.pressed==pressed)
                .and_then(|index|native.remove(index).keypad);
            let stroke=if let Some(keypad)=keypad {keymap::Stroke::native(keypad,pressed,repeat,modifiers,self.held)}
                else if let Some(stroke)=keymap::Stroke::event(event,self.held){stroke}else{continue;};
            if self.keyboard(ctx,stroke,pressed){return;}
        }
        for mark in native {
            let Some(keypad)=mark.keypad else{continue;};
            let alt=matches!(keypad,"LEFT_ALT"|"RIGHT_ALT");
            if alt&&events.iter().any(|event|matches!(event,Event::Key{pressed:true,..}|Event::PointerButton{pressed:true,..})) {
                self.key_gesture=None;
                continue;
            }
            let modifiers=if alt {egui::Modifiers{alt:false,..mods}}else{mods};
            if self.keyboard(ctx,keymap::Stroke::native(keypad,mark.pressed,mark.repeat,modifiers,self.held),mark.pressed){return;}
        }
    }

    fn header_at(&self,area:usize,pos:Pos2)->bool {
        self.screen.areas.get(area).zip(self.projection).is_some_and(|(surface,projection)|{
            let bordered=self.screen.areas.len()>1&&!self.screen.fullscreen&&!self.screen.focus;
            let rect=projection.area_content(surface,self.appearance.area_border_width,bordered);
            let height=projection.header_height().min(rect.height());
            surface.header&&!self.screen.focus&&if surface.header_bottom {
                pos.y>rect.bottom()-height
            } else {pos.y<rect.top()+height}
        })
    }

    fn region_at(&self,area:usize,pos:Pos2)->&'static str {
        if self.header_at(area,pos){return "HEADER";}
        let (Some(surface),Some(projection))=(self.screen.areas.get(area),self.projection)else{return "WINDOW";};
        if let Some(pane)=self.panes.get(&self.screen.screen).and_then(|panes|panes.get(area)) {
            if let Some((kind,_))=pane.regions.iter().rev().find(|(_,rect)|rect.contains(pos)){return kind;}
            // Explicit editor rectangles are authoritative if an editor supplies them.
            if !pane.regions.is_empty(){return "WINDOW";}
        }
        let [x,y]=projection.inverse(pos);
        for kind in ["HUD","UI","TOOLS","CHANNELS","PREVIEW","ASSET_SHELF","TOOL_HEADER"] {
            if surface.regions.iter().any(|r|r.kind==kind&&!r.hidden&&r.bounds.is_some_and(|[left,bottom,right,top]|
                (left..=right).contains(&x)&&(bottom..=top).contains(&y))){return kind;}
        }
        "WINDOW"
    }

    /// Sends 3D mouse input through the factory keymap of the area under the pointer.
    fn ndof(&mut self,ctx:&Context,event:crate::native_input::Ndof) {
        use crate::native_input::Ndof;
        let area=self.active_area;
        let Some(surface)=self.screen.areas.get(area) else{return;};
        if surface.kind=="VIEW_3D"{return;}
        let region=ctx.input(|i|i.pointer.hover_pos()).map_or("WINDOW",|p|self.region_at(area,p));
        let (key,motion)=match event {
            Ndof::Fit=>("NDOF_BUTTON_FIT",None),
            Ndof::Motion{translation,time_delta}=>("NDOF_MOTION",Some((translation,time_delta))),
        };
        let user_keys=self.user_keys.clone();
        let bindings=keymap::bindings(&user_keys,keymap::Stroke::device(key,egui::Modifiers::NONE),&surface.kind,&surface.subtype,
            &self.screen.mode,&self.screen.object,region,None);
        let Some(&binding)=bindings.first()else{return;};
        let mut action=Action::new(binding.id,binding.args(),area,"INVOKE_DEFAULT");action.region=region;
        action.members=self.event_members(ctx,area,region);
        if action.members.is_null(){action.members=json!({"event":{}});}
        if let Some((translation,time_delta))=motion {
            let data=&mut action.members["event"];
            data["type"]=json!(key);
            data["translation"]=json!(translation);
            data["time_delta"]=json!(time_delta);
        }
        self.command(ctx,action);
    }

    /// Apply the active keymap to wheel notches, and pan by pixel deltas for trackpads.
    fn view_wheel(&mut self,ctx:&Context,area:usize,pos:Pos2,unit:egui::MouseWheelUnit,delta:egui::Vec2,mods:egui::Modifiers)->bool {
        let Some(surface)=self.screen.areas.get(area) else{return false;};
        if !matches!(surface.kind.as_str(),"DOPESHEET_EDITOR"|"GRAPH_EDITOR"|"NLA_EDITOR"|"SEQUENCE_EDITOR"|"CLIP_EDITOR"){return false;}
        let mut region=self.region_at(area,pos);
        if !matches!(region,"WINDOW"|"PREVIEW"|"CHANNELS"){return false;}
        // The channel list scrolls with the timeline; Blender locks their vertical views.
        let channels=region=="CHANNELS";
        if channels{region="WINDOW";}
        let user_keys=self.user_keys.clone();
        let bindings=if unit==egui::MouseWheelUnit::Point&&surface.kind!="CLIP_EDITOR" {
            // Trackpads report pixels: the Python keymap's TRACKPADPAN is view2d.pan.
            vec![("view2d.pan",json!({"deltax":(-delta.x).round() as i32,"deltay":delta.y.round() as i32}))]
        }else if unit==egui::MouseWheelUnit::Point {
            vec![("clip.view_pan",json!({"offset":[-delta.x,delta.y]}))]
        }else{
            let key=if delta.x.abs()>delta.y.abs(){
                if delta.x>0.{"WHEELLEFTMOUSE"}else{"WHEELRIGHTMOUSE"}
            }else if delta.y>0.{"WHEELUPMOUSE"}
            else if delta.y<0.{"WHEELDOWNMOUSE"}
            else{return false;};
            keymap::wheel_bindings(&user_keys,keymap::Stroke::device(key,mods),&surface.kind,&surface.subtype,
                &self.screen.mode,&self.screen.object,region,!channels).into_iter().map(|b|(b.id,b.args())).collect()
        };
        let Some((first,args))=bindings.first().cloned() else{return false;};
        let mut action=Action::new(first,args,area,"INVOKE_DEFAULT");action.region=region;
        let members=self.event_members(ctx,area,region);
        let calls=Value::Array(bindings.iter().map(|(id,args)|json!({"id":id,"args":args})).collect());
        let serial=self.client.queue_operator(first,calls,OpContext{area,region,exec:"INVOKE_DEFAULT",members},None,None);
        self.pending_ops.insert(serial,action);
        true
    }

    fn keyboard(&mut self,ctx:&Context,stroke:keymap::Stroke,pressed:bool)->bool {
        let release=self.key_gesture.filter(|pending|!pressed&&pending.stroke.key==stroke.key);
        if release.is_some()||pressed&&self.held!=stroke.key{self.key_gesture=None;}
        let repeat=pressed&&self.held==stroke.key;
        self.held=if pressed{stroke.key}else if self.held==stroke.key{""}else{self.held};
        if let Some(gesture)=release.filter(|gesture|gesture.click)
            &&self.keyboard_at(ctx,gesture.stroke.gesture("CLICK"),gesture.area,Some(gesture.position))
        {return true;}
        let area=self.active_area;
        let point=ctx.pointer_hover_pos();
        if self.keyboard_at(ctx,stroke,area,point){return true;}
        if !pressed||repeat{return false;}
        let Some(position)=point else{return false;};
        let Some(surface)=self.screen.areas.get(area) else{return false;};
        let region=self.region_at(area,position);
        let tool=self.panes.get(&self.screen.screen).and_then(|panes|panes.get(area))
            .and_then(|pane|pane.editor.active_tool_keymap());
        let has=|state|!keymap::bindings(&self.user_keys,stroke.gesture(state),&surface.kind,&surface.subtype,
            &self.screen.mode,&self.screen.object,region,tool).is_empty();
        let click=has("CLICK");
        let drag=has("CLICK_DRAG");
        if click||drag{self.key_gesture=Some(KeyGesture{stroke,area,position,drag,click});}
        false
    }

    fn keyboard_at(&mut self,ctx:&Context,stroke:keymap::Stroke,area:usize,pointer:Option<Pos2>)->bool {
        let Some(surface)=self.screen.areas.get(area) else{return false;};
        let region=pointer.map_or("WINDOW",|p|self.region_at(area,p));
        let pane=self.panes.get_mut(&self.screen.screen).and_then(|panes|panes.get_mut(area));
        let tool=pane.as_ref().and_then(|pane|pane.editor.active_tool_keymap());
        let user_keys=self.user_keys.clone();
        let bindings=keymap::bindings(&user_keys,stroke,&surface.kind,&surface.subtype,&self.screen.mode,&self.screen.object,region,tool);
        let Some(&first)=bindings.first()else{return false;};
        let mut action=Action::new(first.id,first.args(),area,"INVOKE_DEFAULT");action.region=region;
        let mut pane=pane;
        if pane.as_mut().is_some_and(|pane|first.id.ends_with(".start_filter")&&pane.editor.focus_filter()
            ||stroke.state=="PRESS"&&pane.editor.begin_editor_transform(first.id,&action.args,region,pointer,None)) {
            ctx.request_repaint();
            return true;
        }
        if let Some(kind)=keymap::TransformKind::from_id(first.id) {
            if let Some(rect)=self.projection.map(|p|p.area(surface)) {
                self.transform=Some(keymap::Transform::new(kind,area,pointer.unwrap_or_else(||rect.center()),rect));
                return true;
            }
        }
        if bindings.len()==1||matches!(first.id,"wm.search_menu"|"wm.search_operator"|"screen.redo_last"|"wm.window_fullscreen_toggle"|"wm.quit_blender") {
            self.command(ctx,action);
        } else {
            let members=self.event_members(ctx,area,region);
            let calls=Value::Array(bindings.iter().map(|b|json!({"id":b.id,"args":b.args()})).collect());
            let serial=self.client.queue_operator(first.id,calls,OpContext{area,region,exec:"INVOKE_DEFAULT",members},None,None);
            self.pending_ops.insert(serial,action);
        }
        true
    }

    fn pointer_event(&mut self,ctx:&Context,event:&Event,mods:egui::Modifiers)->bool {
        use egui::PointerButton::{Primary,Secondary,Middle,Extra1,Extra2};
        let buttons=[Primary,Secondary,Middle,Extra1,Extra2];
        match *event {
            Event::WindowFocused(false)|Event::PointerGone=>{
                self.pointer_presses=[None;5];
                self.key_gesture=None;
            }
            Event::PointerButton{pos,button,pressed,modifiers}=>{
                let index=button as usize;
                if pressed {
                    self.key_gesture=None;
                    let press=self.area_at(pos).filter(|&area|!self.header_at(area,pos))
                        .map(|area|PointerPress{area,position:pos,dragged:false});
                    self.pointer_presses[index]=press;
                    if let Some(press)=press {
                        let stroke=keymap::Stroke::pointer(button,"PRESS",modifiers,self.held,"");
                        return self.pointer_binding(ctx,press.area,stroke,press.position,pos);
                    }
                } else if let Some(press)=self.pointer_presses[index].take() {
                    if !press.dragged {
                        let double=ctx.input(|i|i.pointer.button_double_clicked(button));
                        for state in [if double{"DOUBLE_CLICK"}else{"CLICK"},"RELEASE"] {
                            let stroke=keymap::Stroke::pointer(button,state,modifiers,self.held,"");
                            if self.pointer_binding(ctx,press.area,stroke,press.position,pos){return true;}
                        }
                    } else {
                        let stroke=keymap::Stroke::pointer(button,"RELEASE",modifiers,self.held,"");
                        return self.pointer_binding(ctx,press.area,stroke,press.position,pos);
                    }
                }
            }
            Event::PointerMoved(pos)=>{
                if let Some(gesture)=self.key_gesture.filter(|pending|pending.drag&&pos.distance_sq(pending.position)>=16.) {
                    self.key_gesture=None;
                    if self.keyboard_at(ctx,gesture.stroke.gesture("CLICK_DRAG"),gesture.area,Some(gesture.position)){return true;}
                }
                for button in buttons {
                    let Some(press)=self.pointer_presses[button as usize].as_mut() else{continue;};
                    let delta=pos-press.position;
                    if press.dragged||delta.length_sq()<16. {continue;}
                    press.dragged=true;
                    let press=*press;
                    let octant=(delta.y.atan2(delta.x)/std::f32::consts::FRAC_PI_4).round() as i32;
                    let direction=["EAST","SOUTH_EAST","SOUTH","SOUTH_WEST","WEST","NORTH_WEST","NORTH","NORTH_EAST"][octant.rem_euclid(8) as usize];
                    let stroke=keymap::Stroke::pointer(button,"CLICK_DRAG",mods,self.held,direction);
                    if self.pointer_binding(ctx,press.area,stroke,press.position,pos){return true;}
                }
            }
            Event::MouseWheel{unit,delta,modifiers,..}=>{
                if let Some(pos)=ctx.pointer_hover_pos()
                    && let Some(area)=self.area_at(pos).filter(|&area|!self.header_at(area,pos))
                {
                    if self.view_wheel(ctx,area,pos,unit,delta,modifiers){return true;}
                    if let Some(stroke)=keymap::Stroke::event(event,self.held){
                        return self.pointer_binding(ctx,area,stroke,pos,pos);
                    }
                }
            }
            _=>{}
        }
        false
    }

    fn pointer_binding(&mut self,ctx:&Context,area:usize,stroke:keymap::Stroke,origin:Pos2,end:Pos2)->bool {
        if self.region_at(area,origin)!="WINDOW"{return false;}
        let Some(pane)=self.panes.get(&self.screen.screen).and_then(|panes|panes.get(area)) else{return false;};
        let Some(tool)=pane.editor.active_tool_keymap() else{return false;};
        let Some(binding)=keymap::tool_binding(&self.user_keys,stroke,tool) else{return false;};
        if pane.editor.owns_pointer_binding(binding.id){return false;}
        let mut action=Action::new(binding.id,binding.args(),area,"INVOKE_DEFAULT");
        action.members=self.event_members(ctx,area,"WINDOW");
        if let Some((projection,surface))=self.projection.zip(self.screen.areas.get(area)) {
            let start=projection.inverse(origin);
            let end=projection.inverse(end);
            let bounds=surface.regions.iter().find(|r|r.kind=="WINDOW").and_then(|r|r.bounds).unwrap_or(surface.extent);
            let event=&mut action.members["event"];
            event["type"]=stroke.key.into();
            event["mouse_region_x"]=(start[0]-bounds[0]).into();
            event["mouse_region_y"]=(start[1]-bounds[1]).into();
            event["end_mouse_region_x"]=(end[0]-bounds[0]).into();
            event["end_mouse_region_y"]=(end[1]-bounds[1]).into();
        }
        self.command(ctx,action);
        true
    }

    fn drops(&mut self,ctx:&Context) {
        if self.file.is_some()||self.client.is_disconnected(){return;}
        let paths=ctx.input(|i|i.raw.dropped_files.iter().filter_map(|file|{let p=file.path();(!p.as_os_str().is_empty()).then(||p.to_owned())}).collect::<Vec<_>>());
        for path in paths {
            let ext=path.extension().and_then(|e|e.to_str()).unwrap_or("").to_ascii_lowercase();
            let id=match ext.as_str(){
                "blend"=>"wm.open_mainfile","obj"=>"wm.obj_import","ply"=>"wm.ply_import","stl"=>"wm.stl_import",
                "abc"=>"wm.alembic_import","usd"|"usda"|"usdc"|"usdz"=>"wm.usd_import","fbx"=>"wm.fbx_import",
                "glb"|"gltf"=>"import_scene.gltf","svg"=>"wm.grease_pencil_import_svg",
                "png"|"jpg"|"jpeg"|"exr"|"hdr"|"tga"|"webp"|"tif"|"bmp"=>"image.open",
                "py"|"js"|"txt"|"md"=>"text.open",_=>{
                    self.status(format!("No file handler for {}",path.display()),true);continue;
                }
            };
            if let Some(filepath)=path.to_str() {
                self.command(ctx,Action::new(id,json!({"filepath":filepath}),self.active_area,"INVOKE_DEFAULT"));
            } else {self.status("The dropped path cannot be represented as text",true);}
        }
    }

    fn stop_playback(&mut self) {
        self.next_frame=None;
        self.playback_owner=None;
        if self.audio_clock.take().is_some(){self.audio.stop();}
    }

    fn audio_playback(&mut self,ctx:&Context,schedule:AudioSchedule)->Result<(),String> {
        if self.audio_clock.as_ref().is_none_or(|clock|clock.schedule!=schedule) {
            self.audio.start(self.screen.frame,schedule.fps,schedule.range,schedule.reverse)?;
            self.audio_clock=Some(AudioClock{schedule,observed_frame:self.screen.frame,submitted_frame:None});
        }
        let clock=self.audio_clock.as_mut().unwrap();
        if self.screen.frame!=clock.observed_frame {
            if clock.submitted_frame.take()!=Some(self.screen.frame) {self.audio.seek(self.screen.frame);}
            clock.observed_frame=self.screen.frame;
        }
        let socket=self.client.socket().ok_or("The audio session disconnected")?;
        self.audio.pump(schedule.area,socket,ctx)?;
        if let Some(frame)=self.audio.frame()
            && frame!=self.screen.frame && clock.submitted_frame.is_none()
            && self.client.tick(frame,true)
        { clock.submitted_frame=Some(frame); }
        ctx.request_repaint_after(Duration::from_secs_f64(0.5/schedule.fps));
        Ok(())
    }

    fn playback(&mut self,ctx:&Context) {
        let owner=self.client.window();
        if self.playback_owner.is_some_and(|window|window!=owner) {return;}
        let Some(playback)=self.screen.playback.filter(|_|!self.paused_by_error&&!self.client.is_disconnected()) else {
            self.stop_playback();
            return;
        };
        let fps=self.screen.fps;
        if !fps.is_finite()||fps<=0.0{return;}
        self.playback_owner=Some(owner);
        if self.screen.sync_mode=="AUDIO_SYNC"&&playback.sync.is_none() {
            self.next_frame=None;
            let schedule=AudioSchedule{scene:self.screen.scene,
                area:self.screen.areas.iter().find(|area|area.kind=="SEQUENCE_EDITOR").map_or(0,|area|area.id),
                fps,range:self.screen.range,reverse:playback.reverse};
            if let Err(error)=self.audio_playback(ctx,schedule) {
                self.stop_playback();
                self.status(error,true);
                self.paused_by_error=true;
            }
            return;
        }
        if self.audio_clock.take().is_some(){self.audio.stop();}
        let frame_drop=playback.sync.unwrap_or(self.screen.sync_mode=="FRAME_DROP");
        let period=Duration::from_secs_f64(1.0/fps);
        let now=Instant::now();
        let next=*self.next_frame.get_or_insert(now+period);
        let mut wake=next;
        if now>=next {
            let steps=if frame_drop {(((now-next).as_secs_f64()*fps) as i32).saturating_add(1)}else{1};
            let direction=if playback.reverse{-1}else{1};
            let sent=self.client.tick(direction*steps,false);
            if sent {self.next_frame=Some(if frame_drop{next+period*steps as u32}else{now+period});}
            wake=self.next_frame.filter(|deadline|*deadline>now).unwrap_or(now+period);
        }
        ctx.request_repaint_after(wake.saturating_duration_since(now));
    }

    fn swap_window_ui(&mut self,view:&mut WindowUi) {
        macro_rules! swap {
            ($($field:ident),* $(,)?)=>{$(std::mem::swap(&mut self.$field,&mut view.$field);)*};
        }
        swap!(screen,screen_serial,panes,projection,seams,active_area,popup,search,file,waiting_dialogs,
              redo,capture,transform,held,fluid_preset,pointer_presses,key_gesture);
    }

    fn child_windows(&mut self,ctx:&Context) {
        if self.client.is_disconnected(){return;}
        let root_bounds=self.root_window.and_then(|root|self.windows.iter().find(|window|window.id==root)).map(|window|window.bounds);
        let root_pos=ctx.input(|input|input.viewport().outer_rect.map(|rect|rect.min));
        // Immediate viewports borrow the app synchronously; only move the records, not their contents.
        let windows=std::mem::take(&mut self.windows);
        let root_window=self.root_window;
        for window in windows.iter().filter(|window|Some(window.id)!=root_window) {
            let id=egui::ViewportId::from_hash_of(("studio.wmWindow",window.id));
            let [x,y,width,height]=window.bounds;
            let mut builder=egui::ViewportBuilder::default().with_title(&window.title)
                .with_inner_size([width.max(160) as f32,height.max(120) as f32]);
            if let Some((bounds,pos))=root_bounds.zip(root_pos) {
                let [left,bottom,_,root_height]=bounds;
                builder=builder.with_position(pos+vec2((x-left) as f32,(bottom+root_height-y-height) as f32));
            }
            let mut view=self.windows_ui.remove(&window.id).unwrap_or_default();
            let previous=self.client.scope(Some(window.id));
            self.swap_window_ui(&mut view);
            ctx.show_viewport_immediate(id,builder,|ui,class|{
                let viewport=ui.ctx().clone();
                self.ingest_window(&viewport);
                let close=if class==egui::ViewportClass::EmbeddedWindow {
                    ui.button("Close").clicked()
                } else { ui.input(|i|i.viewport().close_requested()) };
                if close {
                    if class!=egui::ViewportClass::EmbeddedWindow {viewport.send_viewport_cmd(ViewportCommand::CancelClose);}
                    self.dispatch(Action::new("wm.window_close",json!({}),self.active_area,"INVOKE_DEFAULT"),None,false);
                }
                self.draw_window(ui,window.parent.is_none());
                self.playback(&viewport);
            });
            self.swap_window_ui(&mut view);
            self.client.scope(previous);
            self.windows_ui.insert(window.id,view);
        }
        self.windows=windows;
    }

    fn service_scroll(&mut self,ctx:&Context) {
        let owner=self.client.window();
        let now=Instant::now();
        let areas=&self.screen.areas;
        let client=&mut self.client;
        self.scroll.retain(|&(window,id),timer|{
            if window!=owner{return true;}
            let Some(area)=areas.iter().position(|area|area.id==id&&area.kind=="FILE_BROWSER")else{return false;};
            if timer.pending.is_some(){return true;}
            if timer.next>now {
                ctx.request_repaint_after(timer.next-now);
            } else {
                let members=json!({"__studioArea":id,"event":{"type":"TIMER","timer_id":timer.timer}});
                timer.pending=Some(client.queue_operator("file.smoothscroll",json!([{"id":"file.smoothscroll","args":{}}]),
                    OpContext{area,region:"WINDOW",exec:"INVOKE_DEFAULT",members},None,None));
                timer.next=now+timer.interval;
            }
            true
        });
    }

    fn service_radial(&mut self,ui:&Ui)->bool {
        let owner=self.client.window();
        let Some(radial)=self.radial.get_mut(&owner)else{return false;};
        let Some(area)=self.screen.areas.iter().position(|area|area.id==radial.area)else{
            self.radial.remove(&owner);return false;
        };
        let (pointer,mods,ending)=ui.input(|i|{
            let ending=if !i.focused||i.key_pressed(Key::Escape)||i.pointer.secondary_pressed(){Some("ESC")}
                else if i.key_pressed(Key::Enter){Some("ENTER")}
                else if i.pointer.primary_pressed()
                    ||radial.args["release_confirm"]==true&&i.pointer.button_released(egui::PointerButton::Primary){Some("LEFTMOUSE")}
                else{None};
            (i.pointer.latest_pos().unwrap_or(radial.anchor),i.modifiers,ending)
        });
        radial.ending=radial.ending.or(ending);
        let painter=ui.painter();
        painter.circle_stroke(radial.anchor,radial.anchor.distance(pointer).max(6.),Stroke::new(1.,theme::SELECTED));
        painter.line_segment([radial.anchor,pointer],Stroke::new(1.,theme::SELECTED));
        painter.text(radial.anchor+vec2(0.,18.),Align2::CENTER_TOP,format!("{}  ·  Start: {:.3}",radial.path,radial.value),
            FontId::proportional(12.),theme::FOREGROUND);
        if radial.pending.is_some(){return true;}
        let Some(map)=self.projection else{return true;};
        let point=map.inverse(pointer);
        let sample=(point,mods.shift,mods.ctrl);
        let event=if let Some(event)=radial.ending {event}
            else if radial.last==Some(sample){""
            }else{"MOUSEMOVE"};
        if event.is_empty(){return true;}
        radial.last=Some(sample);
        let members=json!({"__studioArea":radial.area,"event":{"type":event,"x":point[0],"y":point[1],
            "shift":mods.shift,"ctrl":mods.ctrl,"alt":mods.alt}});
        radial.pending=Some(self.client.queue_operator("wm.radial_control",json!([{"id":"wm.radial_control","args":radial.args}]),
            OpContext{area,region:"WINDOW",exec:"INVOKE_DEFAULT",members},None,None));
        true
    }

    fn service_autosave(&mut self,ctx:&Context) {
        if self.client.is_disconnected()||self.screen.autosave==0{self.autosave=None;return;}
        if !self.screen.dirty{return;}
        let now=Instant::now();
        let minutes=self.screen.autosave.clamp(1,60);
        let (_,due)=*self.autosave.get_or_insert((minutes,now));
        let next=if self.autosave.is_some_and(|(old,_)|old!=minutes){now}else{due};
        let modal=self.file.is_some()||self.capture.is_some()||self.transform.is_some()||!self.radial.is_empty()
            ||self.panes.get(&self.screen.screen).is_some_and(|panes|panes.iter().any(|p|p.editor.transform_active()))
            ||self.windows_ui.values().any(|window|window.file.is_some()||window.capture.is_some()||window.transform.is_some()
                ||window.panes.values().flatten().any(|p|p.editor.transform_active()));
        let next=if now>=next {
            if modal {now+Duration::from_secs(1)}
            else {
                self.client.queue_operator("wm.save_auto_save",json!([{"id":"wm.save_auto_save","args":{}}]),
                    OpContext{area:self.active_area,region:"WINDOW",exec:"INVOKE_DEFAULT",members:json!({"event":{"type":"TIMERAUTOSAVE"}})},
                    None,None);
                now+Duration::from_secs(60*minutes)
            }
        }else{next};
        self.autosave=Some((minutes,next));
        ctx.request_repaint_after(next-now);
    }

    fn draw_window(&mut self,ui:&mut Ui,main:bool) {
        let owner=self.client.window();
        let started=self.redraw_timers.contains_key(&owner).then(Instant::now);
        self.draw_window_contents(ui,main);
        crate::layout_data::flush_gestures(ui,&mut self.client);
        if let Some(started)=started&&let Some(timer)=self.redraw_timers.get_mut(&owner){
            let cpu=started.elapsed();
            let ctx=ui.ctx();
            let viewport_ready=!self.screen.areas.iter().any(|area|area.kind=="VIEW_3D")
                ||crate::view3d::Session::get(ctx,owner).is_some_and(|session|session.ready_at(self.client.revision()));
            if let Some(outcome)=timer.advance(ctx,&mut self.client,&self.screen,cpu,self.timed_area,viewport_ready){
                self.redraw_timers.remove(&owner);
                match outcome{Ok(report)=>self.status(report,false),Err(error)=>self.status(error,true)}
            }
        }
    }

    fn draw_window_contents(&mut self,ui:&mut Ui,main:bool) {
        let ctx=ui.ctx().clone();
        ctx.data_mut(|data|data.insert_temp(Id::new("studio.recent"),self.recent.clone()));
        if main {self.topbar(ui);self.statusbar(ui);}
        let available=ui.available_rect_before_wrap();
        self.draw_areas(ui,available);
        if let Some(drag)=egui::DragAndDrop::payload::<crate::editors::files::AssetDrag>(&ctx)
            && let Some(pos)=ctx.pointer_hover_pos()
        {
            if let Some(area)=self.area_at(pos).filter(|&area|self.screen.areas[area].kind=="VIEW_3D"
                &&self.region_at(area,pos)=="WINDOW")
            {
                ctx.set_cursor_icon(CursorIcon::Grabbing);
                if ctx.input(|i|i.pointer.button_released(egui::PointerButton::Primary)) {
                    egui::DragAndDrop::take_payload::<crate::editors::files::AssetDrag>(&ctx);
                    let event=self.event_members(&ctx,area,"WINDOW")["event"].clone();
                    drag.drop_in_view(&mut self.client,self.screen.areas[area].id,event);
                } else {
                    egui::Tooltip::always_open(ctx.clone(),ctx.layer_id_at(pos).unwrap_or(ui.layer_id()),
                        Id::new("studio.asset.drop"),egui::PopupAnchor::Pointer).show(|ui|{ui.label(drag.label());});
                }
            } else {
                ctx.set_cursor_icon(CursorIcon::NotAllowed);
            }
        }
        if !self.client.is_disconnected(){
            self.service_scroll(&ctx);
            if self.service_radial(ui){return;}
        }
        if let Some(capture)=self.capture.take() {
            match capture.show(&ctx) {
                capture::Outcome::Pending(capture)=>self.capture=Some(capture),
                capture::Outcome::Cancelled=>{},
                capture::Outcome::Ready(action,root)=>{self.dispatch(action,root,false);}
                capture::Outcome::Failed(error)=>self.status(error,true),
            }
            return;
        }
        self.input(&ctx);self.drops(&ctx);self.overlay(&ctx);
        if let Some(t)=&self.transform {
            ui.painter().line_segment([t.origin,t.pointer],Stroke::new(1.0,theme::SELECTED));
            let rectangle=Rect::from_min_size(t.pointer+vec2(12.,8.),vec2(208.,theme::UNIT));
            ui.painter().rect_filled(rectangle,4.0,theme::TOP);
            ui.painter().text(rectangle.left_center()+vec2(6.,0.),Align2::LEFT_CENTER,t.status(),FontId::proportional(11.),theme::FOREGROUND);
        }
    }
}

impl Studio {
    fn driver_ready(&self,ctx:&Context)->bool {
        self.screen_serial!=0&&self.pending_ops.is_empty()&&!self.client.queries_pending()
            &&self.redraw_timers.is_empty()
            && (!self.screen.areas.iter().any(|area|area.kind=="VIEW_3D")
                ||crate::view3d::Session::get(ctx,self.client.window()).is_some_and(|session|session.ready_at(self.client.revision())))
    }
}

impl eframe::App for Studio {
    fn raw_input_hook(&mut self,ctx:&Context,raw:&mut egui::RawInput) {
        if crate::view3d::perf_enabled() {
            for event in &raw.events {
                match event {
                    Event::PointerButton { button:PointerButton::Primary,pressed,.. } =>
                        eprintln!("BA_STUDIO_INPUT primary={}",u8::from(*pressed)),
                    Event::Key { key:key @ (Key::Tab|Key::A|Key::B|Key::G|Key::Enter),pressed:true,.. } =>
                        eprintln!("BA_STUDIO_INPUT key={key:?}"),
                    _=>{}
                }
            }
        }
        if let Some(driver)=&mut self.driver{driver.raw(ctx,raw,&self.input);}
    }

    fn ui(&mut self,ui:&mut Ui,_frame:&mut eframe::Frame) {
        let ctx=ui.ctx().clone();
        self.ingest(&ctx);
        if ctx.input(|input|input.viewport().close_requested()) && !self.closing_root && !self.client.is_disconnected() {
            ctx.send_viewport_cmd(ViewportCommand::CancelClose);
            self.dispatch(Action::new("wm.window_close",json!({}),self.active_area,"INVOKE_DEFAULT"),None,false);
        }
        self.service_jobs(&ctx);
        self.draw_window(ui,true);
        self.playback(&ctx);
        self.child_windows(&ctx);
        self.service_autosave(&ctx);
        if let Some(driver)=self.driver.take(){self.driver=driver.frame(self,&ctx);}
        self.client.flush();
    }
}

use serde::Deserialize;

fn split(index:usize,vertical:bool,factor:f32)->Action {
    Action::new("screen.area_split",json!({"direction":if vertical{"VERTICAL"}else{"HORIZONTAL"},"factor":factor}),index,"EXEC_DEFAULT")
}

fn join(source:usize,target:usize,screen:&Snapshot)->Action {
    let center=|i:usize|{let c=screen.areas[i].raw_rect().center();[c.x as i32,c.y as i32]};
    Action::new("screen.area_join",json!({"source_xy":center(source),"target_xy":center(target)}),source,"EXEC_DEFAULT")
}

fn area_menu(ui:&mut Ui,index:usize,actions:&mut Vec<Action>) {
    for (title,entry) in [
        ("Vertical Split",split(index,true,0.5)),("Horizontal Split",split(index,false,0.5)),
        ("Duplicate Area into New Window",Action::new("screen.area_dupli",json!({}),index,"EXEC_DEFAULT")),
        ("Toggle Maximize Area",Action::new("screen.screen_full_area",json!({"use_hide_panels":false}),index,"EXEC_DEFAULT")),
        ("Toggle Fullscreen Area",Action::new("screen.screen_full_area",json!({"use_hide_panels":true}),index,"EXEC_DEFAULT")),
    ] { if ui.button(title).clicked(){actions.push(entry);ui.close();} }
}

fn draw_seam(ui:&mut Ui,map:Projection,seam:Seam,idx:usize,screen:&Snapshot,actions:&mut Vec<Action>) {
    let split_rect=Rect::from_two_pos(map.point(seam.raw.min),map.point(seam.raw.max));
    let hitbox=split_rect.expand2(if seam.vertical{vec2(3.0,0.0)}else{vec2(0.0,3.0)});
    let resp=ui.interact(hitbox,Id::new((&screen.screen,"seam",idx)),Sense::click_and_drag());
    let resp=resp.on_hover_cursor(if seam.vertical{CursorIcon::ResizeHorizontal}else{CursorIcon::ResizeVertical});
    if let Some(delta)=resp.total_drag_delta() {
        if let Some(pointer)=resp.interact_pointer_pos() {
            ui.data_mut(|data|data.insert_temp(resp.id,pointer-delta));
        }
        ui.painter().rect_filled(hitbox.translate(if seam.vertical{vec2(delta.x,0.)}else{vec2(0.,delta.y)}),0.0,theme::SELECTED);
    }
    resp.context_menu(|ui| {
        area_menu(ui,seam.a,actions);ui.separator();
        for source in [seam.a,seam.b] {
            let target=if source==seam.a{seam.b}else{seam.a};
            if ui.button(format!("Join into {}",layout::area_label(&screen.areas[target]))).clicked(){actions.push(join(source,target,screen));ui.close();}
        }
        if ui.button("Swap Areas").clicked(){actions.push(Action::new("screen.area_swap",json!({"cursor":seam.cursor()}),seam.a,"EXEC_DEFAULT"));ui.close();}
    });
    if resp.drag_stopped_by(PointerButton::Primary) {
        let origin=ui.data_mut(|data|data.remove_temp::<Pos2>(resp.id));
        if let (Some(origin),Some(pointer))=(origin,resp.interact_pointer_pos().or_else(||ui.input(|i|i.pointer.latest_pos()))) {
            let [ox,oy]=map.inverse(origin);let [dx,dy]=map.inverse(pointer);
            let [x,y]=seam.cursor();
            let step=if seam.vertical{dx-ox}else{dy-oy};
            if step!=0 {actions.push(Action::new("screen.area_move",json!({"x":x,"y":y,"delta":step,"snap":ui.input(|i|i.modifiers.ctrl)}),seam.a,"EXEC_DEFAULT"));}
        }
    }
}
