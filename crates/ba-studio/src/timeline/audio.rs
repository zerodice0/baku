use super::stream::Worker;
use crate::client::Socket;
use ba_ui_rpc::bku2::{ActionCall,sequencer::Pcm};
use std::{
    collections::VecDeque,
    sync::{Arc, Mutex, mpsc},
    time::Instant,
};

#[cfg_attr(target_os = "linux", path = "audio/alsa.rs")]
#[cfg_attr(not(target_os = "linux"), path = "audio/system.rs")]
mod output;

const RATE: f64 = 48_000.;
const BLOCK: usize = 16_384;
const BUFFER: usize = 2 * BLOCK;

#[derive(Clone, Copy)]
struct Timeline {
    first: i64,
    past: i64,
    origin: i64,
    fps: f64,
    range: [i32; 2],
    reverse: bool,
}

impl Timeline {
    fn new(frame: i32, fps: f64, range: [i32; 2], reverse: bool) -> Result<Self, String> {
        if !fps.is_finite() || fps <= 0. || range[1] < range[0] {
            return Err("Invalid audio playback range or frame rate".into());
        }
        let start = |frame: i64| (frame as f64 * RATE / fps).ceil() as i64;
        let first = start(i64::from(range[0]));
        let past = start(i64::from(range[1]) + 1);
        if past.checked_sub(first).is_none_or(|n| n == 0) {
            return Err("Audio playback range has no samples".into());
        }
        let mut timeline = Self { first, past, fps, range, reverse, origin: first };
        timeline.seek(frame);
        Ok(timeline)
    }

    fn seek(&mut self, frame: i32) {
        let frame = i64::from(frame.clamp(self.range[0], self.range[1]));
        self.origin = (((frame + i64::from(self.reverse)) as f64 * RATE / self.fps).ceil() as i64)
            .saturating_sub(i64::from(self.reverse)).clamp(self.first,self.past - 1);
    }

    fn sample(self, n: u64) -> i64 {
        let count = self.past - self.first;
        let step = i128::from(n % count as u64) * if self.reverse {-1} else {1};
        self.first + ((i128::from(self.origin - self.first) + step).rem_euclid(i128::from(count)) as i64)
    }

    fn frame(self, n: u64) -> i32 {
        let frame = (self.sample(n) as f64 * self.fps / RATE).floor() as i32;
        frame.clamp(self.range[0], self.range[1])
    }
}

struct Clock {
    time: Instant,
    start: f64,
    end: f64,
}

struct State {
    timeline: Timeline,
    pcm: VecDeque<[f32; 2]>,
    generation: u64,
    supplied: u64,
    played: f64,
    clock: VecDeque<Clock>,
    error: Option<String>,
}

impl State {
    fn fill<T>(&mut self, output: &mut [T], channels: usize, rate: u32, play_at: Instant, sample: impl Fn(f32) -> T) {
        let step = RATE / f64::from(rate);
        let start = self.played;
        for out in output.chunks_exact_mut(channels) {
            let fraction = self.played.fract();
            let consume = (fraction + step).floor() as usize;
            let needed = consume.max(1 + usize::from(fraction > 0.));
            if self.pcm.len() < needed { break; }
            let [l, r] = self.pcm[0];
            let [l, r] = if fraction == 0. { [l,r] } else {
                let [next_l, next_r] = self.pcm[1];
                let f = fraction as f32;
                [l + (next_l-l)*f, r + (next_r-r)*f]
            };
            if channels == 1 { out[0] = sample((l+r)*0.5); }
            else { out[0] = sample(l); out[1] = sample(r); }
            self.pcm.drain(..consume);
            self.played += step;
        }
        if self.played > start {
            let now=Instant::now();
            while self.clock.get(1).is_some_and(|next|next.time<=now){self.clock.pop_front();}
            self.clock.push_back(Clock {time:play_at,start,end:self.played});
        }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct Block {
    generation: u64,
    supplied: u64,
    pub start_sample: i64,
    pub frames: u32,
    reverse: bool,
}

type AudioBlock=(i64,Vec<[f32;2]>);
type Pending=mpsc::Receiver<Result<(u64,AudioBlock),String>>;

#[derive(Default)]
pub(crate) struct Playback {
    // The stream owns its callback; drop it before clearing playback state.
    stream: Option<output::Stream>,
    state: Option<Arc<Mutex<State>>>,
    worker:Option<Worker<AudioBlock>>,
    pending:Option<(Block,Pending)>,
}

impl Playback {
    pub(crate) fn start(&mut self, frame: i32, fps: f64, range: [i32; 2], reverse: bool) -> Result<(), String> {
        let timeline = Timeline::new(frame, fps, range, reverse)?;
        self.stop();
        let state = Arc::new(Mutex::new(State {
            timeline,pcm:VecDeque::with_capacity(BUFFER),generation:0,supplied:0,played:0.,
            clock:VecDeque::with_capacity(8),error:None,
        }));
        let stream = output::open(&state)?;
        self.stream = Some(stream);
        self.state = Some(state);
        Ok(())
    }

    pub(crate) fn stop(&mut self) {
        self.stream = None;
        self.state = None;
        self.worker=None;
        self.pending=None;
    }

    pub(crate) fn seek(&mut self, frame: i32) {
        let Some(mut state)=self.state.as_ref().and_then(|s|s.lock().ok()) else {return;};
        state.timeline.seek(frame);
        state.generation = state.generation.wrapping_add(1);
        state.pcm.clear();
        state.supplied = 0;
        state.played = 0.;
        state.clock.clear();
    }

    pub(crate) fn frame(&self) -> Option<i32> {
        let state = self.state.as_ref()?.lock().ok()?;
        let now=Instant::now();
        let clock=state.clock.iter().rev().find(|clock|clock.time<=now)?;
        let heard=clock.start+now.duration_since(clock.time).as_secs_f64()*RATE;
        Some(state.timeline.frame(heard.min(clock.end) as u64))
    }

    pub(crate) fn pump(&mut self,area_uid:u64,socket:&Socket,ctx:&egui::Context)->Result<(),String> {
        if let Some(state)=self.state.as_ref()
            && let Some(error)=state.lock().ok().and_then(|mut s|s.error.take())
        {
            return Err(error);
        }
        if let Some((block,rx))=self.pending.take(){
            match rx.try_recv(){
                Ok(result)=>{
                    let (_,(start,pcm))=result?;
                    if start!=block.start_sample {return Err("Mismatched sequencer audio block".into());}
                    self.enqueue(block,&pcm)?;
                }
                Err(mpsc::TryRecvError::Empty)=>{self.pending=Some((block,rx));return Ok(());}
                Err(mpsc::TryRecvError::Disconnected)=>return Err("Sequencer audio worker disconnected".into()),
            }
        }
        if let Some(block)=self.block() {
            let worker=self.worker.get_or_insert_with(||Worker::new(socket.clone(),decode_pcm));
            let call=ActionCall::SequencerPcm(Pcm{area_uid,start_sample:block.start_sample,frames:block.frames});
            self.pending=Some((block,worker.submit(call,ctx)?));
        }
        Ok(())
    }

    fn block(&self) -> Option<Block> {
        let state = self.state.as_ref()?.lock().ok()?;
        if state.pcm.len() > BLOCK || state.error.is_some() { return None; }
        let at = state.timeline.sample(state.supplied);
        let reverse = state.timeline.reverse;
        let contiguous = if reverse {at - state.timeline.first + 1} else {state.timeline.past - at};
        let frames = contiguous.min(BLOCK as i64) as u32;
        let start_sample = if reverse {at - (i64::from(frames)-1)} else {at};
        Some(Block { generation:state.generation, supplied:state.supplied, start_sample, frames, reverse })
    }

    fn enqueue(&mut self, block: Block, pcm: &[[f32; 2]]) -> Result<(), String> {
        let Some(mut state) = self.state.as_ref().and_then(|state|state.lock().ok()) else { return Ok(()); };
        if block.generation != state.generation || block.supplied != state.supplied { return Ok(()); }
        if pcm.len() != block.frames as usize { return Err("Truncated sequencer audio block".into()); }
        if block.reverse { state.pcm.extend(pcm.iter().rev().copied()); }
        else { state.pcm.extend(pcm.iter().copied()); }
        state.supplied += u64::from(block.frames);
        Ok(())
    }
}

fn decode_pcm(bytes:Vec<u8>)->Result<AudioBlock,String> {
    let Some((header,samples))=bytes.split_at_checked(12)else{return Err("Truncated sequencer PCM header".into());};
    let start=i64::from_le_bytes(header[..8].try_into().unwrap());
    let frames=u32::from_le_bytes(header[8..].try_into().unwrap()) as usize;
    if samples.len()!=8*frames || frames>BLOCK {return Err("Invalid sequencer PCM length".into());}
    let pcm=samples.chunks_exact(8).map(|frame|{
        [f32::from_le_bytes(frame[..4].try_into().unwrap()),f32::from_le_bytes(frame[4..].try_into().unwrap())]
            .map(|v|if v.is_finite(){v.clamp(-1.,1.)}else{0.})
    }).collect();
    Ok((start,pcm))
}
