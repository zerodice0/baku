use super::{apidata::{json_arg, read_bounded}, *};
use ba_core::dom::{BlenderProject, ProjectTable as Table, ProjectValue as Toml};

const OCIO_PRESETS: &[(&str,&str)] = &[
    ("BLENDER",""),
    ("ACES_1_3_STUDIO","ocio://studio-config-v2.2.0_aces-v1.3_ocio-v2.4"),
    ("ACES_2_0_STUDIO","ocio://studio-config-v4.0.0_aces-v2.0_ocio-v2.5"),
];

fn property(p: &BlenderProject,key: &str) -> Rna<Value> {
    let s=|field|p.table.get(field).and_then(Toml::as_str).unwrap_or_default();
    Ok(match key {
        "name"=>json!(p.name()),
        "root_path"=>json!(p.root),
        "is_dirty"=>json!(p.dirty),
        "ocio_config_path"=>json!(s("ocio_config")),
        "ocio_config"=>json!(if p.ocio_use_path {"PATH"} else {
            OCIO_PRESETS.iter().find(|(_,uri)|*uri==s("ocio_config")).map_or("PATH",|(id,_)|*id)
        }),
        "splash_image_path"=>json!(s("splash_image")),
        "active_variable_index"=>json!(p.active_variable.unwrap_or(0)),
        "active_asset_library"=>json!(p.active_asset_library.unwrap_or(0)),
        "variables"|"asset_libraries"=>json!(p.list(key).iter().filter_map(|entry|entry.get("name").and_then(Toml::as_str)).collect::<Vec<_>>()),
        _=>return Err(ShimError::missing(format!("unknown BlenderProject property {key}"))),
    })
}

fn required_string(value: &Value) -> Rna<&str> {
    value.as_str().filter(|s|!s.contains('\0')).ok_or_else(||ShimError::rna_type("expected a string"))
}
fn required_bool(value: &Value) -> Rna<bool> { value.as_bool().ok_or_else(||ShimError::rna_type("expected a boolean")) }
fn required_int(value: &Value) -> Rna<i64> { value.as_i64().ok_or_else(||ShimError::rna_type("expected an integer")) }
fn set_property(p: &mut BlenderProject,key: &str,value: &Value) -> Rna<()> {
    match key {
        "name"=>{
            let name=required_string(value)?;
            if name.trim().is_empty() {return Err(ShimError::value("project name cannot be empty"));}
            p.set_string(key,name);
        }
        "is_dirty"=>p.dirty=required_bool(value)?,
        "ocio_config_path"=>p.set_string("ocio_config",required_string(value)?),
        "splash_image_path"=>p.set_string("splash_image",required_string(value)?),
        "ocio_config"=>{
            let id=required_string(value)?;
            if id=="PATH" {p.ocio_use_path=true;}
            else {
                let (_,uri)=OCIO_PRESETS.iter().find(|(mode,_)|*mode==id).ok_or_else(||ShimError::value("invalid project OCIO preset"))?;
                p.ocio_use_path=false;
                p.set_string("ocio_config",uri);
            }
        }
        "active_variable_index"|"active_asset_library"=>{
            let variable=key=="active_variable_index";
            let n=required_int(value)?;
            let len=p.list(if variable {"variables"} else {"asset_libraries"}).len();
            let index=if n<0 || len==0 {None} else {Some((n as usize).min(len-1))};
            if variable { p.active_variable=index; } else { p.active_asset_library=index; }
        }
        _=>return Err(ShimError::read_only(format!("BlenderProject.{key} is read-only"))),
    }
    Ok(())
}

fn entry_index(p: &BlenderProject,collection: &str,name: &str) -> Rna<usize> {
    p.list(collection).iter().position(|v|v.get("name").and_then(Toml::as_str)==Some(name))
        .ok_or_else(||ShimError::missing(format!("project entry {name:?} no longer exists")))
}
fn entry_field(collection: &str,key: &str) -> Rna<&'static str> {
    Ok(match (collection,key) {
        (_,"name")=>"name",
        ("variables","type")=>"type",
        ("variables","subtype")=>"subtype",
        ("variables","value")=>"value",
        ("variables","description")=>"description",
        ("asset_libraries","path")=>"path",
        ("asset_libraries","remote_url")=>"url",
        ("asset_libraries","uuid")=>"uuid",
        ("asset_libraries","use_relative_path")=>"use_relative_path",
        ("asset_libraries","import_method")=>"import_method",
        ("asset_libraries","enabled")=>"enabled",
        ("asset_libraries","_studio_uuid_valid")=>"_studio_uuid_valid",
        ("asset_libraries","use_remote_url")=>"use_remote_url",
        ("asset_libraries","_studio_asset_path")=>"_studio_asset_path",
        _=>return Err(ShimError::missing(format!("unknown project entry property {key}"))),
    })
}
fn validate_name(p: &BlenderProject,collection: &str,name: &str,old: &str) -> Rna<()> {
    if name.trim().is_empty() || (collection=="variables" && (matches!(name,"project_name"|"project_root")
        || name.as_bytes()[0].is_ascii_digit() || !name.bytes().all(|c|c.is_ascii_alphanumeric() || c==b'_'))) {
        return Err(ShimError::value("invalid project entry name"));
    }
    if name!=old && entry_index(p,collection,name).is_ok() { return Err(ShimError::value("project entry name is already used")); }
    Ok(())
}
fn variable_default(kind: &str) -> Rna<Toml> {
    Ok(match kind {
        "STRING" => Toml::String(String::new()),
        "INTEGER" => Toml::Integer(0),
        "FLOAT" => Toml::Float(0.),
        _ => return Err(ShimError::value("invalid project variable type")),
    })
}
fn set_entry(p: &mut BlenderProject,collection: &str,name: &str,field: &str,v: &Value) -> Rna<()> {
    let index=entry_index(p,collection,name)?;
    let entry=&p.list(collection)[index];
    let value=match field {
        "type" | "uuid" | "_studio_uuid_valid" | "use_remote_url" | "_studio_asset_path" =>
            return Err(ShimError::read_only(format!("{field} is read-only"))),
        "enabled" => {
            if !BlenderProject::asset_library_valid(entry) { return Err(ShimError::read_only("invalid asset library UUID")); }
            p.set_asset_library_enabled(name, required_bool(v)?);
            return Ok(());
        }
        "name"=>{
            let new=required_string(v)?;
            validate_name(p,collection,new,name)?;
            Toml::String(new.into())
        }
        "value" => match entry.get("type").and_then(Toml::as_str).unwrap_or("STRING") {
            "INTEGER"=>Toml::Integer(required_int(v)?.clamp(i64::from(i32::MIN),i64::from(i32::MAX))),
            "FLOAT"=>Toml::Float(v.as_f64().ok_or_else(||ShimError::rna_type("expected a float"))?),
            _=>Toml::String(required_string(v)?.into()),
        },
        "use_relative_path"=>Toml::Boolean(required_bool(v)?),
        "subtype"|"import_method"=>{
            let s=required_string(v)?;
            let values:&[&str]=if field=="subtype" { &["NONE","FILEPATH"] } else { &["LINK","APPEND","APPEND_REUSE","PACK"] };
            if !values.contains(&s) {return Err(ShimError::value(format!("invalid {field}")));}
            Toml::String(s.into())
        }
        _=>Toml::String(required_string(v)?.into()),
    };
    let updated_name = if collection == "asset_libraries" && field == "name" {
        value.as_str().map(str::to_owned)
    } else { None };
    p.list_mut(collection)?[index].as_table_mut().ok_or_else(||ShimError::value("invalid project entry"))?.insert(field.into(),value);
    if let Some(updated_name) = updated_name { p.rename_asset_library(name, &updated_name); }
    Ok(())
}

fn splash_preview(run: &Run<'_>, project: &BlenderProject, previous: Option<&str>) -> Rna<Value> {
    use base64::Engine as _;
    let path = project.table.get("splash_image").and_then(Toml::as_str).unwrap_or_default();
    if path.is_empty() {
        return Ok(if previous == Some("") { Value::Null } else { json!({"stamp": ""}) });
    }
    let path = project.root.join(project.resolve_path_template(path)?);
    let path = match resolve_caller_media_path(run, &path.to_string_lossy(), "project splash image") {
        Ok(path) => path,
        Err(_) if run.engine.screen_editor_attached() && path.starts_with(&project.root) => {
            let jail = crate::native_script_ops::fs::Jail::new(Some(project.root.clone()), vec![], run.jail.max_bytes);
            jail.resolve("project splash image", &path.to_string_lossy(), false)
                .map_err(ShimError::invalid)?
        }
        Err(error) => return Err(error),
    };
    let metadata = std::fs::metadata(&path).map_err(|e| ShimError::invalid(e.to_string()))?;
    let stamp = format!("{}:{:?}:{}", path.display(), metadata.modified().ok(), metadata.len());
    if previous == Some(stamp.as_str()) { return Ok(Value::Null); }
    let pixels = crate::native_script_ops::ops::files_presets::project::splash_pixels(&read_bounded(&path)?)?;
    let encoded = base64::engine::general_purpose::STANDARD.encode(pixels.into_raw());
    Ok(json!({"stamp":stamp, "rgba":encoded}))
}

pub(super) fn dispatch(run: &mut Run<'_>, op: &str, args: &[HostValue]) -> Rna<HostValue> {
    if op=="project_root" {
        let result=if run.policy.confined() { Value::Null } else {json!(run.engine.blender_project().map(|p|&p.root))};
        return Ok(HostValue::from_json(&result));
    }
    let write=matches!(op,"project_set"|"project_entry_set"|"project_new_variable"|"project_new_library"|"project_remove"|"project_move");
    if run.policy.confined() || write && run.policy.rollback {return Err(ShimError::read_only("project settings are unavailable in confined or rollback scripts"));}
    let root=text(args,1)?;
    if !run.engine.blender_project().is_some_and(|p|p.root.to_string_lossy()==root) {
        return Err(ShimError::missing("Blender project is no longer active"));
    }
    if op=="project_new_library" {
        let name=crate::native_script_ops::ops::files_presets::project::create_library(run,&text(args,2)?,&text(args,3)?,&text(args,4)?,&text(args,5)?)?;
        return Ok(HostValue::from(name));
    }
    let key=text(args,2)?;
    if !write {
        let p=run.engine.blender_project().unwrap();
        let result=match op {
            "project_get"=>property(p,&key)?,
            "project_resolve_path"=>json!(p.resolve_path_template(&key)?),
            "project_splash_preview"=>splash_preview(run, p, Some(&key))?,
            "project_entry"=>{
                let name=text(args,3)?;
                let field=entry_field(&key,&text(args,4)?)?;
                let entry=&p.list(&key)[entry_index(p,&key,&name)?];
                match field {
                    "enabled" => json!(p.asset_library_enabled(entry)),
                    "_studio_uuid_valid" => json!(BlenderProject::asset_library_valid(entry)),
                    "use_remote_url" => json!(entry.get("url").is_some()),
                    "_studio_asset_path" => match entry.get("path").and_then(Toml::as_str).filter(|path| !path.is_empty()) {
                        Some(path) => json!(p.root.join(p.resolve_path_template(path)?)),
                        None => json!(""),
                    },
                    _ => match entry.get(field) {
                        Some(value)=>serde_json::to_value(value).map_err(|e|ShimError::value(e.to_string()))?,
                        None=>match field {
                            "type"=>json!("STRING"),"subtype"=>json!("NONE"),"import_method"=>json!("PACK"),
                            "use_relative_path"=>json!(false),_=>json!(""),
                        },
                    },
                }
            }
            _=>return Err(ShimError::missing("unknown project RNA operation")),
        };
        return Ok(HostValue::from_json(&result));
    }
    let p=run.engine.blender_project_mut().unwrap();
    let result=match op {
        "project_set"=>{ set_property(p,&key,&json_arg(args,3)?)?; return Ok(HostValue::Undefined); }
        "project_entry_set"=>{
            let name=text(args,3)?;
            let field=entry_field(&key,&text(args,4)?)?;
            set_entry(p,&key,&name,field,&json_arg(args,5)?)?;
            return Ok(HostValue::Undefined);
        }
        "project_new_variable"=>{
            let kind=text(args,3)?;
            validate_name(p,"variables",&key,"")?;
            let value=variable_default(&kind)?;
            let vars=p.list_mut("variables")?;
            vars.push(Toml::Table(Table::from_iter([("name".into(),Toml::String(key.clone())),("type".into(),Toml::String(kind)),("value".into(),value)])));
            json!(key)
        }
        "project_remove"=>{
            if !matches!(key.as_str(),"variables"|"asset_libraries") { return Err(ShimError::value("invalid project collection")); }
            let index=entry_index(p,&key,&text(args,3)?)?;
            let list=p.list_mut(&key)?;
            let removed = list.remove(index);
            let len=list.len();
            if key == "asset_libraries" && let Some(name) = removed.get("name").and_then(Toml::as_str) {
                p.set_asset_library_enabled(name, true);
            }
            let active=if key=="variables" {&mut p.active_variable} else {&mut p.active_asset_library};
            if let Some(i)=*active {
                *active=if i>index {Some(i-1)} else if i==index {len.checked_sub(1).map(|n|n.min(i))} else {Some(i)};
            }
            return Ok(HostValue::Undefined);
        }
        "project_move"=>{
            let len=p.list("variables").len();
            let index=|at| usize::try_from(required_int(&json_arg(args,at)?)?).ok().filter(|&i|i<len).ok_or_else(||ShimError::range("invalid project variable index"));
            let (from,to)=(index(3)?,index(4)?);
            if from!=to { let list=p.list_mut("variables")?;let v=list.remove(from);list.insert(to,v); }
            if let Some(i)=p.active_variable {
                p.active_variable=Some(if i==from {to} else if from<i && i<=to {i-1} else if to<=i && i<from {i+1} else {i});
            }
            return Ok(HostValue::Undefined);
        }
        _=>return Err(ShimError::missing("unknown project RNA operation")),
    };
    Ok(HostValue::from_json(&result))
}
