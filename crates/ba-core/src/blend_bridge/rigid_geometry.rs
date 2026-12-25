//! Blender collision mesh sources, primitives and compound leaves.
use crate::blend_bridge::rigid_solver::{Collider, Pose};
use ba_blend::{Blend, Value, mesh::Mesh};
use glam::{Mat4, Vec3};
use parry3d::{
    math::Vector,
    shape::{SharedShape, TriMeshFlags},
};
use std::path::Path;

const MAX_VERTS: usize = 1_000_000;
const MAX_CORNERS: usize = 4_000_000;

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
            | "LAPLACIANDEFORM"
            | "LAPLACIANSMOOTH"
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
    if raw.ty() != "Mesh"
        || raw.int("verts_num") > MAX_VERTS as i64
        || raw.int("corners_num") > MAX_CORNERS as i64
    {
        return None;
    }
    if source != 0 && (object.ptr("modifiers.first") != 0 || raw.ptr("key") != 0) {
        let start = warnings.len();
        let result = crate::blend_bridge::evaluate_polygon_mesh_at(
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

fn bounds(mesh: &Mesh) -> Option<Vec3> {
    if mesh.positions.is_empty()
        || mesh.positions.len() > MAX_VERTS
        || mesh.corner_verts.len() > MAX_CORNERS
    {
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
    Some((max - min) * 0.5)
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
    let dim = bounds(mesh)? * Pose::matrix(matrix)?.1.abs() * 2.;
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

pub(super) fn collider(
    mesh: &Mesh,
    settings: Value<'_>,
    scale: Vec3,
    local: Pose,
) -> Option<Collider> {
    let kind = settings.int("shape");
    let scale_abs = scale.abs();
    let raw = bounds(mesh)?;
    let h = (raw * scale_abs).max(Vec3::splat(1e-6));
    let radius = raw.x.max(raw.y);
    let r = (radius * scale_abs.x).max(1e-6);
    let custom = settings.int("flag") & 64 != 0;
    let margin = settings.float("margin").clamp(0., 1.);
    let mut external = 0.;
    let points = || {
        mesh.positions
            .iter()
            .map(|p| Vector::from_array((Vec3::from_array(*p) * scale).to_array()))
            .collect::<Vec<_>>()
    };
    let box_shape = || SharedShape::cuboid(h.x, h.y, h.z);
    let shape = match kind {
        0 => box_shape(),
        1 => SharedShape::ball((raw.max_element() * scale_abs.x).max(1e-6)),
        2 => SharedShape::capsule_z((raw.z - radius).max(0.) * scale_abs.z, r),
        3 | 4 => {
            if kind == 3 {
                SharedShape::cylinder(h.z, r)
            } else {
                external = margin;
                // btConeShape averages the scaling of its two radial axes.
                SharedShape::cone(h.z, (radius * (scale_abs.x + scale_abs.y) * 0.5).max(1e-6))
            }
        }
        5 => {
            // Blender embeds the default margin inside the hull; a user margin expands it.
            external = if custom { margin } else { 0. };
            SharedShape::convex_hull(&points()).unwrap_or_else(box_shape)
        }
        6 => {
            external = margin;
            SharedShape::trimesh_with_flags(
                points(),
                triangles(mesh)?,
                TriMeshFlags::FIX_INTERNAL_EDGES,
            )
            .ok()?
        }
        _ => return None,
    };
    Some(Collider {
        local,
        shape,
        margin: external,
        embedded_margin: if matches!(kind, 0 | 3) {
            if custom { margin } else { 0.04 }
        } else {
            0.
        },
    })
}

pub(super) fn inverse_inertia(parts: &[Collider], mass: f32, settings: Value<'_>) -> Vec3 {
    let kind = settings.int("shape");
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    for part in parts {
        let bounds = part.shape.compute_aabb(&part.collision_local().collision());
        // btConvexInternalShape::getAabbSlow adds the margin to supports
        // that already include it. The cone uses that AABB for inertia.
        let margin = part.margin
            * if part.shape.as_cone().is_some() {
                2.
            } else {
                1.
            };
        min = min.min(Vec3::from_array(bounds.mins.to_array()) - Vec3::splat(margin));
        max = max.max(Vec3::from_array(bounds.maxs.to_array()) + Vec3::splat(margin));
    }
    if !min.is_finite() || !max.is_finite() {
        return Vec3::ZERO;
    }
    let mut h = (max - min) * 0.5;
    if kind == 7 {
        // btCompoundShape adds the parent's margin to the union of child AABBs.
        let parent_margin = if settings.int("flag") & 64 != 0 {
            settings.float("margin").clamp(0., 1.)
        } else {
            0.04
        };
        h += Vec3::splat(parent_margin);
    }
    let sq = h * h;
    let i = match kind {
        1 => Vec3::splat(0.4 * sq.x),
        3 => Vec3::new(sq.x * 0.25 + sq.z / 3., sq.y * 0.25 + sq.z / 3., sq.x * 0.5),
        // Bullet computes the inertia of these shapes from their bounding box.
        _ => Vec3::new(sq.y + sq.z, sq.z + sq.x, sq.x + sq.y) / 3.,
    };
    (mass * i).max(Vec3::splat(1e-12)).recip()
}
