use super::*;
#[path = "depth.rs"]
pub(super) mod depth;

pub(super) fn draw_poll(e: &NativeEngine,t: &Targets,mode: &str) -> bool {
    mode=="PAINT_GREASE_PENCIL" && editable(e,t,mode) && settings(e,t).is_ok_and(|s|s.ptr("gp_paint")!=0)
}
pub(super) fn view(e: &NativeEngine,t: &Targets) -> Rna<View> {
    View::from_context(e,t)
}
pub(super) fn texture_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    editable(e,t,mode) && super::super::viewport::region_data(e,t).is_some()
}
pub(super) fn texture_gradient(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Reports)->Rna<&'static str> {
    let coord=|x,y|Ok(glam::Vec2::new(operator_int(k,x,0)? as f32,operator_int(k,y,0)? as f32));
    let start:Rna<_>=coord("xstart","ystart");
    let end:Rna<_>=coord("xend","yend");
    let (mut start,mut end)=(start?,end?);
    if t.invoked() && !k.contains_key("xend") && !k.contains_key("yend") {
        let Some(event)=t.member_value("event") else{return Ok(CANCELLED);};
        let coord=|row:&Value,x,y| {
            let int=|key|row.get(key).and_then(Value::as_f64).filter(|n|n.is_finite()).map(|n|n as i32 as f32);
            Some(glam::Vec2::new(int(x)?,int(y)?))
        };
        let Some(origin)=coord(event,"mouse_region_x","mouse_region_y") else{return Ok(CANCELLED);};
        let mut target=coord(event,"end_mouse_region_x","end_mouse_region_y");
        if let Some(path)=event.get("path").and_then(Value::as_array) {
            for sample in path {
                match sample.get("action").and_then(Value::as_str) {
                    Some("CANCEL"|"ESC"|"RIGHTMOUSE")=>return Ok(CANCELLED),
                    Some("CONFIRM"|"LEFTMOUSE_RELEASE")=>{
                        target=coord(sample,"x","y").or(target).or(Some(origin));
                        break;
                    }
                    _=>if let Some(p)=coord(sample,"x","y") {target=Some(p);},
                }
            }
        }
        let Some(target)=target else{return Ok("RUNNING_MODAL");};
        (start,end)=(origin,target);
    }
    let (object,data)=active(e,t)?;
    let view=view(e,t)?;
    e.gp_texture_gradient(object,data,t.scene(e)?,view.inverse_perspective,view.size,start,end)?;
    Ok(FINISHED)
}
pub(super) fn weight_sample(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=t.member_value("event") else {return Ok(CANCELLED);};
    let (object,data)=active(e,t)?;
    let brush=brush(e,t,"gp_weightpaint").ok_or_else(||ShimError::missing("active Grease Pencil weight brush"))?;
    let coordinate=|key|event.get(key).and_then(Value::as_f64).filter(|n|n.is_finite())
        .map(|n|n as i32 as f32).ok_or_else(||ShimError::value(format!("event.{key} must be a finite number")));
    let mouse=glam::Vec2::new(coordinate("mouse_region_x")?,coordinate("mouse_region_y")?);
    let view=view(e,t)?;
    Ok(status(e.gp_sample_weight(object,data,t.scene(e)?,brush,mouse,|p|view.project(p))?))
}
fn box_bounds(k: &Kw) -> Rna<[i32;4]> {
    Ok([operator_int(k,"xmin",0)?,operator_int(k,"ymin",0)?,operator_int(k,"xmax",0)?,operator_int(k,"ymax",0)?])
}
pub(super) fn path(k: &Kw) -> Rna<Vec<[i32;2]>> {
    let Some(path) = k.get("path") else { return Ok(Vec::new()); };
    path.as_array().ok_or_else(||ShimError::rna_type("path must be a collection"))?.iter().map(|x| {
        let [x,y] = point(x.get("loc"))?;
        Ok([x as i32,y as i32])
    }).collect()
}
pub(super) fn point(v: Option<&Value>) -> Rna<[f32;2]> {
    let v = v.and_then(Value::as_array).filter(|v|v.len()==2).ok_or_else(|| ShimError::rna_type("expected a 2D stroke position"))?;
    let scalar = |i: usize| v[i].as_f64().map(|n|n as f32).filter(|n|n.is_finite()).ok_or_else(|| ShimError::rna_type("stroke coordinates must be finite numbers"));
    Ok([scalar(0)?,scalar(1)?])
}
pub(super) fn lasso(path: &[[i32;2]],[x,y]: [i32;2]) -> bool {
    let (x,y)=(i64::from(x),i64::from(y));
    let mut inside=false;
    for (&[a,b],&[c,d]) in path.iter().zip(path.iter().cycle().skip(1)) {
        let (a,b,c,d)=(a as i64,b as i64,c as i64,d as i64);
        if (b>y)!=(d>y) && x < (((c-a) as i128 * (y-b) as i128)/(d-b) as i128) as i64+a { inside=!inside; }
    }
    inside
}
pub(super) fn erase<const LASSO: bool>(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let polygon = if LASSO { path(k)? } else { Vec::new() };
    let [l,b,r,u] = if LASSO {
        if polygon.is_empty() { return Ok(FINISHED); }
        polygon.iter().fold([i32::MAX,i32::MAX,i32::MIN,i32::MIN],|[l,b,r,u],&[x,y]|[l.min(x),b.min(y),r.max(x),u.max(y)])
    } else {
        let bounds=box_bounds(k)?;
        if bounds[0]>=bounds[2] || bounds[1]>=bounds[3] { return Ok(FINISHED); }
        bounds
    };
    let view=view(e,t)?;
    let (object,data)=active(e,t)?;
    e.gp_erase_region(object,data,t.scene(e)?,|p| {
        let Some(p)=view.project(p) else { return false; };
        let [x,y]=p.to_array().map(|n|n as i32);
        x>=l && x<=r && y>=b && y<=u && (!LASSO || lasso(&polygon,[x,y]))
    })?;
    Ok(FINISHED)
}
