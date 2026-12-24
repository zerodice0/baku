//! Native parent emission, from Blender's particle_distribute.cc and jitter_2d.cc.
pub use super::noise::{particle_turbulence, turbulence};
pub use super::rng::{Rng, psys_frand, psys_frand_vec};
use super::{ParentData, math::*, uv_to_w};
use crate::{Value, mesh::Mesh};

pub const MAX_PARTICLES: usize = 1_000_000;
const SEED: u32 = 31415926;

#[path = "particle_grid.rs"]
mod grid;

pub fn distribution_count(part: Value<'_>) -> Option<usize> {
    let count = if part.int("distr") == 2 && part.int("from") != 0 && part.int("type") != 2 {
        let res = usize::try_from(part.int("grid_res")).ok()?;
        if res == 0 {
            return None;
        }
        res.checked_pow(3)?
    } else {
        usize::try_from(part.int("totpart")).ok()?
    };
    (count <= MAX_PARTICLES).then_some(count)
}

#[derive(Clone, Copy, Debug)]
pub struct Root {
    pub element: usize,
    pub weights: [f32; 4],
    pub corners: [u32; 4],
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub birth_index: usize,
}

fn jitter_relax(jit: &mut [[f32; 2]], scratch: &mut [[f32; 2]], radius: f32, radial: bool) {
    for (i, &[x, y]) in jit.iter().enumerate().rev() {
        let (mut dx, mut dy) = (0., 0.);
        for (j, &[u, v]) in jit.iter().enumerate().rev() {
            if i == j {
                continue;
            }
            let (mut a, mut b) = (u - x - 1., v - y - 1.);
            if radial {
                for _ in 0..3 {
                    for _ in 0..3 {
                        if a.abs() < radius && b.abs() < radius {
                            let length = (a * a + b * b).sqrt();
                            if length > 0. && length < radius {
                                dx += a / (length / radius);
                                dy += b / (length / radius);
                            }
                        }
                        a += 1.;
                    }
                    a -= 3.;
                    b += 1.;
                }
            } else {
                for _ in 0..3 {
                    if a.abs() < radius {
                        dx += a * radius;
                    }
                    if b.abs() < radius {
                        dy += b * radius;
                    }
                    a += 1.;
                    b += 1.;
                }
            }
        }
        let divisor = if radial { 18. } else { 2. };
        let (x, y) = (x - dx / divisor, y - dy / divisor);
        scratch[i] = [x - x.floor(), y - y.floor()];
    }
    jit.copy_from_slice(scratch);
}

// Blender's init_mv_jit uses relaxed jitter below 25 samples and a
// Hammersley sequence above it, then shuffles either sequence by system seed.
fn jitter(count: usize, seed: u32, amount: f32) -> Vec<[f32; 2]> {
    let base = SEED.wrapping_add(seed);
    let mut jit = Vec::with_capacity(count);
    if count >= 25 {
        let n = count + 1;
        let mut rng = Rng::new(base.wrapping_add(n as u32));
        let offset = |rng: &mut Rng| f64::from(rng.get_uint32()) / 2147483648.0 + f64::from(amount);
        let (x, y) = (offset(&mut rng), offset(&mut rng));
        jit.extend((0..count).map(|k| {
            [
                ((k as f64 / n as f64 + x) % 1.) as f32,
                ((f64::from((k as u32).reverse_bits()) / 4294967296.0 + y) % 1.) as f32,
            ]
        }));
    } else {
        let n = count as f32;
        let mut rng = Rng::new(base.wrapping_add(count as u32));
        let mut x = 0.;
        let rad = 1. / n.sqrt();
        for i in 0..count {
            let a = x + amount * rad * (0.5 - rng.get_float());
            let b = i as f32 / n + amount * rad * (0.5 - rng.get_float());
            jit.push([a - a.floor(), b - b.floor()]);
            x += n.sqrt() / n;
            x -= x.floor();
        }
        let mut scratch = vec![[0.; 2]; count];
        for _ in 0..4 {
            jitter_relax(&mut jit, &mut scratch, rad, true);
            jitter_relax(&mut jit, &mut scratch, rad, true);
            jitter_relax(&mut jit, &mut scratch, 1. / n, false);
        }
    }
    let mut rng = Rng::new(seed);
    for i in (0..count).rev() {
        jit.swap(i, rng.get_uint32() as usize % count);
    }
    jit
}

fn triangle_ray(p: V3, d: V3, a: V3, b: V3, c: V3) -> Option<f32> {
    let e1 = sub(b, a);
    let e2 = sub(c, a);
    let h = cross(d, e2);
    let determinant = dot(e1, h);
    if determinant.abs() <= 1e-8 {
        return None;
    }
    let s = sub(p, a);
    let u = dot(s, h) / determinant;
    let q = cross(s, e1);
    let v = dot(d, q) / determinant;
    let depth = dot(e2, q) / determinant;
    (u >= 0. && v >= 0. && u + v <= 1. && depth > 1e-6).then_some(depth)
}

pub(super) fn distribute(
    weights: Vec<f32>,
    count: usize,
    random: bool,
    seed: u32,
    mut offsets: Option<&mut [f32]>,
) -> Option<Vec<usize>> {
    let total = weights.iter().filter(|w| **w > 0. && w.is_finite()).sum::<f32>();
    if total == 0. { return Some(Vec::new()); }
    if !total.is_finite() { return None; }
    let inverse = 1. / total;
    let mut cdf = Vec::with_capacity(weights.len());
    let mut sum = 0.;
    for (i, w) in weights.into_iter().enumerate() {
        if w <= 0. || !w.is_finite() { continue; }
        let next = sum + w * inverse;
        if next > sum {
            cdf.push((next, i));
            sum = next;
        }
    }
    if cdf.is_empty() { return Some(Vec::new()); }
    let step = if count < 2 { 0.5 } else { 1. / count as f64 };
    let mut p = if count < cdf.len() { 0.5 / cdf.len() as f64 } else { step * 0.5 };
    let mut rng = Rng::from_random(SEED.wrapping_add(seed));
    let mut out = Vec::with_capacity(count);
    let mut i = 0;
    let limit = cdf.len() - 1;
    for _ in 0..count {
        let sample = if random {
            let sample = rng.get_float() * sum;
            i = cdf.partition_point(|&(w, _)| w < sample).min(limit);
            sample
        } else {
            while i < limit && p > f64::from(cdf[i].0) { i += 1; }
            let sample = p as f32;
            p += step;
            sample
        };
        let index = cdf[i].1;
        if let Some(offsets) = offsets.as_deref_mut() { offsets[index] = sample; }
        out.push(index);
    }
    Some(out)
}

pub fn roots(mesh: &Mesh, system: Value<'_>, part: Value<'_>, count: usize) -> Option<Vec<Root>> {
    if count == 0 {
        return Some(Vec::new());
    }
    if count > MAX_PARTICLES {
        return None;
    }
    let from = part.int("from");
    let flag = part.int("flag");
    let seed = system.int("seed") as u32;
    let hair = part.int("type") == 2;
    let distr = if hair && part.int("distr") == 2 {
        0
    } else {
        part.int("distr")
    };
    if !hair && matches!(from, 1 | 2) && distr == 2 {
        return grid::roots(mesh, system, part);
    }
    if !(0..=2).contains(&from) || (from != 0 && !matches!(distr, 0 | 1)) {
        return None;
    }
    let faces = if from == 0 {
        None
    } else {
        Some(super::faces(mesh)?)
    };
    let n = faces.as_ref().map_or(mesh.positions.len(), Vec::len);
    if n == 0 || n > MAX_PARTICLES {
        return None;
    }
    if from == 2 && n.checked_mul(count)? > 10_000_000 {
        return None;
    }
    let area_weighted = faces.is_some() && flag & (1 << 8) != 0;
    let density = super::group_weights(mesh, system, 0, system.int("vg_neg"));
    let mut weights: Vec<_> = (0..n)
        .map(|i| {
            if area_weighted {
                super::face_area(&mesh.positions, &faces.as_ref().unwrap()[i])
            } else {
                1. / n.min(count) as f32
            }
        })
        .collect();
    if area_weighted {
        let total = weights.iter().sum::<f32>();
        if total <= 0. || !total.is_finite() {
            return None;
        }
        for w in &mut weights {
            *w /= total;
        }
    }
    if let Some(density) = density {
        for (i, w) in weights.iter_mut().enumerate() {
            *w *= if let Some(faces) = &faces {
                let face = &faces[i];
                face.v[..face.n].iter().map(|&v| density[v]).sum::<f32>() / face.n as f32
            } else {
                density[i]
            };
        }
    }
    let use_jitter = faces.is_some() && distr == 0;
    let mut offsets = if use_jitter { vec![0.; n] } else { Vec::new() };
    let mut indices = distribute(weights, count, flag & (1 << 7) != 0, seed,
        use_jitter.then_some(offsets.as_mut_slice()))?;
    if hair && !(part.int("childtype") == 2 && part.float("parents") != 0.) {
        if let Some(faces) = &faces {
            indices.sort_by_key(|&i| faces[i].poly);
        } else {
            indices.sort_unstable();
        }
    }
    let mut rng = Rng::new(SEED.wrapping_add(seed));
    let jit = if use_jitter && !indices.is_empty() {
        let automatic = (count / n * if area_weighted { 2 } else { 1 }).max(3);
        let j = usize::try_from(part.int("userjit")).ok()?;
        let j = if j == 0 { automatic } else { j };
        if j > 2 * MAX_PARTICLES {
            return None;
        }
        if j == 1 {
            vec![[0.5, 0.5]]
        } else {
            jitter(j, seed, part.float("jitfac"))
        }
    } else {
        Vec::new()
    };
    let mut roots = Vec::with_capacity(count);
    for (i, element) in indices.into_iter().enumerate() {
        let Some(faces) = &faces else {
            let normal = mesh.normals.get(element).copied().unwrap_or([0., 0., 1.]);
            roots.push(Root {
                element,
                weights: [1., 0., 0., 0.],
                corners: [u32::MAX; 4],
                position: mesh.positions[element],
                normal,
                birth_index: i,
            });
            continue;
        };
        let face = &faces[element];
        let (u, v) = if distr == 1 {
            (rng.get_float(), rng.get_float())
        } else if jit.len() == 1 && face.n == 3 {
            (1. / 3., 1. / 3.)
        } else {
            let [u, v] = jit[((offsets[element] + i as f32) % jit.len() as f32) as usize];
            (u, v)
        };
        let weights = uv_to_w(u, v, face.n == 4);
        let mut position = super::face_point(&mesh.positions, face, &weights);
        let a = mesh.positions[face.v[0]];
        let b = mesh.positions[face.v[1]];
        let c = mesh.positions[face.v[2]];
        let normal = if face.n == 4 {
            normalize(cross(sub(c, a), sub(mesh.positions[face.v[3]], b)))
        } else {
            normalize(cross(sub(b, a), sub(c, a)))
        };
        let raw_depth = rng.get_float();
        if from == 2 {
            let dir = mul(normal, -1.);
            let mut depth = f32::INFINITY;
            for f in faces {
                let [a, b, c, d] = f.v.map(|v| mesh.positions[v]);
                if let Some(t) = triangle_ray(position, dir, a, b, c) {
                    depth = depth.min(t);
                }
                if f.n == 4
                    && let Some(t) = triangle_ray(position, dir, a, c, d)
                {
                    depth = depth.min(t);
                }
            }
            if depth.is_finite() {
                position = add(
                    position,
                    mul(dir, depth * 0.5 * if distr == 1 { raw_depth } else {
                        jit[(i / 2) % jit.len()][i % 2]
                    }),
                );
            }
        }
        roots.push(Root {
            element,
            weights,
            corners: face.corners,
            position,
            normal,
            birth_index: i,
        });
    }
    Some(roots)
}

pub(super) fn grow_hair(
    mesh: &Mesh,
    system: Value<'_>,
    part: Value<'_>,
    count: usize,
) -> Option<Vec<ParentData>> {
    if !matches!(part.int("from"), 0 | 1)
        || part.int("phystype") != 1
        || part.floats::<3>("ob_vel") != [0.; 3]
        || ["tanfac", "brownfac", "dragfac", "dampfac"]
            .iter()
            .any(|n| part.float(n) != 0.)
    {
        return None;
    }
    let steps = usize::try_from(part.int("hair_step")).ok()?;
    if !(2..=1024).contains(&steps) || (steps + 1).checked_mul(count)? > 4_000_000 {
        return None;
    }
    let duration = 4. * part.float("timetweak");
    let length = duration * part.float("normfac");
    let random = duration * part.float("randfac");
    let seed = system.int("seed");
    let faces = super::faces(mesh)?;
    let from_vert = part.int("from") == 0;
    Some(
        roots(mesh, system, part, count)?
            .into_iter()
            .enumerate()
            .map(|(i, root)| {
                let mut direction = [0., 0., length];
                if random != 0. {
                    let axes = if from_vert {
                        super::vert_frame(root.normal)
                    } else {
                        super::face_mat(&mesh.positions, &faces[root.element]).0
                    };
                    let vector = normalize(psys_frand_vec(seed, i as u32 + 10).map(|v| v * 2. - 1.));
                    direction = madd(direction, axes.map(|axis| dot(axis, vector)), random);
                }
                let keys = (0..=steps)
                    .map(|j| {
                        let t = j as f32 / steps as f32;
                        (mul(direction, t), t * 100.)
                    })
                    .collect();
                ParentData {
                    keys,
                    face: root.element,
                    fuv: root.weights,
                    flag: 0,
                    size: part.float("size")
                        * (1. - part.float("randsize") * psys_frand(seed, i as u32 + 1)),
                }
            })
            .collect(),
    )
}
