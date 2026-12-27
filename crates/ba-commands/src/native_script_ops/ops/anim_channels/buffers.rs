use super::*;

fn active_graph(e: &NativeEngine, t: &Targets, editable: bool) -> Rna<Option<Handle>> {
    let Some(space) = editor(e, t, SPACE_GRAPH) else { return Ok(None); };
    if let Some(curve) = t.member("active_editable_fcurve") { return Ok(Some(curve)); }
    Ok(editor_curve_channels(e, t, space, SPACE_GRAPH, editable, false)?.into_iter().find(|&c| e.value(c).is_ok_and(|v| v.int("flag") & 4 != 0)))
}

pub(super) fn variable_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { active_graph(e, t, true).is_ok_and(|c| c.is_some()) }

pub(super) fn variables<const PASTE: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let Some(curve) = active_graph(e, t, true)? else { return Ok(CANCELLED); };
    let ok = if PASTE { e.editor_paste_driver_variables(curve, operator_bool(k, "replace", false)?)? }
        else { e.editor_copy_driver_variables(curve)? };
    if !ok {
        let error = if PASTE { "No driver variables in the internal clipboard to paste" }
            else if e.value(curve)?.ptr("driver") == 0 { "No driver to copy variables from" }
            else { "No driver variables available to copy" };
        return Err(ShimError::value(error));
    }
    Ok(FINISHED)
}

pub(super) fn button_driver<const PASTE: bool>(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let Some((pointer, prop, index)) = property::button(t) else { return Ok(CANCELLED); };
    let (owner, path) = e.editor_button_path(pointer, prop)?;
    let curve = property::driver_curve(e, owner, &path, index)?;
    let ok = if PASTE { e.editor_paste_driver(pointer, prop, index, curve)? }
        else if let Some(curve) = curve { e.editor_copy_driver(curve)? } else { false };
    if !ok { reports.push(if PASTE { "No driver in the internal clipboard".into() } else { "No driver to copy for this property".into() }); }
    Ok(if ok { FINISHED } else { CANCELLED })
}

pub(super) fn modifiers<const SPACE: i64, const PASTE: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let space = require_space::<SPACE>(e, t)?;
    let active = !PASTE || operator_bool(k, "only_active", SPACE == SPACE_NLA)?;
    let mut parents = Vec::new();
    if SPACE == SPACE_GRAPH {
        if active { parents.extend(active_graph(e, t, PASTE)?); }
        else {
            for curve in editor_curves(e, t, space, SPACE_GRAPH, true)? {
                if curve_selected(e, curve)? { parents.push(curve); }
            }
        }
    } else {
        for (_, track) in nla_edit_tracks(e, t)? {
            for strip in e.collection_items(track, "strips")? {
                if e.value(strip)?.int("flag") & (if active { 1 } else { 2 }) != 0 { parents.push(strip); }
            }
        }
    }
    let ok = if PASTE { e.editor_paste_modifiers(&parents, operator_bool(k, "replace", false)?)? }
        else { e.editor_copy_modifiers(&parents)? };
    if !ok { return Err(ShimError::value(if PASTE { "No F-Modifiers to paste" } else { "No F-Modifiers available to be copied" })); }
    Ok(FINISHED)
}

pub(super) fn ghosts<const CREATE: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require_space::<SPACE_GRAPH>(e, t)?;
    let mut ghosts = Vec::new();
    if CREATE {
        let times = curve_times(e, t, space)?;
        let raw = e.value(views::window(e, t)?)?;
        let start = raw.float("v2d.cur.xmin") as i32;
        let end = raw.float("v2d.cur.xmax") as i32;
        if start < end {
            let scene = t.scene(e)?;
            for curve in editor_curves(e, t, space, SPACE_GRAPH, false)? {
                if !curve_selected(e, curve)? { continue; }
                let color = e.value(curve)?.floats::<3>("color").map(|v| v - 0.07);
                let mapping = views::graph_value_mapping(e, space, curve, scene)?;
                let mut samples = e.editor_fcurve_sample_span(curve, start, end, times.get(curve))?;
                for point in &mut samples { point[1] = mapping(point[1]); }
                ghosts.push((color, samples));
            }
        }
    }
    Ok(if e.editor_set_ghost_curves(space, &ghosts)? || CREATE { FINISHED } else { CANCELLED })
}
