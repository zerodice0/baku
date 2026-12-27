use super::*;
use ba_core::dom::{BlenderProject, ProjectTable as Table, ProjectValue as Toml, encode_project_table, parse_project_table};
use std::path::Path;

pub(super) fn active(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.blender_project().is_some() }
pub(super) fn inactive(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.blender_project().is_none() }
pub(super) fn library(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.blender_project().is_some_and(|p| !p.list("asset_libraries").is_empty()) }
pub(super) fn variable(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.blender_project().is_some_and(|p| p.active_variable.is_some_and(|i| i < p.list("variables").len())) }
pub(super) fn artwork(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.blender_project().and_then(|p| p.table.get("splash_image")).and_then(Toml::as_str).is_some_and(|s| !s.is_empty()) }

fn current(e: &mut NativeEngine) -> Rna<&mut BlenderProject> {
    e.blender_project_mut().ok_or_else(|| ShimError::missing("Blender project"))
}

fn persist(run: &mut Run<'_>) -> Rna<()> {
    let project = run.engine.blender_project().ok_or_else(|| ShimError::missing("Blender project"))?;
    let text = encode_project_table(&project.table)?;
    let path = project.path();
    checked_path(run,"write",&path.to_string_lossy(),true)?;
    write_user(&path,text.as_bytes())?;
    current(run.engine)?.dirty = false;
    Ok(())
}

fn autosave(run: &mut Run<'_>) -> Rna<()> {
    if run.engine.blender_project().is_some_and(|p| p.dirty) { persist(run)?; }
    Ok(())
}

pub(super) fn save(run: &mut Run<'_>, _: &Kw, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    persist(run)?;
    Ok(FINISHED)
}

pub(super) fn new(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let path = run.engine.file_path();
    let directory = string(k,"directory","")?;
    if t.invoked() {
        if !run.engine.screen_editor_attached() { return Ok(CANCELLED); }
        if directory.is_empty() {
            session::queue(run,"FILE_SELECTOR","project.new","Create Project","directory",
                k.get("existing_directory").and_then(Value::as_str).or_else(||Path::new(&path).parent().and_then(Path::to_str)).unwrap_or(""),k);
            return Ok(MODAL);
        }
        return Ok(session::confirm(run,"project.new","Create Project?",k));
    }
    let selected = if directory.is_empty() {
        k.get("existing_directory").and_then(Value::as_str).or_else(|| Path::new(&path).parent().and_then(Path::to_str)).unwrap_or("")
    } else { directory };
    if selected.is_empty() { return Ok(CANCELLED); }
    let root = checked_path(run,"mkdir",selected,true)?;
    if BlenderProject::find_root(&root).is_some() { return Ok(CANCELLED); }
    let name = string(k,"name",root.file_name().and_then(|s| s.to_str()).unwrap_or("Untitled Project"))?.trim().to_owned();
    if name.is_empty() { return Ok(CANCELLED); }
    let project = BlenderProject::new(root,&name);
    run.engine.set_blender_project(Some(project));
    if let Err(e) = persist(run) { run.engine.set_blender_project(None); return Err(e); }
    remember(run.engine)?;
    Ok(FINISHED)
}

pub(super) fn open(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let directory = string(k,"directory","")?;
    if !flag(k,"skip_save_check",false)?
        && let Some(status)=session::transition(run,k,t,w,"project.open","Save Changes Before Opening a Project?",k)?
    {return Ok(status);}
    if directory.is_empty() {
        if !t.invoked() && !k.contains_key("save_action") {return Ok(CANCELLED);}
        let mut properties=k.clone();
        properties.remove("save_action");
        session::queue(run,"FILE_SELECTOR","project.open","Open Project","directory","",&properties);
        return Ok(MODAL);
    }
    let path = checked_path(run,"list",directory,false)?;
    let Some(root) = BlenderProject::find_root(&path) else { return Ok(CANCELLED); };
    let config = root.join(".blender_project/project.toml");
    let config = checked_path(run,"read",&config.to_string_lossy(),false)?;
    let content = read_optional(&config)?;
    let project = BlenderProject::read(root.to_owned(),&content)?;
    autosave(run)?;
    let status = session::home::<false>(run,&Map::new(),&Targets::default(),w)?;
    if status == FINISHED { run.engine.set_blender_project(Some(project)); remember(run.engine)?; }
    Ok(status)
}

pub(super) fn close(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if !flag(k,"skip_save_check",false)?
        && let Some(status)=session::transition(run,k,t,w,"project.close","Save Changes Before Closing the Project?",k)?
    {return Ok(status);}
    autosave(run)?;
    let status = session::home::<false>(run,&Map::new(),&Targets::default(),w)?;
    if status == FINISHED { run.engine.set_blender_project(None); }
    Ok(status)
}

fn relative(root: &Path, path: &Path) -> String {
    let escape = |s: &str| s.replace('{',"{{").replace('}',"}}");
    match path.strip_prefix(root) {
        Ok(rel) if rel.as_os_str().is_empty() => "{project_root}".into(),
        Ok(rel) => format!("{{project_root}}/{}",escape(&rel.to_string_lossy().replace(std::path::MAIN_SEPARATOR,"/"))),
        Err(_) => escape(&path.to_string_lossy()),
    }
}

fn new_uuid() -> Rna<String> {
    let mut b = [0u8;16];
    getrandom::fill(&mut b).map_err(io)?;
    b[6] = 0x40 | (b[6]&0x0f);
    b[8] = 0x80 | (b[8]&0x3f);
    let mut out = String::with_capacity(36);
    use std::fmt::Write;
    for (i, x) in b.into_iter().enumerate() {
        if matches!(i,4|6|8|10) { out.push('-'); }
        write!(out,"{x:02x}").unwrap();
    }
    Ok(out)
}

pub(super) fn add_library(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind = choice(k,"type","LOCAL",&["LOCAL","REMOTE"])?;
    let directory = string(k,"directory","")?;
    if t.invoked() {
        if kind=="LOCAL" && directory.is_empty() {
            session::queue(run,"FILE_SELECTOR","project.asset_library_add","Add Project Asset Library","directory","",k);
            return Ok(MODAL);
        }
        return Ok(session::confirm(run,"project.asset_library_add","Add Project Asset Library?",k));
    }
    let remote = if kind == "REMOTE" { string(k,"remote_url","")? } else { "" };
    if kind=="REMOTE" && remote.is_empty() { return Ok(CANCELLED); }
    create_library(run,string(k,"name","")?,directory,"",remote)?;
    Ok(FINISHED)
}

pub(in crate::native_script_ops) fn create_library(run: &mut Run<'_>, name: &str, directory: &str, uuid: &str, remote: &str) -> Rna<String> {
    let mut item = Table::new();
    item.insert("import_method".into(),Toml::String("PACK".into()));
    // Blender's project format stores even an invalid UUID verbatim here.
    // A malformed UUID disables the library without losing the original input.
    item.insert("uuid".into(),Toml::String(if uuid.is_empty() {new_uuid()?} else {uuid.to_owned()}));
    let base = if remote.is_empty() {
        let path = checked_path(run,"list",directory,false)?;
        let project = current(run.engine)?;
        item.insert("path".into(),Toml::String(relative(&project.root,&path)));
        item.insert("use_relative_path".into(),Toml::Boolean(true));
        path.file_name().and_then(|x| x.to_str()).unwrap_or("Asset Library").to_owned()
    } else {
        item.insert("url".into(),Toml::String(remote.into()));
        remote.rsplit('/').find(|s| !s.is_empty()).unwrap_or("Asset Library").to_owned()
    };
    let project = current(run.engine)?;
    let name = unique(project.list("asset_libraries"),if name.is_empty() { &base } else { name });
    item.insert("name".into(),Toml::String(name.clone()));
    let list = project.list_mut("asset_libraries")?;
    let index = list.len();
    list.push(Toml::Table(item));
    project.active_asset_library = Some(index);
    Ok(name)
}

pub(super) fn remove_library(run: &mut Run<'_>, k: &Kw, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let index = integer(k,"index",0)?.max(0) as usize;
    let project = current(run.engine)?;
    if index >= project.list("asset_libraries").len() { return Ok(CANCELLED); }
    let list = project.list_mut("asset_libraries")?;
    let removed = list.remove(index);
    let len = list.len();
    if let Some(name) = removed.get("name").and_then(Toml::as_str) {
        project.set_asset_library_enabled(name, true);
    }
    if let Some(active) = project.active_asset_library {
        project.active_asset_library = len.checked_sub(1).map(|last| active.saturating_sub(usize::from(active > index)).min(last));
    }
    Ok(FINISHED)
}

fn unique(items: &[Toml], name: &str) -> String {
    let exists = |name: &str| items.iter().any(|entry| entry.get("name").and_then(Toml::as_str) == Some(name));
    if !exists(name) { return name.to_owned(); }
    (1..).map(|n| format!("{name}.{n:03}")).find(|s| !exists(s)).unwrap()
}

pub(super) fn variables<const MODE: u8>(run: &mut Run<'_>, k: &Kw, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let project = current(run.engine)?;
    let list = project.list("variables");
    if MODE == 0 {
        let ty = choice(k,"variable_type","STRING",&["STRING","FILEPATH","INTEGER","FLOAT"])?;
        let (name,kind,value,subtype) = match ty {
            "INTEGER" => ("integer_variable","INTEGER",Toml::Integer(0),None),
            "FLOAT" => ("float_variable","FLOAT",Toml::Float(0.),None),
            "FILEPATH" => ("filepath_variable","STRING",Toml::String(String::new()),Some("FILEPATH")),
            _ => ("string_variable","STRING",Toml::String(String::new()),Some("NONE")),
        };
        let at = list.len();
        let mut entry = Table::from_iter([("name".into(),Toml::String(unique(list,name))),("type".into(),Toml::String(kind.into())),("value".into(),value)]);
        if let Some(subtype) = subtype { entry.insert("subtype".into(),Toml::String(subtype.into())); }
        project.list_mut("variables")?.push(Toml::Table(entry));
        project.active_variable = Some(at);
    } else {
        let Some(i) = project.active_variable.filter(|&i| i < list.len()) else { return Ok(CANCELLED); };
        if MODE == 1 {
            let list = project.list_mut("variables")?;
            list.remove(i);
            project.active_variable = list.len().checked_sub(1).map(|last| i.min(last));
        } else {
            let up = choice(k,"direction","UP",&["UP","DOWN"])? == "UP";
            let dest = if up { i.saturating_sub(1) } else { (i+1).min(list.len()-1) };
            if i != dest { project.list_mut("variables")?.swap(i,dest); project.active_variable = Some(dest); }
        }
    }
    Ok(FINISHED)
}

pub(in crate::native_script_ops) fn splash_pixels(bytes: &[u8]) -> Rna<image::RgbaImage> {
    let im = image::ImageReader::new(std::io::Cursor::new(bytes))
        .with_guessed_format().map_err(io)?.decode().map_err(io)?.into_rgba8();
    let (w,h) = im.dimensions();
    let cw = w.min(h.saturating_mul(2));
    let ch = h.min(w / 2).max(1);
    let view = image::imageops::crop_imm(&im, (w-cw)/2, (h-ch)/2, cw, ch);
    Ok(image::imageops::resize(&*view, 1000, 500, image::imageops::FilterType::Triangle))
}

pub(super) fn splash<const CLEAR: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if CLEAR { current(run.engine)?.set_string("splash_image",""); return Ok(FINISHED); }
    if t.invoked() {
        session::queue(run,"FILE_SELECTOR","project.splash_image_create","Choose Project Splash Image","open","",k);
        return Ok(MODAL);
    }
    let input = string(k,"filepath","")?;
    if input.is_empty() { return Ok(CANCELLED); }
    let src = checked_path(run,"read",input,false)?;
    let root = current(run.engine)?.root.clone();
    let dest = root.join(".blender_project/splash.jpg");
    let dest = if run.engine.screen_editor_attached() && !run.policy.confined() {
        // The chooser grants access to the source directory. The fixed destination
        // is instead part of the active project the user opened.
        let jail = crate::native_script_ops::fs::Jail::new(Some(root.clone()), vec![], run.jail.max_bytes);
        let name = dest.to_string_lossy();
        let resolved = jail.resolve("write", &name, true).map_err(io)?;
        crate::native_script_ops::fs::refuse_protected_write("write", &name, &resolved, &root)
            .map_err(|e| io(e.message))?;
        resolved
    } else {
        checked_path(run,"write",&dest.to_string_lossy(),true)?
    };
    if src != dest {
        let bytes = crate::native_script_ops::rna::apidata::read_bounded(&src)?;
        let sized = image::DynamicImage::ImageRgba8(splash_pixels(&bytes)?).into_rgb8();
        let mut bytes = Vec::new();
        image::codecs::jpeg::JpegEncoder::new_with_quality(&mut bytes,95).encode_image(&sized).map_err(io)?;
        write_user(&dest,&bytes)?;
    }
    current(run.engine)?.set_string("splash_image",&relative(&root,&dest));
    Ok(FINISHED)
}

fn recents(edit: impl FnOnce(&mut Vec<Toml>)) -> Rna<()> {
    let path = session::config()?.join("recents.toml");
    let prev = read_optional(&path)?;
    let mut table = parse_project_table(&prev)?;
    let project = table.entry("project").or_insert_with(|| Toml::Table(Table::new())).as_table_mut().ok_or_else(|| ShimError::value("invalid recent project list"))?;
    let list = project.entry("recent").or_insert_with(|| Toml::Array(Vec::new())).as_array_mut().ok_or_else(|| ShimError::value("invalid recent project list"))?;
    edit(list);
    let updated = encode_project_table(&table)?;
    if updated != prev { write_user(&path,updated.as_bytes())?; }
    Ok(())
}

fn remember(e: &NativeEngine) -> Rna<()> {
    let Some(project) = e.blender_project() else { return Ok(()); };
    let path = project.root.to_string_lossy();
    recents(|list| {
        list.retain(|entry| entry.get("path").and_then(Toml::as_str) != Some(&path));
        list.insert(0,Toml::Table(Table::from_iter([("path".into(),Toml::String(path.into_owned())),("name".into(),Toml::String(project.name().into()))])));
        list.truncate(10);
    })
}

pub(super) fn clear_recent(_: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok(INTERFACE); }
    let missing = choice(k,"remove","ALL",&["ALL","MISSING"])? == "MISSING";
    recents(|list| if missing { list.retain(|entry| entry.get("path").and_then(Toml::as_str).is_some_and(|p| Path::new(p).join(".blender_project").is_dir())); } else { list.clear(); })?;
    Ok(FINISHED)
}
