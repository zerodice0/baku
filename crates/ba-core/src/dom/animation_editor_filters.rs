use super::*;

pub enum KeyFilter {
    Gaussian { kernel: Vec<f64>, blend: f32 },
    Butterworth { coefficients: Vec<[f64; 3]>, rate: usize, blend: f32, edge_blend: usize },
}

impl KeyFilter {
    pub fn gaussian(width: usize, sigma: f32, blend: f32) -> Self {
        let var = 2. * f64::from(sigma).powi(2);
        let mut kernel: Vec<_> = (0..=width).map(|i| (-(i as f64 / width as f64).powi(2) / var).exp()).collect();
        let sum = 1. + 2. * kernel[1..].iter().sum::<f64>();
        for weight in &mut kernel { *weight /= sum; }
        Self::Gaussian { kernel, blend }
    }

    pub fn butterworth(order: usize, rate: usize, cutoff: f32, fps: f32, blend: f32, edge_blend: usize) -> Result<Self> {
        let frequency = fps * rate as f32;
        if !frequency.is_finite() || frequency <= 0. { return Err(ShimError::invalid("invalid scene sample frequency")); }
        let cutoff = cutoff.min(frequency / 2.);
        let a = (std::f64::consts::PI * f64::from(cutoff) / f64::from(frequency)).tan();
        let coefficients = (0..order).map(|i| {
            let term = 2. * a * (std::f64::consts::PI * (2. * i as f64 + 1.) / (4. * order as f64)).sin();
            let a2 = a * a;
            let s = a2 + term + 1.;
            [a2 / s, 2. * (1. - a2) / s, -(a2 - term + 1.) / s]
        }).collect();
        Ok(Self::Butterworth { coefficients, rate, blend, edge_blend })
    }
}

fn lerp(a: f32, b: f32, t: f32) -> f32 { a * (1. - t) + b * t }

fn samples(data: &ba_blend::rig::FCurve, start: f32, count: usize, rate: usize) -> Result<Vec<f32>> {
    let mut values = Vec::new();
    values.try_reserve_exact(count).map_err(|_| ShimError::range("FCurve filter sample buffer"))?;
    for i in 0..count {
        let frame = start + i as f32 / rate as f32;
        let v = ba_anim::fcurve::evaluate(data, frame).map_err(|error| ShimError::value(error.to_string()))?;
        values.push(v);
    }
    Ok(values)
}

fn move_value(k: &mut KeyData, value: f32) {
    let shift = value - k.value;
    k.value = value;
    k.handle_left[1] += shift;
    k.handle_right[1] += shift;
}

fn gaussian_pass(data: &ba_blend::rig::FCurve, points: &mut [(usize, KeyData)], weights: &[f64], blend: f32) -> Result<()> {
    let width = weights.len() - 1;
    let first = points[0].1.frame;
    let span = (points.last().unwrap().1.frame - first).max(0.) as usize;
    let count = span.checked_add(2 * width + 1).ok_or_else(|| ShimError::range("Gaussian filter sample count"))?;
    let samples = samples(data, first - width as f32, count, 1)?;
    let filtered_at = |i: usize| -> f32 {
        if i < width || i >= count - width { return samples[i]; }
        let mut f = f64::from(samples[i]) * weights[0];
        for (delta, &w) in weights.iter().enumerate().skip(1) {
            f += f64::from(samples[i + delta]) * w;
            f += f64::from(samples[i - delta]) * w;
        }
        f as f32
    };
    for (_, key) in points {
        let sample = key.frame - first + width as f32;
        let index = (sample.round() as usize).min(count - 1);
        let nearest = filtered_at(index);
        let value = lerp(key.value, nearest, blend);
        move_value(key, value);
    }
    Ok(())
}

fn butterworth_pass(data: &ba_blend::rig::FCurve, points: &mut [(usize, KeyData)], coeff: &[[f64; 3]], rate: usize, blend: f32, edge: usize) -> Result<()> {
    let order = coeff.len();
    let first = points[0].1.frame;
    let span = (points.last().unwrap().1.frame - first).max(0.) as usize;
    let count = span.checked_add(2 * order + 1).and_then(|n| n.checked_mul(rate)).and_then(|n| n.checked_add(60))
        .ok_or_else(|| ShimError::range("Butterworth filter sample count"))?;
    let samples = samples(data, first - order as f32, count, rate)?;
    let mut filtered = Vec::new();
    filtered.try_reserve_exact(count).map_err(|_| ShimError::range("Butterworth filter buffer"))?;
    let mut state = vec![[0.0; 2]; order];
    let pass = |mut x: f64, state: &mut [[f64; 2]]| {
        for (&[a,d1,d2], w) in coeff.iter().zip(state) {
            let w0 = d1 * w[0] + d2 * w[1] + x;
            x = a * (w0 + 2. * w[0] + w[1]);
            *w = [w0, w[0]];
        }
        x as f32
    };
    let offset = samples[0];
    filtered.extend(samples.iter().map(|&s| pass(f64::from(s - offset), &mut state) + offset));
    state.fill([0.; 2]);
    let offset = *filtered.last().unwrap();
    for v in filtered.iter_mut().rev() { *v = pass(f64::from(*v - offset), &mut state) + offset; }

    let begin = order * rate;
    let end = (span + order) * rate;
    let edge = edge.min((end - begin) / 2);
    let point_count = points.len();
    for (i, (_, key)) in points.iter_mut().enumerate() {
        let index = (((key.frame - first + order as f32) * rate as f32).round() as usize).min(count - 1);
        let mut smoothed = filtered[index];
        if edge != 0 {
            let blend_index = if i < point_count / 2 { i } else { point_count - i - 1 };
            let strength = (blend_index as f32 / edge as f32).min(1.);
            let boundary = if index <= begin + edge {
                let j = index.saturating_sub(begin) as f32;
                let a = samples[begin] + (samples[begin] - samples[begin - 1]) * j;
                let b = filtered[begin + edge] + (filtered[begin + edge - 1] - filtered[begin + edge]) * (edge as f32 - j);
                lerp(a, b, (j / edge as f32).clamp(0., 1.))
            } else if index >= end - edge {
                let j = end as f32 - index as f32;
                let a = samples[end] + (samples[end] - samples[end + 1]) * j;
                let b = filtered[end - edge] + (filtered[end - edge] - filtered[end - edge - 1]) * (edge as f32 - j);
                lerp(a, b, (j / edge as f32).clamp(0., 1.))
            } else { 0. };
            smoothed = lerp(boundary, smoothed, strength);
        }
        move_value(key, lerp(samples[index], smoothed, blend));
    }
    Ok(())
}

impl NativeEngine {
    pub fn fcurve_smooth_selection(&mut self, curve: Handle, filter: &KeyFilter) -> Result<()> {
        let raw = self.value(curve)?;
        if !raw.array("bezt").take(raw.int("totvert").max(0) as usize).any(|k| k.int("f2") & 1 != 0) {
            return Ok(());
        }
        let mut data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut rows: Vec<_> = decoded_keys(Some(raw), &data).enumerate().collect();
        let mut start = 0;
        let selected = |p: &(usize, KeyData)| p.1.f2 & 1 != 0;
        while let Some(next) = rows[start..].iter().position(selected) {
            start += next;
            let end = start + rows[start..].iter().take_while(|k| selected(k)).count();
            match filter {
                KeyFilter::Gaussian { kernel, blend } => gaussian_pass(&data, &mut rows[start..end], kernel, *blend)?,
                KeyFilter::Butterworth { coefficients, rate, blend, edge_blend } => {
                    butterworth_pass(&data, &mut rows[start..end], coefficients, *rate, *blend, *edge_blend)?;
                }
            }
            for &(i, key) in &rows[start..end] {
                let sampled = &mut data.keyframes[i];
                sampled.value = key.value;
                sampled.handle_left = key.handle_left;
                sampled.handle_right = key.handle_right;
            }
            start = end;
        }
        self.editor_write_keys(curve, &rows)?;
        self.editor_recalculate_handles(curve)
    }
}
