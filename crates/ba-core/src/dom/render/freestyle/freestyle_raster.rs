//! Rasterize a variable-width stroke strip into a linear premultiplied layer.
//! Coverage samples are united within a stroke before applying its opacity, so
//! internal joins and the strip's triangle diagonal do not double the ink.
use super::freestyle_stroke::{Sample, Styled};
use glam::Vec2;
use std::collections::HashMap;

#[derive(Clone, Copy)]
struct Vertex {
    xy: Vec2,
    color: [f32; 4],
}
#[derive(Default)]
struct Coverage {
    mask: u16,
    sum: [f32; 4],
}

pub(super) fn over(dst: &mut [f32; 4], src: [f32; 4]) {
    if src[3] <= 0. {
        return;
    }
    for i in 0..4 {
        dst[i] = src[i] + dst[i] * (1. - src[3]);
    }
}

fn triangle(tri: [Vertex; 3], size: [u32; 2], coverage: &mut HashMap<usize, Coverage>) {
    let [a, b, c] = tri.map(|v| v.xy);
    let ab = b - a;
    let ac = c - a;
    let area = ab.perp_dot(ac);
    if !area.is_finite() || area.abs() < 1e-7 {
        return;
    }
    let lo = a.min(b).min(c).floor().max(Vec2::ZERO);
    let hi = a
        .max(b)
        .max(c)
        .ceil()
        .min(Vec2::new(size[0] as f32, size[1] as f32));
    let colors = tri.map(|v| {
        [
            v.color[0] * v.color[3],
            v.color[1] * v.color[3],
            v.color[2] * v.color[3],
            v.color[3],
        ]
    });
    let inv = 1. / area;
    for y in lo.y as usize..hi.y as usize {
        for x in lo.x as usize..hi.x as usize {
            let i = y * (size[0] as usize) + x;
            let previous = coverage.get(&i).map_or(0, |cover| cover.mask);
            if previous == u16::MAX {
                continue;
            }
            let mut next = 0u16;
            let mut sum = [0.; 4];
            let base = Vec2::new(x as f32, y as f32) - a;
            for iy in 0..4 {
                for ix in 0..4 {
                    let bit = 1 << (iy * 4 + ix);
                    if previous & bit != 0 {
                        continue;
                    }
                    let v = base + Vec2::new((ix as f32 + 0.5) * 0.25, (iy as f32 + 0.5) * 0.25);
                    let u = v.perp_dot(ac) * inv;
                    let w = ab.perp_dot(v) * inv;
                    let t = 1. - u - w;
                    if u >= -1e-6 && w >= -1e-6 && t >= -1e-6 {
                        next |= bit;
                        for (j, dst) in sum.iter_mut().enumerate() {
                            *dst += colors[0][j] * t + colors[1][j] * u + colors[2][j] * w;
                        }
                    }
                }
            }
            if next != 0 {
                let pixel = coverage.entry(i).or_default();
                pixel.mask |= next;
                for (dst, x) in pixel.sum.iter_mut().zip(sum) {
                    *dst += x;
                }
            }
        }
    }
}

fn offset(p: Sample, normal: Vec2) -> [Vertex; 2] {
    [
        Vertex {
            xy: p.xy + normal * p.left,
            color: p.rgba,
        },
        Vertex {
            xy: p.xy - normal * p.right,
            color: p.rgba,
        },
    ]
}

pub(super) fn draw(layer: &mut [[f32; 4]], size: [u32; 2], mut stroke: Styled) {
    let p = &mut stroke.points;
    p.dedup_by(|a, b| a.xy.distance_squared(b.xy) < 1e-10);
    if p.len() < 2 || p.iter().all(|s| s.rgba[3] <= 0.) {
        return;
    }
    let end = p.len() - 1;
    if stroke.caps == 3 && !stroke.cyclic {
        let a = (p[1].xy - p[0].xy).normalize_or_zero();
        let b = (p[end].xy - p[end - 1].xy).normalize_or_zero();
        let first = &mut p[0];
        first.xy -= a * (first.left + first.right) * 0.5;
        let last = &mut p[end];
        last.xy += b * (last.left + last.right) * 0.5;
    }
    let outer = |i: usize| {
        let old = if i == 0 {
            if stroke.cyclic { end - 1 } else { 0 }
        } else {
            i - 1
        };
        let next = if i == end {
            if stroke.cyclic { 1 } else { end }
        } else {
            i + 1
        };
        let a = (p[i].xy - p[old].xy).normalize_or_zero().perp();
        let b = (p[next].xy - p[i].xy).normalize_or_zero().perp();
        let n = (a + b).normalize_or_zero();
        let normal = if a == Vec2::ZERO || b == Vec2::ZERO {
            n
        } else {
            n / n.dot(a).max(0.33)
        };
        offset(p[i], normal)
    };
    let mut coverage = HashMap::new();
    let mut start = outer(0);
    for i in 1..=end {
        let stop = outer(i);
        triangle([start[0], start[1], stop[0]], size, &mut coverage);
        triangle([start[1], stop[0], stop[1]], size, &mut coverage);
        start = stop;
    }
    if stroke.caps == 2 && !stroke.cyclic {
        for (i, neighbor) in [(0, 1), (end, end - 1)] {
            let away = (p[i].xy - p[neighbor].xy).normalize_or_zero();
            let left = away.perp();
            let (a, b) = if i == 0 {
                (p[i].right, p[i].left)
            } else {
                (p[i].left, p[i].right)
            };
            let radius = (a + b) * 0.5;
            let center = p[i].xy + left * (a - b) * 0.5;
            let vertex = |xy| Vertex {
                xy,
                color: p[i].rgba,
            };
            let mut old = center + left * radius;
            for j in 1..=12 {
                let angle = j as f32 * std::f32::consts::PI / 12.;
                let next = center + (left * angle.cos() + away * angle.sin()) * radius;
                triangle(
                    [vertex(center), vertex(old), vertex(next)],
                    size,
                    &mut coverage,
                );
                old = next;
            }
        }
    }
    for (i, c) in coverage {
        over(&mut layer[i], c.sum.map(|v| v / 16.));
    }
}
