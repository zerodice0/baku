use super::*;
use super::super::python_runtime as runtime;
use ba_pybridge::Value as Wire;

mod extension_packages;
mod extensions;
mod native_preferences;
mod text;
mod preference;

pub(in crate::native_script_ops) use extensions::studio_packages;
pub(in crate::native_script_ops) use native_preferences::studio_lights;
pub(in crate::native_script_ops) use preference::rename_script_directory;
use super::files_presets::keyconfig;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const CONSOLE: i64 = 18;

pub(super) const OPS: &[Op] = &[];

fn resume_dialog(run:&mut Run<'_>,k:&Map<String,Value>,_:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let reply=runtime::execute(run,Wire::map([
        ("action",Wire::from("dialog")),
        ("dialog",Wire::from(arg(k,"dialog","")?)),
        ("cancel",Wire::Bool(flag(k,"cancel",false)?)),
        ("filepath",Wire::from(arg(k,"filepath","")?)),
        ("directory",Wire::from(arg(k,"directory","")?)),
        ("values",runtime::take_host(HostValue::from_json(k.get("values").unwrap_or(&Value::Null)))),
    ]))?;
    let Wire::List(status)=reply else {return Err(ShimError::invalid("invalid Python dialog result"));};
    if status.iter().any(|s|s.text()==Some(FINISHED)) {return Ok(FINISHED);}
    if status.iter().any(|s|s.text()==Some("RUNNING_MODAL")) {return Ok("RUNNING_MODAL");}
    Ok(CANCELLED)
}

macro_rules! console {
    ($id:ident, $index:literal, $poll:expr, [$($key:literal),*]) => {
        RunOp::new(concat!("console.", stringify!($id)), &[$($key),*], $poll, console_run::<$index>)
    };
}

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("script.python_file_run", &["filepath"], any, text::file),
    RunOp::new("script.execute_preset", &["filepath","menu_idname"], any, text::preset),
    RunOp::new("script.reload", &[], any, reload),
    RunOp::new("script.python_operator", &["dialog","cancel","filepath","directory","values"], any, resume_dialog),
    RunOp::new("text.run_script", &[], text::has_text, text::run_text),
    RunOp::new("text.copy", &[], text::has_text, text::copy::<false>),
    RunOp::new("text.cut", &[], text::editable, text::copy::<true>),
    RunOp::new("text.paste", &["selection"], text::editor, text::paste),
    text::open_op(),
    text::save_as_op(),
    RunOp::new("text.save", &[], text::editable, text::save),
    RunOp::new("text.reload", &[], text::editor, text::reload),
    RunOp::new("text.resolve_conflict", &["resolution"], text::conflict, text::resolve),
    RunOp::new("text.scroll", &["lines"], text::scroll_poll, text::scroll::<false>),
    RunOp::new("text.scroll_bar", &["lines"], text::scroll_poll, text::scroll::<true>),
    RunOp::new("text.cursor_set", &["x","y"], text::region, text::cursor::<false>),
    RunOp::new("text.selection_set", &[], text::region, text::cursor::<true>),
    RunOp::new("text.line_number", &[], text::region, text::line_number),
    RunOp::new("text.jump_to_file_at_point", &["filepath","line","column"], any, text::jump_file),
    RunOp::new("text.start_find", &[], text_space_poll, text::start_find),
    RunOp::new("text.autocomplete", &[], text::editable, text::autocomplete),
    RunOp::new("text.update_shader", &[], text::shader_poll, text::update_shader),
    RunOp::new("text_editor.preset_add", &["name","remove_name","remove_active"], any, text::preset_add),
    RunOp::new("preferences.addon_enable", &["module"], any, preference::addon::<0>),
    RunOp::new("preferences.addon_disable", &["module"], any, preference::addon::<1>),
    RunOp::new("preferences.addon_refresh", &[], any, preference::addon::<2>),
    RunOp::new("preferences.addon_expand", &["module"], any, preference::addon::<3>),
    RunOp::new("preferences.addon_show", &["module"], any, preference::addon::<4>),
    RunOp::new("preferences.autoexec_path_add", &[], any, preference::autoexec::<true>),
    RunOp::new("preferences.autoexec_path_remove", &["index"], any, preference::autoexec::<false>),
    RunOp::new("preferences.asset_library_add", &["directory","check_existing","filter_blender","filter_backup","filter_image","filter_movie","filter_python","filter_font","filter_sound","filter_text","filter_archive","filter_btx","filter_collada","filter_alembic","filter_usd","filter_obj","filter_volume","filter_folder","filter_blenlib","filemode","display_type","sort_method","type","name","remote_url","use_auth_token","auth_token"], any, preference::asset_library::<true>),
    RunOp::new("preferences.asset_library_remove", &["index"], preference::has_libraries, preference::asset_library::<false>),
    RunOp::new("preferences.extension_repo_add", &["type","name","remote_url","use_access_token","access_token","use_sync_on_startup","use_custom_directory","custom_directory"], any, preference::repo::<true>),
    RunOp::new("preferences.extension_repo_remove", &["index","remove_files"], preference::has_repos, preference::repo::<false>),
    RunOp::new("preferences.script_directory_add", &["directory","filter_folder"], any, preference::script_dir::<true>),
    RunOp::new("preferences.script_directory_remove", &["index"], any, preference::script_dir::<false>),
    RunOp::new("preferences.reset_default_theme", &[], any, preference::reset_theme),
    RunOp::new("extensions.package_disable", &[], any, preference::disable_theme),
    RunOp::new("extensions.package_uninstall_system", &[], never, preference::uninstall_system),
    RunOp::new("extensions.repo_sync", &["repo_directory","repo_index"], any, extensions::repo_action::<0>),
    RunOp::new("extensions.repo_sync_all", &["use_active_only"], extensions::can_online, extensions::repo_action::<1>),
    RunOp::new("extensions.repo_refresh_all", &["use_active_only"], preference::has_repos, extensions::repo_action::<2>),
    RunOp::new("extensions.repo_enable_from_drop", &["repo_index"], any, extensions::enable_drop),
    RunOp::new("extensions.repo_lock_all", &[], any, extensions::lock_action::<0>),
    RunOp::new("extensions.repo_unlock_all", &[], any, extensions::lock_action::<1>),
    RunOp::new("extensions.repo_unlock", &[], extensions::can_unlock, extensions::lock_action::<2>),
    RunOp::new("extensions.package_install", &["repo_directory","repo_index","pkg_id","enable_on_install","url","do_legacy_replace"], any, extensions::packages::<0>),
    RunOp::new("extensions.package_uninstall", &["repo_directory","repo_index","pkg_id"], any, extensions::packages::<1>),
    RunOp::new("extensions.package_install_marked", &["enable_on_install"], any, extensions::packages::<2>),
    RunOp::new("extensions.package_uninstall_marked", &[], any, extensions::packages::<3>),
    RunOp::new("extensions.package_obsolete_marked", &[], any, extensions::packages::<4>),
    RunOp::new("extensions.package_upgrade_all", &["use_active_only"], extensions::can_online, extensions::packages::<5>),
    RunOp::new("extensions.package_install_files", &["filter_glob","directory","files","filepath","repo","enable_on_install","target","overwrite","url"], any, extensions::install_files),
    RunOp::new("extensions.package_theme_enable", &["pkg_id","repo_index"], any, extensions::switch::<0>),
    RunOp::new("extensions.package_theme_disable", &["pkg_id","repo_index"], any, extensions::switch::<1>),
    RunOp::new("extensions.package_asset_library_enable", &["pkg_id","repo_index"], any, extensions::switch::<2>),
    RunOp::new("extensions.package_asset_library_disable", &["pkg_id","repo_index"], any, extensions::switch::<3>),
    RunOp::new("extensions.package_asset_library_show", &["pkg_id","repo_index"], any, extensions::switch::<4>),
    RunOp::new("extensions.package_show_settings", &["pkg_id","repo_index"], any, extensions::switch::<5>),
    RunOp::new("extensions.status_clear", &[], any, extensions::status::<false>),
    RunOp::new("extensions.status_clear_errors", &[], any, extensions::status::<true>),
    RunOp::new("extensions.package_mark_set", &["pkg_id","repo_index"], any, extensions::mark::<0>),
    RunOp::new("extensions.package_mark_clear", &["pkg_id","repo_index"], any, extensions::mark::<1>),
    RunOp::new("extensions.package_mark_set_all", &[], any, extensions::mark::<2>),
    RunOp::new("extensions.package_mark_clear_all", &[], any, extensions::mark::<3>),
    RunOp::new("extensions.package_show_set", &["pkg_id","repo_index"], any, extensions::mark::<4>),
    RunOp::new("extensions.package_show_clear", &["pkg_id","repo_index"], any, extensions::mark::<5>),
    RunOp::new("extensions.userpref_tags_set", &["value","data_path"], any, extensions::browser::<0>),
    RunOp::new("extensions.userpref_show_for_update", &[], any, extensions::browser::<1>),
    RunOp::new("extensions.userpref_show_package", &["extension_id"], any, extensions::browser::<2>),
    RunOp::new("extensions.userpref_allow_online", &[], any, extensions::browser::<3>),
    RunOp::new("extensions.userpref_allow_online_popup", &[], any, extensions::browser::<4>),
    RunOp::new("extensions.userpref_show_online", &[], any, extensions::browser::<5>),
    RunOp::new("preferences.addon_install", &["overwrite","enable_on_install","target","filepath","filter_folder","filter_python","filter_glob"], any, native_preferences::install_addon),
    RunOp::new("preferences.addon_remove", &["module"], any, native_preferences::remove_addon),
    RunOp::new("preferences.app_template_install", &["overwrite","filepath","filter_folder","filter_glob"], any, native_preferences::install_archive::<true>),
    RunOp::new("preferences.theme_install", &["overwrite","filepath","filter_folder","filter_glob"], any, native_preferences::install_theme),
    RunOp::new("preferences.copy_prev", &[], native_preferences::previous_poll, native_preferences::copy_previous),
    RunOp::new("preferences.clear_filter", &[], native_preferences::filter_poll, native_preferences::filter::<false>),
    RunOp::new("preferences.start_filter", &[], native_preferences::filter_poll, native_preferences::filter::<true>),
    RunOp::new("preferences.extension_url_drop", &["url"], any, native_preferences::drop_url),
    RunOp::new("preferences.associate_blend", &[], native_preferences::associate_poll, native_preferences::associate::<true>),
    RunOp::new("preferences.unassociate_blend", &[], native_preferences::associate_poll, native_preferences::associate::<false>),
    RunOp::new("preferences.keyconfig_activate", &["filepath"], any, native_preferences::keyconfigs::<0>),
    RunOp::new("preferences.keyconfig_import", &["filepath","filter_folder","filter_text","filter_python","keep_original"], any, native_preferences::keyconfigs::<1>),
    RunOp::new("preferences.keyconfig_export", &["all","filepath","filter_folder","filter_text","filter_python"], any, native_preferences::keyconfigs::<2>),
    RunOp::new("preferences.keyconfig_remove", &[], native_preferences::keyconfig_remove_poll, native_preferences::keyconfigs::<3>),
    RunOp::new("preferences.keyconfig_test", &[], any, native_preferences::keyconfigs::<4>),
    RunOp::new("preferences.keymap_restore", &["all"], any, keyconfig::edits::<0>),
    RunOp::new("preferences.keyitem_add", &[], any, keyconfig::edits::<1>),
    RunOp::new("preferences.keyitem_remove", &["item_id"], keyconfig::has_context, keyconfig::edits::<2>),
    RunOp::new("preferences.keyitem_restore", &["item_id"], keyconfig::has_context, keyconfig::edits::<3>),
    RunOp::new("preferences.studiolight_install", &["files","directory","filter_folder","filter_glob","type"], any, native_preferences::studio_light::<0>),
    RunOp::new("preferences.studiolight_new", &["filename"], any, native_preferences::studio_light::<1>),
    RunOp::new("preferences.studiolight_uninstall", &["index"], any, native_preferences::studio_light::<2>),
    RunOp::new("preferences.studiolight_copy_settings", &["index"], any, native_preferences::studio_light::<3>),
    console!(autocomplete, 0, console_poll, []),
    console!(banner, 1, console_poll, []),
    console!(clear, 2, console_poll, ["scrollback", "history"]),
    console!(clear_line, 3, console_poll, []),
    console!(copy, 4, console_copy_poll, ["delete"]),
    console!(copy_as_script, 5, console_poll, []),
    console!(delete, 6, console_poll, ["type"]),
    console!(execute, 7, console_poll, ["interactive"]),
    console!(history_append, 8, console_poll, ["text", "current_character", "remove_duplicates"]),
    console!(history_cycle, 9, console_poll, ["reverse"]),
    console!(indent, 10, console_poll, []),
    console!(indent_or_autocomplete, 11, console_poll, []),
    console!(insert, 12, console_poll, ["text"]),
    console!(language, 13, console_poll, ["language"]),
    console!(move, 14, console_poll, ["type", "select"]),
    console!(paste, 15, console_poll, ["selection"]),
    console!(scrollback_append, 16, console_poll, ["text", "type"]),
    console!(select_all, 17, console_poll, []),
    console!(select_set, 18, console_poll, []),
    console!(select_word, 19, console_poll, []),
    console!(unindent, 20, console_poll, []),
];

fn any(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn never(_: &NativeEngine, _: &Targets, _: &str) -> bool { false }
fn text_space_poll(e: &NativeEngine,t: &Targets,_:&str) -> bool { text::space(e,t).is_some() }

fn arg<'a>(k: &'a Map<String,Value>, name: &str, default: &'a str) -> Rna<&'a str> {
    match k.get(name) {
        None => Ok(default),
        Some(value) => value.as_str().ok_or_else(|| ShimError::value(format!("'{name}' expects a string"))),
    }
}
fn flag(k: &Map<String,Value>, name: &str, default: bool) -> Rna<bool> {
    match k.get(name) {
        None => Ok(default),
        Some(value) => value.as_bool().ok_or_else(|| ShimError::value(format!("'{name}' expects a boolean"))),
    }
}
fn integer(k: &Map<String,Value>, name: &str, default: i64) -> Rna<i64> {
    match k.get(name) {
        None => Ok(default),
        Some(value) => value.as_i64().ok_or_else(|| ShimError::value(format!("'{name}' expects a whole number"))),
    }
}

fn status(s: &str) -> Rna<&'static str> {
    match s {
        "FINISHED" => Ok(FINISHED), "CANCELLED" => Ok(CANCELLED),
        "INTERFACE" => Ok("INTERFACE"), "PASS_THROUGH" => Ok("PASS_THROUGH"),
        _ => Err(ShimError::invalid("Python operator returned an invalid status")),
    }
}

fn execute(run: &mut Run<'_>, request: Wire) -> Rna<&'static str> {
    let value = runtime::execute(run,request)?;
    status(value.text().unwrap_or(""))
}

fn reload(run: &mut Run<'_>, _: &Map<String,Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    execute(run,Wire::map([("action", "reload".into())]))
}

fn console_space(e: &NativeEngine,t:&Targets) -> Option<Handle> {
    t.area_space(e).and_then(|(ty,h)| (ty==CONSOLE).then_some(h))
        .or_else(||t.member("space_data").filter(|&h| e.value(h).is_ok_and(|v|v.ty()=="SpaceConsole")))
}
fn console_poll(e: &NativeEngine,t:&Targets,_:&str) -> bool { console_space(e,t).is_some() }
fn console_copy_poll(e:&NativeEngine,t:&Targets,_:&str) -> bool {
    console_space(e,t).is_some_and(|h|e.value(h).is_ok_and(|v|v.int("sel_start")!=v.int("sel_end")))
}

const CONSOLE_IDS: &[&str] = &["autocomplete", "banner", "clear", "clear_line", "copy", "copy_as_script", "delete", "execute", "history_append", "history_cycle", "indent", "indent_or_autocomplete", "insert", "language", "move", "paste", "scrollback_append", "select_all", "select_set", "select_word", "unindent"];

fn console_run<const OP:usize>(run:&mut Run<'_>, k:&Map<String,Value>, t:&Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space=console_space(run.engine,t).ok_or_else(|| ShimError::missing("no Console editor"))?;
    let key=format!("{}:{}",run.engine.doc_generation(),space.old());
    let old=run.engine.value(space)?;
    let lang=old.string("language").to_owned();
    let height=old.int("line_height").max(8);
    let prompt=old.string("prompt").to_owned();
    let selection=[old.int("sel_start"),old.int("sel_end")];
    let mut request=std::collections::BTreeMap::new();
    if run.commands.python_session().is_none_or(|s| !s.consoles.contains(&key)) {
        let list = |history| run.engine.console_lines(space,history).map(|lines| Wire::List(lines.into_iter().map(|row| {
            Wire::List(vec![row.text.into(),Wire::Int(row.cursor.into()),Wire::Int(row.kind.into())])
        }).collect()));
        request.insert("history".into(),list(true)?);
        request.insert("scrollback".into(),list(false)?);
    }
    let mut props = k.iter().map(|(k,v)|(k.clone(),runtime::take_host(HostValue::from_json(v)))).collect::<std::collections::BTreeMap<_,_>>();
    if let Some(event)=t.member_value("event") {props.insert("event".into(),runtime::take_host(HostValue::from_json(event)));}
    props.insert("char_width".into(),Wire::Int((height*3/5).max(1)));
    props.insert("line_height".into(),Wire::Int(height));
    if let Some(region)=t.region.and_then(|r|run.engine.value(r).ok()) {
        props.insert("region_width".into(),Wire::Int(region.int("winx")));
        props.insert("scroll_y".into(),Wire::Int(region.float("v2d.cur.ymin") as i64));
    }
    request.extend([
        ("action".into(),"console".into()), ("id".into(), CONSOLE_IDS[OP].into()), ("space".into(), key.into()),
        ("language".into(),lang.into()), ("kwargs".into(),Wire::Map(props)),
        ("prompt".into(),prompt.into()), ("selection".into(),Wire::List(selection.into_iter().map(Wire::Int).collect())),
    ]);
    let result=runtime::execute(run,Wire::Map(request))?;
    let Some([out,Wire::Text(language),Wire::Int(start),Wire::Int(end),history,Wire::Bool(clear),output])=result.as_list() else {
        return Err(ShimError::invalid("invalid console response"));
    };
    let decode = |value: &Wire| -> Rna<Vec<ba_core::dom::ConsoleLine>> {
        value.as_list().ok_or_else(|| ShimError::invalid("invalid console rows"))?.iter().map(|row| {
            let Some([Wire::Text(text), Wire::Int(cursor), Wire::Int(kind)]) = row.as_list() else {
                return Err(ShimError::invalid("invalid console row"));
            };
            Ok(ba_core::dom::ConsoleLine { text: text.clone(), cursor: *cursor as i32, kind: *kind as i32 })
        }).collect()
    };
    let history=match history { Wire::Null => None, _ => Some(decode(history)?) };
    run.engine.console_update(space,language,[*start as i32,*end as i32],history.as_deref(),*clear,&decode(output)?)?;
    status(out.text().unwrap_or(""))
}
