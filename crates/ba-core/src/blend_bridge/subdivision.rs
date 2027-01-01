//! The subdivision planner returns a refined control cage. Blender's default
//! Catmull-Clark modifier samples the *limit* surface at those vertices.
//! After the first subdivision all faces are quads, so the limit masks use
//! only the one-ring, even at extraordinary vertices.
use anyhow::{Result, ensure};
use ba_blend::mesh::Mesh;
use ba_geonodes_gpu::{Engine, Mesh as Cage, Topology};
use glam::{Vec3, Vec4};
use std::cell::{Cell, RefCell};
use crate::blend_bridge::shared_plan::SharedPlans;
use std::{collections::HashMap, sync::Arc};

#[derive(Default)]
pub(super) struct LimitTangents {
    offsets: Vec<u32>,
    ids: Vec<u32>,
    values: Vec<[f32; 3]>,
}

impl LimitTangents {
    pub(super) fn lookup(&self, vertex: u32, neighbor: u32) -> Option<Vec3> {
        let u = vertex as usize;
        let start = *self.offsets.get(u)? as usize;
        let end = *self.offsets.get(u + 1)? as usize;
        (start..end)
            .find_map(|k| (self.ids.get(k) == Some(&neighbor)).then(|| Vec3::from(self.values[k])))
    }

    fn remap(&mut self, map: &[u32]) {
        let n = map.len();
        let old_n = self.offsets.len().saturating_sub(1);
        let mut counts = vec![0u32; n];
        for old_u in 0..old_n {
            let new_u = map[old_u] as usize;
            if new_u >= n {
                continue;
            }
            let start = self.offsets[old_u] as usize;
            let end = self.offsets[old_u + 1] as usize;
            for &old_v in &self.ids[start..end] {
                let old_v = old_v as usize;
                if old_v < map.len() && (map[old_v] as usize) < n {
                    counts[new_u] += 1;
                }
            }
        }
        let mut offsets = vec![0u32; n + 1];
        for i in 0..n {
            offsets[i + 1] = offsets[i] + counts[i];
        }
        let mut cursor = offsets[..n].to_vec();
        let mut ids = vec![0u32; offsets[n] as usize];
        let mut values = vec![[0.0f32; 3]; offsets[n] as usize];
        for old_u in 0..old_n {
            let new_u = map[old_u] as usize;
            if new_u >= n {
                continue;
            }
            let start = self.offsets[old_u] as usize;
            let end = self.offsets[old_u + 1] as usize;
            for k in start..end {
                let old_v = self.ids[k] as usize;
                if old_v >= map.len() {
                    continue;
                }
                let new_v = map[old_v];
                if new_v as usize >= n {
                    continue;
                }
                let slot = cursor[new_u] as usize;
                cursor[new_u] += 1;
                ids[slot] = new_v;
                values[slot] = self.values[k];
            }
        }
        *self = Self {
            offsets,
            ids,
            values,
        };
    }
}

thread_local! {
    static CAPTURE_TANGENTS: Cell<bool> = const { Cell::new(false) };
    static LIMIT_TANGENTS: RefCell<Option<LimitTangents>> = const { RefCell::new(None) };
}

pub(super) fn capturing_tangents() -> bool {
    CAPTURE_TANGENTS.with(Cell::get)
}

pub(super) fn begin_limit_tangents() {
    CAPTURE_TANGENTS.with(|a| a.set(true));
    LIMIT_TANGENTS.with(|t| *t.borrow_mut() = None);
}

pub(super) fn take_limit_tangents() -> Option<LimitTangents> {
    CAPTURE_TANGENTS.with(|a| a.set(false));
    LIMIT_TANGENTS.with(|t| t.borrow_mut().take())
}

fn remap_limit_tangents(map: &[u32]) {
    LIMIT_TANGENTS.with(|cell| {
        if let Some(t) = cell.borrow_mut().as_mut() {
            t.remap(map);
        }
    });
}

fn build_limit_tangents(positions: &[Vec4], mesh: &Cage) -> Option<LimitTangents> {
    let nv = positions.len();
    let mut counts = vec![0u32; nv];
    let mut face_count = 0usize;
    for face in mesh.topology.faces() {
        if face.len() != 4 {
            return None;
        }
        for &v in face {
            let v = v as usize;
            if v >= nv {
                return None;
            }
            counts[v] += 1;
        }
        face_count += 1;
    }
    if face_count == 0 {
        return None;
    }
    let mut offsets = vec![0u32; nv + 1];
    for i in 0..nv {
        offsets[i + 1] = offsets[i] + counts[i];
    }
    let total = offsets[nv] as usize;
    let mut cursor = offsets[..nv].to_vec();
    let mut next = vec![0u32; total];
    let mut prev = vec![0u32; total];
    let mut diag = vec![0u32; total];
    for face in mesh.topology.faces() {
        for k in 0..4 {
            let v = face[k] as usize;
            let slot = cursor[v] as usize;
            cursor[v] += 1;
            next[slot] = face[(k + 1) % 4];
            prev[slot] = face[(k + 3) % 4];
            diag[slot] = face[(k + 2) % 4];
        }
    }
    let mut out_offsets = Vec::with_capacity(nv + 1);
    let mut out_ids = Vec::new();
    let mut out_values = Vec::new();
    for v in 0..nv {
        out_offsets.push(out_ids.len() as u32);
        let start = offsets[v] as usize;
        let end = offsets[v + 1] as usize;
        let n = end - start;
        if n < 3 {
            continue;
        }
        let mut local: Vec<(u32, u32, u32)> =
            (start..end).map(|k| (next[k], prev[k], diag[k])).collect();
        local.sort_unstable_by_key(|e| e.0);
        if local.windows(2).any(|w| w[0].0 == w[1].0) {
            continue;
        }
        let mut edges = Vec::with_capacity(n);
        let mut diags = Vec::with_capacity(n);
        let first = local[0].0;
        let mut cur = first;
        let mut ok = true;
        for _ in 0..n {
            let Ok(idx) = local.binary_search_by_key(&cur, |e| e.0) else {
                ok = false;
                break;
            };
            edges.push(cur);
            diags.push(local[idx].2);
            cur = local[idx].1;
        }
        if !ok || cur != first {
            continue;
        }
        let mut unique = edges.clone();
        unique.sort_unstable();
        unique.dedup();
        if unique.len() != n {
            continue;
        }
        let nf = n as f64;
        let theta = std::f64::consts::TAU / nf;
        let ct = theta.cos();
        let divisor = (ct + 5.0) + ((ct + 9.0) * (ct + 1.0)).sqrt();
        if divisor <= 0.0 {
            continue;
        }
        let coeff = (16.0 / nf / divisor) * 0.5 / (nf + 5.0);
        for (j, &neighbor) in edges.iter().enumerate() {
            let mut t = [0.0f64; 3];
            for i in 0..n {
                let a = (i as f64 - j as f64) * theta;
                // The first Fourier mode of the ring's left eigenvector.
                let we = coeff * (1.0 + ct + ((1.0 + ct) * (9.0 + ct)).sqrt()) * a.cos();
                let wd = coeff * (a.cos() + (a + theta).cos());
                let pe = positions[edges[i] as usize].truncate();
                let pd = positions[diags[i] as usize].truncate();
                t[0] += we * pe.x as f64 + wd * pd.x as f64;
                t[1] += we * pe.y as f64 + wd * pd.y as f64;
                t[2] += we * pe.z as f64 + wd * pd.z as f64;
            }
            out_ids.push(neighbor);
            out_values.push([t[0] as f32, t[1] as f32, t[2] as f32]);
        }
    }
    out_offsets.push(out_ids.len() as u32);
    Some(LimitTangents {
        offsets: out_offsets,
        ids: out_ids,
        values: out_values,
    })
}

enum LimitRow {
    Identity,
    Boundary { vertices: [u32; 2], control: bool },
    Interior { from: u32, valence: u32 },
}

struct RingPlan {
    refined: Arc<Topology>,
    rows: Vec<LimitRow>,
    /// For each interior row, incident quad-corner indices in face order.
    incidences: Vec<u32>,
    bytes: usize,
}

struct RingKey {
    refined: Arc<Topology>,
    coarse: Option<Arc<Topology>>,
    vertices: usize,
    coarse_vertices: usize,
}

static RING_PLANS: SharedPlans<RingKey, Option<Arc<RingPlan>>> = SharedPlans::new(32 << 20, 16);

impl RingPlan {
    fn compile(mesh: &Cage, coarse: Option<&Cage>) -> Result<Self> {
        let vertices = mesh.vertex_count();
        let corners = &mesh.topology.indices;
        ensure!(mesh.topology.face_offsets.windows(2).all(|w| w[1] - w[0] == 4), "invalid subdivision quad");
        let mut offsets = vec![0u32; vertices + 1];
        for &vertex in corners {
            offsets[vertex as usize + 1] += 1;
        }
        for i in 0..vertices { offsets[i + 1] += offsets[i]; }
        let mut incidences = vec![0; corners.len()];
        for (corner, &vertex) in corners.iter().enumerate() {
            let slot = &mut offsets[vertex as usize];
            incidences[*slot as usize] = corner as u32;
            *slot += 1;
        }
        // The write cursor is now each row's end offset. Restore the starts.
        offsets.copy_within(..vertices, 1);
        offsets[0] = 0;
        let pins = coarse.map(ba_geonodes_gpu::subdivision_junctions).transpose()?.unwrap_or_default();
        // Count half-edges of one vertex at a time. The corner CSR is
        // already needed for the limit stencil; no global edge hash table.
        let mut edges: Vec<(u32, u32, i32)> = Vec::new();
        let mut high_valence = rustc_hash::FxHashMap::<u32, (u32, i32)>::default();
        let rows = offsets.windows(2).enumerate().map(|(index, w)| {
            if pins.get(index) == Some(&true) { return LimitRow::Identity; }
            let [from, to] = [w[0], w[1]];
            let valence = to - from;
            edges.clear();
            high_valence.clear();
            for &corner in &incidences[from as usize..to as usize] {
                let q = corner as usize;
                let quad = q & !3;
                for (neighbor, direction) in [
                    (corners[quad | ((q + 1) & 3)], 1),
                    (corners[quad | ((q + 3) & 3)], -1),
                ] {
                    if valence > 16 {
                        let (count, balance) = high_valence.entry(neighbor).or_default();
                        *count += 1;
                        *balance += direction;
                    } else if let Some((_, count, balance)) = edges.iter_mut().find(|e| e.0 == neighbor) {
                        *count += 1;
                        *balance += direction;
                    } else {
                        edges.push((neighbor, 1, direction));
                    }
                }
            }
            let mut boundary = [0; 2];
            let (mut ends, mut non_manifold) = (0, 0);
            let mut count_boundary = |neighbor, count, balance| {
                if count == 2 && balance == 0 { return; }
                if let Some(end) = boundary.get_mut(ends) { *end = neighbor; }
                ends += 1;
                non_manifold += usize::from(count >= 2);
            };
            if valence > 16 {
                for (&neighbor, &(count, balance)) in &high_valence { count_boundary(neighbor, count, balance); }
            } else {
                for &(neighbor, count, balance) in &edges { count_boundary(neighbor, count, balance); }
            }
            match ends {
                0 if valence >= 3 => LimitRow::Interior { from, valence },
                2 if non_manifold != 1 => LimitRow::Boundary { vertices: boundary, control: valence == 1 },
                _ => LimitRow::Identity,
            }
        }).collect::<Vec<_>>();
        let topology_bytes = |topology: &Topology| {
            (topology.indices.capacity() + topology.face_offsets.capacity()) * size_of::<u32>()
        };
        let bytes = size_of::<Self>() + rows.capacity() * size_of::<LimitRow>()
            + incidences.capacity() * size_of::<u32>()
            + topology_bytes(&mesh.topology) + coarse.map_or(0, |cage| topology_bytes(&cage.topology));
        Ok(Self { refined: Arc::clone(&mesh.topology), rows, incidences, bytes })
    }

    fn project(&self, positions: &[Vec4], controls: Option<(&[Vec4], f32)>) -> Result<Vec<Vec4>> {
        let corners = &self.refined.indices;
        let mut result = Vec::with_capacity(positions.len());
        for (index, (p, row)) in positions.iter().zip(&self.rows).enumerate() {
            let p = p.truncate();
            let point = match *row {
                LimitRow::Identity => p,
                LimitRow::Interior { from, valence } => {
                    let mut neighbors = Vec3::ZERO;
                    let mut diagonal = Vec3::ZERO;
                    for &corner in &self.incidences[from as usize..(from + valence) as usize] {
                        let q = corner as usize;
                        let quad = q & !3;
                        neighbors += positions[corners[quad | ((q + 1) & 3)] as usize].truncate();
                        diagonal += positions[corners[quad | ((q + 2) & 3)] as usize].truncate();
                    }
                    let n = valence as f32;
                    (p * (n * n) + 4. * neighbors + diagonal) / (n * (n + 5.))
                }
                LimitRow::Boundary { vertices, control } => {
                    let mut boundary = Vec3::ZERO;
                    for v in vertices {
                        boundary += positions[v as usize].truncate();
                    }
                    let limit = (4. * p + boundary) / 6.;
                    // A single-face corner's displacement from the cubic
                    // limit shrinks by 1/4 per isolation step.
                    if control
                        && let Some((source, weight)) = controls
                        && let Some(original) = source.get(index)
                    {
                        limit + (original.truncate() - limit) * weight
                    } else {
                        limit
                    }
                }
            };
            ensure!(point.is_finite(), "non-finite subdivision limit");
            result.push(point.extend(1.));
        }
        Ok(result)
    }
}

pub(super) fn project(
    engine: &Engine,
    mesh: &mut Cage,
    corners: Option<(&Cage, u32, u32)>,
    source_has_two_faces_per_edge: bool,
) -> Result<()> {
    if source_has_two_faces_per_edge && !CAPTURE_TANGENTS.with(Cell::get)
        && let Some((coarse, levels, quality)) = corners
        && super::osd_limit::try_project(engine, coarse, mesh, levels, quality)?
    {
        return Ok(());
    }
    let positions = mesh.positions.cpu()?;
    if CAPTURE_TANGENTS.with(|a| a.get())
        && let Some(tangents) = build_limit_tangents(positions, mesh)
    {
        LIMIT_TANGENTS.with(|cell| *cell.borrow_mut() = Some(tangents));
    }
    let coarse = corners.map(|(cage, _, _)| cage);
    let controls = match corners {
        Some((coarse, _, quality)) => Some((coarse.positions.cpu()?, 0.25f32.powi(quality as i32))),
        None => None,
    };
    let coarse_vertices = coarse.map_or(0, Cage::vertex_count);
    let plan = RING_PLANS.get(
        |key| key.vertices == positions.len() && key.coarse_vertices == coarse_vertices
            && key.refined == mesh.topology && key.coarse.as_ref() == coarse.map(|cage| &cage.topology),
        || RingKey {
            refined: Arc::clone(&mesh.topology),
            coarse: coarse.map(|cage| Arc::clone(&cage.topology)),
            vertices: positions.len(),
            coarse_vertices,
        },
        || {
            let plan = RingPlan::compile(mesh, coarse).ok();
            let bytes = plan.as_ref().map_or(usize::MAX, |plan| size_of::<RingKey>() + plan.bytes);
            (plan.map(Arc::new), bytes)
        },
    );
    let result = if let Some(plan) = plan {
        plan.project(positions, controls)?
    } else {
        RingPlan::compile(mesh, coarse)?.project(positions, controls)?
    };
    *mesh = mesh.with_positions(engine, engine.upload_owned(result)?)?;
    Ok(())
}

// The evaluator numbers new edge points in first-loop order, while
// Blender uses the original Mesh edge domain. Only reindex a single
// refinement of the original cage. Corner-domain attributes don't move.
pub(super) fn restore_order(original: &Mesh, output: &mut Mesh) {
    let first = original.positions.len();
    if original.corner_edges.len() != original.corner_verts.len()
        || first + original.edges.len() + original.face_count() != output.positions.len()
    {
        return;
    }
    let mut seen = vec![false; original.edges.len()];
    let mut indices = Vec::with_capacity(original.edges.len());
    for &edge in &original.corner_edges {
        let Some(used) = seen.get_mut(edge as usize) else {
            return;
        };
        if !*used {
            *used = true;
            indices.push(first + edge as usize);
        }
    }
    if indices.len() != original.edges.len() {
        return;
    }
    let mut map: Vec<u32> = (0..output.positions.len() as u32).collect();
    for (k, &dest) in indices.iter().enumerate() {
        if first + k < map.len() && dest < map.len() {
            map[first + k] = dest as u32;
        }
    }
    remap_limit_tangents(&map);
    let old = output.positions[first..first + indices.len()].to_vec();
    for (&dest, p) in indices.iter().zip(old) {
        output.positions[dest] = p;
    }
    if output.weights.len() == output.positions.len() {
        let mut from = (0..output.weights.len()).collect::<Vec<_>>();
        for (i, &dest) in indices.iter().enumerate() {
            from[dest] = first + i;
        }
        output.weights = from.into_iter().map(|i| &output.weights[i]).collect();
    }
    for color in &mut output.colors {
        if color.domain == ba_blend::mesh::MeshDomain::Point
            && color.values.len() == output.positions.len()
        {
            let old_c = color.values[first..first + indices.len()].to_vec();
            for (&dest, c) in indices.iter().zip(old_c) {
                color.values[dest] = c;
            }
        }
    }
    for attr in &mut output.float2_attributes {
        if attr.domain == ba_blend::mesh::MeshDomain::Point
            && attr.values.len() == output.positions.len()
        {
            let mut vals = attr.values.to_vec();
            let old_a = vals[first..first + indices.len()].to_vec();
            for (&dest, a) in indices.iter().zip(old_a) {
                vals[dest] = a;
            }
            attr.values = vals.into();
        }
    }
    let points = output.positions.len();
    let mut order: Vec<usize> = (0..points).collect();
    for (k, &dest) in indices.iter().enumerate() {
        order[dest] = first + k;
    }
    super::layer_maps::reorder(output, Some(&order), None, None);
    // Edge endpoints and face corners use the same remapped point indices.
    for v in output.corner_verts.iter_mut().chain(output.edges.iter_mut().flatten()) {
        *v = map[*v as usize] as i32;
    }
}

// Blender evaluates Catmull-Clark at resolution (1 << levels) + 1 and lays
// out the result as: coarse vertices, then every coarse edge's interior in
// edge-list order from edge[0] to edge[1], then each face's grid (rows along
// the face's corner order). The planner instead keeps the nested refinement
// vertex order, so use the authored edge directions and
// map each nested vertex back to Blender's layout. A cage made of repeated
// copies of the authored mesh (Array without merging) inherits the authored
// edge order and directions per copy.
struct BaseCage {
    verts: usize,
    topology: Arc<Topology>,
    edges: Vec<[u32; 2]>,
    edge_map: rustc_hash::FxHashMap<(u32, u32), usize>,
}

fn base_edge_key(a: u32, b: u32) -> (u32, u32) {
    if a < b { (a, b) } else { (b, a) }
}

fn repeated_faces(authored: &Mesh, topology: &Topology, copies: usize) -> bool {
    if authored.face_count().checked_mul(copies) != Some(topology.face_count()) {
        return false;
    }
    let mut faces = topology.faces();
    for copy in 0..copies {
        let offset = (copy * authored.positions.len()) as u32;
        for fi in 0..authored.face_count() {
            let Some(expected) = authored.face_verts(fi) else {
                return false;
            };
            let actual = faces.next().unwrap();
            if expected.len() != actual.len() {
                return false;
            }
            let direct = expected
                .iter()
                .zip(actual)
                .all(|(&v, &w)| w == v as u32 + offset);
            let reverse = expected
                .iter()
                .rev()
                .zip(actual)
                .all(|(&v, &w)| w == v as u32 + offset);
            let mirror = expected[..1]
                .iter()
                .chain(expected[1..].iter().rev())
                .zip(actual)
                .all(|(&v, &w)| w == v as u32 + offset);
            if !direct && !reverse && !mirror {
                return false;
            }
        }
    }
    true
}

impl BaseCage {
    fn new(authored: &Mesh, cage: &Cage) -> Option<Self> {
        let topology = &cage.topology;
        let v = authored.positions.len();
        if topology.face_count() == 0 || v == 0 {
            return None;
        }
        let n = cage.vertex_count();
        let direct = v == n && topology.face_count() == authored.face_count()
            && topology.faces().enumerate().all(|(fi, face)| {
                authored.face_verts(fi)
                    .is_some_and(|f| f.iter().map(|&v| v as u32).eq(face.iter().copied()))
            });
        let copies = if direct {
            1
        } else {
            if !n.is_multiple_of(v) {
                return None;
            }
            let copies = n / v;
            if copies < 2 || !repeated_faces(authored, topology, copies) {
                return None;
            }
            copies
        };
        let mut edges = Vec::with_capacity(authored.edges.len().checked_mul(copies)?);
        for copy in 0..copies {
            let offset = (copy * v) as u32;
            for &[a, b] in &authored.edges {
                if a < 0 || b < 0 {
                    return None;
                }
                let a = a as u32 + offset;
                let b = b as u32 + offset;
                if a as usize >= n || b as usize >= n || a == b {
                    return None;
                }
                edges.push([a, b]);
            }
        }
        Self::from_parts(n, Arc::clone(topology), edges)
    }

    fn authored(mesh: &Mesh) -> Option<Self> {
        let n = mesh.positions.len();
        let mut topology = Topology {
            face_offsets: Vec::with_capacity(mesh.face_count() + 1),
            indices: Vec::with_capacity(mesh.corner_verts.len()),
        };
        topology.face_offsets.push(0);
        for fi in 0..mesh.face_count() {
            for &v in mesh.face_verts(fi)? {
                if v < 0 || v as usize >= n {
                    return None;
                }
                topology.indices.push(v as u32);
            }
            topology.face_offsets.push(topology.indices.len() as u32);
        }
        let mut edges = Vec::with_capacity(mesh.edges.len());
        for &[a, b] in &mesh.edges {
            if a < 0 || b < 0 || a as usize >= n || b as usize >= n || a == b {
                return None;
            }
            edges.push([a as u32, b as u32]);
        }
        Self::from_parts(n, Arc::new(topology), edges)
    }

    fn face(&self, index: usize) -> Option<&[u32]> {
        let offsets = self.topology.face_offsets.get(index..index.checked_add(2)?)?;
        Some(self.topology.indices.get(offsets[0] as usize..offsets[1] as usize).unwrap_or(&[]))
    }

    fn from_parts(verts: usize, topology: Arc<Topology>, edges: Vec<[u32; 2]>) -> Option<Self> {
        if topology.face_count() == 0 || edges.is_empty() {
            return None;
        }
        let mut edge_map = rustc_hash::FxHashMap::with_capacity_and_hasher(edges.len(), Default::default());
        for (i, &[a, b]) in edges.iter().enumerate() {
            if edge_map.insert(base_edge_key(a, b), i).is_some() {
                return None;
            }
        }
        for face in topology.faces() {
            for i in 0..face.len() {
                let a = face[i];
                let b = face[(i + 1) % face.len()];
                if !edge_map.contains_key(&base_edge_key(a, b)) {
                    return None;
                }
            }
        }
        Some(Self {
            verts,
            topology,
            edges,
            edge_map,
        })
    }
}

fn corner_offset(c: u32) -> (u32, u32) {
    (
        if c == 1 || c == 2 { 1 } else { 0 },
        if c >= 2 { 1 } else { 0 },
    )
}

fn edge_target(
    base: &BaseCage,
    face: &[u32],
    corner: usize,
    s: u32,
    max: u32,
    nv: usize,
    edge_start: usize,
) -> Option<usize> {
    let va = face[corner];
    let vb = face[(corner + 1) % face.len()];
    let &e = base.edge_map.get(&base_edge_key(va, vb))?;
    let [a, b] = base.edges[e];
    let k = if a == va && b == vb {
        s
    } else if a == vb && b == va {
        max.checked_sub(s)?
    } else {
        return None;
    };
    if k == 0 || k >= max || k as usize > nv {
        return None;
    }
    Some(edge_start + e * nv + (k as usize - 1))
}

fn ptex_target(
    base: &BaseCage,
    key: (u32, u32, u32, u32),
    max: u32,
    nv: usize,
    edge_start: usize,
    inner_starts: &[usize],
) -> Option<usize> {
    let (face_id, patch, ix, iy) = key;
    let face = base.face(face_id as usize)?;
    let n = face.len();
    let start = *inner_starts.get(face_id as usize)?;
    if n == 4 {
        if patch != 0 || ix > max || iy > max {
            return None;
        }
        if ix == 0 && iy == 0 {
            return Some(face[0] as usize);
        }
        if ix == max && iy == 0 {
            return Some(face[1] as usize);
        }
        if ix == max && iy == max {
            return Some(face[2] as usize);
        }
        if ix == 0 && iy == max {
            return Some(face[3] as usize);
        }
        let (corner, s) = if iy == 0 {
            (0, ix)
        } else if ix == max {
            (1, iy)
        } else if iy == max {
            (2, max - ix)
        } else if ix == 0 {
            (3, max - iy)
        } else {
            if ix >= max || iy >= max {
                return None;
            }
            return Some(start + (iy as usize - 1) * nv + (ix as usize - 1));
        };
        return edge_target(base, face, corner, s, max, nv, edge_start);
    }
    let half = max / 2;
    if patch as usize >= n || ix > half || iy > half {
        return None;
    }
    let patch_i = patch as usize;
    if ix == 0 && iy == 0 {
        return Some(face[patch_i] as usize);
    }
    if iy == 0 {
        return edge_target(base, face, patch_i, ix, max, nv, edge_start);
    }
    if ix == 0 {
        let prev = (patch_i + n - 1) % n;
        return edge_target(base, face, prev, max - iy, max, nv, edge_start);
    }
    if ix == half && iy == half {
        return Some(start);
    }
    let per_patch = (half as usize - 1) * half as usize;
    if iy == half {
        if ix >= half {
            return None;
        }
        let prev = (patch_i + n - 1) % n;
        let pos = (ix as usize - 1) * half as usize + (half as usize - 1);
        return Some(start + 1 + prev * per_patch + pos);
    }
    if ix <= half && iy >= 1 && iy < half {
        let pos = (iy as usize - 1) * half as usize + (ix as usize - 1);
        return Some(start + 1 + patch_i * per_patch + pos);
    }
    None
}

// Start of every coarse face's interior block in Blender's vertex layout.
fn inner_starts(base: &BaseCage, max: u32, vcount: usize) -> Option<Vec<usize>> {
    let nv = max as usize - 1;
    let half = max as usize / 2;
    let mut cursor = base.verts.checked_add(base.edges.len().checked_mul(nv)?)?;
    let mut starts = Vec::with_capacity(base.topology.face_count());
    for face in base.topology.faces() {
        starts.push(cursor);
        let add = if face.len() == 4 {
            nv.checked_mul(nv)?
        } else {
            ((half - 1).checked_mul(half)?)
                .checked_mul(face.len())?
                .checked_add(1)?
        };
        cursor = cursor.checked_add(add)?;
    }
    (cursor == vcount).then_some(starts)
}

struct LevelOrderKey {
    dimensions: (usize, usize, usize, u32),
    authored_edges: Vec<[i32; 2]>,
    authored_corners: Vec<i32>,
    authored_offsets: Vec<i32>,
    coarse: Arc<Topology>,
    refined_corners: Vec<i32>,
    refined_offsets: Vec<i32>,
}

struct LevelOrder {
    base: BaseCage,
    target: Vec<u32>,
}

static LEVEL_ORDER: SharedPlans<LevelOrderKey, Option<Arc<LevelOrder>>> =
    SharedPlans::new(8 << 20, 16);

fn compile_level_order(authored: &Mesh, cage: &Cage, levels: u32, output: &Mesh) -> Option<LevelOrder> {
    let base = BaseCage::new(authored, cage)?;
    let max = 1u32.checked_shl(levels)?;
    let nverts = cage.vertex_count();
    let vcount = output.positions.len();
    let per_corner = 4usize.pow(levels - 1);
    let (quads, tail) = output.corner_verts.as_chunks::<4>();
    if !tail.is_empty()
        || cage.topology.indices.len().checked_mul(per_corner) != Some(quads.len())
        || output.face_offsets.len() != quads.len() + 1
        || output
            .face_offsets
            .iter()
            .enumerate()
            .any(|(i, &v)| v as usize != 4 * i)
    {
        return None;
    }
    let nv = max as usize - 1;
    let edge_start = nverts;
    let inner_starts = inner_starts(&base, max, vcount)?;
    // A patch coordinate determines its Blender index directly. Check
    // consistency through the vertex permutation instead of materializing
    // four hash entries per quad and then walking that table again.
    let mut target = vec![u32::MAX; vcount];
    for (i, t) in target.iter_mut().take(edge_start).enumerate() {
        *t = u32::try_from(i).ok()?;
    }
    // The planner emits children in parent-loop order. A quad's
    // ordinal within a coarse corner is therefore a base-four address:
    // each digit selects the next rotated child. Decode directly from
    // the final stream instead of rebuilding every intermediate cage.
    let mut blocks = quads.chunks_exact(per_corner);
    for (fi, face) in base.topology.faces().enumerate() {
        for loop_index in 0..face.len() {
            let block = blocks.next()?;
            for (ordinal, quad) in block.iter().enumerate() {
                let (patch, mut start, mut x, mut y) = if face.len() == 4 {
                    let corner = loop_index as u32;
                    let (dx, dy) = corner_offset(corner);
                    (0, corner, dx, dy)
                } else {
                    (loop_index as u32, 0, 0, 0)
                };
                for depth in (0..levels - 1).rev() {
                    let child = ((ordinal >> (2 * depth)) & 3) as u32;
                    start = (start + child) & 3;
                    let (dx, dy) = corner_offset(start);
                    x = 2 * x + dx;
                    y = 2 * y + dy;
                }
                for (pos, &vid) in quad.iter().enumerate() {
                    let (dx, dy) = corner_offset((start + pos as u32) & 3);
                    let key = (fi as u32, patch, x + dx, y + dy);
                    let dest = ptex_target(&base, key, max, nv, edge_start, &inner_starts)?;
                    let dest = u32::try_from(dest).ok()?;
                    let slot = target.get_mut(vid as usize)?;
                    if *slot != u32::MAX && *slot != dest {
                        return None;
                    }
                    *slot = dest;
                }
            }
        }
    }
    let mut seen = vec![false; vcount];
    for &t in &target {
        if std::mem::replace(seen.get_mut(t as usize)?, true) {
            return None;
        }
    }
    Some(LevelOrder { base, target })
}

pub(super) fn restore_level_order(
    authored: &Mesh, cage: &Cage, levels: u32, output: &mut Mesh,
    provenance: Option<&mut super::layer_maps::Provenance>,
) {
    if !(1..=11).contains(&levels) {
        return;
    }
    let vcount = output.positions.len();
    let dimensions = (authored.positions.len(), cage.vertex_count(), vcount, levels);
    let Some(plan) = LEVEL_ORDER.get(
        |key| key.dimensions == dimensions
            && key.authored_edges == authored.edges
            && key.authored_corners == authored.corner_verts
            && key.authored_offsets == authored.face_offsets
            && key.coarse == cage.topology
            && key.refined_corners == output.corner_verts
            && key.refined_offsets == output.face_offsets,
        || LevelOrderKey {
            dimensions,
            authored_edges: authored.edges.to_vec(),
            authored_corners: authored.corner_verts.to_vec(),
            authored_offsets: authored.face_offsets.to_vec(),
            coarse: Arc::clone(&cage.topology),
            refined_corners: output.corner_verts.to_vec(),
            refined_offsets: output.face_offsets.to_vec(),
        },
        || {
            let plan = compile_level_order(authored, cage, levels, output);
            let bytes = size_of::<LevelOrderKey>()
                + size_of_val(authored.edges.as_slice())
                + size_of_val(authored.corner_verts.as_slice())
                + size_of_val(authored.face_offsets.as_slice())
                + size_of_val(cage.topology.indices.as_slice())
                + size_of_val(cage.topology.face_offsets.as_slice())
                + size_of_val(output.corner_verts.as_slice())
                + size_of_val(output.face_offsets.as_slice())
                + plan.as_ref().map_or(0, |plan| {
                    size_of::<LevelOrder>() + size_of_val(plan.target.as_slice())
                        + size_of_val(plan.base.edges.as_slice())
                        + plan.base.edge_map.capacity() * size_of::<((u32, u32), usize)>()
                });
            (plan.map(Arc::new), bytes)
        },
    ) else {
        return;
    };
    let target = &plan.target;
    remap_limit_tangents(target);
    if let Some(provenance) = provenance {
        provenance.renumber_points(|v| target[v as usize]);
    }
    if !output.layers.is_empty() {
        let mut source = vec![0; vcount];
        for (old, &new) in target.iter().enumerate() {
            source[new as usize] = old;
        }
        super::layer_maps::reorder(output, Some(&source), None, None);
    }
    // Explicit edges and polygon corners use the same vertex numbering.
    for index in output.corner_verts.iter_mut().chain(output.edges.iter_mut().flatten()) {
        *index = target[*index as usize] as i32;
    }
    let mut positions = vec![[0.0f32; 3]; vcount];
    for (&dest, &point) in target.iter().zip(&output.positions) {
        positions[dest as usize] = point;
    }
    output.positions = positions.into();
    if output.weights.len() == vcount {
        let mut order = vec![0; vcount];
        for (source, &dest) in target.iter().enumerate() {
            order[dest as usize] = source;
        }
        output.weights = order.into_iter().map(|i| &output.weights[i]).collect();
    }
    for color in &mut output.colors {
        if color.domain == ba_blend::mesh::MeshDomain::Point && color.values.len() == vcount {
            let mut vals = vec![[0.0f32; 4]; vcount];
            for (&dest, &c) in target.iter().zip(&color.values) {
                vals[dest as usize] = c;
            }
            color.values = vals;
        }
    }
    for attr in &mut output.float2_attributes {
        if attr.domain == ba_blend::mesh::MeshDomain::Point && attr.values.len() == vcount {
            let mut vals = vec![[0.0f32; 2]; vcount];
            for (&dest, &a) in target.iter().zip(attr.values.iter()) {
                vals[dest as usize] = a;
            }
            attr.values = vals.into();
        }
    }
    // Multires reads its displacement grids in planner order first.
    if !CAPTURE_TANGENTS.with(Cell::get) {
        reorder_loops(&plan.base, levels, output);
    }
}

fn rotated(quad: [usize; 4], rotation: usize) -> [usize; 4] {
    std::array::from_fn(|k| quad[(k + 4 - rotation) % 4])
}

// subdiv_foreach_loops: the quads of every coarse face in Blender's order,
// each starting at the corner nearest its ptex grid origin.
fn subdivided_loops(base: &BaseCage, max: u32, inner_starts: &[usize]) -> Option<Vec<[usize; 4]>> {
    let edge_start = base.verts;
    let nv = max as usize - 1;
    let half = max as usize / 2;
    let mut out = Vec::new();
    for (face, &start) in base.topology.faces().zip(inner_starts) {
        let n = face.len();
        let inner = half - 1;
        let per_patch = half * inner;
        let first = start + 1;
        if n == 4 {
            for y in 1..nv {
                for x in 1..nv {
                    let v0 = start + (y - 1) * nv + (x - 1);
                    out.push([v0, v0 + 1, v0 + nv + 1, v0 + nv]);
                }
            }
        } else {
            for corner in 0..n {
                let patch = first + corner * per_patch;
                for y in 1..inner {
                    for x in 1..=inner {
                        let v0 = patch + (y - 1) * (inner + 1) + (x - 1);
                        out.push([v0, v0 + 1, v0 + inner + 2, v0 + inner + 1]);
                    }
                }
            }
            for corner in 0..n {
                if inner < 2 {
                    break;
                }
                let next = (corner + 1) % n;
                let mut current = first + corner * per_patch + inner;
                let mut other = first + next * per_patch + per_patch - half;
                let (mut v0, mut v1) = (current, other);
                for _ in 1..inner {
                    current += inner + 1;
                    other += 1;
                    out.push(rotated([v0, v1, other, current], 3));
                    (v0, v1) = (current, other);
                }
            }
            for corner in 0..n {
                if half < 2 {
                    break;
                }
                let end = first + corner * per_patch + per_patch - 1;
                let prev_end = first + ((corner + n - 1) % n) * per_patch + per_patch - 1;
                out.push(rotated([start, prev_end, end - 1, end], 2));
            }
        }
        for corner in 0..n {
            let prev = (corner + n - 1) % n;
            let (vert, prev_vert) = (face[corner], face[prev]);
            let &edge = base
                .edge_map
                .get(&base_edge_key(vert, face[(corner + 1) % n]))?;
            let &prev_edge = base.edge_map.get(&base_edge_key(prev_vert, vert))?;
            let flip = base.edges[edge][1] == vert;
            let prev_end = edge_start
                + prev_edge * nv
                + if base.edges[prev_edge][0] == prev_vert {
                    nv - 1
                } else {
                    0
                };
            let (mut v0, mut v3) = (vert as usize, prev_end);
            if n == 4 {
                let (side, stride) = match corner {
                    0 => (start, 1),
                    1 => (start + nv - 1, nv as isize),
                    2 => (start + nv * nv - 1, -1),
                    _ => (start + nv * (nv - 1), -(nv as isize)),
                };
                for i in 0..nv {
                    let v1 = edge_start + edge * nv + if flip { nv - 1 - i } else { i };
                    let v2 = side.checked_add_signed(stride * i as isize)?;
                    out.push(rotated([v0, v1, v2, v3], corner));
                    (v0, v3) = (v1, v2);
                }
                continue;
            }
            let patch = first + corner * per_patch;
            for i in 0..=inner {
                let v1 = edge_start + edge * nv + if flip { nv - 1 - i } else { i };
                let v2 = if inner >= 1 { patch + i } else { start };
                out.push([v0, v1, v2, v3]);
                (v0, v3) = (v1, v2);
            }
            let flip_prev = base.edges[prev_edge][1] == vert;
            (v0, v3) = (patch, prev_end);
            for i in 0..inner {
                let v1 = if i + 1 == inner {
                    first + prev * per_patch + inner
                } else {
                    v0 + inner + 1
                };
                let v2 = if flip_prev {
                    v3.checked_sub(1)?
                } else {
                    v3 + 1
                };
                out.push(rotated([v0, v1, v2, v3], 1));
                (v0, v3) = (v1, v2);
            }
        }
    }
    Some(out)
}

fn canonical(quad: [i32; 4]) -> ([i32; 4], usize) {
    let shift = (0..4).min_by_key(|&k| quad[k]).unwrap_or(0);
    (std::array::from_fn(|k| quad[(shift + k) % 4]), shift)
}

struct LoopKey {
    levels: u32,
    coarse_vertices: usize,
    fine_vertices: usize,
    coarse_topology: Arc<Topology>,
    coarse_edges: Vec<[u32; 2]>,
    source: Vec<i32>,
}

type LoopOrder = (Vec<usize>, Vec<usize>);
static LOOP_ORDER: SharedPlans<LoopKey, Option<Arc<LoopOrder>>> = SharedPlans::new(8 << 20, 16);

fn loop_order(
    base: &BaseCage, levels: u32, nverts: usize, quads: &[[i32; 4]],
) -> Option<(Vec<usize>, Vec<usize>)> {
    let max = 1u32 << levels;
    let starts = inner_starts(base, max, nverts)?;
    let loops = subdivided_loops(base, max, &starts)?;
    if loops.len() != quads.len() {
        return None;
    }
    // Each native coarse face's descendants are contiguous at every level.
    // Match within the face before using a map of the entire refined cage.
    let descendants = 1usize << (2 * (levels - 1));
    if let Some(order) = grouped_loop_order(base, descendants, quads, &loops) {
        return Some(order);
    }
    let mut lookup = HashMap::with_capacity(quads.len());
    for (face, &quad) in quads.iter().enumerate() {
        let (key, shift) = canonical(quad);
        if lookup.insert(key, (face, shift)).is_some() {
            return None;
        }
    }
    let mut corners = Vec::with_capacity(quads.len() * 4);
    let mut faces = Vec::with_capacity(quads.len());
    for quad in loops {
        let (key, shift) = canonical(quad.map(|v| v as i32));
        let (face, source_shift) = lookup.remove(&key)?;
        faces.push(face);
        corners.extend((0..4).map(|k| 4 * face + (source_shift + 4 - shift + k) % 4));
    }
    Some((corners, faces))
}

fn grouped_loop_order(
    base: &BaseCage, descendants: usize, quads: &[[i32; 4]], expected: &[[usize; 4]],
) -> Option<LoopOrder> {
    let mut corners = Vec::with_capacity(quads.len() * 4);
    let mut faces = Vec::with_capacity(quads.len());
    let mut start = 0;
    let mut lookup = HashMap::new();
    let mut push = |face, rotation| {
        faces.push(face);
        corners.extend((0..4).map(|k| 4 * face + ((rotation + k) & 3)));
    };
    for coarse in base.topology.faces() {
        let n = coarse.len().checked_mul(descendants)?;
        let end = start + n;
        let source = quads.get(start..end)?;
        let target = expected.get(start..end)?;
        if n <= 16 {
            let mut canonical_source = [([0; 4], 0); 16];
            let rows = &mut canonical_source[..n];
            for (row, &quad) in rows.iter_mut().zip(source) {
                *row = canonical(quad);
            }
            let mut used = 0u16;
            for &quad in target {
                let (wanted, shift) = canonical(quad.map(|v| v as i32));
                let i = rows.iter().position(|row| row.0 == wanted)?;
                if used & (1 << i) != 0 { return None; }
                used |= 1 << i;
                push(start + i, rows[i].1 + 4 - shift);
            }
        } else {
            lookup.clear();
            lookup.reserve(n);
            for (i, &quad) in source.iter().enumerate() {
                let (key, shift) = canonical(quad);
                if lookup.insert(key, (i, shift)).is_some() { return None; }
            }
            for &quad in target {
                let (key, shift) = canonical(quad.map(|v| v as i32));
                let (i, source_shift) = lookup.remove(&key)?;
                push(start + i, source_shift + 4 - shift);
            }
        }
        start = end;
    }
    (start == quads.len()).then_some((corners, faces))
}

// Vertices already follow Blender's layout. Reorder the quads, and rotate
// each one, to the loop stream subdiv_to_mesh writes. Corner and face
// values move with them.
fn reorder_loops(base: &BaseCage, levels: u32, output: &mut Mesh) -> Option<()> {
    if !(1..=11).contains(&levels) {
        return None;
    }
    let corners = output.corner_verts.len();
    let nverts = output.positions.len();
    let (quads, tail) = output.corner_verts.as_chunks::<4>();
    let optional = |len: usize, domain: usize| len == 0 || len == domain;
    let valid_domain = |d: ba_blend::mesh::MeshDomain, len: usize| match d {
        ba_blend::mesh::MeshDomain::Corner => len == corners,
        ba_blend::mesh::MeshDomain::Point => len == nverts,
        ba_blend::mesh::MeshDomain::Face => len == quads.len(),
        _ => false,
    };
    if !tail.is_empty()
        || output.face_offsets.len() != quads.len() + 1
        || output
            .face_offsets
            .iter()
            .enumerate()
            .any(|(i, &v)| v as usize != 4 * i)
        || !optional(output.uvs.len(), corners)
        || !optional(output.corner_edges.len(), corners)
        || !optional(output.material_indices.len(), quads.len())
        || !optional(output.sharp_face.len(), quads.len())
        || output
            .uv_maps
            .iter()
            .any(|l| l.domain != ba_blend::mesh::MeshDomain::Corner || l.values.len() != corners)
        || output
            .float2_attributes
            .iter()
            .any(|l| !valid_domain(l.domain, l.values.len()))
        || output
            .colors
            .iter()
            .any(|c| !valid_domain(c.domain, c.values.len()))
        || output.custom_normals.as_ref().is_some_and(|normals| {
            !matches!(normals, ba_blend::mesh::CustomNormals::Float(
                ba_blend::mesh::MeshDomain::Corner, values) if values.len() == corners)
        })
    {
        return None;
    }
    let plan = LOOP_ORDER.get(
        |key| key.levels == levels
            && key.coarse_vertices == base.verts && key.fine_vertices == nverts
            && key.coarse_edges == base.edges && key.coarse_topology == base.topology
            && key.source == output.corner_verts,
        || LoopKey {
            levels,
            coarse_vertices: base.verts,
            fine_vertices: nverts,
            coarse_topology: Arc::clone(&base.topology),
            coarse_edges: base.edges.clone(),
            source: output.corner_verts.to_vec(),
        },
        || {
            let plan = loop_order(base, levels, nverts, quads);
            let bytes = size_of::<LoopKey>() + size_of_val(base.edges.as_slice())
                + size_of_val(base.topology.indices.as_slice())
                + size_of_val(base.topology.face_offsets.as_slice())
                + size_of_val(output.corner_verts.as_slice())
                + plan.as_ref().map_or(0, |(order, faces)| {
                    (order.capacity() + faces.capacity()) * size_of::<usize>()
                });
            (plan.map(Arc::new), bytes)
        },
    )?;
    apply_loop_order(output, &plan.0, &plan.1);
    Some(())
}

fn apply_loop_order(output: &mut Mesh, order: &[usize], faces: &[usize]) {
    output.corner_verts = order.iter().map(|&c| output.corner_verts[c]).collect();
    let active_idx = output
        .uv_maps
        .iter()
        .position(|l| std::sync::Arc::ptr_eq(&output.uvs, &l.values));
    if !output.uvs.is_empty() {
        output.uvs = order.iter().map(|&c| output.uvs[c]).collect::<Vec<_>>().into();
    }
    for (idx, layer) in output.uv_maps.iter_mut().enumerate() {
        if Some(idx) == active_idx {
            layer.values = output.uvs.clone();
        } else {
            layer.values = order.iter().map(|&c| layer.values[c]).collect::<Vec<_>>().into();
        }
    }
    for attr in &mut output.float2_attributes {
        match attr.domain {
            ba_blend::mesh::MeshDomain::Corner => {
                if let Some(m) = output.uv_maps.iter().find(|l| l.name == attr.name) {
                    attr.values = m.values.clone();
                } else {
                    attr.values = order.iter().map(|&c| attr.values[c]).collect::<Vec<_>>().into();
                }
            }
            ba_blend::mesh::MeshDomain::Face => {
                attr.values = faces.iter().map(|&f| attr.values[f]).collect::<Vec<_>>().into();
            }
            _ => {}
        }
    }
    for color in &mut output.colors {
        match color.domain {
            ba_blend::mesh::MeshDomain::Corner => {
                color.values = order.iter().map(|&c| color.values[c]).collect();
            }
            ba_blend::mesh::MeshDomain::Face => {
                color.values = faces.iter().map(|&f| color.values[f]).collect();
            }
            _ => {}
        }
    }
    if let Some(ba_blend::mesh::CustomNormals::Float(ba_blend::mesh::MeshDomain::Corner, values)) =
        &mut output.custom_normals
    {
        *values = order.iter().map(|&c| values[c]).collect();
    }
    if !output.corner_edges.is_empty() {
        output.corner_edges = order.iter().map(|&c| output.corner_edges[c]).collect();
    }
    if !output.material_indices.is_empty() {
        output.material_indices = faces.iter().map(|&f| output.material_indices[f]).collect();
    }
    if !output.sharp_face.is_empty() {
        output.sharp_face = faces.iter().map(|&f| output.sharp_face[f]).collect();
    }
    super::layer_maps::reorder(output, None, Some(faces), Some(order));
}

/// Reorders a subdivided authored cage whose vertices follow Blender's
/// layout to Blender's face and corner order.
pub(super) fn restore_loop_order(authored: &Mesh, levels: u32, output: &mut Mesh) {
    if let Some(base) = BaseCage::authored(authored) {
        reorder_loops(&base, levels, output);
    }
}

#[cfg(test)]
#[test]
fn repeated_subdivision_faces_preserve_supported_winding() {
    let authored = Mesh {
        positions: vec![[0.0; 3]; 4].into(),
        corner_verts: vec![0, 1, 2, 3, 3, 2, 1].into(),
        face_offsets: vec![0, 4, 7].into(),
        ..Default::default()
    };
    let mut topology = Topology {
        indices: vec![
            0, 1, 2, 3, 3, 2, 1, // Direct.
            7, 6, 5, 4, 5, 6, 7, // Reversed.
            8, 11, 10, 9, 11, 9, 10, // Mirrored about the first loop.
        ],
        face_offsets: vec![0, 4, 7, 11, 14, 18, 21],
    };
    assert!(repeated_faces(&authored, &topology, 3));
    topology.indices[14..18].rotate_left(1); // Now exactly reversed.
    assert!(repeated_faces(&authored, &topology, 3));
    topology.indices[14..18].rotate_left(1); // Neither reversed nor first-loop-preserving.
    assert!(!repeated_faces(&authored, &topology, 3));
}
