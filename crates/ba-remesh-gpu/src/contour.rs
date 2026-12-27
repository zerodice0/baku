//! Mesh-modifier grid contouring, separate from the interactive GPU remesh.
//! The legacy cell modes follow the Dual Contouring modes of Blender's
//! DualCon (Blender Authors, GPL-2.0-or-later): centroid, Hermite mean, QEF.
use anyhow::{Context, Result, ensure};
use glam::{DMat3, DVec3, IVec3};
use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};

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
    pub triangles: Vec<[i32; 3]>,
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

/// Points of the inclusive box in OpenVDB tree order: 4096³ root children,
/// 128³ internal nodes and 8³ leaves, each x-major.
fn tree_order(low: IVec3, high: IVec3) -> impl Iterator<Item = IVec3> {
    fn blocks(low: IVec3, high: IVec3, log: i32) -> impl Iterator<Item = (IVec3, IVec3)> {
        let first = low >> log;
        range((high >> log) - first + IVec3::ONE).map(move |i| {
            let origin = (first + i) << log;
            (
                origin.max(low),
                (origin + IVec3::splat((1 << log) - 1)).min(high),
            )
        })
    }
    blocks(low, high, 12)
        .flat_map(|(a, b)| blocks(a, b, 7))
        .flat_map(|(a, b)| blocks(a, b, 3))
        .flat_map(|(a, b)| range(b - a + IVec3::ONE).map(move |i| a + i))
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
    fn nearest(&self, p: DVec3) -> DVec3 {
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
                return plane;
            }
        }
        let project = |a: DVec3, d: DVec3, len: f64| {
            if len == 0. { a } else { a + d * ((p - a).dot(d) / len).clamp(0., 1.) }
        };
        let mut best = project(a, ab, self.lengths_squared[0]);
        let mut distance = best.distance_squared(p);
        let next = project(b, self.directions[1], self.lengths_squared[1]);
        let d = next.distance_squared(p);
        if d.total_cmp(&distance).is_lt() {
            best = next;
            distance = d;
        }
        let next = project(c, self.directions[2], self.lengths_squared[2]);
        if next.distance_squared(p).total_cmp(&distance).is_lt() { next } else { best }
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
    contour_field(positions, triangles, mode, threshold, 0.0, 0.0, budget)
}

/// Extract an adaptive zero isosurface from the same voxel field as Remesh.
pub fn adaptive_voxel_mesh(
    positions: &[[f32; 3]], triangles: &[[u32; 3]], size: f32, adaptivity: f32, budget: &mut usize,
) -> Result<ContourMesh> {
    contour_field(positions, triangles, ContourMode::Voxel(size), None, 0.0, adaptivity, budget)
}

/// Voxel contour of the level set at `isovalue` (object units) outside the
/// surface, as `openvdb::tools::volumeToMesh` with a non-zero isovalue.
pub fn voxel_offset_mesh(
    positions: &[[f32; 3]],
    triangles: &[[u32; 3]],
    size: f32,
    isovalue: f32,
    budget: &mut usize,
) -> Result<ContourMesh> {
    contour_field(positions, triangles, ContourMode::Voxel(size), None, isovalue, 0.0, budget)
}

fn contour_field(
    positions: &[[f32; 3]],
    triangles: &[[u32; 3]],
    mode: ContourMode,
    threshold: Option<f32>,
    isovalue: f32,
    adaptivity: f32,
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
    let index = |p| field_index(dims, p);
    let inside = |p: IVec3| p.cmpge(IVec3::ZERO).all() && p.cmplt(dims).all();
    let mut grid = vec![Sample::default(); count];
    let voxel = matches!(mode, ContourMode::Voxel(_));
    let mut rays = if voxel { Vec::new() }
        else { vec![Vec::<f64>::new(); dims.y as usize * dims.z as usize] };
    let blocks = matches!(mode, ContourMode::Blocks { .. });
    spend(budget, triangles.len())?;
    let mut surfaces = Vec::with_capacity(if blocks { 0 } else { triangles.len() });
    for &faces in triangles {
        ensure!(
            faces.iter().all(|&i| (i as usize) < positions.len()),
            "remesh triangle index out of range"
        );
        let p = faces.map(|v| {
            let index = (DVec3::from(positions[v as usize].map(f64::from)) - origin) / step;
            // OpenVDB voxelizes single-precision index-space points.
            let index = if voxel { index.as_vec3().as_dvec3() } else { index };
            index - minimum
        });
        let [a, b, c] = p;
        let normal = (b - a).cross(c - a).normalize_or_zero();
        if normal == DVec3::ZERO {
            continue;
        }
        let triangle = Triangle { p, normal };
        if !blocks { surfaces.push(triangle); }
        if !voxel && normal.x.abs() > 1e-13 {
            let low = a.min(b).min(c).floor().as_ivec3();
            let high = a.max(b).max(c).ceil().as_ivec3();
            let extent = high - low + IVec3::ONE;
            spend(budget, extent.y as usize * extent.z as usize)?;
            for y in low.y..=high.y {
                for z in low.z..=high.z {
                    // Avoid rays which graze an edge or vertex.
                    let ray = DVec3::new(0., f64::from(y) + 1e-7, f64::from(z) + 1.618e-7);
                    if let Some(t) = ray_triangle(ray, DVec3::X, triangle) {
                        rays[y as usize * dims.z as usize + z as usize].push(t);
                    }
                }
            }
        }
    }
    let enclosed = if voxel {
        let distances = SurfaceDistances::new(&surfaces, dims, true);
        for (sample, p) in grid.iter_mut().zip(range(dims)) {
            let mut work = 0;
            distances.nearest(p.as_dvec3(), 1, sample, &mut work);
            spend(budget, work)?;
        }
        narrow_band_signs(&mut grid, dims, step as f32, isovalue, &surfaces)
    } else {
        sign_ray_samples(&mut grid, dims, &mut rays)
    };
    if !enclosed {
        return Ok(ContourMesh::default());
    }
    if !voxel && !blocks { sample_legacy_crossings(&mut grid, dims, &surfaces, budget)?; }
    let base = if voxel { minimum.as_ivec3() } else { IVec3::ZERO };
    let to_world = |p: DVec3| (origin + step * (minimum - base.as_dvec3() + p)).as_vec3().to_array();
    let sample = |p| {
        let s = if inside(p) { grid[index(p)] } else { Sample { dist: 1.0, triangle: usize::MAX } };
        (s, s.dist.is_sign_negative())
    };
    let mut out = extract_surface(
        dims, base, mode, &surfaces, sample, to_world, false, false, adaptivity, budget,
    )?;
    if let Some(threshold) = threshold {
        retain_components(&mut out, threshold);
    }
    Ok(out)
}

/// Spatially ordered leaves find the nearest triangle without scattering every
/// triangle into all the samples in its padded box.
struct SurfaceDistances<'a> {
    triangles: &'a [Triangle],
    order: Vec<(u64, usize)>,
    bounds: Vec<(DVec3, DVec3)>,
    leaves: usize,
    voxel: bool,
}

impl<'a> SurfaceDistances<'a> {
    const LEAF: usize = 8;

    fn new(triangles: &'a [Triangle], dims: IVec3, voxel: bool) -> Self {
        const BITS: u32 = 20;
        let scale = f64::from(1u32 << BITS) / dims.max_element() as f64;
        let spread = |x: u32| {
            let x = (u64::from(x) | (u64::from(x) << 32)) & 0x1f00000000ffff;
            let x = (x | x << 16) & 0x1f0000ff0000ff;
            let x = (x | x << 8) & 0x100f00f00f00f00f;
            let x = (x | x << 4) & 0x10c30c30c30c30c3;
            (x | x << 2) & 0x1249249249249249
        };
        let mut order: Vec<_> = triangles.iter().enumerate().map(|(i, t)| {
            let center = ((t.p[0] + t.p[1] + t.p[2]) * (scale / 3.)).as_uvec3();
            (spread(center.x) | spread(center.y) << 1 | spread(center.z) << 2, i)
        }).collect();
        order.sort_unstable();
        let leaves = triangles.len().div_ceil(Self::LEAF).next_power_of_two();
        let empty = (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY));
        let mut bounds = vec![empty; 2 * leaves];
        for (i, leaf) in order.chunks(Self::LEAF).enumerate() {
            let (lo, hi) = &mut bounds[leaves + i];
            for &(_, t) in leaf {
                for p in triangles[t].p {
                    *lo = lo.min(p);
                    *hi = hi.max(p);
                }
            }
        }
        for i in (1..leaves).rev() {
            let (a, b) = (bounds[2 * i], bounds[2 * i + 1]);
            bounds[i] = (a.0.min(b.0), a.1.max(b.1));
        }
        Self { triangles, order, bounds, leaves, voxel }
    }

    fn distance(&self, d: f64) -> f64 {
        if self.voxel { f64::from(d as f32) } else { d }
    }

    fn nearest(&self, p: DVec3, node: usize, best: &mut Sample, work: &mut usize) {
        *work += 1;
        let (lo, hi) = self.bounds[node];
        let delta = (lo - p).max(p - hi).max(DVec3::ZERO);
        if delta.max_element() >= 3. || self.distance(delta.length_squared()) > best.dist {
            return;
        }
        if node < self.leaves {
            let children = [2 * node, 2 * node + 1];
            let dist = |i: usize| {
                let (lo, hi) = self.bounds[i];
                (lo - p).max(p - hi).max(DVec3::ZERO).length_squared()
            };
            let children = if dist(children[0]) <= dist(children[1]) {
                children
            } else {
                [children[1], children[0]]
            };
            for child in children { self.nearest(p, child, best, work); }
            return;
        }
        let start = (node - self.leaves) * Self::LEAF;
        for &(_, triangle) in &self.order[start..(start + Self::LEAF).min(self.order.len())] {
            *work += 1;
            let t = self.triangles[triangle];
            let lo = t.p[0].min(t.p[1]).min(t.p[2]).floor() - 2.;
            let hi = t.p[0].max(t.p[1]).max(t.p[2]).ceil() + 2.;
            if p.cmplt(lo).any() || p.cmpgt(hi).any() { continue; }
            let d = self.distance(TriangleDistance::new(t).nearest(p).distance_squared(p));
            if d < best.dist || d == best.dist && triangle < best.triangle {
                *best = Sample { dist: d, triangle };
            }
        }
    }
}

fn sample_legacy_crossings(grid: &mut [Sample], dims: IVec3, triangles: &[Triangle], budget: &mut usize) -> Result<()> {
    let distances = SurfaceDistances::new(triangles, dims, false);
    for p in range(dims) {
        let at = field_index(dims, p);
        let negative = grid[at].dist.is_sign_negative();
        if !XYZ.into_iter().flat_map(|axis| [p + axis, p - axis]).any(|q| {
            q.cmpge(IVec3::ZERO).all() && q.cmplt(dims).all()
                && grid[field_index(dims, q)].dist.is_sign_negative() != negative
        }) {
            continue;
        }
        let mut sample = Sample::default();
        let mut work = 0;
        distances.nearest(p.as_dvec3(), 1, &mut sample, &mut work);
        spend(budget, work)?;
        let distance = sample.dist.sqrt().min(1.);
        sample.dist = if negative { -distance.max(f64::from(f32::EPSILON)) } else { distance };
        grid[at] = sample;
    }
    Ok(())
}

fn sign_ray_samples(grid: &mut [Sample], dims: IVec3, rays: &mut [Vec<f64>]) -> bool {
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
                let sample = &mut grid[field_index(dims, IVec3::new(x, y, z))];
                let interior = hits.len() % 2 == 0 && hit % 2 == 1;
                sample.dist = if interior { -1. } else { 1. };
                enclosed |= sample.dist.is_sign_negative();
            }
        }
    }
    enclosed
}

fn field_index(dims: IVec3, p: IVec3) -> usize {
    (p.x as usize * dims.y as usize + p.y as usize) * dims.z as usize + p.z as usize
}

/// OpenVDB's one-voxel band: intersecting samples block external sign
/// propagation, even where an open surface or a narrow gap defeats ray parity.
fn narrow_band_signs(grid: &mut [Sample], dims: IVec3, step: f32, isovalue: f32, triangles: &[Triangle]) -> bool {
    const OUT: u8 = 1;
    const CANDIDATE: u8 = 2;
    const CROSSING: u8 = 4;
    const ACTIVE: u8 = 8;
    const INTERSECTION: f64 = 0.75;
    const AXIAL: [IVec3; 6] = [IVec3::NEG_X, IVec3::X, IVec3::NEG_Y, IVec3::Y, IVec3::NEG_Z, IVec3::Z];
    let xyz = [IVec3::X, IVec3::Y, IVec3::Z];
    let id = |p| field_index(dims, p);
    let inside = |p: IVec3| p.cmpge(IVec3::ZERO).all() && p.cmplt(dims).all();
    let neighbours: Vec<_> = range(IVec3::splat(3))
        .map(|p| p - IVec3::ONE).filter(|&p| p != IVec3::ZERO).collect();
    let around = |p| neighbours.iter().map(move |&v| p + v).filter(move |&q| inside(q));
    let mut state = vec![0u8; grid.len()];
    let mut flood = Vec::new();
    let last = dims - IVec3::ONE;
    for p in range(dims) {
        if (p.cmpeq(IVec3::ZERO).any() || p.cmpeq(last).any()) && grid[id(p)].dist > INTERSECTION {
            state[id(p)] = OUT;
            flood.push(p);
        }
    }
    while let Some(p) = flood.pop() {
        for v in AXIAL {
            let q = p + v;
            if inside(q) && state[id(q)] & OUT == 0 && grid[id(q)].dist > INTERSECTION {
                state[id(q)] = OUT;
                flood.push(q);
            }
        }
    }
    for p in range(dims).filter(|&p| grid[id(p)].dist <= INTERSECTION) {
        let j = id(p);
        if around(p).any(|q| {
            let k = id(q);
            let sample = grid[k];
            if state[k] & OUT == 0 || sample.dist <= INTERSECTION { return false; }
            let Some(&tri) = triangles.get(sample.triangle) else { return false; };
            let near = TriangleDistance::new(tri).nearest(q.as_dvec3());
            (q.as_dvec3() - near).dot(p.as_dvec3() - near) > 0.0
        }) {
            state[j] |= OUT;
        }
        state[j] |= CANDIDATE;
        for q in around(p) { state[id(q)] |= CANDIDATE; }
    }
    for p in range(dims) {
        let j = id(p);
        if state[j] & CANDIDATE != 0
            && (state[j] & OUT != 0
                || grid[j].dist <= INTERSECTION && around(p).any(|q| state[id(q)] & OUT != 0))
        {
            state[j] |= CROSSING;
        }
    }
    let offset = (0.8 * f64::from(step)) as f32;
    let field: Vec<f32> = range(dims).map(|p| {
        let j = id(p);
        let sign = if state[j] & OUT == 0 { -1.0 } else { 1.0 };
        if state[j] & CANDIDATE != 0
            && (state[j] & CROSSING != 0 || around(p).any(|q| state[id(q)] & CROSSING != 0))
            && grid[j].dist.is_finite()
        {
            state[j] |= ACTIVE;
            sign * step * (grid[j].dist as f32).sqrt() - offset
        } else {
            sign * step
        }
    }).collect();
    let at = |p| if inside(p) { field[id(p)] } else { step };
    let inv_step = step.recip();
    let mut enclosed = false;
    for p in range(dims) {
        let j = id(p);
        let phi = field[j];
        let value = if state[j] & ACTIVE == 0 {
            phi
        } else {
            let norm2: f32 = xyz.into_iter().map(|axis| {
                let down = phi - at(p - axis);
                let up = at(p + axis) - phi;
                let (a, b) = if phi > 0.0 { (down.max(0.0), up.min(0.0)) }
                    else { (down.min(0.0), up.max(0.0)) };
                (a * a).max(b * b)
            }).sum();
            let denom = (phi * phi + norm2).sqrt();
            let normalized = if denom == 0.0 { phi }
                else { phi - step * (phi / denom) * (norm2.sqrt() * inv_step - 1.0) };
            (phi.min(normalized) + (offset - 1e-7)).clamp(-step, step)
        };
        grid[j].dist = (f64::from(value) - f64::from(isovalue)) / f64::from(step);
        enclosed |= value < isovalue;
    }
    enclosed
}

/// Extract an OpenVDB isosurface in a finite box. `value` returns the scalar
/// difference used for interpolation and the typed inside classification.
/// It also supplies the background outside the box.
pub fn volume_surface(
    minimum: IVec3,
    dims: IVec3,
    value: impl Fn(IVec3) -> (f64, bool),
    to_world: impl Fn(DVec3) -> [f32; 3],
    invert: bool,
    adaptivity: f32,
    budget: &mut usize,
) -> Result<ContourMesh> {
    if dims.min_element() <= 0 {
        return Ok(ContourMesh::default());
    }
    ensure!((0..3).all(|a| minimum[a] >= i32::MIN + 16
        && i64::from(minimum[a]) + i64::from(dims[a]) <= i64::from(i32::MAX - 16)),
        "volume grid coordinate out of range");
    ensure!(dims.max_element() <= i32::MAX - 2, "volume grid extent out of range");
    let base = minimum - IVec3::ONE;
    let dims = dims + 2 * IVec3::ONE;
    spend(budget, dims.to_array().into_iter().map(|n| n as usize).fold(1usize, usize::saturating_mul))?;
    extract_surface(
        dims, base, ContourMode::Voxel(1.0), &[],
        |p| {
            let (dist, inside) = value(base + p);
            (Sample { dist, triangle: usize::MAX }, inside)
        },
        to_world, invert, true, adaptivity, budget,
    )
}

#[allow(clippy::too_many_arguments)]
fn extract_surface(
    dims: IVec3,
    base: IVec3,
    mode: ContourMode,
    surfaces: &[Triangle],
    sample: impl Fn(IVec3) -> (Sample, bool),
    to_world: impl Fn(DVec3) -> [f32; 3],
    invert: bool,
    reverse_quad: bool,
    adaptivity: f32,
    budget: &mut usize,
) -> Result<ContourMesh> {
    let mut out = ContourMesh::default();
    let voxel = matches!(mode, ContourMode::Voxel(_));
    let adaptive = adaptivity > 1e-7;
    let inside = |p: IVec3| p.cmpge(IVec3::ZERO).all() && p.cmplt(dims).all();
    let mut adaptive_points = Vec::new();
    let mut blocked = HashSet::new();
    let mut cells = HashMap::<IVec3, [i32; 12]>::new();
    // Voxel output follows OpenVDB's tree order over the global coordinates.
    let points = |extent: IVec3| {
        let (tree, flat) = if voxel {
            (Some(tree_order(base, base + extent - IVec3::ONE).map(move |p| p - base)), None)
        } else {
            (None, Some(range(extent)))
        };
        tree.into_iter().flatten().chain(flat.into_iter().flatten())
    };
    for p in points(dims - IVec3::ONE) {
        let samples = CORNERS.map(|q| sample(p + q));
        let active = EDGES.map(|(a, b)| samples[a].1 != samples[b].1);
        if !active.contains(&true) {
            continue;
        }
        let groups = edge_groups(&active, &samples);
        let mut vertices = [-1; 12];
        let last_group = groups.iter().filter(|&&g| g < 12).copied().max().unwrap_or(0);
        if adaptive && (last_group > 0 || !adaptable_cell(p, 1, &|q| sample(q).1)) {
            blocked.insert((2, align(p + base, 2)));
        }
        for g in 0..=last_group {
            let mut count = 0;
            let mut mean = DVec3::ZERO;
            let mut qef = DMat3::ZERO;
            let mut rhs = DVec3::ZERO;
            for (e, &(a, b)) in EDGES.iter().enumerate() {
                if groups[e] != g {
                    continue;
                }
                let (s, t) = (samples[a].0, samples[b].0);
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
                vertices[e] = if adaptive { adaptive_points.len() } else { out.positions.len() } as i32;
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
            let at = (p + base).as_dvec3() + local;
            if adaptive {
                adaptive_points.push((p + base, at));
            } else {
                out.positions.push(to_world(at));
            }
        }
        cells.insert(p, vertices);
    }
    let quads_at = [[0, 1, 3, 2], [4, 6, 7, 5], [8, 9, 11, 10]];
    let mut raw_quads = Vec::new();
    for p in points(dims) {
        let negative = sample(p).1;
        for axis in 0..3 {
            let q = p + XYZ[axis];
            if !inside(q) || sample(q).1 == negative {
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
                if adaptive { blocked.insert((2, align(p + base, 2))); }
                continue;
            }
            if voxel {
                if axis == 2 { quad.swap(1, 3); }
                let reverse = negative ^ invert ^ (axis == 2);
                if adaptive {
                    raw_quads.push((quad, reverse));
                    continue;
                }
                quad = voxel_quad(quad, reverse, reverse_quad);
            } else if !negative {
                quad.reverse();
            }
            out.quads.push(quad);
        }
    }
    if adaptive {
        let value = |p| {
            let (s, inside) = sample(p - base);
            (s.dist as f32, inside)
        };
        adapt_voxel_regions(
            &mut out, adaptive_points, raw_quads, blocked, value, to_world, reverse_quad, adaptivity, budget,
        )?;
    }
    Ok(out)
}

fn voxel_quad([a, b, c, d]: [i32; 4], reverse: bool, reverse_quad: bool) -> [i32; 4] {
    // Remesh keeps the OpenVDB first corner; Volume to Mesh reverses all four.
    match (reverse, reverse_quad) {
        (true, true) => [a, b, c, d],
        (false, true) => [d, c, b, a],
        (true, false) => [d, a, b, c],
        (false, false) => [a, d, c, b],
    }
}

fn align(p: IVec3, n: i32) -> [i32; 3] { p.to_array().map(|a| a & !(n - 1)) }

fn adaptable_cell(p: IVec3, dim: i32, inside: &impl Fn(IVec3) -> bool) -> bool {
    // OpenVDB's adaptable configurations, packed by its corner-sign number
    // (X/Z cycle in each Y plane).
    const ADAPTABLE: [u64; 4] = [
        0x8acfc8cdaa8bfbdf, 0x80dfd0dd0000f0d1, 0x8b0f0000bb0bfb01, 0xfbdfd155b313f351,
    ];
    let n = [0, 1, 5, 4, 2, 3, 7, 6].into_iter().enumerate().fold(0usize, |bits, (i, c)| {
        bits | (usize::from(inside(p + dim * CORNERS[c])) << i)
    });
    ADAPTABLE[n / 64] & (1 << (n % 64)) != 0
}

fn manifold_block(p: IVec3, dim: i32, inside: &impl Fn(IVec3) -> bool) -> bool {
    if !adaptable_cell(p, dim, inside) { return false; }
    let corners = CORNERS.map(|q| inside(p + dim * q));
    for x in 0..3 {
        for y in 0..3 {
            for z in 0..3 {
                let at = [x, y, z];
                if !at.contains(&1) { continue; }
                let sign = inside(p + IVec3::from_array(at) * (dim / 2));
                if !CORNERS.iter().zip(corners).any(|(q, s)| s == sign
                    && (0..3).all(|a| at[a] == 1 || at[a] == 2 * q[a]))
                {
                    return false;
                }
            }
        }
    }
    true
}

#[allow(clippy::too_many_arguments)]
fn adapt_voxel_regions(
    out: &mut ContourMesh, points: Vec<(IVec3, DVec3)>, quads: Vec<([i32; 4], bool)>,
    mut blocked: HashSet<(i32, [i32; 3])>, value: impl Fn(IVec3) -> (f32, bool),
    to_world: impl Fn(DVec3) -> [f32; 3], reverse_quad: bool, adaptivity: f32, budget: &mut usize,
) -> Result<()> {
    spend(budget, points.len().saturating_mul(8).saturating_add(quads.len().saturating_mul(4)))?;
    let inside = |p| value(p).1;
    let mut remap = vec![0; points.len()];
    let mut result = Vec::with_capacity(points.len());
    let mut first = 0;
    for leaf in points.chunk_by(|a, b| align(a.0, 8) == align(b.0, 8)) {
        let gradients = if adaptivity < 1.0 {
            leaf.iter().map(|&(p, _)| {
                glam::Vec3::from_array(XYZ.map(|d| value(p + d).0 - value(p - d).0)).normalize_or_zero()
            }).collect::<Vec<_>>()
        } else { Vec::new() };
        let mut region = vec![None; leaf.len()];
        for dim in [2, 4, 8] {
            let mut blocks = BTreeMap::<[i32; 3], Vec<usize>>::new();
            for (i, &(p, _)) in leaf.iter().enumerate() {
                blocks.entry(align(p, dim)).or_default().push(i);
            }
            for (p, group) in blocks {
                let ok = !blocked.contains(&(dim, p))
                    && manifold_block(IVec3::from_array(p), dim, &inside)
                    && (gradients.is_empty() || group.iter().all(|&a| {
                        group.iter().all(|&b| 1. - gradients[a].dot(gradients[b]) <= adaptivity)
                    }));
                if ok {
                    for i in group { region[i] = Some((dim, p)); }
                } else if dim < 8 {
                    blocked.insert((dim * 2, align(IVec3::from_array(p), dim * 2)));
                }
            }
        }
        let mut merged = BTreeMap::<_, Vec<usize>>::new();
        for (i, (&(_, p), r)) in leaf.iter().zip(region).enumerate() {
            if let Some(r) = r {
                merged.entry(r).or_default().push(i);
            } else {
                remap[first + i] = result.len() as i32;
                result.push(to_world(p));
            }
        }
        for group in merged.into_values() {
            let mean = group.iter().map(|&i| leaf[i].1).sum::<DVec3>() / group.len() as f64;
            for i in group { remap[first + i] = result.len() as i32; }
            result.push(to_world(mean));
        }
        first += leaf.len();
    }
    out.positions = result;
    for (quad, reverse) in quads {
        let [a, b, c, d] = quad.map(|v| remap[v as usize]);
        let triangle = if a == d && a != b && a != c && b != c { [a, b, c] }
            else if b == c && b != a && b != d && a != d { [a, b, d] }
            else if a == b && a != c && a != d && c != d { [a, c, d] }
            else if c == d && c != a && c != b && a != b { [a, b, c] }
            else {
                if a != b && a != c && a != d && b != c && b != d && c != d {
                    out.quads.push(voxel_quad([a, b, c, d], reverse, reverse_quad));
                }
                continue;
            };
        out.triangles.push(if reverse { triangle } else { [triangle[2], triangle[1], triangle[0]] });
    }
    Ok(())
}

fn edge_groups(active: &[bool; 12], samples: &[(Sample, bool); 8]) -> [usize; 12] {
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
            if samples[common(a, b)].1 {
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
    fn volume_surface_interpolates_a_typed_threshold_without_changing_topology() {
        let iso = 1.25;
        let surface = volume_surface(
            IVec3::ZERO, IVec3::ONE,
            |p| {
                let v = if p == IVec3::ZERO { 1.0 } else { 0.0 };
                (v - iso, v < 1.0)
            },
            |p| p.as_vec3().to_array(), true, 0.0, &mut 100_000,
        ).unwrap();
        assert_eq!((surface.positions.len(), surface.quads.len()), (8, 6));
        // Topology uses threshold 1, but the real intersection is 0.25
        // voxel past the value-1 sample: each of three crossings contributes.
        for p in surface.positions {
            for x in p { assert!((x.abs() - 1.0 / 12.0).abs() < 1e-7); }
        }
    }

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
    fn voxel_narrow_band_preserves_coarse_gap_contour() {
        let positions = [
            [-0.8, -0.65, -0.45], [0.7, -0.65, -0.45], [0.85, 0.65, -0.45], [-0.8, 0.65, -0.45],
            [-0.82, -0.65, 0.45], [0.72, -0.7, 0.50], [0.9, 0.68, 0.62], [-0.75, 0.65, 0.48],
            [-0.7, -0.7, 0.92], [0.65, -0.68, 0.93], [0.8, 0.4, 1.1], [-0.66, 0.32, 1.05],
        ];
        let triangles = [
            [0, 3, 2], [0, 2, 1], [0, 1, 5], [0, 5, 4], [1, 2, 6], [1, 6, 5],
            [2, 3, 7], [2, 7, 6], [3, 0, 4], [3, 4, 7], [4, 5, 6], [4, 6, 7], [8, 9, 10], [8, 10, 11],
        ];
        let mesh = contour_mesh(&positions, &triangles, ContourMode::Voxel(0.35), None, &mut 100_000).unwrap();
        assert_eq!((mesh.positions.len(), mesh.quads.len(), mesh.triangles.len()), (102, 100, 0));
        let near = |a: [f32; 3], b: [f32; 3]| {
            a.into_iter().zip(b).all(|(a, b)| (a - b).abs() < 1e-4)
        };
        assert!(near(mesh.positions[0], [-0.7335522, -0.4295497, -0.38333336]));
        assert!(near(mesh.positions[101], [0.71582323, 0.36372352, 1.0636497]));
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
