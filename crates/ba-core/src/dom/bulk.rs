//! Bulk RNA mesh collection buffers over SDNA, without a Blender runtime.
//!
//! The legacy shim exposed `foreach_get`/`foreach_set` over mesh vertex, loop,
//! polygon, UV and attribute collections, plus per-vertex group weights.  The
//! native engine reads the same storage directly from SDNA: Blender 5.3's
//! `AttributeStorage` for geometry/uv/material layers, legacy `CustomData`/
//! `MVert`/`MLoop`/`MPoly` fields as a fallback, and `MDeformVert` chains for
//! vertex groups.  Writes edit the existing DATA payloads (or add the missing
//! attribute record atomically) through `Edit`; no bmesh or mesh creation is
//! involved.

use super::edit::{Edit, Key};
use super::mesh::ColumnBytes;
use super::MeshEditKind;
use super::{Handle, Kind, NativeEngine, Result, ShimError};
use rayon::prelude::*;
use ba_blend::{Blend, Endian, Value, codec::{BlockPayload, SharedDataRun}};
use std::collections::HashSet;

mod attributes;
pub use attributes::{MeshAttributeColumn, MeshAttributeInfo};
mod resolved;
pub use resolved::MeshFloatColumn;
mod paint;
mod sculpt_curve;
pub use sculpt_curve::PaintCurveRow;
mod sculpt_paint;
mod sculpt_positions;
pub(super) use sculpt_positions::SculptSurfaceCache;
mod groups;

const CD_MDEFORMVERT: i64 = 2;

const DOMAIN_POINT: i64 = 0;
const DOMAIN_EDGE: i64 = 1;
const DOMAIN_FACE: i64 = 2;
const DOMAIN_CORNER: i64 = 3;

const DT_BOOL: i64 = 0;
const DT_INT8: i64 = 1;
const DT_INT16_2D: i64 = 2;
const DT_INT32: i64 = 3;
const DT_INT32_2D: i64 = 4;
const DT_FLOAT: i64 = 5;
const DT_FLOAT2: i64 = 6;
const DT_FLOAT3: i64 = 7;
const DT_FLOAT4X4: i64 = 8;
const DT_BYTE_COLOR: i64 = 9;
const DT_FLOAT_COLOR: i64 = 10;
const DT_QUATERNION: i64 = 11;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Scalar {
    Float,
    Int,
}

#[derive(Clone, Copy, Debug)]
struct AttrLayout {
    scalar: Scalar,
    width: usize,
    stride: usize,
}

fn attr_layout(data_type: i64) -> Option<AttrLayout> {
    let layout = match data_type {
        DT_BOOL => (Scalar::Int, 1, 1),
        DT_INT8 => (Scalar::Int, 1, 1),
        DT_INT16_2D => (Scalar::Int, 2, 4),
        DT_INT32 => (Scalar::Int, 1, 4),
        DT_INT32_2D => (Scalar::Int, 2, 8),
        DT_FLOAT => (Scalar::Float, 1, 4),
        DT_FLOAT2 => (Scalar::Float, 2, 8),
        DT_FLOAT3 => (Scalar::Float, 3, 12),
        DT_FLOAT4X4 => (Scalar::Float, 16, 64),
        DT_BYTE_COLOR => (Scalar::Float, 4, 4),
        DT_FLOAT_COLOR | DT_QUATERNION => (Scalar::Float, 4, 16),
        13 => (Scalar::Float, 4, 16),
        _ => return None,
    };
    Some(AttrLayout {
        scalar: layout.0,
        width: layout.1,
        stride: layout.2,
    })
}

#[derive(Clone, Copy, Debug)]
struct MeshCounts {
    verts: usize,
    edges: usize,
    faces: usize,
    corners: usize,
}

fn mesh_counts(mesh: Value<'_>) -> Result<MeshCounts> {
    let size = |new_name: &str, old_name: &str| -> Result<usize> {
        let value = mesh.field(new_name).or_else(|| mesh.field(old_name));
        let count = value.map_or(0, |field| field.int(""));
        usize::try_from(count).map_err(|_| ShimError::invalid("negative mesh count"))
    };
    Ok(MeshCounts {
        verts: size("verts_num", "totvert")?,
        edges: size("edges_num", "totedge")?,
        faces: size("faces_num", "totpoly")?,
        corners: size("corners_num", "totloop")?,
    })
}

fn local_payload<'a>(mesh: Value<'a>, old: u64) -> Result<&'a [u8]> {
    mesh.file().local_payload(mesh.old(), old)
        .ok_or_else(|| ShimError::removed("missing mesh data block"))
}

fn draw_i16(endian: Endian, bytes: &[u8], offset: usize) -> i16 {
    let b = &bytes[offset..offset + 2];
    match endian {
        Endian::Little => i16::from_le_bytes([b[0], b[1]]),
        Endian::Big => i16::from_be_bytes([b[0], b[1]]),
    }
}

fn draw_u32(endian: Endian, bytes: &[u8], offset: usize) -> u32 {
    let b = &bytes[offset..offset + 4];
    match endian {
        Endian::Little => u32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        Endian::Big => u32::from_be_bytes([b[0], b[1], b[2], b[3]]),
    }
}

fn draw_i32(endian: Endian, bytes: &[u8], offset: usize) -> i32 {
    let b = &bytes[offset..offset + 4];
    match endian {
        Endian::Little => i32::from_le_bytes([b[0], b[1], b[2], b[3]]),
        Endian::Big => i32::from_be_bytes([b[0], b[1], b[2], b[3]]),
    }
}

fn draw_u64(endian: Endian, bytes: &[u8], offset: usize) -> u64 {
    let b = &bytes[offset..offset + 8];
    match endian {
        Endian::Little => u64::from_le_bytes(b.try_into().unwrap()),
        Endian::Big => u64::from_be_bytes(b.try_into().unwrap()),
    }
}

fn draw_i64(endian: Endian, bytes: &[u8], offset: usize) -> i64 {
    let b = &bytes[offset..offset + 8];
    match endian {
        Endian::Little => i64::from_le_bytes(b.try_into().unwrap()),
        Endian::Big => i64::from_be_bytes(b.try_into().unwrap()),
    }
}

fn draw_f32(endian: Endian, bytes: &[u8], offset: usize) -> f32 {
    f32::from_bits(draw_u32(endian, bytes, offset))
}

fn draw_ptr(endian: Endian, pointer_size: usize, bytes: &[u8], offset: usize) -> Result<u64> {
    match pointer_size {
        4 => Ok(u64::from(draw_u32(endian, bytes, offset))),
        8 => Ok(draw_u64(endian, bytes, offset)),
        _ => Err(ShimError::invalid("invalid pointer size")),
    }
}

fn put_i16(endian: Endian, dst: &mut [u8], value: i16) {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    dst[..2].copy_from_slice(&bytes);
}

pub(super) fn put_i32(endian: Endian, dst: &mut [u8], value: i32) {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    dst[..4].copy_from_slice(&bytes);
}

fn put_i64(endian: Endian, dst: &mut [u8], value: i64) {
    let bytes = match endian {
        Endian::Little => value.to_le_bytes(),
        Endian::Big => value.to_be_bytes(),
    };
    dst[..8].copy_from_slice(&bytes);
}

fn put_f32(endian: Endian, dst: &mut [u8], value: f32) {
    put_i32(endian, dst, value.to_bits() as i32);
}

pub(super) fn put_ptr(endian: Endian, pointer_size: usize, dst: &mut [u8], value: u64) -> Result<()> {
    match pointer_size {
        4 => {
            let v = u32::try_from(value).map_err(|_| ShimError::range("pointer out of range"))?;
            let bytes = match endian {
                Endian::Little => v.to_le_bytes(),
                Endian::Big => v.to_be_bytes(),
            };
            dst[..4].copy_from_slice(&bytes);
        }
        8 => {
            let bytes = match endian {
                Endian::Little => value.to_le_bytes(),
                Endian::Big => value.to_be_bytes(),
            };
            dst[..8].copy_from_slice(&bytes);
        }
        _ => return Err(ShimError::invalid("invalid pointer size")),
    }
    Ok(())
}

fn field_offset(dna: &ba_blend::Dna, ty: &str, field: &str) -> Result<usize> {
    let index = dna
        .find(ty)
        .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {ty}")))?;
    let field = dna
        .field(index, field)
        .ok_or_else(|| ShimError::unsupported(format!("missing SDNA field {ty}.{field}")))?;
    Ok(field.offset)
}

#[derive(Clone)]
struct AttrInfo {
    index: usize,
    name: String,
    data_type: i64,
    domain: i64,
    values_old: u64,
    data_ptr: u64,
    storage_type: i64,
    size: usize,
    single: bool,
}

/// `(name, data_type, bytes)` of every point-domain attribute, single values expanded.
fn raw_point_columns(mesh: Value<'_>, verts: usize) -> Result<Vec<(String, i64, Vec<u8>)>> {
    let counts = mesh_counts(mesh)?;
    collect_attrs(mesh, &counts)?
        .into_iter()
        .filter(|attr| attr.domain == DOMAIN_POINT && pointcloud_attribute_name(&attr.name).is_some())
        .map(|attr| {
            let stride = ba_blend::mesh::attribute_stride(attr.data_type as i16)
                .ok_or_else(|| ShimError::value(format!("unknown point attribute type for '{}'", attr.name)))?;
            let values = local_payload(mesh, attr.values_old)?;
            let size = if attr.single { stride } else { verts * stride };
            let values = values.get(..size).ok_or_else(|| ShimError::invalid("truncated point attribute data"))?;
            let bytes = if attr.single { values.repeat(verts) } else { values.to_vec() };
            let name = if attr.name == ".select_vert" { ".selection".to_owned() } else { attr.name };
            Ok((name, attr.data_type, bytes))
        })
        .collect()
}

fn pointcloud_attribute_name(name: &str) -> Option<&str> {
    match name {
        "position" | ".select_edge" | ".select_poly" => None,
        ".select_vert" => Some(".selection"),
        _ => Some(name),
    }
}

fn layer_bytes(layer: &ba_blend::mesh::AttributeLayer, endian: Endian, single: bool) -> Vec<u8> {
    use ba_blend::mesh::*;
    let mut data = if single { layer.element(0).unwrap_or_default().to_vec() } else { layer.data.to_vec() };
    if endian == Endian::Big {
        let component = match layer.data_type {
            ATTR_BOOL | ATTR_INT8 | ATTR_BYTE_COLOR | ATTR_STRING => 1,
            ATTR_INT16_2D => 2,
            _ => 4,
        };
        for value in data.chunks_exact_mut(component) { value.reverse(); }
    }
    data
}

fn collect_attrs(mesh: Value<'_>, counts: &MeshCounts) -> Result<Vec<AttrInfo>> {
    let raw_count = mesh.int("attribute_storage.dna_attributes_num");
    if raw_count <= 0 {
        return Ok(Vec::new());
    }
    let count =
        usize::try_from(raw_count).map_err(|_| ShimError::invalid("negative attribute count"))?;
    let mut out = Vec::with_capacity(count.min(65536));
    for (index, attr) in mesh
        .array("attribute_storage.dna_attributes")
        .take(count)
        .enumerate()
    {
        out.extend(attr_info(mesh, counts, index, attr)?);
    }
    Ok(out)
}

/// Decode one attribute record. Records without a name or data are absent.
fn attr_info(mesh: Value<'_>, counts: &MeshCounts, index: usize, attr: Value<'_>) -> Result<Option<AttrInfo>> {
    let name = attr.string("name").to_string();
    if name.is_empty() {
        return Ok(None);
    }
    let data_type = attr.int("data_type");
    let domain = attr.int("domain");
    let storage_type = attr.int("storage_type");
    let data_ptr = attr.ptr("data");
    if data_ptr == 0 {
        return Ok(None);
    }
    let domain_count = match domain {
        DOMAIN_POINT => counts.verts,
        DOMAIN_EDGE => counts.edges,
        DOMAIN_FACE => counts.faces,
        DOMAIN_CORNER => counts.corners,
        _ => 1,
    };
    let (values_old, size, single) = match storage_type {
        0 => {
            let array = attr.follow("data").filter(|v| v.ty() == "AttributeArray");
            if let Some(array) = array {
                let values = array.ptr("data");
                let size = array.int("size");
                let single = array.int("is_single") != 0;
                (values, size, single)
            } else {
                let bytes = local_payload(mesh, data_ptr)?;
                let header = mesh.header();
                let dna = mesh.file().dna();
                let data_off = field_offset(dna, "AttributeArray", "data")?;
                let size_off = field_offset(dna, "AttributeArray", "size")?;
                let single_off = field_offset(dna, "AttributeArray", "is_single")?;
                let values = draw_ptr(header.endian, header.pointer_size, bytes, data_off)?;
                let size = draw_i64(header.endian, bytes, size_off);
                let single = bytes.get(single_off).copied().unwrap_or(0) != 0;
                (values, size, single)
            }
        }
        1 => {
            let single = attr.follow("data").filter(|v| v.ty() == "AttributeSingle");
            if let Some(single) = single {
                (
                    single.ptr("data"),
                    i64::try_from(domain_count)
                        .map_err(|_| ShimError::range("attribute too large"))?,
                    true,
                )
            } else {
                let bytes = local_payload(mesh, data_ptr)?;
                let header = mesh.header();
                let data_off = field_offset(mesh.file().dna(), "AttributeSingle", "data")?;
                let values = draw_ptr(header.endian, header.pointer_size, bytes, data_off)?;
                (
                    values,
                    i64::try_from(domain_count)
                        .map_err(|_| ShimError::range("attribute too large"))?,
                    true,
                )
            }
        }
        _ => return Ok(None),
    };
    let size =
        usize::try_from(size).map_err(|_| ShimError::invalid("negative attribute size"))?;
    if values_old == 0 && size != 0 {
        return Ok(None);
    }
    Ok(Some(AttrInfo {
        index,
        name,
        data_type,
        domain,
        values_old,
        data_ptr,
        storage_type,
        size,
        single,
    }))
}

fn find_attr(
    attrs: &[AttrInfo],
    name: &str,
    domain: Option<i64>,
    data_type: Option<i64>,
) -> Option<AttrInfo> {
    attrs
        .iter()
        .find(|a| {
            a.name == name
                && domain.is_none_or(|d| a.domain == d)
                && data_type.is_none_or(|t| a.data_type == t)
        })
        .cloned()
}

fn attr_name_exists(attrs: &[AttrInfo], name: &str) -> bool {
    attrs.iter().any(|a| a.name == name)
}

fn read_attr_floats(
    mesh: Value<'_>,
    attr: &AttrInfo,
    expected: Option<usize>,
    width: usize,
) -> Result<Vec<f32>> {
    let layout = attr_layout(attr.data_type).ok_or_else(|| {
        ShimError::value(format!("unsupported attribute type {}", attr.data_type))
    })?;
    if layout.scalar != Scalar::Float {
        return Err(ShimError::value(format!(
            "expected a float collection, got integer attribute '{}'",
            attr.name
        )));
    }
    if layout.width != width {
        return Err(ShimError::value(format!(
            "{}: expected width {}, got {width}",
            attr.name, layout.width
        )));
    }
    if let Some(expected) = expected
        && attr.size != expected
    {
        return Err(ShimError::value(format!(
            "{}: attribute has {} items, expected {expected}",
            attr.name, attr.size
        )));
    }
    let count = attr.size;
    if count == 0 {
        return Ok(Vec::new());
    }
    let bytes = local_payload(mesh, attr.values_old)?;
    let items = if attr.single { 1 } else { attr.size };
    let need = items
        .checked_mul(layout.stride)
        .ok_or_else(|| ShimError::range("attribute too large"))?;
    if bytes.len() < need {
        return Err(ShimError::value(format!(
            "truncated attribute '{}'",
            attr.name
        )));
    }
    let endian = mesh.header().endian;
    let mut out = Vec::with_capacity(count.saturating_mul(width));
    for i in 0..count {
        let item = if attr.single { 0 } else { i };
        let base = item * layout.stride;
        match attr.data_type {
            DT_FLOAT | DT_FLOAT2 | DT_FLOAT3 | DT_FLOAT4X4 | DT_FLOAT_COLOR | DT_QUATERNION | 13 => {
                for c in 0..width {
                    out.push(draw_f32(endian, bytes, base + c * 4));
                }
            }
            DT_BYTE_COLOR => {
                for c in 0..4 {
                    let byte = bytes[base + c];
                    if c < 3 {
                        out.push(srgb_to_linear(byte));
                    } else {
                        out.push(f32::from(byte) / 255.0);
                    }
                }
            }
            _ => return Err(ShimError::value("unsupported float attribute type")),
        }
    }
    Ok(out)
}

fn srgb_to_linear(byte: u8) -> f32 {
    let value = f32::from(byte) / 255.0;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn read_attr_ints(
    mesh: Value<'_>,
    attr: &AttrInfo,
    expected: Option<usize>,
    width: usize,
) -> Result<Vec<i32>> {
    let layout = attr_layout(attr.data_type).ok_or_else(|| {
        ShimError::value(format!("unsupported attribute type {}", attr.data_type))
    })?;
    if layout.scalar != Scalar::Int {
        return Err(ShimError::value(format!(
            "expected an integer collection, got float attribute '{}'",
            attr.name
        )));
    }
    if layout.width != width {
        return Err(ShimError::value(format!(
            "{}: expected width {}, got {width}",
            attr.name, layout.width
        )));
    }
    if let Some(expected) = expected
        && attr.size != expected
    {
        return Err(ShimError::value(format!(
            "{}: attribute has {} items, expected {expected}",
            attr.name, attr.size
        )));
    }
    let count = attr.size;
    if count == 0 {
        return Ok(Vec::new());
    }
    let bytes = local_payload(mesh, attr.values_old)?;
    let items = if attr.single { 1 } else { attr.size };
    let need = items
        .checked_mul(layout.stride)
        .ok_or_else(|| ShimError::range("attribute too large"))?;
    if bytes.len() < need {
        return Err(ShimError::value(format!(
            "truncated attribute '{}'",
            attr.name
        )));
    }
    let endian = mesh.header().endian;
    let mut out = Vec::with_capacity(count.saturating_mul(width));
    for i in 0..count {
        let item = if attr.single { 0 } else { i };
        let base = item * layout.stride;
        match attr.data_type {
            DT_BOOL => out.push(i32::from(bytes[base] != 0)),
            DT_INT8 => out.push(i32::from(bytes[base] as i8)),
            DT_INT16_2D => {
                for c in 0..2 {
                    out.push(i32::from(draw_i16(endian, bytes, base + c * 2)));
                }
            }
            DT_INT32 => out.push(draw_i32(endian, bytes, base)),
            DT_INT32_2D => {
                for c in 0..2 {
                    out.push(draw_i32(endian, bytes, base + c * 4));
                }
            }
            _ => return Err(ShimError::value("unsupported integer attribute type")),
        }
    }
    Ok(out)
}

fn extracted_mesh(mesh: Value<'_>) -> Result<ba_blend::mesh::Mesh> {
    mesh.file().mesh(mesh.old()).map_err(ShimError::from)
}

fn read_positions(mesh: Value<'_>, attrs: &[AttrInfo], verts: usize) -> Result<Vec<f32>> {
    if let Some(attr) = find_attr(attrs, "position", Some(DOMAIN_POINT), Some(DT_FLOAT3)) {
        return read_attr_floats(mesh, &attr, Some(verts), 3);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.positions.len() != verts {
        return Err(ShimError::value("mesh position count mismatch"));
    }
    Ok(extracted
        .positions
        .iter()
        .flat_map(|p| p.iter().copied())
        .collect())
}

fn read_normals(mesh: Value<'_>, attrs: &[AttrInfo], verts: usize) -> Result<Vec<f32>> {
    if let Some(attr) = find_attr(attrs, "custom_normal", Some(DOMAIN_POINT), Some(DT_FLOAT3)) {
        return read_attr_floats(mesh, &attr, Some(verts), 3);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.normals.len() != verts {
        return Err(ShimError::value("mesh normal count mismatch"));
    }
    Ok(extracted
        .normals
        .iter()
        .flat_map(|n| n.iter().copied())
        .collect())
}

fn read_corner_verts(mesh: Value<'_>, attrs: &[AttrInfo], corners: usize) -> Result<Vec<i32>> {
    if let Some(attr) = find_attr(attrs, ".corner_vert", Some(DOMAIN_CORNER), None)
        && let Some(layout) = attr_layout(attr.data_type)
        && layout.scalar == Scalar::Int
        && layout.width == 1
    {
        return read_attr_ints(mesh, &attr, Some(corners), 1);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.corner_verts.len() != corners {
        return Err(ShimError::value("mesh corner vertex count mismatch"));
    }
    Ok(extracted.corner_verts.into_vec())
}

fn read_corner_edges(mesh: Value<'_>, attrs: &[AttrInfo], corners: usize) -> Result<Vec<i32>> {
    if let Some(attr) = find_attr(attrs, ".corner_edge", Some(DOMAIN_CORNER), None)
        && let Some(layout) = attr_layout(attr.data_type)
        && layout.scalar == Scalar::Int
        && layout.width == 1
    {
        return read_attr_ints(mesh, &attr, Some(corners), 1);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.corner_edges.len() != corners {
        return Err(ShimError::value("mesh corner edge count mismatch"));
    }
    Ok(extracted.corner_edges.into_vec())
}

fn copy_from_row<T: Copy>(column: &[T], index: usize, out: &mut [T]) -> Result<()> {
    let width = out.len();
    let row = index.checked_mul(width)
        .and_then(|start| column.get(start..start.saturating_add(width)))
        .ok_or_else(|| ShimError::range("mesh element index out of range"))?;
    out.copy_from_slice(row);
    Ok(())
}

fn face_offset_pair(mesh: Value<'_>, face: usize) -> Result<[i32; 2]> {
    let counts = mesh_counts(mesh)?;
    check_mesh_row(face, counts.faces)?;
    let mut pair = [0; 8];
    for name in ["poly_offset_indices", "face_offset_indices"] {
        let old = mesh.ptr(name);
        if old != 0 && mesh.file().read_local_payload(mesh.old(), old, face * 4, &mut pair).is_some() {
            let endian = mesh.header().endian;
            let start = draw_i32(endian, &pair, 0);
            let end = draw_i32(endian, &pair, 4);
            if start >= 0 && end >= start && end as usize <= counts.corners {
                return Ok([start, end]);
            }
            return Err(ShimError::value("invalid mesh face offsets"));
        }
    }
    let offsets = read_face_offsets(mesh, counts.faces)?;
    Ok([offsets[face], offsets[face + 1]])
}

fn read_face_offsets(mesh: Value<'_>, faces: usize) -> Result<Vec<i32>> {
    for name in ["poly_offset_indices", "face_offset_indices"] {
        let old = mesh.ptr(name);
        if old == 0 {
            continue;
        }
        let bytes = local_payload(mesh, old)?;
        let need = (faces + 1)
            .checked_mul(4)
            .ok_or_else(|| ShimError::range("mesh too large"))?;
        if bytes.len() < need {
            continue;
        }
        let endian = mesh.header().endian;
        let mut out = Vec::with_capacity(faces + 1);
        for i in 0..=faces {
            out.push(draw_i32(endian, bytes, i * 4));
        }
        return Ok(out);
    }
    let extracted = extracted_mesh(mesh)?;
    if faces == 0 {
        return Ok(Vec::new());
    }
    if extracted.face_offsets.len() != faces + 1 {
        return Err(ShimError::value("missing mesh face offsets"));
    }
    Ok(extracted.face_offsets.into_vec())
}

fn read_material_indices(mesh: Value<'_>, attrs: &[AttrInfo], faces: usize) -> Result<Vec<i32>> {
    if let Some(attr) = find_attr(attrs, "material_index", Some(DOMAIN_FACE), Some(DT_INT32)) {
        return read_attr_ints(mesh, &attr, Some(faces), 1);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.material_indices.len() != faces {
        return Err(ShimError::value("mesh material index count mismatch"));
    }
    Ok(extracted.material_indices.into_vec())
}

fn newell_polygon_vec(positions: &[f32], verts: &[i32]) -> Result<[f64; 3]> {
    let nverts = positions.len() / 3;
    let at = |v: i32| -> Result<[f64; 3]> {
        let i = usize::try_from(v)
            .ok()
            .filter(|&i| i < nverts)
            .ok_or_else(|| ShimError::invalid("polygon vertex index out of range"))?;
        Ok([
            f64::from(positions[i * 3]),
            f64::from(positions[i * 3 + 1]),
            f64::from(positions[i * 3 + 2]),
        ])
    };
    if verts.is_empty() {
        return Ok([0.0, 0.0, 0.0]);
    }
    let mut sum = [0.0_f64; 3];
    let mut prev = at(verts[verts.len() - 1])?;
    for &v in verts {
        let curr = at(v)?;
        sum[0] += (prev[1] - curr[1]) * (prev[2] + curr[2]);
        sum[1] += (prev[2] - curr[2]) * (prev[0] + curr[0]);
        sum[2] += (prev[0] - curr[0]) * (prev[1] + curr[1]);
        prev = curr;
    }
    Ok(sum)
}

fn read_polygon_normals(
    mesh: Value<'_>,
    attrs: &[AttrInfo],
    counts: &MeshCounts,
) -> Result<Vec<f32>> {
    if counts.faces == 0 {
        return Ok(Vec::new());
    }
    let positions = read_positions(mesh, attrs, counts.verts)?;
    let corners = read_corner_verts(mesh, attrs, counts.corners)?;
    let offsets = read_face_offsets(mesh, counts.faces)?;
    let mut out = Vec::with_capacity(counts.faces * 3);
    for pair in offsets.windows(2) {
        let start =
            usize::try_from(pair[0]).map_err(|_| ShimError::invalid("negative face offset"))?;
        let end =
            usize::try_from(pair[1]).map_err(|_| ShimError::invalid("negative face offset"))?;
        let verts = corners
            .get(start..end)
            .ok_or_else(|| ShimError::invalid("face offset outside corners"))?;
        let n = newell_polygon_vec(&positions, verts)?;
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        if len > 0.0 && len.is_finite() {
            out.push((n[0] / len) as f32);
            out.push((n[1] / len) as f32);
            out.push((n[2] / len) as f32);
        } else {
            out.extend_from_slice(&[0.0, 0.0, 0.0]);
        }
    }
    Ok(out)
}

fn read_polygon_centers(
    mesh: Value<'_>,
    attrs: &[AttrInfo],
    counts: &MeshCounts,
) -> Result<Vec<f32>> {
    if counts.faces == 0 {
        return Ok(Vec::new());
    }
    let positions = read_positions(mesh, attrs, counts.verts)?;
    let nverts = positions.len() / 3;
    let corners = read_corner_verts(mesh, attrs, counts.corners)?;
    let offsets = read_face_offsets(mesh, counts.faces)?;
    let mut out = Vec::with_capacity(counts.faces * 3);
    for pair in offsets.windows(2) {
        let start =
            usize::try_from(pair[0]).map_err(|_| ShimError::invalid("negative face offset"))?;
        let end =
            usize::try_from(pair[1]).map_err(|_| ShimError::invalid("negative face offset"))?;
        let verts = corners
            .get(start..end)
            .ok_or_else(|| ShimError::invalid("face offset outside corners"))?;
        if verts.is_empty() {
            out.extend_from_slice(&[0.0, 0.0, 0.0]);
            continue;
        }
        let mut sum = [0.0_f64; 3];
        for &v in verts {
            let i = usize::try_from(v)
                .ok()
                .filter(|&i| i < nverts)
                .ok_or_else(|| ShimError::invalid("polygon vertex index out of range"))?;
            sum[0] += f64::from(positions[i * 3]);
            sum[1] += f64::from(positions[i * 3 + 1]);
            sum[2] += f64::from(positions[i * 3 + 2]);
        }
        let inv = 1.0 / (verts.len() as f64);
        out.push((sum[0] * inv) as f32);
        out.push((sum[1] * inv) as f32);
        out.push((sum[2] * inv) as f32);
    }
    Ok(out)
}

fn read_polygon_areas(
    mesh: Value<'_>,
    attrs: &[AttrInfo],
    counts: &MeshCounts,
) -> Result<Vec<f32>> {
    if counts.faces == 0 {
        return Ok(Vec::new());
    }
    let positions = read_positions(mesh, attrs, counts.verts)?;
    let corners = read_corner_verts(mesh, attrs, counts.corners)?;
    let offsets = read_face_offsets(mesh, counts.faces)?;
    let mut out = Vec::with_capacity(counts.faces);
    for pair in offsets.windows(2) {
        let start =
            usize::try_from(pair[0]).map_err(|_| ShimError::invalid("negative face offset"))?;
        let end =
            usize::try_from(pair[1]).map_err(|_| ShimError::invalid("negative face offset"))?;
        let verts = corners
            .get(start..end)
            .ok_or_else(|| ShimError::invalid("face offset outside corners"))?;
        let n = newell_polygon_vec(&positions, verts)?;
        let len = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
        out.push((0.5 * len) as f32);
    }
    Ok(out)
}

/// One loop-triangle produced by polygon triangulation, matching Blender's
/// `MeshLoopTriangle` RNA record.
#[derive(Clone, Debug, PartialEq)]
pub struct MeshLoopTriangle {
    pub vertices: [i32; 3],
    pub loops: [i32; 3],
    pub polygon_index: i32,
    pub material_index: i32,
    pub use_smooth: bool,
    pub normal: [f32; 3],
    pub area: f32,
}

fn read_edge_verts(mesh: Value<'_>, attrs: &[AttrInfo], edges: usize) -> Result<Vec<i32>> {
    if let Some(attr) = find_attr(attrs, ".edge_verts", Some(DOMAIN_EDGE), Some(DT_INT32_2D)) {
        return read_attr_ints(mesh, &attr, Some(edges), 2);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.edges.len() != edges {
        return Err(ShimError::value("mesh edge count mismatch"));
    }
    let mut out = Vec::with_capacity(edges * 2);
    for &[a, b] in &extracted.edges {
        out.push(a);
        out.push(b);
    }
    Ok(out)
}

fn read_edge_float_attr(
    mesh: Value<'_>,
    attrs: &[AttrInfo],
    name: &str,
    edges: usize,
) -> Result<Vec<f32>> {
    if let Some(attr) = find_attr(attrs, name, Some(DOMAIN_EDGE), Some(DT_FLOAT)) {
        return read_attr_floats(mesh, &attr, Some(edges), 1);
    }
    Ok(vec![0.0; edges])
}

fn compute_loop_triangles(value: Value<'_>) -> Result<Vec<MeshLoopTriangle>> {
    let mesh = extracted_mesh(value)?;
    super::apimesh::api_mesh_triangles(&mesh)?
        .into_iter()
        .map(|(loops, face)| {
            let vertices = loops.map(|c| mesh.corner_verts[c]);
            let [a, b, c] = vertices.map(|v| glam::Vec3::from_array(mesh.positions[v as usize]));
            let cross = (b - a).cross(c - a);
            Ok(MeshLoopTriangle {
                vertices,
                loops: loops.map(|i| i as i32),
                polygon_index: face as i32,
                material_index: mesh.material_indices.get(face).copied().unwrap_or(0),
                use_smooth: mesh.sharp_face.get(face) != Some(&true),
                normal: cross.normalize_or_zero().to_array(),
                area: cross.length() * 0.5,
            })
        })
        .collect()
}

fn read_sharp_faces(mesh: Value<'_>, attrs: &[AttrInfo], faces: usize) -> Result<Vec<i32>> {
    if let Some(attr) = find_attr(attrs, "sharp_face", Some(DOMAIN_FACE), Some(DT_BOOL)) {
        return read_attr_ints(mesh, &attr, Some(faces), 1);
    }
    let extracted = extracted_mesh(mesh)?;
    if extracted.sharp_face.len() != faces {
        return Err(ShimError::value("mesh sharp face count mismatch"));
    }
    Ok(extracted.sharp_face.iter().map(|&b| i32::from(b)).collect())
}

fn is_uv_component(name: &str) -> bool {
    matches!(name, "vector" | "uv" | "UV" | "uvs")
}

struct UvRequest {
    layer: Option<String>,
}

fn uv_request(collection: &str, attribute: &str) -> Result<Option<UvRequest>> {
    let rest = if let Some(r) = collection.strip_prefix("uv_layers") {
        r
    } else if let Some(r) = collection.strip_prefix("uv_layer") {
        r
    } else {
        return Ok(None);
    };
    if !rest.is_empty()
        && !rest
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '.' | ':' | '/' | '['))
    {
        return Ok(None);
    }
    let trimmed = rest
        .trim_start_matches(['.', ':', '/', '['])
        .trim_end_matches(']');
    let trimmed = trimmed
        .strip_suffix(".uv")
        .or_else(|| trimmed.strip_suffix(".data"))
        .unwrap_or(trimmed);
    let mut layer = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    let mut component = attribute;
    let mut valid = true;
    if let Some((base, last)) = attribute.rsplit_once('.')
        && is_uv_component(last)
    {
        if layer.is_some() && layer.as_deref() != Some(base) {
            return Err(ShimError::value("conflicting UV layer names"));
        }
        if layer.is_none() {
            layer = Some(base.to_string());
        }
        component = last;
    }
    if !is_uv_component(component) {
        if layer.is_none() && !attribute.is_empty() {
            layer = Some(attribute.to_string());
        } else {
            valid = attribute.is_empty() && layer.is_some();
        }
    }
    if !valid {
        return Err(ShimError::value(format!(
            "unsupported UV property '{attribute}' (expected 'vector' or 'uv')"
        )));
    }
    Ok(Some(UvRequest { layer }))
}

fn active_uv_name(mesh: Value<'_>, attrs: &[AttrInfo]) -> Option<String> {
    let active = mesh.string("active_uv_map_attribute");
    if !active.is_empty() {
        return Some(active.to_string());
    }
    let default = mesh.string("default_uv_map_attribute");
    if !default.is_empty() {
        return Some(default.to_string());
    }
    if attrs
        .iter()
        .any(|a| a.name == "UVMap" && a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2)
    {
        return Some("UVMap".into());
    }
    attrs
        .iter()
        .find(|a| a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2)
        .map(|a| a.name.clone())
}

fn read_uvs(
    mesh: Value<'_>,
    attrs: &[AttrInfo],
    corners: usize,
    requested: Option<&str>,
) -> Result<Vec<f32>> {
    if let Some(name) = requested {
        if let Some(attr) = find_attr(attrs, name, Some(DOMAIN_CORNER), Some(DT_FLOAT2)) {
            return read_attr_floats(mesh, &attr, Some(corners), 2);
        }
        let extracted = extracted_mesh(mesh)?;
        if let Some(layer) = extracted.uv_maps.iter().find(|l| l.name == name) {
            if layer.values.len() != corners {
                return Err(ShimError::value("UV layer corner count mismatch"));
            }
            return Ok(layer
                .values
                .iter()
                .flat_map(|uv| uv.iter().copied())
                .collect());
        }
        return Err(ShimError::missing(format!("UV layer {name:?}")));
    }
    if let Some(name) = active_uv_name(mesh, attrs) {
        if let Some(attr) = find_attr(attrs, &name, Some(DOMAIN_CORNER), Some(DT_FLOAT2)) {
            return read_attr_floats(mesh, &attr, Some(corners), 2);
        }
        let extracted = extracted_mesh(mesh)?;
        if let Some(layer) = extracted.uv_maps.iter().find(|l| l.name == name) {
            if layer.values.len() != corners {
                return Err(ShimError::value("UV layer corner count mismatch"));
            }
            return Ok(layer
                .values
                .iter()
                .flat_map(|uv| uv.iter().copied())
                .collect());
        }
    }
    let extracted = extracted_mesh(mesh)?;
    if let Some(layer) = extracted.uv_maps.first() {
        if layer.values.len() != corners {
            return Err(ShimError::value("UV layer corner count mismatch"));
        }
        return Ok(layer
            .values
            .iter()
            .flat_map(|uv| uv.iter().copied())
            .collect());
    }
    Err(ShimError::missing("no UV layer"))
}

fn push_candidate(candidates: &mut Vec<String>, name: &str) {
    if !name.is_empty() && !candidates.iter().any(|candidate| candidate == name) {
        candidates.push(name.to_string());
    }
}

fn attribute_candidates(collection: &str, attribute: &str) -> Result<Option<Vec<String>>> {
    let mut candidates = Vec::new();
    let component_split = |name: &str, candidates: &mut Vec<String>| {
        if let Some((base, last)) = name.rsplit_once('.')
            && matches!(
                last,
                "vector" | "color" | "color_srgb" | "value" | "uv" | "co" | "data"
            )
        {
            push_candidate(candidates, base);
        }
    };
    if matches!(
        collection,
        "attributes" | "attribute" | "color_attributes" | "color_attribute"
    ) {
        push_candidate(&mut candidates, attribute);
        component_split(attribute, &mut candidates);
        return Ok(Some(candidates));
    }
    for prefix in [
        "attributes.",
        "attribute.",
        "color_attributes.",
        "color_attribute.",
    ] {
        if let Some(rest) = collection.strip_prefix(prefix) {
            if attribute.is_empty()
                || matches!(
                    attribute,
                    "vector" | "color" | "color_srgb" | "value" | "uv" | "co" | "data"
                )
            {
                push_candidate(&mut candidates, rest);
            } else {
                push_candidate(&mut candidates, &format!("{rest}.{attribute}"));
            }
            component_split(rest, &mut candidates);
            return Ok(Some(candidates));
        }
    }
    for prefix in [
        "attributes:",
        "attribute:",
        "color_attributes:",
        "color_attribute:",
    ] {
        if let Some(rest) = collection.strip_prefix(prefix) {
            push_candidate(&mut candidates, &format!("{rest}.{attribute}"));
            push_candidate(&mut candidates, rest);
            return Ok(Some(candidates));
        }
    }
    Ok(None)
}

fn group_request(collection: &str, attribute: &str) -> Result<Option<String>> {
    let rest = if let Some(r) = collection.strip_prefix("vertex_groups") {
        r
    } else if let Some(r) = collection.strip_prefix("vertex_group") {
        r
    } else {
        return Ok(None);
    };
    if !rest.is_empty()
        && !rest
            .chars()
            .next()
            .is_some_and(|c| matches!(c, '.' | ':' | '/' | '['))
    {
        return Ok(None);
    }
    let trimmed = rest
        .trim_start_matches(['.', ':', '/', '['])
        .trim_end_matches(']');
    let trimmed = trimmed
        .strip_suffix(".weights")
        .or_else(|| trimmed.strip_suffix(".weight"))
        .unwrap_or(trimmed);
    let mut group = if trimmed.is_empty() {
        None
    } else {
        Some(trimmed.to_string())
    };
    let is_weights = |s: &str| matches!(s, "weights" | "weight" | "w" | "value");
    if let Some((base, last)) = attribute.rsplit_once('.') {
        if is_weights(last) {
            if group.is_some() && group.as_deref() != Some(base) {
                return Err(ShimError::value("conflicting vertex group names"));
            }
            if group.is_none() {
                group = Some(base.to_string());
            }
        } else if group.is_none() || !is_weights(attribute) {
            return Err(ShimError::value(format!(
                "unsupported vertex group property '{attribute}'"
            )));
        }
    } else if !is_weights(attribute) {
        return Err(ShimError::value(format!(
            "unsupported vertex group property '{attribute}'"
        )));
    }
    let Some(group) = group else {
        return Err(ShimError::value("missing vertex group name"));
    };
    if group.is_empty() || group.contains('\0') {
        return Err(ShimError::value("invalid vertex group name"));
    }
    Ok(Some(group))
}

#[derive(Clone, Copy, Debug)]
enum Placement {
    MeshNames,
    MeshDefbase,
    ObjectDefbase,
}

fn group_names(
    mesh: Value<'_>,
    object: Option<Value<'_>>,
) -> (Vec<String>, Placement, Option<u64>) {
    let names: Vec<String> = mesh
        .list("vertex_group_names")
        .map(|group| group.string("name").to_string())
        .collect();
    if !names.is_empty() {
        return (names, Placement::MeshNames, None);
    }
    if let Some(object) = object {
        let names: Vec<String> = object
            .list("defbase")
            .map(|group| group.string("name").to_string())
            .collect();
        if !names.is_empty() {
            return (names, Placement::ObjectDefbase, Some(object.old()));
        }
    }
    let names: Vec<String> = mesh
        .list("defbase")
        .map(|group| group.string("name").to_string())
        .collect();
    if !names.is_empty() {
        return (names, Placement::MeshDefbase, None);
    }
    let placement = if mesh.field("vertex_group_names").is_some() {
        Placement::MeshNames
    } else if object.is_some_and(|o| o.field("defbase").is_some()) {
        Placement::ObjectDefbase
    } else if mesh.field("defbase").is_some() {
        Placement::MeshDefbase
    } else {
        Placement::MeshNames
    };
    (
        Vec::new(),
        placement,
        if matches!(placement, Placement::ObjectDefbase) {
            object.map(Value::old)
        } else {
            None
        },
    )
}

fn read_group_weights(
    mesh: Value<'_>,
    object: Option<Value<'_>>,
    group: &str,
    vertices: usize,
    verts: usize,
) -> Result<Vec<f32>> {
    if vertices > verts {
        return Err(ShimError::range(format!(
            "vertex count {vertices} exceeds mesh vertex count {verts}"
        )));
    }
    let (names, _, _) = group_names(mesh, object);
    let index = names
        .iter()
        .position(|name| name == group)
        .ok_or_else(|| ShimError::missing(format!("vertex group {group:?}")))?;
    let mut out = vec![0.0_f32; vertices];
    if vertices != 0 && let Some((_, payload)) = deform_payload(mesh)? {
        let layout = DeformLayout::new(mesh.file())?;
        let mut record = vec![0; layout.vert_size];
        for (vertex, slot) in out.iter_mut().enumerate() {
            *slot = layout.read_group(mesh, &payload, vertex, index, &mut record)?;
        }
    }
    Ok(out)
}

#[derive(Clone, Copy, Debug)]
struct LayerInfo {
    data_old: u64,
    layers_old: u64,
    index: usize,
}

fn find_layer(
    mesh: Value<'_>,
    domain_field: &str,
    layer_type: i64,
    name: Option<&str>,
) -> Result<Option<LayerInfo>> {
    let Some(custom) = mesh.field(domain_field) else {
        return Ok(None);
    };
    let raw_count = custom.int("totlayer");
    if raw_count <= 0 {
        return Ok(None);
    }
    let count =
        usize::try_from(raw_count).map_err(|_| ShimError::invalid("negative layer count"))?;
    let layers_old = custom.ptr("layers");
    if layers_old == 0 {
        return Ok(None);
    }
    let block = mesh
        .local_block_meta(layers_old)
        .ok_or_else(|| ShimError::removed("missing custom data layers"))?;
    if block.sdna != 0 {
        for (index, layer) in custom.array("layers").take(count).enumerate() {
            if layer.int("type") != layer_type {
                continue;
            }
            if let Some(name) = name
                && layer.string("name") != name
            {
                continue;
            }
            let data_old = layer.ptr("data");
            if data_old != 0 {
                return Ok(Some(LayerInfo {
                    data_old,
                    layers_old,
                    index,
                }));
            }
        }
        return Ok(None);
    }
    let header = mesh.header();
    let dna = mesh.file().dna();
    let layer_sdna = dna
        .find("CustomDataLayer")
        .ok_or_else(|| ShimError::unsupported("missing SDNA type CustomDataLayer"))?;
    let layer_size = dna.structure(layer_sdna).map_or(0, |s| s.size);
    let type_off = field_offset(dna, "CustomDataLayer", "type")?;
    let name_off = field_offset(dna, "CustomDataLayer", "name")?;
    let name_size = dna.field(layer_sdna, "name").map_or(0, |field| field.size);
    let data_off = field_offset(dna, "CustomDataLayer", "data")?;
    let bytes = local_payload(mesh, layers_old)?;
    for index in 0..count {
        let base = index
            .checked_mul(layer_size)
            .ok_or_else(|| ShimError::range("layer offset overflow"))?;
        let layer = bytes
            .get(base..base + layer_size)
            .ok_or_else(|| ShimError::value("truncated custom data layers"))?;
        let ty = i64::from(draw_i32(header.endian, layer, type_off));
        if ty != layer_type {
            continue;
        }
        if let Some(name) = name {
            let raw = layer
                .get(name_off..name_off + name_size)
                .ok_or_else(|| ShimError::value("truncated custom data layer"))?;
            let len = raw.iter().position(|&b| b == 0).unwrap_or(raw.len());
            let actual = std::str::from_utf8(&raw[..len]).unwrap_or_default();
            if actual != name {
                continue;
            }
        }
        let data_old = draw_ptr(header.endian, header.pointer_size, layer, data_off)?;
        if data_old != 0 {
            return Ok(Some(LayerInfo {
                data_old,
                layers_old,
                index,
            }));
        }
    }
    Ok(None)
}

fn read_floats(
    mesh: Value<'_>,
    object: Option<Value<'_>>,
    collection: &str,
    attribute: &str,
    width: usize,
) -> Result<Vec<f32>> {
    let counts = mesh_counts(mesh)?;
    let attrs = collect_attrs(mesh, &counts)?;
    if let Some(uv) = uv_request(collection, attribute)? {
        if width != 2 {
            return Err(ShimError::value("UV buffers have width 2"));
        }
        return read_uvs(mesh, &attrs, counts.corners, uv.layer.as_deref());
    }
    if let Some(group) = group_request(collection, attribute)? {
        if width != 1 {
            return Err(ShimError::value("vertex group weights have width 1"));
        }
        return read_group_weights(mesh, object, &group, counts.verts, counts.verts);
    }
    let collection = match collection {
        "verts" => "vertices",
        "corners" => "loops",
        "faces" => "polygons",
        "face_vertices" => "loops",
        "face_sizes" => "polygons",
        other => other,
    };
    let attribute = match (collection, attribute) {
        ("loops", "face_vertices") => "vertex_index",
        ("polygons", "face_sizes") | ("polygons", "face_size") => "loop_total",
        (_, other) => other,
    };
    match collection {
        "vertices" | "vertex" | "vertex_normals" | "normals" => match attribute {
            "co" | "position" | "undeformed_co" => {
                if collection != "vertices" && collection != "vertex" {
                    return Err(ShimError::value("expected vertex property"));
                }
                if width != 3 {
                    return Err(ShimError::value("vertex coordinates have width 3"));
                }
                read_positions(mesh, &attrs, counts.verts)
            }
            "normal" | "vector" => {
                if width != 3 {
                    return Err(ShimError::value("normals have width 3"));
                }
                read_normals(mesh, &attrs, counts.verts)
            }
            other => Err(ShimError::value(format!(
                "unsupported vertex property '{other}'"
            ))),
        },
        "polygons" | "polygon" => match attribute {
            "normal" => {
                if width != 3 {
                    return Err(ShimError::value("polygon normals have width 3"));
                }
                read_polygon_normals(mesh, &attrs, &counts)
            }
            "center" => {
                if width != 3 {
                    return Err(ShimError::value("polygon centers have width 3"));
                }
                read_polygon_centers(mesh, &attrs, &counts)
            }
            "area" => {
                if width != 1 {
                    return Err(ShimError::value("polygon areas have width 1"));
                }
                read_polygon_areas(mesh, &attrs, &counts)
            }
            _ => Err(ShimError::value("integer collection; use foreach_get_ints")),
        },
        "edges" | "edge" => match attribute {
            "crease" => {
                if width != 1 {
                    return Err(ShimError::value("edge crease has width 1"));
                }
                read_edge_float_attr(mesh, &attrs, "crease_edge", counts.edges)
            }
            "bevel_weight" => {
                if width != 1 {
                    return Err(ShimError::value("edge bevel_weight has width 1"));
                }
                read_edge_float_attr(mesh, &attrs, "bevel_weight_edge", counts.edges)
            }
            _ => Err(ShimError::value("integer collection; use foreach_get_ints")),
        },
        "loop_triangles" | "loop_triangle" => match attribute {
            "normal" => {
                if width != 3 {
                    return Err(ShimError::value("loop triangle normals have width 3"));
                }
                let tris = compute_loop_triangles(mesh)?;
                let mut out = Vec::with_capacity(tris.len() * 3);
                for tri in tris {
                    out.extend_from_slice(&tri.normal);
                }
                Ok(out)
            }
            "area" => {
                if width != 1 {
                    return Err(ShimError::value("loop triangle areas have width 1"));
                }
                let tris = compute_loop_triangles(mesh)?;
                Ok(tris.into_iter().map(|t| t.area).collect())
            }
            _ => Err(ShimError::value("integer collection; use foreach_get_ints")),
        },
        "loops" | "loop" => Err(ShimError::value("integer collection; use foreach_get_ints")),
        _ => {
            if let Some(candidates) = attribute_candidates(collection, attribute)? {
                for candidate in candidates {
                    if let Some(attr) = attrs.iter().find(|a| a.name == candidate) {
                        let layout = attr_layout(attr.data_type).ok_or_else(|| {
                            ShimError::value(format!(
                                "unsupported attribute type {}",
                                attr.data_type
                            ))
                        })?;
                        if layout.width != width {
                            return Err(ShimError::value(format!(
                                "{}: expected width {}, got {width}",
                                attr.name, layout.width
                            )));
                        }
                        let mut values = read_attr_floats(mesh, attr, None, width)?;
                        let color_srgb = color_srgb_requested(collection, attribute);
                        if color_srgb && width == 4 {
                            for rgba in values.as_chunks_mut::<4>().0 {
                                rgba[0] = linear_to_srgb(rgba[0]);
                                rgba[1] = linear_to_srgb(rgba[1]);
                                rgba[2] = linear_to_srgb(rgba[2]);
                            }
                        }
                        return Ok(values);
                    }
                }
                return Err(ShimError::missing(format!("attribute {attribute:?}")));
            }
            Err(ShimError::unsupported(format!(
                "unsupported mesh collection '{collection}'"
            )))
        }
    }
}

fn mesh_flag_column(collection: &str, name: &str, count: &MeshCounts) -> Option<(&'static str, i64, usize)> {
    Some(match (collection, name) {
        ("vertex" | "vertices", "select") => (".select_vert", DOMAIN_POINT, count.verts),
        ("edges" | "edge", "select") => (".select_edge", DOMAIN_EDGE, count.edges),
        ("polygons" | "polygon", "select") => (".select_poly", DOMAIN_FACE, count.faces),
        ("vertex" | "vertices", "hide") => (".hide_vert", DOMAIN_POINT, count.verts),
        ("edges" | "edge", "hide") => (".hide_edge", DOMAIN_EDGE, count.edges),
        ("polygons" | "polygon", "hide") => (".hide_poly", DOMAIN_FACE, count.faces),
        ("edges" | "edge", "use_seam") => ("uv_seam", DOMAIN_EDGE, count.edges),
        ("edges" | "edge", "use_freestyle_mark") => ("freestyle_edge", DOMAIN_EDGE, count.edges),
        ("polygons" | "polygon", "use_freestyle_mark") => ("freestyle_face", DOMAIN_FACE, count.faces),
        ("edges" | "edge", "use_edge_sharp" | "sharp_edge") => ("sharp_edge", DOMAIN_EDGE, count.edges),
        _ => return None,
    })
}

fn read_ints(
    mesh: Value<'_>,
    object: Option<Value<'_>>,
    collection: &str,
    attribute: &str,
    width: usize,
) -> Result<Vec<i32>> {
    let counts = mesh_counts(mesh)?;
    let attrs = collect_attrs(mesh, &counts)?;
    if uv_request(collection, attribute)?.is_some() {
        return Err(ShimError::value("UV buffers are float arrays"));
    }
    if let Some(group) = group_request(collection, attribute)? {
        if width != 1 {
            return Err(ShimError::value("vertex group weights have width 1"));
        }
        let weights = read_group_weights(mesh, object, &group, counts.verts, counts.verts)?;
        return Ok(weights
            .into_iter()
            .map(|w| if w != 0.0 { 1 } else { 0 })
            .collect());
    }
    let collection = match collection {
        "verts" => "vertices",
        "corners" => "loops",
        "faces" => "polygons",
        "face_vertices" => "loops",
        "face_sizes" => "polygons",
        other => other,
    };
    let attribute = match (collection, attribute) {
        ("loops", "face_vertices") => "vertex_index",
        ("polygons", "face_sizes") | ("polygons", "face_size") => "loop_total",
        (_, other) => other,
    };
    if let Some((name, domain, count)) = mesh_flag_column(collection, attribute, &counts) {
        if width != 1 { return Err(ShimError::value("mesh flags have width 1")); }
        let attr = find_attr(&attrs, name, Some(domain), Some(DT_BOOL)).or_else(|| {
            (name == "uv_seam").then(|| find_attr(&attrs, ".uv_seam", Some(domain), Some(DT_BOOL))).flatten()
        });
        return match attr {
            Some(attr) => read_attr_ints(mesh, &attr, Some(count), 1),
            None => Ok(vec![0; count]),
        };
    }
    match collection {
        "vertices" | "vertex" if attribute == "index" && width == 1 => Ok((0..counts.verts as i32).collect()),
        "edges" | "edge" => match attribute {
            "vertices" => {
                if width != 2 {
                    return Err(ShimError::value("edge vertices have width 2"));
                }
                read_edge_verts(mesh, &attrs, counts.edges)
            }
            "index" => {
                if width != 1 {
                    return Err(ShimError::value("edge indices have width 1"));
                }
                Ok((0..counts.edges as i32).collect())
            }
            other => Err(ShimError::value(format!(
                "unsupported edge property '{other}'"
            ))),
        },
        "loop_triangles" | "loop_triangle" => {
            let tris = compute_loop_triangles(mesh)?;
            match attribute {
                "vertices" => {
                    if width != 3 {
                        return Err(ShimError::value("loop triangle vertices have width 3"));
                    }
                    let mut out = Vec::with_capacity(tris.len() * 3);
                    for tri in tris {
                        out.extend_from_slice(&tri.vertices);
                    }
                    Ok(out)
                }
                "loops" => {
                    if width != 3 {
                        return Err(ShimError::value("loop triangle loops have width 3"));
                    }
                    let mut out = Vec::with_capacity(tris.len() * 3);
                    for tri in tris {
                        out.extend_from_slice(&tri.loops);
                    }
                    Ok(out)
                }
                "polygon_index" => {
                    if width != 1 {
                        return Err(ShimError::value("loop triangle polygon_index has width 1"));
                    }
                    Ok(tris.into_iter().map(|t| t.polygon_index).collect())
                }
                "material_index" => {
                    if width != 1 {
                        return Err(ShimError::value("loop triangle material_index has width 1"));
                    }
                    Ok(tris.into_iter().map(|t| t.material_index).collect())
                }
                "use_smooth" => {
                    if width != 1 {
                        return Err(ShimError::value("loop triangle use_smooth has width 1"));
                    }
                    Ok(tris.into_iter().map(|t| i32::from(t.use_smooth)).collect())
                }
                "index" => {
                    if width != 1 {
                        return Err(ShimError::value("loop triangle indices have width 1"));
                    }
                    Ok((0..tris.len() as i32).collect())
                }
                other => Err(ShimError::value(format!(
                    "unsupported loop_triangle property '{other}'"
                ))),
            }
        }
        "loops" | "loop" => match attribute {
            "vertex_index" | "vertex_vert" => {
                if width != 1 {
                    return Err(ShimError::value("corner vertex indices have width 1"));
                }
                read_corner_verts(mesh, &attrs, counts.corners)
            }
            "edge_index" => {
                if width != 1 {
                    return Err(ShimError::value("corner edge indices have width 1"));
                }
                read_corner_edges(mesh, &attrs, counts.corners)
            }
            "index" => {
                if width != 1 {
                    return Err(ShimError::value("loop indices have width 1"));
                }
                Ok((0..counts.corners as i32).collect())
            }
            other => Err(ShimError::value(format!(
                "unsupported loop property '{other}'"
            ))),
        },
        "polygons" | "polygon" => match attribute {
            "index" => {
                if width != 1 {
                    return Err(ShimError::value("polygon indices have width 1"));
                }
                Ok((0..counts.faces as i32).collect())
            }
            "loop_total" => {
                if width != 1 {
                    return Err(ShimError::value("face sizes have width 1"));
                }
                let offsets = read_face_offsets(mesh, counts.faces)?;
                if counts.faces == 0 {
                    return Ok(Vec::new());
                }
                let mut out = Vec::with_capacity(counts.faces);
                for pair in offsets.windows(2) {
                    out.push(pair[1] - pair[0]);
                }
                Ok(out)
            }
            "loop_start" => {
                if width != 1 {
                    return Err(ShimError::value("face offsets have width 1"));
                }
                let offsets = read_face_offsets(mesh, counts.faces)?;
                if counts.faces == 0 {
                    return Ok(Vec::new());
                }
                Ok(offsets.into_iter().take(counts.faces).collect())
            }
            "material_index" => {
                if width != 1 {
                    return Err(ShimError::value("material indices have width 1"));
                }
                read_material_indices(mesh, &attrs, counts.faces)
            }
            "sharp_face" => {
                if width != 1 {
                    return Err(ShimError::value("sharp face flags have width 1"));
                }
                read_sharp_faces(mesh, &attrs, counts.faces)
            }
            "use_smooth" => {
                if width != 1 {
                    return Err(ShimError::value("smooth face flags have width 1"));
                }
                let mut sharp = read_sharp_faces(mesh, &attrs, counts.faces)?;
                for flag in &mut sharp {
                    *flag = i32::from(*flag == 0);
                }
                Ok(sharp)
            }
            other => Err(ShimError::value(format!(
                "unsupported polygon property '{other}'"
            ))),
        },
        _ => {
            if let Some(candidates) = attribute_candidates(collection, attribute)? {
                for candidate in candidates {
                    if let Some(attr) = attrs.iter().find(|a| a.name == candidate) {
                        let layout = attr_layout(attr.data_type).ok_or_else(|| {
                            ShimError::value(format!(
                                "unsupported attribute type {}",
                                attr.data_type
                            ))
                        })?;
                        if layout.width != width {
                            return Err(ShimError::value(format!(
                                "{}: expected width {}, got {width}",
                                attr.name, layout.width
                            )));
                        }
                        return read_attr_ints(mesh, attr, None, width);
                    }
                }
                return Err(ShimError::missing(format!("attribute {attribute:?}")));
            }
            Err(ShimError::unsupported(format!(
                "unsupported mesh collection '{collection}'"
            )))
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Encoding {
    F32,
    I32,
    I16,
    I8,
    U8Bool,
    SrgbRgba8,
    LinearRgba8,
}

fn encoding_size(encoding: Encoding) -> usize {
    match encoding {
        Encoding::F32 | Encoding::I32 => 4,
        Encoding::I16 => 2,
        Encoding::I8 | Encoding::U8Bool | Encoding::SrgbRgba8 | Encoding::LinearRgba8 => 1,
    }
}

#[derive(Clone, Copy)]
struct AttrTarget {
    index: usize,
    storage_type: i64,
    data_ptr: u64,
    kind: Option<MeshEditKind>,
    unvalidated_scalar: bool,
}

pub(crate) fn position_payload(mesh: Value<'_>) -> Option<BlockPayload> {
    if mesh.header().endian != Endian::Little {
        return None;
    }
    // Read one column without decoding every attribute of the mesh.
    let counts = mesh_counts(mesh).ok()?;
    let count = usize::try_from(mesh.int("attribute_storage.dna_attributes_num")).ok()?;
    let position = mesh.array("attribute_storage.dna_attributes").take(count).enumerate()
        .filter(|(_, attr)| {
            attr.int("domain") == DOMAIN_POINT
                && attr.int("data_type") == DT_FLOAT3
                && attr.string("name") == "position"
        })
        .find_map(|(index, attr)| attr_info(mesh, &counts, index, attr).transpose())?
        .ok()?;
    if position.single || position.size != counts.verts {
        return None;
    }
    mesh.file().shared_local_payload(mesh.old(), position.values_old)?
        .slice(0..position.size.checked_mul(12)?)
}

pub(super) fn validated_position_rows(mesh: Value<'_>, rows: std::ops::Range<usize>) -> bool {
    position_payload(mesh).is_some_and(|column| valid_position_span(&column, rows))
}

pub(super) fn validated_position_ranges(mesh: Value<'_>, ranges: &super::MeshRowRanges) -> bool {
    position_payload(mesh).is_some_and(|column| ranges.spans().all(|span| valid_position_span(&column, span)))
}

fn valid_position_span(column: &BlockPayload, rows: std::ops::Range<usize>) -> bool {
    rows.start.checked_mul(12).zip(rows.end.checked_mul(12))
        .and_then(|(start, end)| column.slice(start..end))
        .is_some_and(|column| column.chunks().all(|chunk| {
            let (words, trailing) = chunk.as_chunks::<4>();
            trailing.is_empty() && words.iter().all(|&word| {
                crate::blend_bridge::safe_local_position(f32::from_le_bytes(word))
            })
        }))
}

pub(super) fn all_positions_bounded(mesh: Value<'_>) -> bool {
    position_payload(mesh).is_some_and(|column| validated_position_rows(mesh, 0..column.len() / 12))
}

type PositionBounds = ([f32; 3], [f32; 3]);

/// Keep the most recently used position column, not an entire old document.
#[derive(Default)]
pub(super) struct PositionBoundsCache {
    previous: Option<(BlockPayload, Vec<PositionBounds>)>,
    last: Option<(u64, u64, PositionBounds)>,
}

impl PositionBoundsCache {
    pub(super) fn bounds(&mut self, mesh: Value<'_>) -> Result<PositionBounds> {
        let owner = mesh.old();
        let revision = mesh.file().id_revision(owner);
        if let Some((cached_owner, cached_revision, bounds)) = self.last
            && cached_owner == owner && revision == Some(cached_revision)
        {
            return Ok(bounds);
        }
        let bounds = match self.raw_bounds(mesh) {
            Some(bounds) => bounds,
            None => mesh.file().mesh_position_bounds(owner)?,
        };
        self.last = revision.map(|revision| (owner, revision, bounds));
        Ok(bounds)
    }

    fn raw_bounds(&mut self, mesh: Value<'_>) -> Option<PositionBounds> {
        const GROUP: usize = 12 * 341;
        const EMPTY: PositionBounds = ([f32::INFINITY; 3], [f32::NEG_INFINITY; 3]);
        let payload = position_payload(mesh)?;
        if payload.is_empty() {
            return Some(([0.; 3], [0.; 3]));
        }
        fn extend(bounds: &mut PositionBounds, rows: &[u8]) {
            for point in rows.as_chunks::<12>().0 {
                for (axis, &word) in point.as_chunks::<4>().0.iter().enumerate() {
                    let value = f32::from_le_bytes(word);
                    bounds.0[axis] = bounds.0[axis].min(value);
                    bounds.1[axis] = bounds.1[axis].max(value);
                }
            }
        }
        if payload.len() <= GROUP && let Some(rows) = payload.chunks().next()
            && rows.len() == payload.len()
        {
            let mut bounds = EMPTY;
            extend(&mut bounds, rows);
            return Some(bounds);
        }
        fn combine(a: PositionBounds, b: PositionBounds) -> PositionBounds {
            (std::array::from_fn(|i| a.0[i].min(b.0[i])),
             std::array::from_fn(|i| a.1[i].max(b.1[i])))
        }
        let count = payload.len().div_ceil(GROUP);
        let leaves = count.checked_next_power_of_two()?;
        let mut bytes = [0; GROUP];
        let mut leaf = |group: usize| {
            let start = group * GROUP;
            let end = (start + GROUP).min(payload.len());
            let raw = &mut bytes[..end - start];
            payload.read_at(start, raw)?;
            let mut bounds = EMPTY;
            extend(&mut bounds, raw);
            Some(bounds)
        };
        let (old, mut tree) = self.previous.take().unzip();
        let mut tree = tree.take().filter(|tree| tree.len() == 2 * leaves)
            .unwrap_or_else(|| vec![EMPTY; 2 * leaves]);
        let reused = old.as_ref().and_then(|old| {
            let mut last = None;
            payload.visit_dirty_pages(old, |page| {
                for group in page.start / GROUP..=(page.end - 1) / GROUP {
                    if last == Some(group) { continue; }
                    let Some(bounds) = leaf(group) else { return false; };
                    last = Some(group);
                    let mut i = leaves + group;
                    tree[i] = bounds;
                    while i > 1 {
                        i /= 2;
                        tree[i] = combine(tree[2 * i], tree[2 * i + 1]);
                    }
                }
                true
            })
        });
        match reused {
            Some(true) => {}
            Some(false) => return None,
            None => {
                tree[leaves + count..].fill(EMPTY);
                for group in 0..count {
                    tree[leaves + group] = leaf(group)?;
                }
                for i in (1..leaves).rev() {
                    tree[i] = combine(tree[2 * i], tree[2 * i + 1]);
                }
            }
        }
        let bounds = tree[1];
        self.previous = Some((payload, tree));
        Some(bounds)
    }
}

/// Borrowed position and topology columns for edit-mode face selection.
#[derive(Clone, Copy)]
pub enum EditFaceGeometry<'a> {
    Decoded(&'a ba_blend::mesh::Mesh),
    Packed {
        positions: &'a [[u8; 12]],
        edges: &'a [[u8; 8]],
        face_offsets: &'a [[u8; 4]],
        corner_verts: &'a [[u8; 4]],
        corner_edges: &'a [[u8; 4]],
    },
}

impl EditFaceGeometry<'_> {
    #[inline]
    pub fn face_count(&self) -> usize {
        match self {
            Self::Decoded(mesh) => mesh.face_offsets.len(),
            Self::Packed { face_offsets, .. } => face_offsets.len(),
        }.saturating_sub(1)
    }

    #[inline]
    pub fn face(&self, i: usize) -> Option<std::ops::Range<usize>> {
        let (start, end, corner_count) = match self {
            Self::Decoded(mesh) => (*mesh.face_offsets.get(i)?, *mesh.face_offsets.get(i + 1)?, mesh.corner_verts.len()),
            Self::Packed { face_offsets, corner_verts, .. } => (
                i32::from_le_bytes(*face_offsets.get(i)?),
                i32::from_le_bytes(*face_offsets.get(i + 1)?), corner_verts.len()),
        };
        let (start, end) = (usize::try_from(start).ok()?, usize::try_from(end).ok()?);
        (start <= end && end <= corner_count).then_some(start..end)
    }

    #[inline]
    pub fn position(&self, i: usize) -> Option<[f32; 3]> {
        match self {
            Self::Decoded(mesh) => mesh.positions.get(i).copied(),
            Self::Packed { positions, .. } => Some(positions.get(i)?.as_chunks::<4>().0
                .first_chunk::<3>().unwrap().map(f32::from_le_bytes)),
        }
    }

    #[inline]
    pub fn corner_vertex(&self, i: usize) -> usize {
        (match self {
            Self::Decoded(mesh) => mesh.corner_verts[i],
            Self::Packed { corner_verts, .. } => i32::from_le_bytes(corner_verts[i]),
        }) as usize
    }

    #[inline]
    pub fn corner_edge(&self, i: usize) -> usize {
        (match self {
            Self::Decoded(mesh) => mesh.corner_edges[i],
            Self::Packed { corner_edges, .. } => i32::from_le_bytes(corner_edges[i]),
        }) as usize
    }

    #[inline]
    pub fn edge(&self, i: usize) -> [usize; 2] {
        match self {
            Self::Decoded(mesh) => mesh.edges[i],
            Self::Packed { edges, .. } => edges[i].as_chunks::<4>().0
                .first_chunk::<2>().unwrap().map(i32::from_le_bytes),
        }.map(|v| v as usize)
    }
}

/// Fixed-width columns of a validated, undeformed mesh. The column views
/// retain the authored DATA allocation, including any copy-on-write pages.
pub struct AuthoredMeshColumns {
    lengths: [usize; 4],
    columns: [Option<BlockPayload>; 5],
    uvs: Vec<(String, BlockPayload)>,
    geometric_normals: bool,
    normal_topology: Option<std::sync::Arc<crate::blend_bridge::PreviewPolygons>>,
}

impl AuthoredMeshColumns {
    pub(super) fn new(mesh: Value<'_>) -> Option<Self> {
        let counts = mesh_counts(mesh).ok()?;
        let attrs = collect_attrs(mesh, &counts).ok()?;
        let endian = mesh.header().endian;
        if endian != Endian::Little { return None; }
        let payload = |attr: &AttrInfo, count, width| {
            let plan = existing_attr_plan(attr, Some(count), endian, false).ok()?;
            let Location::Existing { old, offset, stride, .. } = plan.location else {
                return None;
            };
            if plan.single || stride != width { return None; }
            let end = stride.checked_mul(count)?.checked_add(offset)?;
            mesh.file().shared_local_payload(mesh.old(), old)?.slice(offset..end)
        };
        let column = |name, domain, ty, count, width| {
            if count == 0 { return Some(None); }
            let attr = find_attr(&attrs, name, Some(domain), Some(ty))?;
            payload(&attr, count, width).map(Some)
        };
        let offsets_count = if counts.faces == 0 { 0 } else { counts.faces.checked_add(1)? };
        let offsets = if offsets_count == 0 {
            None
        } else {
            let old = match mesh.ptr("poly_offset_indices") {
                0 => mesh.ptr("face_offset_indices"),
                old => old,
            };
            Some(mesh.file().shared_local_payload(mesh.old(), old)?
                .slice(0..offsets_count.checked_mul(4)?)?)
        };
        let columns = [
            column("position", DOMAIN_POINT, DT_FLOAT3, counts.verts, 12)?,
            column(".edge_verts", DOMAIN_EDGE, DT_INT32_2D, counts.edges, 8)?,
            offsets,
            column(".corner_vert", DOMAIN_CORNER, DT_INT32, counts.corners, 4)?,
            column(".corner_edge", DOMAIN_CORNER, DT_INT32, counts.corners, 4)?,
        ];
        let mut uvs = Vec::new();
        for attr in attrs.iter().filter(|a| a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2) {
            let bytes = payload(attr, counts.corners, 8)?;
            if uvs.iter().any(|(name, _)| *name == attr.name) {
                return None;
            }
            uvs.push((attr.name.clone(), bytes));
        }
        Some(Self {
            lengths: [counts.verts, counts.edges, offsets_count, counts.corners],
            columns, uvs, geometric_normals: attrs.iter().all(|attr| attr.name != "custom_normal"),
            normal_topology: None,
        })
    }

    pub(super) fn with_normal_topology(
        mut self, topology: impl FnOnce() -> Option<std::sync::Arc<crate::blend_bridge::PreviewPolygons>>,
    ) -> Self {
        if self.geometric_normals {
            self.normal_topology = topology().filter(|topology| topology.view().vertex_count == self.lengths[0]);
        }
        self
    }

    fn position(&self, index: i32) -> ba_blend::Result<[f32; 3]> {
        let invalid = || ba_blend::Error::Invalid("invalid vertex position");
        let start = usize::try_from(index).ok().and_then(|index| index.checked_mul(12)).ok_or_else(invalid)?;
        let mut bytes = [0; 12];
        self.columns[0].as_ref().and_then(|column| column.read_at(start, &mut bytes)).ok_or_else(invalid)?;
        Ok(std::array::from_fn(|i| f32::from_le_bytes(bytes.as_chunks::<4>().0[i])))
    }

    fn read_normals(&self, (start, count): (usize, usize)) -> Option<Vec<u8>> {
        let len = self.lengths[0] * 3;
        let end = start.saturating_add(count).min(len);
        if end <= start { return Some(Vec::new()); }
        let topology = self.normal_topology.as_ref();
        let mut bytes = Vec::with_capacity((end - start) * 4);
        for vertex in start / 3..end.div_ceil(3) {
            let normal = if let Some(topology) = topology {
                topology.vertex_normal(vertex, |index| self.position(index))?
            } else if self.lengths[2] == 0 && self.geometric_normals {
                ba_blend::mesh::incident_vertex_normal_with(
                    |index| self.position(index), &[], &[], vertex, &[],
                ).ok()?
            } else {
                return None;
            };
            let begin = start.saturating_sub(vertex * 3);
            let finish = (end - vertex * 3).min(3);
            for value in &normal[begin..finish] {
                bytes.extend_from_slice(&value.to_le_bytes());
            }
        }
        Some(bytes)
    }

    /// View the little-endian topology without materializing a mesh.
    pub fn edit_face_geometry(&self) -> Option<EditFaceGeometry<'_>> {
        let span = |i: usize| -> Option<&[u8]> {
            let Some(payload) = &self.columns[i] else { return Some(&[]); };
            let mut parts = payload.chunks();
            let first = parts.next()?;
            parts.next().is_none().then_some(first)
        };
        Some(EditFaceGeometry::Packed {
            positions: span(0)?.as_chunks::<12>().0,
            edges: span(1)?.as_chunks::<8>().0,
            face_offsets: span(2)?.as_chunks::<4>().0,
            corner_verts: span(3)?.as_chunks::<4>().0,
            corner_edges: span(4)?.as_chunks::<4>().0,
        })
    }

    pub fn lengths(&self) -> [usize; 4] { self.lengths }

    pub fn uv_names(&self) -> impl Iterator<Item = &str> { self.uvs.iter().map(|(name, _)| name.as_str()) }

    fn word_column(&self, key: &str) -> Option<Option<&BlockPayload>> {
        let index = match key {
            "positions" | "restPosition" => 0,
            "edges" => 1,
            "offsets" => 2,
            "corners" => 3,
            "cornerEdges" => 4,
            _ => {
                let name = key.strip_prefix("attribute:")?;
                return self.uvs.iter().find(|(uv, _)| uv == name).map(|(_, data)| Some(data));
            }
        };
        Some(self.columns[index].as_ref())
    }

    /// Fill a caller-owned, little-endian buffer without creating a second copy.
    pub fn copy_words(&self, key: &str, out: &mut [u8]) -> bool {
        self.word_column(key).is_some_and(|data| match data {
            Some(data) => data.len() == out.len() && data.read_at(0, out).is_some(),
            None => out.is_empty(),
        })
    }

    /// Transfer the requested span as little-endian 32-bit words, without
    /// decoding or flattening other pages.
    pub fn read_words(&self, key: &str, range: Option<(usize, usize)>) -> Option<Vec<u8>> {
        if key == "normals" {
            return self.read_normals(range.filter(|&(_, count)| count <= 192)?);
        }
        let Some(data) = self.word_column(key)? else { return Some(Vec::new()) };
        let count = data.len() / 4;
        let (start, end) = range.map_or((0, count), |(start, len)| {
            (start.min(count), start.saturating_add(len).min(count))
        });
        let span = data.slice(start * 4..end * 4)?;
        let mut bytes = Vec::with_capacity(span.len());
        for chunk in span.chunks() { bytes.extend_from_slice(chunk); }
        Some(bytes)
    }
}

fn mesh_row_kind(name: &str, domain: i64, data_type: i64) -> Option<MeshEditKind> {
    Some(match (name, domain, data_type) {
        (".edge_verts" | ".corner_vert" | ".corner_edge", _, _) => return None,
        ("position", DOMAIN_POINT, DT_FLOAT3) => MeshEditKind::Positions,
        ("sharp_face", DOMAIN_FACE, DT_BOOL) => MeshEditKind::Shading,
        (_, DOMAIN_CORNER, DT_FLOAT2) => MeshEditKind::Uv,
        (_, _, DT_FLOAT_COLOR | DT_BYTE_COLOR) => MeshEditKind::Color,
        (_, DOMAIN_POINT, _) => MeshEditKind::Points,
        (_, DOMAIN_EDGE, _) => MeshEditKind::Edges,
        (_, DOMAIN_FACE, _) => MeshEditKind::Faces,
        (_, DOMAIN_CORNER, _) => MeshEditKind::Corners,
        _ => return None,
    })
}

#[derive(Clone)]
enum Location {
    Existing {
        old: u64,
        offset: usize,
        stride: usize,
        attr: Option<AttrTarget>,
    },
    Create {
        name: String,
        domain: i64,
        data_type: i64,
        uv_active: bool,
    },
}

/// Read layout for authored polygon vertices, bound to a mesh revision by the caller.
pub struct MeshFaceVertices(Option<TargetPlan>);

#[derive(Clone)]
struct TargetPlan {
    count: usize,
    width: usize,
    scalar: Scalar,
    encoding: Encoding,
    endian: Endian,
    single: bool,
    invert_bool: bool,
    location: Location,
}

struct Payload {
    bytes: Vec<u8>,
    item_bytes: usize,
    promote: bool,
}

fn existing_attr_plan(
    attr: &AttrInfo,
    expected_count: Option<usize>,
    endian: Endian,
    invert_bool: bool,
) -> Result<TargetPlan> {
    existing_attr_plan_color(attr, expected_count, endian, invert_bool, true)
}

fn existing_attr_plan_color(
    attr: &AttrInfo,
    expected_count: Option<usize>,
    endian: Endian,
    invert_bool: bool,
    byte_color_linear_to_srgb: bool,
) -> Result<TargetPlan> {
    let layout = attr_layout(attr.data_type).ok_or_else(|| {
        ShimError::value(format!("unsupported attribute type {}", attr.data_type))
    })?;
    if let Some(expected) = expected_count
        && attr.size != expected
    {
        return Err(ShimError::value(format!(
            "{}: attribute has {} items, expected {expected}",
            attr.name, attr.size
        )));
    }
    if attr.size > 0 && attr.values_old == 0 {
        return Err(ShimError::removed(format!(
            "attribute '{}' has no data",
            attr.name
        )));
    }
    let encoding = match attr.data_type {
        DT_FLOAT | DT_FLOAT2 | DT_FLOAT3 | DT_FLOAT4X4 | DT_FLOAT_COLOR | DT_QUATERNION | 13 => {
            Encoding::F32
        }
        DT_INT32 | DT_INT32_2D => Encoding::I32,
        DT_INT16_2D => Encoding::I16,
        DT_INT8 => Encoding::I8,
        DT_BOOL => Encoding::U8Bool,
        DT_BYTE_COLOR => {
            if byte_color_linear_to_srgb {
                Encoding::SrgbRgba8
            } else {
                Encoding::LinearRgba8
            }
        }
        _ => {
            return Err(ShimError::unsupported(format!(
                "attribute '{}' of type {} is not writable",
                attr.name, attr.data_type
            )));
        }
    };
    Ok(TargetPlan {
        count: attr.size,
        width: layout.width,
        scalar: layout.scalar,
        encoding,
        endian,
        single: attr.single,
        invert_bool,
        location: Location::Existing {
            old: attr.values_old,
            offset: 0,
            stride: layout.stride,
            attr: Some(AttrTarget {
                index: attr.index,
                storage_type: attr.storage_type,
                data_ptr: attr.data_ptr,
                kind: mesh_row_kind(&attr.name, attr.domain, attr.data_type),
                unvalidated_scalar: attr.data_type == DT_FLOAT
                    && !attr.name.starts_with('.')
                    && !matches!(attr.name.as_str(), "crease_vert" | "crease_edge" | "bevel_weight_vert" | "bevel_weight_edge"),
            }),
        },
    })
}

fn color_srgb_requested(collection: &str, attribute: &str) -> bool {
    [collection, attribute].iter().any(|name| *name == "color_srgb" || name.ends_with(".color_srgb"))
}

fn generic_attribute_plan(
    attrs: &[AttrInfo],
    collection: &str,
    attribute: &str,
    endian: Endian,
) -> Result<TargetPlan> {
    let candidates = attribute_candidates(collection, attribute)?
        .ok_or_else(|| ShimError::unsupported(format!("unsupported collection '{collection}'")))?;
    let srgb_values = !color_srgb_requested(collection, attribute);
    for candidate in candidates {
        if let Some(attr) = attrs.iter().find(|a| a.name == candidate) {
            return existing_attr_plan_color(attr, None, endian, false, srgb_values);
        }
    }
    Err(ShimError::missing(format!("attribute {attribute:?}")))
}

fn resolve_write_target(mesh: Value<'_>, collection: &str, attribute: &str) -> Result<TargetPlan> {
    let counts = mesh_counts(mesh)?;
    let endian = mesh.header().endian;
    // The RNA element view already supplies the literal attribute name and field.
    // Resolve that record before allocating the general column candidate list.
    if let Some(name) = collection.strip_prefix("attributes.")
        && matches!(attribute, "value" | "vector" | "color" | "color_srgb")
        && let Some((index, value)) = mesh.array("attribute_storage.dna_attributes")
            .take(mesh.int("attribute_storage.dna_attributes_num").max(0) as usize)
            .enumerate().find(|(_, value)| value.string("name") == name)
        && let Some(attr) = attr_info(mesh, &counts, index, value)?
    {
        return existing_attr_plan_color(&attr, None, endian, false, !color_srgb_requested(collection, attribute));
    }
    let attrs = collect_attrs(mesh, &counts)?;
    if let Some(uv) = uv_request(collection, attribute)? {
        let name = uv
            .layer
            .or_else(|| active_uv_name(mesh, &attrs))
            .unwrap_or_else(|| "UVMap".into());
        if let Some(attr) = find_attr(&attrs, &name, Some(DOMAIN_CORNER), Some(DT_FLOAT2)) {
            return existing_attr_plan(&attr, Some(counts.corners), endian, false);
        }
        if attr_name_exists(&attrs, &name) {
            return Err(ShimError::value(format!("attribute name conflict: {name}")));
        }
        return Ok(TargetPlan {
            count: counts.corners,
            width: 2,
            scalar: Scalar::Float,
            encoding: Encoding::F32,
            endian,
            single: false,
            invert_bool: false,
            location: Location::Create {
                name,
                domain: DOMAIN_CORNER,
                data_type: DT_FLOAT2,
                uv_active: true,
            },
        });
    }
    if group_request(collection, attribute)?.is_some() {
        return Err(ShimError::value(
            "vertex group weights must be assigned via vertex_group_assign",
        ));
    }
    let collection = match collection {
        "verts" => "vertices",
        "corners" => "loops",
        "faces" => "polygons",
        "face_vertices" => "loops",
        "face_sizes" => "polygons",
        other => other,
    };
    let attribute = match (collection, attribute) {
        ("loops", "face_vertices") => "vertex_index",
        ("polygons", "face_sizes") | ("polygons", "face_size") => "loop_total",
        (_, other) => other,
    };
    if let Some((name, domain, count)) = mesh_flag_column(collection, attribute, &counts) {
        if let Some(attr) = find_attr(&attrs, name, Some(domain), Some(DT_BOOL)) {
            return existing_attr_plan(&attr, Some(count), endian, false);
        }
        if attr_name_exists(&attrs, name) {
            return Err(ShimError::value(format!("attribute name conflict: {name}")));
        }
        return Ok(TargetPlan {
            count,
            width: 1,
            scalar: Scalar::Int,
            encoding: Encoding::U8Bool,
            endian,
            single: false,
            invert_bool: false,
            location: Location::Create { name: name.into(), domain, data_type: DT_BOOL, uv_active: false },
        });
    }
    if let Some(candidates) = attribute_candidates(collection, attribute)? {
        return generic_attribute_plan(&attrs, collection, attribute, endian).map_err(|err| {
            if candidates.is_empty() {
                ShimError::missing("missing attribute name")
            } else {
                err
            }
        });
    }
    match collection {
        "vertices" | "vertex" | "vertex_normals" | "normals" => match attribute {
            "co" | "position" => {
                if let Some(attr) =
                    find_attr(&attrs, "position", Some(DOMAIN_POINT), Some(DT_FLOAT3))
                {
                    return existing_attr_plan(&attr, Some(counts.verts), endian, false);
                }
                if attr_name_exists(&attrs, "position") {
                    return Err(ShimError::value("attribute name conflict: position"));
                }
                Ok(TargetPlan {
                    count: counts.verts,
                    width: 3,
                    scalar: Scalar::Float,
                    encoding: Encoding::F32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "position".into(),
                        domain: DOMAIN_POINT,
                        data_type: DT_FLOAT3,
                        uv_active: false,
                    },
                })
            }
            "normal" | "vector" => {
                if let Some(attr) =
                    find_attr(&attrs, "custom_normal", Some(DOMAIN_POINT), Some(DT_FLOAT3))
                {
                    return existing_attr_plan(&attr, Some(counts.verts), endian, false);
                }
                if attr_name_exists(&attrs, "custom_normal") {
                    return Err(ShimError::value("attribute name conflict: custom_normal"));
                }
                Ok(TargetPlan {
                    count: counts.verts,
                    width: 3,
                    scalar: Scalar::Float,
                    encoding: Encoding::F32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "custom_normal".into(),
                        domain: DOMAIN_POINT,
                        data_type: DT_FLOAT3,
                        uv_active: false,
                    },
                })
            }
            other => Err(ShimError::value(format!(
                "unsupported vertex property '{other}'"
            ))),
        },
        "edges" | "edge" => match attribute {
            "vertices" => {
                if let Some(attr) =
                    find_attr(&attrs, ".edge_verts", Some(DOMAIN_EDGE), Some(DT_INT32_2D))
                {
                    return existing_attr_plan(&attr, Some(counts.edges), endian, false);
                }
                if attr_name_exists(&attrs, ".edge_verts") {
                    return Err(ShimError::value("attribute name conflict: .edge_verts"));
                }
                Ok(TargetPlan {
                    count: counts.edges,
                    width: 2,
                    scalar: Scalar::Int,
                    encoding: Encoding::I32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: ".edge_verts".into(),
                        domain: DOMAIN_EDGE,
                        data_type: DT_INT32_2D,
                        uv_active: false,
                    },
                })
            }
            "use_seam" => {
                if let Some(attr) = find_attr(&attrs, ".uv_seam", Some(DOMAIN_EDGE), Some(DT_BOOL))
                {
                    return existing_attr_plan(&attr, Some(counts.edges), endian, false);
                }
                if attr_name_exists(&attrs, ".uv_seam") {
                    return Err(ShimError::value("attribute name conflict: .uv_seam"));
                }
                Ok(TargetPlan {
                    count: counts.edges,
                    width: 1,
                    scalar: Scalar::Int,
                    encoding: Encoding::U8Bool,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: ".uv_seam".into(),
                        domain: DOMAIN_EDGE,
                        data_type: DT_BOOL,
                        uv_active: false,
                    },
                })
            }
            "use_edge_sharp" | "sharp_edge" => {
                if let Some(attr) =
                    find_attr(&attrs, "sharp_edge", Some(DOMAIN_EDGE), Some(DT_BOOL))
                {
                    return existing_attr_plan(&attr, Some(counts.edges), endian, false);
                }
                if attr_name_exists(&attrs, "sharp_edge") {
                    return Err(ShimError::value("attribute name conflict: sharp_edge"));
                }
                Ok(TargetPlan {
                    count: counts.edges,
                    width: 1,
                    scalar: Scalar::Int,
                    encoding: Encoding::U8Bool,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "sharp_edge".into(),
                        domain: DOMAIN_EDGE,
                        data_type: DT_BOOL,
                        uv_active: false,
                    },
                })
            }
            "crease" => {
                if let Some(attr) =
                    find_attr(&attrs, "crease_edge", Some(DOMAIN_EDGE), Some(DT_FLOAT))
                {
                    return existing_attr_plan(&attr, Some(counts.edges), endian, false);
                }
                if attr_name_exists(&attrs, "crease_edge") {
                    return Err(ShimError::value("attribute name conflict: crease_edge"));
                }
                Ok(TargetPlan {
                    count: counts.edges,
                    width: 1,
                    scalar: Scalar::Float,
                    encoding: Encoding::F32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "crease_edge".into(),
                        domain: DOMAIN_EDGE,
                        data_type: DT_FLOAT,
                        uv_active: false,
                    },
                })
            }
            "bevel_weight" => {
                if let Some(attr) = find_attr(
                    &attrs,
                    "bevel_weight_edge",
                    Some(DOMAIN_EDGE),
                    Some(DT_FLOAT),
                ) {
                    return existing_attr_plan(&attr, Some(counts.edges), endian, false);
                }
                if attr_name_exists(&attrs, "bevel_weight_edge") {
                    return Err(ShimError::value(
                        "attribute name conflict: bevel_weight_edge",
                    ));
                }
                Ok(TargetPlan {
                    count: counts.edges,
                    width: 1,
                    scalar: Scalar::Float,
                    encoding: Encoding::F32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "bevel_weight_edge".into(),
                        domain: DOMAIN_EDGE,
                        data_type: DT_FLOAT,
                        uv_active: false,
                    },
                })
            }
            other => Err(ShimError::value(format!(
                "unsupported edge property '{other}'"
            ))),
        },
        "loops" | "loop" => match attribute {
            "vertex_index" | "vertex_vert" => {
                if let Some(attr) =
                    find_attr(&attrs, ".corner_vert", Some(DOMAIN_CORNER), Some(DT_INT32))
                {
                    return existing_attr_plan(&attr, Some(counts.corners), endian, false);
                }
                if attr_name_exists(&attrs, ".corner_vert") {
                    return Err(ShimError::value("attribute name conflict: .corner_vert"));
                }
                Ok(TargetPlan {
                    count: counts.corners,
                    width: 1,
                    scalar: Scalar::Int,
                    encoding: Encoding::I32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: ".corner_vert".into(),
                        domain: DOMAIN_CORNER,
                        data_type: DT_INT32,
                        uv_active: false,
                    },
                })
            }
            "normal" => {
                if let Some(attr) = find_attr(
                    &attrs,
                    "custom_normal",
                    Some(DOMAIN_CORNER),
                    Some(DT_FLOAT3),
                ) {
                    return existing_attr_plan(&attr, Some(counts.corners), endian, false);
                }
                if attr_name_exists(&attrs, "custom_normal") {
                    return Err(ShimError::value("attribute name conflict: custom_normal"));
                }
                Ok(TargetPlan {
                    count: counts.corners,
                    width: 3,
                    scalar: Scalar::Float,
                    encoding: Encoding::F32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "custom_normal".into(),
                        domain: DOMAIN_CORNER,
                        data_type: DT_FLOAT3,
                        uv_active: false,
                    },
                })
            }
            "edge_index" => {
                if let Some(attr) =
                    find_attr(&attrs, ".corner_edge", Some(DOMAIN_CORNER), Some(DT_INT32))
                {
                    return existing_attr_plan(&attr, Some(counts.corners), endian, false);
                }
                if attr_name_exists(&attrs, ".corner_edge") {
                    return Err(ShimError::value("attribute name conflict: .corner_edge"));
                }
                Ok(TargetPlan {
                    count: counts.corners,
                    width: 1,
                    scalar: Scalar::Int,
                    encoding: Encoding::I32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: ".corner_edge".into(),
                        domain: DOMAIN_CORNER,
                        data_type: DT_INT32,
                        uv_active: false,
                    },
                })
            }
            other => Err(ShimError::value(format!(
                "unsupported loop property '{other}'"
            ))),
        },
        "polygons" | "polygon" => match attribute {
            "material_index" => {
                if let Some(attr) =
                    find_attr(&attrs, "material_index", Some(DOMAIN_FACE), Some(DT_INT32))
                {
                    return existing_attr_plan(&attr, Some(counts.faces), endian, false);
                }
                if attr_name_exists(&attrs, "material_index") {
                    return Err(ShimError::value("attribute name conflict: material_index"));
                }
                Ok(TargetPlan {
                    count: counts.faces,
                    width: 1,
                    scalar: Scalar::Int,
                    encoding: Encoding::I32,
                    endian,
                    single: false,
                    invert_bool: false,
                    location: Location::Create {
                        name: "material_index".into(),
                        domain: DOMAIN_FACE,
                        data_type: DT_INT32,
                        uv_active: false,
                    },
                })
            }
            "sharp_face" | "use_smooth" => {
                let invert = attribute == "use_smooth";
                if let Some(attr) =
                    find_attr(&attrs, "sharp_face", Some(DOMAIN_FACE), Some(DT_BOOL))
                {
                    return existing_attr_plan(&attr, Some(counts.faces), endian, invert);
                }
                if attr_name_exists(&attrs, "sharp_face") {
                    return Err(ShimError::value("attribute name conflict: sharp_face"));
                }
                Ok(TargetPlan {
                    count: counts.faces,
                    width: 1,
                    scalar: Scalar::Int,
                    encoding: Encoding::U8Bool,
                    endian,
                    single: false,
                    invert_bool: invert,
                    location: Location::Create {
                        name: "sharp_face".into(),
                        domain: DOMAIN_FACE,
                        data_type: DT_BOOL,
                        uv_active: false,
                    },
                })
            }
            "loop_total" | "loop_start" => Err(ShimError::read_only(format!(
                "polygon '{attribute}' is derived from face offsets and is read-only"
            ))),
            other => Err(ShimError::value(format!(
                "unsupported polygon property '{other}'"
            ))),
        },
        _ => Err(ShimError::unsupported(format!(
            "unsupported mesh collection '{collection}'"
        ))),
    }
}

fn finite_column<T>(items: &[T], decode: impl Fn(&T) -> f32) -> bool {
    // Reduce a cache-sized block without a data-dependent branch per value.
    let (blocks, tail) = items.as_chunks::<256>();
    blocks.iter().all(|block| {
        block.iter().fold(true, |finite, value| finite & decode(value).is_finite())
    }) && tail.iter().all(|value| decode(value).is_finite())
}

#[derive(Clone, Copy)]
enum ColumnInput<'a> {
    Floats(&'a [f32]),
    Ints(&'a [i32]),
    LeFloats(&'a [u8]),
    LeInts(&'a [u8]),
    Bytes(&'a [u8]),
}

impl<'a> ColumnInput<'a> {
    fn len(self) -> usize {
        match self {
            Self::Floats(values) => values.len(),
            Self::Ints(values) => values.len(),
            Self::LeFloats(bytes) | Self::LeInts(bytes) => bytes.len() / 4,
            Self::Bytes(bytes) => bytes.len(),
        }
    }

    fn scalar(self) -> Scalar {
        match self {
            Self::Floats(_) | Self::LeFloats(_) => Scalar::Float,
            _ => Scalar::Int,
        }
    }

    fn float(self, i: usize) -> f32 {
        match self {
            Self::Floats(values) => values[i],
            Self::LeFloats(bytes) => draw_f32(Endian::Little, bytes, i * 4),
            _ => unreachable!("float column"),
        }
    }

    fn int(self, i: usize) -> i32 {
        match self {
            Self::Ints(values) => values[i],
            Self::LeInts(bytes) => draw_i32(Endian::Little, bytes, i * 4),
            Self::Bytes(bytes) => i32::from(bytes[i]),
            _ => unreachable!("integer column"),
        }
    }

    fn native_bytes(self, plan: &TargetPlan) -> Option<&'a [u8]> {
        if !matches!(plan.endian, Endian::Little) {
            return None;
        }
        match (self, plan.encoding) {
            (Self::Floats(values), Encoding::F32) if cfg!(target_endian = "little") => Some(bytemuck::cast_slice(values)),
            (Self::Ints(values), Encoding::I32) if cfg!(target_endian = "little") => Some(bytemuck::cast_slice(values)),
            (Self::LeFloats(bytes), Encoding::F32) | (Self::LeInts(bytes), Encoding::I32) => Some(bytes),
            _ => None,
        }
    }

    fn validate(self, plan: &TargetPlan, rows: usize) -> Result<()> {
        if let Self::LeFloats(bytes) | Self::LeInts(bytes) = self && !bytes.len().is_multiple_of(4) {
            return Err(ShimError::value("expected whole 32-bit column elements"));
        }
        if self.scalar() != plan.scalar {
            return Err(ShimError::value(if plan.scalar == Scalar::Float {
                "expected a Float32Array target"
            } else {
                "expected an integer target"
            }));
        }
        let expected = rows.checked_mul(plan.width)
            .ok_or_else(|| ShimError::range("buffer too large"))?;
        let len = self.len();
        if len != expected {
            let ty = if plan.scalar == Scalar::Float { "floats" } else { "integers" };
            return Err(ShimError::value(format!("expected {expected} {ty}, got {len}")));
        }
        // Authored custom scalar attributes are editable even before Mesh.validate repairs them.
        let unvalidated = matches!(&plan.location,
            Location::Existing { attr: Some(attr), .. } if attr.unvalidated_scalar);
        if !unvalidated && !match self {
            Self::Floats(values) => finite_column(values, |&v| v),
            Self::LeFloats(bytes) => finite_column(bytes.as_chunks::<4>().0, |&v| f32::from_le_bytes(v)),
            _ => true,
        } {
            return Err(ShimError::value("non-finite float in buffer"));
        }
        let bounds = match plan.encoding {
            Encoding::I8 => Some(i32::from(i8::MIN)..=i32::from(i8::MAX)),
            Encoding::I16 => Some(i32::from(i16::MIN)..=i32::from(i16::MAX)),
            _ => None,
        };
        if let Some(bounds) = bounds && (0..len).any(|i| !bounds.contains(&self.int(i))) {
            return Err(ShimError::rna_type("couldn't access the py sequence"));
        }
        Ok(())
    }

    fn encode_row(self, plan: &TargetPlan, row: usize, dst: &mut [u8]) {
        let first = row * plan.width;
        match plan.encoding {
            Encoding::F32 => {
                for (c, slot) in dst.chunks_exact_mut(4).enumerate() {
                    put_f32(plan.endian, slot, self.float(first + c));
                }
            }
            Encoding::I32 => {
                for (c, slot) in dst.chunks_exact_mut(4).enumerate() {
                    put_i32(plan.endian, slot, self.int(first + c));
                }
            }
            Encoding::I16 => {
                for (c, slot) in dst.chunks_exact_mut(2).enumerate() {
                    put_i16(plan.endian, slot, self.int(first + c) as i16);
                }
            }
            Encoding::I8 => {
                dst[0] = self.int(first) as u8;
            }
            Encoding::U8Bool => {
                dst[0] = u8::from((self.int(first) != 0) ^ plan.invert_bool);
            }
            Encoding::SrgbRgba8 => {
                for (c, slot) in dst[..3].iter_mut().enumerate() {
                    *slot = linear_to_srgb_byte(self.float(first + c));
                }
                dst[3] = unit_to_byte(self.float(first + 3));
            }
            Encoding::LinearRgba8 => {
                for (c, slot) in dst.iter_mut().enumerate() {
                    *slot = unit_to_byte(self.float(first + c));
                }
            }
        }
    }
}

fn encode_column(plan: &TargetPlan, input: ColumnInput<'_>) -> Result<Payload> {
    input.validate(plan, plan.count)?;
    let item_bytes = plan.width * encoding_size(plan.encoding);
    let total = plan.count.checked_mul(item_bytes)
        .ok_or_else(|| ShimError::range("buffer too large"))?;
    if total == 0 {
        return Ok(Payload { bytes: Vec::new(), item_bytes, promote: false });
    }
    let direct = input.native_bytes(plan);
    if !plan.single && let Some(bytes) = direct {
        return Ok(Payload { bytes: bytes.to_vec(), item_bytes, promote: false });
    }
    if plan.single {
        let mut first = [0; 64];
        let first = &mut first[..item_bytes];
        input.encode_row(plan, 0, first);
        let mut next = [0; 64];
        let next = &mut next[..item_bytes];
        let uniform = (1..plan.count).all(|i| {
            input.encode_row(plan, i, next);
            next == first
        });
        if uniform {
            return Ok(Payload { bytes: first.to_vec(), item_bytes, promote: false });
        }
    }
    let mut bytes = vec![0; total];
    if let Some(direct) = direct {
        bytes.copy_from_slice(direct);
    } else {
        for (i, row) in bytes.chunks_exact_mut(item_bytes).enumerate() {
            input.encode_row(plan, i, row);
        }
    }
    Ok(Payload { bytes, item_bytes, promote: plan.single })
}

fn create_attribute(
    e: &mut Edit,
    mesh_old: u64,
    plan: &TargetPlan,
    put_data: impl FnOnce(&mut Edit) -> Result<Key>,
) -> Result<()> {
    let Location::Create {
        name,
        domain,
        data_type,
        uv_active,
    } = &plan.location
    else {
        return Err(ShimError::invalid(
            "create_attribute requires a create plan",
        ));
    };
    let mesh_key = Key::id(mesh_old);
    let (attrs_old, attrs_num) = {
        let mesh = e.value(mesh_key)?;
        let attrs_old = mesh.ptr("attribute_storage.dna_attributes");
        let count = mesh.int("attribute_storage.dna_attributes_num");
        if count < 0 {
            return Err(ShimError::invalid("negative attribute count"));
        }
        (attrs_old, count as usize)
    };
    let file = e.file;
    let header = file.header();
    let dna = file.dna();
    let attr_index = dna
        .find("Attribute")
        .ok_or_else(|| ShimError::unsupported("missing SDNA type Attribute"))?;
    let attr_size = dna.structure(attr_index).map_or(0, |s| s.size);
    if attr_size == 0 {
        return Err(ShimError::unsupported("invalid SDNA type Attribute"));
    }
    let name_off = field_offset(dna, "Attribute", "name")?;
    let data_type_off = field_offset(dna, "Attribute", "data_type")?;
    let domain_off = field_offset(dna, "Attribute", "domain")?;
    let storage_off = field_offset(dna, "Attribute", "storage_type")?;
    let data_off = field_offset(dna, "Attribute", "data")?;
    let arr_index = dna
        .find("AttributeArray")
        .ok_or_else(|| ShimError::unsupported("missing SDNA type AttributeArray"))?;
    let arr_size = dna.structure(arr_index).map_or(0, |s| s.size);
    if arr_size == 0 {
        return Err(ShimError::unsupported("invalid SDNA type AttributeArray"));
    }
    let arr_data_off = field_offset(dna, "AttributeArray", "data")?;
    let arr_size_off = field_offset(dna, "AttributeArray", "size")?;
    let arr_single_off = field_offset(dna, "AttributeArray", "is_single")?;
    let old_bytes = if attrs_old != 0 && attrs_num > 0 {
        let key = Key::data(mesh_old, attrs_old);
        let bytes = e.bytes(key)?.to_vec();
        let need = attrs_num
            .checked_mul(attr_size)
            .ok_or_else(|| ShimError::range("attribute table too large"))?;
        if bytes.len() < need {
            return Err(ShimError::value("truncated attribute table"));
        }
        bytes
    } else {
        Vec::new()
    };
    let data_key = put_data(e)?;
    let arr_key = e.add(mesh_old, "AttributeArray", 1)?;
    {
        let bytes = e.bytes_mut(arr_key)?;
        if bytes.len() < arr_size {
            return Err(ShimError::value("truncated AttributeArray"));
        }
        put_ptr(
            header.endian,
            header.pointer_size,
            &mut bytes[arr_data_off..],
            data_key.old,
        )?;
        put_i64(
            header.endian,
            &mut bytes[arr_size_off..],
            i64::try_from(plan.count).map_err(|_| ShimError::range("attribute too large"))?,
        );
        bytes[arr_single_off] = 0;
    }
    let mut name_bytes = Vec::with_capacity(name.len() + 1);
    name_bytes.extend_from_slice(name.as_bytes());
    name_bytes.push(0);
    let name_key = e.raw(mesh_old, &name_bytes)?;
    let new_key = e.add(mesh_old, "Attribute", attrs_num + 1)?;
    {
        let bytes = e.bytes_mut(new_key)?;
        let base = attrs_num
            .checked_mul(attr_size)
            .ok_or_else(|| ShimError::range("attribute table too large"))?;
        if bytes.len() < base + attr_size {
            return Err(ShimError::value("truncated Attribute table"));
        }
        if attrs_num > 0 {
            bytes[..base].copy_from_slice(&old_bytes[..base]);
        }
        bytes[base..base + attr_size].fill(0);
        put_ptr(
            header.endian,
            header.pointer_size,
            &mut bytes[base + name_off..],
            name_key.old,
        )?;
        put_i16(
            header.endian,
            &mut bytes[base + data_type_off..],
            i16::try_from(*data_type)
                .map_err(|_| ShimError::range("attribute data type out of range"))?,
        );
        bytes[base + domain_off] = *domain as i8 as u8;
        bytes[base + storage_off] = 0;
        put_ptr(
            header.endian,
            header.pointer_size,
            &mut bytes[base + data_off..],
            arr_key.old,
        )?;
    }
    e.ptr(mesh_key, "attribute_storage.dna_attributes", new_key.old)?;
    e.int(
        mesh_key,
        "attribute_storage.dna_attributes_num",
        i64::try_from(attrs_num + 1).map_err(|_| ShimError::range("too many attributes"))?,
    )?;
    if attrs_old != 0 {
        let old_key = Key::data(mesh_old, attrs_old);
        if e.bytes(old_key).is_ok() {
            let _ = e.delete(old_key);
        }
    }
    if *uv_active {
        let (active, default) = {
            let mesh = e.value(mesh_key)?;
            (
                mesh.ptr("active_uv_map_attribute"),
                mesh.ptr("default_uv_map_attribute"),
            )
        };
        if active == 0 {
            let key = e.raw(mesh_old, &name_bytes)?;
            let _ = e.ptr(mesh_key, "active_uv_map_attribute", key.old);
        }
        if default == 0 {
            let key = e.raw(mesh_old, &name_bytes)?;
            let _ = e.ptr(mesh_key, "default_uv_map_attribute", key.old);
        }
    }
    Ok(())
}

fn clear_array_sharing(e: &mut Edit, mesh_old: u64, arr_old: u64) -> Result<()> {
    let file = e.file;
    let dna = file.dna();
    let Some(arr_index) = dna.find("AttributeArray") else {
        return Ok(());
    };
    let Some(field) = dna.field(arr_index, "sharing_info") else {
        return Ok(());
    };
    let width = file.header().pointer_size;
    let key = Key::data(mesh_old, arr_old);
    if let Ok(bytes) = e.bytes_mut(key)
        && bytes.len() >= field.offset + width
    {
        bytes[field.offset..field.offset + width].fill(0);
    }
    Ok(())
}

fn promote_single_attribute(
    e: &mut Edit,
    mesh_old: u64,
    plan: &TargetPlan,
    payload: Payload,
    old_values: u64,
    attr: AttrTarget,
) -> Result<()> {
    let file = e.file;
    let header = file.header();
    let dna = file.dna();
    let arr_index = dna
        .find("AttributeArray")
        .ok_or_else(|| ShimError::unsupported("missing SDNA type AttributeArray"))?;
    let arr_size = dna.structure(arr_index).map_or(0, |s| s.size);
    if arr_size == 0 {
        return Err(ShimError::unsupported("invalid SDNA type AttributeArray"));
    }
    let arr_data_off = field_offset(dna, "AttributeArray", "data")?;
    let arr_size_off = field_offset(dna, "AttributeArray", "size")?;
    let arr_single_off = field_offset(dna, "AttributeArray", "is_single")?;
    let attr_index = dna
        .find("Attribute")
        .ok_or_else(|| ShimError::unsupported("missing SDNA type Attribute"))?;
    let attr_size = dna.structure(attr_index).map_or(0, |s| s.size);
    if attr_size == 0 {
        return Err(ShimError::unsupported("invalid SDNA type Attribute"));
    }
    let attr_storage_off = field_offset(dna, "Attribute", "storage_type")?;
    let attr_data_off = field_offset(dna, "Attribute", "data")?;
    let data_key = e.add_owned_raw_data(mesh_old, payload.bytes)?;
    let arr_key = e.add(mesh_old, "AttributeArray", 1)?;
    {
        let bytes = e.bytes_mut(arr_key)?;
        if bytes.len() < arr_size {
            return Err(ShimError::value("truncated AttributeArray"));
        }
        put_ptr(
            header.endian,
            header.pointer_size,
            &mut bytes[arr_data_off..],
            data_key.old,
        )?;
        put_i64(
            header.endian,
            &mut bytes[arr_size_off..],
            i64::try_from(plan.count).map_err(|_| ShimError::range("attribute too large"))?,
        );
        bytes[arr_single_off] = 0;
    }
    let attrs_old = e
        .value(Key::id(mesh_old))?
        .ptr("attribute_storage.dna_attributes");
    if attrs_old == 0 {
        return Err(ShimError::removed("missing attribute storage"));
    }
    let base = attr
        .index
        .checked_mul(attr_size)
        .ok_or_else(|| ShimError::range("attribute table too large"))?;
    {
        let bytes = e.bytes_mut(Key::data(mesh_old, attrs_old))?;
        if bytes.len() < base + attr_size {
            return Err(ShimError::value("truncated Attribute table"));
        }
        bytes[base + attr_storage_off] = 0;
        put_ptr(
            header.endian,
            header.pointer_size,
            &mut bytes[base + attr_data_off..],
            arr_key.old,
        )?;
    }
    let mut superseded = vec![old_values, attr.data_ptr];
    superseded.sort_unstable();
    superseded.dedup();
    for old in superseded {
        if old == 0 || old == data_key.old || old == arr_key.old {
            continue;
        }
        let key = Key::data(mesh_old, old);
        if e.bytes(key).is_ok() {
            let _ = e.delete(key);
        }
    }
    Ok(())
}

fn read_plan_row(mesh: Value<'_>, plan: &TargetPlan, index: usize, row: &mut [u8]) -> Result<()> {
    let Location::Existing { old, offset, stride, .. } = plan.location else {
        return Err(ShimError::missing("mesh attribute data"));
    };
    let index = if plan.single { 0 } else { index };
    let at = stride.checked_mul(index).and_then(|n| n.checked_add(offset))
        .ok_or_else(|| ShimError::range("mesh row offset overflow"))?;
    mesh.file().read_local_payload(mesh.old(), old, at, row)
        .ok_or_else(|| ShimError::value("mesh buffer extends past data block"))
}

fn zero_mesh_flag(mesh:Value<'_>,collection:&str,field:&str,name:&str,domain:i64)->Result<bool> {
    let counts=mesh_counts(mesh)?;
    Ok(mesh_flag_column(collection,field,&counts).is_some()&&
        (name!="uv_seam"||find_attr(&collect_attrs(mesh,&counts)?,
            ".uv_seam",Some(domain),Some(DT_BOOL)).is_none()))
}

fn filter_selected(selected:Vec<i32>,hidden:Option<Vec<i32>>)->Vec<usize> {
    selected.into_iter().enumerate().filter_map(|(i,s)| {
        (s!=0&&hidden.as_ref().is_none_or(|h|h[i]==0)).then_some(i)
    }).collect()
}

fn check_mesh_row(index: usize, count: usize) -> Result<()> {
    if index >= count {
        return Err(ShimError::range("mesh element index out of range"));
    }
    Ok(())
}

fn apply_plan(
    engine: &mut NativeEngine,
    mesh_old: u64,
    plan: TargetPlan,
    mut payload: Payload,
) -> Result<()> {
    if plan.count == 0 {
        return Ok(());
    }
    engine.edit(|e| match plan.location {
        Location::Existing { old, offset, stride, attr } => {
            if plan.single && payload.promote {
                let attr = attr.ok_or_else(|| ShimError::invalid("missing attribute record"))?;
                promote_single_attribute(e, mesh_old, &plan, payload, old, attr)?;
                if attr.kind == Some(MeshEditKind::Shading) {
                    e.note_mesh_row(mesh_old, MeshEditKind::Shading, 0..plan.count);
                }
                return Ok(());
            }
            let key = Key::data(mesh_old, old);
            let items = if plan.single { 1 } else { plan.count };
            let meta = e.file.local_block_meta(mesh_old, old)
                .ok_or_else(|| ShimError::removed("mesh data block missing"))?;
            let end = (items - 1).checked_mul(stride).and_then(|n| n.checked_add(offset))
                .and_then(|n| n.checked_add(payload.item_bytes))
                .filter(|&end| end <= meta.len)
                .ok_or_else(|| ShimError::value("mesh buffer extends past data block"))?;
            if meta.sdna == 0 && offset == 0 && stride == payload.item_bytes && meta.len - end <= 3 {
                let pad = meta.len - end;
                if pad != 0 {
                    let mut tail = [0; 3];
                    e.file.read_local_payload(mesh_old, old, end, &mut tail[..pad])
                        .ok_or_else(|| ShimError::value("mesh buffer extends past data block"))?;
                    payload.bytes.extend_from_slice(&tail[..pad]);
                }
                e.replace_raw_data(key, payload.bytes)?;
                if let Some(kind) = attr.and_then(|target| target.kind)
                    && (!plan.single || kind == MeshEditKind::Shading)
                {
                    if kind == MeshEditKind::Positions {
                        e.note_position_column(key, plan.count);
                    } else {
                        e.note_mesh_row(mesh_old, kind, 0..plan.count);
                    }
                }
            } else {
                let bytes = e.bytes_mut(key)?;
                for (i, src) in payload.bytes.chunks_exact(payload.item_bytes).enumerate() {
                    let start = offset + i * stride;
                    bytes[start..start + src.len()].copy_from_slice(src);
                }
            }
            if let Some(attr) = attr.filter(|attr| attr.storage_type == 0) {
                clear_array_sharing(e, mesh_old, attr.data_ptr)?;
            }
            Ok(())
        }
        Location::Create { ref name, domain, data_type, .. } => {
            create_attribute(e, mesh_old, &plan, |e| e.add_owned_raw_data(mesh_old, payload.bytes))?;
            if mesh_row_kind(name, domain, data_type) == Some(MeshEditKind::Shading) {
                e.note_mesh_row(mesh_old, MeshEditKind::Shading, 0..plan.count);
            }
            Ok(())
        }
    })
}

fn apply_row(
    engine: &mut NativeEngine,
    mesh_old: u64,
    plan: TargetPlan,
    index: usize,
    input: ColumnInput<'_>,
) -> Result<()> {
    let Location::Existing { old, offset, stride, attr } = plan.location else {
        return Err(ShimError::missing("mesh attribute data"));
    };
    let item_bytes = plan.width * encoding_size(plan.encoding);
    let mut row = [0; 64];
    let row = &mut row[..item_bytes];
    input.encode_row(&plan, 0, row);
    if plan.single && plan.count > 1 {
        let mesh = engine.document().get(mesh_old)
            .ok_or_else(|| ShimError::removed("mesh data block missing"))?;
        let mut current = [0; 64];
        let current = &mut current[..item_bytes];
        read_plan_row(mesh, &plan, index, current)?;
        if current != row {
            let mut bytes = current.repeat(plan.count);
            bytes[index * item_bytes..(index + 1) * item_bytes].copy_from_slice(row);
            return apply_plan(engine, mesh_old, plan, Payload { bytes, item_bytes, promote: true });
        }
    }
    let physical = if plan.single { 0 } else { index };
    let at = stride.checked_mul(physical).and_then(|n| n.checked_add(offset))
        .ok_or_else(|| ShimError::range("mesh row offset overflow"))?;
    let plain_counts = if !plan.single && attr.is_some_and(|attr| attr.kind == Some(MeshEditKind::Positions))
        && row.as_chunks::<4>().0.iter().all(|&word| crate::blend_bridge::safe_local_position(f32::from_le_bytes(word)))
        && engine.document().local_block_meta(mesh_old, old).is_some_and(|block| block.sdna == 0)
    {
        engine.document().get_id(mesh_old).and_then(|mesh| engine.doc.eval_cache.cached_plain_cage_counts(mesh))
    } else {
        None
    };
    engine.edit(|e| {
        let key = Key::data(mesh_old, old);
        let block = e.file.local_block_meta(mesh_old, old)
            .ok_or_else(|| ShimError::removed("mesh data block missing"))?;
        if block.sdna == 0 {
            e.patch_data(key, at, row)?;
            if !plan.single && let Some(kind) = attr.and_then(|target| target.kind) {
                e.note_mesh_row(mesh_old, kind, index..index + 1);
            }
        } else {
            e.bytes_mut(key)?.get_mut(at..at + row.len())
                .ok_or_else(|| ShimError::value("mesh buffer extends past data block"))?
                .copy_from_slice(row);
        }
        if let Some(attr) = attr.filter(|attr| attr.storage_type == 0) {
            clear_array_sharing(e, mesh_old, attr.data_ptr)?;
        }
        Ok(())
    })?;
    if let Some(counts) = plain_counts && let Some(mesh) = engine.document().get_id(mesh_old) {
        engine.doc.eval_cache.preserve_plain_cage_counts(mesh, counts);
    }
    Ok(())
}

fn dvert_cleanup_and_layer(mesh: Value<'_>, verts: usize) -> Result<(Vec<u64>, Option<LayerInfo>)> {
    let layer = find_layer(mesh, "vdata", CD_MDEFORMVERT, None)?;
    let mut sources = Vec::new();
    if let Some(layer) = layer {
        sources.push(layer.data_old);
    }
    let legacy = mesh.ptr("dvert");
    if legacy != 0 {
        sources.push(legacy);
    }
    sources.sort_unstable();
    sources.dedup();
    let header = mesh.header();
    let dna = mesh.file().dna();
    let dv_index = dna.find("MDeformVert");
    let (dv_size, dw_off, tw_off) = match dv_index {
        Some(index) => (
            dna.structure(index).map_or(0, |s| s.size),
            field_offset(dna, "MDeformVert", "dw")?,
            field_offset(dna, "MDeformVert", "totweight")?,
        ),
        None => (0, 0, 0),
    };
    let mut cleanup = Vec::new();
    for &source in &sources {
        cleanup.push(source);
        if dv_size == 0 || verts == 0 {
            continue;
        }
        let Ok(bytes) = local_payload(mesh, source) else {
            continue;
        };
        let need = verts
            .checked_mul(dv_size)
            .ok_or_else(|| ShimError::range("vertex weight array too large"))?;
        if bytes.len() < need {
            continue;
        }
        for vertex in 0..verts {
            let base = vertex * dv_size;
            let dw = draw_ptr(header.endian, header.pointer_size, bytes, base + dw_off)?;
            let tot = draw_i32(header.endian, bytes, base + tw_off);
            if dw != 0 && tot > 0 {
                cleanup.push(dw);
            }
        }
    }
    cleanup.sort_unstable();
    cleanup.dedup();
    Ok((cleanup, layer))
}

fn add_group(e: &mut Edit, owner: u64, list: &str, name: &str) -> Result<()> {
    let parent = Key::id(owner);
    let group = e.add(owner, "bDeformGroup", 1)?;
    e.string(group, "name", name)?;
    e.push(parent, list, group)
}

fn deform_payload(mesh: Value<'_>) -> Result<Option<(LayerInfo, BlockPayload)>> {
    let domain = if mesh.field("vert_data").is_some() { "vert_data" } else { "vdata" };
    find_layer(mesh, domain, CD_MDEFORMVERT, None)?
        .map(|layer| mesh.file().shared_local_payload(mesh.old(), layer.data_old)
            .map(|payload| (layer, payload))
            .ok_or_else(|| ShimError::removed("missing vertex weights")))
        .transpose()
}

struct DeformLayout {
    endian: Endian,
    pointer: usize,
    vert_sdna: usize,
    vert_size: usize,
    weight_sdna: usize,
    weight_size: usize,
    dw: usize,
    count: usize,
    group: usize,
    value: usize,
}

impl DeformLayout {
    fn new(file: &Blend<'_>) -> Result<Self> {
        let dna = file.dna();
        let layout = |name| -> Result<_> {
            let sdna = dna.find(name)
                .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {name}")))?;
            let size = dna.structure(sdna).map_or(0, |s| s.size);
            if size == 0 {
                return Err(ShimError::unsupported(format!("invalid SDNA type {name}")));
            }
            Ok((sdna, size))
        };
        let (vert_sdna, vert_size) = layout("MDeformVert")?;
        let (weight_sdna, weight_size) = layout("MDeformWeight")?;
        let header = file.header();
        Ok(Self {
            endian: header.endian, pointer: header.pointer_size,
            vert_sdna, vert_size, weight_sdna, weight_size,
            dw: sized_field(dna, "MDeformVert", "dw", header.pointer_size)?,
            count: sized_field(dna, "MDeformVert", "totweight", 4)?,
            group: sized_field(dna, "MDeformWeight", "def_nr", 4)?,
            value: sized_field(dna, "MDeformWeight", "weight", 4)?,
        })
    }

    fn vertex(&self, payload: &BlockPayload, vertex: usize, bytes: &mut [u8]) -> Result<(u64, usize)> {
        payload.read_at(vertex * self.vert_size, bytes)
            .ok_or_else(|| ShimError::value("truncated vertex weights"))?;
        let count = usize::try_from(draw_i32(self.endian, bytes, self.count))
            .map_err(|_| ShimError::value("negative vertex weight count"))?;
        if count == 0 {
            return Ok((0, 0));
        }
        let old = draw_ptr(self.endian, self.pointer, bytes, self.dw)?;
        Ok((old, count))
    }

    fn write_vertex(&self, bytes: &mut [u8], old: u64, count: usize) -> Result<()> {
        put_ptr(self.endian, self.pointer, &mut bytes[self.dw..], old)?;
        put_i32(self.endian, &mut bytes[self.count..], i32::try_from(count)
            .map_err(|_| ShimError::range("too many weights"))?);
        Ok(())
    }

    fn weights<'a>(&self, mesh: Value<'a>, old: u64, count: usize) -> Result<&'a [u8]> {
        let len = count.checked_mul(self.weight_size)
            .ok_or_else(|| ShimError::range("vertex weight array too large"))?;
        local_payload(mesh, old)?.get(..len)
            .ok_or_else(|| ShimError::value("truncated vertex weights"))
    }

    fn weight(&self, bytes: &[u8]) -> (u32, f32) {
        (draw_u32(self.endian, bytes, self.group), draw_f32(self.endian, bytes, self.value))
    }

    fn read_group(
        &self, mesh: Value<'_>, payload: &BlockPayload, vertex: usize, group: usize, record: &mut [u8],
    ) -> Result<f32> {
        let (old, count) = self.vertex(payload, vertex, record)?;
        if count != 0 {
            for weights in self.weights(mesh, old, count)?.chunks_exact(self.weight_size) {
                let (index, value) = self.weight(weights);
                if index as usize == group {
                    return Ok(value);
                }
            }
        }
        Ok(0.0)
    }

    fn encode(&self, entries: &[(u32, f32)]) -> Result<BlockPayload> {
        let mut bytes = vec![0; entries.len() * self.weight_size];
        for (dst, &(group, weight)) in bytes.chunks_exact_mut(self.weight_size).zip(entries) {
            put_i32(self.endian, &mut dst[self.group..], i32::try_from(group)
                .map_err(|_| ShimError::range("vertex group index out of range"))?);
            put_f32(self.endian, &mut dst[self.value..], weight);
        }
        Ok(bytes.into())
    }

    fn one(&self, recent: &mut Option<((u32, u32), BlockPayload)>, group: u32, weight: f32) -> Result<BlockPayload> {
        let bits = (group, weight.to_bits());
        if let Some((prev, encoded)) = recent && *prev == bits {
            return Ok(encoded.clone());
        }
        let payload = self.encode(&[(group, weight)])?;
        *recent = Some((bits, payload.clone()));
        Ok(payload)
    }
}

pub(super) fn mesh_validation_weight_rows(mesh:Value<'_>,points:usize)->Result<Vec<(usize,Vec<(u32,f32)>)>> {
    let Some((_,records))=deform_payload(mesh)? else {return Ok(Vec::new());};
    let layout=DeformLayout::new(mesh.file())?;
    let groups=mesh.list("vertex_group_names").count();
    let mut key=vec![0;layout.vert_size];
    let mut repairs=Vec::new();
    for vertex in 0..points {
        let (old,count)=layout.vertex(&records,vertex,&mut key)?;
        if count==0 {continue;}
        let values=layout.weights(mesh,old,count)?.chunks_exact(layout.weight_size).map(|value|layout.weight(value));
        if values.clone().any(|(group,weight)|group as usize>=groups || !(0.0..=1.0).contains(&weight)) {
            repairs.push((vertex,values.filter(|(group,_)|(*group as usize)<groups)
                .map(|(group,weight)|(group,if weight.is_finite(){weight.clamp(0.,1.)}else{0.})).collect()));
        }
    }
    Ok(repairs)
}

pub(super) fn apply_validated_mesh_weights(e:&mut Edit<'_>,owner:u64,repairs:&[(usize,Vec<(u32,f32)>)])->Result<()> {
    let (Some(first),Some(last))=(repairs.first(),repairs.last()) else {return Ok(());};
    let mesh=e.value(Key::id(owner))?;
    let Some((layer,mut records))=deform_payload(mesh)? else {return Err(ShimError::invalid("missing deform layer"));};
    let layout=DeformLayout::new(e.file)?;
    let mut row=vec![0;layout.vert_size];
    let mut pointers_changed=false;
    for (vertex,weights) in repairs {
        let (old,count)=layout.vertex(&records,*vertex,&mut row)?;
        let bytes=layout.encode(weights)?;
        if weights.len()==count {
            e.set_shared_data(Key::data(owner,old),bytes)?;
        } else {
            let next=if weights.is_empty() {0}else{e.add_shared_data(owner,layout.weight_sdna,weights.len(),bytes)?.old};
            e.delete(Key::data(owner,old))?;
            layout.write_vertex(&mut row,next,weights.len())?;
            records.write_at(*vertex*layout.vert_size,&row).ok_or_else(||ShimError::invalid("truncated deform layer"))?;
            pointers_changed=true;
        }
    }
    if pointers_changed{e.set_shared_data(Key::data(owner,layer.data_old),records)?;}
    e.note_mesh_row(owner,MeshEditKind::Weights,first.0..last.0+1);
    Ok(())
}

fn rebuild_weights(
    e: &mut Edit,
    mesh_old: u64,
    weights: &[Vec<(u32, f32)>],
    cleanup: &[u64],
    layer: Option<LayerInfo>,
) -> Result<()> {
    rebuild_weight_rows(
        e, mesh_old, weights.len(),
        weights.iter().enumerate().filter(|(_, row)| !row.is_empty()).map(|(i, row)| (i, row.as_slice())),
        cleanup, layer, false,
    )
}

fn rebuild_weight_rows<'a>(
    e: &mut Edit, mesh_old: u64, nverts: usize,
    rows: impl IntoIterator<Item = (usize, &'a [(u32, f32)])>,
    cleanup: &[u64], layer: Option<LayerInfo>, sparse: bool,
) -> Result<()> {
    let layout = DeformLayout::new(e.file)?;
    let bytes = nverts.checked_mul(layout.vert_size)
        .ok_or_else(|| ShimError::range("vertex weight array too large"))?;
    let mut sparse_vertices = sparse.then(|| BlockPayload::zeroed(bytes));
    let mut dense_vertices = if sparse { Vec::new() } else { vec![0; bytes] };
    let mut row = if sparse { vec![0; layout.vert_size] } else { Vec::new() };
    let mut recent = None;
    let mut blocks = Vec::new();
    let first = e.next_address();
    for (i, entries) in rows {
        let encoded = if let [(group, weight)] = entries {
            layout.one(&mut recent, *group, *weight)?
        } else {
            layout.encode(entries)?
        };
        let old = first.checked_add(blocks.len() as u64 * 8)
            .ok_or_else(|| ShimError::range("address space exhausted"))?;
        blocks.push((entries.len(), encoded));
        let at = i * layout.vert_size;
        if let Some(vertices) = &mut sparse_vertices {
            layout.write_vertex(&mut row, old, entries.len())?;
            vertices.write_at(at, &row).unwrap();
        } else {
            layout.write_vertex(&mut dense_vertices[at..], old, entries.len())?;
        }
    }
    e.append_data_batch(mesh_old, layout.weight_sdna, blocks.into_iter())?;
    let dvert_old = if nverts == 0 { 0 } else {
        let vertices = sparse_vertices.unwrap_or_else(|| dense_vertices.into());
        e.add_shared_data(mesh_old, layout.vert_sdna, nverts, vertices)?.old
    };
    set_deform_layer(e, mesh_old, dvert_old, cleanup, layer)
}

fn create_full_weight_run(
    e: &mut Edit, mesh_old: u64, nverts: usize, group: u32, weight: f32, cleanup: &[u64], layer: Option<LayerInfo>,
) -> Result<()> {
    let layout = DeformLayout::new(e.file)?;
    let bytes = nverts.checked_mul(layout.vert_size)
        .ok_or_else(|| ShimError::range("vertex weight array too large"))?;
    let encoded = layout.encode(&[(group, weight)])?;
    let first = e.append_data_batch(mesh_old, layout.weight_sdna, std::iter::repeat_n((1, encoded), nverts))?;
    let mut vertices = vec![0; bytes];
    for (i, row) in vertices.chunks_exact_mut(layout.vert_size).enumerate() {
        layout.write_vertex(row, first + i as u64 * 8, 1)?;
    }
    let dvert = e.add_shared_data(mesh_old, layout.vert_sdna, nverts, vertices.into())?;
    set_deform_layer(e, mesh_old, dvert.old, cleanup, layer)
}

// An owned consecutive run avoids a per-vertex address lookup or allocation.
// Different groups, sparse rows and imported storage continue to use row edits.
fn replace_full_weight_run(
    e: &mut Edit, mesh_old: u64, vertices: &BlockPayload, nverts: usize, group: u32, weight: f32,
) -> Result<bool> {
    let layout = DeformLayout::new(e.file)?;
    let mut record = vec![0; layout.vert_size];
    let (first, count) = layout.vertex(vertices, 0, &mut record)?;
    if count != 1 {
        return Ok(false);
    }
    let rows = vertices.chunks_exact(layout.vert_size);
    if rows.len() != nverts || !rows.enumerate().all(|(i, record)| {
        draw_i32(layout.endian, record, layout.count) == 1
            && draw_ptr(layout.endian, layout.pointer, record, layout.dw).ok() ==
                first.checked_add(i as u64 * 8)
    }) {
        return Ok(false);
    }
    let mut changed = false;
    if !e.file.shared_data_run_matches(mesh_old, first, layout.weight_sdna, nverts, layout.weight_size, |bytes| {
        let (index, old_weight) = layout.weight(bytes);
        changed |= old_weight.to_bits() != weight.to_bits();
        index == group
    }) {
        return Ok(false);
    }
    if changed {
        let payload = layout.encode(&[(group, weight)])?;
        e.set_shared_data_run(SharedDataRun { owner: mesh_old, first, sdna: layout.weight_sdna, rows: nverts, payload });
    }
    Ok(true)
}

fn weight_after(mut current: f32, updates: &[(usize, f32)], mode: i32) -> f32 {
    for &(_, value) in updates {
        current = match mode {
            0 => value,
            1 => current + value,
            _ => current - value,
        }.clamp(0.0, 1.0);
    }
    current
}

fn patch_weight_rows(
    e: &mut Edit, mesh_old: u64, layer: LayerInfo, mut vertices: BlockPayload,
    group: u32, updates: &[(usize, f32)], mode: i32,
) -> Result<i32> {
    let mesh = e.value(Key::id(mesh_old))?;
    let layout = DeformLayout::new(e.file)?;
    let mut record = vec![0; layout.vert_size];
    let mut count_assigned = 0;
    let mut recent = None;
    let mut changed = false;
    for rows in updates.chunk_by(|a, b| a.0 == b.0) {
        let vertex = rows[0].0;
        let (old, count) = layout.vertex(&vertices, vertex, &mut record)?;
        let bytes = if count == 0 { &[] } else { layout.weights(mesh, old, count)? };
        let found = bytes.chunks_exact(layout.weight_size).enumerate()
            .find_map(|(i, raw)| {
                let (index, weight) = layout.weight(raw);
                (index == group).then_some((i, weight))
            });
        let next = weight_after(found.map_or(0.0, |(_, weight)| weight), rows, mode);
        count_assigned += i32::from(next > 0.0);
        match (found, next > 0.0) {
            (Some((_, prev)), true) if prev.to_bits() == next.to_bits() => (),
            (Some((i, _)), true) => {
                let key = Key::data(mesh_old, old);
                let meta = e.file.local_block_meta(mesh_old, old)
                    .ok_or_else(|| ShimError::removed("vertex weights missing"))?;
                if count == 1 && meta.len == layout.weight_size {
                    e.set_shared_data(key, layout.one(&mut recent, group, next)?)?;
                } else {
                    let next = match layout.endian { Endian::Little => next.to_le_bytes(), Endian::Big => next.to_be_bytes() };
                    e.patch_data(key, i * layout.weight_size + layout.value, &next)?;
                }
            }
            (None, false) => (),
            _ => {
                let n = if found.is_some() { count - 1 } else { count + 1 };
                let new = if n == 0 {
                    0
                } else {
                    let payload = if count == 0 {
                        layout.one(&mut recent, group, next)?
                    } else {
                        let mut weights = Vec::with_capacity(n);
                        weights.extend(bytes.chunks_exact(layout.weight_size).enumerate()
                            .filter(|(i, _)| found.is_none_or(|(found, _)| *i != found))
                            .map(|(_, raw)| layout.weight(raw)));
                        if found.is_none() {
                            weights.push((group, next));
                        }
                        layout.encode(&weights)?
                    };
                    e.add_shared_data(mesh_old, layout.weight_sdna, n, payload)?.old
                };
                if old != 0 {
                    e.delete(Key::data(mesh_old, old))?;
                }
                layout.write_vertex(&mut record, new, n)?;
                vertices.write_at(vertex * layout.vert_size, &record).unwrap();
                changed = true;
            }
        }
    }
    if changed {
        e.set_shared_data(Key::data(mesh_old, layer.data_old), vertices)?;
    }
    Ok(count_assigned)
}

fn set_deform_layer(
    e: &mut Edit, mesh_old: u64, dvert_old: u64, cleanup: &[u64], layer: Option<LayerInfo>,
) -> Result<()> {
    let mesh_key = Key::id(mesh_old);
    let file = e.file;
    let header = file.header();
    let dna = file.dna();
    let modern_mesh = dna.find("Mesh").is_some_and(|mesh_sdna| {
        dna.field(mesh_sdna, "attribute_storage").is_some()
            && dna.field(mesh_sdna, "vdata").is_some()
    });
    if modern_mesh {
        if let Some(mesh_sdna) = dna.find("Mesh")
            && dna.field(mesh_sdna, "dvert").is_some()
        {
            e.ptr(mesh_key, "dvert", 0)?;
        }
        let layer_index = dna
            .find("CustomDataLayer")
            .ok_or_else(|| ShimError::unsupported("missing SDNA type CustomDataLayer"))?;
        let layer_size = dna.structure(layer_index).map_or(0, |s| s.size);
        let type_off = field_offset(dna, "CustomDataLayer", "type")?;
        let data_off = field_offset(dna, "CustomDataLayer", "data")?;
        let sharing_off = dna
            .field(layer_index, "sharing_info")
            .map(|field| field.offset);
        if let Some(layer) = layer {
            let key = Key::data(mesh_old, layer.layers_old);
            if dvert_old == 0 {
                let count = usize::try_from(e.value(mesh_key)?.int("vdata.totlayer").max(0))
                    .map_err(|_| ShimError::invalid("negative layer count"))?;
                if count <= 1 {
                    let _ = e.ptr(mesh_key, "vdata.layers", 0);
                    let _ = e.int(mesh_key, "vdata.totlayer", 0);
                    let _ = e.int(mesh_key, "vdata.maxlayer", 0);
                    if e.bytes(key).is_ok() {
                        let _ = e.delete(key);
                    }
                } else {
                    let base = layer
                        .index
                        .checked_mul(layer_size)
                        .ok_or_else(|| ShimError::range("layer offset overflow"))?;
                    let need = count
                        .checked_mul(layer_size)
                        .ok_or_else(|| ShimError::range("layer table too large"))?;
                    {
                        let bytes = e.bytes_mut(key)?;
                        if bytes.len() < need || base + layer_size > need {
                            return Err(ShimError::value("truncated CustomDataLayer array"));
                        }
                        bytes.copy_within(base + layer_size..need, base);
                        let last = need - layer_size;
                        bytes[last..need].fill(0);
                    }
                    e.int(
                        mesh_key,
                        "vdata.totlayer",
                        i64::try_from(count - 1)
                            .map_err(|_| ShimError::range("too many layers"))?,
                    )?;
                }
            } else {
                let base = layer
                    .index
                    .checked_mul(layer_size)
                    .ok_or_else(|| ShimError::range("layer offset overflow"))?;
                {
                    let bytes = e.bytes_mut(key)?;
                    let offset = base
                        .checked_add(data_off)
                        .ok_or_else(|| ShimError::range("layer offset overflow"))?;
                    if bytes.len() < offset + header.pointer_size {
                        return Err(ShimError::value("truncated CustomDataLayer array"));
                    }
                    put_ptr(
                        header.endian,
                        header.pointer_size,
                        &mut bytes[offset..],
                        dvert_old,
                    )?;
                    if let Some(sharing_off) = sharing_off {
                        let sharing = base
                            .checked_add(sharing_off)
                            .ok_or_else(|| ShimError::range("layer offset overflow"))?;
                        if bytes.len() >= sharing + header.pointer_size {
                            bytes[sharing..sharing + header.pointer_size].fill(0);
                        }
                    }
                }
            }
        } else if dvert_old != 0 {
            let (layers_old, old_count, old_max) = {
                let mesh = e.value(mesh_key)?;
                (
                    mesh.ptr("vdata.layers"),
                    mesh.int("vdata.totlayer").max(0),
                    mesh.int("vdata.maxlayer"),
                )
            };
            let old_count = usize::try_from(old_count)
                .map_err(|_| ShimError::invalid("negative layer count"))?;
            let new_count = old_count
                .checked_add(1)
                .ok_or_else(|| ShimError::range("too many layers"))?;
            let new_key = e.add(mesh_old, "CustomDataLayer", new_count)?;
            let old_bytes = if layers_old != 0 && old_count > 0 {
                let bytes = e.bytes(Key::data(mesh_old, layers_old))?.to_vec();
                let need = old_count
                    .checked_mul(layer_size)
                    .ok_or_else(|| ShimError::range("layer table too large"))?;
                if bytes.len() < need {
                    return Err(ShimError::value("truncated CustomDataLayer array"));
                }
                bytes
            } else {
                Vec::new()
            };
            {
                let bytes = e.bytes_mut(new_key)?;
                let need = new_count
                    .checked_mul(layer_size)
                    .ok_or_else(|| ShimError::range("layer table too large"))?;
                if bytes.len() < need {
                    return Err(ShimError::value("truncated CustomDataLayer array"));
                }
                bytes.fill(0);
                let copy = old_bytes
                    .len()
                    .min(old_count.saturating_mul(layer_size))
                    .min(need);
                if copy != 0 {
                    bytes[..copy].copy_from_slice(&old_bytes[..copy]);
                }
                let base = old_count * layer_size;
                put_i32(
                    header.endian,
                    &mut bytes[base + type_off..],
                    i32::try_from(CD_MDEFORMVERT)
                        .map_err(|_| ShimError::range("layer type out of range"))?,
                );
                if let Ok(name_off) = field_offset(dna, "CustomDataLayer", "name") {
                    let name = b"MDeformVert\0";
                    let max_len = dna.field(layer_index, "name").map_or(0, |field| field.size);
                    let len = name.len().min(max_len);
                    if len > 0 && base + name_off + len <= bytes.len() {
                        bytes[base + name_off..base + name_off + len].copy_from_slice(&name[..len]);
                    }
                }
                put_ptr(
                    header.endian,
                    header.pointer_size,
                    &mut bytes[base + data_off..],
                    dvert_old,
                )?;
                if let Some(sharing_off) = sharing_off {
                    let sharing = base + sharing_off;
                    if bytes.len() >= sharing + header.pointer_size {
                        bytes[sharing..sharing + header.pointer_size].fill(0);
                    }
                }
            }
            e.ptr(mesh_key, "vdata.layers", new_key.old)?;
            e.int(
                mesh_key,
                "vdata.totlayer",
                i64::try_from(new_count).map_err(|_| ShimError::range("too many layers"))?,
            )?;
            e.int(
                mesh_key,
                "vdata.maxlayer",
                old_max.max(
                    i64::try_from(new_count).map_err(|_| ShimError::range("too many layers"))?,
                ),
            )?;
            if layers_old != 0 && layers_old != new_key.old {
                let old_key = Key::data(mesh_old, layers_old);
                if e.bytes(old_key).is_ok() {
                    let _ = e.delete(old_key);
                }
            }
        }
    } else {
        if let Some(mesh_sdna) = dna.find("Mesh")
            && dna.field(mesh_sdna, "dvert").is_some()
        {
            e.ptr(mesh_key, "dvert", dvert_old)?;
        }
        if let Some(layer) = layer {
            let layer_index = dna
                .find("CustomDataLayer")
                .ok_or_else(|| ShimError::unsupported("missing SDNA type CustomDataLayer"))?;
            let layer_size = dna.structure(layer_index).map_or(0, |s| s.size);
            let data_off = field_offset(dna, "CustomDataLayer", "data")?;
            let key = Key::data(mesh_old, layer.layers_old);
            let bytes = e.bytes_mut(key)?;
            let offset = layer
                .index
                .checked_mul(layer_size)
                .and_then(|n| n.checked_add(data_off))
                .ok_or_else(|| ShimError::range("layer offset overflow"))?;
            if bytes.len() < offset + header.pointer_size {
                return Err(ShimError::value("truncated CustomDataLayer array"));
            }
            put_ptr(
                header.endian,
                header.pointer_size,
                &mut bytes[offset..],
                dvert_old,
            )?;
        }
    }
    for &old in cleanup {
        if old == 0 || old == dvert_old {
            continue;
        }
        let key = Key::data(mesh_old, old);
        if e.bytes(key).is_ok() {
            let _ = e.delete(key);
        }
    }
    Ok(())
}

/// The mesh element an attribute holds one value for.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshAttributeDomain {
    Point,
    Edge,
    Face,
    Corner,
}

impl MeshAttributeDomain {
    /// From Blender's name: `POINT`, `EDGE`, `FACE` or `CORNER`.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "POINT" => Self::Point,
            "EDGE" => Self::Edge,
            "FACE" => Self::Face,
            "CORNER" => Self::Corner,
            _ => return None,
        })
    }

    fn code(self) -> i64 {
        match self {
            Self::Point => DOMAIN_POINT,
            Self::Edge => DOMAIN_EDGE,
            Self::Face => DOMAIN_FACE,
            Self::Corner => DOMAIN_CORNER,
        }
    }

    fn count(self, counts: &MeshCounts) -> usize {
        match self {
            Self::Point => counts.verts,
            Self::Edge => counts.edges,
            Self::Face => counts.faces,
            Self::Corner => counts.corners,
        }
    }
}

/// The value type of a mesh attribute.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum MeshAttributeType {
    Bool,
    Int,
    Int8,
    Int16_2D,
    Int32_2D,
    Float,
    Float2,
    FloatVector,
    Float4x4,
    FloatColor,
    ByteColor,
    Quaternion,
}

impl MeshAttributeType {
    /// From Blender's RNA attribute type identifier.
    pub fn from_name(name: &str) -> Option<Self> {
        Some(match name {
            "BOOLEAN" => Self::Bool,
            "INT" => Self::Int,
            "INT8" => Self::Int8,
            "INT16_2D" => Self::Int16_2D,
            "INT32_2D" => Self::Int32_2D,
            "FLOAT" => Self::Float,
            "FLOAT2" => Self::Float2,
            "FLOAT_VECTOR" => Self::FloatVector,
            "FLOAT4X4" => Self::Float4x4,
            "FLOAT_COLOR" => Self::FloatColor,
            "BYTE_COLOR" => Self::ByteColor,
            "QUATERNION" => Self::Quaternion,
            _ => return None,
        })
    }

    /// Values per element in a buffer of this type.
    pub fn width(self) -> usize {
        match self {
            Self::Bool | Self::Int | Self::Int8 | Self::Float => 1,
            Self::Float2 | Self::Int16_2D | Self::Int32_2D => 2,
            Self::FloatVector => 3,
            Self::FloatColor | Self::ByteColor | Self::Quaternion => 4,
            Self::Float4x4 => 16,
        }
    }

    fn code(self) -> i64 {
        match self {
            Self::Bool => DT_BOOL,
            Self::Int => DT_INT32,
            Self::Int8 => DT_INT8,
            Self::Int16_2D => DT_INT16_2D,
            Self::Int32_2D => DT_INT32_2D,
            Self::Float => DT_FLOAT,
            Self::Float2 => DT_FLOAT2,
            Self::FloatVector => DT_FLOAT3,
            Self::Float4x4 => DT_FLOAT4X4,
            Self::FloatColor => DT_FLOAT_COLOR,
            Self::ByteColor => DT_BYTE_COLOR,
            Self::Quaternion => DT_QUATERNION,
        }
    }
}

/// The values of one attribute, `width` per element in element order.
#[derive(Clone, Copy, Debug)]
pub enum MeshAttributeValues<'a> {
    /// For the float types, and for a byte colour given as linear RGBA.
    Floats(&'a [f32]),
    /// For integer attributes and `Bool` (nonzero is true).
    Ints(&'a [i32]),
    /// For `ByteColor`: sRGB RGBA bytes, stored as they are.
    Bytes(&'a [u8]),
}

fn unit_to_byte(value: f32) -> u8 {
    (value.clamp(0.0, 1.0) * 255.0 + 0.5) as u8
}

fn linear_to_srgb(value: f32) -> f32 {
    if value <= 0.003_130_8 {
        value * 12.92
    } else {
        1.055 * value.powf(1.0 / 2.4) - 0.055
    }
}

// Blender's byte color setters use the vector approximation of the transfer
// function. The exact powf curve rounds differently near some byte boundaries.
fn linear_to_srgb_byte(value: f32) -> u8 {
    if value < 0.003_130_8 {
        return unit_to_byte(12.92 * value);
    }
    let value = value.min(1.0);
    let estimate = (value * f32::from_bits(0x5eb504f3)).to_bits() as f32 * (2.0 / 3.0);
    let estimate = f32::from_bits(estimate as u32);
    let base = (value * estimate + value * value / estimate.sqrt())
        * (0.999852 / (3.0 * 0.62996054));
    unit_to_byte(1.055 * base.sqrt().sqrt() - 0.055)
}
const PARALLEL_FLOATS: usize = 65_536;
const PARALLEL_CHUNK: usize = 4096;

fn all_floats(values: &[f32], check: impl Fn(f32) -> bool + Sync) -> bool {
    if values.len() >= PARALLEL_FLOATS {
        values
            .par_chunks(PARALLEL_CHUNK)
            .all(|chunk| chunk.iter().all(|&value| check(value)))
    } else {
        values.iter().all(|&value| check(value))
    }
}

fn floats_finite(values: &[f32]) -> bool {
    all_floats(values, f32::is_finite)
}

fn floats_finite_non_negative(values: &[f32]) -> bool {
    all_floats(values, |value| value.is_finite() && value >= 0.0)
}

fn floats_non_negative(values: &[f32]) -> bool {
    all_floats(values, |value| value >= 0.0)
}

fn encode_attribute(
    ty: MeshAttributeType,
    values: MeshAttributeValues<'_>,
    count: usize,
    endian: Endian,
) -> Result<Vec<u8>> {
    encode_attribute_impl(ty, values, count, endian, false)
}

fn encode_attribute_prevalidated(
    ty: MeshAttributeType,
    values: MeshAttributeValues<'_>,
    count: usize,
    endian: Endian,
) -> Result<Vec<u8>> {
    encode_attribute_impl(ty, values, count, endian, true)
}

fn encode_attribute_impl(
    ty: MeshAttributeType,
    values: MeshAttributeValues<'_>,
    count: usize,
    endian: Endian,
    finite_checked: bool,
) -> Result<Vec<u8>> {
    let expected = count
        .checked_mul(ty.width())
        .ok_or_else(|| ShimError::range("buffer too large"))?;
    let sized = |got: usize| {
        if got == expected {
            Ok(())
        } else {
            Err(ShimError::value(format!(
                "expected {expected} values, got {got}"
            )))
        }
    };
    let finite = |values: &[f32]| {
        if finite_checked || floats_finite(values) {
            Ok(())
        } else {
            Err(ShimError::value("non-finite float in buffer"))
        }
    };
    match (ty, values) {
        (MeshAttributeType::Bool, MeshAttributeValues::Ints(values)) => {
            sized(values.len())?;
            Ok(values.iter().map(|&value| u8::from(value != 0)).collect())
        }
        (MeshAttributeType::Int8, MeshAttributeValues::Ints(values)) => {
            sized(values.len())?;
            values.iter().map(|&value| {
                i8::try_from(value).map(|v| v as u8)
                    .map_err(|_| ShimError::value("attribute value is outside the signed 8-bit range"))
            }).collect()
        }
        (MeshAttributeType::Int16_2D, MeshAttributeValues::Ints(values)) => {
            sized(values.len())?;
            let mut bytes = vec![0u8; values.len() * 2];
            for (dst, &value) in bytes.as_chunks_mut::<2>().0.iter_mut().zip(values) {
                let value = i16::try_from(value)
                    .map_err(|_| ShimError::value("attribute value is outside the signed 16-bit range"))?;
                put_i16(endian, dst, value);
            }
            Ok(bytes)
        }
        (MeshAttributeType::Int | MeshAttributeType::Int32_2D, MeshAttributeValues::Ints(values)) => {
            sized(values.len())?;
            if cfg!(target_endian = "little") && matches!(endian, Endian::Little) {
                return Ok(bytemuck::cast_slice::<i32, u8>(values).to_vec());
            }
            let mut bytes = vec![0u8; values.len() * 4];
            for (dst, &value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                put_i32(endian, dst, value);
            }
            Ok(bytes)
        }
        (MeshAttributeType::ByteColor, MeshAttributeValues::Bytes(values)) => {
            sized(values.len())?;
            Ok(values.to_vec())
        }
        (MeshAttributeType::ByteColor, MeshAttributeValues::Floats(values)) => {
            sized(values.len())?;
            finite(values)?;
            Ok(values
                .as_chunks::<4>()
                .0
                .iter()
                .flat_map(|rgba| {
                    [
                        linear_to_srgb_byte(rgba[0]),
                        linear_to_srgb_byte(rgba[1]),
                        linear_to_srgb_byte(rgba[2]),
                        unit_to_byte(rgba[3]),
                    ]
                })
                .collect())
        }
        (
            MeshAttributeType::Float
            | MeshAttributeType::Float2
            | MeshAttributeType::FloatVector
            | MeshAttributeType::Float4x4
            | MeshAttributeType::FloatColor
            | MeshAttributeType::Quaternion,
            MeshAttributeValues::Floats(values),
        ) => {
            sized(values.len())?;
            finite(values)?;
            if cfg!(target_endian = "little") && matches!(endian, Endian::Little) {
                return Ok(bytemuck::cast_slice::<f32, u8>(values).to_vec());
            }
            let mut bytes = vec![0u8; values.len() * 4];
            for (dst, &value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(values) {
                put_f32(endian, dst, value);
            }
            Ok(bytes)
        }
        (ty, _) => Err(ShimError::value(format!(
            "buffer kind does not match attribute type {ty:?}"
        ))),
    }
}

fn pack_instance_axis_row(
    transform: &[f32; 12],
    indices: [usize; 3],
    endian: Endian,
    row: &mut [u8],
) {
    match endian {
        Endian::Little => {
            for (word, index) in row.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
                *word = transform[index].to_le_bytes();
            }
        }
        Endian::Big => {
            for (word, index) in row.as_chunks_mut::<4>().0.iter_mut().zip(indices) {
                *word = transform[index].to_be_bytes();
            }
        }
    }
}

fn pack_instance_axis(
    transforms: &[[f32; 12]],
    indices: [usize; 3],
    endian: Endian,
    out: &mut [u8],
) {
    if transforms.len() >= PARALLEL_FLOATS {
        out.par_chunks_mut(PARALLEL_CHUNK * 12)
            .enumerate()
            .for_each(|(block, chunk)| {
                let start = block.saturating_mul(PARALLEL_CHUNK);
                for (i, row) in chunk.as_chunks_mut::<12>().0.iter_mut().enumerate() {
                    if let Some(transform) = transforms.get(start + i) {
                        pack_instance_axis_row(transform, indices, endian, row);
                    }
                }
            });
    } else {
        for (transform, row) in transforms.iter().zip(out.as_chunks_mut::<12>().0) {
            pack_instance_axis_row(transform, indices, endian, row);
        }
    }
}

/// The domain and type Blender fixes for the name, or an error for a name that belongs to
/// the mesh's topology.
fn builtin_attribute(name: &str) -> Result<Option<(MeshAttributeDomain, MeshAttributeType)>> {
    match name {
        "position" | ".edge_verts" | ".corner_vert" | ".corner_edge" => Err(ShimError::value(
            format!("attribute '{name}' is mesh topology: replace the geometry instead"),
        )),
        "material_index" => Ok(Some((MeshAttributeDomain::Face, MeshAttributeType::Int))),
        "sharp_face" => Ok(Some((MeshAttributeDomain::Face, MeshAttributeType::Bool))),
        "sharp_edge" | "uv_seam" | ".select_edge" | ".hide_edge" => {
            Ok(Some((MeshAttributeDomain::Edge, MeshAttributeType::Bool)))
        }
        ".select_vert" | ".hide_vert" => Ok(Some((MeshAttributeDomain::Point, MeshAttributeType::Bool))),
        ".select_poly" | ".hide_poly" => Ok(Some((MeshAttributeDomain::Face, MeshAttributeType::Bool))),
        _ => Ok(None),
    }
}

/// Where an attribute being set already sits in the mesh's table, and the blocks only it
/// uses.
struct AttrSlot {
    index: usize,
    superseded: Vec<u64>,
}

/// The first of the mesh's name pointers `fields` that is unset gets its own copy of `name`.
fn name_unset_pointers(e: &mut Edit, mesh_old: u64, fields: &[&str], name: &[u8]) -> Result<()> {
    let mesh_key = Key::id(mesh_old);
    for field in fields {
        let unset = {
            let mesh = e.value(mesh_key)?;
            mesh.field(field).is_some() && mesh.ptr(field) == 0
        };
        if unset {
            let key = e.raw(mesh_old, name)?;
            e.ptr(mesh_key, field, key.old)?;
        }
    }
    Ok(())
}

#[allow(clippy::too_many_arguments)]
fn store_attribute(
    e: &mut Edit,
    mesh_old: u64,
    slot: Option<&AttrSlot>,
    name: &str,
    domain: MeshAttributeDomain,
    data_type: i64,
    count: usize,
    payload: ColumnBytes,
    single: bool,
) -> Result<()> {
    let mesh_key = Key::id(mesh_old);
    let (attrs_old, attrs_num) = {
        let mesh = e.value(mesh_key)?;
        let count = mesh.int("attribute_storage.dna_attributes_num");
        (
            mesh.ptr("attribute_storage.dna_attributes"),
            usize::try_from(count).map_err(|_| ShimError::invalid("negative attribute count"))?,
        )
    };
    if attrs_num > 0 && attrs_old == 0 {
        return Err(ShimError::value(format!(
            "mesh counts {attrs_num} attributes and has no table of them"
        )));
    }
    let file = e.file;
    let header = file.header();
    let dna = file.dna();
    let pointer = header.pointer_size;
    let (attr_size, _) = struct_layout_of(dna, "Attribute", "name")?;
    let name_off = sized_field(dna, "Attribute", "name", pointer)?;
    let data_type_off = sized_field(dna, "Attribute", "data_type", 2)?;
    let domain_off = sized_field(dna, "Attribute", "domain", 1)?;
    let storage_off = sized_field(dna, "Attribute", "storage_type", 1)?;
    let data_off = sized_field(dna, "Attribute", "data", pointer)?;
    let payload = payload.raw_payload()?;
    let values_old = if payload.is_empty() {
        0
    } else if data_type == i64::from(ba_blend::mesh::ATTR_STRING) {
        let values = e.add(mesh_old, "MStringProperty", count)?;
        e.bytes_mut(values)?.copy_from_slice(&payload);
        values.old
    } else {
        e.append_data_batch(mesh_old, 0, std::iter::once((1, payload)))?
    };
    let arr_key = e.add(mesh_old, if single { "AttributeSingle" } else { "AttributeArray" }, 1)?;
    e.ptr(arr_key, "data", values_old)?;
    if !single {
        e.int(arr_key, "size", i64::try_from(count).map_err(|_| ShimError::range("attribute too large"))?)?;
    }
    let mut name_bytes = name.as_bytes().to_vec();
    name_bytes.push(0);
    let (table, base) = match slot {
        Some(slot) => (
            Key::data(mesh_old, attrs_old),
            slot.index
                .checked_mul(attr_size)
                .ok_or_else(|| ShimError::range("attribute table too large"))?,
        ),
        None => {
            let base = attrs_num
                .checked_mul(attr_size)
                .ok_or_else(|| ShimError::range("attribute table too large"))?;
            let old_table = if attrs_old != 0 && attrs_num > 0 {
                let bytes = e.bytes(Key::data(mesh_old, attrs_old))?.to_vec();
                if bytes.len() < base {
                    return Err(ShimError::value("truncated attribute table"));
                }
                bytes
            } else {
                Vec::new()
            };
            let name_key = e.raw(mesh_old, &name_bytes)?;
            let table = e.add(mesh_old, "Attribute", attrs_num + 1)?;
            {
                let bytes = e.bytes_mut(table)?;
                if bytes.len() < base + attr_size {
                    return Err(ShimError::value("truncated Attribute table"));
                }
                bytes[..base].copy_from_slice(&old_table[..base]);
                bytes[base..base + attr_size].fill(0);
                put_ptr(
                    header.endian,
                    header.pointer_size,
                    &mut bytes[base + name_off..],
                    name_key.old,
                )?;
            }
            e.ptr(mesh_key, "attribute_storage.dna_attributes", table.old)?;
            e.int(
                mesh_key,
                "attribute_storage.dna_attributes_num",
                i64::try_from(attrs_num + 1)
                    .map_err(|_| ShimError::range("too many attributes"))?,
            )?;
            if attrs_old != 0 {
                let old_key = Key::data(mesh_old, attrs_old);
                if e.bytes(old_key).is_ok() {
                    e.delete(old_key)?;
                }
            }
            (table, base)
        }
    };
    {
        let bytes = e.bytes_mut(table)?;
        if bytes.len() < base + attr_size {
            return Err(ShimError::value("truncated Attribute table"));
        }
        let record = &mut bytes[base..base + attr_size];
        put_i16(
            header.endian,
            &mut record[data_type_off..],
            i16::try_from(data_type)
                .map_err(|_| ShimError::range("attribute data type out of range"))?,
        );
        record[domain_off] = domain.code() as u8;
        record[storage_off] = u8::from(single);
        put_ptr(
            header.endian,
            header.pointer_size,
            &mut record[data_off..],
            arr_key.old,
        )?;
    }
    for &old in slot.iter().flat_map(|slot| &slot.superseded) {
        let key = Key::data(mesh_old, old);
        if e.bytes(key).is_ok() {
            e.delete(key)?;
        }
    }
    let on_surface = matches!(
        domain,
        MeshAttributeDomain::Point | MeshAttributeDomain::Corner
    );
    if on_surface && matches!(data_type, DT_FLOAT_COLOR | DT_BYTE_COLOR)
    {
        name_unset_pointers(
            e,
            mesh_old,
            &["active_color_attribute", "default_color_attribute"],
            &name_bytes,
        )?;
    }
    if domain == MeshAttributeDomain::Corner && data_type == DT_FLOAT2 {
        name_unset_pointers(
            e,
            mesh_old,
            &["active_uv_map_attribute", "default_uv_map_attribute"],
            &name_bytes,
        )?;
    }
    Ok(())
}

/// The offset of `field` in SDNA struct `ty`, when the field is `width` bytes that lie
/// within the struct: a write of that width at the offset stays in one record.
fn sized_field(dna: &ba_blend::Dna, ty: &str, field: &str, width: usize) -> Result<usize> {
    let index = dna
        .find(ty)
        .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {ty}")))?;
    let size = dna.structure(index).map_or(0, |s| s.size);
    let found = dna
        .field(index, field)
        .ok_or_else(|| ShimError::unsupported(format!("missing SDNA field {ty}.{field}")))?;
    if found.size != width || found.offset.checked_add(width).is_none_or(|end| end > size) {
        return Err(ShimError::unsupported(format!(
            "SDNA field {ty}.{field} is not {width} bytes within its struct"
        )));
    }
    Ok(found.offset)
}

/// The size of SDNA struct `ty` and the offset of its `field`.
fn struct_layout_of(dna: &ba_blend::Dna, ty: &str, field: &str) -> Result<(usize, usize)> {
    let index = dna
        .find(ty)
        .ok_or_else(|| ShimError::unsupported(format!("missing SDNA type {ty}")))?;
    let size = dna.structure(index).map_or(0, |s| s.size);
    if size == 0 {
        return Err(ShimError::unsupported(format!("invalid SDNA type {ty}")));
    }
    Ok((size, field_offset(dna, ty, field)?))
}
fn pointcloud_upsert_attr(
    e: &mut Edit,
    pc_old: u64,
    name: &str,
    ty: MeshAttributeType,
    count: usize,
    payload: Vec<u8>,
) -> Result<()> {
    let pc_key = Key::id(pc_old);
    let (attrs_old, attrs_num, slot, superseded) = {
        let pc = e.value(pc_key)?;
        let listed =
            usize::try_from(pc.int("attribute_storage.dna_attributes_num").max(0)).unwrap_or(0);
        let attrs_old = pc.ptr("attribute_storage.dna_attributes");
        let mut slot = None;
        let mut kept = HashSet::new();
        let mut target = Vec::new();
        for (index, attr) in pc
            .array("attribute_storage.dna_attributes")
            .take(listed)
            .enumerate()
        {
            let data_ptr = attr.ptr("data");
            let values_ptr = if data_ptr != 0 {
                pc.get(data_ptr).map_or(0, |array| array.ptr("data"))
            } else {
                0
            };
            let refs = [data_ptr, values_ptr];
            if attr.string("name") == name {
                slot = Some(index);
                target.extend(refs);
            } else {
                kept.extend(refs);
            }
        }
        let superseded: Vec<u64> = target
            .into_iter()
            .filter(|old| *old != 0 && !kept.contains(old) && pc.block(*old).is_some())
            .collect();
        (attrs_old, listed, slot, superseded)
    };
    if attrs_num > 0 && attrs_old == 0 {
        return Err(ShimError::value(
            "point cloud counts attributes and has no table of them",
        ));
    }
    if slot.is_some() && attrs_old == 0 {
        return Err(ShimError::value("point cloud has no attribute table"));
    }
    let file = e.file;
    let header = file.header();
    let dna = file.dna();
    let pointer = header.pointer_size;
    let (attr_size, _) = struct_layout_of(dna, "Attribute", "name")?;
    let name_off = sized_field(dna, "Attribute", "name", pointer)?;
    let data_type_off = sized_field(dna, "Attribute", "data_type", 2)?;
    let domain_off = sized_field(dna, "Attribute", "domain", 1)?;
    let storage_off = sized_field(dna, "Attribute", "storage_type", 1)?;
    let data_off = sized_field(dna, "Attribute", "data", pointer)?;
    let (arr_size, _) = struct_layout_of(dna, "AttributeArray", "data")?;
    let arr_data_off = sized_field(dna, "AttributeArray", "data", pointer)?;
    let arr_size_off = sized_field(dna, "AttributeArray", "size", 8)?;
    let arr_single_off = sized_field(dna, "AttributeArray", "is_single", 1)?;
    let type_code = i16::try_from(ty.code())
        .map_err(|_| ShimError::range("attribute data type out of range"))?;

    let values_old = if payload.is_empty() {
        0
    } else {
        e.add_owned_raw_data(pc_old, payload)?.old
    };
    let arr_key = e.add(pc_old, "AttributeArray", 1)?;
    {
        let bytes = e.bytes_mut(arr_key)?;
        if bytes.len() < arr_size {
            return Err(ShimError::value("truncated AttributeArray"));
        }
        put_ptr(
            header.endian,
            pointer,
            &mut bytes[arr_data_off..],
            values_old,
        )?;
        put_i64(
            header.endian,
            &mut bytes[arr_size_off..],
            i64::try_from(count).map_err(|_| ShimError::range("attribute too large"))?,
        );
        bytes[arr_single_off] = 0;
    }

    if let Some(index) = slot {
        let base = index
            .checked_mul(attr_size)
            .ok_or_else(|| ShimError::range("attribute table too large"))?;
        let end = base
            .checked_add(attr_size)
            .ok_or_else(|| ShimError::range("attribute table too large"))?;
        let bytes = e.bytes_mut(Key::data(pc_old, attrs_old))?;
        if bytes.len() < end {
            return Err(ShimError::value("truncated Attribute table"));
        }
        let record = &mut bytes[base..end];
        put_i16(header.endian, &mut record[data_type_off..], type_code);
        record[domain_off] = MeshAttributeDomain::Point.code() as u8;
        record[storage_off] = 0;
        put_ptr(header.endian, pointer, &mut record[data_off..], arr_key.old)?;
    } else {
        let base = attrs_num
            .checked_mul(attr_size)
            .ok_or_else(|| ShimError::range("attribute table too large"))?;
        let old_table = if attrs_old != 0 && attrs_num > 0 {
            let bytes = e.bytes(Key::data(pc_old, attrs_old))?.to_vec();
            if bytes.len() < base {
                return Err(ShimError::value("truncated Attribute table"));
            }
            bytes
        } else {
            Vec::new()
        };
        let mut name_bytes = name.as_bytes().to_vec();
        name_bytes.push(0);
        let name_key = e.raw(pc_old, &name_bytes)?;
        let table = e.add(pc_old, "Attribute", attrs_num + 1)?;
        {
            let total = base
                .checked_add(attr_size)
                .ok_or_else(|| ShimError::range("attribute table too large"))?;
            let bytes = e.bytes_mut(table)?;
            if bytes.len() < total {
                return Err(ShimError::value("truncated Attribute table"));
            }
            if base > 0 {
                bytes[..base].copy_from_slice(&old_table[..base]);
            }
            bytes[base..total].fill(0);
            let record = &mut bytes[base..total];
            put_ptr(
                header.endian,
                pointer,
                &mut record[name_off..],
                name_key.old,
            )?;
            put_i16(header.endian, &mut record[data_type_off..], type_code);
            record[domain_off] = MeshAttributeDomain::Point.code() as u8;
            record[storage_off] = 0;
            put_ptr(header.endian, pointer, &mut record[data_off..], arr_key.old)?;
        }
        e.ptr(pc_key, "attribute_storage.dna_attributes", table.old)?;
        e.int(
            pc_key,
            "attribute_storage.dna_attributes_num",
            i64::try_from(attrs_num + 1).map_err(|_| ShimError::range("too many attributes"))?,
        )?;
        if attrs_old != 0 {
            let old_key = Key::data(pc_old, attrs_old);
            if e.bytes(old_key).is_ok() {
                e.delete(old_key)?;
            }
        }
    }
    for old in superseded {
        let key = Key::data(pc_old, old);
        if e.bytes(key).is_ok() {
            e.delete(key)?;
        }
    }
    Ok(())
}

impl NativeEngine {
    /// Names of stored UV layers, without loading their coordinates.
    pub fn mesh_uv_names(&self, h: Handle) -> Result<Vec<String>> {
        let (mesh, _) = self.mesh_and_object(h)?;
        let counts = mesh_counts(mesh)?;
        Ok(collect_attrs(mesh, &counts)?.into_iter()
            .filter(|attr| attr.domain == DOMAIN_CORNER && attr.data_type == DT_FLOAT2)
            .map(|attr| attr.name)
            .collect())
    }

    /// Compute loop triangles for a mesh or mesh object (matching `Mesh.calc_loop_triangles()`).
    pub fn mesh_loop_triangles(&self, h: Handle) -> Result<Vec<MeshLoopTriangle>> {
        let (mesh, _) = self.mesh_and_object(h)?;
        compute_loop_triangles(mesh)
    }

    /// `collection.foreach_get(attr, buffer)` for float mesh collections.
    ///
    /// `collection` names `vertices`, `loops`/`corners`, `polygons`/`faces`,
    /// `uv_layers[.<name>]`, `attributes[.<name>]`, `vertex_groups[.<name>]`
    /// and their common aliases. `width` is the number of floats per item.
    pub fn foreach_get_floats(
        &self,
        h: Handle,
        collection: &str,
        attribute: &str,
        width: usize,
    ) -> Result<Vec<f32>> {
        if width == 0 {
            return Err(ShimError::value("buffer width must be positive"));
        }
        let (mesh, object) = self.mesh_and_object(h)?;
        read_floats(mesh, object, collection, attribute, width)
    }

    /// `collection.foreach_get(attr, buffer)` for integer mesh collections.
    pub fn foreach_get_ints(
        &self,
        h: Handle,
        collection: &str,
        attribute: &str,
        width: usize,
    ) -> Result<Vec<i32>> {
        if width == 0 {
            return Err(ShimError::value("buffer width must be positive"));
        }
        let (mesh, object) = self.mesh_and_object(h)?;
        read_ints(mesh, object, collection, attribute, width)
    }

    /// Copy the stored little-endian column directly when its RNA representation
    /// matches the SDNA encoding. Derived and transformed columns use the usual getters.
    pub fn mesh_copy_column_to_le_bytes(
        &self, h: Handle, collection: &str, attribute: &str, floats: bool, out: &mut [u8],
    ) -> Result<bool> {
        let (mesh, _) = self.mesh_and_object(h)?;
        let Ok(plan) = resolve_write_target(mesh, collection, attribute) else { return Ok(false) };
        let Location::Existing { old, offset, stride, .. } = plan.location else { return Ok(false) };
        if out.is_empty() || plan.single || !matches!(plan.endian, Endian::Little)
            || plan.encoding != if floats { Encoding::F32 } else { Encoding::I32 }
            || stride != plan.width * 4
            || plan.width == 4 && color_srgb_requested(collection, attribute)
            || plan.count.checked_mul(stride) != Some(out.len())
        {
            return Ok(false);
        }
        mesh.file().read_local_payload(mesh.old(), old, offset, out)
            .ok_or_else(|| ShimError::value("mesh buffer extends past data block"))?;
        Ok(true)
    }

    /// Keep visible rows from one mesh domain, resolving the hide column once.
    pub fn mesh_retain_visible_rows(&self, h: Handle, collection: &str, rows: &mut Vec<usize>) -> Result<()> {
        if rows.is_empty() { return Ok(()); }
        let (mesh, object) = self.mesh_and_object(h)?;
        let plan = resolve_write_target(mesh, collection, "hide").ok();
        if plan.as_ref().is_some_and(|plan| matches!(plan.location, Location::Create { .. })) { return Ok(()); }
        if let Some(plan) = plan.filter(|plan| plan.encoding == Encoding::U8Bool && plan.width == 1) {
            let mut write = 0;
            for read in 0..rows.len() {
                let row = rows[read];
                let mut byte = [0];
                check_mesh_row(row, plan.count)?;
                read_plan_row(mesh, &plan, row, &mut byte)?;
                if (byte[0] != 0) == plan.invert_bool {
                    rows[write] = row;
                    write += 1;
                }
            }
            rows.truncate(write);
        } else {
            let hidden = read_ints(mesh, object, collection, "hide", 1)?;
            if let Some(&row) = rows.iter().max() { check_mesh_row(row, hidden.len())?; }
            rows.retain(|&row| hidden[row] == 0);
        }
        Ok(())
    }

    /// A uniform selection can replace an unhidden domain without enumerating its rows.
    pub(super) fn mesh_set_unhidden_selection(&mut self,h:Handle,column:&str,on:bool)->Result<bool> {
        let (mesh,_)=self.mesh_and_object(h)?;
        if mesh.field("attribute_storage").is_none() {return Ok(false);}
        let counts=mesh_counts(mesh)?;
        let Some((name,domain,count))=mesh_flag_column(column,"select",&counts) else{return Ok(false);};
        let Some((hidden,_,_))=mesh_flag_column(column,"hide",&counts) else{return Ok(false);};
        let attrs=collect_attrs(mesh,&counts)?;
        if attr_name_exists(&attrs,hidden) {return Ok(false);}
        let existing=find_attr(&attrs,name,Some(domain),Some(DT_BOOL));
        if existing.is_none()&&attr_name_exists(&attrs,name) {return Ok(false);}
        if count==0 || !on && existing.is_none() {return Ok(true);}
        let old=mesh.old();
        let revision=self.mesh_revision(old);
        if on {
            let domain=match domain {
                DOMAIN_POINT=>MeshAttributeDomain::Point,
                DOMAIN_EDGE=>MeshAttributeDomain::Edge,
                DOMAIN_FACE=>MeshAttributeDomain::Face,
                _=>unreachable!(),
            };
            self.mesh_attribute_set_encoded(h,name,domain,DT_BOOL,false,|n,_|Ok(vec![1;n].into()))?;
        } else {
            self.mesh_attribute_remove(h,name)?;
        }
        self.carry_live_mesh(old,revision,false);
        Ok(true)
    }

    pub(super) fn mesh_set_selection_bytes(&mut self,h:Handle,domain:usize,flags:Vec<u8>,existed:bool)->Result<()> {
        let (name,kind)=[
            (".select_vert",MeshAttributeDomain::Point),
            (".select_edge",MeshAttributeDomain::Edge),
            (".select_poly",MeshAttributeDomain::Face),
        ][domain];
        if flags.iter().any(|&v|v!=0) {
            self.mesh_attribute_set_encoded(h,name,kind,DT_BOOL,false,|_,_|Ok(flags.into()))?;
        } else if existed {
            self.mesh_attribute_remove(h,name)?;
        }
        Ok(())
    }

    /// One byte per edit element, with its selected bit followed by its hidden bit.
    pub fn mesh_edit_draw_flags(&self,h:Handle)->Result<[Vec<u8>;3]> {
        let (mesh,_)=self.mesh_and_object(h)?;
        let counts=mesh_counts(mesh)?;
        let attrs=collect_attrs(mesh,&counts)?;
        let mut result:[Vec<u8>;3]=std::array::from_fn(|_|Vec::new());
        for (collection,out) in ["vertices","edges","polygons"].into_iter().zip(&mut result) {
            for (attribute,bit) in [("select",1),("hide",2)] {
                let (name,domain,count)=mesh_flag_column(collection,attribute,&counts).unwrap();
                if attribute=="select" {out.resize(count,0);}
                let Some(attr)=find_attr(&attrs,name,Some(domain),Some(DT_BOOL)) else {continue;};
                if attr.size!=count {
                    return Err(ShimError::value(format!("{name}: attribute has {} items, expected {count}",attr.size)));
                }
                if count==0 {continue;}
                let bytes=local_payload(mesh,attr.values_old)?;
                if attr.single {
                    let flag=bytes.first().ok_or_else(||ShimError::value(format!("truncated attribute '{name}'")))?;
                    if *flag!=0 {for out in &mut *out {*out|=bit;}}
                }else{
                    let flags=bytes.get(..count).ok_or_else(||ShimError::value(format!("truncated attribute '{name}'")))?;
                    for (out,&flag) in out.iter_mut().zip(flags) {*out|=u8::from(flag!=0)*bit;}
                }
            }
        }
        Ok(result)
    }

    /// Selected indices of one geometry domain without expanding the flag column to integers.
    pub fn mesh_selected_rows(&self,h:Handle,collection:&str,visible:bool)->Result<Vec<usize>> {
        let (mesh,object)=self.mesh_and_object(h)?;
        let domain=["vertices","edges","polygons"].iter().position(|&c|c==collection);
        if let Some(selected)=domain.and_then(|domain|self.live_selected(mesh.old(),domain)) {
            let mut rows = selected.iter().map(|&row| row as usize).collect();
            if visible { self.mesh_retain_visible_rows(h, collection, &mut rows)?; }
            return Ok(rows);
        }
        let plan=resolve_write_target(mesh,collection,"select")?;
        if matches!(plan.location,Location::Create {..}) {return Ok(Vec::new());}
        let Location::Existing {old,offset:0,stride:1,..}=plan.location else {
            return Ok(filter_selected(read_ints(mesh,object,collection,"select",1)?, visible
                .then(||read_ints(mesh,object,collection,"hide",1)).transpose()?));
        };
        if plan.single||!matches!(plan.encoding,Encoding::U8Bool) {
            return Ok(filter_selected(read_ints(mesh,object,collection,"select",1)?,visible
                .then(||read_ints(mesh,object,collection,"hide",1)).transpose()?));
        }
        let selected=mesh.file().shared_local_payload(mesh.old(),old).and_then(|p|p.slice(0..plan.count))
            .ok_or_else(||ShimError::value("mesh selection extends past data block"))?;
        let hidden=visible.then(||resolve_write_target(mesh,collection,"hide")).transpose()?
            .filter(|p|matches!(p.location,Location::Existing {..}));
        let mut rows=Vec::new();
        for i in selected.nonzero_bytes() {
            if let Some(hide)=&hidden {
                let mut flag=[0];
                read_plan_row(mesh,hide,i,&mut flag)?;
                if flag[0]!=0 {continue;}
            }
            rows.push(i);
        }
        Ok(rows)
    }

    /// Set selected flag rows in one journal entry. Unchanged rows retain their original pages.
    pub fn mesh_set_flag_rows(&mut self,h:Handle,collection:&str,field:&str,rows:&[usize],on:bool)->Result<bool> {
        if rows.is_empty() {return Ok(false);}
        let mesh_old=self.mesh_and_object(h)?.0.old();
        let revision=self.mesh_revision(mesh_old);
        let topology = if matches!(field, "use_seam" | "use_edge_sharp") {
            self.topology_rewrite_basis()
        } else { None };
        let changed=self.write_flag_rows(h,collection,field,rows,on)?;
        if changed && topology.is_some() {
            let mesh = self.handle(Key::id(mesh_old))?;
            self.finish_topology_rewrite(topology, mesh, super::MeshTopologyProof::Local);
        }
        self.carry_live_mesh(mesh_old,revision,field!="select");
        Ok(changed)
    }

    fn write_flag_rows(&mut self,h:Handle,collection:&str,field:&str,rows:&[usize],on:bool)->Result<bool> {
        let (mesh,object)=self.mesh_and_object(h)?;
        let plan=resolve_write_target(mesh,collection,field)?;
        let owner=mesh.old();
        check_mesh_row(*rows.iter().max().unwrap(),plan.count)?;
        self.writable(h)?;
        self.writable(self.handle(Key::id(owner))?)?;
        self.check_driven(h,&format!("{collection}.{field}"))?;
        let byte=u8::from(on^plan.invert_bool);
        if rows.len().saturating_mul(32)<=plan.count&&matches!(plan.encoding,Encoding::U8Bool) {
            // The edit-mode flags are editor metadata when no graph consumer can
            // observe them. Retain the already evaluated geometry in that case.
            let metadata = field == "select"
                && object.is_some_and(|o| o.int("mode") == 1 && o.ptr("modifiers.first") == 0)
                && self.doc.eval_cache.mesh_mode_is_metadata(self.doc.plan_rev);
            if let Location::Existing {old,offset:0,stride:1,attr}=plan.location
                && !plan.single&&mesh.local_block_meta(old).is_some_and(|b|b.sdna==0&&b.len>=plan.count)
            {
                let key=Key::data(owner,old);
                let current=mesh.file().shared_local_payload(owner,old)
                    .ok_or_else(||ShimError::value("mesh flag data block is missing"))?;
                return self.edit(|e| {
                    let mut changed=false;
                    for &i in rows {
                        let mut row=[0];
                        current.read_at(i,&mut row).unwrap();
                        if (row[0]!=0)==(byte!=0) {continue;}
                        e.patch_data(key,i,&[byte])?;
                        if let Some(kind)=attr.and_then(|a|a.kind) {e.note_mesh_row(owner,kind,i..i+1);}
                        changed=true;
                    }
                    if changed&&let Some(a)=attr.filter(|a|a.storage_type==0) {
                        clear_array_sharing(e,owner,a.data_ptr)?;
                    }
                    if changed && metadata { e.note_metadata_only(); }
                    Ok(changed)
                });
            }
            if let Location::Create {ref name,domain,..}=plan.location
                && zero_mesh_flag(mesh,collection,field,name,domain)?
            {
                if byte==0 {return Ok(false);}
                let mut flags=BlockPayload::zeroed(plan.count.next_multiple_of(4));
                for &i in rows {flags.write_at(i,&[byte]).unwrap();}
                self.edit(|e| {
                    create_attribute(e,owner,&plan,|e|e.add_shared_data(owner,0,1,flags))?;
                    if metadata { e.note_metadata_only(); }
                    Ok(())
                })?;
                return Ok(true);
            }
        }
        let mut column=read_ints(mesh,object,collection,field,1)?;
        let mut changed=false;
        for &i in rows {
            changed|=(column[i]!=0)!=on;
            column[i]=i32::from(on);
        }
        if changed {self.foreach_set_ints(h,collection,field,&column)?;}
        Ok(changed)
    }

    /// Gather selected coordinates without resolving storage for each vertex.
    pub fn mesh_vertex_positions_at(&self, h: Handle, rows: &[usize]) -> Result<Vec<f32>> {
        let (mesh, object) = self.mesh_and_object(h)?;
        let mut coordinates = Vec::with_capacity(rows.len() * 3);
        if let Some(column) = position_payload(mesh) {
            let mut chunks = column.chunks();
            let first = chunks.next().unwrap_or_default();
            let count = column.len() / 12;
            if rows.len() == count && rows.iter().copied().eq(0..count) {
                coordinates.extend(std::iter::once(first).chain(chunks).flat_map(|chunk|
                    chunk.as_chunks::<4>().0.iter().copied().map(f32::from_le_bytes)));
                return Ok(coordinates);
            }
            for &row in rows {
                check_mesh_row(row, count)?;
                let at = row * 12;
                let mut bytes = [0; 12];
                let src = if first.len() == column.len() {
                    &first[at..at + 12]
                } else {
                    column.read_at(at, &mut bytes)
                        .ok_or_else(|| ShimError::range("vertex coordinate row"))?;
                    &bytes
                };
                coordinates.extend(src.as_chunks::<4>().0.iter().copied().map(f32::from_le_bytes));
            }
            return Ok(coordinates);
        }
        let column = read_floats(mesh, object, "vertices", "co", 3)?;
        for &row in rows {
            check_mesh_row(row, column.len() / 3)?;
            coordinates.extend_from_slice(&column[row * 3..][..3]);
        }
        Ok(coordinates)
    }

    /// Read one fixed-width float row without decoding the rest of its column.
    pub fn mesh_float_row(
        &self, h: Handle, collection: &str, attribute: &str, index: usize, out: &mut [f32],
    ) -> Result<()> {
        let (mesh, _) = self.mesh_and_object(h)?;
        Self::read_mesh_float_row(mesh, collection, attribute, index, out)
    }

    /// Read one row from a captured authored mesh.
    pub fn read_mesh_float_row(
        mesh: Value<'_>, collection: &str, attribute: &str, index: usize, out: &mut [f32],
    ) -> Result<()> {
        if let Ok(plan) = resolve_write_target(mesh, collection, attribute)
            && matches!(plan.location, Location::Existing { .. })
            && plan.scalar == Scalar::Float && plan.width == out.len()
        {
            check_mesh_row(index, plan.count)?;
            let mut raw = [0; 64];
            read_plan_row(mesh, &plan, index, &mut raw[..out.len() * encoding_size(plan.encoding)])?;
            let srgb = out.len() == 4 && color_srgb_requested(collection, attribute);
            for (c, value) in out.iter_mut().enumerate() {
                *value = match plan.encoding {
                    Encoding::F32 => draw_f32(plan.endian, &raw, c * 4),
                    Encoding::LinearRgba8 | Encoding::SrgbRgba8 if c < 3 => srgb_to_linear(raw[c]),
                    Encoding::LinearRgba8 | Encoding::SrgbRgba8 => f32::from(raw[c]) / 255.0,
                    _ => unreachable!("float row"),
                };
                if srgb && c < 3 {
                    *value = linear_to_srgb(*value);
                }
            }
            return Ok(());
        }
        let column = read_floats(mesh, None, collection, attribute, out.len())?;
        copy_from_row(&column, index, out)
    }

    /// The `rows` whose stored integer or boolean value is not `value`.
    pub fn mesh_int_rows_unlike(
        &self, h: Handle, collection: &str, attribute: &str, rows: &[usize], value: i32,
    ) -> Result<Vec<usize>> {
        let (mesh, object) = self.mesh_and_object(h)?;
        let stored = resolve_write_target(mesh, collection, attribute)
            .is_ok_and(|plan| matches!(plan.location, Location::Existing { .. }));
        // A column that is not stored is read once, not once per row.
        let column = if stored { None } else { Some(read_ints(mesh, object, collection, attribute, 1)?) };
        let mut unlike = Vec::new();
        for &row in rows {
            let mut held = [0];
            match &column {
                Some(column) => copy_from_row(column, row, &mut held)?,
                None => self.mesh_int_row(h, collection, attribute, row, &mut held)?,
            }
            if held[0] != value {
                unlike.push(row);
            }
        }
        Ok(unlike)
    }

    /// Read one fixed-width integer row without decoding the rest of its column.
    pub fn mesh_int_row(
        &self, h: Handle, collection: &str, attribute: &str, index: usize, out: &mut [i32],
    ) -> Result<()> {
        let (mesh, object) = self.mesh_and_object(h)?;
        if collection == "polygons" && matches!(attribute, "loop_start" | "loop_total") && out.len() == 1 {
            let [start, end] = face_offset_pair(mesh, index)?;
            out[0] = if attribute == "loop_start" { start } else { end - start };
            return Ok(());
        }
        if let Ok(plan) = resolve_write_target(mesh, collection, attribute)
            && plan.scalar == Scalar::Int && plan.width == out.len()
        {
            check_mesh_row(index, plan.count)?;
            if matches!(plan.location, Location::Existing { .. }) {
                let mut raw = [0; 64];
                read_plan_row(mesh, &plan, index, &mut raw[..out.len() * encoding_size(plan.encoding)])?;
                for (c, value) in out.iter_mut().enumerate() {
                    *value = match plan.encoding {
                        Encoding::I32 => draw_i32(plan.endian, &raw, c * 4),
                        Encoding::I16 => i32::from(draw_i16(plan.endian, &raw, c * 2)),
                        Encoding::I8 => i32::from(raw[c] as i8),
                        Encoding::U8Bool => i32::from((raw[c] != 0) ^ plan.invert_bool),
                        _ => unreachable!("integer row"),
                    };
                }
                return Ok(());
            }
            if mesh_flag_column(collection, attribute, &mesh_counts(mesh)?)
                .is_some_and(|(name, _, _)| name != "uv_seam")
            {
                out.fill(0);
                return Ok(());
            }
        }
        let column = read_ints(mesh, object, collection, attribute, out.len())?;
        copy_from_row(&column, index, out)
    }

    /// Initial UVs when a new layer has no active layer to copy.
    pub fn mesh_initial_uvs(&self, h: Handle) -> Result<Vec<f32>> {
        let (mesh, _) = self.mesh_and_object(h)?;
        let counts = mesh_counts(mesh)?;
        let offsets = read_face_offsets(mesh, counts.faces)?;
        let in_edit = self.active_object().and_then(|object| self.value(object).ok())
            .is_some_and(|object| object.int("mode") & 1 != 0)
            && self.document().ids("OB").any(|object| {
                object.int("mode") & 1 != 0 && object.ptr("data") == mesh.old()
            });
        let selected = in_edit.then(|| read_ints(mesh, None, "polygons", "select", 1)).transpose()?;
        let mut uv = vec![0.0; counts.corners.checked_mul(2)
            .ok_or_else(|| ShimError::range("UV map too large"))?];
        for (face, pair) in offsets.windows(2).enumerate() {
            if selected.as_ref().is_some_and(|flags| flags[face] == 0) {
                continue;
            }
            let start = pair[0].max(0) as usize * 2;
            let end = pair[1].max(0) as usize * 2;
            let row = uv.get_mut(start..end).ok_or_else(|| ShimError::invalid("invalid mesh face offsets"))?;
            match row.len() {
                6 => row.copy_from_slice(&[0., 0., 1., 0., 1., 1.]),
                8 => row.copy_from_slice(&[0., 0., 1., 0., 1., 1., 0., 1.]),
                len if len > 8 => {
                    let step = (1.0 / (len / 2) as f32) * std::f32::consts::TAU;
                    let mut angle = 0.0_f32;
                    for corner in row.chunks_exact_mut(2) {
                        corner[0] = 0.5 * angle.sin() + 0.5;
                        corner[1] = 0.5 * angle.cos() + 0.5;
                        angle += step;
                    }
                }
                _ => {}
            }
        }
        Ok(uv)
    }

    pub fn resolve_mesh_face_vertices(&self, h: Handle) -> Result<MeshFaceVertices> {
        let (mesh, _) = self.mesh_and_object(h)?;
        Ok(MeshFaceVertices(resolve_write_target(mesh, "loops", "vertex_index").ok()
            .filter(|plan| matches!(plan.location, Location::Existing { .. }))))
    }

    pub fn mesh_face_vertices(&self, h: Handle, face: usize, column: &MeshFaceVertices) -> Result<Vec<i32>> {
        let (mesh, _) = self.mesh_and_object(h)?;
        let [start, end] = face_offset_pair(mesh, face)?;
        let mut out = vec![0; (end - start) as usize];
        if let Some(plan) = &column.0 {
            if !out.is_empty() && !plan.single
                && matches!(plan.location, Location::Existing { offset, stride: 4, .. }
                    if (end as usize).checked_mul(4).and_then(|n| n.checked_add(offset)).is_some())
            {
                read_plan_row(mesh, plan, start as usize, bytemuck::cast_slice_mut(&mut out))?;
                match plan.endian {
                    Endian::Little => out.iter_mut().for_each(|v| *v = i32::from_le(*v)),
                    Endian::Big => out.iter_mut().for_each(|v| *v = i32::from_be(*v)),
                }
            } else {
                for (i, value) in out.iter_mut().enumerate() {
                    let mut raw = [0; 4];
                    read_plan_row(mesh, plan, start as usize + i, &mut raw)?;
                    *value = draw_i32(plan.endian, &raw, 0);
                }
            }
        } else {
            let extracted = extracted_mesh(mesh)?;
            out.copy_from_slice(&extracted.corner_verts[start as usize..end as usize]);
        }
        Ok(out)
    }

    /// The scalar type to use for an untyped sequence passed to `foreach_set`.
    pub fn mesh_column_is_integer(
        &self,
        h: Handle,
        collection: &str,
        attribute: &str,
        write: bool,
    ) -> Result<bool> {
        if group_request(collection, attribute)?.is_some() {
            return Ok(false);
        }
        let (mesh, _) = self.mesh_and_object(h)?;
        if !write {
            match (collection, attribute) {
                ("vertices" | "edges" | "loops" | "polygons", "index")
                | ("polygons", "loop_total" | "loop_start" | "face_sizes" | "face_size") => return Ok(true),
                ("vertices", "normal" | "undeformed_co")
                | ("loops", "normal")
                | ("polygons", "normal" | "center" | "area") => return Ok(false),
                _ => {}
            }
        }
        Ok(resolve_write_target(mesh, collection, attribute)?.scalar == Scalar::Int)
    }

    /// A full face selection does not need an array of row numbers or integers.
    pub fn mesh_set_full_selection_shading(&mut self, h: Handle, smooth: bool) -> Result<bool> {
        let (mesh, _) = self.mesh_and_object(h)?;
        let counts = mesh_counts(mesh)?;
        if counts.faces == 0 || mesh.field("attribute_storage").is_none() { return Ok(false); }
        let attrs = collect_attrs(mesh, &counts)?;
        let Some(selected) = find_attr(&attrs, ".select_poly", Some(DOMAIN_FACE), Some(DT_BOOL)) else {
            return Ok(false);
        };
        let flag_column = |attr: &AttrInfo| {
            let count = if attr.single { 1 } else { counts.faces };
            mesh.file().shared_local_payload(mesh.old(), attr.values_old)?.slice(0..count)
        };
        let Some(flags) = flag_column(&selected) else { return Ok(false); };
        if flags.chunks().any(|bytes| bytes.contains(&0)) { return Ok(false); }
        let old = mesh.old();
        let unchanged = match find_attr(&attrs, "sharp_face", Some(DOMAIN_FACE), Some(DT_BOOL)) {
            Some(sharp) => flag_column(&sharp).is_some_and(|p| p.chunks().all(|bytes| {
                if smooth { bytes.iter().all(|&v| v == 0) } else { !bytes.contains(&0) }
            })),
            None => smooth && !attr_name_exists(&attrs, "sharp_face"),
        };
        if unchanged { return Ok(true); }
        let rev = self.mesh_revision(old);
        self.mesh_set_smooth_by_handle(h, smooth)?;
        self.carry_live_mesh(old, rev, true);
        Ok(true)
    }

    /// Assign one smooth/flat shading flag to all polygons.
    pub fn mesh_set_smooth_by_handle(&mut self, h: Handle, smooth: bool) -> Result<()> {
        let (mesh, _) = self.mesh_and_object(h)?;
        let mesh_old = mesh.old();
        let plan = resolve_write_target(mesh, "polygons", "use_smooth")?;
        if plan.count == 0 {
            return Ok(());
        }
        self.writable(h)?;
        self.writable(self.handle(Key::id(mesh_old))?)?;
        self.check_driven(h, "polygons.use_smooth")?;
        let rows = if plan.single { 1 } else { plan.count };
        if smooth && let Location::Existing { old, offset: 0, stride: 1, attr } = plan.location
            && let Some(meta) = self.document().local_block_meta(mesh_old, old)
            && meta.sdna == 0 && (rows..=rows.saturating_add(3)).contains(&meta.len)
        {
            return self.edit(|e| {
                let key = Key::data(mesh_old, old);
                let current = e.file.shared_local_payload(mesh_old, old)
                    .ok_or_else(|| ShimError::removed("missing owned DATA"))?;
                static ZEROES: [u8; 4096] = [0; 4096];
                if current.slice(0..rows).unwrap().chunks().any(|span| {
                    span.chunks(ZEROES.len()).any(|chunk| chunk != &ZEROES[..chunk.len()])
                }) {
                    let mut cleared = BlockPayload::zeroed(meta.len);
                    let mut tail = [0; 3];
                    let tail = &mut tail[..meta.len - rows];
                    current.read_at(rows, tail).unwrap();
                    if tail.iter().any(|&byte| byte != 0) {
                        cleared.write_at(rows, tail).unwrap();
                    }
                    e.set_shared_data(key, cleared)?;
                }
                if attr.and_then(|target| target.kind) == Some(MeshEditKind::Shading) {
                    e.note_mesh_row(mesh_old, MeshEditKind::Shading, 0..plan.count);
                }
                if let Some(attr) = attr.filter(|attr| attr.storage_type == 0) {
                    clear_array_sharing(e, mesh_old, attr.data_ptr)?;
                }
                Ok(())
            });
        }
        if smooth && matches!(plan.location, Location::Create { .. }) {
            let len = plan.count.checked_next_multiple_of(4)
                .ok_or_else(|| ShimError::range("block size overflow"))?;
            return self.edit(|e| {
                // A new smooth column is all zeroes on disk; leave its pages
                // unallocated until an individual face needs to change.
                create_attribute(e, mesh_old, &plan, |e| {
                    e.add_shared_data(mesh_old, 0, 1, BlockPayload::zeroed(len))
                })?;
                e.note_mesh_row(mesh_old, MeshEditKind::Shading, 0..plan.count);
                Ok(())
            });
        }
        let bytes = vec![u8::from(!smooth); rows];
        apply_plan(self, mesh_old, plan, Payload { bytes, item_bytes: 1, promote: false })
    }

    /// `collection.foreach_set(attr, buffer)` for float mesh collections.
    pub fn foreach_set_floats(
        &mut self, h: Handle, collection: &str, attribute: &str, values: &[f32],
    ) -> Result<()> {
        self.set_mesh_column(h, collection, attribute, ColumnInput::Floats(values), None)
    }

    /// `collection.foreach_set(attr, buffer)` for integer mesh collections.
    pub fn foreach_set_ints(
        &mut self, h: Handle, collection: &str, attribute: &str, values: &[i32],
    ) -> Result<()> {
        self.set_mesh_column(h, collection, attribute, ColumnInput::Ints(values), None)
    }

    /// Copy the script VM's little-endian Float32Array directly into mesh storage.
    pub fn foreach_set_float_bytes(
        &mut self, h: Handle, collection: &str, attribute: &str, bytes: &[u8],
    ) -> Result<()> {
        self.set_mesh_column(h, collection, attribute, ColumnInput::LeFloats(bytes), None)
    }

    /// Copy an Int32Array (little endian) or widen a Uint8Array directly into mesh storage.
    pub fn foreach_set_int_bytes(
        &mut self, h: Handle, collection: &str, attribute: &str, bytes: &[u8], narrow: bool,
    ) -> Result<()> {
        let input = if narrow { ColumnInput::Bytes(bytes) } else { ColumnInput::LeInts(bytes) };
        self.set_mesh_column(h, collection, attribute, input, None)
    }

    pub fn mesh_set_uv_rows(&mut self, h: Handle, layer: &str, rows: &[(usize, [f32; 2])]) -> Result<()> {
        if rows.is_empty() { return Ok(()); }
        let attribute = format!("{layer}.uv");
        let (mesh, _) = self.mesh_and_object(h)?;
        let mesh_old = mesh.old();
        let plan = resolve_write_target(mesh, "uv_layers", &attribute)?;
        self.writable(h)?;
        self.writable(self.handle(Key::id(mesh_old))?)?;
        self.check_driven(h, &format!("uv_layers.{attribute}"))?;
        for &(row, values) in rows {
            check_mesh_row(row, plan.count)?;
            ColumnInput::Floats(&values).validate(&plan, 1)?;
        }
        let Location::Existing { old, offset, stride, attr } = plan.location else {
            return self.mesh_set_uv_rows_promote(h, &attribute, rows);
        };
        if plan.single && plan.count > 1 {
            return self.mesh_set_uv_rows_promote(h, &attribute, rows);
        }
        let width = plan.width * encoding_size(plan.encoding);
        self.edit(|e| {
            let key = Key::data(mesh_old, old);
            let block = e.file.local_block_meta(mesh_old, old)
                .ok_or_else(|| ShimError::removed("mesh data block missing"))?;
            let raw = block.sdna == 0;
            let mut changed = usize::MAX..0;
            for &(row, values) in rows {
                let at = stride.checked_mul(row).and_then(|n| n.checked_add(offset))
                    .ok_or_else(|| ShimError::range("mesh row offset overflow"))?;
                let mut encoded = [0; 8];
                ColumnInput::Floats(&values).encode_row(&plan, 0, &mut encoded[..width]);
                if raw { e.patch_data(key, at, &encoded[..width])?; }
                else {
                    e.bytes_mut(key)?.get_mut(at..at + width)
                        .ok_or_else(|| ShimError::value("mesh buffer extends past data block"))?
                        .copy_from_slice(&encoded[..width]);
                }
                changed.start = changed.start.min(row);
                changed.end = changed.end.max(row + 1);
            }
            if raw && let Some(kind) = attr.and_then(|target| target.kind) {
                e.note_mesh_row(mesh_old, kind, changed);
            }
            if let Some(attr) = attr.filter(|target| target.storage_type == 0) {
                clear_array_sharing(e, mesh_old, attr.data_ptr)?;
            }
            Ok(())
        })
    }

    fn mesh_set_uv_rows_promote(&mut self, h: Handle, attribute: &str, rows: &[(usize, [f32; 2])]) -> Result<()> {
        let mut coords = self.foreach_get_floats(h, "uv_layers", attribute, 2)?;
        for &(i, v) in rows { coords[2 * i..2 * i + 2].copy_from_slice(&v); }
        self.foreach_set_floats(h, "uv_layers", attribute, &coords)
    }

    pub fn mesh_set_float_row(
        &mut self, h: Handle, collection: &str, attribute: &str, index: usize, values: &[f32],
    ) -> Result<()> {
        self.set_mesh_column(h, collection, attribute, ColumnInput::Floats(values), Some(index))
    }

    pub fn mesh_set_int_row(
        &mut self, h: Handle, collection: &str, attribute: &str, index: usize, values: &[i32],
    ) -> Result<()> {
        self.set_mesh_column(h, collection, attribute, ColumnInput::Ints(values), Some(index))
    }

    fn set_mesh_column(
        &mut self, h: Handle, collection: &str, attribute: &str, input: ColumnInput<'_>, row: Option<usize>,
    ) -> Result<()> {
        if let Some(group) = group_request(collection, attribute)? {
            if input.scalar() != Scalar::Float || row.is_some() {
                return Err(ShimError::value("vertex group weights are float buffers"));
            }
            if let ColumnInput::Floats(values) = input {
                self.vertex_group_assign(h, &group, &[], values, 0)?;
            } else {
                let values: Vec<_> = (0..input.len()).map(|i| input.float(i)).collect();
                self.vertex_group_assign(h, &group, &[], &values, 0)?;
            }
            return Ok(());
        }
        let (mesh, object) = self.mesh_and_object(h)?;
        let mesh_old = mesh.old();
        let plan = resolve_write_target(mesh, collection, attribute)?;
        let writable_h = self.handle(Key::id(mesh_old))?;
        self.writable(h)?;
        self.writable(writable_h)?;
        self.check_driven(h, &format!("{collection}.{attribute}"))?;
        let Some(row) = row else {
            let payload = encode_column(&plan, input)?;
            return apply_plan(self, mesh_old, plan, payload);
        };
        check_mesh_row(row, plan.count)?;
        input.validate(&plan, 1)?;
        if matches!(plan.location, Location::Existing { .. }) {
            return apply_row(self, mesh_old, plan, row, input);
        }
        if matches!(plan.encoding,Encoding::U8Bool)
            && let Location::Create {ref name,domain,..}=plan.location
            && zero_mesh_flag(mesh,collection,attribute,name,domain)?
        {
            let mut flags=BlockPayload::zeroed(plan.count.next_multiple_of(4));
            let mut bytes=[0];
            input.encode_row(&plan,0,&mut bytes);
            if bytes[0]!=0 {flags.write_at(row,&bytes).unwrap();}
            return self.edit(|e|create_attribute(e,mesh_old,&plan,|e|e.add_shared_data(mesh_old,0,1,flags)));
        }
        // The legacy representation can supply values even when no modern
        // attribute exists. Preserve those values when creating the column.
        let payload = match input.scalar() {
            Scalar::Float => {
                let mut column = read_floats(mesh, object, collection, attribute, plan.width)?;
                for i in 0..plan.width {
                    column[row * plan.width + i] = input.float(i);
                }
                encode_column(&plan, ColumnInput::Floats(&column))?
            }
            Scalar::Int => {
                let mut column = read_ints(mesh, object, collection, attribute, plan.width)?;
                for i in 0..plan.width {
                    column[row * plan.width + i] = input.int(i);
                }
                encode_column(&plan, ColumnInput::Ints(&column))?
            }
        };
        apply_plan(self, mesh_old, plan, payload)
    }

    /// Creates the attribute `name` on a mesh with one value per element of `domain`, or
    /// replaces the attribute of that name, whatever its domain and type were.
    ///
    /// The first colour attribute on points or corners becomes the mesh's active and default
    /// colour, and the first FLOAT2 corner attribute its active and default UV map, as when
    /// Blender creates them. Topology attributes are refused, and `material_index`,
    /// `sharp_face` and `sharp_edge` keep the domain and type Blender reads them with.
    pub fn mesh_attribute_set(
        &mut self,
        h: Handle,
        name: &str,
        domain: MeshAttributeDomain,
        ty: MeshAttributeType,
        values: MeshAttributeValues<'_>,
    ) -> Result<()> {
        self.mesh_attribute_set_typed(h, name, domain, ty, |count, endian| {
            encode_attribute(ty, values, count, endian).map(Into::into)
        })
    }

    /// Move an importer float column into the mesh rather than encoding a second copy.
    pub fn mesh_attribute_set_owned_floats(
        &mut self, h: Handle, name: &str, domain: MeshAttributeDomain, ty: MeshAttributeType,
        values: Vec<f32>,
    ) -> Result<()> {
        self.mesh_attribute_set_typed(h, name, domain, ty, |count, endian| {
            if !matches!(ty, MeshAttributeType::Float | MeshAttributeType::Float2
                | MeshAttributeType::FloatVector | MeshAttributeType::Float4x4
                | MeshAttributeType::FloatColor | MeshAttributeType::Quaternion)
            {
                return encode_attribute(ty, MeshAttributeValues::Floats(&values), count, endian).map(Into::into);
            }
            let expected = count.checked_mul(ty.width())
                .ok_or_else(|| ShimError::range("buffer too large"))?;
            if values.len() != expected {
                return Err(ShimError::value(format!("expected {expected} values, got {}", values.len())));
            }
            if !floats_finite(&values) {
                return Err(ShimError::value("non-finite float in buffer"));
            }
            Ok(ColumnBytes::from_words(std::borrow::Cow::Owned(values), endian))
        })
    }

    fn mesh_attribute_set_typed(
        &mut self, h: Handle, name: &str, domain: MeshAttributeDomain, ty: MeshAttributeType,
        encode: impl FnOnce(usize, Endian) -> Result<ColumnBytes>,
    ) -> Result<()> {
        if name.is_empty() || name.contains('\0') {
            return Err(ShimError::value("expected an attribute name"));
        }
        if let Some(fixed) = builtin_attribute(name)?
            && fixed != (domain, ty)
        {
            return Err(ShimError::value(format!(
                "attribute '{name}' is {:?} on {:?}",
                fixed.1, fixed.0
            )));
        }
        self.mesh_attribute_set_encoded(h, name, domain, ty.code(), false, encode)
    }

    /// Write one typed attribute of a Curves geometry, on curves or on points.
    pub fn curves_attribute_typed(
        &mut self,
        curves: Handle,
        name: &str,
        curve: bool,
        ty: MeshAttributeType,
        values: MeshAttributeValues<'_>,
    ) -> Result<()> {
        let count = if curve { self.curves_curve_count(curves)? } else { self.curves_point_count(curves)? };
        let bytes = encode_attribute(ty, values, count, self.document().header().endian)?;
        self.curves_attribute_write(curves, name, ty.code() as u64, if curve { 4 } else { 0 }, count, bytes)
    }

    /// Replace a point cloud's attributes with `count` points of typed columns.
    pub fn pointcloud_set_columns(
        &mut self,
        h: Handle,
        count: usize,
        columns: &[(&str, MeshAttributeType, MeshAttributeValues<'_>)],
    ) -> Result<()> {
        let (_, endian) = self.pointcloud_old(h)?;
        let mut encoded = Vec::with_capacity(columns.len());
        for &(name, ty, values) in columns {
            encoded.push((name.to_owned(), ty.code(), encode_attribute(ty, values, count, endian)?));
        }
        self.pointcloud_replace_attributes(h, count, encoded, None)
    }

    /// Store an evaluated generic layer as the attribute of its name.
    pub(super) fn mesh_layer_set(&mut self, h: Handle, layer: &ba_blend::mesh::AttributeLayer) -> Result<()> {
        let domain = MeshAttributeDomain::from_name(layer.domain.as_str())
            .ok_or_else(|| ShimError::value("invalid attribute domain"))?;
        let single = layer.single && !layer.is_empty();
        self.mesh_attribute_set_encoded(h, &layer.name, domain, i64::from(layer.data_type), single, |count, endian| {
            if layer.len() != count {
                return Err(ShimError::value(format!("attribute '{}' does not fit its domain", layer.name)));
            }
            Ok(layer_bytes(layer, endian, single).into())
        })
    }

    /// Replace the compressed corner normal column without rewriting mesh topology.
    pub fn mesh_set_packed_corner_normals(&mut self,h:Handle,rows:&[[i16;2]])->Result<()> {
        self.mesh_attribute_set_encoded(h,"custom_normal",MeshAttributeDomain::Corner,DT_INT16_2D,false,|count,endian| {
            if rows.len()!=count {return Err(ShimError::value("invalid custom normal count"));}
            let mut data=vec![0;count*4];
            for (dst,&[a,b]) in data.chunks_exact_mut(4).zip(rows) {
                put_i16(endian,dst,a);
                put_i16(endian,&mut dst[2..],b);
            }
            Ok(data.into())
        })
    }

    fn mesh_attribute_set_encoded(
        &mut self,h:Handle,name:&str,domain:MeshAttributeDomain,data_type:i64,single:bool,
        encode:impl FnOnce(usize,Endian)->Result<ColumnBytes>,
    )->Result<()> {
        let (mesh_old, count, endian, slot) = {
            let (mesh, _) = self.mesh_and_object(h)?;
            if mesh.field("attribute_storage").is_none() {
                return Err(ShimError::unsupported(
                    "mesh predates attribute storage: save it with a current Blender first",
                ));
            }
            let counts = mesh_counts(mesh)?;
            let known = collect_attrs(mesh, &counts)?;
            let listed = usize::try_from(mesh.int("attribute_storage.dna_attributes_num"))
                .map_err(|_| ShimError::invalid("negative attribute count"))?;
            let mut slot = None;
            let mut kept = HashSet::new();
            for (index, attr) in mesh
                .array("attribute_storage.dna_attributes")
                .take(listed)
                .enumerate()
            {
                let values_old = known
                    .iter()
                    .find(|info| info.index == index)
                    .map_or(0, |info| info.values_old);
                let refs = [attr.ptr("data"), values_old];
                if slot.is_none() && attr.string("name") == name {
                    slot = Some((index, refs));
                } else {
                    kept.extend(refs);
                }
            }
            let slot = slot.map(|(index, refs)| AttrSlot {
                index,
                superseded: refs
                    .into_iter()
                    .filter(|old| *old != 0 && !kept.contains(old) && mesh.has_local_block(*old))
                    .collect(),
            });
            (
                mesh.old(),
                domain.count(&counts),
                mesh.header().endian,
                slot,
            )
        };
        let payload = encode(count, endian)?;
        let mesh_handle = self.handle(Key::id(mesh_old))?;
        self.writable(h)?;
        self.writable(mesh_handle)?;
        self.edit(|e| {
            store_attribute(
                e,
                mesh_old,
                slot.as_ref(),
                name,
                domain,
                data_type,
                count,
                payload,
                single,
            )
        })
    }

    /// Append a zero-initialized attribute. The name must be unused.
    pub fn mesh_attribute_add_raw(
        &mut self,
        h: Handle,
        name: &str,
        domain: MeshAttributeDomain,
        data_type: &str,
    ) -> Result<()> {
        let (code, stride) = match data_type {
            "INT8" => (DT_INT8, 1),
            "INT16_2D" => (DT_INT16_2D, 4),
            "INT32_2D" => (DT_INT32_2D, 8),
            "FLOAT4" => (13, 16),
            "FLOAT4X4" => (8, 64),
            "STRING" => (12, 256),
            _ => return Err(ShimError::value(format!("unknown attribute type {data_type}"))),
        };
        let (mesh_old, count) = {
            let (mesh, _) = self.mesh_and_object(h)?;
            if mesh.field("attribute_storage").is_none() {
                return Err(ShimError::unsupported(
                    "mesh predates attribute storage: save it with a current Blender first",
                ));
            }
            (mesh.old(), domain.count(&mesh_counts(mesh)?))
        };
        let payload = vec![0u8; count.checked_mul(stride).ok_or_else(|| ShimError::range("attribute too large"))?];
        let mesh_handle = self.handle(Key::id(mesh_old))?;
        self.writable(mesh_handle)?;
        self.edit(|e| store_attribute(e, mesh_old, None, name, domain, code, count, payload.into(), false))
    }

    /// Removes the named attribute from a mesh, matching Blender 5.3's
    /// `Mesh.attributes.remove(attribute)`. Required geometry attributes
    /// (`position`, `.edge_verts`, `.corner_vert`, `.corner_edge`) cannot be removed.
    pub fn mesh_attribute_remove(&mut self, h: Handle, name: &str) -> Result<()> {
        if name.is_empty() || name.contains('\0') {
            return Err(ShimError::value("expected an attribute name"));
        }
        if matches!(
            name,
            "position" | ".edge_verts" | ".corner_vert" | ".corner_edge"
        ) {
            return Err(ShimError::invalid(
                "Attribute is required and cannot be removed",
            ));
        }
        let (mesh_old, remove_index, listed, superseded, next_color, next_uv) = {
            let (mesh, _) = self.mesh_and_object(h)?;
            if mesh.field("attribute_storage").is_none() {
                return Err(ShimError::unsupported(
                    "mesh predates attribute storage: save it with a current Blender first",
                ));
            }
            let counts = mesh_counts(mesh)?;
            let known = collect_attrs(mesh, &counts)?;
            let listed = usize::try_from(mesh.int("attribute_storage.dna_attributes_num"))
                .map_err(|_| ShimError::invalid("negative attribute count"))?;
            let mut target = None;
            let mut kept = HashSet::new();
            let mut next_color: Option<String> = None;
            let mut next_uv: Option<String> = None;
            for (index, attr) in mesh
                .array("attribute_storage.dna_attributes")
                .take(listed)
                .enumerate()
            {
                let attr_name = attr.string("name");
                let info = known.iter().find(|info| info.index == index);
                let values_old = info.map_or(0, |info| info.values_old);
                let refs = [attr.ptr("name"), attr.ptr("data"), values_old];
                if target.is_none() && attr_name == name {
                    target = Some((index, refs));
                } else {
                    kept.extend(refs);
                    if let Some(info) = info {
                        let is_color = (info.data_type == MeshAttributeType::FloatColor.code()
                            || info.data_type == MeshAttributeType::ByteColor.code())
                            && (info.domain == MeshAttributeDomain::Point.code()
                                || info.domain == MeshAttributeDomain::Corner.code());
                        if is_color && next_color.is_none() {
                            next_color = Some(attr_name.to_owned());
                        }
                        if info.data_type == MeshAttributeType::Float2.code()
                            && info.domain == MeshAttributeDomain::Corner.code()
                            && next_uv.is_none()
                        {
                            next_uv = Some(attr_name.to_owned());
                        }
                    }
                }
            }
            let Some((remove_index, refs)) = target else {
                return Err(ShimError::missing(format!(
                    "Attribute '{name}' not found on mesh"
                )));
            };
            let superseded: Vec<u64> = refs
                .into_iter()
                .filter(|old| *old != 0 && !kept.contains(old) && mesh.has_local_block(*old))
                .collect();
            (
                mesh.old(),
                remove_index,
                listed,
                superseded,
                next_color,
                next_uv,
            )
        };
        let mesh_handle = self.handle(Key::id(mesh_old))?;
        self.writable(h)?;
        self.writable(mesh_handle)?;
        let removed_name = name.to_owned();
        self.edit(move |e| {
            let mesh_key = Key::id(mesh_old);
            let attrs_old = e.value(mesh_key)?.ptr("attribute_storage.dna_attributes");
            if attrs_old == 0 {
                return Err(ShimError::value("mesh has no attribute table"));
            }
            let (attr_size, _) = struct_layout_of(e.file.dna(), "Attribute", "name")?;
            let total_bytes = listed
                .checked_mul(attr_size)
                .ok_or_else(|| ShimError::range("attribute table too large"))?;
            let old_key = Key::data(mesh_old, attrs_old);
            let old_table = e.bytes(old_key)?.to_vec();
            if old_table.len() < total_bytes {
                return Err(ShimError::value("truncated attribute table"));
            }
            let remaining = listed - 1;
            if remaining == 0 {
                e.ptr(mesh_key, "attribute_storage.dna_attributes", 0)?;
                e.int(mesh_key, "attribute_storage.dna_attributes_num", 0)?;
            } else {
                let table = e.add(mesh_old, "Attribute", remaining)?;
                let before = remove_index * attr_size;
                let after = (remove_index + 1) * attr_size;
                {
                    let dst = e.bytes_mut(table)?;
                    if dst.len() < remaining * attr_size {
                        return Err(ShimError::value("truncated Attribute table"));
                    }
                    dst[..before].copy_from_slice(&old_table[..before]);
                    dst[before..remaining * attr_size]
                        .copy_from_slice(&old_table[after..total_bytes]);
                }
                e.ptr(mesh_key, "attribute_storage.dna_attributes", table.old)?;
                e.int(
                    mesh_key,
                    "attribute_storage.dna_attributes_num",
                    i64::try_from(remaining)
                        .map_err(|_| ShimError::range("too many attributes"))?,
                )?;
            }
            if e.bytes(old_key).is_ok() {
                e.delete(old_key)?;
            }
            for old in &superseded {
                let key = Key::data(mesh_old, *old);
                if e.bytes(key).is_ok() {
                    e.delete(key)?;
                }
            }
            // Clear or reassign active/default color or UV name pointers if they
            // pointed to the removed attribute.
            for (field, replacement) in [
                ("active_color_attribute", next_color.as_deref()),
                ("default_color_attribute", next_color.as_deref()),
                ("active_uv_map_attribute", next_uv.as_deref()),
                ("default_uv_map_attribute", next_uv.as_deref()),
                ("stencil_uv_map_attribute", next_uv.as_deref()),
                ("clone_uv_map_attribute", next_uv.as_deref()),
            ] {
                let current = {
                    let mesh = e.value(mesh_key)?;
                    if mesh.field(field).is_none() {
                        continue;
                    }
                    let ptr = mesh.ptr(field);
                    if ptr == 0 {
                        None
                    } else {
                        Some((ptr, mesh.string(field).to_owned()))
                    }
                };
                if let Some((old_ptr, current_name)) = current
                    && current_name == removed_name
                {
                    let new_ptr = if let Some(rep) = replacement {
                        let mut bytes = rep.as_bytes().to_vec();
                        bytes.push(0);
                        e.raw(mesh_old, &bytes)?.old
                    } else {
                        0
                    };
                    e.ptr(mesh_key, field, new_ptr)?;
                    let prev_key = Key::data(mesh_old, old_ptr);
                    if old_ptr != 0 && e.bytes(prev_key).is_ok() {
                        let _ = e.delete(prev_key);
                    }
                }
            }
            Ok(())
        })
    }

    /// ID property key on a PointCloud holding the prototype Object name.
    pub const INSTANCE_PROTO_PROP: &str = "baku_instance_proto";
    /// ID property key on a PointCloud holding the fallback prototype Mesh name.
    pub const INSTANCE_MESH_PROP: &str = "baku_instance_mesh";

    fn pointcloud_old(&self, h: Handle) -> Result<(u64, ba_blend::Endian)> {
        let value = self.value(h)?;
        let pc = match value.ty() {
            "PointCloud" => value,
            "Object" => {
                let data_old = value.ptr("data");
                if data_old == 0 {
                    return Err(ShimError::missing("point cloud object has no data"));
                }
                let data = value
                    .get(data_old)
                    .ok_or_else(|| ShimError::missing("point cloud data block missing"))?;
                if data.ty() != "PointCloud" {
                    return Err(ShimError::invalid(format!(
                        "object '{}' data is {}, not PointCloud",
                        value.id_name(),
                        data.ty()
                    )));
                }
                data
            }
            other => {
                return Err(ShimError::invalid(format!(
                    "expected PointCloud or Object, got {other}"
                )));
            }
        };
        if pc.field("attribute_storage").is_none() {
            return Err(ShimError::unsupported(
                "PointCloud predates attribute storage: save it with a current Blender first",
            ));
        }
        Ok((pc.old(), pc.header().endian))
    }

    /// Number of points stored on a native `PointCloud` datablock or `POINTCLOUD` object.
    pub fn pointcloud_point_count(&self, h: Handle) -> Result<usize> {
        let (pc_old, _) = self.pointcloud_old(h)?;
        let pc = self.value(self.handle(Key::id(pc_old))?)?;
        usize::try_from(pc.int("totpoint").max(0))
            .map_err(|_| ShimError::invalid("invalid PointCloud totpoint"))
    }

    /// Names of all attributes stored in `PointCloud.attribute_storage`.
    pub fn pointcloud_attribute_names(&self, h: Handle) -> Result<Vec<String>> {
        let (pc_old, _) = self.pointcloud_old(h)?;
        let pc = self.value(self.handle(Key::id(pc_old))?)?;
        let listed =
            usize::try_from(pc.int("attribute_storage.dna_attributes_num").max(0)).unwrap_or(0);
        Ok(pc
            .array("attribute_storage.dna_attributes")
            .take(listed)
            .map(|attr| attr.string("name").to_owned())
            .collect())
    }

    /// `BKE_mesh_to_pointcloud`: a new PointCloud with the points of `mesh` and every point
    /// attribute. An unmodified source has its columns in SDNA instead of evaluated layers.
    pub fn pointcloud_from_mesh_points(
        &mut self,
        name: &str,
        mesh: &ba_blend::mesh::Mesh,
        authored: Option<Handle>,
        materials: &[Option<Handle>],
    ) -> Result<Handle> {
        let count = mesh.positions.len();
        if count > i32::MAX as usize {
            return Err(ShimError::range("point cloud exceeds Blender point limit"));
        }
        self.transaction(|engine| {
            let cloud = engine.create(Kind::PointCloud, name)?;
            let (_, endian) = engine.pointcloud_old(cloud)?;
            let mut columns = vec![(
                "position".to_owned(),
                DT_FLOAT3,
                encode_attribute(
                    MeshAttributeType::FloatVector,
                    MeshAttributeValues::Floats(mesh.positions.as_flattened()),
                    count,
                    endian,
                )?,
            )];
            // The Mesh attribute provider exposes vertex groups as sparse
            // point-domain floats before the stored attributes.
            let source_groups;
            let group_names = if let Some(source) = authored && mesh.vertex_groups.is_empty() {
                source_groups = engine.mesh_vertex_group_names(source)?;
                &source_groups
            } else {
                &mesh.vertex_groups
            };
            let mut weights = vec![0.0; if group_names.is_empty() { 0 } else { count }];
            for (index, name) in group_names.iter().enumerate() {
                if let Some(source) = authored && mesh.vertex_groups.is_empty() {
                    weights = engine.vertex_group_weights(source, name, count)?;
                } else {
                    weights.fill(0.0);
                    for (dest, row) in weights.iter_mut().zip(&mesh.weights) {
                        if let Some((_, weight)) = row.iter().find(|(group, _)| *group as usize == index) {
                            *dest = *weight;
                        }
                    }
                }
                columns.push((name.clone(), DT_FLOAT, encode_attribute(
                    MeshAttributeType::Float, MeshAttributeValues::Floats(&weights), count, endian)?));
            }
            if let Some(source) = authored {
                let (source, _) = engine.mesh_and_object(source)?;
                columns.extend(raw_point_columns(source, count)?);
            } else {
                use ba_blend::mesh::MeshDomain;
                for layer in mesh.layers.iter().filter(|layer| layer.domain == MeshDomain::Point) {
                    let Some(name) = pointcloud_attribute_name(&layer.name) else { continue; };
                    if layer.len() != count {
                        return Err(ShimError::value(format!("point attribute '{name}' does not fit its domain")));
                    }
                    columns.push((name.to_owned(), i64::from(layer.data_type), layer_bytes(layer, endian, false)));
                }
                for layer in mesh.float2_attributes.iter().filter(|layer| layer.domain == MeshDomain::Point) {
                    if columns.iter().any(|(name, _, _)| name == &layer.name) { continue; }
                    columns.push((layer.name.clone(), DT_FLOAT2, encode_attribute(
                        MeshAttributeType::Float2, MeshAttributeValues::Floats(layer.values.as_flattened()), count, endian)?));
                }
                for layer in mesh.colors.iter().filter(|layer| layer.domain == MeshDomain::Point) {
                    if columns.iter().any(|(name, _, _)| name == &layer.name) { continue; }
                    columns.push((layer.name.clone(), DT_FLOAT_COLOR, encode_attribute(
                        MeshAttributeType::FloatColor, MeshAttributeValues::Floats(layer.values.as_flattened()), count, endian)?));
                }
            }
            engine.pointcloud_replace_attributes(cloud, count, columns, None)?;
            engine.set_mesh_materials(cloud, materials)?;
            Ok(cloud)
        })
    }

    /// Replace all points and POINT attributes on a native `PointCloud` datablock
    /// (or `POINTCLOUD` object), preserving material slots and object transforms.
    pub fn pointcloud_upload(
        &mut self,
        h: Handle,
        positions: &[[f32; 3]],
        velocities: &[[f32; 3]],
        scalars: &[(&str, &[f32])],
        drop_axes: Option<&[[f32; 3]]>,
    ) -> Result<()> {
        self.pointcloud_upload_impl(h, positions, velocities, scalars, drop_axes, false)
    }

    fn pointcloud_upload_impl(
        &mut self,
        h: Handle,
        positions: &[[f32; 3]],
        velocities: &[[f32; 3]],
        scalars: &[(&str, &[f32])],
        drop_axes: Option<&[[f32; 3]]>,
        values_checked: bool,
    ) -> Result<()> {
        let count = positions.len();
        if count > i32::MAX as usize {
            return Err(ShimError::range("point cloud exceeds Blender point limit"));
        }
        if !velocities.is_empty() && velocities.len() != count {
            return Err(ShimError::value(format!(
                "point cloud velocity count {} does not match point count {count}",
                velocities.len()
            )));
        }
        if let Some(axes) = drop_axes
            && axes.len() != count
        {
            return Err(ShimError::value(format!(
                "point cloud drop_axes count {} does not match point count {count}",
                axes.len()
            )));
        }
        for &(name, values) in scalars {
            if name.is_empty() || name.contains('\0') {
                return Err(ShimError::value("expected a point attribute name"));
            }
            if values.len() != count {
                return Err(ShimError::value(format!(
                    "point cloud attribute '{name}' count {} does not match point count {count}",
                    values.len()
                )));
            }
        }
        let (_, endian) = self.pointcloud_old(h)?;
        let mut encoded: Vec<(String, i64, Vec<u8>)> = Vec::new();
        if count > 0 {
            encoded.push((
                "position".to_owned(),
                DT_FLOAT3,
                encode_attribute_impl(
                    MeshAttributeType::FloatVector,
                    MeshAttributeValues::Floats(positions.as_flattened()),
                    count,
                    endian,
                    values_checked,
                )?,
            ));
            if !velocities.is_empty() {
                encoded.push((
                    "velocity".to_owned(),
                    DT_FLOAT3,
                    encode_attribute_impl(
                        MeshAttributeType::FloatVector,
                        MeshAttributeValues::Floats(velocities.as_flattened()),
                        count,
                        endian,
                        values_checked,
                    )?,
                ));
            }
            if let Some(axes) = drop_axes {
                encoded.push((
                    "drop_axes".to_owned(),
                    DT_FLOAT3,
                    encode_attribute_impl(
                        MeshAttributeType::FloatVector,
                        MeshAttributeValues::Floats(axes.as_flattened()),
                        count,
                        endian,
                        values_checked,
                    )?,
                ));
            }
            for &(name, values) in scalars {
                if name == "position" || name == "velocity" || name == "drop_axes" {
                    continue;
                }
                encoded.push((
                    name.to_owned(),
                    DT_FLOAT,
                    encode_attribute_impl(
                        MeshAttributeType::Float,
                        MeshAttributeValues::Floats(values),
                        count,
                        endian,
                        values_checked,
                    )?,
                ));
            }
        }

        self.pointcloud_replace_attributes(h, count, encoded, None)
    }

    pub(crate) fn pointcloud_upload_gaussians(
        &mut self,
        h: Handle,
        positions: Vec<[f32; 3]>,
        base: Vec<[f32; 4]>,
        scales: Vec<[f32; 3]>,
        rotations: Vec<[f32; 4]>,
        harmonics: Vec<Vec<[f32; 3]>>,
        mut custom: Vec<(String,i64,Vec<u8>)>,
    ) -> Result<()> {
        fn encode<const N: usize>(values: Vec<[f32; N]>, endian: Endian) -> Vec<u8> {
            values.into_iter().flatten().flat_map(|value| match endian {
                Endian::Little => value.to_le_bytes(),
                Endian::Big => value.to_be_bytes(),
            }).collect()
        }
        let (_, endian) = self.pointcloud_old(h)?;
        let count = positions.len();
        let mut encoded = Vec::with_capacity(4 + harmonics.len() + custom.len());
        encoded.push(("position".into(), DT_FLOAT3, encode(positions, endian)));
        encoded.push(("radiance:base".into(), 13, encode(base, endian)));
        encoded.push(("scale".into(), DT_FLOAT3, encode(scales, endian)));
        encoded.push(("rotation".into(), DT_QUATERNION, encode(rotations, endian)));
        encoded.extend(harmonics.into_iter().enumerate().map(|(i, column)| {
            (format!("radiance:sh_{i}"), DT_FLOAT3, encode(column, endian))
        }));
        if endian==Endian::Big {
            for (_,_,data) in &mut custom {
                for value in data.chunks_exact_mut(4) {value.reverse();}
            }
        }
        encoded.append(&mut custom);
        self.pointcloud_replace_attributes(h, count, encoded, Some(1))
    }

    fn pointcloud_replace_attributes(
        &mut self,
        h: Handle,
        count: usize,
        encoded: Vec<(String, i64, Vec<u8>)>,
        kind: Option<i64>,
    ) -> Result<()> {
        let (pc_old, _) = self.pointcloud_old(h)?;
        let pc_handle = self.handle(Key::id(pc_old))?;
        self.writable(h)?;
        self.writable(pc_handle)?;

        self.edit(move |e| {
            let pc_key = Key::id(pc_old);
            if let Some(kind) = kind {
                e.int(pc_key, "type", kind)?;
            }
            // Collect existing attribute blocks so replacing points never leaks or
            // leaves stale-length attributes behind.
            let mut old_blocks = Vec::new();
            let old_table = {
                let pc = e.value(pc_key)?;
                let listed = usize::try_from(pc.int("attribute_storage.dna_attributes_num").max(0))
                    .unwrap_or(0);
                for attr in pc.array("attribute_storage.dna_attributes").take(listed) {
                    let name_ptr = attr.ptr("name");
                    if name_ptr != 0 {
                        old_blocks.push(name_ptr);
                    }
                    let data_ptr = attr.ptr("data");
                    if data_ptr != 0 {
                        old_blocks.push(data_ptr);
                        if let Some(arr) = pc.get(data_ptr) {
                            let vals_ptr = arr.ptr("data");
                            if vals_ptr != 0 {
                                old_blocks.push(vals_ptr);
                            }
                        }
                    }
                }
                pc.ptr("attribute_storage.dna_attributes")
            };
            e.int(pc_key, "totpoint", i64::try_from(count).unwrap_or(0))?;
            e.ptr(pc_key, "attribute_storage.dna_attributes", 0)?;
            e.int(pc_key, "attribute_storage.dna_attributes_num", 0)?;
            if old_table != 0 {
                let k = Key::data(pc_old, old_table);
                if e.bytes(k).is_ok() {
                    e.delete(k)?;
                }
            }
            let mut deleted = HashSet::new();
            for old in old_blocks {
                if deleted.insert(old) {
                    let k = Key::data(pc_old, old);
                    if e.bytes(k).is_ok() {
                        e.delete(k)?;
                    }
                }
            }
            if !encoded.is_empty() {
                let header = e.file.header();
                let dna = e.file.dna();
                let pointer = header.pointer_size;
                let (attr_size, _) = struct_layout_of(dna, "Attribute", "name")?;
                let name_off = sized_field(dna, "Attribute", "name", pointer)?;
                let data_type_off = sized_field(dna, "Attribute", "data_type", 2)?;
                let domain_off = sized_field(dna, "Attribute", "domain", 1)?;
                let storage_off = sized_field(dna, "Attribute", "storage_type", 1)?;
                let data_off = sized_field(dna, "Attribute", "data", pointer)?;
                let (arr_size, _) = struct_layout_of(dna, "AttributeArray", "data")?;
                let arr_data_off = sized_field(dna, "AttributeArray", "data", pointer)?;
                let arr_size_off = sized_field(dna, "AttributeArray", "size", 8)?;
                let arr_single_off = sized_field(dna, "AttributeArray", "is_single", 1)?;

                let mut entries = Vec::with_capacity(encoded.len());
                for (name, ty, payload) in encoded {
                    let values_old = if payload.is_empty() {
                        0
                    } else {
                        e.add_owned_raw_data(pc_old, payload)?.old
                    };
                    let arr_key = e.add(pc_old, "AttributeArray", 1)?;
                    {
                        let bytes = e.bytes_mut(arr_key)?;
                        if bytes.len() < arr_size {
                            return Err(ShimError::value("truncated AttributeArray"));
                        }
                        put_ptr(
                            header.endian,
                            pointer,
                            &mut bytes[arr_data_off..],
                            values_old,
                        )?;
                        put_i64(
                            header.endian,
                            &mut bytes[arr_size_off..],
                            i64::try_from(count)
                                .map_err(|_| ShimError::range("attribute too large"))?,
                        );
                        bytes[arr_single_off] = 0;
                    }
                    let name_key = e.c_string(pc_old, &name)?;
                    entries.push((name_key.old, ty, arr_key.old));
                }
                let table = e.add(pc_old, "Attribute", entries.len())?;
                {
                    let bytes = e.bytes_mut(table)?;
                    let total = entries
                        .len()
                        .checked_mul(attr_size)
                        .ok_or_else(|| ShimError::range("attribute table too large"))?;
                    if bytes.len() < total {
                        return Err(ShimError::value("truncated Attribute table"));
                    }
                    bytes[..total].fill(0);
                    for (idx, &(name_old, ty, arr_old)) in entries.iter().enumerate() {
                        let base = idx * attr_size;
                        let record = &mut bytes[base..base + attr_size];
                        put_ptr(header.endian, pointer, &mut record[name_off..], name_old)?;
                        put_i16(
                            header.endian,
                            &mut record[data_type_off..],
                            i16::try_from(ty)
                                .map_err(|_| ShimError::range("attribute data type out of range"))?,
                        );
                        record[domain_off] = MeshAttributeDomain::Point.code() as u8;
                        record[storage_off] = 0;
                        put_ptr(header.endian, pointer, &mut record[data_off..], arr_old)?;
                    }
                }
                e.ptr(pc_key, "attribute_storage.dna_attributes", table.old)?;
                e.int(
                    pc_key,
                    "attribute_storage.dna_attributes_num",
                    i64::try_from(entries.len())
                        .map_err(|_| ShimError::range("too many attributes"))?,
                )?;
            }
            Ok(())
        })
    }

    /// Create a new group with an attribute's positive point values. Unlike
    /// the RNA assignment operator, attribute conversion does not clamp to one.
    pub fn mesh_vertex_group_from_attribute(&mut self, object: Handle, name: &str, values: &[f64]) -> Result<()> {
        let mesh=self.ptr(object,"data")?.ok_or_else(||ShimError::missing("mesh data"))?;
        let vertices=self.mesh_attribute_domain_count(mesh,MeshAttributeDomain::Point)?;
        if values.len()!=vertices {return Err(ShimError::value("attribute and point counts differ"));}
        let index=self.mesh_vertex_group_names(object)?.len() as u32;
        let ids=(0..vertices as i32).collect::<Vec<_>>();
        let mut rows=self.mesh_weight_rows(mesh,&ids)?;
        self.vertex_group_new(object,name)?;
        for (row,&value) in rows.iter_mut().zip(values) {
            if value>0. {row.push((index,value as f32));}
        }
        self.replace_mesh_weights(mesh,&rows)
    }

    /// Replace all points and POINT attributes on a native `PointCloud` with
    /// finite positions and non-negative radii.
    pub fn pointcloud_upload_points(
        &mut self,
        h: Handle,
        positions: &[[f32; 3]],
        radii: &[f32],
    ) -> Result<()> {
        if positions.len() != radii.len() {
            return Err(ShimError::value(format!(
                "point cloud radius count {} does not match point count {}",
                radii.len(),
                positions.len()
            )));
        }
        if positions.len() > i32::MAX as usize {
            return Err(ShimError::range("point cloud exceeds Blender point limit"));
        }
        if !floats_finite(positions.as_flattened()) {
            return Err(ShimError::value("non-finite point position"));
        }
        if !floats_finite_non_negative(radii) {
            return Err(ShimError::value(
                "point radius must be finite and non-negative",
            ));
        }
        self.pointcloud_upload_impl(h, positions, &[], &[("radius", radii)], None, true)
    }

    /// Set or replace one POINT-domain attribute on a native `PointCloud`
    /// datablock or `POINTCLOUD` object, preserving every other attribute.
    pub fn pointcloud_set_attribute_column(
        &mut self,
        h: Handle,
        name: &str,
        ty: MeshAttributeType,
        values: MeshAttributeValues<'_>,
    ) -> Result<()> {
        if name.is_empty() || name.contains('\0') {
            return Err(ShimError::value("expected a point attribute name"));
        }
        if name.starts_with(".baku_inst_") {
            return Err(ShimError::value(
                "point attribute name is reserved for bulk instancing",
            ));
        }
        if name == "position" && ty != MeshAttributeType::FloatVector {
            return Err(ShimError::value(
                "point attribute 'position' must be FLOAT_VECTOR",
            ));
        }
        if name == "radius" && ty != MeshAttributeType::Float {
            return Err(ShimError::value("point attribute 'radius' must be FLOAT"));
        }
        let (pc_old, endian, count) = {
            let (pc_old, endian) = self.pointcloud_old(h)?;
            let pc = self.value(self.handle(Key::id(pc_old))?)?;
            let count = usize::try_from(pc.int("totpoint").max(0))
                .map_err(|_| ShimError::invalid("invalid PointCloud totpoint"))?;
            (pc_old, endian, count)
        };
        let expected = count
            .checked_mul(ty.width())
            .ok_or_else(|| ShimError::range("point attribute buffer too large"))?;
        let got = match values {
            MeshAttributeValues::Floats(values) => {
                if !floats_finite(values) {
                    return Err(ShimError::value("non-finite float in buffer"));
                }
                if name == "radius" && !floats_non_negative(values) {
                    return Err(ShimError::value("point radius must be non-negative"));
                }
                values.len()
            }
            MeshAttributeValues::Ints(values) => values.len(),
            MeshAttributeValues::Bytes(values) => values.len(),
        };
        if got != expected {
            return Err(ShimError::value(format!(
                "expected {expected} values, got {got}"
            )));
        }
        let payload = encode_attribute_prevalidated(ty, values, count, endian)?;
        if count == 0 {
            return Ok(());
        }
        self.writable(h)?;
        let pc_handle = self.handle(Key::id(pc_old))?;
        self.writable(pc_handle)?;
        let name_owned = name.to_owned();
        self.edit(move |e| pointcloud_upsert_attr(e, pc_old, &name_owned, ty, count, payload))
    }

    /// Write an instance cloud's local transforms into a native `PointCloud`
    /// using the packed BAINST01 wire layout, storing its prototype names as bytes.
    pub fn instance_cloud_upload(
        &mut self,
        h: Handle,
        proto_object_name: &str,
        proto_mesh_name: Option<&str>,
        transforms: &[[f32; 12]],
    ) -> Result<()> {
        if proto_object_name.is_empty() || proto_object_name.contains('\0') {
            return Err(ShimError::value("expected a prototype object name"));
        }
        if let Some(name) = proto_mesh_name
            && (name.is_empty() || name.contains('\0'))
        {
            return Err(ShimError::value("expected a prototype mesh name"));
        }
        let count = transforms.len();
        if count > i32::MAX as usize {
            return Err(ShimError::range(
                "instance cloud exceeds Blender instance limit",
            ));
        }
        if !floats_finite(transforms.as_flattened()) {
            return Err(ShimError::value("non-finite instance transform"));
        }
        let (pc_old, endian) = self.pointcloud_old(h)?;
        let mut encoded: Vec<(String, i64, Vec<u8>)> = Vec::new();
        if count > 0 {
            let bytes = count
                .checked_mul(12)
                .ok_or_else(|| ShimError::range("instance cloud too large"))?;
            let mut position = vec![0u8; bytes];
            let mut x_axis = vec![0u8; bytes];
            let mut y_axis = vec![0u8; bytes];
            let mut z_axis = vec![0u8; bytes];
            pack_instance_axis(transforms, [3, 7, 11], endian, &mut position);
            pack_instance_axis(transforms, [0, 4, 8], endian, &mut x_axis);
            pack_instance_axis(transforms, [1, 5, 9], endian, &mut y_axis);
            pack_instance_axis(transforms, [2, 6, 10], endian, &mut z_axis);
            encoded.push((
                "position".to_owned(),
                DT_FLOAT3,
                position,
            ));
            encoded.push((
                ".baku_inst_x".to_owned(),
                DT_FLOAT3,
                x_axis,
            ));
            encoded.push((
                ".baku_inst_y".to_owned(),
                DT_FLOAT3,
                y_axis,
            ));
            encoded.push((
                ".baku_inst_z".to_owned(),
                DT_FLOAT3,
                z_axis,
            ));
        }
        self.transaction(move |engine| {
            engine.pointcloud_replace_attributes(h, count, encoded, Some(0))?;
            let pc_handle = engine.handle(Key::id(pc_old))?;
            engine.idprop_set_bytes(
                pc_handle,
                Self::INSTANCE_PROTO_PROP,
                proto_object_name.as_bytes(),
            )?;
            if let Some(name) = proto_mesh_name {
                engine.idprop_set_bytes(pc_handle, Self::INSTANCE_MESH_PROP, name.as_bytes())?;
            } else if engine
                .idprop_keys(pc_handle)
                .is_ok_and(|keys| keys.iter().any(|key| key == Self::INSTANCE_MESH_PROP))
            {
                engine.idprop_remove(pc_handle, Self::INSTANCE_MESH_PROP)?;
            }
            Ok(())
        })
    }

    /// Whether `h` is a PointCloud (or POINTCLOUD object) carrying the bulk
    /// instance prototype property.
    pub fn is_instance_cloud(&self, h: Handle) -> bool {
        let Ok((pc_old, _)) = self.pointcloud_old(h) else {
            return false;
        };
        let Ok(pc_handle) = self.handle(Key::id(pc_old)) else {
            return false;
        };
        self.idprop_keys(pc_handle)
            .is_ok_and(|keys| keys.iter().any(|key| key == Self::INSTANCE_PROTO_PROP))
    }

    /// Vertex group names on a mesh/object, in group-index order.
    /// Replace all per-vertex group weights on `mesh` (resized to `weights.len()`),
    /// preserving the existing `vertex_group_names` list.
    pub(super) fn replace_mesh_weights(
        &mut self,
        mesh: Handle,
        weights: &[Vec<(u32, f32)>],
    ) -> Result<()> {
        self.replace_mesh_weight_rows(mesh, weights.iter().map(Vec::as_slice))
    }

    pub(super) fn replace_mesh_weight_rows<'a>(
        &mut self, mesh: Handle, weights: impl ExactSizeIterator<Item = &'a [(u32, f32)]>,
    ) -> Result<()> {
        let mesh_old = mesh.old();
        let (cleanup, layer) = {
            let value = self.value(mesh)?;
            let old_verts = value.int("verts_num").max(value.int("totvert")).max(0) as usize;
            dvert_cleanup_and_layer(value, old_verts)?
        };
        let nverts = weights.len();
        self.edit(|e| rebuild_weight_rows(
            e, mesh_old, nverts, weights.enumerate().filter(|(_, row)| !row.is_empty()),
            &cleanup, layer, false,
        ))
    }

    /// Weight rows of the given vertices, empty for unassigned ones.
    pub(super) fn mesh_weight_rows(&self, mesh: Handle, vertices: &[i32]) -> Result<Vec<Vec<(u32, f32)>>> {
        let value = self.value(mesh)?;
        let Some((_, records)) = deform_payload(value)? else {
            return Ok(vec![Vec::new(); vertices.len()]);
        };
        let layout = DeformLayout::new(value.file())?;
        let mut record = vec![0; layout.vert_size];
        vertices.iter().map(|&vertex| {
            let (old, count) = layout.vertex(&records, vertex as usize, &mut record)?;
            if count == 0 {
                return Ok(Vec::new());
            }
            Ok(layout.weights(value, old, count)?.chunks_exact(layout.weight_size)
                .map(|weight| layout.weight(weight)).collect())
        }).collect()
    }

    /// Every block of a mesh's deform layer, the record array and its weights,
    /// sorted by address.
    pub(super) fn mesh_weight_blocks(&self, mesh: Handle) -> Result<Vec<u64>> {
        let value = self.value(mesh)?;
        let Some((layer, records)) = deform_payload(value)? else {
            return Ok(Vec::new());
        };
        let layout = DeformLayout::new(value.file())?;
        let mut blocks = Vec::with_capacity(records.len() / layout.vert_size + 1);
        blocks.push(layer.data_old);
        for chunk in records.chunks_exact(layout.vert_size) {
            let old = draw_ptr(layout.endian, layout.pointer, chunk, layout.dw)?;
            if old != 0 {
                blocks.push(old);
            }
        }
        // Weight rows are usually allocated in vertex order already.
        blocks.sort_unstable();
        Ok(blocks)
    }

    /// Give a copy made without its deform blocks the weights of its vertices.
    pub(super) fn set_copied_mesh_weights(&mut self, mesh: Handle, weights: &[Vec<(u32, f32)>]) -> Result<()> {
        let mesh_old = mesh.old();
        let value = self.value(mesh)?;
        let domain = if value.field("vert_data").is_some() { "vert_data" } else { "vdata" };
        let layer = find_layer(value, domain, CD_MDEFORMVERT, None)?;
        self.edit(|e| rebuild_weights(e, mesh_old, weights, &[], layer))
    }

    /// Renumber vertex weights after a local topology edit: retained records keep
    /// their weight blocks, `replaced` rows get new ones and `appended` vertices follow.
    /// `removed` is sorted; it and `replaced` number vertices as before the edit.
    pub(super) fn splice_mesh_weights(
        &mut self, mesh: Handle, removed: &[i32], replaced: &[(usize, Vec<(u32, f32)>)],
        appended: &[Vec<(u32, f32)>],
    ) -> Result<()> {
        if removed.is_empty() && replaced.is_empty() && appended.is_empty() {
            return Ok(());
        }
        let mesh_old = mesh.old();
        let value = self.value(mesh)?;
        let Some((layer, mut records)) = deform_payload(value)? else {
            return Ok(());
        };
        let layout = DeformLayout::new(value.file())?;
        let size = layout.vert_size;
        let mut record = vec![0; size];
        let mut cleanup = vec![layer.data_old];
        for vertex in removed.iter().map(|&v| v as usize).chain(replaced.iter().map(|&(v, _)| v)) {
            layout.vertex(&records, vertex, &mut record)?;
            let old = draw_ptr(layout.endian, layout.pointer, &record, layout.dw)?;
            if old != 0 {
                cleanup.push(old);
            }
        }
        self.edit(|e| {
            let first = e.next_address();
            let mut blocks = Vec::new();
            let mut write = |row: &mut [u8], weights: &[(u32, f32)]| -> Result<()> {
                if weights.is_empty() {
                    return layout.write_vertex(row, 0, 0);
                }
                layout.write_vertex(row, first + blocks.len() as u64 * 8, weights.len())?;
                blocks.push((weights.len(), layout.encode(weights)?));
                Ok(())
            };
            for (vertex, weights) in replaced {
                layout.vertex(&records, *vertex, &mut record)?;
                write(&mut record, weights)?;
                records.write_at(vertex * size, &record)
                    .ok_or_else(|| ShimError::value("truncated vertex weights"))?;
            }
            let mut tail = vec![0; appended.len() * size];
            for (row, weights) in tail.chunks_exact_mut(size).zip(appended) {
                write(row, weights)?;
            }
            e.append_data_batch(mesh_old, layout.weight_sdna, blocks.into_iter())?;
            let old_count = records.len() / size;
            let count = old_count - removed.len() + appended.len();
            let mut vertices = records.clone();
            if !removed.is_empty() || vertices.append_padded(&tail).is_none() {
                let mut bytes = Vec::with_capacity(count * size);
                let mut start = 0;
                for end in removed.iter().map(|&i| i as usize).chain([old_count]) {
                    let kept = records.slice(start * size..end * size)
                        .ok_or_else(|| ShimError::value("truncated vertex weights"))?;
                    for chunk in kept.chunks() {
                        bytes.extend_from_slice(chunk);
                    }
                    start = end + 1;
                }
                bytes.extend_from_slice(&tail);
                vertices = bytes.into();
            }
            let dvert = if count == 0 { 0 } else {
                e.add_shared_data(mesh_old, layout.vert_sdna, count, vertices)?.old
            };
            set_deform_layer(e, mesh_old, dvert, &cleanup, Some(layer))
        })
    }

    pub fn mesh_vertex_group_names(&self, h: Handle) -> Result<Vec<String>> {
        let (mesh, object) = self.mesh_and_object(h)?;
        Ok(group_names(mesh, object).0)
    }

    /// One weight per vertex for `group`, 0 where unassigned.
    pub fn vertex_group_weights(
        &self,
        h: Handle,
        group: &str,
        vertices: usize,
    ) -> Result<Vec<f32>> {
        let (mesh, object) = self.mesh_and_object(h)?;
        let counts = mesh_counts(mesh)?;
        read_group_weights(mesh, object, group, vertices, counts.verts)
    }

    /// Read the weight of a single vertex without expanding the mesh.
    pub fn mesh_vertex_group_weight(&self, h: Handle, group: usize, vertex: usize) -> Result<f32> {
        let (mesh, _) = self.mesh_and_object(h)?;
        check_mesh_row(vertex, mesh_counts(mesh)?.verts)?;
        let Some((_, payload)) = deform_payload(mesh)? else {
            return Ok(0.0);
        };
        let layout = DeformLayout::new(mesh.file())?;
        let mut record = vec![0; layout.vert_size];
        layout.read_group(mesh, &payload, vertex, group, &mut record)
    }

    /// All vertices' weights for one group.
    pub fn mesh_vertex_group_weights(&self, h: Handle, group: &str) -> Result<Vec<f32>> {
        let (mesh, object) = self.mesh_and_object(h)?;
        let counts = mesh_counts(mesh)?;
        read_group_weights(mesh, object, group, counts.verts, counts.verts)
    }

    /// Commit the groups and weight rows from armature skinning in one edit.
    pub(super) fn commit_armature_weights(
        &mut self, object: Handle, new_groups: &[String], weights: Option<&[Vec<(u32, f32)>]>,
    ) -> Result<()> {
        if new_groups.is_empty() && weights.is_none() { return Ok(()); }
        let (mesh, ob) = self.mesh_and_object(object)?;
        let mesh_old = mesh.old();
        let (names, placement, _) = group_names(mesh, ob);
        let (owner, list, active) = match placement {
            Placement::MeshNames => (mesh_old, "vertex_group_names", "vertex_group_active_index"),
            Placement::MeshDefbase => (mesh_old, "defbase", "vertex_group_active_index"),
            Placement::ObjectDefbase => (object.old(), "defbase", "actdef"),
        };
        let active_index = (names.len() + new_groups.len()) as i64;
        let nverts = mesh_counts(mesh)?.verts;
        let weight_data = weights.map(|rows| dvert_cleanup_and_layer(mesh, nverts).map(|data| (rows, data))).transpose()?;
        self.writable(object)?;
        self.writable(self.handle(Key::id(mesh_old))?)?;
        self.edit(|e| {
            for name in new_groups { add_group(e, owner, list, name)?; }
            if !new_groups.is_empty() && e.value(Key::id(owner))?.field(active).is_some() {
                e.int(Key::id(owner), active, active_index)?;
            }
            if let Some((rows, (cleanup, layer))) = weight_data {
                rebuild_weights(e, mesh_old, rows, &cleanup, layer)?;
            }
            Ok(())
        })
    }

    /// Assign weights for multiple vertex groups in ONE `Edit` pass (replace mode).
    /// Used by skinned asset importers to bind dozens of bones without O(B * V) rewrites.
    pub fn vertex_groups_assign_batch(
        &mut self,
        h: Handle,
        groups: &[(String, Vec<i32>, Vec<f32>)],
    ) -> Result<()> {
        if groups.is_empty() {
            return Ok(());
        }
        let mesh_old;
        let nverts;
        let placement;
        let object_old;
        let mut new_groups: Vec<String> = Vec::new();
        let mut all_weights;
        let cleanup;
        let layer;
        {
            let (mesh, object) = self.mesh_and_object(h)?;
            mesh_old = mesh.old();
            let counts = mesh_counts(mesh)?;
            nverts = counts.verts;
            let (mut names, placement_local, object_old_local) = group_names(mesh, object);
            if matches!(placement_local, Placement::ObjectDefbase) && object_old_local.is_none() {
                return Err(ShimError::invalid(
                    "object vertex group list requires an object handle",
                ));
            }
            placement = placement_local;
            object_old = object_old_local;
            let extracted = extracted_mesh(mesh)?;
            all_weights = extracted.weights.to_rows();
            if all_weights.len() < nverts {
                all_weights.resize_with(nverts, Vec::new);
            } else if all_weights.len() > nverts {
                all_weights.truncate(nverts);
            }
            for (group, indices, weights) in groups {
                if group.is_empty() || group.len() > 63 || group.contains('\0') {
                    return Err(ShimError::value(
                        "expected a vertex group name of 1..63 bytes without NUL",
                    ));
                }
                if indices.len() != weights.len() {
                    return Err(ShimError::value("weights must match indices"));
                }
                let gidx = match names.iter().position(|n| n == group) {
                    Some(i) => i,
                    None => {
                        let i = names.len();
                        names.push(group.clone());
                        new_groups.push(group.clone());
                        i
                    }
                };
                let gidx =
                    u32::try_from(gidx).map_err(|_| ShimError::range("too many vertex groups"))?;
                for (&index, &weight) in indices.iter().zip(weights.iter()) {
                    if !weight.is_finite() || !(0.0..=1.0).contains(&weight) {
                        return Err(ShimError::range(
                            "vertex weights must be finite and in [0, 1]",
                        ));
                    }
                    let Ok(vi) = usize::try_from(index) else {
                        return Err(ShimError::range(format!(
                            "vertex index {index} out of range 0..{nverts}"
                        )));
                    };
                    if vi >= nverts {
                        return Err(ShimError::range(format!(
                            "vertex index {index} out of range 0..{nverts}"
                        )));
                    }
                    set_weight(&mut all_weights[vi], gidx, weight);
                }
            }
            let (cleanup_local, layer_local) = dvert_cleanup_and_layer(mesh, nverts)?;
            cleanup = cleanup_local;
            layer = layer_local;
        }
        self.writable(h)?;
        let mesh_handle = self.handle(Key::id(mesh_old))?;
        self.writable(mesh_handle)?;
        self.edit(|e| {
            for group in &new_groups {
                match placement {
                    Placement::MeshNames => {
                        add_group(e, mesh_old, "vertex_group_names", group)?;
                    }
                    Placement::MeshDefbase => {
                        add_group(e, mesh_old, "defbase", group)?;
                    }
                    Placement::ObjectDefbase => {
                        let owner = object_old.ok_or_else(|| {
                            ShimError::invalid("missing object for defbase group")
                        })?;
                        add_group(e, owner, "defbase", group)?;
                    }
                }
            }
            rebuild_weights(e, mesh_old, &all_weights, &cleanup, layer)?;
            Ok(())
        })?;
        Ok(())
    }

    pub fn vertex_group_assign(
        &mut self,
        h: Handle,
        group: &str,
        indices: &[i32],
        weights: &[f32],
        mode: i32,
    ) -> Result<i32> {
        if group.is_empty() || group.len() > 63 || group.contains('\0') {
            return Err(ShimError::value(
                "expected a vertex group name of 1..63 bytes without NUL",
            ));
        }
        if !matches!(mode, 0..=2) {
            return Err(ShimError::value(
                "mode must be 0 (replace), 1 (add) or 2 (subtract)",
            ));
        }
        if weights
            .iter()
            .any(|w| !w.is_finite() || *w < 0.0 || *w > 1.0)
        {
            return Err(ShimError::range(
                "vertex weights must be finite and in [0, 1]",
            ));
        }
        let (mesh, object) = self.mesh_and_object(h)?;
        let mesh_old = mesh.old();
        let nverts = mesh_counts(mesh)?.verts;
        let uniform = mode == 0 && nverts != 0 && indices.len() == nverts
            && weights.len() == 1 && weights[0] > 0.0
            && indices.iter().enumerate().all(|(i, &vertex)| i32::try_from(i) == Ok(vertex));
        let build_updates = || -> Result<Vec<(usize, f32)>> {
            if indices.is_empty() {
                if weights.len() != nverts {
                    return Err(ShimError::value(format!(
                        "expected {nverts} weights (one per vertex), got {}", weights.len()
                    )));
                }
                return Ok(weights.iter().copied().enumerate().collect());
            }
            if weights.is_empty() || (weights.len() != 1 && weights.len() != indices.len()) {
                return Err(ShimError::value("weights must match indices, or be one scalar weight"));
            }
            let mut updates = Vec::with_capacity(indices.len());
            for (j, &index) in indices.iter().enumerate() {
                if index < 0 || index as usize >= nverts {
                    return Err(ShimError::range(format!("vertex index {index} out of range 0..{nverts}")));
                }
                updates.push((index as usize, if weights.len() == 1 { weights[0] } else { weights[j] }));
            }
            if !updates.is_sorted_by_key(|&(index, _)| index) {
                updates.sort_by_key(|&(index, _)| index);
            }
            Ok(updates)
        };
        let updates = (!uniform).then(&build_updates).transpose()?;
        let (names, placement, object_old) = group_names(mesh, object);
        let group_index = names.iter().position(|name| name == group).unwrap_or(names.len());
        let gidx = u32::try_from(group_index).map_err(|_| ShimError::range("too many vertex groups"))?;
        let source = deform_payload(mesh)?;
        let (cleanup, layer) = if source.is_none() {
            dvert_cleanup_and_layer(mesh, nverts)?
        } else {
            (Vec::new(), None)
        };
        self.writable(h)?;
        self.writable(self.handle(Key::id(mesh_old))?)?;
        self.check_driven(h, &format!("vertex_groups.{group}.weights"))?;
        self.edit(|e| {
            if group_index == names.len() {
                match placement {
                    Placement::MeshNames => add_group(e, mesh_old, "vertex_group_names", group)?,
                    Placement::MeshDefbase => add_group(e, mesh_old, "defbase", group)?,
                    Placement::ObjectDefbase => {
                        let owner = object_old.ok_or_else(|| ShimError::invalid("missing object for defbase group"))?;
                        add_group(e, owner, "defbase", group)?;
                    }
                }
            }
            e.note_mesh_row(mesh_old, MeshEditKind::Weights, 0..nverts);
            if let Some((existing, vertices)) = source {
                if uniform && replace_full_weight_run(e, mesh_old, &vertices, nverts, gidx, weights[0])? {
                    return Ok(nverts as i32);
                }
                let updates = match updates {
                    Some(updates) => updates,
                    None => build_updates()?,
                };
                return patch_weight_rows(e, mesh_old, existing, vertices, gidx, &updates, mode);
            }
            let Some(updates) = updates else {
                create_full_weight_run(e, mesh_old, nverts, gidx, weights[0], &cleanup, layer)?;
                return Ok(nverts as i32);
            };
            let rows: Vec<_> = updates.chunk_by(|a, b| a.0 == b.0).filter_map(|rows| {
                let value = weight_after(0.0, rows, mode);
                (value > 0.0).then_some((rows[0].0, (gidx, value)))
            }).collect();
            rebuild_weight_rows(e, mesh_old, nverts,
                rows.iter().map(|(i, entry)| (*i, std::slice::from_ref(entry))),
                &cleanup, layer, rows.len() < nverts.div_ceil(64))?;
            Ok(rows.len() as i32)
        })
    }
}
fn set_weight(entries: &mut Vec<(u32, f32)>, group: u32, value: f32) {
    if let Some(position) = entries.iter().position(|(nr, _)| *nr == group) {
        if value > 0.0 {
            entries[position].1 = value;
        } else {
            entries.remove(position);
        }
    } else if value > 0.0 {
        entries.push((group, value));
    }
}

impl NativeEngine {
    fn mesh_and_object(&self, h: Handle) -> Result<(Value<'_>, Option<Value<'_>>)> {
        let value = self.value(h)?;
        match value.ty() {
            "Mesh" => Ok((value, None)),
            "Object" => {
                let mesh = value
                    .follow("data")
                    .filter(|mesh| mesh.ty() == "Mesh")
                    .ok_or_else(|| ShimError::invalid("object has no mesh data"))?;
                Ok((mesh, Some(value)))
            }
            ty => Err(ShimError::invalid(format!(
                "expected a Mesh or Object handle, got {ty}"
            ))),
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::dom::{Kind, ResetSpec};

    fn cube() -> Result<NativeEngine> {
        let bytes = ResetSpec {
            factory: true,
            ..Default::default()
        }
        .encode()?;
        NativeEngine::from_bytes(&bytes)
    }

    #[test]
    fn cube_geometry_collections_round_trip() -> Result<()> {
        let mut engine = cube()?;
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        assert_eq!(
            engine.foreach_get_floats(mesh, "vertices", "co", 3)?.len(),
            24
        );
        let co = engine.foreach_get_floats(mesh, "vertices", "co", 3)?;
        assert_eq!(&co[..3], &[-1.0_f32, -1.0, -1.0][..]);
        let normals = engine.foreach_get_floats(mesh, "vertices", "normal", 3)?;
        assert_eq!(normals.len(), 24);
        for n in normals.as_chunks::<3>().0 {
            let length = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            assert!((length - 1.0).abs() < 1e-5);
        }
        let corners = engine.foreach_get_ints(mesh, "loops", "vertex_index", 1)?;
        assert_eq!(&corners[..4], &[0, 2, 3, 1]);
        let sizes = engine.foreach_get_ints(mesh, "polygons", "loop_total", 1)?;
        assert_eq!(sizes, vec![4, 4, 4, 4, 4, 4]);
        let starts = engine.foreach_get_ints(mesh, "polygons", "loop_start", 1)?;
        assert_eq!(starts, vec![0, 4, 8, 12, 16, 20]);
        let uv = engine.foreach_get_floats(mesh, "uv_layers", "vector", 2)?;
        assert_eq!(uv.len(), 48);
        assert_eq!(&uv[..2], &[0.0_f32, 0.0][..]);

        let shifted: Vec<f32> = co.iter().map(|v| *v + 1.0).collect();
        engine.foreach_set_floats(mesh, "vertices", "co", &shifted)?;
        assert_eq!(
            engine.foreach_get_floats(mesh, "vertices", "co", 3)?,
            shifted
        );
        let shifted_uv: Vec<f32> = uv.iter().map(|v| *v + 0.25).collect();
        engine.foreach_set_floats(mesh, "uv_layers", "vector", &shifted_uv)?;
        assert_eq!(
            engine.foreach_get_floats(mesh, "uv_layers", "vector", 2)?,
            shifted_uv
        );
        engine.foreach_set_ints(mesh, "loops", "vertex_index", &corners)?;
        assert_eq!(
            engine.foreach_get_ints(mesh, "loops", "vertex_index", 1)?,
            corners
        );
        let material = vec![0, 1, 0, 1, 0, 1];
        engine.foreach_set_ints(mesh, "polygons", "material_index", &material)?;
        assert_eq!(
            engine.foreach_get_ints(mesh, "polygons", "material_index", 1)?,
            material
        );
        let normals = [0.0, 0.0, 1.0].repeat(8);
        engine.foreach_set_floats(mesh, "vertices", "normal", &normals)?;
        assert_eq!(
            engine.foreach_get_floats(mesh, "vertices", "normal", 3)?,
            normals
        );
        let saved = engine.exact_save().to_vec();
        let reopened = NativeEngine::from_bytes(&saved)?;
        let reopened_mesh = reopened.find(Kind::Mesh, "Cube")?;
        assert_eq!(
            reopened.foreach_get_floats(reopened_mesh, "vertices", "co", 3)?,
            shifted
        );
        assert_eq!(
            reopened.foreach_get_floats(reopened_mesh, "uv_layers", "vector", 2)?,
            shifted_uv
        );
        assert_eq!(
            reopened.foreach_get_floats(reopened_mesh, "vertices", "normal", 3)?,
            normals
        );
        assert!(
            engine
                .foreach_set_ints(mesh, "polygons", "loop_total", &sizes)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn vertices_group_weights_assign_and_round_trip() -> Result<()> {
        let mut engine = cube()?;
        let object = engine.find(Kind::Object, "Cube")?;
        let dense: Vec<f32> = (1..=8).map(|i| i as f32 / 8.0).collect();
        assert_eq!(
            engine.vertex_group_assign(object, "dense", &[], &dense, 0)?,
            8
        );
        let got = engine.vertex_group_weights(object, "dense", 8)?;
        for (a, b) in got.iter().zip(&dense) {
            assert!((a - b).abs() < 1e-7);
        }
        assert_eq!(
            engine.vertex_group_assign(object, "sparse", &[1, 3], &[0.75], 0)?,
            2
        );
        assert_eq!(
            engine.vertex_group_weights(object, "sparse", 8)?,
            vec![0.0, 0.75, 0.0, 0.75, 0.0, 0.0, 0.0, 0.0]
        );
        assert_eq!(
            engine.vertex_group_assign(object, "dense", &[], &[0.25; 8], 1)?,
            8
        );
        let added = engine.vertex_group_weights(object, "dense", 8)?;
        for (i, value) in added.iter().enumerate() {
            let expected = (dense[i] + 0.25).min(1.0);
            assert!(
                (value - expected).abs() < 1e-7,
                "{i}: {value} != {expected}"
            );
        }
        assert_eq!(
            engine.vertex_group_assign(object, "dense", &[0], &[0.0], 0)?,
            0
        );
        let after = engine.vertex_group_weights(object, "dense", 8)?;
        assert_eq!(after[0], 0.0);
        assert_eq!(after[1], added[1]);
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        assert_eq!(
            engine.mesh_vertex_group_names(mesh)?,
            vec!["dense".to_string(), "sparse".to_string()]
        );
        let dense_again = engine.foreach_get_floats(object, "vertex_groups.dense", "weights", 1)?;
        assert_eq!(dense_again, after);
        let sparse_again = engine.foreach_get_floats(mesh, "vertex_groups.sparse", "weights", 1)?;
        assert_eq!(sparse_again, vec![0.0, 0.75, 0.0, 0.75, 0.0, 0.0, 0.0, 0.0]);
        engine.foreach_set_floats(object, "vertex_groups.dense", "weights", &dense)?;
        assert_eq!(engine.vertex_group_weights(mesh, "dense", 8)?, dense);
        let saved = engine.exact_save().to_vec();
        let reopened = NativeEngine::from_bytes(&saved)?;
        let reopened_obj = reopened.find(Kind::Object, "Cube")?;
        assert_eq!(
            reopened.mesh_vertex_group_names(reopened_obj)?,
            vec!["dense".to_string(), "sparse".to_string()]
        );
        assert_eq!(
            reopened.vertex_group_weights(reopened_obj, "dense", 8)?,
            dense
        );
        assert!(
            reopened
                .vertex_group_weights(reopened_obj, "missing", 8)
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn created_uv_attribute_owns_distinct_name_blocks() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        engine.mesh_upload(
            "Tri",
            &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
            &[0, 1, 2],
            &[3],
            true,
        )?;
        let object = engine.find(Kind::Object, "Tri")?;
        engine.foreach_set_floats(object, "uv_layers", "vector", &[0., 0., 1., 0., 0., 1.])?;
        let mesh = engine.find(Kind::Mesh, "Tri")?;
        let value = engine.value(mesh)?;
        let attr = value
            .array("attribute_storage.dna_attributes")
            .find(|attr| attr.string("name") == "UVMap")
            .ok_or_else(|| ShimError::missing("UVMap"))?;
        let name = attr.ptr("name");
        let active = value.ptr("active_uv_map_attribute");
        let default = value.ptr("default_uv_map_attribute");
        assert_ne!(active, 0);
        assert_ne!(default, 0);
        assert_ne!(name, active);
        assert_ne!(name, default);
        assert_ne!(active, default);
        Ok(())
    }

    #[test]
    fn vertex_weights_live_in_vdata_layer() -> Result<()> {
        let mut engine = cube()?;
        let object = engine.find(Kind::Object, "Cube")?;
        engine.vertex_group_assign(object, "Bone", &[], &[0.5_f32; 8], 0)?;
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        let value = engine.value(mesh)?;
        assert!(value.field("attribute_storage").is_some());
        assert_eq!(value.ptr("dvert"), 0);
        assert_eq!(value.int("vdata.totlayer"), 1);
        let layer = value
            .array("vdata.layers")
            .next()
            .ok_or_else(|| ShimError::missing("CustomData layer"))?;
        assert_eq!(layer.int("type"), CD_MDEFORMVERT);
        assert_ne!(layer.ptr("data"), 0);
        assert_eq!(layer.ptr("sharing_info"), 0);
        engine.vertex_group_assign(object, "Bone", &[], &[0.25_f32; 8], 0)?;
        let value = engine.value(mesh)?;
        assert_eq!(value.ptr("dvert"), 0);
        assert_eq!(value.int("vdata.totlayer"), 1);
        let layer = value
            .array("vdata.layers")
            .next()
            .ok_or_else(|| ShimError::missing("CustomData layer"))?;
        assert_ne!(layer.ptr("data"), 0);
        assert_eq!(layer.ptr("sharing_info"), 0);
        assert_eq!(
            engine.vertex_group_weights(object, "Bone", 8)?,
            vec![0.25; 8]
        );
        Ok(())
    }

    fn geometry_blend() -> Result<NativeEngine> {
        NativeEngine::from_bytes(include_bytes!("../../../ba-blend/tests/geometry.blend"))
    }

    #[test]
    fn single_value_attributes_read_by_domain_count() -> Result<()> {
        let engine = geometry_blend()?;
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        let smooth = engine.foreach_get_ints(mesh, "polygons", "use_smooth", 1)?;
        assert_eq!(smooth.len(), 6);
        let sharp = engine.foreach_get_ints(mesh, "attributes", "sharp_face", 1)?;
        assert_eq!(sharp.len(), 6);
        for &value in &sharp {
            assert_eq!(value, sharp[0]);
        }
        for (i, &s) in smooth.iter().enumerate() {
            assert_eq!(s, i32::from(sharp[i] == 0));
        }
        Ok(())
    }

    #[test]
    fn single_value_attribute_promotes_on_non_uniform_write() -> Result<()> {
        let mut engine = geometry_blend()?;
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        let old = engine.value(mesh)?;
        let attr = old
            .array("attribute_storage.dna_attributes")
            .find(|attr| attr.string("name") == "sharp_face")
            .ok_or_else(|| ShimError::missing("sharp_face"))?;
        assert_eq!(attr.int("storage_type"), 1);
        let old_storage = attr.ptr("data");
        let old_values = attr
            .follow("data")
            .map(|single| single.ptr("data"))
            .unwrap_or(0);
        assert_ne!(old_values, 0);
        let values = [1, 1, 1, 0, 0, 0];
        engine.foreach_set_ints(mesh, "polygons", "use_smooth", &values)?;
        assert_eq!(
            engine.foreach_get_ints(mesh, "polygons", "use_smooth", 1)?,
            values
        );
        assert_eq!(
            engine.foreach_get_ints(mesh, "attributes", "sharp_face", 1)?,
            vec![0, 0, 0, 1, 1, 1]
        );
        let stored = engine.value(mesh)?;
        let attr = stored
            .array("attribute_storage.dna_attributes")
            .find(|attr| attr.string("name") == "sharp_face")
            .ok_or_else(|| ShimError::missing("sharp_face"))?;
        assert_eq!(attr.int("storage_type"), 0);
        let array = attr
            .follow("data")
            .ok_or_else(|| ShimError::missing("AttributeArray"))?;
        assert_eq!(array.ty(), "AttributeArray");
        assert_eq!(array.int("size"), 6);
        assert_eq!(array.int("is_single"), 0);
        assert_eq!(array.ptr("sharing_info"), 0);
        assert!(stored.block(old_storage).is_none());
        assert!(stored.block(old_values).is_none());
        let saved = engine.exact_save().to_vec();
        let reopened = NativeEngine::from_bytes(&saved)?;
        let reopened_mesh = reopened.find(Kind::Mesh, "Cube")?;
        assert_eq!(
            reopened.foreach_get_ints(reopened_mesh, "polygons", "use_smooth", 1)?,
            values
        );
        Ok(())
    }

    fn triangle() -> Result<(NativeEngine, Handle)> {
        let mut engine = NativeEngine::new()?;
        engine.mesh_upload(
            "Tri",
            &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
            &[0, 1, 2],
            &[3],
            true,
        )?;
        let mesh = engine.find(Kind::Mesh, "Tri")?;
        Ok((engine, mesh))
    }

    fn attribute_names(engine: &NativeEngine, mesh: Handle) -> Result<Vec<String>> {
        let value = engine.value(mesh)?;
        let count = value.int("attribute_storage.dna_attributes_num") as usize;
        Ok(value
            .array("attribute_storage.dna_attributes")
            .take(count)
            .map(|attr| attr.string("name").to_string())
            .collect())
    }

    #[test]
    fn dense_vertex_group_run_is_independent_of_a_checkpoint() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        let indices = [0, 1, 2];
        engine.vertex_group_assign(mesh, "Weights", &indices, &[0.25], 0)?;
        let checkpoint = engine.checkpoint();
        engine.vertex_group_assign(mesh, "Weights", &indices, &[0.5], 0)?;
        assert!(engine.authored_changed_since(&checkpoint));
        engine.vertex_group_assign(mesh, "Weights", &[1], &[0.75], 0)?;
        let updated = engine.exact_save();
        for (snapshot, expected) in [(checkpoint.exact_save(), [0.25, 0.25]), (updated, [0.5, 0.75])] {
            let reopened = NativeEngine::from_bytes(snapshot)?;
            let mesh = reopened.find(Kind::Mesh, "Tri")?;
            assert_eq!([
                reopened.mesh_vertex_group_weight(mesh, 0, 0)?,
                reopened.mesh_vertex_group_weight(mesh, 0, 1)?,
            ], expected);
        }
        Ok(())
    }

    #[test]
    fn sparse_vertex_group_pages_survive_save_and_reopen() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let mut positions = vec![0.; 4098 * 3];
        positions[3] = 1.;
        positions[7] = 1.;
        engine.mesh_upload("Sparse", &positions, &[0, 1, 2], &[3], true)?;
        let mesh = engine.find(Kind::Mesh, "Sparse")?;
        engine.vertex_group_assign(mesh, "Weight", &[4096, 8, 4096], &[0.25], 1)?;
        assert_eq!(engine.mesh_vertex_group_weight(mesh, 0, 4096)?, 0.5);
        assert_eq!(engine.mesh_vertex_group_weight(mesh, 0, 4097)?, 0.0);
        engine.vertex_group_assign(mesh, "Weight", &[8], &[0.0], 0)?;
        let bytes = engine.exact_save().to_vec();
        let reopened = NativeEngine::from_bytes(&bytes)?;
        let mesh = reopened.find(Kind::Mesh, "Sparse")?;
        assert_eq!(reopened.mesh_vertex_group_weight(mesh, 0, 4096)?, 0.5);
        assert_eq!(reopened.mesh_vertex_group_weight(mesh, 0, 8)?, 0.0);
        Ok(())
    }

    #[test]
    fn copied_mesh_rows_remain_independent_after_save() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        engine.mesh_attribute_set(mesh, "UV", MeshAttributeDomain::Corner, MeshAttributeType::Float2,
            MeshAttributeValues::Floats(&[0.0, 0.5, 0.25, 0.75, 1.0, 0.5]))?;
        let clone = engine.copy_id(mesh)?;
        let clone_name = engine.value(clone)?.id_name().to_owned();
        engine.mesh_set_float_row(clone, "uv_layers.UV", "uv", 1, &[0.125, 0.375])?;
        engine.mesh_set_float_row(mesh, "uv_layers.UV", "uv", 2, &[0.625, 0.875])?;
        let mut out = [0.0; 2];
        engine.mesh_float_row(mesh, "uv_layers.UV", "uv", 1, &mut out)?;
        assert_eq!(out, [0.25, 0.75]);
        engine.mesh_float_row(clone, "uv_layers.UV", "uv", 2, &mut out)?;
        assert_eq!(out, [1.0, 0.5]);
        let bytes = engine.exact_save().to_vec();
        let reopened = NativeEngine::from_bytes(&bytes)?;
        let clone = reopened.find(Kind::Mesh, &clone_name)?;
        assert_eq!(reopened.foreach_get_floats(clone, "uv_layers.UV", "uv", 2)?,
            [0.0, 0.5, 0.125, 0.375, 1.0, 0.5]);
        Ok(())
    }

    #[test]
    fn a_color_attribute_is_created_and_becomes_active() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        let before = attribute_names(&engine, mesh)?;
        let red = [1., 0., 0., 1., 0., 1., 0., 0.5, 0., 0., 1., 0.25];
        engine.mesh_attribute_set(
            mesh,
            "Color",
            MeshAttributeDomain::Point,
            MeshAttributeType::FloatColor,
            MeshAttributeValues::Floats(&red),
        )?;
        let corner = [0.25_f32; 12];
        engine.mesh_attribute_set(
            mesh,
            "Paint",
            MeshAttributeDomain::Corner,
            MeshAttributeType::FloatColor,
            MeshAttributeValues::Floats(&corner),
        )?;
        let names = attribute_names(&engine, mesh)?;
        assert_eq!(names.len(), before.len() + 2);
        assert_eq!(names[..before.len()], before[..]);
        assert_eq!(names[before.len()..], ["Color", "Paint"]);
        for engine in [&engine, &NativeEngine::from_bytes(engine.exact_save())?] {
            let mesh = engine.find(Kind::Mesh, "Tri")?;
            assert_eq!(
                engine.foreach_get_floats(mesh, "color_attributes", "Color", 4)?,
                red
            );
            assert_eq!(
                engine.foreach_get_floats(mesh, "attributes", "Paint.color", 4)?,
                corner
            );
            let value = engine.value(mesh)?;
            assert_eq!(value.string("active_color_attribute"), "Color");
            assert_eq!(value.string("default_color_attribute"), "Color");
            let active = value.ptr("active_color_attribute");
            let default = value.ptr("default_color_attribute");
            let name = value
                .array("attribute_storage.dna_attributes")
                .find(|attr| attr.string("name") == "Color")
                .map(|attr| attr.ptr("name"));
            assert_ne!(active, default);
            assert_ne!(Some(active), name);
            assert_ne!(Some(default), name);
            // The geometry reads as before.
            assert_eq!(engine.mesh_read(mesh)?.positions.len(), 3);
        }
        Ok(())
    }

    #[test]
    fn generic_attributes_store_each_domain_and_type() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        use MeshAttributeDomain::{Corner, Edge, Face, Point};
        use MeshAttributeType as Type;
        let floats: [f32; 12] = [0.5, 1., 1.5, 2., 2.5, 3., 3.5, 4., 4.5, 5., 5.5, 6.];
        for (name, domain, ty, count) in [
            ("weight", Point, Type::Float, 3),
            ("flow", Point, Type::Float2, 3),
            ("dir", Corner, Type::FloatVector, 3),
            ("tint", Face, Type::FloatColor, 1),
            ("spin", Point, Type::Quaternion, 3),
            ("crease", Edge, Type::Float, 3),
        ] {
            let values = &floats[..count * ty.width()];
            engine.mesh_attribute_set(
                mesh,
                name,
                domain,
                ty,
                MeshAttributeValues::Floats(values),
            )?;
            assert_eq!(
                engine.foreach_get_floats(mesh, "attributes", name, ty.width())?,
                values,
                "{name}"
            );
        }
        for (name, domain, ty, values, stored) in [
            ("region", Point, Type::Int, [7, -2, 9], [7, -2, 9]),
            ("corner_id", Corner, Type::Int, [1, 2, 3], [1, 2, 3]),
            ("picked", Point, Type::Bool, [0, 5, -1], [0, 1, 1]),
        ] {
            engine.mesh_attribute_set(
                mesh,
                name,
                domain,
                ty,
                MeshAttributeValues::Ints(&values),
            )?;
            assert_eq!(
                engine.foreach_get_ints(mesh, "attributes", name, 1)?,
                stored,
                "{name}"
            );
        }
        engine.mesh_attribute_set(
            mesh,
            "face_id",
            Face,
            Type::Int,
            MeshAttributeValues::Ints(&[42]),
        )?;
        assert_eq!(
            engine.foreach_get_ints(mesh, "attributes", "face_id", 1)?,
            [42]
        );
        // A face colour is no colour attribute, and a FLOAT2 on points is no UV map.
        let value = engine.value(mesh)?;
        assert_eq!(value.ptr("active_color_attribute"), 0);
        assert_eq!(value.ptr("default_color_attribute"), 0);
        assert_eq!(value.ptr("active_uv_map_attribute"), 0);
        engine.mesh_attribute_set(
            mesh,
            "Atlas",
            Corner,
            Type::Float2,
            MeshAttributeValues::Floats(&floats[..6]),
        )?;
        let value = engine.value(mesh)?;
        assert_eq!(value.string("active_uv_map_attribute"), "Atlas");
        assert_eq!(value.string("default_uv_map_attribute"), "Atlas");
        assert_eq!(
            engine.foreach_get_floats(mesh, "uv_layers", "Atlas.uv", 2)?,
            floats[..6]
        );
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let mesh = reopened.find(Kind::Mesh, "Tri")?;
        assert_eq!(
            reopened.foreach_get_floats(mesh, "attributes", "spin", 4)?,
            floats
        );
        assert_eq!(
            reopened.foreach_get_ints(mesh, "attributes", "region", 1)?,
            [7, -2, 9]
        );
        Ok(())
    }

    #[test]
    fn byte_colors_store_srgb_bytes() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        let bytes = [255, 0, 128, 255, 0, 255, 0, 128, 10, 20, 30, 0];
        engine.mesh_attribute_set(
            mesh,
            "Col",
            MeshAttributeDomain::Point,
            MeshAttributeType::ByteColor,
            MeshAttributeValues::Bytes(&bytes),
        )?;
        let stored = |engine: &NativeEngine| -> Result<Vec<u8>> {
            let value = engine.value(mesh)?;
            let attr = value
                .array("attribute_storage.dna_attributes")
                .find(|attr| attr.string("name") == "Col")
                .ok_or_else(|| ShimError::missing("Col"))?;
            assert_eq!(attr.int("data_type"), DT_BYTE_COLOR);
            let info = collect_attrs(value, &mesh_counts(value)?)?
                .into_iter()
                .find(|info| info.name == "Col")
                .ok_or_else(|| ShimError::missing("Col"))?;
            Ok(local_payload(value, info.values_old)?[..12].to_vec())
        };
        assert_eq!(stored(&engine)?, bytes);
        assert_eq!(engine.value(mesh)?.string("active_color_attribute"), "Col");
        let linear = engine.foreach_get_floats(mesh, "attributes", "Col", 4)?;
        assert_eq!(linear[..2], [1.0, 0.0]);
        assert!((linear[2] - 0.2158605).abs() < 1e-5, "{}", linear[2]);
        assert!((linear[7] - 128.0 / 255.0).abs() < 1e-6);
        // Linear floats land on the same bytes.
        engine.mesh_attribute_set(
            mesh,
            "Col",
            MeshAttributeDomain::Point,
            MeshAttributeType::ByteColor,
            MeshAttributeValues::Floats(&linear),
        )?;
        assert_eq!(stored(&engine)?, bytes);
        engine.mesh_attribute_set(
            mesh,
            "Col",
            MeshAttributeDomain::Point,
            MeshAttributeType::ByteColor,
            MeshAttributeValues::Floats(&[2., -1., 0.5, 0.5, 0., 0., 0., 0., 0., 0., 0., 0.]),
        )?;
        assert_eq!(stored(&engine)?[..4], [255, 0, 188, 128]);
        Ok(())
    }

    #[test]
    fn setting_an_attribute_again_replaces_it() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        engine.mesh_attribute_set(
            mesh,
            "data",
            MeshAttributeDomain::Point,
            MeshAttributeType::Float,
            MeshAttributeValues::Floats(&[1., 2., 3.]),
        )?;
        engine.mesh_attribute_set(
            mesh,
            "other",
            MeshAttributeDomain::Point,
            MeshAttributeType::Float,
            MeshAttributeValues::Floats(&[4., 5., 6.]),
        )?;
        let names = attribute_names(&engine, mesh)?;
        let old = {
            let value = engine.value(mesh)?;
            let info = collect_attrs(value, &mesh_counts(value)?)?
                .into_iter()
                .find(|info| info.name == "data")
                .ok_or_else(|| ShimError::missing("data"))?;
            [info.data_ptr, info.values_old]
        };
        // Same shape, then another domain and type under the same name.
        engine.mesh_attribute_set(
            mesh,
            "data",
            MeshAttributeDomain::Point,
            MeshAttributeType::Float,
            MeshAttributeValues::Floats(&[7., 8., 9.]),
        )?;
        assert_eq!(
            engine.foreach_get_floats(mesh, "attributes", "data", 1)?,
            [7., 8., 9.]
        );
        let value = engine.value(mesh)?;
        assert!(old.iter().all(|&block| value.block(block).is_none()));
        engine.mesh_attribute_set(
            mesh,
            "data",
            MeshAttributeDomain::Face,
            MeshAttributeType::Int,
            MeshAttributeValues::Ints(&[11]),
        )?;
        assert_eq!(attribute_names(&engine, mesh)?, names);
        assert_eq!(
            engine.foreach_get_ints(mesh, "attributes", "data", 1)?,
            [11]
        );
        assert_eq!(
            engine.foreach_get_floats(mesh, "attributes", "other", 1)?,
            [4., 5., 6.]
        );
        // A built-in keeps its meaning: flat shading through the attribute.
        engine.mesh_attribute_set(
            mesh,
            "sharp_face",
            MeshAttributeDomain::Face,
            MeshAttributeType::Bool,
            MeshAttributeValues::Ints(&[1]),
        )?;
        assert_eq!(engine.mesh_read(mesh)?.sharp_face, [true]);
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let mesh = reopened.find(Kind::Mesh, "Tri")?;
        assert_eq!(attribute_names(&reopened, mesh)?, names);
        assert_eq!(
            reopened.foreach_get_ints(mesh, "attributes", "data", 1)?,
            [11]
        );
        Ok(())
    }

    #[test]
    fn refused_attributes_leave_the_document_unchanged() -> Result<()> {
        let (mut engine, mesh) = triangle()?;
        let before = engine.document().as_bytes().to_vec();
        use MeshAttributeDomain::{Corner, Edge, Face, Point};
        use MeshAttributeType as Type;
        use MeshAttributeValues::{Bytes, Floats, Ints};
        for (name, domain, ty, values) in [
            ("w", Point, Type::Float, Floats(&[1., 2.])),
            ("w", Point, Type::Float, Floats(&[1., 2., f32::NAN])),
            ("w", Point, Type::Float, Ints(&[1, 2, 3])),
            ("w", Point, Type::Int, Floats(&[1., 2., 3.])),
            ("w", Point, Type::FloatColor, Bytes(&[0; 12])),
            ("w", Point, Type::ByteColor, Bytes(&[0; 11])),
            ("w", Face, Type::FloatVector, Floats(&[1., 2.])),
            ("", Point, Type::Float, Floats(&[1., 2., 3.])),
            ("a\0b", Point, Type::Float, Floats(&[1., 2., 3.])),
            ("position", Point, Type::FloatVector, Floats(&[0.; 9])),
            (".corner_vert", Corner, Type::Int, Ints(&[0, 1, 2])),
            (".corner_edge", Corner, Type::Int, Ints(&[0, 1, 2])),
            (".edge_verts", Edge, Type::Int, Ints(&[0, 1, 2])),
            ("material_index", Point, Type::Int, Ints(&[0, 0, 0])),
            ("sharp_face", Face, Type::Float, Floats(&[1.])),
            ("sharp_edge", Edge, Type::Int, Ints(&[0, 1, 0])),
        ] {
            let error = engine.mesh_attribute_set(mesh, name, domain, ty, values);
            assert!(error.is_err(), "{name:?} {domain:?} {ty:?} was stored");
            assert_eq!(engine.document().as_bytes(), before);
        }
        let mut factory = cube()?;
        let camera = factory.find(Kind::Object, "Camera")?;
        assert!(
            factory
                .mesh_attribute_set(camera, "w", Point, Type::Float, Floats(&[]))
                .is_err()
        );
        Ok(())
    }

    #[test]
    fn an_attribute_count_without_a_table_is_refused() -> Result<()> {
        let (engine, mesh) = triangle()?;
        // A damaged file: the mesh still counts its attributes and names no table of them.
        let mut raw = engine.exact_save().to_vec();
        let (start, at, width) = {
            let value = engine.value(mesh)?;
            let block = engine
                .document()
                .block(mesh.old())
                .ok_or_else(|| ShimError::missing("mesh block"))?;
            let table = value
                .field("attribute_storage.dna_attributes")
                .ok_or_else(|| ShimError::missing("attribute table field"))?;
            assert!(value.int("attribute_storage.dna_attributes_num") > 0);
            (block.start, table.offset(), table.bytes().len())
        };
        raw[start + at..start + at + width].fill(0);
        // The scene's evaluator does not open it, so the record is edited as parsed.
        assert!(NativeEngine::from_bytes(&raw).is_err());
        let file: Blend<'static> = Blend::parse(raw.leak())
            .map_err(|error| ShimError::value(format!("crafted file: {error}")))?;
        let mut edit = Edit::new(&file);
        let error = store_attribute(
            &mut edit,
            mesh.old(),
            None,
            "weight",
            MeshAttributeDomain::Point,
            MeshAttributeType::Float.code(),
            3,
            vec![0; 12].into(),
            false,
        )
        .unwrap_err();
        assert!(error.message.contains("no table"), "{}", error.message);
        Ok(())
    }
    #[test]
    fn raw_attribute_fields_are_checked_against_their_struct() -> Result<()> {
        let (engine, _) = triangle()?;
        let file = engine.document();
        let (dna, pointer) = (file.dna(), file.header().pointer_size);
        // The widths the attribute records are written with.
        for (ty, field, width) in [
            ("Attribute", "name", pointer),
            ("Attribute", "data_type", 2),
            ("Attribute", "domain", 1),
            ("Attribute", "storage_type", 1),
            ("Attribute", "data", pointer),
            ("AttributeArray", "data", pointer),
            ("AttributeArray", "size", 8),
            ("AttributeArray", "is_single", 1),
        ] {
            let offset = sized_field(dna, ty, field, width)?;
            let size = dna.structure(dna.find(ty).unwrap()).unwrap().size;
            assert!(offset + width <= size, "{ty}.{field}");
            // A schema that gives the field another width is not written through.
            for other in [width - 1, width + 1, 2 * width] {
                assert!(sized_field(dna, ty, field, other).is_err(), "{ty}.{field}");
            }
        }
        assert!(sized_field(dna, "Attribute", "missing", 1).is_err());
        assert!(sized_field(dna, "NoSuchStruct", "data", pointer).is_err());
        Ok(())
    }
    #[test]
    fn attributes_survive_a_rewrite_of_the_same_topology() -> Result<()> {
        let mut engine = cube()?;
        let object = engine.find(Kind::Object, "Cube")?;
        let mesh = engine.find(Kind::Mesh, "Cube")?;
        let ids: Vec<i32> = (0..8).collect();
        // Through the object, as through its mesh.
        engine.mesh_attribute_set(
            object,
            "id",
            MeshAttributeDomain::Point,
            MeshAttributeType::Int,
            MeshAttributeValues::Ints(&ids),
        )?;
        let colors = vec![0.5_f32; 24 * 4];
        engine.mesh_attribute_set(
            mesh,
            "Color",
            MeshAttributeDomain::Corner,
            MeshAttributeType::FloatColor,
            MeshAttributeValues::Floats(&colors),
        )?;
        let mut geometry = engine.mesh_geometry(mesh)?;
        for position in &mut geometry.positions {
            position[2] += 1.0;
        }
        engine.mesh_replace(mesh, &geometry)?;
        assert_eq!(engine.foreach_get_ints(mesh, "attributes", "id", 1)?, ids);
        assert_eq!(
            engine.foreach_get_floats(mesh, "attributes", "Color", 4)?,
            colors
        );
        assert_eq!(
            engine.value(mesh)?.string("active_color_attribute"),
            "Color"
        );
        Ok(())
    }
}
