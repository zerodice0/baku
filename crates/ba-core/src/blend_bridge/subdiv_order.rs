//! Edge and face-corner order of Blender's subdivision mesh
//! (`subdiv_foreach.cc`). The limit positions already arrive in Blender's
//! vertex order: coarse vertices, each coarse edge's interior from its first
//! vertex, then each face's inner grid (one per corner unless a quad).
use ba_blend::mesh::Mesh;
use std::collections::HashMap;

struct Layout {
    edges: Vec<[i32; 2]>,
    corner_verts: Vec<i32>,
    corner_edges: Vec<i32>,
}

/// `num_inner_edges_per_ptex_face_get`.
fn inner_edge_count(res: i64) -> i64 {
    if res < 2 { 0 } else { (res - 2) * res + (res - 1) * (res - 1) }
}

/// `rotate_indices` of `subdiv_foreach.cc`, appended as one quad.
fn push_quad(layout: &mut Layout, rotation: usize, verts: [i64; 4], edges: [i64; 4]) {
    for k in 0..4 {
        let from = (k + 4 - rotation) % 4;
        layout.corner_verts.push(verts[from] as i32);
        layout.corner_edges.push(edges[from] as i32);
    }
}

fn layout(coarse: &Mesh, levels: u32, refined: &Mesh) -> Option<Layout> {
    // The refined mesh exists already: the layout must have its quads and
    // fit its vertices, which bounds the level and everything built here.
    let cells = 1usize.checked_shl(levels).filter(|&cells| cells > 1)?;
    let half = cells / 2;
    let mut quads = 0usize;
    let mut points = coarse.positions.len().checked_add(coarse.edges.len().checked_mul(cells - 1)?)?;
    for w in coarse.face_offsets.windows(2) {
        let n = usize::try_from(w[1] - w[0]).ok()?;
        let (face_quads, face_points) = if n == 4 {
            (cells.checked_mul(cells)?, (cells - 1).checked_mul(cells - 1)?)
        } else {
            (half.checked_mul(half)?.checked_mul(n)?,
             n.checked_mul(half.checked_sub(1)?.checked_mul(half)?)?.checked_add(1)?)
        };
        quads = quads.checked_add(face_quads)?;
        points = points.checked_add(face_points)?;
    }
    if quads != refined.face_count()
        || points > refined.positions.len()
        || coarse.corner_edges.len() != coarse.corner_verts.len()
    {
        return None;
    }
    let res = cells as i64 + 1;
    let inner = res - 2;
    let nv = coarse.positions.len() as i64;
    let ne = coarse.edges.len() as i64;
    let edge_vert = |e: i64| nv + e * inner;
    let inner_verts = nv + ne * inner;
    let inner_edges = ne * (res - 1);
    // Vertices per ptex face edge of a face that is not a quad.
    let p = half as i64 + 1;
    let p_inner = p - 2;
    let niv = (p - 1) * (p - 2);
    let nie = inner_edge_count(p - 1);
    let mut out = Layout {
        edges: Vec::new(),
        corner_verts: Vec::with_capacity(4 * quads),
        corner_edges: Vec::with_capacity(4 * quads),
    };
    let mut edges = Vec::with_capacity(refined.edges.len());
    for (e, &[a, b]) in coarse.edges.iter().enumerate() {
        let mut last = i64::from(a);
        for i in 0..inner {
            let v = edge_vert(e as i64) + i;
            edges.push([last as i32, v as i32]);
            last = v;
        }
        edges.push([last as i32, b]);
    }
    let mut vert_offset = inner_verts;
    let mut edge_offset = inner_edges;
    for w in coarse.face_offsets.windows(2) {
        let start = usize::try_from(w[0]).ok()?;
        let n = usize::try_from(w[1] - w[0]).ok()?;
        // (vertex, edge, edge ends) of a corner of this face.
        let corner = |c: usize| -> Option<(i64, i64, [i64; 2])> {
            let v = i64::from(*coarse.corner_verts.get(start + c)?);
            let e = *coarse.corner_edges.get(start + c)?;
            let ends = coarse.edges.get(usize::try_from(e).ok()?)?.map(i64::from);
            (0..nv).contains(&v).then_some((v, i64::from(e), ends))
        };
        let edge = |edges: &mut Vec<[i32; 2]>, a: i64, b: i64| edges.push([a as i32, b as i32]);
        // Vertex `i` of a coarse edge's interior, seen from `v`.
        let along = |e: i64, ends: [i64; 2], v: i64, i: i64| {
            edge_vert(e) + if ends[1] == v { res - i - 3 } else { i }
        };
        if n == 4 {
            let start_vert = vert_offset;
            let start_edge = edge_offset;
            let face_edges = 2 * (inner - 1) * inner;
            vert_offset += inner * inner;
            edge_offset += face_edges + 4 * inner;
            // Inner edges: the bottom row, then columns and a row per grid row.
            for i in 0..inner - 1 {
                edge(&mut edges, start_vert + i, start_vert + i + 1);
            }
            for row in 0..inner - 1 {
                let row_vert = start_vert + row * inner;
                for i in 0..inner {
                    edge(&mut edges, row_vert + i, row_vert + i + inner);
                }
                for i in 0..inner - 1 {
                    edge(&mut edges, row_vert + inner + i, row_vert + inner + i + 1);
                }
            }
            let side = |c: usize| match c {
                0 => (start_vert, 1),
                1 => (start_vert + res - 3, inner),
                2 => (start_vert + inner * inner - 1, -1),
                _ => (start_vert + inner * (inner - 1), -inner),
            };
            for c in 0..4 {
                let (v, e, ends) = corner(c)?;
                let (side_start, side_stride) = side(c);
                for i in 0..inner {
                    edge(&mut edges, along(e, ends, v, i), side_start + side_stride * i);
                }
            }
            for y in 0..inner - 1 {
                for x in 0..inner - 1 {
                    let v0 = start_vert + y * inner + x;
                    let e0 = start_edge + y * (2 * inner - 1) + x;
                    push_quad(&mut out, 0, [v0, v0 + 1, v0 + inner + 1, v0 + inner],
                        [e0, e0 + inner, e0 + 2 * inner - 1, e0 + inner - 1]);
                }
            }
            for c in 0..4 {
                let (v, e, ends) = corner(c)?;
                let (prev_vert, prev_edge, prev_ends) = corner((c + 3) % 4)?;
                let flip = ends[1] == v;
                let (side_start, side_stride) = side(c);
                let mut v0 = v;
                let (mut v3, mut e3) = if prev_vert == prev_ends[0] {
                    (edge_vert(prev_edge) + inner - 1, prev_edge * (res - 1) + res - 2)
                } else {
                    (edge_vert(prev_edge), prev_edge * (res - 1))
                };
                let (e2_offset, e2_stride) = match c {
                    0 => (0, 1),
                    1 => (2 * (res - 1) - 4, 2 * (res - 1) - 3),
                    2 => (face_edges - 1, -1),
                    _ => (face_edges - (2 * (res - 1) - 3), -(2 * (res - 1) - 3)),
                };
                for i in 0..inner {
                    let v1 = along(e, ends, v, i);
                    let v2 = side_start + side_stride * i;
                    let e0 = e * (res - 1) + if flip { res - 1 - i - 1 } else { i };
                    let e1 = start_edge + face_edges + c as i64 * inner + i;
                    let e2 = if i == 0 {
                        start_edge + face_edges + ((c as i64 + 3) % 4) * inner + inner - 1
                    } else {
                        start_edge + e2_offset + e2_stride * (i - 1)
                    };
                    push_quad(&mut out, c, [v0, v1, v2, v3], [e0, e1, e2, e3]);
                    v0 = v1;
                    v3 = v2;
                    e3 = e1;
                }
            }
            continue;
        }
        // `subdiv_foreach_edges_all_patches_special`: one ptex face per corner
        // around a centre vertex.
        let count = n as i64;
        let center = vert_offset;
        let sv = center + 1;
        let se = edge_offset;
        vert_offset += 1 + count * niv;
        edge_offset += count * (nie + (p - 2) + inner) + if p >= 3 { count } else { 0 };
        for c in 0..count {
            let s = sv + c * niv;
            for i in 0..p_inner {
                edge(&mut edges, s + i, s + i + 1);
            }
            for row in 0..p_inner - 1 {
                let rs = s + row * (p_inner + 1);
                for i in 0..p_inner + 1 {
                    edge(&mut edges, rs + i, rs + i + p_inner + 1);
                }
                for i in 0..p_inner {
                    edge(&mut edges, rs + p_inner + 1 + i, rs + p_inner + 2 + i);
                }
            }
        }
        for c in 0..count {
            let next = (c + 1) % count;
            let mut current = sv + c * niv + p_inner;
            let mut other = sv + next * niv + niv - p + 1;
            for _ in 0..p_inner {
                edge(&mut edges, current, other);
                current += p_inner + 1;
                other += 1;
            }
        }
        if p >= 3 {
            for c in 0..count {
                edge(&mut edges, center, sv + c * niv + niv - 1);
            }
        }
        for c in 0..n {
            let (v, e, ends) = corner(c)?;
            let (_, prev_edge, prev_ends) = corner((c + n - 1) % n)?;
            let side = if p >= 3 { sv + niv * c as i64 } else { center };
            for i in 0..p - 1 {
                edge(&mut edges, along(e, ends, v, i), side + i);
            }
            if p >= 3 {
                for i in 0..p - 2 {
                    edge(&mut edges, along(prev_edge, prev_ends, v, i), sv + niv * c as i64 + (p_inner + 1) * i);
                }
            }
        }
        // `subdiv_foreach_loops_special`.
        for c in 0..count {
            let cv = sv + c * niv;
            let ce = se + c * nie;
            for y in 1..p_inner {
                for x in 1..p_inner + 1 {
                    let (iy, ix) = (y - 1, x - 1);
                    let v0 = cv + iy * (p_inner + 1) + ix;
                    let e0 = ce + iy * (2 * p_inner + 1) + ix;
                    push_quad(&mut out, 0, [v0, v0 + 1, v0 + p_inner + 2, v0 + p_inner + 1],
                        [e0, e0 + p_inner + 1, e0 + 2 * p_inner + 1, e0 + p_inner]);
                }
            }
        }
        for c in 0..count {
            let next = (c + 1) % count;
            let ce = se + c * nie;
            let mut current = sv + c * niv + p_inner;
            let mut other = sv + next * niv + niv - p + 1;
            let (mut v0, mut v1) = (current, other);
            current += p_inner + 1;
            other += 1;
            let mut e0 = se + count * nie + c * (p - 2);
            let mut e1 = se + next * nie + nie - p + 2;
            let mut e3 = ce + 2 * p - 4;
            for _ in 1..p_inner {
                let (v2, v3, e2) = (other, current, e0 + 1);
                push_quad(&mut out, 3, [v0, v1, v2, v3], [e0, e1, e2, e3]);
                current += p_inner + 1;
                other += 1;
                v0 = v3;
                v1 = v2;
                e0 = e2;
                e1 += 1;
                e3 += 2 * p - 3;
            }
        }
        if p >= 3 {
            let center_edge = se + (nie + p_inner) * count;
            let boundary_edge = se + count * nie + p_inner - 1;
            for c in 0..count {
                let prev = (c + count - 1) % count;
                let end = sv + c * niv + niv - 1;
                let prev_end = sv + prev * niv + niv - 1;
                push_quad(&mut out, 2, [center, prev_end, end - 1, end], [
                    center_edge + prev,
                    boundary_edge + prev * p_inner,
                    se + c * nie + nie - 1,
                    center_edge + c,
                ]);
            }
        }
        // The first edge past the rings and centre spokes.
        let spokes = se + count * (nie + p_inner + 1);
        for c in 0..n {
            let prev = (c + n - 1) % n;
            let (v, e, ends) = corner(c)?;
            let (prev_vert, prev_edge, prev_ends) = corner(prev)?;
            let (c64, prev64) = (c as i64, prev as i64);
            let flip = ends[1] == v;
            let cv = sv + c64 * niv;
            let ce = se + c64 * nie;
            let far = if prev_vert == prev_ends[0] {
                edge_vert(prev_edge) + inner - 1
            } else {
                edge_vert(prev_edge)
            };
            let mut v0 = v;
            let mut v3 = far;
            let mut e3 = if prev_vert == prev_ends[0] {
                prev_edge * (res - 1) + res - 2
            } else {
                prev_edge * (res - 1)
            };
            for i in 0..=p_inner {
                let v1 = along(e, ends, v, i);
                let v2 = if p_inner >= 1 { cv + i } else { center };
                let e0 = e * (res - 1) + if flip { res - 1 - i - 1 } else { i };
                let e1 = if p >= 3 {
                    spokes + c64 * (2 * p_inner + 1) + i
                } else {
                    se + c64 * (2 * p_inner + 1)
                };
                let e2 = if i != 0 {
                    ce + i - 1
                } else if p >= 3 {
                    spokes + c64 * (2 * p_inner + 1) + p_inner + 1
                } else {
                    se + prev64 * (2 * p_inner + 1)
                };
                push_quad(&mut out, 0, [v0, v1, v2, v3], [e0, e1, e2, e3]);
                v0 = v1;
                v3 = v2;
                e3 = e1;
            }
            let flip_prev = prev_ends[1] == v;
            let mut v0 = cv;
            let mut v3 = far;
            let mut e3 = spokes + c64 * (2 * p_inner + 1) + p_inner + 1;
            for i in 0..p_inner {
                let (v1, e0, e1) = if i == p_inner - 1 {
                    (
                        sv + prev64 * niv + p_inner,
                        se + count * nie + prev64 * p_inner,
                        spokes + prev64 * (2 * p_inner + 1) + p_inner,
                    )
                } else {
                    (v0 + p_inner + 1, ce + p_inner + i * (2 * p_inner + 1), e3 + 1)
                };
                let v2 = if flip_prev { v3 - 1 } else { v3 + 1 };
                let e2 = prev_edge * (res - 1) + if flip_prev { res - 3 - i } else { 1 + i };
                push_quad(&mut out, 1, [v0, v1, v2, v3], [e0, e1, e2, e3]);
                v0 = v1;
                v3 = v2;
                e3 = e1;
            }
        }
    }
    out.edges = edges;
    Some(out)
}

fn canonical(face: &[i32]) -> ([i32; 4], usize) {
    let first = (0..4).min_by_key(|&i| face[i]).unwrap_or(0);
    ([0, 1, 2, 3].map(|i| face[(first + i) % 4]), first)
}

/// Give a subdivided cage, already in Blender's vertex order, Blender's
/// edges, face order and first corners. Nothing changes unless the quads
/// are the same set, so a different vertex order cannot be mistaken for it.
pub(super) fn restore(coarse: &Mesh, levels: u32, mesh: &mut Mesh) -> Option<()> {
    let layout = layout(coarse, levels, mesh)?;
    let faces = layout.corner_verts.len() / 4;
    if mesh.corner_verts.len() != layout.corner_verts.len()
        || mesh.face_count() != faces
        || mesh.face_offsets.windows(2).any(|w| w[1] - w[0] != 4)
        || mesh.uv_maps.iter().any(|l| {
            l.domain != ba_blend::mesh::MeshDomain::Corner
                || l.values.len() != mesh.corner_verts.len()
        })
        || mesh.float2_attributes.iter().any(|l| match l.domain {
            ba_blend::mesh::MeshDomain::Corner => l.values.len() != mesh.corner_verts.len(),
            ba_blend::mesh::MeshDomain::Point => l.values.len() != mesh.positions.len(),
            ba_blend::mesh::MeshDomain::Face => l.values.len() != faces,
            // Rebuilt below from the coarse edges.
            ba_blend::mesh::MeshDomain::Edge => false,
            _ => true,
        })
        || mesh.colors.iter().any(|c| match c.domain {
            ba_blend::mesh::MeshDomain::Corner => c.values.len() != mesh.corner_verts.len(),
            ba_blend::mesh::MeshDomain::Point => c.values.len() != mesh.positions.len(),
            ba_blend::mesh::MeshDomain::Face => c.values.len() != faces,
            ba_blend::mesh::MeshDomain::Edge => false,
            _ => true,
        })
        || !(mesh.uvs.is_empty() || mesh.uvs.len() == mesh.corner_verts.len())
        || (!mesh.material_indices.is_empty() && mesh.material_indices.len() != faces)
        || (!mesh.sharp_face.is_empty() && mesh.sharp_face.len() != faces)
        || layout
            .edges
            .iter()
            .flatten()
            .any(|&v| v < 0 || v as usize >= mesh.positions.len())
    {
        return None;
    }
    use ba_blend::mesh::MeshDomain::{Corner, Edge, Face};
    let already_ordered = mesh.corner_verts == layout.corner_verts;
    let needs_order = |domain| {
        mesh.layers.iter().any(|a| a.domain == domain)
            || mesh.colors.iter().any(|a| a.domain == domain)
            || mesh.float2_attributes.iter().any(|a| a.domain == domain)
    };
    let corners = !already_ordered && (!mesh.uvs.is_empty() || !mesh.uv_maps.is_empty()
        || needs_order(Corner) || mesh.custom_normals.is_some());
    let face_layers = !already_ordered && needs_order(Face);
    let mut order = Vec::with_capacity(if corners { mesh.corner_verts.len() } else { 0 });
    let mut uvs = Vec::with_capacity(if already_ordered { 0 } else { mesh.uvs.len() });
    let mut materials = Vec::with_capacity(if already_ordered { 0 } else { mesh.material_indices.len() });
    let mut sharp = Vec::with_capacity(if already_ordered { 0 } else { mesh.sharp_face.len() });
    let mut face_order = Vec::with_capacity(if face_layers { faces } else { 0 });
    let mut native = HashMap::new();
    let mut match_range = |start: usize, end: usize, push: &mut dyn FnMut(usize, usize)| {
        let count = end - start;
        if count <= 16 {
            let mut small = [([0; 4], 0); 16];
            let rows = &mut small[..count];
            for (f, slot) in rows.iter_mut().enumerate() {
                *slot = canonical(&mesh.corner_verts[4 * (start + f)..4 * (start + f + 1)]);
            }
            let mut used = 0u16;
            for f in start..end {
                let (key, first) = canonical(&layout.corner_verts[4 * f..4 * f + 4]);
                let source = rows.iter().position(|row| row.0 == key)?;
                if used & (1 << source) != 0 { return None; }
                used |= 1 << source;
                push(start + source, (rows[source].1 + 4 - first) % 4);
            }
        } else {
            native.clear();
            native.reserve(count);
            for f in start..end {
                let (key, first) = canonical(&mesh.corner_verts[4 * f..4 * f + 4]);
                if native.insert(key, (f, first)).is_some() { return None; }
            }
            for f in start..end {
                let (key, first) = canonical(&layout.corner_verts[4 * f..4 * f + 4]);
                let (source, source_first) = native.remove(&key)?;
                push(source, (source_first + 4 - first) % 4);
            }
        }
        Some(())
    };
    let mut remap = |whole_mesh: bool| {
        face_order.clear();
        materials.clear();
        sharp.clear();
        order.clear();
        uvs.clear();
        let mut push = |source: usize, rotation: usize| {
            if face_layers { face_order.push(source); }
            if !mesh.material_indices.is_empty() { materials.push(mesh.material_indices[source]); }
            if !mesh.sharp_face.is_empty() { sharp.push(mesh.sharp_face[source]); }
            if corners {
                for k in 0..4 {
                    let c = 4 * source + (rotation + k) % 4;
                    order.push(c);
                    if !mesh.uvs.is_empty() { uvs.push(mesh.uvs[c]); }
                }
            }
        };
        if whole_mesh {
            return match_range(0, faces, &mut push);
        }
        // Native subdivision keeps each coarse face's descendants contiguous.
        let children = 1usize.checked_shl(2 * (levels - 1))?;
        let mut start = 0;
        for w in coarse.face_offsets.windows(2) {
            let end = start + (w[1] - w[0]) as usize * children;
            match_range(start, end, &mut push)?;
            start = end;
        }
        Some(())
    };
    // Other producers can give us the same quads in a different face order.
    if !already_ordered && remap(false).is_none() {
        remap(true)?;
    }
    let active_idx = mesh
        .uv_maps
        .iter()
        .position(|l| std::sync::Arc::ptr_eq(&mesh.uvs, &l.values));
    // Each coarse edge hands its attributes to its chain; inner edges get
    // the default.
    let mut sharp_edge = Vec::new();
    if coarse.sharp_edge.contains(&true) {
        let step = 1usize << levels;
        sharp_edge = vec![false; layout.edges.len()];
        for (chain, _) in sharp_edge
            .chunks_mut(step)
            .zip(&coarse.sharp_edge)
            .filter(|(_, sharp)| **sharp)
        {
            chain.fill(true);
        }
    }
    super::layer_maps::reorder(mesh, None, face_layers.then_some(&face_order), corners.then_some(&order));
    // The coarse edge each refined edge continues. Don't materialize the map
    // if no non-constant edge data is carried by this cage.
    let sources: Vec<usize> = if mesh.float2_attributes.iter().any(|a| a.domain == Edge)
        || mesh.colors.iter().any(|a| a.domain == Edge)
        || mesh.layers.iter().any(|a| a.domain == Edge && !a.single)
    {
        (0..coarse.edges.len())
            .flat_map(|e| std::iter::repeat_n(e, 1usize << levels))
            .chain(std::iter::repeat(super::layer_maps::NEW))
            .take(layout.edges.len())
            .collect()
    } else {
        Vec::new()
    };
    for attr in &mut mesh.float2_attributes {
        match attr.domain {
            ba_blend::mesh::MeshDomain::Face if face_layers => {
                attr.values = face_order.iter().map(|&f| attr.values[f]).collect::<Vec<_>>().into();
            }
            ba_blend::mesh::MeshDomain::Edge => {
                if let Some(source) = coarse.float2_attributes.iter().find(|a| a.name == attr.name) {
                    attr.values = sources.iter().map(|&e| source.values.get(e).copied().unwrap_or_default()).collect::<Vec<_>>().into();
                }
            }
            _ => {}
        }
    }
    for color in &mut mesh.colors {
        match color.domain {
            ba_blend::mesh::MeshDomain::Face if face_layers => {
                color.values = face_order.iter().map(|&f| color.values[f]).collect();
            }
            ba_blend::mesh::MeshDomain::Edge => {
                if let Some(source) = coarse.colors.iter().find(|a| a.name == color.name) {
                    color.values = sources.iter().map(|&e| source.values.get(e).copied().unwrap_or_default()).collect();
                }
            }
            _ => {}
        }
    }
    if mesh.layers.iter().any(|layer| layer.domain == ba_blend::mesh::MeshDomain::Edge) {
        for layer in mesh.layers.iter_mut().filter(|layer| layer.domain == ba_blend::mesh::MeshDomain::Edge && !layer.single) {
            if let Some(source) = coarse.layer(&layer.name) {
                *layer = source.gather(&sources);
                if matches!(layer.data_type, ba_blend::mesh::ATTR_BYTE_COLOR | ba_blend::mesh::ATTR_FLOAT_COLOR) {
                    super::layer_maps::clear_elements(layer, &sources);
                }
            }
        }
    }
    mesh.edges = layout.edges.into();
    mesh.corner_edges = layout.corner_edges.into();
    mesh.sharp_edge = sharp_edge.into();
    if already_ordered { return Some(()); }
    mesh.corner_verts = layout.corner_verts.into();
    mesh.material_indices = materials.into();
    mesh.sharp_face = sharp.into();
    mesh.uvs = uvs.into();
    for (idx, layer) in mesh.uv_maps.iter_mut().enumerate() {
        if Some(idx) == active_idx {
            layer.values = mesh.uvs.clone();
        } else {
            layer.values = order.iter().map(|&c| layer.values[c]).collect::<Vec<_>>().into();
        }
    }
    for attr in &mut mesh.float2_attributes {
        if attr.domain == ba_blend::mesh::MeshDomain::Corner {
            if let Some(m) = mesh.uv_maps.iter().find(|l| l.name == attr.name) {
                attr.values = m.values.clone();
            } else {
                attr.values = order.iter().map(|&c| attr.values[c]).collect::<Vec<_>>().into();
            }
        }
    }
    for color in &mut mesh.colors {
        if color.domain == ba_blend::mesh::MeshDomain::Corner {
            color.values = order.iter().map(|&c| color.values[c]).collect();
        }
    }
    use ba_blend::mesh::CustomNormals;
    match &mut mesh.custom_normals {
        Some(CustomNormals::Float(Corner, values)) if values.len() == order.len() => {
            *values = order.iter().map(|&c| values[c]).collect();
        }
        Some(CustomNormals::Encoded(Corner, values)) if values.len() == order.len() => {
            *values = order.iter().map(|&c| values[c]).collect();
        }
        _ => {}
    }
    Some(())
}
