use glam::{DMat3, DVec2};

use super::super::pixels::{Data, Pixel, Shape, frame_pixels, raster, sample, scalar, write_raster};
use super::super::{smaa, tracking};

pub(in super::super) fn convolve<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let color = a[1].constant("Kernel Data Type").unwrap_or([0.; 4])[0] == 1.;
    let kernel = &a[if color { 3 } else { 2 }];
    let normalize = a[4].constant("Normalize Kernel").unwrap_or([0.; 4])[0] != 0.;
    Ok(correlate(&a[0], kernel, color, normalize))
}

pub(in super::super) fn correlate<'a>(image: &Data<'a>, kernel: &Data<'a>, color: bool, normalize: bool) -> Data<'a> {
    if image.shape().is_none() || kernel.shape().is_none() {
        return image.clone();
    }
    let image = image.realized();
    let kernel = kernel.realized();
    let (size, image) = image.plane().expect("realized image");
    let (ks, kernel) = kernel.plane().expect("realized kernel");
    let c = |i| if color { i } else { 0 };
    let mut scale = [1.; 4];
    if normalize {
        let mut sum = [0f64; 4];
        for value in kernel {
            for i in 0..if color { 4 } else { 1 } {
                sum[i] += f64::from(value[i]);
            }
        }
        scale = std::array::from_fn(|i| {
            let sum = sum[c(i)] as f32;
            if sum == 0. { 1. } else { 1. / sum }
        });
    }
    let (kx, ky) = (ks.w / 2, (ks.h - 1) / 2);
    Data::owned(size, frame_pixels(size, |x, y| {
        let mut out = [0.; 4];
        for v in ky.saturating_sub(y)..ks.h.min(size.h + ky - y) {
            let source_row = (y + v - ky) * size.w;
            for u in kx.saturating_sub(x)..ks.w.min(size.w + kx - x) {
                let value = image[source_row + x + u - kx];
                let weight = kernel[v * ks.w + u];
                for i in 0..4 { out[i] += value[i] * weight[c(i)]; }
            }
        }
        std::array::from_fn(|i| out[i] * scale[i])
    }))
}

pub(super) fn mask_to_sdf<'a>(input: &Data<'a>, nearest: bool) -> Data<'a> {
    let input = input.realized();
    let Some((size, pixels)) = input.plane() else { return Data::Constant([0.; 4]); };
    let inside = |x: usize, y: usize| pixels[y * size.w + x][0] != 0.;
    let seeds = jump_flood(size, |x, y| inside(x, y) && neighbors(|i, j| {
        !inside(extended(x, i, size.w), extended(y, j, size.h))
    }));
    Data::owned(size, frame_pixels(size, |x, y| {
        let seed = seeds[y * size.w + x];
        if nearest { return [seed[0] as f32, seed[1] as f32, 0., 0.]; }
        let d = distance(size, x, y, seed);
        scalar(if inside(x, y) { -d } else { d })
    }))
}

fn extended(p: usize, offset: isize, limit: usize) -> usize {
    p.saturating_add_signed(offset).min(limit - 1)
}

fn neighbors(mut test: impl FnMut(isize, isize) -> bool) -> bool {
    for j in [-1, 0, 1] {
        for i in [-1, 0, 1] {
            if (i != 0 || j != 0) && test(i, j) { return true; }
        }
    }
    false
}

fn distance(size: Shape, x: usize, y: usize, [u, v]: [i32; 2]) -> f32 {
    ((u as f32 - x as f32).powi(2) + (v as f32 - (size.h - 1 - y) as f32).powi(2)).sqrt()
}

fn jump_flood(size: Shape, edge: impl Fn(usize, usize) -> bool + Sync) -> Vec<[i32; 2]> {
    const NONE: [i32; 2] = [-1; 2];
    let mut seeds = raster(size, |x, y| {
        if edge(x, y) { [x as i32, (size.h - 1 - y) as i32] } else { NONE }
    });
    if seeds.iter().all(|&p| p == NONE) { return seeds; }
    let mut work = vec![NONE; size.len()];
    let mut pass = |step: usize| {
        write_raster(size, &mut work, |x, y| {
            let pos = [x as f32, (size.h - 1 - y) as f32];
            let mut best = NONE;
            let mut best_distance = f32::MAX;
            // Blender visits neighbors in bottom-up order, keeping the first seed on ties.
            for j in [-1, 0, 1] {
                let Some(v) = y.checked_add_signed(-j * step as isize).filter(|&i| i < size.h) else { continue; };
                for i in [-1, 0, 1] {
                    let Some(u) = x.checked_add_signed(i * step as isize).filter(|&i| i < size.w) else { continue; };
                    let candidate = seeds[v * size.w + u];
                    if candidate == NONE { continue; }
                    let distance = (candidate[0] as f32 - pos[0]).powi(2) + (candidate[1] as f32 - pos[1]).powi(2);
                    if distance < best_distance { (best_distance, best) = (distance, candidate); }
                }
            }
            best
        });
        std::mem::swap(&mut seeds, &mut work);
    };
    pass(1);
    let mut step = size.w.max(size.h).next_power_of_two() / 2;
    while step != 0 {
        pass(step);
        step /= 2;
    }
    seeds
}

pub(super) fn double_edge<'a>(a: &[Data<'a>]) -> Data<'a> {
    let outer = &a[0];
    let inner = &a[1];
    let Some(size) = outer.shape().filter(|_| inner.shape().is_some()) else { return Data::Constant([0.; 4]); };
    let image_edges = a[2].constant("Image Edges").unwrap_or([0.; 4])[0] != 0.;
    let only_inside = a[3].constant("Only Inside Outer").unwrap_or([0.; 4])[0] != 0.;
    let o = |x, y| outer.pixel(size, x, y)[0];
    let i = |x, y| inner.pixel(size, x, y)[0];
    let wet = jump_flood(size, |x, y| {
        i(x, y) > 0. && (!only_inside || o(x, y) > 0.)
            && neighbors(|u, v| i(extended(x, u, size.w), extended(y, v, size.h)) == 0.)
    });
    let dry = jump_flood(size, |x, y| {
        o(x, y) > 0. && i(x, y) <= 0. && neighbors(|u, v| {
            let in_bounds = x.checked_add_signed(u).filter(|&u| u < size.w)
                .zip(y.checked_add_signed(v).filter(|&v| v < size.h));
            in_bounds.map_or(image_edges, |(u, v)| o(u, v) == 0.)
        })
    });
    Data::owned(size, frame_pixels(size, |x, y| {
        if i(x, y) != 0. { return scalar(1.); }
        if o(x, y) == 0. { return scalar(0.); }
        let k = y * size.w + x;
        let inside = distance(size, x, y, wet[k]);
        let outside = distance(size, x, y, dry[k]);
        scalar(outside / (outside + inside))
    }))
}

pub(super) fn inpaint<'a>(a: &[Data<'a>], gpu: bool) -> Data<'a> {
    let max = a[1].constant("Size").unwrap_or([0.; 4])[0].max(0.) as i32;
    if max == 0 { return a[0].clone(); }
    let image = a[0].realized();
    let Some((size, src)) = image.plane() else { return image; };
    const OPAQUE: f32 = 1. - 1e-3;
    let at = |x: usize, y: usize| src[y * size.w + x];
    if src.iter().all(|p| p[3] >= OPAQUE) { return image; }
    let boundary = jump_flood(size, |x, y| {
        // The GPU shader's all(notEqual(offset, 0)) keeps only diagonals.
        at(x, y)[3] >= OPAQUE && neighbors(|i, j| (!gpu || i != 0 && j != 0)
            && at(extended(x, i, size.w), extended(y, j, size.h))[3] < OPAQUE)
    });
    let filled = raster(size, |x, y| {
        let p = at(x, y);
        if p[3] >= OPAQUE { return (p, 0., 0); }
        let seed = boundary[y * size.w + x];
        let d = distance(size, x, y, seed);
        let s = at(seed[0].clamp(0, size.w as i32 - 1) as usize,
            (size.h as i32 - 1 - seed[1]).clamp(0, size.h as i32 - 1) as usize);
        let q = std::array::from_fn(|i| s[i] * (1. - p[3]) + p[i] * p[3]);
        let r = if d <= 2. * max as f32 {
            let d = d.min(max as f32);
            // GPU lowering multiplies by the rounded reciprocal before truncating.
            (if gpu { d * std::f32::consts::FRAC_1_SQRT_2 } else { d / std::f32::consts::SQRT_2 }) as usize
        } else { 0 };
        (q, d, r)
    });
    drop(boundary);
    let weights: [f32; 129] = std::array::from_fn(|i| (-4.5 * (i as f32 / 128.).powi(2)).exp());
    let pass = |x: usize, y: usize, vertical, get: &dyn Fn(usize, usize) -> Pixel| {
        let radius = filled[y * size.w + x].2;
        let mut color = get(x, y);
        let mut total = 1.;
        for k in 1..=radius {
            let j = ((k as f32 + 0.5) * (129. / (radius as f32 + 1.)) - 0.5).clamp(0., 128.);
            let base = j as usize;
            let t = j - base as f32;
            let w = weights[base] * (1. - t) + weights[(base + 1).min(128)] * t;
            let sample = |offset| if vertical { get(x, extended(y, offset, size.h)) }
                else { get(extended(x, offset, size.w), y) };
            let p = sample(k as isize);
            let q = sample(-(k as isize));
            for channel in 0..4 { color[channel] += p[channel] * w; color[channel] += q[channel] * w; }
            total += 2. * w;
        }
        color.map(|v| v / total)
    };
    let row = frame_pixels(size, |x, y| pass(x, y, false, &|x, y| filled[y * size.w + x].0));
    Data::owned(size, frame_pixels(size, |x, y| {
        let p = at(x, y);
        if p[3] >= OPAQUE || filled[y * size.w + x].1 > max as f32 { return p; }
        let q = pass(x, y, true, &|x, y| row[y * size.w + x]);
        std::array::from_fn(|i| if i == 3 { 1. } else { q[i] * (1. - p[3]) + p[i] * p[3] })
    }))
}

pub(super) fn corner_pin<'a>(a: &[Data<'a>], mask: bool) -> Result<Data<'a>, String> {
    let Some(size) = a[0].shape() else { return Ok(identity(&a[0], mask)); };
    let point = |i: usize| {
        let [x, y, ..] = a[i].constant("Corner").unwrap_or([0.; 4]);
        DVec2::new(x.into(), y.into())
    };
    let quad = [point(3), point(4), point(2), point(1)];
    let cross: [f64; 4] = std::array::from_fn(|i| {
        (quad[(i + 1) % 4] - quad[i]).perp_dot(quad[(i + 2) % 4] - quad[(i + 1) % 4])
    });
    let unit = [[0., 0.], [1., 0.], [1., 1.], [0., 1.]];
    let quad = quad.map(|v| v.to_array());
    if quad == unit || !(cross.iter().all(|&v| v > 0.) || cross.iter().all(|&v| v < 0.)) {
        return Ok(identity(&a[0], mask));
    }
    let Some(h) = ba_track::homography(&quad, &unit) else { return Ok(identity(&a[0], mask)); };
    let transform = DMat3::from_cols_array_2d(&h).transpose();
    let interpolation = a[5].constant("Interpolation").unwrap_or([0.; 4])[0] as i32;
    let extension = |i: usize| a[i].constant("Extension").unwrap_or([0.; 4])[0] as i32;
    let extension = if interpolation == 3 { [0, 0] } else { [extension(6), extension(7)] };
    let dim = DVec2::new(size.w as f64, size.h as f64);
    let project = |x: usize, y: usize| {
        let uv = DVec2::new(x as f64 + 0.5, size.h as f64 - y as f64 - 0.5) / dim;
        transform * uv.extend(1.)
    };
    let coverage = if mask || extension.contains(&0) {
        let pixels = frame_pixels(size, |x, y| {
            let p = project(x, y);
            let uv = p.truncate() / p.z;
            scalar(f32::from(p.z != 0. && (extension[0] != 0 || (0. ..=1.).contains(&uv.x))
                && (extension[1] != 0 || (0. ..=1.).contains(&uv.y))))
        });
        Some(smaa::apply(Data::owned(size, pixels), [1., 0., 0.], 0.1, 2., 0.25))
    } else {
        None
    };
    if mask { return Ok(coverage.expect("mask requested")); }
    let image = a[0].realized();
    let (_, pixels) = image.plane().expect("realized image");
    Ok(Data::owned(size, frame_pixels(size, |x, y| {
        let p = project(x, y);
        if p.z == 0. { return [0.; 4]; }
        let uv = p.truncate() / p.z;
        let color = if interpolation == 3 {
            let der = |axis: glam::DVec3, size| (axis.truncate() - uv * axis.z) / (size * p.z);
            tracking::sample_projective(pixels, size, uv, der(transform.x_axis, dim.x), der(transform.y_axis, dim.y))
        } else {
            let p = DVec2::new(uv.x, 1. - uv.y) * dim - 0.5;
            sample(pixels, size, p.x as f32, p.y as f32, interpolation, extension)
        };
        let alpha = coverage.as_ref().map_or(1., |m| m.pixel(size, x, y)[0]);
        color.map(|v| v * alpha)
    })))
}

fn identity<'a>(image: &Data<'a>, mask: bool) -> Data<'a> {
    if mask { Data::Constant(scalar(1.)) } else { image.clone() }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn mask_distance_is_negative_inside_and_reports_bottom_up_seed() {
        let size = Shape { w: 5, h: 6 };
        let input = Data::owned(size, frame_pixels(size, |x, y| {
            scalar(f32::from((1..=3).contains(&x) && (2..=4).contains(&y)))
        }));
        let sdf = mask_to_sdf(&input, false);
        assert_eq!(sdf.pixel(size, 2, 3)[0], -1.);
        assert_eq!(sdf.pixel(size, 1, 0)[0], 2.);
        let nearest = mask_to_sdf(&input, true);
        assert_eq!(nearest.pixel(size, 1, 0), [1., 3., 0., 0.]);
    }
}
