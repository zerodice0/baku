use super::*;
use super::brush_input::Curve;
use ba_blend::grease_pencil as gp;
use std::f32::consts::{FRAC_PI_2,TAU};

pub(super) fn poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    object(e,t,mode) && settings(e,t).is_ok_and(|s|s.ptr("gp_paint")!=0) && t.area.is_none_or(|a|e.value(a).is_ok_and(|v|v.int("spacetype")==1))
}

pub(super) fn interpolate<const SEQ:bool>(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Reports)->Rna<&'static str>{
    if !SEQ && !t.invoked(){return Ok("PASS_THROUGH");}
    let event=t.member_value("event");
    let number=|k:&Kw,name,default:f32|->Rna<f32>{
        match k.get(name){None=>Ok(default),Some(value)=>value.as_f64().map(|v|v as f32).filter(|x|x.is_finite()).ok_or_else(||ShimError::value(format!("{name} must be finite")))}
    };
    let current=frame(e,t)?;
    let (object,data)=active(e,t)?;
    let prior=if SEQ{None}else{e.gp_take_interpolation_preview(object,current)};
    let all=choice(k,"layers","ACTIVE",&["ACTIVE","ALL"])?=="ALL";
    let exclude=operator_bool(k,"exclude_breakdowns",false)?;
    let select=operator_bool(k,"use_selection",false)?;
    let flip=choice(k,"flip","AUTO",&["AUTO","NONE","FLIP"])?;
    let smooth=number(k,"smooth_factor",0.)?.clamp(0.,2.);
    let smooth_steps=operator_int(k,"smooth_steps",1)?.clamp(1,3) as usize;
    let step=operator_int(k,"step",1)?.clamp(1,1_048_574) as i64;
    let method=choice(k,"type","LINEAR",&["LINEAR","CUSTOM","SINE","QUAD","CUBIC","QUART","QUINT","EXPO","CIRC","BACK","BOUNCE","ELASTIC"])?;
    let easing=choice(k,"easing","AUTO",&["AUTO","EASE_IN","EASE_OUT","EASE_IN_OUT"])?;
    let back=number(k,"back",1.702)?;let amp=number(k,"amplitude",0.15)?;let period=number(k,"period",0.15)?;
    let custom=Curve::read(settings(e,t)?.follow("gp_interpolate.custom_ipo"));
    let shift=number(k,"shift",0.)?.clamp(-1.,1.);
    let active=active_layer(e,t).ok();
    let layers=if all{e.gp_nodes(data,None,gp::LAYER)?}else{active.into_iter().collect()};
    let mut intervals=Vec::new();
    for layer in layers {
        if !e.gp_layer_editable(layer)?{continue;}
        let mut lo=None;let mut hi=None;
        for f in gp::frames(e.value(layer)?).filter(|f|f.index>=0 && (!exclude || f.kind!=2)) {
            if f.number<=current {lo=Some(f.number);}else {hi=Some(f.number);break;}
        }
        if let Some((a,b))=lo.zip(hi){intervals.push((layer,a,b));}
    }
    if intervals.is_empty(){return Ok(if SEQ{FINISHED}else{CANCELLED});}
    let denominator=|a,b|((i64::from(b)-i64::from(a)) as f32).max(1.);
    let base=intervals.iter().find(|(l,_,_)|Some(*l)==active);
    let base=base.map_or(0.5,|&(_,a,b)|(i64::from(current)-i64::from(a)) as f32/(denominator(a,b)+1.));
    let direct=|row:&Value|row.get("factor").and_then(Value::as_f64).map(|v|v as f32).filter(|v|v.is_finite());
    let modal=event.and_then(direct);
    let mut factor=modal.or(prior).unwrap_or(base+shift).clamp(-1.,2.);
    let mut confirm=SEQ || modal.is_some();
    if !SEQ && let Some(event)=event {
        let mut width=None;
        let mut pointer=|x:f64|->Rna<f32>{
            let w=match width {Some(w)=>w,None=>{let w=gesture::view(e,t)?.size.x;width=Some(w);w}};
            Ok((x as f32/w).clamp(-1.,2.))
        };
        {
            let events=event.get("path").and_then(Value::as_array);
            let actions=(event.get("action").or_else(||event.get("type")).is_some()).then_some(event);
            for row in actions.into_iter().chain(events.into_iter().flatten()) {
                if let Some(x)=direct(row){factor=x.clamp(-1.,2.);}
                match row.get("action").or_else(||row.get("type")).and_then(Value::as_str){
                    Some("CANCEL"|"ESC"|"RIGHTMOUSE")=>return Ok(CANCELLED),
                    Some("CONFIRM"|"LEFTMOUSE_RELEASE"|"RET"|"NUMPAD_ENTER")=>{confirm=true;break;},
                    Some("INCREASE"|"WHEELUPMOUSE")=>factor=(factor+0.01).min(2.),
                    Some("DECREASE"|"WHEELDOWNMOUSE")=>factor=(factor-0.01).max(-1.),
                    Some("MOUSEMOVE"|"MOVE")|None=>if let Some(x)=row.get("mouse_region_x").or_else(||row.get("x")).and_then(Value::as_f64){factor=pointer(x)?;},
                    _=>(),
                }
            }
        }
        if let Some(x)=event.get("end_mouse_region_x").and_then(Value::as_f64){factor=pointer(x)?;confirm=true;}
    }
    let preview=(!confirm).then(||e.checkpoint());
    for (layer,a,b) in intervals {
        let frames=if SEQ {
            (i64::from(a)+step..i64::from(b)).step_by(step as usize).map(|frame|{
                let t=(frame-i64::from(a)) as f32/denominator(a,b);
                (frame as i32,ease(method,easing,t,[back,amp,period],&custom))
            }).collect::<Vec<_>>()
        }else{vec![(current,factor)]};
        e.gp_interpolate_strokes(layer,a,b,&frames,flip,select,smooth,smooth_steps,true)?;
    }
    if let Some(base)=preview {
        e.gp_set_interpolation_preview(base,object,current,factor)?;
        Ok("RUNNING_MODAL")
    }else{Ok(FINISHED)}
}

fn bounce(t:f32)->f32 {
    let (t,b)=if t<1./2.75{(t,0.)}else if t<2./2.75{(t-1.5/2.75,0.75)}else if t<2.5/2.75{(t-2.25/2.75,0.9375)}else{(t-2.625/2.75,0.984375)};
    7.5625*t*t+b
}
fn ease(method:&str,easing:&str,t:f32,[back,amplitude,period]:[f32;3],custom:&Curve)->f32{
    if t==0.||t==1.{return t;}
    if method=="CUSTOM"{return custom.value(t);}
    let blend=|x:f32|match method {
        "SINE"=>1.-(x*FRAC_PI_2).cos(),"QUAD"=>x*x,"CUBIC"=>x*x*x,"QUART"=>x.powi(4),"QUINT"=>x.powi(5),
        "EXPO"=>2f32.powf(10.*(x-1.)),"CIRC"=>1.-(1.-x*x).sqrt(),"BACK"=>x*x*((back+1.)*x-back),
        "BOUNCE"=>1.-bounce(1.-x),"ELASTIC"=>{
            let period=if period>0.{period}else{0.3};let amp=amplitude.max(1.);
            let shift=period/TAU*(1./amp).asin();
            -amp*2f32.powf(10.*(x-1.))*((x-1.-shift)*TAU/period).sin()
        },_=>x,
    };
    match easing {
        "EASE_OUT"=>1.-blend(1.-t),
        "EASE_IN_OUT"=>if t<0.5 {0.5*blend(t*2.)}else{1.-0.5*blend((1.-t)*2.)},
        "AUTO" if matches!(method,"BACK"|"ELASTIC"|"BOUNCE")=>1.-blend(1.-t),
        _=>blend(t),
    }
}
