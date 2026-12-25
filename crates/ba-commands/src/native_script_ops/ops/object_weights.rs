use super::{Op, Rna, Targets, choice, count, number, object_author::{flag, require_active, text}, object_edit::editable_selection};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use serde_json::{Map, Value};

macro_rules! group {
    ($id:literal, $keys:expr, $poll:ident, $run:expr) => {
        Op { id: concat!("object.vertex_group_", $id), keys: $keys, poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    group!("add", &[], mesh, |e, _, t, _| {
        e.vertex_group_new(require_active(e, t)?, "Group")?;
        Ok("FINISHED")
    }),
    group!("assign", &[], group_edit, |e, _, t, _| assign(e, t, false)),
    group!("assign_new", &[], mesh_edit, |e, _, t, _| assign(e, t, true)),
    group!("copy", &[], has_group, |e, _, t, _| copy(e, t)),
    group!("copy_to_selected", &[], has_group, |e, _, t, _| copy_to_selected(e, t)),
    group!("clean", &["group_select_mode", "limit", "keep_single"], has_group, |e, a, t, _| filter_weights(e, a, t, "CLEAN")),
    group!("levels", &["group_select_mode", "offset", "gain"], has_group, |e, a, t, _| filter_weights(e, a, t, "LEVELS")),
    group!("limit_total", &["group_select_mode", "limit"], has_group, |e, a, t, _| filter_weights(e, a, t, "LIMIT")),
    group!("quantize", &["group_select_mode", "steps"], has_group, |e, a, t, _| filter_weights(e, a, t, "QUANTIZE")),
    group!("move", &["direction"], has_group, |e, a, t, _| move_group(e, a, t)),
    group!("set_active", &["group"], has_group, |e, a, t, _| set_active_group(e, a, t)),
    group!("deselect", &[], group_edit, |e, _, t, _| select(e, t, false)),
    group!("select", &[], group_edit, |e, _, t, _| select(e, t, true)),
    group!("invert", &["group_select_mode", "auto_assign", "auto_remove"], has_group, |e, a, t, _| transform(e, a, t, "INVERT")),
    group!("lock", &["action", "mask"], has_group, |e, a, t, _| lock(e, a, t)),
    group!("mirror", &["mirror_weights", "flip_group_names", "all_groups", "use_topology"], has_group, |e, a, t, _| mirror(e, a, t)),
    group!("normalize", &[], has_group, |e, a, t, _| transform(e, a, t, "NORMALIZE")),
    group!("normalize_all", &["group_select_mode", "lock_active"], has_group, |e, a, t, _| transform(e, a, t, "NORMALIZE_ALL")),
    group!("remove", &["all", "all_unlocked"], has_group, |e, a, t, _| remove(e, a, t)),
    group!("remove_from", &["use_all_groups", "use_all_verts"], group_edit, |e, a, t, _| transform(e, a, t, "REMOVE")),
    group!("sort", &["sort_type"], has_group, |e, a, t, _| sort(e, a, t)),
    Op { id: "object.vertex_weight_copy", keys: &[], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Copy) },
    Op { id: "object.vertex_weight_delete", keys: &["weight_group"], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Delete) },
    Op { id: "object.vertex_weight_normalize_active_vertex", keys: &[], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Normalize) },
    Op { id: "object.vertex_weight_paste", keys: &["weight_group"], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Paste) },
    Op { id: "object.vertex_weight_set_active", keys: &["weight_group"], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Active) },
];

fn mesh(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0))
}
fn mesh_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool { mode == "EDIT" && mesh(e, t, mode) }
fn has_group(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && t.active(e).is_some_and(|ob| e.vertex_group_active_index(ob).is_ok_and(|i| i >= 0))
}
fn group_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool { mode == "EDIT" && has_group(e, t, mode) }

fn vertex_mask(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && (mode == "EDIT" || mode == "WEIGHT_PAINT" && t.active(e).is_some_and(|ob| {
        e.value(ob).is_ok_and(|v| v.follow("data").is_some_and(|m| m.int("editflag") & (1 << 5) != 0))
    }))
}

enum WeightEdit { Copy, Delete, Normalize, Paste, Active }

fn edit_weights(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: WeightEdit) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let groups = e.collection_items(object, "vertex_groups")?;
    let index = a.get("weight_group").map_or(Ok(-1), |v| v.as_i64().filter(|i| (-1..=i32::MAX as i64).contains(i))
        .ok_or_else(|| ShimError::value(format!("weight_group={v}: expected an integer from -1 to {}", i32::MAX))))?;
    if matches!(op, WeightEdit::Active) {
        if index != -1 { e.set_vertex_group_active_index(object, index as i32)?; }
        return Ok("FINISHED");
    }
    if matches!(op, WeightEdit::Delete | WeightEdit::Paste) {
        let group = groups.get(index as usize).ok_or_else(|| ShimError::value("Invalid vertex group index"))?;
        if e.value(*group)?.int("flag") & 1 != 0 { return Err(ShimError::value("Vertex group is locked")); }
    }
    let select = e.mesh_edit_selection(object)?;
    let Some(&[0, vertex]) = select.history.last() else {
        return Ok(if matches!(op, WeightEdit::Normalize | WeightEdit::Delete) { "CANCELLED" } else { "FINISHED" });
    };
    let data = e.value(object)?.follow("data").ok_or_else(|| ShimError::missing("mesh data"))?;
    if data.int("symmetry") & 1 != 0 && !matches!(op, WeightEdit::Delete) {
        return Err(ShimError::unsupported("use_mirror_x=true: mirrored active-vertex weight edits are not supported"));
    }
    let mut mesh = e.mesh_read(object)?;
    if mesh.weights.is_empty() {
        return Ok(if matches!(op, WeightEdit::Normalize) { "CANCELLED" } else { "FINISHED" });
    }
    let subset = e.value(e.active_scene()?)?.follow("tool_settings").map_or(0, |s| s.int("vgroupsubset"));
    let active_group = e.vertex_group_active_index(object)? as u32;
    let includes = |g: u32| subset != 1 || g == active_group;
    if matches!(op, WeightEdit::Copy | WeightEdit::Normalize) && !matches!(subset, 0 | 1) {
        return Err(ShimError::unsupported(format!("tool_settings.vertex_group_subset={subset}: bone filtering is not supported")));
    }
    if matches!(op, WeightEdit::Delete) {
        if let Some(i) = mesh.weights[vertex].iter().position(|&(g, _)| g == index as u32) { mesh.weights[vertex].swap_remove(i); }
    } else if matches!(op, WeightEdit::Normalize) {
        let weights = &mut mesh.weights[vertex];
        let locked = groups.iter().map(|&group| Ok(e.value(group)?.int("flag") & 1 != 0)).collect::<Rna<Vec<_>>>()?;
        if let [(group, weight)] = weights.as_mut_slice() {
            if includes(*group) && !locked[*group as usize] { *weight = 1.0; }
        } else {
            let mut fixed = 0.0f32;
            let mut total = 0.0f32;
            for &(g, w) in weights.iter() {
                if includes(g) {
                    if locked[g as usize] { fixed += w; } else { total += w; }
                }
            }
            if total > 0.0 {
                let scale = (1.0 - fixed).max(0.0) / total;
                for (g, w) in weights {
                    if includes(*g) && !locked[*g as usize] { *w = (*w * scale).min(1.0); }
                }
            }
        }
    } else {
        let src = mesh.weights[vertex].clone();
        for id in select.domain_ids(0).filter(|&i| i != vertex) {
            let out = &mut mesh.weights[id];
            for group in 0..groups.len() as u32 {
                if !(if matches!(op, WeightEdit::Paste) { group == index as u32 } else { includes(group) }) { continue; }
                let weight = src.iter().find_map(|&(g,w)| (g == group).then_some(w));
                if let Some((_, w)) = out.iter_mut().find(|(g,_)| *g == group) { *w = weight.unwrap_or(0.0); }
                else if let Some(w) = weight { out.push((group,w)); }
            }
        }
    }
    e.replace_object_weights(object, &mesh.weights)?;
    Ok("FINISHED")
}

fn active_group(e: &NativeEngine, ob: Handle) -> Rna<(usize, Handle)> {
    let index = e.vertex_group_active_index(ob)? as usize;
    e.collection_items(ob, "vertex_groups")?.get(index).copied().map(|h| (index, h))
        .ok_or_else(|| ShimError::missing("active vertex group"))
}

fn assign(e: &mut NativeEngine, t: &Targets, new: bool) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let selected: Vec<i32> = e.mesh_edit_selection(ob)?.domain_ids(0).map(|i| i as i32).collect();
    let group = if new { e.vertex_group_new(ob, "Group")? } else { active_group(e, ob)?.1 };
    if e.value(group)?.int("flag") & 1 == 0 && !selected.is_empty() {
        let name = e.value(group)?.string("name").to_owned();
        let scene = e.value(e.active_scene()?)?;
        let weight = scene.follow("tool_settings").map_or(1.0, |tools| tools.float("vgroup_weight"));
        e.vertex_group_assign(ob, &name, &selected, &[weight], 0)?;
    }
    Ok("FINISHED")
}

fn copy(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let (group, handle) = active_group(e, ob)?;
    let record = e.value(handle)?;
    let name = format!("{}_copy", record.string("name"));
    let lock = record.int("flag") & 1 != 0;
    let index = e.collection_items(ob, "vertex_groups")?.len() as u32;
    let mut weights = e.mesh_read(ob)?.weights;
    let copy = e.vertex_group_new(ob, &name)?;
    e.set_bool(copy, "lock_weight", lock)?;
    for entries in &mut weights {
        if let Some((_, w)) = entries.iter().find(|(id, _)| *id as usize == group).copied() { entries.push((index, w)); }
    }
    e.replace_object_weights(ob, &weights)?;
    Ok("FINISHED")
}

fn copy_to_selected(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let source = require_active(e, t)?;
    let mesh = e.mesh_read(source)?;
    let groups = e.collection_items(source, "vertex_groups")?.into_iter().map(|g| {
        let value = e.value(g)?;
        Ok((value.string("name").to_owned(), value.int("flag") & 1 != 0))
    }).collect::<Rna<Vec<_>>>()?;
    let active = e.vertex_group_active_index(source)?;
    let source_data = e.ptr(source, "data")?;
    for ob in editable_selection(e, t)? {
        if ob == source || e.value(ob)?.int("type") != 1 || e.ptr(ob, "data")? == source_data { continue; }
        let target = e.mesh_read(ob)?;
        if target.positions.len() != mesh.positions.len() {
            return Err(ShimError::value(format!("{} and {} have different vertex counts", target.name, mesh.name)));
        }
        e.vertex_groups_remove(ob, &[], true)?;
        for (name, locked) in &groups {
            let group = e.vertex_group_new(ob, name)?;
            if *locked { e.set_bool(group, "lock_weight", true)?; }
        }
        e.replace_object_weights(ob, &mesh.weights)?;
        e.set_vertex_group_active_index(ob, active)?;
    }
    Ok("FINISHED")
}

fn set_active_group(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let name = text(a, "group", "")?;
    let index = if name.is_empty() { 0 } else {
        e.mesh_vertex_group_names(ob)?.iter().position(|g| g == name)
            .ok_or_else(|| ShimError::value(format!("group={name:?}: no such vertex group")))?
    };
    e.set_vertex_group_active_index(ob, index as i32)?;
    Ok("FINISHED")
}

fn move_group(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let direction = choice(a, "direction", "UP", &["UP", "DOWN"])?;
    let active = active_group(e, ob)?.0;
    let count = e.collection_items(ob, "vertex_groups")?.len();
    let neighbor = if direction == "UP" { active.checked_sub(1) } else { active.checked_add(1).filter(|&i| i < count) };
    let Some(neighbor) = neighbor else { return Ok("FINISHED"); };
    let mut order: Vec<_> = (0..count).collect();
    order.swap(active, neighbor);
    e.reorder_mesh_vertex_groups(ob, &order)?;
    Ok("FINISHED")
}

fn filter_weights(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let active = active_group(e, ob)?.0 as u32;
    let mode = choice(a, "group_select_mode", "ALL", &["ALL", "ACTIVE", "BONE_SELECT", "BONE_DEFORM"])?;
    if !matches!(mode, "ACTIVE" | "ALL") {
        return Err(ShimError::unsupported(format!("group_select_mode={mode}: armature bone filtering is not supported")));
    }
    let applies = |g| mode == "ALL" || g == active;
    let threshold = if op == "CLEAN" { number(a, "limit", 0.0, 0.0, 1.0)? } else { 0.0 };
    let keep_single = op == "CLEAN" && flag(a, "keep_single", false)?;
    let limit = if op == "LIMIT" { count(a, "limit", 4, 1, 32)? } else { 0 };
    let steps = if op == "QUANTIZE" { count(a, "steps", 4, 1, 1000)? as f32 } else { 1.0 };
    let gain = if op == "LEVELS" { number(a, "gain", 1.0, 0.0, f32::MAX as f64)? } else { 1.0 };
    let offset = if op == "LEVELS" { number(a, "offset", 0.0, -1.0, 1.0)? } else { 0.0 };
    let mut mesh = e.mesh_read(ob)?;
    let selection = domain(e, ob, false)?;
    let mut ranked = Vec::new();
    for (i, entries) in mesh.weights.iter_mut().enumerate() {
        if selection.as_ref().is_some_and(|s| s.flags[0][i] == 0 || s.hidden[0][i] != 0) { continue; }
        match op {
            "CLEAN" => {
                let keep = (keep_single && entries.iter().all(|&(g,w)| applies(g) && w <= threshold))
                    .then(|| entries.first().map(|&(g,_)| g)).flatten();
                entries.retain(|&(g,w)| !applies(g) || w > threshold || keep == Some(g));
            }
            "LEVELS" => for (g,w) in entries { if applies(*g) { *w = ((*w + offset) * gain).clamp(0.0, 1.0); } },
            "QUANTIZE" => for (g,w) in entries { if applies(*g) { *w = (*w * steps).round() / steps; } },
            "LIMIT" if entries.len() > limit => {
                ranked.clear();
                ranked.extend(entries.iter().copied().filter(|&(g,_)| applies(g)));
                if ranked.len() <= limit { continue; }
                ranked.sort_by(|a,b| b.1.total_cmp(&a.1));
                ranked.truncate(limit);
                entries.retain(|&(g,_)| !applies(g) || ranked.iter().any(|&(kept,_)| g == kept));
            }
            _ => {}
        }
    }
    e.replace_object_weights(ob, &mesh.weights)?;
    Ok("FINISHED")
}

fn select(e: &mut NativeEngine, t: &Targets, on: bool) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let group = active_group(e, ob)?.0 as u32;
    let mesh = e.mesh_read(ob)?;
    let topology = ba_core::dom::apimesh::comparison_mesh(&mesh);
    let mut state = e.mesh_edit_selection(ob)?;
    let mut affected = vec![false; mesh.positions.len()];
    for (i, entries) in mesh.weights.iter().enumerate() {
        if state.hidden[0][i] == 0 && entries.iter().any(|&(index, _)| index == group) {
            affected[i] = true;
            state.flags[0][i] = i32::from(on);
        }
    }
    if !on {
        for (i, edge) in topology.edges.iter().enumerate() {
            if edge.iter().any(|&v| affected[v]) { state.flags[1][i] = 0; }
        }
        for (i, face) in topology.faces.iter().enumerate() {
            if face.corners.iter().any(|c| affected[c.vertex]) { state.flags[2][i] = 0; }
        }
    }
    state.reconcile(&topology, e.mesh_select_mode()?);
    e.mesh_write_edit_selection(ob, &state)?;
    Ok("FINISHED")
}

fn domain(e: &NativeEngine, ob: Handle, all: bool) -> Rna<Option<ba_core::bmesh::EditSelection>> {
    let v = e.value(ob)?;
    let mode = v.int("mode");
    let masked = mode == 1 || mode == 8 && v.follow("data").is_some_and(|m| m.int("editflag") & 3 != 0);
    if masked && !all { Ok(Some(e.mesh_edit_selection(ob)?)) } else { Ok(None) }
}

fn transform(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let groups = e.collection_items(ob, "vertex_groups")?;
    let active = active_group(e, ob)?.0;
    let locked: Vec<_> = groups.iter().map(|&g| Ok(e.value(g)?.int("flag") & 1 != 0)).collect::<Rna<_>>()?;
    let group_mode = text(a, "group_select_mode", "ALL")?;
    if !matches!(group_mode, "ALL" | "ACTIVE" | "") {
        return Err(ShimError::unsupported(format!("group_select_mode={group_mode}: selecting groups by bone state")));
    }
    let auto_assign = flag(a, "auto_assign", true)?;
    let auto_remove = flag(a, "auto_remove", true)?;
    let lock_active = flag(a, "lock_active", true)?;
    let all_groups = flag(a, "use_all_groups", false)?;
    let all_verts = flag(a, "use_all_verts", false)?;
    let mut mesh = e.mesh_read(ob)?;
    mesh.weights.resize_with(mesh.positions.len(), Vec::new);
    let selection = domain(e, ob, all_verts)?;
    let considered = |i: usize| selection.as_ref().is_none_or(|s| s.flags[0][i] != 0 && s.hidden[0][i] == 0);
    let active = active as u32;
    if locked[active as usize] && matches!(op, "NORMALIZE" | "INVERT" | "REMOVE") && !all_groups { return Ok("FINISHED"); }
    let max = if op == "NORMALIZE" {
        mesh.weights.iter().enumerate().filter(|(i, _)| considered(*i)).flat_map(|(_, w)| w.iter())
            .filter_map(|&(i, w)| (i == active).then_some(w)).fold(0.0f32, f32::max)
    } else { 0.0 };
    for (i, entries) in mesh.weights.iter_mut().enumerate() {
        if !considered(i) { continue; }
        match op {
            "REMOVE" if all_groups => entries.clear(),
            "REMOVE" => entries.retain(|&(group, _)| group != active),
            "INVERT" => {
                for group in (0..groups.len() as u32).filter(|&g| (group_mode != "ACTIVE" || g == active) && !locked[g as usize]) {
                    if group_mode != "ALL" && group != active || !a.contains_key("group_select_mode") && group != active { continue; }
                    if let Some(j) = entries.iter().position(|&(g, _)| g == group) {
                        entries[j].1 = 1.0 - entries[j].1;
                        if auto_remove && entries[j].1 <= 0.0 { entries.remove(j); }
                    } else if auto_assign { entries.push((group, 1.0)); }
                }
            }
            "NORMALIZE" if max > 0.0 => {
                if let Some(entry) = entries.iter_mut().find(|(g, _)| *g == active) { entry.1 /= max; }
            }
            "NORMALIZE_ALL" => {
                let apply = |g: u32| !locked[g as usize] && !(lock_active && g == active) && (group_mode != "ACTIVE" || g == active);
                let (locked_weight, mut available) = entries.iter().fold((0.0f32, 0.0f32), |(locked, available), &(g, w)| {
                    if apply(g) { (locked, available + w) } else { (locked + w, available) }
                });
                if available > 0.0 {
                    available = (1.0 - locked_weight).max(0.0) / available;
                    for (g, w) in entries { if apply(*g) { *w = (*w * available).min(1.0); } }
                }
            }
            _ => {}
        }
    }
    e.replace_object_weights(ob, &mesh.weights)?;
    Ok("FINISHED")
}

fn lock(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let action = choice(a, "action", "TOGGLE", &["TOGGLE", "LOCK", "UNLOCK", "INVERT"])?;
    let mask = choice(a, "mask", "ALL", &["ALL", "SELECTED", "UNSELECTED", "INVERT_UNSELECTED"])?;
    let ob = require_active(e, t)?;
    let active = active_group(e, ob)?.0;
    let items = e.collection_items(ob, "vertex_groups")?;
    let participates = |i| match mask { "SELECTED" => i == active, "UNSELECTED" => i != active, _ => true };
    let any = items.iter().enumerate().any(|(i, &g)| participates(i) && e.value(g).is_ok_and(|v| v.int("flag") & 1 != 0));
    for (i, group) in items.into_iter().enumerate() {
        if !participates(i) { continue; }
        let locked = e.value(group)?.int("flag") & 1 != 0;
        let mut lock = match action { "TOGGLE" => !any, "LOCK" => true, "UNLOCK" => false, _ => !locked };
        if mask == "INVERT_UNSELECTED" && i != active { lock = !lock; }
        if lock != locked { e.set_bool(group, "lock_weight", lock)?; }
    }
    Ok("FINISHED")
}

fn remove(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let all = flag(a, "all", false)?;
    let unlocked = flag(a, "all_unlocked", false)?;
    let names = if all { Vec::new() } else if unlocked {
        e.collection_items(ob, "vertex_groups")?.into_iter().filter_map(|g| e.value(g).ok())
            .filter(|v| v.int("flag") & 1 == 0).map(|v| v.string("name").to_owned()).collect()
    } else { vec![e.value(active_group(e, ob)?.1)?.string("name").to_owned()] };
    e.vertex_groups_remove(ob, &names, all)?;
    Ok("FINISHED")
}

fn sort(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let sort = choice(a, "sort_type", "NAME", &["NAME", "BONE_HIERARCHY"])?;
    let ob = require_active(e, t)?;
    if sort == "BONE_HIERARCHY" {
        return Err(ShimError::unsupported("sort_type=BONE_HIERARCHY requires armature bone ordering"));
    }
    let names = e.mesh_vertex_group_names(ob)?;
    let mut order: Vec<_> = (0..names.len()).collect();
    order.sort_by(|&a, &b| natural_cmp(&names[a], &names[b]));
    e.reorder_mesh_vertex_groups(ob, &order)?;
    Ok("FINISHED")
}

pub(super) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut a = a.bytes().peekable();
    let mut b = b.bytes().peekable();
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let digits = |first, rest: &mut std::iter::Peekable<std::str::Bytes<'_>>| {
                    std::iter::once(first).chain(std::iter::from_fn(|| rest.next_if(u8::is_ascii_digit))).collect::<Vec<u8>>()
                };
                let (xs, ys) = (digits(x, &mut a), digits(y, &mut b));
                let xs = &xs[xs.iter().take_while(|&&d| d == b'0').count()..];
                let ys = &ys[ys.iter().take_while(|&&d| d == b'0').count()..];
                let order = xs.len().cmp(&ys.len()).then_with(|| xs.cmp(ys));
                if order != Ordering::Equal { return order; }
            }
            (Some(x), Some(y)) => {
                let order = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if order != Ordering::Equal { return order; }
            }
            (x, y) => return x.cmp(&y),
        }
    }
}

pub(super) fn x_mirror(points: &[[f32; 3]]) -> Vec<Option<usize>> {
    use std::collections::HashMap;
    const DIST: f32 = 0.00002;
    let cell = |p: [f32; 3]| p.map(|x| (x / DIST).floor() as i64);
    let mut grid = HashMap::<[i64; 3], Vec<usize>>::new();
    for (i, &p) in points.iter().enumerate() { grid.entry(cell(p)).or_default().push(i); }
    points.iter().map(|&[x, y, z]| {
        let target = glam::Vec3::new(-x, y, z);
        let [a, b, c] = cell(target.to_array());
        let mut best = (DIST * DIST, None);
        for x in [-1, 0, 1] { for y in [-1, 0, 1] { for z in [-1, 0, 1] {
            if let Some(items) = grid.get(&[a.saturating_add(x), b.saturating_add(y), c.saturating_add(z)]) {
                for &i in items {
                    let d = target.distance_squared(glam::Vec3::from_array(points[i]));
                    if d < best.0 || d == best.0 && best.1.is_some_and(|prev| i < prev) { best = (d, Some(i)); }
                }
            }
        } } }
        best.1
    }).collect()
}

fn mirror(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let copy = flag(a, "mirror_weights", true)?;
    let flip = flag(a, "flip_group_names", true)?;
    let all = flag(a, "all_groups", false)?;
    if flag(a, "use_topology", false)? { return Err(ShimError::unsupported("use_topology=true: topology mirror is not supported")); }
    if !copy && !flip { return Ok("FINISHED"); }
    let ob = require_active(e, t)?;
    let active = active_group(e, ob)?.0 as u32;
    let mut mesh = e.mesh_read(ob)?;
    mesh.weights.resize_with(mesh.positions.len(), Vec::new);
    let input = &mesh.weights;
    let selection = domain(e, ob, false)?;
    let mirrored = if flip { e.mirrored_vertex_groups(ob)? } else { (0..mesh.vertex_groups.len() as u32).collect() };
    let mut out = input.clone();
    for (i, j) in x_mirror(&mesh.positions).into_iter().enumerate() {
        let Some(j) = j else { continue; };
        if copy && i == j || selection.as_ref().is_some_and(|s| s.flags[0][i] == 0 || s.hidden[0][i] != 0) { continue; }
        let src = &input[if copy { j } else { i }];
        if all {
            out[i].clear();
            out[i].extend(src.iter().map(|&(g, w)| (mirrored[g as usize], w)));
        } else {
            let to = mirrored[active as usize];
            let weight = src.iter().find(|&&(g, _)| g == active).map(|&(_, w)| w);
            if let Some(slot) = out[i].iter().position(|&(g, _)| g == active) {
                if let Some(weight) = weight { out[i][slot].1 = weight; } else { out[i].remove(slot); }
            } else if let Some(weight) = weight { out[i].push((active, weight)); }
            if active != to {
                for (group, _) in &mut out[i] {
                    if *group == active { *group = to; }
                    else if *group == to { *group = active; }
                }
            }
        }
    }
    e.replace_object_weights(ob, &out)?;
    Ok("FINISHED")
}
