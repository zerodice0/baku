use super::{Result, Yaml, prop, seq, text};
use glam::{DMat4, DVec4};
use std::sync::Arc;

pub(super) type Rgba = [f32; 4];
const ONE: Rgba = [1.; 4];
const ZERO: Rgba = [0.; 4];
const CDL_LUMA: [f32; 3] = [0.2126, 0.7152, 0.0722];

#[derive(Clone, Copy)]
pub(super) enum Negative { Clamp, Mirror, Linear, Pass }

#[derive(Clone, Copy)]
pub(super) struct LogChannel {
    pub base: f32,
    pub log_slope: f32,
    pub log_offset: f32,
    pub lin_slope: f32,
    pub lin_offset: f32,
    pub toe: Option<(f32, f32, f32)>,
}

impl LogChannel {
    pub(super) fn with_toe(mut self, split: f32, slope: Option<f32>) -> Result<Self> {
        let linear = split * self.lin_slope + self.lin_offset;
        if linear <= 0. { return Err("invalid OCIO log camera break".into()); }
        let log = linear.log(self.base) * self.log_slope + self.log_offset;
        let slope = slope.unwrap_or(self.log_slope * self.lin_slope / (linear * self.base.ln()));
        if slope == 0. { return Err("OCIO log camera linear slope is zero".into()); }
        self.toe = Some((split, log, slope));
        Ok(self)
    }

    fn apply(self, x: f32, inverse: bool, gpu: bool) -> f32 {
        if let Some((split, log, slope)) = self.toe {
            if inverse && (x - log) * slope < 0. { return split + (x - log) / slope; }
            if !inverse && x < split { return log + (x - split) * slope; }
        }
        if inverse {
            let x = x - self.log_offset;
            let value = if gpu {
                let x = x * self.log_slope.recip();
                (x * self.base.log2()).exp2()
            } else {
                fast_exp2(x * (self.base.log2() / self.log_slope))
            };
            (value - self.lin_offset) * self.lin_slope.recip()
        } else {
            let x = (x * self.lin_slope + self.lin_offset).max(f32::MIN_POSITIVE);
            let log2 = if gpu { x.log2() } else { fast_log2(x) };
            log2 * (self.log_slope / self.base.log2()) + self.log_offset
        }
    }
}

// OpenColorIO's default CPU processor uses the SSE log/exp approximation.
// Keep the argument reduction and contracted Horner order independent of target SIMD.
fn fast_exp2(x: f32) -> f32 {
    if x < -126. { return 0.; }
    if x >= 128. { return f32::INFINITY; }
    let exponent = x as i32 - i32::from(x < 0.);
    let fraction = x - exponent as f32;
    let scale = f32::from_bits(((exponent + 127) as u32) << 23);
    let poly = 1.353416792833547468620e-2_f32.mul_add(fraction, 5.201146058412685018921e-2)
        .mul_add(fraction, 2.414427569091865207710e-1)
        .mul_add(fraction, 6.930038344665415134202e-1)
        .mul_add(fraction, 1.000002593370603213644);
    scale * poly
}

fn fast_log2(x: f32) -> f32 {
    let bits = x.to_bits();
    let mantissa = f32::from_bits((bits & 0x007f_ffff) | 0x3f80_0000);
    let exponent = ((bits >> 23) & 255) as i32 - 127;
    let poly = 0.044873614_f32.mul_add(mantissa, -0.41656372)
        .mul_add(mantissa, 1.6311488)
        .mul_add(mantissa, -3.550793)
        .mul_add(mantissa, 5.091711)
        .mul_add(mantissa, -2.800364);
    poly + exponent as f32
}

pub(super) struct Curve(Box<[[f32; 4]]>);

impl Curve {
    pub(super) fn new(points: Vec<[f32; 2]>, slopes: Option<Vec<f32>>) -> Result<Self> {
        if points.len() < 2 || points.windows(2).any(|p| p[0][0] >= p[1][0]) { return Err("invalid OCIO grading curve knots".into()); }
        if slopes.as_ref().is_some_and(|slopes| slopes.len() != points.len()) {
            return Err("OCIO grading curve slopes do not match knots".into());
        }
        let n = points.len();
        let mut slopes = slopes.filter(|s| s.iter().any(|&v| v != 0.)).unwrap_or_else(|| {
            let mut lengths = Vec::with_capacity(n-1);
            let mut secants = Vec::with_capacity(n-1);
            for pair in points.windows(2) {
                let dx = pair[1][0] - pair[0][0];
                let dy = pair[1][1] - pair[0][1];
                lengths.push(dx.hypot(dy));
                secants.push(dy / dx);
            }
            if n == 2 { return vec![secants[0]; 2]; }
            let mut i = 0;
            while i < n-1 {
                let mut end = i + 1;
                while end < n-1 && (secants[end] - secants[i]).abs() < 1e-6 { end += 1; }
                let length = lengths[i..end].iter().sum();
                lengths[i..end].fill(length);
                i = end;
            }
            let mut slopes = vec![0.; n];
            for i in 1..n-1 {
                slopes[i] = (lengths[i] * secants[i] + lengths[i-1] * secants[i-1]) / (lengths[i] + lengths[i-1]);
            }
            slopes[0] = (0.5 * (3. * secants[0] - slopes[1])).max(0.01);
            slopes[n-1] = (0.5 * (3. * secants[n-2] - slopes[n-2])).max(0.01);
            slopes
        });
        let middle = |dx: f32, dy: f32, from: f32, to: f32| {
            let s = dy / dx;
            if (from + to - 2. * s).abs() < 1e-6 { return None; }
            let (a, b) = (from - s, to - s);
            Some(if a * b >= 0. { dx * 0.5 } 
                else if a.abs() > b.abs() { dx + a * dx / (to - from) }
                else { b * dx / (to - from) })
        };
        // Match OCIO's monotonicity adjustment before fitting coefficients.
        for (i, pair) in points.windows(2).enumerate() {
            let (dx, dy) = (pair[1][0] - pair[0][0], pair[1][1] - pair[0][1]);
            let (from, to) = (slopes[i], slopes[i+1]);
            if let Some(k) = middle(dx, dy, from, to) {
                let blended = (k * from + (dx - k) * to) / dx;
                if 2. * dy / dx - blended < 0. && dy >= 0. {
                    let goal = (0.005 * (from + to)).min(dy / dx);
                    let scale = (2. * dy / dx - goal) / blended;
                    slopes[i] *= scale;
                    slopes[i+1] *= scale;
                }
            }
        }
        let mut pieces = Vec::with_capacity(2 * n - 1);
        for (i, pair) in points.windows(2).enumerate() {
            let ([x0, y0], [x1, y1]) = (pair[0], pair[1]);
            let (dx, dy) = (x1 - x0, y1 - y0);
            let (from, to) = (slopes[i], slopes[i+1]);
            if let Some(k) = middle(dx, dy, from, to) {
                let slope = 2. * dy / dx - to + (to - from) * k / dx;
                let a0 = 0.5 * (slope - from) / k;
                let y_mid = y0 + k * (from + k * a0);
                pieces.push([x0, y0, from, a0]);
                pieces.push([x0 + k, y_mid, slope, 0.5 * (to - slope) / (dx - k)]);
            } else {
                pieces.push([x0, y0, from, 0.5 * (to - from) / dx]);
            }
        }
        let [x, y] = points[n-1];
        pieces.push([x, y, slopes[n-1], 0.]);
        Ok(Self(pieces.into_boxed_slice()))
    }

    fn apply(&self, value: f32, inverse: bool) -> f32 {
        let pieces = &self.0;
        if inverse {
            let ascending = pieces[0][1] <= pieces[pieces.len()-1][1];
            let i = pieces.partition_point(|row| (row[1] < value) == ascending);
            let [x, y, b, a] = pieces[i.saturating_sub(1)];
            let a = if i == 0 { 0. } else { a };
            let dy = value - y;
            let denominator = b + (b * b + 4. * a * dy).max(0.).sqrt().copysign(b);
            return if denominator == 0. { x } else { x + 2. * dy / denominator };
        }
        let i = pieces.partition_point(|row| row[0] <= value);
        let [x, y, b, a] = pieces[i.saturating_sub(1)];
        let offset = value - x;
        y + offset * (b + offset * if i == 0 { 0. } else { a })
    }
}

#[derive(Clone)]
pub(super) enum Op {
    Matrix(Box<Matrix>),
    Exponent { powers: Rgba, negative: Negative },
    MonCurve { gamma: Rgba, offset: Rgba, negative: Negative, inverse: bool },
    Log([LogChannel; 3], bool),
    Range { scale: f32, offset: f32, min: Option<f32>, max: Option<f32> },
    Allocation { log: bool, min: f32, max: f32, offset: f32, inverse: bool },
    Cdl { slope: [f32; 3], offset: [f32; 3], power: [f32; 3], saturation: f32, clamp: bool, inverse: bool },
    Grade(Arc<Grade>),
    Tone(Arc<Tone>),
    Curve { curves: Arc<[Curve; 4]>, logarithmic: bool, inverse: bool },
    Fixed(Fixed, bool),
    Aces2(Arc<super::aces2::Aces2>, bool),
    Lut1(Arc<super::lut::Lut1>),
    Lut3(Arc<super::lut::Lut3>),
}

impl Op {
    pub(super) fn apply(&self, rgba: &mut Rgba) {
        self.apply_for_device(rgba, false);
    }

    pub(super) fn apply_for_device(&self, rgba: &mut Rgba, gpu: bool) {
        match self {
            Self::Matrix(matrix) => matrix.apply(rgba, gpu),
            Self::Exponent { powers, negative } => {
                for i in 0..4 {
                    rgba[i] = if powers[i] == 1. { rgba[i] } else { power(rgba[i], powers[i], *negative) };
                }
            }
            Self::MonCurve { gamma, offset, negative, inverse } => {
                for i in 0..4 { rgba[i] = moncurve(rgba[i], gamma[i], offset[i], *negative, *inverse); }
            }
            Self::Range { scale, offset, min, max } => {
                for x in &mut rgba[..3] { *x = bound(*x * scale + offset, *min, *max); }
            }
            Self::Log(channels, inverse) => {
                for i in 0..3 { rgba[i] = channels[i].apply(rgba[i], *inverse, gpu); }
            }
            Self::Allocation { log, min, max, offset, inverse } => {
                for x in &mut rgba[..3] {
                    *x = if *inverse {
                        let value = x.mul_add(max - min, *min);
                        if *log { (if gpu { value.exp2() } else { fast_exp2(value) }) - offset } else { value }
                    } else {
                        let value = if *log {
                            let x = (*x + offset).max(f32::MIN_POSITIVE);
                            if gpu { x.log2() } else { fast_log2(x) }
                        } else { *x };
                        (value - min) / (max - min)
                    };
                }
            }
            Self::Cdl { slope, offset, power: exponent, saturation, clamp, inverse } => {
                let limits = |x: f32| if *clamp { x.clamp(0., 1.) } else { x };
                let style = if *clamp { Negative::Clamp } else { Negative::Pass };
                if *inverse {
                    saturate(rgba, CDL_LUMA, saturation.recip());
                    for i in 0..3 { rgba[i] = limits((power(limits(rgba[i]), exponent[i].recip(), style) - offset[i]) / slope[i]); }
                } else {
                    for i in 0..3 { rgba[i] = power(limits(rgba[i] * slope[i] + offset[i]), exponent[i], style); }
                    saturate(rgba, CDL_LUMA, *saturation);
                    for x in &mut rgba[..3] { *x = limits(*x); }
                }
            }
            Self::Grade(grade) => grade.apply(rgba),
            Self::Tone(tone) => tone.apply(rgba),
            Self::Curve { curves, logarithmic, inverse } => {
                for i in 0..3 {
                    let value = if *logarithmic { grading_log(rgba[i]) } else { rgba[i] };
                    let value = if *inverse { curves[i].apply(curves[3].apply(value, true), true) }
                    else { curves[3].apply(curves[i].apply(value, false), false) };
                    rgba[i] = if *logarithmic { grading_linear(value) } else { value };
                }
            }
            Self::Fixed(fixed, inverse) => fixed.apply(rgba, *inverse),
            Self::Aces2(transform, inverse) => {
                let rgb = transform.apply([rgba[0], rgba[1], rgba[2]], *inverse);
                rgba[..3].copy_from_slice(&rgb);
            }
            Self::Lut1(lut) => lut.apply(rgba),
            Self::Lut3(lut) => lut.apply(rgba),
        }
    }
}

fn bound(x: f32, min: Option<f32>, max: Option<f32>) -> f32 {
    let x = if let Some(min) = min { x.max(min) } else { x };
    if let Some(max) = max { x.min(max) } else { x }
}

fn power(x: f32, exponent: f32, negative: Negative) -> f32 {
    if x >= 0. { return x.powf(exponent); }
    match negative { Negative::Clamp => 0., Negative::Mirror => -(-x).powf(exponent), Negative::Linear | Negative::Pass => x }
}

fn moncurve(x: f32, gamma: f32, offset: f32, negative: Negative, inverse: bool) -> f32 {
    if gamma == 1. { return x; }
    let sign = if matches!(negative, Negative::Mirror) { x.signum() } else { 1. };
    let value = x * sign;
    if offset == 0. { return power(value, if inverse { gamma.recip() } else { gamma }, negative) * sign; }
    let split = offset / (gamma - 1.);
    let encoded_split = ((split + offset) / (1. + offset)).powf(gamma);
    let slope = encoded_split / split;
    let output = if inverse {
        if value <= encoded_split { value / slope } else { (1. + offset) * value.powf(gamma.recip()) - offset }
    } else if value <= split { value * slope }
    else { ((value + offset) / (1. + offset)).powf(gamma) };
    output * sign
}

fn saturate(rgba: &mut Rgba, luma: [f32; 3], saturation: f32) {
    if saturation == 1. { return; }
    let grey = rgba[0] * luma[0] + rgba[1] * luma[1] + rgba[2] * luma[2];
    for x in &mut rgba[..3] { *x = grey + saturation * (*x - grey); }
}

#[derive(Clone)]
pub(super) struct Matrix {
    precise: DMat4,
    precise_offset: DVec4,
    columns: [[f32; 4]; 4],
    offset: Rgba,
    diagonal: bool,
}

impl Matrix {
    pub(super) fn gpu_coefficients(&self) -> ([[f32; 4]; 4], Rgba, bool) {
        (self.columns, self.offset, self.diagonal)
    }

    fn new(precise: DMat4, precise_offset: DVec4) -> Self {
        let columns = precise.to_cols_array_2d().map(|column| column.map(|v| v as f32));
        let diagonal = columns.iter().enumerate().all(|(col, values)| {
            values.iter().enumerate().all(|(row, &v)| col == row || v == 0.)
        });
        Self {
            precise, precise_offset, columns, diagonal,
            offset: precise_offset.to_array().map(|v| v as f32),
        }
    }

    pub(super) fn append(&mut self, next: &Self) {
        *self = Self::new(next.precise * self.precise, next.precise * self.precise_offset + next.precise_offset);
    }

    fn apply(&self, rgba: &mut Rgba, gpu: bool) {
        if self.diagonal {
            for (i, value) in rgba.iter_mut().enumerate() {
                *value = value.mul_add(self.columns[i][i], self.offset[i]);
            }
        } else {
            let [r, g, b, a] = *rgba;
            let [x, y, z, w] = self.columns;
            for i in 0..4 {
                rgba[i] = if gpu {
                    a.mul_add(w[i], b.mul_add(z[i], g.mul_add(y[i], r * x[i]))) + self.offset[i]
                } else {
                    // OpenColorIO contracts each pair before adding the pairs and offset.
                    (r.mul_add(x[i], g * y[i]) + b.mul_add(z[i], a * w[i])) + self.offset[i]
                };
            }
        }
    }
}

pub(super) fn matrix(rows: [[f64; 4]; 4], offset: [f64; 4], inverse: bool) -> Result<Op> {
    let m = DMat4::from_cols_array_2d(&rows).transpose();
    let offset = DVec4::from_array(offset);
    let result = if inverse {
        if m.determinant() == 0. { return Err("cannot invert singular OCIO MatrixTransform".into()); }
        let rev = m.inverse();
        Matrix::new(rev, rev * -offset)
    } else {
        Matrix::new(m, offset)
    };
    Ok(Op::Matrix(Box::new(result)))
}

pub(super) fn range(min: (Option<f32>, Option<f32>), max: (Option<f32>, Option<f32>), clamp: bool, inverse: bool) -> Result<Op> {
    let swap = |(a, b)| if inverse { (b, a) } else { (a, b) };
    let (min_in, min_out) = swap(min);
    let (max_in, max_out) = swap(max);
    let scale = match (min_in, min_out, max_in, max_out) {
        (Some(a), Some(b), Some(c), Some(d)) if c > a && d > b => (d - b) / (c - a),
        (Some(_), Some(_), Some(_), Some(_)) => return Err("invalid OCIO RangeTransform order".into()),
        _ if min_in.is_some() != min_out.is_some() || max_in.is_some() != max_out.is_some() => return Err("OCIO RangeTransform needs matching endpoints".into()),
        _ => 1.,
    };
    let offset = min_in.zip(min_out).or_else(|| max_in.zip(max_out)).map_or(0., |(input, output)| output - input * scale);
    Ok(Op::Range { scale, offset, min: min_out.filter(|_| clamp), max: max_out.filter(|_| clamp) })
}

pub(super) fn identity() -> [[f64; 4]; 4] {
    std::array::from_fn(|r| std::array::from_fn(|c| if r == c { 1. } else { 0. }))
}

fn number(node: &Yaml, key: &str) -> Option<f32> { prop(node, key).and_then(Yaml::as_f64).map(|n| n as f32) }
fn values(node: &Yaml, key: &str) -> Result<Vec<f32>> {
    seq(node, key).iter().map(|n| n.as_f64().map(|n| n as f32).ok_or_else(|| format!("invalid OCIO {key} number"))).collect()
}
fn channels<const N: usize>(node: &Yaml, key: &str, default: [f32; N], alpha: f32) -> Result<[f32; N]> {
    match prop(node, key) {
        None => Ok(default),
        Some(value) if value.as_f64().is_some() => Ok(std::array::from_fn(|i| if i == 3 { alpha } else { value.as_f64().unwrap() as f32 })),
        Some(_) => values(node, key)?.try_into().map_err(|_| format!("OCIO {key} must have {N} values")),
    }
}

pub(super) fn negative(name: Option<&str>, default: Negative) -> Result<Negative> {
    Ok(match name { None => default, Some("clamp") => Negative::Clamp, Some("mirror") => Negative::Mirror,
        Some("linear") => Negative::Linear, Some("pass_thru" | "passThrough") => Negative::Pass,
        Some(other) => return Err(format!("unsupported OCIO negative style {other:?}")), })
}

pub(super) fn primitive(kind: &str, y: &Yaml, inverse: bool) -> Result<Option<Op>> {
    let op = match kind {
        "MatrixTransform" => {
            let doubles = |key| seq(y, key).iter().map(|v| {
                v.as_f64().ok_or_else(|| format!("invalid OCIO {key} number"))
            }).collect::<Result<Vec<_>>>();
            let rows = if prop(y, "matrix").is_some() {
                let m: [f64; 16] = doubles("matrix")?.try_into().map_err(|_| "OCIO matrix requires 16 values")?;
                *m.as_chunks::<4>().0.first_chunk::<4>().unwrap()
            } else { identity() };
            let offset = match prop(y, "offset") {
                None => [0.; 4],
                Some(value) if value.as_f64().is_some() => {
                    let v = value.as_f64().unwrap();
                    [v, v, v, 0.]
                }
                Some(_) => doubles("offset")?.try_into().map_err(|_| "OCIO offset must have 4 values")?,
            };
            matrix(rows, offset, inverse)?
        }
        "ExponentTransform" => {
            let powers = channels(y, "value", ONE, 1.)?;
            if powers.iter().any(|&power| power <= 0.) { return Err("OCIO exponent must be positive".into()); }
            Op::Exponent { powers: powers.map(|x| if inverse { x.recip() } else { x }), negative: negative(text(y, "style"), Negative::Clamp)? }
        }
        "ExponentWithLinearTransform" => {
            let gamma = channels(y, "gamma", ONE, 1.)?;
            let offset = channels(y, "offset", ZERO, 0.)?;
            if gamma.iter().any(|&x| x < 1.) || offset.iter().any(|&x| x < 0.) { return Err("invalid OCIO exponent-with-linear parameters".into()); }
            Op::MonCurve { gamma, offset, negative: negative(text(y, "style"), Negative::Linear)?, inverse }
        }
        "LogTransform" | "LogAffineTransform" | "LogCameraTransform" => {
            let base = number(y, "base").unwrap_or(2.);
            let [ls, lo, xs, xo] = [channels(y, "log_side_slope", [1.; 3], 1.)?, channels(y, "log_side_offset", [0.; 3], 0.)?,
                channels(y, "lin_side_slope", [1.; 3], 1.)?, channels(y, "lin_side_offset", [0.; 3], 0.)?];
            if base <= 0. || base == 1. || ls.contains(&0.) || xs.contains(&0.) { return Err("invalid OCIO logarithmic parameters".into()); }
            let mut spec = std::array::from_fn(|i| LogChannel { base, log_slope: ls[i], log_offset: lo[i], lin_slope: xs[i], lin_offset: xo[i], toe: None });
            if kind == "LogCameraTransform" {
                if prop(y, "lin_side_break").is_none() { return Err("OCIO LogCameraTransform is missing lin_side_break".into()); }
                let knots = channels(y, "lin_side_break", [0.; 3], 0.)?;
                let slope: Option<[f32; 3]> = prop(y, "linear_slope").map(|_| channels(y, "linear_slope", [1.; 3], 1.)).transpose()?;
                for i in 0..3 { spec[i] = spec[i].with_toe(knots[i], slope.map(|s| s[i]))?; }
            }
            Op::Log(spec, inverse)
        }
        "RangeTransform" => range((number(y, "min_in_value"), number(y, "min_out_value")),
            (number(y, "max_in_value"), number(y, "max_out_value")), text(y, "style") != Some("noClamp"), inverse)?,
        "AllocationTransform" => {
            let log = match text(y, "allocation") { Some("lg2") => true, Some("uniform") | None => false,
                Some(other) => return Err(format!("unsupported OCIO allocation {other:?}")) };
            let vars = values(y, "vars")?;
            let (min, max, offset) = match vars.as_slice() {
                [] if log => (-10., 6., 0.), [] => (0., 1., 0.), [min, max] => (*min, *max, 0.), [min, max, offset] if log => (*min, *max, *offset),
                _ => return Err("invalid OCIO AllocationTransform vars".into()),
            };
            if min >= max { return Err("invalid OCIO allocation range".into()); }
            Op::Allocation { log, min, max, offset, inverse }
        }
        "CDLTransform" => {
            let slope = channels(y, "slope", [1.; 3], 1.)?;
            let offset = channels(y, "offset", [0.; 3], 0.)?;
            let power = channels(y, "power", [1.; 3], 1.)?;
            let saturation = number(y, "sat").or_else(|| number(y, "saturation")).unwrap_or(1.);
            let clamp = matches!(text(y, "style"), Some("Fwd" | "Rev" | "clamp" | "ASC"));
            let inverse = inverse ^ matches!(text(y, "style"), Some("Rev" | "RevNoClamp"));
            if power.iter().any(|&p| p <= 0.) || (inverse && (saturation == 0. || slope.contains(&0.))) { return Err("invalid OCIO CDLTransform parameters".into()); }
            Op::Cdl { slope, offset, power, saturation, clamp, inverse }
        }
        "GradingPrimaryTransform" => Op::Grade(Arc::new(Grade::read(y, inverse)?)),
        "GradingToneTransform" => Op::Tone(Arc::new(Tone::read(y, inverse)?)),
        "GradingRGBCurveTransform" => {
            let mut curves = Vec::with_capacity(4);
            for channel in ["red", "green", "blue", "master"] {
                let Some(value) = prop(y, channel) else { curves.push(Curve::new(vec![[0., 0.], [1., 1.]], None)?); continue; };
                let knots = values(value, "control_points")?;
                let (pairs, remainder) = knots.as_chunks::<2>();
                if !remainder.is_empty() { return Err("invalid OCIO curve control_points".into()); }
                let slopes = prop(value, "slopes").map(|_| values(value, "slopes")).transpose()?;
                curves.push(Curve::new(pairs.to_vec(), slopes)?);
            }
            let logarithmic = grading_curve_logarithmic(text(y, "style").unwrap_or("log"))?
                && prop(y, "lintolog_bypass").and_then(Yaml::as_bool) != Some(true);
            Op::Curve { curves: Arc::new(curves.try_into().ok().unwrap()), logarithmic, inverse }
        }
        "FixedFunctionTransform" => {
            let name = text(y, "style").ok_or("OCIO FixedFunctionTransform has no style")?;
            fixed(name, &values(y, "params")?, inverse, None)?
        }
        other => return Err(format!("unsupported OpenColorIO transform {other}")),
    };
    Ok(Some(op))
}

pub(super) fn grading_curve_logarithmic(style: &str) -> Result<bool> {
    match style {
        "lin" | "linear" => Ok(true),
        "log" | "video" => Ok(false),
        _ => Err(format!("unsupported OpenColorIO GradingRGBCurve style {style:?}")),
    }
}

const GRADING_SHIFT: f32 = -0.00015784985;
const GRADING_BASE: f32 = 0.18 + GRADING_SHIFT;
const GRADING_GAIN: f32 = 363.0346;
const GRADING_OFFSET: f32 = -7.;

fn grading_log(value: f32) -> f32 {
    if value < 0.0041318375 { value * GRADING_GAIN + GRADING_OFFSET }
    else { ((value + GRADING_SHIFT) / GRADING_BASE).log2() }
}

fn grading_linear(value: f32) -> f32 {
    if value < -5.5 { (value - GRADING_OFFSET) / GRADING_GAIN }
    else { value.exp2() * GRADING_BASE - GRADING_SHIFT }
}

#[derive(Clone, Copy)]
struct ToneBand {
    curves: [Option<(crate::view::ShadowCurve, bool)>; 4],
    reflect: bool,
}

pub(super) struct Tone {
    highlights: ToneBand,
    shadows: ToneBand,
    linear: bool,
    inverse: bool,
}

impl ToneBand {
    fn read(parent: &Yaml, key: &str, reflect: bool, defaults: (f32, f32)) -> Result<Self> {
        let mut band = Self { curves: [None; 4], reflect };
        let Some(y) = prop(parent, key) else { return Ok(band); };
        let rgb = channels(y, "rgb", [1.; 3], 1.)?;
        let master = number(y, "master").unwrap_or(1.);
        let start = number(y, "start").unwrap_or(defaults.0);
        let pivot = number(y, "pivot").unwrap_or(defaults.1);
        if (if reflect { pivot - start } else { start - pivot }) < 0.009999 {
            return Err(format!("invalid OCIO GradingTone {key} start or pivot"));
        }
        for (curve, amount) in band.curves.iter_mut().zip([rgb[0], rgb[1], rgb[2], master]) {
            if !(0.199999..=1.800001).contains(&amount) { return Err(format!("invalid OCIO GradingTone {key} amount")); }
            let amount = if reflect { 2. - amount } else { amount };
            if amount != 1. {
                let reversed = amount > 1.;
                let (start, pivot) = if reflect { (-start, -pivot) } else { (start, pivot) };
                *curve = Some((crate::view::ShadowCurve::new(if reversed { 2. - amount } else { amount }, start, pivot), reversed));
            }
        }
        Ok(band)
    }

    fn apply(&self, rgb: &mut [f32], inverse: bool) {
        let apply = |x: f32, curve: Option<(crate::view::ShadowCurve, bool)>| {
            let Some((curve, reversed)) = curve else { return x; };
            let t = if self.reflect { -x } else { x };
            let result = if inverse ^ reversed { curve.invert(t) } else { curve.apply(t) };
            if self.reflect { -result } else { result }
        };
        for (x, curve) in rgb.iter_mut().zip(self.curves) {
            *x = if inverse { apply(apply(*x, self.curves[3]), curve) } else { apply(apply(*x, curve), self.curves[3]) };
        }
    }
}

impl Tone {
    fn read(y: &Yaml, inverse: bool) -> Result<Self> {
        let (linear, highlights, shadows) = match text(y, "style").unwrap_or("log") {
            "log" => (false, (0.3, 1.), (0.5, 0.)),
            "video" => (false, (0.2, 1.), (0.6, 0.)),
            "lin" | "linear" => (true, (-2., 9.), (2., -7.)),
            style => return Err(format!("unsupported OCIO GradingTone style {style:?}")),
        };
        for key in ["midtones", "whites", "blacks"] {
            if let Some(band) = prop(y, key)
                && (channels(band, "rgb", [1.; 3], 1.)? != [1.; 3] || number(band, "master").unwrap_or(1.) != 1.)
            {
                return Err(format!("unsupported OpenColorIO GradingToneTransform {key} adjustment"));
            }
        }
        if number(y, "s_contrast").unwrap_or(1.) != 1. {
            return Err("unsupported OpenColorIO GradingToneTransform s_contrast adjustment".into());
        }
        Ok(Self { highlights: ToneBand::read(y, "highlights", true, highlights)?,
            shadows: ToneBand::read(y, "shadows", false, shadows)?, linear, inverse })
    }

    fn apply(&self, rgba: &mut Rgba) {
        if self.highlights.curves.iter().chain(&self.shadows.curves).all(Option::is_none) { return; }
        let rgb = &mut rgba[..3];
        if self.linear {
            for x in rgb.iter_mut() { *x = grading_log(*x); }
        }
        if self.inverse {
            self.shadows.apply(rgb, true);
            self.highlights.apply(rgb, true);
        } else {
            self.highlights.apply(rgb, false);
            self.shadows.apply(rgb, false);
        }
        for x in rgb {
            if self.linear { *x = grading_linear(*x); }
            *x = x.min(65504.);
        }
    }
}

#[derive(Clone, Copy)]
enum GradeStyle { Log, Linear, Video }

pub(super) struct Grade {
    style: GradeStyle,
    offset: [f32; 3],
    scale: [f32; 3],
    exponent: [f32; 3],
    pivot: f32,
    black: f32,
    range: f32,
    saturation: f32,
    limits: (Option<f32>, Option<f32>),
    inverse: bool,
}

impl Grade {
    fn read(y: &Yaml, inverse: bool) -> Result<Self> {
        let style = match text(y, "style").unwrap_or("log") {
            "log" => GradeStyle::Log, "lin" | "linear" => GradeStyle::Linear, "video" => GradeStyle::Video,
            value => return Err(format!("unsupported OCIO GradingPrimary style {value:?}")),
        };
        let grade = |key: &str, default: f32, add: bool| -> Result<[f32; 3]> {
            let Some(node) = prop(y, key) else { return Ok([default; 3]); };
            let channels = channels(node, "rgb", [default; 3], default)?;
            let master = number(node, "master").unwrap_or(default);
            Ok(channels.map(|value| if add { value + master } else { value * master }))
        };
        let contrast = grade("contrast", 1., false)?;
        let gamma = grade("gamma", 1., false)?;
        let pivot_node = prop(y, "pivot");
        let contrast_pivot = pivot_node.and_then(|node| number(node, "contrast"))
            .unwrap_or(if matches!(style, GradeStyle::Log) { -0.2 } else { 0.18 });
        let black = pivot_node.and_then(|node| number(node, "black")).unwrap_or(0.);
        let white = pivot_node.and_then(|node| number(node, "white")).unwrap_or(1.);
        let range = white - black;
        let saturation = number(y, "saturation").unwrap_or(1.);
        let limits = prop(y, "clamp").map_or((None, None), |value| (number(value, "black"), number(value, "white")));
        if !range.is_finite() || range < 0.009999 || limits.0.zip(limits.1).is_some_and(|(low, high)| low > high) {
            return Err("invalid OCIO GradingPrimary pivot or clamp range".into());
        }
        let nonzero = |value| if value == 0. { 1. } else { value };
        let (offset, scale, exponent, pivot) = match style {
            GradeStyle::Log => (grade("brightness", 0., true)?.map(|x| x * (6.25 / 1023.)), contrast, gamma.map(f32::recip), (contrast_pivot + 1.) * 0.5),
            GradeStyle::Linear => (grade("offset", 0., true)?, grade("exposure", 0., true)?.map(f32::exp2), contrast, 0.18 * 2.0_f32.powf(contrast_pivot)),
            GradeStyle::Video => {
                let offset = grade("offset", 0., true)?;
                let lift = grade("lift", 0., true)?;
                let gain = grade("gain", 1., false)?;
                let scale = std::array::from_fn(|i| {
                    let denominator = white / nonzero(gain[i]) + lift[i] - black;
                    if inverse { denominator / range } else { range / nonzero(denominator) }
                });
                (std::array::from_fn(|i| offset[i] + lift[i]), scale, gamma.map(f32::recip), black)
            }
        };
        if exponent.iter().any(|&value| !value.is_finite() || value <= 0.) {
            return Err("invalid OCIO GradingPrimary parameters".into());
        }
        Ok(Self { style, offset, scale, exponent, pivot, black, range, saturation, limits, inverse })
    }

    fn apply(&self, rgba: &mut Rgba) {
        let clamp = |rgba: &mut Rgba| {
            for x in &mut rgba[..3] { *x = bound(*x, self.limits.0, self.limits.1); }
        };
        if self.inverse {
            clamp(rgba);
            saturate(rgba, CDL_LUMA, if self.saturation == 0. { 1. } else { self.saturation.recip() });
        }
        let apply_power = |x, p, black, range| if p == 1. { x } else {
            power((x - black) / range, p, Negative::Mirror) * range + black
        };
        for (i, x) in rgba[..3].iter_mut().enumerate() {
            let (scale, exp, offset) = (self.scale[i], self.exponent[i], self.offset[i]);
            *x = match (self.style, self.inverse) {
                (GradeStyle::Linear, false) => apply_power((*x + offset) * scale, exp, 0., self.pivot),
                (GradeStyle::Linear, true) => apply_power(*x, exp.recip(), 0., self.pivot) / scale - offset,
                (_, false) => apply_power((*x + offset - self.pivot) * scale + self.pivot, exp, self.black, self.range),
                (style, true) => {
                    let ungraded = apply_power(*x, exp.recip(), self.black, self.range) - self.pivot;
                    let inverse_scale = match style {
                        GradeStyle::Video => scale,
                        _ if scale == 0. => 1.,
                        _ => scale.recip(),
                    };
                    ungraded * inverse_scale + self.pivot - offset
                }
            };
        }
        if !self.inverse {
            saturate(rgba, CDL_LUMA, self.saturation);
            clamp(rgba);
        }
    }
}

#[derive(Clone, Copy)]
pub(super) enum Fixed {
    RgbHsv, XyzXyY, XyzUvY, XyzLuv, Pq, Gamut([f32; 7]), Surround(f32),
    AcESRed, AcESGlow(f32, f32), AcESDarkToDim,
}

pub(super) fn fixed(style: &str, params: &[f32], inverse: bool, builtin: Option<&str>) -> Result<Op> {
    let name = style.to_ascii_lowercase();
    let reverse = name.ends_with("rev") || name.ends_with("inv");
    let inverse = inverse ^ reverse;
    let name = name.trim_end_matches("fwd").trim_end_matches("rev").trim_end_matches("inv").trim_end_matches('_');
    let function = match name {
        "rgb_to_hsv" | "rgbtohsv" => Fixed::RgbHsv,
        "xyz_to_xyy" | "xyztoxyy" => Fixed::XyzXyY,
        "xyz_to_uvy" | "xyztouvy" => Fixed::XyzUvY,
        "xyz_to_luv" | "xyztoluv" => Fixed::XyzLuv,
        "lin_to_pq" | "lintopq" => Fixed::Pq,
        "aces_gamut_comp_13" | "gamutcomp13" => Fixed::Gamut(params.try_into().map_err(|_| "OCIO ACES gamut compression requires 7 parameters")?),
        "rec2100_surround" | "rec2100surround" => Fixed::Surround(*params.first().ok_or("OCIO Rec.2100 Surround requires a gamma")?),
        "aces_red_mod_10" | "redmod10" => Fixed::AcESRed,
        "aces_glow_03" | "glow03" => Fixed::AcESGlow(0.075, 0.1),
        "aces_glow_10" | "glow10" => Fixed::AcESGlow(0.05, 0.08),
        "aces_dark_to_dim_10" | "darktodim10" => Fixed::AcESDarkToDim,
        "acesoutputtransform20" | "aces_output_transform_20" => {
            return Ok(Op::Aces2(super::aces2::from_parameters(params, builtin)?, inverse));
        }
        _ => return Err(format!("unsupported OpenColorIO FixedFunctionTransform style {style:?}")),
    };
    Ok(Op::Fixed(function, inverse))
}

impl Fixed {
    fn apply(self, rgba: &mut Rgba, inverse: bool) {
        let (a, b, c) = (rgba[0], rgba[1], rgba[2]);
        let output = match (self, inverse) {
            (Self::RgbHsv, false) => {
                let max = a.max(b).max(c);
                let range = max - a.min(b).min(c);
                let hue = if range == 0. { 0. } else if max == a { (b - c) / range } else if max == b { (c - a) / range + 2. } else { (a - b) / range + 4. };
                [hue.rem_euclid(6.) / 6., if max == 0. { 0. } else { range / max.abs() }, max]
            }
            (Self::RgbHsv, true) => {
                let h = a.rem_euclid(1.) * 6.;
                let chroma = c.abs() * b;
                let mid = chroma * (1. - ((h % 2.) - 1.).abs());
                let rgb = match (h as u8).min(5) { 0 => [chroma, mid, 0.], 1 => [mid, chroma, 0.], 2 => [0., chroma, mid], 3 => [0., mid, chroma], 4 => [mid, 0., chroma], _ => [chroma, 0., mid] };
                rgb.map(|x| x + c - chroma)
            }
            (Self::XyzXyY, false) => { let sum = a + b + c; if sum == 0. { [0., 0., b] } else { [a / sum, b / sum, b] } }
            (Self::XyzXyY, true) => if b == 0. { [0.; 3] } else { [c * a / b, c, c * (1. - a - b) / b] },
            (Self::XyzUvY, false) => xyz_to_uv(a, b, c),
            (Self::XyzUvY, true) => uv_to_xyz(a, b, c),
            (Self::XyzLuv, false) => {
                let [u, v, y] = xyz_to_uv(a, b, c);
                let l = if y > 216. / 24389. { 116. * y.cbrt() - 16. } else { 24389. / 27. * y };
                [l, 13. * l * (u - 0.197_839_83), 13. * l * (v - 0.468_336_3)]
            }
            (Self::XyzLuv, true) => if a == 0. { [0.; 3] } else { uv_to_xyz(b / (13. * a) + 0.197_839_83, c / (13. * a) + 0.468_336_3,
                if a > 8. { ((a + 16.) / 116.).powi(3) } else { a * 27. / 24389. }) },
            (Self::Pq, _) => [a, b, c].map(|x| pq(x, inverse)),
            (Self::Surround(gamma), _) => {
                let minimum = if inverse { 1e-4_f32.powf(gamma) } else { 1e-4 };
                let gamma = if inverse { gamma.recip() } else { gamma };
                let luminance = 0.2627 * a + 0.678 * b + 0.0593 * c;
                let gain = luminance.abs().max(minimum).powf(gamma - 1.);
                [a * gain, b * gain, c * gain]
            }
            (Self::AcESDarkToDim, _) => {
                let gamma = if inverse { 1.019_264_1 } else { 0.9811 };
                let y = (0.272_228_72 * a + 0.674_081_74 * b + 0.053_689_517 * c).max(1e-10);
                [a, b, c].map(|value| value * y.powf(gamma - 1.))
            }
            (Self::AcESRed, _) => [aces_red(a, b, c, inverse), b, c],
            (Self::AcESGlow(gain, middle), _) => aces_glow([a, b, c], gain, middle, inverse),
            (Self::Gamut(params), _) => {
                let achromatic = a.max(b).max(c);
                let scale = achromatic.abs();
                if scale == 0. { [0.; 3] } else {
                    let exponent = params[6];
                    std::array::from_fn(|i| {
                        let x = rgba[i];
                        let distance = (achromatic - x) / scale;
                        let (limit, threshold) = (params[i], params[i + 3]);
                        if distance < threshold { return x; }
                        let s = (limit - threshold) / ((((1. - threshold) / (limit - threshold)).powf(-exponent) - 1.).powf(exponent.recip()));
                        let delta = (distance - threshold) / s;
                        let compressed = if inverse {
                            if delta >= 1. { return x; }
                            let div = (1. - delta.powf(exponent)).powf(exponent.recip());
                            threshold + s * delta / div
                        } else { threshold + s * delta / (1. + delta.powf(exponent)).powf(exponent.recip()) };
                        achromatic - compressed * scale
                    })
                }
            }
        };
        rgba[..3].copy_from_slice(&output);
    }
}

// ACES 1.x fixed functions, following OpenColorIO's BSD-licensed reference CPU operators.
fn aces_saturation(r: f32, g: f32, b: f32) -> f32 {
    let max = r.max(g).max(b);
    (max.max(1e-10) - r.min(g).min(b).max(1e-10)) / max.max(1e-2)
}

fn aces_red(r: f32, g: f32, b: f32, inverse: bool) -> f32 {
    let hue = (1.732_050_8 * (g - b)).atan2(2. * r - (g + b));
    let u = hue * 1.697_652_7 + 2.;
    if !(0. ..4.).contains(&u) { return r; }
    let i = u as usize;
    let t = u - i as f32;
    let weight = match i {
        0 => 0.25 * t.powi(3),
        1 => 0.25 + t * (0.75 + t * (0.75 - 0.75 * t)),
        2 => 1. + t * t * (-1.5 + 0.75 * t),
        _ => 0.25 * (1. - t).powi(3),
    } * 0.18;
    if inverse {
        let min = g.min(b);
        let a = weight - 1.;
        let b = r - weight * (0.03 + min);
        let c = weight * 0.03 * min;
        (-b - (b * b - 4. * a * c).max(0.).sqrt()) / (2. * a)
    } else { r + weight * aces_saturation(r, g, b) * (0.03 - r) }
}

fn aces_glow([r, g, b]: [f32; 3], gain: f32, middle: f32, inverse: bool) -> [f32; 3] {
    let chroma = (b * (b - g) + g * (g - r) + r * (r - b)).max(0.).sqrt();
    let yc = (b + g + r + 1.75 * chroma) / 3.;
    let x = (aces_saturation(r, g, b) - 0.4) * 5.;
    let t = (1. - x.abs() * 0.5).max(0.);
    let gain = gain * (1. + (1. - t * t).copysign(x)) * 0.5;
    let adjustment = if yc >= 2. * middle { 0. }
    else if inverse {
        if yc <= (1. + gain) * middle * (2. / 3.) { -gain / (1. + gain) }
        else { gain * (middle / yc - 0.5) / (gain * 0.5 - 1.) }
    } else if yc <= middle * (2. / 3.) { gain }
    else { gain * (middle / yc - 0.5) };
    [r, g, b].map(|value| value * (1. + adjustment))
}

fn xyz_to_uv(x: f32, y: f32, z: f32) -> [f32; 3] {
    let d = x + 15. * y + 3. * z;
    if d == 0. { [0., 0., y] } else { [4. * x / d, 9. * y / d, y] }
}
fn uv_to_xyz(u: f32, v: f32, y: f32) -> [f32; 3] {
    if v == 0. { [0.; 3] } else { [9. * y * u / (4. * v), y, y * (12. - 3. * u - 20. * v) / (4. * v)] }
}

fn pq(x: f32, inverse: bool) -> f32 {
    const M1: f32 = 2610. / 16384.;
    const M2: f32 = 2523. / 32.;
    const C1: f32 = 3424. / 4096.;
    const C2: f32 = 2413. / 128.;
    const C3: f32 = 2392. / 128.;
    if inverse {
        let value = x.abs().powf(M2.recip());
        x.signum() * ((value - C1).max(0.) / (C2 - C3 * value)).powf(M1.recip()) * 100.
    } else {
        let value = (x.abs() / 100.).powf(M1);
        x.signum() * ((C1 + C2 * value) / (1. + C3 * value)).powf(M2)
    }
}
