use super::*;
use ba_core::dom::PaintCurveRow;
use glam::Vec2;

pub(super) fn poll(e: &NativeEngine,t: &Targets, _: &str) -> bool {
    if super::super::viewport::region_data(e, t).is_some()
        && !t.active(e).and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("mode")&4110!=0 || v.int("mode")&16!=0)
    { return false; }
    if t.area_space(e).is_some_and(|(ty,h)|ty==6 && e.value(h).is_ok_and(|v|v.int("mode")!=1)) { return false; }
    brush::brush(e,t).ok().flatten().and_then(|h|e.value(h).ok()).is_some_and(|v|v.int("stroke_method")==6)
}

pub(super) fn event_drag(t: &Targets) -> Option<(Vec2,Vec2)> {
    let event=t.member_value("event")?;
    let xy=|key:&str|event.get(key)?.as_i64().map(|v|v as f32);
    let start=Vec2::new(xy("mouse_region_x")?,xy("mouse_region_y")?);
    let end=Vec2::new(xy("end_mouse_region_x").unwrap_or(start.x),xy("end_mouse_region_y").unwrap_or(start.y));
    Some((start,end))
}

pub(super) fn location(k: &Keywords,t:&Targets) -> Rna<Option<Vec2>> {
    let Some(a)=k.get("location") else { return Ok(event_drag(t).map(|(start,_)|start)); };
    let a=a.as_array().filter(|a|a.len()==2).ok_or_else(||ShimError::rna_type("'location' expects two integers"))?;
    let int=|i:usize|a[i].as_i64().map(|v|v.clamp(0,i64::from(i16::MAX)) as f32).ok_or_else(||ShimError::rna_type("'location' expects two integers"));
    Ok(Some(Vec2::new(int(0)?,int(1)?)))
}

fn clamp_index(i:usize,count:usize)->usize { if i!=0 || count==1 { i+1 } else {0} }

fn closest(points:&[PaintCurveRow], p:Vec2, align:bool)->Option<(usize,usize)> {
    let mut best=40.;
    let mut result=None;
    for (i, row) in points.iter().enumerate() {
        let distance=row.1.map(|[x,y,_]|{
            let diff=(Vec2::new(x,y)-p).abs();
            diff.x+diff.y
        });
        for h in [1,0,2] {
            if distance[h]<best {
                best=distance[h];
                let h=if align && h==1 { if distance[0]<distance[2]{0}else{2} } else {h};
                result=Some((i,h));
            }
        }
    }
    result
}

fn active_brush(e:&NativeEngine,t:&Targets) -> Rna<Handle> {
    brush::brush(e,t)?.ok_or_else(||ShimError::missing("no active paint curve brush"))
}

pub(super) fn new(e:&mut NativeEngine,_:&Keywords,t:&Targets,_:&mut Vec<String>) -> Status {
    e.paint_curve_new(active_brush(e,t)?)?;
    Ok("FINISHED")
}

pub(super) fn add(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>) -> Status {
    let Some(p)=location(k,t)? else {return Ok("CANCELLED");};
    let b=active_brush(e,t)?;
    e.paint_curve_edit(b,true,true,|points,index|{
        let i=*index;
        for p in points.iter_mut() { p.2=[0;3]; }
        *index=clamp_index(i,points.len()+1);
        let selected=if *index==0{0}else{2};
        let mut flags=[0;3];
        flags[selected]=1;
        let mut types=[0;2];
        types[usize::from(selected==2)]=3;
        points.insert(i,(None,[[p.x,p.y,0.];3],flags,types));
        true
    })?;
    Ok("FINISHED")
}

pub(super) fn delete(e:&mut NativeEngine,_:&Keywords,t:&Targets,_:&mut Vec<String>) -> Status {
    let b=active_brush(e,t)?;
    let ok=e.paint_curve_edit(b,false,true,|points,index|{
        if points.is_empty() {return false;}
        let mut input=0;
        let mut output=0;
        let mut next=*index;
        let deleted=points.iter().filter(|p|p.2.iter().any(|&f|f&1!=0)).count();
        let length=points.len();
        points.retain(|p|{
            input+=1;
            let del=p.2.iter().any(|&f|f&1!=0);
            if input==*index { next=if del{output}else{clamp_index(output,length)}; }
            if !del { output+=1; }
            !del
        });
        *index=next.min(length-deleted);
        true
    })?;
    Ok(if ok{"FINISHED"}else{"CANCELLED"})
}

pub(super) fn select(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>) -> Status {
    let Some(p)=location(k,t)? else {return Ok("CANCELLED");};
    let toggle=operator_bool(k,"toggle",false)?;
    let extend=operator_bool(k,"extend",false)?;
    let b=active_brush(e,t)?;
    let ok=e.paint_curve_edit(b,false,false,|points,index|{
        if toggle {
            let select=u8::from(!points.iter().any(|p|p.2.iter().any(|&f|f&1!=0)));
            for p in points { p.2=[select;3]; }
        } else {
            let Some((i,h))=closest(points,p,false) else {return false;};
            *index=clamp_index(i,points.len());
            if extend { points[i].2[h]^=1; }
            else {
                for p in points.iter_mut() { p.2=[0;3]; }
                points[i].2[h]=1;
            }
        }
        true
    })?;
    Ok(if ok{"FINISHED"}else{"CANCELLED"})
}

fn do_slide(e:&mut NativeEngine,k:&Keywords,t:&Targets,defaults:[bool;2])->Status {
    let Some((start,end))=event_drag(t) else {return Ok("CANCELLED");};
    let align=operator_bool(k,"align",defaults[0])?;
    let select=operator_bool(k,"select",defaults[1])?;
    let b=active_brush(e,t)?;
    let ok=e.paint_curve_edit(b,false,true,|points,index|{
        let xy=if select { closest(points,start,align) } else {
            points.iter().enumerate().find_map(|(i,p)|{
                let f=p.2.map(|v|v&1!=0);
                f.iter().any(|&s|s).then_some((i,if f[0]==f[2]{if i==0{0}else{2}}else if f[0]{0}else{2}))
            })
        };
        let Some((i,h))=xy else {return false;};
        for p in points.iter_mut() { p.2=[0;3]; }
        *index=clamp_index(i,points.len());
        let p=&mut points[i];
        p.2[h]=1;
        let d=end-start;
        if h==1 {
            for v in &mut p.1 {v[0]+=d.x;v[1]+=d.y;}
        } else {
            p.1[h][0]+=d.x;p.1[h][1]+=d.y;
            if align {
                p.1[2-h][0]=2.*p.1[1][0]-p.1[h][0];
                p.1[2-h][1]=2.*p.1[1][1]-p.1[h][1];
            }
        }
        true
    })?;
    Ok(if ok{"FINISHED"}else{"PASS_THROUGH"})
}

pub(super) fn slide(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>) -> Status {
    do_slide(e,k,t,[false,true])
}

pub(super) fn cursor(e:&mut NativeEngine,_:&Keywords,t:&Targets,w:&mut Vec<String>)->Status {
    if !t.invoked(){return Ok("PASS_THROUGH");}
    let Some((mouse,_))=event_drag(t) else{return Ok("PASS_THROUGH");};
    if let Some(space)=super::super::uv_image::space(e,t) {
        let (view,origin,step)=uv_sculpt::view_coordinates(e,t)?;
        e.image_editor_place_cursor(space,(view+(mouse-origin)*step).to_array())?;
    } else {
        let op=super::super::extension("view3d.cursor3d").ok_or_else(||ShimError::missing("view3d cursor operator"))?;
        (op.run)(e,&Keywords::new(),t,w)?;
    }
    Ok("FINISHED")
}

pub(super) fn draw(run:&mut Run<'_>,_:&Keywords,t:&Targets,w:&mut Vec<String>)->Status {
    let e=&mut *run.engine;
    let brush=active_brush(e,t)?;
    let image=super::super::uv_image::space(e,t);
    let slot=brush::paint_slot(e,t);
    let b=e.value(brush)?;
    let scene=e.value(t.scene(e)?)?;
    let settings=scene.follow("toolsettings");
    let unified=settings.and_then(|s|if slot=="imapaint" {s.field("imapaint.paint.unified_paint_settings")}
        else{s.follow(slot)?.field("paint.unified_paint_settings")});
    let flags=b.int("unified_paint_flags");
    let diameter=if flags&1!=0 {unified.map_or(b.int("size"),|u|u.int("size"))}else{b.int("size")};
    let zoom=image.and_then(|h|e.value(h).ok()).map_or(1.,|v|v.float("zoom").max(f32::EPSILON));
    let spacing=(diameter as f32*b.int("spacing") as f32*zoom/100.).max(zoom);
    let Some(pc)=b.follow("paint_curve") else{return Ok("FINISHED");};
    let bezier:Vec<_>=pc.array("points").take(pc.int("tot_points").max(0) as usize).map(|p| {
        let v=p.floats::<9>("bez.vec");
        [Vec2::new(v[0],v[1]),Vec2::new(v[3],v[4]),Vec2::new(v[6],v[7])]
    }).collect();
    let n=bezier.len().saturating_sub(1);
    let polyline=bezier.windows(2).enumerate().flat_map(|(i,p)| {
        let [a,b,c,d]=[p[0][1],p[0][2],p[1][0],p[1][1]];
        (0..40+usize::from(i+1==n)).map(move|j| {
            let f=j as f32/40.;
            a.lerp(b,f).lerp(b.lerp(c,f),f).lerp(b.lerp(c,f).lerp(c.lerp(d,f),f),f)
        })
    });
    let mut samples=Vec::new();
    ba_sculpt::spaced_polyline(polyline,spacing,|p|samples.push(p));
    if samples.is_empty(){return Ok("FINISHED");}
    if slot=="curves_sculpt" {
        let dabs:Vec<_>=samples.into_iter().map(|mouse|curves_stroke::Dab{mouse,pressure:1.}).collect();
        return curves_stroke::replay(e,t,&dabs,false,false,w);
    }
    let props=Keywords::from_iter([
        ("stroke".into(),Value::Array(samples.iter().enumerate().map(|(i,p)|json!({
            "mouse":p.to_array(),"mouse_event":p.to_array(),"pressure":1.,"is_start":i==0,
        })).collect())),
        ("override_location".into(),json!(true)),
    ]);
    match slot {
        "wpaint"|"sculpt"=>{
            let key=if slot=="sculpt" {"sculpt.brush_stroke"} else {"paint.weight_paint"};
            let op=super::super::extension(key).ok_or_else(||ShimError::missing(key))?;
            (op.run)(e,&props,t,w)
        }
        "vpaint"=>color_paint::run(e,&props,t,w),
        "imapaint"=>image_paint::run(run,&props,t,w),
        _=>Ok("PASS_THROUGH"),
    }
}

pub(super) fn add_slide(e:&mut NativeEngine,k:&Keywords,t:&Targets,w:&mut Vec<String>) -> Status {
    if event_drag(t).is_none(){return Ok("CANCELLED");}
    let empty=Keywords::new();
    let nested=|key|k.get(key).map(|v|v.as_object().ok_or_else(||ShimError::rna_type(format!("'{key}' expects a property group")))).transpose().map(|v|v.unwrap_or(&empty));
    let add_props=nested("PAINTCURVE_OT_add_point")?;
    let slide_props=nested("PAINTCURVE_OT_slide")?;
    if add(e,add_props,t,w)?!="FINISHED"{return Ok("CANCELLED");}
    do_slide(e,slide_props,t,[true,false])
}
