//! Typed polygon-mesh extraction for Blender 5.0+ files.
//!
//! Geometry and generic attributes (`position`, `.edge_verts`, `.corner_vert`,
//! `.corner_edge`, UVs, `float2` layers, `material_index`, `sharp_face`,
//! `sharp_edge`, custom normals, selection, bevel weights, and colors) come from
//! Blender 5.0+ `AttributeStorage` (`Mesh.attribute_storage`) and
//! `Mesh.poly_offset_indices` / `face_offset_indices`. Vertex-group weights
//! (`CD_MDEFORMVERT`) are read from `Mesh.vert_data` / `Mesh.vdata`.

pub mod cache;
mod layers;
mod split;
pub mod usd;

pub use layers::{
    linear_to_srgb,
    ATTR_BOOL, ATTR_BYTE_COLOR, ATTR_FLOAT, ATTR_FLOAT2, ATTR_FLOAT3, ATTR_FLOAT4, ATTR_FLOAT4X4,
    ATTR_FLOAT_COLOR, ATTR_INT16_2D, ATTR_INT32, ATTR_INT32_2D, ATTR_INT8, ATTR_QUATERNION,
    ATTR_STRING, AttributeLayer, AttributeMix, attribute_stride, gather_layers,
};

use crate::{Blend, Dna, Error, Result, Value, codec::BlockPayload};
use rayon::prelude::*;
use std::{collections::HashMap, sync::{Arc, Mutex, MutexGuard}};

const DT_BOOL: i16 = 0;
const DT_INT16_2D: i16 = 2;
const DT_INT32: i16 = 3;
const DT_INT32_2D: i16 = 4;
const DT_FLOAT: i16 = 5;
const DT_FLOAT2: i16 = 6;
const DT_FLOAT3: i16 = 7;
const DT_COLOR_BYTE: i16 = 9;
const DT_COLOR_FLOAT: i16 = 10;

const CD_MDEFORMVERT: i32 = 2;
const POINTER_SIZE: usize = 8;

/// Domain of a mesh attribute layer.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Default)]
pub enum MeshDomain {
    #[default]
    Point,
    Edge,
    Face,
    Corner,
    Other,
}

impl MeshDomain {
    fn from_attr(code: i8) -> Self {
        match code {
            0 => Self::Point,
            1 => Self::Edge,
            2 => Self::Face,
            3 => Self::Corner,
            _ => Self::Other,
        }
    }

    /// Blender's name for the domain.
    #[must_use]
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Point => "POINT",
            Self::Edge => "EDGE",
            Self::Face => "FACE",
            Self::Corner => "CORNER",
            Self::Other => "OTHER",
        }
    }
}

/// Values of a generic mesh attribute in its stored element type.
#[derive(Debug, Clone, PartialEq)]
pub enum AttributeValues {
    Bool(Vec<bool>),
    Int(Vec<i32>),
    Float(Vec<f32>),
    Vector(Vec<[f32; 3]>),
}

/// A named boolean, integer, float or vector attribute of a mesh.
#[derive(Debug, Clone, PartialEq)]
pub struct GenericAttribute {
    pub name: String,
    pub domain: MeshDomain,
    pub values: AttributeValues,
    /// True when the file stores one value for the whole domain.
    pub single: bool,
}

/// A named `float2` mesh attribute (UV maps are corner-domain layers).
#[derive(Debug, Clone, Default, PartialEq)]
pub struct Float2Attribute {
    pub name: String,
    pub domain: MeshDomain,
    pub values: std::sync::Arc<Vec<[f32; 2]>>,
}

/// A named color attribute, converted to linear RGBA floats.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct ColorAttribute {
    pub name: String,
    pub domain: MeshDomain,
    pub values: Vec<[f32; 4]>,
}

/// One immutable column shared by mesh clones, copied only when edited.
#[derive(Clone)]
pub struct MeshColumn<T>(Option<ColumnData<T>>);

#[derive(Clone)]
enum ColumnData<T> {
    Vec(Arc<Vec<T>>),
    Packed(Arc<BlockPayload>, fn(&[u8]) -> &[T]),
}

impl<T> Default for MeshColumn<T> {
    fn default() -> Self { Self(None) }
}

impl<T: std::fmt::Debug> std::fmt::Debug for MeshColumn<T> {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        self.as_slice().fmt(f)
    }
}

impl<T> MeshColumn<T> {
    pub fn as_slice(&self) -> &[T] {
        match &self.0 {
            None => &[],
            Some(ColumnData::Vec(data)) => data.as_slice(),
            Some(ColumnData::Packed(bytes, cast)) => cast(bytes),
        }
    }

    pub fn clear(&mut self) { self.0 = None; }

    pub fn capacity(&self) -> usize {
        match &self.0 {
            Some(ColumnData::Vec(data)) => data.capacity(),
            _ => 0,
        }
    }

    pub fn shares_storage(&self, other: &Self) -> bool {
        match (&self.0, &other.0) {
            (Some(ColumnData::Vec(a)), Some(ColumnData::Vec(b))) => Arc::ptr_eq(a, b),
            (Some(ColumnData::Packed(a, _)), Some(ColumnData::Packed(b, _))) => Arc::ptr_eq(a, b),
            (None, None) => true,
            _ => false,
        }
    }
}

impl<T: Clone> MeshColumn<T> {
    pub fn make_mut(&mut self) -> &mut Vec<T> {
        if matches!(&self.0, Some(ColumnData::Packed(..))) {
            self.0 = Some(ColumnData::Vec(Arc::new(self.as_slice().to_vec())));
        }
        let ColumnData::Vec(data) = self.0.get_or_insert_with(|| ColumnData::Vec(Arc::new(Vec::new())))
        else { unreachable!() };
        Arc::make_mut(data)
    }

    pub fn into_vec(self) -> Vec<T> {
        match self.0 {
            Some(ColumnData::Vec(data)) => Arc::unwrap_or_clone(data),
            Some(ColumnData::Packed(bytes, cast)) => cast(&bytes).to_vec(),
            None => Vec::new(),
        }
    }

    pub fn shared_vec(&self) -> Option<Arc<Vec<T>>> {
        match &self.0 {
            Some(ColumnData::Vec(data)) => Some(Arc::clone(data)),
            Some(ColumnData::Packed(..)) => Some(Arc::new(self.as_slice().to_vec())),
            None => None,
        }
    }

    pub fn push(&mut self, value: T) { self.make_mut().push(value); }

    pub fn reserve(&mut self, additional: usize) { self.make_mut().reserve(additional); }

    pub fn remove(&mut self, index: usize) -> T { self.make_mut().remove(index) }

    pub fn pop(&mut self) -> Option<T> {
        if self.is_empty() { None } else { self.make_mut().pop() }
    }

    pub fn drain(&mut self, range: impl std::ops::RangeBounds<usize>) -> std::vec::Drain<'_, T> {
        self.make_mut().drain(range)
    }


    pub fn resize(&mut self, len: usize, value: T) {
        if len != self.len() { self.make_mut().resize(len, value); }
    }

    pub fn truncate(&mut self, len: usize) {
        if len < self.len() { self.make_mut().truncate(len); }
    }

    pub fn extend_from_slice(&mut self, items: &[T]) {
        if !items.is_empty() { self.make_mut().extend_from_slice(items); }
    }
}

impl<T> From<Arc<Vec<T>>> for MeshColumn<T> {
    fn from(data: Arc<Vec<T>>) -> Self {
        Self(Some(ColumnData::Vec(data)))
    }
}

impl<T> From<Vec<T>> for MeshColumn<T> {
    fn from(data: Vec<T>) -> Self {
        Self((data.capacity() != 0).then(|| ColumnData::Vec(Arc::new(data))))
    }
}

impl<T> FromIterator<T> for MeshColumn<T> {
    fn from_iter<I: IntoIterator<Item = T>>(items: I) -> Self {
        items.into_iter().collect::<Vec<_>>().into()
    }
}

impl<T: Clone> Extend<T> for MeshColumn<T> {
    fn extend<I: IntoIterator<Item = T>>(&mut self, items: I) {
        self.make_mut().extend(items);
    }
}

impl<T> std::ops::Deref for MeshColumn<T> {
    type Target = [T];
    fn deref(&self) -> &[T] { self.as_slice() }
}

impl<T: Clone> std::ops::DerefMut for MeshColumn<T> {
    fn deref_mut(&mut self) -> &mut [T] {
        if self.0.is_none() { &mut [] } else { self.make_mut().as_mut_slice() }
    }
}

impl<T> AsRef<[T]> for MeshColumn<T> {
    fn as_ref(&self) -> &[T] { self.as_slice() }
}

impl<T: PartialEq, U: AsRef<[T]> + ?Sized> PartialEq<U> for MeshColumn<T> {
    fn eq(&self, other: &U) -> bool { self.as_slice() == other.as_ref() }
}

impl<T: PartialEq> PartialEq<MeshColumn<T>> for Vec<T> {
    fn eq(&self, other: &MeshColumn<T>) -> bool { self.as_slice() == other.as_slice() }
}

impl<T: serde::Serialize> serde::Serialize for MeshColumn<T> {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        self.as_slice().serialize(serializer)
    }
}

impl<'de, T: serde::Deserialize<'de>> serde::Deserialize<'de> for MeshColumn<T> {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        Vec::deserialize(deserializer).map(Self::from)
    }
}

impl<'a, T> IntoIterator for &'a MeshColumn<T> {
    type Item = &'a T;
    type IntoIter = std::slice::Iter<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl<'a, T: Clone> IntoIterator for &'a mut MeshColumn<T> {
    type Item = &'a mut T;
    type IntoIter = std::slice::IterMut<'a, T>;
    fn into_iter(self) -> Self::IntoIter { self.iter_mut() }
}

impl<T: Clone> IntoIterator for MeshColumn<T> {
    type Item = T;
    type IntoIter = std::vec::IntoIter<T>;
    fn into_iter(self) -> Self::IntoIter { self.into_vec().into_iter() }
}

/// Ordered deform weights in compressed sparse row format. A zero-row
/// stream (no layer) is distinct from a stream with one empty row per vertex.
#[derive(Clone, Debug, Default)]
pub struct DeformWeights(Option<Arc<WeightRows>>);

impl PartialEq for DeformWeights {
    fn eq(&self, other: &Self) -> bool {
        if self.is_empty() && other.is_empty() { return true; }
        self.0 == other.0
    }
}

#[derive(Clone, Debug, PartialEq)]
struct WeightRows {
    ends: Vec<usize>,
    entries: Vec<(u32, f32)>,
}

impl DeformWeights {
    pub fn with_capacity(rows: usize, entries: usize) -> Self {
        Self(Some(Arc::new(WeightRows {
            ends: Vec::with_capacity(rows),
            entries: Vec::with_capacity(entries),
        })))
    }

    pub fn empty_rows(rows: usize) -> Self {
        Self(Some(Arc::new(WeightRows { ends: vec![0; rows], entries: Vec::new() })))
    }

    pub fn len(&self) -> usize { self.0.as_ref().map_or(0, |data| data.ends.len()) }

    pub fn is_empty(&self) -> bool { self.len() == 0 }

    pub fn entry_count(&self) -> usize { self.0.as_ref().map_or(0, |data| data.entries.len()) }

    pub fn has_entries(&self) -> bool { self.entry_count() != 0 }

    /// Write rows directly into the contiguous entry stream.
    pub fn try_from_rows<E>(
        rows: usize,
        capacity: usize,
        mut emit: impl FnMut(usize, &mut Vec<(u32, f32)>) -> std::result::Result<(), E>,
    ) -> std::result::Result<Self, E> {
        let mut ends = Vec::with_capacity(rows);
        let mut entries = Vec::with_capacity(capacity);
        for row in 0..rows {
            emit(row, &mut entries)?;
            ends.push(entries.len());
        }
        Ok(Self(Some(Arc::new(WeightRows { ends, entries }))))
    }

    pub fn from_rows(
        rows: usize, capacity: usize, mut emit: impl FnMut(usize, &mut Vec<(u32, f32)>),
    ) -> Self {
        Self::try_from_rows(rows, capacity, |i, out| {
            emit(i, out);
            Ok(())
        }).unwrap_or_else(|never: std::convert::Infallible| match never {})
    }

    pub fn edited_rows(&self, rows: usize, mut edit: impl FnMut(usize, &mut Vec<(u32, f32)>)) -> Self {
        let mut scratch = Vec::new();
        Self::from_rows(rows, self.entry_count(), |i, out| {
            scratch.clear();
            scratch.extend_from_slice(self.get(i).unwrap_or_default());
            edit(i, &mut scratch);
            out.extend_from_slice(&scratch);
        })
    }

    /// Filter rows and their entries without building another sparse table.
    /// The input is consumed so an error can never expose a partial rewrite.
    pub fn try_filter<E>(
        mut self,
        mut keep_row: impl FnMut(&[(u32, f32)]) -> std::result::Result<bool, E>,
        mut keep_entry: impl FnMut((u32, f32)) -> bool,
    ) -> std::result::Result<Self, E> {
        let Some(rows) = &mut self.0 else { return Ok(self) };
        let WeightRows { ends, entries } = Arc::make_mut(rows);
        let (mut start, mut next) = (0, 0);
        for end in ends {
            if keep_row(&entries[start..*end])? {
                for read in start..*end {
                    let entry = entries[read];
                    if keep_entry(entry) {
                        entries[next] = entry;
                        next += 1;
                    }
                }
            }
            start = *end;
            *end = next;
        }
        entries.truncate(next);
        Ok(self)
    }

    pub fn allocated_bytes(&self) -> usize {
        self.0.as_ref().map_or(0, |data| {
            data.ends.capacity() * size_of::<usize>() + data.entries.capacity() * size_of::<(u32, f32)>()
        })
    }

    pub fn clear(&mut self) { self.0 = None; }

    pub fn get(&self, row: usize) -> Option<&[(u32, f32)]> {
        let data = self.0.as_ref()?;
        let end = *data.ends.get(row)?;
        let start = if row == 0 { 0 } else { data.ends[row - 1] };
        Some(&data.entries[start..end])
    }

    pub fn iter(&self) -> DeformRows<'_> {
        DeformRows { weights: self, rows: 0..self.len() }
    }

    pub fn resize_empty(&mut self, len: usize) {
        if len == self.len() { return; }
        if len == 0 {
            self.clear();
        } else if let Some(data) = &mut self.0 {
            let data = Arc::make_mut(data);
            let end = data.ends.get(len - 1).copied().unwrap_or(data.entries.len());
            data.entries.truncate(end);
            data.ends.resize(len, end);
        } else {
            *self = Self::empty_rows(len);
        }
    }

    pub fn push_row(&mut self, row: impl IntoIterator<Item = (u32, f32)>) {
        let data = Arc::make_mut(self.0.get_or_insert_with(|| Arc::new(WeightRows {
            ends: Vec::new(),
            entries: Vec::new(),
        })));
        data.entries.extend(row);
        data.ends.push(data.entries.len());
    }

    pub fn to_rows(&self) -> Vec<Vec<(u32, f32)>> {
        self.iter().map(<[_]>::to_vec).collect()
    }
}

pub struct DeformRows<'a> {
    weights: &'a DeformWeights,
    rows: std::ops::Range<usize>,
}

impl<'a> Iterator for DeformRows<'a> {
    type Item = &'a [(u32, f32)];
    fn next(&mut self) -> Option<Self::Item> { self.rows.next().map(|i| &self.weights[i]) }
    fn size_hint(&self) -> (usize, Option<usize>) { self.rows.size_hint() }
}

impl DoubleEndedIterator for DeformRows<'_> {
    fn next_back(&mut self) -> Option<Self::Item> { self.rows.next_back().map(|i| &self.weights[i]) }
}

impl ExactSizeIterator for DeformRows<'_> {}

impl<'a> IntoIterator for &'a DeformWeights {
    type Item = &'a [(u32, f32)];
    type IntoIter = DeformRows<'a>;
    fn into_iter(self) -> Self::IntoIter { self.iter() }
}

impl serde::Serialize for DeformWeights {
    fn serialize<S: serde::Serializer>(&self, serializer: S) -> std::result::Result<S::Ok, S::Error> {
        serializer.collect_seq(self.iter())
    }
}

impl<'de> serde::Deserialize<'de> for DeformWeights {
    fn deserialize<D: serde::Deserializer<'de>>(deserializer: D) -> std::result::Result<Self, D::Error> {
        struct Rows;
        impl<'de> serde::de::Visitor<'de> for Rows {
            type Value = DeformWeights;
            fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
                f.write_str("a sequence of deform weight rows")
            }
            fn visit_seq<A: serde::de::SeqAccess<'de>>(self, mut seq: A) -> std::result::Result<Self::Value, A::Error> {
                let mut out = DeformWeights::with_capacity(seq.size_hint().unwrap_or(0), 0);
                while let Some(row) = seq.next_element::<Vec<(u32, f32)>>()? {
                    out.push_row(row);
                }
                Ok(out)
            }
        }
        deserializer.deserialize_seq(Rows)
    }
}

impl std::ops::Index<usize> for DeformWeights {
    type Output = [(u32, f32)];
    fn index(&self, i: usize) -> &Self::Output { self.get(i).expect("vertex weight row out of range") }
}

impl From<Vec<Vec<(u32, f32)>>> for DeformWeights {
    fn from(rows: Vec<Vec<(u32, f32)>>) -> Self {
        let mut out = Self::with_capacity(rows.len(), rows.iter().map(Vec::len).sum());
        for row in rows { out.push_row(row); }
        out
    }
}

impl<R: AsRef<[(u32, f32)]>> FromIterator<R> for DeformWeights {
    fn from_iter<I: IntoIterator<Item = R>>(items: I) -> Self {
        let rows = items.into_iter();
        let mut out = Self::with_capacity(rows.size_hint().0, 0);
        for row in rows { out.push_row(row.as_ref().iter().copied()); }
        out
    }
}

/// Extracted polygon mesh with explicit edges, face offsets and layers.
#[derive(Debug, Clone, Default)]
pub struct Mesh {
    pub old: u64,
    pub name: String,
    pub positions: MeshColumn<[f32; 3]>,
    pub edges: MeshColumn<[i32; 2]>,
    pub corner_verts: MeshColumn<i32>,
    pub corner_edges: MeshColumn<i32>,
    pub face_offsets: MeshColumn<i32>,
    /// Coordinates of the active/default UV map, one per face corner.
    pub uvs: std::sync::Arc<Vec<[f32; 2]>>,
    /// Corner-domain `float2` layers, including UV maps.
    pub uv_maps: Vec<Float2Attribute>,
    /// Every `float2` attribute on any domain.
    pub float2_attributes: Vec<Float2Attribute>,
    /// Effective material slot per face, clamped as in Cycles (0 if none).
    pub material_indices: MeshColumn<i32>,
    /// Evaluated data-block material slots, in the same index space as the faces.
    pub evaluated_material_slots: Option<std::sync::Arc<[u64]>>,
    /// Per-face flat-shading flag.
    pub sharp_face: MeshColumn<bool>,
    /// Per-edge sharp flag.
    pub sharp_edge: MeshColumn<bool>,
    pub crease_edges: MeshColumn<f32>,
    pub crease_vertices: MeshColumn<f32>,
    /// Vertex-group names in group-index order.
    pub vertex_groups: Vec<String>,
    /// Per-vertex `(group index, weight)` pairs, in stored order.
    pub weights: DeformWeights,
    pub custom_normals: Option<CustomNormals>,
    /// Angle-weighted vertex normals. For encoded split normals these are
    /// geometric normals. Nonzero corner pairs are resolved into float
    /// normals in `custom_normals`; the original file is never patched.
    pub normals: MeshColumn<[f32; 3]>,
    /// All color attributes, byte colors decoded from sRGB to linear.
    pub colors: Vec<ColorAttribute>,
    /// Generic attributes in stored form, filled by modifier evaluation and
    /// empty on a mesh read from a file. See [`AttributeLayer`].
    pub layers: Vec<AttributeLayer>,
}

impl Mesh {
    /// Replace the entire coordinate domain without first copying the old
    /// coordinate and normal buffers.
    /// Position caches replace coordinates, not the authored normal attribute.
    pub fn with_replaced_positions(
        self: std::sync::Arc<Self>, positions: impl Into<MeshColumn<[f32; 3]>>, preserve_normals: bool,
    ) -> Self {
        let mut mesh = Arc::unwrap_or_clone(self);
        mesh.positions = positions.into();
        mesh.normals.clear();
        if !preserve_normals { mesh.custom_normals = None; }
        mesh
    }

    pub fn decode_corner_normals(&mut self) -> Result<()> {
        split::resolve(self)
    }

    /// Interpret a stored short-pair layer without copying the mesh or replacing its normals.
    /// A zero-filled layer uses the automatic normals.
    pub fn decode_corner_normal_pairs(&self, pairs: &[[i16; 2]]) -> Result<Option<Vec<[f32; 3]>>> {
        split::decode_pairs(self, pairs)
    }

    pub fn auto_corner_normals(&self) -> Result<Vec<[f32; 3]>> {
        let mut normals = vec![[0.; 3]; self.corner_verts.len()];
        split::visit_fans(self, &self.sharp_edge, false, |fan, _, topology| {
            let n = topology.normal(fan);
            for &i in fan {
                normals[i] = n;
            }
        })?;
        Ok(normals)
    }

    pub fn encode_corner_normals(
        &self,
        input: &[[f32; 3]],
        from_vertices: bool,
    ) -> Result<(Vec<[i16; 2]>, Vec<bool>)> {
        split::encode_normals(self, input, from_vertices, false)
    }

    /// Encode evaluated corner normals without renormalizing their components.
    pub fn encode_evaluated_corner_normals(
        &self,
        input: &[[f32; 3]],
    ) -> Result<(Vec<[i16; 2]>, Vec<bool>)> {
        split::encode_normals(self, input, false, true)
    }

    /// Edit encoded normals without splitting existing smooth fans or rewriting untouched loops.
    pub fn edit_corner_normal_fans(
        &self,
        slots: &mut [[i16; 2]],
        mut map: impl FnMut(&[usize], [f32; 3]) -> Option<[f32; 3]>,
    ) -> Result<()> {
        if slots.len() != self.corner_verts.len() {
            return Err(Error::Invalid("invalid custom normal count"));
        }
        split::visit_fans(self, &self.sharp_edge, false, |fan, _, topology| {
            let n = topology.normal(fan);
            let (first, last, alpha) = topology.basis(fan, n);
            let old=split::decode(n,first,last,alpha,slots[fan[0]]);
            if let Some(direction) = map(fan, old) {
                let pair = split::encode(n, first, last, alpha, direction);
                for &c in fan {
                    slots[c] = pair;
                }
            }
        })
    }

    /// Apply the same smooth-fan edits to a vector normal attribute.
    pub fn edit_corner_normal_vectors(
        &self,rows:&mut [[f32;3]],mut map:impl FnMut(&[usize],[f32;3])->Option<[f32;3]>,
    )->Result<()> {
        if rows.len()!=self.corner_verts.len() {return Err(Error::Invalid("invalid custom normal count"));}
        split::visit_fans(self, &self.sharp_edge, false, |fan, _, _| {
            if let Some(direction)=map(fan,rows[fan[0]]) {
                for &c in fan {rows[c]=direction;}
            }
        })
    }

    /// Coordinates of a named UV/float2 layer.
    #[must_use]
    pub fn uv_map(&self, name: &str) -> Option<&Float2Attribute> {
        self.uv_maps.iter().find(|layer| layer.name == name)
    }

    /// Number of faces represented by `face_offsets`.
    #[must_use]
    pub fn face_count(&self) -> usize {
        self.face_offsets.len().saturating_sub(1)
    }

    /// Vertex indices of one face, or `None` when the face index is invalid.
    #[must_use]
    pub fn face_verts(&self, face: usize) -> Option<&[i32]> {
        let start = usize::try_from(*self.face_offsets.get(face)?).ok()?;
        let end = usize::try_from(*self.face_offsets.get(face.checked_add(1)?)?).ok()?;
        self.corner_verts.get(start..end)
    }
}

/// Within this range, Newell's formula over an i32-sized face cannot overflow
/// binary32, even at the largest supported number of corners.
pub fn safe_local_position(coordinate: f32) -> bool {
    coordinate.abs() <= 1024.
}

impl Blend<'_> {
    /// Check raw, ordinary mesh columns without decoding any vertex-sized arrays.
    /// A rejected mesh must still take the regular reader to diagnose its error.
    pub fn plain_mesh_columns_valid(&self) -> bool {
        self.ids("ME").all(|mesh| self.validated_plain_mesh_counts(mesh).is_some())
    }

    /// The packed streams also satisfy the renderer's coordinate, UV, and normal rules.
    pub fn validated_plain_mesh_counts(&self, mesh: Value<'_>) -> Option<[usize; 4]> {
        if mesh.ptr("key") != 0 {
            return None;
        }
        let counts = raw_mesh_counts(mesh)?;
        validate_mesh_columns(self, mesh, counts, true).ok()??;
        Some(counts)
    }

    /// Validate the packed cage without allocating columns or deriving normals.
    /// An uncertain or malformed cage must go through the normal reader, which
    /// owns error precedence and diagnostics.
    pub fn validated_mesh_counts(&self, mesh: Value<'_>) -> Option<([usize; 4], bool)> {
        let counts = raw_mesh_counts(mesh)?;
        Some((counts, validate_mesh_columns(self, mesh, counts, false).ok()??))
    }

    /// Extract every mesh ID in file order. A malformed mesh yields one
    /// `Err` item and iteration continues with the next ID.
    pub fn meshes(&self) -> impl Iterator<Item = Result<Mesh>> + '_ {
        self.ids("ME").map(|id| extract_mesh(self, id, NormalPolicy::Derived, true))
    }

    /// Read one mesh without materializing unrelated meshes in the same file.
    pub fn mesh(&self, old: u64) -> Result<Mesh> {
        match self.kept_mesh(old) {
            Some(mesh) => Ok(Mesh::clone(&mesh)),
            None => self.read_mesh(old, NormalPolicy::Derived, true),
        }
    }

    /// Until the returned scope drops, a mesh read by [`Self::mesh_shared`] is
    /// decoded once however many passes read it.
    pub fn share_meshes(&self) -> MeshScope<'_> {
        self.share_meshes_with(None)
    }

    /// [`Self::share_meshes`] that starts from the meshes an earlier scope left in
    /// `store`, and leaves its own there. Meshes edited in between are decoded again.
    pub fn share_meshes_with<'a>(&'a self, store: Option<&'a DecodedMeshes>) -> MeshScope<'a> {
        let mut kept = self.kept_meshes.lock();
        kept.scopes += 1;
        if let Some(store) = store {
            for (&old, (revision, mesh)) in &*store.lock() {
                if self.id_revision(old) == Some(*revision) && !kept.meshes.contains_key(&old) {
                    kept.bytes += decoded_bytes(mesh);
                    kept.meshes.insert(old, Arc::clone(mesh));
                }
            }
        }
        MeshScope { blend: self, store }
    }

    fn kept_mesh(&self, old: u64) -> Option<Arc<Mesh>> {
        self.kept_meshes.lock().meshes.get(&old).cloned()
    }

    /// [`Self::mesh`] for a pass that only reads it.
    pub fn mesh_read(&self, old: u64) -> Result<Arc<Mesh>> {
        match self.kept_mesh(old) {
            Some(mesh) => Ok(mesh),
            None => self.read_mesh(old, NormalPolicy::Derived, true).map(Arc::new),
        }
    }

    /// [`Self::mesh_read`] that keeps the result for the open scope, when later
    /// passes read the same mesh.
    pub fn mesh_shared(&self, old: u64) -> Result<Arc<Mesh>> {
        let mesh = self.mesh_read(old)?;
        let bytes = decoded_bytes(&mesh);
        let mut kept = self.kept_meshes.lock();
        if kept.scopes != 0 && bytes <= KEPT_BYTES - kept.bytes && !kept.meshes.contains_key(&old) {
            kept.bytes += bytes;
            kept.meshes.insert(old, Arc::clone(&mesh));
        }
        Ok(mesh)
    }

    /// Geometry used to bind a skin: positions, polygon indices and vertex weights.
    /// Unproven cages still use the ordinary reader and its diagnostics.
    pub fn mesh_for_deform(&self, old: u64) -> Result<Arc<Mesh>> {
        if let Some(mesh) = self.kept_mesh(old) {
            return Ok(mesh);
        }
        let id = self.get(old).filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        let Some(([verts, _, faces, corners], _)) = self.validated_mesh_counts(id) else {
            return self.mesh_for_edit(old).map(Arc::new);
        };
        let attrs = read_storage_attrs(id)?;
        let positions = extract_positions(id, &attrs, Some(verts))?;
        let corner_verts = extract_corner_verts(id, &attrs, Some(corners))?;
        let face_offsets = extract_face_offsets(id, &attrs, Some(faces), corners)?;
        let vertex_groups: Vec<_> = id.list("vertex_group_names")
            .map(|group| group.string("name").to_owned()).collect();
        let weights = extract_weights(self, id, positions.len(), &vertex_groups)?;
        Ok(Arc::new(Mesh {
            old,
            name: id.id_name().to_owned(),
            positions,
            corner_verts,
            face_offsets,
            vertex_groups,
            weights,
            ..Default::default()
        }))
    }

    /// [`Self::mesh_for_render`] for a pass that only reads it.
    pub fn mesh_render_read(&self, old: u64) -> Result<Arc<Mesh>> {
        match self.kept_mesh(old).filter(|mesh| mesh.sharp_face.contains(&false)) {
            Some(mesh) => Ok(mesh),
            None => self.read_mesh(old, NormalPolicy::UnlessFlat, true).map(Arc::new),
        }
    }

    /// Plain geometry for rendering. A fully flat mesh uses face normals,
    /// not a duplicate calculated point-normal column.
    pub fn mesh_for_render(&self, old: u64) -> Result<Mesh> {
        self.read_mesh(old, NormalPolicy::UnlessFlat, true)
    }

    /// Pin the packed integer columns of a mapped .blend without decoding them.
    pub fn mapped_polygon_columns(
        &self, old: u64, offset_count: usize, corner_count: usize,
    ) -> Option<[BlockPayload; 2]> {
        self.mapping()?;
        let mesh = self.get(old)?;
        let offset_old = match mesh.ptr("poly_offset_indices") {
            0 => mesh.ptr("face_offset_indices"),
            offset_old => offset_old,
        };
        let mut corner_old = None;
        visit_storage_attrs(mesh, |attr| {
            if attr.name == ".corner_vert" && attr.domain == 3 && attr.data_type == DT_INT32 {
                if !attr.single && attr.stride == 4 && attr.count == corner_count {
                    corner_old = Some(attr.old);
                }
                return false;
            }
            true
        }).ok()?;
        Some([
            self.shared_local_payload(old, offset_old)?.slice(0..offset_count.checked_mul(4)?)?,
            self.shared_local_payload(old, corner_old?)?.slice(0..corner_count.checked_mul(4)?)?,
        ])
    }

    /// Re-read the authored custom normals after a topology-preserving
    /// deformation. A packed corner normal is relative to the new fan space.
    pub fn refresh_deformed_custom_normals(&self, mesh: &mut Mesh) -> Result<()> {
        let id = self.get(mesh.old).ok_or(Error::Invalid("missing mesh ID"))?;
        let attrs = read_storage_attrs(id)?;
        mesh.custom_normals = custom_normals(&attrs, [
            mesh.positions.len(), mesh.edges.len(), mesh.face_count(), mesh.corner_verts.len(),
        ])?;
        split::resolve(mesh)
    }

    /// Read editable geometry and explicit normal attributes, omitting
    /// derived vertex normals when no custom normal layer is present.
    pub fn mesh_for_edit(&self, old: u64) -> Result<Mesh> {
        self.read_mesh(old, NormalPolicy::Explicit, true)
    }

    /// Read just the geometry and sharp flags needed to encode a new corner-normal layer.
    pub fn mesh_for_normal_encoding(&self, old: u64) -> Result<Mesh> {
        self.read_mesh(old, NormalPolicy::Encode, false)
    }

    /// Editable geometry without deform-vertex rows, for operations that read those on demand.
    pub fn mesh_for_weight_paint(&self, old: u64) -> Result<Mesh> {
        self.read_mesh(old, NormalPolicy::Explicit, false)
    }

    fn read_mesh(&self, old: u64, normals: NormalPolicy, read_weights: bool) -> Result<Mesh> {
        let id = self
            .get(old)
            .filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        extract_mesh(self, id, normals, read_weights)
    }

    /// Borrow the authored float3 position column and its single-value storage flag.
    /// A document clone sharing this same byte slice has not edited the column.
    pub fn mesh_position_storage(&self, old: u64) -> Option<(&[u8], bool)> {
        let mesh = self.get(old).filter(|value| value.ty() == "Mesh")?;
        let positions = storage_position(mesh).ok()??;
        Some((&positions.bytes[..positions.count.checked_mul(positions.stride)?], positions.single))
    }

    /// Bounds of authored mesh positions, without decoding faces, normals or UVs.
    pub fn mesh_position_bounds(&self, old: u64) -> Result<([f32; 3], [f32; 3])> {
        let id = self.get(old).filter(|value| value.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        let expected = optional_count(id, "verts_num", "totvert")?;
        let Some(attr) = storage_position(id)? else {
            return if expected.unwrap_or(0) == 0 {
                Ok(([0.0; 3], [0.0; 3]))
            } else {
                Err(Error::Invalid("missing mesh positions"))
            };
        };
        let count = attr.len(expected)?;
        if expected.is_some_and(|expected| expected != count) {
            return Err(Error::Invalid("position count mismatch"));
        }
        if count == 0 {
            return Ok(([0.0; 3], [0.0; 3]));
        }
        let mut lo = [f32::INFINITY; 3];
        let mut hi = [f32::NEG_INFINITY; 3];
        for p in attr.bytes.as_chunks::<12>().0.iter().take(if attr.single { 1 } else { count }) {
            for (axis, word) in p.as_chunks::<4>().0.iter().enumerate() {
                let component = f32::from_le_bytes(*word);
                lo[axis] = lo[axis].min(component);
                hi[axis] = hi[axis].max(component);
            }
        }
        Ok((lo, hi))
    }

    /// Read the authored compressed corner normals before render-time decoding.
    pub fn encoded_corner_normals(&self, mesh: &Mesh) -> Result<Option<Vec<[i16; 2]>>> {
        let Some(id) = self.get(mesh.old).filter(|v| v.ty() == "Mesh") else {
            return Ok(None);
        };
        let attrs = read_storage_attrs(id)?;
        let Some(attr) = attrs.iter().find(|a| a.name == "custom_normal"
            && a.data_type == DT_INT16_2D && MeshDomain::from_attr(a.domain) == MeshDomain::Corner)
        else { return Ok(None); };
        decode_packed_attr(attr, Some(mesh.corner_verts.len()), |b| Ok([i16_at(b, 0)?, i16_at(b, 2)?])).map(Some)
    }

    /// Decode the boolean, integer, float and vector attributes stored in
    /// the mesh's `AttributeStorage`, except positions and topology. The second
    /// value is false when the mesh keeps attributes this reader does not decode.
    pub fn generic_attributes(&self, mesh: &Mesh) -> Result<(Vec<GenericAttribute>, bool)> {
        let id = self
            .get(mesh.old)
            .filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        let has_storage = id.field("attribute_storage").is_some();
        if !has_storage {
            return Ok((Vec::new(), true));
        }
        let attrs = read_storage_attrs(id)?;
        let stored = id
            .field("attribute_storage")
            .map_or(0, |storage| storage.int("dna_attributes_num"));
        let mut complete =
            !has_storage || usize::try_from(stored).is_ok_and(|count| count == attrs.len());
        let mut out = Vec::new();
        for attr in attrs {
            if matches!(
                attr.name,
                "position" | ".edge_verts" | ".corner_vert" | ".corner_edge"
            ) {
                continue;
            }
            let domain = MeshDomain::from_attr(attr.domain);
            let count = match domain {
                MeshDomain::Point => mesh.positions.len(),
                MeshDomain::Edge => mesh.edges.len(),
                MeshDomain::Face => mesh.face_count(),
                MeshDomain::Corner => mesh.corner_verts.len(),
                MeshDomain::Other => {
                    complete = false;
                    continue;
                }
            };
            let values = match attr.data_type {
                DT_BOOL => {
                    AttributeValues::Bool(decode_attr(&attr, Some(count), |b| Ok(b[0] != 0))?)
                }
                DT_INT32 => {
                    AttributeValues::Int(decode_packed_attr(&attr, Some(count), |b| i32_at(b, 0))?)
                }
                DT_FLOAT => {
                    AttributeValues::Float(decode_packed_attr(&attr, Some(count), |b| f32_at(b, 0))?)
                }
                DT_FLOAT3 => {
                    AttributeValues::Vector(decode_packed_attr(&attr, Some(count), decode_f32::<3>)?)
                }
                DT_FLOAT2 | DT_COLOR_BYTE | DT_COLOR_FLOAT => {
                    continue;
                }
                _ => {
                    complete = false;
                    continue;
                }
            };
            out.push(GenericAttribute {
                name: attr.name.to_owned(),
                domain,
                values,
                single: attr.single,
            });
        }
        Ok((out, complete))
    }

    /// The floats of one element of a `float3`, quaternion or `float4x4`
    /// attribute (`domain` 0..3 point/edge/face/corner), with the index
    /// clamped into the domain as sampling constraints do.
    pub fn attribute_floats(
        &self, mesh: &Mesh, name: &str, domain: i8, data_type: i16, index: i64,
    ) -> Result<Option<Vec<f32>>> {
        let id = self
            .get(mesh.old)
            .filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        let count = match domain {
            0 => mesh.positions.len(),
            1 => mesh.edges.len(),
            2 => mesh.face_count(),
            3 => mesh.corner_verts.len(),
            _ => return Ok(None),
        };
        let attrs = read_storage_attrs(id)?;
        let Some(attr) = attrs
            .iter()
            .find(|a| a.name == name && a.domain == domain && a.data_type == data_type)
        else {
            return Ok(None);
        };
        if count == 0 {
            return Ok(None);
        }
        let index = index.clamp(0, count as i64 - 1) as usize;
        attr.len(Some(count))?;
        let bytes = attr.elem(index)?;
        let floats = bytes.len() / 4;
        (0..floats).map(|i| f32_at(bytes, i * 4)).collect::<Result<Vec<_>>>().map(Some)
    }

    /// Fetch an edge-domain bevel weight attribute from `AttributeStorage`.
    pub fn bevel_weights(&self, mesh: &Mesh, name: &str) -> Result<Option<Vec<f32>>> {
        let id = self
            .get(mesh.old)
            .filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing bevel cage"))?;
        let count = mesh.edges.len();
        let name = if name.is_empty() {
            "bevel_weight_edge"
        } else {
            name
        };
        let attrs = read_storage_attrs(id)?;
        if let Some(attr) = attrs
            .iter()
            .find(|a| a.name == name && a.domain == 1 && a.data_type == DT_FLOAT)
        {
            return decode_packed_attr(attr, Some(count), |bytes| f32_at(bytes, 0)).map(Some);
        }
        Ok(None)
    }

    /// Fetch the face selection (`.select_poly`) from `AttributeStorage`.
    /// `None` when no face is selected.
    pub fn selected_faces(&self, mesh: &Mesh) -> Result<Option<Vec<bool>>> {
        let id = self
            .get(mesh.old)
            .filter(|v| v.ty() == "Mesh")
            .ok_or(Error::Invalid("missing mesh ID"))?;
        let faces = mesh.face_count();
        let attrs = read_storage_attrs(id)?;
        let Some(attr) = attrs.iter().find(|attr| {
            attr.name == ".select_poly" && attr.domain == 2 && attr.data_type == DT_BOOL
        }) else {
            return Ok(None);
        };
        let selected = decode_attr(attr, Some(faces), |bytes| {
            Ok(bytes.first().is_some_and(|&b| b != 0))
        })?;
        Ok(selected.contains(&true).then_some(selected))
    }

    /// Replace all vertex positions of the mesh at `old` in place inside its
    /// `AttributeStorage` `position` attribute. No block is resized.
    pub fn set_positions(&mut self, old: u64, positions: &[[f32; 3]]) -> Result<()> {
        if positions
            .iter()
            .any(|p| p.iter().any(|value| !value.is_finite()))
        {
            return Err(Error::Invalid("non-finite vertex position"));
        }
        let vertex_count = {
            let mesh = self.get(old).ok_or(Error::Invalid("missing mesh block"))?;
            if mesh.ty() != "Mesh" {
                return Err(Error::Invalid("not a mesh"));
            }
            optional_count(mesh, "verts_num", "totvert")?
        };
        if let Some(count) = vertex_count
            && count != positions.len()
        {
            return Err(Error::Invalid("position count mismatch"));
        }
        if vertex_count == Some(0) {
            return Ok(());
        }

        let (target_old, single) = {
            let mesh = self.get(old).ok_or(Error::Invalid("missing mesh block"))?;
            let attrs = read_storage_attrs(mesh)?;
            let attr = attrs
                .iter()
                .find(|attr| {
                    attr.name == "position" && attr.domain == 0 && attr.data_type == DT_FLOAT3
                })
                .ok_or(Error::Invalid("mesh has no editable positions"))?;
            if attr.single {
                if attr.old == 0 {
                    return Err(Error::Invalid("missing position data"));
                }
                if positions.is_empty() {
                    return Err(Error::Invalid("empty position edit"));
                }
                let first = positions[0];
                if positions.iter().any(|&p| p != first) {
                    return Err(Error::Invalid("single-value position storage"));
                }
                (attr.old, true)
            } else {
                if let Some(count) = vertex_count {
                    if attr.count != count {
                        return Err(Error::Invalid("position size mismatch"));
                    }
                } else if attr.count != positions.len() {
                    return Err(Error::Invalid("position count mismatch"));
                }
                (attr.old, false)
            }
        };

        let needed = if single {
            12
        } else {
            positions
                .len()
                .checked_mul(12)
                .ok_or(Error::Invalid("mesh too large"))?
        };
        let dst = self.data_mut_in(old, target_old)?;
        if dst.len() < needed {
            return Err(Error::Invalid("truncated position data"));
        }
        if single {
            let copies = if dst.len() >= positions.len().saturating_mul(12) {
                positions.len()
            } else {
                1
            };
            for i in 0..copies {
                write_position(dst, i * 12, positions[0])?;
            }
        } else {
            for (i, position) in positions.iter().enumerate() {
                write_position(dst, i * 12, *position)?;
            }
        }
        Ok(())
    }
}

fn write_position(dst: &mut [u8], offset: usize, position: [f32; 3]) -> Result<()> {
    for (index, value) in position.into_iter().enumerate() {
        let at = offset
            .checked_add(index * 4)
            .ok_or(Error::Invalid("mesh too large"))?;
        let end = at
            .checked_add(4)
            .ok_or(Error::Invalid("edit outside block"))?;
        let slot = dst
            .get_mut(at..end)
            .ok_or(Error::Invalid("edit outside block"))?;
        slot.copy_from_slice(&value.to_le_bytes());
    }
    Ok(())
}

#[derive(Clone, Copy)]
struct RawAttr<'a> {
    name: &'a str,
    data_type: i16,
    domain: i8,
    single: bool,
    count: usize,
    stride: usize,
    old: u64,
    bytes: &'a [u8],
}

impl RawAttr<'_> {
    fn len(&self, expected: Option<usize>) -> Result<usize> {
        if self.single {
            Ok(expected.unwrap_or(1))
        } else if let Some(count) = expected {
            if count != self.count {
                return Err(Error::Invalid("attribute size mismatch"));
            }
            Ok(self.count)
        } else {
            Ok(self.count)
        }
    }

    fn elem(&self, index: usize) -> Result<&[u8]> {
        let stored = if self.single { 0 } else { index };
        if stored >= self.count {
            return Err(Error::Invalid("attribute element out of range"));
        }
        let start = stored
            .checked_mul(self.stride)
            .ok_or(Error::Invalid("attribute offset overflow"))?;
        slice_at(self.bytes, start, self.stride)
    }
}

/// Decoded columns an open [`MeshScope`] may keep; the rest are decoded again.
const KEPT_BYTES: usize = 2 << 30;

/// Decoded columns a [`DecodedMeshes`] may hold between scopes.
const STORED_BYTES: usize = 256 << 20;

/// Approximate heap size of the decoded columns.
fn decoded_bytes(mesh: &Mesh) -> usize {
    mesh.positions.len() * 56 + mesh.corner_verts.len() * 24 + mesh.edges.len() * 13
}

/// Meshes decoded by the last scope over a document, with the ID revision each came from.
#[derive(Default)]
pub struct DecodedMeshes(Mutex<HashMap<u64, (u64, Arc<Mesh>)>>);

impl DecodedMeshes {
    fn lock(&self) -> MutexGuard<'_, HashMap<u64, (u64, Arc<Mesh>)>> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }

    pub fn clear(&self) {
        *self.lock() = HashMap::new();
    }
}

#[derive(Default)]
pub(crate) struct KeptMeshes(Mutex<Kept>);

#[derive(Default)]
struct Kept {
    scopes: usize,
    bytes: usize,
    meshes: HashMap<u64, Arc<Mesh>>,
}

impl KeptMeshes {
    fn lock(&self) -> MutexGuard<'_, Kept> {
        self.0.lock().unwrap_or_else(|error| error.into_inner())
    }
}

/// See [`Blend::share_meshes`]. The borrow keeps the file from being edited.
pub struct MeshScope<'a> {
    blend: &'a Blend<'a>,
    store: Option<&'a DecodedMeshes>,
}

impl Drop for MeshScope<'_> {
    fn drop(&mut self) {
        let mut kept = self.blend.kept_meshes.lock();
        kept.scopes -= 1;
        if kept.scopes != 0 {
            return;
        }
        let done = std::mem::take(&mut *kept);
        drop(kept);
        if let Some(store) = self.store {
            let mut left = STORED_BYTES;
            *store.lock() = done.meshes.into_iter().filter_map(|(old, mesh)| {
                // The evaluation plan already holds some of them, at no further cost.
                if Arc::strong_count(&mesh) == 1 {
                    left = left.checked_sub(decoded_bytes(&mesh))?;
                }
                Some((old, (self.blend.id_revision(old)?, mesh)))
            }).collect();
        }
    }
}

enum NormalPolicy {
    Derived,
    UnlessFlat,
    Explicit,
    Encode,
}

fn extract_mesh<'a>(blend: &'a Blend<'a>, id: Value<'a>, normals: NormalPolicy, read_weights: bool) -> Result<Mesh> {
    let old = id.old();
    let name = id.id_name().to_string();
    let verts_n = optional_count(id, "verts_num", "totvert")?;
    let edges_n = optional_count(id, "edges_num", "totedge")?;
    let faces_n = optional_count(id, "faces_num", "totpoly")?;
    let corners_n = optional_count(id, "corners_num", "totloop")?;

    let attrs = read_storage_attrs(id)?;

    let decode_positions = || extract_positions(id, &attrs, verts_n);
    let decode_edges = || extract_edges(id, &attrs, edges_n);
    let decode_corners = || extract_corner_verts(id, &attrs, corners_n);
    let decode_polygon = |count| {
        Ok::<_, Error>((
            extract_corner_edges(id, &attrs, Some(count))?,
            extract_face_offsets(id, &attrs, faces_n, count)?,
        ))
    };
    let work = verts_n.unwrap_or(0).saturating_add(edges_n.unwrap_or(0))
        .saturating_add(corners_n.unwrap_or(0));
    let (positions, edges, corner_verts, corner_edges, face_offsets) = if work >= 256 * 1024 {
        let ((positions, edges), polygon) = rayon::join(
            || rayon::join(decode_positions, decode_edges),
            || {
                let corners = decode_corners()?;
                let (corner_edges, offsets) = decode_polygon(corners.len())?;
                Ok::<_, Error>((corners, corner_edges, offsets))
            },
        );
        // Keep the same error precedence as the serial column reads.
        let (positions, edges) = (positions?, edges?);
        let (corners, corner_edges, offsets) = polygon?;
        (positions, edges, corners, corner_edges, offsets)
    } else {
        let positions = decode_positions()?;
        let edges = decode_edges()?;
        let corners = decode_corners()?;
        let (corner_edges, offsets) = decode_polygon(corners.len())?;
        (positions, edges, corners, corner_edges, offsets)
    };
    let raw_corners_count = corner_verts.len();

    if raw_corners_count != 0 && face_offsets.len() < 2 {
        return Err(Error::Invalid("corners without faces"));
    }
    if let Some(expected) = faces_n {
        let actual = face_offsets.len().saturating_sub(1);
        if actual != expected && !face_offsets.is_empty() {
            return Err(Error::Invalid("face offset count mismatch"));
        }
    }
    let raw_faces_count = face_offsets.len().saturating_sub(1);

    let sharp_face = extract_sharp_faces(&attrs, raw_faces_count)?;
    let sharp_edge = extract_sharp_edges(&attrs, edges.len())?;
    if matches!(normals, NormalPolicy::Encode) {
        // Imported geometry already checked edge and face spans; do not decode
        // UVs, weights or the normals that are about to be replaced.
        return Ok(Mesh {
            old, name, positions, edges, corner_verts, corner_edges, face_offsets,
            sharp_face: sharp_face.into(), sharp_edge: sharp_edge.into(),
            ..Default::default()
        });
    }
    let material_indices = extract_material_indices(&attrs, raw_faces_count)?;
    let crease_edges = extract_crease(&attrs, "crease_edge", 1, edges.len())?;
    let crease_vertices = extract_crease(&attrs, "crease_vert", 0, positions.len())?;

    let mut float2_attributes: Vec<Float2Attribute> = Vec::new();
    for attr in &attrs {
        if attr.data_type != DT_FLOAT2 {
            continue;
        }
        let domain = MeshDomain::from_attr(attr.domain);
        let expected = domain_count(
            domain,
            positions.len(),
            edges.len(),
            raw_faces_count,
            raw_corners_count,
        );
        let values = decode_packed_attr(attr, expected, |bytes| {
            Ok([f32_at(bytes, 0)?, f32_at(bytes, 4)?])
        })?;
        push_float2(
            &mut float2_attributes,
            Float2Attribute {
                name: attr.name.to_string(),
                domain,
                values: values.into(),
            },
        );
    }

    let mut colors = extract_colors(
        &attrs,
        &positions,
        &edges,
        raw_faces_count,
        raw_corners_count,
    )?;
    // Use the same typed column as the polygon modifier and Geometry Nodes
    // bridges, so each topology operation owns its point correspondence.
    if let Some(velocity) = attrs.iter().find(|a| {
        a.name == "velocity" && a.domain == 0 && a.data_type == DT_FLOAT3
    }) {
        let values = decode_attr(velocity, Some(positions.len()), |bytes| {
            let [x, y, z] = decode_f32::<3>(bytes)?;
            Ok([x, y, z, 1.])
        })?;
        colors.push(ColorAttribute {
            name: ".ba_pv.velocity".into(),
            domain: MeshDomain::Point,
            values,
        });
    }
    let custom_normals = custom_normals(
        &attrs,
        [
            positions.len(),
            edges.len(),
            raw_faces_count,
            raw_corners_count,
        ],
    )?;

    let uv_maps: Vec<Float2Attribute> = float2_attributes
        .iter()
        .filter(|layer| layer.domain == MeshDomain::Corner)
        .cloned()
        .collect();
    let default_uv = id.string("default_uv_map_attribute");
    let active_uv = id.string("active_uv_map_attribute");
    let uvs = uv_maps
        .iter()
        .find(|layer| !default_uv.is_empty() && layer.name == default_uv)
        .or_else(|| uv_maps.iter().find(|layer| !active_uv.is_empty() && layer.name == active_uv))
        .or_else(|| uv_maps.iter().find(|layer| layer.name == "UVMap"))
        .or_else(|| uv_maps.first())
        .map(|layer| layer.values.clone())
        .unwrap_or_default();

    let vertex_groups: Vec<String> = id
        .list("vertex_group_names")
        .map(|group| group.string("name").to_string())
        .collect();
    let weights = if read_weights { extract_weights(blend, id, positions.len(), &vertex_groups)? } else { DeformWeights::default() };
    let derive = match normals {
        NormalPolicy::Derived => true,
        NormalPolicy::UnlessFlat => raw_faces_count == 0 || sharp_face.len() != raw_faces_count
            || sharp_face.contains(&false),
        NormalPolicy::Explicit => false,
        NormalPolicy::Encode => unreachable!("normal encoding only needs topology"),
    };
    let normals = if derive || custom_normals.is_some() {
        vertex_normals(&positions, &corner_verts, &face_offsets, custom_normals.as_ref())?
    } else {
        // Preserve the range and face-size checks the normal pass would make.
        if face_offsets.windows(2).any(|w| w[1] != w[0] && w[1] - w[0] < 3) {
            return Err(Error::Invalid("invalid polygon"));
        }
        if corner_verts.iter().any(|&v| v as usize >= positions.len()) {
            return Err(Error::Invalid("invalid corner vertex"));
        }
        Vec::new()
    };

    let mut mesh = Mesh {
        old,
        name,
        positions,
        edges,
        corner_verts,
        corner_edges,
        face_offsets,
        uvs,
        uv_maps,
        float2_attributes,
        material_indices: material_indices.into(),
        evaluated_material_slots: None,
        sharp_face: sharp_face.into(),
        sharp_edge: sharp_edge.into(),
        crease_edges: crease_edges.into(),
        crease_vertices: crease_vertices.into(),
        vertex_groups,
        weights,
        normals: normals.into(),
        custom_normals,
        colors,
        layers: Vec::new(),
    };
    if id.field("totcol").is_some() {
        let last = id
            .int("totcol")
            .saturating_sub(1)
            .clamp(0, i64::from(i32::MAX)) as i32;
        for index in &mut mesh.material_indices {
            *index = (*index).clamp(0, last);
        }
    }
    split::resolve(&mut mesh)?;
    Ok(mesh)
}

fn is_position_attr(attr: &RawAttr<'_>) -> bool {
    attr.name == "position" && attr.domain == 0 && attr.data_type == DT_FLOAT3
}

fn position_attr<'a, 'b>(attrs: &'a [RawAttr<'b>]) -> Option<&'a RawAttr<'b>> {
    attrs.iter().find(|attr| is_position_attr(attr))
}

fn extract_positions(id: Value<'_>, attrs: &[RawAttr<'_>], verts_n: Option<usize>) -> Result<MeshColumn<[f32; 3]>> {
    if let Some(attr) = position_attr(attrs) {
        let values = decode_mesh_column(id, attr, verts_n, decode_f32)?;
        if let Some(expected) = verts_n
            && values.len() != expected
        {
            return Err(Error::Invalid("position count mismatch"));
        }
        return Ok(values);
    }
    if verts_n.unwrap_or(0) == 0 {
        Ok(MeshColumn::default())
    } else {
        Err(Error::Invalid("missing mesh positions"))
    }
}

fn extract_edges(id: Value<'_>, attrs: &[RawAttr<'_>], edges_n: Option<usize>) -> Result<MeshColumn<[i32; 2]>> {
    if let Some(attr) = attrs.iter().find(|attr| {
        attr.name == ".edge_verts" && attr.domain == 1 && attr.data_type == DT_INT32_2D
    }) {
        return decode_mesh_column(id, attr, edges_n, |bytes| {
            Ok([i32_at(bytes, 0)?, i32_at(bytes, 4)?])
        });
    }
    if edges_n.unwrap_or(0) == 0 {
        Ok(MeshColumn::default())
    } else {
        Err(Error::Invalid("missing mesh edges"))
    }
}

fn extract_corner_verts(id: Value<'_>, attrs: &[RawAttr<'_>], corners_n: Option<usize>) -> Result<MeshColumn<i32>> {
    if let Some(attr) = attrs
        .iter()
        .find(|attr| attr.name == ".corner_vert" && attr.domain == 3 && attr.data_type == DT_INT32)
    {
        return decode_mesh_column(id, attr, corners_n, |bytes| i32_at(bytes, 0));
    }
    if corners_n.unwrap_or(0) == 0 {
        Ok(MeshColumn::default())
    } else {
        Err(Error::Invalid("missing mesh corners"))
    }
}

fn extract_corner_edges(id: Value<'_>, attrs: &[RawAttr<'_>], corners_n: Option<usize>) -> Result<MeshColumn<i32>> {
    if let Some(attr) = attrs
        .iter()
        .find(|attr| attr.name == ".corner_edge" && attr.domain == 3 && attr.data_type == DT_INT32)
    {
        return decode_mesh_column(id, attr, corners_n, |bytes| i32_at(bytes, 0));
    }
    if corners_n.unwrap_or(0) == 0 {
        Ok(MeshColumn::default())
    } else {
        Err(Error::Invalid("missing mesh corner edges"))
    }
}

fn extract_face_offsets(
    id: Value<'_>,
    attrs: &[RawAttr<'_>],
    faces_n: Option<usize>,
    corners_count: usize,
) -> Result<MeshColumn<i32>> {
    if faces_n == Some(0) && corners_count != 0 {
        return Err(Error::Invalid("corners without faces"));
    }
    if faces_n == Some(0) && corners_count == 0 {
        return Ok(MeshColumn::default());
    }
    let mut ptr = id.ptr("poly_offset_indices");
    if ptr == 0 {
        ptr = id.ptr("face_offset_indices");
    }
    if ptr != 0 {
        let bytes = id.local_payload(ptr).ok_or(Error::Invalid("missing face offsets"))?;
        let faces = match faces_n {
            Some(count) => count,
            None => {
                if bytes.len() < 4 || !bytes.len().is_multiple_of(4) {
                    return Err(Error::Invalid("truncated face offsets"));
                }
                bytes.len() / 4 - 1
            }
        };
        let count = faces
            .checked_add(1)
            .ok_or(Error::Invalid("mesh too large"))?;
        let need = count
            .checked_mul(4)
            .ok_or(Error::Invalid("mesh too large"))?;
        if bytes.len() < need {
            return Err(Error::Invalid("truncated face offsets"));
        }
        let offsets = match MeshColumn::from_packed(id, ptr, &bytes[..need]) {
            Some(column) => column,
            None => i32::read_packed(&bytes[..need], count)?.into(),
        };
        validate_face_offsets(&offsets, corners_count)?;
        return Ok(offsets);
    }
    if let Some(attr) = attrs
        .iter()
        .find(|attr| attr.name == "face_offsets" && attr.domain == 2 && attr.data_type == DT_INT32)
    {
        let expected = match faces_n {
            Some(0) => Some(0),
            Some(n) => Some(n.checked_add(1).ok_or(Error::Invalid("mesh too large"))?),
            None => None,
        };
        let offsets = decode_mesh_column(id, attr, expected, |bytes| i32_at(bytes, 0))?;
        if !offsets.is_empty() {
            validate_face_offsets(&offsets, corners_count)?;
        }
        return Ok(offsets);
    }
    if faces_n.unwrap_or(0) == 0 {
        Ok(MeshColumn::default())
    } else {
        Err(Error::Invalid("missing mesh face offsets"))
    }
}

fn validate_face_offsets(offsets: &[i32], corners_count: usize) -> Result<()> {
    if offsets.is_empty() {
        return Ok(());
    }
    if offsets[0] != 0 {
        return Err(Error::Invalid("invalid face offsets"));
    }
    if offsets.windows(2).any(|pair| pair[1] < pair[0]) {
        return Err(Error::Invalid("invalid face offsets"));
    }
    let last = usize::try_from(*offsets.last().unwrap_or(&0))
        .map_err(|_| Error::Invalid("invalid face offsets"))?;
    if last != corners_count {
        return Err(Error::Invalid("face offsets do not match corners"));
    }
    Ok(())
}

fn extract_material_indices(attrs: &[RawAttr<'_>], faces: usize) -> Result<Vec<i32>> {
    if faces == 0 {
        return Ok(Vec::new());
    }
    if let Some(attr) = attrs.iter().find(|attr| {
        attr.name == "material_index" && attr.domain == 2 && attr.data_type == DT_INT32
    }) {
        return decode_packed_attr(attr, Some(faces), |bytes| i32_at(bytes, 0));
    }
    filled_vec(0, faces)
}

fn extract_sharp_faces(attrs: &[RawAttr<'_>], faces: usize) -> Result<Vec<bool>> {
    if faces == 0 {
        return Ok(Vec::new());
    }
    if let Some(attr) = attrs
        .iter()
        .find(|attr| attr.name == "sharp_face" && attr.domain == 2 && attr.data_type == DT_BOOL)
    {
        return decode_attr(attr, Some(faces), |bytes| {
            Ok(bytes.first().is_some_and(|&b| b != 0))
        });
    }
    filled_vec(false, faces)
}

fn extract_sharp_edges(attrs: &[RawAttr<'_>], edges: usize) -> Result<Vec<bool>> {
    if edges == 0 {
        return Ok(Vec::new());
    }
    if let Some(attr) = attrs
        .iter()
        .find(|attr| attr.name == "sharp_edge" && attr.domain == 1 && attr.data_type == DT_BOOL)
    {
        return decode_attr(attr, Some(edges), |bytes| {
            Ok(bytes.first().is_some_and(|&b| b != 0))
        });
    }
    filled_vec(false, edges)
}

fn extract_crease(attrs: &[RawAttr<'_>], name: &str, domain: i8, count: usize) -> Result<Vec<f32>> {
    if let Some(attr) = attrs.iter().find(|a| a.name == name && a.domain == domain && a.data_type == DT_FLOAT) {
        return decode_packed_attr(attr, Some(count), |bytes| f32_at(bytes, 0));
    }
    Ok(Vec::new())
}

fn extract_colors(
    attrs: &[RawAttr<'_>],
    positions: &[[f32; 3]],
    edges: &[[i32; 2]],
    faces: usize,
    corners: usize,
) -> Result<Vec<ColorAttribute>> {
    let mut colors = Vec::new();
    for attr in attrs {
        let domain = MeshDomain::from_attr(attr.domain);
        let expected = domain_count(domain, positions.len(), edges.len(), faces, corners);
        let values = match attr.data_type {
            DT_COLOR_BYTE => decode_attr(attr, expected, |bytes| {
                Ok(decode_byte_color(slice_at(bytes, 0, 4)?))
            })?,
            DT_COLOR_FLOAT => {
                decode_packed_attr(attr, expected, |bytes| decode_f32(slice_at(bytes, 0, 16)?))?
            }
            _ => continue,
        };
        push_color(
            &mut colors,
            ColorAttribute {
                name: attr.name.to_string(),
                domain,
                values,
            },
        );
    }
    Ok(colors)
}

fn decode_byte_color(bytes: &[u8]) -> [f32; 4] {
    let channel =
        |index: usize| -> f32 { bytes.get(index).map_or(0., |&value| srgb_to_linear(value)) };
    let alpha = bytes.get(3).map_or(0., |&value| f32::from(value) / 255.);
    [channel(0), channel(1), channel(2), alpha]
}

fn srgb_to_linear(byte: u8) -> f32 {
    let value = f32::from(byte) / 255.;
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

fn find_deform_verts<'a>(blend: &'a Blend<'a>, mesh: Value<'a>) -> Result<Option<&'a [u8]>> {
    let custom = mesh.with_members(&mesh.file().dna().mesh_count_fields, MESH_COUNT_FIELDS, |fields| {
        fields[10].and_then(|f| mesh.member(f)).or_else(|| mesh.field("vdata"))
    });
    let Some(custom) = custom else {
        return Ok(None);
    };
    let count_i = custom.int("totlayer");
    if count_i <= 0 {
        return Ok(None);
    }
    let count = usize::try_from(count_i)
        .map_err(|_| Error::Invalid("custom data layer count too large"))?;
    let ptr = custom.ptr("layers");
    if ptr == 0 {
        return Err(Error::Invalid("missing custom data layers"));
    }
    let block = custom
        .local_block_meta(ptr)
        .ok_or(Error::Invalid("missing custom data layers"))?;
    if block.sdna != 0 {
        if count > block.count {
            return Err(Error::Invalid("bad custom data layer count"));
        }
        for layer in custom.array("layers").take(count) {
            if layer.int("type") == i64::from(CD_MDEFORMVERT) {
                let data_ptr = layer.ptr("data");
                if data_ptr == 0 {
                    return Ok(Some(&[]));
                }
                let data = custom
                    .local_payload(data_ptr)
                    .ok_or(Error::Invalid("missing custom data layer data"))?;
                return Ok(Some(data));
            }
        }
        return Ok(None);
    }
    let (stride, ty_off, data_off) = custom_data_layer_offsets(blend.dna())?;
    let need = count
        .checked_mul(stride)
        .ok_or(Error::Invalid("custom data layers too large"))?;
    let bytes = custom.local_payload(ptr).ok_or(Error::Invalid("missing custom data layers"))?;
    if bytes.len() < need {
        return Err(Error::Invalid("truncated custom data layers"));
    }
    for index in 0..count {
        let layer = slice_at(bytes, index * stride, stride)?;
        if i32_at(layer, ty_off)? == CD_MDEFORMVERT {
            let data_ptr = u64_at(layer, data_off)?;
            if data_ptr == 0 {
                return Ok(Some(&[]));
            }
            let data = custom
                .local_payload(data_ptr)
                .ok_or(Error::Invalid("missing custom data layer data"))?;
            return Ok(Some(data));
        }
    }
    Ok(None)
}

fn custom_data_layer_offsets(dna: &Dna) -> Result<(usize, usize, usize)> {
    let sdna = dna
        .find("CustomDataLayer")
        .ok_or(Error::Invalid("missing CustomDataLayer structure"))?;
    let stride = dna
        .structure(sdna)
        .ok_or(Error::Invalid("missing CustomDataLayer structure"))?
        .size;
    let ty = dna
        .field(sdna, "type")
        .filter(|f| !f.pointer && f.size >= 4)
        .ok_or(Error::Invalid("invalid CustomDataLayer.type"))?;
    let data = dna
        .field(sdna, "data")
        .filter(|f| f.pointer && f.size >= POINTER_SIZE)
        .ok_or(Error::Invalid("invalid CustomDataLayer.data"))?;
    if stride == 0
        || ty.offset.saturating_add(4) > stride
        || data.offset.saturating_add(POINTER_SIZE) > stride
    {
        return Err(Error::Invalid("CustomDataLayer field out of bounds"));
    }
    Ok((stride, ty.offset, data.offset))
}

/// A named group can exist without a deform layer; modifiers then ignore its weights.
pub fn has_deform_weights(blend: &Blend<'_>, mesh: Value<'_>) -> Result<bool> {
    Ok(find_deform_verts(blend, mesh)?.is_some_and(|data| !data.is_empty()))
}

/// Vertex group weights of a mesh ID, exactly as [`Blend::mesh`] decodes them.
pub fn vertex_weights(
    blend: &Blend<'_>,
    id: Value<'_>,
    vertex_count: usize,
) -> Result<(Vec<String>, DeformWeights)> {
    let groups: Vec<String> = id
        .list("vertex_group_names")
        .map(|group| group.string("name").to_string())
        .collect();
    let weights = extract_weights(blend, id, vertex_count, &groups)?;
    Ok((groups, weights))
}

fn extract_weights(
    blend: &Blend<'_>,
    id: Value<'_>,
    vertex_count: usize,
    vertex_groups: &[String],
) -> Result<DeformWeights> {
    let Some(bytes) = find_deform_verts(blend, id)? else {
        if vertex_groups.is_empty() {
            return Ok(DeformWeights::default());
        }
        return Ok(DeformWeights(Some(Arc::new(WeightRows {
            ends: filled_vec(0, vertex_count)?,
            entries: Vec::new(),
        }))));
    };
    const STRIDE: usize = POINTER_SIZE + 8;
    let need = vertex_count
        .checked_mul(STRIDE)
        .ok_or(Error::Invalid("mesh too large"))?;
    if bytes.len() < need {
        return Err(Error::Invalid("truncated vertex weights"));
    }
    let row = |vertex: usize| -> Result<&[[u8; 8]]> {
        let base = vertex * STRIDE;
        let dw_ptr = u64_at(bytes, base)?;
        let totweight_i = i32_at(bytes, base + POINTER_SIZE)?;
        if totweight_i < 0 {
            return Err(Error::Invalid("negative vertex weight count"));
        }
        let totweight = usize::try_from(totweight_i)
            .map_err(|_| Error::Invalid("vertex weight count too large"))?;
        if totweight == 0 {
            return Ok(&[]);
        }
        if dw_ptr == 0 {
            return Err(Error::Invalid("missing vertex weights"));
        }
        let dw_bytes = id
            .local_payload(dw_ptr)
            .ok_or(Error::Invalid("missing vertex weights"))?;
        let need = totweight
            .checked_mul(8)
            .ok_or(Error::Invalid("mesh too large"))?;
        if dw_bytes.len() < need {
            return Err(Error::Invalid("truncated vertex weights"));
        }
        Ok(dw_bytes[..need].as_chunks::<8>().0)
    };
    // Blender normally writes one weight DATA block per nonempty vertex in
    // vertex order. Those lengths prove the allocation size without doing
    // the same indexed owner lookup twice for every vertex. The decoder still
    // resolves the canonical block in case a raw address occurs more than once.
    let mut ends = vec_capacity(vertex_count)?;
    let mut total = 0usize;
    let ordered = vertex_count >= 1 << 15 && {
        let mut stored = deform_weight_blocks(blend, id).peekable();
        bytes[..need].chunks_exact(STRIDE).all(|record| {
            let Ok(count) = usize::try_from(i32_at(record, POINTER_SIZE).unwrap()) else { return false };
            if count != 0 {
                let pointer = u64_at(record, 0).unwrap();
                if pointer == 0 || stored.next_if(|&(old, _)| old == pointer)
                    .is_none_or(|(_, len)| count > len / 8)
                {
                    return false;
                }
                let Some(next) = total.checked_add(count) else { return false };
                total = next;
            }
            ends.push(total);
            true
        })
    };
    if !ordered {
        ends.clear();
        total = 0;
        for vertex in 0..vertex_count {
            total = total.checked_add(row(vertex)?.len()).ok_or(Error::Invalid("mesh too large"))?;
            ends.push(total);
        }
    }
    let decode = |first: usize, last: usize, out: &mut [(u32, f32)]| -> Result<()> {
        let base = if first == 0 { 0 } else { ends[first - 1] };
        let mut at = base;
        for (vertex, &end) in (first..last).zip(&ends[first..last]) {
            if end > at {
                let packed = row(vertex)?;
                for (&word, entry) in packed.iter().zip(&mut out[at - base..end - base]) {
                    let [group, weight] = *word.as_chunks::<4>().0.first_chunk::<2>().unwrap();
                    *entry = (u32::from_le_bytes(group), f32::from_le_bytes(weight));
                }
                at = end;
            }
        }
        Ok(())
    };
    let mut entries = filled_vec((0, 0.), total)?;
    if vertex_count >= 1 << 15 {
        let chunk = vertex_count.div_ceil(4);
        let mut remaining = entries.as_mut_slice();
        let mut start = 0;
        let mut ranges = Vec::with_capacity(4);
        for i in (0..vertex_count).step_by(chunk) {
            let last = (i + chunk).min(vertex_count);
            let end = ends[last - 1];
            let (out, tail) = remaining.split_at_mut(end - start);
            ranges.push((i, last, out));
            remaining = tail;
            start = end;
        }
        let results: Vec<_> = ranges.into_par_iter().map(|(first, last, out)| decode(first, last, out)).collect();
        for result in results { result?; }
    } else {
        decode(0, vertex_count, &mut entries)?;
    }
    Ok(DeformWeights(Some(Arc::new(WeightRows { ends, entries }))))
}

/// Stored normal layers. Short pairs encode directions relative to a split
/// normal fan; retain their original representation instead of misinterpreting
/// the two components as Cartesian coordinates.
#[derive(Clone, Debug)]
pub enum CustomNormals {
    Float(MeshDomain, Vec<[f32; 3]>),
    Encoded(MeshDomain, Vec<[i16; 2]>),
}

fn custom_normals(attrs: &[RawAttr<'_>], counts: [usize; 4]) -> Result<Option<CustomNormals>> {
    let short = |bytes: &[u8]| Ok([i16_at(bytes, 0)?, i16_at(bytes, 2)?]);
    for (i, domain) in [
        MeshDomain::Point,
        MeshDomain::Edge,
        MeshDomain::Face,
        MeshDomain::Corner,
    ]
    .into_iter()
    .enumerate()
    {
        let n = counts[i];
        if let Some(attr) = attrs
            .iter()
            .find(|a| a.name == "custom_normal" && MeshDomain::from_attr(a.domain) == domain)
        {
            match attr.data_type {
                DT_FLOAT3 => {
                    return Ok(Some(CustomNormals::Float(
                        domain,
                        decode_packed_attr(attr, Some(n), decode_f32)?,
                    )));
                }
                DT_INT16_2D => {
                    return Ok(Some(CustomNormals::Encoded(
                        domain,
                        decode_packed_attr(attr, Some(n), short)?,
                    )));
                }
                _ => {}
            }
        }
    }
    Ok(None)
}

// Match Blender's BLI_math_base.hh safe_acos_approx, including its crush of
// subnormal inputs. An exact acos gives measurably different vertex normals.
fn corner_angle(dot: f32) -> f32 {
    use std::f32::consts::{FRAC_PI_2, PI};
    let m = 1. - (1. - dot.abs().min(1.));
    let angle =
        (1. - m).sqrt() * (FRAC_PI_2 + m * (-0.213_300_99 + m * (0.077_980_48 - m * 0.021_640_95)));
    if dot < 0. { PI - angle } else { angle }
}

/// Accumulate once per corner, avoiding a per-vertex adjacency allocation
/// and quadratic searches for high-valence vertices and large polygons.
pub fn vertex_normals(
    positions: &[[f32; 3]],
    corners: &[i32],
    offsets: &[i32],
    custom: Option<&CustomNormals>,
) -> Result<Vec<[f32; 3]>> {
    if let Some(CustomNormals::Float(MeshDomain::Point, values)) = custom {
        return Ok(values.clone());
    }
    let mut sums = filled_vec([0.; 3], positions.len())?;
    let mut used = filled_vec(false, positions.len())?;
    vertex_normals_into(positions, corners, offsets, custom, &mut sums, &mut used)?;
    Ok(sums)
}

pub fn vertex_normals_into(
    positions: &[[f32; 3]], corners: &[i32], offsets: &[i32], custom: Option<&CustomNormals>,
    sums: &mut [[f32; 3]], used: &mut [bool],
) -> Result<()> {
    if let Some(CustomNormals::Float(MeshDomain::Point, values)) = custom {
        if values.len() != sums.len() { return Err(Error::Invalid("point normal length mismatch")); }
        sums.copy_from_slice(values);
        return Ok(());
    }
    if sums.len() != positions.len() || used.len() != positions.len() {
        return Err(Error::Invalid("vertex normal length mismatch"));
    }
    if corners.len() >= 32 * 1024 && offsets.len() > 1024
        && offsets[0] >= 0 && offsets.last().copied().unwrap() as usize <= corners.len()
        && offsets.windows(2).all(|w| w[0] <= w[1])
        && match custom {
            Some(CustomNormals::Float(MeshDomain::Face, values)) => values.len() >= offsets.len() - 1,
            Some(CustomNormals::Float(MeshDomain::Corner, values)) => values.len() >= corners.len(),
            _ => true,
        }
        && parallel_normal_terms(positions, corners, offsets, custom, sums, used)
    {
        return Ok(());
    }
    // Replay invalid topology serially to preserve both the first error and
    // the partial accumulation visible to callers of this function.
    sums.fill([0.; 3]);
    used.fill(false);
    visit_normal_terms(positions, corners, offsets, custom, 0, |v, n| {
        let v = v as usize;
        used[v] = true;
        for (dst, x) in sums[v].iter_mut().zip(n) { *dst += x; }
    })?;
    for (i, sum) in sums.iter_mut().enumerate() {
        *sum = normalize(if used[i] { *sum } else { positions[i] });
    }
    Ok(())
}

fn parallel_normal_terms(
    positions: &[[f32; 3]], corners: &[i32], offsets: &[i32], custom: Option<&CustomNormals>,
    sums: &mut [[f32; 3]], used: &mut [bool],
) -> bool {
    const CHUNK: usize = 1024;
    const NONE: u32 = u32::MAX;
    let start = offsets[0] as usize;
    let end = *offsets.last().unwrap() as usize;
    let mut terms = vec![[0.; 3]; end - start];
    let (computed, (heads, next)) = rayon::join(
        || {
            let mut tail = terms.as_mut_slice();
            let chunks: Vec<_> = (0..offsets.len() - 1).step_by(CHUNK).map(|face| {
                let end = (face + CHUNK).min(offsets.len() - 1);
                let (out, rest) = std::mem::take(&mut tail).split_at_mut((offsets[end] - offsets[face]) as usize);
                tail = rest;
                (face, &offsets[face..=end], out)
            }).collect();
            chunks.into_par_iter().all(|(first_face, faces, out)| {
                let mut dest = out.iter_mut();
                visit_normal_terms(positions, corners, faces, custom, first_face, |_, n| {
                    *dest.next().unwrap() = n;
                }).is_ok()
            })
        },
        || {
            let mut heads = vec![NONE; positions.len()];
            let mut next = vec![NONE; end - start];
            // Prepend in reverse corner order, so each vertex later sees the
            // original face/corner order, even for a repeated vertex.
            for (i, &v) in corners[start..end].iter().enumerate().rev() {
                if let Some(head) = heads.get_mut(v as usize) {
                    next[i] = std::mem::replace(head, i as u32);
                }
            }
            (heads, next)
        },
    );
    if !computed { return false; }
    sums.par_iter_mut().zip(used.par_iter_mut()).zip(positions.par_iter().zip(heads)).for_each(
        |((out, used), (&position, mut c))| {
            *used = c != NONE;
            let mut sum = [0.; 3];
            while c != NONE {
                for (dst, x) in sum.iter_mut().zip(terms[c as usize]) { *dst += x; }
                c = next[c as usize];
            }
            *out = normalize(if *used { sum } else { position });
        },
    );
    true
}

fn visit_normal_terms(
    positions: &[[f32; 3]], corners: &[i32], offsets: &[i32], custom: Option<&CustomNormals>,
    first_face: usize, mut add: impl FnMut(i32, [f32; 3]),
) -> Result<()> {
    for (face, pair) in offsets.windows(2).enumerate() {
        let start = pair[0] as usize;
        let verts = corners
            .get(start..pair[1] as usize)
            .ok_or(Error::Invalid("face outside corners"))?;
        if verts.is_empty() {
            // An RNA-created face has no normal until its corners are written.
            continue;
        }
        if verts.len() < 3 {
            return Err(Error::Invalid("invalid polygon"));
        }
        let normal = match custom {
            Some(CustomNormals::Float(MeshDomain::Face, values)) => values[first_face + face],
            _ => face_normal(positions, verts)?,
        };
        let mut point = position_at(positions, verts[0])?;
        let closing = normalize(sub(point, position_at(positions, verts[verts.len() - 1])?));
        let mut previous = closing.map(|v| -v);
        let next_vertices = verts[1..].iter().copied().map(Some).chain(std::iter::once(None));
        for (i, (&v, next)) in verts.iter().zip(next_vertices).enumerate() {
            // A shared edge is oppositely directed at its two corners. Keep
            // the corner accumulation order but normalize each edge once.
            let direction = if let Some(next) = next {
                let target = position_at(positions, next)?;
                let direction = normalize(sub(target, point));
                point = target;
                direction
            } else {
                closing
            };
            let angle = corner_angle(dot(previous, direction));
            previous = direction.map(|v| -v);
            let n = match custom {
                Some(CustomNormals::Float(MeshDomain::Corner, values)) => values[start + i],
                _ => normal,
            };
            add(v, n.map(|x| x * angle));
        }
    }
    Ok(())
}

#[cfg(test)]
mod normal_tests {
    use super::*;

    #[test]
    fn large_normal_pass_preserves_sum_order_and_first_error() {
        let positions = [[0., 0., 0.], [0., 0., 1.], [0., 1., 1.], [1., 1., 1.]];
        let mut corners = [0, 1, 2].repeat(12_000);
        let offsets: Vec<_> = (0..=12_000).map(|f| f * 3).collect();
        let custom = CustomNormals::Float(
            MeshDomain::Face,
            [[67108864., 1., 0.], [-67108864., 0., 1.], [1., 0., 0.]].repeat(4_000),
        );
        let serial = |corners: &[i32]| {
            let mut sums = [[0.; 3]; 4];
            let mut used = [false; 4];
            let status = visit_normal_terms(&positions, corners, &offsets, Some(&custom), 0, |v, n| {
                used[v as usize] = true;
                for (dst, x) in sums[v as usize].iter_mut().zip(n) { *dst += x; }
            });
            if status.is_ok() {
                for (i, sum) in sums.iter_mut().enumerate() {
                    *sum = normalize(if used[i] { *sum } else { positions[i] });
                }
            }
            (status, sums.map(|n| n.map(f32::to_bits)), used)
        };
        let parallel = |corners: &[i32]| {
            let mut sums = [[0.; 3]; 4];
            let mut used = [false; 4];
            let status = vertex_normals_into(&positions, corners, &offsets, Some(&custom), &mut sums, &mut used);
            (status, sums.map(|n| n.map(f32::to_bits)), used)
        };

        let (status, sums, used) = parallel(&corners);
        status.unwrap();
        let (_, reference, reference_used) = serial(&corners);
        assert_eq!((sums, used), (reference, reference_used));

        corners[1050] = -1;
        corners[15_321] = 17;
        let (status, sums, used) = parallel(&corners);
        assert!(matches!(status, Err(Error::Invalid("invalid corner vertex"))));
        let (_, partial, partial_used) = serial(&corners);
        assert_eq!((sums, used), (partial, partial_used));
    }
}

/// Recompute one geometric vertex normal from a validated mesh. Incident
/// faces must have distinct vertex indices and be supplied in face order,
/// exactly as `vertex_normals` visits them.
pub fn incident_vertex_normal(
    positions: &[[f32; 3]], corners: &[i32], offsets: &[i32],
    vertex: usize, faces: &[u32],
) -> Result<[f32; 3]> {
    incident_vertex_normal_with(
        |v| position_at(positions, v), corners, offsets, vertex, faces,
    )
}

/// Compute a normal without decoding unrelated position rows.
pub fn incident_vertex_normal_with(
    position: impl Fn(i32) -> Result<[f32; 3]>, corners: &[i32], offsets: &[i32],
    vertex: usize, faces: &[u32],
) -> Result<[f32; 3]> {
    let p = position(vertex as i32)?;
    if faces.is_empty() {
        return Ok(normalize(p));
    }
    let mut sum = [0.; 3];
    for &face in faces {
        let face = face as usize;
        let verts = &corners[offsets[face] as usize..offsets[face + 1] as usize];
        let i = verts.iter().position(|&v| v as usize == vertex)
            .ok_or(Error::Invalid("missing incident vertex"))?;
        let prev = position(verts[(i + verts.len() - 1) % verts.len()])?;
        let next = position(verts[(i + 1) % verts.len()])?;
        let angle = corner_angle(dot(normalize(sub(prev, p)), normalize(sub(next, p))));
        for (dst, value) in sum.iter_mut().zip(face_normal_with(&position, verts)?) {
            *dst += value * angle;
        }
    }
    Ok(normalize(sum))
}

pub fn face_normal(positions: &[[f32; 3]], verts: &[i32]) -> Result<[f32; 3]> {
    face_normal_with(|v| position_at(positions, v), verts)
}

fn face_normal_with(position: impl Fn(i32) -> Result<[f32; 3]>, verts: &[i32]) -> Result<[f32; 3]> {
    let mut n = [0.; 3];
    let mut a = position(verts[verts.len() - 1])?;
    for &v in verts {
        let b = position(v)?;
        n[0] += (a[1] - b[1]) * (a[2] + b[2]);
        n[1] += (a[2] - b[2]) * (a[0] + b[0]);
        n[2] += (a[0] - b[0]) * (a[1] + b[1]);
        a = b;
    }
    let d = dot(n, n);
    if d > 1e-35 {
        let scale = 1. / d.sqrt();
        Ok(n.map(|x| x * scale))
    } else {
        Ok([0., 0., 1.])
    }
}

fn position_at(positions: &[[f32; 3]], index: i32) -> Result<[f32; 3]> {
    let index = usize::try_from(index).map_err(|_| Error::Invalid("invalid corner vertex"))?;
    positions
        .get(index)
        .copied()
        .ok_or(Error::Invalid("invalid corner vertex"))
}

fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

fn normalize(vector: [f32; 3]) -> [f32; 3] {
    let length = dot(vector, vector).sqrt();
    if length > 0. {
        [vector[0] / length, vector[1] / length, vector[2] / length]
    } else {
        [0.; 3]
    }
}

fn domain_count(
    domain: MeshDomain,
    positions: usize,
    edges: usize,
    faces: usize,
    corners: usize,
) -> Option<usize> {
    match domain {
        MeshDomain::Point => Some(positions),
        MeshDomain::Edge => Some(edges),
        MeshDomain::Face => Some(faces),
        MeshDomain::Corner => Some(corners),
        MeshDomain::Other => None,
    }
}

fn push_float2(list: &mut Vec<Float2Attribute>, value: Float2Attribute) {
    if value.name.is_empty() {
        return;
    }
    if list
        .iter()
        .any(|layer| layer.name == value.name && layer.domain == value.domain)
    {
        return;
    }
    list.push(value);
}

fn push_color(list: &mut Vec<ColorAttribute>, value: ColorAttribute) {
    if value.name.is_empty() {
        return;
    }
    if list
        .iter()
        .any(|layer| layer.name == value.name && layer.domain == value.domain)
    {
        return;
    }
    list.push(value);
}

fn optional_count(mesh: Value<'_>, new_name: &str, old_name: &str) -> Result<Option<usize>> {
    let Some(value) = mesh.field(new_name).or_else(|| mesh.field(old_name)) else {
        return Ok(None);
    };
    let count = value.int("");
    if count < 0 {
        return Err(Error::Invalid("negative mesh count"));
    }
    let count = usize::try_from(count).map_err(|_| Error::Invalid("mesh count too large"))?;
    Ok(Some(count))
}

fn attr_stride(data_type: i16) -> Option<usize> {
    match data_type {
        0 | 1 => Some(1),
        2 => Some(4),
        3 | 5 => Some(4),
        4 => Some(8),
        6 => Some(8),
        7 => Some(12),
        8 => Some(64),
        9 => Some(4),
        10 => Some(16),
        11 => Some(16),
        12 => Some(256),
        13 => Some(16),
        _ => None,
    }
}

fn read_storage_attrs(mesh: Value<'_>) -> Result<Vec<RawAttr<'_>>> {
    let mut attrs = Vec::new();
    visit_storage_attrs(mesh, |attr| {
        attrs.push(attr);
        true
    })?;
    Ok(attrs)
}

fn storage_position(mesh: Value<'_>) -> Result<Option<RawAttr<'_>>> {
    let mut position = None;
    visit_storage_attrs(mesh, |attr| {
        if position.is_none() && is_position_attr(&attr) {
            position = Some(attr);
        }
        // Preserve validation of other attribute records without decoding their contents.
        true
    })?;
    Ok(position)
}

fn visit_storage_attrs<'a>(mesh: Value<'a>, mut visit: impl FnMut(RawAttr<'a>) -> bool) -> Result<bool> {
    let dna = mesh.file().dna();
    let Some(storage) = mesh.with_members(&dna.mesh_attributes, ["attribute_storage"], |&[f]| {
        f.and_then(|f| mesh.member(f))
    }) else {
        return Ok(true);
    };
    let (count, ptr) = storage.with_members(&dna.attribute_storage, ["dna_attributes_num", "dna_attributes"], |&[count, ptr]| {
        (storage.member_int(count), storage.member_ptr(ptr))
    });
    if count <= 0 {
        return Ok(true);
    }
    let count = usize::try_from(count).map_err(|_| Error::Invalid("attribute count too large"))?;
    if ptr == 0 {
        return Err(Error::Invalid("missing mesh attributes"));
    }
    let block = storage
        .local_block_meta(ptr)
        .ok_or(Error::Invalid("missing mesh attributes"))?;
    if count > block.count {
        return Err(Error::Invalid("bad attribute count"));
    }
    for attr in storage.array_at(ptr).take(count) {
        let (data_type, domain, storage_type, name, data_ptr) = attr.with_members(
            &dna.attribute, ["data_type", "domain", "storage_type", "name", "data"],
            |&[ty, domain, storage, name, data]| {
                let data_type = i16::try_from(attr.member_int(ty))
                    .map_err(|_| Error::Invalid("bad attribute data type"))?;
                let domain = i8::try_from(attr.member_int(domain))
                    .map_err(|_| Error::Invalid("bad attribute domain"))?;
                let storage_type = i8::try_from(attr.member_int(storage))
                    .map_err(|_| Error::Invalid("bad attribute storage type"))?;
                let name = name.and_then(|f| attr.member(f)).map_or("", Value::string_value);
                Ok::<_, Error>((data_type, domain, storage_type, name, attr.member_ptr(data)))
            },
        )?;
        let Some(stride) = attr_stride(data_type) else {
            continue;
        };
        if data_ptr == 0 {
            continue;
        }
        let (vals_ptr, size, is_single) = match storage_type {
            0 => {
                if let Some(array) = attr.local_get(data_ptr) {
                    array.with_members(&dna.attribute_array, ["data", "size", "is_single"], |&[data, size, single]| {
                        (array.member_ptr(data), array.member_int(size), array.member_int(single) != 0)
                    })
                } else {
                    let bytes = attr.local_payload(data_ptr)
                        .ok_or(Error::Invalid("missing attribute array"))?;
                    let vals = u64_at(bytes, 0)?;
                    let size = i64_at(bytes, 16)?;
                    let single = bytes.get(24).is_some_and(|&byte| byte != 0);
                    (vals, size, single)
                }
            }
            1 => {
                let vals = if let Some(single) = attr.local_get(data_ptr) {
                    single.with_members(&dna.attribute_single, ["data"], |&[data]| single.member_ptr(data))
                } else {
                    u64_at(attr.local_payload(data_ptr)
                        .ok_or(Error::Invalid("missing attribute single"))?, 0)?
                };
                (vals, 1, true)
            }
            _ => continue,
        };
        if size < 0 {
            return Err(Error::Invalid("negative attribute size"));
        }
        let size = usize::try_from(size).map_err(|_| Error::Invalid("attribute too large"))?;
        let is_single = is_single && size > 0;
        let stored = if is_single { 1 } else { size };
        let bytes = if stored == 0 {
            &[][..]
        } else {
            if vals_ptr == 0 {
                return Err(Error::Invalid("missing attribute data"));
            }
            let data = attr
                .local_payload(vals_ptr)
                .ok_or(Error::Invalid("missing attribute data"))?;
            let need = stored
                .checked_mul(stride)
                .ok_or(Error::Invalid("attribute too large"))?;
            if data.len() < need {
                return Err(Error::Invalid("truncated attribute data"));
            }
            data
        };
        if !visit(RawAttr {
            name,
            data_type,
            domain,
            single: is_single,
            count: stored,
            stride,
            old: vals_ptr,
            bytes,
        }) {
            return Ok(false);
        }
    }
    Ok(true)
}

fn deform_weight_blocks<'a>(blend: &'a Blend<'_>, mesh: Value<'_>) -> impl Iterator<Item = (u64, usize)> + 'a {
    let weight_sdna = blend.dna().find("MDeformWeight");
    blend.owned_data(mesh.old())
        .filter(move |(block, _)| Some(block.sdna) == weight_sdna)
        .map(|(block, payload)| (block.old, payload.len()))
}

/// The conditions `extract_weights` reports, checked without copying weights.
fn plain_weights_valid(blend: &Blend<'_>, mesh: Value<'_>, verts: usize) -> Result<bool> {
    let Some(bytes) = find_deform_verts(blend, mesh)? else {
        return Ok(true);
    };
    const STRIDE: usize = POINTER_SIZE + 8;
    let Some(records) = verts.checked_mul(STRIDE).and_then(|need| bytes.get(..need)) else {
        return Ok(false);
    };
    // Weight blocks are normally stored in vertex order, so walk them alongside
    // the records and look up only the ones which are elsewhere.
    let mut stored = deform_weight_blocks(blend, mesh).peekable();
    for record in records.chunks_exact(STRIDE) {
        let pointer = u64_at(record, 0)?;
        let total = i32_at(record, POINTER_SIZE)?;
        if total == 0 {
            continue;
        }
        let Ok(total) = usize::try_from(total) else {
            return Ok(false);
        };
        let len = stored.next_if(|&(old, _)| old == pointer).map(|(_, len)| len)
            .or_else(|| mesh.local_payload(pointer).map(<[u8]>::len));
        if pointer == 0 || len.is_none_or(|len| total > len / 8) {
            return Ok(false);
        }
    }
    Ok(true)
}

/// Whether every word of a column passes. Folding a whole chunk instead of
/// stopping at each word lets the comparison be vectorized.
fn all_words(bytes: &[u8], valid: impl Fn(u32) -> bool) -> bool {
    bytes.as_chunks::<4>().0.chunks(1024).all(|chunk| {
        chunk.iter().fold(true, |ok, &word| ok & valid(u32::from_le_bytes(word)))
    })
}

fn index_words_in_bounds(bytes: &[u8], bound: usize) -> bool {
    // Use a 32-bit reduction so the compiler can compare whole vectors of
    // encoded indices without widening each of them to usize.
    let Ok(bound) = u32::try_from(bound) else { return true };
    bytes.as_chunks::<4>().0.chunks(1024).all(|chunk| {
        chunk.iter().fold(0, |max, &word| max.max(u32::from_le_bytes(word))) < bound
    })
}

/// Whether some face has pairwise distinct corner vertices, so that
/// triangulation keeps at least one triangle of it. `column` holds the stored
/// corner vertex rows, only one of them when the attribute is single-valued.
fn has_distinct_face(column: &[u8], offsets: &[[u8; 4]]) -> bool {
    let row = |corner: usize| column.get(corner * 4..corner * 4 + 4).unwrap_or(&column[..4]);
    offsets.windows(2).any(|face| {
        let start = i32::from_le_bytes(face[0]) as usize;
        let end = i32::from_le_bytes(face[1]) as usize;
        // Large faces are left to the ordinary reader rather than compared.
        end - start <= 64
            && (start..end).all(|a| (a + 1..end).all(|b| row(a) != row(b)))
    })
}

const MESH_COUNT_FIELDS: [&str; 11] = [
    "verts_num", "totvert", "edges_num", "totedge", "faces_num", "totpoly",
    "corners_num", "totloop", "poly_offset_indices", "face_offset_indices", "vert_data",
];

fn raw_mesh_counts(mesh: Value<'_>) -> Option<[usize; 4]> {
    mesh.with_members(&mesh.file().dna().mesh_count_fields, MESH_COUNT_FIELDS, |fields| {
        let count = |i: usize| {
            let value = fields[i].and_then(|f| mesh.member(f))
                .or_else(|| fields[i + 1].and_then(|f| mesh.member(f)))?;
            usize::try_from(value.int("")).ok()
        };
        Some([count(0)?, count(2)?, count(4)?, count(6)?])
    })
}

fn validate_mesh_columns(
    blend: &Blend<'_>, mesh: Value<'_>, [verts, edges, faces, corners]: [usize; 4], render: bool,
) -> Result<Option<bool>> {
    if verts > i32::MAX as usize || faces > corners / 3
        || corners - 2 * faces > i32::MAX as usize / 3
        || !plain_weights_valid(blend, mesh, verts)?
    {
        return Ok(None);
    }

    const POSITION: u8 = 1 << 0;
    const EDGE_VERTS: u8 = 1 << 1;
    const CORNER_VERT: u8 = 1 << 2;
    const CORNER_EDGE: u8 = 1 << 3;
    const SHARP_FACE: u8 = 1 << 4;
    const SHARP_EDGE: u8 = 1 << 5;
    const UV: u8 = 1 << 6;
    const MATERIAL_INDEX: u8 = 1 << 7;
    let mut found = 0;
    let mut face_shading = (false, false);
    let mut sharp_edges = false;
    let mut custom_normals = false;
    let mut corner_vertices: &[u8] = &[];
    if !visit_storage_attrs(mesh, |attr| {
        let (flag, rows) = match (attr.data_type, attr.domain, attr.name) {
            (DT_FLOAT3, 0, "position") => (POSITION, verts),
            (DT_INT32_2D, 1, ".edge_verts") => (EDGE_VERTS, edges),
            (DT_INT32, 3, ".corner_vert") => (CORNER_VERT, corners),
            (DT_INT32, 3, ".corner_edge") => (CORNER_EDGE, corners),
            (DT_BOOL, 2, "sharp_face") => (SHARP_FACE, faces),
            (DT_BOOL, 1, "sharp_edge") => (SHARP_EDGE, edges),
            (DT_FLOAT2, 3, _) => (UV, corners),
            (DT_INT32, 2, "material_index") => (MATERIAL_INDEX, faces),
            (DT_FLOAT3 | DT_INT16_2D, domain @ 0..=3, "custom_normal") if !render => {
                custom_normals = true;
                return attr.len(Some([verts, edges, faces, corners][domain as usize])).is_ok();
            }
            (DT_FLOAT, 1, "crease_edge") if !render => return attr.len(Some(edges)).is_ok(),
            (DT_FLOAT, 0, "crease_vert") | (DT_FLOAT3, 0, "velocity") if !render => {
                return attr.len(Some(verts)).is_ok();
            }
            (DT_FLOAT2 | DT_COLOR_BYTE | DT_COLOR_FLOAT, domain, _) if !render => {
                let rows = domain_count(MeshDomain::from_attr(domain), verts, edges, faces, corners);
                return attr.len(rows).is_ok();
            }
            (DT_BOOL, 0, ".select_vert" | ".hide_vert") => return attr.len(Some(verts)).is_ok(),
            (DT_BOOL, 1, ".select_edge" | ".hide_edge" | ".uv_seam") => return attr.len(Some(edges)).is_ok(),
            (DT_BOOL, 2, ".select_poly" | ".hide_poly" | ".uv_select_face") => return attr.len(Some(faces)).is_ok(),
            (DT_BOOL, 3, ".uv_select_vert" | ".uv_select_edge") => return attr.len(Some(corners)).is_ok(),
            (DT_COLOR_BYTE | DT_COLOR_FLOAT, domain @ 0..=3, _) => {
                return attr.len(Some([verts, edges, faces, corners][domain as usize])).is_ok();
            }
            (_, _, "custom_normal") if !render => return false,
            // Other attribute records have already passed the storage checks
            // above this visitor. The cage reader does not decode their values.
            _ => return !render,
        };
        if (flag != UV && found & flag != 0) || attr.len(Some(rows)).is_err() {
            return false;
        }
        found |= flag;
        let words = || &attr.bytes[..attr.count * attr.stride];
        match flag {
            POSITION => !render || all_words(words(), |word| safe_local_position(f32::from_bits(word))),
            EDGE_VERTS | CORNER_VERT | CORNER_EDGE => {
                if flag == CORNER_VERT && render {
                    corner_vertices = words();
                }
                let bound = if flag == CORNER_EDGE { edges } else { verts };
                index_words_in_bounds(words(), bound)
            }
            SHARP_FACE if render => {
                let data = &attr.bytes[..attr.count];
                face_shading = (data.contains(&0), data.iter().any(|&value| value != 0));
                true
            }
            SHARP_EDGE if render => {
                sharp_edges = attr.bytes[..attr.count].iter().any(|&value| value != 0);
                true
            }
            UV if render => all_words(words(), |word| f32::from_bits(word).is_finite()),
            _ => true,
        }
    })? {
        return Ok(None);
    }
    let (smooth, flat) = face_shading;
    if render && (smooth || found & SHARP_FACE == 0) && (flat || sharp_edges) {
        return Ok(None);
    }
    let corner_flags = CORNER_VERT | CORNER_EDGE;
    if (verts != 0 && found & POSITION == 0) || (edges != 0 && found & EDGE_VERTS == 0)
        || (corners != 0 && found & corner_flags != corner_flags)
    {
        return Ok(None);
    }
    if faces == 0 {
        return Ok((corners == 0).then_some(custom_normals));
    }

    let ptr = mesh.with_members(&mesh.file().dna().mesh_count_fields, MESH_COUNT_FIELDS, |fields| {
        match mesh.member_ptr(fields[8]) {
            0 => mesh.member_ptr(fields[9]),
            ptr => ptr,
        }
    });
    let Some(rows) = mesh.local_payload(ptr).and_then(|data| data.get(..(faces + 1) * 4)) else {
        return Ok(None);
    };
    let offsets = rows.as_chunks::<4>().0;
    if offsets[0] != [0; 4] || i32::from_le_bytes(offsets[faces]) as usize != corners {
        return Ok(None);
    }
    // The first offset is zero and the last is `corners`. A valid increasing
    // sequence is therefore nonnegative, and each pair can be checked
    // independently using the same-width lanes.
    let Ok(limit) = u32::try_from(corners) else { return Ok(None) };
    if !offsets[..faces].chunks(1024).zip(offsets[1..].chunks(1024)).all(|(left, right)| {
        left.iter().zip(right).fold(true, |ok, (&start, &end)| {
            let (start, end) = (u32::from_le_bytes(start), u32::from_le_bytes(end));
            ok & (end <= limit) & (end >= 3) & (start <= end.wrapping_sub(3))
        })
    }) {
        return Ok(None);
    }
    // In the split-normal reader each paired edge links next(a) -> b and
    // next(b) -> a. Each corner can occur on only one paired edge, and next
    // is a permutation over the validated faces. The links are disjoint
    // paths/cycles, so their traversal cannot encounter an invalid fan.
    // Rendering additionally requires normals for a nondegenerate triangle.
    Ok((!flat || has_distinct_face(corner_vertices, offsets)).then_some(custom_normals))
}

// Implement only native-layout numeric types with no invalid bit patterns.
trait PackedElement: bytemuck::Pod {
    fn read_packed(bytes: &[u8], count: usize) -> Result<Vec<Self>>;
}

macro_rules! packed_element {
    ($t:ty, $n:expr, $decode:expr) => {
        impl PackedElement for $t {
            fn read_packed(bytes: &[u8], count: usize) -> Result<Vec<Self>> {
                let mut out = vec_capacity(count)?;
                // Fixed-width loads and stores, with no per-element length checks.
                out.extend(bytes.as_chunks::<$n>().0.iter().copied().map($decode));
                Ok(out)
            }
        }
    };
}

packed_element!(i32, 4, i32::from_le_bytes);
packed_element!(f32, 4, f32::from_le_bytes);
packed_element!([i16; 2], 4, |b: [u8; 4]| {
    let [[a, b], [c, d]] = *b.as_chunks::<2>().0.first_chunk::<2>().unwrap();
    [i16::from_le_bytes([a, b]), i16::from_le_bytes([c, d])]
});
packed_element!([i32; 2], 8, |b: [u8; 8]| {
    b.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(i32::from_le_bytes)
});
packed_element!([f32; 2], 8, |b: [u8; 8]| {
    b.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(f32::from_le_bytes)
});
packed_element!([f32; 3], 12, |b: [u8; 12]| {
    b.as_chunks::<4>().0.first_chunk::<3>().unwrap().map(f32::from_le_bytes)
});
packed_element!([f32; 4], 16, |b: [u8; 16]| {
    b.as_chunks::<4>().0.first_chunk::<4>().unwrap().map(f32::from_le_bytes)
});

impl<T: PackedElement> MeshColumn<T> {
    fn from_packed(id: Value<'_>, ptr: u64, bytes: &[u8]) -> Option<Self> {
        if bytes.is_empty() { return Some(Self::default()); }
        if !cfg!(target_endian = "little") || !bytes.as_ptr().cast::<T>().is_aligned() {
            return None;
        }
        let payload = id.file().retain_local_payload(id.old(), ptr)?.slice(0..bytes.len())?;
        // Owner relocations and independently materialized pages may resolve
        // to a different block. Share only the exact validated address.
        if payload.as_ptr() != bytes.as_ptr() {
            return None;
        }
        bytemuck::try_cast_slice::<u8, T>(&payload).ok()?;
        Some(Self(Some(ColumnData::Packed(Arc::new(payload), bytemuck::cast_slice::<u8, T>))))
    }
}

fn decode_mesh_column<T: PackedElement>(
    id: Value<'_>, attr: &RawAttr<'_>, expected: Option<usize>, decode: impl Fn(&[u8]) -> Result<T>,
) -> Result<MeshColumn<T>> {
    if !attr.single && attr.stride == size_of::<T>()
        && let Some(bytes) = attr.len(expected)?.checked_mul(attr.stride).and_then(|len| attr.bytes.get(..len))
        && let Some(column) = MeshColumn::from_packed(id, attr.old, bytes)
    {
        return Ok(column);
    }
    decode_packed_attr(attr, expected, decode).map(Into::into)
}

fn decode_packed_attr<T: PackedElement>(
    attr: &RawAttr<'_>, expected: Option<usize>, decode: impl Fn(&[u8]) -> Result<T>,
) -> Result<Vec<T>> {
    if !attr.single && attr.stride == std::mem::size_of::<T>() {
        let len = attr.len(expected)?;
        if len <= attr.count
            && let Some(column) = len.checked_mul(attr.stride).and_then(|end| attr.bytes.get(..end))
        {
            return T::read_packed(column, len);
        }
    }
    decode_attr(attr, expected, decode)
}

fn decode_attr<T>(
    attr: &RawAttr<'_>,
    expected: Option<usize>,
    decode: impl Fn(&[u8]) -> Result<T>,
) -> Result<Vec<T>> {
    let count = attr.len(expected)?;
    let mut out = vec_capacity(count)?;
    // A complete stored column needs one range check, not one per element.
    let column = (!attr.single && attr.stride != 0 && count <= attr.count)
        .then(|| count.checked_mul(attr.stride).and_then(|end| attr.bytes.get(..end)))
        .flatten();
    if let Some(column) = column {
        for element in column.chunks_exact(attr.stride) {
            out.push(decode(element)?);
        }
        return Ok(out);
    }
    for index in 0..count {
        out.push(decode(attr.elem(index)?)?);
    }
    Ok(out)
}

fn decode_f32<const N: usize>(bytes: &[u8]) -> Result<[f32; N]> {
    let need = N.checked_mul(4).ok_or(Error::Invalid("mesh too large"))?;
    if bytes.len() < need {
        return Err(Error::Invalid("truncated float data"));
    }
    let mut out = [0f32; N];
    for (index, slot) in out.iter_mut().enumerate() {
        *slot = f32_at(bytes, index * 4)?;
    }
    Ok(out)
}

fn slice_at(bytes: &[u8], start: usize, len: usize) -> Result<&[u8]> {
    let end = start
        .checked_add(len)
        .ok_or(Error::Invalid("mesh offset overflow"))?;
    bytes
        .get(start..end)
        .ok_or(Error::Invalid("truncated mesh data"))
}

fn i16_at(bytes: &[u8], at: usize) -> Result<i16> {
    let raw: [u8; 2] = slice_at(bytes, at, 2)?
        .try_into()
        .map_err(|_| Error::Invalid("truncated mesh data"))?;
    Ok(i16::from_le_bytes(raw))
}

fn u32_at(bytes: &[u8], at: usize) -> Result<u32> {
    let raw: [u8; 4] = slice_at(bytes, at, 4)?
        .try_into()
        .map_err(|_| Error::Invalid("truncated mesh data"))?;
    Ok(u32::from_le_bytes(raw))
}

fn i32_at(bytes: &[u8], at: usize) -> Result<i32> {
    Ok(u32_at(bytes, at)? as i32)
}

fn u64_at(bytes: &[u8], at: usize) -> Result<u64> {
    let raw: [u8; 8] = slice_at(bytes, at, 8)?
        .try_into()
        .map_err(|_| Error::Invalid("truncated mesh data"))?;
    Ok(u64::from_le_bytes(raw))
}

fn i64_at(bytes: &[u8], at: usize) -> Result<i64> {
    Ok(u64_at(bytes, at)? as i64)
}

fn f32_at(bytes: &[u8], at: usize) -> Result<f32> {
    let raw: [u8; 4] = slice_at(bytes, at, 4)?
        .try_into()
        .map_err(|_| Error::Invalid("truncated mesh data"))?;
    Ok(f32::from_le_bytes(raw))
}

fn vec_capacity<T>(count: usize) -> Result<Vec<T>> {
    let mut out = Vec::new();
    out.try_reserve_exact(count)
        .map_err(|_| Error::Invalid("mesh too large"))?;
    Ok(out)
}

fn filled_vec<T: Clone>(value: T, count: usize) -> Result<Vec<T>> {
    let mut out = vec_capacity(count)?;
    out.resize(count, value);
    Ok(out)
}
