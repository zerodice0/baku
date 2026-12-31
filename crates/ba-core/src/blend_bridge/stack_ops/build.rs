use super::{Remap, original_cage};
use crate::blend_bridge::eval::{charge, nodes_mesh};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{AttributeLayer, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};

fn prefix(n: usize, fraction: f32, seed: Option<u32>) -> Vec<usize> {
    let count = (n as f32 * fraction) as usize;
    if seed.is_none() || n < 2 || count == 0 {
        return (0..count).collect();
    }
    let mut indices: Vec<_> = (0..n).collect();
    // BLI_array_randomize swaps against the entire array on each step.
    let mut state = (u64::from(seed.unwrap_or_default()) << 16) | 0x330e;
    for i in (0..n).rev() {
        state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        indices.swap(i, ((state >> 17) as usize) % n);
    }
    indices.truncate(count);
    indices
}

pub(super) fn apply(
    file: &Blend<'_>,
    _: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &nodes_mesh::NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing build settings")?;
    let duration = raw.float("length");
    let start = raw.float("start");
    ensure!(
        duration.is_finite() && duration > 0. && start.is_finite(),
        "invalid build timing"
    );
    let mut fraction = ((nodes_mesh::saved_frame(file)? - start) / duration).clamp(0., 1.);
    let flag = raw.int("flag");
    if flag & 2 != 0 {
        fraction = 1.0 - fraction;
    }
    let random = (flag & 1 != 0).then(|| raw.int("seed") as u32);
    charge(
        budget,
        mesh.positions.len() + mesh.edges.len() + mesh.corner_verts.len(),
    )?;
    subset(original_cage(mesh)?.as_ref(), fraction, random)
}

fn subset(mesh: &Mesh, fraction: f32, random: Option<u32>) -> Result<Mesh> {
    let mut remap = Remap::default();
    let mut out = Mesh {
        face_offsets: vec![0].into(),
        ..Default::default()
    };
    let mut points = vec![-1; mesh.positions.len()];
    let mut insert = |p: usize, map: &mut Remap| {
        if points[p] < 0 {
            points[p] = map.point.len() as i32;
            map.point.push(p);
        }
    };
    let faces = prefix(mesh.face_count(), fraction, random);
    if !faces.is_empty() {
        for &f in &faces {
            for &p in mesh.face_verts(f).context("invalid build face")? {
                insert(p as usize, &mut remap);
            }
        }
        remap.edge = mesh
            .edges
            .iter()
            .enumerate()
            .filter_map(|(e, &[a, b])| {
                (points[a as usize] >= 0 && points[b as usize] >= 0).then_some(e)
            })
            .collect();
    } else {
        remap.edge = prefix(mesh.edges.len(), fraction, random);
        if !remap.edge.is_empty() {
            // Keep the closure's mutable borrow separate from the edge list.
            let edges = std::mem::take(&mut remap.edge);
            for &e in &edges {
                for p in mesh.edges[e] {
                    insert(p as usize, &mut remap);
                }
            }
            remap.edge = edges;
        } else {
            for p in prefix(mesh.positions.len(), fraction, random) {
                insert(p, &mut remap);
            }
        }
    }
    out.positions = remap.point.iter().map(|&p| mesh.positions[p]).collect();
    let mut edge_ids = vec![-1; mesh.edges.len()];
    for (dst, &src) in remap.edge.iter().enumerate() {
        edge_ids[src] = dst as i32;
        out.edges.push(mesh.edges[src].map(|v| points[v as usize]));
    }
    for f in faces {
        let corners = mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize;
        out.corner_edges.extend(
            corners
                .clone()
                .map(|c| edge_ids[mesh.corner_edges[c] as usize]),
        );
        remap.face(
            &mut out,
            f,
            corners.map(|c| (points[mesh.corner_verts[c] as usize], c)),
        );
    }
    remap.attributes(mesh, &mut out);
    // The template still owns the layer when Build has emitted no edges.
    if !mesh.sharp_edge.is_empty() && !out.sharp_edge.contains(&true) && out.layer("sharp_edge").is_none() {
        out.set_layer(AttributeLayer::from_bools("sharp_edge", MeshDomain::Edge, &out.sharp_edge));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_modifiers_build_uses_faces_before_loose_edges() {
        let mesh = Mesh {
            positions: vec![
                [0., 0., 0.],
                [1., 0., 0.],
                [0., 1., 0.],
                [0., 0., 1.],
                [2., 0., 0.],
            ].into(),
            edges: vec![[0, 1], [1, 2], [0, 2], [0, 3], [1, 3], [2, 4]].into(),
            face_offsets: vec![0, 3, 6].into(),
            corner_verts: vec![0, 1, 2, 0, 3, 1].into(),
            corner_edges: vec![0, 1, 2, 3, 4, 0].into(),
            material_indices: vec![2, 3].into(),
            ..Default::default()
        };
        let built = subset(&mesh, 0.5, None).unwrap();
        assert_eq!(built.positions, mesh.positions[..3]);
        assert_eq!(built.edges, mesh.edges[..3]);
        assert_eq!(built.corner_verts, [0, 1, 2]);
        assert_eq!(built.material_indices, [2]);
    }
}
