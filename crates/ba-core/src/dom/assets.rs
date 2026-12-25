//! Blender asset metadata is owned DATA, not a scene-side annotation.
use super::{Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value as Record;
use serde_json::{Value, json};

const FAKE_USER: i64 = 1 << 9;
const TEXT_FIELDS: &[&str] = &["author", "description", "copyright", "license"];
const CATALOG_PARTS: &[(&str, usize, usize)] = &[
    ("catalog_id.time_low", 0, 8),
    ("catalog_id.time_mid", 8, 12),
    ("catalog_id.time_hi_and_version", 12, 16),
    ("catalog_id.clock_seq_hi_and_reserved", 16, 18),
    ("catalog_id.clock_seq_low", 18, 20),
];

fn catalog_id(v: Record<'_>) -> String {
    let [low, mid, hi, seq_hi, seq_lo] =
        std::array::from_fn::<_, 5, _>(|i| v.int(CATALOG_PARTS[i].0));
    let node = v
        .field("catalog_id.node")
        .and_then(|f| f.bytes().first_chunk::<6>())
        .copied()
        .unwrap_or_default();
    use std::fmt::Write;
    let mut id = format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-",
        low as u32, mid as u16, hi as u16, seq_hi as u8, seq_lo as u8
    );
    for byte in node {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

pub(super) fn get(v: Record<'_>, field: &str) -> Option<Value> {
    if v.ty() != "AssetMetaData" {
        return None;
    }
    Some(match field {
        "catalog_id" => json!(catalog_id(v)),
        "catalog_simple_name" => json!(v.string(field)),
        name if TEXT_FIELDS.contains(&name) => {
            let bytes = v.data(name).unwrap_or_default();
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            json!(String::from_utf8_lossy(&bytes[..end]))
        }
        _ => return None,
    })
}

pub(super) fn set(
    engine: &mut NativeEngine,
    h: Handle,
    field: &str,
    value: &Value,
) -> Result<bool> {
    let v = engine.value(h)?;
    if v.ty() != "AssetMetaData" {
        return Ok(false);
    }
    let string = || {
        value
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| ShimError::value(format!("asset_data.{field} expects a string")))
    };
    if TEXT_FIELDS.contains(&field) {
        let text = string()?;
        let previous = v.ptr(field);
        engine.edit(|e| {
            let addr = if text.is_empty() {
                0
            } else {
                let mut b = text.as_bytes().to_vec();
                b.push(0);
                e.raw(h.owner(), &b)?.old
            };
            e.ptr(h.key, field, addr)?;
            if previous != 0 {
                e.delete(Key::data(h.owner(), previous))?;
            }
            Ok(())
        })?;
    } else if field == "catalog_id" {
        let text = string()?;
        if text.len() != 36
            || !text.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
        {
            return Err(ShimError::value("asset_data.catalog_id expects a UUID"));
        }
        let digits: String = text.chars().filter(|&ch| ch != '-').collect();
        let part =
            |a: usize, b: usize| i64::from_str_radix(&digits[a..b], 16).expect("validated UUID");
        let bytes: [u8; 6] = std::array::from_fn(|i| part(20 + i * 2, 22 + i * 2) as u8);
        let clear_name = catalog_id(v) != text.to_ascii_lowercase();
        engine.edit(|e| {
            for &(field, a, b) in CATALOG_PARTS {
                e.int(h.key, field, part(a, b))?;
            }
            e.field(h.key, "catalog_id.node")?.copy_from_slice(&bytes);
            if clear_name {
                e.string(h.key, "catalog_simple_name", "")?;
            }
            Ok(())
        })?;
    } else if field == "catalog_simple_name" {
        return Err(ShimError::read_only(field));
    } else {
        return Ok(false);
    }
    Ok(true)
}

impl NativeEngine {
    pub fn asset_mark(&mut self, id: Handle) -> Result<()> {
        let v = self.value(id)?;
        if v.field("id.asset_data").is_none() {
            return Err(ShimError::value("expected an ID data-block"));
        }
        if v.ptr("id.asset_data") != 0
            || v.ptr("id.lib") != 0
            || v.ptr("id.override_library") != 0
            || id.key != Key::id(id.old())
            || matches!(v.ty(), "Library" | "Key")
        {
            return Ok(());
        }
        let flags = v.int("id.flag");
        self.edit(|e| {
            let asset = e.add(id.owner(), "AssetMetaData", 1)?;
            e.ptr(id.key, "id.asset_data", asset.old)?;
            e.int(id.key, "id.flag", flags | FAKE_USER)
        })
    }

    pub fn asset_assign_catalog(&mut self, id: Handle, uuid: &str, name: &str) -> Result<()> {
        self.transaction(|e| {
            e.asset_mark(id)?;
            let meta = e
                .ptr(id, "asset_data")?
                .ok_or_else(|| ShimError::value("data-block cannot be marked as an asset"))?;
            e.set_json(meta, "catalog_id", json!(uuid))?;
            let v = e.value(meta)?;
            let size = v
                .field("catalog_simple_name")
                .map_or(0, |f| f.bytes().len());
            let name = &name[..name.floor_char_boundary(name.len().min(size.saturating_sub(1)))];
            e.edit(|e| e.string(meta.key, "catalog_simple_name", name))
        })
    }

    /// Assign a catalog in the current document without writing a catalog definition file.
    pub fn asset_assign_local_catalog(
        &mut self,
        id: Handle,
        path: &str,
        new_id: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let path = path
            .split(['/', '\\'])
            .map(str::trim)
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join("/")
            .replace(':', "-");
        if path.is_empty() {
            return self.asset_mark(id);
        }
        let name = path.replace('/', "-");
        if let Some(uuid) = self.doc.local_asset_catalogs.get(&path).cloned() {
            return self.asset_assign_catalog(id, &uuid, &name);
        }
        let uuid = new_id()?;
        self.asset_assign_catalog(id, &uuid, &name)?;
        std::sync::Arc::make_mut(&mut self.doc.local_asset_catalogs).insert(path, uuid);
        Ok(())
    }

    pub fn asset_clear(&mut self, id: Handle) -> Result<()> {
        let v = self.value(id)?;
        if v.field("id.asset_data").is_none() {
            return Err(ShimError::value("expected an ID data-block"));
        }
        let old = v.ptr("id.asset_data");
        if old == 0 {
            return Ok(());
        }
        self.writable(id)?;
        let flags = v.int("id.flag");
        let owner = id.owner();
        self.edit(|e| {
            let key = Key::data(owner, old);
            let v = e.value(key)?;
            let tags: Vec<_> = v
                .list("tags")
                .map(|tag| Key::data(owner, tag.old()))
                .collect();
            let strings: Vec<_> = TEXT_FIELDS
                .iter()
                .map(|field| v.ptr(field))
                .filter(|&old| old != 0)
                .collect();
            let props = v.ptr("properties");
            e.ptr(id.key, "id.asset_data", 0)?;
            e.int(id.key, "id.flag", flags & !FAKE_USER)?;
            if props != 0 {
                super::custom::delete_property_tree(e, Key::data(owner, props))?;
            }
            for item in tags
                .into_iter()
                .chain(strings.into_iter().map(|s| Key::data(owner, s)))
            {
                e.delete(item)?;
            }
            e.delete(key)
        })
    }

    pub fn asset_tag_new(
        &mut self,
        meta: Handle,
        name: &str,
        skip_if_exists: bool,
    ) -> Result<Handle> {
        self.writable(meta)?;
        let v = self.value(meta)?;
        if v.ty() != "AssetMetaData" || name.is_empty() || name.contains('\0') {
            return Err(ShimError::value("asset tag needs a non-empty name"));
        }
        let max_len = v
            .file()
            .dna()
            .find("AssetTag")
            .and_then(|d| v.file().dna().field(d, "name"))
            .ok_or_else(|| ShimError::missing("AssetTag.name"))?
            .size
            .saturating_sub(1);
        let stem = &name[..name.floor_char_boundary(max_len.min(name.len()))];
        let mut name = stem.to_owned();
        let mut count = 0;
        let mut names = std::collections::HashSet::new();
        for tag in v.list("tags") {
            count += 1;
            if skip_if_exists && tag.string("name") == name {
                return self.handle(Key::data(meta.owner(), tag.old()));
            }
            names.insert(tag.string("name"));
        }
        for n in 1..=count + 1 {
            if !names.contains(name.as_str()) {
                break;
            }
            let suffix = format!(".{n:03}");
            let end =
                stem.floor_char_boundary(stem.len().min(max_len.saturating_sub(suffix.len())));
            name = format!("{}{suffix}", &stem[..end]);
        }
        let key = self.edit(|e| {
            let tag = e.add(meta.owner(), "AssetTag", 1)?;
            e.string(tag, "name", &name)?;
            e.push(meta.key, "tags", tag)?;
            e.int(meta.key, "tot_tags", count as i64 + 1)?;
            Ok(tag)
        })?;
        self.handle(key)
    }

    pub fn asset_tag_remove(&mut self, meta: Handle, tag: Handle) -> Result<()> {
        self.writable(meta)?;
        let v = self.value(meta)?;
        let mut found = false;
        let count = v
            .list("tags")
            .inspect(|t| found |= t.old() == tag.old() && tag.owner() == meta.owner())
            .count();
        if v.ty() != "AssetMetaData" || !found {
            return Err(ShimError::value("tag is not a member of this asset"));
        }
        self.edit(|e| {
            e.unlink(meta.key, "tags", tag.key)?;
            e.int(meta.key, "tot_tags", count as i64 - 1)?;
            e.delete(tag.key)
        })
    }
}
