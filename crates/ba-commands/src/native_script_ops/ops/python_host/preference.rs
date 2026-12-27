use super::*;

const ADDON: &[&str] = &["enable", "disable", "refresh", "expand", "show"];
pub(super) fn disable_theme(_: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    reports.push("Disabling themes is not yet supported".into());
    Ok(CANCELLED)
}

pub(super) fn uninstall_system(_: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    Err(ShimError::read_only("System extensions are read-only and cannot be uninstalled"))
}

pub(super) fn addon<const OP: usize>(run: &mut Run<'_>, k: &Map<String,Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let module = arg(k,"module", "")?;
    if module.is_empty() && OP != 2 { return Ok(CANCELLED); }
    if module == ba_core::dom::render::storm::ADDON && OP < 2 {
        check_host_preferences(run)?;
        run.engine.set_storm_enabled(OP == 0)?;
        return Ok(FINISHED);
    }
    let mut request = std::collections::BTreeMap::from([
        ("action".into(), "addon".into()), ("id".into(), ADDON[OP].into()), ("module".into(), module.into()),
    ]);
    if OP == 2 { request.insert("installed".into(),runtime::refresh_inventory(run.engine)); }
    let state = execute(run, Wire::Map(request))?;
    if state == FINISHED && OP < 2 {
        let module = runtime::installed_module(run.engine,module).unwrap_or_else(|| module.to_owned());
        run.engine.edit_user_preferences(|user| {
            let root = user.root();
            let existing = user.list(root,"addons").find(|&a| user.text(a,"module") == Some(&module));
            match (OP, existing) {
                (0,None) => {
                    let addon = user.add("bAddon")?;
                    user.set_text(addon,"module",&module)?;
                    user.push(root,"addons",addon)?;
                }
                (1,Some(addon)) => user.unlink(root,"addons",addon)?,
                _ => {}
            }
            Ok(())
        })?;
    }
    Ok(state)
}

pub(super) fn reset_theme(run: &mut Run<'_>, _: &Map<String,Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    check_host_preferences(run)?;
    run.engine.reset_user_theme()?;
    Ok(FINISHED)
}

pub(super) fn autoexec<const ADD: bool>(run: &mut Run<'_>, k: &Map<String,Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    check_host_preferences(run)?;
    let index = usize::try_from(integer(k,"index",0)?).unwrap_or(usize::MAX);
    run.engine.edit_user_preferences(|u| {
        let root = u.root();
        if ADD {
            let entry = u.add("bPathCompare")?;
            u.push(root,"autoexec_paths",entry)?;
        } else {
            let entry = u.list(root,"autoexec_paths").nth(index);
            if let Some(entry) = entry { u.unlink(root,"autoexec_paths",entry)?; }
        }
        Ok(())
    })?;
    Ok(FINISHED)
}

pub(super) fn check_host_preferences(run: &Run<'_>) -> Rna<()> {
    if run.policy.confined() || run.policy.rollback {
        return Err(ShimError::unsupported("only a caller-authorized script may edit host preferences"));
    }
    Ok(())
}

fn basename(path: &str) -> &str { path.trim_end_matches(['/', '\\']).rsplit(['/', '\\']).next().unwrap_or("") }
fn remote_name(url: &str) -> &str {
    url.split_once("://").map_or(url, |(_, url)| url).split('/').next().unwrap_or("")
}
fn unique(user: &ba_blend::preferences::UserPreferences, list: &str, field: &str, name: &str, separator: char, size: usize) -> String {
    let root = user.root();
    let exists = |candidate: &str| user.list(root,list).any(|a| user.text(a,field) == Some(candidate));
    let name = &name[..name.floor_char_boundary(name.len().min(size-1))];
    if !exists(name) { return name.to_owned(); }
    for i in 1.. {
        let suffix = format!("{separator}{i:03}");
        let prefix = &name[..name.floor_char_boundary(name.len().min(size-1-suffix.len()))];
        let candidate = format!("{prefix}{suffix}");
        if !exists(&candidate) { return candidate; }
    }
    unreachable!()
}

pub(in crate::native_script_ops) fn rename_script_directory(
    user: &mut ba_blend::preferences::UserPreferences, entry: u64, name: &str,
) -> Rna<()> {
    if user.text(entry, "name") != Some(name) {
        let name = unique(user, "script_directories", "name", name, '.', 64);
        user.set_text(entry, "name", &name)?;
    }
    Ok(())
}

pub(super) fn script_dir<const ADD: bool>(run:&mut Run<'_>, k:&Map<String,Value>, t:&Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    check_host_preferences(run)?;
    let path = arg(k,"directory","")?;
    if ADD && path.is_empty() && t.invoked() { return Ok("INTERFACE"); }
    let index=usize::try_from(integer(k,"index",0)?).unwrap_or(usize::MAX);
    run.engine.edit_user_preferences(|u| {
        let root=u.root();
        if ADD {
            let name=unique(u,"script_directories","name",basename(path),'.',64);
            let entry=u.add("bUserScriptDirectory")?;
            u.set_text(entry,"name",&name)?;
            u.set_text(entry,"dir_path",path)?;
            u.push(root,"script_directories",entry)?;
        } else {
            let entry=u.list(root,"script_directories").nth(index);
            if let Some(entry)=entry { u.unlink(root,"script_directories",entry)?; }
        }
        Ok(())
    })?;
    Ok(FINISHED)
}

pub(super) fn has_libraries(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    e.user_asset_libraries().is_ok_and(|libraries| !libraries.is_empty())
}

pub(super) fn asset_library<const ADD:bool>(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>) -> Rna<&'static str> {
    check_host_preferences(run)?;
    run.engine.seed_user_asset_libraries(&run.config.filepaths.asset_libraries)?;
    let index=usize::try_from(integer(k,"index",0)?).unwrap_or(usize::MAX);
    let directory=arg(k,"directory","")?.trim_end_matches(['/', '\\']);
    let remote=choice(k,"type","LOCAL",&["LOCAL","REMOTE"])?=="REMOTE";
    let url=arg(k,"remote_url","")?;
    let explicit_name=arg(k,"name","")?;
    if ADD && t.invoked() && (remote || directory.is_empty()) { return Ok("INTERFACE"); }
    let use_token = ADD && remote && flag(k,"use_auth_token",false)?;
    let token = if use_token { arg(k,"auth_token","")? } else { "" };
    run.engine.edit_user_preferences(|u| {
        let root=u.root();
        if ADD {
            let fallback=if remote {remote_name(url)} else {basename(directory)};
            let name=if !explicit_name.is_empty() { explicit_name } else if !fallback.is_empty() { fallback } else if remote { "Remote Asset Library" } else { "Local Asset Library" };
            let name=unique(u,"asset_libraries","name",name,'.',64);
            let entry=u.add("bUserAssetLibrary")?;
            u.set_text(entry,"name",&name)?;
            u.set_text(entry,"dirpath",directory)?;
            u.set_text(entry,"resolved_dirpath",directory)?;
            u.set_text(entry,"remote_url",url)?;
            u.set_int(entry,"flag",1 | (i64::from(remote) << 2) | (i64::from(use_token) << 3))?;
            if !token.is_empty() {
                let mut bytes = token.as_bytes().to_vec();
                bytes.push(0);
                let payload = u.add_bytes(&bytes)?;
                u.set_int(entry,"auth_token",payload as i64)?;
            }
            u.set_int(entry,"import_method",3)?;
            let bytes=u.field_mut(entry,"uuid")?;
            getrandom::fill(bytes).map_err(|e|ShimError::invalid(e.to_string()))?;
            let [_,_,_,_,_,_,_,version,variant,..]=bytes else {return Err(ShimError::invalid("invalid asset library UUID"));};
            *version=(*version&15)|64; *variant=(*variant&63)|128;
            u.push(root,"asset_libraries",entry)?;
            let active = u.list(root,"asset_libraries").count() as i64 - 1;
            u.set_int(root,"active_asset_library",active)?;
        } else {
            let Some(entry)=u.list(root,"asset_libraries").nth(index) else { return Ok(CANCELLED); };
            if u.text(entry,"extension_id").is_some_and(|s| !s.is_empty()) {
                reports.push("Asset libraries defined by an extension are removed by uninstalling the extension".into());
                return Ok(CANCELLED);
            }
            u.unlink(root,"asset_libraries",entry)?;
            let last = u.list(root,"asset_libraries").count() as i64 - 1;
            let active = u.int(root,"active_asset_library").unwrap_or(0).max(0).min(last);
            u.set_int(root,"active_asset_library",active)?;
        }
        Ok(FINISHED)
    })
}

pub(super) fn has_repos(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    e.with_user_preferences(|u|Ok(u.list(u.root(),"extension_repos").next().is_some())).unwrap_or(false)
}

pub(super) fn repo<const ADD:bool>(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>) -> Rna<&'static str> {
    check_host_preferences(run)?;
    if t.invoked() && k.is_empty() { return Ok("INTERFACE"); }
    let remote=choice(k,"type","REMOTE",&["LOCAL","REMOTE"])?=="REMOTE";
    let usedir=flag(k,"use_custom_directory",false)?;
    let directory=if usedir {arg(k,"custom_directory","")?.trim_end_matches(['/', '\\'])} else {""};
    let sync=flag(k,"use_sync_on_startup",false)?;
    let url=if remote {arg(k,"remote_url","")?} else {""};
    let name=arg(k,"name","")?;
    let use_token=ADD && remote && flag(k,"use_access_token",false)?;
    let token=if use_token {arg(k,"access_token","")?} else {""};
    if use_token && (!url.starts_with("https://") || token.len()>8192 || !token.bytes().all(|b|b.is_ascii_graphic())) {
        return Err(ShimError::value("extension access tokens require HTTPS and an ASCII token without whitespace"));
    }
    let index=usize::try_from(integer(k,"index",0)?).unwrap_or(usize::MAX);
    if !ADD && flag(k,"remove_files",false)? {
        let repo=run.engine.with_user_preferences(|u| {
            let Some(row)=u.list(u.root(),"extension_repos").nth(index) else {return Ok(None);};
            let module=u.text(row,"module").unwrap_or("").to_owned();
            let flags=u.int(row,"flag").unwrap_or(0);
            let system=flags&8==0 && u.int(row,"source").unwrap_or(0)!=0;
            let custom=flags&4!=0;
            let dir=if custom {std::path::PathBuf::from(u.text(row,"custom_dirpath").unwrap_or(""))}
                else {ba_protocol::platform::config_dir().join("extensions").join(&module)};
            Ok(Some((module,system,custom,dir)))
        })?;
        if let Some((module,system,custom,dir))=repo {
            if system || !super::extension_packages::identifier(&module) {
                reports.push("Cannot remove files of a system or invalid repository".into());
            } else if dir.is_absolute() && dir.parent().is_some() {
                let cookie=run.commands.private_tempdir().ok_or_else(||ShimError::missing("session lock directory"))?.to_owned();
                let repo=super::extension_packages::Repo {index,name:module.clone(),module,dir,remote:String::new(),system:false,access_token:None,active:false};
                super::extension_packages::remove_files(&repo,&cookie,custom,reports)?;
            }
        }
    }
    run.engine.edit_user_preferences(|u| {
        let root=u.root();
        let list="extension_repos";
        if ADD {
            let candidate=if !name.is_empty() {name} else if remote {remote_name(url)} else {basename(directory)};
            let name=if candidate.is_empty() { if remote {"Remote Repository"} else {"User Repository"} } else {candidate};
            let module=if directory.is_empty() {name} else {basename(directory)};
            let mut module:String=module.chars().filter_map(|c| {
                if c.is_ascii_alphanumeric() || c=='_' {Some(c)}
                else if matches!(c,'.'|'-'|'/'|'\\'|' ') {Some('_')}
                else {None}
            }).collect();
            if module.as_bytes().first().is_some_and(u8::is_ascii_digit) { module.insert(0,'_'); }
            let module=module.trim_end_matches('_');
            let module=if module.is_empty() {"repo"} else {module};
            let module=unique(u,list,"module",module,'_',48);
            let name=unique(u,list,"name",name,'.',64);
            let dir=if u.list(root,list).any(|a|u.text(a,"custom_dirpath")==Some(directory)) {""} else {directory};
            let count=u.list(root,list).count() as i64;
            let entry=u.add("bUserExtensionRepo")?;
            u.set_text(entry,"name",&name)?;
            u.set_text(entry,"module",&module)?;
            u.set_text(entry,"remote_url",url)?;
            u.set_text(entry,"custom_dirpath",dir)?;
            u.set_int(entry,"flag",(i64::from(usedir)<<2)|(i64::from(remote)<<3)|(i64::from(sync)<<4)|(i64::from(use_token)<<5))?;
            if !token.is_empty() {
                let mut bytes=token.as_bytes().to_vec();
                bytes.push(0);
                let payload=u.add_bytes(&bytes)?;
                u.set_int(entry,"access_token",payload as i64)?;
            }
            u.set_int(root,"active_extension_repo",count)?;
            u.push(root,list,entry)?;
        } else {
            let Some(entry)=u.list(root,list).nth(index) else{return Ok(CANCELLED);};
            u.unlink(root,list,entry)?;
            let max=u.list(root,list).count() as i64 - 1;
            let active=u.int(root,"active_extension_repo").unwrap_or(0).max(0).min(max);
            u.set_int(root,"active_extension_repo",active)?;
        }
        Ok(FINISHED)
    })
}
