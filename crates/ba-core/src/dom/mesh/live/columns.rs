//! The stored columns of a mesh, read row by row and shared with every checkpoint.

use super::*;
use crate::bmesh::attrs::AttrElem;

pub(super) fn truncated() -> ShimError {
    ShimError::invalid("truncated mesh column")
}

pub(super) struct Layer {
    pub name: String,
    pub kind: i16,
    pub domain: i8,
    pub width: usize,
    pub single: bool,
    /// Selection state that a topology rewrite drops.
    pub transient: bool,
    /// One row per element of the domain, or one for a single value.
    pub payload: BlockPayload,
}

impl Layer {
    pub fn row(&self, i: usize, out: &mut [u8]) -> Result<()> {
        let at = if self.single { 0 } else { i * self.width };
        self.payload.read_at(at, &mut out[..self.width]).ok_or_else(truncated)
    }

    pub fn element(&self, i: usize) -> Result<AttrElem> {
        let mut bytes = [0; 64];
        self.row(i, &mut bytes)?;
        decode_attr_elems(self.kind, &bytes, 1, false, Endian::Little)
            .and_then(|mut values| values.pop()).ok_or_else(truncated)
    }

    /// The value an element without one gets.
    pub fn default_value(&self) -> AttrElem {
        AttrElem::layer_default(self.kind)
    }

    pub fn int(&self, i: usize) -> Result<i32> {
        let mut bytes = [0; 64];
        self.row(i, &mut bytes)?;
        Ok(i32::from_le_bytes([bytes[0], bytes[1], bytes[2], bytes[3]]))
    }

    /// Whether a boolean row is set.
    pub fn is_set(&self, i: usize) -> bool {
        let mut bytes = [0; 64];
        self.row(i, &mut bytes).is_ok() && bytes[0] != 0
    }

    /// The set rows of a boolean layer over `count` elements.
    pub fn set_rows(&self, count: usize) -> Vec<u32> {
        if self.single {
            return if count != 0 && self.is_set(0) { (0..count as u32).collect() } else { Vec::new() };
        }
        self.payload.nonzero_bytes().map(|at| at / self.width).filter(|&row| row < count)
            .map(|row| row as u32).collect()
    }
}

pub(super) struct Columns {
    pub counts: [usize; 4],
    pub position: BlockPayload,
    pub edges: BlockPayload,
    pub corner_verts: BlockPayload,
    pub corner_edges: BlockPayload,
    pub offsets: BlockPayload,
    /// Every other attribute, in stored order.
    pub layers: Vec<Layer>,
    pub inspect: Inspect,
    pub schema: AttrSchema,
    /// The layer holding the faces' corner UVs.
    pub uv: Option<usize>,
}

impl Columns {
    /// `None` when a row edit cannot carry what the mesh stores: shape keys, legacy
    /// layers, foreign byte order or an attribute of unknown storage.
    pub fn load(engine: &NativeEngine, mesh: Handle) -> Result<Option<Self>> {
        let doc = engine.document();
        let me = engine.value(mesh)?;
        if cfg!(target_endian = "big") || me.header().endian != Endian::Little || me.ptr("key") != 0 {
            return Ok(None);
        }
        let Ok(schema) = require_modern_mesh(doc, me) else { return Ok(None) };
        let Some(counts) = element_counts(me) else { return Ok(None) };
        if require_rewritable_mesh(me, counts, true).is_err() {
            return Ok(None);
        }
        let inspect = inspect_attrs(me, &schema)?;
        let fetch = |address: u64, len: usize| -> Option<BlockPayload> {
            if len == 0 {
                return Some(BlockPayload::from(Vec::new()));
            }
            let stored = doc.shared_local_payload(me.old(), address)?;
            if stored.len() != len && stored.len() != len.next_multiple_of(4) {
                return None;
            }
            stored.slice(0..len)
        };
        let mut core: [Option<BlockPayload>; 4] = [None, None, None, None];
        let mut layers = Vec::new();
        for attr in &inspect.attrs {
            let domain = attr.domain as usize;
            if !attr.known || !(DOMAIN_POINT..=DOMAIN_CORNER).contains(&attr.domain) {
                return Ok(None);
            }
            let Some(width) = attr_elem_size(attr.data_type) else { return Ok(None) };
            let rows = counts[domain];
            if !attr.is_single && attr.array_size != rows as i64 {
                return Ok(None);
            }
            let held = if attr.is_single { usize::from(rows != 0) } else { rows };
            let Some(payload) = fetch(attr.values_ptr, width * held) else { return Ok(None) };
            if attr.is_core() {
                if attr.is_single {
                    return Ok(None);
                }
                let slot = match attr.name.as_str() {
                    "position" => 0,
                    ".edge_verts" => 1,
                    ".corner_vert" => 2,
                    _ => 3,
                };
                core[slot] = Some(payload);
                continue;
            }
            layers.push(Layer {
                name: attr.name.clone(),
                kind: attr.data_type,
                domain: attr.domain,
                width,
                single: attr.is_single,
                transient: is_transient_selection(attr),
                payload,
            });
        }
        let [verts, edges, faces, corners] = counts;
        let mut column = |slot: usize, len: usize| {
            core[slot].take().or_else(|| (len == 0).then(|| BlockPayload::from(Vec::new())))
        };
        let (Some(position), Some(edge_column), Some(corner_verts), Some(corner_edges)) =
            (column(0, verts), column(1, edges), column(2, corners), column(3, corners))
        else {
            return Ok(None);
        };
        let Some(offsets) = fetch(me.ptr("poly_offset_indices"), if faces == 0 { 0 } else { (faces + 1) * 4 })
        else {
            return Ok(None);
        };
        let corner_uv = |layer: &Layer| layer.domain == DOMAIN_CORNER && layer.kind == DT_FLOAT2;
        let named = |name: &str| layers.iter().position(|layer| corner_uv(layer) && layer.name == name);
        let active = inspect.uv.active_name.as_str();
        let uv = named(active).or_else(|| named(&inspect.uv.default_name)).or_else(|| named("UVMap"))
            .or_else(|| layers.iter().position(corner_uv));
        // A primary map under another name than the one a rewrite gives it takes the
        // whole-mesh writer, which renames it.
        if uv.is_some_and(|i| layers[i].name != if active.is_empty() { "UVMap" } else { active }) {
            return Ok(None);
        }
        Ok(Some(Self {
            counts, position, edges: edge_column, corner_verts, corner_edges, offsets,
            layers, inspect, schema, uv,
        }))
    }

    fn word(payload: &BlockPayload, i: usize) -> Result<usize> {
        let mut bytes = [0; 4];
        payload.read_at(i * 4, &mut bytes).ok_or_else(truncated)?;
        Ok(u32::from_le_bytes(bytes) as usize)
    }

    pub fn point(&self, vertex: usize) -> Result<[f32; 3]> {
        let mut bytes = [0; 12];
        self.position.read_at(vertex * 12, &mut bytes).ok_or_else(truncated)?;
        let [x, y, z] = bytes.as_chunks::<4>().0 else { return Err(truncated()) };
        Ok([f32::from_le_bytes(*x), f32::from_le_bytes(*y), f32::from_le_bytes(*z)])
    }

    pub fn edge(&self, edge: usize) -> Result<[usize; 2]> {
        let ends = [Self::word(&self.edges, edge * 2)?, Self::word(&self.edges, edge * 2 + 1)?];
        if ends.iter().any(|&v| v >= self.counts[0]) {
            return Err(truncated());
        }
        Ok(ends)
    }

    pub fn corner_vertex(&self, corner: usize) -> Result<usize> {
        Self::word(&self.corner_verts, corner).and_then(|v| (v < self.counts[0]).then_some(v).ok_or_else(truncated))
    }

    pub fn corner_edge(&self, corner: usize) -> Result<usize> {
        Self::word(&self.corner_edges, corner).and_then(|e| (e < self.counts[1]).then_some(e).ok_or_else(truncated))
    }

    pub fn span(&self, face: usize) -> Result<Range<usize>> {
        let start = Self::word(&self.offsets, face)?;
        let end = Self::word(&self.offsets, face + 1)?;
        if start > end || end > self.counts[3] {
            return Err(truncated());
        }
        Ok(start..end)
    }

    pub fn face_vertices(&self, face: usize) -> Result<Vec<u32>> {
        self.span(face)?.map(|c| Ok(self.corner_vertex(c)? as u32)).collect()
    }

    pub fn find(&self, name: &str, domain: i8) -> Option<&Layer> {
        self.layers.iter().find(|layer| layer.domain == domain && layer.name == name)
    }
}
