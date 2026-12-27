//! The growing glTF document: JSON records and one binary buffer.

use serde_json::{Map, Value, json};
use std::path::PathBuf;

pub(super) const UBYTE: u32 = 5121;
pub(super) const USHORT: u32 = 5123;
pub(super) const UINT: u32 = 5125;
pub(super) const FLOAT: u32 = 5126;
pub(super) const ARRAY_BUFFER: u32 = 34_962;
pub(super) const ELEMENT_ARRAY_BUFFER: u32 = 34_963;

/// An image written beside a separate `.gltf`.
pub(super) struct SideImage {
    /// Relative to the `.gltf`'s directory.
    pub file: PathBuf,
    pub data: Vec<u8>,
}

#[derive(Default)]
pub(super) struct Doc {
    pub bin: Vec<u8>,
    pub views: Vec<Value>,
    pub accessors: Vec<Value>,
    pub scenes: Vec<Value>,
    pub active_scene: Option<usize>,
    pub nodes: Vec<Value>,
    pub meshes: Vec<Value>,
    pub materials: Vec<Value>,
    pub textures: Vec<Value>,
    pub images: Vec<Value>,
    pub samplers: Vec<Value>,
    pub cameras: Vec<Value>,
    pub skins: Vec<Value>,
    pub animations: Vec<Value>,
    pub lights: Vec<Value>,
    pub variants: Vec<String>,
    pub used: Vec<&'static str>,
    pub required: Vec<&'static str>,
    pub side_images: Vec<SideImage>,
}

/// Percent-encode a relative file path as a URI reference.
pub(super) fn uri(path: &str) -> String {
    let mut out = String::with_capacity(path.len());
    for byte in path.bytes() {
        match byte {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => {
                out.push(byte as char);
            }
            b'\\' => out.push('/'),
            _ => out.push_str(&format!("%{byte:02X}")),
        }
    }
    out
}

/// The position of `value` in `list`, appended when it is new.
pub(super) fn unique(list: &mut Vec<Value>, value: Value) -> usize {
    list.iter().position(|v| *v == value).unwrap_or_else(|| {
        list.push(value);
        list.len() - 1
    })
}

impl Doc {
    pub(super) fn uses(&mut self, name: &'static str, required: bool) {
        if !self.used.contains(&name) {
            self.used.push(name);
        }
        if required && !self.required.contains(&name) {
            self.required.push(name);
        }
    }

    /// A buffer view holding a copy of `bytes`, four-byte aligned.
    pub(super) fn view(&mut self, bytes: &[u8], target: Option<u32>) -> usize {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        let mut view = json!({
            "buffer": 0,
            "byteOffset": self.bin.len(),
            "byteLength": bytes.len(),
        });
        if let Some(target) = target {
            view["target"] = json!(target);
        }
        self.bin.extend_from_slice(bytes);
        self.views.push(view);
        self.views.len() - 1
    }

    /// Give an empty view its bytes at the end of the buffer.
    pub(super) fn fill_view(&mut self, view: usize, bytes: &[u8]) {
        self.bin.resize(self.bin.len().next_multiple_of(4), 0);
        self.views[view]["byteOffset"] = json!(self.bin.len());
        self.views[view]["byteLength"] = json!(bytes.len());
        self.bin.extend_from_slice(bytes);
    }

    pub(super) fn accessor(&mut self, value: Value) -> usize {
        self.accessors.push(value);
        self.accessors.len() - 1
    }

    /// A tightly packed accessor over its own view.
    pub(super) fn data(
        &mut self,
        bytes: &[u8],
        target: Option<u32>,
        component: u32,
        count: usize,
        kind: &'static str,
    ) -> usize {
        let view = self.view(bytes, target);
        self.accessor(json!({
            "bufferView": view, "componentType": component, "count": count, "type": kind,
        }))
    }

    /// Float rows, optionally with their component bounds.
    pub(super) fn floats(
        &mut self,
        values: &[f32],
        width: usize,
        bounds: bool,
        target: Option<u32>,
    ) -> usize {
        let kind = vector(width);
        let index = self.data(
            bytemuck::cast_slice(values),
            target,
            FLOAT,
            values.len() / width,
            kind,
        );
        if bounds && !values.is_empty() {
            let (min, max) = bounds_of(values, width);
            self.accessors[index]["min"] = json!(min);
            self.accessors[index]["max"] = json!(max);
        }
        index
    }

    /// Morph-target rows: sparse when that is smaller, or nothing at all.
    pub(super) fn target_rows(
        &mut self,
        values: &[[f32; 3]],
        bounds: bool,
        sparse: bool,
        omit: bool,
    ) -> usize {
        let flat = values.as_flattened();
        let mut record = json!({"componentType": FLOAT, "count": values.len(), "type": "VEC3"});
        if bounds && !values.is_empty() {
            let (min, max) = bounds_of(flat, 3);
            record["min"] = json!(min);
            record["max"] = json!(max);
        }
        let mut dense = true;
        if sparse {
            let mut indices: Vec<u32> = values
                .iter()
                .enumerate()
                .filter(|(_, v)| **v != [0.0; 3])
                .map(|(i, _)| i as u32)
                .collect();
            let empty = indices.is_empty();
            if empty {
                indices.push(0);
            }
            let top = indices.last().copied().unwrap_or(0);
            let (component, width) = if top <= 255 {
                (UBYTE, 1)
            } else if top <= 65_535 {
                (USHORT, 2)
            } else {
                (UINT, 4)
            };
            let chosen = indices.len() * (width + 12) + 170 + 64 < values.len() * 12;
            if empty && omit {
                dense = false;
            } else if chosen {
                dense = false;
                let bytes: Vec<u8> = indices
                    .iter()
                    .flat_map(|&i| i.to_le_bytes().into_iter().take(width))
                    .collect();
                let index_view = self.view(&bytes, None);
                let rows: Vec<[f32; 3]> = indices.iter().map(|&i| values[i as usize]).collect();
                let value_view = self.view(bytemuck::cast_slice(&rows), None);
                record["sparse"] = json!({
                    "count": indices.len(),
                    "indices": {"bufferView": index_view, "componentType": component},
                    "values": {"bufferView": value_view},
                });
            } else if empty {
                dense = false;
            }
        }
        if dense {
            let view = self.view(bytemuck::cast_slice(flat), Some(ARRAY_BUFFER));
            record["bufferView"] = json!(view);
        }
        self.accessor(record)
    }

    /// The root JSON, the binary chunk and the side images.
    pub(super) fn finish(mut self, copyright: &str) -> (Value, Vec<u8>, Vec<SideImage>) {
        let mut asset = json!({
            "generator": concat!("Baku glTF exporter v", env!("CARGO_PKG_VERSION")),
            "version": "2.0",
        });
        if !copyright.is_empty() {
            asset["copyright"] = json!(copyright);
        }
        let mut root = Map::new();
        root.insert("asset".into(), asset);
        if let Some(active) = self.active_scene {
            root.insert("scene".into(), json!(active));
        }
        let mut extensions = Map::new();
        if !self.lights.is_empty() {
            extensions.insert(
                "KHR_lights_punctual".into(),
                json!({"lights": std::mem::take(&mut self.lights)}),
            );
        }
        if !self.variants.is_empty() {
            let variants: Vec<Value> = self.variants.iter().map(|n| json!({"name": n})).collect();
            extensions.insert("KHR_materials_variants".into(), json!({"variants": variants}));
        }
        let length = self.bin.len().next_multiple_of(4);
        for (key, list) in [
            ("scenes", self.scenes),
            ("nodes", self.nodes),
            ("cameras", self.cameras),
            ("animations", self.animations),
            ("materials", self.materials),
            ("meshes", self.meshes),
            ("textures", self.textures),
            ("images", self.images),
            ("skins", self.skins),
            ("accessors", self.accessors),
            ("bufferViews", self.views),
            ("samplers", self.samplers),
        ] {
            if !list.is_empty() {
                root.insert(key.into(), Value::Array(list));
            }
        }
        if length > 0 {
            root.insert("buffers".into(), json!([{"byteLength": length}]));
        }
        if !extensions.is_empty() {
            root.insert("extensions".into(), Value::Object(extensions));
        }
        if !self.used.is_empty() {
            root.insert("extensionsUsed".into(), json!(self.used));
        }
        if !self.required.is_empty() {
            root.insert("extensionsRequired".into(), json!(self.required));
        }
        (Value::Object(root), self.bin, self.side_images)
    }
}

pub(super) fn vector(width: usize) -> &'static str {
    match width {
        1 => "SCALAR",
        2 => "VEC2",
        3 => "VEC3",
        4 => "VEC4",
        _ => "MAT4",
    }
}

fn bounds_of(values: &[f32], width: usize) -> (Vec<f32>, Vec<f32>) {
    let mut min = values[..width].to_vec();
    let mut max = min.clone();
    for row in values.chunks_exact(width) {
        for i in 0..width {
            min[i] = min[i].min(row[i]);
            max[i] = max[i].max(row[i]);
        }
    }
    (min, max)
}
