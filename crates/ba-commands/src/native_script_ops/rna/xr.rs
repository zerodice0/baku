use super::{Host, HostValue, Rna, ShimError, number, step, text, to_json};
use ba_core::dom::{RnaRef, RnaValue, screen_fields::ScreenField};
use ba_core::dom::xr::{self, Reply, Request, maps::{Kind, Value as Property}};
use glam::{Quat, Vec3};
use serde_json::{Value, json};

fn field(value: &Property) -> Value {
    match value { Property::Text(v) => json!(v), Property::Int(v) => json!(v), Property::Float(v) => json!(v),
        Property::Bool(v) => json!(v), Property::Vec2(v) => json!(v), Property::Vec3(v) => json!(v), Property::Vec4(v) => json!(v) }
}

fn setting(engine: &mut ba_core::dom::NativeEngine, owner: ba_core::dom::Handle, key: &str, value: Option<Value>) -> Rna<HostValue> {
    let path = format!("xr_session_settings.{key}");
    let reference = RnaRef::Record(owner);
    if let Some(value) = value {
        reference.set(engine, &path, RnaValue::Value(value))?;
        Ok(HostValue::Null)
    } else {
        let RnaValue::Value(value) = reference.get(engine, &path)? else {
            return Err(ShimError::value("Expected an XR setting value"));
        };
        Ok(HostValue::from_json(&value))
    }
}

fn property(value: Value) -> Rna<Property> {
    let invalid = || ShimError::value("Invalid XR action property value");
    Ok(match value {
        Value::String(v) => Property::Text(v),
        Value::Bool(v) => Property::Bool(v),
        Value::Number(v) if v.is_i64() || v.is_u64() => Property::Int(v.as_f64().unwrap_or_default() as i32),
        Value::Number(v) => Property::Float(v.as_f64().unwrap_or_default() as f32),
        Value::Array(v) => {
            let n = |i: usize| v[i].as_f64().map(|n| n as f32).ok_or_else(invalid);
            match v.len() {
                2 => Property::Vec2([n(0)?, n(1)?]),
                3 => Property::Vec3([n(0)?, n(1)?, n(2)?]),
                4 => Property::Vec4([n(0)?, n(1)?, n(2)?, n(3)?]),
                _ => return Err(invalid()),
            }
        }
        _ => return Err(invalid()),
    })
}

pub(super) fn call(args: Vec<HostValue>) -> Host {
    let method = args.first().and_then(HostValue::as_str).unwrap_or_default();
    if method == "supported" { return Ok(HostValue::Bool(xr::SUPPORTED)); }
    step("bpy.types.XrSessionState", |run| {
        let engine = &mut *run.engine;
        let arg = |i| text(&args, i);
        let id = |i| number(&args, i).map(|n| n as u32);
        let float = |i| number(&args, i).map(|n| n as f32);
        let value = |i| args.get(i).ok_or_else(|| ShimError::value("Missing XR argument")).and_then(to_json);
        let reply = |r| match r { Reply::Bool(b) => json!(b), Reply::State(state) => json!(state) };
        let pose = |i: usize, aim: bool| -> Rna<xr::Pose> {
            let state = engine.xr_sample();
            let index = id(i)? as usize;
            Ok((if aim { state.aim } else { state.grip }).get(index).copied().flatten().unwrap_or_default())
        };
        let result = match method {
            "mirror_get" | "mirror_set" => {
                let handle = run.refs.record(number(&args,1)?)?;
                let record = engine.value(handle)?;
                if record.ty() != "View3D" { return Err(ShimError::value("XR mirror requires a 3D View")); }
                let flags = record.int("flag");
                if method == "mirror_get" { json!(flags & 16 != 0) }
                else {
                    let flag = value(2)?.as_bool().ok_or_else(|| ShimError::value("Expected XR mirror boolean"))?;
                    engine.screen_fields(&[(handle,&[ScreenField::Int("flag",(flags & !16) | if flag {16} else {0})])])?;
                    run.touched = true;
                    run.wrote = true;
                    Value::Null
                }
            }
            "settings_get" | "settings_set" => {
                let handle=run.refs.record(number(&args,1)?)?;
                let key=arg(2)?;
                if key=="show_passthrough" { engine.xr_reconcile_passthrough()?; }
                let record=engine.value(handle)?;
                let settings=record.field("xr.session_settings").ok_or_else(||ShimError::value("Expected a window manager"))?;
                let write=method=="settings_set";
                if let Some(key)=key.strip_prefix("shading.") {
                    let shading=settings.field("shading").ok_or_else(||ShimError::missing("XrSessionSettings.shading"))?;
                    let path=format!("xr.session_settings.shading.{key}");
                    let items: &[(i64,&str)]=match key {
                        "type"=>&[(2,"WIREFRAME"),(3,"SOLID"),(4,"MATERIAL"),(6,"RENDERED")],
                        "light"=>&[(0,"FLAT"),(1,"STUDIO"),(2,"MATCAP")],
                        "color_type"=>&[(0,"MATERIAL"),(1,"RANDOM"),(2,"SINGLE"),(3,"TEXTURE"),(4,"OBJECT"),(5,"VERTEX")],
                        "background_type"=>&[(0,"THEME"),(1,"WORLD"),(2,"VIEWPORT")],
                        _=>&[],
                    };
                    if !items.is_empty() {
                        if !write {
                            let stored=shading.int(key);
                            return Ok(HostValue::from(items.iter().find(|(index,_)|*index==stored)
                                .map_or(items[0].1,|(_, name)|*name)));
                        }
                        let name=arg(3)?;
                        let index=items.iter().find_map(|&(index,item)|(item==name).then_some(index))
                            .ok_or_else(||ShimError::value(format!("Invalid XR shading {key}: {name}")))?;
                        engine.screen_fields(&[(handle,&[ScreenField::Int(&path,index)])])?;
                    } else if let Some(flag)=match key {
                        "use_scene_lights"=>Some(1<<3), "use_scene_world"=>Some(1<<7),
                        "use_scene_lights_render"=>Some(1<<12), "use_scene_world_render"=>Some(1<<13),
                        _=>None,
                    } {
                        let flags=shading.int("flag");
                        if !write { return Ok(HostValue::Bool(flags & flag != 0)); }
                        let set=value(3)?.as_bool().ok_or_else(||ShimError::value("Expected XR shading boolean"))?;
                        engine.screen_fields(&[(handle,&[ScreenField::Int("xr.session_settings.shading.flag",
                            (flags & !flag) | if set { flag } else { 0 })])])?;
                    } else if matches!(key,"background_color"|"single_color"|"object_outline_color") {
                        if !write {return Ok(HostValue::array(shading.floats::<3>(key).map(|n|HostValue::Number(f64::from(n)))));}
                        let color: [f32;3]=serde_json::from_value(value(3)?).map_err(|_|ShimError::value("Expected XR shading color"))?;
                        engine.screen_fields(&[(handle,&[ScreenField::Floats(&path,&color)])])?;
                    } else if key == "studio_light" {
                        let (field, fallback) = match (shading.int("type"), shading.int("light")) {
                            (2 | 3, 2) => ("matcap", "basic_1.exr"),
                            (2 | 3, _) => ("studio_light", "Default"),
                            _ => ("lookdev_light", "forest.exr"),
                        };
                        if !write {
                            let name = shading.string(field);
                            return Ok(HostValue::from(if name.is_empty() { fallback } else { name }));
                        }
                        let path = format!("xr.session_settings.shading.{field}");
                        engine.screen_fields(&[(handle,&[ScreenField::String(&path,&arg(3)?)])])?;
                    } else {
                        let result = setting(engine, handle, &format!("shading.{key}"), if write { Some(value(3)?) } else { None })?;
                        if !write { return Ok(result); }
                    }
                    engine.xr_refresh_settings();
                    run.touched=true;
                    run.wrote=true;
                    return Ok(HostValue::Null);
                }
                let bits=match key.as_str() {
                    "use_positional_tracking"=>Some(("flag","xr.session_settings.flag",1)),
                    "use_absolute_tracking"=>Some(("flag","xr.session_settings.flag",2)),
                    "show_annotation"=>Some(("draw_flags","xr.session_settings.draw_flags",1)),
                    "show_floor"=>Some(("draw_flags","xr.session_settings.draw_flags",4)),
                    "show_selection"=>Some(("draw_flags","xr.session_settings.draw_flags",8)),
                    "show_controllers"=>Some(("draw_flags","xr.session_settings.draw_flags",16)),
                    "show_custom_overlays"=>Some(("draw_flags","xr.session_settings.draw_flags",32)),
                    "show_object_extras"=>Some(("draw_flags","xr.session_settings.draw_flags",64)),
                    "show_passthrough"=>Some(("draw_flags","xr.session_settings.draw_flags",128)),
                    _=>None,
                };
                if let Some((raw,path,bit))=bits {
                    let flags=settings.int(raw);
                    if !write { return Ok(HostValue::Bool(flags & bit != 0)); }
                    let set = value(3)?.as_bool().ok_or_else(|| ShimError::value("Expected XR boolean setting"))?;
                    engine.screen_fields(&[(handle,&[ScreenField::Int(path,(flags & !bit) | if set {bit} else {0})])])?;
                } else {
                    let path=format!("xr.session_settings.{key}");
                    let choices: &[&str]=match key.as_str() {
                        "base_pose_type"=>&["SCENE_CAMERA","OBJECT","CUSTOM"],
                        "controller_draw_style"=>&["DARK","LIGHT","DARK_RAY","LIGHT_RAY"],
                        _=>&[],
                    };
                    if !choices.is_empty() {
                        if !write { return Ok(HostValue::from(*choices.get(settings.int(&key) as usize).unwrap_or(&choices[0]))); }
                        let item=arg(3)?;
                        let index=choices.iter().position(|&x|x==item).ok_or_else(|| ShimError::value(format!("Invalid XR {key}: {item}")))?;
                        engine.screen_fields(&[(handle,&[ScreenField::Int(&path,index as i64)])])?;
                    } else {
                        match key.as_str() {
                            "base_pose_object" => {
                                if !write {
                                    let id=engine.ptr(handle,&path)?.map(|p|run.refs.intern(RnaRef::Record(p)));
                                    return Ok(id.map_or(HostValue::Null, HostValue::Number));
                                }
                                let object=match args.get(3) {
                                    Some(HostValue::Null)|None=>None,
                                    Some(HostValue::Object(_))=>Some(run.refs.record(value(3)?.get("__r").and_then(Value::as_f64)
                                        .ok_or_else(|| ShimError::value("Expected an object reference"))?)?),
                                    _=>Some(run.refs.record(number(&args,3)?)?),
                                };
                                engine.screen_fields(&[(handle,&[ScreenField::Ptr(&path,object)])])?;
                            }
                            "base_pose_location" => {
                                if !write {return Ok(HostValue::array(settings.floats::<3>(&key).map(|n|HostValue::Number(f64::from(n)))));}
                                let v: [f32;3]=serde_json::from_value(value(3)?).map_err(|_|ShimError::value("Expected XR base location vector"))?;
                                engine.screen_fields(&[(handle,&[ScreenField::Floats(&path,&v)])])?;
                            }
                            "object_type_exclude_viewport" | "object_type_exclude_select" => {
                                if !write {return Ok(HostValue::Number(settings.int(&key) as f64));}
                                engine.screen_fields(&[(handle,&[ScreenField::Int(&path,number(&args,3)? as i64)])])?;
                            }
                            "base_scale" | "base_pose_angle" | "clip_start" | "clip_end" | "fly_speed" | "view_scale" => {
                                if !write {return Ok(HostValue::Number(f64::from(settings.float(&key))));}
                                let n=float(3)?;
                                engine.screen_fields(&[(handle,&[ScreenField::Float(&path,if key=="base_pose_angle" {n} else {n.max(1e-6)})])])?;
                            }
                            _ => {
                                let result = setting(engine, handle, &key, if write { Some(value(3)?) } else { None })?;
                                if !write { return Ok(result); }
                            }
                        }
                    }
                }
                engine.xr_refresh_settings();
                run.touched=true;
                run.wrote=true;
                Value::Null
            }
            "is_running" => return Ok(HostValue::Bool(engine.xr_is_running())),
            "begin" => {
                if run.policy.confined() { return Err(ShimError::unsupported("Embedded scripts may not start an XR session")); }
                engine.xr_refresh_settings();
                reply(engine.xr_request(Request::Begin))
            }
            "refresh" => { engine.xr_refresh_settings(); Value::Null }
            "reset_to_base_pose" => { engine.xr_reset_to_base(); Value::Null }
            "controller_grip_location_get" => json!(pose(1, false)?.position.to_array()),
            "controller_grip_rotation_get" => json!(pose(1, false)?.rotation_wxyz()),
            "controller_aim_location_get" => json!(pose(1, true)?.position.to_array()),
            "controller_aim_rotation_get" => json!(pose(1, true)?.rotation_wxyz()),
            "active_action_set_set" => reply(engine.xr_request(Request::ActiveSet(arg(1)?))),
            "controller_pose_actions_set" => reply(engine.xr_request(Request::ControllerPoses(arg(1)?, arg(2)?, arg(3)?))),
            "action_state_get" => {
                if !engine.xr_is_running() { json!([0., 0.]) }
                else { reply(engine.xr_request(Request::ActionState(arg(1)?, arg(2)?, arg(3)?))) }
            }
            "haptic_action_apply" | "haptic_action_stop" => {
                let feedback = if method == "haptic_action_apply" { Some([float(4)?.max(0.), float(5)?.max(0.), float(6)?.clamp(0., 1.)]) } else { None };
                if run.policy.confined() { return Err(ShimError::unsupported("Embedded scripts may not control XR haptics")); }
                let result = engine.xr_request(Request::Haptic(arg(1)?, arg(2)?, arg(3)?, feedback));
                if feedback.is_some() { reply(result) } else { Value::Null }
            }
            "action_set_create" | "action_create" | "action_binding_create" => {
                let Some(map) = engine.xr_actionmaps() else { return Ok(HostValue::Bool(false)); };
                let Some(set) = map.record(id(1)?).filter(|r| r.kind == Kind::Map).map(|r| r.name.clone()) else { return Ok(HostValue::Bool(false)); };
                let request = match method {
                    "action_set_create" => Request::ActionSet(set),
                    "action_create" => {
                        let Some(action) = map.action(id(2)?) else { return Ok(HostValue::Bool(false)); };
                        Request::Action(set, action)
                    }
                    _ => {
                        let Some(name) = map.record(id(2)?).filter(|r| r.kind == Kind::Item).map(|r| r.name.clone()) else { return Ok(HostValue::Bool(false)); };
                        let Some(binding) = map.binding(id(3)?) else { return Ok(HostValue::Bool(false)); };
                        Request::Binding(set, name, binding)
                    }
                };
                reply(engine.xr_request(request))
            }
            "state" | "state_set" => {
                let key = arg(1)?;
                let state = engine.xr_sample();
                if method == "state_set" {
                    match key.as_str() {
                        "navigation_location" | "navigation_rotation" => {
                            let v = value(2)?;
                            let n = |i| v.get(i).and_then(Value::as_f64).map(|x| x as f32)
                                .ok_or_else(|| ShimError::value("Invalid XR navigation vector"));
                            if key == "navigation_location" {
                                engine.xr_set_navigation(Some(Vec3::new(n(0_usize)?, n(1)?, n(2)?)), None, None);
                            } else { engine.xr_set_navigation(None, Some(Quat::from_xyzw(n(1)?, n(2)?, n(3)?, n(0)?)), None); }
                        }
                        "navigation_scale" => engine.xr_set_navigation(None, None, Some(float(2)?)),
                        "active_actionmap" | "selected_actionmap" => if let Some(map) = engine.xr_actionmaps() {
                            let index = number(&args, 2)? as i32;
                            if key == "active_actionmap" { map.active = index; } else { map.selected = index; }
                        },
                        _ => return Err(ShimError::value(format!("XR session property {key:?} is read only"))),
                    }
                    Value::Null
                } else {
                    match key.as_str() {
                        "viewer_pose_location" => json!(state.viewer.position.to_array()),
                        "viewer_pose_rotation" => json!(state.viewer.rotation_wxyz()),
                        "navigation_location" => json!(state.navigation.position.to_array()),
                        "navigation_rotation" => json!(state.navigation.rotation_wxyz()),
                        "navigation_scale" => json!(state.navigation_scale),
                        "viewer_scale" => json!(state.viewer_scale),
                        "active_actionmap" => json!(engine.xr_actionmaps().map_or(-1, |map| map.active)),
                        "selected_actionmap" => json!(engine.xr_actionmaps().map_or(-1, |map| map.selected)),
                        _ => return Err(ShimError::value(format!("Unknown XR session property {key:?}"))),
                    }
                }
            }
            "frame_stats" => {
                let state = engine.xr_sample();
                json!({"frames": state.frames, "eyes": state.eyes, "eye_pair_ms": state.eye_pair_ms})
            }
            "map_list" | "map_find" | "map_new" | "map_copy" | "map_remove" | "map_get" | "map_set" |
            "map_operator_get" | "map_operator_set" | "map_operator_keys" => {
                let Some(map) = engine.xr_actionmaps() else { return Ok(HostValue::Null); };
                if method == "map_get" {
                    if let Some(record) = map.record(id(1)?) {
                        let mut data: serde_json::Map<_, _> = record.fields().map(|(k, v)| (k.to_string(), field(v))).collect();
                        data.insert("type_name".into(), json!(record.kind.name()));
                        if record.kind == Kind::Item { data.insert("op_name".into(), json!(record.op_name())); }
                        data.insert(if matches!(record.kind, Kind::UserPath | Kind::ComponentPath) { "path" } else { "name" }.into(), json!(record.name));
                        Value::Object(data)
                    } else { Value::Null }
                } else if method == "map_operator_get" {
                    let key = arg(2)?;
                    map.record(id(1)?).and_then(|record| record.operator_field(&key)).map_or(Value::Null, field)
                } else if method == "map_operator_keys" {
                    map.record(id(1)?).map_or(Value::Null, |record| json!(record.operator_properties().map(|(k,_)|k).collect::<Vec<_>>()))
                } else if method == "map_operator_set" {
                    if !map.operator_set(id(1)?, arg(2)?, property(value(3)?)?) {
                        return Err(ShimError::value("XR action has no operator properties"));
                    }
                    Value::Null
                } else if method == "map_set" {
                    let record = id(1)?;
                    let key = arg(2)?;
                    let mut value = property(value(3)?)?;
                    if let Property::Int(n) = value && matches!(key.as_str(), "threshold" | "haptic_duration" | "haptic_frequency" | "haptic_amplitude") { value = Property::Float(n as f32); }
                    if !map.set(record, &key, value) { return Err(ShimError::value(format!("Cannot set XR action property {key:?}"))); }
                    Value::Null
                } else {
                    let parent = id(1)?;
                    let kind = Kind::from_collection(&arg(2)?).ok_or_else(|| ShimError::value("Unknown XR action collection"))?;
                    match method {
                        "map_list" => json!(map.list(parent, kind).map(|(id, _)| id).collect::<Vec<_>>()),
                        "map_find" => json!(map.find(parent, kind, &arg(3)?)),
                        "map_new" => json!(map.new_record(parent, kind, &arg(3)?, args.get(4).is_some_and(|a| matches!(a, HostValue::Bool(true))))),
                        "map_copy" => json!(map.duplicate(parent, kind, id(3)?)),
                        _ => {
                            if !map.remove(parent, kind, id(3)?) { return Err(ShimError::value("XR action record is not in this collection")); }
                            Value::Null
                        }
                    }
                }
            }
            _ => return Err(ShimError::value(format!("Unknown XR method {method:?}"))),
        };
        Ok(HostValue::from_json(&result))
    })
}
