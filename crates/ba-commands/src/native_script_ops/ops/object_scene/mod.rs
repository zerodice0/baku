use super::*;
use super::object_author::{flag, text};

mod cache;
pub(in crate::native_script_ops) use cache::file_object_paths;
mod collections;
mod collection_io;
mod mesh;
mod view;
mod bakes;
mod ocean;
mod volume;
pub(super) use volume::import as import_volume;

pub(super) const OPS: &[Op] = &[
    Op { id: "object.duplicate", keys: &["linked", "mode"], poll: object_mode, run: duplicate_objects },
    Op { id: "collection.objects_add_active", keys: &["collection"], poll: object_mode, run: collections::add_active },
    Op { id: "object.collection_objects_select", keys: &[], poll: object_mode, run: collections::select },
    Op { id: "object.collection_remove", keys: &[], poll: object_mode, run: collections::remove },
    Op { id: "object.light_linking_unlink_from_collection", keys: &[], poll: active_editable, run: collections::light_unlink },
    Op { id: "object.link_to_collection", keys: &["collection_uid", "is_new", "new_collection_name"], poll: collections::move_poll, run: |e, a, t, w| collections::link_move(e, a, t, w, false) },
    Op { id: "object.move_to_collection", keys: &["collection_uid", "is_new", "new_collection_name"], poll: collections::move_poll, run: |e, a, t, w| collections::link_move(e, a, t, w, true) },
    Op { id: "object.hide_collection", keys: &["collection_index", "toggle", "extend"], poll: always, run: hide_collection },
    Op { id: "object.hide_view_clear", keys: &["select"], poll: hide_poll, run: |e, a, t, _| hide_objects(e, t, true, flag(a, "select", true)?) },
    Op { id: "object.hide_view_set", keys: &["unselected"], poll: hide_poll, run: |e, a, t, _| hide_objects(e, t, false, flag(a, "unselected", false)?) },
    Op { id: "object.shape_key_retime", keys: &[], poll: shape_key_poll, run: |e, _, t, _| Ok(status(e.object_shape_key_retime(require_active(e, t)?)?)) },
    Op { id: "object.explode_refresh", keys: &["modifier"], poll: |e, t, _| modifier_poll(e, t, "ExplodeModifierData"), run: explode_refresh },
    Op { id: "object.unlink_data", keys: &[], poll: always, run: unlink_data },
    Op { id: "object.add_modifier_menu", keys: &[], poll: modifier_menu_poll, run: |_, _, t, _| Ok(if t.invoked() { "INTERFACE" } else { "PASS_THROUGH" }) },
    Op { id: "object.vertex_group_smooth", keys: &["group_select_mode", "factor", "repeat", "expand"], poll: mesh::weights_poll, run: mesh::smooth_weights },
    Op { id: "object.datalayout_transfer", keys: &["modifier", "data_type", "use_delete", "layers_select_src", "layers_select_dst"], poll: mesh::layout_poll, run: mesh::transfer_layout },
    Op { id: "object.modifier_convert", keys: &["modifier"], poll: |e, t, _| modifier_poll(e, t, ""), run: mesh::modifier_convert },
    Op { id: "object.drop_named_material", keys: &["name", "session_uid"], poll: |e, t, m| object_mode(e, t, m) && view_space(e, t).is_some(), run: view::drop_material },
    Op { id: "object.drop_geometry_nodes", keys: &["session_uid", "show_datablock_in_modifier"], poll: |e, t, _| view_space(e, t).is_some(), run: view::drop_geometry },
    Op { id: "object.transform_to_mouse", keys: &["name", "session_uid", "matrix", "drop_x", "drop_y"], poll: object_mode, run: view::transform_to_mouse },
    Op { id: "object.transform_axis_target", keys: &[], poll: view::region_poll, run: view::transform_axis_target },
    Op { id: "object.voxel_size_edit", keys: &[], poll: view::voxel_poll, run: view::voxel_size },
    Op { id: "object.lightprobe_cache_free", keys: &["subset"], poll: bakes::probe_poll, run: bakes::probe_free },
];
const CACHE_FILE_KEYS: &[&str] = &["filepath", "relative_path", "filter_blender", "filter_backup",
    "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_archive",
    "filter_btx", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder",
    "filter_blenlib", "filemode", "display_type", "sort_method"];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("object.volume_import", &["filepath", "directory", "files", "relative_path", "use_sequence_detection", "hide_props_region", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode", "display_type", "sort_method", "align", "location", "rotation", "scale"], always, volume::import),
    RunOp::new("cachefile.open", CACHE_FILE_KEYS, always, cache::open),
    RunOp::new("cachefile.layer_add", CACHE_FILE_KEYS, always, cache::layer_add),
    RunOp::new("cachefile.layer_move", &["direction"], always, cache::layer_move),
    RunOp::new("cachefile.layer_remove", &[], always, cache::layer_remove),
    RunOp::new("cachefile.reload", &[], always, cache::reload),
    RunOp::new("collection.export_all", &[], collection_io::export_poll, collection_io::export_all),
    RunOp::new("collection.exporter_export", &["index"], collection_io::export_poll, collection_io::export_one),
    RunOp::new("collection.importer_import", &[], collection_io::import_poll, |r, a, t, w| collection_io::import(r, a, t, w, false)),
    RunOp::new("collection.importer_reload", &[], collection_io::import_poll, |r, a, t, w| collection_io::import(r, a, t, w, true)),
    RunOp::new("wm.collection_export_all", &[], |e, _, _| e.view_layer().is_ok(), collection_io::export_view_layer),
    RunOp::new("object.empty_image_add", &["filepath", "relative_path", "hide_props_region", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_blenlib", "filemode", "display_type", "sort_method", "show_multiview", "use_multiview", "name", "session_uid", "align", "location", "rotation", "scale", "background"], view::region_poll, view::empty_image_add),
    RunOp::new("object.transfer_mode", &["use_flash_on_transfer"], view::transfer_mode_poll, view::transfer_mode),
    RunOp::new("object.multires_reshape", &["modifier"], mesh::multires_poll, mesh::reshape),
    RunOp::new("object.multires_unsubdivide", &["modifier"], mesh::multires_poll, |r, a, t, w| mesh::rebuild(r, a, t, w, true)),
    RunOp::new("object.multires_rebuild_subdiv", &["modifier"], mesh::multires_poll, |r, a, t, w| mesh::rebuild(r, a, t, w, false)),
    RunOp::new("object.geometry_node_bake_pack_single", &["name", "session_uid", "modifier_name", "bake_id"], active_editable, bakes::pack_node),
    RunOp::new("object.geometry_node_bake_unpack_single", &["name", "session_uid", "modifier_name", "bake_id", "method"], active_editable, bakes::unpack_node),
    RunOp::new("object.ocean_bake", &["modifier", "free"], |e, t, _| modifier_poll(e, t, "OceanModifierData"), ocean::bake),
    RunOp::new("object.lightprobe_cache_bake", &["subset"], bakes::probe_poll, bakes::probe_bake),
    RunOp::new("object.camera_custom_update", &[], bakes::camera_poll, bakes::camera_update),
];

fn duplicate_objects(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    const MODES: &[&str] = &[
        "INIT", "DUMMY", "TRANSLATION", "ROTATION", "RESIZE", "SKIN_RESIZE", "TOSPHERE",
        "SHEAR", "BEND", "SHRINKFATTEN", "TILT", "TRACKBALL", "PUSHPULL", "CREASE",
        "VERTEX_CREASE", "MIRROR", "BONE_SIZE", "BONE_ENVELOPE", "BONE_ENVELOPE_DIST",
        "CURVE_SHRINKFATTEN", "MASK_SHRINKFATTEN", "BONE_ROLL", "TIME_TRANSLATE", "TIME_SLIDE",
        "TIME_SCALE", "TIME_EXTEND", "BWEIGHT", "ALIGN", "EDGESLIDE", "SEQSLIDE", "GPENCIL_OPACITY",
    ];
    // The duplicate macro passes mode to its transform step; duplicate's exec does not use it.
    choice(args, "mode", "TRANSLATION", MODES)?;
    super::duplicate(e, flag(args, "linked", false)?, t, None)
}

pub(super) fn mesh_transfer_poll(e: &NativeEngine, t: &Targets) -> bool { mesh::layout_poll(e, t, "") }

fn always(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn status(changed: bool) -> &'static str { if changed { "FINISHED" } else { "CANCELLED" } }
fn object_mode(e: &NativeEngine, _: &Targets, mode: &str) -> bool { mode == "OBJECT" && e.view_layer().is_ok() }
fn active_editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0))
}
fn shape_key_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| {
        v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0 && v.follow("data").is_some_and(|data| {
            data.ptr("id.lib") == 0 && data.ptr("id.override_library") == 0
        })
    }))
}
fn require_active(e: &NativeEngine, t: &Targets) -> Rna<Handle> { super::object_author::require_active(e, t) }
fn view_space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).filter(|(ty, _)| *ty == 1).map(|(_, space)| space)
        .or_else(|| t.member("space_data").filter(|&h| e.value(h).is_ok_and(|s| s.ty() == "View3D")))
}
fn hide_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    view_space(e, t).is_some() || collections::outliner_poll(e, t)
}
fn hide_objects(e: &mut NativeEngine, t: &Targets, reveal: bool, option: bool) -> Rna<&'static str> {
    Ok(status(e.object_hide_view(e.view_layer()?, view_space(e, t), reveal, option)?))
}
fn hide_collection(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(index) = a.get("collection_index").and_then(Value::as_i64).and_then(|i| usize::try_from(i).ok()) else {
        return Ok(if t.invoked() || t.member_value("event").is_some() { "INTERFACE" } else { "CANCELLED" });
    };
    let shift = t.member_value("event").and_then(|v| v.get("shift")).and_then(Value::as_bool).unwrap_or(false);
    Ok(status(e.object_isolate_collection(e.view_layer()?, view_space(e, t), index, flag(a, "extend", shift)?, flag(a, "toggle", false)?)?))
}
fn modifier_menu_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.member("space_data").or_else(|| t.area_space(e).map(|(_, space)| space))
        .is_some_and(|h| e.value(h).is_ok_and(|v| v.ty() == "SpaceButs" && v.int("mainb") == 10))
}
fn modifier_poll(e: &NativeEngine, t: &Targets, kind: &str) -> bool {
    active_editable(e, t, "") && t.member("modifier").is_none_or(|h| {
        e.value(h).is_ok_and(|v| (kind.is_empty() || v.ty() == kind) && (v.int("modifier.flag") & 1 != 0
            || t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|row| row.ptr("id.override_library") == 0))))
    })
}
fn named_modifier(e: &NativeEngine, a: &Map<String, Value>, t: &Targets, ob: Handle, kind: &str) -> Rna<Option<Handle>> {
    let name = text(a, "modifier", "")?;
    if name.is_empty() {
        return Ok(t.member("modifier").filter(|&h| h.owner() == ob.old() && e.value(h).is_ok_and(|m| kind.is_empty() || m.ty() == kind)));
    }
    Ok(e.collection_items(ob, "modifiers")?.into_iter().find(|&h| e.value(h).is_ok_and(|m| {
        (kind.is_empty() || m.ty() == kind) && m.string("modifier.name") == name
    })))
}
fn explode_refresh(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(modifier) = named_modifier(e, a, t, require_active(e, t)?, "ExplodeModifierData")? else { return Ok("CANCELLED"); };
    e.object_explode_refresh(modifier)?;
    Ok("FINISHED")
}
fn unlink_data(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(pointer) = t.member("button_pointer") else { return Ok("CANCELLED"); };
    if t.member_value("button_prop").is_none() { return Ok("CANCELLED"); }
    let owner = e.apidata_owner_handle(pointer)?;
    if e.kind(owner)? == Kind::Object && let Some(data) = e.ptr(owner, "data")? {
        if e.kind(data)? != Kind::Image { return Ok("CANCELLED"); }
        e.set_ptr(owner, "data", None)?;
    }
    Ok("FINISHED")
}
