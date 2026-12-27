use super::super::compositor::Curve;
use super::{Pixel, Raster, Record, Space};
use rayon::prelude::*;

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
    if a == 1. {
        ([r, g, b], a)
    } else if a > 0. {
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
/// The strip blend modes and the effects sharing their kernels: `a` is the image below, `b`
/// the strip (for an effect strip, its first and second input).
pub(super) fn blend(a: Raster, b: Raster, mode: i64, factor: f32) -> Raster {
    if matches!(mode, 8 | 13) && factor == 0. {
        return a;
    }
    if matches!(mode, 8 | 13) && factor == 1. {
        return b;
    }
    if mode == 0 {
        return b;
    }
    let mut a = a;
    a.float |= b.float;
    let float = a.float;
    match mode {
        8 => map_pair(a, b, |p, q| cross(p, q, mode, factor, float)),
        13 => map_pair(a, b, |p, q| gamma_cross(p, q, mode, factor, float)),
        9 | 10 | 14 => map_pair(a, b, |p, q| add_sub_mul(p, q, mode, factor, float)),
        11 | 15 => map_pair(a, b, |p, q| alpha_over(p, q, mode, factor, float)),
        12 => map_pair(a, b, |p, q| alpha_under(p, q, mode, factor, float)),
        _ => map_pair(a, b, |p, q| mix(p, q, mode, factor, float)),
    }
}

fn map_pair(mut a: Raster, b: Raster, f: impl Fn(Pixel, Pixel) -> Pixel + Sync + Send) -> Raster {
    if let Some(q) = b.solid {
        return a.map(|p| *p = f(*p, q));
    }
    let pixels = a.pixels_mut();
    if pixels.len() >= 256 * 256 {
        pixels.par_iter_mut().with_min_len(8192).zip(b.pixels().par_iter())
            .for_each(|(p, &q)| *p = f(*p, q));
    } else {
        for (p, &q) in pixels.iter_mut().zip(b.pixels().iter()) {
            *p = f(*p, q);
        }
    }
    a
}
/// The color mix effect, which takes every mode from the color math.
pub(super) fn color_mix(a: Raster, b: Raster, mode: i64, factor: f32) -> Raster {
    let mut a = a;
    a.float |= b.float;
    let float = a.float;
    map_pair(a, b, |p, q| mix(p, q, mode, factor, float))
}
/// The strip's saturation, then its float conversion, then its multiply (`IMB_saturation`
/// and `multiply_ibuf`).
pub(super) fn strip_color(mut raster: Raster, sat: f32, gain: f32, alpha: bool, make_float: bool) -> Raster {
    if sat != 1. {
        let float = raster.float;
        let apply = |c: [f32; 3]| {
            let [h, s, v] = blend_hsv(c);
            blend_rgb([h, s * sat, v])
        };
        raster = raster.map(|p| {
            if float {
                let [r, g, b] = apply([p[0], p[1], p[2]]);
                *p = [r, g, b, p[3]];
            } else {
                let [r, g, b, a] = bytes(*p);
                let [r, g, b] = apply([r, g, b].map(|v| f32::from(v) / 255.)).map(byte);
                *p = from_bytes([r, g, b, a]);
            }
        });
    }
    raster.float |= make_float;
    if gain != 1. {
        let float = raster.float;
        let imul = (256. * gain) as i32;
        let channels = if alpha { 4 } else { 3 };
        raster = raster.map(|p| {
            if float {
                p[..channels].iter_mut().for_each(|v| *v *= gain);
            } else {
                let mut b = bytes(*p);
                for v in &mut b[..channels] {
                    *v = ((imul * i32::from(*v)) >> 8).clamp(0, 255) as u8;
                }
                *p = from_bytes(b);
            }
        });
    }
    raster
}
pub(super) fn over(background: Pixel, foreground: Pixel, f: f32) -> Pixel {
    let t = 1. - foreground[3] * f;
    std::array::from_fn(|i| background[i] * t + foreground[i] * f)
}
/// The straight bytes of a byte image's pixel.
pub(super) fn bytes(p: Pixel) -> [u8; 4] {
    let (c, a) = straight(p);
    [byte(c[0]), byte(c[1]), byte(c[2]), byte(a)]
}
pub(super) fn from_bytes(p: [u8; 4]) -> Pixel {
    let [r, g, b, a] = p.map(|v| f32::from(v) / 255.);
    let scale = if p[3] > 0 { a } else { 1. };
    [r * scale, g * scale, b * scale, a]
}
fn cross(a: Pixel, b: Pixel, _: i64, fac: f32, float: bool) -> Pixel {
    if float {
        return std::array::from_fn(|i| lerp(a[i], b[i], fac));
    }
    // The byte CROSS kernel floors its 8.8 fixed-point factor and result.
    let (a, b) = (bytes(a), bytes(b));
    let f = (fac * 256.) as u32;
    from_bytes(std::array::from_fn(|i| {
        ((u32::from(a[i]) * (256 - f) + u32::from(b[i]) * f) >> 8) as u8
    }))
}
fn gamma_cross(a: Pixel, b: Pixel, _: i64, fac: f32, _: bool) -> Pixel {
    std::array::from_fn(|i| {
        let g = |v: f32| v.abs().sqrt().copysign(v);
        let v = lerp(g(a[i]), g(b[i]), fac);
        (v * v).copysign(v)
    })
}
fn alpha_over(below: Pixel, strip: Pixel, _: i64, fac: f32, float: bool) -> Pixel {
    if fac <= 0. || !float && byte(strip[3]) == 0 {
        return below;
    }
    if fac == 1. && strip[3] >= 1. {
        return strip;
    }
    let out = over(below, strip, fac);
    if float { out } else { quantize(out) }
}
fn alpha_under(below: Pixel, strip: Pixel, _: i64, fac: f32, float: bool) -> Pixel {
    if fac <= 0. {
        return below;
    }
    if below[3] <= 0. && fac >= 1. {
        return strip;
    }
    if below[3] >= 1. {
        return below;
    }
    let out = over(strip.map(|v| v * fac), below, 1.);
    if float { out } else { quantize(out) }
}
fn add_sub_mul(a: Pixel, b: Pixel, mode: i64, fac: f32, float: bool) -> Pixel {
    if fac == 0. {
        return a;
    }
    if float {
        if mode == 14 {
            return std::array::from_fn(|i| a[i] + fac * a[i] * (b[i] - 1.));
        }
        let f = (1. - a[3] * (1. - fac)) * b[3];
        return std::array::from_fn(|i| match mode {
            _ if i == 3 => a[3],
            9 => a[i] + f * b[i],
            _ => (a[i] - f * b[i]).max(0.),
        });
    }
    let (a, b) = (bytes(a).map(i32::from), bytes(b).map(i32::from));
    let ifac = (256. * fac) as i32;
    from_bytes(std::array::from_fn(|i| {
        let value = match mode {
            14 => a[i] + ((ifac * a[i] * (b[i] - 255)) >> 16),
            _ if i == 3 => a[3],
            9 => a[i] + ((ifac * b[3] * b[i]) >> 16),
            _ => a[i] - ((ifac * b[3] * b[i]) >> 16),
        };
        value.clamp(0, 255) as u8
    }))
}
fn mix(a: Pixel, b: Pixel, mode: i64, fac: f32, float: bool) -> Pixel {
    if float {
        mix_float(a, b, mode, b[3] * fac)
    } else {
        let mut strip = bytes(b);
        strip[3] = (f32::from(strip[3]) * fac) as u8;
        if strip[3] == 0 {
            return a;
        }
        from_bytes(mix_bytes(bytes(a), strip, mode))
    }
}
/// `rgb_to_hsv`.
fn blend_hsv([mut r, mut g, mut b]: [f32; 3]) -> [f32; 3] {
    let mut k = 0.;
    if g < b {
        std::mem::swap(&mut g, &mut b);
        k = -1.;
    }
    let mut min = b;
    if r < g {
        std::mem::swap(&mut r, &mut g);
        k = -2. / 6. - k;
        min = g.min(b);
    }
    let chroma = r - min;
    [(k + (g - b) / (6. * chroma + 1e-20)).abs(), chroma / (r + 1e-20), r]
}
/// `hsv_to_rgb`.
fn blend_rgb([h, s, v]: [f32; 3]) -> [f32; 3] {
    [(h * 6. - 3.).abs() - 1., 2. - (h * 6. - 2.).abs(), 2. - (h * 6. - 4.).abs()]
        .map(|n| ((n.clamp(0., 1.) - 1.) * s + 1.) * v)
}
/// Hue, saturation, value and color: which of the strip's components replace the image's.
fn mix_hsv(a: [f32; 3], b: [f32; 3], mode: i64) -> [f32; 3] {
    let ([ah, as_, av], [bh, bs, bv]) = (blend_hsv(a), blend_hsv(b));
    blend_rgb(match mode {
        55 => [bh, as_, av],
        56 => [ah, if as_ > 0.0005 { bs } else { as_ }, av],
        57 => [ah, as_, bv],
        _ => [bh, bs, av],
    })
}
/// The `blend_color_*_byte` functions; the result keeps the image's alpha.
fn mix_bytes(a: [u8; 4], b: [u8; 4], mode: i64) -> [u8; 4] {
    let (s1, s2) = (a.map(i32::from), b.map(i32::from));
    let fac = s2[3];
    let mfac = 255 - fac;
    let mut out = a;
    if (55..=58).contains(&mode) {
        let c = mix_hsv(
            std::array::from_fn(|i| s1[i] as f32 / 255.),
            std::array::from_fn(|i| s2[i] as f32 / 255.),
            mode,
        );
        for i in 0..3 {
            out[i] = (((c[i] * 255.) as i32 * fac + s1[i] * mfac) / 255) as u8;
        }
        return out;
    }
    let round = |n: i32, d: i32| (2 * n + d) / (2 * d);
    for i in 0..3 {
        let (x, y) = (s1[i], s2[i]);
        let weighted = |t: i32| (t * fac + x * mfac) / 255;
        let value = match mode {
            9 => round(x * 255 + y * fac, 255),
            10 => round(x * 255 - y * fac, 255),
            14 => round(mfac * x * 255 + fac * x * y, 255 * 255),
            44 => round(mfac * x + fac * x.max(y), 255),
            46 => round(mfac * x + fac * x.min(y), 255),
            43 => weighted((255 - ((255 - x) * (255 - y)) / 255).max(0)),
            45 => weighted(if y == 255 { 255 } else { ((x * 255) / (255 - y)).min(255) }),
            47 => weighted(if y == 0 { 0 } else { (255 - ((255 - x) * 255) / y).max(0) }),
            48 => weighted((x + y - 255).max(0)),
            49 => weighted(if x > 127 {
                255 - ((255 - 2 * (x - 127)) * (255 - y) / 255)
            } else {
                (2 * x * y) >> 8
            }),
            50 => weighted(if y > 127 {
                255 - ((255 - 2 * (y - 127)) * (255 - x) / 255)
            } else {
                (2 * y * x) >> 8
            }),
            51 => {
                let (fac, x, y) = (fac as f32 / 255., x as f32 / 255., y as f32 / 255.);
                let screen = 1. - (1. - x) * (1. - y);
                let soft = ((1. - x) * y + screen) * x;
                ((x * (1. - fac) + soft * fac) * 255.).round() as i32
            }
            52 => weighted(if y > 127 { (2 * (y - 127)).max(x) } else { (2 * y).min(x) }.min(255)),
            53 => weighted(if y > 127 {
                (x + 2 * (y - 127)).min(255)
            } else {
                (x + 2 * y - 255).max(0)
            }),
            54 => weighted(match y {
                255 => if x == 0 { 127 } else { 255 },
                0 => if x == 255 { 127 } else { 0 },
                128.. => ((x * 255) / (2 * (255 - y))).min(255),
                _ => (255 - ((255 - x) * 255 / (2 * y))).max(0),
            }),
            59 => weighted((x - y).abs()),
            60 => weighted(127 - ((2 * (x - 127) * (y - 127)) / 255).min(127)),
            _ => weighted(y),
        };
        out[i] = value.clamp(0, 255) as u8;
    }
    out
}
/// The `blend_color_*_float` functions on premultiplied pixels, `fac` being the strip's
/// scaled alpha. The result keeps the image's alpha.
fn mix_float(a: Pixel, b: Pixel, mode: i64, fac: f32) -> Pixel {
    if fac == 0. {
        return a;
    }
    let mfac = 1. - fac;
    let mut out = a;
    if (55..=58).contains(&mode) {
        let c = mix_hsv([a[0], a[1], a[2]], [b[0], b[1], b[2]], mode);
        for i in 0..3 {
            out[i] = c[i] * fac + a[i] * mfac;
        }
        return out;
    }
    for i in 0..3 {
        let (x, y) = (a[i], b[i]);
        let weighted = |t: f32| t * fac + x * mfac;
        out[i] = match mode {
            9 => x + y * a[3],
            10 => (x - y * a[3]).max(0.),
            14 => mfac * x + x * y * a[3],
            44 => mfac * x + fac * x.max(y * (a[3] / fac)),
            46 => mfac * x + fac * x.min(y * (a[3] / fac)),
            43 => weighted((1. - (1. - x) * (1. - y)).max(0.)),
            45 => weighted(if y >= 1. { 1. } else { (x / (1. - y)).min(1.) }),
            47 => weighted(if y == 0. { 0. } else { (1. - (1. - x) / y).max(0.) }),
            48 => weighted((x + y - 1.).max(0.)),
            49 => weighted(if x > 0.5 {
                1. - (1. - 2. * (x - 0.5)) * (1. - y)
            } else {
                2. * x * y
            })
            .min(1.),
            50 => weighted(if y > 0.5 {
                1. - (1. - 2. * (y - 0.5)) * (1. - x)
            } else {
                2. * y * x
            })
            .min(1.),
            51 => {
                let screen = 1. - (1. - x) * (1. - y);
                x * mfac + ((1. - x) * y + screen) * x * fac
            }
            52 => weighted(if y > 0.5 { (2. * (y - 0.5)).max(x) } else { (2. * y).min(x) }),
            53 => weighted(if y > 0.5 {
                (x + 2. * (y - 0.5)).min(1.)
            } else {
                (x + 2. * y - 1.).max(0.)
            }),
            54 => weighted(if y == 1. {
                if x == 0. { 0.5 } else { 1. }
            } else if y == 0. {
                if x == 1. { 0.5 } else { 0. }
            } else if y > 0.5 {
                (x / (2. * (1. - y))).min(1.)
            } else {
                (1. - (1. - x) / (2. * y)).max(0.)
            }),
            59 => weighted((x - y).abs()),
            60 => weighted(0.5 - 2. * (x - 0.5) * (y - 0.5)),
            _ => weighted(y),
        };
    }
    out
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
    for (j, (a, b)) in a.pixels_mut().iter_mut().zip(b.pixels().iter()).enumerate() {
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
            for (p, input) in output.pixels_mut().iter_mut().zip(img.pixels().iter()) {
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
                for (p, m) in raster.pixels_mut().iter_mut().zip(mask.pixels().iter()) {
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
        let m = mask.map(|m| m.pixel(i));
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
    // This modifier transforms the associated RGB components directly, unlike a strip color conversion.
    let to = space.rgb_processor(Space::LINEAR);
    let from = Space::LINEAR.rgb_processor(space);
    let luma = |p: Pixel| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    let n = (raster.w * raster.h).max(1) as f64;
    let byte = !raster.float;
    let mut sum = [0_f64; 3];
    let mut log_sum = 0_f64;
    let mut bounds = [f32::INFINITY, f32::NEG_INFINITY];
    let pixels = raster.pixels_mut();
    for p in pixels.iter_mut() {
        let [r, g, b, a] = *p;
        let [r, g, b] = to([r, g, b]);
        *p = [r, g, b, a];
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
        let m = mask.map_or([1.; 4], |m| m.pixel(j));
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
        let [r, g, b, a] = *p;
        let [r, g, b] = from([r, g, b]);
        *p = [r, g, b, a];
        if byte {
            *p = quantize(*p);
        }
    }
}
