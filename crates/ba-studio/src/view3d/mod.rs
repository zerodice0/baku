mod camera;
mod controls;
mod edit_preview;
mod gpu;
mod native_transform;
mod placement;
mod rendered;
mod tools;
mod transport;

use eframe::wgpu::TextureFormat;
use std::{collections::HashMap,path::PathBuf,sync::{Arc,Weak}};
use transport::{Endpoint,Feed,Scene};

pub(crate) fn perf_enabled()->bool {
    static ENABLED:std::sync::LazyLock<bool>=std::sync::LazyLock::new(||std::env::var_os("BA_STUDIO_VIEWPORT_PERF").is_some());
    *ENABLED
}

pub(crate) fn input_operator(params:&serde_json::Value)->Option<&str> {
    let id=params.get("calls")?.as_array()?.first()?.get("id")?.as_str()?;
    (id.starts_with("view3d.select") || matches!(id,"object.mode_set"|"object.editmode_toggle"|"mesh.select_all")).then_some(id)
}

pub(crate) fn perf_operator(params:&serde_json::Value)->Option<&str> {
    if perf_enabled() {input_operator(params)} else {None}
}

#[derive(Clone)]
struct FrameSample {
    frame: u64,
    scene: Option<Arc<Scene>>,
    error: Option<Arc<str>>,
}

#[derive(Clone)]
pub(crate) struct Session {
    pub(crate) format: TextureFormat,
    window:Option<u64>,
    feed: Feed,
    endpoint: Arc<Endpoint>,
    frame:Arc<std::sync::Mutex<Option<FrameSample>>>,
}

struct Sessions {
    format: TextureFormat,
    endpoint:Arc<Endpoint>,
    wake:Weak<egui::Context>,
    windows:HashMap<Option<u64>,Session>,
}

fn sessions_id()->egui::Id {egui::Id::new("baku.viewport.sessions")}

pub(crate) fn retain_windows(ctx:&egui::Context,live:impl Fn(u64)->bool){
    if let Some(sessions)=ctx.data(|data|data.get_temp::<Arc<std::sync::Mutex<Sessions>>>(sessions_id())){
        sessions.lock().unwrap().windows.retain(|window,_|window.is_some_and(&live));
    }
}
pub fn configure(ctx: &egui::Context, format: TextureFormat, path: PathBuf, token: Option<String>, _session: String) -> Arc<egui::Context> {
    let wake=Arc::new(ctx.clone());
    let sessions=Sessions{format,endpoint:Arc::new(Endpoint{path,token}),wake:Arc::downgrade(&wake),windows:HashMap::new()};
    ctx.data_mut(|data|data.insert_temp(sessions_id(),Arc::new(std::sync::Mutex::new(sessions))));
    ctx.request_repaint();
    wake
}

impl Session {
    pub(crate) fn get(ctx:&egui::Context,window:Option<u64>)->Option<Self> {
        let sessions=ctx.data(|data|data.get_temp::<Arc<std::sync::Mutex<Sessions>>>(sessions_id()))?;
        let mut sessions=sessions.lock().unwrap();
        let Sessions{format,endpoint,wake,windows}=&mut *sessions;
        Some(windows.entry(window).or_insert_with(||Self{format:*format,window,
            feed:Feed::connect(endpoint.path.clone(),endpoint.token.clone(),window,wake.clone()),endpoint:endpoint.clone(),
            frame:Arc::new(std::sync::Mutex::new(None))}).clone())
    }

    pub(crate) fn ready_at(&self,revision:u64)->bool {
        self.feed.latest().0.is_some_and(|scene|scene.ready && scene.revision>=revision)
    }

    fn sample(&self, ctx: &egui::Context) -> (Option<Arc<Scene>>, Option<Arc<str>>) {
        let frame = ctx.cumulative_pass_nr();
        let mut cached=self.frame.lock().unwrap();
        if let Some(sample)=cached.as_ref().filter(|sample|sample.frame==frame){
            return (sample.scene.clone(),sample.error.clone());
        }
        let (scene,error)=self.feed.latest();
        *cached=Some(FrameSample{frame,scene:scene.clone(),error:error.clone()});
        (scene,error)
    }
}

pub(crate) use controls::Viewport;
