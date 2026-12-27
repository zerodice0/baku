use super::*;
use std::collections::HashSet;

fn anim_editable(e: &NativeEngine, id: Handle) -> bool {
    e.value(id).is_ok_and(|id| id.field("adt").is_some() && id.ptr("id.lib") == 0
        && !id.follow("adt").and_then(|adt| adt.follow("action"))
            .is_some_and(|action| action.ptr("id.lib") != 0 || action.ptr("id.override_library") != 0))
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { tree::mode(e, t) == Some(11) }

pub(super) fn data_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    tree::tree(e, t).is_ok_and(|tree| tree.active().is_some_and(|i| matches!(tree.rows[i].kind(), 5 | 6 | 14 | 26 | 30 | 37)))
}

pub(super) fn data_action(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let Some(active) = tree.active() else { return Ok(CANCELLED); };
    let kind = tree.rows[active].kind();
    let action = operator_string(k, "type", if kind == 30 { "SELECT_LINKED" } else { "SELECT" })?;
    if (kind == 30 && action != "SELECT_LINKED") || (kind != 30 && !matches!(action, "SELECT" | "DESELECT" | "HIDE" | "UNHIDE")) {
        return Err(ShimError::value("invalid Outliner data operation"));
    }
    if t.invoked() { return Ok("INTERFACE"); }
    let mut seen = HashSet::new();
    let targets: Vec<_> = tree.open_selected_rows().filter(|row| row.kind() == kind)
        .filter_map(|row| row.target).filter(|&id| seen.insert(id)).collect();
    let scene = if kind == 26 { t.sequencer_scene.map_or_else(|| t.scene(e), Ok)? } else { t.scene(e)? };
    e.outliner_data_action(scene, kind, &targets, action)?;
    Ok(FINISHED)
}

pub(super) fn drivers<const ADD: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree::tree(e, t)?;
    let mut seen = HashSet::new();
    for target in tree.open_selected_rows().filter_map(|row| row.rna.as_deref()) {
        let id = target.id;
        let path = target.path.as_str();
        let index = target.index;
        if !anim_editable(e, id) || !seen.insert((id, path, index)) { continue; }
        let Ok(value) = e.operator_path_get(id, path) else { continue; };
        if !ADD {
            e.driver_remove(id, path, index)?;
            continue;
        }
        let length = value.as_array().map_or(1, Vec::len);
        let range = if index < 0 { 0..length as i32 } else { index..index + 1 };
        for index in range {
            let existing = e.value(id)?.follow("adt").and_then(|adt| adt.list("drivers")
                .find(|curve| curve.string("rna_path") == path && curve.int("array_index") == i64::from(index)))
                .map(|curve| curve.old());
            let curve = if let Some(old) = existing {
                e.collection_items(e.ptr(id, "animation_data")?.ok_or_else(|| ShimError::missing("no animation data"))?, "drivers")?
                    .into_iter().find(|h| h.old() == old).ok_or_else(|| ShimError::missing("no driver curve"))?
            } else {
                let Some(curve) = e.driver_add(id, path, index)?.into_iter().next() else { continue; };
                curve
            };
            let current = value.get(index as usize).unwrap_or(&value);
            let expression = match current {
                Value::Bool(value) => format!("var + {}", if *value { "True" } else { "False" }),
                Value::Number(value) if value.is_f64() => {
                    let raw = format!("{:.3}", value.as_f64().unwrap_or(0.));
                    let trimmed = raw.trim_end_matches('0');
                    format!("var + {}", if trimmed.ends_with('.') { &raw[..trimmed.len() + 1] } else { trimmed })
                }
                Value::Number(value) => format!("var + {value}"),
                _ => "var".to_owned(),
            };
            let var = e.driver_variable_new(curve)?;
            e.driver_set_variable_type_name(var, "TRANSFORMS")?;
            e.driver_set_type_name(curve, "SCRIPTED")?;
            e.driver_store_expression(curve, &expression)?;
        }
    }
    Ok(FINISHED)
}

pub(super) fn keying_set<const ADD: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let set = match e.apidata_active_keying_set(scene)? {
        Some(set) => set,
        None => e.apidata_keying_set_new(scene, "", "")?,
    };
    let tree = tree::tree(e, t)?;
    for target in tree.open_selected_rows().filter_map(|row| row.rna.as_deref()) {
        if !anim_editable(e, target.id) || e.operator_path_get(target.id, &target.path).is_err() { continue; }
        if ADD {
            e.apidata_keying_path_new(set, target.id, &target.path, i64::from(target.index), "KEYINGSET", "")?;
        } else {
            let paths = e.collection_items(set, "paths")?;
            let item = paths.into_iter().find(|&item| e.value(item).is_ok_and(|v| v.ptr("id") == target.id.old()
                && v.string("rna_path") == target.path && v.int("array_index") == i64::from(target.index.max(0)) && v.int("groupmode") == 2));
            if item.is_some() { e.apidata_keying_path_remove(set, item)?; }
        }
    }
    Ok(FINISHED)
}
