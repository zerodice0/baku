use ba_blend::Value as Record;
use ba_protocol::CommandError;
use rustfft::{Fft, FftPlanner, num_complex::Complex32};

use super::pixels::{Data, Pixel, Shape, accum, frame_pixels, lerp, sample};
use super::point::{hsv_to_rgb, rgb_to_hsv};
use super::spatial::gaussian;
use super::{Arg, WHITE, node_error};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum Output {
    Image,
    Glare,
    Highlights,
}

pub(super) fn operation(
    node: Record<'_>,
    output: &str,
    scene: Record<'_>,
) -> Result<(Output, Vec<Arg>), CommandError> {
    let legacy = node.follow("storage").filter(|s| s.ty() == "NodeGlare");
    let legacy_float = |field, default| legacy.and_then(|s| s.field(field)).map_or(default, |v| v.float(""));
    let legacy_int = |field, default| legacy.and_then(|s| s.field(field)).map_or(default, |v| v.int(""));
    let old_mix = legacy_float("mix", 0.);
    let out = match output {
        "Image" if old_mix > 0.5 && !node.list("outputs").any(|s| s.string("identifier") == "Glare") => Output::Glare,
        "Image" => Output::Image,
        "Glare" => Output::Glare,
        "Highlights" => Output::Highlights,
        _ => return Err(node_error(node, "unknown Glare output")),
    };
    let f = Arg::float;
    let m = Arg::menu;
    let mode = legacy_int("type", 2);
    let size = legacy.and_then(|s| s.field("size")).map_or(0.5, |v| {
        let size = v.int("").clamp(1, 9) as i32;
        if mode == 4 { 2f32.powi(size - 9) }
        else {
            let dim = scene.int("r.xsch").max(scene.int("r.ysch")) as f32;
            let dim = dim * scene.int("r.size").max(1) as f32 / 100.;
            (((1 << size) + 1) as f32 / dim.max(1.)).min(1.)
        }
    });
    Ok((
        out,
        vec![
            Arg::color("Image", WHITE),
            m("Type", mode as i32),
            m("Quality", legacy_int("quality", 1) as i32),
            f("Highlights Threshold|Threshold", legacy_float("threshold", 1.)),
            f("Highlights Smoothness|Smoothness", 0.1),
            f("Clamp Highlights", 0.),
            f("Maximum Highlights", 10.),
            f("Strength", 1. - (-old_mix).clamp(0., 1.)),
            f("Saturation", 1.),
            Arg::color("Tint", WHITE),
            f("Size", size),
            f("Streaks", legacy_int("streaks", 4) as f32),
            f("Streaks Angle", legacy_float("angle_ofs", 0.)),
            f("Iterations", legacy_int("iter", 3) as f32),
            f("Fade", legacy_float("fade", 0.9)),
            f("Color Modulation", legacy_float("colmod", 0.25)),
            f("Diagonal Star", legacy_int("star_45", 0) as f32),
            Arg::vector("Sun Position", 0.5, 0.5),
            f("Jitter", 0.),
            m("Kernel Data Type", 0),
            f("Float Kernel", 0.),
            Arg::color("Color Kernel", [0.; 4]),
        ],
    ))
}

pub(super) fn glare<'a>(a: &[Data<'a>], out: Output, gpu_compositor: bool) -> Result<Data<'a>, String> {
    let Some(shape) = a[0].shape() else {
        return Ok(if out == Output::Image {
            a[0].clone()
        } else {
            Data::Constant([0.; 4])
        });
    };
    let domain = a[0].realized_domain();
    let source = a[0].realize_in_domain(shape, a[0].translation());
    let (_, input) = source.plane().expect("realized Glare input");
    let f = |i: usize, name| a[i].scalar(name);
    let mode = f(1, "Type")? as i32;
    let quality = f(2, "Quality")? as i32;
    if !(0..=2).contains(&quality) {
        return Err("unknown Glare quality".into());
    }
    let factor = 1usize << quality;
    let small = Shape {
        w: shape.w.div_ceil(factor),
        h: shape.h.div_ceil(factor),
    };
    let threshold = f(3, "Highlights Threshold")?.max(0.);
    let smoothness = f(4, "Highlights Smoothness")?.max(0.);
    let max = if f(5, "Clamp Highlights")? != 0. {
        threshold + f(6, "Maximum Highlights")?.max(0.)
    } else {
        f32::MAX
    };
    let highlights = frame_pixels(small, |x, y| {
        let x = x * factor;
        let bottom = (small.h - 1 - y) * factor;
        let mut p = [0.; 4];
        for dy in 0..factor {
            for dx in 0..factor {
                let index = (shape.h - 1 - (bottom + dy).min(shape.h - 1)) * shape.w
                    + (x + dx).min(shape.w - 1);
                accum(&mut p, input[index], 1. / (factor * factor) as f32);
            }
        }
        let mut hsv = rgb_to_hsv(p);
        let k0 = smoothness.min(threshold).min(max - threshold);
        let k1 = smoothness.min(max).min(max - threshold);
        hsv[2] = smooth_min(max, -smooth_min(-threshold, -hsv[2], k0), k1) - threshold;
        hsv[3] = 1.;
        hsv_to_rgb(hsv)
    });
    if out == Output::Highlights {
        return Ok(Data::owned(
            shape,
            if shape == small {
                highlights
            } else {
                frame_pixels(shape, |x, y| {
                    resized(&highlights, small, shape, x as f32, y as f32)
                })
            },
        ).on_domain(shape, domain));
    }
    let iterations =
        || -> Result<usize, String> { Ok((f(13, "Iterations")? as usize).clamp(2, 5)) };
    let color_mod = || -> Result<f32, String> { Ok(f(15, "Color Modulation")?.clamp(0., 1.)) };
    let get_size = || -> Result<f32, String> { Ok(f(10, "Size")?.clamp(0., 1.)) };
    let (blurred, norm) = match mode {
        0 => (
            simple_star(small, &highlights, iterations()?, f(14, "Fade")?.clamp(0.75, 1.), f(16, "Diagonal Star")? != 0.),
            1.,
        ),
        1 => (fog(small, &highlights, get_size()?)?, 1.),
        2 => (
            streaks(
                small,
                &highlights,
                (f(11, "Streaks")? as usize).clamp(1, 16),
                f(12, "Streaks Angle")?,
                iterations()?,
                f(14, "Fade")?.clamp(0.75, 1.),
                color_mod()?,
            ),
            1.,
        ),
        3 => (
            ghosts(small, &highlights, factor, iterations()?, color_mod()?),
            1.,
        ),
        4 => bloom(small, highlights, get_size()?, gpu_compositor),
        5 => (
            sun_beams(small, highlights, get_size()?, a[17].constant("Sun Position").unwrap_or([0.; 4]),
                f(18, "Jitter")?.clamp(0., 1.)),
            1.,
        ),
        6 => {
            let color = f(19, "Kernel Data Type")? == 1.;
            let kernel = a[if color { 21 } else { 20 }].realized();
            let Some((size, pixels)) = kernel.plane() else {
                return Ok(mix_result(shape, input, small, &highlights, a, out, 1.)?);
            };
            let scaled = if factor == 1 { Data::Borrowed(size, pixels) } else {
                let out = Shape { w: (size.w / factor).max(1), h: (size.h / factor).max(1) };
                Data::owned(out, frame_pixels(out, |x, y| resized(pixels, size, out, x as f32, y as f32)))
            };
            let source = Data::owned(small, highlights);
            let result = super::spatial::filters::correlate(&source, &scaled, color, true);
            (result.into_frame(small), 1.)
        }
        _ => return Err(format!("unknown Glare Type {mode}")),
    };
    Ok(mix_result(shape, input, small, &blurred, a, out, norm)?.on_domain(shape, domain))
}

fn mix_result<'a>(
    shape: Shape, input: &[Pixel], small: Shape, blurred: &[Pixel], a: &[Data<'a>], out: Output, norm: f32,
) -> Result<Data<'a>, String> {
    let strength = a[7].scalar("Strength")?.max(0.) / norm;
    let saturation = a[8].scalar("Saturation")?.max(0.);
    let tint = a[9].constant("Tint").unwrap_or([0.; 4]);
    Ok(Data::owned(
        shape,
        frame_pixels(shape, |x, y| {
            let r = resized(blurred, small, shape, x as f32, y as f32);
            let [h, s, v, _] = rgb_to_hsv(r);
            let g = hsv_to_rgb([h, (s * saturation).clamp(0., 1.), v, 1.]);
            let mut p = if out == Output::Image {
                input[y * shape.w + x].map(|c| c.max(0.))
            } else {
                [0., 0., 0., 1.]
            };
            for i in 0..3 {
                p[i] += g[i] * tint[i] * strength;
            }
            p
        }),
    ))
}

fn sun_beams(shape: Shape, input: Vec<Pixel>, size: f32, position: Pixel, jitter: f32) -> Vec<Pixel> {
    let dim = glam::Vec2::new(shape.w as f32, shape.h as f32);
    let source = glam::Vec2::new(position[0], position[1]);
    let max_steps = (size * dim.length()) as usize;
    if max_steps == 0 { return input; }
    frame_pixels(shape, |x, y| {
        let pos = glam::Vec2::new(x as f32, (shape.h - 1 - y) as f32);
        let unbounded = (pos - source * dim).length().max(1.);
        let steps = max_steps.min(unbounded as usize);
        let start = (pos + 0.5) / dim;
        let step = (source - start) / unbounded;
        let count = ((1. - jitter) * steps as f32) as usize;
        let offset = if jitter == 0. { 0. } else {
            ba_core::compositor::pixel_noise(x as u32, (shape.h - 1 - y) as u32)
        };
        let mut p = [0.; 4];
        let mut weight = 0.;
        for i in 0..=count {
            let index = if jitter < 1. { (i as f32 + offset) / (1. - jitter) } else { 0. };
            let st = start + index * step;
            if st.x < 0. || st.x > 1. || st.y < 0. || st.y > 1. { break; }
            let w = (1. - index / steps as f32).powi(2);
            let color = sample(&input, shape, st.x * dim.x - 0.5, (1. - st.y) * dim.y - 0.5, 1, [0; 2]);
            accum(&mut p, color, w);
            weight += w;
        }
        if weight != 0. { p.map(|v| v / weight) } else { input[y * shape.w + x] }
    })
}

fn simple_star(shape: Shape, input: &[Pixel], iterations: usize, fade: f32, diagonal: bool) -> Vec<Pixel> {
    let mut output = vec![[0., 0., 0., 1.]; shape.len()];
    let mut line = Vec::with_capacity(shape.w.max(shape.h));
    let (w, h) = (shape.w as isize, shape.h as isize);
    let inside = |x, y| (0..w).contains(&x) && (0..h).contains(&y);
    for (dx, dy) in if diagonal { [(1, -1), (-1, -1)] } else { [(1, 0), (0, -1)] } {
        let mut filter = |x0, y0| {
            let (mut x, mut y) = (x0, y0);
            line.clear();
            while inside(x, y) {
                line.push(input[y as usize * shape.w + x as usize]);
                x += dx;
                y += dy;
            }
            let len = line.len();
            for d in 1..iterations {
                let mut step = |i: usize| {
                    let prev = i.checked_sub(d).map_or([0.; 4], |j| line[j]);
                    let next = line.get(i + d).copied().unwrap_or([0.; 4]);
                    for c in 0..3 {
                        line[i][c] = lerp(line[i][c], (prev[c] + next[c]) * 0.5, fade);
                    }
                };
                for i in 0..len { step(i); }
                for i in (0..len).rev() { step(i); }
            }
            for (j, color) in line.iter().enumerate() {
                let x = x0 + j as isize * dx;
                let y = y0 + j as isize * dy;
                let p = &mut output[y as usize * shape.w + x as usize];
                for c in 0..3 { p[c] += color[c]; }
            }
        };
        if dx != 0 {
            let start_x = if dx > 0 { 0 } else { w - 1 };
            for y in 0..h { filter(start_x, y); }
        }
        if dy != 0 {
            for x in 0..w {
                if dx == 0 || (0..w).contains(&(x - dx)) {
                    filter(x, h - 1);
                }
            }
        }
    }
    output
}

fn smooth_min(a: f32, b: f32, k: f32) -> f32 {
    if k == 0. {
        return a.min(b);
    }
    let h = (k - (a - b).abs()).max(0.) / k;
    a.min(b) - h * h * k * 0.25
}

fn resized(p: &[Pixel], from: Shape, to: Shape, x: f32, y: f32) -> Pixel {
    sample(
        p,
        from,
        (x + 0.5) * (from.w as f32 / to.w as f32) - 0.5,
        (y + 0.5) * (from.h as f32 / to.h as f32) - 0.5,
        1,
        [1; 2],
    )
}

fn bloom(shape: Shape, image: Vec<Pixel>, size: f32, gpu_compositor: bool) -> (Vec<Pixel>, f32) {
    let levels = ((shape.w.min(shape.h) as f32 * size).max(1.).log2() as usize).max(1);
    let mut chain = vec![(shape, image)];
    for level in 1..levels {
        let (from, p) = chain.last().unwrap();
        let to = Shape {
            w: from.w / 2,
            h: from.h / 2,
        };
        let p = frame_pixels(to, |x, y| {
            let x = (x as f32 + 0.5) * (from.w as f32 / to.w as f32) - 0.5;
            let y = (y as f32 + 0.5) * (from.h as f32 / to.h as f32) - 0.5;
            let s = |u: f32, v: f32| sample(p, *from, x + u, y + v, 1, [1; 2]);
            let near = [s(-1., -1.), s(1., -1.), s(1., 1.), s(-1., 1.)];
            let axes = [s(-2., 0.), s(0., -2.), s(2., 0.), s(0., 2.)];
            let corners = [s(-2., -2.), s(2., -2.), s(2., 2.), s(-2., 2.)];
            let center = s(0., 0.);
            let mut out = [0.; 4];
            if level == 1 {
                accum(&mut out, karis(near, gpu_compositor), 0.5);
                for i in 0..4 {
                    accum(
                        &mut out,
                        karis([center, axes[i], corners[i], axes[(i + 1) % 4]], gpu_compositor),
                        0.125,
                    );
                }
            } else {
                accum(&mut out, center, 0.125);
                for i in 0..4 {
                    accum(&mut out, near[i], 0.125);
                    accum(&mut out, axes[i], 0.0625);
                    accum(&mut out, corners[i], 0.03125);
                }
            }
            out
        });
        chain.push((to, p));
    }
    while chain.len() > 1 {
        let (small, src) = chain.pop().unwrap();
        let (large, dst) = chain.last_mut().unwrap();
        for (i, p) in dst.iter_mut().enumerate() {
            let (x, y) = ((i % large.w) as f32, (i / large.w) as f32);
            for (dy, wy) in [(-1., 0.25), (0., 0.5), (1., 0.25)] {
                for (dx, wx) in [(-1., 0.25), (0., 0.5), (1., 0.25)] {
                    accum(p, resized(&src, small, *large, x + dx, y + dy), wx * wy);
                }
            }
            p[3] = 1.;
        }
    }
    (chain.pop().unwrap().1, levels as f32)
}

fn karis(p: [Pixel; 4], gpu_compositor: bool) -> Pixel {
    // Blender's GPU Bloom shader reduces the full RGBA vector; its CPU code reduces RGB.
    let w = p.map(|c| {
        let rgb = c[0].max(c[1]).max(c[2]);
        let brightness = if gpu_compositor { rgb.max(c[3]) } else { rgb };
        1. / (1. + brightness)
    });
    let sum = w.iter().sum::<f32>();
    let mut r = [0.; 4];
    for i in 0..4 {
        accum(&mut r, p[i], w[i] / sum);
    }
    r
}

fn streaks(
    s: Shape,
    p: &[Pixel],
    count: usize,
    angle: f32,
    it: usize,
    fade: f32,
    modulation: f32,
) -> Vec<Pixel> {
    let mut all = vec![[0.; 4]; s.len()];
    let mut src = vec![[0.; 4]; s.len()];
    let mut dst = vec![[0.; 4]; s.len()];
    let attenuation = 1. / (6 - it) as f32;
    for i in 0..count {
        let (dy, dx) = (angle + std::f32::consts::TAU * i as f32 / count as f32).sin_cos();
        for j in 0..it {
            let step = 4f32.powi(j as i32);
            let f = fade.powf(step);
            let chroma = 1. - modulation.powi(j as i32 + 1);
            let input = if j == 0 { p } else { src.as_slice() };
            for (i, out) in dst.iter_mut().enumerate() {
                let (x, y) = ((i % s.w) as f32, (i / s.w) as f32);
                let mut r = input[i];
                for (n, (ch, w)) in [(0, f), (2, f * f), (1, f * f * f)].into_iter().enumerate() {
                    let d = step * (n + 1) as f32;
                    let mut q = sample(input, s, x + dx * d, y - dy * d, 1, [0; 2]);
                    for (i, v) in q[..3].iter_mut().enumerate() {
                        if ch != i {
                            *v *= chroma;
                        }
                    }
                    accum(&mut r, q, w);
                }
                *out = r.map(|v| v * 0.5);
            }
            std::mem::swap(&mut src, &mut dst);
        }
        for (a, &s) in all.iter_mut().zip(&src) {
            accum(a, s, attenuation);
        }
    }
    all
}

fn ghosts(s: Shape, p: &[Pixel], quality: usize, it: usize, modulation: f32) -> Vec<Pixel> {
    let r = 16. / quality as f32;
    let blur_small = gaussian(s, p, r);
    let blur_large = gaussian(s, p, r * 2.);
    let sample_scaled = |img: &[Pixel], u: f32, v: f32, scale: f32| {
        sample(
            img,
            s,
            (u * scale + 0.5) * s.w as f32 - 0.5,
            (v * scale + 0.5) * s.h as f32 - 0.5,
            1,
            [0; 2],
        )
    };
    let coords = |x: usize, y: usize| {
        (
            (x as f32 + 0.5) / s.w as f32 - 0.5,
            (y as f32 + 0.5) / s.h as f32 - 0.5,
        )
    };
    let mut src = frame_pixels(s, |x, y| {
        let (u, v) = coords(x, y);
        let d = 2. * u.hypot(v);
        let mut q = [0.; 4];
        for (img, scale) in [(&blur_small, 2.13f32), (&blur_large, -0.97f32)] {
            accum(
                &mut q,
                sample_scaled(img, u, v, scale),
                (1. - d * scale.abs()).max(0.),
            );
        }
        q
    });
    let mut dst = vec![[0.; 4]; s.len()];
    for j in 1..it {
        let offset = if it % 2 == 1 { 0.5 } else { 0. };
        let scales: [f32; 4] = std::array::from_fn(|i| {
            let v = 2.1 * (1. - ((j * 4 + i) as f32 + offset) / (it * 4) as f32);
            if i % 2 == 1 { -0.99 / v } else { v }
        });
        for (i, out) in dst.iter_mut().enumerate() {
            let (u, v) = coords(i % s.w, i / s.w);
            let d = 2. * u.hypot(v);
            let mut q = if j == 1 { [0.; 4] } else { src[i] };
            for (i, scale) in scales.into_iter().enumerate() {
                let mut g = sample_scaled(&src, u, v, scale);
                if let Some(ch) = [None, Some(0), Some(2), Some(1)][i] {
                    for (k, g) in g[..3].iter_mut().enumerate() {
                        if k != ch {
                            *g *= 1. - modulation;
                        }
                    }
                }
                accum(&mut q, g, (1. - d * scale.abs()).max(0.) * 0.25);
            }
            q[3] = 1.;
            *out = q;
        }
        std::mem::swap(&mut src, &mut dst);
    }
    src
}

fn fft_size(n: usize) -> usize {
    let mut i = n.next_multiple_of(2);
    loop {
        let mut j = i;
        for p in [2, 3, 5, 7] {
            while j % p == 0 {
                j /= p;
            }
        }
        if j == 1 {
            return i;
        }
        i += 2;
    }
}

fn fog(shape: Shape, input: &[Pixel], size: f32) -> Result<Vec<Pixel>, String> {
    let kernel = shape.w.max(shape.h);
    let w = fft_size((shape.w + kernel - 1).max(2));
    let h = fft_size((shape.h + kernel - 1).max(2));
    let len = w.checked_mul(h).ok_or("Fog Glow FFT dimensions overflow")?;
    let degrees = lerp(180., 10., size.cbrt()) / kernel as f32;
    let mut spectrum = vec![Complex32::default(); len];
    let mut norm = 0f64;
    for y in 0..h {
        let dy = y.min(h - y) as f32;
        for x in 0..w {
            let dx = x.min(w - x) as f32;
            let angle = degrees * dx.hypot(dy);
            let v = 0.384 * 2.61e6 * (-(angle / 0.02).powi(2)).exp()
                + 0.478 * 20.91 / (angle + 0.02).powi(3)
                + 0.138 * 72.37 / (angle + 0.02).powi(2);
            spectrum[y * w + x].re = v;
            norm += f64::from(v);
        }
    }
    let mut planner = FftPlanner::<f32>::new();
    let (fx, fy) = (planner.plan_fft_forward(w), planner.plan_fft_forward(h));
    let (ix, iy) = (planner.plan_fft_inverse(w), planner.plan_fft_inverse(h));
    let scratch_size = [&fx, &fy, &ix, &iy]
        .iter()
        .map(|f| f.get_inplace_scratch_len())
        .max()
        .unwrap();
    let mut scratch = vec![Complex32::default(); scratch_size];
    let mut column = vec![Complex32::default(); h];
    let mut transform = |image: &mut [Complex32], x: &dyn Fft<f32>, y: &dyn Fft<f32>| {
        for row in image.chunks_exact_mut(w) {
            x.process_with_scratch(row, &mut scratch);
        }
        for i in 0..w {
            for (j, v) in column.iter_mut().enumerate() {
                *v = image[j * w + i];
            }
            y.process_with_scratch(&mut column, &mut scratch);
            for (j, &v) in column.iter().enumerate() {
                image[j * w + i] = v;
            }
        }
    };
    transform(&mut spectrum, fx.as_ref(), fy.as_ref());
    let scale = 1. / (norm as f32 * (w * h) as f32);
    spectrum.iter_mut().for_each(|v| *v *= scale);
    let mut channel = vec![Complex32::default(); w * h];
    let mut result = vec![[0., 0., 0., 1.]; shape.len()];
    for c in 0..3 {
        channel.fill(Complex32::default());
        for (y, row) in input.chunks_exact(shape.w).enumerate() {
            for (x, p) in row.iter().enumerate() {
                channel[y * w + x].re = p[c];
            }
        }
        transform(&mut channel, fx.as_ref(), fy.as_ref());
        for (v, k) in channel.iter_mut().zip(&spectrum) {
            *v *= *k;
        }
        transform(&mut channel, ix.as_ref(), iy.as_ref());
        for (y, row) in result.chunks_exact_mut(shape.w).enumerate() {
            for (x, p) in row.iter_mut().enumerate() {
                p[c] = channel[y * w + x].re;
            }
        }
    }
    Ok(result)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_render_glare_outputs_keep_bicubic_for_output_crop() {
        let shape = Shape { w: 5, h: 1 };
        let image = [[0., 0., 0., 1.], [0., 0., 0., 1.], [1.; 4], [0., 0., 0., 1.], [0., 0., 0., 1.]];
        let sampling = super::super::pixels::Sampling {
            inverse: [[1., 0., 0.], [0., 1., 0.]], forward: [[1., 0., 0.], [0., 1., 0.]],
            interpolation: 2, extension: [1; 2], gpu_filter: None,
        };
        let mut args = vec![Data::Borrowed(shape, &image).transformed(shape, sampling)];
        args.extend([4., 0., 0., 0., 0., 10., 0., 1., 0., 0.5, 4., 0., 3., 0.9, 0.25]
            .map(|value| Data::Constant([value, 0., 0., 0.])));
        args[9] = Data::Constant([1.; 4]);
        for output in [Output::Image, Output::Highlights] {
            let output = glare(&args, output, false).unwrap().into_frame(Shape { w: 3, h: 1 });
            for (pixel, expected) in output.iter().zip([1. / 6., 2. / 3., 1. / 6.]) {
                assert!((pixel[0] - expected).abs() < 1e-6);
            }
        }
    }

    #[test]
    fn parity_render_glare_modes_match_stock_float_impulse() {
        // Blender 5.3.1 CPU compositor, High quality, default controls.
        // The oracle is RGB from a packed EXR round-trip; test alpha separately.
        let shape = Shape { w: 16, h: 16 };
        let mut image = vec![[0.; 4]; shape.len()];
        let center = 7 * shape.w + 8;
        image[center] = [4., 2., 1., 0.25];
        let values = [
            4., 0., 1., 0.1, 0., 10., 1., 1., 0., 0.5, 4., 0., 3., 0.9, 0.25,
        ];
        let mut args = vec![Data::Borrowed(shape, &image)];
        args.extend(values.map(|v| Data::Constant([v, 0., 0., 0.])));
        args[9] = Data::Constant([1.; 4]);
        let cases = [
            (
                4.,
                [5.037439, 2.518685, 1.259368],
                [0.034051, 0.017025, 0.008513],
            ),
            (
                1.,
                [7.000219, 3.500062, 1.750066],
                [0.000002, 0.000001, 0.000001],
            ),
            (
                2.,
                [4.500151, 2.250045, 1.125045],
                [0.112505, 0.042189, 0.021095],
            ),
            (
                3.,
                [4.019471, 2.009439, 1.004989],
                [0.019316, 0.009392, 0.004932],
            ),
        ];
        for (mode, expected_center, expected_left) in cases {
            args[1] = Data::Constant([mode, 0., 0., 0.]);
            let pixels = glare(&args, Output::Image, false).unwrap().into_frame(shape);
            for (index, expected) in [(center, expected_center), (center - 1, expected_left)] {
                assert_eq!(pixels[index][3], image[index][3]);
                for (actual, target) in pixels[index].into_iter().zip(expected) {
                    assert!(
                        (actual - target).abs() < 3e-4,
                        "mode {mode}, pixel {index}: {actual} != {target}"
                    );
                }
            }
        }

        // The stock GPU shader gives a weight of 1/2 even to black highlights,
        // because their alpha is 1. The CPU path above weights them by RGB.
        args[1] = Data::Constant([4., 0., 0., 0.]);
        let gpu = glare(&args, Output::Image, true).unwrap().into_frame(shape);
        for (index, expected) in [
            (center, [5.058403, 2.529167, 1.264609]),
            (center - 1, [0.053206, 0.026602, 0.013302]),
        ] {
            assert_eq!(gpu[index][3], image[index][3]);
            for (actual, target) in gpu[index].into_iter().zip(expected) {
                assert!((actual - target).abs() < 3e-4, "GPU Bloom, pixel {index}: {actual} != {target}");
            }
        }
    }
}
