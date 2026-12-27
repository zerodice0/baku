use crate::client::Socket;
use ba_protocol::transport::{self,Stream};
use ba_ui_rpc::bku2::{self,ChunkAssembler,Control,Frame,Hello,PriorityScheduler,Topic};
use std::{io::{self,Write},net::Shutdown,sync::{Arc,Mutex,atomic::{AtomicU64,Ordering}}};

pub(crate) struct Subscription {
    socket: Arc<Stream>,
    state: Arc<Signal>,
}

struct Signal {
    revision: AtomicU64,
    error: Mutex<Option<String>>,
}

impl Subscription {
    pub(crate) fn open(socket: &Socket, revision: u64, wake: egui::Context) -> io::Result<Self> {
        let stream=Arc::new(transport::connect(&socket.path)?);
        let reader=Arc::clone(&stream);
        let token=socket.token.clone();
        let state=Arc::new(Signal {revision: AtomicU64::new(revision),error:Mutex::new(None)});
        let worker=Arc::clone(&state);
        std::thread::Builder::new().name("studio-revisions".into()).spawn(move || {
            if let Err(error)=subscribe(&reader,token,revision,&worker,&wake) {
                *worker.error.lock().unwrap_or_else(|e|e.into_inner())=Some(error.to_string());
                wake.request_repaint();
            }
        })?;
        Ok(Self {socket:stream,state})
    }

    pub(crate) fn revision(&self)->u64 {self.state.revision.load(Ordering::Acquire)}

    pub(crate) fn take_error(&self)->Option<String> {
        self.state.error.lock().unwrap_or_else(|e|e.into_inner()).take()
    }
}

impl Drop for Subscription {
    fn drop(&mut self){transport::interrupt(&self.socket,Shutdown::Both);}
}

fn subscribe(socket:&Stream,token:Option<String>,revision:u64,state:&Signal,wake:&egui::Context)->io::Result<()> {
    let mut socket=socket;
    socket.write_all(&bku2::MAGIC)?;
    let mut input=ChunkAssembler::new();
    let mut output=PriorityScheduler::new();
    let hello=Hello::new(bku2::CAP_SCENE_REVISION,token.map_or_else(Vec::new,String::into_bytes));
    send(&mut socket,&mut output,Frame::Hello(hello))?;
    let Frame::Hello(hello)=receive(&mut socket,&mut input)? else {return Err(io::Error::other("Missing revision subscription handshake"));};
    hello.validate_version_and_schema()?;
    if hello.caps&bku2::CAP_SCENE_REVISION==0 {return Err(io::Error::other("Daemon does not support scene revision subscriptions"));}
    send(&mut socket,&mut output,Frame::Control(Control::Subscribe {
        topic:Topic::SceneRevision,subject:String::new(),max_hz:0,base_rev:revision,
    }))?;
    loop {
        if let Frame::State(frame)=receive(&mut socket,&mut input)? && frame.topic==Topic::SceneRevision {
            if frame.rev>state.revision.fetch_max(frame.rev,Ordering::AcqRel){wake.request_repaint();}
        }
    }
}

fn send(socket:&mut &Stream,output:&mut PriorityScheduler,frame:Frame)->io::Result<()> {
    output.enqueue(&frame)?;
    while let Some(chunk)=output.pop_next_chunk()? {chunk.write_to(socket)?;}
    Ok(())
}

fn receive(socket:&mut &Stream,input:&mut ChunkAssembler)->io::Result<Frame> {
    loop {
        let (header,payload)=bku2::read_chunk_plain(socket)?.ok_or_else(||io::Error::other("Session disconnected"))?;
        if let Some(frame)=input.push_chunk(header,&payload,#[cfg(unix)] None)? {return Ok(frame.frame);}
    }
}
