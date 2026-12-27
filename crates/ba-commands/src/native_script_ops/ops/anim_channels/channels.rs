use super::*;
use std::collections::HashMap;

#[derive(Clone, Copy)]
pub(super) struct Row {
    pub handle: Handle,
    pub index: usize,
    pub parent: Option<Handle>,
    pub depth: usize,
    pub key_curve: Option<Handle>,
    pub(super) role: Role,
}

#[derive(Clone, Copy, PartialEq, Eq, Hash)]
pub(super) enum Role { Data, Drivers, Layered, NlaAction, NlaControls, NlaCurve }

#[derive(Default)]
struct ChannelRows {
    rows: Vec<Row>,
    seen: HashSet<(Handle, Option<Handle>, Role)>,
}

impl ChannelRows {
    fn add(&mut self, handle: Handle, parent: Option<Handle>, depth: usize, role: Role, key_curve: Option<Handle>) {
        if self.seen.insert((handle, parent, role)) {
            self.rows.push(Row { handle, index: self.rows.len(), parent, depth, key_curve, role });
        }
    }

    fn owner(&mut self, e: &NativeEngine, owner: Handle, parents: [Option<Handle>; 2], visible: bool) -> Rna<Option<usize>> {
        let mut parent = None;
        let mut depth = 0;
        for handle in parents.into_iter().flatten().chain([owner]) {
            self.add(handle, parent, depth, Role::Data, None);
            if visible {
                let raw = e.value(handle)?;
                if expansion(raw, Role::Data, false).is_some_and(|(field, bit, negative)| (raw.int(field) & bit != 0) == negative) {
                    return Ok(None);
                }
            }
            parent = Some(handle);
            depth += 1;
        }
        Ok(Some(depth))
    }

    fn curves(&mut self, e: &NativeEngine, curves: Vec<Handle>, parent: Option<Handle>, depth: usize, visible: bool, graph: bool) -> Rna<()> {
        for curve in curves {
            let group = e.ptr(curve, "grp")?;
            if let Some(group) = group {
                self.add(group, parent, depth, Role::Data, None);
                let bit = if graph { 1 << 6 } else { 1 << 3 };
                if visible && e.value(group)?.int("flag") & bit == 0 { continue; }
            }
            self.add(curve, group.or(parent), depth + usize::from(group.is_some()), Role::Data, Some(curve));
        }
        Ok(())
    }
}

pub(super) fn expansion(v: ba_blend::Value<'_>, role: Role, graph: bool) -> Option<(&'static str, i64, bool)> {
    if role == Role::NlaAction { return None; }
    Some(match v.ty() {
        "Object" => ("nlaflag", 1 << 10, true), "Scene" => ("flag", 2, true),
        "Mask" => ("flag", 16, false), "GreasePencil" => ("flag", 1, false),
        "GreasePencilLayerTreeGroup" => ("base.flag", 64, false),
        "bAction" => ("flag", 1, true), "ActionSlot" => (slot_field(v), 1, false),
        "bActionGroup" => ("flag", if graph { 1 << 6 } else { 1 << 3 }, false),
        "AnimData" if role == Role::Drivers => ("flag", 1 << 10, true),
        "AnimData" if role == Role::NlaControls => ("flag", 1 << 4, true),
        "AnimData" => ("flag", 1 << 18, false),
        "World" | "Key" | "Light" | "CacheFile" | "Speaker" | "Curves" | "PointCloud" | "Volume" | "bNodeTree" | "FreestyleLineStyle" => ("flag", 1, false),
        "Camera" | "LightProbe" => ("flag", 1 << 6, false), "Curve" => ("flag", 1 << 11, false),
        "Material" => ("flag", 2, false), "ParticleSettings" => ("flag", 8, false),
        "bArmature" => ("flag", 1 << 13, false), "Mesh" | "Tex" => ("flag", 1 << 9, false),
        "MetaBall" => ("flag2", 1, false), "Lattice" => ("flag", 4, false),
        "SpaceAction" => ("ads.flag", 1, true),
        "bGPdata" => ("flag", 4, false),
        _ => return None,
    })
}

fn matching_curves(e: &NativeEngine, filter: &SheetFilter, view: ba_blend::Value<'_>, owner: Handle, mut curves: Vec<Handle>) -> Rna<Vec<Handle>> {
    let mut n = 0;
    for i in 0..curves.len() {
        let curve = curves[i];
        if filter.curve_matches(e, curve, owner, view, false, false)? {
            curves[n] = curve;
            n += 1;
        }
    }
    curves.truncate(n);
    Ok(curves)
}

fn slot_field(r: ba_blend::Value<'_>) -> &'static str { if r.field("slot_flags").is_some() { "slot_flags" } else { "flag" } }

pub(super) fn filter_focus_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| matches!(ty, SPACE_ACTION | SPACE_GRAPH | SPACE_NLA))
}

pub(super) fn filter_focus(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok(PASS); }
    let e = &mut *run.engine;
    let (Some(area), Some((_, space))) = (t.area, t.area_space(e)) else { return Ok(CANCELLED); };
    let Some(region) = e.editor_animation_region(area, 2)? else { return Ok(CANCELLED); };
    let raw = e.value(space)?;
    if raw.follow("ads").or_else(|| raw.field("ads")).is_none() { return Ok(CANCELLED); }
    e.editor_focus_channel_filter(area, region)?;
    Ok(FINISHED)
}

/// Blender's channel list (`ANIMFILTER_LIST_CHANNELS`); `visible` adds `ANIMFILTER_LIST_VISIBLE`.
pub(super) fn rows(e: &NativeEngine, t: &Targets, ty: i64, space: Handle, visible: bool) -> Rna<Vec<Row>> {
    collect_rows(e, t, ty, space, visible, true)
}

/// Whether one F-Curve passes `ANIMFILTER_SEL | ANIMFILTER_LIST_VISIBLE` without listing
/// channels: a collapsed group decides for all of its curves.
pub(super) fn curve_channel_selected(e: &NativeEngine, ty: i64, curve: Handle) -> Rna<bool> {
    if let Some(group) = e.ptr(curve, "grp")? {
        let flags = e.value(group)?.int("flag");
        if flags & if ty == SPACE_GRAPH { 1 << 6 } else { 1 << 3 } == 0 { return Ok(flags & 1 != 0); }
    }
    Ok(e.value(curve)?.int("flag") & 2 != 0)
}

fn collect_rows(
    e: &NativeEngine, t: &Targets, ty: i64, space: Handle, visible: bool, channels: bool,
) -> Rna<Vec<Row>> {
    let s = e.value(space)?;
    let action_mode = ty == SPACE_ACTION && s.int("mode") == 0;
    let shape_mode = ty == SPACE_ACTION && s.int("mode") == 1;
    let graph = ty == SPACE_GRAPH;
    let filter = SheetFilter::new(e, t, space)?;
    let mut out = ChannelRows::default();
    if channels && ty == SPACE_ACTION && (filter.bits & 16 != 0 || s.int("mode") == 6) {
        out.add(space, None, 0, Role::Data, None);
        if filter.flags & 1 != 0 { return Ok(out.rows); }
    }
    if ty == SPACE_ACTION && discrete::only_discrete(e, space)? {
        for row in discrete::channels(e, t, space, &filter, visible, 0)? {
            out.add(row.handle, row.parent, row.depth, Role::Data, None);
        }
        return Ok(out.rows);
    }
    if shape_mode && let Some(ob) = t.active(e)
        && let Some(data) = e.ptr(ob, "data")? && e.value(data)?.ptr("key") != 0
        && let Some(key) = e.ptr(data, "key")? && e.value(key)?.int("type") == 1
    {
        let curves = match e.ptr(key, "adt")? {
            Some(ad) => match e.action_binding_get(ad, false)? {
                Some(action) => animdata_fcurves(e, ad, action)?,
                None => Vec::new(),
            },
            None => Vec::new(),
        };
        let mut paths = HashMap::new();
        for curve in curves {
            if let Some(path) = e.get_json(curve, "data_path")?.as_str() {
                paths.insert(path.to_owned(), curve);
            }
        }
        for block in e.collection_items(key, "key_blocks")?.into_iter().skip(1) {
            let name = e.value(block)?.string("name");
            if filter.name_matches(name) {
                let path = format!("key_blocks[{}].value", Value::String(name.to_owned()));
                out.add(block, None, 0, Role::Data, paths.get(&path).copied());
            }
        }
        return Ok(out.rows);
    }

    for binding in animation_bindings(e, t, space, &filter, true)? {
        let owner = binding.owner;
        let ad = binding.ad;
        let adt = e.value(ad)?;
        let action = e.action_binding_get(ad, false)?;
        if ty == SPACE_NLA {
            let action_row = action.is_some() || filter.bits & ADS_NLA_NO_ACTION == 0;
            let mut tracks = e.collection_items(ad, "nla_tracks")?;
            tracks.retain(|&track| e.value(track).is_ok_and(|v| filter.track_matches(v)));
            if !action_row && tracks.is_empty() { continue; }
            let Some(depth) = out.owner(e, owner, binding.parents, visible)? else { continue; };
            if action_row { out.add(ad, Some(owner), depth, Role::NlaAction, None); }
            for track in tracks.into_iter().rev() { out.add(track, Some(owner), depth, Role::Data, None); }
            continue;
        }
        if graph && s.int("mode") == 1 {
            let curves = matching_curves(e, &filter, s, owner, e.collection_items(ad, "drivers")?)?;
            if curves.is_empty() { continue; }
            let Some(depth) = out.owner(e, owner, binding.parents, visible)? else { continue; };
            out.add(ad, Some(owner), depth, Role::Drivers, None);
            if !visible || adt.int("flag") & (1 << 10) == 0 {
                out.curves(e, curves, Some(ad), depth + 1, visible, graph)?;
            }
            continue;
        }
        if !action_mode && !shape_mode {
            let controls = nla_control_curves(e, ad, s, &filter, false, false)?;
            if !controls.is_empty() {
                if let Some(depth) = out.owner(e, owner, binding.parents, visible)? {
                    out.add(ad, Some(owner), depth, Role::NlaControls, None);
                    if !visible || adt.int("flag") & (1 << 4) == 0 {
                        for (strip, curve) in controls {
                            out.add(curve, Some(strip), depth + 1, Role::NlaCurve, Some(curve));
                        }
                    }
                }
            }
        }
        let Some(action) = action else { continue; };
        let layered = e.value(action)?.int("layer_array_num") != 0;
        if action_mode && layered {
            let slots = if filter.bits & ADS_ONLY_ACTIVE_SLOT == 0 { e.collection_items(action, "slots")? }
                else { e.action_binding_get(ad, true)?.into_iter().collect() };
            let bags = e.collection_items(action, "channelbags")?;
            let users = if filter.has_search() { e.editor_action_slot_users(action)? } else { HashMap::new() };
            for slot in slots {
                let raw = e.value(slot)?;
                out.add(slot, None, 0, Role::Data, None);
                if visible && raw.int(slot_field(raw)) & 1 == 0 { continue; }
                for &bag in &bags {
                    if e.value(bag)?.int("slot_handle") != raw.int("handle") { continue; }
                    let users = users.get(&raw.int("handle")).map(Vec::as_slice).unwrap_or_default();
                    let mut curves = Vec::new();
                    for curve in e.collection_items(bag, "fcurves")? {
                        if filter.slot_curve_matches(e, curve, owner, s, false, false, Some((raw, users)))? {
                            curves.push(curve);
                        }
                    }
                    out.curves(e, curves, Some(slot), 1, visible, graph)?;
                }
            }
            continue;
        }

        let mut curves = matching_curves(e, &filter, s, owner, animdata_fcurves(e, ad, action)?)?;
        if shape_mode {
            curves.retain(|&curve| e.get_json(curve, "data_path").is_ok_and(|path| {
                path.as_str().is_some_and(|p| p == "eval_time" || p.ends_with(".interpolation"))
            }));
        }
        if curves.is_empty() { continue; }
        if action_mode || shape_mode {
            out.curves(e, curves, None, 0, visible, graph)?;
            continue;
        }
        let Some(depth) = out.owner(e, owner, binding.parents, visible)? else { continue; };
        let (expander, role, expanded) = if layered { (ad, Role::Layered, adt.int("flag") & (1 << 18) != 0) }
            else { (action, Role::Data, e.value(action)?.int("flag") & 1 == 0) };
        out.add(expander, Some(owner), depth, role, None);
        if !visible || expanded { out.curves(e, curves, Some(expander), depth + 1, visible, graph)?; }
    }
    if ty == SPACE_ACTION {
        for row in discrete::channels(e, t, space, &filter, visible, 0)? {
            out.add(row.handle, row.parent, row.depth, Role::Data, None);
        }
    }
    Ok(out.rows)
}

pub(super) fn nla_action_row(e: &NativeEngine, t: &Targets, space: Handle, index: i64) -> Rna<Handle> {
    let rows = rows(e, t, SPACE_NLA, space, true)?;
    let Some(row) = rows.get(index as usize) else { return Err(ShimError::value(format!("track_index={index}: no such NLA row"))); };
    if row.role == Role::NlaAction { Ok(row.handle) }
    else { Err(ShimError::value(format!("track_index={index}: row is not an NLA Active Action"))) }
}

fn selection_bits(r: ba_blend::Value<'_>, role: Role) -> Option<(&'static str, i64, i64)> {
    if matches!(role, Role::Drivers | Role::NlaControls) { return None; }
    Some(match r.ty() {
        "FCurve" => ("flag", 2, 4), "bActionGroup" => ("flag", 1, 2), "ActionSlot" => (slot_field(r), 2, 4),
        "NlaTrack" => ("flag", 2, 1), "AnimData" => ("flag", 1 << 14, 1 << 15), "bAction" => ("flag", 2, 0),
        "Object" | "Scene" => ("flag", 1, 0), "KeyBlock" => ("flag", 2, 0),
        "bGPDlayer" => ("flag", 32, 4), "MaskLayer" => ("flag", 32, 0),
        ba_blend::grease_pencil::LAYER | ba_blend::grease_pencil::GROUP => ("base.flag", 4, 0),
        _ => return None,
    })
}

pub(super) fn selected(e: &NativeEngine, row: Row) -> Rna<bool> {
    let v = e.value(row.handle)?;
    if v.ty() == "Object" { return e.object_selected(row.handle); }
    Ok(selection_bits(v, row.role).is_some_and(|(field, b, _)| v.int(field) & b != 0))
}

pub(super) fn active(e: &NativeEngine, row: Row) -> bool {
    e.value(row.handle).is_ok_and(|r| selection_bits(r, row.role).is_some_and(|(field, _, b)| r.int(field) & b != 0))
}

pub(super) fn set_selected(e: &mut NativeEngine, row: Row, set: bool, make_active: Option<bool>) -> Rna<()> {
    let v = e.value(row.handle)?;
    let Some((field, select, focus)) = selection_bits(v, row.role) else { return Ok(()); };
    if v.ty() == "Object" { e.set_object_selected(row.handle, set)?; }
    else {
        let ty = v.ty();
        let gp = ty == ba_blend::grease_pencil::LAYER || ty == ba_blend::grease_pencil::GROUP;
        let mask = ty == "MaskLayer";
        e.editor_animation_set_bits(row.handle, field, select, set)?;
        if gp && make_active == Some(true) {
            e.gp_set_active(e.gp_id(row.handle)?, Some(row.handle))?;
        } else if mask && make_active == Some(true) {
            e.editor_mask_channel_active(row.handle)?;
        }
    }
    if focus != 0 {
        if let Some(on) = make_active { e.editor_animation_set_bits(row.handle, field, focus, on)?; }
    }
    Ok(())
}

pub(super) fn select_all(e: &mut NativeEngine, t: &Targets, space: Handle, ty: i64, action: &str) -> Rna<()> {
    let mut selection = Vec::new();
    let mut seen = HashSet::new();
    for row in rows(e, t, ty, space, false)? {
        let kind = e.value(row.handle)?.ty();
        if !matches!(kind, "FCurve" | "bActionGroup" | "ActionSlot" | "KeyBlock" | "NlaTrack")
            && row.role != Role::NlaAction { continue; }
        if seen.insert(row.handle) {
            selection.push((row, selected(e, row)?));
        }
    }
    let action = if action == "TOGGLE" {
        if selection.iter().any(|(_, on)| *on) { "DESELECT" } else { "SELECT" }
    } else { action };
    e.transaction(|e| {
        for (row, was_selected) in selection {
            let next = match action { "SELECT" => true, "INVERT" => !was_selected, _ => false };
            let clear_active = match e.value(row.handle)?.ty() {
                "bActionGroup" | "NlaTrack" | "AnimData" => Some(false),
                "FCurve" if !next => Some(false),
                _ => None,
            };
            set_selected(e, row, next, clear_active)?;
        }
        Ok(())
    })
}

pub(super) fn delete_selected(e: &mut NativeEngine, t: &Targets, space: Handle, ty: i64) -> Rna<&'static str> {
    if ty == SPACE_ACTION && e.value(space)?.int("mode") == 1 { return Ok(CANCELLED); }
    let visible = rows(e, t, ty, space, true)?;
    let mut slots = HashSet::new();
    let mut slot_order = Vec::new();
    let mut visible_groups = HashMap::new();
    let mut layers = Vec::new();
    for row in visible {
        match e.value(row.handle)?.ty() {
            "ActionSlot" if selected(e, row)? && slots.insert(row.handle) => { slot_order.push(row.handle); }
            "bActionGroup" => { visible_groups.insert(row.handle, (row.parent, selected(e, row)?)); }
            "bGPDlayer" | ba_blend::grease_pencil::LAYER | ba_blend::grease_pencil::GROUP | "MaskLayer"
                if selected(e, row)? => { layers.push(row.handle); }
            _ => {}
        }
    }
    let mut curves = Vec::new();
    let mut groups = HashSet::new();
    let mut group_order = Vec::new();
    let mut seen = HashSet::new();
    for row in collect_rows(e, t, ty, space, false, false)? {
        let Some(curve) = row.key_curve else { continue; };
        if !seen.insert(curve) { continue; }
        let raw = e.value(curve)?;
        let group = e.ptr(curve, "grp")?;
        let group_row = group.and_then(|g| visible_groups.get(&g)).copied();
        let parent = group_row.and_then(|(parent, _)| parent).or(row.parent);
        if parent.is_some_and(|p| slots.contains(&p)) { continue; }
        let whole_group = group_row.is_some_and(|(_, selected)| selected);
        if !whole_group && !curve_channel_selected(e, ty, curve)? { continue; }
        if raw.int("flag") & 8 != 0 || raw.follow("grp").is_some_and(|g| g.int("flag") & 4 != 0) { continue; }
        if let Some(group) = group && groups.insert(group) { group_order.push(group); }
        curves.push((curve, if row.role == Role::NlaCurve { row.parent } else { None }));
    }
    let action = if slots.is_empty() { None } else {
        animation_bindings(e, t, space, &SheetFilter::new(e, t, space)?, false)?
            .first().map(|binding| e.action_binding_get(binding.ad, false)).transpose()?.flatten()
    };
    e.transaction(|e| {
        for layer in layers {
            let Some(ty) = e.value(layer).ok().map(|v| v.ty().to_owned()) else { continue; };
            match ty.as_str() {
                ba_blend::grease_pencil::LAYER | ba_blend::grease_pencil::GROUP => e.gp_remove_node(layer, false)?,
                "MaskLayer" => e.vse_mask_remove(e.gp_id(layer)?, layer)?,
                "bGPDlayer" => e.editor_annotation_channel_delete(layer)?,
                _ => unreachable!(),
            }
        }
        for (curve, strip) in curves {
            if let Some(strip) = strip { e.editor_clear_strip_channel(strip, curve)?; }
            else { e.fcurve_remove_disposable(curve)?; }
        }
        for group in group_order { e.action_editor_remove_empty_group(group)?; }
        if let Some(action) = action {
            for slot in slot_order { e.action_slot_remove(action, slot)?; }
        }
        Ok(FINISHED)
    })
}

fn row_geometry(e: &NativeEngine, t: &Targets) -> Rna<(ViewAxis, f32, f32)> {
    let region = e.value(t.region.ok_or_else(|| ShimError::missing("no animation channels region"))?)?;
    let axis = view_axis(region, false)?;
    let ratio = axis.view(1.) - axis.view(0.);
    let height = match t.area_space(e) {
        Some((SPACE_NLA, space)) if e.value(space)?.int("flag") & (1 << 5) == 0 => 26.,
        _ => 18.,
    };
    // `ANIM_UI_get_first_channel_top` multiplies by the view scale; 1 in a channel region.
    Ok((axis, -23. / ratio - 2., height))
}

pub(super) fn event_index(e: &NativeEngine, t: &Targets) -> Rna<Option<usize>> {
    if !t.invoked() { return Ok(None); }
    let Some(mouse) = event_mouse(t) else { return Ok(None); };
    let (axis, top, step) = row_geometry(e, t)?;
    let y = axis.view(mouse[1]);
    Ok((y <= top).then(|| ((top - y) / step).floor() as usize))
}

pub(super) fn event_row_hit(e: &NativeEngine, t: &Targets, index: usize) -> Rna<bool> { Ok(event_index(e, t)? == Some(index)) }

pub(super) fn box_select(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let (axis, top, height) = row_geometry(e, t)?;
    let min = axis.view(pixel(k, "ymin", 0)? as f32 + 2.);
    let max = axis.view(pixel(k, "ymax", 0)? as f32 - 2.);
    let select = !operator_bool(k, "deselect", false)?;
    let extend = operator_bool(k, "extend", true)?;
    if !extend { select_all(e, t, space, ty, "DESELECT")?; }
    for row in rows(e, t, ty, space, true)? {
        let y = top - row.index as f32 * height;
        if y >= min && y - height <= max {
            let clear = (e.value(row.handle)?.ty() == "bActionGroup").then_some(false);
            set_selected(e, row, select, clear)?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn click(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let Some(i) = event_index(e, t)? else { return Ok(PASS); };
    let rows = rows(e, t, ty, space, true)?;
    let Some(&target) = rows.get(i) else { return Ok(PASS); };
    let extend = operator_bool(k, "extend", false)?;
    let range = ty != SPACE_NLA && operator_bool(k, "extend_range", false)?;
    let children = ty != SPACE_NLA && operator_bool(k, "children_only", false)?;
    if range {
        let anchor = rows.iter().position(|&r| active(e, r)).unwrap_or(i);
        for &row in &rows[anchor.min(i)..=anchor.max(i)] { set_selected(e, row, true, None)?; }
    } else if children {
        let mut descendants = HashSet::from([target.handle]);
        for &row in &rows[i + 1..] {
            if row.depth <= target.depth { break; }
            if row.parent.is_some_and(|p| descendants.contains(&p)) {
                set_selected(e, row, true, None)?;
                descendants.insert(row.handle);
            }
        }
    } else {
        if !extend {
            for &row in &rows { if row.handle != target.handle { set_selected(e, row, false, Some(false))?; } }
        }
        let select = !extend || !selected(e, target)?;
        let ty = e.value(target.handle)?.ty().to_owned();
        if select {
            for &row in &rows {
                if row.handle != target.handle && active(e, row) && e.value(row.handle)?.ty() == ty {
                    let current = selected(e, row)?;
                    set_selected(e, row, current, Some(false))?;
                }
            }
        }
        set_selected(e, target, select, Some(select))?;
    }
    Ok(FINISHED)
}

pub(super) fn select_keys(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let Some(i) = event_index(e, t)? else { return Ok(PASS); };
    let rows = rows(e, t, ty, space, true)?;
    let Some(row) = rows.get(i) else { return Ok(PASS); };
    if ty == SPACE_ACTION && discrete::is_layer(e.value(row.handle)?) {
        let extend = operator_bool(k, "extend", false)?;
        for layer in discrete::layers(e, t, space, false)? {
            if layer == row.handle || !extend {
                e.editor_discrete_select(layer, |_, _, _| Some(layer == row.handle))?;
            }
        }
        return Ok(FINISHED);
    }
    let Some(target) = row.key_curve else { return Ok(PASS); };
    if e.value(target)?.ptr("bezt") != 0 {
        if !operator_bool(k, "extend", false)? {
            for curve in editor_curve_channels(e, t, space, ty, false, false)? {
                if curve != target { e.fcurve_select_keys(curve, Some(false))?; }
            }
        }
        e.fcurve_select_keys(target, Some(true))?;
    }
    Ok(FINISHED)
}

pub(super) fn rename(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let Some(i) = event_index(e, t)? else { return Ok(PASS); };
    let rows = rows(e, t, ty, space, true)?;
    let Some(row) = rows.get(i) else { return Ok(PASS); };
    let v = e.value(row.handle)?;
    if matches!(v.ty(), "FCurve" | "AnimData" | "SpaceAction" | "SpaceIpo") || v.ptr("id.lib") != 0 { return Ok(PASS); }
    e.editor_dopesheet_rename_channel(space, i)?;
    Ok(FINISHED)
}

pub(super) fn expand<const ON: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let all = operator_bool(k, "all", true)?;
    for row in rows(e, t, ty, space, true)? {
        if !all && !selected(e, row)? { continue; }
        let v = e.value(row.handle)?;
        let Some((field, bit, inverted)) = expansion(v, row.role, ty == SPACE_GRAPH) else { continue; };
        e.editor_animation_set_bits(row.handle, field, bit, ON != inverted)?;
    }
    Ok(FINISHED)
}

fn setting(v: ba_blend::Value<'_>, mute: bool) -> Option<(&'static str, i64)> {
    Some(match v.ty() {
        "bActionGroup" => ("flag", if mute { 16 } else { 4 }),
        "FCurve" => ("flag", if mute { 16 } else { 8 }),
        "NlaTrack" => ("flag", if mute { 4 } else { 16 }),
        "bAction" if mute => ("flag", 1 << 9),
        "GreasePencilLayer" | "GreasePencilLayerTreeGroup" => ("base.flag", if mute { 8 } else { 2 }),
        "bGPDlayer" => ("flag", if mute { 64 } else { 2 }),
        "MaskLayer" if !mute => ("flag", 16),
        _ => return None,
    })
}

/// The channels `setflag_anim_channels` changes, as indices into the unfiltered list `all`.
fn setting_targets(
    e: &NativeEngine, t: &Targets, ty: i64, space: Handle, all: &[Row],
) -> Rna<Vec<usize>> {
    // Outside its channel region the Graph Editor ignores the hierarchy.
    let graph_data = ty == SPACE_GRAPH && t.region.and_then(|h| e.value(h).ok()).is_some_and(|r| r.int("regiontype") != 2);
    let shown: HashSet<Handle> = if graph_data {
        editor_curves(e, t, space, ty, false)?.into_iter().collect()
    } else {
        rows(e, t, ty, space, true)?.into_iter().map(|row| row.handle).collect()
    };
    // A selected, collapsed group brings all of its curves; an unselected one none.
    let mut groups = HashMap::new();
    if !graph_data {
        let bit = if ty == SPACE_GRAPH { 1 << 6 } else { 1 << 3 };
        for row in all {
            let v = e.value(row.handle)?;
            if v.ty() == "bActionGroup" && shown.contains(&row.handle) && v.int("flag") & bit == 0 {
                groups.insert(row.handle, v.int("flag") & 1 != 0);
            }
        }
    }
    let mut targets = Vec::new();
    for (i, &row) in all.iter().enumerate() {
        let collapsed = row.parent.and_then(|p| groups.get(&p).copied());
        if let Some(whole) = collapsed {
            if whole { targets.push(i); }
        } else if shown.contains(&row.handle) && e.value(row.handle)?.ty() != "bActionGroup" && selected(e, row)? {
            targets.push(i);
        }
    }
    // A selected group is listed once it holds a listed channel.
    let listed: HashSet<Handle> = targets.iter().filter_map(|&i| all[i].parent).collect();
    for (i, &row) in all.iter().enumerate() {
        if listed.contains(&row.handle) && e.value(row.handle)?.ty() == "bActionGroup" && selected(e, row)? {
            targets.push(i);
        }
    }
    targets.sort_unstable();
    Ok(targets)
}

pub(super) fn settings<const MODE: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let mut mode = choice(k, "mode", ["ENABLE", "DISABLE", "TOGGLE", "TOGGLE"][MODE as usize], &["ENABLE", "DISABLE", "TOGGLE", "INVERT"])?;
    let mute = choice(k, "type", "PROTECT", &["PROTECT", "MUTE"])? == "MUTE";
    let all = rows(e, t, ty, space, false)?;
    let targets = setting_targets(e, t, ty, space, &all)?;
    if mode == "TOGGLE" {
        let mut enabled = false;
        for &i in &targets {
            let v = e.value(all[i].handle)?;
            enabled |= setting(v, mute).is_some_and(|(field, bit)| v.int(field) & bit != 0);
        }
        mode = if enabled { "DISABLE" } else { "ENABLE" };
    }
    let apply = |e: &mut NativeEngine, row: Row| -> Rna<()> {
        let v = e.value(row.handle)?;
        let Some((field, bit)) = setting(v, mute) else { return Ok(()); };
        let on = match mode { "ENABLE" => true, "DISABLE" => false, _ => v.int(field) & bit == 0 };
        e.editor_animation_set_bits(row.handle, field, bit, on)?;
        Ok(())
    };
    e.transaction(|e| {
        for i in targets {
            let row = all[i];
            if setting(e.value(row.handle)?, mute).is_none() { continue; }
            apply(e, row)?;
            // Clearing also reaches the parents; every change reaches the children.
            if mode == "DISABLE" {
                let mut depth = row.depth;
                for &parent in all[..i].iter().rev() {
                    if parent.depth >= depth { continue; }
                    apply(e, parent)?;
                    depth = parent.depth;
                    if depth == 0 { break; }
                }
            }
            for &child in all[i + 1..].iter().take_while(|child| child.depth > row.depth) {
                apply(e, child)?;
            }
        }
        Ok(FINISHED)
    })
}

pub(super) fn group_or_move<const GROUP: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (ty, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    let value = if GROUP { operator_string(k, "name", "")? } else { choice(k, "direction", "DOWN", &["TOP", "UP", "DOWN", "BOTTOM"])? };
    if value.is_empty() { return Ok(FINISHED); }
    let mut action = HashMap::<u64, HashSet<u64>>::new();
    let mut lists = HashMap::<u64, HashSet<u64>>::new();
    let mut annotation = HashMap::<Handle, HashSet<u64>>::new();
    let mut grease = Vec::new();
    let grease_mode = !GROUP && ty == SPACE_ACTION && e.value(space)?.int("mode") == 2;
    for row in rows(e, t, ty, space, !grease_mode)? {
        if !selected(e, row)? { continue; }
        let kind = e.value(row.handle)?.ty();
        if kind == "FCurve" && (GROUP || ty != SPACE_NLA) || !GROUP && matches!(kind, "ActionSlot" | "bActionGroup") {
            action.entry(row.handle.owner()).or_default().insert(row.handle.old());
        } else if !GROUP && kind == "NlaTrack" {
            lists.entry(row.handle.owner()).or_default().insert(row.handle.old());
        } else if grease_mode && kind == "GreasePencilLayer" {
            grease.push(row.handle);
        } else if !GROUP && kind == "bGPDlayer" && let Some(parent) = row.parent {
            annotation.entry(parent).or_default().insert(row.handle.old());
        }
    }
    if grease_mode {
        if value == "TOP" { grease.reverse(); }
        for layer in grease { e.gp_move_node(layer, value, None)?; }
    }
    let reverse = match value { "TOP" => "BOTTOM", "UP" => "DOWN", "DOWN" => "UP", _ => "TOP" };
    for (parent, picked) in annotation { e.editor_move_animation_list(parent, "layers", &picked, reverse)?; }
    for (owner, ad) in animation_data(e, t, space)? {
        if let Some(a) = e.action_binding_get(ad, false)? && let Some(picks) = action.remove(&a.old()) {
            if GROUP { e.editor_group_channels(a, &picks, value)?; }
            else { e.editor_move_channels(a, &picks, value)?; }
        }
        if !GROUP && let Some(picks) = lists.remove(&owner.old()) {
            e.editor_move_animation_list(ad, "nla_tracks", &picks, reverse)?;
        }
        if !GROUP && let Some(picks) = action.remove(&owner.old()) {
            e.editor_move_animation_list(ad, "drivers", &picks, value)?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn clean_empty(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (_, space) = t.area_space(e).ok_or_else(|| ShimError::missing("no animation editor"))?;
    for (owner, ad) in animation_data(e, t, space)? {
        if e.value(owner)?.ptr("id.lib") != 0 { continue; }
        let adt = e.value(ad)?;
        if adt.ptr("drivers.first") != 0 || adt.list("nla_tracks").any(|tr| tr.ptr("strips.first") != 0) { continue; }
        if let Some(a) = e.action_binding_get(ad, false)? && !animdata_fcurves(e, ad, a)?.is_empty() { continue; }
        e.editor_action_clear_empty_data(owner, ad)?;
    }
    Ok(FINISHED)
}
