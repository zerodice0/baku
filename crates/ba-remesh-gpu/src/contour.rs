//! Mesh-modifier grid contouring, separate from the interactive GPU remesh.
//! The legacy cell modes follow the Dual Contouring modes of Blender's
//! DualCon (Blender Authors, GPL-2.0-or-later): centroid, Hermite mean, QEF.
use anyhow::{Context, Result, ensure};
use glam::{DMat3, DVec3, IVec3};
use std::collections::{BTreeMap, HashMap, VecDeque};

#[derive(Clone, Copy)]
pub enum ContourMode {
    Voxel(f32),
    Blocks {
        depth: u32,
        scale: f32,
    },
    Smooth {
        depth: u32,
        scale: f32,
    },
    Sharp {
        depth: u32,
        scale: f32,
        sharpness: f32,
    },
}

#[derive(Default)]
pub struct ContourMesh {
    pub positions: Vec<[f32; 3]>,
    pub quads: Vec<[i32; 4]>,
}

const XYZ: [IVec3; 3] = [IVec3::X, IVec3::Y, IVec3::Z];
const CORNERS: [IVec3; 8] = [
    IVec3::new(0, 0, 0),
    IVec3::new(1, 0, 0),
    IVec3::new(0, 1, 0),
    IVec3::new(1, 1, 0),
    IVec3::new(0, 0, 1),
    IVec3::new(1, 0, 1),
    IVec3::new(0, 1, 1),
    IVec3::new(1, 1, 1),
];
const EDGES: [(usize, usize); 12] = [
    (0, 1),
    (2, 3),
    (4, 5),
    (6, 7),
    (0, 2),
    (1, 3),
    (4, 6),
    (5, 7),
    (0, 4),
    (1, 5),
    (2, 6),
    (3, 7),
];
const SIDES: [[usize; 4]; 6] = [
    [0, 5, 1, 4],
    [2, 7, 3, 6],
    [0, 9, 2, 8],
    [1, 11, 3, 10],
    [4, 10, 6, 8],
    [5, 11, 7, 9],
];

#[derive(Clone, Copy)]
struct Triangle {
    p: [DVec3; 3],
    normal: DVec3,
}

#[derive(Clone, Copy)]
struct Sample {
    dist: f64,
    triangle: usize,
}

impl Default for Sample {
    fn default() -> Self {
        Self {
            dist: f64::INFINITY,
            triangle: usize::MAX,
        }
    }
}

fn spend(budget: &mut usize, work: usize) -> Result<()> {
    *budget = budget
        .checked_sub(work)
        .context("remesh work budget exceeded")?;
    Ok(())
}

fn range(extent: IVec3) -> impl Iterator<Item = IVec3> {
    (0..extent.x).flat_map(move |x| {
        (0..extent.y).flat_map(move |y| (0..extent.z).map(move |z| IVec3::new(x, y, z)))
    })
}

struct TriangleDistance {
    triangle: Triangle,
    directions: [DVec3; 3],
    lengths_squared: [f64; 3],
    ac: DVec3,
    ab_ac: f64,
    ac_ac: f64,
    determinant: f64,
}

impl TriangleDistance {
    fn new(triangle: Triangle) -> Self {
        let [a, b, c] = triangle.p;
        let ab = b - a;
        let ac = c - a;
        let directions = [ab, c - b, a - c];
        let lengths_squared = directions.map(DVec3::length_squared);
        let ab_ac = ab.dot(ac);
        let ac_ac = ac.dot(ac);
        let determinant = lengths_squared[0] * ac_ac - ab_ac * ab_ac;
        Self {
            triangle,
            directions,
            lengths_squared,
            ac,
            ab_ac,
            ac_ac,
            determinant,
        }
    }

    #[inline(always)]
    fn squared(&self, p: DVec3) -> f64 {
        let [a, b, c] = self.triangle.p;
        let ab = self.directions[0];
        let plane = p - self.triangle.normal * (p - a).dot(self.triangle.normal);
        if self.determinant > 0. {
            let ap = plane - a;
            let ab_ap = ab.dot(ap);
            let ac_ap = self.ac.dot(ap);
            let s = (self.ac_ac * ab_ap - self.ab_ac * ac_ap) / self.determinant;
            let t = (self.lengths_squared[0] * ac_ap - self.ab_ac * ab_ap) / self.determinant;
            if s >= 0. && t >= 0. && s + t <= 1. {
                return plane.distance_squared(p);
            }
        }
        let projected_distance = |a: DVec3, d: DVec3, len: f64| {
            let nearest = if len == 0. {
                a
            } else {
                a + d * ((p - a).dot(d) / len).clamp(0., 1.)
            };
            nearest.distance_squared(p)
        };
        let mut best = projected_distance(a, ab, self.lengths_squared[0]);
        let d = projected_distance(b, self.directions[1], self.lengths_squared[1]);
        if d.total_cmp(&best).is_lt() {
            best = d;
        }
        let d = projected_distance(c, self.directions[2], self.lengths_squared[2]);
        if d.total_cmp(&best).is_lt() { d } else { best }
    }
}

fn ray_triangle(p: DVec3, direction: DVec3, t: Triangle) -> Option<f64> {
    let [a, b, c] = t.p;
    let (e1, e2) = (b - a, c - a);
    let h = direction.cross(e2);
    let det = e1.dot(h);
    if det.abs() < 1e-13 {
        return None;
    }
    let s = p - a;
    let u = s.dot(h) / det;
    if !(-1e-10..=1. + 1e-10).contains(&u) {
        return None;
    }
    let q = s.cross(e1);
    let v = direction.dot(q) / det;
    if v < -1e-10 || u + v > 1. + 1e-10 {
        return None;
    }
    Some(e2.dot(q) / det)
}

pub fn contour_mesh(
    positions: &[[f32; 3]],
    triangles: &[[u32; 3]],
    mode: ContourMode,
    threshold: Option<f32>,
    budget: &mut usize,
) -> Result<ContourMesh> {
    if triangles.is_empty() {
        return Ok(ContourMesh::default());
    }
    let mut min = DVec3::splat(f64::INFINITY);
    let mut max = DVec3::splat(f64::NEG_INFINITY);
    for &p in positions {
        let p = DVec3::from(p.map(f64::from));
        ensure!(p.is_finite(), "non-finite remesh coordinates");
        min = min.min(p);
        max = max.max(p);
    }
    let (origin, step) = match mode {
        ContourMode::Voxel(size) => {
            ensure!(
                size.is_finite() && size > 0. && f64::from(size).powi(3) > 3e-15,
                "invalid voxel size"
            );
            (DVec3::ZERO, f64::from(size))
        }
        ContourMode::Blocks { depth, scale }
        | ContourMode::Smooth { depth, scale }
        | ContourMode::Sharp { depth, scale, .. } => {
            ensure!(
                (1..=24).contains(&depth) && scale > 0. && scale <= 1.,
                "invalid legacy remesh grid"
            );
            let side = (max - min).max_element() / f64::from(scale);
            ensure!(side > 0., "empty remesh extent");
            (
                (min + max - DVec3::splat(side)) * 0.5,
                side / f64::from(1u32 << depth),
            )
        }
    };
    let minimum = ((min - origin) / step).floor() - 3.;
    let maximum = ((max - origin) / step).ceil() + 3.;
    ensure!(
        minimum.min_element() > f64::from(i32::MIN) && maximum.max_element() < f64::from(i32::MAX),
        "remesh grid coordinate out of range"
    );
    let size = maximum - minimum + 1.;
    let count = (size.x * size.y * size.z) as usize;
    ensure!(count <= 4_000_000, "remesh grid exceeds the CPU cell limit");
    spend(budget, count.saturating_mul(2))?;
    let dims = size.as_ivec3();
    let index = |p: IVec3| {
        ((p.x as usize * dims.y as usize) + p.y as usize) * dims.z as usize + p.z as usize
    };
    let inside = |p: IVec3| p.cmpge(IVec3::ZERO).all() && p.cmplt(dims).all();
    let mut grid = vec![Sample::default(); count];
    let mut rays = vec![Vec::<f64>::new(); dims.y as usize * dims.z as usize];
    let mut surfaces = Vec::with_capacity(triangles.len());
    for &faces in triangles {
        ensure!(
            faces.iter().all(|&i| (i as usize) < positions.len()),
            "remesh triangle index out of range"
        );
        let p = faces
            .map(|v| (DVec3::from(positions[v as usize].map(f64::from)) - origin) / step - minimum);
        let [a, b, c] = p;
        let normal = (b - a).cross(c - a).normalize_or_zero();
        if normal == DVec3::ZERO {
            continue;
        }
        let triangle = Triangle { p, normal };
        let id = surfaces.len();
        surfaces.push(triangle);
        let lo = p[0].min(p[1]).min(p[2]);
        let hi = p[0].max(p[1]).max(p[2]);
        let low = (lo.floor() - 2.).as_ivec3().max(IVec3::ZERO);
        let high = (hi.ceil() + 2.).as_ivec3().min(dims - IVec3::ONE);
        let extent = high - low + IVec3::ONE;
        spend(
            budget,
            (extent.x as usize)
                .saturating_mul(extent.y as usize)
                .saturating_mul(extent.z as usize),
        )?;
        let distance = TriangleDistance::new(triangle);
        let width = extent.z as usize;
        for x in low.x..=high.x {
            let px = f64::from(x);
            for y in low.y..=high.y {
                let py = f64::from(y);
                let start = index(IVec3::new(x, y, low.z));
                for (sample, z) in grid[start..start + width].iter_mut().zip(low.z..=high.z) {
                    let d = distance.squared(DVec3::new(px, py, f64::from(z)));
                    if d < sample.dist {
                        *sample = Sample {
                            dist: d,
                            triangle: id,
                        };
                    }
                }
            }
        }
        if normal.x.abs() > 1e-13 {
            for y in lo.y.floor() as i32..=hi.y.ceil() as i32 {
                for z in lo.z.floor() as i32..=hi.z.ceil() as i32 {
                    // Avoid rays which graze an edge or vertex; the distance
                    // field still samples the unperturbed voxel centre.
                    let ray = DVec3::new(0., f64::from(y) + 1e-7, f64::from(z) + 1.618e-7);
                    if let Some(t) = ray_triangle(ray, DVec3::X, triangle) {
                        rays[y as usize * dims.z as usize + z as usize].push(t);
                    }
                }
            }
        }
    }
    let voxel = matches!(mode, ContourMode::Voxel(_));
    let mut enclosed = false;
    for y in 0..dims.y {
        for z in 0..dims.z {
            let hits = &mut rays[y as usize * dims.z as usize + z as usize];
            hits.sort_unstable_by(f64::total_cmp);
            hits.dedup_by(|a, b| (*a - *b).abs() < 1e-10);
            let mut hit = 0;
            for x in 0..dims.x {
                while hit < hits.len() && hits[hit] <= f64::from(x) {
                    hit += 1;
                }
                let sample = &mut grid[index(IVec3::new(x, y, z))];
                let interior = hits.len() % 2 == 0 && hit % 2 == 1;
                let d = sample.dist.sqrt().min(1.0);
                // OpenVDB stores zero-distance surface samples infinitesimally
                // on the interior side so only one side of a plane is emitted.
                sample.dist = if interior || (voxel && d <= 1e-10) {
                    -d.max(f64::from(f32::EPSILON))
                } else {
                    d
                };
                enclosed |= sample.dist.is_sign_negative();
            }
        }
    }
    if !enclosed {
        return Ok(ContourMesh::default());
    }
    let mut out = ContourMesh::default();
    let mut cells = HashMap::<IVec3, [i32; 12]>::new();
    for p in range(dims - IVec3::ONE) {
        let samples = CORNERS.map(|q| grid[index(p + q)]);
        let active = EDGES
            .map(|(a, b)| samples[a].dist.is_sign_negative() != samples[b].dist.is_sign_negative());
        if !active.contains(&true) {
            continue;
        }
        let groups = edge_groups(&active, &samples);
        let mut vertices = [-1; 12];
        for g in 0..=groups
            .iter()
            .filter(|&&g| g < 12)
            .copied()
            .max()
            .unwrap_or(0)
        {
            let mut count = 0;
            let mut mean = DVec3::ZERO;
            let mut qef = DMat3::ZERO;
            let mut rhs = DVec3::ZERO;
            for (e, &(a, b)) in EDGES.iter().enumerate() {
                if groups[e] != g {
                    continue;
                }
                let (s, t) = (samples[a], samples[b]);
                let mut f = s.dist / (s.dist - t.dist);
                let grid_a = (p + CORNERS[a]).as_dvec3();
                let dir = (CORNERS[b] - CORNERS[a]).as_dvec3();
                let mut normal = DVec3::ZERO;
                if !voxel
                    && let Some(triangle) = surfaces.get(if s.dist.abs() <= t.dist.abs() {
                        s.triangle
                    } else {
                        t.triangle
                    })
                {
                    if let Some(intersection) =
                        ray_triangle(grid_a, dir, *triangle).filter(|v| (0.0..=1.0).contains(v))
                    {
                        f = intersection;
                    }
                    normal = triangle.normal;
                }
                let crossing = CORNERS[a].as_dvec3() + f * dir;
                mean += crossing;
                if matches!(mode, ContourMode::Sharp { .. }) {
                    qef +=
                        DMat3::from_cols(normal * normal.x, normal * normal.y, normal * normal.z);
                    rhs += normal * normal.dot(crossing);
                }
                count += 1;
                vertices[e] = out.positions.len() as i32;
            }
            if count == 0 {
                continue;
            }
            mean /= f64::from(count);
            let local = match mode {
                ContourMode::Blocks { .. } => DVec3::splat(0.5),
                ContourMode::Sharp { sharpness, .. } => {
                    // Solve the constrained directions; retain the crossing
                    // centroid in the null space of the Hermite normals.
                    let lambda = 1e-8;
                    let solution =
                        (qef + DMat3::IDENTITY * lambda).inverse() * (rhs + mean * lambda);
                    let allowed = f64::from(sharpness).max(0.);
                    if solution.is_finite()
                        && solution.min_element() >= -allowed
                        && solution.max_element() <= 1. + allowed
                    {
                        solution
                    } else {
                        mean
                    }
                }
                _ => mean,
            };
            let vertex = origin + step * (minimum + p.as_dvec3() + local);
            out.positions.push(vertex.as_vec3().to_array());
        }
        cells.insert(p, vertices);
    }
    let quads_at = [[0, 1, 3, 2], [4, 6, 7, 5], [8, 9, 11, 10]];
    for p in range(dims) {
        let s = grid[index(p)].dist;
        for axis in 0..3 {
            let q = p + XYZ[axis];
            if !inside(q) || grid[index(q)].dist.is_sign_negative() == s.is_sign_negative() {
                continue;
            }
            let u = XYZ[(axis + 1) % 3];
            let v = XYZ[(axis + 2) % 3];
            let adjacent = [p, p - u, p - u - v, p - v];
            let mut quad = [-1; 4];
            for i in 0..4 {
                if let Some(c) = cells.get(&adjacent[i]) {
                    quad[i] = c[quads_at[axis][i]];
                }
            }
            if quad.contains(&-1) {
                continue;
            }
            if s.is_sign_positive() {
                quad.reverse();
            }
            out.quads.push(quad);
        }
    }
    if let Some(threshold) = threshold {
        retain_components(&mut out, threshold);
    }
    Ok(out)
}

fn edge_groups(active: &[bool; 12], samples: &[Sample; 8]) -> [usize; 12] {
    let mut graph = [[false; 12]; 12];
    for side in SIDES {
        let mut crossing = side.into_iter().filter(|&e| active[e]);
        let [Some(a), Some(b), c, d] = std::array::from_fn(|_| crossing.next()) else {
            continue;
        };
        let mut join = |a: usize, b: usize| {
            graph[a][b] = true;
            graph[b][a] = true;
        };
        if let (Some(c), Some(d)) = (c, d) {
            let common = |e1: usize, e2: usize| {
                let (i, j) = EDGES[e1];
                let (k, l) = EDGES[e2];
                if i == k || i == l { i } else { j }
            };
            if samples[common(a, b)].dist.is_sign_negative() {
                join(a, b);
                join(c, d);
            } else {
                join(a, d);
                join(b, c);
            }
        } else {
            join(a, b);
        }
    }
    let mut groups = [12; 12];
    let mut group = 0;
    for i in 0..12 {
        if !active[i] || groups[i] != 12 {
            continue;
        }
        let mut next = VecDeque::from([i]);
        groups[i] = group;
        while let Some(v) = next.pop_front() {
            for k in 0..12 {
                if graph[v][k] && groups[k] == 12 {
                    groups[k] = group;
                    next.push_back(k);
                }
            }
        }
        group += 1;
    }
    groups
}

fn retain_components(out: &mut ContourMesh, threshold: f32) {
    if out.quads.is_empty() || threshold <= 0. {
        return;
    }
    let mut roots: Vec<_> = (0..out.positions.len()).collect();
    fn root(roots: &mut [usize], mut x: usize) -> usize {
        while roots[x] != x {
            roots[x] = roots[roots[x]];
            x = roots[x];
        }
        x
    }
    for face in &out.quads {
        for &v in &face[1..] {
            let (a, b) = (
                root(&mut roots, face[0] as usize),
                root(&mut roots, v as usize),
            );
            roots[a.max(b)] = a.min(b);
        }
    }
    let mut count = BTreeMap::<_, usize>::new();
    for face in &out.quads {
        *count.entry(root(&mut roots, face[0] as usize)).or_default() += 1;
    }
    if count.len() == 1 {
        return;
    }
    let limit = (*count.values().max().unwrap_or(&0) as f32 * threshold) as usize;
    out.quads
        .retain(|f| count[&root(&mut roots, f[0] as usize)] >= limit);
    let mut used = vec![false; out.positions.len()];
    for &v in out.quads.iter().flatten() {
        used[v as usize] = true;
    }
    let mut index = vec![-1; out.positions.len()];
    let (mut src, mut dest) = (0, 0);
    out.positions.retain(|_| {
        let keep = used[src];
        if keep {
            index[src] = dest;
            dest += 1;
        }
        src += 1;
        keep
    });
    for v in out.quads.iter_mut().flatten() {
        *v = index[*v as usize];
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_modifiers_voxel_factory_cube() {
        let p = [
            [1., 1., 1.],
            [1., 1., -1.],
            [1., -1., 1.],
            [1., -1., -1.],
            [-1., 1., 1.],
            [-1., 1., -1.],
            [-1., -1., 1.],
            [-1., -1., -1.],
        ];
        let quads = [
            [0, 4, 6, 2],
            [3, 2, 6, 7],
            [7, 6, 4, 5],
            [5, 1, 3, 7],
            [1, 0, 2, 3],
            [5, 4, 0, 1],
        ];
        let tris = quads
            .into_iter()
            .flat_map(|[a, b, c, d]| [[a, b, c], [a, c, d]])
            .collect::<Vec<_>>();
        let mut budget = 1_000_000;
        let cage = contour_mesh(&p, &tris, ContourMode::Voxel(0.5), None, &mut budget).unwrap();
        assert_eq!((cage.positions.len(), cage.quads.len()), (152, 150));
        assert!(cage.positions.iter().any(|p| {
            (DVec3::from(p.map(f64::from)) - DVec3::new(-1., -0.75, -0.25)).length() < 1e-5
        }));
        assert!(cage.quads.iter().all(|q| {
            q.iter()
                .all(|&i| i >= 0 && (i as usize) < cage.positions.len())
        }));
    }

    #[test]
    fn parity_modifiers_voxel_open_plane_on_grid() {
        let plane = |z| [[-1., -1., z], [1., -1., z], [1., 1., z], [-1., 1., z]];
        let tris = [[0, 1, 2], [0, 2, 3]];
        let remesh = |z| {
            contour_mesh(
                &plane(z),
                &tris,
                ContourMode::Voxel(0.5),
                None,
                &mut 100_000,
            )
            .unwrap()
        };
        let on_grid = remesh(0.);
        assert_eq!((on_grid.positions.len(), on_grid.quads.len()), (72, 70));
        assert!(on_grid.positions.iter().all(|p| p[2].abs() < 1e-5));
        assert!(remesh(0.13).positions.is_empty());
    }
}
