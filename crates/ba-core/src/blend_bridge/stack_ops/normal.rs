use super::{Remap, group, original_cage, weight, world};
use crate::blend_bridge::eval::{charge, data_transfer, nodes_mesh::NodesContext};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{AttributeLayer, CustomNormals, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::Vec3;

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
    let size = if mode != 0 {
        Vec3::ONE
    } else if target != 0 {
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
    let [a, b, c] = size.to_array();
    let m2 = b * b / (a * a);
    let n2 = c * c / (a * a);
    let direction = |co: Vec3| {
        let n = match mode {
            0 => {
                let [x, y, z] = (co - center).to_array();
                let [x2, y2, z2] = [x * x, y * y, z * z];
                Vec3::new(
                    x / (x2 + y2 / m2 + z2 / n2),
                    y / (m2 * x2 + y2 + m2 * z2 / n2),
                    z / (n2 * x2 + n2 * y2 / m2 + z2),
                )
            }
            1 if flags & 2 != 0 => center - offset,
            1 => center - (co - center),
            _ => unreachable!(),
        };
        n.normalize_or_zero()
    };
    let group_name = raw.string("defgrp_name");
    let group = group(&mesh, group_name).filter(|_| !mesh.weights.is_empty());
    let use_old = mix != 0 || factor != 1. || limit != std::f32::consts::PI || !group_name.is_empty();
    let face_normals = super::super::super::geometry::face_normals(&mesh, 1);
    let old_normals = if use_old {
        Some(data_transfer::compute_corner_normals(&mesh, &face_normals)
            .context("invalid input normals for Normal Edit")?)
    } else {
        None
    };
    let vertex_directions: Vec<_> = mesh.positions.iter().copied().map(|p| direction(p.into())).collect();
    let mut normals = Vec::with_capacity(mesh.corner_verts.len());
    let mut out = mesh.clone().into_owned();
    let mut corner_map = None;
    for (face, w) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (w[0] as usize, w[1] as usize);
        let geom = Vec3::from(face_normals[face]);
        let mut sum = Vec3::ZERO;
        for c in start..end {
            let v = mesh.corner_verts[c] as usize;
            let mut n = vertex_directions[v];
            if let Some(old_normals) = &old_normals {
                let old = Vec3::from(old_normals[c]);
                n = match mix {
                    1 => (n + old).normalize_or_zero(),
                    2 => (n - old).normalize_or_zero(),
                    3 => (n * old).normalize_or_zero(),
                    _ => n,
                };
                let w = group.map_or(1., |g| {
                    let w = weight(&mesh, v, g);
                    if flags & 1 != 0 { 1. - w } else { w }
                });
                let mut f = factor * w;
                if limit < std::f32::consts::PI {
                    let a = old.normalize_or_zero();
                    let b = n.normalize_or_zero();
                    let angle = if a.dot(b) >= 0.0 {
                        2.0 * (0.5 * (a - b).length()).min(1.0).asin()
                    } else {
                        std::f32::consts::PI - 2.0 * (0.5 * (a + b).length()).min(1.0).asin()
                    };
                    f = f.min(limit / angle);
                }
                n = data_transfer::slerp_unit_safe(old, n, f);
            }
            sum += n;
            normals.push(n.to_array());
        }
        if flags & 4 == 0 && sum.dot(geom) < 0. {
            // Keep Blender's first corner of the flipped polygon.
            out.corner_verts[start + 1..end].reverse();
            out.corner_edges[start..end].reverse();
            corner_map.get_or_insert_with(|| (0..mesh.corner_verts.len()).collect::<Vec<_>>())
                [start + 1..end].reverse();
            normals[start + 1..end].reverse();
        }
    }
    if let Some(corner) = corner_map {
        Remap {
            point: (0..mesh.positions.len()).collect(),
            edge: (0..mesh.edges.len()).collect(),
            face: (0..mesh.face_count()).collect(),
            corner,
            bmesh: false,
        }.attributes(&mesh, &mut out);
        out.normals.clear();
    }
    let (pairs, sharp) = out.encode_evaluated_corner_normals(&normals)?;
    out.set_layer(AttributeLayer::from_short_pairs("custom_normal", MeshDomain::Corner, &pairs));
    out.set_layer(AttributeLayer::from_bools("sharp_edge", MeshDomain::Edge, &sharp));
    out.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, pairs));
    out.sharp_edge = sharp.into();
    Ok(out)
}
