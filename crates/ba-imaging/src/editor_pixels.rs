//! ImBuf's bottom-up RGBA operations used by the image editor.

use glam::Vec4;

pub fn flip(rgba: &mut [f32], width: usize, horizontal: bool, vertical: bool) {
    let (pixels, _) = rgba.as_chunks_mut::<4>();
    if horizontal {
        for row in pixels.chunks_exact_mut(width) { row.reverse(); }
    }
    if vertical {
        let height = pixels.len() / width;
        let (lower, upper) = pixels.split_at_mut(height.div_euclid(2) * width);
        for (a, b) in lower.chunks_exact_mut(width).zip(upper.rchunks_exact_mut(width)) {
            a.swap_with_slice(b);
        }
    }
}

pub fn rotate_quarter(rgba: &[f32], width: usize, clockwise: bool) -> Vec<f32> {
    let (src, _) = rgba.as_chunks::<4>();
    let height = src.len() / width;
    let mut dst = vec![0.; rgba.len()];
    let (output, _) = dst.as_chunks_mut::<4>();
    for (y, row) in src.chunks_exact(width).enumerate() {
        for (x, &pixel) in row.iter().enumerate() {
            let i = if clockwise { (width - 1 - x) * height + y } else { x * height + height - 1 - y };
            output[i] = pixel;
        }
    }
    dst
}

#[derive(Clone, Copy)]
enum Tap {
    First,
    Mix { a: usize, b: usize, fraction: f32 },
    Box { start: usize, end: usize, before: f32, after: f32, inverse: f32, bound: usize },
}

impl Tap {
    fn bounds(self) -> (usize, usize) {
        match self {
            Self::First => (0, 0),
            Self::Mix { a, b, .. } => (a.min(b), a.max(b)),
            Self::Box { start, end, bound, .. } => (start.saturating_sub(1).min(bound), end.min(bound)),
        }
    }

    #[inline]
    fn sample(self, read: impl Fn(usize) -> Vec4) -> Vec4 {
        match self {
            Self::First => read(0),
            Self::Mix { a, b, fraction } => {
                let (a, b) = (read(a), read(b));
                a + (b - a) * fraction
            }
            Self::Box { start, end, before, after, inverse, bound } => {
                let mut sum = if start == 0 { Vec4::ZERO } else { -read((start - 1).min(bound)) * before };
                for i in start..end { sum += read(i.min(bound)); }
                (sum + read(end.min(bound)) * after) * inverse
            }
        }
    }
}

fn axis_taps(n: usize, m: usize) -> Vec<Tap> {
    if n == 1 {
        vec![Tap::First; m]
    } else if m < n {
        let step = (n as f32 - 0.01) / m as f32;
        let inverse = step.recip();
        let (mut sample, mut src) = (0., 0);
        (0..m).map(|_| {
            let (start, before) = (src, sample);
            sample += step;
            while sample >= 1. {
                sample -= 1.;
                src += 1;
            }
            let tap = Tap::Box { start, end: src, before, after: sample, inverse, bound: n - 1 };
            src += 1;
            sample -= 1.;
            tap
        }).collect()
    } else {
        let step = (n as f32 - 0.001) / m as f32;
        let mut sample = -0.5 + step * 0.5;
        let (mut src, mut a, mut b) = (0, 0, 1);
        (0..m).map(|_| {
            if sample >= 1. {
                sample -= 1.;
                src += 1;
                a = b;
                // ImBuf's two-pixel expansion never advances its source pointer.
                b = if n == 2 { 0 } else { (src + 1).min(n - 1) };
            }
            let tap = Tap::Mix { a, b, fraction: sample.max(0.) };
            sample += step;
            tap
        }).collect()
    }
}

/// ImBuf scales X before Y, rounding byte channels after each pass.
pub fn resize_box(rgba: &[f32], old: [usize; 2], new: [usize; 2], byte: bool) -> Option<Vec<f32>> {
    use rayon::prelude::*;

    let [w, h] = old;
    let [nw, nh] = new;
    let len = nw.checked_mul(nh)?.checked_mul(4)?;
    let mut dst = Vec::new();
    dst.try_reserve_exact(len).ok()?;
    dst.resize(len, 0.);
    let src = rgba.as_chunks::<4>().0;
    let out = dst.as_chunks_mut::<4>().0;
    let x_taps = axis_taps(w, nw);
    let y_taps = axis_taps(h, nh);
    let scale = if byte { 255. } else { 1. };
    let round = |v: Vec4| {
        let low = v.floor();
        low + Vec4::select((v - low).cmpge(Vec4::splat(0.5)), Vec4::ONE, Vec4::ZERO)
    };
    // Keep only the source rows needed by the current output band so the
    // intermediate stays in the thread's cache.
    let rows = ((1 << 16) / nw).clamp(1, 64);
    let band = |mid: &mut Vec<Vec4>, (i, dst): (usize, &mut [[f32; 4]])| -> Result<(), ()> {
        let start = i * rows;
        let taps = &y_taps[start..start + dst.len() / nw];
        let (first, last) = taps.iter().map(|t| t.bounds())
            .fold((usize::MAX, 0), |(a, b), (s, e)| (a.min(s), b.max(e)));
        let count = (last - first + 1).checked_mul(nw).ok_or(())?;
        mid.clear();
        mid.try_reserve_exact(count).map_err(|_| ())?;
        for y in first..=last {
            let row = &src[y * w..][..w];
            mid.extend(x_taps.iter().map(|&tap| {
                let v = tap.sample(|i| Vec4::from_array(row[i]) * scale);
                if byte { round(v) } else { v }
            }));
        }
        for (&tap, row) in taps.iter().zip(dst.chunks_exact_mut(nw)) {
            for (x, p) in row.iter_mut().enumerate() {
                let v = tap.sample(|y| mid[(y - first) * nw + x]);
                *p = if byte { round(v) / 255. } else { v }.to_array();
            }
        }
        Ok(())
    };
    if len >= 1 << 20 {
        out.par_chunks_mut(rows * nw).enumerate().try_for_each_init(Vec::new, band).ok()?;
    } else {
        let mut mid = Vec::new();
        for part in out.chunks_mut(rows * nw).enumerate() { band(&mut mid, part).ok()?; }
    }
    Some(dst)
}

#[cfg(test)]
mod tests {
    #[test]
    fn two_pixel_box_enlargement_uses_imbufs_last_tap() {
        let out = super::resize_box(&[0., 0., 0., 1., 1., 0., 0., 1.], [2, 1], [4, 1], true).unwrap();
        let red: Vec<_> = out.as_chunks::<4>().0.iter().map(|p| (p[0] * 255.).round() as u8).collect();
        assert_eq!(red, [0, 64, 191, 191]);
    }

    #[test]
    fn clockwise_rotation_keeps_blender_row_order() {
        let rgba: Vec<_> = (1..=6).flat_map(|n| [n as f32, 0., 0., 1.]).collect();
        let rotated = super::rotate_quarter(&rgba, 3, true);
        assert_eq!(rotated.chunks_exact(4).map(|p| p[0]).collect::<Vec<_>>(), [3., 6., 2., 5., 1., 4.]);
    }
}
