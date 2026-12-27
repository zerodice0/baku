use super::{extension_packages as pk, extensions, preference::check_host_preferences, *};
use super::super::files_presets::{builtin, keyconfig, keyconfig_literal, ui_presets};
use std::{collections::BTreeMap, fs, io::{self, Read, Write}, path::{Path, PathBuf}};

type Kw = Map<String, Value>;
type Status = Rna<&'static str>;

fn home()->PathBuf {ba_protocol::platform::config_dir()}
fn scripts()->PathBuf {home().join("scripts")}

fn leaf(name:&str)->Rna<&str> {
    if !name.is_empty() && !name.contains(['\\',':','\0']) && Path::new(name).file_name().and_then(|n|n.to_str())==Some(name) { Ok(name) }
    else {Err(ShimError::value(format!("invalid resource name {name:?}")))}
}

fn input(run:&Run<'_>,op:&str,raw:&str)->Rna<PathBuf> {
    run.jail.resolve(op,raw,false).map_err(ShimError::value)
}
fn regular_text(path:&Path)->Rna<String> {
    let mut text=String::new();pk::read_regular(path)?.read_to_string(&mut text)?;Ok(text)
}

fn save(path:&Path,overwrite:bool,write:impl FnOnce(&mut fs::File)->Rna<()>)->Rna<bool> {
    let dir=path.parent().ok_or_else(||ShimError::value("file has no parent directory"))?;
    fs::create_dir_all(dir)?;
    let mut tmp=tempfile::NamedTempFile::new_in(dir)?;
    write(tmp.as_file_mut())?;
    if overwrite {tmp.persist(path).map_err(|e|e.error)?;}
    else {
        match tmp.persist_noclobber(path) {
            Ok(_)=>(),
            Err(e) if e.error.kind()==io::ErrorKind::AlreadyExists=>return Ok(false),
            Err(e)=>return Err(e.error.into()),
        }
    }
    Ok(true)
}

fn picker(run:&mut Run<'_>,op:&'static str,title:&'static str,mode:&'static str,k:&Kw)->Status {
    if run.engine.screen_editor_attached() {
        run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest {
            kind:if mode=="confirm" {"CONFIRM"} else {"FILE_SELECTOR"},operator:op,title,mode,filepath:arg(k,"filepath","")?.into(),properties:k.clone(),
        });
    }
    Ok("RUNNING_MODAL")
}

fn addon_roots(engine:&NativeEngine)->Rna<Vec<(String,PathBuf)>> {
    let mut paths=engine.with_user_preferences(|u|Ok(u.list(u.root(),"script_directories").filter_map(|row| {
        let dir=u.text(row,"dir_path").filter(|s|!s.is_empty())?;
        Some((u.text(row,"name")?.to_owned(),Path::new(dir).join("addons")))
    }).collect::<Vec<_>>()))?;
    paths.insert(0,("DEFAULT".into(),scripts().join("addons")));
    Ok(paths)
}

fn stage_entries(stage:&Path,dir:&Path,overwrite:bool,entries:&[String])->Rna<bool> {
    let mut existing=Vec::new();
    let backup=tempfile::tempdir_in(dir)?;
    for item in entries {
        match fs::symlink_metadata(dir.join(item)) {
            Ok(meta) if meta.is_dir() || meta.is_file()=> {
                if !overwrite {return Ok(false);}
                existing.push(item);
            }
            Ok(_)=>return Err(ShimError::value("resource destination is not a regular file or directory")),
            Err(e) if e.kind()==io::ErrorKind::NotFound=>(),
            Err(e)=>return Err(e.into()),
        }
    }
    let mut displaced=Vec::new();
    let mut published=Vec::new();
    let result=(||->Rna<()> {
        for item in existing {fs::rename(dir.join(item),backup.path().join(item))?;displaced.push(item);}
        for item in entries {fs::rename(stage.join(item),dir.join(item))?;published.push(item);}
        Ok(())
    })();
    if let Err(error)=result {
        for item in published.into_iter().rev() {fs::rename(dir.join(item),stage.join(item))?;}
        for item in displaced.into_iter().rev() {fs::rename(backup.path().join(item),dir.join(item))?;}
        return Err(error);
    }
    Ok(true)
}

pub(super) fn install_addon(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    if t.invoked() && arg(k,"filepath","")?.is_empty() {return picker(run,"preferences.addon_install","Install Add-on","open",k);}
    install_archive::<false>(run,k,t,reports)
}

pub(super) fn install_archive<const TEMPLATE:bool>(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    let raw=arg(k,"filepath","")?;
    if raw.is_empty() {return if t.invoked() && TEMPLATE {picker(run,"preferences.app_template_install","Install Template","open",k)} else {Ok(CANCELLED)};}
    let source=input(run,"preferences.install",raw)?;
    let roots=addon_roots(run.engine)?;
    let dir=if TEMPLATE {scripts().join("startup/bl_app_templates_user")} else {
        let name=arg(k,"target","DEFAULT")?;
        let Some((_,dir))=roots.iter().find(|(id,_)|id==name) else {return Ok(CANCELLED);};
        if source.parent().and_then(|p|p.canonicalize().ok()).is_some_and(|p|roots.iter().any(|(_,root)|root.canonicalize().ok().as_ref()==Some(&p))) {
            return Err(ShimError::value("source is already in an add-on search path"));
        }
        dir.clone()
    };
    fs::create_dir_all(&dir)?;
    if !fs::symlink_metadata(&dir)?.is_dir() {return Err(ShimError::value("installation directory is not a regular directory"));}
    let stage=tempfile::tempdir_in(&dir)?;
    let mut modules=Vec::new();
    let mut entries=Vec::new();
    if source.extension().is_some_and(|e|e.eq_ignore_ascii_case("zip")) {
        if pk::unpack(pk::read_regular(&source)?,stage.path())?.is_some() {
            return Err(ShimError::value("install Blender extension packages into an extension repository"));
        }
        for entry in fs::read_dir(stage.path())? {
            let entry=entry?;
            let leaf=entry.file_name().to_string_lossy().into_owned();
            if !TEMPLATE && leaf=="__init__.py" { return Err(ShimError::value("an add-on's __init__.py must be inside its package directory")); }
            if !TEMPLATE {
                let name=if entry.file_type()?.is_dir() && entry.path().join("__init__.py").is_file() {Some(leaf.as_str())}
                    else {leaf.strip_suffix(".py")};
                if let Some(name)=name.filter(|s|pk::identifier(s) && !s.starts_with('_')) {modules.push(name.to_owned());}
            }
            if !leaf.starts_with('.') {entries.push(leaf);}
        }
    } else if !TEMPLATE && source.extension().is_some_and(|e|e.eq_ignore_ascii_case("py")) {
        let name=source.file_stem().and_then(|s|s.to_str()).filter(|s|pk::identifier(s) && !s.starts_with('_')).ok_or_else(||ShimError::value("invalid add-on module name"))?;
        let file=source.file_name().unwrap().to_string_lossy().into_owned();
        let mut dst=fs::File::create(stage.path().join(&file))?;
        io::copy(&mut pk::read_regular(&source)?,&mut dst)?;
        modules.push(name.into());entries.push(file);
    } else {return Ok(CANCELLED);}
    if entries.is_empty() || !TEMPLATE && modules.is_empty() {return Ok(CANCELLED);}
    entries.sort();modules.sort();
    if !stage_entries(stage.path(),&dir,flag(k,"overwrite",true)?,&entries)? {return Ok(CANCELLED);}
    if !TEMPLATE {
        if flag(k,"enable_on_install",false)? {
            for name in &modules {extensions::addon_preference(run.engine,name,true)?;}
        }
        if let Some(first)=modules.first() {run.engine.preferences_interface(|ui|ui.addon_search=first.clone());}
    }
    reports.push(format!("Installed {}",entries.join(", ")));
    Ok(FINISHED)
}

pub(super) fn remove_addon(run:&mut Run<'_>,k:&Kw,t:&Targets,_:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    let name=arg(k,"module","")?;
    if !pk::identifier(name) {return Ok(CANCELLED);}
    let mut found=None;
    for (_,dir) in addon_roots(run.engine)? {
        let file=dir.join(format!("{name}.py"));
        let package=dir.join(name);
        if fs::symlink_metadata(&file).is_ok_and(|m|m.is_file()) {found=Some(file);break;}
        if fs::symlink_metadata(&package).is_ok_and(|m|m.is_dir()) && package.join("__init__.py").is_file() {found=Some(package);break;}
    }
    let Some(path)=found else {return Ok(CANCELLED);};
    if t.invoked() {return picker(run,"preferences.addon_remove","Remove Add-on","confirm",k);}
    let owner=path.parent().unwrap();
    let bin=tempfile::tempdir_in(owner)?;
    let staged=bin.path().join(path.file_name().unwrap());
    fs::rename(&path,&staged)?;
    if let Err(e)=extensions::addon_preference(run.engine,name,false) {fs::rename(staged,path)?;return Err(e);}
    bin.close()?;
    Ok(FINISHED)
}

pub(super) fn apply_theme(engine:&NativeEngine,path:&Path)->Rna<()> {
    ui_presets::apply_theme(engine,path,&regular_text(path)?)
}

pub(super) fn install_theme(run:&mut Run<'_>,k:&Kw,t:&Targets,_:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    let raw=arg(k,"filepath","")?;
    if raw.is_empty() {return if t.invoked(){picker(run,"preferences.theme_install","Install Theme","open",k)}else{Ok(CANCELLED)};}
    let source=input(run,"preferences.theme_install",raw)?;
    let file=source.file_name().and_then(|v|v.to_str()).ok_or_else(||ShimError::value("invalid theme file name"))?;
    let target=scripts().join("presets/interface_theme").join(leaf(file)?);
    let content=regular_text(&source)?;
    let overwrite=flag(k,"overwrite",true)?;
    if target.exists() && !overwrite {return Ok(CANCELLED);}
    if !save(&target,overwrite,|out|{out.write_all(content.as_bytes())?;Ok(())})? {return Ok(CANCELLED);}
    ui_presets::apply_theme(run.engine,&target,&content)?;
    Ok(FINISHED)
}

fn prefs_space(e:&NativeEngine,t:&Targets)->Option<Handle> {
    if let Some(h)=t.member("space_data").filter(|&h|e.value(h).is_ok_and(|v|v.ty()=="SpaceUserPref")) {return Some(h);}
    t.area_space(e).map(|(_,space)|space).filter(|&space|e.value(space).is_ok_and(|v|v.ty()=="SpaceUserPref"))
}

pub(super) fn filter_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {prefs_space(e,t).is_some()}

pub(super) fn filter<const FOCUS:bool>(run:&mut Run<'_>,_:&Kw,t:&Targets,_:&mut Vec<String>)->Status {
    let Some(space)=prefs_space(run.engine,t) else {return Ok(CANCELLED);};
    run.engine.preferences_interface(|ui|if FOCUS {ui.focused_filter=Some(space.token())} else {ui.search_filters.remove(&space.token());});
    if FOCUS && run.engine.screen_editor_attached() {
        use ba_core::dom::screen_session::{ScreenEditorOptions,ScreenEditorRequest,ScreenEditorRequestKind};
        run.engine.request_screen_editor(ScreenEditorRequest{kind:ScreenEditorRequestKind::Search,name:"preferences.start_filter".into(),position:None,area:t.area,options:ScreenEditorOptions::Search{initial_query:String::new()}});
    }
    Ok(FINISHED)
}

fn previous() -> Option<PathBuf> {
    let root=std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
        .or_else(||std::env::var_os("HOME").map(|p|PathBuf::from(p).join(".config")))?.join("blender");
    (0..3).rev().map(|n|root.join(format!("5.{n}"))).chain((0..=10).rev().map(|n|root.join(format!("4.{n}"))))
        .find(|path|path.join("config/userpref.blend").is_file())
}

pub(super) fn previous_poll(_: &NativeEngine,_:&Targets,_:&str)->bool { !home().join("userpref.blend").exists() && previous().is_some() }

fn copy_previous_tree(from:&Path,to:&Path) -> Rna<()> {
    if !from.is_dir() {return Ok(());}
    if fs::symlink_metadata(to).is_ok_and(|m|!m.is_dir()) {return Err(ShimError::value("preference destination is not a directory"));}
    for entry in fs::read_dir(from)? {
        let entry=entry?;
        let target=to.join(entry.file_name());
        if entry.file_type()?.is_dir() {copy_previous_tree(&entry.path(),&target)?;}
        else if entry.file_type()?.is_file() {
            let source=entry.path();
            save(&target,false,|out|{io::copy(&mut pk::read_regular(&source)?,out)?;Ok(())})?;
        }
    }
    Ok(())
}

pub(super) fn copy_previous(run:&mut Run<'_>,_:&Kw,_:&Targets,_:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    let Some(previous)=previous().filter(|_|!home().join("userpref.blend").exists()) else {return Ok(CANCELLED);};
    let target=home();
    for entry in ["scripts","datafiles","extensions"] {copy_previous_tree(&previous.join(entry),&target.join(entry))?;}
    copy_previous_tree(&previous.join("config"),&target)?;
    run.engine.load_user_preferences(false)?;
    if let Ok(recent)=regular_text(&target.join("recent-files.txt")) {
        run.engine.set_recent_blend_files(recent.lines().filter(|s|!s.is_empty()).map(str::to_owned).collect());
    }
    if run.engine.file_path().is_empty() && !run.engine.is_dirty() && target.join("startup.blend").is_file() {
        run.engine.replace_bytes(fs::read(target.join("startup.blend"))?)?;
    }
    Ok(FINISHED)
}

fn keyconfig_name(path:&Path)->Rna<&str> {
    let name=path.file_stem().and_then(|s|s.to_str()).ok_or_else(||ShimError::value("invalid key configuration name"))?;
    leaf(name)
}
fn set_keyconfig(engine:&NativeEngine,name:&str)->Rna<()> {
    engine.edit_user_preference(|u|{u.set_text(u.root(),"keyconfigstr",name)?;Ok(())})
}

pub(super) fn keyconfig_remove_poll(e:&NativeEngine,_:&Targets,_:&str)->bool {
    keyconfig::read(e,"active").ok().and_then(|v|v.as_str().map(str::to_owned))
        .is_some_and(|name|leaf(&name).is_ok() && scripts().join("presets/keyconfig").join(format!("{name}.py")).is_file())
}

pub(super) fn keyconfigs<const MODE:u8>(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    if MODE==4 {
        for map in keyconfig::read(run.engine,"default")?.as_array().unwrap() {
            let Some(items)=map[2]["items"].as_array() else {continue;};
            let mut seen=BTreeMap::<String,&Value>::new();
            for item in items {
                if item[2]["active"].as_bool()==Some(false) {continue;}
                let event=item[1].to_string();
                if let Some(prior)=seen.insert(event,item) {
                    reports.push(format!("{}: {} conflicts with {} on {}",map[0],prior[0],item[0],item[1]));
                }
            }
        }
        return Ok(FINISHED);
    }
    let directory=scripts().join("presets/keyconfig");
    if MODE==3 {
        if !keyconfig_remove_poll(run.engine,t,"") {return Ok(CANCELLED);}
        let active=keyconfig::read(run.engine,"active")?;
        let path=directory.join(format!("{}.py",active.as_str().unwrap()));
        if !fs::symlink_metadata(&path)?.is_file() {return Ok(CANCELLED);}
        fs::remove_file(path)?;
        set_keyconfig(run.engine,"Blender")?;
        return Ok(FINISHED);
    }
    let raw=arg(k,"filepath","")?;
    if t.invoked() && MODE!=0 {
        return if MODE==1 {picker(run,"preferences.keyconfig_import","Import Key Configuration","open",k)}
            else {picker(run,"preferences.keyconfig_export","Export Key Configuration","save",k)};
    }
    if raw.is_empty() {return Ok(CANCELLED);}
    if MODE==0 && builtin::bundled(raw) && let name=keyconfig_name(Path::new(raw))? && keyconfig::builtin(name) {
        set_keyconfig(run.engine,name)?;
        return Ok(FINISHED);
    }
    if MODE==2 {
        let rows=keyconfig::for_export(run.engine,flag(k,"all",false)?)?;
        let text=ui_presets::keyconfig_script(&rows)?;
        let filename=if raw.ends_with(".py") {raw.to_owned()} else {format!("{raw}.py")};
        let file=run.commands.files();
        let mut key=None;
        let path=run.jail.write("preferences.keyconfig_export",&filename,text.as_bytes(),&mut|name|{key=file.before_write(name)?;Ok(())})
            .map_err(|e|ShimError::value(e.message))?;
        if let Some(key)=key {file.after_write(&key);}
        run.files.push(path.to_string_lossy().into_owned());
        run.wrote=true;
        return Ok(FINISHED);
    }
    let path=input(run,"preferences.keyconfig",raw)?;
    let name=keyconfig_name(&path)?;
    if MODE==0 && keyconfig::builtin(name) && path.is_file() {
        set_keyconfig(run.engine,name)?;
        return Ok(FINISHED);
    }
    let contents=regular_text(&path)?;
    let Some(rows)=keyconfig_literal::parse(&contents)? else {return Ok(CANCELLED);};
    keyconfig::validate(&rows)?;
    let name=if keyconfig::builtin(name) {format!("{name} (User)")} else {name.into()};
    let target=directory.join(format!("{name}.py"));
    let same=target.canonicalize().ok().is_some_and(|actual|path.canonicalize().ok()==Some(actual));
    if !same {save(&target,true,|out|{out.write_all(contents.as_bytes())?;Ok(())})?;}
    if MODE==1 && !same && !flag(k,"keep_original",true)? {
        let destination=run.jail.destination("preferences.keyconfig_import move",raw).map_err(|e|ShimError::value(e.message))?;
        fs::remove_file(destination)?;
    }
    set_keyconfig(run.engine,&name)?;
    Ok(FINISHED)
}

fn light_base()->PathBuf {home().join("datafiles/studiolights")}
fn studio_light_files()->Rna<Vec<(PathBuf, &'static str, bool)>> {
    let bundled = std::env::var_os("BAKU_DATAFILES").map(PathBuf::from)
        .or_else(|| std::env::current_exe().ok()?.parent()?.parent().map(|root| root.join("share/baku")))
        .map(|root| root.join("studiolights")).filter(|root| root.is_dir());
    let system = std::env::var_os("BLENDER_SYSTEM_DATAFILES").map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from("/usr/share/blender/5.3/datafiles")).join("studiolights");
    let mut files=Vec::new();
    for (base, user) in [(light_base(), true), (bundled.unwrap_or(system), false)] {
        for (dir, kind) in [("studio", "STUDIO"), ("world", "WORLD"), ("matcap", "MATCAP")] {
            let directory=base.join(dir);
            if !directory.is_dir() {continue;}
            let mut group=Vec::new();
            for entry in fs::read_dir(directory)? {
                let entry=entry?;
                if !entry.file_type()?.is_file() {continue;}
                let path=entry.path();
                let Some(ext)=path.extension().and_then(|ext| ext.to_str()) else {continue;};
                if kind=="STUDIO" && ext.eq_ignore_ascii_case("sl") ||
                    matches!(ext.to_ascii_lowercase().as_str(), "bmp"|"cin"|"dds"|"dpx"|"exr"|"hdr"|"heic"|"jpeg"|"jpg"|"jp2"|"j2c"|"png"|"psd"|"sgi"|"tga"|"tif"|"tiff"|"webp")
                {
                    group.push(path);
                }
            }
            group.sort_unstable();
            files.extend(group.into_iter().map(|path| (path, kind, user)));
        }
    }
    Ok(files)
}

pub(in crate::native_script_ops) fn studio_lights() -> Rna<Value> {
    let mut lights: Vec<_> = studio_light_files()?.into_iter().enumerate().collect();
    lights.sort_by_cached_key(|(_, (path, _, _))| path.file_name().unwrap_or_default().to_string_lossy().to_lowercase());
    let default = json!({"index":1,"name":"Default","type":"STUDIO","path":"","is_user_defined":false,"has_specular_highlight_pass":true});
    Ok(Value::Array(std::iter::once(default).chain(lights.into_iter().map(|(index, (path, kind, user))| {
        json!({"index":index+2,"name":path.file_name().unwrap_or_default().to_string_lossy(),"type":kind,
            "path":path,"is_user_defined":user,"has_specular_highlight_pass":kind=="STUDIO"})
    })).collect()))
}

fn light_data(engine:&NativeEngine)->Rna<String> {
    engine.with_user_preferences(|u|{
        let root=u.root();
        let mut data=String::from("version 1\n");
        use std::fmt::Write;
        for (i,axis) in ["x","y","z"].iter().enumerate() {
            writeln!(data,"light_ambient.{axis} {:.6}",u.float(root,&format!("light_ambient[{i}]")).unwrap_or(0.)).unwrap();
        }
        for i in 0..4 {
            let field=|name|format!("light[{i}].{name}");
            writeln!(data,"light[{i}].flag {}",u.int(root,&field("flag")).unwrap_or(0)).unwrap();
            writeln!(data,"light[{i}].smooth {:.6}",u.float(root,&field("smooth")).unwrap_or(0.)).unwrap();
            for vector in ["col","spec","vec"] {
                for (j,axis) in ["x","y","z"].iter().enumerate() {
                    writeln!(data,"light[{i}].{vector}.{axis} {:.6}",u.float(root,&format!("light[{i}].{vector}[{j}]")).unwrap_or(0.)).unwrap();
                }
            }
        }
        Ok(data)
    })
}

pub(super) fn studio_light<const MODE:u8>(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    if MODE==0 {
        if t.invoked() {return picker(run,"preferences.studiolight_install","Install Studio Light","open",k);}
        let dir=arg(k,"directory","")?;
        let typ=arg(k,"type","MATCAP")?;
        if !matches!(typ,"MATCAP"|"WORLD"|"STUDIO") {return Err(ShimError::value("invalid studio light type"));}
        let Some(files)=k.get("files").and_then(Value::as_array) else {return Ok(CANCELLED);};
        let target=light_base().join(typ.to_ascii_lowercase());
        let mut any=false;
        for item in files {
            let name=leaf(item["name"].as_str().unwrap_or(""))?;
            match input(run,"preferences.studiolight_install",&Path::new(dir).join(name).to_string_lossy())
                .and_then(|path|save(&target.join(name),true,|out|{io::copy(&mut pk::read_regular(&path)?,out)?;Ok(())})) {
                Ok(status)=>any|=status,
                Err(e)=>reports.push(e.message),
            }
        }
        return Ok(if any{FINISHED}else{CANCELLED});
    }
    if MODE==1 {
        if t.invoked() {return picker(run,"preferences.studiolight_new","Save Custom Studio Light","confirm",k);}
        let name=leaf(arg(k,"filename","StudioLight")?)?;
        let mut name=name.to_owned();if !name.ends_with(".sl"){name.push_str(".sl");}
        let body=light_data(run.engine)?;
        let path=light_base().join("studio").join(name);
        let confirmed=t.member_value("event").and_then(|event|event["confirmed"].as_bool()).unwrap_or(false);
        if !save(&path,confirmed,|out|{out.write_all(body.as_bytes())?;Ok(())})? {
            return picker(run,"preferences.studiolight_new","Replace Studio Light","confirm",k);
        }
        return Ok(FINISHED);
    }
    let Some(index)=integer(k,"index",0)?.checked_sub(2).and_then(|n| usize::try_from(n).ok()) else {return Ok(CANCELLED);};
    let Some((path, _, user))=studio_light_files()?.into_iter().nth(index) else {return Ok(CANCELLED);};
    if MODE==2 {
        if !user {return Ok(CANCELLED);}
        fs::remove_file(path)?;
    } else {
        if path.extension().and_then(|s|s.to_str())!=Some("sl") {return Ok(CANCELLED);}
        let source=regular_text(&path)?;
        let rows:BTreeMap<_,_>=source.lines().filter_map(|line|line.split_once(' ')).collect();
        run.engine.edit_user_preferences(|u| {
            let root=u.root();
            for (i,axis) in ["x","y","z"].iter().enumerate() {
                if let Some(v)=rows.get(format!("light_ambient.{axis}").as_str()).and_then(|v|v.parse::<f32>().ok()).filter(|v|v.is_finite()) {
                    u.set_float(root,&format!("light_ambient[{i}]"),v)?;
                }
            }
            for i in 0..4 {
                let flag=format!("light[{i}].flag");
                if let Some(v)=rows.get(flag.as_str()).and_then(|v|v.parse::<i64>().ok()) {u.set_int(root,&flag,v)?;}
                let smooth=format!("light[{i}].smooth");
                if let Some(v)=rows.get(smooth.as_str()).and_then(|v|v.parse::<f32>().ok()).filter(|v|v.is_finite()) {u.set_float(root,&smooth,v)?;}
                for vector in ["col","spec","vec"] {
                    for (j,axis) in ["x","y","z"].iter().enumerate() {
                        if let Some(v)=rows.get(format!("light[{i}].{vector}.{axis}").as_str()).and_then(|v|v.parse::<f32>().ok()).filter(|v|v.is_finite()) {
                            u.set_float(root,&format!("light[{i}].{vector}[{j}]"),v)?;
                        }
                    }
                }
            }
            Ok(())
        })?;
    }
    Ok(FINISHED)
}

pub(super) fn associate_poll(_: &NativeEngine,_:&Targets,_:&str)->bool {cfg!(target_os="linux")}

pub(super) fn associate<const ADD:bool>(run:&mut Run<'_>,_:&Kw,_:&Targets,_:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    #[cfg(target_os="linux")]
    {
        let home=std::env::var_os("HOME").map(PathBuf::from).ok_or_else(||ShimError::missing("HOME"))?;
        let all=run.engine.with_user_preferences(|u|Ok(u.int(u.root(),"uiflag").unwrap_or(0)&(1<<22)!=0))?;
        let data=if all {PathBuf::from("/usr/local/share")}else{std::env::var_os("XDG_DATA_HOME").map(PathBuf::from).unwrap_or_else(||home.join(".local/share"))};
        let cfg=if all {PathBuf::from("/etc/xdg")}else{std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from).unwrap_or_else(||home.join(".config"))};
        let app=data.join("applications/baku-blend.desktop");
        let mime=cfg.join("mimeapps.list");
        let old=if mime.exists(){regular_text(&mime)?}else{String::new()};
        let mut lines=Vec::new();
        let mut section=false;
        let mut replaced=false;
        let set=|line:Option<&str>| {
            let mut values=line.unwrap_or("").split(';').filter(|s|!s.is_empty() && *s!="baku-blend.desktop").collect::<Vec<_>>();
            if ADD {values.insert(0,"baku-blend.desktop");}
            (!values.is_empty()).then(||format!("application/x-blender={};",values.join(";")))
        };
        for line in old.lines() {
            if line.starts_with('[') {
                if section && !replaced {if let Some(entry)=set(None){lines.push(entry);}replaced=true;}
                section=line.trim()=="[Default Applications]";
            }
            if section && let Some(value)=line.strip_prefix("application/x-blender=") {
                if !replaced {if let Some(entry)=set(Some(value)){lines.push(entry);}replaced=true;}
            } else {lines.push(line.to_owned());}
        }
        if ADD && !replaced {
            if !section {lines.push("[Default Applications]".into());}
            lines.push(set(None).unwrap());
        }
        if ADD {
            let binary=std::env::current_exe()?.with_file_name("ba");
            if !binary.is_file(){return Err(ShimError::missing("installed ba executable"));}
            let binary=binary.to_string_lossy().replace(['\n','\r'],"").replace('\\',"\\\\\\\\").replace('"',"\\\\\"").replace('%',"%%");
            let entry=format!("[Desktop Entry]\nType=Application\nName=Baku\nExec=\"{binary}\" session.open --path %f\nMimeType=application/x-blender;\nNoDisplay=true\n");
            save(&app,true,|out|{out.write_all(entry.as_bytes())?;Ok(())})?;
        }
        if ADD || mime.exists() {
            let mut body=lines.join("\n");body.push('\n');
            save(&mime,true,|out|{out.write_all(body.as_bytes())?;Ok(())})?;
        }
        if !ADD && app.exists() {fs::remove_file(app)?;}
        return Ok(FINISHED);
    }
    #[cfg(not(target_os="linux"))]
    {Ok(CANCELLED)}
}

pub(super) fn drop_url(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Status {
    check_host_preferences(run)?;
    if !t.invoked() {return Ok(CANCELLED);}
    let url=arg(k,"url","")?;
    if url.starts_with("https://") || url.starts_with("http://") || url.starts_with("file://") {
        return extensions::packages::<0>(run,k,t,reports);
    }
    let mut properties=Map::new();
    properties.insert("filepath".into(),Value::String(url.into()));
    picker(run,"extensions.package_install_files","Install Extension from Disk","open",&properties)
}
