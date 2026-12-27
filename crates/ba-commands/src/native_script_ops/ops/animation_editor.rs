//! Data operations in the Dope Sheet, Graph Editor and NLA Editor.

use super::data_blocks::operator_bool;
use super::{Handle, Map, NativeEngine, Op, Rna, Run, ShimError, Targets, Value, choice};
use ba_core::dom::{KeyFilter, KeySegmentEdit, Kind, NlaEditTime};
use super::anim_channels::{discrete, graph_value_coordinates};
use std::collections::{HashMap, HashSet};

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
pub(super) const SPACE_GRAPH: i64 = 2;
pub(super) const SPACE_ACTION: i64 = 12;
pub(super) const SPACE_NLA: i64 = 13;
pub(super) const ADS_ONLY_SELECTED: i64 = 1;
const ADS_ONLY_DRIVERS: i64 = 1 << 1;
const ADS_ONLY_NLA: i64 = 1 << 2;
pub(super) const ADS_NLA_NO_ACTION: i64 = 1 << 25;
const ADS_NO_DATABLOCK_SORT: i64 = 1 << 3;
const ADS_SELECTED_EDIT: i64 = 1 << 3;
pub(super) const ADS_ONLY_ACTIVE_SLOT: i64 = 1 << 5;
const ADS_ONLY_ERRORS: i64 = 1 << 28;
const ADS_INCLUDE_HIDDEN: i64 = 1 << 26;
const ADT_TWEAK_MODE: i64 = 1 << 2;
const ADT_UI_SELECTED: i64 = 1 << 14;
const BASE_SELECTED: i64 = 1;
const BASE_VIEWPORT: i64 = (1 << 1) | (1 << 4);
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

pub(super) fn editor(e: &NativeEngine, t: &Targets, ty: i64) -> Option<Handle> {
    t.area_space(e).and_then(|(actual, space)| (actual == ty).then_some(space))
}

pub(super) fn action_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_ACTION).is_some()
}

pub(super) fn graph_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some()
}

pub(super) fn graph_active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some_and(|space| {
        editor_curves(e, t, space, SPACE_GRAPH, false)
            .is_ok_and(|curves| curves.into_iter().any(|c| e.value(c).is_ok_and(|v| v.int("flag") & 4 != 0)))
    })
}

pub(super) fn graph_visible(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some_and(|space| {
        editor_curves(e, t, space, SPACE_GRAPH, false).map_or(true, |curves| !curves.is_empty())
    })
}

pub(super) fn graph_selected(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_GRAPH).is_some_and(|space| {
        editor_curves(e, t, space, SPACE_GRAPH, false).map_or(true, |curves| {
            curves.into_iter().any(|curve| e.value(curve).is_ok_and(|v| v.int("flag") & 2 != 0))
        })
    })
}

pub(super) fn graph_editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some((ty, space)) = t.area_space(e).filter(|&(ty, _)| matches!(ty, SPACE_GRAPH | SPACE_ACTION)) else { return false; };
    // Unsupported filters must still report an explicit refusal on execution.
    editor_curve_channels(e, t, space, ty, true, true).map_or(true, |curves| !curves.is_empty())
}

pub(super) fn nla_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_NLA).is_some()
}

pub(super) fn nla_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    nla_area(e, t, mode) && !t.active(e).and_then(|ob| e.ptr(ob, "adt").ok().flatten())
        .and_then(|ad| e.value(ad).ok()).is_some_and(|ad| ad.int("flag") & ADT_TWEAK_MODE != 0)
}

pub(super) struct SheetFilter {
    pub(super) bits: i64,
    bits2: i64,
    pub(super) flags: i64,
    search: String,
}

impl SheetFilter {
    pub(super) fn new(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Self> {
        let view = e.value(space)?;
        let settings = view.follow("ads").or_else(|| view.field("ads"));
        let mut bits = settings.map_or(0, |s| s.int("filterflag"));
        let mut bits2 = settings.map_or(0, |s| s.int("filterflag2"));
        if view.ty() == "SpaceIpo" {
            bits &= !(ADS_ONLY_NLA | ADS_ONLY_DRIVERS);
            if view.int("mode") == 1 { bits |= ADS_ONLY_DRIVERS; }
        } else if view.ty() == "SpaceNla" {
            bits = bits & !ADS_ONLY_DRIVERS | ADS_ONLY_NLA;
        } else if view.ty() == "SpaceAction" && view.int("mode") == 6 {
            bits &= ADS_ONLY_ERRORS;
            if e.value(t.scene(e)?)?.int("flag") & (1 << 4) == 0 { bits |= ADS_ONLY_SELECTED; }
            bits2 = 0;
        }
        Ok(Self { bits, bits2, flags: settings.map_or(0, |s| s.int("flag")),
            search: settings.map_or_else(String::new, |s| s.string("searchstr").to_ascii_lowercase()) })
    }

    pub(super) fn name_matches(&self, name: &str) -> bool {
        if self.search.is_empty() { return true; }
        let name = name.to_ascii_lowercase();
        let hit = if self.flags & 4 != 0 {
            self.search.split(' ').any(|word| !word.is_empty() && name.contains(word))
        } else { name.contains(&self.search) };
        hit != (self.flags & 16 != 0)
    }

    pub(super) fn track_matches(&self, track: ba_blend::Value<'_>) -> bool {
        self.search.is_empty() || self.name_matches(track.string("name"))
            || track.list("strips").any(|s| s.int("flag") & (1 << 30) != 0 || self.name_matches(s.string("name")))
    }

    pub(super) fn curve_matches(&self, e: &NativeEngine, curve: Handle, owner: Handle, view: ba_blend::Value<'_>, edit: bool, visibility: bool) -> Rna<bool> {
        self.slot_curve_matches(e, curve, owner, view, edit, visibility, None)
    }

    pub(super) fn has_search(&self) -> bool { !self.search.is_empty() }

    pub(super) fn slot_curve_matches(&self, e: &NativeEngine, curve: Handle, owner: Handle, view: ba_blend::Value<'_>, edit: bool, visibility: bool, slot: Option<(ba_blend::Value<'_>, &[Handle])>) -> Rna<bool> {
        let r = e.value(curve)?;
        let ad = e.value(owner)?.follow("adt");
        let flags = r.int("flag");
        let group = r.follow("grp").map_or(0, |g| g.int("flag"));
        let local = view.int("local_view_bit");
        if local != 0 && r.int("local_view_bits") & local == 0
            || visibility && (flags & 1 == 0 || group & (1 << 5) != 0 || ad.is_some_and(|a| a.int("flag") & (1 << 16) != 0))
            || edit && (flags & 8 != 0 || group & 4 != 0 || self.bits & ADS_SELECTED_EDIT != 0 && flags & 2 == 0)
        { return Ok(false); }
        if self.bits & ADS_ONLY_ERRORS != 0 && flags & (1 << 10) == 0 {
            let Some(driver) = r.follow("driver") else { return Ok(false); };
            let target_flags = (1 << 4) | if self.bits2 & (1 << 6) != 0 { 1 << 5 } else { 0 };
            if driver.int("flag") & 1 == 0 && !driver.list("variables").any(|var| {
                var.field("targets").is_some_and(|targets| {
                    (0..var.int("num_targets").clamp(0, 8) as usize).any(|i| {
                        targets.at(i).is_some_and(|target| target.int("flag") & target_flags != 0)
                    })
                })
            }) { return Ok(false); }
        }

        if self.search.is_empty() && self.bits & (ADS_ONLY_SELECTED | ADS_INCLUDE_HIDDEN) == ADS_INCLUDE_HIDDEN {
            return Ok(true);
        }
        let path = r.data("rna_path_ptr").or_else(|| r.data("rna_path"))
            .and_then(|b| b.split(|&c| c == 0).next()).and_then(|b| std::str::from_utf8(b).ok()).unwrap_or("");
        if group & (1 << 17) == 0 {
            let owner_value = e.value(owner)?;
            if owner_value.ty() == "Object" && let Some(name) = channel_path_name(path, "pose.bones[")
                && let Some(pose) = owner_value.follow("pose")
                && let Some(bone) = pose.list("chanbase").find(|p| p.string("name") == name)
            {
                if self.bits & ADS_ONLY_SELECTED != 0 && bone.int("flag") & 64 == 0 { return Ok(false); }
                if self.bits & ADS_INCLUDE_HIDDEN == 0 && !e.editor_pose_channel_visible(owner, bone)? {
                    return Ok(false);
                }
            }
            if self.bits & ADS_ONLY_SELECTED != 0 {
                if owner_value.ty() == "bNodeTree" && let Some(name) = channel_path_name(path, "nodes[")
                    && owner_value.list("nodes").any(|node| node.string("name") == name && node.int("flag") & 1 == 0)
                { return Ok(false); }
                if owner_value.ty() == "Scene" && let Some(name) = channel_path_name(path, "strips_all[") {
                    if !owner_value.follow("ed").is_some_and(|ed| sequencer_strip_selected(ed, &name)) {
                        return Ok(false);
                    }
                }
            }
        }
        if self.search.is_empty() { return Ok(true); }
        let index = r.int("array_index");
        let label = if let Some((slot, users)) = slot {
            slot_curve_display_name(e, slot, users, path, index)
        } else {
            e.editor_animation_path(owner, path).map_or_else(
                || if path.is_empty() { "<no path>".into() } else { format!("\"{path}[{index}]\"") },
                |resolved| curve_display_name(e, owner, path, index, resolved),
            )
        };
        Ok(self.name_matches(&label))
    }

    pub(super) fn hides(&self, ty: &str) -> bool {
        let bit = match ty {
            "Key" => 6, "Mesh" => 7, "Object" => 8, "Lattice" => 9, "Camera" => 10, "Material" => 11,
            "Light" => 12, "Curve" => 13, "World" => 14, "Scene" => 15, "ParticleSettings" => 16,
            "MetaBall" => 17, "bArmature" => 18, "bNodeTree" => 19, "Tex" => 20, "Speaker" => 21,
            "FreestyleLineStyle" => 22, "GreasePencil" | "bGPdata" => 24,
            "CacheFile" => return self.bits2 & 2 != 0,
            "MovieClip" => return self.bits2 & 4 != 0,
            "Curves" => return self.bits2 & 8 != 0,
            "PointCloud" => return self.bits2 & 16 != 0,
            "Volume" => return self.bits2 & 32 != 0,
            "LightProbe" => return self.bits2 & 128 != 0,
            _ => return false,
        };
        self.bits & (1 << bit) != 0
    }
}

fn sequencer_strip_selected(editing: ba_blend::Value<'_>, name: &str) -> bool {
    let mut pending = vec![editing.list("seqbase")];
    while let Some(strips) = pending.last_mut() {
        let Some(strip) = strips.next() else { pending.pop(); continue; };
        if strip.string("name").get(2..) == Some(name) { return strip.int("flag") & 1 != 0; }
        if strip.ptr("seqbase.first") != 0 { pending.push(strip.list("seqbase")); }
    }
    false
}

fn channel_path_name(path: &str, prefix: &str) -> Option<String> {
    let (_, tail) = path.split_once(prefix)?;
    serde_json::Deserializer::from_str(tail).into_iter::<String>().next()?.ok()
}

fn slot_curve_display_name(e: &NativeEngine, slot: ba_blend::Value<'_>, users: &[Handle], path: &str, index: i64) -> String {
    if path.is_empty() { return "<no path>".into(); }
    for &owner in users {
        if let Some(resolved) = e.editor_animation_path(owner, path) {
            return curve_display_name(e, owner, path, index, resolved);
        }
    }
    if users.is_empty() && !path.contains(['.', '[']) {
        let code = (slot.int("idtype") as u16).to_le_bytes();
        let ty = super::super::rna::type_name(Kind::from_id_code(&code).sdna());
        if let Some((name, axes)) = super::super::rna::apidata::animation_property_label(&ty, path) {
            return format!("{}{name}", array_label_prefix(axes, index, true));
        }
    }
    format!("\"{path}[{index}]\"")
}

fn array_label_prefix(axes: Option<&str>, index: i64, pad_index: bool) -> String {
    match axes {
        Some(axes) => match usize::try_from(index).ok().and_then(|i| axes.as_bytes().get(i)) {
            Some(axis) => format!("{} ", char::from(*axis)),
            None if pad_index => format!("[{index}] "),
            None => format!("[{index}]"),
        },
        None => String::new(),
    }
}

fn curve_display_name(e: &NativeEngine, owner: Handle, path: &str, index: i64, (record, leaf): (Handle, String)) -> String {
    if path.is_empty() { return "<no path>".into(); }
    let property = path.rsplit('.').next().unwrap_or(path);
    let node = channel_path_name(path, "nodes[").and_then(|name| {
        e.value(owner).ok()?.list("nodes").find(|node| node.string("name") == name)
    });
    let socket = node.and_then(|node| {
        let (section, tail) = path.split_once(".inputs[").map(|(_, tail)| ("inputs", tail))
            .or_else(|| path.split_once(".outputs[").map(|(_, tail)| ("outputs", tail)))?;
        if let Some(name) = serde_json::Deserializer::from_str(tail).into_iter::<String>().next().and_then(Result::ok) {
            node.list(section).find(|s| s.string("identifier") == name || s.string("name") == name)
        } else {
            let index = tail.split_once(']')?.0.parse::<usize>().ok()?;
            node.list(section).nth(index)
        }
    });
    let rna = e.value(record).ok().and_then(|record| {
        let ty = super::super::rna::type_name(record.ty());
        super::super::rna::apidata::animation_property_label(&ty, &leaf)
    });
    let mut label = if let Some((name, _)) = rna { name.to_owned() } else { match property {
        "rotation_euler" => "Euler Rotation".into(),
        "rotation_quaternion" => "Quaternion Rotation".into(),
        "rotation_axis_angle" => "Axis Angle Rotation".into(),
        "lens" => "Focal Length".into(),
        "value" if path.starts_with("key_blocks[") => "Value".into(),
        _ => {
            if let Some(custom) = channel_path_name(property, "[") { custom } else {
                property.split('_').flat_map(|word| {
                    let mut chars = word.chars();
                    chars.next().map(|c| c.to_ascii_uppercase()).into_iter().chain(chars).chain(std::iter::once(' '))
                }).collect::<String>().trim_end().to_owned()
            }
        }
    }};
    if let Some(socket) = socket { label = socket.string("name").to_owned(); }
    let array = match property {
        "location" | "scale" | "rotation_euler" | "delta_location" | "delta_scale" | "delta_rotation_euler" => Some("XYZ"),
        "rotation_quaternion" | "rotation_axis_angle" | "delta_rotation_quaternion" => Some("WXYZ"),
        "color" | "diffuse_color" | "specular_color" => Some("RGBA"),
        "default_value" if socket.is_some_and(|s| s.int("type") == 1) => Some("XYZ"),
        "default_value" if socket.is_some_and(|s| s.int("type") == 2) => Some("RGBA"),
        _ => None,
    };
    let axes = array.or_else(|| rna.and_then(|(_, axes)| axes));
    label.insert_str(0, &array_label_prefix(axes, index, false));
    let bone = channel_path_name(path, "bones[");
    let constraint = channel_path_name(path, "constraints[");
    let node = node.map(|node| {
        let label = node.string("label");
        if label.is_empty() { node.string("name") } else { label }
    });
    let label_owner = match (bone, constraint) {
        (Some(bone), Some(constraint)) => Some(format!("{bone} : {constraint}")),
        (Some(name), None) | (None, Some(name)) => Some(name),
        _ => node.map(str::to_owned).or_else(|| channel_path_name(path, "key_blocks["))
            .or_else(|| channel_path_name(path, "modifiers[")).or_else(|| channel_path_name(path, "strips_all["))
            .or_else(|| (record != owner).then(|| e.value(record).ok()).flatten()
                .and_then(|raw| (!raw.string("name").is_empty()).then(|| raw.string("name").to_owned()))),
    };
    if let Some(name) = label_owner {
        label.push_str(" (");
        label.push_str(&name);
        label.push(')');
    }
    label
}

pub(super) struct AnimationBinding {
    pub(super) owner: Handle,
    pub(super) ad: Handle,
    pub(super) parents: [Option<Handle>; 2],
}

pub(super) fn animation_bindings(
    e: &NativeEngine, t: &Targets, space: Handle, filter: &SheetFilter, channels: bool,
) -> Rna<Vec<AnimationBinding>> {
    let mode = e.value(space)?;
    if mode.ty() == "SpaceAction" && matches!(mode.int("mode"), 0 | 1) {
        let Some(object) = t.active(e) else { return Ok(Vec::new()); };
        let owner = if mode.int("mode") == 1 {
            match e.ptr(object, "data")? {
                Some(data) if e.value(data)?.ptr("key") != 0 => e.ptr(data, "key")?,
                _ => None,
            }
        } else { Some(object) };
        let Some(owner) = owner else { return Ok(Vec::new()); };
        return Ok(e.ptr(owner, "adt")?.map(|ad| AnimationBinding { owner, ad, parents: [None; 2] }).into_iter().collect());
    }
    if mode.ty()=="SpaceAction"&&mode.int("mode")==5 {
        let mut out=Vec::new();
        for owner in e.items(Kind::CacheFile) {
            if let Some(ad)=e.ptr(owner,"adt")? {
                out.push(AnimationBinding{owner,ad,parents:[None;2]});
            }
        }
        return Ok(out);
    }
    let scene = t.scene(e)?;
    let view_layer = t.member("view_layer").map_or_else(|| e.view_layer(), Ok)?;
    if view_layer.owner() != scene.old() {
        return Err(ShimError::value("view layer does not belong to the animation editor's scene"));
    }
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    let mut take = |owner: Handle, parents: [Option<Handle>; 2]| -> Rna<()> {
        let raw = e.value(owner)?;
        if raw.ptr("adt") != 0 && !filter.hides(raw.ty()) && let Some(ad) = e.ptr(owner, "adt")?
            && seen.insert(owner)
        {
            out.push(AnimationBinding { owner, ad, parents });
        }
        Ok(())
    };
    let by_selection = filter.bits & ADS_ONLY_SELECTED != 0;
    if !by_selection {
        for (kind, ty) in [(Kind::CacheFile, "CacheFile"), (Kind::Annotation, "bGPdata"), (Kind::MovieClip, "MovieClip")] {
            if filter.hides(ty) { continue; }
            for id in e.items(kind) { take(id, [None; 2])?; }
        }
    }
    take(scene, [None; 2])?;
    let nodes = !filter.hides("bNodeTree");
    if !filter.hides("World") && let Some(world) = e.ptr(scene, "world")? {
        take(world, [Some(scene), None])?;
        if nodes && let Some(tree) = e.ptr(world, "nodetree")? { take(tree, [Some(scene), Some(world)])?; }
    }
    if nodes && let Some(tree) = e.ptr(scene, "compositing_node_group")? { take(tree, [Some(scene), None])?; }

    for owner in animation_objects(e, t, space, view_layer, filter, channels)? {
        let parent = [Some(owner), None];
        take(owner, [None; 2])?;
        let ob = e.value(owner)?;
        if !filter.hides("Tex") && ob.follow("pd").is_some_and(|pd| pd.ptr("tex") != 0)
            && let Some(field) = e.ptr(owner, "field")?
            && let Some(texture) = e.ptr(field, "texture")?
        { take(texture, parent)?; }
        let data = e.ptr(owner, "data")?;
        if let Some(data) = data && e.value(data)?.ptr("key") != 0 && let Some(key) = e.ptr(data, "key")? {
            take(key, parent)?;
        }
        if nodes && filter.bits & (1 << 23) == 0 {
            for modifier in e.collection_items(owner, "modifiers")? {
                if e.value(modifier)?.ty() == "NodesModifierData" && let Some(tree) = e.ptr(modifier, "node_group")? {
                    take(tree, parent)?;
                }
            }
        }
        if let Some(data) = data {
            if !filter.hides("Material") {
                for mat in e.collection_items(owner, "material_slots")? {
                    take(mat, parent)?;
                    if nodes && let Some(tree) = e.ptr(mat, "nodetree")? { take(tree, [Some(owner), Some(mat)])?; }
                }
            }
            take(data, parent)?;
        }
        if !filter.hides("ParticleSettings") {
            for system in e.collection_items(owner, "particle_systems")? {
                if let Some(settings) = e.ptr(system, "settings")? { take(settings, parent)?; }
            }
        }
    }
    Ok(out)
}

pub(super) fn animation_objects(e: &NativeEngine, t: &Targets, space: Handle, view_layer: Handle, filter: &SheetFilter, channels: bool) -> Rna<Vec<Handle>> {
    let layer = e.value(view_layer)?;
    let mode = e.value(space)?;
    let by_selection = filter.bits & ADS_ONLY_SELECTED != 0;
    let collection = if mode.follow("ads").is_some_and(|s| s.ptr("filter_grp") != 0) {
        e.ptr(space, "ads")?.map(|ads| e.ptr(ads, "filter_grp")).transpose()?.flatten()
    } else if mode.ptr("ads.filter_grp") != 0 {
        e.ptr(space, "ads.filter_grp")?
    } else { None };
    let mut members = HashSet::new();
    if let Some(root) = collection {
        let mut pending = vec![root];
        let mut visited = HashSet::new();
        while let Some(group) = pending.pop() {
            if !visited.insert(group) { continue; }
            let raw = e.value(group)?;
            members.extend(raw.list("gobject").map(|link| link.ptr("ob")));
            pending.extend(e.collection_items(group, "children")?);
        }
    }
    let pose_mode = t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") & 64 != 0));
    let mut bases = layer.list("object_bases");
    let mut objects = e.collection_items(view_layer, "objects")?;
    let sort = channels && filter.flags & ADS_NO_DATABLOCK_SORT == 0;
    objects.retain(|&owner| {
        let Some(base) = bases.find(|base| base.ptr("object") == owner.old()) else { return false; };
        let Ok(ob) = e.value(owner) else { return false; };
        let data = ob.follow("data");
        let pin = [ob.follow("adt"), data.and_then(|v| v.follow("adt"))].into_iter().flatten()
            .any(|ad| ad.int("flag") & (1 << 17) != 0);
        let mode = ob.int("mode");
        let flags = base.int("flag");
        if filter.bits & ADS_INCLUDE_HIDDEN == 0 && (flags & BASE_VIEWPORT != BASE_VIEWPORT
            || ob.int("visibility_flag") & OB_RESTRICT_VIEWPORT != 0) { return false; }
        let pose = if sort { mode & 64 != 0 } else { pose_mode };
        let selected = if pose { mode & 64 != 0 } else { flags & BASE_SELECTED != 0 };
        pin || (!by_selection || selected) && (collection.is_none() || members.contains(&owner.old()))
    });
    if sort {
        objects.sort_by(|&a, &b| {
            let a = e.value(a).map_or("", |v| v.id_name());
            let b = e.value(b).map_or("", |v| v.id_name());
            super::object_weights::natural_cmp(a, b)
        });
    }
    Ok(objects)
}

/// `ANIM_deselect_keys_in_animation_editors`: every Action a visible Graph Editor or Dope Sheet
/// shows loses its key selection.
pub(super) fn deselect_editor_keys(e: &mut NativeEngine, t: &Targets) -> Rna<()> {
    let mut actions = HashSet::new();
    for area in e.editor_window_areas()? {
        let context = Targets { area: Some(area), ..t.clone() };
        let Some((SPACE_GRAPH | SPACE_ACTION, space)) = context.area_space(e) else { continue; };
        for (_, ad) in animation_data(e, &context, space)? {
            if let Some(action) = e.action_binding_get(ad, false)? && e.value(action)?.ptr("id.lib") == 0 {
                actions.insert(action);
            }
        }
    }
    for action in actions {
        let mut curves = Vec::new();
        for bag in e.collection_items(action, "channelbags")? { curves.extend(e.collection_items(bag, "fcurves")?); }
        if curves.is_empty() { curves = e.collection_items(action, "fcurves")?; }
        for curve in curves { e.fcurve_select_keys(curve, Some(false))?; }
    }
    Ok(())
}

pub(super) fn animation_data(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Vec<(Handle, Handle)>> {
    let filter = SheetFilter::new(e, t, space)?;
    Ok(animation_bindings(e, t, space, &filter, false)?.into_iter().map(|b| (b.owner, b.ad)).collect())
}

pub(super) fn channel_space(e: &NativeEngine, t: &Targets) -> Option<(i64, Handle)> {
    t.region?;
    [SPACE_ACTION, SPACE_GRAPH, SPACE_NLA].into_iter().find_map(|ty| editor(e, t, ty).map(|h| (ty, h)))
}

pub(super) fn channels_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    channel_space(e, t).is_some()
}

pub(super) fn channels_selection(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    channel_space(e, t).is_some_and(|(ty, _)| ty != SPACE_NLA || nla_editable(e, t, mode))
}

pub(super) fn grouping_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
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
    if DELETE { return super::anim_channels::delete_channel_rows(e, t, space, ty); }
    let curves = editor_curve_channels(e, t, space, ty, false, false)?;
    e.transaction(|e| {
        for curve in curves {
            if !super::anim_channels::curve_channel_selected(e, ty, curve)? { continue; }
            e.action_editor_ungroup_curve(curve)?;
        }
        Ok(FINISHED)
    })
}

fn select_channels(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = choice(kw, "action", "TOGGLE", SELECT_ACTIONS)?;
    let (ty, space) = channel_space(e, t).ok_or_else(|| ShimError::missing("expected an animation channels region"))?;
    super::anim_channels::select_channel_rows(e, t, space, ty, action)?;
    Ok(FINISHED)
}

pub(super) fn clipboard_curves<const GRAPH: bool>(
    e: &NativeEngine, t: &Targets, paste: bool,
) -> Rna<(Handle, Vec<Handle>, bool)> {
    let ty = if GRAPH { SPACE_GRAPH } else { SPACE_ACTION };
    let space = editor(e, t, ty).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let mut curves = editor_curve_channels(e, t, space, ty, paste, GRAPH && !paste)?;
    let mut selection = false;
    if GRAPH || paste {
        // Blender filters the Action editor with `ANIMFILTER_LIST_VISIBLE`, where a
        // collapsed group decides for its curves; the Graph Editor reads each curve.
        let selected = curves.iter().map(|&curve| if GRAPH {
            Ok(e.value(curve)?.int("flag") & 2 != 0)
        } else {
            super::anim_channels::curve_channel_selected(e, ty, curve)
        }).collect::<Rna<Vec<bool>>>()?;
        selection = selected.contains(&true);
        if selection {
            let mut selected = selected.into_iter();
            curves.retain(|_| selected.next() == Some(true));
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

pub(super) fn insert_key_by_name(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = kw.get("type").map_or(Ok(""), |value| value.as_str()
        .ok_or_else(|| ShimError::value(format!("type={value}: expected a keying set name"))))?;
    let scene = t.scene(e)?;
    if name.is_empty() || name == "DEFAULT" { return Err(ShimError::value(format!("type={name:?}: keying set not found"))); }
    deselect_editor_keys(e, t)?;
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

pub(super) fn animdata_fcurves(e: &NativeEngine, ad: Handle, action: Handle) -> Rna<Vec<Handle>> {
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

pub(super) fn editor_curves(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, edit: bool) -> Rna<Vec<Handle>> {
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

pub(super) fn nla_control_curves(e: &NativeEngine, ad: Handle, view: ba_blend::Value<'_>, filter: &SheetFilter, edit: bool, only_visible: bool) -> Rna<Vec<(Handle, Handle)>> {
    let mut curves = Vec::new();
    let data = e.value(ad)?;
    if data.ptr("nla_tracks.first") == 0 { return Ok(curves); }
    for track in e.collection_items(ad, "nla_tracks")? {
        for strip in e.collection_items(track, "strips")? {
            if e.value(strip)?.ptr("fcurves.first") == 0 { continue; }
            for curve in e.collection_items(strip, "fcurves")? {
                if filter.curve_matches(e, curve, strip, view, edit, only_visible)? {
                    curves.push((strip, curve));
                }
            }
        }
    }
    Ok(curves)
}

pub(super) fn editor_curve_channels(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, edit: bool, only_visible: bool) -> Rna<Vec<Handle>> {
    let view = e.value(space)?;
    let action_mode = ty == SPACE_ACTION && matches!(view.int("mode"), 0 | 1);
    if ty == SPACE_ACTION && !matches!(view.int("mode"), 0 | 1 | 3 | 6) {
        return Ok(Vec::new());
    }
    let filter = SheetFilter::new(e, t, space)?;
    let drivers = filter.bits & ADS_ONLY_DRIVERS != 0;
    let mut out = Vec::new();
    let mut seen = HashSet::new();
    for AnimationBinding { owner, ad, parents, .. } in animation_bindings(e, t, space, &filter, false)? {
        let id = e.value(owner)?;
        if edit && id.ptr("id.lib") != 0 { continue; }
        if only_visible && parents[0].is_some_and(|p| {
            e.value(p).is_ok_and(|v| v.follow("adt").is_some_and(|a| a.int("flag") & (1 << 16) != 0))
        }) { continue; }
        if !drivers && !action_mode && !(ty == SPACE_ACTION && view.int("mode") == 1) {
            for (_, curve) in nla_control_curves(e, ad, view, &filter, edit, only_visible)? {
                if seen.insert(curve) { out.push(curve); }
            }
        }
        let curves = if drivers { e.collection_items(ad, "drivers")? }
            else {
                let Some(action) = e.action_binding_get(ad, false)? else { continue; };
                let raw = e.value(action)?;
                if edit && (raw.ptr("id.lib") != 0 || raw.ptr("id.override_library") != 0) { continue; }
                if action_mode && view.int("mode") == 0 && raw.int("layer_array_num") != 0 {
                    let users = if filter.has_search() { e.editor_action_slot_users(action)? } else { HashMap::new() };
                    let active = e.value(ad)?.int("slot_handle");
                    let slots: HashMap<_, _> = e.collection_items(action, "slots")?.into_iter()
                        .filter_map(|slot| e.value(slot).ok().map(|s| (s.int("handle"), s))).collect();
                    for bag in e.collection_items(action, "channelbags")? {
                        let slot_id = e.value(bag)?.int("slot_handle");
                        if filter.bits & ADS_ONLY_ACTIVE_SLOT != 0 && active != slot_id { continue; }
                        let Some(&slot) = slots.get(&slot_id) else { continue; };
                        let users = users.get(&slot_id).map(Vec::as_slice).unwrap_or_default();
                        for curve in e.collection_items(bag, "fcurves")? {
                            if filter.slot_curve_matches(e, curve, owner, view, edit, only_visible, Some((slot, users)))?
                                && seen.insert(curve)
                            { out.push(curve); }
                        }
                    }
                    continue;
                }
                animdata_fcurves(e, ad, action)?
            };
        for curve in curves {
            if filter.curve_matches(e, curve, owner, view, edit, only_visible)? && seen.insert(curve) {
                out.push(curve);
            }
        }
    }
    Ok(out)
}

pub(super) fn action_or_graph(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    action_area(e,t,mode) || graph_editable(e,t,mode)
}

fn select_key_type(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kinds = ["KEYFRAME","EXTREME","BREAKDOWN","JITTER","MOVING_HOLD","GENERATED"];
    let kind = choice(kw,"type",kinds[0],&kinds)?;
    let ty = kinds.iter().position(|k| *k == kind).unwrap() as u8;
    let extend = operator_bool(kw,"extend",true)?;
    let (kind,space) = [SPACE_ACTION,SPACE_GRAPH].into_iter().find_map(|k| editor(e,t,k).map(|s| (k,s)))
        .ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    if kind == SPACE_ACTION {
        for layer in discrete::layers(e, t, space, true)? {
            if e.value(layer)?.ty() == "MaskLayer" { continue; }
            e.editor_discrete_select(layer, |_, _, kind| if kind == ty { Some(true) } else { (!extend).then_some(false) })?;
        }
    }
    for curve in editor_curves(e,t,space,kind,true)? {
        e.editor_select_keys_by(curve,|_,_,k,_| if k == ty { Some(true) } else { (!extend).then_some(false) })?;
    }
    Ok(FINISHED)
}

fn select_side<const SPACE:i64>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(kw,"mode","CHECK",&["CHECK","LEFT","RIGHT"])?;
    let extend = operator_bool(kw,"extend",false)?;
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as f32;
    let space = editor(e,t,SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let side = if side == "CHECK" && t.invoked() {
        let Some(event) = t.member_value("event").and_then(|v| v.get("mouse_region_x")).and_then(Value::as_f64) else { return Ok(CANCELLED); };
        let Some(region) = t.region else { return Ok(CANCELLED); };
        if view_axis(e.value(region)?, true)?.view(event as f32) < frame { "LEFT" } else { "RIGHT" }
    } else if side == "CHECK" { return Ok(CANCELLED); } else { side };
    if SPACE == SPACE_ACTION {
        for layer in discrete::layers(e, t, space, false)? {
            e.editor_discrete_select(layer, |f, selected, _| {
                let f = f as f32;
                if if side == "LEFT" { f <= frame + 0.1 } else { f >= frame - 0.1 } { Some(!extend || !selected) }
                else { (!extend).then_some(false) }
            })?;
        }
    }
    let times = curve_times(e, t, space)?;
    for curve in editor_curve_channels(e,t,space,SPACE,false,SPACE == SPACE_GRAPH)? {
        let time = times.get(curve);
        e.editor_select_keys_by(curve,|i,f,_,selected| {
            let f = time.scene(f);
            if if side == "LEFT" {f <= frame + 0.1} else {f >= frame - 0.1} {
                Some(!extend || !selected[i])
            } else { (!extend).then_some(false) }
        })?;
    }
    Ok(FINISHED)
}

fn expand_selection<const SPACE:i64,const LINKED:bool>(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = editor(e,t,SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    if SPACE == SPACE_ACTION && LINKED {
        for layer in discrete::layers(e, t, space, false)? {
            let mut selected = false;
            discrete::for_frames(e.value(layer)?, |_, on, _| selected |= on);
            if selected { e.editor_discrete_select(layer, |_, _, _| Some(true))?; }
        }
    }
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
        if matches!(ty,"CONSTANT"|"LINEAR") { e.fcurve_editor_set_extrapolation(curve, ty == "LINEAR")?; }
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
    let layers = if SPACE == SPACE_ACTION && KIND >= 2 { discrete::layers(e, t, space, true)? } else { Vec::new() };
    e.transaction(|e| {
        if !layers.is_empty() {
            let kind = ["KEYFRAME", "BREAKDOWN", "EXTREME", "JITTER", "MOVING_HOLD", "GENERATED"]
                .iter().position(|&k| k == value).unwrap() as u8;
            for layer in layers { e.editor_discrete_key_type(layer, kind)?; }
        }
        for curve in curves { e.fcurve_set_selected_enum(curve, path, value)?; }
        Ok(FINISHED)
    })
}

fn edit_keys<const SPACE: i64, const DUPLICATE: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    if !DUPLICATE { operator_bool(kw, "confirm", true)?; }
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let curves = editor_curves(e, t, space, SPACE, true)?;
    let layers = if SPACE == SPACE_ACTION { discrete::layers(e, t, space, true)? } else { Vec::new() };
    e.transaction(|e| {
        let mut changed = false;
        for layer in layers {
            changed |= if DUPLICATE { e.editor_discrete_duplicate(layer, None)? } else { e.editor_discrete_delete(layer)? };
        }
        changed |= e.fcurves_edit_selected(&curves, DUPLICATE)?;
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

fn curve_owner(
    e: &NativeEngine, curve: Handle, owners: &[(Handle, Handle)],
) -> Rna<Option<Handle>> {
    for &(owner, ad) in owners {
        if owner.old() == curve.owner() {
            return Ok(Some(owner));
        }
        if e.ptr(ad, "action")?.is_some_and(|action| action.old() == curve.owner())
            && e.pose_action_curves(owner)?.contains(&curve)
        {
            return Ok(Some(owner));
        }
    }
    Ok(None)
}

fn curve_default(
    e: &NativeEngine, curve: Handle, owner: Handle, float_only: bool,
) -> Rna<Option<f32>> {
    let raw = e.value(curve)?;
    let path = raw.string(if raw.field("rna_path_ptr").is_some() { "rna_path_ptr" } else { "rna_path" });
    let Ok((target, property)) = e.resolve_record(owner, path) else { return Ok(None); };
    let index = raw.int("array_index").max(0) as usize;
    let current = e.get_json(target, &property).ok();
    let kind = current.as_ref().map(|v| v.get(index).unwrap_or(v));
    if float_only && !kind.is_some_and(Value::is_f64) { return Ok(Some(0.)); }
    if kind.is_none_or(|v| !v.is_number() && !v.is_boolean()) { return Ok(Some(0.)); }
    let ty = super::super::rna::type_name(e.value(target)?.ty());
    Ok(Some(super::super::rna::apidata::numeric_property_default(&ty, &property, index).unwrap_or(0.)))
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
                Some(match curve_owner(e, curve, &owners)? {
                    Some(owner) => curve_default(e, curve, owner, true)?.unwrap_or(0.),
                    None => 0.,
                })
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
    let times = curve_times(e, t, space)?;
    let view = e.value(space)?;
    let scene_handle = t.scene(e)?;
    let scene = e.value(scene_handle)?;
    let fps = scene.int("r.frs_sec") as f32 / scene.float("r.frs_sec_base");
    let frame = if SPACE == SPACE_GRAPH && view.int("mode") == 1 { view.float("cursorTime") } else { scene.int("r.cfra") as f32 };
    let value = (mode == "VALUE").then(|| view.float("cursorVal"));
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
        if SPACE == SPACE_ACTION {
            for layer in discrete::layers(e, t, space, true)? {
                let kind = e.value(layer)?.ty();
                let mask = kind == "MaskLayer" || kind == "bGPDlayer";
                e.editor_discrete_retime(layer, |frame| {
                    let dest = time(frame as f32);
                    if mask { dest as i32 } else { (dest + 0.5).floor() as i32 }
                })?;
            }
        }
        for curve in curves {
            let map = times.get(curve);
            let value = if let Some(cursor) = value {
                let (scale, offset) = graph_value_coordinates(e, space, curve, scene_handle)?;
                Some(cursor / scale - offset)
            } else { None };
            e.fcurve_snap_selected(curve, mode == "HORIZONTAL", value, |x| map.action(time(map.scene(x))))?;
        }
        Ok(FINISHED)
    })
}

#[derive(Default)]
pub(super) struct CurveTimes(HashMap<Handle, NlaEditTime>);

impl CurveTimes {
    pub(super) fn get(&self, curve: Handle) -> NlaEditTime { self.0.get(&curve).copied().unwrap_or_default() }
}

pub(super) fn curve_times(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<CurveTimes> {
    let view = e.value(space)?;
    if view.ty() == "SpaceIpo" && view.int("mode") == 1 { return Ok(CurveTimes::default()); }
    let bindings = animation_data(e, t, space)?;
    if !bindings.iter().any(|&(_, ad)| e.value(ad).is_ok_and(|v| v.int("flag") & 12 == 4)) {
        return Ok(CurveTimes::default());
    }
    let mut times = HashMap::new();
    let mut seen = HashSet::new();
    for (_, ad) in bindings {
        let Some(action) = e.action_binding_get(ad, false)? else { continue; };
        let mapping = e.nla_edit_time(ad)?;
        for curve in animdata_fcurves(e, ad, action)? {
            if seen.insert(curve) && let Some(mapping) = mapping { times.insert(curve, mapping); }
        }
    }
    Ok(CurveTimes(times))
}

fn mirror_keys<const SPACE: i64>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let kinds: &[&str] = if SPACE == SPACE_GRAPH {
        &["CFRA", "MARKER", "YAXIS", "VALUE", "XAXIS"]
    } else { &["CFRA", "YAXIS", "XAXIS", "MARKER"] };
    let mode = choice(kw, "type", "CFRA", kinds)?;
    let space = editor(e, t, SPACE).ok_or_else(|| ShimError::missing("expected an animation editor"))?;
    let times = curve_times(e, t, space)?;
    let scene = e.value(t.scene(e)?)?;
    let view = e.value(space)?;
    let (time, pivot) = match mode {
        "MARKER" => {
            let Some(marker) = scene.list("markers").find(|m| m.int("flag") & 1 != 0) else { return Ok(FINISHED); };
            (true, marker.int("frame") as f32)
        }
        "YAXIS" => (true, 0.),
        "XAXIS" => (false, 0.),
        "VALUE" => (false, view.float("cursorVal")),
        _ if SPACE == SPACE_GRAPH && view.int("mode") == 1 => (true, view.float("cursorTime")),
        _ => (true, scene.int("r.cfra") as f32),
    };
    let curves = editor_curves(e, t, space, SPACE, true)?;
    e.transaction(|e| {
        if SPACE == SPACE_ACTION {
            for layer in discrete::layers(e, t, space, true)? {
                let kind = e.value(layer)?.ty();
                if kind == "MaskLayer" || kind == "bGPDlayer" && mode == "XAXIS" { continue; }
                let pivot = i64::from(pivot as i32);
                e.editor_discrete_retime(layer, |frame| {
                    (2 * pivot - i64::from(frame)).clamp(i64::from(i32::MIN), i64::from(i32::MAX)) as i32
                })?;
            }
        }
        for curve in curves {
            let pivot = if time { times.get(curve).action(pivot) }
                else if mode == "VALUE" {
                    let (scale, offset) = graph_value_coordinates(e, space, curve, t.scene(e)?)?;
                    (pivot - offset) / scale
                } else { pivot };
            e.fcurve_mirror_selected(curve, time, pivot)?;
        }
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
    let times = curve_times(e, t, space)?;
    let scene = t.scene(e)?;
    let view = e.value(space)?;
    let drivers = SPACE == SPACE_GRAPH && view.int("mode") == 1;
    let frame = if drivers { view.float("cursorTime") } else { e.value(scene)?.int("r.cfra") as f32 };
    let cursor = mode.starts_with("CURSOR_").then(|| view.float("cursorVal"));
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
        if SPACE == SPACE_ACTION && mode != "GROUP" {
            let hold = e.value(scene)?.follow("toolsettings").is_some_and(|v| v.int("gpencil_flags") & 2 != 0);
            for layer in discrete::layers(e, t, space, true)? {
                let raw = e.value(layer)?;
                let picked = if raw.ty() == "bGPDlayer" { raw.int("flag") & 32 != 0 } else { raw.int("base.flag") & 4 != 0 };
                if mode == "ALL" || picked { e.editor_discrete_insert(layer, frame as i32, hold)?; }
            }
        }
        for curve in all_channels { e.fcurve_select_keys(curve, Some(false))?; }
        for curve in editable {
            if !selected(e.value(curve)?) { continue; }
            let frame = times.get(curve).action(frame);
            let value = if let Some(cursor) = cursor {
                let (scale, offset) = graph_value_coordinates(e, space, curve, scene)?;
                cursor / scale - offset
            } else { e.fcurve_evaluate(curve, frame)? };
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
    let times = curve_times(e, t, space)?;
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    let Some(curve) = curves.iter().copied().find(|&c| e.value(c).is_ok_and(|v| v.int("flag") & 4 != 0)) else {
        return Ok(CANCELLED);
    };
    if !editor_curves(e, t, space, SPACE_GRAPH, true)?.contains(&curve) { return Ok(CANCELLED); }
    let scene = t.scene(e)?;
    let (scale, offset) = graph_value_coordinates(e, space, curve, scene)?;
    let key_type = scene_key_type(e, scene)?;
    e.transaction(|e| {
        if !extend { for curve in curves { e.fcurve_select_keys(curve, Some(false))?; } }
        e.fcurve_editor_insert(curve, times.get(curve).action(frame), value / scale - offset, key_type)?;
        Ok(FINISHED)
    })
}

fn graph_keyframe_jump(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let next = operator_bool(kw, "next", true)?;
    let space = editor(e, t, SPACE_GRAPH).ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let times = curve_times(e, t, space)?;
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
        let map = times.get(curve);
        for key in values.array("bezt").take(values.int("totvert").max(0) as usize) {
            let key = map.scene(key.floats::<9>("vec")[3]);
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
    let times = curve_times(e, t, space)?;
    let scene = e.value(t.scene(e)?)?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    let layers = discrete::layers(e, t, space, false)?;
    let mut frames = Vec::new();
    if mode == "CFRA" {
        frames.push(scene.int("r.cfra") as f32);
    } else if mode == "KEYS" {
        for &layer in &layers {
            discrete::for_frames(e.value(layer)?, |frame, selected, _| {
                if selected { frames.push(frame as f32); }
            });
        }
        for &curve in &curves {
            let r = e.value(curve)?;
            frames.extend(r.array("bezt").take(r.int("totvert").max(0) as usize).filter_map(|v| {
                (v.int("f2") & 1 != 0).then(|| times.get(curve).scene(v.floats::<9>("vec")[3]))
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
        for layer in layers { e.editor_discrete_select(layer, |frame, _, _| matched(frame as f32).then_some(true))?; }
        for curve in curves { e.fcurve_select_columns(curve, |x| matched(times.get(curve).scene(x)))?; }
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
            if let Some(owner) = curve_owner(e, curve, &owners)?
                && let Some(value) = curve_default(e, curve, owner, false)?
            {
                e.fcurve_adjust_segments(curve,KeySegmentEdit::BlendToDefault { factor,value })?;
            }
        }
        Ok(FINISHED)
    })
}

fn graph_modifier<const ADD:bool>(e: &mut NativeEngine, kw: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = if ADD { "ALL" } else { choice(kw,"mode","ALL",&["ALL","FIRST","TYPE"])? };
    let active = ADD && operator_bool(kw,"only_active",false)?;
    let type_ = if ADD && !kw.contains_key("type") { "NULL" } else {
        choice(kw, "type", "GENERATOR",
            &["GENERATOR", "FNGENERATOR", "ENVELOPE", "CYCLES", "NOISE", "LIMITS", "STEPPED", "SMOOTH"])?
    };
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
    let (ty, space) = t.area_space(e).filter(|&(ty, _)| matches!(ty, SPACE_GRAPH | SPACE_ACTION))
        .ok_or_else(|| ShimError::missing("expected a Graph Editor"))?;
    let mut groups: Vec<(u64,String,[Option<Handle>;3])> = Vec::new();
    for curve in editor_curve_channels(e,t,space,ty,true,true)? {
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
    let times = curve_times(e, t, space)?;
    let flags = e.value(space)?.int("flag");
    let scene = t.scene(e)?;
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
            let (scale, offset) = graph_value_coordinates(e, space, curve, scene)?;
            let time = times.get(curve);
            let hit = |[tx, vy]: [f32; 2]| {
                let tx = time.scene(tx);
                let vy = (vy + offset) * scale;
                if let Some(which) = axis {
                    return if which == 0 { x[0] < tx && tx < x[1] } else { y[0] < vy && vy < y[1] };
                }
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
                let (scale, offset) = graph_value_coordinates(e, space, curve, scene)?;
                if e.fcurve_passes_value_range(curve, times.get(curve).action_range(x), y.map(|v| v / scale - offset))? {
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
            if e.value(curve)?.int("flag") & 2 == 0 { continue; }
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

pub(super) fn number(kw: &Map<String, Value>, key: &str, fallback: f32) -> Rna<f32> {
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
    e.editor_scene_frame(scene, frame.clamp(-1_048_574, 1_048_574), subframe)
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
    let scene = t.scene(e)?;
    let times = curve_times(e, t, space)?;
    let mut sum = [0.; 2];
    let mut count = 0;
    for curve in editor_curves(e, t, space, SPACE_GRAPH, false)? {
        let r = e.value(curve)?;
        let time = times.get(curve);
        let (scale, offset) = graph_value_coordinates(e, space, curve, scene)?;
        for k in r.array("bezt").take(r.int("totvert").max(0) as usize) {
            if k.int("f2") & 1 == 0 { continue; }
            let vec = k.floats::<9>("vec");
            sum[0] += time.scene(vec[3]);
            sum[1] += (vec[4] + offset) * scale;
            count += 1;
        }
    }
    if count == 0 { return Ok(FINISHED); }
    let drivers = e.value(space)?.int("mode") == 1;
    let frame = sum[0] / count as f32;
    let value = sum[1] / count as f32;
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
            e.fcurve_convert(curve, start, end.saturating_add(1), true)?;
        }
        Ok(FINISHED)
    })
}

fn change_frame_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, space)| match ty {
        SPACE_ACTION | SPACE_NLA | 20 => true,
        SPACE_GRAPH => e.value(space).is_ok_and(|v| v.int("mode") != 1),
        8 => t.region.and_then(|r| e.value(r).ok()).is_some_and(|v| matches!(v.int("regiontype"), 0 | 16)),
        _ => false,
    })
}

fn change_frame(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    // These options only affect the modal path in Blender.
    for key in ["snap", "seq_solo_preview", "pass_through_on_strip_handles"] {
        operator_bool(kw, key, false)?;
    }
    let frame = number(kw, "frame", 0.)?.clamp(-1_048_574., 1_048_574.);
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let (whole, fraction) = if e.value(scene)?.int("r.flag") & 8 != 0 {
        (frame.trunc() as i32, frame.fract())
    } else { (round_frame(frame), 0.) };
    write_frame(e, scene, whole, fraction)?;
    Ok(FINISHED)
}

pub(super) fn action_non_curve_frames(e: &NativeEngine, t: &Targets, space: Handle, list_visible: bool, selected: bool, mut add: impl FnMut(f32)) -> Rna<()> {
    let filter = SheetFilter::new(e, t, space)?;
    let mut seen = HashSet::new();
    for row in discrete::channels(e, t, space, &filter, list_visible, 0)? {
        if seen.insert(row.handle) {
            discrete::for_frames(e.value(row.handle)?, |frame, is_selected, _| {
                if !selected || is_selected { add(frame as f32); }
            });
        }
    }
    Ok(())
}

fn selected_frames(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, range: bool) -> Rna<Option<(f32, f32, f32)>> {
    let times = curve_times(e, t, space)?;
    let mut first = f32::INFINITY;
    let mut last = f32::NEG_INFINITY;
    let mut sum = 0.;
    let mut count = 0;
    if ty == SPACE_ACTION {
        action_non_curve_frames(e, t, space, !range, true, |frame| {
            first = first.min(frame);
            last = last.max(frame);
            sum += frame;
            count += 1;
        })?;
    }
    let curves = if ty == SPACE_ACTION && matches!(e.value(space)?.int("mode"), 2 | 4) {
        Vec::new()
    } else { editor_curves(e, t, space, ty, false)? };
    for curve in curves {
        let record = e.value(curve)?;
        let total = record.int("totvert").max(0) as usize;
        let time = times.get(curve);
        if range && record.ptr("bezt") == 0 {
            for point in record.array("fpt").take(total) {
                let frame = time.scene(point.floats::<2>("vec")[0]);
                first = first.min(frame);
                last = last.max(frame);
                count += 1;
            }
        }
        for key in record.array("bezt").take(total) {
            if key.int("f2") & 1 != 0 || range && (key.int("f1") | key.int("f3")) & 1 != 0 {
                let frame = time.scene(key.floats::<9>("vec")[3]);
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
    if e.value(space)?.int("mode") == 4 { return Ok(CANCELLED); }
    if let Some((_, _, average)) = selected_frames(e, t, space, SPACE_ACTION, false)? {
        write_frame(e, t.scene(e)?, round_frame(average), 0.)?;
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

pub(super) fn nla_data(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, Handle)>> {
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
    super::anim_channels::nla_action_row(e, t, space, index)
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

pub(super) fn nla_strips(e: &NativeEngine, t: &Targets, editable: bool) -> Rna<Vec<Handle>> {
    let space = editor(e, t, SPACE_NLA).ok_or_else(|| ShimError::missing("expected an NLA Editor"))?;
    let filter = SheetFilter::new(e, t, space)?;
    let mut out = Vec::new();
    for (owner, ad) in nla_data(e, t)? {
        let id = e.value(owner)?;
        if editable && id.ptr("id.lib") != 0 { continue; }
        let override_id = id.ptr("id.override_library") != 0;
        for track in e.collection_items(ad, "nla_tracks")? {
            let raw = e.value(track)?;
            let flags = raw.int("flag");
            if !filter.track_matches(raw) || editable && (flags & TRACK_PROTECTED != 0 || override_id && flags & TRACK_LOCAL_OVERRIDE == 0) {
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
    let layers = discrete::layers(e, t, space, false)?;
    let mut any = false;
    if command == "TOGGLE" {
        for &layer in &layers { discrete::for_frames(e.value(layer)?, |_, selected, _| any |= selected); }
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
        for layer in layers { e.editor_discrete_select(layer, |_, old, _| Some(selection.unwrap_or(!old)))?; }
        for curve in curves { e.fcurve_select_keys(curve, selection)?; }
        Ok(FINISHED)
    })
}

fn nla_track_editable(e: &NativeEngine, track: Handle, override_id: bool) -> Rna<bool> {
    let flags = e.value(track)?.int("flag");
    Ok(flags & TRACK_PROTECTED == 0 && (!override_id || flags & TRACK_LOCAL_OVERRIDE != 0))
}

pub(super) fn nla_edit_tracks(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, Handle)>> {
    let space = editor(e, t, SPACE_NLA).ok_or_else(|| ShimError::missing("expected an NLA Editor"))?;
    let filter = SheetFilter::new(e, t, space)?;
    let mut out = Vec::new();
    for (owner, ad) in nla_data(e, t)? {
        let id = e.value(owner)?;
        if id.ptr("id.lib") != 0 { continue; }
        let override_id = id.ptr("id.override_library") != 0;
        for track in e.collection_items(ad, "nla_tracks")? {
            if filter.track_matches(e.value(track)?) && nla_track_editable(e, track, override_id)? { out.push((ad, track)); }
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
        for key in args.keys() {
            if key != "linked" {
                return Err(ShimError::rna_type(format!("NLA_OT_duplicate: unrecognized keyword {key:?}")));
            }
        }
        linked = operator_bool(args, "linked", LINKED)?;
    }
    let translation = properties("TRANSFORM_OT_translate")?;
    let op = super::transform::OPS.iter().find(|op| op.id == "transform.translate").unwrap();
    if let Some(args) = translation {
        for key in args.keys() {
            if !op.keys.contains(&key.as_str()) {
                return Err(ShimError::rna_type(format!("TRANSFORM_OT_translate: unrecognized keyword {key:?}")));
            }
        }
    }
    let tracks = nla_edit_tracks(e, t)?;
    e.transaction(|e| {
        let mut duplicated = false;
        for (ad, track) in tracks.into_iter().rev() {
            for strip in e.collection_items(track, "strips")? {
                if e.value(strip)?.int("flag") & STRIP_SELECTED != 0 {
                    e.nla_strip_duplicate_at(ad, track, strip, linked)?;
                    duplicated = true;
                }
            }
        }
        if !duplicated { return Ok(CANCELLED); }
        if let Some(args) = translation {
            (op.run)(e, args, t, &mut Vec::new())?;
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
                    e.nla_track_new(ad, None)?;
                    added = true;
                }
                continue;
            }
            for track in tracks {
                if e.value(track)?.int("flag") & TRACK_SELECTED == 0 { continue; }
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

pub(super) fn area_active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some()
}

pub(super) fn animation_region(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| matches!(ty, 8 | SPACE_GRAPH | SPACE_ACTION | SPACE_NLA))
        && t.region.and_then(|r| e.value(r).ok()).is_some_and(|r| r.int("regiontype") == 0)
}

pub(super) fn action_region(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    action_area(e, t, mode) && animation_region(e, t, mode)
}

pub(super) fn nla_window(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    nla_area(e, t, mode) && animation_region(e, t, mode)
}

pub(super) fn nla_strip_in_range(start: f32, end: f32, min: f32, max: f32) -> bool {
    let strip_width = end - start;
    let range_width = (max - min).abs();
    if strip_width.abs() <= f32::EPSILON || range_width <= f32::EPSILON { return false; }
    // `IN_RANGE` excludes both bounds.
    let inside = |x: f32, a: f32, b: f32| a < x && x < b;
    if strip_width < range_width { inside(start, min, max) || inside(end, min, max) }
    else if strip_width > range_width { inside(min, start, end) || inside(max, start, end) }
    else { true }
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
    let y = (bottom + 2.)..=(top - 2.);
    let x = (x_axis.view(left), x_axis.view(right));
    if SPACE == SPACE_NLA {
        let space = editor(e, t, SPACE_NLA).ok_or_else(|| ShimError::missing("expected an NLA Editor"))?;
        let rows = super::anim_channels::nla_track_rows(e, t, space)?;
        let clear = if mode == "SET" { nla_strips(e, t, false)? } else { Vec::new() };
        let start = -23. * (y_axis.view(1.) - y_axis.view(0.)) - 2.;
        let step = if e.value(space)?.int("flag") & 32 == 0 { 26. } else { 18. };
        return e.transaction(|e| {
            for strip in clear { e.editor_animation_set_bits(strip, "flag", 3, false)?; }
            for (track, row) in rows {
                let high = y_axis.pixel(start - row as f32 * step);
                let low = y_axis.pixel(start - row as f32 * step - (step - 2.));
                let row_hit = use_axis == Some(true) || !y.is_empty() && low <= *y.end() && high >= *y.start();
                if !row_hit { continue; }
                for strip in e.collection_items(track, "strips")? {
                    let s = e.value(strip)?;
                    let start = s.float("start");
                    let end = s.float("end");
                    if use_axis == Some(false) || nla_strip_in_range(start, end, x.0, x.1) {
                        e.set_bool(strip, "select", mode != "SUB")?;
                        e.set_bool(strip, "active", false)?;
                    }
                }
            }
            Ok(FINISHED)
        });
    }
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    let times = curve_times(e, t, space)?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    let mut vertical = HashSet::new();
    if use_axis != Some(true) && !y.is_empty() {
        let height = (y_axis.pixel(18.) - y_axis.pixel(0.)).abs() * 0.5;
        for (curve, py) in super::anim_channels::action_key_rows(e, t, space, &curves, &y_axis)? {
            if py + height >= *y.start() && py - height <= *y.end() { vertical.insert(curve); }
        }
    }
    e.transaction(|e| {
        let height = (y_axis.pixel(18.) - y_axis.pixel(0.)).abs() * 0.5;
        discrete::region_select(e, t, space, &y_axis, mode, |frame, py| {
            (use_axis == Some(true) || !y.is_empty() && py + height >= *y.start() && py - height <= *y.end())
                && (use_axis == Some(false) || x.0 < frame as f32 && (frame as f32) < x.1)
        })?;
        for curve in curves {
            if mode == "SET" { e.fcurve_select_keys(curve, Some(false))?; }
            if use_axis == Some(true) || vertical.contains(&curve) {
                e.fcurve_select_key_parts(curve, mode != "SUB", false, false, |[frame, _]| {
                    let frame = times.get(curve).scene(frame);
                    use_axis == Some(false) || x.0 < frame && frame < x.1
                })?;
            }
        }
        Ok(FINISHED)
    })
}

fn action_select_circle(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = choice(kw, "mode", "SET", &["SET", "ADD", "SUB"])?;
    let center = [pixel(kw, "x", 0)? as f32, pixel(kw, "y", 0)? as f32];
    let radius = pixel(kw, "radius", 25)?.max(1) as f32;
    operator_bool(kw, "wait_for_input", true)?;
    let space = editor(e, t, SPACE_ACTION).ok_or_else(|| ShimError::missing("expected a Dope Sheet"))?;
    let raw = e.value(t.region.ok_or_else(|| ShimError::missing("expected an animation region"))?)?;
    let x = view_axis(raw, true)?;
    let y = view_axis(raw, false)?;
    let times = curve_times(e, t, space)?;
    let curves = editor_curves(e, t, space, SPACE_ACTION, false)?;
    let mut min_distance = HashMap::<Handle, f32>::new();
    for (curve, py) in super::anim_channels::action_key_rows(e, t, space, &curves, &y)? {
        let dy = (center[1] - py).abs();
        if dy < radius {
            min_distance.entry(curve).and_modify(|old| *old = old.min(dy)).or_insert(dy);
        }
    }
    e.transaction(|e| {
        discrete::region_select(e, t, space, &y, mode, |frame, py| {
            let dx = center[0] - x.pixel(frame as f32);
            let dy = center[1] - py;
            dx * dx + dy * dy < radius * radius
        })?;
        for curve in curves {
            if mode == "SET" { e.fcurve_select_keys(curve, Some(false))?; }
            if let Some(&dy) = min_distance.get(&curve) {
                let max_dx = (radius * radius - dy * dy).sqrt();
                let time = times.get(curve);
                e.fcurve_select_key_parts(curve, mode != "SUB", false, false,
                    |[frame, _]| (center[0] - x.pixel(time.scene(frame))).abs() < max_dx)?;
            }
        }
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

pub(super) fn clear_or_delete_object_keys<const CLEAR: bool>(
    run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>,
) -> Rna<&'static str> {
    let e = &mut *run.engine;
    operator_bool(kw, "confirm", true)?;
    let scene = t.scene(e)?;
    let raw = e.value(scene)?;
    if !CLEAR && raw.int("active_keyingset") != 0 {
        return super::anim_channels::delete_active_keying_set(e, t, reports);
    }
    let time = raw.int("r.cfra") as f32 + raw.float("r.subframe");
    let mut curves = HashSet::new();
    let mut pending = Vec::new();
    for owner in t.selected(e)? {
        if e.value(owner)?.ptr("id.lib") != 0 { continue; }
        let Some(ad) = e.ptr(owner, "adt")? else { continue; };
        let Some(action) = e.ptr(ad, "action")? else { continue; };
        if e.value(action)?.ptr("id.lib") != 0 { continue; }
        let time = if CLEAR { time } else { e.nla_edit_time(ad)?.unwrap_or_default().action(time) };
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
    let actions: Vec<u64> = pending.iter().map(|(curve, _)| curve.owner()).collect();
    let before = e.checkpoint();
    e.transaction(|e| {
        for (curve, index) in pending {
            if let Some(index) = index { e.fcurve_editor_delete_key(curve, index)?; }
            else { e.fcurve_remove_disposable(curve)?; }
        }
        Ok::<_, ShimError>(())
    })?;
    // Blender tags only the objects' transforms here, not the Actions, so animated values
    // keep what the last evaluation left.
    for action in actions {
        run.pending_actions.entry(action).or_insert_with(|| (before.clone(), false));
    }
    Ok(FINISHED)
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
