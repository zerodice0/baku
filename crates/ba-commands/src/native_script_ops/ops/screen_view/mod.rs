use super::*;
use ba_core::dom::screen_fields::ScreenField as Field;
use glam::Vec2;

mod buttons;
mod eyedroppers;
mod gizmos;
mod host;
mod layout;
mod list_entries;
mod modal;
mod navigation;
pub(in crate::native_script_ops) use navigation::update_region_view;
mod overrides;
mod placement;
mod selection;
pub(super) mod snap;
mod ui;
mod view2d;
mod view_items;
mod widgets;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const INTERFACE: &str = "INTERFACE";

macro_rules! op {
    ($id:literal, $module:ident :: $body:ident $(::<$arg:literal>)?, $poll:path $(, $key:literal)*) => {
        Op { id: $id, keys: &[$($key),*], poll: $poll, run: $module::$body $(::<$arg>)? }
    };
}

pub(super) const OPS: &[Op] = &[
    op!("gizmogroup.gizmo_select", gizmos::select, gizmos::poll, "extend", "deselect", "toggle", "deselect_all", "select_passthrough"),
    op!("gizmogroup.gizmo_tweak", gizmos::tweak, gizmos::poll),
    op!("ui.eyedropper_color", eyedroppers::sample::<0>, eyedroppers::regular_poll, "prop_data_path"),
    op!("ui.eyedropper_depth", eyedroppers::sample::<1>, eyedroppers::regular_poll, "prop_data_path"),
    op!("ui.eyedropper_id", eyedroppers::sample::<2>, eyedroppers::binding_poll),
    op!("ui.eyedropper_bone", eyedroppers::sample::<3>, eyedroppers::bone_poll),
    op!("ui.eyedropper_driver", eyedroppers::sample::<4>, eyedroppers::driver_poll, "mapping_type"),
    op!("ui.eyedropper_colorramp", eyedroppers::ramp::<false>, eyedroppers::ramp_poll),
    op!("ui.eyedropper_colorramp_point", eyedroppers::ramp::<true>, eyedroppers::ramp_poll),
    op!("ui.eyedropper_grease_pencil_color", eyedroppers::grease, eyedroppers::grease_poll, "mode", "material_mode"),
    op!("ui.assign_default_button", buttons::assign_default, buttons::assign_poll),
    op!("ui.reset_default_button", buttons::reset, buttons::reset_poll, "all"),
    op!("ui.copy_to_selected_button", buttons::copy_selected, buttons::copy_selected_poll, "all"),
    op!("ui.jump_to_target_button", buttons::jump, buttons::jump_poll),
    op!("ui.override_add_button", overrides::property::<true>, overrides::property_poll::<true>, "all"),
    op!("ui.override_remove_button", overrides::property::<false>, overrides::property_poll::<false>, "all"),
    op!("ui.override_idtemplate_reset", overrides::template_reset::<false>, overrides::template_poll::<false>),
    op!("ui.override_idtemplate_clear", overrides::template_reset::<true>, overrides::template_poll::<false>),
    op!("ui.region_start_filter", widgets::region_filter::<false>, widgets::region_filter_poll),
    op!("ui.region_clear_filter", widgets::region_filter::<true>, widgets::clear_filter_poll),
    op!("ui.list_start_filter", widgets::list_filter, widgets::list_poll),
    op!("ui.view_start_filter", widgets::view_filter, widgets::view_poll),
    op!("ui.view_scroll", widgets::view_scroll::<0>, widgets::view_poll),
    op!("ui.view_item_page_scroll", widgets::view_scroll::<1>, widgets::view_poll, "scroll_direction"),
    op!("ui.view_item_focus", widgets::view_scroll::<2>, widgets::view_poll),
    op!("ui.view_item_select", view_items::act::<0>, view_items::poll, "wait_to_deselect_others", "use_select_on_click", "mouse_x", "mouse_y", "extend", "range_select"),
    op!("ui.view_item_navigate", view_items::act::<1>, view_items::poll, "direction"),
    op!("ui.view_item_rename", view_items::act::<2>, view_items::poll),
    op!("ui.view_item_delete", view_items::act::<3>, view_items::poll),
    op!("ui.view_drop", view_items::act::<4>, view_items::poll),
    op!("uilist.entry_add", list_entries::list_entry::<0>, always, "list_path", "active_index_path"),
    op!("uilist.entry_remove", list_entries::list_entry::<1>, always, "list_path", "active_index_path"),
    op!("uilist.entry_move", list_entries::list_entry::<2>, always, "list_path", "active_index_path", "direction"),
    op!("ui.unset_property_button", buttons::unset, buttons::region_poll),
    op!("ui.button_string_clear", buttons::clear_string, buttons::region_poll),
    op!("ui.copy_as_driver_button", buttons::copy_as_driver, buttons::driver_input_poll),
    op!("ui.copy_driver_to_selected_button", buttons::copy_drivers, buttons::selected_drivers_poll, "all"),
    op!("ui.drop_name", buttons::name_drop, buttons::name_drop_poll, "string"),
    op!("ui.drop_material", buttons::material_drop, buttons::material_drop_poll, "name", "session_uid"),
    op!("screen.area_split", layout::split, layout::editable_screen, "direction", "factor", "cursor"),
    op!("screen.area_join", layout::join, layout::editable_screen, "source_xy", "target_xy"),
    op!("screen.edge_merge", layout::edge_merge, layout::editable_screen, "cursor"),
    op!("screen.area_close", layout::close, layout::editable_area),
    op!("screen.area_swap", layout::swap, layout::editable_screen, "cursor"),
    op!("screen.area_move", layout::move_edge, layout::editable_screen, "x", "y", "delta", "snap"),
    op!("screen.header_toggle_menus", layout::header_menus, layout::has_area),
    op!("screen.region_toggle", layout::region_toggle, layout::region_editable, "region_type"),
    op!("screen.region_flip", layout::region_flip, layout::region_editable),
    op!("screen.animation_play", layout::play, layout::has_screen, "reverse", "sync"),
    op!("screen.animation_cancel", layout::cancel, layout::has_screen, "restore_frame"),
    op!("screen.animation_pause", layout::pause, layout::has_screen),
    op!("screen.animation_step", layout::animation_step, layout::has_screen),
    op!("screen.new", layout::screen_action::<0>, ui::window_poll),
    op!("screen.screen_set", layout::screen_action::<1>, layout::has_screen, "delta"),
    op!("screen.screen_full_area", layout::full_area::<false>, layout::full_area_poll, "use_hide_panels"),
    op!("screen.back_to_previous", layout::full_area::<true>, layout::has_screen),
    op!("screen.space_type_set_or_cycle", layout::space_type, layout::space_type_poll, "space_type"),
    op!("screen.delete", layout::screen_action::<2>, always),
    op!("screen.workspace_cycle", layout::cycle_workspace, layout::has_screen, "direction"),
    op!("workspace.scene_pin_toggle", layout::pin_scene, layout::has_workspace),
    op!("workspace.duplicate", layout::workspace_duplicate, layout::has_workspace),
    op!("workspace.delete", layout::workspace_delete::<false>, layout::has_workspace),
    op!("workspace.delete_all_others", layout::workspace_delete::<true>, layout::has_workspace),
    op!("workspace.reorder_to_front", layout::workspace_reorder::<false>, layout::has_workspace),
    op!("workspace.reorder_to_back", layout::workspace_reorder::<true>, layout::has_workspace),
    op!("view2d.pan", view2d::pan, view2d::poll, "deltax", "deltay"),
    op!("view2d.edge_pan", view2d::edge_pan, view2d::edge_pan_poll, "inside_padding", "outside_padding", "speed_ramp", "max_speed", "delay", "zoom_influence"),
    op!("view2d.ndof", view2d::ndof, view2d::initialized),
    op!("view2d.scroller_activate", view2d::scroller, view2d::scroller_poll),
    op!("view2d.smoothview", view2d::smooth, view2d::initialized, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    op!("view2d.reset", view2d::reset, view2d::initialized),
    op!("view2d.scroll_down", view2d::scroll::<0>, view2d::poll, "deltax", "deltay", "page"),
    op!("view2d.scroll_up", view2d::scroll::<1>, view2d::poll, "deltax", "deltay", "page"),
    op!("view2d.scroll_left", view2d::scroll::<2>, view2d::poll, "deltax", "deltay"),
    op!("view2d.scroll_right", view2d::scroll::<3>, view2d::poll, "deltax", "deltay"),
    op!("view2d.zoom", view2d::zoom, view2d::zoomable, "deltax", "deltay", "use_cursor_init"),
    op!("view2d.zoom_in", view2d::zoom_step::<true>, view2d::zoomable, "zoomfacx", "zoomfacy"),
    op!("view2d.zoom_out", view2d::zoom_step::<false>, view2d::zoomable, "zoomfacx", "zoomfacy"),
    op!("view2d.zoom_border", view2d::zoom_border, view2d::zoomable, "xmin", "xmax", "ymin", "ymax", "zoom_out", "wait_for_input"),
    op!("view3d.view_axis", navigation::axis, navigation::view_poll, "type", "align_active", "relative"),
    op!("view3d.view_orbit", navigation::orbit, navigation::view_poll, "type", "angle"),
    op!("view3d.view_pan", navigation::pan_step, navigation::location_poll, "type"),
    op!("view3d.move", navigation::pan, navigation::location_poll, "use_cursor_init"),
    op!("view3d.zoom", navigation::zoom, navigation::zoom_poll, "delta", "mx", "my", "use_cursor_init"),
    op!("view3d.dolly", navigation::dolly, navigation::dolly_poll, "delta", "mx", "my", "use_cursor_init"),
    op!("view3d.view_roll", navigation::roll::<false>, navigation::view_poll, "angle", "type"),
    op!("view3d.view_roll_set", navigation::roll::<true>, navigation::view_poll, "angle"),
    op!("view3d.view_persportho", navigation::perspective, navigation::view_poll),
    op!("view3d.view_camera", navigation::camera, navigation::view_poll),
    op!("view3d.view_flip", navigation::flip, navigation::camera_poll, "direction"),
    op!("view3d.view_center_camera", navigation::frame_camera::<false>, navigation::camera_poll),
    op!("view3d.zoom_camera_1_to_1", navigation::frame_camera::<true>, navigation::camera_poll),
    op!("view3d.view_center_cursor", navigation::center_cursor, navigation::location_poll),
    op!("view3d.view_center_pick", navigation::center_pick, navigation::location_poll),
    op!("view3d.view_center_lock", navigation::center_lock, navigation::offset_lock_poll),
    op!("view3d.view_lock_clear", navigation::view_lock::<false>, navigation::view_poll),
    op!("view3d.view_lock_to_active", navigation::view_lock::<true>, navigation::view_poll),
    op!("view3d.toggle_shading", navigation::shading, navigation::space_poll, "type"),
    op!("view3d.toggle_xray", navigation::xray, navigation::space_poll),
    op!("view3d.toggle_matcap_flip", navigation::matcap, always),
    op!("view3d.render_border", navigation::render_border::<false>, navigation::view_poll, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    op!("view3d.clear_render_border", navigation::render_border::<true>, navigation::space_poll),
    op!("screen.region_quadview", navigation::quad, navigation::view_poll),
    op!("screen.quadview_size", layout::quad_resize, layout::has_area),
    op!("screen.region_scale", layout::region_scale, layout::has_area),
    op!("screen.spacedata_cleanup", layout::cleanup_spaces, ui::window_poll),
    op!("view3d.clip_border", navigation::clip_border, navigation::clip_poll, "xmin", "xmax", "ymin", "ymax", "wait_for_input"),
    op!("view3d.rotate", navigation::rotate, navigation::rotation_poll, "use_cursor_init"),
    op!("view3d.zoom_border", navigation::zoom_border, navigation::zoom_poll, "xmin", "xmax", "ymin", "ymax", "wait_for_input", "zoom_out"),
    op!("view3d.fly", modal::navigate::<0>, navigation::view_poll),
    op!("view3d.interactive_add", placement::place, placement::poll, "primitive_type", "plane_origin_base", "plane_origin_depth", "plane_aspect_base", "plane_aspect_depth", "wait_for_input"),
    op!("view3d.vr_location_scouting_capture_review", modal::capture_review, modal::capture_poll),
    op!("view3d.smoothview", modal::smooth, navigation::space_poll),
    op!("view3d.snap_selected_to_active", snap::active, navigation::space_poll),
    op!("view3d.select_menu", selection::object_menu, always, "name", "extend", "deselect", "toggle"),
    op!("view3d.bone_select_menu", selection::bone_menu, always, "name", "extend", "deselect", "toggle"),
    op!("view3d.walk", modal::navigate::<1>, navigation::view_poll),
    op!("view3d.navigate", modal::navigate::<2>, navigation::space_poll),
    op!("view3d.ndof_orbit", modal::ndof::<0>, navigation::space_poll),
    op!("view3d.ndof_orbit_zoom", modal::ndof::<1>, navigation::space_poll),
    op!("view3d.ndof_pan", modal::ndof::<2>, navigation::space_poll),
    op!("view3d.ndof_all", modal::ndof::<3>, navigation::space_poll),
    op!("view3d.ruler_add", modal::ruler, navigation::view_poll),
    op!("view3d.ruler_remove", modal::ruler_remove, navigation::view_poll),
    op!("view3d.object_mode_pie_or_toggle", ui::object_mode_or_pie, navigation::space_poll),
    op!("view3d.cursor3d", navigation::cursor, navigation::view_poll, "use_depth", "orientation"),
    op!("view3d.transform_gizmo_set", navigation::gizmo, navigation::space_poll, "type", "extend"),
    op!("view3d.view_all", navigation::frame::<false>, navigation::view_poll, "use_all_regions", "center"),
    op!("view3d.view_selected", navigation::frame::<true>, navigation::zoom_poll, "use_all_regions"),
    op!("view3d.localview", navigation::local, navigation::space_poll, "frame_selected"),
    op!("view3d.localview_remove_from", navigation::remove_local, navigation::remove_local_poll),
    op!("view3d.camera_to_view", navigation::align_camera, navigation::camera_object_poll),
    op!("view3d.camera_to_view_selected", navigation::fit_camera_selection, navigation::scene_editable),
    op!("view3d.drop_world", navigation::drop_world, navigation::scene_editable, "name", "session_uid"),
    op!("view3d.camera_background_image_remove", navigation::background_remove, navigation::background_remove_poll, "index"),
    op!("view3d.select", selection::click, navigation::space_poll, "extend", "deselect", "toggle", "deselect_all", "select_passthrough", "center", "enumerate", "object", "location"),
    op!("view3d.select_box", selection::gesture::<0>, selection::poll, "xmin", "xmax", "ymin", "ymax", "wait_for_input", "mode"),
    op!("view3d.select_circle", selection::gesture::<1>, selection::poll, "x", "y", "radius", "wait_for_input", "mode"),
    op!("view3d.select_lasso", selection::gesture::<2>, selection::poll, "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius", "mode"),
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("ui.copy_data_path_button", &["full_path"], buttons::path_poll, buttons::copy_data_path),
    RunOp::new("ui.copy_python_command_button", &[], buttons::operator_poll, buttons::copy_command),
    RunOp::new("ui.button_execute", &["skip_depressed"], always, buttons::execute_button),
    RunOp::new("ui.editsource",&[],always,host::edit_source),
    RunOp::new("ui.drop_color",&["color","gamma","has_alpha"],buttons::region_poll,buttons::color_drop),
    RunOp::new("ui.reloadtranslation",&[],always,host::reload_translation),
    RunOp::new("ui.override_idtemplate_make", &[], overrides::template_poll::<true>, overrides::template_make),
    RunOp::new("wm.call_menu", &["name"], ui::window_poll, ui::menu),
    RunOp::new("wm.call_menu_pie", &["name"], ui::window_poll, ui::pie),
    RunOp::new("wm.call_panel", &["name", "keep_open", "auto_keymap"], ui::window_poll, ui::panel),
    RunOp::new("wm.call_asset_shelf_popover", &["name"], always, ui::popover),
    RunOp::new("wm.search_menu", &[], ui::window_poll, ui::search_menu),
    RunOp::new("wm.search_operator", &[], ui::window_poll, ui::search_operator),
    RunOp::new("wm.search_single_menu", &["menu_idname", "initial_query"], ui::window_poll, ui::search_single_menu),
    RunOp::new("wm.context_menu_enum", &["data_path"], always, ui::enum_menu::<false>),
    RunOp::new("wm.context_pie_enum", &["data_path"], always, ui::enum_menu::<true>),
    RunOp::new("wm.url_open", &["url"], always, ui::url),
    RunOp::new("wm.url_open_preset", &["type"], always, ui::url_preset),
    RunOp::new("wm.doc_view", &["doc_id"], always, ui::doc),
    RunOp::new("wm.splash", &[], ui::window_poll, ui::splash),
    RunOp::new("wm.splash_about", &[], ui::window_poll, ui::about),
    RunOp::new("screen.region_context_menu", &[], layout::has_area, ui::region_menu),
    RunOp::new("screen.area_options", &[], layout::editable_screen, ui::area_options),
    RunOp::new("screen.userpref_show", &["section"], layout::has_screen, ui::userpref),
    RunOp::new("screen.project_settings_show", &["section"], layout::has_screen, ui::project_settings),
    RunOp::new("screen.drivers_editor_show", &[], layout::has_screen, ui::drivers),
    RunOp::new("screen.info_log_show", &[], layout::has_screen, ui::info_log),
    RunOp::new("workspace.add", &[], ui::window_poll, ui::workspace_add),
    RunOp::new("workspace.append_activate", &["idname","filepath"], always, layout::workspace_append),
    RunOp::new("view3d.camera_background_image_add", &["filepath","relative_path","name","session_uid"], navigation::background_add_poll, navigation::background_add),
];

fn always(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

fn event_point(t: &Targets, end: bool) -> Option<Vec2> {
    let event = t.member_value("event")?;
    let axes = if end { ["end_mouse_region_x", "end_mouse_region_y"] } else { ["mouse_region_x", "mouse_region_y"] };
    Some(Vec2::new(event.get(axes[0])?.as_f64()? as f32, event.get(axes[1])?.as_f64()? as f32))
}

fn drag(t: &Targets) -> Option<Vec2> { Some(event_point(t, true)? - event_point(t, false)?) }

fn int_vector<const N: usize>(k: &Map<String, Value>, key: &str, default: [i32; N]) -> Rna<[i32; N]> {
    let Some(value) = k.get(key) else { return Ok(default); };
    let mut out = [0; N];
    let values = value.as_array().filter(|items| items.len() == N)
        .ok_or_else(|| ShimError::value(format!("'{key}' expects {N} integer values")))?;
    for (out, value) in out.iter_mut().zip(values) {
        *out = value.as_i64().and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| ShimError::value(format!("'{key}' expects integer values")))?;
    }
    Ok(out)
}
