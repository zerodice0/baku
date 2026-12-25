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
    op!("select_grouped", has_active, select_grouped, "type", "extend", "use_active_channel"),
    op!("strip_color_tag_set", has_editor, color_tag, "color"),
    op!("change_effect_type", has_effect, change_effect, "type"),
    op!("reassign_inputs", has_effect, reassign_inputs),
    op!("movieclip_strip_add", has_editor, add_movieclip, "clip", "frame_start", "channel", "replace_sel", "overlap", "overlap_mode", "move_strips_after_add", "skip_locked_or_muted_channels"),
    op!("strip_modifier_add_node_group", has_active, add_modifier_group, "asset_library_type", "asset_library_identifier", "relative_asset_identifier", "session_uid"),
    op!("select_handles", has_editor, select_handles, "side"),
    op!("select_side_of_frame", has_editor, select_side, "extend", "side"),
    op!("snap", has_editor, snap, "frame", "side", "keep_offset"),
    op!("strip_jump", has_editor, strip_jump, "next", "center"),
    op!("strip_modifier_add", has_active, modifier_add, "type"),
    op!("duplicate_move", has_editor, duplicate_move::<false, false>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_seq_slide"),
    op!("duplicate_move_linked", has_editor, duplicate_move::<false, true>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_seq_slide"),
    op!("preview_duplicate_move", has_editor, duplicate_move::<true, false>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_translate"),
    op!("preview_duplicate_move_linked", has_editor, duplicate_move::<true, true>, "SEQUENCER_OT_duplicate", "TRANSFORM_OT_translate"),
    op!("ripple_delete", has_editor, ripple::<false>, "all_channels", "markers", "clear_ranges"),
    op!("ripple_trim", has_editor, ripple::<true>, "side", "all_channels", "markers", "clear_ranges"),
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
            "EFFECT" => strip.kind & 8 != 0,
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
fn add_movieclip(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let name=operator_string(k,"clip","")?;
    let clip=e.find(ba_core::dom::Kind::MovieClip,name).map_err(|_|ShimError::missing(format!("'clip'={name:?} was not found")))?;
    let replace=operator_bool(k,"replace_sel",true)?;
    let keep_overlap=operator_bool(k,"overlap",false)?;
    let skip=operator_bool(k,"skip_locked_or_muted_channels",false)?;
    let overlap_mode=choice(k,"overlap_mode","SHUFFLE",&["SHUFFLE","RIPPLE","OVERWRITE"])?;
    let mut channel=operator_int(k,"channel",1)?.clamp(1,128);
    let start=operator_int(k,"frame_start",0)?.clamp(-1_048_574,1_048_574);
    let range=[start,start.saturating_add(e.value(clip)?.int("len").max(1) as i32)];
    let previous=strips(e,t)?;
    let ed=editor(e,t)?;
    let blocked=e.collection_items(ed,"channels")?.into_iter().filter_map(|h|e.value(h).ok()).filter(|v|v.int("flag")&3!=0)
        .map(|v|v.int("index") as i32).collect::<std::collections::HashSet<_>>();
    loop {
        let collision=!keep_overlap&&previous.iter().any(|s|s.channel==i64::from(channel)&&s.bounds[0]<range[1]&&range[0]<s.bounds[1]);
        if !collision&&(!skip||!blocked.contains(&channel)){break;}
        if collision&&overlap_mode!="SHUFFLE"{
            return Err(ShimError::unsupported(format!("'overlap_mode'={overlap_mode:?} is unsupported for an overlapping movie clip")));
        }
        if channel==128{return Err(ShimError::range("no available clip strip channel"));}
        channel+=1;
    }
    operator_bool(k,"move_strips_after_add",true)?;
    let strip=e.vse_new_strip(ed,ba_core::dom::vse::NewStrip{name,kind:"MOVIECLIP",channel,start,length:1,source:Some(clip),fit:"ORIGINAL",..Default::default()})?;
    if replace {
        for s in previous.iter().filter(|s|s.selected()){set_selection(e,s,0)?;}
        e.set_ptr(ed,"active_strip",Some(strip))?;
    }
    Ok(FINISHED)
}
fn add_modifier_group(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let strip=active(e,t)?.ok_or_else(||ShimError::missing("no active strip"))?;
    let library=operator_string(k,"asset_library_type","LOCAL")?;
    let identifier=operator_string(k,"asset_library_identifier","")?;
    let relative=operator_string(k,"relative_asset_identifier","")?;
    let uid=operator_int(k,"session_uid",0)?;
    if library!="LOCAL"||!identifier.is_empty(){
        return Err(ShimError::unsupported(format!("'asset_library_type'={library:?}, 'asset_library_identifier'={identifier:?} must identify a local group")));
    }
    let name=relative.strip_prefix("NodeTree/").unwrap_or(relative);
    let n=e.find(ba_core::dom::Kind::ShaderNodeTree,name).map_err(|_|ShimError::missing(format!("'relative_asset_identifier'={relative:?}, 'session_uid'={uid} did not resolve to a local node group")))?;
    if e.value(n)?.int("type")!=1 && e.value(n)?.string("idname")!="CompositorNodeTree"{
        return Err(ShimError::value(format!("'relative_asset_identifier'={relative:?} is not a compositor node group")));
    }
    let modifier=e.vse_modifier_new(strip,name,"COMPOSITOR")?;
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
    let data_keys=["scene","clip","mask","sound"];
    let data=data_keys.into_iter().find_map(|key| (a.ptr(key)!=0).then(||(key,a.ptr(key))));
    let directory=a.follow("data").map(|v|v.string("dir")).filter(|x|!x.is_empty());
    if group=="DATA" && data.is_none() && directory.is_none() {return Ok(CANCELLED);}
    let a_input=[a.ptr("input1"),a.ptr("input2")];
    let mut decisions=Vec::with_capacity(strips.len());
    for s in &strips {
        let item=e.value(s.handle)?;
        let overlap=anchor.bounds[0]<s.bounds[1] && s.bounds[0]<anchor.bounds[1];
        let matched=(!same_channel||s.channel==anchor.channel)&&match group {
            "TYPE"=>s.kind==anchor.kind,
            "DATA"=>s.kind==anchor.kind&&if let Some((key,id))=data{item.ptr(key)==id}else{item.follow("data").map(|x|x.string("dir"))==directory},
            "STRIPS_UNDER_EFFECT"=>a_input.contains(&s.handle.old()),
            "TIME_OVERLAP"=>overlap,
            _=>overlap&&s.kind!=4&&anchor.kind!=4,
        };
        decisions.push(matched);
    }
    for (s,matched) in strips.iter().zip(decisions) {
        if matched||!extend {set_selection(e,s,if matched {SELECT|if extend {s.flag&SELECTION}else{0}}else{0})?;}
    }
    Ok(FINISHED)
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
    if amount != 0 {
        let start = e.get_json(s.handle, "content_start")?.as_f64().unwrap_or(f64::from(s.bounds[0]));
        e.set_json(s.handle, "content_start", json!(start + f64::from(amount)))?;
    }
    Ok(())
}

fn simple_translation(e: &NativeEngine, s: &Strip) -> Rna<()> {
    let v = e.value(s.handle)?;
    if s.kind == 1 || v.ptr("input1") != 0 || v.ptr("connections.first") != 0 {
        return Err(ShimError::unsupported(format!("moving the meta, effect input, or connected strip '{}' is not supported", ba_core::dom::vse::name(v))));
    }
    Ok(())
}

fn gap_insert(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let delta = operator_int(k, "frames", 10)?.max(0);
    if delta == 0 { return Ok(FINISHED); }
    let at = frame(e, t)?;
    let strips = strips(e, t)?;
    let moving = strips.iter().filter(|s| s.bounds[0] >= at);
    for s in moving.clone() { simple_translation(e, s)?; }
    for s in moving { shift(e, s, delta)?; }
    let scene = scene(e, t)?;
    for marker in e.collection_items(scene, "timeline_markers")? {
        if e.value(marker)?.int("frame") >= i64::from(at) {
            e.timeline_marker_offset(marker, delta)?;
        }
    }
    Ok(FINISHED)
}

fn snap(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let to = operator_int(k, "frame", 0)?;
    let index = usize::from(choice(k, "side", "LEFT", &["LEFT", "RIGHT"])? == "LEFT");
    let offset = operator_bool(k, "keep_offset", true)?;
    let strips = strips(e, t)?;
    let moving = |s: &&Strip| s.selected() && s.flag & LOCK == 0;
    let common = if offset {
        let reference = active(e, t)?.and_then(|h| strips.iter().find(|s| s.handle == h));
        reference.or_else(|| strips.iter().find(moving)).map(|s| to.saturating_sub(s.bounds[index]))
    } else { None };
    for s in strips.iter().filter(moving) { simple_translation(e, s)?; }
    for s in strips.iter().filter(moving) {
        match s.flag & (LEFT | RIGHT) {
            LEFT => e.set_json(s.handle, "left_handle", json!(to))?,
            RIGHT => e.set_json(s.handle, "right_handle", json!(to))?,
            _ => shift(e, s, common.unwrap_or_else(|| to.saturating_sub(s.bounds[index])))?,
        }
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
        "BRIGHT_CONTRAST" => "Bright/Contrast", "MASK" => "Mask", "WHITE_BALANCE" => "White Balance",
        "TONEMAP" => "Tone Map", "SOUND_EQUALIZER" => "Sound Equalizer", "COMPOSITOR" => "Compositor",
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

fn ripple_frame(ranges: &[[i32; 2]], frame: i32) -> i32 {
    let mut offset = 0;
    for &[start, end] in ranges {
        if frame <= start { break; }
        offset += end.min(frame) - start;
    }
    frame - offset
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
    if let Some(args) = k.get("SEQUENCER_OT_duplicate") && !args.as_object().is_some_and(Map::is_empty) {
        return Err(ShimError::unsupported(format!("'SEQUENCER_OT_duplicate'={args} is not supported")));
    }
    let [dx, dy, dz] = values;
    if dz != 0. { return Err(ShimError::unsupported(format!("'{transform}.value'={values:?} is a 2D transform"))); }
    let at = frame(e, t)?;
    let ed = editor(e, t)?;
    let strips = strips(e, t)?;
    let mut originals = Vec::new();
    for s in &strips {
        if !s.selected() || PREVIEW && (s.kind == 4 || e.get_json(s.handle, "mute")?.as_bool() == Some(true) || !(s.bounds[0]..s.bounds[1]).contains(&at)) { continue; }
        simple_translation(e, s)?;
        if LINKED && s.kind != 28 {
            return Err(ShimError::unsupported(format!("linked duplication of strip '{}' is only supported for color strips", ba_core::dom::vse::name(e.value(s.handle)?))));
        }
        originals.push(s);
    }
    if originals.is_empty() { return Ok(CANCELLED); }
    let mut copies = Vec::with_capacity(originals.len());
    let old_active = active(e, t)?;
    let mut leading = None;
    let dx_frames = if PREVIEW { 0 } else { dx.round() as i32 };
    let dy_channels = if PREVIEW { 0 } else { dy.round() as i32 };
    let mut occupied = Vec::new();
    if !PREVIEW {
        for s in &originals {
            let [a, b] = s.bounds.map(|p| p.saturating_add(dx_frames).clamp(-1_048_574, 1_048_574));
            let channel = (s.channel + i64::from(dy_channels)).clamp(1, 128);
            for other in strips.iter().filter(|v| v.channel == channel) {
                occupied.push([other.bounds[0] - b + 1, other.bounds[1] - a]);
            }
        }
    }
    let offset = dx_frames.saturating_add(closest_free(occupied));
    for s in originals {
        let handle = e.vse_duplicate(s.handle)?;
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
        if !PREVIEW {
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

fn ripple<const TRIM: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let all_channels = operator_bool(k, "all_channels", true)?;
    let markers = operator_bool(k, "markers", true)?;
    let clear_ranges = operator_bool(k, "clear_ranges", true)?;
    let left = !TRIM || choice(k, "side", "LEFT", &["LEFT", "RIGHT"])? == "LEFT";
    let scene = scene(e, t)?;
    let at = frame(e, t)?;
    let owner = editor(e, t)?;
    let strips = strips(e, t)?;
    let mut removed = std::collections::HashMap::new();
    let mut by_channel = std::collections::HashMap::<i64, Vec<[i32; 2]>>::new();
    let mut ranges = Vec::new();
    for s in strips.iter().filter(|s| s.selected() && (!TRIM || s.flag & LOCK == 0)) {
        let [start, end] = s.bounds;
        let range = if !TRIM { [start, end] } else if left { [start, end.min(at)] } else { [start.max(at), end] };
        if range[0] < range[1] {
            simple_translation(e, s)?;
            removed.insert(s.handle, range);
            let mut gap = range;
            if TRIM && (left && end <= at || !left && start < at && at < end) {
                if let Some(next) = strips.iter().filter(|v| {
                    (!v.selected() || v.flag & LOCK != 0)
                        && (all_channels || s.channel == v.channel)
                        && v.bounds[0] >= end
                }).map(|v| v.bounds[0]).min() {
                    gap[1] = next;
                }
            }
            ranges.push(gap);
            if !all_channels { by_channel.entry(s.channel).or_default().push(gap); }
        }
    }
    if ranges.is_empty() { return Ok(CANCELLED); }
    let ranges = merged_ranges(ranges);
    for channel in by_channel.values_mut() { *channel = merged_ranges(std::mem::take(channel)); }
    let mut retained = Vec::new();
    for s in &strips {
        let cut = removed.get(&s.handle).copied();
        if cut == Some(s.bounds) { continue; }
        let region = if all_channels { &ranges[..] } else { by_channel.get(&s.channel).map_or(&[][..], Vec::as_slice) };
        let [old_start, old_end] = s.bounds;
        let [start, end] = match cut {
            Some(r) if left => [r[1], old_end],
            Some(r) => [old_start, r[0]],
            None => s.bounds,
        };
        if region.iter().any(|&[a, b]| start < b && a < end) {
            return Err(ShimError::unsupported(format!("'clear_ranges'={clear_ranges} with overlapping ripple ranges is not supported")));
        }
        let offset = ripple_frame(region, start) - start;
        if cut.is_some() || offset != 0 { simple_translation(e, s)?; }
        retained.push((s, [start, end], offset));
    }
    for s in &strips {
        if removed.get(&s.handle) == Some(&s.bounds) { e.vse_remove_strip(owner, s.handle)?; }
    }
    for (s, [a, b], offset) in retained {
        if a != s.bounds[0] { e.set_i32(s.handle, "left_handle", a)?; }
        if b != s.bounds[1] { e.set_i32(s.handle, "right_handle", b)?; }
        shift(e, s, offset)?;
    }
    if markers {
        for marker in e.collection_items(scene, "timeline_markers")? {
            let at = e.value(marker)?.int("frame") as i32;
            let offset = ripple_frame(&ranges, at) - at;
            if offset != 0 { e.timeline_marker_offset(marker, offset)?; }
        }
    }
    set_frame(e, t, ripple_frame(&ranges, at))?;
    Ok(FINISHED)
}
