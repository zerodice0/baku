use crate::blend_bridge::eval::{nodes_mesh::NodesContext, stack_geometry};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::Mesh,
    scene::{ModifierSummary, Object},
};
use ba_remesh_gpu::{ContourMode, adaptive_voxel_mesh, contour_mesh};

pub(super) fn apply(
    file: &Blend<'_>,
    _: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing remesh settings")?;
    // Blender cannot solve a zero grid and outputs no geometry.
    if (raw.int("mode") == 3 && raw.float("voxel_size") == 0.)
        || (raw.int("mode") != 3 && raw.float("scale") == 0.)
    {
        return Ok(Mesh {
            old: mesh.old,
            name: mesh.name.clone(),
            ..Default::default()
        });
    }
    let flags = raw.int("flag");
    let adaptivity = raw.float("adaptivity");
    let depth = raw.int("depth").max(0) as u32;
    let scale = raw.float("scale");
    let mode = match raw.int("mode") {
        0 => ContourMode::Blocks { depth, scale },
        1 => ContourMode::Smooth { depth, scale },
        2 => ContourMode::Sharp {
            depth,
            scale,
            sharpness: raw.float("hermite_num"),
        },
        3 => ContourMode::Voxel(raw.float("voxel_size")),
        _ => anyhow::bail!("invalid Remesh mode"),
    };
    let threshold =
        (flags & 1 != 0 && !matches!(mode, ContourMode::Voxel(_))).then(|| raw.float("threshold"));
    let mut triangles = Vec::new();
    let mut local = Vec::new();
    for face in 0..mesh.face_count() {
        let vs = mesh.face_verts(face).context("missing Remesh face")?;
        local.clear();
        crate::triangulate::checked_triangles(
            vs.len(),
            |i| mesh.positions[vs[i] as usize],
            &mut local,
        )?;
        triangles.extend(local.iter().map(|t| t.map(|i| vs[i] as u32)));
    }
    let contour = match mode {
        ContourMode::Voxel(size) if adaptivity > 1e-7 => {
            adaptive_voxel_mesh(&mesh.positions, &triangles, size, adaptivity, budget)?
        }
        _ => contour_mesh(&mesh.positions, &triangles, mode, threshold, budget)?,
    };
    ensure!(
        !contour.quads.is_empty() || triangles.is_empty() || matches!(mode, ContourMode::Voxel(_)),
        "legacy Remesh produced no closed surface"
    );
    // Blender creates a new surface rather than reprojecting the input UV,
    // material index, normal and deform layers (unlike Object voxel remesh).
    let quad_corners = contour.quads.len() * 4;
    let mut corners = Vec::with_capacity(quad_corners + contour.triangles.len() * 3);
    let offsets: Vec<_> = (0..=contour.quads.len()).map(|i| (4 * i) as i32)
        .chain((1..=contour.triangles.len()).map(|i| (quad_corners + 3 * i) as i32))
        .collect();
    corners.extend(contour.quads.into_iter().flatten());
    corners.extend(contour.triangles.into_iter().flatten());
    let mut result = Mesh {
        old: mesh.old,
        name: mesh.name.clone(),
        positions: contour.positions.into(),
        face_offsets: offsets.into(),
        corner_verts: corners.into(),
        ..Default::default()
    };
    if flags & 2 == 0 {
        result.sharp_face = vec![true; result.face_count()].into();
    }
    stack_geometry::calc_edges(&mut result)?;
    Ok(result)
}

