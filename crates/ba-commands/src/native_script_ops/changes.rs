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
    let mut records = Records::new();
    file.visit_file_owners(|block, _| {
        let Some(value) = file.get(block.old) else { return; };
        let Some(field) = value.field("id.name") else { return; };
        let name = field.string("");
        // The name supplies the kind of linked placeholders as well.
        let end = name.char_indices().nth(2).map_or(name.len(), |(i, _)| i);
        let code = &name[..end];
        if category(code).is_none() {
            return;
        }
        let id_name = if value.ty() == "ID" {
            value.id_name()
        } else {
            name.get(2..).unwrap_or_default()
        };
        records.insert((code, id_name, value.ptr("id.lib")), block.old);
    });
    records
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
        std::iter::once(a).chain(before.owned_data(old).map(|(_, payload)| payload)),
        std::iter::once(b).chain(after.owned_data(new).map(|(_, payload)| payload)),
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
        if left[..n] != right[..n] {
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
    let (old, new) = (records(before), records(after));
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
            if !same_content(before, previous, after, owner) {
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
