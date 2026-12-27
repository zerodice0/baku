use super::{Edit,Handle,Key,NativeEngine,Result,ShimError};
use super::tracking_data::{self as d, TrackingMarker as Marker, BUNDLE, HIDDEN, LOCKED, TRACK_SETTINGS};
use ba_blend::Value;
use std::collections::BTreeMap;

#[derive(Clone,Copy,Debug,PartialEq)]
pub struct PlaneMarker {pub frame:i32,pub corners:[[f32;2];4],pub flags:i32}
impl PlaneMarker {
    pub fn read(p:Value<'_>)->Self {let c=p.floats::<8>("corners");Self{frame:p.int("framenr") as i32,corners:std::array::from_fn(|i|[c[2*i],c[2*i+1]]),flags:p.int("flag") as i32}}
}
#[derive(Clone,Copy)]
pub enum TrackEdit {
    Hide(bool), Show, Lock(i64), Delete, DeleteMarker, Disable(i64), Clear(i64,bool),
    Color, Stab(i64,i64), Defaults(bool), Clean(usize,f32,i64),
}

#[derive(Clone)]
pub(super) struct TrackCopy {name:String,offset:[f32;2],markers:Vec<Marker>,ints:[i64;5],flags:[i64;3],
    weight:f32,weight_stab:f32,color:[f32;3],correlation:f32,bundle:[f32;3],error:f32}
impl TrackCopy {
    fn read(v:Value<'_>)->Self {Self{name:v.string("name").to_owned(),offset:v.floats("offset"),markers:v.array("markers").map(Marker::read).collect(),
        ints:TRACK_SETTINGS.map(|f|v.int(f)),flags:["flag","pat_flag","search_flag"].map(|f|v.int(f)),
        weight:v.float("weight"),weight_stab:v.float("weight_stab"),color:v.floats("color"),correlation:v.float("minimum_correlation"),bundle:v.floats("bundle_pos"),error:v.float("error")}}
}
fn select(e:&mut Edit<'_>,key:Key,v:Value<'_>,enabled:bool)->Result<()> {
    for f in ["flag","pat_flag","search_flag"] {set_bits(e,key,f,v.int(f),1,enabled)?;}
    Ok(())
}
fn set_bits(e:&mut Edit<'_>,k:Key,f:&str,old:i64,mask:i64,on:bool)->Result<()> {
    let n=old&!mask | if on{mask}else{0};
    if n!=old{e.int(k,f,n)?;}
    Ok(())
}
fn update_markers(e:&mut Edit<'_>,k:Key,v:Value<'_>,markers:&[Marker])->Result<()> {
    d::replace_markers(e,k,v.ptr("markers"),v.int("markersnr") as usize,markers)
}
fn delete_plane(e:&mut Edit<'_>,object:Key,v:Value<'_>)->Result<()> {
    let k=Key::data(object.owner,v.old());
    if e.value(object)?.ptr("active_plane_track")==k.old{e.ptr(object,"active_plane_track",0)?;}
    for field in ["markers","point_tracks"]{let old=v.ptr(field);if old!=0{e.delete(Key::data(object.owner,old))?;}}
    e.unlink(object,"plane_tracks",k)?;e.delete(k)
}
fn remove_track(e:&mut Edit<'_>,clip:Key,object:Key,v:Value<'_>,deleted:&mut Vec<u64>)->Result<()> {
    if deleted.contains(&v.old()){return Ok(());}
    d::unlink_track(e,clip,object,v)?;deleted.push(v.old());Ok(())
}
fn point_refs(e:&mut Edit<'_>,object:Key,deleted:&[u64],replacement:Option<u64>,deleted_planes:&[u64])->Result<()> {
    if deleted.is_empty(){return Ok(());}
    let v=e.value(object)?;
    for plane in v.list("plane_tracks").filter(|p| !deleted_planes.contains(&p.old())) {
        if !plane.pointers("point_tracks").any(|p|deleted.contains(&p)){continue;}
        let mut points=Vec::with_capacity(plane.int("point_tracksnr").max(0) as usize);
        for p in plane.pointers("point_tracks") {
            let p = if deleted.contains(&p) { replacement } else { Some(p) };
            if let Some(p) = p { points.push(p); }
        }
        if points.len()<4{delete_plane(e,object,plane)?;continue;}
        let old=plane.ptr("point_tracks");
        let bytes=points.iter().flat_map(|p|p.to_le_bytes()).collect::<Vec<_>>();
        let raw=e.raw(object.owner,&bytes)?;
        let key=Key::data(object.owner,plane.old());
        e.ptr(key,"point_tracks",raw.old)?;e.int(key,"point_tracksnr",points.len() as i64)?;
        if old!=0{e.delete(Key::data(object.owner,old))?;}
    }
    Ok(())
}
fn disabled(m:Marker,delta:i32)->Marker {Marker{frame:m.frame.saturating_add(delta),flags:(m.flags|1)&!2,..m}}
fn clear(m:&mut Vec<Marker>,frame:i32,kind:i64){
    let Some(mark)=Marker::at(m,frame)else{return;};
    match kind {
        0=>{let i=m.partition_point(|p|p.frame<=frame);m.drain(..i.saturating_sub(1));let a=disabled(m[0],-1);Marker::insert(m,a);}
        1=>{m.truncate(m.partition_point(|p|p.frame<=frame).max(1));let a=disabled(*m.last().unwrap(),1);Marker::insert(m,a);}
        _=>{m.clear();m.extend([disabled(mark,-1),mark,disabled(mark,1)]);}
    }
}
fn marker_path(marks:&[Marker],minimum:usize)->(bool,Vec<Marker>) {
    if minimum==0{return (true,marks.to_vec());}
    let mut all=true;let mut cleaned=Vec::new();let mut i=0;
    while i<marks.len(){
        if marks[i].flags&1!=0{i+=1;continue;}
        let start=i;i+=1;
        while i<marks.len()&&marks[i].flags&1==0&&marks[i].frame==marks[i-1].frame.saturating_add(1){i+=1;}
        if i-start>=minimum{
            if start>0&&marks[start-1].flags&1!=0&&marks[start-1].frame+1==marks[start].frame{Marker::insert(&mut cleaned,marks[start-1]);}
            else if start>0{Marker::insert(&mut cleaned,disabled(marks[start],-1));}
            cleaned.extend_from_slice(&marks[start..i]);
            if i<marks.len()&&marks[i].flags&1!=0{cleaned.push(marks[i]);i+=1;}
        }else{all=false;}
    }
    (all,cleaned)
}
fn write_planes(e:&mut Edit<'_>,key:Key,old:u64,marks:&[PlaneMarker])->Result<()> {
    let ty="MovieTrackingPlaneMarker";
    let data=if marks.is_empty(){0}else{
        let data=e.add(key.owner,ty,marks.len())?;
        for (i,m) in marks.iter().enumerate(){
            d::write_floats(e,data,ty,i,"corners",std::array::from_fn::<_,8,_>(|i|m.corners[i/2][i%2]))?;
            d::write_int(e,data,ty,i,"framenr",m.frame)?;d::write_int(e,data,ty,i,"flag",m.flags)?;
        }
        data.old
    };
    e.ptr(key,"markers",data)?;e.int(key,"markersnr",marks.len() as i64)?;
    if old!=0{e.delete(Key::data(key.owner,old))?;}Ok(())
}

impl NativeEngine {
    pub fn tracking_selection(&mut self,clip:Handle,hits:&[(u64,u8)],operation:&str,active:Option<(u64,bool)>)->Result<bool> {
        let Some(object)=self.tracking_active(clip)?else{return Ok(false);};
        self.tracking_select_in(clip,object,hits,operation,active,false)
    }
    pub fn tracking_camera_filter(&mut self,clip:Handle,seen:&[(u64,u8)],outliers:&[(u64,u8)])->Result<()>{
        let Some(object)=self.tracking_camera(clip)?else{return Ok(());};
        self.transaction(|e|{
            e.tracking_select_in(clip,object,seen,"SUB",None,true)?;
            e.tracking_select_in(clip,object,outliers,"ADD",None,true)?;
            Ok(())
        })
    }
    fn tracking_select_in(&mut self,clip:Handle,object:Handle,hits:&[(u64,u8)],operation:&str,active:Option<(u64,bool)>,hidden:bool)->Result<bool> {
        self.writable(clip)?;
        let changed=self.edit(|e|{
            let o=e.value(object.key)?;let mut changed=false;
            let mut hits=hits.to_vec();hits.sort_unstable_by_key(|v|v.0);
            let hit=|x|hits.binary_search_by_key(&x,|v|v.0).ok().map_or(0,|i|hits[i].1);
            let next=|old:bool,hit:bool|match operation{"SET"=>hit,"ADD"=>old||hit,"SUB"=>old&&!hit,"XOR"=>old!=hit,"AND"=>old&&hit,_=>old};
            for t in o.list("tracks").filter(|t|hidden||t.int("flag")&HIDDEN==0){
                let key=Key::data(clip.owner(),t.old());let mask=hit(t.old());
                for (i,f) in ["flag","pat_flag","search_flag"].into_iter().enumerate(){
                    let bits=t.int(f);let new=next(bits&1!=0,mask&(1<<i)!=0);
                    if new!=(bits&1!=0){changed=true;set_bits(e,key,f,bits,1,new)?;}
                }
            }
            for t in o.list("plane_tracks").filter(|t|t.int("flag")&2==0){
                let bits=t.int("flag");let new=next(bits&1!=0,hit(t.old())!=0);
                if new!=(bits&1!=0){changed=true;set_bits(e,Key::data(clip.owner(),t.old()),"flag",bits,1,new)?;}
            }
            if let Some((t,plane))=active{
                e.ptr(object.key,"active_track",if plane{0}else{t})?;
                e.ptr(object.key,"active_plane_track",if plane{t}else{0})?;
                changed=true;
            }
            if changed{e.int(clip.key,"tracking.dopesheet.ok",0)?;}
            Ok(changed)
        })?;
        Ok(changed)
    }
    pub fn tracking_edit(&mut self,clip:Handle,frame:i32,select_pattern:bool,select_search:bool,action:TrackEdit)->Result<bool> {
        self.writable(clip)?;
        let Some(object)=self.tracking_active(clip)?else{return Ok(false);};
        self.edit(|e|{
            let c=e.value(clip.key)?;let o=e.value(object.key)?;
            let active=o.ptr("active_track");let active_v=o.follow("active_track");
            if matches!(action,TrackEdit::Color|TrackEdit::Defaults(_))&&active_v.is_none(){return Ok(false);}
            let mut changed=false;let mut deleted=Vec::new();
            let mut stab_idx=0;let mut stab_total=0;
            for v in o.list("tracks"){
                let key=Key::data(clip.owner(),v.old());let flags=v.int("flag");
                let selected=d::selected(v,select_pattern,select_search);
                match action {
                    TrackEdit::Hide(unselected) if selected!=unselected=>{
                        set_bits(e,key,"flag",flags,HIDDEN,true)?;if v.old()==active{e.ptr(object.key,"active_track",0)?;}
                    }
                    TrackEdit::Show=>set_bits(e,key,"flag",flags,HIDDEN,false)?,
                    TrackEdit::Lock(mode) if selected=>set_bits(e,key,"flag",flags,LOCKED,mode==0||mode==2&&flags&LOCKED==0)?,
                    TrackEdit::Delete if selected=>remove_track(e,clip.key,object.key,v,&mut deleted)?,
                    TrackEdit::DeleteMarker if selected=>{
                        let mut marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();
                        if let Some(i)=Marker::exact(&marks,frame){
                            changed=true;
                            if marks.len()==1{remove_track(e,clip.key,object.key,v,&mut deleted)?;}
                            else{marks.remove(i);update_markers(e,key,v,&marks)?;}
                        }
                    }
                    TrackEdit::Disable(mode) if selected&&flags&LOCKED==0=>{
                        let mut marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();
                        if let Some(mut m)=Marker::at(&marks,frame){m.frame=frame;m.flags=match mode{0=>m.flags|1,1=>m.flags&!1,_=>m.flags^1};Marker::insert(&mut marks,m);update_markers(e,key,v,&marks)?;}
                    }
                    TrackEdit::Clear(mode,only_active) if if only_active{v.old()==active}else{selected}=>{
                        let mut marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();clear(&mut marks,frame,mode);update_markers(e,key,v,&marks)?;
                    }
                    TrackEdit::Color if selected&&v.old()!=active=>{
                        let a=active_v.unwrap();let custom=a.int("flag")&128!=0;
                        set_bits(e,key,"flag",flags,128,custom)?;
                        if custom{e.floats(key,"color",&a.floats::<3>("color"))?;}
                    }
                    TrackEdit::Defaults(false) if selected&&v.old()!=active=>{
                        let a=active_v.unwrap();for f in TRACK_SETTINGS {e.int(key,f,a.int(f))?;}
                        e.floats(key,"minimum_correlation",&[a.float("minimum_correlation")])?;
                        e.int(key,"flag",(flags&!28)|(a.int("flag")&28))?;
                    }
                    TrackEdit::Stab(bit,mode)=>{
                        let had=flags&bit!=0;
                        let index=if bit==256{"tracking.stabilization.act_track"}else{"tracking.stabilization.act_rot_track"};
                        if mode==2&&had{select(e,key,v,true)?;}
                        let remove=mode==1&&had&&stab_idx==c.int(index);
                        let add=mode==0&&selected&&!had;
                        if had{stab_idx+=1;}
                        if remove||add{set_bits(e,key,"flag",flags,bit,add)?;}
                        if remove{e.int(clip.key,index,(c.int(index)-1).max(0))?;}
                        if had&&!remove||add{stab_total+=1;}
                    }
                    TrackEdit::Clean(frames,error,mode) if flags&(LOCKED|HIDDEN)==0=>{
                        let marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();
                        let (ok,filtered)=marker_path(&marks,frames);
                        let ok=ok&&(error==0.||flags&BUNDLE==0||v.float("error")<error);
                        if !ok {
                            match mode {0=>select(e,key,v,true)?,2 if !filtered.is_empty()=>update_markers(e,key,v,&filtered)?,_=>remove_track(e,clip.key,object.key,v,&mut deleted)?}
                        }
                    }
                    _=>{}
                }
            }
            let mut deleted_planes = Vec::new();
            for p in o.list("plane_tracks"){
                let k=Key::data(clip.owner(),p.old());let flags=p.int("flag");
                match action {
                    TrackEdit::Hide(unselected) if (flags&1!=0)!=unselected=>{
                        set_bits(e,k,"flag",flags,2,true)?;if p.old()==o.ptr("active_plane_track"){e.ptr(object.key,"active_plane_track",0)?;}
                    }
                    TrackEdit::Show=>set_bits(e,k,"flag",flags,2,false)?,
                    TrackEdit::Delete if flags&3==1=>{
                        delete_plane(e,object.key,p)?;
                        deleted_planes.push(p.old());
                    }
                    TrackEdit::DeleteMarker if flags&3==1=>{
                        let mut marks=p.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();
                        if let Ok(i)=marks.binary_search_by_key(&frame,|m|m.frame){
                            changed=true;
                            marks.remove(i);
                            if marks.is_empty(){
                                delete_plane(e,object.key,p)?;
                                deleted_planes.push(p.old());
                            }else{write_planes(e,k,p.ptr("markers"),&marks)?;}
                        }
                    }
                    _=>{}
                }
            }
            if let TrackEdit::Stab(bit,mode)=action && mode<2{
                e.int(clip.key,if bit==256{"tracking.stabilization.tot_track"}else{"tracking.stabilization.tot_rot_track"},stab_total)?;
            }
            if let TrackEdit::Defaults(true)=action {
                let a=active_v.unwrap();
                for f in TRACK_SETTINGS{e.int(clip.key,&format!("tracking.settings.default_{f}"),a.int(f))?;}
                e.floats(clip.key,"tracking.settings.default_minimum_correlation",&[a.float("minimum_correlation")])?;
                e.int(clip.key,"tracking.settings.default_flag",a.int("flag")&28)?;
            }
            point_refs(e,object.key,&deleted,None,&deleted_planes)?;
            e.int(clip.key,"tracking.dopesheet.ok",0)?;
            Ok(changed||!matches!(action,TrackEdit::DeleteMarker))
        })
    }
    pub fn tracking_set_keyframe(&mut self,clip:Handle,first:bool,frame:i32)->Result<()> {
        self.writable(clip)?;
        let o=self.tracking_active(clip)?.ok_or_else(||ShimError::missing("active tracking object"))?;
        self.edit(|e|e.int(o.key,if first{"keyframe1"}else{"keyframe2"},i64::from(frame)))
    }
    pub fn tracking_copy(&mut self,clip:Handle,pattern:bool,search:bool)->Result<()> {
        let Some(o)=self.tracking_active(clip)?else{return Ok(());};
        let copies=self.value(o)?.list("tracks").filter(|t|d::selected(*t,pattern,search)).map(TrackCopy::read).collect::<Vec<_>>();
        self.editor_clipboard.tracking=Some(copies.into());Ok(())
    }
    pub fn tracking_has_clipboard(&self)->bool {self.editor_clipboard.tracking.as_ref().is_some_and(|t|!t.is_empty())}
    pub fn tracking_paste(&mut self,clip:Handle)->Result<bool> {
        self.writable(clip)?;
        let Some(o)=self.tracking_active(clip)?else{return Ok(false);};
        let Some(copies)=self.editor_clipboard.tracking.clone().filter(|c|!c.is_empty())else{return Ok(false);};
        self.edit(|e|{
            let mut names=std::collections::HashSet::new();
            let object=e.value(o.key)?;
            for v in object.list("tracks"){names.insert(v.string("name").to_owned());select(e,Key::data(clip.owner(),v.old()),v,false)?;}
            for (i,item) in copies.iter().enumerate(){
                let k=e.add(clip.owner(),"MovieTrackingTrack",1)?;
                let name=d::unique(&item.name,"Track",names.iter().map(String::as_str));e.string(k,"name",&name)?;names.insert(name);
                for (f,n) in TRACK_SETTINGS.into_iter().zip(item.ints){e.int(k,f,n)?;}
                for (f,n) in ["flag","pat_flag","search_flag"].into_iter().zip(item.flags){e.int(k,f,n)?;}
                for (f,v) in [("weight",item.weight),("weight_stab",item.weight_stab),("minimum_correlation",item.correlation),("error",item.error)]{e.floats(k,f,&[v])?;}
                e.floats(k,"offset",&item.offset)?;e.floats(k,"bundle_pos",&item.bundle)?;e.floats(k,"color",&item.color)?;
                d::replace_markers(e,k,0,0,&item.markers)?;e.push(o.key,"tracks",k)?;
                if i==0{e.ptr(o.key,"active_track",k.old)?;}
            }
            e.int(clip.key,"tracking.dopesheet.ok",0)
        })?;
        Ok(true)
    }
    pub fn tracking_join(&mut self,clip:Handle,pattern:bool,search:bool)->Result<bool> {
        self.writable(clip)?;
        let Some(o)=self.tracking_active(clip)?else{return Ok(false);};
        self.edit(|e|{
            let v=e.value(o.key)?;let Some(active)=v.follow("active_track")else{return Ok(false);};
            let mut marks=active.array("markers").map(Marker::read).collect::<Vec<_>>();
            let mut deleted=Vec::new();let mut flags=active.int("flag");
            for src in v.list("tracks").filter(|t|t.old()!=active.old()&&d::selected(*t,pattern,search)){
                let source=src.array("markers").map(Marker::read).collect::<Vec<_>>();
                marks=join(&marks,&source);
                flags|=src.int("flag")&(256|4096);
                remove_track(e,clip.key,o.key,src,&mut deleted)?;
            }
            if !deleted.is_empty(){
                let k=Key::data(clip.owner(),active.old());update_markers(e,k,active,&marks)?;e.int(k,"flag",flags)?;
                point_refs(e,o.key,&deleted,Some(active.old()),&[])?;
                e.int(clip.key,"tracking.dopesheet.ok",0)?;
            }
            Ok(true)
        })
    }
    pub fn tracking_average(&mut self,clip:Handle,keep:bool)->Result<bool> {
        self.writable(clip)?;
        let Some(o)=self.tracking_active(clip)?else{return Ok(false);};
        self.transaction(|engine|{
            let record=engine.value(o)?;
            let sources=record.list("tracks").filter(|v|d::selected(*v,true,true)).collect::<Vec<_>>();
            if sources.is_empty(){return Ok(false);}
            let mut acc:BTreeMap<i32,(Marker,f32)>=BTreeMap::new();
            let mut offset=[0.;2];
            let ids=sources.iter().map(|v|v.old()).collect::<Vec<_>>();
            for src in sources {
                let off=src.floats::<2>("offset");for i in 0..2{offset[i]+=off[i]/ids.len() as f32;}
                for m in src.array("markers").map(Marker::read){
                    let (out,n)=acc.entry(m.frame).or_insert_with(||(Marker{frame:m.frame,flags:3,..Marker::default()},0.));
                    if m.flags&1!=0{continue;}
                    out.flags&=m.flags;*n+=1.;
                    for i in 0..2 {out.position[i]+=m.position[i];out.search_min[i]+=m.search_min[i];out.search_max[i]+=m.search_max[i];for j in 0..4{out.corners[j][i]+=m.corners[j][i];}}
                }
            }
            let marks=acc.into_values().filter_map(|(mut m,n)|{
                if n==0.{return None;}
                for i in 0..2{m.position[i]/=n;m.search_min[i]/=n;m.search_max[i]/=n;for j in 0..4{m.corners[j][i]/=n;}}
                Some(m)
            }).collect::<Vec<_>>();
            let Some(first)=marks.first()else{return Ok(false);};
            let h=engine.tracking_track_new(clip,o,"Track",first.frame,first.position,true)?;
            engine.edit(|e|{
                let v=e.value(o.key)?;let mut deleted=Vec::new();
                for t in v.list("tracks").filter(|t|t.old()!=h.old()){
                    if !keep&&ids.contains(&t.old()){remove_track(e,clip.key,o.key,t,&mut deleted)?;}
                    else{select(e,Key::data(clip.owner(),t.old()),t,false)?;}
                }
                point_refs(e,o.key,&deleted,None,&[])?;
                for p in v.list("plane_tracks").filter(|p|p.int("flag")&1!=0&&!p.pointers("point_tracks").any(|id|deleted.contains(&id))){
                    set_bits(e,Key::data(clip.owner(),p.old()),"flag",p.int("flag"),1,false)?;
                }
                e.floats(h.key,"offset",&offset)?;
                let added=e.value(h.key)?;
                update_markers(e,h.key,added,&marks)
            })?;
            Ok(true)
        })
    }
}

fn join(a:&[Marker],b:&[Marker])->Vec<Marker> {
    let mut out=Vec::with_capacity(a.len()+b.len());let(mut i,mut j)=(0,0);
    while i<a.len() || j<b.len(){
        if j==b.len() || i<a.len()&&a[i].frame<b[j].frame{out.push(a[i]);i+=1;}
        else if i==a.len()||b[j].frame<a[i].frame{out.push(b[j]);j+=1;}
        else if a[i].flags&1!=0||b[j].flags&1!=0{out.push(if b[j].flags&1==0{b[j]}else{a[i]});i+=1;j+=1;}
        else{
            let start=a[i].frame;
            let inverse=i==0||a[i-1].flags&1!=0||a[i-1].frame!=start-1;
            let len=a[i..].iter().zip(&b[j..]).enumerate().take_while(|(k,(a,b))|a.frame==start+*k as i32&&a.frame==b.frame&&(a.flags|b.flags)&1==0).count();
            for k in 0..len{
                let f=if len==1{0.5}else{k as f32/(len-1) as f32};let f=if inverse{1.-f}else{f};
                let mut m=a[i+k];for t in 0..2{m.position[t]=(1.-f)*m.position[t]+f*b[j+k].position[t];}out.push(m);
            }
            i+=len;j+=len;
        }
    }
    out
}

impl NativeEngine {
    pub fn tracking_plane_new(&mut self,clip:Handle,points:&[u64],marks:&[PlaneMarker])->Result<Handle> {
        self.writable(clip)?;
        let o=self.tracking_active(clip)?.ok_or_else(||ShimError::missing("active tracking object"))?;
        let v=self.value(o)?;
        let name=d::unique("Plane Track","Plane Track",v.list("plane_tracks").map(|t|t.string("name")));
        let key=self.edit(|e|{
            let key=e.add(clip.owner(),"MovieTrackingPlaneTrack",1)?;
            let bytes=points.iter().flat_map(|p|p.to_le_bytes()).collect::<Vec<_>>();let refs=e.raw(clip.owner(),&bytes)?;
            e.ptr(key,"point_tracks",refs.old)?;e.int(key,"point_tracksnr",points.len() as i64)?;
            e.string(key,"name",&name)?;e.int(key,"flag",1)?;e.floats(key,"image_opacity",&[1.])?;
            write_planes(e,key,0,marks)?;e.push(o.key,"plane_tracks",key)?;
            for p in e.value(o.key)?.list("tracks"){select(e,Key::data(clip.owner(),p.old()),p,false)?;}
            e.ptr(o.key,"active_track",0)?;e.ptr(o.key,"active_plane_track",key.old)?;
            Ok(key)
        })?;
        self.handle(key)
    }
    pub fn tracking_plane_set(&mut self,plane:Handle,marks:&[PlaneMarker])->Result<()> {
        self.writable(plane)?;let old=self.value(plane)?.ptr("markers");self.edit(|e|write_planes(e,plane.key,old,marks))
    }
    pub fn tracking_plane_insert(&mut self, plane: Handle, frame: i32) -> Result<Handle> {
        let mut marks=self.value(plane)?.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();
        let corners=marks.first().ok_or_else(|| ShimError::value("plane track has no marker pattern"))?.corners;
        let m=PlaneMarker{frame,corners,flags:0};
        match marks.binary_search_by_key(&frame,|m|m.frame){Ok(i)=>marks[i]=m,Err(i)=>marks.insert(i,m)}
        self.tracking_plane_set(plane,&marks)?;
        self.tracking_marker_at(plane,frame,true)?.ok_or_else(||ShimError::missing("new plane marker"))
    }
    pub fn tracking_plane_remove(&mut self,plane:Handle,frame:i32)->Result<()> {
        let mut marks=self.value(plane)?.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();
        if marks.len()>1 && let Ok(i)=marks.binary_search_by_key(&frame,|m|m.frame){
            marks.remove(i);self.tracking_plane_set(plane,&marks)?;
        }
        Ok(())
    }
    pub fn tracking_publish_solution(&mut self,clip:Handle,object:Handle,cameras:&[(i32,f32,[f32;16])],points:&[(Option<[f32;3]>,f32)],error:f32,
        intrinsics:Option<(f32,[f32;2],&[(&str,f32)])>,keyframes:Option<[i32;2]>)->Result<()> {
        self.writable(clip)?;
        let old=self.value(object)?.ptr("reconstruction.cameras");
        self.edit(|e|{
            let o=e.value(object.key)?;
            for (i,t) in o.list("tracks").enumerate(){
                let k=Key::data(clip.owner(),t.old());let (position,error)=points.get(i).copied().unwrap_or_default();
                set_bits(e,k,"flag",t.int("flag"),BUNDLE,position.is_some())?;
                if let Some(p)=position{e.floats(k,"bundle_pos",&p)?;e.floats(k,"error",&[error])?;}
            }
            let ty="MovieReconstructedCamera";
            let addr=if cameras.is_empty(){0}else{
                let a=e.add(clip.owner(),ty,cameras.len())?;
                for (row,(frame,err,mat)) in cameras.iter().copied().enumerate(){
                    d::write_int(e,a,ty,row,"framenr",frame)?;d::write_floats(e,a,ty,row,"mat",mat)?;d::write_floats(e,a,ty,row,"error",[err])?;
                }
                a.old
            };
            if old!=0{e.delete(Key::data(clip.owner(),old))?;}
            e.ptr(object.key,"reconstruction.cameras",addr)?;
            e.int(object.key,"reconstruction.camnr",cameras.len() as i64)?;
            e.int(object.key,"reconstruction.last_camera",0)?;
            e.int(object.key,"reconstruction.flag",i64::from(addr!=0))?;
            e.floats(object.key,"reconstruction.error",&[error])?;
            if let Some([a,b])=keyframes {
                e.int(object.key,"keyframe1",a.into())?;
                e.int(object.key,"keyframe2",b.into())?;
            }
            if let Some((focal,principal,coefficients))=intrinsics {
                e.floats(clip.key,"tracking.camera.focal",&[focal])?;
                e.floats(clip.key,"tracking.camera.principal_point",&principal)?;
                for (field,v) in coefficients{e.floats(clip.key,&format!("tracking.camera.{field}"),&[*v])?;}
            }
            e.int(clip.key,"tracking.dopesheet.ok",0)
        })
    }
    pub fn tracking_clear_solution(&mut self,clip:Handle,object:Handle)->Result<()> {
        self.writable(clip)?;
        self.edit(|e|{
            let v=e.value(object.key)?;
            for t in v.list("tracks"){
                e.int(Key::data(clip.owner(),t.old()),"flag",t.int("flag")&!BUNDLE)?;
            }
            let old=v.ptr("reconstruction.cameras");
            if old!=0{e.delete(Key::data(clip.owner(),old))?;}
            e.ptr(object.key,"reconstruction.cameras",0)?;
            e.int(object.key,"reconstruction.camnr",0)?;
            e.int(object.key,"reconstruction.flag",v.int("reconstruction.flag")&!1)?;
            e.int(clip.key,"tracking.dopesheet.ok",0)
        })
    }
    pub fn tracking_scale_solution(&mut self,clip:Handle,object:Handle,scale:f32)->Result<()> {
        self.writable(clip)?;
        self.edit(|e|{
            let v=e.value(object.key)?;
            for t in v.list("tracks"){
                e.floats(Key::data(clip.owner(),t.old()),"bundle_pos",&t.floats::<3>("bundle_pos").map(|v|v*scale))?;
            }
            let addr=Key::data(clip.owner(),v.ptr("reconstruction.cameras"));
            for (i,c) in v.array("reconstruction.cameras").enumerate(){
                let mut m=c.floats::<16>("mat");
                for v in &mut m[12..15]{*v*=scale;}
                d::write_floats(e,addr,"MovieReconstructedCamera",i,"mat",m)?;
            }
            Ok(())
        })
    }
    pub fn tracking_reconstruction_matrix(&self,object:Handle,frame:f32)->Result<Option<[f32;16]>> {
        Ok(super::super::blend_bridge::motion_tracking::reconstructed(self.value(object)?,frame).map(|v|v.to_cols_array()))
    }
    pub fn tracking_camera_background(&mut self,camera:Handle,clip:Handle,space:Handle)->Result<()> {
        let v=self.value(camera)?;
        let item=v.list("bg_images").find(|v|v.int("source")==1).map(|v|Key::data(camera.owner(),v.old()));
        let item=if let Some(k)=item{self.handle(k)?}else{self.api_camera_background_new(camera)?};
        self.set_ptr(item,"clip",Some(clip))?;
        self.edit(|e|{
            let c=e.value(clip.key)?;let v=e.value(item.key)?;
            let render=e.value(space.key)?.int("user.render_size");
            let lens=c.int("tracking.camera.distortion_model");
            let distorted=match lens{
                0=>["k1","k2","k3"].as_slice(),1=>["division_k1","division_k2"].as_slice(),_=>&[],
            }.iter().any(|f|c.float(&format!("tracking.camera.{f}"))!=0.);
            e.int(item.key,"source",1)?;
            e.int(item.key,"flag",v.int("flag")&!4)?;
            e.int(item.key,"cuser.render_size",render)?;
            if distorted{e.int(item.key,"cuser.render_flag",v.int("cuser.render_flag")|1)?;}
            e.int(camera.key,"flag",e.value(camera.key)?.int("flag")|1024)
        })
    }
    pub fn tracking_setup_world(&mut self, world: Handle, cycles: bool) -> Result<()> {
        self.writable(world)?;
        self.edit(|e| {
            e.floats(world.key, "aodist", &[1.])?;
            if cycles { e.floats(world.key, "aoenergy", &[0.05])?; }
            Ok(())
        })
    }
    pub fn tracking_view_layer_rename(&mut self,layer:Handle,name:&str)->Result<()> {
        self.writable(layer)?;
        self.edit(|e|e.string(layer.key,"name",name))
    }
    pub fn tracking_add_features(&mut self,clip:Handle,object:Handle,frame:i32,points:&[[f32;2]])->Result<()> {
        self.transaction(|e|{
            let obj=e.value(object)?;
            let (track,plane)=(obj.ptr("active_track"),obj.ptr("active_plane_track"));
            e.clip_select_tracks(clip,"DESELECT")?;
            for p in points{e.tracking_track_new(clip,object,"Track",frame,*p,true)?;}
            e.edit(|e|{
                e.ptr(object.key,"active_track",track)?;
                e.ptr(object.key,"active_plane_track",plane)
            })
        })
    }
    pub fn tracking_set_paths(&mut self,clip:Handle,paths:&[(Handle,Vec<d::TrackingMarker>)])->Result<()> {
        self.writable(clip)?;
        self.transaction(|e|{
            for (h,path) in paths{e.tracking_markers_set(*h,path)?;}
            e.edit(|e|e.int(clip.key,"tracking.dopesheet.ok",0))
        })
    }
    pub fn tracking_clip_settings(&mut self,clip:Handle,track:Handle,ints:&[(&str,i64)])->Result<()> {
        self.writable(clip)?;
        self.edit(|e|{
            let a=e.value(track.key)?;
            for f in TRACK_SETTINGS{e.int(clip.key,&format!("tracking.settings.default_{f}"),a.int(f))?;}
            for (f,v) in ints{e.int(clip.key,f,*v)?;}
            e.floats(clip.key,"tracking.settings.default_minimum_correlation",&[a.float("minimum_correlation")])?;
            e.floats(clip.key,"tracking.settings.default_weight",&[a.float("weight")])?;
            e.int(clip.key,"tracking.settings.default_flag",a.int("flag")&28)
        })
    }
    pub fn tracking_copy_settings(&mut self,source:Handle,target:Handle)->Result<()> {
        self.writable(target)?;
        self.edit(|e|{
            let a=e.value(source.key)?;let t=e.value(target.key)?;
            for f in TRACK_SETTINGS{e.int(target.key,f,a.int(f))?;}
            for f in ["minimum_correlation","weight"]{e.floats(target.key,f,&[a.float(f)])?;}
            e.int(target.key,"flag",(t.int("flag")&!28)|(a.int("flag")&28))
        })
    }
    pub fn tracking_delete_one(&mut self,clip:Handle,object:Handle,track:Handle)->Result<()> {
        self.writable(clip)?;
        self.edit(|e|{
            let v=e.value(track.key)?;
            d::unlink_track(e,clip.key,object.key,v)?;
            point_refs(e,object.key,&[track.old()],None,&[])?;
            e.int(clip.key,"tracking.dopesheet.ok",0)
        })
    }
    pub fn tracking_dopesheet_select(&mut self,clip:Handle,object:Handle,ordered:&[Handle],index:i32,extend:bool,only_selected:bool)->Result<()> {
        self.writable(clip)?;
        self.edit(|e|{
            for (i,h) in ordered.iter().enumerate(){
                let v=e.value(h.key)?;let flag=v.int("flag");
                if i as i32==index{
                    let on=!(extend&&flag&1024!=0);
                    if on{e.ptr(object.key,"active_track",h.old())?;}
                    if on||!only_selected {
                        for key in ["pat_flag","search_flag"] {set_bits(e,h.key,key,v.int(key),1,on)?;}
                        e.int(h.key,"flag",flag&!(1024|1)|if on{1024|1}else{0})?;
                    }else{set_bits(e,h.key,"flag",flag,1024,on)?;}
                }else if !extend{set_bits(e,h.key,"flag",flag,1024,false)?;}
            }
            Ok(())
        })
    }
    pub fn tracking_editor_update(&mut self,space:Handle,ints:&[(&str,i64)],vecs:&[(&str,&[f32])])->Result<()> {
        self.writable(space)?;
        self.edit(|e|{
            for &(f,v) in ints{e.int(space.key,f,v)?;}
            for &(f,v) in vecs{e.floats(space.key,f,v)?;}
            Ok(())
        })
    }
}
