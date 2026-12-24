use super::super::compositor::Curve;
use super::{Pixel, Raster, Record, Space};

pub(super) fn byte(v: f32) -> u8 {
    (v.clamp(0., 1.) * 255.).round() as u8
}
pub(super) fn decode(v: f32) -> f32 {
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}
pub(super) fn encode(v: f32) -> f32 {
    if v <= 0.0031308 {
        v * 12.92
    } else {
        1.055 * v.powf(1. / 2.4) - 0.055
    }
}
pub(super) fn straight(p: Pixel) -> ([f32; 3], f32) {
    let [r, g, b, a] = p;
    if a > 0. {
        ([r / a, g / a, b / a], a)
    } else {
        ([r, g, b], 0.)
    }
}
fn lerp(a: f32, b: f32, f: f32) -> f32 {
    a + (b - a) * f
}
fn hsv(rgb: [f32; 3]) -> [f32; 3] {
    let [r, g, b] = rgb;
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let h = if d == 0. {
        0.
    } else if max == r {
        ((g - b) / d).rem_euclid(6.)
    } else if max == g {
        (b - r) / d + 2.
    } else {
        (r - g) / d + 4.
    };
    [h / 6., if max == 0. { 0. } else { d / max }, max]
}
fn rgb([h, s, v]: [f32; 3]) -> [f32; 3] {
    let h = h.rem_euclid(1.) * 6.;
    let f = h - h.floor();
    let p = v * (1. - s);
    let q = v * (1. - s * f);
    let t = v * (1. - s * (1. - f));
    match h as usize {
        0 => [v, t, p],
        1 => [q, v, p],
        2 => [p, v, t],
        3 => [p, q, v],
        4 => [t, p, v],
        _ => [v, p, q],
    }
}
fn dodge(a: f32, b: f32) -> f32 {
    if b >= 1. { 1. } else { (a / (1. - b)).min(1.) }
}
fn burn(a: f32, b: f32) -> f32 {
    if b <= 0. {
        0.
    } else {
        (1. - (1. - a) / b).max(0.)
    }
}
fn overlay(a: f32, b: f32) -> f32 {
    if a < 0.5 {
        2. * a * b
    } else {
        1. - 2. * (1. - a) * (1. - b)
    }
}

pub(super) fn blend(a: Raster, b: Raster, mode: i64, factor: f32) -> Raster {
    if matches!(mode, 8 | 13) && factor == 0. {
        return a;
    }
    if matches!(mode, 8 | 13) && factor == 1. {
        return b;
    }
    let mut a = a;
    a.float |= b.float;
    let float = a.float;
    for (a, b) in a.pixels_mut().iter_mut().zip(b.pixels.iter().copied()) {
        *a = mix(*a, b, mode, factor, float);
    }
    a
}
pub(super) fn over(background: Pixel, foreground: Pixel, f: f32) -> Pixel {
    let t = 1. - foreground[3] * f;
    std::array::from_fn(|i| background[i] * t + foreground[i] * f)
}
fn mix(a: Pixel, b: Pixel, mode: i64, fac: f32, float: bool) -> Pixel {
    if mode == 8 {
        if float {
            return std::array::from_fn(|i| lerp(a[i], b[i], fac));
        }
        // The byte CROSS kernel floors its 8.8 fixed-point factor and result.
        let (a, aa) = straight(a);
        let (b, ba) = straight(b);
        let f = (fac * 256.) as u32;
        let m = |a: f32, b: f32| {
            ((u32::from(byte(a)) * (256 - f) + u32::from(byte(b)) * f) >> 8) as f32 / 255.
        };
        let alpha = m(aa, ba);
        return [
            m(a[0], b[0]) * alpha,
            m(a[1], b[1]) * alpha,
            m(a[2], b[2]) * alpha,
            alpha,
        ];
    }
    if mode == 13 {
        return std::array::from_fn(|i| {
            let g = |v: f32| v.abs().sqrt().copysign(v);
            let v = lerp(g(a[i]), g(b[i]), fac);
            (v * v).copysign(v)
        });
    }
    if matches!(mode, 11 | 15) {
        return over(a, b, fac);
    }
    if mode == 12 {
        return over(std::array::from_fn(|i| b[i] * fac), a, 1.);
    }
    if mode == 0 {
        return b;
    }
    let (bg, aa) = straight(a);
    let (fg, ba) = straight(b);
    let f = fac * ba;
    let mut output = a;
    if (55..=58).contains(&mode) {
        let [ah, as_, av] = hsv(bg);
        let [bh, bs, bv] = hsv(fg);
        let c = rgb(match mode {
            55 if bs > 0. => [bh, as_, av],
            56 if as_ > 0. => [ah, bs, av],
            57 => [ah, as_, bv],
            58 if bs > 0. => [bh, bs, av],
            _ => [ah, as_, av],
        });
        for i in 0..3 {
            output[i] = lerp(bg[i], c[i], f) * aa;
        }
    } else {
        for i in 0..3 {
            let a = bg[i];
            let b = fg[i];
            let c = match mode {
                9 => a + b,
                10 => a - b,
                14 => a * b,
                43 => 1. - (1. - a) * (1. - b),
                44 => a.max(b),
                45 => dodge(a, b),
                46 => a.min(b),
                47 => burn(a, b),
                48 => (a + b - 1.).max(0.),
                49 => overlay(a, b),
                50 => overlay(b, a),
                51 => (1. - b) * a * a + b * (1. - (1. - a) * (1. - a)),
                52 => {
                    if b < 0.5 {
                        a.min(2. * b)
                    } else {
                        a.max(2. * (b - 0.5))
                    }
                }
                53 => (a + 2. * b - 1.).clamp(0., 1.),
                54 => {
                    if b < 0.5 {
                        burn(a, 2. * b)
                    } else {
                        dodge(a, 2. * b - 1.)
                    }
                }
                59 => (a - b).abs(),
                60 => a + b - 2. * a * b,
                _ => b,
            };
            let p = lerp(a, c, f);
            output[i] = (if float { p } else { p.clamp(0., 1.) }) * aa;
        }
    }
    output
}
pub(super) fn wipe(mut a: Raster, b: Raster, f: f32, data: Option<Record<'_>>) -> Raster {
    if f <= 0. {
        return a;
    }
    if f >= 1. {
        return b;
    }
    a.float |= b.float;
    let [w, h] = [a.w, a.h];
    let [width, height] = [w as f32, h as f32];
    let kind = data.map_or(0, |d| d.int("wipetype"));
    let forward = data.is_some_and(|d| d.int("forward") != 0);
    let theta = data.map_or(0., |d| d.float("angle"));
    let edge = data.map_or(0., |d| d.float("edgeWidth"));
    let (sin, cos) = theta.sin_cos();
    let pos = if forward { f } else { 1. - f };
    let sign = if theta < 0. { -1. } else { 1. };
    let edge_width = edge * (width + height) * 0.5;
    let width_band = match kind {
        0 => edge_width.min(f * height).min((1. - f) * height),
        1 => (edge_width * 0.5).min(f * height).min((1. - f) * height),
        2 => edge_width * 0.5,
        _ => edge_width,
    };
    let band = |d| {
        if width_band == 0. {
            f32::from(d >= 0.)
        } else {
            d / width_band + 0.5
        }
    };
    let iris = (width * 0.5).hypot(height * 0.5) * (1. - pos);
    let angle = std::f32::consts::TAU * (1. - pos);
    let angular_width = std::f32::consts::PI * edge;
    let low = (angle - angular_width * pos).max(0.);
    let high = (angle + angular_width * (1. - pos)).min(std::f32::consts::TAU);
    let float = a.float;
    for (j, (a, b)) in a.pixels_mut().iter_mut().zip(b.pixels.iter()).enumerate() {
        let x = (j % w) as f32;
        let y = (h - 1 - j / w) as f32;
        let dx = x - width * 0.5;
        let dy = y - height * 0.5;
        let d = match kind {
            1 => band(
                (width * sign * sin + height * cos) * (1. - pos) * 0.5
                    - (dx * sin + dy * cos).abs(),
            ),
            2 => band(iris - dx.hypot(dy)),
            3 if dx * dx + dy * dy < 1e-3 => 0.,
            3 => {
                let angle = dy.atan2(dx).rem_euclid(std::f32::consts::TAU);
                if angle < low {
                    1.
                } else if angle > high || high == low {
                    0.
                } else {
                    (high - angle) / (high - low)
                }
            }
            _ => band((dx - (pos - 0.5) * width * sign) * sin + (y - pos * height) * cos),
        };
        let d = (if forward { d } else { 1. - d }).clamp(0., 1.);
        *a = std::array::from_fn(|i| lerp(b[i], a[i], d));
        if !float {
            *a = quantize(*a);
        }
    }
    a
}
fn quantize(p: Pixel) -> Pixel {
    let (c, a) = straight(p);
    let a = f32::from(byte(a)) / 255.;
    let [r, g, b] = c.map(|x| f32::from(byte(x)) / 255. * if a > 0. { a } else { 1. });
    [r, g, b, a]
}

fn convolve(
    img: &Raster,
    kernel: &[f32],
    radius: i32,
    axis: usize,
    normalize: bool,
    bytes: bool,
) -> Raster {
    let mut out = Raster::filled(img.w, img.h, [0.; 4]);
    out.float = img.float;
    for (idx, p) in out.pixels_mut().iter_mut().enumerate() {
        let x = (idx % img.w) as i32;
        let y = (idx / img.w) as i32;
        let mut sum = 0.;
        for (i, &k) in kernel.iter().enumerate() {
            let d = i as i32 - radius;
            let u = x + if axis == 0 { d } else { 0 };
            let v = y + if axis == 1 { d } else { 0 };
            if u < 0 || v < 0 || u >= img.w as i32 || v >= img.h as i32 {
                continue;
            }
            let c = img.get(u, v);
            for (v, s) in p.iter_mut().zip(c) {
                *v += s * k;
            }
            sum += k;
        }
        if normalize && sum != 0. {
            for c in &mut *p {
                *c /= sum;
            }
        }
        if bytes {
            *p = p.map(|c| f32::from(byte(c)) / 255.);
        }
    }
    out
}

pub(super) fn blur(mut img: Raster, sx: f32, sy: f32) -> Raster {
    let bytes = !img.float;
    if sx < 0.5 && sy < 0.5 {
        return img;
    }
    if bytes {
        img = img.map(|p| {
            let ([r, g, b], a) = straight(*p);
            *p = [r, g, b, a];
        });
    }
    for (axis, radius) in [sx, sy].into_iter().enumerate() {
        let half = radius.round().clamp(0., 128.) as i32;
        if half == 0 {
            continue;
        }
        let sigma = radius / 3.;
        let kernel = (-half..=half)
            .map(|i| (-0.5 * (i as f32 / sigma).powi(2)).exp())
            .collect::<Vec<_>>();
        img = convolve(&img, &kernel, half, axis, true, bytes);
    }
    if bytes {
        img = img.map(|p| {
            if p[3] != 0. {
                for i in 0..3 {
                    p[i] *= p[3];
                }
            }
        });
    }
    img
}

pub(super) fn glow(img: Raster, d: Record<'_>, factor: f32, render_scale: f32) -> Raster {
    let threshold = d.float("fMini") * 3.;
    let boost = d.float("fBoost") * factor;
    let clamp = d.float("fClamp");
    let radius = d.float("dDist") * render_scale;
    let half = (((d.int("dQuality") + 1) as f32) * radius).clamp(0., 256.) as i32;
    let mut output = img.clone().map(|p| {
        let intensity = (p[0] + p[1] + p[2] - threshold).max(0.) * boost;
        *p = p.map(|x| (x * intensity).min(clamp));
    });
    if half != 0 {
        let scale = -1. / (std::f32::consts::TAU * radius * radius);
        let mut kernel = (-half..half)
            .map(|i| ((i.max(1 - half) as f32).powi(2) * scale).exp())
            .collect::<Vec<_>>();
        let norm = kernel.iter().sum::<f32>().recip();
        for k in &mut kernel {
            *k *= norm;
        }
        output = convolve(&output, &kernel, half, 0, false, false);
        output = convolve(&output, &kernel, half, 1, false, false);
        if d.int("bNoComp") == 0 {
            for (p, input) in output.pixels_mut().iter_mut().zip(img.pixels.iter()) {
                for i in 0..4 {
                    p[i] = (p[i] + input[i]).min(1.);
                }
            }
        }
    }
    if output.float {
        output
    } else {
        output.map(|p| *p = quantize(*p))
    }
}

pub(super) fn cubic(x: f32, mitchell: bool) -> f32 {
    let x = x.abs();
    let b = if mitchell { 1. / 3. } else { 1. };
    let c = if mitchell { 1. / 3. } else { 0. };
    if x < 1. {
        ((12. - 9. * b - 6. * c) * x * x * x + (-18. + 12. * b + 6. * c) * x * x + 6. - 2. * b) / 6.
    } else if x < 2. {
        ((-b - 6. * c) * x * x * x
            + (6. * b + 30. * c) * x * x
            + (-12. * b - 48. * c) * x
            + 8. * b
            + 24. * c)
            / 6.
    } else {
        0.
    }
}
pub(super) fn modifier(
    raster: &mut Raster,
    md: Record<'_>,
    kind: i64,
    mask: Option<&Raster>,
    space: Space,
) -> bool {
    let transform: Box<dyn Fn(Pixel) -> Pixel + '_> = match kind {
        1 => {
            let flags = md.int("color_balance.flag");
            let sop = md.int("color_balance.method") == 1;
            let (lift, gain, gamma) = if sop {
                ("slope", "offset", "power")
            } else {
                ("lift", "gain", "gamma")
            };
            let read = |n: &str| md.floats::<3>(&format!("color_balance.{n}"));
            let [lift, gain, gamma] = [read(lift), read(gain), read(gamma)];
            let mul = md.float("color_multiply");
            let float = raster.float;
            Box::new(move |mut p| {
                for i in 0..3 {
                    let x = if float {
                        p[i]
                    } else {
                        (p[i].clamp(0., 1.) * 1023.).round() / 1023.
                    };
                    let val = if sop {
                        let a = if flags & 8 != 0 {
                            1. / lift[i].max(1e-6)
                        } else {
                            lift[i]
                        };
                        let b = (gain[i] - 1.) * if flags & 16 != 0 { -1. } else { 1. };
                        let c = if flags & 32 == 0 {
                            1. / gamma[i].max(1e-6)
                        } else {
                            gamma[i]
                        };
                        (x * a + b).max(0.).powf(c)
                    } else {
                        let mut a = 2. - lift[i];
                        if flags & 4 != 0 {
                            a = 2. - if a > 1. { (a - 1.).powi(2) + 1. } else { a };
                        }
                        let b = if flags & 1 != 0 {
                            1. / gain[i].max(1e-6)
                        } else {
                            gain[i]
                        };
                        let c = if flags & 2 == 0 {
                            1. / gamma[i].max(1e-6)
                        } else {
                            gamma[i]
                        };
                        (((x - 1.) * a + 1.) * b).max(0.).powf(c)
                    };
                    p[i] = (val * mul).max(f32::MIN_POSITIVE);
                }
                p
            })
        }
        2 => {
            let map = md.field("curve_mapping");
            let curves: [Option<Curve>; 4] =
                std::array::from_fn(|i| map.and_then(|m| Curve::mapping(m, i)));
            Box::new(move |mut p| {
                for (i, v) in p[..3].iter_mut().enumerate() {
                    let x = curves[i].as_ref().map_or(*v, |c| c.eval(*v));
                    *v = curves[3].as_ref().map_or(x, |c| c.eval(x));
                }
                p
            })
        }
        3 => {
            let map = md.field("curve_mapping");
            let curves: [Option<Curve>; 3] =
                std::array::from_fn(|i| map.and_then(|m| Curve::mapping(m, i)));
            let float = raster.float;
            Box::new(move |p| {
                // Blender feeds straight bytes but raw (premultiplied) float pixels into HSV.
                let (c, a) = if float {
                    ([p[0], p[1], p[2]], 1.)
                } else {
                    straight(p)
                };
                let [h, s, v] = hsv(c);
                let h = h + curves[0].as_ref().map_or(0.5, |c| c.eval(h)) - 0.5;
                let s = s * 2. * curves[1].as_ref().map_or(0.5, |c| c.eval(h));
                let v = v * 2. * curves[2].as_ref().map_or(0.5, |c| c.eval(h));
                let [r, g, b] = rgb([h, s.clamp(0., 1.), v]);
                [r * a, g * a, b * a, p[3]]
            })
        }
        4 => {
            let b = md.float("bright") / 100.;
            let d = md.float("contrast") / 200.;
            let (mul, add) = if d > 0. {
                let m = 1. / (1. - 2. * d).max(f32::EPSILON);
                (m, m * (b - d))
            } else {
                let m = (1. + 2. * d).max(0.);
                (m, m * b - d)
            };
            let float = raster.float;
            Box::new(move |mut p| {
                let a = if float { 1. } else { p[3] };
                for v in &mut p[..3] {
                    *v = *v * mul + add * a;
                }
                p
            })
        }
        5 => {
            if let Some(mask) = mask {
                for (p, m) in raster.pixels_mut().iter_mut().zip(mask.pixels.iter()) {
                    let a = m[0].min(m[1]).min(m[2]).clamp(0., 1.);
                    for v in p {
                        *v *= a;
                    }
                }
            }
            return true;
        }
        6 => {
            let mul = md
                .floats::<3>("white_value")
                .map(|x| if x != 0. { 1. / x } else { f32::MAX });
            Box::new(move |mut p| {
                for i in 0..3 {
                    p[i] = 1. - (1. - p[i]).max(0.).powf(mul[i]);
                }
                p
            })
        }
        7 => {
            tonemap(raster, md, mask, space);
            return true;
        }
        _ => return false,
    };
    for (i, p) in raster.pixels_mut().iter_mut().enumerate() {
        let out = transform(*p);
        let m = mask.map(|m| m.pixels[i]);
        for c in 0..3 {
            p[c] = if let Some(m) = m {
                lerp(p[c], out[c], m[c])
            } else {
                out[c]
            };
        }
        p[3] = out[3];
    }
    true
}

fn tonemap(raster: &mut Raster, md: Record<'_>, mask: Option<&Raster>, space: Space) {
    let to = space.processor(Space::LINEAR);
    let from = Space::LINEAR.processor(space);
    let luma = |p: Pixel| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    let n = raster.pixels.len().max(1) as f64;
    let byte = !raster.float;
    let mut sum = [0_f64; 3];
    let mut log_sum = 0_f64;
    let mut bounds = [f32::INFINITY, f32::NEG_INFINITY];
    let pixels = raster.pixels_mut();
    for p in pixels.iter_mut() {
        *p = to(*p);
        let l = luma(*p);
        bounds = [bounds[0].min(l), bounds[1].max(l)];
        log_sum += f64::from((l.max(0.) + 1e-5).ln());
        for i in 0..3 {
            sum[i] += f64::from(p[i]);
        }
    }
    let [lo, hi] = bounds.map(|v| (v.max(0.) + 1e-5).ln());
    let log_avg = (log_sum / n) as f32;
    let auto_key = if hi > lo {
        (hi - log_avg) / (hi - lo)
    } else {
        1.
    };
    let avg = sum.map(|v| (v / n) as f32);
    let avg_lum = luma([avg[0], avg[1], avg[2], 1.]);
    let gain = md.float("key") / log_avg.exp();
    let offset = md.float("offset");
    let gamma = md.float("gamma");
    let gamma = if gamma == 0. { 1. } else { gamma.recip() };
    let intensity = (-md.float("intensity")).exp();
    let contrast = md.float("contrast");
    let contrast = if contrast > 0. {
        contrast
    } else {
        0.3 + 0.7 * auto_key.max(0.).powf(1.4)
    };
    let toe = md.float("adaptation");
    let correction = md.float("correction");
    let simple = md.int("type") == 0;
    for (j, p) in pixels.iter_mut().enumerate() {
        let l = luma(*p);
        let m = mask.map_or([1.; 4], |m| m.pixels[j]);
        for i in 0..3 {
            let x = p[i];
            let val = if simple {
                let v = x * gain;
                let div = v + offset;
                (v / if div == 0. { 1. } else { div }).max(0.).powf(gamma)
            } else {
                let local = lerp(l, x, correction);
                let global = lerp(avg_lum, avg[i], correction);
                let alpha = lerp(global, local, toe);
                x / (x + (intensity * alpha).max(0.).powf(contrast)).max(1e-30)
            };
            p[i] = lerp(x, val, m[i]);
        }
        *p = from(*p);
        if byte {
            *p = quantize(*p);
        }
    }
}
