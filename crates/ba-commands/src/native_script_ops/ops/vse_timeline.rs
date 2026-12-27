use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::*;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const SELECT: i64 = 1;
const LEFT: i64 = 2;
const RIGHT: i64 = 4;
const SELECTION: i64 = SELECT | LEFT | RIGHT;
const LOCK: i64 = 1 << 14;

macro_rules! op {
    ($name:literal, $poll:ident, $run:expr $(, $key:literal)*) => {
        Op { id: concat!("sequencer.", $name), keys: &[$($key),*], poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    op!("gap_insert", has_editor, gap_insert, "frames"),
    op!("lock", has_editor, edit_flag::<true, true>),
    op!("unlock", has_editor, edit_flag::<false, true>),
    op!("mute", has_editor, edit_flag::<true, false>, "unselected"),
    op!("unmute", has_editor, edit_flag::<false, false>, "unselected"),
    op!("select_all", has_editor, select_all, "action"),
    op!("select_by_type", has_editor, select_type, "type", "extend", "use_active_channel"),
    op!("select_grouped", has_editor, select_grouped, "type", "extend", "use_active_channel"),
    op!("strip_color_tag_set", has_editor, color_tag, "color"),
    op!("change_effect_type", has_effect, change_effect, "type"),
    op!("reassign_inputs", has_effect, reassign_inputs),
    op!("select_handles", has_editor, select_handles, "side"),
    op!("select_side_of_frame", has_editor, select_side, "extend", "side"),
    op!("snap", has_editor, snap, "frame", "side", "keep_offset"),
    op!("strip_jump", has_editor, strip_jump, "next", "center"),
    op!("strip_modifier_add", has_active, modifier_add, "type"),
    op!("duplicate_move", has_editor, duplicate_move::<false, false>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_seq_slide"),
    op!("duplicate_move_linked", has_editor, duplicate_move::<false, true>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_seq_slide"),
    op!("preview_duplicate_move", has_editor, duplicate_move::<true, false>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_translate"),
    op!("preview_duplicate_move_linked", has_editor, duplicate_move::<true, true>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_translate"),
    op!("ripple_delete", has_editor, ripple_delete, "all_channels", "markers", "clear_ranges"),
    op!("ripple_trim", has_editor, ripple_trim, "side", "all_channels", "markers", "clear_ranges"),
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("sequencer.strip_modifier_add_node_group", &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "session_uid"], has_active, add_modifier_group),
];

fn scene(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    t.sequencer_scene.map_or_else(|| t.scene(e), Ok)
}

fn editor(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    e.ptr(scene(e, t)?, "sequence_editor")?
        .ok_or_else(|| ShimError::missing("no sequence editor"))
}

fn active(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    e.ptr(editor(e, t)?, "active_strip")
}

fn has_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t).is_ok()
}

fn has_active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).is_ok_and(|h| h.is_some())
}

struct Strip {
    handle: Handle,
    flag: i64,
    channel: i64,
    bounds: [i32; 2],
    kind: i64,
}

impl Strip {
    fn selected(&self) -> bool { self.flag & SELECT != 0 }
}

fn strips(e: &NativeEngine, t: &Targets) -> Rna<Vec<Strip>> {
    let scene = scene(e, t)?;
    let rate = ba_core::dom::vse::fps(e.value(scene)?);
    e.collection_items(editor(e, t)?, "strips")?.into_iter().map(|handle| {
        let v = e.value(handle)?;
        Ok(Strip { handle, flag: v.int("flag"), channel: v.int("channel"),
            bounds: ba_core::dom::vse::bounds(v, rate), kind: v.int("type") })
    }).collect()
}

fn frame(e: &NativeEngine, t: &Targets) -> Rna<i32> {
    Ok(e.get_json(scene(e, t)?, "frame_current")?.as_i64().unwrap_or(1) as i32)
}

fn set_frame(e: &mut NativeEngine, t: &Targets, value: i32) -> Rna<()> {
    let scene = scene(e, t)?;
    if scene == e.active_scene()? { e.frame_set(value) }
    else { e.set_json(scene, "frame_current", json!(value)) }
}

fn set_selection(e: &mut NativeEngine, strip: &Strip, bits: i64) -> Rna<()> {
    for (mask, property) in [(SELECT, "select"), (LEFT, "select_left_handle"), (RIGHT, "select_right_handle")] {
        if (strip.flag ^ bits) & mask != 0 {
            e.set_bool(strip.handle, property, bits & mask != 0)?;
        }
    }
    Ok(())
}

fn edit_flag<const VALUE: bool, const LOCK_FLAG: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let unselected = operator_bool(k, "unselected", false)?;
    let prop = if LOCK_FLAG { "lock" } else { "mute" };
    for strip in strips(e, t)? {
        if strip.selected() != unselected { e.set_json(strip.handle, prop, json!(VALUE))?; }
    }
    Ok(FINISHED)
}

fn select_all(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let strips = strips(e, t)?;
    let mut action = choice(k, "action", "TOGGLE", &["TOGGLE", "SELECT", "DESELECT", "INVERT"])?;
    if action == "TOGGLE" { action = if strips.iter().any(Strip::selected) { "DESELECT" } else { "SELECT" }; }
    for strip in &strips {
        let bits = match action {
            "SELECT" => SELECT,
            "INVERT" if !strip.selected() => SELECT,
            _ => 0,
        };
        set_selection(e, strip, bits)?;
    }
    Ok(FINISHED)
}

fn select_type(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind = choice(k, "type", "IMAGE", &["SCENE", "MOVIECLIP", "MASK", "MOVIE", "SOUND", "IMAGE", "COLOR", "TEXT", "ADJUSTMENT", "COMPOSITOR", "EFFECT", "VISUAL"])?;
    let extend = operator_bool(k, "extend", false)?;
    let channel = if operator_bool(k, "use_active_channel", false)? {
        active(e, t)?.map(|h| e.value(h).map(|s| s.int("channel"))).transpose()?
    } else { None };
    for strip in strips(e, t)? {
        let matches = channel.is_none_or(|ch| ch == strip.channel) && match kind {
            "EFFECT" => strip.kind >= 8 && !matches!(strip.kind, 28 | 41),
            "VISUAL" => strip.kind != 4,
            _ => e.get_json(strip.handle, "type")?.as_str() == Some(kind),
        };
        if matches || !extend {
            let bits = if matches { SELECT | if extend { strip.flag & SELECTION } else { 0 } } else { 0 };
            set_selection(e, &strip, bits)?;
        }
    }
    Ok(FINISHED)
}

fn has_effect(e:&NativeEngine,t:&Targets,_:&str)->bool{
    active(e,t).ok().flatten().is_some_and(|h|e.value(h).is_ok_and(|v|v.int("type")>=8))
}
fn change_effect(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=active(e,t)?.ok_or_else(||ShimError::missing("no active effect strip"))?;
    e.vse_change_effect_type(h,operator_string(k,"type","CROSS")?)?;
    Ok(FINISHED)
}
fn reassign_inputs(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=active(e,t)?.ok_or_else(||ShimError::missing("no active effect strip"))?;
    let selection=strips(e,t)?.into_iter().filter(|s|s.selected()&&s.handle!=h).map(|s|s.handle).collect::<Vec<_>>();
    Ok(if e.vse_effect_reassign(h,&selection)?{FINISHED}else{CANCELLED})
}
/// `strip_modifier_add_asset_exec`: a local or library compositor group as a strip modifier.
fn add_modifier_group(run:&mut Run<'_>,k:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    let strip=active(run.engine,t)?.ok_or_else(||ShimError::missing("no active strip"))?;
    let library=operator_string(k,"asset_library_type","LOCAL")?;
    let relative=operator_string(k,"relative_asset_identifier","")?;
    let local = match k.get("session_uid") {
        Some(value) => {
            let uid = value.as_u64().filter(|&n| n <= (1_u64 << 53) - 1)
                .ok_or_else(|| ShimError::value("session_uid must be an exactly representable unsigned integer"))?;
            run.engine.id_from_session_uid(ba_core::dom::Kind::ShaderNodeTree, uid)
        }
        None => None,
    };
    let group = match local {
        Some(group) => Some(group),
        None => super::node_tree::resolve_asset(run,k,t)?,
    };
    let Some(n)=group else {
        if library=="LOCAL" { return Err(ShimError::missing(format!("No asset found at path \"{relative}\""))); }
        warnings.push("Asset loading is unfinished".into());
        return Ok(CANCELLED);
    };
    let e=&mut *run.engine;
    let value=e.value(n)?;
    if value.int("type")!=1 && value.string("idname")!="CompositorNodeTree"{
        return Err(ShimError::value("Asset is not a compositor node group"));
    }
    let name=value.id_name().to_owned();
    let modifier=e.vse_modifier_new(strip,&name,"COMPOSITOR")?;
    e.vse_set_link(modifier,"node_group",Some(n))?;
    Ok(FINISHED)
}

fn color_tag(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let color = choice(k, "color", "NONE", &["NONE","COLOR_01","COLOR_02","COLOR_03","COLOR_04","COLOR_05","COLOR_06","COLOR_07","COLOR_08","COLOR_09"])?;
    for s in strips(e,t)?.into_iter().filter(Strip::selected) {
        e.set_json(s.handle,"color_tag",json!(color))?;
    }
    Ok(FINISHED)
}

fn select_grouped(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let group = choice(k,"type","TYPE",&["TYPE","DATA","STRIPS_UNDER_EFFECT","TIME_OVERLAP","VISUAL_OVERLAP"])?;
    let extend = operator_bool(k,"extend",false)?;
    let same_channel = operator_bool(k,"use_active_channel",false)?;
    let Some(active) = active(e,t)? else {return Ok(CANCELLED);};
    let strips = strips(e,t)?;
    let Some(anchor)=strips.iter().find(|s|s.handle==active) else {return Ok(CANCELLED);};
    let a=e.value(active)?;
    let data = match anchor.kind {
        2 => Some(("scene", a.ptr("scene"))),
        6 => Some(("clip", a.ptr("clip"))),
        7 => Some(("mask", a.ptr("mask"))),
        _ => None,
    };
    let directory = matches!(anchor.kind, 0 | 3 | 4).then(|| a.follow("data").map(|v| v.string("dirpath"))).flatten();
    let channel = |s: &Strip| !same_channel || s.channel == anchor.channel;
    let mut chosen = std::collections::HashSet::new();
    let mut links = Vec::new();
    let mut effects = std::collections::HashSet::new();
    for s in &strips {
        let item = e.value(s.handle)?;
        let overlap = anchor.bounds[0] < s.bounds[1] && s.bounds[0] < anchor.bounds[1];
        let id = s.handle.old();
        let inputs = [item.ptr("input1"), item.ptr("input2")];
        let matched = match group {
            "TYPE" => channel(s) && s.kind == anchor.kind,
            "DATA" => channel(s) && if let Some((key, id)) = data {
                s.kind == anchor.kind && item.ptr(key) == id
            } else {
                directory.is_some() && matches!(s.kind, 0 | 3 | 4)
                    && item.follow("data").map(|x| x.string("dirpath")) == directory
            },
            "TIME_OVERLAP" => overlap,
            "VISUAL_OVERLAP" => overlap && s.channel <= anchor.channel,
            _ => false,
        };
        if matched { chosen.insert(id); }
        if matches!(group, "VISUAL_OVERLAP" | "STRIPS_UNDER_EFFECT") && inputs != [0, 0] {
            links.push((id, inputs, s.kind, channel(s)));
            if group == "STRIPS_UNDER_EFFECT" && channel(s) && inputs.contains(&active.old()) {
                effects.insert(s.kind);
            }
        }
    }
    if group == "VISUAL_OVERLAP" {
        let mut pending = chosen.iter().copied().collect::<Vec<_>>();
        let mut edges = std::collections::HashMap::<_, Vec<_>>::new();
        for (id, inputs, _, _) in links {
            for input in inputs.into_iter().filter(|&i| i != 0) {
                edges.entry(id).or_default().push(input);
                edges.entry(input).or_default().push(id);
            }
        }
        while let Some(id) = pending.pop() {
            if let Some(neighbors) = edges.get(&id) {
                pending.extend(neighbors.iter().copied().filter(|&n| chosen.insert(n)));
            }
        }
    } else if group == "STRIPS_UNDER_EFFECT" {
        for (_, inputs, ty, in_channel) in links {
            if in_channel && effects.contains(&ty) { chosen.extend(inputs.into_iter().filter(|&i| i != 0)); }
        }
    }
    let changed = !extend || !chosen.is_empty();
    let updates = strips.into_iter().filter_map(|s| {
        let flag = (if extend { s.flag } else { s.flag & !SELECTION })
            | if chosen.contains(&s.handle.old()) { SELECT } else { 0 };
        (flag != s.flag).then_some((s.handle, flag))
    }).collect::<Vec<_>>();
    e.vse_strip_flag_updates(&updates)?;
    Ok(if changed { FINISHED } else { CANCELLED })
}

fn select_handles(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(k, "side", "BOTH", &["LEFT", "RIGHT", "BOTH", "LEFT_NEIGHBOR", "RIGHT_NEIGHBOR", "BOTH_NEIGHBORS"])?;
    let strips = strips(e, t)?;
    let (mut starts, mut ends) = (std::collections::HashSet::new(), std::collections::HashSet::new());
    if side.ends_with("NEIGHBOR") || side == "BOTH_NEIGHBORS" {
        for s in strips.iter().filter(|s| s.selected()) {
            if side != "RIGHT_NEIGHBOR" { starts.insert((s.channel, s.bounds[0])); }
            if side != "LEFT_NEIGHBOR" { ends.insert((s.channel, s.bounds[1])); }
        }
    }
    for s in &strips {
        let mut bits = s.flag & SELECTION;
        if s.selected() {
            bits = match side {
                "LEFT" => SELECT | LEFT,
                "RIGHT" => SELECT | RIGHT,
                "BOTH" => SELECT | LEFT | RIGHT,
                _ => bits,
            };
        }
        if starts.contains(&(s.channel, s.bounds[1])) { bits |= RIGHT | SELECT; }
        if ends.contains(&(s.channel, s.bounds[0])) { bits |= LEFT | SELECT; }
        set_selection(e, s, bits)?;
    }
    Ok(FINISHED)
}

fn select_side(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let side = choice(k, "side", "LEFT", &["LEFT", "RIGHT", "CURRENT"])?;
    let extend = operator_bool(k, "extend", false)?;
    let at = frame(e, t)?;
    for s in strips(e, t)? {
        let [left, right] = s.bounds;
        let hit = match side { "LEFT" => right <= at, "RIGHT" => left >= at, _ => left <= at && at < right };
        if hit || !extend {
            set_selection(e, &s, if hit { SELECT | if extend { s.flag & SELECTION } else { 0 } } else { 0 })?;
        }
    }
    Ok(FINISHED)
}

fn shift(e: &mut NativeEngine, s: &Strip, amount: i32) -> Rna<()> {
    if amount == 0 { return Ok(()); }
    e.vse_slide_strip(s.handle, amount, 0, 0)
}

fn gap_insert(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let delta = operator_int(k, "frames", 10)?.max(0);
    if delta == 0 { return Ok(FINISHED); }
    let scene = scene(e, t)?;
    let value = e.value(scene)?;
    let rate = ba_core::dom::vse::fps(value);
    let lock_markers = value.follow("toolsettings").is_some_and(|v| v.int("lock_markers") != 0);
    let at = frame(e, t)?;
    let parent = e.vse_current_parent(editor(e, t)?)?;
    let mut moving = Vec::new();
    for h in e.collection_items(parent, "strips")? {
        if ba_core::dom::vse::bounds(e.value(h)?, rate)[0] >= at {
            moving.push((h, delta, 0, 0));
        }
    }
    e.vse_slide_batch(&moving)?;
    if !lock_markers {
        for marker in e.collection_items(scene, "timeline_markers")? {
            if e.value(marker)?.int("frame") >= i64::from(at) {
                e.timeline_marker_offset(marker, delta)?;
            }
        }
    }
    Ok(FINISHED)
}

fn snap(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let to = operator_int(k, "frame", 0)?;
    let index = usize::from(choice(k, "side", "LEFT", &["LEFT", "RIGHT"])? == "LEFT");
    let offset = operator_bool(k, "keep_offset", true)?;
    let strips = strips(e, t)?;
    let parent = e.vse_current_parent(editor(e, t)?)?;
    let locked: std::collections::HashSet<_> = e.value(parent)?.list("channels")
        .filter(|v| v.int("flag") & 1 != 0).map(|v| v.int("index")).collect();
    let mut selected: Vec<_> = strips.iter()
        .filter(|s| s.selected() && s.flag & LOCK == 0 && !locked.contains(&s.channel)).collect();
    if selected.is_empty() { return Ok(CANCELLED); }
    let common = if offset {
        let anchor = active(e, t)?.and_then(|h| strips.iter().find(|s| s.handle == h))
            .unwrap_or_else(|| *selected.iter().min_by_key(|s| {
                to.abs_diff(s.bounds[0]).min(to.abs_diff(s.bounds[1]))
            }).unwrap());
        if !anchor.selected() {
            set_selection(e, anchor, anchor.flag | SELECT)?;
            selected.push(anchor);
        }
        let left = (anchor.flag & LEFT != 0).then(|| to.saturating_sub(anchor.bounds[0]));
        let right = to.saturating_sub(anchor.bounds[1]);
        Some(if anchor.flag & RIGHT != 0 && left.is_none_or(|l| right.saturating_abs() < l) {
            right
        } else { left.unwrap_or_else(|| to.saturating_sub(anchor.bounds[index])) })
    } else { None };
    let group: Vec<_> = selected.iter().map(|s| s.handle).collect();
    let selected_ids: std::collections::HashSet<_> = group.iter().map(|h| h.old()).collect();
    let mut moves = Vec::new();
    let mut effects = Vec::new();
    for s in selected {
        let v = e.value(s.handle)?;
        let inputs = [v.ptr("input1"), v.ptr("input2")];
        let mask = s.flag & (LEFT | RIGHT);
        if inputs != [0, 0] {
            if mask == 0 && inputs.iter().any(|i| selected_ids.contains(i)) { effects.push(s.handle); }
        } else if mask != 0 && common.is_none() {
            if mask & LEFT != 0 { e.set_json(s.handle, "left_handle", json!(to))?; }
            if mask & RIGHT != 0 { e.set_json(s.handle, "right_handle", json!(to))?; }
        } else {
            moves.push((s.handle, common.unwrap_or_else(|| to.saturating_sub(s.bounds[index])), 0, mask));
        }
    }
    e.vse_slide_batch(&moves)?;
    super::sequencer_media::place_timeline_group(e, t, &group, false)?;
    if !effects.is_empty() {
        let rate = ba_core::dom::vse::fps(e.value(scene(e, t)?)?);
        moves.clear();
        for h in effects {
            let [left, _] = ba_core::dom::vse::bounds(e.value(h)?, rate);
            moves.push((h, common.unwrap_or_else(|| to.saturating_sub(left)), 0, 0));
        }
        e.vse_slide_batch(&moves)?;
    }
    Ok(FINISHED)
}

fn strip_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let next = operator_bool(k, "next", true)?;
    let center = operator_bool(k, "center", true)?;
    let at = frame(e, t)?;
    let mut dest = None;
    for s in strips(e, t)? {
        if e.get_json(s.handle, "mute")?.as_bool() == Some(true) { continue; }
        let [l, r] = s.bounds;
        for candidate in if center { let middle = l + (r - l) / 2; [middle, middle] } else { [l, r] } {
            if (if next { candidate > at } else { candidate < at }) && dest.is_none_or(|old| if next { candidate < old } else { candidate > old }) {
                dest = Some(candidate);
            }
        }
    }
    if let Some(dest) = dest {
        set_frame(e, t, dest)?;
        Ok(FINISHED)
    } else { Ok(CANCELLED) }
}

fn modifier_add(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind = operator_string(k, "type", "")?;
    let name = match kind {
        "" => "None",
        "COLOR_BALANCE" => "Color Balance", "CURVES" => "Curves", "HUE_CORRECT" => "Hue Correct",
        "BRIGHT_CONTRAST" => "Brightness/Contrast", "MASK" => "Mask", "WHITE_BALANCE" => "White Balance",
        "TONEMAP" => "Tonemap", "SOUND_EQUALIZER" => "Equalizer", "COMPOSITOR" => "Compositor",
        "PITCH" => "Pitch", "ECHO" => "Echo",
        _ => return Err(ShimError::value(format!("unknown strip modifier type '{kind}'"))),
    };
    let strip = active(e, t)?.ok_or_else(|| ShimError::missing("no active strip"))?;
    e.vse_modifier_new(strip, name, kind)?;
    Ok(FINISHED)
}

fn merged_ranges(mut ranges: Vec<[i32; 2]>) -> Vec<[i32; 2]> {
    ranges.sort_unstable();
    let mut merged: Vec<[i32; 2]> = Vec::with_capacity(ranges.len());
    for [start, end] in ranges {
        if let Some(last) = merged.last_mut() && start <= last[1] {
            last[1] = last[1].max(end);
        } else { merged.push([start, end]); }
    }
    merged
}

fn closest_free(ranges: Vec<[i32; 2]>) -> i32 {
    for [start, end] in merged_ranges(ranges) {
        if start <= 0 && 0 < end {
            let left = start - 1;
            return if -left <= end { left } else { end };
        }
    }
    0
}

fn duplicate_move<const PREVIEW: bool, const LINKED: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut values = [0.; 3];
    let transform = if PREVIEW { "TRANSFORM_OT_translate" } else { "TRANSFORM_OT_seq_slide" };
    if let Some(args) = k.get(transform) {
        let opts = args.as_object().ok_or_else(|| ShimError::value(format!("'{transform}' expects named arguments")))?;
        for (key, value) in opts {
            if key != "value" { return Err(ShimError::unsupported(format!("'{transform}.{key}'={value} is not supported"))); }
            let len = if PREVIEW { 3 } else { 2 };
            let source = value.as_array().filter(|a| a.len() == len).ok_or_else(|| ShimError::value(format!("'{transform}.value' expects {len} coordinates")))?;
            for (dst, v) in values.iter_mut().zip(source) {
                *dst = v.as_f64().filter(|n| n.is_finite() && n.abs() <= f64::from(i32::MAX))
                    .ok_or_else(|| ShimError::range(format!("invalid '{transform}.value'={value}")))?;
            }
        }
    }
    let linked = if let Some(args) = k.get("SEQUENCER_OT_duplicate") {
        let args = args.as_object().ok_or_else(|| ShimError::value("SEQUENCER_OT_duplicate expects named arguments"))?;
        operator_bool(args, "linked", LINKED)?
    } else { LINKED };
    let [dx, dy, dz] = values;
    if dz != 0. { return Err(ShimError::unsupported(format!("'{transform}.value'={values:?} is a 2D transform"))); }
    let at = frame(e, t)?;
    let ed = editor(e, t)?;
    let strips = strips(e, t)?;
    let preview = PREVIEW && t.region.and_then(|h| e.value(h).ok()).is_some_and(|r| r.int("regiontype") == 7)
        && t.area_space(e).and_then(|(_, h)| e.value(h).ok()).is_some_and(|s| s.int("view") == 2);
    let mut originals = Vec::new();
    for s in &strips {
        if !s.selected() || preview && (s.kind == 4 || e.get_json(s.handle, "mute")?.as_bool() == Some(true) || !(s.bounds[0]..s.bounds[1]).contains(&at)) { continue; }
        originals.push(s);
    }
    if originals.is_empty() { return Ok(CANCELLED); }
    let mut copies = Vec::with_capacity(originals.len());
    let old_active = active(e, t)?;
    let mut leading = None;
    let dx_frames = if preview { 0 } else { dx.round() as i32 };
    let dy_channels = if preview { 0 } else { dy.round() as i32 };
    let mut occupied = Vec::new();
    if !preview {
        for s in &originals {
            let [a, b] = s.bounds.map(|p| p.saturating_add(dx_frames).clamp(-1_048_574, 1_048_574));
            let channel = (s.channel + i64::from(dy_channels)).clamp(1, 128);
            for other in strips.iter().filter(|v| v.channel == channel) {
                occupied.push([other.bounds[0] - b + 1, other.bounds[1] - a]);
            }
        }
    }
    let offset = dx_frames.saturating_add(closest_free(occupied));
    let handles = originals.iter().map(|strip|strip.handle).collect::<Vec<_>>();
    for (s, handle) in originals.into_iter().zip(e.vse_duplicate_strips(&handles,linked)?) {
        if Some(s.handle) == old_active { leading = Some(handle); }
        copies.push((s, handle));
    }
    for strip in &strips {
        if strip.selected() { set_selection(e, strip, 0)?; }
    }
    for (source, handle) in copies {
        let copy = Strip { handle, flag: e.value(handle)?.int("flag"), channel: source.channel, bounds: source.bounds, kind: source.kind };
        set_selection(e, &copy, SELECT)?;
        e.set_bool(handle, "lock", false)?;
        if !preview {
            shift(e, &copy, offset)?;
            if dy_channels != 0 { e.set_i32(handle, "channel", (source.channel + i64::from(dy_channels)).clamp(1, 128) as i32)?; }
        } else {
            e.set_i32(handle, "channel", (source.channel + 1).min(128) as i32)?;
            if dx != 0. || dy != 0. {
                let tr = e.ptr(handle, "transform")?.ok_or_else(|| ShimError::missing("strip transform"))?;
                for (key, amount) in [("offset_x", dx), ("offset_y", dy)] {
                    let old = e.get_json(tr, key)?.as_f64().unwrap_or(0.);
                    e.set_json(tr, key, json!(old + amount))?;
                }
            }
        }
    }
    if let Some(h) = leading { e.set_ptr(ed, "active_strip", Some(h))?; }
    Ok(FINISHED)
}

fn ripple_trim(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    super::sequencer_media::ripple_trim(e, k, t)
}

fn ripple_delete(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    super::sequencer_media::ripple_delete(e, k, t)
}
