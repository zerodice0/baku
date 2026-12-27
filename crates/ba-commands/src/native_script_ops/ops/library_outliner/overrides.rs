use super::*;
use ba_blend::linker::Mode;
use ba_core::dom::outliner_tree::OutlinerTree;
use std::collections::HashSet;

fn included(tree: &OutlinerTree, mode: &str) -> Vec<Handle> {
    let mut seen = HashSet::new();
    let mut result = Vec::new();
    let mut branch_end = 0;
    for (i, row) in tree.rows.iter().enumerate() {
        let descendant = i < branch_end;
        if row.selected() && mode != "SELECTED" { branch_end = branch_end.max(tree.subtree_end(i)); }
        if (row.selected() && mode != "CONTENT" || descendant) && matches!(row.kind(), 0 | 38 | 44)
            && let Some(id) = row.owner.filter(|_| row.kind() == 44).or(row.target)
            && seen.insert(id)
        {
            result.push(id);
        }
    }
    result
}

pub(super) fn operation(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let selection = operator_string(k, "selection_set", "SELECTED")?;
    if !matches!(selection, "SELECTED" | "CONTENT" | "SELECTED_AND_CONTENT") { return Err(ShimError::value("invalid override selection set")); }
    let op = operator_string(k, "type", "OVERRIDE_LIBRARY_CREATE_HIERARCHY")?;
    let tree = tree::tree(run.engine, t)?;
    let ids = included(&tree, selection);
    match op {
        "OVERRIDE_LIBRARY_CREATE_HIERARCHY" => {
            let mut read = relocation::reader(run);
            let mut mapped = HashSet::new();
            for &id in &ids {
                let v = run.engine.value(id)?;
                let linked = v.ptr("id.lib") != 0 || v.ty() == "ID" && v.ptr("lib") != 0;
                let instance = (!linked && v.ty() == "Object").then(|| run.engine.ptr(id, "instance_collection")).transpose()?.flatten()
                    .filter(|&h| run.engine.value(h).is_ok_and(|c| c.ptr("id.lib") != 0));
                let Some(source) = linked.then_some(id).or(instance) else { continue; };
                if !mapped.insert(source) { continue; }
                if let Some(local) = run.engine.outliner_override_for_reference(source) {
                    run.engine.library_override_editable(local)?;
                    continue;
                }
                let local = run.engine.library_derive(source, Mode::Override, instance.is_none(), false, false, &mut read)?;
                run.engine.library_set_hierarchy_editability(local, &ids)?;
                if instance.is_some() { run.engine.library_replace_collection_instance(id, local)?; }
                else { run.engine.library_place_override(local)?; }
            }
            run.engine.record_override_operations(false)?;
        }
        "OVERRIDE_LIBRARY_RESET" | "OVERRIDE_LIBRARY_CLEAR_SINGLE" => {
            for id in ids {
                if run.engine.value(id).is_err() { continue; }
                if op == "OVERRIDE_LIBRARY_RESET" { run.engine.reset_object_library_override(id, false)?; }
                else { run.engine.clear_object_library_override(id)?; }
            }
        }
        _ => return Err(ShimError::value("invalid library override operation")),
    }
    Ok(FINISHED)
}

pub(super) fn troubleshoot(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    let op = operator_string(k, "type", "OVERRIDE_LIBRARY_RESYNC_HIERARCHY")?;
    let (delete, enforce) = match op {
        "OVERRIDE_LIBRARY_DELETE_HIERARCHY" => (true, false),
        "OVERRIDE_LIBRARY_RESYNC_HIERARCHY" => (false, false),
        "OVERRIDE_LIBRARY_RESYNC_HIERARCHY_ENFORCE" => (false, true),
        _ => return Err(ShimError::value("invalid library override troubleshooting operation")),
    };
    let tree = tree::tree(run.engine, t)?;
    let ids = included(&tree, "SELECTED");
    let read = relocation::reader(run);
    run.engine.outliner_override_troubleshoot(&ids, delete, enforce, read)?;
    Ok(FINISHED)
}

pub(super) fn property_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    tree::mode(e, t) == Some(16) && tree::tree(e, t).is_ok_and(|tree| {
        tree.active().is_some_and(|i| matches!(tree.rows[i].kind(), 44..=47))
    })
}

pub(super) fn property(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let mut selected_parent = 0;
    let mut changed = false;
    for (i, row) in tree.rows.iter().enumerate() {
        let selected = row.selected() || i < selected_parent;
        if !selected { continue; }
        match row.kind() {
            44 | 47 => selected_parent = tree.subtree_end(i),
            45 => {
                if let Some((id, item)) = row.owner.zip(row.target) { changed |= e.outliner_override_remove(id, item, None)?; }
            }
            46 => {
                let item = row.parent().and_then(|i| tree.rows[i].target);
                if let Some(((id, item), op)) = row.owner.zip(item).zip(row.target) {
                    changed |= e.outliner_override_remove(id, item, Some(op))?;
                }
            }
            _ => {}
        }
    }
    Ok(if changed { FINISHED } else { CANCELLED })
}
