//! The loaded glTF document: its JSON, decoded buffers, accessors and the
//! Y-up to Z-up conversions of the importer.
use super::super::{files::{FileHost, Input}, gltf, gltf_decode, import::beside};
use ba_core::dom::NativeEngine;
use glam::{Mat4, Quat, Vec3};
use serde_json::Value;
use std::{borrow::Cow, cell::RefCell, ops::Range};
use std::path::{Path, PathBuf};

pub(crate) struct Doc<'a> {
    pub json: Value,
    buffers: Vec<Buffer>,
    bin: Option<(Input, Range<usize>)>,
    pub dir: PathBuf,
    pub files: &'a dyn FileHost,
    /// `KHR_animation_pointer` channels on materials, cameras and lights.
    pub pointers: Vec<gltf_decode::PointerChannel>,
    /// Blender units per metre.
    unit: f32,
    pub warnings: RefCell<Vec<String>>,
}

enum Buffer {
    Owned(Vec<u8>),
    Bin,
}

/// A decoded accessor: `count` rows of `width` numbers.
pub(crate) struct Accessor {
    pub values: Vec<f32>,
    pub width: usize,
}

impl Accessor {
    pub fn count(&self) -> usize {
        self.values.len() / self.width.max(1)
    }

    pub fn row(&self, i: usize) -> &[f32] {
        &self.values[i * self.width..(i + 1) * self.width]
    }

    pub fn array<const N: usize>(&self, i: usize) -> [f32; N] {
        let mut out = [0.; N];
        for (slot, &v) in out.iter_mut().zip(self.row(i)) {
            *slot = v;
        }
        out
    }
}

impl<'a> Doc<'a> {
    pub fn load(engine: &NativeEngine, files: &'a dyn FileHost, path: &Path) -> Result<Self, String> {
        let io = ba_core::dom::file_phase("gltf.read");
        let bytes = files.read_input(path).map_err(|e| e.message)?;
        drop(io);
        let dir = std::fs::canonicalize(path)
            .ok()
            .and_then(|file| file.parent().map(Path::to_owned))
            .unwrap_or_else(|| path.parent().unwrap_or(Path::new(".")).to_owned());
        let load = |relative: &str| -> Result<Vec<u8>, String> {
            let file = beside(&dir, relative)?;
            let file = files.source(&file).map_err(|e| e.message)?;
            files.read(&file).map_err(|e| e.message)
        };
        let (mut json, bin) = gltf::container_view(&bytes)?;
        let bin_range = bin.map(|bin| {
            let start = bin.as_ptr() as usize - bytes.as_ptr() as usize;
            start..start + bin.len()
        });
        for name in json["extensionsRequired"].as_array().into_iter().flatten().filter_map(Value::as_str) {
            if !gltf_decode::SUPPORTED_REQUIRED_EXTENSIONS.contains(&name) {
                return Err(format!("the file requires {name}, which the reader does not decode"));
            }
        }
        let (buffers, mut pointers) = gltf_decode::expand(&mut json, bin.map(Cow::Borrowed), &load)?;
        gltf::check_primitives(&json)?;
        gltf::check_ranges(&json, &buffers.iter().map(Cow::as_ref).collect::<Vec<_>>())?;
        // Expansion only borrows the original BIN chunk (or a static empty
        // slice); keep the mapped input alive only while a buffer uses it.
        let mut uses_bin = false;
        let buffers = buffers.into_iter().map(|buffer| match buffer {
            Cow::Owned(data) => Buffer::Owned(data),
            Cow::Borrowed([]) => Buffer::Owned(Vec::new()),
            Cow::Borrowed(_) => {
                uses_bin = true;
                Buffer::Bin
            }
        }).collect();
        let bin = bin_range.filter(|_| uses_bin).map(|range| (bytes, range));
        // A pointer at a node's transform or weights is an ordinary channel.
        pointers.retain(|p| {
            let Some((node, path)) = p.pointer.strip_prefix("/nodes/").and_then(|r| r.split_once('/'))
            else {
                return true;
            };
            let Ok(node) = node.parse::<usize>() else {
                return true;
            };
            if !matches!(path, "translation" | "rotation" | "scale" | "weights") {
                return true;
            }
            let Some(channels) = json["animations"][p.animation]["channels"].as_array_mut() else {
                return true;
            };
            channels.push(serde_json::json!({"sampler": p.sampler, "target": {"node": node, "path": path}}));
            false
        });
        let scale = engine
            .active_scene()
            .and_then(|scene| engine.get_json(scene, "unit_settings.scale_length"))
            .ok()
            .and_then(|v| v.as_f64())
            .filter(|&v| v > 0.)
            .unwrap_or(1.) as f32;
        let warnings = RefCell::new(Vec::new());
        Ok(Self { json, buffers, bin, dir, files, pointers, unit: 1. / scale, warnings })
    }

    pub fn warn(&self, message: String) {
        let mut warnings = self.warnings.borrow_mut();
        if !warnings.contains(&message) {
            warnings.push(message);
        }
    }

    pub fn list(&self, key: &str) -> &[Value] {
        self.json[key].as_array().map_or(&[], Vec::as_slice)
    }

    pub fn loc(&self, v: [f32; 3]) -> Vec3 {
        Vec3::new(v[0], -v[2], v[1]) * self.unit
    }

    /// A direction: the axis change without the unit.
    pub fn direction(&self, v: [f32; 3]) -> Vec3 {
        Vec3::new(v[0], -v[2], v[1])
    }

    /// glTF's `x, y, z, w` to Blender's Z-up rotation.
    pub fn quat(&self, q: [f32; 4]) -> Quat {
        Quat::from_xyzw(q[0], -q[2], q[1], q[3])
    }

    pub fn scale(&self, s: [f32; 3]) -> Vec3 {
        Vec3::new(s[0], s[2], s[1])
    }

    /// `convert_matrix` of the 16 column-major numbers of a glTF matrix.
    pub fn matrix(&self, m: &[f32]) -> Mat4 {
        let u = self.unit;
        Mat4::from_cols_array_2d(&[
            [m[0], -m[8], m[4], m[12] * u],
            [-m[2], m[10], -m[6], -m[14] * u],
            [m[1], -m[9], m[5], m[13] * u],
            [m[3] / u, -m[11] / u, m[7] / u, m[15]],
        ])
        .transpose()
    }

    /// Whether any animation channel targets the node.
    pub fn animated_node(&self, node: usize) -> bool {
        self.list("animations").iter().any(|a| {
            a["channels"].as_array().into_iter().flatten()
                .any(|c| c["target"]["node"].as_u64() == Some(node as u64))
        })
    }

    pub fn weight_animated(&self, node: usize) -> bool {
        self.list("animations").iter().any(|a| {
            a["channels"].as_array().into_iter().flatten()
                .any(|c| c["target"]["node"].as_u64() == Some(node as u64) && c["target"]["path"] == "weights")
        })
    }

    pub fn view(&self, index: usize) -> Result<(&[u8], usize), String> {
        let view = &self.json["bufferViews"][index];
        let buffer = view["buffer"].as_u64().unwrap_or(0) as usize;
        let start = view["byteOffset"].as_u64().unwrap_or(0) as usize;
        let length = view["byteLength"].as_u64().unwrap_or(0) as usize;
        let data = self.buffers.get(buffer)
            .and_then(|buffer| {
                let bytes = match buffer {
                    Buffer::Owned(data) => data.as_slice(),
                    Buffer::Bin => {
                        let (input, range) = self.bin.as_ref()?;
                        &input[range.clone()]
                    }
                };
                bytes.get(start..start.checked_add(length)?)
            })
            .ok_or_else(|| format!("bufferView {index} lies outside its buffer"))?;
        Ok((data, view["byteStride"].as_u64().unwrap_or(0) as usize))
    }

    /// The accessor's elements as numbers, normalized integers as fractions.
    pub fn accessor(&self, index: usize) -> Result<Accessor, String> {
        let accessor = self.json["accessors"].get(index).ok_or_else(|| format!("missing accessor {index}"))?;
        let width = match accessor["type"].as_str() {
            Some("SCALAR") => 1,
            Some("VEC2") => 2,
            Some("VEC3") => 3,
            Some("VEC4" | "MAT2") => 4,
            Some("MAT3") => 9,
            Some("MAT4") => 16,
            _ => return Err(format!("accessor {index} has no type")),
        };
        let component = accessor["componentType"].as_u64().unwrap_or(0);
        let size = component_size(component).ok_or_else(|| format!("accessor {index} has no component type"))?;
        let count = accessor["count"].as_u64().unwrap_or(0) as usize;
        let normalized = accessor["normalized"].as_bool().unwrap_or(false);
        let total = count.checked_mul(width).ok_or("an accessor is too large")?;
        let mut values = vec![0.; total];
        let short = || format!("accessor {index} reads past its bufferView");
        if let Some(view) = accessor["bufferView"].as_u64() {
            let (data, stride) = self.view(view as usize)?;
            let element = width * size;
            let stride = if stride == 0 { element } else { stride };
            let offset = accessor["byteOffset"].as_u64().unwrap_or(0) as usize;
            for (row, out) in values.chunks_exact_mut(width).enumerate() {
                let start = offset + row * stride;
                let bytes = data.get(start..start + element).ok_or_else(short)?;
                for (value, bytes) in out.iter_mut().zip(bytes.chunks_exact(size)) {
                    *value = number(bytes, component, normalized);
                }
            }
        }
        if let Some(sparse) = accessor["sparse"].as_object() {
            let changed = sparse["count"].as_u64().unwrap_or(0) as usize;
            let part = |key: &str| -> Result<(&[u8], usize), String> {
                let view = sparse[key]["bufferView"].as_u64().ok_or_else(short)?;
                let (data, _) = self.view(view as usize)?;
                let offset = sparse[key]["byteOffset"].as_u64().unwrap_or(0) as usize;
                Ok((data.get(offset..).ok_or_else(short)?, 0))
            };
            let (indices, _) = part("indices")?;
            let (replacements, _) = part("values")?;
            let index_type = sparse["indices"]["componentType"].as_u64().unwrap_or(0);
            let index_size = component_size(index_type).ok_or_else(short)?;
            for row in 0..changed {
                let at = indices.get(row * index_size..(row + 1) * index_size).ok_or_else(short)?;
                let target = integer(at) as usize;
                let out = values.get_mut(target * width..(target + 1) * width).ok_or_else(short)?;
                let start = row * width * size;
                let bytes = replacements.get(start..start + width * size).ok_or_else(short)?;
                for (value, bytes) in out.iter_mut().zip(bytes.chunks_exact(size)) {
                    *value = number(bytes, component, normalized);
                }
            }
        }
        Ok(Accessor { values, width })
    }

    /// An index accessor, exact for all 32 bits.
    pub fn indices(&self, index: usize) -> Result<Vec<u32>, String> {
        let accessor = self.json["accessors"].get(index).ok_or_else(|| format!("missing accessor {index}"))?;
        let component = accessor["componentType"].as_u64().unwrap_or(0);
        let (Some(view), Some(size), None) = (
            accessor["bufferView"].as_u64(),
            component_size(component),
            accessor["sparse"].as_object(),
        ) else {
            return Ok(self.accessor(index)?.values.iter().map(|&v| v as u32).collect());
        };
        let (data, stride) = self.view(view as usize)?;
        let stride = if stride == 0 { size } else { stride };
        let offset = accessor["byteOffset"].as_u64().unwrap_or(0) as usize;
        (0..accessor["count"].as_u64().unwrap_or(0) as usize)
            .map(|i| {
                let start = offset + i * stride;
                data.get(start..start + size).map(integer).ok_or_else(|| "indices read past their bufferView".into())
            })
            .collect()
    }
}

fn component_size(component: u64) -> Option<usize> {
    match component {
        5120 | 5121 => Some(1),
        5122 | 5123 => Some(2),
        5125 | 5126 => Some(4),
        _ => None,
    }
}

fn integer(bytes: &[u8]) -> u32 {
    let mut out = [0; 4];
    out[..bytes.len().min(4)].copy_from_slice(&bytes[..bytes.len().min(4)]);
    u32::from_le_bytes(out)
}

fn number(bytes: &[u8], component: u64, normalized: bool) -> f32 {
    match component {
        5120 => {
            let v = f32::from(bytes[0] as i8);
            if normalized { (v / 127.).max(-1.) } else { v }
        }
        5121 => {
            let v = f32::from(bytes[0]);
            if normalized { v / 255. } else { v }
        }
        5122 => {
            let v = f32::from(i16::from_le_bytes([bytes[0], bytes[1]]));
            if normalized { (v / 32767.).max(-1.) } else { v }
        }
        5123 => {
            let v = f32::from(u16::from_le_bytes([bytes[0], bytes[1]]));
            if normalized { v / 65535. } else { v }
        }
        5125 => integer(bytes) as f32,
        _ => f32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]),
    }
}
