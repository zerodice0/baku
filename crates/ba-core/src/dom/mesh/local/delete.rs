use super::*;
use crate::dom::MeshTopologyProof;

fn contiguous(payload: &BlockPayload) -> Option<&[u8]> {
    payload.chunks().next().filter(|chunk| chunk.len() == payload.len())
}

fn word(bytes: [u8; 4]) -> usize {
    u32::from_le_bytes(bytes) as usize
}

fn omit(bytes: &[u8], range: std::ops::Range<usize>) -> ColumnBytes {
    let mut result = Vec::with_capacity(bytes.len() - range.len());
    result.extend_from_slice(&bytes[..range.start]);
    result.extend_from_slice(&bytes[range.end..]);
    result.into()
}

fn plan<'a>(source: DenseColumns<'a>, input: FaceInput, face: usize) -> Option<Result<(RewritePlan, Option<usize>)>> {
    let [vertices, edges, faces, corners] = source.counts;
    let offsets = contiguous(&input.offsets)?.as_chunks::<4>().0;
    let points = contiguous(&input.position)?.as_chunks::<12>().0;
    let vertices_at = contiguous(&input.corners)?.as_chunks::<4>().0;
    let edges_at = contiguous(&input.corner_edges)?.as_chunks::<4>().0;
    let edge_points = contiguous(&input.edges)?.as_chunks::<8>().0;
    if word(offsets[0]) != 0 || word(offsets[faces]) != corners {
        return None;
    }
    // The general rewrite rejects duplicate and degenerate edges. Check the
    // same invariants without constructing a second mesh or an edge hash map.
    let mut heads = vec![u32::MAX; vertices];
    let mut prev = Vec::with_capacity(edges);
    for (i, &edge) in edge_points.iter().enumerate() {
        let [a, b] = bytemuck::cast::<_, [[u8; 4]; 2]>(edge).map(word);
        let (lo, hi) = (a.min(b), a.max(b));
        if lo == hi || hi >= vertices { return None; }
        let mut cursor = heads[lo];
        for _ in 0..16 {
            if cursor == u32::MAX { break; }
            let [c, d] = bytemuck::cast::<_, [[u8; 4]; 2]>(edge_points[cursor as usize]).map(word);
            if hi == c.max(d) { return None; }
            cursor = prev[cursor as usize];
        }
        if cursor != u32::MAX { return None; }
        prev.push(heads[lo]);
        heads[lo] = i as u32;
    }
    let mut bounded = true;
    for &bytes in points.as_flattened().as_chunks::<4>().0 {
        let value = f32::from_le_bytes(bytes);
        if !value.is_finite() { return None; }
        bounded &= crate::blend_bridge::safe_local_position(value);
    }

    let (start, end) = (word(offsets[face]), word(offsets[face + 1]));
    let mut active = usize::try_from(source.mesh.int("act_face")).ok().filter(|&i| i < faces);
    let find_active = active == Some(face);
    let mut signature = Vec::new();
    if find_active {
        active = None;
        for &v in vertices_at.get(start..end)? { signature.push(*points.get(word(v))?); }
        if signature.is_empty() { return None; }
        signature.sort_unstable();
    }
    let mut candidate = Vec::with_capacity(signature.len());
    for (i, pair) in offsets.windows(2).enumerate() {
        let span = word(pair[0])..word(pair[1]);
        let row = vertices_at.get(span.clone())?;
        let links = edges_at.get(span)?;
        if !(3..=8).contains(&row.len()) { return None; }
        for (j, (&v, &edge)) in row.iter().zip(links).enumerate() {
            if word(v) >= vertices || row[..j].contains(&v) { return None; }
            let [a, b] = bytemuck::cast::<_, [[u8; 4]; 2]>(*edge_points.get(word(edge))?);
            let next = row[(j + 1) % row.len()];
            if !((v == a && next == b) || (v == b && next == a)) { return None; }
        }
        if find_active && active.is_none() && i != face && row.len() == signature.len()
            && row.iter().any(|&v| points[word(v)] == signature[0])
        {
            candidate.clear();
            candidate.extend(row.iter().map(|&v| points[word(v)]));
            candidate.sort_unstable();
            if candidate == signature { active = Some(i); }
        }
    }
    let active = active.map(|i| i - usize::from(i > face));
    let rem = end - start;
    let mut out = vec![
        attribute("position", DT_FLOAT3, DOMAIN_POINT, vertices, ColumnBytes::Shared(input.position)),
        attribute(".edge_verts", DT_INT32_2D, DOMAIN_EDGE, edges, ColumnBytes::Shared(input.edges)),
        attribute(".corner_vert", DT_INT32, DOMAIN_CORNER, corners - rem, omit(vertices_at.as_flattened(), start * 4..end * 4)),
        attribute(".corner_edge", DT_INT32, DOMAIN_CORNER, corners - rem, omit(edges_at.as_flattened(), start * 4..end * 4)),
    ];
    if let Some(material) = input.material.as_ref() {
        let bytes = contiguous(material)?;
        let slots = source.mesh.int("totcol").max(1) as usize;
        if bytes.as_chunks::<4>().0.iter().enumerate().any(|(i, &m)| {
            i32::from_le_bytes(m) < 0 || (i != face && word(m) >= slots)
        }) { return None; }
        if faces > 1 {
            out.push(attribute("material_index", DT_INT32, DOMAIN_FACE, faces - 1, omit(bytes, face * 4..(face + 1) * 4)));
        }
    }
    if let Some(sharp) = input.sharp.as_ref() {
        let bytes = contiguous(sharp)?;
        if bytes.iter().any(|&x| x > 1) { return None; }
        if faces > 1 {
            out.push(attribute("sharp_face", DT_BOOL, DOMAIN_FACE, faces - 1, omit(bytes, face..face + 1)));
        }
    }
    let offsets = (faces > 1).then(|| {
        let mut out = Vec::with_capacity(faces * 4);
        out.extend_from_slice(offsets[..=face].as_flattened());
        for &offset in &offsets[face + 2..] {
            out.extend_from_slice(&((word(offset) - rem) as i32).to_le_bytes());
        }
        out.into()
    });
    Some(source.plan(out, [vertices, edges, faces - 1, corners - rem], offsets, bounded)
        .map(|mut plan| {
            if bounded && plan.topology_proof == Some(MeshTopologyProof::Local) {
                plan.topology_proof = Some(MeshTopologyProof::Typed);
            }
            (plan, active)
        }))
}

impl NativeEngine {
    pub(in crate::dom::mesh) fn mesh_delete_selected_face_plan(&self, target: Handle) -> Result<Option<(RewritePlan, Option<usize>)>> {
        // Layered meshes take the column writer that carries every layer.
        let Some(source) = DenseColumns::open(self, target)?.filter(DenseColumns::plain) else { return Ok(None); };
        let Some(face) = source.single_face() else { return Ok(None); };
        let Some(input) = FaceInput::load(&source) else { return Ok(None); };
        plan(source, input, face).transpose()
    }
}
