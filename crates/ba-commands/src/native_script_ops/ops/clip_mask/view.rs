use super::*;
use super::markers::{event_point,exact_or_previous,selected};
use glam::{Mat4,Vec2,Vec3};

pub(super) fn clip_view(e:&NativeEngine,t:&Targets,_:&str)->bool{space(e,t).and_then(|s|e.value(s)).is_ok_and(|v|v.int("view")==0)}
pub(super) fn clip_view_region(e:&NativeEngine,t:&Targets,m:&str)->bool{
    clip_view(e,t,m)&&t.region.and_then(|r|e.value(r).ok()).is_some_and(|r|r.int("regiontype")==0)
}
pub(super) fn select_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{loaded(e,t,m)&&clip_view(e,t,m)}
pub(super) fn mask_edit(e:&NativeEngine,t:&Targets,m:&str)->bool{loaded(e,t,m)&&space(e,t).and_then(|s|e.value(s)).is_ok_and(|v|v.int("mode")==3)}
pub(super) fn frame_jump_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{loaded(e,t,m)}
pub(super) fn graph(e:&NativeEngine,t:&Targets,m:&str)->bool{tracking(e,t,m)&&space(e,t).and_then(|s|e.value(s)).is_ok_and(|v|v.int("view")==1)}
pub(super) fn graph_knots(e:&NativeEngine,t:&Targets,m:&str)->bool{
    graph(e,t,m)&&space(e,t).and_then(|s|e.value(s)).is_ok_and(|v|v.int("flag")&((1<<15)|(1<<21))!=0)
}
pub(super) fn dopesheet_channels(e:&NativeEngine,t:&Targets,m:&str)->bool{loaded(e,t,m)&&space(e,t).and_then(|s|e.value(s)).is_ok_and(|v|v.int("view")==2)}
pub(super) fn dopesheet(e:&NativeEngine,t:&Targets,m:&str)->bool{dopesheet_channels(e,t,m)&&tracking(e,t,m)&&t.region.and_then(|r|e.value(r).ok()).is_some_and(|r|r.int("regiontype")==7)}

pub(in crate::native_script_ops::ops) fn clip_size(e:&NativeEngine,c:Handle)->Rna<[f32;2]>{
    let v=e.value(c)?;Ok(v.field("lastsize").map_or([0.;2],|s|std::array::from_fn(|i|s.at(i).map_or(0.,|a|a.int("") as f32))))
}
fn dims(e:&NativeEngine,c:Handle)->Rna<Vec2>{
    let v=e.value(c)?;let a=Vec2::new(v.float("aspx"),v.float("aspy")).max(Vec2::splat(f32::MIN_POSITIVE));
    Ok(Vec2::from_array(clip_size(e,c)?)*a/a.min_element())
}
fn region(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    t.region.or_else(||t.area.and_then(|a|e.ptr(a,"regionbase.first").ok().flatten())).ok_or_else(||ShimError::missing("no editor region"))
}
fn extent(e:&NativeEngine,t:&Targets)->Rna<Vec2>{
    let r=e.value(region(e,t)?)?;
    let get=|w:&str,lo:&str,hi:&str|if r.int(w)>0{r.int(w) as f32}else{(r.int(hi)-r.int(lo)+1).max(1) as f32};
    Ok(Vec2::new(get("winx","winrct.xmin","winrct.xmax"),get("winy","winrct.ymin","winrct.ymax")))
}
fn coords(e:&NativeEngine,t:&Targets,c:Handle)->Rna<(Vec2,Vec2,Mat4)>{
    let s=e.value(space(e,t)?)?;
    let zoom=s.float("zoom").max(f32::MIN_POSITIVE);
    let dim=dims(e,c)?.max(Vec2::ONE);
    let offset=Vec2::new(s.float("xof"),s.float("yof"));
    let origin=extent(e,t)?*0.5-(dim*0.5+offset)*zoom;
    let m=if s.int("flag")&1024!=0 {
        let clip=e.value(c)?;
        ba_core::blend_bridge::motion_tracking::stabilization_matrix(clip,super::frame(e,t,c)?)
    }else{Mat4::IDENTITY};
    Ok((origin,dim*zoom,m))
}
fn clip_lens(e:&NativeEngine,t:&Targets,c:Handle)->Option<ba_track::Intrinsics> {
    let s=e.value(space(e,t).ok()?).ok()?;
    if s.int("mode")==3||s.int("user.render_flag")&1==0 {return None;}
    ba_core::blend_bridge::motion_tracking::lens(e.value(c).ok()?)
        .filter(|l|l.focal>0.&&l.aspect>0.&&!l.image_size.contains(&0)&&(l.radial!=[0.;4]||l.tangential!=[0.;2]))
}
pub(in crate::native_script_ops::ops) fn screen_to_clip(e:&NativeEngine,t:&Targets,c:Handle,p:[f32;2])->Rna<[f32;2]>{
    let (origin,size,stab)=coords(e,t,c)?;
    let at=stab.inverse().transform_point3(((Vec2::from_array(p)-origin)/size).extend(0.)).truncate();
    Ok(clip_lens(e,t,c).map_or(at,|l|l.map_normalized(at.as_dvec2(),false).as_vec2()).to_array())
}
pub(in crate::native_script_ops::ops) fn clip_to_screen(e:&NativeEngine,t:&Targets,c:Handle,p:[f32;2])->Rna<[f32;2]>{
    let (origin,size,stab)=coords(e,t,c)?;
    let at=Vec2::from_array(p);
    let at=clip_lens(e,t,c).map_or(at,|l|l.map_normalized(at.as_dvec2(),true).as_vec2());
    Ok((origin+size*stab.transform_point3(at.extend(0.)).truncate()).to_array())
}
fn screen_to_graph(e:&NativeEngine,t:&Targets,p:[f32;2])->Rna<Vec2>{
    let r=e.value(region(e,t)?)?;
    let low=Vec2::new(r.float("v2d.cur.xmin"),r.float("v2d.cur.ymin"));let high=Vec2::new(r.float("v2d.cur.xmax"),r.float("v2d.cur.ymax"));
    let origin=Vec2::new(r.int("v2d.mask.xmin") as f32,r.int("v2d.mask.ymin") as f32);
    let size=Vec2::new((r.int("v2d.mask.xmax")-r.int("v2d.mask.xmin")) as f32,(r.int("v2d.mask.ymax")-r.int("v2d.mask.ymin")) as f32);
    Ok(low+(high-low)*(Vec2::from_array(p)-origin)/size)
}
fn graph_scale(e:&NativeEngine,t:&Targets)->Rna<Vec2>{
    let v=e.value(region(e,t)?)?;
    let dim=Vec2::new(v.float("v2d.cur.xmax")-v.float("v2d.cur.xmin"),v.float("v2d.cur.ymax")-v.float("v2d.cur.ymin"));
    Ok(extent(e,t)?/dim.abs().max(Vec2::splat(1e-6)))
}
fn locked(e:&NativeEngine,t:&Targets,s:ba_blend::Value<'_>)->bool{
    s.int("flag")&4!=0&&clip(e,t).and_then(|c|selected(e,t,c)).is_ok_and(|v|!v.is_empty())
}
fn offsets(s:ba_blend::Value<'_>,locked:bool)->(&'static str,&'static str,f32,f32){
    let (a,b)=if locked{("xlockof","ylockof")}else{("xof","yof")};(a,b,s.float(a),s.float(b))
}
pub(super) fn pan(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=space(e,t)?;let s=e.value(h)?;let (x,y,a,b)=offsets(s,locked(e,t,s));
    let [dx,dy]=if t.invoked() && !k.contains_key("offset"){
        let Some((from,to))=event_point(t,false).zip(event_point(t,true))else{return Ok(CANCELLED);};
        ((Vec2::from_array(from)-Vec2::from_array(to))/s.float("zoom").max(f32::MIN_POSITIVE)).to_array()
    }else{vector(k,"offset",[0.;2])?};
    e.tracking_editor_update(h,&[],&[(x,&[a+dx]),(y,&[b+dy])])?;Ok(FINISHED)
}
fn set_zoom(e:&mut NativeEngine,t:&Targets,new:f32,center:Option<[f32;2]>,truncate:bool)->Rna<()> {
    let h=space(e,t)?;let s=e.value(h)?;let old=s.float("zoom");let mut zoom=new;
    let dim=clip(e,t).and_then(|c|dims(e,c)).unwrap_or(Vec2::splat(256.));
    let win=extent(e,t)?;
    if !(0.1..=4.).contains(&zoom)&&((dim*zoom).max_element()<4.&&zoom<old||win.min_element()-1.<=zoom){zoom=old;}
    let (x,y,mut a,mut b)=offsets(s,!truncate&&locked(e,t,s));
    if let Some(c)=center && zoom!=0. {
        let d=((Vec2::from_array(c)-Vec2::splat(0.5))*dim-Vec2::new(s.float("xof"),s.float("yof")))*(zoom-old)/zoom;
        a+=d.x;b+=d.y;
    }
    if truncate{a=a.trunc();b=b.trunc();}
    e.tracking_editor_update(h,&[],&[("zoom",&[zoom]),(x,&[a]),(y,&[b])])
}
pub(super) fn zoom<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let old=e.value(space(e,t)?)?.float("zoom");
    let mut point=None;
    let n=match MODE{
        0=>{let a=number(k,"factor",0.)? as f32;
            if t.invoked()&&!k.contains_key("factor"){
                let Some((a,b))=event_point(t,false).zip(event_point(t,true))else{return Ok(CANCELLED);};
                if operator_bool(k,"use_cursor_init",true)?&&let Ok(c)=clip(e,t){point=Some(screen_to_clip(e,t,c,a)?);}
                old*(1.+(b[0]-a[0]+b[1]-a[1])/300.)
            }else{old*a}
        }
        1|2=>{
            if let Ok(c)=clip(e,t) && t.invoked() && let Some(p)=event_point(t,false){point=Some(screen_to_clip(e,t,c,p)?);}
            let _=vector(k,"location",[0.;2])?;
            old*2_f32.powf(if MODE==1{1./3.}else{-1./3.})
        }
        _=>number(k,"ratio",0.)? as f32,
    };
    set_zoom(e,t,n,point,MODE==3)?;Ok(FINISHED)
}
pub(super) fn ndof(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(v)=t.member_value("event").filter(|v|v["type"].as_str()==Some("NDOF_MOTION"))else{return Ok(if t.invoked(){CANCELLED}else{"PASS_THROUGH"});};
    let vector:[f32;3]=serde_json::from_value(v["translation"].clone()).map_err(|_|ShimError::value("NDOF translation expects three coordinates"))?;
    let dt=v["time_delta"].as_f64().unwrap_or(0.) as f32;
    let h=space(e,t)?;let old=e.value(h)?.float("zoom");set_zoom(e,t,old*(1.-dt*vector[2]).max(0.),None,false)?;
    let s=e.value(h)?;let x=s.float("xof")+dt*vector[0]*600./old.max(0.01);let y=s.float("yof")+dt*vector[1]*600./old.max(0.01);
    e.tracking_editor_update(h,&[],&[("xof",&[x]),("yof",&[y])])?;Ok(FINISHED)
}
pub(super) fn view_all(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let size=clip(e,t).and_then(|c|dims(e,c)).unwrap_or(Vec2::splat(256.));let w=extent(e,t)?;
    let zoom=if operator_bool(k,"fit_view",false)?{(w/(size+Vec2::splat(10.))).min_element()}
        else{let z=(size/w).max_element().max(1.);2_f32.powf(-z.log2().ceil())};
    set_zoom(e,t,zoom,None,false)?;
    e.tracking_editor_update(space(e,t)?,&[],&[("xof",&[0.]),("yof",&[0.])])?;Ok(FINISHED)
}
pub(super) fn view_selected(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(c)=clip(e,t).ok()else{return Ok(FINISHED);};
    let h=space(e,t)?;let f=frame(e,t,c)?;let dim=dims(e,c)?;
    let mut low=Vec2::splat(f32::INFINITY);let mut high=Vec2::splat(f32::NEG_INFINITY);
    let mut add=|p:[f32;2]|{let p=Vec2::from_array(p);low=low.min(p);high=high.max(p);};
    for track in selected(e,t,c)?{
        if let Some(m)=exact_or_previous(e.value(track)?,f).map(Marker::read){
            let p=Vec2::from_array(m.position);for x in m.corners{add((p+Vec2::from_array(x)).to_array());}
        }
    }
    for plane in e.value(active(e,c)?)?.list("plane_tracks").filter(|p|p.int("flag")&3==1){
        if let Some(m)=exact_or_previous(plane,f){for p in ba_core::dom::PlaneMarker::read(m).corners{add(p);}}
    }
    if low.is_finite(){
        let w=extent(e,t)?;let sz=(high-low)*dim;
        if sz.max_element()>0.{let ratio=(w/sz.max(Vec2::ONE)).min_element()*0.5;set_zoom(e,t,ratio,None,false)?;}
        let at=((low+high)*0.5-Vec2::splat(0.5))*dim;
        e.tracking_editor_update(h,&[],&[("xof",&[at.x]),("yof",&[at.y]),("xlockof",&[0.]),("ylockof",&[0.])])?;
    }else{e.tracking_editor_update(h,&[],&[("xlockof",&[0.]),("ylockof",&[0.])])?;}
    Ok(FINISHED)
}
pub(super) fn view_center_cursor(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=space(e,t)?;let c=clip(e,t)?;let s=e.value(h)?;
    let at=(Vec2::from_array(s.floats("cursor"))-Vec2::splat(0.5))*dims(e,c)?;
    e.tracking_editor_update(h,&[],&[("xof",&[at.x]),("yof",&[at.y])])?;Ok(FINISHED)
}
pub(super) fn cursor(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=space(e,t)?;let s=e.value(h)?;if s.int("mode")!=3&&s.int("around")!=1{return Ok(CANCELLED);}
    let mut p=vector(k,"location",[0.;2])?;
    if t.invoked()&&let Some(q)=event_point(t,false){p=screen_to_clip(e,t,clip(e,t)?,q)?;}
    e.tracking_editor_update(h,&[],&[("cursor",&p)])?;Ok("FINISHED|PASS_THROUGH")
}
pub(super) fn lock_selection(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=space(e,t)?;let s=e.value(h)?;let flag=s.int("flag")^4;
    e.tracking_editor_update(h,&[("flag",flag)],&[])?;Ok(FINISHED)
}
pub(super) fn mode(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=space(e,t)?;let m=en(k,"mode",&["TRACKING","MASK"])?;
    if m==1{e.tracking_editor_update(h,&[("mode",3),("view",0)],&[])?;}else{e.tracking_editor_update(h,&[("mode",0)],&[])?;}
    Ok(FINISHED)
}
pub(super) fn scene_frames(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let (Some(c),Ok(scene))=(context_clip(e,t),t.scene(e))else{return Ok(CANCELLED);};
    let v=e.value(c)?;let start=v.int("start_frame");let end=start+(v.int("len")-1).max(0);
    e.tracking_editor_update(scene,&[("r.sfra",start),("r.efra",end)],&[])?;Ok(FINISHED)
}
pub(super) fn frame_jump(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let h=space(e,t)?;let o=e.value(active(e,c)?)?;
    let scene=t.scene(e)?;let v=e.value(scene)?;
    let start=v.int("r.sfra") as i32;let end=v.int("r.efra") as i32;
    let shift=e.value(c)?.int("start_frame") as i32-1;
    let mut current=current(e,t)?;
    let pos=operator_string(k,"position","PATHSTART")?;
    let d=if pos=="PATHEND"{1}else{-1};
    if matches!(pos,"PATHSTART"|"PATHEND"){
        let Some(track)=o.follow("active_track")else{return Ok(CANCELLED);};
        let marks=track.array("markers").map(Marker::read).collect::<Vec<_>>();
        while (start..=end).contains(&(current+d)) && Marker::exact(&marks,current+d-shift).is_some_and(|i|marks[i].flags&1==0){current+=d;}
    }else if matches!(pos,"FAILEDPREV"|"FAILNEXT"){
        if o.int("reconstruction.flag")&1!=0{
            let frames=o.array("reconstruction.cameras").map(|v|v.int("framenr") as i32).collect::<Vec<_>>();
            let mut f=current+d-shift;
            while (start..=end).contains(&(f+d)){if frames.binary_search(&f).is_err(){current=f+shift;break;}f+=d;}
        }
    }else{return Err(ShimError::value("invalid frame jump position"));}
    e.tracking_editor_update(h,&[("user.framenr",i64::from(current))],&[])?;
    if e.value(scene)?.int("r.cfra")!=i64::from(current){super::super::editor_navigation::jump(e,scene,current)?;}
    Ok(FINISHED)
}

fn markers_as_graph(v:ba_blend::Value<'_>,size:Vec2,start:i32)->Vec<(usize,[Vec2;2])>{
    let mut prev:Option<Marker>=None;let mut out=Vec::new();
    for (i,m) in v.array("markers").map(Marker::read).enumerate(){
        if m.flags&1!=0{prev=None;continue;}
        let vel=prev.map_or(Vec2::ZERO,|p|(Vec2::from_array(m.position)-Vec2::from_array(p.position))*size/(m.frame-p.frame).max(1) as f32);
        let x=(m.frame+start-1) as f32;
        out.push((i,[Vec2::new(x,vel.x),Vec2::new(x,vel.y)]));prev=Some(m);
    }out
}
fn channels(e:&NativeEngine,c:Handle,o:Handle)->Rna<(Vec<Handle>,bool)>{
    let v=e.value(c)?;let f=v.int("tracking.dopesheet.flag");let method=v.int("tracking.dopesheet.sort_method");
    let mut rows=Vec::new();
    for h in e.collection_items(o,"tracks")?{
        let v=e.value(h)?;let b=v.int("flag");
        if f&4==0&&b&32!=0||f&2!=0&&(b|v.int("pat_flag")|v.int("search_flag"))&1==0{continue;}
        let(mut first,mut last,mut total,mut max,mut run)=(i32::MAX,i32::MIN,0,0,0);
        for m in v.array("markers").map(Marker::read){if m.flags&1!=0{run=0;continue;}
            if last.checked_add(1)!=Some(m.frame){run=0;}run+=1;max=max.max(run);total+=1;first=first.min(m.frame);last=m.frame;
        }
        rows.push((h,v.string("name"),[max,total,first,last],v.float("error")));
    }
    rows.sort_by(|a,b|{
        let ord=match method{1=>a.2[0].cmp(&b.2[0]),2=>a.2[1].cmp(&b.2[1]),3=>a.3.total_cmp(&b.3),4=>a.2[2].cmp(&b.2[2]),5=>a.2[3].cmp(&b.2[3]),_=>a.1.cmp(b.1)};
        if f&1!=0{ord.reverse()}else{ord}
    });
    Ok((rows.into_iter().map(|v|v.0).collect(),f&2!=0))
}
pub(super) fn dopesheet_select(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;
    let location=if t.invoked()&&let Some(p)=event_point(t,false){screen_to_graph(e,t,p)?.to_array()}else{vector(k,"location",[0.;2])?};
    let (rows,only)=channels(e,c,o)?;
    let index=(-(location[1]+27.)/18.) as i32;
    e.tracking_dopesheet_select(c,o,&rows,index,operator_bool(k,"extend",false)?,only)?;Ok(FINISHED)
}
pub(super) fn graph_center(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=region(e,t)?;let v=e.value(h)?;let half=(v.float("v2d.cur.xmax")-v.float("v2d.cur.xmin"))*0.5;
    let c=e.value(t.scene(e)?)?.int("r.cfra") as f32;
    e.tracking_editor_update(h,&[],&[("v2d.cur.xmin",&[c-half]),("v2d.cur.xmax",&[c+half])])?;Ok(FINISHED)
}
pub(super) fn graph_view_all<const DOPE:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let h=region(e,t)?;let o=active(e,c)?;
    let flag=e.value(space(e,t)?)?.int("flag");let start=e.value(c)?.int("start_frame") as i32;
    let (mut ymin,mut ymax)=(f32::INFINITY,f32::NEG_INFINITY);let mut xmin=f32::INFINITY;let mut xmax=f32::NEG_INFINITY;
    if DOPE{
        for row in channels(e,c,o)?.0{
            for m in e.value(row)?.array("markers").filter(|m|m.int("flag")&1==0){let f=m.int("framenr") as f32;xmin=xmin.min(f);xmax=xmax.max(f);}
        }
        if xmin>=xmax{return Ok(FINISHED);}
    }else{
        let v=e.value(t.scene(e)?)?;xmin=v.int("r.sfra") as f32;xmax=v.int("r.efra") as f32;
        let size=Vec2::from_array(clip_size(e,c)?);
        for v in e.value(o)?.list("tracks"){
            let f=v.int("flag");if flag&(1<<20)==0&&f&32!=0||flag&(1<<19)!=0&&(f|v.int("pat_flag")|v.int("search_flag"))&1==0{continue;}
            if flag&(1<<15)!=0{for (_,xy) in markers_as_graph(v,size,start){for p in xy{ymin=ymin.min(p.y);ymax=ymax.max(p.y);}}}
            if flag&(1<<21)!=0&&f&2!=0{let err=v.float("error");ymin=ymin.min(err);ymax=ymax.max(err);}
        }
        if ymin>=ymax{ymin=-10.;ymax=10.;}
    }
    let dx=(xmax-xmin)*0.01;let dy=(ymax-ymin)*0.01;
    let x0=[xmin-dx];let x1=[xmax+dx];let y0=[ymin-dy];let y1=[ymax+dy];
    let mut fields=vec![("v2d.cur.xmin",x0.as_slice()),("v2d.cur.xmax",x1.as_slice())];
    if !DOPE{fields.extend([("v2d.cur.ymin",y0.as_slice()),("v2d.cur.ymax",y1.as_slice())]);}
    e.tracking_editor_update(h,&[],&fields)?;Ok(FINISHED)
}
pub(super) fn graph_delete_curve(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;let Some(a)=e.ptr(o,"tracks.active")?else{return Ok(CANCELLED);};
    if t.invoked()&&operator_bool(k,"confirm",true)?{return Ok("INTERFACE");}
    e.tracking_delete_one(c,o,a)?;Ok(FINISHED)
}
pub(super) fn graph_markers<const A:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;let active=e.ptr(o,"tracks.active")?;
    let size=Vec2::from_array(clip_size(e,c)?);let start=e.value(c)?.int("start_frame") as i32;
    if A==0{
        let loc=if t.invoked()&&let Some(p)=event_point(t,false){screen_to_graph(e,t,p)?}else{Vec2::from_array(vector(k,"location",[0.;2])?)};
        let extend=operator_bool(k,"extend",false)?;let scale=graph_scale(e,t)?;
        if let Some(h)=active{
            let v=e.value(h)?;let mut near=None;
            for (i,xy) in markers_as_graph(v,size,start){for (a,p) in xy.into_iter().enumerate(){let d=((loc-p)*scale).length_squared();if near.is_none_or(|(best,_,_)|d<best){near=Some((d,i,a));}}}
            if let Some((d,i,a))=near.filter(|d|d.0<144.){
                let _=d;let mut marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();
                if !extend{for m in &mut marks{m.flags&=!12;}}
                marks[i].flags^=4<<a;e.tracking_markers_set(h,&marks)?;return Ok(FINISHED);
            }
        }
        let mut nearest=None;
        let f=e.value(space(e,t)?)?.int("flag");
        for v in e.value(o)?.list("tracks"){
            if f&(1<<20)==0&&v.int("flag")&32!=0||f&(1<<19)!=0&&(v.int("flag")|v.int("pat_flag")|v.int("search_flag"))&1==0{continue;}
            let curves=markers_as_graph(v,size,start);
            for pair in curves.windows(2){
                for axis in 0..2{let a=pair[0].1[axis];let b=pair[1].1[axis];let p=(loc-a)*scale;let d=(b-a)*scale;
                    let q=p-d*(p.dot(d)/d.length_squared().max(1e-10)).clamp(0.,1.);let dist=q.length_squared();
                    if nearest.is_none_or(|(d,_)|dist<d){nearest=Some((dist,v.old()));}
                }
            }
        }
        if let Some((_,id))=nearest && !extend && active.is_none_or(|h|h.old()!=id){
            e.tracking_selection(c,&[(id,7)],if f&(1<<19)!=0{"ADD"}else{"SET"},Some((id,false)))?;
            if let Some(h)=e.ptr(o,"tracks.active")?{let mut marks=e.value(h)?.array("markers").map(Marker::read).collect::<Vec<_>>();for m in &mut marks{m.flags&=!12;}e.tracking_markers_set(h,&marks)?;}
        }
        return Ok(FINISHED);
    }
    let Some(h)=active else{return Ok(if A==3{FINISHED}else{CANCELLED});};
    let v=e.value(h)?;
    let mut marks=v.array("markers").map(Marker::read).collect::<Vec<_>>();
    match A {
        1=>{let action=operator_string(k,"action","TOGGLE")?;let on=action=="SELECT"||action=="TOGGLE"&&!marks.iter().any(|v|v.flags&12!=0);
            for m in &mut marks{m.flags=if action=="INVERT"{m.flags^12}else{m.flags&!12|if on{12}else{0}};}}
        2=>{
            let a=screen_to_graph(e,t,[operator_int(k,"xmin",0)? as f32,operator_int(k,"ymin",0)? as f32])?;
            let b=screen_to_graph(e,t,[operator_int(k,"xmax",0)? as f32,operator_int(k,"ymax",0)? as f32])?;
            let mut hit=false;let add=!operator_bool(k,"deselect",false)?;
            let extend=operator_bool(k,"extend",true)?;
            for (i,xy) in markers_as_graph(v,size,start){for (axis,p) in xy.into_iter().enumerate(){
                let outside=(p.cmplt(a)&p.cmplt(b))|(p.cmpgt(a)&p.cmpgt(b));
                if !outside.any(){hit=true;marks[i].flags=marks[i].flags&!(4<<axis)|if add{4<<axis}else{0};}
                else if !extend{marks[i].flags&=!12;}
            }}
            if !hit{return Ok(CANCELLED);}
        }
        3=>{marks.retain(|m|m.flags&12==0);if marks.is_empty(){e.tracking_delete_one(c,o,h)?;return Ok(FINISHED);}}
        _=>{if v.int("flag")&64!=0{return Ok(CANCELLED);}let a=en(k,"action",&["DISABLE","ENABLE","TOGGLE"])?;
            for m in &mut marks{if m.flags&12!=0{m.flags=match a{0=>m.flags|1,1=>m.flags&!1,_=>m.flags^1};}}}
    }
    e.tracking_markers_set(h,&marks)?;Ok(FINISHED)
}
