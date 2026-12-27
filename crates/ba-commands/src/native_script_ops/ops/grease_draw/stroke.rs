use super::*;
use super::brush_input::{Curve,Jitter};
use super::gesture::depth::Depth;
use super::primitive::{Placement,unified};
use ba_blend::grease_pencil::{self as gp,AttrType};
use glam::{Vec2,Vec3,Vec4};
type Record<'a>=ba_blend::Value<'a>;

#[derive(Clone,Copy)]
pub(super) struct Sample {pub mouse:Vec2,pub pressure:f32,pub time:f32}

pub(super) fn samples(k:&Kw,t:&Targets)->Rna<Vec<Sample>> {
    let rows=k.get("stroke");
    let event=t.member_value("event");
    let scalar=|v:Option<&Value>,default|->Rna<f32>{match v {
        Some(v)=>v.as_f64().map(|x|x as f32).filter(|x|x.is_finite()).ok_or_else(||ShimError::value("nonfinite stroke sample")),
        None=>Ok(default),
    }};
    if let Some(rows)=rows {
        return rows.as_array().ok_or_else(||ShimError::rna_type("stroke must be a collection"))?.iter().map(|row| {
            let mouse=row.get("mouse_event").or_else(||row.get("mouse"));
            let [x,y]=if mouse.is_some(){gesture::point(mouse)?}else{[0.;2]};
            Ok(Sample{mouse:Vec2::new(x,y),pressure:scalar(row.get("pressure"),1.)?,time:scalar(row.get("time"),0.)?})
        }).collect();
    }
    if !t.invoked(){return Ok(Vec::new());}
    let Some(event)=event else{return Ok(Vec::new());};
    let mut result=Vec::new();
    if event.get("mouse_region_x").is_some() && event.get("mouse_region_y").is_some(){
        result.push(Sample{mouse:Vec2::new(scalar(event.get("mouse_region_x"),0.)?,scalar(event.get("mouse_region_y"),0.)?),pressure:scalar(event.get("pressure"),1.)?,time:scalar(event.get("time"),0.)?});
    }
    if let Some(path)=event.get("path").and_then(Value::as_array){
        for row in path {
            match row.get("action").and_then(Value::as_str) {
                Some("CANCEL"|"ESC"|"RIGHTMOUSE")=>return Ok(Vec::new()),
                Some("CONFIRM"|"LEFTMOUSE_RELEASE")=>break,
                _=>(),
            }
            if row.get("x").is_some() && row.get("y").is_some(){
                result.push(Sample{mouse:Vec2::new(scalar(row.get("x"),0.)?,scalar(row.get("y"),0.)?),pressure:scalar(row.get("pressure"),1.)?,time:scalar(row.get("time"),0.)?});
            }
        }
    }else if event.get("end_mouse_region_x").is_some() && event.get("end_mouse_region_y").is_some(){
        result.push(Sample{mouse:Vec2::new(scalar(event.get("end_mouse_region_x"),0.)?,scalar(event.get("end_mouse_region_y"),0.)?),pressure:scalar(event.get("pressure"),1.)?,time:scalar(event.get("end_time"),0.)?});
    }
    Ok(result)
}

pub(super) fn material(e:&NativeEngine,object:Handle,g:Option<Record<'_>>,reports:&mut Reports)->Rna<Option<(i32,Option<Handle>)>> {
    let v=e.value(object)?;
    let slots=e.material_slots(object)?;
    let active=(v.int("actcol")-1) as usize;
    if let Some(m)=g.filter(|g|g.int("flag")&(1<<13)!=0).and_then(|g|g.follow("material")) {
        let m=e.find(Kind::Material,m.id_name())?;
        if let Some(i)=slots.iter().position(|&h|h==Some(m)){return Ok(Some((i as i32,None)));}
        if v.ptr("id.lib")!=0 || v.ptr("id.override_library")!=0 {
            reports.push("Cannot create new material on linked object".into());
            return Ok(None);
        }
        return Ok(Some((slots.len() as i32,Some(m))));
    }
    Ok(Some((if slots.get(active).is_some_and(Option::is_some){active as i32}else{-1},None)))
}

pub(super) fn draw_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    gesture::draw_poll(e,t,mode)
}

pub(super) fn draw(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Reports)->Rna<&'static str> {
    let (object,data)=active(e,t)?;
    let Ok(layer)=active_layer(e,t) else { reports.push("No active Grease Pencil layer".into()); return Ok(CANCELLED); };
    if !e.gp_layer_editable(layer)?{reports.push("Active layer is locked or hidden".into());return Ok(CANCELLED);}
    let Some(h)=super::super::sculpt_paint::brush_assets::ensure_active(e,t)? else{return Ok(CANCELLED);};
    let b=e.value(h)?;
    let g=b.follow("gpencil_settings");
    let kind=b.int("gpencil_brush_type");
    let toggle=choice(k,"brush_toggle","None",&["None","SMOOTH","ERASE","MASK"])?;
    let erase=kind==2 || kind==0 && toggle=="ERASE";
    let tint=kind==3;
    if erase || tint {
        return super::stroke_effect::effect(e,k,t,reports,if erase{4}else{5},"gp_paint");
    }
    let guide=kind==1;
    let Some((material,added))=material(e,object,g,reports)? else{return Ok(CANCELLED);};
    let scene=t.scene(e)?;
    let samples=samples(k,t)?;
    if samples.is_empty() {
        if t.invoked(){return Ok(CANCELLED);}
        if e.gp_auto_key_draw(data,layer,scene,false,true)?.is_none(){return Ok(CANCELLED);}
        return Ok(FINISHED);
    }
    let s=e.value(scene)?;
    let ts=settings(e,t)?;
    let p=paint(e,t,"gp_paint").ok_or_else(||ShimError::missing("Grease Pencil paint"))?;
    let view=gesture::view(e,t)?;
    let world=e.gp_layer_world(object,layer)?;
    let align=ts.int("gpencil_v3d_align");
    let surface=(align&37)==5;
    let stroke_depth=(align&45)==9;
    let depth=if surface || stroke_depth {Some(Depth::new(e,t,view,surface,stroke_depth||align&128!=0,align&128!=0)?)}else{None};
    let place=Placement::new(view,world,s,ts,surface)?;
    let project=|v|place.at_depth(e,depth.as_ref(),v);
    let settings_value=|field|g.map_or(0.,|g|g.float(field));
    let gflag=g.map_or(0,|g|g.int("flag"));
    let details=guide || gflag&(1<<11)!=0;
    let simplify=if guide{0.4}else{settings_value("simplify_px")};
    let original=samples[0].mouse;
    let radius_settings=unified(p,b,1);
    let locked=!guide && b.int("flag")&(1<<20)!=0;
    let brush_diameter=if guide{2.}else if locked{radius_settings.float("unprojected_size")}else{radius_settings.int("size") as f32};
    let opacity=if guide{1.}else{unified(p,b,2).float("alpha")};
    let size_curve=if !guide && b.int("flag")&8!=0 {Curve::read(g.and_then(|g|g.follow("curve_sensitivity")))}else{Curve::Constant(1.)};
    let strength=if !guide && b.int("flag")&4!=0 {Curve::read(g.and_then(|g|g.follow("curve_strength")))}else{Curve::Constant(1.)};
    let seed=t.member_value("event").and_then(|ev|ev.get("seed")).and_then(Value::as_u64).map_or_else(|| {
        let now=std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap_or_default().as_nanos();
        now as u32 ^ (now>>32) as u32
    },|s|s as u32);
    let jitter=g.filter(|_|!guide && gflag&(1<<12)!=0).map(|g|Jitter::new(g,p,b,seed));
    let brush_color=unified(p,b,8).floats::<3>("color");
    let color=if guide{[0.,1.,1.,1.]}else{[brush_color[0],brush_color[1],brush_color[2],settings_value("vertex_factor")]};
    let flag2=g.map_or(0,|g|g.int("flag2"));
    let fill=!guide && flag2&(1<<13)!=0;
    let stroke=guide || flag2&(1<<12)!=0;
    let vertex=guide || use_vertex_color(ts,g);
    let back=ts.int("gpencil_flags")&4!=0;
    let merge=ts.int("gpencil_flags")&32!=0;
    let smooth_passes=g.map_or(0,|g|g.int("draw_smoothlvl")).max(0);
    let subdivide=g.map_or(0,|g|g.int("draw_subdivide")).max(0);
    let active_smooth=if guide{0.35}else{settings_value("active_smooth")};
    let spacing=if guide{1.}else{b.int("spacing") as f32*0.01};
    let fill_alpha=if fill{
        samples.iter().map(|s|opacity*strength.value(s.pressure)).sum::<f32>()/samples.len() as f32
    }else{1.};
    let layer_scale=world.transform_vector3(Vec3::splat(1./3f32.sqrt())).length();
    let px=view.inverse_perspective.x_axis.truncate().length()*2./view.size.x;
    let angle=settings_value("draw_angle");
    let angle_axis=Vec2::new(angle.cos(),angle.sin());
    let angle_fac=settings_value("draw_angle_factor");
    let (samples,mut radii,mut opacities)=resample(&samples,active_smooth,angle_axis,angle_fac,|s|{
        let at=project(s.mouse)?;
        let z=view.clip(world.transform_point3(at)).w.abs().max(1e-6);
        let world_per_px=px*z/layer_scale.max(1e-6);
        let base_radius=brush_diameter*0.5;
        let radius=base_radius*if locked{1.}else{world_per_px}*size_curve.value(s.pressure);
        let screen_radius=base_radius*if locked{world_per_px.max(1e-8).recip()}else{1.};
        Ok((radius,opacity*strength.value(s.pressure),(spacing*screen_radius).max(0.25)))
    })?;
    let cyclic=!guide && gflag&(1<<23)!=0;
    let mut positions=Vec::with_capacity(samples.len());
    let n=samples.len();
    let mut colors=if vertex{Vec::with_capacity(n)}else{Vec::new()};
    let time_origin=samples[0].time;
    let mut times=samples.iter().map(|s|(s.time-time_origin).max(0.)).collect::<Vec<_>>();
    let trim=details && !guide && gflag&(1<<16)!=0;
    let mut screen=if trim || details && simplify>0.{samples.iter().map(|s|s.mouse).collect::<Vec<_>>()}else{Vec::new()};
    let depths=if let Some(depth)=&depth {stroke_depths(e,depth,align,&samples)?}else{Vec::new()};
    let mut rotations=Vec::new();
    let mut distance=0.;
    let mut prev=original;
    for (i,sample) in samples.into_iter().enumerate() {
        let pos=if let Some(z)=depths.get(i).copied().flatten(){place.at_known_depth(view,sample.mouse,z)}else{place.at_depth(e,None,sample.mouse)?};
        distance+=sample.mouse.distance(prev);
        prev=sample.mouse;
        let (r,a)=(radii[i],opacities[i]);
        let (r,a,rotation,rgba)=jitter.as_ref().map_or((r,a,0.,color),|j|j.values(distance,sample.pressure,r,a,color));
        positions.push(pos);radii[i]=r;opacities[i]=a;
        if vertex {colors.push(if stroke{Vec4::from_array(rgba)}else{Vec4::ZERO});}
        if jitter.as_ref().is_some_and(Jitter::rotation){rotations.push(rotation);}
    }
    let n=radii.iter().rposition(|&r|r>=1e-5).map_or(1,|i|i+1);
    positions.truncate(n);
    radii.truncate(n);
    opacities.truncate(n);
    colors.truncate(n);
    rotations.truncate(n);
    times.truncate(n);
    screen.truncate(n);
    if details && subdivide>0 && simplify==0. && !guide && n>1{
        let cuts=subdivide as usize;
        let segments=n-1+usize::from(cyclic);
        let count=segments.saturating_mul(cuts+1)+usize::from(!cyclic);
        if count>gp::MAX_POINTS{return Err(ShimError::range("Grease Pencil stroke storage"));}
        densify(&mut positions,cuts,count,cyclic);
        densify(&mut radii,cuts,count,cyclic);
        densify(&mut opacities,cuts,count,cyclic);
        densify(&mut colors,cuts,count,cyclic);
        densify(&mut rotations,cuts,count,cyclic);
        densify(&mut times,cuts,count,cyclic);
        densify(&mut screen,cuts,count,cyclic);
    }
    if details && !guide && smooth_passes>0 {
        let factor=settings_value("draw_smoothfac");
        gaussian(&mut positions,smooth_passes as usize,factor,cyclic,false,true);
        gaussian(&mut radii,smooth_passes as usize,factor,cyclic,true,false);
        gaussian(&mut opacities,smooth_passes as usize,factor,cyclic,true,false);
    }
    if details && simplify>0. && positions.len()>2{
        let keep=decimation(&positions,&screen,cyclic,simplify);
        retain_samples(&mut positions,&keep);
        retain_samples(&mut radii,&keep);
        retain_samples(&mut opacities,&keep);
        retain_samples(&mut colors,&keep);
        retain_samples(&mut rotations,&keep);
        retain_samples(&mut times,&keep);
        retain_samples(&mut screen,&keep);
    }
    let n=positions.len();
    let (turn,offset,uv)=place.texture(original,&positions,project)?;
    let caps=if guide{0}else{g.map_or(0,|g|g.int("caps_type")) as u8};
    let softness=if guide{0.}else{1.-settings_value("hardness")};
    let aspect=if guide{1.}else{g.map_or(1.,|g|{let [x,y]=g.floats::<2>("aspect_ratio");x/y.max(1e-8)})};
    let multi=ts.int("gpencil_flags")&1!=0;
    let create_weights=details && !guide && ts.int("gpencil_flags")&(1<<4)!=0;
    let outline=if details && !guide && gflag&(1<<17)!=0 {
        let slot=g.and_then(|g|g.follow("material_alt")).and_then(|m|e.find(Kind::Material,m.id_name()).ok())
            .and_then(|m|e.material_slots(object).ok()?.iter().position(|&h|h==Some(m))).map_or(material,|i|i as i32);
        Some((0.5*radius_settings.float("unprojected_size")*settings_value("outline_fac"),slot))
    }else{None};
    let convert=(details && !guide).then(||(g.map_or(1,|g|g.int("curve_type")),settings_value("conversion_threshold")));
    let Some(drawing)=e.gp_auto_key_draw(data,layer,scene,false,true)? else{reports.push("No Grease Pencil frame to draw on".into());return Ok(CANCELLED);};
    if let Some(m)=added {e.gp_append_object_materials(object,data,&[m],false)?;}
    let p=|name,ty,bytes|(name,AttrType(ty),0,n,bytes);
    let c=|name,ty,bytes|(name,AttrType(ty),4,1,bytes);
    let mut cols=vec![
        p("position",7,encode(positions.iter().flat_map(|p|p.to_array()))),p("radius",5,encode(radii)),p("opacity",5,encode(opacities)),
        c("curve_type",1,vec![1]),c("material_index",3,material.to_le_bytes().to_vec()),c("softness",5,encode([softness])),
        c("uv_rotation",5,encode([turn])),c("uv_translation",6,encode(offset.to_array())),c("uv_scale",6,encode(uv.to_array())),
        c("u_scale",5,encode([1.])),c("aspect_ratio",5,encode([aspect])),
        p("delta_time",5,encode(times)), c("cyclic",0,vec![u8::from(cyclic)]),
        p(".selection",0,vec![0;n]),
    ];
    if !stroke {cols.push(c("hide_stroke",0,vec![1]));}
    if guide {cols.push(c(".is_fill_guide",0,vec![1]));}
    let old=e.value(drawing)?;
    let attr=|name|gp::attr(old,gp::GEOMETRY,name);
    for name in ["start_cap","end_cap"]{if caps!=0 || attr(name).is_some(){cols.push(c(name,1,vec![caps]));}}
    if fill {
        cols.push(c("fill_id",3,next_fill_id(old)?.to_le_bytes().to_vec()));
        if fill_alpha<1. || attr("fill_opacity").is_some(){cols.push(c("fill_opacity",5,encode([fill_alpha])));}
        cols.push(c("fill_color",10,encode(if vertex{color}else{[0.;4]})));
    }
    if vertex {cols.push(p("vertex_color",10,encode(colors.into_iter().flat_map(|c|c.to_array()))));}
    if !rotations.is_empty(){cols.push(p("rotation",5,encode(rotations)));}
    if attr(".selection").is_some_and(|a|a.domain==4) {
        if let Some(selection)=cols.iter_mut().find(|c|c.0==".selection"){*selection=c(".selection",0,vec![0]);}
    }
    e.gp_insert_stroke_columns(drawing,n,back,&cols)?;
    if trim && let Some(bounds)=trim_ends(&screen) {
        let curve=if back{0}else{e.gp_offsets(drawing)?.len()-2};
        e.gp_cut_polylines(drawing,&[(curve,vec![bounds])],true)?;
    }
    if create_weights{e.gp_weight_drawn_stroke(object,scene,drawing,back)?;}
    if let Some((radius,material))=outline {
        let curve=if back{0}else{e.gp_offsets(drawing)?.len()-2};
        let settings=serde_json::json!({"radius":radius,"offset_factor":0.,"corner_subdivisions":3});
        e.gp_outline_geometry(drawing,view.view*world,settings.as_object().unwrap(),Some(curve),
            (material>=0).then_some(material),|p|view.project(world.transform_point3(p)).and_then(|p|place.at(p).ok()).unwrap_or(p))?;
    }
    if let Some((kind,threshold))=convert{e.gp_convert_drawn_stroke(drawing,back,kind,threshold)?;}
    if merge {e.gp_merge_primitive_endpoints(drawing,back,|p|view.project(world.transform_point3(p)))?;}
    if multi {e.gp_append_drawn_stroke_to_selected_frames(data,scene,drawing,back)?;}
    Ok(FINISHED)
}

pub(super) fn encode(v:impl IntoIterator<Item=f32>)->Vec<u8>{v.into_iter().flat_map(f32::to_le_bytes).collect()}

pub(super) fn use_vertex_color(ts:Record<'_>,g:Option<Record<'_>>)->bool {
    match g.map_or(0,|g|g.int("brush_draw_mode")){
        2=>true,1=>false,_=>ts.follow("gp_paint").is_some_and(|p|p.int("mode")==1),
    }
}

pub(super) fn next_fill_id(d:Record<'_>)->Rna<i32>{
    let fill=gp::attr(d,gp::GEOMETRY,"fill_id");
    let curves=gp::counts(d).ok_or_else(||ShimError::value("invalid drawing"))?.1;
    (0..curves).filter_map(|i|fill.and_then(|a|a.int(i))).max().unwrap_or(0).max(0)
        .checked_add(1).ok_or_else(||ShimError::range("fill ID overflow"))
}

fn stroke_depths(e:&NativeEngine,depth:&Depth,align:i64,path:&[Sample])->Rna<Vec<Option<f32>>> {
    let mut values=vec![None;path.len()];
    let mut last=None;
    let mut start=0;
    for (i,p) in path.iter().enumerate(){
        let Some(next)=depth.sample(e,p.mouse.trunc(),4)? else{continue;};
        let from=last.unwrap_or(next);
        let step=1./(i-start).max(1) as f32;
        for (j,z) in values[start..=i].iter_mut().enumerate(){*z=Some(from+(next-from)*step*j as f32);}
        if align&64!=0 && align&16==0 {
            values[i+1..].fill(Some(next));
            return Ok(values);
        }
        if align&16==0 || last.is_none(){start=i+1;last=Some(next);}
    }
    if let Some(last)=last {
        for z in &mut values[start..]{ if z.is_none(){*z=Some(last);} }
    }
    Ok(values)
}

fn trim_ends(points:&[Vec2])->Option<[f32;2]>{
    let mut edges=points.windows(2).enumerate().map(|(i,p)|(i,p[0].min(p[1]),p[0].max(p[1]))).collect::<Vec<_>>();
    edges.sort_unstable_by(|a,b|a.1.x.total_cmp(&b.1.x));
    let (mut lo,mut hi)=(f32::INFINITY,f32::NEG_INFINITY);
    for (p,&(i,min,max)) in edges.iter().enumerate(){
        for &(j,next_min,next_max) in &edges[p+1..]{
            if next_min.x>max.x{break;}
            if i.abs_diff(j)<2 || next_min.y>max.y || min.y>next_max.y{continue;}
            if let Some((a,b))=super::stroke_gesture::crossing(points[i],points[i+1],points[j],points[j+1]){
                let (a,b)=(i as f32+a,j as f32+b);
                lo=lo.min(a).min(b);hi=hi.max(a).max(b);
            }
        }
    }
    (lo<hi && (lo>0. || hi<(points.len()-1) as f32)).then_some([lo,hi])
}

fn between(a:Sample,b:Sample,t:f32)->Sample{
    Sample{mouse:a.mouse.lerp(b.mouse,t),pressure:a.pressure+(b.pressure-a.pressure)*t,time:a.time+(b.time-a.time)*t}
}

fn resample(samples:&[Sample],strength:f32,axis:Vec2,angle_fac:f32,
            paint:impl Fn(Sample)->Rna<(f32,f32,f32)>)->Rna<(Vec<Sample>,Vec<f32>,Vec<f32>)>{
    let mut out=Vec::with_capacity(samples.len());
    let mut radii=Vec::with_capacity(samples.len());
    let mut opacities=Vec::with_capacity(samples.len());
    let mut anchor=samples[0];
    let mut direction=Vec2::ZERO;
    let (radius,opacity,_)=paint(anchor)?;
    out.push(anchor);
    radii.push(radius);
    opacities.push(opacity);
    let mut state=super::stroke_smoothing::Smoothing::default();
    state.update(&mut out,0,strength)?;
    for &b in &samples[1..]{
        let start=out.len();
        let movement=anchor.mouse-b.mouse;
        let distance=movement.length();
        direction=if start==1{movement}else{direction.lerp(movement,0.3)};
        let (radius,opacity,spacing)=paint(b)?;
        let angle=if angle_fac>0.{1.+(axis.dot(direction.normalize_or_zero()).abs()-1.)*angle_fac}else{1.};
        let radius=radius*angle;
        if distance<2.{
            radii[start-1]=radii[start-1].max(radius);
            opacities[start-1]=opacities[start-1].max(opacity);
            if start>1{out[start-1].mouse=b.mouse;}
            continue;
        }
        if start==1{radii[0]*=angle;}
        let last_radius=radii[start-1];
        let last_opacity=opacities[start-1];
        let n=((distance/spacing).floor() as usize).max(1);
        if n>gp::MAX_POINTS-start{return Err(ShimError::range("Grease Pencil stroke sample budget"));}
        for j in 1..=n {
            let t=j as f32/n as f32;
            let mut sample=between(anchor,b,t);
            sample.pressure=b.pressure;
            out.push(sample);
            radii.push(last_radius+(radius-last_radius)*t);
            opacities.push(last_opacity+(opacity-last_opacity)*t);
        }
        state.update(&mut out,start,strength)?;
        anchor=b;
    }
    Ok((out,radii,opacities))
}

fn densify<T>(values:&mut Vec<T>,cuts:usize,count:usize,cyclic:bool)
where T:Copy+std::ops::Add<Output=T>+std::ops::Sub<Output=T>+std::ops::Mul<f32,Output=T>{
    if values.is_empty(){return;}
    let mut out=Vec::with_capacity(count);
    for i in 0..values.len()-1+usize::from(cyclic){
        let (a,b)=(values[i],values[(i+1)%values.len()]);
        out.push(a);
        out.extend((1..=cuts).map(|j|a+(b-a)*(j as f32/(cuts+1) as f32)));
    }
    if !cyclic{out.push(*values.last().unwrap());}
    *values=out;
}

pub(super) fn gaussian<T>(values:&mut [T],steps:usize,factor:f32,cyclic:bool,ends:bool,keep:bool)
where T:Copy+std::ops::Add<Output=T>+std::ops::Sub<Output=T>+std::ops::Mul<f32,Output=T>{
    if values.len()<2 || factor<=0. || steps==0{return;}
    let src=values.to_vec();
    for (i,v) in values.iter_mut().enumerate(){
        if !cyclic && !ends && (i==0 || i+1==src.len()){continue;}
        let (shift,norm)=gp::smooth_weights(steps,src.len() as isize,i as isize,cyclic,ends,keep).fold(
            (src[i]*0.,0.),|(sum,n),(j,w)|(sum+(src[j]-src[i])*w as f32,n+w));
        *v=src[i]+shift*(factor/norm as f32);
    }
}
fn decimation(positions:&[Vec3],screen:&[Vec2],cyclic:bool,threshold:f32)->Vec<bool>{
    let last=positions.len()-1;
    let mut keep=vec![false;positions.len()];
    let mut pending=vec![(0,last)];
    let threshold=threshold*threshold;
    let distance=|a:usize,b:usize,i:usize|{
        let axis=positions[b]-positions[a];
        let t=if axis==Vec3::ZERO{0.}else{(positions[i]-positions[a]).dot(axis)/axis.length_squared()};
        screen[a].lerp(screen[b],t).distance_squared(screen[i])
    };
    while let Some((a,b))=pending.pop(){
        keep[a]=true;keep[b]=true;
        let mut best=threshold;
        let mut found=None;
        for i in a+1..b{
            let d=distance(a,b,i);
            if d>best{best=d;found=Some(i);}
        }
        if let Some(i)=found{pending.extend([(a,i),(i,b)]);}
    }
    if cyclic && distance(last-1,0,last)<=threshold{keep[last]=false;}
    keep
}

fn retain_samples<T>(values:&mut Vec<T>,keep:&[bool]){
    let mut i=0;
    values.retain(|_|{let retained=keep[i];i+=1;retained});
}
