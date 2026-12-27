use super::{Spline, V2, bound, delta, det, edges};

#[derive(Default)]
struct Graph {
    vertices: Vec<V2>,
    segments: Vec<[usize; 2]>,
}

impl Graph {
    fn append(&mut self, curve: &[V2], overlap: bool) {
        let start = self.vertices.len();
        self.vertices.extend_from_slice(curve);
        let n = curve.len();
        if !overlap {
            self.segments.extend(edges(curve, true).map(|(a, b)| [start + a, start + b]));
            return;
        }

        // Split proper crossings within this spline. The replacement edges are only
        // for the fill; the original edges still own the feather correspondences.
        let mut candidates = (0..n).map(|i| {
            let [a, b] = [curve[i], curve[(i + 1) % n]];
            (a[0].min(b[0]), a[0].max(b[0]), a[1].min(b[1]), a[1].max(b[1]), i)
        }).collect::<Vec<_>>();
        candidates.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
        let mut splits = Vec::new();
        for (k, &(_, max_x, min_y, max_y, i)) in candidates.iter().enumerate() {
            let a = curve[i];
            let d = delta(curve[(i + 1) % n], a);
            for &(x, _, lo, hi, j) in &candidates[k + 1..] {
                if x > max_x { break; }
                if lo > max_y || hi < min_y || (i + 1) % n == j || (j + 1) % n == i { continue; }
                let b = curve[j];
                let e = delta(curve[(j + 1) % n], b);
                let den = det(d, e);
                if den == 0. { continue; }
                let t = det(delta(b, a), e) / den;
                let u = det(delta(b, a), d) / den;
                if !(0. < t && t < 1. && 0. < u && u < 1.) { continue; }
                let v = self.vertices.len();
                self.vertices.push(super::add(a, d, t));
                if splits.is_empty() { splits.resize_with(n, Vec::new); }
                splits[i].push((t, v));
                splits[j].push((u, v));
            }
        }
        if splits.is_empty() {
            self.segments.extend(edges(curve, true).map(|(a, b)| [start + a, start + b]));
            return;
        }
        // Walk the original order from the leftmost exterior vertex; alternating
        // runs between intersections are interior edges, not fill boundaries.
        let first = (1..n).fold(n - 1, |best, i| {
            let i = i - 1;
            if curve[i][0] < curve[best][0] { i } else { best }
        });
        let mut inside = false;
        for i in (first..n).chain(0..first) {
            let mut a = start + i;
            splits[i].sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            for &(_, b) in &splits[i] {
                if !inside { self.segments.push([a, b]); }
                inside = !inside;
                a = b;
            }
            if !inside { self.segments.push([a, start + (i + 1) % n]); }
        }
    }
}

fn root(roots: &mut [usize], mut x: usize) -> usize {
    while x != roots[x] {
        roots[x] = roots[roots[x]];
        x = roots[x];
    }
    x
}

fn join(roots: &mut [usize], a: usize, b: usize) {
    let (a, b) = (root(roots, a), root(roots, b));
    roots[b] = a;
}

pub(super) fn fill(curves: &[Spline], holes: bool, overlap: bool, mut triangle: impl FnMut([V2; 3])) {
    let mut graph = Graph::default();
    for curve in curves.iter().filter(|s| s.fill) { graph.append(&curve.body, overlap); }
    if graph.segments.is_empty() { return; }
    let mut roots = (0..graph.vertices.len()).collect::<Vec<_>>();
    for &[a, b] in &graph.segments { join(&mut roots, a, b); }
    if holes {
        let mut bounds = vec![[[f32::INFINITY; 2], [f32::NEG_INFINITY; 2]]; roots.len()];
        for &[a, b] in &graph.segments {
            let bb = &mut bounds[root(&mut roots, a)];
            for p in [graph.vertices[a], graph.vertices[b]] {
                for axis in 0..2 {
                    bb[0][axis] = bb[0][axis].min(p[axis]);
                    bb[1][axis] = bb[1][axis].max(p[axis]);
                }
            }
        }
        let mut boxes = bounds.into_iter().enumerate().filter(|(_, bb)| bb[0][0].is_finite()).collect::<Vec<_>>();
        boxes.sort_unstable_by(|a, b| a.1[0][0].total_cmp(&b.1[0][0]));
        for (i, &(a, [lo, hi])) in boxes.iter().enumerate() {
            for &(b, [next, end]) in &boxes[i + 1..] {
                if next[0] > hi[0] { break; }
                if next[1] <= hi[1] && end[1] >= lo[1] { join(&mut roots, a, b); }
            }
        }
    }
    let mut groups = vec![Vec::new(); roots.len()];
    for [a, b] in graph.segments { groups[root(&mut roots, a)].push([a, b]); }
    let mut indices = vec![usize::MAX; roots.len()];
    let mut ids = Vec::new();
    for group in groups.iter_mut().filter(|group| !group.is_empty()) {
        ids.clear();
        for &v in group.iter().flatten() {
            if indices[v] == usize::MAX {
                indices[v] = 0;
                ids.push(v);
            }
        }
        ids.sort_unstable_by(|&a, &b| {
            let a = graph.vertices[a];
            let b = graph.vertices[b];
            b[1].total_cmp(&a[1]).then_with(|| a[0].total_cmp(&b[0]))
        });
        let mut points = Vec::with_capacity(ids.len());
        for &id in &ids {
            let p = graph.vertices[id];
            if points.last() != Some(&p) { points.push(p); }
            indices[id] = points.len() - 1;
        }
        let local = group.iter().map(|&[a, b]| [indices[a], indices[b]]);
        sweep(&points, local, holes, &mut triangle);
        for &id in &ids { indices[id] = usize::MAX; }
    }
}

#[derive(Clone, Copy)]
struct Edge { to: usize, diagonal: bool }

fn insert(points: &[V2], outgoing: &mut [Vec<Edge>], a: usize, b: usize, diagonal: bool) -> bool {
    let (a, b) = (a.min(b), a.max(b));
    if a == b || outgoing[a].iter().any(|e| e.to == b) { return false; }
    let slope = |end| {
        let [x, y] = delta(points[end], points[a]);
        if y == 0. { 1e10 * x } else { -x / y }
    };
    let k = slope(b);
    let at = outgoing[a].partition_point(|e| slope(e.to) <= k);
    outgoing[a].insert(at, Edge { to: b, diagonal });
    true
}

fn sweep(points: &[V2], segments: impl Iterator<Item = [usize; 2]>, holes: bool, triangle: &mut impl FnMut([V2; 3])) {
    let n = points.len();
    let mut outgoing = vec![Vec::new(); n];
    let mut degree = vec![0; n];
    let mut available = vec![false; n];
    for [a, b] in segments {
        if insert(points, &mut outgoing, a, b, false) { degree[a] += 1; degree[b] += 1; }
    }
    let two_connected = degree.iter().all(|&d| d <= 2);
    let mut remaining = if holes { 2 * n } else { n.saturating_sub(2) };
    for top in 0..n {
        if outgoing[top].is_empty() { continue; }
        loop {
            outgoing[top].retain(|e| {
                if degree[top] >= 2 && degree[e.to] >= 2 { return true; }
                if degree[top] > 1 { degree[top] -= 1; }
                if degree[e.to] > 1 { degree[e.to] -= 1; }
                available[e.to] = false;
                false
            });
            if outgoing[top].is_empty() || remaining == 0 { break; }
            for e in &outgoing[top] { available[e.to] = true; }
            let a = outgoing[top][0].to;
            let Some(right) = outgoing[top].get(1).copied() else {
                outgoing[top].clear();
                available[a] = false;
                degree[a] -= 1;
                degree[top] -= 1;
                break;
            };
            let b = right.to;
            let [p, q, r] = [points[a], points[top], points[b]];
            let low = p[1].min(r[1]);
            let inside = |s| {
                [(p, q), (q, r), (r, p)].into_iter().all(|(a, b)| {
                    s != a && s != b && det(delta(b, a), delta(s, a)) <= 0.
                })
            };
            let axis = delta(p, q);
            let score = |s| {
                let d = delta(s, q);
                (d[0] * axis[0] + d[1] * axis[1]) / super::len(d)
            };
            let mut best = None;
            for i in top + 1..n {
                let s = points[i];
                if s[1] <= low { break; }
                if !available[i] && inside(s) && best.is_none_or(|k| score(s) > score(points[k])) {
                    best = Some(i);
                }
            }
            if let Some(i) = best {
                outgoing[top].insert(1, Edge { to: i, diagonal: true });
                available[i] = true;
                degree[top] += 1;
                degree[i] += 1;
                continue;
            }
            triangle([p, q, r]);
            remaining -= 1;
            let removed = if two_connected && !right.diagonal { 2 } else { 1 };
            for e in outgoing[top].drain(..removed) {
                available[e.to] = false;
                degree[top] -= 1;
                degree[e.to] -= 1;
            }
            if insert(points, &mut outgoing, a, b, true) {
                degree[a] += 1;
                degree[b] += 1;
            } else if two_connected {
                let (a, b) = (a.min(b), a.max(b));
                if let Some(i) = outgoing[a].iter().position(|e| e.to == b) {
                    outgoing[a].remove(i);
                    degree[a] -= 1;
                    degree[b] -= 1;
                }
            }
        }
    }
}

pub(super) fn raster(coverage: &mut [f32], [w, h]: [usize; 2], mut points: [V2; 3]) {
    if det(delta(points[1], points[0]), delta(points[2], points[0])) == 0. { return; }
    points.sort_unstable_by(|a, b| a[1].total_cmp(&b[1]));
    let [a, b, c] = points;
    let along = |a: V2, b: V2, y| a[0] + (b[0] - a[0]) * ((y - a[1]) / (b[1] - a[1]));
    let end = |x: f32, size: usize| (((x - 0.5).floor() as isize).saturating_add(1)).clamp(0, size as isize) as usize;
    for y in bound(a[1], h)..end(c[1], h) {
        let at = y as f32 + 0.5;
        let x1 = along(a, c, at);
        let x2 = if at < b[1] && a[1] != b[1] { along(a, b, at) }
            else if b[1] != c[1] { along(b, c, at) }
            else { b[0] };
        let lo = bound(x1.min(x2), w);
        let hi = end(x1.max(x2), w);
        if hi > lo { coverage[y * w + lo..y * w + hi].fill(1.); }
    }
}
