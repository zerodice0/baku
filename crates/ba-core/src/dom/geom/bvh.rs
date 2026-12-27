//! Triangle bounding-volume hierarchy: closest points, intersections and rays.
//!
//! Everything is double precision. Distances are exact up to rounding: every query prunes
//! with bounding boxes only and decides on the triangles themselves.
//!
//! Two notions of contact are kept apart. Triangles *meet* when they share a point, which is
//! what a zero distance means. Surfaces *cross* when one passes through the other: each
//! triangle has corners strictly on both sides of the other's plane and they share a segment
//! of positive length. Touching, a shared edge or corner and coplanar overlap are meetings
//! but not crossings; [`intersects`], [`intersecting_pairs`] and [`intersection_segments`]
//! report crossings.

use super::math::{V3, add, cross, distance, dot, lerp, normalize, scale, sub};
use rayon::prelude::*;

mod boxes;
pub use boxes::BoxBvh;

const LEAF_SIZE: usize = 4;
const PARALLEL_BUILD_SIZE: usize = 16_384;

/// Ray directions for the containment vote: unrelated to each other and to the axes.
const DIRECTIONS: [V3; 7] = [
    [0.537_729_1, 0.291_613_7, 0.791_084_3],
    [-0.613_352_9, 0.741_203_1, 0.272_911_7],
    [0.303_547_1, -0.867_219_3, 0.394_872_9],
    [-0.223_106_7, -0.412_739_1, -0.883_102_9],
    [0.881_094_3, 0.127_351_9, -0.455_472_1],
    [-0.707_915_3, -0.318_297_7, 0.630_517_9],
    [0.136_172_9, 0.655_738_1, -0.742_601_3],
];

/// How close to a triangle's border (in barycentric units) a containment ray may pass
/// before its count is distrusted.
const BORDER: f64 = 1e-9;

#[derive(Clone, Copy, Debug)]
struct Node {
    min: V3,
    max: V3,
    /// A leaf holds triangles `first..second`; an inner node has children `first`, `second`.
    first: u32,
    second: u32,
    leaf: bool,
}

/// A hierarchy over a triangle soup.
#[derive(Clone, Debug)]
pub struct TriBvh {
    /// The kept triangles, leaf by leaf.
    tris: Vec<[V3; 3]>,
    /// The input index of each kept triangle.
    ids: Vec<u32>,
    /// Where each input triangle is in `tris`; `u32::MAX` for a skipped one.
    slots: Vec<u32>,
    nodes: Vec<Node>,
}

/// The closest point of a surface to a query point.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PointHit {
    /// The closest point on the surface.
    pub point: V3,
    /// Its distance from the query point.
    pub distance: f64,
    /// Index of the triangle in the list the hierarchy was built from.
    pub triangle: u32,
}

/// Where a ray meets a surface.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct RayHit {
    /// Ray parameter: `point = origin + t * dir`, a distance when `dir` has unit length.
    pub t: f64,
    /// Where the ray meets the triangle.
    pub point: V3,
    /// Index of the triangle in the list the hierarchy was built from.
    pub triangle: u32,
    /// The triangle's unit normal by its winding (not turned towards the ray).
    pub normal: V3,
}

/// The closest points of two surfaces.
#[derive(Clone, Copy, Debug, PartialEq)]
pub struct PairHit {
    /// The distance between the surfaces; 0 when they meet.
    pub distance: f64,
    /// The closest point on the first surface.
    pub point_a: V3,
    /// The closest point on the second surface.
    pub point_b: V3,
    /// Index of the first surface's triangle in the list its hierarchy was built from.
    pub tri_a: u32,
    /// Index of the second surface's triangle in the list its hierarchy was built from.
    pub tri_b: u32,
}

fn dist2(a: V3, b: V3) -> f64 {
    let d = sub(a, b);
    dot(d, d)
}

fn tri_bounds(tri: &[V3; 3]) -> (V3, V3) {
    let (mut min, mut max) = (tri[0], tri[0]);
    for p in &tri[1..] {
        for i in 0..3 {
            min[i] = min[i].min(p[i]);
            max[i] = max[i].max(p[i]);
        }
    }
    (min, max)
}

fn point_box_dist2(p: V3, min: V3, max: V3) -> f64 {
    (0..3)
        .map(|i| {
            let d = (min[i] - p[i]).max(p[i] - max[i]).max(0.0);
            d * d
        })
        .sum()
}

fn box_box_dist2(a: (V3, V3), b: (V3, V3)) -> f64 {
    (0..3)
        .map(|i| {
            let d = (b.0[i] - a.1[i]).max(a.0[i] - b.1[i]).max(0.0);
            d * d
        })
        .sum()
}

fn boxes_touch(a: (V3, V3), b: (V3, V3)) -> bool {
    (0..3).all(|i| a.0[i] <= b.1[i] && b.0[i] <= a.1[i])
}

/// The range of ray parameters within `0..=t_max` inside a box, widened by a rounding
/// margin so that a hit on the box's own boundary is never lost.
fn ray_box(origin: V3, dir: V3, t_max: f64, min: V3, max: V3) -> Option<f64> {
    let (mut t0, mut t1) = (0.0f64, t_max);
    for i in 0..3 {
        if dir[i] == 0.0 {
            if origin[i] < min[i] || origin[i] > max[i] {
                return None;
            }
            continue;
        }
        let (a, b) = ((min[i] - origin[i]) / dir[i], (max[i] - origin[i]) / dir[i]);
        let (near, far) = if a <= b { (a, b) } else { (b, a) };
        let margin = 1e-12 * (1.0 + near.abs().max(far.abs()));
        t0 = t0.max(near - margin);
        t1 = t1.min(far + margin);
        if t0 > t1 {
            return None;
        }
    }
    Some(t0)
}

/// The largest coordinate of `points`, sign aside.
fn magnitude(points: &[V3]) -> f64 {
    points
        .iter()
        .flatten()
        .fold(0.0, |most: f64, x| most.max(x.abs()))
}

/// Coordinates of these magnitudes can be squared, and the squares multiplied, as the
/// distance arithmetic does, without overflowing or underflowing.
const SQUARABLE: std::ops::Range<f64> = 1e-50..1e50;

/// The factor that brings coordinates of magnitude `extent` near one, when they are too
/// large or too small to square: a power of two, which scales without rounding. `None`
/// when they can be squared as they are, or cannot be scaled at all.
fn rescale(extent: f64) -> Option<f64> {
    if extent == 0.0 || !extent.is_finite() || SQUARABLE.contains(&extent) {
        return None;
    }
    // Within the exponents whose power of two and its inverse are both finite.
    let exponent = extent.log2().floor().clamp(-1022.0, 1023.0) as i32;
    Some(2f64.powi(-exponent))
}

/// Whether a triangle has area: a normal that is not zero. The normal of a triangle too
/// small to square is taken with its edges at a magnitude of one.
fn has_area(tri: &[V3; 3]) -> bool {
    let (ab, ac) = (sub(tri[1], tri[0]), sub(tri[2], tri[0]));
    let normal = cross(ab, ac);
    if dot(normal, normal) > 0.0 {
        return true;
    }
    let m = magnitude(&[ab, ac]);
    m > 0.0 && {
        let normal = cross(ab.map(|x| x / m), ac.map(|x| x / m));
        dot(normal, normal) > 0.0
    }
}

// The arithmetic below multiplies coordinates, up to five of them. Every entry point
// brings coordinates that cannot be multiplied into the range where they can ([`rescale`])
// and answers in the caller's units; the `plain_` functions do the arithmetic and call
// only each other, so that one query is worked at one scale.

fn scaled_tri(tri: &[V3; 3], k: f64) -> [V3; 3] {
    tri.map(|corner| scale(corner, k))
}

/// The point of segment `a`-`b` closest to `p`.
pub fn closest_point_on_segment(p: V3, a: V3, b: V3) -> V3 {
    match rescale(magnitude(&[p, a, b])) {
        None => plain_point_on_segment(p, a, b),
        Some(k) => scale(
            plain_point_on_segment(scale(p, k), scale(a, k), scale(b, k)),
            1.0 / k,
        ),
    }
}

fn plain_point_on_segment(p: V3, a: V3, b: V3) -> V3 {
    let ab = sub(b, a);
    let len2 = dot(ab, ab);
    if len2 > 0.0 {
        lerp(a, b, (dot(sub(p, a), ab) / len2).clamp(0.0, 1.0))
    } else {
        a
    }
}

/// Below this squared sine of the corner angle at the first corner, a triangle is thin: the
/// area terms that sort a point into the regions of [`closest_point_on_triangle`] are small
/// differences of large products and lose their digits.
const THIN: f64 = 1e-6;

/// Below this squared sine, a thin triangle has no normal to speak of and is its edges.
const FLAT: f64 = 1e-16;

/// The closest point of a thin triangle with normal `n`. A point over the inside is dropped
/// along the normal, whose direction survives where the region tests do not; any other
/// point, and every point of a triangle too flat for a normal, is closest to an edge. The
/// answer is off by no more than about 1e-8 of the triangle's size.
fn plain_point_on_thin_triangle(p: V3, tri: [V3; 3], n: V3) -> V3 {
    let [a, b, c] = tri;
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let nn = dot(n, n);
    if nn > FLAT * dot(ab, ab) * dot(ac, ac) {
        let (wb, wc) = (dot(cross(ap, ac), n) / nn, dot(cross(ab, ap), n) / nn);
        if wb >= 0.0 && wc >= 0.0 && wb + wc <= 1.0 {
            return add(a, add(scale(ab, wb), scale(ac, wc)));
        }
    }
    let mut best = (f64::INFINITY, a);
    for (s, e) in [(a, b), (b, c), (c, a)] {
        let q = plain_point_on_segment(p, s, e);
        let d = dist2(p, q);
        if d < best.0 {
            best = (d, q);
        }
    }
    best.1
}

/// The point of a triangle closest to `p`. A triangle with corners on one line, or within
/// rounding of one, is treated as its edges.
pub fn closest_point_on_triangle(p: V3, tri: [V3; 3]) -> V3 {
    match rescale(magnitude(&[p, tri[0], tri[1], tri[2]])) {
        None => plain_point_on_triangle(p, tri),
        Some(k) => scale(
            plain_point_on_triangle(scale(p, k), scaled_tri(&tri, k)),
            1.0 / k,
        ),
    }
}

fn plain_point_on_triangle(p: V3, tri: [V3; 3]) -> V3 {
    let [a, b, c] = tri;
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let n = cross(ab, ac);
    // A normal that is not a number is not wide either.
    let wide = dot(n, n) > THIN * dot(ab, ab) * dot(ac, ac);
    if !wide {
        return plain_point_on_thin_triangle(p, tri, n);
    }
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vc = d1 * d4 - d3 * d2;
    let vb = d5 * d2 - d1 * d6;
    let va = d3 * d6 - d5 * d4;
    let q = if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        lerp(a, b, d1 / (d1 - d3))
    } else if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        lerp(a, c, d2 / (d2 - d6))
    } else if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        lerp(b, c, (d4 - d3) / ((d4 - d3) + (d5 - d6)))
    } else {
        let sum = va + vb + vc;
        add(a, add(scale(ab, vb / sum), scale(ac, vc / sum)))
    };
    if q.iter().all(|x| x.is_finite()) {
        return q;
    }
    plain_point_on_thin_triangle(p, tri, [0.0; 3])
}

/// The closest points of segments `p1`-`q1` and `p2`-`q2`, one on each.
pub fn segment_segment_closest(p1: V3, q1: V3, p2: V3, q2: V3) -> (V3, V3) {
    match rescale(magnitude(&[p1, q1, p2, q2])) {
        None => plain_segment_pair(p1, q1, p2, q2),
        Some(k) => {
            let (on_first, on_second) =
                plain_segment_pair(scale(p1, k), scale(q1, k), scale(p2, k), scale(q2, k));
            (scale(on_first, 1.0 / k), scale(on_second, 1.0 / k))
        }
    }
}

fn plain_segment_pair(p1: V3, q1: V3, p2: V3, q2: V3) -> (V3, V3) {
    let (d1, d2, r) = (sub(q1, p1), sub(q2, p2), sub(p1, p2));
    let (a, e, f) = (dot(d1, d1), dot(d2, d2), dot(d2, r));
    if a <= 0.0 && e <= 0.0 {
        return (p1, p2);
    }
    if a <= 0.0 {
        return (p1, lerp(p2, q2, (f / e).clamp(0.0, 1.0)));
    }
    let c = dot(d1, r);
    if e <= 0.0 {
        return (lerp(p1, q1, (-c / a).clamp(0.0, 1.0)), p2);
    }
    let b = dot(d1, d2);
    let denom = a * e - b * b;
    let mut s = if denom > 0.0 {
        ((b * f - c * e) / denom).clamp(0.0, 1.0)
    } else {
        0.0
    };
    let mut t = ((b * s + f) / e).clamp(0.0, 1.0);
    // Each point is then moved to the closest point to the other, which settles the clamped
    // cases and takes the cancellation out of nearly parallel ones.
    for _ in 0..2 {
        s = ((b * t - c) / a).clamp(0.0, 1.0);
        t = ((b * s + f) / e).clamp(0.0, 1.0);
    }
    (lerp(p1, q1, s), lerp(p2, q2, t))
}

/// Möller-Trumbore without the range checks: the ray parameter and the barycentric weights
/// of the second and third corner where the ray's line meets the triangle's plane.
fn ray_plane(origin: V3, dir: V3, tri: &[V3; 3]) -> Option<(f64, f64, f64)> {
    let place = rescale(magnitude(&[origin, tri[0], tri[1], tri[2]]));
    let aim = rescale(magnitude(&[dir]));
    if place.is_none() && aim.is_none() {
        return plain_ray_plane(origin, dir, tri);
    }
    // The places and the direction are scaled apart: the weights are those of the scaled
    // ray, and its parameter counts scaled directions along scaled places.
    let (places, aims) = (place.unwrap_or(1.0), aim.unwrap_or(1.0));
    let (t, u, v) = plain_ray_plane(
        scale(origin, places),
        scale(dir, aims),
        &scaled_tri(tri, places),
    )?;
    Some((t * aims / places, u, v))
}

fn sweep_triangle(origin: V3, dir: V3, tri: [V3; 3], radius: f64, limit: f64) -> Option<f64> {
    let mut normal = unit_normal(&tri);
    let mut slope = dot(normal, dir);
    if slope > 0.0 {
        normal = scale(normal, -1.0);
        slope = -slope;
    }
    let plane = dot(sub(origin, tri[0]), normal);
    if slope.abs() < 1e-14 {
        if plane.abs() >= radius { return None; }
    } else {
        let t = ((radius - plane) / slope).max(0.0);
        if (-radius - plane) / slope < 0.0 || t > limit { return None; }
        let contact = sub(add(origin, scale(dir, t)), scale(normal, radius));
        let a = sub(tri[1], tri[0]);
        let b = sub(tri[2], tri[0]);
        let c = sub(contact, tri[0]);
        let aa = dot(a, a);
        let ab = dot(a, b);
        let bb = dot(b, b);
        let ca = dot(c, a);
        let cb = dot(c, b);
        let u = ca * bb - cb * ab;
        let v = cb * aa - ca * ab;
        if u >= 0.0 && v >= 0.0 && u + v <= aa * bb - ab * ab { return Some(t); }
    }

    let rr = radius * radius;
    let roots = |a: f64, h: f64, c: f64, best: f64| {
        let d = h * h - a * c;
        if a == 0.0 || d < 0.0 { return None; }
        let d = d.sqrt();
        [(-h - d) / a, (-h + d) / a].into_iter().find(|&t| t > 0.0 && t <= best)
    };
    let mut best = limit;
    let mut found = false;
    let vv = dot(dir, dir);
    for (i, vertex) in tri.into_iter().enumerate() {
        let p = sub(origin, vertex);
        if let Some(t) = roots(vv, dot(dir, p), dot(p, p) - rr, best) {
            (best, found) = (t, true);
        }
        let edge = sub(tri[(i + 1) % 3], vertex);
        let ee = dot(edge, edge);
        if ee == 0.0 { continue; }
        let ve = dot(dir, edge);
        let pe = dot(p, edge);
        let u = sub(dir, scale(edge, ve / ee));
        let w = sub(p, scale(edge, pe / ee));
        if let Some(t) = roots(dot(u, u), dot(u, w), dot(w, w) - rr, best)
            && (0.0..=ee).contains(&(pe + t * ve))
        {
            (best, found) = (t, true);
        }
    }
    found.then_some(best)
}

fn plain_ray_plane(origin: V3, dir: V3, tri: &[V3; 3]) -> Option<(f64, f64, f64)> {
    let (e1, e2) = (sub(tri[1], tri[0]), sub(tri[2], tri[0]));
    let h = cross(dir, e2);
    let det = dot(e1, h);
    let parallel = 1e-30 * dot(e1, e1) * dot(e2, e2) * dot(dir, dir);
    if det * det <= parallel || !det.is_finite() {
        return None;
    }
    let s = sub(origin, tri[0]);
    let q = cross(s, e1);
    Some((dot(e2, q) / det, dot(s, h) / det, dot(dir, q) / det))
}

/// Where the ray `origin + t * dir`, `t >= 0`, meets a triangle: `(t, u, v)` with `u` and
/// `v` the barycentric weights of the second and third corner. Both faces are hit, borders
/// included; a ray parallel to the triangle misses.
pub fn ray_triangle(origin: V3, dir: V3, tri: [V3; 3]) -> Option<(f64, f64, f64)> {
    ray_plane(origin, dir, &tri)
        .filter(|&(t, u, v)| t >= 0.0 && u >= 0.0 && v >= 0.0 && u + v <= 1.0)
}

/// The part of a triangle lying in the plane of `other`, whose normal is `n`, as a segment
/// (a point when only a corner is in the plane), and whether the triangle has corners
/// strictly on both sides. `None` when the triangle misses the plane or lies in it. A corner
/// the two triangles share is in the plane whatever rounding says, so that neighbours in one
/// mesh meet along their common edge or corner and nowhere else.
fn plane_cut(tri: &[V3; 3], other: &[V3; 3], n: V3) -> Option<([V3; 2], bool)> {
    let d = tri.map(|p| {
        if other.contains(&p) {
            0.0
        } else {
            dot(n, sub(p, other[0]))
        }
    });
    let above = d.iter().any(|&x| x > 0.0);
    let below = d.iter().any(|&x| x < 0.0);
    let on = d.iter().filter(|&&x| x == 0.0).count();
    if on == 3 || (on == 0 && !(above && below)) {
        return None;
    }
    let mut points = [[0.0; 3]; 2];
    let mut count = 0;
    for i in 0..3 {
        let j = (i + 1) % 3;
        let point = if d[i] == 0.0 {
            tri[i]
        } else if d[j] != 0.0 && (d[i] > 0.0) != (d[j] > 0.0) {
            lerp(tri[i], tri[j], d[i] / (d[i] - d[j]))
        } else {
            continue;
        };
        if count < 2 {
            points[count] = point;
            count += 1;
        }
    }
    match count {
        0 => None,
        1 => Some(([points[0], points[0]], false)),
        _ => Some((points, above && below)),
    }
}

/// The factor for a pair of triangles ([`rescale`]).
fn rescale_pair(a: &[V3; 3], b: &[V3; 3]) -> Option<f64> {
    rescale(magnitude(&[a[0], a[1], a[2], b[0], b[1], b[2]]))
}

/// The segment two triangles share and whether they cross there.
fn contact(a: &[V3; 3], b: &[V3; 3]) -> Option<([V3; 2], bool)> {
    match rescale_pair(a, b) {
        None => plain_contact(a, b),
        Some(k) => {
            let (segment, crossing) = plain_contact(&scaled_tri(a, k), &scaled_tri(b, k))?;
            Some((segment.map(|end| scale(end, 1.0 / k)), crossing))
        }
    }
}

fn plain_contact(a: &[V3; 3], b: &[V3; 3]) -> Option<([V3; 2], bool)> {
    let na = cross(sub(a[1], a[0]), sub(a[2], a[0]));
    let nb = cross(sub(b[1], b[0]), sub(b[2], b[0]));
    let (in_b, a_straddles) = plane_cut(a, b, nb)?;
    let (in_a, b_straddles) = plane_cut(b, a, na)?;
    let line = cross(na, nb);
    if line == [0.0; 3] {
        return None;
    }
    let along = |p: V3| dot(line, sub(p, in_b[0]));
    let ordered = |[p, q]: [V3; 2]| if along(p) <= along(q) { [p, q] } else { [q, p] };
    let ([a0, a1], [b0, b1]) = (ordered(in_b), ordered(in_a));
    let lo = if along(a0) >= along(b0) { a0 } else { b0 };
    let hi = if along(a1) <= along(b1) { a1 } else { b1 };
    let (t0, t1) = (along(lo), along(hi));
    if t0 > t1 || t0.is_nan() || t1.is_nan() {
        return None;
    }
    Some(([lo, hi], a_straddles && b_straddles && t1 > t0))
}

/// The segment two triangles share where their planes cross, touching included: the ends
/// coincide when they meet in a single point. `None` for triangles that do not meet and for
/// coplanar or parallel ones, whose overlap is not a segment. A corner is on the side of a
/// plane its signed distance says, without a tolerance: in the plane only at exactly zero,
/// or when it is a corner of the other triangle too.
pub fn tri_tri_intersection(a: [V3; 3], b: [V3; 3]) -> Option<[V3; 2]> {
    contact(&a, &b).map(|(segment, _)| segment)
}

/// The segment along which two triangles cross: as [`tri_tri_intersection`], but `None`
/// unless each triangle has corners strictly on both sides of the other's plane and the
/// segment has length.
pub fn tri_tri_crossing(a: [V3; 3], b: [V3; 3]) -> Option<[V3; 2]> {
    contact(&a, &b)
        .filter(|&(_, crossing)| crossing)
        .map(|(segment, _)| segment)
}

/// The distance between two triangles and a closest point on each. Triangles that meet are
/// at distance 0 with both points at one shared point; otherwise the minimum is taken over
/// the six corner-triangle and nine edge-edge pairs, where it always lies. Coplanar
/// overlapping triangles come out at rounding distance of zero.
pub fn tri_tri_distance(a: [V3; 3], b: [V3; 3]) -> (f64, V3, V3) {
    match rescale_pair(&a, &b) {
        None => plain_tri_tri_distance(a, b),
        Some(k) => {
            let (distance, on_a, on_b) =
                plain_tri_tri_distance(scaled_tri(&a, k), scaled_tri(&b, k));
            (distance / k, scale(on_a, 1.0 / k), scale(on_b, 1.0 / k))
        }
    }
}

fn plain_tri_tri_distance(a: [V3; 3], b: [V3; 3]) -> (f64, V3, V3) {
    if let Some(([p, q], _)) = plain_contact(&a, &b) {
        let shared = lerp(p, q, 0.5);
        return (0.0, shared, shared);
    }
    let mut best = (f64::INFINITY, a[0], b[0]);
    let mut consider = |pa: V3, pb: V3| {
        let d = dist2(pa, pb);
        if d < best.0 {
            best = (d, pa, pb);
        }
    };
    for i in 0..3 {
        consider(a[i], plain_point_on_triangle(a[i], b));
        consider(plain_point_on_triangle(b[i], a), b[i]);
    }
    for i in 0..3 {
        for j in 0..3 {
            let (pa, pb) = plain_segment_pair(a[i], a[(i + 1) % 3], b[j], b[(j + 1) % 3]);
            consider(pa, pb);
        }
    }
    (best.0.sqrt(), best.1, best.2)
}

/// The unit normal of a triangle by its winding. Edges whose product is not a number, or
/// is nothing, are taken at a magnitude of one.
fn unit_normal(tri: &[V3; 3]) -> V3 {
    let (ab, ac) = (sub(tri[1], tri[0]), sub(tri[2], tri[0]));
    let normal = cross(ab, ac);
    let m = magnitude(&[ab, ac]);
    let usable = normal != [0.0; 3] && normal.iter().all(|x| x.is_finite());
    if usable || m == 0.0 || !m.is_finite() {
        return normalize(normal);
    }
    normalize(cross(ab.map(|x| x / m), ac.map(|x| x / m)))
}

impl TriBvh {
    /// Builds the hierarchy over `triangles`, which index `positions`. Triangles with an
    /// index out of range, a non-finite corner or no area are left out; hits still name
    /// triangles by their index in `triangles`.
    pub fn build(positions: &[V3], triangles: &[[u32; 3]]) -> Self {
        Self::build_from(|v| positions.get(v).copied(), triangles)
    }

    /// Build from a mesh's native coordinates without materializing a double-precision vertex column.
    pub fn build_f32(positions: &[[f32; 3]], triangles: &[[u32; 3]]) -> Self {
        Self::build_from(|v| positions.get(v).map(|p| p.map(f64::from)), triangles)
    }

    fn build_from(point: impl Fn(usize) -> Option<V3> + Sync, triangles: &[[u32; 3]]) -> Self {
        let keep = |(i, triangle): (usize, &[u32; 3])| {
            let [Some(a), Some(b), Some(c)] = triangle.map(|v| point(v as usize)) else {
                return None;
            };
            let tri = [a, b, c];
            (tri.iter().flatten().all(|x| x.is_finite()) && has_area(&tri)).then_some((i as u32, tri))
        };
        let parallel = triangles.len() >= PARALLEL_BUILD_SIZE;
        let kept: Vec<_> = if parallel {
            triangles.par_iter().with_min_len(PARALLEL_BUILD_SIZE).enumerate().filter_map(keep).collect()
        } else {
            triangles.iter().enumerate().filter_map(keep).collect()
        };
        let centroid = |&(_, [a, b, c]): &(u32, [V3; 3])| scale(add(add(a, b), c), 1.0 / 3.0);
        let centroids: Vec<_> = if parallel {
            kept.par_iter().with_min_len(PARALLEL_BUILD_SIZE).map(centroid).collect()
        } else {
            kept.iter().map(centroid).collect()
        };
        let mut order: Vec<u32> = (0..kept.len() as u32).collect();
        let mut nodes = vec![Node {
            min: [0.; 3], max: [0.; 3], first: 0, second: 0, leaf: true,
        }; build_node_count(kept.len())];
        if !kept.is_empty() {
            split(&mut nodes, &mut order, 0, 0, &kept, &centroids);
        }
        let (ids, tris): (Vec<_>, Vec<_>) = if parallel {
            order.par_iter().with_min_len(PARALLEL_BUILD_SIZE).map(|&i| kept[i as usize]).unzip()
        } else {
            order.iter().map(|&i| kept[i as usize]).unzip()
        };
        let mut slots = vec![u32::MAX; triangles.len()];
        for (slot, &id) in ids.iter().enumerate() {
            slots[id as usize] = slot as u32;
        }
        Self { tris, ids, slots, nodes }
    }

    /// The same hierarchy with every coordinate multiplied by `k`.
    fn scaled(&self, k: f64) -> Self {
        Self {
            tris: self
                .tris
                .iter()
                .map(|tri| tri.map(|corner| scale(corner, k)))
                .collect(),
            ids: self.ids.clone(),
            slots: self.slots.clone(),
            nodes: self
                .nodes
                .iter()
                .map(|node| Node {
                    min: scale(node.min, k),
                    max: scale(node.max, k),
                    ..*node
                })
                .collect(),
        }
    }

    /// The number of triangles kept.
    pub fn len(&self) -> usize {
        self.tris.len()
    }

    /// Whether no triangle was kept.
    pub fn is_empty(&self) -> bool {
        self.tris.is_empty()
    }

    /// The bounding box of the kept triangles.
    pub fn bounds(&self) -> Option<(V3, V3)> {
        self.nodes.first().map(|root| (root.min, root.max))
    }

    /// Preorder nodes with the escape index for a stackless traversal, then
    /// the optional range in [`Self::leaf_triangles`] for leaves.
    pub(crate) fn visit_linear_nodes(&self, mut visit: impl FnMut(V3,V3,u32,Option<std::ops::Range<u32>>)) {
        fn walk(bvh: &TriBvh,index: u32,escape: u32,visit: &mut impl FnMut(V3,V3,u32,Option<std::ops::Range<u32>>)) {
            let node = bvh.nodes[index as usize];
            visit(node.min,node.max,escape,node.leaf.then_some(node.first..node.second));
            if !node.leaf {
                walk(bvh,node.first,node.second,visit);
                walk(bvh,node.second,escape,visit);
            }
        }
        if !self.nodes.is_empty() { walk(self,0,self.nodes.len() as u32,&mut visit); }
    }

    pub(crate) fn leaf_triangles(&self) -> &[[V3;3]] { &self.tris }

    /// Visit the triangles in nodes not rejected by a conservative bounds test.
    pub fn visit_bounds(
        &self, mut accepts: impl FnMut(V3,V3)->bool, mut visit: impl FnMut(u32,&[V3;3]),
    ) {
        if self.nodes.is_empty() {return;}
        fn walk(
            bvh:&TriBvh,index:usize,
            accepts:&mut impl FnMut(V3,V3)->bool,visit:&mut impl FnMut(u32,&[V3;3]),
        ) {
            let n=bvh.nodes[index];
            if !accepts(n.min,n.max) {return;}
            if n.leaf {
                for slot in n.first as usize..n.second as usize {visit(bvh.ids[slot],&bvh.tris[slot]);}
            }else{
                walk(bvh,n.first as usize,accepts,visit);
                walk(bvh,n.second as usize,accepts,visit);
            }
        }
        walk(self,0,&mut accepts,&mut visit);
    }

    /// Visits triangles that meet a ball in the hierarchy's coordinate space.
    pub fn visit_radius(&self, point:V3, radius:f64, mut visit:impl FnMut(u32,&[V3;3])) {
        let r2=radius*radius;
        self.visit_bounds(|a,b|point_box_dist2(point,a,b)<=r2,|i,tri|{
            if dist2(point,closest_point_on_triangle(point,*tri))<=r2 {visit(i,tri);}
        });
    }

    /// The corners of input triangle `i`; `None` when it was left out.
    pub fn triangle(&self, i: u32) -> Option<[V3; 3]> {
        let slot = *self.slots.get(i as usize)?;
        self.tris.get(slot as usize).copied()
    }

    fn node_box(&self, node: u32) -> (V3, V3) {
        let node = &self.nodes[node as usize];
        (node.min, node.max)
    }

    /// The point of the surface closest to `p`; `None` for an empty hierarchy.
    pub fn closest_point(&self, p: V3) -> Option<PointHit> {
        let root = self.nodes.first()?;
        match rescale(magnitude(&[p, root.min, root.max])) {
            None => self.closest_point_at(p, |corner| corner),
            Some(k) => {
                let hit = self.closest_point_at(scale(p, k), |corner| scale(corner, k))?;
                Some(PointHit {
                    point: scale(hit.point, 1.0 / k),
                    distance: hit.distance / k,
                    triangle: hit.triangle,
                })
            }
        }
    }

    /// [`closest_point`](Self::closest_point) with every corner of the hierarchy read
    /// through `at`.
    fn closest_point_at(&self, p: V3, at: impl Fn(V3) -> V3) -> Option<PointHit> {
        let root = self.nodes.first()?;
        let mut best = (f64::INFINITY, [0.0; 3], 0usize);
        let mut stack = vec![(0u32, point_box_dist2(p, at(root.min), at(root.max)))];
        while let Some((index, bound)) = stack.pop() {
            if bound >= best.0 {
                continue;
            }
            let node = &self.nodes[index as usize];
            if node.leaf {
                let (first, end) = (node.first as usize, node.second as usize);
                for (slot, tri) in self.tris.iter().enumerate().take(end).skip(first) {
                    let q = closest_point_on_triangle(p, tri.map(&at));
                    let d = dist2(p, q);
                    if d < best.0 {
                        best = (d, q, slot);
                    }
                }
                continue;
            }
            let mut children = [node.first, node.second].map(|child| {
                let (min, max) = self.node_box(child);
                (child, point_box_dist2(p, at(min), at(max)))
            });
            if children[0].1 < children[1].1 {
                children.swap(0, 1);
            }
            stack.extend(children);
        }
        best.0.is_finite().then(|| PointHit {
            point: best.1,
            distance: best.0.sqrt(),
            triangle: self.ids[best.2],
        })
    }

    /// Calls `visit` with the slot of every triangle whose box the ray reaches within
    /// `limit()`, nearer boxes first.
    fn along_ray(
        &self,
        origin: V3,
        dir: V3,
        radius: f64,
        limit: &impl Fn() -> f64,
        visit: &mut impl FnMut(usize),
    ) {
        let Some(root) = self.nodes.first() else {
            return;
        };
        let bounds = |min: V3, max: V3| {
            ray_box(origin, dir, limit(), min.map(|v| v - radius), max.map(|v| v + radius))
        };
        let Some(enter) = bounds(root.min, root.max) else {
            return;
        };
        // The builder halves each range and gives each node a u32 index, so no
        // ray can have more than 32 pending nodes.
        let mut stack = [(0u32, enter); u32::BITS as usize];
        let mut depth = 1;
        while depth != 0 {
            depth -= 1;
            let (index, enter) = stack[depth];
            if enter > limit() {
                continue;
            }
            let node = &self.nodes[index as usize];
            if node.leaf {
                (node.first as usize..node.second as usize).for_each(&mut *visit);
                continue;
            }
            let mut children = [node.first, node.second].map(|child| {
                let (min, max) = self.node_box(child);
                (child, bounds(min, max))
            });
            if children[0].1 < children[1].1 {
                children.swap(0, 1);
            }
            for (child, enter) in children {
                if let Some(enter) = enter {
                    stack[depth] = (child, enter);
                    depth += 1;
                }
            }
        }
    }

    fn ray_hit(&self, origin: V3, dir: V3, slot: usize, t: f64) -> RayHit {
        RayHit {
            t,
            point: add(origin, scale(dir, t)),
            triangle: self.ids[slot],
            normal: unit_normal(&self.tris[slot]),
        }
    }

    /// The first triangle the ray `origin + t * dir` meets with `0 <= t <= t_max`. Both
    /// faces are hit; of several triangles at the same `t` the lowest index is reported.
    pub fn raycast(&self, origin: V3, dir: V3, t_max: f64) -> Option<RayHit> {
        self.raycast_where(origin,dir,t_max,|_|true)
    }

    pub fn raycast_where(
        &self,origin:V3,dir:V3,t_max:f64,accept:impl Fn(u32)->bool,
    )->Option<RayHit> {
        self.raycast_with(origin, dir, t_max, 0.0,
            |tri| ray_triangle(origin, dir, tri).map(|(t, _, _)| t), accept)
    }

    pub(crate) fn raycast_with(
        &self, origin: V3, dir: V3, t_max: f64, slack: f64,
        intersect: impl Fn([V3; 3]) -> Option<f64>, accept: impl Fn(u32) -> bool,
    ) -> Option<RayHit> {
        let best = std::cell::Cell::new((t_max, usize::MAX));
        self.along_ray(origin, dir, slack, &|| best.get().0, &mut |slot| {
            if let Some(t) = intersect(self.tris[slot]) {
                let (limit, held) = best.get();
                let first = held == usize::MAX || self.ids[slot] < self.ids[held];
                if (t < limit || (t == limit && first)) && accept(self.ids[slot]) {
                    best.set((t, slot));
                }
            }
        });
        let (t, slot) = best.get();
        (slot != usize::MAX).then(|| self.ray_hit(origin, dir, slot, t))
    }

    /// Earliest contact of a sphere swept along the ray; `point` is its center at contact.
    pub(crate) fn raycast_sphere(&self, origin: V3, dir: V3, radius: f64, t_max: f64) -> Option<RayHit> {
        let best = std::cell::Cell::new((t_max, usize::MAX));
        self.along_ray(origin, dir, radius, &|| best.get().0, &mut |slot| {
            let (limit, held) = best.get();
            if let Some(t) = sweep_triangle(origin, dir, self.tris[slot], radius, limit)
                && (t < limit || held == usize::MAX || self.ids[slot] < self.ids[held])
            {
                best.set((t, slot));
            }
        });
        let (t, slot) = best.get();
        (slot != usize::MAX).then(|| self.ray_hit(origin, dir, slot, t))
    }

    /// Whether the open ray segment meets a front-facing triangle.
    pub(in crate::dom) fn raycast_front(&self, origin: V3, dir: V3, t_max: f64) -> bool {
        let hit = std::cell::Cell::new(false);
        self.along_ray(origin, dir, 0.0, &|| if hit.get() { 0. } else { t_max }, &mut |slot| {
            if !hit.get()
                && ray_triangle(origin, dir, self.tris[slot]).is_some_and(|(t, _, _)| t < t_max)
                && unit_normal(&self.tris[slot]).iter().zip(dir).map(|(a, b)| a * b).sum::<f64>() < -1e-5
            {
                hit.set(true);
            }
        });
        hit.get()
    }

    /// Test eligible triangles without collecting or sorting intersections.
    pub(crate) fn any_hit_where(&self, origin: V3, dir: V3, t_max: f64, visible: impl Fn(u32) -> bool) -> bool {
        let hit = std::cell::Cell::new(false);
        self.along_ray(origin,dir,0.,&|| if hit.get() { 0. } else { t_max },&mut |slot| {
            if !hit.get() && visible(self.ids[slot])
                && ray_triangle(origin,dir,self.tris[slot]).is_some_and(|(t,_,_)| t < t_max)
            {
                hit.set(true);
            }
        });
        hit.get()
    }

    /// Every triangle the ray meets with `0 <= t <= t_max`, nearest first. A ray through a
    /// shared edge or corner reports each triangle it touches.
    pub fn raycast_all(&self, origin: V3, dir: V3, t_max: f64) -> Vec<RayHit> {
        let mut hits = Vec::new();
        self.along_ray(origin, dir, 0.0, &|| t_max, &mut |slot| {
            if let Some((t, _, _)) = ray_triangle(origin, dir, self.tris[slot])
                && t <= t_max
            {
                hits.push(self.ray_hit(origin, dir, slot, t));
            }
        });
        hits.sort_by(|a, b| a.t.total_cmp(&b.t).then(a.triangle.cmp(&b.triangle)));
        hits
    }

    /// How many triangles a ray from `origin` passes through, and whether the count can be
    /// trusted: it cannot when the ray starts on a triangle, runs along one or passes
    /// through a border, where a crossing may be counted twice or not at all.
    fn crossings(&self, origin: V3, dir: V3) -> (usize, bool) {
        let (mut count, mut clean) = (0usize, true);
        let (min, max) = self.bounds().unwrap_or(([0.0; 3], [0.0; 3]));
        // The margin at the start of the ray is told against the surface's reach where
        // that is of a magnitude of one.
        let k = rescale(magnitude(&[origin, min, max])).unwrap_or(1.0);
        let start = BORDER * (1.0 + distance(min, max) * k) / k;
        self.along_ray(origin, dir, 0.0, &|| f64::INFINITY, &mut |slot| {
            let Some((t, u, v)) = ray_plane(origin, dir, &self.tris[slot]) else {
                clean = false;
                return;
            };
            let inside = u.min(v).min(1.0 - u - v);
            if inside < -BORDER || t < -start {
                return;
            }
            if inside <= BORDER || t <= start {
                clean = false;
            }
            if inside >= 0.0 && t >= 0.0 {
                count += 1;
            }
        });
        (count, clean)
    }

    /// Whether `p` is inside a closed surface, by the parity of the triangles a ray from `p`
    /// passes through. Rays in a few fixed directions vote, those that graze an edge or a
    /// corner only when no other is left, so shared edges are not counted twice. A point on
    /// the surface itself, or a surface with holes, has no dependable answer.
    pub fn contains(&self, p: V3) -> bool {
        let Some((min, max)) = self.bounds() else {
            return false;
        };
        if (0..3).any(|i| p[i] < min[i] || p[i] > max[i]) {
            return false;
        }
        let (mut trusted, mut doubtful) = ([0usize; 2], [0usize; 2]);
        for dir in DIRECTIONS {
            let (count, clean) = self.crossings(p, dir);
            let votes = if clean { &mut trusted } else { &mut doubtful };
            votes[count % 2] += 1;
            if trusted[0] + trusted[1] == 3 {
                break;
            }
        }
        let votes = if trusted[0] + trusted[1] > 0 {
            trusted
        } else {
            doubtful
        };
        votes[1] > votes[0]
    }
}

fn build_node_count(n: usize) -> usize {
    if n <= LEAF_SIZE { return usize::from(n != 0); }
    // At the last complete level, balanced groups contain at most twice the
    // leaf capacity. Each group above that capacity produces two leaves.
    let groups = 1 << ((n - 1) / LEAF_SIZE).ilog2();
    let leaves = groups + (n - groups * LEAF_SIZE).min(groups);
    2 * leaves - 1
}

fn split(
    nodes: &mut [Node],
    order: &mut [u32],
    head: usize,
    first_tri: usize,
    kept: &[(u32, [V3; 3])],
    centroids: &[V3],
) {
    let len = order.len();
    if len <= LEAF_SIZE {
        let (mut min, mut max) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
        for &i in order.iter() {
            let (lo, hi) = tri_bounds(&kept[i as usize].1);
            for axis in 0..3 {
                min[axis] = min[axis].min(lo[axis]);
                max[axis] = max[axis].max(hi[axis]);
            }
        }
        nodes[0] = Node { min, max, first: first_tri as u32, second: (first_tri + len) as u32, leaf: true };
        return;
    }
    let (mut lo, mut hi) = ([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]);
    for &i in order.iter() {
        let centroid = centroids[i as usize];
        for axis in 0..3 {
            lo[axis] = lo[axis].min(centroid[axis]);
            hi[axis] = hi[axis].max(centroid[axis]);
        }
    }
    let extent = sub(hi, lo);
    let axis = (0..3).max_by(|&a, &b| extent[a].total_cmp(&extent[b])).unwrap_or(0);
    let mid = len / 2;
    order.select_nth_unstable_by(mid, |a, b| {
        centroids[*a as usize][axis].total_cmp(&centroids[*b as usize][axis]).then(a.cmp(b))
    });
    let (first, second) = order.split_at_mut(mid);
    let (node, children) = nodes.split_first_mut().unwrap();
    let (left, right) = children.split_at_mut(build_node_count(mid));
    let first_node = head + 1;
    let second_node = first_node + left.len();
    let mut l = || split(left, first, first_node, first_tri, kept, centroids);
    let mut r = || split(right, second, second_node, first_tri + mid, kept, centroids);
    if len >= PARALLEL_BUILD_SIZE {
        rayon::join(l, r);
    } else {
        l();
        r();
    }
    *node = Node {
        min: std::array::from_fn(|i| left[0].min[i].min(right[0].min[i])),
        max: std::array::from_fn(|i| left[0].max[i].max(right[0].max[i])),
        first: first_node as u32,
        second: second_node as u32,
        leaf: false,
    };
}

/// Which of two nodes to open: the one that is not a leaf, or the larger.
fn opens_first(a: &Node, b: &Node) -> bool {
    !a.leaf && (b.leaf || dist2(a.min, a.max) >= dist2(b.min, b.max))
}

/// An upper bound for the distance between two surfaces, from walking between closest
/// points a few times.
fn seed_pair(a: &TriBvh, b: &TriBvh) -> Option<(usize, usize)> {
    let mut point = a.tris.first()?[0];
    let mut pair = None;
    for _ in 0..3 {
        let on_b = b.closest_point(point)?;
        let on_a = a.closest_point(on_b.point)?;
        point = on_a.point;
        pair = Some((
            a.slots[on_a.triangle as usize] as usize,
            b.slots[on_b.triangle as usize] as usize,
        ));
    }
    pair
}

/// The closest points of two surfaces: the exact minimum distance between any triangle of
/// `a` and any of `b`, found by descending both hierarchies and discarding pairs of boxes
/// farther apart than the best pair so far. The distance is 0, with both points at one
/// shared point, when any two triangles meet. `None` when either surface is empty.
pub fn closest_pair(a: &TriBvh, b: &TriBvh) -> Option<PairHit> {
    let (root_a, root_b) = (a.nodes.first()?, b.nodes.first()?);
    if let Some(k) = rescale(magnitude(&[root_a.min, root_a.max, root_b.min, root_b.max])) {
        let hit = closest_pair(&a.scaled(k), &b.scaled(k))?;
        return Some(PairHit {
            distance: hit.distance / k,
            point_a: scale(hit.point_a, 1.0 / k),
            point_b: scale(hit.point_b, 1.0 / k),
            ..hit
        });
    }
    let (slot_a, slot_b) = seed_pair(a, b)?;
    let (distance, point_a, point_b) = tri_tri_distance(a.tris[slot_a], b.tris[slot_b]);
    let mut best = (
        distance * distance,
        distance,
        point_a,
        point_b,
        slot_a,
        slot_b,
    );
    let mut stack = vec![(0u32, 0u32, box_box_dist2(a.node_box(0), b.node_box(0)))];
    while let Some((index_a, index_b, bound)) = stack.pop() {
        if best.0 <= 0.0 {
            break;
        }
        if bound >= best.0 {
            continue;
        }
        let (node_a, node_b) = (&a.nodes[index_a as usize], &b.nodes[index_b as usize]);
        if node_a.leaf && node_b.leaf {
            let (first_a, end_a) = (node_a.first as usize, node_a.second as usize);
            let (first_b, end_b) = (node_b.first as usize, node_b.second as usize);
            for (slot_a, tri_a) in a.tris.iter().enumerate().take(end_a).skip(first_a) {
                let box_a = tri_bounds(tri_a);
                for (slot_b, tri_b) in b.tris.iter().enumerate().take(end_b).skip(first_b) {
                    if box_box_dist2(box_a, tri_bounds(tri_b)) >= best.0 {
                        continue;
                    }
                    let (d, pa, pb) = tri_tri_distance(*tri_a, *tri_b);
                    if d * d < best.0 {
                        best = (d * d, d, pa, pb, slot_a, slot_b);
                    }
                }
            }
            continue;
        }
        let mut children = if opens_first(node_a, node_b) {
            [(node_a.first, index_b), (node_a.second, index_b)]
        } else {
            [(index_a, node_b.first), (index_a, node_b.second)]
        }
        .map(|(ca, cb)| (ca, cb, box_box_dist2(a.node_box(ca), b.node_box(cb))));
        if children[0].2 < children[1].2 {
            children.swap(0, 1);
        }
        stack.extend(children);
    }
    Some(PairHit {
        distance: best.1,
        point_a: best.2,
        point_b: best.3,
        tri_a: a.ids[best.4],
        tri_b: b.ids[best.5],
    })
}

/// Calls `visit` with each pair of crossing triangles and their shared segment until it
/// returns false.
fn each_crossing(a: &TriBvh, b: &TriBvh, visit: &mut dyn FnMut(u32, u32, [V3; 2]) -> bool) {
    if a.is_empty() || b.is_empty() {
        return;
    }
    let mut stack = vec![(0u32, 0u32)];
    while let Some((index_a, index_b)) = stack.pop() {
        if !boxes_touch(a.node_box(index_a), b.node_box(index_b)) {
            continue;
        }
        let (node_a, node_b) = (&a.nodes[index_a as usize], &b.nodes[index_b as usize]);
        if node_a.leaf && node_b.leaf {
            for slot_a in node_a.first as usize..node_a.second as usize {
                for slot_b in node_b.first as usize..node_b.second as usize {
                    if let Some(segment) = tri_tri_crossing(a.tris[slot_a], b.tris[slot_b])
                        && !visit(a.ids[slot_a], b.ids[slot_b], segment)
                    {
                        return;
                    }
                }
            }
        } else if opens_first(node_a, node_b) {
            stack.extend([(node_a.second, index_b), (node_a.first, index_b)]);
        } else {
            stack.extend([(index_a, node_b.second), (index_a, node_b.first)]);
        }
    }
}

/// Whether the two surfaces cross anywhere. Surfaces that only touch, overlap in coplanar
/// faces or lie one inside the other do not.
pub fn intersects(a: &TriBvh, b: &TriBvh) -> bool {
    !intersecting_pairs(a, b, 1).is_empty()
}

/// Up to `limit` pairs of crossing triangles (index in `a`, index in `b`), sorted.
pub fn intersecting_pairs(a: &TriBvh, b: &TriBvh, limit: usize) -> Vec<(u32, u32)> {
    let mut pairs = Vec::new();
    if limit > 0 {
        each_crossing(a, b, &mut |tri_a, tri_b, _| {
            pairs.push((tri_a, tri_b));
            pairs.len() < limit
        });
    }
    pairs.sort_unstable();
    pairs
}

/// The segments along which triangles of the two surfaces cross, one per crossing pair.
/// Together they trace the curves where the surfaces intersect.
pub fn intersection_segments(a: &TriBvh, b: &TriBvh) -> Vec<[V3; 2]> {
    let mut found = Vec::new();
    each_crossing(a, b, &mut |tri_a, tri_b, segment| {
        found.push((tri_a, tri_b, segment));
        true
    });
    found.sort_by_key(|&(tri_a, tri_b, _)| (tri_a, tri_b));
    found.into_iter().map(|(_, _, segment)| segment).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    /// SplitMix64 as a uniform value in -1..1.
    fn next(state: &mut u64) -> f64 {
        *state = state.wrapping_add(0x9E37_79B9_7F4A_7C15);
        let mut z = *state;
        z = (z ^ (z >> 30)).wrapping_mul(0xBF58_476D_1CE4_E5B9);
        z = (z ^ (z >> 27)).wrapping_mul(0x94D0_49BB_1331_11EB);
        z ^= z >> 31;
        (z >> 11) as f64 / (1u64 << 52) as f64 - 1.0
    }

    fn point(state: &mut u64, size: f64, offset: V3) -> V3 {
        add(
            offset,
            [next(state) * size, next(state) * size, next(state) * size],
        )
    }

    fn triangle(state: &mut u64, size: f64, offset: V3) -> [V3; 3] {
        let centre = point(state, 1.0, offset);
        [0; 3].map(|_| point(state, size, centre))
    }

    /// Folds the bits of `values` into `digest` (FNV-1a).
    fn fold(digest: &mut u64, values: &[f64]) {
        for value in values {
            for byte in value.to_bits().to_le_bytes() {
                *digest = (*digest ^ u64::from(byte)).wrapping_mul(0x0000_0100_0000_01b3);
            }
        }
    }

    fn flag(value: bool) -> f64 {
        f64::from(u8::from(value))
    }

    #[test]
    fn parallel_partition_keeps_triangle_ids_across_incomplete_leaf_levels() {
        let n = PARALLEL_BUILD_SIZE + 13;
        let mut positions = Vec::with_capacity(n * 3);
        let triangles: Vec<_> = (0..n).map(|i| {
            let x = (2 * i) as f32;
            positions.extend([[x, 0., 0.], [x + 1., 0., 0.], [x, 1., 0.]]);
            let v = (3 * i) as u32;
            if i == 7 { [v; 3] } else { [v, v + 1, v + 2] }
        }).collect();
        let tree = TriBvh::build_f32(&positions, &triangles);
        for i in [0, n / 2 - 1, n / 2, n - 2, n - 1] {
            let ray = [(2 * i) as f64 + 0.25, 0.25, 1.];
            assert_eq!(tree.raycast(ray, [0., 0., -1.], 2.).unwrap().triangle, i as u32);
        }
        assert!(tree.raycast([14.25, 0.25, 1.], [0., 0., -1.], 2.).is_none());
    }

    // The queries are tested against authored geometry where the command module uses them.
    // What only this file can see is that each entry point is its plain arithmetic at
    // ordinary scale, to the bit.
    #[test]
    fn entry_points_are_their_plain_arithmetic_at_ordinary_scale() {
        let (mut entry, mut plain) = (0u64, 0u64);
        let mut seed = 99;
        for _ in 0..2000 {
            let a = triangle(&mut seed, 1.5, [0.0; 3]);
            let b = triangle(&mut seed, 1.5, [0.5, 0.0, 0.0]);
            let p = point(&mut seed, 3.0, [0.0; 3]);
            let dir = point(&mut seed, 1.0, [0.0; 3]);
            fold(&mut entry, &closest_point_on_segment(p, a[0], a[1]));
            fold(&mut plain, &plain_point_on_segment(p, a[0], a[1]));
            fold(&mut entry, &closest_point_on_triangle(p, a));
            fold(&mut plain, &plain_point_on_triangle(p, a));
            for (digest, (on_a, on_b)) in [
                (&mut entry, segment_segment_closest(a[0], a[1], b[0], b[1])),
                (&mut plain, plain_segment_pair(a[0], a[1], b[0], b[1])),
            ] {
                fold(digest, &on_a);
                fold(digest, &on_b);
            }
            for (digest, (d, on_a, on_b)) in [
                (&mut entry, tri_tri_distance(a, b)),
                (&mut plain, plain_tri_tri_distance(a, b)),
            ] {
                fold(digest, &[d]);
                fold(digest, &on_a);
                fold(digest, &on_b);
            }
            for (digest, found) in [
                (&mut entry, contact(&a, &b)),
                (&mut plain, plain_contact(&a, &b)),
            ] {
                match found {
                    Some(([lo, hi], crossing)) => {
                        fold(digest, &lo);
                        fold(digest, &hi);
                        fold(digest, &[flag(crossing)]);
                    }
                    None => fold(digest, &[-1.0]),
                }
            }
            for (digest, found) in [
                (&mut entry, ray_plane(p, dir, &a)),
                (&mut plain, plain_ray_plane(p, dir, &a)),
            ] {
                match found {
                    Some((t, u, v)) => fold(digest, &[t, u, v]),
                    None => fold(digest, &[-1.0]),
                }
            }
        }
        assert_eq!(entry, plain);
    }
}