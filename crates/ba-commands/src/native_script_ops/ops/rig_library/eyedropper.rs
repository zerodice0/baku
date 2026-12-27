use super::*;
use super::super::data_blocks::operator_bool;

fn button<'a>(targets: &'a Targets, pointer: &str, property: &str, index: &str) -> Option<(Handle, &'a str, i32)> {
    let h = targets.member(pointer)?;
    let p = targets.member_value(property)?;
    let p = p.as_str().or_else(|| p.get("identifier").and_then(Value::as_str))?;
    let i = targets.member_value(index).and_then(Value::as_i64)
        .and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
    Some((h, p, i))
}

fn active_button(t: &Targets) -> Option<(Handle, &str, i32)> {
    button(t, "button_pointer", "button_prop", "button_prop_array_index")
}

pub(in crate::native_script_ops::ops) fn apply_bone(
    e: &mut NativeEngine, destination: Handle, property: &str, search: Handle,
    target_type: Option<&str>, sample: Handle, reports: &mut Vec<String>,
) -> Rna<&'static str> {
    let search_value = e.value(search)?;
    let (object, armature) = match search_value.ty() {
        "bArmature" => (None, search),
        "Object" if search_value.int("type") == 25 => {
            let Some(armature) = e.ptr(search, "data")? else { return Ok("CANCELLED"); };
            (Some(search), armature)
        }
        _ => return Ok("CANCELLED"),
    };
    let raw = e.value(sample)?;
    let name = raw.string("name").to_owned();
    let belongs = match raw.ty() {
        "Bone" | "EditBone" => sample.owner() == armature.old(),
        "bPoseChannel" => match object {
            Some(object) => sample.owner() == object.old(),
            None => e.document().get(sample.owner()).is_some_and(|ob| ob.ptr("data") == armature.old()),
        },
        _ => false,
    };
    if !belongs {
        reports.push("The sampled bone belongs to a different armature".into());
        return Ok("CANCELLED");
    }
    if e.get_json(destination, property).is_ok_and(|v| v.is_string()) {
        e.set_str(destination, property, &name)?;
    } else {
        let picked = if target_type == Some("Bone") && raw.ty() == "bPoseChannel" {
            e.bones(armature)?.into_iter().find(|&b|e.value(b).is_ok_and(|v|v.string("name")==name))
        } else { Some(sample) };
        let Some(picked)=picked else{return Ok("CANCELLED");};
        e.set_ptr(destination, property, Some(picked))?;
    }
    Ok("FINISHED")
}

pub(in crate::native_script_ops::ops) fn apply_driver(
    e: &mut NativeEngine, destination: Handle, property: &str, dst_component: i32,
    mapping: &str, sampled: Option<(Handle, &str, i32)>,
) -> Rna<&'static str> {
    if !matches!(mapping,"SINGLE_MANY"|"DIRECT"|"MATCH"|"NONE_ALL"|"NONE_SINGLE") {
        return Err(ShimError::value("invalid driver mapping type"));
    }
    let (owner, path) = e.editor_button_path(destination, property)?;
    let value = e.get_json(destination, property)?;
    if !numeric(&value) { return Ok("CANCELLED"); }
    let channels = value.as_array().map_or(1, Vec::len);
    let active_component = (dst_component.max(0) as usize).min(channels.saturating_sub(1));
    let existing = e.ptr(owner, "animation_data")?.map(|adt| e.collection_items(adt, "drivers"))
        .transpose()?.unwrap_or_default();
    let mut occupied = vec![false; channels];
    for curve in existing {
        if e.get_json(curve, "data_path")?.as_str() != Some(&path) {continue;}
        if let Some(present) = occupied.get_mut(e.value(curve)?.int("array_index") as usize) { *present = true; }
    }
    if occupied.get(active_component) == Some(&true) { return Ok("CANCELLED"); }
    let without_target = matches!(mapping, "NONE_ALL" | "NONE_SINGLE");
    let source = if without_target { None } else {
        let Some((source, source_prop, component)) = sampled else { return Ok("CANCELLED"); };
        let value = e.get_json(source, source_prop)?;
        if !numeric(&value) { return Ok("CANCELLED"); }
        let (source_owner, source_path) = e.editor_button_path(source, source_prop)?;
        let len = value.as_array().map_or(1, Vec::len);
        let index = (component.max(0) as usize).min(len.saturating_sub(1));
        Some((source, source_prop, source_owner, source_path, len, index, value.is_array()))
    };
    let range = match mapping {
        "DIRECT" | "NONE_SINGLE" => active_component..active_component+1,
        "MATCH" => 0..channels.min(source.as_ref().map_or(0, |source| source.4)),
        _ => 0..channels,
    };
    let mut changed = false;
    for i in range.filter(|&i|!occupied[i]) {
        let mut expression = "var";
        for curve in e.driver_add(destination, property, i as i32)? {
            e.driver_set_type_name(curve, "SCRIPTED")?;
            let variable = e.driver_variable_add(curve, "var")?;
            if let Some((source, source_prop, source_owner, source_path, _, index, array)) = &source {
                let src = if mapping == "MATCH" {i} else {*index};
                let sampled = e.value(*source)?;
                if matches!(sampled.ty(), "Object" | "bPoseChannel") && source != &destination
                    && let Some(channel) = transform_channel(source_prop, src)
                {
                    let bone = (sampled.ty() == "bPoseChannel").then(|| sampled.string("name").to_owned());
                    e.driver_set_variable_type_name(variable, "TRANSFORMS")?;
                    e.driver_set_target_id(variable, 0, Some(*source_owner))?;
                    if let Some(bone) = bone { e.driver_set_target_bone(variable, 0, &bone)?; }
                    e.driver_set_target_transform_type(variable, 0, channel)?;
                } else if *array {
                    e.driver_set_target(variable, 0, Some(*source_owner), &format!("{source_path}[{src}]"))?;
                } else {
                    e.driver_set_target(variable, 0, Some(*source_owner), source_path)?;
                }
                expression = match (property == "rotation_euler", *source_prop == "rotation_euler") {
                    (true,false) => "radians(var)", (false,true) => "degrees(var)", _ => "var",
                };
            }
            e.driver_store_expression(curve, expression)?;
            e.fcurve_editor_insert(curve, 0., 0., 0)?;
            e.fcurve_editor_insert(curve, 1., 1., 0)?;
            e.editor_animation_set_bits(curve, "flag", 3, true)?;
            e.set_json(curve, "extrapolation", Value::String("LINEAR".into()))?;
            changed = true;
        }
    }
    Ok(if changed {"FINISHED"} else {"CANCELLED"})
}

fn numeric(value: &Value) -> bool {
    value.is_number() || value.is_boolean() || value.as_array().is_some_and(|v|
        !v.is_empty() && v.iter().all(|v|v.is_number()||v.is_boolean()))
}

fn transform_channel(property: &str, component: usize) -> Option<&'static str> {
    let channels = match property {
        "location" => ["LOC_X", "LOC_Y", "LOC_Z"],
        "scale" => ["SCALE_X", "SCALE_Y", "SCALE_Z"],
        p if p.starts_with("rotation_") => ["ROT_X", "ROT_Y", "ROT_Z"],
        _ => return None,
    };
    Some(channels[if component > 2 {0} else {component}])
}

fn constraint_destinations(e:&NativeEngine,t:&Targets,source:Handle)->Rna<Vec<Handle>>{
    let raw=e.value(source)?;
    let name=raw.string("name");
    let kind=raw.int("type");
    let Some(active)=t.active(e) else{return Ok(Vec::new());};
    let mut owners=Vec::new();
    let objects=super::super::object_edit::editable_selection(e,t)?;
    let bone_constraint=e.pose_bones(active).ok().is_some_and(|bones|bones.into_iter()
        .any(|b|e.constraints(b).is_ok_and(|items|items.contains(&source))));
    if bone_constraint {
        if let Some(explicit)=t.member_list("selected_pose_bones") {
            owners.extend_from_slice(explicit);
        } else {
            for object in std::iter::once(active).chain(objects.into_iter().filter(|&ob|ob!=active)) {
                let v=e.value(object)?;
                if v.int("mode")&64==0{continue;}
                if let Some(arm)=e.ptr(object,"data")? {
                    owners.extend(super::super::pose_edit::pose(e,object,arm)?.into_iter()
                        .filter(|b|b.selected&&b.visible).map(|b|b.channel));
                }
            }
        }
    } else {
        owners=objects;
    }
    let mut matches=Vec::new();
    for owner in owners {
        for candidate in e.constraints(owner)? {
            if candidate!=source && e.value(candidate).is_ok_and(|v|v.int("type")==kind&&v.string("name")==name){
                matches.push(candidate);
                break;
            }
        }
    }
    Ok(matches)
}

pub(in crate::native_script_ops::ops) fn constraint_copy_poll(e:&NativeEngine,t:&Targets,_:&str)->bool{
    active_button(t).is_some_and(|(h,p,_)|e.value(h).is_ok_and(|v|v.ty()=="bConstraint")
        && (e.get_json(h,p).is_ok()||e.ptr(h,p).is_ok())
        && constraint_destinations(e,t,h).is_ok_and(|targets|!targets.is_empty()))
}

pub(in crate::native_script_ops::ops) fn constraint_copy(e:&mut NativeEngine,args:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some((source,property,index))=active_button(t) else{return Ok("CANCELLED");};
    let copy_all=operator_bool(args,"all",true)?;
    let targets=constraint_destinations(e,t,source)?;
    if targets.is_empty(){return Ok("CANCELLED");}
    if let Ok(pointer)=e.ptr(source,property){
        for target in targets {e.set_ptr(target,property,pointer)?;}
    }else{
        let value=e.get_json(source,property)?;
        if !copy_all && index>=0 && let Some(src)=value.as_array().and_then(|v|v.get(index as usize)) {
            for target in targets {
                let mut dest=e.get_json(target,property)?;
                let slot=dest.as_array_mut().and_then(|v|v.get_mut(index as usize))
                    .ok_or_else(||ShimError::range("constraint property component"))?;
                slot.clone_from(src);
                e.set_json(target,property,dest)?;
            }
        }else{
            for target in targets {e.set_json(target,property,value.clone())?;}
        }
    }
    Ok("FINISHED")
}
