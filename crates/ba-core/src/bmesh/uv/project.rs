use super::{Box2, Chart, Topology};
use glam::{DMat3, DVec2, DVec3};
use std::f64::consts::{PI, TAU};

#[derive(Clone, Copy)]
pub enum Bounds {
    Unchanged,
    Clip,
    Scale,
}

#[derive(Clone, Copy)]
pub enum Projection {
    Cube {
        size: Option<f64>,
    },
    Radial {
        sphere: bool,
        matrix: DMat3,
        fan: bool,
        seams: bool,
    },
}

pub fn reset(t: &Topology<'_>, uv: &mut [DVec2], pin: &[bool]) {
    const QUAD: [DVec2; 4] = [DVec2::ZERO, DVec2::X, DVec2::ONE, DVec2::Y];
    for f in t.selected_faces() {
        let r = t.face(f);
        let n = r.len();
        if n < 3 {
            continue;
        }
        for (j, l) in r.enumerate() {
            if pin[l] {
                continue;
            }
            uv[l] = if n <= 4 {
                QUAD[j]
            } else {
                let (s, c) = (j as f64 * TAU / n as f64).sin_cos();
                DVec2::new(s, c) * 0.5 + DVec2::splat(0.5)
            };
        }
    }
}

pub fn correct_face_aspect(
    t: &Topology<'_>,
    uv: &mut [DVec2],
    pin: &[bool],
    face: usize,
    aspect: f64,
) {
    if aspect != 1. {
        let scale = if aspect > 1. {
            DVec2::new(1. / aspect, 1.)
        } else {
            DVec2::new(1., aspect)
        };
        let half = DVec2::splat(0.5);
        for l in t.face(face) {
            if !pin[l] {
                uv[l] = (uv[l] - half) * scale + half;
            }
        }
    }
}

pub fn bound_projection(t: &Topology<'_>, uv: &mut [DVec2], pin: &[bool], bounds: Bounds) {
    let (min, size) = match bounds {
        Bounds::Unchanged => return,
        Bounds::Clip => (DVec2::ZERO, DVec2::ONE),
        Bounds::Scale => {
            let Some(b) = Box2::of(t.selected_faces().flat_map(|f| t.face(f)).map(|l| uv[l]))
            else {
                return;
            };
            let s = b.size();
            (
                b.min,
                DVec2::new(
                    if s.x > 0. { s.x } else { 1. },
                    if s.y > 0. { s.y } else { 1. },
                ),
            )
        }
    };
    for l in t.selected_faces().flat_map(|f| t.face(f)) {
        if !pin[l] {
            uv[l] = ((uv[l] - min) / size).clamp(DVec2::ZERO, DVec2::ONE);
        }
    }
}

fn radial(p: DVec3, sphere: bool) -> (DVec2, bool) {
    let epsilon = 0.25 / 65536.;
    let z_axis_dist = p.x.hypot(p.y);
    let regular = if sphere {
        z_axis_dist > p.z.abs() * epsilon
    } else {
        z_axis_dist >= 1e-6
    };
    let snap = |u: f64| {
        if u < epsilon {
            0.
        } else if 1. - epsilon < u {
            1.
        } else {
            u
        }
    };
    let u = if regular {
        snap((p.x.atan2(-p.y) / TAU).rem_euclid(1.))
    } else {
        0.5
    };
    let v = if sphere {
        snap(z_axis_dist.atan2(-p.z) / PI)
    } else {
        (p.z + 1.) * 0.5
    };
    (DVec2::new(u, v), regular)
}

fn mirror(face: &mut [(DVec2, bool)], branch: Option<f64>, fan: bool) -> f64 {
    let mut max_u: f64 = 0.;
    let mut right: f64 = f64::NEG_INFINITY;
    for (p, _) in &mut *face {
        if let Some(branch) = branch {
            p.x += (branch - 0.5 - p.x).ceil();
        }
        max_u = max_u.max(p.x);
        if p.x >= 1. {
            p.x -= 1.;
        }
        right = right.max(p.x);
    }
    let left = face
        .iter()
        .filter(|(p, _)| p.x + 0.5 >= right)
        .map(|(p, _)| p.x)
        .fold(f64::INFINITY, f64::min);
    for (p, _) in &mut *face {
        if p.x + 0.5 < right && p.x * 2. + 1. < left + right {
            p.x += 1.;
        }
    }
    if fan {
        let (min, max) = face
            .iter()
            .filter(|(_, r)| *r)
            .fold((f64::INFINITY, f64::NEG_INFINITY), |(min, max), (p, _)| {
                (min.min(p.x), max.max(p.x))
            });
        if min.is_finite() {
            for i in 0..face.len() {
                if face[i].1 {
                    continue;
                }
                let (a, b) = (
                    face[(i + face.len() - 1) % face.len()],
                    face[(i + 1) % face.len()],
                );
                face[i].0.x = match (a.1, b.1) {
                    (true, true) => (a.0.x + b.0.x) * 0.5,
                    (true, false) => a.0.x,
                    (false, true) => b.0.x,
                    _ => (min + max) * 0.5,
                };
            }
        }
    }
    max_u
}

pub fn project(t: &Topology<'_>, uv: &mut [DVec2], pin: &[bool], projection: Projection) {
    let (min, max) = t
        .selected_faces()
        .flat_map(|f| t.face(f))
        .map(|l| t.position(l))
        .fold(
            (DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)),
            |(min, max), p| (min.min(p), max.max(p)),
        );
    if !min.is_finite() {
        return;
    }
    let center = (min + max) * 0.5;
    match projection {
        Projection::Cube { size } => {
            let size = size.unwrap_or_else(|| (max - min).max_element());
            let scale = if size == 0. { 1. } else { size.recip() };
            for f in t.selected_faces() {
                let n = t.normal(f).abs();
                let (x, y) = if n.z >= n.x && n.z >= n.y {
                    (0, 1)
                } else if n.y >= n.x {
                    (0, 2)
                } else {
                    (1, 2)
                };
                for l in t.face(f) {
                    if !pin[l] {
                        let p = t.position(l) - center;
                        uv[l] = DVec2::splat(0.5) + DVec2::new(p[x], p[y]) * scale;
                    }
                }
            }
        }
        Projection::Radial {
            sphere,
            matrix,
            fan,
            seams,
        } => {
            let mut coords = Vec::new();
            let mut visited = if seams {
                vec![false; t.selected.len()]
            } else {
                Vec::new()
            };
            let mut stack = Vec::new();
            let mut offset: f64 = 0.;
            for f in t.selected_faces() {
                if seams && visited[f] {
                    continue;
                }
                stack.push((f, offset + 0.5));
                let mut end = offset;
                while let Some((face, branch)) = stack.pop() {
                    if seams && std::mem::replace(&mut visited[face], true) {
                        continue;
                    }
                    let r = t.face(face);
                    coords.clear();
                    for l in r.clone() {
                        let co = radial(matrix * (t.position(l) - center), sphere);
                        if seams
                            && let Some(m) = t.radial[l].filter(|_| t.joined(l, None, None, None))
                        {
                            let next = t.loops[m].face;
                            if !visited[next] {
                                stack.push((next, co.0.x + (branch - 0.5 - co.0.x).ceil()));
                            }
                        }
                        coords.push(co);
                    }
                    end = end.max(mirror(&mut coords, seams.then_some(branch), fan));
                    for (l, &(co, _)) in r.zip(&coords) {
                        if !pin[l] {
                            uv[l] = co;
                        }
                    }
                }
                if seams {
                    offset = end.ceil();
                }
            }
        }
    }
}

fn basis(n: DVec3) -> (DVec3, DVec3) {
    let reference = if n.z.abs() < 0.9 { DVec3::Z } else { DVec3::Y };
    let x = reference.cross(n).normalize_or_zero();
    (x, n.cross(x))
}

/// Find representative projection normals and then split disconnected faces or
/// seams within each normal group before packing.
pub fn smart_project(
    t: &Topology<'_>,
    uv: &mut [DVec2],
    pin: &[bool],
    angle: f64,
    area_weight: f64,
    aspect: f64,
) -> Vec<Chart> {
    struct FaceNormal {
        face: usize,
        area: f64,
        n: DVec3,
        used: bool,
        closest: f64,
        group: usize,
    }
    let mut faces = Vec::new();
    let mut labels = vec![usize::MAX; t.selected.len()];
    for f in t.selected_faces() {
        let normal = t.normal(f);
        let area = normal.length() * 0.5;
        if area <= 1e-12 {
            for l in t.face(f) {
                if !pin[l] {
                    uv[l] = DVec2::ZERO;
                }
            }
        } else {
            faces.push(FaceNormal {
                face: f,
                area,
                n: normal / (2. * area),
                used: false,
                closest: -2.,
                group: 0,
            });
        }
    }
    faces.sort_unstable_by(|a, b| b.area.total_cmp(&a.area).then(a.face.cmp(&b.face)));
    let Some(mut seed) = (!faces.is_empty()).then_some(0) else {
        return Vec::new();
    };
    let (limit, half) = (angle.cos(), (angle * 0.5).cos());
    let mut groups = Vec::new();
    loop {
        let n = faces[seed].n;
        faces[seed].used = true;
        let weight = |s: &FaceNormal| (1. - area_weight) + s.area * area_weight;
        let mut avg = n * weight(&faces[seed]);
        for f in &mut faces {
            if !f.used && f.n.dot(n) >= half {
                f.used = true;
                avg += f.n * weight(f);
            }
        }
        avg = avg.normalize_or_zero();
        let id = groups.len();
        groups.push(basis(avg));
        let mut worst = None;
        let mut value = limit;
        for (i, f) in faces.iter_mut().enumerate() {
            let similarity = f.n.dot(avg);
            if similarity > f.closest {
                f.closest = similarity;
                f.group = id;
            }
            if !f.used && f.closest < value - 1e-14 {
                value = f.closest;
                worst = Some(i);
            }
        }
        let Some(i) = worst else {
            break;
        };
        seed = i;
    }
    for f in faces {
        labels[f.face] = f.group;
        let (x, y) = groups[f.group];
        let scale = if aspect > 1. {
            DVec2::new(1. / aspect, 1.)
        } else {
            DVec2::new(1., aspect)
        };
        for l in t.face(f.face) {
            if !pin[l] {
                let p = t.position(l);
                uv[l] = DVec2::new(x.dot(p), y.dot(p)) * scale;
            }
        }
    }
    t.groups(None, None, Some(&labels))
        .into_iter()
        .filter(|chart| labels[chart[0]] != usize::MAX)
        .collect()
}
