use super::{Chart, Topology, Union};
use glam::{DVec2, DVec3};
use std::collections::BTreeMap;
use std::f64::consts::{PI, TAU};
use wide::{f64x2, f64x4};

#[derive(Clone, Copy)]
pub enum UnwrapMethod {
    Conformal,
    AngleBased,
}

struct ChartMesh {
    points: Vec<DVec3>,
    coords: Vec<DVec2>,
    pinned: Vec<bool>,
    nodes: Vec<usize>,
    boundary: Vec<bool>,
    tris: Vec<[usize; 3]>,
}

impl ChartMesh {
    fn new(
        t: &Topology<'_>,
        chart: &[usize],
        slots: &mut [usize],
        uv: &[DVec2],
        pin: &[bool],
        from_uv: bool,
        fill_holes: bool,
    ) -> Option<Self> {
        let corners: Vec<_> = t.corners(chart).collect();
        for (idx, &l) in corners.iter().enumerate() {
            slots[l] = idx;
        }
        let mut union = Union::new(corners.len());
        let mut cut = vec![false; corners.len()];
        for (idx, &l) in corners.iter().enumerate() {
            if !t.joined(l, from_uv.then_some(uv), Some((uv, pin)), None) {
                cut[idx] = true;
                continue;
            }
            for (a, b) in t.pair(l).unwrap() {
                union.join(slots[a], slots[b]);
            }
        }
        let mut root_node = vec![usize::MAX; corners.len()];
        let mut points = Vec::new();
        let mut coords = Vec::new();
        let mut pinned = Vec::new();
        let mut nodes = Vec::with_capacity(corners.len());
        for (idx, &l) in corners.iter().enumerate() {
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
        for (idx, &l) in corners.iter().enumerate() {
            if cut[idx] {
                let (a, b) = (nodes[idx], nodes[slots[t.loops[l].next]]);
                boundary[a] = true;
                boundary[b] = true;
                boundary_edges.push((a, b));
            }
        }
        let mut tris = Vec::new();
        let mut polygon = Vec::new();
        let mut used = vec![false; points.len()];
        for &f in chart {
            t.triangles(f, &mut polygon);
            for &tri in &polygon {
                let ids = tri.map(|l| nodes[slots[l]]);
                if metric(ids.map(|i| points[i])).is_some() {
                    for i in ids {
                        used[i] = true;
                    }
                    tris.push(ids);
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
        })
    }

    fn write(&self, t: &Topology<'_>, chart: &[usize], uv: &mut [DVec2], pin: &[bool]) {
        for (l, &i) in t.corners(chart).zip(&self.nodes) {
            if !pin[l] {
                uv[l] = self.coords[i];
            }
        }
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
            if metric(tri.map(|j| points[j])).is_some() {
                tris.push(tri);
            }
        }
        for v in ring {
            boundary[v] = false;
        }
    }
}

// Local triangle coordinates: (0,0), (length,0), (x,y).
fn metric([a, b, c]: [DVec3; 3]) -> Option<[f64; 3]> {
    let (ab, ac) = (b - a, c - a);
    let len = ab.length();
    if len == 0. {
        return None;
    }
    let (x, y) = (ab.dot(ac) / len, ab.cross(ac).length() / len);
    (y > 1e-12 * len.max(ac.length())).then_some([len, x, y])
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
    let n = mesh.tris.len();
    let mut rows = vec![Vec::new(); n + 2 * rings.len()];
    for (i, row) in rows[..n].iter_mut().enumerate() {
        row.extend((0..3).map(|k| (3 * i + k, 1.)));
    }
    for (j, ring) in rings.iter().enumerate() {
        rows[n + 2 * j].extend(ring.iter().map(|&i| (i, 1.)));
    }
    let mut rhs = vec![0.; rows.len()];
    let mut diag = rhs.clone();
    let mut delta = vec![0.; a.len()];
    let mut multipliers = rhs.clone();
    for _ in 0..18 {
        for (i, t) in a.chunks_exact(3).enumerate() {
            rhs[i] = PI - t.iter().sum::<f64>();
        }
        for (j, ring) in rings.iter().enumerate() {
            let k = n + 2 * j;
            rhs[k] = TAU - ring.iter().map(|&i| a[i]).sum::<f64>();
            let wheel = &mut rows[k + 1];
            wheel.clear();
            let mut sum = 0.;
            for &i in *ring {
                let t = i / 3 * 3;
                let (b, c) = (t + (i + 1) % 3, t + (i + 2) % 3);
                sum += a[b].sin().ln() - a[c].sin().ln();
                wheel.push((b, 1. / a[b].tan()));
                wheel.push((c, -1. / a[c].tan()));
            }
            rhs[k + 1] = -sum;
        }
        if rhs.iter().all(|r| r.abs() < 2e-7) {
            return Some(a);
        }
        for (i, row) in rows.iter().enumerate() {
            rhs[i] -= row
                .iter()
                .map(|&(j, d)| d * (target[j] - a[j]))
                .sum::<f64>();
            diag[i] = row.iter().map(|&(j, d)| d * d * weights[j]).sum::<f64>() + 1e-12;
        }
        multipliers.fill(0.);
        if !pcg(&rhs, &diag, &mut multipliers, |x, q| {
            delta.fill(0.);
            for (row, &x) in rows.iter().zip(x) {
                for &(i, d) in row {
                    delta[i] += d * x * weights[i];
                }
            }
            for (j, row) in rows.iter().enumerate() {
                q[j] = 1e-12 * x[j] + row.iter().map(|&(i, d)| d * delta[i]).sum::<f64>();
            }
        }) {
            return None;
        }
        for i in 0..delta.len() {
            delta[i] = target[i] - a[i];
        }
        for (row, m) in rows.iter().zip(&multipliers) {
            for &(i, d) in row {
                delta[i] += d * m * weights[i];
            }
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
/// three-block stride. Never form the normal matrix: expanding it and summing
/// duplicate coefficients would change the order of the products and sums.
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

fn conformal(mesh: &mut ChartMesh, flat: Option<&[f64]>) -> bool {
    // Keep all user pins. Only add gauge constraints if the user did not fix rotation/scale.
    let mut fixed = mesh.pinned.clone();
    let boundary: Vec<_> = mesh
        .boundary
        .iter()
        .enumerate()
        .filter_map(|(i, &b)| b.then_some(i))
        .collect();
    if boundary.len() < 2 || mesh.tris.is_empty() {
        return false;
    }
    let mut used = vec![false; mesh.points.len()];
    for tri in &mesh.tris {
        for &i in tri {
            used[i] = true;
        }
    }
    let real: Vec<_> = fixed
        .iter()
        .zip(used)
        .enumerate()
        .filter_map(|(i, (&p, used))| (p && used).then_some(i))
        .collect();
    let farthest = |i: usize| {
        boundary
            .iter()
            .copied()
            .filter(|&j| !fixed[j])
            .max_by(|&a, &b| {
                mesh.points[i]
                    .distance_squared(mesh.points[a])
                    .total_cmp(&mesh.points[i].distance_squared(mesh.points[b]))
            })
    };
    if real.len() < 2 {
        let a = real.first().copied().or_else(|| farthest(boundary[0]));
        let Some(a) = a else {
            return false;
        };
        let Some(b) = farthest(a).filter(|&b| b != a) else {
            return false;
        };
        let length = mesh.points[a].distance(mesh.points[b]);
        if length == 0. {
            return false;
        }
        if real.is_empty() {
            mesh.coords[a] = DVec2::ZERO;
        }
        mesh.coords[b] = mesh.coords[a] + DVec2::X * length;
        fixed[a] = true;
        fixed[b] = true;
    }
    let mut eqs = Vec::with_capacity(mesh.tris.len());
    let mut pins = Vec::new();
    let mut x = vec![0.; mesh.points.len() * 2];
    let mut diag = x.clone();
    let mut rhs = x.clone();
    for (k, &ids) in mesh.tris.iter().enumerate() {
        let [mut len, mut xx, mut y] = metric(ids.map(|i| mesh.points[i])).unwrap();
        if let Some(flat) = flat {
            let [a, _, c] = [flat[k * 3], flat[k * 3 + 1], flat[k * 3 + 2]];
            let other = (PI - a - c).sin() / c.sin();
            len = 1.;
            xx = a.cos() * other;
            y = a.sin() * other;
        }
        // Barycentric gradients multiplied by sqrt(2 * area).
        let w = (len * y).sqrt().recip();
        let gx = [-y * w, y * w, 0.];
        let gy = [(xx - len) * w, -xx * w, len * w];
        let eq = ConformalTriangle {
            points: ids.map(|i| if fixed[i] { ConformalTriangle::FIXED } else { i as u32 }),
            gradients: std::array::from_fn(|j| DVec2::new(gx[j], gy[j])),
        };
        let mut b = [0.; 2];
        for (j, i) in ids.into_iter().enumerate() {
            for (k, (ax, ay)) in [(gx[j], gy[j]), (-gy[j], gx[j])].into_iter().enumerate() {
                if fixed[i] {
                    b[0] -= ax * mesh.coords[i][k];
                    b[1] -= ay * mesh.coords[i][k];
                } else {
                    diag[2 * i + k] += ax * ax + ay * ay;
                }
            }
        }
        for (j, &index) in eq.points.iter().enumerate() {
            let (u, v) = if index == ConformalTriangle::FIXED {
                (0, 0)
            } else {
                let i = index as usize * 2;
                (i, i + 1)
            };
            let (a0, a1) = eq.columns(j);
            rhs[u] += b[0] * a0.x + b[1] * a0.y;
            rhs[v] += b[0] * a1.x + b[1] * a1.y;
        }
        if eq.points.contains(&ConformalTriangle::FIXED) {
            pins.push(eqs.len());
        }
        eqs.push(eq);
    }
    for d in &mut diag {
        *d = d.max(1e-24);
    }
    if !pcg(&rhs, &diag, &mut x, |x, q| conformal_product(&eqs, &pins, x, q))
        || !x.iter().all(|x| x.is_finite())
    {
        return false;
    }
    for (i, xy) in x.chunks_exact(2).enumerate() {
        if !fixed[i] {
            mesh.coords[i] = DVec2::new(xy[0], xy[1]);
        }
    }
    true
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
    let charts = t.groups(None, Some((uv, pin)), None);
    let mut slots = vec![0; uv.len()];
    let mut pack = Vec::new();
    let (mut failed, mut angle_fallback) = (0, 0);
    for chart in charts {
        let Some(mut mesh) = ChartMesh::new(t, &chart, &mut slots, uv, pin, false, fill_holes)
        else {
            failed += 1;
            continue;
        };
        let flat = match method {
            UnwrapMethod::Conformal => None,
            UnwrapMethod::AngleBased => {
                let flat = flatten_angles(&mesh);
                angle_fallback += usize::from(flat.is_none());
                flat
            }
        };
        if !conformal(&mut mesh, flat.as_deref()) {
            failed += 1;
            continue;
        }
        mesh.write(t, &chart, uv, pin);
        if !t.corners(&chart).any(|l| pin[l]) {
            let (a, b) = t.areas(&chart, uv);
            if a > 0. && b > 0. {
                let scale = (a / b).sqrt();
                for l in t.corners(&chart) {
                    uv[l] *= scale;
                }
                pack.push(chart);
            }
        }
    }
    (pack, failed, angle_fallback)
}

struct StretchTriangle {
    ids: [usize; 3],
    gx: [f64; 3],
    gy: [f64; 3],
    area: f64,
    sign: f64,
}

fn energy(tris: &[StretchTriangle], uv: &[DVec2], mut grad: Option<&mut [DVec2]>) -> f64 {
    let mut e = 0.;
    for t in tris {
        let [a, b, c] = t.ids.map(|i| uv[i]);
        let x = (b - a) * t.gx[1] + (c - a) * t.gx[2];
        let y = (b - a) * t.gy[1] + (c - a) * t.gy[2];
        let det = x.perp_dot(y);
        if det * t.sign <= 1e-12 {
            return f64::INFINITY;
        }
        let d = det.recip();
        let n = x.length_squared() + y.length_squared();
        // Scale-normalized symmetric Dirichlet discourages compression as well as extension.
        e += t.area * n * (1. + d * d);
        if let Some(g) = grad.as_deref_mut() {
            let f = 2. * (1. + d * d);
            let k = 2. * n * d * d * d;
            let dx = f * x + k * y.perp();
            let dy = f * y - k * x.perp();
            for j in 0..3 {
                g[t.ids[j]] += t.area * (t.gx[j] * dx + t.gy[j] * dy);
            }
        }
    }
    e
}

/// Relax UV interior vertices, preserving island boundaries and all pins. Returns
/// the number of charts with conflicting pins or a degenerate initial map.
pub fn minimize_stretch(
    t: &Topology<'_>,
    uv: &mut [DVec2],
    pin: &[bool],
    iterations: usize,
    blend: f64,
    fill_holes: bool,
) -> usize {
    let mut failed = 0;
    let mut slots = vec![0; uv.len()];
    for chart in t.charts(uv) {
        let Some(mut mesh) = ChartMesh::new(t, &chart, &mut slots, uv, pin, true, fill_holes)
        else {
            failed += 1;
            continue;
        };
        let (a, b) = t.areas(&chart, uv);
        if a == 0. || b == 0. {
            failed += 1;
            continue;
        }
        if (0..mesh.coords.len()).all(|i| mesh.boundary[i] || mesh.pinned[i]) {
            continue;
        }
        let scale = (a / b).sqrt();
        let origin = mesh.coords[0];
        let mut x: Vec<_> = mesh.coords.iter().map(|p| (p - origin) * scale).collect();
        let mut adj = vec![0.; x.len()];
        let mut tris = Vec::new();
        for &ids in &mesh.tris {
            let [l, u, v] = metric(ids.map(|i| mesh.points[i])).unwrap();
            let gx = [-1. / l, 1. / l, 0.];
            let gy = [(u / l - 1.) / v, -u / (l * v), 1. / v];
            let [a, b, c] = ids.map(|i| x[i]);
            let sign = (b - a).perp_dot(c - a).signum();
            let area = l * v * 0.5;
            for j in 0..3 {
                adj[ids[j]] += area * (gx[j] * gx[j] + gy[j] * gy[j]);
            }
            tris.push(StretchTriangle {
                ids,
                gx,
                gy,
                area,
                sign,
            });
        }
        let mut g = vec![DVec2::ZERO; x.len()];
        let mut candidate = x.clone();
        for i in 0..iterations {
            g.fill(DVec2::ZERO);
            let e = energy(&tris, &x, Some(&mut g));
            if !e.is_finite() {
                failed += usize::from(i == 0);
                break;
            }
            let mut step = 0.5;
            let mut improved = false;
            for _ in 0..24 {
                for j in 0..x.len() {
                    candidate[j] = if mesh.boundary[j] || mesh.pinned[j] || adj[j] == 0. {
                        x[j]
                    } else {
                        x[j] - g[j] * (step / adj[j])
                    };
                }
                if energy(&tris, &candidate, None) < e * (1. - 1e-12) {
                    improved = true;
                    std::mem::swap(&mut x, &mut candidate);
                    break;
                }
                step *= 0.5;
            }
            if !improved {
                break;
            }
        }
        for (i, p) in x.into_iter().enumerate() {
            if !mesh.boundary[i] && !mesh.pinned[i] {
                mesh.coords[i] = (p / scale + origin).lerp(mesh.coords[i], blend);
            }
        }
        mesh.write(t, &chart, uv, pin);
    }
    failed
}
