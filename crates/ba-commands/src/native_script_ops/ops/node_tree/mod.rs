use super::*;
use super::data_blocks::{operator_bool, operator_string};
use super::node_edit::{cursor, deselect, editable, finite_vec2, has_tree, make_node, node_region, nodes_selected, space, tree, window_region};

mod add;
mod composite;
mod editor;
pub(super) use editor::translate as translate_nodes;
mod extras;
pub(super) use extras::resolve_asset;
mod insert;
mod interface;
pub(super) use interface::make_frame;
mod link_search;
pub(in crate::native_script_ops) use link_search::studio_link_search;
mod links;
mod osl;
mod render_cache;
mod select;
pub(super) use select::region_select;
mod swap;
mod sync;
mod viewer;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const PASS_THROUGH: &str = "PASS_THROUGH";
const CANCELLED_PASS: &str = "CANCELLED|PASS_THROUGH";
const FINISHED_PASS: &str = "FINISHED|PASS_THROUGH";
const ID_KEYS: &[&str] = &["name", "session_uid"];
const PATH_KEYS: &[&str] = &["path", "cursor"];
const BOX_KEYS: &[&str] = &["xmin", "xmax", "ymin", "ymax", "wait_for_input"];
const ASSET_KEYS: &[&str] = &["asset_library_type", "asset_library_identifier", "relative_asset_identifier"];
const PICK_KEYS: &[&str] = &["extend", "deselect", "toggle", "deselect_all", "select_passthrough", "location", "socket_select", "clear_viewer"];

pub(super) const OPS: &[Op] = &[
    Op { id: "node.activate_viewer", keys: &[], poll: has_tree, run: viewer::op::<0> },
    Op { id: "node.add_collection", keys: ID_KEYS, poll: add::id_poll::<1>, run: add::from_id::<1> },
    Op { id: "node.add_group", keys: &["name", "session_uid", "show_datablock_in_node"], poll: add::standard, run: add::group },
    Op { id: "node.add_group_input_node", keys: &["only_selected_sockets", "all_panel_contents"], poll: add::group_input_poll, run: add::group_input },
    Op { id: "node.add_import_node", keys: &["directory", "files"], poll: add::id_poll::<0>, run: add::import },
    Op { id: "node.add_mask", keys: ID_KEYS, poll: add::id_poll::<3>, run: add::from_id::<3> },
    Op { id: "node.add_material", keys: ID_KEYS, poll: add::id_poll::<2>, run: add::from_id::<2> },
    Op { id: "node.add_object", keys: ID_KEYS, poll: add::id_poll::<0>, run: add::from_id::<0> },
    Op { id: "node.add_reroute", keys: PATH_KEYS, poll: editable, run: links::gesture::<2> },
    Op { id: "node.attach", keys: &[], poll: editable, run: editor::attach },
    Op { id: "node.backimage_fit", keys: &[], poll: editor::backdrop_poll, run: editor::backdrop::<0> },
    Op { id: "node.backimage_move", keys: &[], poll: editor::backdrop_poll, run: editor::backdrop::<2> },
    Op { id: "node.backimage_zoom", keys: &["factor", "use_mouse_pos"], poll: editor::backdrop_poll, run: editor::backdrop::<1> },
    Op { id: "node.clear_viewer_border", keys: &[], poll: compositor, run: editor::viewer_border::<true> },
    Op { id: "node.comment_edit", keys: &["use_active"], poll: editable, run: editor::comment },
    Op { id: "node.connect_to_output", keys: &["run_in_geometry_nodes"], poll: viewer::output_poll, run: viewer::connect },
    Op { id: "node.cryptomatte_layer_add", keys: &[], poll: compositor_editable, run: editor::crypto::<true> },
    Op { id: "node.cryptomatte_layer_remove", keys: &[], poll: compositor_editable, run: editor::crypto::<false> },
    Op { id: "node.deactivate_viewer", keys: &[], poll: has_tree, run: viewer::op::<1> },
    Op { id: "node.default_group_width_set", keys: &[], poll: editor::width_poll, run: editor::group_width },
    Op { id: "node.find_node", keys: &[], poll: has_tree, run: interface::find },
    Op { id: "node.gltf_settings_node_operator", keys: &[], poll: interface::gltf_poll, run: interface::gltf },
    Op { id: "node.duplicate_compositing_modifier_node_group", keys: &[], poll: extras::sequencer_modifier_poll, run: extras::duplicate_compositor_modifier },
    Op { id: "node.group_edit", keys: &["exit"], poll: editor::group_active, run: editor::group_edit::<false> },
    Op { id: "node.group_enter_exit", keys: &[], poll: editor::group_active, run: editor::group_edit::<true> },
    Op { id: "node.group_separate", keys: &["type"], poll: add::standard, run: editor::separate },
    Op { id: "node.interface_item_make_panel_toggle", keys: &[], poll: editor::toggle_poll::<false>, run: editor::toggle_panel::<false> },
    Op { id: "node.interface_item_unlink_panel_toggle", keys: &[], poll: editor::toggle_poll::<true>, run: editor::toggle_panel::<true> },
    Op { id: "node.join_named", keys: &["NODE_OT_join", "WM_OT_call_panel"], poll: editable, run: interface::join_named },
    Op { id: "node.join_nodes", keys: &[], poll: editable, run: editor::join },
    Op { id: "node.link", keys: &["detach", "drag_start", "inside_padding", "outside_padding", "speed_ramp", "max_speed", "delay", "zoom_influence"], poll: editable, run: links::drag },
    Op { id: "node.link_drag_operation_test", keys: &["find_link_operations", "link_operation_index"], poll: link_search::poll, run: link_search::run::<false> },
    Op { id: "node.link_search", keys: &["link_operation_index"], poll: link_search::poll, run: link_search::run::<true> },
    Op { id: "node.link_make", keys: &["replace"], poll: editable, run: links::make },
    Op { id: "node.link_viewer", keys: &[], poll: viewer::link_poll, run: links::link_viewer },
    Op { id: "node.links_cut", keys: PATH_KEYS, poll: editable, run: links::gesture::<0> },
    Op { id: "node.links_mute", keys: PATH_KEYS, poll: editable, run: links::gesture::<1> },
    Op { id: "node.new_geometry_node_group_tool", keys: &[], poll: extras::tool_poll, run: extras::tool },
    Op { id: "node.node_copy_color", keys: &[], poll: editable, run: editor::copy_color },
    Op { id: "node.options_toggle", keys: &[], poll: has_tree, run: editor::toggle_options::<false> },
    Op { id: "node.preview_toggle", keys: &[], poll: compositor, run: editor::toggle_options::<true> },
    Op { id: "node.resize", keys: &[], poll: editable, run: editor::resize },
    Op { id: "node.select", keys: PICK_KEYS, poll: has_tree, run: select::pick },
    Op { id: "node.select_grouped", keys: &["extend", "type"], poll: has_tree, run: select::grouped },
    Op { id: "node.select_lasso", keys: &["tweak", "path", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius", "mode", "action"], poll: node_region, run: select::lasso },
    Op { id: "node.select_link_viewer", keys: &["NODE_OT_select", "NODE_OT_link_viewer"], poll: viewer::link_poll, run: links::select_viewer },
    Op { id: "node.select_linked_from", keys: &[], poll: has_tree, run: select::linked::<true> },
    Op { id: "node.select_linked_to", keys: &[], poll: has_tree, run: select::linked::<false> },
    Op { id: "node.select_same_type_step", keys: &["prev"], poll: has_tree, run: select::same_type },
    Op { id: "node.sockets_sync", keys: &["node_name"], poll: editable, run: sync::run },
    Op { id: "node.swap_empty_group", keys: &["settings"], poll: swap::poll, run: swap::group::<false> },
    Op { id: "node.swap_node", keys: &["settings", "type", "visible_output"], poll: swap::poll, run: swap::node },
    Op { id: "node.swap_typed_bundle", keys: &["settings"], poll: swap::poll, run: swap::group::<true> },
    Op { id: "node.swap_zone", keys: &["settings", "offset", "input_node_type", "output_node_type", "add_default_geometry_link"], poll: swap::poll, run: swap::zone },
    Op { id: "node.toggle_viewer", keys: &[], poll: has_tree, run: viewer::op::<2> },
    Op { id: "node.tree_path_parent", keys: &["parent_tree_index"], poll: editor::nested, run: editor::parent },
    Op { id: "node.view_all", keys: &[], poll: node_region, run: select::frame::<false> },
    Op { id: "node.view_selected", keys: &[], poll: node_region, run: select::frame::<true> },
    Op { id: "node.viewer_border", keys: BOX_KEYS, poll: compositor, run: editor::viewer_border::<false> },
    Op { id: "node.viewer_shortcut_get", keys: &["viewer_index"], poll: viewer::viewer_poll, run: viewer::shortcut::<false> },
    Op { id: "node.viewer_shortcut_set", keys: &["viewer_index"], poll: viewer::viewer_poll, run: viewer::shortcut::<true> },
    Op { id: "scene.add_compositor_effect_menu", keys: &[], poll: interface::effect_menu_poll, run: interface::effect_menu },
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("node.node_color_preset_add", &["name", "remove_name", "remove_active"], |_, _, _| true, extras::color_preset),
    RunOp::new("node.backimage_sample", &[], node_region, composite::sample),
    RunOp::new("node.read_viewlayers", &[], compositor, composite::read_layers),
    RunOp::new("node.render_changed", &[], compositor, composite::render_changed),
    RunOp::new("node.add_group_asset", ASSET_KEYS, add::standard, extras::asset_group),
    RunOp::new("node.add_image", &["filepath", "directory", "files", "name", "session_uid", "relative_path", "hide_props_region", "check_existing", "display_type", "sort_method", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode", "show_multiview", "use_multiview"], add::image_poll, add::image),
    RunOp::new("node.shader_script_update", &[], osl::poll, osl::run),
    RunOp::new("node.insert_offset", &[], editable, insert::offset),
    RunOp::new("node.translate_attach", &["TRANSFORM_OT_translate", "NODE_OT_attach"], editable, insert::translate::<false>),
    RunOp::new("node.translate_attach_remove_on_cancel", &["TRANSFORM_OT_translate", "NODE_OT_attach"], editable, insert::translate::<true>),
    RunOp::new("node.swap_group_asset", ASSET_KEYS, swap::poll, swap::asset),
];

fn active(e: &NativeEngine, t: &Targets, graph: Handle) -> Rna<Option<Handle>> {
    Ok(t.member("node").or(t.active_node).or(e.node_tree_active_get(graph)?))
}

fn event_point(t: &Targets, end: bool) -> Rna<Option<[f32; 2]>> {
    let Some(event) = t.member_value("event") else { return Ok(None); };
    let fields = if end { ["end_mouse_region_x", "end_mouse_region_y"] } else { ["mouse_region_x", "mouse_region_y"] };
    let [x, y] = fields.map(|k| event.get(k).and_then(Value::as_f64));
    match (x, y) {
        (Some(x), Some(y)) if (x as f32).is_finite() && (y as f32).is_finite() => Ok(Some([x as f32, y as f32])),
        (None, None) => {
            let point = event.get("path").and_then(Value::as_array).and_then(|p| if end { p.last() } else { p.first() });
            let Some(point) = point else { return Ok(None); };
            let at = ["x", "y"].map(|name| point.get(name).and_then(Value::as_f64).map(|n| n as f32).filter(|n| n.is_finite()));
            if let [Some(x), Some(y)] = at { Ok(Some([x, y])) }
            else { Err(ShimError::value("event path coordinates must be finite pairs")) }
        }
        _ => Err(ShimError::value("event mouse coordinates must be finite pairs")),
    }
}

fn compositor(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    has_tree(e, t, mode) && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| v.string("idname") == "CompositorNodeTree")
}

fn compositor_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool { editable(e, t, mode) && compositor(e, t, mode) }

fn viewer_size(e: &NativeEngine) -> Rna<Option<(f32, f32)>> {
    if let Some(size) = e.editor_viewer_size() { return Ok(Some(size)); }
    let Ok(image) = e.find(Kind::Image, "Viewer Node") else { return Ok(None); };
    let v = e.value(image)?;
    let (width, height) = (v.int("gen_x"), v.int("gen_y"));
    Ok((width > 0 && height > 0).then_some((width as f32, height as f32)))
}
