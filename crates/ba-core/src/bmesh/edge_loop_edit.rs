use glam::{DVec3, Vec3};

pub(super) struct Chain {
    pub(super) verts: Vec<usize>,
    pub(super) closed: bool,
}

pub(super) fn edge_chains(edge: impl Fn(usize) -> [usize;2], selected: &[usize], count: usize) -> Vec<Chain> {
    let mut degree = vec![0u32; count];
    let mut neighbors = vec![[usize::MAX; 2]; count];
    for (local, &i) in selected.iter().enumerate() {
        for v in edge(i) {
            if degree[v] < 2 {
                neighbors[v][degree[v] as usize] = local;
            }
            degree[v] += 1;
        }
    }
    let mut used = vec![false; selected.len()];
    let mut visited = vec![false; count];
    let mut chains = Vec::new();
    let walk = |path: &mut Vec<usize>, start: usize, mut prev: usize, mut e: usize, used: &mut [bool], visited: &mut [bool]| {
        let mut v = start;
        if visited[v] { return false; }
        loop {
            path.push(v);
            if degree[v] > 2 { return false; }
            visited[v] = true;
            let Some(next) = neighbors[v].iter().copied().find(|&n| n != usize::MAX && n != e && !used[n]) else { return false; };
            let [a,b] = edge(selected[next]);
            let next_v = if a == v { b } else { a };
            if next_v == prev { return false; }
            used[next] = true;
            if next_v == start { return true; }
            prev = v;
            v = next_v;
            e = next;
        }
    };
    // The first seed edge and its endpoint order determine the phase on a ring.
    // A junction belongs to each incident chain but is never traversed.
    for (seed, &i) in selected.iter().enumerate() {
        if used[seed] { continue; }
        let [a,b] = edge(i);
        let mut path = Vec::new();
        let closed = walk(&mut path, b, a, seed, &mut used, &mut visited);
        path.reverse();
        if !closed { walk(&mut path, a, b, seed, &mut used, &mut visited); }
        used[seed] = true;
        if path.len() > 1 && path.first() == path.last() { path.pop(); }
        if path.len() > 1 { chains.push(Chain { verts: path, closed }); }
    }
    chains
}

fn cumulative(points: &[Vec3], closed: bool) -> Vec<f32> {
    let mut t = Vec::with_capacity(points.len() + usize::from(closed));
    t.push(0.0);
    for pair in points.windows(2) {
        t.push(t.last().unwrap() + pair[0].distance(pair[1]));
    }
    if closed { t.push(t.last().unwrap() + points[0].distance(*points.last().unwrap())); }
    t
}

fn solve(lower: &[f32], diag: &[f32], upper: &[f32], rhs: &[Vec3], out: &mut [Vec3]) {
    let mut previous = (0.0, DVec3::ZERO);
    let mut forward = Vec::with_capacity(rhs.len());
    for i in 0..rhs.len() {
        let a = f64::from(lower[i]);
        let denom = f64::from(diag[i]) - a * previous.0;
        previous = (f64::from(upper[i]) / denom, (rhs[i].as_dvec3() - a * previous.1) / denom);
        forward.push(previous);
    }
    let mut x = DVec3::ZERO;
    for (out, (c, d)) in out.iter_mut().zip(forward).rev() {
        x = d - c * x;
        *out = x.as_vec3();
    }
}

fn cubic_coefficients(points: &[Vec3], t: &[f32], closed: bool) -> Vec<[Vec3; 3]> {
    let len: Vec<_> = t.windows(2).map(|t| {
        let d = t[1] - t[0];
        if d > 0.0 { d } else { 1e-8 }
    }).collect();
    let n = points.len();
    let mut c = vec![Vec3::ZERO; n];
    let range = if closed { 0..n } else { 1..n - 1 };
    let mut lower = Vec::with_capacity(range.len());
    let mut diag = Vec::with_capacity(range.len());
    let mut upper = Vec::with_capacity(range.len());
    let mut rhs = Vec::with_capacity(range.len());
    for i in range.clone() {
        let p = (i + n - 1) % n;
        let q = (i + 1) % n;
        lower.push(len[p]);
        diag.push(2.0 * (len[p] + len[i]));
        upper.push(len[i]);
        rhs.push(3.0 * ((points[q] - points[i]) / len[i] - (points[i] - points[p]) / len[p]));
    }
    if !closed {
        solve(&lower, &diag, &upper, &rhs, &mut c[range]);
    } else if n == 2 {
        lower[1] += upper[1];
        upper[0] += lower[0];
        solve(&lower, &diag, &upper, &rhs, &mut c);
    } else if n > 2 {
        // Sherman–Morrison reduction of the periodic system.
        let mut adjustment = vec![Vec3::ZERO; n];
        let mut aux = vec![Vec3::ZERO; n];
        aux[0] = Vec3::splat(lower[0]);
        aux[n - 1] = Vec3::splat(upper[n - 1]);
        diag[0] -= lower[0];
        diag[n - 1] -= upper[n - 1];
        solve(&lower, &diag, &upper, &aux, &mut adjustment);
        solve(&lower, &diag, &upper, &rhs, &mut c);
        let coeff = (c[0] + c[n - 1]) / (Vec3::ONE + adjustment[0] + adjustment[n - 1]);
        for (c, adjust) in c.iter_mut().zip(adjustment) { *c -= coeff * adjust; }
    }
    len.into_iter().enumerate().map(|(i, d)| {
        let j = (i + 1) % n;
        [(points[j] - points[i]) / d - d * (c[j] + 2.0 * c[i]) / 3.0, c[i], (c[j] - c[i]) / (3.0 * d)]
    }).collect()
}

fn sample(points: &[Vec3], times: &[f32], coeffs: Option<&[[Vec3; 3]]>, t: f32) -> Vec3 {
    let i = times.partition_point(|&x| x <= t).saturating_sub(1).min(times.len() - 2);
    let dt = t - times[i];
    if let Some(c) = coeffs {
        let [b, c, d] = c[i];
        points[i] + dt * (b + dt * (c + dt * d))
    } else {
        let h = times[i + 1] - times[i];
        let factor = if h > 0.0 { dt / h } else { 0.0 };
        points[i] * (1.0 - factor) + points[(i + 1) % points.len()] * factor
    }
}

/// Redistribute each selected edge chain along its original curve.
pub fn space_selected_edges(
    positions: &mut [[f32; 3]], edges: &[[i32; 2]], selected: &[usize], cubic: bool,
    factor: f32, lock: [bool; 3],
) -> bool {
    let chains = edge_chains(|i|edges[i].map(|v|v as usize), selected, positions.len());
    let mut seen = vec![false; positions.len()];
    let connected = selected.iter().flat_map(|&i| edges[i])
        .any(|i| std::mem::replace(&mut seen[i as usize], true));
    for chain in chains {
        let n = chain.verts.len();
        if n < 3 { continue; }
        let points: Vec<_> = chain.verts.iter().map(|&v| Vec3::from_array(positions[v])).collect();
        if points.windows(2).all(|p| p[0].distance_squared(p[1]) <= 1e-12) { continue; }
        let t = cumulative(&points, chain.closed);
        let coeffs = cubic.then(|| cubic_coefficients(&points, &t, chain.closed));
        let length = *t.last().unwrap();
        let step = length / (n - usize::from(!chain.closed)) as f32;
        for (i, &v) in chain.verts.iter().enumerate() {
            if !chain.closed && (i == 0 || i + 1 == n) { continue; }
            let target = sample(&points, &t, coeffs.as_deref(), (i as f32 * step).min(length));
            let q = (points[i] * (1.0 - factor) + target * factor).to_array();
            for axis in 0..3 { if !lock[axis] { positions[v][axis] = q[axis]; } }
        }
    }
    connected
}

struct RelaxPhase {
    knots: Vec<usize>,
    points: Vec<usize>,
}

fn phases(chain: &Chain) -> [RelaxPhase; 2] {
    let n = chain.verts.len();
    let mut order: Vec<_> = (0..n).collect();
    std::array::from_fn(|j| {
        if !chain.closed {
            return RelaxPhase {
                knots: (j..n).step_by(2).collect(),
                points: ((1 + j)..n - 1).step_by(2).collect(),
            };
        }
        let extend = j == usize::from(n % 2 == 1);
        if extend {
            let (first, last) = (order[0], *order.last().unwrap());
            order.insert(0, last);
            order.push(first);
        }
        let start = usize::from(!extend && j == 1);
        let mut knots: Vec<_> = order.iter().copied().skip(start).step_by(2).collect();
        let mut points = Vec::new();
        for p in order.iter().copied().skip(start + 1).step_by(2) {
            if points.first() != Some(&p) { points.push(p); }
        }
        if knots.last() != knots.first() { knots.push(knots[0]); }
        RelaxPhase { knots, points }
    })
}

/// Relax alternate vertices against a natural or periodic spline through the anchors.
pub fn relax_selected_edges(
    positions: &mut [[f32; 3]], edges: &[[i32; 2]], selected: &[usize], cubic: bool,
    iterations: usize, regular: bool,
) {
    let chains: Vec<_> = edge_chains(|i|edges[i].map(|v|v as usize), selected, positions.len()).into_iter()
        .filter(|chain| chain.verts.len() >= 3)
        .map(|chain| { let phases = phases(&chain); (chain, phases) }).collect();
    let mut points = Vec::new();
    let mut times = Vec::new();
    let mut samples = Vec::new();
    for _ in 0..iterations {
        for (chain, phases) in &chains {
            let get = |positions: &[[f32; 3]], i| Vec3::from_array(positions[chain.verts[i]]);
            for phase in phases {
                if phase.points.is_empty() { continue; }
                points.clear();
                times.clear();
                samples.clear();
                let mut prev = get(positions, phase.knots[0]);
                let mut total = 0.0;
                for i in 0..(phase.knots.len() + phase.points.len()) {
                    let is_knot = i % 2 == 0 || i + 1 == phase.knots.len() + phase.points.len();
                    let at = if i % 2 == 0 { phase.knots[i / 2] }
                        else if is_knot { *phase.knots.last().unwrap() } else { phase.points[i / 2] };
                    let co = get(positions, at);
                    total += prev.distance(co);
                    prev = co;
                    if is_knot { points.push(co); times.push(total); }
                    else { samples.push(total); }
                }
                if points.len() < 2 { continue; }
                if regular {
                    for (t, pair) in samples.iter_mut().zip(times.windows(2)) { *t = (pair[0] + pair[1]) * 0.5; }
                }
                if chain.closed { points.pop(); }
                if points.len() < 2 { continue; }
                let coeffs = cubic.then(|| cubic_coefficients(&points, &times, chain.closed));
                for (&i, &t) in phase.points.iter().zip(&samples) {
                    let co = get(positions, i);
                    positions[chain.verts[i]] = ((co + sample(&points, &times, coeffs.as_deref(), t)) * 0.5).to_array();
                }
            }
        }
    }
}

#[derive(Clone, Copy)]
pub enum Elevation { None, Raise, Lower }

pub struct CurveOptions {
    pub cubic: bool,
    pub extend: bool,
    pub regular: bool,
    pub factor: f32,
    pub lock: [bool; 3],
    pub elevation: Elevation,
}

fn longest_gap(verts: &[usize], selected: &[bool]) -> (usize, usize) {
    let n = verts.len();
    let mut selected = (0..n).filter(|&i| selected[verts[i]]);
    let Some(first) = selected.next() else { return (n, 0); };
    let mut last = first;
    let mut best = (0, (first + 1) % n);
    for i in selected.chain([first + n]) {
        let gap = i - last - 1;
        if gap > best.0 { best = (gap, (last + 1) % n); }
        last = i;
    }
    best
}

fn walk_quad_loops(
    edges: &[[i32; 2]], neighbors: &[Vec<usize>], quad: &[Vec<usize>],
    used_count: &[usize], visited: &mut [bool], seed: usize,
) -> Chain {
    let [a, b] = edges[seed].map(|v| v as usize);
    let mut walk = |start, out: &mut Vec<usize>| {
        let mut curr = start;
        let mut e = seed;
        let wire = used_count[e] == 0;
        loop {
            visited[e] = true;
            let [a, b] = edges[e].map(|v| v as usize);
            let v = if a == curr { b } else { a };
            if v == start { return true; }
            out.push(v);
            let row = &neighbors[v];
            let count = row.iter().filter(|&&i| (used_count[i] == 0) == wire).count();
            if (wire && count != 2) || (!wire && !(3..=4).contains(&count)) { return false; }
            let Some(next) = row.iter().copied().find(|&i| !visited[i] && (used_count[i] == 0) == wire
                && !quad[e].iter().any(|f| quad[i].contains(f)))
            else { return false; };
            curr = v;
            e = next;
        }
    };
    let mut forward = Vec::new();
    let closed = walk(a, &mut forward);
    if closed {
        forward.insert(0, a);
        Chain { verts: forward, closed }
    } else {
        let mut backward = Vec::new();
        walk(b, &mut backward);
        backward.reverse();
        backward.extend(forward);
        Chain { verts: backward, closed }
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
pub enum AnnotationFit { Spread, Even, Project }

/// Match each selected edge chain to an annotation stroke, retaining line direction and spacing.
pub fn fit_annotation(
    mesh: &mut ba_blend::mesh::Mesh, state: &super::EditSelection, strokes: &[Vec<Vec3>],
    method: AnnotationFit, factor: f32, lock: [bool; 3],
) {
    let mut used = vec![0; strokes.len()];
    let center = |points: &[Vec3]| points.iter().copied().sum::<Vec3>() / points.len() as f32;
    let stroke_centers: Vec<_> = strokes.iter().map(|p| center(p)).collect();
    let stroke_times: Vec<_> = strokes.iter().map(|p| cumulative(p, false)).collect();
    let selected: Vec<_> = state.domain_ids(1).collect();
    let chains = edge_chains(|i|mesh.edges[i].map(|v|v as usize), &selected, mesh.positions.len());
    let project_rows = (method == AnnotationFit::Project).then(|| {
        let mut neighbors = vec![Vec::new(); mesh.positions.len()];
        for window in mesh.face_offsets.windows(2) {
            let row = window[0] as usize..window[1] as usize;
            for (i, &v) in mesh.corner_verts[row.clone()].iter().enumerate() {
                let prev = row.start + (i + row.len() - 1) % row.len();
                let curr = row.start + i;
                let [a, b] = [prev, curr].map(|c| mesh.corner_edges[c] as usize);
                let [sa, sb] = [a, b].map(|edge| state.flags[1][edge] != 0);
                if sa == sb { continue; }
                let [a, b] = mesh.edges[if sa { b } else { a }];
                let other = if a == v { b } else { a } as usize;
                if !neighbors[v as usize].contains(&other) { neighbors[v as usize].push(other); }
            }
        }
        neighbors
    });
    for chain in chains {
        let mut verts = chain.verts;
        let mut points: Vec<_> = verts.iter().map(|&v| Vec3::from_array(mesh.positions[v])).collect();
        let mut times = cumulative(&points, false);
        let length = *times.last().unwrap();
        if length == 0.0 { continue; }
        let from = center(&points);
        let best = (0..strokes.len()).min_by(|&a, &b|
            used[a].cmp(&used[b]).then_with(|| from.distance_squared(stroke_centers[a]).total_cmp(&from.distance_squared(stroke_centers[b]))));
        let fallback = [points[0], *points.last().unwrap()];
        let fallback_t = [0.0, fallback[0].distance(fallback[1])];
        let (stroke, stroke_t) = best.map_or((&fallback[..], &fallback_t[..]), |i| {
            used[i] += 1;
            (strokes[i].as_slice(), stroke_times[i].as_slice())
        });
        let total = *stroke_t.last().unwrap();
        let n = points.len();
        let param = |i: usize, distance: f32| if method == AnnotationFit::Even {
            total * i as f32 / (n - 1) as f32
        } else { total * distance / length };
        let align = |reverse: bool| points.iter().enumerate().map(|(i, &p)| {
            let t = if reverse { param(n - 1 - i, length - times[i]) } else { param(i, times[i]) };
            p.distance(sample(stroke, stroke_t, None, t))
        }).sum::<f32>();
        if align(true) < align(false) {
            verts.reverse();
            points.reverse();
            times.reverse();
            times.iter_mut().for_each(|x| *x = length - *x);
        }
        for (i, &v) in verts.iter().enumerate() {
            let p = points[i];
            let q = if let Some(rows) = &project_rows {
                let mut best: Option<(f32, Vec3)> = None;
                let project = |best: &mut Option<(f32, Vec3)>, dir: Vec3| {
                    let dir = dir.normalize_or_zero();
                    for seg in stroke.windows(2) {
                        let [a, b] = [seg[0], seg[1]];
                        let d = b - a;
                        let c = dir.dot(d);
                        let denom = d.length_squared() - c * c;
                        if denom <= 0.0 { continue; }
                        let r = a - p;
                        let u = (c * dir.dot(r) - d.dot(r)) / denom;
                        let point = a + u * d;
                        let len = d.length();
                        if point.distance(a) > len + 1e-4 || point.distance(b) > len + 1e-4 { continue; }
                        let delta = point - p;
                        let distance = delta.length_squared();
                        if delta.cross(dir).length_squared() < 1e-4 && best.is_none_or(|(d, _)| distance < d) {
                            *best = Some((distance, point));
                        }
                    }
                };
                for &other in &rows[v] { project(&mut best, Vec3::from_array(mesh.positions[other]) - p); }
                if best.is_none() && let Some(&normal) = mesh.normals.get(v) {
                    let normal = Vec3::from_array(normal);
                    if normal.length_squared() > 1e-6 { project(&mut best, normal); }
                }
                let Some((_, best)) = best else { continue; };
                best
            } else { sample(stroke, stroke_t, None, param(i, times[i])) };
            let mut out = p.lerp(q, factor);
            for axis in 0..3 { if lock[axis] { out[axis] = p[axis]; } }
            mesh.positions[v] = out.to_array();
        }
    }
}

/// Reshape the perpendicular quad and wire chains between selected control vertices.
pub fn curve_selected_loops(
    mesh: &mut ba_blend::mesh::Mesh, selection: &super::EditSelection, opt: CurveOptions,
) {
    let n = mesh.positions.len();
    let mut selected = vec![false; n];
    for v in selection.domain_ids(0) { selected[v] = true; }
    let mut used_count = vec![0; mesh.edges.len()];
    let mut quad = vec![Vec::new(); mesh.edges.len()];
    let mut normals = (!matches!(opt.elevation, Elevation::None)).then(|| vec![Vec3::ZERO; n]);
    for (f, o) in mesh.face_offsets.windows(2).enumerate() {
        let range = o[0] as usize..o[1] as usize;
        for &i in &mesh.corner_edges[range.clone()] {
            used_count[i as usize] += 1;
            if range.len() == 4 { quad[i as usize].push(f); }
        }
        if let Some(normals) = &mut normals {
            let verts = &mesh.corner_verts[range];
            let get = |i: usize| Vec3::from_array(mesh.positions[verts[i] as usize]);
            let origin = get(0);
            let mut normal = Vec3::ZERO;
            for i in 1..verts.len() - 1 { normal += (get(i) - origin).cross(get(i + 1) - origin); }
            let normal = normal.normalize_or_zero();
            for (i, &v) in verts.iter().enumerate() {
                let p = get(i);
                let a = (get((i + verts.len() - 1) % verts.len()) - p).normalize_or_zero();
                let b = (get((i + 1) % verts.len()) - p).normalize_or_zero();
                normals[v as usize] += normal * a.dot(b).clamp(-1.0, 1.0).acos();
            }
        }
    }
    if let Some(normals) = &mut normals { for v in normals { *v = v.normalize_or_zero(); } }
    let mut neighbors = vec![Vec::new(); n];
    for (i, edge) in mesh.edges.iter().enumerate() {
        if selection.hidden[1][i] == 0 { for &v in edge { neighbors[v as usize].push(i); } }
    }
    let mut visited = vec![false; mesh.edges.len()];
    let mut chains = Vec::new();
    for v in selection.domain_ids(0) {
        for &seed in &neighbors[v] {
            if visited[seed] { continue; }
            let chain = walk_quad_loops(&mesh.edges, &neighbors, &quad, &used_count, &mut visited, seed);
            if chain.verts.len() < 3 { continue; }
            if chain.verts.iter().all(|&i| selected[i]) {
                for v in chain.verts {
                    for &edge in &neighbors[v] {
                        if visited[edge] { continue; }
                        chains.push(walk_quad_loops(&mesh.edges, &neighbors, &quad, &used_count, &mut visited, edge));
                    }
                }
            } else { chains.push(chain); }
        }
    }
    for Chain { mut verts, mut closed } in chains {
        if verts.len() < 3 { continue; }
        if closed {
            let (gap, start) = longest_gap(&verts, &selected);
            let n = verts.len();
            let offset = n / 4;
            if !opt.extend {
                verts.rotate_left((start + gap) % n);
                closed = false;
            } else if gap > 2 * offset {
                let from = (start + gap + n - offset) % n;
                let to = (start + n - 1 + offset) % n;
                verts.rotate_left(from);
                verts.truncate((to + n - from) % n + 1);
                closed = false;
            } else if let Some(first) = verts.iter().position(|&i| selected[i]) {
                verts.rotate_left(first);
            }
        }
        if !opt.extend {
            let Some(first) = verts.iter().position(|&i| selected[i]) else { continue; };
            let last = verts.iter().rposition(|&i| selected[i]).unwrap();
            verts.truncate(last + 1);
            verts.drain(..first);
        }
        if verts.len() < 3 { continue; }
        let points: Vec<_> = verts.iter().map(|&v| Vec3::from_array(mesh.positions[v])).collect();
        let mut t = cumulative(&points, closed);
        if opt.regular && *t.last().unwrap() > 1e-8 {
            let step = t.last().unwrap() / (t.len() - 1) as f32;
            for (i, x) in t.iter_mut().enumerate() { *x = i as f32 * step; }
        }
        let is_knot = |i: usize| selected[verts[i]] || (!closed && (i == 0 || i + 1 == verts.len()));
        let mut knots = Vec::new();
        let mut times = Vec::new();
        for i in (0..verts.len()).filter(|&i| is_knot(i)) {
            knots.push(points[i]);
            times.push(t[i]);
        }
        if knots.len() < 2 { continue; }
        if closed { times.push(*t.last().unwrap()); }
        let coeffs = opt.cubic.then(|| cubic_coefficients(&knots, &times, closed));
        for (i, &v) in verts.iter().enumerate() {
            if is_knot(i) { continue; }
            let p = points[i];
            let mut q = sample(&knots, &times, coeffs.as_deref(), t[i]);
            if let Some(normals) = &normals {
                let dot = (q - p).dot(normals[v]);
                if (matches!(opt.elevation, Elevation::Raise) && dot < -1e-8)
                    || (matches!(opt.elevation, Elevation::Lower) && dot > 1e-8)
                { continue; }
            }
            for j in 0..3 { if opt.lock[j] { q[j] = p[j]; } }
            mesh.positions[v] = p.lerp(q, opt.factor).to_array();
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn spacing_retains_the_wire_path_when_a_sample_crosses_a_corner() {
        let mut p = [[0., 0., 0.], [1., 0., 0.], [1., 3., 0.]];
        assert!(space_selected_edges(&mut p, &[[0, 1], [1, 2]], &[0, 1], false, 1.0, [false; 3]));
        assert_eq!(p, [[0., 0., 0.], [1., 0.99999994, 0.], [1., 3., 0.]]);
    }

    #[test]
    fn cyclic_spline_preserves_square_symmetry_at_segment_midpoints() {
        let p = [Vec3::X, Vec3::Y, Vec3::NEG_X, Vec3::NEG_Y];
        let times = [0.0, 1.0, 2.0, 3.0, 4.0];
        let c = cubic_coefficients(&p, &times, true);
        for (i, [x, y]) in [[0.6875, 0.6875], [-0.6875, 0.6875], [-0.6875, -0.6875], [0.6875, -0.6875]].into_iter().enumerate() {
            let position = sample(&p, &times, Some(&c), i as f32 + 0.5);
            assert!(position.abs_diff_eq(Vec3::new(x, y, 0.0), 1e-6), "{position}");
        }
    }
}
