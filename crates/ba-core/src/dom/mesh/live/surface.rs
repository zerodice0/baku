//! Corner adjacency is a counting-sort of the authored edge column. Geometry
//! and custom data stay in their stored columns, not in a second mesh.
use super::*;
use rayon::prelude::*;
use std::ops::Range;

pub(super) fn dense<T: bytemuck::Pod>(payload: &BlockPayload) -> Option<Cow<'_, [T]>> {
    let size = std::mem::size_of::<T>();
    if payload.len() == 0 { return Some(Cow::Borrowed(&[])); }
    if let Some(bytes) = payload.chunks().next()
        && bytes.len() == payload.len()
        && let Ok(values) = bytemuck::try_cast_slice(bytes)
    {
        return Some(Cow::Borrowed(values));
    }
    if !payload.len().is_multiple_of(size) { return None; }
    let mut values = vec![T::zeroed(); payload.len() / size];
    payload.read_at(0, bytemuck::cast_slice_mut(&mut values))?;
    Some(Cow::Owned(values))
}

pub(super) struct Surface {
    edge_corners: Rows,
    pub face_of_corner: Vec<u32>,
}

impl Surface {
    pub(super) fn build(columns: &Columns) -> Option<Self> {
        let [_, edges, faces, corners] = columns.counts;
        let offsets = dense::<u32>(&columns.offsets)?;
        let edge_of_corner = dense::<u32>(&columns.corner_edges)?;
        if edge_of_corner.len() != corners
            || edge_of_corner.iter().any(|&e| e as usize >= edges)
            || (faces != 0 && (offsets.len() != faces + 1 || offsets[0] != 0
                || offsets[faces] as usize != corners
                || offsets.windows(2).any(|span| span[1] < span[0].saturating_add(3))))
        { return None; }
        let (edge_corners, face_of_corner) = rayon::join(
            || Rows::build(edges, edge_of_corner.iter().enumerate().map(|(c, &e)| (e, c as u32))),
            || {
                let mut faces = Vec::with_capacity(corners);
                for (f, span) in offsets.windows(2).enumerate() {
                    faces.resize(span[1] as usize, f as u32);
                }
                faces
            },
        );
        Some(Self { edge_corners, face_of_corner })
    }

    pub(super) fn radial(&self, edge: u32) -> &[u32] {
        self.edge_corners.row(edge)
    }

    pub(super) fn reverse(&mut self, offsets: &[u32], faces: &[u32]) {
        let mut flipped = vec![false; offsets.len() - 1];
        for &f in faces { flipped[f as usize] = true; }
        let face_of = &self.face_of_corner;
        self.edge_corners.items.par_iter_mut().for_each(|corner| {
            let f = face_of[*corner as usize] as usize;
            if flipped[f] {
                *corner = offsets[f + 1] - 1 - (*corner - offsets[f]);
            }
        });
    }
}

pub(super) fn face_span(offsets: &[u32], face: usize) -> Range<usize> {
    offsets[face] as usize..offsets[face + 1] as usize
}

pub(super) fn layer_flags(columns: &Columns, name: &str, domain: usize) -> Option<Vec<u8>> {
    let layer = columns.find(name, domain as i8)?;
    if layer.single {
        Some(vec![u8::from(layer.is_set(0)); columns.counts[domain]])
    } else {
        Some(layer.payload.chunks().flatten().map(|&v| u8::from(v != 0)).collect())
    }
}

impl NativeEngine {
    /// Walk edge-connected visible face islands, retaining the radial index for
    /// subsequent selection and winding edits on this mesh revision.
    pub fn mesh_linked_face_selection(&mut self, h: Handle, seam: bool, sharp: bool) -> Result<bool> {
        let mesh = self.mesh_target_write(h)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(false); };
        let Some(selected) = columns.find(".select_poly", DOMAIN_FACE) else { return Ok(true); };
        let mut queue = selected.set_rows(columns.counts[2]);
        if queue.is_empty() { return Ok(true); }
        let mut live = self.take_live_mesh(mesh);
        if live.surface.is_none() { live.surface = Surface::build(&columns); }
        let Some(surface) = &live.surface else {
            self.keep_live_mesh(mesh, live);
            return Ok(false);
        };
        let [nv, ne, nf, _] = columns.counts;
        let Some(offsets) = dense::<u32>(&columns.offsets) else { return Ok(false); };
        let Some(edges) = dense::<u32>(&columns.corner_edges) else { return Ok(false); };
        let Some(verts) = dense::<u32>(&columns.corner_verts) else { return Ok(false); };
        if verts.iter().any(|&v| v as usize >= nv) { return Ok(false); }
        let names = [".select_vert", ".select_edge", ".select_poly"];
        let stored: [_; 3] = std::array::from_fn(|d| layer_flags(&columns, names[d], d));
        let exists = stored.each_ref().map(Option::is_some);
        let [v, e, f] = stored;
        let mut v = v.unwrap_or_else(|| vec![0; nv]);
        let mut e = e.unwrap_or_else(|| vec![0; ne]);
        let mut f = f.unwrap_or_else(|| vec![0; nf]);
        let hidden = [".hide_vert", ".hide_edge", ".hide_poly"];
        let hidden: [_; 3] = std::array::from_fn(|d| layer_flags(&columns, hidden[d], d));
        let hid = |d: usize, i: usize| hidden[d].as_ref().is_some_and(|p| p[i] != 0);
        let mut visited = vec![false; ne];
        for (name, on) in [("uv_seam", seam), ("sharp_edge", sharp)] {
            if on && let Some(delimit) = columns.find(name, DOMAIN_EDGE) {
                for i in delimit.set_rows(ne) { visited[i as usize] = true; }
            }
        }
        while let Some(face) = queue.pop() {
            let face = face as usize;
            if hid(2, face) { continue; }
            for c in face_span(&offsets, face) {
                let edge = edges[c] as usize;
                let vert = verts[c] as usize;
                if !hid(0, vert) { v[vert] = 1; }
                if hid(1, edge) { continue; }
                e[edge] = 1;
                if std::mem::replace(&mut visited[edge], true) { continue; }
                for &corner in surface.radial(edge as u32) {
                    let other = surface.face_of_corner[corner as usize] as usize;
                    if f[other] == 0 && !hid(2, other) {
                        f[other] = 1;
                        queue.push(other as u32);
                    }
                }
            }
        }
        self.apply_edit_selection_bytes(h, mesh, [v, e, f], exists)?;
        live.flagged = None;
        self.keep_live_mesh(mesh, live);
        Ok(true)
    }
}
