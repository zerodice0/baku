//! UV island packing, a port of Blender's `uv_pack.cc`. All arithmetic is
//! `f32` as there: which layout wins depends on the last bits.

use glam::{DVec2, Vec2};
use rayon::prelude::*;

pub(super) mod blenlib;
mod tables;
mod xatlas;

#[derive(Clone, Copy, Debug)]
pub struct Box2 {
    pub min: DVec2,
    pub max: DVec2,
}
impl Box2 {
    pub const UNIT: Self = Self { min: DVec2::ZERO, max: DVec2::ONE };
    pub fn of(points: impl IntoIterator<Item = DVec2>) -> Option<Self> {
        let mut points = points.into_iter();
        let p = points.next()?;
        Some(points.fold(Self { min: p, max: p }, |b, p| b.union(Self { min: p, max: p })))
    }
    pub fn size(self) -> DVec2 {
        self.max - self.min
    }
    pub fn union(self, b: Self) -> Self {
        Self { min: self.min.min(b.min), max: self.max.max(b.max) }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Margin {
    Scaled,
    Add,
    Fraction,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Rotation {
    None,
    AxisAligned,
    AxisX,
    AxisY,
    Cardinal,
    Any,
}
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shape {
    Aabb,
    Convex,
    Concave,
}
/// What a pinned island keeps. `Ignore` is the caller's job: leave it out.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Pin {
    None,
    Ignore,
    LockRotation,
    LockRotationScale,
    LockScale,
    LockAll,
}

#[derive(Clone, Copy, Debug)]
pub struct PackParams {
    pub rotation: Rotation,
    pub scale_to_fit: bool,
    pub merge_overlap: bool,
    pub margin: f32,
    pub margin_method: Margin,
    pub pin: Pin,
    pub udim_base_offset: Vec2,
    /// Height of the target region.
    pub target_extent: f32,
    /// Width over height of the target region.
    pub target_aspect_y: f32,
    pub shape: Shape,
}
impl Default for PackParams {
    fn default() -> Self {
        Self {
            rotation: Rotation::None,
            scale_to_fit: true,
            merge_overlap: false,
            margin: 0.001,
            margin_method: Margin::Scaled,
            pin: Pin::None,
            udim_base_offset: Vec2::ZERO,
            target_extent: 1.,
            target_aspect_y: 1.,
            shape: Shape::Aabb,
        }
    }
}

/// Column-major, as Blender's `float[2][2]`.
type M2 = [[f32; 2]; 2];

fn mul(m: M2, v: Vec2) -> Vec2 {
    Vec2::new(m[0][0] * v.x + m[1][0] * v.y, m[0][1] * v.x + m[1][1] * v.y)
}

/// `DEG2RADF`.
fn radians(degrees: f32) -> f32 {
    degrees * (std::f64::consts::PI / 180.) as f32
}

fn transformation(scale: f32, angle: f64, aspect: f32) -> M2 {
    let (sin, cos) = (angle.sin(), angle.cos());
    let (scale, aspect) = (f64::from(scale), f64::from(aspect));
    [
        [(cos * scale) as f32, (-sin * scale * aspect) as f32],
        [(sin * scale / aspect) as f32, (cos * scale) as f32],
    ]
}

fn sincos_transformation(s: Vec2, aspect: f32) -> M2 {
    [[s.y, -s.x * aspect], [s.x / aspect, s.y]]
}

/// Scale, rotate and translate one island's UVs, as `island_uv_transform` does.
#[derive(Clone, Copy, Debug)]
pub struct IslandTransform {
    matrix: M2,
    pre_translate: Vec2,
}
impl IslandTransform {
    pub fn apply(self, uv: Vec2) -> Vec2 {
        let x = f64::from(uv.x) + f64::from(self.pre_translate.x);
        let y = f64::from(uv.y) + f64::from(self.pre_translate.y);
        let m = self.matrix;
        Vec2::new(
            (f64::from(m[0][0]) * x + f64::from(m[1][0]) * y) as f32,
            (f64::from(m[0][1]) * x + f64::from(m[1][1]) * y) as f32,
        )
    }
}

#[derive(Clone, Debug, Default)]
pub struct PackIsland {
    pub aspect_y: f32,
    pub pinned: bool,
    pre_translate: Vec2,
    angle: f32,
    /// Triangle corners; for box packing just the polygon corners.
    tris: Vec<Vec2>,
    pivot: Vec2,
    half: Vec2,
    pre_rotate: Vec2,
}

impl PackIsland {
    pub fn new(aspect_y: f32, pinned: bool) -> Self {
        Self { aspect_y, pinned, pre_rotate: Vec2::new(0., 1.), ..Self::default() }
    }

    pub fn add_triangle(&mut self, a: Vec2, b: Vec2, c: Vec2) {
        // Keep a consistent winding.
        if signed_edge_distance(a, b, c) < 0. {
            self.tris.extend([a, b, c]);
        } else {
            self.tris.extend([a, c, b]);
        }
    }

    /// Add one UV face. Only the shape packers need it split into triangles.
    pub fn add_polygon(&mut self, uvs: &[Vec2], params: &PackParams) {
        if params.shape == Shape::Aabb && !params.merge_overlap {
            self.tris.extend_from_slice(uvs);
            return;
        }
        self.triangulate(uvs);
    }

    fn triangulate(&mut self, uvs: &[Vec2]) {
        if uvs.len() < 3 {
            return;
        }
        if uvs.len() == 3 {
            self.add_triangle(uvs[0], uvs[1], uvs[2]);
            return;
        }
        let ring: Vec<[f32; 2]> = uvs.iter().map(|p| p.to_array()).collect();
        let mut tris = Vec::with_capacity(uvs.len() - 2);
        if crate::blend_bridge::polyfill_2d(&ring, &mut tris).is_none() {
            return;
        }
        blenlib::beautify(uvs, &mut tris);
        for [a, b, c] in tris {
            self.add_triangle(uvs[a], uvs[b], uvs[c]);
        }
    }

    fn can_rotate_with(&self, rotation: Rotation, pin: Pin) -> bool {
        if matches!(rotation, Rotation::None | Rotation::AxisX | Rotation::AxisY) {
            return false;
        }
        !self.pinned || !matches!(pin, Pin::LockAll | Pin::LockRotation | Pin::LockRotationScale)
    }
    fn can_rotate(&self, params: &PackParams) -> bool {
        self.can_rotate_with(params.rotation, params.pin)
    }
    /// Axis alignment turns once before packing even though packing may not.
    fn can_rotate_before_pack(&self, params: &PackParams) -> bool {
        let rotation = match params.rotation {
            Rotation::AxisX | Rotation::AxisY => Rotation::AxisAligned,
            other => other,
        };
        self.can_rotate_with(rotation, params.pin)
    }
    fn can_scale(&self, params: &PackParams) -> bool {
        params.scale_to_fit
            && (!self.pinned || !matches!(params.pin, Pin::LockAll | Pin::LockScale | Pin::LockRotationScale))
    }
    fn can_translate(&self, params: &PackParams) -> bool {
        !self.pinned || params.pin != Pin::LockAll
    }

    fn bounds(&self) -> (Vec2, Vec2) {
        let first = self.tris.first().copied().unwrap_or_default();
        self.tris.iter().fold((first, first), |(lo, hi), &p| (lo.min(p), hi.max(p)))
    }

    fn calculate_pivot(&mut self) {
        let (lo, hi) = self.bounds();
        self.pivot = (lo + hi) * 0.5;
        self.half = (hi - lo) * 0.5;
    }

    /// Turn the island to its smallest box, standing up.
    fn calculate_pre_rotation(&mut self, params: &PackParams) {
        self.pre_rotate = Vec2::new(0., 1.);
        if params.rotation == Rotation::Cardinal || !self.can_rotate_before_pack(params) {
            return;
        }
        let mut coords: Vec<Vec2> = self.tris.iter().map(|p| Vec2::new(p.x * self.aspect_y, p.y)).collect();
        let fit = blenlib::aabb_fit_sincos(&coords);
        let mut sincos = Vec2::new(-fit.x, fit.y);
        let matrix = [[fit.y, fit.x], [-fit.x, fit.y]];
        for p in &mut coords {
            *p = mul(matrix, *p);
        }
        let Some(&first) = coords.first() else { return };
        let (lo, hi) = coords.iter().fold((first, first), |(lo, hi), &p| (lo.min(p), hi.max(p)));
        let diagonal = hi - lo;
        let turn = |s: Vec2| Vec2::new(s.y, -s.x);
        let wrap = |s: Vec2| if s.y <= 0. { -s } else { s };
        match params.rotation {
            Rotation::AxisX => {
                if diagonal.x < diagonal.y {
                    sincos = turn(sincos);
                }
                sincos = wrap(sincos);
            }
            Rotation::AxisY => {
                if diagonal.x > diagonal.y {
                    sincos = turn(sincos);
                }
                sincos = wrap(sincos);
            }
            _ => {
                if diagonal.y < diagonal.x {
                    sincos = turn(sincos);
                }
                sincos = wrap(sincos);
                // Snap to -90, 0 or 90 degrees within a tenth of a degree.
                let near = radians(0.1);
                if sincos.x.abs() < near {
                    sincos = Vec2::new(0., 1.);
                } else if sincos.y.abs() < near {
                    sincos = Vec2::new(if sincos.x < 0. { -1. } else { 1. }, 0.);
                }
            }
        }
        if sincos == Vec2::new(0., 1.) {
            return;
        }
        self.pre_rotate = sincos;
        let matrix = sincos_transformation(sincos, self.aspect_y);
        for p in &mut self.tris {
            *p = mul(matrix, *p);
        }
    }

    fn finalize(&mut self, params: &PackParams) {
        self.calculate_pre_rotation(params);
        if params.shape == Shape::Convex && self.tris.len() > 3 {
            let hull = blenlib::convex_hull(&self.tris);
            if hull.len() >= 3 {
                let points: Vec<Vec2> = hull.into_iter().map(|i| self.tris[i as usize]).collect();
                self.tris.clear();
                self.triangulate(&points);
            }
        }
        self.calculate_pivot();
    }

    /// Half extent of the placed island's box, grown by `margin`. Exact for
    /// quarter turns, an upper bound otherwise.
    fn support(&self, scale: f32, rotation: f32, margin: f32) -> Vec2 {
        if rotation == radians(-180.) || rotation == 0. || rotation == radians(180.) {
            return self.half * scale + Vec2::splat(margin);
        }
        if rotation == radians(-90.) || rotation == radians(90.) || rotation == radians(270.) {
            return Vec2::new(self.half.y / self.aspect_y, self.half.x * self.aspect_y) * scale
                + Vec2::splat(margin);
        }
        let d = mul(transformation(scale, rotation.into(), self.aspect_y), self.half);
        let (sx, sy) = (d.x.abs(), d.y.abs());
        Vec2::new(sx + sy * 0.7071 + margin, sx * 0.7071 + sy + margin)
    }

    fn place(&mut self, scale: f32, phi: Phi) {
        self.angle = phi.rotation + self.pre_rotate.x.atan2(self.pre_rotate.y);
        let angle = f64::from(phi.rotation);
        let (sin, cos) = (angle.sin(), angle.cos());
        let (scale, aspect) = (f64::from(scale), f64::from(self.aspect_y));
        let inverse = [
            [(cos / scale) as f32, (sin / scale * aspect) as f32],
            [(-sin / scale / aspect) as f32, (cos / scale) as f32],
        ];
        self.pre_translate = mul(inverse, phi.translation) - self.pivot;
        if self.pre_rotate != Vec2::new(0., 1.) {
            let s = self.pre_rotate;
            let inverse = [[s.y, s.x * self.aspect_y], [-s.x / self.aspect_y, s.y]];
            self.pre_translate = mul(inverse, self.pre_translate);
        }
    }

    /// The change to apply to the island's UVs after [`pack_islands`] returned
    /// `scale`. The caller leaves islands pinned under [`Pin::LockAll`] alone.
    pub fn transform(&self, scale: f32, params: &PackParams, base_offset: Vec2) -> IslandTransform {
        let scale = if self.can_scale(params) { scale } else { 1. };
        let m = transformation(scale, self.angle.into(), self.aspect_y);
        let det = m[0][0] * m[1][1] - m[1][0] * m[0][1];
        let mut inverse = [[m[1][1], -m[0][1]], [-m[1][0], m[0][0]]];
        if det != 0. {
            for column in &mut inverse {
                for v in column {
                    *v /= det;
                }
            }
        }
        IslandTransform { matrix: m, pre_translate: mul(inverse, base_offset) + self.pre_translate }
    }
}

/// Signed squared distance of `p` from the line `a`-`b`.
fn signed_edge_distance(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let edge = b - a;
    let side = p - a;
    let length = edge.x * edge.x + edge.y * edge.y;
    if length < 1e-40 {
        return side.x * side.x + side.y * side.y;
    }
    let numerator = edge.x * side.y - edge.y * side.x;
    let squared = if numerator >= 0. { numerator * numerator } else { -numerator * numerator };
    squared / length
}

#[derive(Clone, Copy)]
struct Phi {
    translation: Vec2,
    rotation: f32,
}
impl Default for Phi {
    fn default() -> Self {
        Self { translation: Vec2::splat(-1.), rotation: 0. }
    }
}
impl Phi {
    fn valid(self) -> bool {
        self.translation.x != -1.
    }
}

#[derive(Clone, Copy)]
struct Aabb {
    diagonal: Vec2,
    index: usize,
    aspect: f32,
}

#[derive(Clone, Copy, Default)]
struct Rect {
    xmin: f32,
    xmax: f32,
    ymin: f32,
    ymax: f32,
}
impl Rect {
    fn sized(x: f32, y: f32) -> Self {
        Self { xmin: 0., xmax: x, ymin: 0., ymax: y }
    }
    fn include(&mut self, p: Vec2) {
        if p.x < self.xmin {
            self.xmin = p.x;
        }
        if p.x > self.xmax {
            self.xmax = p.x;
        }
        if p.y < self.ymin {
            self.ymin = p.y;
        }
        if p.y > self.ymax {
            self.ymax = p.y;
        }
    }
    /// The larger dimension in units of the target's aspect.
    fn extent(self, params: &PackParams) -> f32 {
        ((self.xmax - self.xmin) / params.target_aspect_y).max(self.ymax - self.ymin)
    }
}

/// Whether layout `b` is preferred over `a`.
fn is_larger(a: Rect, b: Rect, params: &PackParams) -> bool {
    let (x, y) = (a.extent(params), b.extent(params));
    let ulps = {
        let (a, b) = (x.to_bits(), y.to_bits());
        let (abs_a, abs_b) = (a & 0x7fff_ffff, b & 0x7fff_ffff);
        if abs_a > 0x7f80_0000 || abs_b > 0x7f80_0000 {
            u32::MAX
        } else if a >> 31 == b >> 31 {
            abs_a.abs_diff(abs_b)
        } else {
            abs_a.wrapping_add(abs_b)
        }
    };
    if (x - y).abs() <= f32::EPSILON || ulps <= 64 {
        let area = |r: Rect| ((r.xmax - r.xmin) / params.target_aspect_y) * (r.ymax - r.ymin);
        return area(b) < area(a);
    }
    y < x
}

/// Strips that alternate between growing up and growing right.
fn alpaca(start: usize, exclude: Rect, islands: &[Aabb], target_aspect: f32, phis: &mut [Phi]) -> Rect {
    let (mut next_u, mut next_v) = (exclude.xmax, exclude.ymax);
    let mut zigzag = next_u < next_v * target_aspect;
    let mut u = if zigzag { next_u } else { 0. };
    let mut v = if zigzag { 0. } else { next_v };
    for island in islands.iter().skip(start) {
        let size = island.diagonal;
        let restart = if zigzag { next_v < v + size.y } else { next_u < u + size.x };
        if restart {
            zigzag = next_u < next_v * target_aspect;
            u = if zigzag { next_u } else { 0. };
            v = if zigzag { 0. } else { next_v };
        }
        phis[island.index] = Phi { translation: Vec2::new(u + size.x * 0.5, v + size.y * 0.5), rotation: 0. };
        if zigzag {
            v += size.y;
            next_u = next_u.max(u + size.x);
            next_v = next_v.max(v);
        } else {
            u += size.x;
            next_v = next_v.max(v + size.y);
            next_u = next_u.max(u);
        }
    }
    Rect::sized(next_u, next_v)
}

/// [`alpaca`] with quarter turns and one remembered hole.
fn alpaca_rotate(start: usize, exclude: Rect, islands: &[Aabb], target_aspect: f32, phis: &mut [Phi]) -> Rect {
    let (mut next_u, mut next_v) = (exclude.xmax, exclude.ymax);
    let mut zigzag = next_u / target_aspect < next_v;
    let mut hole = Vec2::ZERO;
    let mut hole_diagonal = Vec2::ZERO;
    let mut hole_rotate = false;
    let mut u = if zigzag { next_u } else { 0. };
    let mut v = if zigzag { 0. } else { next_v };
    let update_hole = |hole: &mut Vec2, diagonal: &mut Vec2, rotate: &mut bool, lo: Vec2, hi: Vec2| {
        if (hi.x - lo.x) * (hi.y - lo.y) <= diagonal.x * diagonal.y {
            return;
        }
        *hole = lo;
        *diagonal = hi - lo;
        *rotate = diagonal.y < diagonal.x;
        if *rotate {
            *diagonal = Vec2::new(diagonal.y, diagonal.x);
        }
    };
    for island in islands.iter().skip(start) {
        let (size, aspect) = (island.diagonal, island.aspect);
        let wide = size.x * aspect;
        let (min, max) = (wide.min(size.y), wide.max(size.y));
        let turned = Vec2::new(size.y * 0.5 / aspect, size.x * 0.5 * aspect);
        if min < hole_diagonal.x && max < hole_diagonal.y {
            phis[island.index] = if hole_rotate == (min == size.x) {
                Phi { translation: hole + turned, rotation: radians(90.) }
            } else {
                Phi { translation: hole + size * 0.5, rotation: 0. }
            };
            let p = [
                hole.x,
                hole.y,
                hole.x + (if hole_rotate { max } else { min }) / aspect,
                hole.y + if hole_rotate { min } else { max },
                hole.x + if hole_rotate { hole_diagonal.y } else { hole_diagonal.x },
                hole.y + if hole_rotate { hole_diagonal.x } else { hole_diagonal.y },
            ];
            hole_diagonal.x = 0.;
            let end = Vec2::new(p[4], p[5]);
            update_hole(&mut hole, &mut hole_diagonal, &mut hole_rotate, Vec2::new(p[0], p[3]), end);
            update_hole(&mut hole, &mut hole_diagonal, &mut hole_rotate, Vec2::new(p[2], p[1]), end);
            continue;
        }
        let restart = if zigzag { next_v < v + min } else { next_u < u + min / aspect };
        if restart {
            update_hole(&mut hole, &mut hole_diagonal, &mut hole_rotate, Vec2::new(u, v), Vec2::new(next_u, next_v));
            zigzag = next_u / target_aspect < next_v;
            u = if zigzag { next_u } else { 0. };
            v = if zigzag { 0. } else { next_v };
        }
        phis[island.index] = if zigzag == (min == wide) {
            Phi { translation: Vec2::new(u, v) + turned, rotation: radians(90.) }
        } else {
            Phi { translation: Vec2::new(u, v) + size * 0.5, rotation: 0. }
        };
        if zigzag {
            v += min;
            next_u = next_u.max(u + max / aspect);
            next_v = next_v.max(v);
        } else {
            u += min / aspect;
            next_v = next_v.max(v + max);
            next_u = next_u.max(u);
        }
    }
    Rect::sized(next_u, next_v)
}

fn fast(rotate: bool, start: usize, exclude: Rect, islands: &[Aabb], target_aspect: f32, phis: &mut [Phi]) -> Rect {
    if rotate {
        alpaca_rotate(start, exclude, islands, target_aspect, phis)
    } else {
        alpaca(start, exclude, islands, target_aspect, phis)
    }
}

/// Known optimal packings of equal squares.
fn optimal(islands: &[Aabb], params: &PackParams, phis: &mut [Phi], extent: &mut Rect) {
    if params.shape == Shape::Aabb || params.target_aspect_y != 1. || params.rotation != Rotation::Any {
        return;
    }
    let large = islands.iter().fold(0f32, |m, a| m.max(a.diagonal.x).max(a.diagonal.y));
    let mut count = islands.len();
    for &(table, side, positions) in tables::TABLES {
        if table < count {
            continue;
        }
        let candidate = Rect::sized(large * side, large * side);
        if is_larger(candidate, *extent, params) {
            continue;
        }
        *extent = candidate;
        for (island, p) in islands.iter().zip(positions) {
            phis[island.index] = Phi { translation: Vec2::new(p[0] * large, p[1] * large), rotation: p[2] };
        }
    }
    count = match count {
        37 => 38,
        50 | 51 => 52,
        65 | 66 => 67,
        n => n,
    };
    // Frits Göbel, 1979.
    for m in 1usize..20 {
        let n = ((m * m + m + 3) as f32 + ((m - 1) as f32 * 2f32.sqrt()).floor()) as usize;
        if count != n {
            continue;
        }
        let side = large * ((m + 1) as f32 + 0.5f32.sqrt());
        let candidate = Rect::sized(side, side);
        if is_larger(*extent, candidate, params) {
            *extent = candidate;
            gobel(islands, large, m, phis);
        }
        return;
    }
}

fn gobel(islands: &[Aabb], scale: f32, m: usize, phis: &mut [Phi]) {
    let half = 0.5f32.sqrt();
    let corner = m * (m + 1) + 1;
    for (i, island) in islands.iter().enumerate() {
        let phi = &mut phis[island.index];
        phi.rotation = 0.;
        if i == 0 {
            phi.translation = Vec2::splat(0.5 * scale);
            continue;
        }
        let (x, y) = ((i - 1) % m, (i - 1) / m);
        phi.translation = Vec2::new((x as f32 + 0.5) * scale, (y as f32 + 0.5) * scale);
        if x >= y {
            phi.translation.x += (1. + half) * scale;
        } else {
            phi.translation.y += half * scale;
        }
        if i == corner {
            phi.translation.x += (m as f32 + half) * scale;
            phi.translation.y -= scale;
        } else if i > corner {
            phi.rotation = radians(45.);
            phi.translation.x = (((i - m * (m + 1)) as f32 - 1.5) * phi.rotation.cos() + 1.) * scale;
            phi.translation.y = phi.translation.x;
        }
    }
}

fn box_pack(islands: &[Aabb], params: &PackParams, phis: &mut [Phi], extent: &mut Rect) {
    let aspect = params.target_aspect_y;
    let mut boxes: Vec<blenlib::BoxPack> = islands
        .iter()
        .map(|a| blenlib::BoxPack { w: a.diagonal.x / aspect, h: a.diagonal.y, x: 0., y: 0. })
        .collect();
    let size = blenlib::box_pack(&mut boxes);
    let candidate = Rect::sized(size.x * aspect, size.y);
    if !is_larger(*extent, candidate, params) {
        return;
    }
    *extent = candidate;
    for (island, b) in islands.iter().zip(boxes) {
        phis[island.index] = Phi {
            translation: Vec2::new((b.x + b.w * 0.5) * aspect, b.y + b.h * 0.5),
            rotation: 0.,
        };
    }
}

/// Pack at a fixed island scale; returns the side of the covering square.
fn scale_margin(islands: &[PackIsland], scale: f32, margin: f32, params: &PackParams, phis: &mut [Phi]) -> f32 {
    let rotate = islands.iter().all(|i| i.can_rotate(params));
    let mut aabbs: Vec<Aabb> = islands
        .iter()
        .enumerate()
        .map(|(index, island)| {
            let scale = if island.can_scale(params) { scale } else { 1. };
            Aabb {
                diagonal: Vec2::new(
                    island.half.x * 2. * scale + 2. * margin,
                    island.half.y * 2. * scale + 2. * margin,
                ),
                index,
                aspect: island.aspect_y,
            }
        })
        .collect();
    let movable: Vec<bool> = islands.iter().map(|i| i.can_translate(params)).collect();
    // Biggest first, locked islands before everything.
    blenlib::stable_sort(&mut aabbs, &|a: &Aabb, b: &Aabb| {
        if movable[a.index] != movable[b.index] {
            return movable[b.index];
        }
        if !rotate {
            return b.diagonal.x * b.diagonal.y < a.diagonal.x * a.diagonal.y;
        }
        let sides = |a: &Aabb| {
            let (u, v) = (a.diagonal.x * a.aspect, a.diagonal.y);
            if u > v { (v, u) } else { (u, v) }
        };
        let ((au, av), (bu, bv)) = (sides(a), sides(b));
        let du = au - bu;
        let dv = av - bv + du * 0.05;
        if dv == 0. { du > 0. } else { dv > 0. }
    });
    let mut locked = Rect::default();
    let mut locked_count = 0;
    for (i, a) in aabbs.iter().enumerate() {
        let island = &islands[a.index];
        if movable[a.index] {
            break;
        }
        let (lo, hi) = (island.pivot - island.half, island.pivot + island.half);
        if i == 0 {
            locked = Rect { xmin: lo.x, xmax: hi.x, ymin: lo.y, ymax: hi.y };
        } else {
            locked.include(lo);
            locked.include(hi);
        }
        phis[a.index] = Phi { translation: island.pivot - params.udim_base_offset, rotation: 0. };
        locked_count = i + 1;
    }
    // The biggest islands get the slow packers, the rest the fast one.
    let mut cutoff = 1024;
    if params.margin_method == Margin::Fraction && margin > 0. {
        cutoff = 81;
    }
    let cutoff = cutoff.max(locked_count).min(islands.len());
    let mut slow = &aabbs[..cutoff];
    let aspect = params.target_aspect_y;
    let mut extent = fast(rotate, locked_count, locked, slow, aspect, phis);
    let fast_extent = extent;
    if locked_count == 0 {
        optimal(slow, params, phis, &mut extent);
        box_pack(slow, params, phis, &mut extent);
    }
    let packed = xatlas::pack(slow, islands, scale, margin, params, phis, &mut extent);
    if packed != 0 {
        slow = &aabbs[..packed];
    }
    if rotate && aabbs.len() > slow.len() {
        xatlas::rotate_inside_square(slow, islands, params, scale, margin, phis, &mut extent);
    }
    let mut done = slow.len();
    if extent.xmin == fast_extent.xmin
        && extent.xmax == fast_extent.xmax
        && extent.ymin == fast_extent.ymin
        && extent.ymax == fast_extent.ymax
    {
        // Nothing beat the fast packer: use it for everything.
        done = locked_count;
        extent = locked;
    }
    fast(rotate, done, extent, &aabbs, aspect, phis).extent(params)
}

fn place_all(islands: &mut [PackIsland], scale: f32, phis: &[Phi], params: &PackParams) {
    for (island, &phi) in islands.iter_mut().zip(phis) {
        let scale = if island.can_scale(params) { scale } else { 1. };
        island.place(scale, phi);
    }
}

/// Search the largest scale at which the islands fit the unit square.
fn margin_fraction(islands: &mut [PackIsland], fraction: f32, rescale: bool, params: &PackParams) -> f32 {
    const MIN_SCALE: f32 = 1e-5;
    let (mut low, mut value_low, mut high, mut value_high) = (0f32, 0f32, 0f32, 0f32);
    let mut phis = [vec![Phi::default(); islands.len()], vec![Phi::default(); islands.len()]];
    let mut best = None;
    for iteration in 0..25 {
        let mut scale = 1.;
        if iteration == 0 {
        } else if low == 0. {
            scale = high * 0.1;
        } else if high == 0. {
            scale = low * 10.;
        } else {
            if high < low * 1.0001 {
                break;
            }
            let secant = (low.sqrt() * value_high - high.sqrt() * value_low) / (value_high - value_low);
            scale = secant * secant;
            if iteration & 1 != 0 {
                scale = (scale * (low * high).sqrt()).sqrt();
            }
        }
        let scale = scale.max(MIN_SCALE);
        let target = usize::from(best == Some(0));
        let margin = if rescale { fraction * scale } else { fraction };
        let max = scale_margin(islands, scale, margin, params, &mut phis[target]) / params.target_extent;
        let value = max.sqrt() - 1.;
        if value <= 0. {
            low = scale;
            value_low = value;
            best = Some(target);
            if value == 0. {
                break;
            }
        } else {
            high = scale;
            value_high = value;
            if scale == MIN_SCALE {
                low = scale;
                break;
            }
            best.get_or_insert(target);
        }
    }
    if let Some(best) = best {
        place_all(islands, low, &phis[best], params);
    }
    low
}

fn scaled_margin(islands: &[PackIsland], params: &PackParams) -> f32 {
    let sum = islands.iter().fold(0f64, |sum, i| sum + f64::from((i.half.x * 2. * (i.half.y * 2.)).sqrt()));
    (f64::from(params.margin) * sum * f64::from(0.1f32)) as f32
}

/// Overlapping islands stick together and are packed as one.
fn pack_overlapping(islands: &mut [PackIsland], params: &PackParams) -> f32 {
    let count = islands.len();
    let mut nodes: Vec<PackIsland> = islands.iter_mut().map(std::mem::take).collect();
    for node in &mut nodes {
        node.calculate_pivot();
    }
    let overlap = |a: &PackIsland, b: &PackIsland| {
        let (al, ah, bl, bh) = (a.pivot - a.half, a.pivot + a.half, b.pivot - b.half, b.pivot + b.half);
        a.aspect_y == b.aspect_y
            && !(ah.x <= bl.x || ah.y <= bl.y || bh.x <= al.x || bh.y <= al.y)
            && a.tris.chunks_exact(3).any(|s| {
                b.tris.chunks_exact(3).any(|t| blenlib::tri_tri([s[0], s[1], s[2]], [t[0], t[1], t[2]]))
            })
    };
    let mut roots: Vec<usize> = Vec::new();
    let mut merges = Vec::new();
    for i in 0..count {
        let mut island = i;
        for j in (0..roots.len()).rev() {
            let other = roots[j];
            if !overlap(&nodes[island], &nodes[other]) {
                continue;
            }
            let (a, b) = (&nodes[island], &nodes[other]);
            let mut merged = PackIsland::new((a.aspect_y * b.aspect_y).sqrt(), a.pinned || b.pinned);
            for tri in a.tris.chunks_exact(3).chain(b.tris.chunks_exact(3)) {
                merged.add_triangle(tri[0], tri[1], tri[2]);
            }
            merged.calculate_pivot();
            merges.push((island, other, nodes.len()));
            island = nodes.len();
            nodes.push(merged);
            roots.remove(j);
        }
        roots.push(island);
    }
    let mut packing: Vec<PackIsland> = roots.iter().map(|&k| std::mem::take(&mut nodes[k])).collect();
    let result = pack_islands(&mut packing, &PackParams { merge_overlap: false, ..*params });
    for (k, island) in roots.into_iter().zip(packing) {
        nodes[k] = island;
    }
    for &(a, b, merged) in merges.iter().rev() {
        let m = &nodes[merged];
        let (angle, pre_translate, pre_rotate, pinned) = (m.angle, m.pre_translate, m.pre_rotate, m.pinned);
        for child in [a, b] {
            let child = &mut nodes[child];
            child.angle = angle;
            child.pre_translate = pre_translate;
            child.pre_rotate = pre_rotate;
            child.pinned |= pinned;
        }
    }
    for (island, node) in islands.iter_mut().zip(nodes) {
        *island = node;
    }
    result
}

/// Lay the islands out; returns the scale to apply to those that may scale.
/// Read each result with [`PackIsland::transform`].
pub fn pack_islands(islands: &mut [PackIsland], params: &PackParams) -> f32 {
    if islands.is_empty() {
        return 1.;
    }
    if params.merge_overlap {
        return pack_overlapping(islands, params);
    }
    if islands.len() > 1 && islands.iter().map(|i| i.tris.len()).sum::<usize>() >= 4096 {
        islands.par_iter_mut().for_each(|i| i.finalize(params));
    } else {
        islands.iter_mut().for_each(|i| i.finalize(params));
    }
    let scalable = islands.iter().filter(|i| i.can_scale(params)).count();
    if !islands.iter().any(|i| i.can_translate(params)) {
        return 1.;
    }
    if params.margin_method == Margin::Fraction && params.margin > 0. && scalable > 0 {
        return margin_fraction(islands, params.margin, false, params);
    }
    let margin = if params.margin_method == Margin::Scaled {
        scaled_margin(islands, params)
    } else {
        params.margin
    };
    if scalable > 0 && scalable != islands.len() {
        return margin_fraction(islands, margin, true, params);
    }
    let mut phis = vec![Phi::default(); islands.len()];
    let max = scale_margin(islands, 1., margin, params, &mut phis);
    let result = if scalable > 0 && max > 1e-14 { params.target_extent / max } else { 1. };
    for (island, phi) in islands.iter_mut().zip(phis) {
        island.place(1., phi);
    }
    result
}
