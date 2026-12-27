// SPDX-License-Identifier: BSD-3-Clause
// Adapted from OpenColorIO's ACES2 transform, Copyright Contributors to the OpenColorIO Project.
use super::{Result, archive_member, lut::REFERENCE};
use std::sync::{Arc, LazyLock, Mutex};

type Triple = [f32; 3];
const HUES: usize = 362;
const RESPONSE_OFFSET: f32 = 27.13;

#[derive(Clone, Copy)]
struct Appearance {
    to_cone: [Triple; 3],
    from_cone: [Triple; 3],
    to_aab: [Triple; 3],
    from_aab: [Triple; 3],
    luminance_factor: f32,
    exponent: f32,
    inverse_exponent: f32,
    response_white: f32,
    inverse_response_white: f32,
}

pub(super) struct Aces2 {
    parameters: [f32; 9],
    input: Appearance,
    output: Appearance,
    reference_luminance: f32,
    tone_gamma: f32,
    toe: f32,
    tone_shoulder: f32,
    tone_scale: f32,
    inverse_limit: f32,
    max_j: f32,
    gamma_inverse: f32,
    saturation: f32,
    saturation_threshold: f32,
    compression: f32,
    chroma_scale: f32,
    mid_j: f32,
    focus_distance: f32,
    lower_gamma_inverse: f32,
    reach: [f32; HUES],
    hues: [f32; HUES],
    cusps: [Triple; HUES],
}

pub(super) fn from_parameters(parameters: &[f32], preferred: Option<&str>) -> Result<Arc<Aces2>> {
    if parameters.len() != 9 || parameters.iter().any(|value| !value.is_finite()) {
        return Err("OpenColorIO ACES 2 output transform requires 9 finite parameters".into());
    }
    static TABLES: LazyLock<Mutex<Vec<Arc<Aces2>>>> = LazyLock::new(|| Mutex::new(Vec::new()));
    let mut tables = TABLES.lock().unwrap_or_else(|e| e.into_inner());
    let matches = |table: &Aces2| table.parameters.iter().zip(parameters).all(|(a, b)| a == b);
    if let Some(table) = tables.iter().find(|table| matches(table)) { return Ok(Arc::clone(table)); }
    let load = |id: &str| archive_member(REFERENCE, &format!("aces2/{id}.bin"), 8192).and_then(|data| Aces2::read(&data));
    if let Some(preferred) = preferred
        && let Ok(table) = load(preferred)
        && matches(&table)
    {
        let table = Arc::new(table);
        tables.push(Arc::clone(&table));
        return Ok(table);
    }
    for id in 29..60 {
        let table = load(id.to_string().as_str())?;
        if matches(&table) {
            let table = Arc::new(table);
            tables.push(Arc::clone(&table));
            return Ok(table);
        }
    }
    Err(format!("unsupported OpenColorIO ACESOutputTransform20 primaries or peak: {parameters:?}"))
}

impl Aces2 {
    fn read(bytes: &[u8]) -> Result<Self> {
        if bytes.len() != 4 * (9 + 2 * 41 + 15 + HUES * 5) {
            return Err("invalid ACES 2 parameter table length".into());
        }
        let mut values = bytes.as_chunks::<4>().0.iter().map(|v| f32::from_le_bytes(*v));
        fn take<const N: usize>(values: &mut impl Iterator<Item = f32>) -> [f32; N] {
            std::array::from_fn(|_| values.next().unwrap())
        }
        fn model(values: &mut impl Iterator<Item = f32>) -> Appearance {
            let to_cone = std::array::from_fn(|_| take(values));
            let from_cone = std::array::from_fn(|_| take(values));
            let to_aab = std::array::from_fn(|_| take(values));
            let from_aab = std::array::from_fn(|_| take(values));
            let [luminance_factor, exponent, inverse_exponent, response_white, inverse_response_white] = take(values);
            Appearance { to_cone, from_cone, to_aab, from_aab, luminance_factor, exponent, inverse_exponent, response_white, inverse_response_white }
        }
        let parameters = take(&mut values);
        let input = model(&mut values);
        let output = model(&mut values);
        let [reference_luminance, tone_gamma, toe, tone_shoulder, tone_scale, inverse_limit,
            max_j, gamma_inverse, saturation, saturation_threshold, compression, chroma_scale,
            mid_j, focus_distance, lower_gamma_inverse] = take(&mut values);
        let reach = take(&mut values);
        let hues = take(&mut values);
        let cusps = std::array::from_fn(|_| take(&mut values));
        Ok(Self { parameters, input, output, reference_luminance, tone_gamma, toe, tone_shoulder, tone_scale,
            inverse_limit, max_j, gamma_inverse, saturation, saturation_threshold, compression,
            chroma_scale, mid_j, focus_distance, lower_gamma_inverse, reach, hues, cusps })
    }

    fn tone(&self, value: f32, inverse: bool) -> f32 {
        if inverse {
            let z = (value / self.reference_luminance).clamp(0., self.inverse_limit);
            let f = 0.5 * (z + (z * (z + 4. * self.toe)).sqrt());
            if f == 0. { return 0.; }
            self.tone_shoulder / ((self.tone_scale / f).powf(self.tone_gamma.recip()) - 1.)
        } else {
            let f = self.tone_scale * (value / (value + self.tone_shoulder)).powf(self.tone_gamma);
            (f * f / (f + self.toe)).max(0.) * self.reference_luminance
        }
    }

    fn reach(&self, hue: f32) -> f32 {
        let i = (hue as usize).min(359);
        lerp(self.reach[i + 1], self.reach[i + 2], hue - i as f32)
    }

    fn chroma(&self, value: Triple, tone_j: f32, reach: f32, (s, c): (f32, f32), inverse: bool) -> Triple {
        let [j, m, hue] = value;
        if m == 0. { return [tone_j, m, hue]; }
        let c2 = 2. * c * c - 1.;
        let s2 = 2. * c * s;
        let c3 = (4. * c * c - 3.) * c;
        let s3 = (3. - 4. * s * s) * s;
        let norm = (11.34072*c + 16.46899*c2 + 7.88380*c3 + 14.66441*s - 6.37224*s2 + 9.19364*s3 + 77.12896) * self.chroma_scale;
        let normalized_j = if inverse { j } else { tone_j } / self.max_j;
        let shadow = (1. - normalized_j).max(0.);
        let limit = normalized_j.powf(self.gamma_inverse) * reach / norm;
        let ratio = if inverse { j / tone_j } else { tone_j / j };
        let a = shadow * self.saturation;
        let b = (normalized_j * normalized_j + self.saturation_threshold).sqrt();
        let m = if inverse {
            let m = toe(m / norm, limit, normalized_j * self.compression, shadow, true);
            (limit - toe(limit - m, limit - 0.001, a, b, true)) * norm * ratio.powf(-self.gamma_inverse)
        } else {
            let m = m * ratio.powf(self.gamma_inverse) / norm;
            let m = limit - toe(limit - m, limit - 0.001, a, b, false);
            toe(m, limit, normalized_j * self.compression, shadow, false) * norm
        };
        [tone_j, m, hue]
    }

    fn gamut(&self, value: Triple, reach: f32, inverse: bool) -> Triple {
        let [j, m, hue] = value;
        if j <= 0. { return [0., 0., hue]; }
        if m <= 0. || j > self.max_j { return [j, 0., hue]; }
        let i = self.hues.partition_point(|&h| h < hue).clamp(1, HUES - 1);
        let t = (hue - self.hues[i-1]) / (self.hues[i] - self.hues[i-1]);
        let [cusp_j, cusp_m, upper_gamma]: Triple = std::array::from_fn(|ch| lerp(self.cusps[i-1][ch], self.cusps[i][ch], t));
        let focus = lerp(cusp_j, self.mid_j, (1.3 - cusp_j / self.max_j).min(1.));
        let threshold = lerp(cusp_j, self.max_j, 0.3);
        let remap = |jx: f32| {
            let mut gain = self.max_j * self.focus_distance;
            if jx > threshold { gain *= 1. + ((self.max_j - threshold) / (self.max_j - jx).max(0.0001)).log10().powi(2); }
            let intercept = intersection(j, m, focus, self.max_j, gain);
            let direction = if intercept < focus { intercept } else { self.max_j - intercept };
            let slope = direction * (intercept - focus) / (focus * gain);
            let cusp_intercept = intersection(cusp_j, cusp_m, focus, self.max_j, gain);
            let lower = boundary(intercept, slope, self.lower_gamma_inverse, cusp_j, cusp_m, cusp_intercept);
            let upper = boundary(self.max_j - intercept, -slope, upper_gamma, self.max_j - cusp_j, cusp_m, self.max_j - cusp_intercept);
            let smoothing = 0.12 * cusp_m;
            let smooth = (smoothing - (lower - upper).abs()).max(0.) / smoothing;
            let limit = lower.min(upper) - smooth.powi(3) * smoothing / 6.;
            if limit <= 0. { return [j, 0., hue]; }
            let reach_boundary = boundary(intercept, slope, self.gamma_inverse, self.max_j, reach, self.max_j);
            let proportion = (limit / reach_boundary).max(0.75);
            let threshold = proportion * limit;
            let mapped = if m <= threshold || proportion >= 1. { m } else {
                let reachable = reach_boundary - threshold;
                let scale = reachable / (reachable / (limit - threshold) - 1.);
                let d = (m - threshold) / scale;
                threshold + if inverse { if d >= 1. { scale } else { scale * d / (1. - d) } } else { scale * d / (1. + d) }
            };
            [intercept + mapped * slope, mapped, hue]
        };
        remap(if inverse && j > threshold { remap(j)[0] } else { j })
    }

    pub(super) fn apply(&self, rgb: Triple, inverse: bool) -> Triple {
        if inverse {
            let jmh = self.output.to_jmh(rgb);
            let reach = self.reach(jmh[2]);
            let direction = jmh[2].to_radians().sin_cos();
            let uncompressed = self.gamut(jmh, reach, true);
            let j = uncompressed[0];
            let scene_j = self.input.y_to_j(self.tone(self.input.a_to_y((j / 100.).powf(self.input.inverse_exponent)), true));
            self.input.from_jmh(self.chroma(uncompressed, scene_j, reach, direction, true), direction)
        } else {
            let aab = self.input.to_aab(rgb);
            if aab[0] <= 0. { return [0.; 3]; }
            let jmh = self.input.aab_to_jmh(aab);
            let reach = self.reach(jmh[2]);
            let direction = jmh[2].to_radians().sin_cos();
            let j = self.input.y_to_j(self.tone(self.input.a_to_y(aab[0]), false));
            self.output.from_jmh(self.gamut(self.chroma(jmh, j, reach, direction, false), reach, false), direction)
        }
    }
}

fn matrix(m: [Triple; 3], [r,g,b]: Triple) -> Triple { m.map(|row| r * row[0] + g * row[1] + b * row[2]) }
fn response(value: f32, inverse: bool) -> f32 {
    let value_abs = value.abs();
    let result = if inverse {
        let a = value_abs.min(0.99);
        (RESPONSE_OFFSET * a / (1. - a)).powf(1. / 0.42)
    } else {
        let a = value_abs.powf(0.42);
        a / (RESPONSE_OFFSET + a)
    };
    result.copysign(value)
}

impl Appearance {
    fn to_aab(self, rgb: Triple) -> Triple { matrix(self.to_aab, matrix(self.to_cone, rgb).map(|value| response(value, false))) }
    fn aab_to_jmh(self, [a, u, v]: Triple) -> Triple {
        if a <= 0. { [0.; 3] } else { [100. * a.powf(self.exponent), (u * u + v * v).sqrt(), v.atan2(u).to_degrees().rem_euclid(360.)] }
    }
    fn to_jmh(self, rgb: Triple) -> Triple { self.aab_to_jmh(self.to_aab(rgb)) }
    fn from_jmh(self, [j, m, _]: Triple, (s, c): (f32, f32)) -> Triple {
        let aab = [(j / 100.).powf(self.inverse_exponent), m * c, m * s];
        matrix(self.from_cone, matrix(self.from_aab, aab).map(|value| response(value, true)))
    }
    fn a_to_y(self, a: f32) -> f32 { response(self.response_white * a, true) / self.luminance_factor }
    fn y_to_j(self, y: f32) -> f32 { 100. * (response(y * self.luminance_factor, false) * self.inverse_response_white).powf(self.exponent) }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 { a + (b - a) * t }
fn boundary(intercept: f32, slope: f32, inverse_gamma: f32, j_max: f32, m_max: f32, reference: f32) -> f32 {
    reference * (intercept / reference).powf(inverse_gamma) * m_max / (j_max - slope * m_max)
}
fn intersection(j: f32, m: f32, focus: f32, max: f32, gain: f32) -> f32 {
    let m = m / gain;
    let a = m / focus;
    if j < focus {
        let b = 1. - m;
        2. * j / (b + (b * b + 4. * a * j).sqrt())
    } else {
        let b = -(1. + m + max * a);
        let c = max * m + j;
        -2. * c / (b - (b * b - 4. * a * c).sqrt())
    }
}
fn toe(x: f32, limit: f32, k1: f32, k2: f32, inverse: bool) -> f32 {
    if x > limit { return x; }
    let k2 = k2.max(0.001);
    let k1 = (k1 * k1 + k2 * k2).sqrt();
    let k3 = (limit + k1) / (limit + k2);
    if inverse { x * (x + k1) / (k3 * (x + k2)) }
    else {
        let b = k3 * x - k1;
        0.5 * (b + (b * b + 4. * k2 * k3 * x).sqrt())
    }
}

#[cfg(test)]
mod tests {
    use super::{Triple, super::lut};

    #[test]
    fn aces2_output_matches_ocio_reference() {
        const PREFIX: &str = "ACES-OUTPUT - ACES2065-1_to_CIE-XYZ-D65 - ";
        // OpenColorIO 2.6 CPU results for neutral, negative and saturated input.
        let input = [[0.18; 3], [1.2, -0.1, 0.03], [0.1, 3., 0.3]];
        let profiles = [
            ("SDR-100nit-REC709_2.0",
                [[0.09504486, 0.09999929, 0.10890505], [0.425402, 0.22457518, 0.06710045], [0.36338705, 0.66309536, 0.3174718]],
                [[0.18; 3], [0.96443069, 0.12384678, 0.06069940], [0.67476642, 2.6720116, 0.3801145]]),
            ("HDR-4000nit-REC2020_2.0",
                [[0.15990658, 0.16824208, 0.1832254], [1.4042213, 0.58865917, 0.04973445], [0.77728063, 3.4151556, 0.47223574]],
                [[0.18; 3], [1.2298908, 0.082660995, 0.030855276], [0.60417914, 3.025319, 0.29948276]]),
        ];
        for (name, displayed, restored) in profiles {
            let style = format!("{PREFIX}{name}");
            for (inverse, from, to, epsilon) in [(false, input, displayed, 0.0005), (true, displayed, restored, 0.002)] {
                let ops = lut::builtin(&style, inverse).unwrap();
                for ([r, g, b], expected) in from.into_iter().zip(to) {
                    let mut rgba = [r, g, b, 0.37];
                    for op in &ops { op.apply(&mut rgba); }
                    let actual: Triple = [rgba[0], rgba[1], rgba[2]];
                    for (actual, reference) in actual.into_iter().zip(expected) {
                        assert!((actual - reference).abs() <= epsilon, "{name} {inverse}: {actual} != {reference}");
                    }
                    assert_eq!(rgba[3], 0.37);
                }
            }
        }
    }
}
