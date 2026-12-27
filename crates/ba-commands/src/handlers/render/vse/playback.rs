use super::*;
use ba_core::dom::{Handle, Kind};
use std::collections::VecDeque;
use std::path::{Path, PathBuf};

const MEDIA_BUDGET: usize = 96 << 20;
const STRIP_BUDGET: usize = 96 << 20;
const THUMBNAIL_BUDGET: usize = 16 << 20;
type StripKey = (u64, u64, u64, u64);

struct MediaKey {
    path: PathBuf,
    video: bool,
    frame: u32,
    stream: u32,
    premultiplied: bool,
}

type Movie = (PathBuf, u32, ba_edit::codec::MovieReader);

#[derive(Default)]
pub(super) struct Frames {
    media: VecDeque<(MediaKey, Raster)>,
    movies: VecDeque<Movie>,
    strips: VecDeque<(StripKey, Raster)>,
    thumbnail_size:Option<[u32;2]>,
    thumbnail_reverse:bool,
    pictures:VecDeque<(Arc<Path>,u32,u32,Arc<image::RgbImage>)>,
}

fn keep<K>(frames: &mut VecDeque<(K, Raster)>, key: K, image: Raster, budget: usize) {
    let bytes = |raster: &Raster| raster.pixels.get().map_or(0, |p| p.len() * size_of::<Pixel>());
    let used = bytes(&image);
    if used > budget { return; }
    let mut size = used + frames.iter().map(|(_, frame)| bytes(frame)).sum::<usize>();
    while size > budget || frames.len() >= 32 {
        let Some((_, frame)) = frames.pop_front() else { break; };
        size -= bytes(&frame);
    }
    frames.push_back((key, image));
}

impl Frames {
    pub(super) fn media(&self, path: &Path, video: bool, frame: u32, stream: u32, premul: bool) -> Option<Raster> {
        self.media.iter().rev().find(|(key, _)| key.path == path && key.video == video
            && key.frame == frame && key.stream == stream && key.premultiplied == premul)
            .map(|(_, raster)| raster.clone())
    }

    pub(super) fn store_media(&mut self, path: &Path, video: bool, frame: u32, stream: u32, premultiplied: bool, image: Raster) {
        keep(&mut self.media, MediaKey { path: path.to_owned(), video, frame, stream, premultiplied }, image, MEDIA_BUDGET);
    }

    pub(super) fn strip(&self, key: &StripKey) -> Option<Raster> {
        self.strips.iter().rev().find(|(stored, _)| stored == key).map(|(_, raster)| raster.clone())
    }

    pub(super) fn store_strip(&mut self, key: StripKey, image: Raster) {
        keep(&mut self.strips, key, image, STRIP_BUDGET);
    }

    pub(super) fn picture(&mut self, path: &Path, stream: u32, frame: u32) -> anyhow::Result<Arc<image::RgbImage>> {
        if let Some((_,_,_,picture))=self.pictures.iter().rev()
            .find(|(file,track,at,_)|file.as_ref()==path&&*track==stream&&*at==frame)
        {
            return Ok(Arc::clone(picture));
        }
        let previous = self.movies.iter().position(|(cached, track, _)| cached == path && *track == stream)
            .and_then(|i| self.movies.remove(i));
        let backwards=previous.as_ref().is_some_and(|(_,_,reader)|!reader.can_read(frame));
        let window=self.thumbnail_size.filter(|_|backwards||self.thumbnail_reverse&&previous.is_none());
        let (path, mut reader) = match previous {
            Some((cached, _, reader)) if reader.can_read(frame) => (cached, reader),
            _ => (path.to_owned(), ba_edit::codec::MovieReader::open(path, stream)?),
        };
        let cancelled=&super::super::super::jobs::is_cancelled;
        let result=if let Some(size)=window {
            let path:Arc<Path>=Arc::from(path.as_path());
            let mut requested=None;
            let bytes=size[0] as usize*size[1] as usize*3;
            let capacity=(THUMBNAIL_BUDGET/bytes).clamp(1,64);
            let start=frame.saturating_sub(capacity.min(32) as u32-1);
            reader.visit_window(start,frame,cancelled,|at,pixels|{
                let image=Arc::new(small_picture(&pixels,size));
                if at==frame{requested=Some(image.clone());}
                while self.pictures.len()>=capacity{self.pictures.pop_front();}
                self.pictures.push_back((path.clone(),stream,at,image));
                Ok(())
            }).and_then(|()|requested.ok_or_else(||anyhow::anyhow!("movie frame is outside the decoded stream")))
        }else{
            reader.frame(frame,cancelled).map(|image|match self.thumbnail_size {
                Some(size)=>Arc::new(small_picture(&image,size)),
                None=>image,
            })
        };
        if result.is_ok() || super::super::super::jobs::is_cancelled() {
            if self.movies.len() == 6 { self.movies.pop_front(); }
            self.movies.push_back((path, stream, reader));
        }
        result
    }
}

fn small_picture(image:&image::RgbImage,[w,h]:[u32;2])->image::RgbImage {
    let scale=(f64::from(w)/f64::from(image.width())).min(f64::from(h)/f64::from(image.height())).min(1.);
    image::imageops::resize(image,(f64::from(image.width())*scale).round().max(1.) as u32,
        (f64::from(image.height())*scale).round().max(1.) as u32,image::imageops::FilterType::Triangle)
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct ViewKey {
    scene: u64,
    parent: u64,
    size: [u32; 2],
    render_size: i64,
    proxy: Option<u32>,
    channels: i64,
    eye: usize,
}

#[derive(Default)]
pub struct SequencerPlayback {
    revision: Option<(u64, u64)>,
    area: Option<Handle>,
    view: Option<ViewKey>,
    frames: Frames,
    thumbs:Frames,
    composite: Option<(u64, Arc<Vec<u8>>)>,
    audio: sound::PlaybackAudio,
    /// Unfinished waveform scans, oldest first.
    waves: Vec<WaveScan>,
}

/// An unfinished waveform: the request and document it belongs to, the next sample to read
/// and the peaks gathered so far.
struct WaveScan {
    key: (u64, u64, i64, u32, u32, u64, u64),
    position: i64,
    peaks: Vec<[f32;2]>,
}

/// Samples one waveform request reads before returning partial peaks (30 s at 48 kHz), so
/// a long strip does not hold up preview and audio requests.
const WAVEFORM_SLICE: i64 = 1_440_000;

impl SequencerPlayback {
    fn area(&mut self, engine: &NativeEngine, uid: u64) -> Option<Handle> {
        if let Some(area) = self.area.filter(|h| h.token() == uid && engine.value(*h).is_ok()) {
            return Some(area);
        }
        let active = engine.screen_active(None);
        let find_area = |screen| engine.collection_items(screen, "areas").ok()?.into_iter()
            .find(|area| area.token() == uid);
        let result = active.and_then(find_area).or_else(|| engine.items(Kind::Screen).into_iter()
            .filter(|screen| Some(*screen) != active).find_map(find_area));
        self.area = result;
        result
    }

    fn refresh(&mut self, engine: &NativeEngine) {
        let revision = (engine.doc_generation(), engine.authored_rev());
        if self.revision != Some(revision) {
            self.frames = Frames::default();
            self.thumbs = Frames::default();
            self.composite = None;
            self.area = None;
            self.revision = Some(revision);
        }
    }

    pub fn preview(
        &mut self, engine: &mut NativeEngine, area_uid: u64, frame: i32, subframe: f32, requested: [u32; 2],
    ) -> anyhow::Result<(u32, u32, Arc<Vec<u8>>)> {
        anyhow::ensure!(requested.iter().all(|&side| (1..=2048).contains(&side))
            && (0.0..1.0).contains(&subframe), "invalid sequencer preview request");
        anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "sequencer request cancelled");
        self.refresh(engine);
        let area = self.area(engine, area_uid).ok_or_else(|| anyhow::anyhow!("sequencer area no longer exists"))?;
        let area_data = engine.value(area)?;
        anyhow::ensure!(area_data.int("spacetype") == 8, "area is not a sequencer");
        let space = area_data.follow("spacedata.first").ok_or_else(|| anyhow::anyhow!("missing sequencer space"))?;
        let render_size = space.int("render_size");
        let show_channel = space.int("chanshown");
        let eye = space.int("multiview_eye").max(0) as usize;
        let proxy = proxy_selection(space);
        let scene_handle = sequencer_scene(engine, Some(area), true)?;
        let doc = engine.checkpoint();
        let scene = doc.document().get(scene_handle.old()).ok_or_else(|| anyhow::anyhow!("missing sequencer scene"))?;
        let source = [scene.int("r.xsch").max(1) as f64, scene.int("r.ysch").max(1) as f64];
        let scale = (f64::from(requested[0]) / source[0]).min(f64::from(requested[1]) / source[1]);
        let [w, h] = source.map(|n| (n * scale).round().max(1.) as u32);
        let parent = scene.follow("ed").map(|ed| ed.follow("current_meta_strip").unwrap_or(ed));
        let key = ViewKey { scene: scene.old(), parent: parent.map_or(0, |row| row.old()), size: [w, h], render_size, proxy, channels: show_channel, eye };
        if self.view != Some(key) {
            self.frames.strips.clear();
            self.composite = None;
            self.view = Some(key);
        }
        let time = f64::from(frame) + f64::from(subframe);
        if let Some((cached, pixels)) = &self.composite && *cached == time.to_bits() {
            return Ok((w, h, Arc::clone(pixels)));
        }
        let blend_path = PathBuf::from(engine.file_path());
        let working = Space::scene(scene);
        let pixels = if let Some(parent) = parent.filter(|_| render_size != -1) {
            let mut ctx = Context {
                eng: engine, scene, w: w as usize, h: h as usize, samples: 1, device: None,
                scene_chain: vec![scene.old()], evaluating: HashSet::new(), blend_path,
                space: working, warned: HashSet::new(), resolve: None, proxy_percent: proxy,
                preview_error: None, playback: Some(&mut self.frames), preview_view: Some(eye),
            };
            let max = if show_channel > 0 { show_channel } else { i64::MAX };
            working.convert(ctx.stack(parent, time, max, &scene_action(scene, time as f32), 0), Space::LINEAR)
        } else {
            Raster::filled(w as usize, h as usize, [0.; 4])
        };
        anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "sequencer request cancelled");
        let (view,_) = super::super::display_view_settings(engine,ba_core::blend_bridge::extract_scene_color_settings(scene))?;
        let rgba = Arc::new(display(pixels, &view, scene.float("r.dither_intensity"))?);
        self.composite = Some((time.to_bits(), Arc::clone(&rgba)));
        Ok((w, h, rgba))
    }

    fn overview_area(&mut self,engine:&NativeEngine,uid:u64)->anyhow::Result<Handle> {
        self.refresh(engine);
        self.area(engine,uid).filter(|&area|engine.value(area).is_ok_and(|r|r.int("spacetype")==8))
            .ok_or_else(||anyhow::anyhow!("sequencer area no longer exists"))
    }

    pub fn thumbnail(&mut self,engine:&mut NativeEngine,area:u64,strip:u64,frame:i32,size:[u32;2])
        ->anyhow::Result<(u32,u32,Vec<u8>)>
    {
        let area=self.overview_area(engine,area)?;
        let settings=engine.value(area)?.follow("spacedata.first");
        let proxy_percent=settings.and_then(proxy_selection);
        let eye=settings.map_or(0,|s|s.int("multiview_eye").max(0) as usize);
        let scene=sequencer_scene(engine,Some(area),true)?;
        let doc=engine.checkpoint();
        let scene=doc.document().get(scene.old()).ok_or_else(||anyhow::anyhow!("sequencer scene disappeared"))?;
        let strip=overview_strip(scene,strip).filter(|r|matches!(r.int("type"),0|3|6))
            .ok_or_else(||anyhow::anyhow!("thumbnail strip no longer exists"))?;
        if self.thumbs.thumbnail_size!=Some(size) {
            self.thumbs=Frames{thumbnail_size:Some(size),..Frames::default()};
        }
        self.thumbs.thumbnail_reverse=strip.int("flag")&(1<<7)!=0;
        let blend_path=PathBuf::from(engine.file_path());
        let space=Space::scene(scene);
        let mut context=Context{eng:engine,scene,w:size[0] as usize,h:size[1] as usize,samples:1,device:None,
            scene_chain:vec![scene.old()],evaluating:HashSet::new(),blend_path,space,warned:HashSet::new(),
            resolve:None,proxy_percent,preview_error:None,playback:Some(&mut self.thumbs),preview_view:Some(eye)};
        let time=source_frame(strip,fps(scene),f64::from(frame));
        let (raster,_scale)=context.media(strip,time.floor())?;
        let raster=space.convert(raster,Space::LINEAR);
        let (view,_)=super::super::display_view_settings(engine,ba_core::blend_bridge::extract_scene_color_settings(scene))?;
        let scale=(size[0] as f64/raster.w as f64).min(size[1] as f64/raster.h as f64).min(1.);
        let [w,h]=[raster.w,raster.h].map(|v|(v as f64*scale).round().max(1.) as usize);
        let raster=if [w,h]==[raster.w,raster.h]{raster}else{
            let mut out=Raster::filled(w,h,[0.;4]);
            for (i,dst) in out.pixels_mut().iter_mut().enumerate(){
                *dst=raster.pixel((i/w)*raster.h/h*raster.w+(i%w)*raster.w/w);
            }
            out
        };
        Ok((w as u32,h as u32,display(raster,&view,0.)?))
    }

    /// Peaks of a sound strip and whether all of them are read. Repeat the request until it
    /// reports completion.
    pub fn waveform(&mut self,engine:&NativeEngine,area:u64,id:u64,start:i64,step:u32,bins:u32)
        ->anyhow::Result<(Vec<[f32;2]>,bool)>
    {
        let key=(area,id,start,step,bins,engine.authored_rev(),engine.doc_generation());
        let area=self.overview_area(engine,area)?;
        let scene=engine.value(sequencer_scene(engine,Some(area),true)?)?;
        let strip=overview_strip(scene,id).filter(|r|r.int("type")==4)
            .ok_or_else(||anyhow::anyhow!("sound strip no longer exists"))?;
        let [a,b]=bounds(strip,fps(scene));
        let sample=|frame| (f64::from(frame)*48000./fps(scene)).ceil() as i64;
        let step=i64::from(step);
        let past=start+i64::from(bins)*step;
        let first=start.max(sample(a));
        let end=past.min(sample(b));
        let resumed=self.waves.iter().position(|scan|scan.key==key).map(|at|self.waves.remove(at));
        let (mut position,mut peaks)=match resumed {
            Some(scan)=>(scan.position,scan.peaks),
            None=>(first,(0..bins).map(|bin|{
                let at=start+i64::from(bin)*step;
                if at<first||at+step>end {[0.;2]} else {[f32::INFINITY,f32::NEG_INFINITY]}
            }).collect::<Vec<_>>()),
        };
        let slice_end=end.min(position.saturating_add(WAVEFORM_SLICE));
        while position<slice_end {
            anyhow::ensure!(!super::super::super::jobs::is_cancelled(),"waveform request cancelled");
            let block=(end-position).min(16_384) as usize;
            let pcm=self.audio.read_strip(engine,scene,position,block,Some(id))?;
            let mut offset=0;
            while offset<block {
                let sample=position-start+offset as i64;
                let bin=(sample/step) as usize;
                let next=(offset+(step-sample%step) as usize).min(block);
                for &[left,right] in pcm[offset*2..next*2].as_chunks::<2>().0 {
                    peaks[bin][0]=peaks[bin][0].min(left.min(right));
                    peaks[bin][1]=peaks[bin][1].max(left.max(right));
                }
                offset=next;
            }
            position+=block as i64;
        }
        if position>=end {return Ok((peaks,true));}
        // Bins not reached yet draw as silence.
        let shown=peaks.iter().map(|&[low,high]|if low<=high {[low,high]}else{[0.;2]}).collect();
        if self.waves.len()>=8 {self.waves.remove(0);}
        self.waves.push(WaveScan{key,position,peaks});
        Ok((shown,false))
    }

    pub fn pcm(&mut self, engine: &NativeEngine, area: u64, start: i64, frames: u32) -> anyhow::Result<Vec<f32>> {
        anyhow::ensure!((1..=16_384).contains(&frames), "invalid sequencer PCM block size");
        anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "sequencer request cancelled");
        self.refresh(engine);
        let area = self.area(engine, area);
        let is_vse = area.is_some_and(|h| engine.value(h).is_ok_and(|r| r.int("spacetype") == 8));
        let scene = engine.value(sequencer_scene(engine, area, is_vse)?)?;
        self.audio.read(engine, scene, start, frames as usize)
    }
}

fn overview_strip(scene:Record<'_>,id:u64)->Option<Record<'_>> {
    let ed=scene.follow("ed")?;
    ed.follow("current_meta_strip").unwrap_or(ed).list("seqbase").find(|strip|strip.old()==id)
}

fn proxy_selection(space:Record<'_>)->Option<u32> {
    if space.int("flag")&(1<<17)==0{return None;}
    match space.int("render_size") {n @ (25|50|75)=>Some(n as u32),99=>Some(100),_=>None}
}

fn sequencer_scene(engine: &NativeEngine, area: Option<Handle>, use_workspace: bool) -> ba_core::dom::Result<Handle> {
    let mut window = engine.screen_window();
    if let Some(owner) = area.and_then(|area| engine.screen_owner(area).ok())
        && engine.screen_active(window) != Some(owner)
    {
        window = engine.items(Kind::WindowManager).into_iter()
            .filter_map(|manager| engine.screen_windows(manager).ok())
            .flatten().find(|&window| engine.screen_active(Some(window)) == Some(owner));
    }
    if use_workspace && let Some(workspace) = engine.screen_workspace(window)
        && let Some(scene) = engine.ptr(workspace, "sequencer_scene").ok().flatten()
    {
        return Ok(scene);
    }
    if let Some(window) = window && let Some(scene) = engine.ptr(window, "scene").ok().flatten() {
        return Ok(scene);
    }
    engine.active_scene()
}

fn display(raster: Raster, view: &ba_imaging::view::DisplayView, dither: f32) -> anyhow::Result<Vec<u8>> {
    let mut out = Vec::with_capacity(raster.w * raster.h * 4);
    let byte = |v: f32| (v.clamp(0., 1.) * 255. + 0.5) as u8;
    for (i, &[r, g, b, a]) in raster.pixels().iter().enumerate() {
        if i % 4096 == 0 {
            anyhow::ensure!(!super::super::super::jobs::is_cancelled(), "sequencer request cancelled");
        }
        let color = if a != 0. && a != 1. { [r / a, g / a, b / a] } else { [r, g, b] };
        let [r, g, b] = view.apply(color);
        let noise = super::super::display_dither(raster.w as u32, raster.h as u32, i, dither);
        out.extend([byte(r + noise), byte(g + noise), byte(b + noise), byte(a)]);
    }
    Ok(out)
}
