use super::*;
use glam::{Mat4, Vec2, Vec3};
use super::gesture::depth::{Depth,project_segment_depth};

pub(super) fn draw_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.region.is_some() && owner(e, t).is_some()
}

pub(super) fn draw(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Reports) -> Rna<&'static str> {
    let (area, space) = t.area_space(e).ok_or_else(|| ShimError::missing("annotation area"))?;
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("annotation region"))?)?;
    let o = owner(e, t).ok_or_else(|| ShimError::missing("annotation owner"))?;
    let scene = e.value(t.scene(e)?)?;
    let settings = scene.follow("toolsettings").ok_or_else(|| ShimError::missing("scene tool settings"))?;
    let mode = choice(k, "mode", "DRAW", &["DRAW", "DRAW_STRAIGHT", "DRAW_POLY", "ERASER"])?;
    let arrows = ["NONE", "ARROW", "ARROW_OPEN", "ARROW_OPEN_INVERTED", "DIAMOND"];
    let head = choice(k, "arrowstyle_start", "NONE", &arrows)?;
    let tail = choice(k, "arrowstyle_end", "NONE", &arrows)?;
    let samples = match k.get("stroke") {
        Some(Value::Array(samples)) => samples.as_slice(),
        None => &[],
        _ => return Err(ShimError::rna_type("stroke must be an OperatorStrokeElement array")),
    };
    if !t.invoked() && samples.is_empty() {return Ok(FINISHED);}
    let align = settings.int(if area == 1 { "annotate_v3d_align" } else { "gpencil_v2d_align" });
    let retain = settings.int("gpencil_flags") & 2 != 0;
    let number = scene.int("r.cfra") as i32;
    let size = Vec2::new(region.int("winx") as f32, region.int("winy") as f32);
    if size.min_element() <= 0. || !matches!(area, 1 | 6 | 8 | 16 | 20) { return Ok(CANCELLED); }
    if area == 8 && (region.int("regiontype") != 7 || e.value(space)?.int("mainb") != 1) { return Ok(CANCELLED); }
    let view=if area==1 && (align&1!=0 || mode=="ERASER") {Some(gesture::view(e,t)?)} else {None};
    let mut screen=(Vec2::ZERO,size);
    if area==1 && let Some(rv)=region.follow("regiondata").filter(|rv|rv.int("persp")==2) {
        let v=e.value(space)?;
        if let Some(cam)=v.follow("camera").and_then(|ob|ob.follow("data")) {
            let ratio=scene.int("r.ysch") as f32*scene.float("r.yasp")/
                (scene.int("r.xsch") as f32*scene.float("r.xasp"));
            if ratio.is_finite() && ratio>0. {
                let x=size.x.min(size.y/ratio);
                let frame=Vec2::new(x,x*ratio);
                let viewfac=if cam.int("sensor_fit")==2 || cam.int("sensor_fit")==0 && ratio>1. {frame.y}else{frame.x};
                let zoom=(std::f32::consts::SQRT_2+rv.float("camzoom")/50.).powi(2)*0.25;
                let offset=2.*zoom*size*Vec2::new(rv.float("camdx"),rv.float("camdy"))
                    +viewfac*zoom*Vec2::new(cam.float("shiftx"),cam.float("shifty"));
                let span=frame*zoom;
                screen=(size*0.5-offset-span*0.5,span);
            }
        }
    }
    let cursor = Vec3::from_array(scene.floats("cursor.location"));
    let (inverse,depth) = view.map_or((Mat4::IDENTITY,0.),|v| {
        let clip=v.perspective*cursor.extend(1.);
        (v.inverse_perspective,if clip.w==0. { f32::NAN } else { clip.z/clip.w })
    });
    let pair = |path: &str| -> (Vec2,Vec2) {
        let field=|n:&str|format!("v2d.{path}.{n}");
        let scalar=|n:&str|if path=="mask" { region.int(&field(n)) as f32 } else { region.float(&field(n)) };
        (Vec2::new(scalar("xmin"),scalar("ymin")),Vec2::new(scalar("xmax"),scalar("ymax")))
    };
    let (mask_lo,mask_hi)=pair("mask");
    let (cur_lo,cur_hi)=pair("cur");
    let (mask_span,cur_span)=(mask_hi-mask_lo,cur_hi-cur_lo);
    let canvas=if area==20 {
        let v=e.value(space)?;
        let matrix=Mat4::from_cols_array(&v.floats("unistabmat"));
        let mut inverse=if matrix.determinant()==0. {Mat4::IDENTITY}else{matrix.inverse()};
        if v.int("gpencil_src")!=0 {
            let clip=t.member("movieclip").or_else(||e.ptr(space,"clip").ok().flatten()).ok_or_else(||ShimError::missing("movie clip"))?;
            let clip=e.value(clip)?;
            let track=e.value(o)?;
            let marker_frame=v.int("user.framenr")-clip.int("start_frame")+1;
            let Some(markers)=track.follow("markers") else {return Ok(CANCELLED);};
            let (mut left,mut right)=(0,track.int("markersnr"));
            if right==0 {return Ok(CANCELLED);}
            let count=right;
            while left<right {
                let j=(left+right)/2;
                let p=markers.at(j as usize).ok_or_else(||ShimError::value("truncated tracking markers"))?;
                match p.int("framenr").cmp(&marker_frame) {
                    std::cmp::Ordering::Less=>left=j+1,
                    std::cmp::Ordering::Greater=>right=j-1,
                    std::cmp::Ordering::Equal=>{right=j;break;},
                }
            }
            let [x,y]=markers.at(right.clamp(0,count-1) as usize).ok_or_else(||ShimError::value("invalid tracking marker"))?.floats("pos");
            inverse.w_axis.x-=x;
            inverse.w_axis.y-=y;
        }
        inverse
    } else { Mat4::IDENTITY };
    let to_canvas=canvas;
    let canvas=to_canvas.inverse();
    let flag=if align & 1 == 0 { 0 } else if area == 1 { 1 } else { 2 };
    if flag == 2 && (mask_span.min_element()<=0. || cur_span.min_element()<=0.) {
        return Err(ShimError::missing("annotation canvas bounds"));
    }
    let to_position=|p:Vec2|match flag {
        1 if depth.is_finite()=>inverse.project_point3((p/size*2.-Vec2::ONE).extend(depth)),
        1=>Vec3::ZERO,
        2=>to_canvas.transform_point3((cur_lo+cur_span*((p-mask_lo)/mask_span)).extend(0.)),
        _=>((p-screen.0)/screen.1*100.).extend(0.),
    };
    // The RNA EXEC path constrains its input to whole pixels. A live stroke's
    // input, including points inserted between real motion events, is fractional.
    let live=t.member_value("event").and_then(|e|e["annotation_live"].as_bool()).unwrap_or(false);
    let mut segments=vec![Vec::new()];
    for sample in samples {
        let Some(sample)=sample.as_object() else { return Err(ShimError::rna_type("invalid annotation stroke element")); };
        let xy=match sample.get("mouse") {
            None=>Vec2::ZERO,
            Some(v)=>{
                let v=v.as_array().filter(|v|v.len()==2).ok_or_else(||ShimError::rna_type("mouse must be a pair"))?;
                let [x,y]=[number_value(&v[0],"mouse")?,number_value(&v[1],"mouse")?];
                if live {Vec2::new(x,y)} else {Vec2::new(x as i32 as f32,y as i32 as f32)}
            }
        };
        let pressure=sample.get("pressure").map(|v|number_value(v,"pressure")).transpose()?.unwrap_or(0.).clamp(0.,1.);
        let time=sample.get("time").map(|v|number_value(v,"time")).transpose()?.unwrap_or(0.);
        if operator_bool(sample,"is_start",false)? && segments.last().is_some_and(|s|!s.is_empty()) {
            segments.push(Vec::new());
        }
        segments.last_mut().unwrap().push((xy,pressure,time));
    }
    if mode=="ERASER" {
        let events:Vec<_>=segments.into_iter().flatten().map(|(p,_,_)|p).collect();
        let picker=view.map(|v|Depth::new(e,t,v,true,false,false)).transpose()?;
        let radius=e.document().ids("USER").next().map_or(25.,|u|u.int("gp_eraser") as f32);
        return Ok(status(e.gp_annotation_erase(o,area,&events,radius,|flag,p|match flag&7 {
            1=>view.and_then(|v|v.project(p)),
            2=>Some(mask_lo+mask_span*((canvas.transform_point3(p).truncate()-cur_lo)/cur_span)),
            _=>Some(screen.0+p.truncate()*screen.1/100.),
        },|engine,p,q| {
            let (Some(picker),Some(v))=(&picker,view) else {return Ok(false);};
            let Some(z)=picker.sample(engine,q,0)? else {return Ok(false);};
            let clip=v.clip(p);
            Ok(clip.z/clip.w>z)
        })?));
    }
    let picker=if flag==1 && align&12!=0 {
        view.map(|v|Depth::new(e,t,v,align&4!=0,align&4==0 || align&128==0,align&128!=0)).transpose()?
    }else{None};
    let placement=|p:Vec2|->Rna<Vec3> {
        if let Some(picker)=&picker && let Some(z)=picker.sample(e,p,0)? {return Ok(picker.unproject(p.trunc(),z));}
        Ok(to_position(p))
    };
    let lazy=operator_bool(k,"use_stabilizer",false)?;
    let radius=operator_int(k,"stabilizer_radius",35)?.clamp(0,200) as f32;
    let factor=k.get("stabilizer_factor").map(|v|number_value(v,"stabilizer_factor")).transpose()?.unwrap_or(0.75).clamp(0.,0.995);
    let mut strokes=Vec::new();
    let mut poly=Vec::new();
    for segment in segments {
        let mut buffer: Vec<(Vec2,f32,f32)>=Vec::new();
        let mut previous=Vec2::ZERO;
        for (mut p,pressure,time) in segment {
            if !buffer.is_empty() {
                let d=(p-previous).abs();
                let d=Vec2::new(d.x.trunc(),d.y.trunc());
                if lazy && d.length_squared()<=radius*radius ||
                    !lazy && d.length_squared()<=4. && !(d.x>1. && d.y>1.) { continue; }
                if lazy { p=p.lerp(previous,factor); }
            }
            previous=p;
            if mode=="DRAW" {
                buffer.push((p,pressure,time));
                if !lazy {
                    for s in 0..3 {
                        let len=buffer.len().saturating_sub(s);
                        if len<3 { break; }
                        let near=&mut buffer[len.saturating_sub(4)..len];
                        let scale=1./near.len() as f32;
                        let sum=near.iter().fold(Vec2::ZERO,|a,v|a+v.0*scale);
                        let point=&mut near[near.len()-2].0;
                        *point=point.lerp(sum,0.5*((3-s) as f32/3.));
                    }
                }
            } else if mode=="DRAW_STRAIGHT" && buffer.len()<2 || buffer.is_empty() {
                buffer.push((p,1.,time));
            } else if let Some(p0)=buffer.last_mut() { *p0=(p,1.,time); }
        }
        if mode=="DRAW_POLY" {
            if let Some(p)=buffer.pop() {poly.push((placement(p.0)?.to_array(),p.1,p.2));}
            continue;
        }
        let mut stroke_flag=flag;
        if mode=="DRAW_STRAIGHT" && buffer.len()==2 {
            let p=buffer[0].0;
            let q=buffer[1].0;
            if tail!="NONE" {
                let (new_end,shape)=arrow(tail,q,p-q,true);
                buffer[1].0=new_end;
                stroke_flag|=1<<13;
                strokes.push((flag|1<<13,shape.into_iter().map(|p|Ok((placement(p)?.to_array(),1.,1.))).collect::<Rna<_>>()?));
            }
            if head!="NONE" {
                let (_,shape)=arrow(head,p,q-p,false);
                stroke_flag|=1<<12;
                strokes.push((flag|1<<12,shape.into_iter().map(|p|Ok((placement(p)?.to_array(),1.,1.))).collect::<Rna<_>>()?));
            }
        }
        if !buffer.is_empty() {
            let points=if mode=="DRAW" && let Some(picker)=&picker {
                let screen:Vec<_>=buffer.iter().map(|p|p.0).collect();
                let depths=project_segment_depth(e,picker,&screen,if align&8!=0 {4}else{0},align&16!=0)?;
                buffer.into_iter().zip(depths).map(|((p,pressure,time),z)|(picker.unproject(p.trunc(),z).to_array(),pressure,time)).collect()
            }else{
                buffer.into_iter().map(|(p,pressure,time)|Ok((placement(p)?.to_array(),pressure,time))).collect::<Rna<_>>()?
            };
            strokes.push((stroke_flag,points));
        }
    }
    if !poly.is_empty() { strokes.push((flag,poly)); }
    Ok(status(e.gp_annotation_record(o,number,retain,&strokes)?))
}

fn number_value(v:&Value,name:&str)->Rna<f32> {
    v.as_f64().map(|n|n as f32).filter(|n|n.is_finite()).ok_or_else(||ShimError::rna_type(format!("{name} must be a finite number")))
}

fn arrow(style:&str,p:Vec2,direction:Vec2,end:bool)->(Vec2,Vec<Vec2>) {
    let d=direction.normalize_or_zero();
    let perpendicular=Vec2::new(d.y,-d.x);
    match style {
        "ARROW_OPEN"=>(p,vec![p+8.*(perpendicular+d),p,p+8.*(d-perpendicular)]),
        "ARROW_OPEN_INVERTED"=>(p,vec![p+8.*perpendicular,p-8.*perpendicular]),
        "ARROW"=>{
            let q=if end { p+8.*d } else { p };
            (q,vec![q-8.*perpendicular,q+8.*perpendicular,q-8.*d,q-8.*perpendicular])
        }
        "DIAMOND"=>{
            let q=if end { p+12.*d } else { p };
            let (a,b)=(q-6.*perpendicular,q+6.*perpendicular);
            (q,vec![q,a,a-12.*d,b-12.*d,b,q])
        }
        _=>(p,Vec::new()),
    }
}

fn owner(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let (area, space) = t.area_space(e)?;
    let owner = match area {
        1 | 4 | 21 => t.scene(e).ok()?,
        6 | 8 => space,
        16 => e.ptr(space,"nodetree").ok().flatten()?,
        20 => {
            let clip = t.member("movieclip").or_else(|| e.ptr(space,"clip").ok().flatten())?;
            if e.value(space).ok()?.int("gpencil_src") == 0 { clip }
            else {
                let v = e.value(clip).ok()?;
                let index = v.int("tracking.objectnr") as usize;
                let track = v.list("tracking.objects").nth(index)?.follow("active_track")?;
                e.gp_owned(clip, track.old()).ok()?
            }
        }
        _ => return None,
    };
    e.value(owner).ok()?.field("gpd")?;
    Some(owner)
}
fn data(e: &NativeEngine, t: &Targets) -> Option<(Handle,Handle)> {
    let o = owner(e,t)?;
    Some((o,e.gp_annotation(o).ok().flatten()?))
}
pub(super) fn can_add(e: &NativeEngine,t: &Targets,_: &str) -> bool { owner(e,t).is_some() }
pub(super) fn can_unlink(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    data(e,t).is_some_and(|(_,d)| e.value(d).is_ok_and(|v| v.int("flag") & 1 != 0))
}
pub(super) fn has_layer(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    data(e,t).is_some_and(|(_,d)| e.gp_annotation_has_layer(d,false))
}
pub(super) fn has_frame(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    data(e,t).is_some_and(|(_,d)| e.gp_annotation_has_layer(d,true))
}
pub(super) fn add<const NEW: bool>(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let o = owner(e,t).ok_or_else(|| ShimError::missing("annotation owner"))?;
    e.gp_annotation_add_layer(o,NEW)?;
    Ok(FINISHED)
}
pub(super) fn unlink(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (o,_) = data(e,t).ok_or_else(|| ShimError::missing("annotation data"))?;
    e.gp_annotation_set(o,None)?;
    Ok(FINISHED)
}
pub(super) fn edit_layer<const MOVE: bool>(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (o,d) = data(e,t).ok_or_else(|| ShimError::missing("annotation data"))?;
    let direction = if MOVE {
        if choice(k,"type","UP",&["UP","DOWN"])? == "UP" { 1 } else { -1 }
    } else { 0 };
    Ok(status(e.gp_annotation_edit_layer(o,d,direction)?))
}
pub(super) fn delete_frame(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (_,d) = data(e,t).ok_or_else(|| ShimError::missing("annotation data"))?;
    Ok(status(e.gp_annotation_remove_frame(d,frame(e,t)?)?))
}
