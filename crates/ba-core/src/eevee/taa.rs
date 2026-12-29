use glam::{Vec2,Vec4};
use rayon::prelude::*;
use std::{f32::consts::TAU, sync::LazyLock};

#[derive(Clone)]
pub(super) struct Sample {
    pub offset: Vec2,
    pub(super) taps: Vec<(isize, isize, f32)>,
    pub weight: f32,
}

pub(super) fn samples(samples: u32) -> &'static [Sample] {
    fn table(count: usize) -> Vec<Sample> { jitter(count).into_iter().map(Sample::new).collect() }
    static TABLE: [LazyLock<Vec<Sample>>; 5] = [
        LazyLock::new(|| table(5)), LazyLock::new(|| table(8)), LazyLock::new(|| table(11)),
        LazyLock::new(|| table(16)), LazyLock::new(|| table(32)),
    ];
    &TABLE[match samples {
        0 => return &[],
        1 => {
            static CENTER: LazyLock<[Sample; 1]> = LazyLock::new(|| [Sample::new(Vec2::ZERO)]);
            return &*CENTER;
        }
        2..=5 => 0,
        6..=8 => 1,
        9..=11 => 2,
        12..=16 => 3,
        _ => 4,
    }]
}

/// EEVEE's film filter: each render sample is jittered and gathered from the
/// neighbouring render pixels with a Gaussian fitted to Blackman-Harris.
pub(super) fn eevee(count: u32, radius: f32, first: u32, total: u32) -> Vec<Sample> {
    let radius = if total <= 1 { 0. } else { radius.clamp(0., 100.) };
    (first+1..=first+count.max(1)).map(|i| {
        let halton = |base: u64, offset: f64| {
            let (mut n, mut factor, mut value) = (u64::from(i), 1. / base as f64, 0.);
            while n != 0 {
                value += (n % base) as f64 * factor;
                n /= base;
                factor /= base as f64;
            }
            (value + offset).rem_euclid(1. - 1e-10) as f32
        };
        let (u, v) = (halton(2, 0.5), halton(3, 2. / 3.));
        let jitter = if radius < std::f32::consts::FRAC_1_SQRT_2 {
            let (sin, cos) = (v * TAU).sin_cos();
            Vec2::new(cos, sin) * u.sqrt() * 0.5 * radius
        } else { Vec2::new(u, v) - Vec2::splat(0.5) };
        let mut taps = if radius < 0.01 { vec![(0, 0, 1.)] } else {
            let reach = radius.ceil() as isize;
            let fit = -0.5 / (0.284_f32 * 0.284) / (radius * radius);
            (-reach..=reach).flat_map(|y| (-reach..=reach).map(move |x| (x, y)))
                .filter_map(|(x, y)| {
                    let distance = (Vec2::new(x as f32, y as f32) - jitter).length_squared();
                    (distance < radius * radius).then(|| (x, -y, (distance * fit).exp()))
                }).collect()
        };
        let weight = taps.iter().map(|tap| tap.2).sum();
        // The film gathers the closest tap first, including for ID passes.
        let mut nearest = 0;
        for i in 1..taps.len() {
            if taps[i].2 > taps[nearest].2 { nearest = i; }
        }
        if nearest != 0 { taps.swap(0,nearest); }
        Sample { offset: jitter * Vec2::new(-1., 1.), taps, weight }
    }).collect()
}

/// The render sample and film tap that EEVEE's data passes end on.
pub(super) fn data_tap(samples: &[Sample]) -> (u32, (isize, isize)) {
    // A sample replaces the data when its closest tap beats the weight held in
    // one of two ping-ponged buffers. A rejected sample leaves its output buffer
    // untouched, so the two buffers interleave instead of keeping one minimum.
    let mut held = [0.0_f32; 2];
    let mut chosen = (0, (0, 0));
    for (index, sample) in samples.iter().enumerate() {
        let (mut tap, mut weight) = ((0, 0), 0.);
        for &(x, y, w) in &sample.taps {
            if w > weight { (tap, weight) = ((x, y), w); }
        }
        if weight > if index == 0 { 0. } else { held[index % 2] } {
            held[(index + 1) % 2] = weight;
            chosen = (index as u32, tap);
        }
    }
    chosen
}

fn jitter(count: usize) -> Vec<Vec2> {
    let n = count as f32;
    let r1 = n.sqrt().recip();
    let r2 = n.recip();
    let r3 = n.sqrt() / n;
    let mut seed = ((31_415_926 + count as u64) << 16) | 0x330e;
    let mut random = || {
        seed = seed.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        (0.5 - (seed >> 17) as f64 / 2_147_483_648.) as f32
    };
    let mut x: f32 = 0.;
    let mut points = (0..count).map(|i| {
        let p = Vec2::new(x + r1 * random(), i as f32 / n + r1 * random());
        x = (x + r3).fract();
        p
    }).collect::<Vec<_>>();
    let mut next = vec![Vec2::ZERO; count];
    for _ in 0..24 {
        for radial in [true, true, false] {
            for (i, &p) in points.iter().enumerate().rev() {
                let mut sum = Vec2::ZERO;
                for (j, &q) in points.iter().enumerate().rev() {
                    if i == j { continue; }
                    let d = q - p - Vec2::ONE;
                    if radial {
                        for y in 0..3 {
                            for x in 0..3 {
                                let v = d + Vec2::new(x as f32, y as f32);
                                if v.abs().max_element() < r1 {
                                    let len = v.length();
                                    if len > 0. && len < r1 { sum += v / (len / r1); }
                                }
                            }
                        }
                    } else {
                        for k in 0..3 {
                            let v = d + Vec2::splat(k as f32);
                            sum += v * Vec2::select(v.abs().cmplt(Vec2::splat(r2)), Vec2::splat(r2), Vec2::ZERO);
                        }
                    }
                }
                let p = p - sum / if radial { 18. } else { 2. };
                next[i] = p - p.floor();
            }
            std::mem::swap(&mut points, &mut next);
        }
    }
    let center = points.iter().enumerate().min_by(|(_, a), (_, b)|
        (**a - Vec2::splat(0.5)).length_squared().total_cmp(&(**b - Vec2::splat(0.5)).length_squared()))
        .map(|(i, _)| i).unwrap();
    let p = points[center];
    for point in &mut points {
        let v = *point - p + Vec2::splat(0.5);
        *point = Vec2::new(v.x % 1., v.y % 1.) * 2. - Vec2::ONE;
    }
    points.swap(0, center);
    for i in 0..count - 2 {
        let mut best = (0., i);
        for j in i + 1..count {
            let distance = points[i].distance_squared(points[j]);
            if distance > best.0 { best = (distance, j); }
        }
        points.swap(i + 1, best.1);
    }
    points
}

/// Split clamped borders from the contiguous part of each tap row.
fn shifted_row<T>(dst: &mut [T], src: &[[f32;4]], dx: isize, first: usize, mut apply: impl FnMut(&mut T,[f32;4])) {
    let width = src.len();
    let start = first as isize + dx;
    let before = start.saturating_neg().max(0) as usize;
    let begin = before.min(dst.len());
    let end = (width as isize-start).clamp(begin as isize,dst.len() as isize) as usize;
    let middle = (start+begin as isize).clamp(0,width as isize) as usize;
    for d in &mut dst[..begin] { apply(d,src[0]); }
    for (d,&s) in dst[begin..end].iter_mut().zip(&src[middle..]) { apply(d,s); }
    for d in &mut dst[end..] { apply(d,src[width-1]); }
}

#[derive(Clone,Copy)]
pub(super) struct Region {
    pub min: [usize;2],
    pub max: [usize;2],
}

impl Region {
    pub fn whole(size: [usize;2]) -> Self { Self { min:[0;2],max:size } }

    pub fn padded(self, margin: usize,size: [usize;2]) -> Self {
        Self { min:self.min.map(|n| n.saturating_sub(margin)),
            max:std::array::from_fn(|i| (self.max[i]+margin).min(size[i])) }
    }

    pub fn size(self) -> [usize;2] {
        [self.max[0]-self.min[0],self.rows()]
    }

    pub fn expand<T: Copy>(self,width: usize,height: usize,source: &[T],background: T) -> Vec<T> {
        let mut expanded = vec![background;width*height];
        for (row,sample) in expanded[self.min[1]*width..self.max[1]*width].chunks_exact_mut(width)
            .zip(source.chunks_exact(self.size()[0]))
        {
            row[self.min[0]..self.max[0]].copy_from_slice(sample);
        }
        expanded
    }

    fn rows(self) -> usize { self.max[1]-self.min[1] }
}

pub(super) fn constant_background(color: [f32;4], samples: &[Sample], workbench: bool, exposure: f32) -> [f32;4] {
    let mut accumulated = Vec4::ZERO;
    let (color,denom) = if workbench {
        (Vec4::new(compress(color[0]),compress(color[1]),compress(color[2]),color[3]),1.)
    } else {
        (Vec4::from_array(color),luma_denominator(color,exposure))
    };
    let mut weight = 0.;
    for sample in samples {
        for &(_,_,filter) in &sample.taps {
            let filter = filter/denom;
            accumulated += color*filter;
            if !workbench { weight += filter; }
        }
        if workbench { weight += sample.weight; }
    }
    let mut resolved = (accumulated*weight.recip()).to_array();
    if workbench {
        for v in &mut resolved[..3] { *v = v.exp2()-1.; }
        if resolved[3] > 0.999 { resolved[3] = 1.; }
    }
    resolved
}

fn compress(value: f32) -> f32 { (1.+value.clamp(0.,1e10)).log2() }

pub(super) fn resolve_workbench(pixels: &mut [[f32; 4]]) {
    for pixel in pixels {
        for value in &mut pixel[..3] { *value = value.exp2() - 1.; }
        if pixel[3] > 0.999 { pixel[3] = 1.; }
    }
}

pub(super) fn log_color(mut color: [f32; 4]) -> [f32; 4] {
    color[..3].iter_mut().for_each(|v| *v = compress(*v));
    color
}

fn luma_denominator([r,g,b,_]: [f32;4], exposure: f32) -> f32 {
    // Blender accumulates in YCoCg with an unnormalized Y channel.
    4. + (r + 2. * g + b) * exposure
}

impl Sample {
    fn new(jitter: Vec2) -> Self {
        let mut taps = Vec::new();
        let mut weight = 0.;
        for x in -1..=1 {
            for y in -1..=1 {
                let radius = (Vec2::new(x as f32, y as f32) - jitter).length();
                if radius > 1. { continue; }
                let angle = TAU * (radius * 0.5 + 0.5);
                let w = 0.35875 - 0.48829 * angle.cos() + 0.14128 * (2. * angle).cos() - 0.01168 * (3. * angle).cos();
                taps.push((x, -y, w));
                weight += w;
            }
        }
        Self { offset: jitter * Vec2::new(-0.5, 0.5), taps, weight }
    }

    /// The render pixels this sample contributes to `(x, y)`, with filter weights.
    pub fn neighbors(&self, x: usize, y: usize, width: usize, height: usize) -> impl Iterator<Item = (usize, f32)> + '_ {
        self.taps.iter().map(move |&(dx, dy, w)| {
            let y = y.saturating_add_signed(dy).min(height - 1);
            let x = x.saturating_add_signed(dx).min(width - 1);
            (y * width + x, w)
        })
    }

    fn rows(&self, y: usize, width: usize, height: usize) -> impl Iterator<Item = (usize,isize,f32)> + '_ {
        self.taps.iter().map(move |&(dx,dy,w)| (y.saturating_add_signed(dy).min(height-1)*width,dx,w))
    }

    /// EEVEE's film accumulation: filter weights are divided by the sample luma
    /// (Karis), so `weights` carries the per-pixel normalization.
    pub fn add_film(&self, dst: &mut [[f32; 4]], weights: &mut [f32], src: &[[f32; 4]],
        width: usize, height: usize, exposure: f32, region: Region,
    ) {
        let add = |(y, (row, weights)): (usize, (&mut [[f32; 4]], &mut [f32]))| {
            let [left,right] = [region.min[0],region.max[0]];
            for (start,dx,filter) in self.rows(y+region.min[1],width,height) {
                let mut weights = weights[left..right].iter_mut();
                shifted_row(&mut row[left..right],&src[start..start+width],dx,left,|dst,src| {
                    let w = filter / luma_denominator(src,exposure);
                    *dst = (Vec4::from_array(*dst) + Vec4::from_array(src)*w).to_array();
                    *weights.next().expect("one weight per film pixel") += w;
                });
            }
        };
        let rows = region.rows();
        let (dst,weights) = (&mut dst[region.min[1]*width..region.max[1]*width],&mut weights[region.min[1]*width..region.max[1]*width]);
        if rows*width >= 128 * 1024 { dst.par_chunks_mut(width).zip(weights.par_chunks_mut(width)).enumerate().for_each(add); }
        else { dst.chunks_mut(width).zip(weights.chunks_mut(width)).enumerate().for_each(add); }
    }

    /// Filtered accumulation of a render pass; normalize by the sum of `weight`.
    pub fn add_pass(&self, dst: &mut [[f32; 4]], src: &[[f32; 4]], width: usize, height: usize) {
        let add = |(y, row): (usize, &mut [[f32; 4]])| {
            for (start,dx,w) in self.rows(y,width,height) {
                shifted_row(row,&src[start..start+width],dx,0,|dst,src| {
                    *dst = (Vec4::from_array(*dst) + Vec4::from_array(src)*w).to_array();
                });
            }
        };
        if dst.len() >= 128 * 1024 { dst.par_chunks_mut(width).enumerate().for_each(add); }
        else { dst.chunks_mut(width).enumerate().for_each(add); }
    }

    /// The values of the render pixel `data_tap` away, for the passes EEVEE
    /// takes from the single sample closest to the pixel center.
    pub fn shift<T: Copy, U>(values: &[T], (dx, dy): (isize, isize), width: usize, value: impl Fn(T) -> U) -> Vec<U> {
        let height = values.len() / width;
        let mut out = Vec::with_capacity(values.len());
        for y in 0..height {
            let start = y.saturating_add_signed(dy).min(height-1)*width;
            let input = &values[start..start+width];
            let left = if dx < 0 { dx.unsigned_abs().min(width) } else { 0 };
            let right = if dx > 0 { dx.unsigned_abs().min(width) } else { 0 };
            out.extend(std::iter::repeat_n(input[0],left).map(&value));
            out.extend(input[right..width-left].iter().copied().map(&value));
            out.extend(std::iter::repeat_n(input[width-1],right).map(&value));
        }
        out
    }

    pub fn add(&self, dst: &mut [[f32;4]], src: &mut [[f32;4]], width: usize,height: usize, region: Region) {
        let margin = self.taps.iter().map(|(x,y,_)| x.unsigned_abs().max(y.unsigned_abs())).max().unwrap_or(0);
        let support = region.padded(margin,[width,height]);
        let transform = |row: &mut [[f32;4]]| {
            for p in &mut row[support.min[0]..support.max[0]] {
                for value in &mut p[..3] { *value = compress(*value); }
            }
        };
        let input = &mut src[support.min[1]*width..support.max[1]*width];
        if input.len() >= 128*1024 { input.par_chunks_mut(width).for_each(transform); }
        else { input.chunks_mut(width).for_each(transform); }
        let add = |(y,row): (usize,&mut [[f32;4]])| {
            let [left,right] = [region.min[0],region.max[0]];
            for (start,dx,w) in self.rows(y+region.min[1],width,height) {
                shifted_row(&mut row[left..right],&src[start..start+width],dx,left,|dst,src| {
                    *dst = (Vec4::from_array(*dst)+Vec4::from_array(src)*w).to_array();
                });
            }
        };
        let dst = &mut dst[region.min[1]*width..region.max[1]*width];
        if dst.len() >= 128*1024 { dst.par_chunks_mut(width).enumerate().for_each(add); }
        else { dst.chunks_mut(width).enumerate().for_each(add); }
    }
}

#[cfg(test)]
#[test]
fn parity_eevee_bounded_film_preserves_clamped_filter_taps() {
    let [w,h] = [7,5];
    let taps = vec![(-2,-2,0.3),(0,0,0.6),(2,2,0.1)];
    let sample = Sample { offset:Vec2::ZERO,taps,weight:1. };
    let background = [0.31,0.2,0.1,1.];
    let mut input = vec![background;w*h];
    input[w-1] = [6.,0.2,0.,1.];
    input[w*2-1] = [0.8,1.,0.,1.];
    let region = Region { min:[w-1,0],max:[w,2] }.padded(2,[w,h]);
    for workbench in [false,true] {
        let render = |region: Region| {
            let mut out = vec![[0.;4];w*h];
            let mut weights = vec![0.;w*h];
            if workbench {
                sample.add(&mut out,&mut input.clone(),w,h,region);
            } else {
                sample.add_film(&mut out,&mut weights,&input,w,h,1.,region);
            }
            out.into_iter().zip(weights).enumerate().map(|(i,(p,weight))| {
                let (x,y) = (i%w,i/w);
                if x<region.min[0] || x>=region.max[0] || y<region.min[1] || y>=region.max[1] {
                    constant_background(background,std::slice::from_ref(&sample),workbench,1.)
                } else if workbench {
                    [(p[0].exp2()-1.),(p[1].exp2()-1.),(p[2].exp2()-1.),1.]
                } else {
                    p.map(|v| v*weight.recip())
                }
            }).collect::<Vec<_>>()
        };
        assert_eq!(render(Region::whole([w,h])),render(region));
    }
}
