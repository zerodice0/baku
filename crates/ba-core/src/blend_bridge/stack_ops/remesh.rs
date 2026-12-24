use crate::blend_bridge::eval::{nodes_mesh::NodesContext, stack_geometry};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::Mesh,
    scene::{ModifierSummary, Object},
};
use ba_remesh_gpu::{ContourMode, contour_mesh};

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
        3 => {
            ensure!(
                raw.float("adaptivity") == 0.,
                "adaptive voxel Remesh is unsupported"
            );
            ContourMode::Voxel(raw.float("voxel_size"))
        }
        _ => anyhow::bail!("invalid Remesh mode"),
    };
    let flags = raw.int("flag");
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
    let contour = contour_mesh(&mesh.positions, &triangles, mode, threshold, budget)?;
    ensure!(
        !contour.quads.is_empty() || triangles.is_empty() || matches!(mode, ContourMode::Voxel(_)),
        "legacy Remesh produced no closed surface"
    );
    // Blender creates a new surface rather than reprojecting the input UV,
    // material index, normal and deform layers (unlike Object voxel remesh).
    let mut result = Mesh {
        old: mesh.old,
        name: mesh.name.clone(),
        positions: contour.positions,
        face_offsets: (0..=contour.quads.len()).map(|i| (4 * i) as i32).collect(),
        corner_verts: contour.quads.into_iter().flatten().collect(),
        ..Default::default()
    };
    if flags & 2 == 0 {
        result.sharp_face = vec![true; result.face_count()];
    }
    stack_geometry::edges(&mut result)?;
    Ok(result)
}
