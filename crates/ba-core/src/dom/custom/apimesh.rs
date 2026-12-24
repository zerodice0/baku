use super::*;
use serde_json::json;

const MAX_SELECTION_ENTRIES: usize = 100_000;

#[derive(serde::Serialize, serde::Deserialize)]
struct Entry {
    #[serde(default)]
    name: String,
}

#[derive(serde::Serialize, serde::Deserialize)]
struct SelectionSet {
    #[serde(default)]
    name: String,
    #[serde(default, deserialize_with = "selected")]
    is_selected: bool,
    #[serde(default)]
    bone_ids: Vec<Entry>,
}

fn selected<'de, D: serde::Deserializer<'de>>(d: D) -> std::result::Result<bool, D::Error> {
    use serde::Deserialize;
    #[derive(Deserialize)]
    #[serde(untagged)]
    enum Boolean {
        Int(i32),
        Bool(bool),
    }
    Ok(match Boolean::deserialize(d)? {
        Boolean::Bool(v) => v,
        Boolean::Int(v) => v != 0,
    })
}

fn safe_system_value(root: BlendValue<'_>, name: &str) -> Result<Option<JsonValue>> {
    let Some(prop) = read_only_find_child(root, name)? else {
        return Ok(None);
    };
    if prop.int("type") == i64::from(IDP_IDPARRAY) {
        // RNA collection objects are shallow; reject file sizes before the JSON reader reserves.
        let check = |array: BlendValue<'_>| {
            usize::try_from(array.int("len"))
                .ok()
                .filter(|&n| n <= MAX_SELECTION_ENTRIES)
                .ok_or_else(|| ShimError::range("too many selection entries"))
        };
        let mut count = 0usize;
        for set in prop.array("data.pointer").take(check(prop)?) {
            if let Some(bones) = read_only_find_child(set, "bone_ids")? {
                count += check(bones)?;
                if count > MAX_SELECTION_ENTRIES {
                    return Err(ShimError::range("too many selection bones"));
                }
            }
        }
    }
    prop_to_json(prop, 0).map(Some)
}

fn write_selection_rows<T>(
    e: &mut Edit<'_>,
    layout: &Layout,
    owner: u64,
    key: Key,
    items: &[T],
    mut row: impl FnMut(&mut Edit<'_>, Key, &T) -> Result<()>,
) -> Result<()> {
    let array = if items.is_empty() {
        None
    } else {
        Some(e.add(owner, "IDProperty", items.len())?)
    };
    if let Some(array) = array {
        for (i, item) in items.iter().enumerate() {
            let group = e.add(owner, "IDProperty", 1)?;
            e.int(group, "type", i64::from(IDP_GROUP))?;
            row(e, group, item)?;
            let bytes = e.bytes(group)?.to_vec();
            write_at(e, array, i * layout.elem_size, &bytes)?;
            e.delete(group)?;
        }
    }
    e.int(key, "type", i64::from(IDP_IDPARRAY))?;
    e.int(key, "subtype", 0)?;
    e.int(key, "flag", 0)?;
    e.int(key, "len", items.len() as i64)?;
    e.int(key, "totallen", items.len() as i64)?;
    e.ptr(key, "data.pointer", array.map_or(0, |a| a.old))
}

impl NativeEngine {
    pub fn api_selection_sets(
        &mut self,
        h: Handle,
        key: &str,
        value: Option<JsonValue>,
    ) -> Result<JsonValue> {
        let object = self.value(h)?;
        if object.ty() != "Object" || !matches!(key, "active_selection_set" | "selection_sets") {
            return Err(ShimError::value("invalid selection-set property"));
        }
        let root = object.follow("id.system_properties");
        let Some(value) = value else {
            let saved = root
                .map(|root| safe_system_value(root, key))
                .transpose()?
                .flatten();
            return Ok(saved.unwrap_or_else(|| {
                if key == "selection_sets" {
                    json!([])
                } else {
                    json!(0)
                }
            }));
        };
        let active = if key == "active_selection_set" {
            Some(
                value
                    .as_i64()
                    .and_then(|v| i32::try_from(v).ok())
                    .ok_or_else(|| ShimError::value("expected a 32-bit integer"))?,
            )
        } else {
            None
        };
        let sets: Vec<SelectionSet> = if active.is_none() {
            serde_json::from_value(value).map_err(ShimError::rna_type)?
        } else {
            Vec::new()
        };
        if sets
            .len()
            .saturating_add(sets.iter().map(|s| s.bone_ids.len()).sum::<usize>())
            > MAX_SELECTION_ENTRIES
        {
            return Err(ShimError::range("too many selection-set entries"));
        }
        self.writable(h)?;
        let owner = h.owner();
        let existing = root.map(|root| (root.old(), root.int("len")));
        self.edit(|e| {
            let layout = Layout::load(e.file.dna())?;
            let header = e.file.header();
            let (root, len) = if let Some((old, len)) = existing {
                (Key::data(owner, old), len)
            } else {
                let root = e.add(owner, "IDProperty", 1)?;
                e.string(root, "name", "system_properties")?;
                e.int(root, "type", i64::from(IDP_GROUP))?;
                e.int(root, "flag", 16)?;
                e.ptr(h.key, "id.system_properties", root.old)?;
                (root, 0)
            };
            let prop = if let Some(prop) = find_child_edit(e, &layout, header, owner, root, key)? {
                clear_property(e, &layout, header, owner, prop)?;
                prop
            } else {
                let prop = e.add(owner, "IDProperty", 1)?;
                e.push(root, "data.group", prop)?;
                e.int(root, "len", len + 1)?;
                prop
            };
            let set_scalar =
                |e: &mut Edit<'_>, group: Key, name: &str, value: JsonValue| -> Result<()> {
                    let entry = e.add(owner, "IDProperty", 1)?;
                    populate_property(e, &layout, header, owner, entry, name, &value, None, 0)?;
                    e.int(entry, "flag", 16)?;
                    e.push(group, "data.group", entry)
                };
            if let Some(active) = active {
                populate_property(
                    e,
                    &layout,
                    header,
                    owner,
                    prop,
                    key,
                    &json!(active),
                    None,
                    0,
                )?;
                return e.int(prop, "flag", 16);
            }
            e.string(prop, "name", key)?;
            write_selection_rows(e, &layout, owner, prop, &sets, |e, group, set| {
                set_scalar(e, group, "name", json!(set.name))?;
                set_scalar(e, group, "is_selected", json!(i32::from(set.is_selected)))?;
                let ids = e.add(owner, "IDProperty", 1)?;
                e.string(ids, "name", "bone_ids")?;
                write_selection_rows(e, &layout, owner, ids, &set.bone_ids, |e, entry, bone| {
                    set_scalar(e, entry, "name", json!(bone.name))?;
                    e.int(entry, "len", 1)
                })?;
                e.push(group, "data.group", ids)?;
                e.int(group, "len", 3)
            })
        })?;
        Ok(JsonValue::Null)
    }
}
