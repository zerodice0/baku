use super::*;
use ba_core::dom::outliner_tree::OutlinerRow;
use std::collections::HashSet;

pub(super) fn editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    matches!(tree::mode(e, t), Some(0 | 7 | 15))
}
pub(super) fn view_layer(e: &NativeEngine, t: &Targets, _: &str) -> bool { tree::mode(e, t) == Some(15) }
pub(super) fn editable_scene(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && t.scene(e).and_then(|h| e.value(h)).is_ok_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0)
}
pub(super) fn inside(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && tree::tree(e, t).is_ok_and(|tree| tree.active().and_then(|i| tree.rows[i].layer_collection).is_some())
}

fn usable_layer(row: &OutlinerRow) -> Option<Handle> {
    (row.kind() == 38).then_some(row.layer_collection).flatten()
}
fn set_of(rows: impl Iterator<Item = Handle>) -> Vec<Handle> {
    let mut seen = HashSet::new();
    rows.filter(|h| seen.insert(*h)).collect()
}

pub(super) fn layer_flag_poll<const BIT: i64, const SET: bool>(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    view_layer(e, t, mode) && tree::tree(e, t).is_ok_and(|tree| {
        tree.selected_rows().filter_map(usable_layer).any(|h| e.value(h).is_ok_and(|v| (v.int("flag") & BIT != 0) != SET))
    })
}

pub(super) fn layer_flag<const BIT: i64, const SET: bool, const RECURSIVE: bool, const OBJECTS: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let targets = set_of(tree.selected_rows().filter_map(usable_layer));
    e.outliner_edit_layer_collections(&targets, BIT, SET, RECURSIVE, OBJECTS)?;
    Ok(FINISHED)
}

pub(super) fn flag_poll<const BIT: i64, const SET: bool>(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && tree::tree(e, t).is_ok_and(|tree| {
        tree.active().and_then(|idx| tree.rows[idx].collection).is_some_and(|h| e.value(h).is_ok_and(|v| {
            v.int("flag") & 32 == 0 && v.ptr("id.lib") == 0 && (v.int("flag") & BIT != 0) != SET
        }))
    })
}

pub(super) fn flag<const BIT: i64, const SET: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let targets = set_of(tree.selected_rows().filter_map(|row| row.collection));
    e.outliner_set_collection_flag(&targets, BIT, SET)?;
    if BIT == 1 && !SET {
        let layers = set_of(tree.selected_rows().filter_map(usable_layer));
        e.outliner_edit_layer_collections(&layers, 128, false, false, false)?;
    }
    Ok(FINISHED)
}

pub(super) fn color(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let color = operator_string(k, "color", "NONE")?;
    if color != "NONE" && !matches!(color.strip_prefix("COLOR_"), Some("01" | "02" | "03" | "04" | "05" | "06" | "07" | "08")) {
        return Err(ShimError::value(format!("invalid collection color {color:?}")));
    }
    let tree = tree::tree(e, t)?;
    for id in set_of(tree.selected_rows().filter_map(|r| r.collection)) {
        if e.value(id).is_ok_and(|v| v.int("flag") & 32 == 0 && v.ptr("id.lib") == 0) {
            e.set_json(id, "color_tag", json!(color))?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn new(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let nested = operator_bool(k, "nested", true)?;
    let rename = operator_bool(k, "rename", true)?;
    let space = tree::space(e, t).ok_or_else(|| ShimError::missing("no Outliner"))?;
    let scene = t.scene(e)?;
    let root = e.ptr(scene, "collection")?.ok_or_else(|| ShimError::missing("no scene collection"))?;
    let editable = |e: &NativeEngine, h: Handle| e.value(h)
        .is_ok_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0);
    if !editable(e, scene) {
        return Err(ShimError::value("Cannot add a new collection to linked/override scene"));
    }
    let mut parent = None;
    if nested {
        let tree = tree::tree(e, t)?;
        let mut row = tree.active();
        while let Some(i) = row && parent.is_none() {
            parent = tree.rows[i].collection;
            row = tree.rows[i].parent();
        }
        if parent.is_none() { parent = Some(e.outliner_active_collection(scene)?); }
    }
    let parent = parent.filter(|&h| editable(e, h)).unwrap_or(root);
    let number = e.collection_items(parent, "children")?.len() + 1;
    let master = e.value(parent)?.int("flag") & 32 != 0;
    let name = if master { format!("Collection {number}") } else { format!("{} {number}", e.value(parent)?.id_name()) };
    let child = e.create(Kind::Collection, &name)?;
    e.link_child(parent, child)?;
    if !master {
        let color = e.get_json(parent, "color_tag")?;
        e.set_json(child, "color_tag", color)?;
    }
    // Blender rebuilds the tree here, selects only the new collection and
    // leaves the active element as the parent of further nested collections.
    let mut tree = tree::built_tree(e, t, space)?;
    if let Some(i) = tree.rows.iter().position(|row| row.collection == Some(child)) {
        if rename { tree.rows[i].set(tree::TEXTBUT, true); }
        for (j, row) in tree.rows.iter_mut().enumerate() { row.select(j == i); }
        e.outliner_commit_tree(&tree)?;
        e.outliner_sync_selection(&tree)?;
        tree::scroll_to_active(e, t, &tree, i)?;
    }
    Ok(FINISHED)
}

pub(super) fn isolate(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let extend = operator_bool(k, "extend", t.invoked() && t.member_value("event").and_then(|v| v.get("shift")).and_then(Value::as_bool).unwrap_or(false))?;
    let tree = tree::tree(e, t)?;
    let targets = if extend { set_of(tree.selected_rows().filter_map(usable_layer)) }
        else { tree.active().and_then(|i| usable_layer(&tree.rows[i])).into_iter().collect() };
    e.outliner_collection_isolate(&targets, extend)?;
    Ok(FINISHED)
}

pub(super) fn objects<const SELECT: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    if !tree.selected_rows().any(|r| r.collection.is_some()) { return Ok(CANCELLED); }
    let layers = set_of(tree.selected_rows().filter_map(usable_layer));
    e.outliner_select_collection_objects(&layers, SELECT)?;
    Ok(FINISHED)
}

pub(super) fn hide(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let unselected = operator_bool(k, "unselected", false)?;
    let tree = tree::tree(e, t)?;
    let mut objects = HashSet::new();
    for i in tree.visible() {
        let row = &tree.rows[i];
        if row.selected() != unselected && row.kind() == 0
            && let Some(object) = row.target.filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "Object"))
        { objects.insert(object.old()); }
    }
    if !unselected {
        let selected = set_of(tree.selected_rows().filter_map(usable_layer));
        e.outliner_edit_layer_collections(&selected, 128, true, false, false)?;
    }
    e.outliner_hide_objects(Some(&objects), true)?;
    Ok(FINISHED)
}

pub(super) fn unhide(e: &mut NativeEngine, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.outliner_unhide_all()?;
    Ok(FINISHED)
}

pub(super) fn hierarchy_delete(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let selected = set_of(tree.selected_rows().filter_map(|r| r.collection));
    e.outliner_delete_collection_hierarchy(&selected)?;
    Ok(FINISHED)
}

pub(super) fn duplicate<const LINKED: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, log: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let scene = t.scene(e)?;
    let master = e.ptr(scene, "collection")?;
    let mut index = 0;
    let mut selected = false;
    while index < tree.rows.len() {
        let i = index;
        index += 1;
        let row = &tree.rows[i];
        let Some(source) = row.collection.filter(|&h| row.selected() && e.value(h).is_ok_and(|v| v.int("flag") & 32 == 0)) else { continue; };
        selected = true;
        index = tree.subtree_end(i);
        let parent = row.parent().and_then(|p| tree.rows[p].collection);
        if let Some(parent) = parent.and_then(|h| if e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0) { Some(h) } else { master }) {
            e.outliner_duplicate_collection(source, parent, LINKED)?;
        } else { log.push(format!("Unable to duplicate '{}': no valid parent collection", row.label)); }
    }
    if !selected { return Err(ShimError::value("No collection selected")); }
    Ok(FINISHED)
}

pub(super) fn link_or_instance<const INSTANCE: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let tree = tree::tree(e, t)?;
    let parent = e.outliner_active_collection(scene)?;
    let v = e.value(parent)?;
    if v.ptr("id.lib") != 0 || v.ptr("id.override_library") != 0 { return Err(ShimError::value("Cannot add to a linked or overridden collection")); }
    let selected = set_of(tree.selected_rows().filter_map(|row| row.collection));
    let mut instances = Vec::new();
    for source in selected {
        if e.value(source)?.int("flag") & 32 != 0 || source == parent { continue; }
        if INSTANCE {
            let mut pending = e.collection_items(source, "children")?;
            let mut visited = HashSet::new();
            let mut contains_parent = false;
            while let Some(child) = pending.pop() {
                if child == parent { contains_parent = true; break; }
                if visited.insert(child) { pending.extend(e.collection_items(child, "children")?); }
            }
            let parent = if contains_parent { e.ptr(scene, "collection")?.unwrap_or(parent) } else { parent };
            instances.push(e.outliner_collection_instance(scene, source, parent)?);
        } else {
            let v = e.value(source)?;
            if let Some(override_) = v.follow("id.override_library") && override_.ptr("hierarchy_root") != source.old() { continue; }
            e.link_child(parent, source)?;
            if e.value(source)?.ptr("id.lib") == 0 { e.set_bool(source, "use_fake_user", false)?; }
        }
    }
    if let Some(&last) = instances.last() { e.select(&[last], Some(last))?; }
    Ok(FINISHED)
}
