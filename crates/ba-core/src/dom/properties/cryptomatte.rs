//! Blender Cryptomatte authoring uses a persistent list and transient color pickers.
use crate::dom::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use ba_blend::Value as Record;
use serde_json::{Value, json};
use std::fmt::Write;

fn storage(node: Record<'_>) -> Option<Record<'_>> {
    matches!(
        node.string("idname"),
        "CompositorNodeCryptomatte" | "CompositorNodeCryptomatteV2"
    )
    .then(|| node.follow("storage"))
    .flatten()
}

// The Cryptomatte interchange format uses MurmurHash3 x86_32 to label names.
pub(crate) fn name_code(name: &str) -> f32 {
    hash_code(name_hash(name))
}

fn name_hash(name: &str) -> u32 {
    fn mix(k: u32) -> u32 {
        k.wrapping_mul(0xcc9e2d51)
            .rotate_left(15)
            .wrapping_mul(0x1b873593)
    }
    let bytes = name.as_bytes().as_chunks::<4>();
    let mut h: u32 = 0;
    for &word in bytes.0 {
        h ^= mix(u32::from_le_bytes(word));
        h = h.rotate_left(13).wrapping_mul(5).wrapping_add(0xe6546b64);
    }
    let mut tail = [0; 4];
    tail[..bytes.1.len()].copy_from_slice(bytes.1);
    h ^= mix(u32::from_le_bytes(tail));
    h ^= name.len() as u32;
    h = (h ^ (h >> 16)).wrapping_mul(0x85ebca6b);
    h = (h ^ (h >> 13)).wrapping_mul(0xc2b2ae35);
    h ^ (h >> 16)
}

impl NativeEngine {
    /// The EXR header entries Blender records for the Cryptomatte pass
    /// `name`, such as `ViewLayer.CryptoObject`.
    pub fn cryptomatte_metadata(&self, name: &str) -> Result<[(String, String); 4]> {
        let mut manifest = serde_json::Map::new();
        let mut add = |name: &str| {
            manifest.entry(name.to_owned()).or_insert_with(|| json!(format!("{:08x}", name_hash(name))));
        };
        let (snapshot,sidecar) = self.preview_snapshot_and_sidecar();
        let material = name.ends_with("CryptoMaterial");
        let materials: rustc_hash::FxHashMap<_,_> = if material {
            sidecar.material_ids().into_iter().map(|(name,id)| (id,name)).collect()
        } else { Default::default() };
        let objects = (!material).then(|| crate::eevee::cryptomatte::ObjectNames::new(&sidecar));
        for entity in crate::scene::entities(&snapshot) {
            if entity.visibility & 1 == 0 || entity.geometry == [0;16] { continue; }
            if let Some(objects) = &objects {
                if let Some(name) = objects.resolve(&snapshot,&entity,name.ends_with("CryptoAsset")) { add(name); }
            } else if let Some(mesh) = snapshot.mesh_view(entity.geometry) {
                for slot in crate::dom::render::entity_slot_ids(&snapshot,&entity,mesh.slots) {
                    if let Some(name) = materials.get(&slot) { add(name); }
                }
            }
        }
        let layer = &format!("{:08x}", name_hash(name))[..7];
        let entry = |key: &str, value: String| (format!("cryptomatte/{layer}/{key}"), value);
        Ok([
            entry("name", name.to_owned()),
            entry("hash", "MurmurHash3_32".into()),
            entry("conversion", "uint32_to_float32".into()),
            entry("manifest", serde_json::Value::Object(manifest).to_string()),
        ])
    }
}

fn hash_code(h: u32) -> f32 {
    f32::from_bits((h & 0x807fffff) | (((h >> 23) & 255).clamp(1, 254) << 23))
}

fn write_code(out: &mut String, code: f32) {
    // Nine significant decimal digits round-trip the ID, with Blender's %g spelling.
    let sci = format!("{code:.8e}");
    out.push('<');
    if let Some((digits, exponent)) = sci.split_once('e')
        && let Ok(exp) = exponent.parse::<i32>()
    {
        if (-4..9).contains(&exp) {
            let dec = format!("{code:.precision$}", precision = (8 - exp) as usize);
            out.push_str(if dec.contains('.') {
                dec.trim_end_matches('0').trim_end_matches('.')
            } else {
                &dec
            });
        } else {
            let digits = digits.trim_end_matches('0').trim_end_matches('.');
            let _ = write!(out, "{digits}e{exp:+03}");
        }
    } else {
        out.push_str(&sci.to_lowercase());
    }
    out.push('>');
}

fn append(e: &mut Edit<'_>, storage: Key, name: &str, code: f32) -> Result<()> {
    let entry = e.add(storage.owner, "CryptomatteEntry", 1)?;
    let mut end = name.len().min(63);
    while !name.is_char_boundary(end) {
        end -= 1;
    }
    e.string(entry, "name", &name[..end])?;
    e.floats(entry, "encoded_hash", &[code])?;
    e.push(storage, "entries", entry)
}

pub(super) fn get(node: Record<'_>, path: &str) -> Option<Value> {
    let data = storage(node)?;
    Some(match path {
        "matte_id" => {
            let mut text = String::new();
            for entry in data.list("entries") {
                if !text.is_empty() {
                    text.push(',');
                }
                let name = entry.string("name");
                if name.is_empty() {
                    write_code(&mut text, entry.float("encoded_hash"));
                } else {
                    text.push_str(name);
                }
            }
            json!(text)
        }
        "add" => json!(data.floats::<3>("runtime.add")),
        "remove" => json!(data.floats::<3>("runtime.remove")),
        "entries" if node.string("idname") == "CompositorNodeCryptomatteV2" => Value::Array(
            data.list("entries").map(|entry| json!({"name":entry.string("name"), "encoded_hash":entry.float("encoded_hash")})).collect(),
        ),
        _ => return None,
    })
}

fn render_name(engine: &NativeEngine, node: Record<'_>, code: f32) -> Option<String> {
    let scene = node.follow("id").filter(|v| v.ty() == "Scene")?;
    let handle = engine.handle(Key::id(scene.old())).ok()?;
    let objects = engine.paths_scene_objects(handle).ok()?;
    let flags = scene.list("view_layers").fold(0, |acc, layer| {
        let mask = layer.int("cryptomatte_flag") & 7;
        acc | if mask == 0 { 7 } else { mask }
    });
    for object in objects {
        let value = engine.value(object).ok()?;
        if flags & 1 != 0 && name_code(value.id_name()) == code {
            return Some(value.id_name().to_owned());
        }
        if flags & 4 != 0 {
            let mut asset = value;
            while let Some(parent) = asset.follow("parent") {
                asset = parent;
            }
            if name_code(asset.id_name()) == code {
                return Some(asset.id_name().to_owned());
            }
        }
        if flags & 2 != 0 {
            for material in engine
                .material_slots(object)
                .into_iter()
                .flatten()
                .flatten()
            {
                let material = engine.value(material).ok()?;
                if name_code(material.id_name()) == code {
                    return Some(material.id_name().to_owned());
                }
            }
        }
    }
    None
}

fn packed_image_name(node: Record<'_>, code: f32) -> Option<String> {
    let image = node.follow("id").filter(|v| v.ty() == "Image")?;
    let candidates = image.follow("packedfile").into_iter().chain(
        image
            .list("packedfiles")
            .filter_map(|item| item.follow("packedfile")),
    );
    for packed in candidates.filter(|v| v.ty() == "PackedFile") {
        let Some(bytes) = usize::try_from(packed.int("size"))
            .ok()
            .and_then(|size| packed.data("data")?.get(..size))
        else {
            continue;
        };
        let found = crate::blend_bridge::exr_find_text(bytes, |attr, value| {
            if !attr.starts_with("cryptomatte/")
                || !attr.ends_with("/manifest")
                || value.len() > 4 * 1024 * 1024
            {
                return None;
            }
            let entries =
                serde_json::from_slice::<std::collections::BTreeMap<String, String>>(value).ok()?;
            entries.into_iter().find_map(|(name, encoded)| {
                let hash = u32::from_str_radix(&encoded, 16).ok()?;
                (hash_code(hash) == code).then_some(name)
            })
        });
        if found.is_some() {
            return found;
        }
    }
    None
}

pub(super) fn set(
    engine: &mut NativeEngine,
    node: Handle,
    path: &str,
    value: &Value,
) -> Result<bool> {
    let record = engine.value(node)?;
    let Some(data) = storage(record) else {
        return Ok(false);
    };
    let key = Key::data(node.owner(), data.old());
    match path {
        "entries" if record.string("idname") == "CompositorNodeCryptomatteV2" => {
            return Err(ShimError::read_only(path));
        }
        "matte_id" => {
            let text = value
                .as_str()
                .filter(|s| !s.contains('\0'))
                .ok_or_else(|| ShimError::value("expected matte identifiers as text"))?;
            let previous = data
                .list("entries")
                .map(|v| Key::data(node.owner(), v.old()))
                .collect::<Vec<_>>();
            engine.edit(|e| {
                e.ptr(key, "entries.first", 0)?;
                e.ptr(key, "entries.last", 0)?;
                for old in previous {
                    e.delete(old)?;
                }
                for token in text.split(',').filter(|s| !s.is_empty()) {
                    let token = token.trim_matches(' ');
                    if token.is_empty() {
                        break;
                    }
                    if let Some(number) = token.strip_prefix('<').and_then(|s| s.strip_suffix('>'))
                    {
                        append(e, key, "", number.trim().parse().unwrap_or(0.0))?;
                    } else {
                        append(e, key, token, name_code(token))?;
                    }
                }
                Ok(())
            })?;
        }
        "add" | "remove" => {
            let triple = value
                .as_array()
                .filter(|a| a.len() == 3)
                .ok_or_else(|| ShimError::value("expected a three-component Cryptomatte color"))?;
            let mut picker = [0.; 3];
            for (out, value) in picker.iter_mut().zip(triple) {
                *out = value
                    .as_f64()
                    .map(|v| v.clamp(-(f32::MAX as f64), f32::MAX as f64) as f32)
                    .ok_or_else(|| ShimError::value("expected numeric Cryptomatte components"))?;
            }
            let id = picker[0];
            let found = (id != 0.0)
                .then(|| {
                    data.list("entries")
                        .find(|v| v.float("encoded_hash") == id)
                        .map(|v| Key::data(node.owner(), v.old()))
                })
                .flatten();
            let name = if path == "add"
                && id != 0.0
                && found.is_none()
                && record.string("idname") == "CompositorNodeCryptomatteV2"
            {
                match record.int("custom1") {
                    0 => render_name(engine, record, id),
                    1 => packed_image_name(record, id),
                    _ => None,
                }
            } else {
                None
            };
            engine.edit(|e| {
                if id != 0.0 {
                    match (path, found) {
                        ("add", None) => append(e, key, name.as_deref().unwrap_or(""), id)?,
                        ("remove", Some(entry)) => {
                            e.unlink(key, "entries", entry)?;
                            e.delete(entry)?;
                        }
                        _ => {}
                    }
                    picker = [0.; 3];
                }
                e.floats(
                    key,
                    if path == "add" {
                        "runtime.add"
                    } else {
                        "runtime.remove"
                    },
                    &picker,
                )
            })?;
        }
        _ => return Ok(false),
    }
    engine.warn_node_authoring(node, "Cryptomatte selection")?;
    Ok(true)
}
