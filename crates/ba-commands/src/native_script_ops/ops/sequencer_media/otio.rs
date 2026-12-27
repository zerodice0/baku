use super::*;
use ba_edit::otio::{self, Clip, Media, Timeline, Track};
use std::{collections::{BTreeMap,HashMap,HashSet},path::{Path,PathBuf}};

const PROPERTIES: &[&str] = &["blend_type","blend_alpha","volume","pan","color_tag","text","font_size","color","alignment_x","anchor_x","anchor_y","location","wrap_width","space_line","abs_space_line","use_absolute_line_spacing","use_shadow","use_outline","use_box","shadow_color","outline_color","box_color","box_margin","box_roundness","use_flip_x","use_flip_y","use_reverse_frames","strobe","use_deinterlace","use_proxy","speed_factor","speed_control","speed_length","speed_frame_number","angle","blur_width","transition_type","direction","size_x","size_y"];
const CHILDREN: &[(&str,&[&str])]=&[
    ("transform",&["offset_x","offset_y","scale_x","scale_y","rotation","origin","filter"]),
    ("crop",&["min_x","max_x","min_y","max_y"]),
];

fn foreign(e: &NativeEngine, h: Handle) -> Map<String,Value> {
    e.idprop_get(h,"otio_metadata").ok().and_then(|v|v.as_object().map(|map|map.iter()
        .filter_map(|(key,data)|serde_json::from_str(data.as_str()?).ok().map(|v|(key.clone(),v))).collect()))
        .unwrap_or_default()
}

fn store_foreign(e: &mut NativeEngine, h: Handle, metadata: &Map<String,Value>) -> Rna<()> {
    if metadata.is_empty() { return Ok(()); }
    let serialized = metadata.iter().map(|(key,value)|(key.clone(),json!(value.to_string()))).collect::<Map<_,_>>();
    e.idprop_set(h,"otio_metadata",Value::Object(serialized))
}

fn resolve_parameter(id: &str, value: Value, kind: &str) -> Value {
    json!({"Parameter ID":id,"Parameter Value":value,"Variant Type":kind,"Key Frames":{}})
}

fn resolve_effect(name: &str, title: &str, kind: i32, parameters: Vec<Value>) -> Value {
    json!({"Effect Name":name,"Name":title,"Enabled":true,"Type":kind,"Parameters":parameters})
}

fn color_hex(color: [f32;3]) -> String {
    let [r,g,b]=color.map(|v|(v.clamp(0.,1.)*255.).round() as u8);
    format!("#{r:02x}{g:02x}{b:02x}")
}

fn color_value(text: &str) -> Option<[f64;3]> {
    let text=text.strip_prefix('#').or_else(||text.strip_prefix("0x")).unwrap_or(text);
    let color=u32::from_str_radix(text,16).ok()?;
    Some([16,8,0].map(|shift|f64::from((color>>shift)&255)/255.))
}

fn generator(e: &NativeEngine, h: Handle, strip: ba_blend::Value<'_>, kind: &str, resolve: bool) -> Media {
    let mut name=kind.to_owned();
    let mut params: Value=e.idprop_get(h,"otio_generator_parameters").ok()
        .and_then(|v|serde_json::from_str(v.as_str()?).ok()).unwrap_or_else(||json!({}));
    let mut metadata: Value=e.idprop_get(h,"otio_generator_metadata").ok()
        .and_then(|v|serde_json::from_str(v.as_str()?).ok()).unwrap_or_else(||json!({}));
    if resolve {
        let effect=strip.follow("effectdata").and_then(|data|match kind {
            "COLOR" => {
                name="Solid Color".into();
                Some(resolve_effect("Solid Color","Generator",5,
                    vec![resolve_parameter("color",json!(color_hex(data.floats::<3>("col"))),"Color")]))
            }
            "TEXT" => {
                name="Rich".into();
                let text=e.get_json(h,"text").ok().and_then(|v|v.as_str().map(str::to_owned)).unwrap_or_default();
                let html=text.replace('&',"&amp;").replace('<',"&lt;").replace('>',"&gt;").replace('\n',"<br>");
                let title=format!("<span style=\"font-size:{}pt; color:{};\">{html}</span>",data.float("text_size"),color_hex(data.floats::<3>("color")));
                Some(resolve_effect("Rich Text","Rich Text",24,vec![
                    json!({"Parameter ID":"title blob","Title HTML":title}),
                    resolve_parameter("rich text",json!(text),"String"),
                    resolve_parameter("position",json!(data.floats::<2>("loc")),"POINTF")
                ]))
            }
            _=>None
        });
        if let Some(effect)=effect {
            params["Resolve_OTIO"]=json!([effect]);
            metadata["Resolve_OTIO"]["Generator Type"]=json!(name);
        }
    }
    Media::Generator { kind:name,parameters:params,metadata }
}
fn resolve_effects(clip: &Clip) -> impl Iterator<Item=&Value> {
    let generator=match &clip.media {
        Media::Generator{parameters,..}=>parameters["Resolve_OTIO"].as_array(),
        _=>None,
    };
    let clip_meta=clip.metadata.get("Resolve_OTIO").and_then(|v|v.get("Effects"));
    clip.effects.iter().filter_map(|e|e["metadata"].get("Resolve_OTIO"))
        .chain(generator.into_iter().flatten())
        .chain(clip_meta.filter(|value|value.is_object()))
        .chain(clip_meta.and_then(Value::as_array).into_iter().flatten())
        .filter(|e|e["Enabled"]!=false)
}

fn resolve_param<'a>(effect: &'a Value, id: &str) -> Option<&'a Value> {
    effect["Parameters"].as_array()?.iter().find(|p|p["Parameter ID"]==id)
}

fn resolve_value<'a>(effect: &'a Value, id: &str) -> Option<&'a Value> {
    resolve_param(effect,id)?.get("Parameter Value")
}

fn resolve_animated(
    e: &mut NativeEngine, h: Handle, clip: &Clip, effect: &Value, parameter: &str,
    property: &str, convert: impl Fn(f64)->f64,
) -> Rna<()> {
    let Some(param)=resolve_param(effect,parameter) else {return Ok(());};
    let Some(keys)=param["Key Frames"].as_object() else {
        if let Some(value)=param["Parameter Value"].as_f64() {e.set_json(h,property,json!(convert(value)))?;}
        return Ok(());
    };
    let mut keys=keys.iter().filter_map(|(at,key)|Some((at.parse::<f64>().ok()?,key["Value"].as_f64()?)))
        .filter(|(at,value)|at.is_finite()&&value.is_finite()).collect::<Vec<_>>();
    keys.sort_by(|a,b|a.0.total_cmp(&b.0));
    for &(at,value) in &keys {
        e.set_json(h,property,json!(convert(value)))?;
        e.keyframe_insert(h,property,0,Some(f64::from(clip.start)+at))?;
    }
    if let Some(value)=param["Parameter Value"].as_f64().or_else(||keys.first().map(|v|v.1)) {
        e.set_json(h,property,json!(convert(value)))?;
    }
    Ok(())
}

fn apply_resolve(e: &mut NativeEngine, h: Handle, clip: &Clip) -> Rna<()> {
    let scene=e.value(h)?.file().get(h.owner()).ok_or_else(||ShimError::missing("OTIO strip scene"))?;
    let scene_size=[scene.int("r.xsch").max(1) as f64,scene.int("r.ysch").max(1) as f64];
    let strip=e.value(h)?;
    let element=strip.follow("data").and_then(|data|data.follow("stripdata"));
    let width=element.map_or(0,|v|v.int("orig_width"));
    let height=element.map_or(0,|v|v.int("orig_height"));
    let media_size=if width>0&&height>0{[width as f64,height as f64]}else{scene_size};
    let transform=e.ptr(h,"transform")?;
    let crop=e.ptr(h,"crop")?;
    let fit=transform.map(|tr|e.value(tr).map(|v|[v.float("scale_x"),v.float("scale_y")])).transpose()?.unwrap_or([1.;2]);
    for effect in resolve_effects(clip) {
        match effect["Effect Name"].as_str().unwrap_or_default(){
            "Composite"=>resolve_animated(e,h,clip,effect,"opacity","blend_alpha",|v|v/100.)?,
            "Fairlight Clip Pan"=>resolve_animated(e,h,clip,effect,"pan","pan",|v|v/100.)?,
            "Fairlight Clip Volume and Fades"=>resolve_animated(e,h,clip,effect,"volume","volume",|db|10_f64.powf(db/20.))?,
            "Edge Wipe"=>resolve_animated(e,h,clip,effect,"angle","angle",f64::to_radians)?,
            "Solid Color"=>{
                if let Some(color)=resolve_value(effect,"color").and_then(Value::as_str).and_then(color_value){
                    e.set_json(h,"color",json!(color))?;
                }
            }
            "Rich Text"=>{
                for (id,property) in [("rich text","text"),("position","location")] {
                    if let Some(value)=resolve_value(effect,id) {e.set_json(h,property,value.clone())?;}
                }
            }
            "Transform"=>if let Some(tr)=transform {
                for (id,property,factor) in [
                    ("transformationZoomX","scale_x",f64::from(fit[0])),
                    ("transformationZoomY","scale_y",f64::from(fit[1])),
                    ("transformationPan","offset_x",scene_size[0]),
                    ("transformationTilt","offset_y",scene_size[1]),
                    ("transformationRotationAngle","rotation",std::f64::consts::PI/180.),
                ] {resolve_animated(e,tr,clip,effect,id,property,|v|v*factor)?;}
                if let Some(anchor)=resolve_value(effect,"transformationAnchorPoint").and_then(vec2) {
                    let origin:[f64;2]=std::array::from_fn(|i|0.5+anchor[i]*scene_size[i]/media_size[i]);
                    e.set_json(tr,"origin",json!(origin))?;
                }
                for (id,property) in [("transformationFlipX","use_flip_x"),("transformationFlipY","use_flip_y")] {
                    if let Some(value)=resolve_value(effect,id).and_then(Value::as_bool) {e.set_json(h,property,json!(value))?;}
                }
            },
            "Cropping"=>if let Some(crop)=crop {
                for (id,property,factor) in [("cropLeft","min_x",media_size[0]),("cropRight","max_x",media_size[0]),
                    ("cropBottom","min_y",media_size[1]),("cropTop","max_y",media_size[1])] {
                    resolve_animated(e,crop,clip,effect,id,property,|v|(v*factor).round())?;
                }
            },
            _=>{}
        }
    }
    if let Media::Generator{parameters,..}=&clip.media
        && let Some(color)=parameters["kdenlive"]["color"].as_str().and_then(color_value)
    {
        e.set_json(h,"color",json!(color))?;
    }
    Ok(())
}


pub(super) fn export_poll(e:&NativeEngine,t:&Targets,_:&str)->bool{
    editor(e,t).and_then(|h|e.value(h)).is_ok_and(|ed|ed.ptr("seqbase.first")!=0)
}
fn export_tracks(e:&NativeEngine,parent:Handle,rate:f64,resolve:bool,active:&mut HashSet<u64>)->Rna<Vec<Track>>{
    let mut tracks=BTreeMap::<(bool,i32),Track>::new();
    let mut links=Vec::new();
    let mut effects=HashMap::<u64,Value>::new();
    let mut inline=HashSet::new();
    let mut consumers=HashMap::<u64,usize>::new();
    let v=e.value(parent)?;
    let channels=v.list("channels").map(|c|(c.int("index") as i32,c)).collect::<HashMap<_,_>>();
    let rows=e.collection_items(parent,"strips")?;
    let mut link_groups=HashMap::new();
    if resolve {
        let mut next=0;
        for &h in &rows {
            if link_groups.contains_key(&h.old()) { continue; }
            let strip=e.value(h)?;
            if strip.ptr("connections.first")==0 { continue; }
            next+=1;
            link_groups.insert(h.old(),next);
            for link in strip.list("connections") {link_groups.insert(link.ptr("strip_ref"),next);}
        }
    }
    for &h in &rows {
        let s=e.value(h)?;
        for id in [s.ptr("input1"),s.ptr("input2")] {
            if id!=0 {*consumers.entry(id).or_default()+=1;}
        }
    }
    for &h in &rows{
        let s=e.value(h)?;
        if let Some(input)=s.follow("input1").filter(|input|s.ptr("input2")==0 &&
            !consumers.contains_key(&s.old()) && consumers.get(&input.old())==Some(&1) &&
            input.ptr("input1")==0 && s.int("channel")==input.int("channel")+1 &&
            matches!(input.int("type"),0..=4|28|31|41) && s.ptr("connections.first")==0 &&
            bounds(s,rate)==bounds(*input,rate)){
            let p=strip_properties(e,h)?;
            let name=ba_core::dom::vse::name(s);
            let kind=p.get("type").and_then(Value::as_str).unwrap_or("");
            let mut metadata=foreign(e,h);
            metadata.insert("blender".into(),json!({"strip":p,"muted":s.int("flag")&(1<<5)!=0}));
            let effect=if kind=="SPEED" {
                let speed=s.follow("effectdata").map_or(1.,|v|f64::from(v.float("speed_fader")));
                if speed==0.{json!({"OTIO_SCHEMA":"FreezeFrame.1","name":name,"effect_name":"FreezeFrame","metadata":metadata,"time_scalar":0.})}
                else{json!({"OTIO_SCHEMA":"LinearTimeWarp.1","name":name,"effect_name":"LinearTimeWarp","metadata":metadata,"time_scalar":speed})}
            }else{json!({"OTIO_SCHEMA":"Effect.1","name":name,"effect_name":kind,"metadata":metadata})};
            effects.insert(input.old(),effect);
            inline.insert(s.old());
        }
    }
    for &h in &rows {
        let s=e.value(h)?;
        let channel=s.int("channel") as i32;
        let ty=e.get_json(h,"type")?;
        let kind=ty.as_str().unwrap_or("");
        if inline.contains(&s.old()){continue;}
        if matches!(kind, "CROSS" | "GAMMA_CROSS" | "WIPE") {
            if let (Some(from), Some(to)) = (s.follow("input1"), s.follow("input2"))
                && from.int("channel") == to.int("channel")
            {
                links.push((from.int("channel") as i32, ba_core::dom::vse::name(from),
                    ba_core::dom::vse::name(to), ba_core::dom::vse::name(s),
                    strip_properties(e, h)?, foreign(e, h), s.int("flag") & (1 << 5) != 0));
            }
            continue;
        }
        let [start,end]=bounds(s,rate);
        let duration=end.saturating_sub(start);
        let mut props=strip_properties(e,h)?;
        for (field,key) in [("input1","input_1"),("input2","input_2")] {
            if let Some(v)=s.follow(field){props.insert(key.into(),json!(ba_core::dom::vse::name(v)));}
        }
        let single=s.int("flag")&(1<<18)!=0;
        let mut source_start=if single{0}else{start-(s.float("start") as i32)+s.int("anim_startofs") as i32};
        let mut source_duration=if single{duration}else{content_length(s,rate)+s.int("anim_startofs") as i32+s.int("anim_endofs") as i32};
        let mut source_seconds=None;
        let media=match kind {
            "IMAGE"|"MOVIE"=>{
                let Some(data)=s.follow("data")else{continue;};
                let dir=files::logical_path(e,data.string("dirpath"));
                let files=data.array("stripdata").take(data.int("stripdata_num").max(0) as usize).map(|p|p.string("filename")).collect::<Vec<_>>();
                match files.as_slice(){
                    []=>Media::Missing,
                    [name]=>Media::External(dir.join(name).to_string_lossy().into_owned()),
                    _=>image_sequence(&dir,&files).unwrap_or(Media::Missing),
                }
            }
            "SOUND"=>{
                source_seconds=Some(f64::from(source_start)/rate-f64::from(s.float("sound_offset")));
                source_start=(source_seconds.unwrap_or(0.)*rate).round() as i32;
                s.follow("sound").map(|v|Media::External(files::logical_path(e,v.string("filepath")).to_string_lossy().into_owned())).unwrap_or(Media::Missing)
            }
            "META"=>{
                let inner_origin=s.list("seqbase").map(|v|bounds(v,rate)[0]).min().unwrap_or(start);
                source_start=start-inner_origin;
                let tracks = export_tracks(e, h, rate, resolve, active)?;
                if tracks.is_empty() { continue; }
                Media::Nested(tracks)
            }
            "SCENE"=>{
                if let Some(sc)=e.ptr(h,"scene")?{
                    let src=e.value(sc)?;
                    props.insert("scene".into(),json!(src.id_name()));
                    props.insert("source_scene_start".into(),json!(src.int("r.sfra")));
                    props.insert("source_scene_end".into(),json!(src.int("r.efra")));
                    props.insert("source_scene_rate".into(),json!(fps(src)));
                    if s.int("flag")&(1<<30)!=0 && active.insert(sc.old()) {
                        let inner=if let Some(ed)=e.ptr(sc,"sequence_editor")?{export_tracks(e,ed,fps(src),resolve,active)?}else{Vec::new()};
                        active.remove(&sc.old());
                        if inner.is_empty() { continue; }
                        Media::Nested(inner)
                    }else{Media::Missing}
                }else{Media::Missing}
            }
            "MASK"|"MOVIECLIP"|"MULTICAM"=>continue,
            _=>{source_duration=source_duration.max(duration);generator(e,h,s,kind,resolve)},
        };
        let audio=kind=="SOUND";
        let track=tracks.entry((audio,channel)).or_insert_with(||{
            let row=channels.get(&channel);
            Track {name:row.map_or_else(String::new,|c|c.string("name").to_owned()),channel,audio,muted:row.is_some_and(|c|c.int("flag")&2!=0),locked:row.is_some_and(|c|c.int("flag")&1!=0),..Default::default()}
        });
        let mut clip_effects=effects.remove(&s.old()).into_iter().collect::<Vec<_>>();
        if resolve {
            let parameter=|id:&str,n:f64|json!({"Parameter ID":id,"Parameter Value":n,"Variant Type":"Double","Key Frames":{}});
            let mut push=|name:&str,title:&str,kind:i32,params:Vec<Value>|clip_effects.push(json!({
                "OTIO_SCHEMA":"Effect.1","name":"","effect_name":"Resolve Effect","metadata":{
                    "Resolve_OTIO":{"Effect Name":name,"Name":title,"Enabled":true,"Type":kind,"Parameters":params}
                }
            }));
            if audio{
                push("Fairlight Clip Volume and Fades","Volume",62,vec![parameter("volume",(20.*f64::from(s.float("volume")).log10()).max(-100.))]);
                push("Fairlight Clip Pan","Pan",72,vec![parameter("pan",f64::from(s.float("pan"))*100.)]);
            }else{
                push("Composite","Composite",4,vec![parameter("opacity",f64::from(s.float("blend_opacity")))]);
            }
        }
        let mut metadata=foreign(e,h);
        if resolve && let Some(group)=link_groups.get(&s.old()) {
            metadata.entry("Resolve_OTIO").or_insert_with(||json!({}))["Link Group ID"]=json!(group);
        }
        track.clips.push(Clip {name:ba_core::dom::vse::name(s).into(),start,duration,source_start,source_duration,
            source_seconds,media,muted:s.int("flag")&(1<<5)!=0,properties:props,metadata,effects:clip_effects});
    }
    for (channel,from,to,label,properties,metadata,muted) in links {
        let Some(track)=tracks.get_mut(&(false,channel))else{continue;};
        let Some(mut i)=track.clips.iter().position(|c|c.name==from)else{continue;};
        let Some(mut j)=track.clips.iter().position(|c|c.name==to)else{continue;};
        if track.clips[i].start>track.clips[j].start{std::mem::swap(&mut i,&mut j);}
        let end=track.clips[i].start.saturating_add(track.clips[i].duration);
        let duration=track.clips[j].start.saturating_sub(end);
        if duration<=0{continue;}
        let input=duration/2;let output=duration-input;
        track.clips[i].duration+=input;
        track.clips[j].start-=output;
        track.clips[j].duration+=output;
        track.clips[j].source_start-=output;
        track.clips.push(Clip{name:label.into(),start:end+input,media:Media::Transition{input,output},properties,metadata,muted,..Default::default()});
    }
    Ok(tracks.into_values().collect())
}

fn strip_properties(e:&NativeEngine,h:Handle)->Rna<Map<String,Value>>{
    let mut props=Map::new();
    props.insert("type".into(),e.get_json(h,"type")?);
    for &key in PROPERTIES{
        if let Ok(v)=e.get_json(h,key)&&!v.is_null(){props.insert(key.to_owned(),v);}
    }
    for &(field,keys) in CHILDREN{
        if let Some(child)=e.ptr(h,field)?{
            let mut payload=Map::new();
            for &key in keys{if let Ok(v)=e.get_json(child,key)&&!v.is_null(){payload.insert(key.to_owned(),v);}}
            if !payload.is_empty(){props.insert(field.to_owned(),Value::Object(payload));}
        }
    }
    Ok(props)
}
fn image_sequence(dir:&Path,names:&[&str])->Option<Media>{
    fn digits(name:&str)->Option<(&str,&str,&str)>{
        let end=name.rfind(|c:char|c.is_ascii_digit())?+1;
        let start=name[..end].rfind(|c:char|!c.is_ascii_digit()).map_or(0,|i|i+name[i..].chars().next().map_or(1,char::len_utf8));
        Some((&name[..start],&name[start..end],&name[end..]))
    }
    let (prefix,n,suffix)=digits(names[0])?;
    let first=n.parse::<i32>().ok()?;
    let step=digits(names[1])?.1.parse::<i32>().ok()?.checked_sub(first)?;
    let padding=n.len();
    if step<=0 || names.iter().enumerate().any(|(i,&name)|name!=format!("{prefix}{:0padding$}{suffix}",i64::from(first)+i as i64*i64::from(step))){return None;}
    Some(Media::Images{directory:format!("{}/",dir.to_string_lossy().trim_end_matches('/')),prefix:prefix.into(),suffix:suffix.into(),first,step,padding})
}
pub(super) fn export(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let path=operator_string(p,"filepath","")?;
    if path.is_empty(){return Ok(if t.invoked(){"INTERFACE"}else{CANCELLED});}
    let h=scene(run.engine,t)?;
    let s=run.engine.value(h)?;
    let ed=editor(run.engine,t)?;
    let rate=fps(s);
    let origin=run.engine.value(ed)?.list("seqbase").map(|v|bounds(v,rate)[0]).fold(s.int("r.sfra") as i32,i32::min);
    let resolve=operator_bool(p,"use_resolve_metadata",false)?;
    let tracks=export_tracks(run.engine,ed,rate,resolve,&mut HashSet::from([h.old()]))?;
    let markers=s.list("markers").map(|v|(v.int("frame") as i32,v.string("name").into())).collect();
    let mut tl=Timeline{name:s.id_name().to_owned(),rate,origin,markers,tracks,duration:0,resolve,metadata:foreign(run.engine,h)};
    tl.duration=tl.tracks.iter().flat_map(|t|&t.clips).map(|c|c.start+c.duration-origin).max().unwrap_or(0);
    let data=otio::export(&tl).map_err(files::err)?;
    let output=files::logical_path(run.engine,path);
    files::write(run,"wm.otio_export",&output,&data)?;
    Ok(FINISHED)
}
fn confined_asset(run:&Run<'_>,project:&Path,raw:&str)->Rna<PathBuf>{
    let path = if let Some(uri) = raw.strip_prefix("file://") {
        let uri = uri.strip_prefix("localhost").filter(|rest| rest.starts_with('/')).unwrap_or(uri);
        let bytes = uri.as_bytes();
        let mut decoded = Vec::with_capacity(bytes.len());
        let mut i = 0;
        while i < bytes.len() {
            if bytes[i] == b'%' && let Some(hex) = uri.get(i+1..i+3) && let Ok(n) = u8::from_str_radix(hex,16) {
                decoded.push(n);
                i += 3;
            } else {
                decoded.push(bytes[i]);
                i += 1;
            }
        }
        let text = String::from_utf8(decoded).map_err(files::err)?;
        #[cfg(windows)]
        let text = if text.starts_with('/') && text.as_bytes().get(2) == Some(&b':') { &text[1..] } else { &text };
        project.join(text)
    } else {
        project.join(raw)
    };
    run.jail.resolve("wm.otio_import",&path.to_string_lossy(),false).map_err(files::err)
}
fn add_tracks(run:&mut Run<'_>,parent:Handle,tracks:&[Track],project:&Path,rate:f64,scenes:&mut HashMap<String,Handle>,reports:&mut Vec<String>)->Rna<()> {
    let mut names=HashMap::new();
    let mut effects=Vec::new();
    let mut resolve_links=HashMap::<i64,Vec<Handle>>::new();
    for track in tracks{
        for h in run.engine.collection_items(parent,"channels")?{
            if run.engine.value(h)?.int("index")==i64::from(track.channel){
                if !track.name.is_empty(){run.engine.set_json(h,"name",json!(track.name))?;}
                run.engine.set_json(h,"mute",json!(track.muted))?;
                run.engine.set_json(h,"lock",json!(track.locked))?;
                break;
            }
        }
        let mut items=Vec::with_capacity(track.clips.len());
        for clip in &track.clips {
            if matches!(clip.media,Media::Transition{..}){items.push(None);continue;}
            let prop=|name|clip.properties.get(name).and_then(Value::as_str);
            if let Some(a)=prop("input_1") {
                effects.push((track.channel,clip,a,prop("input_2")));items.push(None);continue;
            }
            if clip.duration<=0{items.push(None);continue;}
            let Some(h)=add_clip(run,parent,track,clip,project,rate,scenes,reports)?else{
                reports.push(format!("Clip '{}' was not imported, its media is not supported",clip.name));
                items.push(None);continue;
            };
            names.insert(clip.name.as_str(),h);
            if let Some(group)=clip.metadata.get("Resolve_OTIO").and_then(|v|v["Link Group ID"].as_i64()) {
                resolve_links.entry(group).or_default().push(h);
            }
            items.push(Some(h));
        }
        for (i,clip) in track.clips.iter().enumerate(){
            let Media::Transition{input,output}=&clip.media else{continue;};
            let Some((Some(a),Some(b)))=i.checked_sub(1).and_then(|j|items.get(j)).zip(items.get(i+1))else{continue;};
            let [l,r]=bounds(run.engine.value(*a)?,rate);
            let [x,y]=bounds(run.engine.value(*b)?,rate);
            if x!=r{continue;}
            let from=r-*input;let to=x+*output;
            run.engine.vse_handles(*a,[l as f32,from as f32])?;
            run.engine.vse_handles(*b,[to as f32,y as f32])?;
            let kind=clip.properties.get("type").and_then(Value::as_str).unwrap_or_else(||{
                if clip.metadata.get("Resolve_OTIO").is_some_and(|m|m["Effects"]["Effect Name"]=="Edge Wipe"){"WIPE"}else{"CROSS"}
            });
            let h=run.engine.vse_new_strip(parent,NewStrip{kind,name:&clip.name,channel:track.channel,start:from,length:(to-from).max(1),inputs:[Some(*a),Some(*b)],..Default::default()})?;
            properties(run.engine,h,clip)?;
            names.insert(clip.name.as_str(),h);
        }
    }
    while !effects.is_empty() {
        let size = effects.len();
        let mut pending=Vec::new();
        for (channel,clip,a,b) in effects {
            let inputs=names.get(a).copied().and_then(|a|match b {
                Some(b)=>names.get(b).copied().map(|b|[Some(a),Some(b)]),
                None=>Some([Some(a),None]),
            });
            let Some(inputs)=inputs else{pending.push((channel,clip,a,b));continue;};
            let kind=clip.properties.get("type").and_then(Value::as_str).unwrap_or("CROSS");
            let h=run.engine.vse_new_strip(parent,NewStrip{kind,name:&clip.name,channel,start:clip.start,length:clip.duration.max(1),inputs,..Default::default()})?;
            run.engine.vse_handles(h,[clip.start as f32,clip.start.saturating_add(clip.duration) as f32])?;
            properties(run.engine,h,clip)?;
            names.insert(clip.name.as_str(),h);
        }
        if pending.len()==size {
            for (_,clip,_,_) in pending {
                reports.push(format!("Effect '{}' was not imported, its input strips are missing",clip.name));
            }
            break;
        }
        effects=pending;
    }
    for strips in resolve_links.into_values().filter(|v|v.len()>1) {
        run.engine.vse_connection_edit(parent,&strips,true,false)?;
    }
    Ok(())
}
fn properties(e:&mut NativeEngine,h:Handle,clip:&Clip)->Rna<()> {
    e.set_json(h,"mute",json!(clip.muted))?;
    store_foreign(e,h,&clip.metadata)?;
    apply_resolve(e,h,clip)?;
    for &name in PROPERTIES{
        if let Some(v)=clip.properties.get(name) && e.get_json(h,name).is_ok(){e.set_json(h,name,v.clone())?;}
    }
    for &(field,keys) in CHILDREN{
        if let Some(payload)=clip.properties.get(field).and_then(Value::as_object)&&let Some(child)=e.ptr(h,field)?{
            for &key in keys{if let Some(v)=payload.get(key)&&e.get_json(child,key).is_ok(){e.set_json(child,key,v.clone())?;}}
        }
    }
    Ok(())
}
fn add_clip(run:&mut Run<'_>,parent:Handle,track:&Track,clip:&Clip,project:&Path,rate:f64,scenes:&mut HashMap<String,Handle>,reports:&mut Vec<String>)->Rna<Option<Handle>>{
    let mut length=clip.duration.max(clip.source_duration).max(1);
    let mut start=clip.start.saturating_sub(clip.source_start);
    let mut source=None;let mut dimensions=[0;2];let mut source_fps=0.;let mut path=PathBuf::new();let mut sequence=None;
    let kind=match &clip.media{
        Media::External(raw)=>{
            path=confined_asset(run,project,raw)?;
            let k=if track.audio{"SOUND"}else if path.extension().and_then(|x|x.to_str()).is_some_and(|x| image::ImageFormat::from_extension(x).is_some()) {"IMAGE"}else{"MOVIE"};
            if !path.is_file(){return Ok(None);}
            let Ok((len,dims,fps))=super::super::super::rna::vse::media_metadata(&path,k,rate)else{return Ok(None);};
            length=len;dimensions=dims;source_fps=fps;
            if k=="IMAGE"{start=clip.start;}
            k
        }
        Media::Images{directory,prefix,suffix,first,step,padding}=>{
            let dir=confined_asset(run,project,directory)?;
            if length > 1_048_574 || *padding > 255 {
                return Err(ShimError::range("OTIO image sequence exceeds Blender strip limits"));
            }
            let mut names = Vec::with_capacity(length as usize);
            for i in 0..length {
                let name = format!("{prefix}{:0width$}{suffix}", i64::from(*first) + i64::from(i) * i64::from(*step), width = *padding);
                if name.len() >= 256 || name.contains(['/', '\\', '\0']) {
                    return Err(ShimError::value("invalid OTIO image sequence filename"));
                }
                let entry = run.jail.resolve("wm.otio_import", &dir.join(&name).to_string_lossy(), false).map_err(files::err)?;
                if i == 0 { path = entry; }
                names.push(name);
            }
            if let Ok((w,h))=image::image_dimensions(&path){dimensions=[w,h];}
            sequence=Some((dir,names));"IMAGE"
        }
        Media::Nested(tracks)=>{
            if clip.properties.get("type").is_some_and(|v|v=="SCENE")
                && let Some(name)=clip.properties.get("scene").and_then(Value::as_str)
            {
                let scene=if let Some(&existing)=scenes.get(name) {existing}else{
                    let nested=run.engine.create(Kind::Scene,name)?;
                    let first=clip.properties.get("source_scene_start").and_then(Value::as_i64).unwrap_or(1) as i32;
                    let last=clip.properties.get("source_scene_end").and_then(Value::as_i64).unwrap_or(i64::from(first).saturating_add(i64::from(length)-1)) as i32;
                    let fps=clip.properties.get("source_scene_rate").and_then(Value::as_f64).filter(|r|r.is_finite()&&*r>0.).unwrap_or(rate);
                    let nominal=fps.round().max(1.);
                    run.engine.vse_otio_setup(nested,[first,last],nominal as i32,(nominal/fps) as f32)?;
                    let editor=run.engine.vse_editor_create(nested)?;
                    scenes.insert(name.to_owned(),nested);
                    add_tracks(run,editor,tracks,project,fps,scenes,reports)?;
                    nested
                };
                source=Some(scene);
                "SCENE"
            }else{"META"}
        }
        Media::Generator{kind,..}=>match kind.as_str(){
            "COLOR"|"Solid Color"|"kdenlive:SolidColor"=>"COLOR",
            "TEXT"|"Text"=>"TEXT",
            k if k.starts_with("Rich")=>"TEXT",
            "ADJUSTMENT"=>"ADJUSTMENT",
            _=>return Ok(None),
        },
        Media::Missing=>{
            if clip.properties.get("type").is_some_and(|x|x=="SCENE") {
                source=clip.properties.get("scene").and_then(Value::as_str).and_then(|s|run.engine.find(Kind::Scene,s).ok());
                if source.is_none(){return Ok(None);}
                "SCENE"
            }else if clip.effects.iter().any(|e|e["metadata"]["Resolve_OTIO"]["Type"]==74)
                || clip.metadata.get("Resolve_OTIO").is_some_and(|m|m["Effects"]["Type"]==74)
            {"ADJUSTMENT"}else{return Ok(None);}
        }
        Media::Transition{..}=>return Ok(None),
    };
    let fit=resolve_effects(clip).find_map(|effect| {
        if effect["Effect Name"]!="Retime and Scaling" {return None;}
        match resolve_value(effect,"scale").and_then(Value::as_i64) {
            Some(1)=>Some("ORIGINAL"),Some(2)=>Some("FIT"),Some(3)=>Some("FILL"),Some(4)=>Some("STRETCH"),_=>None
        }
    }).unwrap_or("FIT");
    let fit=if dimensions.contains(&0){"ORIGINAL"}else{fit};
    let h=run.engine.vse_new_strip(parent,NewStrip{name:&clip.name,kind,start,length,channel:track.channel,path:&path.to_string_lossy(),source,dimensions,source_fps,fit,..Default::default()})?;
    if kind=="SOUND" && let Some(seconds)=clip.source_seconds {
        run.engine.set_json(h,"sound_offset",json!(f64::from(clip.source_start)/rate-seconds))?;
    }
    if let Media::Generator{parameters,metadata,..}=&clip.media {
        if parameters.is_object() {run.engine.idprop_set(h,"otio_generator_parameters",json!(parameters.to_string()))?;}
        if metadata.is_object() {run.engine.idprop_set(h,"otio_generator_metadata",json!(metadata.to_string()))?;}
    }
    if let Some((dir,names))=sequence {
        run.engine.vse_replace_images(h,&dir.to_string_lossy(),&names.iter().map(String::as_str).collect::<Vec<_>>(),dimensions)?;
    }
    if let Media::Nested(tracks)=&clip.media {
        if kind=="SCENE" {run.engine.set_json(h,"scene_input",json!("SEQUENCER"))?;}
        else {add_tracks(run,h,tracks,project,rate,scenes,reports)?;}
    }
    run.engine.vse_handles(h,[clip.start as f32,clip.start.saturating_add(clip.duration) as f32])?;
    properties(run.engine,h,clip)?;
    for effect in &clip.effects {
        let meta=&effect["metadata"]["blender"]["strip"];
        let schema=effect["OTIO_SCHEMA"].as_str().unwrap_or_default();
        let speed=schema.starts_with("LinearTimeWarp.")||schema.starts_with("FreezeFrame.");
        let kind=if speed{"SPEED"}else{meta["type"].as_str().or_else(||effect["effect_name"].as_str()).unwrap_or_default()};
        if !matches!(kind,"SPEED"|"GLOW"|"TRANSFORM"|"GAUSSIAN_BLUR"|"COMPOSITOR"){continue;}
        let factor=effect["time_scalar"].as_f64().unwrap_or(0.);
        if speed&&factor<0.{run.engine.set_json(h,"use_reverse_frames",json!(true))?;}
        if speed&&factor == -1.{continue;}
        let name=effect["name"].as_str().filter(|v|!v.is_empty()).unwrap_or(kind);
        let effect_handle=run.engine.vse_new_strip(parent,NewStrip{kind,name,start:clip.start,length:clip.duration.max(1),channel:(track.channel+1).min(128),inputs:[Some(h),None],..Default::default()})?;
        if speed {
            run.engine.set_json(effect_handle,"speed_control",json!("MULTIPLY"))?;
            run.engine.set_json(effect_handle,"speed_factor",json!(factor.abs()))?;
        }
        let mut metadata=effect["metadata"].as_object().cloned().unwrap_or_default();
        metadata.remove("blender");
        let payload=Clip{properties:meta.as_object().cloned().unwrap_or_default(),
            muted:effect["metadata"]["blender"]["muted"]==true,metadata,..Default::default()};
        properties(run.engine,effect_handle,&payload)?;
    }
    Ok(Some(h))
}
pub(super) fn import(run:&mut Run<'_>,p:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str>{
    let paths=files::chosen_paths(p)?;
    if paths.is_empty(){return Ok(if t.invoked(){"INTERFACE"}else{CANCELLED});}
    let sc=scene(run.engine,t)?;
    for path in paths {
        let input=files::media_path(run,"wm.otio_import",&path.to_string_lossy())?;
        let project=input.parent().unwrap_or(Path::new(""));
        let s=run.engine.value(sc)?;
        let tl=otio::import(&std::fs::read(&input).map_err(files::err)?,fps(s),s.int("r.sfra") as i32).map_err(files::err)?;
        let h=if s.follow("ed").is_some_and(|v|v.ptr("seqbase.first")!=0) {
            run.engine.create(Kind::Scene,if tl.name.is_empty(){"OTIO Import"}else{&tl.name})?
        }else{sc};
        let ed=run.engine.vse_editor_create(h)?;
        let nominal=tl.rate.round().max(1.);
        run.engine.vse_otio_setup(h,[tl.origin,tl.origin.saturating_add((tl.duration-1).max(0))],nominal as i32,(nominal/tl.rate) as f32)?;
        add_tracks(run,ed,&tl.tracks,project,tl.rate,&mut HashMap::new(),reports)?;
        store_foreign(run.engine,h,&tl.metadata)?;
        for (frame,name) in tl.markers{run.engine.timeline_marker_new(h,&name,frame)?;}
        if area(run.engine,t,"") {
            let layer=run.engine.value(h)?.list("view_layers").next().map(|v|v.string("name").to_owned()).unwrap_or_default();
            let camera=run.engine.value(h)?.ptr("camera");
            run.engine.vse_activate_scene(h.old(),&layer,camera)?;
        }
    }
    Ok(FINISHED)
}
