//! Procedural textures and RGB blending for Geometry Nodes.

use super::super::node_noise::{
    fractal_distorted, hash_float_to_float, hash_float2_to_float,
};
use std::f32::consts::PI;

/// Signed PCG cell randomization, with Blender's wraparound arithmetic.
fn pcg_cell<const N: usize>(cell: [i32; N]) -> [f32; N] {
    let mut v = cell.map(|k| k.wrapping_mul(1_664_525).wrapping_add(1_013_904_223));
    let mix = |v: &mut [i32; N]| {
        if N == 2 {
            v[0] = v[0].wrapping_add(v[1].wrapping_mul(1_664_525));
            v[1] = v[1].wrapping_add(v[0].wrapping_mul(1_664_525));
        } else {
            v[0] = v[0].wrapping_add(v[1].wrapping_mul(v[N - 1]));
            v[1] = v[1].wrapping_add(v[2].wrapping_mul(v[0]));
            v[2] = v[2].wrapping_add(v[0].wrapping_mul(v[1]));
            if N == 4 { v[3] = v[3].wrapping_add(v[1].wrapping_mul(v[2])); }
        }
    };
    mix(&mut v);
    v.iter_mut().for_each(|k| *k ^= *k >> 16);
    mix(&mut v);
    v.map(|k| (k & i32::MAX) as f32 / i32::MAX as f32)
}

#[inline]
fn hash_cell_color(dim: usize, c: [i32; 4]) -> [f32; 3] {
    match dim {
        1 => [
            hash_float_to_float(c[0] as f32),
            hash_float2_to_float([c[0] as f32, 1.0]),
            hash_float2_to_float([c[0] as f32, 2.0]),
        ],
        2 => pcg_cell([c[0], c[1], 0]),
        3 => pcg_cell([c[0], c[1], c[2]]),
        _ => {
            let v = pcg_cell(c);
            [v[0], v[1], v[2]]
        }
    }
}

#[inline]
fn hash_cell_offset(dim: usize, c: [i32; 4]) -> [f32; 4] {
    match dim {
        1 => [hash_float_to_float(c[0] as f32), 0.0, 0.0, 0.0],
        2 => {
            let [x, y] = pcg_cell([c[0], c[1]]);
            [x, y, 0.0, 0.0]
        }
        3 => {
            let [x, y, z] = pcg_cell([c[0], c[1], c[2]]);
            [x, y, z, 0.0]
        }
        _ => pcg_cell(c),
    }
}

#[inline]
fn voronoi_metric(dim: usize, a: [f32; 4], b: [f32; 4], metric: i32, exponent: f32) -> f32 {
    if dim == 1 {
        return (b[0] - a[0]).abs();
    }
    match metric {
        // EUCLIDEAN
        0 => {
            let mut s = 0.0f32;
            for i in 0..dim {
                let d = b[i] - a[i];
                s += d * d;
            }
            s.sqrt()
        }
        // MANHATTAN
        1 => {
            let mut s = 0.0f32;
            for i in 0..dim {
                s += (b[i] - a[i]).abs();
            }
            s
        }
        // CHEBYCHEV
        2 => {
            let mut m = 0.0f32;
            for i in 0..dim {
                m = m.max((b[i] - a[i]).abs());
            }
            m
        }
        // MINKOWSKI
        _ => {
            let mut s = 0.0f32;
            for i in 0..dim {
                s += (b[i] - a[i]).abs().powf(exponent);
            }
            s.powf(1.0 / exponent)
        }
    }
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct VoronoiOut {
    pub distance: f32,
    pub color: [f32; 4],
    pub position: [f32; 4],
    pub radius: f32,
}

#[derive(Clone, Copy, Debug)]
pub(crate) struct VoronoiParams {
    pub dim: usize,
    pub feature: i32,
    pub metric: i32,
    pub normalize: bool,
    pub exponent: f32,
    pub smoothness: f32,
    pub randomness: f32,
}

fn voronoi_single(coord: [f32; 4], p: VoronoiParams) -> VoronoiOut {
    let dim = p.dim.clamp(1, 4);
    let rand = p.randomness.clamp(0.0, 1.0);
    let mut cell = [0i32; 4];
    let mut local = [0.0f32; 4];
    for i in 0..dim {
        let fl = coord[i].floor();
        cell[i] = fl as i32;
        local[i] = coord[i] - fl;
    }

    let feature = if p.feature == 2 && p.smoothness <= 0.0 { 0 } else { p.feature };
    let r_range = if feature == 2 { 2 } else { 1 };
    let rx = -r_range..=r_range;
    let ry = if dim >= 2 { -r_range..=r_range } else { 0..=0 };
    let rz = if dim >= 3 { -r_range..=r_range } else { 0..=0 };
    let rw = if dim >= 4 { -r_range..=r_range } else { 0..=0 };

    match feature {
        // F1 (0) or F2 (1)
        0 | 1 => {
            let mut d1 = f32::MAX;
            let mut d2 = f32::MAX;
            let mut p1 = [0.0f32; 4];
            let mut p2 = [0.0f32; 4];
            let mut o1 = [0i32; 4];
            let mut o2 = [0i32; 4];
            for dw in rw {
                for dz in rz.clone() {
                    for dy in ry.clone() {
                        for dx in rx.clone() {
                            let off = [dx, dy, dz, dw];
                            let c = [
                                cell[0].wrapping_add(dx),
                                cell[1].wrapping_add(dy),
                                cell[2].wrapping_add(dz),
                                cell[3].wrapping_add(dw),
                            ];
                            let h = hash_cell_offset(dim, c);
                            let mut pt = [0.0f32; 4];
                            for i in 0..dim {
                                pt[i] = off[i] as f32 + h[i] * rand;
                            }
                            let d = voronoi_metric(dim, pt, local, p.metric, p.exponent);
                            if d < d1 {
                                d2 = d1;
                                p2 = p1;
                                o2 = o1;
                                d1 = d;
                                p1 = pt;
                                o1 = c;
                            } else if d < d2 {
                                d2 = d;
                                p2 = pt;
                                o2 = c;
                            }
                        }
                    }
                }
            }
            let (dist, pt, oc) = if feature == 0 {
                (d1, p1, o1)
            } else {
                (d2, p2, o2)
            };
            let col = hash_cell_color(dim, oc);
            let mut pos = [0.0f32; 4];
            for i in 0..dim {
                pos[i] = pt[i] + cell[i] as f32;
            }
            VoronoiOut {
                distance: dist,
                color: [col[0], col[1], col[2], 1.0],
                position: pos,
                radius: 0.0,
            }
        }
        // SMOOTH_F1 (2)
        2 => {
            let smooth = p.smoothness.clamp(0.0, 1.0) * 0.5;
            let mut smooth_d = 0.0f32;
            let mut first = true;
            let mut smooth_col = [0.0f32; 3];
            let mut smooth_pos = [0.0f32; 4];
            for dw in rw {
                for dz in rz.clone() {
                    for dy in ry.clone() {
                        for dx in rx.clone() {
                            let off = [dx, dy, dz, dw];
                            let c = [
                                cell[0].wrapping_add(dx),
                                cell[1].wrapping_add(dy),
                                cell[2].wrapping_add(dz),
                                cell[3].wrapping_add(dw),
                            ];
                            let h = hash_cell_offset(dim, c);
                            let mut pt = [0.0f32; 4];
                            for i in 0..dim {
                                pt[i] = off[i] as f32 + h[i] * rand;
                            }
                            let d = voronoi_metric(dim, pt, local, p.metric, p.exponent);
                            let col = hash_cell_color(dim, c);
                            let k = if first { first = false; 1.0 } else {
                                let t = (0.5 + 0.5 * (smooth_d - d) / smooth).clamp(0.0, 1.0);
                                t * t * (3.0 - 2.0 * t)
                            };
                            let corr = smooth * k * (1.0 - k);
                            smooth_d = smooth_d * (1.0 - k) + d * k - corr;
                            let corr = corr / (1.0 + 3.0 * smooth);
                            for i in 0..3 {
                                smooth_col[i] = smooth_col[i] * (1.0 - k) + col[i] * k - corr;
                            }
                            for i in 0..dim {
                                smooth_pos[i] = smooth_pos[i] * (1.0 - k) + pt[i] * k - corr;
                            }
                        }
                    }
                }
            }
            for i in 0..dim {
                smooth_pos[i] += cell[i] as f32;
            }
            VoronoiOut {
                distance: smooth_d,
                color: [smooth_col[0], smooth_col[1], smooth_col[2], 1.0],
                position: smooth_pos,
                radius: 0.0,
            }
        }
        // DISTANCE_TO_EDGE (3)
        3 => {
            if dim == 1 {
                let point = |offset: i32| offset as f32
                    + hash_float_to_float((cell[0].wrapping_add(offset)) as f32) * rand;
                let mid = point(0);
                let edge = |offset| ((mid + point(offset)) * 0.5 - local[0]).abs();
                return VoronoiOut { distance: edge(-1).min(edge(1)), color: [0.0; 4], position: [0.0; 4], radius: 0.0 };
            }
            let mut min_d = f32::MAX;
            let mut vec_to_closest = [0.0f32; 4];
            for dw in rw.clone() {
                for dz in rz.clone() {
                    for dy in ry.clone() {
                        for dx in rx.clone() {
                            let off = [dx, dy, dz, dw];
                            let c = [
                                cell[0].wrapping_add(dx),
                                cell[1].wrapping_add(dy),
                                cell[2].wrapping_add(dz),
                                cell[3].wrapping_add(dw),
                            ];
                            let h = hash_cell_offset(dim, c);
                            let mut v = [0.0f32; 4];
                            let mut d2 = 0.0f32;
                            for i in 0..dim {
                                v[i] = off[i] as f32 + h[i] * rand - local[i];
                                d2 += v[i] * v[i];
                            }
                            if d2 < min_d {
                                min_d = d2;
                                vec_to_closest = v;
                            }
                        }
                    }
                }
            }
            let mut edge_d = f32::MAX;
            for dw in rw {
                for dz in rz.clone() {
                    for dy in ry.clone() {
                        for dx in rx.clone() {
                            let off = [dx, dy, dz, dw];
                            let c = [
                                cell[0].wrapping_add(off[0]),
                                cell[1].wrapping_add(off[1]),
                                cell[2].wrapping_add(off[2]),
                                cell[3].wrapping_add(off[3]),
                            ];
                            let h = hash_cell_offset(dim, c);
                            let mut v = [0.0f32; 4];
                            let mut diff = [0.0f32; 4];
                            let mut diff2 = 0.0f32;
                            for i in 0..dim {
                                v[i] = off[i] as f32 + h[i] * rand - local[i];
                                diff[i] = v[i] - vec_to_closest[i];
                                diff2 += diff[i] * diff[i];
                            }
                            if diff2 > 0.0001 {
                                let inv = 1.0 / diff2.sqrt();
                                let mut proj = 0.0f32;
                                for i in 0..dim {
                                    proj += (vec_to_closest[i] + v[i]) * 0.5 * (diff[i] * inv);
                                }
                                edge_d = edge_d.min(proj);
                            }
                        }
                    }
                }
            }
            VoronoiOut {
                distance: edge_d,
                color: [edge_d, edge_d, edge_d, 1.0],
                position: [0.0; 4],
                radius: 0.0,
            }
        }
        // N_SPHERE_RADIUS (4)
        _ => {
            let mut min_d = 8.0f32;
            let mut closest_pt = [0.0f32; 4];
            let mut closest_off = [0i32; 4];
            for dw in rw.clone() {
                for dz in rz.clone() {
                    for dy in ry.clone() {
                        for dx in rx.clone() {
                            let off = [dx, dy, dz, dw];
                            let c = [
                                cell[0].wrapping_add(dx),
                                cell[1].wrapping_add(dy),
                                cell[2].wrapping_add(dz),
                                cell[3].wrapping_add(dw),
                            ];
                            let h = hash_cell_offset(dim, c);
                            let mut pt = [0.0f32; 4];
                            let mut d2 = 0.0f32;
                            for i in 0..dim {
                                pt[i] = off[i] as f32 + h[i] * rand;
                                let d = pt[i] - local[i];
                                d2 += d * d;
                            }
                            let d = d2.sqrt();
                            if d < min_d {
                                min_d = d;
                                closest_pt = pt;
                                closest_off = off;
                            }
                        }
                    }
                }
            }
            let mut min_other = 8.0f32;
            for dw in rw {
                for dz in rz.clone() {
                    for dy in ry.clone() {
                        for dx in rx.clone() {
                            if dx == 0 && dy == 0 && dz == 0 && dw == 0 {
                                continue;
                            }
                            let off = [
                                closest_off[0] + dx,
                                closest_off[1] + dy,
                                closest_off[2] + dz,
                                closest_off[3] + dw,
                            ];
                            let c = [
                                cell[0].wrapping_add(off[0]),
                                cell[1].wrapping_add(off[1]),
                                cell[2].wrapping_add(off[2]),
                                cell[3].wrapping_add(off[3]),
                            ];
                            let h = hash_cell_offset(dim, c);
                            let mut d2 = 0.0f32;
                            for i in 0..dim {
                                let d = off[i] as f32 + h[i] * rand - closest_pt[i];
                                d2 += d * d;
                            }
                            min_other = min_other.min(d2.sqrt());
                        }
                    }
                }
            }
            let radius = min_other * 0.5;
            VoronoiOut {
                distance: min_d,
                color: [radius, radius, radius, 1.0],
                position: closest_pt,
                radius,
            }
        }
    }
}

/// Evaluate Blender's fractal Voronoi texture at `coord` (already scaled by `scale`).
pub(crate) fn eval_voronoi(
    coord: [f32; 4],
    scale: f32,
    detail: f32,
    roughness: f32,
    lacunarity: f32,
    params: VoronoiParams,
) -> VoronoiOut {
    let mut p = coord;
    for v in p.iter_mut().take(params.dim) {
        *v *= scale;
    }
    let detail = detail.min(15.0);
    let single = params.feature == 4 || roughness == 0. || detail == 0.;
    let octaves = if single { 0 } else { detail.ceil() as i32 };
    let mut amp = 1.0f32;
    let mut max_amp = 0.0f32;
    let mut scale_acc = 1.0f32;
    let mut out_d = 0.0f32;
    let mut out_c = [0.0f32; 3];
    let mut out_p = [0.0f32; 4];
    let max_cell_distance = 0.5 + 0.5 * params.randomness.clamp(0.0, 1.0);
    let mut edge_normalizer = max_cell_distance;
    if params.feature == 3 { out_d = 8.0; }
    let mut out_r = 0.0;
    for i in 0..=octaves {
        let mut q = p;
        for v in q.iter_mut().take(params.dim) {
            *v *= scale_acc;
        }
        let oct = voronoi_single(q, params);
        if single {
            out_d = oct.distance;
            out_c.copy_from_slice(&oct.color[..3]);
            out_p = oct.position;
            out_r = oct.radius;
            max_amp = 1.;
            break;
        }
        let partial = i as f32 > detail;
        let fraction = detail - detail.floor();
        let mix = |a: f32, b: f32, t: f32| a * (1.0 - t) + b * t;
        let complete = |before, after| if partial { mix(before, after, fraction) } else { after };
        if params.feature == 3 {
            edge_normalizer = complete(edge_normalizer, mix(edge_normalizer, max_cell_distance / scale_acc, amp));
            let distance = mix(out_d, (oct.distance / scale_acc).min(out_d), amp);
            out_d = if partial { mix(out_d, out_d.min(distance), fraction) } else { distance };
        } else {
            out_d = complete(out_d, out_d + oct.distance * amp);
            for (color, sample) in out_c.iter_mut().zip(oct.color) {
                *color = complete(*color, *color + sample * amp);
            }
            for (position, sample) in out_p.iter_mut().zip(oct.position).take(params.dim) {
                *position = complete(*position, mix(*position, sample / scale_acc, amp));
            }
            max_amp = complete(max_amp, max_amp + amp);
        }
        scale_acc *= lacunarity;
        amp *= roughness;
    }
    if params.normalize && params.feature == 3 {
        out_d /= edge_normalizer;
    } else if params.normalize && params.feature != 4 {
        let max_d = voronoi_metric(params.dim, [0.0; 4], [max_cell_distance; 4], params.metric, params.exponent)
            * if params.feature == 1 { 2.0 } else { 1.0 };
        out_d /= max_amp * max_d;
        for c in &mut out_c { *c /= max_amp; }
    }
    for v in out_p.iter_mut().take(params.dim) {
        *v = if scale == 0.0 { 0.0 } else { *v / scale };
    }
    VoronoiOut {
        distance: out_d,
        color: [out_c[0], out_c[1], out_c[2], 1.0],
        position: out_p,
        radius: out_r,
    }
}

/// Evaluate Blender's `ShaderNodeTexWave` at `p`.
#[allow(clippy::too_many_arguments)]
pub(crate) fn eval_wave(
    p: [f32; 3],
    scale: f32,
    distortion: f32,
    detail: f32,
    detail_scale: f32,
    detail_roughness: f32,
    phase: f32,
    wave_type: i32,
    bands_dir: i32,
    rings_dir: i32,
    profile: i32,
) -> f32 {
    let sp = p.map(|v| (v * scale + 0.000001) * 0.999999);
    let mut n = if wave_type == 0 {
        // BANDS
        match bands_dir {
            0 => sp[0] * 20.0,
            1 => sp[1] * 20.0,
            2 => sp[2] * 20.0,
            _ => (sp[0] + sp[1] + sp[2]) * 10.0,
        }
    } else {
        // RINGS
        let rp = match rings_dir {
            0 => [0.0, sp[1], sp[2]],
            1 => [sp[0], 0.0, sp[2]],
            2 => [sp[0], sp[1], 0.0],
            _ => sp,
        };
        (rp[0] * rp[0] + rp[1] * rp[1] + rp[2] * rp[2]).sqrt() * 20.0
    };
    n += phase;
    if distortion != 0.0 {
        let dp = [
            sp[0] * detail_scale,
            sp[1] * detail_scale,
            sp[2] * detail_scale,
            0.0,
        ];
        let noise = fractal_distorted(
            3,
            dp,
            detail.clamp(0.0, 15.0),
            detail_roughness.clamp(0.0, 1.0),
            2.0,
            0.0,
            0.0,
            0.0,
            1, // FBM
            true,
        );
        n += distortion * (noise * 2.0 - 1.0);
    }
    match profile {
        // SIN
        0 => 0.5 + 0.5 * (n - 0.5 * PI).sin(),
        // SAW
        1 => {
            let t = (f64::from(n) / std::f64::consts::TAU) as f32;
            t - t.floor()
        }
        // TRI
        _ => {
            let t = (f64::from(n) / std::f64::consts::TAU) as f32;
            (2.0 * (t - (t + 0.5).floor())).abs()
        }
    }
}

pub(crate) fn rgb_to_hsv([r, g, b]: [f32; 3]) -> [f32; 3] {
    let max = r.max(g).max(b);
    let min = r.min(g).min(b);
    let d = max - min;
    let s = if max > 1e-6 { d / max } else { 0.0 };
    let h = if d <= 1e-6 {
        0.0
    } else if max == r {
        ((g - b) / d).rem_euclid(6.0) / 6.0
    } else if max == g {
        ((b - r) / d + 2.0) / 6.0
    } else {
        ((r - g) / d + 4.0) / 6.0
    };
    [h, s, max]
}

pub(crate) fn hsv_to_rgb([h, s, v]: [f32; 3]) -> [f32; 3] {
    let c = v * s;
    let hp = (h.rem_euclid(1.0)) * 6.0;
    let x = c * (1.0 - (hp % 2.0 - 1.0).abs());
    let (r, g, b) = if hp < 1.0 {
        (c, x, 0.0)
    } else if hp < 2.0 {
        (x, c, 0.0)
    } else if hp < 3.0 {
        (0.0, c, x)
    } else if hp < 4.0 {
        (0.0, x, c)
    } else if hp < 5.0 {
        (x, 0.0, c)
    } else {
        (c, 0.0, x)
    };
    let m = v - c;
    [r + m, g + m, b + m]
}

/// Blender's `ramp_blend` (`ShaderNodeMix` with `data_type = RGBA`).
pub(crate) fn mix_color(
    blend_type: i32,
    fac: f32,
    a: [f32; 4],
    b: [f32; 4],
    clamp_factor: bool,
    clamp_result: bool,
) -> [f32; 4] {
    let f = if clamp_factor { fac.clamp(0.0, 1.0) } else { fac };
    let mf = 1.0 - f;
    let mut out = [a[0], a[1], a[2], a[3]];
    match blend_type {
        // MIX
        0 => {
            for i in 0..3 {
                out[i] = mf * a[i] + f * b[i];
            }
        }
        // ADD
        1 => {
            for i in 0..3 {
                out[i] = a[i] + f * b[i];
            }
        }
        // MULTIPLY
        2 => {
            for i in 0..3 {
                out[i] = (mf + f * b[i]) * a[i];
            }
        }
        // SUBTRACT
        3 => {
            for i in 0..3 {
                out[i] = a[i] - f * b[i];
            }
        }
        // SCREEN
        4 => {
            for i in 0..3 {
                out[i] = 1.0 - (mf + f * (1.0 - b[i])) * (1.0 - a[i]);
            }
        }
        // DIVIDE
        5 => {
            for i in 0..3 {
                if b[i] != 0.0 {
                    out[i] = (mf * a[i]) + f * (a[i] / b[i]);
                }
            }
        }
        // DIFFERENCE
        6 => {
            for i in 0..3 {
                out[i] = mf * a[i] + f * (a[i] - b[i]).abs();
            }
        }
        // DARKEN
        7 => {
            for i in 0..3 {
                out[i] = a[i].min(b[i]) * f + a[i] * mf;
            }
        }
        // LIGHTEN
        8 => {
            for i in 0..3 {
                out[i] = a[i].max(b[i] * f);
            }
        }
        // OVERLAY
        9 => {
            for i in 0..3 {
                out[i] = if a[i] < 0.5 {
                    a[i] * (mf + 2.0 * f * b[i])
                } else {
                    1.0 - (mf + 2.0 * f * (1.0 - b[i])) * (1.0 - a[i])
                };
            }
        }
        // DODGE
        10 => {
            for i in 0..3 {
                if a[i] != 0.0 {
                    let tmp = 1.0 - f * b[i];
                    out[i] = if tmp <= 0.0 {
                        1.0
                    } else {
                        (a[i] / tmp).min(1.0)
                    };
                }
            }
        }
        // BURN
        11 => {
            for i in 0..3 {
                let tmp = mf + f * b[i];
                out[i] = if tmp <= 0.0 {
                    0.0
                } else {
                    (1.0 - (1.0 - a[i]) / tmp).clamp(0.0, 1.0)
                };
            }
        }
        // HUE / SATURATION / VALUE / COLOR
        12..=15 => {
            let mut ha = rgb_to_hsv([a[0], a[1], a[2]]);
            let hb = rgb_to_hsv([b[0], b[1], b[2]]);
            match blend_type {
                12 => {
                    if hb[1] != 0.0 {
                        ha[0] = hb[0];
                        let rgb = hsv_to_rgb(ha);
                        for i in 0..3 {
                            out[i] = mf * a[i] + f * rgb[i];
                        }
                    }
                }
                13 => {
                    if ha[1] != 0.0 {
                        ha[1] = mf * ha[1] + f * hb[1];
                        let rgb = hsv_to_rgb(ha);
                        out[0..3].copy_from_slice(&rgb);
                    }
                }
                14 => {
                    ha[2] = mf * ha[2] + f * hb[2];
                    let rgb = hsv_to_rgb(ha);
                    out[0..3].copy_from_slice(&rgb);
                }
                _ => {
                    if hb[1] != 0.0 {
                        let rgb = hsv_to_rgb([hb[0], hb[1], ha[2]]);
                        for i in 0..3 {
                            out[i] = mf * a[i] + f * rgb[i];
                        }
                    }
                }
            }
        }
        // SOFT_LIGHT
        16 => {
            for i in 0..3 {
                let scr = 1.0 - (1.0 - b[i]) * (1.0 - a[i]);
                let soft = (1.0 - a[i]) * b[i] * a[i] + a[i] * scr;
                out[i] = mf * a[i] + f * soft;
            }
        }
        // LINEAR_LIGHT
        17 => {
            for i in 0..3 {
                out[i] = if b[i] > 0.5 {
                    a[i] + f * (2.0 * (b[i] - 0.5))
                } else {
                    a[i] + f * (2.0 * b[i] - 1.0)
                };
            }
        }
        // EXCLUSION
        _ => {
            for i in 0..3 {
                out[i] = (mf * a[i] + f * (a[i] + b[i] - 2.0 * a[i] * b[i])).max(0.0);
            }
        }
    }
    if clamp_result {
        for v in &mut out {
            *v = v.clamp(0.0, 1.0);
        }
    }
    out
}