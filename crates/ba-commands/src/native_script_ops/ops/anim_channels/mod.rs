use super::*;
use super::animation_editor::{
    ADS_NLA_NO_ACTION, ADS_ONLY_ACTIVE_SLOT, CurveTimes, SPACE_ACTION, SPACE_GRAPH, SPACE_NLA, SheetFilter, ViewAxis,
    action_area, action_non_curve_frames, action_region, animdata_fcurves, animation_bindings,
    animation_data, animation_region, area_active, channels_editor, channels_selection, curve_times, editor,
    editor_curve_channels, editor_curves, graph_active, graph_area, graph_editable, graph_selected,
    graph_visible, grouping_editor, insert_key_by_name, nla_area, nla_control_curves, nla_data, nla_edit_tracks,
    nla_editable, nla_strip_in_range, nla_strips, nla_window, number, pixel, playback_range,
    view_axis,
};
use super::data_blocks::{operator_bool, operator_int, operator_string};
use std::{cmp::Ordering, collections::{BTreeMap, HashSet}};

mod actions;
mod audio;
mod buffers;
mod channels;
pub(super) mod discrete;

type StudioKey = (f32, bool, u8, u8);

// Blender coalesces columns within its binary-search time tolerance and
// keeps the frame of the key which created the column.
#[derive(Clone, Copy, PartialEq)]
struct ColumnFrame(f32);

impl Eq for ColumnFrame {}
impl PartialOrd for ColumnFrame {
    fn partial_cmp(&self, other: &Self) -> Option<Ordering> { Some(self.cmp(other)) }
}
impl Ord for ColumnFrame {
    fn cmp(&self, other: &Self) -> Ordering {
        self.0.partial_cmp(&other.0).unwrap_or_else(|| self.0.total_cmp(&other.0))
    }
}

#[derive(Default)]
struct KeyColumns {
    columns: BTreeMap<ColumnFrame, (bool, u8, u8)>,
    cursor: Option<ColumnFrame>,
}

impl KeyColumns {
    fn add(&mut self, (frame, selected, kind, handle): StudioKey) {
        let equal = |other: ColumnFrame| (frame - other.0).abs() <= 0.01;
        let key = ColumnFrame(frame);
        let mut neighbor = self.cursor.or_else(|| self.columns.first_key_value().map(|(&f, _)| f));
        if let Some(cursor) = neighbor && !equal(cursor) {
            neighbor = if cursor <= key {
                self.columns.range(..=key).next_back().map(|(&f, _)| f)
            } else {
                self.columns.range(key..).next().map(|(&f, _)| f)
            };
        }
        if let Some(column) = neighbor.filter(|&f| equal(f)) {
            let value = self.columns.get_mut(&column).expect("existing key column");
            value.0 |= selected;
            if kind == 0 { value.1 = 0; }
            value.2 = value.2.max(handle);
            self.cursor = Some(column);
        } else {
            self.columns.insert(key, (selected, kind, handle));
            self.cursor = Some(key);
        }
    }

    fn finish(self) -> Vec<StudioKey> {
        self.columns.into_iter().map(|(frame, (selected, kind, handle))| {
            (frame.0, selected, kind, handle)
        }).collect()
    }
}

pub(in crate::native_script_ops) struct StudioRow {
    pub record:Handle,
    pub depth:usize,
    pub curve:Option<Handle>,
    pub transforms:Option<[f32;4]>,
    pub kind:&'static str,
    pub expanded:Option<bool>,
    pub aggregate: Vec<StudioKey>,
    pub discrete:Vec<(i32,bool,u8)>,
}

/// The track `nla_panel_context` draws: the first active one the NLA editor lists.
pub(super) fn active_nla_track(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Option<Handle>> {
    Ok(channels::rows(e, t, SPACE_NLA, space, true)?.into_iter()
        .find(|&row| channels::active(e, row) && e.value(row.handle).is_ok_and(|v| v.ty() == "NlaTrack"))
        .map(|row| row.handle))
}

fn studio_curve_transform(
    e: &NativeEngine, ty: i64, space: Handle, scene: Handle, times: &CurveTimes, curve: Handle,
) -> Rna<[f32;4]> {
    let time = times.get(curve);
    let (scale, offset) = if ty == SPACE_GRAPH {
        views::graph_value_coordinates(e, space, curve, scene)?
    } else {
        (1., 0.)
    };
    Ok([1. / time.delta(1.), time.scene(0.), scale, offset])
}

/// Graph drawing filters curve visibility, not the channel list's expansion.
pub(super) fn studio_graph_curves(
    e: &NativeEngine, t: &Targets, space: Handle,
) -> Rna<Vec<(Handle,[f32;4])>> {
    let curves = editor_curves(e, t, space, SPACE_GRAPH, false)?;
    if curves.is_empty() {
        return Ok(Vec::new());
    }
    let times = curve_times(e, t, space)?;
    let scene = t.scene(e)?;
    curves.into_iter().map(|curve| {
        Ok((curve, studio_curve_transform(e, SPACE_GRAPH, space, scene, &times, curve)?))
    }).collect()
}

pub(super) fn studio_rows(
    e: &NativeEngine, t: &Targets, ty: i64, space: Handle,
) -> Rna<Vec<StudioRow>> {
    let rows=channels::rows(e,t,ty,space,true)?;
    let times=curve_times(e,t,space)?;
    let scene=t.scene(e)?;
    let mut result=rows.iter().map(|row|{
        let transforms = row.key_curve.map(|curve| {
            studio_curve_transform(e, ty, space, scene, &times, curve)
        }).transpose()?;
        let kind=match row.role{
            channels::Role::Drivers=>"Drivers",channels::Role::NlaAction=>"Action",
            channels::Role::NlaControls=>"NLA Controls",
            _ if row.handle==space=>"Summary",_=>"",
        };
        let record=e.value(row.handle)?;
        let expanded=channels::expansion(record,row.role,ty==SPACE_GRAPH)
            .map(|(field,bit,negative)|(record.int(field)&bit!=0)!=negative);
        let mut discrete=Vec::new();
        discrete::for_frames(record,|f,selected,kind|discrete.push((f,selected,kind)));
        Ok(StudioRow {record:row.handle,depth:row.depth,curve:row.key_curve,transforms,kind,expanded,aggregate:Vec::new(),discrete})
    }).collect::<Rna<Vec<_>>>()?;
    if ty==SPACE_ACTION {
        let mut keys: Vec<KeyColumns> = (0..result.len()).map(|_| KeyColumns::default()).collect();
        let mut visible=rows.iter().peekable();
        let mut ancestors=Vec::new();
        let mut summary=None;
        for row in channels::rows(e,t,ty,space,false)? {
            ancestors.truncate(row.depth);
            let shown=visible.next_if(|r|r.handle==row.handle&&r.parent==row.parent&&r.role==row.role).map(|r|r.index);
            if row.handle==space {summary=shown;continue;}
            if let Some(curve)=row.key_curve {
                let time=times.get(curve);
                let raw=e.value(curve)?;
                for k in raw.array("bezt").take(raw.int("totvert").max(0) as usize) {
                    let x=time.scene(k.floats::<9>("vec")[3]);
                    if !x.is_finite(){continue;}
                    let key = (x, selected_key(k), k.int("hide") as u8, key_column_handle(k));
                    for i in summary.into_iter().chain(ancestors.iter().copied().flatten()) {
                        keys[i].add(key);
                    }
                }
            }
            if discrete::is_layer(e.value(row.handle)?) {
                discrete::for_frames(e.value(row.handle)?, |frame, selected, kind| {
                    for i in summary.into_iter().chain(ancestors.iter().copied().flatten()) {
                        keys[i].add((frame as f32, selected, kind, 0));
                    }
                });
            }
            ancestors.push(shown);
        }
        for (row, keys) in result.iter_mut().zip(keys) {
            row.aggregate = keys.finish();
        }
    }
    Ok(result)
}

pub(super) fn studio_shift_discrete(e:&mut NativeEngine,t:&Targets,space:Handle,delta:i32)->Rna<()> {
    if !discrete::only_discrete(e,space)? {return Err(ShimError::value("expected a drawing or mask editor"));}
    if delta!=0 {
        for layer in discrete::layers(e,t,space,true)? {
            e.editor_discrete_retime(layer,|frame|frame.saturating_add(delta))?;
        }
    }
    Ok(())
}

pub(super) fn studio_expand(e:&mut NativeEngine,t:&Targets,ty:i64,space:Handle,row:usize,on:bool)->Rna<()> {
    let rows=channels::rows(e,t,ty,space,true)?;
    let row=rows.get(row).ok_or_else(||ShimError::missing("animation channel row was removed"))?;
    let (field,bit,negative)=channels::expansion(e.value(row.handle)?,row.role,ty==SPACE_GRAPH)
        .ok_or_else(||ShimError::value("animation channel cannot be expanded"))?;
    e.editor_animation_set_bits(row.handle,field,bit,on!=negative)
}
mod keys;
mod markers;
mod nla;
mod property;
mod sidebar;
mod select;
mod views;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const PASS: &str = "PASS_THROUGH";
const FINISHED_PASS: &str = "FINISHED|PASS_THROUGH";
const CANCELLED_PASS: &str = "CANCELLED|PASS_THROUGH";
const MODAL_PASS: &str = "RUNNING_MODAL|PASS_THROUGH";

fn require_space<const SPACE: i64>(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    editor(e, t, SPACE).ok_or_else(|| ShimError::missing("no matching animation editor"))
}

fn selected_key(key: ba_blend::Value<'_>) -> bool { (key.int("f1") | key.int("f2") | key.int("f3")) & 1 != 0 }

fn key_column_handle(key: ba_blend::Value<'_>) -> u8 {
    // Blender's eKeyframeHandleDrawOpts in increasing display priority.
    match (key.int("h1"), key.int("h2")) {
        (4, 4) => 1,                 // Auto Clamped
        (1 | 4, 1 | 4) => 2,         // Auto
        (2, 2) => 3,                 // Vector
        (0, _) | (_, 0) => 5,        // Free
        _ => 4,                      // Aligned
    }
}
fn curve_selected(e: &NativeEngine, curve: Handle) -> Rna<bool> { Ok(e.value(curve)?.int("flag") & 2 != 0) }
fn event_mouse(t: &Targets) -> Option<[f32; 2]> {
    let event = t.member_value("event")?;
    Some([event.get("mouse_region_x")?.as_f64()? as f32, event.get("mouse_region_y")?.as_f64()? as f32])
}

pub(super) fn curve_channel_selected(e: &NativeEngine, ty: i64, curve: Handle) -> Rna<bool> {
    channels::curve_channel_selected(e, ty, curve)
}

pub(super) fn delete_channel_rows(e: &mut NativeEngine, t: &Targets, space: Handle, ty: i64) -> Rna<&'static str> {
    channels::delete_selected(e, t, space, ty)
}

pub(super) fn select_channel_rows(e: &mut NativeEngine, t: &Targets, space: Handle, ty: i64, action: &str) -> Rna<()> {
    channels::select_all(e, t, space, ty, action)
}

pub(super) fn delete_active_keying_set(e: &mut NativeEngine, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    property::delete_set::<false>(e, &Map::new(), t, reports)
}

pub(super) fn nla_action_row(e: &NativeEngine, t: &Targets, space: Handle, index: i64) -> Rna<Handle> {
    channels::nla_action_row(e, t, space, index)
}

pub(super) fn action_key_rows(e: &NativeEngine, t: &Targets, space: Handle, curves: &[Handle], y: &ViewAxis) -> Rna<Vec<(Handle, f32)>> {
    select::channel_curve_rows(e, t, space, curves, y)
}

pub(super) fn nla_track_rows(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<Vec<(Handle, usize)>> {
    Ok(channels::rows(e, t, SPACE_NLA, space, true)?.into_iter().filter_map(|row| {
        e.value(row.handle).is_ok_and(|v| v.ty() == "NlaTrack").then_some((row.handle, row.index))
    }).collect())
}

pub(super) fn graph_value_coordinates(e: &NativeEngine, space: Handle, curve: Handle, scene: Handle) -> Rna<(f32, f32)> {
    views::graph_value_coordinates(e, space, curve, scene)
}

pub(super) const OPS: &[Op] = &[
    Op { id: "anim.baku_fmodifier_remove", keys: &[], poll: sidebar::modifier_poll, run: sidebar::remove_modifier },
    Op { id: "anim.baku_envelope_point_add", keys: &[], poll: sidebar::envelope_poll, run: sidebar::envelope_point::<true> },
    Op { id: "anim.baku_envelope_point_remove", keys: &["index"], poll: sidebar::envelope_poll, run: sidebar::envelope_point::<false> },
    Op { id: "anim.baku_driver_variable_add", keys: &[], poll: sidebar::driver_poll, run: sidebar::driver_variable::<true> },
    Op { id: "anim.baku_driver_variable_remove", keys: &["index"], poll: sidebar::driver_poll, run: sidebar::driver_variable::<false> },
    Op { id: "anim.baku_driver_update", keys: &[], poll: sidebar::driver_poll, run: sidebar::update_driver },
    Op { id: "action.bake_keys", keys: &[], poll: action_area, run: keys::bake_keys::<SPACE_ACTION> },
    Op { id: "action.clickselect", keys: &["mouse_x", "mouse_y", "wait_to_deselect_others", "use_select_on_click", "extend", "deselect_all", "column", "channel"], poll: action_region, run: select::click::<SPACE_ACTION> },
    Op { id: "action.duplicate_move", keys: &["ACTION_OT_duplicate", "TRANSFORM_OT_transform"], poll: action_area, run: keys::duplicate_move::<SPACE_ACTION> },
    Op { id: "action.markers_make_local", keys: &[], poll: actions::local_markers_poll, run: actions::local_markers },
    Op { id: "action.new", keys: &[], poll: actions::new_poll, run: actions::new_action },
    Op { id: "action.push_down", keys: &[], poll: actions::push_poll, run: actions::lifecycle::<0> },
    Op { id: "action.select_lasso", keys: &["path", "mode", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius"], poll: action_region, run: select::lasso::<SPACE_ACTION> },
    Op { id: "action.stash", keys: &["create_new"], poll: actions::push_poll, run: actions::lifecycle::<1> },
    Op { id: "action.stash_and_create", keys: &[], poll: actions::stash_create_poll, run: actions::lifecycle::<2> },
    Op { id: "action.unlink", keys: &["force_delete"], poll: actions::unlink_poll, run: actions::lifecycle::<3> },
    Op { id: "action.view_all", keys: &[], poll: action_region, run: views::view::<SPACE_ACTION, false> },
    Op { id: "action.view_frame", keys: &[], poll: action_area, run: views::frame },
    Op { id: "action.view_selected", keys: &[], poll: action_region, run: views::view::<SPACE_ACTION, true> },
    Op { id: "anim.channel_select_keys", keys: &["extend"], poll: channels_editor, run: channels::select_keys },
    Op { id: "anim.channel_view_pick", keys: &["include_handles", "use_preview_range"], poll: views::channel_view_poll, run: views::frame_channels::<true> },
    Op { id: "anim.channels_clean_empty", keys: &[], poll: channels_selection, run: channels::clean_empty },
    Op { id: "anim.channels_click", keys: &["extend", "extend_range", "children_only"], poll: channels_editor, run: channels::click },
    Op { id: "anim.channels_collapse", keys: &["all"], poll: channels_editor, run: channels::expand::<false> },
    Op { id: "anim.channels_editable_toggle", keys: &["mode", "type"], poll: channels_editor, run: channels::settings::<3> },
    Op { id: "anim.channels_expand", keys: &["all"], poll: channels_editor, run: channels::expand::<true> },
    Op { id: "anim.channels_group", keys: &["name"], poll: grouping_editor, run: channels::group_or_move::<true> },
    Op { id: "anim.channels_move", keys: &["direction"], poll: channels_selection, run: channels::group_or_move::<false> },
    Op { id: "anim.channels_rename", keys: &[], poll: channels_editor, run: channels::rename },
    Op { id: "anim.channels_select_box", keys: &["xmin", "xmax", "ymin", "ymax", "deselect", "extend"], poll: channels_selection, run: channels::box_select },
    Op { id: "anim.channels_setting_disable", keys: &["mode", "type"], poll: channels_editor, run: channels::settings::<1> },
    Op { id: "anim.channels_setting_enable", keys: &["mode", "type"], poll: channels_editor, run: channels::settings::<0> },
    Op { id: "anim.channels_setting_toggle", keys: &["mode", "type"], poll: channels_editor, run: channels::settings::<2> },
    Op { id: "anim.channels_view_selected", keys: &["include_handles", "use_preview_range"], poll: views::channel_view_poll, run: views::frame_channels::<false> },
    Op { id: "anim.driver_button_remove", keys: &["all"], poll: property::any, run: property::driver_remove },
    Op { id: "anim.keyframe_clear_button", keys: &["all"], poll: property::key_poll, run: property::key_button::<2> },
    Op { id: "anim.keyframe_clear_vse", keys: &["confirm"], poll: property::vse_poll, run: property::vse_key::<true> },
    Op { id: "anim.keyframe_delete", keys: &["type"], poll: property::key_poll, run: property::delete_set::<false> },
    Op { id: "anim.keyframe_delete_button", keys: &["all"], poll: property::key_poll, run: property::key_button::<1> },
    Op { id: "anim.keyframe_delete_by_name", keys: &["type"], poll: property::key_poll, run: property::delete_set::<true> },
    Op { id: "anim.keyframe_delete_vse", keys: &["confirm"], poll: property::vse_poll, run: property::vse_key::<false> },
    Op { id: "anim.keyframe_insert_button", keys: &["all"], poll: property::key_poll, run: property::key_button::<0> },
    Op { id: "anim.keyframe_insert_menu", keys: &["type", "always_prompt"], poll: area_active, run: property::insert_menu },
    Op { id: "anim.keying_set_active_set", keys: &["type"], poll: area_active, run: property::keying_set_active },
    Op { id: "anim.keyingset_button_add", keys: &["all"], poll: property::any, run: property::keying_set_button::<true> },
    Op { id: "anim.keyingset_button_remove", keys: &[], poll: property::any, run: property::keying_set_button::<false> },
    Op { id: "anim.replace_action", keys: &["old_session_uid", "new_session_uid"], poll: actions::replace_poll, run: actions::replace::<0> },
    Op { id: "anim.replace_action_duplicate", keys: &["old_session_uid"], poll: actions::replace_poll, run: actions::replace::<1> },
    Op { id: "anim.replace_action_new", keys: &["old_session_uid"], poll: actions::replace_poll, run: actions::replace::<2> },
    Op { id: "anim.scene_range_frame", keys: &[], poll: views::scene_range_poll, run: views::scene_range },
    Op { id: "anim.slot_channels_move_to_new_action", keys: &[], poll: actions::has_action, run: actions::move_slots },
    Op { id: "anim.view_curve_in_graph_editor", keys: &["all", "isolate"], poll: property::any, run: views::view_button },
    Op { id: "graph.bake_keys", keys: &[], poll: graph_editable, run: keys::bake_keys::<SPACE_GRAPH> },
    Op { id: "graph.clickselect", keys: &["mouse_x", "mouse_y", "wait_to_deselect_others", "use_select_on_click", "extend", "deselect_all", "column", "curves"], poll: graph_visible, run: select::click::<SPACE_GRAPH> },
    Op { id: "graph.driver_delete_invalid", keys: &[], poll: graph_area, run: keys::delete_invalid_drivers },
    Op { id: "graph.duplicate_move", keys: &["GRAPH_OT_duplicate", "TRANSFORM_OT_translate"], poll: graph_editable, run: keys::duplicate_move::<SPACE_GRAPH> },
    Op { id: "graph.ghost_curves_clear", keys: &[], poll: graph_area, run: buffers::ghosts::<false> },
    Op { id: "graph.ghost_curves_create", keys: &[], poll: graph_visible, run: buffers::ghosts::<true> },
    Op { id: "graph.local_view", keys: &["frame_selected"], poll: views::local_poll, run: views::local },
    Op { id: "graph.match_slope", keys: &["factor"], poll: graph_editable, run: keys::values::<1> },
    Op { id: "graph.push_pull", keys: &["factor"], poll: graph_editable, run: keys::values::<4> },
    Op { id: "graph.samples_to_keys", keys: &[], poll: graph_selected, run: keys::samples_to_keys },
    Op { id: "graph.scale_average", keys: &["factor"], poll: graph_editable, run: keys::values::<3> },
    Op { id: "graph.select_column", keys: &["mode"], poll: graph_visible, run: keys::columns },
    Op { id: "graph.select_key_handles", keys: &["left_handle_action", "key_action", "right_handle_action"], poll: graph_visible, run: keys::select_handles },
    Op { id: "graph.select_lasso", keys: &["path", "mode", "include_handles", "use_curve_selection", "use_smooth_stroke", "smooth_stroke_factor", "smooth_stroke_radius"], poll: graph_visible, run: select::lasso::<SPACE_GRAPH> },
    Op { id: "graph.smooth", keys: &[], poll: graph_editable, run: keys::values::<0> },
    Op { id: "graph.snap_cursor_value", keys: &[], poll: graph_visible, run: keys::cursor_value },
    Op { id: "graph.time_offset", keys: &["frame_offset"], poll: graph_editable, run: keys::values::<2> },
    Op { id: "graph.view_all", keys: &["include_handles"], poll: views::graph_view_poll, run: views::view::<SPACE_GRAPH, false> },
    Op { id: "graph.view_frame", keys: &[], poll: views::graph_region, run: views::frame },
    Op { id: "graph.view_selected", keys: &["include_handles"], poll: views::graph_view_poll, run: views::view::<SPACE_GRAPH, true> },
    Op { id: "marker.select", keys: &["mouse_x", "mouse_y", "wait_to_deselect_others", "use_select_on_click", "extend", "camera"], poll: markers::poll::<true>, run: markers::click },
    Op { id: "marker.select_box", keys: &["xmin", "xmax", "ymin", "ymax", "mode", "tweak"], poll: markers::poll::<false>, run: markers::box_select },
    Op { id: "nla.action_sync_length", keys: &["active"], poll: nla_editable, run: nla::edit::<3> },
    Op { id: "nla.channels_click", keys: &["extend"], poll: nla_area, run: channels::click },
    Op { id: "nla.click_select", keys: &["mouse_x", "mouse_y", "wait_to_deselect_others", "use_select_on_click", "extend", "deselect_all"], poll: nla_window, run: nla::click },
    Op { id: "nla.fmodifier_add", keys: &["type", "only_active"], poll: nla_editable, run: nla::edit::<4> },
    Op { id: "nla.meta_remove", keys: &[], poll: nla_editable, run: nla::edit::<1> },
    Op { id: "nla.select_leftright", keys: &["mode", "extend"], poll: nla_window, run: nla::side },
    Op { id: "nla.selected_objects_add", keys: &[], poll: nla_editable, run: nla::add_objects },
    Op { id: "nla.swap", keys: &[], poll: nla_editable, run: nla::edit::<2> },
    Op { id: "nla.transition_add", keys: &[], poll: nla_editable, run: nla::edit::<0> },
    Op { id: "nla.view_all", keys: &[], poll: nla_window, run: views::view::<SPACE_NLA, false> },
    Op { id: "nla.view_frame", keys: &[], poll: nla_window, run: views::frame },
    Op { id: "nla.view_selected", keys: &[], poll: nla_window, run: views::view::<SPACE_NLA, true> },
];
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("anim.channels_bake", &["use_scene_range", "range", "step", "remove_outside_range", "interpolation_type", "bake_modifiers"], views::channel_view_poll, keys::bake_channels),
    RunOp::new("anim.keyframe_clear_v3d", &["confirm"], area_active, super::animation_editor::clear_or_delete_object_keys::<true>),
    RunOp::new("anim.keyframe_delete_v3d", &["confirm"], area_active, super::animation_editor::clear_or_delete_object_keys::<false>),
    RunOp::new("anim.channels_select_filter", &[], channels::filter_focus_poll, channels::filter_focus),
    RunOp::new("anim.driver_button_add", &[], property::driver_poll, property::driver_add),
    RunOp::new("anim.driver_button_edit", &[], property::any, property::driver_edit),
    RunOp::new("anim.copy_driver_button", &[], property::any, buffers::button_driver::<false>),
    RunOp::new("anim.paste_driver_button", &[], property::any, buffers::button_driver::<true>),
    RunOp::new("graph.driver_variables_copy", &[], buffers::variable_poll, buffers::variables::<false>),
    RunOp::new("graph.driver_variables_paste", &["replace"], buffers::variable_poll, buffers::variables::<true>),
    RunOp::new("graph.fmodifier_copy", &[], graph_active, buffers::modifiers::<SPACE_GRAPH, false>),
    RunOp::new("graph.fmodifier_paste", &["only_active", "replace"], graph_active, buffers::modifiers::<SPACE_GRAPH, true>),
    RunOp::new("nla.fmodifier_copy", &[], nla_editable, buffers::modifiers::<SPACE_NLA, false>),
    RunOp::new("nla.fmodifier_paste", &["only_active", "replace"], nla_editable, buffers::modifiers::<SPACE_NLA, true>),
    RunOp::new("anim.keying_set_export", &["filepath", "filter_folder", "filter_text", "filter_python"], property::any, property::export_keying_set),
    RunOp::new("graph.sound_to_samples", &[
        "filepath", "check_existing", "filter_blender", "filter_backup", "filter_image", "filter_movie", "filter_python", "filter_font", "filter_sound", "filter_text", "filter_archive", "filter_btx", "filter_alembic", "filter_usd", "filter_obj", "filter_volume", "filter_folder", "filter_blenlib", "filemode", "show_multiview", "use_multiview", "display_type", "sort_method",
        "low", "high", "attack", "release", "threshold", "use_accumulate", "use_additive", "use_square", "sthreshold",
    ], graph_selected, audio::bake),
    RunOp::new("nla.soundclip_add", &[], nla_editable, audio::speaker_strip),
];
