use super::*;

pub(super) fn rename_channel(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    if !t.invoked(){return Ok(CANCELLED);}
    let Some(event)=t.member_value("event")else{return Ok(CANCELLED);};
    if let Some(at)=event_point(t,false){
        let timeline=e.value(region(e,t,Some(0))?)?;
        let low=f64::from(timeline.float("v2d.cur.ymin"));
        let high=f64::from(timeline.float("v2d.cur.ymax"));
        let mask=timeline.int("v2d.mask.ymin") as f64;
        let height=(timeline.int("v2d.mask.ymax") as f64-mask).max(1.);
        let index=(low+(at[1]-mask)*(high-low)/height) as i64;
        e.vse_begin_channel_rename(parent(e,t)?,index);
    }
    if let Some(name)=event.get("text").and_then(Value::as_str) {
        return Ok(if e.vse_finish_channel_rename(name)?{FINISHED}else{CANCELLED});
    }
    Ok(if event_point(t,false).is_some(){FINISHED}else{CANCELLED})
}

pub(super) fn sample(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,w:&mut Vec<String>)->Rna<&'static str>{
    if !t.invoked(){return Ok(CANCELLED);}
    let Some(at)=event_point(t,true).or_else(||event_point(t,false))else{return Ok("RUNNING_MODAL");};
    let size=operator_int(p,"size",1)?.clamp(1,128);
    let sc=scene(run.engine,t)?;
    let owner=parent(run.engine,t)?;
    let position=View::get(run.engine,t)?.to_view(at);
    let space=t.area_space(run.engine).and_then(|(_,h)|run.engine.value(h).ok());
    let channel=space.map_or(0,|v|v.int("chanshown"));
    let render_size=space.map_or(0,|v|v.int("render_size"));
    let max_channel=if channel>0{channel}else{i64::MAX};
    use crate::handlers::render::{file_scope, vse};
    let color = file_scope::with_confined_inputs(std::sync::Arc::clone(&run.jail), || {
        vse::preview_sample(run.engine, sc, owner.old(), position, size, max_channel, render_size, &|path| {
            file_scope::approved_input(path.to_path_buf()).map_err(anyhow::Error::msg)
        })
    }).map_err(files::err)?;
    if let Some(color)=color{w.push(format!("RGBA {:.6} {:.6} {:.6} {:.6}",color[0],color[1],color[2],color[3]));}
    Ok(if event_point(t,true).is_some(){CANCELLED}else{"RUNNING_MODAL"})
}

fn rect(e:&NativeEngine,h:Handle,prefix:&str)->Rna<[f32;4]>{
    let r=e.value(h)?;
    Ok(["xmin","xmax","ymin","ymax"].map(|x|r.float(&format!("{prefix}.{x}"))))
}
fn pad(e:&NativeEngine,r:Handle,mut b:[f32;4],sc:Handle)->Rna<[f32;4]>{
    let bottom=if e.value(sc)?.list("markers").next().is_some(){42.}else{14.};
    let top=23.;let height=e.value(r)?.int("winy") as f32;
    if height>top+bottom{let scale=(b[3]-b[2])/(height-top-bottom);b[2]-=bottom*scale;b[3]+=top*scale;}
    Ok(b)
}
pub(super) fn all(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let r=region(e,t,None)?;let sc=scene(e,t)?;
    let v=e.value(sc)?;
    let mut b=[v.int("r.sfra") as f32-1.,v.int("r.efra") as f32+1.,0.,8.];
    if let Ok(ed) = editor(e, t) {
        let p = e.vse_current_parent(ed)?;
        let parent = e.value(p)?;
        let rate = fps(v);
        if p != ed {
            let [l, r] = bounds(parent, rate);
            b[0] = l as f32 - 1.;
            b[1] = r as f32 + 1.;
        }
        for strip in parent.list("seqbase") {
            let [l, r] = bounds(strip, rate);
            b[0] = b[0].min(l as f32 - 1.);
            b[1] = b[1].max(r as f32 + 1.);
            b[3] = b[3].max(strip.int("channel") as f32 + 1.);
        }
    }
    let b = pad(e, r, b, sc)?;
    if rect(e, r, "v2d.cur")? != b {
        e.vse_set_view_rect(r, "v2d.cur", b)?;
    }
    Ok(FINISHED)
}
pub(super) fn frame(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let r=region(e,t,None)?;
    let mut b=rect(e,r,"v2d.cur")?;
    let c=e.value(scene(e,t)?)?.int("r.cfra") as f32;
    let half=(b[1]-b[0])*0.5;b[..2].copy_from_slice(&[c-half,c+half]);
    e.vse_set_view_rect(r,"v2d.cur",b)?;Ok(FINISHED)
}
pub(super) fn selected(run: &mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let e = &mut *run.engine;
    if preview(e,t,"")&&!preview_only(e,t){return Ok(CANCELLED);}
    let r=region(e,t,None)?;let sc=scene(e,t)?;
    let rows=strips(e,t)?;
    let mut selection=rows.iter().filter(|s|s.selected()).peekable();
    if selection.peek().is_none(){return Ok(CANCELLED);}
    let mut b=[f32::INFINITY,f32::NEG_INFINITY,f32::INFINITY,f32::NEG_INFINITY];
    for s in selection{
        let a=if preview_only(e,t){super::select::preview_rect(e,t,s,&run.jail)?.map(|x|x as f32)}
             else{[s.range[0] as f32,s.range[1] as f32,s.ch as f32,s.ch as f32+1.]};
        b=[b[0].min(a[0]),b[1].max(a[1]),b[2].min(a[2]),b[3].max(a[3])];
    }
    if !b[0].is_finite(){return Ok(CANCELLED);}
    if preview_only(e,t){for k in [0,2]{let d=(b[k+1]-b[k]).max(1.)*0.05;b[k]-=d;b[k+1]+=d;}}
    else{
        let x=fps(e.value(sc)?) as f32;b[0]-=x;b[1]+=x;
        b=pad(e,r,b,sc)?;
        let old=rect(e,r,"v2d.cur")?;
        if b[3]-b[2]<old[3]-old[2]{b[2]=old[2];b[3]=old[3];}
    }
    e.vse_set_view_rect(r,"v2d.cur",b)?;Ok(FINISHED)
}
pub(super) fn all_preview(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let r=region(e,t,None)?;
    e.vse_set_view_rect(r,"v2d.cur",rect(e,r,"v2d.tot")?)?;Ok(FINISHED)
}
pub(super) fn zoom(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let ratio=p.get("ratio").and_then(Value::as_f64).unwrap_or(1.) as f32;
    if !ratio.is_finite()||ratio<=0. {return Err(ShimError::range("ratio must be positive"));}
    let h=region(e,t,None)?;let r=e.value(h)?;let mut b=rect(e,h,"v2d.cur")?;
    for (k,d) in [(0,"x"),(2,"y")]{
        let n=(r.int(&format!("v2d.mask.{d}max"))-r.int(&format!("v2d.mask.{d}min"))+1).max(1) as f32;
        let c=(b[k]+b[k+1])*0.5;let x=(n/ratio+0.5).ceil()*0.5;
        b[k]=c-x;b[k+1]=c+x;
    }
    e.vse_set_view_rect(h,"v2d.cur",b)?;Ok(FINISHED)
}
pub(super) fn ghost(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let r=region(e,t,None)?;    let view=View::get(e,t)?;
    let b=if !p.contains_key("xmin")&&let (Some(a),Some(z))=(event_point(t,false),event_point(t,true)){
        let [x,y]=view.to_view(a);let [u,v]=view.to_view(z);[x.min(u),x.max(u),y.min(v),y.max(v)]
    }else{box_rect(view,p)?};
    let tot=rect(e,r,"v2d.tot")?;
    let dst=std::array::from_fn(|i|((b[i] as f32)/(tot[i|1]-tot[i&!1]).abs().max(f32::EPSILON)+0.5).clamp(0.,1.));
    e.vse_view_overlay(editor(e,t)?,dst)?;Ok(FINISHED)
}
pub(super) fn cursor(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let v=e.value(scene(e,t)?)?;
    let sp=t.area_space(e).ok_or_else(||ShimError::missing("sequencer space"))?.1;
    let at=if let Some(at)=p.get("location").and_then(vec2){at}else if let Some(event)=event_point(t,false){View::get(e,t)?.to_view(event)}else{[0.;2]};
    let aspect=(v.float("r.xasp")/v.float("r.yasp").max(f32::EPSILON)).max(f32::EPSILON);
    e.vse_view_cursor(sp,[at[0] as f32/(v.int("r.xsch").max(1) as f32*aspect),at[1] as f32/(v.int("r.ysch").max(1) as f32)])?;
    Ok("FINISHED|PASS_THROUGH")
}
