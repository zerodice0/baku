use glam::{Vec2, Vec4};
use super::super::pixels::{Data, Shape, frame_pixels, raster};

const TILE: usize = 32;

pub(super) fn apply<'a>(a: &[Data<'a>]) -> Data<'a> {
    let Some(size) = a[0].shape() else { return a[0].clone(); };
    let shutter = a[4].constant("Shutter").unwrap_or([0.; 4])[0].max(0.) * 0.5;
    let amount = Vec4::new(shutter, shutter, -shutter, -shutter);
    let count = (a[3].constant("Samples").unwrap_or([0.; 4])[0] as usize).clamp(1, 256);
    if shutter == 0. { return a[0].clone(); }
    let pixels = |i: usize, x, y| Vec4::from_array(a[i].pixel(size, x, size.h - 1 - y));
    let parts = |v: Vec4| [Vec2::new(v.x, v.y), Vec2::new(v.z, v.w)];
    let tiles = Shape { w: size.w.div_ceil(TILE), h: size.h.div_ceil(TILE) };
    let max = if let Ok(value) = a[1].constant("Speed") {
        let value = parts(Vec4::from_array(value) * amount);
        if value.iter().all(|v| v.length_squared() < 0.25) { return a[0].clone(); }
        Some(value)
    } else { None };
    let mut dilated = Vec::new();
    if max.is_none() {
        let peak = raster(tiles, |tx, ty| {
            let mut peak = [Vec2::ZERO; 2];
            for y in (ty * TILE)..((ty + 1) * TILE).min(size.h) {
                for x in (tx * TILE)..((tx + 1) * TILE).min(size.w) {
                    let vel = parts(pixels(1, x, y));
                    for i in 0..2 {
                        if vel[i].length_squared() > peak[i].length_squared() { peak[i] = vel[i]; }
                    }
                }
            }
            peak
        });
        dilated.resize(tiles.len(), [Vec2::ZERO; 2]);
        let pack = |v: Vec2, x, y| ((v.length().ceil() as usize).min(0x3fff) << 18) | ((x & 511) << 9) | (y & 511);
        for ty in 0..tiles.h {
            for tx in 0..tiles.w {
                for (i, sign) in [shutter, -shutter].into_iter().enumerate() {
                    let v = peak[ty * tiles.w + tx][i] * sign;
                    let endpoint = |p: usize, v: f32, limit| {
                        p.saturating_add_signed((v.signum() * (v.abs() / TILE as f32).ceil()) as isize).min(limit)
                    };
                    let (ex, ey) = (endpoint(tx, v.x, tiles.w - 1), endpoint(ty, v.y, tiles.h - 1));
                    let norm = Vec2::new(-v.y, v.x).normalize_or_zero();
                    for y in ty.min(ey)..=ty.max(ey) {
                        for x in tx.min(ex)..=tx.max(ex) {
                            let delta = Vec2::new(tx as f32 - x as f32, ty as f32 - y as f32);
                            if norm.dot(delta).abs() < std::f32::consts::SQRT_2 {
                                let current = &mut dilated[y * tiles.w + x][i];
                                if pack(*current, x, y) <= pack(v, tx, ty) { *current = v; }
                            }
                        }
                    }
                }
            }
        }
    }
    let dimensions = Vec2::new(size.w as f32, size.h as f32);
    let bilinear = |i: usize, uv: Vec2| {
        let pos = uv * dimensions - Vec2::splat(0.5);
        let base = pos.floor();
        let t = pos - base;
        let get = |x: f32, y: f32| pixels(i, x.clamp(0., dimensions.x - 1.) as usize, y.clamp(0., dimensions.y - 1.) as usize);
        let a = get(base.x, base.y) * (1. - t.x) + get(base.x + 1., base.y) * t.x;
        let b = get(base.x, base.y + 1.) * (1. - t.x) + get(base.x + 1., base.y + 1.) * t.x;
        a * (1. - t.y) + b * t.y
    };
    Data::owned(size, frame_pixels(size, |x, top| {
        let y = size.h - 1 - top;
        let uv = (Vec2::new(x as f32, y as f32) + 0.5) / dimensions;
        let rand = (52.982_918 * (0.067_110_56 * x as f32 + 0.005_837_15 * y as f32).fract()).fract();
        let tile = |p: usize| p.saturating_add_signed((rand * 2. - 8.) as isize) / TILE;
        let max = max.unwrap_or_else(|| dilated[tile(y) * tiles.w + tile(x)]);
        let motion = parts(pixels(1, x, y) * amount);
        let color = pixels(0, x, y);
        if (0..2).all(|i| max[i].length_squared().max(motion[i].length_squared()) < 0.25) {
            return color.to_array();
        }
        let depth = pixels(2, x, y).x;
        let mut fg = Vec4::ZERO;
        let mut bg = Vec4::ZERO;
        let mut weight = Vec2::ZERO;
        let mut hits = 1.;
        let increment = 1. / count as f32;
        for i in 0..2 {
            let center = motion[i];
            let center_len = center.length();
            let peak = if max[i].length_squared() < center.length_squared() { center } else { max[i] };
            for v in [peak, center] {
                let len = v.length();
                if len < 0.5 { continue; }
                let mut t = rand * increment;
                for _ in 0..count {
                    let offset = v * t;
                    let sample_uv = uv - offset / dimensions;
                    let velocity = parts(bilinear(1, sample_uv) * amount)[i];
                    let velocity_len = velocity.length();
                    if velocity_len < 0.5 || offset.dot(velocity) > 0. {
                        let spread = (Vec2::new(center_len, velocity_len) - len * t + 1.).clamp(Vec2::ZERO, Vec2::ONE);
                        let diff = (bilinear(2, sample_uv).x - depth) * 100.;
                        let w = spread * Vec2::new(0.5 + diff, 0.5 - diff).clamp(Vec2::ZERO, Vec2::ONE);
                        let value = bilinear(0, sample_uv);
                        fg += value * w.y;
                        bg += value * w.x;
                        weight += w;
                        hits += 1.;
                    }
                    t += increment;
                }
            }
        }
        let extra = 1. / (50. * count as f32 * 4.);
        bg += color * extra;
        weight.x += extra;
        let blend = (1. - (weight.x + weight.y) / hits).clamp(0., 1.);
        ((fg + bg) / hits + (bg / weight.x) * blend).to_array()
    }))
}
