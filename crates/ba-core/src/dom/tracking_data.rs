use super::{Edit,Handle,Key,NativeEngine,Result,ShimError};
use ba_blend::Value;
use std::collections::HashSet;

pub(super) const TRACK_SETTINGS:[&str;5]=["motion_model","pattern_match","algorithm_flag","frames_limit","margin"];
pub(super) const SELECTED:i64=1;
pub(super) const HIDDEN:i64=32;
pub(super) const LOCKED:i64=64;
pub(super) const BUNDLE:i64=2;

#[derive(Clone,Copy,Debug,Default,PartialEq)]
pub struct TrackingMarker {
    pub frame:i32,
    pub position:[f32;2],
    pub corners:[[f32;2];4],
    pub search_min:[f32;2],
    pub search_max:[f32;2],
    pub flags:i64,
}
impl TrackingMarker {
    pub fn read(v:Value<'_>)->Self {
        let c=v.floats::<8>("pattern_corners");
        Self{frame:v.int("framenr") as i32,position:v.floats("pos"),corners:std::array::from_fn(|i|[c[2*i],c[2*i+1]]),
            search_min:v.floats("search_min"),search_max:v.floats("search_max"),flags:v.int("flag")}
    }
    pub fn exact(markers:&[Self],frame:i32)->Option<usize> {
        markers.binary_search_by_key(&frame,|m|m.frame).ok()
    }
    pub fn at(markers:&[Self],frame:i32)->Option<Self> {
        markers.get(markers.partition_point(|m|m.frame<=frame).saturating_sub(1)).copied()
    }
    pub fn insert(markers:&mut Vec<Self>,marker:Self)->usize {
        let index=markers.partition_point(|m|m.frame<marker.frame);
        if markers.get(index).is_some_and(|m|m.frame==marker.frame) {markers[index]=marker;}else{markers.insert(index,marker);}
        index
    }
}

pub(super) fn active(v:Value<'_>)->Option<Value<'_>> {
    v.list("tracking.objects").nth(v.int("tracking.objectnr").max(0) as usize)
}
pub(super) fn camera(v:Value<'_>)->Option<Value<'_>> {
    v.list("tracking.objects").find(|o|o.int("flag")&1!=0)
}
pub(super) fn selected(v:Value<'_>,pattern:bool,search:bool)->bool {
    v.int("flag")&HIDDEN==0 && (v.int("flag")&SELECTED!=0 || pattern&&v.int("pat_flag")&SELECTED!=0 || search&&v.int("search_flag")&SELECTED!=0)
}
pub(super) fn unique<'a>(name:&str,default:&str,names:impl Iterator<Item=&'a str>)->String {
    let seen:HashSet<_>=names.collect();
    let name=if name.is_empty(){default}else{name};
    let truncate=|len:usize|&name[..name.floor_char_boundary(len.min(name.len()))];
    let base=truncate(63);
    if !seen.contains(base){return base.into();}
    let stem=base.rsplit_once('.').filter(|(_,n)|n.bytes().all(|c|c.is_ascii_digit())).map_or(base,|(s,_)|s);
    (1..).map(|i|{let suffix=format!(".{i:03}");let end=stem.floor_char_boundary(stem.len().min(63-suffix.len()));format!("{}{suffix}",&stem[..end])})
        .find(|s|!seen.contains(s.as_str())).unwrap()
}

pub(super) fn initialize(e:&mut Edit<'_>,clip:Key)->Result<()> {
    for (f,v) in [("camera.sensor_width",35.),("camera.pixel_aspect",1.),("settings.default_minimum_correlation",0.75),
        ("settings.default_weight",1.),("settings.dist",1.),("settings.object_distance",1.),("stabilization.scale",1.),
        ("stabilization.locinf",1.),("stabilization.scaleinf",1.),("stabilization.rotinf",1.),("stabilization.maxscale",2.)] {
        e.floats(clip,&format!("tracking.{f}"),&[v])?;
    }
    for (f,v) in [("camera.units",1),("settings.default_algorithm_flag",1),("settings.default_pattern_size",21),
        ("settings.default_search_size",71),("stabilization.anchor_frame",1),("stabilization.filter",1),
        ("stabilization.flag",32),("dopesheet.sort_method",3),("dopesheet.flag",1)] {
        e.int(clip,&format!("tracking.{f}"),v)?;
    }
    new_object(e,clip,"Camera",0)?;
    Ok(())
}
fn new_object(e:&mut Edit<'_>,clip:Key,name:&str,count:usize)->Result<Key> {
    let object=e.add(clip.owner,"MovieTrackingObject",1)?;
    e.string(object,"name",name)?;
    e.int(object,"flag",i64::from(count==0))?;
    e.floats(object,"scale",&[1.])?;
    e.int(object,"keyframe1",1)?;
    e.int(object,"keyframe2",30)?;
    e.push(clip,"tracking.objects",object)?;
    e.int(clip,"tracking.tot_object",(count+1) as i64)?;
    e.int(clip,"tracking.objectnr",count as i64)?;
    e.int(clip,"tracking.dopesheet.ok",0)?;
    Ok(object)
}

fn write_field(e:&mut Edit<'_>,key:Key,ty:&str,row:usize,field:&str,data:&[u8])->Result<()> {
    let dna=e.file.dna();
    let sdna=dna.find(ty).ok_or_else(||ShimError::missing(ty))?;
    let stride=dna.structure(sdna).ok_or_else(||ShimError::missing(ty))?.size;
    let field=dna.field(sdna,field).ok_or_else(||ShimError::missing(field))?;
    if field.size!=data.len(){return Err(ShimError::value("tracking record field size"));}
    let offset=row*stride+field.offset;
    e.bytes_mut(key)?.get_mut(offset..offset+data.len()).ok_or_else(||ShimError::range("tracking record row"))?.copy_from_slice(data);
    Ok(())
}

pub(super) fn write_floats<const N:usize>(e:&mut Edit<'_>,key:Key,ty:&str,row:usize,field:&str,vals:[f32;N])->Result<()> {
    if !vals.iter().all(|v|v.is_finite()){return Err(ShimError::value("non-finite tracking coordinates"));}
    write_field(e,key,ty,row,field,vals.map(f32::to_le_bytes).as_flattened())
}
pub(super) fn write_int(e:&mut Edit<'_>,key:Key,ty:&str,row:usize,field:&str,val:i32)->Result<()> {
    write_field(e,key,ty,row,field,&val.to_le_bytes())
}
fn write_marker(e:&mut Edit<'_>,key:Key,row:usize,m:TrackingMarker)->Result<()> {
    let ty="MovieTrackingMarker";
    write_floats(e,key,ty,row,"pos",m.position)?;
    write_floats(e,key,ty,row,"pattern_corners",std::array::from_fn::<_,8,_>(|i|m.corners[i/2][i%2]))?;
    write_floats(e,key,ty,row,"search_min",m.search_min)?;
    write_floats(e,key,ty,row,"search_max",m.search_max)?;
    write_int(e,key,ty,row,"framenr",m.frame)?;
    write_int(e,key,ty,row,"flag",m.flags as i32)
}

pub(super) fn replace_markers(e:&mut Edit<'_>,track:Key,old:u64,old_count:usize,markers:&[TrackingMarker])->Result<()> {
    if old_count==markers.len() && old!=0 {
        let key=Key::data(track.owner,old);
        for (i,&m) in markers.iter().enumerate(){
            if e.file.get(track.owner).and_then(|v|v.owned_at(old,i)).is_none_or(|v|TrackingMarker::read(v)!=m){write_marker(e,key,i,m)?;}
        }
        return Ok(());
    }
    let addr=if markers.is_empty(){0}else{
        let key=e.add(track.owner,"MovieTrackingMarker",markers.len())?;
        for (i,&m) in markers.iter().enumerate(){write_marker(e,key,i,m)?;}
        key.old
    };
    e.ptr(track,"markers",addr)?;
    e.int(track,"markersnr",markers.len() as i64)?;
    if old!=0{e.delete(Key::data(track.owner,old))?;}
    Ok(())
}

pub(super) fn unlink_track(e:&mut Edit<'_>,clip:Key,object:Key,track:Value<'_>)->Result<()> {
    let key=Key::data(clip.owner,track.old());
    if e.value(object)?.ptr("active_track")==track.old(){e.ptr(object,"active_track",0)?;}
    let markers=track.ptr("markers");if markers!=0{e.delete(Key::data(clip.owner,markers))?;}
    e.unlink(object,"tracks",key)?;e.delete(key)
}

impl NativeEngine {
    pub fn tracking_active(&self,clip:Handle)->Result<Option<Handle>> {
        Ok(active(self.value(clip)?).map(|v|self.handle(Key::data(clip.owner(),v.old()))).transpose()?)
    }
    pub fn tracking_camera(&self,clip:Handle)->Result<Option<Handle>> {
        Ok(camera(self.value(clip)?).map(|v|self.handle(Key::data(clip.owner(),v.old()))).transpose()?)
    }
    pub fn tracking_object_new(&mut self,clip:Handle,name:&str)->Result<Handle> {
        self.writable(clip)?;
        let v=self.value(clip)?;
        let count=v.list("tracking.objects").count();
        let name=unique(name,"Object",v.list("tracking.objects").map(|o|o.string("name")));
        let key=self.edit(|e|new_object(e,clip.key,&name,count))?;
        self.handle(key)
    }
    pub fn tracking_object_remove(&mut self,clip:Handle,object:Handle)->Result<bool> {
        self.writable(clip)?;
        let v=self.value(clip)?;let o=self.value(object)?;
        let Some(index)=v.list("tracking.objects").position(|x|x.old()==o.old()&&clip.owner()==object.owner()) else{return Ok(false);};
        if o.int("flag")&1!=0{return Ok(false);}
        let count=v.list("tracking.objects").count();let active=v.int("tracking.objectnr");
        self.edit(|e|{
            let o=e.value(object.key)?;
            for track in o.list("tracks"){unlink_track(e,clip.key,object.key,track)?;}
            for plane in o.list("plane_tracks"){
                for f in ["point_tracks","markers"]{let ptr=plane.ptr(f);if ptr!=0{e.delete(Key::data(clip.owner(),ptr))?;}}
                e.delete(Key::data(clip.owner(),plane.old()))?;
            }
            let cameras=o.ptr("reconstruction.cameras");if cameras!=0{e.delete(Key::data(clip.owner(),cameras))?;}
            e.unlink(clip.key,"tracking.objects",object.key)?;e.delete(object.key)?;
            e.int(clip.key,"tracking.tot_object",(count-1) as i64)?;
            e.int(clip.key,"tracking.objectnr",if index as i64<=active{(active-1).max(0)}else{active})?;
            e.int(clip.key,"tracking.dopesheet.ok",0)
        })?;
        Ok(true)
    }
    pub fn tracking_track_new(&mut self,clip:Handle,object:Handle,name:&str,frame:i32,position:[f32;2],select:bool)->Result<Handle> {
        self.writable(clip)?;
        let c=self.value(clip)?;let o=self.value(object)?;
        if clip.owner()!=object.owner() || o.ty()!="MovieTrackingObject" {return Err(ShimError::value("expected tracking object for this clip"));}
        let size=clip_size(c);
        if size.contains(&0){return Err(ShimError::value("clip size is unknown"));}
        let name=unique(name,"Track",o.list("tracks").map(|v|v.string("name")));
        let key=self.edit(|e|{
            let settings=e.value(clip.key)?.field("tracking.settings").ok_or_else(||ShimError::missing("tracking settings"))?;
            let track=e.add(clip.owner(),"MovieTrackingTrack",1)?;
            e.string(track,"name",&name)?;
            for f in TRACK_SETTINGS {e.int(track,f,settings.int(&format!("default_{f}")))?;}
            e.floats(track,"minimum_correlation",&[settings.float("default_minimum_correlation")])?;
            let w=settings.float("default_weight");e.floats(track,"weight",&[w])?;e.floats(track,"weight_stab",&[w])?;
            e.int(track,"flag",settings.int("default_flag")|i64::from(select))?;
            if select{e.int(track,"pat_flag",1)?;e.int(track,"search_flag",1)?;e.ptr(object.key,"active_track",track.old)?;e.ptr(object.key,"active_plane_track",0)?;}
            let [px,py]=size.map(|s|settings.int("default_pattern_size") as f32*0.5/s as f32);
            let [sx,sy]=size.map(|s|settings.int("default_search_size") as f32*0.5/s as f32);
            let marker=TrackingMarker{frame,position,corners:[[-px,-py],[px,-py],[px,py],[-px,py]],search_min:[-sx,-sy],search_max:[sx,sy],flags:0};
            replace_markers(e,track,0,0,&[marker])?;
            e.push(object.key,"tracks",track)?;
            e.int(clip.key,"tracking.dopesheet.ok",0)?;
            Ok(track)
        })?;
        self.handle(key)
    }
    pub fn tracking_marker_at(&self,track:Handle,frame:i32,exact:bool)->Result<Option<Handle>> {
        let v=self.value(track)?;
        let candidate=v.array("markers").enumerate().take_while(|(i,m)|m.int("framenr")<=i64::from(frame)||!exact&&*i==0).last();
        let Some((row,m))=candidate.filter(|(_,m)|!exact||m.int("framenr")==i64::from(frame)) else{return Ok(None);};
        Ok(Some(Handle{row:Some(row),..self.handle(Key::data(track.owner(),m.old()))?}))
    }
    pub fn tracking_marker_insert(&mut self,track:Handle,frame:i32,position:[f32;2])->Result<Handle> {
        let v=self.value(track)?;
        let mut markers=v.array("markers").map(TrackingMarker::read).collect::<Vec<_>>();
        let corners=markers.first().ok_or_else(||ShimError::value("track has no marker pattern"))?.corners;
        TrackingMarker::insert(&mut markers,TrackingMarker{frame,position,corners,..TrackingMarker::default()});
        self.tracking_markers_set(track,&markers)?;
        self.tracking_marker_at(track,frame,true)?.ok_or_else(||ShimError::missing("new tracking marker"))
    }
    pub fn tracking_marker_remove(&mut self,track:Handle,frame:i32)->Result<()> {
        let v=self.value(track)?;
        let mut markers=v.array("markers").map(TrackingMarker::read).collect::<Vec<_>>();
        if markers.len()<=1{return Ok(());}
        if let Some(i)=TrackingMarker::exact(&markers,frame){markers.remove(i);self.tracking_markers_set(track,&markers)?;}
        Ok(())
    }
    pub fn tracking_markers_set(&mut self,track:Handle,marks:&[TrackingMarker])->Result<()> {
        self.writable(track)?;
        let v=self.value(track)?;
        let ptr=v.ptr("markers");let count=v.int("markersnr") as usize;
        self.edit(|e|{
            replace_markers(e,track.key,ptr,count,marks)?;
            e.int(Key::id(track.owner()),"tracking.dopesheet.ok",0)
        })
    }
}

pub(super) fn clip_size(v:Value<'_>)->[usize;2] {
    std::array::from_fn(|i|v.field("lastsize").and_then(|s|s.at(i)).map_or(0,|s|s.int("").max(0) as usize))
}
