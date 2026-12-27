use super::*;
use crate::native_script_ops::ops::{object_author::{flag, text}, object_edit::editable_selection};
use std::collections::HashSet;

pub(super) fn outliner_poll(e: &NativeEngine, t: &Targets) -> bool {
    matches!(t.area_space(e), Some((3, space)) if e.value(space).is_ok_and(|v| matches!(v.int("outlinevis"), 0 | 7 | 15)))
}

pub(super) fn move_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    if t.area_space(e).is_some_and(|(ty, _)| ty == 3) { outliner_poll(e, t) } else { object_mode(e, t, mode) }
}

pub(super) fn link_move(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>, moving: bool) -> Rna<&'static str> {
    let objects = match t.area_space(e) {
        Some((3, _)) if t.selected_ids.is_some() => t.selected_ids.iter().flatten().copied().filter(|&h| e.kind(h).is_ok_and(|kind| kind == Kind::Object)).collect(),
        _ => t.selected(e)?,
    };
    if t.invoked() && objects.is_empty() { return Ok("CANCELLED"); }
    let Some(uid) = a.get("collection_uid").and_then(Value::as_u64) else {
        return Ok(if t.invoked() && !a.contains_key("collection_uid") { "FINISHED" } else { "CANCELLED" });
    };
    let scene = t.scene(e)?;
    let Some(mut destination) = e.id_from_session_uid(Kind::Collection, uid) else {
        return Ok("CANCELLED");
    };
    if !editable_collection(e, destination)? { return Ok("CANCELLED"); }
    if flag(a, "is_new", false)? {
        if t.invoked() && !a.contains_key("new_collection_name") { return Ok("INTERFACE"); }
        let name = text(a, "new_collection_name", "")?;
        let child = e.create(Kind::Collection, if name.is_empty() { "Collection" } else { name })?;
        e.link_child(destination, child)?;
        destination = child;
    }
    if !moving && objects.len() == 1 && e.collection_contains_object(destination, objects[0])? {
        return Ok("CANCELLED");
    }
    let source = if moving { e.ptr(scene, "collection")? } else { None };
    e.link_or_move_collection_objects(destination, &objects, source)?;
    let name = e.value(destination)?.id_name();
    warnings.push(if moving { format!("Objects moved to {name}") } else { format!("Objects linked to {name}") });
    Ok("FINISHED")
}

pub(super) fn add_active(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let Some(active) = t.active(e) else { return Ok("CANCELLED"); };
    let master = e.ptr(t.scene(e)?, "collection")?;
    let mut collections = Vec::new();
    for collection in master.into_iter().chain(e.items(Kind::Collection)) {
        if e.collection_contains_object(collection, active)? { collections.push(collection); }
    }
    let mut chosen = None;
    match a.get("collection") {
        Some(Value::String(s)) if s == "All Collections" && collections.len() >= 2 => {},
        Some(Value::String(s)) => {
            chosen = collections.iter().copied().find(|&c| e.value(c).is_ok_and(|v| v.id_name() == s.as_str()));
            if chosen.is_none() { return Err(ShimError::value(format!("unknown collection '{s}'"))); }
        },
        Some(v) => return Err(ShimError::value(format!("collection={v}: expected a collection name"))),
        None => chosen = collections.first().copied(),
    }
    let selection = editable_selection(e, t)?;
    let mut changed = false;
    let mut cycle = false;
    for collection in collections {
        if chosen.is_some_and(|c| c != collection) || !editable_collection(e, collection)? { continue; }
        for &object in &selection {
            if e.collection_contains_object(collection, object)? { continue; }
            if e.object_collection_dependency_cycle(object, collection)? { cycle = true; continue; }
            e.link_object(collection, object)?;
            changed = true;
        }
    }
    if cycle { warnings.push("Skipped some collections because of cycle detected".into()); }
    Ok(status(changed))
}

pub(super) fn remove(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (Some(object), Some(collection)) = (t.active(e), t.collection) else { return Ok("CANCELLED"); };
    if !editable_collection(e, collection)? { return Ok("CANCELLED"); }
    if e.collection_contains_object(collection, object)? { e.unlink_object(collection, object)?; }
    Ok("FINISHED")
}

pub(super) fn select(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(collection) = t.collection else { return Ok("CANCELLED"); };
    let layer = e.view_layer()?;
    let objects = e.collection_items(collection, "all_objects")?;
    let visible = t.member_list("visible_objects").map(|list| list.iter().copied().collect::<HashSet<_>>());
    e.object_select_collection_members(layer, view_space(e, t), &objects, visible.as_ref())?;
    Ok("FINISHED")
}

pub(super) fn light_unlink(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (Some(id), Some(collection)) = (t.id, t.collection) else { return Ok("PASS_THROUGH"); };
    if !editable_collection(e, collection)? { return Ok("CANCELLED"); }
    for scene in e.items(Kind::Scene) {
        if let Some(master) = e.ptr(scene, "collection")? && e.object_collection_contains_collection(master, collection)? {
            return Ok("CANCELLED");
        }
    }
    match e.kind(id)? {
        Kind::Object => {
            if e.collection_contains_object(collection, id)? { e.unlink_object(collection, id)?; }
        }
        Kind::Collection => {
            if e.collection_items(collection, "children")?.contains(&id) { e.unlink_child(collection, id)?; }
        }
        _ => return Ok("CANCELLED"),
    }
    Ok("FINISHED")
}

fn editable_collection(e: &NativeEngine, collection: Handle) -> Rna<bool> {
    let c = e.value(collection)?;
    Ok(c.ty() == "Collection" && c.ptr("id.lib") == 0 && c.ptr("id.override_library") == 0)
}
