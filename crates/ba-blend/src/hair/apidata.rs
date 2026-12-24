//! Legacy texture noise from Blender's blenlib/intern/noise_c.cc (GPL-2.0-or-later).
use super::noise::{hash_pnt, new_perlin};
use super::noise_tables::HASH;

pub fn blender_noise(p: [f32; 3]) -> f32 {
    let base = p.map(f32::floor);
    let cell = base.map(|x| x as i32);
    let d = std::array::from_fn::<_, 3, _>(|i| p[i] - base[i]);
    let off = d.map(|v| [v, v - 1.]);
    let curve = |v: f32, sign: f32| {
        let s = v * v;
        1. - 3. * s + sign * 2. * s * v
    };
    let w = off.map(|[a, b]| [curve(a, 1.), curve(b, -1.)]);
    let hash = |v: i32| i32::from(HASH[(v & 255) as usize]);
    let mut n = 0.5;
    for x in 0..2 {
        for y in 0..2 {
            for z in 0..2 {
                let i = hash(
                    hash(cell[0].wrapping_add(x as i32)) + ((cell[1].wrapping_add(y as i32)) & 255),
                );
                let h = GRADIENTS[hash(i + ((cell[2].wrapping_add(z as i32)) & 255)) as usize];
                n += w[0][x]
                    * w[1][y]
                    * w[2][z]
                    * (h[0] * off[0][x] + h[1] * off[1][y] + h[2] * off[2][z]);
            }
        }
    }
    n.clamp(0., 1.)
}

pub fn cell_color(p: [f32; 3]) -> [f32; 3] {
    let [x, y, z] = p.map(|x| ((x + 0.000001) * 1.00001).floor() as i32);
    hash_pnt(x, y, z)
}

pub fn voronoi_metric(p: [f32; 3], metric: i64, e: f32) -> [(f32, [f32; 3]); 4] {
    let [ix, iy, iz] = p.map(|v| v.floor().clamp(-1e9, 1e9) as i32);
    let mut nearest = [(f32::MAX, [0.; 3]); 4];
    for x in ix - 1..=ix + 1 {
        for y in iy - 1..=iy + 1 {
            for z in iz - 1..=iz + 1 {
                let c = hash_pnt(x, y, z);
                let q = [x as f32 + c[0], y as f32 + c[1], z as f32 + c[2]];
                let [a, b, c] = std::array::from_fn(|i| (p[i] - q[i]).abs());
                let s = a * a + b * b + c * c;
                let d = match metric {
                    1 => s,
                    2 => a + b + c,
                    3 => a.max(b.max(c)),
                    4 => {
                        let t = a.sqrt() + b.sqrt() + c.sqrt();
                        t * t
                    }
                    5 => (a * a * a * a + b * b * b * b + c * c * c * c)
                        .sqrt()
                        .sqrt(),
                    6 => (a.powf(e) + b.powf(e) + c.powf(e)).powf(1. / e),
                    _ => s.sqrt(),
                };
                if let Some(i) = nearest.iter().position(|(v, _)| d < *v) {
                    for j in (i + 1..4).rev() {
                        nearest[j] = nearest[j - 1];
                    }
                    nearest[i] = (d, q);
                }
            }
        }
    }
    nearest
}

pub fn signed_noise(p: [f32; 3], basis: i64) -> f32 {
    match basis {
        1 => crate::noise::perlin_original(p),
        2 => new_perlin(p[0], p[1], p[2]),
        3..=8 => {
            let [(a, _), (b, _), (c, _), (d, _)] = voronoi_metric(p, 0, 2.);
            2. * match basis {
                3 => a,
                4 => b,
                5 => c,
                6 => d,
                7 => b - a,
                _ => ((b - a) * 10.).min(1.),
            } - 1.
        }
        14 => {
            let [x, y, z] = p.map(|x| ((x + 0.000001) * 1.00001).floor() as i32 as u32);
            let n = x
                .wrapping_add(y.wrapping_mul(1301))
                .wrapping_add(z.wrapping_mul(314159));
            let n = n ^ (n << 13);
            let v = n
                .wrapping_mul(n.wrapping_mul(n).wrapping_mul(15731).wrapping_add(789221))
                .wrapping_add(1376312589);
            2. * (v as f32 / 4294967296.) - 1.
        }
        _ => 2. * blender_noise(p) - 1.,
    }
}

include!("apidata_gradients.in");

pub struct TextureRng(super::rng::Rng);
impl TextureRng {
    pub fn new() -> Self {
        let seed = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .map_or(0, |d| d.subsec_nanos());
        Self(super::rng::Rng::from_random(seed))
    }
    pub fn sample(&mut self) -> u32 {
        self.0.get_uint32()
    }
}
