use super::*;
use ba_ui_rpc::bku2::sequencer::{Overview, OverviewKind, Pcm, Preview, WAVEFORM_BINS};

#[derive(Clone, Copy)]
pub(crate) enum Request {
    Preview(Preview),
    Pcm(Pcm),
    Overview(Overview),
}

impl Request {
    fn key(self) -> (u16, u64) {
        match self {
            Self::Preview(request) => (ActionOp::SequencerPreview.as_u16(), request.area_uid),
            Self::Pcm(request) => (ActionOp::SequencerPcm.as_u16(), request.area_uid),
            Self::Overview(request) => (ActionOp::SequencerOverview.as_u16(), request.area_uid),
        }
    }

    pub(crate) fn render(
        self, playback: &mut handlers::render::SequencerPlayback, engine: &mut NativeEngine,
    ) -> Result<Vec<u8>, String> {
        match self {
            Self::Preview(request) => {
                let (w, h, rgba) = playback.preview(engine, request.area_uid, request.frame, request.subframe, request.size)
                    .map_err(|error| error.to_string())?;
                if handlers::jobs::is_cancelled() { return Err("sequencer request cancelled".into()); }
                ba_ui_rpc::qoi::encode_rgba8(w, h, &rgba, 0).map_err(|error| error.to_string())
            }
            Self::Pcm(request) => {
                let pcm = playback.pcm(engine, request.area_uid, request.start_sample, request.frames)
                    .map_err(|error| error.to_string())?;
                request.response(&pcm).map_err(|error| error.to_string())
            }
            Self::Overview(request) => match request.kind {
                OverviewKind::Thumbnail{frame,size}=>{
                    let (w,h,rgba)=playback.thumbnail(engine,request.area_uid,request.strip,frame,size)
                        .map_err(|error|error.to_string())?;
                    let mut out=ba_ui_rpc::qoi::encode_rgba8(w,h,&rgba,0).map_err(|error|error.to_string())?;
                    out.push(0);
                    Ok(out)
                }
                OverviewKind::Waveform{start_sample,samples_per_bin}=>{
                    let (peaks,complete)=playback.waveform(engine,request.area_uid,request.strip,start_sample,samples_per_bin,WAVEFORM_BINS)
                        .map_err(|error|error.to_string())?;
                    let mut out=Vec::with_capacity(peaks.len()*8+1);
                    for peak in peaks.into_iter().flatten(){out.extend_from_slice(&peak.to_le_bytes());}
                    // 1 is a finished waveform, 2 asks the client to request the rest.
                    out.push(if complete{1}else{2});
                    Ok(out)
                }
            }
        }
    }
}

pub(super) fn is_media_action(op: u16) -> bool {
    matches!(ActionOp::from_u16(op), Some(ActionOp::SequencerPreview | ActionOp::SequencerPcm | ActionOp::SequencerOverview))
}

#[derive(Default)]
pub(crate) struct Pending(Mutex<HashMap<(u16, u64), (u64, Arc<AtomicBool>)>>);

impl Pending {
    pub(super) fn replace(&self, action: &Action) {
        let request = match ActionCall::decode(action.op, &action.args) {
            Ok(ActionCall::SequencerPreview(req)) => Request::Preview(req),
            Ok(ActionCall::SequencerPcm(req)) => Request::Pcm(req),
            Ok(ActionCall::SequencerOverview(req)) => Request::Overview(req),
            _ => return,
        };
        self.register(request, action.seq);
    }

    pub(crate) fn register(&self, request: Request, seq: u64) {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((_, old)) = pending.insert(request.key(), (seq, Arc::new(AtomicBool::new(false)))) {
            old.store(true, Ordering::Release);
        }
    }

    pub(crate) fn cancel(&self, seq: u64) -> bool {
        let pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        if let Some((_, cancelled)) = pending.values().find(|(request, _)| *request == seq) {
            cancelled.store(true, Ordering::Release);
            true
        } else { false }
    }

    pub(crate) fn close(&self) {
        for (_, (_, cancelled)) in self.0.lock().unwrap_or_else(|error| error.into_inner()).drain() {
            cancelled.store(true, Ordering::Release);
        }
    }

    pub(crate) fn finish(&self, request: Request, seq: u64) -> bool {
        let mut pending = self.0.lock().unwrap_or_else(|error| error.into_inner());
        let key = request.key();
        if pending.get(&key).is_some_and(|(current, _)| *current == seq) {
            pending.remove(&key);
            true
        } else { false }
    }

    pub(crate) fn token(&self, request: Request, id: u64) -> Option<Arc<AtomicBool>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner()).get(&request.key())
            .filter(|(seq, _)| *seq == id).map(|(_, token)| Arc::clone(token))
    }

    pub(super) fn execute(
        &self, request: Request, action: &Action, revision: impl Fn() -> u64, tx: &Sender<ActorMsg>,
    ) -> Reply {
        let Some(cancelled) = self.token(request, action.seq) else { return Reply::superseded(action.seq, action.trace_id, revision()); };
        let (reply, receive) = mpsc::channel();
        let sent = !cancelled.load(Ordering::Acquire) && tx.send(ActorMsg::Bku2(Bku2ActorReq::Sequencer {
            request, cancelled: Arc::clone(&cancelled), reply,
        })).is_ok();
        // A pending actor can be behind other scene work; the reader still
        // updates the flag immediately on a replacement or client cancel.
        let result = sent.then(|| receive.recv()).transpose();
        if !self.finish(request, action.seq) {
            return Reply::superseded(action.seq, action.trace_id, revision());
        }
        if cancelled.load(Ordering::Acquire) {
            return Reply::cancelled(action.seq, action.trace_id, revision());
        }
        match result {
            Ok(Some(Ok((rev, bytes)))) => Reply::ok(action.seq, action.trace_id, rev, Some(bytes)),
            Ok(Some(Err(message))) => Reply::err(action.seq, action.trace_id, revision(), "RENDER_ERROR", message),
            _ => Reply::err(action.seq, action.trace_id, revision(), "SESSION_STOPPING", "actor stopped"),
        }
    }
}
