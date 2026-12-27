//! The live edit mesh: what an operator needs beyond the stored columns to touch only
//! its own elements. The columns stay in the document, so every reader, checkpoint and
//! undo step sees an edit as soon as it is made, and shares the pages it left alone.
//!
//! One is kept per mesh datablock, however many objects use it. It describes one
//! revision of that datablock: a write that does not carry it forward, such as a script
//! writing an element, an undo or a rollback, leaves it behind and it is rebuilt.

use super::*;
use rustc_hash::FxHashMap;
use std::ops::Range;

mod clip;
mod columns;
mod patch;
mod reorder;
mod splice;
mod surface;
mod winding;

use columns::{Columns, Layer};
use surface::Surface;
pub use patch::MeshPatch;

pub(in crate::dom) struct LiveMesh {
    /// `Blend::id_revision` of the mesh described.
    revision: u64,
    topology: Option<Topology>,
    /// Edge-to-corner adjacency, built only for surface-wide walks.
    surface: Option<Surface>,
    /// Ascending rows with `.select_vert`, `.select_edge` and `.select_poly` set.
    flagged: Option<[Vec<u32>; 3]>,
}

/// The elements at each vertex, ascending. Appends and local rewrites go to
/// `changed` until an edit that moves rows renumbers the whole index.
struct Rows {
    starts: Vec<u32>,
    items: Vec<u32>,
    changed: FxHashMap<u32, Vec<u32>>,
}

impl Rows {
    fn build(keys: usize, pairs: impl Iterator<Item = (u32, u32)> + Clone) -> Self {
        let mut starts = vec![0u32; keys + 1];
        for (key, _) in pairs.clone() {
            starts[key as usize + 1] += 1;
        }
        for i in 0..keys {
            starts[i + 1] += starts[i];
        }
        let mut items = vec![0u32; starts[keys] as usize];
        for (key, item) in pairs {
            let at = &mut starts[key as usize];
            items[*at as usize] = item;
            *at += 1;
        }
        starts.copy_within(..keys, 1);
        starts[0] = 0;
        Self { starts, items, changed: FxHashMap::default() }
    }

    fn base(&self, key: u32) -> Range<usize> {
        match (self.starts.get(key as usize), self.starts.get(key as usize + 1)) {
            (Some(&from), Some(&to)) => from as usize..to as usize,
            _ => 0..0,
        }
    }

    fn row(&self, key: u32) -> &[u32] {
        match self.changed.get(&key) {
            Some(row) => row,
            None => &self.items[self.base(key)],
        }
    }

    fn row_mut(&mut self, key: u32) -> &mut Vec<u32> {
        let base = self.base(key);
        let items = &self.items;
        self.changed.entry(key).or_insert_with(|| items[base].to_vec())
    }

    fn insert(&mut self, key: u32, item: u32) {
        let row = self.row_mut(key);
        if let Err(at) = row.binary_search(&item) {
            row.insert(at, item);
        }
    }

    fn remove(&mut self, key: u32, item: u32) {
        self.row_mut(key).retain(|&held| held != item);
    }
}

struct Topology {
    faces: Rows,
    edges: Rows,
}

impl Topology {
    /// `None` for columns that do not index each other, which the whole-mesh reader reports.
    fn build(columns: &Columns) -> Option<Self> {
        let [verts, edges, faces, corners] = columns.counts;
        use surface::dense;
        let ends = dense::<[u32; 2]>(&columns.edges)?;
        let corner_verts = dense::<u32>(&columns.corner_verts)?;
        let corner_edges = dense::<u32>(&columns.corner_edges)?;
        let offsets = if faces == 0 { Cow::Borrowed(&[0][..]) } else { dense::<u32>(&columns.offsets)? };
        if ends.len() != edges || corner_verts.len() != corners || corner_edges.len() != corners
            || offsets.len() != faces + 1
            || offsets[0] != 0 || offsets[faces] as usize != corners
            || offsets.windows(2).any(|span| span[1] < span[0].saturating_add(3))
            || ends.iter().flatten().any(|&v| v as usize >= verts)
            || corner_verts.iter().any(|&v| v as usize >= verts)
            || corner_edges.iter().any(|&e| e as usize >= edges)
        {
            return None;
        }
        let offsets: &[u32] = &offsets;
        let corner_verts: &[u32] = &corner_verts;
        let (faces, edges) = rayon::join(
            || Rows::build(verts, (0..faces).flat_map(move |face| {
                (offsets[face]..offsets[face + 1]).map(move |c| (corner_verts[c as usize], face as u32))
            })),
            || Rows::build(verts, ends.iter().enumerate().flat_map(|(edge, &[a, b])| {
                [(a, edge as u32), (b, edge as u32)]
            })),
        );
        Some(Self { faces, edges })
    }
}

impl LiveMesh {
    /// The selected rows, read from the stored flags the first time.
    fn flagged(&mut self, columns: &Columns) -> &[Vec<u32>; 3] {
        self.flagged.get_or_insert_with(|| {
            std::array::from_fn(|domain| {
                let name = [".select_vert", ".select_edge", ".select_poly"][domain];
                columns.find(name, domain as i8)
                    .map_or_else(Vec::new, |layer| layer.set_rows(columns.counts[domain]))
            })
        })
    }
}

struct LiveLoops<'a> {
    columns: &'a Columns,
    topology: &'a Topology,
    seams: Option<&'a Layer>,
    sharp: Option<&'a Layer>,
    hidden_edges: Option<&'a Layer>,
    hidden_faces: Option<&'a Layer>,
    materials: Option<&'a Layer>,
}

impl crate::bmesh::LoopTopology for LiveLoops<'_> {
    fn edge_vertices(&self, edge: usize) -> [usize; 2] {
        self.columns.edge(edge).unwrap_or([0; 2])
    }
    fn radial(&self, edge: usize) -> Cow<'_, [(usize, usize)]> {
        let [a, _] = self.edge_vertices(edge);
        let mut out = Vec::new();
        for &face in self.topology.faces.row(a as u32) {
            let Ok(span) = self.columns.span(face as usize) else { continue };
            let start = span.start;
            out.extend(span.filter(|&c| self.columns.corner_edge(c).ok() == Some(edge))
                .map(|c| (face as usize, c - start)));
        }
        Cow::Owned(out)
    }
    fn face_len(&self, face: usize) -> usize {
        self.columns.span(face).map_or(0, |span| span.len())
    }
    fn face_edge(&self, face: usize, corner: usize) -> usize {
        self.columns.span(face).and_then(|span| self.columns.corner_edge(span.start + corner)).unwrap_or(0)
    }
    fn face_vertex(&self, face: usize, corner: usize) -> usize {
        self.columns.span(face).and_then(|span| self.columns.corner_vertex(span.start + corner)).unwrap_or(0)
    }
    fn disk(&self, vertex: usize) -> Cow<'_, [usize]> {
        Cow::Owned(self.topology.edges.row(vertex as u32).iter().map(|&e| e as usize).collect())
    }
    fn face_material(&self, face: usize) -> u32 {
        self.materials.and_then(|layer| layer.int(face).ok()).map_or(0, |material| material as u32)
    }
    fn marked(&self, edge: usize, mark: usize) -> bool {
        [self.seams, self.sharp][mark].is_some_and(|layer| layer.is_set(edge))
    }
    fn edge_hidden(&self, edge: usize) -> bool {
        self.hidden_edges.is_some_and(|layer| layer.is_set(edge))
    }
    fn face_hidden(&self, face: usize) -> bool {
        self.hidden_faces.is_some_and(|layer| layer.is_set(face))
    }
}

impl NativeEngine {
    pub(in crate::dom) fn mesh_revision(&self, mesh_old: u64) -> u64 {
        self.document().id_revision(mesh_old).unwrap_or(0)
    }

    /// The live mesh that still describes `mesh`, or an empty one. It is out of the
    /// engine until `keep_live_mesh`, so a failed edit cannot leave it half updated.
    fn take_live_mesh(&mut self, mesh: Handle) -> LiveMesh {
        let revision = self.mesh_revision(mesh.old());
        self.live_meshes.remove(&mesh.old()).filter(|live| live.revision == revision)
            .unwrap_or(LiveMesh { revision, topology: None, surface: None, flagged: None })
    }

    fn keep_live_mesh(&mut self, mesh: Handle, mut live: LiveMesh) {
        live.revision = self.mesh_revision(mesh.old());
        self.live_meshes.insert(mesh.old(), live);
    }

    pub(in crate::dom) fn drop_live_mesh(&mut self, mesh_old: u64) {
        self.live_meshes.remove(&mesh_old);
    }

    /// Carry the live mesh over a write, made on revision `before`, that kept the
    /// topology. `selection` says the selected rows are the same too.
    pub(in crate::dom) fn carry_live_mesh(&mut self, mesh_old: u64, before: u64, selection: bool) {
        let revision = self.mesh_revision(mesh_old);
        if let Some(live) = self.live_meshes.get_mut(&mesh_old)
            && live.revision == before
        {
            live.revision = revision;
            if !selection {
                live.flagged = None;
            }
        }
    }

    /// Selected rows of the live mesh, when it is current and has read them.
    pub(in crate::dom) fn live_selected(&self, mesh_old: u64, domain: usize) -> Option<&[u32]> {
        let live = self.live_meshes.get(&mesh_old).filter(|live| live.revision == self.mesh_revision(mesh_old))?;
        live.flagged.as_ref().map(|rows| rows[domain].as_slice())
    }

    /// Whether a current live edit mesh is held for the mesh of `h`.
    pub fn mesh_has_live_edit(&self, h: Handle) -> bool {
        self.mesh_target_read(h).is_ok_and(|mesh| {
            self.live_meshes.get(&mesh.old()).is_some_and(|live| live.revision == self.mesh_revision(mesh.old()))
        })
    }

    /// The loop or ring members of `seeds`, walked over the live adjacency. `None`
    /// when the mesh needs the whole-mesh reader.
    pub fn mesh_loop_members(
        &mut self, h: Handle, seeds: &[usize], ring: bool, faces: bool, delimit: &[&str],
    ) -> Result<Option<Vec<usize>>> {
        let mesh = self.mesh_target_write(h)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(None) };
        if seeds.iter().any(|&seed| seed >= columns.counts[1]) {
            return Ok(None);
        }
        let mut live = self.take_live_mesh(mesh);
        if live.topology.is_none() {
            live.topology = Topology::build(&columns);
        }
        let members = live.topology.as_ref().map(|topology| {
            let loops = LiveLoops {
                columns: &columns,
                topology,
                seams: columns.find("uv_seam", DOMAIN_EDGE),
                sharp: columns.find("sharp_edge", DOMAIN_EDGE),
                hidden_edges: columns.find(".hide_edge", DOMAIN_EDGE),
                hidden_faces: columns.find(".hide_poly", DOMAIN_FACE),
                materials: columns.find("material_index", DOMAIN_FACE),
            };
            crate::bmesh::walk_loops(&loops, seeds, ring, faces, delimit)
        });
        self.keep_live_mesh(mesh, live);
        Ok(members)
    }
}

#[cfg(test)]
mod tests;
