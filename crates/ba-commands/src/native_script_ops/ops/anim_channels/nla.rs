use super::*;

pub(super) fn edit<const OP: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let active = operator_bool(k, if OP == 4 { "only_active" } else { "active" }, OP == 4)?;
    let modifier = if OP == 4 && k.contains_key("type") {
        Some(choice(k, "type", "GENERATOR", &["GENERATOR", "FNGENERATOR", "ENVELOPE", "NOISE", "LIMITS", "STEPPED", "SMOOTH"])?)
    } else { None };
    let mut transition_added = false;
    for (ad, track) in nla_edit_tracks(e, t)? {
        match OP {
            0 => { transition_added |= e.nla_strip_add_transitions(ad, track)? != 0; }
            1 => e.nla_strip_ungroup_selected(track)?,
            2 => e.nla_swap_selected(track, reports)?,
            _ => {
                if OP == 3 && active && e.value(track)?.int("flag") & 1 == 0 { continue; }
                for strip in e.collection_items(track, "strips")? {
                    let s = e.value(strip)?;
                    if s.int("flag") & (if active { 1 } else { 2 }) == 0 { continue; }
                    if OP == 3 { e.nla_strip_sync_action_length(strip)?; }
                    else if s.int("type") != 3 {
                        let Some(modifier) = modifier else {
                            let track = e.value(track)?.string("name");
                            return Err(ShimError::value(format!("Modifier could not be added to ({track} : {}) (see console for details)", s.string("name"))));
                        };
                        let handle = e.fmodifier_new(strip, modifier)?;
                        e.editor_activate_fmodifier(strip, handle)?;
                    }
                }
            }
        }
    }
    if OP == 0 && !transition_added {
        return Err(ShimError::value("Needs at least a pair of adjacent selected strips with a gap between them"));
    }
    Ok(FINISHED)
}

pub(super) fn add_objects(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_NLA>(e, t)?;
    e.editor_dopesheet_filter_bits(space, 1 << 25, false)?;
    for object in t.selected(e)? {
        if e.value(object)?.ptr("id.lib") == 0 { e.animation_data_create(object)?; }
    }
    Ok(FINISHED)
}

fn tweak_exit(e: &mut NativeEngine, t: &Targets) -> Rna<()> {
    let scene = t.scene(e)?;
    let mut exited = false;
    for (_, ad) in nla_data(e, t)? {
        if e.value(ad)?.int("flag") & (1 << 2) != 0 {
            e.nla_tweak(ad, false, false)?;
            exited = true;
        }
    }
    if exited { e.editor_animation_set_bits(scene, "flag", 1 << 2, false)?; }
    Ok(())
}

pub(super) fn side(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as f32;
    let left = match choice(k, "mode", "CHECK", &["CHECK", "LEFT", "RIGHT"])? {
        "LEFT" => true, "RIGHT" => false,
        _ => {
            let Some([x, _]) = event_mouse(t) else { return Ok(CANCELLED); };
            view_axis(e.value(views::window(e, t)?)?, true)?.view(x) < frame
        }
    };
    let extend = operator_bool(k, "extend", false)?;
    tweak_exit(e, t)?;
    // Replacing deselects every strip; only those in listed tracks are reselected.
    if !extend {
        for strip in nla_strips(e, t, false)? { e.editor_animation_set_bits(strip, "flag", 2, false)?; }
    }
    for strip in nla_strips(e, t, false)? {
        let v = e.value(strip)?;
        let (start, end) = (v.float("start"), v.float("end"));
        let (min, max) = if left { (-1_048_574., frame + 0.1) } else { (frame - 0.1, 1_048_574.) };
        if nla_strip_in_range(start, end, min, max) {
            let select = !extend || v.int("flag") & 2 == 0;
            e.editor_animation_set_bits(strip, "flag", 2, select)?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn click(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_NLA>(e, t)?;
    let raw = e.value(views::window(e, t)?)?;
    let xaxis = view_axis(raw, true)?;
    let yaxis = view_axis(raw, false)?;
    let [mouse_x, mouse_y] = select::pointer(k, t)?;
    if t.invoked() && operator_bool(k, "use_select_on_click", false)? { return Ok(MODAL_PASS); }
    let x = xaxis.view(mouse_x);
    let y = yaxis.view(mouse_y);
    let top = -23. * (yaxis.view(1.) - yaxis.view(0.)) - 2.;
    let step = if e.value(space)?.int("flag") & 32 != 0 { 18. } else { 26. };
    let rows = channels::rows(e, t, SPACE_NLA, space, true)?;
    let mut hit = None;
    if let Some(track) = (y <= top).then(|| rows.get(((top - y) / step).floor() as usize)).flatten()
        .filter(|row| e.value(row.handle).is_ok_and(|v| v.ty() == "NlaTrack"))
    {
        let mut best = f32::INFINITY;
        let [xmin, xmax] = [xaxis.view(mouse_x - 7.), xaxis.view(mouse_x + 7.)];
        for strip in e.collection_items(track.handle, "strips")? {
            let raw = e.value(strip)?;
            let (a, b) = (raw.float("start"), raw.float("end"));
            if !nla_strip_in_range(a, b, xmin, xmax) { continue; }
            let distance = (a - x).max(x - b).max(0.);
            if distance > best { continue; }
            hit = Some((track.handle, strip));
            if distance == 0. { break; }
            best = distance;
        }
    }
    tweak_exit(e, t)?;
    let extend = operator_bool(k, "extend", false)?;
    let clear = hit.is_some() && !extend || hit.is_none() && operator_bool(k, "deselect_all", false)?;
    let selected = hit.is_some_and(|(_, s)| e.value(s).is_ok_and(|v| v.int("flag") & 2 != 0));
    let wait = clear && selected && operator_bool(k, "wait_to_deselect_others", false)?;
    if clear && !wait {
        for strip in nla_strips(e, t, false)? { e.editor_animation_set_bits(strip, "flag", 3, false)?; }
        channels::select_all(e, t, space, SPACE_NLA, "DESELECT")?;
    }
    if let Some((track, strip)) = hit {
        let select = !extend || !selected;
        for other in nla_strips(e, t, false)? {
            if other != strip { e.editor_animation_set_bits(other, "flag", 1, false)?; }
        }
        if select {
            for row in rows {
                if e.value(row.handle)?.ty() == "NlaTrack" {
                    e.editor_animation_set_bits(row.handle, "flag", 1, row.handle == track)?;
                }
            }
            e.editor_animation_set_bits(track, "flag", 2, true)?;
        }
        e.editor_animation_set_bits(strip, "flag", 3, select)?;
    }
    Ok(if wait { MODAL_PASS } else { FINISHED_PASS })
}
