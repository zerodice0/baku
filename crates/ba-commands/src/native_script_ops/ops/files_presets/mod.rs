use super::*;
use super::data_blocks::{operator_bool as flag, operator_int as integer, operator_string as string};
use std::{fs, io::Write, path::{Path, PathBuf}};

pub(in crate::native_script_ops) mod browser;
pub(in crate::native_script_ops) use super::library_outliner::{studio_asset_catalogs,studio_asset_catalog_rename};
pub(super) use browser::select_volume;
pub(in crate::native_script_ops) mod builtin;
mod buttons;
pub(in crate::native_script_ops) mod keyconfig;
pub(in crate::native_script_ops) mod keyconfig_literal;
mod media;
pub(in crate::native_script_ops) mod presets;
pub(in crate::native_script_ops) mod project;
pub(super) mod session;
pub(in crate::native_script_ops) mod studio_templates;
mod trash;
pub(in crate::native_script_ops) mod ui_presets;

type Kw = Map<String, Value>;
const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const INTERFACE: &str = "INTERFACE";
const MODAL: &str = "RUNNING_MODAL";

fn any(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn window(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.member("window").is_some() || e.items(Kind::WindowManager).into_iter().any(|h| e.value(h).is_ok_and(|v| v.ptr("windows.first") != 0))
}

fn choice<'a>(k: &'a Kw, key: &str, default: &'a str, options: &[&str]) -> Rna<&'a str> {
    let v = string(k,key,default)?;
    if options.contains(&v) { Ok(v) } else { Err(ShimError::value(format!("invalid {key} {v:?}"))) }
}

fn io(e: impl std::fmt::Display) -> ShimError { ShimError::value(e.to_string()) }
fn child(s: &str) -> Rna<&str> {
    if s.is_empty() || s == "." || s == ".." || s.contains(['/', '\\', '\0']) || Path::new(s).has_root() {
        Err(ShimError::value(format!("invalid file name {s:?}")))
    } else { Ok(s) }
}
fn resolve_blender(path: &str, engine: &NativeEngine) -> PathBuf {
    if let Some(relative) = path.strip_prefix("//") {
        let file = engine.file_path();
        if let Some(dir) = Path::new(&file).parent().filter(|p| p.is_absolute()) { return dir.join(relative); }
        PathBuf::from(relative)
    } else { PathBuf::from(path) }
}
pub(super) fn checked_path(run: &Run<'_>, op: &str, path: &str, write: bool) -> Rna<PathBuf> {
    let expanded = run.engine.blender_project().filter(|_|path.contains(['{','}'])).map(|project|project.resolve_path_template(path)).transpose()?;
    checked_resolved_path(run,op,&resolve_blender(expanded.as_deref().unwrap_or(path),run.engine),write)
}
fn checked_resolved_path(run: &Run<'_>, op: &str, path: &Path, write: bool) -> Rna<PathBuf> {
    let name = path.to_string_lossy();
    let resolved = run.jail.resolve(op,&name,write).map_err(io)?;
    if write {
        let root = run.jail.root.as_ref().ok_or_else(|| ShimError::missing("file write root"))?;
        if &resolved == root { return Err(ShimError::value("cannot modify the script root itself")); }
        crate::native_script_ops::fs::refuse_protected_write(op,&name,&resolved,root).map_err(|e| io(e.message))?;
    }
    Ok(resolved)
}
fn read_optional(path: &Path) -> Rna<String> {
    match fs::read_to_string(path) {
        Ok(body) => Ok(body),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(String::new()),
        Err(e) => Err(io(e)),
    }
}
fn write_user(path: &Path, bytes: &[u8]) -> Rna<()> {
    write_file(path,bytes,false).map(|_| ())
}
fn create_user(path: &Path, bytes: &[u8]) -> Rna<bool> { write_file(path,bytes,true) }
fn write_file(path: &Path, bytes: &[u8], exclusive: bool) -> Rna<bool> {
    let dir = path.parent().ok_or_else(|| ShimError::value("file has no parent directory"))?;
    fs::create_dir_all(dir).map_err(io)?;
    let mut temp = tempfile::NamedTempFile::new_in(dir).map_err(io)?;
    temp.write_all(bytes).map_err(io)?;
    if exclusive {
        match temp.persist_noclobber(path) {
            Ok(_) => Ok(true),
            Err(e) if e.error.kind() == std::io::ErrorKind::AlreadyExists => Ok(false),
            Err(e) => Err(io(e.error)),
        }
    } else {
        temp.persist(path).map_err(|e| io(e.error))?;
        Ok(true)
    }
}

macro_rules! file_keys {
    ($($key:literal),* $(,)?) => { &[
        "hide_props_region", "check_existing", "filter_blender", "filter_backup", "filter_image",
        "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text",
        "filter_archive", "filter_btx", "filter_alembic", "filter_usd", "filter_obj",
        "filter_volume", "filter_folder", "filter_blenlib", "filemode", "display_type", "sort_method",
        $($key),*
    ] }
}
macro_rules! preset_keys {
    ($($key:literal),* $(,)?) => { &["name", "remove_name", "remove_active", $($key),*] }
}

pub(super) const OPS: &[Op] = &[];
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("buttons.clear_filter",&[],buttons::poll,buttons::search::<true>),
    RunOp::new("buttons.context_menu",&[],buttons::poll,buttons::menu),
    RunOp::new("buttons.directory_browse",file_keys!("directory","relative_path"),buttons::browse_poll::<true>,buttons::browse::<true>),
    RunOp::new("buttons.file_browse",file_keys!("filepath","relative_path","filter_glob"),buttons::browse_poll::<false>,buttons::browse::<false>),
    RunOp::new("buttons.start_filter",&[],buttons::poll,buttons::search::<false>),
    RunOp::new("buttons.toggle_pin",&[],buttons::poll,buttons::pin),
    RunOp::new("camera.preset_add",preset_keys!("use_focal_length"),any,presets::add::<0>),
    RunOp::new("camera.safe_areas_preset_add",preset_keys!(),any,presets::add::<1>),
    RunOp::new("clip.camera_preset_add",preset_keys!("use_focal_length"),any,presets::add::<2>),
    RunOp::new("clip.track_color_preset_add",preset_keys!(),any,presets::add::<3>),
    RunOp::new("clip.tracking_settings_preset_add",preset_keys!(),any,presets::add::<4>),
    RunOp::new("cloth.preset_add",preset_keys!(),any,presets::add::<5>),
    RunOp::new("file.bookmark_add",&[],browser::browsing,browser::bookmarks::<0>),
    RunOp::new("file.bookmark_cleanup",&[],browser::browsing,browser::bookmarks::<2>),
    RunOp::new("file.bookmark_delete",&["index"],browser::browsing,browser::bookmarks::<1>),
    RunOp::new("file.bookmark_move",&["direction"],browser::bookmarks_move_poll,browser::bookmarks::<3>),
    RunOp::new("file.cancel",&[],browser::selecting,browser::execute::<1>),
    RunOp::new("file.delete",&[],browser::can_delete,browser::delete),
    RunOp::new("file.directory_new",&["directory","open","confirm"],browser::browsing,browser::new_directory),
    RunOp::new("file.edit_directory_path",&[],browser::active,browser::view::<3>),
    RunOp::new("file.execute",&[],browser::browsing,browser::execute::<0>),
    RunOp::new("file.external_operation",&["operation"],any,browser::external),
    RunOp::new("file.filenum",&["increment"],browser::saving,browser::view::<1>),
    RunOp::new("file.filepath_drop",&["filepath"],browser::browsing,browser::navigate::<4>),
    RunOp::new("file.find_missing_files",file_keys!("directory","find_all"),any,media::find),
    RunOp::new("file.hidedot",&[],browser::browsing,browser::view::<0>),
    RunOp::new("file.highlight",&[],browser::active,browser::select::<3>),
    RunOp::new("file.mouse_execute",&[],browser::browsing,browser::execute::<2>),
    RunOp::new("file.next",&[],browser::browsing,browser::navigate::<2>),
    RunOp::new("file.parent",&[],browser::browsing,browser::navigate::<0>),
    RunOp::new("file.previous",&[],browser::browsing,browser::navigate::<1>),
    RunOp::new("file.refresh",&[],browser::browsing,browser::refresh),
    RunOp::new("file.rename",&[],browser::browsing,browser::rename),
    RunOp::new("file.report_missing_files",&[],any,media::report),
    RunOp::new("file.reset_recent",&[],browser::browsing,browser::bookmarks::<4>),
    RunOp::new("file.select",&["wait_to_deselect_others","use_select_on_click","mouse_x","mouse_y","extend","fill","open","deselect_all","only_activate_if_selected","pass_through"],browser::region,browser::select::<0>),
    RunOp::new("file.select_all",&["action"],browser::active,browser::select::<5>),
    RunOp::new("file.select_bookmark",&["dir"],browser::browsing,browser::navigate::<3>),
    RunOp::new("file.select_box",&["xmin","xmax","ymin","ymax","wait_for_input","mode"],browser::active,browser::select::<1>),
    RunOp::new("file.select_walk",&["direction","extend","fill"],browser::active,browser::select::<2>),
    RunOp::new("file.smoothscroll",&[],browser::active,browser::view::<5>),
    RunOp::new("file.sort_column_ui_context",&[],browser::active,browser::select::<4>),
    RunOp::new("file.start_filter",&[],browser::active,browser::view::<2>),
    RunOp::new("file.unpack_all",&["method"],any,media::unpack::<false>),
    RunOp::new("file.unpack_item",&["method","id_name","id_type"],any,media::unpack::<true>),
    RunOp::new("file.view_selected",&[],browser::active,browser::view::<4>),
    RunOp::new("node.node_color_preset_add",preset_keys!(),any,presets::add::<6>),
    RunOp::new("particle.hair_dynamics_preset_add",preset_keys!(),any,presets::add::<7>),
    RunOp::new("project.asset_library_add",file_keys!("directory","name","remote_url","type"),project::active,project::add_library),
    RunOp::new("project.asset_library_remove",&["index"],project::library,project::remove_library),
    RunOp::new("project.close",&["skip_save_check","save_action"],project::active,project::close),
    RunOp::new("project.config_save",&[],project::active,project::save),
    RunOp::new("project.new",&["name","directory","update_directory_from_name","existing_directory"],project::inactive,project::new),
    RunOp::new("project.open",file_keys!("directory","skip_save_check","save_action"),any,project::open),
    RunOp::new("project.splash_image_clear",&[],project::artwork,project::splash::<true>),
    RunOp::new("project.splash_image_create",file_keys!("filepath","show_multiview","use_multiview"),project::active,project::splash::<false>),
    RunOp::new("project.variable_add",&["variable_type"],project::active,project::variables::<0>),
    RunOp::new("project.variable_move",&["direction"],project::variable,project::variables::<2>),
    RunOp::new("project.variable_remove",&[],project::variable,project::variables::<1>),
    RunOp::new("render.color_management_white_balance_preset_add",preset_keys!(),any,presets::add::<8>),
    RunOp::new("render.cycles_integrator_preset_add",preset_keys!(),any,presets::add::<9>),
    RunOp::new("render.cycles_performance_preset_add",preset_keys!(),any,presets::add::<10>),
    RunOp::new("render.cycles_sampling_preset_add",preset_keys!(),any,presets::add::<11>),
    RunOp::new("render.cycles_viewport_sampling_preset_add",preset_keys!(),any,presets::add::<12>),
    RunOp::new("render.eevee_raytracing_preset_add",preset_keys!(),any,presets::add::<13>),
    RunOp::new("scene.freestyle_module_open",&["filepath","make_internal"],media::freestyle_poll,media::freestyle),
    RunOp::new("scene.gltf2_action_filter_refresh",&[],any,|r,_,_,_| {
        r.engine.refresh_gltf_action_filter()?;
        Ok(FINISHED)
    }),
    RunOp::new("scene.gpencil_brush_preset_add",preset_keys!(),any,presets::add::<14>),
    RunOp::new("scene.gpencil_material_preset_add",preset_keys!(),any,presets::add::<15>),
    RunOp::new("sequencer.text_strip_style_preset_add",preset_keys!(),any,presets::add::<16>),
    RunOp::new("wm.clear_recent_files",&["remove"],any,session::clear_recent_files),
    RunOp::new("wm.clear_recent_projects",&["remove"],any,project::clear_recent),
    RunOp::new("wm.drop_blend_file",&["filepath","use_scripts"],any,session::drop_blend),
    RunOp::new("wm.drop_import_file",&["directory","files"],any,session::drop_import),
    RunOp::new("wm.interface_theme_preset_add",preset_keys!(),any,ui_presets::theme::<0>),
    RunOp::new("wm.interface_theme_preset_remove",preset_keys!(),any,ui_presets::theme::<1>),
    RunOp::new("wm.interface_theme_preset_save",preset_keys!(),any,ui_presets::theme::<2>),
    RunOp::new("wm.keyconfig_preset_add",preset_keys!(),any,ui_presets::keyconfig::<false>),
    RunOp::new("wm.keyconfig_preset_remove",preset_keys!(),any,ui_presets::keyconfig::<true>),
    RunOp::new("wm.open_mainfile",file_keys!("filepath","load_ui","use_scripts","display_file_selector","state","save_action"),any,session::open),
    RunOp::new("wm.operator_preset_add",preset_keys!("operator"),any,presets::operator),
    RunOp::new("wm.path_open",&["filepath"],any,session::open_external),
    RunOp::new("wm.read_factory_settings",&["app_template","use_empty","use_factory_startup_app_template_only","save_action"],any,session::home::<true>),
    RunOp::new("wm.read_factory_userpref",&["use_factory_startup_app_template_only"],any,session::userpref::<1>),
    RunOp::new("wm.read_userpref",&[],any,session::userpref::<0>),
    RunOp::new("wm.save_userpref",&[],any,session::userpref::<2>),
    RunOp::new("wm.read_history",&[],any,session::read_history),
    RunOp::new("wm.read_homefile",&["filepath","load_ui","use_splash","use_factory_startup","use_factory_startup_app_template_only","app_template","use_empty","save_action"],any,session::home::<false>),
    RunOp::new("wm.revert_mainfile",&["use_scripts","save_action"],session::saved,session::revert),
    RunOp::new("wm.save_auto_save",&[],any,session::save::<2>),
    RunOp::new("wm.save_homefile",&[],any,session::save::<1>),
    RunOp::new("wm.save_mainfile",file_keys!("filepath","compress","relative_remap","exit","incremental","show_save_modified_images_dialog","__file_transition"),any,session::save::<0>),
    RunOp::new("wm.save_as_mainfile",file_keys!("filepath","compress","relative_remap","copy","show_save_modified_images_dialog"),any,session::save::<3>),
    RunOp::new("wm.recover_last_session",&["use_scripts","save_action"],any,session::recover::<true>),
    RunOp::new("wm.recover_auto_save",file_keys!("filepath","use_scripts","save_action"),any,session::recover::<false>),
    RunOp::new("wm.spz_import",file_keys!("filepath","directory","files","filter_glob"),window,session::spz),
];
