use super::*;

pub(super) fn remove_span(payload: BlockPayload, width: usize, span: std::ops::Range<usize>) -> ColumnBytes {
    let left = payload.slice(0..span.start * width).unwrap();
    let right = payload.slice(span.end * width..payload.len()).unwrap();
    let mut out = Vec::with_capacity((left.len() + right.len()).next_multiple_of(4));
    for chunk in left.chunks().chain(right.chunks()) { out.extend_from_slice(chunk); }
    out.into()
}

pub(super) fn remove_rows(payload: BlockPayload, width: usize, removed: &[i32]) -> ColumnBytes {
    if removed.is_empty() { return payload_copy(payload, None, &[]); }
    let mut out = Vec::with_capacity((payload.len() - width * removed.len()).next_multiple_of(4));
    let mut start = 0;
    for end in removed.iter().map(|&i| i as usize * width).chain([payload.len()]) {
        let part = payload.slice(start..end).unwrap();
        for chunk in part.chunks() { out.extend_from_slice(chunk); }
        start = end + width;
    }
    out.into()
}

fn unselected_boundary(source: &DenseColumns<'_>, domain: i8, name: &str, boundary: &[i32]) -> Option<Vec<bool>> {
    let mut keep = vec![true; boundary.len()];
    if let Some(flags) = source.optional_attr(name, domain, 1)? {
        for (i, &flag) in flags.chunks().flatten().enumerate() {
            if flag != 0 {
                keep[boundary.binary_search(&(i as i32)).ok()?] = false;
            }
        }
    }
    Some(keep)
}

/// Columns of the mesh left after removing one face and its dropped boundary.
struct Retained {
    attrs: Vec<OutAttr>,
    uv: Option<OutAttr>,
    extra: Vec<OutAttr>,
    counts: [usize; 4],
    offsets: Option<ColumnBytes>,
    state: EditSelection,
}

impl Retained {
    fn read(
        source: &DenseColumns<'_>, input: &FaceInput, layers: &Layers, face: usize,
        drop_verts: &[i32], drop_edges: &[i32],
    ) -> Option<Self> {
        let [nv, ne, nf, nc] = source.counts;
        let start = usize::try_from(i32::from_le_bytes(row(&input.offsets, face)?)).ok()?;
        let end = usize::try_from(i32::from_le_bytes(row(&input.offsets, face + 1)?)).ok()?;
        if end < start || end > nc { return None; }
        let n = end - start;
        let new_verts = nv - drop_verts.len();
        let new_edges = ne - drop_edges.len();
        let new_loops = nc - n;
        // The original keeps an active face, remapping it by coordinates if it
        // was the removed one.
        let mut active_face = usize::try_from(source.mesh.int("act_face")).ok().filter(|&i| i < nf);
        if active_face == Some(face) {
            let mut signature = Vec::with_capacity(n);
            input.signature(face, &mut signature)?;
            active_face = input.find_signature_face(nf, &signature, |i| i == face)?;
        }
        let active_face = active_face.map(|i| i - usize::from(i > face));
        let split_edges = if drop_verts.is_empty() {
            remove_rows(input.edges.clone(), 8, drop_edges)
        } else {
            let mut bytes = Vec::with_capacity(new_edges * 8);
            let mut skipped = drop_edges.iter().copied().peekable();
            let mut cursor = 0;
            for span in input.edges.chunks() {
                for (i, endpoints) in number_rows::<2>(span).enumerate() {
                    if skipped.peek() == Some(&((cursor + i) as i32)) { skipped.next(); continue; }
                    for v in endpoints { bytes.extend_from_slice(&compact(v, drop_verts).to_le_bytes()); }
                }
                cursor += span.len() / 8;
            }
            bytes.into()
        };
        let end_columns = |source: &BlockPayload, removed: &[i32]| -> Option<ColumnBytes> {
            let left = source.slice(0..start * 4)?;
            let right = source.slice(end * 4..source.len())?;
            let mut out = Vec::with_capacity(new_loops * 4);
            for span in left.chunks().chain(right.chunks()) {
                if removed.is_empty() { out.extend_from_slice(span); continue; }
                for [i] in number_rows::<1>(span) { out.extend_from_slice(&compact(i, removed).to_le_bytes()); }
            }
            Some(out.into())
        };
        let new_corners = end_columns(&input.corners, drop_verts)?;
        let new_corner_edges = end_columns(&input.corner_edges, drop_edges)?;
        let offsets = if nf == 1 { None } else {
            let mut out = Vec::with_capacity(4 * nf);
            for span in input.offsets.slice(0..(face + 1) * 4)?.chunks() { out.extend_from_slice(span); }
            for span in input.offsets.slice((face + 2) * 4..input.offsets.len())?.chunks() {
                for [offset] in number_rows::<1>(span) { out.extend_from_slice(&(offset - n as i32).to_le_bytes()); }
            }
            Some(out.into())
        };
        let mut attrs = vec![
            attribute("position", DT_FLOAT3, DOMAIN_POINT, new_verts, remove_rows(input.position.clone(), 12, drop_verts)),
            attribute(".edge_verts", DT_INT32_2D, DOMAIN_EDGE, new_edges, split_edges),
            attribute(".corner_vert", DT_INT32, DOMAIN_CORNER, new_loops, new_corners),
            attribute(".corner_edge", DT_INT32, DOMAIN_CORNER, new_loops, new_corner_edges),
        ];
        if nf > 1 {
            if let Some(p) = &input.material { attrs.push(attribute("material_index", DT_INT32, DOMAIN_FACE, nf - 1, remove_rows(p.clone(), 4, &[face as i32]))); }
            if let Some(p) = &input.sharp { attrs.push(attribute("sharp_face", DT_BOOL, DOMAIN_FACE, nf - 1, remove_rows(p.clone(), 1, &[face as i32]))); }
        }
        let (uv, extra) = layers.retained(drop_verts, drop_edges, face as i32, start..end);
        Some(Self {
            attrs, uv, extra, counts: [new_verts, new_edges, nf - 1, new_loops], offsets,
            state: EditSelection { active_face, ..Default::default() },
        })
    }

    fn plan(self, engine: &NativeEngine, source: DenseColumns<'_>) -> Result<(RewritePlan, EditSelection)> {
        // Removing rows adds no positions, so the kept ones stay in range.
        let plan = source.plan_with_layers(engine, self.attrs, self.extra, self.counts, self.offsets, self.uv, true)?;
        Ok((plan, self.state))
    }
}

struct Split {
    selected: MeshGeometry,
    selected_layers: Vec<OutAttr>,
    selected_verts: Vec<i32>,
    dropped_verts: Vec<i32>,
    retained: Retained,
}

impl Split {
    fn read(source: &DenseColumns<'_>, input: FaceInput, layers: &Layers, face: usize) -> Option<Self> {
        let [nv, ne, _, nc] = source.counts;
        let start = usize::try_from(i32::from_le_bytes(row(&input.offsets, face)?)).ok()?;
        let end = usize::try_from(i32::from_le_bytes(row(&input.offsets, face + 1)?)).ok()?;
        if end < start + 3 || end > nc { return None; }
        let n = end - start;
        let ring: Vec<_> = (start..end).map(|i| row(&input.corners, i).map(i32::from_le_bytes)).collect::<Option<_>>()?;
        let mut verts = ring.clone();
        verts.sort_unstable();
        verts.dedup();
        if verts.len() != n || verts.iter().any(|&v| v as usize >= nv) { return None; }
        let mut edges: Vec<_> = (start..end).map(|i| row(&input.corner_edges, i).map(i32::from_le_bytes)).collect::<Option<_>>()?;
        for (i, &edge) in edges.iter().enumerate() {
            if edge as usize >= ne { return None; }
            let [a, b] = ints::<2, 8>(&input.edges, edge as usize)?;
            if pair(a, b) != pair(ring[i], ring[(i + 1) % n]) { return None; }
        }
        edges.sort_unstable();
        let mut shared_verts = unselected_boundary(source, DOMAIN_POINT, ".select_vert", &verts)?;
        let mut shared_edges = unselected_boundary(source, DOMAIN_EDGE, ".select_edge", &edges)?;
        // The original keeps selected edges that also border unselected faces.
        if shared_edges.contains(&false) {
            let mut cursor = 0;
            for chunk in input.corner_edges.chunks() {
                for (i, [e]) in number_rows::<1>(chunk).enumerate() {
                    if !(start..end).contains(&(cursor + i)) && let Ok(j) = edges.binary_search(&e) {
                        shared_edges[j] = true;
                    }
                }
                cursor += chunk.len() / 4;
            }
        }
        let drop_edges: Vec<_> = edges.iter().zip(shared_edges).filter_map(|(&e, keep)| (!keep).then_some(e)).collect();
        if shared_verts.contains(&false) {
            let mut cursor = 0;
            for chunk in input.edges.chunks() {
                for (i, endpoints) in number_rows::<2>(chunk).enumerate() {
                    if drop_edges.binary_search(&((cursor + i) as i32)).is_err() {
                        for v in endpoints {
                            if let Ok(j) = verts.binary_search(&v) { shared_verts[j] = true; }
                        }
                    }
                }
                cursor += chunk.len() / 8;
            }
        }
        let drop_verts: Vec<_> = verts.iter().zip(shared_verts).filter_map(|(&v, keep)| (!keep).then_some(v)).collect();
        let (uvs, selected_layers) = layers.selected(&verts, &edges, face, start..end)?;
        let selected = MeshGeometry {
            uvs,
            positions: verts.iter().map(|&v| ints::<3, 12>(&input.position, v as usize).map(|p| p.map(|i| f32::from_bits(i as u32)))).collect::<Option<_>>()?,
            edges: edges.iter().map(|&e| ints::<2, 8>(&input.edges, e as usize).map(|ids| ids.map(|v| verts.binary_search(&v).unwrap() as i32))).collect::<Option<_>>()?,
            face_offsets: vec![0, n as i32],
            corner_verts: ring.iter().map(|v| verts.binary_search(v).unwrap() as i32).collect(),
            material_indices: input.material.as_ref().map(|p| row(p, face).map(|r| vec![i32::from_le_bytes(r)])).unwrap_or(Some(Vec::new()))?,
            sharp_face: input.sharp.as_ref().map(|p| row::<1>(p, face).map(|r| vec![r[0] != 0])).unwrap_or(Some(Vec::new()))?,
            ..Default::default()
        };
        let retained = Retained::read(source, &input, layers, face, &drop_verts, &drop_edges)?;
        Some(Self { selected, selected_layers, selected_verts: verts, dropped_verts: drop_verts, retained })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn split_matches_cage_for_explicit_and_face_only_selection() -> Result<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload("Split", &[0., 0., 0., 1., 0., 0., 0., 1., 0.], &[0, 1, 2], &[3], false)?;
        let object = e.find(Kind::Object, "Split")?;
        let input = MeshGeometry {
            positions: vec![[0.,0.,0.],[1.,0.,0.],[2.,0.,0.],[0.,1.,0.],[1.,1.,0.],[2.,1.,0.],[4.,0.,0.],[4.,1.,0.]],
            edges: vec![[6,7],[4,1]],
            face_offsets: vec![0,4,8],
            corner_verts: vec![0,1,4,3,1,2,5,4],
            sharp_face: vec![true,false],
            ..Default::default()
        };
        e.mesh_replace(object, &input)?;
        e.set_i32(object, "mode", 1)?;
        e.mesh_set_select_mode(4)?;
        let plain = e.checkpoint();
        add_test_layers(&mut e, object)?;
        let layered = e.checkpoint();
        for (boundary, layers) in [(true, false), (false, false), (true, true), (false, true)] {
            e.restore(if layers { &layered } else { &plain })?;
            let cage = e.bmesh_read(object)?;
            let mut state = e.mesh_edit_selection(object)?;
            for flags in &mut state.flags { flags.fill(0); }
            state.select_element(&cage, 2, 0, true)?;
            if !boundary {
                state.flags[0].fill(0);
                state.flags[1].fill(0);
            }
            e.mesh_write_edit_selection(object, &state)?;
            let selected = e.checkpoint();

            assert!(e.mesh_separate_face_flat(object)?);
            let part = e.find(Kind::Object, "Split.001")?;
            let fast_pair = [object, part].map(|h| column_bytes(&e, h).unwrap());
            let fast_states = [object, part].map(|h| e.mesh_edit_selection(h).unwrap());
            let fast_meshes = [object, part].map(|h| e.bmesh_read(h).unwrap());
            e.restore(&selected)?;

            let [v, ed, f] = [0, 1, 2].map(|d| state.domain_ids(d).collect::<Vec<_>>());
            let history = state.capture_history(&cage, true);
            let new_object = e.object_copy_linked(object)?;
            let mesh_id = e.mesh_target_read(object)?;
            let data = e.copy_id(mesh_id)?;
            e.set_i32(new_object, "mode", 0)?;
            e.set_ptr(new_object, "data", Some(data))?;
            let part = cage.extract_geometry(&v, &ed, &f);
            let mut new_state = EditSelection::from_mesh(&part);
            new_state.flags.iter_mut().for_each(|flags| flags.fill(1));
            e.mesh_write_edit_geometry(new_object, part, &new_state, false)?;
            let [v, ed, f] = [0, 1, 2].map(|d| state.flags[d].iter().enumerate()
                .filter_map(|(i, &selected)| (selected == 0).then_some(i)).collect::<Vec<_>>());
            let retained = cage.clone().retain_geometry(&v, &ed, &f);
            let mut state = EditSelection::from_mesh(&retained);
            state.remap_captured_history(&retained, history);
            e.mesh_write_edit_geometry(object, retained, &state, false)?;
            for (i, h) in [object, new_object].into_iter().enumerate() {
                assert_eq!(fast_pair[i], column_bytes(&e, h)?);
                assert_eq!(fast_states[i], e.mesh_edit_selection(h)?);
                assert_eq!(fast_meshes[i], e.bmesh_read(h)?);
            }
        }
        Ok(())
    }
}

impl NativeEngine {
    /// Separate a uniquely selected face and its selected boundary into a new object.
    pub fn mesh_separate_face_flat(&mut self, object: Handle) -> Result<bool> {
        let target = self.mesh_target_write(object)?;
        let Some(source) = DenseColumns::open(self, target)? else { return Ok(false); };
        let Some(face) = source.single_face() else { return Ok(false); };
        let Some(input) = FaceInput::load(&source) else { return Ok(false); };
        let Some(layers) = Layers::load(&source) else { return Ok(false); };
        let Some(split) = Split::read(&source, input, &layers, face) else { return Ok(false); };
        let Split { selected, selected_layers: mut extra, selected_verts, dropped_verts, retained } = split;
        let weights = source.has_weights().then(|| self.mesh_weight_rows(target, &selected_verts)).transpose()?;
        // The copy gets only its own weights, so leave the source's blocks behind.
        let weight_blocks = self.mesh_weight_blocks(target)?;
        let preserve = !source.plain();
        let (plan, state) = retained.plan(self, source)?;
        self.transaction(move |e| {
            let basis = e.topology_rewrite_basis();
            let source_proof = plan.topology_proof;
            let copy = e.object_copy_linked(object)?;
            let data = e.copy_id_without(target, &weight_blocks)?;
            e.set_i32(copy, "mode", 0)?;
            e.set_ptr(copy, "data", Some(data))?;
            let flags = [selected.positions.len(), selected.edges.len(), 1];
            extra.extend([".select_vert", ".select_edge", ".select_poly"].into_iter().zip(flags).enumerate()
                .map(|(domain, (name, count))| selected_column(name, domain as i8, count, 0..count)));
            extra.sort_by_key(|a| a.domain);
            let copy_plan = e.build_replace_plan(data, &selected, false, extra, preserve, GeometrySharing::None, EdgeOrder::FaceLoops)?;
            let proof = copy_plan.topology_proof.unwrap();
            e.apply_plan(copy_plan)?;
            if let Some(weights) = &weights { e.set_copied_mesh_weights(data, weights)?; }
            e.mesh_write_history(data, &EditSelection::default())?;
            e.finish_topology_rewrite(basis, data, proof);
            let basis = e.topology_rewrite_basis();
            e.apply_plan(plan)?;
            if !dropped_verts.is_empty() { e.splice_mesh_weights(target, &dropped_verts, &[])?; }
            e.mesh_write_history(target, &state)?;
            if let Some(proof) = source_proof { e.finish_topology_rewrite(basis, target, proof); }
            Ok(true)
        })
    }

    /// Remove a uniquely selected face of a mesh with extra layers, keeping its
    /// vertices and edges.
    pub(in crate::dom::mesh) fn mesh_delete_layered_face(&mut self, target: Handle) -> Result<bool> {
        let Some(source) = DenseColumns::open(self, target)? else { return Ok(false); };
        let Some(face) = source.single_face() else { return Ok(false); };
        let Some(input) = FaceInput::load(&source) else { return Ok(false); };
        let Some(layers) = Layers::load(&source) else { return Ok(false); };
        let Some(retained) = Retained::read(&source, &input, &layers, face, &[], &[]) else { return Ok(false); };
        let (plan, state) = retained.plan(self, source)?;
        self.transaction(|e| {
            e.apply_plan(plan)?;
            if state.active_face.is_some() { e.mesh_write_history(target, &state)?; }
            Ok(true)
        })
    }
}
