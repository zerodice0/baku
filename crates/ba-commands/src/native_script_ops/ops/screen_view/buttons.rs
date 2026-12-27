use super::*;
use super::super::data_blocks::{operator_bool,operator_string};

pub(super) fn button(t:&Targets)->Option<(Handle,&str,i32)> {
    let h=t.member("button_pointer")?;
    let prop=t.member_value("button_prop")?;
    let path=prop.as_str().or_else(||prop.get("identifier").and_then(Value::as_str))?;
    let index=t.member_value("button_prop_array_index").and_then(Value::as_i64).and_then(|i|i32::try_from(i).ok()).unwrap_or(-1);
    Some((h,path,index))
}
fn custom_path(path:&str)->Option<String> {
    let key=path.strip_prefix('[')?.strip_suffix(']')?;
    serde_json::from_str(key).ok()
}
fn custom(e:&NativeEngine,h:Handle,path:&str)->Option<String> {
    custom_path(path).or_else(||e.idprop_get(h,path).is_ok().then(||path.to_owned()))
}
fn editable(e:&NativeEngine,h:Handle)->bool {
    e.screen_owner(h).ok().and_then(|h|e.value(h).ok()).is_some_and(|v|v.ptr("id.lib")==0)
}
pub(super) fn reset_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    button(t).is_some_and(|(h,p,_)|editable(e,h)&&(e.operator_path_get(h,p).is_ok()||custom(e,h,p).is_some()))
}
pub(super) fn assign_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    button(t).is_some_and(|(h,p,_)|editable(e,h)&&custom(e,h,p).and_then(|key|e.idprop_get(h,&key).ok()).is_some_and(|v|v.is_number()))
}
pub(super) fn region_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {t.region.is_some_and(|h|e.value(h).is_ok())}
pub(super) fn path_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {button(t).is_some_and(|(h,p,_)|e.editor_button_path(h,p).is_ok())}

pub(super) fn assign_default(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((h,p,_))=button(t) else {return Ok(CANCELLED);};
    let Some(key)=custom(e,h,p) else {return Ok(CANCELLED);};
    let value=e.idprop_get(h,&key)?;
    if !value.is_number() {return Ok(CANCELLED);}
    let mut updates=Map::new();
    updates.insert("default".into(),value);
    e.idprop_ui_update(h,&key,&updates)?;
    Ok(FINISHED)
}
pub(super) fn reset(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((h,p,index))=button(t) else {return Ok(CANCELLED);};
    let is_custom=custom(e,h,p);
    let current=if let Some(key)=&is_custom {e.idprop_get(h,key)?}else{e.operator_path_get(h,p)?};
    let default=if let Some(key)=&is_custom {e.idprop_ui_dict(h,key)?.get("default").cloned()}
        else{super::super::super::rna::apidata::button_property_default(e.value(h)?.ty(),p)};
    let Some(default)=default else {return Ok(CANCELLED);};
    let next=if let Value::Array(mut current)=current {
        let index=(!operator_bool(k,"all",true)?&&index>=0).then_some(index as usize);
        let len=current.len();
        let mut apply=|i:usize| {
            if let Some(item)=current.get_mut(i) {
                *item=if let Value::Array(values)=&default {values.get(i).cloned().unwrap_or_else(||item.clone())}else{default.clone()};
            }
        };
        if let Some(i)=index {apply(i);}else{for i in 0..len {apply(i);}}
        Value::Array(current)
    }else{default};
    if let Some(key)=is_custom {e.idprop_set(h,&key,next)?;}else{e.operator_path_set(h,p,next)?;}
    Ok(FINISHED)
}

pub(super) fn unset(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((h,p,_))=button(t) else {return Ok(CANCELLED);};
    let Some(key)=custom(e,h,p).filter(|key|e.idprop_get(h,key).is_ok()) else {return Ok(CANCELLED);};
    e.idprop_remove(h,&key)?;
    Ok(FINISHED)
}
pub(super) fn clear_string(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((h,p,_))=button(t) else {return Ok(CANCELLED);};
    let value=Value::String(String::new());
    if let Some(key)=custom(e,h,p) {
        if !e.idprop_get(h,&key)?.is_string() {return Ok(CANCELLED);}
        e.idprop_set(h,&key,value)?;
    } else {
        if !e.operator_path_get(h,p)?.is_string() {return Ok(CANCELLED);}
        e.operator_path_set(h,p,value)?;
    }
    Ok(FINISHED)
}
fn operator_button(t:&Targets)->Option<(&str,Option<&Map<String,Value>>)> {
    let button=t.member_value("button_operator")?;
    let raw=button.as_str().or_else(||button.get("idname").and_then(Value::as_str))?;
    let (namespace,name)=raw.split_once('.')?;
    let valid=|key:&str|!key.is_empty()&&key.bytes().all(|c|c.is_ascii_alphanumeric()||c==b'_');
    if !valid(namespace)||!valid(name) {return None;}
    Some((raw,button.get("properties").and_then(Value::as_object)))
}
pub(super) fn operator_poll(_:&NativeEngine,t:&Targets,_:&str)->bool {operator_button(t).is_some()}

fn python_value(value:&Value)->String {
    match value {
        Value::Null=>"None".into(),
        Value::Bool(v)=>if *v {"True".into()}else{"False".into()},
        Value::Array(rows)=>format!("[{}]",rows.iter().map(python_value).collect::<Vec<_>>().join(", ")),
        Value::Object(entries)=>format!("{{{}}}",entries.iter().map(|(k,v)|format!("{}: {}",json!(k),python_value(v))).collect::<Vec<_>>().join(", ")),
        _=>value.to_string(),
    }
}
pub(super) fn copy_command(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if run.policy.confined() {return Err(ShimError::read_only("confined programs cannot access the clipboard"));}
    let Some((id,props))=operator_button(t) else {return Ok(CANCELLED);};
    let args=props.into_iter().flatten().map(|(key,value)|format!("{key}={}",python_value(value))).collect::<Vec<_>>();
    let Some(clipboard)=run.commands.clipboard() else {return Ok(CANCELLED);};
    *clipboard=format!("bpy.ops.{id}({})",args.join(", "));
    Ok(FINISHED)
}

pub(super) fn execute_button(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some((id,props))=operator_button(t) else {return Ok("PASS_THROUGH");};
    if operator_bool(k,"skip_depressed",false)?
        && t.member_value("button_operator").and_then(|v|v.get("depressed")).and_then(Value::as_bool)==Some(true)
    {return Ok("PASS_THROUGH");}
    if run.policy.confined() || id=="ui.button_execute" {return Ok(CANCELLED);}
    let empty=Map::new();
    let props=props.unwrap_or(&empty);
    let Some(op)=super::super::extension(id) else {return Ok(CANCELLED);};
    if !(op.poll)(run.engine,t,id) || props.keys().any(|key|!op.keys.contains(&key.as_str())) {return Ok(CANCELLED);}
    if let Some(action)=super::super::run_operator(id) {
        (action.body)(run,props,t,reports)?;
    }else{
        super::super::execute(run.engine,id,Some(op),props,t,reports)?;
    }
    Ok(FINISHED)
}

pub(super) fn name_drop_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    button(t).is_some_and(|(h,p,_)|editable(e,h)&&e.operator_path_get(h,p).is_ok_and(|v|v.is_string()))
}
pub(super) fn name_drop(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some((h,path,_))=button(t) else {return Ok(CANCELLED);};
    e.operator_path_set(h,path,json!(operator_string(k,"string","")?))?;
    Ok(FINISHED)
}

fn color_space(value:&mut [f32;4],source_gamma:bool,target_gamma:bool) {
    if source_gamma==target_gamma {return;}
    for c in &mut value[..3] {
        *c=if source_gamma {
            if *c<=0.04045 {*c/12.92}else{((*c+0.055)/1.055).powf(2.4)}
        }else if *c<=0.0031308 {*c*12.92}else{1.055*c.powf(1./2.4)-0.055};
    }
}

pub(super) fn color_drop(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    use ba_core::dom::media::encode_image_pixels;
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let mut value=[0.,0.,0.,1.];
    if let Some(color)=k.get("color") {
        let rows=color.as_array().filter(|a|a.len()==4).ok_or_else(||ShimError::value("color requires four finite components"))?;
        for (c,n) in value.iter_mut().zip(rows) {
            *c=n.as_f64().map(|v|v as f32).filter(|v|v.is_finite()).ok_or_else(||ShimError::value("color requires four finite components"))?;
        }
    }
    let gamma=operator_bool(k,"gamma",false)?;
    let subtype=t.member_value("button_prop").and_then(|p|p.get("subtype")).and_then(Value::as_str);
    if let Some((h,path,_))=button(t)
        && !matches!(subtype,Some(kind) if !matches!(kind,"COLOR"|"COLOR_GAMMA"))
        && let Ok(current)=run.engine.operator_path_get(h,path)
        && let Some(old)=current.as_array().filter(|a|(3..=4).contains(&a.len()))
    {
        if !operator_bool(k,"has_alpha",false)? {value[3]=1.;}
        color_space(&mut value,gamma,subtype==Some("COLOR_GAMMA"));
        run.engine.operator_path_set(h,path,json!(&value[..old.len()]))?;
        return Ok(FINISHED);
    }
    let Some((6,space))=t.area_space(run.engine) else {return Ok(CANCELLED);};
    let Some(image)=run.engine.ptr(space,"image")? else {return Ok(CANCELLED);};
    let raw=run.engine.value(image)?;
    let tile=if raw.int("source")==6 {
        let uv=if let Some(uv)=super::modal::event(t).and_then(|ev|super::modal::vector::<2>(ev,"image_uv")) {uv}else{
            let Some([x,y])=super::super::uv_image::event_position(t)? else {return Ok(CANCELLED);};
            let (u,v)=super::super::uv_image::axes(run.engine,t)?;
            [u.view(x),v.view(y)]
        };
        let col=uv[0].floor() as i64;
        let row=uv[1].floor() as i64;
        let n=1001_i64.saturating_add(row.saturating_mul(10)).saturating_add(col);
        raw.list("tiles").find(|tile|(0..10).contains(&col)&&row>=0&&tile.int("tile_number")==n)
            .or_else(||raw.follow("tiles.first")).map(|v|v.int("tile_number"))
    }else{None};
    let frame=run.engine.value(space)?.int("iuser.framenr").max(1);
    let colorspace=raw.string("colorspace_settings.name");
    let srgb=!colorspace.starts_with("Linear")&&!matches!(colorspace,"Non-Color"|"Raw");
    let mut original=super::super::super::rna::render::image_editor_pixels(run,space,image,frame,tile)?;
    let float=original.depth>32;
    color_space(&mut value,gamma,!float&&srgb);
    value[3]=1.;
    if original.rgba.as_chunks::<4>().0.iter().all(|p|*p==value) {return Ok(FINISHED);}
    let format=if float {"OPEN_EXR"}else{"PNG"};
    let bytes=if let Some(pixels)=std::sync::Arc::get_mut(&mut original) {
        pixels.rgba.as_chunks_mut::<4>().0.fill(value);
        encode_image_pixels(format,pixels)?
    }else{
        let pixels=ba_core::dom::media::ImagePixels {width:original.width,height:original.height,
            rgba:vec![value;original.rgba.len()/4].into_flattened(),depth:original.depth,scalar:original.scalar,
            resolution:original.resolution};
        encode_image_pixels(format,&pixels)?
    };
    run.engine.image_editor_store_pixels(image,tile,&bytes)?;
    Ok(FINISHED)
}

pub(super) fn material_drop_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.member("material_slot").is_some()&&t.active(e).is_some()
}
pub(super) fn material_drop(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(object)=t.active(e) else {return Ok(CANCELLED);};
    let Some(slot)=t.member("material_slot") else {return Ok(CANCELLED);};
    let Some(material)=super::navigation::id_from_operator(e,k,Kind::Material)? else {return Ok(CANCELLED);};
    let snapshot=e.value(material)?;
    if snapshot.ptr("gp_style")!=0&&e.kind(object)==Ok(Kind::Object)&&e.value(object)?.int("type")!=30 {return Ok(CANCELLED);}
    let index=e.get_json(slot,"slot_index")?.as_u64().ok_or_else(||ShimError::missing("material slot index"))?;
    e.set_material_slot(object,index as usize,Some(material))?;
    Ok(FINISHED)
}

fn jump_target(e:&NativeEngine,t:&Targets)->Rna<Option<(Handle,Option<String>)>> {
    let Some((h,p,_))=button(t) else {return Ok(None);};
    let target=if e.operator_path_is_pointer(h,p) {e.operator_path_pointer(h,p)?}else{
        let (Some(search),Some(collection))=(t.member("button_search_pointer"),
            t.member_value("button_search_prop").and_then(Value::as_str)) else {return Ok(None);};
        let value=e.operator_path_get(h,p)?;
        let Some(name)=value.as_str() else {return Ok(None);};
        if name.is_empty() {return Ok(None);}
        e.collection_items(search,collection)?.into_iter().find(|&item|
            e.value(item).is_ok_and(|v|v.string("name")==name||v.id_name()==name))
    };
    let Some(target)=target else {return Ok(None);};
    let record=e.value(target)?;
    let bone=match record.ty() {
        "Object"=>None,
        "Bone"|"EditBone"|"bPoseChannel"=>Some(record.string("name").to_owned()),
        _=>return Ok(None),
    };
    let layer=super::selection::layer(e,t)?;
    let layer_record=e.value(layer)?;
    let Some(object)=layer_record.list("object_bases").filter_map(|b|b.follow("object")).find(|o|
        o.old()==target.owner()||bone.is_some()&&o.int("type")==25&&o.ptr("data")==target.owner()
    ) else {return Ok(None);};
    Ok(Some((e.find(Kind::Object,object.id_name())?,bone)))
}
pub(super) fn jump_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {jump_target(e,t).is_ok_and(|v|v.is_some())}
pub(super) fn jump(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((object,bone))=jump_target(e,t)? else {return Ok(CANCELLED);};
    let layer=super::selection::layer(e,t)?;
    let visible=super::selection::objects(e,t,None,true)?.contains(&object);
    let mut selected=e.value(layer)?.list("object_bases").filter(|b|b.int("flag")&1!=0)
        .filter_map(|b|b.follow("object")).map(|o|e.find(Kind::Object,o.id_name())).collect::<Rna<Vec<_>>>()?;
    if !selected.contains(&object) {
        let shown=super::selection::objects(e,t,None,false)?;
        selected.retain(|id|!shown.contains(id));
        if visible {selected.push(object);}
    }
    e.transaction(|e| {
        e.select_in_layer(layer,&selected,Some(object))?;
        let Some(name)=bone else {return Ok(FINISHED);};
        let arm=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("armature"))?;
        let Ok(bone)=e.find_bone(arm,&name) else {return Ok(CANCELLED);};
        if !e.bone_visible_in_collections(bone)? {
            if let Some(mut collection)=e.bone_collection_items(bone,"collections")?.into_iter().next() {
                loop {
                    e.set_bool(collection,"is_visible",true)?;
                    let Some(parent)=e.bone_collection_parent(collection)? else {break;};
                    collection=parent;
                }
            }
        }
        let mode=e.value(object)?.int("mode");
        if mode==1 {
            let mut bones=e.bones(arm)?.into_iter().map(|h|e.value(h).map(|v|(h,v.int("flag")&!7))).collect::<Rna<Vec<_>>>()?;
            if let Some((_,flag))=bones.iter_mut().find(|(h,_)|*h==bone) {
                *flag&=!(1<<10);
                if *flag&(1<<21)==0 {*flag|=7;}
            }
            e.set_armature_bone_flags(&bones)?;
        }else{
            if mode!=64 {e.toggle_authored_object_mode(object,64,false)?;}
            let channels=super::super::pose_edit::pose(e,object,arm)?;
            let Some(target)=channels.iter().find(|c|c.bone==bone) else {return Ok(CANCELLED);};
            let draw=e.value(target.channel)?.int("drawflag");
            e.screen_fields(&[(target.channel,&[Field::Int("drawflag",draw&!2)])])?;
            let selectable=e.value(bone)?.int("flag")&(1<<21)==0;
            for channel in channels.iter().filter(|c|c.selected||c.bone==bone) {
                e.set_bool(channel.channel,"select",channel.bone==bone&&selectable)?;
            }
        }
        e.armature_set_active_bone(arm,Some(bone))?;
        Ok(FINISHED)
    })
}

fn driver_input<'a>(e:&NativeEngine,t:&'a Targets)->Rna<Option<(Handle,String,&'a str)>> {
    let Some((h,p,index))=button(t) else {return Ok(None);};
    let value=e.operator_path_get(h,p)?;
    let (owner,mut path)=e.editor_button_path(h,p)?;
    if let Some(values)=value.as_array() {
        let Some(index)=usize::try_from(index).ok().filter(|&index|index<values.len()) else {return Ok(None);};
        if !matches!(values[index],Value::Number(_)|Value::Bool(_)) {return Ok(None);}
        use std::fmt::Write as _;
        let _=write!(path,"[{index}]");
    }else if !matches!(value,Value::Number(_)|Value::Bool(_)) {return Ok(None);}
    let property=p.rsplit('.').next().unwrap_or(p);
    Ok(Some((owner,path,property)))
}
pub(super) fn driver_input_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {driver_input(e,t).is_ok_and(|v|v.is_some())}
pub(super) fn copy_as_driver(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((owner,path,property))=driver_input(e,t)? else {return Ok(CANCELLED);};
    e.editor_copy_driver_reference(owner,path,property)?;
    Ok(FINISHED)
}

fn property_targets(e:&NativeEngine,t:&Targets,h:Handle,p:&str)->Rna<Vec<(Handle,String)>> {
    let ty=e.value(h)?.ty();
    let key=match ty {
        "bPoseChannel"=>Some("selected_pose_bones"),
        "Bone"=>Some("selected_editable_bones"),
        "Strip"=>Some("selected_editable_strips"),
        "FCurve"=>Some("selected_editable_fcurves"),
        "bAction"=>Some("selected_editable_actions"),
        "NlaStrip"=>Some("selected_nla_strips"),
        "MovieTrackingTrack"=>Some("selected_tracks"),
        _=>None,
    };
    if let Some(items)=key.and_then(|key|t.member_list(key)) {
        return Ok(items.iter().filter(|&&id|id!=h&&editable(e,id)&&e.value(id).is_ok_and(|v|v.ty()==ty)
            &&e.operator_path_get(id,p).is_ok()).map(|&id|(id,p.to_owned())).collect());
    }
    if ty=="bPoseChannel" {
        let object=e.find(Kind::Object,e.document().get(h.owner()).ok_or_else(||ShimError::missing("armature object"))?.id_name())?;
        let arm=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("armature"))?;
        return Ok(super::super::pose_edit::pose(e,object,arm)?.into_iter()
            .filter(|bone|bone.selected&&bone.visible&&bone.channel!=h).map(|bone|(bone.channel,p.to_owned())).collect());
    }
    let (owner,path)=e.editor_button_path(h,p)?;
    let owner_kind=e.kind(owner)?;
    let owner_type=e.value(owner)?.int("type");
    let matches_path=|dst|e.operator_path_is_pointer(dst,&path)||e.operator_path_get(dst,&path).is_ok();
    if owner_kind!=Kind::Object {
        if !t.active(e).and_then(|o|e.ptr(o,"data").ok().flatten()).is_some_and(|data|data==owner) {return Ok(Vec::new());}
        let mut seen=std::collections::HashSet::from([owner]);
        return Ok(t.selected(e)?.into_iter().filter_map(|obj|e.ptr(obj,"data").ok().flatten())
            .filter(|&data|e.kind(data)==Ok(owner_kind)&&editable(e,data)&&matches_path(data)&&seen.insert(data))
            .map(|data|(data,path.clone())).collect());
    }
    let mut result=Vec::new();
    for obj in t.selected(e)? {
        if obj==owner||!editable(e,obj) {continue;}
        if h!=owner && e.value(obj)?.int("type")!=owner_type {continue;}
        if matches_path(obj) {result.push((obj,path.clone()));}
    }
    Ok(result)
}

pub(super) fn copy_selected_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    super::super::rig_library::eyedropper::constraint_copy_poll(e,t,mode)
        ||button(t).is_some_and(|(h,p,_)|property_targets(e,t,h,p).is_ok_and(|v|!v.is_empty()))
}
pub(super) fn copy_selected(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    if super::super::rig_library::eyedropper::constraint_copy_poll(e,t,"EXEC_DEFAULT") {
        return super::super::rig_library::eyedropper::constraint_copy(e,k,t,reports);
    }
    let Some((src,path,index))=button(t) else {return Ok(CANCELLED);};
    let all=operator_bool(k,"all",true)?||index<0;
    let targets=property_targets(e,t,src,path)?;
    if targets.is_empty() {return Ok(CANCELLED);}
    let pointer=e.operator_path_is_pointer(src,path);
    let source=if pointer {None}else{Some(e.operator_path_get(src,path)?)};
    let target=if pointer {e.operator_path_pointer(src,path)?}else{None};
    let mut copied=false;
    for (dst,path) in targets {
        if pointer {
            if !e.operator_path_is_pointer(dst,&path) {continue;}
            e.operator_copy_pointer(dst,&path,target)?;
        }else if let Some(value)=&source {
            let Ok(mut current)=e.operator_path_get(dst,&path) else {continue;};
            if let Some(source)=value.as_array() {
                let Some(dest)=current.as_array_mut().filter(|dest|dest.len()==source.len()) else {continue;};
                if all {dest.clone_from(source);}
                else {
                    let Some(input)=source.get(index as usize) else {continue;};
                    dest[index as usize].clone_from(input);
                }
            }else if std::mem::discriminant(value)==std::mem::discriminant(&current) {
                current.clone_from(value);
            }else {continue;}
            e.operator_path_set(dst,&path,current)?;
        }
        copied=true;
    }
    Ok(if copied {FINISHED}else{CANCELLED})
}

fn property_drivers(e:&NativeEngine,owner:Handle,path:&str,index:i32)->Rna<Vec<(i32,Handle)>> {
    let Some(ad)=e.ptr(owner,"animation_data")? else {return Ok(Vec::new());};
    let mut curves=Vec::new();
    for curve in e.collection_items(ad,"drivers")? {
        let i=e.value(curve)?.int("array_index") as i32;
        if (index<0||i==index)&&e.get_json(curve,"data_path")?.as_str()==Some(path) {curves.push((i,curve));}
    }
    Ok(curves)
}
fn property_keyed(e:&NativeEngine,owner:Handle,path:&str,index:i32)->Rna<bool> {
    let Some(ad)=e.ptr(owner,"animation_data")? else {return Ok(false);};
    let Some(action)=e.action_binding_get(ad,false)? else {return Ok(false);};
    for curve in super::super::animation_editor::animdata_fcurves(e,ad,action)? {
        if e.value(curve)?.int("array_index")==i64::from(index)&&e.get_json(curve,"data_path")?.as_str()==Some(path) {return Ok(true);}
    }
    Ok(false)
}
pub(super) fn selected_drivers_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    let Some((h,p,i))=button(t) else {return false;};
    e.editor_button_path(h,p).and_then(|(owner,path)|property_drivers(e,owner,&path,i))
        .is_ok_and(|v|!v.is_empty())&&property_targets(e,t,h,p).is_ok_and(|v|!v.is_empty())
}
pub(super) fn copy_drivers(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((h,p,i))=button(t) else {return Ok(CANCELLED);};
    let requested=if operator_bool(k,"all",true)? {-1}else{i};
    let (owner,path)=e.editor_button_path(h,p)?;
    let source=property_drivers(e,owner,&path,requested)?;
    let targets=property_targets(e,t,h,p)?;
    let mut copied=false;
    for (index,curve) in source {
        let mut plan=Vec::new();
        for (pointer,path) in &targets {
            let Ok((owner,full))=e.editor_button_path(*pointer,path) else {continue;};
            let dst=e.operator_path_get(*pointer,path)?;
            if dst.as_array().is_some_and(|xs|index as usize>=xs.len()) {continue;}
            if property_keyed(e,owner,&full,index)? {continue;}
            let existing=property_drivers(e,owner,&full,index)?.into_iter().next().map(|(_,c)|c);
            plan.push((*pointer,path.as_str(),index,existing));
        }
        copied|=e.editor_copy_driver_targets(curve,&plan)?;
    }
    Ok(if copied {FINISHED}else{CANCELLED})
}

pub(super) fn copy_data_path(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if run.policy.confined() {return Err(ShimError::unsupported("A program the .blend carries may not access the session clipboard"));}
    let Some((h,p,index))=button(t) else {return Ok(CANCELLED);};
    let (owner,path)=run.engine.editor_button_path(h,p)?;
    let full=operator_bool(k,"full_path",false)?;
    let path=if full {
        let record=run.engine.value(owner)?;
        let Some(collection)=super::super::super::rna::plural(run.engine.kind(owner)?) else {return Ok(CANCELLED);};
        format!("bpy.data.{collection}[{}]{}{}",json!(record.id_name()),if path.starts_with('['){""}else{"."},path)
    }else{path};
    let path=if index>=0 {format!("{path}[{index}]")}else{path};
    let Some(clipboard)=run.commands.clipboard() else {return Ok(CANCELLED);};
    *clipboard=path;
    Ok(FINISHED)
}
