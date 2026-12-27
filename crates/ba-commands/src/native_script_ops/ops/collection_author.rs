use super::{Op, Rna, Targets, choice, count, object_author::{active, active_editable, current_collection, drop_location, flag, place, placement, require_active, session_id, text}, object_edit::editable_selection, object_transform::matrix};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "collection.create", keys: &["name"], poll: object_mode, run: |e, a, t, _| create_group(e, text(a, "name", "")?, &t.selected(e)?) },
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
    Op { id: "collection.objects_remove_all", keys: &[], poll: object_mode, run: |e, a, t, _| remove(e, a, t, "ALL") },
    Op { id: "object.collection_add", keys: &[], poll: active, run: |e, _, t, _| create_group(e, "", &[require_active(e, t)?]) },
    Op { id: "object.collection_link", keys: &["collection"], poll: active, run: |e, a, t, _| collection_link(e, a, t) },
    Op { id: "object.collection_unlink", keys: &[], poll: can_unlink, run: |e, _, _, _| {
        e.remove(current_collection(e)?)?;
        Ok("FINISHED")
    } },
    Op { id: "object.make_links_scene", keys: &["scene"], poll: |_, _, _| true, run: |e, a, t, _| link_scene(e, a, t) },
    Op { id: "object.light_linking_blockers_select", keys: &[], poll: active_editable, run: |e, _, t, _| light_link_select(e, t, "blocker_collection") },
    Op { id: "object.light_linking_receivers_select", keys: &[], poll: active_editable, run: |e, _, t, _| light_link_select(e, t, "receiver_collection") },
    Op { id: "object.collection_instance_add", keys: &["name", "collection", "align", "location", "rotation", "scale", "session_uid", "drop_x", "drop_y"], poll: object_mode, run: |e, a, t, _| instance(e, a, t, false) },
    Op { id: "object.collection_external_asset_drop", keys: &["session_uid", "align", "location", "rotation", "scale", "use_instance", "drop_x", "drop_y", "collection"], poll: scene, run: |e, a, t, _| instance(e, a, t, true) },
    Op { id: "object.light_linking_blocker_collection_new", keys: &[], poll: active_editable, run: |e, _, t, _| light_link(e, t, None, false) },
    Op { id: "object.light_linking_receiver_collection_new", keys: &[], poll: active_editable, run: |e, _, t, _| light_link(e, t, None, true) },
    Op { id: "object.light_linking_blockers_link", keys: &["link_state"], poll: active_editable, run: |e, a, t, _| light_link(e, t, Some(choice(a, "link_state", "INCLUDE", &["INCLUDE", "EXCLUDE"])?), false) },
    Op { id: "object.light_linking_receivers_link", keys: &["link_state"], poll: active_editable, run: |e, a, t, _| light_link(e, t, Some(choice(a, "link_state", "INCLUDE", &["INCLUDE", "EXCLUDE"])?), true) },
];

fn scene(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.active_scene().is_ok() }
/// `ED_operator_objectmode`: an editable scene with no object in a mode.
fn object_mode(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.scene(e).is_ok_and(|s| e.value(s).is_ok_and(|v| v.ptr("id.lib") == 0))
}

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

fn instance(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, external: bool) -> Rna<&'static str> {
    // The add operator looks the collection up by `name`, the drop operator by its
    // `session_uid`; both fall back to the `collection` enum.
    let name = text(a, "name", "")?;
    let item = text(a, "collection", "")?;
    let as_instance = flag(a, "use_instance", true)?;
    let collection = match session_id(e, a, Kind::Collection)? {
        Some(collection) => collection,
        None => match (!name.is_empty()).then(|| e.find(Kind::Collection, name).ok()).flatten() {
            Some(collection) => collection,
            None => find_instance_collection(e, item)?,
        },
    };
    let mut p = placement(e, a, t)?;
    if !a.contains_key("location") && let Some(location) = drop_location(e, a, t)? {
        p.location = Some(serde_json::json!(location));
    }
    let editable = current_collection(e)?;
    activate_acyclic_layer(e, collection)?;
    if external && !as_instance {
        return drop_objects(e, t, collection, &p);
    }
    if external {
        if e.collection_items(editable, "children")?.contains(&collection) {
            e.unlink_child(editable, collection)?;
        }
        p.scale = None;
    }
    let label = e.value(collection)?.id_name().to_owned();
    let ob = place(e, &label, None, &p)?;
    e.set_ptr(ob, "instance_collection", Some(collection))?;
    e.set_str(ob, "instance_type", "COLLECTION")?;
    Ok("FINISHED")
}

/// `BKE_collection_cycle_find`'s instancing half: does `tree` hold an object
/// instancing `ancestor`, or the collection that contains it?
fn instances(e: &NativeEngine, tree: Handle, ancestor: Handle) -> Rna<bool> {
    for ob in e.collection_items(tree, "objects")? {
        if let Some(instanced) = e.ptr(ob, "instance_collection")? && (instanced == ancestor || instanced == tree) {
            return Ok(true);
        }
    }
    for child in e.collection_items(tree, "children")? {
        if instances(e, child, ancestor)? { return Ok(true); }
    }
    Ok(false)
}

/// Move the active layer collection up until linking an instance of `collection`
/// into it cannot create a dependency cycle (`collection_add_info_get_from_op`).
fn activate_acyclic_layer(e: &mut NativeEngine, collection: Handle) -> Rna<()> {
    fn path_to(e: &NativeEngine, path: &mut Vec<Handle>, target: Handle) -> Rna<bool> {
        let Some(&node) = path.last() else { return Ok(false); };
        if node == target { return Ok(true); }
        for child in e.collection_items(node, "children")? {
            path.push(child);
            if path_to(e, path, target)? { return Ok(true); }
            path.pop();
        }
        Ok(false)
    }
    let view_layer = e.view_layer()?;
    let Some(root) = e.ptr(view_layer, "layer_collection")? else { return Ok(()); };
    let Some(active) = e.apidata_layer_collection(view_layer)? else { return Ok(()); };
    let mut path = vec![root];
    if !path_to(e, &mut path, active)? { return Ok(()); }
    let mut depth = path.len();
    'climb: while depth > 1 {
        let Some(here) = e.ptr(path[depth - 1], "collection")? else { break; };
        let mut cycle = instances(e, collection, here)?;
        for &node in &path[..depth] {
            cycle |= e.ptr(node, "collection")? == Some(collection);
        }
        if !cycle { break; }
        // Excluded or hidden parents are skipped.
        loop {
            depth -= 1;
            if depth <= 1 { break 'climb; }
            let layer = e.value(path[depth - 1])?;
            if layer.int("flag") & ((1 << 4) | (1 << 7)) == 0 { break; }
        }
    }
    if depth != path.len() {
        e.set_ptr(view_layer, "active_layer_collection", Some(path[depth - 1]))?;
    }
    Ok(())
}

/// The non-instancing drop: move the selected objects by the drop transform.
fn drop_objects(e: &mut NativeEngine, t: &Targets, collection: Handle, p: &super::Placement) -> Rna<&'static str> {
    use glam::{EulerRot, Mat4, Quat, Vec3};
    if e.value(collection)?.ptr("id.lib") != 0 { return Ok("FINISHED"); }
    let vector = |value: &Option<Value>| value.as_ref().and_then(Value::as_array).map_or(Vec3::ZERO, |v| {
        Vec3::from_array(std::array::from_fn(|i| v.get(i).and_then(Value::as_f64).unwrap_or_default() as f32))
    });
    let rotation = vector(&p.rotation);
    let offset = Vec3::from_array(e.value(collection)?.floats::<3>("instance_offset"));
    let delta = Mat4::from_rotation_translation(Quat::from_euler(EulerRot::ZYX, rotation.z, rotation.y, rotation.x), vector(&p.location))
        * Mat4::from_translation(-offset);
    let selected = t.selected(e)?;
    let members: std::collections::HashSet<u64> = selected.iter().map(|ob| ob.old()).collect();
    for ob in selected {
        let mut parent = e.ptr(ob, "parent")?;
        while let Some(above) = parent && !members.contains(&above.old()) {
            parent = e.ptr(above, "parent")?;
        }
        if parent.is_some() { continue; }
        if rotation == Vec3::ZERO {
            let location = Vec3::from_array(e.value(ob)?.floats::<3>("loc")) + delta.w_axis.truncate();
            e.set_vec(ob, "location", &location.to_array())?;
        } else {
            let world = delta * matrix(e, ob, "matrix_basis")?;
            e.set_vec(ob, "matrix_world", &world.to_cols_array())?;
        }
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
    let emitter = require_active(e, t)?;
    let Some(collection) = e.ptr(emitter, field)? else { return Ok("FINISHED"); };
    let layer = e.view_layer()?;
    let based: std::collections::HashSet<u64> = e.value(layer)?.list("object_bases").map(|b| b.ptr("object")).collect();
    let mut selected = Vec::new();
    if e.selected_objects()?.contains(&emitter) { selected.push(emitter); }
    for member in e.collection_items(collection, "objects")? {
        if member != emitter && based.contains(&member.old()) { selected.push(member); }
    }
    e.select(&selected, e.active_object())?;
    Ok("FINISHED")
}

/// Light linking only takes receivers and blockers that evaluate to geometry.
fn has_geometry(e: &NativeEngine, object: Handle) -> Rna<bool> {
    const GEOMETRY: [i64; 10] = [1, 2, 3, 4, 5, 22, 27, 28, 29, 30];
    if GEOMETRY.contains(&e.value(object)?.int("type")) { return Ok(true); }
    let Some(instanced) = e.ptr(object, "instance_collection")? else { return Ok(false); };
    for member in e.collection_items(instanced, "all_objects")? {
        if GEOMETRY.contains(&e.value(member)?.int("type")) { return Ok(true); }
    }
    Ok(false)
}

fn light_link(e: &mut NativeEngine, t: &Targets, state: Option<&str>, receivers: bool) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let (prefix, path) = if receivers { ("Light", "receiver_collection") } else { ("Shadow", "blocker_collection") };
    let name = format!("{prefix} Linking for {}", e.value(ob)?.id_name());
    let Some(state) = state else {
        let created = e.create(Kind::Collection, &name)?;
        e.set_ptr(ob, path, Some(created))?;
        return Ok("FINISHED");
    };
    let mut collection = e.ptr(ob, path)?;
    for target in t.selected(e)? {
        if ob == target || !has_geometry(e, target)? { continue; }
        let linked = match collection {
            Some(existing) => existing,
            None => {
                let created = e.create(Kind::Collection, &name)?;
                e.set_ptr(ob, path, Some(created))?;
                collection = Some(created);
                created
            }
        };
        if !member(e, linked, target)? { e.link_object(linked, target)?; }
        let entry = e.collection_items(linked, "collection_objects")?.into_iter()
            .find(|&entry| e.value(entry).is_ok_and(|v| v.ptr("ob") == target.old()))
            .ok_or_else(|| ShimError::missing("light linking collection membership"))?;
        e.apidata_collection_link_state_set(entry, state)?;
    }
    Ok("FINISHED")
}
