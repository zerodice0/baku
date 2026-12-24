use ba_blend::Value as Record;
use ba_protocol::CommandError;

use super::pixels::{Data, Pixel, Sampling, Shape, accum, frame_pixels, lerp, sample, scalar};
use super::{Arg, WHITE, node_error};

#[derive(Clone, Copy)]
pub(super) enum Op {
    Blur,
    Scale(f32),
    Translate,
    Transform,
    Mask(bool),
    Lens,
}

pub(super) fn operation(
    n: Record<'_>,
    output: &str,
    render_percent: f32,
) -> Result<Option<(Op, Vec<Arg>)>, CommandError> {
    let f = Arg::float;
    let m = Arg::menu;
    let c = Arg::color;
    let v = Arg::vector;
    let image = c("Image", WHITE);
    let id = n.string("idname");
    let (op, mut args) = match id {
        "CompositorNodeBlur" => (
            Op::Blur,
            vec![
                image,
                v("Size", 0., 0.),
                m("Type", 5),
                f("Extend Bounds", 0.),
                f("Separable", 1.),
            ],
        ),
        "CompositorNodeScale" => (
            Op::Scale(render_percent),
            vec![
                image,
                f("X", 1.),
                f("Y", 1.),
                m("Type", 0),
                m("Frame Type", 0),
            ],
        ),
        "CompositorNodeTranslate" => (Op::Translate, vec![image, f("X", 0.), f("Y", 0.)]),
        "CompositorNodeTransform" => (
            Op::Transform,
            vec![
                image,
                f("X", 0.),
                f("Y", 0.),
                f("Angle", 0.),
                f("Scale", 1.),
            ],
        ),
        "CompositorNodeBoxMask" | "CompositorNodeEllipseMask" => (
            Op::Mask(id == "CompositorNodeEllipseMask"),
            vec![
                f("Mask", 0.),
                f("Value", 1.),
                v("Position", 0.5, 0.5),
                v("Size", 0.2, 0.1),
                f("Rotation", 0.),
                m("Operation", 0),
            ],
        ),
        "CompositorNodeLensdist" => (
            Op::Lens,
            vec![
                image,
                m("Type", 0),
                f("Distortion", 0.),
                f("Dispersion", 0.),
                f("Jitter", 0.),
                f("Fit", 0.),
            ],
        ),
        _ => return Ok(None),
    };
    if matches!(op, Op::Scale(_) | Op::Translate | Op::Transform) {
        args.extend([
            m("Interpolation", 1),
            m("Extension X", 0),
            m("Extension Y", 0),
        ]);
    }
    if output
        != if matches!(op, Op::Mask(_)) {
            "Mask"
        } else {
            "Image"
        }
    {
        return Err(node_error(n, "unknown spatial output"));
    }
    Ok(Some((op, args)))
}

impl Op {
    pub(super) fn apply<'a>(self, a: &[Data<'a>], frame: Shape) -> Result<Data<'a>, String> {
        match self {
            Self::Blur => blur(a),
            Self::Mask(ellipse) => mask(a, frame, ellipse),
            Self::Lens => lens(a),
            Self::Scale(_) | Self::Translate | Self::Transform => transform(self, a, frame),
        }
    }
}

fn mask(a: &[Data<'_>], frame: Shape, ellipse: bool) -> Result<Data<'static>, String> {
    let shape = a[0].shape().or_else(|| a[1].shape()).unwrap_or(frame);
    let [px, py, ..] = a[2].constant("Position")?;
    let [w, h, ..] = a[3].constant("Size")?;
    let (sin, cos) = a[4].scalar("Rotation")?.sin_cos();
    let op = a[5].scalar("Operation")? as i32;
    if !(0..=3).contains(&op) {
        return Err(format!("unknown mask operation {op}"));
    }
    let aspect = shape.h as f32 / shape.w as f32;
    Ok(Data::owned(
        shape,
        frame_pixels(shape, |x, y| {
            let u = x as f32 / shape.w.saturating_sub(1).max(1) as f32 - px;
            let v =
                ((shape.h - 1 - y) as f32 / shape.h.saturating_sub(1).max(1) as f32 - py) * aspect;
            let (u, v) = (cos * u + sin * v, cos * v - sin * u);
            let inside = if ellipse {
                (2. * u / w).powi(2) + (2. * v / h).powi(2) < 1.
            } else {
                u.abs() < w / 2. && v.abs() < h / 2.
            };
            let base = a[0].pixel(shape, x, y)[0];
            let val = a[1].pixel(shape, x, y)[0];
            scalar(if inside {
                match op {
                    0 => base.max(val),
                    1 => (base - val).clamp(0., 1.),
                    2 => base * val,
                    _ => {
                        if base > 0. {
                            0.
                        } else {
                            val
                        }
                    }
                }
            } else if op == 2 {
                0.
            } else {
                base
            })
        }),
    ))
}

fn transform<'a>(op: Op, a: &[Data<'a>], frame: Shape) -> Result<Data<'a>, String> {
    let Some(input) = a[0].shape() else {
        return Ok(a[0].clone());
    };
    let get = |i: usize, name| a[i].scalar(name);
    let n = a.len();
    let interp = get(n - 3, "Interpolation")? as i32;
    let extension = [
        get(n - 2, "Extension X")? as i32,
        get(n - 1, "Extension Y")? as i32,
    ];
    if !(0..=2).contains(&interp) || extension.iter().any(|e| !(0..=2).contains(e)) {
        return Err("unsupported interpolation or extension option".into());
    }
    let size = [input.w as f32, input.h as f32];
    let mut size_out = input;
    let (mut scale, angle, translation) = match op {
        Op::Translate => ([1.; 2], 0., [get(1, "X")?, get(2, "Y")?]),
        Op::Transform => (
            [get(4, "Scale")?; 2],
            get(3, "Angle")?,
            [get(1, "X")?, get(2, "Y")?],
        ),
        Op::Scale(percent) => {
            let method = get(3, "Type")? as i32;
            let resize = match method {
                0 if a[1].shape().is_some() || a[2].shape().is_some() => {
                    let source = a[0].realized();
                    let (_, p) = source.plane().expect("realized input");
                    return Ok(Data::owned(
                        input,
                        frame_pixels(input, |x, y| {
                            let sx = a[1].pixel(input, x, y)[0];
                            let sy = a[2].pixel(input, x, y)[0];
                            if sx == 0. || sy == 0. {
                                return [0.; 4];
                            }
                            let cx = (size[0] - 1.) * 0.5;
                            let cy = (size[1] - 1.) * 0.5;
                            sample(
                                p,
                                input,
                                cx + (x as f32 - cx) / sx,
                                cy + (y as f32 - cy) / sy,
                                interp,
                                extension,
                            )
                        }),
                    ));
                }
                0 => [get(1, "X")?, get(2, "Y")?],
                1 => [get(1, "X")? / size[0], get(2, "Y")? / size[1]],
                2 => [percent; 2],
                3 => {
                    let sx = frame.w as f32 / size[0];
                    let sy = frame.h as f32 / size[1];
                    match get(4, "Frame Type")? as i32 {
                        0 => [sx, sy],
                        1 => [sx.min(sy); 2],
                        2 => [sx.max(sy); 2],
                        _ => return Err("unknown Frame Type option".into()),
                    }
                }
                _ => return Err("unknown Scale Type option".into()),
            };
            size_out = Shape::new(
                (size[0] * resize[0].abs()).round().max(1.) as u32,
                (size[1] * resize[1].abs()).round().max(1.) as u32,
            )
            .map_err(|e| e.to_string())?;
            (resize, 0., [0.; 2])
        }
        _ => unreachable!(),
    };
    if scale.iter().any(|v| !v.is_finite())
        || !angle.is_finite()
        || translation.iter().any(|v| !v.is_finite())
    {
        return Err("non-finite transform".into());
    }
    scale.iter_mut().for_each(|v| {
        if v.abs() < 0.0001 {
            *v = 0.0001f32.copysign(*v);
        }
    });
    if scale == [1.; 2] && angle == 0. && translation == [0.; 2] {
        return Ok(a[0].clone());
    }
    let (sin, cos) = angle.sin_cos();
    let [tx, ty] = translation;
    let [sx, sy] = scale;
    Ok(a[0].transformed(
        size_out,
        Sampling {
            forward: [[cos * sx, -sin * sy, tx], [sin * sx, cos * sy, ty]],
            inverse: [
                [cos / sx, sin / sx, (-cos * tx - sin * ty) / sx],
                [-sin / sy, cos / sy, (sin * tx - cos * ty) / sy],
            ],
            interpolation: interp,
            extension,
        },
    ))
}

fn blur<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let input = a[0].realized();
    let Some((shape, p)) = input.plane() else {
        return Ok(input);
    };
    let filter = a[2].scalar("Type")? as i32;
    if !(0..=6).contains(&filter) {
        return Err("unsupported Blur Type (recursive Fast Gaussian)".into());
    }
    let extend = a[3].scalar("Extend Bounds")? != 0.;
    let separable = a[4].scalar("Separable")? != 0. || filter == 5;
    let size = a[1].constant("Size").ok();
    let r = if let Some([x, y, ..]) = size {
        [x.max(0.), y.max(0.)]
    } else {
        (0..shape.h).fold([0f32; 2], |r, y| {
            (0..shape.w).fold(r, |r, x| {
                let [a, b, ..] = a[1].pixel(shape, x, y);
                [r[0].max(a), r[1].max(b)]
            })
        })
    };
    if r == [0.; 2] {
        return Ok(a[0].clone());
    }
    if r.iter().any(|&r| !r.is_finite() || r > 2048.) {
        return Err("blur radius exceeds 2048 pixels".into());
    }
    let radius = [r[0].ceil() as i64, r[1].ceil() as i64];
    let pad = if extend { radius } else { [0; 2] };
    let out = Shape::new(
        (shape.w as i64 + 2 * pad[0]) as u32,
        (shape.h as i64 + 2 * pad[1]) as u32,
    )
    .map_err(|e| e.to_string())?;
    let read = |x: i64, y: i64| {
        let (x, y) = (
            x.clamp(0, out.w as i64 - 1) - pad[0],
            y.clamp(0, out.h as i64 - 1) - pad[1],
        );
        if x < 0 || y < 0 || x >= shape.w as i64 || y >= shape.h as i64 {
            if extend {
                return [0.; 4];
            }
        }
        p[(y.clamp(0, shape.h as i64 - 1) as usize) * shape.w
            + x.clamp(0, shape.w as i64 - 1) as usize]
    };
    if size.is_some() && separable {
        let weights = |r: f32| {
            let mut w: Vec<_> = (0..=r.ceil() as i64)
                .map(|i| filter_weight(filter, if r > 0. { i as f32 / r } else { 0. }))
                .collect();
            let inv = (w[0] + 2. * w[1..].iter().sum::<f32>()).recip();
            w.iter_mut().for_each(|v| *v *= inv);
            w
        };
        let wx = weights(r[0]);
        let wy = weights(r[1]);
        let xpass = |x: usize, y: usize| blur_axis(&wx, |i| read(x as i64 + i, y as i64 + pad[1]));
        if r[1] == 0. {
            return Ok(Data::owned(out, frame_pixels(out, xpass)));
        }
        let mid = frame_pixels(
            Shape {
                w: out.w,
                h: shape.h,
            },
            xpass,
        );
        return Ok(Data::owned(
            out,
            frame_pixels(out, |x, y| {
                blur_axis(&wy, |i| {
                    let yy = (y as i64 + i).clamp(0, out.h as i64 - 1) - pad[1];
                    if yy < 0 || yy >= shape.h as i64 {
                        [0.; 4]
                    } else {
                        mid[yy as usize * out.w + x]
                    }
                })
            }),
        ));
    }
    let (rw, rh) = (radius[0] as usize + 1, radius[1] as usize + 1);
    let weight_grid: Vec<_> = (0..rh)
        .flat_map(|y| {
            (0..rw).map(move |x| {
                let u = if r[0] > 0. { x as f32 / r[0] } else { 0. };
                let v = if r[1] > 0. { y as f32 / r[1] } else { 0. };
                filter_weight(filter, u.hypot(v))
            })
        })
        .collect();
    let weight = |x: f32, y: f32| {
        let x = x.clamp(0., (rw - 1) as f32);
        let y = y.clamp(0., (rh - 1) as f32);
        let ix = x as usize;
        let iy = y as usize;
        let at = |i, j| weight_grid[j * rw + i];
        lerp(
            lerp(at(ix, iy), at((ix + 1).min(rw - 1), iy), x - ix as f32),
            lerp(
                at(ix, (iy + 1).min(rh - 1)),
                at((ix + 1).min(rw - 1), (iy + 1).min(rh - 1)),
                x - ix as f32,
            ),
            y - iy as f32,
        )
    };
    Ok(Data::owned(
        out,
        frame_pixels(out, |x, y| {
            let [sx, sy] = if size.is_some() {
                r
            } else {
                let [u, v, ..] = a[1].pixel(
                    shape,
                    (x as i64 - pad[0]).clamp(0, shape.w as i64 - 1) as usize,
                    (y as i64 - pad[1]).clamp(0, shape.h as i64 - 1) as usize,
                );
                [u.max(0.), v.max(0.)]
            };
            let (ax, ay) = (sx.ceil() as i64, sy.ceil() as i64);
            let mut p = [0.; 4];
            let mut sum = 0.;
            for j in -ay..=ay {
                for i in -ax..=ax {
                    let (u, v) = (i.unsigned_abs() as f32, j.unsigned_abs() as f32);
                    let w = if size.is_some() || (u == 0. && v == 0.) {
                        weight(u, v)
                    } else {
                        weight(
                            (u + 0.5) / (sx + 1.) * rw as f32 - 0.5,
                            (v + 0.5) / (sy + 1.) * rh as f32 - 0.5,
                        )
                    };
                    accum(&mut p, read(x as i64 + i, y as i64 + j), w);
                    sum += w;
                }
            }
            if sum == 0. { p } else { p.map(|v| v / sum) }
        }),
    ))
}

fn blur_axis(weights: &[f32], sample: impl Fn(i64) -> Pixel) -> Pixel {
    let mut sum = [0.; 4];
    accum(&mut sum, sample(0), weights[0]);
    for (i, &weight) in weights.iter().enumerate().skip(1) {
        accum(&mut sum, sample(i as i64), weight);
        accum(&mut sum, sample(-(i as i64)), weight);
    }
    sum
}

fn filter_weight(filter: i32, r: f32) -> f32 {
    let x = r * 1.6;
    match filter {
        0 => {
            if r <= 1. {
                1.
            } else {
                0.
            }
        }
        1 => (1. - r).max(0.),
        2 if x < 0.5 => 0.75 - x * x,
        2 if x < 1.5 => 0.5 * (x - 1.5).powi(2),
        3 if x < 1. => 0.5 * x.powi(3) - x * x + 2. / 3.,
        3 if x < 2. => (2. - x).powi(3) / 6.,
        4 if x < 1. => 1.5 * x.powi(3) - 2.5 * x * x + 1.,
        4 if x < 2. => -0.5 * x.powi(3) + 2.5 * x * x - 4. * x + 2.,
        5 => (-4.5 * r * r).exp(),
        6 if x < 1. => (21. * x.powi(3) - 36. * x * x + 16.) / 18.,
        6 if x < 2. => (-7. * x.powi(3) + 36. * x * x - 60. * x + 32.) / 18.,
        _ => 0.,
    }
}

pub(super) fn gaussian(shape: Shape, p: &[Pixel], radius: f32) -> Vec<Pixel> {
    let a = [
        Data::Borrowed(shape, p),
        Data::Constant([radius, radius, 0., 0.]),
        Data::Constant(scalar(5.)),
        Data::Constant(scalar(0.)),
        Data::Constant(scalar(1.)),
    ];
    blur(&a)
        .expect("bounded glare prefilter radius")
        .into_frame(shape)
}

fn lens<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let input = a[0].realized();
    let Some((shape, p)) = input.plane() else {
        return Ok(input);
    };
    let mode = a[1].scalar("Type")? as i32;
    let d = a[2].scalar("Distortion")?.clamp(-0.999, 1.);
    let dispersion = a[3].scalar("Dispersion")?.clamp(0., 1.);
    if mode == 1 {
        if dispersion == 0. {
            return Ok(a[0].clone());
        }
        let shift = dispersion * 5.;
        return Ok(Data::owned(
            shape,
            frame_pixels(shape, |x, y| {
                let r = sample(p, shape, x as f32 + shift, y as f32, 1, [0; 2]);
                let b = sample(p, shape, x as f32 - shift, y as f32, 1, [0; 2]);
                let g = p[y * shape.w + x];
                [r[0], g[1], b[2], (r[3] + g[3] + b[3]) / 3.]
            }),
        ));
    }
    if mode != 0 {
        return Err("unknown lens distortion type".into());
    }
    if a[4].scalar("Jitter")? != 0. {
        return Err("radial Lens Distortion jitter is unsupported".into());
    }
    if d == 0. && dispersion == 0. {
        return Ok(a[0].clone());
    }
    let dr = [
        (d + dispersion / 4.).clamp(-0.999, 1.),
        d,
        (d - dispersion / 4.).clamp(-0.999, 1.),
    ];
    let scale = 1.
        / (1.
            + dr[0]
                * if a[5].scalar("Fit")? != 0. && dr[0] > 0. {
                    2.
                } else {
                    1.
                });
    Ok(Data::owned(
        shape,
        frame_pixels(shape, |x, y| {
            let px = shape.w as f32;
            let py = shape.h as f32;
            let (u, v) = (
                scale * (2. * (x as f32 + 0.5) / px - 1.),
                scale * (2. * (y as f32 + 0.5) / py - 1.),
            );
            let r = 4. * (u * u + v * v);
            if dr[0] * r > 1. {
                return [0.; 4];
            }
            let coordinate = |d: f32| {
                let f = 1. / (1. + (1f32 - d * r).max(0.).sqrt());
                [(0.5 + u * f) * px - 0.5, (0.5 + v * f) * py - 0.5]
            };
            let mut p_out = [0.; 4];
            let mut count = [0.; 4];
            for c in 0..2 {
                let a = coordinate(dr[c]);
                let b = coordinate(dr[c + 1]);
                let n = ((a[0] - b[0]).hypot(a[1] - b[1]) + 1.) as usize;
                for i in 0..n {
                    let t = (i as f32 + 0.5) / n as f32;
                    let [xx, yy] = coordinate(lerp(dr[c], dr[c + 1], t));
                    let color = sample(p, shape, xx, yy, 1, [0; 2]);
                    p_out[c] += color[c] * (1. - t);
                    p_out[c + 1] += color[c + 1] * t;
                    p_out[3] += color[3];
                }
                count[c] += n as f32 * 0.5;
                count[c + 1] += n as f32 * 0.5;
                count[3] += n as f32;
            }
            std::array::from_fn(|i| p_out[i] / count[i])
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_render_translates_without_clipping_intermediate_image() {
        let shape = Shape { w: 2, h: 1 };
        let image = [[0.25, 0.5, 1., 1.], [0.; 4]];
        let args = |data, x| {
            [
                data,
                Data::Constant(scalar(x)),
                Data::Constant(scalar(0.)),
                Data::Constant(scalar(1.)),
                Data::Constant(scalar(0.)),
                Data::Constant(scalar(0.)),
            ]
        };
        let a = transform(
            Op::Translate,
            &args(Data::Borrowed(shape, &image), 20.),
            shape,
        )
        .unwrap();
        let b = transform(Op::Translate, &args(a, -20.), shape).unwrap();
        assert_eq!(b.into_frame(shape), image);
    }

    #[test]
    fn parity_render_gaussian_matches_stock_float_impulse() {
        let shape = Shape { w: 5, h: 1 };
        let image = [[0.; 4], [0.; 4], [4., 2., 1., 0.25], [0.; 4], [0.; 4]];
        let args = [
            Data::Borrowed(shape, &image),
            Data::Constant([1., 0., 0., 0.]),
            Data::Constant(scalar(5.)),
            Data::Constant(scalar(0.)),
            Data::Constant(scalar(1.)),
        ];
        let pixels = blur(&args).unwrap().into_frame(shape);
        let stock = [
            [0.043470167, 0.021735083, 0.010867542, 0.0027168854],
            [3.9130597, 1.9565299, 0.9782649, 0.24456623],
        ];
        for (actual, expected) in pixels[1..=2].iter().zip(stock) {
            for (a, b) in actual.iter().copied().zip(expected) {
                assert!((a - b).abs() < 1e-6);
            }
        }
        assert_eq!(pixels[1], pixels[3]);
    }

    #[test]
    fn parity_render_box_blur_extends_boundary_pixels() {
        let s = Shape { w: 4, h: 1 };
        let p = [[1.; 4], [1.; 4], [0.; 4], [0.; 4]];
        let a = [
            Data::Borrowed(s, &p),
            Data::Constant([1., 0., 0., 0.]),
            Data::Constant([0.; 4]),
            Data::Constant([0.; 4]),
            Data::Constant([1.; 4]),
        ];
        let image = blur(&a).unwrap().into_frame(s);
        for (pixel, reference) in image.into_iter().zip([1., 2. / 3., 1. / 3., 0.]) {
            for c in pixel {
                assert!((c - reference).abs() < 1e-6);
            }
        }
    }
}
