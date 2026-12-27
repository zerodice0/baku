use super::*;
use ba_core::dom::PlaneMarker;
use glam::Vec2;

pub(super) fn selected(e:&NativeEngine,t:&Targets,c:Handle)->Rna<Vec<Handle>>{
    let (p,s)=flags(e,t)?;
    e.collection_items(active(e,c)?,"tracks")?.into_iter().filter_map(|h|match e.value(h){
        Ok(v) if v.int("flag")&32==0 && (v.int("flag")&1!=0 || p&&v.int("pat_flag")&1!=0 || s&&v.int("search_flag")&1!=0)=>Some(Ok(h)),
        Ok(_)=>None,Err(err)=>Some(Err(err)),
    }).collect()
}
pub(in crate::native_script_ops::ops) fn exact_or_previous(v:ba_blend::Value<'_>,frame:i32)->Option<ba_blend::Value<'_>>{
    let mut a=v.array("markers");let first=a.next()?;
    if first.int("framenr")>=i64::from(frame){Some(first)}else{a.take_while(|m|m.int("framenr")<=i64::from(frame)).last().or(Some(first))}
}
fn distance(p:Vec2,a:Vec2,b:Vec2)->f32 {
    let d=b-a;let t=if d.length_squared()==0.{0.}else{((p-a).dot(d)/d.length_squared()).clamp(0.,1.)};
    p.distance_squared(a+t*d)
}
fn perimeter(p:Vec2,quad:[Vec2;4])->(f32,usize){
    (0..4).map(|i|(distance(p,quad[i],quad[(i+1)%4]),i)).min_by(|a,b|a.0.total_cmp(&b.0)).unwrap()
}
pub(in crate::native_script_ops::ops) fn lasso(p:Vec2,points:&[Vec2])->bool{
    if points.len()<3{return false;}
    let mut inside=false;
    for i in 0..points.len(){let a=points[i];let b=points[(i+1)%points.len()];
        if (a.y>p.y)!=(b.y>p.y)&&p.x<(b.x-a.x)*(p.y-a.y)/(b.y-a.y)+a.x{inside=!inside;}
    }inside
}
pub(in crate::native_script_ops::ops) fn event_point(t:&Targets,end:bool)->Option<[f32;2]>{
    let v=t.member_value("event")?;
    let keys=if end{["end_mouse_region_x","end_mouse_region_y"]}else{["mouse_region_x","mouse_region_y"]};
    Some([v[keys[0]].as_f64()? as f32,v[keys[1]].as_f64()? as f32])
}
pub(in crate::native_script_ops::ops) fn path(k:&Map<String,Value>,t:&Targets)->Vec<Vec2>{
    k.get("path").or_else(||t.member_value("event").and_then(|v|v.get("path"))).and_then(Value::as_array).into_iter().flatten().filter_map(|v|{
        if let Some(loc)=v.get("loc").and_then(Value::as_array){return Some(Vec2::new(loc.first()?.as_f64()? as f32,loc.get(1)?.as_f64()? as f32));}
        Some(Vec2::new(v["x"].as_f64()? as f32,v["y"].as_f64()? as f32))
    }).collect()
}
pub(super) fn slide_point(e:&NativeEngine,t:&Targets,c:Handle,k:&Map<String,Value>)->Rna<Option<(Vec2,Vec2)>> {
    let Some(p)=event_point(t,false)else{return Ok(None);};
    let p=Vec2::from_array(view::screen_to_clip(e,t,c,p)?);
    let end=if let Some(end)=event_point(t,true){Vec2::from_array(view::screen_to_clip(e,t,c,end)?)}else{p+Vec2::from_array(vector(k,"offset",[0.;2])?)};
    Ok(Some((p,end-p)))
}
pub(super) fn add<const N:u8>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;
    let Some(p)=event_point(t,false)else{return Ok(if t.invoked(){"RUNNING_MODAL"}else{"PASS_THROUGH"});};
    let location=view::screen_to_clip(e,t,c,p)?;let f=current(e,t)?;
    let _=N;e.clip_add_marker(c,f,location)?;Ok(FINISHED)
}
pub(super) fn macro_add<const SLIDE:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;
    let mut p=if let Some(g)=k.get("CLIP_OT_add_marker").and_then(Value::as_object){vector(g,"location",[0.;2])?}
        else if t.invoked(){event_point(t,false).map(|p|view::screen_to_clip(e,t,c,p)).transpose()?.unwrap_or([0.;2])}else{[0.;2]};
    if let Some(v)=k.get("TRANSFORM_OT_translate").and_then(|v|v.get("value")).and_then(Value::as_array){
        if v.len()!=3{return Err(ShimError::value("translate expects a three component value"));}
        for i in 0..2{p[i]+=v[i].as_f64().ok_or_else(||ShimError::value("invalid translation"))? as f32;}
    }else if SLIDE && let (Some(a),Some(b))=(event_point(t,false),event_point(t,true)){
        let x=view::screen_to_clip(e,t,c,a)?;let y=view::screen_to_clip(e,t,c,b)?;
        for i in 0..2{p[i]+=y[i]-x[i];}
    }
    e.clip_add_marker(c,current(e,t)?,p)?;Ok(FINISHED)
}
fn visible(v:ba_blend::Value<'_>,m:Marker,hide:bool,active:u64)->bool{
    v.int("flag")&32==0&&(!hide||m.flags&1==0||v.old()==active)
}
fn corners(c:[[f32;2];4],p:Vec2,size:Vec2)->[Vec2;4]{c.map(|v|(Vec2::from_array(v)+p)*size)}
fn hit_track(v:ba_blend::Value<'_>,m:Marker,co:Vec2,size:Vec2,pat:bool,search:bool,tolerance:f32)->(f32,u8,bool){
    let p=Vec2::from_array(m.position);let o=Vec2::from_array(v.floats("offset"));
    let selected=(v.int("flag")|if pat{v.int("pat_flag")}else{0}|if search{v.int("search_flag")}else{0})&1!=0;
    let search=search&&selected;
    let mut best=(co.distance_squared((p+o)*size),1,true);
    let [x,y]=m.search_min;let [u,w]=m.search_max;
    let search_quad=corners([[x,y],[u,y],[u,w],[x,w]],p,size);
    let pattern_quad=corners(m.corners,p,size);
    if search {
        for q in [search_quad[3],search_quad[1]]{
            let d=co.distance_squared(q);
            if d<best.0{best=(d,4,true);}
        }
    }
    if pat {
        for q in pattern_quad{
            let d=co.distance_squared(q);
            if d<best.0{best=(d,2,true);}
        }
        if selected{
            let d=co.distance_squared(pattern_quad[1]+pattern_quad[2]-p*size);
            if d<best.0{best=(d,2,true);}
        }
    }
    if best.0>tolerance{
        for (show,quad,area) in [(search,search_quad,4),(pat,pattern_quad,2)]{
            if show{
                let d=perimeter(co,quad).0;
                if d<best.0{best=(d,area,false);}
            }
        }
    }
    (best.0,best.1,best.2&&selected&&m.flags&1==0&&v.int("flag")&64==0)
}

pub(super) fn select(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let event=t.member_value("event");
    let scale=event.and_then(|ev|ev.get("ui_scale")).and_then(Value::as_f64)
        .unwrap_or(if run.background&&event.is_none(){0.}else{1.}) as f32;
    let e=&mut *run.engine;
    let c=clip(e,t)?;let o=active(e,c)?;let f=frame(e,t,c)?;let s=e.value(space(e,t)?)?;let object=e.value(o)?;
    let hide=s.int("flag")&128!=0;let a=object.ptr("active_track");let (pat,search)=flags(e,t)?;
    let size=Vec2::from_array(view::clip_size(e,c)?);let zoom=s.float("zoom").max(0.01);
    {
        let p=if t.invoked(){event_point(t,false).map(|p|view::screen_to_clip(e,t,c,p)).transpose()?.unwrap_or(vector(k,"location",[0.;2])?)}else{vector(k,"location",[0.;2])?};
        let p=Vec2::from_array(p)*size;
        let tolerance=(12.*scale/zoom).powi(2);
        let extend=operator_bool(k,"extend",false)?;
        let points=object.list("tracks").filter_map(|v|{
            let m=Marker::read(exact_or_previous(v,f)?);visible(v,m,hide,a).then(||{
                let (d,area,slide)=hit_track(v,m,p,size,pat,search,tolerance);
                (d,area,v.old(),false,v.int("flag"),v.int("pat_flag"),v.int("search_flag"),slide)
            })
        });
        let planes=object.list("plane_tracks").filter(|p|p.int("flag")&2==0).filter_map(|v|{
            let m=PlaneMarker::read(exact_or_previous(v,f)?);
            let quad=corners(m.corners,Vec2::ZERO,size);
            let corner=quad.iter().map(|q|q.distance_squared(p)).fold(f32::INFINITY,f32::min);
            let d=if corner<=tolerance{corner}else{corner.min(perimeter(p,quad).0)};
            let slide=v.int("flag")&1!=0&&corner<=tolerance;
            Some((d,1,v.old(),true,v.int("flag"),0,0,slide))
        });
        let nearest=|a:&(f32,u8,u64,bool,i64,i64,i64,bool),b:&(f32,u8,u64,bool,i64,i64,i64,bool)|a.0.total_cmp(&b.0);
        let point=points.filter(|q|q.0<=tolerance).min_by(nearest);
        let plane=planes.filter(|q|q.0<=tolerance).min_by(nearest);
        let pick=point.into_iter().chain(plane).min_by(|a,b|b.7.cmp(&a.7).then_with(||nearest(a,b)));
        if let Some((_,area,old,plane,b,p,s,slide))=pick{
            let any=(b|if pat{p}else{0}|if search{s}else{0})&1!=0;
            if !extend&&any&&slide{
                e.tracking_selection(c,&[],"",Some((old,plane)))?;return Ok("PASS_THROUGH");
            }
            let mask=if !extend||!any||area==1{7}else{area};
            let selected=[b,p,s].into_iter().enumerate().any(|(i,v)|mask&(1<<i)!=0&&v&1!=0);
            let operation=if !extend{"SET"}else if selected&&(plane||old==a){"SUB"}else{"ADD"};
            e.tracking_selection(c,&[(old,mask)],operation,Some((old,plane)))?;
        }else if operator_bool(k,"deselect_all",false)?{e.tracking_selection(c,&[],"SET",None)?;}
        Ok("FINISHED|PASS_THROUGH")
    }
}
pub(super) fn select_area<const METHOD:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;let f=frame(e,t,c)?;let s=e.value(space(e,t)?)?;let object=e.value(o)?;
    let hide=s.int("flag")&128!=0;let a=object.ptr("active_track");
    let op=operator_string(k,"mode","SET")?;
    if !matches!(op,"SET"|"ADD"|"SUB"){return Err(ShimError::value("invalid selection mode"));}
    let (mut low,mut high,mut center,mut rad)=(Vec2::ZERO,Vec2::ZERO,Vec2::ZERO,0.);
    let mut poly=Vec::new();
    match METHOD {
        1=>{
            let a=event_point(t,false).filter(|_|t.invoked()).unwrap_or([operator_int(k,"xmin",0)? as f32,operator_int(k,"ymin",0)? as f32]);
            let b=event_point(t,true).filter(|_|t.invoked()).unwrap_or([operator_int(k,"xmax",0)? as f32,operator_int(k,"ymax",0)? as f32]);
            let a=Vec2::from_array(a);let b=Vec2::from_array(b);low=a.min(b);high=a.max(b);
        }
        2=>{center=Vec2::from_array(event_point(t,false).filter(|_|t.invoked()).unwrap_or([operator_int(k,"x",0)? as f32,operator_int(k,"y",0)? as f32]));rad=operator_int(k,"radius",25)?.max(1) as f32;}
        _=>{poly=path(k,t);if poly.is_empty(){return Ok("PASS_THROUGH");}}
    }
    let test=|p:[f32;2]|->Rna<bool>{
        let p=Vec2::from_array(view::clip_to_screen(e,t,c,p)?);
        Ok(match METHOD{1=>p.cmpge(low).all()&&p.cmple(high).all(),2=>p.distance_squared(center)<rad*rad,_=>lasso(p,&poly)})
    };
    let mut hits=Vec::new();let mut shown=false;
    for p in object.list("tracks"){
        let Some(x)=exact_or_previous(p,f)else{continue;};let m=Marker::read(x);
        if !visible(p,m,hide,a){continue;}
        shown=true;if test(m.position)?{hits.push((p.old(),7));}
    }
    for p in object.list("plane_tracks").filter(|p|p.int("flag")&2==0){
        let Some(x)=exact_or_previous(p,f)else{continue;};shown=true;
        for corner in PlaneMarker::read(x).corners{if test(corner)?{hits.push((p.old(),7));break;}}
    }
    let valid=METHOD==3||METHOD==2&&object.list("plane_tracks").any(|p|p.int("flag")&2==0)||
        METHOD==1&&shown||op=="SET"||!hits.is_empty();
    if valid{e.tracking_selection(c,&hits,op,None)?;}
    Ok(status(valid))
}

pub(super) fn grouped(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let (pat,search)=flags(e,t)?;let o=e.value(active(e,c)?)?;
    let group=if k.contains_key("group"){en(k,"group",&["KEYFRAMED","ESTIMATED","TRACKED","LOCKED","DISABLED","COLOR","FAILED"])?}else{1};
    let a=o.follow("active_track");
    let hits=o.list("tracks").filter(|v|{
        let Some(m)=exact_or_previous(*v,f)else{return false;};
        match group{0=>m.int("framenr")==i64::from(f)&&m.int("flag")&2==0,1=>m.int("framenr")!=i64::from(f),
            2=>m.int("framenr")==i64::from(f)&&m.int("flag")&2!=0,3=>v.int("flag")&64!=0,4=>m.int("flag")&1!=0,
            5=>a.is_some_and(|a|v.int("flag")&128==a.int("flag")&128&&(a.int("flag")&128==0||a.floats::<3>("color")==v.floats::<3>("color"))),_=>v.int("flag")&2==0}
    }).map(|v|(v.old(),1|if pat{2}else{0}|if search{4}else{0})).collect::<Vec<_>>();
    e.tracking_selection(c,&hits,"ADD",None)?;Ok(FINISHED)
}

pub(super) fn slide(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let (pat,search)=flags(e,t)?;
    let Some((p,delta))=slide_point(e,t,c,k)?else{return Ok(if t.invoked(){CANCELLED}else{"PASS_THROUGH"});};
    let size=Vec2::from_array(view::clip_size(e,c)?);
    let p=p*size;
    let zoom=e.value(space(e,t)?)?.float("zoom").max(0.01);
    let tolerance=(12./zoom).powi(2);
    let mut nearest=None;
    for h in selected(e,t,c)?{
        let v=e.value(h)?;if v.int("flag")&64!=0{continue;}
        let Some(m)=exact_or_previous(v,f).map(Marker::read).filter(|m|m.flags&1==0)else{continue;};
        let (d,area,slide)=hit_track(v,m,p,size,pat,search,tolerance);
        if slide&&d<=tolerance&&nearest.as_ref().is_none_or(|(best,_,_,_)|d<*best){nearest=Some((d,h,m,area));}
    }
    let Some((_,h,mut m,area))=nearest else{return Ok(CANCELLED);};
    let mut marks=e.value(h)?.array("markers").map(Marker::read).collect::<Vec<_>>();
    m.frame=f;m.flags&=!2;
    match area{
        1=>m.position=(Vec2::from_array(m.position)+delta).to_array(),
        2=>{let anchor=Vec2::from_array(m.position);let i=(0..4).min_by(|&a,&b|((Vec2::from_array(m.corners[a])+anchor)*size).distance_squared(p).total_cmp(&((Vec2::from_array(m.corners[b])+anchor)*size).distance_squared(p))).unwrap();m.corners[i]=(Vec2::from_array(m.corners[i])+delta).to_array();}
        _=>{m.search_min=(Vec2::from_array(m.search_min)+delta).to_array();m.search_max=(Vec2::from_array(m.search_max)+delta).to_array();}
    }
    Marker::insert(&mut marks,m);e.tracking_markers_set(h,&marks)?;e.tracking_selection(c,&[],"",Some((h.old(),false)))?;Ok(FINISHED)
}

fn propagate(object:ba_blend::Value<'_>,ids:&[u64],seed:PlaneMarker,others:&[PlaneMarker],dir:i32,autokey:bool)->Vec<PlaneMarker>{
    let tracks=object.list("tracks").filter(|v|ids.contains(&v.old())).map(|v|(v.old(),v.array("markers").map(Marker::read).collect::<Vec<_>>())).collect::<Vec<_>>();
    let refs=ids.iter().filter_map(|id|tracks.iter().find(|track|track.0==*id).map(|track|track.1.as_slice())).collect::<Vec<_>>();
    let mut a=Vec::with_capacity(tracks.len());let mut b=Vec::with_capacity(tracks.len());let mut out=Vec::new();
    let mut prev=seed;
    while let Some(frame)=prev.frame.checked_add(dir) {
        if autokey && let Ok(i)=others.binary_search_by_key(&frame,|m|m.frame) && others[i].flags&2==0{break;}
        a.clear();b.clear();
        for t in &refs{
            if let (Some(p),Some(q))=(Marker::exact(t,prev.frame),Marker::exact(t,frame)){
                a.push(t[p].position.map(f64::from));b.push(t[q].position.map(f64::from));
            }
        }
        let Some(h)=ba_track::plane_homography(&a,&b)else{break;};
        let h=h.map(|r|r.map(|v|v as f32));
        let mut c=prev.corners;
        for p in &mut c{
            let [x,y,w]=h.map(|[a,b,c]|a*p[0]+b*p[1]+c);
            *p=[x/w,y/w];
        }
        if !c.iter().flatten().all(|x|x.is_finite()){break;}
        prev=PlaneMarker{corners:c,frame,flags:2};out.push(prev);
    }
    out
}
fn retrack(o:ba_blend::Value<'_>,ids:&[u64],m:PlaneMarker,marks:&mut Vec<PlaneMarker>,autokey:bool){
    for dir in [1,-1]{
        for p in propagate(o,ids,m,marks,dir,autokey){match marks.binary_search_by_key(&p.frame,|m|m.frame){Ok(i)=>marks[i]=p,Err(i)=>marks.insert(i,p)}}
    }
}

pub(super) fn affected_planes(e:&NativeEngine,o:Handle,points:&[Handle])->Rna<Vec<Handle>>{
    Ok(e.collection_items(o,"plane_tracks")?.into_iter().filter_map(|h|{
        let plane=e.value(h).ok()?;
        (plane.int("flag")&8==0&&plane.pointers("point_tracks").any(|p|points.iter().any(|h|h.old()==p))).then_some(h)
    }).collect())
}

pub(super) fn retrack_affected(e:&mut NativeEngine,o:Handle,h:Handle,f:i32)->Rna<()>{
    let v=e.value(h)?;
    let mut marks=v.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();
    if marks.is_empty(){return Ok(());}
    let i=marks.partition_point(|m|m.frame<=f).saturating_sub(1);
    marks[i].flags|=2;
    let seed=PlaneMarker{frame:f,..marks[i]};
    let ids=v.pointers("point_tracks").collect::<Vec<_>>();
    retrack(e.value(o)?,&ids,seed,&mut marks,false);
    e.tracking_plane_set(h,&marks)
}
pub(super) fn create_plane(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let o=e.value(active(e,c)?)?;
    let mut positions=Vec::new();
    for h in e.collection_items(active(e,c)?,"tracks")? {
        let v=e.value(h)?;
        if (v.int("flag")|v.int("pat_flag")|v.int("search_flag"))&1==0{continue;}
        if let Some(m)=exact_or_previous(v,f).map(Marker::read){positions.push((v.old(),m));}
    }
    if positions.len()<4{return Err(ShimError::value("Need at least 4 selected point tracks to create a plane"));}
    let mut low=Vec2::splat(f32::INFINITY);let mut high=Vec2::splat(f32::NEG_INFINITY);
    for (_,m) in &positions{
        for p in m.corners{let p=Vec2::from_array(m.position)+Vec2::from_array(p);low=low.min(p);high=high.max(p);}
    }
    let seed=PlaneMarker{frame:f,corners:[[low.x,low.y],[high.x,low.y],[high.x,high.y],[low.x,high.y]],flags:2};
    let points=positions.into_iter().map(|(id,_)|id).collect::<Vec<_>>();
    let mut marks=vec![seed];retrack(o,&points,seed,&mut marks,false);
    e.tracking_plane_new(c,&points,&marks)?;Ok(FINISHED)
}
pub(super) fn plane_key<const SET:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let o=active(e,c)?;
    let mut paths=Vec::new();
    for h in selected(e,t,c)?{
        let mut marks=e.value(h)?.array("markers").map(Marker::read).collect::<Vec<_>>();
        let Some(mut m)=Marker::at(&marks,f)else{continue;};
        if !SET&&m.frame!=f{continue;}
        m.frame=f;
        if SET{m.flags&=!2;}else{m.flags|=2;}
        Marker::insert(&mut marks,m);
        paths.push((h,marks));
    }
    let mut edits=Vec::new();
    for h in e.collection_items(o,"plane_tracks")? {
        let v=e.value(h)?;if v.int("flag")&3!=1{continue;}
        let mut marks=v.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();
        let row=marks.binary_search_by_key(&f,|m|m.frame);
        let i=match row {Ok(i)=>i,Err(i) if SET&&!marks.is_empty()=>{let mut m=marks[i.saturating_sub(1)];m.frame=f;m.flags|=2;marks.insert(i,m);i},_=>continue};
        let m=&mut marks[i];
        if (m.flags&2==0)==SET{continue;}
        m.flags^=2;let seed=*m;
        let ids=v.pointers("point_tracks").collect::<Vec<_>>();retrack(e.value(o)?,&ids,seed,&mut marks,v.int("flag")&8!=0);
        edits.push((h,marks));
    }
    e.transaction(|e|{
        if !paths.is_empty(){e.tracking_set_paths(c,&paths)?;}
        for (h,marks) in edits{e.tracking_plane_set(h,&marks)?;}
        Ok(FINISHED)
    })
}
pub(super) fn slide_plane(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let o=active(e,c)?;
    let Some((p,delta))=slide_point(e,t,c,k)?else{return Ok(if t.invoked(){CANCELLED}else{"PASS_THROUGH"});};
    let mut closest=None;let size=Vec2::from_array(view::clip_size(e,c)?);
    for h in e.collection_items(o,"plane_tracks")?{
        let v=e.value(h)?;if v.int("flag")&7!=1{continue;}
        let Some(m)=exact_or_previous(v,f).map(PlaneMarker::read)else{continue;};
        for (i,q) in m.corners.into_iter().enumerate(){let dist=((Vec2::from_array(q)-p)*size).length_squared();
            if closest.as_ref().is_none_or(|(d,_,_,_)|dist<*d){closest=Some((dist,h,i,m));}
        }
    }
    let Some((dist,h,i,mut m))=closest else{return Ok(CANCELLED);};
    if dist>(12./e.value(space(e,t)?)?.float("zoom").max(0.01)).powi(2){return Ok(CANCELLED);}
    let v=e.value(h)?;let mut marks=v.array("markers").map(PlaneMarker::read).collect::<Vec<_>>();let ids=v.pointers("point_tracks").collect::<Vec<_>>();
    m.corners[i]=(Vec2::from_array(m.corners[i])+delta).to_array();m.frame=f;m.flags&=!2;
    match marks.binary_search_by_key(&f,|m|m.frame){Ok(i)=>marks[i]=m,Err(i)=>marks.insert(i,m)}
    retrack(e.value(o)?,&ids,m,&mut marks,v.int("flag")&8!=0);e.tracking_plane_set(h,&marks)?;Ok(FINISHED)
}

pub(super) fn filter(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str>{
    use std::collections::{BTreeMap,HashSet};
    let c=clip(e,t)?;let scene=e.value(t.scene(e)?)?;
    let start=scene.int("r.sfra") as i32;let end=scene.int("r.efra") as i32;
    let threshold=number(k,"track_threshold",5.)? as f32;
    e.tracking_edit(c,0,true,true,TrackEdit::Clean(10,0.,1))?;
    let Some(camera)=e.tracking_camera(c)?else{return Ok(FINISHED);};
    let tracks=e.collection_items(camera,"tracks")?;let size=Vec2::from_array(view::clip_size(e,c)?);
    let mut frames=BTreeMap::<i32,Vec<(u64,Vec2)>>::new();let mut current=Vec::new();
    for h in tracks{
        let v=e.value(h)?;let mut hit=false;
        let mut prev:Option<Marker>=None;
        for m in v.array("markers").map(Marker::read){
            if let Some(p)=prev && m.frame>=start && m.frame<=end && p.frame+1==m.frame{
                frames.entry(m.frame).or_default().push((h.old(),size*(Vec2::from_array(m.position)-Vec2::from_array(p.position))));hit=true;
            }
            prev=Some(m);
        }
        if hit{current.push((h.old(),7));}
    }
    let mut flagged=HashSet::new();
    for v in frames.into_values(){
        let mean=v.iter().map(|a|a.1).sum::<Vec2>()/v.len() as f32;
        for (track,vel) in v{if mean.distance(vel)>threshold{flagged.insert(track);}}
    }
    let hits=flagged.iter().map(|&h|(h,7)).collect::<Vec<_>>();
    e.tracking_camera_filter(c,&current,&hits)?;
    reports.push(format!("Identified {} problematic tracks",hits.len()));Ok(FINISHED)
}
pub(super) fn settings<const DEFAULT:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let f=frame(e,t,c)?;let Some(camera)=e.tracking_camera(c)?else{return Ok(CANCELLED);};
    let Some(a)=e.ptr(camera,"tracks.active")?else{return Ok(CANCELLED);};
    let Some(m)=exact_or_previous(e.value(a)?,f).map(Marker::read)else{return Ok(CANCELLED);};
    if DEFAULT{
        let size=Vec2::from_array(view::clip_size(e,c)?);
        let (mut low,mut high)=(Vec2::splat(f32::INFINITY),Vec2::splat(f32::NEG_INFINITY));
        for p in m.corners{low=low.min(Vec2::from_array(p));high=high.max(Vec2::from_array(p));}
        let pattern=((high-low)*size).max_element() as i64;let search=((Vec2::from_array(m.search_max)-Vec2::from_array(m.search_min))*size).max_element() as i64;
        e.tracking_clip_settings(c,a,&[("tracking.settings.default_pattern_size",pattern),("tracking.settings.default_search_size",search)])?;
    }else{
        let selected=e.collection_items(camera,"tracks")?;
        for h in selected.into_iter().filter(|h|*h!=a){
            let v=e.value(h)?;
            if (v.int("flag")|v.int("pat_flag")|v.int("search_flag"))&1==0{continue;}
            let mut marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();
            if let Some(prev)=Marker::at(&marks,f){Marker::insert(&mut marks,Marker{corners:m.corners,search_min:m.search_min,search_max:m.search_max,..prev});e.tracking_markers_set(h,&marks)?;}
            e.tracking_copy_settings(a,h)?;
        }
    }
    Ok(FINISHED)
}