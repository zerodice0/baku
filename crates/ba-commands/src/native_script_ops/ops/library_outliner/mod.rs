use super::*;
use super::data_blocks::{operator_bool, operator_int, operator_string};

mod asset_files;
mod catalogs;
pub(in crate::native_script_ops) use catalogs::{studio_asset_catalogs, studio_asset_catalog_rename};
mod collections;
mod drag;
mod ids;
mod overrides;
mod previews;
mod preview_render;
mod relocation;
mod remote_assets;
pub(in crate::native_script_ops) use remote_assets::{browser_listing, read_online_asset};
mod rna_rows;
mod tree;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

fn always(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn tree_element(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    tree::tree(e, t).is_ok_and(|tree| tree.active().is_some())
}

macro_rules! op {
    ($id:literal, $keys:expr, $poll:expr, $run:expr) => { Op { id: $id, keys: $keys, poll: $poll, run: $run } };
}
macro_rules! filesel {
    ($($extra:literal),*) => {
        &["filepath", "check_existing", "filemode", "display_type", "sort_method",
          "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python",
          "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_alembic",
          "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", $($extra),*]
    };
}

pub(super) const OPS: &[Op] = &[
    op!("outliner.start_filter", &[], tree::outliner, tree::start_filter),
    op!("outliner.orphans_manage", &[], always, tree::orphans_manage),
    op!("outliner.data_operation", &["type"], rna_rows::data_poll, rna_rows::data_action),
    op!("outliner.drivers_add_selected", &[], rna_rows::poll, rna_rows::drivers::<true>),
    op!("outliner.drivers_delete_selected", &[], rna_rows::poll, rna_rows::drivers::<false>),
    op!("outliner.keyingset_add_selected", &[], rna_rows::poll, rna_rows::keying_set::<true>),
    op!("outliner.keyingset_remove_selected", &[], rna_rows::poll, rna_rows::keying_set::<false>),
    op!("ed.lib_id_fake_user_toggle", &[], always, previews::fake),
    op!("ed.lib_id_override_editable_toggle", &[], previews::override_poll, previews::override_toggle),
    op!("ed.lib_id_remove_preview", &[], previews::remove_poll, previews::remove),
    op!("ed.lib_id_unlink", &[], always, previews::unlink),
    op!("outliner.action_set", &["action"], tree_element, ids::action),
    op!("outliner.animdata_operation", &["type"], tree_element, ids::animation),
    op!("outliner.clear_filter", &[], tree::outliner, tree::clear),
    op!("outliner.collection_color_tag_set", &["color"], collections::editor, collections::color),
    op!("outliner.collection_disable", &[], collections::flag_poll::<1, true>, collections::flag::<1, true>),
    op!("outliner.collection_disable_render", &[], collections::flag_poll::<8, true>, collections::flag::<8, true>),
    op!("outliner.collection_drop", &[], tree::outliner, drag::drop::<1>),
    op!("outliner.datastack_drop", &[], tree::outliner, drag::drop::<6>),
    op!("outliner.collection_duplicate", &[], collections::editable_scene, collections::duplicate::<false>),
    op!("outliner.collection_duplicate_linked", &[], collections::editable_scene, collections::duplicate::<true>),
    op!("outliner.collection_enable", &[], collections::flag_poll::<1, false>, collections::flag::<1, false>),
    op!("outliner.collection_enable_render", &[], collections::flag_poll::<8, false>, collections::flag::<8, false>),
    op!("outliner.collection_exclude_clear", &[], collections::layer_flag_poll::<16, false>, collections::layer_flag::<16, false, true, false>),
    op!("outliner.collection_exclude_set", &[], collections::layer_flag_poll::<16, true>, collections::layer_flag::<16, true, true, false>),
    op!("outliner.collection_hide", &[], collections::layer_flag_poll::<128, true>, collections::layer_flag::<128, true, false, false>),
    op!("outliner.collection_hide_inside", &[], collections::inside, collections::layer_flag::<128, true, true, true>),
    op!("outliner.collection_hierarchy_delete", &[], collections::editable_scene, collections::hierarchy_delete),
    op!("outliner.collection_holdout_clear", &[], collections::layer_flag_poll::<32, false>, collections::layer_flag::<32, false, false, false>),
    op!("outliner.collection_holdout_set", &[], collections::layer_flag_poll::<32, true>, collections::layer_flag::<32, true, false, false>),
    op!("outliner.collection_indirect_only_clear", &[], collections::layer_flag_poll::<64, false>, collections::layer_flag::<64, false, false, false>),
    op!("outliner.collection_indirect_only_set", &[], collections::layer_flag_poll::<64, true>, collections::layer_flag::<64, true, false, false>),
    op!("outliner.collection_instance", &[], collections::editable_scene, collections::link_or_instance::<true>),
    op!("outliner.collection_isolate", &["extend"], collections::view_layer, collections::isolate),
    op!("outliner.collection_link", &[], collections::editable_scene, collections::link_or_instance::<false>),
    op!("outliner.collection_new", &["nested", "rename"], collections::editor, collections::new),
    op!("outliner.collection_objects_deselect", &[], collections::editor, collections::objects::<false>),
    op!("outliner.collection_objects_select", &[], collections::editor, collections::objects::<true>),
    op!("outliner.collection_show", &[], collections::layer_flag_poll::<128, false>, collections::layer_flag::<128, false, false, false>),
    op!("outliner.collection_show_inside", &[], collections::inside, collections::layer_flag::<128, false, true, true>),
    op!("outliner.constraint_operation", &["type"], tree::outliner, ids::stack::<false>),
    op!("outliner.delete", &["hierarchy"], tree::outliner, ids::delete),
    op!("outliner.expanded_toggle", &[], tree::outliner, tree::expansion::<0>),
    op!("outliner.hide", &["unselected"], collections::view_layer, collections::hide),
    op!("outliner.highlight_update", &[], tree::outliner_region, tree::highlight),
    op!("outliner.id_copy", &[], tree::outliner, ids::copy),
    op!("outliner.id_delete", &[], tree::outliner_region, ids::delete_id),
    op!("outliner.id_linked_relocate", &[], tree::outliner_region, relocation::outliner_id),
    op!("outliner.id_paste", &[], tree::outliner, ids::paste),
    op!("outliner.id_remap", &["id_type", "old_id", "new_id"], tree::outliner_region, ids::remap),
    op!("outliner.item_activate", &["extend", "extend_range", "deselect_all", "recurse"], tree::outliner_region, tree::activate),
    op!("outliner.item_drag_drop", &[], tree::outliner, drag::drop::<0>),
    op!("outliner.item_openclose", &["all"], tree::outliner_region, tree::expansion::<2>),
    op!("outliner.item_rename", &["use_active"], tree::outliner_region, tree::rename),
    op!("outliner.lib_relocate", &[], tree::outliner_region, relocation::outliner_lib),
    op!("outliner.liboverride_property_remove", &[], overrides::property_poll, overrides::property),
    op!("outliner.material_drop", &[], tree::outliner_region, drag::drop::<4>),
    op!("outliner.modifier_operation", &["type"], tree::outliner, ids::stack::<true>),
    op!("outliner.object_operation", &["type"], tree::outliner, ids::object),
    op!("outliner.operation", &[], tree::outliner_region, ids::operation),
    op!("outliner.parent_clear", &[], tree::outliner_region, drag::drop::<3>),
    op!("outliner.parent_drop", &[], tree::outliner_region, drag::drop::<2>),
    op!("outliner.scene_drop", &[], tree::outliner_region, drag::drop::<5>),
    op!("outliner.scene_operation", &["type"], tree::outliner, ids::scene),
    op!("outliner.scroll_page", &["up"], tree::outliner_region, tree::scroll),
    op!("outliner.select_all", &["action"], tree::outliner, tree::select_all),
    op!("outliner.select_box", &["tweak", "xmin", "xmax", "ymin", "ymax", "wait_for_input", "mode"], tree::outliner_region, tree::select_box),
    op!("outliner.select_walk", &["direction", "extend", "toggle_all"], tree::outliner, tree::select_walk),
    op!("outliner.show_active", &[], tree::outliner_region, tree::show_active),
    op!("outliner.show_hierarchy", &[], tree::outliner, tree::expansion::<3>),
    op!("outliner.show_one_level", &["open"], tree::outliner, tree::expansion::<1>),
    op!("outliner.unhide_all", &[], collections::view_layer, collections::unhide),
    op!("wm.previews_clear", &["id_type"], always, previews::clear),
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("ed.undo_redo", &[], always, super::repeat_operator),
    RunOp::new("asset.asset_download", &["asset_library_type", "asset_library_identifier", "relative_asset_identifier"], remote_assets::download_poll, remote_assets::download::<false>),
    RunOp::new("asset.assets_download", &[], remote_assets::downloads_poll, remote_assets::download::<true>),
    RunOp::new("asset.library_reload_listing", &[], remote_assets::reload_poll, remote_assets::reload),
    RunOp::new("asset.screenshot_preview", &["p1", "p2", "force_square"], asset_files::screenshot_poll, asset_files::screenshot),
    RunOp::new("asset.browse_containing_blend_file", &[], asset_files::browse_poll, asset_files::open::<true>),
    RunOp::new("asset.open_containing_blend_file", &[], asset_files::open_poll, asset_files::open::<false>),
    RunOp::new("asset.external_asset_rename", &["new_name"], asset_files::rename_poll, asset_files::rename),
    RunOp::new("asset.bundle_install", filesel!("asset_library_reference"), catalogs::bundle_poll, catalogs::bundle),
    RunOp::new("asset.catalog_delete", &["catalog_id"], catalogs::editor, catalogs::catalog::<1>),
    RunOp::new("asset.catalog_new", &["parent_path"], catalogs::editor, catalogs::catalog::<0>),
    RunOp::new("asset.catalog_redo", &[], catalogs::available::<true>, catalogs::catalog::<3>),
    RunOp::new("asset.catalog_undo", &[], catalogs::available::<false>, catalogs::catalog::<2>),
    RunOp::new("asset.catalog_undo_push", &[], catalogs::editor, catalogs::catalog::<4>),
    RunOp::new("asset.catalogs_save", &[], catalogs::dirty, catalogs::catalog::<5>),
    RunOp::new("asset.library_refresh", &["use_remote_listing", "use_shift_for_remote_listing"], catalogs::refresh_poll, catalogs::refresh),
    RunOp::new("ed.flush_edits", &[], always, previews::flush),
    RunOp::new("ed.lib_id_load_custom_preview", filesel!(), previews::custom_poll, previews::custom),
    RunOp::new("ed.lib_id_generate_preview", &[], preview_render::poll::<false>, preview_render::generate::<false>),
    RunOp::new("ed.lib_id_generate_preview_from_object", &[], preview_render::poll::<true>, preview_render::generate::<true>),
    RunOp::new("wm.previews_ensure", &[], always, preview_render::ensure),
    RunOp::new("wm.previews_batch_generate", &["directory", "files", "filter_blender", "filter_folder", "use_scenes", "use_collections", "use_objects", "use_intern_data", "use_trusted", "use_backups"], always, preview_render::batch),
    RunOp::new("outliner.id_operation", &["type"], tree_element, ids::id_operation),
    RunOp::new("outliner.lib_operation", &["type"], tree_element, relocation::outliner_operation),
    RunOp::new("outliner.liboverride_operation", &["type", "selection_set"], tree_element, overrides::operation),
    RunOp::new("outliner.liboverride_troubleshoot_operation", &["type", "selection_set"], tree_element, overrides::troubleshoot),
    RunOp::new("outliner.pack_data", &[], tree::outliner, ids::pack),
    RunOp::new("wm.id_linked_relocate", filesel!("directory", "filename", "relative_path", "hide_props_region", "id_session_uid", "link", "autoselect", "active_collection", "instance_collections", "instance_object_data", "set_fake", "use_recursive", "do_reuse_local_id", "clear_asset_data"), relocation::poll_id, relocation::wm_id),
    RunOp::new("wm.lib_relocate", filesel!("directory", "filename", "files", "relative_path", "library"), always, relocation::wm_library),
    RunOp::new("wm.previews_batch_clear", &["directory", "files", "filter_blender", "filter_folder", "use_scenes", "use_collections", "use_objects", "use_intern_data", "use_trusted", "use_backups"], always, previews::batch_clear),
];
