use super::*;

fn owner(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    let Some(object) = t.active(e) else { return Ok(None); };
    if let Some(space) = editor(e, t, SPACE_ACTION) {
        return match e.value(space)?.int("mode") {
            0 => Ok(Some(object)),
            1 => e.ptr(object, "data")?.map(|data| e.ptr(data, "key")).transpose().map(Option::flatten),
            _ => Ok(None),
        };
    }
    Ok(Some(object))
}

fn data(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    owner(e, t)?.map(|h| e.ptr(h, "adt")).transpose().map(Option::flatten)
}

pub(super) fn active_action(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let space = editor(e, t, SPACE_ACTION);
    space.and_then(|s| e.ptr(s, "action").ok().flatten())
        .or_else(|| data(e, t).ok().flatten().and_then(|ad| e.action_binding_get(ad, false).ok().flatten()))
}

pub(super) fn has_action(e: &NativeEngine, t: &Targets, _: &str) -> bool { active_action(e, t).is_some() }

pub(super) fn replace_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).and_then(|ob| e.ptr(ob, "adt").ok().flatten())
        .and_then(|ad| e.action_binding_get(ad, false).ok().flatten()).is_some()
}

pub(super) fn replace<const MODE: u8>(e: &mut NativeEngine, k: &Map<String, Value>, _: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let find = |name| -> Rna<Option<Handle>> {
        let Some(value) = k.get(name) else { return Ok(None); };
        let uid = value.as_u64().filter(|&n| n < 1_u64 << 53)
            .ok_or_else(|| ShimError::value(format!("{name} expects an exactly representable unsigned integer")))?;
        Ok(e.id_from_session_uid(Kind::Action, uid))
    };
    let name = |action: Option<Handle>| -> Rna<String> {
        Ok(action.map(|a| e.value(a).map(|v| v.id_name().to_owned())).transpose()?
            .unwrap_or_else(|| "Invalid UID".into()))
    };
    let old = find("old_session_uid")?;
    let (old, explicit) = if MODE == 0 {
        let new = find("new_session_uid")?;
        let (Some(old), Some(new)) = (old, new) else {
            return Err(ShimError::value(format!("Invalid old/new Action pair ('{}' / '{}')", name(old)?, name(new)?)));
        };
        if old == new {
            return Err(ShimError::value(format!("Cannot replace Action with itself ('{}')", name(Some(old))?)));
        }
        (old, Some(new))
    } else { (old.ok_or_else(|| ShimError::value("Invalid UID for old Action"))?, None) };
    let new = match explicit {
        Some(new) => new,
        None if MODE == 1 => e.copy_id(old)?,
        None => {
            let slots = e.collection_items(old, "slots")?;
            let new = e.create(Kind::Action, "Action")?;
            for slot in slots {
                let ty = e.get_json(slot, "target_id_type")?;
                let name = e.get_json(slot, "name_display")?;
                let ty = ty.as_str().unwrap_or("UNSPECIFIED");
                let name = name.as_str().unwrap_or("");
                e.action_slot_new(new, ty, name)?;
            }
            new
        }
    };
    e.editor_replace_active_actions(old, new, reports)?;
    Ok(FINISHED)
}

pub(super) fn new_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    if button_action(e, t).is_some() { return true; }
    if nla_area(e, t, mode) {
        return t.scene(e).and_then(|s| e.value(s)).is_ok_and(|r| r.int("flag") & 4 == 0);
    }
    action_area(e, t, mode) && owner(e, t).is_ok_and(|h| h.is_some())
        && data(e, t).is_ok_and(|a| a.and_then(|h| e.value(h).ok()).is_none_or(|r| r.int("flag") & 4 == 0))
}

fn button_action(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    let h = t.member("button_pointer")?;
    let prop = t.member_value("button_prop")?.as_str()?;
    (prop == "action" && e.value(h).is_ok_and(|r| matches!(r.ty(), "AnimData" | "SpaceAction" | "NlaStrip"))).then_some(h)
}

pub(super) fn new_action(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let button = button_action(e, t);
    let ad = match button {
        Some(h) if e.value(h)?.ty() == "AnimData" => Some(h),
        Some(h) if e.value(h)?.ty() == "NlaStrip" => None,
        _ => data(e, t)?,
    };
    let old = match button {
        Some(h) if e.value(h)?.ty() == "SpaceAction" => e.ptr(h, "action")?,
        Some(h) => e.action_binding_get(h, false)?,
        None => ad.map(|a| e.action_binding_get(a, false)).transpose()?.flatten(),
    };
    if old.is_some() && let Some(ad) = ad { e.nla_stash_active_action(ad)?; }
    let action = if let Some(old) = old { e.copy_id(old)? } else { e.create(Kind::Action, "Action")? };
    if let Some(button) = button {
        if e.value(button)?.ty() == "SpaceAction" {
            let ad = match ad {
                Some(ad) => ad,
                None => e.animation_data_create(owner(e, t)?.ok_or_else(|| ShimError::missing("no active action owner"))?)?,
            };
            e.action_binding_set(ad, Some(action), false)?;
            e.set_ptr(button, "action", Some(action))?;
        } else { e.action_binding_set(button, Some(action), false)?; }
    }
    Ok(FINISHED)
}

pub(super) fn push_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    action_area(e, t, mode) && data(e, t).ok().flatten().is_some_and(|d| e.value(d).is_ok_and(|r| r.ptr("action") != 0 && r.int("flag") & 4 == 0))
}

pub(super) fn stash_create_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    action_area(e, t, mode) && (new_poll(e, t, mode) || t.scene(e).and_then(|s| e.value(s)).is_ok_and(|r| r.int("flag") & 4 == 0)
        && editor(e, t, SPACE_ACTION).and_then(|s| e.value(s).ok()).is_some_and(|s| matches!(s.int("mode"), 0 | 1))
        && owner(e, t).ok().flatten().is_none())
}

pub(super) fn unlink_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    owner(e, t).ok().flatten().is_some_and(|h| e.value(h).is_ok_and(|r| r.ptr("id.lib") == 0))
        && data(e, t).ok().flatten().is_some_and(|d| e.value(d).is_ok_and(|r| r.ptr("action") != 0))
}

pub(super) fn lifecycle<const MODE: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let Some(owner) = owner(e, t)? else { return Ok(CANCELLED); };
    let ad = if let Some(ad) = e.ptr(owner, "adt")? { ad } else if MODE == 2 { e.animation_data_create(owner)? } else { return Ok(CANCELLED); };
    let old = e.action_binding_get(ad, false)?;
    match MODE {
        0 => {
            if let Some(action) = old {
                if !animdata_fcurves(e, ad, action)?.is_empty() { e.nla_push_active_action(ad, action)?; }
            }
        }
        1 | 2 => {
            if MODE == 1 { operator_bool(k, "create_new", true)?; }
            let added = if old.is_some() { e.nla_stash_active_action(ad)? } else { true };
            if !added { reports.push("Action+Slot has already been stashed".into()); }
            let action = if MODE == 2 && added { Some(e.create(Kind::Action, "Action")?) } else { None };
            e.action_binding_set(ad, action, false)?;
        }
        _ => e.nla_unlink_active_action(ad, operator_bool(k, "force_delete", false)?)?,
    }
    Ok(FINISHED)
}

pub(super) fn local_markers_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    editor(e, t, SPACE_ACTION).and_then(|s| e.value(s).ok()).is_some_and(|s| s.int("flag") & (1 << 6) == 0)
        && active_action(e, t).is_some()
        && t.scene(e).and_then(|s| e.value(s)).is_ok_and(|s| s.follow("toolsettings").is_none_or(|ts| ts.int("lock_markers") == 0)
            && s.list("markers").any(|m| m.int("flag") & 1 != 0))
}

pub(super) fn local_markers(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(action) = active_action(e, t) else { return Ok(CANCELLED); };
    let space = require_space::<SPACE_ACTION>(e, t)?;
    e.editor_selected_markers_to_action(t.scene(e)?, action)?;
    e.editor_animation_set_bits(space, "flag", 1 << 6, true)?;
    Ok(FINISHED)
}

pub(super) fn move_slots(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let Some((ty, space)) = t.area_space(e) else { return Ok(CANCELLED); };
    let mut slots = Vec::new();
    let mut seen = HashSet::new();
    let mut actions = Vec::new();
    if ty == SPACE_ACTION && e.value(space)?.int("mode") == 0 {
        actions.extend(active_action(e, t));
    } else {
        for (_, ad) in animation_data(e, t, space)? {
            if let Some(action) = e.action_binding_get(ad, false)? { actions.push(action); }
        }
    }
    for action in actions {
        for slot in e.collection_items(action, "slots")? {
            if e.get_json(slot, "select")?.as_bool() == Some(true) && seen.insert(slot) { slots.push((action, slot)); }
        }
    }
    if slots.is_empty() { reports.push("None of the selected channels is an Action Slot".into()); return Ok(CANCELLED); }
    let name = if slots.len() == 1 {
        let label = e.get_json(slots[0].1, "name_display")?;
        format!("{}Action", label.as_str().unwrap_or(""))
    } else { "CombinedAction".into() };
    let target = e.create(Kind::Action, &name)?;
    let layer = e.action_layer_new(target, "Layer")?;
    e.action_strip_new(layer, "KEYFRAME")?;
    for (action, slot) in slots { e.merge_action_slot(action, slot, target)?; }
    Ok(FINISHED)
}
