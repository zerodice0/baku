//! Rasterize variable-width stroke strips into a linear premultiplied layer.
//! Coverage samples are united within a stroke before applying its opacity, so
//! internal joins and the strip's triangle diagonal do not double the ink.
//! Strokes composite per coverage sample, then the render engine's pixel filter
//! resolves the samples like the engine that draws Blender's stroke meshes.
use super::freestyle_stroke::{Sample, Styled};
use super::linestyle_shader::{LineShader, StrokeShaderInput};
use crate::blend_bridge::eval::nodes_mesh::gn_textures::mix_color;
use glam::{Vec2, Vec3};
use std::collections::HashMap;

#[derive(Clone, Copy)]
struct Vertex {
    xy: Vec2,
    color: [f32; 4],
    arc: f32,
    across: f32,
    depth: f32,
}
struct Coverage {
    mask: u16,
    samples: [[f32; 4]; 16],
}
impl Default for Coverage {
    fn default() -> Self {
        Self { mask: 0, samples: [[0.; 4]; 16] }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Filter {
    Box,
    /// Cycles' Gaussian over its filter width.
    Gaussian(f32),
    /// Cycles' Blackman-Harris over its filter width.
    BlackmanHarris(f32),
    /// The EEVEE and Workbench film filter of `r.gauss` radius.
    Film(f32),
}

impl Filter {
    /// The support radius in pixels.
    fn radius(self) -> f32 {
        match self {
            Self::Box => 0.5,
            Self::Gaussian(width) => width * 1.5,
            Self::BlackmanHarris(width) => width,
            Self::Film(radius) => radius,
        }
    }

    fn weight(self, d: Vec2) -> f32 {
        let inside = d.abs().max_element() <= self.radius();
        match self {
            Self::Box => f32::from(u8::from(inside)),
            Self::Gaussian(width) => if inside {
                let v = d * (6. / (width * 3.));
                (-2. * v.length_squared()).exp()
            } else { 0. },
            Self::BlackmanHarris(width) => if inside {
                let axis = |v: f32| {
                    let v = std::f32::consts::TAU * (v / (width * 2.) + 0.5);
                    0.35875 - 0.48829 * v.cos() + 0.14128 * (2. * v).cos() - 0.01168 * (3. * v).cos()
                };
                axis(d.x) * axis(d.y)
            } else { 0. },
            Self::Film(radius) => if d.length_squared() < radius * radius {
                (d.length_squared() * -0.5 / (0.284_f32 * 0.284) / (radius * radius)).exp()
            } else { 0. },
        }
    }
}

/// The 4×4 coverage samples of every inked pixel.
pub(super) struct Canvas {
    size: [u32; 2],
    pixels: HashMap<usize, [[f32; 4]; 16]>,
}

impl Canvas {
    pub(super) fn new(size: [u32; 2]) -> Self {
        Self { size, pixels: HashMap::new() }
    }

    pub(super) fn resolve(self, filter: Filter, len: usize) -> Vec<[f32; 4]> {
        let Self { size, pixels } = self;
        let mut layer = vec![[0.; 4]; len];
        let [width, height] = size.map(|v| v as isize);
        let reach = (filter.radius() - 0.5).clamp(0., 16.).ceil() as isize;
        // Weights per neighbor offset and source sample, normalized together.
        let mut table = Vec::new();
        let mut total = 0.;
        for y in -reach..=reach {
            for x in -reach..=reach {
                let weights: [f32; 16] = std::array::from_fn(|i| {
                    let sample = Vec2::new((i % 4) as f32, (i / 4) as f32) * 0.25 + Vec2::splat(0.125 - 0.5);
                    filter.weight(sample - Vec2::new(x as f32, y as f32))
                });
                total += weights.iter().sum::<f32>();
                if weights.iter().any(|w| *w != 0.) {
                    table.push((x, y, weights));
                }
            }
        }
        for (i, samples) in pixels {
            let (px, py) = (i as isize % width, i as isize / width);
            for &(x, y, weights) in &table {
                let (x, y) = (px + x, py + y);
                if x < 0 || y < 0 || x >= width || y >= height {
                    continue;
                }
                let dst = &mut layer[(y * width + x) as usize];
                for (sample, weight) in samples.iter().zip(weights) {
                    for (dst, src) in dst.iter_mut().zip(sample) {
                        *dst += src * (weight / total);
                    }
                }
            }
        }
        layer
    }
}

struct StrokeUv {
    inv_width: f32,
    tip_scale: f32,
    end_u: f32,
    start_tip: bool,
    end_tip: bool,
}

impl StrokeUv {
    fn coordinates(&self, arc: f32, across: f32) -> ([f32; 2], [f32; 2]) {
        let uv = [arc * self.inv_width, across];
        let u = arc * self.tip_scale;
        let tip = if self.start_tip && u < 0.25 {
            [u, (across - 1.) * 0.5]
        } else if self.end_tip && u > self.end_u {
            [0.75 + (u - self.end_u), (across - 1.) * 0.5]
        } else {
            [u - 0.25, across * 0.5]
        };
        (uv, tip)
    }
}

struct ShaderBatch<'s, 'a> {
    shader: &'s LineShader<'a>,
    uv: StrokeUv,
    origin: Vec3,
    inv_extent: Vec3,
    height: f32,
    inputs: Vec<StrokeShaderInput>,
    samples: Vec<(usize, usize)>,
}

impl ShaderBatch<'_, '_> {
    fn flush(&mut self, coverage: &mut HashMap<usize, Coverage>) -> anyhow::Result<()> {
        if self.inputs.is_empty() {
            return Ok(());
        }
        let outputs = self.shader.evaluate(&self.inputs)?;
        for ((input, output), (pixel, slot)) in self.inputs.drain(..).zip(outputs).zip(self.samples.drain(..)) {
            let fac = output.alpha_factor.clamp(0., 1.);
            let alpha = (input.opacity * (1. - fac) + output.alpha * fac).clamp(0., 1.);
            let [r, g, b] = input.color;
            let [nr, ng, nb] = output.color;
            let color = mix_color(i32::from(output.color_blend), output.color_factor,
                [r, g, b, 1.], [nr, ng, nb, 1.], true, output.clamp_color);
            coverage.get_mut(&pixel).unwrap().samples[slot] =
                [color[0] * alpha, color[1] * alpha, color[2] * alpha, alpha];
        }
        Ok(())
    }
}

fn srgb_to_linear(x: f32) -> f32 {
    if x <= 0.04045 { x / 12.92 } else { ((x + 0.055) / 1.055).powf(2.4) }
}

pub(super) fn over(dst: &mut [f32; 4], src: [f32; 4]) {
    if src[3] <= 0. {
        return;
    }
    for i in 0..4 {
        dst[i] = src[i] + dst[i] * (1. - src[3]);
    }
}

fn triangle(
    tri: [Vertex; 3],
    size: [u32; 2],
    coverage: &mut HashMap<usize, Coverage>,
    mut shader: Option<&mut ShaderBatch<'_, '_>>,
) -> anyhow::Result<()> {
    let [a, b, c] = tri.map(|v| v.xy);
    let ab = b - a;
    let ac = c - a;
    let area = ab.perp_dot(ac);
    if !area.is_finite() || area.abs() < 1e-7 {
        return Ok(());
    }
    let lo = a.min(b).min(c).floor().max(Vec2::ZERO);
    let hi = a
        .max(b)
        .max(c)
        .ceil()
        .min(Vec2::new(size[0] as f32, size[1] as f32));
    let (colors, opacity) = if shader.is_some() {
        // Blender stores sRGB paint and copies its alpha byte to all
        // three color channels of a separate opacity attribute.
        let colors = tri.map(|v| std::array::from_fn(|i| {
            let c = if i == 3 { v.color[i] } else { ba_blend::mesh::linear_to_srgb(v.color[i]) };
            let byte = (c.clamp(0., 1.) * 255.).round() / 255.;
            if i == 3 { byte } else { srgb_to_linear(byte) }
        }));
        (colors, colors.map(|c| srgb_to_linear(c[3])))
    } else {
        (tri.map(|v| [v.color[0] * v.color[3], v.color[1] * v.color[3], v.color[2] * v.color[3], v.color[3]]), [0.; 3])
    };
    let inv = 1. / area;
    for y in lo.y as usize..hi.y as usize {
        for x in lo.x as usize..hi.x as usize {
            let i = y * (size[0] as usize) + x;
            let previous = coverage.get(&i).map_or(0, |cover| cover.mask);
            if previous == u16::MAX {
                continue;
            }
            let mut next = 0u16;
            let mut samples = [[0.; 4]; 16];
            let base = Vec2::new(x as f32, y as f32) - a;
            for (k, sample) in samples.iter_mut().enumerate() {
                let bit = 1 << k;
                if previous & bit != 0 {
                    continue;
                }
                let v = base + Vec2::new(((k % 4) as f32 + 0.5) * 0.25, ((k / 4) as f32 + 0.5) * 0.25);
                let u = v.perp_dot(ac) * inv;
                let w = ab.perp_dot(v) * inv;
                let t = 1. - u - w;
                if u >= -1e-6 && w >= -1e-6 && t >= -1e-6 {
                    next |= bit;
                    let interp = |[a,b,c]: [f32; 3]| a * t + b * u + c * w;
                    let color = std::array::from_fn::<_, 4, _>(|j| interp(colors.map(|color| color[j])));
                    if let Some(shader) = shader.as_deref_mut() {
                        let (uv, tip_uv) = shader.uv.coordinates(interp(tri.map(|v| v.arc)), interp(tri.map(|v| v.across)));
                        let xy = a + v;
                        let p = Vec3::new(xy.x, shader.height - xy.y, interp(tri.map(|v| v.depth)));
                        shader.inputs.push(StrokeShaderInput {
                            uv, tip_uv, position: p.to_array(),
                            generated: ((p - shader.origin) * shader.inv_extent).to_array(),
                            color: [color[0], color[1], color[2]], alpha: color[3], opacity: interp(opacity),
                        });
                        shader.samples.push((i, k));
                    } else {
                        *sample = color;
                    }
                }
            }
            if next != 0 {
                let pixel = coverage.entry(i).or_default();
                pixel.mask |= next;
                for (k, (dst, sample)) in pixel.samples.iter_mut().zip(samples).enumerate() {
                    if next & (1 << k) != 0 {
                        *dst = sample;
                    }
                }
            }
            if let Some(shader) = shader.as_deref_mut().filter(|batch| batch.inputs.len() >= 256) {
                shader.flush(coverage)?;
            }
        }
    }
    Ok(())
}

fn offset(p: Sample, normal: Vec2, depth: f32) -> [Vertex; 2] {
    [
        Vertex {
            xy: p.xy + normal * p.left,
            color: p.rgba,
            arc: p.arc,
            across: -1.,
            depth: depth - 0.00001,
        },
        Vertex {
            xy: p.xy - normal * p.right,
            color: p.rgba,
            arc: p.arc,
            across: 0.,
            depth,
        },
    ]
}

pub(super) fn draw(
    canvas: &mut Canvas,
    mut stroke: Styled,
    shader: Option<&LineShader<'_>>,
    spacing: f32,
) -> anyhow::Result<()> {
    let size = canvas.size;
    let p = &mut stroke.points;
    p.dedup_by(|a, b| a.xy.distance_squared(b.xy) < 1e-10);
    if p.len() < 2 || shader.is_none() && p.iter().all(|s| s.rgba[3] <= 0.) {
        return Ok(());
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
        let a = p[i].xy - p[i.saturating_sub(1)].xy;
        let b = p[(i + 1).min(end)].xy - p[i].xy;
        let normal = if i == 0 {
            b.normalize_or_zero().perp()
        } else if i == end {
            a.normalize_or_zero().perp()
        } else if a.length_squared().min(b.length_squared()) < 1e-10 {
            Vec2::ZERO
        } else {
            let a = a.normalize().perp();
            let b = b.normalize().perp();
            let bisector = (a + b).normalize_or_zero();
            let cos = bisector.dot(a);
            if cos < 0.5 || bisector.dot(b.perp()).abs() < 0.05 {
                bisector
            } else {
                bisector / cos
            }
        };
        offset(p[i], normal, -0.1 - (2 * i + 1) as f32 * 0.00001)
    };
    let mut shader = shader.map(|shader| {
        let width_sum = |points: &[Sample]| points.iter().map(|v| v.left + v.right).sum::<f32>();
        let average = if p.len() == 2 { width_sum(p) * 0.5 } else {
            width_sum(&p[1..end]) / (p.len() - 2) as f32
        };
        let width = (average * spacing.clamp(0.01, 100.)).max(f32::EPSILON);
        let tiles = (stroke.length / width).round();
        let uv = StrokeUv {
            inv_width: width.recip(),
            tip_scale: (tiles + 0.5) / stroke.length,
            end_u: tiles + 0.25,
            start_tip: p[0].arc == 0.,
            end_tip: p[end].arc == stroke.length,
        };
        let height = size[1] as f32;
        let (lo, hi) = (0..=end).flat_map(outer).fold(
            (Vec3::splat(f32::INFINITY), Vec3::splat(f32::NEG_INFINITY)), |(lo, hi), v| {
                let p = Vec3::new(v.xy.x, height - v.xy.y, v.depth);
                (lo.min(p), hi.max(p))
            },
        );
        let extent = hi - lo;
        ShaderBatch {
            shader, uv, origin: lo, inv_extent: extent.to_array().map(|e| if e == 0. { 0. } else { 1. / e }).into(),
            height, inputs: Vec::new(), samples: Vec::new(),
        }
    });
    let mut coverage = HashMap::new();
    let mut start = outer(0);
    for i in 1..=end {
        let stop = outer(i);
        triangle([start[0], start[1], stop[0]], size, &mut coverage, shader.as_mut())?;
        triangle([start[1], stop[0], stop[1]], size, &mut coverage, shader.as_mut())?;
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
            let vertex = |xy: Vec2| Vertex {
                xy,
                color: p[i].rgba,
                arc: p[i].arc,
                across: if radius > 0. {
                    let v = (xy - center).dot(left) / radius;
                    (v * if i == 0 { 0.5 } else { -0.5 }) - 0.5
                } else { -0.5 },
                depth: -0.1 - (2 * i + 1) as f32 * 0.00001,
            };
            let mut old = center + left * radius;
            for j in 1..=12 {
                let angle = j as f32 * std::f32::consts::PI / 12.;
                let next = center + (left * angle.cos() + away * angle.sin()) * radius;
                triangle(
                    [vertex(center), vertex(old), vertex(next)],
                    size,
                    &mut coverage,
                    shader.as_mut(),
                )?;
                old = next;
            }
        }
    }
    if let Some(shader) = &mut shader {
        shader.flush(&mut coverage)?;
    }
    for (i, c) in coverage {
        for (dst, src) in canvas.pixels.entry(i).or_insert([[0.; 4]; 16]).iter_mut().zip(c.samples) {
            over(dst, src);
        }
    }
    Ok(())
}
