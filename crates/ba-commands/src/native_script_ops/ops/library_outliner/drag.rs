use super::*;
use ba_core::dom::outliner_tree::OutlinerTree;
use std::collections::HashSet;

const PASS: &str = "CANCELLED|PASS_THROUGH";

fn modifier(t: &Targets, name: &str) -> bool {
    t.member_value("event").and_then(|event| event.get(name)).and_then(Value::as_bool).unwrap_or(false)
}

fn collection(tree: &OutlinerTree, mut row: usize, include_self: bool) -> Option<Handle> {
    if !include_self { row = tree.rows[row].parent()?; }
    loop {
        if let Some(collection) = tree.rows[row].collection { return Some(collection); }
        row = tree.rows[row].parent()?;
    }
}

fn editable(e: &NativeEngine, h: Handle) -> bool {
    e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0)
}

fn rows(e: &NativeEngine, t: &Targets, tree: &OutlinerTree) -> Option<(usize, Option<(usize, f32)>)> {
    if !t.invoked() { return None; }
    let event = t.member_value("event")?;
    if event.get("source_row").is_some() {
        let source = tree::event_row(tree, t, "source_row")?;
        let y = match event.get("placement").and_then(Value::as_str) {
            Some("BEFORE") => -22., Some("AFTER") => -38., _ => -30.,
        };
        return Some((source, tree::event_row(tree, t, "target_row").map(|i| (i, y))));
    }
    let [x, y] = tree::point(e, t, false)?;
    let source = tree::at_y(tree, y)?;
    let left = tree.rows[source].depth() as f32 * 20.;
    if (left..left + 20.).contains(&x) && !matches!(tree.rows[source].kind(), 39 | 40) { return None; }
    let dest = tree::point(e, t, true).and_then(|[_, y]| tree::at_y(tree, y).map(|i| (i, y)));
    Some((source, dest))
}

fn ids(e: &NativeEngine, tree: &OutlinerTree, source: usize) -> Vec<(Handle, Option<Handle>)> {
    let Some(id) = tree.rows[source].target else { return Vec::new(); };
    if !tree.rows[source].selected() || !matches!(e.kind(id).ok(), Some(Kind::Object | Kind::Collection)) {
        return vec![(id, collection(tree, source, false))];
    }
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut skip = 0;
    for (i, row) in tree.rows.iter().enumerate() {
        if i < skip || !row.selected() || matches!(row.kind(), 39 | 40) { continue; }
        if let Some(id) = row.target.filter(|&h| matches!(e.kind(h).ok(), Some(Kind::Object | Kind::Collection))) {
            if row.collection.is_some() { skip = tree.subtree_end(i); }
            if seen.insert(id) { result.push((id, collection(tree, i, false))); }
        }
    }
    result
}

fn stack_parent(e: &NativeEngine, tree: &OutlinerTree, mut at: usize) -> Option<Handle> {
    loop {
        let row = &tree.rows[at];
        if let Some(target) = row.target && (row.kind() == 14 || row.kind() == 0 && e.kind(target).ok() == Some(Kind::Object)) {
            return Some(target);
        }
        at = row.parent()?;
    }
}

fn stack_drop(e: &mut NativeEngine, tree: &OutlinerTree, source: usize, end: Option<(usize, f32)>) -> Rna<bool> {
    let Some((dest, y)) = end else { return Ok(false); };
    if source == dest { return Ok(false); }
    let row = &tree.rows[source];
    let other = &tree.rows[dest];
    let Some(src) = stack_parent(e, tree, source) else { return Ok(false); };
    let Some(dst) = stack_parent(e, tree, dest) else { return Ok(false); };
    let src_raw = e.value(src)?;
    let dst_raw = e.value(dst)?;
    let src_pose = src_raw.ty() == "bPoseChannel";
    let dst_pose = dst_raw.ty() == "bPoseChannel";
    let owner = if dst_pose { tree.rows.iter().find_map(|r| (r.target == Some(dst)).then_some(r.owner).flatten()).unwrap_or(dst) } else { dst };
    if src_pose != dst_pose || e.value(owner)?.ptr("id.lib") != 0 { return Ok(false); }
    let gp_src = src_raw.int("type") == 30;
    let gp_dst = dst_raw.int("type") == 30;
    let kind = row.kind();
    if matches!(kind, 9 | 10) && gp_src != gp_dst || matches!(kind, 42 | 43) && !(gp_src && gp_dst) { return Ok(false); }
    let base = matches!(kind, 7 | 9 | 42);
    let items = |e: &NativeEngine, parent| match kind {
        7 | 8 => e.constraints(parent),
        9 | 10 => e.modifiers(parent),
        42 | 43 => e.gp_effects(parent),
        _ => Err(ShimError::value("not an Outliner stack row")),
    };
    if src == dst {
        if base || other.kind() != kind { return Ok(false); }
        let hit = (-y - 20.).rem_euclid(20.);
        if (5.0..15.0).contains(&hit) { return Ok(false); }
        let stack = items(e, src)?;
        let Some(from) = stack.iter().position(|&h| Some(h) == row.target) else { return Ok(false); };
        let Some(index) = stack.iter().position(|&h| Some(h) == other.target) else { return Ok(false); };
        let insertion = index + usize::from(hit >= 15.);
        let to = insertion - usize::from(from < insertion);
        match kind {
            8 => e.move_constraint(src, from, to)?,
            10 => { e.move_modifier_partial(src, from, to)?; }
            _ => e.gp_move_effect(src, from, to)?,
        }
    } else {
        let from = if base { items(e, src)? } else { row.target.into_iter().collect() };
        e.transaction(|e| {
            if base {
                for old in items(e, dst)? {
                    match kind {
                        7 => e.remove_constraint(dst, old)?,
                        9 => e.remove_object_modifier(dst, old)?,
                        _ => e.gp_remove_effect(dst, old)?,
                    }
                }
            }
            for item in from {
                match kind {
                    7 | 8 => e.duplicate_rig_constraint(item, &[dst], false)?,
                    9 | 10 => { e.copy_modifier_to_object(src, item, dst)?; }
                    _ => e.outliner_copy_effect(dst, item)?,
                }
            }
            Ok(())
        })?;
    }
    Ok(true)
}

pub(super) fn drop<const OP: u8>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let mut tree = tree::tree(e, t)?;
    let Some((source, end)) = rows(e, t, &tree) else { return Ok(if OP == 0 { PASS } else if OP == 6 && t.invoked() { CANCELLED } else { "PASS_THROUGH" }); };
    if OP == 6 || OP == 0 && matches!(tree.rows[source].kind(), 7..=10 | 42 | 43) {
        if !matches!(tree.rows[source].kind(), 7..=10 | 42 | 43) { return Ok(CANCELLED); }
        return Ok(if stack_drop(e, &tree, source, end)? {
            if OP == 0 { "FINISHED|PASS_THROUGH" } else { FINISHED }
        } else { CANCELLED });
    }
    let mut dragged = ids(e, &tree, source);
    let Some(&(first, _)) = dragged.first() else { return Ok(CANCELLED); };
    let dst = end.and_then(|(i, _)| tree.rows[i].target);
    let target_kind = dst.and_then(|h| e.kind(h).ok());
    let kind = e.kind(first)?;
    let scene = t.scene(e)?;
    if OP == 0 && !tree.rows[source].selected() && matches!(kind, Kind::Object | Kind::Collection) {
        for (i, row) in tree.rows.iter_mut().enumerate() { row.select(i == source); }
        e.outliner_commit_tree(&tree)?;
        e.outliner_sync_selection(&tree)?;
    }
    let shift = modifier(t, "shift");
    let ctrl = modifier(t, "ctrl");
    let alt = modifier(t, "alt");
    let op = if OP != 0 { OP } else if end.is_none() { return Ok("FINISHED|PASS_THROUGH"); }
        else if kind == Kind::Material && target_kind == Some(Kind::Object) { 4 }
        else if kind == Kind::Object && target_kind == Some(Kind::Scene) { 5 }
        else if kind == Kind::Object && target_kind == Some(Kind::Object) && shift && !ctrl { 2 }
        else if kind == Kind::Object && shift && !ctrl { 3 }
        else { 1 };
    let status = match op {
        1 => {
            let Some((index, y)) = end else { return Ok(CANCELLED); };
            let mut relative = None;
            let row = &tree.rows[index];
            let custom = tree::space(e, t).and_then(|h| e.value(h).ok()).is_some_and(|v| v.int("sort_method") == 2);
            let hit = (-y - 20.).rem_euclid(20.);
            let above = hit < 5.;
            let below = hit >= 15.;
            let parent = if !matches!(row.kind(), 39 | 40) && (kind == Kind::Collection && row.collection.is_some() && (above || below)
                || custom && (target_kind == Some(Kind::Object) || row.collection.is_some() && (above || below))) {
                relative = dst.map(|h| (h, below));
                collection(&tree, index, false)
            } else { collection(&tree, index, true) };
            let Some(parent) = parent.filter(|&h| editable(e, h)) else { return Ok(CANCELLED); };
            if ctrl && !shift { for (_, source) in &mut dragged { *source = None; } }
            let siblings = if custom && relative.is_some() {
                row.parent().filter(|&i| tree.rows[i].target.is_some_and(|id| e.kind(id).ok() == Some(Kind::Object)))
                    .map(|p| tree.rows.iter().filter(|row| row.parent() == Some(p)).filter_map(|row| {
                        row.target.filter(|&id| e.kind(id).ok() == Some(Kind::Object))
                    }).collect::<HashSet<_>>())
            } else { None };
            let changed = e.outliner_drop_collection(parent, &dragged, !shift && !ctrl, relative, custom, siblings.as_ref())?;
            if !changed { return Ok(CANCELLED); }
            if row.collection == Some(parent) && row.closed() {
                tree.rows[index].close(false);
                e.outliner_commit_tree(&tree)?;
            }
            FINISHED
        }
        2 => {
            let Some(parent) = dst.filter(|&h| target_kind == Some(Kind::Object) && h != first) else { return Ok(CANCELLED); };
            if kind != Kind::Object || dragged.iter().any(|&(h, _)| e.kind(h).ok() != Some(Kind::Object)) { return Ok(CANCELLED); }
            for (child, _) in dragged {
                if !editable(e, child) { continue; }
                let mut ancestor = Some(parent);
                let mut seen = HashSet::new();
                while let Some(h) = ancestor.filter(|&h| h != child && seen.insert(h)) { ancestor = e.ptr(h, "parent")?; }
                if ancestor.is_none() { e.set_object_parent(child, parent, !alt)?; }
            }
            FINISHED
        }
        3 => {
            if tree::point(e, t, true).is_none() || kind != Kind::Object { return Ok(CANCELLED); }
            for (child, _) in dragged {
                if editable(e, child) && e.kind(child)? == Kind::Object { e.outliner_clear_parent(child, !alt)?; }
            }
            FINISHED
        }
        4 => {
            let Some(object) = dst.filter(|&h| target_kind == Some(Kind::Object) && editable(e, h)) else { return Ok(CANCELLED); };
            if kind != Kind::Material || e.value(first)?.ptr("gp_style") != 0 && e.value(object)?.int("type") != 30 { return Ok(CANCELLED); }
            let len = e.material_slots(object)?.len();
            e.append_empty_material_slot(object)?;
            e.set_material_slot(object, len, Some(first))?;
            FINISHED
        }
        _ => {
            let Some(target) = dst.filter(|&h| target_kind == Some(Kind::Scene) && editable(e, h)) else { return Ok(CANCELLED); };
            if kind != Kind::Object { return Ok(CANCELLED); }
            let root = e.ptr(target, "collection")?.ok_or_else(|| ShimError::missing("no scene collection"))?;
            if e.collection_items(root, "all_objects")?.contains(&first) { return Ok(CANCELLED); }
            let destination = if target == scene { e.outliner_active_collection(scene)? } else { root };
            e.link_object(destination, first)?;
            e.outliner_select_object_in_scene(target, first)?;
            FINISHED
        }
    };
    Ok(if OP == 0 && status == FINISHED { "FINISHED|PASS_THROUGH" } else { status })
}
