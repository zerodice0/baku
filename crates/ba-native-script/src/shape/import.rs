//! Native pure-Rust scene importer (`.blend`, `.glb`, `.gltf`, `.obj`, `.stl`) and mesh compare.
//! Zero `libbaku` / daemon dependency; enforces `--root` confinement when `draft.root` is set.
use super::diag;
use crate::{Draft, Geometry, Material, Object, Transform};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError, mesh::MeshGeometry};
use anyhow::{Context, Result, bail, ensure};
use base64::{Engine, engine::general_purpose::STANDARD};
use glam::{Mat4, Quat, Vec3};
use serde_json::{Value, json};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

pub(super) fn resolve_confined(draft: &Draft, raw: &str) -> Result<PathBuf> {
    let p = Path::new(raw);
    if let Some(root) = &draft.root {
        let base = fs::canonicalize(root)
            .with_context(|| diag::Diagnostic::new("BA404", format!("invalid root '{}'", root.display())))?;
        let cand = if p.is_absolute() { p.to_path_buf() } else { base.join(p) };
        let canon = fs::canonicalize(&cand)
            .with_context(|| diag::Diagnostic::new("BA404", format!("cannot find import file '{raw}'")))?;
        ensure!(
            canon.starts_with(&base),
            diag::Diagnostic::new("BA404", format!("import path '{raw}' escapes root '{}' | fix: use a path inside the root", base.display()))
        );
        Ok(canon)
    } else {
        fs::canonicalize(p).with_context(|| diag::Diagnostic::new("BA404", format!("cannot find import file '{raw}'")))
    }
}

struct ImportedMesh {
    name: String,
    positions: Vec<[f32; 3]>,
    indices: Vec<[u32; 3]>,
    uv: Vec<[f32; 2]>,
    material: Option<usize>,
}

struct ImportedMat {
    name: String,
    base_color: [f32; 4],
    metallic: f32,
    roughness: f32,
    emission: [f32; 3],
    emission_strength: f32,
    transmission: f32,
}

impl Default for ImportedMat {
    fn default() -> Self {
        Self {
            name: "Imported Material".into(),
            base_color: [1.; 4],
            metallic: 0.0,
            roughness: 0.5,
            emission: [0.0; 3],
            emission_strength: 0.0,
            transmission: 0.0,
        }
    }
}

#[derive(Clone, Copy)]
pub(super) struct ImportPlacement {
    pub scale: f32,
    pub at: [f32; 3],
}

impl ImportPlacement {
    fn from_options(p: &Value) -> Result<Self> {
        let scale = if p["scale"].is_null() { 1. } else { super::num(&p["scale"], "import scale")? };
        ensure!(scale.is_normal(), diag::Diagnostic::new("BA302", format!("import scale is {scale} | fix: pass a finite nonzero scale")));
        let at = p.get("at").or_else(|| p.get("offset")).filter(|v| !v.is_null())
            .map(|v| super::point(v, "import at").map(|v| v.to_array())).transpose()?.unwrap_or_default();
        Ok(Self { scale, at })
    }

    pub fn matrix(self) -> Mat4 {
        Mat4::from_scale_rotation_translation(Vec3::splat(self.scale), Quat::IDENTITY, self.at.into())
    }
}

pub(super) fn import_name(prefix: &str, name: &str, used: &mut HashSet<String>, replace: bool) -> String {
    let stem = format!("{prefix}{name}").replace('\0', "");
    let stem = if stem.is_empty() { "Imported" } else { &stem };
    let name = &stem[..stem.floor_char_boundary(stem.len().min(63))];
    if used.insert(name.to_owned()) || replace {
        return name.to_owned();
    }
    let base = stem.rsplit_once('.')
        .filter(|(_, n)| n.len() >= 3 && n.bytes().all(|b| b.is_ascii_digit()))
        .map_or(stem, |(base, _)| base);
    for i in 1.. {
        let suffix = format!(".{i:03}");
        let n = base.floor_char_boundary(base.len().min(63 - suffix.len()));
        let candidate = format!("{}{suffix}", &base[..n]);
        if used.insert(candidate.clone()) {
            return candidate;
        }
    }
    unreachable!()
}

fn read_le_u32(b: &[u8], off: usize) -> Option<u32> {
    Some(u32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}
fn read_le_u16(b: &[u8], off: usize) -> Option<u16> {
    Some(u16::from_le_bytes(b.get(off..off + 2)?.try_into().ok()?))
}
fn read_le_f32(b: &[u8], off: usize) -> Option<f32> {
    Some(f32::from_le_bytes(b.get(off..off + 4)?.try_into().ok()?))
}

fn load_gltf(path: &Path, warnings: &mut Vec<String>) -> Result<(Vec<ImportedMesh>, Vec<ImportedMat>)> {
    let bytes = fs::read(path).with_context(|| format!("read '{}'", path.display()))?;
    let (root, glb_bin): (Value, Option<Vec<u8>>) = if bytes.starts_with(b"glTF") {
        ensure!(bytes.len() >= 12, "truncated GLB header");
        let mut off = 12usize;
        let mut json_val = None;
        let mut bin_val = None;
        while let Some(hdr_end) = off.checked_add(8) && hdr_end <= bytes.len() {
            let len = read_le_u32(&bytes, off).context("truncated GLB chunk len")? as usize;
            let ty = &bytes[off + 4..hdr_end];
            let chunk_end = hdr_end.checked_add(len).filter(|&e| e <= bytes.len()).context("truncated GLB chunk")?;
            if ty == b"JSON" {
                json_val = Some(serde_json::from_slice(&bytes[hdr_end..chunk_end])?);
            } else if ty == b"BIN\0" {
                bin_val = Some(bytes[hdr_end..chunk_end].to_vec());
            }
            off = chunk_end;
        }
        (json_val.context("GLB missing JSON chunk")?, bin_val)
    } else {
        (serde_json::from_slice(&bytes)?, None)
    };

    let parent = path.parent().unwrap_or_else(|| Path::new("."));
    let mut buffers: Vec<Vec<u8>> = Vec::new();
    for (i, buf) in root["buffers"].as_array().into_iter().flatten().enumerate() {
        if let Some(uri) = buf["uri"].as_str() {
            if let Some(rest) = uri.strip_prefix("data:")
                && let Some((_, b64)) = rest.split_once(";base64,")
            {
                buffers.push(STANDARD.decode(b64)?);
            } else {
                let bp = parent.join(uri);
                ensure!(fs::canonicalize(&bp)?.starts_with(fs::canonicalize(parent)?), "glTF buffer escapes directory");
                buffers.push(fs::read(bp)?);
            }
        } else if i == 0 && let Some(b) = &glb_bin {
            buffers.push(b.clone());
        } else {
            buffers.push(Vec::new());
        }
    }
    let views = root["bufferViews"].as_array().cloned().unwrap_or_default();
    let accessors = root["accessors"].as_array().cloned().unwrap_or_default();
    let slice_accessor = |idx: usize, expected_elem: usize| -> Option<(&[u8], usize, usize, u64)> {
        let acc = accessors.get(idx)?;
        if !acc["sparse"].is_null() { return None; }
        let bv = views.get(acc["bufferView"].as_u64()? as usize)?;
        let buf = buffers.get(bv["buffer"].as_u64()? as usize)?;
        let boff = usize::try_from(bv["byteOffset"].as_u64().unwrap_or(0)).ok()?
            .checked_add(usize::try_from(acc["byteOffset"].as_u64().unwrap_or(0)).ok()?)?;
        let count = usize::try_from(acc["count"].as_u64()?).ok()?;
        let comp = acc["componentType"].as_u64()?;
        let comp_sz: usize = match comp { 5120 | 5121 => 1, 5122 | 5123 => 2, 5125 | 5126 => 4, _ => return None };
        let elem: usize = match acc["type"].as_str()? { "SCALAR" => 1, "VEC2" => 2, "VEC3" => 3, "VEC4" => 4, _ => return None };
        if elem != expected_elem { return None; }
        let item_sz = comp_sz.checked_mul(elem)?;
        let stride = match bv["byteStride"].as_u64() {
            Some(s) => usize::try_from(s).ok().filter(|&v| v >= item_sz)?,
            None => item_sz,
        };
        if count > 0 {
            let end = boff.checked_add(stride.checked_mul(count - 1)?)?.checked_add(item_sz)?;
            if end > buf.len() { return None; }
        } else if boff > buf.len() {
            return None;
        }
        Some((&buf[boff..], count, stride, comp))
    };

    for (key, feature) in [("animations", "actions"), ("skins", "armatures"), ("images", "image textures and samplers")] {
        if root[key].as_array().is_some_and(|a| !a.is_empty()) {
            warnings.push(format!("glTF {feature} omitted by the shape mesh reader; use asset.import to retain them"));
        }
    }
    let mut mats = Vec::new();
    for m in root["materials"].as_array().into_iter().flatten() {
        let pbr = &m["pbrMetallicRoughness"];
        let mut im = ImportedMat::default();
        if let Some(name) = m["name"].as_str() { im.name = name.to_owned(); }
        if let Some(bc) = pbr["baseColorFactor"].as_array().filter(|a| a.len() == 4) {
            im.base_color = [bc[0].as_f64().unwrap_or(1.0) as f32, bc[1].as_f64().unwrap_or(1.0) as f32, bc[2].as_f64().unwrap_or(1.0) as f32, bc[3].as_f64().unwrap_or(1.0) as f32];
        }
        im.metallic = pbr["metallicFactor"].as_f64().unwrap_or(1.0) as f32;
        im.roughness = pbr["roughnessFactor"].as_f64().unwrap_or(1.0) as f32;
        if let Some(ef) = m["emissiveFactor"].as_array().filter(|a| a.len() == 3) {
            im.emission = [ef[0].as_f64().unwrap_or(0.0) as f32, ef[1].as_f64().unwrap_or(0.0) as f32, ef[2].as_f64().unwrap_or(0.0) as f32];
            if im.emission.iter().any(|&v| v > 0.0) { im.emission_strength = 1.0; }
        }
        let extensions = &m["extensions"];
        im.transmission = extensions["KHR_materials_transmission"]["transmissionFactor"].as_f64().unwrap_or(0.) as f32;
        if let Some(strength) = extensions["KHR_materials_emissive_strength"]["emissiveStrength"].as_f64() {
            im.emission_strength = strength as f32;
        }
        for extension in extensions.as_object().into_iter().flatten().map(|(name, _)| name) {
            if !matches!(extension.as_str(), "KHR_materials_transmission" | "KHR_materials_emissive_strength") {
                warnings.push(format!("material '{}': glTF extension {extension} omitted", im.name));
            }
        }
        mats.push(im);
    }

    let nodes = root["nodes"].as_array().cloned().unwrap_or_default();
    let mut has_parent = vec![false; nodes.len()];
    for n in &nodes {
        for c in n["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            if let Some(s) = has_parent.get_mut(c as usize) { *s = true; }
        }
    }
    let meshes = root["meshes"].as_array().cloned().unwrap_or_default();
    let mut out = Vec::new();

    fn node_mat(n: &Value) -> Mat4 {
        if let Some(m) = n["matrix"].as_array().filter(|a| a.len() == 16) {
            let mut cols = [0.0f32; 16];
            for (i, v) in m.iter().enumerate() { cols[i] = v.as_f64().unwrap_or(0.0) as f32; }
            return Mat4::from_cols_array(&cols);
        }
        let t = n["translation"].as_array().filter(|a| a.len() == 3).map(|a| Vec3::new(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32)).unwrap_or(Vec3::ZERO);
        let r_raw = n["rotation"].as_array().filter(|a| a.len() == 4).map(|a| Quat::from_xyzw(a[0].as_f64().unwrap_or(0.0) as f32, a[1].as_f64().unwrap_or(0.0) as f32, a[2].as_f64().unwrap_or(0.0) as f32, a[3].as_f64().unwrap_or(1.0) as f32)).unwrap_or(Quat::IDENTITY);
        let r = if r_raw.length_squared().is_finite() && r_raw.length_squared() > 1e-12 { r_raw.normalize() } else { Quat::IDENTITY };
        let s = n["scale"].as_array().filter(|a| a.len() == 3).map(|a| Vec3::new(a[0].as_f64().unwrap_or(1.0) as f32, a[1].as_f64().unwrap_or(1.0) as f32, a[2].as_f64().unwrap_or(1.0) as f32)).unwrap_or(Vec3::ONE);
        Mat4::from_scale_rotation_translation(s, r, t)
    }

    let mut visited = vec![false; nodes.len()];
    let mut stack: Vec<(usize, Mat4)> = (0..nodes.len()).filter(|&i| !has_parent[i]).map(|i| (i, Mat4::IDENTITY)).collect();
    while let Some((ni, parent_m)) = stack.pop() {
        if ni >= nodes.len() || visited[ni] { continue; }
        visited[ni] = true;
        let n = &nodes[ni];
        let world = parent_m * node_mat(n);
        let flip = world.determinant() < 0.0;
        if let Some(mi) = n["mesh"].as_u64()
            && let Some(m) = meshes.get(mi as usize)
        {
            let base_name = n["name"].as_str().or_else(|| m["name"].as_str()).unwrap_or("Imported");
            let prims = m["primitives"].as_array().cloned().unwrap_or_default();
            for (pi, prim) in prims.iter().enumerate() {
                if prim["mode"].as_u64().unwrap_or(4) != 4 {
                    warnings.push(format!("glTF '{base_name}' primitive {pi}: non-triangle mesh omitted"));
                    continue;
                }
                if prim["targets"].as_array().is_some_and(|targets| !targets.is_empty()) {
                    warnings.push(format!("glTF '{base_name}' primitive {pi}: shape keys omitted"));
                }
                for attribute in prim["attributes"].as_object().into_iter().flatten().map(|(key, _)| key) {
                    if !matches!(attribute.as_str(), "POSITION" | "TEXCOORD_0" | "JOINTS_0" | "WEIGHTS_0") {
                        warnings.push(format!("glTF '{base_name}' primitive {pi}: attribute {attribute} omitted"));
                    }
                }
                let Some(pos_idx) = prim["attributes"]["POSITION"].as_u64() else { continue };
                let Some((pbuf, pcnt, pstride, 5126)) = slice_accessor(pos_idx as usize, 3) else {
                    bail!("glTF '{base_name}' primitive {pi}: unreadable POSITION accessor");
                };
                let texcoords = prim["attributes"]["TEXCOORD_0"].as_u64().map(|uv| {
                    let (bytes, count, stride, component) = slice_accessor(uv as usize, 2)
                        .with_context(|| format!("glTF '{base_name}' primitive {pi}: unreadable TEXCOORD_0 accessor"))?;
                    ensure!(count == pcnt, "glTF TEXCOORD_0 count does not match POSITION");
                    let normalized = accessors[uv as usize]["normalized"] == true;
                    (0..count).map(|i| {
                        let offset = i * stride;
                        let [u, v] = match component {
                            5126 => [read_le_f32(bytes, offset).unwrap(), read_le_f32(bytes, offset + 4).unwrap()],
                            5121 if normalized => [bytes[offset] as f32 / 255., bytes[offset + 1] as f32 / 255.],
                            5123 if normalized => [read_le_u16(bytes, offset).unwrap() as f32 / 65535., read_le_u16(bytes, offset + 2).unwrap() as f32 / 65535.],
                            _ => bail!("unsupported glTF TEXCOORD_0 component type"),
                        };
                        ensure!(u.is_finite() && v.is_finite(), "non-finite glTF texture coordinate");
                        Ok([u, 1. - v])
                    }).collect::<Result<Vec<_>>>()
                }).transpose()?;
                // Exact bit-canonical weld (collapsing -0.0 -> 0.0) so UV/normal-split glTF vertices stay watertight for QA & CSG.
                let mut weld: HashMap<[u32; 3], u32> = HashMap::with_capacity(pcnt);
                let mut remap = Vec::with_capacity(pcnt);
                let mut positions = Vec::with_capacity(pcnt);
                let mut ok_pos = true;
                for k in 0..pcnt {
                    let o = k * pstride;
                    let (Some(x), Some(y), Some(z)) = (read_le_f32(pbuf, o), read_le_f32(pbuf, o + 4), read_le_f32(pbuf, o + 8)) else {
                        ok_pos = false;
                        break;
                    };
                    let v = world.transform_point3(Vec3::new(x, y, z));
                    let p3 = [v.x, -v.z, v.y];
                    let key = [
                        (if p3[0] == 0.0 { 0.0f32 } else { p3[0] }).to_bits(),
                        (if p3[1] == 0.0 { 0.0f32 } else { p3[1] }).to_bits(),
                        (if p3[2] == 0.0 { 0.0f32 } else { p3[2] }).to_bits(),
                    ];
                    let id = *weld.entry(key).or_insert_with(|| {
                        let next = positions.len() as u32;
                        positions.push(p3);
                        next
                    });
                    remap.push(id);
                }
                if !ok_pos { continue; }
                let raw_idx: Vec<u32> = if let Some(ii) = prim["indices"].as_u64() {
                    let (ibuf, icnt, istride, icomp) = slice_accessor(ii as usize, 1)
                        .with_context(|| format!("glTF '{base_name}' primitive {pi}: unreadable index accessor"))?;
                    ensure!(matches!(icomp, 5121 | 5123 | 5125), "unsupported glTF index component type");
                    (0..icnt).filter_map(|k| {
                        let o = k * istride;
                        match icomp {
                            5121 => ibuf.get(o).map(|&b| u32::from(b)),
                            5123 => read_le_u16(ibuf, o).map(u32::from),
                            5125 => read_le_u32(ibuf, o),
                            _ => None,
                        }
                    }).collect()
                } else {
                    (0..pcnt as u32).collect()
                };
                ensure!(raw_idx.len().is_multiple_of(3) && raw_idx.iter().all(|&i| (i as usize) < pcnt),
                    "glTF '{base_name}' primitive {pi}: invalid triangle indices");
                let mut indices = Vec::with_capacity(raw_idx.len() / 3);
                let mut uv = Vec::new();
                if texcoords.is_some() { uv.reserve_exact(raw_idx.len()); }
                for tri in raw_idx.as_chunks::<3>().0 {
                    if let (Some(&a), Some(&b), Some(&c)) = (remap.get(tri[0] as usize), remap.get(tri[1] as usize), remap.get(tri[2] as usize))
                        && a != b && b != c && a != c
                    {
                        indices.push(if flip { [a, c, b] } else { [a, b, c] });
                        if let Some(texcoords) = &texcoords {
                            let mut indices = *tri;
                            if flip { indices.swap(1, 2); }
                            uv.extend(indices.map(|i| texcoords[i as usize]));
                        }
                    }
                }
                if indices.is_empty() { continue; }
                let material = prim["material"].as_u64().map(|i| i as usize);
                let name = if prims.len() > 1 { format!("{base_name}_{pi}") } else { base_name.to_owned() };
                out.push(ImportedMesh { name, positions, indices, uv, material });
            }
        }
        for c in n["children"].as_array().into_iter().flatten().filter_map(Value::as_u64) {
            if let Ok(ci) = usize::try_from(c) && ci < nodes.len() && !visited[ci] {
                stack.push((ci, world));
            }
        }
    }
    Ok((out, mats))
}

fn load_obj(path: &Path, warnings: &mut Vec<String>) -> Result<Vec<ImportedMesh>> {
    let text = fs::read_to_string(path).with_context(|| format!("read '{}'", path.display()))?;
    let mut all_v: Vec<[f32; 3]> = Vec::new();
    let mut groups: Vec<(String, Vec<[u32; 3]>)> = Vec::new();
    let mut cur_name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Imported").to_owned();
    let mut cur_tris: Vec<[u32; 3]> = Vec::new();
    let mut omitted = [false; 3];
    for line in text.lines() {
        let s = line.trim();
        if let Some(rest) = s.strip_prefix("v ") {
            let nums: Vec<f32> = rest.split_whitespace().filter_map(|t| t.parse().ok()).collect();
            if nums.len() >= 3 { all_v.push([nums[0], nums[1], nums[2]]); }
        } else if let Some(rest) = s.strip_prefix("o ").or_else(|| s.strip_prefix("g ")) {
            if !cur_tris.is_empty() {
                groups.push((cur_name.clone(), std::mem::take(&mut cur_tris)));
            }
            let n = rest.trim();
            if !n.is_empty() { cur_name = n.to_owned(); }
        } else if s.starts_with("vt ") {
            omitted[0] = true;
        } else if s.starts_with("vn ") {
            omitted[1] = true;
        } else if s.starts_with("mtllib ") || s.starts_with("usemtl ") {
            omitted[2] = true;
        } else if let Some(rest) = s.strip_prefix("f ") {
            let idxs: Vec<u32> = rest.split_whitespace().filter_map(|tok| {
                let raw: i64 = tok.split('/').next()?.parse().ok()?;
                let resolved = if raw < 0 { all_v.len() as i64 + raw } else { raw - 1 };
                u32::try_from(resolved).ok().filter(|&v| (v as usize) < all_v.len())
            }).collect();
            if idxs.len() >= 3 {
                for k in 1..(idxs.len() - 1) {
                    cur_tris.push([idxs[0], idxs[k], idxs[k + 1]]);
                }
            }
        }
    }
    if !cur_tris.is_empty() { groups.push((cur_name, cur_tris)); }
    let mut out = Vec::new();
    for (name, tris) in groups {
        let mut remap = HashMap::new();
        let mut positions = Vec::new();
        let mut indices = Vec::with_capacity(tris.len());
        for t in tris {
            let mut nt = [0u32; 3];
            for k in 0..3 {
                nt[k] = *remap.entry(t[k]).or_insert_with(|| {
                    let id = positions.len() as u32;
                    positions.push(all_v[t[k] as usize]);
                    id
                });
            }
            indices.push(nt);
        }
        out.push(ImportedMesh { name, positions, indices, uv: Vec::new(), material: None });
    }
    for (present, feature) in omitted.into_iter().zip(["UVs", "custom normals", "material library and face slots"]) {
        if present { warnings.push(format!("OBJ {feature} omitted by the shape mesh reader; use asset.import to retain them")); }
    }
    Ok(out)
}

fn load_stl(path: &Path) -> Result<Vec<ImportedMesh>> {
    let bytes = fs::read(path).with_context(|| format!("read '{}'", path.display()))?;
    let name = path.file_stem().and_then(|s| s.to_str()).unwrap_or("Imported").to_owned();
    let mut positions = Vec::new();
    let mut indices = Vec::new();
    if bytes.len() >= 84 {
        let count = read_le_u32(&bytes, 80).unwrap_or(0) as usize;
        if count.checked_mul(50).and_then(|n| n.checked_add(84)) == Some(bytes.len()) {
            for i in 0..count {
                let o = 84 + i * 50 + 12;
                let base = positions.len() as u32;
                for v in 0..3 {
                    let vo = o + v * 12;
                    positions.push([read_le_f32(&bytes, vo).unwrap(), read_le_f32(&bytes, vo + 4).unwrap(), read_le_f32(&bytes, vo + 8).unwrap()]);
                }
                indices.push([base, base + 1, base + 2]);
            }
            return Ok(vec![ImportedMesh { name, positions, indices, uv: Vec::new(), material: None }]);
        }
    }
    let text = String::from_utf8_lossy(&bytes);
    let mut tri = Vec::new();
    for line in text.lines() {
        let s = line.trim();
        if let Some(rest) = s.strip_prefix("vertex ") {
            let n: Vec<f32> = rest.split_whitespace().filter_map(|t| t.parse().ok()).collect();
            if n.len() >= 3 { tri.push([n[0], n[1], n[2]]); }
            if tri.len() == 3 {
                let base = positions.len() as u32;
                positions.append(&mut tri);
                indices.push([base, base + 1, base + 2]);
            }
        }
    }
    Ok(vec![ImportedMesh { name, positions, indices, uv: Vec::new(), material: None }])
}

pub(super) fn import_file(draft: &mut Draft, p: &Value) -> Result<Value> {
    let raw = p["path"].as_str().ok_or_else(|| diag::err("BA301", "import() requires a file path", None, "doc.import('model.glb')", None))?;
    let path = resolve_confined(draft, raw)?;
    let ext = path.extension().and_then(|s| s.to_str()).unwrap_or("").to_ascii_lowercase();
    let placement = ImportPlacement::from_options(p)?;
    if ext == "blend" {
        return super::blend_import::import(draft, &path, p, placement);
    }
    let mut warnings = Vec::new();
    let (loaded, material_data) = match ext.as_str() {
        "glb" | "gltf" => load_gltf(&path, &mut warnings)?,
        "obj" => (load_obj(&path, &mut warnings)?, Vec::new()),
        "stl" => (load_stl(&path)?, Vec::new()),
        other => bail!(diag::Diagnostic::new("BA404", format!("unsupported import format '.{other}' | fix: use .blend, .glb, .gltf, .obj or .stl"))),
    };
    let prefix = p["prefix"].as_str().unwrap_or("");
    let replace = p["replace"].as_bool().unwrap_or(false);
    let transform = placement.matrix();
    let mut used: HashSet<String> = draft.doc.meshes.iter().map(|o| o.name.clone()).collect();
    used.extend(draft.doc.studio["objects"].as_array().into_iter().flatten()
        .filter_map(|o| o["name"].as_str()).map(str::to_owned));
    used.extend(["Camera".into(), "Light".into()]);
    let mut assigned = HashSet::new();
    let mut imported = Vec::new();
    let mut used_materials: HashSet<_> = draft.doc.materials.iter().map(|m| m.name.clone()).collect();
    let mut names_by_material = HashMap::new();
    let mut materials = Vec::new();
    for mut item in loaded {
        if transform != Mat4::IDENTITY {
            for pt in &mut item.positions {
                *pt = transform.transform_point3((*pt).into()).to_array();
            }
        }
        if placement.scale < 0. {
            for tri in &mut item.indices { tri.swap(1, 2); }
            for uv in item.uv.as_chunks_mut::<3>().0 { uv.swap(1, 2); }
        }
        let requested = import_name(prefix, &item.name, &mut HashSet::new(), false);
        let replacing = replace && !assigned.contains(&requested)
            && draft.doc.meshes.iter().any(|o| o.name == requested);
        let name = import_name(prefix, &item.name, &mut used, replacing);
        assigned.insert(name.clone());
        let vcount = item.positions.len();
        let tcount = item.indices.len();
        let geom = Geometry { positions: item.positions, indices: item.indices };
        let final_name = if replacing && let Some(ex) = draft.doc.meshes.iter_mut().find(|m| m.name == name) {
            ex.geometry = geom.into();
            ex.transform = Transform::default();
            draft.dirty = true;
            name
        } else {
            let res = draft.add("Imported", &json!({"name": name}), geom)?;
            draft.dirty = true;
            res["object"].as_str().unwrap_or(&name).to_owned()
        };
        let material = item.material.map(|i| {
            let m = material_data.get(i).context("glTF primitive material index is out of range")?;
            let name = names_by_material.entry(i).or_insert_with(|| {
                let name = import_name(prefix, &m.name, &mut used_materials, false);
                materials.push(json!({"name":name,"diffuse_color":m.base_color,
                    "metallic":m.metallic,"roughness":m.roughness,"emission_color":m.emission,
                    "emission_strength":m.emission_strength,"transmission":m.transmission,"use_nodes":false}));
                name
            });
            Ok::<_, anyhow::Error>(name.clone())
        }).transpose()?;
        imported.push(json!({"name":final_name,"vertices":vcount,"triangles":tcount,"material":material,"uv":item.uv}));
    }
    for warning in &warnings { draft.doc.warn(warning.clone()); }
    Ok(json!({
        "ok": true,
        "path": path,
        "format": ext,
        "count": imported.len(),
        "parts": imported,
        "materials": materials,
        "warnings": warnings,
    }))
}

/// Append the same import to an already open Blender document, without converting
/// any of the destination meshes to studio records.
pub fn import_into(
    engine: &mut NativeEngine, root: Option<&Path>, params: &Value,
) -> Result<Value> {
    let mut draft = Draft { root: root.map(Path::to_owned), ..Default::default() };
    let mut names = Vec::new();
    for object in engine.document().objects() {
        let mesh = object.ty == ba_blend::scene::ObjectType::Mesh;
        names.push(json!({"name":object.name,"type":if mesh { "MESH" } else { "OTHER" }}));
        if mesh && params["replace"] == true {
            draft.doc.meshes.push(Object { name:object.name, ..Default::default() });
        }
    }
    let collections = engine.document().ids("GR")
        .map(|coll| json!({"name":coll.id_name()})).collect::<Vec<_>>();
    draft.doc.materials.extend(engine.document().ids("MA")
        .map(|mat| Material { name:mat.id_name().to_owned(), ..Default::default() }));
    let scene = engine.active_scene()?;
    let previous = engine.idprop_get(scene,"_baku_shape_imports").ok()
        .and_then(|json| serde_json::from_str::<Value>(json.as_str()?).ok())
        .unwrap_or_else(|| json!([]));
    draft.doc.studio = json!({"objects":names,"collections":collections,"shapeImports":previous}).into();
    let mut result = import_file(&mut draft, params)?;
    let Some(parts) = result["parts"].as_array() else { bail!("shape import did not report its parts"); };
    if parts.is_empty() && result["metadata"].is_null() {
        return Ok(result);
    }
    let rich = result["format"] == "blend";
    let record = result["metadata"].clone();
    let names: HashSet<_> = parts.iter().filter_map(|part| part["name"].as_str()).collect();
    draft.doc.meshes.retain(|obj| names.contains(obj.name.as_str()));
    engine.transaction_with(|engine| -> Result<()> {
        if rich {
                let mut imports = previous.as_array().cloned().unwrap_or_default();
                if let Some(old) = imports.iter().position(|old| {
                    params["replace"] == true && old["source"] == record["source"]
                        && old["prefix"] == record["prefix"]
                }) {
                    let old = imports.remove(old);
                    for row in old["objects"].as_array().into_iter().flatten() {
                        if let Some(name) = row["name"].as_str()
                            && let Ok(object) = engine.find(Kind::Object,name)
                            && engine.idprop_get(object,"_baku_shape_import").ok() == Some(old["id"].clone())
                        {
                            engine.remove_object_unlinking(object)?;
                        }
                    }
                    for row in old["collections"].as_array().into_iter().flatten().rev() {
                        if let Some(name) = row["name"].as_str()
                            && let Ok(collection) = engine.find(Kind::Collection,name)
                            && engine.idprop_get(collection,"_baku_shape_import").ok() == Some(old["id"].clone())
                        {
                            engine.remove_unlinking(collection)?;
                        }
                    }
                }
                if params["replace"] == true {
                    for &name in &names {
                        if let Ok(object) = engine.find(Kind::Object,name) {
                            engine.remove_object_unlinking(object)?;
                        }
                    }
                }
                let mut records = Vec::with_capacity(parts.len());
                for part in parts {
                    let mut item = part["record"].clone();
                    item["name"] = part["name"].clone();
                    records.push(item);
                }
                draft.doc.studio = json!({"shapeImports":[record],"objects":records}).into();
                let base = ba_blend::Blend::from_raw(
                    engine.document().to_bytes(ba_blend::Compression::Raw)?
                )?;
                let appended = super::blend_import::restore(base, &draft.doc)?;
                engine.replace_bytes(appended.into_bytes(ba_blend::Compression::Raw)?)?;
                for row in record["objects"].as_array().into_iter().flatten() {
                    if let Some(name) = row["name"].as_str()
                        && let Ok(object) = engine.find(Kind::Object,name)
                    {
                        engine.idprop_set(object,"_baku_shape_import",record["id"].clone())?;
                    }
                }
                for row in record["collections"].as_array().into_iter().flatten() {
                    if let Some(name) = row["name"].as_str()
                        && let Ok(collection) = engine.find(Kind::Collection,name)
                    {
                        engine.idprop_set(collection,"_baku_shape_import",record["id"].clone())?;
                    }
                }
                imports.push(record.clone());
                let scene = engine.active_scene()?;
                engine.idprop_set(scene,"_baku_shape_imports",json!(Value::Array(imports).to_string()))?;
                return Ok(());
        }
        let mut meshes: HashMap<_,_> = std::mem::take(&mut draft.doc.meshes).into_iter()
            .map(|mut mesh| (std::mem::take(&mut mesh.name), mesh)).collect();
        for part in parts {
            let name = part["name"].as_str().expect("shape importer part name");
            let imported = meshes.remove(name).expect("shape importer geometry");
            let uvs = serde_json::from_value(part["uv"].clone())
                .map_err(|error| ShimError::invalid(error.to_string()))?;
            let Geometry { positions, indices } = imported.geometry.into_geometry();
            let geometry = blender_mesh(positions,&indices,uvs);
            publish_mesh(engine, name, &geometry, params["replace"] == true)?;
        }
        Ok(())
    }, anyhow::Error::from)?;
    if rich {
        let object = result.as_object_mut().expect("shape import receipt");
        object.remove("metadata");
        object.remove("materials");
        for part in object.get_mut("parts").and_then(Value::as_array_mut).into_iter().flatten() {
            if let Some(row) = part.as_object_mut() {
                row.remove("record");
            }
        }
    }
    Ok(result)
}

pub fn blender_mesh(positions: Vec<[f32; 3]>, indices: &[[u32; 3]], uvs: Vec<[f32; 2]>) -> MeshGeometry {
    let mut geometry = MeshGeometry {
        positions, uvs,
        face_offsets:Vec::with_capacity(indices.len()+1),
        corner_verts:Vec::with_capacity(indices.len()*3),
        ..Default::default()
    };
    geometry.face_offsets.push(0);
    for face in indices {
        geometry.corner_verts.extend(face.map(|i| i as i32));
        geometry.face_offsets.push(geometry.corner_verts.len() as i32);
    }
    geometry
}

/// Replace only the authored object. Other instances keep the original geometry.
/// Publish `geometry` as the part `name`. Returns the object, whether it was
/// replaced, its mesh and whether the write checked every render input column.
pub fn publish_mesh(engine: &mut NativeEngine, name: &str, geometry: &MeshGeometry, replace: bool)
    -> ba_core::dom::Result<PublishedMesh>
{
    if replace && let Ok(object) = engine.find(Kind::Object,name) {
        let mut data = engine.ptr(object,"data")?.filter(|&h| engine.kind(h) == Ok(Kind::Mesh))
            .ok_or_else(|| ShimError::invalid("existing part is not a mesh"))?;
        if engine.value(data)?.int("id.us") > 1 {
            data = engine.copy_id(data)?;
            engine.set_ptr(object,"data",Some(data))?;
        }
        engine.mesh_replace_dropping_attrs(data, geometry)?;
        let typed = engine.mesh_write_is_typed(data);
        engine.set_json(object,"matrix_world",json!(Mat4::IDENTITY.to_cols_array()))?;
        return Ok(PublishedMesh { object, replaced: true, mesh: data, typed });
    }
    let data = engine.create(Kind::Mesh,name)?;
    let created = engine.mesh_replace(data,geometry).and_then(|()| {
        let typed = engine.mesh_write_is_typed(data);
        Ok((engine.create_object(name,Some(data))?, typed))
    });
    match created {
        Ok((object, typed)) => Ok(PublishedMesh { object, replaced: false, mesh: data, typed }),
        // A new part is published whole, with or without a transaction around it.
        Err(error) => {
            engine.remove(data)?;
            Err(error)
        }
    }
}

pub struct PublishedMesh {
    pub object: Handle,
    pub replaced: bool,
    pub mesh: Handle,
    pub typed: bool,
}

/// Compare two committed meshes (vertex/tri counts, AABB delta, bidirectional nearest-vertex Hausdorff/mean mm).
pub(super) fn compare_meshes(draft: &Draft, p: &Value) -> Result<Value> {
    let a_name = p["a"].as_str().or_else(|| p["object_a"].as_str()).ok_or_else(|| diag::err("BA301", "compare requires 'a' and 'b' part names", None, "", None))?;
    let b_name = p["b"].as_str().or_else(|| p["object_b"].as_str()).ok_or_else(|| diag::err("BA301", "compare requires 'a' and 'b' part names", None, "", None))?;
    let oa = draft.doc.meshes.iter().find(|m| m.name == a_name).ok_or_else(|| diag::err("BA202", format!("part '{a_name}' not found"), None, "", None))?;
    let ob = draft.doc.meshes.iter().find(|m| m.name == b_name).ok_or_else(|| diag::err("BA202", format!("part '{b_name}' not found"), None, "", None))?;
    let ma = oa.transform.matrix();
    let mb = ob.transform.matrix();
    let pa: Vec<Vec3> = oa.geometry.positions.iter().map(|&v| ma.transform_point3(Vec3::from_array(v))).collect();
    let pb: Vec<Vec3> = ob.geometry.positions.iter().map(|&v| mb.transform_point3(Vec3::from_array(v))).collect();
    // Stride to keep worst-case O(N*M) comparison bounded in wall time while sampling uniformly across the entire mesh.
    let stride = |n: usize| (n / 2048).max(1);
    let directed = |src: &[Vec3], dst: &[Vec3]| -> (f32, f32) {
        if src.is_empty() || dst.is_empty() { return (0.0, 0.0); }
        let ss = stride(src.len());
        let ds = stride(dst.len());
        let mut max_d = 0.0f32;
        let mut sum_d = 0.0f64;
        let mut cnt = 0usize;
        for &p in src.iter().step_by(ss) {
            let mut best = f32::INFINITY;
            for &q in dst.iter().step_by(ds) {
                let d2 = p.distance_squared(q);
                if d2 < best { best = d2; }
            }
            let d = best.sqrt();
            if d > max_d { max_d = d; }
            sum_d += d as f64;
            cnt += 1;
        }
        (max_d, if cnt > 0 { (sum_d / cnt as f64) as f32 } else { 0.0 })
    };
    let (h_ab, m_ab) = directed(&pa, &pb);
    let (h_ba, m_ba) = directed(&pb, &pa);
    let hausdorff_mm = (h_ab.max(h_ba) * 1000.0 * 100.0).round() / 100.0;
    let mean_mm = ((m_ab + m_ba) * 0.5 * 1000.0 * 100.0).round() / 100.0;
    Ok(json!({
        "ok": true,
        "a": a_name,
        "b": b_name,
        "vertices_a": oa.geometry.positions.len(),
        "vertices_b": ob.geometry.positions.len(),
        "triangles_a": oa.geometry.indices.len(),
        "triangles_b": ob.geometry.indices.len(),
        "hausdorff_mm": hausdorff_mm,
        "mean_mm": mean_mm,
    }))
}