use ba_blend::{Value, grease_pencil as gp};
use glam::Vec3;

pub(crate) fn update_bezier_handles(
    p: Vec3, neighbors: Option<[Vec3; 2]>, kinds: [i32; 2],
    mut h: [Vec3; 2], align_both: bool,
) -> [Vec3; 2] {
    let align = |other: Vec3, this: Vec3| {
        let d = (other - p).normalize_or_zero();
        if d == Vec3::ZERO { this } else { p - d * (this - p).length() }
    };
    if let Some([prev, next]) = neighbors {
        if kinds.contains(&1) {
            let a = p - prev;
            let b = next - p;
            let la = a.length();
            let lb = b.length();
            let la = if la == 0. { 1. } else { la };
            let lb = if lb == 0. { 1. } else { lb };
            let dir = a / la + b / lb;
            let len = dir.length() * 2.5614;
            if len != 0. {
                if kinds[0] == 1 { h[0] = p - dir * (la.min(lb*5.) / len); }
                if kinds[1] == 1 { h[1] = p + dir * (lb.min(la*5.) / len); }
            }
        }
        if kinds[0] == 2 { h[0] = p + (prev - p) / 3.; }
        if kinds[1] == 2 { h[1] = p + (next - p) / 3.; }
        if kinds[0] == 3 && kinds[1] != 3 { h[0] = align(h[1], h[0]); }
        if kinds[1] == 3 && kinds[0] != 3 { h[1] = align(h[0], h[1]); }
    }
    if align_both && kinds == [3, 3] {
        let [a,b] = h.map(|h| h-p);
        let [la,lb] = [a.length(),b.length()];
        if la == 0. { return [p-b,h[1]]; }
        if lb == 0. { return [h[0],p-a]; }
        let axis = a/la + b/lb;
        let len = axis.length();
        if len > 0.0001 * (la+lb) {
            let axis = axis / len;
            h = [a,b].map(|d| p + (d - axis*d.dot(axis)).normalize_or_zero()*d.length());
        }
    }
    h
}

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
        let attr = |key: &'static str| gp::attr(drawing, gp::GEOMETRY, key);
        let int = |key: &'static str, i, default| attr(key).and_then(|a| a.int(i)).unwrap_or(default);
        let weight = attr("nurbs_weight");
        Self::read_columns(i, start..end, int, |key, j| attr(key)?.float(j),
            weight.map(|a| move |j| a.float::<1>(j).map_or(1., |w| w[0])),
            |n, order| {
                let offset = offsets.windows(2).take(i).enumerate()
                    .filter(|(i, _)| int("curve_type", *i, 0) == 3 && int("knots_mode", *i, 0) == 4)
                    .map(|(i, r)| r[1] - r[0] + int("nurbs_order", i, 4).max(0) as usize)
                    .sum::<usize>();
                let bytes = drawing.data("geometry.custom_knots")?.get(4 * offset..4 * (offset + n + order))?;
                let knots: Vec<_> = bytes.as_chunks::<4>().0.iter().map(|&x| drawing.header().endian.f32(x)).collect();
                (knots.iter().all(|x| x.is_finite()) && knots.windows(2).all(|x| x[0] <= x[1])).then_some(knots)
            })
    }

    pub(crate) fn read_columns(
        i: usize, points: std::ops::Range<usize>,
        int: impl Fn(&'static str, usize, i32) -> i32,
        vector: impl Fn(&'static str, usize) -> Option<[f32; 3]>,
        weight: Option<impl Fn(usize) -> f32>,
        custom_knots: impl FnOnce(usize, usize) -> Option<Vec<f32>>,
    ) -> Self {
        let resolution = int("resolution", i, 12).max(1) as usize;
        match int("curve_type", i, 0) {
            0 => Self::Catmull(resolution),
            2 => {
                let handles = points.map(|j| Some([
                    (Vec3::from_array(vector("handle_left", j)?), int("handle_type_left", j, 0)),
                    (Vec3::from_array(vector("handle_right", j)?), int("handle_type_right", j, 0)),
                ])).collect::<Option<Vec<_>>>();
                handles.map_or(Self::Poly, |handles| Self::Bezier { resolution, handles })
            }
            3 => {
                let order = int("nurbs_order", i, 4).max(0) as usize;
                let cyclic = int("cyclic", i, 0) != 0;
                let mode = int("knots_mode", i, 0);
                let n = points.len();
                if order < 2 || n < order || mode == 2 && n == order
                    || cyclic && (mode == 2 || mode == 3) && n % (order - 1) != 0 {
                    return Self::Poly;
                }
                let knots = if mode == 4 {
                    custom_knots(n, order).map(|mut k| {
                        if cyclic { gp::extend_cyclic_knots(&mut k, order); }
                        k
                    }).unwrap_or_else(|| knots(n, order, 0, cyclic))
                } else {
                    knots(n, order, mode, cyclic)
                };
                let weights = weight.map_or_else(Vec::new, |w| points.map(w).collect());
                Self::Nurbs { resolution, order, knots, weights }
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
        emit: impl FnMut(Vec3, &[(usize, f32)]),
    ) -> bool {
        self.sample_prefix(n,cyclic,usize::MAX,coordinate,emit)
    }

    pub(crate) fn sample_prefix(
        &self, n:usize, cyclic:bool, mut left_to_emit:usize,
        coordinate:impl Fn(usize)->Vec3, mut emit:impl FnMut(Vec3,&[(usize,f32)]),
    )->bool {
        macro_rules! point {
            ($p:expr,$weights:expr) => {{
                if left_to_emit==0 { return true; }
                left_to_emit-=1;
                emit($p,$weights);
            }};
        }
        if n <= 1 { return false; }
        if left_to_emit==0 { return !matches!(self,Self::Poly); }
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
                        point!(p,&weights);
                    }
                }
                if !cyclic {
                    point!(coordinate(n - 1), &[(n - 1, 1.)]);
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
                    let step=1./count as f32;
                    let step2=step*step;
                    let r1=3.*(ar-a)*step;
                    let r2=3.*(a-2.*ar+bl)*step2;
                    let r3=(b-a+3.*(ar-bl))*(step2*step);
                    let (mut p,mut d,mut dd,ddd)=(a,r1+r2+r3,2.*r2+6.*r3,6.*r3);
                    for k in 0..count {
                        let t=k as f32 / count as f32;
                        point!(p,&[(i,1.-t),(j,t)]);
                        p+=d; d+=dd; dd+=ddd;
                    }
                }
                if !cyclic {
                    point!(coordinate(n - 1), &[(n - 1, 1.)]);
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
                        left_to_emit-=1;
                    }
                    left_to_emit==0
                };
                for span in spans.filter(|&s| knots[s + 1] > knots[s]) {
                    let delta = (knots[span + 1] - knots[span]) / *resolution as f32;
                    for k in 0..*resolution {
                        if emit_point(span, knots[span] + k as f32 * delta) { return true; }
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

pub(super) fn knots(points: usize, order: usize, mode: i32, cyclic: bool) -> Vec<f32> {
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
