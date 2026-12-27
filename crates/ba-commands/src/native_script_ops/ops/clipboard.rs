//! Blender's data clipboards, independent of the system text clipboard.

use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};
use super::animation_editor::{action_area, clipboard_curves, curve_times, graph_editable};
use super::data_blocks::{operator_bool, operator_int};
use super::node_edit::{editable as node_editable, finite_vec2, tree as node_tree};
use ba_core::dom::{KeyframeMerge, KeyframeOffset, KeyframePaste, KeyframeValueOffset};

const FINISHED: &str = "FINISHED";

pub(super) const OPS: &[Op] = &[
    Op { id: "action.copy", keys: &[], poll: action_area, run: copy_keys::<false> },
    Op { id: "action.paste", keys: &["offset", "merge", "flipped"], poll: action_area, run: paste_keys::<false> },
    Op { id: "graph.copy", keys: &[], poll: graph_editable, run: copy_keys::<true> },
    Op { id: "graph.paste", keys: &["offset", "value_offset", "merge", "flipped"], poll: graph_editable, run: paste_keys::<true> },
    Op { id: "node.clipboard_copy", keys: &[], poll: node_editable, run: copy_nodes::<false> },
    Op { id: "node.clipboard_paste", keys: &["offset"], poll: node_editable, run: paste_nodes },
    Op { id: "node.delete_copy_reconnect", keys: &[], poll: node_editable, run: copy_nodes::<true> },
    Op { id: "view3d.copybuffer", keys: &[], poll: copy_objects_poll, run: copy_objects },
    Op { id: "view3d.pastebuffer", keys: &["autoselect", "active_collection"], poll: paste_objects_poll, run: paste_objects },
    Op { id: "anim.world_space_copy", keys: &["range_mode", "start", "end"], poll: world_mode, run: copy_world },
    Op { id: "anim.world_space_paste", keys: &["offset"], poll: world_mode, run: paste_world },
    Op { id: "sequencer.copy", keys: &[], poll: sequencer_copyable, run: copy_strips },
    Op { id: "sequencer.paste", keys: &["keep_offset", "x", "y"], poll: sequencer_area, run: paste_strips },
];

fn copy_keys<const GRAPH: bool>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let (space, curves, _) = clipboard_curves::<GRAPH>(e, t, false)?;
    let times = curve_times(e, t, space)?;
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as i32;
    if e.editor_copy_keyframes(&curves, frame, |curve| times.get(curve))? { Ok(FINISHED) }
    else { Err(ShimError::value("No keyframes copied to the internal clipboard")) }
}

fn value_offset(e: &NativeEngine, space: Handle, kw: &Map<String, Value>) -> Rna<KeyframeValueOffset> {
    Ok(match choice(kw, "value_offset", "NONE", &["NONE", "LEFT_KEY", "RIGHT_KEY", "CURRENT_FRAME", "CURSOR_VALUE"])? {
        "LEFT_KEY" => KeyframeValueOffset::Left,
        "RIGHT_KEY" => KeyframeValueOffset::Right,
        "CURRENT_FRAME" => KeyframeValueOffset::Current,
        "CURSOR_VALUE" => KeyframeValueOffset::Cursor(e.value(space)?.float("cursorVal")),
        _ => KeyframeValueOffset::None,
    })
}

fn paste_keys<const GRAPH: bool>(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let time = match choice(kw, "offset", "START", &["START", "END", "RELATIVE", "NONE"])? {
        "START" => KeyframeOffset::Start,
        "END" => KeyframeOffset::End,
        "RELATIVE" => KeyframeOffset::Relative,
        _ => KeyframeOffset::None,
    };
    let merge = match choice(kw, "merge", "MIX", &["MIX", "OVER_ALL", "OVER_RANGE", "OVER_RANGE_ALL"])? {
        "OVER_ALL" => KeyframeMerge::All,
        "OVER_RANGE" => KeyframeMerge::ChannelRange,
        "OVER_RANGE_ALL" => KeyframeMerge::GlobalRange,
        _ => KeyframeMerge::Mix,
    };
    let flip = operator_bool(kw, "flipped", false)?;
    let (space, curves, selected_channels) = clipboard_curves::<GRAPH>(e, t, true)?;
    let value = value_offset(e, space, kw)?;
    let scene = e.value(t.scene(e)?)?;
    let options = KeyframePaste { time, value, merge, flip, selected_channels, respect_slots: !GRAPH,
        frame: scene.int("r.cfra") as i32, subframe: scene.float("r.subframe") };
    let times = curve_times(e, t, space)?;
    e.editor_paste_keyframes(&curves, options, |curve| times.get(curve))?;
    Ok(FINISHED)
}

fn copy_nodes<const CUT: bool>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let tree = node_tree(e, t)?;
    if !e.editor_copy_nodes(tree)? { return Ok("CANCELLED"); }
    if CUT { e.editor_cut_nodes(tree, true, true)?; }
    Ok(FINISHED)
}

fn paste_nodes(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let offset = kw.get("offset").map(|v| finite_vec2(v,"offset")).transpose()?;
    let tree = node_tree(e, t)?;
    let snap = e.value(t.scene(e)?)?.follow("toolsettings").is_some_and(|v| v.int("snap_flag_node") & 1 != 0);
    e.transaction(|e| e.editor_paste_nodes(tree,snap,offset))?;
    Ok(FINISHED)
}

pub(super) fn object_clipboard_path() -> std::path::PathBuf {
    ba_protocol::platform::state_dir().join("object-clipboard")
}

fn object_mode(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.scene(e).is_ok() && t.active(e).is_none_or(|h| e.value(h).is_ok_and(|v| v.int("mode") == 0))
}

fn copy_objects_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {t.scene(e).is_ok()}
fn paste_objects_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.scene(e).and_then(|h|e.value(h)).is_ok_and(|v|v.ptr("id.lib")==0)
}

fn copy_objects(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>,
) -> Rna<&'static str> {
    let selected=t.selected(e)?.into_iter().filter(|&h|e.value(h).is_ok_and(|v|v.ptr("id.lib")==0)).collect::<Vec<_>>();
    if !e.editor_copy_ids(&selected, &object_clipboard_path())? {
        reports.push("No valid selected objects to copy".into());
        return Ok("CANCELLED");
    }
    Ok(FINISHED)
}

fn paste_objects(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>,
) -> Rna<&'static str> {
    let autoselect = operator_bool(kw, "autoselect", true)?;
    let collection = operator_bool(kw, "active_collection", true)?;
    if !e.editor_paste_objects(t.scene(e)?, collection, autoselect, &object_clipboard_path())? {
        reports.push("No objects to paste".into());
        return Ok("CANCELLED");
    }
    Ok(FINISHED)
}

fn pose_mode(e: &NativeEngine, t: &Targets) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") & 64 != 0))
}

fn world_mode(e: &NativeEngine, t: &Targets, name: &str) -> bool {
    object_mode(e, t, name) || pose_mode(e, t)
}

fn copy_world(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let start = operator_int(kw, "start", 0)?;
    let end = operator_int(kw, "end", 250)?;
    let (start, end) = if choice(kw, "range_mode", "PLAYBACK", &["PLAYBACK", "CUSTOM"])? == "CUSTOM" {
        (start, end)
    } else {
        let scene = t.scene(e)?;
        let field = |name: &str| -> Rna<i32> {
            e.get_json(scene, name)?.as_i64().and_then(|n| i32::try_from(n).ok())
                .ok_or_else(|| ShimError::invalid(format!("invalid Scene.{name}")))
        };
        if e.get_json(scene, "use_preview_range")?.as_bool() == Some(true) {
            (field("frame_preview_start")?, field("frame_preview_end")?)
        } else {
            (field("frame_start")?, field("frame_end")?)
        }
    };
    e.editor_copy_world_space(&t.selected(e)?, pose_mode(e, t), start, end)?;
    Ok(FINISHED)
}

fn paste_world(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let offset = choice(kw, "offset", "NONE", &["NONE", "START"])? == "START";
    e.editor_paste_world_space(&t.selected(e)?, pose_mode(e, t), offset)?;
    Ok(FINISHED)
}

fn sequencer_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| ty == 8)
}

fn sequencer_copyable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    sequencer_area(e,t,mode) && t.sequencer_scene.map_or_else(|| t.scene(e), Ok)
        .is_ok_and(|scene| e.ptr(scene,"sequence_editor").is_ok_and(|p| p.is_some()))
}

fn copy_strips(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let editor = e.ptr(scene,"sequence_editor")?.ok_or_else(|| ShimError::missing("sequence editor"))?;
    Ok(if e.vse_copy_clipboard(scene,editor)? { FINISHED } else { "CANCELLED" })
}

fn paste_strips(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let keep = operator_bool(kw,"keep_offset",false)?;
    let x = operator_int(kw,"x",0)?;
    let y = operator_int(kw,"y",0)?;
    let preview = match t.region {
        Some(region) if e.value(region)?.int("regiontype") == 7 => {
            Some(if keep { None } else { Some(e.screen_view2d_region_to_view(region, [x as f32, y as f32])?) })
        }
        _ => None,
    };
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let editor = e.vse_editor_create(scene)?;
    let pasted = e.vse_paste_clipboard(scene,editor,keep,preview)?;
    super::sequencer_media::place_timeline_group(e, t, &pasted, true)?;
    Ok(FINISHED)
}
