//! `MOD_laplaciansmooth.cc`: one implicit cotangent-Laplacian solve per
//! iteration, with scale-dependent umbrella weights along boundaries.
use super::{Blend, Mesh, stack_geometry};
use ba_blend::Value;

const X: i64 = 1 << 1;
const Y: i64 = 1 << 2;
const Z: i64 = 1 << 3;
const PRESERVE_VOLUME: i64 = 1 << 4;
const NORMALIZED: i64 = 1 << 5;
const INVERT: i64 = 1 << 6;
const MIN_AREA: f32 = 0.00001;

pub(super) fn apply(raw: Value<'_>, file: &Blend<'_>, mesh: &Mesh) -> Option<Mesh> {
    if raw.ty() != "LaplacianSmoothModifierData" {
        return None;
    }
    let flag = raw.int("flag");
    let lambda = raw.float("lambda");
    let lambda_border = raw.float("lambda_border");
    let repeat = raw.int("repeat");
    let mut output = mesh.clone();
    if flag & (X | Y | Z) == 0 || repeat <= 0 || mesh.positions.is_empty() {
        return Some(output);
    }
    stack_geometry::edges(&mut output).ok()?;
    let group_name = raw.string("defgrp_name");
    let group = if group_name.is_empty() {
        None
    } else {
        output.vertex_groups.iter().position(|g| g == group_name).map(|g| g as u32)
    };
    let group = group.filter(|_| super::modifiers::has_deform_weights(file, mesh).unwrap_or(false));
    let weights: Vec<f32> = (0..output.positions.len())
        .map(|v| {
            let Some(group) = group else { return 1.0 };
            let w = output
                .weights
                .get(v)
                .and_then(|row| row.iter().find(|w| w.0 == group))
                .map_or(0.0, |w| w.1);
            if flag & INVERT != 0 { 1.0 - w } else { w }
        })
        .collect();
    let settings = Settings { flag, lambda, lambda_border };
    let mut system = System::new(&output, &settings, &weights)?;
    let mut positions = std::mem::take(&mut output.positions);
    let centroid = {
        let mut sum = [0.0f32; 3];
        for p in &positions {
            for k in 0..3 {
                sum[k] += p[k];
            }
        }
        let scale = 1.0 / positions.len() as f32;
        sum.map(|v| v * scale)
    };
    let mut solution = vec![[0.0f64; 3]; positions.len()];
    for _ in 0..repeat {
        if system.solve(&positions, &mut solution) {
            validate(&output, &system, &settings, centroid, &mut positions, &solution);
        }
    }
    output.positions = positions;
    output.normals.clear();
    Some(output)
}

struct Settings {
    flag: i64,
    lambda: f32,
    lambda_border: f32,
}

/// The sparse matrix in compressed rows, the diagonal kept apart.
struct System {
    offsets: Vec<usize>,
    columns: Vec<u32>,
    values: Vec<f64>,
    diagonal: Vec<f64>,
    interior: Vec<bool>,
    zero: Vec<bool>,
}

impl System {
    fn new(mesh: &Mesh, settings: &Settings, paint: &[f32]) -> Option<Self> {
        let n = mesh.positions.len();
        let positions = &mesh.positions;
        let corners = mesh.corner_verts.len();
        let mut edge_count = vec![0i16; n];
        let mut face_count = vec![0i16; n];
        let mut zero = vec![false; n];
        let mut ring_areas = vec![0.0f32; n];
        let mut lengths = vec![0.0f32; n];
        let mut vertex_weights = vec![0.0f32; n];
        let mut corner_weights = vec![[0.0f32; 3]; corners];
        let mut edge_weights = Vec::with_capacity(mesh.edges.len());
        for &[a, b] in &mesh.edges {
            let (a, b) = (usize::try_from(a).ok()?, usize::try_from(b).ok()?);
            edge_count[a] = edge_count[a].wrapping_add(1);
            edge_count[b] = edge_count[b].wrapping_add(1);
            let mut w = glam::Vec3::from(positions[a]).distance(positions[b].into());
            if w < MIN_AREA {
                zero[a] = true;
                zero[b] = true;
            } else {
                w = 1.0 / w;
            }
            edge_weights.push(w);
        }
        let vert = |c: usize| mesh.corner_verts[c] as usize;
        for face in mesh.face_offsets.windows(2) {
            let (start, end) = (face[0] as usize, face[1] as usize);
            if end < start + 2 || end > corners {
                return None;
            }
            let (mut prev, mut curr) = (end - 2, end - 1);
            for next in start..end {
                let [v_prev, v_curr, v_next] = [prev, curr, next].map(|c| glam::Vec3::from(positions[vert(c)]));
                face_count[vert(curr)] = face_count[vert(curr)].wrapping_add(1);
                let area = (v_curr - v_prev).cross(v_next - v_prev).length() * 0.5;
                if area < MIN_AREA {
                    zero[vert(curr)] = true;
                }
                for c in [prev, curr, next] {
                    ring_areas[vert(c)] += area;
                }
                let w1 = cotangent(v_curr, v_next, v_prev) / 2.0;
                let w2 = cotangent(v_next, v_prev, v_curr) / 2.0;
                let w3 = cotangent(v_prev, v_curr, v_next) / 2.0;
                corner_weights[curr][0] += w1;
                corner_weights[curr][1] += w2;
                corner_weights[curr][2] += w3;
                vertex_weights[vert(curr)] += w2 + w3;
                vertex_weights[vert(next)] += w1 + w3;
                vertex_weights[vert(prev)] += w1 + w2;
                prev = curr;
                curr = next;
            }
        }
        let interior: Vec<bool> = (0..n).map(|i| edge_count[i] == face_count[i]).collect();
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            let (a, b) = (a as usize, b as usize);
            if !interior[a] && !interior[b] {
                lengths[a] += edge_weights[i];
                lengths[b] += edge_weights[i];
            }
        }
        let mut diagonal = vec![0.0f64; n];
        for i in 0..n {
            if zero[i] {
                diagonal[i] = 1.0;
                continue;
            }
            let paint = paint[i];
            let (lambda, border) = (settings.lambda.abs(), settings.lambda_border.abs());
            let w = vertex_weights[i];
            let length = lengths[i];
            let value = if settings.flag & NORMALIZED != 0 {
                vertex_weights[i] = if w == 0.0 { 0.0 } else { -lambda * paint / w };
                if interior[i] { 1.0 + lambda * paint } else { 1.0 + border * paint * 2.0 }
            } else {
                let w = w * ring_areas[i];
                vertex_weights[i] = if w == 0.0 { 0.0 } else { -lambda * paint / (4.0 * w) };
                if interior[i] {
                    1.0 + lambda * paint / (4.0 * ring_areas[i])
                } else {
                    1.0 + border * paint * 2.0
                }
            };
            lengths[i] = if length == 0.0 { 0.0 } else { -border * paint * 2.0 / length };
            diagonal[i] = f64::from(value);
        }
        let mut entries: Vec<(u32, u32, f32)> = Vec::with_capacity(corners * 6 + mesh.edges.len() * 2);
        let active = |i: usize| interior[i] && !zero[i];
        for face in mesh.face_offsets.windows(2) {
            let (start, end) = (face[0] as usize, face[1] as usize);
            let (mut prev, mut curr) = (end - 2, end - 1);
            for next in start..end {
                let [p, c, x] = [prev, curr, next].map(vert);
                let w = corner_weights[curr];
                let mut add = |row: usize, column: usize, weight: f32| {
                    entries.push((row as u32, column as u32, weight * vertex_weights[row]));
                };
                if active(c) {
                    add(c, x, w[2]);
                    add(c, p, w[1]);
                }
                if active(x) {
                    add(x, c, w[2]);
                    add(x, p, w[0]);
                }
                if active(p) {
                    add(p, c, w[1]);
                    add(p, x, w[0]);
                }
                prev = curr;
                curr = next;
            }
        }
        for (i, &[a, b]) in mesh.edges.iter().enumerate() {
            let (a, b) = (a as usize, b as usize);
            if !interior[a] && !interior[b] && !zero[a] && !zero[b] {
                entries.push((a as u32, b as u32, edge_weights[i] * lengths[a]));
                entries.push((b as u32, a as u32, edge_weights[i] * lengths[b]));
            }
        }
        // Bucket the triplets by row and sum repeated columns.
        let mut offsets = vec![0usize; n + 1];
        for &(row, ..) in &entries {
            offsets[row as usize + 1] += 1;
        }
        for i in 0..n {
            offsets[i + 1] += offsets[i];
        }
        let mut next = offsets.clone();
        let mut sorted = vec![(0u32, 0.0f64); entries.len()];
        for (row, column, value) in entries {
            sorted[next[row as usize]] = (column, f64::from(value));
            next[row as usize] += 1;
        }
        let mut columns = Vec::with_capacity(sorted.len());
        let mut values = Vec::with_capacity(sorted.len());
        let mut start = 0;
        for row in 0..n {
            let end = offsets[row + 1];
            let slice = &mut sorted[start..end];
            slice.sort_unstable_by_key(|entry| entry.0);
            offsets[row] = columns.len();
            let mut last = None;
            for &(column, value) in slice.iter() {
                if column as usize == row {
                    diagonal[row] += value;
                } else if last == Some(column) {
                    *values.last_mut()? += value;
                } else {
                    columns.push(column);
                    values.push(value);
                    last = Some(column);
                }
            }
            start = end;
        }
        offsets[n] = columns.len();
        Some(Self { offsets, columns, values, diagonal, interior, zero })
    }

    fn multiply(&self, x: &[f64], out: &mut [f64]) {
        for (row, out) in out.iter_mut().enumerate() {
            let range = self.offsets[row]..self.offsets[row + 1];
            *out = self.diagonal[row] * x[row]
                + self.columns[range.clone()]
                    .iter()
                    .zip(&self.values[range])
                    .map(|(&c, &v)| v * x[c as usize])
                    .sum::<f64>();
        }
    }

    /// Solve `M x = b` for the three axes; the matrix is square, so this is
    /// the solution of the least-squares system Blender factorizes.
    fn solve(&mut self, positions: &[[f32; 3]], solution: &mut [[f64; 3]]) -> bool {
        let n = positions.len();
        let mut b = vec![0.0; n];
        let mut x = vec![0.0; n];
        let mut scratch = Bicgstab::new(n);
        for axis in 0..3 {
            for (value, p) in b.iter_mut().zip(positions) {
                *value = f64::from(p[axis]);
            }
            x.copy_from_slice(&b);
            if !scratch.run(self, &b, &mut x) {
                return false;
            }
            for (out, &value) in solution.iter_mut().zip(&x) {
                out[axis] = value;
            }
        }
        true
    }
}

fn cotangent(v1: glam::Vec3, v2: glam::Vec3, v3: glam::Vec3) -> f32 {
    let (a, b) = (v2 - v1, v3 - v1);
    let length = a.cross(b).length();
    if length > f32::EPSILON { a.dot(b) / length } else { 0.0 }
}

/// Jacobi-preconditioned BiCGSTAB to working precision.
struct Bicgstab {
    r: Vec<f64>,
    shadow: Vec<f64>,
    p: Vec<f64>,
    v: Vec<f64>,
    y: Vec<f64>,
    s: Vec<f64>,
    z: Vec<f64>,
    t: Vec<f64>,
}

impl Bicgstab {
    fn new(n: usize) -> Self {
        let zeros = || vec![0.0; n];
        Self { r: zeros(), shadow: zeros(), p: zeros(), v: zeros(), y: zeros(), s: zeros(), z: zeros(), t: zeros() }
    }

    fn run(&mut self, system: &System, b: &[f64], x: &mut [f64]) -> bool {
        let n = b.len();
        let dot = |a: &[f64], b: &[f64]| a.iter().zip(b).map(|(a, b)| a * b).sum::<f64>();
        let inverse = |i: usize| {
            let d = system.diagonal[i];
            if d == 0.0 { 1.0 } else { d.recip() }
        };
        let target = dot(b, b).max(1e-60) * 1e-26;
        // Restarts recover from a breakdown of the recurrence.
        for _ in 0..8 {
            system.multiply(x, &mut self.r);
            for (r, b) in self.r.iter_mut().zip(b) {
                *r = b - *r;
            }
            if dot(&self.r, &self.r) <= target {
                return true;
            }
            self.shadow.copy_from_slice(&self.r);
            self.p.fill(0.0);
            self.v.fill(0.0);
            let (mut rho, mut alpha, mut omega) = (1.0, 1.0, 1.0);
            for _ in 0..n.saturating_mul(2).clamp(32, 4000) {
                let next = dot(&self.shadow, &self.r);
                if next == 0.0 || omega == 0.0 {
                    break;
                }
                let beta = (next / rho) * (alpha / omega);
                rho = next;
                for i in 0..n {
                    self.p[i] = self.r[i] + beta * (self.p[i] - omega * self.v[i]);
                    self.y[i] = self.p[i] * inverse(i);
                }
                system.multiply(&self.y, &mut self.v);
                let denominator = dot(&self.shadow, &self.v);
                if denominator == 0.0 {
                    break;
                }
                alpha = rho / denominator;
                for i in 0..n {
                    self.s[i] = self.r[i] - alpha * self.v[i];
                    self.z[i] = self.s[i] * inverse(i);
                }
                system.multiply(&self.z, &mut self.t);
                let tt = dot(&self.t, &self.t);
                omega = if tt == 0.0 { 0.0 } else { dot(&self.t, &self.s) / tt };
                for i in 0..n {
                    x[i] += alpha * self.y[i] + omega * self.z[i];
                    self.r[i] = self.s[i] - omega * self.t[i];
                }
                let residual = dot(&self.r, &self.r);
                if !residual.is_finite() {
                    return false;
                }
                if residual <= target {
                    return true;
                }
            }
        }
        system.multiply(x, &mut self.r);
        for (r, b) in self.r.iter_mut().zip(b) {
            *r = b - *r;
        }
        dot(&self.r, &self.r) <= dot(b, b).max(1e-60) * 1e-12
    }
}

/// `fabsf` of the summed fan volumes about the centroid.
fn volume(mesh: &Mesh, positions: &[[f32; 3]], center: [f32; 3]) -> f32 {
    let center = glam::Vec3::from(center);
    let mut total = 0.0f32;
    for face in mesh.face_offsets.windows(2) {
        let vertices = &mesh.corner_verts[face[0] as usize..face[1] as usize];
        let at = |v: i32| glam::Vec3::from(positions[v as usize]);
        for pair in vertices[1..].windows(2) {
            let (first, prev, curr) = (at(vertices[0]), at(pair[0]), at(pair[1]));
            total += glam::Mat3::from_cols(center - first, first - prev, prev - curr).determinant() / 6.0;
        }
    }
    total.abs()
}

fn validate(
    mesh: &Mesh,
    system: &System,
    settings: &Settings,
    centroid: [f32; 3],
    positions: &mut [[f32; 3]],
    solution: &[[f64; 3]],
) {
    let preserve = settings.flag & PRESERVE_VOLUME != 0;
    let initial = if preserve { volume(mesh, positions, centroid) } else { 0.0 };
    let axes = [X, Y, Z].map(|bit| settings.flag & bit != 0);
    for (i, (position, target)) in positions.iter_mut().zip(solution).enumerate() {
        if system.zero[i] {
            continue;
        }
        let factor = if system.interior[i] { settings.lambda } else { settings.lambda_border };
        let sign = if factor >= 0.0 { 1.0 } else { -1.0 };
        for k in 0..3 {
            if axes[k] {
                position[k] += sign * (target[k] as f32 - position[k]);
            }
        }
    }
    if preserve {
        let after = volume(mesh, positions, centroid);
        if after != 0.0 {
            let beta = f64::from(initial / after).powf(f64::from(1.0f32 / 3.0)) as f32;
            for position in positions.iter_mut() {
                for k in 0..3 {
                    if axes[k] {
                        position[k] = (position[k] - centroid[k]) * beta + centroid[k];
                    }
                }
            }
        }
    }
}
