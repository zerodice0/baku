use super::*;
use std::{borrow::Cow, collections::BTreeMap, fmt::Write, sync::LazyLock};
use ba_blend::preferences::UserPreferences;

#[derive(serde::Deserialize)]
struct ThemeType(String, String, BTreeMap<String,(String,String)>, Vec<(String,Vec<ThemeType>)>);

static THEME_LAYOUT: LazyLock<Vec<ThemeType>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("theme_schema.json")).expect("generated Blender theme XML layout")
});

fn write_theme_fields(out: &mut String, theme: &ThemeType, user: &UserPreferences, addr: u64, level: usize) -> Rna<()> {
    let ThemeType(tag, path, properties, children) = theme;
    write!(out,"{:level$}<{tag}","").unwrap();
    for (key,(field,kind)) in properties {
        let field = if path.is_empty() { Cow::Borrowed(field.as_str()) } else { Cow::Owned(format!("{path}.{field}")) };
        if let Some(n) = kind.strip_prefix('c') {
            let n: usize = n.parse().unwrap();
            if let Some(bytes) = user.field(addr,&field).and_then(|b|b.get(..n)) {
                write!(out," {key}=\"#").unwrap();
                for c in bytes { write!(out,"{c:02x}").unwrap(); }
                out.push('"');
            }
        } else if let Some(mask) = kind.strip_prefix('b') {
            let mask: i64 = mask.parse().unwrap();
            if let Some(v) = user.int(addr,&field) { write!(out," {key}=\"{}\"",if v&mask!=0 {"TRUE"} else {"FALSE"}).unwrap(); }
        } else if kind=="f" {
            if let Some(v) = user.float(addr,&field).filter(|v|v.is_finite()) { write!(out," {key}=\"{v}\"").unwrap(); }
        } else if kind=="e" && key=="background_type" {
            if let Some(v) = user.int(addr,&field) {
                let label = match v {1=>"LINEAR",2=>"RADIAL",_=>"SINGLE_COLOR"};
                write!(out," {key}=\"{label}\"").unwrap();
            }
        } else if let Some(v) = user.int(addr,&field) { write!(out," {key}=\"{v}\"").unwrap(); }
    }
    out.push_str(">\n");
    for (tag,node) in children {
        writeln!(out,"{:label$}<{tag}>","",label=level+2).unwrap();
        for sub in node { write_theme_fields(out,sub,user,addr,level+4)?; }
        writeln!(out,"{:label$}</{tag}>","",label=level+2).unwrap();
    }
    writeln!(out,"{:level$}</{tag}>","").unwrap();
    Ok(())
}

pub(in crate::native_script_ops) fn apply_theme(engine: &NativeEngine, filepath: &Path, xml: &str) -> Rna<()> {
    use quick_xml::{Reader, events::Event};

    let mut parser = Reader::from_str(xml);
    let mut tags = Vec::<String>::new();
    let mut assignments = Vec::new();
    let mut has_theme = false;
    loop {
        let event = parser.read_event().map_err(io)?;
        match &event {
            Event::Eof => break,
            Event::DocType(_) => return Err(ShimError::value("theme XML cannot declare a DTD")),
            Event::End(_) => { tags.pop(); }
            Event::Start(tag) | Event::Empty(tag) => {
                tags.push(tag.name().as_ref().to_owned());
                if tags.first().is_some_and(|root|root=="bpy") {
                    let ids=&tags[1..];
                    let schema=THEME_LAYOUT.iter().enumerate().find(|(_,row)|ids.first()==Some(&row.0));
                    if let Some((index,mut row))=schema && ids.len()%2==1 {
                        let mut valid=true;
                        for pair in ids[1..].chunks_exact(2) {
                            let found=row.3.iter().find(|(container,_)|*container==pair[0])
                                .and_then(|(_,children)|children.iter().find(|child|child.0==pair[1]));
                            if let Some(next)=found {row=next;} else {valid=false;break;}
                        }
                        if valid {
                            has_theme|=index==0;
                            for attribute in tag.attributes() {
                                let attr=attribute.map_err(io)?;
                                let key=attr.key.as_ref();
                                let Some((field,kind))=row.2.get(key) else {continue;};
                                let data=attr.unescape_value().map_err(io)?.into_owned();
                                let field=if row.1.is_empty(){field.clone()}else{format!("{}.{}",row.1,field)};
                                assignments.push((index,key.to_owned(),field,kind.as_str(),data));
                            }
                        }
                    }
                }
                if matches!(event,Event::Empty(_)) {tags.pop();}
            }
            _ => {}
        }
    }
    if !has_theme || !tags.is_empty() { return Err(ShimError::value("expected a Blender <bpy><Theme> preset")); }
    engine.edit_user_preferences(|u| {
        let root=u.root();
        let theme=u.list(root,"themes").next().ok_or_else(||ShimError::missing("active theme"))?;
        let style=u.list(root,"uistyles").next();
        for (index,key,field,kind,data) in assignments {
            let Some(owner)=(if index==0 {Some(theme)} else {style}) else {continue;};
            if let Some(n)=kind.strip_prefix('c') {
                let n=n.parse::<usize>().map_err(io)?;
                let input=data.strip_prefix('#').filter(|v|v.len()==n*2 && v.is_ascii())
                    .ok_or_else(||ShimError::value(format!("invalid theme color {key}")))?;
                let target=u.field_mut(owner,&field)?;
                if target.len()<n {return Err(ShimError::value(format!("theme color {key} exceeds its field")));}
                for (i,byte) in target[..n].iter_mut().enumerate() {
                    *byte=u8::from_str_radix(&input[2*i..2*i+2],16).map_err(io)?;
                }
            } else if let Some(mask)=kind.strip_prefix('b') {
                let mask=mask.parse::<i64>().map_err(io)?;
                let flags=u.int(owner,&field).unwrap_or(0);
                let value=match data.as_str() {"TRUE"|"True"|"1"=>true,"FALSE"|"False"|"0"=>false,_=>return Err(ShimError::value("invalid theme boolean"))};
                u.set_int(owner,&field,if value {flags|mask}else{flags&!mask})?;
            } else if kind=="f" {
                let v=data.parse::<f32>().map_err(io)?;
                if !v.is_finite() {return Err(ShimError::value("non-finite theme value"));}
                u.set_float(owner,&field,v)?;
            } else if kind=="e" && key=="background_type" {
                let value=match data.as_str() {"SINGLE_COLOR"=>0,"LINEAR"=>1,"RADIAL"=>2,_=>return Err(ShimError::value("invalid theme background type"))};
                u.set_int(owner,&field,value)?;
            } else {
                u.set_int(owner,&field,data.parse().map_err(io)?)?;
            }
        }
        u.set_text(theme,"filepath",&filepath.to_string_lossy())?;
        Ok(())
    })
}

pub(super) fn keyconfig<const REMOVE: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = string(k,"name","")?;
    let active = flag(k,"remove_active",REMOVE)?;
    let removing = active || flag(k,"remove_name",false)?;
    if removing {
        let current=run.engine.with_user_preferences(|u|Ok(super::keyconfig::active_name(u).to_owned()))?;
        let target=if active {current.clone()} else {presets::filename(name)};
        if target=="Blender" || target.is_empty() { return Ok(CANCELLED); }
        if t.invoked() && REMOVE {
            session::queue(run,"CONFIRM","wm.keyconfig_preset_remove","Remove Key Configuration?","confirm","",k);
            return Ok(INTERFACE);
        }
        let status = presets::remove_exact(run,"keyconfig",&target)?;
        if status == FINISHED && target==current {
            run.engine.edit_user_preference(|u| { u.set_text(u.root(),"keyconfigstr","Blender")?; Ok(()) })?;
        }
        return Ok(status);
    }
    if t.invoked() && name.is_empty() { return Ok(INTERFACE); }
    if name.trim().is_empty() { return Ok(FINISHED); }
    let resolved;
    let rows=if let Some(rows)=t.member_value("keyconfig_data") {
        rows.as_array().ok_or_else(||ShimError::value("keyconfig_data expects an array"))?
    } else {
        resolved=super::keyconfig::export(run.engine)?;
        &resolved
    };
    let body=keyconfig_script(rows)?;
    let name = presets::filename(name);
    let status = presets::save(run,"keyconfig",&name,&body)?;
    if status == FINISHED {
        run.engine.edit_user_preference(|u| { u.set_text(u.root(),"keyconfigstr",&name)?; Ok(()) })?;
    }
    Ok(status)
}

pub(in crate::native_script_ops) fn keyconfig_script(rows:&[Value]) -> Rna<String> {
    let mut body = String::from("keyconfig_version = (5, 3, 0)\nkeyconfig_data = [\n");
    for row in rows {
        let row = row.as_array().filter(|r| r.len()==3).ok_or_else(||ShimError::value("a keymap expects a name, context and item map"))?;
        body.push_str("    (");
        for (i,v) in row.iter().enumerate() {
            if i != 0 { body.push_str(", "); }
            presets::literal(v,&mut body);
        }
        body.push_str("),\n");
    }
    body.push_str("]\n\nif __name__ == '__main__':\n    from os.path import basename, splitext\n    from bl_keymap_utils.io import keyconfig_import_from_data\n    keyconfig_import_from_data(splitext(basename(__file__))[0], keyconfig_data, keyconfig_version=keyconfig_version)\n");
    Ok(body)
}

pub(super) fn theme<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = string(k,"name","")?;
    let active = flag(k,"remove_active",MODE != 0)?;
    let removing = MODE == 1 || (MODE == 0 && (active || flag(k,"remove_name",false)?));
    if MODE == 0 && !removing && name.trim().is_empty() { return Ok(if t.invoked() { INTERFACE } else { FINISHED }); }
    let current = run.engine.with_user_preferences(|u| {
        Ok(u.list(u.root(),"themes").next().and_then(|theme|u.text(theme,"filepath"))
            .and_then(|p|Path::new(p).file_stem()).and_then(|n|n.to_str()).map(str::to_owned))
    })?;
    let filename = if MODE == 2 || removing && active { current.clone().unwrap_or_default() } else { presets::filename(name) };
    if filename.is_empty() { return Ok(CANCELLED); }
    let base = session::scripts()?.join("presets/interface_theme");
    let leaf=format!("{}.xml",child(&filename)?);
    if !removing && MODE==0 && presets::search_preset(run.engine,"interface_theme",&leaf)?.is_some() {return Ok(CANCELLED);}
    let path = base.join(leaf);
    if removing || MODE == 2 {
        if !fs::symlink_metadata(&path).is_ok_and(|m| m.file_type().is_file()) { return Ok(CANCELLED); }
        if t.invoked() && MODE != 0 { return Ok(INTERFACE); }
    }
    if removing {
        fs::remove_file(&path).map_err(io)?;
        if current.as_deref() == Some(&filename) { run.engine.reset_user_theme()?; }
        return Ok(FINISHED);
    }
    let body = if let Some(value) = t.member_value("theme") {
        let mut body = String::from("<bpy>\n");
        xml_node(&mut body,"Theme",value.get("Theme").unwrap_or(value),1)?;
        xml_node(&mut body,"ThemeStyle",value.get("ThemeStyle").unwrap_or(&Value::Null),1)?;
        body.push_str("</bpy>\n");
        body
    } else {
        run.engine.with_user_preferences(|u| {
            let theme = u.list(u.root(),"themes").next().ok_or_else(||ShimError::missing("active theme"))?;
            let mut xml = String::from("<bpy>\n");
            write_theme_fields(&mut xml,&THEME_LAYOUT[0],u,theme,2)?;
            if let Some(style) = u.list(u.root(),"uistyles").next() {
                write_theme_fields(&mut xml,&THEME_LAYOUT[1],u,style,2)?;
            } else { xml.push_str("  <ThemeStyle></ThemeStyle>\n"); }
            xml.push_str("</bpy>\n");
            Ok(xml)
        })?
    };
    if MODE == 2 { write_user(&path,body.as_bytes())?; }
    else if !create_user(&path,body.as_bytes())? { return Ok(CANCELLED); }
    run.engine.edit_user_preference(|u| {
        let theme = u.list(u.root(),"themes").next().ok_or_else(||ShimError::missing("active theme"))?;
        u.set_text(theme,"filepath",&path.to_string_lossy())?;
        Ok(())
    })?;
    run.files.push(path.to_string_lossy().into_owned());
    Ok(FINISHED)
}

fn xml_name(name: &str) -> Rna<()> {
    if name.chars().next().is_some_and(|c| c.is_ascii_alphabetic() || c == '_') && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_') { Ok(()) }
    else { Err(ShimError::value(format!("invalid theme field {name:?}"))) }
}

fn xml_value(out: &mut String,text:&str) -> Rna<()> {
    for c in text.chars() {
        match c {
            '"' => out.push_str("&quot;"), '\'' => out.push_str("&apos;"), '&' => out.push_str("&amp;"),
            '<' => out.push_str("&lt;"), '>' => out.push_str("&gt;"),
            '\n' => out.push_str("&#10;"), '\r' => out.push_str("&#13;"), '\t' => out.push_str("&#9;"),
            c if c.is_control() => return Err(ShimError::value("invalid XML character")),
            c => out.push(c),
        }
    }
    Ok(())
}

fn xml_node(out: &mut String, tag: &str, value: &Value, depth: usize) -> Rna<()> {
    use std::fmt::Write;
    xml_name(tag)?;
    let indent = depth*2;
    write!(out,"{:indent$}<{tag}","").unwrap();
    let Some(fields) = value.as_object() else { writeln!(out,"></{tag}>").unwrap(); return Ok(()); };
    for (key,v) in fields.iter().filter(|(_,v)| !v.is_object() && !v.is_null()) {
        xml_name(key)?;
        write!(out," {key}=\"").unwrap();
        match v {
            Value::String(s) => xml_value(out,s)?,
            Value::Array(list) => for (i,x) in list.iter().enumerate() { if i>0 { out.push(' '); } xml_value(out,&x.to_string())?; },
            v => xml_value(out,&v.to_string())?,
        }
        out.push('"');
    }
    out.push_str(">\n");
    for (key,v) in fields.iter().filter(|(_,v)| v.is_object()) {
        let map = v.as_object().unwrap();
        let ty = map.get("rna_type").and_then(Value::as_str).ok_or_else(|| ShimError::value(format!("theme field {key:?} requires rna_type")))?;
        xml_name(key)?;
        writeln!(out,"{:n$}<{key}>","",n=indent+2).unwrap();
        let mut values = map.clone();
        values.remove("rna_type");
        xml_node(out,ty,&Value::Object(values),depth+2)?;
        writeln!(out,"{:n$}</{key}>","",n=indent+2).unwrap();
    }
    writeln!(out,"{:indent$}</{tag}>","").unwrap();
    Ok(())
}
