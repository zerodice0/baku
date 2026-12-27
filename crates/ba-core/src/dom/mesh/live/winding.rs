use super::{surface::{dense, face_span, layer_flags}, *};
use crate::bmesh::winding::{face_normal, outermost_face};
use rayon::prelude::*;

enum WindingEdit {
    Flip,
    Consistent { inside: bool },
}

struct Winding<'a> {
    surface: &'a Surface,
    offsets: &'a [u32],
    edges: &'a [u32],
    verts: &'a [u32],
    co: &'a [[f32; 3]],
}

impl Winding<'_> {
    fn point(&self, corner: usize) -> Vec3 {
        self.co[self.verts[corner] as usize].into()
    }

    fn neighbours(&self, face: u32) -> impl Iterator<Item = (u32, bool)> + '_ {
        face_span(self.offsets, face as usize).filter_map(|c| {
            let &[a, b] = self.surface.radial(self.edges[c]) else { return None; };
            let other = if a as usize == c { b } else { a } as usize;
            Some((self.surface.face_of_corner[other], self.verts[c] == self.verts[other]))
        })
    }

    fn flips(&self, selected: &[u8], inside: bool) -> Vec<u32> {
        // Visit groups in face order; each group and its winding use the same
        // LIFO traversal as the editable mesh, including unselected faces.
        let mut visit = vec![0u8; selected.len()];
        let mut work = Vec::new();
        let mut group = Vec::new();
        for seed in 0..selected.len() as u32 {
            if visit[seed as usize] != 0 { continue; }
            visit[seed as usize] = 1;
            work.push(seed);
            let mut any_selected = false;
            while let Some(f) = work.pop() {
                group.push(f);
                any_selected |= selected[f as usize] != 0;
                for (other, _) in self.neighbours(f) {
                    if visit[other as usize] == 0 {
                        visit[other as usize] = 1;
                        work.push(other);
                    }
                }
            }
            if any_selected {
                let (first, inward) = outermost_face(&group, |f| {
                    let span = face_span(self.offsets, f as usize);
                    span.clone().map(move |c| {
                        let p = if c == span.start { span.end - 1 } else { c - 1 };
                        let n = if c + 1 == span.end { span.start } else { c + 1 };
                        [self.point(p), self.point(c), self.point(n)]
                    })
                }, |f| {
                    let span = face_span(self.offsets, f as usize);
                    face_normal(span.len(), span.map(|c| self.point(c)))
                });
                let first = group[first];
                visit[first as usize] = 2 + u8::from(inward);
                work.push(first);
                while let Some(f) = work.pop() {
                    let flipped = visit[f as usize] == 3;
                    for (other, same) in self.neighbours(f) {
                        if visit[other as usize] == 1 {
                            visit[other as usize] = 2 + u8::from(flipped != same);
                            work.push(other);
                        }
                    }
                }
            }
            group.clear();
        }
        visit.into_iter().zip(selected).enumerate().filter_map(|(f, (state, &selected))| {
            (selected != 0 && ((state == 3) != inside)).then_some(f as u32)
        }).collect()
    }
}

fn reverse_batch(bytes: &mut [u8], offsets: &[u32], faces: &[u32], width: usize, keep_first: bool, base: usize) {
    if faces.len() >= 16_384 {
        let mid = faces.len() / 2;
        let at = offsets[faces[mid] as usize] as usize * width;
        let (left, right) = bytes.split_at_mut(at - base);
        rayon::join(
            || reverse_batch(left, offsets, &faces[..mid], width, keep_first, base),
            || reverse_batch(right, offsets, &faces[mid..], width, keep_first, at),
        );
        return;
    }
    for &face in faces {
        let span = face_span(offsets, face as usize);
        reverse_rows(&mut bytes[span.start * width - base..span.end * width - base], width, keep_first);
    }
}

fn reverse_rows(bytes: &mut [u8], width: usize, keep_first: bool) {
    let bytes = &mut bytes[if keep_first { width } else { 0 }..];
    let n = bytes.len() / width;
    let (first, rest) = bytes.split_at_mut(n / 2 * width);
    for (a, b) in first.chunks_exact_mut(width).zip(rest.rchunks_exact_mut(width)) {
        a.swap_with_slice(b);
    }
}

#[cfg(test)]
#[test]
fn winding_keeps_corner_attributes_on_their_vertices() -> Result<()> {
    let mut e = NativeEngine::new()?;
    e.mesh_upload("Panel", &[0.,0.,0., 1.,0.,0., 1.,1.,0., 0.,1.,0.], &[0,1,2,3], &[4], false)?;
    let object = e.find(Kind::Object, "Panel")?;
    crate::dom::mesh::local::add_test_layers(&mut e, object)?;
    e.mesh_set_flag_rows(object, "polygons", "select", &[0], true)?;
    let before = e.bmesh_read(object)?;
    assert!(e.mesh_recalculate_winding(object, true)?);
    let after = e.bmesh_read(object)?;
    let order = [0, 3, 2, 1];
    assert_eq!(after.faces[0].corners, order.map(|i| before.faces[0].corners[i]));
    for (a, b) in after.attrs.corner_attrs.iter().zip(&before.attrs.corner_attrs) {
        assert_eq!(a.values[0], order.map(|i| b.values[0][i]));
    }
    assert!(e.mesh_edit_selection(object)?.flags[2][0] != 0);
    Ok(())
}

impl NativeEngine {
    /// `false` means the mesh uses storage that needs the general BMesh write.
    pub fn mesh_recalculate_winding(&mut self, h: Handle, inside: bool) -> Result<bool> {
        self.mesh_edit_winding(h, WindingEdit::Consistent { inside })
    }

    pub fn mesh_flip_winding(&mut self, h: Handle) -> Result<bool> {
        self.mesh_edit_winding(h, WindingEdit::Flip)
    }

    fn mesh_edit_winding(&mut self, h: Handle, edit: WindingEdit) -> Result<bool> {
        let mesh = self.mesh_target_write(h)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(false); };
        let Some(mut selected) = layer_flags(&columns, ".select_poly", 2) else { return Ok(true); };
        if let Some(hidden) = layer_flags(&columns, ".hide_poly", 2) {
            for (select, hide) in selected.iter_mut().zip(hidden) { *select &= 1 ^ hide; }
        }
        if !selected.contains(&1) { return Ok(true); }
        // Explicit and inside flips also transform packed custom normals.
        if !matches!(edit, WindingEdit::Consistent { inside: false })
            && columns.find("custom_normal", DOMAIN_CORNER).is_some() { return Ok(false); }
        let Some(offsets) = dense::<u32>(&columns.offsets) else { return Ok(false); };
        let [_, _, face_count, corner_count] = columns.counts;
        if offsets.len() != face_count + 1 || offsets[0] != 0
            || offsets[face_count] as usize != corner_count
            || offsets.windows(2).any(|span| span[1] < span[0].saturating_add(3))
        {
            return Ok(false);
        }
        let mut live = self.take_live_mesh(mesh);
        let flips = match edit {
            WindingEdit::Flip => selected.iter().enumerate().filter_map(|(f, &on)| (on != 0).then_some(f as u32)).collect(),
            WindingEdit::Consistent { inside } => {
                if live.surface.is_none() { live.surface = Surface::build(&columns); }
                let Some(surface) = &live.surface else {
                    self.keep_live_mesh(mesh, live);
                    return Ok(false);
                };
                let Some(edges) = dense::<u32>(&columns.corner_edges) else { return Ok(false); };
                let Some(verts) = dense::<u32>(&columns.corner_verts) else { return Ok(false); };
                let Some(co) = dense::<[f32; 3]>(&columns.position) else { return Ok(false); };
                if verts.iter().any(|&v| v as usize >= co.len()) { return Ok(false); }
                Winding { surface, offsets: &offsets, edges: &edges, verts: &verts, co: &co }.flips(&selected, inside)
            }
        };
        if flips.is_empty() {
            self.keep_live_mesh(mesh, live);
            return Ok(true);
        }
        let record = self.value(mesh)?;
        let store = self.document();
        let work = columns.inspect.attrs.iter().filter(|a| a.domain == DOMAIN_CORNER && !a.is_single)
            .map(|a| {
                let data = store.shared_local_payload(record.old(), a.values_ptr).ok_or_else(columns::truncated)?;
                Ok((Key::data(mesh.old(), a.values_ptr), data,
                    attr_elem_size(a.data_type).ok_or_else(columns::truncated)?, a.name != ".corner_edge"))
            }).collect::<Result<Vec<_>>>()?;
        let changed = work.into_par_iter().map(|(key, mut data, width, keep_first)| {
            if flips.len() > columns.counts[2] / 8 {
                let mut out = vec![0; data.len()];
                data.read_at(0, &mut out).ok_or_else(columns::truncated)?;
                reverse_batch(&mut out, &offsets, &flips, width, keep_first, 0);
                data = out.into();
            } else {
                let mut scratch = Vec::new();
                for &f in &flips {
                    let s = face_span(&offsets, f as usize);
                    scratch.resize(s.len() * width, 0);
                    data.read_at(s.start * width, &mut scratch).ok_or_else(columns::truncated)?;
                    reverse_rows(&mut scratch, width, keep_first);
                    data.write_at(s.start * width, &scratch).ok_or_else(columns::truncated)?;
                }
            }
            Ok((key, data))
        }).collect::<Result<Vec<_>>>()?;
        let basis = self.topology_rewrite_basis();
        self.edit(|e| {
            for (key, data) in changed { e.set_shared_data(key, data)?; }
            e.note_mesh_topology(mesh.old(), super::super::super::MeshTopologyProof::Local);
            Ok(())
        })?;
        self.finish_topology_rewrite(basis, mesh, super::super::super::MeshTopologyProof::Local);
        if let Some(surface) = &mut live.surface { surface.reverse(&offsets, &flips); }
        self.keep_live_mesh(mesh, live);
        Ok(true)
    }
}
