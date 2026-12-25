//! Data operations in the Dope Sheet, Graph Editor and NLA Editor.

use super::data_blocks::operator_bool;
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};
use std::collections::HashSet;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const SPACE_GRAPH: i64 = 2;
const SPACE_ACTION: i64 = 12;
const SPACE_NLA: i64 = 13;
const ADS_ONLY_SELECTED: i64 = 1;
const ADS_ONLY_DRIVERS: i64 = 1 << 1;
const ADS_ONLY_NLA: i64 = 1 << 2;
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
];

fn editor(e: &NativeEngine, t: &Targets, ty: i64) -> Option<Handle> {
    t.area_space(e).and_then(|(actual, space)| (actual == ty).then_some(space))
}

fn action_area(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_ACTION).is_some()
}

fn graph_editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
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
    let accepted = ADS_ONLY_SELECTED | ADS_ONLY_DRIVERS | ADS_ONLY_NLA | ADS_SHOW_SUMMARY | ADS_INCLUDE_HIDDEN;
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

fn editor_curves(e: &NativeEngine, t: &Targets, space: Handle, ty: i64, edit: bool) -> Rna<Vec<Handle>> {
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
            if ty == SPACE_GRAPH && (flags & 1 == 0 || group & (1 << 5) != 0)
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
        let bags = e.collection_items(action, "channelbags")?;
        if bags.is_empty() {
            take(e.collection_items(action, "fcurves")?)?;
            continue;
        }
        let data = e.value(ad)?;
        let slot_field = if data.field("slot_handle").is_some() { "slot_handle" } else { "action_slot_handle" };
        let active_slot = data.int(slot_field);
        for bag in bags {
            if e.value(bag)?.int("slot_handle") == active_slot {
                take(e.collection_items(bag, "fcurves")?)?;
            }
        }
    }
    Ok(out)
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
