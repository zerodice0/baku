//! The session as the editors see it. One worker preserves mutation order.

use serde_json::{Value, json};
use std::collections::{HashMap,VecDeque};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};

#[derive(Clone)]
pub struct Socket {
    pub path: PathBuf,
    pub token: Option<String>,
    pub session: String,
}

#[derive(serde::Deserialize)]
pub struct EditorRequest {
    pub source: String,
    pub kind: String,
    #[serde(default)]
    pub name: String,
    pub position: Option<[i32; 2]>,
    pub area: Option<u64>,
    pub area_index: Option<usize>,
    #[serde(default)]
    pub window: Option<u64>,
    #[serde(default)]
    pub data: Value,
}

#[derive(serde::Deserialize)]
pub(crate) struct RunningJob {
    pub id: u64,
    pub operator: String,
    pub progress: f32,
}

#[derive(Default)]
pub struct JobStatus {
    pub(crate) running: Vec<RunningJob>,
    pub(crate) error: Option<String>,
}

pub struct OpContext<'a> {
    pub area: usize,
    pub region: &'a str,
    pub exec: &'a str,
    pub members: Value,
}

/// One property write of a gesture. `owner` is an expression for the data that holds it.
#[derive(Clone)]
pub(crate) struct Write {
    pub owner: String,
    pub property: String,
    pub index: Option<usize>,
    pub value: Value,
    /// `value` is an expression for the data to point at.
    pub expression: bool,
}

impl Write {
    pub(crate) fn new(owner: &str, property: &str, value: Value) -> Self {
        Self { owner: owner.to_owned(), property: property.to_owned(), index: None, value, expression: false }
    }
}

// Like Blender's buttons, a write pushes one undo step unless it only touches
// screens, window managers, workspaces or preferences.
const WRITE: &str = r#"
const s=C.window?.screen;
const writes=params.writes.map(([o,p,i,v,x])=>[eval(o),p,i,x?eval(v):v]);
const undo=!!s&&writes.some(([o])=>{const id=o?.id_data;
    return !!id&&!['SCREEN','WINDOWMANAGER','WORKSPACE'].includes(id.id_type)});
if(undo)s._studio_history=false;
for(const [o,p,i,v] of writes){if(i===null)o[p]=v;else o[p][i]=v;}
if(undo)s._studio_history=true;"#;

/// What carries a request to the session. `script` runs a JavaScript body against `bpy`.
pub trait Backend: Send + 'static {
    fn script(&mut self, code: &str, params: &Value) -> Result<Value, String>;
    /// Interface records, `{params, etag}` each; the replies in the same order.
    fn ui(&mut self, requests: &[Value]) -> Result<Value, String>;
    /// Changes whenever the document does.
    fn revision(&mut self) -> Result<u64, String>;
    fn sync(&mut self) -> Result<u64, String> { self.revision() }
    fn take_socket(&mut self) -> Option<Socket> { None }
    fn take_editor_requests(&mut self) -> Vec<EditorRequest> { Vec::new() }
    fn disconnected(&self) -> bool { false }
    fn disconnect(&mut self) {}
    fn refresh_jobs(&mut self, _cancel:Option<u64>) -> Result<(),String> { Ok(()) }
    fn take_job_status(&mut self) -> Option<JobStatus> { None }
    fn cancel_file(&mut self, _operator: &str) -> Result<(), String> { Err("File dialog cancellation is not supported by this backend".into()) }
    fn rooted_script(&mut self, code: &str, params: &Value, _root: &std::path::Path) -> Result<Value, String> {
        self.script(code, params)
    }
}

#[derive(Clone,Copy,PartialEq,Eq)]
pub(crate) enum PanelReadScope { Contextual, MeshSelectionInvariant, SelectionInvariant }

impl PanelReadScope {
    fn survives_selection(self, mesh_only:bool)->bool {
        self==Self::SelectionInvariant || mesh_only && self==Self::MeshSelectionInvariant
    }
}

struct PanelRead {
    key:String,
    code:String,
    params:Value,
    ticket:u64,
    scope:PanelReadScope,
}

enum Job {
    Query { window:Option<u64>, key:String, code:String, params:Value, ticket:u64, epoch:Option<u64>, root:Option<PathBuf> },
    Panels { window:Option<u64>, reads:Vec<PanelRead> },
    Ui { window:Option<u64>, keys:Vec<(String,u64)>, requests:Vec<Value> },
    Edit { window:Option<u64>, serial:u64, label:String, code:String, params:Value, root:Option<PathBuf>,
        queued:Option<std::time::Instant>, selection:bool },
    Sync,
    Disconnect,
    Tick { window:Option<u64>,value:i32,absolute:bool },
    CancelFile(String),
    Jobs(Option<u64>),
    Nodes { window:Option<u64>, area:usize, socket:Socket },
}

/// Viewport input can pass panel refreshes, but not an explicit script read,
/// another edit, or a session operation. Running requests are not interrupted.
fn next_job(work:&Receiver<Job>,pending:&mut VecDeque<Job>)->Option<Job> {
    if pending.is_empty() {pending.push_back(work.recv().ok()?);}
    pending.extend(work.try_iter());
    let index=pending.iter().position(|job|!matches!(job,Job::Panels{..}|Job::Ui{..}|Job::Jobs(None)));
    if let Some(index)=index.filter(|&index|index>0)
        && matches!(&pending[index],Job::Edit{params,..} if crate::view3d::input_operator(params).is_some())
    {
        pending.remove(index)
    }else{
        pending.pop_front()
    }
}

fn read_panels(backend:&mut impl Backend,window:Option<u64>,reads:&mut [PanelRead])->Result<Value,String> {
    use std::fmt::Write;
    let mut code=String::from("const __studio_reads=params.reads;return [");
    let params=reads.iter_mut().enumerate().map(|(index,read)|{
        let _=write!(code,"(()=>{{try{{return {{value:((params)=>{{\n{}\n}})(__studio_reads[{index}])}};}}catch(error){{return {{error:String(error)}};}}}})(),",read.code);
        if read.params.is_null() {json!({})} else {std::mem::take(&mut read.params)}
    }).collect::<Vec<_>>();
    code.push_str("];");
    backend.script(&window_script(&code,window),&json!({"reads":params}))
}

fn viewport_selection(code:&str,params:&Value)->bool {
    code==CALL && params["studioRedo"]!=true
        && params["calls"].as_array().is_some_and(|calls|!calls.is_empty() && calls.iter().all(|call|{
            matches!(call["id"].as_str(),Some("view3d.select"|"view3d.select_box"|"view3d.select_circle"|
                "view3d.select_lasso"|"object.select_all"|"mesh.select_all"))
        }))
}

fn trace_background(kind:&str,label:&str,start:Option<std::time::Instant>) {
    if let Some(us)=start.map(|at|at.elapsed().as_micros()) {
        eprintln!("BA_STUDIO_BACKGROUND {kind}={label} us={us}");
    }
}

#[cfg(test)]
mod scheduling_tests {
    use super::*;

    #[test]
    fn viewport_edit_passes_layout_refresh_but_keeps_explicit_read_order() {
        let (send,receive)=channel();
        let ui=||Job::Ui{window:None,keys:vec![("properties".into(),0)],requests:vec![json!({})]};
        let panel=||Job::Panels{window:None,reads:vec![PanelRead{key:"timeline".into(),code:"return 1;".into(),
            params:Value::Null,ticket:0,scope:PanelReadScope::SelectionInvariant}]};
        let edit=||Job::Edit{window:None,serial:0,label:String::new(),code:String::new(),
            params:json!({"calls":[{"id":"view3d.select_box"}]}),root:None,queued:None,selection:true};
        let query=Job::Query{window:None,key:"inspect".into(),code:"return C.active_object?.name;".into(),
            params:Value::Null,ticket:0,epoch:None,root:None};
        for job in [ui(),panel(),edit(),ui(),query,edit()] {send.send(job).ok().unwrap();}
        let mut pending=VecDeque::new();
        assert!(matches!(next_job(&receive,&mut pending),Some(Job::Edit{..})));
        assert!(matches!(next_job(&receive,&mut pending),Some(Job::Ui{..})));
        assert!(matches!(next_job(&receive,&mut pending),Some(Job::Panels{..})));
        assert!(matches!(next_job(&receive,&mut pending),Some(Job::Ui{..})));
        assert!(matches!(next_job(&receive,&mut pending),Some(Job::Query{..})));
        assert!(matches!(next_job(&receive,&mut pending),Some(Job::Edit{..})));
    }
}

enum Outcome {
    Query(Option<u64>,String,u64,Option<u64>,Result<Value,String>),
    Panels(Option<u64>,Vec<PanelRead>,Result<Value,String>),
    Ui(Option<u64>,Vec<(String,u64)>,Result<Value,String>),
    Edit {serial:u64,label:String,result:Result<Value,String>,selection:bool,prior:Option<u64>},
    Sync(Result<u64, String>),
    Disconnected,
    Tick(Result<Value, String>),
    CancelFile(Result<(), String>),
    Jobs(Result<(), String>),
    Nodes(Option<u64>,usize,NodesResult),
}

struct Done {
    outcome: Outcome,
    revision: Option<u64>,
    socket: Option<Socket>,
    window: Option<u64>,
    requests: Vec<EditorRequest>,
    job_status: Option<JobStatus>,
    disconnected: bool,
}

struct Cached {
    value: Result<Value, String>,
    revision:u64,
    serial:u64,
    epoch:Option<u64>,
    /// The daemon's mark of an interface record, sent back so an unchanged one is not.
    etag:Option<u64>,
    scope:PanelReadScope,
}

#[derive(Default)]
struct WindowCache {
    values:HashMap<String,Cached>,
    pending:HashMap<String,u64>,
    /// Refreshes that have a current answer, but may receive an update from the session.
    refresh:std::collections::HashSet<String>,
    /// Interface records asked for in this frame.
    batch:Vec<(String,u64,Value)>,
    panel_reads:Vec<PanelRead>,
    defer_refresh:bool,
}

pub(crate) type NodesResult=Result<std::sync::Arc<ba_ui_rpc::bku2::studio::Doc>,String>;

#[derive(Default)]
struct NodesCached {
    value:Option<NodesResult>,
    revision:Option<u64>,
    serial:u64,
    pending:bool,
}

// The session has no `eval`; the owners and members of records are data paths.
const EVAL: &str = r#"globalThis.eval=path=>{
const steps=/([A-Za-z_]\w*)|\.get\(\s*("(?:[^"\\]|\\.)*")\s*\)|\.([A-Za-z_]\w*)|\[\s*("(?:[^"\\]|\\.)*"|'(?:[^'\\]|\\.)*'|-?\d+)\s*\]/y;
const key=t=>t[0]==='"'?JSON.parse(t):t[0]==="'"?t.slice(1,-1).replace(/\\(.)/g,"$1"):Number(t);
let value,at=0;const text=String(path);
while(at<text.length){
steps.lastIndex=at;const m=steps.exec(text);
if(m===null||(at===0)!==(m[1]!=null))throw Error("not a data path: "+text);
at=steps.lastIndex;
if(m[1]!=null){
    if(m[1]==="bpy")value=bpy;
    else if(m[1]==="D")value=D;
    else if(m[1]==="C")value=C;
    else throw Error("not a data path: "+text);
}else if(m[2]!=null)value=value.get(key(m[2]));else if(m[3]!=null)value=value[m[3]];
else{const k=key(m[4]);value=value[typeof k==="number"&&k<0?value.length+k:k];}
}
return value;};
"#;

fn window_script(code:&str,window:Option<u64>)->std::borrow::Cow<'_,str> {
    let code:std::borrow::Cow<'_,str>=if code.contains("eval(") {format!("{EVAL}{code}").into()} else {code.into()};
    match window {
        Some(id)=>{
            // Bodies that import modules need an async override callback.
            let (wait,function)=if code.contains("await ") {("await ","async ")} else {("","")};
            format!(r#"
const __studio_w=C.window_manager.windows.find(w=>w.session_uid==={id});
if(!__studio_w)throw Error('The editor window was closed');
return {wait}C.temp_override({{window:__studio_w}},{function}()=>{{
{code}
}});
"#).into()
        }
        None=>code,
    }
}

#[derive(Clone, Copy)]
pub(crate) struct SideRegionLayout {
    pub hidden: bool,
    pub alignment: u8,
    pub alpha: f32,
    pub sizex: i16,
}

pub struct Client {
    jobs: Sender<Job>,
    done: Receiver<Done>,
    cache: HashMap<Option<u64>, WindowCache>,
    window: Option<u64>,
    transform_region:Option<(u64,u64)>,
    area_bounds:Option<egui::Rect>,
    python_draw_spaces:Vec<String>,
    draw_regions:Vec<(&'static str,egui::Rect)>,
    side_region_styles:[Option<SideRegionLayout>;2],
    sync_pending: bool,
    socket_notice:bool,
    tick_pending: bool,
    jobs_pending: bool,
    running: Vec<RunningJob>,
    revision: u64,
    socket: Option<Socket>,
    editor_requests: Vec<EditorRequest>,
    response_serial: u64,
    request_serial: u64,
    report_ids: HashMap<usize,(u64,u64)>,
    pub(crate) layouts: crate::layout_data::Store,
    connection_error: Option<String>,
    disconnected: bool,
    /// Finished edits, oldest first, for the status bar and the info editor.
    pub reports: Vec<(String, Result<Value, String>)>,
    nodes: HashMap<(Option<u64>,usize),NodesCached>,
}

fn adjustable(id:&str)->bool {
    id.split_once('.').is_some_and(|(module,name)|{
        matches!(module,"mesh"|"transform"|"object"|"curve"|"uv"|"node"|"pose"|"armature"|"grease_pencil"|"action"|"graph")
            && !name.starts_with("view_")
            && !matches!(name,"select"|"select_all"|"select_box"|"select_circle"|"select_lasso"|"mode_set"|"editmode_toggle")
    })
}

const CALL: &str = r#"
const w=C.window,s=w?.screen;
const {__studioArea, __studioRegion, ...members}=params.members??{};
const a=__studioArea==null?s?.areas[params.area]:s?.areas.find(a=>a.session_uid===__studioArea);
const origin=__studioRegion==null?a?.regions.find(r=>r.type===params.region):a?.regions.find(r=>r.session_uid===__studioRegion);
if ((__studioArea!=null&&!a)||(__studioRegion!=null&&!origin))throw Error('The original editor area or region no longer exists');
const scope=params.exec.slice(params.exec.indexOf('_')+1);
const type={REGION_WIN:'WINDOW',REGION_CHANNELS:'CHANNELS',REGION_PREVIEW:'PREVIEW'}[scope];
const active=type==='WINDOW'?a?.regions[a._studio_region_active_win]:null;
const r=type&&origin?.type!==type?
    ((active?.type===type?active:a?.regions.find(r=>r.type===type))??origin):origin;
const over=Object.fromEntries(Object.entries(members).map(([k,v])=>
    [k,v!==null&&typeof v==='object'&&Object.hasOwn(v,'$rna')?eval(v.$rna):v]));
if (w&&!Object.hasOwn(over,'window')) over.window=w;
if (scope==='SCREEN') {
    over.area=null;
    over.space_data=null;
}
else if (a) over.area=a;
if (scope==='AREA'||scope==='SCREEN') {
    over.region=null;
    over.region_data=null;
}
else if (r) {
    over.region=r;
    if (r!==origin && Number.isFinite(over.event?.x) && Number.isFinite(over.event?.y)) {
        over.event={...over.event,mouse_region_x:over.event.x-r.x,mouse_region_y:over.event.y-r.y};
    }
}
if (Object.hasOwn(params,'font_clipboard')) over.font_clipboard=params.font_clipboard;
if (params.members?.workspace_name) {
    over.workspace=D.workspaces.get(params.members.workspace_name);
    delete over.workspace_name;
}
return C.temp_override(over,()=>{
    for (const {id,args,history} of params.calls) {
        const [module,name]=id.split('.');
        const op=bpy.ops[module][name];
        if (params.calls.length>1) {
            try { if (!op.poll()) continue; } catch (e) { if (e instanceof ReferenceError) continue; throw e; }
        }
        if(history&&!params.studioRedo) s._studio_history=false;
        const result=op(params.exec,args??{});
        const status=result instanceof Set?Array.from(result):result;
        if(history && status.includes('FINISHED')) (C.window?.screen??s)._studio_history=true;
        if(status.length===1 && status[0]==='PASS_THROUGH' && params.calls.length>1) continue;
        const meshSelection=id==='mesh.select_all'||(
            ['view3d.select','view3d.select_box','view3d.select_circle','view3d.select_lasso'].includes(id)
            && args?.object!==true && C.object?.type==='MESH' && C.object?.mode==='EDIT');
        return {status,operator:id,args,history,meshSelection,
            context:history?{area:params.area,region:params.region,members:params.members}:null};
    }
    return ['CANCELLED'];
});"#;

impl Client {
    pub fn new(mut backend: impl Backend, wake: impl Fn() + Send + 'static) -> Self {
        let (jobs, work) = channel();
        let (finished, done) = channel();
        std::thread::spawn(move || {
            let mut pending=VecDeque::new();
            let mut node_reader:Option<crate::studio_data::Reader>=None;
            while let Some(job)=next_job(&work,&mut pending) {
                let window=match &job {
                    Job::Query{window,..}|Job::Panels{window,..}|Job::Ui{window,..}|Job::Edit{window,..}|Job::Tick{window,..}|Job::Nodes{window,..}=>*window,
                    _=>None,
                };
                let outcome = match job {
                    Job::Query { window, key, code, params,ticket,epoch,root } => {
                        let started=crate::view3d::perf_enabled().then(std::time::Instant::now);
                        let code=window_script(&code,window);
                        let result=match root {
                            Some(path)=>backend.rooted_script(&code,&params,&path),
                            None=>backend.script(&code,&params),
                        };
                        trace_background("query",&key,started);
                        Outcome::Query(window,key,ticket,epoch,result)
                    }
                    Job::Panels {window,mut reads}=>{
                        let start=crate::view3d::perf_enabled().then(std::time::Instant::now);
                        let result=read_panels(&mut backend,window,&mut reads);
                        if let Some(at)=start {
                            let names=reads.iter().map(|read|read.key.as_str()).collect::<Vec<_>>().join(",");
                            eprintln!("BA_STUDIO_BACKGROUND panels={names} us={}",at.elapsed().as_micros());
                        }
                        Outcome::Panels(window,reads,result)
                    }
                    Job::Ui { window, keys, requests } => {
                        let started=crate::view3d::perf_enabled().then(std::time::Instant::now);
                        let result=backend.ui(&requests);
                        if let Some(us)=started.map(|at|at.elapsed().as_micros()) {
                            let names=requests.iter().map(|request| {
                                let p=&request["params"];
                                format!("{}/{}:{}",p["what"].as_str().unwrap_or("record"),
                                    p["region"].as_str().unwrap_or("-"),
                                    p["name"].as_str().filter(|name|!name.is_empty())
                                        .or_else(||p["context"].as_str()).or_else(||p["space"].as_str()).unwrap_or("-"))
                            }).collect::<Vec<_>>().join(",");
                            eprintln!("BA_STUDIO_BACKGROUND ui={names} us={us}");
                        }
                        Outcome::Ui(window,keys,result)
                    }
                    Job::Edit { serial, label, code, params, root, queued,selection, .. } => {
                        let prior=if selection {backend.revision().ok()} else {None};
                        if let Some((at,id))=queued.zip(crate::view3d::perf_operator(&params)) {
                            eprintln!("BA_STUDIO_VIEW_DISPATCH id={id} queued_us={}",at.elapsed().as_micros());
                        }
                        let code=window_script(&code,window);
                        let result = match root {
                            Some(path) => backend.rooted_script(&code, &params, &path),
                            None => backend.script(&code, &params),
                        };
                        Outcome::Edit {serial,label,result,selection,prior}
                    }
                    Job::Sync => Outcome::Sync(backend.sync()),
                    Job::Nodes {area,socket,..} => {
                        if node_reader.as_ref().is_some_and(|reader|!reader.matches(&socket)) {node_reader=None;}
                        let started=crate::view3d::perf_enabled().then(std::time::Instant::now);
                        let result=node_reader.get_or_insert_with(||crate::studio_data::Reader::new(socket)).nodes(window,area);
                        trace_background("query","studio-nodes",started);
                        Outcome::Nodes(window,area,result)
                    }
                    Job::Disconnect => {backend.disconnect();Outcome::Disconnected}
                    Job::CancelFile(operator) => Outcome::CancelFile(backend.cancel_file(&operator)),
                    Job::Jobs(cancel) => {
                        let start=crate::view3d::perf_enabled().then(std::time::Instant::now);
                        let result=backend.refresh_jobs(cancel);
                        trace_background("jobs",if cancel.is_some() {"cancel"} else {"refresh"},start);
                        Outcome::Jobs(result)
                    }
                    Job::Tick{value,absolute,..}=>Outcome::Tick(backend.script(
                        &window_script("const s=C.scene;if(!C.screen?.is_animation_playing)return false;\
                        const use=s.use_preview_range,l=use?s.frame_preview_start:s.frame_start,\
                        h=use?s.frame_preview_end:s.frame_end,n=h-l+1;\
                        const f=params.absolute?Math.max(l,Math.min(h,params.value)):l+(((s.frame_current-l+params.value)%n)+n)%n;\
                        if(n>0&&f!==s.frame_current)s.frame_current=f;return true;",window),
                        &json!({"value":value,"absolute":absolute}),
                    )),
                };
                let disconnected = backend.disconnected();
                let done = Done {
                    revision: if disconnected { None } else { backend.revision().ok() },
                    socket: backend.take_socket(),
                    window,
                    requests: backend.take_editor_requests(),
                    job_status: backend.take_job_status(),
                    outcome,
                    disconnected,
                };
                if finished.send(done).is_err() { return; }
                wake();
            }
        });
        Self {
            jobs, done, cache: HashMap::new(), window:None, transform_region:None, area_bounds:None,
            python_draw_spaces:Vec::new(),draw_regions:Vec::new(),
            side_region_styles:[None,None],sync_pending:false,socket_notice:false,
            tick_pending: false, jobs_pending:false, running:Vec::new(),
            revision: 0, socket: None, editor_requests: Vec::new(), response_serial:0,
            request_serial:0, report_ids:HashMap::new(), layouts:Default::default(), connection_error: None,
            disconnected: false, reports: Vec::new(), nodes: HashMap::new(),
        }
    }

    /// Takes in what finished since the last frame. The app calls this once per frame.
    pub fn poll(&mut self) {
        while let Ok(done) = self.done.try_recv() {
            if let Some(socket) = done.socket {
                self.socket = Some(socket);
                self.socket_notice=true;
                self.cache.clear();
                self.nodes.clear();
                self.editor_requests.clear();
                self.connection_error = None;
                self.revision = done.revision.unwrap_or(0);
            } else if let Some(revision) = done.revision {
                self.observe_revision(revision);
            }
            let reply_revision=done.revision.unwrap_or(self.revision);
            self.disconnected = done.disconnected;
            self.editor_requests.extend(done.requests.into_iter().map(|mut request|{
                if request.window.is_none(){request.window=done.window;}
                request
            }));
            if done.disconnected {
                self.running.clear();
            } else if let Some(status)=done.job_status {
                self.running=status.running;
                if let Some(error)=status.error { self.reports.push(("Background Job".into(),Err(error))); }
            }
            match done.outcome {
                Outcome::Query(window,key,ticket,epoch,result) => {
                    if done.disconnected { self.connection_error = result.as_ref().err().cloned(); }
                    let Some(cache)=self.cache.get_mut(&window)else{continue;};
                    if cache.pending.get(&key)!=Some(&ticket){continue;}
                    cache.pending.remove(&key);
                    let refresh=cache.refresh.remove(&key);
                    if refresh&&result.as_ref().is_ok_and(Value::is_null)
                        && let Some(cached)=cache.values.get_mut(&key) {
                        cached.revision=reply_revision;
                        continue;
                    }
                    self.response_serial=self.response_serial.wrapping_add(1);
                    cache.values.insert(key,Cached{value:result,revision:reply_revision,serial:self.response_serial,epoch,etag:None,scope:PanelReadScope::Contextual});
                }
                Outcome::Panels(window,reads,result)=>{
                    if done.disconnected {self.connection_error=result.as_ref().err().cloned();}
                    let Some(cache)=self.cache.get_mut(&window) else {continue;};
                    let (rows,failure)=match result {
                        Ok(Value::Array(rows)) if rows.len()==reads.len()=>(rows,None),
                        Ok(_)=>(Vec::new(),Some("The session returned incomplete panel reads".to_owned())),
                        Err(error)=>(Vec::new(),Some(error)),
                    };
                    let mut rows=rows.into_iter();
                    for read in reads {
                        let mut row=rows.next().unwrap_or_default();
                        if cache.pending.get(&read.key)!=Some(&read.ticket) {continue;}
                        cache.pending.remove(&read.key);
                        let value=if let Some(error)=failure.as_deref().or_else(||row["error"].as_str()) {
                            Err(error.to_owned())
                        } else {Ok(row["value"].take())};
                        self.response_serial=self.response_serial.wrapping_add(1);
                        cache.values.insert(read.key,Cached{value,revision:reply_revision,serial:self.response_serial,
                            epoch:None,etag:None,scope:read.scope});
                    }
                }
                Outcome::Ui(window,keys,result) => {
                    if done.disconnected { self.connection_error = result.as_ref().err().cloned(); }
                    let Some(cache)=self.cache.get_mut(&window)else{continue;};
                    let (replies,failure)=match result {
                        Ok(Value::Array(replies))=>(replies,None),
                        Ok(_)=>(Vec::new(),Some("The session returned no interface records".to_owned())),
                        Err(error)=>(Vec::new(),Some(error)),
                    };
                    let mut replies=replies.into_iter();
                    for (key,ticket) in keys {
                        let reply=replies.next();
                        if cache.pending.get(&key)!=Some(&ticket){continue;}
                        cache.pending.remove(&key);
                        let mut reply=reply.unwrap_or_default();
                        if reply["same"]==true && let Some(cached)=cache.values.get_mut(&key) {
                            cached.revision=reply_revision;
                            continue;
                        }
                        let value=match (&failure,reply["error"].as_str()) {
                            (Some(error),_)=>Err(error.clone()),
                            (None,Some(error))=>Err(error.to_owned()),
                            (None,None)=>Ok(reply["record"].take()),
                        };
                        let etag=reply["etag"].as_u64();
                        self.response_serial=self.response_serial.wrapping_add(1);
                        cache.values.insert(key,Cached{value,revision:reply_revision,serial:self.response_serial,epoch:None,etag,scope:PanelReadScope::Contextual});
                    }
                }
                Outcome::Edit {serial,label,result,selection,prior} => {
                    // A jump could include an undo, file load, or an external script.
                    if selection && let Some(prior)=prior.filter(|&before|done.revision==before.checked_add(1))
                        && let Ok(reply)=&result
                        && reply["status"].as_array().is_some_and(|status|status.iter().any(|item|item=="FINISHED"))
                    {
                        let mesh_only=reply["meshSelection"]==true;
                        for cached in self.cache.values_mut().flat_map(|window|window.values.values_mut()) {
                            if cached.scope.survives_selection(mesh_only) && cached.revision==prior && cached.value.is_ok() {
                                cached.revision=reply_revision;
                            }
                        }
                    }
                    for cache in self.cache.values_mut(){cache.values.retain(|key,_|!key.starts_with("python.draw."));}
                    if done.disconnected { self.connection_error = result.as_ref().err().cloned(); }
                    self.report_ids.insert(self.reports.len(),(serial,reply_revision));
                    self.reports.push((label, result));
                }
                Outcome::Nodes(window,area,result) => {
                    if done.disconnected { self.connection_error = result.as_ref().err().cloned(); }
                    let Some(cached)=self.nodes.get_mut(&(window,area))else{continue;};
                    cached.pending=false;
                    cached.revision=Some(reply_revision);
                    let same=matches!((&cached.value,&result),(Some(Ok(old)),Ok(new)) if std::sync::Arc::ptr_eq(old,new));
                    if !same {
                        self.response_serial=self.response_serial.wrapping_add(1);
                        cached.serial=self.response_serial;
                        cached.value=Some(result);
                    }
                }
                Outcome::Tick(result) => {
                    self.tick_pending = false;
                    if let Err(error) = result {
                        if done.disconnected { self.connection_error = Some(error.clone()); }
                        self.reports.push(("Playback".into(),Err(error)));
                    }
                }
                Outcome::CancelFile(Err(error)) => self.reports.push(("Cancel File Browser".into(),Err(error))),
                Outcome::CancelFile(Ok(())) => {}
                Outcome::Disconnected => {}
                Outcome::Jobs(result) => {
                    self.jobs_pending=false;
                    if let Err(error)=result {self.reports.push(("Background Job".into(),Err(error)));}
                }
                Outcome::Sync(result) => {
                    self.sync_pending = false;
                    self.connection_error = result.err();
                }
            }
        }
    }

    pub fn revision(&self) -> u64 { self.revision }
    pub(crate) fn reply_serial(&self)->u64 {self.response_serial}
    pub(crate) fn queries_pending(&self)->bool {
        self.cache.values().any(|window|window.pending.len()!=window.refresh.len())
    }
    pub(crate) fn observe_revision(&mut self, revision:u64) {self.revision=self.revision.max(revision);}
    pub(crate) fn transport_lost(&mut self, error:String) {
        if !self.disconnected {let _=self.jobs.send(Job::Disconnect);}
        self.disconnected=true;
        self.connection_error=Some(error);
    }
    pub(crate) fn scope(&mut self,window:Option<u64>) -> Option<u64> {std::mem::replace(&mut self.window,window)}
    pub(crate) fn window(&self)->Option<u64> {self.window}
    pub(crate) fn set_transform_region(&mut self,region:Option<(u64,u64)>){self.transform_region=region;}
    pub(crate) fn set_area_bounds(&mut self,bounds:Option<egui::Rect>){self.area_bounds=bounds;}
    pub(crate) fn area_bounds(&self)->Option<egui::Rect>{self.area_bounds}
    pub(crate) fn set_python_draw_spaces(&mut self,spaces:Vec<String>){self.python_draw_spaces=spaces;}
    pub(crate) fn has_python_draw(&self,space:&str)->bool{self.python_draw_spaces.iter().any(|item|item==space)}
    pub(crate) fn set_side_region_styles(&mut self,styles:[Option<SideRegionLayout>;2]){self.side_region_styles=styles;}
    fn side_region_layout(&self,kind:&str)->Option<SideRegionLayout>{
        self.side_region_styles[match kind{"TOOLS"=>0,"UI"=>1,_=>return None}]
    }
    pub(crate) fn side_region_style(&self,kind:&str)->Option<(bool,u8,f32)>{
        self.side_region_layout(kind).map(|region|(region.hidden,region.alignment,region.alpha))
    }
    pub(crate) fn side_region_width(&self,kind:&str)->Option<f32>{
        self.side_region_layout(kind).filter(|region|region.sizex>1).map(|region|f32::from(region.sizex))
    }
    pub(crate) fn register_region(&mut self,kind:&'static str,bounds:egui::Rect) {
        if bounds.is_positive(){self.draw_regions.push((kind,bounds));}
    }
    pub(crate) fn swap_regions(&mut self,regions:&mut Vec<(&'static str,egui::Rect)>){
        std::mem::swap(&mut self.draw_regions,regions);
    }
    pub(crate) fn transform_context(&self)->Option<ba_ui_rpc::bku2::transform::Context> {
        let (area,region)=self.transform_region?;
        Some(ba_ui_rpc::bku2::transform::Context{window:self.window,area,region})
    }
    pub(crate) fn retain_windows(&mut self,active:impl Fn(u64)->bool) {
        self.cache.retain(|window,_|window.is_none_or(&active));
        self.editor_requests.retain(|request|request.window.is_none_or(&active));
    }
    pub(crate) fn invalidate(&mut self, key: &str) {
        if let Some(cache)=self.cache.get_mut(&self.window){
            cache.values.remove(key);cache.pending.remove(key);cache.refresh.remove(key);
            cache.panel_reads.retain(|read|read.key!=key);
        }
    }
    pub(crate) fn take_report_id(&mut self,index:usize)->Option<(u64,u64)> {self.report_ids.remove(&index)}
    pub fn connection_error(&self) -> Option<&str> { self.connection_error.as_deref() }
    pub fn is_disconnected(&self) -> bool { self.disconnected }
    pub fn socket(&self)->Option<&Socket> { self.socket.as_ref().filter(|_|!self.disconnected) }
    /// The node editor's draw data, read in the background when the document changes.
    pub(crate) fn studio_nodes(&mut self, area: usize) -> Option<(u64, &NodesResult)> {
        let socket=self.socket().cloned();
        let cached=self.nodes.entry((self.window,area)).or_default();
        if cached.revision!=Some(self.revision)&&!cached.pending&&let Some(socket)=socket {
            cached.pending=self.jobs.send(Job::Nodes{window:self.window,area,socket}).is_ok();
        }
        cached.value.as_ref().map(|value|(cached.serial,value))
    }
    pub fn take_socket(&mut self) -> Option<Socket> {
        if std::mem::take(&mut self.socket_notice){self.socket().cloned()}else{None}
    }

    pub fn sync(&mut self) {
        if !self.sync_pending { self.sync_pending = self.jobs.send(Job::Sync).is_ok(); }
    }

    pub(crate) fn running_jobs(&self) -> &[RunningJob] { &self.running }

    pub(crate) fn refresh_jobs(&mut self) {
        if !self.jobs_pending && !self.disconnected && !self.running.is_empty() {
            self.jobs_pending=self.jobs.send(Job::Jobs(None)).is_ok();
        }
    }

    pub(crate) fn cancel_job(&mut self, id:u64) {
        if !self.disconnected {let _=self.jobs.send(Job::Jobs(Some(id)));}
    }

    pub(crate) fn cancel_file(&mut self, operator:&str) {
        let _=self.jobs.send(Job::CancelFile(operator.to_owned()));
    }

    pub(crate) fn tick(&mut self,value:i32,absolute:bool)->bool {
        if self.tick_pending || self.disconnected {return false;}
        self.tick_pending=self.jobs.send(Job::Tick{window:self.window,value,absolute}).is_ok();
        self.tick_pending
    }

    pub fn take_editor_requests<'a>(&'a mut self, source: &'a str) -> impl Iterator<Item = EditorRequest> + 'a {
        let window=self.window;
        self.editor_requests.extract_if(.., move |request| request.source == source && request.window.is_none_or(|id|Some(id)==window))
    }

    pub(crate) fn take_editor_request_kind<'a>(&'a mut self,source:&'a str,kind:&'a str)->impl Iterator<Item=EditorRequest>+'a {
        let window=self.window;
        self.editor_requests.extract_if(..,move |request|request.source==source&&request.kind==kind
            &&request.window.is_none_or(|id|Some(id)==window))
    }

    /// The last answer to `code`, asked again whenever the document changed. `None` until the
    /// first answer; a stale answer is returned while the new one is on its way.
    pub fn query(&mut self, key: &str, code: &str, params: Value) -> Option<&Result<Value, String>> {
        self.query_at(key,code,params,None,false,None).map(|value|&value.value)
    }

    fn query_at(&mut self,key:&str,code:&str,params:Value,epoch:Option<u64>,refresh:bool,root:Option<&std::path::Path>)->Option<&Cached>{
        let cache=self.cache.entry(self.window).or_default();
        let fresh=cache.values.get(key).is_some_and(|value|match epoch {
            Some(_)=>value.epoch==epoch,None=>value.revision==self.revision,
        });
        if (!fresh||refresh)&&!self.disconnected&&!cache.pending.contains_key(key) {
            self.request_serial=self.request_serial.wrapping_add(1);
            let ticket=self.request_serial;
            if self.jobs.send(Job::Query{window:self.window,key:key.to_owned(),code:code.to_owned(),params,ticket,epoch,root:root.map(std::path::Path::to_path_buf)}).is_ok() {
                cache.pending.insert(key.to_owned(),ticket);
                if refresh&&fresh&&cache.values.get(key).is_some_and(|answer|answer.value.is_ok()) {
                    cache.refresh.insert(key.to_owned());
                }
            }
        }
        cache.values.get(key)
    }

    fn panel_cached(&mut self,key:&str,code:&str,params:Value,scope:PanelReadScope)->Option<&Cached> {
        let cache=self.cache.entry(self.window).or_default();
        let fresh=cache.values.get_mut(key).is_some_and(|value|{
            value.scope=scope;
            value.revision==self.revision
        });
        if !fresh&&!self.disconnected&&!cache.pending.contains_key(key) {
            self.request_serial=self.request_serial.wrapping_add(1);
            let ticket=self.request_serial;
            cache.panel_reads.push(PanelRead{key:key.to_owned(),code:code.to_owned(),params,ticket,scope});
            cache.pending.insert(key.to_owned(),ticket);
        }
        cache.values.get(key)
    }

    /// Reads a visible panel's data with the other redraw queries in this frame.
    /// Unlike an explicit query, an unstarted refresh can wait behind viewport input.
    pub(crate) fn panel_query(&mut self,key:&str,code:&str,params:Value,scope:PanelReadScope)->Option<&Result<Value,String>> {
        self.panel_cached(key,code,params,scope).map(|cached|&cached.value)
    }

    pub(crate) fn panel_query_versioned(&mut self,key:&str,code:&str,params:Value,scope:PanelReadScope)->Option<(u64,&Result<Value,String>)> {
        self.panel_cached(key,code,params,scope).map(|cached|(cached.revision,&cached.value))
    }

    pub(crate) fn panel_query_serial(&mut self,key:&str,code:&str,params:Value,scope:PanelReadScope)->Option<(u64,&Result<Value,String>)> {
        self.panel_cached(key,code,params,scope).map(|cached|(cached.serial,&cached.value))
    }

    /// Poll session state that can change independently of the document. A null
    /// refresh reply leaves the existing answer and its content revision intact.
    pub(crate) fn poll_query(&mut self,key:&str,code:&str,params:Value,refresh:bool)->Option<(u64,&Result<Value,String>)>{
        let cached=self.query_at(key,code,params,None,refresh,None)?;
        Some((cached.serial,&cached.value))
    }

    /// The interface record under `key`. `params` (needed when [`Self::stale`]) asks for a newer
    /// one, sent with the frame's other requests by [`Self::flush`].
    pub(crate) fn ui_query(&mut self,key:&str,params:Option<Value>)->Option<(u64,&Result<Value,String>)> {
        if self.stale(key) && let Some(mut params)=params {
            if let Some(id)=self.window { params["window"]=id.into(); }
            self.request_serial=self.request_serial.wrapping_add(1);
            let cache=self.cache.entry(self.window).or_default();
            let etag=cache.values.get(key).and_then(|cached|cached.etag);
            cache.batch.push((key.to_owned(),self.request_serial,json!({"params":params,"etag":etag})));
            cache.pending.insert(key.to_owned(),self.request_serial);
        }
        self.cache.get(&self.window)?.values.get(key).map(|cached|(cached.serial,&cached.value))
    }

    pub(crate) fn prioritize_viewport_frame(&mut self) {
        self.cache.entry(self.window).or_default().defer_refresh=true;
    }

    /// Sends the interface requests of this frame, one batch per window.
    pub(crate) fn flush(&mut self) {
        for (&window,cache) in &mut self.cache {
            if std::mem::take(&mut cache.defer_refresh) {continue;}
            if !cache.panel_reads.is_empty() {
                let _=self.jobs.send(Job::Panels{window,reads:std::mem::take(&mut cache.panel_reads)});
            }
            if cache.batch.is_empty() { continue; }
            let (keys,requests)=std::mem::take(&mut cache.batch).into_iter()
                .map(|(key,ticket,request)|((key,ticket),request)).unzip();
            // A closed channel means the worker is gone; the pending marks end with the client.
            let _=self.jobs.send(Job::Ui{window,keys,requests});
        }
    }

    pub(crate) fn query_epoch(&mut self,key:&str,code:&str,epoch:u64)->Option<&Result<Value,String>>{
        let value=self.query_at(key,code,Value::Null,Some(epoch),false,None)?;
        (value.epoch==Some(epoch)).then_some(&value.value)
    }

    /// Whether `query` for `key` would send a request now.
    pub(crate) fn stale(&self, key: &str) -> bool {
        !self.disconnected && self.cache.get(&self.window).is_none_or(|cache| !cache.pending.contains_key(key)
            && cache.values.get(key).is_none_or(|value| value.revision != self.revision))
    }

    pub(crate) fn query_serial(&mut self, key: &str, code: &str, params: Value) -> Option<(u64, &Result<Value,String>)> {
        self.query(key, code, params);
        self.cache.get(&self.window)?.values.get(key).map(|cached| (cached.serial, &cached.value))
    }

    pub fn query_versioned(&mut self, key: &str, code: &str, params: Value) -> Option<(u64, &Result<Value,String>)> {
        let cached=self.query_at(key,code,params,None,false,None)?;
        Some((cached.revision,&cached.value))
    }

    pub(crate) fn library_stale(&self,key:&str)->bool {
        self.cache.get(&self.window).is_none_or(|cache|!cache.values.contains_key(key)&&!cache.pending.contains_key(key))
    }

    pub(crate) fn query_library(&mut self, key: &str, code: &str, params: Option<Value>, root: &std::path::Path)
        -> Option<&Result<Value,String>>
    {
        if let Some(params)=params{self.query_at(key,code,params,Some(0),false,Some(root));}
        self.cache.get(&self.window)?.values.get(key).map(|cached|&cached.value)
    }

    /// Runs an edit. Its outcome appears in `reports`.
    pub fn edit(&mut self, label: &str, code: &str, params: Value) {
        self.submit(label, code, params, None);
    }

    pub(crate) fn submit(&mut self, label: &str, code: &str, params: Value, root: Option<PathBuf>) -> u64 {
        self.request_serial=self.request_serial.wrapping_add(1);
        let serial=self.request_serial;
        let queued=crate::view3d::perf_operator(&params).map(|_|std::time::Instant::now());
        let selection=viewport_selection(code,&params);
        let _=self.jobs.send(Job::Edit {window:self.window,serial,label:label.to_owned(),code:code.to_owned(),
            params,root,queued,selection});
        serial
    }

    /// Calls `bpy.ops.<id>(args)` with the area's window region as context.
    pub fn op(&mut self, id: &str, args: Value, area: usize) {
        self.op_in(id, args, OpContext { area, region:"WINDOW", exec:"EXEC_DEFAULT", members:Value::Null });
    }

    pub fn op_in(&mut self, id: &str, args: Value, context: OpContext<'_>) {
        self.queue_operator(id, json!([{"id":id,"args":args}]), context, None, None);
    }

    pub(crate) fn queue_operator(&mut self, label: &str, mut calls: Value, ctx: OpContext<'_>, root: Option<PathBuf>, revision: Option<u64>) -> u64 {
        for call in calls.as_array_mut().into_iter().flatten() {
            call["history"]=Value::Bool(call["id"].as_str().is_some_and(adjustable));
        }
        let params = json!({"area":ctx.area,"region":ctx.region,"exec":ctx.exec,"members":ctx.members,
            "calls":calls,"studioRedo":revision.is_some(),"studioExpectedRevision":revision});
        if revision.is_some() {
            let code = format!("if (![...bpy.ops.ed.undo()].includes('FINISHED')) throw new Error('No operation to adjust'); const out=(()=>{{ {CALL} }})(); if (!out.status?.includes('FINISHED')) throw new Error('The new settings could not be applied'); return out;");
            self.submit(label, &code, params, root)
        } else {
            self.submit(label, CALL, params, root)
        }
    }

    /// A context member that resolves an RNA expression instead of passing JSON by value.
    pub fn rna_path(path: &str) -> Value { json!({"$rna":path}) }

    /// Runs a script that edits data, as one undo step.
    pub(crate) fn perform(&mut self, label: &str, code: &str, params: Value) {
        let code = format!("const studioScreen=C.window?.screen;\
            if(studioScreen)studioScreen._studio_history=false;\n{code};\n\
            if(studioScreen)studioScreen._studio_history=true;");
        self.edit(label, &code, params);
    }

    /// Writes several properties as one edit with one undo step.
    pub(crate) fn write(&mut self, label: &str, writes: Vec<Write>) {
        if writes.is_empty() {
            return;
        }
        let rows: Vec<Value> = writes.into_iter()
            .map(|w| json!([w.owner, w.property, w.index, w.value, w.expression]))
            .collect();
        self.edit(label, WRITE, json!({"writes": rows}));
    }

    /// Writes one RNA property by its path, for example `D.objects["Cube"].location`.
    pub fn set(&mut self, owner: &str, property: &str, value: Value) {
        if identifier(property) {
            self.write(property, vec![Write::new(owner, property, value)]);
        } else {
            self.reports.push((property.to_owned(), Err("Expected an RNA property identifier; use set_custom for an ID property".into())));
        }
    }

    pub fn set_path(&mut self, owner: &str, property: &str, value_path: &str) {
        if identifier(property) {
            self.write(property, vec![Write { expression: true, ..Write::new(owner, property, value_path.into()) }]);
        } else {
            self.reports.push((property.to_owned(), Err("Expected an RNA property identifier".into())));
        }
    }

    pub fn set_custom(&mut self, owner: &str, property: &str, value: Value) {
        self.write(property, vec![Write::new(owner, property, value)]);
    }
}

fn identifier(name: &str) -> bool {
    let bytes = name.as_bytes();
    bytes.first().is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && bytes[1..].iter().all(|b| b.is_ascii_alphanumeric() || *b == b'_')
}
