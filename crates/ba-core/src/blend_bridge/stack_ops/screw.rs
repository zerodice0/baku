use super::{NEW, Remap, original_cage, weld, world};
use crate::blend_bridge::eval::{charge, gn_merge, nodes_mesh::NodesContext};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{CustomNormals, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::{Quat, Vec3};
use std::f32::consts::TAU;

pub(super) fn apply(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing screw settings")?;
    let mesh = original_cage(mesh)?;
    let nv = mesh.positions.len();
    if nv == 0 {
        return Ok(mesh.into_owned());
    }
    let mut n = Vec3::ZERO;
    let axis = usize::try_from(raw.int("axis"))?;
    ensure!(axis < 3, "invalid Screw axis");
    n[axis] = 1.;
    let target = raw.ptr("ob_axis");
    let flags = raw.int("flag");
    let mut offset = raw.float("screw_ofs");
    let center = if target == 0 {
        Vec3::ZERO
    } else {
        let relative = world(file, nodes, object.old)?.inverse() * world(file, nodes, target)?;
        ensure!(relative.is_finite(), "invalid Screw axis transform");
        n = relative.transform_vector3(n).normalize_or_zero();
        ensure!(n != Vec3::ZERO, "zero Screw axis");
        let center = relative.w_axis.truncate();
        if flags & 4 != 0 {
            offset = center.dot(n);
        }
        center
    };
    let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
    let steps = raw
        .int(if render { "render_steps" } else { "steps" })
        .max(1) as usize;
    let iterations = raw.int("iter").max(1) as usize;
    let segments = steps
        .checked_mul(iterations)
        .context("Screw subdivision overflow")?;
    let angle = raw.float("angle") * iterations as f32;
    offset *= iterations as f32;
    ensure!(
        angle.is_finite() && offset.is_finite(),
        "non-finite Screw settings"
    );
    let eps = f32::EPSILON * 100.;
    let cyclic = offset.abs() <= eps && (angle.abs() - TAU).abs() <= eps && segments >= 3;
    if cyclic {
        offset = 0.;
    }
    let rings = segments + usize::from(!cyclic);
    let ne = mesh.edges.len();
    charge(
        budget,
        rings
            .saturating_mul(nv)
            .saturating_add(segments.saturating_mul(ne).saturating_mul(4)),
    )?;
    ensure!(
        rings.saturating_mul(nv) <= i32::MAX as usize
            && segments.saturating_mul(ne).saturating_mul(4) <= i32::MAX as usize,
        "Screw topology too large"
    );

    let mut edge_def = mesh.edges.clone();
    let mut edge_face = vec![NEW; ne];
    let mut vert_loop = vec![NEW; nv];
    for f in 0..mesh.face_count() {
        for l in mesh.face_offsets[f] as usize..mesh.face_offsets[f + 1] as usize {
            let v = mesh.corner_verts[l];
            let e = mesh.corner_edges[l] as usize;
            vert_loop[v as usize] = l;
            edge_face[e] = f;
            if edge_def[e][0] != v {
                edge_def[e].swap(0, 1);
            }
        }
    }
    if flags & 2 != 0 {
        orient_profile(&mut edge_def, &mesh, center, n, angle < 0.)?;
    }
    let mut out = Mesh {
        face_offsets: vec![0].into(),
        ..Default::default()
    };
    let mut remap = Remap::default();
    let mut pairs = Vec::new();
    let merge = flags & 256 != 0 && offset == 0.;
    let threshold = raw.float("merge_dist");
    let base: Vec<_> = mesh.positions.iter().map(|&p| Vec3::from(p)).collect();
    let uv = !mesh.uvs.is_empty() || !mesh.uv_maps.is_empty();
    let u_step = if flags & 64 != 0 {
        1. / steps as f32
    } else {
        angle / TAU / segments as f32
    };
    let (min_v, max_v) = if uv && flags & 128 != 0 {
        base.iter()
            .map(|p| p.dot(n))
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), x| {
                (lo.min(x), hi.max(x))
            })
    } else {
        (0., 0.)
    };
    let v_scale = if max_v != min_v {
        (max_v - min_v).recip()
    } else {
        0.
    };
    let rotations: Vec<_> = (0..rings)
        .map(|step| Quat::from_axis_angle(n, angle * step as f32 / segments as f32))
        .collect();
    for (step, &rot) in rotations.iter().enumerate() {
        for (i, &p) in base.iter().enumerate() {
            let projected = center + n * (p - center).dot(n);
            let merge_vertex = merge && p.distance_squared(projected) <= threshold * threshold;
            let q = if merge_vertex {
                projected
            } else if step == 0 {
                p
            } else {
                center + rot * (p - center) + n * (offset * step as f32 / segments as f32)
            };
            if merge_vertex && step != 0 {
                pairs.push((out.positions.len(), i));
            }
            out.positions.push(q.to_array());
            remap.point.push(i);
        }
    }
    // The first profile edges, followed by the sweep edges, then the remaining
    // profile edges in edge-major order. This also retains loose-edge sweeps.
    out.edges.extend_from_slice(&edge_def);
    remap.edge.resize(ne, NEW);
    let index = |ring, vertex| (ring * nv + vertex) as i32;
    for step in 0..segments {
        let next = (step + 1) % rings;
        for p in 0..nv {
            out.edges.push([index(next, p), index(step, p)]);
            remap.edge.push(NEW);
        }
    }
    for &[a, b] in &edge_def {
        for step in 1..rings {
            out.edges
                .push([index(step, a as usize), index(step, b as usize)]);
            remap.edge.push(NEW);
        }
    }
    let mut uv_offset = Vec::new();
    for (e, &[a, b]) in edge_def.iter().enumerate() {
        let (a, b) = (a as usize, b as usize);
        let face = edge_face[e];
        let (la, lb) = if face != NEW {
            (vert_loop[a], vert_loop[b])
        } else {
            (NEW, NEW)
        };
        for step in 0..segments {
            let next = (step + 1) % rings;
            let mut vertices = [
                (index(step, a), la),
                (index(step, b), lb),
                (index(next, b), lb),
                (index(next, a), la),
            ];
            let side = |step, p: usize| {
                let v = if face != NEW {
                    0.
                } else if flags & 128 != 0 {
                    (base[p].dot(n) - min_v) * v_scale
                } else {
                    base[p].dot(n)
                };
                [step as f32 * u_step, v]
            };
            let mut shifts = [
                side(step, a),
                side(step, b),
                side(step + 1, b),
                side(step + 1, a),
            ];
            if flags & 1 != 0 {
                let reversed = vertices.map(|(v, _)| v);
                for (i, dst) in vertices.iter_mut().enumerate() {
                    dst.0 = reversed[3 - i];
                }
                shifts.reverse();
            }
            remap.face(&mut out, face, vertices);
            if uv {
                uv_offset.extend(shifts);
            }
        }
    }
    super::stack_geometry::edges(&mut out)?;
    remap.attributes(&mesh, &mut out);
    out.material_indices.resize(out.face_count(), 0);
    if remap.face.contains(&NEW) {
        out.sharp_face.resize(out.face_count(), false);
        for (f, src) in remap.face.iter().enumerate() {
            if *src == NEW {
                out.sharp_face[f] = flags & 32 == 0;
            }
        }
    }
    if uv {
        let shift = |value: &mut std::sync::Arc<Vec<[f32; 2]>>| {
            for (uv, delta) in std::sync::Arc::make_mut(value).iter_mut().zip(&uv_offset) {
                uv[0] += delta[0];
                uv[1] += delta[1];
            }
        };
        for layer in &mut out.uv_maps {
            let previous = layer.values.clone();
            shift(&mut layer.values);
            for mirror in &mut out.float2_attributes {
                if std::sync::Arc::ptr_eq(&mirror.values, &previous) {
                    mirror.values = layer.values.clone();
                }
            }
            if std::sync::Arc::ptr_eq(&out.uvs, &previous) {
                out.uvs = layer.values.clone();
            }
        }
        if !out
            .uv_maps
            .iter()
            .any(|layer| std::sync::Arc::ptr_eq(&layer.values, &out.uvs))
        {
            shift(&mut out.uvs);
        }
    }
    match &mut out.custom_normals {
        Some(CustomNormals::Float(MeshDomain::Point, values)) => {
            for (i, value) in values.iter_mut().enumerate() {
                *value = (rotations[i / nv] * Vec3::from(*value)).to_array();
            }
        }
        Some(CustomNormals::Float(MeshDomain::Corner, values)) => {
            for (&i, value) in out.corner_verts.iter().zip(values) {
                *value = (rotations[i as usize / nv] * Vec3::from(*value)).to_array();
            }
        }
        _ => {}
    }
    if !pairs.is_empty() {
        let (data, slots) = weld::materials(file, object, &mesh)?;
        return weld::with_normals(&out, |out| {
            gn_merge::weld_mesh_pairs(file, out, &data, &slots, false, &pairs, false)
        });
    }
    Ok(out)
}

fn orient_profile(
    edges: &mut [[i32; 2]],
    mesh: &Mesh,
    center: Vec3,
    axis: Vec3,
    reverse: bool,
) -> Result<()> {
    let mut neighbors = vec![Vec::new(); mesh.positions.len()];
    for (i, &[a, b]) in edges.iter().enumerate() {
        neighbors[a as usize].push((b as usize, i));
        neighbors[b as usize].push((a as usize, i));
    }
    let mut visited = vec![false; neighbors.len()];
    for seed in 0..neighbors.len() {
        if visited[seed] || neighbors[seed].is_empty() {
            continue;
        }
        let mut path = std::collections::VecDeque::from([seed]);
        visited[seed] = true;
        for back in [true, false] {
            let mut v = seed;
            while let Some(&(next, _)) = neighbors[v].iter().find(|&&(next, _)| !visited[next]) {
                ensure!(
                    neighbors[v].len() <= 2 && neighbors[next].len() <= 2,
                    "Screw normal calculation needs an unbranched profile"
                );
                if back {
                    path.push_back(next);
                } else {
                    path.push_front(next);
                }
                visited[next] = true;
                v = next;
            }
        }
        let radial = |p: usize| {
            let r = Vec3::from(mesh.positions[p]) - center;
            r.length_squared() - r.dot(axis).powi(2)
        };
        let best = path
            .iter()
            .enumerate()
            .max_by(|(_, a), (_, b)| radial(**a).total_cmp(&radial(**b)))
            .map_or(0, |(i, _)| i);
        let last = path.len() - 1;
        let first = path[0];
        let close = last > 1 && neighbors[first].iter().any(|&(v, _)| v == path[last]);
        let height = |a: usize, b: usize| {
            (Vec3::from(mesh.positions[b]) - Vec3::from(mesh.positions[a]))
                .normalize_or_zero()
                .dot(axis)
        };
        let p = path[best];
        let up = if best < last || close {
            height(p, path[(best + 1) % path.len()])
        } else {
            -f32::INFINITY
        };
        let down = if best > 0 || close {
            height(p, path[(best + last) % path.len()])
        } else {
            -f32::INFINITY
        };
        let flip = (up > down) != reverse;
        for k in 0..last + usize::from(close) {
            let (a, b) = (path[k], path[(k + 1) % path.len()]);
            if let Some(&(_, e)) = neighbors[a].iter().find(|&&(v, _)| v == b) {
                edges[e] = if flip {
                    [b as i32, a as i32]
                } else {
                    [a as i32, b as i32]
                };
            }
        }
    }
    Ok(())
}
