//! Row permutations change numbering, not topology or the custom data on each element.
use super::{surface::dense, *};
use crate::bmesh::EditSelection;
use rayon::prelude::*;

impl NativeEngine {
    /// Apply new-to-old vertex, edge and face orders directly to ordinary authored columns.
    /// An empty order leaves that domain in place. Other storage still uses the BMesh path.
    pub fn mesh_reorder_rows(
        &mut self, object: Handle, orders: &[Vec<usize>; 3], state: &EditSelection,
    ) -> Result<bool> {
        let mesh = self.mesh_target_write(object)?;
        let Some(columns) = Columns::load(self, mesh)? else { return Ok(false); };
        let record = self.value(mesh)?;
        if record.ptr("dvert") != 0 || record.ptr("vdata.layers") != 0
            || record.ptr("vert_data.layers") != 0 || record.ptr("key") != 0
        {
            return Ok(false);
        }
        let remap = |order: &[usize], count: usize| -> Option<Vec<u32>> {
            if order.is_empty() { return Some(Vec::new()); }
            if order.len() != count { return None; }
            let mut inverse = vec![u32::MAX; count];
            for (new, &old) in order.iter().enumerate() {
                if std::mem::replace(inverse.get_mut(old)?, new as u32) != u32::MAX { return None; }
            }
            Some(inverse)
        };
        let (Some(verts), Some(edges)) = (remap(&orders[0], columns.counts[0]), remap(&orders[1], columns.counts[1])) else {
            return Ok(false);
        };
        let Some(faces) = remap(&orders[2], columns.counts[2]) else { return Ok(false); };
        if orders.iter().all(Vec::is_empty) { return Ok(true); }
        let offsets = dense::<u32>(&columns.offsets).ok_or_else(columns::truncated)?;
        let new_offsets = if orders[2].is_empty() {
            Vec::new()
        } else {
            let n = columns.counts[2];
            if offsets.len() != n + 1 || offsets[0] != 0 || offsets[n] as usize != columns.counts[3]
                || offsets.windows(2).any(|pair| pair[1] < pair[0] + 3)
            { return Ok(false); }
            let mut out = Vec::with_capacity(n + 1);
            out.push(0);
            for &f in &orders[2] { out.push(out.last().unwrap() + (offsets[f + 1] - offsets[f])); }
            out
        };
        let store = self.document();
        let mut payload_ids = rustc_hash::FxHashSet::default();
        if columns.inspect.attrs.iter().any(|a| {
            a.values_ptr != 0 && !payload_ids.insert(a.values_ptr)
        }) { return Ok(false); }
        let work = columns.inspect.attrs.iter().filter(|a| !a.is_single).filter_map(|a| {
            let domain = a.domain as usize;
            if columns.counts[domain] == 0 { return None; }
            let reorder = &orders[domain.min(2)];
            let mapped = match a.name.as_str() {
                ".edge_verts" | ".corner_vert" => verts.as_slice(),
                ".corner_edge" => edges.as_slice(),
                _ => &[],
            };
            if reorder.is_empty() && mapped.is_empty() { return None; }
            Some(store.shared_local_payload(mesh.old(), a.values_ptr).ok_or_else(columns::truncated)
                .map(|payload| (a, reorder.as_slice(), mapped, payload)))
        }).collect::<Result<Vec<_>>>()?;
        let mut changes = work.into_par_iter().map(|(a, order, mapped, payload)| {
            let width = attr_elem_size(a.data_type).ok_or_else(columns::truncated)?;
            let count = columns.counts[a.domain as usize];
            let len = count * width;
            // Byte columns are stored padded to four; the rewrite keeps the block size.
            let stored = payload.len();
            let payload = payload.slice(0..len).ok_or_else(columns::truncated)?;
            let source = dense::<u8>(&payload).ok_or_else(columns::truncated)?;
            let mut output = if order.is_empty() {
                source.into_owned()
            } else {
                let mut output = Vec::with_capacity(source.len());
                if a.domain == DOMAIN_CORNER {
                    for &f in order {
                        output.extend_from_slice(&source[offsets[f] as usize * width..offsets[f + 1] as usize * width]);
                    }
                } else {
                    for &i in order { output.extend_from_slice(&source[i * width..(i + 1) * width]); }
                }
                output
            };
            if !mapped.is_empty() {
                for word in output.chunks_exact_mut(4) {
                    let before = u32::from_le_bytes(word.try_into().unwrap()) as usize;
                    let after = mapped.get(before).ok_or_else(columns::truncated)?;
                    word.copy_from_slice(&after.to_le_bytes());
                }
            }
            output.resize(stored, 0);
            Ok((Key::data(mesh.old(), a.values_ptr), BlockPayload::from(output)))
        }).collect::<Result<Vec<_>>>()?;
        if !new_offsets.is_empty() {
            let bytes: Vec<_> = new_offsets.into_iter().flat_map(u32::to_le_bytes).collect();
            changes.push((Key::data(mesh.old(), record.ptr("poly_offset_indices")), bytes.into()));
        }
        let map = |domain: usize, row: usize| {
            [&verts, &edges, &faces][domain].get(row).map_or(row, |&i| i as usize)
        };
        let remapped = EditSelection {
            active_face: state.active_face.map(|f| map(2, f)),
            history: state.history.iter().map(|&[d, i]| [d, map(d, i)]).collect(),
            ..Default::default()
        };
        self.transaction(|engine| {
            let basis = engine.topology_rewrite_basis();
            engine.edit(|edit| {
                for (key, data) in changes { edit.set_shared_data(key, data)?; }
                edit.note_mesh_topology(mesh.old(), super::super::super::MeshTopologyProof::Local);
                Ok(())
            })?;
            if remapped.history != state.history || remapped.active_face != state.active_face {
                engine.mesh_write_history(mesh, &remapped)?;
            }
            engine.finish_topology_rewrite(basis, mesh, super::super::super::MeshTopologyProof::Local);
            Ok(())
        })?;
        Ok(true)
    }
}
