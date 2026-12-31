use super::{group, original_cage, weight, world};
use crate::{
    blend_bridge::eval::{charge, nodes_mesh::NodesContext, target_mesh},
    dom::geom::{TriBvh, bvh::closest_point_on_segment},
};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend, Value,
    hair::curve,
    mesh::Mesh,
    scene::{ModifierSummary, Object},
};
use glam::{DVec3, Vec3};

fn transform(raw: Value<'_>) -> Result<impl Fn(f32) -> f32> {
    let mode = raw.int("falloff_type");
    ensure!(
        matches!(mode, 0..=4 | 7 | 9),
        "unsupported weight falloff ({mode})"
    );
    let custom = if mode == 1 {
        raw.follow("cmap_curve")
            .map(|c| curve::read(c).context("invalid weight mask curve"))
            .transpose()?
    } else {
        None
    };
    Ok(move |t: f32| match mode {
        1 => custom.as_ref().map_or(t, |curve| curve.eval(t)),
        2 => t * t,
        3 => t * t * (3. - 2. * t),
        4 => t.sqrt(),
        7 => (2. * t - t * t).max(0.).sqrt(),
        9 => {
            if t >= 0.5 {
                1.
            } else {
                0.
            }
        }
        _ => t,
    })
}

struct Update {
    group: u32,
    flags: i64,
    add: Option<f32>,
    remove: Option<f32>,
    normalize: bool,
    invert_mask: bool,
}

fn update(
    mesh: &Mesh,
    raw: Value<'_>,
    options: Update,
    weights: impl Iterator<Item = (usize, f32, f32)>,
) -> Result<Mesh> {
    let factor = raw.float("mask_constant");
    ensure!(
        factor == 0. || raw.ptr("mask_texture") == 0,
        "texture weight masks are unsupported"
    );
    let mask = group(mesh, raw.string("mask_defgrp_name"));
    let falloff = transform(raw)?;
    let values: Vec<_> = weights
        .map(|(i, old, t)| {
            let t = falloff(t);
            let mapped = if options.flags != 0 { 1. - t } else { t };
            let fac = factor
                * mask.map_or(1., |g| {
                    let w = weight(mesh, i, g);
                    if options.invert_mask { 1. - w } else { w }
                });
            (i, mapped * fac + old * (1. - fac))
        })
        .collect();
    if values.is_empty() {
        return Ok(mesh.clone());
    }
    let (min, inv) = if options.normalize {
        let (lo, hi) = values
            .iter()
            .fold((f32::INFINITY, f32::NEG_INFINITY), |(lo, hi), &(_, w)| {
                (lo.min(w), hi.max(w))
            });
        if hi - lo > f32::EPSILON {
            (lo, (hi - lo).recip())
        } else {
            (0., 1.)
        }
    } else {
        (0., 1.)
    };
    let mut result = mesh.clone();
    let mut values = values.into_iter().peekable();
    result.weights = result.weights.edited_rows(mesh.positions.len(), |i, row| {
        let Some((index, w)) = values.next_if(|v| v.0 == i) else { return };
        debug_assert_eq!(index, i);
        let w = ((w - min) * inv).clamp(0., 1.);
        if let Some(slot) = row.iter().position(|&(g, _)| g == options.group) {
            if options.remove.is_some_and(|threshold| w <= threshold) {
                row.remove(slot);
            } else {
                row[slot].1 = w;
            }
        } else if options.add.is_some_and(|threshold| w >= threshold) {
            row.push((options.group, w));
        }
    });
    Ok(result)
}

fn assigned(mesh: &Mesh, i: usize, group: u32) -> Option<f32> {
    mesh.weights
        .get(i)?
        .iter()
        .find_map(|&(g, w)| (g == group).then_some(w))
}

pub(super) fn edit(
    file: &Blend<'_>,
    _: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file
        .get(m.old)
        .context("missing Vertex Weight Edit settings")?;
    let Some(group) = group(mesh, raw.string("defgrp_name")) else {
        return Ok(mesh.clone());
    };
    charge(budget, mesh.positions.len())?;
    let flags = raw.int("edit_flags");
    let default = raw.float("default_weight");
    if flags & 8 == 0 && !mesh.weights.has_entries() {
        return Ok(mesh.clone());
    }
    let options = Update {
        group,
        flags: flags & 2,
        add: (flags & 8 != 0).then(|| raw.float("add_threshold")),
        remove: (flags & 16 != 0).then(|| raw.float("rem_threshold")),
        normalize: flags & 1 != 0,
        invert_mask: flags & 4 != 0,
    };
    let weights = (0..mesh.positions.len()).map(|i| {
        let w = assigned(mesh, i, group).unwrap_or(default);
        (i, w, w)
    });
    update(mesh, raw, options, weights)
}

pub(super) fn proximity(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    nodes: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file
        .get(m.old)
        .context("missing Vertex Weight Proximity settings")?;
    let target = raw.ptr("proximity_ob_target");
    let Some(group) =
        group(mesh, raw.string("defgrp_name")).filter(|_| target != 0 && !mesh.weights.is_empty())
    else {
        return Ok(mesh.clone());
    };
    let mode = raw.int("proximity_mode");
    let flags = raw.int("proximity_flags");
    let (min, max) = (raw.float("min_dist"), raw.float("max_dist"));
    ensure!(
        min.is_finite() && max.is_finite() && matches!(mode, 1 | 2),
        "invalid Vertex Weight Proximity settings"
    );
    let owner = world(file, nodes, object.old)?;
    let target_transform = world(file, nodes, target)?;
    let target_origin = target_transform.w_axis.truncate();
    let indices: Vec<_> = mesh
        .positions
        .iter()
        .enumerate()
        .filter_map(|(i, &p)| assigned(mesh, i, group).map(|w| (i, p, w)))
        .collect();
    let mut weights = Vec::with_capacity(indices.len());
    charge(budget, indices.len())?;
    let normalize = |d: f32| {
        if max == min {
            if d >= max { 1. } else { 0. }
        } else {
            ((d - min) / (max - min)).clamp(0., 1.)
        }
    };
    if mode == 1 {
        let d = target_origin.distance(owner.w_axis.truncate());
        weights.extend(indices.iter().map(|&(i, _, w)| (i, w, normalize(d))));
    } else if flags & 7 == 0
        || !file
            .object(target)
            .is_some_and(|o| o.ty == ba_blend::scene::ObjectType::Mesh)
    {
        weights.extend(indices.iter().map(|&(i, p, w)| {
            (
                i,
                w,
                normalize(target_origin.distance(owner.transform_point3(p.into()))),
            )
        }));
    } else {
        let target_mesh = target_mesh(file, target, budget, nodes)?;
        let target_mesh = original_cage(&target_mesh)?;
        let coords: Vec<_> = target_mesh
            .positions
            .iter()
            .map(|p| p.map(f64::from))
            .collect();
        let rel = target_transform.inverse() * owner;
        ensure!(
            rel.is_finite(),
            "invalid Vertex Weight Proximity target transform"
        );
        let mut bvh = None;
        if flags & 4 != 0 {
            let mut tris = Vec::new();
            let mut local = Vec::new();
            for f in 0..target_mesh.face_count() {
                let face = target_mesh
                    .face_verts(f)
                    .context("invalid proximity face")?;
                local.clear();
                crate::triangulate::checked_triangles(
                    face.len(),
                    |i| target_mesh.positions[face[i] as usize],
                    &mut local,
                )?;
                tris.extend(local.iter().map(|t| t.map(|i| face[i] as u32)));
            }
            charge(budget, tris.len().saturating_mul(4))?;
            bvh = Some(TriBvh::build(&coords, &tris));
        }
        let vert = flags & 1 != 0;
        let edge = flags & 2 != 0;
        charge(
            budget,
            indices.len().saturating_mul(
                (if vert { coords.len() } else { 0 })
                    .saturating_add(if edge { target_mesh.edges.len() } else { 0 })
                    .saturating_add(1),
            ),
        )?;
        for (i, p, w) in indices {
            let p = rel.transform_point3(Vec3::from(p)).as_dvec3();
            let mut d2 = f64::INFINITY;
            if vert {
                for &v in &coords {
                    d2 = d2.min(p.distance_squared(DVec3::from(v)));
                }
            }
            if edge {
                for &[a, b] in &target_mesh.edges {
                    d2 = d2.min(p.distance_squared(DVec3::from(closest_point_on_segment(
                        p.to_array(),
                        coords[a as usize],
                        coords[b as usize],
                    ))));
                }
            }
            if let Some(hit) = bvh.as_ref().and_then(|b| b.closest_point(p.to_array())) {
                d2 = d2.min(hit.distance * hit.distance);
            }
            weights.push((i, w, normalize(d2.sqrt() as f32)));
        }
    }
    let options = Update {
        group,
        flags: flags & 16,
        add: None,
        remove: None,
        normalize: flags & 32 != 0,
        invert_mask: flags & 8 != 0,
    };
    update(mesh, raw, options, weights.into_iter())
}
