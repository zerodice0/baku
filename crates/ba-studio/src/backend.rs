use crate::client::{Backend, EditorRequest, JobStatus, Socket};
use base64::{Engine,engine::general_purpose::STANDARD};
use image::{ExtendedColorType,ImageEncoder};
use ba_protocol::{Request, Response, silence_limit, transport, write_frame};
use serde_json::{Value, json};
use std::path::{Path, PathBuf};

#[cfg(target_os="linux")]
pub fn set_primary_selection(text:&str)->Result<(),arboard::Error> {
    use arboard::{LinuxClipboardKind,SetExtLinux};
    // X11 serves the contents from the owner after the selection operation returns.
    thread_local! {
        static OWNER: std::cell::RefCell<Option<arboard::Clipboard>> = const { std::cell::RefCell::new(None) };
    }
    OWNER.with(|owner|{
        let mut owner=owner.borrow_mut();
        if owner.is_none(){*owner=Some(arboard::Clipboard::new()?);}
        owner.as_mut().unwrap().set().clipboard(LinuxClipboardKind::Primary).text(text)
    })
}

pub type Connector = Box<dyn FnMut() -> Result<Socket, String> + Send>;

struct Connection {
    stream: transport::Stream,
    socket: Socket,
}

impl Connection {
    fn request(&mut self, cmd: &str, params: Value, extensions: Option<String>) -> Result<Result<Value, String>, String> {
        let mut req = Request::new(cmd, params).with_id("studio");
        req.token.clone_from(&self.socket.token);
        req.extensions = extensions;
        write_frame(&mut self.stream, &req).map_err(|e| e.to_string())?;
        let mut response = Response::read(&mut self.stream, &mut |_| {})
            .map_err(|e| e.to_string())?
            .ok_or_else(|| "The session closed the connection before replying".to_owned())?;
        if response.id.as_deref() != Some("studio") {
            return Err("The session returned the wrong request ID".into());
        }
        if let Some(error) = response.error.take() {
            return Ok(Err(format!("{}: {}", error.code.as_str(), error.message)));
        }
        Ok(response.result.take().ok_or_else(|| "The session returned no result".to_owned()))
    }
}

pub struct Daemon {
    connection: Option<Connection>,
    connect: Connector,
    extensions: Option<String>,
    root: PathBuf,
    revision: u64,
    attached: Option<Socket>,
    requests: Vec<EditorRequest>,
    job_status: Option<JobStatus>,
}

impl Daemon {
    pub fn new(connect: Connector, extensions: Option<PathBuf>, root: PathBuf) -> Self {
        Self { connection:None, connect, extensions:extensions.map(|p| p.to_string_lossy().into_owned()),
            root, revision:0, attached:None, requests:Vec::new(),job_status:None }
    }

    fn attach(&mut self) -> Result<(), String> {
        if self.connection.is_some() { return Ok(()); }
        let socket = (self.connect)()?;
        let stream = transport::connect(&socket.path).map_err(|e| format!("{}: {e}",socket.path.display()))?;
        let silence = Some(silence_limit());
        stream.set_read_timeout(silence).and_then(|()| stream.set_write_timeout(silence)).map_err(|e| e.to_string())?;
        let mut conn = Connection { stream, socket };
        let started=crate::view3d::perf_enabled().then(std::time::Instant::now);
        let receipt = conn.request("session.studio_attach", json!({}), None)??;
        if let Some(started)=started {
            eprintln!("BA_STUDIO_SESSION_ATTACH us={}",started.elapsed().as_micros());
        }
        self.revision = receipt["scene_revision"].as_u64().ok_or("The daemon does not expose Studio revisions")?;
        self.attached = Some(conn.socket.clone());
        self.connection = Some(conn);
        Ok(())
    }

    fn exchange(&mut self, cmd: &str, params: Value, edit: bool) -> Result<Value,String> {
        let extension = (cmd == "script.run").then(|| self.extensions.clone()).flatten();
        let conn=self.connection.as_mut().ok_or("The session is disconnected")?;
        match conn.request(cmd, params, extension) {
            Ok(result) => result,
            Err(error) => {
                self.connection = None;
                self.attached = None;
                // A committed operation can lose its reply. Never send it again across a break.
                if edit {
                    Err(format!("{error}. The last operation may have completed; reconnect to inspect the session."))
                } else { Err(error) }
            }
        }
    }

    fn read_receipt(&mut self, receipt: &mut Value) -> Result<(), String> {
        if let Some(revision)=receipt["scene_revision"].as_u64() { self.revision=revision; }
        if let Some(running)=receipt.as_object_mut().and_then(|record| record.remove("running_jobs")) {
            let running=serde_json::from_value(running).map_err(|error|format!("Background jobs: {error}"))?;
            self.job_status=Some(JobStatus{running,error:receipt["job_error"].as_str().map(str::to_owned)});
        }
        if let Some(list)=receipt["editor_requests"].as_array_mut() {
            for request in list.drain(..) {
                self.requests.push(serde_json::from_value(request).map_err(|error|format!("Editor request: {error}"))?);
            }
        }
        Ok(())
    }

    fn run(&mut self, code: &str, params: &Value, root: Option<&Path>) -> Result<Value, String> {
        let bindings=if params.is_null(){json!({})}else{params.clone()};
        let mut req=json!({"code":code,"root":root.unwrap_or(&self.root),"atomic":true,"params":bindings});
        let calls=params["calls"].as_array();
        if let Some(paste)=calls.into_iter().flatten().find(|call|call["id"]=="font.text_paste") {
            let mut clipboard=arboard::Clipboard::new().map_err(|e|format!("Text clipboard: {e}"))?;
            let primary=paste["args"]["selection"].as_bool().unwrap_or(false);
            let text=if primary {
                #[cfg(target_os="linux")]
                {
                    use arboard::{GetExtLinux,LinuxClipboardKind};
                    clipboard.get().clipboard(LinuxClipboardKind::Primary).text()
                }
                #[cfg(not(target_os="linux"))]
                {Err(arboard::Error::ContentNotAvailable)}
            } else {clipboard.get_text()};
            req["params"]["font_clipboard"]=match text{
                Ok(text)=>Value::String(text),
                Err(arboard::Error::ContentNotAvailable)=>Value::Null,
                Err(error)=>return Err(format!("Text clipboard: {error}")),
            };
        }
        if calls.into_iter().flatten().any(|call|call["id"]=="image.clipboard_copy"||call["id"]=="image.clipboard_paste") {
            req["_studio_clipboard_png"]=Value::Null;
        }
        if calls.into_iter().flatten().any(|call|call["id"]=="image.clipboard_paste") {
            let mut clipboard=arboard::Clipboard::new().map_err(|e|format!("Image clipboard: {e}"))?;
            match clipboard.get_image() {
                Ok(pixels)=>{
                    let mut png=Vec::new();
                    image::codecs::png::PngEncoder::new(&mut png).write_image(&pixels.bytes,
                        u32::try_from(pixels.width).map_err(|e|e.to_string())?,
                        u32::try_from(pixels.height).map_err(|e|e.to_string())?,ExtendedColorType::Rgba8)
                        .map_err(|e|format!("Image clipboard: {e}"))?;
                    req["_studio_clipboard_png"]=STANDARD.encode(png).into();
                }
                Err(arboard::Error::ContentNotAvailable)=>{}
                Err(error)=>return Err(format!("Image clipboard: {error}")),
            }
        }
        let view_op=crate::view3d::perf_operator(params);
        let started=crate::view3d::perf_enabled().then(||{
            if let Some(params)=req["params"].as_object_mut() {params.insert("_studioProfile".into(),true.into());}
            std::time::Instant::now()
        });
        let mut receipt = self.exchange("script.run", req, true)?;
        if let Some(started)=started {
            let us=started.elapsed().as_micros();
            let summary=&receipt["summary"];
            let timing=&receipt["studio_timing"];
            if let Some(operator)=view_op {
                eprintln!("BA_STUDIO_VIEW_OP id={operator} rev={} us={us}",receipt["scene_revision"]);
            } else if calls.is_none() {
                eprintln!("BA_STUDIO_READ_RPC us={us} prep_ms={} elapsed_ms={} queue_us={} actor_us={} eval_us={}",
                    summary["prep_ms"],summary["elapsed_ms"],timing["queue_us"],timing["actor_us"],timing["eval_us"]);
            }
        }
        self.read_receipt(&mut receipt)?;
        if receipt["result"]["status"].as_array().is_some_and(|status| status.iter().any(|s| s=="CANCELLED"))
            && let Some(warnings)=receipt["warnings"].as_array().filter(|warnings|!warnings.is_empty()){
            return Err(warnings.iter().filter_map(Value::as_str).collect::<Vec<_>>().join("\n"));
        }
        Ok(receipt["result"].take())
    }
}

impl Backend for Daemon {
    fn script(&mut self, code: &str, params: &Value) -> Result<Value, String> { self.run(code, params, None) }
    fn ui(&mut self, requests: &[Value]) -> Result<Value, String> {
        let mut receipt = self.exchange("session.studio_ui", json!({"requests": requests}), false)?;
        self.read_receipt(&mut receipt)?;
        Ok(receipt["results"].take())
    }
    fn rooted_script(&mut self, code: &str, params: &Value, root: &Path) -> Result<Value, String> {
        self.run(code, params, Some(root))
    }
    fn revision(&mut self) -> Result<u64,String> { Ok(self.revision) }
    fn sync(&mut self) -> Result<u64,String> {
        self.attach()?;
        Ok(self.revision)
    }
    fn cancel_file(&mut self,operator:&str)->Result<(),String> {
        if self.connection.is_none() { return Err("The session disconnected before the dialog could be canceled".into()); }
        self.exchange("session.studio_cancel_file",json!({"operator":operator}),false)?;
        Ok(())
    }
    fn refresh_jobs(&mut self,cancel:Option<u64>)->Result<(),String> {
        let (command,params)=match cancel {
            Some(id)=>("session.studio_cancel_job",json!({"id":id})),
            None=>("session.studio_jobs",json!({})),
        };
        let mut receipt=self.exchange(command,params,false)?;
        self.read_receipt(&mut receipt)
    }
    fn take_job_status(&mut self)->Option<JobStatus> { self.job_status.take() }
    fn take_socket(&mut self) -> Option<Socket> { self.attached.take() }
    fn take_editor_requests(&mut self) -> Vec<EditorRequest> { std::mem::take(&mut self.requests) }
    fn disconnected(&self) -> bool { self.connection.is_none() }
    fn disconnect(&mut self) {
        self.connection=None;
        self.attached=None;
        self.requests.clear();
    }
}
