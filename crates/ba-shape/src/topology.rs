//! Pure-Rust mesh topology inspection and inline buffer decoding.

use crate::{Geometry, MeshRef, Transform, cache::Lru};
use glam::{DVec3, Vec3};
use rayon::prelude::*;
use serde_json::Value;
use std::sync::{Arc, LazyLock, Mutex, OnceLock};

pub const PARALLEL_MESH: usize = 16 * 1024;

#[derive(Clone, Copy)]
struct EdgeRef {
    key: u64,
    corner: usize,
}

struct DisjointSet {
    parent: Vec<usize>,
    size: Vec<usize>,
}

impl DisjointSet {
    fn new(n: usize) -> Self {
        Self {
            parent: (0..n).collect(),
            size: vec![1; n],
        }
    }

    fn find(&mut self, mut x: usize) -> usize {
        while self.parent[x] != x {
            let p = self.parent[x];
            self.parent[x] = self.parent[p];
            x = p;
        }
        x
    }

    fn union(&mut self, a: usize, b: usize) {
        let (mut ra, mut rb) = (self.find(a), self.find(b));
        if ra == rb {
            return;
        }
        if self.size[ra] < self.size[rb] {
            std::mem::swap(&mut ra, &mut rb);
        }
        self.parent[rb] = ra;
        self.size[ra] += self.size[rb];
    }
}

fn triangle_cross_and_extent([a, b, c]: [DVec3; 3]) -> (DVec3, f64) {
    let (ab, ac, bc) = (b - a, c - a, c - b);
    let extent_sq = ab.length_squared().max(ac.length_squared()).max(bc.length_squared());
    (ab.cross(ac), extent_sq)
}

fn degenerate_triangle(points: [DVec3; 3]) -> bool {
    let (normal, extent_sq) = triangle_cross_and_extent(points);
    !normal.is_finite() || normal.length() <= 64. * f64::EPSILON * extent_sq
}

pub(crate) fn has_degenerate_triangles(geometry: &Geometry) -> bool {
    let bad = |face: &[u32; 3]| {
        degenerate_triangle(face.map(|i| Vec3::from_array(geometry.positions[i as usize]).as_dvec3()))
    };
    if geometry.indices.len() >= PARALLEL_MESH {
        geometry.indices.par_iter().with_min_len(4096).any(bad)
    } else {
        geometry.indices.iter().any(bad)
    }
}

fn has_world_degenerates(points: &[DVec3], faces: &[[u32; 3]]) -> bool {
    faces.iter().any(|face| degenerate_triangle(face.map(|i| points[i as usize])))
}

#[derive(Debug)]
pub struct Connectivity {
    pub closed: bool,
    pub boundary_edges: usize,
    pub non_manifold_edges: usize,
    components: usize,
    edges: usize,
    pub smooth_pairs: Vec<[u32; 2]>,
}

#[derive(Debug)]
pub struct TriangleMetrics {
    shortest_extent: f64,
    min_area_per_extent: f64,
    min_relative_area: f64,
    pub degenerate: usize,
}

impl Default for TriangleMetrics {
    fn default() -> Self {
        Self {
            shortest_extent: f64::INFINITY,
            min_area_per_extent: f64::INFINITY,
            min_relative_area: f64::INFINITY,
            degenerate: 0,
        }
    }
}

impl TriangleMetrics {
    fn add(mut self, positions: &[[f32; 3]], face: [u32; 3]) -> Self {
        if face.iter().any(|&i| i as usize >= positions.len()) {
            self.degenerate += 1;
            return self;
        }
        let (normal, extent_sq) = triangle_cross_and_extent(
            face.map(|i| Vec3::from_array(positions[i as usize]).as_dvec3()),
        );
        let extent = extent_sq.sqrt();
        let area = normal.length();
        if extent > 0. && area.is_finite() && extent.is_finite() {
            self.shortest_extent = self.shortest_extent.min(extent);
            self.min_area_per_extent = self.min_area_per_extent.min(area / extent);
            self.min_relative_area = self.min_relative_area.min(area / extent_sq);
        } else {
            self.min_relative_area = 0.;
        }
        if !normal.is_finite() || area <= 64. * f64::EPSILON * extent_sq {
            self.degenerate += 1;
        }
        self
    }

    fn merge(self, other: Self) -> Self {
        Self {
            shortest_extent: self.shortest_extent.min(other.shortest_extent),
            min_area_per_extent: self.min_area_per_extent.min(other.min_area_per_extent),
            min_relative_area: self.min_relative_area.min(other.min_relative_area),
            degenerate: self.degenerate + other.degenerate,
        }
    }
}

pub fn triangle_metrics(g: &Geometry) -> TriangleMetrics {
    let add = |stats: TriangleMetrics, &face: &[u32; 3]| stats.add(&g.positions, face);
    if g.indices.len() >= PARALLEL_MESH {
        g.indices.par_iter().with_min_len(4096)
            .fold(TriangleMetrics::default, add)
            .reduce(TriangleMetrics::default, TriangleMetrics::merge)
    } else {
        g.indices.iter().fold(TriangleMetrics::default(), add)
    }
}

type TopologyCache = Lru<[u8; 32], Arc<OnceLock<Arc<Connectivity>>>>;
static INDEX_TOPOLOGY: LazyLock<Mutex<TopologyCache>> =
    LazyLock::new(|| Mutex::new(Lru::new(512, 96 * 1024 * 1024)));

pub fn index_topology(geometry: &Geometry) -> Arc<Connectivity> {
    let mut hash = blake3::Hasher::new();
    hash.update(&(geometry.positions.len() as u64).to_ne_bytes());
    hash.update(bytemuck::cast_slice(&geometry.indices));
    let key = *hash.finalize().as_bytes();
    let slot = {
        let mut cache = INDEX_TOPOLOGY.lock().unwrap();
        cache.get(&key).unwrap_or_else(|| {
            let slot = Arc::new(OnceLock::new());
            // At most one smoothing pair per two corners.
            let bytes = 256usize.saturating_add(geometry.indices.len().saturating_mul(12));
            cache.insert(key, Arc::clone(&slot), bytes);
            slot
        })
    };
    Arc::clone(slot.get_or_init(|| Arc::new(connectivity(geometry))))
}

// Stable processing of the nonconstant bytes preserves corner order inside
// each edge, equivalent to the lexicographic (min, max, corner) order.
fn sort_edges(edges: &mut Vec<EdgeRef>) {
    if edges.len() < 2 {
        return;
    }
    let first = edges[0];
    let varying = edges.iter().fold(0, |bits, edge| bits | (first.key ^ edge.key));
    if varying == 0 {
        return;
    }
    let mut scratch = vec![first; edges.len()];
    for shift in (0..64).step_by(8) {
        if (varying >> shift) & 255 == 0 {
            continue;
        }
        let bucket = |e: &EdgeRef| ((e.key >> shift) & 255) as usize;
        let mut offsets = [0usize; 256];
        for edge in edges.iter() {
            offsets[bucket(edge)] += 1;
        }
        let mut next = 0;
        for count in &mut offsets {
            next += std::mem::replace(count, next);
        }
        for &edge in edges.iter() {
            let offset = &mut offsets[bucket(&edge)];
            scratch[*offset] = edge;
            *offset += 1;
        }
        std::mem::swap(edges, &mut scratch);
    }
}

/// Edge incidence is sorted in a flat vector instead of a per-edge hash map,
/// keeping memory bounded for meshes with hundreds of thousands of triangles.
fn connectivity(geometry: &Geometry) -> Connectivity {
    let faces = &geometry.indices;
    let vertex_count = geometry.positions.len();
    let mut degenerate = faces.is_empty();
    let mut used = vec![false; vertex_count];
    let mut sets = DisjointSet::new(vertex_count);
    let mut edges = Vec::with_capacity(faces.len().saturating_mul(3));

    for (face_index, &face) in faces.iter().enumerate() {
        if face.iter().any(|&i| i as usize >= vertex_count) {
            degenerate = true;
            continue;
        }
        if face[0] == face[1] || face[1] == face[2] || face[2] == face[0] {
            degenerate = true;
        }
        for &i in &face {
            used[i as usize] = true;
        }
        sets.union(face[0] as usize, face[1] as usize);
        sets.union(face[1] as usize, face[2] as usize);

        for k in 0..3 {
            let u = face[k];
            let v = face[(k + 1) % 3];
            if u == v {
                continue;
            }
            let key = (u64::from(u.min(v)) << 32) | u64::from(u.max(v));
            edges.push(EdgeRef {
                key,
                corner: face_index * 3 + k,
            });
        }
    }

    sort_edges(&mut edges);
    let forward = |corner: usize| -> bool {
        let face = faces[corner / 3];
        let k = corner % 3;
        face[k] < face[(k + 1) % 3]
    };
    let mut boundary_edges = 0usize;
    let mut non_manifold_edges = 0usize;
    let mut bad_winding = false;
    let mut edge_count = 0usize;
    let mut mates = vec![u32::MAX; faces.len() * 3];
    for group in edges.chunk_by(|a, b| a.key == b.key) {
        edge_count += 1;
        if let [a, b] = group
            && forward(a.corner) != forward(b.corner)
            && let (Ok(a), Ok(b)) = (u32::try_from(a.corner), u32::try_from(b.corner))
        {
            mates[b as usize] = a;
        }
        // Inspection treats repeated edges within one face as one incidence,
        // while smoothing uses both corners (including on a collapsed face).
        let mut incidents = group.chunk_by(|a, b| a.corner / 3 == b.corner / 3);
        let a = incidents.next().unwrap()[0].corner;
        match (incidents.next(), incidents.next()) {
            (None, _) => boundary_edges += 1,
            (Some(b), None) => bad_winding |= forward(a) == forward(b[0].corner),
            _ => non_manifold_edges += 1,
        }
    }

    let mut connected_components = 0usize;
    for (i, &is_used) in used.iter().enumerate() {
        if is_used && sets.find(i) == i {
            connected_components += 1;
        }
    }

    let consistent = !degenerate && boundary_edges == 0 && non_manifold_edges == 0 && !bad_winding;
    let mut pinched = false;
    if consistent {
        let corner_count = faces.len() * 3;
        let mut opposite = vec![usize::MAX; corner_count];
        for pair in edges.as_chunks::<2>().0 {
            let a = pair[0].corner;
            let b = pair[1].corner;
            opposite[a] = b;
            opposite[b] = a;
        }
        let mut visited = vec![false; corner_count];
        let mut cycle_at = vec![false; vertex_count];
        for start in 0..corner_count {
            if visited[start] {
                continue;
            }
            let vertex = faces[start / 3][start % 3] as usize;
            if cycle_at[vertex] {
                pinched = true;
                break;
            }
            cycle_at[vertex] = true;
            let mut corner = start;
            loop {
                visited[corner] = true;
                let across = opposite[corner];
                if across == usize::MAX {
                    pinched = true;
                    break;
                }
                let base = across - across % 3;
                corner = base + (across % 3 + 1) % 3;
                if corner == start {
                    break;
                }
                if visited[corner] {
                    pinched = true;
                    break;
                }
            }
            if pinched {
                break;
            }
        }
    }

    let all_used = used.iter().all(|&used| used);
    // Order by the later corner, which is when bevel's single forward
    // traversal first has both faces. Smoothing only uses the fan membership.
    let mut smooth_pairs = Vec::with_capacity(edges.len() / 2);
    smooth_pairs.extend(mates.into_iter().enumerate().filter_map(|(i, mate)| {
        (mate != u32::MAX).then_some([mate, i as u32])
    }));
    Connectivity {
        closed: consistent && !pinched && all_used,
        boundary_edges,
        non_manifold_edges,
        components: connected_components,
        edges: edge_count,
        smooth_pairs,
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct World {
    bbox: Option<(Vec3, Vec3)>,
    degenerate: Option<bool>,
    measure: Option<(DVec3, DVec3, f64)>,
}

impl World {
    pub fn bounds(
        &mut self,
        mesh: MeshRef<'_>,
        identity_bounds: Option<&dyn Fn() -> (Vec3, Vec3)>,
    ) -> (Vec3, Vec3) {
        *self.bbox.get_or_insert_with(|| {
            if let Some(bounds) = identity_bounds {
                return bounds();
            }
            let matrix = mesh.transform.matrix();
            mesh.geometry.positions.iter().fold(
                (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)),
                |(lo, hi), &p| {
                    let p = matrix.transform_point3(p.into());
                    (lo.min(p), hi.max(p))
                },
            )
        })
    }

    /// Called only for closed indexed topology, so all face indices are valid.
    pub fn watertight(&mut self, mesh: MeshRef<'_>, certified: impl FnOnce() -> bool) -> bool {
        !*self.degenerate.get_or_insert_with(|| {
            if certified() {
                return false;
            }
            let points = transformed_points(mesh);
            has_world_degenerates(&points, &mesh.geometry.indices)
        })
    }
}

fn transformed_points(mesh: MeshRef<'_>) -> Vec<DVec3> {
    let matrix = mesh.transform.matrix();
    mesh.geometry.positions.iter().map(|&p| matrix.transform_point3(p.into()).as_dvec3()).collect()
}

pub fn is_watertight(geometry: &Geometry) -> bool {
    let mesh = MeshRef { geometry, transform: &Transform::default() };
    index_topology(geometry).closed && World::default().watertight(mesh, || false)
}

impl TriangleMetrics {
    pub fn certifies_transform(&self, transform: &Transform, bounds: impl FnOnce() -> (Vec3, Vec3)) -> bool {
        if self.min_relative_area <= 0. {
            return false;
        }
        let [x, y, z, t] = transform.matrix().to_cols_array_2d().map(|v| {
            DVec3::new(f64::from(v[0]), f64::from(v[1]), f64::from(v[2]))
        });
        let (lo, hi) = bounds();
        let p = lo.abs().max(hi.abs()).as_dvec3();
        let magnitude = x.abs() * p.x + y.abs() * p.y + z.abs() * p.z + t.abs();
        // Bound evaluation in f32, including rounding in the component sums.
        // A translated thin/sliver mesh may become degenerate after rounding;
        // an inconclusive bound always takes the exact old test.
        if !magnitude.is_finite() || magnitude.max_element() > f64::from(f32::MAX) * 0.5 {
            return false;
        }
        let error = 16. * (magnitude.length() * f64::from(f32::EPSILON) + f64::from(f32::MIN_POSITIVE));
        let upper = (x.length_squared() + y.length_squared() + z.length_squared()).sqrt();
        let (a, b, c) = (y.cross(z), z.cross(x), x.cross(y));
        let det = x.dot(a).abs() - 32. * f64::EPSILON * upper.powi(3);
        let adjugate = (a.length_squared() + b.length_squared() + c.length_squared()).sqrt();
        if det <= 0. || adjugate <= 0. {
            return false;
        }
        let lower = 0.9 * det / adjugate;
        let edge_error = 2. * error;
        // ||(Au) × (Av)|| >= sigma_min² * ||u × v||.
        // Perturbing either edge by <= 2*error changes the cross by at most
        // two edge/error terms and one error² term. Compare the remaining
        // area to the same relative degeneracy tolerance as the exact test.
        let cross_error = (2. * edge_error * upper + edge_error * edge_error / self.shortest_extent)
            / self.min_area_per_extent;
        let relative_tolerance = 128. * f64::EPSILON * (upper + edge_error / self.shortest_extent).powi(2)
            / self.min_relative_area;
        lower * lower > cross_error + relative_tolerance
    }
}

/// World-space topology and measurements matching the mesh.inspect schema.
pub fn inspect(name: &str, geometry: &Geometry, transform: &Transform) -> Value {
    World::default().inspect(name, MeshRef { geometry, transform }, &index_topology(geometry), None)
}

impl World {
    pub fn inspect(
        &mut self,
        name: &str,
        mesh: MeshRef<'_>,
        c: &Connectivity,
        identity_bounds: Option<&dyn Fn() -> (Vec3, Vec3)>,
    ) -> Value {
        let faces = &mesh.geometry.indices;
        let vertex_count = mesh.geometry.positions.len();
        if let Some(bounds) = identity_bounds {
            self.degenerate = Some(false);
            self.measure.get_or_insert_with(|| {
                let (lo, hi) = bounds();
                let (min, max) = (lo.as_dvec3(), hi.as_dvec3());
                let volume = signed_volume(faces, vertex_count, (min + max) * 0.5, |i| {
                    Vec3::from_array(mesh.geometry.positions[i]).as_dvec3()
                });
                (min, max, volume)
            });
        } else if self.measure.is_none() || c.closed && self.degenerate.is_none() {
            let points = transformed_points(mesh);
            if c.closed && self.degenerate.is_none() {
                self.degenerate = Some(has_world_degenerates(&points, faces));
            }
            self.measure = Some(measure(&points, faces));
        }
        let (min, max, volume) = self.measure.unwrap();
        let watertight = c.closed && self.degenerate == Some(false);
        let genus = if watertight {
            let chi = vertex_count as i64 - c.edges as i64 + faces.len() as i64;
            let numerator = 2 * c.components as i64 - chi;
            if numerator >= 0 && numerator % 2 == 0 {
                serde_json::json!(numerator / 2)
            } else {
                Value::Null
            }
        } else {
            Value::Null
        };
    
        serde_json::json!({
            "object": name,
            "vertices": vertex_count,
            "triangles": faces.len(),
            "watertight": watertight,
            "non_manifold_edges": c.non_manifold_edges,
            "boundary_edges": c.boundary_edges,
            "connected_components": c.components,
            "genus": genus,
            "signed_volume": volume,
            "bbox": {
                "min": min.to_array(),
                "max": max.to_array(),
            },
        })
    }
}

fn measure(points: &[DVec3], faces: &[[u32; 3]]) -> (DVec3, DVec3, f64) {
    let (mut min, mut max) = points.iter().fold(
        (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
        |(lo, hi), &p| (lo.min(p), hi.max(p)),
    );
    if points.is_empty() {
        min = DVec3::ZERO;
        max = DVec3::ZERO;
    }
    (min, max, signed_volume(faces, points.len(), (min + max) * 0.5, |i| points[i]))
}

fn signed_volume(
    faces: &[[u32; 3]],
    vertex_count: usize,
    origin: DVec3,
    point: impl Fn(usize) -> DVec3,
) -> f64 {
    let mut six_volume = 0.0;
    for &face in faces {
        if face.iter().all(|&i| (i as usize) < vertex_count) {
            let [a, b, c] = face.map(|i| point(i as usize) - origin);
            six_volume += a.dot(b.cross(c));
        }
    }
    six_volume / 6.
}

fn float(value: &Value, key: &str) -> anyhow::Result<f32> {
    let number = value
        .as_f64()
        .ok_or_else(|| anyhow::anyhow!("{key} must contain numbers"))? as f32;
    anyhow::ensure!(number.is_finite(), "{key} must contain finite numbers");
    Ok(number)
}

fn parse_positions(value: &Value, key: &str) -> anyhow::Result<Vec<[f32; 3]>> {
    let array = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("{key} must be an array"))?;
    if array.is_empty() {
        anyhow::bail!("{key} must not be empty");
    }
    if array[0].is_array() {
        array
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let triple = item
                    .as_array()
                    .ok_or_else(|| anyhow::anyhow!("{key}[{index}] must be an XYZ triple"))?;
                anyhow::ensure!(triple.len() == 3, "{key}[{index}] must have 3 components");
                Ok([
                    float(&triple[0], key)?,
                    float(&triple[1], key)?,
                    float(&triple[2], key)?,
                ])
            })
            .collect()
    } else if array[0].is_object() {
        array
            .iter()
            .enumerate()
            .map(|(index, item)| {
                let point = item
                    .as_object()
                    .ok_or_else(|| anyhow::anyhow!("{key}[{index}] must be an XYZ point"))?;
                let component = |axis: &str| -> anyhow::Result<f32> {
                    let value = point
                        .get(axis)
                        .ok_or_else(|| anyhow::anyhow!("{key}[{index}] needs x, y and z"))?;
                    float(value, key)
                };
                Ok([component("x")?, component("y")?, component("z")?])
            })
            .collect()
    } else {
        anyhow::ensure!(
            array.len().is_multiple_of(3),
            "{key} must contain XYZ triples"
        );
        array
            .as_chunks::<3>()
            .0
            .iter()
            .map(|triple| {
                Ok([
                    float(&triple[0], key)?,
                    float(&triple[1], key)?,
                    float(&triple[2], key)?,
                ])
            })
            .collect()
    }
}

fn parse_index(value: &Value) -> anyhow::Result<u32> {
    let number = value
        .as_f64()
        .ok_or_else(|| anyhow::anyhow!("indices must be non-negative integers"))?;
    anyhow::ensure!(
        number.is_finite()
            && number.fract() == 0.0
            && (0.0..=f64::from(u32::MAX)).contains(&number),
        "indices must be non-negative integers"
    );
    Ok(number as u32)
}

fn parse_triangles(value: &Value, key: &str) -> anyhow::Result<Vec<[u32; 3]>> {
    let array = value
        .as_array()
        .ok_or_else(|| anyhow::anyhow!("{key} must be an array"))?;
    if array.is_empty() {
        anyhow::bail!("{key} must not be empty");
    }
    let mut out = Vec::new();
    if array[0].is_array() {
        for (index, face) in array.iter().enumerate() {
            let face = face
                .as_array()
                .ok_or_else(|| anyhow::anyhow!("{key}[{index}] must be an array of indices"))?;
            anyhow::ensure!(
                face.len() >= 3,
                "{key}[{index}] must have at least 3 indices"
            );
            let mut polygon = Vec::with_capacity(face.len());
            for item in face {
                polygon.push(parse_index(item)?);
            }
            let mut seen = std::collections::HashSet::with_capacity(polygon.len());
            anyhow::ensure!(
                polygon.iter().all(|&vertex| seen.insert(vertex)),
                "{key}[{index}] repeats a vertex index"
            );
            for j in 1..polygon.len() - 1 {
                out.push([polygon[0], polygon[j], polygon[j + 1]]);
            }
        }
    } else {
        anyhow::ensure!(
            array.len().is_multiple_of(3),
            "{key} must contain triangle triples"
        );
        for triple in array.as_chunks::<3>().0 {
            out.push([
                parse_index(&triple[0])?,
                parse_index(&triple[1])?,
                parse_index(&triple[2])?,
            ]);
        }
    }
    Ok(out)
}

/// Builds triangle geometry from flat or nested inline mesh payloads.
///
/// Accepts positions/vertices, indices/faces/triangles, triangle soup when no
/// indices are given, and polygon faces (fan triangulated). Options that the
/// native Geometry cannot represent report FallbackRequired for the caller.
pub fn from_buffers(params: &Value) -> anyhow::Result<Geometry> {
    let object = params
        .as_object()
        .ok_or_else(|| anyhow::anyhow!("mesh.from_buffers expects an object"))?;
    for key in object.keys() {
        match key.as_str() {
            "name" | "material" | "up_axis" | "positions" | "vertices" | "indices" | "faces"
            | "triangles" => {}
            other => {
                anyhow::bail!(crate::FallbackRequired {
                    reason: format!("mesh.from_buffers option '{other}' is not supported natively"),
                });
            }
        }
    }

    let source = match (
        params.get("positions").filter(|value| !value.is_null()),
        params.get("vertices").filter(|value| !value.is_null()),
    ) {
        (Some(value), None) => ("positions", value),
        (None, Some(value)) => ("vertices", value),
        (Some(_), Some(_)) => {
            anyhow::bail!("provide either positions or vertices, not both");
        }
        (None, None) => anyhow::bail!("mesh.from_buffers requires positions"),
    };
    let mut positions = parse_positions(source.1, source.0)?;

    let mut sources = [
        ("indices", params.get("indices")),
        ("faces", params.get("faces")),
        ("triangles", params.get("triangles")),
    ]
    .into_iter()
    .filter_map(|(key, value)| {
        value
            .filter(|value| !value.is_null())
            .map(|value| (key, value))
    });
    let first = sources.next();
    if sources.next().is_some() {
        anyhow::bail!("provide only one of indices, faces or triangles");
    }
    let indices = match first {
        Some((key, value)) => parse_triangles(value, key)?,
        None => {
            anyhow::ensure!(
                positions.len().is_multiple_of(3),
                "positions must contain XYZ triples when indices are omitted"
            );
            (0..positions.len() / 3)
                .map(|triangle| {
                    let base = (triangle * 3) as u32;
                    [base, base + 1, base + 2]
                })
                .collect()
        }
    };

    let vertex_count = positions.len();
    for (index, triangle) in indices.iter().enumerate() {
        if triangle
            .iter()
            .any(|&vertex| vertex as usize >= vertex_count)
        {
            anyhow::bail!("triangle {index} has an index outside positions");
        }
        if triangle[0] == triangle[1] || triangle[1] == triangle[2] || triangle[2] == triangle[0] {
            anyhow::bail!("triangle {index} has repeated vertex indices");
        }
    }

    match params.get("up_axis") {
        None | Some(Value::Null) => {}
        Some(Value::String(axis)) if axis == "Z" => {}
        Some(Value::String(axis)) if axis == "Y" => {
            for point in &mut positions {
                let [x, y, z] = *point;
                *point = [x, -z, y];
            }
        }
        Some(_) => anyhow::bail!("up_axis must be \"Z\" or \"Y\""),
    }

    Ok(Geometry { positions, indices })
}

#[cfg(test)]
mod tests {
    use super::{inspect as inspect_mesh, *};
    use crate::Object;

    fn inspect(object: &Object) -> anyhow::Result<Value> {
        Ok(inspect_mesh(&object.name, &object.geometry, &object.transform))
    }
    use serde_json::json;

    fn close(actual: &Value, expected: f64) {
        assert!(
            (actual.as_f64().unwrap() - expected).abs() < 1e-4,
            "{actual} != {expected}"
        );
    }

    fn close3(actual: &Value, expected: [f64; 3]) {
        let values = actual.as_array().unwrap();
        for (value, expected) in values.iter().zip(expected) {
            close(value, expected);
        }
    }

    fn cube() -> Object {
        let positions = vec![
            [-0.5, -0.5, -0.5],
            [0.5, -0.5, -0.5],
            [0.5, 0.5, -0.5],
            [-0.5, 0.5, -0.5],
            [-0.5, -0.5, 0.5],
            [0.5, -0.5, 0.5],
            [0.5, 0.5, 0.5],
            [-0.5, 0.5, 0.5],
        ];
        let indices = vec![
            [0, 3, 2],
            [0, 2, 1],
            [4, 5, 6],
            [4, 6, 7],
            [0, 1, 5],
            [0, 5, 4],
            [1, 2, 6],
            [1, 6, 5],
            [2, 3, 7],
            [2, 7, 6],
            [3, 0, 4],
            [3, 4, 7],
        ];
        Object {
            name: "Cube".into(),
            geometry: Geometry { positions, indices },
            ..Default::default()
        }
    }

    #[test]
    fn qa_detects_world_degeneracy_after_large_translation() {
        let mut object = cube();
        let metrics = triangle_metrics(&object.geometry);
        let bounds = || crate::shape::bounds(&object.geometry);
        assert_eq!(inspect(&object).unwrap()["watertight"], true);
        assert!(metrics.certifies_transform(&object.transform, bounds));
        object.transform.location = [1e9; 3];
        assert!(!metrics.certifies_transform(&object.transform, bounds));
        assert_eq!(inspect(&object).unwrap()["watertight"], false);
    }

    fn object(positions: Vec<[f32; 3]>, indices: Vec<[u32; 3]>) -> Object {
        Object {
            name: "Test".into(),
            geometry: Geometry { positions, indices },
            ..Default::default()
        }
    }

    #[test]
    fn inspect_cube_in_world_space_matches_schema() {
        let mut obj = cube();
        obj.transform.location = [10.0, -2.0, 3.0];
        obj.transform.scale = [2.0, 2.0, 2.0];
        let value = inspect(&obj).unwrap();
        for key in [
            "object",
            "vertices",
            "triangles",
            "watertight",
            "non_manifold_edges",
            "boundary_edges",
            "connected_components",
            "genus",
            "signed_volume",
            "bbox",
        ] {
            assert!(value.get(key).is_some(), "missing {key}");
        }
        assert_eq!(value["object"], "Cube");
        assert_eq!(value["vertices"], 8);
        assert_eq!(value["triangles"], 12);
        assert_eq!(value["watertight"], true);
        assert_eq!(value["non_manifold_edges"], 0);
        assert_eq!(value["boundary_edges"], 0);
        assert_eq!(value["connected_components"], 1);
        assert_eq!(value["genus"], 0);
        close(&value["signed_volume"], 8.0);
        close3(&value["bbox"]["min"], [9.0, -3.0, 2.0]);
        close3(&value["bbox"]["max"], [11.0, -1.0, 4.0]);
    }

    #[test]
    fn inspect_reports_open_and_non_manifold_edges() {
        let open = object(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 2]],
        );
        let value = inspect(&open).unwrap();
        assert_eq!(value["watertight"], false);
        assert_eq!(value["boundary_edges"], 3);
        assert_eq!(value["non_manifold_edges"], 0);
        assert_eq!(value["connected_components"], 1);
        assert_eq!(value["genus"], Value::Null);
        close(&value["signed_volume"], 0.0);

        let non_manifold = object(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, -1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            vec![[0, 1, 2], [0, 1, 3], [0, 1, 4]],
        );
        let value = inspect(&non_manifold).unwrap();
        assert_eq!(value["watertight"], false);
        assert_eq!(value["non_manifold_edges"], 1);
        assert_eq!(value["boundary_edges"], 6);
        assert_eq!(value["connected_components"], 1);
    }

    #[test]
    fn inspect_detects_winding_degeneracy_and_pinched_vertices() {
        let flipped = object(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
            ],
            vec![[0, 1, 2], [0, 1, 3], [0, 3, 2], [1, 2, 3]],
        );
        let value = inspect(&flipped).unwrap();
        assert_eq!(value["boundary_edges"], 0);
        assert_eq!(value["non_manifold_edges"], 0);
        assert_eq!(value["watertight"], false);
        assert_eq!(value["genus"], Value::Null);

        let degenerate = object(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [2.0, 0.0, 0.0]],
            vec![[0, 1, 2]],
        );
        let value = inspect(&degenerate).unwrap();
        assert_eq!(value["watertight"], false);
        close(&value["signed_volume"], 0.0);

        let pinched = object(
            vec![
                [0.0, 0.0, 0.0],
                [1.0, 0.0, 0.0],
                [0.0, 1.0, 0.0],
                [0.0, 0.0, 1.0],
                [-1.0, 0.0, 0.0],
                [0.0, -1.0, 0.0],
                [0.0, 0.0, -1.0],
            ],
            vec![
                [0, 2, 1],
                [0, 1, 3],
                [0, 3, 2],
                [1, 2, 3],
                [0, 4, 5],
                [0, 6, 4],
                [0, 5, 6],
                [4, 6, 5],
            ],
        );
        let value = inspect(&pinched).unwrap();
        assert_eq!(value["boundary_edges"], 0);
        assert_eq!(value["non_manifold_edges"], 0);
        assert_eq!(value["connected_components"], 1);
        assert_eq!(value["watertight"], false);
        assert_eq!(value["genus"], Value::Null);
    }

    #[test]
    fn inspect_handles_empty_unused_and_invalid_geometry() {
        let empty = inspect(&Object::default()).unwrap();
        assert_eq!(empty["vertices"], 0);
        assert_eq!(empty["triangles"], 0);
        assert_eq!(empty["watertight"], false);
        assert_eq!(empty["connected_components"], 0);
        assert_eq!(empty["genus"], Value::Null);
        close3(&empty["bbox"]["min"], [0.0, 0.0, 0.0]);
        close3(&empty["bbox"]["max"], [0.0, 0.0, 0.0]);

        let mut unused = cube();
        unused.geometry.positions.push([0.0, 0.0, 0.0]);
        let value = inspect(&unused).unwrap();
        assert_eq!(value["vertices"], 9);
        assert_eq!(value["boundary_edges"], 0);
        assert_eq!(value["watertight"], false);

        let invalid = object(
            vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]],
            vec![[0, 1, 3]],
        );
        let value = inspect(&invalid).unwrap();
        assert_eq!(value["triangles"], 1);
        assert_eq!(value["connected_components"], 0);
        assert_eq!(value["boundary_edges"], 0);
        assert_eq!(value["watertight"], false);
    }

    #[test]
    fn from_buffers_accepts_flat_and_nested_buffers() {
        let expected_positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let flat = from_buffers(&json!({"positions": [0, 0, 0, 1, 0, 0, 0, 1, 0]})).unwrap();
        assert_eq!(flat.positions, expected_positions);
        assert_eq!(flat.indices, vec![[0, 1, 2]]);

        let mixed = from_buffers(&json!({
            "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
            "indices": [0, 1, 2]
        }))
        .unwrap();
        assert_eq!(mixed.positions, expected_positions);
        assert_eq!(mixed.indices, vec![[0, 1, 2]]);

        let nested = from_buffers(&json!({
            "positions": [0, 0, 0, 1, 0, 0, 0, 1, 0],
            "indices": [[0, 1, 2]]
        }))
        .unwrap();
        assert_eq!(nested.positions, expected_positions);
        assert_eq!(nested.indices, vec![[0, 1, 2]]);
    }

    #[test]
    fn from_buffers_accepts_vertices_faces_triangles_and_polygons() {
        let quad = |payload: Value| {
            let geometry = from_buffers(&payload).unwrap();
            assert_eq!(geometry.positions.len(), 4);
            assert_eq!(geometry.indices, vec![[0, 1, 2], [0, 2, 3]]);
        };
        quad(json!({
            "vertices": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0]],
            "faces": [[0, 1, 2, 3]]
        }));
        quad(json!({
            "vertices": [0, 0, 0, 1, 0, 0, 1, 1, 0, 0, 1, 0],
            "faces": [0, 1, 2, 0, 2, 3]
        }));
        quad(json!({
            "positions": [[0, 0, 0], [1, 0, 0], [1, 1, 0], [0, 1, 0]],
            "triangles": [[0, 1, 2], [0, 2, 3]]
        }));
        let objects = from_buffers(&json!({
            "positions": [[0.5, 1.5, 2.5], [1, 0, 0], [0, 1, 0]],
            "indices": [[0, 1, 2]]
        }))
        .unwrap();
        assert_eq!(objects.positions[0], [0.5, 1.5, 2.5]);
    }

    #[test]
    fn from_buffers_rotates_y_up_and_validates_inputs() {
        let rotated = from_buffers(&json!({
            "positions": [0, 0, 0, 1, 2, 3, 0, 1, 0],
            "indices": [[0, 1, 2]],
            "up_axis": "Y"
        }))
        .unwrap();
        assert_eq!(rotated.positions[0], [0.0, 0.0, 0.0]);
        assert_eq!(rotated.positions[1], [1.0, -3.0, 2.0]);
        assert_eq!(rotated.positions[2], [0.0, 0.0, 1.0]);

        let valid_positions = json!([0, 0, 0, 1, 0, 0, 0, 1, 0]);
        for bad in [
            json!({"positions": []}),
            json!({"positions": [0, 0, 0, 1, 0]}),
            json!({"positions": [0, 0, 0, 1, 0, 0, 0, 1, 0], "indices": []}),
            json!({"positions": valid_positions, "indices": [0, 1, 3]}),
            json!({"positions": valid_positions, "indices": [0, 1, 1]}),
            json!({"positions": valid_positions, "indices": [0, 1, 1.5]}),
            json!({"positions": valid_positions, "indices": [0, 1, -1]}),
            json!({"positions": [1e300, 0, 0]}),
            json!({"positions": valid_positions, "up_axis": "X"}),
            json!({"vertices": [[0, 0, 0]], "faces": [[0, 0, 0]]}),
        ] {
            assert!(from_buffers(&bad).is_err(), "should reject {bad}");
        }
    }

    #[test]
    fn from_buffers_reports_fallback_for_unsupported_options() {
        for extra in [
            json!({"uvs": [[0, 0], [1, 0], [0, 1]]}),
            json!({"normals": [0, 0, 1]}),
            json!({"colors": [1, 1, 1]}),
            json!({"attributes": {}}),
            json!({"weights": [1, 1, 1]}),
            json!({"materials": ["skin"]}),
            json!({"future_option": true}),
        ] {
            let mut payload = json!({
                "positions": [[0, 0, 0], [1, 0, 0], [0, 1, 0]],
                "indices": [[0, 1, 2]]
            });
            if let (Some(object), Value::Object(extra)) = (payload.as_object_mut(), extra) {
                object.extend(extra);
            }
            let error = from_buffers(&payload).unwrap_err();
            assert!(
                error.downcast_ref::<crate::FallbackRequired>().is_some(),
                "{error:?}"
            );
        }
    }
}
