use super::*;
use crate::bmesh::{Mesh, attrs::{AttrElem, CornerDomainAttr, ROW_TRACE}};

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

fn selection_is_boundary(source: &DenseColumns<'_>, domain: i8, name: &str, boundary: &[i32]) -> Option<bool> {
    Some(source.optional_attr(name, domain, 1)?.is_some_and(|flags| {
        flags.nonzero_bytes().map(|i| i as i32).eq(boundary.iter().copied())
    }))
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
        drop_verts: &[i32], drop_edges: &[i32], preserve_equivalent_active: bool,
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
            active_face = if preserve_equivalent_active {
                let mut signature = Vec::with_capacity(n);
                input.signature(face, &mut signature)?;
                input.find_signature_face(nf, &signature, |i| i == face)?
            } else { None };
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
            if let Some(p) = &input.sharp { attrs.push(attribute("sharp_face", DT_BOOL, DOMAIN_FACE, nf - 1, remove_rows(p.clone(), 1, &[face as i32]))); }
        }
        let (uv, mut extra) = layers.retained(drop_verts, drop_edges, face as i32, start..end);
        if nf > 1 && let Some(p) = &input.material
            && p.nonzero_bytes().any(|byte| byte / 4 != face)
        {
            extra.push(attribute("material_index", DT_INT32, DOMAIN_FACE, nf - 1,
                remove_rows(p.clone(), 4, &[face as i32])));
        }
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
    dropped_edges: Vec<i32>,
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
        if !selection_is_boundary(source, DOMAIN_POINT, ".select_vert", &verts)?
            || !selection_is_boundary(source, DOMAIN_EDGE, ".select_edge", &edges)?
        {
            return None;
        }
        // DEL_FACES tags the whole boundary, then protects edges in other faces.
        let mut shared_edges = vec![false; edges.len()];
        let mut remaining = edges.len();
        let mut cursor = 0;
        'corners: for chunk in input.corner_edges.chunks() {
            for (i, [e]) in number_rows::<1>(chunk).enumerate() {
                if !(start..end).contains(&(cursor + i)) && let Ok(j) = edges.binary_search(&e) {
                    if !std::mem::replace(&mut shared_edges[j], true) {
                        remaining -= 1;
                        if remaining == 0 { break 'corners; }
                    }
                }
            }
            cursor += chunk.len() / 4;
        }
        let drop_edges: Vec<_> = edges.iter().zip(shared_edges).filter_map(|(&e, keep)| (!keep).then_some(e)).collect();
        let mut shared_verts = vec![drop_edges.is_empty(); verts.len()];
        if !drop_edges.is_empty() {
            let mut remaining = verts.len();
            let mut cursor = 0;
            'endpoints: for chunk in input.edges.chunks() {
                for (i, endpoints) in number_rows::<2>(chunk).enumerate() {
                    if drop_edges.binary_search(&((cursor + i) as i32)).is_err() {
                        for v in endpoints {
                            if let Ok(j) = verts.binary_search(&v)
                                && !std::mem::replace(&mut shared_verts[j], true)
                            {
                                remaining -= 1;
                                if remaining == 0 { break 'endpoints; }
                            }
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
            material_indices: input.material.as_ref().map(|p| row(p, face).map(|r| {
                let material = i32::from_le_bytes(r);
                if material == 0 { Vec::new() } else { vec![material] }
            })).unwrap_or(Some(Vec::new()))?,
            sharp_face: input.sharp.as_ref().map(|p| row::<1>(p, face).map(|r| vec![r[0] != 0])).unwrap_or(Some(Vec::new()))?,
            ..Default::default()
        };
        let retained = Retained::read(source, &input, layers, face, &drop_verts, &drop_edges, false)?;
        Some(Self { selected, selected_layers, selected_verts: verts, dropped_verts: drop_verts,
            dropped_edges: drop_edges, retained })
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

            assert!(e.mesh_separate_selected(object)?);
            let part = e.find(Kind::Object, "Split.001")?;
            let fast_pair = [object, part].map(|h| column_bytes(&e, h).unwrap());
            let fast_states = [object, part].map(|h| e.mesh_edit_selection(h).unwrap());
            let fast_meshes = [object, part].map(|h| e.bmesh_read(h).unwrap());
            e.restore(&selected)?;

            let (part, retained, state) = split_selected(cage, &state).unwrap();
            // DEL_FACES removes the selected face's unshared boundary even if
            // only the face flag is set. Neither output keeps the selection.
            assert_eq!(retained.positions.len(), 6);
            assert_eq!(retained.edges.len(), 5);
            assert_eq!(part.positions.len(), 4);
            assert_eq!(part.edges.len(), 4);
            assert_eq!(state.active_face, None);
            let mesh_id = e.mesh_target_read(object)?;
            let new_object = e.write_selected_part(object, mesh_id, part)?;
            e.mesh_write_edit_geometry(object, retained, &state, false)?;
            e.mesh_prune_separate_material(object)?;
            e.mesh_prune_separate_material(new_object)?;
            for (i, h) in [object, new_object].into_iter().enumerate() {
                assert_eq!(fast_pair[i], column_bytes(&e, h)?);
                assert_eq!(fast_states[i], e.mesh_edit_selection(h)?);
                assert_eq!(fast_meshes[i], e.bmesh_read(h)?);
            }
        }
        Ok(())
    }

    #[test]
    fn separate_keeps_live_shared_boundary_when_tail_face_moves() -> Result<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload("Split", &[0.,0.,0., 1.,0.,0., 0.,1.,0., 1.,1.,0.], &[0,1,2, 1,3,2], &[3,3], false)?;
        let object = e.find(Kind::Object, "Split")?;
        e.set_i32(object, "mode", 1)?;
        e.mesh_set_select_mode(4)?;
        let mesh = e.bmesh_read(object)?;
        let shared = mesh.edges.iter().position(|edge| edge.contains(&1) && edge.contains(&2)).unwrap();
        let mut selection = e.mesh_edit_selection(object)?;
        selection.flags.iter_mut().for_each(|rows| rows.fill(0));
        selection.select_element(&mesh, 2, 1, true)?;
        e.mesh_write_edit_selection(object, &selection)?;
        assert_eq!(e.mesh_ring_faces(object, shared)?, Some(vec![0, 1]));
        assert!(e.mesh_separate_selected(object)?);
        assert!(e.mesh_has_live_edit(object));
        let part = e.find(Kind::Object, "Split.001")?;
        assert_eq!(e.bmesh_read(part)?.faces[0].corners.len(), 3);
        assert_eq!(e.bmesh_read(object)?.positions.len(), 3);
        assert_eq!(e.mesh_ring_faces(object, shared)?, Some(vec![0]));
        assert_eq!(e.mesh_edit_selection(object)?.active_face, None);
        Ok(())
    }
}

/// Duplicate tagged elements and delete their originals with DEL_FACES.
fn split_selected(mut mesh: Mesh, selection: &EditSelection) -> Option<(Mesh, Mesh, EditSelection)> {
    let [mut v, mut e, f] = selection.flags.each_ref()
        .map(|flags| flags.iter().enumerate().filter_map(|(i, &on)| (on != 0).then_some(i)).collect::<Vec<_>>());
    if v.is_empty() && e.is_empty() && f.is_empty() { return None; }
    let edge_key = |a: usize,b: usize| [a.min(b),a.max(b)];
    const COPIED: u8 = 1;
    const TAGGED: u8 = 2;
    let mut verts: Vec<u8> = selection.flags[0].iter().map(|&on| if on != 0 { COPIED|TAGGED } else { 0 }).collect();
    let mut edge_keys: rustc_hash::FxHashSet<_> = e.iter().map(|&i| {
        let [a,b] = mesh.edges[i];
        edge_key(a,b)
    }).collect();
    for &i in &e {
        for vertex in mesh.edges[i] {
            if verts[vertex] & COPIED == 0 { v.push(vertex); }
            verts[vertex] |= COPIED;
        }
    }
    let mut lookup = None;
    for &i in &f {
        for corner in &mesh.faces[i].corners {
            if verts[corner.vertex] & COPIED == 0 { v.push(corner.vertex); }
            verts[corner.vertex] |= COPIED|TAGGED;
        }
        for (a,b) in mesh.faces[i].pairs() {
            let key = edge_key(a.vertex,b.vertex);
            if edge_keys.insert(key) {
                let rows = lookup.get_or_insert_with(|| mesh.edges.iter().enumerate()
                    .map(|(i, &[a,b])| (edge_key(a,b),i)).collect::<rustc_hash::FxHashMap<_,_>>());
                if let Some(&row) = rows.get(&key) { e.push(row); }
            }
        }
    }
    let mut part = mesh.extract_geometry_ordered(&v, &e, &f);
    part.attrs.point_attrs.retain(|a| a.name != ROW_TRACE);
    part.attrs.edge_attrs.retain(|a| a.name != ROW_TRACE);
    part.attrs.face_attrs.retain(|a| a.name != ROW_TRACE);
    let keep_verts: Vec<_> = verts.iter().enumerate().filter_map(|(i, &mark)| (mark & TAGGED == 0).then_some(i)).collect();
    let keep_edges: Vec<_> = mesh.edges.iter().enumerate()
        .filter_map(|(i, &[a,b])| (!edge_keys.contains(&edge_key(a,b))).then_some(i))
        .collect();
    let keep_faces: Vec<_> = selection.flags[2].iter().enumerate()
        .filter_map(|(i, &on)| (on == 0).then_some(i)).collect();
    selection.attach_domains(&mut mesh, 0);
    let retained = mesh.retain_geometry(&keep_verts, &keep_edges, &keep_faces);
    let mut state = EditSelection::from_mesh(&retained);
    state.active_face = selection.active_face.and_then(|i| keep_faces.binary_search(&i).ok());
    Some((part, retained, state))
}

impl NativeEngine {
    /// Separate the current edit selection, using the live neighborhood when available.
    pub fn mesh_separate_selected(&mut self, object: Handle) -> Result<bool> {
        let data = self.mesh_target_write(object)?;
        let record = self.value(data)?;
        let attributes = require_modern_mesh(self.document(), record).ok()
            .map(|schema| inspect_attrs(record, &schema)).transpose()?;
        if attributes.as_ref().is_some_and(|attrs| !attrs.attrs.iter().any(|a|
            matches!(a.name.as_str(), ".select_vert" | ".select_edge" | ".select_poly")
                && a.data_type == DT_BOOL))
        {
            return Ok(false);
        }
        let packed_normals = attributes.is_some_and(|attrs| attrs.attrs.iter().any(|a|
            a.name == "custom_normal" && a.data_type == DT_INT16_2D));
        if !packed_normals {
            let warm = self.mesh_has_live_edit(object);
            if !warm && self.mesh_separate_face_flat(object)? {
                return Ok(true);
            }
            if let Some(mut patch) = self.mesh_patch(object, [&[], &[], &[]])? {
                let (mesh, selection) = patch.take_input();
                if let Some((part, retained, state)) = split_selected(mesh, &selection) {
                    let done = self.transaction(|e| {
                        if !e.mesh_patch_apply(patch, retained, state)? { return Ok(false); }
                        let revision = e.mesh_revision(data.old());
                        let copy = e.write_selected_part(object, data, part)?;
                        e.carry_live_mesh(data.old(), revision, true);
                        e.mesh_prune_separate_material(data)?;
                        e.mesh_prune_separate_material(copy)?;
                        Ok(true)
                    })?;
                    if done { return Ok(true); }
                } else {
                    self.mesh_patch_release(patch);
                    return Ok(false);
                }
            }
            if warm && self.mesh_separate_face_flat(object)? {
                return Ok(true);
            }
        }
        let mut mesh = self.bmesh_read(object)?;
        Self::mesh_separate_normals_to_vectors(&mut mesh)?;
        let selection = self.mesh_edit_selection(object)?;
        let Some((mut part, mut retained, state)) = split_selected(mesh, &selection) else { return Ok(false) };
        Self::mesh_separate_normals_from_vectors(&mut part)?;
        Self::mesh_separate_normals_from_vectors(&mut retained)?;
        self.transaction(|e| {
            let copy = e.write_selected_part(object, data, part)?;
            e.mesh_write_edit_geometry(object, retained, &state, false)?;
            e.mesh_prune_separate_material(data)?;
            e.mesh_prune_separate_material(copy)?;
            Ok(true)
        })
    }

    fn write_selected_part(&mut self, source: Handle, data: Handle, part: Mesh) -> Result<Handle> {
        let state = EditSelection::from_mesh(&part);
        self.mesh_write_separated_part(source, data, part, &state)
    }

    pub fn mesh_separate_normals_to_vectors(mesh: &mut Mesh) -> Result<Option<CornerDomainAttr>> {
        mesh.normals_to_vectors().map_err(ShimError::invalid)
    }

    pub fn mesh_loose_keep_packed_normals(mesh:&mut Mesh, packed:Option<CornerDomainAttr>) {
        mesh.normals_restore_packed(packed);
    }

    pub fn mesh_separate_normals_from_vectors(mesh: &mut Mesh) -> Result<()> {
        mesh.normals_from_vectors(false).map_err(ShimError::invalid)
    }

    /// BMesh does not write a face material layer for meshes using only slot zero.
    pub fn mesh_prune_separate_material(&mut self, object: Handle) -> Result<()> {
        let target = self.mesh_target_write(object)?;
        let record = self.value(target)?;
        let Ok(schema) = require_modern_mesh(self.document(), record) else { return Ok(()) };
        let inspect = inspect_attrs(record, &schema)?;
        let Some(a) = inspect.attrs.iter().find(|a| a.name == "material_index" && a.data_type == DT_INT32
            && a.domain == DOMAIN_FACE) else { return Ok(()) };
        let Some(payload) = self.document().shared_local_payload(target.old(), a.values_ptr) else { return Ok(()) };
        if payload.nonzero_bytes().next().is_none() {
            let revision = self.mesh_revision(target.old());
            let basis = self.topology_rewrite_basis();
            self.mesh_attribute_remove(target, "material_index")?;
            self.finish_topology_rewrite(basis, target, crate::dom::MeshTopologyProof::Local);
            self.carry_live_mesh(target.old(), revision, true);
        }
        Ok(())
    }

    /// Separate a uniquely selected face and its boundary into a new object.
    fn mesh_separate_face_flat(&mut self, object: Handle) -> Result<bool> {
        let target = self.mesh_target_write(object)?;
        let Some(source) = DenseColumns::open(self, target)? else { return Ok(false); };
        let Some(face) = source.single_face() else { return Ok(false); };
        let Some(input) = FaceInput::load(&source) else { return Ok(false); };
        let Some(layers) = Layers::load(&source) else { return Ok(false); };
        let Some(split) = Split::read(&source, input, &layers, face) else { return Ok(false); };
        let Split { mut selected, selected_layers: mut extra, selected_verts, dropped_verts, dropped_edges, retained } = split;
        if let Some(material) = selected.material_indices.pop() {
            extra.push(attribute("material_index", DT_INT32, DOMAIN_FACE, 1, material.to_le_bytes().to_vec().into()));
        }
        let weights = source.has_weights().then(|| self.mesh_weight_rows(target, &selected_verts)).transpose()?;
        // The copy gets only its own weights, so leave the source's blocks behind.
        let weight_blocks = self.mesh_weight_blocks(target)?;
        let preserve = !source.plain();
        let counts = source.counts;
        let revision = self.mesh_revision(target.old());
        let (plan, state) = retained.plan(self, source)?;
        self.transaction(move |e| {
            let basis = e.topology_rewrite_basis();
            let source_proof = plan.topology_proof;
            let copy = e.object_copy_linked(object)?;
            let data = e.copy_id_without(target, &weight_blocks)?;
            e.set_i32(copy, "mode", 0)?;
            e.set_ptr(copy, "data", Some(data))?;
            let copy_plan = e.build_replace_plan(data, &selected, false, extra, preserve, GeometrySharing::None, EdgeOrder::FaceLoops)?;
            let proof = copy_plan.topology_proof.unwrap();
            e.apply_plan(copy_plan)?;
            if let Some(weights) = &weights { e.set_copied_mesh_weights(data, weights)?; }
            e.mesh_write_history(data, &EditSelection::default())?;
            e.mesh_finish_edit_uv_selection(copy)?;
            e.set_object_selected(copy, true)?;
            e.finish_topology_rewrite(basis, data, proof);
            let basis = e.topology_rewrite_basis();
            e.apply_plan(plan)?;
            if !dropped_verts.is_empty() { e.splice_mesh_weights(target, &dropped_verts, &[], &[])?; }
            e.mesh_write_history(target, &state)?;
            if let Some(proof) = source_proof { e.finish_topology_rewrite(basis, target, proof); }
            e.mesh_live_remove_rows(target, revision, counts, [&dropped_verts, &dropped_edges, &[face as i32]]);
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
        let Some(retained) = Retained::read(&source, &input, &layers, face, &[], &[], true) else { return Ok(false); };
        let (plan, state) = retained.plan(self, source)?;
        self.transaction(|e| {
            e.apply_plan(plan)?;
            if state.active_face.is_some() { e.mesh_write_history(target, &state)?; }
            Ok(true)
        })
    }
}
