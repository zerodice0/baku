use super::*;
use super::super::data_blocks::{operator_bool,operator_int};
use super::modal::{event,phase,vector};
use ba_core::dom::screen_session::{ScreenModal,ScreenModalData as Data,scrollbar_thumb};

const PATHS: [&str;4] = ["v2d.cur.xmin","v2d.cur.xmax","v2d.cur.ymin","v2d.cur.ymax"];
const TOTAL: [&str;4] = ["v2d.tot.xmin","v2d.tot.xmax","v2d.tot.ymin","v2d.tot.ymax"];
const MASK: [&str;4] = ["v2d.mask.xmin","v2d.mask.xmax","v2d.mask.ymin","v2d.mask.ymax"];
const LOCK_ZOOM: [i64;2] = [1<<8,1<<9];
const LOCK_OFS: [i64;2] = [2,4];
const KEEP_OFS: [i64;2] = [8,16];
const ALIGN_NO_POS: [i64;2] = [1,4];
const ALIGN_NO_NEG: [i64;2] = [2,8];

fn region<'a>(e: &'a NativeEngine,t: &Targets) -> Option<ba_blend::Value<'a>> {
    let r = e.value(t.region?).ok()?;
    (r.ty()=="ARegion").then_some(r)
}
fn handle(t: &Targets) -> Rna<Handle> { t.region.ok_or_else(|| ShimError::missing("2D view region")) }
pub(super) fn poll(e:&NativeEngine,t:&Targets,_:&str)->bool { region(e,t).is_some_and(|r|r.int("v2d.keepofs")&6!=6) }
pub(super) fn initialized(e:&NativeEngine,t:&Targets,_:&str)->bool { region(e,t).is_some_and(|r|r.int("v2d.flag")&(1<<10)!=0) }
pub(super) fn zoomable(e:&NativeEngine,t:&Targets,_:&str)->bool {
    region(e,t).is_some_and(|r|r.int("v2d.keepzoom")&768!=768 && r.follow("regiondata").is_none_or(|rv|rv.ty()!="RegionView3D"))
}
fn pixel_size(r:ba_blend::Value<'_>)->Vec2 {
    Vec2::new((r.int("winrct.xmax")-r.int("winrct.xmin")+1).max(1) as f32,(r.int("winrct.ymax")-r.int("winrct.ymin")+1).max(1) as f32)
}
fn limit_rect(r:ba_blend::Value<'_>,rect:&mut [f32;4]) {
    let zoom = r.int("v2d.keepzoom");
    let offset = r.int("v2d.keepofs");
    let align = r.int("v2d.align");
    let ignore_offset = r.int("v2d.flag") & (1<<12) != 0;
    let keep_total = r.int("v2d.keeptot");
    let total = TOTAL.map(|p|r.float(p));
    let m = MASK.map(|p|r.int(p) as f32);
    let pixels = [(m[1]-m[0]+1.).max(1.),(m[3]-m[2]+1.).max(1.)];
    let mut extents = [rect[1]-rect[0],rect[3]-rect[2]];
    let mins = r.floats::<2>("v2d.min");
    let maxes = r.floats::<2>("v2d.max");
    for axis in 0..2 {
        let size = &mut extents[axis];
        if zoom&LOCK_ZOOM[axis]!=0 { *size=pixels[axis]; }
        if *size<f32::MIN_POSITIVE { *size=1.; }
        let (minzoom,maxzoom) = (r.float("v2d.minzoom"),r.float("v2d.maxzoom"));
        if zoom&LOCK_ZOOM[axis]==0 {
            if zoom&1!=0 && minzoom>0. && maxzoom>=minzoom {
                *size = size.clamp(pixels[axis]/maxzoom,pixels[axis]/minzoom);
            } else if maxes[axis]>0. && maxes[axis]>=mins[axis] {
                *size = size.clamp(mins[axis],maxes[axis]);
            }
        }
    }
    if zoom&2!=0 && zoom&(LOCK_ZOOM[0]|LOCK_ZOOM[1])==0 {
        let ratio=pixels[1]/pixels[0];
        if (f64::from(rect[1]-rect[0])/f64::from(rect[3]-rect[2])) > f64::from(pixels[0]/pixels[1]) { extents[1]=extents[0]*ratio; }
        else { extents[0]=extents[1]/ratio; }
    }
    for axis in 0..2 {
        let range=&mut rect[axis*2..axis*2+2];
        let size=extents[axis];
        if (range[1]-range[0])!=size {
            if offset&LOCK_OFS[axis]!=0 { range[1]=range[0]+size; }
            else if offset&KEEP_OFS[axis]!=0 && !ignore_offset {
                if align&ALIGN_NO_POS[axis]!=0 { range[0]=range[1]-size; } else { range[1]=range[0]+size; }
            } else {
                let c=(range[0]+range[1])*0.5; range[0]=c-size*0.5; range[1]=c+size*0.5;
            }
        }
        let (lo,hi)=(total[axis*2],total[axis*2+1]);
        if keep_total!=0 && hi>lo {
            if size>hi-lo && zoom&(1|4|LOCK_ZOOM[axis])==0 {
                range[0]=range[0].max(lo); range[1]=range[1].min(hi);
            } else {
                let delta = if keep_total==2 && axis==0 {
                    if range[0]<lo {lo-range[0]} else {-(range[1]-hi).max(0.).min(range[0]-lo)}
                } else if range[0]<lo && range[1]>hi {(lo+hi-range[0]-range[1])*0.5}
                else if range[0]<lo {lo-range[0]}
                else if range[1]>hi {(hi-range[1]).max(lo-range[0])} else {0.};
                range[0]+=delta; range[1]+=delta;
            }
        }
        let align_bits=align&(ALIGN_NO_POS[axis]|ALIGN_NO_NEG[axis]);
        if align_bits==ALIGN_NO_POS[axis] && range[1]>0. { range[0]-=range[1]; range[1]=0.; }
        if align_bits==ALIGN_NO_NEG[axis] && range[0]<0. { range[1]-=range[0]; range[0]=0.; }
    }
}
fn set(e:&mut NativeEngine,h:Handle,mut rect:[f32;4])->Rna<&'static str> {
    let r=e.value(h)?;
    limit_rect(r,&mut rect);
    let mask=MASK.map(|p|r.int(p));
    let [x0,x1,y0,y1]=rect;
    e.screen_fields(&[(h,&[
        Field::Float(PATHS[0],x0),Field::Float(PATHS[1],x1),Field::Float(PATHS[2],y0),Field::Float(PATHS[3],y1),
        Field::Int("v2d.oldwinx",(mask[1]-mask[0]+1).max(1)),Field::Int("v2d.oldwiny",(mask[3]-mask[2]+1).max(1)),
    ])])?;
    Ok(FINISHED)
}
fn pan_pixels(e:&mut NativeEngine,h:Handle,mut delta:Vec2)->Rna<&'static str> {
    let r=e.value(h)?;
    let mut rect=PATHS.map(|p|r.float(p));
    let lock=r.int("v2d.keepofs");
    delta*=Vec2::new(rect[1]-rect[0],rect[3]-rect[2])/pixel_size(r);
    for axis in 0..2 { if lock&LOCK_OFS[axis]==0 { rect[axis*2]+=delta[axis];rect[axis*2+1]+=delta[axis]; } }
    set(e,h,rect)
}
fn event_time(event:&Value,key:&str,default:f32)->f32 {
    event.get(key).and_then(Value::as_f64).map(|n|n as f32).filter(|n|n.is_finite()&&*n>=0.).unwrap_or(default)
}

pub(super) fn edge_pan_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {initialized(e,t,mode)&&poll(e,t,mode)}
pub(super) fn edge_pan(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t) else {return Ok("PASS_THROUGH");};
    let h=handle(t)?;
    let id="view2d.edge_pan";
    let pixel=event_point(t,false).unwrap_or_default();
    let r=e.value(h)?;
    let size=pixel_size(r);
    let flags=r.int("v2d.flag");
    let width=(r.float(PATHS[1])-r.float(PATHS[0])).max(f32::MIN_POSITIVE);
    if matches!(phase(t),"CANCEL"|"CONFIRM") {
        if e.screen_modal(h).is_some_and(|state|state.operator==id) {
            e.screen_set_modal(h,None);
            e.screen_fields(&[(h,&[Field::Int("v2d.flag",flags&!(1<<9))])])?;
        }
        return Ok("FINISHED|PASS_THROUGH");
    }
    let mut state=if phase(t)=="BEGIN" {
        if e.screen_modal(h).is_some() {return Ok("PASS_THROUGH");}
        let keys=["inside_padding","outside_padding","speed_ramp","max_speed","delay","zoom_influence"];
        let mut config=[1.,0.,1.,500.,1.,0.];
        for (i,key) in keys.into_iter().enumerate(){config[i]=number(k,key,config[i] as f64,0.,[100.,100.,100.,10000.,10.,1.][i])?;}
        ScreenModal {operator:id,initial_pixel:pixel.to_array(),pixel:pixel.to_array(),
            data:Data::EdgePan {enabled:false,dwell:[0.;2],config}}
    }else{
        let Some(state)=e.screen_modal(h).filter(|s|s.operator==id).cloned() else {return Ok("PASS_THROUGH");};
        state
    };
    let Data::EdgePan {enabled,dwell,config}=&mut state.data else {return Ok("PASS_THROUGH");};
    let unit=event_time(event,"widget_unit",20.).max(f32::MIN_POSITIVE);
    let dt=event_time(event,"time_delta",0.);
    let [inside,outside,ramp,max_speed,delay,zoom]=*config;
    let inside=Vec2::splat(inside*unit);
    let low=inside;
    let high=size-inside;
    *enabled|=pixel.cmpge(low).all()&&pixel.cmple(high).all();
    let mut pan=Vec2::ZERO;
    if *enabled && (outside==0.||pixel.cmpge(Vec2::splat(-outside*unit)).all()&&pixel.cmple(size+Vec2::splat(outside*unit)).all()) {
        let zoom=1.+zoom*(size.x/width-1.);
        for axis in 0..2 {
            let delta=if pixel[axis]<low[axis] {pixel[axis]-low[axis]}else{(pixel[axis]-high[axis]).max(0.)};
            if delta==0. {dwell[axis]=0.;continue;}
            dwell[axis]+=dt;
            let x=if delay>0.01 {(dwell[axis]/delay).clamp(0.,1.)}else{1.};
            let ease=x*x*x*(x*(x*6.-15.)+10.);
            pan[axis]=dt*ease*zoom*max_speed*unit*(delta/(ramp*unit).max(f32::MIN_POSITIVE)).clamp(-1.,1.);
        }
    }else{*dwell=[0.;2];}
    if pan!=Vec2::ZERO {
        pan_pixels(e,h,pan)?;
        e.screen_fields(&[(h,&[Field::Int("v2d.flag",flags|1<<9)])])?;
    }
    state.pixel=pixel.to_array();
    e.screen_set_modal(h,Some(state));
    Ok(if phase(t)=="BEGIN" {"RUNNING_MODAL|PASS_THROUGH"}else{"PASS_THROUGH"})
}

pub(super) fn ndof(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t).filter(|ev|ev.get("type").and_then(Value::as_str)==Some("NDOF_MOTION")) else {return Ok(CANCELLED);};
    let h=handle(t)?;
    let dt=event_time(event,"time_delta",0.);
    let [x,y,z]=vector::<3>(event,"translation").unwrap_or_default();
    if (x!=0.||y!=0.)&&poll(e,t,"") {pan_pixels(e,h,Vec2::new(x,y)*dt*600.)?;}
    if z!=0.&&zoomable(e,t,"") {zoom_apply(e,h,Vec2::splat(-0.5*dt*z),true,None)?;}
    Ok(FINISHED)
}

fn scroll_axis(r:ba_blend::Value<'_>,pixel:Vec2)->Option<(usize,[i64;4])> {
    let flags=r.int("v2d.scroll");
    ["v2d.hor","v2d.vert"].into_iter().enumerate().find_map(|(axis,path)|{
        let (sides,full)=if axis==0{(0x0c,1<<10)}else{(0x03,1<<9)};
        if flags&sides==0 || flags&full!=0 {return None;}
        let rect=r.field(path)?;
        let data=["xmin","xmax","ymin","ymax"].map(|p|rect.int(p));
        (data[1]>data[0]&&data[3]>data[2]&&(data[0] as f32..=data[1] as f32).contains(&pixel.x)
            &&(data[2] as f32..=data[3] as f32).contains(&pixel.y)).then_some((axis,data))
    })
}

fn scroll_zone(pointer:f32,[lo,hi]:[f32;2],hotspot:f32)->i8 {
    if (hi-hotspot..=hi+hotspot).contains(&pointer) {1}
    else if (lo-hotspot..=lo+hotspot).contains(&pointer) {-1}
    else if pointer<lo-hotspot {-2}
    else if pointer>hi+hotspot {2}
    else {0}
}

fn scroll_apply(range:&mut [f32],zone:i8,value:f32,pixel_step:f32,locked:bool) {
    let amount=(value/pixel_step).round()*pixel_step;
    match zone {
        -1=>range[0]-=amount,
        1=>range[1]+=amount,
        _ if !locked=>{range[0]+=amount;range[1]+=amount;}
        _=>{},
    }
}
pub(super) fn scroller_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    initialized(e,t,mode)&&(t.region.is_some_and(|h|e.screen_modal(h).is_some_and(|s|s.operator=="view2d.scroller_activate"))
        ||region(e,t).zip(event_point(t,false)).is_some_and(|(r,px)|scroll_axis(r,px).is_some()))
}
pub(super) fn scroller(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let h=handle(t)?;
    let r=e.value(h)?;
    let id="view2d.scroller_activate";
    let Some(pixel)=event_point(t,false) else {return Ok("PASS_THROUGH");};
    let mut current=PATHS.map(|p|r.float(p));
    let phase=phase(t);
    if phase=="BEGIN" {
        if e.screen_modal(h).is_some() {return Ok(CANCELLED);}
        let Some((axis,track))=scroll_axis(r,pixel) else {return Ok("PASS_THROUGH");};
        let i=2*axis;
        let visible=[current[i],current[i+1]];
        let total=[r.float(TOTAL[i]),r.float(TOTAL[i+1])];
        let factor=(visible[1].max(total[1])-visible[0].min(total[0]))/(track[i+1]-track[i]) as f32;
        let pixel_step=(visible[1]-visible[0])/pixel_size(r)[axis];
        if factor<=0. || pixel_step<=0. {return Ok(CANCELLED);}
        let scale=event(t).map_or(1.,|ev|event_time(ev,"ui_scale",1.)).max(f32::MIN_POSITIVE);
        let unit=event(t).map_or(20.*scale,|ev|event_time(ev,"widget_unit",20.*scale));
        let thumb=scrollbar_thumb([track[i] as f32,track[i+1] as f32],visible,total,30.*scale);
        let thumb_span=thumb[1]-thumb[0];
        let mut zone=scroll_zone(pixel[axis],thumb,0.6*unit);
        let locked=r.int("v2d.keepofs")&LOCK_OFS[axis]!=0;
        if zone.abs()==1 && r.int("v2d.keepzoom")&LOCK_ZOOM[axis]!=0 {zone=0;}
        if event(t).and_then(|ev|ev.get("type")).and_then(Value::as_str)==Some("MIDDLEMOUSE") {
            let delta=pixel[axis]-((thumb[0]+thumb[1])*0.5).trunc();
            scroll_apply(&mut current[i..i+2],zone,delta*factor,pixel_step,locked);
            set(e,h,current)?;
            zone=0;
        } else if zone.abs()==1 && r.int("v2d.scroll")&(1<<[6,5][axis])==0 {zone=0;}
        if zone==0 && locked {return Ok("PASS_THROUGH");}
        e.screen_set_modal(h,Some(ScreenModal {operator:id,initial_pixel:pixel.to_array(),pixel:pixel.to_array(),
            data:Data::Scroll {axis,zone,factor,pixel_step,thumb_span}}));
        return Ok("RUNNING_MODAL");
    }
    let Some(mut state)=e.screen_modal(h).filter(|s|s.operator==id).cloned() else {return Ok(CANCELLED);};
    if phase=="CANCEL" {e.screen_set_modal(h,None);return Ok(CANCELLED);}
    let Data::Scroll {axis,zone,factor,pixel_step,thumb_span}=state.data else {return Ok(CANCELLED);};
    let mut delta=match (phase,zone) {
        ("CONFIRM",-2|2)=>0.8*thumb_span*factor*(zone as f32).signum(),
        ("UPDATE",-1)=>(state.pixel[axis]-pixel[axis])*factor,
        ("UPDATE",0|1)=>(pixel[axis]-state.pixel[axis])*factor,
        _=>0.,
    };
    if phase=="UPDATE" && axis==1 && r.int("v2d.flag")&(1<<11)!=0 {
        let page=r.float("v2d.page_size_y");
        let page=if page>0. {page}else{(r.int(MASK[3])-r.int(MASK[2])) as f32};
        if page>0. {delta=(delta/(0.5*page)).trunc()*page;}
    }
    if delta!=0. {
        let i=2*axis;
        scroll_apply(&mut current[i..i+2],zone,delta,pixel_step,r.int("v2d.keepofs")&LOCK_OFS[axis]!=0);
        set(e,h,current)?;
        state.pixel=pixel.to_array();
    }
    if phase=="CONFIRM" {e.screen_set_modal(h,None);return Ok(FINISHED);}
    e.screen_set_modal(h,Some(state));
    Ok("RUNNING_MODAL")
}

pub(super) fn smooth(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t) else {return Ok("PASS_THROUGH");};
    let h=handle(t)?;
    let id="view2d.smoothview";
    if let Some(to)=vector::<4>(event,"target_rect") {
        if e.screen_modal(h).is_some_and(|s|s.operator!=id) {return Ok(CANCELLED);}
        let r=e.value(h)?;
        let from=PATHS.map(|p|r.float(p));
        let duration=event_time(event,"duration",0.);
        if duration==0. {
            e.screen_set_modal(h,None);
            return set(e,h,to);
        }
        e.screen_set_modal(h,Some(ScreenModal {operator:id,initial_pixel:[0.;2],pixel:[0.;2],
            data:Data::Smooth2d {from,to,duration,elapsed:0.}}));
        return Ok(FINISHED);
    }
    let Some(mut state)=e.screen_modal(h).filter(|s|s.operator==id).cloned() else {return Ok("PASS_THROUGH");};
    let Data::Smooth2d {from,to,duration,elapsed}=&mut state.data else {return Ok("PASS_THROUGH");};
    if phase(t)=="CANCEL" {
        set(e,h,*from)?;
        e.screen_set_modal(h,None);
        return Ok(CANCELLED);
    }
    let confirm=phase(t)=="CONFIRM";
    if !confirm && event.get("type").and_then(Value::as_str)!=Some("TIMER1") {return Ok("PASS_THROUGH");}
    let (done,a)=super::modal::smooth_time(event,*duration,elapsed);
    let next=if done||confirm {*to}else{std::array::from_fn(|i|from[i]+(to[i]-from[i])*a)};
    set(e,h,next)?;
    e.screen_set_modal(h,(!(done||confirm)).then_some(state));
    Ok(FINISHED)
}

pub(super) fn pan(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let delta=-drag(t).unwrap_or_default();
    pan_pixels(e,handle(t)?,Vec2::new(operator_int(k,"deltax",delta.x as i32)? as f32,operator_int(k,"deltay",delta.y as i32)? as f32))
}
pub(super) fn scroll<const DIR:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let h=handle(t)?;
    let r=e.value(h)?;
    let axis=usize::from(DIR<2);
    if r.int("v2d.keepofs")&LOCK_OFS[axis]!=0 { return Ok("PASS_THROUGH"); }
    let page = r.int("v2d.page_size_y") as f32;
    let value = if axis==1 && (operator_bool(k,"page",false)? || r.int("v2d.flag")&(1<<11)!=0) {
        if page!=0. {page} else {(r.int(MASK[3])-r.int(MASK[2])) as f32}
    } else {40.};
    let mut delta=Vec2::ZERO;
    delta[axis]=if DIR==0 || DIR==2 {-value} else {value};
    pan_pixels(e,h,delta)
}
fn zoom_apply(e:&mut NativeEngine,h:Handle,delta:Vec2,step:bool,cursor:Option<Vec2>)->Rna<&'static str> {
    let r=e.value(h)?;
    let mut rect=PATHS.map(|p|r.float(p));
    let lock=r.int("v2d.keepzoom");
    let offset=r.int("v2d.keepofs");
    for axis in 0..2 {
        if lock&LOCK_ZOOM[axis]!=0 {continue;}
        let span=&mut rect[axis*2..axis*2+2];
        let d=if step {
            let f=delta[axis]; let size=span[1]-span[0];
            if delta.x<0. {size*f/(1.+2.*f)} else {size*f}
        } else {delta[axis]};
        let keep=r.int("v2d.flag") & (1<<12)==0 || !step;
        if offset&LOCK_OFS[axis]!=0 && keep {span[1]-=2.*d;}
        else if step && offset&KEEP_OFS[axis]!=0 && keep {
            if r.int("v2d.align")&ALIGN_NO_POS[axis]!=0 {span[0]+=2.*d;} else {span[1]-=2.*d;}
        } else {
            let translation=cursor.map_or(0.,|cursor|{
                let lo=r.int(MASK[axis*2]) as f32;
                let hi=r.int(MASK[axis*2+1]) as f32;
                let fraction=(cursor[axis]-lo)/(hi-lo).max(1.);
                (2.*fraction-1.)*d
            });
            span[0]+=translation+d;
            span[1]+=translation-d;
        }
    }
    set(e,h,rect)
}
fn amount(k:&Map<String,Value>,name:&str,default:f32)->Rna<f32> {number(k,name,default.into(),f32::MIN.into(),f32::MAX.into())}
pub(super) fn zoom(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let h=handle(t)?;
    let mut delta=drag(t).unwrap_or_default();
    if delta != Vec2::ZERO {
        let r=e.value(h)?;
        let [x0,x1,y0,y1]=PATHS.map(|p|r.float(p));
        delta*=Vec2::new(x1-x0,y1-y0)/pixel_size(r);
    }
    let event=t.member_value("event");
    let zoom_to_mouse=event.and_then(|v|v.get("zoom_to_mouse")).and_then(Value::as_bool).unwrap_or(false);
    let cursor=if zoom_to_mouse&&operator_bool(k,"use_cursor_init",true)? {event_point(t,false)}else{None};
    let scale=event.and_then(|v|v.get("ui_scale")).and_then(Value::as_f64)
        .filter(|v|*v>0.&&*v<=f64::from(f32::MAX)).map_or(1.,|v|v as f32);
    zoom_apply(e,h,Vec2::new(amount(k,"deltax",delta.x)?,amount(k,"deltay",delta.y)?)/scale,false,cursor)
}
pub(super) fn zoom_step<const IN:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let h=handle(t)?;
    let default=if IN {0.0375} else {-0.0375};
    let seq=t.area_space(e).is_some_and(|(n,_)|n==8) && e.value(h)?.int("regiontype")==0;
    zoom_apply(e,h,Vec2::new(amount(k,"zoomfacx",default)?,if seq {0.} else {amount(k,"zoomfacy",default)?}),true,None)
}
pub(super) fn zoom_border(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let h=handle(t)?;
    let region=e.value(h)?;
    let mut rect=PATHS.map(|p|region.float(p));
    let mask=MASK.map(|p|region.int(p) as f32);
    let pixels=[operator_int(k,"xmin",0)?,operator_int(k,"xmax",0)?,operator_int(k,"ymin",0)?,operator_int(k,"ymax",0)?];
    let zoom_out=operator_bool(k,"zoom_out",false)?;
    for axis in 0..2 {
        if region.int("v2d.keepzoom")&LOCK_ZOOM[axis]!=0 {continue;}
        let i=axis*2;
        let width=rect[i+1]-rect[i];
        let fac=width/(mask[i+1]-mask[i]).max(1.);
        let bounds=[pixels[i],pixels[i+1]].map(|p|rect[i]+(p as f32-mask[i])*fac);
        if !zoom_out {rect[i]=bounds[0];rect[i+1]=bounds[1];}
        else if (bounds[1]-bounds[0]).abs()>=f32::MIN_POSITIVE {
            let center=(rect[i]+rect[i+1])*0.5;
            let span=width*width/(bounds[1]-bounds[0]);
            rect[i]=center-span;rect[i+1]=center+span;
        }
    }
    set(e,h,rect)
}
pub(super) fn reset(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let h=handle(t)?;
    let r=e.value(h)?;
    let mut rect=PATHS.map(|p|r.float(p));
    let mask=MASK.map(|p|r.int(p));
    for axis in 0..2 {
        let i=2*axis;
        let span=(mask[i+1]-mask[i]+1) as f32;
        match r.int("v2d.align") & (ALIGN_NO_POS[axis]|ALIGN_NO_NEG[axis]) {
            flag if flag==ALIGN_NO_POS[axis]=>{rect[i]=-span;rect[i+1]=0.;}
            flag if flag==ALIGN_NO_NEG[axis]=>{rect[i]=0.;rect[i+1]=span;}
            _=>rect[i+1]=rect[i]+span,
        }
    }
    set(e,h,rect)
}
