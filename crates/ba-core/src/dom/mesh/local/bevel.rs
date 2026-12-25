use super::*;
use crate::bmesh::attrs::{AttrElem, DomainAttr};
use rustc_hash::FxHashSet;

// Bound the local incidence and keep high-valence edits on the full kernel.
const MAX_SELECTION: usize = 8;
const MAX_NEIGHBORHOOD: usize = 512;

fn scan_selection(source: &DenseColumns<'_>) -> Option<[Vec<usize>; 3]> {
    let mut rows = <[Vec<usize>; 3]>::default();
    for (domain, name) in [".select_vert", ".select_edge", ".select_poly"].into_iter().enumerate() {
        if let Some(flags) = source.optional_attr(name, domain as i8, 1)? {
            for (i, &flag) in flags.chunks().flatten().enumerate() {
                if flag != 0 {
                    if rows[domain].len() == 2 * MAX_SELECTION { return None; }
                    rows[domain].push(i);
                }
            }
        }
    }
    Some(rows)
}

struct PatchFace {
    index: usize,
    start: usize,
    end: usize,
    verts: Vec<i32>,
    material: u32,
    smooth: bool,
}

struct Patch {
    faces: Vec<PatchFace>,
    original_vertices: Vec<i32>,
    original_edges: Vec<(i32, [i32; 2])>,
    touched: Vec<i32>,
    polygon_edges: FxHashSet<[i32; 2]>,
    output: Mesh,
}

impl Patch {
    fn read(input: &FaceInput, counts: [usize; 4], flags: &[Vec<usize>; 3], op: &mut Json) -> Option<Self> {
        let [nv, ne, nf, nc] = counts;
        let vertex = op["affect"] == "VERTICES";
        let domain = usize::from(!vertex);
        let selected = &flags[domain];
        if selected.is_empty() || selected.len() > MAX_SELECTION || flags[0].is_empty() { return None; }
        let mut touched = if vertex {
            selected.iter().map(|&i| i as i32).collect::<Vec<_>>()
        } else {
            let mut out = Vec::with_capacity(selected.len() * 2);
            for &e in selected { out.extend(ints::<2, 8>(&input.edges, e)?); }
            out
        };
        touched.sort_unstable();
        touched.dedup();
        if touched.last().is_some_and(|&v| v as usize >= nv) { return None; }

        let mut faces = Vec::new();
        let mut original_vertices = touched.clone();
        let mut edge_ids = Vec::new();
        let mut polygon_edges = FxHashSet::default();
        let mut start = 0;
        let mut next_face = 0;
        for chunk in input.corners.chunks() {
            for (i, [v]) in number_rows::<1>(chunk).enumerate() {
                let corner = start + i;
                if corner < next_face || touched.binary_search(&v).is_err() { continue; }
                let index = input.face_at(nf, corner)?;
                let a = i32::from_le_bytes(row(&input.offsets, index)?) as usize;
                let b = i32::from_le_bytes(row(&input.offsets, index + 1)?) as usize;
                if b > nc || b < a + 3 || b - a > MAX_NEIGHBORHOOD || faces.len() == MAX_NEIGHBORHOOD { return None; }
                next_face = b;
                let mut verts = Vec::with_capacity(b - a);
                for loop_id in a..b {
                    let v = i32::from_le_bytes(row(&input.corners, loop_id)?);
                    let e = i32::from_le_bytes(row(&input.corner_edges, loop_id)?);
                    if v as usize >= nv || e as usize >= ne { return None; }
                    verts.push(v);
                    edge_ids.push(e);
                }
                polygon_edges.extend(verts.iter().zip(verts.iter().cycle().skip(1)).map(|(&a, &b)| pair(a, b)));
                original_vertices.extend_from_slice(&verts);
                let material = input.material.as_ref().map_or(Some(0), |p| row(p, index).map(i32::from_le_bytes))?;
                let smooth = input.sharp.as_ref().map_or(Some(true), |p| row::<1>(p, index).map(|r| r[0] == 0))?;
                faces.push(PatchFace { index, start: a, end: b, verts, material: u32::try_from(material).ok()?, smooth });
            }
            start += chunk.len() / 4;
        }
        if faces.is_empty() { return None; }
        // Include loose edges so that a beveled vertex supporting a loose
        // segment is not compacted away.
        let mut start = 0;
        for chunk in input.edges.chunks() {
            for (i, endpoints) in number_rows::<2>(chunk).enumerate() {
                if endpoints.iter().any(|v| touched.binary_search(v).is_ok()) {
                    edge_ids.push((start + i) as i32);
                    if edge_ids.len() > 4 * MAX_NEIGHBORHOOD { return None; }
                }
            }
            start += chunk.len() / 8;
        }
        edge_ids.sort_unstable();
        edge_ids.dedup();
        if edge_ids.len() > MAX_NEIGHBORHOOD { return None; }
        let original_edges: Vec<_> = edge_ids.iter().map(|&i| ints::<2, 8>(&input.edges, i as usize).map(|p| (i, p)))
            .collect::<Option<_>>()?;
        original_vertices.extend(original_edges.iter().flat_map(|&(_, e)| e));
        original_vertices.sort_unstable();
        original_vertices.dedup();
        let local = |v: i32| original_vertices.binary_search(&v).unwrap();
        let positions: Vec<_> = original_vertices.iter().map(|&i| {
            ints::<3, 12>(&input.position, i as usize).map(|p| Vec3::from_array(p.map(|n| f32::from_bits(n as u32))))
        }).collect::<Option<_>>()?;
        let edges = original_edges.iter().map(|&(_, e)| e.map(local)).collect();
        let output_faces = faces.iter().map(|f| Face {
            corners: f.verts.iter().map(|&i| Corner { vertex: local(i), uv: Vec2::ZERO }).collect(),
            material: f.material,
            smooth: f.smooth,
        }).collect();
        let mut output = Mesh { positions, edges, faces: output_faces, ..Default::default() };
        let point_flags = original_vertices.iter().map(|&i| AttrElem::Bool(flags[0].binary_search(&(i as usize)).is_ok())).collect();
        output.attrs.point_attrs.push(DomainAttr { name: ".select_vert".into(), data_type: DT_BOOL, values: point_flags });
        let selection: Vec<_> = selected.iter().map(|&id| {
            let id = id as i32;
            if vertex { Some(local(id)) } else { edge_ids.binary_search(&id).ok() }
        }).collect::<Option<_>>()?;
        op["selection"] = if vertex { json!({"verts": selection}) } else { json!({"edges": selection}) };
        Some(Self { faces, original_vertices, original_edges, touched, polygon_edges, output })
    }

    fn finish(self, source: DenseColumns<'_>, input: FaceInput) -> Result<Option<(RewritePlan, EditSelection)>> {
        let [nv, ne, nf, nc] = source.counts;
        let old_vertex_count = self.original_vertices.len();
        let global = |i: usize| self.original_vertices.get(i).copied().unwrap_or_else(|| (nv + i - old_vertex_count) as i32);
        if self.output.positions.len() == old_vertex_count || self.output.faces.len() < self.faces.len() { return Ok(None); }
        let mut lookup: FxHashMap<_, _> = self.original_edges.iter().map(|&(i, [a, b])| (pair(a, b), i)).collect();
        let mut added_edges = Vec::new();
        let mut used = FxHashSet::default();
        for f in &self.output.faces {
            for (a, b) in f.pairs() {
                let [a, b] = [global(a.vertex), global(b.vertex)];
                let edge = pair(a, b);
                used.insert(edge);
                lookup.entry(edge).or_insert_with(|| {
                    let id = (ne + added_edges.len()) as i32;
                    added_edges.push([a, b]);
                    id
                });
            }
        }
        let mut removed_edges = Vec::new();
        let mut kept_vertices: FxHashSet<_> = self.touched.iter().copied()
            .filter(|v| !self.original_edges.iter().any(|(_, e)| e.contains(v))).collect();
        for &(i, [a,b]) in &self.original_edges {
            let edge = pair(a,b);
            if self.polygon_edges.contains(&edge) && !used.contains(&edge) {
                if !edge.iter().any(|v| self.touched.binary_search(v).is_ok()) { return Ok(None); }
                removed_edges.push(i);
            } else {
                kept_vertices.extend([a,b]);
            }
        }
        for &edge in &added_edges { kept_vertices.extend(edge); }
        let removed_verts: Vec<_> = self.touched.iter().copied().filter(|v| !kept_vertices.contains(v)).collect();
        // The selected rows after bevel use only new vertices. A previous
        // selection can survive only if its coordinates match one of them.
        let before = |i| ints::<3, 12>(&input.position, i).map(|row| row.map(|x| x as u32));
        let after = |i: usize| self.output.positions[i].to_array().map(f32::to_bits);
        let historical = source.mesh.array("mselect").take(source.mesh.int("totselect").max(0) as usize);
        for m in historical {
            let Ok(i) = usize::try_from(m.int("index")) else { continue; };
            let coincident = match m.int("type") {
                0 => before(i).is_some_and(|p| (old_vertex_count..self.output.positions.len()).any(|j| after(j) == p)),
                1 => ints::<2, 8>(&input.edges, i).is_some_and(|[a,b]| {
                    let (Some(a), Some(b)) = (before(a as usize), before(b as usize)) else { return false; };
                    self.output.faces.iter().flat_map(Face::pairs).any(|(u,v)| {
                        u.vertex >= old_vertex_count && v.vertex >= old_vertex_count
                            && pair(after(u.vertex), after(v.vertex)) == pair(a,b)
                    })
                }),
                2 => self.faces.binary_search_by_key(&i, |f| f.index).is_ok(),
                _ => false,
            };
            if coincident { return Ok(None); }
        }
        let mut active = usize::try_from(source.mesh.int("act_face")).ok().filter(|&i| i < nf);
        let patch_face = |i| self.faces.binary_search_by_key(&i, |f| f.index);
        if let Some(index) = active && let Ok(patch_index) = patch_face(index) {
            let mut original = Vec::new();
            if input.signature(index, &mut original).is_none() { return Ok(None); }
            let mut candidate = Vec::with_capacity(original.len());
            let mut same_face = |f: &Face| {
                if f.corners.len() != original.len() { return false; }
                candidate.clear();
                candidate.extend(f.corners.iter().map(|c| after(c.vertex)));
                candidate.sort_unstable();
                candidate == original
            };
            if !same_face(&self.output.faces[patch_index]) {
                let Some(unchanged) = input.find_signature_face(nf, &original, |i| patch_face(i).is_ok()) else { return Ok(None); };
                let changed = self.output.faces.iter().position(same_face).map(|i| {
                    self.faces.get(i).map_or_else(|| nf + i - self.faces.len(), |f| f.index)
                });
                active = unchanged.into_iter().chain(changed).min();
            }
        }
        let new_v = nv + self.output.positions.len() - old_vertex_count - removed_verts.len();
        let new_e = ne + added_edges.len() - removed_edges.len();
        let new_f = nf + self.output.faces.len() - self.faces.len();
        let new_c = nc - self.faces.iter().map(|f| f.end - f.start).sum::<usize>()
            + self.output.faces.iter().map(|f| f.corners.len()).sum::<usize>();
        if new_v > LIMIT || new_e > 3 * LIMIT || new_f > LIMIT || new_c > i32::MAX as usize { return Ok(None); }

        let mut position = Vec::with_capacity(new_v * 12);
        let mut start = 0;
        for end in removed_verts.iter().map(|&v| v as usize * 12).chain([input.position.len()]) {
            for span in input.position.slice(start..end).unwrap().chunks() { position.extend_from_slice(span); }
            start = end + 12;
        }
        for p in &self.output.positions[old_vertex_count..] {
            for f in p.to_array() { position.extend_from_slice(&f.to_le_bytes()); }
        }
        let mut edges = Vec::with_capacity(new_e * 8);
        let mut skipped = removed_edges.iter().copied().peekable();
        let mut start = 0;
        for span in input.edges.chunks() {
            for (i, endpoints) in number_rows::<2>(span).enumerate() {
                if skipped.peek() == Some(&((start + i) as i32)) { skipped.next(); continue; }
                for v in endpoints { edges.extend_from_slice(&compact(v, &removed_verts).to_le_bytes()); }
            }
            start += span.len() / 8;
        }
        for edge in added_edges {
            for v in edge { edges.extend_from_slice(&compact(v, &removed_verts).to_le_bytes()); }
        }
        let mut corner_verts = Vec::with_capacity(new_c * 4);
        let mut corner_edges = Vec::with_capacity(new_c * 4);
        let mut offsets = Vec::with_capacity((new_f + 1) * 4);
        let mut face_start = 0;
        let mut loop_start = 0;
        let mut delta = 0;
        let mut face_rows = Vec::with_capacity(self.output.faces.len());
        let mut selected_verts = FxHashSet::default();
        let mut selected_edges = FxHashSet::default();
        let mut selected_faces = Vec::new();
        let remap_span = |p: &BlockPayload, start, end, removed: &[i32], out: &mut Vec<u8>| {
            for span in p.slice(start..end).unwrap().chunks() {
                if removed.is_empty() { out.extend_from_slice(span); } else {
                    for [v] in number_rows::<1>(span) { out.extend_from_slice(&compact(v, removed).to_le_bytes()); }
                }
            }
        };
        let mut emit_face = |index, f: &Face, corner_verts: &mut Vec<u8>, corner_edges: &mut Vec<u8>| {
            if f.corners.iter().all(|c| c.vertex >= old_vertex_count) { selected_faces.push(index); }
            for (a,b) in f.pairs() {
                let [p,q] = [global(a.vertex), global(b.vertex)];
                let v = compact(p, &removed_verts);
                let e = compact(lookup[&pair(p,q)], &removed_edges);
                corner_verts.extend_from_slice(&v.to_le_bytes());
                corner_edges.extend_from_slice(&e.to_le_bytes());
                if a.vertex >= old_vertex_count { selected_verts.insert(v as usize); }
                if a.vertex >= old_vertex_count && b.vertex >= old_vertex_count { selected_edges.insert(e as usize); }
            }
            face_rows.push((index, f.material as i32, !f.smooth));
        };
        let empty = PatchFace { index: nf, start: nc, end: nc, verts: Vec::new(), material: 0, smooth: true };
        for (patch, replacement) in self.faces.iter().chain([&empty]).zip(self.output.faces.iter().map(Some).take(self.faces.len()).chain([None])) {
            remap_span(&input.corners, loop_start * 4, patch.start * 4, &removed_verts, &mut corner_verts);
            remap_span(&input.corner_edges, loop_start * 4, patch.start * 4, &removed_edges, &mut corner_edges);
            for span in input.offsets.slice(face_start * 4..(patch.index + 1) * 4).unwrap().chunks() {
                if delta == 0 { offsets.extend_from_slice(span); } else {
                    for [offset] in number_rows::<1>(span) { offsets.extend_from_slice(&(offset + delta).to_le_bytes()); }
                }
            }
            if let Some(f) = replacement {
                emit_face(patch.index, f, &mut corner_verts, &mut corner_edges);
                delta += f.corners.len() as i32 - (patch.end - patch.start) as i32;
            }
            face_start = patch.index + 1;
            loop_start = patch.end;
        }
        for (i, f) in self.output.faces[self.faces.len()..].iter().enumerate() {
            emit_face(nf + i, f, &mut corner_verts, &mut corner_edges);
            offsets.extend_from_slice(&((corner_verts.len() / 4) as i32).to_le_bytes());
        }
        let mut attrs = vec![
            attribute("position", DT_FLOAT3, DOMAIN_POINT, new_v, position.into()),
            attribute(".edge_verts", DT_INT32_2D, DOMAIN_EDGE, new_e, edges.into()),
            attribute(".corner_vert", DT_INT32, DOMAIN_CORNER, new_c, corner_verts.into()),
            attribute(".corner_edge", DT_INT32, DOMAIN_CORNER, new_c, corner_edges.into()),
        ];
        let mut append_face_rows = |payload: BlockPayload, name: &str, kind, width: usize| {
            let mut bytes = Vec::with_capacity((new_f * width).next_multiple_of(4));
            for span in payload.chunks() { bytes.extend_from_slice(span); }
            bytes.resize(new_f * width, 0);
            for &(index, mat, sharp) in &face_rows {
                if width == 1 { bytes[index] = u8::from(sharp); }
                else { bytes[index*4..index*4+4].copy_from_slice(&mat.to_le_bytes()); }
            }
            attrs.push(attribute(name, kind, DOMAIN_FACE, new_f, bytes.into()));
        };
        if let Some(payload) = input.material { append_face_rows(payload, "material_index", DT_INT32, 4usize); }
        if let Some(payload) = input.sharp { append_face_rows(payload, "sharp_face", DT_BOOL, 1usize); }
        if !selected_verts.is_empty() { attrs.push(selected_column(".select_vert", DOMAIN_POINT, new_v, selected_verts)); }
        if !selected_edges.is_empty() { attrs.push(selected_column(".select_edge", DOMAIN_EDGE, new_e, selected_edges)); }
        if !selected_faces.is_empty() { attrs.push(selected_column(".select_poly", DOMAIN_FACE, new_f, selected_faces)); }
        let state = EditSelection { active_face: active, ..Default::default() };
        let bounded_rows = self.output.positions[old_vertex_count..].iter().all(|p| p.to_array()
            .into_iter().all(crate::blend_bridge::safe_local_position));
        Ok(Some((source.plan(attrs, [new_v, new_e, new_f, new_c], Some(offsets.into()), bounded_rows)?, state)))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sparse_bevel_matches_full_cage_on_boundary_and_manifold_edges() -> Result<()> {
        let mut e = NativeEngine::new()?;
        e.mesh_upload("Bevel", &[0., 0., 0., 1., 0., 0., 0., 1., 0.], &[0, 1, 2], &[3], false)?;
        let object = e.find(Kind::Object, "Bevel")?;
        let geometry = MeshGeometry {
            positions: vec![[0.,0.,0.],[1.,0.,0.],[2.,0.,0.],[0.,1.,0.],[1.,1.,0.],[2.,1.,0.],[4.,0.,0.],[5.,0.,0.],[4.,1.,0.]],
            edges: vec![[4,1]],
            face_offsets: vec![0,4,8,11],
            corner_verts: vec![0,1,4,3,1,2,5,4,6,7,8],
            sharp_face: vec![true,false,true],
            ..Default::default()
        };
        e.mesh_replace(object, &geometry)?;
        e.set_i32(object, "mode", 1)?;
        e.mesh_set_select_mode(2)?;
        let cage = e.bmesh_read(object)?;
        let original = e.checkpoint();
        let boundary = cage.edges.iter().position(|&[a,b]| pair(a,b) == [0,1]).unwrap();
        for (vertex, index, seg) in [(false, 0, 1), (false, boundary, 2), (true, 1, 3)] {
            e.restore(&original)?;
            let mut state = e.mesh_edit_selection(object)?;
            for flags in &mut state.flags { flags.fill(0); }
            state.select_element(&cage, usize::from(!vertex), index, true)?;
            state.active_face = Some(if seg == 1 { 0 } else { 2 });
            e.mesh_write_edit_selection(object, &state)?;
            let selected = e.checkpoint();
            let op = json!({"op":"bevel","offset":0.05,"segments":seg,
                "affect":if vertex {"VERTICES"} else {"EDGES"},
                "selection": if vertex {json!({"verts":[index]})} else {json!({"edges":[index]})}});
            assert!(e.mesh_bevel_patch_flat(object, |_, _| Ok(Some(op.clone())))?, "{op}");
            let fast = column_bytes(&e, object)?;
            let fast_state = e.mesh_edit_selection(object)?;
            e.restore(&selected)?;
            let mut full = cage.clone();
            state.attach(&mut full);
            let history = state.capture_history(&full, true);
            let full = full.apply_owned(&[op.clone()]).unwrap();
            let mut selection = EditSelection::from_mesh(&full);
            selection.reconcile(&full, 1);
            selection.remap_captured_history(&full, history);
            e.mesh_write_edit_geometry(object, full, &selection, false)?;
            assert_eq!(fast, column_bytes(&e, object)?, "{op}");
            assert_eq!(fast_state, e.mesh_edit_selection(object)?, "{op}");
        }
        Ok(())
    }
}

impl NativeEngine {
    /// Bevel selected elements whose complete one-ring fits in a small patch.
    pub fn mesh_bevel_patch_flat(
        &mut self, object: Handle, kernel: impl FnOnce(&Self, [Vec<usize>; 3]) -> Result<Option<Json>>,
    ) -> Result<bool> {
        let target = self.mesh_target_write(object)?;
        let Some(source) = DenseColumns::open(self, target)?.filter(DenseColumns::plain) else { return Ok(false); };
        let Some(flags) = scan_selection(&source) else { return Ok(false); };
        let Some(mut op) = kernel(self, flags.clone())? else { return Ok(false); };
        if op["offset"].as_f64().is_none_or(|n| n <= 0.0) { return Ok(false); }
        let Some(input) = FaceInput::load(&source) else { return Ok(false); };
        let Some(mut patch) = Patch::read(&input, source.counts, &flags, &mut op) else { return Ok(false); };
        if patch.output.bevel_patch(&op).is_err() || patch.output.validate().is_err() { return Ok(false); }
        let Some((plan, state)) = patch.finish(source, input)? else { return Ok(false); };
        self.transaction(|e| {
            e.apply_plan(plan)?;
            e.mesh_write_history(target, &state)?;
            Ok(true)
        })
    }
}
