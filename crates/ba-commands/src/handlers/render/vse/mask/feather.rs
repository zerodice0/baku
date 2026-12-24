use super::{V2, bound, delta, det, edges, len};

fn dot(a: V2, b: V2) -> f32 {
    a[0] * b[0] + a[1] * b[1]
}
fn dot_side(a: V2, b: V2, p: V2) -> f32 {
    det(delta(b, a), delta(p, a))
}

fn intersection(a: V2, b: V2, c: V2, d: V2) -> Option<V2> {
    if (dot_side(a, c, d) > 0.) == (dot_side(b, c, d) > 0.)
        || (dot_side(a, b, c) > 0.) == (dot_side(a, b, d) > 0.)
    {
        return None;
    }
    let ab = delta(b, a);
    let cd = delta(d, c);
    let denom = det(ab, cd);
    if denom == 0. {
        return None;
    }
    let u = det(delta(c, a), cd) / denom;
    let p = [a[0] + u * ab[0], a[1] + u * ab[1]];
    let v = dot(delta(p, c), cd) / dot(cd, cd);
    ((-1e-6..=1.000001).contains(&u) && (-1e-6..=1.000001).contains(&v)).then_some(p)
}

fn expand(b: &mut [V2; 2], p: V2) {
    for (i, x) in p.into_iter().enumerate() {
        b[0][i] = b[0][i].min(x);
        b[1][i] = b[1][i].max(x);
    }
}
const EMPTY_BOUNDS: [V2; 2] = [[f32::INFINITY; 2], [f32::NEG_INFINITY; 2]];

// Blender 5.3 checks segments in spline order against a snapshot of the spatial
// index. Earlier intersections can move endpoints used by subsequent queries.
pub(super) fn collapse(points: &mut [V2], cyclic: bool) {
    let n = points.len();
    if n < 4 {
        return;
    }
    let mut bounds = EMPTY_BOUNDS;
    for &p in points.iter() {
        expand(&mut bounds, p);
    }
    let mut extent = delta(bounds[1], bounds[0]);
    for i in 0..2 {
        if extent[i] < f32::EPSILON {
            bounds[0][i] -= 0.01;
            extent[i] = 0.02;
        }
    }
    let mut max_span = 0_f32;
    for (i, j) in edges(points, cyclic) {
        let span = delta(points[i], points[j]);
        max_span = max_span
            .max((span[0] / extent[0]).abs())
            .max((span[1] / extent[1]).abs());
    }
    if max_span == 0. {
        return;
    }
    let side = ((0.9 / max_span) as usize).clamp(1, 512);
    let scale = extent.map(|x| side as f32 / x);
    let cell = |p: V2| -> [usize; 2] {
        std::array::from_fn(|i| (((p[i] - bounds[0][i]) * scale[i]) as usize).min(side - 1))
    };
    let mut bins = vec![Vec::new(); side * side];
    for (i, j) in edges(points, cyclic) {
        let [ax, ay] = cell(points[i]);
        let [bx, by] = cell(points[j]);
        bins[ay * side + ax].push((i, j));
        if (ax, ay) != (bx, by) {
            bins[by * side + bx].push((i, j));
            // 5.3 stores the first diagonal twice and queries both diagonals.
            bins[ay * side + bx].extend([(i, j); 2]);
        }
    }
    for a in 2..n {
        let b = (a + 1) % n;
        let [ax, ay] = cell(points[a]);
        let [bx, by] = cell(points[b]);
        let cells = [
            ay * side + ax,
            by * side + bx,
            ay * side + bx,
            by * side + ax,
        ];
        for &k in &cells[..if (ax, ay) == (bx, by) { 1 } else { 4 }] {
            for &(c, d) in &bins[k] {
                if c + 1 >= a {
                    break;
                }
                if b == c {
                    continue;
                }
                let Some(p) = intersection(points[a], points[b], points[c], points[d]) else {
                    continue;
                };
                let mut inside = EMPTY_BOUNDS;
                let mut outside = EMPTY_BOUNDS;
                for (i, v) in points.iter().enumerate() {
                    expand(
                        if (d..=a).contains(&i) {
                            &mut inside
                        } else {
                            &mut outside
                        },
                        *v,
                    );
                }
                let [iw, ih] = delta(inside[1], inside[0]);
                let [ow, oh] = delta(outside[1], outside[0]);
                if iw < ow || ih < oh {
                    points[d..=a].fill(p);
                } else {
                    points[..=c].fill(p);
                    if b != 0 {
                        points[b..].fill(p);
                    }
                }
            }
        }
    }
}

// Blender tests both diagonal triangles for inclusion, but interpolates the
// quad using mean-value coordinates, including concave or crossing quads.
pub(super) fn quad(coverage: &mut [f32], [w, h]: [usize; 2], points: [V2; 4]) {
    let [a, b, c, d] = points;
    let mut bounds = EMPTY_BOUNDS;
    for p in points {
        expand(&mut bounds, p);
    }
    let contains = |p, a, b, c| {
        let winding = dot_side(a, b, c);
        if winding.abs() < 1e-6 {
            return false;
        }
        [dot_side(a, b, p), dot_side(b, c, p), dot_side(c, a, p)]
            .into_iter()
            .all(|s| s * winding.signum() >= 0.)
    };
    for y in bound(bounds[0][1], h)..bound(bounds[1][1] + 1e-4, h) {
        for x in bound(bounds[0][0], w)..bound(bounds[1][0] + 1e-4, w) {
            let i = y * w + x;
            if coverage[i] >= 1. {
                continue;
            }
            let p = [x as f32 + 0.5, y as f32 + 0.5];
            if !contains(p, a, b, c) && !contains(p, a, c, d) {
                continue;
            }
            let scale = [w as f32, h as f32];
            let dirs = points.map(|v| [(v[0] - p[0]) / scale[0], (v[1] - p[1]) / scale[1]]);
            let lengths = dirs.map(len);
            coverage[i] = coverage[i].max(1. - depth(dirs, lengths));
        }
    }
}

fn depth(dirs: [V2; 4], lengths: [f32; 4]) -> f32 {
    let z = [0., 0., 1., 1.];
    if let Some(i) = lengths.iter().position(|&x| x < f32::EPSILON) {
        return z[i];
    }
    let mut tangents = [0.; 4];
    for i in 0..4 {
        let j = (i + 1) & 3;
        let area = det(dirs[i], dirs[j]);
        let dot = dot(dirs[i], dirs[j]);
        let prod = lengths[i] * lengths[j];
        if area.abs() < 1e-12 * prod && dot <= 0. {
            return (lengths[j] * z[i] + lengths[i] * z[j]) / (lengths[i] + lengths[j]);
        }
        if area != 0. {
            tangents[i] = ((prod - dot) / area).abs();
        }
    }
    let weights: [f32; 4] =
        std::array::from_fn(|i| (tangents[(i + 3) & 3] + tangents[i]) / lengths[i]);
    let sum: f32 = weights.iter().sum();
    let depth = (weights[2] + weights[3]) / sum;
    if depth.is_finite() { depth } else { 0.5 }
}
