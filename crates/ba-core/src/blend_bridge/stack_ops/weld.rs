use super::{group, original_cage, weight};
use crate::blend_bridge::eval::{charge, gn_merge, nodes_mesh};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::{ColorAttribute, CustomNormals, Mesh},
    scene::{ModifierSummary, Object},
};
use glam::Vec3;

pub(super) fn materials(
    file: &Blend<'_>,
    object: &Object,
    mesh: &Mesh,
) -> Result<(Vec<u64>, Vec<u64>)> {
    let data = if file.get(mesh.old).is_some_and(|v| v.ty() == "Mesh") {
        nodes_mesh::mesh_materials(file, mesh.old)?
    } else {
        Vec::new()
    };
    let slots = object
        .material_slots
        .iter()
        .map(|slot| slot.material)
        .collect();
    Ok((data, slots))
}

pub(super) fn apply(
    file: &Blend<'_>,
    object: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &nodes_mesh::NodesContext<'_>,
    budget: &mut usize,
    authored: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing weld settings")?;
    let distance = raw.float("merge_dist");
    ensure!(
        distance.is_finite() && distance >= 0.,
        "invalid weld distance"
    );
    let mesh = original_cage(mesh)?;
    let (data, slots) = materials(file, object, &mesh)?;
    let inverted = raw.int("flag") & 1 != 0;
    let selection: Vec<_> = if let Some(g) =
        group(&mesh, raw.string("defgrp_name")).filter(|_| !mesh.weights.is_empty())
    {
        (0..mesh.positions.len())
            .map(|v| (weight(&mesh, v, g) > 0.) != inverted)
            .collect()
    } else {
        vec![true; mesh.positions.len()]
    };
    charge(
        budget,
        mesh.positions.len() + mesh.edges.len() + mesh.corner_verts.len(),
    )?;
    match raw.int("mode") {
        0 => with_normals(&mesh, |mesh| {
            gn_merge::weld_mesh(file, mesh, &data, &slots, authored, &selection, distance)
        }),
        1 => {
            let pairs = connected(&mesh, &selection, distance, raw.int("flag") & 2 != 0);
            if pairs.is_empty() {
                return Ok(mesh.into_owned());
            }
            with_normals(&mesh, |mesh| {
                gn_merge::weld_mesh_pairs(file, mesh, &data, &slots, authored, &pairs, true)
            })
        }
        _ => anyhow::bail!("invalid Weld mode"),
    }
}

pub(super) fn with_normals(mesh: &Mesh, weld: impl FnOnce(&Mesh) -> Result<Mesh>) -> Result<Mesh> {
    const LAYER: &str = ".ba_modifier_weld_normals";
    let Some(normals) = &mesh.custom_normals else {
        return weld(mesh);
    };
    let mut input = mesh.clone();
    input.custom_normals = None;
    let (domain, values, encoded) = match normals {
        CustomNormals::Float(domain, values) => (
            *domain,
            values.iter().map(|&[x, y, z]| [x, y, z, 0.]).collect(),
            false,
        ),
        CustomNormals::Encoded(domain, values) => {
            ensure!(
                values.iter().all(|n| *n == [0, 0]),
                "unresolved encoded custom normals for Weld"
            );
            (*domain, vec![[0.; 4]; values.len()], true)
        }
    };
    input.colors.push(ColorAttribute {
        name: LAYER.into(),
        domain,
        values,
    });
    let mut out = weld(&input)?;
    let i = out
        .colors
        .iter()
        .position(|c| c.name == LAYER)
        .context("Weld did not carry custom normals")?;
    let layer = out.colors.remove(i);
    out.custom_normals = Some(if encoded {
        CustomNormals::Encoded(domain, vec![[0, 0]; layer.values.len()])
    } else {
        CustomNormals::Float(
            domain,
            layer
                .values
                .into_iter()
                .map(|[x, y, z, _]| Vec3::new(x, y, z).normalize_or_zero().to_array())
                .collect(),
        )
    });
    Ok(out)
}

fn connected(
    mesh: &Mesh,
    selection: &[bool],
    distance: f32,
    loose_only: bool,
) -> Vec<(usize, usize)> {
    let mut used = vec![false; if loose_only { mesh.edges.len() } else { 0 }];
    if loose_only {
        for &edge in &mesh.corner_edges {
            if let Some(u) = used.get_mut(edge as usize) {
                *u = true;
            }
        }
    }
    let mut roots: Vec<_> = (0..mesh.positions.len()).collect();
    fn root(roots: &mut [usize], mut v: usize) -> usize {
        while roots[v] != v {
            roots[v] = roots[roots[v]];
            v = roots[v];
        }
        v
    }
    let distance2 = distance * distance;
    let mut centers: Vec<_> = mesh.positions.iter().copied().map(Vec3::from).collect();
    let mut size = vec![1; centers.len()];
    for (e, &[a, b]) in mesh.edges.iter().enumerate() {
        if used.get(e) == Some(&true) {
            continue;
        }
        let a = root(&mut roots, a as usize);
        let b = root(&mut roots, b as usize);
        if a == b || !selection[a] || !selection[b] {
            continue;
        }
        let (a, b) = (a.min(b), a.max(b));
        if centers[a].distance_squared(centers[b]) <= distance2 {
            centers[a] = centers[a].lerp(centers[b], size[b] as f32 / (size[a] + size[b]) as f32);
            size[a] += size[b];
            roots[b] = a;
        }
    }
    (0..roots.len())
        .filter_map(|i| {
            let target = root(&mut roots, i);
            (i != target).then_some((i, target))
        })
        .collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_modifiers_weld_connected_updates_cluster_center() {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [2., 0., 0.]].into(),
            edges: vec![[0, 1], [1, 2]].into(),
            ..Default::default()
        };
        assert_eq!(connected(&mesh, &[true; 3], 1.1, false), [(1, 0)]);
        assert_eq!(connected(&mesh, &[true; 3], 1.6, false), [(1, 0), (2, 0)]);
    }
}
