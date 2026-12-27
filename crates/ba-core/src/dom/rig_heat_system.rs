// SPDX-License-Identifier: GPL-2.0-or-later
use super::geom::TriBvh;
use glam::Vec3;
use rayon::prelude::*;

pub(super) struct Heat {
    offsets: Vec<usize>,
    neighbors: Vec<(usize, f64)>,
    diagonal: Vec<f64>,
    factor: Vec<f64>,
    pivots: Vec<f64>,
    sources: Vec<Vec<(usize, f64)>>,
    anchored: bool,
}

struct Scratch {
    converged: bool,
    x: Vec<f64>,
    residual: Vec<f64>,
    direction: Vec<f64>,
    product: Vec<f64>,
    preconditioned: Vec<f64>,
    normal_product: Vec<f64>,
}

pub(super) struct HeatSolve<'a> {
    system: &'a Heat,
    segments: Vec<usize>,
    workers: Vec<Scratch>,
    next: usize,
    from: usize,
    end: usize,
    normal_equations: bool,
}

impl Heat {
    pub(super) fn new(points: &[Vec3], triangles: &[[u32; 3]], bones: &[(Vec3, Vec3)]) -> Self {
        let mut profile = std::env::var_os("BAKU_PROFILE_HEAT").map(|_| std::time::Instant::now());
        let mut elapsed = |phase| {
            if let Some(start) = &mut profile {
                let end = std::time::Instant::now();
                eprintln!("heat profile: {phase} {:.3} ms", (end - *start).as_secs_f64() * 1000.);
                *start = end;
            }
        };
        let n = points.len();
        let mut normals = vec![Vec3::ZERO; n];
        let mut incident = vec![false; n];
        let mut areas = vec![0.0; n];
        let mut edges = Vec::with_capacity(triangles.len() * 3);
        for &tri in triangles {
            let p = tri.map(|v| points[v as usize]);
            let cross = (p[1] - p[0]).cross(p[2] - p[0]);
            let area2 = cross.length();
            let normal = if area2 * area2 > 1e-35 { cross / area2 } else { Vec3::ZERO };
            let dots = std::array::from_fn::<_, 3, _>(|i| (p[(i + 1) % 3] - p[i]).dot(p[(i + 2) % 3] - p[i]));
            let cot = dots.map(|dot| if area2 > f32::EPSILON { dot / area2 } else { 0. });
            let obtuse = dots.iter().position(|&dot| dot < 0.);
            let opposite = std::array::from_fn::<_, 3, _>(|i| {
                let a = tri[(i + 1) % 3];
                let b = tri[(i + 2) % 3];
                [a.min(b), a.max(b)]
            });
            let areas4 = std::array::from_fn::<_, 3, _>(|i| {
                let len = p[(i + 1) % 3].distance(p[(i + 2) % 3]);
                cot[i] * (len * len)
            });
            for i in 0..3 {
                let v = tri[i] as usize;
                incident[v] = true;
                normals[v] += normal;
                areas[v] += match obtuse {
                    Some(o) => area2 * if o == i { 0.5 } else { 0.25 },
                    None => (areas4[(i + 1) % 3] + areas4[(i + 2) % 3]) * 0.25,
                };
                edges.push((opposite[i], cot[i]));
            }
        }
        elapsed("cotangents");
        let bvh = TriBvh::build(&points.iter().map(|p| p.as_dvec3().to_array()).collect::<Vec<_>>(), triangles);
        elapsed("BVH construction");
        let mut sources = vec![Vec::new(); bones.len()];
        let mut diagonal = vec![0.; n];
        let bones: Vec<_> = bones.iter().map(|&(root, tip)| {
            let axis = tip - root;
            (root, axis, axis.length_squared())
        }).collect();
        let source_rows = |first: usize, rows: &mut [f64], append: &mut dyn FnMut(usize, usize, f64)| {
            let mut candidates = Vec::with_capacity(bones.len());
            let mut nearest = Vec::with_capacity(bones.len());
            for (i, row) in (first..).zip(rows) {
                let point = points[i];
                let normal = normals[i].normalize_or_zero();
                let mut min_dist = 1e10f32;
                candidates.clear();
                nearest.clear();
                for &(root, axis, len2) in &bones {
                    let t = if len2 > 0. { ((point - root).dot(axis) / len2).clamp(0., 1.) } else { 0. };
                    let delta = point - (root + t * axis);
                    let length = delta.length();
                    let unit = if length * length > 1e-35 { delta / length } else { Vec3::ZERO };
                    let dist = length / (0.5 * (unit.dot(normal) + 1.001));
                    min_dist = min_dist.min(dist);
                    candidates.push((dist, delta));
                }
                for (bone, &(dist, delta)) in candidates.iter().enumerate() {
                    if dist > min_dist * (1. + 1e-4) { continue; }
                    let travel = -delta;
                    let origin = point + travel * 1e-5;
                    let ray = travel * (1. - 2e-5);
                    let limit = ray.length();
                    if incident[i] && limit * limit > 1e-35 && bvh.raycast_front(origin.as_dvec3().to_array(), (ray / limit).as_dvec3().to_array(), f64::from(limit)) {
                        continue;
                    }
                    nearest.push(bone);
                }
                if !nearest.is_empty() {
                    // Dividing the rows by their mixed-area factors makes the system symmetric.
                    let scale = if areas[i] == 0. { 1. } else { f64::from(0.5f32 / areas[i]).recip() };
                    let dist = min_dist.max(1e-4);
                    let heat = nearest.len() as f32 / (dist * dist);
                    *row = f64::from(heat) * scale;
                    let source = f64::from(heat * (1. / nearest.len() as f32)) * scale;
                    for &bone in &nearest { append(bone, i, source); }
                }
            }
        };
        const CHUNK: usize = 32_768;
        if n >= 2 * CHUNK {
            let hits: Vec<_> = diagonal.par_chunks_mut(CHUNK).enumerate().map(|(chunk, rows)| {
                let mut hits = Vec::new();
                source_rows(chunk * CHUNK, rows, &mut |bone, i, heat| hits.push((bone, i, heat)));
                hits
            }).collect();
            for (bone, i, heat) in hits.into_iter().flatten() {
                sources[bone].push((i, heat));
            }
        } else {
            source_rows(0, &mut diagonal, &mut |bone, i, heat| sources[bone].push((i, heat)));
        }
        elapsed("visible bones");
        drop(bvh);
        drop(normals);
        drop(incident);
        drop(areas);
        let mut components: Vec<_> = (0..n).collect();
        let mut offsets = vec![0; n + 1];
        edges.sort_unstable_by_key(|e| e.0);
        let cotangents = || edges.chunk_by(|a, b| a.0 == b.0).filter_map(|edges| {
            let [a, b] = edges[0].0.map(|i| i as usize);
            if a == b { return None; }
            let w = edges.iter().map(|&(_, cot)| f64::from(cot / edges.len() as f32)).sum::<f64>();
            (w != 0.).then_some((a, b, w))
        });
        for (a, b, _) in cotangents() {
            let ra = root(&mut components, a);
            let rb = root(&mut components, b);
            components[ra] = rb;
            offsets[a + 1] += 1;
            offsets[b + 1] += 1;
        }
        let mut connected = vec![false; n];
        for (i, &d) in diagonal.iter().enumerate() {
            if d > 0. { connected[root(&mut components, i)] = true; }
        }
        let anchored = (0..n).all(|i| connected[root(&mut components, i)]);
        drop(components);
        drop(connected);

        for i in 0..n { offsets[i + 1] += offsets[i]; }
        let mut neighbors = vec![(0, 0.); offsets[n]];
        let mut cursor = offsets[..n].to_vec();
        // Unordered edge pairs are sorted by their smaller endpoint. Each
        // row therefore receives all lower neighbors before its higher ones,
        // each in order, without a directed edge list or a second sort.
        for (a, b, w) in cotangents() {
            for (i, j) in [(a, b), (b, a)] {
                neighbors[cursor[i]] = (j, -w);
                cursor[i] += 1;
                diagonal[i] += w;
            }
        }
        drop(edges);
        drop(cursor);
        elapsed("assemble sparse rows");
        let mut factor = vec![0.; neighbors.len()];
        let mut pivots = vec![0.; n];
        incomplete_cholesky(&offsets, &neighbors, &diagonal, &mut factor, &mut pivots);
        elapsed("preconditioner");
        Self { offsets, neighbors, diagonal, factor, pivots, sources, anchored }
    }

    pub(super) fn solver(&self, segments: Vec<usize>) -> HeatSolve<'_> {
        let n = self.diagonal.len();
        // A batch keeps at most 32 MiB of optional per-worker scratch;
        // large systems instead divide each matrix multiply across workers.
        let worker_bytes = n.saturating_mul(6 * size_of::<f64>());
        let count = (32 * 1024 * 1024 / worker_bytes.max(1))
            .min(rayon::current_num_threads()).min(segments.len()).clamp(1, 4);
        let workers = if self.anchored && !segments.is_empty() {
            (0..count).map(|_| Scratch::new(n)).collect()
        } else {
            Vec::new()
        };
        HeatSolve { system: self, segments, workers, next: 0, from: 0, end: 0, normal_equations: false }
    }
}

impl HeatSolve<'_> {
    fn prepare(&mut self) {
        self.from = self.next;
        self.end = self.segments.len().min(self.from + self.workers.len());
        let ids = &self.segments[self.from..self.end];
        let system = self.system;
        let normal = self.normal_equations;
        if self.workers.len() == 1 {
            let work = &mut self.workers[0];
            work.converged = work.iterate(system, ids[0], normal, true);
        } else {
            self.workers.par_iter_mut().zip(ids.par_iter()).for_each(|(work, &segment)| {
                work.converged = work.iterate(system, segment, normal, false);
            });
        }
    }

    pub(super) fn next(&mut self) -> Option<&[f64]> {
        if self.workers.is_empty() || self.next == self.segments.len() { return None; }
        if self.next == self.end { self.prepare(); }
        if !self.workers[self.next - self.from].converged && !self.normal_equations {
            // Averaging cotangents by edge incidence can make a non-manifold
            // system indefinite. Redo this and subsequent RHS in the normal
            // equations without assembling A² or using speculative results.
            self.normal_equations = true;
            self.prepare();
        }
        let work = &self.workers[self.next - self.from];
        self.next += 1;
        work.converged.then_some(&work.x)
    }
}

impl Scratch {
    fn new(n: usize) -> Self {
        Self {
            converged: false, x: vec![0.; n], residual: vec![0.; n],
            direction: vec![0.; n], product: vec![0.; n],
            preconditioned: vec![0.; n], normal_product: Vec::new(),
        }
    }

    fn iterate(&mut self, system: &Heat, bone: usize, normal: bool, parallel: bool) -> bool {
        let n = system.diagonal.len();
        self.x.fill(0.);
        self.residual.fill(0.);
        for &(i, heat) in &system.sources[bone] { self.residual[i] = heat; }
        if normal {
            self.normal_product.resize(n, 0.);
            system.multiply(&self.residual, &mut self.normal_product, parallel);
            self.residual.copy_from_slice(&self.normal_product);
        }
        let mut dot = self.precondition(system);
        let tolerance = dot * 1e-24;
        self.direction.copy_from_slice(&self.preconditioned);
        // Each exact-arithmetic pass needs at most n iterations; allow a second pass for roundoff.
        let start = std::env::var_os("BAKU_PROFILE_HEAT").map(|_| std::time::Instant::now());
        for iteration in 0..n.saturating_mul(2) {
            if dot == 0. || dot > 0. && dot <= tolerance {
                if let Some(start) = start {
                    eprintln!("heat profile: solve bone {bone}, {iteration} iterations {:.3} ms", start.elapsed().as_secs_f64()*1000.);
                }
                return true;
            }
            if let Some(start) = start && iteration != 0 && iteration % 100 == 0 {
                eprintln!("heat profile: bone {bone} at {iteration}, residual {dot:e} {:.3} ms", start.elapsed().as_secs_f64()*1000.);
            }
            system.multiply(&self.direction, &mut self.product, parallel);
            if normal {
                system.multiply(&self.product, &mut self.normal_product, parallel);
                std::mem::swap(&mut self.product, &mut self.normal_product);
            }
            let denom = dot_product(&self.direction, &self.product);
            if dot < 0. || denom <= 0. || !denom.is_finite() { return false; }
            let alpha = dot / denom;
            for i in 0..n {
                self.x[i] += alpha * self.direction[i];
                self.residual[i] -= alpha * self.product[i];
            }
            let next = self.precondition(system);
            let beta = next / dot;
            for (d, &z) in self.direction.iter_mut().zip(&self.preconditioned) { *d = z + beta * *d; }
            dot = next;
        }
        dot.is_finite() && dot >= 0. && dot <= tolerance
    }

    fn precondition(&mut self, system: &Heat) -> f64 {
        let z = &mut self.preconditioned;
        for i in 0..z.len() {
            let mut value = self.residual[i];
            for k in system.offsets[i]..system.offsets[i + 1] {
                let j = system.neighbors[k].0;
                if j >= i { break; }
                value -= system.factor[k] * z[j];
            }
            z[i] = value * system.pivots[i];
        }
        for i in (0..z.len()).rev() {
            z[i] *= system.pivots[i];
            for k in system.offsets[i]..system.offsets[i + 1] {
                let j = system.neighbors[k].0;
                if j >= i { break; }
                z[j] -= system.factor[k] * z[i];
            }
        }
        dot_product(&self.residual, z)
    }
}

impl Heat {
    fn multiply(&self, input: &[f64], output: &mut [f64], parallel: bool) {
        let chunk = |first: usize, rows: &mut [f64]| {
            for (i, out) in (first..).zip(rows) {
                *out = self.diagonal[i] * input[i] + self.neighbors[self.offsets[i]..self.offsets[i + 1]].iter()
                    .map(|&(j, w)| w * input[j]).sum::<f64>();
            }
        };
        const CHUNK: usize = 32_768;
        if parallel && output.len() >= 2 * CHUNK {
            output.par_chunks_mut(CHUNK).enumerate().for_each(|(i, rows)| chunk(i * CHUNK, rows));
        } else {
            chunk(0, output);
        }
    }
}

fn incomplete_cholesky(offsets: &[usize], neighbors: &[(usize, f64)], diagonal: &[f64], factor: &mut [f64], pivots: &mut [f64]) {
    for (i, &d) in diagonal.iter().enumerate() {
        let mut squared = d;
        for k in offsets[i]..offsets[i + 1] {
            let (j, mut w) = neighbors[k];
            if j >= i { break; }
            let (mut a, mut b) = (offsets[i], offsets[j]);
            while a < k && b < offsets[j + 1] {
                let (left, right) = (neighbors[a].0, neighbors[b].0);
                if right >= j { break; }
                if left == right { w -= factor[a] * factor[b]; }
                if left <= right { a += 1; }
                if right <= left { b += 1; }
            }
            factor[k] = w * pivots[j];
            squared -= factor[k] * factor[k];
        }
        if squared <= d * f64::EPSILON || !squared.is_finite() {
            // Incomplete Cholesky need not admit the sparsity pattern of an obtuse mesh.
            factor.fill(0.);
            for (r, &d) in pivots.iter_mut().zip(diagonal) {
                *r = if d > 0. { d.sqrt().recip() } else { 0. };
            }
            return;
        }
        pivots[i] = squared.sqrt().recip();
    }
}

fn dot_product(a: &[f64], b: &[f64]) -> f64 { a.iter().zip(b).map(|(a, b)| a * b).sum() }

fn root(sets: &mut [usize], mut i: usize) -> usize {
    while sets[i] != i {
        sets[i] = sets[sets[i]];
        i = sets[i];
    }
    i
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn heat_preserves_constant_solution_and_splits_coincident_sources() {
        let points = [Vec3::ZERO, Vec3::X, Vec3::Y];
        let bone = (Vec3::new(0., 0., -1.), Vec3::new(0., 1., -1.));
        let heat = Heat::new(&points, &[[0, 1, 2]], &[bone, bone]);
        let mut solve = heat.solver(vec![0, 1]);
        for _ in 0..2 {
            assert!(solve.next().unwrap().iter().all(|w| (w - 0.5).abs() < 1e-7));
        }
    }
}
