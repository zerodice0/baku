//! Data operations in the Dope Sheet, Graph Editor and NLA Editor.

use super::data_blocks::operator_bool;
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};
use ba_core::dom::{KeyFilter, KeySegmentEdit, Kind};
use std::collections::HashSet;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const SPACE_GRAPH: i64 = 2;
const SPACE_ACTION: i64 = 12;
const SPACE_NLA: i64 = 13;
const ADS_ONLY_SELECTED: i64 = 1;
const ADS_ONLY_DRIVERS: i64 = 1 << 1;
const ADS_ONLY_NLA: i64 = 1 << 2;
const ADS_NLA_NO_ACTION: i64 = 1 << 25;
const ADS_NO_DATABLOCK_SORT: i64 = 1 << 3;
const OB_ADS_COLLAPSED: i64 = 1 << 10;
const ADS_SHOW_SUMMARY: i64 = 1 << 4;
const ADS_INCLUDE_HIDDEN: i64 = 1 << 26;
const ADT_TWEAK_MODE: i64 = 1 << 2;
const ADT_UI_SELECTED: i64 = 1 << 14;
const BASE_SELECTED: i64 = 1;
const BASE_HIDDEN: i64 = 1 << 8;
const OB_RESTRICT_VIEWPORT: i64 = 1;
const STRIP_SELECTED: i64 = 1 << 1;
const STRIP_MUTED: i64 = 1 << 12;
const TRACK_SELECTED: i64 = 1 << 1;
const TRACK_PROTECTED: i64 = 1 << 4;
const TRACK_LOCAL_OVERRIDE: i64 = 1 << 16;

pub(super) const OPS: &[Op] = &[
    Op { id: "action.select_all", keys: &["action"], poll: action_area, run: action_select_all },
    Op { id: "action.interpolation_type", keys: &["type"], poll: action_area, run: key_enum::<SPACE_ACTION, 0> },
    Op { id: "graph.interpolation_type", keys: &["type"], poll: graph_editable, run: key_enum::<SPACE_GRAPH, 0> },
    Op { id: "action.select_by_type", keys: &["extend","type"], poll: action_or_graph, run: select_key_type },
    Op { id: "action.select_leftright", keys: &["mode","extend"], poll: action_area, run: select_side::<SPACE_ACTION> },
    Op { id: "graph.select_leftright", keys: &["mode","extend"], poll: graph_editable, run: select_side::<SPACE_GRAPH> },
    Op { id: "action.select_linked", keys: &[], poll: action_area, run: expand_selection::<SPACE_ACTION,true> },
    Op { id: "action.select_more", keys: &[], poll: action_area, run: expand_selection::<SPACE_ACTION,false> },
    Op { id: "graph.select_linked", keys: &[], poll: graph_editable, run: expand_selection::<SPACE_GRAPH,true> },
    Op { id: "graph.select_more", keys: &[], poll: graph_editable, run: expand_selection::<SPACE_GRAPH,false> },
    Op { id: "action.extrapolation_type", keys: &["type"], poll: action_area, run: extrapolate::<SPACE_ACTION> },
    Op { id: "graph.extrapolation_type", keys: &["type"], poll: graph_editable, run: extrapolate::<SPACE_GRAPH> },
    Op { id: "nla.clear_scale", keys: &[], poll: nla_editable, run: nla_clear_scale },
    Op { id: "action.easing_type", keys: &["type"], poll: action_area, run: key_enum::<SPACE_ACTION, 1> },
    Op { id: "graph.easing_type", keys: &["type"], poll: graph_editable, run: key_enum::<SPACE_GRAPH, 1> },
    Op { id: "action.keyframe_type", keys: &["type"], poll: action_area, run: key_enum::<SPACE_ACTION, 2> },
    Op { id: "action.frame_jump", keys: &[], poll: action_area, run: action_frame_jump },
    Op { id: "action.previewrange_set", keys: &[], poll: action_area, run: key_preview_range::<SPACE_ACTION> },
    Op { id: "nla.select_all", keys: &["action"], poll: nla_editable, run: nla_select_all },
    Op { id: "nla.mute_toggle", keys: &[], poll: nla_editable, run: nla_mute_toggle },
    Op { id: "nla.tracks_add", keys: &["above_selected"], poll: nla_editable, run: nla_tracks_add },
    Op { id: "nla.tracks_delete", keys: &[], poll: nla_editable, run: nla_tracks_delete },
    Op { id: "nla.previewrange_set", keys: &[], poll: nla_area, run: nla_preview_range },
    Op { id: "action.delete", keys: &["confirm"], poll: action_area, run: edit_keys::<SPACE_ACTION, false> },
    Op { id: "graph.delete", keys: &["confirm"], poll: graph_editable, run: edit_keys::<SPACE_GRAPH, false> },
    Op { id: "action.duplicate", keys: &[], poll: action_area, run: edit_keys::<SPACE_ACTION, true> },
    Op { id: "graph.duplicate", keys: &["mode"], poll: graph_editable, run: edit_keys::<SPACE_GRAPH, true> },
    Op { id: "action.handle_type", keys: &["type"], poll: action_area, run: handle_type::<SPACE_ACTION> },
    Op { id: "graph.handle_type", keys: &["type"], poll: graph_editable, run: handle_type::<SPACE_GRAPH> },
    Op { id: "action.clean", keys: &["threshold", "channels"], poll: action_area, run: clean_keys::<SPACE_ACTION> },
    Op { id: "graph.clean", keys: &["threshold", "channels"], poll: graph_editable, run: clean_keys::<SPACE_GRAPH> },
    Op { id: "action.snap", keys: &["type"], poll: action_area, run: snap_keys::<SPACE_ACTION> },
    Op { id: "graph.snap", keys: &["type"], poll: graph_editable, run: snap_keys::<SPACE_GRAPH> },
    Op { id: "action.mirror", keys: &["type"], poll: action_area, run: mirror_keys::<SPACE_ACTION> },
    Op { id: "graph.mirror", keys: &["type"], poll: graph_editable, run: mirror_keys::<SPACE_GRAPH> },
    Op { id: "action.keyframe_insert", keys: &["type"], poll: action_area, run: insert_keys::<SPACE_ACTION> },
    Op { id: "graph.keyframe_insert", keys: &["type"], poll: graph_editable, run: insert_keys::<SPACE_GRAPH> },
    Op { id: "graph.click_insert", keys: &["frame", "value", "extend"], poll: graph_active, run: graph_click_insert },
    Op { id: "graph.keyframe_jump", keys: &["next"], poll: graph_visible, run: graph_keyframe_jump },
    Op { id: "action.select_column", keys: &["mode"], poll: action_area, run: action_select_columns },
    Op { id: "action.select_less", keys: &[], poll: action_area, run: select_neighbors::<SPACE_ACTION, true> },
    Op { id: "action.select_box", keys: &["xmin", "xmax", "ymin", "ymax", "mode", "wait_for_input", "axis_range", "tweak"], poll: action_region, run: select_channel_box::<SPACE_ACTION> },
    Op { id: "action.select_circle", keys: &["x", "y", "radius", "mode", "wait_for_input"], poll: action_region, run: action_select_circle },
    Op { id: "graph.select_less", keys: &[], poll: graph_visible, run: select_neighbors::<SPACE_GRAPH, true> },
    Op { id: "graph.select_box", keys: &["xmin", "xmax", "ymin", "ymax", "mode", "wait_for_input", "axis_range", "include_handles", "tweak", "use_curve_selection"], poll: graph_visible, run: graph_select_region::<false> },
    Op { id: "graph.select_circle", keys: &["x", "y", "radius", "mode", "wait_for_input", "include_handles", "use_curve_selection"], poll: graph_visible, run: graph_select_region::<true> },
    Op { id: "graph.breakdown", keys: &["factor"], poll: graph_editable, run: graph_adjust_segment::<0> },
    Op { id: "graph.ease", keys: &["factor", "sharpness"], poll: graph_editable, run: graph_adjust_segment::<1> },
    Op { id: "graph.scale_from_neighbor", keys: &["factor", "anchor"], poll: graph_editable, run: graph_adjust_segment::<2> },
    Op { id: "graph.blend_offset", keys: &["factor"], poll: graph_editable, run: graph_adjust_segment::<3> },
    Op { id: "graph.blend_to_ease", keys: &["factor"], poll: graph_editable, run: graph_adjust_segment::<4> },
    Op { id: "graph.blend_to_neighbor", keys: &["factor"], poll: graph_editable, run: graph_adjust_segment::<5> },
    Op { id: "graph.shear", keys: &["factor", "direction"], poll: graph_editable, run: graph_adjust_segment::<6> },
    Op { id: "graph.blend_to_default", keys: &["factor"], poll: graph_editable, run: graph_blend_default },
    Op { id: "graph.euler_filter", keys: &[], poll: graph_editable, run: graph_euler_filter },
    Op { id: "graph.fmodifier_add", keys: &["type","only_active"], poll: graph_selected, run: graph_modifier::<true> },
    Op { id: "graph.fmodifier_delete", keys: &["mode","type"], poll: graph_selected, run: graph_modifier::<false> },
    Op { id: "graph.equalize_handles", keys: &["side", "handle_length", "flatten"], poll: graph_editable, run: graph_equalize_handles },
    Op { id: "graph.decimate", keys: &["mode", "factor", "remove_error_margin"], poll: graph_editable, run: graph_decimate },
    Op { id: "graph.gaussian_smooth", keys: &["factor", "sigma", "filter_width"], poll: graph_editable, run: graph_smooth::<true> },
    Op { id: "graph.butterworth_smooth", keys: &["cutoff_frequency", "filter_order", "samples_per_frame", "blend", "blend_in_out"], poll: graph_editable, run: graph_smooth::<false> },
    Op { id: "graph.select_all", keys: &["action"], poll: graph_visible, run: graph_select_all },
    Op { id: "graph.hide", keys: &["unselected"], poll: graph_area, run: graph_hide },
    Op { id: "graph.reveal", keys: &["select"], poll: graph_area, run: graph_reveal },
    Op { id: "graph.cursor_set", keys: &["frame", "value"], poll: graph_area, run: graph_cursor_set },
    Op { id: "graph.frame_jump", keys: &[], poll: graph_visible, run: graph_frame_jump },
    Op { id: "graph.previewrange_set", keys: &[], poll: graph_area, run: graph_preview_range },
    Op { id: "graph.keys_to_samples", keys: &[], poll: graph_selected, run: graph_to_samples },
    Op { id: "anim.change_frame", keys: &["frame", "snap", "seq_solo_preview", "pass_through_on_strip_handles"], poll: change_frame_poll, run: change_frame },
    Op { id: "anim.channels_ungroup", keys: &[], poll: grouping_editor, run: edit_channels::<false> },
    Op { id: "anim.channels_delete", keys: &[], poll: channels_editor, run: edit_channels::<true> },
    Op { id: "anim.channels_select_all", keys: &["action"], poll: channels_selection, run: select_channels },
    Op { id: "anim.separate_slots", keys: &[], poll: has_active_action, run: separate_slots },
    Op { id: "anim.merge_animation", keys: &[], poll: can_merge_animation, run: merge_animation },
    Op { id: "anim.rotation_mode_convert", keys: &["mode", "bake"], poll: |_, _, mode| matches!(mode, "OBJECT" | "POSE"), run: convert_rotation_mode },
    Op { id: "anim.channels_fcurves_enable", keys: &[], poll: can_enable_fcurves, run: enable_fcurves },
    Op { id: "anim.previewrange_set", keys: &["xmin", "xmax", "ymin", "ymax", "wait_for_input"], poll: animation_region, run: define_preview_range },
    Op { id: "anim.keyframe_insert_by_name", keys: &["type"], poll: |e, t, _| t.area.is_some() && t.scene(e).is_ok(), run: insert_key_by_name },
    Op { id: "anim.keyframe_clear_v3d", keys: &["confirm"], poll: area_active, run: clear_or_delete_object_keys::<true> },
    Op { id: "anim.keyframe_delete_v3d", keys: &["confirm"], poll: area_active, run: clear_or_delete_object_keys::<false> },
    Op { id: "nla.action_pushdown", keys: &["track_index"], poll: nla_editable, run: nla_action_pushdown },
    Op { id: "nla.action_unlink", keys: &["force_delete"], poll: nla_action_unlink_poll, run: nla_action_unlink },
    Op { id: "nla.delete", keys: &[], poll: nla_editable, run: edit_nla_strips::<0> },
    Op { id: "nla.actionclip_add", keys: &["action"], poll: nla_editable, run: nla_add_actionclip },
    Op { id: "nla.duplicate", keys: &["linked"], poll: nla_editable, run: nla_duplicate },
    Op { id: "nla.duplicate_move", keys: &["NLA_OT_duplicate", "TRANSFORM_OT_translate"], poll: nla_editable, run: nla_duplicate_move::<false> },
    Op { id: "nla.duplicate_linked_move", keys: &["NLA_OT_duplicate", "TRANSFORM_OT_translate"], poll: nla_editable, run: nla_duplicate_move::<true> },
    Op { id: "nla.make_single_user", keys: &["confirm"], poll: nla_editable, run: nla_make_single_user },
    Op { id: "nla.apply_scale", keys: &[], poll: nla_editable, run: nla_apply_scale },
    Op { id: "nla.snap", keys: &["type"], poll: nla_editable, run: nla_snap },
    Op { id: "nla.meta_add", keys: &[], poll: nla_editable, run: nla_split_or_meta::<true> },
    Op { id: "nla.split", keys: &[], poll: nla_editable, run: nla_split_or_meta::<false> },
    Op { id: "nla.select_box", keys: &["xmin", "xmax", "ymin", "ymax", "mode", "wait_for_input", "axis_range", "tweak"], poll: nla_window, run: select_channel_box::<SPACE_NLA> },
    Op { id: "nla.move_up", keys: &[], poll: nla_editable, run: edit_nla_strips::<1> },
    Op { id: "nla.move_down", keys: &[], poll: nla_editable, run: edit_nla_strips::<-1> },
];

fn editor(e: &NativeEngine, t: &Targets, ty: i64) -> Option<Handle> {
    t.area_space(e).and_then(|(actual, space)| (actual == ty).then_some(space))
}

pub(super) fn action_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_ACTION).is_some()
}

fn graph_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some()
}

fn graph_active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some_and(|space| {
        editor_curves(e, t, space, SPACE_GRAPH, false)
            .is_ok_and(|curves| curves.into_iter().any(|c| e.value(c).is_ok_and(|v| v.int("flag") & 4 != 0)))
    })
}

fn graph_visible(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some_and(|space| {
        editor_curves(e, t, space, SPACE_GRAPH, false).map_or(true, |curves| !curves.is_empty())
    })
}

fn graph_selected(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some_and(|space| {
        editor_curves(e, t, space, SPACE_GRAPH, false).map_or(true, |curves| {
            curves.into_iter().any(|curve| e.value(curve).is_ok_and(|v| v.int("flag") & 2 != 0))
        })
    })
}

pub(super) fn graph_editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some(space) = editor(e, t, SPACE_GRAPH) else { return false; };
    // Unsupported filters must still report an explicit refusal on execution.
    editor_curves(e, t, space, SPACE_GRAPH, true).map_or(true, |curves| !curves.is_empty())
}

fn nla_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_NLA).is_some()
}

fn nla_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    nla_area(e, t, mode) && !t.active(e).and_then(|ob| e.ptr(ob, "adt").ok().flatten())
        .and_then(|ad| e.value(ad).ok()).is_some_and(|ad| ad.int("flag") & ADT_TWEAK_MODE != 0)
}

fn animation_data(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Vec<(Handle, Handle)>> {
    let scene = t.scene(e)?;
    let view_layer = e.view_layer()?;
    if view_layer.owner() != scene.old() {
        return Err(ShimError::unsupported("animation editors require the active scene's view layer"));
    }
    let record = e.value(space)?;
    let settings = record.follow("ads").or_else(|| record.field("ads"));
    let filter = settings.map_or(0, |s| s.int("filterflag"));
    let accepted = ADS_ONLY_SELECTED | ADS_ONLY_DRIVERS | ADS_ONLY_NLA | ADS_SHOW_SUMMARY | ADS_INCLUDE_HIDDEN
        | if record.ty() == "SpaceNla" { ADS_NLA_NO_ACTION } else { 0 };
    if settings.is_some_and(|s| {
        s.ptr("filter_grp") != 0 || !s.string("searchstr").is_empty() || s.int("filterflag2") != 0
    }) || filter & !accepted != 0 {
        return Err(ShimError::unsupported("this Dope Sheet filter combination is not supported"));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut take = |owner: Handle| -> Rna<()> {
        if let Some(data) = e.ptr(owner, "adt")? && seen.insert(owner) {
            out.push((owner, data));
        }
        Ok(())
    };
    take(scene)?;
    if let Some(world) = e.ptr(scene, "world")? {
        take(world)?;
        if let Some(tree) = e.ptr(world, "nodetree")? { take(tree)?; }
    }
    if let Some(tree) = e.ptr(scene, "compositing_node_group")? { take(tree)?; }
    let layer = e.value(view_layer)?;
    let by_selection = filter & ADS_ONLY_SELECTED != 0;
    let mut bases = layer.list("object_bases");
    for owner in e.collection_items(view_layer, "objects")? {
        let Some(base) = bases.find(|base| base.ptr("object") == owner.old()) else { break; };
        if by_selection && base.int("flag") & BASE_SELECTED == 0 { continue; }
        if filter & ADS_INCLUDE_HIDDEN == 0
            && (base.int("flag") & BASE_HIDDEN != 0
                || e.value(owner)?.int("restrictflag") & OB_RESTRICT_VIEWPORT != 0)
        {
            continue;
        }
        take(owner)?;
        if let Some(data) = e.ptr(owner, "data")? {
            take(data)?;
            if e.value(data)?.field("key").is_some() && let Some(shape_keys) = e.ptr(data, "key")? {
                take(shape_keys)?;
            }
            for mat in e.collection_items(data, "materials").unwrap_or_default() {
                take(mat)?;
                if let Some(tree) = e.ptr(mat, "nodetree")? { take(tree)?; }
            }
        }
    }
    Ok(out)
}

fn channel_space(e: &NativeEngine, t: &Targets) -> Option<(i64, Handle)> {
    t.region?;
    [SPACE_ACTION, SPACE_GRAPH, SPACE_NLA].into_iter().find_map(|ty| editor(e, t, ty).map(|h| (ty, h)))
}

fn channels_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    channel_space(e, t).is_some()
}

fn channels_selection(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    channel_space(e, t).is_some_and(|(ty, _)| ty != SPACE_NLA || nla_editable(e, t, mode))
}

fn grouping_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    channel_space(e, t).is_some_and(|(ty, s)| e.value(s).is_ok_and(|s| match ty {
        SPACE_ACTION => matches!(s.int("mode"), 0 | 3),
        SPACE_GRAPH => s.int("mode") == 0,
        _ => false,
    }))
}

fn edit_channels<const DELETE: bool>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let (ty, space) = channel_space(e, t).ok_or_else(|| ShimError::missing("expected an animation channels region"))?;
    if ty == SPACE_NLA {
        return Err(ShimError::unsupported("deleting NLA track and strip control channels"));
    }
    let curves = editor_curve_channels(e, t, space, ty, DELETE, false)?;
    e.transaction(|e| {
        for curve in curves {
            let raw = e.value(curve)?;
            let channels_selected = raw.follow("grp").is_some_and(|g| {
                let flags = g.int("flag");
                flags & 1 != 0 && (DELETE || ty == SPACE_ACTION && flags & 8 == 0)
            });
            if raw.int("flag") & 2 == 0 && !channels_selected { continue; }
            if DELETE {
                let group = e.ptr(curve, "grp")?;
                e.fcurve_remove_disposable(curve)?;
                if let Some(group) = group { e.action_editor_remove_empty_group(group)?; }
            } else {
                e.action_editor_ungroup_curve(curve)?;
            }
        }
        Ok(FINISHED)
    })
}

fn select_channels(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = choice(kw, "action", "TOGGLE", SELECT_ACTIONS)?;
    let (ty, space) = channel_space(e, t).ok_or_else(|| ShimError::missing("expected an animation channels region"))?;
    if ty == SPACE_ACTION {
        // Background Dope Sheet selection does not build a channel selection tree.
        return Ok(FINISHED);
    }
    let mut channels = Vec::new();
    if ty == SPACE_NLA {
        for (_, ad) in animation_data(e, t, space)? {
            channels.push((ad, e.value(ad)?.int("flag") & (1 << 14) != 0));
            for track in e.collection_items(ad, "nla_tracks")? {
                channels.push((track, e.value(track)?.int("flag") & 2 != 0));
            }
        }
    } else {
        let mut groups = HashSet::new();
        for curve in editor_curve_channels(e, t, space, ty, false, false)? {
            channels.push((curve, e.value(curve)?.int("flag") & 2 != 0));
            if let Some(group) = e.ptr(curve, "grp")? && groups.insert(group) {
                channels.push((group, e.value(group)?.int("flag") & 1 != 0));
            }
        }
    }
    let change = Selection::from_choice(action, action == "TOGGLE" && channels.iter().any(|&(_, selected)| selected));
    e.transaction(|e| {
        for (h, selected) in channels {
            e.animation_channel_select(h, match change {
                Selection::Select => true,
                Selection::Deselect => false,
                Selection::Invert => !selected,
            })?;
        }
        Ok(FINISHED)
    })
}

pub(super) fn clipboard_curves<const GRAPH: bool>(
    e: &NativeEngine, t: &Targets, paste: bool,
) -> Rna<(Handle, Vec<Handle>, bool)> {
    let ty = if GRAPH { SPACE_GRAPH } else { SPACE_ACTION };
    let space = editor(e, t, ty).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    require_unmapped_time(e, t, space, if paste { "paste" } else { "copy" })?;
    let mut curves = editor_curve_channels(e, t, space, ty, paste, GRAPH && !paste)?;
    let mut selection = false;
    if GRAPH || paste {
        selection = curves.iter().any(|&curve| e.value(curve).is_ok_and(|v| v.int("flag") & 2 != 0));
        if selection {
            curves.retain(|&curve| e.value(curve).is_ok_and(|v| v.int("flag") & 2 != 0));
        }
    }
    Ok((space, curves, selection))
}

fn active_action(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let ad = e.ptr(t.active(e)?, "adt").ok().flatten()?;
    e.ptr(ad, "action").ok().flatten()
}

fn has_active_action(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_action(e, t).is_some()
}

fn separate_slots(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = active_action(e, t).ok_or_else(|| ShimError::missing("active object action"))?;
    e.separate_action_slots(action)?;
    Ok(FINISHED)
}

fn can_merge_animation(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_action(e, t).is_some_and(|action| e.value(action).is_ok_and(|v| v.ptr("id.lib") == 0))
}

fn merge_animation(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let target = active_action(e, t).ok_or_else(|| ShimError::missing("active object action"))?;
    let mut owners = Vec::new();
    let mut seen = HashSet::new();
    let one_user = |id| e.value(id).is_ok_and(|raw| {
        raw.int("id.us") - i64::from(raw.int("id.flag") & (1 << 9) != 0) == 1
    });
    for object in t.selected(e)? {
        let mut related = vec![object];
        let mut i = 0;
        while let Some(&owner) = related.get(i) {
            i += 1;
            if !seen.insert(owner) { continue; }
            owners.push(owner);
            let raw = e.value(owner)?;
            if raw.field("nodetree").is_some() { related.extend(e.ptr(owner, "nodetree")?); }
            match raw.ty() {
                "Object" => {
                    related.extend(e.ptr(owner, "data")?.filter(|&id| one_user(id)));
                    for system in e.collection_items(owner, "particle_systems")? {
                        related.extend(e.ptr(system, "settings")?.filter(|&id| one_user(id)));
                    }
                }
                "Mesh" | "Curve" | "Lattice" => related.extend(e.ptr(owner, "key")?),
                _ => {}
            }
        }
    }
    e.transaction(|e| {
        let mut changed = false;
        for owner in owners {
            let Some(ad) = e.ptr(owner, "adt")? else { continue; };
            let Some(source) = e.action_binding_get(ad, false)? else { continue; };
            if source == target || e.value(source)?.ptr("id.lib") != 0 { continue; }
            let Some(slot) = e.action_binding_get(ad, true)? else { continue; };
            e.merge_action_slot(source, slot, target)?;
            changed = true;
        }
        if !changed { return Err(ShimError::value("Failed to merge any animation; NLA strips cannot be merged")); }
        Ok(FINISHED)
    })
}

fn convert_rotation_mode(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    const MODES: &[&str] = &["AXIS_ANGLE", "QUATERNION", "XYZ", "XZY", "YXZ", "YZX", "ZXY", "ZYX"];
    let mode = choice(kw, "mode", "QUATERNION", MODES)?;
    let bake = operator_bool(kw, "bake", false)?;
    let number = MODES.iter().position(|&item| item == mode).unwrap() as i32 - 1;
    let mut objects = t.selected(e)?;
    let active = t.active(e);
    let pose = active.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") & (1 << 6) != 0));
    if pose && let Some(active) = active && !objects.contains(&active) { objects.push(active); }
    e.transaction(|e| {
        e.editor_convert_rotation_modes(&objects, pose, number, bake)?;
        Ok(FINISHED)
    })
}

fn insert_key_by_name(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = kw.get("type").map_or(Ok(""), |value| value.as_str()
        .ok_or_else(|| ShimError::value(format!("type={value}: expected a keying set name"))))?;
    let scene = t.scene(e)?;
    if name.is_empty() || name == "DEFAULT" { return Err(ShimError::value(format!("type={name:?}: keying set not found"))); }
    let builtin = if name == "__ACTIVE__" {
        let index = e.value(scene)?.int("active_keyingset");
        if index < 0 {
            super::super::rna::apidata::builtin_keying_set((index.unsigned_abs() - 1) as usize)
                .ok_or_else(|| ShimError::value("type='__ACTIVE__': keying set not found"))?
        } else {
            name
        }
    } else { name };
    let pose = t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") & (1 << 6) != 0));
    let objects = if pose { t.active(e).into_iter().collect() } else { t.selected(e)? };
    let mut actions = HashSet::new();
    if let Some((ty, space)) = t.area_space(e).filter(|(ty, _)| matches!(*ty, SPACE_GRAPH | SPACE_ACTION)) {
        for (_, ad) in animation_data(e, t, space)? {
            if let Some(action) = e.action_binding_get(ad, false)? { actions.insert(action); }
        }
        if ty == SPACE_ACTION {
            actions.extend(e.ptr(space, "action")?);
        }
    }
    e.transaction(|e| {
        for action in actions {
            if e.value(action)?.ptr("id.lib") != 0 { continue; }
            for curve in e.collection_items(action, "fcurves")? {
                e.fcurve_select_keys(curve, Some(false))?;
            }
        }
        let changed = match e.native_absolute_keying_set(scene, name)? {
            Some(changed) => changed,
            None => e.native_anim_keying_set(&objects, pose, builtin, true)?,
        };
        Ok(if changed { FINISHED } else { CANCELLED })
    })
}

fn can_enable_fcurves(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_ACTION).is_some() || editor(e, t, SPACE_GRAPH).is_some()
}

fn enable_fcurves(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = [SPACE_ACTION, SPACE_GRAPH].into_iter().find_map(|ty| editor(e, t, ty).map(|space| (ty, space)))
        .ok_or_else(|| ShimError::missing("expected a Dope Sheet or Graph Editor"))?;
    let curves = editor_curve_channels(e, t, space, ty, false, false)?;
    e.transaction(|e| {
        for curve in curves {
            if e.value(curve)?.ptr("driver") != 0 { e.driver_set_valid(curve, true)?; }
        }
        Ok(FINISHED)
    })
}

fn animdata_fcurves(e: &NativeEngine, ad: Handle, action: Handle) -> Rna<Vec<Handle>> {
    let bags = e.collection_items(action, "channelbags")?;
    if bags.is_empty() { return e.collection_items(action, "fcurves"); }
    let data = e.value(ad)?;
    let slot_field = if data.field("slot_handle").is_some() { "slot_handle" } else { "action_slot_handle" };
    let active_slot = data.int(slot_field);
    let mut curves = Vec::new();
    for bag in bags {
        if e.value(bag)?.int("slot_handle") == active_slot {
            curves.extend(e.collection_items(bag, "fcurves")?);
        }
    }
    Ok(curves)
}

fn editor_curves(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, edit: bool) -> Rna<Vec<Handle>> {
    editor_curve_channels(e, t, space, ty, edit, ty == SPACE_GRAPH)
}

pub(super) fn navigation_curves(e: &NativeEngine, t: &Targets) -> Rna<Vec<Handle>> {
    if let Some((ty, space)) = t.area_space(e)
        && matches!(ty, SPACE_ACTION | SPACE_GRAPH)
    {
        return editor_curves(e, t, space, ty, false);
    }
    let scene = t.scene(e)?;
    let mut owners = t.selected(e)?;
    owners.push(scene);
    let mut out = Vec::new();
    for owner in owners {
        let Some(ad) = e.ptr(owner, "animation_data")? else { continue; };
        let Some(action) = e.ptr(ad, "action")? else { continue; };
        let bags = e.collection_items(action, "channelbags")?;
        if bags.is_empty() {
            out.extend(e.collection_items(action, "fcurves")?);
        } else {
            let binding = e.value(ad)?;
            let slot = if binding.field("slot_handle").is_some() { binding.int("slot_handle") } else { binding.int("action_slot_handle") };
            for bag in bags {
                if e.value(bag)?.int("slot_handle") == slot {
                    out.extend(e.collection_items(bag, "fcurves")?);
                }
            }
        }
    }
    Ok(out)
}

fn editor_curve_channels(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, edit: bool, only_visible: bool) -> Rna<Vec<Handle>> {
    let view = e.value(space)?;
    let action_mode = ty == SPACE_ACTION && view.int("mode") == 0;
    if ty == SPACE_ACTION && !matches!(view.int("mode"), 0 | 3 | 6) {
        return Err(ShimError::unsupported("this Dope Sheet mode does not edit action F-Curves"));
    }
    let drivers = ty == SPACE_GRAPH && view.int("mode") == 1;
    let pinned_action = if action_mode { e.ptr(space, "action")? } else { None };
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut take = |curves: Vec<Handle>| -> Rna<()> {
        for curve in curves {
            let record = e.value(curve)?;
            let flags = record.int("flag");
            let group = record.follow("grp").map_or(0, |g| g.int("flag"));
            if only_visible && (flags & 1 == 0 || group & (1 << 5) != 0)
                || edit && (flags & (1 << 3) != 0 || group & (1 << 2) != 0)
            {
                continue;
            }
            if seen.insert(curve) { out.push(curve); }
        }
        Ok(())
    };
    for (owner, ad) in animation_data(e, t, space)? {
        if action_mode && Some(owner) != t.active(e) || edit && e.value(owner)?.ptr("id.lib") != 0 {
            continue;
        }
        if drivers {
            take(e.collection_items(ad, "drivers")?)?;
            continue;
        }
        let Some(action) = e.ptr(ad, "action")? else { continue; };
        if pinned_action.is_some_and(|pinned| pinned != action) {
            return Err(ShimError::unsupported("a pinned action not assigned to the active object"));
        }
        if edit && e.value(action)?.ptr("id.lib") != 0 { continue; }
        take(animdata_fcurves(e, ad, action)?)?;
    }
    Ok(out)
}

fn action_or_graph(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    action_area(e,t,mode) || graph_editable(e,t,mode)
}

fn select_key_type(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kinds = ["KEYFRAME","EXTREME","BREAKDOWN","JITTER","MOVING_HOLD","GENERATED"];
    let kind = choice(kw,"type",kinds[0],&kinds)?;
    let ty = kinds.iter().position(|k| *k == kind).unwrap() as u8;
    let extend = operator_bool(kw,"extend",true)?;
    let (kind,space) = [SPACE_ACTION,SPACE_GRAPH].into_iter().find_map(|k| editor(e,t,k).map(|s| (k,s)))
        .ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    for curve in editor_curves(e,t,space,kind,true)? {
        e.editor_select_keys_by(curve,|_,_,k,_| if k == ty { Some(true) } else { (!extend).then_some(false) })?;
    }
    Ok(FINISHED)
}

fn select_side<const SPACE:i64>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(kw,"mode","CHECK",&["CHECK","LEFT","RIGHT"])?;
    let extend = operator_bool(kw,"extend",false)?;
    if side == "CHECK" { return Ok(CANCELLED); }
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as f32;
    let space = editor(e,t,SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    for curve in editor_curve_channels(e,t,space,SPACE,false,false)? {
        e.editor_select_keys_by(curve,|i,f,_,selected| {
            if if side == "LEFT" {f <= frame + 0.1} else {f >= frame - 0.1} {
                Some(!extend || !selected[i])
            } else { (!extend).then_some(false) }
        })?;
    }
    Ok(FINISHED)
}

fn expand_selection<const SPACE:i64,const LINKED:bool>(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e,t,SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    for curve in editor_curves(e,t,space,SPACE,false)? {
        if LINKED {
            if e.value(curve)?.array("bezt").any(|k| ["f1","f2","f3"].iter().any(|p| k.int(p) & 1 != 0)) {
                e.fcurve_select_keys(curve,Some(true))?;
            }
        } else {
            e.editor_select_keys_by(curve,|i,_,_,s| {
                s[i].then_some(true).or_else(|| {
                    (i.checked_sub(1).is_some_and(|j| s[j]) || s.get(i+1) == Some(&true)).then_some(true)
                })
            })?;
        }
    }
    Ok(FINISHED)
}

fn extrapolate<const SPACE:i64>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let ty = choice(kw,"type","CONSTANT",&["CONSTANT","LINEAR","MAKE_CYCLIC","CLEAR_CYCLIC"])?;
    let space = editor(e,t,SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    for curve in editor_curve_channels(e,t,space,SPACE,true,SPACE == SPACE_GRAPH)? {
        let record = e.value(curve)?;
        let selected = if SPACE == SPACE_ACTION && let Some(group) = record.follow("grp").filter(|g| g.int("flag") & 8 == 0) {
            group.int("flag") & 1 != 0
        } else { record.int("flag") & 2 != 0 };
        if !selected { continue; }
        if matches!(ty,"CONSTANT"|"LINEAR") { e.set_json(curve,"extrapolation",Value::String(ty.to_owned()))?; }
        else {
            let mods = e.collection_items(curve,"modifiers")?;
            if ty == "MAKE_CYCLIC" {
                if !mods.iter().any(|&h| e.value(h).is_ok_and(|m| m.int("type") == 4)) {
                    e.fmodifier_new(curve,"CYCLES")?;
                }
            } else {
                for h in mods {
                    if e.value(h)?.int("type") == 4 { e.fmodifier_remove(curve,h)?; }
                }
            }
        }
    }
    Ok(FINISHED)
}

fn key_enum<const SPACE: i64, const KIND: u8>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let (path, variants): (&str, &[&str]) = match KIND {
        0 => ("interpolation", &["CONSTANT", "LINEAR", "BEZIER", "SINE", "QUAD", "CUBIC",
            "QUART", "QUINT", "EXPO", "CIRC", "BACK", "BOUNCE", "ELASTIC"]),
        1 => ("easing", &["AUTO", "EASE_IN", "EASE_OUT", "EASE_IN_OUT"]),
        _ => ("type", &["KEYFRAME", "BREAKDOWN", "MOVING_HOLD", "EXTREME", "JITTER", "GENERATED"]),
    };
    let value = choice(kw, "type", variants[0], variants)?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let curves = editor_curves(e, t, space, SPACE, true)?;
    e.transaction(|e| {
        for curve in curves { e.fcurve_set_selected_enum(curve, path, value)?; }
        Ok(FINISHED)
    })
}

fn edit_keys<const SPACE: i64, const DUPLICATE: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    if DUPLICATE {
        if let Some(mode) = kw.get("mode") {
            return Err(ShimError::unsupported(format!("mode={mode} is an interactive transform option")));
        }
    } else {
        operator_bool(kw, "confirm", true)?;
    }
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let curves = editor_curves(e, t, space, SPACE, true)?;
    e.transaction(|e| {
        let mut changed = false;
        for curve in curves { changed |= e.fcurve_edit_selected(curve, DUPLICATE)?; }
        Ok(if changed { FINISHED } else { CANCELLED })
    })
}

fn handle_type<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let kind = choice(kw, "type", "FREE", &["FREE", "AUTO", "VECTOR", "ALIGNED", "AUTO_CLAMPED"])?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let curves = editor_curves(e, t, space, SPACE, true)?;
    let handles = SPACE == SPACE_ACTION || e.value(space)?.int("flag") & (1 << 2) == 0;
    e.transaction(|e| {
        for curve in curves { e.fcurve_set_handle_types(curve, kind, handles)?; }
        Ok(FINISHED)
    })
}

fn clean_keys<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let threshold = number(kw, "threshold", 0.001)?.max(0.);
    let channels = operator_bool(kw, "channels", false)?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let curves = editor_curves(e, t, space, SPACE, true)?;
    let owners = if channels { animation_data(e, t, space)? } else { Vec::new() };
    e.transaction(|e| {
        for curve in curves {
            let r = e.value(curve)?;
            let group = r.follow("grp");
            let selected = if SPACE == SPACE_ACTION && let Some(group) = group.filter(|g| g.int("flag") & 8 == 0) {
                group.int("flag") & 1 != 0
            } else { r.int("flag") & 2 != 0 };
            if r.ptr("bezt") == 0 || channels && !selected { continue; }
            let default = if channels {
                let path = e.get_json(curve, "data_path")?;
                let path = path.as_str().ok_or_else(|| ShimError::missing("FCurve data path"))?;
                let mut default = None;
                for &(owner, ad) in &owners {
                    if owner.old() != curve.owner() && e.ptr(ad, "action")?.is_none_or(|h| h.old() != curve.owner()) {
                        continue;
                    }
                    let ty = e.value(owner)?.ty();
                    let m = super::super::rna::apidata::numeric_property_default(ty, path, r.int("array_index").max(0) as usize)
                        .ok_or_else(|| ShimError::unsupported(format!("channels=true: cannot resolve the default for {ty}.{path}")))?;
                    if default.is_some_and(|v| v != m) {
                        return Err(ShimError::unsupported(format!("channels=true: ambiguous defaults for {path}")));
                    }
                    default = Some(m);
                }
                Some(default.ok_or_else(|| ShimError::missing(format!("channels=true: no animated owner for {path}")))?)
            } else { None };
            e.fcurve_clean(curve, threshold, default)?;
        }
        Ok(FINISHED)
    })
}

fn snap_keys<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    const ACTION: &[&str] = &["CFRA", "NEAREST_FRAME", "NEAREST_SECOND", "NEAREST_MARKER"];
    const GRAPH: &[&str] = &["CFRA", "NEAREST_FRAME", "NEAREST_SECOND", "NEAREST_MARKER", "VALUE", "HORIZONTAL"];
    let mode = choice(kw, "type", "CFRA", if SPACE == SPACE_GRAPH { GRAPH } else { ACTION })?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    for (_, ad) in animation_data(e, t, space)? {
        if e.value(ad)?.int("flag") & ADT_TWEAK_MODE != 0 {
            return Err(ShimError::unsupported(format!("type={mode}: mapping NLA tweak-mode keyframe time")));
        }
    }
    let view = e.value(space)?;
    let scene = e.value(t.scene(e)?)?;
    let fps = scene.int("r.frs_sec") as f32 / scene.float("r.frs_sec_base");
    let frame = if SPACE == SPACE_GRAPH && view.int("mode") == 1 { view.float("cursorTime") } else { scene.int("r.cfra") as f32 };
    let value = (mode == "VALUE").then(|| view.float("cursorVal"));
    if value.is_some() && view.int("flag") & (1 << 14) != 0 {
        return Err(ShimError::unsupported("type=VALUE with Graph Editor normalization enabled"));
    }
    let markers: Vec<_> = if mode == "NEAREST_MARKER" { scene.list("markers").map(|v| v.int("frame") as f32).collect() } else { Vec::new() };
    let curves = editor_curves(e, t, space, SPACE, true)?;
    let time = |time: f32| match mode {
        "CFRA" => frame,
        "NEAREST_FRAME" => (time+0.5).floor(),
        "NEAREST_SECOND" if fps.is_finite() && fps > 0. => (time/fps+0.5).floor()*fps,
        "NEAREST_MARKER" => markers.iter().copied().min_by(|a,b| {
            (a-time).abs().total_cmp(&(b-time).abs())
        }).unwrap_or((time+0.5).floor()),
        _ => time,
    };
    e.transaction(|e| {
        for curve in curves { e.fcurve_snap_selected(curve, mode == "HORIZONTAL", value, time)?; }
        Ok(FINISHED)
    })
}

fn require_unmapped_time(e: &NativeEngine, t: &Targets, space: Handle, operation: &str) -> Rna<()> {
    for (_, ad) in animation_data(e, t, space)? {
        if e.value(ad)?.int("flag") & ADT_TWEAK_MODE != 0 {
            return Err(ShimError::unsupported(format!("{operation}: remapping NLA tweak-mode time")));
        }
    }
    Ok(())
}

fn mirror_keys<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let kinds: &[&str] = if SPACE == SPACE_GRAPH {
        &["CFRA", "MARKER", "YAXIS", "VALUE", "XAXIS"]
    } else { &["CFRA", "YAXIS", "XAXIS", "MARKER"] };
    let mode = choice(kw, "type", "CFRA", kinds)?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    require_unmapped_time(e, t, space, mode)?;
    let scene = e.value(t.scene(e)?)?;
    let view = e.value(space)?;
    let (time, pivot) = match mode {
        "MARKER" => {
            let Some(marker) = scene.list("markers").find(|m| m.int("flag") & 1 != 0) else { return Ok(FINISHED); };
            (true, marker.int("frame") as f32)
        }
        "YAXIS" => (true, 0.),
        "XAXIS" => (false, 0.),
        "VALUE" => {
            if view.int("flag") & (1 << 14) != 0 {
                return Err(ShimError::unsupported("type=VALUE with Graph Editor normalization enabled"));
            }
            (false, view.float("cursorVal"))
        }
        _ if SPACE == SPACE_GRAPH && view.int("mode") == 1 => (true, view.float("cursorTime")),
        _ => (true, scene.int("r.cfra") as f32),
    };
    let curves = editor_curves(e, t, space, SPACE, true)?;
    e.transaction(|e| {
        for curve in curves { e.fcurve_mirror_selected(curve, time, pivot)?; }
        Ok(FINISHED)
    })
}

fn scene_key_type(e: &NativeEngine, scene: Handle) -> Rna<u8> {
    Ok(e.value(scene)?.follow("toolsettings").map_or(0, |v| v.int("keyframe_type") as u8))
}

fn insert_keys<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let kinds: &[&str] = if SPACE == SPACE_GRAPH {
        &["ALL", "SEL", "ACTIVE", "CURSOR_ACTIVE", "CURSOR_SEL"]
    } else { &["ALL", "SEL", "GROUP"] };
    let mode = choice(kw, "type", "ALL", kinds)?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    require_unmapped_time(e, t, space, mode)?;
    let scene = t.scene(e)?;
    let view = e.value(space)?;
    let drivers = SPACE == SPACE_GRAPH && view.int("mode") == 1;
    let frame = if drivers { view.float("cursorTime") } else { e.value(scene)?.int("r.cfra") as f32 };
    let cursor = mode.starts_with("CURSOR_").then(|| view.float("cursorVal"));
    if cursor.is_some() && view.int("flag") & (1 << 14) != 0 {
        return Err(ShimError::unsupported(format!("type={mode}: Graph Editor normalization is enabled")));
    }
    let selected = |record: ba_blend::Value<'_>| {
        let flags = record.int("flag");
        let group = record.follow("grp");
        match mode {
            "ALL" => true,
            "ACTIVE" | "CURSOR_ACTIVE" => flags & 4 != 0,
            "GROUP" => group.is_some_and(|g| g.int("flag") & 2 != 0),
            _ => if SPACE == SPACE_ACTION && let Some(g) = group.filter(|g| g.int("flag") & 8 == 0) {
                g.int("flag") & 1 != 0
            } else { flags & 2 != 0 },
        }
    };
    let editable = editor_curves(e, t, space, SPACE, true)?;
    let all_channels = editor_curve_channels(e, t, space, SPACE, false, false)?;
    let key_type = scene_key_type(e, scene)?;
    e.transaction(|e| {
        if SPACE == SPACE_GRAPH && !editable.iter().any(|&c| e.value(c).is_ok_and(selected)) {
            return Err(ShimError::value(format!("type={mode}: no matching editable F-Curves")));
        }
        for curve in all_channels { e.fcurve_select_keys(curve, Some(false))?; }
        for curve in editable {
            if !selected(e.value(curve)?) { continue; }
            let value = if let Some(cursor) = cursor { cursor } else { e.fcurve_evaluate(curve, frame)? };
            e.fcurve_editor_insert(curve, frame, value, key_type)?;
        }
        Ok(FINISHED)
    })
}

fn graph_click_insert(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let frame = number(kw, "frame", 1.)?;
    let value = number(kw, "value", 1.)?;
    let extend = operator_bool(kw, "extend", false)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    require_unmapped_time(e, t, space, "click_insert")?;
    if e.value(space)?.int("flag") & (1 << 14) != 0 {
        return Err(ShimError::unsupported(format!("value={value}: Graph Editor normalization is enabled")));
    }
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    let Some(curve) = curves.iter().copied().find(|&c| e.value(c).is_ok_and(|v| v.int("flag") & 4 != 0)) else {
        return Ok(CANCELLED);
    };
    let key_type = scene_key_type(e, t.scene(e)?)?;
    e.transaction(|e| {
        if !extend { for curve in curves { e.fcurve_select_keys(curve, Some(false))?; } }
        e.fcurve_editor_insert(curve, frame, value, key_type)?;
        Ok(FINISHED)
    })
}

fn graph_keyframe_jump(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let next = operator_bool(kw, "next", true)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    require_unmapped_time(e, t, space, "keyframe_jump")?;
    let scene = t.scene(e)?;
    let r = e.value(scene)?;
    let frame = r.int("r.cfra") as f32 + r.float("r.subframe");
    let wrap = r.int("r.flag") & (1 << 4) != 0;
    let (start, end) = if wrap { playback_range(e, scene)? } else { (i32::MIN, i32::MAX) };
    let mut best: Option<f32> = None;
    let mut first: Option<f32> = None;
    let nearer = |x: f32, y: f32| if next { x < y } else { x > y };
    for curve in editor_curves(e, t, space, SPACE_GRAPH, true)? {
        let values = e.value(curve)?;
        for key in values.array("bezt").take(values.int("totvert").max(0) as usize) {
            let key = key.floats::<9>("vec")[3];
            if !(start as f32..=end as f32).contains(&key) { continue; }
            if first.is_none_or(|previous| nearer(key, previous)) { first = Some(key); }
            if nearer(frame, key) && best.is_none_or(|previous| nearer(key, previous)) { best = Some(key); }
        }
    }
    let Some(frame) = best.or(if wrap { first } else { None }) else { return Ok(CANCELLED); };
    write_frame(e, scene, frame.floor() as i32, frame - frame.floor())?;
    Ok(FINISHED)
}

fn action_select_columns(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(kw,"mode","KEYS",&["KEYS","CFRA","MARKERS_COLUMN","MARKERS_BETWEEN"])?;
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    require_unmapped_time(e, t, space, mode)?;
    let scene = e.value(t.scene(e)?)?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    let mut frames = Vec::new();
    if mode == "CFRA" {
        frames.push(scene.int("r.cfra") as f32);
    } else if mode == "KEYS" {
        for &curve in &curves {
            let r = e.value(curve)?;
            frames.extend(r.array("bezt").take(r.int("totvert").max(0) as usize).filter_map(|v| {
                (v.int("f2") & 1 != 0).then(|| v.floats::<9>("vec")[3])
            }));
        }
    } else {
        frames.extend(scene.list("markers").filter_map(|m| (m.int("flag") & 1 != 0).then(|| m.int("frame") as f32)));
    }
    if frames.is_empty() { return Ok(FINISHED); }
    frames.sort_by(f32::total_cmp);
    frames.dedup();
    let matched = |frame: f32| if mode == "MARKERS_BETWEEN" {
        (frames[0]-0.5..=frames[frames.len()-1]+0.5).contains(&frame)
    } else {
        let i=frames.partition_point(|&f| f < frame-0.0001);
        frames.get(i).is_some_and(|&f| f <= frame+0.0001)
    };
    e.transaction(|e| {
        for curve in curves { e.fcurve_select_columns(curve, matched)?; }
        Ok(FINISHED)
    })
}

fn select_neighbors<const SPACE: i64, const LESS: bool>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let curves = editor_curves(e, t, space, SPACE, false)?;
    e.transaction(|e| {
        for curve in curves { e.fcurve_select_neighbors(curve, LESS)?; }
        Ok(FINISHED)
    })
}

fn graph_adjust_segment<const OP: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let factor = number(kw, "factor", 0.)?;
    let adjustment = match OP {
        0 => KeySegmentEdit::Breakdown { factor },
        1 => KeySegmentEdit::Ease { factor, sharpness: number(kw, "sharpness", 2.)?.max(0.001) },
        2 => KeySegmentEdit::ScaleFromNeighbor {
            factor,
            from_left: choice(kw, "anchor", "LEFT", &["LEFT", "RIGHT"])? == "LEFT",
        },
        3 => KeySegmentEdit::BlendOffset { factor },
        4 => KeySegmentEdit::BlendToEase { factor },
        5 => KeySegmentEdit::BlendToNeighbor { factor },
        6 => KeySegmentEdit::Shear { factor, from_left: choice(kw,"direction","FROM_LEFT",&["FROM_LEFT","FROM_RIGHT"])? == "FROM_LEFT" },
        _ => unreachable!(),
    };
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, true)?;
    e.transaction(|e| {
        for curve in curves {
            if e.value(curve)?.int("flag") & 2 != 0 { e.fcurve_adjust_segments(curve, adjustment)?; }
        }
        Ok(FINISHED)
    })
}

fn graph_blend_default(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let factor = number(kw,"factor",0.)?;
    let space = editor(e,t,SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    if factor == 0. { return Ok(FINISHED); }
    let owners = animation_data(e,t,space)?;
    let curves = editor_curves(e,t,space,SPACE_GRAPH,true)?;
    e.transaction(|e| {
        for curve in curves {
            let raw = e.value(curve)?;
            if raw.int("flag") & 2 == 0 || !raw.array("bezt").any(|key| key.int("f2") & 1 != 0) { continue; }
            let path = raw.string("rna_path");
            let index = raw.int("array_index").max(0) as usize;
            let mut value = None;
            for &(owner,ad) in &owners {
                if owner.old() != curve.owner() && e.ptr(ad,"action")?.is_none_or(|a| a.old() != curve.owner()) { continue; }
                let ty = e.value(owner)?.ty();
                let Some(next) = super::super::rna::apidata::numeric_property_default(ty,path,index) else {
                    if e.get_json(owner,path).is_ok() {
                        return Err(ShimError::unsupported(format!("factor={factor}: unknown RNA default for {ty}.{path}")));
                    }
                    continue;
                };
                if value.is_some_and(|v| v != next) {
                    return Err(ShimError::unsupported(format!("factor={factor}: ambiguous RNA default for {path}")));
                }
                value = Some(next);
            }
            if let Some(value) = value {
                e.fcurve_adjust_segments(curve,KeySegmentEdit::BlendToDefault { factor,value })?;
            }
        }
        Ok(FINISHED)
    })
}

fn graph_modifier<const ADD:bool>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = if ADD { "ALL" } else { choice(kw,"mode","ALL",&["ALL","FIRST","TYPE"])? };
    let active = ADD && operator_bool(kw,"only_active",false)?;
    let type_ = choice(kw,"type","NULL",&["NULL","GENERATOR","FNGENERATOR","ENVELOPE","CYCLES","NOISE","LIMITS","STEPPED","SMOOTH"])?;
    let space = editor(e,t,SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curve_channels(e,t,space,SPACE_GRAPH,true,!active)?;
    e.transaction(|e| {
        for curve in curves {
            if e.value(curve)?.int("flag") & (if active { 4 } else { 2 }) == 0 { continue; }
            if ADD {
                if type_ == "NULL" { return Err(ShimError::value("type=NULL: modifier could not be added")); }
                let modifier = e.fmodifier_new(curve,type_)?;
                e.editor_activate_fmodifier(curve,modifier)?;
            } else {
                for modifier in e.collection_items(curve,"modifiers")? {
                    if mode != "TYPE" || e.get_json(modifier,"type")?.as_str() == Some(type_) {
                        e.fmodifier_remove(curve,modifier)?;
                        if mode == "FIRST" { break; }
                    }
                }
            }
        }
        Ok(FINISHED)
    })
}

fn graph_reveal(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let select = operator_bool(kw,"select",true)?;
    let space = editor(e,t,SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curve_channels(e,t,space,SPACE_GRAPH,false,false)?;
    e.transaction(|e| {
        for curve in curves { e.editor_reveal_fcurve(curve,select)?; }
        Ok(FINISHED)
    })
}

fn graph_euler_filter(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e,t,SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let mut groups: Vec<(u64,String,[Option<Handle>;3])> = Vec::new();
    for curve in editor_curves(e,t,space,SPACE_GRAPH,true)? {
        let raw = e.value(curve)?;
        let path = raw.string("rna_path");
        let index = raw.int("array_index") as usize;
        if raw.int("flag") & 2 == 0 || index >= 3 || !path.contains("rotation_euler") { continue; }
        if let Some((_,_,curves)) = groups.last_mut().filter(|(owner,other,_)| *owner == curve.owner() && other == path) {
            curves[index] = Some(curve);
        } else {
            let mut axes = [None;3];
            axes[index] = Some(curve);
            groups.push((curve.owner(),path.to_owned(),axes));
        }
    }
    e.transaction(|e| {
        let mut filtered = false;
        for (_,_,axes) in groups { filtered |= e.fcurve_filter_euler(axes)?; }
        Ok(if filtered { FINISHED } else { CANCELLED })
    })
}

fn graph_equalize_handles(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(kw, "side", "LEFT", &["LEFT", "RIGHT", "BOTH"])?;
    let length = number(kw, "handle_length", 5.)?.max(0.1);
    let flatten = operator_bool(kw, "flatten", false)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, true)?;
    e.transaction(|e| {
        for curve in curves { e.fcurve_equalize_handles(curve, side != "RIGHT", side != "LEFT", length, flatten)?; }
        Ok(FINISHED)
    })
}

fn graph_select_region<const CIRCLE: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    let include = operator_bool(kw, "include_handles", true)?;
    let curve_selection = operator_bool(kw, "use_curve_selection", true)?;
    operator_bool(kw, "wait_for_input", true)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    require_unmapped_time(e, t, space, mode)?;
    let flags = e.value(space)?.int("flag");
    if flags & (1 << 14) != 0 {
        return Err(ShimError::unsupported(format!("mode={mode}: Graph Editor normalization is enabled")));
    }
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("expected a Graph Editor region"))?)?;
    let x_axis = view_axis(region, true)?;
    let y_axis = view_axis(region, false)?;
    let (bounds, center, axis) = if CIRCLE {
        let x = pixel(kw, "x", 0)? as f32;
        let y = pixel(kw, "y", 0)? as f32;
        let radius = pixel(kw, "radius", 25)?.max(1) as f32;
        ([x-radius, x+radius, y-radius, y+radius], Some((x,y,radius)), None)
    } else {
        operator_bool(kw, "tweak", false)?;
        let bounds = [
            pixel(kw, "xmin", 0)? as f32, pixel(kw, "xmax", 0)? as f32,
            pixel(kw, "ymin", 0)? as f32, pixel(kw, "ymax", 0)? as f32,
        ];
        let axis = operator_bool(kw, "axis_range", false)?
            .then(|| usize::from(bounds[1]-bounds[0] < bounds[3]-bounds[2]));
        (bounds, None, axis)
    };
    let x = [x_axis.view(bounds[0]), x_axis.view(bounds[1])];
    let y = [y_axis.view(bounds[2]), y_axis.view(bounds[3])];
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    let select = mode != "SUB";
    e.transaction(|e| {
        if mode == "SET" {
            for &curve in &curves {
                e.fcurve_select_keys(curve, Some(false))?;
                e.graph_editor_set_curve_selected(curve, false, false)?;
            }
        }
        let mut any = false;
        for &curve in &curves {
            let data_path = e.get_json(curve, "data_path")?;
            let angular = data_path.as_str().is_some_and(|s| s.ends_with("rotation_euler"));
            let unit_scale = if angular { 180. / std::f32::consts::PI } else { 1. };
            let hit = |[tx, vy]: [f32; 2]| {
                if let Some(which) = axis {
                    return if which == 0 { x[0] < tx && tx < x[1] } else { y[0] < vy && vy < y[1] };
                }
                let vy = vy * unit_scale;
                if let Some((cx, cy, radius)) = center {
                    let dx = x_axis.pixel(tx) - cx;
                    let dy = y_axis.pixel(vy) - cy;
                    dx*dx + dy*dy < radius*radius
                } else {
                    (x[0]..=x[1]).contains(&tx) && (y[0]..=y[1]).contains(&vy)
                }
            };
            if e.fcurve_select_key_parts(curve, select, include && flags & 4 == 0, flags & (1 << 9) != 0, hit)? {
                any = true;
                if select { e.set_bool(curve, "select", true)?; }
            }
        }
        if !any && curve_selection {
            let mut active = None;
            for &curve in &curves {
                let data_path = e.get_json(curve, "data_path")?;
                let angular = data_path.as_str().is_some_and(|s| s.ends_with("rotation_euler"));
                let scale = if angular { std::f32::consts::PI / 180. } else { 1. };
                if e.fcurve_passes_value_range(curve, x, [y[0]*scale, y[1]*scale])? {
                    e.set_bool(curve, "select", select)?;
                    e.fcurve_select_keys(curve, Some(select))?;
                    if select { active = Some(curve); }
                }
            }
            if let Some(active) = active {
                for curve in curves {
                    let selected = e.value(curve)?.int("flag") & 2 != 0;
                    e.graph_editor_set_curve_selected(curve, selected, curve == active)?;
                }
            }
        }
        Ok(FINISHED)
    })
}

fn graph_decimate(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "RATIO", &["RATIO", "ERROR"])?;
    let factor = number(kw, "factor", 1./3.)?.clamp(0.,1.);
    let margin = number(kw, "remove_error_margin", 0.)?.max(0.);
    let (ratio,error) = if mode == "ERROR" { (1.,margin*margin) } else { (factor,f32::MAX) };
    if ratio == 0. || error == 0. { return Ok(FINISHED); }
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, true)?;
    e.transaction(|e| {
        for curve in curves {
            if !e.fcurve_decimate_selection(curve, ratio, error)? {
                warnings.push("Decimate: Skipping non linear/Bézier keyframes!".into());
            }
        }
        Ok(FINISHED)
    })
}

fn graph_smooth<const GAUSSIAN: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let filter = if GAUSSIAN {
        KeyFilter::gaussian(
            pixel(kw, "filter_width", 6)?.clamp(1, 64) as usize,
            number(kw, "sigma", 0.33)?.max(0.001),
            number(kw, "factor", 1.)?.max(0.),
        )
    } else {
        let scene = e.value(t.scene(e)?)?;
        let fps = scene.int("r.frs_sec") as f32 / scene.float("r.frs_sec_base");
        KeyFilter::butterworth(
            pixel(kw, "filter_order", 4)?.clamp(1, 32) as usize,
            pixel(kw, "samples_per_frame", 1)?.clamp(1, 64) as usize,
            number(kw, "cutoff_frequency", 3.)?.max(0.),
            fps,
            number(kw, "blend", 1.)?.max(0.),
            pixel(kw, "blend_in_out", 1)?.max(0) as usize,
        )?
    };
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, true)?;
    e.transaction(|e| {
        for curve in curves {
            if e.value(curve)?.int("flag") & 2 != 0 { e.fcurve_smooth_selection(curve, &filter)?; }
        }
        Ok(FINISHED)
    })
}

fn graph_select_all(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let command = choice(kw, "action", "TOGGLE", SELECT_ACTIONS)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    let mut any = false;
    let mut active = None;
    for &curve in &curves {
        let v = e.value(curve)?;
        if v.int("flag") & 4 != 0 && active.is_none() { active = Some(curve); }
        if command == "TOGGLE" && !any {
            any = v.array("bezt").take(v.int("totvert").max(0) as usize)
                .any(|k| (k.int("f1") | k.int("f2") | k.int("f3")) & 1 != 0);
        }
    }
    let select = match Selection::from_choice(command, any) {
        Selection::Select => Some(true),
        Selection::Deselect => Some(false),
        Selection::Invert => None,
    };
    e.transaction(|e| {
        for curve in curves {
            e.fcurve_select_keys(curve, select)?;
            e.graph_editor_set_curve_selected(curve, select != Some(false), Some(curve) == active)?;
        }
        Ok(FINISHED)
    })
}

fn graph_hide(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let unselected = operator_bool(kw, "unselected", false)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    let reveal = if unselected { editor_curve_channels(e, t, space, SPACE_GRAPH, false, false)? } else { Vec::new() };
    e.transaction(|e| {
        for curve in curves {
            if (e.value(curve)?.int("flag") & 2 != 0) != unselected {
                e.set_bool(curve, "hide", true)?;
                e.set_bool(curve, "select", false)?;
            }
        }
        for curve in reveal {
            if e.value(curve)?.int("flag") & 2 != 0 { e.set_bool(curve, "hide", false)?; }
        }
        Ok(FINISHED)
    })
}

fn number(kw: &Map<String, Value>, key: &str, fallback: f32) -> Rna<f32> {
    kw.get(key).map_or(Ok(fallback), |v| {
        v.as_f64().map(|n| n as f32).filter(|n| n.is_finite())
            .ok_or_else(|| ShimError::value(format!("{key}={v}: expected a finite number")))
    })
}

pub(super) fn playback_range(e: &NativeEngine, scene: Handle) -> Rna<(i32, i32)> {
    let v = e.value(scene)?;
    let fields = if e.get_json(scene, "use_preview_range")?.as_bool() == Some(true) {
        ("r.psfra", "r.pefra")
    } else { ("r.sfra", "r.efra") };
    Ok((v.int(fields.0) as i32, v.int(fields.1) as i32))
}

fn round_frame(frame: f32) -> i32 { (frame + 0.5).floor() as i32 }

fn write_frame(e: &mut NativeEngine, scene: Handle, frame: i32, subframe: f32) -> Rna<()> {
    if e.active_scene()? != scene {
        return Err(ShimError::unsupported("changing a frame outside the active scene"));
    }
    e.frame_set_subframe(frame.clamp(-1_048_574, 1_048_574), subframe)
}

fn graph_cursor_set(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let frame = number(kw, "frame", 0.)?.clamp(-1_048_574., 1_048_574.);
    let value = number(kw, "value", 0.)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let drivers = e.value(space)?.int("mode") == 1;
    let scene = t.scene(e)?;
    e.transaction(|e| {
        if !drivers {
            let mut frame = round_frame(frame);
            if e.value(scene)?.int("r.flag") & 2 != 0 {
                let (start, end) = playback_range(e, scene)?;
                frame = frame.clamp(start, end.max(start));
            }
            write_frame(e, scene, frame, 0.)?;
        }
        e.graph_editor_set_cursor(space, drivers.then_some(frame), value)?;
        Ok(FINISHED)
    })
}

fn graph_frame_jump(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    if e.value(space)?.int("flag") & (1 << 14) != 0 {
        return Err(ShimError::unsupported("measuring values with Graph Editor normalization enabled"));
    }
    for (_, ad) in animation_data(e, t, space)? {
        if e.value(ad)?.int("flag") & ADT_TWEAK_MODE != 0 {
            return Err(ShimError::unsupported("mapping NLA tweak-mode keyframe time"));
        }
    }
    let mut sum = [0.; 2];
    let mut count = 0;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, false)? {
        let r = e.value(curve)?;
        for k in r.array("bezt").take(r.int("totvert").max(0) as usize) {
            if k.int("f2") & 1 == 0 { continue; }
            let vec = k.floats::<9>("vec");
            sum[0] += vec[3];
            sum[1] += vec[4];
            count += 1;
        }
    }
    if count == 0 { return Ok(FINISHED); }
    let drivers = e.value(space)?.int("mode") == 1;
    let frame = sum[0] / count as f32;
    let value = sum[1] / count as f32;
    let scene = t.scene(e)?;
    e.transaction(|e| {
        if !drivers { write_frame(e, scene, round_frame(frame), 0.)?; }
        e.graph_editor_set_cursor(space, drivers.then_some(frame), value)?;
        Ok(FINISHED)
    })
}

fn graph_preview_range(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let scene = t.scene(e)?;
    let range = selected_frames(e, t, space, SPACE_GRAPH, true)?
        .map(|(min, max, _)| {
            let pad = if max-min < 0.01 { 0.005 } else { 0. };
            (round_frame(min-pad), round_frame(max+pad))
        }).unwrap_or(playback_range(e, scene)?);
    preview_range(e, scene, range.0, range.1.max(range.0))
}

fn graph_to_samples(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, true)?;
    let (start, end) = playback_range(e, t.scene(e)?)?;
    e.transaction(|e| {
        for curve in curves {
            let r = e.value(curve)?;
            if r.int("flag") & 2 == 0 || r.ptr("bezt") == 0 { continue; }
            if r.list("modifiers").next().is_some() {
                return Err(ShimError::unsupported("sampling an FCurve with modifiers"));
            }
            e.fcurve_convert(curve, start, end.saturating_add(1), true)?;
        }
        Ok(FINISHED)
    })
}

fn change_frame_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| match ty {
        SPACE_ACTION | SPACE_NLA | 20 => true,
        8 => t.region.and_then(|r| e.value(r).ok()).is_some_and(|v| v.int("regiontype") == 0),
        _ => false,
    })
}

fn change_frame(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    // These options only affect the modal path in Blender.
    for key in ["snap", "seq_solo_preview", "pass_through_on_strip_handles"] {
        operator_bool(kw, key, false)?;
    }
    let frame = number(kw, "frame", 0.)?.clamp(-1_048_574., 1_048_574.);
    let scene = t.scene(e)?;
    let (whole, fraction) = if e.value(scene)?.int("r.flag") & 8 != 0 {
        (frame.trunc() as i32, frame.fract())
    } else { (round_frame(frame), 0.) };
    if fraction < 0. {
        return Err(ShimError::unsupported(format!("frame={frame}: negative subframe")));
    }
    write_frame(e, scene, whole, fraction)?;
    Ok(FINISHED)
}

fn selected_frames(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, range: bool) -> Rna<Option<(f32, f32, f32)>> {
    for (_, ad) in animation_data(e, t, space)? {
        if e.value(ad)?.int("flag") & ADT_TWEAK_MODE != 0 {
            return Err(ShimError::unsupported("mapping NLA tweak-mode keyframe time"));
        }
    }
    if ty == SPACE_ACTION && t.active(e).is_some_and(|h| {
        e.ptr(h, "data").ok().flatten().and_then(|data| e.value(data).ok())
            .is_some_and(|v| v.ty() == "GreasePencil")
    }) {
        return Err(ShimError::unsupported("reading Grease Pencil frames as action keyframes"));
    }
    let mut first = f32::INFINITY;
    let mut last = f32::NEG_INFINITY;
    let mut sum = 0.;
    let mut count = 0;
    for curve in editor_curves(e, t, space, ty, false)? {
        let record = e.value(curve)?;
        let total = record.int("totvert").max(0) as usize;
        if range && record.ptr("bezt") == 0 {
            for point in record.array("fpt").take(total) {
                let frame = point.floats::<2>("vec")[0];
                first = first.min(frame);
                last = last.max(frame);
                count += 1;
            }
        }
        for key in record.array("bezt").take(total) {
            if key.int("f2") & 1 != 0 || range && (key.int("f1") | key.int("f3")) & 1 != 0 {
                let frame = key.floats::<9>("vec")[3];
                first = first.min(frame);
                last = last.max(frame);
                sum += frame;
                count += 1;
            }
        }
    }
    Ok((count != 0).then(|| (first, last, sum / count as f32)))
}

fn action_frame_jump(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    if let Some((_, _, average)) = selected_frames(e, t, space, SPACE_ACTION, false)? {
        e.frame_set((average + 0.5).floor() as i32)?;
    }
    Ok(FINISHED)
}

fn key_preview_range<const SPACE: i64>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let Some((mut first, mut last, _)) = selected_frames(e, t, space, SPACE, true)? else { return Ok(CANCELLED); };
    if last - first < 0.001 {
        first -= 0.0005;
        last += 0.0005;
    }
    let start = first.floor() as i32;
    preview_range(e, t.scene(e)?, start, (last.ceil() as i32).max(start + 1))
}

fn nla_data(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, Handle)>> {
    let space = editor(e, t, SPACE_NLA).ok_or_else(|| ShimError::missing("expected an NLA Editor"))?;
    animation_data(e, t, space)
}

fn active_nla_data(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    let mut active = None;
    for (owner, ad) in nla_data(e, t)? {
        if e.value(ad)?.list("nla_tracks").any(|track| track.int("flag") & 1 != 0) {
            return Ok(Some(ad));
        }
        if Some(owner) == t.active(e) || e.value(ad)?.int("flag") & (1 << 15) != 0 {
            active = Some(ad);
        }
    }
    Ok(active)
}

fn nla_action_unlink_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    nla_area(e, t, mode) && active_nla_data(e, t).map_or(true, |ad| ad.is_some())
}

fn nla_action_unlink(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let force = operator_bool(kw, "force_delete", false)?;
    let Some(ad) = active_nla_data(e, t)? else { return Ok(CANCELLED); };
    e.transaction(|e| {
        e.nla_unlink_active_action(ad, force)?;
        Ok(FINISHED)
    })
}

fn indexed_nla_action(e: &NativeEngine, t: &Targets, index: i64) -> Rna<Handle> {
    let space = editor(e, t, SPACE_NLA).ok_or_else(|| ShimError::missing("expected an NLA Editor"))?;
    let space = e.value(space)?;
    let settings = space.follow("ads");
    let hide_empty = settings.is_some_and(|s| s.int("filterflag") & ADS_NLA_NO_ACTION != 0);
    let sort = settings.is_none_or(|s| s.int("flag") & ADS_NO_DATABLOCK_SORT == 0);
    let mut objects = Vec::new();
    for (owner, ad) in nla_data(e, t)? {
        let raw = e.value(ad)?;
        let has_action_row = !hide_empty || raw.ptr("action") != 0;
        let tracks = raw.list("nla_tracks").count();
        if !has_action_row && tracks == 0 { continue; }
        let owner = e.value(owner)?;
        if owner.ty() != "Object" {
            return Err(ShimError::unsupported(format!("track_index={index}: NLA index includes non-object animation channels")));
        }
        let collapsed = owner.int("nlaflag") & OB_ADS_COLLAPSED != 0;
        objects.push((owner.id_name(), ad, !collapsed && has_action_row, if collapsed { 1 } else { 1 + usize::from(has_action_row) + tracks }));
    }
    if sort {
        objects.sort_by(|a, b| super::object_weights::natural_cmp(a.0, b.0));
    }
    let mut row = index as usize;
    for (_, ad, action, count) in objects {
        if row < count {
            return if row == 1 && action {
                Ok(ad)
            } else {
                Err(ShimError::value(format!("track_index={index}: row is not an NLA Active Action")))
            };
        }
        row -= count;
    }
    Err(ShimError::value(format!("track_index={index}: no such NLA row")))
}

fn nla_action_pushdown(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let index = kw.get("track_index").map_or(Ok(-1), |value| value.as_i64()
        .ok_or_else(|| ShimError::value(format!("track_index={value}: expected an integer"))))?.clamp(-1, i32::MAX as i64);
    let ad = if index == -1 {
        active_nla_data(e, t)?.ok_or_else(|| ShimError::missing("track_index=-1: no active AnimData block"))?
    } else {
        indexed_nla_action(e, t, index)?
    };
    if e.value(ad)?.int("flag") & ADT_TWEAK_MODE != 0 { return Ok(CANCELLED); }
    let Some(action) = e.action_binding_get(ad, false)? else { return Ok(CANCELLED); };
    e.transaction(|e| {
        e.nla_push_active_action(ad, action)?;
        Ok(FINISHED)
    })
}

fn nla_strips(e: &NativeEngine, t: &Targets, editable: bool) -> Rna<Vec<Handle>> {
    let mut out = Vec::new();
    for (owner, ad) in nla_data(e, t)? {
        let id = e.value(owner)?;
        if editable && id.ptr("id.lib") != 0 { continue; }
        let override_id = id.ptr("id.override_library") != 0;
        for track in e.collection_items(ad, "nla_tracks")? {
            let flags = e.value(track)?.int("flag");
            if editable && (flags & TRACK_PROTECTED != 0 || override_id && flags & TRACK_LOCAL_OVERRIDE == 0) {
                continue;
            }
            out.extend(e.collection_items(track, "strips")?);
        }
    }
    Ok(out)
}

#[derive(Clone, Copy)]
enum Selection { Select, Deselect, Invert }

impl Selection {
    fn from_choice(choice: &str, any_selected: bool) -> Self {
        match choice {
            "SELECT" => Self::Select,
            "DESELECT" => Self::Deselect,
            "INVERT" => Self::Invert,
            _ if any_selected => Self::Deselect,
            _ => Self::Select,
        }
    }

    fn applies(self, selected: bool) -> bool {
        match self { Self::Select => true, Self::Deselect => false, Self::Invert => !selected }
    }
}

const SELECT_ACTIONS: &[&str] = &["TOGGLE", "SELECT", "DESELECT", "INVERT"];

fn action_select_all(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let command = choice(kw, "action", "TOGGLE", SELECT_ACTIONS)?;
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    let mut any = false;
    if command == "TOGGLE" {
        for &curve in &curves {
            let record = e.value(curve)?;
            any = record.array("bezt").take(record.int("totvert").max(0) as usize)
                .any(|key| (key.int("f1") | key.int("f2") | key.int("f3")) & 1 != 0);
            if any { break; }
        }
    }
    let selection = match Selection::from_choice(command, any) {
        Selection::Select => Some(true),
        Selection::Deselect => Some(false),
        Selection::Invert => None,
    };
    e.transaction(|e| {
        for curve in curves { e.fcurve_select_keys(curve, selection)?; }
        Ok(FINISHED)
    })
}

fn nla_track_editable(e: &NativeEngine, track: Handle, override_id: bool) -> Rna<bool> {
    let flags = e.value(track)?.int("flag");
    Ok(flags & TRACK_PROTECTED == 0 && (!override_id || flags & TRACK_LOCAL_OVERRIDE != 0))
}

fn nla_edit_tracks(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, Handle)>> {
    let mut out = Vec::new();
    for (owner, ad) in nla_data(e, t)? {
        let id = e.value(owner)?;
        if id.ptr("id.lib") != 0 { continue; }
        let override_id = id.ptr("id.override_library") != 0;
        for track in e.collection_items(ad, "nla_tracks")? {
            if nla_track_editable(e, track, override_id)? { out.push((ad, track)); }
        }
    }
    Ok(out)
}

fn nla_add_actionclip(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = if let Some(value) = kw.get("action") {
        let name = value.as_str().ok_or_else(|| ShimError::value(format!("action={value}: expected an Action name")))?;
        e.find(Kind::Action, name)?
    } else {
        e.items(Kind::Action).into_iter().next().ok_or_else(|| ShimError::value("no valid action to add"))?
    };
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as i32;
    let root = e.value(action)?.int("idroot");
    let data = nla_data(e, t)?;
    e.transaction(|e| {
        for (owner, ad) in data {
            let id = e.value(owner)?;
            if id.ptr("id.lib") != 0 { continue; }
            let code = e.kind(owner)?.code().as_bytes();
            if root != 0 && code.len() == 2 && root != i64::from(u16::from_le_bytes([code[0], code[1]])) {
                return Err(ShimError::value(format!("action={:?}: incompatible ID type", e.value(action)?.id_name())));
            }
            let override_id = id.ptr("id.override_library") != 0;
            let adt = e.value(ad)?;
            let active = if adt.ptr("nla_tracks.first") == 0 && adt.int("flag") & ADT_UI_SELECTED != 0 {
                Some(e.nla_track_new(ad, None)?)
            } else {
                e.collection_items(ad, "nla_tracks")?.into_iter().find(|&h| e.value(h).is_ok_and(|r| r.int("flag") & 1 != 0))
            };
            let Some(track) = active else { continue; };
            if !nla_track_editable(e, track, override_id)? { continue; }
            if e.nla_strip_try_new(track, "", frame, action)?.is_none() {
                let extra = e.nla_track_new(ad, None)?;
                e.nla_strip_new(extra, "", frame, action)?;
            }
        }
        Ok(FINISHED)
    })
}

fn nla_duplicate(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let linked = operator_bool(kw, "linked", false)?;
    let tracks = nla_edit_tracks(e, t)?;
    e.transaction(|e| {
        let mut changed = false;
        for (ad, track) in tracks.into_iter().rev() {
            for strip in e.collection_items(track, "strips")? {
                if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 {
                    e.nla_strip_duplicate(ad, track, strip, linked)?;
                    changed = true;
                }
            }
        }
        Ok(if changed { FINISHED } else { CANCELLED })
    })
}

fn nla_duplicate_move<const LINKED: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let properties = |name| kw.get(name).map(|v| {
        v.as_object().ok_or_else(|| ShimError::value(format!("{name}={v}: expected operator arguments")))
    }).transpose();
    let mut linked = LINKED;
    if let Some(args) = properties("NLA_OT_duplicate")? {
        for (key, value) in args {
            if key != "linked" { return Err(ShimError::unsupported(format!("NLA_OT_duplicate.{key}={value}"))); }
        }
        linked = operator_bool(args, "linked", LINKED)?;
    }
    let mut delta = 0.;
    if let Some(args) = properties("TRANSFORM_OT_translate")? {
        for (key, value) in args {
            if key != "value" { return Err(ShimError::unsupported(format!("TRANSFORM_OT_translate.{key}={value}"))); }
        }
        if let Some(value) = args.get("value") {
            let [x, y, z] = serde_json::from_value::<[f32; 3]>(value.clone())
                .map_err(|_| ShimError::value(format!("TRANSFORM_OT_translate.value={value}: expected XYZ numbers")))?;
            if !x.is_finite() || y != 0. || z != 0. {
                return Err(ShimError::unsupported(format!("TRANSFORM_OT_translate.value={value}: only finite frame offsets along X are supported")));
            }
            delta = x;
        }
    }
    let tracks = nla_edit_tracks(e, t)?;
    e.transaction(|e| {
        let mut copies = Vec::new();
        for (ad, track) in tracks.into_iter().rev() {
            for strip in e.collection_items(track, "strips")? {
                if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 {
                    copies.push(e.nla_strip_duplicate_at(ad, track, strip, linked)?);
                }
            }
        }
        if copies.is_empty() { return Ok(CANCELLED); }
        if delta != 0. {
            for (track, copy) in copies { e.nla_strip_move_frames(track, copy, delta)?; }
        }
        Ok(FINISHED)
    })
}

fn nla_make_single_user(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    operator_bool(kw, "confirm", true)?;
    let strips = nla_strips(e, t, true)?;
    e.transaction(|e| {
        for strip in strips.into_iter().rev() {
            if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 { e.nla_strip_make_single_user(strip, false)?; }
        }
        Ok(FINISHED)
    })
}

fn nla_apply_scale(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let strips = nla_strips(e, t, true)?;
    e.transaction(|e| {
        for strip in strips {
            if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 { e.nla_strip_apply_scale(strip)?; }
        }
        Ok(FINISHED)
    })
}

fn nla_clear_scale(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    for (ad,track) in nla_edit_tracks(e,t)? {
        if e.value(ad)?.int("flag") & (1<<2) != 0 { continue; }
        for strip in e.collection_items(track,"strips")? {
            let raw = e.value(strip)?;
            if raw.int("type") == 0 && raw.int("flag") & STRIP_SELECTED != 0 {
                e.set_json(strip,"scale",serde_json::json!(1.0))?;
            }
        }
    }
    Ok(FINISHED)
}

fn nla_snap(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(kw, "type", "CFRA", &["CFRA", "NEAREST_FRAME", "NEAREST_SECOND", "NEAREST_MARKER"])?;
    let scene = e.value(t.scene(e)?)?;
    let current = scene.int("r.cfra") as f32;
    let fps = scene.int("r.frs_sec") as f32 / scene.float("r.frs_sec_base");
    let markers: Vec<_> = if mode == "NEAREST_MARKER" { scene.list("markers").map(|m| m.int("frame") as f32).collect() }
        else { Vec::new() };
    let target = |t: f32| match mode {
        "CFRA" => current,
        "NEAREST_SECOND" => (t / fps + 0.5).floor() * fps,
        "NEAREST_MARKER" => markers.iter().copied().min_by(|a,b| (t-a).abs().total_cmp(&(t-b).abs())).unwrap_or((t+0.5).floor()),
        _ => (t+0.5).floor(),
    };
    let tracks = nla_edit_tracks(e, t)?;
    e.transaction(|e| {
        for (ad, track) in tracks.into_iter().rev() { e.nla_snap_track(ad, track, target)?; }
        Ok(FINISHED)
    })
}

fn nla_split_or_meta<const META: bool>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as f32;
    let tracks = nla_edit_tracks(e, t)?;
    e.transaction(|e| {
        for (ad, track) in tracks {
            if META { e.nla_strip_group_selected(ad, track)?; }
            else {
                for strip in e.collection_items(track, "strips")? {
                    if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 { e.nla_strip_split(ad, track, strip, frame)?; }
                }
            }
        }
        Ok(FINISHED)
    })
}

fn nla_select_all(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = choice(kw, "action", "TOGGLE", SELECT_ACTIONS)?;
    let strips = nla_strips(e, t, false)?;
    let any = action == "TOGGLE" && strips.iter().any(|&h| e.value(h).is_ok_and(|v| v.int("flag") & STRIP_SELECTED != 0));
    let mode = Selection::from_choice(action, any);
    e.transaction(|e| {
        for h in strips {
            let flags = e.value(h)?.int("flag");
            let selected = flags & STRIP_SELECTED != 0;
            if selected != mode.applies(selected) { e.set_bool(h, "select", !selected)?; }
            if flags & 1 != 0 { e.set_bool(h, "active", false)?; }
        }
        Ok(())
    })?;
    Ok(FINISHED)
}

fn nla_mute_toggle(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let strips = nla_strips(e, t, true)?;
    e.transaction(|e| {
        for h in strips {
            let flags = e.value(h)?.int("flag");
            if flags & STRIP_SELECTED != 0 { e.set_bool(h, "mute", flags & STRIP_MUTED == 0)?; }
        }
        Ok(())
    })?;
    Ok(FINISHED)
}

fn nla_tracks_add(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let above = operator_bool(kw, "above_selected", false)?;
    let data = nla_data(e, t)?;
    e.transaction(|e| {
        let mut added = false;
        for (owner, ad) in data {
            let id = e.value(owner)?;
            if id.ptr("id.lib") != 0 { continue; }
            let tracks = e.collection_items(ad, "nla_tracks")?;
            if tracks.is_empty() {
                if e.value(ad)?.int("flag") & ADT_UI_SELECTED != 0 {
                    if id.ptr("id.override_library") != 0 { return Err(ShimError::unsupported("adding NLA tracks on library overrides")); }
                    e.nla_track_new(ad, None)?;
                    added = true;
                }
                continue;
            }
            let override_id = id.ptr("id.override_library") != 0;
            for track in tracks {
                if e.value(track)?.int("flag") & TRACK_SELECTED == 0 { continue; }
                if override_id { return Err(ShimError::unsupported("adding NLA tracks on library overrides")); }
                e.nla_track_new(ad, above.then_some(track))?;
                added = true;
                if !above { break; }
            }
        }
        Ok(if added { FINISHED } else { CANCELLED })
    })
}

fn nla_tracks_delete(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let data = nla_data(e, t)?;
    e.transaction(|e| {
        for (owner, ad) in data {
            let id = e.value(owner)?;
            if id.ptr("id.lib") != 0 { continue; }
            let override_id = id.ptr("id.override_library") != 0;
            for track in e.collection_items(ad, "nla_tracks")? {
                let flag = e.value(track)?.int("flag");
                if flag & TRACK_SELECTED != 0 && (!override_id || flag & TRACK_LOCAL_OVERRIDE != 0) {
                    e.nla_track_remove(ad, track)?;
                }
            }
        }
        Ok(FINISHED)
    })
}

fn edit_nla_strips<const DIRECTION: i8>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let data = nla_data(e, t)?;
    e.transaction(|e| {
        for (owner, ad) in data {
            let id = e.value(owner)?;
            if id.ptr("id.lib") != 0 { continue; }
            let local_only = id.ptr("id.override_library") != 0;
            let tracks = e.collection_items(ad, "nla_tracks")?;
            let eligible = |e: &NativeEngine, track| -> Rna<bool> {
                let flags = e.value(track)?.int("flag");
                Ok(flags & TRACK_PROTECTED == 0 && (!local_only || flags & TRACK_LOCAL_OVERRIDE != 0))
            };
            for index in 0..tracks.len() {
                let at = if DIRECTION > 0 { tracks.len()-1-index } else { index };
                let track = tracks[at];
                if !eligible(e, track)? { continue; }
                let strips = e.collection_items(track, "strips")?;
                if DIRECTION == 0 {
                    let mut remove = vec![false; strips.len()];
                    for (i, &strip) in strips.iter().enumerate() {
                        if e.value(strip)?.int("flag") & STRIP_SELECTED == 0 { continue; }
                        remove[i] = true;
                        for j in [i.checked_sub(1), i.checked_add(1)] {
                            if let Some(j) = j.filter(|&j| j < strips.len()) {
                                if e.value(strips[j])?.int("type") == 1 { remove[j] = true; }
                            }
                        }
                    }
                    for (strip, remove) in strips.into_iter().zip(remove) {
                        if remove { e.nla_strip_remove(track, strip)?; }
                    }
                } else if let Some(&dest) = at.checked_add_signed(isize::from(DIRECTION)).and_then(|i| tracks.get(i)) {
                    if !eligible(e, dest)? { continue; }
                    for strip in strips {
                        if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 {
                            e.nla_strip_move_track(track, dest, strip)?;
                        }
                    }
                }
            }
        }
        Ok(FINISHED)
    })
}

fn area_active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some()
}

fn animation_region(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| matches!(ty, SPACE_GRAPH | SPACE_ACTION | SPACE_NLA))
        && t.region.and_then(|r| e.value(r).ok()).is_some_and(|r| r.int("regiontype") == 0)
}

fn action_region(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    action_area(e, t, mode) && animation_region(e, t, mode)
}

fn nla_window(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    nla_area(e, t, mode) && animation_region(e, t, mode)
}

fn select_channel_box<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    operator_bool(kw, "wait_for_input", true)?;
    operator_bool(kw, "tweak", false)?;
    let horizontal_only = operator_bool(kw, "axis_range", false)?;
    let left = pixel(kw, "xmin", 0)? as f32;
    let right = pixel(kw, "xmax", 0)? as f32;
    let bottom = pixel(kw, "ymin", 0)? as f32;
    let top = pixel(kw, "ymax", 0)? as f32;
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("expected an animation region"))?)?;
    let x_axis = view_axis(region, true)?;
    let y_axis = view_axis(region, false)?;
    let use_axis = horizontal_only.then(|| right - left >= top - bottom);
    // Blender's background UI widget size is zero, so all channel rows
    // collapse to the horizontal time axis even with a valid saved View2D.
    let row_hit = use_axis == Some(true) || (y_axis.view(bottom + 2.)..=y_axis.view(top - 2.)).contains(&0.);
    let x = (x_axis.view(left), x_axis.view(right));
    if SPACE == SPACE_NLA {
        let strips = nla_strips(e, t, false)?;
        return e.transaction(|e| {
            for strip in strips {
                let s = e.value(strip)?;
                let start = s.float("start");
                let end = s.float("end");
                let hit = row_hit && (use_axis == Some(false) || {
                    let strip_len = end - start;
                    let rect_len = (x.1 - x.0).abs();
                    strip_len > 0. && rect_len > 0. && (strip_len == rect_len || (x.0 <= end && x.1 >= start))
                });
                if hit || mode == "SET" {
                    e.set_bool(strip, "select", hit && mode != "SUB")?;
                    e.set_bool(strip, "active", false)?;
                }
            }
            Ok(FINISHED)
        });
    }
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    require_unmapped_time(e, t, space, mode)?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    e.transaction(|e| {
        for curve in curves {
            if mode == "SET" { e.fcurve_select_keys(curve, Some(false))?; }
            if row_hit {
                e.fcurve_select_key_parts(curve, mode != "SUB", false, false, |[frame, _]| {
                    use_axis == Some(false) || x.0 < frame && frame < x.1
                })?;
            }
        }
        Ok(FINISHED)
    })
}

fn action_select_circle(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    for key in ["x", "y", "radius"] { pixel(kw, key, 0)?; }
    operator_bool(kw, "wait_for_input", true)?;
    // A zero-height background channel cannot be mapped into the gesture
    // circle. The pre-deselection is still part of SET.
    if mode != "SET" { return Ok(FINISHED); }
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    e.transaction(|e| {
        for curve in curves { e.fcurve_select_keys(curve, Some(false))?; }
        Ok(FINISHED)
    })
}

pub(super) struct ViewAxis {
    pub start: f32,
    pub span: f32,
    from: f32,
    pixels: f32,
}

impl ViewAxis {
    pub fn view(&self, pixel: f32) -> f32 { self.start + self.span * (pixel - self.from) / self.pixels }
    pub fn pixel(&self, view: f32) -> f32 { self.from + self.pixels * (view - self.start) / self.span }
}

pub(super) fn view_axis(region: ba_blend::Value<'_>, horizontal: bool) -> Rna<ViewAxis> {
    let (min, max, pixel_min, pixel_max) = if horizontal {
        ("v2d.cur.xmin", "v2d.cur.xmax", "v2d.mask.xmin", "v2d.mask.xmax")
    } else {
        ("v2d.cur.ymin", "v2d.cur.ymax", "v2d.mask.ymin", "v2d.mask.ymax")
    };
    let from = region.int(pixel_min) as f32;
    let pixels = region.int(pixel_max) as f32 - from;
    let start = region.float(min);
    let span = region.float(max) - start;
    if pixels <= 0. || !span.is_finite() || span <= 0. {
        return Err(ShimError::unsupported("saved region has no usable View2D mapping"));
    }
    Ok(ViewAxis { start, span, from, pixels })
}

pub(super) fn pixel(kw: &Map<String, Value>, name: &str, default: i32) -> Rna<i32> {
    kw.get(name).map_or(Ok(default), |v| {
        v.as_i64().and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| ShimError::value(format!("{name}={v}: expected a signed pixel coordinate")))
    })
}

fn define_preview_range(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let left = pixel(kw, "xmin", 0)?;
    let right = pixel(kw, "xmax", 0)?;
    pixel(kw, "ymin", 0)?;
    pixel(kw, "ymax", 0)?;
    operator_bool(kw, "wait_for_input", false)?;
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("expected an animation region"))?)?;
    let axis = view_axis(region, true)?;
    let frame = |pixel| axis.view(pixel as f32).max(0.).round() as i32;
    let start = frame(left);
    let end = frame(right).max(start);
    preview_range(e, t.scene(e)?, start, end)
}

fn clear_or_delete_object_keys<const CLEAR: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>,
) -> Rna<&'static str> {
    operator_bool(kw, "confirm", true)?;
    let scene = t.scene(e)?;
    let raw = e.value(scene)?;
    if !CLEAR && raw.int("active_keyingset") != 0 {
        return Err(ShimError::unsupported("keyframe_delete_v3d with an active keying set"));
    }
    let time = raw.int("r.cfra") as f32 + raw.float("r.subframe");
    let mut curves = HashSet::new();
    let mut pending = Vec::new();
    for owner in t.selected(e)? {
        if e.value(owner)?.ptr("id.lib") != 0 { continue; }
        let Some(ad) = e.ptr(owner, "adt")? else { continue; };
        let Some(action) = e.ptr(ad, "action")? else { continue; };
        if e.value(action)?.ptr("id.lib") != 0 { continue; }
        if !CLEAR && e.value(ad)?.int("flag") & ADT_TWEAK_MODE != 0 {
            return Err(ShimError::unsupported("keyframe_delete_v3d with NLA tweak-mode time"));
        }
        let object = e.value(owner)?;
        let pose = (object.int("mode") & (1 << 6) != 0).then(|| object.follow("pose")).flatten();
        for curve in animdata_fcurves(e, ad, action)? {
            let f = e.value(curve)?;
            if pose.is_some() {
                let path = e.get_json(curve, "data_path")?;
                let Some(rest) = path.as_str().and_then(|s| s.strip_prefix("pose.bones[")) else { continue; };
                let mut names = serde_json::Deserializer::from_str(rest).into_iter::<String>();
                let Some(Ok(name)) = names.next() else { continue; };
                if !pose.unwrap().list("chanbase").any(|p| p.string("name") == name && p.int("flag") & (1 << 6) != 0) {
                    continue;
                }
            }
            if !curves.insert(curve) { continue; }
            if f.int("flag") & 8 != 0 || f.follow("grp").is_some_and(|g| g.int("flag") & 4 != 0) {
                if !CLEAR {
                    let path = e.get_json(curve, "data_path")?;
                    reports.push(format!("Not deleting keyframe for locked F-Curve {path}, object '{}'", object.id_name()));
                }
            } else if CLEAR {
                pending.push((curve, None));
            } else if let Some(index) = f.array("bezt").take(f.int("totvert").max(0) as usize)
                .position(|key| (key.floats::<9>("vec")[3] - time).abs() <= 0.01)
            {
                let keep_curve = f.int("totvert") > 1 || f.list("modifiers").next().is_some();
                pending.push((curve, keep_curve.then_some(index)));
            }
        }
    }
    if CLEAR && pending.is_empty() { return Ok(CANCELLED); }
    e.transaction(|e| {
        for (curve, index) in pending {
            if let Some(index) = index { e.fcurve_editor_delete_key(curve, index)?; }
            else { e.fcurve_remove_disposable(curve)?; }
        }
        Ok(FINISHED)
    })
}

fn preview_range(e: &mut NativeEngine, scene: Handle, start: i32, end: i32) -> Rna<&'static str> {
    e.transaction(|e| {
        e.set_bool(scene, "use_preview_range", true)?;
        e.set_json(scene, "frame_preview_start", Value::from(start))?;
        e.set_json(scene, "frame_preview_end", Value::from(end))?;
        Ok(FINISHED)
    })
}

fn nla_preview_range(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let mut start = f32::INFINITY;
    let mut end = f32::NEG_INFINITY;
    for h in nla_strips(e, t, false)? {
        let strip = e.value(h)?;
        if strip.int("flag") & STRIP_SELECTED != 0 {
            start = start.min(strip.float("start"));
            end = end.max(strip.float("end"));
        }
    }
    if start.is_finite() {
        preview_range(e, scene, (start + 0.5).floor() as i32, (end + 0.5).floor() as i32)
    } else {
        let scene_value = e.value(scene)?;
        let start = scene_value.int("r.sfra") as i32;
        let end = scene_value.int("r.efra") as i32;
        preview_range(e, scene, start, end)
    }
}
