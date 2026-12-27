use super::*;
use ba_blend::preferences::UserPreferences;
use ba_protocol::ui::{Node, Value as Packed};
use std::{collections::BTreeMap, sync::LazyLock};

type Enums = BTreeMap<String,BTreeMap<i64,String>>;
type Presets = BTreeMap<String,Vec<Value>>;
static DEFAULTS: LazyLock<(Enums,Presets)> = LazyLock::new(|| {
    serde_json::from_str(include_str!("keyconfig_defaults.json")).expect("Blender keymap reference data")
});
const DEFAULT_NAME: &str = "Blender";
const LEGACY_NAME: &str = "Blender_27x";
const INDUSTRY_NAME: &str = "Industry_Compatible";
static KEYMAP_DATA: LazyLock<Node> = LazyLock::new(|| {
    use std::io::Read;
    let input=&include_bytes!("keyconfig_variants.bin.gz")[..];
    let mut bytes=Vec::new();
    flate2::read::GzDecoder::new(input).read_to_end(&mut bytes).expect("compressed Blender keymaps");
    ba_protocol::ui::decode(&bytes).expect("Blender keymap tables")
});

fn schema(name: &str) -> Option<&'static Packed> {
    KEYMAP_DATA.get(match name { DEFAULT_NAME=>"schema", LEGACY_NAME=>"legacy_schema", _=>return None })
}

pub(in crate::native_script_ops) fn preference_metadata(name: &str) -> Value {
    schema(name).map_or(Value::Null,Packed::to_json)
}

fn preference_id(user: &UserPreferences, name: &str) -> Option<u64> {
    user.list(user.root(),"user_keyconfig_prefs").find(|&row|user.text(row,"idname")==Some(name))
}

fn preference_group(user: &UserPreferences, name: &str) -> Option<u64> {
    let addr=user.int(preference_id(user,name)?,"prop")? as u64;
    (addr!=0).then_some(addr)
}

fn preference_value(user: &UserPreferences, name: &str, key: &str, meta: &Packed) -> Packed {
    let default=meta.get("default").expect("Blender key configuration default");
    let value=preference_group(user,name)
        .and_then(|group|user.list(group,"data.group").find(|&p|user.text(p,"name")==Some(key)))
        .and_then(|p|user.int(p,"data.val"));
    match value {
        Some(value) if default.as_bool().is_some()=>Packed::Bool(value!=0),
        Some(value)=>meta.get("items").into_iter().flat_map(Packed::list)
            .find(|item|item.list()[3].as_i64()==Some(value)).map_or(default,|item|&item.list()[0]).clone(),
        None=>default.clone(),
    }
}

pub(in crate::native_script_ops) fn preference(engine: &NativeEngine, name: &str, key: &str, set: Option<Value>) -> Rna<Value> {
    let meta=schema(name).and_then(|schema|schema.get(key))
        .ok_or_else(||ShimError::value(format!("Unknown {name} key configuration preference {key}")))?;
    let current=engine.with_user_preferences(|u|Ok(preference_value(u,name,key,meta).to_json()))?;
    let Some(value)=set.filter(|value|*value!=current) else{return Ok(current);};
    let stored=if meta.get("default").and_then(Packed::as_bool).is_some() {
        value.as_bool().map(Value::Bool)
    }else{
        meta.get("items").into_iter().flat_map(Packed::list)
            .find(|item|item.list()[0].as_str()==value.as_str())
            .and_then(|item|item.list()[3].as_i64()).map(Value::from)
    }.ok_or_else(||ShimError::value(format!("Invalid value for {key}")))?;
    let code=stored.as_i64().or_else(||stored.as_bool().map(i64::from)).expect("keymap preference value");
    engine.edit_user_preferences(|u| {
        let group=if let Some(group)=preference_group(u,name){group}else{
            let pref=if let Some(pref)=preference_id(u,name){pref}else{
                let pref=u.add("wmKeyConfigPref")?;
                u.set_text(pref,"idname",name)?;
                u.push(u.root(),"user_keyconfig_prefs",pref)?;
                pref
            };
            let prop=stored_property(u,"", &json!([]))?;
            u.set_int(pref,"prop",prop as i64)?;
            prop
        };
        let found=u.list(group,"data.group").find(|&row|u.text(row,"name")==Some(key));
        if let Some(row)=found {u.set_int(row,"data.val",code)?;}
        else {
            let row=stored_property(u,key,&stored)?;
            u.push(group,"data.group",row)?;
            let len=u.int(group,"len").unwrap_or(0);
            u.set_int(group,"len",len+1)?;
        }
        Ok(())
    })?;
    Ok(value)
}

fn emulate_mouse(user: &UserPreferences) -> bool {
    const USER_TWOBUTTONMOUSE:i64=1<<12;
    user.int(user.root(),"flag").unwrap_or(0)&USER_TWOBUTTONMOUSE!=0
}

fn packed_tables() -> (&'static [Node],&'static [Node]) {
    let routes=KEYMAP_DATA.get("routes").and_then(Packed::as_i64).expect("keymap table count") as usize;
    KEYMAP_DATA.children.split_at(routes)
}

fn preset_variants(user: &UserPreferences) -> Vec<Value> {
    let metadata=schema(DEFAULT_NAME).expect("Blender key configuration schema");
    let pref=|key|preference_value(user,DEFAULT_NAME,key,metadata.get(key).expect("Blender key configuration preference"));
    let left=pref("select_mouse").as_str()==Some("LEFT");
    let emulate=emulate_mouse(user)&&(cfg!(windows)||user.int(user.root(),"mouse_emulate_3_button_modifier").unwrap_or(0)==0);
    let domains=KEYMAP_DATA.get("domains").expect("keymap parameter domains");
    let choice: BTreeMap<_,_>=domains.entries().iter().map(|(key,values)| {
        let value=match key.as_str() {
            "use_mouse_emulate_3_button"=>Packed::Bool(emulate),
            "use_key_activate_tools"=>Packed::Bool(pref("tool_key_mode").as_str()==Some("TOOL")),
            "use_v3d_mmb_pan"=>Packed::Bool(pref("v3d_mmb_action").as_str()==Some("PAN")),
            "use_gizmo_drag"=>Packed::Bool(left&&pref("gizmo_action").as_str()==Some("DRAG")),
            "use_fallback_tool_select_handled"=>Packed::Bool(!left&&pref("rmb_action").as_str()!=Some("FALLBACK_TOOL")),
            "use_alt_tool_or_cursor"=>Packed::Bool(!emulate&&pref(if left{"use_alt_tool"}else{"use_alt_cursor"}).as_bool()==Some(true)),
            _=>pref(key),
        };
        let values=values.list();
        (key.as_str(),(values.len(),values.iter().position(|item|item==&value).expect("keymap parameter value")))
    }).collect();
    let (routes,maps)=packed_tables();
    let os=usize::from(cfg!(target_os="macos"));
    routes.iter().filter_map(|table| {
        let index=table.get("keys")?.list().iter().fold(0,|n,k| {
            let (radix,digit)=choice[k.as_str().expect("keymap parameter name")];
            n*radix+digit
        });
        let i=table.get("table")?.list()[2*index+os].as_i64()?;
        let i=usize::try_from(i).ok()?;
        Some(maps[i].get("row")?.to_json())
    }).collect()
}

fn packed_preset(key: &str) -> Vec<Value> {
    let (_,maps)=packed_tables();
    let apple;
    let key=if cfg!(target_os="macos") {apple=format!("{key}_mac");&apple} else {key};
    KEYMAP_DATA.get(key).expect("built-in keymap preset").list().iter()
        .map(|index|maps[index.as_i64().expect("keymap index") as usize].get("row").expect("keymap row").to_json()).collect()
}

fn blender_baseline() -> &'static [Value] {
    static ROWS: LazyLock<Vec<Value>>=LazyLock::new(||packed_preset("blender"));
    &ROWS
}

fn effective_blender(user: &UserPreferences) -> Vec<Value> {
    let variants=preset_variants(user);
    let mut by_group: BTreeMap<_,_>=variants.iter().filter_map(|row|Some((row_key(row)?,row))).collect();
    let mut rows:Vec<_>=blender_baseline().iter().map(|row| {
        row_key(row).and_then(|key|by_group.remove(&key)).unwrap_or(row).clone()
    }).collect();
    rows.extend(variants.iter().filter(|row|row_key(row).is_some_and(|key|by_group.contains_key(&key))).cloned());
    rows
}

fn industry_variants(user: &UserPreferences) -> Vec<Value> {
    packed_preset(if emulate_mouse(user) {"industry_1"} else {"industry_0"})
}

fn legacy_variants(user: &UserPreferences) -> Vec<Value> {
    let key="select_mouse";
    let select=preference_value(user,LEGACY_NAME,key,schema(LEGACY_NAME).and_then(|schema|schema.get(key)).expect("Blender 2.7x selection preference"));
    let emulate=emulate_mouse(user)&&user.int(user.root(),"mouse_emulate_3_button_modifier").unwrap_or(0)==0;
    packed_preset(match (select.as_str()==Some("LEFT"),emulate) {
        (true,false)=>"legacy_LEFT_0",
        (true,true)=>"legacy_LEFT_1",
        (false,false)=>"legacy_RIGHT_0",
        (false,true)=>"legacy_RIGHT_1",
    })
}
type EnumProperties = BTreeMap<String, (bool, BTreeMap<String,i64>)>;
static ENUM_PROPERTIES: LazyLock<EnumProperties> = LazyLock::new(|| {
    serde_json::from_str(include_str!("keyconfig_enum_properties.json")).expect("keymap RNA enum definitions")
});

fn enum_code(group: &str, name: &str) -> Option<i64> {
    DEFAULTS.0.get(group)?.iter().find_map(|(i,s)| (s == name).then_some(*i))
}


fn addon_keymap() -> Value {
    json!(["Asset Browser Main",{"space_type":"FILE_BROWSER","region_type":"WINDOW"},{"items":[
        ["poselib.apply_pose_asset",{"type":"LEFTMOUSE","value":"DOUBLE_CLICK"},null]
    ]}])
}

fn defaults(name: &str) -> &'static [Value] { DEFAULTS.1.get(name).map_or(&[],Vec::as_slice) }

// WM_keyconfig_init registers these C keymaps before loading a Python preset.
// A background session never loads that preset.
static BACKGROUND_DEFAULTS: LazyLock<Vec<Value>> = LazyLock::new(|| {
    [
        ("Window", "EMPTY"),
        ("Generic Gizmo", "EMPTY"),
        ("Generic Gizmo Maybe Drag", "EMPTY"),
        ("Generic Gizmo Tweak Modal Map", "MODAL"),
        ("View3D Gesture Circle", "MODAL"),
        ("Gesture Box", "MODAL"),
        ("Gesture Zoom Border", "MODAL"),
        ("Gesture Straight Line", "MODAL"),
        ("Gesture Lasso", "MODAL"),
        ("Gesture Polyline", "MODAL"),
        ("Screen Editing", "EMPTY"),
        ("Screen", "EMPTY"),
        ("Frames", "EMPTY"),
        ("Standard Modal Map", "MODAL"),
        ("Animation", "EMPTY"),
        ("Animation Channels", "EMPTY"),
        ("Grease Pencil", "EMPTY"),
        ("Grease Pencil Selection", "EMPTY"),
        ("Grease Pencil Edit Mode", "EMPTY"),
        ("Grease Pencil Draw Mode", "EMPTY"),
        ("Grease Pencil Sculpt Mode", "EMPTY"),
        ("Grease Pencil Weight Paint", "EMPTY"),
        ("Grease Pencil Vertex Paint", "EMPTY"),
        ("Grease Pencil Brush Stroke", "EMPTY"),
        ("Grease Pencil Fill Tool", "EMPTY"),
        ("Primitive Tool Modal Map", "MODAL"),
        ("Fill Tool Modal Map", "MODAL"),
        ("Interpolate Tool Modal Map", "MODAL"),
        ("Pen Tool Modal Map", "MODAL"),
        ("Object Non-modal", "EMPTY"),
        ("Object Mode", "EMPTY"),
        ("Transform Axis Target Modal Map", "MODAL"),
        ("Lattice", "EMPTY"),
        ("Mesh", "EMPTY"),
        ("Knife Tool Modal Map", "MODAL"),
        ("Custom Normals Modal Map", "MODAL"),
        ("Bevel Modal Map", "MODAL"),
        ("UV Editor", "EMPTY"),
        ("Font", "EMPTY"),
        ("Curve", "EMPTY"),
        ("Curve Pen Modal Map", "MODAL"),
        ("Curves", "EMPTY"),
        ("Point Cloud", "EMPTY"),
        ("Armature", "EMPTY"),
        ("Pose", "EMPTY"),
        ("Particle", "EMPTY"),
        ("Metaball", "EMPTY"),
        ("Paint Curve", "EMPTY"),
        ("Sculpt", "EMPTY"),
        ("Vertex Paint", "EMPTY"),
        ("Weight Paint", "EMPTY"),
        ("Paint Vertex Selection (Weight, Vertex)", "EMPTY"),
        ("Image Paint", "EMPTY"),
        ("Paint Face Mask (Weight, Vertex, Texture)", "EMPTY"),
        ("Paint Stroke Modal", "MODAL"),
        ("Sculpt Curves", "EMPTY"),
        ("Sculpt Expand Modal", "MODAL"),
        ("Mask Editing", "EMPTY"),
        ("Markers", "EMPTY"),
        ("Mesh Filter Modal Map", "MODAL"),
        ("View2D", "EMPTY"),
        ("User Interface", "EMPTY"),
        ("Eyedropper Modal Map", "MODAL"),
        ("Eyedropper ColorRamp PointSampling Map", "MODAL"),
        ("Transform Modal Map", "MODAL"),
        ("Outliner", "OUTLINER"),
        ("3D View Generic", "VIEW_3D"),
        ("3D View", "VIEW_3D"),
        ("View3D Fly Modal", "MODAL"),
        ("View3D Walk Modal", "MODAL"),
        ("View3D Rotate Modal", "MODAL"),
        ("View3D Move Modal", "MODAL"),
        ("View3D Zoom Modal", "MODAL"),
        ("View3D Dolly Modal", "MODAL"),
        ("View3D Placement Modal", "MODAL"),
        ("View3D VR Location Scouting Capture Review Modal", "MODAL"),
        ("Graph Editor Generic", "GRAPH_EDITOR"),
        ("Graph Editor", "GRAPH_EDITOR"),
        ("Image Generic", "IMAGE_EDITOR"),
        ("Image", "IMAGE_EDITOR"),
        ("Node Generic", "NODE_EDITOR"),
        ("Node Editor", "NODE_EDITOR"),
        ("Node Link Modal Map", "MODAL"),
        ("Node Resize Modal Map", "MODAL"),
        ("Property Editor", "PROPERTIES"),
        ("Info", "INFO"),
        ("File Browser", "FILE_BROWSER"),
        ("File Browser Main", "FILE_BROWSER"),
        ("File Browser Buttons", "FILE_BROWSER"),
        ("Dopesheet Generic", "DOPESHEET_EDITOR"),
        ("Dopesheet", "DOPESHEET_EDITOR"),
        ("NLA Generic", "NLA_EDITOR"),
        ("NLA Tracks", "NLA_EDITOR"),
        ("NLA Editor", "NLA_EDITOR"),
        ("Text Generic", "TEXT_EDITOR"),
        ("Text", "TEXT_EDITOR"),
        ("Video Sequence Editor", "SEQUENCE_EDITOR"),
        ("Sequencer", "SEQUENCE_EDITOR"),
        ("Preview", "SEQUENCE_EDITOR"),
        ("Sequencer Channels", "SEQUENCE_EDITOR"),
        ("Slip Modal", "MODAL"),
        ("Console", "CONSOLE"),
        ("Preferences", "PREFERENCES"),
        ("Clip", "CLIP_EDITOR"),
        ("Clip Editor", "CLIP_EDITOR"),
        ("Clip Graph Editor", "CLIP_EDITOR"),
        ("Clip Dopesheet Editor", "CLIP_EDITOR"),
        ("Spreadsheet Generic", "SPREADSHEET"),
    ].into_iter().map(|(name, space)| {
        let modal = space == "MODAL";
        let items = if name == "Generic Gizmo Tweak Modal Map" {
            [
                ("CANCEL", "ESC", "PRESS"),
                ("CANCEL", "RIGHTMOUSE", "PRESS"),
                ("CONFIRM", "RET", "PRESS"),
                ("CONFIRM", "NUMPAD_ENTER", "PRESS"),
                ("PRECISION_ON", "RIGHT_SHIFT", "PRESS"),
                ("PRECISION_OFF", "RIGHT_SHIFT", "RELEASE"),
                ("PRECISION_ON", "LEFT_SHIFT", "PRESS"),
                ("PRECISION_OFF", "LEFT_SHIFT", "RELEASE"),
                ("SNAP_ON", "RIGHT_CTRL", "PRESS"),
                ("SNAP_OFF", "RIGHT_CTRL", "RELEASE"),
                ("SNAP_ON", "LEFT_CTRL", "PRESS"),
                ("SNAP_OFF", "LEFT_CTRL", "RELEASE"),
            ].into_iter().map(|(event, ty, value)| json!([
                event, {"type":ty,"value":value,"any":true,"repeat":true}, null
            ])).collect()
        } else {
            Vec::new()
        };
        json!([name, {"space_type":if modal {"EMPTY"} else {space},
                      "region_type":"WINDOW","modal":modal}, {"items":items}])
    }).collect()
});

pub(in crate::native_script_ops) fn builtin(name: &str) -> bool { DEFAULTS.1.contains_key(name) }

pub(in crate::native_script_ops) fn validate(rows: &[Value]) -> Rna<()> {
    if rows.iter().any(|row|row_key(row).is_none() || !row[2]["items"].is_array()) {
        return Err(ShimError::value("invalid key configuration data"));
    }
    Ok(())
}

pub(in crate::native_script_ops) fn for_export(engine:&NativeEngine,all:bool) -> Rna<Vec<Value>> {
    if all { Ok(read(engine,"user")?.as_array().cloned().unwrap_or_default()) }
    else { export(engine) }
}
fn enum_name(group: &str, value: i64) -> Option<&'static str> { DEFAULTS.0.get(group)?.get(&value).map(String::as_str) }

pub(super) fn active_name(user: &UserPreferences) -> &str {
    user.text(user.root(),"keyconfigstr").filter(|n|!n.is_empty()).unwrap_or(DEFAULT_NAME)
}

fn serialized_preset(engine: &NativeEngine, name: &str) -> Rna<Option<Vec<Value>>> {
    if name==DEFAULT_NAME {return engine.with_user_preferences(|u|Ok(Some(preset_variants(u))));}
    if name==INDUSTRY_NAME {return engine.with_user_preferences(|u|Ok(Some(industry_variants(u))));}
    if name==LEGACY_NAME {return engine.with_user_preferences(|u|Ok(Some(legacy_variants(u))));}
    if !defaults(name).is_empty() { return Ok(Some(defaults(name).to_vec())); }
    let leaf=format!("{}.py",child(name)?);
    let Some(path)=super::presets::search_preset(engine,"keyconfig",&leaf)? else { return Ok(None); };
    let source=read_optional(&path)?;
    let Some(rows)=super::keyconfig_literal::parse(&source)? else {return Ok(None);};
    validate(&rows)?;
    Ok(Some(rows))
}

fn active_preset(engine: &NativeEngine) -> Rna<Vec<Value>> {
    let name = engine.with_user_preferences(|u| Ok(active_name(u).to_owned()))?;
    if let Some(rows) = serialized_preset(engine, &name)? { return Ok(rows); }
    // The saved preference can name a preset that is no longer registered.
    engine.with_user_preferences(|u| Ok(preset_variants(u)))
}

fn row_key(row: &Value) -> Option<(&str,&str,&str)> {
    Some((row.get(0)?.as_str()?,row.get(1)?.get("space_type")?.as_str()?,row.get(1)?.get("region_type")?.as_str()?))
}

fn number(n: f64) -> Option<Value> { serde_json::Number::from_f64(n).map(Value::Number) }

fn prop_value(u: &UserPreferences, p: u64, depth: usize) -> Option<Value> {
    if depth==0 { return None; }
    let n=||u.int(p,"data.val");
    let ptr=||u.int(p,"data.pointer").map(|v|v as u64);
    let scalar=|kind: i64, bytes: &[u8]| match kind {
        1 => Some(json!(i32::from_le_bytes(bytes.try_into().ok()?))),
        2 => number(f32::from_le_bytes(bytes.try_into().ok()?) as f64),
        8 => number(f64::from_le_bytes(bytes.try_into().ok()?)),
        10 => Some(json!(bytes.first().copied()?!=0)),
        _ => None,
    };
    match u.int(p,"type")? {
        0 => Some(json!(std::str::from_utf8(u.payload(ptr()?)?.split(|&v|v==0).next()?).ok()?)),
        1 => Some(json!(n()?)),
        2 => number(f32::from_bits(n()? as u32) as f64),
        5 => {
            let kind=u.int(p,"subtype")?;
            let size=match kind {1|2=>4,8=>8,10=>1,_=>return None};
            let count=usize::try_from(u.int(p,"len")?).ok()?;
            if count==0 { return Some(json!([])); }
            let values=u.payload(ptr()?)?.get(..count.checked_mul(size)?)?.chunks_exact(size)
                .map(|bytes|scalar(kind,bytes)).collect::<Option<Vec<_>>>()?;
            Some(Value::Array(values))
        }
        6 => Some(Value::Array(u.list(p,"data.group").filter_map(|child|Some(json!([u.text(child,"name")?,prop_value(u,child,depth-1)?]))).collect())),
        8 => number(f64::from_bits(u64::from(n()? as u32) | u64::from(u.int(p,"data.val2")? as u32)<<32)),
        10 => Some(json!(n()?!=0)),
        _ => None,
    }
}

fn item(u: &UserPreferences, ptr: u64, modal: bool, base: &[Value]) -> Option<Value> {
    let get=|field|u.int(ptr,field).unwrap_or(0);
    let event_type=enum_name("type",get("type"))?;
    let value=enum_name("value",get("val"))?;
    let mut event=Map::from_iter([("type".into(),json!(event_type)),("value".into(),json!(value))]);
    let mods=["shift","ctrl","alt","oskey","hyper"];
    if mods.iter().all(|key|get(key)==-1) { event.insert("any".into(),json!(true)); }
    else {
        for key in mods {
            match get(key) {
                0 => (),
                -1 => { event.insert(key.into(),json!(-1)); }
                _ => { event.insert(key.into(),json!(true)); }
            }
        }
    }
    if get("keymodifier")!=0 { event.insert("key_modifier".into(),json!(enum_name("type",get("keymodifier"))?)); }
    if get("direction")!=0 { event.insert("direction".into(),json!(enum_name("direction",get("direction"))?)); }
    let flags=get("flag");
    if flags&16==0 && (get("maptype")==0 && matches!(value,"PRESS"|"ANY") || get("maptype")==3) {
        event.insert("repeat".into(),json!(true));
    }
    let op=if modal {
        if let Some(label)=u.text(ptr,"propvalue_str").filter(|s|!s.is_empty()) { label.to_owned() }
        else if let Some(known)=usize::try_from(get("id")-1).ok().and_then(|index|base.get(index)).and_then(|row|row[0].as_str()) {
            known.into()
        } else { return None; }
    } else {
        let raw=u.text(ptr,"idname")?;
        if let Some((group,op))=raw.split_once("_OT_") {format!("{}.{op}",group.to_ascii_lowercase())}
        else if raw=="none" {"none".into()}
        else {return None;}
    };
    let mut attr=Map::new();
    if flags&1!=0 {attr.insert("active".into(),json!(false));}
    // Blender numbers the items a user adds below zero.
    if get("id")<0 {attr.insert("user_defined".into(),json!(true));}
    if let Some(Value::Array(mut properties))=prop_value(u,get("properties") as u64,32).filter(|v|v.as_array().is_some_and(|a|!a.is_empty())) {
        for pair in &mut properties {
            let Some(name) = pair[0].as_str() else { continue; };
            if let Some((flag, items)) = ENUM_PROPERTIES.get(&format!("{op}.{name}"))
                && let Some(value)=pair[1].as_i64()
            {
                if *flag { pair[1] = json!(items.iter().filter_map(|(k,&bit)| (bit != 0 && value & bit == bit).then_some(k)).collect::<Vec<_>>()); }
                else if let Some((k,_))=items.iter().find(|(_,v)|**v==value) { pair[1]=json!(k); }
            }
        }
        attr.insert("properties".into(),Value::Array(properties));
    }
    Some(json!([op,event,if attr.is_empty() {Value::Null} else {Value::Object(attr)}]))
}

fn same_action(a: &Value, b: &Value) -> bool {
    a[0]==b[0] && a[2]["active"].as_bool().unwrap_or(true)==b[2]["active"].as_bool().unwrap_or(true)
        && match (a[2]["properties"].as_array(),b[2]["properties"].as_array()) {
            (None,None)=>true,
            (Some(x),Some(y))=>x.len()==y.len() && x.iter().all(|prop|y.contains(prop)),
            _=>false,
        }
}
fn same_event(a: &Value,b: &Value) -> bool {
    a[1]==b[1] || {
        let defaults=[("repeat",json!(false)),("direction",json!("ANY")),("key_modifier",json!("NONE"))];
        a[1].as_object().into_iter().chain(b[1].as_object()).flat_map(|event|event.keys()).all(|key| {
            let default=defaults.iter().find(|(name,_)|*name==key).map_or(&Value::Null,|(_,v)|v);
            a[1].get(key).unwrap_or(default)==b[1].get(key).unwrap_or(default)
        })
    }
}

fn resolve(user: &UserPreferences, custom: &[Value], all: bool, only: Option<(&str,&str,&str)>) -> Vec<Value> {
    resolve_with_base(user, custom, all, only, blender_baseline(), true)
}

fn resolve_with_base(user: &UserPreferences, custom: &[Value], all: bool, only: Option<(&str,&str,&str)>,
                     base_rows: &[Value], include_addon: bool) -> Vec<Value> {
    let mut output: Vec<_> = custom.iter().filter(|row| only.is_none() || row_key(row)==only).cloned().collect();
    if all {
        for row in base_rows.iter().filter(|row| only.is_none() || row_key(row)==only) {
            if !custom.iter().any(|other|row_key(other)==row_key(row)) { output.push(row.clone()); }
        }
    }
    if include_addon && user.list(user.root(),"addons").any(|item|user.text(item,"module")==Some("pose_library")) {
        let addon=addon_keymap();
        let key=row_key(&addon);
        if only.is_none()||key==only {
            let index=output.iter().position(|row|row_key(row)==key).unwrap_or_else(||{
                let row=base_rows.iter().find(|row|row_key(row)==key)
                    .cloned().unwrap_or_else(||json!([addon[0],addon[1],{"items":[]}]));
                output.push(row);output.len()-1
            });
            if let Some(items)=output[index][2]["items"].as_array_mut(){
                let item=&addon[2]["items"][0];
                if !items.iter().any(|row|same_action(row,item)&&same_event(row,item)){items.insert(0,item.clone());}
            }
        }
    }
    for km in user.list(user.root(),"user_keymaps") {
        let name=user.text(km,"idname").unwrap_or_default();
        let space=enum_name("space_type",user.int(km,"spaceid").unwrap_or(0)).unwrap_or("EMPTY");
        let region=enum_name("region_type",user.int(km,"regionid").unwrap_or(0)).unwrap_or("WINDOW");
        let key=Some((name,space,region));
        if only.is_some() && key!=only { continue; }
        let flags=user.int(km,"flag").unwrap_or(0);
        let modal=flags&1!=0;
        let existing=output.iter().position(|row|row_key(row)==key);
        let base=existing.map(|i|&output[i]).or_else(||base_rows.iter().find(|row|row_key(row)==key));
        let items=base.and_then(|row|row[2]["items"].as_array()).map_or(&[][..],Vec::as_slice);
        let mut merged;
        if flags&16!=0 {
            merged=items.to_vec();
            for diff in user.list(km,"diff_items") {
                let sub=|field|user.int(diff,field).and_then(|id|item(user,id as u64,modal,items));
                let remove=sub("remove_item");
                let add=sub("add_item");
                let removing=remove.as_ref().and_then(|v| {
                    merged.iter().position(|row|same_action(row,v)&&same_event(row,v))
                        .or_else(||merged.iter().position(|row|same_action(row,v)))
                });
                let adding=add.as_ref().and_then(|v|merged.iter().position(|row|same_action(row,v)&&same_event(row,v)));
                if removing.is_some() && removing==adding {continue;}
                if let Some(i)=removing { merged.remove(i); }
                if adding.is_none() && (remove.is_none() || removing.is_some()) && let Some(row)=add {
                    let index=removing.unwrap_or(merged.len());
                    merged.insert(index,row);
                }
            }
        } else { merged=user.list(km,"items").filter_map(|p|item(user,p,modal,items)).collect(); }
        let context=if modal {json!({"space_type":space,"region_type":region,"modal":true})}
            else {json!({"space_type":space,"region_type":region})};
        let row=json!([name,context,{"items":merged}]);
        if let Some(i)=existing { output[i]=row; } else { output.push(row); }
    }
    // Blender's order: the built-in keymaps as they are registered, then the added ones.
    let order: BTreeMap<_, _> = base_rows.iter().enumerate()
        .filter_map(|(index, row)| row_key(row).map(|key| (key, index))).collect();
    output.sort_by_cached_key(|row| row_key(row).and_then(|key| order.get(&key)).copied().unwrap_or(usize::MAX));
    output
}

fn user_prop(u: &mut UserPreferences, name: &str, value: &Value) -> Rna<u64> {
    let p=u.add("IDProperty").map_err(io)?;
    u.set_text(p,"name",name).map_err(io)?;
    let set=|u:&mut UserPreferences,key,n|u.set_int(p,key,n).map_err(io);
    let kind = match value {
        Value::Bool(v) => {set(u,"data.val",i64::from(*v))?;10}
        Value::Number(n) if n.is_i64() => {set(u,"data.val",n.as_i64().unwrap())?;1}
        Value::Number(n) => {
            let bits=n.as_f64().ok_or_else(||ShimError::value("invalid keymap operator value"))?.to_bits();
            set(u,"data.val",i64::from((bits as u32) as i32))?;
            set(u,"data.val2",i64::from(((bits>>32) as u32) as i32))?;8
        }
        Value::String(s) => {
            let mut string=s.as_bytes().to_vec();
            string.push(0);
            let addr=u.add_bytes(&string).map_err(io)?;
            set(u,"len",string.len() as i64)?;
            set(u,"totallen",string.len() as i64)?;
            set(u,"data.pointer",addr as i64)?;0
        }
        Value::Array(rows) if rows.iter().all(|v|v.as_array().is_some_and(|p|p.len()==2&&p[0].is_string())) => {
            for row in rows {
                let child=user_prop(u,row[0].as_str().unwrap(),&row[1])?;
                u.push(p,"data.group",child).map_err(io)?;
            }
            set(u,"len",rows.len() as i64)?;
            6
        }
        Value::Array(rows) => {
            let (sub,bytes) = if rows.iter().all(Value::is_boolean) {
                (10, rows.iter().map(|v|u8::from(v.as_bool().unwrap_or(false))).collect::<Vec<_>>())
            } else if rows.iter().all(Value::is_i64) {
                (1, rows.iter().flat_map(|v|(v.as_i64().unwrap_or_default() as i32).to_le_bytes()).collect())
            } else if rows.iter().all(Value::is_number) {
                (2, rows.iter().flat_map(|v|(v.as_f64().unwrap_or_default() as f32).to_le_bytes()).collect())
            } else { return Err(ShimError::value("invalid keymap property array")); };
            let addr=u.add_bytes(&bytes).map_err(io)?;
            set(u,"subtype",sub)?;
            set(u,"len",rows.len() as i64)?;
            set(u,"totallen",rows.len() as i64)?;
            set(u,"data.pointer",addr as i64)?;5
        }
        _=>return Err(ShimError::value("unsupported keymap operator property")),
    };
    set(u,"type",kind)?;
    Ok(p)
}

fn write_event(u: &mut UserPreferences, ptr: u64, row: &Value) -> Rna<()> {
    let e=&row[1];
    let code=|group,key,default|enum_code(group,e[key].as_str().unwrap_or(default))
        .ok_or_else(||ShimError::value(format!("invalid keymap {key}")));
    let set=|u:&mut UserPreferences,key,n|u.set_int(ptr,key,n).map_err(io);
    let name=e["type"].as_str().unwrap_or("NONE");
    let maptype=if name.starts_with("TIMER") {4} else if name.starts_with("NDOF") {5} else if name=="TEXTINPUT" {3}
        else if name.ends_with("MOUSE") || name.starts_with("WHEEL") || matches!(name,"PEN"|"ERASER"|"MOUSEMOVE"|"INBETWEEN_MOUSEMOVE"|"TRACKPADPAN"|"TRACKPADZOOM"|"MOUSEROTATE"|"MOUSESMARTZOOM") {1}
        else {0};
    set(u,"type",code("type","type","NONE")?)?;
    set(u,"val",code("value","value","NOTHING")?)?;
    set(u,"keymodifier",code("type","key_modifier","NONE")?)?;
    set(u,"direction",code("direction","direction","ANY")?)?;
    set(u,"maptype",maptype)?;
    let old=u.int(ptr,"flag").unwrap_or(0)&!17;
    let flags=old|i64::from(row[2]["active"].as_bool()==Some(false))|if e["repeat"].as_bool()==Some(true) {0} else {16};
    set(u,"flag",flags)?;
    for key in ["shift","ctrl","alt","oskey","hyper"] {
        let n=if e["any"].as_bool()==Some(true) {-1} else {e[key].as_i64().unwrap_or_else(||i64::from(e[key].as_bool().unwrap_or(false)))};
        set(u,key,n)?;
    }
    Ok(())
}

fn encode_item(u: &mut UserPreferences, row: &Value, modal: bool, id: usize) -> Rna<u64> {
    let item=u.add("wmKeyMapItem").map_err(io)?;
    let name=row[0].as_str().unwrap_or_default();
    if modal {u.set_text(item,"propvalue_str",name).map_err(io)?;}
    else {
        let (ns,id)=name.split_once('.').ok_or_else(||ShimError::value("invalid keymap operator"))?;
        u.set_text(item,"idname",&format!("{}_OT_{id}",ns.to_ascii_uppercase())).map_err(io)?;
    }
    u.set_int(item,"id",id as i64).map_err(io)?;
    write_event(u,item,row)?;
    if let Some(properties)=row[2]["properties"].as_array().filter(|p|!p.is_empty()) {
        let mut properties=properties.clone();
        for pair in &mut properties {
            let Some(key)=pair[0].as_str() else {continue;};
            if let Some((flag,items))=ENUM_PROPERTIES.get(&format!("{name}.{key}")) {
                let n=if *flag {
                    pair[1].as_array().and_then(|a|a.iter().try_fold(0,|n,v|Some(n | *items.get(v.as_str()?)?)))
                } else {pair[1].as_str().and_then(|v|items.get(v).copied())};
                if let Some(n)=n {pair[1]=json!(n);}
            }
        }
        let props=user_prop(u,"OperatorProperties",&Value::Array(properties))?;
        u.set_int(item,"properties",props as i64).map_err(io)?;
    }
    Ok(item)
}

pub(in crate::native_script_ops) fn edit_item(engine: &NativeEngine, key: (&str,&str,&str), index: usize, expected: &Value, field: &str, value: Value) -> Rna<Value> {
    let custom = active_preset(engine)?;
    engine.edit_user_preferences(|u| {
        let rows=resolve(u,&custom,true,Some(key));
        let row=rows.first().ok_or_else(||ShimError::missing("keymap no longer exists"))?;
        let (old,items) = row[2]["items"].as_array().and_then(|a|Some((a.get(index)?,a)))
            .ok_or_else(||ShimError::missing("keymap item no longer exists"))?;
        if old!=expected {return Err(ShimError::removed("keymap item changed; refresh the keymap first"));}
        if items.iter().filter(|p|same_action(p,old)&&same_event(p,old)).nth(1).is_some() {
            return Err(ShimError::value("identical shortcuts in this keymap cannot be edited independently"));
        }
        let mut next=old.clone();
        let ty=|v:&Value|v.is_boolean();
        match field {
            "active" if ty(&value) => {
                if !next[2].is_object(){next[2]=json!({});}
                let attr=next[2].as_object_mut().unwrap();
                if value==true {attr.remove("active");} else {attr.insert("active".into(),value);}
                if attr.is_empty() {next[2]=Value::Null;}
            }
            "type"|"value"|"key_modifier"|"direction" if value.is_string() => {next[1][field]=value;}
            "any"|"repeat" if ty(&value) => {
                let map=next[1].as_object_mut().unwrap();
                if value==true {map.insert(field.into(),value);} else {map.remove(field);}
                if field=="any" {for key in ["shift","ctrl","alt","oskey","hyper"] {map.remove(key);}}
            }
            "shift"|"ctrl"|"alt"|"oskey"|"hyper" if ty(&value) || value.as_i64().is_some_and(|n|(-1..=1).contains(&n)) => {
                let map=next[1].as_object_mut().unwrap();
                if map.remove("any")==Some(Value::Bool(true)) {
                    for key in ["shift","ctrl","alt","oskey","hyper"] {map.insert(key.into(),json!(-1));}
                }
                if value==false||value.as_i64()==Some(0) {map.remove(field);}
                else {map.insert(field.into(),if value.as_i64()==Some(1) {Value::Bool(true)} else {value});}
            }
            _=>return Err(ShimError::value("invalid keymap field or value")),
        }
        if next==*old {return Ok(next);}
        let modal=row[1]["modal"].as_bool()==Some(true);
        let space=enum_code("space_type",key.1).ok_or_else(||ShimError::value("invalid keymap space"))?;
        let region=enum_code("region_type",key.2).ok_or_else(||ShimError::value("invalid keymap region"))?;
        let found=u.list(u.root(),"user_keymaps").find(|&p|u.text(p,"idname")==Some(key.0)&&u.int(p,"spaceid")==Some(space)&&u.int(p,"regionid")==Some(region));
        let km=if let Some(km)=found {km} else {
            let km=u.add("wmKeyMap").map_err(io)?;
            u.set_text(km,"idname",key.0).map_err(io)?;
            u.set_int(km,"spaceid",space).map_err(io)?;
            u.set_int(km,"regionid",region).map_err(io)?;
            u.set_int(km,"flag",16 | i64::from(modal)).map_err(io)?;
            u.push(u.root(),"user_keymaps",km).map_err(io)?;
            km
        };
        let is_diff=u.int(km,"flag").unwrap_or(0)&16!=0;
        let ptr=if !is_diff {
            let existing=u.list(km,"items").filter(|&ptr|item(u,ptr,modal,items).is_some()).nth(index)
                .ok_or_else(||ShimError::removed("keymap item no longer exists"))?;
            write_event(u,existing,&next)?;
            existing
        } else {
            let existing=u.list(km,"diff_items").filter_map(|p|u.int(p,"add_item").map(|a|a as u64))
                .filter(|&p|item(u,p,modal,items).is_some_and(|v|same_action(&v,old)&&same_event(&v,old))).last();
            if let Some(p)=existing { write_event(u,p,&next)?; p }
            else {
                let remove=encode_item(u,old,modal,index+1)?;
                let add=encode_item(u,&next,modal,index+1)?;
                let diff=u.add("wmKeyMapDiffItem").map_err(io)?;
                u.set_int(diff,"remove_item",remove as i64).map_err(io)?;
                u.set_int(diff,"add_item",add as i64).map_err(io)?;
                u.push(km,"diff_items",diff).map_err(io)?;
                add
            }
        };
        item(u,ptr,modal,items).ok_or_else(||ShimError::value("invalid stored keymap item"))
    })
}

/// `KeyMap.restore_to_default`, or `restore_item_to_default` for the item with `item_id`.
pub(in crate::native_script_ops) fn restore(engine: &NativeEngine, key: (&str,&str,&str), item_id: Option<i64>) -> Rna<()> {
    let space=enum_code("space_type",key.1).ok_or_else(||ShimError::value("invalid keymap space"))?;
    let region=enum_code("region_type",key.2).ok_or_else(||ShimError::value("invalid keymap region"))?;
    engine.edit_user_preferences(|u| {
        let root=u.root();
        let Some(map)=u.list(root,"user_keymaps").find(|&row|u.text(row,"idname")==Some(key.0)
            &&u.int(row,"spaceid")==Some(space)&&u.int(row,"regionid")==Some(region)) else { return Ok(()); };
        let Some(item_id)=item_id else { u.unlink(root,"user_keymaps",map)?; return Ok(()); };
        if u.int(map,"flag").unwrap_or(0)&16==0 { return Ok(()); }
        let existing=u.list(map,"diff_items").find(|&row|["remove_item","add_item"].into_iter().any(|part| {
            u.int(row,part).filter(|&record|record!=0).and_then(|record|u.int(record as u64,"id"))==Some(item_id)
        }));
        if let Some(row)=existing { u.unlink(map,"diff_items",row)?; }
        Ok(())
    })
}

pub(super) fn export(engine: &NativeEngine) -> Rna<Vec<Value>> {
    let custom = active_preset(engine)?;
    engine.with_user_preferences(|u|Ok(resolve(u,&custom,false,None)))
}

fn enum_number(group:&str,label:&str)->Option<i64> {
    DEFAULTS.0.get(group)?.iter().find_map(|(number,name)|(label==name).then_some(*number))
}

fn keymap_context(engine:&NativeEngine,t:&Targets)->Option<(String,i64,i64)> {
    if let Some(map)=t.member("keymap").and_then(|h|engine.value(h).ok()).filter(|v|v.ty()=="wmKeyMap") {
        return Some((map.string("idname").into(),map.int("spaceid"),map.int("regionid")));
    }
    let value=t.member_value("keymap")?;
    let name=value.as_str().or_else(||value.get("name").and_then(Value::as_str))?;
    let field=|key,default|value.get(key).and_then(Value::as_str).unwrap_or(default);
    Some((name.into(),enum_number("space_type",field("space_type","EMPTY"))?,enum_number("region_type",field("region_type","WINDOW"))?))
}

pub(in crate::native_script_ops) fn has_context(e:&NativeEngine,t:&Targets,_:&str)->bool {keymap_context(e,t).is_some()}

fn stored_property(u:&mut UserPreferences,name:&str,value:&Value)->Rna<u64> {
    let row=u.add("IDProperty")?;
    u.set_text(row,"name",name)?;
    let ty=match value {
        Value::Bool(v)=>{u.set_int(row,"data.val",i64::from(*v))?;10}
        Value::Number(v) if v.is_i64() || v.is_u64()=>{
            let v=v.as_i64().and_then(|v|i32::try_from(v).ok()).ok_or_else(||ShimError::value("keymap property out of range"))?;
            u.set_int(row,"data.val",i64::from(v))?;1
        }
        Value::Number(v)=>{
            let bits=v.as_f64().ok_or_else(||ShimError::value("invalid keymap property"))?.to_bits();
            u.set_int(row,"data.val",bits as u32 as i64)?;
            u.set_int(row,"data.val2",(bits>>32) as i64)?;8
        }
        Value::String(v)=>{
            let mut text=v.as_bytes().to_vec();text.push(0);
            let len=text.len();
            let payload=u.add_bytes(&text)?;
            u.set_int(row,"data.pointer",payload as i64)?;
            u.set_int(row,"len",len as i64)?;
            u.set_int(row,"totallen",len as i64)?;0
        }
        Value::Array(values) if values.iter().all(|v|v.as_array().is_some_and(|v|v.len()==2 && v[0].is_string()))=>{
            for value in values {
                let child=stored_property(u,value[0].as_str().unwrap(),&value[1])?;
                u.push(row,"data.group",child)?;
            }
            u.set_int(row,"len",values.len() as i64)?;6
        }
        Value::Array(values)=>{
            let mut bytes=Vec::new();
            let subtype=if values.iter().all(Value::is_boolean) {
                bytes.extend(values.iter().map(|v|u8::from(v.as_bool().unwrap())));10
            } else if values.iter().all(|v|v.as_i64().is_some_and(|n|i32::try_from(n).is_ok())) {
                for v in values {bytes.extend_from_slice(&(v.as_i64().unwrap() as i32).to_le_bytes());}1
            } else {
                for v in values {bytes.extend_from_slice(&v.as_f64().ok_or_else(||ShimError::value("invalid keymap property array"))?.to_le_bytes());}8
            };
            if !bytes.is_empty() {
                let payload=u.add_bytes(&bytes)?;
                u.set_int(row,"data.pointer",payload as i64)?;
            }
            u.set_int(row,"len",values.len() as i64)?;
            u.set_int(row,"totallen",values.len() as i64)?;
            u.set_int(row,"subtype",subtype)?;5
        }
        _=>return Err(ShimError::value("unsupported keymap property")),
    };
    u.set_int(row,"type",ty)?;
    Ok(row)
}

fn stored_item(u:&mut UserPreferences,row:&Value,id:i64,modal:bool)->Rna<u64> {
    let item=u.add("wmKeyMapItem")?;
    let action=row[0].as_str().ok_or_else(||ShimError::value("invalid keymap action"))?;
    if modal {u.set_text(item,"propvalue_str",action)?;}
    else if let Some((group,op))=action.split_once('.') {u.set_text(item,"idname",&format!("{}_OT_{op}",group.to_ascii_uppercase()))?;}
    else {u.set_text(item,"idname",action)?;}
    let event=&row[1];
    let code=|key,default|enum_number(key,event[key].as_str().unwrap_or(default)).unwrap_or(0);
    u.set_int(item,"type",code("type","A"))?;
    u.set_int(item,"val",code("value","PRESS"))?;
    u.set_int(item,"direction",code("direction","ANY"))?;
    u.set_int(item,"keymodifier",enum_number("type",event["key_modifier"].as_str().unwrap_or("NONE")).unwrap_or(0))?;
    let any=event["any"].as_bool()==Some(true);
    for key in ["shift","ctrl","alt","oskey","hyper"] {
        let value=if any {-1}else {event[key].as_i64().unwrap_or(i64::from(event[key].as_bool().unwrap_or(false)))};
        u.set_int(item,key,value)?;
    }
    let flags=i64::from(row[2]["active"].as_bool()==Some(false))|if event["repeat"].as_bool()==Some(true){0}else{16};
    u.set_int(item,"flag",flags)?;
    u.set_int(item,"id",id)?;
    if let Some(properties)=row[2]["properties"].as_array() {
        let row=stored_property(u,"wmOperatorProperties",&Value::Array(properties.clone()))?;
        u.set_int(item,"properties",row as i64)?;
    }
    Ok(item)
}

pub(in crate::native_script_ops) fn edits<const MODE:u8>(run:&mut Run<'_>,k:&Kw,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if run.policy.confined() || run.policy.rollback {
        return Err(ShimError::unsupported("only a caller-authorized script may edit host preferences"));
    }
    if MODE==0 && flag(k,"all",false)? {
        run.engine.edit_user_preferences(|u|{
            let root=u.root();
            loop {
                let next=u.list(root,"user_keymaps").next();
                let Some(row)=next else {break;};
                u.unlink(root,"user_keymaps",row)?;
            }
            Ok(())
        })?;
        return Ok(FINISHED);
    }
    let Some((name,space,region))=keymap_context(run.engine,t) else {return Ok(CANCELLED);};
    let item_id=i64::from(integer(k,"item_id",0)?);
    let canonical = active_preset(run.engine)?;
    let key=Some((name.as_str(),enum_name("space_type",space).unwrap_or("EMPTY"),enum_name("region_type",region).unwrap_or("WINDOW")));
    let base=canonical.iter().chain(blender_baseline()).find(|map|row_key(map)==key);
    let modal=base.is_some_and(|map|map[1]["modal"].as_bool()==Some(true));
    run.engine.edit_user_preferences(|u|{
        let root=u.root();
        let found=u.list(root,"user_keymaps").find(|&row| {
            u.text(row,"idname")==Some(&name) && u.int(row,"spaceid")==Some(space) && u.int(row,"regionid")==Some(region)
        });
        if MODE==0 {
            if let Some(map)=found {u.unlink(root,"user_keymaps",map)?;}
            return Ok(FINISHED);
        }
        if MODE==3 && found.is_none() {return Ok(FINISHED);}
        let map=if let Some(map)=found {map} else {
            if MODE==2 && base.and_then(|info|info[2]["items"].as_array()).is_none_or(|rows|item_id<=0 || item_id as usize>rows.len()) {return Ok(CANCELLED);}
            let map=u.add("wmKeyMap")?;
            u.set_text(map,"idname",&name)?;
            u.set_int(map,"spaceid",space)?;
            u.set_int(map,"regionid",region)?;
            u.set_int(map,"flag",16|32|i64::from(modal))?;
            u.push(root,"user_keymaps",map)?;
            map
        };
        if u.int(map,"flag").unwrap_or(0)&16==0 {
            if MODE==1 {
                let id=u.list(map,"items").filter_map(|row|u.int(row,"id")).min().unwrap_or(0).min(0)-1;
                let row=stored_item(u,&json!([if modal{""}else{"none"},{"type":"A","value":"PRESS"},null]),id,modal)?;
                u.push(map,"items",row)?;
            } else if MODE==2 {
                let row=u.list(map,"items").find(|&row|u.int(row,"id")==Some(item_id));
                if let Some(row)=row {u.unlink(map,"items",row)?;}
            }
            return Ok(FINISHED);
        }
        let existing=u.list(map,"diff_items").find(|&row|["remove_item","add_item"].into_iter().any(|part| {
            u.int(row,part).filter(|&record|record!=0).and_then(|record|u.int(record as u64,"id"))==Some(item_id)
        }));
        match MODE {
            1=>{
                let id=u.list(map,"diff_items").filter_map(|d|u.int(d,"add_item").and_then(|row|u.int(row as u64,"id"))).min().unwrap_or(0).min(0)-1;
                if id < i64::from(i16::MIN) {return Err(ShimError::value("no free keymap item IDs"));}
                let item=stored_item(u,&json!([if modal{""}else{"none"},{"type":"A","value":"PRESS"},null]),id,modal)?;
                let row=u.add("wmKeyMapDiffItem")?;
                u.set_int(row,"add_item",item as i64)?;
                u.push(map,"diff_items",row)?;
                u.set_int(map,"flag",u.int(map,"flag").unwrap_or(0)|12)?;
            }
            2 if item_id<0=>{if let Some(row)=existing {u.unlink(map,"diff_items",row)?;} else {return Ok(CANCELLED);}}
            2=>{
                let Some(index)=item_id.checked_sub(1).and_then(|n|usize::try_from(n).ok()) else {return Ok(CANCELLED);};
                let Some(source)=base.and_then(|row|row[2]["items"].get(index)) else {return Ok(CANCELLED);};
                let item=stored_item(u,source,item_id,modal)?;
                let row=if let Some(row)=existing { row } else {
                    let row=u.add("wmKeyMapDiffItem")?;
                    u.push(map,"diff_items",row)?;
                    row
                };
                u.set_int(row,"remove_item",item as i64)?;
                u.set_int(row,"add_item",0)?;
            }
            3 if item_id>0=>{if let Some(row)=existing {u.unlink(map,"diff_items",row)?;}}
            _=>(),
        }
        Ok(FINISHED)
    })
}

pub(in crate::native_script_ops) fn read_for_rna(engine: &NativeEngine, mode: &str, background: bool) -> Rna<Value> {
    if background {
        match mode {
            "default" => return Ok(Value::Array(BACKGROUND_DEFAULTS.clone())),
            "active" => return Ok(json!(DEFAULT_NAME)),
            "user" => return engine.with_user_preferences(|u| {
                Ok(Value::Array(resolve_with_base(u, &[], true, None, &BACKGROUND_DEFAULTS, false)))
            }),
            _ => (),
        }
    }
    read(engine, mode)
}

pub(in crate::native_script_ops) fn read(engine: &NativeEngine, mode: &str) -> Rna<Value> {
    if mode=="default" {
        return engine.with_user_preferences(|u|Ok(Value::Array(effective_blender(u))));
    }
    if mode=="addon" { return Ok(json!([addon_keymap()])); }
    if mode=="modal_values" { return Ok(serde_json::from_str(include_str!("keyconfig_modal_values.json")).expect("Blender modal keymap values")); }
    if mode=="modified" {
        return engine.with_user_preferences(|u| Ok(Value::Array(u.list(u.root(),"user_keymaps").map(|km| json!([
            u.text(km,"idname").unwrap_or_default(),
            enum_name("space_type",u.int(km,"spaceid").unwrap_or(0)).unwrap_or("EMPTY"),
            enum_name("region_type",u.int(km,"regionid").unwrap_or(0)).unwrap_or("WINDOW"),
        ])).collect())));
    }
    if mode == "active" {
        let name = engine.with_user_preferences(|u| Ok(active_name(u).to_owned()))?;
        if matches!(name.as_str(), DEFAULT_NAME | INDUSTRY_NAME | LEGACY_NAME)
            || !defaults(&name).is_empty() || serialized_preset(engine, &name)?.is_some()
        {
            return Ok(json!(name));
        }
        return Ok(json!(DEFAULT_NAME));
    }
    let custom = active_preset(engine)?;
    let rows=match mode {
        "user"=>engine.with_user_preferences(|u|Ok(resolve(u,&custom,true,None)))?,
        "studio_overrides"=>engine.with_user_preferences(|u|Ok(resolve(u,&custom,false,None)))?,
        _=>custom,
    };
    Ok(json!(rows))
}
