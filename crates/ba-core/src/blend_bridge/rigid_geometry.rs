//! Blender collision mesh sources, primitives and compound leaves.
use crate::blend_bridge::rigid_solver::{Pose, Shape};
use ba_blend::{Blend, Value, mesh::Mesh};
use glam::{Mat4, Vec3};
use std::path::Path;

// The deform mesh in Blender is captured immediately before the first
// constructive modifier, not after all deformation modifiers in the stack.
pub(in crate::blend_bridge) fn deform_only(kind: &str) -> bool {
    matches!(
        kind,
        "ARMATURE"
            | "CAST"
            | "CLOTH"
            | "CORRECTIVE_SMOOTH"
            | "CURVE"
            | "DISPLACE"
            | "HOOK"
            | "LAPLACIAN_DEFORM"
            | "LAPLACIAN_SMOOTH"
            | "LATTICE"
            | "MESH_DEFORM"
            | "SHRINKWRAP"
            | "SIMPLE_DEFORM"
            | "SMOOTH"
            | "SOFT_BODY"
            | "SURFACE_DEFORM"
            | "WARP"
            | "WAVE"
    )
}

pub(super) fn mesh(
    file: &Blend<'_>,
    dir: &Path,
    object: Value<'_>,
    body: Value<'_>,
    frame: f32,
    warnings: &mut Vec<String>,
) -> Option<Mesh> {
    let shape = body.int("shape");
    let source = if matches!(shape, 5 | 6) {
        body.int("mesh_source")
    } else {
        2
    };
    let raw = object.follow("data")?;
    if raw.ty() != "Mesh" {
        return None;
    }
    if source != 0 && (object.ptr("modifiers.first") != 0 || raw.ptr("key") != 0) {
        let start = warnings.len();
        let result = crate::blend_bridge::evaluate_polygon_mesh_with_options(
            file,
            dir,
            object.old(),
            frame,
            source == 1,
            warnings,
            true,
            |_| true,
            None,
        );
        for warning in &mut warnings[start..] {
            *warning = format!(
                "Object '{}': rigid-body collision mesh: {warning}",
                object.id_name()
            );
        }
        result.ok()
    } else {
        file.mesh(raw.old()).ok()
    }
}

pub(super) fn bounds(mesh: &Mesh) -> Option<(Vec3, Vec3)> {
    if mesh.positions.is_empty() {
        return None;
    }
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for &p in &mesh.positions {
        let p = Vec3::from_array(p);
        if !p.is_finite() {
            return None;
        }
        min = min.min(p);
        max = max.max(p);
    }
    Some((min, max))
}

pub(super) fn triangles(mesh: &Mesh) -> Option<Vec<[u32; 3]>> {
    let mut indices = Vec::new();
    let mut triangles = Vec::new();
    for range in mesh.face_offsets.windows(2) {
        let corners = mesh
            .corner_verts
            .get(range[0] as usize..range[1] as usize)?;
        if corners.len() < 3 {
            continue;
        }
        let point = |i: usize| {
            mesh.positions
                .get(corners[i] as usize)
                .copied()
                .unwrap_or([f32::NAN; 3])
        };
        ba_blend::triangulate::triangles(corners.len(), point, &mut triangles).ok()?;
        indices.extend(triangles.iter().map(|face| face.map(|i| corners[i] as u32)));
    }
    Some(indices)
}

pub(super) fn volume(mesh: &Mesh, shape: i64, matrix: Mat4) -> Option<f32> {
    let pi = std::f32::consts::PI;
    let (min, max) = bounds(mesh)?;
    let dim = (max - min) * Pose::matrix(matrix)?.1.abs();
    let r = dim.x.max(dim.y) * 0.5;
    Some(match shape {
        0 => dim.x * dim.y * dim.z,
        1 => 4. / 3. * pi * (dim.max_element() * 0.5).powi(3),
        2 | 3 => pi * r * r * dim.z,
        4 => pi * r * r * dim.z / 3.,
        5 | 6 => {
            let point = |i: u32| {
                mesh.positions
                    .get(i as usize)
                    .copied()
                    .map(|p| Vec3::from_array(p).as_dvec3())
            };
            let mut volume = 0.;
            for face in triangles(mesh)? {
                let [Some(a), Some(b), Some(c)] = face.map(point) else {
                    return None;
                };
                volume += a.dot(b.cross(c)) / 6.;
            }
            volume.abs() as f32 * matrix.determinant().abs()
        }
        7 => 0.,
        _ => return None,
    })
}

pub(super) fn shape(mesh: Option<&Mesh>, settings: Value<'_>) -> Shape {
    let kind = settings.int("shape");
    let custom = settings.int("flag") & 64 != 0;
    let margin = if custom || matches!(kind, 4..=6) { settings.float("margin") } else { 0.04 };
    let half = mesh.and_then(bounds).map_or(Vec3::splat(0.5), |(min, max)| (max - min) * 0.5);
    let vertices = mesh.filter(|mesh| matches!(kind, 5 | 6) && bounds(mesh).is_some())
        .map_or(&[][..], |mesh| mesh.positions.as_slice());
    let indices = if kind == 6 { mesh.and_then(triangles).unwrap_or_default() } else { Vec::new() };
    Shape::new(kind, half, margin, vertices, &indices, settings.int("type") == 0, custom)
}
