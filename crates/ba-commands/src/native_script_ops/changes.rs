//! What the run changed, by data-block kind and name. Owner revisions let
//! unmodified datablocks bypass the payload comparison.

use ba_blend::Blend;
use serde_json::{Map, Value, json};
use std::collections::{BTreeMap, BTreeSet, HashMap};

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
    let mut records = Records::new();
    let mut lib_offsets: HashMap<u16, Option<usize>> = HashMap::new();
    file.visit_file_owners(|block, _| {
        let Some(value) = file.get(block.old) else { return; };
        let Some((code, id_name)) = value.id_code_name() else { return; };
        if category(code).is_none() {
            return;
        }
        let lib_offset = *lib_offsets.entry(value.sdna())
            .or_insert_with(|| value.path_offset("id.lib").map(|(offset, _)| offset));
        let lib = lib_offset.map_or_else(|| value.ptr("id.lib"), |offset| value.ptr_at(offset));
        records.insert((code, id_name, lib), block.old);
    });
    records
}

fn record_key(value: ba_blend::Value<'_>) -> Option<(&str, &str, u64)> {
    let (code, id_name) = value.id_code_name()?;
    category(code)?;
    Some((code, id_name, value.ptr("id.lib")))
}

/// A renamed ID appears under its old and new key. Resolve both keys on
/// both revisions, preserving the last entry when identical keys coexist.
fn touched_records<'a>(
    before: &'a Blend<'_>,
    after: &'a Blend<'_>,
    touched: &BTreeMap<u64, Option<bool>>,
) -> Option<(Records<'a>, Records<'a>)> {
    let mut keys = BTreeSet::new();
    for &owner in touched.keys() {
        for file in [before, after] {
            let Some(meta) = file.id_block_meta(owner) else { continue; };
            let Some(key) = file.get(owner).and_then(record_key) else { continue; };
            if !meta.code.starts_with(key.0.as_bytes()) || key.0.len() != 2 {
                return None;
            }
            keys.insert(key);
        }
    }
    let records_for = |file: &'a Blend<'_>| {
        let mut records = BTreeMap::new();
        for &key in &keys {
            let mut last = None;
            file.visit_named_ids(key.0, key.1, |value, position| {
                if record_key(value) == Some(key) && last.is_none_or(|(previous, _)| previous < position) {
                    last = Some((position, value.old()));
                }
            });
            if let Some((_, owner)) = last {
                records.insert(key, owner);
            }
        }
        records
    };
    Some((records_for(before), records_for(after)))
}

fn same_content(before: &Blend<'_>, old: u64, after: &Blend<'_>, new: u64) -> bool {
    if old == new
        && let Some(revision) = before.id_revision(old)
        && after.id_revision(new) == Some(revision)
    {
        return true;
    }
    let a = before.id_payload(old).unwrap_or_default();
    let b = after.id_payload(new).unwrap_or_default();
    if a.len() == b.len() && a != b {
        return false;
    }
    // A block split or merge does not change the bytes. Compare the
    // original streams without hashing more bytes after the first mismatch.
    let (a, b) = if a.len() == b.len() { (&[][..], &[][..]) } else { (a, b) };
    equal_bytes(
        std::iter::once(a).chain(before.owned_data_chunks(old)),
        std::iter::once(b).chain(after.owned_data_chunks(new)),
    )
}

fn equal_bytes<'a>(
    mut a: impl Iterator<Item = &'a [u8]>,
    mut b: impl Iterator<Item = &'a [u8]>,
) -> bool {
    let (mut left, mut right): (&[u8], &[u8]) = (&[], &[]);
    loop {
        if left.is_empty() {
            left = a.find(|part| !part.is_empty()).unwrap_or_default();
        }
        if right.is_empty() {
            right = b.find(|part| !part.is_empty()).unwrap_or_default();
        }
        if left.is_empty() || right.is_empty() {
            return left.is_empty() && right.is_empty();
        }
        let n = left.len().min(right.len());
        if left.as_ptr() != right.as_ptr() && left[..n] != right[..n] {
            return false;
        }
        left = &left[n..];
        right = &right[n..];
    }
}

fn shown(key: &(&str, &str, u64)) -> String {
    if key.2 == 0 {
        key.1.to_owned()
    } else {
        format!("{} (linked)", key.1)
    }
}

#[derive(Default)]
struct Changes {
    count: usize,
    names: Vec<String>,
}

impl Changes {
    fn record(&mut self, name: &(&str, &str, u64), cap: usize) {
        self.count += 1;
        if self.names.len() < cap {
            self.names.push(shown(name));
        }
    }
}

fn section(added: &Changes, removed: &Changes, changed: &Changes) -> Value {
    let mut block = Map::new();
    block.insert("added".into(), json!(added.count));
    block.insert("removed".into(), json!(removed.count));
    block.insert("changed".into(), json!(changed.count));
    for (key, changes) in [
        ("added_names", added),
        ("removed_names", removed),
        ("changed_names", changed),
    ] {
        if changes.count != 0 {
            block.insert(key.into(), json!(changes.names));
        }
    }
    Value::Object(block)
}

/// The compact `changed` block of a run's result, or None when no data-block differs.
pub fn describe(before: &Blend<'_>, after: &Blend<'_>, cap: usize) -> Option<Value> {
    // Undo is the reverse of an authored edit sequence. The changed block
    // identities and their byte equality are symmetric; names and order below
    // still come from the original before and after documents.
    let touched = after.changed_owners_since(before).or_else(|| before.changed_owners_since(after));
    let (old, new) = touched.as_ref().and_then(|keys| touched_records(before, after, keys))
        .unwrap_or_else(|| (records(before), records(after)));
    let mut kinds: BTreeMap<&'static str, [Changes; 3]> = BTreeMap::new();
    let kind = |key: &(&str, &str, u64)| category(key.0).unwrap_or("other");
    let mut prior = old.iter().peekable();
    for (key, &owner) in &new {
        while let Some(&(old_key, _)) = prior.peek() {
            if old_key >= key {
                break;
            }
            kinds.entry(kind(old_key)).or_default()[1].record(old_key, cap);
            prior.next();
        }
        if let Some(&(_, &previous)) = prior.peek().filter(|(old_key, _)| *old_key == key) {
            let changed = if previous == owner {
                touched.as_ref().and_then(|keys| keys.get(&owner).copied().flatten())
            } else {
                None
            };
            if changed.unwrap_or_else(|| !same_content(before, previous, after, owner)) {
                kinds.entry(kind(key)).or_default()[2].record(key, cap);
            }
            prior.next();
        } else {
            kinds.entry(kind(key)).or_default()[0].record(key, cap);
        }
    }
    for (key, _) in prior {
        kinds.entry(kind(key)).or_default()[1].record(key, cap);
    }
    if kinds.is_empty() {
        return None;
    }
    let of = |kind: &str| {
        let empty = Default::default();
        let [added, removed, changed] = kinds.get(kind).unwrap_or(&empty);
        section(added, removed, changed)
    };
    let mut changed = json!({"objects": of("objects"), "materials": of("materials")});
    let mut datablocks = Map::new();
    for (kind, [added, removed, changed]) in &kinds {
        if !matches!(*kind, "objects" | "materials") {
            datablocks.insert((*kind).into(), section(added, removed, changed));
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
    fn block_boundaries_do_not_create_script_changes() {
        assert!(equal_bytes(
            [&b"ab"[..], b"", b"cde"].into_iter(),
            [&b"abc"[..], b"de"].into_iter(),
        ));
        assert!(!equal_bytes(
            [&b"ab"[..], b"c", b"d"].into_iter(),
            [&b"abcd0"[..]].into_iter(),
        ));
    }

    #[test]
    fn incremental_receipt_matches_the_reloaded_scene() {
        let mut engine = NativeEngine::from_bytes(&ResetSpec {
            factory: true,
            ..Default::default()
        }.encode().unwrap()).unwrap();
        let cube = engine.find(Kind::Object, "Cube").unwrap();
        let light = engine.find(Kind::Object, "Light").unwrap();
        let scene = engine.active_scene().unwrap();
        let checkpoint = engine.checkpoint();

        engine.set_object_selected(light, true).unwrap();
        for x in 1..=100 {
            engine.set_vec(cube, "location", &[x as f32, 0., 0.]).unwrap();
        }
        assert!(engine.document().changed_owners_since(checkpoint.document()).is_some());
        engine.set_json(cube, "name", json!("Renamed")).unwrap();
        let other = engine.create(Kind::Object, "Other").unwrap();
        engine.link_object(scene, other).unwrap();

        let before = checkpoint.document();
        let after = engine.document();
        let reloaded = Blend::parse(engine.exact_save()).unwrap();
        assert_eq!(describe(before, after, 10), describe(before, &reloaded, 10));
        assert!(after.same_bytes(&reloaded));
        assert!(engine.authored_changed_since(&checkpoint));

        engine.restore(&checkpoint).unwrap();
        let selected = engine.object_selected(light).unwrap();
        engine.set_object_selected(light, !selected).unwrap();
        engine.set_object_selected(light, selected).unwrap();
        assert!(before.same_bytes(engine.document()));
        assert_eq!(describe(before, engine.document(), 10), None);
    }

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
