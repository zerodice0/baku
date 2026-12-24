use super::{Remap, face_normal, group, original_cage, weight, world};
use crate::blend_bridge::eval::{charge, nodes_mesh::NodesContext, weighted_geometry};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{CustomNormals, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::{Quat, Vec3};

pub(super) fn apply(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing Normal Edit settings")?;
    let mode = raw.int("mode");
    let target = raw.ptr("target");
    if (mode == 1 && target == 0) || mesh.corner_verts.is_empty() {
        return Ok(mesh.clone());
    }
    let mix = raw.int("mix_mode");
    let factor = raw.float("mix_factor");
    let limit = raw.float("mix_limit");
    ensure!(
        (0..=1).contains(&mode)
            && (0..=3).contains(&mix)
            && factor.is_finite()
            && limit.is_finite(),
        "invalid Normal Edit settings"
    );
    if factor == 0. {
        return Ok(mesh.clone());
    }
    charge(budget, mesh.corner_verts.len() + mesh.positions.len())?;
    let mesh = original_cage(mesh)?;
    let flags = raw.int("flag");
    let offset = Vec3::from(raw.floats::<3>("offset"));
    let center = if target != 0 {
        world(file, nodes, object.old)?
            .inverse()
            .transform_point3(world(file, nodes, target)?.w_axis.truncate())
    } else {
        offset
    };
    ensure!(center.is_finite(), "invalid Normal Edit target");
    let size = if target != 0 {
        Vec3::from(
            file.get(target)
                .context("missing Normal Edit target")?
                .floats::<3>("scale"),
        )
        .abs()
    } else {
        let (lo, hi) = mesh.positions.iter().map(|&v| Vec3::from(v)).fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
            |(a, b), v| (a.min(v), b.max(v)),
        );
        hi - lo
    };
    let size = if size == Vec3::ZERO {
        Vec3::ONE
    } else {
        size.max(Vec3::splat(f32::EPSILON))
    };
    let radial_scale = (size * size).recip();
    let group = group(&mesh, raw.string("defgrp_name")).filter(|_| !mesh.weights.is_empty());
    let use_old = mix != 0 || factor != 1. || limit < std::f32::consts::PI || group.is_some();
    let vertex_normals = if use_old {
        Some(
            weighted_geometry::vertex_normals(&mesh)
                .context("invalid input normals for Normal Edit")?,
        )
    } else {
        None
    };
    let mut normals = Vec::with_capacity(mesh.corner_verts.len());
    let mut out = mesh.clone().into_owned();
    let mut map = Remap {
        point: (0..mesh.positions.len()).collect(),
        edge: (0..mesh.edges.len()).collect(),
        face: (0..mesh.face_count()).collect(),
        corner: (0..mesh.corner_verts.len()).collect(),
    };
    for (face, w) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (w[0] as usize, w[1] as usize);
        let geom = face_normal(&mesh, &mesh.corner_verts[start..end]);
        let mut sum = Vec3::ZERO;
        for c in start..end {
            let v = mesh.corner_verts[c] as usize;
            let co = Vec3::from(mesh.positions[v]);
            let mut n = match mode {
                0 => (co - center) * radial_scale,
                1 if flags & 2 != 0 => center - offset,
                1 => (center - co) * 2.,
                _ => unreachable!(),
            }
            .try_normalize()
            .unwrap_or(geom);
            if let Some(vertex_normals) = &vertex_normals {
                let old = match &mesh.custom_normals {
                    Some(CustomNormals::Float(MeshDomain::Corner, ns)) => {
                        ns.get(c).copied().map(Vec3::from)
                    }
                    Some(CustomNormals::Float(MeshDomain::Point, ns)) => {
                        ns.get(v).copied().map(Vec3::from)
                    }
                    _ => None,
                }
                .filter(|n| *n != Vec3::ZERO)
                .unwrap_or_else(|| {
                    if mesh.sharp_face.get(face) == Some(&true) {
                        geom
                    } else {
                        Vec3::from(vertex_normals[v])
                    }
                });
                n = match mix {
                    1 => n + old,
                    2 => n - old,
                    3 => n * old,
                    _ => n,
                }
                .try_normalize()
                .unwrap_or(old);
                let w = group.map_or(1., |g| {
                    let w = weight(&mesh, v, g);
                    if flags & 1 != 0 { 1. - w } else { w }
                });
                let angle = old.dot(n).clamp(-1., 1.).acos();
                let f = if angle > limit && angle > 0. {
                    (factor * w).min(limit / angle)
                } else {
                    factor * w
                };
                if old != Vec3::ZERO && n != Vec3::ZERO {
                    n = Quat::IDENTITY.slerp(Quat::from_rotation_arc(old.normalize(), n), f) * old;
                }
            }
            sum += n;
            normals.push(n.to_array());
        }
        if flags & 4 == 0 && sum.dot(geom) < 0. {
            // Keep Blender's first corner of the flipped polygon.
            out.corner_verts[start + 1..end].reverse();
            out.corner_edges[start..end].reverse();
            map.corner[start + 1..end].reverse();
            normals[start + 1..end].reverse();
        }
    }
    if map.corner.iter().enumerate().any(|(i, &c)| i != c) {
        map.attributes(&mesh, &mut out);
    }
    out.custom_normals = Some(CustomNormals::Float(MeshDomain::Corner, normals));
    Ok(out)
}
