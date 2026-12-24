use glam::DVec2;
use std::f64::consts::FRAC_PI_2;

#[derive(Clone, Copy, Debug)]
pub struct Box2 {
    pub min: DVec2,
    pub max: DVec2,
}
impl Box2 {
    pub const UNIT: Self = Self {
        min: DVec2::ZERO,
        max: DVec2::ONE,
    };
    pub fn of(points: impl IntoIterator<Item = DVec2>) -> Option<Self> {
        let mut points = points.into_iter();
        let p = points.next()?;
        Some(points.fold(Self { min: p, max: p }, |b, p| {
            b.union(Self { min: p, max: p })
        }))
    }
    pub fn size(self) -> DVec2 {
        self.max - self.min
    }
    pub fn union(self, b: Self) -> Self {
        Self {
            min: self.min.min(b.min),
            max: self.max.max(b.max),
        }
    }
    fn contains(self, b: Self) -> bool {
        self.min.cmple(b.min).all() && self.max.cmpge(b.max).all()
    }
    fn overlaps(self, b: Self) -> bool {
        self.min.cmplt(b.max).all() && self.max.cmpgt(b.min).all()
    }
}

#[derive(Clone, Copy)]
pub enum Margin {
    Scaled,
    Add,
    Fraction,
}
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum Rotation {
    None,
    Cardinal,
    Any,
    AxisAligned,
    AxisX,
    AxisY,
}

#[derive(Clone, Copy)]
pub struct PackOptions {
    pub margin: f64,
    pub margin_method: Margin,
    pub rotation: Rotation,
    pub scale: bool,
    pub region: Box2,
}

#[derive(Clone, Copy, Debug)]
pub struct Transform {
    source: DVec2,
    target: DVec2,
    angle: f64,
    scale: f64,
}
impl Transform {
    pub fn apply(self, p: DVec2) -> DVec2 {
        (rotate(p, self.angle) - self.source) * self.scale + self.target
    }
}

fn rotate(p: DVec2, angle: f64) -> DVec2 {
    if angle == 0. {
        return p;
    }
    let (s, c) = angle.sin_cos();
    DVec2::new(p.x * c - p.y * s, p.x * s + p.y * c)
}

pub struct Island {
    bounds: Box2,
    angle: f64,
    locked: bool,
    // Convex pieces in source UV coordinates. Empty means AABB.
    pieces: Vec<Vec<DVec2>>,
}
impl Island {
    pub fn new(
        points: impl Iterator<Item = DVec2> + Clone,
        rotation: Rotation,
        locked: bool,
    ) -> Option<Self> {
        if locked || matches!(rotation, Rotation::None | Rotation::Cardinal) {
            return Some(Self {
                bounds: Box2::of(points)?,
                angle: 0.,
                locked,
                pieces: Vec::new(),
            });
        }
        let hull = convex_hull(points.collect());
        let mut best = Box2::of(hull.iter().copied())?;
        let mut angle = 0.;
        let mut supports = [0; 4];
        for i in 0..hull.len() {
            let edge = hull[(i + 1) % hull.len()] - hull[i];
            let Some(x) = edge.try_normalize() else {
                continue;
            };
            let y = x.perp();
            for (j, d) in [x, y, -x, -y].into_iter().enumerate() {
                if i == 0 {
                    supports[j] = (0..hull.len())
                        .max_by(|&a, &b| hull[a].dot(d).total_cmp(&hull[b].dot(d)))
                        .unwrap();
                    continue;
                }
                for _ in 1..hull.len() {
                    let n = (supports[j] + 1) % hull.len();
                    if hull[n].dot(d) <= hull[supports[j]].dot(d) {
                        break;
                    }
                    supports[j] = n;
                }
            }
            let candidate = Box2 {
                min: DVec2::new(hull[supports[2]].dot(x), hull[supports[3]].dot(y)),
                max: DVec2::new(hull[supports[0]].dot(x), hull[supports[1]].dot(y)),
            };
            let size = candidate.size();
            if size.x * size.y < best.size().x * best.size().y {
                best = candidate;
                angle = -x.y.atan2(x.x);
            }
        }
        let size = best.size();
        if (rotation == Rotation::AxisX && size.y > size.x)
            || (rotation == Rotation::AxisY && size.x > size.y)
        {
            angle += FRAC_PI_2;
        }
        Some(Self {
            bounds: Box2::of(hull.into_iter().map(|p| rotate(p, angle)))?,
            angle,
            locked,
            pieces: Vec::new(),
        })
    }

    pub fn set_pieces(&mut self, pieces: Vec<Vec<DVec2>>) {
        self.pieces = pieces;
    }

    pub fn set_hull(&mut self, points: Vec<DVec2>) {
        let hull = convex_hull(points);
        if hull.len() >= 3 {
            self.pieces = vec![hull];
        }
    }
}

fn convex_hull(mut points: Vec<DVec2>) -> Vec<DVec2> {
    points.sort_unstable_by(|a, b| a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len() <= 2 {
        return points;
    }
    let mut hull = Vec::<DVec2>::with_capacity(points.len());
    for iter in [false, true] {
        let start = hull.len();
        for j in 0..points.len() {
            let p = points[if iter { points.len() - 1 - j } else { j }];
            while hull.len() > start + 1 {
                let k = hull.len();
                if (hull[k - 1] - hull[k - 2]).perp_dot(p - hull[k - 1]) > 0. {
                    break;
                }
                hull.pop();
            }
            hull.push(p);
        }
        hull.pop();
    }
    hull
}

// Split every intersected free rectangle, then remove redundant rectangles.
fn occupy(free: &mut Vec<Box2>, used: Box2) {
    let mut i = free.len();
    while i > 0 {
        i -= 1;
        let b = free[i];
        if !b.overlaps(used) {
            continue;
        }
        free.swap_remove(i);
        for r in [
            Box2 {
                min: b.min,
                max: DVec2::new(used.min.x, b.max.y),
            },
            Box2 {
                min: DVec2::new(used.max.x, b.min.y),
                max: b.max,
            },
            Box2 {
                min: b.min,
                max: DVec2::new(b.max.x, used.min.y),
            },
            Box2 {
                min: DVec2::new(b.min.x, used.max.y),
                max: b.max,
            },
        ] {
            if r.min.cmplt(r.max).all() && b.contains(r) {
                free.push(r);
            }
        }
    }
    let mut i = free.len();
    while i > 0 {
        i -= 1;
        if free
            .iter()
            .enumerate()
            .any(|(j, r)| j != i && r.contains(free[i]))
        {
            free.swap_remove(i);
        }
    }
}

#[derive(Clone, Copy)]
struct Placement {
    min: DVec2,
    turned: bool,
}

fn place(
    islands: &[Island],
    order: &[usize],
    region: Box2,
    scale: f64,
    pad: f64,
    rotation: Rotation,
) -> Option<Vec<Placement>> {
    let can_turn = matches!(
        rotation,
        Rotation::Any | Rotation::Cardinal | Rotation::AxisAligned
    );
    let mut placed = vec![
        Placement {
            min: region.min,
            turned: false
        };
        islands.len()
    ];
    let mut free = vec![region];
    let locked = islands.iter().any(|s| s.locked);
    for s in islands.iter().filter(|s| s.locked) {
        occupy(
            &mut free,
            Box2 {
                min: s.bounds.min - DVec2::splat(pad),
                max: s.bounds.max + DVec2::splat(pad),
            },
        );
    }
    if !locked && order.len() > 256 {
        // A shelf pass avoids quadratic free-space fragmentation on large selections.
        let mut p = region.min;
        let mut height: f64 = 0.;
        for &i in order {
            let mut size = islands[i].bounds.size() * scale + DVec2::splat(2. * pad);
            let turned = can_turn && size.y > size.x && size.y <= region.size().x;
            if turned {
                size = DVec2::new(size.y, size.x);
            }
            if p.x + size.x > region.max.x {
                p.x = region.min.x;
                p.y += height;
                height = 0.;
            }
            if p.x + size.x > region.max.x || p.y + size.y > region.max.y {
                return None;
            }
            placed[i] = Placement {
                min: p + DVec2::splat(pad),
                turned,
            };
            p.x += size.x;
            height = height.max(size.y);
        }
        return Some(placed);
    }
    let mut extent = DVec2::ZERO;
    for &i in order {
        let s = &islands[i];
        let size = s.bounds.size() * scale + DVec2::splat(2. * pad);
        let mut best = None::<((f64, f64, f64), Box2, bool)>;
        for r in &free {
            for turned in [false, true] {
                if turned && (!can_turn || size.x == size.y) {
                    continue;
                }
                let wh = if turned {
                    DVec2::new(size.y, size.x)
                } else {
                    size
                };
                let max = r.min + wh;
                if max.cmpgt(r.max + 1e-13 * region.size()).any() {
                    continue;
                }
                let v = extent.max(max - region.min) / region.size();
                let score = (v.max_element(), v.x * v.y, r.min.y + r.min.x);
                if best.as_ref().is_none_or(|(old, _, _)| score < *old) {
                    best = Some((score, Box2 { min: r.min, max }, turned));
                }
            }
        }
        let (_, b, turned) = best?;
        extent = extent.max(b.max - region.min);
        placed[i] = Placement {
            min: b.min + DVec2::splat(pad),
            turned,
        };
        occupy(&mut free, b);
    }
    Some(placed)
}

struct Footprint {
    pieces: Vec<Vec<DVec2>>,
    size: DVec2,
}

fn footprint(s: &Island, turned: bool, scale: f64) -> Footprint {
    let (angle, source, size) = placement_geometry(s, turned);
    let size = size * scale;
    let pieces = if s.pieces.is_empty() {
        vec![vec![
            DVec2::ZERO,
            DVec2::new(size.x, 0.),
            size,
            DVec2::new(0., size.y),
        ]]
    } else {
        s.pieces
            .iter()
            .map(|piece| {
                piece
                    .iter()
                    .map(|&v| (rotate(v, angle) - source) * scale)
                    .collect()
            })
            .collect()
    };
    Footprint { pieces, size }
}

fn placement_geometry(s: &Island, turned: bool) -> (f64, DVec2, DVec2) {
    let size = s.bounds.size();
    if turned {
        (
            s.angle + FRAC_PI_2,
            DVec2::new(-s.bounds.max.y, s.bounds.min.x),
            DVec2::new(size.y, size.x),
        )
    } else {
        (s.angle, s.bounds.min, size)
    }
}

// Separating-axis tests on convex pieces. Padding each projection makes the
// clearance conservative even when the two closest points are both vertices.
fn overlap(a: &Footprint, a_origin: DVec2, b: &Footprint, b_origin: DVec2, margin: f64) -> bool {
    let d = DVec2::splat(margin);
    let shift = a_origin - b_origin;
    let offset = Box2 {
        min: shift - d,
        max: shift + a.size + d,
    };
    if !offset.overlaps(Box2 {
        min: DVec2::ZERO,
        max: b.size,
    }) {
        return false;
    }
    a.pieces.iter().any(|a| {
        b.pieces.iter().any(|b| {
            ![a, b].into_iter().any(|p| {
                (0..p.len()).any(|i| {
                    let Some(axis) = (p[(i + 1) % p.len()] - p[i]).perp().try_normalize() else {
                        return false;
                    };
                    let interval = |p: &[DVec2]| {
                        p.iter()
                            .map(|v| axis.dot(*v))
                            .fold((f64::INFINITY, f64::NEG_INFINITY), |(lo, hi), d| {
                                (lo.min(d), hi.max(d))
                            })
                    };
                    let (a, b) = (interval(a), interval(b));
                    let d = axis.dot(shift);
                    a.1 + d + margin <= b.0 + 1e-13 || b.1 + margin <= a.0 + d + 1e-13
                })
            })
        })
    })
}

fn place_geometry(
    islands: &[Island],
    order: &[usize],
    region: Box2,
    scale: f64,
    pad: f64,
    rotation: Rotation,
) -> Option<Vec<Placement>> {
    let can_turn = matches!(
        rotation,
        Rotation::Any | Rotation::Cardinal | Rotation::AxisAligned
    );
    let mut placed = vec![
        Placement {
            min: region.min,
            turned: false
        };
        islands.len()
    ];
    let mut occupied: Vec<_> = islands
        .iter()
        .filter(|s| s.locked)
        .map(|s| (footprint(s, false, 1.), s.bounds.min))
        .collect();
    let lo = region.min + DVec2::splat(pad);
    for &i in order {
        let island = &islands[i];
        let mut best = None::<(f64, Placement)>;
        for turned in [false, true] {
            if turned && !can_turn {
                continue;
            }
            let (_, _, size) = placement_geometry(island, turned);
            let upper = region.max - DVec2::splat(pad) - scale * size;
            if upper.cmplt(lo).any() {
                continue;
            }
            let mut xs = vec![lo.x, upper.x];
            let mut ys = vec![lo.y, upper.y];
            for (b, min) in &occupied {
                let max = *min + b.size;
                xs.extend([min.x, max.x + 2. * pad, min.x - size.x * scale - 2. * pad]);
                ys.extend([min.y, max.y + 2. * pad, min.y - size.y * scale - 2. * pad]);
            }
            // Search within bounding boxes too so e.g. the empty corner of an
            // L-shaped chart can fit a smaller chart.
            for j in 1..8 {
                let sample = lo.lerp(upper, j as f64 / 8.);
                xs.push(sample.x);
                ys.push(sample.y);
            }
            xs.retain(|&x| x >= lo.x && x <= upper.x);
            ys.retain(|&y| y >= lo.y && y <= upper.y);
            xs.sort_unstable_by(f64::total_cmp);
            ys.sort_unstable_by(f64::total_cmp);
            xs.dedup();
            ys.dedup();
            let f = footprint(island, turned, scale);
            for y in ys {
                for &x in &xs {
                    let score = (x - lo.x) / region.size().x + (y - lo.y) / region.size().y;
                    if best.as_ref().is_some_and(|b| score >= b.0) {
                        break;
                    }
                    let p = Placement {
                        min: DVec2::new(x, y),
                        turned,
                    };
                    if !occupied
                        .iter()
                        .any(|(o, at)| overlap(&f, p.min, o, *at, 2. * pad))
                    {
                        best = Some((score, p));
                        break;
                    }
                }
            }
        }
        let (_, p) = best?;
        placed[i] = p;
        occupied.push((footprint(island, p.turned, scale), p.min));
    }
    Some(placed)
}

/// Fit chart footprints with a uniform scale and a padding on every side
/// (Blender uses twice the padding between islands). Locked islands are
/// obstacles and get no transform.
pub fn pack(islands: &[Island], opt: PackOptions) -> Option<Vec<Option<Transform>>> {
    let mut order: Vec<_> = (0..islands.len()).filter(|&i| !islands[i].locked).collect();
    if order.is_empty() {
        return Some(vec![None; islands.len()]);
    }
    order.sort_unstable_by(|&a, &b| {
        let s = |i: usize| islands[i].bounds.size();
        let (a_s, b_s) = (s(a), s(b));
        b_s.max_element()
            .total_cmp(&a_s.max_element())
            .then_with(|| (b_s.x * b_s.y).total_cmp(&(a_s.x * a_s.y)))
            .then(a.cmp(&b))
    });
    let mut region = opt.region;
    let sum_side: f64 = islands
        .iter()
        .map(|s| {
            let v = s.bounds.size();
            (v.x * v.y).sqrt()
        })
        .sum();
    let pad = match opt.margin_method {
        Margin::Scaled => opt.margin * sum_side * 0.1,
        _ => opt.margin,
    };
    let padding = |scale| {
        if opt.scale && !matches!(opt.margin_method, Margin::Fraction) {
            pad * scale
        } else {
            pad
        }
    };
    let detail = islands.iter().any(|s| !s.pieces.is_empty());
    let try_place = |region, scale| {
        let pad = padding(scale);
        place(islands, &order, region, scale, pad, opt.rotation).or_else(|| {
            if detail {
                place_geometry(islands, &order, region, scale, pad, opt.rotation)
            } else {
                None
            }
        })
    };
    let largest = islands[order[0]].bounds.size().max_element();
    let (scale, placed) = if opt.scale && largest > 0. {
        let mut low = 0.;
        let mut high = region.size().max_element() / largest;
        let mut best = None;
        for _ in 0..40 {
            let scale = (low + high) * 0.5;
            if let Some(result) = try_place(region, scale) {
                low = scale;
                best = Some(result);
            } else {
                high = scale;
            }
            if high - low <= high * 1e-9 {
                break;
            }
        }
        (low, best?)
    } else {
        let mut chosen = None;
        for _ in 0..32 {
            if let Some(result) = try_place(region, 1.) {
                chosen = Some(result);
                break;
            }
            region.max += region.size();
        }
        (1., chosen?)
    };
    let mut output = vec![None; islands.len()];
    for i in order {
        let placement = placed[i];
        let (angle, source, _) = placement_geometry(&islands[i], placement.turned);
        output[i] = Some(Transform {
            source,
            target: placement.min,
            angle,
            scale,
        });
    }
    Some(output)
}
