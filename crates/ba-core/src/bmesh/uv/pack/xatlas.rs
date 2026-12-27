//! The bitmap ("xatlas") packer and the rotation into the smallest square.

use super::{Aabb, M2, PackIsland, PackParams, Phi, Rect, Rotation, Shape, blenlib, is_larger, mul, radians, transformation};
use glam::Vec2;
use wide::{CmpGe, CmpGt, CmpLe, CmpLt, f32x4};

const RADIX: i32 = 800;
const ROW_WORDS: usize = (RADIX as usize).div_ceil(64);
const TERMINAL: f32 = 1048576.;

/// Distance field of the placed islands on a fixed-size bitmap.
struct Occupancy {
    cells: Vec<f32>,
    /// Cells within the collision threshold, in bitmap scan order.
    occupied: Vec<u64>,
    /// Conservative bounding rectangle of rasterized cells.
    bounds: [i32; 4],
    /// Cells per UV unit.
    resolution: f32,
    /// A cell known to be occupied, tried first.
    witness: Vec2,
    witness_distance: f32,
    /// The triangle that last collided, tried first.
    hint: usize,
}

impl Occupancy {
    fn new(initial_scale: f32) -> Self {
        Self {
            cells: vec![TERMINAL; (RADIX * RADIX) as usize],
            occupied: vec![0; RADIX as usize * ROW_WORDS],
            bounds: [RADIX, RADIX, 0, 0],
            resolution: RADIX as f32 / initial_scale,
            witness: Vec2::splat(-1.),
            witness_distance: 0.,
            hint: 0,
        }
    }

    fn clear(&mut self) {
        self.cells.fill(TERMINAL);
        self.occupied.fill(0);
        self.bounds = [RADIX, RADIX, 0, 0];
        self.witness = Vec2::splat(-1.);
        self.witness_distance = 0.;
        self.hint = 0;
    }

    fn trace_triangle(&mut self, tri: [Vec2; 3], margin: f32, write: bool) -> f32 {
        let [a, b, c] = tri;
        let lo = a.min(b).min(c);
        let hi = a.max(b).max(c);
        let q = self.resolution;
        let spread = if write { margin * 2. } else { 0. };
        let mut x0 = (((lo.x - spread) * q).floor() as i32).max(0);
        let mut y0 = (((lo.y - spread) * q).floor() as i32).max(0);
        let mut x1 = (((hi.x + spread) * q + 2.).floor() as i32).min(RADIX);
        let mut y1 = (((hi.y + spread) * q + 2.).floor() as i32).min(RADIX);
        if !write {
            x0 = x0.max(self.bounds[0]);
            y0 = y0.max(self.bounds[1]);
            x1 = x1.min(self.bounds[2]);
            y1 = y1.min(self.bounds[3]);
        }
        if x1 <= x0 || y1 <= y0 { return -1.; }
        if write {
            self.bounds[0] = self.bounds[0].min(x0);
            self.bounds[1] = self.bounds[1].min(y0);
            self.bounds[2] = self.bounds[2].max(x1);
            self.bounds[3] = self.bounds[3].max(y1);
        }
        let points = [a * q, b * q, c * q];
        let epsilon = 0.7071f32.max(2. * margin * q);
        // Signed distance to the triangle "fattened" at its corners.
        let edges: [(Vec2, f32); 3] = std::array::from_fn(|j| {
            let e = points[(j + 1) % 3] - points[j];
            (e, e.x * e.x + e.y * e.y)
        });
        let distance = |p: Vec2| {
            let mut value = f32::NEG_INFINITY;
            for ((edge, length), from) in edges.into_iter().zip(points) {
                let side = p - from;
                let d = if length < 1e-40 {
                    side.x * side.x + side.y * side.y
                } else {
                    let n = edge.x * side.y - edge.y * side.x;
                    (if n >= 0. { n * n } else { -n * n }) / length
                };
                if d > value {
                    value = d;
                }
            }
            if value < 0. {
                return -(-value).sqrt();
            }
            for corner in points {
                let d = p - corner;
                value = value.min(d.x * d.x + d.y * d.y);
            }
            value.sqrt()
        };
        let distance4 = |x: usize, y: f32| {
            let cx = f32x4::splat(x as f32) + f32x4::from_array([0., 1., 2., 3.]);
            let mut max_side = f32x4::splat(f32::NEG_INFINITY);
            let mut min_corner = f32x4::splat(f32::INFINITY);
            for ((edge, length), from) in edges.into_iter().zip(points) {
                let dx = cx - from.x;
                let dy = y - from.y;
                let corner = dx * dx + dy * dy;
                min_corner = min_corner.fast_min(corner);
                let d = if length < 1e-40 { corner } else {
                    let cross = f32x4::splat(dy * edge.x) - dx * edge.y;
                    let squared = cross * cross;
                    cross.simd_ge(0.).blend(squared, -squared) / length
                };
                max_side = max_side.fast_max(d);
            }
            let within = max_side.simd_lt(0.);
            let squared = within.blend(-max_side, max_side.fast_min(min_corner));
            let root = squared.sqrt();
            within.blend(-root, root)
        };
        if !write
            && x0 as f32 <= self.witness.x
            && self.witness.x < x1 as f32
            && y0 as f32 <= self.witness.y
            && self.witness.y < y1 as f32
        {
            let extent = epsilon - distance(self.witness) - self.witness_distance;
            if extent > -0.1 {
                return extent.max(0.);
            }
        }
        let x0 = x0 as usize;
        let x1 = x1 as usize;
        if write {
            for y in (y0..y1).rev() {
                let row = &mut self.cells[(y * RADIX) as usize..][..RADIX as usize];
                let mask = &mut self.occupied[y as usize * ROW_WORDS..][..ROW_WORDS];
                let y = y as f32;
                let mut x = x0;
                while x + 4 <= x1 {
                    let d = distance4(x, y);
                    let old = f32x4::from_array(row[x..][..4].try_into().unwrap());
                    let changed = d.simd_lt(old);
                    row[x..][..4].copy_from_slice(changed.blend(d, old).as_array());
                    let bits = (changed & d.simd_le(epsilon)).to_bitmask() as u64;
                    if bits != 0 {
                        let (word, shift) = (x / 64, x % 64);
                        mask[word] |= bits << shift;
                        if shift > 60 { mask[word + 1] |= bits >> (64 - shift); }
                    }
                    x += 4;
                }
                for x in x..x1 {
                    let d = distance(Vec2::new(x as f32, y));
                    if d < row[x] {
                        row[x] = d;
                        if d <= epsilon { mask[x / 64] |= 1 << (x % 64); }
                    }
                }
            }
        } else {
            let first = x0 / 64;
            let last = (x1 - 1) / 64;
            let low_mask = u64::MAX << (x0 % 64);
            let high_mask = u64::MAX >> (63 - ((x1 - 1) % 64));
            for y in (y0..y1).rev() {
                let row = &self.cells[(y * RADIX) as usize..][..RADIX as usize];
                let mask = &self.occupied[y as usize * ROW_WORDS..][..ROW_WORDS];
                for (word, &bits) in mask[first..=last].iter().enumerate().rev() {
                    let word = first + word;
                    let mut bits = bits;
                    if word == first { bits &= low_mask; }
                    if word == last { bits &= high_mask; }
                    while bits != 0 {
                        let bit = 63 - bits.leading_zeros() as usize;
                        let start = bit & !3;
                        let lanes = ((bits >> start) & 15) as u32;
                        let x = word * 64 + start;
                        let hit = if lanes & (lanes - 1) == 0 {
                            let i = bit - start;
                            let extent = epsilon - distance(Vec2::new((x+i) as f32, y as f32)) - row[x+i];
                            (extent > 0.).then_some((i, extent))
                        } else {
                            let old = f32x4::from_array(row[x..x+4].try_into().unwrap());
                            let extent = f32x4::splat(epsilon) - distance4(x, y as f32) - old;
                            let found = extent.simd_gt(0.).to_bitmask() as u32 & lanes;
                            // Scalar scan visits higher columns first, including for witness selection.
                            (found != 0).then(|| {
                                let i = (31 - found.leading_zeros()) as usize;
                                (i, extent.as_array()[i])
                            })
                        };
                        if let Some((i, extent)) = hit {
                            self.witness = Vec2::new((x+i) as f32,y as f32);
                            self.witness_distance = row[x+i];
                            return extent;
                        }
                        bits &= !(15 << start);
                    }
                }
            }
        }
        -1.
    }

    /// Negative when the island fits (or was written).
    fn trace_island(&mut self, count: usize, triangle: impl Fn(usize) -> [Vec2; 3], margin: f32, write: bool) -> f32 {
        for i in (0..count).step_by(3) {
            let j = (i + self.hint) % count;
            let extent = self.trace_triangle(triangle(j), margin, write);
            if !write && extent >= 0. {
                self.hint = j;
                return extent;
            }
        }
        -1.
    }
}

struct Fit {
    triangles: Vec<Vec2>,
    pivot: Vec2,
    support: Vec2,
    border: Vec2,
    rotation: f32,
}

impl Fit {
    fn new(island: &PackIsland, scale: f32, quarter: usize, margin: f32) -> Self {
        let rotation = radians((quarter * 90) as f32);
        let matrix = transformation(scale, rotation.into(), island.aspect_y);
        Self {
            triangles: island.tris.iter().map(|&p| mul(matrix, p)).collect(),
            pivot: mul(matrix, island.pivot),
            support: island.support(scale, rotation, 0.),
            border: island.support(scale, rotation, margin),
            rotation,
        }
    }
}

/// Scan the edges of the current square, growing it one line at a time.
fn best_fit(fit: &Fit, scan_line: i32, occupancy: &mut Occupancy, margin: f32, target_aspect: f32) -> Phi {
    let cell = 1. / occupancy.resolution;
    let aspect = target_aspect.sqrt();
    let scan_x = (scan_line as f32 * aspect) as i32;
    let scan_y = (scan_line as f32 / aspect) as i32;
    let support = fit.support;
    let trace = |o: &mut Occupancy, phi: Phi| {
        if phi.translation.x < fit.border.x || phi.translation.y < fit.border.y { TERMINAL }
        else {
            let delta = phi.translation - fit.pivot;
            o.trace_island(fit.triangles.len(), |j| std::array::from_fn(|k| fit.triangles[j + k] + delta), margin, false)
        }
    };
    let mut phi = Phi { translation: Vec2::ZERO, rotation: fit.rotation };
    let mut t = ((2. * support.x + margin) * occupancy.resolution).ceil() as i32;
    while t < scan_x {
        phi.translation = Vec2::new(t as f32 * cell, scan_y as f32 * cell) - support;
        let extent = trace(occupancy, phi);
        if extent < 0. {
            return phi;
        }
        t += 1.max(extent as i32);
    }
    let mut t = ((2. * support.y + margin) * occupancy.resolution).ceil() as i32;
    while t <= scan_y {
        phi.translation = Vec2::new(scan_x as f32 * cell, t as f32 * cell) - support;
        let extent = trace(occupancy, phi);
        if extent < 0. {
            return phi;
        }
        t += 1.max(extent as i32);
    }
    Phi::default()
}

/// Returns how many of `order` were placed, or 0 when this did not improve.
pub(super) fn pack(
    order: &[Aabb],
    islands: &[PackIsland],
    scale: f32,
    margin: f32,
    params: &PackParams,
    r_phis: &mut [Phi],
    r_extent: &mut Rect,
) -> usize {
    if params.shape == Shape::Aabb {
        return 0;
    }
    let mut phis = vec![Phi::default(); r_phis.len()];
    let mut sum = 1e-40f32;
    for island in islands {
        sum += island.half.x * 2. * scale + 2. * margin;
        sum += island.half.y * 2. * scale + 2. * margin;
    }
    let mut occupancy = Occupancy::new(sum.sqrt() / 6.);
    let mut extent = Rect::default();
    let milestone = ((order.len() as f64).sqrt() / 4. + 2.) as usize;
    let mut scan_line = 0i32;
    let mut traced = 0;
    let mut i = 0;
    let mut placed_can_rotate = true;
    let mut enlargements = 32;
    let aspect = params.target_aspect_y;
    let max_scan = RADIX as f32 * aspect.min(1. / aspect).sqrt();
    let mut fits: [Option<Fit>; 4] = std::array::from_fn(|_| None);
    while i < order.len() {
        while traced < i {
            let index = order[traced].index;
            let island = &islands[index];
            let scale = if island.can_scale(params) { scale } else { 1. };
            let phi = phis[index];
            let matrix = transformation(scale, phi.rotation.into(), island.aspect_y);
            let delta = phi.translation - mul(matrix, island.pivot);
            occupancy.trace_island(island.tris.len(), |j| std::array::from_fn(|k| mul(matrix, island.tris[j + k]) + delta), margin, true);
            traced += 1;
        }
        let index = order[i].index;
        let island = &islands[index];
        if !island.can_translate(params) {
            phis[index] = Phi { translation: island.pivot - params.udim_base_offset, rotation: 0. };
            i += 1;
            placed_can_rotate = false;
            continue;
        }
        let island_scale = if island.can_scale(params) { scale } else { 1. };
        let mut quarters = 1;
        if island.can_rotate(params) {
            if i != 0 && i < 50 {
                quarters = 4;
            }
        } else {
            placed_can_rotate = false;
        }
        let mut phi = Phi::default();
        for (quarter, fit) in fits.iter_mut().take(quarters).enumerate() {
            let fit = fit.get_or_insert_with(|| Fit::new(island, island_scale, quarter, margin));
            phi = best_fit(fit, scan_line, &mut occupancy, margin, aspect);
            if phi.valid() {
                break;
            }
        }
        if !phi.valid() {
            scan_line += if i < 10 { 1 } else { 2 };
            if (scan_line as f32) < max_scan {
                continue;
            }
            enlargements -= 1;
            if enlargements < 0 {
                return 0;
            }
            scan_line = 0;
            occupancy.resolution *= 0.5;
            occupancy.clear();
            traced = 0;
            continue;
        }
        phis[index] = phi;
        fits.fill_with(|| None);
        i += 1;
        if i == milestone
            && placed_can_rotate
            && rotate_inside_square(&order[..i], islands, params, scale, margin, &mut phis, &mut extent)
        {
            scan_line = 0;
            traced = 0;
            occupancy.clear();
            continue;
        }
        let top_right = island.support(island_scale, phi.rotation, margin) + phi.translation;
        extent.xmax = extent.xmax.max(top_right.x);
        extent.ymax = extent.ymax.max(top_right.y);
        if !is_larger(*r_extent, extent, params) && i >= milestone {
            return 0;
        }
        // Heuristics limiting the brute-force search.
        if i < 128 || (i & 31) == 16 {
            scan_line = 0;
        } else {
            scan_line = 0.max(scan_line - 25);
        }
    }
    if !is_larger(*r_extent, extent, params) {
        return 0;
    }
    *r_extent = extent;
    for a in &order[..i] {
        r_phis[a.index] = phis[a.index];
    }
    i
}

struct Square<'a> {
    points: &'a [Vec2],
    margin: f32,
    params: &'a PackParams,
    best: f32,
    angle: f32,
    bounds: Rect,
}

impl Square<'_> {
    fn at(&mut self, angle: f32) -> f32 {
        let a = f64::from(angle);
        let dir = Vec2::new(a.cos() as f32, a.sin() as f32);
        let mut bounds = Rect { xmin: f32::MAX, xmax: -f32::MAX, ymin: f32::MAX, ymax: -f32::MAX };
        for p in self.points {
            bounds.include(Vec2::new(p.x * dir.x + p.y * dir.y, -p.x * dir.y + p.y * dir.x));
        }
        bounds.xmin -= self.margin;
        bounds.ymin -= self.margin;
        bounds.xmax += self.margin;
        bounds.ymax += self.margin;
        let size = bounds.extent(self.params);
        if self.best > size {
            self.best = size;
            self.angle = angle;
            self.bounds = bounds;
        }
        size
    }

    fn between(&mut self, a: f32, size_a: f32, b: f32, size_b: f32) {
        let mid = (a + b) * 0.5;
        let size = self.at(mid);
        let separation = b - a;
        if separation < radians(0.002) {
            return;
        }
        let linear = radians(10.) < separation;
        if linear || size_a <= size_b {
            self.between(a, size_a, mid, size);
        }
        if linear || size_b <= size_a {
            self.between(mid, size, b, size_b);
        }
    }
}

/// Turn the placed islands together when that shrinks their square.
pub(super) fn rotate_inside_square(
    order: &[Aabb],
    islands: &[PackIsland],
    params: &PackParams,
    scale: f32,
    margin: f32,
    phis: &mut [Phi],
    extent: &mut Rect,
) -> bool {
    if order.is_empty() || params.rotation != Rotation::Any || (params.shape == Shape::Aabb && order.len() > 1) {
        return false;
    }
    let mut points = Vec::new();
    for a in order {
        let island = &islands[a.index];
        if island.aspect_y != 1. {
            return false;
        }
        let scale = if island.can_scale(params) { scale } else { 1. };
        let phi = phis[a.index];
        let matrix = transformation(scale, phi.rotation.into(), island.aspect_y);
        let delta = phi.translation - mul(matrix, island.pivot);
        points.extend(island.tris.iter().map(|&p| mul(matrix, p) + delta));
    }
    let hull: Vec<Vec2> = blenlib::convex_hull(&points).into_iter().map(|i| points[i as usize]).collect();
    let mut square = Square {
        points: &hull,
        margin,
        params,
        best: extent.extent(params) * 0.999,
        angle: 0.,
        bounds: Rect::default(),
    };
    let start = square.at(radians(-180.));
    square.between(radians(-180.), start, radians(180.), start);
    if square.angle == 0. {
        return false;
    }
    let (angle, bounds) = (square.angle, square.bounds);
    for a in order {
        let matrix = transformation(1., angle.into(), islands[a.index].aspect_y);
        let phi = &mut phis[a.index];
        phi.rotation += angle;
        phi.translation = mul(matrix, phi.translation) - Vec2::new(bounds.xmin, bounds.ymin);
    }
    *extent = Rect::sized(bounds.xmax - bounds.xmin, bounds.ymax - bounds.ymin);
    true
}
