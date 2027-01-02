//! Native mesh geometry reads, rewrites and BMesh operations.
//!
//! Geometry replacement rebuilds the 5.3 AttributeStorage graph with fresh
//! DATA blocks while preserving the Mesh ID, its material slots, UV name
//! pointers and every unrelated attribute whose domain still matches. Features
//! that cannot be rewritten losslessly (shape keys, legacy CustomData layers,
//! or attributes whose element count would change) are refused before editing.

use super::{Edit, Handle, Key, Kind, MeshAttributeDomain, NativeEngine, Result, ShimError};
use crate::blend_bridge::modifiers::DirectModifier;
use ba_blend::{Blend, Endian, Header, Value, codec::BlockPayload};
use glam::{Vec2, Vec3};
use rustc_hash::FxHashMap;
use serde_json::{Value as Json, json};
use std::{borrow::Cow, collections::{HashMap, HashSet, VecDeque}};

mod live;
pub(super) use live::LiveMesh;
pub use live::MeshPatch;
mod script_bmesh;
pub use script_bmesh::ColumnBMesh;
mod local;
mod validate;
mod quadriflow;
mod remesh_attributes;
pub use quadriflow::{QuadRemeshOptions, QuadRemeshOutcome};

const CD_MDEFORMVERT: i64 = 2;
const DT_BOOL: i16 = 0;
const DT_INT16_2D: i16 = 2;
const DT_INT32: i16 = 3;
const DT_INT32_2D: i16 = 4;
const DT_FLOAT: i16 = 5;
const DT_FLOAT2: i16 = 6;
const DT_FLOAT3: i16 = 7;
const DT_COLOR_BYTE: i16 = 9;
const DT_COLOR_FLOAT: i16 = 10;

const DOMAIN_POINT: i8 = 0;
const DOMAIN_EDGE: i8 = 1;
const DOMAIN_FACE: i8 = 2;
const DOMAIN_CORNER: i8 = 3;

/// Validated polygon geometry used to replace a mesh's topology and layers.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct MeshGeometry {
    pub positions: Vec<[f32; 3]>,
    pub edges: Vec<[i32; 2]>,
    pub face_offsets: Vec<i32>,
    pub corner_verts: Vec<i32>,
    pub uvs: Vec<[f32; 2]>,
    pub material_indices: Vec<i32>,
    pub sharp_face: Vec<bool>,
    pub sharp_edge: Vec<bool>,
}

impl MeshGeometry {
    pub(super) fn from_blend(mesh: &ba_blend::mesh::Mesh) -> Self {
        Self {
            positions: mesh.positions.to_vec(),
            edges: mesh.edges.to_vec(),
            face_offsets: mesh.face_offsets.to_vec(),
            corner_verts: mesh.corner_verts.to_vec(),
            uvs: mesh.uvs.as_ref().to_vec(),
            material_indices: mesh.material_indices.to_vec(),
            sharp_face: mesh.sharp_face.to_vec(),
            sharp_edge: mesh.sharp_edge.to_vec(),
        }
    }
}

/// Owned import columns with topology and layer bounds checked off the edit thread.
pub struct ImportGeometry(BuiltGeometry<'static>);

impl ImportGeometry {
    pub fn prepare(geometry: MeshGeometry, slots: usize) -> Result<Self> {
        super::shader_slots::validate_import_slots(slots)?;
        build_geometry(geometry, slots as i64, EdgeOrder::FaceLoops, None).map(Self)
    }
}

struct BuiltGeometry<'a> {
    bounded_positions: bool,
    positions: Cow<'a, [[f32; 3]]>,
    edges: Cow<'a, [[i32; 2]]>,
    corner_verts: Cow<'a, [i32]>,
    corner_edges: Cow<'a, [i32]>,
    face_offsets: Cow<'a, [i32]>,
    face_count: usize,
    uvs: Cow<'a, [[f32; 2]]>,
    material_indices: Cow<'a, [i32]>,
    sharp_face: Cow<'a, [bool]>,
    sharp_edge: Cow<'a, [bool]>,
}

impl BuiltGeometry<'_> {
    fn counts(&self) -> [usize; 4] {
        [
            self.positions.len(),
            self.edges.len(),
            self.face_count,
            self.corner_verts.len(),
        ]
    }
}

struct AttrSchema {
    header: Header,
    attr_size: usize,
    attr_name: usize,
    attr_type: usize,
    attr_domain: usize,
    attr_storage: usize,
    attr_data: usize,
    array_size: usize,
    array_data: usize,
    array_len: usize,
    array_single: usize,
    single_size: usize,
    single_data: usize,
}

fn schema_field(dna: &ba_blend::Dna, sdna: usize, name: &str) -> Result<usize> {
    dna.field(sdna, name)
        .map(|field| field.offset)
        .ok_or_else(|| ShimError::unsupported(format!("blend schema has no field {name}")))
}

fn attr_schema(doc: &Blend<'_>) -> Result<AttrSchema> {
    let dna = doc.dna();
    let header = doc.header();
    let attr = dna
        .find("Attribute")
        .ok_or_else(|| ShimError::unsupported("blend schema has no Attribute type"))?;
    let array = dna
        .find("AttributeArray")
        .ok_or_else(|| ShimError::unsupported("blend schema has no AttributeArray type"))?;
    let single = dna
        .find("AttributeSingle")
        .ok_or_else(|| ShimError::unsupported("blend schema has no AttributeSingle type"))?;
    let struct_size = |sdna: usize| {
        dna.structure(sdna)
            .map(|structure| structure.size)
            .ok_or_else(|| ShimError::unsupported("blend schema has an invalid structure"))
    };
    Ok(AttrSchema {
        header,
        attr_size: struct_size(attr)?,
        attr_name: schema_field(dna, attr, "name")?,
        attr_type: schema_field(dna, attr, "data_type")?,
        attr_domain: schema_field(dna, attr, "domain")?,
        attr_storage: schema_field(dna, attr, "storage_type")?,
        attr_data: schema_field(dna, attr, "data")?,
        array_size: struct_size(array)?,
        array_data: schema_field(dna, array, "data")?,
        array_len: schema_field(dna, array, "size")?,
        array_single: schema_field(dna, array, "is_single")?,
        single_size: struct_size(single)?,
        single_data: schema_field(dna, single, "data")?,
    })
}

fn read_ptr(bytes: &[u8], offset: usize, header: Header) -> Result<u64> {
    let width = header.pointer_size;
    let raw = bytes
        .get(offset..offset + width)
        .ok_or_else(|| ShimError::invalid("attribute pointer outside record"))?;
    Ok(match (width, header.endian) {
        (4, Endian::Little) => u32::from_le_bytes(raw.try_into().unwrap()) as u64,
        (4, Endian::Big) => u32::from_be_bytes(raw.try_into().unwrap()) as u64,
        (_, Endian::Little) => u64::from_le_bytes(raw.try_into().unwrap()),
        (_, Endian::Big) => u64::from_be_bytes(raw.try_into().unwrap()),
    })
}

fn read_i64(bytes: &[u8], offset: usize, header: Header) -> Result<i64> {
    let raw: [u8; 8] = bytes
        .get(offset..offset + 8)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| ShimError::invalid("attribute size outside record"))?;
    Ok(match header.endian {
        Endian::Little => i64::from_le_bytes(raw),
        Endian::Big => i64::from_be_bytes(raw),
    })
}

fn read_i16(bytes: &[u8], offset: usize, header: Header) -> Result<i16> {
    let raw: [u8; 2] = bytes
        .get(offset..offset + 2)
        .and_then(|slice| slice.try_into().ok())
        .ok_or_else(|| ShimError::invalid("attribute type outside record"))?;
    Ok(match header.endian {
        Endian::Little => i16::from_le_bytes(raw),
        Endian::Big => i16::from_be_bytes(raw),
    })
}

fn put_ptr(bytes: &mut [u8], offset: usize, value: u64, header: Header) -> Result<()> {
    let width = header.pointer_size;
    let dst = bytes
        .get_mut(offset..offset + width)
        .ok_or_else(|| ShimError::invalid("attribute pointer outside record"))?;
    match (width, header.endian) {
        (4, Endian::Little) => dst.copy_from_slice(&(value as u32).to_le_bytes()),
        (4, Endian::Big) => dst.copy_from_slice(&(value as u32).to_be_bytes()),
        (_, Endian::Little) => dst.copy_from_slice(&value.to_le_bytes()),
        (_, Endian::Big) => dst.copy_from_slice(&value.to_be_bytes()),
    }
    Ok(())
}

fn put_i16(bytes: &mut [u8], offset: usize, value: i16, header: Header) -> Result<()> {
    let dst = bytes
        .get_mut(offset..offset + 2)
        .ok_or_else(|| ShimError::invalid("attribute type outside record"))?;
    match header.endian {
        Endian::Little => dst.copy_from_slice(&value.to_le_bytes()),
        Endian::Big => dst.copy_from_slice(&value.to_be_bytes()),
    }
    Ok(())
}

fn put_i64(bytes: &mut [u8], offset: usize, value: i64, header: Header) -> Result<()> {
    let dst = bytes
        .get_mut(offset..offset + 8)
        .ok_or_else(|| ShimError::invalid("attribute size outside record"))?;
    match header.endian {
        Endian::Little => dst.copy_from_slice(&value.to_le_bytes()),
        Endian::Big => dst.copy_from_slice(&value.to_be_bytes()),
    }
    Ok(())
}

fn encode_words<T: bytemuck::Pod>(values: &[T], endian: Endian) -> Vec<u8> {
    let mut out: Vec<u8> = bytemuck::cast_slice(values).to_vec();
    if matches!(endian, Endian::Little) != cfg!(target_endian = "little") {
        for word in out.as_chunks_mut::<4>().0 {
            word.reverse();
        }
    }
    out
}

fn encode_bools(values: &[bool]) -> Vec<u8> {
    values.iter().map(|&value| u8::from(value)).collect()
}

fn edge_key(a: i32, b: i32) -> (i32, i32) {
    if a < b { (a, b) } else { (b, a) }
}

/// Blender computes the edges of large meshes in per-thread vertex buckets.
fn calc_edges_partition_mask(geometry: &MeshGeometry) -> usize {
    if geometry.face_offsets.len() <= 1000 {
        return 0;
    }
    let threads = std::thread::available_parallelism().map_or(1, usize::from).min(8);
    (1 << threads.ilog2()) - 1
}

/// Chain edges into polylines in Blender's order: each starts at the last remaining edge and
/// grows at either end while a pass over the rest, last to first, finds a neighbour.
fn polylines(edges: Vec<[i32; 2]>) -> Vec<(VecDeque<i32>, bool)> {
    const NONE: usize = usize::MAX;
    let mut before: Vec<usize> = (0..edges.len()).map(|i| i.wrapping_sub(1)).collect();
    let mut after: Vec<usize> = (1..=edges.len()).collect();
    if let Some(last) = after.last_mut() { *last = NONE; }
    let mut tail = edges.len().wrapping_sub(1);
    let unlink = |i: usize, tail: &mut usize, before: &mut [usize], after: &mut [usize]| {
        let (p, n) = (before[i], after[i]);
        if p != NONE { after[p] = n; }
        if n != NONE { before[n] = p; } else { *tail = p; }
    };
    let mut paths = Vec::new();
    while tail != NONE {
        let [mut start, mut end] = edges[tail];
        let mut path = VecDeque::from([start, end]);
        unlink(tail, &mut tail, &mut before, &mut after);
        let mut grew = true;
        while grew {
            grew = false;
            let mut i = tail;
            while i != NONE {
                let previous = before[i];
                let [a, b] = edges[i];
                let joined = if a == end { end = b; path.push_back(end); true }
                    else if b == end { end = a; path.push_back(end); true }
                    else if a == start { start = b; path.push_front(start); true }
                    else if b == start { start = a; path.push_front(start); true }
                    else { false };
                if joined {
                    unlink(i, &mut tail, &mut before, &mut after);
                    grew = true;
                }
                i = previous;
            }
        }
        let cyclic = start == end;
        if cyclic { path.pop_back(); }
        paths.push((path, cyclic));
    }
    paths
}

#[derive(Clone, Copy)]
enum EdgeOrder {
    FaceLoops,
    PyData { partition_mask: usize },
}

/// Index at most eight edges per lower endpoint in packed row links. Extra
/// edges spill into the same table used by sparse and bucketed meshes.
struct LoopEdgeIndex {
    heads: Vec<i32>,
    next: Vec<i32>,
    spill: FxHashMap<u64, i32>,
}

enum VacantLoopEdge<'a> {
    Linked { head: &'a mut i32, next: &'a mut Vec<i32> },
    Hashed(std::collections::hash_map::VacantEntry<'a, u64, i32>),
}

impl VacantLoopEdge<'_> {
    fn insert(self, index: i32) {
        match self {
            Self::Linked { head, next } => {
                // Spilled rows have no links, but later linked rows still use
                // the original edge indices.
                next.resize(index as usize, -1);
                next.push(*head);
                *head = index;
            }
            Self::Hashed(entry) => { entry.insert(index); }
        }
    }
}

impl LoopEdgeIndex {
    fn new(points: usize, capacity: usize, compact: bool) -> Self {
        Self {
            heads: if compact { vec![-1; points] } else { Vec::new() },
            next: if compact { Vec::with_capacity(capacity) } else { Vec::new() },
            spill: FxHashMap::with_capacity_and_hasher(
                if compact { 0 } else { capacity }, Default::default(),
            ),
        }
    }

    fn entry(&mut self, a: i32, b: i32, edges: &[[i32; 2]]) -> std::result::Result<i32, VacantLoopEdge<'_>> {
        let (lo, hi) = edge_key(a, b);
        if let Some(head) = self.heads.get_mut(lo as usize) {
            let mut current = *head;
            for _ in 0..8 {
                if current < 0 {
                    return Err(VacantLoopEdge::Linked { head, next: &mut self.next });
                }
                let [x, y] = edges[current as usize];
                if x.max(y) == hi {
                    return Ok(current);
                }
                current = self.next[current as usize];
            }
        }
        let key = (lo as u64) << 32 | hi as u64;
        match self.spill.entry(key) {
            std::collections::hash_map::Entry::Occupied(entry) => Ok(*entry.get()),
            std::collections::hash_map::Entry::Vacant(entry) => Err(VacantLoopEdge::Hashed(entry)),
        }
    }

    fn seed(&mut self, edges: &[[i32; 2]]) -> bool {
        edges.iter().enumerate().all(|(row, &[a, b])| match self.entry(a, b, edges) {
            Ok(_) => false,
            Err(entry) => {
                entry.insert(row as i32);
                true
            }
        })
    }

    fn loop_edges(
        &mut self,
        edges: &mut Cow<'_, [[i32; 2]]>,
        offsets: &[i32],
        corners: &[i32],
        order: EdgeOrder,
    ) -> Result<Vec<i32>> {
        let pydata = matches!(order, EdgeOrder::PyData { .. });
        let partition_mask = match order {
            EdgeOrder::PyData { partition_mask } => partition_mask,
            EdgeOrder::FaceLoops => 0,
        };
        let old_edge_count = edges.len();
        // Each negative index stores a three-bit bucket and its rank.
        let bucketed = partition_mask != 0 && corners.len() <= (1 << 28);
        let mut buckets: [Vec<[i32; 2]>; 8] = Default::default();
        let mut generated = 0;
        let mut index_edge = |a, b| {
            let entry = match self.entry(a, b, edges) {
                Ok(index) => return Ok(index),
                Err(entry) => entry,
            };
            let edge = if pydata { [a.min(b), a.max(b)] } else { [a, b] };
            let index = if bucketed {
                if old_edge_count + generated >= i32::MAX as usize {
                    return Err(ShimError::range("too many edges"));
                }
                let bucket = edge[0] as usize & partition_mask;
                let rows = &mut buckets[bucket];
                let rank = (rows.len() << 3) | bucket;
                rows.push(edge);
                generated += 1;
                !(rank as i32)
            } else {
                if edges.len() >= i32::MAX as usize {
                    return Err(ShimError::range("too many edges"));
                }
                let index = edges.len() as i32;
                edges.to_mut().push(edge);
                index
            };
            entry.insert(index);
            Ok(index)
        };

        let mut indices = Vec::with_capacity(corners.len());
        for pair in offsets.windows(2) {
            let face = &corners[pair[0] as usize..pair[1] as usize];
            let first = face[0];
            let last = face[face.len() - 1];
            // from_pydata inserts the closing edge first, but it belongs to
            // the last loop in the face.
            let closing = if pydata { Some(index_edge(last, first)?) } else { None };
            for edge in face.windows(2) {
                indices.push(index_edge(edge[0], edge[1])?);
            }
            indices.push(match closing {
                Some(index) => index,
                None => index_edge(last, first)?,
            });
        }
        if generated != 0 {
            let mut starts = [0; 8];
            let ordered = edges.to_mut();
            ordered.reserve_exact(generated);
            for (bucket, mut part) in buckets.into_iter().enumerate() {
                starts[bucket] = ordered.len() as i32;
                ordered.append(&mut part);
            }
            use rayon::prelude::*;
            let resolve = |edge: &mut i32| {
                if *edge < 0 {
                    let key = !*edge;
                    *edge = starts[key as usize & 7] + (key >> 3);
                }
            };
            if indices.len() > 256 * 1024 {
                indices.par_iter_mut().with_min_len(128 * 1024).for_each(resolve);
            } else {
                indices.iter_mut().for_each(resolve);
            }
        } else if !bucketed && partition_mask != 0 && edges.len() > old_edge_count {
            partition_pydata_edges(&mut edges.to_mut()[old_edge_count..], &mut indices, old_edge_count, partition_mask);
        }
        Ok(indices)
    }
}

/// Reserve output space when there is no explicit edge prefix to borrow.
fn fresh_loop_edges(points: usize, offsets: &[i32], corners: &[i32]) -> Result<(Vec<[i32; 2]>, Vec<i32>)> {
    let capacity = (corners.len() / 2).min(points.saturating_mul(3));
    let mut edges = Cow::Owned(Vec::with_capacity(capacity));
    let loops = LoopEdgeIndex::new(points, capacity, true)
        .loop_edges(&mut edges, offsets, corners, EdgeOrder::FaceLoops)?;
    Ok((edges.into_owned(), loops))
}

enum GeometryInput<'a> {
    Borrowed(&'a MeshGeometry),
    Owned(MeshGeometry),
}

impl<'a> From<&'a MeshGeometry> for GeometryInput<'a> {
    fn from(geometry: &'a MeshGeometry) -> Self { Self::Borrowed(geometry) }
}

impl From<MeshGeometry> for GeometryInput<'_> {
    fn from(geometry: MeshGeometry) -> Self { Self::Owned(geometry) }
}

fn build_geometry<'a>(
    input: impl Into<GeometryInput<'a>>,
    material_slots: i64,
    edge_order: EdgeOrder,
    evaluated_edges: Option<&'a [i32]>,
) -> Result<BuiltGeometry<'a>> {
    let _phase = super::file_phase("mesh.columns");
    let (positions, mut edges, face_offsets, corner_verts, uvs, material_indices, sharp_face, sharp_edge) =
        match input.into() {
            GeometryInput::Borrowed(g) => (
                Cow::Borrowed(g.positions.as_slice()), Cow::Borrowed(g.edges.as_slice()),
                Cow::Borrowed(g.face_offsets.as_slice()), Cow::Borrowed(g.corner_verts.as_slice()),
                Cow::Borrowed(g.uvs.as_slice()), Cow::Borrowed(g.material_indices.as_slice()),
                Cow::Borrowed(g.sharp_face.as_slice()), Cow::Borrowed(g.sharp_edge.as_slice()),
            ),
            GeometryInput::Owned(g) => (
                Cow::Owned(g.positions), Cow::Owned(g.edges), Cow::Owned(g.face_offsets),
                Cow::Owned(g.corner_verts), Cow::Owned(g.uvs), Cow::Owned(g.material_indices),
                Cow::Owned(g.sharp_face), Cow::Owned(g.sharp_edge),
            ),
        };
    let n = positions.len();
    if n > i32::MAX as usize
        || corner_verts.len() > i32::MAX as usize
        || edges.len() > i32::MAX as usize
    {
        return Err(ShimError::range("mesh exceeds index limits"));
    }
    let mut bounded_positions = true;
    let mut largest = 0f32;
    for &value in positions.iter().flatten() {
        bounded_positions &= crate::blend_bridge::safe_local_position(value);
        largest = largest.max(value.abs());
        if !value.is_finite() {
            return Err(ShimError::value("non-finite vertex position"));
        }
    }
    // The general bound holds for a face of any size. A triangle's Newell sum
    // and its square stay far inside binary32 up to a much larger one, which
    // world-space parts of a large scene need.
    bounded_positions |= largest <= 1e6
        && face_offsets.windows(2).all(|face| face[1] - face[0] == 3);
    if uvs.iter().flatten().any(|v| !v.is_finite()) {
        return Err(ShimError::value("non-finite uv"));
    }

    let pydata = matches!(edge_order, EdgeOrder::PyData { .. });
    let supplied = evaluated_edges.is_some();
    let expected_edges = if !supplied {
        edges.len().max((corner_verts.len() / 2).min(n.saturating_mul(3)))
    } else {
        edges.len()
    };
    // Do not size vertex heads by a large point domain with few edges. A
    // bucketed PyData row has no final edge index until the buckets merge.
    let compact = n <= if edges.is_empty() {
        corner_verts.len()
    } else {
        edges.len().saturating_mul(2)
    };
    let partitioned = matches!(edge_order, EdgeOrder::PyData { partition_mask } if partition_mask != 0);
    let new_lookup = || LoopEdgeIndex::new(n, expected_edges, compact && !partitioned);
    // A valid supplied corner-edge column needs only duplicate checking.
    let mut edge_lookup = (!supplied && !edges.is_empty()).then(new_lookup);
    // Blender's from_pydata recalculates edges when faces are given, which drops
    // repeated and zero-length input edges.
    let repair = pydata && face_offsets.len() > 1;
    let mut kept: Option<Vec<[i32; 2]>> = None;
    for (index, &[a, b]) in edges.iter().enumerate() {
        if a < 0 || b < 0 || a as usize >= n || b as usize >= n {
            return Err(ShimError::value("edge vertex index out of range"));
        }
        let dropped = if repair && a == b {
            true
        } else if let Some(lookup) = &mut edge_lookup {
            let prefix = kept.as_deref().unwrap_or(&edges[..index]);
            match lookup.entry(a, b, prefix) {
                Ok(_) if repair => true,
                Ok(_) => return Err(ShimError::value("duplicate edge")),
                Err(entry) => {
                    entry.insert(prefix.len() as i32);
                    false
                }
            }
        } else {
            false
        };
        if dropped {
            kept.get_or_insert_with(|| edges[..index].to_vec());
        } else if let Some(kept) = &mut kept {
            kept.push([a, b]);
        }
    }
    if let Some(kept) = kept {
        edges = Cow::Owned(kept);
    }
    if supplied && !edges.is_empty() {
        // With a supplied column all endpoints are checked before duplicates,
        // and PyData still rejects duplicate explicit pairs after removing self-edges.
        let duplicate = if compact {
            has_duplicate_edge(&edges, n)
        } else {
            !edge_lookup.insert(new_lookup()).seed(&edges)
        };
        if duplicate {
            return Err(ShimError::value("duplicate edge"));
        }
    }

    let corner_count = corner_verts.len();
    let face_count = if face_offsets.is_empty() {
        if corner_count != 0 {
            return Err(ShimError::value("missing face offsets"));
        }
        0
    } else {
        if face_offsets.iter().any(|&offset| offset < 0) {
            return Err(ShimError::value("negative face offset"));
        }
        if face_offsets[0] != 0
            || usize::try_from(*face_offsets.last().unwrap()).unwrap_or(usize::MAX) != corner_count
        {
            return Err(ShimError::value("invalid face offsets"));
        }
        for pair in face_offsets.windows(2) {
            if pair[1] < pair[0] || pair[1] - pair[0] < 3 {
                return Err(ShimError::value("invalid face offset span"));
            }
        }
        face_offsets.len() - 1
    };
    if face_count > i32::MAX as usize {
        return Err(ShimError::range("too many faces"));
    }
    if !material_indices.is_empty() && material_indices.len() != face_count {
        return Err(ShimError::value(
            "material index count does not match faces",
        ));
    }
    if !sharp_face.is_empty() && sharp_face.len() != face_count {
        return Err(ShimError::value("sharp face count does not match faces"));
    }
    if !uvs.is_empty() && uvs.len() != corner_count {
        return Err(ShimError::value("uv count does not match corner count"));
    }
    for &vertex in corner_verts.iter() {
        if vertex < 0 || vertex as usize >= n {
            return Err(ShimError::value("corner vertex index out of range"));
        }
    }
    let slots = material_slots.max(0);
    for &index in material_indices.iter() {
        if index < 0 || (slots == 0 && index != 0) || (slots > 0 && i64::from(index) >= slots) {
            return Err(ShimError::range("material slot index out of range"));
        }
    }

    let face_offsets = if face_count == 0 { Cow::Borrowed(&[][..]) } else { face_offsets };

    let old_edge_count = edges.len();
    let evaluated_edges = evaluated_edges.filter(|indices| {
        // The edge domain above is unique. Matching both endpoints is enough
        // to prove this column equals the one the writer would build.
        indices.len() == corner_count && face_offsets.windows(2).all(|pair| {
            let span = pair[0] as usize..pair[1] as usize;
            let face = &corner_verts[span.clone()];
            face.iter().zip(face.iter().cycle().skip(1)).zip(&indices[span]).all(
                |((&a, &b), &e)| edges.get(e as usize).is_some_and(|&[u, v]| {
                    (a == u && b == v) || (a == v && b == u)
                }),
            )
        })
    });
    let corner_edges = if let Some(indices) = evaluated_edges {
        Cow::Borrowed(indices)
    } else if corner_count == 0 {
        Cow::Owned(Vec::new())
    } else if !pydata && edges.is_empty() && compact {
        let (found, indices) = fresh_loop_edges(n, &face_offsets, &corner_verts)?;
        edges = Cow::Owned(found);
        Cow::Owned(indices)
    } else {
        let mut lookup = edge_lookup.unwrap_or_else(|| {
            let mut lookup = new_lookup();
            let unique = lookup.seed(&edges);
            debug_assert!(unique, "the explicit edge domain was checked above");
            lookup
        });
        Cow::Owned(lookup.loop_edges(&mut edges, &face_offsets, &corner_verts, edge_order)?)
    };
    let sharp_edge = if sharp_edge.is_empty() || sharp_edge.len() == edges.len() {
        sharp_edge
    } else if sharp_edge.len() == old_edge_count {
        let mut flags = sharp_edge;
        flags.to_mut().resize(edges.len(), false);
        flags
    } else {
        return Err(ShimError::value("sharp edge count does not match edges"));
    };

    Ok(BuiltGeometry {
        bounded_positions,
        positions,
        edges,
        corner_verts,
        corner_edges,
        face_offsets,
        face_count,
        uvs,
        material_indices,
        sharp_face,
        sharp_edge,
    })
}

/// Whether two edges, with vertices below `vertices`, join the same pair. Vertex
/// numbers are local, so grouping by the lower one stays in cache.
fn has_duplicate_edge(edges: &[[i32; 2]], vertices: usize) -> bool {
    let mut starts = vec![0usize; vertices + 1];
    for &[a, b] in edges {
        starts[a.min(b) as usize] += 1;
    }
    let mut total = 0;
    for end in &mut starts {
        total += *end;
        *end = total;
    }
    // Filling each group from its end leaves `starts` at the group starts.
    let mut others = vec![0; edges.len()];
    for &[a, b] in edges {
        let at = &mut starts[a.min(b) as usize];
        *at -= 1;
        others[*at] = a.max(b);
    }
    starts.windows(2).any(|group| {
        let group = &mut others[group[0]..group[1]];
        group.sort_unstable();
        group.windows(2).any(|pair| pair[0] == pair[1])
    })
}

#[cfg(test)]
#[test]
fn duplicate_edges_are_found_in_either_direction() {
    assert!(!has_duplicate_edge(&[[0, 1], [1, 2], [2, 0], [0, 3]], 4));
    assert!(has_duplicate_edge(&[[0, 1], [2, 3], [1, 0]], 4));
}

fn partition_pydata_edges(edges: &mut [[i32; 2]], loops: &mut [i32], prefix: usize, mask: usize) {
    use rayon::prelude::*;

    const CHUNK: usize = 128 * 1024;
    let partition = |e: [i32; 2]| e[0] as usize & mask;
    let count = |chunk: &[[i32; 2]]| {
        let mut counts = [0; 8];
        for &edge in chunk { counts[partition(edge)] += 1; }
        counts
    };
    let mut ordered = vec![[0; 2]; edges.len()];
    let mut remap = vec![0; edges.len()];
    if edges.len() <= CHUNK {
        let counts = count(edges);
        let mut next = [0; 8];
        for i in 1..next.len() { next[i] = next[i - 1] + counts[i - 1]; }
        for (&edge, dst) in edges.iter().zip(&mut remap) {
            let i = &mut next[partition(edge)];
            ordered[*i] = edge;
            *dst = (prefix + *i) as i32;
            *i += 1;
        }
        for edge in loops {
            if *edge as usize >= prefix { *edge = remap[*edge as usize - prefix]; }
        }
    } else {
        // Prefix sums give each worker a disjoint slice of each bucket.
        // Keeping chunk order in the prefix scan preserves insertion order.
        let counts = edges.par_chunks(CHUNK).map(count).collect::<Vec<_>>();
        let mut totals = [0; 8];
        for counts in &counts {
            for (total, n) in totals.iter_mut().zip(counts) { *total += n; }
        }
        let mut offset = prefix;
        let mut remaining = ordered.as_mut_slice();
        let mut buckets: [(_, _); 8] = std::array::from_fn(|i| {
            let (bucket, rest) = std::mem::take(&mut remaining).split_at_mut(totals[i]);
            remaining = rest;
            let start = offset;
            offset += totals[i];
            (bucket, start)
        });
        let destinations = counts.into_iter().map(|counts| {
            std::array::from_fn::<_, 8, _>(|i| {
                let (bucket, offset) = &mut buckets[i];
                let (span, rest) = std::mem::take(bucket).split_at_mut(counts[i]);
                *bucket = rest;
                let start = *offset;
                *offset += counts[i];
                (span, start)
            })
        }).collect::<Vec<_>>();
        edges.par_chunks(CHUNK).zip(remap.par_chunks_mut(CHUNK)).zip(destinations)
            .for_each(|((edges, remap), mut destinations)| {
                let mut next = [0; 8];
                for (&edge, dst) in edges.iter().zip(remap) {
                    let bucket = partition(edge);
                    let (span, start) = &mut destinations[bucket];
                    let i = &mut next[bucket];
                    span[*i] = edge;
                    *dst = (*start + *i) as i32;
                    *i += 1;
                }
            });
        loops.par_chunks_mut(CHUNK).for_each(|chunk| {
            for edge in chunk {
                if *edge as usize >= prefix { *edge = remap[*edge as usize - prefix]; }
            }
        });
    }
    edges.copy_from_slice(&ordered);
}

struct OldAttr {
    name: String,
    data_type: i16,
    domain: i8,
    storage_type: i8,
    record: Vec<u8>,
    name_ptr: u64,
    data_ptr: u64,
    values_ptr: u64,
    array_size: i64,
    is_single: bool,
    known: bool,
}

impl OldAttr {
    fn refs(&self) -> impl Iterator<Item = u64> + '_ {
        [self.name_ptr, self.data_ptr, self.values_ptr]
            .into_iter()
            .filter(|&address| address != 0)
    }

    fn is_core(&self) -> bool {
        matches!(
            (self.name.as_str(), self.domain, self.data_type),
            ("position", DOMAIN_POINT, DT_FLOAT3)
                | (".edge_verts", DOMAIN_EDGE, DT_INT32_2D)
                | (".corner_vert", DOMAIN_CORNER, DT_INT32)
                | (".corner_edge", DOMAIN_CORNER, DT_INT32)
        )
    }
}

fn is_transient_selection(attr: &OldAttr) -> bool {
    matches!(
        (attr.name.as_str(), attr.domain, attr.data_type),
        (".select_vert", DOMAIN_POINT, DT_BOOL)
            | (".select_edge", DOMAIN_EDGE, DT_BOOL)
            | (".select_poly", DOMAIN_FACE, DT_BOOL)
            | (".uv_select_vert", DOMAIN_CORNER, DT_BOOL)
            | (".uv_select_edge", DOMAIN_CORNER, DT_BOOL)
            | (".uv_select_face", DOMAIN_FACE, DT_BOOL)
    )
}

struct UvPointers {
    active: u64,
    default: u64,
    stencil: u64,
    clone: u64,
    active_name: String,
    default_name: String,
}

struct Inspect {
    attrs: Vec<OldAttr>,
    array_old: u64,
    uv: UvPointers,
}

fn inspect_attrs(me: Value<'_>, schema: &AttrSchema) -> Result<Inspect> {
    let uv = UvPointers {
        active: me.ptr("active_uv_map_attribute"),
        default: me.ptr("default_uv_map_attribute"),
        stencil: me.ptr("stencil_uv_map_attribute"),
        clone: me.ptr("clone_uv_map_attribute"),
        active_name: me.string("active_uv_map_attribute").to_owned(),
        default_name: me.string("default_uv_map_attribute").to_owned(),
    };
    let count = me.int("attribute_storage.dna_attributes_num");
    if count < 0 {
        return Err(ShimError::invalid("negative mesh attribute count"));
    }
    let count = usize::try_from(count).map_err(|_| ShimError::range("mesh attribute count"))?;
    let array_old = me.ptr("attribute_storage.dna_attributes");
    if count == 0 {
        return Ok(Inspect {
            attrs: Vec::new(),
            array_old,
            uv,
        });
    }
    let payload = me
        .local_payload(array_old)
        .ok_or_else(|| ShimError::invalid("missing mesh attribute array"))?;
    let needed = count
        .checked_mul(schema.attr_size)
        .ok_or_else(|| ShimError::range("mesh attribute array size"))?;
    let payload = payload
        .get(..needed)
        .ok_or_else(|| ShimError::invalid("truncated mesh attribute array"))?;
    let mut attrs = Vec::with_capacity(count);
    for index in 0..count {
        let start = index * schema.attr_size;
        let record = payload[start..start + schema.attr_size].to_vec();
        let name_ptr = read_ptr(&record, schema.attr_name, schema.header)?;
        let name = if name_ptr == 0 {
            String::new()
        } else {
            let bytes = me
                .local_payload(name_ptr)
                .ok_or_else(|| ShimError::invalid("missing mesh attribute name"))?;
            let end = bytes
                .iter()
                .position(|&byte| byte == 0)
                .unwrap_or(bytes.len());
            std::str::from_utf8(&bytes[..end])
                .map_err(|_| ShimError::invalid("invalid mesh attribute name"))?
                .to_owned()
        };
        let data_type = read_i16(&record, schema.attr_type, schema.header)?;
        let domain = record[schema.attr_domain] as i8;
        let storage_type = record[schema.attr_storage] as i8;
        let data_ptr = read_ptr(&record, schema.attr_data, schema.header)?;
        let (values_ptr, array_size, is_single, known) = match storage_type {
            0 => {
                if data_ptr == 0 {
                    return Err(ShimError::invalid("missing mesh attribute storage"));
                }
                let bytes = me
                    .local_payload(data_ptr)
                    .ok_or_else(|| ShimError::invalid("missing mesh attribute array"))?;
                if bytes.len() < schema.array_size {
                    return Err(ShimError::invalid("truncated attribute array record"));
                }
                let values = read_ptr(bytes, schema.array_data, schema.header)?;
                let size = read_i64(bytes, schema.array_len, schema.header)?;
                let single = bytes[schema.array_single] != 0;
                (values, size, single, true)
            }
            1 => {
                if data_ptr == 0 {
                    return Err(ShimError::invalid("missing mesh attribute storage"));
                }
                let bytes = me
                    .local_payload(data_ptr)
                    .ok_or_else(|| ShimError::invalid("missing mesh attribute single"))?;
                if bytes.len() < schema.single_size {
                    return Err(ShimError::invalid("truncated attribute single record"));
                }
                let values = read_ptr(bytes, schema.single_data, schema.header)?;
                (values, 1, true, true)
            }
            _ => (0, -1, false, false),
        };
        attrs.push(OldAttr {
            name,
            data_type,
            domain,
            storage_type,
            record,
            name_ptr,
            data_ptr,
            values_ptr,
            array_size,
            is_single,
            known,
        });
    }
    Ok(Inspect {
        attrs,
        array_old,
        uv,
    })
}

fn require_modern_mesh(doc: &Blend<'_>, me: Value<'_>) -> Result<AttrSchema> {
    if me.ty() != "Mesh" {
        return Err(ShimError::invalid("expected a Mesh datablock"));
    }
    if me.field("attribute_storage").is_none() {
        return Err(ShimError::unsupported(
            "mesh rewrite requires Blender 5.3 AttributeStorage",
        ));
    }
    attr_schema(doc)
}

fn vdata_only_holds_weights(me: Value<'_>) -> Result<bool> {
    let Some(custom) = me.field("vdata") else {
        return Ok(true);
    };
    let raw_count = custom.int("totlayer");
    let layers = custom.ptr("layers");
    if raw_count <= 0 {
        return Ok(layers == 0);
    }
    let count =
        usize::try_from(raw_count).map_err(|_| ShimError::invalid("negative layer count"))?;
    if layers == 0 {
        return Ok(false);
    }
    let block = me
        .local_block_meta(layers)
        .ok_or_else(|| ShimError::removed("missing custom data layers"))?;
    if block.sdna != 0 {
        for layer in custom.array("layers").take(count) {
            if layer.int("type") != CD_MDEFORMVERT {
                return Ok(false);
            }
        }
        return Ok(true);
    }
    let dna = me.file().dna();
    let layer_sdna = dna
        .find("CustomDataLayer")
        .ok_or_else(|| ShimError::unsupported("missing SDNA type CustomDataLayer"))?;
    let layer_size = dna
        .structure(layer_sdna)
        .ok_or_else(|| ShimError::unsupported("missing SDNA structure CustomDataLayer"))?
        .size;
    let type_offset = dna
        .field(layer_sdna, "type")
        .map(|field| field.offset)
        .ok_or_else(|| ShimError::unsupported("missing SDNA field CustomDataLayer.type"))?;
    let bytes = me
        .local_payload(layers)
        .ok_or_else(|| ShimError::removed("missing custom data layers"))?;
    let header = me.header();
    for index in 0..count {
        let base = index
            .checked_mul(layer_size)
            .ok_or_else(|| ShimError::range("layer offset overflow"))?;
        let raw = bytes
            .get(base + type_offset..base + type_offset + 4)
            .and_then(|raw| <[u8; 4]>::try_from(raw).ok())
            .ok_or_else(|| ShimError::invalid("truncated custom data layer"))?;
        if i64::from(header.endian.u32(raw) as i32) != CD_MDEFORMVERT {
            return Ok(false);
        }
    }
    Ok(true)
}

fn require_rewritable_mesh(
    me: Value<'_>,
    new_counts: [usize; 4],
    preserve_bmesh_layers: bool,
) -> Result<()> {
    if !preserve_bmesh_layers && me.ptr("key") != 0 {
        return Err(ShimError::unsupported(
            "mesh rewrite does not support shape keys",
        ));
    }
    if ["mpoly", "mloop", "mvert", "medge"]
        .iter()
        .any(|field| me.ptr(field) != 0)
        || ["edata", "pdata", "ldata"].iter().any(|field| {
            me.field(field)
                .is_some_and(|custom| custom.int("totlayer") > 0 || custom.ptr("layers") != 0)
        })
    {
        return Err(ShimError::unsupported(
            "mesh rewrite does not support legacy CustomData layers",
        ));
    }
    let old_verts = me.int("totvert").max(0) as usize;
    let has_vdata = me
        .field("vdata")
        .is_some_and(|custom| custom.int("totlayer") > 0 || custom.ptr("layers") != 0);
    if has_vdata && !vdata_only_holds_weights(me)? {
        return Err(ShimError::unsupported(
            "mesh rewrite does not support legacy CustomData layers",
        ));
    }
    if !preserve_bmesh_layers {
        if (has_vdata || me.ptr("dvert") != 0) && new_counts[0] != old_verts {
            return Err(ShimError::unsupported(
                "mesh rewrite would not preserve vertex groups",
            ));
        }
        if me.list("vertex_group_names").next().is_some() && new_counts[0] != old_verts {
            return Err(ShimError::unsupported(
                "mesh rewrite would not preserve vertex groups",
            ));
        }
    }
    Ok(())
}

pub(super) enum ColumnBytes {
    Owned(Vec<u8>),
    Shared(BlockPayload),
}

impl From<Vec<u8>> for ColumnBytes {
    fn from(bytes: Vec<u8>) -> Self {
        Self::Owned(bytes)
    }
}

/// Keep an imported typed allocation as immutable bytes; the vector still
/// deallocates with its original layout and alignment.
struct WordBytes<T>(Vec<T>);

impl<T: bytemuck::Pod> std::ops::Deref for WordBytes<T> {
    type Target = [u8];

    fn deref(&self) -> &[u8] {
        bytemuck::cast_slice(&self.0)
    }
}

impl ColumnBytes {
    pub(super) fn from_words<T>(values: Cow<'_, [T]>, endian: Endian) -> Self
    where
        T: bytemuck::Pod + Send + Sync + std::panic::UnwindSafe + std::panic::RefUnwindSafe,
    {
        match values {
            Cow::Borrowed(values) => encode_words(values, endian).into(),
            Cow::Owned(mut values) => {
                if matches!(endian, Endian::Little) != cfg!(target_endian = "little") {
                    for word in bytemuck::cast_slice_mut::<T, u8>(&mut values).as_chunks_mut::<4>().0 {
                        word.reverse();
                    }
                }
                Self::Shared(BlockPayload::from_mapped(std::sync::Arc::new(WordBytes(values))))
            }
        }
    }

    pub(super) fn raw_payload(self) -> Result<BlockPayload> {
        match self {
            Self::Owned(mut bytes) => {
                let len = bytes.len().checked_next_multiple_of(4)
                    .ok_or_else(|| ShimError::range("block size overflow"))?;
                bytes.try_reserve_exact(len - bytes.len())
                    .map_err(|_| ShimError::range("out of memory allocating block"))?;
                bytes.resize(len, 0);
                Ok(bytes.into())
            }
            Self::Shared(bytes) => Ok(bytes),
        }
    }
}

fn share_column(source: BlockPayload, mut bytes: &[u8]) -> Option<ColumnBytes> {
    if bytes.is_empty() || source.len() != bytes.len().next_multiple_of(4) {
        return None;
    }
    let same = source.chunks().all(|chunk| {
        let len = bytes.len().min(chunk.len());
        let (current, rest) = bytes.split_at(len);
        bytes = rest;
        chunk[..len] == *current && chunk[len..].iter().all(|&byte| byte == 0)
    });
    same.then_some(ColumnBytes::Shared(source))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum GeometrySharing<'a> {
    None,
    UnchangedVerticesAndEdges,
    MatchingColumns(&'a [i32]),
    Remesh { preserve_attributes: bool },
}

struct OutAttr {
    name: String,
    data_type: i16,
    domain: i8,
    count: usize,
    bytes: ColumnBytes,
    existing: Option<Vec<u8>>,
}

enum UvPlan {
    Unchanged,
    Clear,
    Keep {
        active: u64,
        default: u64,
        default_name: Option<String>,
    },
    Allocate {
        name: String,
    },
}

type SourceColumn<'a> = (&'a [u8], BlockPayload);

struct ModifierCageColumns<'a> {
    counts: [usize; 4],
    topology: [SourceColumn<'a>; 4],
}

impl<'a> ModifierCageColumns<'a> {
    fn new(
        counts: [usize; 4],
        edge_rows: SourceColumn<'a>,
        offsets: SourceColumn<'a>,
        vertices: SourceColumn<'a>,
        corner_edges: SourceColumn<'a>,
        deform: bool,
    ) -> Option<Self> {
        let [points, edges, faces, corners] = counts;
        const LIMIT: usize = 8_000_000; // Same limit as the polygon Apply path.
        // Repeated corners are found by rescanning the face, so very large
        // polygons stay on the general path.
        const CORNERS: usize = 64;
        if points > LIMIT || faces > LIMIT || edges > 3 * LIMIT || corners > 4 * LIMIT
            || edge_rows.0.len() != 8 * edges || offsets.0.len() != 4 * (faces + 1)
            || vertices.0.len() != 4 * corners || corner_edges.0.len() != 4 * corners
        {
            return None;
        }
        let point_rows = vertices.0.as_chunks::<4>().0;
        let loop_edges = corner_edges.0.as_chunks::<4>().0;
        let edge_verts = edge_rows.0.as_chunks::<8>().0;
        let face_offsets = offsets.0.as_chunks::<4>().0;
        let index = |word: [u8; 4]| u32::from_le_bytes(word) as usize;
        if index(face_offsets[0]) != 0 || index(face_offsets[faces]) != corners {
            return None;
        }
        let endpoints = |edge: &[u8; 8]| {
            edge.as_chunks::<4>().0.first_chunk::<2>().unwrap().map(index)
        };
        let edges_valid = || unique_edges(points, edge_verts.iter().map(endpoints));
        let face_valid = |face: &[[u8; 4]]| {
            let span = index(face[0])..index(face[1]);
            let Some((row, links)) = point_rows.get(span.clone()).zip(loop_edges.get(span)) else { return false; };
            if !(3..=CORNERS).contains(&row.len()) { return false; }
            let mut before = row[row.len() - 1];
            let (closing, other_links) = links.split_last().unwrap();
            for (i, (&after, &edge)) in row.iter().zip(std::iter::once(closing).chain(other_links)).enumerate() {
                if index(after) >= points || row[..i].contains(&after) {
                    return false;
                }
                let Some(vertices) = edge_verts.get(index(edge)) else { return false; };
                let [v, w] = vertices.as_chunks::<4>().0.first_chunk::<2>().unwrap();
                if !((before == *v && after == *w) || (before == *w && after == *v)) { return false; }
                before = after;
            }
            true
        };
        let valid = if faces >= 16_384 {
            use rayon::prelude::*;
            let (edges, faces) = rayon::join(edges_valid, || face_offsets.par_windows(2).all(face_valid));
            edges && faces
        } else {
            edges_valid() && face_offsets.windows(2).all(face_valid)
        };
        if !valid { return None; }
        (deform || edges <= corners).then_some(Self {
            counts,
            topology: [edge_rows, offsets, vertices, corner_edges],
        })
    }

    fn repeat(self, copies: usize, reflect: bool) -> [ColumnBytes; 4] {
        let [points, edges, _, corners] = self.counts;
        let [(edge_rows, old_edges), (offsets, old_offsets), (vertices, old_vertices), (links, old_links)] = self.topology;
        if copies == 1 {
            return [old_edges, old_offsets, old_vertices, old_links].map(ColumnBytes::Shared);
        }
        debug_assert!(copies > 1 && (!reflect || copies == 2));
        let mut out_edges = Vec::with_capacity(edge_rows.len() * copies);
        let mut out_offsets = Vec::with_capacity((offsets.len() - 4) * copies + 4);
        let mut out_vertices = Vec::with_capacity(vertices.len() * copies);
        let mut out_links = Vec::with_capacity(links.len() * copies);
        out_edges.extend_from_slice(edge_rows);
        out_offsets.extend_from_slice(offsets);
        out_vertices.extend_from_slice(vertices);
        out_links.extend_from_slice(links);
        let offset_rows = offsets.as_chunks::<4>().0;
        let vertex_rows = vertices.as_chunks::<4>().0;
        let link_rows = links.as_chunks::<4>().0;
        for copy in 1..copies {
            let add = |word: &[u8; 4], delta: usize| {
                let index = u32::from_le_bytes(*word) as usize + delta;
                debug_assert!(index <= i32::MAX as usize);
                (index as u32).to_le_bytes()
            };
            for endpoint in edge_rows.as_chunks::<4>().0 {
                out_edges.extend_from_slice(&add(endpoint, copy * points));
            }
            for offset in &offset_rows[1..] {
                out_offsets.extend_from_slice(&add(offset, copy * corners));
            }
            if reflect {
                for span in offset_rows.windows(2) {
                    let lo = u32::from_le_bytes(span[0]) as usize;
                    let hi = u32::from_le_bytes(span[1]) as usize;
                    out_vertices.extend_from_slice(&add(&vertex_rows[lo], copy * points));
                    for vertex in vertex_rows[lo + 1..hi].iter().rev() {
                        out_vertices.extend_from_slice(&add(vertex, copy * points));
                    }
                    for link in link_rows[lo..hi].iter().rev() {
                        out_links.extend_from_slice(&add(link, copy * edges));
                    }
                }
            } else {
                for vertex in vertex_rows {
                    out_vertices.extend_from_slice(&add(vertex, copy * points));
                }
                for link in link_rows {
                    out_links.extend_from_slice(&add(link, copy * edges));
                }
            }
        }
        [out_edges, out_offsets, out_vertices, out_links].map(ColumnBytes::Owned)
    }
}

/// Whether every edge joins two distinct points and no pair occurs twice.
/// Short adjacency lists avoid hashing each edge; one crowded vertex, such as
/// the pole of a fan, switches the whole check to a set.
fn unique_edges(points: usize, edges: impl ExactSizeIterator<Item = [usize; 2]> + Clone) -> bool {
    const END: u32 = u32::MAX;
    let mut heads = vec![END; points];
    let mut next = Vec::with_capacity(edges.len());
    let mut uppers: Vec<usize> = Vec::with_capacity(edges.len());
    for (e, [a, b]) in edges.clone().enumerate() {
        let (lo, hi) = (a.min(b), a.max(b));
        if lo == hi || hi >= points {
            return false;
        }
        let mut previous = heads[lo];
        for _ in 0..8 {
            if previous == END {
                break;
            }
            if uppers[previous as usize] == hi {
                return false;
            }
            previous = next[previous as usize];
        }
        if previous != END {
            let mut seen = rustc_hash::FxHashSet::with_capacity_and_hasher(edges.len(), Default::default());
            return edges.into_iter().all(|[a, b]| {
                a != b && a.max(b) < points && seen.insert((a.min(b), a.max(b)))
            });
        }
        uppers.push(hi);
        next.push(heads[lo]);
        heads[lo] = e as u32;
    }
    true
}

/// Element counts of a modern mesh, in point, edge, face, corner order.
fn element_counts(me: Value<'_>) -> Option<[usize; 4]> {
    let count = |field, legacy| {
        usize::try_from(me.int(if me.field(field).is_some() { field } else { legacy })).ok()
    };
    Some([
        count("verts_num", "totvert")?,
        count("edges_num", "totedge")?,
        count("faces_num", "totpoly")?,
        count("corners_num", "totloop")?,
    ])
}

/// Borrow a mesh's local columns as they are stored, without decoding them.
struct StoredColumns<'a, 'file> {
    doc: &'a Blend<'file>,
    me: Value<'a>,
    owner: u64,
    attrs: &'a [OldAttr],
}

impl<'a> StoredColumns<'a, '_> {
    fn block(&self, old: u64) -> Option<SourceColumn<'a>> {
        let block = self.me.local_block_meta(old)?;
        if block.sdna != 0 || block.count != 1 {
            return None;
        }
        Some((self.me.local_payload(old)?, self.doc.shared_local_payload(self.owner, old)?))
    }

    fn rows(&self, name: &str, domain: i8, data_type: i16, n: usize, width: usize) -> Option<SourceColumn<'a>> {
        let mut matches = self.attrs.iter()
            .filter(|a| a.name == name && a.domain == domain && a.data_type == data_type);
        let a = matches.next()?;
        if matches.next().is_some() || !a.known || a.is_single || a.array_size != n as i64 {
            return None;
        }
        let (bytes, payload) = self.block(a.values_ptr)?;
        let len = n.checked_mul(width)?;
        if bytes.len() != len.next_multiple_of(4) || bytes[len..].iter().any(|&b| b != 0) {
            return None;
        }
        Some((&bytes[..len], payload))
    }

    /// Positions and polygon columns that ordinary Apply accepts unchanged.
    fn cage(&self, counts: [usize; 4], deform: bool) -> Option<(SourceColumn<'a>, ModifierCageColumns<'a>)> {
        let [points, edges, _, corners] = counts;
        let positions = self.rows("position", DOMAIN_POINT, DT_FLOAT3, points, 12)?;
        let topology = ModifierCageColumns::new(
            counts,
            self.rows(".edge_verts", DOMAIN_EDGE, DT_INT32_2D, edges, 8)?,
            self.block(self.me.ptr("poly_offset_indices"))?,
            self.rows(".corner_vert", DOMAIN_CORNER, DT_INT32, corners, 4)?,
            self.rows(".corner_edge", DOMAIN_CORNER, DT_INT32, corners, 4)?,
            deform,
        )?;
        Some((positions, topology))
    }
}

fn finite_floats(bytes: &[u8]) -> bool {
    bytes.as_chunks::<4>().0.iter().all(|&v| f32::from_le_bytes(v).is_finite())
}

fn apply_position_column(
    modifier: &DirectModifier, raw: SourceColumn<'_>, copies: usize,
) -> Option<ColumnBytes> {
    let (raw, payload) = raw;
    let points = || raw.as_chunks::<12>().0.iter().map(|row| {
        let [x, y, z] = row.as_chunks::<4>().0 else { unreachable!() };
        Vec3::new(f32::from_le_bytes(*x), f32::from_le_bytes(*y), f32::from_le_bytes(*z))
    });
    let safe = crate::blend_bridge::safe_local_position;
    if let DirectModifier::Positions(values) = modifier {
        let valid = values.len() * 12 == raw.len() && values.iter().flatten().copied().all(safe);
        return valid.then(|| encode_words(values, Endian::Little).into());
    }
    if let DirectModifier::Displace(None) = modifier {
        return points().all(|p| p.to_array().into_iter().all(safe)).then_some(ColumnBytes::Shared(payload));
    }
    let mut out = Vec::with_capacity(raw.len() * copies);
    let mut append = |position: Vec3| {
        let row = position.to_array();
        if !row.into_iter().all(safe) {
            return None;
        }
        for coordinate in row {
            out.extend_from_slice(&coordinate.to_le_bytes());
        }
        Some(())
    };
    match modifier {
        DirectModifier::Displace(Some(shift)) => {
            for p in points() {
                append(p + *shift)?;
            }
        }
        DirectModifier::Positions(_) | DirectModifier::Displace(None) => unreachable!("handled above"),
        DirectModifier::Array(array) => {
            let (reverse, transforms) = array.replication_transforms(points()).ok()?;
            debug_assert!(!reverse);
            for transform in transforms {
                for p in points() {
                    append((transform * p.extend(1.)).truncate())?;
                }
            }
        }
        DirectModifier::Mirror(matrix) => {
            for p in points() {
                append(p)?;
            }
            for p in points() {
                append((*matrix * p.extend(1.)).truncate())?;
            }
        }
    }
    Some(ColumnBytes::Owned(out))
}

struct GeometryColumns {
    attrs: Vec<OutAttr>,
    extra_start: usize,
    counts: [usize; 4],
    poly_data: Option<ColumnBytes>,
    uv_name: String,
    sharp_edge: bool,
    bounded_positions: bool,
    remesh: Option<bool>,
}

fn active_uv_valid(me: Value<'_>, inspect: &Inspect) -> bool {
    inspect.uv.active != 0
        && me.has_local_block(inspect.uv.active)
        && !inspect.uv.active_name.is_empty()
        && inspect.uv.active_name.len() < 256
        && !inspect.uv.active_name.contains('\0')
}

fn rewrite_uv_name(me: Value<'_>, inspect: &Inspect, has_uv: bool) -> String {
    if !has_uv {
        String::new()
    } else if active_uv_valid(me, inspect) {
        inspect.uv.active_name.clone()
    } else {
        "UVMap".into()
    }
}

struct RewritePlan {
    owner: u64,
    schema: AttrSchema,
    attrs: Vec<OutAttr>,
    delete_addrs: Vec<u64>,
    counts: Vec<(&'static str, i64)>,
    poly_data: Option<ColumnBytes>,
    topology_proof: Option<super::MeshTopologyProof>,
    uv: UvPlan,
    uv_fields: [bool; 4],
}

fn is_proven_render_column(attr: &OutAttr) -> bool {
    matches!((attr.name.as_str(), attr.domain, attr.data_type),
        ("position", DOMAIN_POINT, DT_FLOAT3)
        | (".edge_verts", DOMAIN_EDGE, DT_INT32_2D)
        | (".corner_vert" | ".corner_edge", DOMAIN_CORNER, DT_INT32)
        | ("material_index", DOMAIN_FACE, DT_INT32)
        | (".select_vert", DOMAIN_POINT, DT_BOOL)
        | (".select_edge", DOMAIN_EDGE, DT_BOOL)
        | (".select_poly", DOMAIN_FACE, DT_BOOL)
        // Sharp flags only steer normal fans, which cannot fail on the edge
        // columns a topology writer keeps consistent.
        | ("sharp_face", DOMAIN_FACE, DT_BOOL)
        | ("sharp_edge", DOMAIN_EDGE, DT_BOOL))
}

fn mesh_key(owner: u64) -> Key {
    Key::id(owner)
}

fn set_optional_ptr(
    e: &mut Edit<'_>,
    key: Key,
    field: &str,
    present: bool,
    addr: u64,
) -> Result<()> {
    if present {
        e.ptr(key, field, addr)?;
    }
    Ok(())
}

impl NativeEngine {
    fn mesh_target_read(&self, h: Handle) -> Result<Handle> {
        let value = self.value(h)?;
        if value.ty() == "Mesh" {
            return Ok(h);
        }
        if value.ty() == "Object" {
            if value.int("type") != 1 {
                return Err(ShimError::new(
                    super::BA_ERR_INVALID_STATE,
                    super::RNA_INVALID,
                    format!("Object '{}' is not a MESH", value.id_name()),
                ));
            }
            let data_old = value.ptr("data");
            if data_old == 0 {
                return Err(ShimError::new(
                    super::BA_ERR_INVALID_STATE,
                    super::RNA_INVALID,
                    format!("Object '{}' has no mesh data", value.id_name()),
                ));
            }
            let data = self.handle(Key::id(data_old))?;
            if self.value(data)?.ty() != "Mesh" {
                return Err(ShimError::new(
                    super::BA_ERR_INVALID_STATE,
                    super::RNA_INVALID,
                    format!("Object '{}' data is not a MESH", value.id_name()),
                ));
            }
            return Ok(data);
        }
        Err(ShimError::value(format!(
            "expected a mesh object or mesh, got {}",
            value.ty()
        )))
    }

    fn mesh_target_write(&self, h: Handle) -> Result<Handle> {
        let mesh = self.mesh_target_read(h)?;
        if mesh != h {
            self.writable(h)?;
        }
        self.writable(mesh)?;
        Ok(mesh)
    }

    fn object_handle(&self, name: &str) -> Result<Handle> {
        self.find(Kind::Object, name)
    }

    /// Read the authored mesh attached to an object or mesh handle.
    pub fn mesh_read(&self, h: Handle) -> Result<ba_blend::mesh::Mesh> {
        let mesh = self.mesh_target_read(h)?;
        Ok(self.document().mesh(mesh.old())?)
    }

    /// The length of an RNA mesh collection, without decoding its geometry.
    pub fn mesh_collection_len(&self, h: Handle, collection: &str) -> Result<usize> {
        let handle = self.mesh_target_read(h)?;
        let mesh = self.value(handle)?;
        let (name, legacy) = match collection {
            "vertices" => ("verts_num", "totvert"),
            "edges" => ("edges_num", "totedge"),
            "polygons" => ("faces_num", "totpoly"),
            "loops" => ("corners_num", "totloop"),
            other => return Err(ShimError::unsupported(format!("unsupported mesh collection '{other}'"))),
        };
        if let Some(count) = mesh.field(name).or_else(|| mesh.field(legacy)) {
            return usize::try_from(count.int(""))
                .map_err(|_| ShimError::invalid("negative mesh count"));
        }
        let mesh = self.document().mesh(handle.old())?;
        Ok(match collection {
            "vertices" => mesh.positions.len(),
            "edges" => mesh.edges.len(),
            "polygons" => mesh.face_count(),
            _ => mesh.corner_verts.len(),
        })
    }

    /// Write a polygon extraction to a newly allocated editable Mesh ID.
    pub fn mesh_from_polygon_result(
        &mut self, name: &str, mesh: &ba_blend::mesh::Mesh, source_old: u64, materials: &[Option<Handle>],
    ) -> Result<Handle> {
        self.write_polygon_result(None, name, Cow::Borrowed(mesh), source_old, materials)
    }

    /// Move the columns of an independently decoded mesh into an editable ID.
    pub fn mesh_from_polygon_result_owned(
        &mut self, name: &str, mesh: ba_blend::mesh::Mesh, materials: &[Option<Handle>],
    ) -> Result<Handle> {
        let source = mesh.old;
        self.write_polygon_result(None, name, Cow::Owned(mesh), source, materials)
    }

    /// `BKE_mesh_nomain_to_mesh`: replace the geometry of `target`, which keeps its name,
    /// users and ID properties. Shape keys do not survive.
    pub fn mesh_assign_polygon_result(
        &mut self, target: Handle, mesh: &ba_blend::mesh::Mesh, materials: &[Option<Handle>],
    ) -> Result<()> {
        self.writable(target)?;
        self.write_polygon_result(Some(target), "", Cow::Borrowed(mesh), target.old(), materials)?;
        Ok(())
    }

    fn write_polygon_result(
        &mut self, target: Option<Handle>, name: &str, mut mesh: Cow<'_, ba_blend::mesh::Mesh>, source_old: u64, materials: &[Option<Handle>],
    ) -> Result<Handle> {
        use super::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
        use ba_blend::mesh::{AttributeValues, CustomNormals};
        let authored_attributes = if source_old != 0 && mesh.layers.is_empty() {
            self.document().mesh(source_old).ok()
                .filter(|original| original.corner_verts==mesh.corner_verts && original.face_offsets==mesh.face_offsets
                    && original.edges==mesh.edges && original.positions.len()==mesh.positions.len())
                .map(|original| self.document().generic_attributes(&original))
                .transpose()?.map(|(attrs,_)| attrs).unwrap_or_default()
        } else { Vec::new() };
        // Read before the geometry is replaced: the names live on the source mesh.
        let uv_names = mesh.uv_maps.first().map(|layer| {
            let source = self.document().get(source_old).filter(|v| v.ty()=="Mesh");
            ["active_uv_map_attribute","default_uv_map_attribute"].map(|key| {
                let name=source.map(|v| v.string(key)).filter(|name| mesh.uv_map(name).is_some()).unwrap_or(&layer.name);
                (key,name.to_owned())
            })
        });
        self.transaction(|e| {
            let mut geom = match &mut mesh {
                Cow::Borrowed(mesh) => MeshGeometry::from_blend(mesh),
                Cow::Owned(mesh) => MeshGeometry {
                    positions: std::mem::take(&mut mesh.positions).into_vec(),
                    edges: std::mem::take(&mut mesh.edges).into_vec(),
                    face_offsets: std::mem::take(&mut mesh.face_offsets).into_vec(),
                    corner_verts: std::mem::take(&mut mesh.corner_verts).into_vec(),
                    uvs: if uv_names.is_none() { mesh.uvs.to_vec() } else { Vec::new() },
                    material_indices: std::mem::take(&mut mesh.material_indices).into_vec(),
                    sharp_face: std::mem::take(&mut mesh.sharp_face).into_vec(),
                    sharp_edge: std::mem::take(&mut mesh.sharp_edge).into_vec(),
                },
            };
            // The named layer, rather than a synthesized UVMap, is the source of truth.
            if uv_names.is_some() { geom.uvs = Vec::new(); }
            let h = match target {
                Some(h) => {
                    e.mesh_detach_shape_keys(h)?;
                    // Stored weight rows are indexed by the old vertices.
                    e.replace_mesh_weights(h,&[])?;
                    // A column of defaults the mesh never stored stays absent.
                    let stored = e.mesh_attributes(h)?;
                    let missing = |name: &str| !stored.iter().any(|a| a.name == name);
                    if missing("material_index") && geom.material_indices.iter().all(|&i| i == 0) { geom.material_indices.clear(); }
                    if missing("sharp_face") && !geom.sharp_face.contains(&true) { geom.sharp_face.clear(); }
                    if missing("sharp_edge") && !geom.sharp_edge.contains(&true) { geom.sharp_edge.clear(); }
                    let plan = e.build_replace_plan(h,&geom,true,Vec::new(),true,GeometrySharing::None,EdgeOrder::FaceLoops)?;
                    e.apply_plan(plan)?;
                    if e.material_slots(h)? != materials { e.set_mesh_materials(h,materials)?; }
                    h
                }
                None => {
                    // Evaluation can expand implicit zero material indices. Do not
                    // publish that column if it was absent from the source mesh.
                    if !geom.material_indices.is_empty() && geom.material_indices.iter().all(|&i| i == 0)
                        && mesh.layer("material_index").is_none()
                        && let Ok(source) = e.handle(Key::id(source_old))
                        && e.kind(source)? == Kind::Mesh && !e.mesh_summary_for(source)?.has_material_index
                    {
                        geom.material_indices.clear();
                    }
                    let h = e.create(Kind::Mesh,name)?;
                    e.write_new_geometry_materials(h,materials)?;
                    e.mesh_replace_owned(h, geom, false)?;
                    h
                }
            };
            let domain = |d: ba_blend::mesh::MeshDomain| Domain::from_name(d.as_str());
            for layer in &mesh.layers {
                // MeshGeometry above already wrote these topology columns.
                if !matches!(layer.name.as_str(), "position" | ".edge_verts" | ".corner_vert" | ".corner_edge") {
                    e.mesh_layer_set(h,layer)?;
                }
            }
            for layer in &mesh.float2_attributes {
                if let Some(d) = domain(layer.domain) {
                    e.mesh_attribute_set(h,&layer.name,d,Ty::Float2,Values::Floats(layer.values.as_flattened()))?;
                }
            }
            for layer in &mesh.colors {
                // A node attribute carrier repeats the layer of its name.
                let carried = [".ba_pf.", ".ba_pi.", ".ba_pb.", ".ba_pv."].iter()
                    .find_map(|prefix| layer.name.strip_prefix(prefix)).unwrap_or(&layer.name);
                if mesh.layer(carried).is_some() { continue; }
                if let Some(d) = domain(layer.domain) {
                    e.mesh_attribute_set(h,&layer.name,d,Ty::FloatColor,Values::Floats(layer.values.as_flattened()))?;
                }
            }
            for attr in &authored_attributes {
                let Some(d) = domain(attr.domain) else { continue; };
                if matches!(attr.name.as_str(),"position"|".edge_verts"|".corner_vert"|".corner_edge"|"material_index"|"sharp_face"|"sharp_edge"|"custom_normal")
                { continue; }
                match &attr.values {
                    AttributeValues::Bool(v) => {
                        let values: Vec<_> = v.iter().copied().map(i32::from).collect();
                        e.mesh_attribute_set(h,&attr.name,d,Ty::Bool,Values::Ints(&values))?;
                    }
                    AttributeValues::Int(v) => e.mesh_attribute_set(h,&attr.name,d,Ty::Int,Values::Ints(v))?,
                    AttributeValues::Float(v) => e.mesh_attribute_set(h,&attr.name,d,Ty::Float,Values::Floats(v))?,
                    AttributeValues::Vector(v) => {
                        let values: Vec<_> = v.iter().flatten().copied().collect();
                        e.mesh_attribute_set(h,&attr.name,d,Ty::FloatVector,Values::Floats(&values))?;
                    }
                }
            }
            if let Some(CustomNormals::Float(d,rows)) = &mesh.custom_normals
                && let Some(d) = domain(*d) {
                e.mesh_attribute_set(h,"custom_normal",d,Ty::FloatVector,Values::Floats(rows.as_flattened()))?;
            } else if let Some(CustomNormals::Encoded(ba_blend::mesh::MeshDomain::Corner,rows)) = &mesh.custom_normals
                && mesh.layer("custom_normal").is_none() {
                e.mesh_set_packed_corner_normals(h,rows)?;
            }
            if let Some(names) = uv_names {
                for (key,name) in names { e.set_json(h,key,json!(name))?; }
            }
            let existing: Vec<String> = e.value(h)?.list("vertex_group_names").map(|g| g.string("name").to_owned()).collect();
            for group in mesh.vertex_groups.iter().filter(|group| !existing.contains(group)) { e.vertex_group_new(h,group)?; }
            if !mesh.weights.is_empty() { e.replace_mesh_weight_rows(h, mesh.weights.iter())?; }
            Ok(h)
        })
    }

    fn write_new_geometry_materials(&mut self, target: Handle, slots: &[Option<Handle>]) -> Result<()> {
        if slots.is_empty() { return Ok(()); }
        if slots.len()>i16::MAX as usize { return Err(ShimError::range("too many material slots")); }
        self.edit(|e| {
            let h = e.file.header();
            let mut data = vec![0;slots.len()*h.pointer_size];
            let mut users = HashMap::new();
            for (i, mat) in slots.iter().enumerate().filter_map(|(i,&m)| m.map(|m| (i,m))) {
                put_ptr(&mut data,i*h.pointer_size,mat.old(),h)?;
                *users.entry(mat.key).or_insert(0) += 1;
            }
            for (key,count) in users {
                let old = e.value(key)?.int("id.us");
                e.int(key,"id.us",old+count)?;
            }
            let raw = e.raw(target.old(),&data)?;
            e.ptr(target.key,"mat",raw.old)?;
            e.int(target.key,"totcol",slots.len() as i64)
        })
    }

    /// `BKE_mesh_to_curve_nurblist`: poly splines from the edges used by no face, then from the
    /// edges used by one. `None` when the mesh has neither.
    pub fn curve_from_polygon_result(&mut self, name: &str, mesh: &ba_blend::mesh::Mesh) -> Result<Option<Handle>> {
        let mut users = HashMap::<(i32,i32),u32>::new();
        for face in 0..mesh.face_count() {
            let p = mesh.face_verts(face).ok_or_else(|| ShimError::invalid("invalid polygon"))?;
            for (&a,&b) in p.iter().zip(p.iter().cycle().skip(1)) { *users.entry(edge_key(a,b)).or_default() += 1; }
        }
        let mut paths = polylines(mesh.edges.iter().copied().filter(|&[a,b]| !users.contains_key(&edge_key(a,b))).collect());
        paths.extend(polylines(mesh.edges.iter().copied().filter(|&[a,b]| users.get(&edge_key(a,b)) == Some(&1)).collect()));
        if paths.is_empty() { return Ok(None); }
        let curve = self.legacy_curve_new(name, "CURVE")?;
        self.set_json(curve, "dimensions", json!("3D"))?;
        self.edit(|e| {
            let dna = e.file.dna();
            let bsdna = dna.find("BPoint").ok_or_else(|| ShimError::missing("BPoint schema"))?;
            let bstride = dna.structure(bsdna).unwrap().size;
            let coord = schema_field(dna,bsdna,"vec")?;
            let radius = schema_field(dna,bsdna,"radius")?;
            let weight = schema_field(dna,bsdna,"weight")?;
            let select = schema_field(dna,bsdna,"f1")?;
            for (path,cyclic) in &paths {
                let nurb = e.add(curve.old(),"Nurb",1)?;
                let points = e.add(curve.old(),"BPoint",path.len())?;
                let endian = e.file.header().endian;
                let float = |value: f32| match endian { Endian::Little=>value.to_le_bytes(), Endian::Big=>value.to_be_bytes() };
                for (&v,b) in path.iter().zip(e.bytes_mut(points)?.chunks_exact_mut(bstride)) {
                    let pos = mesh.positions.get(v as usize).ok_or_else(|| ShimError::range("invalid spline vertex"))?;
                    for (i,&val) in pos.iter().enumerate() { b[coord+i*4..coord+(i+1)*4].copy_from_slice(&float(val)); }
                    b[radius..radius+4].copy_from_slice(&float(1.));
                    b[weight..weight+4].copy_from_slice(&float(1.));
                    b[select] = 1;
                }
                e.int(nurb,"pntsu",path.len() as i64)?;
                e.int(nurb,"pntsv",1)?;
                e.int(nurb,"orderu",4)?;
                // CU_NURB_ENDPOINT, plus CU_NURB_CYCLIC.
                e.int(nurb,"flagu",2 | i64::from(*cyclic))?;
                e.int(nurb,"resolu",12)?;
                e.ptr(nurb,"bp",points.old)?;
                e.push(curve.key,"nurb",nurb)?;
            }
            Ok(())
        })?;
        Ok(Some(curve))
    }

    /// Read generic boolean, integer, float and vector attributes of a mesh.
    pub fn mesh_generic_attributes(
        &self,
        h: Handle,
    ) -> Result<Vec<ba_blend::mesh::GenericAttribute>> {
        let mesh = self.mesh_read(h)?;
        let (attributes, _) = self.document().generic_attributes(&mesh)?;
        Ok(attributes)
    }

    /// Read validated geometry in the writer/edit representation.
    pub fn mesh_geometry(&self, h: Handle) -> Result<MeshGeometry> {
        Ok(MeshGeometry::from_blend(&self.mesh_read(h)?))
    }

    pub fn mesh_read_geometry(&self, h: Handle) -> Result<MeshGeometry> {
        self.mesh_geometry(h)
    }

    fn replace_geometry_on(
        &mut self,
        mesh: Handle,
        geometry: &MeshGeometry,
        drop_incompatible: bool,
    ) -> Result<()> {
        let plan =
            self.build_replace_plan(mesh, geometry, drop_incompatible, Vec::new(), false, GeometrySharing::None, EdgeOrder::FaceLoops)?;
        self.apply_plan(plan)
    }

    /// Append uninitialised topology rows with Blender's default attribute values.
    /// Shape key blocks retain their original point count.
    pub fn mesh_add_rows(&mut self, mesh: Handle, kind: MeshAttributeDomain, extra: usize) -> Result<()> {
        let (domain, field, label, required, selection): (_, _, _, &[(&str, i16)], _) = match kind {
            MeshAttributeDomain::Point => (DOMAIN_POINT, "totvert", "vertices", &[("position", DT_FLOAT3)], Some(".select_vert")),
            MeshAttributeDomain::Edge => (DOMAIN_EDGE, "totedge", "edges", &[(".edge_verts", DT_INT32_2D)], Some(".select_edge")),
            MeshAttributeDomain::Corner => (DOMAIN_CORNER, "totloop", "loops", &[(".corner_vert", DT_INT32), (".corner_edge", DT_INT32)], None),
            MeshAttributeDomain::Face => (DOMAIN_FACE, "totpoly", "faces", &[], Some(".select_poly")),
        };
        if self.mesh_has_live_edit(mesh) {
            return Err(ShimError::invalid(format!("Cannot add {label} in edit mode")));
        }
        if extra == 0 {
            return Ok(());
        }
        let mesh = self.mesh_target_write(mesh)?;
        let me = self.value(mesh)?;
        let old_count = usize::try_from(me.int(field)).map_err(|_| ShimError::invalid("negative mesh domain count"))?;
        let count = old_count.checked_add(extra).filter(|&n| n <= i32::MAX as usize)
            .ok_or_else(|| ShimError::range("mesh domain count exceeds the signed Blender index range"))?;
        let schema = require_modern_mesh(self.document(), me)?;
        require_rewritable_mesh(me, [0; 4], true)?;
        let inspect = inspect_attrs(me, &schema)?;
        let owner = mesh.old();
        let pointers = if domain == DOMAIN_POINT {
            [me.ptr("dvert"), me.ptr("vdata.layers")]
        } else { [0, 0] };
        let layers = me.int("vdata.totlayer").max(0) as usize;
        let face_offsets = me.ptr("poly_offset_indices");
        let face_count = me.int("totpoly").max(0) as usize;
        let corner_count = me.int("totloop").max(0) as usize;
        self.edit(|e| {
            let record = e.value(mesh.key)?;
            let mut replaced_attrs = std::collections::HashSet::new();
            let mut write_new = |e: &mut Edit<'_>, attr: &mut OldAttr, fill: &[u8]| -> Result<()> {
                let stride = fill.len();
                let source = match attr.values_ptr {
                    0 if old_count == 0 || attr.is_single => &[][..],
                    old => {
                        let size = if attr.is_single { stride } else { old_count * stride };
                        let data = record.local_payload(old).ok_or_else(|| ShimError::invalid("missing mesh attribute data"))?;
                        data.get(..size).ok_or_else(|| ShimError::invalid("truncated mesh attribute data"))?
                    }
                };
                if !attr.is_single && attr.array_size != old_count as i64 {
                    return Err(ShimError::invalid("attribute length does not match mesh domain"));
                }
                if attr.is_single && source == fill {
                    if attr.storage_type == 0 {
                        let array = e.add(owner, "AttributeArray", 1)?;
                        let bytes = e.bytes_mut(array)?;
                        put_ptr(bytes, schema.array_data, attr.values_ptr, schema.header)?;
                        put_i64(bytes, schema.array_len, count as i64, schema.header)?;
                        bytes[schema.array_single] = 1;
                        put_ptr(&mut attr.record, schema.attr_data, array.old, schema.header)?;
                        replaced_attrs.insert(attr.data_ptr);
                        attr.data_ptr = array.old;
                    }
                    return Ok(());
                }
                let data = e.raw_zeroed(owner, count * stride)?;
                let bytes = e.bytes_mut(data)?;
                if attr.is_single && !source.is_empty() {
                    for element in bytes[..old_count * stride].chunks_exact_mut(stride) {
                        element.copy_from_slice(source);
                    }
                } else {
                    bytes[..source.len()].copy_from_slice(source);
                }
                if fill.iter().any(|&b| b != 0) {
                    for element in bytes[old_count * stride..count * stride].chunks_exact_mut(stride) {
                        element.copy_from_slice(fill);
                    }
                }
                let array = e.add(owner, "AttributeArray", 1)?;
                let bytes = e.bytes_mut(array)?;
                put_ptr(bytes, schema.array_data, data.old, schema.header)?;
                put_i64(bytes, schema.array_len, count as i64, schema.header)?;
                replaced_attrs.extend([attr.data_ptr, attr.values_ptr]);
                attr.record[schema.attr_storage] = 0;
                put_ptr(&mut attr.record, schema.attr_data, array.old, schema.header)?;
                attr.data_ptr = array.old;
                attr.values_ptr = data.old;
                Ok(())
            };

            let mut attrs = inspect.attrs;
            for (name, ty) in required.iter().copied().chain(selection.map(|name| (name, DT_BOOL))) {
                if !attrs.iter().any(|a| a.name == name) {
                    let name_ptr = e.raw(owner, format!("{name}\0").as_bytes())?.old;
                    let mut record = vec![0; schema.attr_size];
                    put_ptr(&mut record, schema.attr_name, name_ptr, schema.header)?;
                    put_i16(&mut record, schema.attr_type, ty, schema.header)?;
                    record[schema.attr_domain] = domain as u8;
                    attrs.push(OldAttr {
                        name: name.into(), data_type: ty, domain, storage_type: 0, record,
                        name_ptr, data_ptr: 0, values_ptr: 0, array_size: old_count as i64,
                        is_single: true, known: true,
                    });
                }
            }
            for attr in attrs.iter_mut().filter(|a| a.domain == domain) {
                let mut bytes = [0; 256];
                let stride = match attr.data_type {
                    0 | 1 => 1,
                    2 | 3 | 5 | 9 => 4,
                    4 | 6 => 8,
                    7 => 12,
                    8 => 64,
                    10 | 11 | 13 => 16,
                    12 => 256,
                    _ => return Err(ShimError::unsupported("unknown mesh attribute storage type")),
                };
                if attr.data_type == DT_BOOL && selection == Some(attr.name.as_str()) {
                    bytes[0] = 1;
                } else if attr.data_type == 11 {
                    let one = match schema.header.endian { Endian::Little => 1f32.to_le_bytes(), Endian::Big => 1f32.to_be_bytes() };
                    bytes[..4].copy_from_slice(&one);
                }
                write_new(e, attr, &bytes[..stride])?;
            }
            for address in attrs.iter().flat_map(OldAttr::refs) {
                replaced_attrs.remove(&address);
            }
            replaced_attrs.remove(&0);
            for address in replaced_attrs {
                e.delete(Key::data(owner, address))?;
            }
            let array = e.add(owner, "Attribute", attrs.len())?;
            for (slot, attr) in e.bytes_mut(array)?.chunks_exact_mut(schema.attr_size).zip(&attrs) {
                slot.copy_from_slice(&attr.record);
            }
            if inspect.array_old != 0 {
                e.delete(Key::data(owner, inspect.array_old))?;
            }
            e.ptr(mesh.key, "attribute_storage.dna_attributes", array.old)?;
            e.int(mesh.key, "attribute_storage.dna_attributes_num", attrs.len() as i64)?;

            let mut moved = HashMap::new();
            let mut grow_weights = |e: &mut Edit<'_>, old: u64| -> Result<u64> {
                if old == 0 { return Ok(0); }
                if let Some(&dest) = moved.get(&old) { return Ok(dest); }
                let data = record.local_payload(old).ok_or_else(|| ShimError::invalid("missing deform vertex data"))?;
                let dna = e.file.dna();
                let stride = dna.find("MDeformVert").and_then(|i| dna.structure(i)).map(|s| s.size)
                    .ok_or_else(|| ShimError::unsupported("missing deform vertex SDNA"))?;
                let source = data.get(..old_count * stride)
                    .ok_or_else(|| ShimError::invalid("truncated deform vertex data"))?;
                let dest = e.add(owner, "MDeformVert", count)?;
                e.bytes_mut(dest)?[..source.len()].copy_from_slice(source);
                e.delete(Key::data(owner, old))?;
                moved.insert(old, dest.old);
                Ok(dest.old)
            };
            if pointers[0] != 0 {
                let new = grow_weights(e, pointers[0])?;
                e.ptr(mesh.key, "dvert", new)?;
            }
            if pointers[1] != 0 {
                let layer = Key::data(owner, pointers[1]);
                let dna = e.file.dna();
                let schema_index = dna.find("CustomDataLayer").ok_or_else(|| ShimError::missing("CustomDataLayer SDNA"))?;
                let stride = dna.structure(schema_index).unwrap().size;
                let offset = schema_field(dna, schema_index, "data")?;
                for i in 0..layers {
                    let location = i * stride + offset;
                    let old = read_ptr(e.bytes_mut(layer)?, location, schema.header)?;
                    let new = grow_weights(e, old)?;
                    put_ptr(e.bytes_mut(layer)?, location, new, schema.header)?;
                }
            }
            if domain == DOMAIN_FACE || (domain == DOMAIN_CORNER && face_offsets != 0) {
                let new_faces = if domain == DOMAIN_FACE { count } else { face_count };
                let total_corners = if domain == DOMAIN_CORNER { count } else { corner_count } as i32;
                let tail = match schema.header.endian {
                    Endian::Little => total_corners.to_le_bytes(),
                    Endian::Big => total_corners.to_be_bytes(),
                };
                let dest = e.raw_zeroed(owner, (new_faces + 1) * 4)?;
                let bytes = e.bytes_mut(dest)?;
                if face_offsets != 0 {
                    let old = record.local_payload(face_offsets)
                        .and_then(|data| data.get(..face_count * 4))
                        .ok_or_else(|| ShimError::invalid("truncated mesh face offsets"))?;
                    bytes[..old.len()].copy_from_slice(old);
                }
                for offset in bytes[face_count.max(1) * 4..].chunks_exact_mut(4) {
                    offset.copy_from_slice(&tail);
                }
                e.ptr(mesh.key, "poly_offset_indices", dest.old)?;
                if face_offsets != 0 {
                    e.delete(Key::data(owner, face_offsets))?;
                }
            }
            e.int(mesh.key, field, count as i64)
        })
    }

    /// Replace a mesh's geometry, preserving material slots and compatible unrelated attributes.
    pub fn mesh_replace(&mut self, h: Handle, geometry: &MeshGeometry) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        self.replace_geometry_on(mesh, geometry, false)
    }

    /// Install owned importer columns without copying their backing buffers.
    /// With `calc_edges`, keep Blender's `BKE_mesh_calc_edges` insertion order.
    pub fn mesh_replace_owned(&mut self, h: Handle, geometry: MeshGeometry, calc_edges: bool) -> Result<()> {
        self.mesh_replace_owned_with_proof(h, geometry, calc_edges).map(|_| ())
    }

    /// Install mesh columns and return whether the writer proved their render invariants.
    pub fn mesh_replace_owned_with_proof(&mut self, h: Handle, geometry: MeshGeometry, calc_edges: bool) -> Result<bool> {
        let mesh = self.mesh_target_write(h)?;
        let order = if calc_edges {
            EdgeOrder::PyData { partition_mask: calc_edges_partition_mask(&geometry) }
        } else {
            EdgeOrder::FaceLoops
        };
        let plan = self.build_replace_plan(mesh, geometry, false, Vec::new(), false, GeometrySharing::None, order)?;
        let typed = plan.topology_proof == Some(super::MeshTopologyProof::Typed);
        self.apply_plan(plan)?;
        Ok(typed)
    }

    /// Write geometry and material slots on a fresh mesh and its sole object,
    /// in the address order of separate slot appends followed by the geometry.
    pub fn mesh_install_import(
        &mut self,
        mesh: Handle,
        object: Handle,
        geometry: ImportGeometry,
        slots: &[Option<Handle>],
    ) -> Result<bool> {
        let mesh = self.mesh_target_write(mesh)?;
        let me = self.value(mesh)?;
        let schema = require_modern_mesh(self.document(), me)?;
        require_rewritable_mesh(me, geometry.0.counts(), false)?;
        let inspect = inspect_attrs(me, &schema)?;
        let plan = self.build_column_plan(
            me, schema, inspect, geometry.0, Vec::new(), GeometrySharing::None, false,
        )?;
        let typed = plan.topology_proof == Some(super::MeshTopologyProof::Typed);
        self.apply_plan_between(plan, true, |e| {
            super::shader_slots::install_import_slots(e, mesh.old(), object.old(), slots)
        }, |_| Ok(()))?;
        Ok(typed)
    }

    /// Detach the mesh's Key data-block without deleting it.
    pub fn mesh_detach_shape_keys(&mut self, h: Handle) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        if self.value(mesh)?.ptr("key") == 0 {
            return Ok(());
        }
        let mesh_key = mesh.key;
        self.edit(move |e| e.ptr(mesh_key, "key", 0))
    }

    /// `BKE_mesh_calc_edges` for faces given without edges, as importers do:
    /// the edge order of `from_pydata`, without its selection layers.
    pub fn mesh_replace_calc_edges(&mut self, h: Handle, geometry: &MeshGeometry) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        let order = EdgeOrder::PyData { partition_mask: calc_edges_partition_mask(geometry) };
        let plan = self.build_replace_plan(mesh, geometry, false, Vec::new(), false, GeometrySharing::None, order)?;
        self.apply_plan(plan)
    }

    /// `Mesh.from_pydata`: authors selected vertices, edges and polygons.
    pub fn mesh_replace_from_pydata(&mut self, h: Handle, geometry: &MeshGeometry) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        let partition_mask = calc_edges_partition_mask(geometry);
        let order = EdgeOrder::PyData { partition_mask };
        let mut plan = self.build_replace_plan(mesh, geometry, false, Vec::new(), false, GeometrySharing::None, order)?;
        // from_pydata does not create required topology layers for empty domains.
        plan.attrs.retain(|attr| attr.count != 0 || attr.existing.is_some()
            || !matches!(attr.name.as_str(), "position" | ".edge_verts" | ".corner_vert" | ".corner_edge"));
        for &(field, count) in &plan.counts {
            if count == 0 { continue; }
            let (name, domain) = match field {
                "totvert" => (".select_vert", DOMAIN_POINT),
                "totedge" => (".select_edge", DOMAIN_EDGE),
                "totpoly" => (".select_poly", DOMAIN_FACE),
                _ => continue,
            };
            plan.attrs.push(OutAttr {
                name: name.into(), data_type: DT_BOOL, domain, count: count as usize,
                bytes: vec![1; count as usize].into(), existing: None,
            });
        }
        if !geometry.face_offsets.is_empty() && self.value(mesh)?.field("act_face").is_some() {
            plan.counts.push(("act_face", 0));
        }
        self.apply_plan(plan)
    }

    /// Replace a mesh's geometry, dropping old custom attributes whose domain
    /// counts change (used by callers such as `object.join` that immediately
    /// rewrite merged attributes for the new topology).
    /// Clear vertex group names and deform-weight pointers on a mesh prior to
    /// a topology-changing rewrite that immediately re-populates merged groups
    /// (such as `object.join`).
    pub fn mesh_clear_vertex_groups(&mut self, h: Handle) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        let (names, has_vdata, has_dvert) = {
            let me = self.value(mesh)?;
            let has_vdata = me
                .field("vdata")
                .is_some_and(|c| c.int("totlayer") > 0 || c.ptr("layers") != 0);
            if has_vdata && !vdata_only_holds_weights(me)? {
                return Err(ShimError::unsupported(
                    "mesh rewrite does not support legacy CustomData layers",
                ));
            }
            let names: Vec<u64> = me.list("vertex_group_names").map(|g| g.old()).collect();
            (names, has_vdata, me.ptr("dvert") != 0)
        };
        if names.is_empty() && !has_vdata && !has_dvert {
            return Ok(());
        }
        let mesh_key = mesh.key;
        self.edit(move |e| {
            for old in names {
                let k = Key::data(mesh_key.owner, old);
                e.unlink(mesh_key, "vertex_group_names", k)?;
                e.delete(k)?;
            }
            if has_dvert {
                e.ptr(mesh_key, "dvert", 0)?;
            }
            if has_vdata {
                e.int(mesh_key, "vdata.totlayer", 0)?;
                e.int(mesh_key, "vdata.maxlayer", 0)?;
                e.ptr(mesh_key, "vdata.layers", 0)?;
            }
            Ok(())
        })
    }

    pub fn mesh_replace_dropping_attrs(
        &mut self,
        h: Handle,
        geometry: &MeshGeometry,
    ) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        self.replace_geometry_on(mesh, geometry, true)
    }

    pub(super) fn mesh_replace_multires_base(&mut self, mesh: Handle, source: &ba_blend::mesh::Mesh) -> Result<()> {
        let mut geometry = MeshGeometry::from_blend(source);
        geometry.uvs.clear();
        let sharing = GeometrySharing::MatchingColumns(&source.corner_edges);
        let plan = self.build_replace_plan(mesh, &geometry, true, Vec::new(), true, sharing, EdgeOrder::FaceLoops)?;
        self.apply_plan(plan)
    }

    /// `mesh_replace_dropping_attrs` which records its column checks in `rewrite`.
    /// `corner_edges` saves rebuilding that column when the caller already has it.
    pub fn mesh_replace_within(
        &mut self,
        rewrite: &mut super::MeshRewrite,
        h: Handle,
        geometry: &MeshGeometry,
        corner_edges: &[i32],
    ) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        let sharing = GeometrySharing::MatchingColumns(corner_edges);
        let plan = self.build_replace_plan(mesh, geometry, true, Vec::new(), false, sharing, EdgeOrder::FaceLoops)?;
        let proof = plan.topology_proof;
        self.apply_plan(plan)?;
        if let (Some(edits), Some(proof)) = (&mut rewrite.0, proof) {
            edits.record(mesh.old(), proof);
        }
        Ok(())
    }

    /// Remove the 3D annotation strokes consumed by the edit-mesh fitting operator.
    pub fn mesh_delete_fit_annotation_strokes(&mut self, owner: u64, frame: u64) -> Result<()> {
        self.edit(|e| {
            let parent = Key::data(owner, frame);
            let strokes: Vec<_> = e.value(parent)?.list("strokes")
                .filter(|s| s.int("flag") & 1 != 0 && s.int("totpoints") >= 2)
                .map(|s| (s.old(), s.ptr("points"), s.ptr("triangles")))
                .collect();
            for (stroke, points, triangles) in strokes {
                let item = Key::data(owner, stroke);
                e.unlink(parent, "strokes", item)?;
                for old in [points, triangles].into_iter().filter(|&p| p != 0) {
                    e.delete(Key::data(owner, old))?;
                }
                e.delete(item)?;
            }
            Ok(())
        })
    }

    /// Editable columns without the derived vertex normals.
    pub fn mesh_read_columns(&self, h: Handle) -> Result<ba_blend::mesh::Mesh> {
        let mesh = self.mesh_target_read(h)?;
        Ok(self.document().mesh_for_edit(mesh.old())?)
    }

    /// Replace geometry and all KeyBlock positions as one edit. `positions` follows
    /// the current KeyBlock list order and includes the reference block.
    pub fn mesh_replace_dropping_attrs_with_key_positions(
        &mut self,
        h: Handle,
        geometry: &MeshGeometry,
        positions: &[impl AsRef<[[f32; 3]]>],
    ) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        let key = self
            .value(mesh)?
            .follow("key")
            .ok_or_else(|| ShimError::missing("mesh shape keys"))?;
        let key_old = key.old();
        self.writable(self.handle(Key::id(key_old))?)?;
        let blocks: Vec<_> = key
            .list("block")
            .map(|block| (Key::data(key_old, block.old()), block.ptr("data")))
            .collect();
        let count = i32::try_from(geometry.positions.len())
            .map_err(|_| ShimError::range("shape key vertex count overflow"))?;
        if positions.len() != blocks.len()
            || positions.iter().any(|points| {
                let points = points.as_ref();
                points.len() != count as usize || points.iter().flatten().any(|co| !co.is_finite())
            })
        {
            return Err(ShimError::value(
                "expected finite positions for every shape key on the rewritten mesh",
            ));
        }

        let endian = self.document().header().endian;
        self.transaction(|engine| {
            // Reuse the ordinary rewrite's attribute and vertex-group guards.
            // The Key ID is detached only in this private transaction.
            engine.mesh_detach_shape_keys(mesh)?;
            engine.mesh_replace_dropping_attrs(mesh, geometry)?;
            engine.edit(|edit| {
                edit.ptr(mesh.key, "key", key_old)?;
                for (&(block, _), points) in blocks.iter().zip(positions) {
                    let points = points.as_ref();
                    let data = if points.is_empty() {
                        0
                    } else {
                        edit.raw(key_old, &encode_words(points, endian))?.old
                    };
                    edit.ptr(block, "data", data)?;
                    edit.int(block, "totelem", i64::from(count))?;
                }
                let mut deleted = HashSet::with_capacity(blocks.len());
                for &(_, data) in &blocks {
                    if data != 0 && deleted.insert(data) {
                        edit.delete(Key::data(key_old, data))?;
                    }
                }
                Ok(())
            })
        })
    }

    /// Replace an object's geometry from flat typed arrays, creating the mesh
    /// object when the name is unused.
    pub fn mesh_upload(
        &mut self,
        obj_name: &str,
        verts_xyz: &[f32],
        face_verts: &[i32],
        face_sizes: &[i32],
        smooth: bool,
    ) -> Result<()> {
        if !verts_xyz.len().is_multiple_of(3) {
            return Err(ShimError::value("verts_xyz length must be a multiple of 3"));
        }
        let vertex_count = verts_xyz.len() / 3;
        let mut corners: i64 = 0;
        for &size in face_sizes {
            if size < 3 {
                return Err(ShimError::value("face_sizes must be at least 3 each"));
            }
            corners = corners
                .checked_add(i64::from(size))
                .ok_or_else(|| ShimError::range("mesh corner count overflow"))?;
        }
        if corners != face_verts.len() as i64 {
            return Err(ShimError::value(
                "face_sizes must sum to face_vertices' length",
            ));
        }
        if face_verts
            .iter()
            .any(|&index| index < 0 || index as usize >= vertex_count)
        {
            return Err(ShimError::value(
                "face_vertices holds an index outside positions",
            ));
        }
        if verts_xyz.iter().any(|value| !value.is_finite()) {
            return Err(ShimError::value("non-finite vertex position"));
        }
        let positions = verts_xyz
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triple| [triple[0], triple[1], triple[2]])
            .collect::<Vec<[f32; 3]>>();
        let mut face_offsets = Vec::with_capacity(face_sizes.len() + 1);
        if !face_sizes.is_empty() {
            face_offsets.push(0);
            let mut offset = 0i32;
            for &size in face_sizes {
                offset = offset
                    .checked_add(size)
                    .ok_or_else(|| ShimError::range("face offset overflow"))?;
                face_offsets.push(offset);
            }
        }
        let face_count = face_sizes.len();
        let geometry = MeshGeometry {
            positions,
            edges: Vec::new(),
            face_offsets,
            corner_verts: face_verts.to_vec(),
            uvs: Vec::new(),
            material_indices: Vec::new(),
            sharp_face: if face_count == 0 {
                Vec::new()
            } else {
                vec![!smooth; face_count]
            },
            sharp_edge: Vec::new(),
        };

        match self.find(Kind::Object, obj_name) {
            Ok(obj) => {
                let mesh = self.mesh_target_write(obj)?;
                self.replace_geometry_on(mesh, &geometry, false)
            }
            Err(error) if error.code == super::BA_ERR_NOT_FOUND => {
                let doc = self.document();
                let object_name = super::unique_name(doc, Kind::Object, obj_name)?;
                let mesh_name = super::unique_name(doc, Kind::Mesh, obj_name)?;
                self.transaction(move |engine| {
                    let key = engine.edit(|e| e.add_id(Kind::Mesh, &mesh_name))?;
                    let mesh = engine.handle(key)?;
                    engine.create_object(&object_name, Some(mesh))?;
                    engine.replace_geometry_on(mesh, &geometry, false)
                })
            }
            Err(error) => Err(error),
        }
    }

    fn build_smooth_plan(&self, mesh: Handle, smooth: bool) -> Result<RewritePlan> {
        let doc = self.document();
        let me = self.value(mesh)?;
        if me.ty() != "Mesh" {
            return Err(ShimError::invalid("expected a Mesh datablock"));
        }
        let schema = require_modern_mesh(doc, me)?;
        let faces = usize::try_from(me.int("totpoly").max(0))
            .map_err(|_| ShimError::range("mesh face count"))?;
        let inspect = inspect_attrs(me, &schema)?;
        let mut attrs = Vec::with_capacity(inspect.attrs.len() + 1);
        let mut keep = HashSet::new();
        let mut superseded = Vec::new();
        for attr in &inspect.attrs {
            if attr.name == "sharp_face" && attr.domain == DOMAIN_FACE && attr.data_type == DT_BOOL
            {
                if !attr.known && attr.storage_type != 0 && attr.storage_type != 1 {
                    return Err(ShimError::unsupported(
                        "unsupported sharp_face attribute storage",
                    ));
                }
                superseded.extend(attr.refs());
                continue;
            }
            keep.extend(attr.refs());
            attrs.push(OutAttr {
                name: attr.name.clone(),
                data_type: attr.data_type,
                domain: attr.domain,
                count: 0,
                bytes: Vec::new().into(),
                existing: Some(attr.record.clone()),
            });
        }
        attrs.push(OutAttr {
            name: "sharp_face".into(),
            data_type: DT_BOOL,
            domain: DOMAIN_FACE,
            count: faces,
            bytes: if smooth { vec![0; faces] } else { vec![1; faces] }.into(),
            existing: None,
        });

        keep.extend([
            me.ptr("mat"),
            me.ptr("active_color_attribute"),
            me.ptr("default_color_attribute"),
            inspect.uv.active,
            inspect.uv.default,
            inspect.uv.stencil,
            inspect.uv.clone,
        ]);
        if inspect.array_old != 0 {
            superseded.push(inspect.array_old);
        }
        let mut seen = HashSet::new();
        let delete_addrs = superseded
            .into_iter()
            .filter(|&address| {
                address != 0
                    && !keep.contains(&address)
                    && me.has_local_block(address)
                    && seen.insert(address)
            })
            .collect();
        let mesh_sdna = doc
            .dna()
            .find("Mesh")
            .ok_or_else(|| ShimError::unsupported("blend schema has no Mesh type"))?;
        let uv_fields = [
            doc.dna()
                .field(mesh_sdna, "active_uv_map_attribute")
                .is_some(),
            doc.dna()
                .field(mesh_sdna, "default_uv_map_attribute")
                .is_some(),
            doc.dna()
                .field(mesh_sdna, "stencil_uv_map_attribute")
                .is_some(),
            doc.dna()
                .field(mesh_sdna, "clone_uv_map_attribute")
                .is_some(),
        ];
        Ok(RewritePlan {
            owner: mesh.old(),
            schema,
            attrs,
            delete_addrs,
            counts: Vec::new(),
            poly_data: None,
            topology_proof: None,
            uv: UvPlan::Unchanged,
            uv_fields,
        })
    }

    /// Set smooth or flat shading on every polygon.
    pub fn mesh_set_smooth(&mut self, obj: &str, smooth: bool) -> Result<()> {
        let object = self.object_handle(obj)?;
        let mesh = self.mesh_target_write(object)?;
        let faces = self.value(mesh)?.int("totpoly").max(0) as usize;
        if faces == 0 {
            return Ok(());
        }
        let plan = self.build_smooth_plan(mesh, smooth)?;
        self.apply_plan(plan)
    }

    fn build_replace_plan<'a>(
        &self,
        mesh: Handle,
        geometry: impl Into<GeometryInput<'a>>,
        drop_incompatible: bool,
        extra_attrs: Vec<OutAttr>,
        preserve_bmesh_layers: bool,
        sharing: GeometrySharing<'a>,
        edge_order: EdgeOrder,
    ) -> Result<RewritePlan> {
        let doc = self.document();
        let me = self.value(mesh)?;
        let schema = require_modern_mesh(doc, me)?;
        let material_slots = me.int("totcol").max(0);
        let evaluated_edges = match sharing {
            GeometrySharing::MatchingColumns(indices) => Some(indices),
            _ => None,
        };
        let built = build_geometry(geometry, material_slots, edge_order, evaluated_edges)?;
        require_rewritable_mesh(me, built.counts(), preserve_bmesh_layers)?;
        let inspect = inspect_attrs(me, &schema)?;
        self.build_column_plan(me, schema, inspect, built, extra_attrs, sharing, drop_incompatible)
    }

    #[allow(clippy::too_many_arguments)]
    fn build_column_plan(
        &self,
        me: Value<'_>,
        schema: AttrSchema,
        inspect: Inspect,
        built: BuiltGeometry<'_>,
        extra_attrs: Vec<OutAttr>,
        sharing: GeometrySharing<'_>,
        drop_incompatible: bool,
    ) -> Result<RewritePlan> {
        let _plan = super::file_phase("mesh.plan");
        let doc = self.document();
        let matching_columns = matches!(sharing, GeometrySharing::MatchingColumns(_));
        let mut primary_uv=rewrite_uv_name(me,&inspect,true);
        if built.uvs.is_empty() && !extra_attrs.iter().any(|a|
            a.domain==DOMAIN_CORNER && a.data_type==DT_FLOAT2 && a.name==primary_uv)
            && let Some(layer)=extra_attrs.iter().find(|a|a.domain==DOMAIN_CORNER && a.data_type==DT_FLOAT2)
        {
            primary_uv.clone_from(&layer.name);
        }
        let carries_uv = !built.uvs.is_empty() || extra_attrs.iter()
            .any(|a| a.domain==DOMAIN_CORNER && a.data_type==DT_FLOAT2 && a.name==primary_uv);
        let uv_name = if carries_uv {primary_uv} else {String::new()};

        let endian = schema.header.endian;
        let native = matches!(endian, Endian::Little) == cfg!(target_endian = "little");
        let payload = |old| {
            let block = me.local_block_meta(old)?;
            if block.sdna != 0 || block.count != 1 {
                return None;
            }
            doc.shared_local_payload(me.old(), old)
        };
        let by_name = |name: &str, domain, data_type, count: usize| {
            let attr = inspect.attrs.iter().find(|a| {
                a.name == name && a.domain == domain && a.data_type == data_type && !a.is_single
                    && a.array_size == count as i64
            })?;
            payload(attr.values_ptr)
        };
        // Share backing bytes without changing the writer's allocation order.
        let counts = built.counts();
        macro_rules! column {
            ($name:expr, $domain:expr, $type:expr, $values:expr) => {{
                let values = $values;
                let unchanged = sharing == GeometrySharing::UnchangedVerticesAndEdges
                    && matches!($name, "position" | ".edge_verts");
                let compare = matching_columns && native;
                (unchanged || compare).then(|| {
                    let source = by_name($name, $domain, $type, values.len())?;
                    let bytes = bytemuck::cast_slice(&values);
                    if unchanged {
                        (source.len() == bytes.len()).then_some(ColumnBytes::Shared(source))
                    } else {
                        share_column(source, bytes)
                    }
                }).flatten().unwrap_or_else(|| ColumnBytes::from_words(values, endian))
            }};
        }
        let mut attrs = vec![
            OutAttr {
                name: "position".into(),
                data_type: DT_FLOAT3,
                domain: DOMAIN_POINT,
                count: built.positions.len(),
                bytes: column!("position", DOMAIN_POINT, DT_FLOAT3, built.positions),
                existing: None,
            },
            OutAttr {
                name: ".edge_verts".into(),
                data_type: DT_INT32_2D,
                domain: DOMAIN_EDGE,
                count: built.edges.len(),
                bytes: column!(".edge_verts", DOMAIN_EDGE, DT_INT32_2D, built.edges),
                existing: None,
            },
            OutAttr {
                name: ".corner_vert".into(),
                data_type: DT_INT32,
                domain: DOMAIN_CORNER,
                count: built.corner_verts.len(),
                bytes: column!(".corner_vert", DOMAIN_CORNER, DT_INT32, built.corner_verts),
                existing: None,
            },
            OutAttr {
                name: ".corner_edge".into(),
                data_type: DT_INT32,
                domain: DOMAIN_CORNER,
                count: built.corner_edges.len(),
                bytes: column!(".corner_edge", DOMAIN_CORNER, DT_INT32, built.corner_edges),
                existing: None,
            },
        ];
        if !built.uvs.is_empty() {
            attrs.push(OutAttr {
                name: uv_name.clone(),
                data_type: DT_FLOAT2,
                domain: DOMAIN_CORNER,
                count: built.uvs.len(),
                bytes: column!(uv_name.as_str(), DOMAIN_CORNER, DT_FLOAT2, built.uvs),
                existing: None,
            });
        }
        if !built.material_indices.is_empty() {
            attrs.push(OutAttr {
                name: "material_index".into(),
                data_type: DT_INT32,
                domain: DOMAIN_FACE,
                count: built.material_indices.len(),
                bytes: column!("material_index", DOMAIN_FACE, DT_INT32, built.material_indices),
                existing: None,
            });
        }
        if !built.sharp_face.is_empty() {
            attrs.push(OutAttr {
                name: "sharp_face".into(),
                data_type: DT_BOOL,
                domain: DOMAIN_FACE,
                count: built.sharp_face.len(),
                bytes: encode_bools(&built.sharp_face).into(),
                existing: None,
            });
        }
        if !built.sharp_edge.is_empty() {
            attrs.push(OutAttr {
                name: "sharp_edge".into(),
                data_type: DT_BOOL,
                domain: DOMAIN_EDGE,
                count: built.sharp_edge.len(),
                bytes: encode_bools(&built.sharp_edge).into(),
                existing: None,
            });
        }
        let extra_start = attrs.len();
        attrs.extend(extra_attrs.into_iter().map(|mut attr| {
            if matching_columns
                && let ColumnBytes::Owned(bytes) = &attr.bytes
                && let Some(source) = by_name(&attr.name, attr.domain, attr.data_type, attr.count)
                && let Some(payload) = share_column(source, bytes)
            {
                attr.bytes = payload;
            }
            attr
        }));
        let poly_data = if built.face_offsets.is_empty() {
            None
        } else {
            let bytes = (matching_columns && native).then(|| {
                share_column(payload(me.ptr("poly_offset_indices"))?, bytemuck::cast_slice(&built.face_offsets))
            }).flatten();
            Some(bytes.unwrap_or_else(|| ColumnBytes::from_words(built.face_offsets, endian)))
        };

        self.finish_geometry_plan(me, schema, inspect, GeometryColumns {
            attrs, extra_start, counts, poly_data, uv_name,
            sharp_edge: !built.sharp_edge.is_empty(),
            bounded_positions: built.bounded_positions,
            remesh: match sharing {
                GeometrySharing::Remesh { preserve_attributes } => Some(preserve_attributes),
                _ => None,
            },
        }, drop_incompatible)
    }

    fn finish_geometry_plan(
        &self,
        me: Value<'_>,
        schema: AttrSchema,
        inspect: Inspect,
        columns: GeometryColumns,
        drop_incompatible: bool,
    ) -> Result<RewritePlan> {
        let GeometryColumns { mut attrs, extra_start, counts: lengths, poly_data, uv_name, sharp_edge, bounded_positions, remesh } = columns;
        let doc = self.document();
        let keep_active = active_uv_valid(me, &inspect);
        let default_name_ok = inspect.uv.default != 0
            && me.has_local_block(inspect.uv.default)
            && inspect.uv.default_name == inspect.uv.active_name;
        let default_layer_survives = inspect.uv.default != 0
            && me.has_local_block(inspect.uv.default)
            && !inspect.uv.default_name.is_empty()
            && inspect.uv.default_name != uv_name
            && inspect.attrs.iter().any(|attr| {
                attr.domain == DOMAIN_CORNER
                    && attr.data_type == DT_FLOAT2
                    && attr.name == inspect.uv.default_name
            });
        let extra_keys: HashSet<(&str, i8)> = attrs[extra_start..].iter()
            .map(|a| (a.name.as_str(), a.domain)).collect();
        let mut preserved = Vec::new();
        let mut keep = HashSet::new();
        let mut superseded = Vec::new();
        for attr in &inspect.attrs {
            let is_material = attr.name == "material_index"
                && attr.domain == DOMAIN_FACE
                && attr.data_type == DT_INT32;
            let is_sharp_face = attr.name == "sharp_face"
                && attr.domain == DOMAIN_FACE
                && attr.data_type == DT_BOOL;
            let is_sharp_edge = attr.name == "sharp_edge"
                && attr.domain == DOMAIN_EDGE
                && attr.data_type == DT_BOOL;
            let is_uv = attr.domain == DOMAIN_CORNER && attr.data_type == DT_FLOAT2;
            let is_extra_replaced = extra_keys.contains(&(attr.name.as_str(), attr.domain));
            let replaced = attr.is_core()
                || is_material
                || is_sharp_face
                || is_extra_replaced
                || (is_sharp_edge && sharp_edge)
                || (is_uv && (uv_name.is_empty() || attr.name == uv_name))
                || match remesh {
                    Some(preserve) => !preserve || !attr.is_single || is_sharp_edge,
                    None => is_transient_selection(attr),
                };
            if replaced {
                if !attr.known {
                    return Err(ShimError::unsupported(format!(
                        "unsupported storage for mesh attribute '{}'",
                        attr.name
                    )));
                }
                superseded.extend(attr.refs());
                continue;
            }
            if !attr.known {
                return Err(ShimError::unsupported(format!(
                    "unsupported storage for mesh attribute '{}'",
                    attr.name
                )));
            }
            let compatible = if attr.is_single {
                true
            } else {
                match attr.domain {
                    DOMAIN_POINT..=DOMAIN_CORNER => attr.array_size == lengths[attr.domain as usize] as i64,
                    _ => false,
                }
            };
            if !compatible {
                if drop_incompatible {
                    superseded.extend(attr.refs());
                    continue;
                }
                // A layer of an empty domain stores nothing: its new elements take the default.
                if attr.array_size == 0 && (DOMAIN_POINT..=DOMAIN_CORNER).contains(&attr.domain)
                    && let Some(width) = attr_elem_size(attr.data_type)
                {
                    let count = lengths[attr.domain as usize];
                    superseded.extend(attr.refs());
                    // Blender's new colors are white; everything else is zero.
                    let bytes = match attr.data_type {
                        DT_COLOR_BYTE => vec![u8::MAX; count * width],
                        DT_COLOR_FLOAT => {
                            let one = match me.header().endian { Endian::Little => 1f32.to_le_bytes(), Endian::Big => 1f32.to_be_bytes() };
                            one.repeat(count * width / 4)
                        }
                        _ => vec![0; count * width],
                    };
                    preserved.push(OutAttr {
                        name: attr.name.clone(),
                        data_type: attr.data_type,
                        domain: attr.domain,
                        count,
                        bytes: bytes.into(),
                        existing: None,
                    });
                    continue;
                }
                return Err(ShimError::unsupported(format!(
                    "mesh rewrite would drop attribute '{}' whose domain count changes",
                    attr.name
                )));
            }
            keep.extend(attr.refs());
            preserved.push(OutAttr {
                name: attr.name.clone(),
                data_type: attr.data_type,
                domain: attr.domain,
                count: 0,
                bytes: Vec::new().into(),
                existing: Some(attr.record.clone()),
            });
        }

        attrs.extend(preserved);
        let typed = bounded_positions && lengths[3] - 2 * lengths[2] <= i32::MAX as usize / 3
            && attrs.iter().enumerate().all(|(i, attr)| {
                if attr.existing.is_some() {
                    false
                } else if i < extra_start {
                    is_proven_render_column(attr) || (attr.name == uv_name && attr.domain == DOMAIN_CORNER
                        && attr.data_type == DT_FLOAT2)
                } else {
                    matches!((attr.name.as_str(), attr.domain, attr.data_type),
                        (".select_vert", DOMAIN_POINT, DT_BOOL)
                        | (".select_edge", DOMAIN_EDGE, DT_BOOL)
                        | (".select_poly", DOMAIN_FACE, DT_BOOL))
                }
            });
        keep.extend([
            me.ptr("mat"),
            me.ptr("active_color_attribute"),
            me.ptr("default_color_attribute"),
        ]);
        let old_poly = me.ptr("poly_offset_indices");
        if inspect.array_old != 0 {
            superseded.push(inspect.array_old);
        }
        if old_poly != 0 {
            superseded.push(old_poly);
        }
        let uv = if uv_name.is_empty() {
            for address in [
                inspect.uv.active,
                inspect.uv.default,
                inspect.uv.stencil,
                inspect.uv.clone,
            ] {
                if address != 0 && me.has_local_block(address) {
                    superseded.push(address);
                }
            }
            UvPlan::Clear
        } else if keep_active {
            let active = inspect.uv.active;
            let default_kept = (default_name_ok || default_layer_survives)
                && inspect.uv.default != 0
                && inspect.uv.default != active;
            let default_name = if default_kept {
                None
            } else {
                Some(inspect.uv.active_name.clone())
            };
            keep.insert(active);
            if default_kept {
                keep.insert(inspect.uv.default);
            }
            for address in [inspect.uv.stencil, inspect.uv.clone, inspect.uv.default] {
                if address != 0 && !keep.contains(&address) && me.has_local_block(address) {
                    superseded.push(address);
                }
            }
            UvPlan::Keep {
                active,
                default: inspect.uv.default,
                default_name,
            }
        } else {
            for address in [
                inspect.uv.active,
                inspect.uv.default,
                inspect.uv.stencil,
                inspect.uv.clone,
            ] {
                if address != 0 && me.has_local_block(address) {
                    superseded.push(address);
                }
            }
            UvPlan::Allocate {
                name: if uv_name.is_empty() {
                    "UVMap".into()
                } else {
                    uv_name
                },
            }
        };
        let history = me.ptr("mselect");
        if history != 0 && me.has_local_block(history) {
            superseded.push(history);
        }

        let mut seen = HashSet::new();
        let delete_addrs = superseded
            .into_iter()
            .filter(|&address| {
                address != 0
                    && !keep.contains(&address)
                    && me.has_local_block(address)
                    && seen.insert(address)
            })
            .collect();

        let mesh_sdna = doc
            .dna()
            .find("Mesh")
            .ok_or_else(|| ShimError::unsupported("blend schema has no Mesh type"))?;
        let mut counts = Vec::new();
        let [vertices, edges, faces, corners] = lengths;
        for (field, value) in [
            ("totvert", vertices),
            ("totedge", edges),
            ("totpoly", faces),
            ("totloop", corners),
            ("verts_num", vertices),
            ("edges_num", edges),
            ("faces_num", faces),
            ("corners_num", corners),
        ] {
            if doc.dna().field(mesh_sdna, field).is_some() {
                counts.push((field, i64::try_from(value).unwrap()));
            }
        }
        let has_poly_field = doc.dna().field(mesh_sdna, "poly_offset_indices").is_some();
        if !has_poly_field {
            return Err(ShimError::unsupported(
                "blend schema has no Mesh.poly_offset_indices",
            ));
        }
        let uv_fields = [
            doc.dna()
                .field(mesh_sdna, "active_uv_map_attribute")
                .is_some(),
            doc.dna()
                .field(mesh_sdna, "default_uv_map_attribute")
                .is_some(),
            doc.dna()
                .field(mesh_sdna, "stencil_uv_map_attribute")
                .is_some(),
            doc.dna()
                .field(mesh_sdna, "clone_uv_map_attribute")
                .is_some(),
        ];
        Ok(RewritePlan {
            owner: me.old(),
            schema,
            attrs,
            delete_addrs,
            counts,
            poly_data,
            topology_proof: Some(if typed { super::MeshTopologyProof::Typed } else { super::MeshTopologyProof::Inspect }),
            uv,
            uv_fields,
        })
    }

    fn apply_plan(&mut self, plan: RewritePlan) -> Result<()> {
        self.apply_plan_with(plan, true, |_| Ok(()))
    }

    fn apply_plan_with(&mut self, plan: RewritePlan, reset_selection:bool, patch:impl FnOnce(&mut Edit<'_>)->Result<()>) -> Result<()> {
        self.apply_plan_between(plan, reset_selection, |_| Ok(()), patch)
    }

    fn apply_plan_between(
        &mut self, plan: RewritePlan, reset_selection: bool,
        before: impl FnOnce(&mut Edit<'_>) -> Result<()>,
        after: impl FnOnce(&mut Edit<'_>) -> Result<()>,
    ) -> Result<()> {
        let _phase = super::file_phase("mesh.commit");
        let owner = plan.owner;
        let key = mesh_key(owner);
        self.edit(move |e| {
            before(e)?;
            let schema = &plan.schema;
            let header = schema.header;
            if reset_selection && plan.topology_proof.is_some() {
                let me = e.value(key)?;
                if me.field("mselect").is_some() { e.ptr(key,"mselect",0)?; }
                if me.field("totselect").is_some() { e.int(key,"totselect",0)?; }
                if me.field("act_face").is_some() { e.int(key,"act_face",-1)?; }
            }
            let dna = e.file.dna();
            let attr_sdna = dna.find("Attribute")
                .ok_or_else(|| ShimError::unsupported("missing SDNA type Attribute"))?;
            let array_sdna = dna.find("AttributeArray")
                .ok_or_else(|| ShimError::unsupported("missing SDNA type AttributeArray"))?;
            let len = plan.attrs.len();
            let record_bytes = len.checked_mul(schema.attr_size)
                .ok_or_else(|| ShimError::range("block size overflow"))?;
            let mut records = vec![0u8; record_bytes];
            let mut blocks = Vec::with_capacity(len * 3 + 2);
            let first = e.next_address();
            let mut push = |sdna, count, payload| -> Result<u64> {
                let addr = (blocks.len() as u64).checked_mul(8).and_then(|n| first.checked_add(n))
                    .ok_or_else(|| ShimError::range("address space exhausted"))?;
                blocks.push((sdna, count, payload));
                Ok(addr)
            };
            for (attr, record) in plan.attrs.into_iter().zip(records.chunks_exact_mut(schema.attr_size)) {
                if let Some(existing) = attr.existing {
                    record.copy_from_slice(&existing);
                    continue;
                }
                let mut name = attr.name.into_bytes();
                name.push(0);
                let name_addr = push(0, 1, ColumnBytes::Owned(name).raw_payload()?)?;
                let data = attr.bytes.raw_payload()?;
                let data_addr = if data.is_empty() { 0 } else { push(0, 1, data)? };
                let mut array = vec![0u8; schema.array_size];
                put_ptr(&mut array, schema.array_data, data_addr, header)?;
                put_i64(&mut array, schema.array_len, attr.count as i64, header)?;
                let array_addr = push(array_sdna, 1, array.into())?;
                put_ptr(record, schema.attr_name, name_addr, header)?;
                put_i16(record, schema.attr_type, attr.data_type, header)?;
                record[schema.attr_domain] = attr.domain as u8;
                put_ptr(record, schema.attr_data, array_addr, header)?;
            }
            let attr_address = if len == 0 { 0 } else { push(attr_sdna, len, records.into())? };
            let poly_addr = if let Some(bytes) = plan.poly_data {
                let data = bytes.raw_payload()?;
                if data.is_empty() { 0 } else { push(0, 1, data)? }
            } else { 0 };
            e.append_data_columns(owner, blocks.into_iter())?;
            if plan.topology_proof.is_some() {
                for &(field, value) in &plan.counts {
                    e.int(key, field, value)?;
                }
                e.ptr(key, "poly_offset_indices", poly_addr)?;
            }
            e.ptr(key, "attribute_storage.dna_attributes", attr_address)?;
            e.int(
                key,
                "attribute_storage.dna_attributes_num",
                len as i64,
            )?;
            match &plan.uv {
                UvPlan::Unchanged => {}
                UvPlan::Clear => {
                    set_optional_ptr(e, key, "active_uv_map_attribute", plan.uv_fields[0], 0)?;
                    set_optional_ptr(e, key, "default_uv_map_attribute", plan.uv_fields[1], 0)?;
                    set_optional_ptr(e, key, "stencil_uv_map_attribute", plan.uv_fields[2], 0)?;
                    set_optional_ptr(e, key, "clone_uv_map_attribute", plan.uv_fields[3], 0)?;
                }
                UvPlan::Keep {
                    active,
                    default,
                    default_name,
                } => {
                    set_optional_ptr(
                        e,
                        key,
                        "active_uv_map_attribute",
                        plan.uv_fields[0],
                        *active,
                    )?;
                    let default_addr = if let Some(name) = default_name {
                        if plan.uv_fields[1] {
                            let mut bytes = name.as_bytes().to_vec();
                            bytes.push(0);
                            e.raw(owner, &bytes)?.old
                        } else {
                            0
                        }
                    } else {
                        *default
                    };
                    set_optional_ptr(
                        e,
                        key,
                        "default_uv_map_attribute",
                        plan.uv_fields[1],
                        default_addr,
                    )?;
                    set_optional_ptr(e, key, "stencil_uv_map_attribute", plan.uv_fields[2], 0)?;
                    set_optional_ptr(e, key, "clone_uv_map_attribute", plan.uv_fields[3], 0)?;
                }
                UvPlan::Allocate { name } => {
                    let mut bytes = name.as_bytes().to_vec();
                    bytes.push(0);
                    let active_name = if plan.uv_fields[0] {
                        e.raw(owner, &bytes)?.old
                    } else {
                        0
                    };
                    let default_name = if plan.uv_fields[1] {
                        e.raw(owner, &bytes)?.old
                    } else {
                        0
                    };
                    set_optional_ptr(
                        e,
                        key,
                        "active_uv_map_attribute",
                        plan.uv_fields[0],
                        active_name,
                    )?;
                    set_optional_ptr(
                        e,
                        key,
                        "default_uv_map_attribute",
                        plan.uv_fields[1],
                        default_name,
                    )?;
                    set_optional_ptr(e, key, "stencil_uv_map_attribute", plan.uv_fields[2], 0)?;
                    set_optional_ptr(e, key, "clone_uv_map_attribute", plan.uv_fields[3], 0)?;
                }
            }
            for &address in &plan.delete_addrs {
                e.delete(Key::data(owner, address))?;
            }
            if let Some(proof) = plan.topology_proof {
                e.note_mesh_topology(owner, proof);
            }
            after(e)
        })
    }
}

struct MeshSummary {
    has_uv: bool,
    has_material_index: bool,
    has_sharp_face: bool,
}

impl MeshSummary {
    fn from_attrs(attrs: &[OldAttr]) -> Self {
        Self {
            has_uv: attrs.iter().any(|attr| attr.domain == DOMAIN_CORNER && attr.data_type == DT_FLOAT2),
            has_material_index: attrs.iter().any(|attr| {
                attr.name == "material_index" && attr.domain == DOMAIN_FACE && attr.data_type == DT_INT32
            }),
            has_sharp_face: attrs.iter().any(|attr| {
                attr.name == "sharp_face" && attr.domain == DOMAIN_FACE && attr.data_type == DT_BOOL
            }),
        }
    }
}

fn mesh_summary(me: Value<'_>, schema: &AttrSchema) -> Result<MeshSummary> {
    Ok(MeshSummary::from_attrs(&inspect_attrs(me, schema)?.attrs))
}

pub(crate) fn blend_mesh_to_bmesh(mesh: &ba_blend::mesh::Mesh) -> Result<crate::bmesh::Mesh> {
    let positions = mesh
        .positions
        .iter()
        .map(|position| Vec3::from_array(*position))
        .collect();
    let mut edges = Vec::with_capacity(mesh.edges.len());
    for &[a, b] in &mesh.edges {
        if a < 0 || b < 0 {
            return Err(ShimError::invalid("negative mesh edge index"));
        }
        edges.push([a as usize, b as usize]);
    }
    let faces_count = mesh.face_count();
    let mut faces = Vec::with_capacity(faces_count);
    let uvs = mesh.uvs.as_ref();
    for face in 0..faces_count {
        let start = usize::try_from(mesh.face_offsets[face])
            .map_err(|_| ShimError::invalid("invalid face offset"))?;
        let end = usize::try_from(mesh.face_offsets[face + 1])
            .map_err(|_| ShimError::invalid("invalid face offset"))?;
        let mut corners = Vec::with_capacity(end.saturating_sub(start));
        for index in start..end {
            let vertex = usize::try_from(mesh.corner_verts[index])
                .map_err(|_| ShimError::invalid("invalid corner vertex"))?;
            let uv = if uvs.len() == mesh.corner_verts.len() {
                Vec2::from_array(uvs[index])
            } else {
                Vec2::ZERO
            };
            corners.push(crate::bmesh::Corner { vertex, uv });
        }
        let material = u32::try_from(mesh.material_indices.get(face).copied().unwrap_or(0))
            .map_err(|_| ShimError::invalid("negative material index"))?;
        let smooth = !mesh.sharp_face.get(face).copied().unwrap_or(false);
        faces.push(crate::bmesh::Face {
            corners,
            material,
            smooth,
        });
    }
    let out = crate::bmesh::Mesh {
        positions,
        edges,
        faces,
        attrs: crate::bmesh::MeshAttrs::default(),
    };
    out.validate()
        .map_err(|error| ShimError::invalid(format!("{error:#}")))?;
    Ok(out)
}

fn bmesh_to_geometry(mesh: &crate::bmesh::Mesh, summary: &MeshSummary) -> Result<MeshGeometry> {
    mesh.validate()
        .map_err(|error| ShimError::invalid(format!("{error:#}")))?;
    let mut edges = Vec::with_capacity(mesh.edges.len());
    for &[a, b] in &mesh.edges {
        let a = i32::try_from(a).map_err(|_| ShimError::range("mesh vertex index overflow"))?;
        let b = i32::try_from(b).map_err(|_| ShimError::range("mesh vertex index overflow"))?;
        edges.push([a, b]);
    }
    let mut face_offsets = Vec::new();
    let mut corner_verts = Vec::new();
    let mut uvs = Vec::new();
    let mut material_indices = Vec::new();
    let mut sharp_face = Vec::new();
    let any_material = mesh.faces.iter().any(|face| face.material != 0);
    let any_flat = mesh.faces.iter().any(|face| !face.smooth);
    let emit_uv = summary.has_uv;
    let emit_material = summary.has_material_index || any_material;
    let emit_sharp = summary.has_sharp_face || any_flat;
    if !mesh.faces.is_empty() {
        face_offsets.push(0);
    }
    for face in &mesh.faces {
        for corner in &face.corners {
            corner_verts.push(
                i32::try_from(corner.vertex)
                    .map_err(|_| ShimError::range("mesh vertex index overflow"))?,
            );
            if emit_uv {
                uvs.push(corner.uv.to_array());
            }
        }
        face_offsets.push(
            i32::try_from(corner_verts.len())
                .map_err(|_| ShimError::range("mesh corner count overflow"))?,
        );
        if emit_material {
            material_indices.push(
                i32::try_from(face.material)
                    .map_err(|_| ShimError::range("mesh material index overflow"))?,
            );
        }
        if emit_sharp {
            sharp_face.push(!face.smooth);
        }
    }
    Ok(MeshGeometry {
        positions: mesh
            .positions
            .iter()
            .map(|position| position.to_array())
            .collect(),
        edges,
        face_offsets,
        corner_verts,
        uvs,
        material_indices,
        sharp_face,
        sharp_edge: Vec::new(),
    })
}

fn attr_elem_size(data_type: i16) -> Option<usize> {
    Some(match data_type {
        DT_BOOL | 1 => 1,
        2 | DT_INT32 | DT_FLOAT | DT_COLOR_BYTE => 4,
        DT_INT32_2D | DT_FLOAT2 => 8,
        DT_FLOAT3 => 12,
        DT_COLOR_FLOAT | 11 | 13 => 16,
        8 => 64,
        _ => return None,
    })
}

pub(super) fn decode_attr_elems(
    data_type: i16,
    raw: &[u8],
    count: usize,
    is_single: bool,
    endian: Endian,
) -> Option<Vec<crate::bmesh::attrs::AttrElem>> {
    use crate::bmesh::attrs::AttrElem;
    let elem_size = attr_elem_size(data_type)?;
    let read_i16 = |s: &[u8]| endian.u16(s.try_into().unwrap()) as i16;
    let read_i32 = |s: &[u8]| endian.u32(s.try_into().unwrap()) as i32;
    let read_f32 = |s: &[u8]| f32::from_bits(endian.u32(s.try_into().unwrap()));
    let parse_one = |chunk: &[u8]| -> AttrElem {
        match data_type {
            DT_BOOL => AttrElem::Bool(chunk[0] != 0),
            1 => AttrElem::Int8(chunk[0] as i8),
            2 => AttrElem::Int16_2([read_i16(&chunk[0..2]), read_i16(&chunk[2..4])]),
            DT_INT32 => AttrElem::Int(read_i32(&chunk[0..4])),
            DT_INT32_2D => AttrElem::Int2([read_i32(&chunk[0..4]), read_i32(&chunk[4..8])]),
            DT_FLOAT => AttrElem::Float(read_f32(&chunk[0..4])),
            DT_FLOAT2 => AttrElem::Float2([read_f32(&chunk[0..4]), read_f32(&chunk[4..8])]),
            DT_FLOAT3 => AttrElem::Float3([
                read_f32(&chunk[0..4]),
                read_f32(&chunk[4..8]),
                read_f32(&chunk[8..12]),
            ]),
            DT_COLOR_BYTE => AttrElem::ColorByte([chunk[0], chunk[1], chunk[2], chunk[3]]),
            DT_COLOR_FLOAT | 11 | 13 => AttrElem::ColorFloat([
                read_f32(&chunk[0..4]),
                read_f32(&chunk[4..8]),
                read_f32(&chunk[8..12]),
                read_f32(&chunk[12..16]),
            ]),
            8 => {
                let mut m = [0.0f32; 16];
                for (k, slot) in m.iter_mut().enumerate() {
                    *slot = read_f32(&chunk[k * 4..k * 4 + 4]);
                }
                AttrElem::Float4x4(m)
            }
            _ => unreachable!(),
        }
    };
    if is_single {
        if raw.len() < elem_size {
            return None;
        }
        let val = parse_one(&raw[..elem_size]);
        return Some(vec![val; count]);
    }
    if raw.len() < count * elem_size {
        return None;
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let off = i * elem_size;
        out.push(parse_one(&raw[off..off + elem_size]));
    }
    Some(out)
}

pub(super) fn encode_attr_elems(
    data_type: i16,
    elems: &[crate::bmesh::attrs::AttrElem],
    endian: Endian,
) -> Vec<u8> {
    encode_attr_rows(data_type, elems.len(), elems.iter().copied(), endian)
}

fn encode_attr_rows(
    data_type: i16,
    count: usize,
    elems: impl Iterator<Item = crate::bmesh::attrs::AttrElem>,
    endian: Endian,
) -> Vec<u8> {
    use crate::bmesh::attrs::AttrElem;
    let put_i32 = |out: &mut Vec<u8>, v: i32| match endian {
        Endian::Little => out.extend_from_slice(&v.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&v.to_be_bytes()),
    };
    let put_f32 = |out: &mut Vec<u8>, v: f32| match endian {
        Endian::Little => out.extend_from_slice(&v.to_le_bytes()),
        Endian::Big => out.extend_from_slice(&v.to_be_bytes()),
    };
    let put_short_pair = |out: &mut Vec<u8>, pair: [i16; 2]| {
        for value in pair {
            out.extend_from_slice(&match endian {
                Endian::Little => value.to_le_bytes(),
                Endian::Big => value.to_be_bytes(),
            });
        }
    };
    let mut out = Vec::with_capacity(count * attr_elem_size(data_type).unwrap_or(0));
    for el in elems {
        match (data_type, el) {
            (DT_BOOL, AttrElem::Bool(b)) => out.push(u8::from(b)),
            (1, AttrElem::Int8(v)) => out.push(v as u8),
            (DT_INT32, AttrElem::Int(v)) => put_i32(&mut out, v),
            (DT_INT32_2D, AttrElem::Int2([a, b])) => {
                put_i32(&mut out, a);
                put_i32(&mut out, b);
            }
            (DT_INT16_2D, AttrElem::Int16_2(pair)) => put_short_pair(&mut out, pair),
            (DT_INT16_2D, AttrElem::Int2(pair)) => put_short_pair(&mut out, pair.map(|v| v as i16)),
            (DT_FLOAT, AttrElem::Float(v)) => put_f32(&mut out, v),
            (DT_FLOAT2, AttrElem::Float2([a, b])) => {
                put_f32(&mut out, a);
                put_f32(&mut out, b);
            }
            (DT_FLOAT3, AttrElem::Float3([a, b, c])) => {
                put_f32(&mut out, a);
                put_f32(&mut out, b);
                put_f32(&mut out, c);
            }
            (DT_COLOR_BYTE, AttrElem::ColorByte(rgba)) => out.extend_from_slice(&rgba),
            (DT_COLOR_FLOAT | 11 | 13, AttrElem::ColorFloat(rgba)) => {
                for c in rgba {
                    put_f32(&mut out, c);
                }
            }
            (8, AttrElem::Float4x4(m)) => {
                for c in m {
                    put_f32(&mut out, c);
                }
            }
            _ => {}
        }
    }
    out
}

pub(super) struct ModifierLayer {
    pub(super) name: String,
    pub(super) data_type: i16,
    pub(super) domain: ba_blend::mesh::MeshDomain,
    pub(super) single: bool,
    pub(super) values: Vec<crate::bmesh::attrs::AttrElem>,
}

fn visit_mesh_extra_attrs(
    doc: &Blend<'_>,
    me: Value<'_>,
    counts: [usize; 4],
    include_primary_uv: bool,
    mut visit: impl FnMut(&OldAttr, Vec<crate::bmesh::attrs::AttrElem>),
) -> Result<()> {
    let Ok(schema) = require_modern_mesh(doc, me) else {
        return Ok(());
    };
    let inspect = inspect_attrs(me, &schema)?;
    let primary_uv = if !inspect.uv.active_name.is_empty() {
        inspect.uv.active_name.as_str()
    } else {
        inspect
            .attrs
            .iter()
            .find(|a| a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2 && a.name == "UVMap")
            .map_or("UVMap", |a| a.name.as_str())
    };
    for attr in &inspect.attrs {
        if !attr.known || attr.is_core() || is_transient_selection(attr)
            || matches!(
                (attr.name.as_str(), attr.domain, attr.data_type),
                ("material_index", DOMAIN_FACE, DT_INT32) | ("sharp_face", DOMAIN_FACE, DT_BOOL)
            )
            || (!include_primary_uv && attr.domain == DOMAIN_CORNER && attr.data_type == DT_FLOAT2 && attr.name == primary_uv)
        {
            continue;
        }
        let Some(&count) = counts.get(attr.domain as usize) else { continue };
        if !attr.is_single && attr.array_size as usize != count {
            continue;
        }
        if count == 0 && !attr.is_single && attr_elem_size(attr.data_type).is_some() {
            // Empty arrays still define interpolation and defaults for geometry
            // that the next edit creates (for example UV maps on wire edges).
            visit(attr, Vec::new());
            continue;
        }
        let Some(data) = me.local_payload(attr.values_ptr) else { continue };
        if let Some(values) = decode_attr_elems(
            attr.data_type, data, count, attr.is_single, schema.header.endian,
        ) {
            visit(attr, values);
        }
    }
    Ok(())
}

fn modifier_domain(domain: ba_blend::mesh::MeshDomain) -> i8 {
    use ba_blend::mesh::MeshDomain;
    match domain {
        MeshDomain::Point => DOMAIN_POINT,
        MeshDomain::Edge => DOMAIN_EDGE,
        MeshDomain::Face => DOMAIN_FACE,
        MeshDomain::Corner => DOMAIN_CORNER,
        MeshDomain::Other => unreachable!("modifier storage layer has a mesh domain"),
    }
}

pub(super) fn mesh_shape_layers(
    doc: &Blend<'_>,
    me: Value<'_>,
    nverts: usize,
    position: impl Fn(usize) -> Vec3,
) -> Vec<crate::bmesh::attrs::ShapeKeyLayer> {
    use crate::bmesh::attrs::ShapeKeyLayer;
    let Some(key) = me.follow("key") else { return Vec::new() };
    let endian = doc.header().endian;
    let read_f32 = |s: &[u8]| f32::from_bits(endian.u32(s.try_into().unwrap()));
    let mut layers = Vec::new();
    let mut basis = Vec::new();
    for (index, layer) in key.list("block").enumerate() {
        let raw = layer.data("data").unwrap_or(&[]);
        let point = |i| {
            let offset = i * 12;
            if (i + 1) * 12 <= raw.len() {
                Vec3::new(
                    read_f32(&raw[offset..offset + 4]),
                    read_f32(&raw[offset + 4..offset + 8]),
                    read_f32(&raw[offset + 8..offset + 12]),
                )
            } else {
                position(i)
            }
        };
        let is_basis = index == 0;
        let deltas = if is_basis {
            basis = (0..nverts).map(point).collect();
            vec![Vec3::ZERO; nverts]
        } else {
            basis.iter().enumerate().map(|(i, &p)| point(i) - p).collect()
        };
        layers.push(ShapeKeyLayer {
            name: layer.string("name").to_owned(),
            block_old: layer.old(),
            is_basis,
            deltas,
        });
    }
    layers
}

fn populate_bmesh_attrs(
    doc: &Blend<'_>,
    me: Value<'_>,
    authored: &ba_blend::mesh::Mesh,
    out: &mut crate::bmesh::Mesh,
    include_primary_uv: bool,
) -> Result<()> {
    use crate::bmesh::attrs::{
        AttrElem, CornerDomainAttr, DomainAttr, EdgeDomainAttr,
    };
    use std::collections::BTreeMap;

    if !authored.vertex_groups.is_empty() || !authored.weights.is_empty() {
        out.attrs.vertex_group_names = authored.vertex_groups.clone();
        out.attrs.vertex_weights = authored.weights.iter().map(<[_]>::to_vec).collect();
        out.attrs
            .vertex_weights
            .resize_with(out.positions.len(), Vec::new);
    }

    out.attrs.shape_keys = mesh_shape_layers(doc, me, out.positions.len(), |i| out.positions[i]);

    let n_verts = out.positions.len();
    let n_edges = out.edges.len();
    let n_faces = out.faces.len();
    let n_corners: usize = out.faces.iter().map(|f| f.corners.len()).sum();

    visit_mesh_extra_attrs(doc, me, [n_verts, n_edges, n_faces, n_corners], include_primary_uv, |attr, elems| {
        let default = AttrElem::layer_default(attr.data_type);
        match attr.domain {
            DOMAIN_POINT => {
                out.attrs.point_attrs.push(DomainAttr {
                    name: attr.name.clone(),
                    data_type: attr.data_type,
                    values: elems,
                });
            }
            DOMAIN_EDGE => {
                let mut map = BTreeMap::new();
                for (&[a, b], val) in out.edges.iter().zip(elems) {
                    map.insert([a.min(b), a.max(b)], val);
                }
                out.attrs.edge_attrs.push(EdgeDomainAttr {
                    name: attr.name.clone(),
                    data_type: attr.data_type,
                    default,
                    values: map,
                });
            }
            DOMAIN_FACE => {
                out.attrs.face_attrs.push(DomainAttr {
                    name: attr.name.clone(),
                    data_type: attr.data_type,
                    values: elems,
                });
            }
            DOMAIN_CORNER => {
                let mut per_face = Vec::with_capacity(n_faces);
                let mut cursor = 0usize;
                for f in &out.faces {
                    let len = f.corners.len();
                    per_face.push(elems[cursor..cursor + len].to_vec());
                    cursor += len;
                }
                out.attrs.corner_attrs.push(CornerDomainAttr {
                    name: attr.name.clone(),
                    data_type: attr.data_type,
                    default,
                    values: per_face,
                });
            }
            _ => {}
        }
    })
}

fn encode_bmesh_extra_attrs(
    mesh: &crate::bmesh::Mesh,
    endian: Endian,
    selection: Option<&crate::bmesh::EditSelection>,
) -> Result<Vec<OutAttr>> {
    use crate::bmesh::attrs::AttrElem;
    let mut out = Vec::new();
    let n_verts = mesh.positions.len();
    let n_edges = mesh.edges.len();
    let n_faces = mesh.faces.len();
    let selected = |out: &mut Vec<OutAttr>, domain: i8, name: &str, count: usize| {
        let Some(flags) = selection.map(|state| &state.flags[domain as usize]) else { return; };
        if flags.iter().any(|&x| x != 0) {
            let mut bytes: Vec<_> = flags.iter().take(count).map(|&x| u8::from(x != 0)).collect();
            bytes.resize(count, 0);
            out.push(OutAttr { name: String::from(name), data_type: DT_BOOL, domain, count, bytes: bytes.into(), existing: None });
        }
    };
    let encode_domain = |attr: &crate::bmesh::attrs::DomainAttr, count| {
        if attr.values.len() == count {
            return encode_attr_elems(attr.data_type, &attr.values, endian);
        }
        let fallback = attr.values.first().copied().map(AttrElem::zero_like).unwrap_or(AttrElem::Float(0.));
        let vals = attr.values.iter().copied().take(count)
            .chain(std::iter::repeat_n(fallback, count.saturating_sub(attr.values.len())));
        encode_attr_rows(attr.data_type, count, vals, endian)
    };

    for attr in &mesh.attrs.point_attrs {
        if selection.is_some() && attr.name == ".select_vert" { continue; }
        out.push(OutAttr {
            name: attr.name.clone(),
            data_type: attr.data_type,
            domain: DOMAIN_POINT,
            count: n_verts,
            bytes: encode_domain(attr, n_verts).into(),
            existing: None,
        });
    }
    selected(&mut out, DOMAIN_POINT, ".select_vert", n_verts);
    for attr in &mesh.attrs.edge_attrs {
        if selection.is_some() && attr.name == ".select_edge" { continue; }
        let vals = mesh.edges.iter().map(|&[a, b]| {
            attr.values.get(&[a.min(b), a.max(b)]).copied().unwrap_or(attr.default)
        });
        out.push(OutAttr {
            name: attr.name.clone(),
            data_type: attr.data_type,
            domain: DOMAIN_EDGE,
            count: n_edges,
            bytes: encode_attr_rows(attr.data_type, n_edges, vals, endian).into(),
            existing: None,
        });
    }
    selected(&mut out, DOMAIN_EDGE, ".select_edge", n_edges);
    for attr in &mesh.attrs.face_attrs {
        if selection.is_some() && attr.name == ".select_poly" { continue; }
        out.push(OutAttr {
            name: attr.name.clone(),
            data_type: attr.data_type,
            domain: DOMAIN_FACE,
            count: n_faces,
            bytes: encode_domain(attr, n_faces).into(),
            existing: None,
        });
    }
    selected(&mut out, DOMAIN_FACE, ".select_poly", n_faces);
    if mesh.attrs.corner_attrs.is_empty() { return Ok(out); }
    let n_corners: usize = mesh.faces.iter().map(|f| f.corners.len()).sum();
    for attr in &mesh.attrs.corner_attrs {
        let vals = mesh.faces.iter().enumerate().flat_map(|(fi, f)| {
            let len = f.corners.len();
            let row = attr.values.get(fi).filter(|row| row.len() == len)
                .map_or(&[][..], Vec::as_slice);
            row.iter().copied().chain(std::iter::repeat_n(attr.default, len - row.len()))
        });
        out.push(OutAttr {
            name: attr.name.clone(),
            data_type: attr.data_type,
            domain: DOMAIN_CORNER,
            count: n_corners,
            bytes: encode_attr_rows(attr.data_type, n_corners, vals, endian).into(),
            existing: None,
        });
    }
    Ok(out)
}
impl NativeEngine {
    /// The stored point positions of a mesh.
    pub(super) fn stored_positions(&self, mesh: Handle) -> Option<Vec<[f32; 3]>> {
        let doc = self.document();
        let me = self.value(mesh).ok()?;
        let schema = require_modern_mesh(doc, me).ok()?;
        if schema.header.endian != Endian::Little {
            return None;
        }
        let inspect = inspect_attrs(me, &schema).ok()?;
        let stored = StoredColumns { doc, me, owner: mesh.old(), attrs: &inspect.attrs };
        let [points, ..] = element_counts(me)?;
        let (bytes, _) = stored.rows("position", DOMAIN_POINT, DT_FLOAT3, points, 12)?;
        Some(bytes.as_chunks::<12>().0.iter().map(|row| {
            let [x, y, z] = row.as_chunks::<4>().0 else { unreachable!() };
            [f32::from_le_bytes(*x), f32::from_le_bytes(*y), f32::from_le_bytes(*z)]
        }).collect())
    }

    // The shared writer assigns DATA addresses in the ordinary Apply order.
    pub(super) fn try_write_direct_modifier(&mut self, mesh: Handle, modifier: &DirectModifier) -> Result<bool> {
        let plan = (|| -> Option<Result<RewritePlan>> {
            let doc = self.document();
            let me = self.value(mesh).ok()?;
            let schema = require_modern_mesh(doc, me).ok()?;
            // A deformation keeps every element, so weights and attributes
            // stay valid as they are.
            let deform = matches!(modifier, DirectModifier::Displace(_) | DirectModifier::Positions(_));
            if schema.header.endian != Endian::Little
                || !deform && (me.ptr("dvert") != 0 || me.ptr("vertex_group_names.first") != 0
                    || me.ptr("vdata.layers") != 0)
            {
                return None;
            }
            let counts = element_counts(me)?;
            let [points, edges, faces, corners] = counts;
            if faces == 0 || points == 0 || edges == 0 || corners == 0 {
                return None;
            }
            require_rewritable_mesh(me, counts, false).ok()?;
            let inspect = inspect_attrs(me, &schema).ok()?;
            let corner_maps = inspect.attrs.iter()
                .filter(|a| a.domain == DOMAIN_CORNER && a.data_type == DT_FLOAT2 && !is_transient_selection(a))
                .count();
            // With several maps only a valid active name picks the same one as
            // the mesh decoder.
            if corner_maps > 1 && !(deform && active_uv_valid(me, &inspect)) {
                return None;
            }
            let uv_name = rewrite_uv_name(me, &inspect, corner_maps > 0);
            let mut uv = false;
            let mut material = false;
            let mut sharp_face = false;
            let mut extras = Vec::new();
            for attr in &inspect.attrs {
                if attr.is_core() || attr.known && is_transient_selection(attr) {
                    continue;
                }
                match (attr.name.as_str(), attr.domain, attr.data_type) {
                    ("sharp_face", DOMAIN_FACE, DT_BOOL) if !sharp_face => sharp_face = true,
                    ("material_index", DOMAIN_FACE, DT_INT32) if deform && !material => material = true,
                    (name, DOMAIN_CORNER, DT_FLOAT2) if !uv && name == uv_name => uv = true,
                    ("custom_normal", ..) => return None,
                    _ if !deform => return None,
                    // Apply leaves layers it cannot decode where they are.
                    _ if !attr.known || attr.data_type > DT_COLOR_FLOAT => (),
                    _ => extras.push(attr),
                }
            }
            if uv != (corner_maps > 0) {
                return None;
            }

            let stored = StoredColumns { doc, me, owner: mesh.old(), attrs: &inspect.attrs };
            let copies = match modifier {
                DirectModifier::Positions(_) | DirectModifier::Displace(_) => 1,
                DirectModifier::Mirror(_) => 2,
                DirectModifier::Array(array) => array.count as usize,
            };
            if copies == 0 || (!deform && uv)
                || points.max(corners).checked_mul(copies + 1)? > 64_000_000
            {
                return None;
            }
            let points_out = points.checked_mul(copies)?;
            let edges_out = edges.checked_mul(copies)?;
            let faces_out = faces.checked_mul(copies)?;
            let corners_out = corners.checked_mul(copies)?;
            if points_out > 8_000_000 || faces_out > 8_000_000 || edges_out > 24_000_000 {
                return None;
            }
            let (raw_positions, topology) = stored.cage(counts, deform)?;
            let uv = if uv {
                let (bytes, payload) = stored.rows(&uv_name, DOMAIN_CORNER, DT_FLOAT2, corners, 8)?;
                if !finite_floats(bytes) {
                    return None;
                }
                Some(payload)
            } else {
                None
            };
            let material = if material {
                let (bytes, payload) = stored.rows("material_index", DOMAIN_FACE, DT_INT32, faces, 4)?;
                let slots = me.int("totcol").max(1);
                let valid = |row: &[u8; 4]| (0..slots).contains(&i64::from(i32::from_le_bytes(*row)));
                if !bytes.as_chunks::<4>().0.iter().all(valid) {
                    return None;
                }
                Some(payload)
            } else {
                None
            };
            let mut layers = Vec::with_capacity(extras.len());
            for attr in extras {
                let count = *counts.get(usize::try_from(attr.domain).ok()?)?;
                let width = attr_elem_size(attr.data_type)?;
                let (bytes, payload) = stored.rows(&attr.name, attr.domain, attr.data_type, count, width)?;
                if attr.data_type == DT_BOOL && bytes.iter().any(|&value| value > 1) {
                    return None;
                }
                layers.push(OutAttr {
                    name: attr.name.clone(), data_type: attr.data_type, domain: attr.domain, count,
                    bytes: ColumnBytes::Shared(payload), existing: None,
                });
            }
            // The general path writes layers grouped by domain and `sharp_edge`
            // after the other edge layers.
            layers.sort_by_key(|a| (a.domain, a.domain == DOMAIN_EDGE && a.name == "sharp_edge"));
            let positions = apply_position_column(modifier, raw_positions, copies)?;
            let [edge_rows, offsets, corner_rows, links] =
                topology.repeat(copies, matches!(modifier, DirectModifier::Mirror(_)));
            let attr = |name: &str, domain, data_type, count, bytes| OutAttr {
                name: name.into(), data_type, domain, count, bytes, existing: None,
            };
            let mut attrs = vec![
                attr("position", DOMAIN_POINT, DT_FLOAT3, points_out, positions),
                attr(".edge_verts", DOMAIN_EDGE, DT_INT32_2D, edges_out, edge_rows),
                attr(".corner_vert", DOMAIN_CORNER, DT_INT32, corners_out, corner_rows),
                attr(".corner_edge", DOMAIN_CORNER, DT_INT32, corners_out, links),
            ];
            if let Some(uv) = uv {
                attrs.push(attr(&uv_name, DOMAIN_CORNER, DT_FLOAT2, corners, ColumnBytes::Shared(uv)));
            }
            if let Some(material) = material {
                attrs.push(attr("material_index", DOMAIN_FACE, DT_INT32, faces, ColumnBytes::Shared(material)));
            }
            if sharp_face {
                let (bytes, payload) = stored.rows("sharp_face", DOMAIN_FACE, DT_BOOL, faces, 1)?;
                if bytes.iter().any(|&value| value > 1) {
                    return None;
                }
                let column = if copies == 1 {
                    ColumnBytes::Shared(payload)
                } else {
                    ColumnBytes::Owned(bytes.repeat(copies))
                };
                attrs.push(attr("sharp_face", DOMAIN_FACE, DT_BOOL, faces_out, column));
            }
            let extra_start = attrs.len();
            attrs.extend(layers);
            Some(self.finish_geometry_plan(me, schema, inspect, GeometryColumns {
                extra_start,
                attrs,
                counts: [points_out, edges_out, faces_out, corners_out],
                poly_data: Some(offsets),
                uv_name,
                sharp_edge: false,
                bounded_positions: true,
                remesh: None,
            }, false))
        })().transpose()?;
        if let Some(mut plan) = plan {
            // A deformation keeps the other layers of the validated mesh, and
            // they cannot make the render mesh invalid.
            if matches!(modifier, DirectModifier::Displace(_) | DirectModifier::Positions(_))
                && plan.topology_proof == Some(super::MeshTopologyProof::Inspect)
            {
                plan.topology_proof = Some(super::MeshTopologyProof::Local);
            }
            self.apply_plan(plan)?;
            return Ok(true);
        }
        Ok(false)
    }

    // The caller must have applied ordinary Apply validation to `cage`. Its
    // columns are written as they are, without a second MeshGeometry.
    pub(super) fn try_write_prepared_modifier(
        &mut self,
        mesh: Handle,
        cage: &ba_blend::mesh::Mesh,
        uvs: &[[f32; 2]],
    ) -> Result<bool> {
        // Edges built here from corners alone are unique and linked already.
        let generated = cage.edges.is_empty() && cage.corner_edges.is_empty();
        let completed;
        let (edges, links) = if cage.corner_edges.len() == cage.corner_verts.len() {
            (cage.edges.as_slice(), cage.corner_edges.as_slice())
        } else if cage.corner_edges.is_empty() {
            completed = crate::blend_bridge::cage_edge_columns(cage);
            (completed.edges.as_slice(), completed.corners.as_slice())
        } else {
            return Ok(false);
        };
        let doc = self.document();
        let me = self.value(mesh)?;
        let Ok(schema) = require_modern_mesh(doc, me) else { return Ok(false) };
        if me.ptr("dvert") != 0 || me.ptr("vertex_group_names.first") != 0 || me.ptr("vdata.layers") != 0 {
            return Ok(false);
        }
        let inspect = inspect_attrs(me, &schema)?;
        let mut uv_name = None;
        let mut has_material = false;
        let mut has_sharp_face = false;
        let mut has_sharp_edge = false;
        // Float colours are evaluated in their stored space. Byte colours are
        // decoded to linear, so the general path keeps their interpolation.
        let mut colors = Vec::new();
        for attr in &inspect.attrs {
            if attr.is_core() || attr.known && is_transient_selection(attr) {
                continue;
            }
            match (attr.name.as_str(), attr.domain, attr.data_type) {
                ("sharp_face", DOMAIN_FACE, DT_BOOL) if !has_sharp_face => has_sharp_face = true,
                ("material_index", DOMAIN_FACE, DT_INT32) if !has_material => has_material = true,
                ("sharp_edge", DOMAIN_EDGE, DT_BOOL) if attr.known && !cage.sharp_edge.is_empty() => has_sharp_edge = true,
                (name, DOMAIN_CORNER, DT_FLOAT2) if uv_name.is_none() => uv_name = Some(name),
                (name, domain @ (DOMAIN_POINT | DOMAIN_CORNER), DT_COLOR_FLOAT) if attr.known => {
                    colors.push((name, domain));
                }
                _ => return Ok(false),
            }
        }
        // Weld carries some scalar attributes through its internal color
        // channels. The writer already has the authoritative face columns;
        // transient selection never survives an Apply.
        let unexpected_color = cage.colors.iter().any(|carrier| {
            use ba_blend::mesh::MeshDomain;
            match (carrier.name.as_str(), carrier.domain) {
                (name, domain) if domain != MeshDomain::Other
                    && colors.contains(&(name, modifier_domain(domain))) => false,
                (".ba_pi.material_index" | ".ba_pb.sharp_face", MeshDomain::Face) => false,
                (".ba_pb.sharp_edge", MeshDomain::Edge) if !cage.sharp_edge.is_empty() => false,
                (name, domain) if domain != MeshDomain::Other => !name.strip_prefix(".ba_pb.").is_some_and(|name| {
                    inspect.attrs.iter().any(|a| a.name == name && a.domain == modifier_domain(domain)
                        && is_transient_selection(a))
                }),
                _ => true,
            }
        });
        let faces = cage.face_count();
        let empty_weights = !cage.weights.is_empty()
            && cage.weights.len() == cage.positions.len() && !cage.weights.has_entries();
        if faces == 0 || edges.len() > 24_000_000 || links.len() != cage.corner_verts.len()
            || !cage.weights.is_empty() && !empty_weights || !cage.vertex_groups.is_empty()
            || cage.custom_normals.is_some() || unexpected_color
            || uv_name.is_some_and(|name| {
                uvs.len() != cage.corner_verts.len()
                    || name != rewrite_uv_name(me, &inspect, true)
                    || !inspect.uv.active_name.is_empty() && inspect.uv.active_name != name
            })
        {
            return Ok(false);
        }
        // The source must pass the same checks as the general path, which
        // validates it before baking.
        let stored = StoredColumns { doc, me, owner: mesh.old(), attrs: &inspect.attrs };
        let Some(counts) = element_counts(me) else { return Ok(false) };
        let source_valid = schema.header.endian == Endian::Little
            && stored.cage(counts, false).is_some_and(|((positions, _), _)| finite_floats(positions))
            && uv_name.is_none_or(|name| {
                stored.rows(name, DOMAIN_CORNER, DT_FLOAT2, counts[3], 8)
                    .is_some_and(|(bytes, _)| finite_floats(bytes))
            });
        if !source_valid {
            return Ok(false);
        }
        if !generated && !(unique_edges(cage.positions.len(), edges.iter().map(|e| e.map(|v| v as usize)))
            && cage.face_offsets.windows(2).all(|pair| {
                let span = pair[0] as usize..pair[1] as usize;
                let face = &cage.corner_verts[span.clone()];
                face.iter().zip(face.iter().cycle().skip(1)).zip(&links[span]).all(|((&a, &b), &e)| {
                    edges.get(e as usize).is_some_and(|&[u, v]| (a, b) == (u, v) || (a, b) == (v, u))
                })
            }))
        {
            return Ok(false);
        }
        fn pad<T: Copy>(values: &[T], len: usize, default: T) -> Cow<'_, [T]> {
            if values.len() >= len {
                Cow::Borrowed(&values[..len])
            } else {
                let mut values = values.to_vec();
                values.resize(len, default);
                Cow::Owned(values)
            }
        }
        let materials = if has_material || cage.material_indices.iter().any(|&i| i != 0) {
            let max = me.int("totcol").max(1);
            if cage.material_indices.iter().take(faces).any(|&i| i < 0 || i64::from(i) >= max) {
                return Ok(false);
            }
            pad(&cage.material_indices, faces, 0)
        } else {
            Cow::Borrowed(&[][..])
        };
        let sharp_face = if has_sharp_face || cage.sharp_face.contains(&true) {
            pad(&cage.sharp_face, faces, false)
        } else {
            Cow::Borrowed(&[][..])
        };
        let built = BuiltGeometry {
            bounded_positions: cage.positions.iter().flatten().copied().all(crate::blend_bridge::safe_local_position),
            positions: Cow::Borrowed(&cage.positions),
            edges: Cow::Borrowed(edges),
            corner_verts: Cow::Borrowed(&cage.corner_verts),
            corner_edges: Cow::Borrowed(links),
            face_offsets: Cow::Borrowed(&cage.face_offsets),
            face_count: faces,
            uvs: Cow::Borrowed(if uv_name.is_some() { uvs } else { &[] }),
            material_indices: materials,
            sharp_face,
            sharp_edge: Cow::Borrowed(&[]),
        };
        if require_rewritable_mesh(me, built.counts(), false).is_err() {
            return Ok(false);
        }
        let mut extra_layers = Vec::with_capacity(colors.len() + 1);
        for &(name, domain) in &colors {
            let count = built.counts()[domain as usize];
            let Some(color) = cage.layer(name).filter(|color| {
                color.len() == count && color.data_type == DT_COLOR_FLOAT
                    && color.domain != ba_blend::mesh::MeshDomain::Other
                    && modifier_domain(color.domain) == domain
            }) else {
                return Ok(false);
            };
            extra_layers.push(OutAttr {
                name: name.into(), data_type: DT_COLOR_FLOAT, domain, count,
                bytes: color.data.to_vec().into(), existing: None,
            });
        }
        if has_sharp_edge || cage.sharp_edge.contains(&true) {
            extra_layers.push(OutAttr {
                name: "sharp_edge".into(), data_type: DT_BOOL, domain: DOMAIN_EDGE, count: edges.len(),
                bytes: encode_bools(&pad(&cage.sharp_edge, edges.len(), false)).into(), existing: None,
            });
        }
        // The general path writes these layers grouped by domain.
        extra_layers.sort_by_key(|attr| attr.domain);
        let plan = self.build_column_plan(
            me, schema, inspect, built, extra_layers, GeometrySharing::MatchingColumns(links), false,
        )?;
        self.apply_plan(plan)?;
        if empty_weights {
            self.replace_mesh_weight_rows(mesh, cage.weights.iter())?;
        }
        Ok(true)
    }

    fn mesh_summary_for(&self, mesh: Handle) -> Result<MeshSummary> {
        let doc = self.document();
        let me = self.value(mesh)?;
        let schema = require_modern_mesh(doc, me)?;
        mesh_summary(me, &schema)
    }

    /// Read a mesh as a native BMesh, capturing all CustomData/AttributeStorage layers
    /// (secondary UVs, vertex colors, custom_normal, sharp_edge, creases, custom attrs),
    /// vertex group weights, and shape keys so topology edits preserve and interpolate them.
    pub fn bmesh_read(&self, h: Handle) -> Result<crate::bmesh::Mesh> {
        self.bmesh_read_with_uv(h,false)
    }

    pub fn bmesh_read_detached(&self, h: Handle) -> Result<crate::bmesh::Mesh> {
        self.bmesh_read_with_uv(h,true)
    }

    fn bmesh_read_with_uv(&self, h: Handle, include_primary_uv: bool) -> Result<crate::bmesh::Mesh> {
        let mesh = self.mesh_target_read(h)?;
        let doc = self.document();
        let mut authored = doc.mesh_for_edit(mesh.old())?;
        let value = self.value(mesh)?;
        let active = value.string("active_uv_map_attribute");
        if let Some(uv) = authored.uv_map(active) {
            authored.uvs = uv.values.clone();
        }
        let mut out = blend_mesh_to_bmesh(&authored)?;
        populate_bmesh_attrs(doc, value, &authored, &mut out, include_primary_uv)?;
        Ok(out)
    }

    pub(super) fn modifier_layers(
        &self,
        owner: Value<'_>,
        mesh: &ba_blend::mesh::Mesh,
    ) -> Result<Vec<ModifierLayer>> {
        use ba_blend::mesh::MeshDomain;
        let counts = [mesh.positions.len(), mesh.edges.len(), mesh.face_count(), mesh.corner_verts.len()];
        let mut layers = Vec::new();
        visit_mesh_extra_attrs(self.document(), owner, counts, false, |attr, values| {
            let domain = [MeshDomain::Point, MeshDomain::Edge, MeshDomain::Face, MeshDomain::Corner]
                [attr.domain as usize];
            layers.push(ModifierLayer { name: attr.name.clone(), domain, data_type: attr.data_type, single: attr.is_single, values });
        })?;
        Ok(layers)
    }

    pub(super) fn write_modifier_geometry(
        &mut self,
        target: Handle,
        mut geometry: MeshGeometry,
        corner_edges: &[i32],
        layers: Vec<ModifierLayer>,
        strings: Vec<ba_blend::mesh::AttributeLayer>,
        // `None` keeps the stored vertex groups as they are.
        weights: Option<Vec<Vec<(u32, f32)>>>,
        has_groups: bool,
        shapes: &[crate::bmesh::attrs::ShapeKeyLayer],
    ) -> Result<()> {
        let target = self.mesh_target_write(target)?;
        let summary = self.mesh_summary_for(target)?;
        if !summary.has_uv {
            geometry.uvs.clear();
        }
        if !summary.has_material_index && geometry.material_indices.iter().all(|&i| i == 0) {
            geometry.material_indices.clear();
        }
        if !summary.has_sharp_face && !geometry.sharp_face.contains(&true) {
            geometry.sharp_face.clear();
        }
        let endian = self.document().header().endian;
        let preserve = !layers.is_empty() || !strings.is_empty() || weights.as_ref().is_none_or(|w| !w.is_empty())
            || has_groups || !shapes.is_empty();
        let mut attrs: Vec<_> = layers.into_iter().map(|layer| OutAttr {
            name: layer.name,
            data_type: layer.data_type,
            domain: modifier_domain(layer.domain),
            count: layer.values.len(),
            bytes: encode_attr_elems(layer.data_type, &layer.values, endian).into(),
            existing: None,
        }).collect();
        attrs.extend(strings.into_iter().map(|layer| OutAttr {
            data_type: layer.data_type,
            domain: modifier_domain(layer.domain),
            count: layer.len(),
            bytes: layer.data.to_vec().into(),
            existing: None,
            name: layer.name,
        }));
        attrs.sort_by_key(|attr| attr.domain);
        let plan = self.build_replace_plan(
            target, &geometry, false, attrs, preserve, GeometrySharing::MatchingColumns(corner_edges),
            EdgeOrder::FaceLoops,
        )?;
        self.apply_plan(plan)?;
        if let Some(mut weights) = weights && (!weights.is_empty() || has_groups) {
            weights.resize_with(geometry.positions.len(), Vec::new);
            self.replace_mesh_weights(target, &weights)?;
        }
        if !shapes.is_empty() {
            self.write_shape_layers(target, shapes, geometry.positions.len(), |i| Vec3::from(geometry.positions[i]))?;
        }
        Ok(())
    }

    /// Replace a mesh from a native BMesh, writing back all preserved/interpolated
    /// AttributeStorage layers, vertex group weights, and shape keys.
    pub fn bmesh_write(&mut self, h: Handle, mesh: &crate::bmesh::Mesh) -> Result<()> {
        let target = self.mesh_target_write(h)?;
        self.bmesh_write_on(target, mesh)
    }

    fn bmesh_write_on(&mut self, target: Handle, mesh: &crate::bmesh::Mesh) -> Result<()> {
        self.bmesh_write_on_with_uv(target, mesh, false, false, None, false)
    }

    pub fn bmesh_write_detached(&mut self, h: Handle, mesh: &crate::bmesh::Mesh) -> Result<()> {
        let target = self.mesh_target_write(h)?;
        self.bmesh_write_on_with_uv(target, mesh, false, false, None, true)
    }

    fn bmesh_write_on_with_uv(
        &mut self, target: Handle, mesh: &crate::bmesh::Mesh, ensure_uv: bool,
        reuse_vertices_and_edges: bool, selection: Option<&crate::bmesh::EditSelection>,
        detached: bool,
    ) -> Result<()> {
        let mut summary = self.mesh_summary_for(target)?;
        // Detached cages carry every UV map by name in the custom-data layers.
        summary.has_uv = !detached && (summary.has_uv || ensure_uv);
        let mut geometry = bmesh_to_geometry(mesh, &summary)?;
        // A face may name a slot the mesh does not have, as Blender's join does.
        let materials = std::mem::take(&mut geometry.material_indices);
        let endian = self.document().header().endian;
        let mut extra_attrs = encode_bmesh_extra_attrs(mesh, endian, selection)?;
        if summary.has_uv && geometry.corner_verts.is_empty() {
            let record=self.value(target)?;
            let schema=require_modern_mesh(self.document(),record)?;
            let inspect=inspect_attrs(record,&schema)?;
            let name=rewrite_uv_name(record,&inspect,true);
            extra_attrs.push(OutAttr {
                name,data_type:DT_FLOAT2,domain:DOMAIN_CORNER,count:0,
                bytes:Vec::new().into(),existing:None,
            });
        }
        let preserve = !extra_attrs.is_empty() || !mesh.attrs.vertex_group_names.is_empty()
            || !mesh.attrs.vertex_weights.is_empty() || !mesh.attrs.shape_keys.is_empty();
        if !materials.is_empty() {
            extra_attrs.push(OutAttr {
                name: "material_index".into(), data_type: DT_INT32, domain: DOMAIN_FACE,
                count: materials.len(), bytes: encode_words(&materials, endian).into(), existing: None,
            });
        }
        let sharing = if reuse_vertices_and_edges {
            GeometrySharing::UnchangedVerticesAndEdges
        } else {
            GeometrySharing::None
        };
        let plan = self.build_replace_plan(target, &geometry, false, extra_attrs, preserve, sharing, EdgeOrder::FaceLoops)?;
        let deform_or_shape = !mesh.attrs.vertex_weights.is_empty() || !mesh.attrs.vertex_group_names.is_empty()
            || !mesh.attrs.shape_keys.is_empty();
        let basis = deform_or_shape.then(|| self.topology_rewrite_basis()).flatten();
        self.apply_plan(plan)?;
        if !mesh.attrs.vertex_weights.is_empty() || !mesh.attrs.vertex_group_names.is_empty() {
            let mut weights = mesh.attrs.vertex_weights.clone();
            weights.resize_with(mesh.positions.len(), Vec::new);
            self.replace_mesh_weights(target, &weights)?;
        }
        if !mesh.attrs.shape_keys.is_empty() {
            self.write_shape_layers(target, &mesh.attrs.shape_keys, mesh.positions.len(), |i| mesh.positions[i])?;
        }
        self.finish_topology_rewrite(basis, target, super::MeshTopologyProof::Inspect);
        Ok(())
    }

    pub fn mesh_select_mode(&self) -> Result<u8> {
        let tools = self.ptr(self.active_scene()?, "tool_settings")?.ok_or_else(|| ShimError::missing("Scene.tool_settings"))?;
        Ok((self.value(tools)?.int("selectmode") as u8 & 7).max(1))
    }

    pub fn mesh_set_select_mode(&mut self, mask: u8) -> Result<()> {
        let tools = self.ptr(self.active_scene()?, "tool_settings")?.ok_or_else(|| ShimError::missing("Scene.tool_settings"))?;
        if !(1..=7).contains(&mask) {
            return Err(ShimError::value("invalid mesh selection mode"));
        }
        self.set_i32(tools, "selectmode", i32::from(mask))
    }

    pub fn mesh_active_face(&self, h: Handle) -> Result<Option<usize>> {
        let v = self.value(self.mesh_target_read(h)?)?;
        let faces = v.int("faces_num").max(v.int("totpoly"));
        let active = v.int("act_face");
        Ok((0..faces).contains(&active).then_some(active as usize))
    }

    pub fn mesh_edit_selection(&self, h: Handle) -> Result<crate::bmesh::EditSelection> {
        let mesh = self.mesh_target_read(h)?;
        let v = self.value(mesh)?;
        let columns = ["vertices","edges","polygons"];
        let mut state = crate::bmesh::EditSelection {
            history: v.array("mselect").take(v.int("totselect").max(0) as usize)
                .filter_map(|m| Some([usize::try_from(m.int("type")).ok()?,usize::try_from(m.int("index")).ok()?]))
                .collect(),
            active_face: self.mesh_active_face(mesh)?,
            ..Default::default()
        };
        for (i, col) in columns.into_iter().enumerate() {
            state.flags[i] = self.foreach_get_ints(mesh,col,"select",1)?;
            state.hidden[i] = self.foreach_get_ints(mesh,col,"hide",1)?;
        }
        state.validate_history();
        Ok(state)
    }

    fn mesh_write_history(&mut self, mesh: Handle, state: &crate::bmesh::EditSelection) -> Result<()> {
        let me = self.value(mesh)?;
        let old = me.ptr("mselect");
        let has_history = me.field("mselect").is_some() && me.field("totselect").is_some();
        let has_active = me.field("act_face").is_some();
        let endian = me.header().endian;
        self.edit(|e| {
            let key = mesh.key;
            if has_active {
                e.int(key,"act_face",state.active_face.map_or(-1,|i| i as i64))?;
            }
            if has_history {
                let next = if state.history.is_empty() { 0 } else {
                    let sdna = e.file.dna().find("MSelect").ok_or_else(|| ShimError::missing("MSelect"))?;
                    let index = schema_field(e.file.dna(),sdna,"index")?;
                    let kind = schema_field(e.file.dna(),sdna,"type")?;
                    let raw = e.add(mesh.old(),"MSelect",state.history.len())?;
                    let data = e.bytes_mut(raw)?;
                    let width = data.len()/state.history.len();
                    for (row,&[d,i]) in data.chunks_exact_mut(width).zip(&state.history) {
                        row[index..index+4].copy_from_slice(&match endian { Endian::Little => (i as i32).to_le_bytes(), Endian::Big => (i as i32).to_be_bytes() });
                        row[kind..kind+4].copy_from_slice(&match endian { Endian::Little => (d as i32).to_le_bytes(), Endian::Big => (d as i32).to_be_bytes() });
                    }
                    raw.old
                };
                e.ptr(key,"mselect",next)?;
                e.int(key,"totselect",state.history.len() as i64)?;
                if old != 0 { e.delete(Key::data(mesh.old(),old))?; }
            }
            e.note_topology_neutral();
            Ok(())
        })
    }

    /// Clear visible selection while retaining the active face and hidden history.
    pub fn mesh_clear_visible_selection(&mut self,h:Handle)->Result<()> {
        const COLS:[&str;3]=["vertices","edges","polygons"];
        let mesh=self.mesh_target_write(h)?;
        let raw=self.value(mesh)?;
        let mut history=Vec::new();
        // The serialized history is short; validate only its referenced rows.
        let mut dropped=false;
        for entry in raw.array("mselect").take(raw.int("totselect").max(0) as usize) {
            let [domain,index]=[entry.int("type") as usize,entry.int("index") as usize];
            if let Some(&column)=COLS.get(domain)
                && index<self.mesh_collection_len(mesh,column)?
            {
                let mut flag=[0];
                self.mesh_int_row(mesh,column,"select",index,&mut flag)?;
                if flag[0]!=0&&!history.contains(&[domain,index]) {
                    self.mesh_int_row(mesh,column,"hide",index,&mut flag)?;
                    if flag[0]!=0 {
                        history.push([domain,index]);
                        continue;
                    }
                    dropped=true;
                }
            }
        }
        let before=self.doc_generation();
        let revision=self.mesh_revision(mesh.old());
        let proof=self.topology_rewrite_basis();
        self.transaction(|e| {
            for column in COLS {
                if !e.mesh_set_unhidden_selection(mesh,column,false)? {
                    let selected=e.mesh_selected_rows(mesh,column,true)?;
                    e.mesh_set_flag_rows(mesh,column,"select",&selected,false)?;
                }
            }
            if dropped {
                let active_face=e.mesh_active_face(mesh)?;
                e.mesh_write_history(mesh,&crate::bmesh::EditSelection {history,active_face,..Default::default()})?;
            }
            if before!=e.doc_generation() {
                e.retain_edit_selection_cage(h,before);
                e.finish_topology_rewrite(proof,mesh,super::MeshTopologyProof::Local);
            }
            Ok(())
        })?;
        self.carry_live_mesh(mesh.old(),revision,false);
        Ok(())
    }

    /// Select every visible element, retaining hidden flags and selection history.
    pub fn mesh_select_all_visible(&mut self,h:Handle)->Result<()> {
        let mesh=self.mesh_target_write(h)?;
        let before=self.doc_generation();
        let revision=self.mesh_revision(mesh.old());
        let proof=self.topology_rewrite_basis();
        self.transaction(|e| {
            for column in ["vertices","edges","polygons"] {
                if !e.mesh_set_unhidden_selection(mesh,column,true)? {
                    let hidden=e.foreach_get_ints(mesh,column,"hide",1)?;
                    let mut selected=e.foreach_get_ints(mesh,column,"select",1)?;
                    for (flag,hide) in selected.iter_mut().zip(hidden) {
                        if hide==0 {*flag=1;}
                    }
                    e.foreach_set_ints(mesh,column,"select",&selected)?;
                }
            }
            if before!=e.doc_generation() {
                e.retain_edit_selection_cage(h,before);
                e.finish_topology_rewrite(proof,mesh,super::MeshTopologyProof::Local);
            }
            Ok(())
        })?;
        self.carry_live_mesh(mesh.old(),revision,false);
        Ok(())
    }

    /// Flush a sparse face-mode selection without expanding unrelated mesh rows.
    /// `next` contains selected, visible faces in sorted order.
    pub fn mesh_edit_face_selection(
        &mut self, object: Handle, topology: super::EditFaceGeometry<'_>, old: &[usize], next: &[usize],
    ) -> Result<()> {
        let mesh = self.mesh_target_write(object)?;
        let before = self.doc_generation();
        let remove: Vec<_> = old.iter().copied().filter(|i| next.binary_search(i).is_err()).collect();
        let add: Vec<_> = next.iter().copied().filter(|i| old.binary_search(i).is_err()).collect();
        let mut edges = Vec::new();
        let mut points = Vec::new();
        for &face in next {
            let corners = topology.face(face).ok_or_else(|| ShimError::invalid("invalid face range"))?;
            edges.extend(corners.clone().map(|i| topology.corner_edge(i)));
            if remove.is_empty() {
                points.extend(corners.map(|i| topology.corner_vertex(i)));
            }
        }
        edges.sort_unstable();
        edges.dedup();
        let visible = |e: &Self, column, index| -> Result<bool> {
            let mut flag = [0];
            e.mesh_int_row(mesh, column, "hide", index, &mut flag)?;
            Ok(flag[0] == 0)
        };
        self.mesh_retain_visible_rows(mesh, "edges", &mut edges)?;
        let visible_edges = edges;
        for &edge in &visible_edges {
            points.extend(topology.edge(edge));
        }
        points.sort_unstable();
        points.dedup();
        self.mesh_retain_visible_rows(mesh, "vertices", &mut points)?;
        let visible_points = points;
        let raw = self.value(mesh)?;
        let mut history = Vec::new();
        let mut history_changed = false;
        for entry in raw.array("mselect").take(raw.int("totselect").max(0) as usize) {
            let domain = entry.int("type") as usize;
            let index = entry.int("index") as usize;
            let keep = match domain {
                0 => visible_points.binary_search(&index).is_ok(),
                1 => visible_edges.binary_search(&index).is_ok(),
                2 if remove.binary_search(&index).is_ok() => false,
                2 if next.binary_search(&index).is_ok() => true,
                2 if index < topology.face_count() && !visible(self, "polygons", index)? => {
                    let mut selected = [0];
                    self.mesh_int_row(mesh, "polygons", "select", index, &mut selected)?;
                    selected[0] != 0
                }
                _ => false,
            };
            if keep && !history.contains(&[domain, index]) {
                history.push([domain, index]);
            } else {
                history_changed = true;
            }
        }
        let active_face = self.mesh_active_face(mesh)?;
        let old_points = self.mesh_selected_rows(mesh, "vertices", false)?;
        let old_edges = self.mesh_selected_rows(mesh, "edges", false)?;
        let lost = |old: Vec<usize>, next: &[usize]| {
            old.into_iter().filter(|i| next.binary_search(i).is_err()).collect::<Vec<_>>()
        };
        self.transaction(|e| {
            e.mesh_set_flag_rows(object, "polygons", "select", &remove, false)?;
            e.mesh_set_flag_rows(object, "polygons", "select", &add, true)?;
            for (column, mut previous, selected) in [
                ("vertices", old_points, &visible_points),
                ("edges", old_edges, &visible_edges),
            ] {
                previous.sort_unstable();
                let gained = selected.iter().copied().filter(|i| previous.binary_search(i).is_err()).collect::<Vec<_>>();
                e.mesh_set_flag_rows(object, column, "select", &lost(previous, selected), false)?;
                e.mesh_set_flag_rows(object, column, "select", &gained, true)?;
            }
            if history_changed {
                e.mesh_write_history(mesh, &crate::bmesh::EditSelection { history, active_face, ..Default::default() })?;
            }
            if before != e.doc_generation() {
                e.retain_edit_selection_cage(object, before);
            }
            Ok(())
        })
    }

    pub fn mesh_write_edit_selection(&mut self, h: Handle, state: &crate::bmesh::EditSelection) -> Result<()> {
        let mesh = self.mesh_target_write(h)?;
        let before=self.doc_generation();
        let revision = self.mesh_revision(mesh.old());
        self.transaction(|e| {
            let old = e.mesh_edit_selection(mesh)?;
            let geometry_visibility_unchanged=old.hidden==state.hidden;
            for (i,col) in ["vertices","edges","polygons"].into_iter().enumerate() {
                if old.flags[i] != state.flags[i] {
                    e.foreach_set_ints(mesh,col,"select",&state.flags[i])?;
                }
                if old.hidden[i] != state.hidden[i] {
                    e.foreach_set_ints(mesh,col,"hide",&state.hidden[i])?;
                }
            }
            if old.history != state.history || old.active_face != state.active_face {
                e.mesh_write_history(mesh,state)?;
            }
            if geometry_visibility_unchanged&&before!=e.doc_generation() {
                e.retain_edit_selection_cage(h,before);
            }
            Ok(())
        })?;
        self.carry_live_mesh(mesh.old(), revision, false);
        Ok(())
    }

    fn restore_edit_uv_selection(&mut self, mesh: Handle) -> Result<()> {
        use super::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
        let names = [".uv_select_vert", ".uv_select_edge", ".uv_select_face"];
        let raw = self.value(mesh)?;
        let flags = raw.int("flag");
        let valid = flags & (1 << 3) != 0;
        let present = raw.array("attribute_storage.dna_attributes")
            .take(raw.int("attribute_storage.dna_attributes_num").max(0) as usize)
            .fold(0u8, |mask, attr| {
                let bit = match attr.string("name") {
                    ".uv_select_vert" => 1,
                    ".uv_select_edge" => 2,
                    ".uv_select_face" => 4,
                    _ => 0,
                };
                mask | bit
            });
        // Blender only imports UV flags when all three columns exist.
        if present != 7 {
            if present == 0 && !valid { return Ok(()); }
            return self.transaction(|engine| {
                for (i, name) in names.into_iter().enumerate() {
                    if present & (1 << i) != 0 { engine.mesh_attribute_remove(mesh, name)?; }
                }
                if valid { engine.edit(|e| e.int(mesh.key, "flag", flags & !(1 << 3)))?; }
                Ok(())
            });
        }
        if !valid { return Ok(()); }
        let mode = self.mesh_select_mode()?;
        if mode & 3 == 0 {
            return self.edit(|e| e.int(mesh.key, "flag", flags & !(1 << 3)));
        }
        let mut edge = self.foreach_get_ints(mesh, "attributes", names[1], 1)?;
        let mut face = self.foreach_get_ints(mesh, "attributes", names[2], 1)?;
        let verts = if mode & 1 != 0 {
            self.foreach_get_ints(mesh, "attributes", names[0], 1)?
        } else { Vec::new() };
        let mesh_columns = self.mesh_read_columns(mesh)?;
        let hidden = self.mesh_edit_selection(mesh)?.hidden;
        let mut changed_edges = false;
        let mut changed_faces = false;
        for (f, ends) in mesh_columns.face_offsets.windows(2).enumerate() {
            if hidden[2][f] != 0 { continue; }
            let span = ends[0] as usize..ends[1] as usize;
            if mode & 1 != 0 {
                for l in span.clone() {
                    let next = if l + 1 == span.end { span.start } else { l + 1 };
                    let selected = i32::from(verts[l] != 0 && verts[next] != 0);
                    changed_edges |= std::mem::replace(&mut edge[l], selected) != selected;
                }
            }
            let selected = i32::from(edge[span].iter().all(|&yes| yes != 0));
            changed_faces |= std::mem::replace(&mut face[f], selected) != selected;
        }
        self.transaction(|engine| {
            if changed_edges {
                engine.mesh_attribute_set(mesh, names[1], Domain::Corner, Ty::Bool, Values::Ints(&edge))?;
            }
            if changed_faces {
                engine.mesh_attribute_set(mesh, names[2], Domain::Face, Ty::Bool, Values::Ints(&face))?;
            }
            Ok(())
        })
    }

    /// Set the authored mesh mode without disturbing an in-flight polygon edit
    /// when no evaluated channels or node geometry can observe the mode.
    pub fn mesh_set_edit_mode(&mut self, object: Handle, mode: i32) -> Result<()> {
        self.writable(object)?;
        let raw = self.value(object)?;
        let entering = mode == 1 && raw.int("mode") != 1;
        let base = if !self.doc.dirty || self.doc.lazy.flushed.get().is_some() {
            Some(self.doc.plan_rev)
        } else {
            self.doc.local_edits.as_ref().map(|edit| edit.base)
                .or_else(|| self.doc.mesh_topology.as_ref().map(|edit| edit.base))
        };
        let metadata = matches!(mode, 0 | 1) && matches!(raw.int("mode"), 0 | 1)
            && raw.ty() == "Object" && raw.int("type") == 1
            && (base.is_some_and(|base| self.doc.eval_cache.mesh_mode_is_metadata(base))
                || (raw.ptr("adt") == 0 && raw.ptr("modifiers.first") == 0 && self.cold_local_scope()
                    && self.document().objects_with_modifiers().all(|owner| {
                        crate::blend_bridge::cold_stack_independent(self.document(), owner.old())
                    })));
        if entering && let Some(mesh) = self.ptr(object, "data")? {
            self.restore_edit_uv_selection(mesh)?;
        }
        self.edit(|e| {
            e.int(object.key, "mode", i64::from(mode))?;
            if metadata {
                e.note_metadata_only();
            }
            Ok(())
        })?;
        if mode==0 && let Some(data) = self.ptr(object, "data")? {
            self.drop_live_mesh(data.old());
        }
        Ok(())
    }

    pub fn mesh_finish_edit_uv_selection(&mut self, object: Handle) -> Result<()> {
        use super::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
        let mesh = self.mesh_target_write(object)?;
        let attributes = self.mesh_attributes(mesh)?;
        let Some(uv) = attributes.iter().find(|a| a.domain == "CORNER" && a.data_type == "FLOAT2") else {
            return Ok(());
        };
        let missing = |name| !attributes.iter().any(|a| a.name == name);
        let missing_corners = [".uv_select_vert", ".uv_select_edge"].map(missing);
        let missing_faces = missing(".uv_select_face");
        if !missing_faces && !missing_corners.contains(&true) {
            return Ok(());
        }
        self.transaction(|engine| {
            if missing_corners.contains(&true) {
                let corners = vec![0; uv.len];
                for (name, missing) in [".uv_select_vert", ".uv_select_edge"].into_iter().zip(missing_corners) {
                    if missing {
                        engine.mesh_attribute_set(mesh, name, Domain::Corner, Ty::Bool, Values::Ints(&corners))?;
                    }
                }
            }
            if missing_faces {
                let faces = engine.value(mesh)?.int("totpoly").max(0) as usize;
                engine.mesh_attribute_set(mesh, ".uv_select_face", Domain::Face, Ty::Bool, Values::Ints(&vec![0; faces]))?;
            }
            Ok(())
        })
    }

    /// Remove a single selected face directly from the authored polygon columns.
    pub fn mesh_delete_selected_face_flat(&mut self, h: Handle) -> Result<bool> {
        let target = self.mesh_target_write(h)?;
        if let Some((plan, active_face)) = self.mesh_delete_selected_face_plan(target)? {
            return self.transaction(|e| {
                e.apply_plan(plan)?;
                if active_face.is_some() {
                    e.mesh_write_history(target, &crate::bmesh::EditSelection { active_face, ..Default::default() })?;
                }
                Ok(true)
            });
        }
        let doc = self.document();
        let me = self.value(target)?;
        if me.ptr("key") != 0 || me.ptr("dvert") != 0
            || me.list("vertex_group_names").next().is_some()
        {
            return self.mesh_delete_layered_face(target);
        }
        let schema = require_modern_mesh(doc, me)?;
        let inspect = inspect_attrs(me, &schema)?;
        if inspect.attrs.iter().any(|attr| {
            !attr.is_core() && !matches!(
                (attr.name.as_str(), attr.domain, attr.data_type),
                (".select_vert", DOMAIN_POINT, DT_BOOL)
                    | (".select_edge", DOMAIN_EDGE, DT_BOOL)
                    | (".select_poly", DOMAIN_FACE, DT_BOOL)
                    | ("sharp_face", DOMAIN_FACE, DT_BOOL)
                    | ("material_index", DOMAIN_FACE, DT_INT32)
            )
        }) {
            return self.mesh_delete_layered_face(target);
        }
        let flags = self.foreach_get_ints(target, "polygons", "select", 1)?;
        let mut selected = flags.iter().enumerate().filter(|&(_, &flag)| flag != 0);
        let Some((face, _)) = selected.next() else { return Ok(false); };
        if selected.next().is_some() { return Ok(false); }
        let mut mesh = doc.mesh(target.old())?;
        if mesh.positions.len() > crate::bmesh::LIMIT || mesh.edges.len() > crate::bmesh::LIMIT * 3
            || mesh.face_count() > crate::bmesh::LIMIT || mesh.face_count() != flags.len()
            || mesh.edges.iter().any(|[a, b]| a == b)
        {
            return Ok(false);
        }
        let mut vertices = HashSet::new();
        for pair in mesh.face_offsets.windows(2) {
            let row = &mesh.corner_verts[pair[0] as usize..pair[1] as usize];
            if row.len() < 3 || row.iter().any(|&v| v as usize >= mesh.positions.len()) { return Ok(false); }
            if row.len() <= 8 {
                if row.iter().enumerate().any(|(i, v)| row[..i].contains(v)) { return Ok(false); }
            } else {
                vertices.clear();
                if row.iter().any(|&v| !vertices.insert(v)) { return Ok(false); }
            }
        }
        if mesh.material_indices.iter().any(|&i| i < 0) { return Ok(false); }
        let [start, end] = [mesh.face_offsets[face], mesh.face_offsets[face + 1]];
        let mut active = self.mesh_active_face(target)?;
        if active == Some(face) {
            let mut previous = Vec::new();
            let mut next = Vec::new();
            let signature = |row: &[i32], sig: &mut Vec<[u32; 3]>| {
                sig.clear();
                for &v in row {
                    let Some(p) = mesh.positions.get(v as usize) else { return false; };
                    sig.push(p.map(f32::to_bits));
                }
                sig.sort_unstable();
                true
            };
            if !signature(&mesh.corner_verts[start as usize..end as usize], &mut previous) {
                return Ok(false);
            }
            active = mesh.face_offsets.windows(2).enumerate().find_map(|(i, pair)| {
                (i != face && pair[1] - pair[0] == end - start
                    && signature(&mesh.corner_verts[pair[0] as usize..pair[1] as usize], &mut next)
                    && next == previous).then_some(i)
            });
        }
        let active_face = active.map(|i| i - usize::from(i > face));
        mesh.corner_verts.drain(start as usize..end as usize);
        mesh.face_offsets.remove(face + 1);
        for offset in &mut mesh.face_offsets[face + 1..] { *offset -= end - start; }
        if flags.len() == 1 { mesh.face_offsets.clear(); }
        if inspect.attrs.iter().any(|a| a.name == "material_index") {
            mesh.material_indices.remove(face);
        } else {
            mesh.material_indices.clear();
        }
        if inspect.attrs.iter().any(|a| a.name == "sharp_face") {
            mesh.sharp_face.remove(face);
        } else {
            mesh.sharp_face.clear();
        }
        let input = MeshGeometry {
            positions: mesh.positions.into_vec(),
            edges: mesh.edges.into_vec(),
            face_offsets: mesh.face_offsets.into_vec(),
            corner_verts: mesh.corner_verts.into_vec(),
            material_indices: mesh.material_indices.into_vec(),
            sharp_face: mesh.sharp_face.into_vec(),
            ..Default::default()
        };
        let plan = self.build_replace_plan(
            target, &input, false, Vec::new(), false, GeometrySharing::UnchangedVerticesAndEdges, EdgeOrder::FaceLoops,
        )?;
        self.transaction(|e| {
            e.apply_plan(plan)?;
            if active_face.is_some() {
                e.mesh_write_history(target, &crate::bmesh::EditSelection { active_face, ..Default::default() })?;
            }
            Ok(true)
        })
    }

    /// Write one extracted part into a linked copy while retaining the
    /// validation basis for the original object and the rest of the scene.
    pub fn mesh_write_separated_part(
        &mut self, source: Handle, data: Handle, mut part: crate::bmesh::Mesh,
        state: &crate::bmesh::EditSelection,
    ) -> Result<Handle> {
        let basis = self.topology_rewrite_basis();
        let copy = self.object_copy_linked(source)?;
        let mesh = self.copy_id(data)?;
        if !part.attrs.shape_keys.is_empty() {
            let blocks = |e: &Self, owner: Handle| -> Result<Vec<Handle>> {
                let key = e.ptr(owner, "shape_keys")?
                    .ok_or_else(|| ShimError::missing("Mesh.shape_keys"))?;
                e.collection_items(key, "key_blocks")
            };
            let address: rustc_hash::FxHashMap<_, _> = blocks(self, data)?.into_iter()
                .zip(blocks(self, mesh)?)
                .map(|(src, dst)| (src.old(), dst.old()))
                .collect();
            for layer in &mut part.attrs.shape_keys {
                layer.block_old = *address.get(&layer.block_old)
                    .ok_or_else(|| ShimError::missing("copied shape key block"))?;
            }
        }
        self.set_i32(copy, "mode", 0)?;
        self.set_ptr(copy, "data", Some(mesh))?;
        self.mesh_write_edit_geometry(copy, part, state, false)?;
        self.mesh_finish_edit_uv_selection(copy)?;
        self.set_object_selected(copy, true)?;
        self.finish_topology_rewrite(basis, mesh, super::MeshTopologyProof::Inspect);
        Ok(copy)
    }

    pub fn mesh_write_edit_geometry(
        &mut self, h: Handle, output: crate::bmesh::Mesh,
        state: &crate::bmesh::EditSelection, ensure_uv: bool,
    ) -> Result<()> {
        let target = self.mesh_target_write(h)?;
        self.transaction(|e| {
            e.bmesh_write_on_with_uv(target, &output, ensure_uv, false, Some(state), false)?;
            e.mesh_write_history(target, state)
        })
    }

    fn write_shape_layers(
        &mut self,
        mesh_handle: Handle,
        layers: &[crate::bmesh::attrs::ShapeKeyLayer],
        new_verts: usize,
        position: impl Fn(usize) -> Vec3,
    ) -> Result<()> {
        let key_old = self.value(mesh_handle)?.ptr("key");
        if key_old == 0 {
            return Ok(());
        }
        let endian = self.document().header().endian;
        let updates: Vec<(u64, Vec<u8>)> = layers
            .iter()
            .filter(|sk| sk.block_old != 0)
            .map(|sk| {
                let mut buf = Vec::with_capacity(new_verts * 12);
                for i in 0..new_verts {
                    let delta = if sk.is_basis {
                        Vec3::ZERO
                    } else {
                        sk.deltas.get(i).copied().unwrap_or(Vec3::ZERO)
                    };
                    let p = position(i) + delta;
                    for c in p.to_array() {
                        match endian {
                            Endian::Little => buf.extend_from_slice(&c.to_le_bytes()),
                            Endian::Big => buf.extend_from_slice(&c.to_be_bytes()),
                        }
                    }
                }
                (sk.block_old, buf)
            })
            .collect();
        if updates.is_empty() {
            return Ok(());
        }
        let totelem = i64::try_from(new_verts)
            .map_err(|_| ShimError::range("shape key vertex count overflow"))?;
        self.edit(move |e| {
            for (kb_old, buf) in updates {
                let kb_key = Key::data(key_old, kb_old);
                let old_data = e.value(kb_key).map(|v| v.ptr("data")).unwrap_or(0);
                let new_data = if buf.is_empty() {
                    0
                } else {
                    e.raw(key_old, &buf)?.old
                };
                e.ptr(kb_key, "data", new_data)?;
                e.int(kb_key, "totelem", totelem)?;
                if old_data != 0 {
                    let _ = e.delete(Key::data(key_old, old_data));
                }
            }
            Ok(())
        })
    }

    fn bmesh_apply_mesh(&mut self, mesh: Handle, ops: &[Json]) -> Result<crate::bmesh::Mesh> {
        self.writable(mesh)?;
        let input = self.bmesh_read(mesh)?;
        let output = input
            .apply_owned(ops)
            .map_err(|error| ShimError::value(format!("{error:#}")))?;
        self.bmesh_write_on(mesh, &output)?;
        Ok(output)
    }

    /// Apply a validated native BMesh operation pipeline to a mesh and write
    /// the result back atomically.
    pub fn bmesh_apply(&mut self, h: Handle, ops: &[Json]) -> Result<crate::bmesh::Mesh> {
        let mesh = self.mesh_target_write(h)?;
        self.bmesh_apply_mesh(mesh, ops)
    }

    /// Apply BMesh operations to an object by name and return the resulting
    /// JSON counts and bounding box.
    pub fn bmesh_ops_json(&mut self, obj: &str, ops_json: &str) -> Result<String> {
        let object = self.object_handle(obj)?;
        let mesh = self.mesh_target_write(object)?;
        let parsed: Json = serde_json::from_str(ops_json)?;
        let ops = parsed
            .as_array()
            .ok_or_else(|| ShimError::value("ops_json must be a JSON array"))?;
        let output = self.bmesh_apply_mesh(mesh, ops)?;
        let (min, max, dimensions) = if let Some((first, rest)) = output.positions.split_first() {
            let mut min = first.to_array();
            let mut max = min;
            for position in rest {
                for axis in 0..3 {
                    min[axis] = min[axis].min(position[axis]);
                    max[axis] = max[axis].max(position[axis]);
                }
            }
            let dimensions = std::array::from_fn(|axis| max[axis] - min[axis]);
            (min, max, dimensions)
        } else {
            ([0.0f32; 3], [0.0f32; 3], [0.0f32; 3])
        };
        let out = json!({
            "object": obj,
            "ops_applied": ops.len(),
            "verts": output.positions.len(),
            "edges": output.edges.len(),
            "faces": output.faces.len(),
            "bbox": {
                "min": min,
                "max": max,
                "dimensions": dimensions,
            },
        });
        Ok(serde_json::to_string(&out)?)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn bmesh_write_keeps_edge_order_and_default_corner_rows() -> Result<()> {
        use crate::bmesh::{Face, Mesh, attrs::{AttrElem::Int, CornerDomainAttr, EdgeDomainAttr}};

        let mut mesh = Mesh {
            edges: vec![[2, 0], [0, 1]],
            faces: vec![Face::new([0, 1, 2]), Face::new([0, 2, 1])],
            ..Default::default()
        };
        mesh.attrs.edge_attrs.push(EdgeDomainAttr {
            name: "edge".into(), data_type: DT_INT32, default: Int(-1),
            values: [([0, 2], Int(258))].into(),
        });
        mesh.attrs.corner_attrs.push(CornerDomainAttr {
            name: "corner".into(), data_type: DT_INT32, default: Int(-1),
            values: vec![vec![Int(101)], vec![Int(2), Int(3), Int(4)]],
        });

        fn bytes(column: &ColumnBytes) -> &[u8] {
            match column {
                ColumnBytes::Owned(data) => data,
                ColumnBytes::Shared(data) => data,
            }
        }
        let encoded = encode_bmesh_extra_attrs(&mesh, Endian::Big, None)?;
        assert_eq!(bytes(&encoded[0].bytes), &[0, 0, 1, 2, 255, 255, 255, 255]);
        assert_eq!(bytes(&encoded[1].bytes), &[
            255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255, 255,
            0, 0, 0, 2, 0, 0, 0, 3, 0, 0, 0, 4,
        ]);
        Ok(())
    }
    use ba_blend::{
        Compression,
        writer::{Geometry, MeshObject, Scene, Shader},
    };
    use serde_json::json;

    #[test]
    fn imported_geometry_and_slots_keep_sequential_save_bytes() -> Result<()> {
        let geometry = MeshGeometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            face_offsets: vec![0, 3],
            corner_verts: vec![0, 1, 2],
            uvs: vec![[0., 0.], [1., 0.], [0., 1.]],
            material_indices: vec![2],
            ..Default::default()
        };
        let write = |fused: bool, count: usize| -> Result<Vec<u8>> {
            let mut engine = NativeEngine::new()?;
            engine.transaction(|engine| engine.defer_edit_no_flush(|engine| {
                let first = engine.create(Kind::Material, "First")?;
                let last = engine.create(Kind::Material, "Last")?;
                let (mesh, object) = engine.create_mesh_object("Imported")?;
                let mut slots = vec![None; count];
                slots[0] = Some(first);
                slots[count - 1] = Some(last);
                if fused {
                    engine.mesh_install_import(mesh, object, ImportGeometry::prepare(geometry.clone(), count)?, &slots)?;
                } else {
                    for slot in slots {
                        if let Some(material) = slot {
                            engine.append_material(mesh, material)?;
                        } else {
                            engine.append_empty_material_slot(mesh)?;
                        }
                    }
                    engine.mesh_replace_owned(mesh, geometry.clone(), false)?;
                }
                // Subsequent allocations must see the same highest address.
                engine.create_object("After", None)?;
                Ok(())
            }))?;
            Ok(engine.exact_save().to_vec())
        };
        for count in [3, 4, 5, 8, 9] {
            assert_eq!(write(true, count)?, write(false, count)?, "{count} slots");
        }
        Ok(())
    }

    #[test]
    fn parity_files_dense_edge_index_keeps_shared_edges_at_fan_poles() {
        let mut corners = (1..=16).flat_map(|i| [0, i, i + 1]).collect::<Vec<_>>();
        corners.extend([16, 15, 0, 0, 1, 2]);
        let offsets = (0..=18).map(|i| i * 3).collect::<Vec<_>>();
        let (edges, loops) = fresh_loop_edges(18, &offsets, &corners).unwrap();
        assert_eq!(edges.len(), 33);
        assert_eq!(&edges[..3], &[[0, 1], [1, 2], [2, 0]]);
        assert_eq!(loops[48..51], [loops[43], loops[42], loops[44]]);
        assert_eq!(loops[51..54], [0, 1, 2]);
    }

    #[test]
    fn parallel_pydata_partitions_preserve_edge_order_and_loop_ids() {
        let input: Vec<_> = (0..132_001).map(|i| [((i * 29) ^ (i >> 3)) & 15, i + 16]).collect();
        let prefix = 2;
        let mut edges = input.clone();
        let mut loops: Vec<_> = (0..input.len() + prefix).rev().map(|i| i as i32).collect();
        partition_pydata_edges(&mut edges, &mut loops, prefix, 7);

        for (i, &edge) in input.iter().rev().enumerate() {
            assert_eq!(edge, edges[loops[i] as usize - prefix]);
        }
        assert_eq!(&loops[input.len()..], &[1, 0]);
        for group in edges.chunk_by(|a, b| a[0] & 7 == b[0] & 7) {
            assert!(group.windows(2).all(|p| p[0][1] < p[1][1]));
        }
        assert!(edges.windows(2).all(|p| (p[0][0] & 7) <= (p[1][0] & 7)));
    }

    #[test]
    fn pydata_edges_preserve_explicit_prefix_and_partition_loop_indices() -> Result<()> {
        let input = MeshGeometry {
            positions: vec![[0.; 3]; 6],
            edges: vec![[4, 1]],
            face_offsets: vec![0, 4, 8],
            corner_verts: vec![0, 1, 4, 3, 1, 2, 5, 4],
            ..MeshGeometry::default()
        };
        let built = build_geometry(&input, 0, EdgeOrder::PyData { partition_mask: 0 }, None)?;
        assert_eq!(built.edges.as_ref(), &[[4, 1], [0, 3], [0, 1], [3, 4], [1, 2], [2, 5], [4, 5]]);
        assert_eq!(built.corner_edges.as_ref(), &[2, 0, 3, 1, 4, 5, 6, 0]);
        let built = build_geometry(&input, 0, EdgeOrder::PyData { partition_mask: 1 }, None)?;
        assert_eq!(built.edges.as_ref(), &[[4, 1], [0, 3], [0, 1], [2, 5], [4, 5], [3, 4], [1, 2]]);
        assert_eq!(built.corner_edges.as_ref(), &[2, 0, 5, 1, 6, 3, 4, 0]);
        Ok(())
    }

    fn triangle_upload(engine: &mut NativeEngine) -> Result<Handle> {
        engine.mesh_upload(
            "Tri",
            &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
            &[0, 1, 2],
            &[3],
            false,
        )?;
        engine.find(Kind::Object, "Tri")
    }

    #[test]
    fn owned_mesh_columns_write_the_same_blend_as_borrowed_columns() -> Result<()> {
        let base = NativeEngine::new()?;
        let mut borrowed = NativeEngine::from_bytes(base.exact_save())?;
        let mut owned = NativeEngine::from_bytes(base.exact_save())?;
        let geometry = MeshGeometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [0., 0., 1.]],
            face_offsets: vec![0, 3, 6],
            corner_verts: vec![0, 1, 2, 2, 1, 3],
            uvs: vec![[0.5, 0.25]; 6],
            sharp_face: vec![false, true],
            ..Default::default()
        };
        let split_normals = [0.0, 0.6, 0.8].repeat(6);
        use super::super::{MeshAttributeDomain as Domain, MeshAttributeType as Ty, MeshAttributeValues as Values};
        borrowed.transaction(|engine| {
            let mesh = engine.create(Kind::Mesh, "Test")?;
            engine.create_object("Test", Some(mesh))?;
            engine.mesh_replace(mesh, &geometry)?;
            engine.mesh_attribute_set(mesh, "custom_normal", Domain::Corner, Ty::FloatVector, Values::Floats(&split_normals))
        })?;
        owned.transaction(|engine| {
            let (mesh, _) = engine.create_mesh_object("Test")?;
            engine.mesh_replace_owned(mesh, geometry, false)?;
            engine.mesh_attribute_set_owned_floats(mesh, "custom_normal", Domain::Corner, Ty::FloatVector, split_normals)
        })?;
        assert_eq!(borrowed.exact_save(), owned.exact_save());
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_active_face_and_history_roundtrip() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = triangle_upload(&mut engine)?;
        engine.set_i32(object,"mode",1)?;
        engine.mesh_set_select_mode(4)?;
        let native = engine.bmesh_read(object)?;
        let mut edit = engine.mesh_edit_selection(object)?;
        edit.select_element(&native,1,1,true)?;
        edit.select_element(&native,2,0,true)?;
        engine.mesh_write_edit_selection(object,&edit)?;
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let object = reopened.find(Kind::Object,"Tri")?;
        assert_eq!(reopened.value(object)?.int("mode"),1);
        assert_eq!(reopened.mesh_select_mode()?,4);
        let mut edit = reopened.mesh_edit_selection(object)?;
        assert_eq!(edit.history,[[1,1],[2,0]]);
        assert_eq!(edit.active_face,Some(0));
        assert_eq!(edit.flags[2],[1]);
        assert!(edit.step_history(&reopened.bmesh_read(object)?, false, reopened.mesh_select_mode()?));
        assert_eq!(edit.active_face,Some(0));
        assert_eq!(edit.flags[2],[0]);
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_array_extraction_preserves_polygons_without_an_id() -> Result<()> {
        let bytes = crate::dom::ResetSpec { factory:true,..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let object = engine.find(Kind::Object,"Cube")?;
        engine.create_modifier(object,"ARRAY","Array")?;
        let mesh_count = engine.items(Kind::Mesh).len();
        let mut warnings = Vec::new();
        let evaluated = engine.object_polygon_mesh(object,true,&mut warnings)?.unwrap();
        assert!(warnings.is_empty());
        assert_eq!((evaluated.positions.len(),evaluated.face_count()),(16,12));
        assert!((0..12).all(|i| evaluated.face_verts(i).unwrap().len()==4));
        assert_eq!(engine.items(Kind::Mesh).len(),mesh_count);
        assert_eq!(engine.mesh_read(object)?.positions.len(),8);
        let made = engine.mesh_from_polygon_result("Applied array", &evaluated, evaluated.old, &[])?;
        assert!(engine.mesh_read(made)?.face_verts(11).is_some_and(|p| p.len()==4));
        assert_eq!(engine.items(Kind::Mesh).len(),mesh_count+1);
        Ok(())
    }

    #[test]
    fn parity_mesh_edit_poly_curve_extracts_wire_geometry() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let coordinates = vec![[0.,0.,0.],[1.,0.,0.],[1.,1.,0.]];
        let wire = ba_blend::mesh::Mesh {
            positions: coordinates.clone().into(),
            edges: vec![[0,1],[1,2]].into(),
            ..Default::default()
        };
        let data = engine.curve_from_polygon_result("Path",&wire)?.unwrap();
        let object = engine.create(Kind::Object,"Path")?;
        engine.object_replace_geometry(object,data)?;
        let scene = engine.active_scene()?;
        let collection = engine.ptr(scene,"collection")?.unwrap();
        engine.link_object(collection,object)?;
        let reopened = NativeEngine::from_bytes(engine.exact_save())?;
        let object = reopened.find(Kind::Object,"Path")?;
        let curve=reopened.value(object)?.follow("data").unwrap();
        let ob_type=if curve.field("type").is_some() { "type" } else { "ob_type" };
        assert_eq!(curve.int(ob_type),2);
        let extracted = reopened.object_polygon_mesh(object,false,&mut Vec::new())?.unwrap();
        assert_eq!(extracted.positions,coordinates);
        assert_eq!(extracted.edges,[[0,1],[1,2]]);
        assert_eq!(extracted.face_count(),0);
        Ok(())
    }

    #[test]
    fn mesh_upload_creates_real_geometry_and_updates_smoothness() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = triangle_upload(&mut engine)?;
        let mesh = engine.mesh_read(object)?;
        assert_eq!(
            mesh.positions,
            vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]]
        );
        assert_eq!(mesh.face_offsets, vec![0, 3]);
        assert_eq!(mesh.corner_verts, vec![0, 1, 2]);
        assert_eq!(mesh.edges, vec![[0, 1], [1, 2], [2, 0]]);
        assert_eq!(mesh.material_indices, vec![0]);
        assert_eq!(mesh.sharp_face, vec![true]);
        assert!(mesh.uvs.is_empty());

        engine.mesh_set_smooth("Tri", true)?;
        assert_eq!(engine.mesh_read(object)?.sharp_face, vec![false]);
        engine.mesh_set_smooth("Tri", false)?;
        assert_eq!(engine.mesh_read(object)?.sharp_face, vec![true]);
        let mut native = engine.bmesh_read(object)?;
        native.positions[0] = glam::Vec3::new(0.5, 0., 0.);
        engine.bmesh_write(object, &native)?;
        assert_eq!(engine.mesh_read(object)?.positions[0], [0.5, 0., 0.]);
        assert_eq!(engine.items(Kind::Object).len(), 1);
        Ok(())
    }

    #[test]
    fn rejected_rewrites_leave_the_document_unchanged() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = triangle_upload(&mut engine)?;
        let checkpoint = engine.checkpoint();
        assert!(
            engine
                .mesh_upload(
                    "Tri",
                    &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
                    &[0, 1, 9],
                    &[3],
                    true
                )
                .is_err()
        );
        assert!(!engine.diff(&checkpoint).authored_changed);
        let mut geometry = engine.mesh_geometry(object)?;
        geometry.material_indices = vec![2];
        assert!(engine.mesh_replace(object, &geometry).is_err());
        assert!(!engine.diff(&checkpoint).authored_changed);
        assert!(
            engine
                .bmesh_apply(
                    object,
                    &[json!({"op": "smooth", "selection": {"verts": [99]}})]
                )
                .is_err()
        );
        assert!(!engine.diff(&checkpoint).authored_changed);
        Ok(())
    }

    #[test]
    fn bmesh_ops_preserve_material_slots_uvs_and_sharpness() -> Result<()> {
        let bytes = Scene {
            materials: vec![
                Shader {
                    name: "M0".into(),
                    ..Default::default()
                },
                Shader {
                    name: "M1".into(),
                    ..Default::default()
                },
            ],
            meshes: vec![MeshObject {
                name: "Quad".into(),
                geometry: Geometry {
                    positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
                    face_offsets: vec![0, 4],
                    corner_verts: vec![0, 1, 2, 3],
                    uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
                    material_indices: vec![1],
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        }
        .encode(Compression::Raw)?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let object = engine.find(Kind::Object, "Quad")?;
        let mesh = engine.find(Kind::Mesh, "Quad")?;
        let (mat_ptr, totcol) = {
            let value = engine.value(mesh)?;
            (value.ptr("mat"), value.int("totcol"))
        };
        assert_ne!(mat_ptr, 0);
        assert_eq!(totcol, 2);

        let out = engine.bmesh_ops_json("Quad", r#"[{"op":"triangulate"}]"#)?;
        let parsed: Json = serde_json::from_str(&out)?;
        assert_eq!(parsed["object"], json!("Quad"));
        assert_eq!(parsed["ops_applied"], json!(1));
        assert_eq!(parsed["verts"], json!(4));
        assert_eq!(parsed["faces"], json!(2));
        let after = engine.mesh_read(object)?;
        assert_eq!(after.face_count(), 2);
        assert_eq!(after.material_indices, vec![1, 1]);
        assert_eq!(after.uvs.len(), 6);
        assert_eq!(after.sharp_face, vec![false, false]);
        {
            let value = engine.value(mesh)?;
            assert_eq!(value.ptr("mat"), mat_ptr);
            assert_eq!(value.int("totcol"), totcol);
        }

        let output = engine.bmesh_apply(
            object,
            &[json!({"op": "transform", "translate": [1.0, 0.0, 0.0]})],
        )?;
        assert_eq!(output.positions.len(), 4);
        let moved = engine.mesh_read(object)?;
        assert_eq!(moved.positions[0], [1., 0., 0.]);
        assert_eq!(moved.uvs.as_ref(), after.uvs.as_ref());
        assert_eq!(moved.material_indices, vec![1, 1]);
        assert_eq!(moved.sharp_face, vec![false, false]);

        engine.mesh_upload(
            "Quad",
            &[0., 0., 0., 2., 0., 0., 0., 2., 0.],
            &[0, 1, 2],
            &[3],
            true,
        )?;
        let uploaded = engine.mesh_read(object)?;
        assert_eq!(uploaded.positions.len(), 3);
        assert!(uploaded.uvs.is_empty());
        assert_eq!(uploaded.sharp_face, vec![false]);
        let value = engine.value(mesh)?;
        assert_eq!(value.ptr("mat"), mat_ptr);
        assert_eq!(value.int("totcol"), totcol);
        Ok(())
    }

    #[test]
    fn uv_map_name_blocks_are_independent() -> Result<()> {
        let mut engine = NativeEngine::new()?;
        let object = triangle_upload(&mut engine)?;
        let mesh = engine.ptr(object, "data")?.expect("Tri mesh");
        let mut geometry = engine.mesh_geometry(object)?;
        geometry.uvs = vec![[0., 0.], [1., 0.], [0., 1.]];
        engine.mesh_replace(object, &geometry)?;
        let check = |engine: &NativeEngine| -> Result<()> {
            let value = engine.value(mesh)?;
            let active = value.ptr("active_uv_map_attribute");
            let default = value.ptr("default_uv_map_attribute");
            assert_ne!(active, 0);
            assert_ne!(default, 0);
            assert_ne!(active, default);
            assert!(value.block(active).is_some());
            assert!(value.block(default).is_some());
            assert_eq!(value.string("active_uv_map_attribute"), "UVMap");
            assert_eq!(value.string("default_uv_map_attribute"), "UVMap");
            let schema = require_modern_mesh(engine.document(), value)?;
            let inspect = inspect_attrs(value, &schema)?;
            let uv = inspect
                .attrs
                .iter()
                .find(|attr| {
                    attr.name == "UVMap"
                        && attr.domain == DOMAIN_CORNER
                        && attr.data_type == DT_FLOAT2
                })
                .expect("UVMap attribute");
            assert_ne!(uv.name_ptr, active);
            assert_ne!(uv.name_ptr, default);
            Ok(())
        };
        check(&engine)?;
        engine.edit(|e| {
            e.ptr(mesh.key, "default_uv_map_attribute", 0)?;
            Ok(())
        })?;
        engine.mesh_replace(object, &geometry)?;
        check(&engine)
    }

    #[test]
    fn weighted_meshes_rewrite_when_vertex_count_is_unchanged() -> Result<()> {
        let mut engine =
            NativeEngine::from_bytes(include_bytes!("../../tests/fixtures/eval/eval.blend"))?;
        let skin = engine.find(Kind::Object, "Skin")?;
        let mesh = engine.ptr(skin, "data")?.expect("Skin mesh");
        {
            let value = engine.value(mesh)?;
            let vdata = value.field("vdata").expect("vdata");
            assert_eq!(vdata.int("totlayer"), 1);
            let layer = vdata.array("layers").next().expect("weight layer");
            assert_eq!(layer.int("type"), CD_MDEFORMVERT);
        }
        engine.edit(|e| {
            e.ptr(mesh.key, "key", 0)?;
            Ok(())
        })?;
        engine.bmesh_ops_json("Skin", r#"[{"op":"transform","translate":[1.0,0.0,0.0]}]"#)?;
        assert_eq!(
            engine.mesh_read(skin)?.positions,
            vec![[1., 0., 0.], [2., 0., 0.], [1., 1., 0.]]
        );
        assert_eq!(
            engine.vertex_group_weights(skin, "Bone", 3)?,
            vec![1.0, 1.0, 1.0]
        );

        let mut legacy = NativeEngine::new()?;
        let tri = triangle_upload(&mut legacy)?;
        legacy.vertex_group_assign(tri, "Bone", &[], &[1.0, 0.5, 0.25], 0)?;
        legacy.bmesh_ops_json("Tri", r#"[{"op":"transform","translate":[1.0,0.0,0.0]}]"#)?;
        assert_eq!(legacy.mesh_read(tri)?.positions[0], [1., 0., 0.]);
        assert_eq!(
            legacy.vertex_group_weights(tri, "Bone", 3)?,
            vec![1.0, 0.5, 0.25]
        );
        Ok(())
    }

    #[test]
    fn topology_rewrites_drop_transient_selection_attributes() -> Result<()> {
        let mut engine =
            NativeEngine::from_bytes(include_bytes!("../../../ba-blend/tests/instances.blend"))?;
        engine.bmesh_ops_json("Local", r#"[{"op":"triangulate"}]"#)?;
        let local = engine.find(Kind::Object, "Local")?;
        let local_mesh = engine.ptr(local, "data")?.expect("Local mesh");
        let value = engine.value(local_mesh)?;
        let schema = require_modern_mesh(engine.document(), value)?;
        assert!(
            inspect_attrs(value, &schema)?
                .attrs
                .iter()
                .all(|attr| !attr.name.starts_with(".select_")
                    && !attr.name.starts_with(".uv_select_"))
        );
        assert_eq!(engine.mesh_read(local)?.positions.len(), 4);

        let mut engine =
            NativeEngine::from_bytes(include_bytes!("../../tests/fixtures/eval/eval.blend"))?;
        engine.mesh_upload(
            "Copies",
            &[0., 0., 0., 1., 0., 0., 1., 1., 0., 0., 1., 0.],
            &[0, 1, 2, 3],
            &[4],
            false,
        )?;
        let copies = engine.find(Kind::Object, "Copies")?;
        let copies_mesh = engine.ptr(copies, "data")?.expect("Copies mesh");
        let value = engine.value(copies_mesh)?;
        let schema = require_modern_mesh(engine.document(), value)?;
        assert!(
            inspect_attrs(value, &schema)?
                .attrs
                .iter()
                .all(|attr| !attr.name.starts_with(".select_")
                    && !attr.name.starts_with(".uv_select_"))
        );
        assert_eq!(engine.mesh_read(copies)?.positions.len(), 4);

        let mut engine =
            NativeEngine::from_bytes(include_bytes!("../../../ba-blend/tests/geometry.blend"))?;
        engine.bmesh_ops_json("Subdivided grid", r#"[{"op":"triangulate"}]"#)?;
        let sculpt = engine.find(Kind::Object, "Subdivided grid")?;
        let sculpt_mesh = engine.ptr(sculpt, "data")?.expect("Subdivided grid mesh");
        let value = engine.value(sculpt_mesh)?;
        let schema = require_modern_mesh(engine.document(), value)?;
        assert!(
            inspect_attrs(value, &schema)?
                .attrs
                .iter()
                .all(|attr| !attr.name.starts_with(".select_")
                    && !attr.name.starts_with(".uv_select_"))
        );
        engine.mesh_upload(
            "Subdivided grid",
            &[0., 0., 0., 1., 0., 0., 0., 1., 0.],
            &[0, 1, 2],
            &[3],
            true,
        )?;
        let value = engine.value(sculpt_mesh)?;
        let schema = require_modern_mesh(engine.document(), value)?;
        assert!(
            inspect_attrs(value, &schema)?
                .attrs
                .iter()
                .all(|attr| !attr.name.starts_with(".select_")
                    && !attr.name.starts_with(".uv_select_"))
        );
        assert!(engine.mesh_read(sculpt)?.uvs.is_empty());
        Ok(())
    }

    #[test]
    fn set_smooth_preserves_other_attributes() -> Result<()> {
        let bytes = Scene {
            materials: vec![Shader {
                name: "M".into(),
                ..Default::default()
            }],
            meshes: vec![MeshObject {
                name: "Quad".into(),
                geometry: Geometry {
                    positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
                    face_offsets: vec![0, 4],
                    corner_verts: vec![0, 1, 2, 3],
                    uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]],
                    material_indices: vec![0],
                    ..Default::default()
                },
                ..Default::default()
            }],
            ..Default::default()
        }
        .encode(Compression::Raw)?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let object = engine.find(Kind::Object, "Quad")?;
        engine.mesh_set_smooth("Quad", false)?;
        let flat = engine.mesh_read(object)?;
        assert_eq!(flat.sharp_face, vec![true]);
        assert_eq!(flat.uvs.len(), 4);
        assert_eq!(flat.material_indices, vec![0]);
        engine.mesh_set_smooth("Quad", true)?;
        let smooth = engine.mesh_read(object)?;
        assert_eq!(smooth.sharp_face, vec![false]);
        assert_eq!(smooth.uvs.len(), 4);
        Ok(())
    }
}

#[cfg(test)]
mod loop_edge_index_tests {
    use super::*;

    #[test]
    fn complete_edges_stay_borrowed_with_or_without_a_valid_column() -> Result<()> {
        let mut input = MeshGeometry {
            positions: vec![[0.; 3]; 16],
            edges: (1..=12).map(|i| [i, 0]).collect(),
            face_offsets: vec![0, 3, 6, 9],
            corner_verts: vec![0, 10, 11, 0, 11, 12, 13, 13, 13],
            ..Default::default()
        };
        input.edges.extend([[11, 10], [12, 11], [13, 13], [15, 14]]);
        let loops = [9, 12, 10, 10, 13, 11, 14, 14, 14];
        let wrong = [9, 12, 10, 10, 13, 11, 15, 14, 14];
        let negative = [9, 12, 10, 10, 13, 11, -1, 14, 14];
        let valid = Some(&loops[..]);
        for supplied in [None, Some(&wrong[..]), Some(&negative[..]), valid] {
            let built = build_geometry(&input, 0, EdgeOrder::FaceLoops, supplied)?;
            assert!(matches!(built.edges, Cow::Borrowed(_)));
            assert_eq!(&*built.edges, &input.edges);
            assert_eq!(&*built.corner_edges, &loops);
            assert_eq!(matches!(built.corner_edges, Cow::Borrowed(_)), supplied == valid);
        }
        input.edges.push([0, 10]);
        let duplicate = build_geometry(&input, 0, EdgeOrder::FaceLoops, None).err().unwrap();
        assert_eq!(duplicate.message, "duplicate edge");
        Ok(())
    }

    #[test]
    fn dense_and_sparse_meshes_append_missing_edges_in_first_loop_order() -> Result<()> {
        for points in [15, 4_096] {
            let mut input = MeshGeometry {
                positions: vec![[0.; 3]; points],
                edges: (1..=9).map(|i| [i, 0]).chain([[14, 13]]).collect(),
                face_offsets: vec![0, 3, 6, 9],
                corner_verts: vec![0, 9, 10, 10, 9, 0, 11, 11, 0],
                ..Default::default()
            };
            input.sharp_edge = vec![true; input.edges.len()];
            for supplied in [None, Some(&[0][..])] {
                let built = build_geometry(&input, 0, EdgeOrder::FaceLoops, supplied)?;
                assert_eq!(&built.edges[..10], &input.edges);
                assert_eq!(&built.edges[10..], &[[9, 10], [10, 0], [11, 11], [11, 0]]);
                assert_eq!(&*built.corner_edges, &[8, 10, 11, 10, 8, 11, 12, 13, 13]);
                assert_eq!(&built.sharp_edge[..10], &[true; 10]);
                assert_eq!(&built.sharp_edge[10..], &[false; 4]);
            }
        }
        Ok(())
    }

    #[test]
    fn pydata_repairs_explicit_edges_and_keeps_closing_edge_order() -> Result<()> {
        let input = MeshGeometry {
            positions: vec![[0.; 3]; 6],
            edges: vec![[4, 1], [2, 2], [1, 4], [3, 0], [5, 5]],
            face_offsets: vec![0, 4],
            corner_verts: vec![1, 4, 2, 2],
            ..Default::default()
        };
        let order = EdgeOrder::PyData { partition_mask: 0 };
        let built = build_geometry(&input, 0, order, None)?;
        assert_eq!(&*built.edges, &[[4, 1], [3, 0], [1, 2], [2, 4], [2, 2]]);
        assert_eq!(&*built.corner_edges, &[0, 3, 4, 2]);

        let order = EdgeOrder::PyData { partition_mask: 1 };
        let built = build_geometry(&input, 0, order, None)?;
        assert_eq!(&*built.edges, &[[4, 1], [3, 0], [2, 4], [2, 2], [1, 2]]);
        assert_eq!(&*built.corner_edges, &[0, 2, 3, 4]);
        assert_eq!(build_geometry(&input, 0, order, Some(&[])).err().unwrap().message, "duplicate edge");
        Ok(())
    }

    #[test]
    fn duplicate_error_order_depends_on_whether_a_column_was_supplied() {
        for points in [3, 4_096] {
            let mut input = MeshGeometry {
                positions: vec![[0.; 3]; points],
                edges: vec![[1, 0], [0, 1], [2, -1]],
                face_offsets: vec![-1],
                ..Default::default()
            };
            let order = EdgeOrder::FaceLoops;
            assert_eq!(build_geometry(&input, 0, order, None).err().unwrap().message, "duplicate edge");
            assert_eq!(build_geometry(&input, 0, order, Some(&[])).err().unwrap().message, "edge vertex index out of range");
            input.edges.pop();
            assert_eq!(build_geometry(&input, 0, order, Some(&[])).err().unwrap().message, "duplicate edge");
        }
    }
}
