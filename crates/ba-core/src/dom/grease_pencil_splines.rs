use ba_blend::{Value, grease_pencil as gp};
use glam::Vec3;

#[derive(Clone)]
pub(crate) enum Spline {
    Poly,
    Catmull(usize),
    Bezier {
        resolution: usize,
        handles: Vec<[(Vec3, i32); 2]>,
    },
    Nurbs {
        resolution: usize,
        order: usize,
        knots: Vec<f32>,
        weights: Vec<f32>,
    },
}
impl Spline {
    pub(crate) fn read(drawing: Value<'_>, i: usize, offsets: &[usize]) -> Self {
        let start = offsets[i];
        let end = offsets[i + 1];
        let n = end - start;
        let attr = |key| gp::attr(drawing, gp::GEOMETRY, key);
        let int = |key, i, default| attr(key).and_then(|a| a.int(i)).unwrap_or(default);
        let res = int("resolution", i, 12).clamp(1, 1024) as usize;
        match int("curve_type", i, 0) {
            0 => Self::Catmull(res),
            2 => {
                let (Some(l), Some(r)) = (attr("handle_left"), attr("handle_right")) else {
                    return Self::Poly;
                };
                let lt = attr("handle_type_left");
                let rt = attr("handle_type_right");
                let Some(handles) = (start..end)
                    .map(|j| {
                        Some([
                            (
                                Vec3::from_array(l.float(j)?),
                                lt.and_then(|a| a.int(j)).unwrap_or(0),
                            ),
                            (
                                Vec3::from_array(r.float(j)?),
                                rt.and_then(|a| a.int(j)).unwrap_or(0),
                            ),
                        ])
                    })
                    .collect::<Option<Vec<_>>>()
                else {
                    return Self::Poly;
                };
                Self::Bezier {
                    resolution: res,
                    handles,
                }
            }
            3 => {
                let order = int("nurbs_order", i, 4).max(0) as usize;
                let cyclic = int("cyclic", i, 0) != 0;
                let mode = int("knots_mode", i, 0);
                if order < 2
                    || n < order
                    || mode == 2 && n == order
                    || cyclic && (mode == 2 || mode == 3) && n % (order - 1) != 0
                {
                    return Self::Poly;
                }
                let k = if mode == 4 {
                    let offset = offsets
                        .windows(2)
                        .take(i)
                        .enumerate()
                        .filter(|(i, _)| {
                            int("curve_type", *i, 0) == 3 && int("knots_mode", *i, 0) == 4
                        })
                        .map(|(i, r)| r[1] - r[0] + int("nurbs_order", i, 4).max(0) as usize)
                        .sum::<usize>();
                    drawing
                        .data("geometry.custom_knots")
                        .and_then(|data| data.get(4 * offset..4 * (offset + n + order)))
                        .map(|data| {
                            data.as_chunks::<4>()
                                .0
                                .iter()
                                .map(|&x| drawing.header().endian.f32(x))
                                .collect::<Vec<_>>()
                        })
                        .filter(|k| {
                            k.iter().all(|x| x.is_finite()) && k.windows(2).all(|x| x[0] <= x[1])
                        })
                        .map(|mut k| {
                            if cyclic {
                                let last = k[k.len() - 1];
                                let base = k[order - 1];
                                for i in 1..order {
                                    k.push(last + k[order - 1 + i] - base);
                                }
                            }
                            k
                        })
                        .unwrap_or_else(|| knots(n, order, 0, cyclic))
                } else {
                    knots(n, order, mode, cyclic)
                };
                let weights = attr("nurbs_weight").map_or_else(Vec::new, |a| {
                    (start..end)
                        .map(|j| a.float::<1>(j).map_or(1., |w| w[0]))
                        .collect()
                });
                Self::Nurbs {
                    resolution: res,
                    order,
                    knots: k,
                    weights,
                }
            }
            _ => Self::Poly,
        }
    }

    /// Emit the evaluated position and source point weights for other attributes.
    /// Return false without emitting anything when using the original control polygon.
    pub(crate) fn sample(
        &self,
        n: usize,
        cyclic: bool,
        coordinate: impl Fn(usize) -> Vec3,
        mut emit: impl FnMut(Vec3, &[(usize, f32)]),
    ) -> bool {
        if n <= 1 {
            return false;
        }
        let segments = n - 1 + usize::from(cyclic);
        match self {
            Self::Poly => false,
            Self::Catmull(resolution) => {
                if segments.saturating_mul(*resolution) > gp::MAX_POINTS {
                    return false;
                }
                for i in 0..segments {
                    let b = i;
                    let c = (i + 1) % n;
                    let a = if i > 0 {
                        i - 1
                    } else if cyclic {
                        n - 1
                    } else {
                        b
                    };
                    let d = if i + 2 < n {
                        i + 2
                    } else if cyclic {
                        (i + 2) % n
                    } else {
                        c
                    };
                    for j in 0..*resolution {
                        let t = j as f32 / *resolution as f32;
                        let t2 = t * t;
                        let t3 = t2 * t;
                        let weights = [
                            (a, (-t + 2. * t2 - t3) * 0.5),
                            (b, 1. - 2.5 * t2 + 1.5 * t3),
                            (c, (t + 4. * t2 - 3. * t3) * 0.5),
                            (d, (-t2 + t3) * 0.5),
                        ];
                        let p = weights
                            .iter()
                            .fold(Vec3::ZERO, |p, &(i, w)| p + coordinate(i) * w);
                        emit(p, &weights);
                    }
                }
                if !cyclic {
                    emit(coordinate(n - 1), &[(n - 1, 1.)]);
                }
                true
            }
            Self::Bezier {
                resolution,
                handles,
            } => {
                if handles.len() != n || segments.saturating_mul(*resolution) > gp::MAX_POINTS {
                    return false;
                }
                for i in 0..segments {
                    let j = (i + 1) % n;
                    let a = coordinate(i);
                    let b = coordinate(j);
                    let (ar, rt) = handles[i][1];
                    let (bl, lt) = handles[j][0];
                    let count = if rt == 2 && lt == 2 { 1 } else { *resolution };
                    for k in 0..count {
                        let t = k as f32 / count as f32;
                        let u = 1. - t;
                        let p = a * (u * u * u)
                            + ar * (3. * t * u * u)
                            + bl * (3. * t * t * u)
                            + b * (t * t * t);
                        emit(p, &[(i, u), (j, t)]);
                    }
                }
                if !cyclic {
                    emit(coordinate(n - 1), &[(n - 1, 1.)]);
                }
                true
            }
            Self::Nurbs {
                resolution,
                order,
                knots,
                weights,
            } => {
                let degree = order - 1;
                let end = n + if cyclic { degree } else { 0 };
                if knots.len() != end + order
                    || (end - degree).saturating_mul(*resolution) > gp::MAX_POINTS
                {
                    return false;
                }
                let spans = degree..end;
                let Some(last) = spans.clone().rfind(|&s| knots[s + 1] > knots[s]) else {
                    return false;
                };
                let mut left = vec![0.; *order];
                let mut right = vec![0.; *order];
                let mut result = vec![(0, 0.); *order];
                let mut emit_point = |span: usize, t: f32| {
                    result[0].1 = 1.;
                    for j in 1..*order {
                        left[j] = t - knots[span + 1 - j];
                        right[j] = knots[span + j] - t;
                        let mut saved = 0.;
                        for r in 0..j {
                            let den = right[r + 1] + left[j - r];
                            let tmp = if den == 0. { 0. } else { result[r].1 / den };
                            result[r].1 = saved + right[r + 1] * tmp;
                            saved = left[j - r] * tmp;
                        }
                        result[j].1 = saved;
                    }
                    let mut sum = 0.;
                    let mut p = Vec3::ZERO;
                    for (l, (i, w)) in result.iter_mut().enumerate() {
                        *i = (span - degree + l) % n;
                        *w *= weights.get(*i).copied().unwrap_or(1.);
                        sum += *w;
                        p += coordinate(*i) * *w;
                    }
                    if sum != 0. {
                        for (_, w) in &mut result {
                            *w /= sum;
                        }
                        emit(p / sum, &result);
                    }
                };
                for span in spans.filter(|&s| knots[s + 1] > knots[s]) {
                    let delta = (knots[span + 1] - knots[span]) / *resolution as f32;
                    for k in 0..*resolution {
                        emit_point(span, knots[span] + k as f32 * delta);
                    }
                }
                if !cyclic {
                    emit_point(last, knots[end]);
                }
                true
            }
        }
    }
}

fn knots(points: usize, order: usize, mode: i32, cyclic: bool) -> Vec<f32> {
    let bezier = mode == 2 || mode == 3;
    let endpoint = mode == 1 || mode == 3;
    let repeat = if bezier { order - 1 } else { 1 };
    let head = if endpoint {
        order - usize::from(cyclic)
    } else if bezier {
        repeat.min(2)
    } else {
        1
    };
    let tail = if cyclic {
        2 * order - 1
    } else if endpoint {
        order
    } else {
        0
    };
    let n = points + order + if cyclic { order - 1 } else { 0 };
    let mut k = vec![0.; n];
    let offset = usize::from(endpoint && cyclic);
    let mut v = offset as f32;
    let mut r = head;
    for k in &mut k[offset..n - tail] {
        *k = v;
        r -= 1;
        if r == 0 {
            v += 1.;
            r = repeat;
        }
    }
    for i in 0..tail {
        k[n - tail + i] = v + k[i] - k[0];
    }
    k
}

pub(crate) fn lengths(n: usize, cyclic: bool, coordinate: impl Fn(usize) -> Vec3) -> Vec<f32> {
    let mut out = vec![0.];
    if n == 0 {
        return out;
    }
    let mut p = coordinate(0);
    for i in 1..n + usize::from(cyclic) {
        let q = coordinate(i % n);
        out.push(out.last().copied().unwrap_or(0.) + p.distance(q));
        p = q;
    }
    out
}
pub(crate) fn locate(lengths: &[f32], coordinate: f32, points: usize) -> (usize, usize, f32) {
    let k = lengths
        .partition_point(|&d| d <= coordinate)
        .saturating_sub(1)
        .min(lengths.len() - 1);
    if let Some(&next) = lengths.get(k + 1) {
        (
            k % points,
            (k + 1) % points,
            if next > lengths[k] {
                (coordinate - lengths[k]) / (next - lengths[k])
            } else {
                0.
            },
        )
    } else {
        (k % points, k % points, 0.)
    }
}
