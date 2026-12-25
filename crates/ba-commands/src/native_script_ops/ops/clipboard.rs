//! Blender's data clipboards, independent of the system text clipboard.

use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};
use super::animation_editor::{action_area, clipboard_curves, graph_editable};
use super::data_blocks::{operator_bool, operator_int};
use super::node_edit::{editable as node_editable, tree as node_tree};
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
    Op { id: "view3d.copybuffer", keys: &[], poll: object_mode, run: copy_objects },
    Op { id: "view3d.pastebuffer", keys: &["autoselect", "active_collection"], poll: object_mode, run: paste_objects },
    Op { id: "anim.world_space_copy", keys: &["range_mode", "start", "end"], poll: world_mode, run: copy_world },
    Op { id: "anim.world_space_paste", keys: &["offset"], poll: world_mode, run: paste_world },
];

fn copy_keys<const GRAPH: bool>(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let (_, curves, _) = clipboard_curves::<GRAPH>(e, t, false)?;
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as i32;
    if e.editor_copy_keyframes(&curves, frame)? { Ok(FINISHED) }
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
    e.editor_paste_keyframes(&curves, options)?;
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
    if let Some(offset) = kw.get("offset") {
        return Err(ShimError::unsupported(format!("offset={offset}: background Blender has no UI scale for screen-coordinate placement")));
    }
    let tree = node_tree(e, t)?;
    let snap = e.value(t.scene(e)?)?.follow("toolsettings").is_some_and(|v| v.int("snap_flag_node") & 1 != 0);
    e.editor_paste_nodes(tree, snap)?;
    Ok(FINISHED)
}

fn object_mode(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.scene(e).is_ok() && t.active(e).is_none_or(|h| e.value(h).is_ok_and(|v| v.int("mode") == 0))
}

fn copy_objects(
    e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    if !e.editor_copy_objects(&t.selected(e)?)? { return Err(ShimError::value("No selected objects to copy")); }
    Ok(FINISHED)
}

fn paste_objects(
    e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let autoselect = operator_bool(kw, "autoselect", true)?;
    let collection = operator_bool(kw, "active_collection", true)?;
    e.editor_paste_objects(t.scene(e)?, collection, autoselect)?;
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
