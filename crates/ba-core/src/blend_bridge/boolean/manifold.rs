use super::{Operation, exact::{Output, joined_parts, needs_gather, transfer_attributes}, solver_pool};
use super::super::{charge, gn_distribute, mesh_nodes::{Domain,Geo}};
use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh;
use glam::Vec3;
use manifold_rust::{
    csg_tree::CsgNode, edge_op, impl_mesh::ManifoldImpl, linalg, manifold::Manifold,
    types::{Error, Halfedge, MeshGL, OpType, Relation, TriRef},
};
use rayon::prelude::*;
use rustc_hash::FxHashMap;
use std::{borrow::Cow,sync::{Arc,Mutex}};
use crate::blend_bridge::exact_geometry::BooleanTrace;

#[derive(Default)]
pub(in crate::blend_bridge) struct ImportCache(Mutex<Option<(blake3::Hash,Arc<Manifold>)>>);

impl ImportCache {
    pub(in crate::blend_bridge) fn clear(&self) {
        *self.0.lock().unwrap_or_else(|e|e.into_inner()) = None;
    }

    fn target(&self, p: TriangleColumns<'_>, import: impl FnOnce() -> Manifold) -> Arc<Manifold> {
        // Hash only the column data that the importer reads. Material or
        // generic attribute edits do not invalidate the prepared solid.
        let mut perf = BooleanTrace::start();
        let mut hash = blake3::Hasher::new();
        let mut column = |bytes: &[u8]| {
            hash.update(&(bytes.len() as u64).to_le_bytes());
            hash.update(bytes);
        };
        column(bytemuck::cast_slice(p.positions));
        column(bytemuck::cast_slice(p.face_offsets));
        column(bytemuck::cast_slice(p.corner_verts));
        column(bytemuck::cast_slice(p.corner_edges));
        column(bytemuck::cast_slice(p.edges));
        let key = hash.finalize();
        {
            let mut entry = self.0.lock().unwrap_or_else(|e|e.into_inner());
            if let Some((old,solid)) = &*entry && *old==key {
                perf.phase("manifold target import cache hit");
                return Arc::clone(solid);
            }
            *entry = None;
        }
        let solid = Arc::new(import());
        if solid.status()==Error::NoError {
            *self.0.lock().unwrap_or_else(|e|e.into_inner()) = Some((key,Arc::clone(&solid)));
        }
        solid
    }
}

pub(super) fn apply(
    parts: &[&Geo], op: Operation, mark_intersection: bool, budget: &mut usize,
    cache: Option<&ImportCache>,
) -> Result<Output> {
    let empty = |materials| Output {
        geo: Geo {materials,..Geo::default()}, intersecting: Vec::new(), face_source: Vec::new()
    };
    let Some(first) = parts.first() else { return Ok(empty(Vec::new())); };
    let mut perf = BooleanTrace::start();
    charge(budget, parts.iter().map(|p| p.corner_verts.len()+p.positions.len()).sum())?;
    let mut face_offsets = Vec::with_capacity(parts.len()+1);
    let mut vert_offsets = Vec::with_capacity(parts.len()+1);
    face_offsets.push(0);
    vert_offsets.push(0);
    for p in parts {
        face_offsets.push(face_offsets.last().copied().unwrap()+p.face_count());
        vert_offsets.push(vert_offsets.last().copied().unwrap()+p.positions.len());
    }
    let face_count = face_offsets.last().copied().unwrap();
    let face_ends = &face_offsets[1..];
    let pool = (parts.len()>4 || face_count>=1024).then(solver_pool).flatten();
    let solids = if let [a, b] = parts {
        let (a,b) = (SolidInput::prepare(a,0,0)?,SolidInput::prepare(b,face_offsets[1],1)?);
        let target = || {
            if let SolidInput::Triangles(p,..) = &a
                && let Some(cache) = cache.filter(|_| op!=Operation::Union
                    && (128..=1_048_576).contains(&p.face_count())
                    && p.positions.len()<=p.face_count())
            {
                cache.target(*p, || a.import())
            } else { Arc::new(a.import()) }
        };
        let cutter = || Arc::new(b.import());
        // Original IDs come from the ordered input, not the import jobs.
        let (a,b) = if let Some(pool) = pool {
            pool.install(move || rayon::join(target,cutter))
        } else {
            (target(),cutter())
        };
        vec![a,b]
    } else {
        parts.iter().enumerate().map(|(i,p)| Ok(Arc::new(SolidInput::prepare(p,face_offsets[i],i)?.import())))
            .collect::<Result<Vec<_>>>()?
    };
    perf.phase("manifold import");
    let cut = (parts.len() == 2 && op == Operation::Difference).then(|| plane_cut(parts[1])).flatten();
    let cap_face = face_ends[0];
    let profile = perf.enabled();
    let solve = move || {
        let invalid = solids.iter().any(|m| m.status() != Error::NoError);
        let mut plane = false;
        let solid = if invalid {
            if solids.len() != 2 || op != Operation::Difference || solids[0].status() != Error::NoError {
                return None;
            }
            let (n, offset) = cut?;
            plane = true;
            solids[0].trim_by_plane(linalg::Vec3::new(n.x.into(), n.y.into(), n.z.into()), offset.into())
        } else {
            let op = match op {
                Operation::Intersect => OpType::Intersect,
                Operation::Union => OpType::Add,
                Operation::Difference => OpType::Subtract,
            };
            match solids.as_slice() {
                [a,b] if op != OpType::Add || a.bounding_box().does_overlap_box(&b.bounding_box()) => {
                    if profile && manifold_rust::types::BooleanConfig::default_engine()==manifold_rust::types::BooleanEngine::Exact {
                        profile_kernel(a,b,op)
                    } else { a.boolean(b,op) }
                }
                [_] => Arc::unwrap_or_clone(solids.into_iter().next().unwrap()),
                _ => {
                    // The convenience BatchBoolean on the Rust wrapper folds
                    // left. Blender evaluates a CSG tree and unions cutters
                    // together before subtracting them from the target.
                    let children = solids.into_iter().map(|s| CsgNode::leaf(Arc::unwrap_or_clone(s).into_impl())).collect();
                    Manifold::from_impl(CsgNode::op_n(op,children).evaluate())
                }
            }
        };
        (solid.status()==Error::NoError).then_some((solid,plane))
    };
    let solved = if let Some(pool) = pool { pool.install(solve) } else { solve() };
    perf.phase("manifold kernel");
    let Some((solid,plane)) = solved else { return Ok(empty(first.materials.clone())); };
    if solid.num_tri()==0 {
        return Ok(empty(attribute_source(parts,budget)?.materials.clone()));
    }
    charge(budget, 3*solid.num_vert()+3*solid.num_tri())?;
    let (mut mesh, face_source) = assemble(solid, face_count,plane.then_some(cap_face))?;
    perf.phase("manifold polygons");
    let joined = attribute_source(parts,budget)?;
    perf.phase("manifold join");
    if face_source.is_empty() { return Ok(empty(joined.materials.clone())); }
    output_edges(&mut mesh);
    perf.phase("manifold mesh edges");
    let mut geo = Geo {
        positions: mesh.positions.into_vec(),
        edges: mesh.edges.shared_vec().map(Into::into).unwrap_or_default(),
        corner_verts: mesh.corner_verts.shared_vec().map(Into::into).unwrap_or_default(),
        corner_edges: mesh.corner_edges.shared_vec().map(Into::into).unwrap_or_default(),
        face_offsets: mesh.face_offsets.shared_vec().map(Into::into).unwrap_or_default(),
        ..Geo::default()
    };
    let owner = |f| face_ends.partition_point(|&end| end <= f);
    let gathered = |domain| joined.attrs.iter().any(|a| a.domain==domain && needs_gather(a));
    let map_edges = gathered(Domain::Edge);
    let map_vertices = map_edges || gathered(Domain::Point) || gathered(Domain::Corner) || !joined.weights.is_empty();
    let mut vertex_sources = Vec::new();
    if map_vertices {
        vertex_sources.resize(geo.positions.len(),None);
        for (f, &source) in face_source.iter().enumerate() {
            let from = &joined.corner_verts[joined.face(source)];
            for &v in &geo.corner_verts[geo.face(f)] {
                let v = v as usize;
                if vertex_sources[v].is_none() {
                    vertex_sources[v] = from.iter().map(|&i| i as usize)
                        .find(|&i| joined.positions[i] == geo.positions[v]);
                }
            }
        }
    }
    let mut edge_sources = if map_edges { vec![None;geo.edges.len()] } else { Vec::new() };
    let marked_edges = if mark_intersection { geo.edges.len() } else { 0 };
    let mut edge_operand = vec![usize::MAX;marked_edges];
    let mut intersecting = vec![false;marked_edges];
    let pos = |v: i32| Vec3::from_array(geo.positions[v as usize]);
    let source_pos = |v: i32| Vec3::from_array(joined.positions[v as usize]);
    let scan_faces = if map_edges || mark_intersection { &face_source[..] } else { &[] };
    for (f, &source) in scan_faces.iter().enumerate() {
        let from = if map_edges { joined.face(source) } else { 0..0 };
        let to = geo.face(f);
        let operand = owner(source);
        for c in to.clone() {
            let edge = geo.corner_edges[c] as usize;
            if mark_intersection {
                if edge_operand[edge]!=usize::MAX { intersecting[edge] |= edge_operand[edge]!=operand; }
                else { edge_operand[edge] = operand; }
            }
            if !map_edges || edge_sources[edge].is_some() { continue; }
            let next = |i, r: &std::ops::Range<usize>| if i + 1 == r.end { r.start } else { i + 1 };
            let prev = |i, r: &std::ops::Range<usize>| if i == r.start { r.end - 1 } else { i - 1 };
            let (a,b) = (geo.corner_verts[c],geo.corner_verts[next(c,&to)]);
            let Some(src) = vertex_sources[a as usize] else { continue; };
            let Some(j) = from.clone().find(|&i| joined.corner_verts[i] as usize == src) else { continue; };
            let bsrc = vertex_sources[b as usize];
            let same_direction = |k: usize| {
                let p = pos(b)-pos(a);
                let q = source_pos(joined.corner_verts[k])-source_pos(src as i32);
                let length = p.length()*q.length();
                length == 0.0 || ((p.dot(q)/length).abs()-1.0).abs() <= 1e-5
            };
            let next = next(j,&from);
            let prev = prev(j,&from);
            let range = vert_offsets[operand]..vert_offsets[operand+1];
            let edge_corner = if bsrc == Some(joined.corner_verts[next] as usize)
                || (bsrc.is_none_or(|v| !range.contains(&v)) && same_direction(next))
            {
                Some(j)
            } else if bsrc == Some(joined.corner_verts[prev] as usize)
                || (bsrc.is_none() && same_direction(prev))
            {
                Some(prev)
            } else { None };
            edge_sources[edge] = edge_corner.map(|j| joined.corner_edges[j] as usize);
        }
    }
    let faces = if gathered(Domain::Face) || gathered(Domain::Corner) {
        face_source.iter().map(|&f| (f, op == Operation::Difference && owner(f) != 0)).collect()
    } else {
        Vec::new()
    };
    transfer_attributes(&joined, &mut geo, &faces, &vertex_sources, &edge_sources, true)?;
    perf.phase("manifold attributes");
    Ok(Output {geo, intersecting, face_source})
}

fn attribute_source<'a>(parts: &[&'a Geo],budget: &mut usize) -> Result<Cow<'a,Geo>> {
    // With no data to transfer, joining input topology would only create
    // columns that the output never reads. Keep the same join budget.
    if parts.len()>1 && parts.iter().all(|p| {
        p.attrs.is_empty() && p.weights.is_empty() && p.groups.is_empty()
            && p.materials.is_empty() && p.unmodeled.is_empty()
            && p.active_uv.is_none() && !p.custom_normals
    }) {
        let points = parts.iter().map(|p|p.positions.len()).sum::<usize>();
        let edges = parts.iter().map(|p|p.edges.len()).sum::<usize>();
        let corners = parts.iter().map(|p|p.corner_verts.len()).sum::<usize>();
        charge(budget,points.max(edges).max(corners))?;
        return Ok(Cow::Owned(Geo {complete:parts.iter().all(|p|p.complete),..Geo::default()}));
    }
    joined_parts(parts,budget)
}

fn output_edges(mesh: &mut Mesh) {
    let tables = if mesh.face_offsets.len()<=1000 {1} else {
        let threads = std::thread::available_parallelism().map_or(1,usize::from).min(8);
        1 << threads.ilog2()
    };
    let mut edges = super::OutputEdges::<()>::new(mesh.positions.len(),tables);
    mesh.corner_edges.resize(mesh.corner_verts.len(),0);
    let mut slots = if tables>1 {vec![0u8;mesh.corner_verts.len()]} else { Vec::new() };
    for w in mesh.face_offsets.windows(2) {
        let (start,end) = (w[0] as usize,w[1] as usize);
        let mut prev = end-1;
        for c in start..end {
            let (a,b) = (mesh.corner_verts[prev],mesh.corner_verts[c]);
            let (i,_) = edges.edge(a,b);
            mesh.corner_edges[prev] = i;
            if tables>1 { slots[prev] = (a.min(b) as usize&(tables-1)) as u8; }
            prev = c;
        }
    }
    let starts = edges.finish(mesh.edges.make_mut(), |()| {});
    for (edge,slot) in mesh.corner_edges.iter_mut().zip(slots) { *edge += starts[slot as usize]; }
}

fn profile_kernel(a: &Manifold,b: &Manifold,op: OpType) -> Manifold {
    use manifold_rust::{boolean_stage_progress as phase,boolean3::boolean_with_token_and_stage};
    let trace = Mutex::new(BooleanTrace::start());
    let sink = |mark| {
        let name = match mark {
            phase::AFTER_INTERSECT_PQ => "manifold intersect target edges",
            phase::AFTER_INTERSECT_QP => "manifold intersect cutter edges",
            phase::AFTER_WINDING_P => "manifold target winding",
            phase::AFTER_WINDING_Q => "manifold cutter winding",
            phase::AFTER_ASSEMBLY => "manifold assemble",
            phase::AFTER_TRIANGULATION => "manifold triangulation",
            phase::AFTER_REFERENCE => "manifold reference",
            phase::AFTER_SIMPLIFY => "manifold simplify",
            _ => unreachable!(),
        };
        trace.lock().unwrap().phase(name);
    };
    let result = boolean_with_token_and_stage(a.as_impl(),b.as_impl(),op,None,Some(&sink));
    trace.into_inner().unwrap().phase("manifold kernel finish");
    Manifold::from_impl(result)
}

#[derive(Clone, Copy)]
struct TriangleColumns<'a> {
    positions: &'a [[f32;3]],
    edges: &'a [[i32;2]],
    corner_verts: &'a [i32],
    corner_edges: &'a [i32],
    face_offsets: &'a [i32],
}

impl<'a> From<&'a Geo> for TriangleColumns<'a> {
    fn from(p: &'a Geo) -> Self {
        Self {positions:&p.positions,edges:&p.edges,corner_verts:&p.corner_verts,
              corner_edges:&p.corner_edges,face_offsets:&p.face_offsets}
    }
}

impl TriangleColumns<'_> {
    fn face_count(&self) -> usize { self.face_offsets.len().saturating_sub(1) }

    fn mesh_gl(&self,tri_verts: Vec<u32>,face_id: Vec<u32>,operand: usize) -> MeshGL {
        MeshGL {
            num_prop: 3,
            vert_properties: self.positions.iter().flatten().copied().collect(),
            run_index: vec![0,tri_verts.len() as u32],
            run_original_id: vec![operand as u32],
            face_id,
            tri_verts,
            ..Default::default()
        }
    }
}

enum SolidInput<'a> {
    Mesh(MeshGL),
    Triangles(TriangleColumns<'a>,usize,usize),
}

impl<'a> SolidInput<'a> {
    fn prepare(p: &'a Geo,face_start: usize,operand: usize) -> Result<Self> {
        let columns = TriangleColumns::from(p);
        if p.face_offsets.windows(2).all(|w| w[1]-w[0]==3) {
            return Ok(Self::Triangles(columns,face_start,operand));
        }
        let (triangles,source) = gn_distribute::corner_tris_with_faces(p)?;
        Ok(Self::Mesh(columns.mesh_gl(
            triangles.into_iter().flatten().map(|c| p.corner_verts[c] as u32).collect(),
            source.into_iter().map(|f| (face_start+f) as u32).collect(),operand,
        )))
    }

    fn import(self) -> Manifold {
        let mut trace = BooleanTrace::start();
        let mesh = match self {
            Self::Mesh(mesh) => mesh,
            Self::Triangles(p,face_start,operand) => {
                if let Some(paired) = paired_triangles(&p,face_start,operand) {
                    trace.phase("manifold triangle pairing");
                    return import_paired(paired,&mut trace);
                }
                p.mesh_gl(p.corner_verts.iter().map(|&v| v as u32).collect(),
                    (face_start..face_start+p.face_count()).map(|f| f as u32).collect(),operand)
            }
        };
        let solid = Manifold::from_mesh_gl(&mesh);
        trace.phase("manifold generic import");
        solid
    }
}

struct PairedInput {
    imp: ManifoldImpl,
    clean_topology: bool,
}

fn import_paired(PairedInput {mut imp,clean_topology}: PairedInput,trace: &mut BooleanTrace) -> Manifold {
    // Same post-pairing pipeline as a single-precision MeshGL import. Only
    // its final cleanup needs vertex normals, computed after topology edits.
    imp.calculate_bbox();
    imp.set_epsilon(f64::from(MeshGL::default().tolerance), true);
    prepare_face_normals(&mut imp);
    trace.phase("manifold import normals and coplanar");
    if clean_topology {
        edge_op::collapse_short_edges(&mut imp,0);
        edge_op::swap_degenerates(&mut imp,0);
        manifold_rust::face_op::calculate_vert_normals(&mut imp);
    } else {
        edge_op::remove_degenerates(&mut imp,0);
    }
    imp.remove_unreferenced_verts();
    trace.phase("manifold import degenerate cleanup");
    if imp.num_tri() >= 32_768 {
        sort_paired_geometry(&mut imp);
    } else {
        imp.sort_geometry();
    }
    trace.phase("manifold import sort and BVH");
    Manifold::from_impl(imp)
}

// Adapted from manifold-rust `sort::sort_geometry` (Apache-2.0;
// Copyright 2026 Lars Brubaker). The paired importer has no property or
// tangent columns. Use the same Morton order, but sort the packed key and
// original face together rather than looking up a second array on every
// comparison. Rayon splits the boxes and keys directly into their columns.
fn sort_paired_geometry(imp: &mut ManifoldImpl) {
    use manifold_rust::{collider::Collider, sort, types::Box as BBox};

    let mut boxes = Vec::new();
    let mut order = Vec::new();
    imp.halfedge.par_chunks_exact(3).enumerate().map(|(i,triangle)| {
        let mut bounds = BBox::default();
        let mut center = linalg::Vec3::new(0.0,0.0,0.0);
        let code = if triangle[0].paired_halfedge<0 {
            u32::MAX
        } else {
            for edge in triangle {
                let pos = imp.vert_pos[edge.start_vert as usize];
                center = center+pos;
                bounds.union_point(pos);
            }
            sort::morton_code(center/3.0,&imp.bbox)
        };
        (bounds,(u64::from(code)<<32)|i as u64)
    }).unzip_into_vecs(&mut boxes,&mut order);
    order.par_sort_unstable();
    order.truncate(order.partition_point(|&key| key>>32 != u64::from(u32::MAX)));
    let mut face_permutation = Vec::new();
    let mut codes = Vec::new();
    order.par_iter().map(|&key| (key as u32 as usize,(key>>32) as u32))
        .unzip_into_vecs(&mut face_permutation,&mut codes);
    drop(order);

    sort::sort_verts(imp);
    sort::gather_faces(imp,&face_permutation);
    if imp.num_tri()>0 {
        let boxes = face_permutation.par_iter().map(|&i| boxes[i]).collect();
        imp.collider = Collider::new(boxes,codes);
    }
}

/// Adapted from the face-only part of manifold-rust
/// `face_op::set_normals_and_coplanar` (Apache-2.0; Copyright 2026 Lars Brubaker).
/// Paired import supplies every face and halfedge, so no
/// removed-face path is needed. Retain the stable area order for coplanar
/// expansion; vertex normals are calculated by `remove_degenerates`.
fn prepare_face_normals(imp: &mut ManifoldImpl) {
    use linalg::{Vec3,cross,dot,length2,normalize};
    use manifold_rust::types::next_halfedge;
    let (verts,edges,refs) = (&imp.vert_pos,&imp.halfedge,&mut imp.mesh_relation.tri_ref);
    let triangle_count = edges.len()/3;
    let normal_z = Vec3::new(0.0,0.0,1.0);
    let normal = |i: usize| {
        let v = verts[edges[3*i].start_vert as usize];
        let n = cross(verts[edges[3*i].end_vert as usize]-v,verts[edges[3*i+1].end_vert as usize]-v);
        let unit = normalize(n);
        (if unit.x.is_nan() { normal_z } else { unit },length2(n))
    };
    let (mut normals,areas): (Vec<_>,Vec<_>) = if triangle_count>=32_768 {
        let mut normals = Vec::new();
        let mut areas = Vec::new();
        (0..triangle_count).into_par_iter().map(normal).unzip_into_vecs(&mut normals,&mut areas);
        (normals,areas)
    } else {
        (0..triangle_count).map(normal).unzip()
    };
    let cmp = |a: usize, b: usize| areas[b].total_cmp(&areas[a]).then_with(||a.cmp(&b));
    let tolerance = imp.tolerance;
    let mut active = Vec::new();
    let priority: Vec<usize> = if triangle_count>=32_768 {
        // An initial face that cannot claim any neighbor can be left out
        // of the sort. During expansion its original area rank still
        // decides whether it has already claimed itself.
        active = (0..triangle_count).into_par_iter().map(|f| {
            let base = verts[edges[3*f].start_vert as usize];
            (3*f..3*f+3).any(|h| {
                let opposite = next_halfedge(edges[h].paired_halfedge) as usize;
                dot(verts[edges[opposite].end_vert as usize]-base,normals[f]).abs()<tolerance
            })
        }).collect();
        let mut priority: Vec<_> = (0..triangle_count).filter(|&i| active[i]).collect();
        priority.par_sort_unstable_by(|&a,&b|cmp(a,b));
        priority
    } else {
        let mut priority: Vec<_> = (0..triangle_count).collect();
        priority.sort_unstable_by(|&a,&b|cmp(a,b));
        priority
    };
    for r in refs.iter_mut() { r.coplanar_id = -1; }
    let mut pending = Vec::new();
    for face in priority {
        if refs[face].coplanar_id>=0 { continue; }
        refs[face].coplanar_id=face as i32;
        let base = verts[edges[3*face].start_vert as usize];
        let normal = normals[face];
        pending.extend(3*face..3*face+3);
        while let Some(h) = pending.pop() {
            let opposite = next_halfedge(edges[h].paired_halfedge) as usize;
            let neighbor = opposite/3;
            if refs[neighbor].coplanar_id>=0 { continue; }
            if !active.is_empty() && !active[neighbor] && cmp(neighbor,face).is_lt() {
                refs[neighbor].coplanar_id=neighbor as i32;
                continue;
            }
            let v = verts[edges[opposite].end_vert as usize];
            if dot(v-base,normal).abs()<tolerance {
                refs[neighbor].coplanar_id=face as i32;
                normals[neighbor]=normal;
                if pending.last()==Some(&(edges[opposite].paired_halfedge as usize)) {
                    pending.pop();
                } else {
                    pending.push(opposite);
                }
                pending.push(next_halfedge(opposite as i32) as usize);
            }
        }
    }
    for (i,r) in refs.iter_mut().enumerate() {
        if r.coplanar_id<0 { r.coplanar_id=i as i32; }
    }
    imp.face_normal = normals;
}

/// An ordinary closed triangle mesh already stores the halfedge pairing
/// in its corner-to-edge column. Verify that it is unambiguous before using
/// it instead of sorting all directed edges in the generic importer.
fn paired_triangles(mesh: &TriangleColumns<'_>, face_start: usize, operand: usize) -> Option<PairedInput> {
    let n = mesh.positions.len();
    let faces = mesh.face_count();
    let corners = mesh.corner_verts.len();
    if n<4 || faces<4 || corners>i32::MAX as usize
        || mesh.corner_edges.len()!=corners || mesh.edges.len()*2!=corners
        || mesh.face_offsets.first()!=Some(&0)
        || mesh.face_offsets.last()!=Some(&(corners as i32))
        || !mesh.face_offsets.windows(2).all(|w| w[1]-w[0]==3)
        || !mesh.positions.iter().flatten().all(|v| v.is_finite())
    {
        return None;
    }
    // Different mesh edge rows with equal endpoints must go through the
    // regular importer; it pairs them by vertex IDs, not by edge IDs.
    let mut head = vec![-1i32;n];
    let mut seen = Vec::with_capacity(mesh.edges.len());
    for (i,&[u,v]) in mesh.edges.iter().enumerate() {
        let (lo,hi) = (u.min(v),u.max(v));
        if lo<0 || lo==hi || hi as usize>=n { return None; }
        let first = &mut head[lo as usize];
        let mut e = *first;
        // Bound the local walk; the sort-based path is better for very
        // high valence and retains exactly the same pairing semantics.
        for _ in 0..32 {
            if e<0 { break; }
            let [a,b] = mesh.edges[e as usize];
            if a.max(b)==hi { return None; }
            e = seen[e as usize];
        }
        if e>=0 { return None; }
        seen.push(std::mem::replace(first,i as i32));
    }
    head.fill(-1);
    seen.fill(-1);
    let mut degree = vec![0u32;n];

    let mut imp = ManifoldImpl::new();
    imp.halfedge.reserve_exact(corners);
    for (i,&edge) in mesh.corner_edges.iter().enumerate() {
        let next = if i%3==2 {i-2} else {i+1};
        let a = mesh.corner_verts[i];
        let b = mesh.corner_verts[next];
        let &[u,v] = mesh.edges.get(edge as usize)?;
        if [a,b]!=[u,v] && [a,b]!=[v,u] { return None; }
        let first = &mut seen[edge as usize];
        let other = *first;
        if other<0 {
            *first = i as i32;
        } else {
            let h = &mut imp.halfedge[other as usize];
            let third = |i: usize| mesh.corner_verts[i/3*3+(i%3+2)%3];
            // Opposed coincident triangles are simplified by generic import.
            if h.paired_halfedge>=0 || h.start_vert!=b || third(i)==third(other as usize) {
                return None;
            }
            h.paired_halfedge = i as i32;
        }
        let v = a as usize;
        if degree[v]==0 { head[v]=i as i32; }
        degree[v] += 1;
        imp.halfedge.push(Halfedge { start_vert:a,end_vert:b,paired_halfedge:other,prop_vert:a });
    }
    if imp.halfedge.iter().any(|h| h.paired_halfedge<0) { return None; }
    drop(seen);

    // Paired corners and unique endpoint pairs already rule out duplicate
    // edges. Verify one link cycle per vertex to rule out pinches as well.
    // The standard cleanup must still run if several shells share a vertex.
    let one_cycle = |(&start,&n): (&i32,&u32)| {
        if n==0 { return true; }
        let mut h = start;
        for count in 1..=n {
            h = manifold_rust::types::next_halfedge(imp.halfedge[h as usize].paired_halfedge);
            if h==start { return count==n; }
        }
        false
    };
    let clean_topology = if faces>=32_768 {
        head.par_iter().zip(&degree).all(one_cycle)
    } else {
        head.iter().zip(&degree).all(one_cycle)
    };

    let mesh_id = Manifold::reserve_ids(1) as i32;
    let original_id = operand as i32;
    imp.mesh_relation.mesh_id_transform.insert(mesh_id,Relation {original_id,..Default::default()});
    imp.mesh_relation.tri_ref = (0..faces).map(|i| TriRef {
        mesh_id,original_id,face_id:(face_start+i) as i32,coplanar_id:i as i32,
    }).collect();
    imp.vert_pos = mesh.positions.iter().map(|&[x,y,z]| linalg::Vec3::new(x.into(),y.into(),z.into())).collect();
    Some(PairedInput {imp,clean_topology})
}

fn plane_cut(mesh: &Geo) -> Option<(Vec3, f32)> {
    if mesh.face_count() != 1 || mesh.positions.len() != 4 || mesh.corner_verts.len() != 4 { return None; }
    let p = |i: usize| Vec3::from_array(mesh.positions[mesh.corner_verts[i] as usize]);
    let (a, b, c, d) = (p(0), p(1), p(2), p(3));
    let first = (b-a).cross(c-a).normalize_or_zero();
    let second = (c-a).cross(d-a).normalize_or_zero();
    let near = |a: f32, b: f32| (a-b).abs() <= a.abs().max(b.abs())*1e-5;
    first.to_array().into_iter().zip(second.to_array()).all(|(a,b)| near(a,b))
        .then_some((first, first.dot(a)))
}

fn assemble(solid: Manifold, faces: usize, cap: Option<usize>) -> Result<(Mesh, Vec<usize>)> {
    // There are no Manifold vertex properties. Assemble from geometric
    // halfedges directly instead of writing a second complete MeshGL.
    let mut imp = solid.into_impl();
    let (n,nt) = (imp.vert_pos.len(),imp.halfedge.len()/3);
    let relation = &imp.mesh_relation;
    let refs = &relation.tri_ref;
    let verts = |t: usize| std::array::from_fn(|i| imp.halfedge[3*t+i].start_vert);
    const END: u32 = u32::MAX;
    let mut head = vec![END;faces];
    let mut next = vec![END;nt];
    for t in (0..nt).rev() {
        let [a,b,c] = verts(t);
        if a == b || b == c || c == a || a.min(b).min(c)<0 || a.max(b).max(c) as usize>=n { continue; }
        let f = refs.get(t).map_or(0,|r| {
            if let Some(cap) = cap
                && relation.mesh_id_transform.get(&r.mesh_id).is_some_and(|rel| rel.original_id>0)
            { cap } else if r.face_id>=0 { r.face_id as usize } else {r.coplanar_id as usize}
        });
        ensure!(f < faces,"invalid Boolean face source");
        next[t] = std::mem::replace(&mut head[f],t as u32);
    }
    let mut mesh = Mesh::default();
    let mut sources = Vec::with_capacity(nt);
    let mut group = Vec::new();
    let mut indices = Vec::new();
    mesh.corner_verts.reserve(3*nt);
    mesh.face_offsets.reserve(nt+1);
    mesh.face_offsets.push(0);
    let mut polygons = false;
    for (f,first) in head.into_iter().enumerate() {
        if first == END { continue; }
        let first = first as usize;
        if next[first] == END {
            mesh.corner_verts.extend(verts(first));
            mesh.face_offsets.push(mesh.corner_verts.len() as i32);
            sources.push(f);
        } else {
            indices.clear();
            indices.extend(std::iter::successors(Some(first), |&t| (next[t]!=END).then_some(next[t] as usize)));
            // MeshGL sorts by run. Only triangles with the same source face
            // ever need to be sorted relative to one another here.
            if relation.original_id<0 && !refs.is_empty() {
                indices.sort_unstable_by_key(|&t| (refs[t].original_id,refs[t].mesh_id,t));
            }
            group.extend(indices.iter().map(|&t| verts(t).to_vec()));
            merge_faces(&mut group);
            for face in group.drain(..).filter(|r| !r.is_empty()) {
                polygons |= face.len()>3;
                mesh.corner_verts.extend(face);
                mesh.face_offsets.push(mesh.corner_verts.len() as i32);
                sources.push(f);
            }
        }
    }
    drop(next);
    let positions = std::mem::take(&mut imp.vert_pos);
    drop(imp);
    let co = |v: linalg::Vec3| [v.x as f32,v.y as f32,v.z as f32];
    if !polygons {
        mesh.positions = positions.into_iter().map(co).collect();
        if sources.is_empty() { mesh.face_offsets.clear(); }
        return Ok((mesh,sources));
    }

    // A vertex is redundant only when every incident polygon has the same
    // two neighbors with reversed winding, and the two edges are collinear.
    let mut neighbors = vec![[-1i32; 2]; n];
    let mut dissolve = vec![false; n];
    let rings = || mesh.face_offsets.windows(2).map(|w| &mesh.corner_verts[w[0] as usize..w[1] as usize]);
    for ring in rings() {
        for (c, &v) in ring.iter().enumerate() {
            let v = v as usize;
            let next = ring[(c+1)%ring.len()];
            let prev = ring[(c+ring.len()-1)%ring.len()];
            if neighbors[v][0] == -1 {
                neighbors[v] = [prev, next];
                dissolve[v] = ring.len() > 3;
            } else if ring.len() <= 3 || neighbors[v] != [next,prev] {
                dissolve[v] = false;
            }
        }
    }
    for ring in rings() {
        if ring.iter().filter(|&&v| !dissolve[v as usize]).count() < 3 {
            for &v in ring { dissolve[v as usize] = false; }
        }
    }
    let pos = |v: usize| Vec3::from_array(co(positions[v]));
    let mut remap = vec![-1i32; n];
    mesh.positions.reserve(n);
    for (v, drop) in dissolve.into_iter().enumerate() {
        if drop {
            let [a,b] = neighbors[v].map(|i| pos(i as usize));
            let p = pos(v);
            let cos = (p-a).normalize_or_zero().dot((b-p).normalize_or_zero());
            if (cos-1.0).abs() < 1e-4 { continue; }
        }
        remap[v] = mesh.positions.len() as i32;
        mesh.positions.push(co(positions[v]));
    }
    let mut read = 0;
    let mut write = 0;
    for end in &mut mesh.face_offsets[1..] {
        while read < *end as usize {
            let v = remap[mesh.corner_verts[read] as usize];
            if v >= 0 {
                mesh.corner_verts[write] = v;
                write += 1;
            }
            read += 1;
        }
        *end = write as i32;
    }
    mesh.corner_verts.truncate(write);
    if sources.is_empty() { mesh.face_offsets.clear(); }
    Ok((mesh, sources))
}

fn merge_faces(group: &mut [Vec<i32>]) {
    if group.len() <= 1 { return; }
    if let [a,b] = group {
        for i in 0..3 {
            let (v,w) = (a[i], a[(i+1)%3]);
            if let Some(j) = (0..3).find(|&j| b[j] == w && b[(j+1)%3] == v) {
                let (p,q) = (a[(i+2)%3], b[(j+2)%3]);
                if p != q {
                    a.clear();
                    a.extend([w,p,v,q]);
                    b.clear();
                }
                break;
            }
        }
        return;
    }
    let mut halfedges = FxHashMap::default();
    let mut shared = Vec::new();
    for (f, ring) in group.iter().enumerate() {
        for (c, &a) in ring.iter().enumerate() {
            let b = ring[(c+1)%3];
            if let Some(&g) = halfedges.get(&(b,a)) {
                shared.push(if a < b {(f,g,a,b)} else {(g,f,b,a)});
            }
            halfedges.insert((a,b),f);
        }
    }
    let mut parent: Vec<_> = (0..group.len()).collect();
    let root = |parent: &mut [usize], mut f: usize| {
        while parent[f] != f {
            parent[f] = parent[parent[f]];
            f = parent[f];
        }
        f
    };
    for (f,g,a,b) in shared {
        let (f,g) = (root(&mut parent,f),root(&mut parent,g));
        if f == g || group[f].iter().any(|v| *v != a && *v != b && group[g].contains(v)) { continue; }
        let pos = |ring: &[i32], a, b| ring.iter().enumerate().find_map(|(i, &v)|
            (v == a && ring[(i+1)%ring.len()] == b).then_some(i));
        let Some(i) = pos(&group[f],a,b) else {continue;};
        let Some(j) = pos(&group[g],b,a) else {continue;};
        let mut row = std::mem::take(&mut group[g]);
        let len = row.len();
        row.rotate_left((j+2)%len);
        row.truncate(len-2);
        let next = (i+1)%group[f].len();
        group[f].splice(next..next,row);
        parent[g] = f;
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use super::super::super::stack_geometry;

    #[test]
    fn polygon_output_keeps_edge_order_on_a_high_valence_fan() -> Result<()> {
        let mut mesh = Mesh {
            positions: vec![[0.0;3];41].into(),
            ..Default::default()
        };
        mesh.face_offsets.push(0);
        for i in (1..40).chain((1..40).rev()) {
            mesh.corner_verts.extend([0,i,i+1]);
            mesh.face_offsets.push(mesh.corner_verts.len() as i32);
        }
        let mut expected = mesh.clone();
        stack_geometry::calc_edges(&mut expected)?;
        output_edges(&mut mesh);
        assert_eq!(mesh.edges,expected.edges);
        assert_eq!(mesh.corner_edges,expected.corner_edges);
        Ok(())
    }

    #[test]
    fn paired_coplanar_init_keeps_the_first_equal_area_seed() {
        let mut mesh = Mesh {
            positions: vec![[0.,0.,0.],[1.,0.,0.],[1.,1.,0.],[0.,1.,0.],
                            [0.,0.,1.],[1.,0.,1.],[1.,1.,1.],[0.,1.,1.]].into(),
            face_offsets: (0..=12).map(|i| 3*i).collect(),
            ..Default::default()
        };
        for [a,b,c,d] in [[0,3,2,1],[4,5,6,7],[0,1,5,4],[1,2,6,5],[2,3,7,6],[3,0,4,7]] {
            mesh.corner_verts.extend([a,b,c,a,c,d]);
        }
        output_edges(&mut mesh);
        let cols = TriangleColumns {
            positions:&mesh.positions, edges:&mesh.edges, corner_verts:&mesh.corner_verts,
            corner_edges:&mesh.corner_edges, face_offsets:&mesh.face_offsets,
        };
        let PairedInput {mut imp,..} = paired_triangles(&cols,0,0).expect("closed triangulated cube");
        imp.calculate_bbox();
        imp.set_epsilon(f64::from(MeshGL::default().tolerance),true);
        prepare_face_normals(&mut imp);
        let groups: Vec<_> = imp.mesh_relation.tri_ref.iter().map(|r| r.coplanar_id).collect();
        assert_eq!(groups,[0,0,2,2,4,4,6,6,8,8,10,10]);
    }

    #[test]
    fn paired_import_splits_two_closed_fans_at_one_vertex() {
        let mut mesh = Mesh {
            positions: vec![[0.,0.,0.],[1.,0.,0.],[0.,1.,0.],[0.,0.,1.],
                            [-1.,0.,0.],[0.,-1.,0.],[0.,0.,-1.]].into(),
            corner_verts: vec![0,2,1,0,1,3,1,2,3,2,0,3, 0,4,5,0,6,4,4,6,5,5,6,0].into(),
            face_offsets: (0..=8).map(|i| 3*i).collect(),
            ..Default::default()
        };
        output_edges(&mut mesh);
        let cols = TriangleColumns {
            positions:&mesh.positions,edges:&mesh.edges,corner_verts:&mesh.corner_verts,
            corner_edges:&mesh.corner_edges,face_offsets:&mesh.face_offsets,
        };
        let paired = paired_triangles(&cols,0,0).expect("two closed edge-paired fans");
        let solid = import_paired(paired,&mut BooleanTrace::start());
        assert_eq!(solid.num_vert(),8);
        assert_eq!(solid.num_tri(),8);
    }

    #[test]
    fn paired_import_preserves_manifold_geometry_and_face_ids() -> Result<()> {
        let mut mesh = Mesh {
            positions: vec![[0.,0.,0.],[1.,0.,0.],[0.,2.,0.],[0.,0.,3.]].into(),
            corner_verts: vec![0,2,1, 0,1,3, 1,2,3, 2,0,3].into(),
            face_offsets: vec![0,3,6,9,12].into(),
            ..Default::default()
        };
        stack_geometry::calc_edges(&mut mesh)?;
        let geo = Geo {
            positions: mesh.positions.into_vec(),
            edges: mesh.edges.into_vec().into(),
            corner_verts: mesh.corner_verts.into_vec().into(),
            corner_edges: mesh.corner_edges.into_vec().into(),
            face_offsets: mesh.face_offsets.into_vec().into(),
            ..Default::default()
        };
        let paired = paired_triangles(&TriangleColumns::from(&geo), 12, 1).expect("closed oriented tetrahedron");
        let fast = import_paired(paired,&mut BooleanTrace::start());
        let general = Manifold::from_mesh_gl(&MeshGL {
            num_prop: 3,
            vert_properties: geo.positions.iter().flatten().copied().collect(),
            tri_verts: geo.corner_verts.iter().map(|&v|v as u32).collect(),
            run_original_id: vec![1],
            face_id: vec![12,13,14,15],
            ..Default::default()
        });
        let (a,b) = (fast.get_mesh_gl(-1),general.get_mesh_gl(-1));
        assert_eq!(fast.status(),Error::NoError);
        assert_eq!(a.vert_properties,b.vert_properties);
        assert_eq!(a.tri_verts,b.tri_verts);
        assert_eq!(a.face_id,b.face_id);
        assert_eq!(a.run_original_id,b.run_original_id);
        assert_eq!(fast.as_impl().face_normal,general.as_impl().face_normal);
        assert_eq!(fast.as_impl().vert_normal,general.as_impl().vert_normal);
        Ok(())
    }
}
