//! Topology-only plan for a standalone, non-welding Array or Mirror.
use super::super::{ExtraLayers, Step, charge};
use crate::blend_bridge::shared_plan::SharedPlans;
use anyhow::{Result, ensure};
use ba_blend::mesh::{Mesh, MeshDomain, gather_layers};
use ba_geonodes_gpu::{Direction, Modifier};
use glam::{Mat4, Vec3};
use rustc_hash::FxHashMap;
use std::sync::Arc;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Winding {
    Forward,
    Reverse,
    Reflect,
}

impl Winding {
    fn append<T: Copy>(self, face: &[T], out: &mut Vec<T>) {
        match self {
            Self::Forward => out.extend_from_slice(face),
            Self::Reverse => out.extend(face.iter().rev().copied()),
            Self::Reflect => {
                out.push(face[0]);
                out.extend(face[1..].iter().rev().copied());
            }
        }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
struct Layout {
    points: usize,
    copies: usize,
    winding: Winding,
}

struct PlanKey {
    layout: Layout,
    offsets: Vec<i32>,
    corners: Vec<i32>,
    edges: Vec<[i32; 2]>,
    corner_edges: Vec<i32>,
}

#[derive(Clone, Default)]
struct Plan {
    offsets: Vec<i32>,
    corners: Vec<i32>,
    edges: Vec<[i32; 2]>,
    corner_edges: Vec<i32>,
}

static PLANS: SharedPlans<PlanKey, Option<Arc<Plan>>> = SharedPlans::new(32 << 20, 16);

fn checked_domain(mesh: &Mesh) -> bool {
    mesh.face_offsets.first() == Some(&0)
        && mesh.face_offsets.last().map(|&x| x as usize) == Some(mesh.corner_verts.len())
        && mesh.face_offsets.windows(2).all(|w| w[1] >= w[0] && w[1] - w[0] >= 3)
        && mesh.corner_verts.iter().all(|&v| (v as usize) < mesh.positions.len())
}

fn compile(mesh: &Mesh, layout: &Layout) -> Option<Plan> {
    if !checked_domain(mesh) {
        return None;
    }
    let copies = layout.copies;
    let loops = mesh.corner_verts.len();
    let faces = mesh.face_count();
    let edges = mesh.edges.len();
    if mesh.edges.iter().flatten().any(|&v| v as usize >= layout.points) {
        return None;
    }
    let edge_key = |a: i32, b: i32| (a.min(b), a.max(b));
    let mut reconstructed = Vec::new();
    let authored = mesh.corner_edges.len() == loops
        && mesh.face_offsets.windows(2).all(|w| {
            let range = w[0] as usize..w[1] as usize;
            let verts = &mesh.corner_verts[range.clone()];
            verts.iter().zip(verts.iter().cycle().skip(1)).zip(&mesh.corner_edges[range])
                .all(|((&a, &b), &e)| mesh.edges.get(e as usize)
                    .is_some_and(|&[x, y]| (x, y) == (a, b) || (x, y) == (b, a)))
        });
    if !authored && edges != 0 {
        let mut lookup = FxHashMap::default();
        for (e, &[a, b]) in mesh.edges.iter().enumerate() {
            lookup.insert(edge_key(a, b), e as i32);
        }
        reconstructed.reserve(loops);
        'faces: for w in mesh.face_offsets.windows(2) {
            let face = &mesh.corner_verts[w[0] as usize..w[1] as usize];
            for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
                let Some(&e) = lookup.get(&edge_key(a, b)) else {
                    if layout.winding == Winding::Reflect {
                        return None;
                    }
                    // Array follows the generic builder when authored edges
                    // do not cover all faces: leave edge reconstruction lazy.
                    reconstructed.clear();
                    break 'faces;
                };
                reconstructed.push(e);
            }
        }
    }
    let base_edges = if authored { mesh.corner_edges.as_slice() } else { reconstructed.as_slice() };
    let has_edges = edges != 0 && base_edges.len() == loops;
    let mut plan = Plan {
        offsets: Vec::with_capacity(copies * faces + 1),
        corners: Vec::with_capacity(copies * loops),
        edges: Vec::with_capacity(if has_edges { copies * edges } else { 0 }),
        corner_edges: Vec::with_capacity(if has_edges { copies * loops } else { 0 }),
    };
    plan.offsets.push(0);
    for copy in 0..copies {
        let winding = if copy % 2 == 0 { Winding::Forward } else { layout.winding };
        let point = (copy * layout.points) as i32;
        let corner = (copy * loops) as i32;
        let edge = (copy * edges) as i32;
        let first = plan.corners.len();
        for w in mesh.face_offsets.windows(2) {
            let range = w[0] as usize..w[1] as usize;
            winding.append(&mesh.corner_verts[range.clone()], &mut plan.corners);
            if has_edges {
                let src = &base_edges[range];
                match winding {
                    Winding::Forward => plan.corner_edges.extend(src.iter().map(|&e| edge + e)),
                    Winding::Reverse => {
                        let (&last, head) = src.split_last().unwrap();
                        plan.corner_edges.extend(head.iter().rev().map(|&e| edge + e));
                        plan.corner_edges.push(edge + last);
                    }
                    Winding::Reflect => plan.corner_edges.extend(src.iter().rev().map(|&e| edge + e)),
                }
            }
        }
        for v in &mut plan.corners[first..] {
            *v += point;
        }
        plan.offsets.extend(mesh.face_offsets[1..].iter().map(|&o| o + corner));
        if has_edges {
            plan.edges.extend(mesh.edges.iter().map(|pair| pair.map(|v| v + point)));
        }
    }
    Some(plan)
}

fn plan(mesh: &Mesh, layout: Layout) -> Option<Plan> {
    let bytes = (mesh.face_offsets.len() + mesh.corner_verts.len()) * size_of::<i32>()
        + mesh.edges.len() * size_of::<[i32; 2]>();
    let output = (bytes + mesh.corner_verts.len() * size_of::<i32>()).saturating_mul(layout.copies);
    if (bytes + mesh.corner_edges.len() * size_of::<i32>()).saturating_add(output) >= 32 << 20 {
        return compile(mesh, &layout);
    }
    PLANS.get(
        |key| key.layout == layout && key.offsets == mesh.face_offsets
            && key.corners == mesh.corner_verts && key.edges == mesh.edges
            && key.corner_edges == mesh.corner_edges,
        || PlanKey {
            layout,
            offsets: mesh.face_offsets.to_vec(),
            corners: mesh.corner_verts.to_vec(),
            edges: mesh.edges.to_vec(),
            corner_edges: mesh.corner_edges.to_vec(),
        },
        || {
            let Some(plan) = compile(mesh, &layout) else { return (None, usize::MAX) };
            let bytes = size_of::<PlanKey>() + size_of::<Plan>()
                + (plan.offsets.capacity() + plan.corners.capacity() + plan.corner_edges.capacity()
                    + mesh.face_offsets.len() + mesh.corner_verts.len() + mesh.corner_edges.len()) * size_of::<i32>()
                + (plan.edges.capacity() + mesh.edges.len()) * size_of::<[i32; 2]>();
            (Some(Arc::new(plan)), bytes)
        },
    ).map(Arc::unwrap_or_clone)
}

fn duplicate<T: Clone>(source: &[T], copies: usize) -> Vec<T> {
    let mut out = Vec::with_capacity(source.len() * copies);
    for _ in 0..copies {
        out.extend_from_slice(source);
    }
    out
}

fn write_layers(
    source: &Mesh, result: &mut Mesh, copies: usize, winding: Winding, finite: bool,
    uv_offset: Option<[f32; 2]>,
) -> Result<()> {
    fn corners<T: Copy>(source: &[T], offsets: &[i32], copies: usize, winding: Winding) -> Vec<T> {
        if source.is_empty() || winding == Winding::Forward {
            return duplicate(source, copies);
        }
        let mut out = Vec::with_capacity(source.len() * copies);
        for copy in 0..copies {
            if copy % 2 == 0 {
                out.extend_from_slice(source);
            } else {
                for w in offsets.windows(2) {
                    winding.append(&source[w[0] as usize..w[1] as usize], &mut out);
                }
            }
        }
        out
    }
    fn layer<const N: usize>(in_values: &[[f32; N]], offsets: &[i32], domain: MeshDomain, copies: usize, winding: Winding) -> Vec<[f32; N]> {
        if domain == MeshDomain::Corner {
            corners(in_values, offsets, copies, winding)
        } else {
            duplicate(in_values, copies)
        }
    }

    let repeat_uvs = |base: &[[f32; 2]]| {
        let mut values = corners(base, &source.face_offsets, copies, winding);
        if let Some([u, v]) = uv_offset && (u != 0. || v != 0.) && !base.is_empty() {
            for (copy, chunk) in values.chunks_exact_mut(base.len()).enumerate().skip(1) {
                let du = u * copy as f32;
                let dv = v * copy as f32;
                for [x, y] in chunk {
                    *x += du;
                    *y += dv;
                }
            }
        }
        values
    };
    ensure!(source.uvs.is_empty() || source.uvs.len() == source.corner_verts.len(), "invalid UV domain");
    ensure!(!finite || source.uvs.iter().flatten().all(|v| v.is_finite()), "invalid evaluated UV domain");
    result.uvs = if copies == 1 {
        Arc::clone(&source.uvs)
    } else {
        repeat_uvs(&source.uvs).into()
    };
    let mut extra = ExtraLayers::from_mesh(source);
    extra.uv_maps.retain_mut(|(_, active, values)| {
        if *active {
            return true;
        }
        if finite && !values.iter().flatten().all(|v| v.is_finite()) {
            return false;
        }
        if copies > 1 {
            *values = repeat_uvs(values);
        }
        true
    });
    extra.float2_attrs.retain_mut(|(_, domain, values)| {
        if finite && !values.iter().flatten().all(|v| v.is_finite()) {
            return false;
        }
        if copies > 1 {
            *values = layer(values, &source.face_offsets, *domain, copies, winding);
        }
        true
    });
    extra.colors.retain_mut(|attr| {
        if finite && !attr.values.iter().flatten().all(|v| v.is_finite()) {
            return false;
        }
        if copies > 1 {
            attr.values = layer(&attr.values, &source.face_offsets, attr.domain, copies, winding);
        }
        true
    });
    if copies > 1 && !extra.weights.is_empty() {
        extra.weights = ba_blend::mesh::DeformWeights::from_rows(
        extra.weights.len().saturating_mul(copies),
        extra.weights.entry_count().saturating_mul(copies),
        |i, out| out.extend_from_slice(&extra.weights[i % extra.weights.len()]),
    );
    }
    extra.attach(result);
    let faces = source.face_count();
    if !source.layers.is_empty() {
        let each = |len: usize| duplicate(&(0..len).collect::<Vec<_>>(), copies);
        let corner_map = corners(
            &(0..source.corner_verts.len()).collect::<Vec<_>>(), &source.face_offsets, copies, winding,
        );
        result.layers = gather_layers(
            &source.layers, &each(source.positions.len()), &each(source.edges.len()), &each(faces), &corner_map,
        );
    }
    result.material_indices = (0..copies).flat_map(|_| {
        (0..faces).map(|f| source.material_indices.get(f).copied().unwrap_or(0).max(0))
    }).collect();
    result.sharp_face = (0..copies).flat_map(|_| {
        (0..faces).map(|f| source.sharp_face.get(f).copied().unwrap_or(false))
    }).collect();
    Ok(())
}

pub(in crate::blend_bridge::eval) fn evaluate(mesh: &Mesh, step: &Step, remaining: &mut usize) -> Result<Option<Mesh>> {
    evaluate_repeat(mesh, step, remaining, None)
}

pub(super) fn array_unmerged(mesh: &Mesh, array: ba_geonodes_gpu::Array, uv_offset: [f32; 2], remaining: &mut usize) -> Result<Option<Mesh>> {
    evaluate_repeat(mesh, &Step::Geometry(Modifier::Array(array), None), remaining, Some(uv_offset))
}

fn evaluate_repeat(mesh: &Mesh, step: &Step, remaining: &mut usize, array_uv_offset: Option<[f32; 2]>) -> Result<Option<Mesh>> {
    let points = mesh.positions.len();
    let loops = mesh.corner_verts.len();
    let (copies, winding, attr_winding, array, reflection) = match step {
        Step::Geometry(Modifier::Array(a), None) if a.merge.is_none() => {
            let winding = if array_uv_offset.is_none() && a.object.determinant() < 0. {
                Winding::Reverse
            } else {
                Winding::Forward
            };
            (a.count as usize, Winding::Forward, winding, Some(a), None)
        }
        Step::Reflection(matrix, None, _, None) => (2, Winding::Reflect, Winding::Reflect, None, Some(*matrix)),
        Step::Geometry(Modifier::Displace(d), None) if !matches!(d.direction, Direction::Normal) => {
            if !checked_domain(mesh) {
                return Ok(None);
            }
            charge(remaining, points.max(loops))?;
            let mut out = Mesh {
                positions: mesh.positions.clone(),
                corner_verts: mesh.corner_verts.clone(),
                face_offsets: mesh.face_offsets.clone(),
                old: mesh.old,
                ..Mesh::default()
            };
            d.apply_axis_cpu(&mut out.positions)?;
            write_layers(mesh, &mut out, 1, Winding::Forward, true, None)?;
            return Ok(Some(out));
        }
        _ => return Ok(None),
    };
    if points == 0 || (array_uv_offset.is_none() && mesh.sharp_edge.contains(&true)) {
        // Authored sharp-edge semantics also depend on selection and edge
        // merging; retain the general implementation for those streams.
        return Ok(None);
    }
    ensure!(copies != 0, "invalid expansion");
    let size = |n: usize| n.checked_mul(copies).is_some_and(|v| v <= i32::MAX as usize);
    if !size(points) || !size(loops) || !size(mesh.edges.len()) {
        return Ok(None);
    }
    let work = points.max(loops).saturating_mul(copies);
    ensure!(work <= *remaining, "scene modifier work limit");
    let transforms = array.map(|a| a.replication_transforms(mesh.positions.iter().copied().map(Vec3::from))).transpose()?;
    let winding = match &transforms {
        Some((true, _)) if array_uv_offset.is_none() => Winding::Reverse,
        _ => winding,
    };
    let Some(plan) = plan(mesh, Layout { points, copies, winding }) else { return Ok(None) };
    charge(remaining, work)?;
    let mut out = Mesh {
        positions: Vec::with_capacity(points * copies).into(),
        face_offsets: plan.offsets.into(),
        corner_verts: plan.corners.into(),
        edges: plan.edges.into(),
        corner_edges: plan.corner_edges.into(),
        old: mesh.old,
        ..Mesh::default()
    };
    let transformed = |x: Mat4, p: [f32; 3]| x * Vec3::from(p).extend(1.);
    if let Some((_, xforms)) = transforms {
        for x in xforms {
            out.positions.extend(mesh.positions.iter().map(|&p| transformed(x, p).truncate().to_array()));
        }
    } else if let Some(x) = reflection {
        out.positions.extend_from_slice(&mesh.positions);
        for &p in &mesh.positions {
            let q = transformed(x, p);
            ensure!(q.is_finite(), "invalid reflected point");
            out.positions.push(q.truncate().to_array());
        }
    }
    write_layers(mesh, &mut out, copies, attr_winding, reflection.is_none(), array_uv_offset)?;
    if array_uv_offset.is_some() {
        if out.vertex_groups.is_empty() {
            out.vertex_groups.clone_from(&mesh.vertex_groups);
        }
        out.crease_vertices = duplicate(&mesh.crease_vertices, copies).into();
        if out.edges.len() == mesh.edges.len() * copies {
            out.crease_edges = duplicate(&mesh.crease_edges, copies).into();
            out.sharp_edge = duplicate(&mesh.sharp_edge, copies).into();
        }
    }
    Ok(Some(out))
}
