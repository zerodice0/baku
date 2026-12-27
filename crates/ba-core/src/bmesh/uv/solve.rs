use super::{Chart, Topology, Union};
use glam::{DVec2, DVec3};
use rayon::prelude::*;
use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};
use wide::{f64x2, f64x4};

mod cholesky;
mod slim;
mod stretch;
pub use stretch::minimize_stretch;

#[derive(Clone, Copy)]
pub enum UnwrapMethod {
    Conformal,
    AngleBased,
    MinimumStretch,
}

pub struct UnwrapOptions<'a> {
    pub fill_holes:bool,
    pub original_bounds:bool,
    pub preserve_pins:bool,
    pub selected:&'a [bool],
    pub iterations:usize,
    pub no_flip:bool,
    pub weights:&'a [f32],
    pub weight_factor:f64,
}

struct ChartMesh {
    points: Vec<DVec3>,
    coords: Vec<DVec2>,
    pinned: Vec<bool>,
    nodes: Vec<usize>,
    boundary: Vec<bool>,
    tris: Vec<[usize; 3]>,
    parametric_order: Vec<u32>,
}

fn index_chart(t: &Topology<'_>, chart: &[usize], slots: &mut [u32]) {
    let mut count = 0;
    for &f in chart {
        slots[f] = count as u32;
        count += t.face(f).len();
    }
}

// ParamHandle inserts faces into a shared bucket-linked list, then prepends
// each triangle's edges to its chart. SLIM starts its circular embedding at
// the first boundary edge in that order, so the list order affects authored UVs.
struct ParamFaceOrder {
    offsets: Vec<u32>,
    ranks: Vec<u32>,
}

impl ParamFaceOrder {
    fn new(t: &Topology<'_>) -> Self {
        const SIZES: &[usize] = &[1, 3, 5, 11, 17, 37, 67, 131, 257, 521, 1031, 2053, 4099,
            8209, 16411, 32771, 65537, 131101, 262147, 524309, 1048583, 2097169, 4194319,
            8388617, 16777259, 33554467, 67108879, 134217757, 268435459];
        const NONE: u32 = u32::MAX;
        let mut offsets = vec![0; t.selected.len()];
        let total = t.selected_faces().map(|f| t.face(f).len().saturating_sub(2)).sum::<usize>();
        let mut keys = Vec::with_capacity(total);
        let mut next = Vec::with_capacity(total);
        let mut size = 0;
        let mut buckets = vec![NONE; SIZES[size]];
        let mut head = NONE;
        let insert = |i: u32, key: u32, next: &mut [u32], buckets: &mut [u32], head: &mut u32| {
            let len = buckets.len();
            let bucket = &mut buckets[key as usize % len];
            if *bucket == NONE {
                *bucket = i;
                next[i as usize] = *head;
                *head = i;
            } else {
                next[i as usize] = next[*bucket as usize];
                next[*bucket as usize] = i;
            }
        };
        for f in t.selected_faces() {
            offsets[f] = keys.len() as u32;
            for _ in 0..t.face(f).len().saturating_sub(2) {
                let i = keys.len() as u32;
                keys.push(f as u32);
                next.push(NONE);
                insert(i, f as u32, &mut next, &mut buckets, &mut head);
                if next.len() > 3 * buckets.len() && size + 1 < SIZES.len() {
                    size += 1;
                    buckets.clear();
                    buckets.resize(SIZES[size], NONE);
                    let mut current = std::mem::replace(&mut head, NONE);
                    while current != NONE {
                        let following = next[current as usize];
                        insert(current, keys[current as usize], &mut next, &mut buckets, &mut head);
                        current = following;
                    }
                }
            }
        }
        let mut index = 0;
        while head != NONE {
            let following = next[head as usize];
            next[head as usize] = index;
            index += 1;
            head = following;
        }
        Self { offsets, ranks: next }
    }

    fn rank(&self, face: usize, triangle: usize) -> u32 {
        self.ranks[self.offsets[face] as usize + triangle]
    }
}

impl ChartMesh {
    fn new(
        t: &Topology<'_>,
        chart: &[usize],
        slots: &[u32],
        uv: &[DVec2],
        pin: &[bool],
        from_uv: bool,
        fill_holes: bool,
        face_order: Option<&ParamFaceOrder>,
    ) -> Option<Self> {
        let &last = chart.last()?;
        let count = slots[last] as usize + t.face(last).len();
        let corners = || t.corners(chart).enumerate();
        let slot = |l| {
            let f = t.corner_face(l);
            slots[f] as usize + (l - t.face(f).start)
        };
        let mut union = Union::new(count);
        let mut cut = vec![false; count];
        for (idx, l) in corners() {
            if !t.joined(l, from_uv.then_some(uv), Some((uv, pin))) {
                cut[idx] = true;
                continue;
            }
            for (a, b) in t.pair(l).unwrap() {
                union.join(slot(a), slot(b));
            }
        }
        let mut root_node = vec![usize::MAX; count];
        let mut points = Vec::new();
        let mut coords = Vec::new();
        let mut pinned = Vec::new();
        let mut nodes = Vec::with_capacity(count);
        for (idx, l) in corners() {
            let root = union.root(idx);
            let n = root_node[root];
            if n == usize::MAX {
                root_node[root] = points.len();
                nodes.push(points.len());
                points.push(t.position(l));
                coords.push(uv[l]);
                pinned.push(pin[l]);
            } else {
                if pin[l] {
                    if pinned[n] && coords[n] != uv[l] {
                        return None;
                    }
                    coords[n] = uv[l];
                    pinned[n] = true;
                }
                nodes.push(n);
            }
        }
        let mut boundary = vec![false; points.len()];
        let mut boundary_edges = Vec::new();
        for (idx, l) in corners() {
            if cut[idx] {
                let (a, b) = (nodes[idx], nodes[slot(t.next(l))]);
                boundary[a] = true;
                boundary[b] = true;
                if fill_holes {
                    boundary_edges.push((a, b));
                }
            }
        }
        let mut tris = Vec::new();
        let mut parametric_order = Vec::new();
        let mut polygon = Vec::new();
        let mut used = vec![false; points.len()];
        for &f in chart {
            let r = t.face(f);
            if r.len() == 4 {
                let quad = [0, 1, 2, 3].map(|i| t.position(r.start + i).as_vec3());
                // The projected perimeter is a tie-breaker for almost square
                // quads. Use the same Newell summation and sign as polyfill.
                let mut normal = glam::Vec3::ZERO;
                for i in 0..4 {
                    let a = quad[(i + 3) % 4];
                    let b = quad[i];
                    let (d, s) = (a - b, a + b);
                    normal += glam::Vec3::new(d.y*s.z, d.z*s.x, d.x*s.y);
                }
                let (x, y) = super::project::basis(-normal.try_normalize().unwrap_or(glam::Vec3::Z));
                let [a, b, c, d] = quad.map(|p| glam::Vec2::new(x.dot(p), y.dot(p)));
                // Ear clipping starts at corner zero, creating the 1–3 diagonal.
                // The beautifier scores the shared edge from the second ear.
                // Rotating the score arguments changes f32 area rounding.
                let triangles = if super::pack::blenlib::rotate_cost(c, d, a, b).0 < 0. {
                    [[3, 0, 2], [0, 1, 2]]
                } else {
                    [[3, 0, 1], [1, 2, 3]]
                };
                polygon.clear();
                polygon.extend(triangles.map(|tri| tri.map(|i| r.start + i)));
            } else {
                t.triangles(f, &mut polygon);
            }
            let base = slots[f] as usize;
            for (triangle, &tri) in polygon.iter().enumerate() {
                let ids = tri.map(|l| nodes[base + (l - r.start)]);
                if nondegenerate(ids.map(|i| points[i])) {
                    for i in ids {
                        used[i] = true;
                    }
                    tris.push(ids);
                    if let Some(order) = face_order { parametric_order.push(order.rank(f, triangle)); }
                }
            }
        }
        for (i, &used) in used.iter().enumerate() {
            if !used {
                pinned[i] = true;
            }
        }
        if fill_holes {
            cap_holes(&mut tris, &mut boundary, &boundary_edges, &points);
        }
        Some(Self {
            points,
            coords,
            pinned,
            nodes,
            boundary,
            tris,
            parametric_order,
        })
    }

    fn vertex_order(&self) -> Vec<u64> {
        let mut keys = vec![u64::MAX; self.points.len()];
        for (&rank, tri) in self.parametric_order.iter().zip(&self.tris) {
            for (j, &v) in tri.iter().enumerate() {
                keys[v] = keys[v].min(3 * u64::from(rank) + j as u64);
            }
        }
        keys
    }
}

fn cap_holes(
    tris: &mut Vec<[usize; 3]>,
    boundary: &mut [bool],
    edges: &[(usize, usize)],
    points: &[DVec3],
) {
    let mut next = BTreeMap::new();
    for &(a, b) in edges {
        if next.insert(a, b).is_some() {
            return;
        }
    }
    let mut rings = Vec::new();
    while let Some((&start, _)) = next.first_key_value() {
        let mut ring = Vec::new();
        let mut length = 0.;
        let mut i = start;
        loop {
            let Some(j) = next.remove(&i) else {
                return;
            };
            ring.push(i);
            length += points[i].distance(points[j]);
            i = j;
            if i == start {
                break;
            }
        }
        if ring.len() >= 3 {
            rings.push((length, ring));
        }
    }
    if rings.len() <= 1 {
        return;
    }
    let outer = rings
        .iter()
        .enumerate()
        .max_by(|a, b| a.1.0.total_cmp(&b.1.0))
        .unwrap()
        .0;
    let mut cap = Vec::new();
    for (i, (_, mut ring)) in rings.into_iter().enumerate() {
        if i == outer {
            continue;
        }
        ring.reverse();
        cap.clear();
        if crate::triangulate::triangles(
            ring.len(),
            |i| points[ring[i]].as_vec3().to_array(),
            &mut cap,
        )
        .is_err()
        {
            continue;
        }
        for t in &cap {
            let tri = t.map(|j| ring[j]);
            if nondegenerate(tri.map(|j| points[j])) {
                tris.push(tri);
            }
        }
        for v in ring {
            boundary[v] = false;
        }
    }
}

fn nondegenerate([a, b, c]: [DVec3; 3]) -> bool {
    let (ab, ac) = (b - a, c - a);
    let ab2 = ab.length_squared();
    ab.cross(ac).length_squared() > (ab2 * ab2.max(ac.length_squared())) * 1e-24
}

// Local triangle coordinates: (0,0), (length,0), (x,y).
fn metric([a, b, c]: [DVec3; 3]) -> Option<[f64; 3]> {
    let (ab, ac) = (b - a, c - a);
    let ab2 = ab.length_squared();
    let area2 = ab.cross(ac).length_squared();
    if area2 <= (ab2 * ab2.max(ac.length_squared())) * 1e-24 {
        return None;
    }
    let len = ab2.sqrt();
    Some([len, ab.dot(ac) / len, area2.sqrt() / len])
}

fn angles([a, b, c]: [DVec3; 3]) -> [f64; 3] {
    let at = |a: DVec3, b: DVec3, c: DVec3| {
        let (u, v) = (b - a, c - a);
        u.cross(v).length().atan2(u.dot(v)).clamp(1e-5, PI - 1e-5)
    };
    [at(a, b, c), at(b, c, a), at(c, a, b)]
}

fn dot(a: &[f64], b: &[f64]) -> f64 {
    let (a, ta) = a.as_chunks::<4>();
    let (b, tb) = b.as_chunks::<4>();
    let mut sum = -0.0;
    for (&a, &b) in a.iter().zip(b) {
        for v in (f64x4::from_array(a) * f64x4::from_array(b)).to_array() {
            sum += v;
        }
    }
    for (&a, &b) in ta.iter().zip(tb) {
        sum += a * b;
    }
    sum
}

fn advance(x: &mut [f64], r: &mut [f64], z: &mut [f64], p: &[f64], q: &[f64], diag: &[f64], a: f64) -> f64 {
    let (x, tx) = x.as_chunks_mut::<4>();
    let (r, tr) = r.as_chunks_mut::<4>();
    let (z, tz) = z.as_chunks_mut::<4>();
    let (p, tp) = p.as_chunks::<4>();
    let (q, tq) = q.as_chunks::<4>();
    let (d, td) = diag.as_chunks::<4>();
    let mut next = -0.0;
    let step = f64x4::splat(a);
    for ((((x, r), z), &p), (&q, &d)) in x.iter_mut().zip(r).zip(z).zip(p).zip(q.iter().zip(d)) {
        let new_x = f64x4::from_array(*x) + step * f64x4::from_array(p);
        let new_r = f64x4::from_array(*r) - step * f64x4::from_array(q);
        let new_z = new_r / f64x4::from_array(d);
        *x = new_x.to_array();
        *r = new_r.to_array();
        *z = new_z.to_array();
        // Accumulate lanes in the original scalar order, without an FMA.
        for term in (new_r * new_z).to_array() {
            next += term;
        }
    }
    for ((((x, r), z), p), (q, d)) in tx.iter_mut().zip(tr).zip(tz).zip(tp).zip(tq.iter().zip(td)) {
        *x += a * p;
        *r -= a * q;
        *z = *r / d;
        next += *r * *z;
    }
    next
}

fn advance_direction(p: &mut [f64], z: &[f64], b: f64) {
    let (p, tp) = p.as_chunks_mut::<4>();
    let (z, tz) = z.as_chunks::<4>();
    let step = f64x4::splat(b);
    for (p, &z) in p.iter_mut().zip(z) {
        *p = (f64x4::from_array(z) + step * f64x4::from_array(*p)).to_array();
    }
    for (p, z) in tp.iter_mut().zip(tz) {
        *p = z + b * *p;
    }
}

/// Matrix-free, diagonally preconditioned conjugate gradients on normal equations.
fn pcg(rhs: &[f64], diag: &[f64], x: &mut [f64], apply: impl FnMut(&[f64], &mut [f64])) -> bool {
    let mut apply = apply;
    let mut q = vec![0.; rhs.len()];
    apply(x, &mut q);
    let mut r: Vec<_> = rhs.iter().zip(&q).map(|(b, ax)| b - ax).collect();
    let mut z: Vec<_> = r.iter().zip(diag).map(|(r, d)| r / d).collect();
    let mut p = z.clone();
    let mut rho = dot(&r, &z);
    let limit = rho.max(0.) * 1e-18;
    for _ in 0..rhs.len().saturating_mul(2).clamp(32, 3000) {
        if rho <= limit {
            return true;
        }
        apply(&p, &mut q);
        let divisor = dot(&p, &q);
        if divisor <= 0. || !divisor.is_finite() {
            break;
        }
        let a = rho / divisor;
        let next = advance(x, &mut r, &mut z, &p, &q, diag, a);
        advance_direction(&mut p, &z, next / rho);
        rho = next;
    }
    rho <= limit.max(1e-24)
}

// Angle-based flattening: fit triangle angles to flat triangle/vertex sums and the
// sine-law wheel constraints. Each step projects onto the linearized constraints.
fn flatten_angles(mesh: &ChartMesh) -> Option<Vec<f64>> {
    let mut around = vec![Vec::new(); mesh.points.len()];
    let mut target = Vec::with_capacity(3 * mesh.tris.len());
    for (i, &t) in mesh.tris.iter().enumerate() {
        target.extend(angles(t.map(|v| mesh.points[v])));
        for (j, v) in t.into_iter().enumerate() {
            if !mesh.boundary[v] {
                around[v].push(3 * i + j);
            }
        }
    }
    let rings: Vec<_> = around.iter().filter(|v| !v.is_empty()).collect();
    for ring in &rings {
        let scale = TAU / ring.iter().map(|&i| target[i]).sum::<f64>();
        for &i in *ring {
            target[i] = (target[i] * scale).clamp(1e-5, PI - 1e-5);
        }
    }
    let weights: Vec<_> = target.iter().map(|a| a * a).collect();
    let mut a = target.clone();
    let count = 2 * rings.len();
    let mut offsets = Vec::with_capacity(count + 1);
    let mut terms = Vec::with_capacity(3 * rings.iter().map(|r| r.len()).sum::<usize>());
    offsets.push(0);
    for ring in &rings {
        terms.extend(ring.iter().map(|&i| (i, 1.)));
        offsets.push(terms.len());
        for &i in *ring {
            let t = i / 3 * 3;
            terms.push((t + (i + 1) % 3, 0.));
            terms.push((t + (i + 2) % 3, 0.));
        }
        offsets.push(terms.len());
    }
    const EPS: f64 = 1e-12;
    let triangle_weights = weights.as_chunks::<3>().0;
    let inverse: Vec<_> = triangle_weights.iter().map(|w| (w[0] + w[1] + w[2] + EPS).recip()).collect();
    let face_step: Vec<_> = target.as_chunks::<3>().0.iter().zip(&inverse)
        .map(|(t, &d)| (PI - t[0] - t[1] - t[2]) * d).collect();
    let mut rhs = vec![0.; count];
    let mut diag = rhs.clone();
    let mut delta = vec![0.; a.len()];
    let mut trig = vec![[0.; 2]; a.len()];
    let mut multipliers = rhs.clone();
    // Each angle occurs in exactly one triangle row. Eliminating those
    // independent rows leaves the Schur complement on the vertex wheels.
    let project = |v: &mut [f64]| {
        for ((v, w), &d) in v.as_chunks_mut::<3>().0.iter_mut().zip(triangle_weights).zip(&inverse) {
            let m = (v[0] + v[1] + v[2]) * d;
            for j in 0..3 { v[j] -= w[j] * m; }
        }
    };
    for _ in 0..18 {
        for (out, &angle) in trig.iter_mut().zip(&a) {
            let (sin, cos) = angle.sin_cos();
            *out = [sin.ln(), cos / sin];
        }
        for (j, ring) in rings.iter().enumerate() {
            let k = 2 * j;
            rhs[k] = TAU - ring.iter().map(|&i| a[i]).sum::<f64>();
            let wheel = &mut terms[offsets[k + 1]..offsets[k + 2]];
            let mut sum = 0.;
            for pair in wheel.chunks_exact_mut(2) {
                let (b, c) = (pair[0].0, pair[1].0);
                sum += trig[b][0] - trig[c][0];
                pair[0].1 = trig[b][1];
                pair[1].1 = -trig[c][1];
            }
            rhs[k + 1] = -sum;
        }
        if rhs.iter().all(|r| r.abs() < 2e-7)
            && a.as_chunks::<3>().0.iter().all(|t| (PI - t[0] - t[1] - t[2]).abs() < 2e-7) {
            return Some(a);
        }
        let rows = || offsets.windows(2).map(|span| &terms[span[0]..span[1]]);
        for (i, row) in rows().enumerate() {
            rhs[i] -= row.iter().map(|&(j, d)| d * (target[j] - a[j] + weights[j] * face_step[j / 3])).sum::<f64>();
            diag[i] = EPS;
            for terms in row.chunk_by(|a, b| a.0 / 3 == b.0 / 3) {
                let sum = terms.iter().map(|&(j, d)| weights[j] * d).sum::<f64>();
                diag[i] += terms.iter().map(|&(j, d)| weights[j] * d * d).sum::<f64>()
                    - sum * sum * inverse[terms[0].0 / 3];
            }
        }
        let accumulate = |multipliers: &[f64], delta: &mut [f64]| {
            delta.fill(0.);
            for (row, &m) in rows().zip(multipliers) {
                for &(i, d) in row { delta[i] += d * m * weights[i]; }
            }
            project(delta);
        };
        multipliers.fill(0.);
        if !pcg(&rhs, &diag, &mut multipliers, |x, q| {
            accumulate(x, &mut delta);
            for (j, row) in rows().enumerate() {
                q[j] = EPS * x[j] + row.iter().map(|&(i, d)| d * delta[i]).sum::<f64>();
            }
        }) { return None; }
        accumulate(&multipliers, &mut delta);
        for i in 0..delta.len() {
            delta[i] += target[i] - a[i] + weights[i] * face_step[i / 3];
        }
        let mut step: f64 = 1.;
        for (&a, &d) in a.iter().zip(&delta) {
            if d < 0. {
                step = step.min(0.9 * (a - 1e-6) / -d);
            }
            if d > 0. {
                step = step.min(0.9 * (PI - 1e-6 - a) / d);
            }
        }
        for (a, d) in a.iter_mut().zip(&delta) {
            *a += step * d;
        }
    }
    None
}

/// A pair of rows of the rectangular factor, in block CSR with an implicit
/// three-block stride. Each gradient represents one complex coefficient.
struct ConformalTriangle {
    points: [u32; 3],
    gradients: [DVec2; 3],
}

impl ConformalTriangle {
    const FIXED: u32 = u32::MAX;

    #[inline]
    fn columns(&self, j: usize) -> (DVec2, DVec2) {
        if self.points[j] == Self::FIXED {
            return (DVec2::ZERO, DVec2::ZERO);
        }
        let a = self.gradients[j];
        (a, DVec2::new(-a.y, a.x))
    }

    #[inline]
    fn multiply_pinned(&self, x: &[f64], q: &mut [f64]) {
        let row = |j: usize| {
            let index = self.points[j];
            let (a, b) = self.columns(j);
            if index == Self::FIXED {
                (a * x[0], b * x[0])
            } else {
                let index = index as usize * 2;
                let (u, v) = (x[index], x[index + 1]);
                (a * u, b * v)
            }
        };
        let [(a0, b0), (a1, b1), (a2, b2)] = [row(0), row(1), row(2)];
        let d = (((((DVec2::splat(-0.0) + a0) + b0) + a1) + b1) + a2) + b2;
        // Each triangle has distinct free points. Contributions to each
        // point still arrive in triangle and equation order.
        for (j, &index) in self.points.iter().enumerate() {
            let (a, b) = self.columns(j);
            let u = if index == Self::FIXED { 0 } else { 2 * index as usize };
            let v = if index == Self::FIXED { 0 } else { u + 1 };
            q[u] += a.x * d.x;
            q[v] += b.x * d.x;
            q[u] += a.y * d.y;
            q[v] += b.y * d.y;
        }
    }

    #[inline(always)]
    fn multiply_free(&self, x: &[[f64; 2]], q: &mut [[f64; 2]]) {
        let [i, j, k] = self.points;
        let (i, j, k) = (i as usize, j as usize, k as usize);
        let [ga, gb, gc] = self.gradients;
        let row = |[u, v]: [f64; 2], g: DVec2| {
            let a = f64x2::from_array(g.to_array());
            let b = f64x2::from_array([-g.y, g.x]);
            (a * f64x2::from_array([u, u]), b * f64x2::from_array([v, v]))
        };
        let (a0, b0) = row(x[i], ga);
        let (a1, b1) = row(x[j], gb);
        let (a2, b2) = row(x[k], gc);
        let d = (((((f64x2::from_array([-0.0; 2]) + a0) + b0) + a1) + b1) + a2) + b2;
        let [dx, dy] = d.to_array();
        let dx = f64x2::from_array([dx, dx]);
        let dy = f64x2::from_array([dy, dy]);
        let accumulate = |dst: &mut [f64; 2], g: DVec2| {
            let gx = f64x2::from_array([g.x, -g.y]);
            let gy = f64x2::from_array([g.y, g.x]);
            *dst = ((f64x2::from_array(*dst) + gx * dx) + gy * dy).to_array();
        };
        accumulate(&mut q[i], ga);
        accumulate(&mut q[j], gb);
        accumulate(&mut q[k], gc);
    }
}

/// Apply the factor and its transpose in a single ordered pass. The few rows
/// incident to a pin retain the scalar zero-products of the original factor.
fn conformal_product(rows: &[ConformalTriangle], pins: &[usize], x: &[f64], q: &mut [f64]) {
    q.fill(0.);
    let mut from = 0;
    for &pin in pins {
        let (x2, _) = x.as_chunks::<2>();
        let (q2, _) = q.as_chunks_mut::<2>();
        for row in &rows[from..pin] {
            row.multiply_free(x2, q2);
        }
        rows[pin].multiply_pinned(x, q);
        from = pin + 1;
    }
    let (x2, _) = x.as_chunks::<2>();
    let (q2, _) = q.as_chunks_mut::<2>();
    for row in &rows[from..] {
        row.multiply_free(x2, q2);
    }
}

#[cfg(test)]
#[test]
fn conformal_factor_retains_sum_order_at_shared_vertices_and_pins() {
    let gradients = [DVec2::new(-0.75, -0.6), DVec2::new(0.75, -0.1), DVec2::new(0., 0.7)];
    let fixed = ConformalTriangle::FIXED;
    let equations = [[1, 2, 0], [0, fixed, 3], [2, 1, 3]].map(|points| ConformalTriangle { points, gradients });
    let x = [0.8, -0.3, 9., -2.7, 0., 0.2, -1.3, 1e-9];
    let mut actual = [0.; 8];
    let mut expected = actual;
    conformal_product(&equations, &[1], &x, &mut actual);
    for t in equations {
        let mut ids = [0; 6];
        let mut rows = [[0.; 6]; 2];
        for (j, point) in t.points.into_iter().enumerate() {
            if point != fixed {
                let g = t.gradients[j];
                ids[2 * j] = point as usize * 2;
                ids[2 * j + 1] = point as usize * 2 + 1;
                rows[0][2 * j] = g.x;
                rows[0][2 * j + 1] = -g.y;
                rows[1][2 * j] = g.y;
                rows[1][2 * j + 1] = g.x;
            }
        }
        for row in rows {
            let d: f64 = (0..6).map(|j| row[j] * x[ids[j]]).sum();
            for j in 0..6 {
                expected[ids[j]] += row[j] * d;
            }
        }
    }
    assert_eq!(actual.map(f64::to_bits), expected.map(f64::to_bits));
}

#[cfg(test)]
#[test]
fn pcg_simd_keeps_residual_reduction_order_and_scalar_tail() {
    let old_r = [0.15, -12.8, 2e-21, 17.3, -1.19, 80.01, -0.01];
    let old_x = [0., -0., -8.25, 4.1, 18.2, 4., -10.1];
    let p = [17.9, 3.71, -0.31, -20., 2.18, 7e-23, 0.2];
    let q = [2.1, 0.46, 3.31, -0.48, 14.28, -1.7, -0.02];
    let d = [3.71, 5.3, 1.9, 3.18, 8.32, 10.81, 1.17];
    let (mut x, mut r, mut z) = (old_x, old_r, [0.; 7]);
    let (mut ex, mut er, mut ez) = (old_x, old_r, [0.; 7]);
    let a = 1.19;
    let actual_rho = advance(&mut x, &mut r, &mut z, &p, &q, &d, a);
    let mut expected_rho = -0.0f64;
    for i in 0..d.len() {
        ex[i] += a * p[i];
        er[i] -= a * q[i];
        ez[i] = er[i] / d[i];
        expected_rho += er[i] * ez[i];
    }
    assert_eq!(actual_rho.to_bits(), expected_rho.to_bits());
    assert_eq!(x.map(f64::to_bits), ex.map(f64::to_bits));
    assert_eq!(r.map(f64::to_bits), er.map(f64::to_bits));
    assert_eq!(z.map(f64::to_bits), ez.map(f64::to_bits));

    let scalar_dot: f64 = p.iter().zip(&q).map(|(p, q)| p * q).sum();
    assert_eq!(dot(&p, &q).to_bits(), scalar_dot.to_bits());
    let mut next = p;
    let b = 0.78;
    advance_direction(&mut next, &z, b);
    assert_eq!(next.map(f64::to_bits), std::array::from_fn(|i| (ez[i] + b * p[i]).to_bits()));
}

/// Normalize the triangle by its longest side. Scaling equations by a
/// triangle-dependent area weight changes the least-squares solution.
fn conformal_gradients(
    mut ids: [usize; 3],
    points: &[DVec3],
    flat: Option<&[f64]>,
    flip: bool,
) -> ([usize; 3], [DVec2; 3]) {
    if flip {
        ids.swap(1, 2);
    }
    let (cosine, sine) = if let Some(flat) = flat {
        let mut angle = [flat[0], flat[1], flat[2]];
        if flip {
            angle.swap(1, 2);
        }
        let mut sin = angle.map(f64::sin);
        let max = sin[0].max(sin[1]).max(sin[2]);
        if sin[2] != max {
            let shift = if sin[1] == max { 2 } else { 1 };
            ids.rotate_left(shift);
            angle.rotate_left(shift);
            sin.rotate_left(shift);
        }
        let ratio = if sin[2] == 0. { 1. } else { sin[1] / sin[2] };
        (angle[0].cos() * ratio, sin[0] * ratio)
    } else {
        let [a, b, c] = ids.map(|i| points[i]);
        let [ab, bc, ca] = [b - a, c - b, a - c];
        let [ab2, bc2, ca2] = [ab.length_squared(), bc.length_squared(), ca.length_squared()];
        if ab2 >= bc2 && ab2 >= ca2 {
            (ab.dot(-ca) / ab2, ab.cross(ca).length() / ab2)
        } else if ca2 >= bc2 {
            ids.rotate_left(2);
            (ca.dot(-bc) / ca2, ca.cross(bc).length() / ca2)
        } else {
            ids.rotate_left(1);
            (bc.dot(-ab) / bc2, bc.cross(ab).length() / bc2)
        }
    };
    (ids, [DVec2::new(cosine - 1., sine), DVec2::new(-cosine, -sine), DVec2::X])
}

fn complex_mul(a: DVec2, b: DVec2) -> DVec2 {
    DVec2::new(a.x * b.x - a.y * b.y, a.x * b.y + a.y * b.x)
}

fn conformal(
    mesh: &mut ChartMesh,
    flat: Option<&[f64]>,
    cache: Option<&mut Option<(bool, cholesky::Factor)>>,
) -> bool {
    if mesh.boundary.iter().filter(|&&b| b).take(2).count() < 2 || mesh.tris.is_empty() {
        return false;
    }
    let mut fixed = mesh.pinned.clone();
    let (mut n_real, mut first_pin) = (0, 0);
    if fixed.iter().any(|&p| p) {
        let mut used = vec![false; mesh.points.len()];
        for &i in mesh.tris.iter().flatten() {
            used[i] = true;
        }
        for (i, (&p, used)) in fixed.iter().zip(used).enumerate() {
            if p && used {
                first_pin = i;
                n_real += 1;
            }
        }
    }
    let chart_area = |coords: &[DVec2]| mesh.tris.iter().map(|&tri| {
        let [a, b, c] = tri.map(|i| coords[i]);
        (b - a).perp_dot(c - a).abs()
    }).sum::<f64>();
    let single = (n_real == 1).then(|| (mesh.coords[first_pin], chart_area(&mesh.coords)));
    if n_real < 2 {
        // With at most one user pin, solve at the chart's geometric extrema;
        // a single user pin is restored by a similarity transform afterward.
        let (mut lo, mut hi) = ([0; 3], [0; 3]);
        let order = mesh.vertex_order();
        let later = |i: usize, j: usize| order[i] != u64::MAX && (order[j] == u64::MAX || order[i] > order[j]);
        for (i, p) in mesh.points.iter().enumerate() {
            for k in 0..3 {
                let (a, b) = (mesh.points[lo[k]][k], mesh.points[hi[k]][k]);
                if p[k] < a || p[k] == a && later(i, lo[k]) { lo[k] = i; }
                if p[k] > b || p[k] == b && later(i, hi[k]) { hi[k] = i; }
            }
        }
        let extent: [f64; 3] = std::array::from_fn(|k| mesh.points[hi[k]][k] - mesh.points[lo[k]][k]);
        let mut axis = 0;
        for k in 1..3 {
            if extent[k] > extent[axis] { axis = k; }
        }
        let (a, b) = (lo[axis], hi[axis]);
        if n_real == 1 {
            fixed[first_pin] = false;
        }
        if a == b {
            let [a, b, _] = mesh.tris[0];
            fixed[a] = true;
            fixed[b] = true;
            mesh.coords[a] = DVec2::new(0., 0.5);
            mesh.coords[b] = DVec2::new(1., 0.5);
        } else {
            let d = (mesh.points[b] - mesh.points[a]).abs();
            let (x, y) = if d.x > d.y && d.x > d.z {
                (0, if d.y > d.z { 1 } else { 2 })
            } else if d.y > d.x && d.y > d.z {
                (1, if d.x > d.z { 0 } else { 2 })
            } else {
                (if d.x > d.y { 0 } else { 1 }, 2)
            };
            for i in [a, b] {
                mesh.coords[i] = DVec2::new(mesh.points[i][x], mesh.points[i][y]);
                fixed[i] = true;
            }
        }
    }
    // The winding of fully pinned faces determines the orientation of the solve.
    let flip = n_real >= 3 && mesh.tris.iter().filter(|tri| tri.iter().all(|&i| fixed[i]))
        .map(|&tri| {
            let [a, b, c] = tri.map(|i| mesh.coords[i]);
            (b - a).perp_dot(c - a)
        })
        .sum::<f64>() < 0.;
    let mut eqs = Vec::with_capacity(mesh.tris.len());
    let n = mesh.points.len();
    let mut rhs = vec![DVec2::ZERO; n];
    for (k, &ids) in mesh.tris.iter().enumerate() {
        let (ids, gradients) = conformal_gradients(
            ids, &mesh.points, flat.map(|angles| &angles[k * 3..k * 3 + 3]), flip,
        );
        let points = ids.map(|i| if fixed[i] { ConformalTriangle::FIXED } else { i as u32 });
        if points.contains(&ConformalTriangle::FIXED) {
            let mut b = DVec2::ZERO;
            for (j, &i) in ids.iter().enumerate() {
                if fixed[i] {
                    b -= complex_mul(gradients[j], mesh.coords[i]);
                }
            }
            for (j, &i) in ids.iter().enumerate() {
                if !fixed[i] {
                    let a = gradients[j];
                    rhs[i] += complex_mul(DVec2::new(a.x, -a.y), b);
                }
            }
        }
        eqs.push(ConformalTriangle { points, gradients });
    }
    let mut solution = vec![DVec2::ZERO; n];
    let direct = if let Some(cache) = cache {
        if cache.as_ref().is_none_or(|(winding, _)| *winding != flip) {
            *cache = cholesky::factorize(&mesh.points, &eqs).map(|factor| (flip, factor));
        }
        cache.as_ref().is_some_and(|(_, factor)| factor.solve(&rhs, &mut solution))
    } else {
        cholesky::factorize(&mesh.points, &eqs)
            .is_some_and(|factor| factor.solve(&rhs, &mut solution))
    };
    if !direct {
        let mut diag = vec![1e-24f64; n * 2];
        let mut pins = Vec::new();
        for (k, eq) in eqs.iter().enumerate() {
            if eq.points.contains(&ConformalTriangle::FIXED) {
                pins.push(k);
            }
            for (i, &p) in eq.points.iter().enumerate() {
                if p != ConformalTriangle::FIXED {
                    let p = p as usize * 2;
                    let d = eq.gradients[i].length_squared();
                    diag[p] += d;
                    diag[p + 1] += d;
                }
            }
        }
        let rhs: Vec<_> = rhs.into_iter().flat_map(|v| v.to_array()).collect();
        let mut x = vec![0.; n * 2];
        if !pcg(&rhs, &diag, &mut x, |x, q| conformal_product(&eqs, &pins, x, q))
            || !x.iter().all(|x| x.is_finite())
        {
            return false;
        }
        for (out, &xy) in solution.iter_mut().zip(x.as_chunks::<2>().0) {
            *out = DVec2::from_array(xy);
        }
    }
    for (i, coords) in solution.into_iter().enumerate() {
        if !fixed[i] {
            mesh.coords[i] = coords;
        }
    }
    if n_real <= 1 {
        let mut transform = if single.is_some() {
            let points: Vec<_> = mesh.coords.iter().map(|p| p.as_vec2()).collect();
            let [sin, cos] = super::pack::blenlib::aabb_fit_sincos(&points).to_array().map(f64::from);
            glam::DMat2::from_cols(DVec2::new(cos, sin), DVec2::new(-sin, cos))
        } else {
            for p in &mut mesh.coords { *p = p.as_vec2().as_dvec2(); }
            let angle = minimum_area_rotation(boundary_coords(&mesh));
            glam::DMat2::from_angle(angle)
        };
        let offset = if let Some((anchor, old_area)) = single {
            let new_area = chart_area(&mesh.coords);
            if old_area > 0. && new_area > 0. {
                transform *= (old_area / new_area).sqrt();
            }
            anchor - transform * mesh.coords[first_pin]
        } else {
            DVec2::ZERO
        };
        for p in &mut mesh.coords {
            *p = transform * *p + offset;
        }
        if let Some((anchor, _)) = single {
            mesh.coords[first_pin] = anchor;
        }
    }
    true
}

fn boundary_coords(mesh: &ChartMesh) -> impl Iterator<Item = DVec2> + '_ {
    mesh.coords.iter().zip(&mesh.boundary).filter_map(|(&p, &b)| b.then_some(p))
}

/// Blender's unwrap orientation uses clockwise, single-precision rotating
/// calipers. The first visited rectangle wins when the areas are equal.
fn minimum_area_rotation(points: impl Iterator<Item = DVec2>) -> f64 {
    use glam::Vec2;
    use std::f32::consts::{FRAC_PI_2, FRAC_PI_4, PI};

    let mut points: Vec<_> = points.map(|p| p.as_vec2()).collect();
    points.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() < 2 {
        return 0.;
    }
    let mut hull = Vec::<Vec2>::with_capacity(points.len());
    let mut half = |reverse| {
        let begin = hull.len();
        for i in 0..points.len() {
            let p = points[if reverse { points.len() - 1 - i } else { i }];
            while hull.len() >= begin + 2 {
                let n = hull.len();
                if (hull[n - 1] - hull[n - 2]).perp_dot(p - hull[n - 2]) < 0. {
                    break;
                }
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
        hull.len()
    };
    let right = half(false);
    half(true);
    let n = hull.len();
    let next = |i| (i + 1) % n;
    let angle = |u: Vec2, v: Vec2| {
        let (u, v) = (u.normalize_or_zero(), v.normalize_or_zero());
        if u.dot(v) >= 0. {
            2. * (u.distance(v) * 0.5).min(1.).asin()
        } else {
            PI - 2. * (u.distance(-v) * 0.5).min(1.).asin()
        }
    };
    let mut top = 0;
    let mut bottom = 0;
    let turns: Vec<_> = (0..n).map(|i| {
        if hull[i].y > hull[top].y { top = i; }
        if hull[i].y < hull[bottom].y { bottom = i; }
        PI - angle(hull[(i + n - 1) % n] - hull[i], hull[next(i)] - hull[i])
    }).collect();
    let mut support = [0, top, right, bottom];
    let axes = [Vec2::Y, Vec2::X, Vec2::NEG_Y, Vec2::NEG_X];
    let mut advance = std::array::from_fn::<_, 4, _>(|j| {
        let i = support[j];
        let p = hull[i];
        angle(hull[next(i)] - p, (p + axes[j]) - p)
    });
    let (mut rotated, mut best_area, mut best_angle) = (0., 1e10, 0.);
    for _ in 0..4 * n {
        if rotated > FRAC_PI_2 { break; }
        let mut i = 0;
        for j in 1..4 {
            if advance[j] < advance[i] { i = j; }
        }
        let step = advance[i];
        rotated += step;
        let end = next(support[i]);
        for a in &mut advance { *a -= step; }
        advance[i] = turns[end];
        let [p, q, r, s] = std::array::from_fn(|j| hull[support[(i + j) % 4]]);
        let edge = hull[end] - p;
        let len = edge.length();
        if len > 0. {
            let dir = edge * len.recip();
            let ortho = -dir.perp();
            let div = ortho.perp_dot(dir);
            let corner = |a: Vec2, b: Vec2| a + ortho * ((b - a).perp_dot(dir) / div);
            let mid = corner(p, s);
            let area = corner(p, q).distance(mid) * mid.distance(corner(r, s));
            if area < best_area {
                best_area = area;
                best_angle = rotated;
            }
        }
        support[i] = end;
    }
    f64::from(if best_angle > FRAC_PI_4 { best_angle - FRAC_PI_2 } else { best_angle })
}

/// Unwrap selected faces. Failed/closed charts are not modified. Unpinned charts
/// are normalized to a shared texel density before the caller packs them.
pub fn unwrap(
    t: &Topology<'_>,
    uv: &mut [DVec2],
    pin: &[bool],
    method: UnwrapMethod,
    fill_holes: bool,
) -> (Vec<Chart>, usize, usize) {
    unwrap_with_options(t,uv,pin,method,UnwrapOptions {
        fill_holes,original_bounds:false,preserve_pins:false,selected:&[],iterations:10,no_flip:false,weights:&[],weight_factor:0.,
    })
}

struct LiveChart {
    mesh: ChartMesh,
    controls: Vec<(usize,usize)>,
    output: Vec<(usize,usize)>,
    flat: Option<Vec<f64>>,
    weights: Vec<f32>,
    factor: Option<(bool, cholesky::Factor)>,
    solved: bool,
}

pub struct LiveUnwrap {
    charts: Vec<LiveChart>,
    slim: bool,
    influence: f64,
}

impl LiveUnwrap {
    pub fn new(t:&Topology<'_>,uv:&[DVec2],pin:&[bool],method:UnwrapMethod,options:UnwrapOptions<'_>)->Self {
        let slim=matches!(method,UnwrapMethod::MinimumStretch);
        let mut selected_vertices = vec![false; t.positions.len()];
        for (l, &selected) in options.selected.iter().enumerate() {
            if selected {
                selected_vertices[t.vert(l)] = true;
            }
        }
        let seeds: Vec<_> = pin.iter().enumerate().filter_map(|(l, &pinned)| {
            (pinned && selected_vertices[t.vert(l)]).then_some(l)
        }).collect();
        let face_order = (slim && !seeds.is_empty()).then(|| ParamFaceOrder::new(t));
        let mut slots=vec![0;t.selected.len()];
        let charts=t.unwrap_charts_near(&[], &seeds, uv, pin).into_iter().filter_map(|chart|{
            index_chart(t, &chart, &mut slots);
            let mesh=ChartMesh::new(t,&chart,&slots,uv,pin,false,options.fill_holes,face_order.as_ref())?;
            let mut selected=vec![false;mesh.coords.len()];
            for (l,&node) in t.corners(&chart).zip(&mesh.nodes) {selected[node]|=options.selected[l];}
            let corners=||t.corners(&chart).zip(mesh.nodes.iter().copied());
            if selected.iter().all(|&s|s)
                || !corners().any(|(l, node)| pin[l] && selected[node])
            {
                return None;
            }
            let mut controls: Vec<_> = corners().filter(|&(l,_)|pin[l]).collect();
            controls.sort_unstable_by_key(|&(l, node)| (node, l));
            let output = corners().collect();
            let flat=matches!(method,UnwrapMethod::AngleBased).then(||flatten_angles(&mesh)).flatten();
            let mut weights=Vec::new();
            if slim && !options.weights.is_empty() && options.weight_factor>0. {
                weights.resize(mesh.coords.len(),0.);
                for (l,node) in corners() {weights[node]=options.weights[t.vert(l)];}
            }
            Some(LiveChart{mesh,controls,output,flat,weights,factor:None,solved:false})
        }).collect();
        Self{charts,slim,influence:options.weight_factor}
    }

    pub fn is_empty(&self) -> bool {
        self.charts.is_empty()
    }

    pub fn solve(&mut self,uv:&mut [DVec2]) {
        let slim = self.slim;
        let influence = self.influence;
        let solve = |chart: &mut LiveChart| {
            for controls in chart.controls.chunk_by(|a, b| a.1 == b.1) {
                let sum = controls.iter().map(|&(l, _)| uv[l]).sum::<DVec2>();
                chart.mesh.coords[controls[0].1] = sum / controls.len() as f64;
            }
            chart.solved = if slim {
                // Blender runs one iteration on the current UVs and disables no-flip in live mode.
                slim::solve(&mut chart.mesh,1,false,&chart.weights,influence,true).is_some()
            } else {
                conformal(&mut chart.mesh,chart.flat.as_deref(),Some(&mut chart.factor))
            };
        };
        if self.charts.len() > 4 {
            self.charts.par_iter_mut().for_each(solve);
        } else {
            self.charts.iter_mut().for_each(solve);
        }
        for chart in &self.charts {
            if chart.solved {
                for &(l, node) in &chart.output { uv[l] = chart.mesh.coords[node]; }
            }
        }
    }
}

pub fn unwrap_with_options(
    t:&Topology<'_>,uv:&mut [DVec2],pin:&[bool],method:UnwrapMethod,options:UnwrapOptions<'_>,
) -> (Vec<Chart>,usize,usize) {
    let charts = t.groups(None, Some((uv, pin)));
    unwrap_charts_with_options(t, uv, pin, method, options, charts)
}

struct SolvedChart {
    coords: Vec<DVec2>,
    nodes: Vec<usize>,
    replace_pins: bool,
    average: Option<ChartAverage>,
}

struct ChartAverage {
    // Blender accumulates each chart in its reversed face list and accumulates
    // chart totals in the order in which the face hash discovered the charts.
    first: u32,
    area: f32,
    uv: f32,
    min: glam::Vec2,
    max: glam::Vec2,
}

impl ChartAverage {
    fn from_mesh(mesh: &ChartMesh) -> Option<Self> {
        let mut order: Vec<_> = (0..mesh.tris.len()).collect();
        order.sort_unstable_by_key(|&i| std::cmp::Reverse((mesh.parametric_order.get(i).copied().unwrap_or(u32::MAX), i)));
        let (mut area, mut uv) = (0., 0.);
        for i in order {
            let tri = mesh.tris[i];
            let [a, b, c] = tri.map(|i| mesh.points[i].as_vec3());
            let [p, q, r] = tri.map(|i| mesh.coords[i].as_vec2());
            // Blender's f32 cross_tri_v3 uses edges meeting at b.
            area += (a-b).cross(b-c).length()*0.5;
            uv += ((q-p).perp_dot(r-p)*0.5).abs();
        }
        if area == 0. || uv == 0. { return None; }
        let mut min = glam::Vec2::splat(f32::INFINITY);
        let mut max = glam::Vec2::splat(f32::NEG_INFINITY);
        for &p in &mesh.coords {
            let p = p.as_vec2();
            min = min.min(p);
            max = max.max(p);
        }
        Some(Self { first: mesh.parametric_order.iter().copied().min().unwrap_or(0), area, uv, min, max })
    }

    fn apply(&self, factor: f32, uv: &mut [DVec2], corners: impl Iterator<Item = usize>) {
        let scale = ((self.area / self.uv) / factor).sqrt();
        if scale == 1. { return; }
        let translate = (self.min + self.max)*0.5 - (self.min*scale + self.max*scale)*0.5;
        for i in corners {
            uv[i]=(uv[i].as_vec2()*scale + translate).as_dvec2();
        }
    }
}

fn solve_chart(
    t: &Topology<'_>, chart: &[usize], slots: &[u32], uv: &[DVec2], pin: &[bool],
    method: UnwrapMethod, options: &UnwrapOptions<'_>, face_order: Option<&ParamFaceOrder>,
) -> (Option<SolvedChart>, bool) {
    let Some(mut mesh) = ChartMesh::new(t, chart, slots, uv, pin, false, options.fill_holes, face_order) else {
        return (None, false);
    };
    let anchored = t.corners(chart).any(|l| pin[l]);
    let original = (options.original_bounds && !(options.preserve_pins && anchored)).then(|| {
        let angle = minimum_area_rotation(boundary_coords(&mesh));
        super::Box2::of(mesh.coords.iter().copied()).map(|bounds| (bounds, angle))
    }).flatten();
    let mut fallback = false;
    let solved = if matches!(method, UnwrapMethod::MinimumStretch) {
        let mut weights = Vec::new();
        if !options.weights.is_empty() && options.weight_factor > 0. {
            weights.resize(mesh.coords.len(), 0.);
            for (l, &node) in t.corners(chart).zip(&mesh.nodes) {
                weights[node] = options.weights[t.vert(l)];
            }
        }
        slim::solve(&mut mesh, options.iterations, options.no_flip, &weights, options.weight_factor, false).is_some()
    } else {
        let flat = if matches!(method, UnwrapMethod::AngleBased) {
            let flat = flatten_angles(&mesh);
            fallback = flat.is_none();
            flat
        } else { None };
        conformal(&mut mesh, flat.as_deref(), None)
    };
    if !solved { return (None, fallback); }
    let mut replace_pins = false;
    if let Some((old, angle)) = original {
        replace_pins = if options.selected.is_empty() { true } else {
            let mut selected = vec![false; mesh.coords.len()];
            for (l, &i) in t.corners(chart).zip(&mesh.nodes) { selected[i] |= options.selected[l]; }
            selected.into_iter().all(|b| b)
        };
        if replace_pins {
            let new_angle = minimum_area_rotation(boundary_coords(&mesh));
            let rotation = glam::DMat2::from_angle(angle - new_angle);
            for p in &mut mesh.coords { *p = rotation * *p; }
            if let Some(new) = super::Box2::of(mesh.coords.iter().copied()) {
                let target = (old.min + old.max) * 0.5;
                let center = (new.min + new.max) * 0.5;
                let size = new.size().max_element();
                if size > 0. {
                    let scale = old.size().max_element() / size;
                    for p in &mut mesh.coords { *p = target + (*p - center) * scale; }
                }
            }
        }
    }
    let average = if original.is_none() && !anchored {
        // LSCM aligns the minimum-area rectangle before handing the charts to
        // the packer. Skipping this changes equivalent cardinal pack choices.
        if !matches!(method, UnwrapMethod::MinimumStretch) {
            let angle = minimum_area_rotation(boundary_coords(&mesh)) as f32;
            let (sine, cosine) = angle.sin_cos();
            for p in &mut mesh.coords {
                let p32 = p.as_vec2();
                *p = glam::Vec2::new(cosine*p32.x - sine*p32.y, sine*p32.x + cosine*p32.y).as_dvec2();
            }
        }
        if matches!(method, UnwrapMethod::MinimumStretch) {
            for uv in &mut mesh.coords { *uv = uv.as_vec2().as_dvec2(); }
        }
        ChartAverage::from_mesh(&mesh)
    } else { None };
    (Some(SolvedChart { coords: mesh.coords, nodes: mesh.nodes, replace_pins, average }), fallback)
}

pub fn unwrap_charts_with_options(
    t: &Topology<'_>, uv: &mut [DVec2], pin: &[bool], method: UnwrapMethod,
    options: UnwrapOptions<'_>, charts: Vec<Chart>,
) -> (Vec<Chart>, usize, usize) {
    let mut slots = vec![0; t.selected.len()];
    for chart in &charts {
        index_chart(t, chart, &mut slots);
    }
    let face_order = ParamFaceOrder::new(t);
    let mut pack = Vec::new();
    let mut averages = Vec::new();
    let (mut failed, mut angle_fallback) = (0, 0);
    let mut charts = charts.into_iter();
    while charts.len() != 0 {
        let batch: Vec<_> = charts.by_ref().take(32).collect();
        let solve = |chart: &Chart| solve_chart(t, chart, &slots, uv, pin, method, &options, Some(&face_order));
        // Only this batch retains results; disjoint charts read the same input
        // and are always written back in chart order.
        let results: Vec<_> = if batch.len() > 1 && batch.iter().map(Vec::len).sum::<usize>() >= 2048 {
            batch.par_iter().map(solve).collect()
        } else {
            batch.iter().map(solve).collect()
        };
        for (chart, (solution, fallback)) in batch.into_iter().zip(results) {
            angle_fallback += usize::from(fallback);
            let Some(solution) = solution else { failed += 1; continue; };
            for (l, i) in t.corners(&chart).zip(solution.nodes) {
                if !pin[l] || solution.replace_pins { uv[l] = solution.coords[i]; }
            }
            if let Some(average) = solution.average {
                pack.push(chart);
                averages.push(average);
            }
        }
    }
    if averages.len() > 1 {
        let mut order: Vec<_> = (0..averages.len()).collect();
        order.sort_unstable_by_key(|&i| averages[i].first);
        let (area, mapped) = order.into_iter().fold((0.,0.), |(a,b), i| (a+averages[i].area,b+averages[i].uv));
        let factor = area / mapped;
        for (chart, average) in pack.iter().zip(&averages) { average.apply(factor, uv, t.corners(chart)); }
    }
    (pack, failed, angle_fallback)
}

