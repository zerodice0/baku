//! Blender Ocean spectrum sampling and inverse FFT, shared by live meshes and bakes.
use ba_blend::Value;
use rustfft::{Fft, FftPlanner, num_complex::Complex64};
use std::sync::Arc;

const GRAVITY: f32 = 9.81;

#[derive(Clone, Copy)]
struct Spectrum {
    kind: i64,
    wind: f32,
    direction: [f32; 2],
    damp: f32,
    align: f32,
    cutoff: f32,
    depth: f32,
    alpha: f32,
    peak: f32,
    gamma: f32,
}

fn frequency(k: f32, depth: f32) -> f32 { (GRAVITY * k * (k * depth).tanh()).sqrt() }
impl Spectrum {
    fn from_modifier(row: Value<'_>) -> Self {
        let kind = row.int("spectrum");
        let wind = row.float("wind_velocity");
        let fetch = (GRAVITY * row.float("fetch_jonswap") / wind.sqrt()).abs();
        let angle = row.float("wave_direction");
        Self { kind, wind, direction: [angle.cos(), -angle.sin()], damp: 1.0 - row.float("damp"),
            align: row.float("wave_alignment") * 10.0, cutoff: row.float("smallest_wave"), depth: row.float("depth"),
            alpha: if kind == 1 { 0.0081 } else { 0.076 * fetch.powf(-0.22) },
            peak: if kind == 1 { 0.87 * GRAVITY / wind } else { std::f32::consts::TAU * 3.5 * (GRAVITY / wind).abs() * fetch.powf(-0.33) },
            gamma: (row.float("sharpen_peak_jonswap") * 10.0).clamp(1.0, 6.0) }
    }

    fn value(self, x: f32, y: f32, k2: f32) -> f32 {
        if k2 == 0.0 { return 0.0; }
        let k = k2.sqrt();
        let dot = x * self.direction[0] + y * self.direction[1];
        if self.kind == 0 {
            let l = self.wind * self.wind / GRAVITY;
            let bias = dot / k * if dot < 0.0 { self.damp } else { 1.0 };
            return (-1.0 / (k2 * (l * l))).exp() * (-k2 * (self.cutoff * self.cutoff)).exp()
                * bias.abs().powf(self.align) / (k2 * k2);
        }
        let omega = frequency(k, self.depth);
        if omega == 0.0 || !self.peak.is_finite() { return 0.0; }
        let dot = x * (1.0 / k2) * self.direction[0] + y * (1.0 / k2) * self.direction[1];
        let bias = dot.abs().powf(self.align) * if dot < 0.0 && self.align > 0.0 { self.damp } else { 1.0 };
        let beta = if self.kind == 1 { 1.291f32 } else { 1.25 };
        let ratio = f64::from(self.peak / omega);
        let mut value = (f64::from(self.alpha * GRAVITY.sqrt()) / f64::from(omega).powi(5)
            * (-f64::from(beta) * ratio.powi(4)).exp()) as f32;
        if self.kind >= 2 {
            let sigma = if omega < self.peak { 0.07f32 } else { 0.09 };
            let difference = (omega - self.peak) / (sigma * self.peak);
            value *= self.gamma.powf((-difference.powi(2) * 0.5).exp());
        }
        value *= bias;
        if self.kind == 3 {
            let relative = omega * (self.depth / GRAVITY).sqrt();
            value *= (0.5 + 0.5 * (1.8f64 * f64::from(relative - 1.125)).tanh()) as f32;
            value *= bias;
        }
        value
    }
}

fn seed_wave(seed: u32, x: f32, y: f32) -> u64 {
    let n = 0xdeadbf04u32;
    let mut a = n.wrapping_add((x * 360.0) as i32 as u32);
    let mut b = n.wrapping_add((y * 360.0) as i32 as u32);
    let mut c = n;
    c = (c ^ b).wrapping_sub(b.rotate_left(14));
    a = (a ^ c).wrapping_sub(c.rotate_left(11));
    b = (b ^ a).wrapping_sub(a.rotate_left(25));
    c = (c ^ b).wrapping_sub(b.rotate_left(16));
    a = (a ^ c).wrapping_sub(c.rotate_left(4));
    b = (b ^ a).wrapping_sub(a.rotate_left(14));
    c = (c ^ b).wrapping_sub(b.rotate_left(24));
    (u64::from(seed.wrapping_add(c)) << 16) | 0x330e
}

fn gaussian(state: &mut u64) -> f64 {
    let mut uniform = || {
        *state = state.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        1.0f32 - (*state >> 17) as f32 * (2.0 / 2147483648.0)
    };
    loop {
        let (x, y) = (uniform(), uniform());
        let r2 = x * x + y * y;
        if r2 > 0.0 && r2 < 1.0 { return f64::from(x * (-2.0 * r2.ln() / r2).sqrt()); }
    }
}

fn fft_float(value: Complex64) -> Complex64 {
    Complex64::new(value.re as f32 as f64, value.im as f32 as f64)
}

struct Wave {
    positive: Complex64,
    negative: Complex64,
    frequency: f32,
    x: f32,
    y: f32,
    k: f32,
}

pub struct Ocean {
    width: usize,
    fft: Arc<dyn Fft<f64>>,
    waves: Vec<Wave>,
    height: Vec<Complex64>,
    plane: Vec<Complex64>,
    line: Vec<Complex64>,
    scratch: Vec<Complex64>,
    scale: f32,
    chop: f32,
}

impl Ocean {
    pub fn from_modifier(row: Value<'_>, width: usize) -> Self {
        let spatial = row.int("spatial_size") as f32;
        let spectrum = Spectrum::from_modifier(row);
        let seed = row.int("seed") as u32;
        let wave_vector = |i: usize| {
            let sample = if i <= width / 2 { i as isize } else { i as isize + 1 - width as isize };
            std::f32::consts::TAU * sample as f32 / spatial
        };
        let mut waves = Vec::with_capacity(width * (width / 2 + 1));
        for i in 0..width {
            let x = wave_vector(i);
            for j in 0..=width / 2 {
                let y = wave_vector(j);
                let mut rng = seed_wave(seed, x, y);
                let phase = Complex64::new(gaussian(&mut rng), gaussian(&mut rng));
                let k2 = x * x + y * y;
                let k = k2.sqrt();
                waves.push(Wave {
                    positive: phase * f64::from(spectrum.value(x, y, k2) * 0.5).sqrt(),
                    negative: phase.conj() * f64::from(spectrum.value(-x, -y, k2) * 0.5).sqrt(),
                    frequency: frequency(k, spectrum.depth), x, y, k,
                });
            }
        }
        let fft = FftPlanner::new().plan_fft_inverse(width);
        let mut ocean = Self { width, height: vec![Complex64::ZERO; waves.len()], waves,
            scratch: vec![Complex64::ZERO; fft.get_inplace_scratch_len()],
            plane: vec![Complex64::ZERO; width * width], line: vec![Complex64::ZERO; width],
            fft, scale: 1.0, chop: row.float("chop_amount") };
        ocean.time(0.0);
        ocean.component::<false>(|_| Complex64::ONE);
        let max = ocean.plane.iter().fold(0.0f64, |top, value| top.max(value.re.abs())) as f32;
        ocean.scale = row.float("wave_scale") * if max == 0.0 { 100_000.0 } else { max.recip() };
        ocean
    }

    pub fn time(&mut self, time: f32) {
        for (height, wave) in self.height.iter_mut().zip(&self.waves) {
            let (s, c) = (wave.frequency * time).sin_cos();
            let phase = Complex64::new(f64::from(c), f64::from(s));
            *height = fft_float(wave.positive * phase) + fft_float(wave.negative * phase.conj());
        }
    }

    fn component<const FLOAT: bool>(&mut self, coefficient: impl Fn(&Wave) -> Complex64) {
        let n = self.width;
        let stride = n / 2 + 1;
        for i in 0..n {
            for j in 0..stride {
                let index = i * stride + j;
                let value = self.height[index] * coefficient(&self.waves[index]);
                self.plane[i * n + j] = if FLOAT { fft_float(value) } else { value };
            }
        }
        for j in 0..stride {
            for i in 0..n { self.line[i] = self.plane[i * n + j]; }
            self.fft.process_with_scratch(&mut self.line, &mut self.scratch);
            for i in 0..n { self.plane[i * n + j] = self.line[i]; }
        }
        for row in self.plane.chunks_exact_mut(n) {
            for j in stride..n { row[j] = row[n - j].conj(); }
        }
        self.fft.process_with_scratch(&mut self.plane, &mut self.scratch);
    }

    fn write<const FLOAT: bool>(
        &mut self, components: &mut [[f32; 3]], axis: usize, base: f64, coefficient: impl Fn(&Wave) -> Complex64,
    ) {
        self.component::<FLOAT>(coefficient);
        for (pixel, value) in components.iter_mut().zip(&self.plane) { pixel[axis] = (value.re + base) as f32; }
    }

    pub fn displacement(&mut self, pixels: &mut [[f32; 3]]) {
        let scale = f64::from(self.scale);
        let chop = f64::from(self.chop);
        self.write::<false>(pixels, 1, 0.0, |_| Complex64::new(scale, 0.0));
        if chop > 0.0 {
            self.write::<true>(pixels, 0, 0.0, |w| Complex64::new(0.0, if w.k == 0.0 { 0.0 } else { scale * chop * f64::from(w.x / w.k) }));
            self.write::<true>(pixels, 2, 0.0, |w| Complex64::new(0.0, if w.k == 0.0 { 0.0 } else { scale * chop * f64::from(w.y / w.k) }));
        } else { for p in pixels { p[0] = 0.0; p[2] = 0.0; } }
    }

    pub fn normals(&mut self, pixels: &mut [[f32; 3]]) {
        self.write::<true>(pixels, 0, 0.0, |w| Complex64::new(0.0, f64::from(-w.x)));
        // Blender uses the outer index for both normal derivatives. The square FFT
        // gives the same wave vector along x and z at the same index.
        let y = self.scale.recip();
        for p in pixels { *p = glam::Vec3::new(p[0], y, p[0]).normalize_or_zero().to_array(); }
    }

    pub fn jacobian(&mut self, pixels: &mut [[f32; 3]]) {
        let chop = f64::from(self.chop);
        let jacobian = |w: &Wave, a: f32, b: f32| Complex64::new(if w.k == 0.0 { 0.0 } else { -chop * f64::from(a * b / w.k) }, 0.0);
        self.write::<true>(pixels, 0, 1.0, |w| jacobian(w, w.x, w.x));
        self.write::<true>(pixels, 1, 1.0, |w| jacobian(w, w.y, w.y));
        self.write::<true>(pixels, 2, 0.0, |w| jacobian(w, w.x, w.y));
    }
}

pub fn eigen([a, b, c]: [f32; 3]) -> (f32, [f32; 3], [f32; 3]) {
    let d = ((a - b).powi(2) + 4.0 * c * c).sqrt();
    let (p, m) = ((a + b + d) * 0.5, (a + b - d) * 0.5);
    let vector = |j: f32| {
        let q = (j - a) / c;
        let v = (1.0 + q * q).sqrt();
        [1.0 / v, 0.0, q / v]
    };
    (m, vector(p), vector(m))
}

pub(super) fn sample_wave(width: usize, plane: &[[f32; 3]], u: f32, v: f32) -> [f32; 3] {
    let axis = |x: f32| {
        let x = x.rem_euclid(1.0) * width as f32;
        let i = x.floor() as usize;
        (i % width, (i + 1) % width, x - i as f32)
    };
    let (x, x1, fx) = axis(u);
    let (y, y1, fy) = axis(v);
    let a = plane[x * width + y];
    let b = plane[x1 * width + y];
    let c = plane[x * width + y1];
    let d = plane[x1 * width + y1];
    std::array::from_fn(|i| (a[i] * (1.0 - fx) + b[i] * fx) * (1.0 - fy) + (c[i] * (1.0 - fx) + d[i] * fx) * fy)
}
