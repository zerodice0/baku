//! Blender's area-weighted center and farthest-corner winding test.
use glam::Vec3;

fn add_newell(n: &mut Vec3, a: Vec3, b: Vec3) {
    n.x += (a.y - b.y) * (a.z + b.z);
    n.y += (a.z - b.z) * (a.x + b.x);
    n.z += (a.x - b.x) * (a.y + b.y);
}

fn normalize(v: Vec3) -> (Vec3, f32) {
    let d = v.length_squared();
    if d > 1.0e-35 {
        let d = d.sqrt();
        (v * d.recip(), d)
    } else {
        (Vec3::ZERO, 0.)
    }
}

/// Select a seed face and its flip state. `corners` yields previous, current,
/// and next positions in face-loop order. Callers supply their normal reader
/// without materializing the faces or their attribute layers.
pub(crate) fn outermost_face<I>(
    faces: &[u32], corners: impl Fn(u32) -> I, face_normal: impl Fn(u32) -> Vec3,
) -> (usize, bool)
where I: Iterator<Item = [Vec3; 3]>,
{
    let mut center = Vec3::ZERO;
    let mut total = 0.;
    let fraction = 1. / faces.len() as f32;
    for &f in faces {
        let mut normal = Vec3::ZERO;
        let mut median = Vec3::ZERO;
        let mut weight = 0.;
        let mut previous = None;
        for [prev, co, next] in corners(f) {
            add_newell(&mut normal, co, next);
            let current = (co - next).length();
            let w = current + previous.unwrap_or_else(|| (co - prev).length());
            median += co * w;
            weight += w;
            previous = Some(current);
        }
        let area = normal.length() * 0.5;
        if weight != 0. { median *= weight.recip(); }
        center += median * (fraction * area);
        total += area;
    }
    if total != 0. { center *= total.recip(); }
    let eps = f32::EPSILON;
    let mut best = (eps, -f32::MAX, -f32::MAX);
    let (mut at, mut inward) = (0, false);
    for (i, &f) in faces.iter().enumerate() {
        for [prev, co, next] in corners(f) {
            let dir = co - center;
            let dist = dir.length_squared();
            let farther = dist > best.0;
            if !(farther || dist == best.0) { continue; }
            let dir = dir * dist.sqrt().recip();
            let (to_next, n) = normalize(next - co);
            let (to_prev, p) = normalize(prev - co);
            if !(n > eps && p > eps) { continue; }
            let along = dir.dot(to_next).max(dir.dot(to_prev));
            let better = along > best.1;
            if !(farther || better || along == best.1) { continue; }
            let (corner, len) = normalize(to_next.cross(to_prev));
            if len <= eps { continue; }
            let facing = dir.dot(if corner.dot(face_normal(f)) < 0. { -corner } else { corner });
            if farther || better || facing.abs() > best.2 {
                best = (dist, along, facing.abs());
                at = i;
                inward = facing < 0.;
            }
        }
    }
    (at, inward)
}

pub(crate) fn face_normal<I>(len: usize, mut coords: I) -> Vec3
where I: Iterator<Item = Vec3> + DoubleEndedIterator,
{
    let a = coords.next().unwrap();
    let n = match len {
        3 => {
            let b = coords.next().unwrap();
            let c = coords.next().unwrap();
            (a - b).cross(b - c)
        }
        4 => {
            let b = coords.next().unwrap();
            let c = coords.next().unwrap();
            let d = coords.next().unwrap();
            (a - c).cross(b - d)
        }
        _ => {
            let mut n = Vec3::ZERO;
            let last = coords.next_back().unwrap();
            let mut prev = last;
            for co in std::iter::once(a).chain(coords).chain(std::iter::once(last)) {
                add_newell(&mut n, prev, co);
                prev = co;
            }
            let (normal, len) = normalize(n);
            return if len == 0. { Vec3::Z } else { normal };
        }
    };
    normalize(n).0
}
