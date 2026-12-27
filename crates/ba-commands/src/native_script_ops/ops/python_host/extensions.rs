use super::{extension_packages as pk, preference::check_host_preferences, *};
use ba_core::dom::screen_session::{ScreenEditorOptions, ScreenEditorRequest, ScreenEditorRequestKind};
use std::{collections::BTreeSet, fs, path::{Path, PathBuf}};

type Kw = Map<String,Value>;
type Status = Rna<&'static str>;
const ONLINE: i64 = 1 << 9;

fn online(e: &NativeEngine) -> Rna<bool> {
    e.with_user_preferences(|u| Ok(u.int(u.root(),"flag").unwrap_or(0)&ONLINE!=0))
}

pub(super) fn can_online(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let choices=pk::repositories(e).unwrap_or_default();
    if let Some(m)=t.member("extension_repo") {
        if let Ok(v)=e.value(m) {
            let module=v.string("module");
            return choices.iter().any(|r|r.module==module && (r.remote.is_empty() || r.remote.starts_with("file://") || online(e).unwrap_or(false)));
        }
    }
    !choices.is_empty() && online(e).unwrap_or(false)
}


fn cookie(run: &mut Run<'_>) -> Rna<PathBuf> {
    Ok(run.commands.private_tempdir().ok_or_else(||ShimError::unsupported("repository locking requires a session"))?.to_owned())
}

pub(super) fn show_preferences(run: &mut Run<'_>, t: &Targets, section: i64, name: &str) -> Status {
    run.engine.edit_user_preference(|u|{u.set_int(u.root(),"space_data.section_active",section)?; Ok(())})?;
    let already_visible=t.area.and_then(|area|run.engine.value(area).ok()).is_some_and(|v|v.int("spacetype")==19);
    if !already_visible { request(run,t,ScreenEditorRequestKind::Editor,&format!("screen.userpref_show:{name}")); }
    Ok(FINISHED)
}

fn request(run: &mut Run<'_>, t: &Targets, kind: ScreenEditorRequestKind, name: &str) {
    run.engine.request_screen_editor(ScreenEditorRequest {kind,name:name.into(),position:None,area:t.area,options:ScreenEditorOptions::None});
}

fn report(run: &Run<'_>, reports:&mut Vec<String>, message: String, error: bool) {
    run.engine.preferences_interface(|ui| {
        if error { ui.errors.push(message.clone()); }
        ui.status.push(message.clone());
    });
    reports.push(message);
}

fn selected<'a>(repos:&'a [pk::Repo], k:&Kw) -> Rna<Option<&'a pk::Repo>> {
    let index=integer(k,"repo_index",-1)?;
    let directory=arg(k,"repo_directory","")?;
    Ok(if index!=-1 {usize::try_from(index).ok().and_then(|n|repos.get(n))}
        else if !directory.is_empty() {repos.iter().find(|r|r.dir==Path::new(directory))} else {None})
}

pub(in crate::native_script_ops) fn studio_packages(engine: &NativeEngine) -> Rna<Value> {
    let mut rows=Vec::new();
    for repo in pk::repositories(engine)? {
        let local=pk::local(&repo);
        let remote=if repo.remote.is_empty(){Ok(Default::default())}else{pk::remote(&repo)};
        let error=if local.is_err(){Some("Unable to read installed extension manifests.")}
            else if remote.is_err(){Some("Unable to read the repository index. Sync it again.")}else{None};
        let local=local.unwrap_or_default();
        let remote=remote.unwrap_or_default();
        let keys=local.keys().chain(remote.keys()).collect::<BTreeSet<_>>();
        let packages=keys.into_iter().filter_map(|key|{
            let installed=local.get(key);
            let available=remote.get(key);
            let package=installed.or(available)?;
            Some(json!({"id":package.id,"name":package.name,"type":package.kind,"tags":package.tags,
                "installed":installed.map(|p|p.version.as_str()),"available":available.map(|p|p.version.as_str())}))
        }).collect::<Vec<_>>();
        rows.push(json!({"module":repo.module,"index":repo.index,"name":repo.name,"directory":repo.dir,"system":repo.system,
            "remote":!repo.remote.is_empty(),"error":error,"packages":packages}));
    }
    Ok(json!(rows))
}

fn key(k:&Kw) -> Rna<Option<(usize,String)>> {
    let index=usize::try_from(integer(k,"repo_index",-1)?).ok();
    let id=arg(k,"pkg_id","")?;
    Ok(index.map(|index|(index,id.to_owned())))
}

pub(super) fn status<const ERRORS:bool>(run:&mut Run<'_>,_:&Kw,_:&Targets,_:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    run.engine.preferences_interface(|ui| if ERRORS {ui.errors.clear()} else {ui.status.clear();ui.active_operation=false;});
    Ok(FINISHED)
}

pub(super) fn mark<const MODE:u8>(run:&mut Run<'_>,k:&Kw,_:&Targets,reports:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    if MODE==2 {
        let mut marks=BTreeSet::new();
        for repo in pk::repositories(run.engine)? {
            for manifest in [pk::local(&repo),pk::remote(&repo)] {
                match manifest {
                    Ok(rows)=>marks.extend(rows.into_keys().map(|id|(repo.index,id))),
                    Err(e)=>report(run,reports,e.message,true),
                }
            }
        }
        run.engine.preferences_interface(|ui|ui.marks.extend(marks));
    } else if MODE==3 { run.engine.preferences_interface(|ui|ui.marks.clear()); }
    else if let Some(key)=key(k)? {
        run.engine.preferences_interface(|ui|{
            let items=if MODE<4 {&mut ui.marks} else {&mut ui.expanded};
            if MODE==0 || MODE==4 {items.insert(key);} else {items.remove(&key);}
        });
    }
    Ok(FINISHED)
}

pub(super) fn enable_drop(run:&mut Run<'_>,k:&Kw,t:&Targets,_:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    let index=integer(k,"repo_index",-1)?;
    let entry=run.engine.with_user_preferences(|u| {
        let rows=u.list(u.root(),"extension_repos");
        let index=if index<0 {rows.count() as i64+index} else {index};
        Ok(usize::try_from(index).ok().and_then(|index|u.list(u.root(),"extension_repos").nth(index)))
    })?;
    let Some(entry)=entry else {return Ok(CANCELLED);};
    if t.invoked() { return confirm(run,"extensions.repo_enable_from_drop","Enable Extension Repository",k.clone()); }
    run.engine.edit_user_preference(|u|{u.set_int(entry,"flag",u.int(entry,"flag").unwrap_or(0)&!2)?; Ok(())})?;
    Ok(CANCELLED)
}

pub(super) fn repo_action<const MODE:u8>(run:&mut Run<'_>,k:&Kw,_:&Targets,reports:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    let repos=pk::repositories(run.engine)?;
    let list:Vec<_>=if MODE==0 {selected(&repos,k)?.into_iter().collect()}
        else if flag(k,"use_active_only",false)? {repos.iter().filter(|r|r.active).collect()} else {repos.iter().collect()};
    if list.is_empty() {return Ok(CANCELLED);}
    let online=online(run.engine)?;
    let cookie=cookie(run)?;
    let mut success=false;
    for repo in list {
        let do_one=|| -> Rna<()> {
            if !repo.system && (MODE!=2 || repo.remote.is_empty()) {
                let _lock=pk::Lock::new(repo,&cookie)?;
                pk::sync(repo,online)?;
            }
            if MODE==2 {pk::local(repo)?;pk::remote(repo)?;}
            Ok(())
        };
        match do_one() {
            Ok(())=>{success=true;report(run,reports,format!("Refreshed {}",repo.name),false);}
            Err(e)=>report(run,reports,format!("{}: {}",repo.name,e.message),true),
        }
    }
    Ok(if success || MODE==2 { FINISHED } else { CANCELLED })
}

pub(super) fn can_unlock(e:&NativeEngine,_:&Targets,_:&str) -> bool {
    pk::repositories(e).ok().into_iter().flatten().find(|r|r.active).is_some_and(|r| {
        let lock=pk::lock_file(&r);
        !e.preferences_interface(|ui|ui.locks.contains(&lock)) && pk::foreign_lock(&r,None).unwrap_or(false)
    })
}

pub(super) fn lock_action<const MODE:u8>(run:&mut Run<'_>,_:&Kw,t:&Targets,reports:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    let cookie=cookie(run)?;
    if MODE==2 {
        let Some(repo)=pk::repositories(run.engine)?.into_iter().find(|r|r.active) else {return Ok(CANCELLED);};
        if !pk::foreign_lock(&repo,Some(&cookie))? {return Ok(CANCELLED);}
        if t.invoked() { request(run,t,ScreenEditorRequestKind::Panel,"extensions.repo_unlock"); return Ok("RUNNING_MODAL"); }
        fs::remove_file(pk::lock_file(&repo))?;
        return Ok(FINISHED);
    }
    if MODE==1 {
        let paths=run.engine.preferences_interface(|ui|std::mem::take(&mut ui.locks));
        if paths.is_empty() {return Ok(CANCELLED);}
        for path in paths {if let Err(e)=pk::release_lock(&path,&cookie) {report(run,reports,e.message,true);}}
    } else {
        if run.engine.preferences_interface(|ui|!ui.locks.is_empty()) {return Ok(CANCELLED);}
        let mut paths=Vec::new();
        for repo in pk::repositories(run.engine)? {
            match pk::acquire(&repo,&cookie) {
                Ok(path)=>paths.push(path),
                Err(e)=>{
                    for path in paths {let _=pk::release_lock(&path,&cookie);}
                    report(run,reports,e.message,true);
                    return Ok(CANCELLED);
                }
            }
        }
        run.engine.preferences_interface(|ui|ui.locks=paths);
    }
    Ok(FINISHED)
}

fn library(repo:&pk::Repo,id:&str,engine:&NativeEngine,action:u8,pkg:Option<&pk::Manifest>) -> Status {
    let key=format!("{}.{}",repo.module,id);
    engine.edit_user_preferences(|u| {
        let root=u.root();
        let mut found=u.list(root,"asset_libraries").enumerate().find(|&(_,row)|u.text(row,"extension_id")==Some(&key));
        if action==0 && let Some(pkg)=pkg && let Some(url)=pkg.asset_url() {
            if found.is_none() && u.int(root,"experimental.use_remote_asset_libraries").unwrap_or(1)!=0 {
                let row=u.add("bUserAssetLibrary")?;
                u.set_text(row,"extension_id",&key)?;
                u.set_int(row,"flag",5)?;
                u.set_int(row,"import_method",3)?;
                let uuid=u.field_mut(row,"uuid")?;
                getrandom::fill(uuid).map_err(|e|ShimError::invalid(e.to_string()))?;
                uuid[6]=(uuid[6]&15)|64;
                uuid[8]=(uuid[8]&63)|128;
                let index=u.list(root,"asset_libraries").count();
                u.push(root,"asset_libraries",row)?;
                found=Some((index,row));
            }
            if let Some((_,row))=found {
                u.set_text(row,"name",&pkg.name)?;
                u.set_text(row,"remote_url",&format!("{url}/"))?;
                u.set_int(row,"flag",u.int(row,"flag").unwrap_or(5)&!2)?;
            }
        } else if let Some((index,row))=found {
            match action {
                1=>u.set_int(row,"flag",u.int(row,"flag").unwrap_or(5)|2)?,
                2=>u.set_int(root,"active_asset_library",index as i64)?,
                3=>u.unlink(root,"asset_libraries",row)?,
                _=>(),
            }
        } else if action==2 {return Ok(CANCELLED);}
        Ok(FINISHED)
    })
}

fn theme(run:&mut Run<'_>,repo:&pk::Repo,id:&str,disable:bool) -> Status {
    if !pk::identifier(id) {return Ok(CANCELLED);}
    let dir=repo.dir.join(id);
    if disable {
        let active=run.engine.with_user_preferences(|u| {
            Ok(u.list(u.root(),"themes").next().and_then(|r|u.text(r,"filepath")).and_then(|f|Path::new(f).parent()).is_some_and(|p|p==dir))
        })?;
        if active {run.engine.reset_user_theme()?;}
    } else {
        let mut list=Vec::new();
        if !fs::symlink_metadata(&dir).is_ok_and(|m|m.is_dir()) {return Ok(CANCELLED);}
        for entry in fs::read_dir(&dir)? {
            let entry=entry?;
            let path=entry.path();
            if entry.file_type()?.is_file() && !entry.file_name().to_string_lossy().starts_with('.')
                && path.extension().is_some_and(|s|s.eq_ignore_ascii_case("xml")) {list.push(path);}
        }
        if let Some(path)=list.into_iter().min() {super::native_preferences::apply_theme(run.engine,&path)?;}
    }
    Ok(FINISHED)
}

pub(super) fn addon_preference(engine:&NativeEngine,module:&str,enabled:bool) -> Rna<()> {
    engine.edit_user_preferences(|u|{
        let root=u.root();
        let existing=u.list(root,"addons").find(|&row|u.text(row,"module")==Some(module));
        if enabled && existing.is_none() {
            let row=u.add("bAddon")?;u.set_text(row,"module",module)?;u.push(root,"addons",row)?;
        } else if !enabled && let Some(row)=existing {u.unlink(root,"addons",row)?;}
        Ok(())
    })
}

fn enable(run:&mut Run<'_>,repo:&pk::Repo,pkg:&pk::Manifest) -> Rna<()> {
    match pkg.kind.as_str() {
        "theme"=>{theme(run,repo,&pkg.id,false)?;}
        "asset-library"=>{library(repo,&pkg.id,run.engine,0,Some(pkg))?;}
        "add-on"=>addon_preference(run.engine,&format!("bl_ext.{}.{}",repo.module,pkg.id),true)?,
        _=>(),
    }
    Ok(())
}

pub(super) fn switch<const MODE:u8>(run:&mut Run<'_>,k:&Kw,t:&Targets,_:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    let repos=pk::repositories(run.engine)?;
    let Some(repo)=selected(&repos,k)? else {return Ok(CANCELLED);};
    let id=arg(k,"pkg_id","")?;
    match MODE {
        0|1=>theme(run,repo,id,MODE==1),
        2=>{
            let Some(pkg)=pk::local(repo)?.remove(id) else {return Ok(CANCELLED);};
            library(repo,id,run.engine,0,Some(&pkg))
        }
        3=>library(repo,id,run.engine,1,None),
        4=>if library(repo,id,run.engine,2,None)?==FINISHED {show_preferences(run,t,19,"ASSETS")} else {Ok(CANCELLED)},
        _=>{
            let name=format!("bl_ext.{}.{}",repo.module,id);
            run.engine.preferences_interface(|ui|{ui.expanded_addons.insert(name.clone());ui.addon_search=name;});
            show_preferences(run,t,6,"ADDONS")
        }
    }
}

pub(super) fn browser<const MODE:u8>(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    match MODE {
        0=>{
            let key=arg(k,"data_path","")?;
            if !matches!(key,"extension_tags"|"addon_tags") {return Ok(CANCELLED);}
            let mut disabled=BTreeSet::new();
            if !flag(k,"value",false)? {
                for repo in pk::repositories(run.engine)? {
                    for manifest in pk::local(&repo)?.into_values().chain(pk::remote(&repo)?.into_values()) {
                        if key=="extension_tags" || manifest.kind=="add-on" {disabled.extend(manifest.tags);}
                    }
                }
            }
            run.engine.preferences_interface(|ui| {ui.disabled_tags.insert(key.into(),disabled);});
            Ok(FINISHED)
        }
        1=>{
            run.engine.preferences_interface(|ui| {
                ui.extension_type="ALL".into();ui.installed_only=Some(true);ui.extension_search.clear();ui.disabled_tags.remove("extension_tags");
            });
            show_preferences(run,t,17,"EXTENSIONS")
        }
        2=>{
            let id=arg(k,"extension_id","")?;
            let Some((module,id))=id.split_once('.') else {return Ok(CANCELLED);};
            let Some(repo)=pk::repositories(run.engine)?.into_iter().find(|r|r.module==module) else {
                report(run,reports,format!("Repository {module:?} not found or disabled"),true);return Ok(CANCELLED);
            };
            let Some(pkg)=pk::local(&repo)?.remove(id) else {return Ok(CANCELLED);};
            run.engine.preferences_interface(|ui| {
                ui.extension_search=pkg.name;ui.extension_type=pkg.kind.to_uppercase();ui.disable_tag_filter=true;
                ui.installed_only=Some(true);ui.expanded.insert((repo.index,id.into()));
            });
            show_preferences(run,t,17,"EXTENSIONS")
        }
        3=>{
            run.engine.edit_user_preference(|u|{let root=u.root();u.set_int(root,"flag",u.int(root,"flag").unwrap_or(0)|ONLINE)?;Ok(())})?;
            Ok(FINISHED)
        }
        4 if t.invoked()=>confirm(run,"extensions.userpref_allow_online_popup","Open Online Access Settings",Map::new()),
        _=>show_preferences(run,t,3,"SYSTEM"),
    }
}

fn uninstall(run:&mut Run<'_>,repo:&pk::Repo,id:&str,manifest:&pk::Manifest) -> Rna<()> {
    if repo.system {return Err(ShimError::unsupported("system extensions are read-only"));}
    let path=repo.dir.join(id);
    let trash=tempfile::tempdir_in(&repo.dir)?;
    fs::rename(&path,trash.path().join(id))?;
    let result=match manifest.kind.as_str() {
        "add-on"=>addon_preference(run.engine,&format!("bl_ext.{}.{}",repo.module,id),false),
        "theme"=>theme(run,repo,id,true).map(|_|()),
        "asset-library"=>library(repo,id,run.engine,3,None).map(|_|()),
        _=>Ok(()),
    };
    if let Err(error)=result {fs::rename(trash.path().join(id),path)?;return Err(error);}
    trash.close()?;
    Ok(())
}

fn confirm(run:&mut Run<'_>,operator:&'static str,title:&'static str,properties:Kw) -> Status {
    if !run.engine.screen_editor_attached() {return Ok(CANCELLED);}
    run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest {
        kind:"CONFIRM",operator,title,mode:"confirm",filepath:String::new(),properties,
    });
    Ok("INTERFACE")
}

fn package_drop(run:&mut Run<'_>,repos:&[pk::Repo],raw:&str,k:&Kw,reports:&mut Vec<String>) -> Status {
    let mut url=url::Url::parse(raw).map_err(|e|ShimError::value(e.to_string()))?;
    let requested=url.query_pairs().find(|(key,_)|key=="repository")
        .and_then(|(_,value)|url.join(&value).ok());
    url.set_query(None);
    url.set_fragment(None);
    if let Some(requested)=requested.as_ref() {
        let disabled=run.engine.with_user_preferences(|u|{
            Ok(u.list(u.root(),"extension_repos").enumerate().find_map(|(i,row)|{
                let flags=u.int(row,"flag").unwrap_or(0);
                let configured=u.text(row,"remote_url").unwrap_or("");
                (flags&10==10 && configured.trim_end_matches('/')==requested.as_str().trim_end_matches('/')).then_some(i)
            }))
        })?;
        if let Some(index)=disabled {
            return confirm(run,"extensions.repo_enable_from_drop","Enable Extension Repository",
                Map::from_iter([("repo_index".into(),Value::from(index))]));
        }
    }
    let online=online(run.engine)?;
    if url.scheme()!="file" && !online {
        return confirm(run,"extensions.userpref_allow_online","Allow Online Access",Map::new());
    }
    let cookie=cookie(run)?;
    for repo in repos.iter().filter(|repo|!repo.remote.is_empty() && !repo.system) {
        let requested_repo=requested.as_ref().is_some_and(|want|want.as_str().trim_end_matches('/')==repo.remote.trim_end_matches('/'));
        let mut available=pk::remote(repo)?;
        if available.is_empty() && (requested_repo || url.scheme()=="file" && repo.remote.starts_with("file://")) {
            let _lock=pk::Lock::new(repo,&cookie)?;
            pk::sync(repo,online)?;
            available=pk::remote(repo)?;
        }
        for (id,pkg) in available {
            if pk::archive_url(repo,&pkg)?!=url {continue;}
            if pk::local(repo)?.contains_key(&id) {
                report(run,reports,format!("Extension '{}' is already installed",pkg.name),true);
                return Ok(CANCELLED);
            }
            let mut properties=k.clone();
            properties.remove("url");
            properties.insert("repo_index".into(),Value::from(repo.index));
            properties.insert("pkg_id".into(),Value::String(id));
            return confirm(run,"extensions.package_install","Install Extension",properties);
        }
    }
    report(run,reports,"The extension URL was not found in a configured repository".into(),true);
    Ok(CANCELLED)
}

pub(super) fn packages<const MODE:u8>(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    let repos=pk::repositories(run.engine)?;
    let url=arg(k,"url","")?;
    if MODE==0 && t.invoked() && !url.is_empty() {return package_drop(run,&repos,url,k,reports);}
    let single=if MODE==0 || MODE==1 {selected(&repos,k)?} else {None};
    if (MODE==0 || MODE==1) && single.is_none() {return Ok(CANCELLED);}
    let id=arg(k,"pkg_id","")?;
    let online=online(run.engine)?;
    let enable_on_install=flag(k,"enable_on_install",true)?;
    let active_only=flag(k,"use_active_only",false)?;
    let marks=if matches!(MODE,2|3|4) {run.engine.preferences_interface(|ui|ui.marks.clone())} else {BTreeSet::new()};
    if MODE==1 && t.invoked() {return confirm(run,"extensions.package_uninstall","Uninstall Extension",k.clone());}
    let cookie=cookie(run)?;
    let mut edited=false;
    for repo in &repos {
        if repo.system || single.is_some_and(|r|r.index!=repo.index) || active_only && !repo.active {continue;}
        let mut known=pk::local(repo)?;
        let mut available=if matches!(MODE,0|2|5) && !repo.remote.is_empty() {pk::remote(repo)?} else {Default::default()};
        let names:Vec<String>=match MODE {
            0|1=>vec![id.into()],
            5=>known.iter().filter(|(id,pkg)|available.get(*id).is_some_and(|row|row.version!=pkg.version)).map(|(id,_)|id.clone()).collect(),
            _=>marks.iter().filter(|(index,_)|*index==repo.index).map(|(_,id)|id.clone()).collect(),
        };
        let names:Vec<_>=names.into_iter().filter(|name| match MODE {
            0=>available.contains_key(name),
            2=>!known.contains_key(name)&&available.contains_key(name),
            _=>known.contains_key(name),
        }).collect();
        if names.is_empty() {continue;}
        let _lock=match pk::Lock::new(repo,&cookie) {Ok(lock)=>lock,Err(e)=>{report(run,reports,e.message,true);continue;}};
        for name in names {
            let result=match MODE {
                0|2|5=>pk::install_remote(repo,&available.remove(&name).unwrap(),online).and_then(|pkg| {
                    if MODE!=5 && enable_on_install && !known.contains_key(&name) {enable(run,repo,&pkg)?;}
                    Ok(())
                }),
                1|3=>uninstall(run,repo,&name,&known.remove(&name).unwrap()),
                _=>pk::obsolete(repo,&name),
            };
            match result {
                Ok(())=>{edited=true;report(run,reports,format!("{}: {name}",repo.name),false);}
                Err(e)=>report(run,reports,e.message,true),
            }
        }
        if repo.remote.is_empty() {pk::sync(repo,online)?;}
    }
    Ok(if edited || MODE==5 {FINISHED} else {CANCELLED})
}

pub(super) fn install_files(run:&mut Run<'_>,k:&Kw,t:&Targets,reports:&mut Vec<String>) -> Status {
    check_host_preferences(run)?;
    let file=arg(k,"filepath","")?;
    let dir=arg(k,"directory","")?;
    let files=k.get("files").and_then(Value::as_array).filter(|rows|!rows.is_empty());
    if file.is_empty() && (dir.is_empty() || files.is_none()) {
        if !t.invoked() || !run.engine.screen_editor_attached() {return Ok(CANCELLED);}
        run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest {
            kind:"FILE_SELECTOR",operator:"extensions.package_install_files",title:"Install Extension from Disk",
            mode:"open",filepath:String::new(),properties:k.clone(),
        });
        return Ok("RUNNING_MODAL");
    }
    let repos=pk::repositories(run.engine)?;
    let module=arg(k,"repo","")?;
    let Some(repo)=repos.iter().find(|r|!r.system && r.remote.is_empty() && (module.is_empty() || r.module==module)) else {return Ok(CANCELLED);};
    let mut sources=Vec::new();
    if let Some(files)=files.filter(|_|!dir.is_empty()) {
        for row in files {
            let name=row.get("name").and_then(Value::as_str).ok_or_else(||ShimError::value("file selection needs a name"))?;
            if Path::new(name).file_name().and_then(|n|n.to_str())!=Some(name) || name.contains(['\\',':']) {
                return Err(ShimError::value("invalid file selection"));
            }
            sources.push(Path::new(dir).join(name));
        }
    } else {
        if !Path::new(file).is_absolute() && !file.starts_with("//") {return Ok(CANCELLED);}
        sources.push(PathBuf::from(file));
    }
    let cookie=cookie(run)?;
    let _lock=pk::Lock::new(repo,&cookie)?;
    let enabled=flag(k,"enable_on_install",true)?;
    let mut installed=false;
    for path in sources {
        let name=path.to_string_lossy();
        let input=run.jail.resolve("package_install_files",&name,false).map_err(ShimError::value)?;
        if input.extension().is_some_and(|ext|ext.eq_ignore_ascii_case("py")) {
            let args=Map::from_iter([("filepath".into(),json!(name)),("overwrite".into(),json!(flag(k,"overwrite",true)?)),
                ("target".into(),json!(arg(k,"target","DEFAULT")?)),("enable_on_install".into(),json!(enabled))]);
            installed|=super::native_preferences::install_addon(run,&args,t,reports)?==FINISHED;
            continue;
        }
        let stage=tempfile::tempdir_in(&repo.dir)?;
        let root=stage.path().join("package");
        fs::create_dir(&root)?;
        if let Some(pkg)=pk::unpack(pk::read_regular(&input)?,&root)? {
            pk::publish_package(repo,&root,&pkg)?;
            if enabled {enable(run,repo,&pkg)?;}
            report(run,reports,format!("Installed {}",pkg.id),false);
            installed=true;
        } else {
            let args=Map::from_iter([("filepath".into(),json!(name)),("overwrite".into(),json!(flag(k,"overwrite",true)?)),
                ("target".into(),json!(arg(k,"target","DEFAULT")?)),("enable_on_install".into(),json!(enabled))]);
            installed|=super::native_preferences::install_addon(run,&args,t,reports)?==FINISHED;
        }
    }
    if installed {pk::sync(repo,online(run.engine)?)?;}
    Ok(if installed {FINISHED}else{CANCELLED})
}
