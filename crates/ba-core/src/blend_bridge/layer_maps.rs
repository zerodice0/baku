//! Where each element of an evaluated cage came from, so that generic layers
//! follow the operations without being rewritten by each of them.
use crate::blend_bridge::corner_uv;
use crate::bmesh::attrs::AttrElem;
use ba_blend::mesh::{
    ATTR_BOOL, ATTR_BYTE_COLOR, ATTR_FLOAT, ATTR_FLOAT_COLOR, ATTR_FLOAT2, ATTR_FLOAT3, ATTR_FLOAT4X4, ATTR_INT16_2D,
    ATTR_INT32, ATTR_INT32_2D, ATTR_INT8, ATTR_STRING, AttributeLayer, AttributeMix, CustomNormals, Mesh, MeshDomain,
};
use ba_geonodes_gpu::{Mesh as Cage, Modifier};
use rustc_hash::FxHashMap;

/// A source index of an element no source element provides.
pub(super) const NEW: usize = usize::MAX;

/// Weighted sources of consecutive elements.
#[derive(Clone)]
pub(super) struct Rows {
    offsets: Vec<u32>,
    terms: Vec<(u32, f32)>,
}

impl Default for Rows {
    fn default() -> Self {
        Self { offsets: vec![0], terms: Vec::new() }
    }
}

impl Rows {
    pub(super) fn identity(len: usize) -> Self {
        Self {
            offsets: (0..=len as u32).collect(),
            terms: (0..len as u32).map(|i| (i, 1.0)).collect(),
        }
    }

    pub(super) fn len(&self) -> usize {
        self.offsets.len() - 1
    }

    pub(super) fn row(&self, index: usize) -> &[(u32, f32)] {
        &self.terms[self.offsets[index] as usize..self.offsets[index + 1] as usize]
    }

    pub(super) fn iter(&self) -> impl Iterator<Item = &[(u32, f32)]> {
        self.offsets.windows(2).map(|w| &self.terms[w[0] as usize..w[1] as usize])
    }

    pub(super) fn push(&mut self, row: &[(u32, f32)]) {
        self.terms.extend_from_slice(row);
        self.offsets.push(self.terms.len() as u32);
    }

    /// A row mixing earlier rows of `source` with the given weights.
    pub(super) fn push_mix(&mut self, source: &Rows, parts: impl IntoIterator<Item = (usize, f32)>) {
        let start = self.terms.len();
        for (index, weight) in parts {
            for &(element, inner) in source.row(index) {
                let value = weight * inner;
                match self.terms[start..].iter_mut().find(|term| term.0 == element) {
                    Some(term) => term.1 += value,
                    None => self.terms.push((element, value)),
                }
            }
        }
        self.offsets.push(self.terms.len() as u32);
    }

    pub(super) fn select(&self, order: impl IntoIterator<Item = usize>) -> Self {
        let mut out = Self::default();
        if self.len() == 0 { return out; }
        for index in order {
            out.push(self.row(index));
        }
        out
    }
}

pub(super) fn edge_key(a: u32, b: u32) -> (u32, u32) {
    (a.min(b), a.max(b))
}

/// Provenance of a cage, carried beside it while modifiers are applied. It
/// only exists when the source mesh has generic layers.
pub(super) struct Provenance {
    pub(super) point: Rows,
    pub(super) face: Vec<usize>,
    pub(super) corner: Rows,
    /// Source edge of the edge joining two cage vertices.
    pub(super) edge: FxHashMap<(u32, u32), u32>,
    /// A step whose element origins are not known dropped the layers.
    pub(super) lost: bool,
    subdivided: bool,
}

impl Provenance {
    pub(super) fn new(mesh: &Mesh) -> Option<Self> {
        if mesh.layers.is_empty() {
            return None;
        }
        let edge = if mesh.layers.iter().any(|layer| layer.domain == MeshDomain::Edge) {
            mesh.edges
                .iter()
                .enumerate()
                .map(|(i, &[a, b])| (edge_key(a as u32, b as u32), i as u32))
                .collect()
        } else {
            FxHashMap::default()
        };
        let rows = |domain, len| {
            if mesh.layers.iter().any(|layer| layer.domain == domain) { Rows::identity(len) }
            else { Rows::default() }
        };
        Some(Self {
            point: rows(MeshDomain::Point, mesh.positions.len()),
            face: (0..mesh.face_count()).collect(),
            corner: rows(MeshDomain::Corner, mesh.corner_verts.len()),
            edge,
            lost: false,
            subdivided: false,
        })
    }

    /// Add copies of the current edges between `map`ped vertices, keeping the
    /// source of an edge that already joins them.
    pub(super) fn copy_edges(&mut self, map: impl Fn(u32) -> u32) {
        let added: Vec<_> = self
            .edge
            .iter()
            .map(|(&(a, b), &source)| (edge_key(map(a), map(b)), source))
            .collect();
        for (key, source) in added {
            self.edge.entry(key).or_insert(source);
        }
    }

    /// Renumber the cage vertices the edges refer to.
    pub(super) fn renumber_points(&mut self, map: impl Fn(u32) -> u32) {
        self.edge = self
            .edge
            .drain()
            .map(|((a, b), source)| (edge_key(map(a), map(b)), source))
            .collect();
    }

    /// Follow one cage operation.
    pub(super) fn step(&mut self, op: &Modifier, before: &Cage, after: &Cage) -> anyhow::Result<()> {
        if self.lost {
            return Ok(());
        }
        let points = before.vertex_count();
        let faces = before.topology.face_count();
        let corners = before.topology.indices.len();
        match op {
            Modifier::Displace(_) => {}
            Modifier::Subsurf(s) => {
                self.subdivided = true;
                let owner = s.face_owner(before)?;
                self.subdivide(points, &before.topology, s.levels);
                self.face = owner.iter().map(|&f| self.face.get(f as usize).copied().unwrap_or(NEW)).collect();
            }
            Modifier::Solidify(_) | Modifier::Array(_) => {
                let encode = |len: usize| -> Vec<[f32; 2]> {
                    (0..len).map(|i| [(i >> 20) as f32, (i & 0xf_ffff) as f32]).collect()
                };
                let decode = |values: Vec<[f32; 2]>| -> Vec<usize> {
                    values.iter().map(|&[hi, lo]| (hi as usize) << 20 | lo as usize).collect()
                };
                // Output vertex of every vertex of every copy.
                let (point_sources, copied) = match op {
                    Modifier::Array(a) if a.merge.is_some() => corner_uv::welded_array_points(a, before)?,
                    _ => {
                        let copies = if points == 0 { 0 } else { after.vertex_count() / points };
                        (
                            decode(corner_uv::remap_points(op, before, after, &encode(points))?),
                            (0..(points * copies) as u32).collect(),
                        )
                    }
                };
                let face_sources = decode(corner_uv::remap_faces(op, before, after, &encode(faces))?);
                let corner_sources = decode(corner_uv::remap_corners(op, before, after, &encode(corners))?);
                if points != 0 {
                    let original: Vec<_> = self.edge.iter().map(|(&key, &source)| (key, source)).collect();
                    self.edge.clear();
                    for copy in 0..copied.len() / points {
                        let base = copy * points;
                        for &((a, b), source) in &original {
                            let key = edge_key(copied[base + a as usize], copied[base + b as usize]);
                            self.edge.entry(key).or_insert(source);
                        }
                    }
                }
                self.point = self.point.select(point_sources);
                self.face = face_sources.iter().map(|&f| self.face.get(f).copied().unwrap_or(NEW)).collect();
                self.corner = self.corner.select(corner_sources);
            }
            _ => self.lost = true,
        }
        Ok(())
    }

    /// Blender's subdivision interpolates generic data linearly over each
    /// coarse face.
    fn subdivide(&mut self, mut points: usize, source: &ba_geonodes_gpu::Topology, levels: u32) {
        let with_points = self.point.len() != 0;
        let with_corners = self.corner.len() != 0;
        if !with_points && !with_corners && self.edge.is_empty() { return; }
        let mut refined = None;
        for _ in 0..levels {
            let (indices, offsets) = refined.as_ref().map_or(
                (source.indices.as_slice(), source.face_offsets.as_slice()),
                |(indices, offsets): &(Vec<u32>, Vec<u32>)| (indices.as_slice(), offsets.as_slice()),
            );
            let (edges, next_indices, next_offsets, next_points) =
                corner_uv::subsurf_step_topology(points, indices, offsets);
            let mut point = self.point.clone();
            if with_points {
                for &(a, b) in &edges {
                    point.push_mix(&self.point, [(a as usize, 0.5), (b as usize, 0.5)]);
                }
            }
            let mut corner = Rows::default();
            if with_points || with_corners {
                for pair in offsets.windows(2) {
                    let (start, end) = (pair[0] as usize, pair[1] as usize);
                    let len = end - start;
                    let weight = 1.0 / len as f32;
                    if with_points {
                        point.push_mix(&self.point, indices[start..end].iter().map(|&v| (v as usize, weight)));
                    }
                    if with_corners {
                        for i in 0..len {
                            let next = start + (i + 1) % len;
                            let prev = start + (i + len - 1) % len;
                            corner.push_mix(&self.corner, [(start + i, 1.0)]);
                            corner.push_mix(&self.corner, [(start + i, 0.5), (next, 0.5)]);
                            corner.push_mix(&self.corner, (start..end).map(|c| (c, weight)));
                            corner.push_mix(&self.corner, [(start + i, 0.5), (prev, 0.5)]);
                        }
                    }
                }
            }
            if !self.edge.is_empty() {
                let mut split = FxHashMap::default();
                for (i, &(a, b)) in edges.iter().enumerate() {
                    if let Some(&source) = self.edge.get(&edge_key(a, b)) {
                        let middle = (points + i) as u32;
                        split.insert(edge_key(a, middle), source);
                        split.insert(edge_key(middle, b), source);
                    }
                }
                self.edge = split;
            }
            self.point = point;
            self.corner = corner;
            points = next_points;
            refined = Some((next_indices, next_offsets));
        }
    }

    /// Build the point, face and corner layers of the finished cage.
    pub(super) fn attach_elements(&self, layers: &[AttributeLayer], result: &mut Mesh) {
        if self.lost {
            return;
        }
        let points = self.point.len() == result.positions.len();
        let faces = self.face.len() == result.face_count();
        let corners = self.corner.len() == result.corner_verts.len();
        for layer in layers {
            // Subdivision only keeps custom normals when it recomputes them.
            if self.subdivided && layer.name == "custom_normal" {
                continue;
            }
            let count = match layer.domain {
                MeshDomain::Point if points => self.point.len(),
                MeshDomain::Face if faces => self.face.len(),
                MeshDomain::Corner if corners => self.corner.len(),
                _ => continue,
            };
            let built = if self.subdivided
                && let Some(single) = subdivided_single(layer, count)
            {
                single
            } else {
                match layer.domain {
                    MeshDomain::Point => layer.mix(self.point.iter(), AttributeMix::Corners),
                    MeshDomain::Face => layer.gather(&self.face),
                    MeshDomain::Corner => layer.mix(self.corner.iter(), AttributeMix::Corners),
                    _ => unreachable!(),
                }
            };
            result.set_layer(built);
        }
    }

    /// Build the edge layers once the cage has its final vertex numbering;
    /// `result` gets its edges when one needs them.
    pub(super) fn attach_edges(&self, layers: &[AttributeLayer], result: &mut Mesh) -> anyhow::Result<()> {
        if self.lost || !layers.iter().any(|layer| layer.domain == MeshDomain::Edge) {
            return Ok(());
        }
        super::stack_geometry::cage_edges(result)?;
        let sources: Vec<usize> = result
            .edges
            .iter()
            .map(|&[a, b]| {
                self.edge.get(&edge_key(a as u32, b as u32)).map_or(NEW, |&source| source as usize)
            })
            .collect();
        for layer in layers.iter().filter(|layer| layer.domain == MeshDomain::Edge) {
            if self.subdivided && let Some(single) = subdivided_single(layer, sources.len()) {
                result.set_layer(single);
                continue;
            }
            let mut built = layer.gather(&sources);
            // Subdivision leaves the edges it adds black, not white.
            if self.subdivided && matches!(layer.data_type, ATTR_BYTE_COLOR | ATTR_FLOAT_COLOR) {
                clear_elements(&mut built, &sources);
            }
            result.set_layer(built);
        }
        Ok(())
    }
}

/// Subdiv recreates a constant attribute before interpolating the arrays.
fn subdivided_single(layer: &AttributeLayer, count: usize) -> Option<AttributeLayer> {
    if !layer.single || layer.data_type == ATTR_STRING {
        return None;
    }
    let element = layer.element(0)?;
    Some(AttributeLayer {
        data: if count == layer.len() { layer.data.clone() } else { element.repeat(count).into() },
        ..layer.clone()
    })
}

/// Zero the elements of `layer` that have no source.
pub(super) fn clear_elements(layer: &mut AttributeLayer, sources: &[usize]) {
    let stride = layer.stride();
    let mut data = layer.data.to_vec();
    for (element, _) in data.chunks_exact_mut(stride).zip(sources).filter(|(_, source)| **source == NEW) {
        element.fill(0);
    }
    layer.data = data.into();
    layer.single = false;
}

/// Source edge of every edge of `out`, found by the end points after mapping
/// them back to source vertices.
pub(super) fn edges_by_points(source: &[[i32; 2]], out: &[[i32; 2]], point: &[usize]) -> Vec<usize> {
    let mut ids: FxHashMap<(u32, u32), usize> = FxHashMap::default();
    for (i, &[a, b]) in source.iter().enumerate() {
        ids.entry(edge_key(a as u32, b as u32)).or_insert(i);
    }
    out.iter()
        .map(|&[a, b]| {
            let [a, b] = [a, b].map(|v| point.get(v as usize).copied().unwrap_or(NEW));
            if a == NEW || b == NEW {
                return NEW;
            }
            ids.get(&edge_key(a as u32, b as u32)).copied().unwrap_or(NEW)
        })
        .collect()
}

/// Renumber the layers already on `mesh` after its elements were reordered:
/// each map lists the old index of every new element.
pub(super) fn reorder(mesh: &mut Mesh, point: Option<&[usize]>, face: Option<&[usize]>, corner: Option<&[usize]>) {
    for layer in &mut mesh.layers {
        let map = match layer.domain {
            MeshDomain::Point => point,
            MeshDomain::Face => face,
            MeshDomain::Corner => corner,
            _ => None,
        };
        if let Some(map) = map {
            *layer = layer.gather(map);
        }
    }
}

/// What `BM_mesh_bm_to_me` leaves of the generic layers: selection, hidden and
/// seam flags exist only when one is set, and a tool that keeps UV selection in
/// sync adds its layers to meshes with UV maps.
pub(super) fn bmesh_round_trip(mesh: &mut Mesh, uv_select: bool) {
    mesh.layers.retain(|layer| {
        !(layer.data_type == ATTR_BOOL
            && matches!(layer.name.as_str(),
                ".select_vert" | ".select_edge" | ".select_poly" | ".hide_vert" | ".hide_edge"
                    | ".hide_poly" | "uv_seam")
            && layer.data.iter().all(|&flag| flag == 0))
    });
    if !mesh.sharp_edge.contains(&true) {
        mesh.sharp_edge.clear();
    }
    if !uv_select || mesh.uv_maps.is_empty() {
        return;
    }
    let corners = mesh.corner_verts.len();
    for (name, domain, len) in [
        (".uv_select_vert", MeshDomain::Corner, corners),
        (".uv_select_edge", MeshDomain::Corner, corners),
        (".uv_select_face", MeshDomain::Face, mesh.face_count()),
    ] {
        if mesh.layer(name).is_none() {
            mesh.layers.push(AttributeLayer::from_bools(name, domain, &vec![false; len]));
        }
    }
}

/// Drop layers a step left at another size than their domain.
pub(super) fn prune(mesh: &mut Mesh) {
    if mesh.layers.is_empty() {
        return;
    }
    let [points, edges, faces, corners] =
        [mesh.positions.len(), mesh.edges.len(), mesh.face_count(), mesh.corner_verts.len()];
    mesh.layers.retain(|layer| layer.len() == match layer.domain {
        MeshDomain::Point => points,
        MeshDomain::Edge => edges,
        MeshDomain::Face => faces,
        MeshDomain::Corner => corners,
        MeshDomain::Other => layer.len(),
    });
    match &mesh.custom_normals {
        // Normals a modifier computed replace the packed column.
        Some(CustomNormals::Float(..)) => mesh.layers.retain(|layer| layer.name != "custom_normal"),
        Some(_) => {}
        None => mesh.custom_normals = packed_normals(mesh),
    }
}

pub(super) fn packed_normals(mesh: &Mesh) -> Option<CustomNormals> {
    let layer = mesh.layer("custom_normal")?;
    if layer.data_type != ATTR_INT16_2D
        || layer.domain != MeshDomain::Corner
        || layer.len() != mesh.corner_verts.len()
    {
        return None;
    }
    let pairs = layer.data.chunks_exact(4).map(|b| [
        i16::from_le_bytes([b[0], b[1]]),
        i16::from_le_bytes([b[2], b[3]]),
    ]).collect();
    Some(CustomNormals::Encoded(MeshDomain::Corner, pairs))
}

/// One element of a layer as the BMesh attribute carriers hold it. Quaternions
/// and `float4` travel as four floats.
pub(super) fn element(layer: &AttributeLayer, bytes: &[u8]) -> AttrElem {
    let word = |i: usize| [bytes[4 * i], bytes[4 * i + 1], bytes[4 * i + 2], bytes[4 * i + 3]];
    let float = |i: usize| f32::from_le_bytes(word(i));
    let int = |i: usize| i32::from_le_bytes(word(i));
    let short = |i: usize| i16::from_le_bytes([bytes[2 * i], bytes[2 * i + 1]]);
    match layer.data_type {
        ATTR_BOOL => AttrElem::Bool(bytes[0] != 0),
        ATTR_INT8 => AttrElem::Int8(bytes[0] as i8),
        ATTR_INT16_2D => AttrElem::Int16_2([short(0), short(1)]),
        ATTR_INT32 => AttrElem::Int(int(0)),
        ATTR_INT32_2D => AttrElem::Int2([int(0), int(1)]),
        ATTR_FLOAT => AttrElem::Float(float(0)),
        ATTR_FLOAT2 => AttrElem::Float2([float(0), float(1)]),
        ATTR_FLOAT3 => AttrElem::Float3([float(0), float(1), float(2)]),
        ATTR_FLOAT4X4 => AttrElem::Float4x4(std::array::from_fn(float)),
        ATTR_BYTE_COLOR => AttrElem::ColorByte([bytes[0], bytes[1], bytes[2], bytes[3]]),
        _ => AttrElem::ColorFloat(std::array::from_fn(float)),
    }
}

/// The layer `template` with the values a BMesh operation left.
pub(super) fn from_elements(template: &AttributeLayer, values: &[AttrElem]) -> AttributeLayer {
    let mut data = Vec::with_capacity(values.len() * template.stride());
    for value in values {
        match *value {
            AttrElem::Bool(v) => data.push(u8::from(v)),
            AttrElem::Int8(v) => data.push(v as u8),
            AttrElem::Int16_2(v) => data.extend(v.into_iter().flat_map(i16::to_le_bytes)),
            AttrElem::Int(v) => data.extend(v.to_le_bytes()),
            AttrElem::Int2(v) => data.extend(v.into_iter().flat_map(i32::to_le_bytes)),
            AttrElem::Float(v) => data.extend(v.to_le_bytes()),
            AttrElem::Float2(v) => data.extend(v.into_iter().flat_map(f32::to_le_bytes)),
            AttrElem::Float3(v) => data.extend(v.into_iter().flat_map(f32::to_le_bytes)),
            AttrElem::Float4x4(v) => data.extend(v.into_iter().flat_map(f32::to_le_bytes)),
            AttrElem::ColorFloat(v) => data.extend(v.into_iter().flat_map(f32::to_le_bytes)),
            AttrElem::ColorByte(v) => data.extend(v),
        }
    }
    AttributeLayer { data: data.into(), single: false, ..template.clone() }
}

/// Source rows of a vertex merge (`mesh_merge_verts.cc`).
pub(super) struct MergeMaps {
    pub(super) point: Rows,
    pub(super) edge: Rows,
    /// Faces created by splitting have no source.
    pub(super) face: Vec<usize>,
    pub(super) corner: Rows,
}

impl MergeMaps {
    /// Elements copy their survivor or mix the group merged into them.
    pub(super) fn groups(sources: &[usize], mixed: &[(usize, Vec<usize>)]) -> Rows {
        let mut rows = Rows::default();
        let mut mixed = mixed.iter().peekable();
        let mut terms = Vec::new();
        for (i, &source) in sources.iter().enumerate() {
            terms.clear();
            match mixed.next_if(|(dst, _)| *dst == i) {
                Some((_, group)) => {
                    let weight = 1.0 / group.len() as f32;
                    terms.extend(group.iter().map(|&s| (s as u32, weight)));
                }
                None => terms.push((source as u32, 1.0)),
            }
            rows.push(&terms);
        }
        rows
    }

    pub(super) fn apply(&self, layers: &[AttributeLayer]) -> Vec<AttributeLayer> {
        layers
            .iter()
            .filter_map(|layer| {
                let rows = match layer.domain {
                    MeshDomain::Point => &self.point,
                    MeshDomain::Edge => &self.edge,
                    MeshDomain::Corner => &self.corner,
                    MeshDomain::Face => return Some(layer.gather(&self.face)),
                    MeshDomain::Other => return None,
                };
                Some(layer.mix(rows.iter(), AttributeMix::Indices))
            })
            .collect()
    }
}
