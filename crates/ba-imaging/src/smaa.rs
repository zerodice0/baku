// SPDX-FileCopyrightText: 2013 Jorge Jimenez, Jose I. Echevarria, Belen Masia,
// Fernando Navarro, and Diego Gutierrez
// SPDX-FileCopyrightText: 2019-2023 Blender Authors
// SPDX-License-Identifier: MIT AND GPL-2.0-or-later

//! CPU SMAA 1x, adapted from Blender's compositor `algorithms/intern/smaa.cc`.

use glam::Vec2;
use rayon::prelude::*;

type Pixel = [f32; 4];

#[derive(Clone, Copy)]
struct Shape { w: usize, h: usize }

impl Shape {
    fn len(self) -> usize { self.w * self.h }
}

fn lerp(a: f32, b: f32, f: f32) -> f32 { a + (b - a) * f }

fn frame_pixels(shape: Shape, f: impl Fn(usize, usize) -> Pixel + Sync) -> Vec<Pixel> {
    let at = |i| f(i % shape.w, i / shape.w);
    if shape.len() >= 65_536 {
        (0..shape.len()).into_par_iter().map(at).collect()
    } else {
        (0..shape.len()).map(at).collect()
    }
}

// MIT, same 2013 authors above. `blenlib/intern/smaa_textures.cc`: the first
// 80 rows of the RG8 area table (1x uses sample index 0), then the R8 search table.
const TABLES: &[u8; 160 * 80 * 2 + 64 * 16] = include_bytes!("smaa_1x.bin");
const SEARCH_START: usize = 160 * 80 * 2;

fn fetch(shape: Shape, x: i64, y: i64) -> usize {
    let x = x.clamp(0, shape.w as i64 - 1) as usize;
    let y = y.clamp(0, shape.h as i64 - 1) as usize;
    (shape.h - 1 - y) * shape.w + x
}

fn bilinear<const N: usize>(p: Vec2, get: impl Fn(i64, i64) -> [f32; N]) -> [f32; N] {
    let floor = p.floor();
    let frac = p - floor;
    let (x, y) = (floor.x as i64, floor.y as i64);
    let (a, b, c, d) = (get(x, y), get(x + 1, y), get(x, y + 1), get(x + 1, y + 1));
    std::array::from_fn(|i| lerp(lerp(a[i], b[i], frac.x), lerp(c[i], d[i], frac.x), frac.y))
}

fn table<const N: usize>(data: &[u8], w: usize, h: usize, at: Vec2) -> [f32; N] {
    bilinear(at, |x, y| {
        let x = x.clamp(0, w as i64 - 1) as usize;
        let y = y.clamp(0, h as i64 - 1) as usize;
        std::array::from_fn(|i| f32::from(data[(y * w + x) * N + i]) * (1. / 255.))
    })
}

fn area(p: Vec2) -> Vec2 {
    Vec2::from_array(table(&TABLES[..SEARCH_START], 160, 80, p))
}

struct Edges<'a> {
    shape: Shape,
    pixels: &'a [[u8; 2]],
}

impl Edges<'_> {
    fn pixel(&self, x: i64, y: i64) -> [f32; 2] {
        self.pixels[fetch(self.shape, x, y)].map(f32::from)
    }

    fn at(&self, p: Vec2) -> Vec2 {
        Vec2::from_array(bilinear(p, |x, y| self.pixel(x, y)))
    }

    fn near(&self, p: Vec2) -> Vec2 {
        Vec2::from_array(self.pixel(p.x.round() as i64, p.y.round() as i64))
    }

    // Pseudo-gather reconstructs adjacent edges from fractional bilinear taps.
    fn search(&self, mut p: Vec2, dir: f32, vertical: bool) -> f32 {
        let axis = usize::from(vertical);
        let mut edge = Vec2::ZERO;
        for _ in 0..16 {
            let e = self.at(p);
            edge = if vertical { Vec2::new(e.y, e.x) } else { e };
            p[axis] += dir * 2.;
            if edge.y <= 0.8281 || edge.x != 0. { break; }
        }
        let bias = if dir < 0. { 0. } else { 33. };
        let [length] = table(&TABLES[SEARCH_START..], 64, 16,
            Vec2::new(edge.x * 32. + bias, 32. - edge.y * 32.));
        p[axis] - dir * (3.25 - (255. / 127.) * length)
    }

    fn line_weights(&self, p: Vec2, vertical: bool, corners: f32) -> Vec2 {
        let orient = |x, y| if vertical { Vec2::new(y, x) } else { Vec2::new(x, y) };
        let l = self.search(p + orient(-0.25, -0.125), -1., vertical);
        let r = self.search(p + orient(1.25, -0.125), 1., vertical);
        let axis = usize::from(vertical);
        let other = p[1 - axis];
        let dist = (Vec2::new(l, r) - p[axis]).round().abs();
        let crossing = Vec2::new(
            self.at(orient(l, other - 0.25))[axis],
            self.at(orient(r + 1., other - 0.25))[axis],
        );
        let mut weights = area((4. * crossing).round() * 16. + Vec2::new(dist.x.sqrt(), dist.y.sqrt()));
        let sides = Vec2::new(f32::from(dist.x <= dist.y), f32::from(dist.y <= dist.x));
        let round = (1. - corners) * sides / (sides.x + sides.y);
        for (i, offset) in [1., -2.].into_iter().enumerate() {
            let left = self.at(orient(l, other + offset))[axis];
            let right = self.at(orient(r + 1., other + offset))[axis];
            weights[i] *= (1. - round.x * left - round.y * right).clamp(0., 1.);
        }
        weights
    }

    fn decode(e: Vec2) -> Vec2 {
        Vec2::new(e.x * (5. * e.x - 3.75).abs(), e.y).round()
    }

    fn diag(&self, mut p: Vec2, dir: Vec2, shifted: bool) -> (f32, f32, Vec2) {
        let mut edge = Vec2::ZERO;
        let mut coverage = 1.;
        let mut distance = -1.;
        if shifted { p.x += 0.25; }
        while distance < 7. && coverage > 0.9 {
            p += dir;
            distance += 1.;
            edge = if shifted { Self::decode(self.at(p)) } else { self.near(p) };
            coverage = 0.5 * (edge.x + edge.y);
        }
        (distance, coverage, edge)
    }

    fn diagonal_weights(&self, p: Vec2, west: bool) -> Vec2 {
        let mut w = Vec2::ZERO;
        let offset = Vec2::new(80., 0.);
        let (mut l, lc, le) = if west { self.diag(p, Vec2::new(-1., 1.), false) }
            else { (0., 0., Vec2::ZERO) };
        l += f32::from(le.y > 0.9);
        let (r, rc, _) = self.diag(p, Vec2::new(1., -1.), false);
        let cross = |edge: Vec2, continuation: f32| {
            if continuation < 0.9 { 2. * edge.y + edge.x } else { 0. }
        };
        if l + r > 2. {
            let le = Self::decode(self.at(p + Vec2::new(-l - 0.75, l)));
            let re = Self::decode(self.at(p + Vec2::new(r + 1., -r - 0.25)));
            w += area(offset + Vec2::new(l, r) + 20. * Vec2::new(cross(le, lc), cross(re, rc)));
        }
        let (l, lc, _) = self.diag(p, -Vec2::ONE, true);
        let (mut r, rc, re) = if self.near(p + Vec2::X).x > 0. {
            self.diag(p, Vec2::ONE, true)
        } else { (0., 0., Vec2::ZERO) };
        r += f32::from(re.y > 0.9);
        if l + r > 2. {
            let left = p - Vec2::splat(l);
            let le = Vec2::new(self.at(left - Vec2::Y).x, self.at(left - Vec2::X).y);
            let re = self.at(p + Vec2::splat(r) + Vec2::X);
            let a = area(offset + Vec2::new(l, r) + 20. * Vec2::new(cross(le, lc), cross(re, rc)));
            w += Vec2::new(a.y, a.x);
        }
        w
    }
}

/// Resolve a top-down float image. No allocation for resolved pixels is
/// needed when the whole plane is below the edge threshold.
pub fn resolve(size: [usize; 2], pixels: &[[f32; 4]], [r, g, b]: [f32; 3], threshold: f32, contrast: f32, corners: f32) -> Option<Vec<[f32; 4]>> {
    resolve_with_luma(size, pixels, [r, g, b, 0.], threshold, contrast, corners, false)
}

/// Workbench SMAA examines the combined log-color and coverage plane and
/// stores blending weights in an RGBA8 UNORM attachment.
pub fn resolve_workbench(size: [usize; 2], pixels: &[[f32; 4]]) -> Option<Vec<[f32; 4]>> {
    resolve_with_luma(size, pixels, [1.; 4], 0.1, 2., 0.25, true)
}

fn resolve_with_luma([w, h]: [usize; 2], pixels: &[[f32; 4]], luma: [f32; 4],
    threshold: f32, contrast: f32, corners: f32, unorm_weights: bool,
) -> Option<Vec<[f32; 4]>> {
    let s = Shape { w, h };
    if w == 0 || h == 0 || w.checked_mul(h) != Some(pixels.len()) { return None; }
    let color = |x, y| pixels[fetch(s, x, y)];
    let luminance = |x, y| {
        let p = color(x, y);
        luma[0] * p[0] + luma[1] * p[1] + luma[2] * p[2] + luma[3] * p[3]
    };
    let edge_pixel = |i| {
        let x = (i % s.w) as i64;
        let y = (s.h - 1 - i / s.w) as i64;
        let v = luminance(x, y);
        let left = luminance(x - 1, y);
        let top = luminance(x, y - 1);
        let dx = (v - left).abs();
        let dy = (v - top).abs();
        if dx < threshold && dy < threshold { return [0; 2]; }
        let max = dx.max(dy)
            .max((v - luminance(x + 1, y)).abs())
            .max((v - luminance(x, y + 1)).abs())
            .max((left - luminance(x - 2, y)).abs())
            .max((top - luminance(x, y - 2)).abs());
        [u8::from(dx >= threshold && contrast * dx >= max), u8::from(dy >= threshold && contrast * dy >= max)]
    };
    let edge_pixels: Vec<_> = if pixels.len() >= 65_536 {
        (0..s.len()).into_par_iter().map(edge_pixel).collect()
    } else { (0..s.len()).map(edge_pixel).collect() };
    if !edge_pixels.iter().any(|&e| e != [0; 2]) { return None; }
    let edges = Edges { shape: s, pixels: &edge_pixels };
    let weights = |x: usize, row: usize| {
        let p = Vec2::new(x as f32, (s.h - 1 - row) as f32);
        let [west, north] = edge_pixels[row * s.w + x];
        let mut horizontal = Vec2::ZERO;
        let mut vertical = Vec2::ZERO;
        if north != 0 {
            horizontal = edges.diagonal_weights(p, west != 0);
            if horizontal != Vec2::ZERO {
                return [horizontal.x, horizontal.y, 0., 0.];
            }
            horizontal = edges.line_weights(p, false, corners);
        }
        if west != 0 { vertical = edges.line_weights(p, true, corners); }
        [horizontal.x, horizontal.y, vertical.x, vertical.y]
    };
    let weights = if unorm_weights {
        frame_pixels(s, |x, y| weights(x, y).map(|w| (w.clamp(0., 1.) * 255.).round() / 255.))
    } else { frame_pixels(s, weights) };
    let weight = |x, y| weights[fetch(s, x, y)];
    Some(frame_pixels(s, |x, row| {
        let (x, y) = (x as i64, (s.h - 1 - row) as i64);
        let here = weight(x, y);
        let (right, top, left, bottom) = (weight(x + 1, y)[3], weight(x, y + 1)[1], here[2], here[0]);
        if right + top + left + bottom < 1e-5 { return color(x, y); }
        let (dir, a, b) = if right.max(left) > top.max(bottom) { (Vec2::X, right, left) }
            else { (Vec2::Y, top, bottom) };
        let p = Vec2::new(x as f32, y as f32);
        let first: Pixel = bilinear(p + dir * a, color);
        let second: Pixel = bilinear(p - dir * b, color);
        std::array::from_fn(|i| (first[i] * a + second[i] * b) / (a + b))
    }))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn workbench_smaa_detects_coverage_edges_on_black() {
        let shape = Shape { w: 8, h: 8 };
        let pixels = frame_pixels(shape, |x, y| [0., 0., 0., f32::from(x > y)]);
        assert!(resolve_workbench([8, 8], &pixels).unwrap().iter().any(|p| p[3] > 0. && p[3] < 1.));
    }

    #[test]
    fn stair_step_blends_but_straight_edge_remains_sharp() {
        let shape = Shape { w: 8, h: 8 };
        for descending in [false, true] {
            let steps = frame_pixels(shape, |x, y| {
                [f32::from(x > if descending { shape.h - 1 - y } else { y }); 4]
            });
            let alias = resolve([shape.w, shape.h], &steps, [1., 0., 0.], 0.1, 2., 0.25).unwrap();
            assert!(alias.iter().any(|p| p[0] > 0. && p[0] < 1.));
            assert_eq!(alias[0], [0.; 4]);
        }
        let straight = frame_pixels(shape, |x, _| [f32::from(x >= 4); 4]);
        let alias = resolve([shape.w, shape.h], &straight, [1., 0., 0.], 0.1, 2., 0.25);
        assert_eq!(alias.as_deref().unwrap_or(&straight), straight);
    }
}
