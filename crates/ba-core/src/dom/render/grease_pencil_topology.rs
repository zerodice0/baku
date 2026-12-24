use super::*;
use crate::dom::grease_pencil_splines::{lengths, locate};

pub(super) fn length(
    s: &mut Stroke,
    m: Value<'_>,
    i: usize,
    name: &str,
    frame: i32,
    budget: usize,
) {
    if s.points.len() < 2 {
        return;
    }
    let f = m.int("flag");
    let mut start = m.float("start_fac");
    let mut end = m.float("end_fac");
    let rand = [m.float("rand_start_fac"), m.float("rand_end_fac")];
    if rand != [0.; 2] {
        let mut seed = (m.int("seed") as u32)
            .wrapping_add(deform::hash_name(name))
            .wrapping_add(deform::hash_name(m.string("modifier.name")));
        if f & 64 != 0 {
            seed =
                seed.wrapping_add((frame / m.int("step").clamp(1, i32::MAX as i64) as i32) as u32);
        }
        let h = |seed| deform::mix_seed(seed, 0) as f32 / u32::MAX as f32;
        let hseed = h(seed);
        let halton = |mut i: usize, base: usize| {
            let mut div = 1.;
            let mut out = 0.;
            while i != 0 {
                div /= base as f64;
                out += (i % base) as f64 * div;
                i /= base;
            }
            out as f32
        };
        let offset = m.float("rand_offset");
        let random = |j: usize| {
            let q = i
                .wrapping_add(2 * j)
                .wrapping_add(offset.floor() as i32 as usize)
                .wrapping_add(1) as u32;
            let s = seed.wrapping_add(2);
            let a = h(deform::mix_seed(s, q));
            let b = h(deform::mix_seed(s, q.wrapping_add(1)));
            let noise = a + (b - a) * (offset - offset.floor());
            let t = (halton(i, j + 2) + hseed) % 1.;
            (((t * 12.9898 + j as f32 * 78.233).sin() * 43758.5453) % 1. + noise).abs()
        };
        start += random(0) * rand[0];
        end += random(1) * rand[1];
    }
    let fac = m.float("overshoot_fac").clamp(0.0001, 1.);
    let n = s.points.len();
    let unit = if m.int("mode") & 1 != 0 {
        1.
    } else {
        *lengths(n, false, |i| s.points[i].xyz).last().unwrap()
    };
    if f & 16 == 0 || n == 2 {
        let l = (n - 1) as f32 * fac;
        let low = l.floor() as usize;
        let high = ((l.ceil() as usize).max(1)).min(n - 1);
        let p = |i: usize| s.points[i].xyz;
        let a = (p(0) - p(low).lerp(p(high), l.fract())).normalize_or_zero();
        let b = (p(n - 1) - p(n - 1 - low).lerp(p(n - 1 - high), l.fract())).normalize_or_zero();
        s.points[0].xyz += a * start.max(0.) * unit;
        s.points[n - 1].xyz += b * end.max(0.) * unit;
    } else if start > 0. || end > 0. {
        let density = m.float("point_density").max(0.);
        let count = |d: f32| (d.max(0.) * unit * density).ceil() as usize;
        let (na, nb) = (count(start), count(end));
        if na.saturating_add(nb) > budget {
            return;
        }
        let segment = m.float("segment_influence");
        let max_angle = m.float("max_angle").min(std::f32::consts::PI * 0.995);
        let param = fac * (n - 2) as f32;
        let ne = param.ceil().clamp(1., (n - 2) as f32) as usize;
        let extend = |reverse: bool, dist: f32, count: usize| {
            if count == 0 {
                return Vec::new();
            }
            let at = |i| &s.points[if reverse { n - 1 - i } else { i }];
            let d0 = at(1).xyz - at(0).xyz;
            let mut len = d0.length();
            let mut d = d0.normalize_or_zero();
            let mut total_angle = Vec3::ZERO;
            let mut over = 0.;
            for i in 0..ne {
                let q = at(i + 2).xyz - at(i + 1).xyz;
                let t = q.normalize_or_zero();
                let fac = (param - i as f32).min(1.);
                let added = (len + q.length()) * 0.5 * fac;
                let angle = t.angle_between(d) * fac;
                if angle <= max_angle {
                    total_angle += t.cross(d).normalize_or_zero() * angle * added.powf(segment);
                }
                over += added;
                len = q.length();
                d = t;
            }
            let curvature = if over > 0. {
                (total_angle.length() / over / (over / param.min(ne as f32)).powf(segment))
                    * (if f & 32 != 0 { -1. } else { 1. })
            } else {
                0.
            };
            let delta = dist / count as f32;
            let angle = curvature * delta;
            let (rot, half, chord) = if angle.is_finite() && angle.abs() > f32::EPSILON {
                let axis = total_angle.normalize_or_zero();
                (
                    Quat::from_axis_angle(axis, angle),
                    Quat::from_axis_angle(
                        axis,
                        (1. - segment.abs()).max(0.) * (curvature * d0.length() - angle) * 0.5,
                    ),
                    delta * (angle * 0.5).sin() / (angle * 0.5),
                )
            } else {
                (Quat::IDENTITY, Quat::IDENTITY, delta)
            };
            let mut v = half * (-d0.normalize_or_zero() * chord);
            let mut p = at(0).clone();
            (0..count)
                .map(|_| {
                    v = rot * v;
                    p.xyz += v;
                    p.clone()
                })
                .collect::<Vec<_>>()
        };
        let mut before = extend(false, start * unit, na);
        let after = extend(true, end * unit, nb);
        before.reverse();
        before.append(&mut s.points);
        before.extend(after);
        s.points = before;
    }
    if start < 0. || end < 0. {
        let l = lengths(s.points.len(), s.cyclic, |i| s.points[i].xyz);
        let total = *l.last().unwrap();
        let factor = if m.int("mode") & 1 != 0 { 1. } else { total };
        let a = -start.min(0.) * factor;
        let b = total + end.min(0.) * factor;
        if a > b {
            s.points.clear();
            return;
        }
        let point = |x| {
            let (i, j, t) = locate(&l, x, s.points.len());
            s.points[i].mix(&s.points[j], t)
        };
        let mut pts = Vec::new();
        pts.push(point(a));
        pts.extend(
            s.points
                .iter()
                .zip(&l)
                .filter(|(_, d)| **d > a && **d < b)
                .map(|(p, _)| p.clone()),
        );
        if b > a {
            pts.push(point(b));
        }
        s.points = pts;
        s.cyclic = false;
    }
}

pub(super) fn simplify_more(s: &mut Stroke, mode: i64, threshold: f32, budget: usize) {
    if s.points.len() <= 2 || threshold <= 0. {
        return;
    }
    match mode {
        1 => {
            let mut keep = vec![true; s.points.len()];
            let mut todo = vec![(0, s.points.len() - 1)];
            while let Some((a, b)) = todo.pop() {
                if b <= a + 1 {
                    continue;
                }
                let xyz = s.points[a].xyz;
                let dir = s.points[b].xyz - xyz;
                let l = dir.length_squared();
                let (i, d) = (a + 1..b)
                    .map(|i| {
                        let delta = s.points[i].xyz - xyz;
                        let t = if l > 0. {
                            (delta.dot(dir) / l).clamp(0., 1.)
                        } else {
                            0.
                        };
                        (i, (delta - dir * t).length_squared())
                    })
                    .max_by(|a, b| a.1.total_cmp(&b.1))
                    .unwrap();
                if d > threshold * threshold {
                    todo.push((a, i));
                    todo.push((i, b));
                } else {
                    keep[a + 1..b].fill(false);
                }
            }
            let mut keep = keep.into_iter();
            s.points.retain(|_| keep.next().unwrap());
        }
        2 => {
            evaluated_polyline(s);
            let l = lengths(s.points.len(), s.cyclic, |i| s.points[i].xyz);
            let total = *l.last().unwrap();
            let n = (total / threshold) as usize + 1;
            if n > s.points.len() + budget {
                return;
            }
            let div = n.saturating_sub(usize::from(!s.cyclic)).max(1) as f32;
            s.points = (0..n)
                .map(|k| {
                    let (i, j, t) = locate(&l, k as f32 * total / div, s.points.len());
                    s.points[i].mix(&s.points[j], t)
                })
                .collect();
            s.spline = Spline::Poly;
        }
        3 => {
            let l = lengths(s.points.len(), s.cyclic, |i| s.points[i].xyz);
            let n = s.points.len();
            let mut pts = Vec::new();
            pts.push(s.points[0].clone());
            let mut i = 1;
            while i < n - 1 {
                let first = i;
                let mut p = s.points[i].clone();
                i += 1;
                while i < n - 1 && l[i] - l[first] <= threshold {
                    p = p.mix(&s.points[i], 1. / (i - first + 1) as f32);
                    i += 1;
                }
                pts.push(p);
            }
            pts.push(s.points[n - 1].clone());
            s.points = pts;
        }
        _ => {}
    }
}

pub(super) fn dash(
    m: Value<'_>,
    strokes: &mut Vec<Stroke>,
    filter: impl Fn(&Stroke) -> bool,
    material: impl Fn(&mut Stroke, i32),
) {
    let mut len = 0i64;
    let pattern: Vec<_> = m
        .array("segments_array")
        .take(m.int("segments_num").clamp(0, gp::MAX_RECORDS as i64) as usize)
        .filter_map(|s| {
            let dash = s.int("dash").max(0);
            let start = len;
            len = len.checked_add(dash)?.checked_add(s.int("gap").max(0))?;
            (dash > 0).then_some((
                start,
                dash,
                s.float("radius"),
                s.float("opacity"),
                s.int("flag") & 1 != 0,
                s.int("mat_nr") as i32,
            ))
        })
        .collect();
    if pattern.is_empty() || len == 0 {
        return;
    }
    let offset = m.int("dash_offset").rem_euclid(len);
    let mut result = Vec::new();
    let mut untouched = Vec::new();
    let mut points = 0;
    let mut fill = strokes
        .iter()
        .map(|s| s.fill_id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    // Abort the entire derived edit if splitting would overrun the drawing budget.
    for s in strokes.iter() {
        if !filter(s) {
            untouched.push(s);
            continue;
        }
        let max = s.points.len() as i64 - i64::from(!s.cyclic);
        for cycle in 0..=(offset + s.points.len() as i64 - 1) / len {
            for &(start, dash, radius, opacity, cyclic, slot) in &pattern {
                let a = (cycle * len + start - offset).clamp(0, max);
                let b = (cycle * len + start + dash - offset).clamp(0, max + 1);
                if b <= a {
                    continue;
                }
                points += (b - a) as usize;
                if result.len() + untouched.len() >= gp::MAX_RECORDS || points > gp::MAX_POINTS {
                    return;
                }
                let mut d = s.clone();
                d.cyclic = cyclic;
                if slot >= 0 {
                    material(&mut d, slot);
                }
                if d.fill_id != 0 {
                    d.fill_id = fill;
                    fill = fill.saturating_add(1);
                }
                d.points = (a..b)
                    .map(|i| {
                        let mut p = s.points[i as usize % s.points.len()].clone();
                        p.radius *= radius;
                        p.opacity *= opacity;
                        p
                    })
                    .collect();
                result.push(d);
            }
        }
    }
    result.extend(untouched.into_iter().cloned());
    *strokes = result;
}

pub(super) fn plane_normal(points: &[Point]) -> Vec3 {
    if points.len() < 2 {
        return Vec3::X;
    }
    let mut normal = Vec3::ZERO;
    let mut previous = points.last().unwrap().xyz;
    let origin = points[0].xyz;
    let mut extent = 0f32;
    for point in points {
        let p = point.xyz;
        let delta = previous - p;
        let sum = previous + p;
        normal += Vec3::new(delta.y * sum.z, delta.z * sum.x, delta.x * sum.y);
        extent = extent.max(p.distance_squared(origin));
        previous = p;
    }
    let len = normal.length();
    if len >= f32::EPSILON * (points.len() as f32 * extent).max(1.) {
        return normal / len;
    }
    // Stock keeps a line's normal perpendicular to its first nonzero XY segment.
    points.windows(2).find_map(|pair| {
        let d = pair[0].xyz - pair[1].xyz;
        (d != Vec3::ZERO).then(|| Vec3::new(d.y, -d.x, 0.).normalize_or_zero())
    }).unwrap_or(Vec3::ZERO)
}
pub(super) fn tangent(points: &[Point], i: usize, cyclic: bool) -> Vec3 {
    let n = points.len();
    let p = points[i].xyz;
    let before = if i == 0 {
        if cyclic { points[n - 1].xyz } else { p }
    } else {
        points[i - 1].xyz
    };
    let after = if i + 1 == n {
        if cyclic { points[0].xyz } else { p }
    } else {
        points[i + 1].xyz
    };
    ((p - before).normalize_or_zero() + (after - p).normalize_or_zero()).normalize_or_zero()
}
pub(super) fn multiply(
    m: Value<'_>,
    object_scale: f32,
    strokes: &mut Vec<Stroke>,
    filter: impl Fn(&Stroke) -> bool,
) {
    let n = m.int("duplications").clamp(1, 256) as usize;
    let selected: Vec<_> = strokes.iter().filter(|s| filter(s)).collect();
    let points: usize = selected.iter().map(|s| s.points.len()).sum();
    if points.saturating_mul(n) > gp::MAX_POINTS
        || selected.len().saturating_mul(n) > gp::MAX_RECORDS
    {
        return;
    }
    let offset = m.float("offset") * object_scale;
    let distance = m.float("distance");
    let fade = m.int("flag") & 4 != 0;
    let mut result = Vec::with_capacity(selected.len() * n + strokes.len() - selected.len());
    let mut fill = strokes
        .iter()
        .map(|s| s.fill_id)
        .max()
        .unwrap_or(0)
        .saturating_add(1);
    let normals: Vec<_> = selected.iter().map(|s| plane_normal(&s.points)).collect();
    for i in 0..n {
        let t = if n == 1 {
            0.5
        } else {
            i as f32 / (n - 1) as f32
        };
        let f = 1. + offset - t;
        let amt = (1. - 2. * f) * distance;
        let fade_factor = (1. - t - m.float("fading_center")).abs();
        let mut map = HashMap::new();
        for (&src, normal) in selected.iter().zip(&normals) {
            let mut d = src.clone();
            if d.fill_id != 0 {
                d.fill_id = *map.entry(d.fill_id).or_insert_with(|| {
                    let id = fill;
                    fill = fill.saturating_add(1);
                    id
                });
            }
            for (j, p) in d.points.iter_mut().enumerate() {
                p.xyz += normal.cross(tangent(&src.points, j, src.cyclic)) * amt;
                if fade {
                    p.radius *= 1. - (1. - fade_factor) * m.float("fading_thickness");
                    p.opacity *= 1. - (1. - fade_factor) * m.float("fading_opacity");
                }
            }
            result.push(d);
        }
    }
    result.extend(strokes.drain(..).filter(|s| !filter(s)));
    *strokes = result;
}
