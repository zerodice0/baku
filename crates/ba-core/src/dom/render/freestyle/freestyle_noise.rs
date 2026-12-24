//! Freestyle's gradient Noise and 512-value PseudoNoise (Blender Noise.cpp,
//! PseudoNoise.cpp, RandGen.cpp and parameter_editor.py).
use glam::Vec2;
use std::{
    sync::{
        LazyLock,
        atomic::{AtomicU32, Ordering},
    },
    time::{SystemTime, UNIX_EPOCH},
};

#[derive(Clone, Copy)]
struct Lcg48(u64);
impl Lcg48 {
    fn seeded(seed: u32) -> Self {
        Self((u64::from(seed) << 16) | 0x330e)
    }
    fn next(&mut self) -> u64 {
        self.0 = self.0.wrapping_mul(0x5deece66d).wrapping_add(11) & ((1 << 48) - 1);
        self.0
    }
    fn real(&mut self) -> f64 {
        self.next() as f64 / (1u64 << 48) as f64
    }
}

pub(super) struct Gradient {
    p: [u8; 256],
    g1: [f32; 256],
    g2: [Vec2; 256],
}
impl Gradient {
    pub(super) fn new(seed: u32) -> Self {
        let mut rng = Lcg48::seeded(seed);
        let mut component = || (((rng.next() >> 17) & 511) as f32 - 256.) / 256.;
        let mut p = std::array::from_fn(|i| i as u8);
        let mut g1 = [0.; 256];
        let mut g2 = [Vec2::ZERO; 256];
        for i in 0..256 {
            g1[i] = component();
            let grad = Vec2::new(component(), component());
            g2[i] = grad / grad.length();
            // The 3D gradient table consumes the next three RNG values.
            for _ in 0..3 {
                component();
            }
        }
        for i in (1..256).rev() {
            p.swap(i, ((rng.next() >> 17) & 255) as usize);
        }
        Self { p, g1, g2 }
    }
    fn setup(x: f32) -> (usize, usize, f32) {
        let x = x + 4096.;
        let base = (x.trunc() as i32 & 255) as usize;
        (base, (base + 1) & 255, x.fract())
    }
    fn cubic(x: f32) -> f32 {
        (f64::from(x * x) * (3. - 2. * f64::from(x))) as f32
    }
    fn lerp(t: f32, a: f32, b: f32) -> f32 {
        a + t * (b - a)
    }
    fn sample_1d(&self, x: f32) -> f32 {
        let (a, b, t) = Self::setup(x);
        Self::lerp(
            Self::cubic(t),
            t * self.g1[self.p[a] as usize],
            (t - 1.) * self.g1[self.p[b] as usize],
        )
    }
    fn sample_2d(&self, v: Vec2) -> f32 {
        let (a, b, x) = Self::setup(v.x);
        let (c, d, y) = Self::setup(v.y);
        let gradient =
            |i: usize, j: usize| self.g2[self.p[(self.p[i] as usize + j) & 255] as usize];
        let u = Self::cubic(x);
        let lower = Self::lerp(
            u,
            gradient(a, c).dot(Vec2::new(x, y)),
            gradient(b, c).dot(Vec2::new(x - 1., y)),
        );
        let upper = Self::lerp(
            u,
            gradient(a, d).dot(Vec2::new(x, y - 1.)),
            gradient(b, d).dot(Vec2::new(x - 1., y - 1.)),
        );
        Self::lerp(Self::cubic(y), lower, upper)
    }
    pub(super) fn turbulence(
        &self,
        point: Vec2,
        one_dimensional: bool,
        mut frequency: f32,
        mut amplitude: f32,
        octaves: i64,
    ) -> f32 {
        let mut sum = 0.;
        for _ in 0..octaves.clamp(0, 32) {
            if frequency <= 0. || !frequency.is_finite() {
                break;
            }
            let v = point * frequency;
            sum += amplitude
                * if one_dimensional {
                    self.sample_1d(v.x)
                } else {
                    self.sample_2d(v)
                };
            frequency *= 2.;
            amplitude *= 0.5;
        }
        sum
    }
}

const N: usize = 512;
fn lanczos(t: f64) -> f64 {
    if t.abs() > 2. {
        return 0.;
    }
    if t.abs() < 1e-8 {
        return 1.;
    }
    let x = t * std::f64::consts::PI;
    x.sin() / x * ((x * 0.5).sin() / (x * 0.5))
}
pub(super) struct Pseudo {
    values: [f64; N],
    rng: Lcg48,
}
impl Pseudo {
    pub(super) fn new() -> Self {
        let mut rng = Lcg48::seeded(42);
        let values = std::array::from_fn(|_| 2. * rng.real() - 1.);
        Self { values, rng }
    }
    pub(super) fn random(&mut self) -> f64 {
        self.rng.real()
    }
    pub(super) fn attribute_offsets(&mut self, length: f32, seed: i64) -> [f64; 2] {
        self.rng = Lcg48::seeded(512);
        std::array::from_fn(|_| (f64::from(length) + self.random()) * seed as f64)
    }
    fn sample(&self, x: f64, smooth: bool) -> f64 {
        let i = ((x.fract() * N as f64) as i32).unsigned_abs() as usize;
        let t = (x * N as f64).fract();
        let value = |j| self.values[j & (N - 1)];
        if !smooth {
            return value(i) * (1. - t) + value(i + 1) * t;
        }
        let weights = [-1. - t, -t, 1. - t, 2. - t].map(lanczos);
        let sum = weights
            .iter()
            .enumerate()
            .map(|(j, w)| value(i + N - 1 + j) * w)
            .sum::<f64>();
        sum / weights.iter().sum::<f64>()
    }
    pub(super) fn turbulence(&self, x: f64, octaves: i64, smooth: bool) -> f64 {
        let mut factor = 1.;
        let mut result = 0.;
        for _ in 0..octaves.clamp(0, 32) {
            result += factor * self.sample(x * factor, smooth);
            factor *= 0.5;
        }
        result
    }
}

pub(super) fn epoch_seconds() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_secs())
}

/// The module's negative Perlin seed sequence starts from time.time().
pub(super) fn perlin_seed(seed: i64) -> u32 {
    if seed >= 0 {
        return seed as u32;
    }
    static SEED: LazyLock<AtomicU32> =
        LazyLock::new(|| AtomicU32::new(epoch_seconds() as u32 & 32767));
    SEED.fetch_add(1, Ordering::Relaxed).wrapping_add(1) & 32767
}

/// The Blueprint shaders use Python's module-level MT19937 and randint:
/// an OS-seeded stream and unbiased inclusive integer jitter.
pub(super) struct BlueprintRandom {
    state: [u32; 624],
    index: usize,
}
impl BlueprintRandom {
    pub(super) fn new() -> Self {
        let mut bytes = [0; 624 * 4];
        if getrandom::fill(&mut bytes).is_err() {
            return Self::seeded(&[epoch_seconds() as u32, std::process::id()]);
        }
        let words: [u32; 624] = std::array::from_fn(|i| {
            u32::from_ne_bytes(bytes[i * 4..i * 4 + 4].try_into().unwrap())
        });
        Self::seeded(&words)
    }
    fn seeded(seed: &[u32]) -> Self {
        let mut state = [0u32; 624];
        state[0] = 19_650_218;
        for i in 1..624 {
            let p = state[i - 1];
            state[i] = (p ^ (p >> 30))
                .wrapping_mul(1_812_433_253)
                .wrapping_add(i as u32);
        }
        let mut i = 1;
        for j in (0..seed.len()).cycle().take(624.max(seed.len())) {
            let p = state[i - 1];
            state[i] = (state[i] ^ (p ^ (p >> 30)).wrapping_mul(1_664_525))
                .wrapping_add(seed[j])
                .wrapping_add(j as u32);
            i += 1;
            if i == 624 {
                state[0] = state[623];
                i = 1;
            }
        }
        for _ in 1..624 {
            let p = state[i - 1];
            state[i] =
                (state[i] ^ (p ^ (p >> 30)).wrapping_mul(1_566_083_941)).wrapping_sub(i as u32);
            i += 1;
            if i == 624 {
                state[0] = state[623];
                i = 1;
            }
        }
        state[0] = 1 << 31;
        Self { state, index: 624 }
    }
    fn next(&mut self) -> u32 {
        if self.index == 624 {
            for i in 0..624 {
                let x = (self.state[i] & 0x8000_0000) | (self.state[(i + 1) % 624] & 0x7fff_ffff);
                self.state[i] = self.state[(i + 397) % 624]
                    ^ (x >> 1)
                    ^ if x & 1 != 0 { 0x9908_b0df } else { 0 };
            }
            self.index = 0;
        }
        let mut y = self.state[self.index];
        self.index += 1;
        y ^= y >> 11;
        y ^= (y << 7) & 0x9d2c_5680;
        y ^= (y << 15) & 0xefc6_0000;
        y ^ (y >> 18)
    }
    pub(super) fn jitter(&mut self, radius: i64) -> f32 {
        let radius = radius.clamp(0, i64::from(i32::MAX));
        let n = (radius * 2 + 1) as u32;
        loop {
            let value = self.next() >> n.leading_zeros();
            if value < n {
                return (i64::from(value) - radius) as f32;
            }
        }
    }
}

#[test]
fn parity_freestyle_stock_noise_seed_values() {
    let gradient = Gradient::new(1729);
    let one = gradient.turbulence(Vec2::new(19.73, 0.), true, 0.17, 7.2, 4);
    let two = gradient.turbulence(Vec2::new(133.2, 88.9), false, 0.18, 3.7, 5);
    assert!(
        (one - 0.76430005).abs() < 1e-7,
        "stock Noise.turbulence1: {one}"
    );
    assert!(
        (two + 0.084308006).abs() < 1e-7,
        "stock Noise.turbulence2: {two}"
    );
    let mut pseudo = Pseudo::new();
    assert!((pseudo.turbulence(0.1234, 4, true) + 0.7763632297449701).abs() < 1e-14);
    let x = f64::from(295.8386535644531f32) * 512. + pseudo.random() * 512.;
    assert!((pseudo.turbulence(x, 4, true) * 5. + 0.5945).abs() < 0.0001);
    let mut blueprint = BlueprintRandom::seeded(&[1729]);
    assert_eq!(
        std::array::from_fn(|_| blueprint.jitter(9) as i32),
        [-8, 4, 7, 5, -4, -8, -4, 0, 7, 2]
    );
}
