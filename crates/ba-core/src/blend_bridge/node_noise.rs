//! Blender's `BLI_noise` hash and Perlin noise functions, following the
//! operation order of `blenlib/intern/noise.cc`.

use wide::{CmpEq, CmpLt, f32x4, u32x4};

#[inline]
fn mix_parts(a: &mut u32, b: &mut u32, c: &mut u32) {
    *a = a.wrapping_sub(*c);
    *a ^= (*c).rotate_left(4);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= (*a).rotate_left(6);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= (*b).rotate_left(8);
    *b = b.wrapping_add(*a);
    *a = a.wrapping_sub(*c);
    *a ^= (*c).rotate_left(16);
    *c = c.wrapping_add(*b);
    *b = b.wrapping_sub(*a);
    *b ^= (*a).rotate_left(19);
    *a = a.wrapping_add(*c);
    *c = c.wrapping_sub(*b);
    *c ^= (*b).rotate_left(4);
    *b = b.wrapping_add(*a);
}

fn final_parts(a: &mut u32, b: &mut u32, c: &mut u32) {
    *c ^= *b;
    *c = c.wrapping_sub((*b).rotate_left(14));
    *a ^= *c;
    *a = a.wrapping_sub((*c).rotate_left(11));
    *b ^= *a;
    *b = b.wrapping_sub((*a).rotate_left(25));
    *c ^= *b;
    *c = c.wrapping_sub((*b).rotate_left(16));
    *a ^= *c;
    *a = a.wrapping_sub((*c).rotate_left(4));
    *b ^= *a;
    *b = b.wrapping_sub((*a).rotate_left(14));
    *c ^= *b;
    *c = c.wrapping_sub((*b).rotate_left(24));
}

pub(in crate::blend_bridge) fn hash1(kx: u32) -> u32 {
    let mut a = 0xdeadbeefu32.wrapping_add((1 << 2) + 13);
    let mut b = a;
    let mut c = a;
    a = a.wrapping_add(kx);
    final_parts(&mut a, &mut b, &mut c);
    c
}

pub(super) fn hash2(kx: u32, ky: u32) -> u32 {
    let mut a = 0xdeadbeefu32.wrapping_add((2 << 2) + 13);
    let mut b = a;
    let mut c = a;
    b = b.wrapping_add(ky);
    a = a.wrapping_add(kx);
    final_parts(&mut a, &mut b, &mut c);
    c
}

pub(super) fn hash3(kx: u32, ky: u32, kz: u32) -> u32 {
    let mut a = 0xdeadbeefu32.wrapping_add((3 << 2) + 13);
    let mut b = a;
    let mut c = a;
    c = c.wrapping_add(kz);
    b = b.wrapping_add(ky);
    a = a.wrapping_add(kx);
    final_parts(&mut a, &mut b, &mut c);
    c
}

pub(crate) fn hash4(kx: u32, ky: u32, kz: u32, kw: u32) -> u32 {
    let mut a = 0xdeadbeefu32.wrapping_add((4 << 2) + 13);
    let mut b = a;
    let mut c = a;
    a = a.wrapping_add(kx);
    b = b.wrapping_add(ky);
    c = c.wrapping_add(kz);
    mix_parts(&mut a, &mut b, &mut c);
    a = a.wrapping_add(kw);
    final_parts(&mut a, &mut b, &mut c);
    c
}

pub(crate) fn uint_to_float_01(k: u32) -> f32 {
    k as f32 / 0xFFFF_FFFFu32 as f32
}

pub(crate) fn hash_to_float2(kx: u32, ky: u32) -> f32 {
    uint_to_float_01(hash2(kx, ky))
}

pub(crate) fn hash_to_float3(kx: u32, ky: u32, kz: u32) -> f32 {
    uint_to_float_01(hash3(kx, ky, kz))
}

pub(super) fn hash_float(k: f32) -> u32 {
    hash1(k.to_bits())
}

pub(crate) fn hash_float_to_float(k: f32) -> f32 {
    uint_to_float_01(hash_float(k))
}

pub(crate) fn hash_float2_to_float(k: [f32; 2]) -> f32 {
    uint_to_float_01(hash2(k[0].to_bits(), k[1].to_bits()))
}

pub(super) fn hash_float3(k: [f32; 3]) -> u32 {
    hash3(k[0].to_bits(), k[1].to_bits(), k[2].to_bits())
}

pub(crate) fn hash_float_to_float3(k: [f32; 3]) -> f32 {
    uint_to_float_01(hash_float3(k))
}

#[inline]
fn fade(t: f32) -> f32 {
    t * t * t * (t * (t * 6.0 - 15.0) + 10.0)
}

#[inline]
fn negate_if(value: f32, condition: u32) -> f32 {
    if condition != 0 { -value } else { value }
}

fn grad1(hash: u32, x: f32) -> f32 {
    let h = hash & 15;
    let g = 1.0 + (h & 7) as f32;
    negate_if(g, h & 8) * x
}

fn grad2(hash: u32, x: f32, y: f32) -> f32 {
    let h = hash & 7;
    let u = if h < 4 { x } else { y };
    let v = 2.0 * if h < 4 { y } else { x };
    negate_if(u, h & 1) + negate_if(v, h & 2)
}

fn grad3(hash: u32, x: f32, y: f32, z: f32) -> f32 {
    let h = hash & 15;
    let u = if h < 8 { x } else { y };
    let vt = if h == 12 || h == 14 { x } else { z };
    let v = if h < 4 { y } else { vt };
    negate_if(u, h & 1) + negate_if(v, h & 2)
}

fn grad4(hash: u32, x: f32, y: f32, z: f32, w: f32) -> f32 {
    let h = hash & 31;
    let u = if h < 24 { x } else { y };
    let v = if h < 16 { y } else { z };
    let s = if h < 8 { z } else { w };
    negate_if(u, h & 1) + negate_if(v, h & 2) + negate_if(s, h & 4)
}

#[inline]
fn floor_fraction(x: f32) -> (f32, i32) {
    let floor = x.floor();
    (x - floor, floor as i32)
}

fn perlin_noise1(position: f32) -> f32 {
    let (fx, x) = floor_fraction(position);
    let u = fade(fx);
    (1.0 - u) * grad1(hash1(x as u32), fx) + u * grad1(hash1(x.wrapping_add(1) as u32), fx - 1.0)
}

fn perlin_noise2(position: [f32; 2]) -> f32 {
    let (fx, x) = floor_fraction(position[0]);
    let (fy, y) = floor_fraction(position[1]);
    let (u, v) = (fade(fx), fade(fy));
    let x = x as u32;
    let y = y as u32;
    let v0 = grad2(hash2(x, y), fx, fy);
    let v1 = grad2(hash2(x.wrapping_add(1), y), fx - 1.0, fy);
    let v2 = grad2(hash2(x, y.wrapping_add(1)), fx, fy - 1.0);
    let v3 = grad2(
        hash2(x.wrapping_add(1), y.wrapping_add(1)),
        fx - 1.0,
        fy - 1.0,
    );
    let x1 = 1.0 - u;
    (1.0 - v) * (v0 * x1 + v1 * u) + v * (v2 * x1 + v3 * u)
}

fn perlin_noise3(position: [f32; 3]) -> f32 {
    let (fx, x) = floor_fraction(position[0]);
    let (fy, y) = floor_fraction(position[1]);
    let (fz, z) = floor_fraction(position[2]);
    let (u, v, w) = (fade(fx), fade(fy), fade(fz));
    let (x, y, z) = (x as u32, y as u32, z as u32);
    let v0 = grad3(hash3(x, y, z), fx, fy, fz);
    let v1 = grad3(hash3(x.wrapping_add(1), y, z), fx - 1.0, fy, fz);
    let v2 = grad3(hash3(x, y.wrapping_add(1), z), fx, fy - 1.0, fz);
    let v3 = grad3(
        hash3(x.wrapping_add(1), y.wrapping_add(1), z),
        fx - 1.0,
        fy - 1.0,
        fz,
    );
    let v4 = grad3(hash3(x, y, z.wrapping_add(1)), fx, fy, fz - 1.0);
    let v5 = grad3(
        hash3(x.wrapping_add(1), y, z.wrapping_add(1)),
        fx - 1.0,
        fy,
        fz - 1.0,
    );
    let v6 = grad3(
        hash3(x, y.wrapping_add(1), z.wrapping_add(1)),
        fx,
        fy - 1.0,
        fz - 1.0,
    );
    let v7 = grad3(
        hash3(x.wrapping_add(1), y.wrapping_add(1), z.wrapping_add(1)),
        fx - 1.0,
        fy - 1.0,
        fz - 1.0,
    );
    let x1 = 1.0 - u;
    let y1 = 1.0 - v;
    let z1 = 1.0 - w;
    z1 * (y1 * (v0 * x1 + v1 * u) + v * (v2 * x1 + v3 * u))
        + w * (y1 * (v4 * x1 + v5 * u) + v * (v6 * x1 + v7 * u))
}

fn perlin_noise4(position: [f32; 4]) -> f32 {
    let (fx, x) = floor_fraction(position[0]);
    let (fy, y) = floor_fraction(position[1]);
    let (fz, z) = floor_fraction(position[2]);
    let (fw, w) = floor_fraction(position[3]);
    let (u, v, t, s) = (fade(fx), fade(fy), fade(fz), fade(fw));
    let (x, y, z, w) = (x as u32, y as u32, z as u32, w as u32);
    let mut vals = [0.0f32; 16];
    for wi in 0..2u32 {
        for zi in 0..2u32 {
            for yi in 0..2u32 {
                for xi in 0..2u32 {
                    let idx = ((wi as usize * 2 + zi as usize) * 2 + yi as usize) * 2 + xi as usize;
                    let h = hash4(
                        x.wrapping_add(xi),
                        y.wrapping_add(yi),
                        z.wrapping_add(zi),
                        w.wrapping_add(wi),
                    );
                    vals[idx] = grad4(
                        h,
                        fx - xi as f32,
                        fy - yi as f32,
                        fz - zi as f32,
                        fw - wi as f32,
                    );
                }
            }
        }
    }
    let x1 = 1.0 - u;
    let y1 = 1.0 - v;
    let z1 = 1.0 - t;
    let m = |vals: &[f32], a: usize| {
        z1 * (y1 * (vals[a] * x1 + vals[a + 1] * u) + v * (vals[a + 2] * x1 + vals[a + 3] * u))
            + t * (y1 * (vals[a + 4] * x1 + vals[a + 5] * u)
                + v * (vals[a + 6] * x1 + vals[a + 7] * u))
    };
    (1.0 - s) * m(&vals, 0) + s * m(&vals, 8)
}

pub fn paint_noise2(p:[f32;2])->f32 {
    perlin_signed(2,[p[0],p[1],0.,0.])*0.5+0.5
}

fn perlin_signed(dim: usize, p: [f32; 4]) -> f32 {
    let mut pos = p;
    for value in pos.iter_mut().take(dim) {
        let correction = if value.abs() >= 1_000_000.0 { 0.5 } else { 0.0 };
        *value = *value % 100_000.0 + correction;
    }
    match dim {
        1 => perlin_noise1(pos[0]) * 0.25,
        2 => perlin_noise2([pos[0], pos[1]]) * 0.6616,
        3 => perlin_noise3([pos[0], pos[1], pos[2]]) * 0.982,
        _ => perlin_noise4(pos) * 0.8344,
    }
}

fn random_offset(seed: f32, axis: usize, dim: usize) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    if dim == 1 {
        out[0] = 100.0 + hash_float_to_float(seed) * 100.0;
        return out;
    }
    for (i, value) in out.iter_mut().enumerate().take(dim) {
        *value = 100.0 + hash_float2_to_float([seed, i as f32]) * 100.0;
    }
    let _ = axis;
    out
}

fn perlin_distortion(dim: usize, position: [f32; 4], strength: f32) -> [f32; 4] {
    let mut out = [0.0f32; 4];
    for (axis, slot) in out.iter_mut().take(dim).enumerate() {
        let offset = random_offset(axis as f32, axis, dim);
        let mut q = [0.0f32; 4];
        for d in 0..dim {
            q[d] = position[d] + offset[d];
        }
        *slot = perlin_signed(dim, q) * strength;
    }
    out
}

#[allow(clippy::too_many_arguments)]
fn perlin_select(
    dim: usize,
    p: [f32; 4],
    detail: f32,
    roughness: f32,
    lacunarity: f32,
    offset: f32,
    gain: f32,
    ty: i32,
    normalize: bool,
) -> f32 {
    match ty {
        0 => {
            let mut value = 1.0f32;
            let mut pwr = 1.0f32;
            let mut q = p;
            for _ in 0..=(detail as i32) {
                value *= pwr * perlin_signed(dim, q) + 1.0;
                pwr *= roughness;
                for value in q.iter_mut().take(dim) {
                    *value *= lacunarity;
                }
            }
            let rmd = detail - detail.floor();
            if rmd != 0.0 {
                value *= rmd * pwr * perlin_signed(dim, q) + 1.0;
            }
            value
        }
        1 => {
            let mut fscale = 1.0f32;
            let mut amp = 1.0f32;
            let mut maxamp = 0.0f32;
            let mut sum = 0.0f32;
            for _ in 0..=(detail as i32) {
                let mut q = [0.0f32; 4];
                for d in 0..dim {
                    q[d] = fscale * p[d];
                }
                let t = perlin_signed(dim, q);
                sum += t * amp;
                maxamp += amp;
                amp *= roughness;
                fscale *= lacunarity;
            }
            let rmd = detail - detail.floor();
            if rmd != 0.0 {
                let mut q = [0.0f32; 4];
                for d in 0..dim {
                    q[d] = fscale * p[d];
                }
                let t = perlin_signed(dim, q);
                let sum2 = sum + t * amp;
                if normalize {
                    let a = 0.5 * sum / maxamp + 0.5;
                    let b = 0.5 * sum2 / (maxamp + amp) + 0.5;
                    (1.0 - rmd) * a + rmd * b
                } else {
                    (1.0 - rmd) * sum + rmd * sum2
                }
            } else if normalize {
                0.5 * sum / maxamp + 0.5
            } else {
                sum
            }
        }
        2 => {
            let mut pwr = 1.0f32;
            let mut value = 0.0f32;
            let mut weight = 1.0f32;
            let mut q = p;
            let mut i = 0i32;
            while weight > 0.001 && i <= detail as i32 {
                weight = weight.min(1.0);
                let signal = (perlin_signed(dim, q) + offset) * pwr;
                pwr *= roughness;
                value += weight * signal;
                weight *= gain * signal;
                for value in q.iter_mut().take(dim) {
                    *value *= lacunarity;
                }
                i += 1;
            }
            let rmd = detail - detail.floor();
            if rmd != 0.0 && weight > 0.001 {
                weight = weight.min(1.0);
                let signal = (perlin_signed(dim, q) + offset) * pwr;
                value += rmd * weight * signal;
            }
            value
        }
        3 => {
            let mut pwr = roughness;
            let mut signal = offset - perlin_signed(dim, p).abs();
            signal *= signal;
            let mut value = signal;
            let mut q = p;
            let mut weight;
            for _ in 1..=(detail as i32) {
                for value in q.iter_mut().take(dim) {
                    *value *= lacunarity;
                }
                weight = (signal * gain).clamp(0.0, 1.0);
                signal = offset - perlin_signed(dim, q).abs();
                signal *= signal;
                signal *= weight;
                value += signal * pwr;
                pwr *= roughness;
            }
            value
        }
        4 => {
            let mut pwr = roughness;
            let mut q = p;
            let mut value = offset + perlin_signed(dim, q);
            for value in q.iter_mut().take(dim) {
                *value *= lacunarity;
            }
            for _ in 1..=(detail as i32) {
                let increment = (perlin_signed(dim, q) + offset) * pwr * value;
                value += increment;
                pwr *= roughness;
                for value in q.iter_mut().take(dim) {
                    *value *= lacunarity;
                }
            }
            let rmd = detail - detail.floor();
            if rmd != 0.0 {
                let increment = (perlin_signed(dim, q) + offset) * pwr * value;
                value += rmd * increment;
            }
            value
        }
        _ => 0.0,
    }
}

#[allow(clippy::too_many_arguments)]
pub(super) fn fractal_distorted(
    dim: usize,
    position: [f32; 4],
    detail: f32,
    roughness: f32,
    lacunarity: f32,
    offset: f32,
    gain: f32,
    distortion: f32,
    ty: i32,
    normalize: bool,
) -> f32 {
    fractal_distorted_channels::<1>(dim, position, detail, roughness, lacunarity, offset, gain, distortion, ty, normalize)[0]
}

/// Fractal noise channels share the distorted input; additional channels
/// translate that input by Blender's seeded offsets.
#[allow(clippy::too_many_arguments)]
pub(crate) fn fractal_distorted_channels<const N: usize>(
    dim: usize,
    position: [f32; 4],
    detail: f32,
    roughness: f32,
    lacunarity: f32,
    offset: f32,
    gain: f32,
    distortion: f32,
    ty: i32,
    normalize: bool,
) -> [f32; N] {
    let mut p = position;
    if distortion != 0.0 || !position[..dim].iter().all(|v| v.is_finite()) {
        let d = perlin_distortion(dim, position, distortion);
        for i in 0..dim { p[i] += d[i]; }
    }
    std::array::from_fn(|channel| {
        let mut q = p;
        if channel != 0 {
            let shift = random_offset((dim + channel - 1) as f32, 0, dim);
            for i in 0..dim { q[i] += shift[i]; }
        }
        perlin_select(dim, q, detail, roughness, lacunarity, offset, gain, ty, normalize)
    })
}

#[inline]
fn hash_lanes<const DIM: usize>(k: [u32x4; 4]) -> u32x4 {
    let base = u32x4::splat(0xdeadbeef + ((DIM as u32) << 2) + 13);
    let (mut a, mut b, mut c) = (base + k[0], base + k[1], base + k[2]);
    #[inline(always)]
    fn rot<const N: u32>(v: u32x4) -> u32x4 { (v << N) | (v >> (32 - N)) }
    if DIM == 4 {
        a = (a - c) ^ rot::<4>(c); c += b;
        b = (b - a) ^ rot::<6>(a); a += c;
        c = (c - b) ^ rot::<8>(b); b += a;
        a = (a - c) ^ rot::<16>(c); c += b;
        b = (b - a) ^ rot::<19>(a); a += c;
        c = (c - b) ^ rot::<4>(b); b += a;
        a += k[3];
    }
    c = (c ^ b) - rot::<14>(b);
    a = (a ^ c) - rot::<11>(c);
    b = (b ^ a) - rot::<25>(a);
    c = (c ^ b) - rot::<16>(b);
    a = (a ^ c) - rot::<4>(c);
    b = (b ^ a) - rot::<14>(a);
    (c ^ b) - rot::<24>(b)
}

#[inline]
fn perlin_lanes<const DIM: usize>(p: [f32x4; 4]) -> f32x4 {
    let one = f32x4::splat(1.0);
    let mut integer = [u32x4::splat(0); 4];
    let mut fraction = [f32x4::splat(0.0); 4];
    for axis in 0..DIM {
        let values = p[axis].to_array();
        let q = if values.iter().all(|v| v.abs() < 100_000.0) { p[axis] } else {
            f32x4::new(values.map(|v| v % 100_000.0 + if v.abs() >= 1_000_000.0 { 0.5 } else { 0.0 }))
        };
        let floor = q.floor();
        integer[axis] = u32x4::new(floor.to_array().map(|v| v as i32 as u32));
        fraction[axis] = q - floor;
    }
    let weights = fraction.map(|t| t*t*t*(t*(t*6.0-15.0)+10.0));
    let mut v = [f32x4::splat(0.0); 16];
    for (corner, result) in v.iter_mut().enumerate().take(1 << DIM) {
        let offset = |axis| ((corner >> axis) & 1usize) as u32;
        let hash = hash_lanes::<DIM>(std::array::from_fn(|axis| integer[axis] + offset(axis)));
        let [x,y,z,w] = std::array::from_fn(|axis| fraction[axis] - offset(axis) as f32);
        let neg = |v: f32x4, flag: u32, shift: u32| {
            let sign = (hash & flag) << shift;
            v ^ bytemuck::cast::<u32x4, f32x4>(sign)
        };
        let h = hash & if DIM == 3 { 15 } else { 31 };
        let select = |mask: u32x4, a, b| bytemuck::cast::<u32x4, f32x4>(mask).blend(a,b);
        *result = if DIM == 3 {
            let u = select(h.simd_lt(8), x, y);
            let vt = select((h & 13).simd_eq(12), x, z);
            let v = select(h.simd_lt(4), y, vt);
            neg(u,1,31) + neg(v,2,30)
        } else {
            let u = select(h.simd_lt(24), x, y);
            let v = select(h.simd_lt(16), y, z);
            let s = select(h.simd_lt(8), z, w);
            neg(u,1,31) + neg(v,2,30) + neg(s,4,29)
        };
    }
    for (axis, weight) in weights.into_iter().enumerate().take(DIM) {
        for i in 0..(1 << (DIM - axis - 1)) {
            v[i] = v[2*i] * (one - weight) + v[2*i+1] * weight;
        }
    }
    v[0] * if DIM == 3 { 0.982 } else { 0.8344 }
}

/// Evaluate four independent points of the same fBM field. The octave
/// accumulation and corner interpolation keep Blender's operation order.
pub(super) fn fbm_lanes<const DIM: usize, const N: usize>(
    positions: [[f32; 4]; 4], detail: f32, roughness: f32, lacunarity: f32, normalize: bool,
) -> [[f32; N]; 4] {
    let input: [f32x4; 4] = std::array::from_fn(|axis| f32x4::new(positions.map(|p| p[axis])));
    let channels: [[f32; 4]; N] = std::array::from_fn(|channel| {
        let p = if channel == 0 { input } else {
            let shift = random_offset((DIM + channel - 1) as f32, 0, DIM);
            std::array::from_fn(|i| input[i] + shift[i])
        };
        let (mut amp, mut maxamp, mut scale) = (1.0, 0.0, 1.0);
        let mut sum = f32x4::splat(0.0);
        for _ in 0..=(detail as i32) {
            sum += perlin_lanes::<DIM>(p.map(|v| v * scale)) * amp;
            maxamp += amp;
            amp *= roughness;
            scale *= lacunarity;
        }
        let remainder = detail - detail.floor();
        let normalize_value = |v: f32x4, max| if normalize { v * 0.5 / max + 0.5 } else { v };
        let a = normalize_value(sum, maxamp);
        if remainder == 0.0 { return a.to_array(); }
        let b = normalize_value(sum + perlin_lanes::<DIM>(p.map(|v| v * scale)) * amp, maxamp + amp);
        (a * (1.0 - remainder) + b * remainder).to_array()
    });
    std::array::from_fn(|i| channels.map(|c| c[i]))
}

#[test]
fn gn_noise_fbm_lanes_match_scalar() {
    let p = [[-1.2, 3.5, 0.2, -0.75], [36.7, -0.4, 5.3, 1.0], [0.8, -0.9, 5.7, 0.03], [1_200_015.0, -3.2, 0.74, 19.0]];
    for (detail, rough, octave, norm) in [(0.0,0.5,2.0,true), (2.4,0.67,1.9,true), (5.5,0.46,2.1,false)] {
        for dim in [3,4] {
            let got = if dim == 3 { fbm_lanes::<3,3>(p, detail, rough, octave, norm) } else { fbm_lanes::<4,3>(p, detail, rough, octave, norm) };
            let want = p.map(|v| fractal_distorted_channels::<3>(dim, v, detail, rough, octave, 0.0, 0.0, 0.0, 1, norm));
            assert_eq!(got, want);
        }
    }
}
