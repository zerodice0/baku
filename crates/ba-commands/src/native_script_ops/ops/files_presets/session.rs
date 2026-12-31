use super::*;
use std::path::{Path, PathBuf};
use crate::native_script_ops::vm::dispatch;

pub(super) fn saved(e: &NativeEngine, _: &Targets, _: &str) -> bool { !e.file_path().is_empty() }

pub(super) fn config() -> Rna<PathBuf> {
    if let Some(dir) = env_path("BLENDER_USER_CONFIG") { return Ok(dir); }
    if let Some(dir) = env_path("BLENDER_USER_RESOURCES") { return Ok(dir.join("config")); }
    let home = || env_path("HOME").ok_or_else(|| ShimError::missing("home directory"));
    if cfg!(target_os = "macos") { Ok(home()?.join("Library/Application Support/Blender/5.3/config")) }
    else if cfg!(windows) { Ok(env_path("APPDATA").ok_or_else(|| ShimError::missing("APPDATA"))?.join("Blender Foundation/Blender/5.3/config")) }
    else { Ok(env_path("XDG_CONFIG_HOME").map_or_else(|| home().map(|p| p.join(".config")), Ok)?.join("blender/5.3/config")) }
}

pub(in super::super) fn scripts() -> Rna<PathBuf> {
    if let Some(dir) = env_path("BLENDER_USER_SCRIPTS") { return Ok(dir); }
    if let Some(dir) = env_path("BLENDER_USER_RESOURCES") { return Ok(dir.join("scripts")); }
    let cfg = config()?;
    Ok(cfg.parent().ok_or_else(|| ShimError::value("invalid Blender configuration directory"))?.join("scripts"))
}

pub(super) fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|p| !p.is_empty()).map(PathBuf::from)
}

fn result(run: &mut Run<'_>, cmd: &str, args: Value, warnings: &mut Vec<String>) -> &'static str {
    match dispatch(run, cmd, args) {
        Ok(value) => {
            if let Some(reports) = value.get("warnings").and_then(Value::as_array) {
                warnings.extend(reports.iter().filter_map(Value::as_str).map(str::to_owned));
            }
            FINISHED
        }
        Err(e) => { warnings.push(e.message); CANCELLED }
    }
}

fn startup(template: &str) -> Rna<PathBuf> {
    let cfg = config()?;
    Ok(if template.is_empty() { cfg } else { cfg.join(child(template)?) }.join("startup.blend"))
}

fn temp_folder(e: &NativeEngine) -> PathBuf {
    e.with_user_preferences(|u|Ok(u.text(u.root(),"tempdir").filter(|p| !p.is_empty()).map(PathBuf::from)))
        .ok().flatten().filter(|p| p.is_dir())
        .or_else(|| env_path("BLENDER_TEMP")).unwrap_or_else(||ba_protocol::platform::config_dir().join("autosave"))
}

fn autosave(e: &NativeEngine) -> PathBuf {
    let path = e.file_path();
    let stem = Path::new(&path).file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let process = std::process::id();
    let name = if stem.is_empty() { format!("{process}_autosave.blend") } else { format!("{stem}_{process}_autosave.blend") };
    temp_folder(e).join(name)
}

fn history_paths(raw: &str, limit: usize) -> Vec<String> {
    raw.lines().filter(|p| !p.is_empty()).take(limit).map(str::to_owned).collect()
}

fn history_limit(engine: &NativeEngine) -> Rna<usize> {
    engine.with_user_preferences(|u| Ok(u.int(u.root(),"recent_files").unwrap_or(200).max(0) as usize))
}

fn remember_file(engine: &mut NativeEngine, path: &str) -> Rna<()> {
    if !engine.screen_editor_attached() || path.is_empty() || path.contains(['\r', '\n']) { return Ok(()); }
    let limit = history_limit(engine)?;
    if limit == 0 { return Ok(()); }
    let history = config()?.join("recent-files.txt");
    let old = read_optional(&history)?;
    let list = std::iter::once(path).chain(old.lines().filter(|&entry| !entry.is_empty() && entry != path))
        .take(limit).collect::<Vec<_>>().join("\n")+"\n";
    write_user(&history, list.as_bytes())?;
    engine.set_recent_blend_files(history_paths(&list,limit));
    Ok(())
}

pub(super) fn queue(run: &mut Run<'_>, kind: &'static str, operator: &'static str, title: &'static str, mode: &'static str, path: &str, k: &Kw) {
    if run.engine.screen_editor_attached() {
        run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest {
            kind, operator, title, mode, filepath:path.to_owned(), properties:k.clone(),
        });
    }
}

pub(super) fn confirm(run: &mut Run<'_>, operator: &'static str, title: &'static str, k: &Kw) -> &'static str {
    queue(run,"CONFIRM",operator,title,"confirm","",k);
    INTERFACE
}

/// Handle the dirty document before replacing it. The pending action travels
/// with the Save dialog, so dismissing that dialog cannot resume the action.
pub(super) fn transition(
    run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>,
    operator: &'static str, title: &'static str, properties: &Kw,
) -> Rna<Option<&'static str>> {
    if !run.engine.screen_editor_attached() { return Ok(None); }
    match string(k,"save_action","")? {
        "CANCEL" => Ok(Some(CANCELLED)),
        "DISCARD" => Ok(None),
        "SAVE" => {
            let mut save=Map::new();
            if run.engine.file_path().is_empty() {
                let mut next=properties.clone();
                next.insert("save_action".into(),json!("DISCARD"));
                save.insert("__file_transition".into(),json!({"operator":operator,"properties":next}));
            }
            let status=save_before_exit(run,&save,t,w)?;
            Ok((status!=FINISHED).then_some(status))
        }
        "" => {
            if t.invoked() && run.is_dirty() {
                queue(run,"SAVE_DISCARD",operator,title,"confirm","",properties);
                Ok(Some(INTERFACE))
            } else {Ok(None)}
        }
        _ => Err(ShimError::value("save_action must be SAVE, DISCARD, or CANCEL")),
    }
}

pub(super) fn open_path(run: &mut Run<'_>, path: &str, use_scripts: bool, load_ui: bool, remember: bool, warnings: &mut Vec<String>) -> &'static str {
    if path.is_empty() {
        warnings.push("No filepath given".into());
        return CANCELLED;
    }
    let status = result(run, "session.open", json!({"path":path,"run_scripts":use_scripts,"load_ui":load_ui}), warnings);
    if status == FINISHED && remember {
        let filepath = run.engine.file_path();
        if let Err(e) = remember_file(run.engine,&filepath) { warnings.push(e.message); }
    }
    status
}

fn autoexec_allowed(run: &Run<'_>, path: &str) -> Rna<bool> {
    if path.is_empty() { return Ok(false); }
    let path=checked_path(run,"read",path,false)?;
    let Some(dir)=path.parent() else {return Ok(false);};
    let directory=format!("{}{}",dir.display(),std::path::MAIN_SEPARATOR_STR);
    run.engine.with_user_preferences(|u| {
        if u.int(u.root(),"flag").unwrap_or(1<<22)&(1<<22)!=0 {return Ok(false);}
        let denied=u.list(u.root(),"autoexec_paths").any(|id|{
            let Some(pattern)=u.text(id,"path").filter(|s|!s.is_empty()) else {return false;};
            if u.int(id,"flag").unwrap_or(0)&1!=0 {
                browser::glob_match(pattern.as_bytes(),directory.as_bytes(),cfg!(windows))
            } else if cfg!(windows) {directory.to_ascii_lowercase().starts_with(&pattern.to_ascii_lowercase())}
            else {directory.starts_with(pattern)}
        });
        Ok(!denied)
    })
}

pub(super) fn open(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let path = string(k, "filepath", "")?;
    let default_ui = !t.invoked() || use_load_ui(run.engine)?;
    let load_ui = flag(k,"load_ui",default_ui)?;
    let state=k.get("state").and_then(Value::as_i64);
    let resume_selector = state==Some(1) && run.engine.screen_editor_attached();
    let select = flag(k,"display_file_selector",true)?;
    let mut properties = k.clone();
    properties.insert("load_ui".into(),json!(load_ui));
    if t.invoked() && select { properties.insert("state".into(),json!(1)); }
    if let Some(status)=transition(run,k,t,w,"wm.open_mainfile","Save Changes Before Opening a File?",&properties)? {return Ok(status);}
    if t.invoked() || resume_selector {
        if select {
            properties.remove("save_action");
            properties.insert("state".into(),json!(2));
            properties.insert("display_file_selector".into(),json!(false));
            let fallback = run.engine.recent_blend_files().first().cloned().unwrap_or_else(||run.engine.file_path());
            let initial = if path.is_empty() { &fallback } else { path };
            browser::selector(run,t,"open",&properties);
            queue(run,"FILE_SELECTOR","wm.open_mainfile","Open Blender File","open",initial,&properties);
            return Ok(MODAL);
        }
    }
    let default_scripts=!k.contains_key("use_scripts") && (t.invoked() || state==Some(2)) && autoexec_allowed(run,path)?;
    Ok(open_path(run,path,flag(k,"use_scripts",default_scripts)?,load_ui,true,w))
}

pub(super) fn revert(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let path = run.engine.file_path();
    if path.is_empty() { return Ok(CANCELLED); }
    if let Some(status)=transition(run,k,t,w,"wm.revert_mainfile","Save Changes Before Reverting?",k)? {return Ok(status);}
    if t.invoked() && !k.contains_key("save_action") { return Ok(confirm(run,"wm.revert_mainfile","Revert to the Saved File?",k)); }
    Ok(open_path(run, &path, flag(k, "use_scripts", false)?, true, false, w))
}

pub(super) fn recover<const LAST: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let operator=if LAST {"wm.recover_last_session"} else {"wm.recover_auto_save"};
    if let Some(status)=transition(run,k,t,w,operator,"Save Changes Before Recovering a File?",k)? {return Ok(status);}
    if !LAST && (t.invoked() || k.contains_key("save_action")) && string(k,"filepath","")?.is_empty() {
        let path = autosave(run.engine);
        let mut properties=k.clone();
        properties.remove("save_action");
        queue(run,"FILE_SELECTOR",operator,"Recover Auto Save","open",&path.to_string_lossy(),&properties);
        browser::selector(run,t,"recover",&properties);
        return Ok(MODAL);
    }
    let path = if LAST { temp_folder(run.engine).join("quit.blend") }
        else { PathBuf::from(string(k, "filepath", "")?) };
    if path.as_os_str().is_empty() { return Ok(CANCELLED); }
    Ok(result(run,"session.open",json!({"path":path,"run_scripts":flag(k,"use_scripts",false)?,"recover":true}),w))
}

pub(super) fn reset(run: &mut Run<'_>, empty: bool, w: &mut Vec<String>) -> &'static str {
    result(run, "session.reset", json!({"factory_startup": !empty}), w)
}

fn use_load_ui(engine: &NativeEngine) -> Rna<bool> {
    engine.with_user_preferences(|u| Ok(u.int(u.root(),"flag").unwrap_or(0) & (1 << 23) == 0))
}

fn current_template(engine: &NativeEngine) -> Rna<String> {
    engine.with_user_preferences(|u|Ok(u.text(u.root(),"app_template").unwrap_or("").to_owned()))
}

pub(super) fn userpref<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() {
        let (operator,title) = match MODE {
            1 => ("wm.read_factory_userpref","Load Factory Preferences?"),
            2 => ("wm.save_userpref","Save Preferences?"),
            _ => ("wm.read_userpref","Load Saved Preferences?"),
        };
        return Ok(confirm(run,operator,title,k));
    }
    if MODE == 1 && flag(k,"use_factory_startup_app_template_only",false)? {
        let template = current_template(run.engine)?;
        if !template.is_empty() { run.engine.switch_app_template(&template,true,false)?; }
        return Ok(FINISHED);
    }
    if MODE == 2 {
        let path = run.engine.save_user_preferences()?;
        run.files.push(path.to_string_lossy().into_owned());
        w.push("Preferences saved".into());
    } else {
        run.engine.load_user_preferences(MODE == 1)?;
    }
    Ok(FINISHED)
}

pub(super) fn home<const FACTORY: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let operator=if FACTORY {"wm.read_factory_settings"} else {"wm.read_homefile"};
    if let Some(status)=transition(run,k,t,w,operator,"Save Changes Before Loading the Startup File?",k)? {return Ok(status);}
    if t.invoked() && FACTORY && !k.contains_key("save_action") {
        return Ok(confirm(run,operator,"Load Factory Settings?",k));
    }
    let file = string(k,"filepath","")?;
    let current = current_template(run.engine)?;
    let factory = FACTORY || flag(k,"use_factory_startup",false)?;
    let override_file = !factory && k.contains_key("filepath");
    let template = if override_file { current.as_str() } else {
        string(k,"app_template",if factory { "" } else { &current })?
    };
    let empty = flag(k,"use_empty",false)?;
    let splash = !factory && flag(k,"use_splash",false)?;
    let template_only = flag(k,"use_factory_startup_app_template_only",false)?;
    let load_ui = FACTORY || (!override_file && template != current)
        || flag(k,"load_ui",use_load_ui(run.engine)?)?;
    let path = if override_file {
        Some(PathBuf::from(file))
    } else if !template.is_empty() {
        run.engine.app_template_startup(template,factory)?
    } else if !factory {
        let path = startup("")?;
        path.is_file().then_some(path)
    } else { None };
    let status = if let Some(path) = path {
        result(run,"session.open",json!({"path":path,"load_ui":load_ui,"startup_empty":empty}),w)
    } else {
        run.engine.file_open_factory_startup(template, empty, load_ui)?;
        run.commands.factory_startup_opened();
        run.touched = true;
        run.wrote = true;
        run.replaced = Some(json!({"command": operator}));
        FINISHED
    };
    if status == FINISHED {
        if FACTORY || template != current {
            run.engine.switch_app_template(template,FACTORY,FACTORY && !template_only)?;
        }
        run.engine.file_set_filepath(None)?;
        run.clean = run.engine.checkpoint();
        if splash {
            use ba_core::dom::screen_session::{ScreenEditorOptions, ScreenEditorRequest, ScreenEditorRequestKind};
            run.engine.request_screen_editor(ScreenEditorRequest {
                kind: ScreenEditorRequestKind::Panel, name: "wm.splash".to_owned(), area: None,
                position: None, options: ScreenEditorOptions::None,
            });
        }
    }
    Ok(status)
}

pub(super) fn save<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    save_impl::<MODE>(run,k,t,w,false)
}

pub(in crate::native_script_ops) fn save_before_exit(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    save_impl::<0>(run,k,t,w,true)
}

/// What Blender's `wm_exit_ex` does with the session's files: quit.blend, then changed
/// preferences (USER_PREF_FLAG_SAVE), then the autosave, which global undo removes and which
/// otherwise becomes quit.blend.
pub(in crate::native_script_ops) fn recover_on_quit(run: &mut Run<'_>, w: &mut Vec<String>) -> Rna<()> {
    let quit = temp_folder(run.engine).join("quit.blend");
    result(run,"session.save",json!({"path":quit,"recovery":true}),w);
    // The process may end now, and the autosave below may replace this file.
    if let Err(error) = ba_core::file_source::settle() { w.push(format!("cannot write quit.blend: {error}")); }
    let (save_preferences, undo) = run.engine.with_user_preferences(|u|Ok((
        u.int(u.root(),"pref_flag").unwrap_or(1)&1!=0,
        u.int(u.root(),"uiflag").unwrap_or(1<<13)&(1<<13)!=0,
    )))?;
    if save_preferences && run.engine.user_preferences_dirty() {
        let path = run.engine.save_user_preferences()?;
        run.files.push(path.to_string_lossy().into_owned());
    }
    let autosave = autosave(run.engine);
    if autosave.is_file() {
        let done = if undo { std::fs::remove_file(&autosave) } else { std::fs::rename(&autosave,&quit) };
        if let Err(error) = done { w.push(format!("cannot clear the autosave: {error}")); }
    }
    Ok(())
}

fn save_impl<const MODE: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>, exit_prompt: bool) -> Rna<&'static str> {
    if MODE == 1 && t.invoked() { return Ok(confirm(run,"wm.save_homefile","Save Startup File?",k)); }
    if MODE == 2 && t.invoked()
        && let Some(event)=t.member_value("event").filter(|event|event.get("type").and_then(Value::as_str)==Some("TIMERAUTOSAVE"))
    {
        run.engine.session_jobs_poll()?;
        if !run.engine.screen_editor_attached() || !run.is_dirty()
            || event.get("modal").and_then(Value::as_bool)==Some(true) || !run.engine.screen_autosave_due()?
        { return Ok("PASS_THROUGH"); }
    }
    let current = run.engine.file_path();
    let mut path = match MODE {
        1 => {
            let template=current_template(run.engine)?;
            if template.is_empty() { startup("")? } else { run.engine.app_template_startup_path(&template)? }
        }
        2 => autosave(run.engine),
        _ => PathBuf::from(string(k,"filepath",&current)?),
    };
    let flags = run.engine.with_user_preferences(|u|Ok(u.int(u.root(),"flag").unwrap_or(0)))?;
    let compress = flag(k,"compress",!current.is_empty() && flags & (1 << 15) != 0)?;
    let remap = flag(k,"relative_remap",if t.invoked() { (MODE==3 || current.is_empty()) && flags & (1<<20) != 0 } else { MODE == 3 })?;
    let operator = if MODE==3 { "wm.save_as_mainfile" } else { "wm.save_mainfile" };
    if (t.invoked() || exit_prompt) && (MODE==3 || (MODE==0 && current.is_empty())) {
        let mut properties = k.clone();
        properties.insert("compress".into(),json!(compress));
        properties.insert("relative_remap".into(),json!(remap));
        if path.as_os_str().is_empty() { path = PathBuf::from("untitled.blend"); }
        let title = if MODE==3 && flag(k,"copy",false)? { "Save Copy" } else { "Save Blender File" };
        queue(run,"FILE_SELECTOR",operator,title,"save",&path.to_string_lossy(),&properties);
        browser::selector(run,t,if MODE==3 { "save_as" } else { "save" },&properties);
        return Ok(MODAL);
    }
    if path.as_os_str().is_empty() {
        w.push("Unable to save an unsaved file with an empty or unset filepath property".into());
        return Ok(CANCELLED);
    }
    // Blender schedules exit in the window event loop; a background save still returns FINISHED.
    let exit = MODE == 0 && flag(k,"exit",false)? && run.engine.screen_editor_attached();
    let incremental = flag(k,"incremental",false)?;
    if MODE==0 || MODE==3 {
        let mut name = path.as_os_str().to_os_string();
        if !path.to_string_lossy().to_ascii_lowercase().ends_with(".blend") {
            name.push(".blend");
            path=PathBuf::from(name);
        }
    }
    if incremental {
        let mut previous = path.clone();
        loop {
            let next = increment_path(&previous,1);
            if next==previous { return Err(ShimError::range("no available incremented file name")); }
            if !next.exists() { path=next; break; }
            previous=next;
        }
    }
    let copy = MODE==1 || MODE==2 || (MODE==3 && flag(k,"copy",false)?);
    if matches!(MODE,0|3) && run.engine.has_dirty_images()
        && run.engine.with_user_preferences(|u|Ok(u.int(u.root(),"save_modified_images")==Some(1)))?
        && let Some(save)=super::super::run_operator("image.save_all_modified")
        && let Err(error)=(save.body)(run,&Map::new(),t,w)
    {
        w.push(error.message);
    }
    let args = json!({
        "path":path,"copy":copy,"compress":compress,"relative_remap":remap,
        "check_existing":incremental,"recovery":MODE==2,
    });
    let status = if matches!(MODE, 0 | 3) {
        // A rejected save is an operator error, not a silent cancellation.
        let saved = dispatch(run, "session.save", args).map_err(|error| {
            let code = match error.code {
                ba_protocol::ErrorCode::InvalidState => ba_core::dom::BA_ERR_INVALID_STATE,
                ba_protocol::ErrorCode::ValidationError => ba_core::dom::BA_ERR_INVALID_ARG,
                _ => ba_core::dom::BA_ERR_BLENDER,
            };
            ShimError::new(code, ba_core::dom::RNA_ERROR, error.message)
        })?;
        if let Some(reports) = saved["warnings"].as_array() {
            w.extend(reports.iter().filter_map(Value::as_str).map(str::to_owned));
        }
        FINISHED
    } else {
        result(run, "session.save", args, w)
    };
    if status==FINISHED && !copy {
        let filepath = run.engine.file_path();
        if let Err(e) = remember_file(run.engine,&filepath) { w.push(e.message); }
        if exit {
            recover_on_quit(run,w)?;
            use ba_core::dom::screen_session::{ScreenEditorRequest,ScreenEditorRequestKind};
            run.engine.request_screen_editor(ScreenEditorRequest{
                kind:ScreenEditorRequestKind::Editor,name:"wm.quit_blender".into(),
                position:None,area:t.area,options:Default::default(),
            });
        }
    }
    if status==FINISHED && MODE==0 && let Some(next)=k.get("__file_transition") {
        let Some(operator)=next.get("operator").and_then(Value::as_str).filter(|operator|matches!(*operator,
            "wm.open_mainfile"|"wm.revert_mainfile"|"wm.recover_last_session"|"wm.recover_auto_save"|
            "wm.read_factory_settings"|"wm.read_homefile"|"project.open"|"project.close"))
        else {return Err(ShimError::value("invalid document replacement continuation"));};
        let properties=next.get("properties").and_then(Value::as_object)
            .ok_or_else(||ShimError::value("missing document replacement properties"))?;
        let body=super::super::run_operator(operator)
            .ok_or_else(||ShimError::missing("document replacement operator"))?.body;
        return body(run,properties,t,w);
    }
    Ok(status)
}

fn increment_path(path: &Path, delta: i32) -> PathBuf {
    let stem = path.file_stem().and_then(|s| s.to_str()).unwrap_or("");
    let filename = increment(stem, delta);
    let mut result = path.with_file_name(filename);
    if let Some(ext) = path.extension() {
        let mut leaf = result.file_name().unwrap_or_default().to_os_string();
        leaf.push("."); leaf.push(ext);
        result.set_file_name(leaf);
    }
    result
}

pub(super) fn increment(stem: &str, delta: i32) -> String {
    let start = stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    let digits = &stem[start..];
    let (number, width) = digits.parse::<i32>().map_or((0, 0), |n| (n, digits.len()));
    let n = number.saturating_add(delta).max(0);
    if digits.is_empty() && n == 0 { return stem.to_owned(); }
    format!("{}{n:0width$}", &stem[..start])
}

pub(super) fn clear_recent_files(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok(confirm(run,"wm.clear_recent_files","Clear Recent Files?",k)); }
    let path = config()?.join("recent-files.txt");
    let old = read_optional(&path)?;
    let mut content = String::new();
    if choice(k, "remove", "ALL", &["ALL", "MISSING"])? == "MISSING" {
        for line in old.lines().filter(|p| Path::new(p).is_file()) { content.push_str(line); content.push('\n'); }
    }
    if content!=old { write_user(&path,content.as_bytes())?; }
    let paths = history_paths(&content,history_limit(run.engine)?);
    run.engine.set_recent_blend_files(paths);
    Ok(FINISHED)
}

pub(super) fn read_history(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok(confirm(run,"wm.read_history","Reload History and Bookmarks?",k)); }
    let cfg = config()?;
    // Bookmarks are loaded from disk by the browser; recent .blend files also feed the open dialog.
    read_optional(&cfg.join("bookmarks.txt"))?;
    let content = read_optional(&cfg.join("recent-files.txt"))?;
    let paths = history_paths(&content,history_limit(run.engine)?);
    run.engine.set_recent_blend_files(paths);
    Ok(FINISHED)
}

pub(super) fn drop_blend(_: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    Ok(if t.invoked() { INTERFACE } else { CANCELLED })
}

pub(super) fn drop_import(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let files = paths(k)?;
    let Some(ext) = files.first().and_then(|p| p.extension()).and_then(|p| p.to_str()).map(str::to_ascii_lowercase) else { return Ok(CANCELLED); };
    if !files.iter().all(|p| p.extension().and_then(|s| s.to_str()).is_some_and(|s| s.eq_ignore_ascii_case(&ext))) {
        return Ok(if t.invoked() { INTERFACE } else { CANCELLED });
    }
    if ext == "spz" { return spz(run, k, t, w); }
    if !matches!(ext.as_str(), "obj"|"fbx"|"stl"|"ply"|"glb"|"gltf"|"abc"|"usd"|"usda"|"usdc"|"usdz") { return Ok(CANCELLED); }
    for file in files {
        let checked = checked_path(run, "import", &file.to_string_lossy(), false)?;
        if result(run, "asset.import", json!({"path": checked}), w) != FINISHED { return Ok(CANCELLED); }
    }
    Ok(FINISHED)
}

pub(super) fn spz(run: &mut Run<'_>, k: &Kw, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let files = paths(k)?;
    if files.is_empty() {
        if t.invoked() {
            queue(run,"FILE_SELECTOR","wm.spz_import","Import SPZ","open","",k);
            browser::selector(run,t,"spz",k);
            return Ok(MODAL);
        }
        w.push("No filepath given".into());
        return Ok(CANCELLED);
    }
    let collection = match t.collection { Some(h) => h, None => super::super::object_author::current_collection(run.engine)? };
    let mut imported = false;
    for file in files {
        let path = checked_path(run, "read_bytes", &file.to_string_lossy(), false)?;
        match crate::native_script_ops::host_io::import_spz(run.engine, &path, collection, run.max_heap_bytes) {
            Ok(()) => imported = true,
            Err(error) => w.push(format!("{}: {}", path.display(), error.message)),
        }
    }
    Ok(if imported { FINISHED } else { CANCELLED })
}

pub(super) fn paths(k: &Kw) -> Rna<Vec<PathBuf>> {
    let path = string(k, "filepath", "")?;
    let directory = string(k, "directory", "")?;
    if let Some(list) = k.get("files") {
        let list = list.as_array().ok_or_else(|| ShimError::value("files expects a collection"))?;
        if !list.is_empty() {
            return list.iter().map(|item| {
                let name = item.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("file entry expects a name"))?;
                Ok(Path::new(directory).join(child(name)?))
            }).collect();
        }
    }
    Ok(if path.is_empty() { Vec::new() } else { vec![PathBuf::from(path)] })
}

pub(super) fn open_external(run: &mut Run<'_>, k: &Kw, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let path = string(k, "filepath", "")?;
    if path.is_empty() { return Ok(CANCELLED); }
    use_external(run, Path::new(path))
}

pub(in crate::native_script_ops::ops) fn use_external(run: &Run<'_>, path: &Path) -> Rna<&'static str> {
    let path = checked_path(run, "open", &path.to_string_lossy(), false)?;
    if !path.exists() { return Ok(CANCELLED); }
    let mut cmd = if cfg!(target_os="macos") { std::process::Command::new("open") }
        else if cfg!(windows) { std::process::Command::new("explorer.exe") }
        else { std::process::Command::new("xdg-open") };
    cmd.arg(path).spawn().map_err(io)?;
    Ok(FINISHED)
}
