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

fn decimate_segment(rows: &mut [(usize, KeyData)], removed: &mut [bool], ratio: f32, error_limit: f32, selected: usize) {
    const STEPS: usize = 12;
    let n = rows.len();
    let keep = (n as f32 - selected as f32 * ratio).ceil() as usize;
    if n <= 2 || n <= keep { return; }
    let center = |k: KeyData| [k.frame,k.value];
    let mut samples = Vec::<[f32; 3]>::with_capacity((n-1)*STEPS+1);
    for pair in rows.windows(2) {
        let (a,b) = (pair[0].1, pair[1].1);
        let mut pos = center(a);
        let (mut d1, mut d2, mut d3) = ([0.;2], [0.;2], [0.;2]);
        for j in 0..2 {
            let [q0,q1,q2,q3] = [pos[j],a.handle_right[j],b.handle_left[j],center(b)[j]];
            let p = 3. * (q1-q0) / STEPS as f32;
            let q = 3. * (q0-2.*q1+q2) / (STEPS*STEPS) as f32;
            let r = (q3-q0+3.*(q1-q2)) / (STEPS*STEPS*STEPS) as f32;
            d1[j] = p+q+r;
            d2[j] = 2.*q+6.*r;
            d3[j] = 6.*r;
        }
        for _ in 0..STEPS {
            samples.push([pos[0],pos[1],0.]);
            for j in 0..2 { pos[j] += d1[j]; d1[j] += d2[j]; d2[j] += d3[j]; }
        }
    }
    let [x,y] = center(rows[n-1].1);
    samples.push([x,y,0.]);
    let unit = |x: f32, y: f32| {
        let length = (x*x+y*y).sqrt();
        if length > 0. { [x/length,y/length,0.] } else { [0.;3] }
    };
    let tangents: Vec<_> = rows.iter().map(|&(_, k)| [
        unit(k.handle_left[0]-k.frame, k.handle_left[1]-k.value),
        unit(k.frame-k.handle_right[0], k.value-k.handle_right[1]),
    ]).collect();
    let mut links: Vec<_> = (0..n).map(|i| [i.saturating_sub(1), (i+1).min(n-1)]).collect();
    let mut handles = vec![[None::<[f32;2]>;2];n];
    let mut estimates = vec![[[0.;2];2];n];
    let mut queue = std::collections::BinaryHeap::new();
    let recalculate = |i: usize, links: &[[usize;2]], queue: &mut std::collections::BinaryHeap<_>, estimates: &mut [[[f32;2];2]]| {
        if i == 0 || i == n-1 { return; }
        let [left,right] = links[i];
        let coords = &samples[left*STEPS..=right*STEPS];
        if let Some(([l, r], error)) = crate::grease_pencil_curve_fit::fit_between(coords, [tangents[left][1], tangents[right][0]])
            && error < error_limit
        {
            estimates[i] = [[l[0], l[1]], [r[0], r[1]]];
            queue.push(std::cmp::Reverse((error.to_bits(),i,left,right)));
        }
    };
    let eligible = |i: usize| rows[i].1.f2 & 1 != 0;
    for i in 1..n-1 {
        if eligible(i) { recalculate(i,&links,&mut queue,&mut estimates); }
    }
    let mut count = n;
    while count > keep {
        let Some(std::cmp::Reverse((_,i,left,right))) = queue.pop() else { break; };
        if removed[i] || links[i] != [left,right] { continue; }
        let [a,b] = estimates[i];
        handles[left][1] = Some(a);
        handles[right][0] = Some(b);
        removed[i] = true;
        links[left][1] = right;
        links[right][0] = left;
        count -= 1;
        for neighbour in [left,right] {
            if eligible(neighbour) { recalculate(neighbour,&links,&mut queue,&mut estimates); }
        }
    }
    let type_changed = |ty: u8| match ty { 1 | 4 => 3, 2 => 0, value => value };
    let opposite = |ty: u8| match ty { 1 | 4 => 3, value => value };
    for ((_,key), (deleted, [a,b])) in rows.iter_mut().zip(removed.iter().zip(handles)) {
        if *deleted { continue; }
        if let Some(a) = a {
            key.handle_left = a;
            key.handle_left_type = type_changed(key.handle_left_type);
            key.handle_right_type = opposite(key.handle_right_type);
        }
        if let Some(b) = b {
            key.handle_right = b;
            key.handle_right_type = type_changed(key.handle_right_type);
            key.handle_left_type = opposite(key.handle_left_type);
        }
    }
}

impl NativeEngine {
    pub fn fcurve_decimate_selection(&mut self, curve: Handle, ratio: f32, error_limit: f32) -> Result<bool> {
        let raw = self.value(curve)?;
        if raw.ptr("bezt") == 0 { return Ok(true); }
        let data = ba_blend::rig::driver_curve(raw).ok_or_else(|| ShimError::invalid("invalid F-Curve"))?;
        let mut rows: Vec<_> = decoded_keys(Some(raw), &data).enumerate().collect();
        let len = rows.len();
        for i in 0..len {
            let (before,after) = (i.checked_sub(1).map(|j| rows[j].1), rows.get(i+1).map(|p| p.1));
            let key = &mut rows[i].1;
            if key.interpolation != 1 { continue; }
            key.interpolation = 2;
            key.handle_left_type = 0;
            key.handle_right_type = 0;
            if let Some(a) = before { key.handle_left = [key.frame+(a.frame-key.frame)/3., key.value+(a.value-key.value)/3.]; }
            if let Some(b) = after { key.handle_right = [key.frame+(b.frame-key.frame)/3., key.value+(b.value-key.value)/3.]; }
        }
        let selected = |k: &&(usize,KeyData)| k.1.interpolation == 2 && k.1.f2 & 1 != 0;
        let mut removed = vec![false;len];
        let mut scan = 0;
        while let Some(i) = rows[scan..].iter().position(|k| selected(&k)) {
            let start = scan+i;
            let end = start + rows[start..].iter().take_while(selected).count();
            let from = if start > 0 && rows[start-1].1.interpolation == 2 {start-1} else {start};
            let to = if end < len && rows[end].1.interpolation == 2 {end+1} else {end};
            decimate_segment(&mut rows[from..to], &mut removed[from..to], ratio, error_limit, end-start);
            scan = end;
        }
        let supported = rows.iter().all(|(_,k)| k.interpolation == 2);
        rows.retain(|(i,_)| !removed[*i]);
        self.editor_write_keys(curve, &rows)?;
        self.editor_recalculate_handles(curve)?;
        Ok(supported)
    }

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
