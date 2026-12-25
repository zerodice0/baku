use super::{Op, Rna, Targets, choice, count, object_author::{active, current_collection, flag, place, placement, reject_view_drop, require_active, session_id, text}, object_edit::editable_selection};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "collection.create", keys: &["name"], poll: scene, run: |e, a, t, _| create_group(e, text(a, "name", "")?, &t.selected(e)?) },
    Op { id: "collection.exporter_add", keys: &["name"], poll: editable_collection, run: |e, a, t, _| {
        e.apidata_exporter_new(io_collection(e, t)?, text(a, "name", "")?, None)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.exporter_move", keys: &["direction"], poll: editable_collection, run: |e, a, t, _| {
        let collection = io_collection(e, t)?;
        let direction = choice(a, "direction", "UP", &["UP", "DOWN"])?;
        let row = e.value(collection)?;
        let index = row.int("active_exporter_index").max(0) as usize;
        let destination = if direction == "UP" { index.checked_sub(1) } else { index.checked_add(1) };
        let n = row.list("exporters").count();
        let Some(destination) = destination.filter(|&i| i < n && index < n) else { return Ok("CANCELLED"); };
        e.apidata_exporter_move(collection, index, destination)?;
        e.set_i32(collection, "active_exporter_index", destination as i32)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.exporter_remove", keys: &["index"], poll: |e, t, m| {
        editable_collection(e,t,m) && io_collection(e,t).and_then(|h| e.value(h)).is_ok_and(|c| c.list("exporters").next().is_some())
    }, run: |e, a, t, _| {
        let collection = io_collection(e,t)?;
        let index = count(a, "index", 0, 0, i32::MAX as u32)?;
        let Some(slot) = e.collection_items(collection, "exporters")?.get(index).copied() else { return Ok("CANCELLED"); };
        e.apidata_exporter_remove(collection, slot)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.importer_add", keys: &["name", "filepath", "filter_glob", "relative_path"], poll: |e, t, m| {
        editable_collection(e,t,m) && io_collection(e,t).and_then(|h| e.value(h)).is_ok_and(|v| {
            v.ptr("importer") == 0 && v.list("gobject").next().is_none() && v.list("children").next().is_none()
        })
    }, run: |e, a, t, _| {
        let name = text(a, "name", "")?;
        let path = text(a, "filepath", "")?;
        let _ = text(a, "filter_glob", "")?;
        let _ = flag(a, "relative_path", true)?;
        e.add_collection_importer(io_collection(e,t)?, name, path)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.importer_remove", keys: &[], poll: has_importer, run: |e, _, t, _| {
        e.edit_pending_collection_importer(io_collection(e,t)?, true)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.importer_clear", keys: &[], poll: has_importer, run: |e, _, t, _| {
        e.edit_pending_collection_importer(io_collection(e,t)?, false)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.importer_make_local", keys: &[], poll: |e,t,m| {
        has_importer(e,t,m) && io_collection(e,t).and_then(|h| e.collection_importer_path(h)).is_ok_and(|p| !p.is_empty())
    }, run: |e, _, t, _| {
        e.edit_pending_collection_importer(io_collection(e,t)?, true)?;
        Ok("FINISHED")
    } },
    Op { id: "collection.objects_remove", keys: &["collection"], poll: active, run: |e, a, t, _| remove(e, a, t, "SELECTED") },
    Op { id: "collection.objects_remove_active", keys: &["collection"], poll: active, run: |e, a, t, _| remove(e, a, t, "ACTIVE") },
    Op { id: "collection.objects_remove_all", keys: &[], poll: scene, run: |e, a, t, _| remove(e, a, t, "ALL") },
    Op { id: "object.collection_add", keys: &[], poll: active, run: |e, _, t, _| create_group(e, "", &[require_active(e, t)?]) },
    Op { id: "object.collection_link", keys: &["collection"], poll: active, run: |e, a, t, _| collection_link(e, a, t) },
    Op { id: "object.collection_unlink", keys: &[], poll: can_unlink, run: |e, _, _, _| {
        e.remove(current_collection(e)?)?;
        Ok("FINISHED")
    } },
    Op { id: "object.make_links_scene", keys: &["scene"], poll: active, run: |e, a, t, _| link_scene(e, a, t) },
    Op { id: "object.light_linking_blockers_select", keys: &[], poll: active, run: |e, _, t, _| light_link_select(e, t, "blocker_collection") },
    Op { id: "object.light_linking_receivers_select", keys: &[], poll: active, run: |e, _, t, _| light_link_select(e, t, "receiver_collection") },
    Op { id: "object.collection_instance_add", keys: &["name", "collection", "align", "location", "rotation", "scale", "session_uid", "drop_x", "drop_y"], poll: scene, run: |e, a, _, _| instance(e, a, false) },
    Op { id: "object.collection_external_asset_drop", keys: &["session_uid", "align", "location", "rotation", "scale", "use_instance", "drop_x", "drop_y", "collection"], poll: scene, run: |e, a, _, _| instance(e, a, true) },
    Op { id: "object.light_linking_blocker_collection_new", keys: &[], poll: active, run: |e, _, t, _| light_link(e, t, None, false) },
    Op { id: "object.light_linking_receiver_collection_new", keys: &[], poll: active, run: |e, _, t, _| light_link(e, t, None, true) },
    Op { id: "object.light_linking_blockers_link", keys: &["link_state"], poll: active, run: |e, a, t, _| light_link(e, t, Some(choice(a, "link_state", "INCLUDE", &["INCLUDE", "EXCLUDE"])?), false) },
    Op { id: "object.light_linking_receivers_link", keys: &["link_state"], poll: active, run: |e, a, t, _| light_link(e, t, Some(choice(a, "link_state", "INCLUDE", &["INCLUDE", "EXCLUDE"])?), true) },
];

fn scene(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.active_scene().is_ok() }

pub(super) fn io_collection(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    t.collection.map_or_else(|| current_collection(e), Ok)
}

fn editable_collection(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    io_collection(e,t).and_then(|h| e.value(h)).is_ok_and(|c| {
        c.ptr("id.lib") == 0 && c.ptr("id.override_library") == 0
    })
}

fn has_importer(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable_collection(e,t,mode) && io_collection(e,t).and_then(|h| e.value(h)).is_ok_and(|c| c.ptr("importer") != 0)
}

fn can_unlink(e: &NativeEngine, _: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && current_collection(e).is_ok_and(|c| e.value(c).is_ok_and(|v| {
        v.ptr("id.lib") == 0
            && v.follow("id.override_library").is_none_or(|over| over.ptr("hierarchy_root") == c.old())
            && e.active_scene().and_then(|s| e.ptr(s, "collection")).is_ok_and(|root| root != Some(c))
    }))
}

fn create_group(e: &mut NativeEngine, name: &str, members: &[Handle]) -> Rna<&'static str> {
    let collection = e.create(Kind::Collection, if name.is_empty() { "Collection" } else { name })?;
    for &ob in members { e.link_object(collection, ob)?; }
    Ok("FINISHED")
}

fn all_collections(e: &NativeEngine) -> impl Iterator<Item = Handle> + '_ {
    e.items(Kind::Scene).into_iter().filter_map(|s| e.ptr(s, "collection").ok().flatten())
        .chain(e.items(Kind::Collection))
}

fn member(e: &NativeEngine, collection: Handle, object: Handle) -> Rna<bool> {
    Ok(e.value(collection)?.list("gobject").any(|entry| entry.ptr("ob") == object.old()))
}

pub(super) fn copy_memberships(e: &mut NativeEngine, source: Handle, target: Handle) -> Rna<()> {
    let mut changes = Vec::new();
    for collection in all_collections(e) {
        let has_source = member(e, collection, source)?;
        if has_source != member(e, collection, target)? {
            changes.push((collection, has_source));
        }
    }
    for (collection, link) in changes {
        if link { e.link_object(collection, target)?; } else { e.unlink_object(collection, target)?; }
    }
    Ok(())
}

fn remove(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, mode: &str) -> Rna<&'static str> {
    let members = editable_selection(e, t)?;
    let mut removals = Vec::new();
    if mode == "ALL" {
        for collection in all_collections(e) {
            for &ob in &members {
                if member(e, collection, ob)? { removals.push((collection, ob)); }
            }
        }
    } else {
        let ob = require_active(e, t)?;
        let name = text(a, "collection", "")?;
        let collection = all_collections(e).find(|&c| member(e, c, ob).unwrap_or(false) && (name.is_empty()
            || e.value(c).is_ok_and(|v| v.id_name() == name)));
        let Some(collection) = collection else {
            if name.is_empty() { return Ok("CANCELLED"); }
            return Err(ShimError::value(format!("collection={name:?}: the active object is not in this collection")));
        };
        for ob in members {
            if member(e, collection, ob)? { removals.push((collection, ob)); }
        }
    }
    for (collection, ob) in removals { e.unlink_object(collection, ob)?; }
    Ok("FINISHED")
}

fn collection_link(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let name = text(a, "collection", "")?;
    let object = require_active(e, t)?;
    let collection = e.items(Kind::Collection).into_iter()
        .find(|&c| name.is_empty() || e.value(c).is_ok_and(|v| v.id_name() == name));
    let Some(collection) = collection else {
        if name.is_empty() { return Ok("CANCELLED"); }
        return Err(ShimError::value(format!("collection={name:?}: no eligible collection")));
    };
    if !member(e, collection, object)? { e.link_object(collection, object)?; }
    Ok("FINISHED")
}

fn instance(e: &mut NativeEngine, a: &Map<String, Value>, external: bool) -> Rna<&'static str> {
    reject_view_drop(a)?;
    let _ = text(a, "name", "Collection")?;
    let name = text(a, "collection", "")?;
    let as_instance = flag(a, "use_instance", true)?;
    let collection = match session_id(e, a, Kind::Collection)? {
        Some(collection) => collection,
        None => find_instance_collection(e, name)?,
    };
    if external && !as_instance {
        let parent = current_collection(e)?;
        if parent != collection && !e.collection_items(parent, "children")?.contains(&collection) {
            e.link_child(parent, collection)?;
        }
    } else {
        let p = placement(e, a)?;
        if external {
            let parent = current_collection(e)?;
            if e.collection_items(parent, "children")?.contains(&collection) {
                e.unlink_child(parent, collection)?;
            }
        }
        let label = e.value(collection)?.id_name().to_owned();
        let ob = place(e, &label, None, &p)?;
        e.set_ptr(ob, "instance_collection", Some(collection))?;
        e.set_str(ob, "instance_type", "COLLECTION")?;
    }
    Ok("FINISHED")
}

fn find_instance_collection(e: &NativeEngine, name: &str) -> Rna<Handle> {
    if name.is_empty() {
        e.items(Kind::Collection).into_iter().next().ok_or_else(|| ShimError::missing("no collection to instance"))
    } else { e.find(Kind::Collection, name) }
}

fn link_scene(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let name = text(a, "scene", "")?;
    let active = e.active_scene()?;
    let scene = if name.is_empty() {
        let Some(other) = e.items(Kind::Scene).into_iter().find(|&scene| scene != active) else { return Ok("CANCELLED"); };
        other
    } else { e.find(Kind::Scene, name)? };
    if scene == active { return Ok("CANCELLED"); }
    let collection = e.ptr(scene, "collection")?.ok_or_else(|| ShimError::missing("destination scene collection"))?;
    let members = e.collection_items(collection, "all_objects")?;
    for ob in editable_selection(e, t)? {
        if !members.contains(&ob) { e.link_object(collection, ob)?; }
    }
    Ok("FINISHED")
}

fn light_link_select(e: &mut NativeEngine, t: &Targets, field: &str) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let Some(collection) = e.ptr(ob, field)? else { return Ok("CANCELLED"); };
    let layer = e.view_layer()?;
    let mut selected = e.selected_objects()?;
    for ob in e.collection_items(collection, "all_objects")? {
        if e.api_object_visibility(ob, Some(layer), "selectable", None)? && !selected.contains(&ob) {
            selected.push(ob);
        }
    }
    e.select(&selected, e.active_object())?;
    Ok("FINISHED")
}

fn light_link(e: &mut NativeEngine, t: &Targets, state: Option<&str>, receivers: bool) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let (prefix, path) = if receivers { ("Light", "receiver_collection") } else { ("Shadow", "blocker_collection") };
    let collection = match state.map(|_| e.ptr(ob, path)).transpose()?.flatten() {
        Some(existing) => existing,
        None => {
            let name = format!("{prefix} Linking for {}", e.value(ob)?.id_name());
            let created = e.create(Kind::Collection, &name)?;
            e.set_ptr(ob, path, Some(created))?;
            created
        }
    };
    if let Some(state) = state {
        for target in t.selected(e)? {
            if ob == target { continue; }
            if !member(e, collection, target)? { e.link_object(collection, target)?; }
            let entry = e.collection_items(collection, "collection_objects")?.into_iter()
                .find(|&entry| e.value(entry).is_ok_and(|v| v.ptr("ob") == target.old()))
                .ok_or_else(|| ShimError::missing("light linking collection membership"))?;
            e.apidata_collection_link_state_set(entry, state)?;
        }
    }
    Ok("FINISHED")
}
