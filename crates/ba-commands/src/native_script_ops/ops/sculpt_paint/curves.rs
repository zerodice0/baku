use super::*;
use super::super::blender_random::{self, BlenderRandom};
use glam::{Vec2,Vec3};

fn curves(e:&NativeEngine,object:Handle)->Option<Handle>{
    e.ptr(object,"data").ok().flatten().filter(|&h|e.value(h).is_ok_and(|v|v.ty()=="Curves"))
}

pub(super) fn poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).and_then(|h|curves(e,h)).is_some()
}

pub(super) fn random(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let mut rng=BlenderRandom::new(blender_random::seed(k)?);
    let partial=operator_bool(k,"partial",false)?;
    let constant=operator_bool(k,"constant_per_curve",true)?;
    let probability=number(k,"probability",0.5,0.,1.)?;
    let minimum=number(k,"min",0.,0.,1.)?;
    let mut factor=||{
        let v=rng.probability();
        if partial { v*(1.-minimum)+minimum } else { f32::from(u8::from(v<=probability)) }
    };
    let mut seen=std::collections::HashSet::new();
    for ob in t.active(e).into_iter().chain(t.selected(e)?) {
        if !e.value(ob).is_ok_and(|v|matches!(v.int("mode"),1|4096)) {continue;}
        let Some(h)=curves(e,ob) else{continue;};
        if !e.value(h).is_ok_and(|v|v.ptr("id.lib")==0) || !seen.insert(h) {continue;}
        let (per_curve,mut selection)=e.sculpt_curves_selection(h)?;
        if !selection.iter().any(|&v|v!=0.) { selection.fill(1.); }
        if per_curve || !constant {
            for v in &mut selection { *v*=factor(); }
        } else {
            for w in e.api_curves_offsets(h)?.windows(2) {
                let f=factor();
                for v in &mut selection[w[0]..w[1]] { *v*=f; }
            }
        }
        e.curves_attribute_set_floats(h,".selection",if per_curve{"CURVE"}else{"POINT"},1,&selection)?;
    }
    Ok("FINISHED")
}

pub(super) fn min_distance_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).and_then(|ob|curves(e,ob)).and_then(|data|e.value(data).ok())
        .and_then(|v|v.follow("surface")).is_some_and(|v|v.int("type")==1)
        && t.member("brush").or_else(||e.paint_context_brush(t.scene(e).ok()?,"curves_sculpt").ok().flatten())
            .is_some_and(|h|e.value(h).is_ok_and(|b|b.int("curves_sculpt_brush_type")==9))
}

pub(super) fn min_distance(e:&mut NativeEngine,_:&Keywords,t:&Targets,w:&mut Vec<String>)->Status {
    if !t.invoked(){return Ok("PASS_THROUGH");}
    let Some((start,end))=paint_curve::event_drag(t) else{return Ok("CANCELLED");};
    let object=t.active(e).ok_or_else(||ShimError::missing("no active Curves"))?;
    let data=curves(e,object).ok_or_else(||ShimError::missing("no Curves data"))?;
    let surface=e.ptr(data,"surface")?.ok_or_else(||ShimError::missing("no Curves surface"))?;
    if !curves_stroke::surface_hit(e,t,object,surface,start,w)? {
        w.push("Cursor must be over the surface mesh".into());
        return Ok("CANCELLED");
    }
    let brush=t.member("brush").or(e.paint_context_brush(t.scene(e)?,"curves_sculpt")?)
        .ok_or_else(||ShimError::missing("no density brush"))?;
    let b=e.value(brush)?;
    let initial=b.follow("curves_sculpt_settings").ok_or_else(||ShimError::missing("no Curves brush settings"))?
        .float("minimum_distance");
    let initial=if initial<=0.{0.01}else{initial};
    let event=t.member_value("event");
    let cancel=event.and_then(|p|p.get("cancel")).and_then(Value::as_bool).unwrap_or(false);
    let ui=event.and_then(|p|p.get("ui_unit_x")).and_then(Value::as_f64).filter(|v|v.is_finite() && *v>0.).unwrap_or(20.);
    let moved=end!=start || event.and_then(|p|p.get("path")).and_then(Value::as_array)
        .is_some_and(|path|path.iter().any(|p|p.get("type").and_then(Value::as_str)==Some("MOUSEMOVE")));
    if cancel || moved {
        let factor=if cancel{1.}else{((end.x-start.x)/(ui as f32*10.)).exp2()};
        e.paint_set_curves_minimum_distance(brush,initial*factor,!cancel)?;
    }else{
        e.paint_set_brush_unsaved(brush,true)?;
    }
    Ok(if cancel{"CANCELLED"}else{"FINISHED"})
}

pub(super) fn grow(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    // Blender registers no exec callback for this modal operator.
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some((start,end))=paint_curve::event_drag(t) else{return Ok("CANCELLED");};
    let _=number(k,"distance",0.1,f32::MIN.into(),f32::MAX.into())?;
    let ob=t.active(e).ok_or_else(||ShimError::missing("no active Curves object"))?;
    let h=curves(e,ob).ok_or_else(||ShimError::missing("no active Curves data"))?;
    let view=gesture::View::from_context(e,t,ob)?;
    let xyz=e.curves_attribute_get_floats(h,"position",3)?;
    let positions=xyz.as_chunks::<3>().0;
    let (per_curve,selection)=e.sculpt_curves_selection(h)?;
    let offsets=if per_curve{e.api_curves_offsets(h)?}else{Vec::new()};
    let mut selected=vec![false;positions.len()];
    if per_curve {
        for (w,&v) in offsets.windows(2).zip(&selection){selected[w[0]..w[1]].fill(v!=0.);}
    } else {
        for (out,&v) in selected.iter_mut().zip(&selection){*out=v!=0.;}
    }
    let pixel_scale=positions.iter().zip(&selected).filter_map(|(&v,&on)|{
        if !on {return None;}
        let p=Vec3::from(v);
        let clip=view.screen(p);
        if clip.w<=f32::EPSILON {return None;}
        let screen=view.pixel(clip);
        if screen.cmplt(Vec2::ZERO).any() || screen.cmpgt(view.size).any() {return None;}
        let offset=view.win_to_world(screen+Vec2::X,view.world.transform_point3(p));
        Some((view.world_to_local.transform_point3(offset)-p).length())
    }).fold(f32::MAX,f32::min);
    let distance=(end.x-start.x)*pixel_scale;
    let changed=ba_sculpt::grow_point_selection(positions,&selected,distance);
    let grown=if per_curve {
        offsets.windows(2).map(|w|f32::from(u8::from(changed[w[0]..w[1]].contains(&true)))).collect::<Vec<_>>()
    } else { changed.into_iter().map(|v|f32::from(u8::from(v))).collect() };
    e.curves_attribute_set_floats(h,".selection",if per_curve{"CURVE"}else{"POINT"},1,&grown)?;
    Ok("FINISHED")
}
