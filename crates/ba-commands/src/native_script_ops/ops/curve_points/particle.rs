use super::*;
use super::super::blender_random::{BlenderRandom, seed};

fn system(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    if let Some(h) = t.particle_system { return Ok(Some(h)); }
    t.active(e).map(|h| e.active_particle_system(h)).transpose().map(Option::flatten)
}

pub(super) fn has_system(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    system(e,t).is_ok_and(|s| s.is_some())
}

pub(super) fn object_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") == 0 && v.ptr("id.lib") == 0 && v.ptr("particlesystem.first") != 0))
}

pub(super) fn toggle_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("type") == 1
        && (v.ptr("particlesystem.first")!=0 || v.list("modifiers").any(|m|matches!(m.ty(),"ClothModifierData"|"SoftbodyModifierData")))
        && v.follow("data").is_some_and(|d| d.ptr("id.lib") == 0 && d.ptr("id.override_library") == 0)))
}

pub(super) fn edit_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some(ob)=t.active(e).filter(|&h|e.value(h).is_ok_and(|v|v.int("mode")&32!=0)) else{return false;};
    let Ok(Some(system))=e.active_particle_system(ob) else{return false;};
    let Ok(scene)=t.scene(e) else{return false;};
    e.particle_edit_uses_hair(ob,system,scene).unwrap_or(false)
}

pub(super) fn view_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e,t,mode) && viewport_region(e,t).is_some()
}

pub(super) fn boid(e: &mut NativeEngine, t: &Targets, states: bool, action: &str) -> Rna<&'static str> {
    let part = if let Some(h) = t.member("particle_settings") { Some(h) }
        else { system(e,t)?.map(|h| e.ptr(h,"settings")).transpose()?.flatten() };
    let Some(part) = part else { return Ok(CANCELLED); };
    Ok(done(e.particle_boid_list_edit(part,states,action)?))
}

pub(super) fn list(e: &mut NativeEngine, t: &Targets, targets: bool, action: &str) -> Rna<&'static str> {
    let Some(h)=super::super::particles::context_system(e,t)? else{return Ok(CANCELLED);};
    if targets { e.particle_target_list_edit(h,action)?; }
    else { e.particle_instance_weight_edit(h,action)?; }
    Ok(FINISHED)
}

pub(super) fn new_settings(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let Some(h) = system(e,t)? else { return Ok(CANCELLED); };
    e.replace_particle_settings(h)?;
    Ok(FINISHED)
}

pub(super) fn remove_all(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let Some(ob) = t.active(e) else { return Ok(CANCELLED); };
    e.remove_particle_systems(ob,false)?;
    Ok(FINISHED)
}

pub(super) fn toggle(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let Some(ob) = t.active(e) else { return Ok(CANCELLED); };
    let enter = e.value(ob)?.int("mode") & 32 == 0;
    e.set_particle_edit_mode(ob,enter)?;
    Ok(FINISHED)
}

pub(super) fn clear(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let Some(ob) = t.active(e) else { return Ok(CANCELLED); };
    let Some(h) = e.active_particle_system(ob)? else { return Ok(CANCELLED); };
    e.clear_particle_hair_edits(h)?;
    Ok(FINISHED)
}

pub(super) fn selection(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (action, op) = match op {
        "ALL" | "ROOTS" | "TIPS" => (choice(a,"action",if op == "ALL" { "TOGGLE" } else { "SELECT" },&["TOGGLE","SELECT","DESELECT","INVERT"])?, op),
        "HIDE" => (if boolean(a,"unselected",false)? { "UNSELECTED" } else { "SELECTED" },op),
        "REVEAL" => (if boolean(a,"select",true)? { "SELECT" } else { "DESELECT" },op),
        "RANDOM" => (choice(a,"action","SELECT",&["SELECT","DESELECT"])?,
            if choice(a,"type","HAIR",&["HAIR","POINTS"])? == "HAIR" { "RANDOM_HAIR" } else { "RANDOM_POINTS" }),
        _ => ("SELECT",op),
    };
    let mut rng = BlenderRandom::hashed(seed(a)?);
    let ratio = number(a,"ratio",0.5,0.,1.)?;
    let mut random=||rng.probability()<ratio;
    let Some(h)=system(e,t)? else{return Ok(CANCELLED);};
    let changed=e.particle_hair_selection_edit(h,op,action,&mut random)?;
    Ok(done(op != "TIPS" || changed))
}

pub(super) fn geometry(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let Some(h) = system(e,t)? else { return Ok(CANCELLED); };
    let (op, count, factor, strength) = match op {
        "DELETE" => (if choice(a,"type","PARTICLE",&["PARTICLE","KEY"])? == "KEY" { "DELETE_KEYS" } else { op },0,0.,0.),
        "REKEY" => (op,super::count(a,"keys_number",2,2,i32::MAX as u32)?,0.,0.),
        "REMOVE_DOUBLES" => (op,0,number(a,"threshold",0.0002,0.,f64::from(f32::MAX))?,0.),
        "WEIGHT" => {
            let scene = e.value(t.scene(e)?)?;
            let particle = scene.follow("toolsettings").and_then(|v| v.field("particle"));
            let strength = particle.and_then(|p| p.field("brush").and_then(|b| b.at(p.int("brushtype").max(0) as usize)))
                .map_or(0.5, |brush| brush.float("strength"));
            (op,0,number(a,"factor",1.,0.,1.)?,strength)
        }
        _ => (op,0,0.,0.),
    };
    Ok(done(e.particle_hair_geometry_edit(h,op,count,factor,strength)?))
}

pub(super) fn pick(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets) -> Rna<&'static str> {
    let view = super::super::viewport::Viewport::from_context(e,t)?;
    let mouse = if t.invoked() { super::curve::event(t).map(|(point,_)|point.to_array()) } else { None };
    let mouse = mouse.or(a.get("location").map(|v| numbers(v,"location")).transpose()?).unwrap_or([0.; 2]);
    let projection=view.perspective.to_cols_array_2d();
    let size=view.size.to_array();
    let select=!boolean(a,"deselect",false)?;
    let visible=|e:&NativeEngine,object,inverse,point|view.visible_on(e,object,inverse,point);
    let Some(h)=system(e,t)? else{return Ok(CANCELLED);};
    e.particle_select_hair_at(h,projection,size,mouse,select,visible)?;
    Ok(FINISHED)
}

pub(super) fn brush_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    if !view_poll(e,t,mode){return false;}
    let workspace=t.member("workspace").or_else(||e.screen_workspace(t.member("window")));
    workspace.and_then(|w|e.value(w).ok()).and_then(|w|w.list("tools")
        .find(|t|t.int("space_type")==1 && t.int("mode")==15))
        .is_some_and(|tool|{
            if let Some(runtime)=tool.follow("runtime"){return runtime.int("flag")&2!=0;}
            matches!(tool.string("idname").strip_prefix("builtin_brush."),
                Some("Comb"|"Cut"|"Length"|"Puff"|"Add"|"Smooth"|"Weight"))
        })
}

pub(super) fn brush(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets)->Rna<&'static str> {
    let scene=t.scene(e)?;
    let view=super::super::viewport::Viewport::from_context(e,t)?;
    let samples=a.get("stroke").map(|a|a.as_array().ok_or_else(||ShimError::value("'stroke' must be a sequence"))).transpose()?;
    let stroke=if let Some(samples)=samples {
        samples.iter().map(|sample|sample.get("mouse").map(|v|numbers(v,"mouse")).transpose().map(|v|v.unwrap_or([0.;2])))
            .collect::<Rna<Vec<[f32;2]>>>()?
    } else if let Some(path)=t.member_value("event").and_then(|e|e.get("path")).and_then(Value::as_array) {
        path.iter().map(|sample| {
            let read=|axis| sample.get(axis).and_then(Value::as_f64).map(|v|v as f32).filter(|v|v.is_finite())
                .ok_or_else(||ShimError::value("particle brush path expects finite x/y samples"));
            Ok([read("x")?,read("y")?])
        }).collect::<Rna<Vec<_>>>()?
    } else if let Some((start,end))=super::curve::event(t) {
        if start==end {vec![start.to_array()]} else {vec![start.to_array(),end.to_array()]}
    } else {Vec::new()};
    let projection=view.perspective.to_cols_array_2d();
    let size=view.size.to_array();
    let flip=boolean(a,"pen_flip",false)?;
    let visible=|e:&NativeEngine,object,inverse,point|view.visible_on(e,object,inverse,point);
    let Some(h)=system(e,t)? else {return Ok(CANCELLED);};
    Ok(done(e.particle_brush_stroke(h,scene,projection,size,&stroke,flip,visible,|m|view.clipped_ray(m))?))
}

pub(super) fn copy_poll(e: &NativeEngine,t:&Targets,_:&str)->bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib")==0 && v.ptr("particlesystem.first")!=0))
}

pub(super) fn copy(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets,w:&mut Vec<String>,duplicate:bool)->Rna<&'static str> {
    let Some(ob)=t.active(e) else {return Ok(CANCELLED);};
    if duplicate {
        let Some(source)=system(e,t)? else{return Ok(CANCELLED);};
        e.copy_particle_system_to(source,ob,false,boolean(a,"use_duplicate_settings",false)?,0)?;
        return Ok(FINISHED);
    }
    let active=boolean(a,"use_active",false)?;
    let world=choice(a,"space","OBJECT",&["OBJECT","WORLD"])?=="WORLD";
    let remove=boolean(a,"remove_target_particles",true)?;
    let sources=if active {system(e,t)?.into_iter().collect()} else {e.collection_items(ob,"particle_systems")?};
    let (mut done,mut failed)=(0,0);
    for dest in t.selected(e)?.into_iter().filter(|&dest|dest!=ob) {
        let value=e.value(dest)?;
        if value.ptr("id.lib")!=0 {continue;}
        if value.int("type")!=1 || value.follow("data").is_none_or(|d|d.ptr("id.lib")!=0) {
            failed+=1;
            continue;
        }
        let result=e.transaction(|engine| {
            if remove {engine.remove_particle_systems(dest,true)?;}
            for (i,&source) in sources.iter().enumerate() {engine.copy_particle_system_to(source,dest,world,false,i)?;}
            Ok(())
        });
        match result {Ok(())=>done+=1,Err(err)=>{failed+=1;w.push(err.to_string());}}
    }
    if done==0 {return Err(ShimError::invalid(format!("Copy particle systems to selected: {done} done, {failed} failed")));}
    if failed>0 {w.push(format!("Copy particle systems to selected: {done} done, {failed} failed"));}
    Ok(FINISHED)
}

pub(super) fn mirror_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    edit_poll(e,t,mode) && system(e,t).ok().flatten().and_then(|h|e.value(h).ok()).and_then(|v|v.follow("part"))
        .is_some_and(|v|v.int("from")==1)
}

pub(super) fn mirror(e:&mut NativeEngine,t:&Targets)->Rna<&'static str> {
    let Some(h)=system(e,t)? else {return Ok(CANCELLED);};
    e.particle_mirror_hair(h)?;
    Ok(FINISHED)
}

pub(super) fn shape_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    edit_poll(e,t,mode) && t.scene(e).ok().and_then(|h|e.value(h).ok()).and_then(|v|v.follow("toolsettings"))
        .and_then(|v|v.field("particle")).and_then(|v|v.follow("shape_object")).is_some_and(|v|v.int("type")==1)
}

pub(super) fn shape(e:&mut NativeEngine,t:&Targets,w:&mut Vec<String>)->Rna<&'static str> {
    let Some(h)=system(e,t)? else {return Ok(CANCELLED);};
    Ok(done(e.particle_shape_cut(h,t.scene(e)?,w)?))
}

pub(super) fn attachment(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets, connect: bool) -> Rna<&'static str> {
    let Some(object) = t.active(e) else { return Ok(CANCELLED); };
    let all = boolean(a,"all",false)?;
    let systems = if all { e.collection_items(object,"particle_systems")? } else { e.active_particle_system(object)?.into_iter().collect() };
    let mut changed = false;
    for h in systems {
        if connect { changed |= e.particle_connect_hair(h)?; }
        else { e.particle_disconnect_hair(h)?; }
    }
    Ok(done(!connect || changed))
}
