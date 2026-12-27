use crate::client::Socket;
use ba_protocol::transport::{self,Stream};
use ba_ui_rpc::bku2::{self,ActionCall,ChunkAssembler,Frame,Hello,PriorityScheduler,Topic};
use egui::Context;
use std::{io::{self,Write},sync::mpsc,time::Duration};

struct Wire {
    socket: Stream,
    out: PriorityScheduler,
    input: ChunkAssembler,
    serial: u64,
}

impl Wire {
    fn connect(endpoint:&Socket,capability:u32)->io::Result<Self> {
        let mut socket=transport::connect(&endpoint.path)?;
        socket.set_read_timeout(Some(Duration::from_secs(30)))?;
        socket.set_write_timeout(Some(Duration::from_secs(30)))?;
        socket.write_all(&bku2::MAGIC)?;
        let mut wire=Self{socket,out:PriorityScheduler::new(),input:ChunkAssembler::new(),serial:0};
        let hello=Hello::new(capability,endpoint.token.as_ref().map_or_else(Vec::new,|v|v.as_bytes().to_vec()));
        wire.send(Frame::Hello(hello))?;
        let Frame::Hello(reply)=wire.receive()? else {return Err(io::Error::other("Expected BKU2 handshake"));};
        reply.validate_version_and_schema()?;
        if reply.caps&capability!=capability {return Err(io::Error::other("The session lacks the requested BKU2 capability"));}
        Ok(wire)
    }

    fn send(&mut self,frame:Frame)->io::Result<()> {
        self.out.enqueue(&frame)?;
        while let Some(chunk)=self.out.pop_next_chunk()? {chunk.write_to(&mut self.socket)?;}
        Ok(())
    }

    fn receive(&mut self)->io::Result<Frame> {
        loop {
            let (header,payload)=bku2::read_chunk_plain(&mut self.socket)?.ok_or(io::ErrorKind::UnexpectedEof)?;
            if let Some(frame)=self.input.push_chunk(header,&payload,#[cfg(unix)] None)? {return Ok(frame.frame);}
        }
    }

    fn call(&mut self,call:&ActionCall)->io::Result<(u64,Vec<u8>)> {
        self.serial=self.serial.wrapping_add(1);
        let topic=if matches!(call,ActionCall::NativeTransform(_)){Topic::Scene}else{Topic::AnimTimeline};
        self.send(Frame::Action(call.into_action(self.serial,0,topic,0,None)?))?;
        loop {
            if let Frame::Reply(reply)=self.receive()? && reply.seq==self.serial {
                if let Some((_,error))=reply.error {return Err(io::Error::other(error));}
                return Ok((reply.rev,reply.value.ok_or_else(||io::Error::other("BKU2 request returned no payload"))?));
            }
        }
    }
}

struct Job<T> {
    call:ActionCall,
    context:Context,
    viewport:egui::ViewportId,
    result:mpsc::SyncSender<Result<(u64,T),String>>,
}

type Decoder<T>=fn(Vec<u8>)->Result<T,String>;

pub(crate) struct Worker<T> {
    send:mpsc::SyncSender<Job<T>>,
}

impl<T:Send+'static> Worker<T> {
    pub(crate) fn new(endpoint:Socket,decode:Decoder<T>)->Self {
        Self::with_capability(endpoint,bku2::CAP_SEQUENCER,decode)
    }

    pub(crate) fn with_capability(endpoint:Socket,capability:u32,decode:Decoder<T>)->Self {
        let (send,receive)=mpsc::sync_channel::<Job<T>>(1);
        std::thread::spawn(move ||{
            let mut wire=None;
            for job in receive {
                let result=(||{
                    if wire.is_none(){wire=Some(Wire::connect(&endpoint,capability).map_err(|e|e.to_string())?);}
                    let reply=wire.as_mut().unwrap().call(&job.call);
                    let (revision,bytes)=match reply {Ok(v)=>v,Err(e)=>{wire=None;return Err(e.to_string());}};
                    Ok((revision,decode(bytes)?))
                })();
                let _=job.result.send(result);
                job.context.request_repaint_of(job.viewport);
                job.context.request_repaint_of(egui::ViewportId::ROOT);
            }
        });
        Self{send}
    }

    pub(crate) fn submit(&self,call:ActionCall,context:&Context)->Result<mpsc::Receiver<Result<(u64,T),String>>,String> {
        let (send,receive)=mpsc::sync_channel(1);
        self.send.try_send(Job{call,context:context.clone(),viewport:context.viewport_id(),result:send}).map_err(|e|e.to_string())?;
        Ok(receive)
    }
}
