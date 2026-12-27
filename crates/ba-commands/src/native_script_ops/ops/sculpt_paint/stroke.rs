use super::*;
use super::super::blender_random::BlenderRandom;
use std::sync::{LazyLock,Mutex};
use ba_blend::hair::curve;
use ba_sculpt::{BrushKind, BrushSettings, ColorPaint, PlaneSettings, StrokeAutomask, StrokeSample as DabSample};
use glam::{Quat,Vec3};

pub(super) fn poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    sculpt_view(e,t,"")
}

pub(super) fn samples(k: &Keywords) -> Rna<Vec<DabSample>> {
    let Some(data) = k.get("stroke") else { return Ok(Vec::new()); };
    let data = data.as_array().ok_or_else(|| ShimError::rna_type("'stroke' expects a collection of stroke samples"))?;
    let vector = |p: &Keywords, name:&str, out:&mut [f32]| -> Rna<()> {
        let Some(value) = p.get(name) else { return Ok(()); };
        let a = value.as_array().filter(|a|a.len()==out.len()).ok_or_else(|| ShimError::rna_type(format!("invalid stroke sample '{name}'")))?;
        for (dest, v) in out.iter_mut().zip(a) {
            *dest = v.as_f64().map(|v|v as f32).filter(|v|v.is_finite()).ok_or_else(|| ShimError::value(format!("invalid stroke sample '{name}'")))?;
        }
        Ok(())
    };
    data.iter().map(|sample| {
        let p = sample.as_object().ok_or_else(|| ShimError::rna_type("stroke samples must be objects"))?;
        let mut center = [0.;3];
        let mut mouse = [0.;2];
        vector(p,"location",&mut center)?;
        vector(p,"mouse",&mut mouse)?;
        let mut mouse_event=mouse;
        vector(p,"mouse_event",&mut mouse_event)?;
        Ok(DabSample {
            center, mouse:mouse_event,mouse_event,
            pressure: number(p,"pressure",0.,0.,1.)?,
            size: number(p,"size",0.,0.,f32::MAX.into())?,
            time: number(p,"time",0.,0.,f32::MAX.into())?,
            pen_flip: operator_bool(p,"pen_flip",false)?,
            is_start: operator_bool(p,"is_start",false)?,
            tilt: [number(p,"x_tilt",0.,-1.,1.)?,number(p,"y_tilt",0.,-1.,1.)?],
        })
    }).collect()
}

pub(super) fn pointer_samples(t:&Targets)->Rna<Vec<DabSample>> {
    let path=filters::event_points(t)?;
    let properties=t.member_value("event").and_then(|v|v.get("path")).and_then(Value::as_array);
    path.into_iter().enumerate().map(|(i,mouse)|{
        let field=properties.and_then(|p|p.get(i)).and_then(Value::as_object);
        let (pressure,time)=if let Some(field)=field {
            (number(field,"pressure",1.,0.,1.)?,number(field,"time",0.,0.,f32::MAX.into())?)
        }else{(1.,0.)};
        Ok(DabSample{center:[0.;3],mouse:mouse.to_array(),mouse_event:mouse.to_array(),pressure,size:0.,time,
            pen_flip:false,is_start:i==0,tilt:[0.;2]})
    }).collect()
}

pub(super) fn mapped(curve: &Option<curve::Curve>, pressure: f32, enabled: bool) -> f32 {
    if enabled { curve.as_ref().map_or(pressure, |c|c.eval(pressure)) } else { 1. }
}

pub(super) fn read_automask(e:&NativeEngine,h:Handle,brush:Option<ba_blend::Value<'_>>,sculpt:Option<ba_blend::Value<'_>>)->Rna<StrokeAutomask> {
    let brush_mask=brush.and_then(|b|b.follow("mesh_automasking_settings"));
    let scene_mask=sculpt.and_then(|s|s.field("paint")).and_then(|p|p.follow("mesh_automasking_settings"));
    let brush_bits=brush_mask.map_or(0,|s|s.int("flags"));
    let scene_bits=scene_mask.map_or(0,|s|s.int("flags"));
    let cavity=if brush_bits&48!=0{brush_mask}else{scene_mask};
    let cavity_bits=if brush_bits&48!=0{brush_bits}else{scene_bits};
    let flags=((brush_bits|scene_bits)&!112)|(cavity_bits&112);
    let cavity_curve=if flags&64!=0 {
        cavity.and_then(|s|s.follow("cavity_curve")).and_then(curve::read)
            .map(|curve|Box::new(move|factor|curve.eval(factor)) as Box<dyn Fn(f32)->f32+Send+Sync>)
    }else{None};
    let source=|bit|if brush_bits&bit!=0{brush_mask}else{scene_mask};
    Ok(StrokeAutomask{
        flags,steps:source(12).map_or(1,|s|s.int("boundary_edges_propagation_steps").max(1) as usize),
        brush_normal:source(256).map_or([0.;2],|s|[s.float("start_normal_limit"),s.float("start_normal_falloff")]),
        view_normal:source(512).map_or([0.;2],|s|[s.float("view_normal_limit"),s.float("view_normal_falloff")]),
        cavity_steps:cavity.map_or(2,|s|s.int("cavity_blur_steps").max(0) as usize),
        cavity_strength:cavity.map_or(0.5,|s|s.float("cavity_factor")),
        cavity_curve,view_eye:None,
        sets:if flags&10!=0{e.sculpt_surface_face_sets(h,mesh::face_sets(e,h)?.unwrap_or_default())?}else{Vec::new()},
    })
}

fn project_targets(e:&NativeEngine,t:&Targets,active:Handle,view:&gesture::View,warnings:&mut Vec<String>)->Rna<Vec<ba_sculpt::TriangleSurface>> {
    let layer=match t.member("view_layer"){Some(h)=>h,None=>e.view_layer()?};
    let layer=e.value(layer)?;
    let space=t.member("space_data").and_then(|h|e.value(h).ok()).filter(|v|v.ty()=="View3D")
        .or_else(||t.area.and_then(|h|e.value(h).ok()).and_then(|a|a.list("spacedata").find(|v|v.ty()=="View3D")))
        .ok_or_else(||ShimError::missing("SpaceView3D"))?;
    if space.int("object_type_exclude_viewport")&2!=0 {return Ok(Vec::new());}
    let local=space.ptr("localvd")!=0;
    let collections=space.int("flag")&1!=0;
    let mut targets=Vec::new();
    let objects=e.items(Kind::Object).into_iter().map(|h|(h.old(),h)).collect::<std::collections::HashMap<_,_>>();
    for base in layer.list("object_bases") {
        if base.int("flag")&2==0 || (local && space.int("local_view_uid")&base.int("local_view_bits")==0) {continue;}
        let visible=if collections {space.int("local_collections_uid")&base.int("local_collections_bits")!=0}
            else {base.int("flag")&16!=0};
        if !visible {continue;}
        let Some(object)=base.follow("object") else{continue;};
        if object.old()==active.old() || object.int("type")!=1 {continue;}
        let h=*objects.get(&object.old()).ok_or_else(||ShimError::missing("scene projection target object"))?;
        let transform=view.world_to_local*super::super::mesh_edit::object_world_dmat4(e,h)?.as_mat4();
        targets.extend(e.sculpt_triangle_surface(h,transform,true,warnings)?);
    }
    Ok(targets)
}

fn paint_tint(e:&NativeEngine,handle:Handle,brush:ba_blend::Value<'_>,unified:Option<ba_blend::Value<'_>>)->Rna<Option<ba_sculpt::PaintTint>>{
    if brush.int("flag")&(1<<21)!=0 && let Some(ramp)=e.sculpt_gradient(handle)? {
        let mode=brush.int("gradient_stroke_mode");
        let spacing=brush.float("gradient_spacing").max(f32::EPSILON);
        return Ok(Some(Box::new(move|_,pressure,distance|{
            let t=match mode{1=>(distance/spacing)%1.,2=>distance/spacing,_=>pressure};
            ramp(t)
        })));
    }
    let settings=if brush.int("unified_paint_flags")&8!=0 {
        unified.filter(|u|u.int("flag")&(1<<8)!=0)
    }else{(brush.int("flag2")&(1<<10)!=0).then_some(brush)};
    let Some(s)=settings else{return Ok(None);};
    let flags=s.int("color_jitter_flag");
    let amount=s.floats::<3>("hsv_jitter");
    if amount==[0.;3]{return Ok(None);}
    let curves=["curve_rand_hue","curve_rand_saturation","curve_rand_value"].map(|name|s.follow(name).and_then(curve::read));
    let mut raw=[0;12];
    getrandom::fill(&mut raw).map_err(|e|ShimError::invalid(format!("sculpt color jitter seed: {e}")))?;
    let seed:[f32;3]=std::array::from_fn(|i|{
        let bytes=raw.as_chunks::<4>().0[i];
        (u32::from_le_bytes(bytes)>>8) as f32/16777216.
    });
    Ok(Some(Box::new(move|base,pressure,distance|{
        let vary=std::array::from_fn(|i|{
            if flags&(1<<i)!=0{seed[i]}
            else{ba_core::blend_bridge::paint_noise2([distance/20.,seed[i]*100.])}
        });
        let scale=std::array::from_fn(|i|amount[i]*mapped(&curves[i],pressure,flags&(8<<i)!=0));
        ba_sculpt::jitter_color(base,vary,scale)
    })))
}

pub(super) fn brush_pointer_steps(samples:Vec<DabSample>,method:i64,pixels:f32,b:ba_blend::Value<'_>,
    radius_curve:&Option<curve::Curve>,pressure_size:bool,grab:bool)->Rna<Vec<DabSample>> {
    let mut stream=PointerStream::new(b,grab);
    stream.method=method;
    let mut output=Vec::new();
    stream.push(samples,pixels,radius_curve,pressure_size,&mut output)?;
    stream.finish_line(pixels,radius_curve,&mut output)?;
    Ok(output)
}

struct PointerStream {
    method:i64,
    stabilize:bool,
    smooth_radius:f32,
    smooth_factor:f32,
    rate:f32,
    base_spacing:f32,
    pressure_spacing:bool,
    spacing_curve:Option<curve::Curve>,
    previous:Option<DabSample>,
    last:Option<DabSample>,
    tick:f32,
}

impl PointerStream {
    fn new(b:ba_blend::Value<'_>,grab:bool)->Self {
        let method=b.int("stroke_method");
        Self{method,stabilize:b.int("flag")&(1<<11)!=0 && !grab && !matches!(method,2|4|5),
            smooth_radius:b.int("smooth_stroke_radius") as f32,smooth_factor:b.float("smooth_stroke_factor"),
            rate:b.float("rate"),base_spacing:b.int("spacing") as f32/50.,
            pressure_spacing:method==3 && b.int("flag")&(1<<5)!=0,
            spacing_curve:b.follow("curve_spacing").and_then(curve::read),previous:None,last:None,tick:0.}
    }

    fn emit(output:&mut Vec<DabSample>,sample:DabSample)->Rna<()> {
        if output.len()>=100_000 {return Err(ShimError::range("sculpt pointer dab budget exceeded"));}
        output.push(sample);
        Ok(())
    }

    fn smooth(&self,mut input:DabSample,last:DabSample)->Option<DabSample> {
        if !self.stabilize{return Some(input);}
        let mouse=glam::Vec2::from(input.mouse_event);
        let prev=glam::Vec2::from(last.mouse_event);
        if mouse.distance_squared(prev)<self.smooth_radius*self.smooth_radius{return None;}
        input.mouse_event=mouse.lerp(prev,self.smooth_factor).to_array();
        input.mouse=input.mouse_event;
        input.pressure+=(last.pressure-input.pressure)*self.smooth_factor;
        Some(input)
    }

    fn push(&mut self,input:impl IntoIterator<Item=DabSample>,pixels:f32,size:&Option<curve::Curve>,
        pressure_size:bool,output:&mut Vec<DabSample>)->Rna<()> {
        for sample in input {
            let previous=self.previous.replace(sample);
            let Some(mut last)=self.last else {
                self.last=Some(sample);
                self.tick=sample.time+self.rate;
                if !self.stabilize && self.method!=5 {Self::emit(output,sample)?;}
                continue;
            };
            match self.method {
                5=>{},
                1 if self.rate>0. && self.rate.is_finite()=>{
                    let previous=previous.unwrap();
                    while self.tick<=sample.time {
                        let input=if self.tick==sample.time{sample}else{previous};
                        if let Some(next)=self.smooth(DabSample{time:self.tick,is_start:false,..input},last){
                            Self::emit(output,next)?;
                            last=next;
                        }else if self.tick<sample.time {
                            let tick=sample.time-(sample.time-self.tick).rem_euclid(self.rate);
                            if tick!=self.tick {
                                self.tick=tick;
                                if tick<sample.time {self.tick+=self.rate;break;}
                                continue;
                            }
                        }
                        let next=self.tick+self.rate;
                        if next<=self.tick{return Err(ShimError::range("airbrush timer cannot resolve the next dab"));}
                        self.tick=next;
                    }
                    self.last=Some(last);
                }
                3=>self.spacing_dabs(sample,pixels,size,pressure_size,output)?,
                _=>if let Some(next)=self.smooth(sample,last) {
                    Self::emit(output,next)?;
                    self.last=Some(next);
                },
            }
        }
        Ok(())
    }

    fn finish_line(&mut self,pixels:f32,size:&Option<curve::Curve>,output:&mut Vec<DabSample>)->Rna<()> {
        if self.method==5 && let (Some(first),Some(last))=(self.last,self.previous) {
            Self::emit(output,first)?;
            self.spacing_dabs(last,pixels,size,false,output)?;
        }
        Ok(())
    }

    fn spacing_dabs(&mut self,end:DabSample,pixels:f32,size:&Option<curve::Curve>,
        pressure_size:bool,output:&mut Vec<DabSample>)->Rna<()> {
        let mut last=self.last.unwrap();
        let Some(end)=self.smooth(end,last)else{return Ok(());};
        let spacing=|radius_scale:f32,pressure:f32| {
            let amount=if self.pressure_spacing{1.5-mapped(&self.spacing_curve,pressure,true)}else{1.};
            ((pixels*radius_scale).max(1.)*self.base_spacing*amount).max(1.)
        };
        let to=glam::Vec2::from(end.mouse_event);
        loop {
            let from=glam::Vec2::from(last.mouse_event);
            let length=to.distance(from);
            if length<1.{break;}
            let dp=end.pressure-last.pressure;
            let step=if pressure_size {
                let scale=mapped(size,last.pressure,true);
                let delta=spacing(pixels.max(1.).recip().max(scale),last.pressure)*dp/(length*2.);
                let next=mapped(size,last.pressure*(1.+delta)/(1.-delta),true);
                (spacing(scale,last.pressure)+spacing(next,last.pressure))*0.5
            }else{spacing(1.,last.pressure)};
            if length<step{break;}
            let t=step/length;
            let pos=from.lerp(to,t).to_array();
            if pos==last.mouse_event{break;}
            last=DabSample{mouse:pos,mouse_event:pos,pressure:last.pressure+dp*t,
                time:last.time+(end.time-last.time)*t,
                tilt:std::array::from_fn(|i|last.tilt[i]+(end.tilt[i]-last.tilt[i])*t),is_start:false,..end};
            Self::emit(output,last)?;
        }
        self.last=Some(last);
        Ok(())
    }
}

static BRUSH_RANDOM:LazyLock<Mutex<BlenderRandom>>=LazyLock::new(||Mutex::new(BlenderRandom::hashed(31415682)));

fn jitter_distance(brush:ba_blend::Value<'_>,pixels:f32)->f32 {
    if matches!(brush.int("stroke_method"),2|4){return 0.;}
    if brush.int("flag")&(1<<30)!=0{4.*brush.int("jitter_absolute") as f32}
    else{2.*(2.*pixels).trunc()*brush.float("jitter")}
}

fn jitter(sample:&mut DabSample,distance:f32,pressure_curve:&Option<curve::Curve>,flags:i64,rng:&mut BlenderRandom) {
    let offset=loop{
        let p=glam::Vec2::new(rng.probability()-0.5,rng.probability()-0.5);
        if p.length_squared()<=0.25{break p;}
    };
    let delta=offset*(distance*mapped(pressure_curve,sample.pressure,flags&(1<<4)!=0));
    sample.mouse=(glam::Vec2::from(sample.mouse_event)+delta).to_array();
}

pub(super) fn jitter_pointer_steps(samples:&mut [DabSample],brush:ba_blend::Value<'_>,pixels:f32)->Rna<()> {
    let distance=jitter_distance(brush,pixels);
    if distance<=0.{return Ok(());}
    let curve=brush.follow("curve_jitter").and_then(curve::read);
    let mut rng=BRUSH_RANDOM.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
    for sample in samples{jitter(sample,distance,&curve,brush.int("flag"),&mut rng);}
    Ok(())
}

struct DabRandom {
    flags:i64,
    distance:f32,
    jitter_curve:Option<curve::Curve>,
    slots:[bool;2],
    angles:[Option<f32>;2],
    angular:Option<BlenderRandom>,
    initial_pressure:Option<f32>,
    origin:Option<glam::Vec2>,
    rake_point:glam::Vec2,
    rake_angle:f32,
    rake_started:bool,
    sampling:ba_sculpt::TextureSampling,
}

impl DabRandom {
    fn new(brush:ba_blend::Value<'_>,pixels:f32,allow_tex:bool)->Self {
        let flags=brush.int("flag");
        let distance=jitter_distance(brush,pixels);
        let jitter_curve=if distance>0.{brush.follow("curve_jitter").and_then(curve::read)}else{None};
        let mtex=brush.field("mtex");
        let mask=brush.field("mask_mtex").filter(|m|m.ptr("tex")!=0);
        let slots=[mtex,mask].map(|m|allow_tex && m.is_some_and(|v|v.int("brush_map_mode")==4));
        let angles=[mtex,mask].map(|m|m.filter(|v|allow_tex && matches!(v.int("brush_map_mode"),0|3|4)
            && v.int("brush_angle_mode")&1!=0).map(|v|v.float("random_angle")));
        Self{flags,distance,jitter_curve,slots,angles,angular:None,initial_pressure:None,origin:None,
            rake_point:glam::Vec2::ZERO,rake_angle:0.,rake_started:false,sampling:Default::default()}
    }

    fn apply(&mut self,samples:&mut[DabSample],settings:&mut BrushSettings,pixels:f32,
        size_curve:&Option<curve::Curve>)->Rna<()> {
        let Some(first)=samples.first()else{return Ok(());};
        let mut slots=[settings.texture.as_mut(),settings.color_texture.as_mut()];
        let needs=std::array::from_fn::<_,2,_>(|i|slots[i].as_ref().is_some_and(|s|
            s.mapping==4 || (matches!(s.mapping,0|3) && s.angle_flags&1!=0)));
        let initial_pressure=*self.initial_pressure.get_or_insert(first.pressure);
        let origin=*self.origin.get_or_insert_with(||{
            self.rake_point=first.mouse_event.into();
            first.mouse.into()
        });
        let last=samples.last().unwrap();
        let pressure=if settings.dynamic_pressure{last.pressure}else{initial_pressure};
        let mouse=glam::Vec2::from(last.mouse);
        let mut sampling=ba_sculpt::TextureSampling{
            mouse:if settings.dynamic_pressure{mouse}else{origin},
            pixels:pixels*mapped(size_curve,pressure,self.flags&8!=0),
            start_pixels:pixels,rotation:0.,
        };
        let primary_rake=slots[0].as_ref().is_some_and(|s|s.angle_flags&2!=0);
        if settings.anchored {
            let delta=mouse-origin;
            sampling.pixels=delta.length();
            if settings.edge_to_edge {
                sampling.pixels*=0.5;
                sampling.mouse=origin+delta*0.5;
            }
            if primary_rake {sampling.rotation=delta.y.atan2(delta.x)+std::f32::consts::FRAC_PI_2;}
        } else if primary_rake {
            let step=if matches!(settings.kind,BrushKind::ClayStrips{..}){1.}else{20_f32};
            for sample in samples.iter() {
                let point=glam::Vec2::from(sample.mouse_event);
                let delta=point-self.rake_point;
                let limit=if self.rake_started{step}else{step.min(4.)};
                if delta.length_squared()>=limit*limit {
                    self.rake_point=point;
                    self.rake_angle=delta.y.atan2(delta.x)+std::f32::consts::FRAC_PI_2;
                    self.rake_started=true;
                }
            }
            sampling.rotation=self.rake_angle;
        }
        if self.distance<=0. && !self.slots.into_iter().any(|v|v) && !needs.into_iter().any(|v|v){
            self.sampling=sampling;
            return Ok(());
        }
        if self.angular.is_none() && self.angles.iter().any(Option::is_some) {
            let mut seed=[0;4];
            getrandom::fill(&mut seed).map_err(|e|ShimError::invalid(format!("brush texture rotation seed: {e}")))?;
            self.angular=Some(BlenderRandom::new(u32::from_le_bytes(seed)));
        }
        let mut rng=BRUSH_RANDOM.lock().unwrap_or_else(std::sync::PoisonError::into_inner);
        for sample in samples {
            if self.distance>0.{jitter(sample,self.distance,&self.jitter_curve,self.flags,&mut rng);}
            let pressure=if settings.dynamic_pressure{sample.pressure}else{initial_pressure};
            let radius=pixels*mapped(size_curve,pressure,self.flags&8!=0);
            for i in 0..2{
                let center=self.slots[i].then(||glam::Vec2::new(rng.probability(),rng.probability())*radius);
                let angle=self.angles[i].map_or(0.,|angle|(self.angular.as_mut().unwrap().probability()-0.5)*angle);
                if needs[i] && let Some(slot)=&mut slots[i]{slot.stroke_random.push((center,angle));}
            }
        }
        if let Some((center,rotation))=slots[0].as_ref().and_then(|s|s.stroke_random.last()).copied() {
            if let Some(center)=center {sampling.mouse=center;}
            if primary_rake {sampling.rotation+=rotation;}
        }
        self.sampling=sampling;
        Ok(())
    }
}

pub(super) fn stroke(e: &mut NativeEngine, k: &Keywords, t: &Targets, warnings: &mut Vec<String>) -> Status {
    let _phase = ba_sculpt::trace_sculpt("brush operator");
    let prepare = ba_sculpt::trace_sculpt("brush preparation");
    let pointer=t.invoked() && !k.contains_key("stroke");
    let mut samples=if pointer {pointer_samples(t)?}else{samples(k)?};
    let Some(first)=samples.first().copied() else {return Ok(if pointer {"PASS_THROUGH"}else{"FINISHED"});};
    let mut plan=match prepare_stroke(e,k,t,first,pointer,warnings)?{
        Ok(plan)=>plan,
        Err(status)=>return Ok(status),
    };
    if pointer {
        let mut dabs=Vec::new();
        plan.pointer.push(samples,plan.pixels,&plan.size_curve,plan.pressure_size,&mut dabs)?;
        plan.pointer.finish_line(plan.pixels,&plan.size_curve,&mut dabs)?;
        samples=dabs;
        if samples.is_empty(){return Ok("FINISHED");}
    }
    plan.random.apply(&mut samples,&mut plan.settings,plan.pixels,&plan.size_curve)?;
    let mut first_radius=None;
    if plan.dynamic_faces {e.sculpt_materialize_dynamic_faces(plan.object)?;}
    drop(prepare);
    e.sculpt_apply_dynamic_stroke(plan.object,plan.detail,plan.dynamic_faces && matches!(plan.settings.kind, BrushKind::Boundary(_)),|surface,attributes|
        plan.run(surface,&samples,&mut first_radius,attributes,None))?;
    let _phase = ba_sculpt::trace_sculpt("publish brush state");
    plan.finish(e,first_radius)
}

struct StrokePlan {
    object:Handle,
    scene:Handle,
    brush:Handle,
    publish_radius:bool,
    settings:BrushSettings,
    view:gesture::View,
    pixels:f32,
    pressure_size:bool,
    pressure_strength:bool,
    pressure_hardness:bool,
    pressure_smooth:bool,
    size_curve:Option<curve::Curve>,
    pressure_curve:Option<curve::Curve>,
    hardness_curve:Option<curve::Curve>,
    smooth_curve:Option<curve::Curve>,
    custom:Option<curve::Curve>,
    preset:i64,
    tilt_strength:f32,
    override_location:bool,
    detail:Option<(ba_sculpt::DyntopoDetail,f32)>,
    multires:bool,
    dynamic_faces:bool,
    random:DabRandom,
    pointer:PointerStream,
}

fn prepare_stroke(e:&mut NativeEngine,k:&Keywords,t:&Targets,first:DabSample,replay_pointer:bool,
    warnings:&mut Vec<String>)->Rna<Result<StrokePlan,&'static str>> {
    let mode = choice(k,"mode","NORMAL", &["NORMAL","INVERT"])?;
    let alternate = choice(k,"brush_toggle","None", &["None","SMOOTH","ERASE","MASK"])?;
    let pen_flip = operator_bool(k,"pen_flip",false)?;
    let ignore_background=(t.invoked() || replay_pointer) && operator_bool(k,"ignore_background_click",false)?;
    let override_location=operator_bool(k,"override_location",false)? || replay_pointer;
    let h = object(e,t)?;
    let base=match brush::brush(e,t)?{
        Some(h)=>h,
        None=>match brush_assets::essentials(e,t,"")?{Some(h)=>h,None=>return Ok(Err("CANCELLED"))},
    };
    let base_kind=e.value(base)?.int("sculpt_tool");
    let temporary=match alternate {
        "SMOOTH" if matches!(base_kind,28|29|34)=>Some("Blur"),
        "SMOOTH" if !matches!(base_kind,19|24|27)=>Some("Smooth"),
        "MASK" if base_kind!=19=>Some("Mask"),
        _=>None,
    };
    let brush=match temporary{
        Some(name)=>brush_assets::essentials(e,t,name)?.unwrap_or(base),
        None=>base,
    };
    let view = gesture::View::from_context(e,t,h)?;
    let picked_face=if e.value(brush)?.int("sculpt_tool")==27 && (mode=="INVERT" || pen_flip || first.pen_flip) {
        let Some((a,b))=view.ray(first.mouse_event.into()) else{return Ok(Err("CANCELLED"));};
        let Some((_,f))=e.sculpt_surface_elements(h,a,b,|p|!view.clips(p))? else{return Ok(Err("CANCELLED"));};
        Some(f)
    }else{None};
    let b = e.value(brush)?;
    let scene_handle=t.scene(e)?;
    let scene=e.value(scene_handle)?;
    let paint=scene.follow("toolsettings").and_then(|v|v.follow("sculpt"));
    let unified=paint.and_then(|v|v.field("paint.unified_paint_settings"));
    let brush_type=b.int("sculpt_tool");
    let color_brush=matches!(brush_type,28|29|34);
    let kind = match brush_type {
        1 => BrushKind::Draw, 3 => BrushKind::Pinch,
        2 => if b.int("smooth_deform_type")==1 {
            BrushKind::SurfaceSmooth{alpha:b.float("surface_smooth_shape_preservation"),beta:b.float("surface_smooth_current_vertex"),
                steps:b.int("surface_smooth_iterations").max(0) as usize}
        }else{BrushKind::Smooth},
        4 => BrushKind::Inflate, 5 => BrushKind::Grab, 6 => BrushKind::Layer(b.float("height")), 8 => BrushKind::Clay,
        11 => BrushKind::Nudge, 12 => BrushKind::Thumb, 16 => BrushKind::Crease,
        13 => BrushKind::SnakeHook{elastic:b.int("snake_hook_deform_type")==1},
        14 => BrushKind::Rotate, 15 => BrushKind::Simplify, 17 => BrushKind::Blob,
        18 => BrushKind::ClayStrips{width:b.float("tip_scale_x"),roundness:b.float("tip_roundness"),
            trim:if b.int("flag")&(1<<26)!=0 {b.float("plane_trim")}else{f32::INFINITY}},
        19 => if b.int("mask_tool")==1 || alternate=="SMOOTH" {BrushKind::MaskSmooth}else{BrushKind::Mask},
        20 => BrushKind::DrawSharp, 31 => BrushKind::EraseDisplacement,
        32 => BrushKind::SmearDisplacement(b.int("smear_deform_type")),
        7 | 9 | 10 | 33 => BrushKind::Plane,
        21 => BrushKind::Elastic{mode:b.int("elastic_deform_type"),volume:b.float("elastic_deform_volume_preservation")},
        22 => BrushKind::Pose(ba_sculpt::PoseBrush{
            mode:b.int("pose_deform_type"),origin:b.int("pose_origin_type"),
            segments:b.int("pose_ik_segments").max(1) as usize,smooth:b.int("pose_smooth_iterations").max(0) as usize,
            offset:b.float("pose_offset"),anchored:b.int("flag2")&(1<<2)!=0,lock_rotation:b.int("flag2")&(1<<5)!=0,
            disconnected_distance:if b.int("flag2")&(1<<3)==0{b.float("disconnected_distance_max")}else{0.},
        }),
        30 => BrushKind::Boundary(ba_sculpt::BoundaryBrush{
            mode:b.int("boundary_deform_type"),falloff:b.int("boundary_falloff_type"),offset:b.float("boundary_offset"),
        }),
        23 => BrushKind::Scrape{angle:b.float("multiplane_scrape_angle"),adaptive:b.int("flag2")&1!=0,
            trim:if b.int("flag")&(1<<26)!=0{b.float("plane_trim")}else{f32::INFINITY}},
        24 => BrushKind::Slide{direction:b.int("slide_deform_type"),relax:alternate=="SMOOTH"},
        25 => BrushKind::ClayThumb,
        26 => BrushKind::Cloth(ba_sculpt::ClothBrush{
            mode:b.int("cloth_deform_type"),planar:b.int("cloth_force_falloff_type")==1,
            area:b.int("cloth_simulation_area_type"),mass:b.float("cloth_mass"),damping:b.float("cloth_damping"),
            limit:b.float("cloth_sim_limit"),falloff:b.float("cloth_sim_falloff"),
            softbody:b.float("cloth_constraint_softbody_strength"),pin:b.int("flag2")&(1<<4)!=0,
        }),
        28 => {
            let colors=if b.int("unified_paint_flags")&8!=0 {unified.unwrap_or(b)}else{b};
            BrushKind::Paint(ColorPaint{primary:colors.floats("color"),secondary:colors.floats("secondary_color"),
                flow:b.float("flow"),wet_mix:b.float("wet_mix"),wet_persistence:b.float("wet_persistence"),
                wet_radius:b.float("wet_paint_radius_factor"),pressure_flags:b.int("paint_flags"),density:b.float("density"),
                blend:b.int("blend"),tip:[b.float("tip_roundness"),b.float("tip_scale_x").max(f32::EPSILON)]})
        }
        29 => BrushKind::Smear(b.int("smear_deform_type")),
        34 => BrushKind::Blur,
        35 => BrushKind::SceneProject{brush_normal:b.int("project_ray_direction_type")==1,bidirectional:b.int("flag2")&(1<<11)!=0,offset:b.float("minimum_distance")},
        27 => {
            let ids=mesh::face_sets(e,h)?.unwrap_or_default();
            let set=if let Some(f)=picked_face {
                e.sculpt_surface_face_sets(h,ids)?.get(f).copied().unwrap_or(1)
            }else{mesh::next_set(&ids)?};
            BrushKind::FaceSet(set)
        }
        // All current RNA brush types and the three migrated planar types are
        // covered. A corrupt brush has no stroke kernel.
        _ => return Ok(Err("CANCELLED")),
    };
    let b = e.value(brush)?;
    let flags = b.int("flag");
    let unify = b.int("unified_paint_flags");
    let ob = e.value(h)?;
    let data = ob.follow("data").ok_or_else(|| ShimError::missing("mesh data"))?;
    if (t.invoked() || replay_pointer) && (ob.int("restrictflag")&1!=0 ||
        (!color_brush && !matches!(kind,BrushKind::Mask|BrushKind::MaskSmooth|BrushKind::FaceSet(_)) && data.follow("key")
            .and_then(|key|key.list("block").nth((ob.int("shapenr")-1) as usize))
            .is_some_and(|key|key.int("flag")&9!=0)))
    {return Ok(Err("CANCELLED"));}
    let multires=e.sculpt_uses_multires(h)?;
    if multires && color_brush {return Ok(Err("CANCELLED"));}
    let displacement_brush=matches!(kind,BrushKind::EraseDisplacement|BrushKind::SmearDisplacement(_));
    if displacement_brush && !multires {return Ok(Err(if t.invoked() || replay_pointer{"CANCELLED"}else{"FINISHED"}));}
    let dyntopo=data.int("flag")&(1<<10)!=0;
    let cloth_target=b.int("deform_target")==1 && !matches!(kind,BrushKind::Cloth(_));
    if dyntopo && color_brush {
        return Ok(Err("CANCELLED"));
    }
    let mut automask=read_automask(e,h,Some(b),paint)?;
    automask.view_eye=view.eye();
    if matches!(kind,BrushKind::Pose(_)) && automask.sets.is_empty(){
        automask.sets=e.sculpt_surface_face_sets(h,mesh::face_sets(e,h)?.unwrap_or_default())?;
    }
    let lock = if unify&1!=0 { unified.is_some_and(|u|u.int("flag")&4!=0) } else { flags&(1<<20)!=0 };
    let size = if unify&1!=0 { unified.unwrap_or(b) } else { b };
    let radius = lock.then(||size.float("unprojected_size")*0.5);
    let base_brush=e.value(base)?;
    let pixel_size=if base_brush.int("unified_paint_flags")&1!=0{unified.unwrap_or(base_brush)}else{base_brush};
    let pixels = if brush!=base{pixel_size.int("size")}else{size.int("size")} as f32*0.5;
    let strength = if unify&2!=0 { unified.unwrap_or(b).float("alpha") } else { b.float("alpha") };
    // Object scale keeps its stored SDNA name.
    let scale = Vec3::from(ob.floats::<3>("size"));
    let scale = Vec3::splat(scale.abs().max_element()) / scale;
    if !scale.is_finite() || radius.is_some_and(|r|!r.is_finite()) { return Err(ShimError::value("singular sculpt brush scale")); }
    let preset = b.int("curve_distance_falloff_preset");
    let custom = b.follow("curve_distance_falloff").and_then(curve::read);
    if preset==0 && custom.is_none() {
        return Ok(Err("CANCELLED"));
    }
    let pressure = |name| b.follow(name).and_then(curve::read);
    let size_curve = pressure("curve_size");
    let pressure_curve = pressure("curve_strength");
    let hardness_curve = pressure("curve_hardness");
    let mesh_sym = data.int("symmetry") as usize & 7;
    let paint_sym = paint.map_or(0,|s|s.int("paint.symmetry_flags"));
    let tile_offset=paint.map_or([0.;3],|s|s.floats::<3>("paint.tile_offset"));
    let tile_offset=std::array::from_fn(|axis|if paint_sym&(16<<axis)!=0{tile_offset[axis]}else{0.});
    let gravity_factor=paint.map_or(0.,|s|s.float("gravity_factor"));
    let gravity=if gravity_factor>0. && !color_brush && !matches!(kind,BrushKind::Smooth|BrushKind::SurfaceSmooth{..}|BrushKind::Mask|BrushKind::MaskSmooth|BrushKind::FaceSet(_)) {
        let down=if let Some(ob)=paint.and_then(|s|s.follow("gravity_object")) {
            let h=e.items(Kind::Object).into_iter().find(|h|h.old()==ob.old())
                .ok_or_else(||ShimError::missing("sculpt gravity object"))?;
            super::super::mesh_edit::object_world_dmat4(e,h)?.z_axis.truncate().as_vec3()
        }else{Vec3::Z};
        (view.world_to_local.transform_vector3(down).normalize_or_zero()*(-gravity_factor)).to_array()
    }else{[0.;3]};
    let radial = data.field("radial_symmetry").and_then(|v|v.bytes().get(..3)?.try_into().ok()).unwrap_or([1;3]);
    let scene_lock = (paint.map_or(0,|v|v.int("flags")) >> 3) as usize & 7;
    let anchored=b.int("stroke_method")==2;
    let grab_pressure=matches!(kind,BrushKind::Grab|BrushKind::Thumb|BrushKind::Rotate|BrushKind::Elastic{..}|BrushKind::SnakeHook{..}|BrushKind::Pose(_)|BrushKind::Boundary(_))
        || matches!(kind,BrushKind::Cloth(b) if b.mode==2);
    let dynamic_pressure=!anchored && !grab_pressure;
    let auto_smooth=if matches!(kind,BrushKind::Smooth|BrushKind::SurfaceSmooth{..}|BrushKind::Mask|BrushKind::MaskSmooth){0.}
        else {b.float("autosmooth_factor")};
    let smooth_curve=(auto_smooth>0. && !grab_pressure && flags&(1<<24)!=0).then(||pressure("curve_auto_smooth"))
        .flatten();
    let plane=matches!(kind,BrushKind::Plane).then(||{
        let old=b.int("sculpt_tool");
        let area=b.float("area_radius_factor");
        let trim=if flags&(1<<26)!=0 {b.float("plane_trim")}else{1.};
        let swap=flags&(1<<1)!=0;
        match old {
            7=>PlaneSettings{height:trim,depth:trim,swap_on_flip:false,area_radius:1.,area_pressure:false},
            9=>PlaneSettings{height:0.,depth:trim,swap_on_flip:swap,area_radius:area,area_pressure:false},
            10=>PlaneSettings{height:trim,depth:0.,swap_on_flip:swap,area_radius:area,area_pressure:false},
            _=>PlaneSettings{
                height:b.float("plane_height"),depth:b.float("plane_depth"),
                swap_on_flip:b.int("plane_inversion_mode")==1,area_radius:area,
                area_pressure:b.int("flag2")&(1<<7)!=0,
            },
        }
    });
    let settings = BrushSettings {
        kind, strength, radius,
        hardness: b.float("hardness"),
        normal_radius: if b.int("ob_mode")==2 { b.float("normal_radius_factor") } else { 1. },
        sculpt_plane: b.int("sculpt_plane"),
        scale: scale.to_array(),
        view: view.world_to_local.transform_vector3(view.view_dir()).normalize_or_zero().to_array(),
        front_only: flags & (1<<27) != 0,
        tube: b.int("falloff_shape") == 1,
        invert_direction: flags & (1<<9) != 0,
        invert_stroke: mode=="INVERT" || pen_flip,
        symmetry: mesh_sym,
        locked: scene_lock,
        original_normal: flags & (1<<15) != 0 && !matches!(kind,BrushKind::Plane),
        original_plane:flags&(1<<6)!=0,
        accumulate: flags & (1<<13) != 0,
        live_normals:multires || data.ptr("key")!=0 || ob.list("modifiers").any(|m|m.int("modifier.mode")&1!=0),
        feather: paint_sym & 8 != 0,
        radial,tile_offset,gravity,auto_smooth,
        discontinuous:anchored || b.int("stroke_method")==4,
        anchored, edge_to_edge:flags&(1<<22)!=0, dynamic_pressure,ignore_background,
        normal_weight:b.float("normal_weight"),
        grab_silhouette:b.int("flag2")&(1<<8)!=0,
        grab_active:flags&(1<<7)!=0,
        rake:b.float("rake_factor"),
        crease_pinch:b.float("crease_pinch_factor"),
        plane_offset:if brush_type==10 {-b.float("plane_offset")}else{b.float("plane_offset")},
        offset_pressure:flags&(1<<16)!=0,
        plane,
        layer_base:if !multires && !dyntopo && matches!(kind,BrushKind::Layer(_)) && flags&(1<<12)!=0 {e.sculpt_layer_base(h)?}else{None},
        limit_positions:if displacement_brush{e.sculpt_multires_limit(h)?}else{Vec::new()},
        paint_tint:if matches!(kind,BrushKind::Paint(_)){paint_tint(e,brush,b,unified)?}else{None},
        texture:e.paint_brush_texture(brush,false)?,
        color_texture:if color_brush{e.paint_brush_texture(brush,true)?}else{None},
        texture_projection:Some(view.brush_projection(pixels)),
        screen_x:view.world_to_local.transform_vector3(view.inverse_view.x_axis.truncate()).normalize_or_zero().to_array(),
        pointer_driven:replay_pointer,
        dash:(replay_pointer && matches!(b.int("stroke_method"),3|5|6))
            .then(||(b.int("dash_samples").max(1) as usize,b.float("dash_ratio"))),
        colors:if color_brush{e.sculpt_stroke_color_input(h)?}else{Vec::new()},
        project_targets:if matches!(kind,BrushKind::SceneProject{..}){project_targets(e,t,h,&view,warnings)?}else{Vec::new()},
        cloth_collisions:if matches!(kind,BrushKind::Cloth(_)) && b.int("flag2")&(1<<6)!=0{filters::cloth_collisions(e,t,h)?}else{None},
        cloth_target,automask,
    };
    let tilt_strength=b.float("tilt_strength_factor")*std::f32::consts::FRAC_PI_2*0.7;
    let detail_flags=paint.map_or(0,|p|p.int("flags"));
    let detail=(dyntopo && !cloth_target && !matches!(brush_type,2|5|6|12|14|19|20|21|22|24|26|27|28|29|30|31|34) && detail_flags&(1<<16)==0 &&
        (detail_flags&((1<<11)|(1<<12))!=0 || matches!(kind,BrushKind::Simplify))).then(||{
        let width=radius.unwrap_or_else(||view.radius(Vec3::from(first.center),pixels));
        (ba_sculpt::DyntopoDetail{
            flags:detail_flags,constant:paint.map_or(3.,|p|p.float("constant_detail")),
            percent:paint.map_or(25.,|p|p.float("detail_percent")),relative:paint.map_or(12.,|p|p.float("detail_size")),
            scale:view.world.transform_vector3(Vec3::splat(0.577_350_26)).length(),pixels,
        },width)
    });
    Ok(Ok(StrokePlan{object:h,scene:scene_handle,brush,publish_radius:brush==base && !lock,settings,view,pixels,
        pressure_size:dynamic_pressure && flags&8!=0,pressure_strength:flags&4!=0,
        pressure_hardness:!grab_pressure && flags&1!=0,
        pressure_smooth:auto_smooth>0. && !grab_pressure && flags&(1<<24)!=0,
        size_curve,pressure_curve,hardness_curve,smooth_curve,custom,preset,tilt_strength,override_location,
        detail,multires,dynamic_faces:dyntopo && detail.is_none(),
        random:DabRandom::new(b,pixels,!anchored && !grab_pressure),
        pointer:PointerStream::new(b,grab_pressure)}))
}

impl StrokePlan {
    fn run(&self,surface:&mut ba_sculpt::SculptSurface,samples:&[DabSample],first_radius:&mut Option<f32>,
        attributes:&mut ba_sculpt::SculptStrokeAttributes,
        preview:Option<(&mut ba_sculpt::SculptStrokeState,&mut ba_sculpt::StrokeRows)>)->Vec<ba_sculpt::SculptPositionChange> {
        let view=&self.view;
        let tilt_normal=|n:Vec3,[x,y]:[f32;2]| {
            if self.tilt_strength==0. || (x==0. && y==0.) || n==Vec3::ZERO { return n; }
            let n=view.world.transform_vector3(n);
            let rx=Quat::from_axis_angle(view.inverse_view.x_axis.truncate().normalize(),y*self.tilt_strength);
            let ry=Quat::from_axis_angle(view.inverse_view.y_axis.truncate().normalize(),x*self.tilt_strength);
            view.world_to_local.transform_vector3(ry*(rx*n)).normalize_or_zero()
        };
        surface.run_chunk(&self.settings,samples,
            |p|mapped(&self.size_curve,p,self.pressure_size), |p|mapped(&self.pressure_curve,p,self.pressure_strength),
            |p|mapped(&self.hardness_curve,p,self.pressure_hardness),
            |d|match (self.preset,self.custom.as_ref()) {
                (0,Some(curve))=>curve.eval(d),
                (1..=9,_)=>ba_sculpt::preset_falloff(self.preset,d),
                // The Blender factor switch leaves the factor unchanged for
                // an unknown on-disk preset.
                _=>1.,
            },
            |p|mapped(&self.smooth_curve,p,self.pressure_smooth),tilt_normal,|p|view.clips(Vec3::from(p)),
            |mouse|view.ray(mouse.into()), |p,d|view.radius(p,if d>0.{d}else{self.pixels}),
            |mouse,p|view.world_to_local.transform_point3(view.win_to_world(mouse.into(),view.world.transform_point3(p))),
            first_radius,self.override_location,attributes,preview)
    }

    fn finish(&self,e:&mut NativeEngine,first_radius:Option<f32>)->Status {
        if self.settings.ignore_background && first_radius.is_none(){return Ok("PASS_THROUGH");}
        if first_radius.is_some() {e.sculpt_store_texture_sampling(self.scene,self.random.sampling);}
        if self.publish_radius && let Some(radius)=first_radius {
            e.sculpt_store_brush_radius(self.scene,self.brush,radius*2.)?;
        }
        Ok("FINISHED")
    }
}

/// The rendered VIEW_3D matrices, in column-major order, and its pixel extent.
#[derive(Clone,Copy,serde::Serialize,serde::Deserialize)]
pub struct StrokeViewport {
    pub view:[f32;16],
    pub window:[f32;16],
    pub size:[f32;2],
}

#[derive(Clone,Default)]
pub struct StrokeContext {
    pub area:Option<Handle>,
    pub region:Option<Handle>,
    pub scene:Option<Handle>,
    pub active_object:Option<Handle>,
    pub selected_objects:Option<Vec<Handle>>,
    pub viewport:Option<StrokeViewport>,
    pub kwargs:Map<String,Value>,
}

/// Pointer coordinates are VIEW_3D region pixels measured from the bottom left.
#[derive(Clone,Copy,Default,serde::Serialize,serde::Deserialize)]
pub struct StrokeSample {
    pub center:[f32;3],
    pub mouse:[f32;2],
    pub mouse_event:[f32;2],
    pub pressure:f32,
    pub size:f32,
    pub time:f32,
    pub pen_flip:bool,
    pub is_start:bool,
    pub tilt:[f32;2],
}

impl StrokeSample {
    fn dab(self)->Rna<DabSample> {
        let Self{center,mouse,mouse_event,pressure,size,time,pen_flip,is_start,tilt}=self;
        if center.into_iter().chain(mouse).chain(mouse_event).chain(tilt)
            .chain([pressure,size,time]).any(|v|!v.is_finite()) ||
            !(0. ..=1.).contains(&pressure) || size<0. || time<0. {
            return Err(ShimError::value("invalid sculpt pointer sample"));
        }
        Ok(DabSample{center,mouse,mouse_event,pressure,size,time,pen_flip,is_start,tilt})
    }
}

pub enum StrokeBegin {
    Preview(InteractiveStroke),
    /// The edited surface does not have a stable viewport vertex correspondence.
    /// Run the regular operator and transport the resulting scene patch.
    TopologyPatch,
    Unavailable,
}

/// Absolute object-space rows changed since the previous update, including any
/// positions restored by the brush. Attribute rows use point-domain indices.
pub struct StrokePreview<'a> {
    pub object:Handle,
    pub vertices:&'a [u32],
    pub positions:&'a [[f32;3]],
    pub normals:&'a [[f32;3]],
    pub masks:&'a [(u32,f32)],
    pub colors:&'a [(u32,[f32;4])],
}

type StrokeWrites=Option<(Vec<ba_sculpt::SculptPositionChange>,ba_sculpt::SculptStrokeAttributes)>;
type ReturnSurface=Box<dyn FnOnce(&mut NativeEngine,ba_sculpt::SculptSurface,StrokeWrites)->Rna<()>+Send>;

pub struct InteractiveStroke {
    targets:Targets,
    stamp:(u64,u64,i32,u32),
    staged_brush:bool,
    plan:StrokePlan,
    surface:ba_sculpt::SculptSurface,
    return_surface:ReturnSurface,
    state:ba_sculpt::SculptStrokeState,
    first:Option<DabSample>,
    first_radius:Option<f32>,
    rows:ba_sculpt::StrokeRows,
    dabs:Vec<DabSample>,
}

impl InteractiveStroke {
    pub fn begin(e:&mut NativeEngine,context:StrokeContext,brush_operator:&str,first_sample:StrokeSample)->Rna<StrokeBegin> {
        let operator=brush_operator.strip_prefix("bpy.ops.").unwrap_or(brush_operator);
        if operator!="sculpt.brush_stroke" {return Ok(StrokeBegin::Unavailable);}
        let op=super::super::extension(operator).ok_or_else(||ShimError::missing(operator))?;
        let StrokeContext{area,region,scene,active_object,selected_objects,viewport,kwargs}=context;
        if let Some(key)=kwargs.keys().find(|k|!op.keys.contains(&k.as_str())){
            return Err(ShimError::rna_type(format!(
                "bpy.ops.sculpt.brush_stroke: Unknown operator argument '{key}' (unexpected keyword argument)"
            )));
        }
        if kwargs.contains_key("stroke") {
            return Err(ShimError::rna_type("interactive sculpt stroke already supplies the 'stroke' argument"));
        }
        let explicit_selected=selected_objects.is_some();
        let mut targets=Targets{area,region,scene,override_active:active_object,selected:selected_objects,
            explicit_selected,..Targets::default()};
        if let Some(viewport)=viewport {
            targets.members.insert("viewport".into(),Member::Value(serde_json::json!(viewport)));
        }
        if !poll(e,&targets,"SCULPT"){return Ok(StrokeBegin::Unavailable);}
        let first=DabSample{is_start:true,..first_sample.dab()?};
        // A fallback Essentials brush can require an asset append. Read its
        // settings in a discarded transaction, never publishing it in preview.
        let staged_brush=brush::brush(e,&targets)?.is_none() ||
            matches!(kwargs.get("brush_toggle").and_then(Value::as_str),Some("SMOOTH"|"MASK"));
        let mut warnings=Vec::new();
        let prepared=if staged_brush {
            let mut prepared=None;
            let rollback=e.transaction(|e|{
                prepared=Some(prepare_stroke(e,&kwargs,&targets,first,true,&mut warnings)?);
                Err::<(),_>(ShimError::invalid("discard temporary sculpt brush assets"))
            });
            match prepared {Some(plan)=>plan,None=>{rollback?;unreachable!()}}
        }else{prepare_stroke(e,&kwargs,&targets,first,true,&mut warnings)?};
        let Ok(plan)=prepared else{return Ok(StrokeBegin::Unavailable);};
        if plan.detail.is_some() || plan.multires || plan.dynamic_faces {return Ok(StrokeBegin::TopologyPatch);}
        let (surface,return_surface)=e.sculpt_preview_surface(plan.object)?;
        Ok(StrokeBegin::Preview(Self{targets,stamp:Self::stamp(e),staged_brush,plan,surface,
            return_surface:Box::new(return_surface),state:Default::default(),first:Some(first),
            first_radius:None,rows:Default::default(),dabs:Vec::new()}))
    }

    fn stamp(e:&NativeEngine)->(u64,u64,i32,u32) {
        (e.file_generation(),e.doc_generation(),e.frame(),e.subframe().to_bits())
    }

    pub fn update(&mut self,e:&mut NativeEngine,samples:&[StrokeSample])->Rna<StrokePreview<'_>> {
        if Self::stamp(e)!=self.stamp {return Err(ShimError::invalid("the sculpt context changed during the stroke"));}
        self.evaluate(samples,false)?;
        let ba_sculpt::StrokeRows{vertices,positions,normals,masks,colors}=&self.rows;
        Ok(StrokePreview{object:self.plan.object,vertices,positions,normals,masks,colors})
    }

    fn evaluate(&mut self,samples:&[StrokeSample],release:bool)->Rna<()> {
        let mut input=Vec::with_capacity(samples.len()+usize::from(self.first.is_some()));
        input.extend(self.first.take());
        for sample in samples {
            let dab=DabSample{is_start:false,..sample.dab()?};
            let previous=input.last().copied().or(self.plan.pointer.previous);
            if previous.is_some_and(|p|dab.time<p.time) {
                return Err(ShimError::value("sculpt pointer timestamps must be nondecreasing"));
            }
            input.push(dab);
        }
        self.rows.vertices.clear();
        self.rows.positions.clear();
        self.rows.normals.clear();
        self.rows.masks.clear();
        self.rows.colors.clear();
        let plan=&mut self.plan;
        self.dabs.clear();
        plan.pointer.push(input,plan.pixels,&plan.size_curve,plan.pressure_size,&mut self.dabs)?;
        if release {plan.pointer.finish_line(plan.pixels,&plan.size_curve,&mut self.dabs)?;}
        if !self.dabs.is_empty(){
            plan.random.apply(&mut self.dabs,&mut plan.settings,plan.pixels,&plan.size_curve)?;
            plan.run(&mut self.surface,&self.dabs,&mut self.first_radius,&mut Default::default(),
                Some((&mut self.state,&mut self.rows)));
        }
        Ok(())
    }

    pub fn commit(mut self,e:&mut NativeEngine)->Rna<&'static str> {
        if Self::stamp(e)!=self.stamp {return Err(ShimError::invalid("the sculpt context changed before commit"));}
        self.evaluate(&[],true)?;
        let Self{targets,staged_brush,mut plan,mut surface,return_surface,state,first_radius,..}=self;
        let mut attributes=ba_sculpt::SculptStrokeAttributes::default();
        let rows=surface.finish_interactive(state,&plan.settings,first_radius.is_some(),&mut attributes);
        if first_radius.is_none() {
            return_surface(e,surface,None)?;
            return plan.finish(e,None);
        }
        e.transaction(|e|{
            e.editor_undo_ensure_baseline()?;
            let before=e.checkpoint();
            return_surface(e,surface,Some((rows,attributes)))?;
            if staged_brush && plan.publish_radius && e.value(plan.brush).is_err() {
                plan.brush=brush_assets::essentials(e,&targets,"")?.ok_or_else(||ShimError::missing("sculpt brush"))?;
            }
            let status=plan.finish(e,first_radius)?;
            if e.authored_changed_since(&before) {e.editor_undo_push()?;}
            Ok(status)
        })
    }

    pub fn cancel(mut self,e:&mut NativeEngine) {
        if Self::stamp(e)==self.stamp {
            self.surface.cancel_interactive(self.state);
            let _=(self.return_surface)(e,self.surface,None);
        }
    }
}

pub(super) fn pivot(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let mode=choice(k,"mode","UNMASKED",&["ORIGIN","UNMASKED","BORDER","ACTIVE","SURFACE"])?;
    let h=object(e,t)?;
    let ob=e.value(h)?;
    if ob.int("restrictflag")&1!=0 {return Ok("CANCELLED");}
    let data=ob.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    let mirror=data.int("symmetry") as usize&7;
    let pick=if matches!(mode,"ACTIVE"|"SURFACE") {
        let event=t.invoked().then(||paint_curve::event_drag(t)).flatten();
        let p=match event {
            Some((p,_))=>p,
            None=>glam::Vec2::new(number(k,"mouse_x",0.,0.,f32::MAX.into())?,number(k,"mouse_y",0.,0.,f32::MAX.into())?),
        };
        Some((gesture::View::from_context(e,t,h)?,p))
    } else {None};
    e.sculpt_position_pivot(h,|surface,previous| {
        if let Some((view,p))=&pick {
            let (a,b)=view.ray(*p)?;
            if mode=="ACTIVE" {
                return surface.vertex_under_ray(a,b,|p|!view.clips(p)).map(|v|surface.position_at(v));
            }
            return surface.surface_under_ray(a,b,|p|!view.clips(p)).map(|p|p.to_array());
        }
        Some(if mode=="ORIGIN" {[0.;3]} else {surface.average_pivot(previous,mirror,mode=="BORDER")})
    })?;
    Ok("FINISHED")
}

pub(super) fn optimize(e: &mut NativeEngine, _: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    e.sculpt_rebuild_index(object(e,t)?)?;
    Ok("FINISHED")
}
