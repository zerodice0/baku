//! What the run changed, by data-block kind and name. Owner revisions let
//! unmodified datablocks bypass the payload comparison.

use ba_blend::Blend;
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;

/// By ID code, name and library: two kinds, or two libraries, may share a name.
type Records<'a> = BTreeMap<(&'a str, &'a str, u64), u64>;

fn category(code: &str) -> Option<&'static str> {
    Some(match code {
        "OB" => "objects",
        "MA" => "materials",
        "LA" => "lights",
        "CA" => "cameras",
        "SC" => "scenes",
        "ME" => "meshes",
        "AC" => "actions",
        "WO" => "worlds",
        "NT" => "node_trees",
        "GR" => "collections",
        "AR" => "armatures",
        // Window, screen and workspace state is not the scene's.
        "WM" | "WS" | "SR" | "SN" => return None,
        _ => "other",
    })
}

fn records<'a>(file: &'a Blend<'_>) -> Records<'a> {
    file.blocks().iter().filter(|b| b.code != *b"DATA").filter_map(|b| {
        let value = file.get(b.old)?;
        let name = value.field("id.name")?.string("");
        // The name supplies the kind of linked placeholders as well.
        let end = name.char_indices().nth(2).map_or(name.len(), |(i, _)| i);
        let code = &name[..end];
        category(code)?;
        Some(((code, value.id_name(), value.ptr("id.lib")), b.old))
    }).collect()
}

fn same_content(before: &Blend<'_>, old: u64, after: &Blend<'_>, new: u64) -> bool {
    if old == new
        && let Some(revision) = before.id_revision(old)
        && after.id_revision(new) == Some(revision)
    {
        return true;
    }
    // Use the original byte stream of the individual datablock; ignore
    // absolute serialized offsets, as before.
    let bytes = |file: &Blend<'_>, owner| -> blake3::Hash {
        let mut hasher = blake3::Hasher::new();
        if let Some(payload) = file.id_payload(owner) {
            hasher.update(payload);
        }
        for (_, payload) in file.owned_data(owner) {
            hasher.update(payload);
        }
        hasher.finalize()
    };
    bytes(before, old) == bytes(after, new)
}

fn shown(key: &(&str, &str, u64)) -> String {
    if key.2 == 0 {
        key.1.to_owned()
    } else {
        format!("{} (linked)", key.1)
    }
}

fn section(added: &[String], removed: &[String], changed: &[String], cap: usize) -> Value {
    let listed = |values: &[String]| json!(values.iter().take(cap).collect::<Vec<_>>());
    let mut block = Map::new();
    block.insert("added".into(), json!(added.len()));
    block.insert("removed".into(), json!(removed.len()));
    block.insert("changed".into(), json!(changed.len()));
    for (key, names) in [
        ("added_names", added),
        ("removed_names", removed),
        ("changed_names", changed),
    ] {
        if !names.is_empty() {
            block.insert(key.into(), listed(names));
        }
    }
    Value::Object(block)
}

/// The compact `changed` block of a run's result, or None when no data-block differs.
pub fn describe(before: &Blend<'_>, after: &Blend<'_>, cap: usize) -> Option<Value> {
    let (old, new) = (records(before), records(after));
    let mut kinds: BTreeMap<&'static str, [Vec<String>; 3]> = BTreeMap::new();
    let kind = |key: &(&str, &str, u64)| category(key.0).unwrap_or("other");
    for (key, &owner) in &new {
        match old.get(key) {
            None => kinds.entry(kind(key)).or_default()[0].push(shown(key)),
            Some(&previous) if !same_content(before, previous, after, owner) => {
                kinds.entry(kind(key)).or_default()[2].push(shown(key))
            }
            Some(_) => {}
        }
    }
    for key in old.keys().filter(|key| !new.contains_key(*key)) {
        kinds.entry(kind(key)).or_default()[1].push(shown(key));
    }
    if kinds.is_empty() {
        return None;
    }
    let of = |kind: &str| {
        let empty = Default::default();
        let [added, removed, changed] = kinds.get(kind).unwrap_or(&empty);
        section(added, removed, changed, cap)
    };
    let mut changed = json!({"objects": of("objects"), "materials": of("materials")});
    let mut datablocks = Map::new();
    for (kind, [added, removed, changed]) in &kinds {
        if !matches!(*kind, "objects" | "materials") {
            datablocks.insert((*kind).into(), section(added, removed, changed, cap));
        }
    }
    if !datablocks.is_empty() {
        changed["datablocks"] = Value::Object(datablocks);
    }
    Some(changed)
}
#[cfg(test)]
mod tests {
    use super::*;
    use ba_core::dom::{Kind, NativeEngine, ResetSpec};

    #[test]
    fn a_change_is_reported_by_kind_and_name() {
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()
        .unwrap();
        let before = NativeEngine::from_bytes(&bytes).unwrap();
        let mut after = NativeEngine::from_bytes(&bytes).unwrap();
        assert_eq!(describe(before.document(), after.document(), 10), None);
        let cube = after.find(Kind::Object, "Cube").unwrap();
        after.set_vec(cube, "location", &[1., 2., 3.]).unwrap();
        after.create(Kind::Material, "Paint").unwrap();
        let light = after.find(Kind::Object, "Light").unwrap();
        after.remove(light).unwrap();
        let changed = describe(before.document(), after.document(), 10).unwrap();
        assert_eq!(
            changed["objects"],
            json!({"added": 0, "removed": 1, "changed": 1, "removed_names": ["Light"], "changed_names": ["Cube"]})
        );
        assert_eq!(
            changed["materials"],
            json!({"added": 1, "removed": 0, "changed": 0, "added_names": ["Paint"]})
        );
        // The names are capped; the counts are not.
        let capped = describe(before.document(), after.document(), 0).unwrap();
        assert_eq!(capped["objects"]["changed"], 1);
        assert_eq!(capped["objects"]["changed_names"], json!([]));
    }
}
