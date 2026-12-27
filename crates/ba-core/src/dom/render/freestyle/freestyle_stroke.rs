//! Freestyle parameter-editor operations over projected stroke paths, in
//! Blender's order: chain, split, sort, geometry, attributes, caps and dashes.
use super::{
    freestyle_noise::{BlueprintRandom, Gradient, Pseudo, perlin_seed},
    view_map::{BORDER, CREASE, Edge, MARK, MATERIAL, Point, RIDGE, SILHOUETTE, SUGGESTIVE},
};
use ba_blend::{Blend, Value};
use glam::{DVec2, Vec2, Vec3};
use std::collections::{HashMap, VecDeque};

const POINT_LIMIT: usize = 262_144;

#[derive(Clone, Copy, Debug)]
pub(super) struct Knot {
    pub p: Point,
    pub side: f32,
    pen_up: bool,
}
impl Knot {
    fn lerp(self, b: Self, t: f32) -> Self {
        Self {
            p: self.p.lerp(b.p, t),
            side: if t < 0.5 { self.side } else { b.side },
            pen_up: if t < 1. { self.pen_up } else { b.pen_up },
        }
    }
}
#[derive(Clone)]
pub(super) struct Chain {
    pub points: Vec<Knot>,
    pub cyclic: bool,
}

fn key(p: Point, object: usize) -> ([i64; 3], usize) {
    (
        (p.world.as_dvec3() * 100_000.)
            .to_array()
            .map(|x| x.round() as i64),
        object,
    )
}

fn oriented(e: &Edge, rev: bool) -> [Knot; 2] {
    let side = if e.nature & (BORDER | SILHOUETTE) == 0 {
        0.
    } else if e.front_left ^ rev {
        1.
    } else {
        -1.
    };
    let [a, b] = if rev {
        [e.points[1], e.points[0]]
    } else {
        e.points
    };
    [a, b].map(|p| Knot {
        p,
        side,
        pen_up: false,
    })
}

pub(super) fn chain_lineart(edges: &[&Edge], same_object: bool) -> Vec<Chain> {
    chain_edges(edges, true, same_object, false, [true, false])
}

fn chain_edges(
    edges: &[&Edge],
    join: bool,
    same_object: bool,
    parameter_editor: bool,
    directions: [bool; 2],
) -> Vec<Chain> {
    let mut paths = Vec::new();
    if !join {
        return edges
            .iter()
            .map(|e| Chain {
                points: oriented(e, false).to_vec(),
                cyclic: false,
            })
            .collect();
    }
    let mut adjacent = HashMap::<_, Vec<(usize, bool)>>::new();
    let endpoint = |edge: &Edge, i| key(edge.points[i], if same_object { edge.object } else { 0 });
    for (i, e) in edges.iter().enumerate() {
        adjacent.entry(endpoint(e, 0)).or_default().push((i, false));
        adjacent.entry(endpoint(e, 1)).or_default().push((i, true));
    }
    let mut used = vec![false; edges.len()];
    for (seed, e) in edges.iter().enumerate() {
        if used[seed] {
            continue;
        }
        used[seed] = true;
        let mut points = VecDeque::from(oriented(e, false));
        let mut cyclic = false;
        for backward in directions {
            let mut current = seed;
            let mut rev = backward;
            loop {
                let from = edges[current];
                let neighbors = &adjacent[&endpoint(from, usize::from(!rev))];
                let available = neighbors.iter().copied().filter(|&(i, r)| {
                    !used[i] || (!parameter_editor && i == seed && r == backward && i != current)
                });
                let next = if parameter_editor {
                    if same_object {
                        // ChainSilhouetteIterator takes the first matching
                        // nature in priority order only when it is unambiguous.
                        let nature = [
                            SILHOUETTE, BORDER, CREASE, MATERIAL, MARK, SUGGESTIVE, RIDGE,
                        ]
                        .into_iter()
                        .find(|n| from.nature & n != 0)
                        .unwrap_or(0);
                        let mut candidates =
                            available.filter(|&(i, _)| edges[i].nature & nature != 0);
                        candidates.next().filter(|_| candidates.next().is_none())
                    } else {
                        available.into_iter().next()
                    }
                } else {
                    let [a, b] = oriented(from, rev);
                    let dir = (b.p.image - a.p.image).normalize_or_zero();
                    available.max_by(|&(i, r), &(j, s)| {
                        let score = |index, flip| {
                            let edge: &Edge = edges[index];
                            let [c, d] = oriented(edge, flip);
                            let similarity = if same_object && edge.nature & from.nature != 0 {
                                3.
                            } else {
                                0.
                            };
                            similarity + dir.dot((d.p.image - c.p.image).normalize_or_zero()) as f32
                        };
                        score(i, r).total_cmp(&score(j, s)).then_with(|| j.cmp(&i))
                    })
                };
                let Some((i, r)) = next else {
                    break;
                };
                if i == seed {
                    cyclic = true;
                    break;
                }
                used[i] = true;
                let [_, mut far] = oriented(edges[i], r);
                if backward {
                    far.side = -far.side;
                    points.push_front(far);
                } else {
                    points.push_back(far);
                }
                current = i;
                rev = r;
            }
            if cyclic {
                break;
            }
        }
        if parameter_editor && points.len() > 2 {
            cyclic = key(points[0].p, 0) == key(points[points.len() - 1].p, 0);
        }
        paths.push(Chain {
            points: points.into(),
            cyclic,
        });
    }
    paths
}

fn lengths(points: &[Knot]) -> Vec<f32> {
    let mut out = Vec::with_capacity(points.len());
    update_lengths(points, &mut out);
    out
}

fn update_lengths(points: &[Knot], out: &mut Vec<f32>) {
    out.clear();
    out.push(0.);
    for ab in points.windows(2) {
        out.push((f64::from(*out.last().unwrap()) + ab[0].p.image.distance(ab[1].p.image)) as f32);
    }
}
fn point_at(points: &[Knot], arc: &[f32], s: f32) -> Knot {
    let i = arc.partition_point(|x| *x < s).max(1).min(points.len() - 1);
    let length = arc[i] - arc[i - 1];
    points[i - 1].lerp(
        points[i],
        if length > 0. {
            ((s - arc[i - 1]) / length).clamp(0., 1.)
        } else {
            0.
        },
    )
}
fn slice(points: &[Knot], arc: &[f32], a: f32, b: f32) -> Vec<Knot> {
    let i = arc.partition_point(|&x| x <= a);
    let j = arc.partition_point(|&x| x < b);
    std::iter::once(point_at(points, arc, a))
        .chain(points[i.min(j)..j].iter().copied())
        .chain(std::iter::once(point_at(points, arc, b)))
        .collect()
}
fn tangent(points: &[Knot], i: usize) -> Vec2 {
    let a = points[i.saturating_sub(1)].p.image;
    let b = points[(i + 1).min(points.len() - 1)].p.image;
    (b - a).normalize_or_zero().as_vec2()
}
// Resampling retains the float arc abscissae of its parent segments.
// Measuring the rounded screen vertices again moves exact dash thresholds.
fn resample(points: &mut Vec<Knot>, step: f32, previous: &[f32]) -> Vec<f32> {
    let mut out = Vec::with_capacity(points.len());
    let mut arc = Vec::with_capacity(points.len());
    let step = f64::from(step.max(0.05));
    for (i, pair) in points.windows(2).enumerate() {
        out.push(pair[0]);
        arc.push(previous[i]);
        let len = pair[0].p.image.distance(pair[1].p.image);
        if len > step && out.len() < POINT_LIMIT {
            let count = ((len * 0.99 / step).ceil() as usize).min(POINT_LIMIT - out.len());
            let stride = step / len;
            let mut fraction = stride;
            for _ in 1..count {
                let t = fraction as f32;
                out.push(pair[0].lerp(pair[1], t));
                arc.push((1. - t) * previous[i] + t * previous[i + 1]);
                fraction += stride;
            }
        }
    }
    out.push(*points.last().unwrap());
    arc.push(*previous.last().unwrap());
    *points = out;
    arc
}
fn pairs(style: Value<'_>, split: bool) -> Vec<(f32, f32)> {
    let names = if split {
        [
            ["split_dash1", "split_gap1"],
            ["split_dash2", "split_gap2"],
            ["split_dash3", "split_gap3"],
        ]
    } else {
        [["dash1", "gap1"], ["dash2", "gap2"], ["dash3", "gap3"]]
    };
    names
        .into_iter()
        .filter_map(|[a, b]| {
            let a = style.int(a) as u16;
            let b = style.int(b) as u16;
            (a > 0 && b > 0).then_some((f32::from(a), f32::from(b)))
        })
        .collect()
}
/// SequentialSplit drives two stateful predicates on a CurvePointIterator.
/// Sampling restarts at every original vertex rather than marching along a
/// continuous arc, and the starting and stopping predicates count separately.
fn split_pattern(chains: Vec<Chain>, pattern: &[(f32, f32)]) -> Vec<Chain> {
    let (mut start_count, mut stop_count) = (0., 1.);
    let (mut start_phase, mut stop_phase) = (0, 0);
    let mut out = Vec::new();
    for chain in chains {
        let mut points = Vec::with_capacity(chain.points.len());
        for ab in chain.points.windows(2) {
            points.push(ab[0]);
            let distance = ab[0].p.image.distance(ab[1].p.image) as f32;
            if distance <= 1e-8 {
                continue;
            }
            let step = 1. / distance;
            let mut t = step;
            while t < 1. && points.len() < POINT_LIMIT {
                points.push(ab[0].lerp(ab[1], t));
                t += step;
            }
        }
        points.push(*chain.points.last().unwrap());
        let last = points.len() - 1;
        let mut start = 0;
        let mut remaining = POINT_LIMIT;
        while start < last && remaining > 1 {
            let mut stop = start + 1;
            while stop < last {
                stop += 1;
                if start_count > 0. {
                    start_count = 0.;
                    stop_count = 1.;
                    start_phase = 0;
                    stop_phase = 0;
                }
                stop_count += 1.;
                if (stop_count - pattern[stop_phase].0).abs() < 0.5 {
                    stop_count = 1.;
                    stop_phase = (stop_phase + 1) % pattern.len();
                    break;
                }
            }
            let segment = &points[start..=(start + remaining - 1).min(stop)];
            remaining -= segment.len();
            if segment
                .windows(2)
                .any(|ab| ab[0].p.image.distance_squared(ab[1].p.image) > 1e-16)
            {
                out.push(Chain {
                    points: segment.to_vec(),
                    cyclic: false,
                });
            }
            while start < last {
                start += 1;
                start_count += 1.;
                let (dash, gap) = pattern[start_phase];
                if (start_count - dash - gap).abs() < 0.5 {
                    start_count = 0.;
                    start_phase = (start_phase + 1) % pattern.len();
                    break;
                }
            }
        }
    }
    out
}

fn split(chains: Vec<Chain>, style: Value<'_>) -> Vec<Chain> {
    let flags = style.int("flag");
    if flags & ((1 << 3) | (1 << 7) | (1 << 8) | (1 << 9) | (1 << 10)) == 0 {
        return chains;
    }
    let pattern = if flags & (1 << 10) != 0 {
        pairs(style, true)
    } else {
        Vec::new()
    };
    let mut out = Vec::new();
    for ch in chains {
        let p = &ch.points;
        let arc = lengths(p);
        let total = *arc.last().unwrap();
        let mut cuts = vec![0.];
        let v = |name| style.float(name) as f32;
        for i in 1..p.len() - 1 {
            let a = (p[i].p.image - p[i - 1].p.image).normalize_or_zero();
            let b = (p[i + 1].p.image - p[i].p.image).normalize_or_zero();
            let angle = a.dot(b).clamp(-1., 1.).acos() as f32;
            if (flags & (1 << 3) != 0 && p[i - 1].p.material != p[i].p.material)
                || (flags & (1 << 7) != 0 && angle < v("min_angle"))
                || (flags & (1 << 8) != 0 && angle > v("max_angle"))
            {
                cuts.push(arc[i]);
            }
        }
        if flags & (1 << 9) != 0 {
            let step = v("split_length").max(1.);
            cuts.extend(
                (1..((total / step).ceil() as usize).min(POINT_LIMIT)).map(|i| i as f32 * step),
            );
        }
        cuts.push(total);
        cuts.sort_unstable_by(f32::total_cmp);
        if cuts.len() == 2 {
            out.push(ch);
            continue;
        }
        for w in cuts.windows(2) {
            let [a, b] = [w[0], w[1]];
            if b - a < 1e-4 {
                continue;
            }
            out.push(Chain {
                points: slice(p, &arc, a, b),
                cyclic: false,
            });
        }
    }
    if pattern.is_empty() {
        out
    } else {
        split_pattern(out, &pattern)
    }
}

fn integrated(points: &[Knot], f: impl Fn(&Knot) -> f32, mode: i64) -> f32 {
    match mode {
        2 => points.iter().map(f).fold(f32::INFINITY, f32::min),
        3 => points.iter().map(f).fold(f32::NEG_INFINITY, f32::max),
        4 => f(&points[0]),
        5 => f(points.last().unwrap()),
        _ => points.iter().map(f).sum::<f32>() / points.len() as f32,
    }
}
fn len(chain: &Chain) -> f32 {
    chain
        .points
        .windows(2)
        .map(|p| p[0].p.image.distance(p[1].p.image) as f32)
        .sum()
}

pub(super) fn ordered(edges: &[&Edge], style: Value<'_>) -> Vec<Chain> {
    let flags = style.int("flag");
    let join = flags & (1 << 6) == 0;
    let mut chains = chain_edges(edges, join, flags & 2 != 0, style.int("chaining") != 2, [false, true]);
    if join && style.int("chaining") == 2 {
        let rounds = style.int("rounds").clamp(1, 1000) as usize;
        for chain in &mut chains {
            let len = chain.points.len();
            let rounds = rounds.min((POINT_LIMIT / (len - 1)).max(1));
            for i in 1..rounds {
                if chain.cyclic || i % 2 == 0 {
                    chain.points.extend_from_within(1..len);
                } else {
                    for j in (0..len - 1).rev() {
                        let mut p = chain.points[j];
                        p.side = -p.side;
                        chain.points.push(p);
                    }
                }
            }
        }
    }
    let mut chains = split(chains, style);
    let integration = style.int("integration_type");
    if flags & (1 << 11) == 0 {
        let key = style.int("sort_key");
        let reverse = flags & (1 << 12) != 0;
        let mode = |c: &Chain| match key {
            2 => len(c),
            3 => integrated(&c.points, |p| p.p.image.x as f32, integration),
            4 => integrated(&c.points, |p| -p.p.image.y as f32, integration),
            _ => integrated(&c.points, |p| -p.p.depth, integration),
        };
        chains.sort_by_cached_key(|c| {
            let value = mode(c) * if reverse { 1. } else { -1. };
            let bits = value.to_bits() as i32;
            bits ^ ((bits >> 31) & i32::MAX)
        });
    }
    if flags & 48 != 0 {
        chains.retain(|c| {
            let length = len(c);
            (flags & 16 == 0 || length >= style.float("min_length") as f32)
                && (flags & 32 == 0 || length <= style.float("max_length") as f32)
        });
    }
    if flags & (1 << 14) != 0 {
        chains.truncate(style.int("chain_count").max(0) as usize);
    }
    chains
}

#[derive(Default)]
pub(super) struct Randomness {
    pseudo: Option<Box<Pseudo>>,
    blueprint: Option<Box<BlueprintRandom>>,
}
impl Randomness {
    fn pseudo(&mut self) -> &mut Pseudo {
        self.pseudo.get_or_insert_with(|| Box::new(Pseudo::new()))
    }
}

pub(super) struct Geometry<'a> {
    modifier: Value<'a>,
    gradient: Option<Box<Gradient>>,
}
pub(super) fn geometry(style: Value<'_>) -> Vec<Geometry<'_>> {
    style
        .list("geometry_modifiers")
        .filter(|m| m.int("modifier.flags") & 1 != 0)
        .map(|modifier| {
            let gradient = matches!(modifier.int("modifier.type"), 9 | 10).then(|| {
                let seed = perlin_seed(modifier.int("seed"));
                Box::new(Gradient::new(seed))
            });
            Geometry { modifier, gradient }
        })
        .collect()
}
pub(super) fn simplify(points: &mut Vec<Knot>, eps: f32) {
    if points.len() < 3 || eps <= 0. {
        return;
    }
    let mut keep = vec![false; points.len()];
    keep[0] = true;
    keep[points.len() - 1] = true;
    let mut stack = vec![(0, points.len() - 1)];
    while let Some((a, b)) = stack.pop() {
        let p = points[a].p.image;
        let d = points[b].p.image - p;
        let e = d.length_squared();
        let mut best = (f64::from(eps).powi(2), a);
        for (i, k) in points.iter().enumerate().take(b).skip(a + 1) {
            let v = k.p.image - p;
            let t = if e > 0. {
                (v.dot(d) / e).clamp(0., 1.)
            } else {
                0.
            };
            let err = (v - d * t).length_squared();
            if err > best.0 {
                best = (err, i);
            }
        }
        if best.1 != a {
            keep[best.1] = true;
            stack.push((a, best.1));
            stack.push((best.1, b));
        }
    }
    let mut i = 0;
    points.retain(|_| {
        let result = keep[i];
        i += 1;
        result
    });
}

fn chord(points: &[Knot]) -> (DVec2, DVec2, f64) {
    let a = points[0].p.image;
    let u = points.last().unwrap().p.image - a;
    let denominator = u.length_squared().max(f64::MIN_POSITIVE);
    let error = points
        .iter()
        .map(|k| {
            let p = k.p.image - a;
            (p - u * (p.dot(u) / denominator).clamp(0., 1.)).length_squared()
        })
        .fold(0., f64::max)
        .sqrt();
    (a, u, error)
}

fn polygonize(points: &mut [Knot], tolerance: f32) {
    let arc = lengths(points);
    let length = *arc.last().unwrap();
    if length <= 1e-6 {
        return;
    }
    let mut pending = vec![(0, points.len() - 1)];
    while let Some((start, end)) = pending.pop() {
        let (a, u, error) = chord(&points[start..=end]);
        if end - start > 1 && error > f64::from(tolerance) {
            let mid = (start + end) / 2;
            pending.extend([(mid, end), (start, mid)]);
        } else {
            let shift = u.normalize_or_zero().perp() * error;
            for (k, s) in points[start..end].iter_mut().zip(&arc[start..end]) {
                k.p.image = a + u * f64::from(s / length) + shift;
            }
        }
    }
}

/// Stroke::Resample(int) preserves existing vertices and apportions new ones
/// by segment length, giving the remaining slots to longer segments first.
fn resample_count(points: &mut Vec<Knot>, target: usize, length: f32) {
    if points.len() >= target || length <= 0. {
        return;
    }
    let remaining = target - points.len();
    let mut segments = points
        .windows(2)
        .map(|ab| {
            let distance = ab[0].p.image.distance(ab[1].p.image);
            let n = (remaining as f64 * distance / f64::from(length)).floor() as usize;
            (distance as f32, n, false)
        })
        .collect::<Vec<_>>();
    let mut assigned = segments.iter().map(|s| s.1).sum::<usize>();
    let average = segments.iter().map(|s| s.0).sum::<f32>() / segments.len() as f32;
    for min in [average, 0.] {
        for (distance, n, extra) in &mut segments {
            if assigned >= remaining {
                break;
            }
            if !*extra && *distance > 0. && *distance >= min {
                *extra = true;
                *n += 1;
                assigned += 1;
            }
        }
    }
    if assigned != remaining {
        return;
    }
    let mut result = Vec::with_capacity(target);
    for (ab, (distance, n, _)) in points.windows(2).zip(segments) {
        result.push(ab[0]);
        if n == 0 {
            continue;
        }
        let step = f64::from((distance / (n + 1) as f32) / distance);
        for i in 1..=n {
            result.push(ab[0].lerp(ab[1], (i as f64 * step) as f32));
        }
    }
    result.push(*points.last().unwrap());
    *points = result;
}

fn blueprint(
    points: &mut Vec<Knot>,
    m: Value<'_>,
    length: f32,
    height: f32,
    rng: &mut BlueprintRandom,
) {
    let reflect = |p: Vec2| Vec2::new(p.x, height - p.y);
    let (lo, hi) = points.iter().map(|p| reflect(p.p.image.as_vec2())).fold(
        (Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)),
        |(lo, hi), p| (lo.min(p), hi.max(p)),
    );
    let rounds = m.int("rounds").clamp(1, 128) as usize;
    resample_count(points, 32 * rounds, length);
    let steps = points.len() / rounds;
    if steps < 2 {
        return;
    }
    let usable = steps * rounds;
    points.truncate(usable + usize::from(usable < points.len()));
    if m.int("flags") == 4 {
        if steps < 8 {
            return;
        }
        let len = m.float("backbone_length") as f32;
        let mut ends = [
            Vec2::new(lo.x - len, lo.y),
            Vec2::new(hi.x + len, lo.y),
            Vec2::new(hi.x, lo.y - len),
            Vec2::new(hi.x, hi.y + len),
            Vec2::new(hi.x + len, hi.y),
            Vec2::new(lo.x - len, hi.y),
            Vec2::new(lo.x, hi.y + len),
            Vec2::new(lo.x, lo.y - len),
        ];
        let r = m.int("random_backbone");
        if r > 0 {
            for (i, p) in ends.iter_mut().enumerate() {
                let (x, y) = if i % 4 < 2 { (r, r / 2) } else { (r / 2, r) };
                *p += Vec2::new(rng.jitter(x), rng.jitter(y));
            }
        }
        let side = steps / 4;
        for round in points[..usable].chunks_exact_mut(steps) {
            let mut begin = 0;
            for j in 0..4 {
                let end = if j == 3 { steps } else { begin + side };
                let delta = ends[j * 2 + 1] - ends[j * 2];
                for (i, k) in round[begin..end].iter_mut().enumerate() {
                    k.p.image = reflect(ends[j * 2] + delta * i as f32 / (end - begin - 1) as f32)
                        .as_dvec2();
                    k.pen_up = i + 1 == end - begin;
                }
                begin = end;
            }
        }
    } else {
        let circle = m.int("flags") == 1;
        let mut center = (lo + hi) * 0.5;
        let mut radius = center - lo;
        if circle {
            radius = Vec2::splat((radius.x + radius.y) * 0.5);
        }
        let r = m.int("random_radius");
        let c = m.int("random_center");
        // The Python circle shader mutates the mathutils center in place:
        // unlike the ellipse shader, it does not interpolate center jitter.
        for round in points[..usable].chunks_exact_mut(steps) {
            let old_radius = radius;
            let dx = rng.jitter(r);
            radius += Vec2::new(dx, if circle { dx } else { rng.jitter(r) });
            let old_center = center;
            center += Vec2::new(rng.jitter(c), rng.jitter(c));
            for (i, k) in round.iter_mut().enumerate() {
                let phase = i as f64 / (steps - 1) as f64;
                let (s, c) = (std::f64::consts::TAU * phase).sin_cos();
                let radius = old_radius + (radius - old_radius) * phase as f32;
                let center = if circle {
                    center
                } else {
                    old_center + (center - old_center) * phase as f32
                };
                k.p.image = reflect(center + radius * Vec2::new(c as f32, s as f32)).as_dvec2();
            }
        }
    }
}

fn apply_geometry(
    points: &mut Vec<Knot>,
    geometry: &Geometry<'_>,
    arc: &[f32],
    cyclic: &mut bool,
    frame_height: f32,
    randomness: &mut Randomness,
) {
    let m = geometry.modifier;
    if points.len() < 2 {
        return;
    }
    let v = |name| m.float(name) as f32;
    let typ = m.int("modifier.type");
    match typ {
        6 => {
            simplify(points, v("error") * 0.25);
            let mut smooth = Vec::with_capacity(points.len() * 4);
            smooth.push(points[0]);
            for i in 0..points.len() - 1 {
                let a = points[i];
                let b = points[i + 1];
                let distance = a.p.image.distance(b.p.image);
                let u = tangent(points, i).as_dvec2() * distance;
                let w = tangent(points, i + 1).as_dvec2() * distance;
                for step in 1..=4 {
                    let t = step as f32 * 0.25;
                    let s = 1. - t;
                    let mut k = a.lerp(b, t);
                    let (t, s) = (f64::from(t), f64::from(s));
                    k.p.image = a.p.image * (1. + 2. * t) * s * s
                        + u * t * s * s
                        + b.p.image * (3. - 2. * t) * t * t
                        - w * s * t * t;
                    smooth.push(k);
                }
            }
            *points = smooth;
        }
        7 | 17 => {
            let total = arc.last().copied().unwrap_or(0.).max(1e-7);
            let normals = (0..points.len())
                .map(|i| -tangent(points, i).perp())
                .collect::<Vec<_>>();
            for (i, point) in points.iter_mut().enumerate() {
                let delta = if typ == 7 {
                    let theta = f64::from(arc[i]) * std::f64::consts::TAU
                        / f64::from(v("wavelength").abs().max(1e-5))
                        + f64::from(v("phase"));
                    normals[i] * (v("amplitude") * theta.cos() as f32)
                } else {
                    normals[i] * (v("start") + (v("end") - v("start")) * (arc[i] / total))
                        + Vec2::new(v("x"), -v("y"))
                };
                point.p.image += delta.as_dvec2();
            }
        }
        8 => {
            let rng = randomness.pseudo();
            let mut init = f64::from(*arc.last().unwrap()) * 512.;
            let flags = m.int("flags");
            if flags & 2 != 0 {
                init += 512. * rng.random();
            }
            let scale = v("scale");
            let scale = if scale == 0. {
                0.
            } else {
                1. / f64::from(scale) / 512.
            };
            let mut previous = points[0].p.image + 2. * (points[0].p.image - points[1].p.image);
            for (k, s) in points.iter_mut().zip(arc) {
                let xy = k.p.image;
                let direction = (xy - previous).normalize_or_zero();
                let offset = rng.turbulence(
                    scale * f64::from(*s) + init,
                    m.int("octaves"),
                    flags & 1 != 0,
                );
                k.p.image -= direction.perp() * f64::from(v("amplitude")) * offset;
                previous = xy;
            }
        }
        9 | 10 => {
            let table = geometry.gradient.as_ref().unwrap();
            let (sin, cos) = f64::from(v("angle")).sin_cos();
            let direction = Vec2::new(cos as f32, -sin as f32);
            for (k, s) in points.iter_mut().zip(arc) {
                let q = if typ == 9 {
                    Vec2::new(*s, 0.)
                } else {
                    Vec2::new(
                        k.p.image.x as f32,
                        (f64::from(frame_height) - k.p.image.y) as f32,
                    )
                };
                let offset = table.turbulence(
                    q,
                    typ == 9,
                    v("frequency"),
                    v("amplitude"),
                    m.int("octaves"),
                );
                k.p.image = (k.p.image.as_vec2() + direction * offset).as_dvec2();
            }
        }
        11 => {
            let first = tangent(points, 0);
            let end = points.len() - 1;
            let last = tangent(points, end);
            points[0].p.image -= (first * v("backbone_length")).as_dvec2();
            points[end].p.image += (last * v("backbone_length")).as_dvec2();
        }
        12 => {
            let arc = lengths(points);
            let tip = v("tip_length");
            let length = *arc.last().unwrap();
            if length > tip * 2. {
                *points = slice(points, &arc, tip, length - tip);
                *cyclic = false;
            }
        }
        14 => polygonize(points, v("error")),
        15 => {
            let (a, u, error) = chord(points);
            let arc = lengths(points);
            let length = *arc.last().unwrap();
            if length > 1e-6 {
                let mut side = u.normalize_or_zero().perp();
                let normal = points
                    .windows(2)
                    .map(|ab| {
                        (ab[1].p.image - ab[0].p.image).normalize_or_zero().perp()
                            * f64::from(ab[0].side)
                    })
                    .sum::<DVec2>();
                if side.dot(normal) < 0. {
                    side = -side;
                }
                let shift = side * (error * 0.5 * f64::from(v("offset")));
                for (p, s) in points.iter_mut().zip(arc) {
                    p.p.image = a + u * f64::from(s / length) + shift;
                }
                *cyclic = false;
            }
        }
        16 => {
            let rng = randomness
                .blueprint
                .get_or_insert_with(|| Box::new(BlueprintRandom::new()));
            blueprint(points, m, *arc.last().unwrap(), frame_height, rng);
            *cyclic = false;
        }
        18 => {
            let pivot = match m.int("pivot") {
                2 => points[0].p.image,
                3 => points.last().unwrap().p.image,
                4 => {
                    let arc = lengths(points);
                    let total = *arc.last().unwrap();
                    let target = total * v("pivot_u");
                    let end = arc
                        .partition_point(|&x| x <= target)
                        .clamp(1, points.len() - 1);
                    let a = points[end - 1].p.image;
                    let b = points[end].p.image;
                    if total > 0. {
                        b + (b - a) * f64::from((target - arc[end]) / total)
                    } else {
                        b
                    }
                }
                5 => Vec2::new(v("pivot_x"), frame_height - v("pivot_y")).as_dvec2(),
                _ => points.iter().map(|p| p.p.image).sum::<DVec2>() / points.len() as f64,
            };
            let (sin, cos) = (-f64::from(v("angle"))).sin_cos();
            let scale = Vec2::new(v("scale_x"), v("scale_y")).as_dvec2();
            for k in points {
                let q = (k.p.image - pivot) * scale;
                k.p.image = pivot + DVec2::new(q.x * cos - q.y * sin, q.x * sin + q.y * cos);
            }
        }
        22 => simplify(points, v("tolerance")),
        _ => {}
    }
}

#[derive(Clone, Copy)]
pub(super) struct Sample {
    pub xy: Vec2,
    pub rgba: [f32; 4],
    pub left: f32,
    pub right: f32,
    pub arc: f32,
}
impl Sample {
    pub fn lerp(self, b: Self, t: f32) -> Self {
        Self {
            xy: self.xy.lerp(b.xy, t),
            rgba: std::array::from_fn(|i| self.rgba[i] + (b.rgba[i] - self.rgba[i]) * t),
            left: self.left + (b.left - self.left) * t,
            right: self.right + (b.right - self.right) * t,
            arc: self.arc + (b.arc - self.arc) * t,
        }
    }
}

pub(super) struct Styled {
    pub points: Vec<Sample>,
    pub caps: i64,
    pub cyclic: bool,
    pub length: f32,
}

fn blend(a: f32, b: f32, amount: f32, mode: i64) -> f32 {
    let c = match mode {
        1 => a + b,
        2 => a * b,
        3 => a - b,
        4 if b != 0. => a / b,
        4 => a,
        5 => (a - b).abs(),
        6 => a.min(b),
        7 => a.max(b),
        _ => b,
    };
    a + (c - a) * amount
}
fn color_blend(a: f32, b: f32, amount: f32, mode: i64) -> f32 {
    let c = match mode {
        4 => 1. - (1. - a) * (1. - b),
        5 => {
            if b == 0. {
                a
            } else {
                a / b
            }
        }
        6 => (a - b).abs(),
        7 => a.min(b),
        8 => a.max(b),
        9 => {
            if a < 0.5 {
                2. * a * b
            } else {
                1. - 2. * (1. - a) * (1. - b)
            }
        }
        10 => a / (1. - b).max(1e-6),
        11 => 1. - (1. - a) / b.max(1e-6),
        16 => (1. - b) * a * a + b * (1. - (1. - a).powi(2)),
        17 => a + 2. * b - 1.,
        _ => return blend(a, b, amount, mode),
    };
    a + (c - a) * amount
}
fn normalized(value: f32, min: f32, max: f32) -> f32 {
    if max == min {
        0.
    } else {
        ((value - min) / (max - min)).clamp(0., 1.)
    }
}

fn curve(m: Value<'_>, t: f32) -> f32 {
    let flags = m.int("flags");
    let t = if flags & 2 != 0 { 1. - t } else { t };
    if flags & 1 == 0 {
        return t;
    }
    let Some(mapping) = m.follow("curve") else {
        return t;
    };
    let n = mapping.int("cm.totpoint").clamp(0, 4096) as usize;
    let mut points = mapping
        .array("cm.curve")
        .take(n)
        .map(|p| (p.float("x"), p.float("y")));
    let Some(mut a) = points.next() else {
        return t;
    };
    if t <= a.0 {
        return a.1;
    }
    for b in points {
        if t <= b.0 {
            return a.1 + (b.1 - a.1) * normalized(t, a.0, b.0);
        }
        a = b;
    }
    a.1
}
fn ramp(m: Value<'_>, t: f32) -> [f32; 3] {
    let Some(v) = m.follow("color_ramp") else {
        return [t; 3];
    };
    let n = v.int("tot").clamp(0, 32) as usize;
    let Some(data) = v.field("data") else {
        return [t; 3];
    };
    let mut stops = (0..n).filter_map(|i| data.at(i));
    let Some(mut a) = stops.next() else {
        return [t; 3];
    };
    let rgb = |v: Value<'_>| ["r", "g", "b"].map(|c| v.float(c) as f32);
    for b in stops {
        if t <= b.float("pos") as f32 {
            let mut u = normalized(t, a.float("pos") as f32, b.float("pos") as f32);
            match v.int("ipotype") {
                1 => u = u * u * (3. - 2. * u),
                4 => u = 0.,
                _ => {}
            }
            let (a, b) = (rgb(a), rgb(b));
            return std::array::from_fn(|i| a[i] + (b[i] - a[i]) * u);
        }
        a = b;
    }
    rgb(a)
}

pub(super) struct Inputs<'a> {
    pub file: &'a Blend<'a>,
    pub eye: Vec3,
    pub targets: &'a HashMap<u64, Vec3>,
    pub thickness_scale: f32,
    pub frame_height: f32,
}
fn material(m: Value<'_>, p: Point, file: &Blend<'_>) -> ([f32; 3], f32) {
    let mat = file.get(p.material).filter(|v| v.ty() == "Material");
    let field = |name, fallback| mat.map_or(fallback, |v| v.float(name));
    let diffuse = |i| field(["r", "g", "b"][i], 0.8);
    let specular = |i| field(["specr", "specg", "specb"][i], 0.);
    let line = |i| mat.map_or([0., 0., 0., 1.], |v| v.floats::<4>("line_col"))[i];
    let gray = |color: [f32; 3]| (color, color[0] * 0.35 + color[1] * 0.45 + color[2] * 0.2);
    let scalar = |v| ([v; 3], v);
    match m.int("mat_attr") {
        1 => gray(std::array::from_fn(diffuse)),
        n @ 2..=4 => scalar(diffuse((n - 2) as usize)),
        5 => gray(std::array::from_fn(specular)),
        n @ 6..=8 => scalar(specular((n - 6) as usize)),
        9 => scalar(if mat.is_some() { 128. } else { 0. }),
        10 => scalar(1.),
        11 => gray(std::array::from_fn(line)),
        n @ 12..=15 => scalar(line((n - 12) as usize)),
        _ => scalar(0.),
    }
}

pub(super) fn shade(
    mut chain: Chain,
    style: Value<'_>,
    geometry: &[Geometry<'_>],
    inputs: &Inputs<'_>,
    randomness: &mut Randomness,
) -> Vec<Styled> {
    let mut arc = None;
    for modifier in geometry {
        let m = modifier.modifier;
        if chain.points.len() < 2 {
            return Vec::new();
        }
        if m.int("modifier.type") == 5 {
            let step = m.float("sampling");
            if step.is_finite() && step > 0. {
                let previous = arc.take().unwrap_or_else(|| lengths(&chain.points));
                arc = Some(resample(&mut chain.points, step, &previous));
            }
        } else {
            let mut previous = arc
                .take()
                .unwrap_or_else(|| Vec::with_capacity(chain.points.len()));
            // SamplingShader updates the stroke's measured length after
            // inserting its vertices. Noise uses this measured value, not
            // the interpolated abscissa used when applying the dash pattern.
            update_lengths(&chain.points, &mut previous);
            apply_geometry(
                &mut chain.points,
                modifier,
                &previous,
                &mut chain.cyclic,
                inputs.frame_height,
                randomness,
            );
        }
    }
    let points = &chain.points;
    if points.len() < 2 {
        return Vec::new();
    }
    let arc = arc.unwrap_or_else(|| lengths(points));
    let total = *arc.last().unwrap();
    if total <= 1e-5 || !total.is_finite() {
        return Vec::new();
    }
    let table = ["color_modifiers", "alpha_modifiers", "thickness_modifiers"].map(|key| {
        style
            .list(key)
            .filter(|m| m.int("modifier.flags") & 1 != 0)
            .map(|m| {
                let noise = (m.int("modifier.type") == 20).then(|| {
                    let seed = m.int("seed");
                    let offsets = randomness.pseudo().attribute_offsets(total, seed);
                    (offsets, 1. / f64::from(m.float("period")) / seed as f64)
                });
                (m, noise)
            })
            .collect::<Vec<_>>()
    });
    let v = |name| style.float(name) as f32;
    let color = [v("r"), v("g"), v("b")];
    let cap = style.int("caps");
    let mut samples = Vec::with_capacity(points.len());
    for (i, k) in points.iter().enumerate() {
        let t = arc[i] / total;
        let direction = tangent(points, i);
        let normal = -direction.perp();
        let angle = normal.y.atan2(normal.x).abs() / std::f32::consts::PI;
        let (mut rgb, mut alpha, mut width) = (color, v("alpha"), v("thickness"));
        let mut asym = 0.;
        for (channel, mods) in table.iter().enumerate() {
            for &(m, noise) in mods {
                let f = |name| m.float(name) as f32;
                let n = m.int("modifier.type");
                let blend_mode = m.int("modifier.blend");
                let impact = f("modifier.influence");
                let value = match n {
                    1 => t,
                    2 => normalized(
                        inputs.eye.distance(k.p.world),
                        f("range_min"),
                        f("range_max"),
                    ),
                    3 => {
                        let Some(target) = inputs.targets.get(&m.ptr("target")) else {
                            continue;
                        };
                        normalized(target.distance(k.p.world), f("range_min"), f("range_max"))
                    }
                    4 => material(m, k.p, inputs.file).1,
                    13 => normal.dot(Vec2::from_angle(-f("orientation"))).abs(),
                    19 => angle,
                    20 => {
                        let (offsets, scale) = noise.unwrap();
                        let [a, b] = offsets.map(|offset| {
                            randomness.pseudo().turbulence(
                                f64::from(arc[i]) * scale + offset,
                                2,
                                true,
                            ) as f32
                        });
                        if channel == 2 {
                            if m.int("flags") & 1 != 0 {
                                let l = width * 0.5 + asym;
                                let r = width * 0.5 - asym;
                                let l = blend(l, l + a * f("amplitude"), impact, blend_mode);
                                let r = blend(r, r + b * f("amplitude"), impact, blend_mode);
                                width = l + r;
                                asym = (l - r) * 0.5;
                            } else {
                                width = blend(
                                    width,
                                    width + (a + b) * f("amplitude"),
                                    impact,
                                    blend_mode,
                                );
                            }
                            continue;
                        }
                        (a + b).abs()
                    }
                    21 if k.p.crease > 0. => normalized(k.p.crease, f("min_angle"), f("max_angle")),
                    23 => normalized(k.p.curvature.abs(), f("min_curvature"), f("max_curvature")),
                    _ => continue,
                };
                match channel {
                    0 => {
                        let next = if n == 4
                            && m.int("flags") & 1 == 0
                            && matches!(m.int("mat_attr"), 1 | 5 | 11)
                        {
                            material(m, k.p, inputs.file).0
                        } else {
                            ramp(m, value)
                        };
                        rgb = std::array::from_fn(|j| {
                            color_blend(rgb[j], next[j], impact, blend_mode)
                        });
                    }
                    1 => alpha = blend(alpha, curve(m, value), impact, blend_mode),
                    _ => {
                        let (min, max) = if matches!(n, 13 | 19 | 21 | 23) {
                            (f("min_thickness"), f("max_thickness"))
                        } else {
                            (f("value_min"), f("value_max"))
                        };
                        width = blend(
                            width,
                            min + curve(m, value) * (max - min),
                            impact,
                            blend_mode,
                        );
                    }
                }
            }
        }
        let mut left = match style.int("thickness_position") {
            2 => 1.,
            3 => 0.,
            4 => 1. - v("thickness_ratio"),
            _ => 0.5,
        };
        if k.side == 0. {
            left = 0.5;
        } else if k.side < 0. {
            left = 1. - left;
        }
        let width = (width * inputs.thickness_scale).clamp(0., 8192.);
        samples.push(Sample {
            xy: k.p.image.as_vec2(),
            rgba: [rgb[0], rgb[1], rgb[2], alpha.clamp(0., 1.)],
            left: (left * width + asym).max(0.),
            right: ((1. - left) * width - asym).max(0.),
            arc: arc[i],
        });
    }
    let pattern = if style.int("flag") & 4 != 0 {
        pairs(style, false)
    } else {
        Vec::new()
    };
    if pattern.is_empty() {
        if points.iter().all(|p| !p.pen_up) {
            return vec![Styled {
                points: samples,
                cyclic: chain.cyclic,
                caps: cap,
                length: total,
            }];
        }
        let mut start = 0;
        let mut out = Vec::new();
        for (i, k) in points.iter().enumerate() {
            if k.pen_up || i + 1 == points.len() {
                if i > start {
                    out.push(Styled {
                        points: samples[start..=i].to_vec(),
                        cyclic: false,
                        caps: 1,
                        length: total,
                    });
                }
                start = i + 1;
            }
        }
        return out;
    }
    let mut run = Vec::new();
    let mut out = Vec::new();
    let mut gap = false;
    let mut phase = 0;
    let mut start = 0.;
    let mut sample = |pos: f32, point: Sample, pen_up: bool| {
        let pos = f64::from(pos);
        let period = if gap {
            pattern[phase].1
        } else {
            pattern[phase].0
        };
        if pos - start + 1. > f64::from(period) {
            if gap {
                phase = (phase + 1) % pattern.len();
            }
            gap = !gap;
            start = pos;
        }
        if !gap && !pen_up {
            run.push(point);
        } else if !run.is_empty() {
            run.push(point);
            out.push(Styled {
                points: std::mem::take(&mut run),
                cyclic: false,
                caps: 1,
                length: total,
            });
        }
    };
    let mut remaining = POINT_LIMIT;
    for i in 1..samples.len() {
        sample(arc[i - 1], samples[i - 1], points[i - 1].pen_up);
        let len = points[i].p.image.distance(points[i - 1].p.image);
        let count = (len * 0.99).ceil() as usize;
        let stride = 1. / len;
        let mut fraction = stride;
        for _ in 1..count.min(remaining) {
            let t = fraction as f32;
            sample(
                (1. - t) * arc[i - 1] + t * arc[i],
                samples[i - 1].lerp(samples[i], t),
                points[i - 1].pen_up,
            );
            fraction += stride;
        }
        remaining = remaining.saturating_sub(count);
    }
    sample(
        total,
        *samples.last().unwrap(),
        points.last().unwrap().pen_up,
    );
    if run.len() > 1 {
        out.push(Styled {
            points: run,
            cyclic: false,
            caps: 1,
            length: total,
        });
    }
    out
}

#[cfg(test)]
#[test]
fn parity_freestyle_sampling_keeps_dash_abscissae() {
    let knot = |x| Knot {
        p: Point {
            image: DVec2::new(x, 0.),
            ..Point::default()
        },
        side: 0.,
        pen_up: false,
    };
    // This is the projected length of the reference occluder's first edge.
    let mut knots = vec![knot(97.60000228881836), knot(189.60000038146973)];
    let arc = lengths(&knots);
    let sampled = resample(&mut knots, 10., &arc);
    assert_eq!(sampled[2], 20.);
    assert_eq!(sampled[3], f32::from_bits(30f32.to_bits() + 1));
    // The synthesized 31 px sample crosses Blender's strict 13 px dash
    // threshold after the preceding gap ends at 19 px.
    let t = (1. / knots[3].p.image.distance(knots[4].p.image)) as f32;
    let next = (1. - t) * sampled[3] + t * sampled[4];
    assert!(f64::from(next) - 19. + 1. > 13.);
}
