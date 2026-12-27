use super::*;
use crate::handlers::assets::{Journal,SessionFiles};
use crate::native_assets_ops::files::{DirectFiles,FileHost,Output,Payload,stage_beside};
use crate::native_script_ops::{fs::Jail,rna::{apidata::{clip_metadata,read_bounded},resolve_caller_media_path}};
use ba_core::dom::{PlaneMarker,TrackingFrame,media::{ImagePixels,decode_bounded_image_pixels}};
use ba_edit::codec::{MovieReader,MovieTrackingFrame};
use ba_track::{GrayImage,MotionModel,Region,TrackPyramid,TrackerOptions};
use std::{collections::HashMap,fs::File,io::{Read,Seek,SeekFrom,Write},path::{Path,PathBuf},sync::Arc};
use glam::DVec2;
use rayon::prelude::*;

fn source(run:&Run<'_>,clip:Handle)->Rna<PathBuf>{
    resolve_caller_media_path(run,run.engine.apidata_movieclip_filepath(clip)?,"Movie Clip")
}
#[derive(Clone,Copy)]
enum FrameKind { Movie, Sequence, ProxyJpeg }
struct FrameSource {
    path:PathBuf,
    kind:FrameKind,
    offset:i32,
    jail:Option<Arc<Jail>>,
}
impl FrameSource {
    fn original(run:&Run<'_>,clip:Handle)->Rna<Self>{
        let path=source(run,clip)?;
        Self::new(run.engine,clip,path,run.policy.root.is_some().then(||run.jail.clone()))
    }
    fn new(e:&NativeEngine,clip:Handle,path:PathBuf,jail:Option<Arc<Jail>>)->Rna<Self>{
        let v=e.value(clip)?;
        Ok(Self{path,kind:if v.int("source")==2{FrameKind::Movie}else{FrameKind::Sequence},
            offset:v.int("frame_offset") as i32,jail})
    }
    fn movie(&self)->bool{matches!(self.kind,FrameKind::Movie)}
    fn index(&self,frame:i32)->Option<i32>{frame.checked_sub(1)?.checked_add(self.offset).filter(|&i|i>=0)}
    fn read(&self,index:i32)->Rna<ImagePixels>{
        if self.movie(){
            let img=ba_edit::codec::movie_frame_stream(&self.path,0,index as u32).map_err(|e|ShimError::missing(format!("movie frame: {e}")))?;
            return movie_pixels(&img);
        }
        let path=match self.kind{
            FrameKind::Sequence=>ba_core::blend_bridge::motion_tracking::sequence_frame_path(&self.path,index)
                .ok_or_else(||ShimError::missing("movie clip sequence frame"))?,
            FrameKind::ProxyJpeg=>self.path.join(format!("{:08}.jpg",i64::from(index)+1)),
            FrameKind::Movie=>unreachable!("handled above"),
        };
        let path=if let Some(jail)=&self.jail{
            jail.resolve("Movie Clip frame",&path.to_string_lossy(),false).map_err(ShimError::value)?
        }else{path};
        decode_bounded_image_pixels(&read_bounded(&path)?)
    }
}
fn movie_pixels(img: &::image::RgbImage) -> Rna<ImagePixels> {
    let (w,h)=img.dimensions();
    let w=w as usize;
    let mut rgba=vec![0.;w*h as usize*4];
    let convert=|(y,row):(usize,&mut [f32])|{
        let off=(h as usize-1-y)*w*3;
        let src=&img.as_raw()[off..off+w*3];
        for (rgb,rgba) in src.as_chunks::<3>().0.iter().zip(row.as_chunks_mut::<4>().0){
            *rgba=[f32::from(rgb[0])*(1./255.),f32::from(rgb[1])*(1./255.),f32::from(rgb[2])*(1./255.),1.];
        }
    };
    if w*h as usize>=256*1024{
        rgba.par_chunks_mut(w*4).enumerate().for_each(convert);
    }else{
        rgba.chunks_exact_mut(w*4).enumerate().for_each(convert);
    }
    ImagePixels::new(w as u32,h,rgba)
}

fn cached_pixels(frame:&TrackingFrame)->Rna<Arc<ImagePixels>>{
    match frame{
        TrackingFrame::Movie(im)=>movie_pixels(im).map(Arc::new),
        TrackingFrame::Image(im)=>Ok(im.clone()),
    }
}

enum TrackRaster {
    Movie(MovieTrackingFrame),
    Cached(Arc<TrackingFrame>),
    Image(ImagePixels),
}
impl TrackRaster {
    fn size(&self)->[usize;2]{
        match self {
            Self::Movie(im)=>im.size(),
            Self::Cached(frame)=>match frame.as_ref(){
                TrackingFrame::Movie(im)=>[im.width() as usize,im.height() as usize],
                TrackingFrame::Image(im)=>[im.width as usize,im.height as usize],
            },
            Self::Image(im)=>[im.width as usize,im.height as usize],
        }
    }

    fn intensity(&self,x:usize,y:usize,weights:[f32;3])->f32{
        let luma=|r,g,b|r*weights[0]+g*weights[1]+b*weights[2];
        let float=|im:&ImagePixels|{
            let offset=(y*im.width as usize+x)*4;
            luma(im.rgba[offset],im.rgba[offset+1],im.rgba[offset+2])
        };
        match self {
            Self::Movie(im)=>im.intensity(x,y,weights),
            Self::Image(im)=>float(im),
            Self::Cached(frame)=>match frame.as_ref(){
                TrackingFrame::Movie(im)=>{
                    let offset=((im.height() as usize-1-y)*im.width() as usize+x)*3;
                    let rgb=im.as_raw();
                    luma(f32::from(rgb[offset])*(1./255.),f32::from(rgb[offset+1])*(1./255.),f32::from(rgb[offset+2])*(1./255.))
                },
                TrackingFrame::Image(im)=>float(im),
            },
        }
    }
}

type MovieFrame=Result<(u32,MovieTrackingFrame),String>;

enum TrackingDecoder {
    Forward(std::sync::mpsc::Receiver<MovieFrame>),
    Backward{file:File,start:u32,end:u32,width:u32,height:u32},
}
impl TrackingDecoder{
    fn open(media:&FrameSource,first:i32,last:i32,backwards:bool,progress:&dyn Fn(f32)->bool)->Rna<Self>{
        let s=media.index(first).unwrap_or(0) as u32;
        let e=media.index(last).ok_or_else(||ShimError::range("movie clip frame before start"))? as u32;
        if backwards{
            let root=ba_supervisor::resolve_runtime_root(None);
            std::fs::create_dir_all(&root).map_err(track_io)?;
            let mut file=tempfile::tempfile_in(root).map_err(track_io)?;
            let (mut width,mut height,mut end)=(0,0,s);
            ba_edit::codec::visit_movie_frame_range(&media.path,0,s..=e,|i,_,frame|{
                if !progress(0.2*(i-s) as f32/(e-s).max(1) as f32){anyhow::bail!("tracking cancelled");}
                (width,height)=frame.dimensions();
                file.write_all(frame.as_raw())?;
                end=i;
                Ok(())
            }).map_err(track_io)?;
            return Ok(Self::Backward{file,start:s,end,width,height});
        }
        let path=media.path.clone();
        let (tx,rx)=std::sync::mpsc::sync_channel(2);
        std::thread::Builder::new().name("clip-decode".into()).spawn(move ||{
            let result=MovieReader::open(&path,0).and_then(|mut reader|reader.visit_tracking_window(s,e,|i,frame|{
                tx.send(Ok((i,frame))).map_err(|_|anyhow::anyhow!("tracking stopped"))
            }));
            if let Err(err)=result{let _=tx.send(Err(err.to_string()));}
        }).map_err(track_io)?;
        Ok(Self::Forward(rx))
    }

    fn frame(&mut self,index:u32)->Rna<MovieTrackingFrame>{
        let img=match self{
            Self::Forward(rx)=>loop{
                let (i,img)=rx.recv().map_err(track_io)?.map_err(track_io)?;
                if i==index{return Ok(img);}
                if i>index{return Err(ShimError::missing("tracking frame is outside the decode window"));}
            },
            Self::Backward{file,start,end,width,height}=>{
                if index<*start||index>*end||*width==0{return Err(ShimError::missing("tracking frame is outside the decode range"));}
                let bytes=*width as usize * *height as usize * 3;
                let offset=(bytes as u64).checked_mul(u64::from(index-*start)).ok_or_else(||ShimError::range("movie spool offset"))?;
                file.seek(SeekFrom::Start(offset)).map_err(track_io)?;
                let mut pixels=vec![0;bytes];
                file.read_exact(&mut pixels).map_err(track_io)?;
                ::image::RgbImage::from_raw(*width,*height,pixels).ok_or_else(||ShimError::invalid("tracking raster dimensions"))?
            }
        };
        Ok(MovieTrackingFrame::rgb(img))
    }
}

fn track_io(error:impl std::fmt::Display)->ShimError{ShimError::value(format!("Movie tracking: {error}"))}
fn load_frame(run:&Run<'_>,clip:Handle,frame:i32)->Rna<Arc<ImagePixels>> {
    let source=FrameSource::original(run,clip)?;
    let i=source.index(frame).ok_or_else(||ShimError::range("movie clip frame before start"))?;
    if let Some(p)=run.engine.tracking_cached_frame(&source.path,i){return cached_pixels(&p);}
    source.read(i).map(Arc::new)
}

pub(super) fn open(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let name=k.get("files").and_then(Value::as_array).and_then(|a|a.first()).and_then(|v|v.get("name")).and_then(Value::as_str).filter(|s|!s.is_empty());
    let directory=operator_string(k,"directory","")?;
    // As Blender's open_exec: the file is named by `directory` and `files`.
    let raw=if let Some(name)=name{Path::new(directory).join(name)}
    else if t.invoked(){
        if run.policy.confined()||run.policy.rollback||!run.engine.screen_editor_attached(){return Ok(CANCELLED);}
        if let Ok(space)=space(run.engine,t){run.engine.file_dialog_path_target("clip.open",space,"clip");}
        run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest{
            kind:"CLIP_OPEN",operator:"clip.open",properties:k.clone(),title:"Open Clip",mode:"open_files",filepath:directory.to_owned(),
        });
        return Ok("RUNNING_MODAL");
    }else{return Err(ShimError::value("No files selected to be opened"));};
    let raw=raw.to_string_lossy();
    let path=match resolve_caller_media_path(run,&raw,"Open Clip"){Ok(p)=>p,Err(_)=>return Ok(CANCELLED)};
    let (format,size,frames)=match clip_metadata(run,&path){Ok(p)=>p,Err(_)=>return Ok(CANCELLED)};
    let name=path.file_name().and_then(|p|p.to_str()).unwrap_or("Movie Clip");
    let existing=run.engine.items(Kind::MovieClip).into_iter().find(|&h|source(run,h).is_ok_and(|p|p==path));
    let stored=if operator_bool(k,"relative_path",true)?&&!raw.starts_with("//")
        &&Path::new(&run.engine.file_path()).is_absolute(){
        run.engine.object_relative_file_path(&path.to_string_lossy(),true)
    }else{raw.into_owned()};
    let c=if let Some(h)=existing {h}else{
        let h=run.engine.apidata_movieclip(name,&stored)?;run.engine.apidata_clip_meta(h,format,size,frames)?;h
    };
    let target=run.engine.take_file_dialog_path_target("clip.open").map(|(space,_)|space)
        .or_else(||space(run.engine,t).ok());
    if let Some(h)=target{run.engine.set_ptr(h,"clip",Some(c))?;}
    run.engine.apidata_user_real(c)?;
    Ok(FINISHED)
}
pub(super) fn reload(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(c)=context_clip(run.engine,t)else{return Ok(CANCELLED);};
    let raw=run.engine.apidata_movieclip_filepath(c)?;
    let path=crate::expand_path(raw,&run.engine.file_path()).ok().map(PathBuf::from);
    if !run.policy.rollback{
        for id in ["clip.prefetch","clip.track_markers","clip.rebuild_proxy"]{cancel_job(run.engine,id);}
        run.engine.tracking_cache_clear();
    }
    if let Ok(path)=source(run,c) && let Ok((format,size,frames))=clip_metadata(run,&path){run.engine.apidata_clip_meta(c,format,size,frames)?;}
    run.commands.media_reloaded(run.engine,path.as_deref());Ok(FINISHED)
}

fn channel_weights(flags:i64)->[f32;3]{
    let mut weights=[0.2126,0.7152,0.0722];
    for (i,w) in weights.iter_mut().enumerate(){if flags&(4<<i)!=0{*w=0.;}}
    let sum=weights.iter().sum::<f32>();
    if sum>0.{for w in &mut weights{*w/=sum;}}
    weights
}

fn grayscale(im:&ImagePixels,flags:i64)->Vec<f32>{
    let weights=channel_weights(flags);
    let pixels=im.rgba.as_chunks::<4>().0;
    let luma=|p:&[f32;4]|p[0]*weights[0]+p[1]*weights[1]+p[2]*weights[2];
    if pixels.len()>=256*1024{pixels.par_iter().with_min_len(64*1024).map(luma).collect()}
    else{pixels.iter().map(luma).collect()}
}
fn gray<'a>(im:&ImagePixels,rows:&'a [f32])->GrayImage<'a>{GrayImage{width:im.width as usize,height:im.height as usize,pixels:rows}}
fn polygons(root:ba_blend::Value<'_>,frame:i32)->Vec<Vec<[f32;2]>>{
    let Some(layer)=root.list("layers").find(|l|l.int("flag")&1!=0)else{return Vec::new();};
    let f=layer.list("frames").filter(|f|f.int("framenum")<=i64::from(frame)).last();
    f.into_iter().flat_map(|f|f.list("strokes")).filter_map(|s|{
        let p=s.array("points").map(|p|[p.float("x"),p.float("y")]).collect::<Vec<_>>();
        (p.len()>=3).then_some(p)
    }).collect()
}
fn contains(p:[f32;2],quad:&[[f32;2]])->bool {
    let mut hit=false;
    for i in 0..quad.len(){let [x,y]=quad[i];let [u,v]=quad[(i+1)%quad.len()];if (y>p[1])!=(v>p[1]) && p[0]<(u-x)*(p[1]-y)/(v-y)+x{hit=!hit;}}
    hit
}

pub(super) fn detect(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(run.engine,t)?;let o=active(run.engine,c)?;let f=frame(run.engine,t,c)?;
    let im=match load_frame(run,c,f){Ok(p)=>p,Err(_)=>return Err(ShimError::value("Feature detection requires valid clip frame"))};
    let data=grayscale(&im,0);
    let o2=ba_track::DetectOptions{margin:operator_int(k,"margin",16)?.max(0) as usize,
        min_distance:operator_int(k,"min_distance",120)?.max(0) as usize,harris_threshold:number(k,"threshold",0.5)?.max(0.0001)/100000.,..Default::default()};
    let placement=en(k,"placement",&["FRAME","INSIDE_GPENCIL","OUTSIDE_GPENCIL"])?;
    let polygon=if placement==0{Vec::new()}else{run.engine.value(c)?.follow("gpd").map_or(Vec::new(),|g|polygons(g,f))};
    let features=ba_track::detect(gray(&im,&data),&o2);
    let points=features.into_iter().rev().filter_map(|p|{
        let p=[(p.x as f32+0.5)/im.width as f32,(p.y as f32+0.5)/im.height as f32];
        (polygon.is_empty()||polygon.iter().any(|v|contains(p,v))==(placement==1)).then_some(p)
    }).collect::<Vec<_>>();
    run.engine.tracking_add_features(c,o,f,&points)?;
    Ok(FINISHED)
}

struct Track {
    handle:Handle, marker_ptr:u64, markers:Vec<Marker>, model:MotionModel,flags:i64,alg:i64,prev:bool,keyframe:Option<Marker>,margin:i64,limit:i32,corr:f64,
    mask:Vec<Vec<[f32;2]>>, done:bool,dirty:bool,
}
fn track_pixel(position:[f32;2],relative:[f32;2],size:[f32;2])->[f64;2] {
    // Keep the float rounding before selecting the integer sampling lattice.
    std::array::from_fn(|i|f64::from((position[i]+relative[i])*size[i]-0.5))
}
fn pattern(m:Marker,size:[f32;2])->Region {
    Region{center:track_pixel(m.position,[0.;2],size),corners:m.corners.map(|v|track_pixel(m.position,v,size))}
}
fn keyframe_reference(markers:&[Marker],frame:i32,dir:i32)->Option<Marker>{
    let mut fallback=None;
    let mut i=markers.partition_point(|m|m.frame<=frame).saturating_sub(1);
    while let Some(m)=markers.get(i).copied(){
        if m.flags&3==0{return Some(m);}
        let next=i.checked_add_signed(-dir as isize);
        if m.flags&1==0 && next.and_then(|j|markers.get(j)).is_none_or(|m|m.flags&1!=0){
            fallback.get_or_insert(m);
        }
        let Some(j)=next else{break;};i=j;
    }
    fallback
}
fn predict(markers:&[Marker],current:Marker,target:i32,dir:i32,size:[f32;2])->Option<Marker>{
    const HISTORY:usize=21;
    const DT:f64=3.8;
    let mut history=[current;HISTORY];
    let boundary=markers.partition_point(|m|m.frame<=target);
    let mut n=0;
    let mut remember=|m:&Marker|{
        if m.flags&1==0&&m.frame!=target{
            history[n]=*m;n+=1;
        }
        n<HISTORY
    };
    if dir>0 {
        for m in markers[..boundary].iter().rev(){if !remember(m){break;}}
    }else{
        for m in &markers[boundary..]{if !remember(m){break;}}
    }
    if n<3{return None;}
    let to_px=|m:Marker|DVec2::from_array(track_pixel(m.position,[0.;2],size));
    let mut pos=to_px(history[n-1]);let mut vel=DVec2::ZERO;
    let (mut pp,mut pv,mut vv)=(10.,0.,1.);
    let mut f=history[n-1].frame;
    for m in history[..n-1].iter().rev(){
        let steps=f.abs_diff(m.frame) as f64;
        let time=DT*steps;
        pos+=vel*time;
        let sum=steps*(steps-1.)*0.5;
        let sum2=sum*(2.*steps-1.)/3.;
        pp+=2.*time*pv+time*time*vv+35.*steps+5.*DT*DT*sum2;
        pv+=time*vv+5.*DT*sum;
        vv+=steps*5.;
        let noise=pp+0.01;
        let delta=to_px(*m)-pos;
        pos+=delta*(pp/noise);
        vel+=delta*(pv/noise);
        vv-=pv*pv/noise;
        pv*=0.01/noise;
        pp*=0.01/noise;
        f=m.frame;
    }
    pos+=vel*(DT*f.abs_diff(target) as f64);
    let position=std::array::from_fn(|i|(pos[i] as f32+0.5)/size[i]);
    Some(Marker{position,..history[0]})
}
fn mask_columns(t:&Track,region:Region,[w,h]:[usize;2])->Vec<f32> {
    if t.alg&8==0||t.mask.is_empty(){return Vec::new();}
    let mut mask=vec![0.;w*h];
    let mut lo=DVec2::splat(f64::INFINITY);let mut hi=DVec2::splat(f64::NEG_INFINITY);
    for p in region.corners{let p=DVec2::from_array(p);lo=lo.min(p);hi=hi.max(p);}
    for y in lo.y.floor().max(0.) as usize..=(hi.y.ceil() as usize).min(h-1){for x in lo.x.floor().max(0.) as usize..=(hi.x.ceil() as usize).min(w-1){
        let p=[x as f32/w as f32,y as f32/h as f32];
        mask[y*w+x]=if t.mask.iter().any(|v|contains(p,v)){1.}else{0.};
    }}
    mask
}
fn tracked<const REFINE:bool>(t:&Track,reference:Marker,current:Marker,target_frame:i32,dir:i32,src:[usize;2],dst:[usize;2],a:&TrackPyramid<'_>,b:&TrackPyramid<'_>)->Option<Marker>{
    let size1=src.map(|n|n as f32);let size=dst.map(|n|n as f32);
    let crop=|m:Marker,s:[f32;2]|[m.search_min,m.search_max].map(|x|track_pixel(m.position,x,s));
    let r=pattern(reference,size1);
    let mask=mask_columns(t,r,src);
    let options=TrackerOptions{model:t.model,min_correlation:t.corr,brute:t.alg&1!=0,normalize:t.alg&4!=0,
        source_search:Some(crop(reference,size1)),max_iterations:20,tolerance:0.005,
        mask:(!mask.is_empty()).then(||GrayImage{width:src[0],height:src[1],pixels:&mask}),..Default::default()};
    let predicted=(!REFINE).then(||predict(&t.markers,current,target_frame,dir,size)).flatten();
    let estimate=predicted.unwrap_or(current);
    let run=|brute|ba_track::track_prepared(a,b,r,pattern(estimate,size),&TrackerOptions{
        search:Some(crop(estimate,size)),brute,..options
    });
    let (result,_)=if predicted.is_some()&&options.brute{run(false).or_else(||run(true))?}else{run(options.brute)?};
    let center=result.center.map(|v|v as f32);
    let position=std::array::from_fn(|i|(center[i]+0.5)/size[i]);
    let corners=result.corners.map(|p|std::array::from_fn(|i|(p[i] as f32-center[i])/size[i]));
    Some(Marker{frame:target_frame,position,corners,flags:2,..estimate})
}

pub(super) fn track<const REFINE:bool>(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    const ID:&str="clip.track_markers";
    let scene=t.scene(run.engine)?;
    if !REFINE {
        if let Some(status)=job_event(run,t,ID,warnings){return Ok(status);}
        if run.engine.session_job_running(ID){return Ok(CANCELLED);}
    }
    if run.cancelled(){return Ok(CANCELLED);}
    let c=clip(run.engine,t)?;let start=frame(run.engine,t,c)?;
    let clip=run.engine.value(c)?;
    let offset=clip.int("start_frame") as i32-1;let length=clip.int("len") as i32;
    let backwards=operator_bool(k,"backwards",false)?;let dir=if backwards{-1}else{1};
    let s=run.engine.value(scene)?;
    let sequence=!REFINE&&operator_bool(k,"sequence",false)?;
    let mut end=if REFINE{start}else if sequence{s.int(if backwards{"r.sfra"}else{"r.efra"}) as i32-offset}else{start+dir};
    let mut tracks=Vec::new();
    for h in markers::selected(run.engine,t,c)? {
        let v=run.engine.value(h)?;
        if !REFINE&&v.int("flag")&64!=0{continue;}
        let markers=v.array("markers").map(Marker::read).collect::<Vec<_>>();
        if Marker::at(&markers,start).is_none_or(|m|!REFINE&&m.flags&1!=0){continue;}
        let prev=v.int("pattern_match")==1;
        let keyframe=if prev{None}else{keyframe_reference(&markers,start,dir)};
        tracks.push(Track{handle:h,marker_ptr:v.ptr("markers"),markers,model:match v.int("motion_model"){
            1=>MotionModel::TranslationRotation,2=>MotionModel::TranslationScale,3=>MotionModel::Similarity,4=>MotionModel::Affine,5=>MotionModel::Homography,_=>MotionModel::Translation},
            flags:v.int("flag"),alg:v.int("algorithm_flag"),prev,keyframe,margin:v.int("margin"),
            corr:f64::from(v.float("minimum_correlation")),limit:v.int("frames_limit") as i32,done:false,dirty:false,
            mask:v.follow("gpd").map_or(Vec::new(),|g|polygons(g,start))});
    }
    if REFINE&&tracks.is_empty(){return Ok(FINISHED);}if tracks.is_empty(){return Ok(CANCELLED);}
    if sequence && let Some(max)=tracks.iter().filter(|t|t.limit>0).map(|t|t.limit).min(){if dir>0{end=end.min(start+max);}else{end=end.max(start-max);}}
    if !REFINE&&(end-start)*dir<0{return Ok(CANCELLED);}
    let Ok(media)=FrameSource::original(run,c)else{return Ok(CANCELLED);};
    let h=space(run.engine,t)?;
    if sequence&&t.invoked(){
        let cached=run.engine.tracking_cache_snapshot(&media.path);
        let started=start_job(run.engine,ID,move |progress|{
            let work=track_frames::<REFINE>(&media,tracks,start,end,dir,length,|i|cached.get(&i).cloned(),progress)?
                .ok_or_else(||ShimError::invalid("tracking was cancelled"))?;
            Ok(Box::new(move |engine| {
                if engine.ptr(h,"clip")?!=Some(c) || work.0.iter().any(|track|{
                    !engine.value(track.handle).is_ok_and(|v|v.ptr("markers")==track.marker_ptr)
                }){
                    return Err(ShimError::invalid("tracking input changed during marker tracking"));
                }
                apply_tracks::<REFINE>(engine,c,Some(h),scene,start,offset,work)
            }))
        })?;
        return Ok(if started{"RUNNING_MODAL"}else{CANCELLED});
    }
    let Some(work)=track_frames::<REFINE>(&media,tracks,start,end,dir,length,
        |i|run.engine.tracking_cached_frame(&media.path,i),
        &|_|!run.cancelled())?else{return Ok(CANCELLED);};
    apply_tracks::<REFINE>(run.engine,c,t.invoked().then_some(h),scene,start,offset,work)?;
    Ok(FINISHED)
}

fn track_frames<const REFINE:bool>(
    media:&FrameSource,tracks:Vec<Track>,start:i32,end:i32,dir:i32,length:i32,
    cached:impl Fn(i32)->Option<Arc<TrackingFrame>>,progress:&dyn Fn(f32)->bool,
)->Rna<Option<(Vec<Track>,i32)>>{
    let backwards=!REFINE&&dir<0;
    let (mut first,mut last)=(start.min(end),start.max(end));
    if media.movie(){
        for t in &tracks{
            if let Some(m)=Marker::at(&t.markers,start)
                && let Some(reference)=tracking_reference::<REFINE>(t,m,dir)
            {first=first.min(m.frame).min(reference.frame);last=last.max(m.frame).max(reference.frame);}
        }
    }
    let mut decoder=None;
    let mut decode_failed:Option<String>=None;
    let load=|frame|{
        let i=media.index(frame).ok_or_else(||ShimError::range("movie clip frame before start"))?;
        if media.movie()&&i>=length{return Err(ShimError::missing("tracking frame is outside the clip"));}
        if let Some(p)=cached(i){return Ok(Arc::new(TrackRaster::Cached(p)));}
        if !media.movie(){return media.read(i).map(|im|Arc::new(TrackRaster::Image(im)));}
        if let Some(err)=&decode_failed{return Err(ShimError::invalid(err.as_str()));}
        let decoder=match &mut decoder{
            Some(d)=>d,
            slot=>match TrackingDecoder::open(media,first,last,backwards,progress){
                Ok(d)=>slot.insert(d),
                Err(error)=>{decode_failed=Some(error.message.to_owned());return Err(error);}
            }
        };
        let result=decoder.frame(i as u32).map(|frame|Arc::new(TrackRaster::Movie(frame)));
        if let Err(error)=&result{decode_failed=Some(error.message.clone());}
        result
    };
    let base=if media.movie()&&backwards{0.2}else{0.};
    let tracked=compute_tracks::<REFINE>(tracks,start,end,dir,load,|p|progress(base+(1.-base)*p));
    if let Some(error)=decode_failed{return Err(ShimError::invalid(error));}
    Ok(tracked)
}

fn tracking_reference<const REFINE:bool>(t:&Track,m:Marker,dir:i32)->Option<Marker>{
    if !REFINE{return Some(t.keyframe.unwrap_or(m));}
    let mut i=Marker::exact(&t.markers,m.frame)?;
    loop {
        i=i.checked_add_signed(-dir as isize)?;
        let reference=*t.markers.get(i)?;
        if reference.flags&1==0{
            return if t.prev{Some(reference)}else{keyframe_reference(&t.markers,reference.frame,dir)};
        }
    }
}

fn compute_tracks<const REFINE:bool>(
    mut tracks:Vec<Track>,start:i32,end:i32,dir:i32,mut load:impl FnMut(i32)->Rna<Arc<TrackRaster>>,progress:impl Fn(f32)->bool,
)->Option<(Vec<Track>,i32)>{
    let mut images=HashMap::<i32,Arc<TrackRaster>>::new();
    let mut pyramids=HashMap::<(i32,i64),Option<TrackPyramid<'static>>>::new();
    let sigma=TrackerOptions::default().sigma;
    let mut f=start;
    let mut tasks=Vec::with_capacity(tracks.len());
    let mut requested=Vec::with_capacity(tracks.len());
    let mut references=std::collections::HashSet::new();
    loop {
        if !progress((f-start).unsigned_abs() as f32/(end-start).unsigned_abs().max(1) as f32){return None;}
        if !REFINE&&f==end{break;}
        let target=if REFINE{f}else{f+dir};
        tasks.clear();
        requested.clear();
        let mut track_step=false;
        for track in &mut tracks {
            let task=(||{
                if track.done{return None;}
                let mut m=Marker::at(&track.markers,f)?;
                if !REFINE&&m.flags&1!=0{track.done=true;return None;}
                if !REFINE&&m.frame!=f{m.frame=f;Marker::insert(&mut track.markers,m);track.dirty=true;}
                let reference=tracking_reference::<REFINE>(track,m,dir)?;
                let dst=if REFINE{m.frame}else{target};
                if REFINE&&reference.frame==dst{return None;}
                if !images.contains_key(&reference.frame){requested.push(reference.frame);}
                if REFINE&& !images.contains_key(&dst){requested.push(dst);}
                track_step=true;
                Some((m,reference,dst))
            })();
            tasks.push(task);
        }
        if !REFINE&&track_step&&!images.contains_key(&target){requested.push(target);}
        requested.sort_unstable();
        requested.dedup();
        for &index in &requested{if let Ok(img)=load(index){images.insert(index,img);}}
        for (track,task) in tracks.iter().zip(&tasks){
            if let Some((_,r,dst))=task{
                for index in [r.frame,*dst]{
                    if let Some(image)=images.get(&index){
                        pyramids.entry((index,track.flags&28)).or_insert_with(||{
                            let image=Arc::clone(image);
                            let weights=channel_weights(track.flags);
                            TrackPyramid::from_pixels(image.size(),sigma,move |x,y|image.intensity(x,y,weights))
                        });
                    }
                }
            }
        }
        let step=|(track,task):(&mut Track,&Option<(Marker,Marker,i32)>)|{
            let Some((m,reference,target))=*task else{return false;};
            if !REFINE && let Some(src)=images.get(&m.frame).or_else(||images.get(&reference.frame)){
                let size=DVec2::from_array(src.size().map(|n|n as f64));
                let p=DVec2::from_array(m.position.map(f64::from))*size-DVec2::splat(0.5);
                let (lo,hi)=m.corners.into_iter().map(|v|DVec2::from_array(v.map(f64::from))*size)
                    .fold((DVec2::ZERO,DVec2::ZERO),|(lo,hi),v|(lo.min(v),hi.max(v)));
                let margin=DVec2::splat(track.margin as f64);
                if p.cmplt((-lo).max(margin)).any() || (size-p).cmplt(hi.max(margin)).any(){
                    track.done=true;return false;
                }
            }
            let fit=images.get(&reference.frame).zip(images.get(&target)).and_then(|(src,dst)|{
                let a=pyramids[&(reference.frame,track.flags&28)].as_ref();
                let b=pyramids[&(target,track.flags&28)].as_ref();
                a.zip(b).and_then(|(a,b)|tracked::<REFINE>(track,reference,m,target,dir,src.size(),dst.size(),a,b))
            });
            if REFINE{
                if let Some(result)=fit{Marker::insert(&mut track.markers,Marker{flags:m.flags|2,..result});track.dirty=true;}
                return fit.is_some();
            }
            track.done=fit.is_none();
            track.dirty=true;
            let result=fit.unwrap_or(Marker{frame:target,flags:(m.flags&2)|1,..m});
            Marker::insert(&mut track.markers,result);
            let mut sentinel=|m:Marker,step:i32|{
                let frame=m.frame+step;
                if Marker::exact(&track.markers,frame).is_none(){
                    Marker::insert(&mut track.markers,Marker{frame,flags:1,..m});
                }
            };
            if f==start{sentinel(m,-dir);}
            sentinel(result,dir);
            true
        };
        let successes=if tracks.len()>=8{
            tracks.par_iter_mut().zip(&tasks).map(step).map(usize::from).sum::<usize>()
        }else{tracks.iter_mut().zip(&tasks).map(step).map(usize::from).sum::<usize>()};
        if REFINE||successes==0{break;}
        f=target;
        if f==end{break;}
        references.clear();
        references.extend(tracks.iter().filter(|t|!t.done).filter_map(|t|t.keyframe.map(|m|m.frame)));
        images.retain(|&k,_|k==f||references.contains(&k));pyramids.retain(|&(k,_),_|k==f||references.contains(&k));
    }
    progress(1.).then_some((tracks,f))
}
fn apply_tracks<const REFINE:bool>(e:&mut NativeEngine,c:Handle,space:Option<Handle>,scene:Handle,start:i32,offset:i32,(tracks,f):(Vec<Track>,i32))->Rna<()>{
    let object=active(e,c)?;
    let planes=if !REFINE&&e.value(object)?.list("plane_tracks").next().is_some(){
        let points=tracks.iter().map(|v|v.handle).collect::<Vec<_>>();
        markers::affected_planes(e,object,&points)?
    }else{Vec::new()};
    let paths=tracks.into_iter().filter(|v|v.dirty).map(|v|(v.handle,v.markers)).collect::<Vec<_>>();
    e.transaction(|e|{
        e.tracking_set_paths(c,&paths)?;
        if !REFINE{
            for h in planes{markers::retrack_affected(e,object,h,start)?;}
            let frame=i64::from(f+offset);
            e.tracking_editor_update(scene,&[("r.cfra",frame)],&[])?;
            if let Some(h)=space{e.tracking_editor_update(h,&[("user.framenr",frame)],&[])?;}
        }
        Ok(())
    })
}

fn pixel_linear(image:&ImagePixels,p:[f64;2])->[f32;4] {
    let w=image.width as usize;let h=image.height as usize;
    let x=p[0]*w as f64-0.5;let y=p[1]*h as f64-0.5;
    let ix=x.floor() as isize;let iy=y.floor() as isize;
    let u=(x-x.floor()) as f32;let v=(y-y.floor()) as f32;
    let at=|x:isize,y:isize|if x>=0&&y>=0&&(x as usize)<w&&(y as usize)<h {
        image.rgba.as_chunks::<4>().0[y as usize*w+x as usize]
    }else{[0.;4]};
    let (a,b,c,d)=(at(ix,iy),at(ix+1,iy),at(ix,iy+1),at(ix+1,iy+1));
    std::array::from_fn(|i|(a[i]*(1.-u)+b[i]*u)*(1.-v)+(c[i]*(1.-u)+d[i]*u)*v)
}
fn plane(e:&NativeEngine,t:&Targets)->Rna<Handle>{let c=clip(e,t)?;let o=active(e,c)?;e.ptr(o,"plane_tracks.active")?.ok_or_else(||ShimError::missing("active plane track"))}
pub(super) fn plane_image_poll<const UPDATE:bool>(e:&NativeEngine,t:&Targets,m:&str)->bool{
    tracking(e,t,m)&&plane(e,t).and_then(|p|e.value(p)).is_ok_and(|p|!UPDATE||p.ptr("image")!=0)
}
pub(super) fn plane_image<const UPDATE:bool>(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(run.engine,t)?;let h=plane(run.engine,t)?;let f=frame(run.engine,t,c)?;
    let p=run.engine.value(h)?;
    let Some(m)=markers::exact_or_previous(p,f).map(PlaneMarker::read)else{return Ok(CANCELLED);};
    let name=p.string("name").to_owned();
    let im=match load_frame(run,c,f){Ok(p)=>p,Err(_)=>return Ok(CANCELLED)};
    let quad=m.corners.map(|v|v.map(f64::from));let src=quad.map(|p|DVec2::new(p[0]*f64::from(im.width),p[1]*f64::from(im.height)));
    let [w,hgt]=[(src[0].distance(src[1])+src[2].distance(src[3]))*0.5,(src[1].distance(src[2])+src[3].distance(src[0]))*0.5].map(|v|v.round() as u32);
    if w==0||hgt==0{return Ok(CANCELLED);}
    let Some(matrix)=ba_track::homography(&[[0.,0.],[1.,0.],[1.,1.],[0.,1.]],&quad)else{return Ok(CANCELLED);};
    let mut pixels=Vec::with_capacity(w as usize*hgt as usize*4);
    for y in 0..hgt{for x in 0..w{let p=[(f64::from(x)+0.5)/f64::from(w),(f64::from(y)+0.5)/f64::from(hgt)];
        pixels.extend(ba_track::project_homography(matrix,p).map_or([0.;4],|p|pixel_linear(&im,p)));
    }}
    let img=if UPDATE {run.engine.ptr(h,"image")?.ok_or_else(||ShimError::missing("plane image"))?}
        else{let img=run.engine.create(Kind::Image,&name)?;run.engine.set_ptr(h,"image",Some(img))?;img};
    run.engine.set_image_pixels(img,&ImagePixels::new(w,hgt,pixels)?)?;Ok(FINISHED)
}

pub(super) fn prefetch(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    const ID:&str="clip.prefetch";
    let owner=t.scene(run.engine)?;
    if let Some(status)=job_event(run,t,ID,warnings){return Ok(status);}
    if !t.invoked(){return Ok("PASS_THROUGH");}
    if run.engine.session_job_running(ID)||run.cancelled(){return Ok(CANCELLED);}
    let Ok(c)=clip(run.engine,t)else{return Ok(CANCELLED);};
    let v=run.engine.value(c)?;let offset=v.int("start_frame") as i32-1;let len=v.int("len") as i32;
    let current=frame(run.engine,t,c)?.clamp(1,len.max(1));
    let s=run.engine.value(owner)?;
    let low=(s.int("r.sfra") as i32-offset).max(1);let high=(s.int("r.efra") as i32-offset).min(len);
    if low>high{return Ok(CANCELLED);}
    let (media,scale)=preview_source(run,c,space(run.engine,t)?,current)?;
    let [w,h]=view::clip_size(run.engine,c)?;
    let frame_bytes=((w*scale).max(1.) as u64)*((h*scale).max(1.) as u64)*if media.movie(){3}else{16};
    let cache=run.engine.with_user_preferences(|p|p.int(p.root(),"memcachelimit").ok_or_else(||ShimError::missing("UserDef.memcachelimit")))?;
    let limit=run.max_heap_bytes.min(cache.max(0) as u64 * 1024 * 1024);
    let free=limit.saturating_sub(run.engine.tracking_cache_bytes());
    let count=(free/frame_bytes).min(i32::MAX as u64) as i32;
    if count==0{return Ok(FINISHED);}
    let first=current.max(low).min(high.saturating_sub(count).saturating_add(1)).max(low);
    let last=first.saturating_add(count-1).min(high);
    let cached=(first..=last).filter_map(|f|media.index(f)).filter(|&i|run.engine.tracking_cached_frame(&media.path,i).is_some())
        .collect::<std::collections::HashSet<_>>();
    let work=move |progress:&dyn Fn(f32)->bool|->Rna<Option<(PathBuf,HashMap<i32,Arc<TrackingFrame>>)>>{
        let frames=prefetch_frames(&media,first,last,&cached,free,progress)?;
        Ok(frames.map(|frames|(media.path,frames)))
    };
    let started=start_job(run.engine,ID,move |progress|{
        let frames=work(progress)?;
        Ok(Box::new(move |engine|{
            if let Some((path,frames))=frames{engine.tracking_cache_insert(path,frames,limit);}
            Ok(())
        }))
    })?;
    Ok(if started{"RUNNING_MODAL"}else{CANCELLED})
}

fn prefetch_frames(
    media:&FrameSource,first:i32,last:i32,cached:&std::collections::HashSet<i32>,limit:u64,progress:&dyn Fn(f32)->bool,
)->Rna<Option<HashMap<i32,Arc<TrackingFrame>>>>{
    let mut out=HashMap::new();
    let mut bytes=0;
    let mut insert=|i,p:TrackingFrame| {
        let size=p.bytes();
        if size<=limit-bytes{bytes+=size;out.insert(i,Arc::new(p));}
    };
    let Some(stop)=media.index(last)else{return Ok(Some(out));};
    let start=media.index(first).unwrap_or(0);
    let ratio=|i:i32|(i-start).max(0) as f32/(stop-start).max(1) as f32;
    if media.movie(){
        let result=ba_edit::codec::visit_movie_frame_range(&media.path,0,start as u32..=stop as u32,|i,_,im|{
            let i=i as i32;
            if !progress(ratio(i)){anyhow::bail!("clip prefetch cancelled");}
            if i>=start&&!cached.contains(&i){
                insert(i,TrackingFrame::Movie(im));
            }
            Ok(())
        });
        if !progress(1.){return Ok(None);}
        result.map_err(|e|ShimError::value(e.to_string()))?;
    }else{
        for i in start..=stop{
            if !progress(ratio(i)){return Ok(None);}
            if !cached.contains(&i)&&let Ok(p)=media.read(i){insert(i,TrackingFrame::Image(Arc::new(p)));}
        }
    }
    Ok(progress(1.).then_some(out))
}
fn proxy_dirs(e:&NativeEngine,c:Handle)->Rna<(PathBuf,PathBuf,bool)>{
    let raw=e.apidata_movieclip_filepath(c)?;
    let source=crate::expand_path(raw,&e.file_path()).map_err(|e|ShimError::value(e.message))?;
    let source=Path::new(&source);let basename=source.file_name().ok_or_else(||ShimError::value("clip has no file name"))?;
    let v=e.value(c)?;
    let custom=v.int("flag")&2!=0;
    let dir=if custom{
        PathBuf::from(crate::expand_path(v.string("proxy.dir"),&e.file_path()).map_err(|e|ShimError::value(e.message))?)
    }else{source.parent().unwrap_or(Path::new("")).join("BL_proxy")};
    let jpeg=dir.join(basename);
    let movie=if custom{dir}else{jpeg.clone()};
    Ok((jpeg,movie,custom))
}

fn preview_source(run:&Run<'_>,c:Handle,s:Handle,frame:i32)->Rna<(FrameSource,f32)>{
    select_preview(run.engine,c,s,frame,FrameSource::original(run,c)?,
        |path|resolve_caller_media_path(run,&path.to_string_lossy(),"Movie Clip proxy"))
}

fn select_preview(
    e:&NativeEngine,c:Handle,s:Handle,frame:i32,original:FrameSource,resolve:impl Fn(&Path)->Rna<PathBuf>,
)->Rna<(FrameSource,f32)>{
    let user=e.value(s)?;
    let size=user.int("user.render_size");
    if !matches!(size,1..=4)||e.value(c)?.int("flag")&1==0{return Ok((original,1.));}
    let percent=25*size;
    let flags=user.int("user.render_flag");
    let undistorted=flags&1!=0;
    let (jpeg,movie,_)=proxy_dirs(e,c)?;
    if original.movie()&&!undistorted{
        let p=movie.join(format!("proxy_{percent}.avi"));
        if let Ok(path)=resolve(&p){
            return Ok((FrameSource{path,kind:FrameKind::Movie,..original},size as f32*0.25));
        }
        return Ok((original,1.));
    }
    let path=jpeg.join(format!("proxy_{percent}{}",if undistorted{"_undistorted"}else{""}));
    if flags&2!=0{
        let has_frame=original.index(frame).is_some_and(|i|{
            let p=path.join(format!("{:08}.jpg",i64::from(i)+1));
            resolve(&p).is_ok()
        });
        if !has_frame{return Ok((original,1.));}
    }
    Ok((FrameSource{path,kind:FrameKind::ProxyJpeg,..original},size as f32*0.25))
}

/// Fetch the frame shown in a Clip Editor, honoring its proxy settings and the session prefetch cache.
pub fn clip_preview_frame(e:&NativeEngine,space:Handle,scene_frame:i32)->Rna<Arc<ImagePixels>> {
    let c=e.ptr(space,"clip")?.ok_or_else(||ShimError::missing("no clip in the editor"))?;
    let frame=scene_frame-e.value(c)?.int("start_frame") as i32+1;
    let resolve=|path:&Path|{
        let path=DirectFiles.source(path).map_err(|err|ShimError::value(err.message))?;
        if path.is_file(){Ok(path)}else{Err(ShimError::missing(format!("Movie Clip: {}",path.display())))}
    };
    let path=crate::expand_path(e.apidata_movieclip_filepath(c)?,&e.file_path()).map_err(|err|ShimError::value(err.message))?;
    let original=FrameSource::new(e,c,DirectFiles.source(Path::new(&path)).map_err(|err|ShimError::value(err.message))?,None)?;
    let (source,_)=select_preview(e,c,space,frame,original,resolve)?;
    let i=source.index(frame).ok_or_else(||ShimError::range("movie clip frame before start"))?;
    let pixels=match e.tracking_cached_frame(&source.path,i){Some(p)=>cached_pixels(&p)?,None=>Arc::new(source.read(i)?)};
    if matches!(source.kind,FrameKind::ProxyJpeg)||e.value(space)?.int("user.render_flag")&1==0{return Ok(pixels);}
    let camera=scene::lens(e,c)?;
    if camera.focal<=0.||camera.image_size.contains(&0)||(camera.radial==[0.;4]&&camera.tangential==[0.;2]){
        return Ok(pixels);
    }
    let w=pixels.width as usize;
    let calibration=DVec2::new(camera.image_size[0] as f64,camera.image_size[1] as f64);
    let principal=DVec2::from_array(camera.principal);
    let focal=DVec2::new(camera.focal,camera.focal*camera.aspect);
    let dim=DVec2::new(f64::from(pixels.width),f64::from(pixels.height));
    let mut rgba=vec![0.;w*pixels.height as usize*4];
    rgba.as_chunks_mut::<4>().0.par_iter_mut().enumerate().for_each(|(i,out)|{
        let p=DVec2::new((i%w) as f64+0.5,(i/w) as f64+0.5);
        let ray=(p*calibration/dim-principal)/focal;
        *out=pixel_linear(&pixels,(camera.project(ray)/calibration).to_array());
    });
    ImagePixels::new(pixels.width,pixels.height,rgba).map(Arc::new)
}

fn proxy_destination(jail:Option<&Jail>,p:&Path)->Rna<PathBuf>{
    if let Some(jail)=jail{jail.output("Movie Clip proxy",&p.to_string_lossy()).map_err(|e|ShimError::value(e.message))}
    else{DirectFiles.destination(p).map_err(|e|ShimError::value(e.message))}
}
pub(super) fn delete_proxy(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    if t.invoked(){return Ok("INTERFACE");}
    let c=clip(run.engine,t)?;
    if run.policy.confined(){return Err(ShimError::unsupported("file access denied in confined script"));}
    let (jpeg,movie,custom)=proxy_dirs(run.engine,c)?;
    let mut paths=Vec::with_capacity(12);
    for size in [25,50,75,100]{
        paths.extend([jpeg.join(format!("proxy_{size}")),jpeg.join(format!("proxy_{size}_undistorted")),movie.join(format!("proxy_{size}.avi"))]);
    }
    let mut files=SessionFiles::new(Journal::Run(run.commands.files()),Some(&run.jail));
    files.remove_trees(&paths).map_err(|e|ShimError::value(e.message))?;
    files.remove_empty_dir(&jpeg);
    if !custom&&let Some(parent)=jpeg.parent(){files.remove_empty_dir(parent);}
    if !run.policy.rollback{
        cancel_job(run.engine,"clip.rebuild_proxy");
        cancel_job(run.engine,"clip.prefetch");
        run.engine.tracking_cache_clear();
    }
    Ok(FINISHED)
}
fn proxy_jpeg(im: &ImagePixels, [w,h]:[u32;2], quality:u8, lens:Option<&ba_track::Intrinsics>) -> Rna<Vec<u8>> {
    let mut rgb=Vec::with_capacity(w as usize*h as usize*3);
    for y in (0..h).rev(){for x in 0..w{
        let mut uv=DVec2::new((f64::from(x)+0.5)/f64::from(w),(f64::from(y)+0.5)/f64::from(h));
        if let Some(camera)=lens.filter(|c|c.focal>0.&&!c.image_size.contains(&0)){
            let extent=DVec2::new(camera.image_size[0] as f64,camera.image_size[1] as f64);
            let focal=DVec2::new(camera.focal,camera.focal*camera.aspect);
            uv=camera.project((uv*extent-DVec2::from_array(camera.principal))/focal)/extent;
        }
        rgb.extend(pixel_linear(im,uv.to_array())[..3].iter().map(|v|(v.clamp(0.,1.)*255.).round() as u8));
    }}
    let mut jpg=Vec::new();
    ::image::codecs::jpeg::JpegEncoder::new_with_quality(&mut jpg,quality)
        .encode(&rgb,w,h,::image::ExtendedColorType::Rgb8).map_err(|e|ShimError::value(e.to_string()))?;
    Ok(jpg)
}

fn stage_jpeg_proxies(
    im:&ImagePixels,dir:&Path,index:i64,requested:i64,quality:u8,camera:&ba_track::Intrinsics,jail:Option<&Jail>,out:&mut Vec<Output>,
)->Rna<()> {
    for i in 0..8{
        if requested&(1<<i)==0{continue;}
        let size=25*(1+i%4);
        let extent=[im.width*size/100,im.height*size/100];
        if extent.contains(&0){continue;}
        let folder=dir.join(format!("proxy_{size}{}",if i>=4{"_undistorted"}else{""}));
        let file=folder.join(format!("{index:08}.jpg"));
        let path=proxy_destination(jail,&file)?;
        let stage=stage_beside(&path).map_err(|e|ShimError::value(e.message))?;
        std::fs::write(&stage,proxy_jpeg(im,extent,quality,(i>=4).then_some(camera))?)
            .map_err(|e|ShimError::value(e.to_string()))?;
        out.push(Output{path,data:Payload::Staged(stage)});
    }
    Ok(())
}

pub(super) fn rebuild_proxy(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    const ID:&str="clip.rebuild_proxy";
    let owner=t.scene(run.engine)?;
    if let Some(status)=job_event(run,t,ID,warnings){return Ok(status);}
    if run.engine.session_job_running(ID)||run.cancelled(){return Ok(CANCELLED);}
    let c=clip(run.engine,t)?;
    let v=run.engine.value(c)?;
    if v.int("flag")&1==0{return Ok(CANCELLED);}
    let requested=v.int("proxy.build_size_flag");
    if requested&255==0{return Ok(FINISHED);}
    let quality=v.int("proxy.quality").clamp(0,100) as u8;
    let start=v.int("start_frame") as i32;
    let length=v.int("len").max(1) as u32;
    let scene=run.engine.value(owner)?;
    let first=scene.int("r.sfra") as i32-start+1;
    let last=scene.int("r.efra") as i32-start+1;
    let (jpeg,movie,_)=proxy_dirs(run.engine,c)?;
    let camera=scene::lens(run.engine,c)?;
    let media=FrameSource::original(run,c)?;
    let base=media.path.clone();
    let jail=media.jail.clone();
    let build=move |progress:&dyn Fn(f32)->bool|{
        build_proxies(&media,&jpeg,&movie,requested,quality,&camera,first,last,length,progress)
    };
    if t.invoked(){
        let started=start_job(run.engine,ID,move |progress|{
            let out=build(progress)?;
            Ok(Box::new(move |engine|{
                if let Some(out)=out{
                    // Recheck output authority; the directory may have changed since launch.
                    for output in &out{
                        if proxy_destination(jail.as_deref(),&output.path)?!=output.path{
                            return Err(ShimError::invalid("proxy destination changed while encoding"));
                        }
                    }
                    DirectFiles.publish(out).map_err(|e|ShimError::value(e.message))?;
                    engine.tracking_cache_clear();
                }
                Ok(())
            }))
        })?;
        return Ok(status(started));
    }
    let Some(out)=build(&|_|!run.cancelled())?else{return Ok(CANCELLED);};
    let mut files=SessionFiles::new(Journal::Run(run.commands.files()),Some(&run.jail));
    files.publish(out).map_err(|e|ShimError::value(e.message))?;
    run.engine.tracking_cache_clear();
    run.commands.media_reloaded(run.engine,Some(&base));
    Ok(FINISHED)
}

fn build_proxies(
    media:&FrameSource,jpeg:&Path,movie:&Path,requested:i64,quality:u8,camera:&ba_track::Intrinsics,
    first:i32,last:i32,length:u32,progress:&dyn Fn(f32)->bool,
)->Rna<Option<Vec<Output>>>{
    let mut out=Vec::new();
    let jail=media.jail.as_deref();
    if media.movie(){
        let mut movie_outputs=Vec::new();
        for j in 0..4{
            if requested&(1<<j)==0{continue;}
            let size=25*(j+1);
            let path=proxy_destination(jail,&movie.join(format!("proxy_{size}.avi")))?;
            let stage=stage_beside(&path).map_err(|e|ShimError::value(e.message))?;
            movie_outputs.push((size,path,stage));
        }
        let destinations=movie_outputs.iter().map(|(size,_,path)|(*size,path.as_ref())).collect::<Vec<_>>();
        let result=ba_edit::codec::write_movie_proxies(&media.path,&destinations,quality,requested&240!=0,|i,im|{
            if !progress(i as f32/length as f32){anyhow::bail!("proxy build cancelled");}
            if let Some(im)=im {
                let im=movie_pixels(im).map_err(|e|anyhow::anyhow!("{}",e.message))?;
                stage_jpeg_proxies(&im,jpeg,i64::from(i)+1,requested&240,quality,camera,jail,&mut out)
                    .map_err(|e|anyhow::anyhow!("{}",e.message))?;
            }
            Ok(())
        });
        if !progress(1.){return Ok(None);}
        result.map_err(|e|ShimError::value(e.to_string()))?;
        out.extend(movie_outputs.into_iter().map(|(_,path,stage)|Output{path,data:Payload::Staged(stage)}));
    }else{
        for f in first..=last{
            if !progress((f-first) as f32/(last-first).max(1) as f32){return Ok(None);}
            let Some(index)=media.index(f)else{continue;};
            let Ok(im)=media.read(index)else{continue;};
            stage_jpeg_proxies(&im,jpeg,i64::from(index)+1,requested,quality,camera,jail,&mut out)?;
        }
    }
    Ok(progress(1.).then_some(out))
}
