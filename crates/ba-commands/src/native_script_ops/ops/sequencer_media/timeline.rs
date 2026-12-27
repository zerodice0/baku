use super::*;
use std::collections::{HashMap, HashSet};

pub(super) fn connect<const CONNECT:bool>(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let chosen=strips(e,t)?.into_iter().filter(Strip::selected).map(|r|r.h).collect::<Vec<_>>();
    Ok(if e.vse_connection_edit(parent(e,t)?,&chosen,CONNECT,CONNECT&&operator_bool(p,"toggle",true)?)?{FINISHED}else{CANCELLED})
}
pub(super) fn meta(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    Ok(if e.vse_toggle_meta(editor(e,t)?)?{FINISHED}else{CANCELLED})
}
pub(super) fn slip(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let cursor=if operator_bool(p,"use_cursor_position",false)?{
        event_point(t,false).map(|point|View::get(e,t).map(|view|view.to_view(point))).transpose()?
    }else{None};
    let picked=if let Some([x,y])=cursor {
        let mut chosen=HashSet::new();
        if let Some(row)=strips(e,t)?.iter().find(|r|{let b=r.rect();(b[0]..=b[1]).contains(&x)&&(b[2]..=b[3]).contains(&y)}){
            chosen.insert(row.h.old());
            if !operator_bool(p,"ignore_connections",false)?{
                chosen.extend(e.value(row.h)?.list("connections").map(|c|c.ptr("strip_ref")));
            }
        }
        Some(chosen)
    }else{None};
    super::super::vse::slip(e,p,t,picked.as_ref())
}
pub(super) fn split_multicam(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(mut strip)=active(e,t)? else{return Ok(CANCELLED);};
    let camera=operator_int(p,"camera",1)?.clamp(1,32);
    let value=e.value(strip)?;
    if value.int("multicam_source")==i64::from(camera)||value.int("channel")<=i64::from(camera){return Ok(FINISHED);}
    let frame=e.value(scene(e,t)?)?.int("r.cfra") as i32;
    if let Some(right)=super::super::vse::split_strip(e,strip,frame,false)?{
        e.set_json(strip,"select",json!(false))?;
        e.set_json(right,"select",json!(true))?;
        let editor=editor(e,t)?;
        e.set_ptr(editor,"active_strip",Some(right))?;
        strip=right;
    }
    e.set_i32(strip,"multicam_source",camera)?;
    Ok(FINISHED)
}
pub(super) fn swap_inputs(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)? else{return Ok(CANCELLED);};
    if !e.vse_swap_inputs(h)?{ return Err(ShimError::value("Strip needs two inputs to swap")); }
    Ok(FINISHED)
}
pub(super) fn swap_data(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let rows=strips(e,t)?;
    let chosen=rows.iter().filter(|r|r.selected()).map(|r|r.h).collect::<Vec<_>>();
    let [a,b]=chosen.as_slice() else {return Err(ShimError::value("Please select two strips"));};
    e.vse_swap_data(*a,*b)?;
    Ok(FINISHED)
}
pub(super) fn offset_clear(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let rate=fps(e.value(scene(e,t)?)?);
    for r in strips(e,t)?.into_iter().filter(|r|r.selected()&&!r.locked&&r.ty<8) {
        let v=e.value(r.h)?;
        let start=v.float("start");
        let end=start+content_length(v,rate) as f32;
        e.vse_handles(r.h,[start,end])?;
    }
    Ok(FINISHED)
}
pub(super) fn deprecated_scene_range(_: &mut NativeEngine,_:&Map<String,Value>,_:&Targets,_:&mut Vec<String>)->Rna<&'static str>{Ok(CANCELLED)}

pub(super) fn dimensions(e:&NativeEngine,t:&Targets,h:Handle)->Rna<[f64;2]>{
    let sc=e.value(scene(e,t)?)?;
    let s=e.value(h)?;
    let source=s.follow("scene").filter(|_|s.int("flag")&(1<<30)==0);
    let image=s.follow("data").and_then(|d|{
        let index=if s.int("type")==0{ba_core::dom::vse::source_frame(s,fps(sc),sc.int("r.cfra") as f64).round().max(0.) as usize}else{0};
        d.array("stripdata").nth(index.min(d.int("stripdata_num").max(1) as usize-1))
    });
    let size=if let Some(v)=source{[v.int("r.xsch"),v.int("r.ysch")]}
        else if let Some(v)=image{[v.int("orig_width"),v.int("orig_height")]}
        else if let Some(v)=s.follow("clip"){[0,1].map(|i|v.field("lastsize").and_then(|f|f.at(i)).and_then(|f|f.bytes().try_into().ok()).map(i32::from_le_bytes).map_or(0,i64::from))}
        else if s.int("type")==28&&let Some(v)=s.follow("effectdata"){[v.int("width"),v.int("height")]}
        else{[sc.int("r.xsch"),sc.int("r.ysch")]};
    Ok(size.map(|n|n as f64))
}
fn clear_transform(e:&mut NativeEngine,h:Handle,what:&str)->Rna<()>{
    let Some(tr)=e.ptr(h,"transform")? else{return Ok(());};
    if matches!(what,"ALL"|"POSITION"){e.set_json(tr,"offset_x",json!(0.))?;e.set_json(tr,"offset_y",json!(0.))?;}
    if matches!(what,"ALL"|"SCALE"){e.set_json(tr,"scale_x",json!(1.))?;e.set_json(tr,"scale_y",json!(1.))?;}
    if matches!(what,"ALL"|"ROTATION"){e.set_json(tr,"rotation",json!(0.))?;}
    Ok(())
}
pub(super) fn transform_clear(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let what=choice(p,"property","ALL",&["ALL","POSITION","SCALE","ROTATION"])?;
    for r in strips(e,t)?.into_iter().filter(|r|r.selected()&&r.ty!=4){clear_transform(e,r.h,what)?;}
    Ok(FINISHED)
}
pub(super) fn transform_fit(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let how=choice(p,"fit_method","FIT",&["FIT","FILL","STRETCH","ORIGINAL"])?;
    let sc=e.value(scene(e,t)?)?;
    let size=[sc.int("r.xsch") as f64,sc.int("r.ysch") as f64];
    for r in strips(e,t)?.into_iter().filter(|r|r.selected()&&r.ty!=4){
        let [w,h]=dimensions(e,t,r.h)?;
        if w<=0.||h<=0.{continue;}
        let [x,y]=[size[0]/w,size[1]/h];
        let scale=match how{"FIT"=>[x.min(y);2],"FILL"=>[x.max(y);2],"STRETCH"=>[x,y],_=>[1.;2]};
        if let Some(tr)=e.ptr(r.h,"transform")?{e.set_json(tr,"scale_x",json!(scale[0]))?;e.set_json(tr,"scale_y",json!(scale[1]))?;}
    }
    Ok(FINISHED)
}
pub(super) fn rendersize(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)? else{return Ok(CANCELLED);};
    if e.value(h)?.int("type")==4{return Ok(CANCELLED);}
    let [w,hgt]=dimensions(e,t,h)?;
    if w<=0.||hgt<=0.{return Ok(CANCELLED);}
    let sc=scene(e,t)?;
    e.set_json(sc,"render.resolution_x",json!(w as i32))?;
    e.set_json(sc,"render.resolution_y",json!(hgt as i32))?;
    clear_transform(e,h,"POSITION")?;clear_transform(e,h,"SCALE")?;
    Ok(FINISHED)
}

pub(super) fn enable_proxies(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let mut sizes=0;
    for (i,key) in ["proxy_25","proxy_50","proxy_75","proxy_100"].into_iter().enumerate(){if operator_bool(p,key,false)?{sizes|=1<<i;}}
    let overwrite=operator_bool(p,"overwrite",false)?;
    for r in strips(e,t)?.into_iter().filter(|r|r.selected()&&matches!(r.ty,0|3)){
        e.vse_proxy_configure(r.h,sizes,overwrite)?;
    }
    Ok(FINISHED)
}
pub(super) fn separate_images(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let len=operator_int(p,"length",1)?.max(1);
    let rate=fps(e.value(scene(e,t)?)?);
    for r in strips(e,t)?.into_iter().filter(|r|r.selected()&&r.ty==0){
        let filenames=e.vse_array(r.h,"elements")?;
        if filenames.len()<2{continue;}
        let directory=e.value(r.h)?.follow("data").map(|d|d.string("dirpath")).unwrap_or_default().to_owned();
        let owner=e.vse_parent(r.h)?;
        let mut at=r.range[0];
        for frame in r.range[0]..r.range[1] {
            let index=ba_core::dom::vse::source_frame(e.value(r.h)?,rate,f64::from(frame)).floor().max(0.) as usize;
            let Some(element)=filenames.get(index)else{continue;};
            let Some(name)=element["filename"].as_str()else{continue;};
            let copy=e.vse_duplicate_for_split(r.h)?;
            e.vse_replace_images(copy,&directory,&[name],[element["orig_width"].as_u64().unwrap_or(0) as u32,element["orig_height"].as_u64().unwrap_or(0) as u32])?;
            e.set_json(copy,"content_start",json!(at))?;
            e.set_json(copy,"content_trim_start",json!(0))?;
            e.set_json(copy,"content_trim_end",json!(0))?;
            e.vse_handles(copy,[at as f32,at.saturating_add(len) as f32])?;
            at=at.saturating_add(len);
        }
        e.vse_remove_strip(owner,r.h)?;
    }
    Ok(FINISHED)
}

fn new_scene_id(e:&mut NativeEngine,source:Handle,p:&Map<String,Value>,default_name:&str)->Rna<Handle>{
    let kind=choice(p,"type","NEW",&["NEW","EMPTY","LINK_COPY","FULL_COPY"])?;
    let name=e.value(source)?.id_name().to_owned();
    match kind {
        "NEW"=>e.create(Kind::Scene,default_name),
        "EMPTY"=>e.copy_empty_scene(source,&name),
        "LINK_COPY"=>e.vse_scene_copy(source,false),
        _=>e.vse_scene_copy(source,true),
    }
}
pub(super) fn new_scene(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(strip)=active(e,t)? else{return Ok(CANCELLED);};
    let Some(source)=e.ptr(strip,"scene")? else{return Ok(CANCELLED);};
    let new=new_scene_id(e,source,p,"Scene")?;
    e.vse_set_link(strip,"scene",Some(new))?;
    Ok(FINISHED)
}
pub(super) fn change_scene(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(strip)=active(e,t)? else{return Ok(CANCELLED);};
    let name=operator_string(p,"scene","")?;
    let current=scene(e,t)?;
    let replacement=if name.is_empty(){e.items(Kind::Scene).into_iter().find(|h|*h!=current)}else{e.find(Kind::Scene,name).ok().filter(|h|*h!=current)};
    let Some(new)=replacement else{return Err(ShimError::missing("Scene not found"));};
    e.vse_set_link(strip,"scene",Some(new))?;
    Ok(FINISHED)
}
pub(super) fn add_scene_new(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let current=scene(e,t)?;
    let source=new_scene_id(e,current,p,"Scene")?;
    let name=e.value(source)?.id_name().to_owned();
    add(e,p,t,"SCENE",&name,Some(source),None,0)?;
    Ok(FINISHED)
}
pub(super) fn add_movieclip(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let name=operator_string(p,"clip","")?;
    if name.is_empty()&&t.invoked(){return Ok("INTERFACE");}
    let source=if name.is_empty(){e.items(Kind::MovieClip).into_iter().next()}else{e.find(Kind::MovieClip,name).ok()};
    let Some(source)=source else{return Err(ShimError::missing("Movie clip not found"));};
    let name=e.value(source)?.id_name().to_owned();
    add(e,p,t,"MOVIECLIP",&name,Some(source),None,0)?;
    Ok(FINISHED)
}
pub(super) fn add_mask(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let name=operator_string(p,"mask","")?;
    if name.is_empty()&&t.invoked(){return Ok("INTERFACE");}
    let source=if name.is_empty(){e.items(Kind::Mask).into_iter().next()}else{e.find(Kind::Mask,name).ok()}.ok_or_else(||ShimError::missing("Mask not found"))?;
    let name=e.value(source)?.id_name().to_owned();
    add(e,p,t,"MASK",&name,Some(source),None,0)?;
    Ok(FINISHED)
}
pub(super) fn add_scene(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() && !p.contains_key("scene") { return Ok("INTERFACE"); }
    let name = if let Some(name) = p.get("scene").and_then(Value::as_str).filter(|s| !s.is_empty()) {
        name.to_owned()
    } else {
        let Some(first) = e.document().ids("SC").next() else { return Ok(CANCELLED); };
        first.id_name().to_owned()
    };
    let source = e.find(Kind::Scene, &name)?;
    add(e, p, t, "SCENE", &name, Some(source), None, 0)?;
    Ok(FINISHED)
}

pub(super) fn add_effect(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() && !p.contains_key("type") { return Ok(CANCELLED); }
    let kind = operator_string(p, "type", "CROSS")?;
    let (name, count) = match kind {
        "CROSS" => ("Crossfade", 2),
        "GAMMA_CROSS" => ("Gamma Crossfade", 2),
        "ADD" => ("Add", 2),
        "SUBTRACT" => ("Subtract", 2),
        "MULTIPLY" => ("Multiply", 2),
        "ALPHA_OVER" => ("Alpha Over", 2),
        "ALPHA_UNDER" => ("Alpha Under", 2),
        "OVER_DROP" => ("Effect", 2),
        "COLORMIX" => ("Color Mix", 2),
        "WIPE" => ("Wipe", 2),
        "GLOW" => ("Glow", 1),
        "SPEED" => ("Speed", 1),
        "GAUSSIAN_BLUR" => ("Gaussian Blur", 1),
        "TRANSFORM" => ("Effect", 1),
        "COLOR" => ("Color", 0),
        "MULTICAM" => ("Multicam", 0),
        "ADJUSTMENT" => ("Adjustment", 0),
        "TEXT" => ("Text", 0),
        "COMPOSITOR" => ("Compositor", 0),
        _ => return Err(ShimError::value("invalid sequencer effect type")),
    };
    let sc = scene(e, t)?;
    e.vse_editor_create(sc)?;
    let rows = strips(e, t)?;
    let mut inputs = [None; 2];
    if count != 0 || kind == "COMPOSITOR" {
        let selected = rows.iter().filter(|s| s.ty != 4 && s.selected()).collect::<Vec<_>>();
        let count = if kind == "COMPOSITOR" { selected.len().min(2) } else { count };
        let explicit = p.contains_key("input1") || p.contains_key("input2");
        if explicit {
            for (i, field) in ["input1", "input2"].into_iter().enumerate() {
                if let Some(label) = p.get(field).and_then(Value::as_str) {
                    inputs[i] = rows.iter().find_map(|s| {
                        (e.value(s.h).ok().map(ba_core::dom::vse::name) == Some(label)).then_some(s.h)
                    });
                }
            }
        } else {
            if selected.len() != count {
                return Err(ShimError::value(if count == 1 {
                    "Exactly one selected strip with video content is needed"
                } else {
                    "Exactly two selected strips with video content are needed"
                }));
            }
            for (slot, row) in inputs.iter_mut().zip(selected) { *slot = Some(row.h); }
            if let [Some(first), Some(second)] = inputs {
                let reverse = if matches!(kind, "CROSS" | "GAMMA_CROSS" | "WIPE") {
                    let rate = fps(e.value(sc)?);
                    bounds(e.value(first)?, rate)[0] > bounds(e.value(second)?, rate)[0]
                } else {
                    active(e, t)? == Some(first)
                };
                if reverse { inputs.swap(0, 1); }
            }
        }
    }
    let mut placement = p.clone();
    if !placement.contains_key("length") {
        let start = operator_int(p, "frame_start", 0)?;
        let length = operator_int(p, "frame_end", start.saturating_add(1))?.saturating_sub(start).max(1);
        placement.insert("length".into(), json!(length));
    }
    let channel = inputs.into_iter().flatten().map(|h| e.value(h).map(|v| v.int("channel") as i32)).collect::<Rna<Vec<_>>>()?.into_iter().max();
    let h = place(e, &placement, t, NewStrip { kind, name, inputs, channel: channel.unwrap_or(0), fit: "ORIGINAL", ..Default::default() }, 0)?;
    if kind == "COLOR" {
        let s = e.value(sc)?;
        let width = operator_int(p, "width", s.int("r.xsch") as i32)?.max(1);
        let height = operator_int(p, "height", s.int("r.ysch") as i32)?.max(1);
        e.set_i32(h, "width", width)?;
        e.set_i32(h, "height", height)?;
        if let Some(color) = p.get("color") { e.set_json(h, "color", color.clone())?; }
    }
    Ok(FINISHED)
}

pub(super) fn add(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,kind:&str,name:&str,source:Option<Handle>,text:Option<&str>,offset:i32)->Rna<Handle>{
    let h = place(e, p, t, NewStrip { kind, name, source, fit: "ORIGINAL", ..Default::default() }, offset)?;
    if let Some(text)=text.filter(|x|!x.is_empty()){e.vse_text_state(h,Some(text),text.chars().count(),[0,0])?;}
    Ok(h)
}
fn place(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, spec: NewStrip<'_>, offset: i32) -> Rna<Handle> {
    let kind = spec.kind;
    let sc=scene(e,t)?;
    let ed=e.vse_editor_create(sc)?;
    let owner=e.vse_current_parent(ed)?;
    let rows=strips(e,t)?;
    let context=e.value(sc)?;
    let rate=fps(context);
    let move_after=operator_bool(p,"move_strips_after_add",true)?;
    let mut start=operator_int(p,"frame_start",if t.invoked(){context.int("r.cfra") as i32}else{0})?;
    let mut cursor_channel = None;
    if move_after && let Some(region) = t.region.and_then(|h| e.value(h).ok()) {
        let mut point = event_point(t, false).unwrap_or([
            -(region.int("winrct.xmin") as f64), -(region.int("winrct.ymin") as f64),
        ]);
        for (axis, min, max) in [(0, "xmin", "xmax"), (1, "ymin", "ymax")] {
            let lo = region.int(&format!("v2d.mask.{min}")) as f64;
            let hi = region.int(&format!("v2d.mask.{max}")) as f64;
            point[axis] = point[axis].clamp(lo, lo + (hi - lo).max(0.) * 0.9);
        }
        let view = View::from_region(region);
        let [frame, channel] = view.to_view(point);
        start = frame as i32;
        cursor_channel = Some(channel as i32);
    }
    let start=start.saturating_add(offset);
    let length=operator_int(p,"length",if t.invoked(){(rate*2.).round() as i32}else{1})?.max(1);
    let replace=move_after||operator_bool(p,"replace_sel",true)?;
    let overlap=operator_bool(p,"overlap",false)?;
    let skip=operator_bool(p,"skip_locked_or_muted_channels",true)?;
    let default_channel=if t.invoked(){
        let ty=match kind{"TEXT"=>41,"SCENE"=>2,"MOVIECLIP"=>6,"MASK"=>7,_=>-1};
        rows.iter().filter(|r|r.ty==ty&&r.range[1]<=start).max_by_key(|r|r.range[1]).map_or(1,|r|r.ch as i32)
    }else{1};
    let mut channel=operator_int(p,"channel",if spec.channel>0{spec.channel}else{default_channel})?;
    if spec.inputs[0].is_none() { channel = cursor_channel.unwrap_or(channel); }
    let mut channel = channel.clamp(1,128);
    if skip {
        while channel<128 && e.value(owner)?.list("channels").any(|c|c.int("index")==i64::from(channel)&&c.int("flag")&3!=0){channel+=1;}
    }
    // The other strips are deselected before the overlap is resolved: overwriting spares selected ones.
    if replace {
        let flags=rows.iter().filter(|r|r.flag&7!=0).map(|r|(r.h,r.flag&!7)).collect::<Vec<_>>();
        e.vse_strip_flag_updates(&flags)?;
    }
    let h=e.vse_new_strip(owner,NewStrip{start,length,channel,..spec})?;
    if replace { e.set_ptr(ed,"active_strip",Some(h))?; }
    if !overlap { place_added_strips(e, t, &[h], p)?; }
    Ok(h)
}
fn overlaps(a:[i32;2],b:[i32;2])->bool{a[0]<b[1]&&b[0]<a[1]}

pub(super) fn retiming_show(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let rate=fps(e.value(scene(e,t)?)?);
    let rows=strips(e,t)?;
    let eligible=rows.iter().filter(|r|r.selected()&&r.ty<8&&e.value(r.h).is_ok_and(|v|content_length(v,rate)>1)).collect::<Vec<_>>();
    if eligible.is_empty(){return Ok(CANCELLED);}
    let hide=eligible.iter().all(|r|r.flag&(1<<19)!=0);
    let flags=eligible.into_iter().map(|r|(r.h,if hide{r.flag&!(1<<19)}else{r.flag|(1<<19)})).collect::<Vec<_>>();
    e.vse_strip_flag_updates(&flags)?;
    Ok(FINISHED)
}
pub(super) fn retime<const TRANSITION:bool>(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,notes:&mut Vec<String>)->Rna<&'static str>{
    let key=if TRANSITION{"SEQUENCER_OT_retiming_transition_add"}else{"SEQUENCER_OT_retiming_freeze_frame_add"};
    let nested=p.get(key).and_then(Value::as_object);
    let duration=nested.and_then(|p|p.get("duration")).and_then(Value::as_f64).unwrap_or(1.).round().max(0.);
    let at=e.value(scene(e,t)?)?.int("r.cfra") as i32;
    let rows = strips(e,t)?;
    let mut existing = Vec::new();
    let mut allowed = HashSet::new();
    for r in rows.iter().filter(|r| !r.locked && matches!(r.ty, 0..=4 | 6 | 7)) {
        if e.value(r.h)?.int("len") <= 1 { continue; }
        allowed.insert(r.h);
        for frame in e.vse_selected_retime_frames(r.h)? {
            existing.push((r.h, frame));
        }
    }
    let parent = parent(e,t)?;
    if TRANSITION && existing.is_empty() { return Ok(CANCELLED); }
    if existing.is_empty() {
        existing.extend(rows.iter().filter(|r| r.selected() && allowed.contains(&r.h)
            && r.range[0] <= at && at < r.range[1]).map(|r| (r.h, at)));
    }
    let mut added = Vec::new();
    for (h, frame) in existing.into_iter().rev() {
        e.vse_retime(h, "realize", frame, 0.)?;
        if duration == 0. { continue; }
        let action = if TRANSITION { "transition" } else { "freeze" };
        let before = e.vse_retiming_frames(h)?;
        if frame < before.first().map_or(i32::MAX, |k| k.0)
            || frame > before.last().map_or(i32::MIN, |k| k.0) { continue; }
        let raw = e.value(h)?;
        let i = before.partition_point(|&(f,_)| f < frame);
        let present = before.get(i).is_some_and(|&(f,_)| f == frame);
        let flags_at = |index| raw.array("retiming_keys").nth(index).map_or(0, |k| k.int("flag"));
        if present && flags_at(i) & 15 != 0 { continue; }
        if i > 0 && flags_at(i - 1) & 5 != 0 { continue; }
        let previous = i.checked_sub(1).and_then(|p| before.get(p)).map(|k| k.0);
        let next = before.get(i + usize::from(present)).map(|k| k.0);
        let length = if TRANSITION {
            let (Some(previous), Some(next)) = (previous, next) else { continue; };
            duration.min(f64::from((next-frame).min(frame-previous)-1))
        } else {
            duration.min(next.map_or(f64::INFINITY, |next| f64::from(next - frame - 1)))
        };
        if length <= 0. { continue; }
        e.vse_retime(h, action, frame, length)?;
        let after = e.vse_retiming_frames(h)?;
        if after.len() <= before.len() { continue; }
        let raw = e.value(h)?;
        let bit = if TRANSITION { 2 } else { 8 };
        if let Some((&(f,_), _)) = after.iter().zip(raw.array("retiming_keys"))
            .find(|&(&(f,_), k)| f > frame && k.int("flag") & bit != 0)
        {
            added.push((h, f, true));
        }
    }
    if added.is_empty() { return Ok("PASS_THROUGH"); }
    let flags = rows.iter().filter(|r| r.flag & 7 != 0).map(|r| (r.h, r.flag & !7)).collect::<Vec<_>>();
    e.vse_strip_flag_updates(&flags)?;
    e.vse_retiming_selection(parent, true, &added)?;
    if let Some(args) = p.get("TRANSFORM_OT_seq_slide").and_then(Value::as_object) {
        return slide(e,args,t,notes);
    }
    Ok(FINISHED)
}

pub(super) fn blade(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let view=View::get(e,t)?;
    let mut b=if !p.contains_key("xmin")&&let (Some(a),Some(z))=(event_point(t,false),event_point(t,true)){
        let [x,y]=view.to_view(a);let [u,v]=view.to_view(z);
        [x.min(u),x.max(u),y.min(v),y.max(v)]
    }else{box_rect(view,p)?};
    b[2]=b[2].floor();b[3]=b[3].ceil();
    let [a,z]=[b[0].round() as i32,b[1].round() as i32];
    let hard=choice(p,"type","SOFT",&["SOFT","HARD"])?=="HARD";
    let only=if p.contains_key("ignore_selection")&&!p.contains_key("only_selected"){!operator_bool(p,"ignore_selection",false)?}else{operator_bool(p,"only_selected",false)?};
    let linked=!operator_bool(p,"ignore_connections",false)?;
    let is_hit = |r: &Strip| {
        let [left, right, bottom, top] = r.rect();
        !r.locked && left <= b[1] && b[0] <= right && bottom <= b[3] && b[2] <= top
    };
    let mut initial=strips(e,t)?.into_iter().filter(is_hit).collect::<Vec<_>>();
    if only&&!initial.is_empty()&&!initial.iter().any(Strip::selected){return Ok(CANCELLED);}
    if only{initial.retain(Strip::selected);}
    let min=initial.iter().map(|r|r.range[0]).min().unwrap_or(a);
    let max=initial.iter().map(|r|r.range[1]).max().unwrap_or(z);
    for at in [a,z].into_iter().take(if a==z{1}else{2}){
        split_chains(e,t,at,hard,linked,only,|r|is_hit(r)&&(!only||r.selected()))?;
    }
    if a==z{return Ok(FINISHED);}
    let owner=parent(e,t)?;
    let rows=strips(e,t)?;
    let mut remove=HashSet::new();
    for r in rows.iter().filter(|r|is_hit(r)&&(!only||r.selected())&&a<=r.range[0]&&r.range[1]<=z){
        remove.insert(r.h.old());
        if linked{remove.extend(e.value(r.h)?.list("connections").map(|c|c.ptr("strip_ref")));}
    }
    if remove.is_empty(){return Ok(CANCELLED);}
    for r in rows.into_iter().filter(|r|remove.contains(&r.h.old())&&(!only||r.selected())){
        if e.value(r.h).is_ok(){e.vse_remove_strip(owner,r.h)?;}
    }
    if operator_bool(p,"remove_gaps",true)? {
        let offset = a.max(min).saturating_sub(z.min(max));
        let rows = strips(e, t)?;
        let edges = strip_edges(e, &rows, linked, only)?;
        let mut group: Vec<_> = rows.iter().enumerate().filter(|(_, r)| !r.locked && (!only || r.selected())
            && r.range[0] > a && r.ch >= b[2] as i64 && r.ch < b[3] as i64).map(|(i, _)| i).collect();
        let mut seen: HashSet<_> = group.iter().copied().collect();
        expand_group(&mut group, &edges, &mut seen);
        let moves: Vec<_> = group.into_iter().map(|i| (rows[i].h, offset, 0, 0)).collect();
        e.vse_slide_batch(&moves)?;
        let s = e.value(scene(e, t)?)?;
        let settings = s.follow("toolsettings").and_then(|t| t.follow("sequencer_tool_settings"));
        let mode = match settings.map_or(0, |s| s.int("overlap_mode")) {
            1 => "OVERWRITE",
            2 => "SHUFFLE",
            _ => "RIPPLE",
        };
        let flags = settings.map_or(3, |s| s.int("ripple_flag"));
        let moving = moves.iter().map(|(h, ..)| h.old()).collect();
        let rows = strips(e, t)?;
        let links = effect_inputs(e, &rows)?;
        resolve_slide_overlap(e, t, &rows, &moving, &moving, &links, mode, flags, false)?;
    }
    Ok(FINISHED)
}
fn strip_edges(e: &NativeEngine, rows: &[Strip], linked: bool, selected_connections: bool) -> Rna<Vec<Vec<usize>>> {
    let ids=rows.iter().enumerate().map(|(i,r)|(r.h.old(),i)).collect::<HashMap<_,_>>();
    let mut edges=vec![Vec::new();rows.len()];
    let mut inputs=Vec::with_capacity(rows.len());
    for (i,r) in rows.iter().enumerate() {
        let s=e.value(r.h)?;
        let pair=[s.ptr("input1"),s.ptr("input2")].map(|key|ids.get(&key).copied());
        for j in pair.into_iter().flatten() { edges[j].push(i); }
        inputs.push(pair);
    }
    for (i,r) in rows.iter().enumerate() {
        edges[i].extend(inputs[i].into_iter().flatten());
        if linked && (!selected_connections || r.selected()) {
            let s=e.value(r.h)?;
            for c in s.list("connections") {
                if let Some(&j) = ids.get(&c.ptr("strip_ref"))
                    && (!selected_connections || rows[j].selected())
                {
                    edges[i].push(j);
                }
            }
        }
    }
    Ok(edges)
}

fn expand_group(group: &mut Vec<usize>, edges: &[Vec<usize>], seen: &mut HashSet<usize>) {
    let mut current = 0;
    while current < group.len() {
        group.extend(edges[group[current]].iter().copied().filter(|index| seen.insert(*index)));
        current += 1;
    }
}

pub(in crate::native_script_ops::ops) fn split_at(
    e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, notes: &mut Vec<String>,
) -> Rna<&'static str> {
    let scene = e.value(scene(e, t)?)?;
    let cursor = operator_bool(p, "use_cursor_position", false)?;
    let one_channel = cursor && !operator_bool(p, "all_channels", false)?;
    let at = operator_int(p, "frame", scene.int("r.cfra") as i32)?;
    let channel = operator_int(p, "channel", 0)?;
    let hard = choice(p, "type", "SOFT", &["SOFT", "HARD"])? == "HARD";
    let only = if p.contains_key("ignore_selection") && !p.contains_key("only_selected") {
        !operator_bool(p, "ignore_selection", false)?
    } else { operator_bool(p, "only_selected", false)? };
    let linked = !(one_channel && operator_bool(p, "ignore_connections", false)?);
    let side = choice(p, "side", "MOUSE", &["MOUSE", "LEFT", "RIGHT", "BOTH", "NO_CHANGE"])?;
    let eligible = |r: &Strip| r.range[0] < at && at < r.range[1] && if one_channel {
        r.ch == i64::from(channel)
    } else { !r.locked };
    let rows = strips(e, t)?;
    if only && rows.iter().any(eligible)
        && !rows.iter().any(|r| r.range[0] < at && at < r.range[1]
            && (!one_channel || r.ch == i64::from(channel)) && r.selected())
    {
        notes.push("No selected strips to split".to_owned());
        return Ok(CANCELLED);
    }
    let first = one_channel.then(|| rows.iter().find(|r| eligible(r) && (!only || r.selected())).map(|r| r.h)).flatten();
    let (split, rejected) = split_chains(e, t, at, hard, linked, only, |r| {
        if one_channel { first == Some(r.h) } else if only { r.selected() } else { !r.locked }
    })?;
    if let Some(message) = rejected { notes.push(message.to_owned()); }
    if split.is_empty() { return Ok(if rejected.is_some() { CANCELLED } else { "CANCELLED|PASS_THROUGH" }); }
    if !matches!(side, "BOTH" | "NO_CHANGE") {
        let flags = strips(e, t)?.into_iter().filter(|r| r.flag & 7 != 0 &&
            if side == "LEFT" { r.range[0] >= at } else { r.range[1] <= at })
            .map(|r| (r.h, r.flag & !7)).collect::<Vec<_>>();
        e.vse_strip_flag_updates(&flags)?;
    }
    Ok(FINISHED)
}

fn split_chains(
    e: &mut NativeEngine, t: &Targets, at: i32, hard: bool, linked: bool,
    selected_connections: bool, include: impl Fn(&Strip) -> bool,
) -> Rna<(Vec<(Handle, Handle)>, Option<&'static str>)> {
    let rows = strips(e, t)?;
    let edges = strip_edges(e, &rows, linked, selected_connections)?;
    let crosses=|r:&Strip|r.range[0]<at&&at<r.range[1];
    let mut added=HashSet::new();
    let owner=parent(e,t)?;
    let indices = rows.iter().enumerate().map(|(i, r)| (r.h.old(), i)).collect::<HashMap<_,_>>();
    let mut members = Vec::new();
    let mut rejected = None;
    for (start,_) in rows.iter().enumerate().filter(|(_,r)|crosses(r)&&include(r)){
        if !added.insert(start){continue;}
        let mut group=vec![start];
        expand_group(&mut group, &edges, &mut added);
        if group.iter().any(|&i| rows[i].locked) {
            rejected = Some("Strip is locked, cannot split");
            continue;
        }
        let mut permit = true;
        for &i in &group {
            let r = &rows[i];
            if !crosses(r) { continue; }
            let raw = e.value(r.h)?;
            let input = [raw.ptr("input1"), raw.ptr("input2")];
            if input[1] == 0 { continue; }
            if matches!(r.ty, 8 | 13 | 16 | 25) {
                rejected = Some("Splitting transition effect is not permitted");
                permit = false;
                break;
            }
            let mut remaining = Vec::from(input);
            let mut seen = HashSet::new();
            let mut intersects = false;
            while let Some(old) = remaining.pop() {
                let Some(&index) = indices.get(&old).filter(|_| seen.insert(old)) else { continue; };
                if crosses(&rows[index]) { intersects = true; break; }
                let raw = e.value(rows[index].h)?;
                remaining.extend([raw.ptr("input1"), raw.ptr("input2")]);
            }
            if !intersects {
                rejected = Some("Effect inputs don't overlap. Can not split such effect");
                permit = false;
                break;
            }
        }
        if !permit { continue; }
        members.extend(group);
    }
    let sources = members.iter().filter_map(|&i| crosses(&rows[i]).then_some(rows[i].h)).collect::<Vec<_>>();
    let mut right = e.vse_duplicate_split_group(&sources)?.into_iter();
    let mut copies = Vec::with_capacity(sources.len());
    let mut parts = Vec::with_capacity(members.len());
    for i in members {
        let r = &rows[i];
        if !crosses(r) {
            if r.range[1] <= at { parts.push((r.h, Some(r.h), None)); }
            else { parts.push((r.h, None, Some(r.h))); }
            continue;
        }
        let copy = right.next().ok_or_else(|| ShimError::missing("split copy"))?;
        let s = e.value(r.h)?;
        if s.ptr("input1") == 0 && s.ptr("input2") == 0 {
            if hard { e.vse_split_hard_handles(r.h, copy, at)?; }
            else {
                e.vse_handles(r.h, [r.range[0] as f32, at as f32])?;
                e.vse_handles(copy, [at as f32, r.range[1] as f32])?;
            }
        }
        copies.push((r.h, copy));
        parts.push((r.h, Some(r.h), Some(copy)));
    }
    e.vse_split_links(owner,&parts)?;
    Ok((copies, rejected))
}

/// Trim or delete rows covered by `[a, b)` on rippled channels ("clear_ranges").
fn ripple_clear(
    e: &mut NativeEngine, t: &Targets, [a,b]: [i32;2], channels: &HashSet<i64>, all: bool,
) -> Rna<()> {
    let owner = parent(e,t)?;
    let mut remove = Vec::new();
    for r in strips(e,t)? {
        if r.locked || !(all || channels.contains(&r.ch)) || !overlaps(r.range,[a,b]) { continue; }
        let [l,h] = r.range;
        let raw = e.value(r.h)?;
        if raw.ptr("input1") != 0 || raw.ptr("input2") != 0 { continue; }
        if a <= l && h <= b { remove.push(r.h); }
        else if a <= l { e.vse_handles(r.h, [b as f32,h as f32])?; }
        else if h <= b { e.vse_handles(r.h, [l as f32,a as f32])?; }
        else {
            let (copies, _) = split_chains(e,t,a,false,false,false,|s| s.h == r.h)?;
            if let Some((_, tail)) = copies.into_iter().find(|(source, _)| *source == r.h) {
                e.vse_handles(tail,[b as f32,h as f32])?;
            }
        }
    }
    ripple_remove(e, t, owner, &remove)
}

/// Remove rows, tolerating dependents already removed together with an input.
fn ripple_remove(e: &mut NativeEngine, t: &Targets, owner: Handle, doomed: &[Handle]) -> Rna<()> {
    for &h in doomed {
        if strips(e,t)?.iter().any(|r| r.h == h) { e.vse_remove_strip(owner,h)?; }
    }
    Ok(())
}

/// Close the unoccupied parts of `range`, moving later strips, markers and the playhead back.
fn ripple_close(
    e: &mut NativeEngine, t: &Targets, range: [i32;2], channels: &HashSet<i64>, all: bool, markers: bool,
) -> Rna<()> {
    let scene = scene(e,t)?;
    let locked = e.value(parent(e,t)?)?.list("channels").filter(|c| c.int("flag") & 1 != 0)
        .map(|c| c.int("index")).collect::<HashSet<_>>();
    let rows = strips(e,t)?;
    let in_scope = |r: &&Strip| (all || channels.contains(&r.ch)) && !locked.contains(&r.ch);
    let mut occupied = rows.iter().filter(in_scope).filter_map(|r| {
        // A strip-locked row cannot move, so nothing before it counts as a gap.
        let a = if r.flag & (1 << 14) != 0 { range[0] } else { r.range[0].max(range[0]) };
        let b = r.range[1].min(range[1]);
        (a < b).then_some([a,b])
    }).collect::<Vec<_>>();
    occupied.sort_unstable();
    let mut cursor = range[0];
    let mut gaps = Vec::new();
    for [a,b] in occupied {
        if cursor < a { gaps.push([cursor,a]); }
        cursor = cursor.max(b);
    }
    if cursor < range[1] { gaps.push([cursor,range[1]]); }
    let ripple = |frame: i32| frame - gaps.iter().take_while(|gap| gap[0] < frame)
        .map(|&[a,b]| b.min(frame) - a).sum::<i32>();
    let moves = rows.iter().filter(in_scope).filter(|r| !r.locked).filter_map(|r| {
        let offset = ripple(r.range[0]) - r.range[0];
        (offset != 0).then_some((r.h,offset,0,0))
    }).collect::<Vec<_>>();
    e.vse_slide_batch(&moves)?;
    if markers && e.value(scene)?.follow("toolsettings").is_none_or(|s| s.int("lock_markers") == 0) {
        for marker in e.collection_items(scene,"timeline_markers")? {
            let frame = e.value(marker)?.int("frame") as i32;
            let shifted = ripple(frame);
            if shifted != frame { e.timeline_marker_offset(marker,shifted-frame)?; }
        }
    }
    let at = e.value(scene)?.int("r.cfra") as i32;
    let frame = ripple(at);
    if frame != at {
        if e.active_scene()? == scene { e.frame_set(frame)?; }
        else { e.set_i32(scene,"frame_current",frame)?; }
    }
    Ok(())
}

pub(in crate::native_script_ops::ops) fn ripple_delete(
    e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets,
) -> Rna<&'static str> {
    if preview(e,t,"") && !preview_only(e,t) { return Ok(CANCELLED); }
    let all = operator_bool(p, "all_channels", true)?;
    let markers = operator_bool(p, "markers", true)?;
    let clear = operator_bool(p, "clear_ranges", true)?;
    let owner = parent(e,t)?;
    let mut selected = strips(e,t)?.into_iter().filter(Strip::selected).collect::<Vec<_>>();
    if selected.is_empty() { return Ok(CANCELLED); }
    selected.sort_unstable_by_key(|r| r.range[0]);
    let mut ranges: Vec<([i32;2], HashSet<i64>)> = Vec::new();
    for row in &selected {
        match ranges.last_mut() {
            Some((range, channels)) if row.range[0] <= range[1] => {
                range[1] = range[1].max(row.range[1]);
                channels.insert(row.ch);
            }
            _ => ranges.push((row.range, HashSet::from([row.ch]))),
        }
    }
    ripple_remove(e, t, owner, &selected.iter().map(|r| r.h).collect::<Vec<_>>())?;
    // Later ranges first: closing a gap moves everything after it.
    for (range, channels) in ranges.into_iter().rev() {
        if clear { ripple_clear(e,t,range,&channels,all)?; }
        ripple_close(e,t,range,&channels,all,markers)?;
    }
    Ok(FINISHED)
}

pub(in crate::native_script_ops::ops) fn ripple_trim(
    e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets,
) -> Rna<&'static str> {
    if preview(e,t,"") && !preview_only(e,t) { return Ok(CANCELLED); }
    let all = operator_bool(p, "all_channels", true)?;
    let markers = operator_bool(p, "markers", true)?;
    let clear = operator_bool(p, "clear_ranges", true)?;
    let left = choice(p, "side", "LEFT", &["LEFT", "RIGHT"])? == "LEFT";
    let owner = parent(e,t)?;
    let at = e.value(scene(e,t)?)?.int("r.cfra") as i32;
    let rows = strips(e,t)?;
    let active = if rows.iter().any(Strip::selected) { None } else { active(e,t)? };
    let mut ranges = Vec::new();
    let mut channels = HashSet::new();
    let mut removals = Vec::new();
    let mut handles = Vec::new();
    let mut range = [at, at];
    for row in rows.iter().filter(|r| !r.locked && (r.selected() || Some(r.h) == active)) {
        let [a,b] = row.range;
        if if left { a >= at } else { b <= at } { continue; }
        let strip = e.value(row.h)?;
        if strip.ptr("input1") != 0 || strip.ptr("input2") != 0 { continue; }
        let cut = if left { [a,b.min(at)] } else { [a.max(at),b] };
        if left { range[0] = range[0].min(a); }
        else { range[1] = range[1].max(b); }
        channels.insert(row.ch);
        ranges.push(cut);
        if cut == row.range { removals.push(row.h); }
        else { handles.push((row.h, if left { [at,b] } else { [a,at] })); }
    }
    if ranges.is_empty() { return Ok(CANCELLED); }
    for (h, [a,b]) in handles { e.vse_handles(h,[a as f32,b as f32])?; }
    ripple_remove(e, t, owner, &removals)?;
    if clear {
        for cut in ranges { ripple_clear(e,t,cut,&channels,all)?; }
    }
    ripple_close(e,t,range,&channels,all,markers)?;
    Ok(FINISHED)
}

fn slide_markers(e: &mut NativeEngine, scene: Handle, dx: i32, from: Option<i32>) -> Rna<()> {
    if dx == 0 || e.value(scene)?.follow("toolsettings").is_some_and(|s| s.int("lock_markers") != 0) {
        return Ok(());
    }
    let markers = e.collection_items(scene, "timeline_markers")?;
    for h in markers {
        let marker = e.value(h)?;
        if from.map_or_else(|| marker.int("flag") & 1 != 0, |from| marker.int("frame") >= i64::from(from)) {
            e.timeline_marker_offset(h, dx)?;
        }
    }
    Ok(())
}

/// `edit_remove_gaps` at the current frame.
pub(in crate::native_script_ops::ops) fn remove_gaps(e: &mut NativeEngine, t: &Targets, all: bool) -> Rna<()> {
    let handle = scene(e, t)?;
    let (frame, mut first, mut last) = {
        let s = e.value(handle)?;
        (s.int("r.cfra") as i32, s.int("r.sfra") as i32, (s.int("r.efra") as i32).saturating_add(1))
    };
    loop {
        let rows = strips(e, t)?;
        for row in &rows {
            first = first.min(row.range[0]);
            last = last.max(row.range[1]);
        }
        let exists = |f: i32| rows.iter().any(|r| r.range[0] <= f && f < r.range[1]);
        let mut at = frame;
        let start = if exists(at) {
            while at <= last && exists(at) { at += 1; }
            if at > last { return Ok(()); }
            at
        } else {
            let mut back = at;
            while back >= first && !exists(back) { back -= 1; }
            back + 1
        };
        while at <= last && !exists(at) { at += 1; }
        if at > last { return Ok(()); }
        let delta = start - at;
        let moves: Vec<_> = rows.iter().filter(|r| r.range[0] >= start).map(|r| (r.h, delta, 0, 0)).collect();
        e.vse_slide_batch(&moves)?;
        slide_markers(e, handle, delta, Some(start))?;
        if !all { return Ok(()); }
    }
}

fn slide_ripple(e: &mut NativeEngine, t: &Targets, moving: &HashSet<u64>, all: bool, markers: bool, insert: bool) -> Rna<()> {
    let mut selected = strips(e, t)?.into_iter().filter(|s| moving.contains(&s.h.old())).collect::<Vec<_>>();
    selected.sort_by_key(|s| s.range[0]);
    let mut ranges: Vec<([i32; 2], Vec<Strip>)> = Vec::new();
    for strip in selected {
        if let Some((range, members)) = ranges.last_mut() && strip.range[0] <= range[1] {
            range[1] = range[1].max(strip.range[1]);
            members.push(strip);
        } else {
            ranges.push((strip.range, vec![strip]));
        }
    }
    for ([mut start, mut end], mut members) in ranges {
        let mut rows = strips(e, t)?;
        let in_channel = |r: &Strip| all || members.iter().any(|s| s.ch == r.ch);
        let targets = |r: &Strip| !moving.contains(&r.h.old());
        let spread = rows.iter().filter(|r| !r.locked && targets(r) && r.range[0] < start && r.range[1] > start
            && members.iter().any(|s| s.ch == r.ch)).map(|r| r.range[1] - start).max().unwrap_or(0);
        let mut ripple_frame = start;
        let delta = if insert && spread > 0 {
            // Blender splits one strip at a time, which keeps each half beside its original.
            for h in rows.iter().filter(|r| targets(r) && in_channel(r)).map(|r| r.h).collect::<Vec<_>>() {
                split_chains(e, t, start, false, true, false, |r| r.h == h)?;
            }
            rows = strips(e, t)?;
            end - start
        } else {
            if spread > 0 {
                let moves: Vec<_> = members.iter().map(|s| (s.h, spread, 0, 0)).collect();
                e.vse_slide_batch(&moves)?;
                for s in &mut members {
                    s.range = s.range.map(|v| v.saturating_add(spread));
                }
                start += spread;
                end += spread;
                ripple_frame = start;
            }
            let mut delta = 0;
            for r in rows.iter().filter(|r| !r.locked && targets(r)
                && members.iter().any(|s| s.ch == r.ch && overlaps(s.range, r.range))) {
                ripple_frame = ripple_frame.min(r.range[0]);
                delta = delta.max(end - r.range[0]);
            }
            delta
        };
        if delta == 0 { continue; }
        let moves: Vec<_> = rows.iter()
            .filter(|r| !r.locked && targets(r) && (all || members.iter().any(|s| s.ch == r.ch)) && r.range[0] >= ripple_frame)
            .map(|r| (r.h, delta, 0, 0))
            .collect();
        e.vse_slide_batch(&moves)?;
        if markers {
            let scene = scene(e, t)?;
            slide_markers(e, scene, delta, Some(ripple_frame))?;
        }
    }
    Ok(())
}

fn slide_snap(
    e: &NativeEngine, p: &Map<String,Value>, t: &Targets, scene: ba_blend::Value<'_>,
    rows: &[Strip], moving: &HashSet<u64>, sources: &mut [(i32,i64)], dx: i32, limits:[i32;2],
) -> Rna<i32> {
    let tools = scene.follow("toolsettings");
    let settings = tools.and_then(|s| s.follow("sequencer_tool_settings"));
    if !operator_bool(p,"snap",t.invoked() && tools.is_some_and(|s|s.int("snap_flag_seq")&1!=0))?
        && !p.contains_key("snap_point")
    {
        return Ok(dx);
    }
    let mask = if let Some(value)=p.get("snap_elements") {
        let elements=value.as_array().ok_or_else(||ShimError::value("snap_elements must be an enum set"))?;
        let mut mask=0;
        for element in elements {
            mask|=match element.as_str() {
                Some("VERTEX")=>5,Some("EDGE_MIDPOINT")=>2,Some("EDGE_PERPENDICULAR")=>8,
                Some("EDGE")=>16,Some("FACE")=>32,Some("VOLUME")=>64,Some("GRID")=>128,
                Some("INCREMENT")=>256,Some("FACE_PROJECT")=>1024,Some("FACE_NEAREST")=>512,
                Some("FACE_MIDPOINT")=>2048,Some("ORIGIN")=>4096,
                _=>return Err(ShimError::value("unknown snap element")),
            };
        }
        mask
    }else{settings.map_or(3, |s| s.int("snap_mode"))};
    let flags = settings.map_or(0, |s| s.int("snap_flag"));
    let distance = settings.map_or(15, |s| s.int("snap_distance")).max(0);
    let tol = region(e,t,Some(0)).and_then(|h|e.value(h)).ok().map_or(0,|r|
        (View::from_region(r).per_pixel[0]*distance as f64).round() as i32
    ).max(0);

    let mut common = Vec::new();
    let mut by_channel = std::collections::HashMap::<i64,Vec<i32>>::new();
    if let Some(point) = p.get("snap_point").and_then(vec2) {
        common.push(point[0].round() as i32);
    } else {
        if mask & 2 != 0 { common.push(scene.int("r.cfra") as i32); }
        if mask & 8 != 0 { common.extend(scene.list("markers").map(|m|m.int("frame") as i32)); }
        if mask & 512 != 0 {
            let preview = scene.int("r.flag") & 1 != 0;
            common.push(scene.int(if preview {"r.psfra"}else{"r.sfra"}) as i32);
            common.push((scene.int(if preview {"r.pefra"}else{"r.efra"}) as i32).saturating_add(1));
            if let Some(meta) = scene.follow("ed").and_then(|ed|ed.list("metastack").last()) {
                if let Some(range)=meta.field("disp_range") {
                    common.extend((0..2).filter_map(|i|range.at(i)).map(|v|v.int("") as i32));
                }
            }
        }
        let owner = e.value(parent(e,t)?)?;
        let muted = owner.list("channels").filter(|c|c.int("flag")&2!=0)
            .map(|c| c.int("index")).collect::<HashSet<_>>();
        for row in rows {
            if mask&!256==0 || moving.contains(&row.h.old()) || flags&2!=0 && row.ty==4
                || flags&1!=0 && (row.flag&32!=0 || muted.contains(&row.ch)) { continue; }
            let points = if flags & 8 != 0 { &mut common } else { by_channel.entry(row.ch).or_default() };
            points.extend(row.range);
            if mask & 4 != 0 && row.ty < 8 && row.flag & (1 << 18) == 0 {
                let strip = e.value(row.h)?;
                let begin = strip.float("start").round() as i32;
                let end = begin.saturating_add(ba_core::dom::vse::content_length(strip,fps(scene)));
                if begin > row.range[0] { points.push(begin); }
                if end < row.range[1] { points.push(end); }
            }
            if mask & 128 != 0 {
                points.extend(e.vse_retiming_frames(row.h)?.into_iter().filter_map(|(at,_)|
                    (row.range[0]..row.range[1]).contains(&at).then_some(at)));
            }
        }
    }
    common.sort_unstable();
    for points in by_channel.values_mut() { points.sort_unstable(); }
    sources.sort_by_key(|&(frame,_)|frame);
    let mut best = None;
    for &(source, channel) in sources.iter() {
        let at = source.saturating_add(dx);
        for points in std::iter::once(common.as_slice()).chain(by_channel.get(&channel).map(Vec::as_slice)) {
            let i = points.partition_point(|v| *v < at);
            for &target in points.get(i.saturating_sub(1)..(i+1).min(points.len())).unwrap_or_default() {
                let distance = i64::from(at).abs_diff(i64::from(target));
                if best.is_none_or(|(old,_,_)| distance <= old) {
                    best = Some((distance, source, target));
                }
            }
        }
    }
    let forced = p.contains_key("snap_point");
    Ok(best.filter(|(distance,source,target)| (forced||*distance<=tol as u64) &&
        (limits[0]..=limits[1]).contains(&target.saturating_sub(*source)))
        .map_or(dx, |(_, source, target)|target.saturating_sub(source)))
}

fn effect_closure(inputs: &[(u64,[u64;2])], mut source: HashSet<u64>, all_inputs: bool) -> HashSet<u64> {
    let mut previous = 0;
    while previous != source.len() {
        previous = source.len();
        for &(strip,[a,b]) in inputs {
            if if all_inputs { a!=0 && source.contains(&a) && (b==0 || source.contains(&b)) }
                else {source.contains(&a) || source.contains(&b)}
            {
                source.insert(strip);
            }
        }
    }
    source
}

fn has_overlap(rows: &[Strip], moving: &HashSet<u64>) -> bool {
    let mut ordered: Vec<_> = rows.iter().collect();
    ordered.sort_unstable_by_key(|r| (r.ch, r.range[0]));
    let (mut channel, mut right, mut moving_right) = (0, i32::MIN, i32::MIN);
    for row in ordered {
        if row.ch != channel {
            channel = row.ch;
            right = i32::MIN;
            moving_right = i32::MIN;
        }
        if moving.contains(&row.h.old()) {
            if right > row.range[0] { return true; }
            moving_right = moving_right.max(row.range[1]);
        } else if moving_right > row.range[0] { return true; }
        right = right.max(row.range[1]);
    }
    false
}

fn direct_effect(links: &HashMap<u64, [u64; 2]>, source: &Strip, other: &Strip) -> bool {
    links.get(&other.h.old()).is_some_and(|inputs| inputs.contains(&source.h.old()))
}

fn horizontal_shuffle(rows: &[Strip], ids: &HashSet<u64>, links: &HashMap<u64, [u64; 2]>) -> i32 {
    let mut channels: [Vec<&Strip>; 129] = std::array::from_fn(|_| Vec::new());
    for row in rows {
        if !ids.contains(&row.h.old()) { channels[row.ch as usize].push(row); }
    }
    let moving: Vec<_> = rows.iter().filter(|row| ids.contains(&row.h.old())).collect();
    let resolve = |left: bool| {
        let mut offset = 0i64;
        loop {
            let before = offset;
            for row in &moving {
                let [a, b] = row.range.map(i64::from);
                for &other in &channels[row.ch as usize] {
                    let [c, d] = other.range.map(i64::from);
                    if a + offset < d && c < b + offset && !direct_effect(links, row, other) {
                        offset = if left { offset.min(c - b) } else { offset.max(d - a) };
                    }
                }
            }
            if offset == before { return offset; }
        }
    };
    let (left, right) = (resolve(true), resolve(false));
    (if -left < right { left } else { right }).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
}

fn overwrite_slide(
    e: &mut NativeEngine, t: &Targets, rows: &[Strip], moving: &HashSet<u64>,
    links: &HashMap<u64, [u64; 2]>,
) -> Rna<()> {
    let owner = parent(e, t)?;
    let scene = scene(e, t)?;
    let rate = fps(e.value(scene)?);
    let sources: Vec<_> = rows.iter().filter(|r| moving.contains(&r.h.old())).collect();
    let originals: HashMap<_, _> = rows.iter().map(|r| (r.h.old(), r)).collect();
    let mut targets: Vec<_> = rows.iter().filter(|r| !r.selected() && !r.locked && !moving.contains(&r.h.old())
        && sources.iter().any(|source| source.ch == r.ch && overlaps(source.range, r.range)))
        .map(|r| r.h).collect();
    let mut doomed = HashSet::new();
    let mut next = 0;
    while next < targets.len() {
        let h = targets[next];
        next += 1;
        for source in &sources {
            let Ok(strip) = e.value(h) else { break; };
            let range = bounds(strip, rate);
            let current_source = bounds(e.value(source.h)?, rate);
            if strip.int("channel") != source.ch || !overlaps(range, current_source) { continue; }
            let left = current_source[0] <= range[0];
            let right = current_source[1] >= range[1];
            if left && right {
                doomed.insert(h);
            } else if left || right {
                let mut chain = HashSet::from([h.old()]);
                loop {
                    let previous = chain.len();
                    for (&effect, inputs) in links {
                        if chain.contains(&effect) || inputs.iter().any(|input| chain.contains(input)) {
                            chain.insert(effect);
                            chain.extend(inputs.iter().copied().filter(|&id| id != 0));
                        }
                    }
                    if chain.len() == previous { break; }
                }
                for id in chain {
                    let strip = if id == h.old() { Some(h) } else { originals.get(&id).map(|r| r.h) };
                    if !links.contains_key(&id) && let Some(strip) = strip {
                        e.set_i32(strip, if left { "left_handle" } else { "right_handle" },
                            if left { current_source[1] } else { current_source[0] })?;
                    }
                }
            } else {
                let (copies, _) = split_chains(e, t, current_source[0], false, false, false, |r| r.h == h)?;
                if let Some((_, right)) = copies.into_iter().find(|(original, _)| *original == h) {
                    e.set_i32(right, "left_handle", current_source[1])?;
                    targets.push(right);
                }
            }
        }
    }
    for target in targets.into_iter().filter(|h| doomed.contains(h)) {
        if e.value(target).is_ok() { e.vse_remove_strip(owner, target)?; }
    }
    Ok(())
}

fn shuffle_slide(
    e: &mut NativeEngine, t: &Targets, rows: &[Strip], moving: &HashSet<u64>,
    effects: &HashSet<u64>, links: &HashMap<u64, [u64; 2]>, sync: bool,
) -> Rna<()> {
    let mut whole = HashSet::new();
    let mut handles = HashSet::new();
    for row in rows.iter().filter(|row| moving.contains(&row.h.old()) && !links.contains_key(&row.h.old())) {
        if matches!(row.flag & 6, 2 | 4) { handles.insert(row.h.old()); }
        else { whole.insert(row.h.old()); }
    }
    let mut delta = 0i32;
    for row in rows.iter().filter(|row| handles.contains(&row.h.old())) {
        for other in rows.iter().filter(|other| other.ch == row.ch && !handles.contains(&other.h.old())
            && overlaps(other.range, row.range) && !direct_effect(links, row, other))
        {
            delta = if row.flag & 2 != 0 { delta.max(other.range[1].saturating_sub(row.range[0])) }
                else { delta.min(other.range[0].saturating_sub(row.range[1])) };
        }
    }
    let updated;
    let rows = if delta != 0 {
        let moves: Vec<_> = rows.iter().filter(|row| handles.contains(&row.h.old()))
            .map(|row| (row.h, delta, 0, row.flag & 6)).collect();
        e.vse_slide_batch(&moves)?;
        updated = strips(e, t)?;
        &updated
    } else { rows };
    let delta = horizontal_shuffle(rows, &whole, links);
    if delta == 0 { return Ok(()); }
    let moves: Vec<_> = rows.iter().filter(|row| whole.contains(&row.h.old()))
        .map(|row| (row.h, delta, 0, 0)).collect();
    e.vse_slide_batch(&moves)?;
    let scene = scene(e, t)?;
    let animation: Vec<_> = rows.iter().filter(|row| effects.contains(&row.h.old()) && links.contains_key(&row.h.old()))
        .map(|row| (row.h, delta)).collect();
    e.vse_shift_strip_animation(scene, &animation)?;
    if sync { slide_markers(e, scene, delta, None)?; }
    Ok(())
}

fn effect_inputs(e: &NativeEngine, rows: &[Strip]) -> Rna<HashMap<u64, [u64; 2]>> {
    let mut inputs = HashMap::new();
    for row in rows {
        let s = e.value(row.h)?;
        let pair = [s.ptr("input1"), s.ptr("input2")];
        if pair != [0, 0] { inputs.insert(row.h.old(), pair); }
    }
    Ok(inputs)
}

/// `seq_load_handle_overlap`: resolves the overlaps of the strips an add operator just made.
pub(in crate::native_script_ops::ops) fn place_added_strips(
    e: &mut NativeEngine, t: &Targets, added: &[Handle], p: &Map<String, Value>,
) -> Rna<()> {
    let rows = strips(e, t)?;
    let moving = added.iter().map(|h| h.old()).collect::<HashSet<_>>();
    if !has_overlap(&rows, &moving) { return Ok(()); }
    let raw = e.value(scene(e, t)?)?;
    let settings = raw.follow("toolsettings").and_then(|s| s.follow("sequencer_tool_settings"));
    let tool = match settings.map_or(2, |s| s.int("overlap_mode")) {
        1 => "OVERWRITE", 2 => "SHUFFLE", _ => "RIPPLE",
    };
    let flags = settings.map_or(3, |s| s.int("ripple_flag"));
    let explicit = p.get("overlap_mode").and_then(Value::as_str);
    let move_after = operator_bool(p, "move_strips_after_add", true)?;
    let mut inputs = effect_inputs(e, &rows)?;
    // Overwriting trims a new effect's inputs; every other mode moves the effect as a whole.
    if explicit.unwrap_or(tool) != "OVERWRITE" || move_after {
        inputs.retain(|id, _| !moving.contains(id));
    }
    if move_after || explicit.is_none() && tool == "SHUFFLE" {
        return shuffle_group_vertical(e, t, &rows, &moving, &inputs);
    }
    let sync = t.area_space(e).and_then(|(_, h)| e.value(h).ok()).is_some_and(|v| v.int("flag") & 2 != 0);
    resolve_slide_overlap(e, t, &rows, &moving, &moving, &inputs, explicit.unwrap_or(tool), flags, sync)
}

/// `transform_shuffle_vertical`: the group moves up together to the first free channels.
fn shuffle_group_vertical(
    e: &mut NativeEngine, t: &Targets, rows: &[Strip], moving: &HashSet<u64>,
    inputs: &HashMap<u64, [u64; 2]>,
) -> Rna<()> {
    let blocked = e.value(parent(e, t)?)?.list("channels").filter(|c| c.int("flag") & 3 != 0)
        .map(|c| c.int("index")).collect::<HashSet<_>>();
    let group = rows.iter().filter(|r| moving.contains(&r.h.old())).collect::<Vec<_>>();
    let top = group.iter().map(|r| r.ch).max().unwrap_or(128);
    let delta = (1..=128 - top).find(|delta| group.iter().all(|row| {
        let channel = row.ch + delta;
        !blocked.contains(&channel) && !rows.iter().any(|other|
            !moving.contains(&other.h.old()) && other.ch == channel && overlaps(other.range, row.range))
    }));
    let (dx, dy) = match delta {
        Some(delta) => (0, delta as i32),
        None => (horizontal_shuffle(rows, moving, inputs), 0),
    };
    let moves: Vec<_> = group.iter().map(|r| (r.h, dx, dy, 0)).collect();
    e.vse_slide_batch(&moves)?;
    Ok(())
}

pub(in crate::native_script_ops::ops) fn place_timeline_group(
    e: &mut NativeEngine, t: &Targets, group: &[Handle], paste: bool,
) -> Rna<()> {
    if group.is_empty() { return Ok(()); }
    let rows = strips(e, t)?;
    let moving = group.iter().map(|h| h.old()).collect::<HashSet<_>>();
    if !has_overlap(&rows, &moving) { return Ok(()); }
    let raw = e.value(scene(e, t)?)?;
    let settings = raw.follow("toolsettings").and_then(|s| s.follow("sequencer_tool_settings"));
    let mode = match settings.map_or(0, |s| s.int("overlap_mode")) {
        1 => "OVERWRITE", 2 => "SHUFFLE", _ => "RIPPLE",
    };
    let inputs = effect_inputs(e, &rows)?;
    if paste && mode == "SHUFFLE" {
        return shuffle_group_vertical(e, t, &rows, &moving, &inputs);
    }
    let flags = settings.map_or(3, |s| s.int("ripple_flag"));
    let sync = paste && t.area_space(e).and_then(|(_, h)| e.value(h).ok()).is_some_and(|v| v.int("flag") & 2 != 0);
    resolve_slide_overlap(e, t, &rows, &moving, &moving, &inputs, mode, flags, sync)
}

fn resolve_slide_overlap(
    e: &mut NativeEngine, t: &Targets, rows: &[Strip], moving: &HashSet<u64>, effects: &HashSet<u64>,
    inputs: &HashMap<u64, [u64; 2]>, how: &str, ripple: i64, sync: bool,
) -> Rna<()> {
    if !has_overlap(rows, moving) { return Ok(()); }
    match how {
        "OVERWRITE" => overwrite_slide(e, t, rows, moving, inputs)?,
        "RIPPLE" => {
            let standalone = moving.iter().copied().filter(|id| !inputs.contains_key(id)).collect();
            slide_ripple(e, t, &standalone, ripple & 1 != 0, ripple & 2 != 0, ripple & 4 != 0)?;
        }
        _ => shuffle_slide(e, t, rows, moving, effects, inputs, sync)?,
    }
    let owner = e.value(parent(e,t)?)?;
    let blocked = owner.list("channels").filter(|c| c.int("flag") & 3 != 0)
        .map(|c| c.int("index")).collect::<HashSet<_>>();
    let mut placed = strips(e, t)?;
    if !has_overlap(&placed, moving) { return Ok(()); }
    for i in 0..placed.len() {
        let row = &placed[i];
        if !moving.contains(&row.h.old()) { continue; }
        let free = |channel| !placed.iter().enumerate().any(|(j, p)|
            j != i && p.ch == channel && overlaps(p.range, row.range));
        if free(row.ch) { continue; }
        if let Some(channel) = ((row.ch + 1)..=128).find(|ch| !blocked.contains(ch) && free(*ch)) {
            e.vse_slide_strip(row.h, 0, (channel - row.ch) as i32, 0)?;
            placed[i].ch = channel;
        } else {
            let dx = horizontal_shuffle(&placed, &HashSet::from([row.h.old()]), inputs);
            if dx != 0 {
                e.vse_slide_strip(row.h, dx, 0, 0)?;
                placed = strips(e, t)?;
            }
        }
    }
    Ok(())
}

/// Resolves the overlaps left by a timeline transform that moved or resized `moved`, with the
/// tool settings' overlap mode, as `transform_handle_overlap` does.
pub(in crate::native_script_ops::ops) fn resolve_transformed(
    e: &mut NativeEngine, t: &Targets, moved: &[Handle],
) -> Rna<()> {
    let value = e.value(scene(e, t)?)?;
    let settings = value.follow("toolsettings").and_then(|t| t.follow("sequencer_tool_settings"));
    let how = match settings.map_or(0, |s| s.int("overlap_mode")) {
        1 => "OVERWRITE",
        2 => "SHUFFLE",
        _ => "RIPPLE",
    };
    let ripple = settings.map_or(3, |s| s.int("ripple_flag"));
    let sync = t.area_space(e).and_then(|(_, h)| e.value(h).ok()).is_some_and(|s| s.int("flag") & 2 != 0);
    let rows = strips(e, t)?;
    let inputs = effect_inputs(e, &rows)?;
    let links: Vec<_> = inputs.iter().map(|(&id, &pair)| (id, pair)).collect();
    let moving = effect_closure(&links, moved.iter().map(|h| h.old()).collect(), false);
    resolve_slide_overlap(e, t, &rows, &moving, &moving, &inputs, how, ripple, sync)
}

pub(super) fn slide(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let [x,y]=p.get("value").and_then(vec2).or_else(||{
        let view=View::get(e,t).ok()?;let a=view.to_view(event_point(t,false)?);let b=view.to_view(event_point(t,true)?);
        Some([b[0]-a[0],b[1]-a[1]])
    }).unwrap_or([0.,0.]);
    let dy=y.round() as i32;
    let sc = scene(e, t)?;
    let s = e.value(sc)?;
    let settings = s.follow("toolsettings").and_then(|t| t.follow("sequencer_tool_settings"));
    let default_mode = match settings.map_or(0, |s| s.int("overlap_mode")) {
        1 => "OVERWRITE",
        2 => "SHUFFLE",
        _ => "RIPPLE",
    };
    let how=choice(p,"overlap_mode",default_mode,&["SHUFFLE","RIPPLE","OVERWRITE"])?;
    let explicit = p.contains_key("overlap_mode");
    let ripple = settings.map_or(3, |s| s.int("ripple_flag"));
    let ripple = if explicit {
        i64::from(operator_bool(p,"all_channels",true)?)
            | (i64::from(operator_bool(p,"markers",true)?) << 1)
            | (i64::from(operator_bool(p,"insert",false)?) << 2)
    } else { ripple };
    let sync = t.area_space(e).and_then(|(_, h)| e.value(h).ok()).is_some_and(|s| s.int("flag") & 2 != 0);
    let rows=strips(e,t)?;
    let mut retimed=HashSet::new();
    let mut retiming_sources=Vec::new();
    let mut limits=[i32::MIN,i32::MAX];
    for r in rows.iter().filter(|r|!r.locked&&r.flag&(1<<19)!=0) {
        let keys=e.vse_selected_retime_frames(r.h)?;
        if keys.is_empty(){continue;}
        retiming_sources.extend(keys.into_iter().map(|f|(f,r.ch)));
        retimed.insert(r.h.old());
        let local=e.vse_retiming_slide_limits(r.h)?;
        limits=[limits[0].max(local[0]),limits[1].min(local[1])];
    }
    if !retimed.is_empty(){
        let dx=slide_snap(e,p,t,s,&rows,&retimed,&mut retiming_sources,x.round() as i32,limits)?
            .clamp(limits[0],limits[1]);
        if dx!=0 {
            for r in rows.iter().filter(|r|retimed.contains(&r.h.old())){e.vse_retime(r.h,"slide_selected",dx,0.)?;}
            let rows = strips(e, t)?;
            let inputs = effect_inputs(e, &rows)?;
            let links: Vec<_> = inputs.iter().map(|(&id, &pair)| (id, pair)).collect();
            let moving = effect_closure(&links, retimed, false);
            resolve_slide_overlap(e, t, &rows, &moving, &moving, &inputs, how, ripple, sync)?;
        }
        return Ok(FINISHED);
    }
    let selected=rows.iter().filter(|r|r.selected()&&!r.locked).collect::<Vec<_>>();
    if selected.is_empty() { return Ok(CANCELLED); }
    let min=selected.iter().filter(|r|r.flag&6==0).map(|r|r.ch).min().unwrap_or(1) as i32;
    let max=selected.iter().filter(|r|r.flag&6==0).map(|r|r.ch).max().unwrap_or(128) as i32;
    let dy=dy.clamp(1-min,128-max);
    let mut links = Vec::new();
    for row in &rows {
        let strip = e.value(row.h)?;
        let inputs = [strip.ptr("input1"),strip.ptr("input2")];
        if inputs[0]!=0 || inputs[1]!=0 { links.push((row.h.old(), inputs)); }
    }
    let moving = effect_closure(&links, selected.iter().map(|s| s.h.old()).collect(), false);
    let full = selected.iter().filter(|s|s.flag&6==0).map(|s|s.h.old()).collect::<HashSet<_>>();
    let effects = effect_closure(&links, full.clone(), true);
    let mut sources=Vec::with_capacity(selected.len()*2);
    for r in &selected {
        let channel=r.ch+i64::from(dy);
        let limit=r.range[1].saturating_sub(r.range[0]).saturating_sub(1).max(0);
        match r.flag&6 {
            2=>limits[1]=limits[1].min(limit),
            4=>limits[0]=limits[0].max(-limit),
            _=>{},
        }
        if r.flag&6!=4{sources.push((r.range[0],channel));}
        if r.flag&6!=2{sources.push((r.range[1],channel));}
        if let Some((_,inputs))=links.iter().find(|(id,_)|*id==r.h.old())
            && !inputs.iter().any(|id|rows.iter().any(|s|s.h.old()==*id&&s.selected()))
        {
            limits=[0,0];
        }
    }
    let dx = slide_snap(e,p,t,s,&rows,&moving,&mut sources,x.round() as i32,limits)?.clamp(limits[0],limits[1]);
    if dx==0&&dy==0{return Ok(FINISHED);}
    let moves: Vec<_> = selected.iter().map(|r| (r.h, dx, dy, r.flag & 6)).collect();
    e.vse_slide_batch(&moves)?;
    let mapped=rows.iter().map(|r|(r.h.old(),r)).collect::<std::collections::HashMap<_,_>>();
    let base_input=|mut id,right| {
        for _ in 0..links.len() {
            let Some(&(_, [a,b]))=links.iter().find(|(strip,_)|*strip==id)else{break;};
            id=if b!=0&&mapped.get(&a).zip(mapped.get(&b)).is_some_and(|(a,b)|
                if right{b.range[0]>a.range[0]}else{b.range[0]<a.range[0]}){b}else{a};
        }
        mapped.get(&id).copied()
    };
    let adjusted = links.iter().filter_map(|&(id,[a,b])|{
        if full.contains(&id){return None;}
        let both_handles=a!=0&&b!=0&&base_input(id,false).is_some_and(|r|r.flag&4!=0)
            &&base_input(id,true).is_some_and(|r|r.flag&2!=0);
        (effects.contains(&id)||both_handles).then(||mapped.get(&id).map(|r|(r.h,dx))).flatten()
    }).collect::<Vec<_>>();
    e.vse_shift_strip_animation(sc,&adjusted)?;
    if sync { slide_markers(e, sc, dx, None)?; }
    let rows=strips(e,t)?;
    let inputs: HashMap<_, _> = links.iter().copied().collect();
    resolve_slide_overlap(e, t, &rows, &moving, &effects, &inputs, how, ripple, sync)?;
    let space = t.area_space(e).map(|(_, h)| h);
    if let Some(h) = space {
        let flag = e.value(h)?.int("flag");
        if flag & (1 << 4) != 0 {
            if operator_bool(p, "use_restore_handle_selection", false)? {
                let updates = selected.into_iter().filter(|s| s.flag & 6 != 0)
                    .map(|s| (s.h, s.flag & !6)).collect::<Vec<_>>();
                e.vse_strip_flag_updates(&updates)?;
            }
            e.set_i32(h, "flag", (flag & !(1 << 4)) as i32)?;
        }
    }
    Ok(FINISHED)
}
