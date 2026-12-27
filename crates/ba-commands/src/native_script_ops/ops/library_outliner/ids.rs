use super::*;
use super::super::clipboard::object_clipboard_path;
use ba_core::dom::outliner_tree::{OutlinerRow, OutlinerTree};
use std::collections::HashSet;

fn local(e: &NativeEngine, h: Handle) -> bool {
    e.value(h).is_ok_and(|v| v.ty() != "ID" && v.ptr("id.lib") == 0)
}

fn active_row(tree: &OutlinerTree) -> Option<&OutlinerRow> { tree.active().map(|i| &tree.rows[i]) }

pub(super) fn copy(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let mut seen = HashSet::new();
    let ids = tree.selected_rows().filter(|row| matches!(row.kind(), 0 | 38)).filter_map(|row| row.target)
        .filter(|&h| h.old() == h.owner() && seen.insert(h) && local(e, h)
            && e.value(h).is_ok_and(|v| !matches!(v.ty(), "Library" | "wmWindowManager" | "bScreen" | "WorkSpace" | "Key")))
        .collect::<Vec<_>>();
    Ok(if e.editor_copy_ids(&ids, &object_clipboard_path())? { FINISHED } else { CANCELLED })
}

pub(super) fn paste(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    Ok(if e.outliner_paste_ids(scene, &object_clipboard_path())? { FINISHED } else { CANCELLED })
}

pub(super) fn scene(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    if operator_string(k, "type", "DELETE")? != "DELETE" { return Err(ShimError::value("invalid scene operation")); }
    let tree = tree::tree(e, t)?;
    let mut scene_count = e.items(Kind::Scene).len();
    let mut seen = HashSet::new();
    for h in tree.open_selected_rows().filter(|row| row.kind() == 0).filter_map(|row| row.target) {
        if scene_count > 1 && e.kind(h).ok() == Some(Kind::Scene) && seen.insert(h) {
            e.outliner_delete_id(h)?;
            scene_count -= 1;
        }
    }
    Ok(if seen.is_empty() { CANCELLED } else { FINISHED })
}

pub(super) fn delete_id(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let tree = tree::tree(e, t)?;
    let Some([_, y]) = tree::point(e, t, false) else { return Ok(CANCELLED); };
    let Some(id) = tree::at_y(&tree, y).and_then(|i| {
        let row = &tree.rows[i];
        matches!(row.kind(), 0 | 38).then_some(row.target).flatten()
    }) else { return Ok(CANCELLED); };
    if e.kind(id)? == Kind::Scene && e.items(Kind::Scene).len() == 1 { return Ok(CANCELLED); }
    e.outliner_delete_id(id)?;
    Ok(FINISHED)
}

pub(super) fn delete(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let hierarchy = operator_bool(k, "hierarchy", false)?;
    let mut objects = HashSet::new();
    let mut collections = HashSet::new();
    for row in tree.selected_rows() {
        if let Some(h) = row.collection.filter(|&h| e.value(h)
            .is_ok_and(|v| v.int("flag") & 32 == 0 && v.ptr("id.override_library") == 0))
        {
            collections.insert(h);
        } else if let Some(h) = row.target.filter(|&h| row.kind() == 0 && e.kind(h).ok() == Some(Kind::Object)) {
            let v = e.value(h)?;
            if v.follow("id.override_library").is_none_or(|ov| hierarchy && ov.ptr("hierarchy_root") == h.old()) {
                objects.insert(h);
            }
        }
    }
    if hierarchy {
        let scene = t.scene(e)?;
        let mut descendants = std::collections::HashMap::<Handle, Vec<Handle>>::new();
        for child in e.collection_items(scene, "objects")? {
            if let Some(parent) = e.ptr(child, "parent")? { descendants.entry(parent).or_default().push(child); }
        }
        let mut pending = objects.iter().copied().collect::<Vec<_>>();
        while let Some(parent) = pending.pop() {
            if let Some(children) = descendants.remove(&parent) {
                pending.extend(children.into_iter().filter(|&h| objects.insert(h)));
            }
        }
    }
    for object in objects {
        if e.value(object).is_ok() { e.outliner_delete_id(object)?; }
    }
    if hierarchy {
        e.outliner_delete_collection_hierarchy(&collections.into_iter().collect::<Vec<_>>())?;
    } else {
        for collection in collections { e.outliner_delete_collection_keep_members(collection)?; }
    }
    Ok(FINISHED)
}

pub(super) fn pack(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, log: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(run.engine, t)?;
    let mut count = 0;
    let mut seen = HashSet::new();
    for id in tree.selected_rows().filter_map(|row| row.target) {
        if !seen.insert(id) || run.engine.kind(id)? != Kind::Image { continue; }
        let image = run.engine.value(id)?;
        if image.ptr("id.lib") != 0 || matches!(image.int("type"), 4 | 5) { continue; }
        if image.ptr("packedfiles.first") != 0 || image.ptr("packedfile") != 0 {
            count += 1;
            continue;
        }
        let path = image.string("filepath");
        if path.is_empty() || image.int("source") != 1 { continue; }
        match previews::read_file(run, path) {
            Ok(bytes) => {
                run.engine.set_image_packed_bytes(id, &bytes)?;
                count += 1;
            }
            Err(error) => log.push(error.message),
        }
    }
    if count == 0 { return Ok(CANCELLED); }
    log.push(format!("Packed {count} images into the .blend file"));
    Ok(FINISHED)
}

pub(super) fn remap(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let type_name = operator_string(k, "id_type", "OBJECT")?;
    let old_uid = k.get("old_id").and_then(Value::as_u64).unwrap_or(0);
    let new_uid = k.get("new_id").and_then(Value::as_u64).unwrap_or(0);
    let code = match type_name {
        "ACTION" => "AC", "ARMATURE" => "AR", "BRUSH" => "BR", "CACHEFILE" => "CF", "CAMERA" => "CA",
        "COLLECTION" => "GR", "CURVE" => "CU", "CURVES" => "CV", "FONT" => "VF", "GREASEPENCIL" => "GD",
        "GREASEPENCIL_V3" => "GP", "IMAGE" => "IM", "KEY" => "KE", "LATTICE" => "LT", "LIBRARY" => "LI",
        "LIGHT" => "LA", "LIGHT_PROBE" => "LP", "LINESTYLE" => "LS", "MASK" => "MS", "MATERIAL" => "MA",
        "MESH" => "ME", "META" => "MB", "MOVIECLIP" => "MC", "NODETREE" => "NT", "OBJECT" => "OB",
        "PAINTCURVE" => "PC", "PALETTE" => "PL", "PARTICLE" => "PA", "POINTCLOUD" => "PT", "SCENE" => "SC",
        "SCREEN" => "SR", "SOUND" => "SO", "SPEAKER" => "SK", "TEXT" => "TX", "TEXTURE" => "TE",
        "VOLUME" => "VO", "WINDOWMANAGER" => "WM", "WORKSPACE" => "WS", "WORLD" => "WO",
        _ => return Err(ShimError::value(format!("invalid ID type {type_name:?}"))),
    };
    let old = e.library_find_session_uid(old_uid, Some(code));
    let new = e.library_find_session_uid(new_uid, Some(code));
    let (Some(old), Some(new)) = (old, new) else { return Err(ShimError::value("Invalid old/new ID pair")); };
    if old == new || e.kind(old)? != e.kind(new)? {
        return Err(ShimError::value("Invalid old/new ID pair"));
    }
    e.apidata_user_remap(old, new)?;
    Ok(FINISHED)
}

pub(super) fn object(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let op = operator_string(k, "type", "SELECT")?;
    let mut tree = tree::tree(e, t)?;
    let selected = tree.visible().into_iter().filter(|&i| {
        let row = &tree.rows[i];
        row.kind() == 0 && row.selected() && row.target.is_some_and(|h| e.kind(h).ok() == Some(Kind::Object))
    }).collect::<Vec<_>>();
    if op == "REMAP" { return Ok(if tree.active().is_some() { "INTERFACE" } else { FINISHED }); }
    if op == "RENAME" {
        for i in selected { tree.rows[i].set(1 << 2, true); }
        e.outliner_commit_tree(&tree)?;
        return Ok(FINISHED);
    }
    if !matches!(op, "SELECT" | "SELECT_HIERARCHY" | "DESELECT") { return Err(ShimError::value("invalid object operation")); }
    let mut objects = selected.into_iter().filter_map(|i| tree.rows[i].target).collect::<HashSet<_>>();
    if op == "SELECT_HIERARCHY" {
        let mut descendants = std::collections::HashMap::<Handle, Vec<Handle>>::new();
        for object in e.items(Kind::Object) {
            if let Some(parent) = e.ptr(object, "parent")? { descendants.entry(parent).or_default().push(object); }
        }
        let mut pending = objects.iter().copied().collect::<Vec<_>>();
        while let Some(h) = pending.pop() {
            if let Some(children) = descendants.remove(&h) {
                pending.extend(children.into_iter().filter(|&child| objects.insert(child)));
            }
        }
    }
    let layer = e.view_layer()?;
    for object in e.collection_items(layer, "objects")? {
        if objects.contains(&object) { e.set_object_selected(object, op != "DESELECT")?; }
    }
    Ok(FINISHED)
}

pub(super) fn id_operation(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, log: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let mut tree = tree::tree(run.engine, t)?;
    let Some(active) = tree.active() else { return Ok(CANCELLED); };
    let current = tree.rows[active].target.and_then(|h| run.engine.kind(h).ok());
    let op = operator_string(k, "type", "UNLINK")?;
    match op {
        "COPY" => { copy(run.engine, k, t, log)?; return Ok(FINISHED); }
        "PASTE" => { paste(run.engine, k, t, log)?; return Ok(FINISHED); }
        "PACK" => { if current == Some(Kind::Image) { pack(run, k, t, log)?; } return Ok(FINISHED); }
        "REMAP" => return Ok("INTERFACE"),
        "UNLINK" | "LOCAL" | "SINGLE" | "DELETE" | "ADD_FAKE" | "CLEAR_FAKE" | "RENAME" | "SELECT_LINKED" => {}
        _ => return Err(ShimError::value("invalid ID operation")),
    }
    let mut seen = HashSet::new();
    let read = &mut relocation::reader(run);
    let scene = t.scene(run.engine)?;
    for i in tree.visible() {
        let row = &tree.rows[i];
        if !row.selected() || !matches!(row.kind(), 0 | 38) { continue; }
        let Some(id) = row.target.filter(|h| h.old() == h.owner()) else { continue; };
        let e = &mut *run.engine;
        if e.value(id).is_err() { continue; }
        let parent = row.parent().and_then(|p| tree.rows[p].target);
        let kind = e.kind(id)?;
        match op {
            "LOCAL" if seen.insert(id) => {
                let v = e.value(id)?;
                if v.ptr("id.lib") != 0 || v.ty() == "ID" && v.ptr("lib") != 0 || v.ptr("id.override_library") != 0 {
                    e.library_derive(id, ba_blend::linker::Mode::Localize, true, v.ptr("id.lib") != 0, true, &mut *read)?;
                }
            }
            "DELETE" if !matches!(current, Some(Kind::Object | Kind::Scene)) && !matches!(kind, Kind::Object | Kind::Scene) && seen.insert(id) => {
                e.outliner_delete_id(id)?;
            }
            "ADD_FAKE" | "CLEAR_FAKE" if local(e, id) && seen.insert(id) => e.set_bool(id, "use_fake_user", op == "ADD_FAKE")?,
            "RENAME" if local(e, id) => tree.rows[i].set(1 << 2, true),
            "SELECT_LINKED" if seen.insert(id) => e.outliner_select_linked(scene, id)?,
            "UNLINK" | "SINGLE" => {
                let single = op == "SINGLE";
                if current != Some(kind) { continue; }
                match kind {
                    Kind::Action => {
                        if let Some(parent) = parent.filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "AnimData"))
                            && seen.insert(parent)
                        {
                            let target = single.then(|| e.copy_id(id)).transpose()?;
                            e.action_binding_set(parent, target, false)?;
                        }
                    }
                    Kind::World => {
                        if let Some(parent) = parent.filter(|&h| e.kind(h).ok() == Some(Kind::Scene))
                            && seen.insert(parent)
                        {
                            let target = single.then(|| e.copy_id(id)).transpose()?;
                            e.set_ptr(parent, "world", target)?;
                        }
                    }
                    Kind::Collection | Kind::Object if !single => {
                        let mut ancestor = row.parent();
                        while let Some(j) = ancestor {
                            let parent = &tree.rows[j];
                            if let Some(collection) = parent.collection {
                                let v = e.value(collection)?;
                                if v.ptr("id.lib") == 0 && v.ptr("id.override_library") == 0 {
                                    if kind == Kind::Collection && e.collection_items(collection, "children")?.contains(&id) {
                                        if local(e, id) { e.set_bool(id, "use_fake_user", true)?; }
                                        e.unlink_child(collection, id)?;
                                    } else if kind == Kind::Object && e.collection_items(collection, "objects")?.contains(&id) {
                                        e.unlink_object(collection, id)?;
                                        e.outliner_remove_unused_object(id)?;
                                        tree.rows[i].select(false);
                                        tree.rows[i].activate(false);
                                    }
                                }
                                break;
                            }
                            if kind == Kind::Collection && let Some(object) = parent.target.filter(|&h| e.kind(h).ok() == Some(Kind::Object))
                                && e.ptr(object, "instance_collection")? == Some(id)
                            {
                                e.set_ptr(object, "instance_collection", None)?;
                                break;
                            }
                            ancestor = parent.parent();
                        }
                    }
                    Kind::Texture if !single => {
                        if let Some(line) = parent.filter(|&h| e.kind(h).is_ok_and(|kind| kind == Kind::LineStyle)) {
                            e.outliner_unlink_linestyle_texture(line, row.index() as usize, id)?;
                        }
                    }
                    Kind::Material if !single => {
                        if let Some(object) = row.owner {
                            e.set_material_slot(object, row.index() as usize, None)?;
                        }
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }
    if matches!(op, "UNLINK" | "RENAME") { run.engine.outliner_commit_tree(&tree)?; }
    Ok(FINISHED)
}

pub(super) fn action(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let tree = tree::tree(e, t)?;
    let Some(i) = tree.active() else { return Ok(CANCELLED); };
    let row = &tree.rows[i];
    let anim = row.kind() == 15;
    if !anim && !(row.kind() == 0 && row.target.is_some_and(|h| e.kind(h).ok() == Some(Kind::Action))) { return Ok(CANCELLED); }
    let name = operator_string(k, "action", "")?;
    let action = if name.is_empty() { e.items(Kind::Action).into_iter().next() } else { e.find(Kind::Action, name).ok() }
        .ok_or_else(|| ShimError::value("No valid action to add"))?;
    let mut seen = HashSet::new();
    for idx in tree.visible() {
        let row = &tree.rows[idx];
        if !row.selected() { continue; }
        let target = if anim && row.kind() == 15 { row.target } else if !anim && row.kind() == 0
            && row.target.is_some_and(|h| e.kind(h).ok() == Some(Kind::Action)) {
            row.parent().filter(|&p| tree.rows[p].kind() == 15).and_then(|p| tree.rows[p].target)
        } else { None };
        if let Some(adt) = target.filter(|&h| seen.insert(h)) { e.action_binding_set(adt, Some(action), false)?; }
    }
    Ok(FINISHED)
}

pub(super) fn animation(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let tree = tree::tree(e, t)?;
    if !active_row(&tree).is_some_and(|r| r.kind() == 15) { return Ok(CANCELLED); }
    let op = operator_string(k, "type", "CLEAR_ANIMDATA")?;
    if op == "SET_ACT" { return Ok("INTERFACE"); }
    if !matches!(op, "CLEAR_ANIMDATA" | "CLEAR_ACT" | "CLEAR_DRIVERS" | "REFRESH_DRIVERS") { return Err(ShimError::value("invalid animation operation")); }
    let mut seen = HashSet::new();
    for row in tree.open_selected_rows().filter(|r| r.kind() == 15) {
        let Some((owner, adt)) = row.owner.zip(row.target).filter(|&(owner, _)| seen.insert(owner)) else { continue; };
        match op {
            "CLEAR_ANIMDATA" => e.apidata_animation_clear(owner)?,
            "CLEAR_ACT" => e.action_binding_set(adt, None, false)?,
            _ => e.outliner_animation_drivers(adt, op == "CLEAR_DRIVERS")?,
        }
    }
    Ok(FINISHED)
}

pub(super) fn stack<const MODIFIER: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, log: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let op = operator_string(k, "type", if MODIFIER { "APPLY" } else { "ENABLE" })?;
    let valid = if MODIFIER { matches!(op, "APPLY" | "DELETE" | "TOGVIS" | "TOGREN") } else { matches!(op, "ENABLE" | "DISABLE" | "DELETE") };
    if !valid { return Err(ShimError::value("invalid stack operation")); }
    let tree = tree::tree(e, t)?;
    let mut seen = HashSet::new();
    for row in tree.open_selected_rows().filter(|r| r.kind() == if MODIFIER { 10 } else { 8 }) {
        let Some((owner, item)) = row.owner.zip(row.target).filter(|&(_, h)| seen.insert(h)) else { continue; };
        match (MODIFIER, op) {
            (true, "APPLY") => if let Some(warning) = e.apply_modifier(owner, item, false, true)? { log.push(warning.to_owned()); },
            (true, "DELETE") => e.remove_object_modifier(owner, item)?,
            (true, _) => e.outliner_toggle_modifier(item, if op == "TOGVIS" { 1 } else { 2 })?,
            (false, "DELETE") => e.remove_constraint(owner, item)?,
            (false, _) => e.set_bool(item, "mute", op == "DISABLE")?,
        }
    }
    Ok(FINISHED)
}

pub(super) fn operation(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let Some([_, y]) = tree::point(e, t, false) else { return Ok("PASS_THROUGH"); };
    let mut tree = tree::tree(e, t)?;
    let Some(i) = tree::at_y(&tree, y) else { return Ok("PASS_THROUGH"); };
    let extend = tree.rows[i].selected();
    for (j, row) in tree.rows.iter_mut().enumerate() {
        row.activate(j == i);
        if j == i || !extend { row.select(j == i); }
    }
    e.outliner_commit_tree(&tree)?;
    e.outliner_sync_selection(&tree)?;
    let row = &tree.rows[i];
    Ok(match row.kind() {
        16 | 36 => CANCELLED,
        38..=40 => FINISHED,
        0 if row.target.is_some_and(|h| matches!(e.kind(h).ok(), Some(Kind::Object | Kind::Collection))) => FINISHED,
        _ => "INTERFACE",
    })
}
