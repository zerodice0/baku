//! Write a neighbourhood back into the stored columns.
//!
//! Stored rows keep their order: those a kernel dropped close up, those it split are
//! replaced where they stood and those it appended follow the last row, which is the
//! order a whole-mesh rewrite gives. Columns whose rows keep their numbers are written
//! as page changes and appends; a renumbering rewrites the column.

use super::*;
use crate::bmesh::{self, EditSelection};
use crate::bmesh::attrs::{AttrElem, ROW_TRACE};
use crate::dom::MeshTopologyProof;

const GONE: u32 = u32::MAX;

#[derive(Clone, Copy)]
enum Piece {
    Keep(usize, usize),
    Out(usize),
}

/// The kernel's rows of one domain: those in place of the numbered stored rows of the
/// neighbourhood, and those it appended after the marker.
struct Split {
    held: Vec<(usize, usize)>,
    appended: Vec<usize>,
}

impl Split {
    /// `numbers[i]` is the neighbourhood row kernel row `i` carries, `marker` the first
    /// of the `markers` marker rows. `None` when the kernel reordered kept rows.
    fn read(numbers: &[i32], marker: usize, markers: usize, count: usize, unique: bool) -> Option<Self> {
        if marker.checked_add(markers)? > numbers.len() {
            return None;
        }
        let mut held = Vec::with_capacity(marker);
        let mut last = None;
        for (out, &number) in numbers[..marker].iter().enumerate() {
            let number = usize::try_from(number).ok().filter(|&n| n < count)?;
            if last.is_some_and(|last| number < last || unique && number == last) {
                return None;
            }
            last = Some(number);
            held.push((out, number));
        }
        Some(Self { held, appended: (marker + markers..numbers.len()).collect() })
    }
}

/// Where each row of one domain goes.
struct Layout {
    pieces: Vec<Piece>,
    /// Stored start, stored end and new start of each kept or replaced run.
    runs: Vec<(usize, usize, usize)>,
    /// New row of each kernel row; `GONE` for the marker.
    placed: Vec<u32>,
    /// Stored rows the edit dropped, ascending.
    removed: Vec<u32>,
    len: usize,
    /// The number of output rows before appends.
    prefix: usize,
    /// Every surviving stored row keeps its number, and new rows follow them.
    stable: bool,
}

impl Layout {
    fn empty(outputs: usize) -> Self {
        Self {
            pieces: Vec::new(), runs: Vec::new(), placed: vec![GONE; outputs], removed: Vec::new(),
            len: 0, prefix: 0, stable: true,
        }
    }

    /// `external(j)` says whether neighbourhood row `j`, gone from the kernel's mesh,
    /// is still used outside the neighbourhood.
    fn new(
        count: usize, rows: &[u32], split: &Split, outputs: usize,
        external: impl Fn(usize) -> Result<bool>,
    ) -> Result<Self> {
        let mut layout = Self::empty(outputs);
        let mut next = 0;
        let mut at = 0;
        for (j, &row) in rows.iter().enumerate() {
            let row = row as usize;
            layout.keep(next, row);
            let first = at;
            while split.held.get(at).is_some_and(|&(_, number)| number == j) {
                at += 1;
            }
            if at > first {
                layout.stable &= layout.len == row && at - first == 1;
                layout.runs.push((row, row + 1, layout.len));
                for &(out, _) in &split.held[first..at] {
                    layout.push(out);
                }
            } else if external(j)? {
                layout.keep(row, row + 1);
            } else {
                layout.removed.push(row as u32);
            }
            next = row + 1;
        }
        layout.keep(next, count);
        layout.prefix = layout.len;
        for &out in &split.appended {
            layout.push(out);
        }
        Ok(layout)
    }

    fn keep(&mut self, from: usize, to: usize) {
        if from < to {
            self.stable &= self.len == from;
            self.runs.push((from, to, self.len));
            self.pieces.push(Piece::Keep(from, to));
            self.len += to - from;
        }
    }

    fn push(&mut self, out: usize) {
        self.placed[out] = self.len as u32;
        self.pieces.push(Piece::Out(out));
        self.len += 1;
    }

    fn removed_local<'a>(&'a self, rows: &'a [u32], stable: bool) -> impl Iterator<Item = (u32, usize)> + 'a {
        self.removed.iter().copied().filter(move |_| stable)
            .map(move |row| (row, rows.binary_search(&row).unwrap()))
    }

    /// The new number of each of `count` stored rows.
    fn table(&self, count: usize) -> Vec<u32> {
        let mut table = vec![GONE; count];
        for &(from, to, new) in &self.runs {
            for (i, slot) in table[from..to].iter_mut().enumerate() {
                *slot = (new + i) as u32;
            }
        }
        table
    }

    /// Assemble a column of `fill.len()`-byte rows from the stored one and the kernel's
    /// rows `fresh`. Kept rows of an absent column are `fill`; `renumber` maps the
    /// row numbers that kept rows hold.
    fn column(
        &self, old: Option<&BlockPayload>, fill: &[u8], fresh: &[u8], renumber: Option<&[u32]>,
    ) -> Result<ColumnBytes> {
        let width = fill.len();
        let row = |out: usize| fresh.get(out * width..(out + 1) * width).ok_or_else(columns::truncated);
        if self.len == 0 {
            return Ok(ColumnBytes::Owned(Vec::new()));
        }
        if self.stable && renumber.is_none() && let Some(old) = old {
            let mut changed = Vec::new();
            let mut suffix = Vec::new();
            let mut current = vec![0; width];
            let mut at = 0;
            for &piece in &self.pieces {
                match piece {
                    Piece::Keep(from, to) => at += to - from,
                    Piece::Out(out) => {
                        let bytes = row(out)?;
                        if at < self.prefix {
                            old.read_at(at * width, &mut current).ok_or_else(columns::truncated)?;
                            if current != bytes {
                                changed.push((at, out));
                            }
                        } else {
                            suffix.extend_from_slice(bytes);
                        }
                        at += 1;
                    }
                }
            }
            let logical = self.prefix * width;
            let padded = logical.next_multiple_of(4);
            if suffix.is_empty() && padded <= old.len() {
                let mut column = old.slice(0..padded).ok_or_else(columns::truncated)?;
                if padded > logical {
                    column.write_at(logical, &[0; 3][..padded-logical]).ok_or_else(columns::truncated)?;
                }
                for (at, out) in changed {
                    column.write_at(at * width, row(out)?).ok_or_else(columns::truncated)?;
                }
                return Ok(ColumnBytes::Shared(column));
            }
            let mut column = old.slice(0..logical).ok_or_else(columns::truncated)?;
            if column.append_padded(&suffix).is_some() {
                for (at, out) in changed {
                    column.write_at(at * width, row(out)?).ok_or_else(columns::truncated)?;
                }
                return Ok(ColumnBytes::Shared(column));
            }
        }
        let mut bytes = Vec::with_capacity((self.len * width).next_multiple_of(4));
        for &piece in &self.pieces {
            match piece {
                Piece::Keep(from, to) => {
                    let start = bytes.len();
                    bytes.resize(start + (to - from) * width, 0);
                    let kept = &mut bytes[start..];
                    match old {
                        Some(old) => old.read_at(from * width, kept).ok_or_else(columns::truncated)?,
                        None => for slot in kept.chunks_exact_mut(width) {
                            slot.copy_from_slice(fill);
                        },
                    }
                    if let Some(table) = renumber {
                        for word in kept.as_chunks_mut::<4>().0 {
                            let new = table.get(u32::from_le_bytes(*word) as usize).copied()
                                .filter(|&new| new != GONE).ok_or_else(columns::truncated)?;
                            *word = new.to_le_bytes();
                        }
                    }
                }
                Piece::Out(out) => bytes.extend_from_slice(row(out)?),
            }
        }
        bytes.resize(bytes.len().next_multiple_of(4), 0);
        Ok(ColumnBytes::Owned(bytes))
    }
}

fn words(values: impl Iterator<Item = u32>) -> Vec<u8> {
    values.flat_map(u32::to_le_bytes).collect()
}

/// Adjacency changes of an edit: face and edge rows with their vertices before and
/// after, numbered as the edit left them.
struct Rewired {
    faces: Vec<(u32, Vec<u32>, Vec<u32>)>,
    edges: Vec<(u32, Vec<u32>, Vec<u32>)>,
}

/// The new numbers of an edit that moved rows: stored row to new row, `GONE` if dropped.
struct Renumbered {
    verts: Vec<u32>,
    edges: Vec<u32>,
    faces: Vec<u32>,
    vert_count: usize,
}

/// Both tables keep the order of what survives, so rows stay ascending.
fn renumber(rows: &mut Rows, keys: &[u32], items: &[u32], new_keys: usize) {
    let mut starts = Vec::with_capacity(new_keys + 1);
    let mut kept = Vec::with_capacity(rows.items.len());
    for (old, &new) in keys.iter().enumerate() {
        if new == GONE {
            continue;
        }
        starts.resize(new as usize + 1, kept.len() as u32);
        kept.extend(rows.row(old as u32).iter()
            .filter_map(|&item| items.get(item as usize).copied().filter(|&item| item != GONE)));
    }
    starts.resize(new_keys + 1, kept.len() as u32);
    *rows = Rows { starts, items: kept, changed: FxHashMap::default() };
}

fn rewire(rows: &mut Rows, changes: Vec<(u32, Vec<u32>, Vec<u32>)>) {
    for (element, old, new) in changes {
        for &v in old.iter().filter(|v| !new.contains(v)) {
            rows.remove(v, element);
        }
        for &v in new.iter().filter(|v| !old.contains(v)) {
            rows.insert(v, element);
        }
    }
}

struct Weights {
    removed: Vec<i32>,
    replaced: Vec<(usize, Vec<(u32, f32)>)>,
    appended: Vec<Vec<(u32, f32)>>,
}

struct Splice {
    plan: RewritePlan,
    proof: MeshTopologyProof,
    weights: Option<Weights>,
    state: EditSelection,
    flagged: [Vec<u32>; 3],
    rewired: Rewired,
    renumbered: Option<Renumbered>,
}

impl NativeEngine {
    /// Carry the indexed neighborhood over a flat-column deletion. The caller
    /// has removed exactly these rows and kept the order of everything else.
    pub(in crate::dom::mesh) fn mesh_live_remove_rows(
        &mut self, mesh: Handle, before: u64, counts: [usize; 4], drops: [&[i32]; 3],
    ) {
        let revision = self.mesh_revision(mesh.old());
        let Some(live) = self.live_meshes.get_mut(&mesh.old()).filter(|live| live.revision == before) else {
            return;
        };
        if let Some(topology) = &mut live.topology {
            let map = |domain: usize| {
                let mut next = 0;
                let mut drop = drops[domain].iter().copied().peekable();
                (0..counts[domain]).map(|i| {
                    if drop.next_if_eq(&(i as i32)).is_some() {
                        GONE
                    } else {
                        let new = next;
                        next += 1;
                        new
                    }
                }).collect::<Vec<_>>()
            };
            let (verts, edges, faces) = (map(0), map(1), map(2));
            let keep = counts[0] - drops[0].len();
            renumber(&mut topology.faces, &verts, &faces, keep);
            renumber(&mut topology.edges, &verts, &edges, keep);
        }
        live.surface = None;
        live.flagged = None;
        live.revision = revision;
    }

    /// Write a kernel's result for a neighbourhood. `false` leaves the mesh as it was:
    /// the result is not a row edit, and the caller rewrites the whole mesh.
    pub fn mesh_patch_apply(&mut self, patch: MeshPatch, output: bmesh::Mesh, after: EditSelection) -> Result<bool> {
        let MeshPatch { mesh, columns, mut live, rows, before, replace_selection, .. } = patch;
        let Some(topology) = &live.topology else { return Ok(false) };
        let Some(splice) = self.mesh_splice(mesh, columns, topology, &rows, before, output, after, replace_selection)? else {
            self.keep_live_mesh(mesh, live);
            return Ok(false);
        };
        let Splice { plan, proof, weights, state, flagged, rewired, renumbered } = splice;
        self.transaction(|e| {
            let basis = e.topology_rewrite_basis();
            e.apply_plan(plan)?;
            if let Some(weights) = weights {
                e.splice_mesh_weights(mesh, &weights.removed, &weights.replaced, &weights.appended)?;
            }
            e.mesh_write_history(mesh, &state)?;
            e.finish_topology_rewrite(basis, mesh, proof);
            Ok(())
        })?;
        if let Some(topology) = &mut live.topology {
            if let Some(tables) = renumbered {
                renumber(&mut topology.faces, &tables.verts, &tables.faces, tables.vert_count);
                renumber(&mut topology.edges, &tables.verts, &tables.edges, tables.vert_count);
            }
            rewire(&mut topology.faces, rewired.faces);
            rewire(&mut topology.edges, rewired.edges);
        }
        live.surface = None;
        live.flagged = Some(flagged);
        self.keep_live_mesh(mesh, live);
        Ok(true)
    }

    #[allow(clippy::too_many_arguments)]
    fn mesh_splice(
        &self, mesh: Handle, columns: Columns, topology: &Topology, rows: &[Vec<u32>; 3],
        before: patch::Before, mut output: bmesh::Mesh, after: EditSelection, replace_selection: bool,
    ) -> Result<Option<Splice>> {
        let number = |value: AttrElem| match value {
            AttrElem::Int(number) => number,
            _ => -1,
        };
        let Some(at) = output.attrs.point_attrs.iter().position(|a| a.name == ROW_TRACE) else { return Ok(None) };
        let vert_numbers: Vec<i32> = output.attrs.point_attrs.remove(at).values.into_iter().map(number).collect();
        let Some(at) = output.attrs.face_attrs.iter().position(|a| a.name == ROW_TRACE) else { return Ok(None) };
        let face_numbers: Vec<i32> = output.attrs.face_attrs.remove(at).values.into_iter().map(number).collect();
        let Some(at) = output.attrs.edge_attrs.iter().position(|a| a.name == ROW_TRACE) else { return Ok(None) };
        let edge_trace = output.attrs.edge_attrs.remove(at).values;
        let edge_numbers: Vec<i32> = output.edges.iter()
            .map(|&[a, b]| edge_trace.get(&[a.min(b), a.max(b)]).copied().map_or(-1, number))
            .collect();
        if vert_numbers.len() != output.positions.len() || face_numbers.len() != output.faces.len()
            || [output.positions.len(), output.edges.len(), output.faces.len()]
                != [after.flags[0].len(), after.flags[1].len(), after.flags[2].len()]
        {
            return Ok(None);
        }

        // Split every domain at the marker triangle.
        let [vert_count, edge_count, face_count] = [rows[0].len(), rows[1].len(), rows[2].len()];
        let Some(marker) = vert_numbers.iter().position(|&n| n == vert_count as i32) else { return Ok(None) };
        if vert_numbers.get(marker + 1) != Some(&(vert_count as i32 + 1))
            || vert_numbers.get(marker + 2) != Some(&(vert_count as i32 + 2))
        {
            return Ok(None);
        }
        let marked = marker..marker + 3;
        let Some(marker_face) = output.faces.iter().zip(&face_numbers).position(|(face, &n)| {
            n == face_count as i32 && face.corners.iter().all(|c| marked.contains(&c.vertex))
        }) else { return Ok(None) };
        let is_marker = |edge: &bmesh::Edge| edge.iter().all(|v| marked.contains(v));
        let Some(marker_edge) = output.edges.iter().position(is_marker) else { return Ok(None) };
        if !output.edges.get(marker_edge..marker_edge + 3).is_some_and(|run| run.iter().all(is_marker)) {
            return Ok(None);
        }
        let (Some(verts), Some(edges), Some(faces)) = (
            Split::read(&vert_numbers, marker, 3, vert_count, true),
            Split::read(&edge_numbers, marker_edge, 3, edge_count, false),
            Split::read(&face_numbers, marker_face, 1, face_count, false),
        ) else {
            return Ok(None);
        };

        let [stored_verts, stored_edges, stored_faces, _] = columns.counts;
        let outside_face = |f: &u32| rows[2].binary_search(f).is_err();
        let vert_layout = Layout::new(stored_verts, &rows[0], &verts, output.positions.len(), |j| {
            let v = rows[0][j];
            Ok(topology.faces.row(v).iter().any(outside_face)
                || topology.edges.row(v).iter().any(|e| rows[1].binary_search(e).is_err()))
        })?;
        let edge_layout = Layout::new(stored_edges, &rows[1], &edges, output.edges.len(), |j| {
            let edge = rows[1][j] as usize;
            for &f in topology.faces.row(before.edges[j][0]).iter().filter(|f| outside_face(f)) {
                for c in columns.span(f as usize)? {
                    if columns.corner_edge(c)? == edge {
                        return Ok(true);
                    }
                }
            }
            Ok(false)
        })?;
        let face_layout = Layout::new(stored_faces, &rows[2], &faces, output.faces.len(), |_| Ok(false))?;

        let has = |name: &str, kind: i16| {
            columns.find(name, DOMAIN_FACE).is_some_and(|layer| layer.kind == kind)
        };
        let summary = MeshSummary {
            has_uv: columns.uv.is_some(),
            has_material_index: has("material_index", DT_INT32),
            has_sharp_face: has("sharp_face", DT_BOOL),
        };
        let geometry = bmesh_to_geometry(&output, &summary)?;
        let face_corners = |out: usize| geometry.face_offsets[out] as usize..geometry.face_offsets[out + 1] as usize;

        let mut corner_layout = Layout::empty(geometry.corner_verts.len());
        for &piece in &face_layout.pieces {
            match piece {
                Piece::Keep(from, to) => {
                    corner_layout.keep(columns.span(from)?.start, columns.span(to - 1)?.end);
                }
                Piece::Out(out) => for c in face_corners(out) {
                    corner_layout.push(c);
                },
            }
        }
        corner_layout.stable = face_layout.stable
            && faces.held.iter().all(|&(out, number)| face_corners(out).len() == before.faces[number].len());
        corner_layout.prefix = corner_layout.len - faces.appended.iter().map(|&out| face_corners(out).len()).sum::<usize>();
        if corner_layout.len > i32::MAX as usize {
            return Err(ShimError::range("mesh corner count overflow"));
        }

        // Kernel rows as stored bytes, numbered as the stored columns will be.
        let vert_table = (!vert_layout.stable).then(|| vert_layout.table(stored_verts));
        let edge_table = (!edge_layout.stable).then(|| edge_layout.table(stored_edges));
        let new_vert = |v: i32| vert_layout.placed[v as usize];
        let points: Vec<u8> = geometry.positions.iter().flatten().flat_map(|c| c.to_le_bytes()).collect();
        let ends = words(geometry.edges.iter().flat_map(|&[a, b]| [new_vert(a), new_vert(b)]));
        let corner_verts = words(geometry.corner_verts.iter().map(|&v| new_vert(v)));
        let edge_of: FxHashMap<(i32, i32), u32> = geometry.edges.iter().zip(&edge_layout.placed)
            .map(|(&[a, b], &row)| ((a.min(b), a.max(b)), row)).collect();
        let mut corner_edges = Vec::with_capacity(corner_verts.len());
        for out in 0..output.faces.len() {
            let span = face_corners(out);
            for c in span.clone() {
                let a = geometry.corner_verts[c];
                let b = geometry.corner_verts[if c + 1 == span.end { span.start } else { c + 1 }];
                let row = edge_of.get(&(a.min(b), a.max(b)))
                    .ok_or_else(|| ShimError::invalid("face edge missing from its neighbourhood"))?;
                corner_edges.extend_from_slice(&row.to_le_bytes());
            }
        }

        let record = self.value(mesh)?;
        let attr = |name: &str, data_type: i16, domain: i8, count: usize, bytes: ColumnBytes| OutAttr {
            name: name.to_owned(), data_type, domain, count, bytes, existing: None,
        };
        let mut attrs = vec![
            attr("position", DT_FLOAT3, DOMAIN_POINT, vert_layout.len,
                vert_layout.column(Some(&columns.position), &[0; 12], &points, None)?),
            attr(".edge_verts", DT_INT32_2D, DOMAIN_EDGE, edge_layout.len,
                edge_layout.column(Some(&columns.edges), &[0; 8], &ends, vert_table.as_deref())?),
            attr(".corner_vert", DT_INT32, DOMAIN_CORNER, corner_layout.len,
                corner_layout.column(Some(&columns.corner_verts), &[0; 4], &corner_verts,
                    vert_table.as_deref())?),
            attr(".corner_edge", DT_INT32, DOMAIN_CORNER, corner_layout.len,
                corner_layout.column(Some(&columns.corner_edges), &[0; 4], &corner_edges,
                    edge_table.as_deref())?),
        ];

        let mut fresh: Vec<(String, i8, i16, Vec<u8>)> = Vec::new();
        if !geometry.uvs.is_empty() {
            let name = rewrite_uv_name(record, &columns.inspect, true);
            let bytes = geometry.uvs.iter().flatten().flat_map(|c| c.to_le_bytes()).collect();
            fresh.push((name, DOMAIN_CORNER, DT_FLOAT2, bytes));
        }
        if !geometry.material_indices.is_empty() {
            let bytes = geometry.material_indices.iter().flat_map(|m| m.to_le_bytes()).collect();
            fresh.push(("material_index".into(), DOMAIN_FACE, DT_INT32, bytes));
        }
        if !geometry.sharp_face.is_empty() {
            let bytes = geometry.sharp_face.iter().map(|&sharp| u8::from(sharp)).collect();
            fresh.push(("sharp_face".into(), DOMAIN_FACE, DT_BOOL, bytes));
        }
        for extra in encode_bmesh_extra_attrs(&output, Endian::Little, Some(&after))? {
            let ColumnBytes::Owned(bytes) = extra.bytes else { return Ok(None) };
            fresh.push((extra.name, extra.domain, extra.data_type, bytes));
        }
        // A stored layer the kernel's mesh no longer has is selection state or nothing
        // a row edit may drop.
        if columns.layers.iter().any(|layer| {
            !layer.transient && !fresh.iter().any(|(name, domain, ..)| *domain == layer.domain && *name == layer.name)
        }) {
            return Ok(None);
        }
        let layouts = [&vert_layout, &edge_layout, &face_layout, &corner_layout];
        let outputs = [output.positions.len(), output.edges.len(), output.faces.len(), geometry.corner_verts.len()];
        for (name, domain, kind, bytes) in &fresh {
            let (name, domain, kind) = (name.as_str(), *domain, *kind);
            let Some(width) = attr_elem_size(kind) else { return Ok(None) };
            if bytes.len() != outputs[domain as usize] * width {
                return Ok(None);
            }
            let layout = layouts[domain as usize];
            let mut fill = vec![0; width];
            let mut old = None;
            let replace = replace_selection && matches!(name, ".select_vert" | ".select_edge" | ".select_poly");
            match columns.find(name, domain).filter(|_| !replace) {
                Some(layer) if layer.kind != kind => return Ok(None),
                Some(layer) if layer.single => {
                    if columns.counts[domain as usize] != 0 {
                        layer.row(0, &mut fill)?;
                    }
                }
                Some(layer) => old = Some(&layer.payload),
                None => {
                    let zero = decode_attr_elems(kind, bytes, 1, false, Endian::Little)
                        .and_then(|values| values.first().copied()).map(AttrElem::zero_like);
                    if let Some(zero) = zero {
                        let encoded = encode_attr_elems(kind, &[zero], Endian::Little);
                        if encoded.len() == width {
                            fill = encoded;
                        }
                    }
                }
            }
            let column = layout.column(old, &fill, bytes, None)?;
            attrs.push(attr(name, kind, domain, layout.len, column));
        }

        let poly_data = if face_layout.len == 0 { None } else {
            let dense = !(face_layout.stable && corner_layout.stable && stored_faces != 0);
            let mut shared = None;
            if !dense {
                let mut end = corner_layout.prefix;
                let suffix = words(faces.appended.iter().map(|&out| {
                    end += face_corners(out).len();
                    end as u32
                }));
                let mut column = columns.offsets.slice(0..(face_layout.prefix + 1) * 4)
                    .ok_or_else(columns::truncated)?;
                if suffix.is_empty() || column.append_padded(&suffix).is_some() {
                    shared = Some(ColumnBytes::Shared(column));
                }
            }
            Some(match shared {
                Some(column) => column,
                None => {
                    let mut stored = vec![0; columns.offsets.len()];
                    columns.offsets.read_at(0, &mut stored).ok_or_else(columns::truncated)?;
                    let stored: Vec<u32> = stored.as_chunks::<4>().0.iter().map(|w| u32::from_le_bytes(*w)).collect();
                    let mut offsets = Vec::with_capacity(face_layout.len + 1);
                    let mut end = 0u32;
                    offsets.push(end);
                    for &piece in &face_layout.pieces {
                        match piece {
                            Piece::Keep(from, to) => for face in from..to {
                                end += stored[face + 1] - stored[face];
                                offsets.push(end);
                            },
                            Piece::Out(out) => {
                                end += face_corners(out).len() as u32;
                                offsets.push(end);
                            }
                        }
                    }
                    ColumnBytes::Owned(words(offsets.into_iter()))
                }
            })
        };

        // Kept rows were validated when stored; only the written ones are new.
        let written = |layout: &Layout, out: usize| layout.placed[out] != GONE;
        let bounded = geometry.positions.iter().enumerate()
            .filter(|&(out, _)| written(&vert_layout, out))
            .all(|(_, p)| p.iter().all(|&c| crate::blend_bridge::safe_local_position(c)))
            && geometry.uvs.iter().all(|uv| uv.iter().all(|c| c.is_finite()))
            && output.attrs.corner_attrs.iter().filter(|a| a.name == "custom_normal")
                .flat_map(|a| a.values.iter().flatten())
                .all(|v| !matches!(v, AttrElem::Float3(n) if !n.iter().all(|c| c.is_finite())));
        let proof = if bounded && corner_layout.len - 2 * face_layout.len <= i32::MAX as usize / 3 {
            MeshTopologyProof::Local
        } else {
            MeshTopologyProof::Inspect
        };

        let weights = before.weights.as_ref().map(|old| {
            let row = |out: usize| output.attrs.vertex_weights.get(out).cloned().unwrap_or_default();
            Weights {
                removed: vert_layout.removed.iter().map(|&v| v as i32).collect(),
                replaced: verts.held.iter().filter_map(|&(out, number)| {
                    let weights = row(out);
                    (weights != old[number]).then(|| (rows[0][number] as usize, weights))
                }).collect(),
                appended: verts.appended.iter().map(|&out| row(out)).collect(),
            }
        });

        let placed = [&vert_layout.placed, &edge_layout.placed, &face_layout.placed];
        let new_row = |domain: usize, out: usize| {
            placed[domain].get(out).copied().filter(|&row| row != GONE).map(|row| row as usize)
        };
        let state = EditSelection {
            history: after.history.iter().filter_map(|&[d, i]| Some([d, new_row(d, i)?])).collect(),
            active_face: after.active_face.and_then(|face| new_row(2, face)),
            ..Default::default()
        };
        let flagged = std::array::from_fn(|domain| {
            let mut selected: Vec<u32> = after.flags[domain].iter().enumerate()
                .filter(|&(_, &flag)| flag != 0)
                .filter_map(|(out, _)| new_row(domain, out).map(|row| row as u32))
                .collect();
            selected.sort_unstable();
            selected
        });

        let renumbered = (!(vert_layout.stable && edge_layout.stable && face_layout.stable)).then(|| Renumbered {
            verts: vert_layout.table(stored_verts),
            edges: edge_layout.table(stored_edges),
            faces: face_layout.table(stored_faces),
            vert_count: vert_layout.len,
        });
        let moved = |v: u32| renumbered.as_ref().map_or(v, |tables| tables.verts[v as usize]);
        let ring = |out: usize| face_corners(out).map(|c| new_vert(geometry.corner_verts[c])).collect::<Vec<_>>();
        let link = |out: usize| geometry.edges[out].map(new_vert).to_vec();
        // A stored element's vertices go with the first row written in its place.
        let held = |split: &Split, at: usize, stored: &[u32]| {
            let (_, n) = split.held[at];
            if at > 0 && split.held[at - 1].1 == n {
                return Vec::new();
            }
            stored.iter().map(|&v| moved(v)).filter(|&v| v != GONE).collect()
        };
        let stable = renumbered.is_none();
        let rewired = Rewired {
            faces: face_layout.removed_local(&rows[2], stable).map(|(row, n)| (row, before.faces[n].clone(), Vec::new()))
                .chain(faces.held.iter().enumerate()
                    .map(|(at, &(out, n))| (face_layout.placed[out], held(&faces, at, &before.faces[n]), ring(out))))
                .chain(faces.appended.iter().map(|&out| (face_layout.placed[out], Vec::new(), ring(out))))
                .collect(),
            edges: edge_layout.removed_local(&rows[1], stable).map(|(row, n)| (row, before.edges[n].to_vec(), Vec::new()))
                .chain(edges.held.iter().enumerate()
                    .map(|(at, &(out, n))| (edge_layout.placed[out], held(&edges, at, &before.edges[n]), link(out))))
                .chain(edges.appended.iter().map(|&out| (edge_layout.placed[out], Vec::new(), link(out))))
                .collect(),
        };

        let mut keep: HashSet<u64> = [
            "active_uv_map_attribute", "default_uv_map_attribute", "stencil_uv_map_attribute",
            "clone_uv_map_attribute", "active_color_attribute", "default_color_attribute",
        ].into_iter().map(|field| record.ptr(field)).collect();
        keep.insert(0);
        let delete_addrs = columns.inspect.attrs.iter().flat_map(OldAttr::refs)
            .chain([columns.inspect.array_old, record.ptr("poly_offset_indices"), record.ptr("mselect")])
            .filter(|&old| !keep.contains(&old) && record.has_local_block(old))
            .collect::<std::collections::BTreeSet<_>>().into_iter().collect();
        let mesh_sdna = self.document().dna().find("Mesh")
            .ok_or_else(|| ShimError::invalid("missing Mesh schema"))?;
        let counts = [vert_layout.len, edge_layout.len, face_layout.len, corner_layout.len];
        let fields = [
            ["totvert", "totedge", "totpoly", "totloop"],
            ["verts_num", "edges_num", "faces_num", "corners_num"],
        ].into_iter().flatten().zip(counts.into_iter().cycle())
            .filter(|&(name, _)| self.document().dna().field(mesh_sdna, name).is_some())
            .map(|(name, value)| (name, value as i64))
            .collect();
        let plan = RewritePlan {
            owner: record.old(),
            schema: columns.schema,
            attrs,
            delete_addrs,
            counts: fields,
            poly_data,
            topology_proof: Some(proof),
            uv: UvPlan::Unchanged,
            uv_fields: [false; 4],
        };
        Ok(Some(Splice { plan, proof, weights, state, flagged, rewired, renumbered }))
    }

    /// Write the selection and visibility a kernel-free operator gave a neighbourhood.
    pub fn mesh_patch_select(&mut self, patch: MeshPatch, after: EditSelection) -> Result<()> {
        let MeshPatch { object, mesh, mut live, rows, before, .. } = patch;
        let generation = self.doc_generation();
        let topology = self.topology_rewrite_basis();
        let new_row = |domain: usize, i: usize| rows[domain].get(i).map(|&row| row as usize);
        let changed = |old: &[i32], new: &[i32], domain: usize, on: bool| {
            rows[domain].iter().enumerate()
                .filter(|&(i, _)| (old[i] != 0) != on && (new[i] != 0) == on)
                .map(|(_, &row)| row as usize)
                .collect::<Vec<_>>()
        };
        let history: Vec<[usize; 2]> = after.history.iter()
            .filter_map(|&[d, i]| Some([d, new_row(d, i)?])).collect();
        let stored: Vec<[usize; 2]> = before.history.iter()
            .filter_map(|&[d, i]| Some([d, new_row(d, i)?])).collect();
        let state = EditSelection {
            history,
            active_face: after.active_face.and_then(|face| new_row(2, face)),
            ..Default::default()
        };
        let history_changed = state.history != stored || after.active_face != before.active_face;
        let hidden_changed = (0..3).any(|d| {
            (0..rows[d].len()).any(|i| (before.hidden[d][i] != 0) != (after.hidden[d][i] != 0))
        });
        self.transaction(|e| {
            for (domain, column) in ["vertices", "edges", "polygons"].into_iter().enumerate() {
                for on in [true, false] {
                    let selected = changed(&before.flags[domain], &after.flags[domain], domain, on);
                    e.mesh_set_flag_rows(mesh, column, "select", &selected, on)?;
                    let hidden = changed(&before.hidden[domain], &after.hidden[domain], domain, on);
                    e.mesh_set_flag_rows(mesh, column, "hide", &hidden, on)?;
                }
            }
            if history_changed {
                e.mesh_write_history(mesh, &state)?;
            }
            if generation != e.doc_generation() {
                e.finish_topology_rewrite(topology, mesh, MeshTopologyProof::Local);
            }
            Ok(())
        })?;
        if !hidden_changed && generation != self.doc_generation() {
            self.retain_edit_selection_cage(object, generation);
        }
        live.flagged = Some(std::array::from_fn(|domain| {
            rows[domain].iter().enumerate().filter(|&(i, _)| after.flags[domain][i] != 0)
                .map(|(_, &row)| row).collect()
        }));
        self.keep_live_mesh(mesh, live);
        Ok(())
    }
}
