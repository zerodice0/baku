use super::{Remap, original_cage};
use crate::blend_bridge::eval::{charge, nodes_mesh::NodesContext};
use anyhow::{Context, Result, ensure};
use ba_blend::{
    Blend,
    mesh::Mesh,
    scene::{ModifierSummary, Object},
};
use glam::Vec3;

pub(super) fn apply(
    file: &Blend<'_>,
    _: &Object,
    m: &ModifierSummary,
    mesh: &Mesh,
    _: &NodesContext<'_>,
    budget: &mut usize,
    _: bool,
) -> Result<Mesh> {
    let raw = file.get(m.old).context("missing triangulation settings")?;
    construct(
        mesh,
        raw.int("min_vertices").max(4) as usize,
        raw.int("quad_method"),
        raw.int("ngon_method"),
        raw.int("flag") & 2 != 0,
        budget,
    )
}

pub(in crate::blend_bridge::eval) fn construct(
    mesh: &Mesh,
    min: usize,
    quad: i64,
    ngon: i64,
    keep_normals: bool,
    budget: &mut usize,
) -> Result<Mesh> {
    ensure!(
        (0..=4).contains(&quad) && (0..=1).contains(&ngon),
        "invalid triangulation method"
    );
    let mesh = original_cage(mesh)?;
    charge(
        budget,
        mesh.positions
            .len()
            .saturating_add(mesh.corner_verts.len().saturating_mul(3)),
    )?;
    let mut remap = Remap {
        point: (0..mesh.positions.len()).collect(),
        ..Default::default()
    };
    let mut out = Mesh {
        positions: mesh.positions.clone(),
        edges: mesh.edges.clone(),
        face_offsets: vec![0],
        ..Default::default()
    };
    let mut tess = Vec::new();
    for (f, w) in mesh.face_offsets.windows(2).enumerate() {
        let (start, end) = (w[0] as usize, w[1] as usize);
        let vs = &mesh.corner_verts[start..end];
        let n = end - start;
        let point = |i: usize| mesh.positions[vs[i] as usize];
        if n < min {
            remap.face(&mut out, f, (start..end).map(|c| (mesh.corner_verts[c], c)));
            continue;
        }
        tess.clear();
        if n == 4 {
            tess.extend(split_quad([point(0), point(1), point(2), point(3)], quad));
        } else {
            crate::triangulate::checked_triangles(n, point, &mut tess)?;
            if ngon == 0 {
                beautify(&mut tess, point, budget)?;
            }
        }
        for &t in &tess {
            remap.face(&mut out, f, t.map(|i| (vs[i], start + i)));
        }
    }
    remap.edges(&mesh, &mut out)?;
    remap.attributes(&mesh, &mut out);
    if !keep_normals {
        out.custom_normals = None;
    }
    Ok(out)
}

fn cost(a: Vec3, b: Vec3, c: Vec3) -> f32 {
    let area = (b - a).cross(c - a).length();
    if area > 0. {
        ((b - a).length_squared() + (c - b).length_squared() + (a - c).length_squared()) / area
    } else {
        f32::INFINITY
    }
}

pub(in crate::blend_bridge::eval) fn split_quad(
    points: [[f32; 3]; 4],
    method: i64,
) -> [[usize; 3]; 2] {
    let [a, b, c, d] = points.map(Vec3::from);
    let first = match method {
        1 => true,
        2 => false,
        3 => a.distance_squared(c) < b.distance_squared(d),
        4 => a.distance_squared(c) > b.distance_squared(d),
        _ => {
            let n = (c - a).cross(d - b);
            let valid = |a: Vec3, b: Vec3, c: Vec3| (b - a).cross(c - a).dot(n) > 0.;
            (valid(a, b, c) && valid(a, c, d))
                && (!(valid(b, c, d) && valid(b, d, a))
                    || cost(a, b, c) + cost(a, c, d) < cost(b, c, d) + cost(b, d, a))
        }
    };
    if first {
        [[0, 1, 2], [0, 2, 3]]
    } else {
        [[1, 2, 3], [1, 3, 0]]
    }
}

pub(in crate::blend_bridge::eval) fn beautify(
    tris: &mut [[usize; 3]],
    point: impl Fn(usize) -> [f32; 3],
    budget: &mut usize,
) -> Result<()> {
    use std::collections::BTreeMap;
    if tris.len() < 2 {
        return Ok(());
    }
    let point = |i| Vec3::from(point(i));
    let mut edges = BTreeMap::new();
    for _ in 0..tris.len() {
        charge(budget, 3 * tris.len())?;
        edges.clear();
        for (i, &t) in tris.iter().enumerate() {
            for k in 0..3 {
                edges.insert((t[k], t[(k + 1) % 3]), (i, t[(k + 2) % 3]));
            }
        }
        let mut best = None;
        let mut improvement = 1e-6;
        for (&(a, b), &(i, c)) in &edges {
            if a > b {
                continue;
            }
            let Some(&(j, d)) = edges.get(&(b, a)) else {
                continue;
            };
            let [pa, pb, pc, pd] = [a, b, c, d].map(point);
            let n = (pb - pa).cross(pc - pa) + (pa - pb).cross(pd - pb);
            if (pd - pc).cross(pb - pc).dot(n) <= 0. || (pc - pd).cross(pa - pd).dot(n) <= 0. {
                continue;
            }
            let delta = cost(pa, pb, pc) + cost(pb, pa, pd) - cost(pc, pd, pb) - cost(pd, pc, pa);
            if delta > improvement {
                improvement = delta;
                best = Some((i, j, [c, d, b], [d, c, a]));
            }
        }
        let Some((i, j, first, second)) = best else {
            break;
        };
        tris[i] = first;
        tris[j] = second;
    }
    Ok(())
}
