use super::super::{
    Step, alembic_subd, boolean, charge, evaluate_ordered,
    mesh_nodes::{Data, Domain, Geo, Storage, HIDDEN_LAYER},
    stack_ops::triangulate::{beautify, split_quad},
};
use super::gn_primitives::{face, flat, polygon};
use anyhow::{Context, Result, ensure};
use ba_blend::Blend;
use glam::{DVec2, DVec3, Vec3};
use std::collections::HashMap;

fn key(a: i32, b: i32) -> [i32; 2] {
    [a.min(b), a.max(b)]
}

fn mesh_like(src: &Geo) -> Geo {
    Geo {
        positions: src.positions.clone(),
        weights: src.weights.clone(),
        groups: src.groups.clone(),
        materials: src.materials.clone(),
        complete: src.complete,
        unmodeled: src.unmodeled.clone(),
        active_uv: src.active_uv.clone(),
        ..Geo::default()
    }
}

pub(super) fn triangulate(
    src: &Geo,
    selected: &[bool],
    quad: i32,
    ngon: i32,
    budget: &mut usize,
) -> Result<Geo> {
    ensure!(
        matches!(quad, 0..=4) && matches!(ngon, 0 | 1),
        "unsupported triangulation method"
    );
    ensure!(
        !src.custom_normals,
        "unsupported custom normals for triangulation"
    );
    charge(
        budget,
        src.size().max(src.corner_verts.len().saturating_mul(3)),
    )?;
    let mut out = mesh_like(src);
    out.edges = src.edges.clone();
    let mut edge_map: HashMap<_, _> = src
        .edges
        .iter()
        .enumerate()
        .map(|(i, &[a, b])| (key(a, b), i as i32))
        .collect();
    let mut owners = Vec::new();
    let mut corners = Vec::new();
    let mut tris = Vec::new();
    for (f, &selected) in selected.iter().enumerate() {
        let r = src.face(f);
        let points = &src.corner_verts[r.clone()];
        if !selected || points.len() == 3 {
            face(&mut out, points, &src.corner_edges[r.clone()]);
            corners.extend(r);
            owners.push(f);
            continue;
        }
        let point = |i: usize| src.positions[points[i] as usize];
        if points.len() == 4 {
            tris.clear();
            tris.extend(split_quad([0, 1, 2, 3].map(point), i64::from(quad)));
        } else {
            crate::triangulate::checked_triangles(points.len(), point, &mut tris)?;
            if ngon == 0 {
                beautify(&mut tris, point, budget)?;
            }
        }
        for t in &tris {
            polygon(&mut out, &mut edge_map, &t.map(|i| points[i]));
            owners.push(f);
            corners.extend(t.map(|i| r.start + i));
        }
    }
    for a in &src.attrs {
        let data = match a.domain {
            Domain::Point => a.data.clone(),
            Domain::Face => a.data.gather(&owners),
            Domain::Corner => a.data.gather(&corners),
            Domain::Edge => {
                let mut data = a.data.clone();
                let n = out.edges.len() - src.edges.len();
                if n > 0 {
                    if a.storage == Storage::Single && !a.data.is_uniform() {
                        ensure!(false, "invalid constant edge attribute");
                    }
                    if a.storage == Storage::Single && a.data.len() > 0 {
                        data.append(&a.data.gather(&vec![0; n]));
                    } else {
                        data.append(&Data::zeros(a.data.kind(), n));
                    }
                }
                data
            }
        };
        out.set_attr(&a.name, a.domain, data, a.storage);
    }
    out.check()?;
    Ok(out)
}

fn root(parents: &mut [usize], mut i: usize) -> usize {
    while i != parents[i] {
        let p = parents[i];
        parents[i] = parents[p];
        i = p;
    }
    i
}

pub(super) fn split_edges(src: &Geo, selected: &[bool], budget: &mut usize) -> Result<Geo> {
    ensure!(
        !src.custom_normals,
        "unsupported custom normals for split edges"
    );
    charge(budget, src.size() + src.corner_verts.len())?;
    let mut face_edges = vec![Vec::new(); src.edges.len()];
    let mut next = vec![0; src.corner_verts.len()];
    for f in 0..src.face_count() {
        let r = src.face(f);
        for c in r.clone() {
            face_edges[src.corner_edges[c] as usize].push(c);
            next[c] = if c + 1 == r.end { r.start } else { c + 1 };
        }
    }
    let mut parents: Vec<_> = (0..src.corner_verts.len()).collect();
    for (i, connected) in face_edges.iter().enumerate() {
        if selected[i] || connected.len() < 2 {
            continue;
        }
        let [a, b] = src.edges[i];
        let lookup = |c, v| if src.corner_verts[c] == v { c } else { next[c] };
        for vertex in [a, b] {
            let seed = root(&mut parents, lookup(connected[0], vertex));
            for &corner in &connected[1..] {
                let j = root(&mut parents, lookup(corner, vertex));
                parents[j] = seed;
            }
        }
    }
    let mut out = mesh_like(src);
    out.face_offsets = src.face_offsets.clone();
    let mut vert_map = HashMap::new();
    let mut first = vec![false; src.positions.len()];
    let mut points: Vec<_> = (0..src.positions.len()).collect();
    for (c, &v) in src.corner_verts.iter().enumerate() {
        let i = root(&mut parents, c);
        let v = *vert_map.entry(i).or_insert_with(|| {
            let p = v as usize;
            if !first[p] {
                first[p] = true;
                return v;
            }
            let dst = out.positions.len() as i32;
            out.positions.push(src.positions[p]);
            points.push(p);
            if !src.weights.is_empty() {
                out.weights.push(src.weights[p].clone());
            }
            dst
        });
        out.corner_verts.push(v);
    }
    let mut edges: Vec<_> = (0..src.edges.len()).collect();
    out.edges = src.edges.clone();
    out.corner_edges.resize(src.corner_edges.len(), 0);
    for (e, connected) in face_edges.iter().enumerate() {
        if connected.is_empty() {
            continue;
        }
        let mut variants = HashMap::new();
        for &c in connected {
            let pair = key(out.corner_verts[c], out.corner_verts[next[c]]);
            let index = if !selected[e] && variants.contains_key(&pair) {
                variants[&pair]
            } else if variants.is_empty() {
                out.edges[e] = pair;
                e as i32
            } else {
                let index = out.edges.len() as i32;
                out.edges.push(pair);
                edges.push(e);
                index
            };
            variants.insert(pair, index);
            out.corner_edges[c] = index;
        }
    }
    for a in &src.attrs {
        let data = match a.domain {
            Domain::Point => a.data.gather(&points),
            Domain::Edge => a.data.gather(&edges),
            _ => a.data.clone(),
        };
        out.set_attr(&a.name, a.domain, data, a.storage);
    }
    out.check()?;
    Ok(out)
}

pub(super) fn dual(src: &Geo, keep_boundary: bool, budget: &mut usize) -> Result<Geo> {
    ensure!(
        !src.custom_normals,
        "unsupported custom normals for dual mesh"
    );
    ensure!(src.weights.is_empty(), "unsupported dual mesh vertex groups");
    charge(budget, src.size() * 3)?;
    let Data::Vector(centers) = src.positions_on(Domain::Face) else {
        unreachable!()
    };
    let mut out = Geo {
        positions: centers,
        complete: src.complete,
        ..Geo::default()
    };
    let mut edge_faces = vec![Vec::new(); src.edges.len()];
    let mut at_vertex = vec![Vec::<(usize, usize, usize, usize)>::new(); src.positions.len()];
    for f in 0..src.face_count() {
        let r = src.face(f);
        for c in r.clone() {
            let e = src.corner_edges[c] as usize;
            edge_faces[e].push(f);
            let prev = if c == r.start { r.end - 1 } else { c - 1 };
            at_vertex[src.corner_verts[c] as usize].push((f, e, src.corner_edges[prev] as usize, c));
        }
    }
    let mut midpoint = Vec::new();
    let mut point_owner: Vec<_> = (0..src.face_count()).collect();
    if keep_boundary {
        midpoint.resize(src.edges.len(), -1);
        for (edge, faces) in edge_faces.iter().enumerate() {
            if let &[face] = faces.as_slice() {
                let [a, b] = src.edges[edge].map(|v| Vec3::from_array(src.positions[v as usize]));
                midpoint[edge] = out.positions.len() as i32;
                out.positions.push(((a + b) * 0.5).to_array());
                point_owner.push(face);
            }
        }
    }
    let mut owner = Vec::new();
    let mut edge_owner = Vec::new();
    let mut corner_owner = Vec::new();
    let mut map = HashMap::new();
    for (v, around) in at_vertex.iter().enumerate() {
        if around.is_empty()
            || around
                .iter()
                .any(|&(_, a, b, _)| edge_faces[a].len() > 2 || edge_faces[b].len() > 2)
        {
            continue;
        }
        let boundary = around.iter().find(|&&(_, a, _, _)| edge_faces[a].len() == 1);
        if boundary.is_some() && !keep_boundary {
            continue;
        }
        let &(start, start_edge, _, start_corner) = boundary.unwrap_or(&around[0]);
        let mut ring = Vec::new();
        let mut current = start;
        for _ in 0..around.len() {
            let &(_, _, prev, corner) = around
                .iter()
                .find(|&&(f, _, _, _)| f == current)
                .context("invalid dual mesh fan")?;
            ring.push((current as i32, prev, corner));
            if let Some(other) = edge_faces[prev].iter().copied().find(|&f| f != current) {
                if other == start { break; }
                current = other;
            } else {
                if boundary.is_none() { break; }
                ring.push((midpoint[prev], prev, corner));
                let i = out.positions.len() as i32;
                out.positions.push(src.positions[v]);
                point_owner.push(current);
                ring.push((i, start_edge, start_corner));
                ring.push((midpoint[start_edge], start_edge, start_corner));
                break;
            }
        }
        if ring.len() < 3 { continue; }
        if out.face_offsets.is_empty() { out.face_offsets.push(0); }
        for ((a, source_edge, source_corner), (b, _, _)) in
            ring.iter().copied().zip(ring.iter().copied().cycle().skip(1))
        {
            let edge = *map.entry(key(a, b)).or_insert_with(|| {
                let i = out.edges.len() as i32;
                out.edges.push(key(a, b));
                edge_owner.push(source_edge);
                i
            });
            out.corner_verts.push(a);
            out.corner_edges.push(edge);
            corner_owner.push(source_corner);
        }
        out.face_offsets.push(out.corner_verts.len() as i32);
        owner.push(v);
    }
    for attr in &src.attrs {
        match attr.domain {
            Domain::Point => out.set_attr(
                &attr.name,
                Domain::Face,
                attr.data.gather(&owner),
                Storage::Array,
            ),
            Domain::Face if !matches!(attr.name.as_str(), "material_index" | "sharp_face") => {
                out.set_attr(
                    &attr.name,
                    Domain::Point,
                    attr.data.gather(&point_owner),
                    Storage::Array,
                );
            }
            Domain::Edge => out.set_attr(
                &attr.name, Domain::Edge, attr.data.gather(&edge_owner), attr.storage,
            ),
            Domain::Corner if !attr.name.starts_with(".uv_select_") => out.set_attr(
                &attr.name, Domain::Corner, attr.data.gather(&corner_owner), attr.storage,
            ),
            _ => {}
        }
    }
    out.check()?;
    out.set_attr("sharp_face", Domain::Face, Data::Bool(vec![true; out.face_count()]), Storage::Single);
    Ok(out)
}

pub(super) fn boolean_mesh(
    base: Option<&Geo>,
    operands: &[&Geo],
    op: boolean::Operation,
    solver: boolean::Solver,
    edge_attr: &str,
    budget: &mut usize,
) -> Result<Option<Geo>> {
    use std::borrow::Cow;
    use glam::Mat4;
    fn direct_mesh(g: &Geo) -> Option<&Geo> {
        std::iter::once(g).chain(g.components.iter().map(|c| c.as_ref())).find(|g| {
            !g.cloud && g.curves.is_none() && g.volume.is_none() && g.layers.is_none()
                && ((g.instances.is_none() && g.components.is_empty()) || !g.positions.is_empty())
        })
    }
    let mut parts = Vec::new();
    if let Some(base) = base.and_then(direct_mesh) { parts.push((base,Mat4::IDENTITY)); }
    for &part in operands {
        if let Some(mesh) = direct_mesh(part) { parts.push((mesh,Mat4::IDENTITY)); }
        if let Some(instances) = &part.instances {
            for (&handle, &transform) in instances.handles.iter().zip(&instances.transforms) {
                if let Some(mesh) = instances.references.get(handle as usize)
                    .and_then(Option::as_deref).and_then(direct_mesh)
                {
                    let matrix = if matches!(solver, boolean::Solver::Exact(_)) {
                        boolean::exact::clean_transform(transform)
                    } else { transform };
                    parts.push((mesh,matrix));
                }
            }
        }
    }
    let Some((_, first)) = parts.first() else { return Ok(None); };
    if let boolean::Solver::Float(epsilon) = solver {
        return Ok(Some(boolean::apply_float_nodes(&parts,op,epsilon,budget)?));
    }
    let first_reflected = first.determinant() < 0.0;
    let preserve_winding = !matches!(solver, boolean::Solver::Manifold);
    let mut inputs = Vec::with_capacity(parts.len());
    for (part,matrix) in parts {
        let reflected = preserve_winding && (matrix.determinant()<0.0) != first_reflected;
        if !reflected && matrix==Mat4::IDENTITY && part.instances.is_none() && part.components.is_empty() {
            inputs.push(Cow::Borrowed(part));
        } else {
            charge(budget,part.positions.len().max(part.corner_verts.len()))?;
            let mut mesh = part.clone();
            mesh.instances = None;
            mesh.components.clear();
            boolean::exact::transformed(&mut mesh,matrix,reflected)?;
            inputs.push(Cow::Owned(mesh));
        }
    }
    let parts: Vec<_> = inputs.iter().map(Cow::as_ref).collect();
    let mut output = boolean::apply_geos(&parts, op, solver, false, budget)?;
    if !output.geo.edges.is_empty() {
        output.geo.set_attr(edge_attr, Domain::Edge, Data::Bool(output.intersecting), Storage::Array);
    }
    Ok(Some(output.geo))
}

pub(super) struct SubsurfOptions {
    pub levels: u32,
    pub quality: u32,
    pub limit: bool,
    pub uv_smooth: u8,
    pub preserve_corners: bool,
    pub creases: Option<(Vec<f32>, Vec<f32>)>,
}

fn topology_mesh(source: &Geo) -> Result<ba_blend::mesh::Mesh> {
    use ba_blend::mesh::{ATTR_BYTE_COLOR, ATTR_FLOAT4X4, ATTR_FLOAT_COLOR, AttributeLayer, MeshDomain};
    let mut mesh = source.to_mesh(&source.materials, &source.materials)?;
    // The shared topology kernels consume typed columns, not the domain
    // aliases used by the field evaluator and shader bindings.
    let mut colors = std::mem::take(&mut mesh.colors);
    colors.retain(|color| source.attr(&format!(".ba_col_rgb.{}", color.name)).is_some());
    for color in colors {
        let kind = if source.attr(&format!(".ba_col_byte.{}", color.name)).is_some_and(
            |attr| matches!(&attr.data, Data::Bool(values) if values.first() == Some(&true)),
        ) {
            ATTR_BYTE_COLOR
        } else {
            ATTR_FLOAT_COLOR
        };
        mesh.set_layer(AttributeLayer::from_colors(&color.name, color.domain, kind, &color.values));
    }
    source.decode_layers(&[], &mut mesh, false);
    for attr in &source.attrs {
        if attr.name.starts_with(HIDDEN_LAYER)
            || attr.name.starts_with(".ba_uv.")
            || attr.name.starts_with(".ba_f2.")
            || attr.name.starts_with(".ba_col_")
            || matches!(attr.name.as_str(), "position" | "custom_normal")
            || mesh.uv_maps.iter().chain(&mesh.float2_attributes).any(|uv| uv.name == attr.name)
            || mesh.layer(&attr.name).is_some()
        {
            continue;
        }
        let domain = match attr.domain {
            Domain::Point => MeshDomain::Point,
            Domain::Edge => MeshDomain::Edge,
            Domain::Face => MeshDomain::Face,
            Domain::Corner => MeshDomain::Corner,
        };
        let mut layer = match &attr.data {
            Data::Bool(values) => AttributeLayer::from_bools(&attr.name, domain, values),
            Data::Int(values) => AttributeLayer::from_ints(&attr.name, domain, values),
            Data::Float(values) => AttributeLayer::from_floats(&attr.name, domain, values),
            Data::Vector(values) => AttributeLayer::from_vectors(&attr.name, domain, values),
            Data::Matrix(values) => AttributeLayer {
                name: attr.name.clone(),
                domain,
                data_type: ATTR_FLOAT4X4,
                single: false,
                data: values.iter().flat_map(|value| value.to_cols_array()).flat_map(f32::to_le_bytes).collect(),
            },
        };
        layer.single = attr.storage == Storage::Single;
        mesh.set_layer(layer);
    }
    Ok(mesh)
}

pub(super) fn bevel(
    file: &Blend<'_>, source: &Geo, fields: super::super::bm_bevel::GeometryBevel,
    vertices: bool, segments: usize, shape: f32, profile: &[[f32; 3]], budget: &mut usize,
) -> Result<Option<Geo>> {
    let mesh = topology_mesh(source)?;
    let Some(mesh) = super::super::bm_bevel::geometry_bevel(&mesh, fields, vertices, segments, shape, profile, budget)
    else { return Ok(None); };
    from_topology_mesh(file, source, mesh).map(Some)
}

pub(super) fn subsurf(
    file: &Blend<'_>,
    source: &Geo,
    options: SubsurfOptions,
    budget: &mut usize,
) -> Result<Geo> {
    let SubsurfOptions { levels, quality, limit, uv_smooth, preserve_corners, creases } = options;
    if source.edges.is_empty() && source.face_offsets.len() < 2 {
        return Ok(source.clone());
    }
    let mut mesh = topology_mesh(source)?;
    let mut flags = uv_smooth;
    if let Some((vertices, edges)) = creases {
        flags |= alembic_subd::USE_CREASES;
        mesh.crease_vertices = vertices.into();
        mesh.crease_edges = edges.into();
        // The authored layers are overwritten with the socket inputs in
        // Blender and then removed again once subdivision has finished.
        mesh.layers.retain(|layer| !matches!(layer.name.as_str(), "crease_vert" | "crease_edge"));
    }
    if preserve_corners {
        flags |= alembic_subd::PRESERVE_BOUNDARY_CORNERS;
    }
    if !limit {
        flags |= alembic_subd::RECURSIVE;
    }
    let op = ba_geonodes_gpu::Modifier::Subsurf(ba_geonodes_gpu::Subsurf { levels, simple: false });
    let out = evaluate_ordered(&mesh, &[Step::SubdivisionUv(op, quality, flags)], budget, None)?;
    from_topology_mesh(file, source, out)
}

fn from_topology_mesh(file: &Blend<'_>, source: &Geo, mut out: ba_blend::mesh::Mesh) -> Result<Geo> {
    use ba_blend::mesh::{ATTR_BYTE_COLOR, ATTR_FLOAT4X4, ATTR_FLOAT_COLOR, MeshDomain};
    for layer in &out.layers {
        if matches!(layer.data_type, ATTR_BYTE_COLOR | ATTR_FLOAT_COLOR)
            && let Some(values) = layer.float_components()
        {
            out.colors.push(ba_blend::mesh::ColorAttribute {
                name: layer.name.clone(),
                domain: layer.domain,
                values: values.chunks_exact(4).map(|c| [c[0], c[1], c[2], c[3]]).collect(),
            });
        }
    }
    let mut result = Geo::from_mesh(file, &out, &source.materials, false)?;
    for layer in out.layers.iter().filter(|layer| layer.data_type == ATTR_BYTE_COLOR) {
        let domain = match layer.domain {
            MeshDomain::Point => Domain::Point,
            MeshDomain::Edge => Domain::Edge,
            MeshDomain::Face => Domain::Face,
            MeshDomain::Corner => Domain::Corner,
            MeshDomain::Other => continue,
        };
        result.set_attr(
            &format!(".ba_col_byte.{}", layer.name),
            domain,
            Data::Bool(vec![true; layer.len()]),
            Storage::Single,
        );
    }
    for attr in source.attrs.iter().filter(|attr| matches!(&attr.data, Data::Matrix(_))) {
        let column = super::mesh_nodes::hidden_name(&attr.name, ATTR_FLOAT4X4, 0);
        if let Some(refined) = result.attrs.iter_mut().find(|candidate| candidate.name == column) {
            refined.name.clone_from(&attr.name);
        }
    }
    Ok(result)
}

fn planar_hull(points: &[DVec3]) -> Option<Geo> {
    let mut out = Geo {
        complete: true,
        ..Geo::default()
    };
    let Some(&origin) = points.first() else {
        return Some(out);
    };
    let along = points
        .iter()
        .map(|p| *p - origin)
        .max_by(|a, b| a.length_squared().total_cmp(&b.length_squared()))?;
    let normal = points
        .iter()
        .map(|p| along.cross(*p - origin))
        .max_by(|a, b| a.length_squared().total_cmp(&b.length_squared()))?;
    let raw = |p: DVec3| p.to_array().map(|v| v as f32);
    if normal.length_squared() == 0.0 {
        if along.length_squared() == 0.0 {
            out.positions.push(raw(origin));
            return Some(out);
        }
        let projection = |a: &&DVec3, b: &&DVec3| a.dot(along).total_cmp(&b.dot(along));
        out.positions.push(raw(*points.iter().max_by(projection)?));
        out.positions.push(raw(*points.iter().min_by(projection)?));
        out.edges.push([0, 1]);
        return Some(out);
    }
    if points
        .iter()
        .any(|p| normal.dot(*p - origin).abs() > 1e-12 * (normal.length() * along.length()))
    {
        return None;
    }
    let x = along.normalize();
    let y = normal.normalize().cross(x);
    let project = |p: DVec3| DVec2::new((p - origin).dot(x), (p - origin).dot(y));
    let mut ordered: Vec<_> = points
        .iter()
        .enumerate()
        .map(|(i, &p)| (project(p), i))
        .collect();
    ordered.sort_unstable_by(|a, b| a.0.x.total_cmp(&b.0.x).then(a.0.y.total_cmp(&b.0.y)));
    ordered.dedup_by_key(|v| v.0);
    let mut ring: Vec<(DVec2, usize)> = Vec::new();
    let append = |ring: &mut Vec<(DVec2, usize)>, p: (DVec2, usize), start: usize| {
        while ring.len() >= start + 2 {
            let (a, b) = (ring[ring.len() - 2].0, ring[ring.len() - 1].0);
            if (b - a).perp_dot(p.0 - a) > 0.0 {
                break;
            }
            ring.pop();
        }
        ring.push(p);
    };
    for &p in &ordered {
        append(&mut ring, p, 0);
    }
    ring.pop();
    let lower = ring.len();
    for &p in ordered.iter().rev() {
        append(&mut ring, p, lower);
    }
    ring.pop();
    out.positions = ring.iter().map(|&(_, i)| raw(points[i])).collect();
    let vertices: Vec<_> = (0..out.positions.len() as i32).collect();
    let mut edges = HashMap::new();
    polygon(&mut out, &mut edges, &vertices);
    let reversed: Vec<_> = vertices.iter().rev().copied().collect();
    polygon(&mut out, &mut edges, &reversed);
    flat(&mut out);
    Some(out)
}

pub(super) fn hull(src: &Geo, budget: &mut usize) -> Result<Geo> {
    charge(budget, src.positions.len().saturating_mul(6))?;
    let points: Vec<_> = src
        .positions
        .iter()
        .map(|p| DVec3::from_array(p.map(f64::from)))
        .collect();
    if let Some(mesh) = planar_hull(&points) {
        mesh.check()?;
        return Ok(mesh);
    }
    let points: Vec<_> = points
        .into_iter()
        .map(|p| manifold_rust::linalg::Vec3::new(p.x, p.y, p.z))
        .collect();
    let hull = manifold_rust::manifold::Manifold::hull(&points);
    ensure!(!hull.is_empty(), "convex hull solver produced no volume");
    let mesh = hull.get_mesh_gl(-1);
    let mut out = Geo {
        complete: true,
        ..Geo::default()
    };
    out.positions = mesh
        .vert_properties
        .chunks_exact(mesh.num_prop as usize)
        .map(|p| [p[0], p[1], p[2]])
        .collect();
    let triangles: Vec<_> = mesh
        .tri_verts
        .chunks_exact(3)
        .map(|t| [t[0], t[1], t[2]])
        .collect();
    let normals: Vec<_> = triangles
        .iter()
        .map(|&t| {
            let [a, b, c] = t.map(|i| Vec3::from_array(out.positions[i as usize]));
            (b - a).cross(c - a).normalize_or_zero()
        })
        .collect();
    let mut parents: Vec<_> = (0..triangles.len()).collect();
    let mut incident = HashMap::new();
    for (i, t) in triangles.iter().enumerate() {
        for (&a, &b) in t.iter().zip(t.iter().cycle().skip(1)) {
            let edge = [a.min(b), a.max(b)];
            if let Some(j) = incident.insert(edge, i)
                && normals[i].dot(normals[j]) >= 1.0 - 1e-6
            {
                let (a, b) = (root(&mut parents, i), root(&mut parents, j));
                parents[a.max(b)] = a.min(b);
            }
        }
    }
    let mut groups = std::collections::BTreeMap::<_, Vec<_>>::new();
    for (i, t) in triangles.into_iter().enumerate() {
        groups.entry(root(&mut parents, i)).or_default().push(t);
    }
    let mut polygons = Vec::new();
    for triangles in groups.values() {
        boolean::merge_tris_for_face(
            triangles,
            None,
            &out.positions,
            &|i| (0, 0, i as usize),
            &mut polygons,
        );
    }
    let mut edges = HashMap::new();
    for verts in polygons {
        let verts: Vec<_> = verts.into_iter().map(|v| v as i32).collect();
        polygon(&mut out, &mut edges, &verts);
    }
    flat(&mut out);
    out.check()?;
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::super::super::gn_instances::{InstanceInput, instance_on_points, realize_instances};
    use super::super::gn_primitives::grid;
    use super::*;

    #[test]
    fn parity_geometry_extrusion_masks_use_native_domains() {
        let plane = grid([2, 2], [2.0; 2], None, &mut 100).unwrap();
        let offset = [0.0, 0.0, 1.0];
        for (mode, top_domain, side_domain, edges, faces) in [
            (0, Domain::Point, Domain::Edge, 8, 1),
            (1, Domain::Edge, Domain::Face, 12, 5),
            (2, Domain::Face, Domain::Face, 12, 5),
            (3, Domain::Face, Domain::Face, 12, 5),
        ] {
            let mut mesh = plane.clone();
            match mode {
                0 => mesh.extrude_vertices(&[true; 4], &[offset; 4], "Top", "Side", &mut 100),
                1 => mesh.extrude_edges(&[true; 4], &[offset; 4], "Top", "Side", &mut 100),
                2 => mesh.extrude_face_regions(
                    &[true],
                    &[offset],
                    true,
                    Some("Top"),
                    Some("Side"),
                    &mut 100,
                ),
                3 => mesh.extrude_individual_faces(&[true], &[offset], "Top", "Side", &mut 100),
                _ => unreachable!(),
            }
            .unwrap();
            assert_eq!(
                (mesh.positions.len(), mesh.edges.len(), mesh.face_count()),
                (8, edges, faces)
            );
            assert!(mesh.positions[4..].iter().all(|p| p[2] == 1.0));
            let top = mesh.attr("Top").unwrap();
            let side = mesh.attr("Side").unwrap();
            assert_eq!((top.domain, side.domain), (top_domain, side_domain));
            let expected_top = if mode <= 1 {
                let mut mask = vec![false; mesh.domain_size(top_domain)];
                mask.iter_mut().rev().take(4).for_each(|v| *v = true);
                mask
            } else {
                vec![true, false, false, false, false]
            };
            assert_eq!(top.data, Data::Bool(expected_top));
            let Data::Bool(mask) = &side.data else {
                panic!("expected a side mask");
            };
            assert_eq!(mask.iter().filter(|&&v| v).count(), 4);
        }
    }

    #[test]
    fn parity_geometry_realize_icospheres_at_four_points() {
        let points = grid([2, 2], [2.0; 2], None, &mut 100).unwrap();
        let ico = super::super::gn_primitives::ico(1, 1.0, None, &mut 100).unwrap();
        let instances = instance_on_points(
            &points,
            InstanceInput {
                selection: &[true; 4],
                pick: &[false; 4],
                indices: &[0; 4],
                rotation: |_| glam::Quat::IDENTITY,
                scale: &[[1.0; 3]; 4],
                instance: Some(std::rc::Rc::new(ico)),
            },
        )
        .unwrap();
        let mesh = realize_instances(instances.instances.as_ref().unwrap(), &mut 1000).unwrap();
        assert_eq!(
            (mesh.positions.len(), mesh.edges.len(), mesh.face_count()),
            (48, 120, 80)
        );
        assert!(mesh.positions.contains(&[-1.0, -1.0, -1.0]));
    }

    #[test]
    fn parity_geometry_hull_preserves_planar_sides_and_solid_coplanar_faces() {
        let mut plane = grid([2, 2], [2.0; 2], None, &mut 100).unwrap();
        plane.positions.push([0.0; 3]);
        let plane = hull(&plane, &mut 1000).unwrap();
        assert_eq!(
            (plane.positions.len(), plane.edges.len(), plane.face_count()),
            (4, 4, 2)
        );
        assert_eq!(plane.face_normals()[0], plane.face_normals()[1].map(|v| -v));

        let cube = super::super::gn_primitives::cube([2; 3], [2.0; 3], None, &mut 100).unwrap();
        let cube = hull(&cube, &mut 1000).unwrap();
        assert_eq!(
            (cube.positions.len(), cube.edges.len(), cube.face_count()),
            (8, 12, 6)
        );
        assert!(cube.face_offsets.windows(2).all(|w| w[1] - w[0] == 4));
    }

    #[test]
    fn parity_geometry_raycast_reports_miss_and_interpolates_corner_values() {
        use super::super::{SurfaceTree, surface_attribute};
        let tree = SurfaceTree::from_triangles(
            std::rc::Rc::new(Geo {
                positions: vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
                ..Geo::default()
            }),
            vec![[0, 1, 2]],
        )
        .unwrap();
        let hits = [
            tree.view().raycast([0.25, 0.25, 1.0], [0.0, 0.0, -4.0], 2.0),
            tree.view().raycast([0.25, 0.25, 1.0], [0.0, 0.0, -4.0], 0.5),
        ];
        let hit = hits[0].as_ref().unwrap();
        assert_eq!(hit.position, [0.25, 0.25, 0.0]);
        assert_eq!(hit.distance, 1.0);
        assert!(hits[1].is_none());
        let values = surface_attribute(
            &Data::Float(vec![4.0, 8.0, 12.0]),
            &[[0, 1, 2]],
            &hits,
            None,
        );
        assert_eq!(values, Data::Float(vec![7.0, 0.0]));
    }
}
