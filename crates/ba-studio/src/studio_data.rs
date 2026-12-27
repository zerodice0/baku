//! Persistent `BKU2` connection for Studio's native editor data (node editor).

use crate::client::Socket;
use ba_protocol::transport::{self, Stream};
use ba_ui_rpc::bku2::studio::{self, Doc, NodesRequest, ReplyUpdate};
use ba_ui_rpc::bku2::{self, ActionCall, ChunkAssembler, Frame, Hello, PriorityScheduler, Topic};
use std::collections::HashMap;
use std::io::{self, Write};
use std::sync::Arc;
use std::time::Duration;

struct Wire {
    socket: Stream,
    out: PriorityScheduler,
    input: ChunkAssembler,
    serial: u64,
}

impl Wire {
    fn connect(endpoint: &Socket) -> io::Result<Self> {
        let mut socket = transport::connect(&endpoint.path)?;
        socket.set_read_timeout(Some(Duration::from_secs(30)))?;
        socket.set_write_timeout(Some(Duration::from_secs(30)))?;
        socket.write_all(&bku2::MAGIC)?;
        let mut wire = Self { socket, out: PriorityScheduler::new(), input: ChunkAssembler::new(), serial: 0 };
        let hello = Hello::new(bku2::CAP_STUDIO_DATA, endpoint.token.as_ref().map_or_else(Vec::new, |v| v.as_bytes().to_vec()));
        wire.send(Frame::Hello(hello))?;
        let Frame::Hello(reply) = wire.receive()? else { return Err(io::Error::other("Expected BKU2 handshake")); };
        reply.validate_version_and_schema()?;
        if reply.caps & bku2::CAP_STUDIO_DATA != bku2::CAP_STUDIO_DATA {
            return Err(io::Error::other("The session lacks the Studio data BKU2 capability"));
        }
        Ok(wire)
    }

    fn send(&mut self, frame: Frame) -> io::Result<()> {
        self.out.enqueue(&frame)?;
        while let Some(chunk) = self.out.pop_next_chunk()? {
            chunk.write_to(&mut self.socket)?;
        }
        Ok(())
    }

    fn receive(&mut self) -> io::Result<Frame> {
        loop {
            let (header, payload) = bku2::read_chunk_plain(&mut self.socket)?.ok_or(io::ErrorKind::UnexpectedEof)?;
            if let Some(frame) = self.input.push_chunk(header, &payload, #[cfg(unix)] None)? {
                return Ok(frame.frame);
            }
        }
    }

    fn call(&mut self, call: &ActionCall) -> io::Result<Vec<u8>> {
        self.serial = self.serial.wrapping_add(1);
        self.send(Frame::Action(call.into_action(self.serial, 0, Topic::Scene, 0, None)?))?;
        loop {
            if let Frame::Reply(reply) = self.receive()? && reply.seq == self.serial {
                if let Some((_, error)) = reply.error {
                    return Err(io::Error::other(error));
                }
                return Ok(reply.value.ok_or_else(|| io::Error::other("BKU2 request returned no payload"))?);
            }
        }
    }
}

struct Cached {
    serial: u64,
    doc: Arc<Doc>,
}

pub(crate) struct Reader {
    endpoint: Socket,
    wire: Option<Wire>,
    docs: HashMap<(Option<u64>, usize), Cached>,
}

impl Reader {
    pub(crate) fn new(endpoint: Socket) -> Self {
        Self { endpoint, wire: None, docs: HashMap::new() }
    }

    pub(crate) fn matches(&self, socket: &Socket) -> bool {
        self.endpoint.path == socket.path && self.endpoint.token == socket.token
    }

    pub(crate) fn nodes(&mut self, window: Option<u64>, area: usize) -> Result<Arc<Doc>, String> {
        for attempt in 0..2 {
            let known = self.docs.get(&(window, area)).map_or(0, |c| c.serial);
            let request = NodesRequest { window, area: area as u32, known };
            let bytes = (|| {
                if self.wire.is_none() {
                    self.wire = Some(Wire::connect(&self.endpoint).map_err(|e| e.to_string())?);
                }
                self.wire.as_mut().unwrap().call(&ActionCall::StudioNodes(request))
                    .map_err(|e| {
                        // A new connection may reach a new session, whose serials start over.
                        self.wire = None;
                        self.docs.clear();
                        e.to_string()
                    })
            })()?;
            let update = studio::decode_reply(&bytes).map_err(|e| e.to_string())?;
            match update {
                ReplyUpdate::Same(serial) => {
                    if let Some(cached) = self.docs.get(&(window, area)) {
                        if cached.serial == serial {
                            return Ok(Arc::clone(&cached.doc));
                        }
                    }
                    if attempt == 0 { continue; }
                    return Err("Studio nodes reply did not match the held document".into());
                }
                ReplyUpdate::Full(serial, doc) => {
                    let doc = Arc::new(doc);
                    self.docs.insert((window, area), Cached { serial, doc: Arc::clone(&doc) });
                    return Ok(doc);
                }
                ReplyUpdate::Delta(serial, header, first, changed, total, links) => {
                    let Some(cached) = self.docs.get_mut(&(window, area)) else {
                        if attempt == 0 { continue; }
                        return Err("Studio nodes delta without a base document".into());
                    };
                    let mut doc = (*cached.doc).clone();
                    doc.header = header;
                    if first > doc.nodes.len() {
                        self.docs.remove(&(window, area));
                        if attempt == 0 { continue; }
                        return Err("Studio nodes delta index out of range".into());
                    }
                    doc.nodes.truncate(first);
                    doc.nodes.extend(changed);
                    if doc.nodes.len() != total {
                        self.docs.remove(&(window, area));
                        if attempt == 0 { continue; }
                        return Err("Studio nodes delta finished with the wrong node count".into());
                    }
                    if let Some(links) = links {
                        doc.links = links;
                    }
                    let doc = Arc::new(doc);
                    cached.serial = serial;
                    cached.doc = Arc::clone(&doc);
                    return Ok(doc);
                }
            }
        }
        Err("Studio nodes request failed".into())
    }
}
