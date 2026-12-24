//! Grid emission from legacy particle_distribute.cc. Grid cells outside the
//! emitter are discarded after their stable emission indices have been assigned.
use super::{Root, psys_frand, triangle_ray};
use crate::{Value, mesh::Mesh};

pub(super) fn roots(mesh: &Mesh, system: Value<'_>, part: Value<'_>) -> Option<Vec<Root>> {
    let res = usize::try_from(part.int("grid_res")).ok()?;
    let count = super::distribution_count(part)?;
    let volume = part.int("from") == 2;
    let flag = part.int("flag");
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for &p in mesh.positions.iter().skip(1) {
        for j in 0..3 {
            min[j] = min[j].min(p[j]);
            max[j] = max[j].max(p[j]);
        }
    }
    let extent: [f32; 3] = std::array::from_fn(|i| max[i] - min[i]);
    let major = if extent[0] > extent[1] {
        if extent[0] > extent[2] { 0 } else { 2 }
    } else if extent[1] > extent[2] {
        1
    } else {
        2
    };
    let step = extent[major] / res as f32;
    if !step.is_finite() || step <= 0. {
        return None;
    }
    let n: [usize; 3] = std::array::from_fn(|j| {
        if j == major {
            res
        } else {
            ((extent[j] / step).ceil() as usize).clamp(1, res)
        }
    });
    let half = extent.map(|d| d.min(step) * 0.5);
    let first: [f32; 3] = std::array::from_fn(|j| min[j] + half[j]);
    let id = |index: [usize; 3]| (index[0] * res + index[1]) * res + index[2];
    let axes = if volume { 1 } else { 3 };
    let ray_count: usize = (0..axes).map(|j| n[(j + 1) % 3] * n[(j + 2) % 3]).sum();
    let faces = super::super::faces(mesh)?;
    if faces.len().saturating_mul(ray_count) > 20_000_000 {
        return None;
    }
    let mut hits = vec![0u32; count];
    for axis in 0..axes {
        let u = (axis + 1) % 3;
        let v = (axis + 2) % 3;
        let mut direction = [0.; 3];
        direction[axis] = 1.;
        let length = extent[axis] + 0.002 * step;
        for i in 0..n[u] {
            for j in 0..n[v] {
                let mut index = [0; 3];
                index[u] = i;
                index[v] = j;
                let mut ray = first;
                ray[u] += i as f32 * step;
                ray[v] += j as f32 * step;
                ray[axis] = min[axis] - 0.001 * step;
                let cell = |t: f32| (((t / length) * n[axis] as f32) as usize).min(n[axis] - 1);
                for face in &faces {
                    let [a, b, c, d] = face.v.map(|i| mesh.positions[i]);
                    let first = triangle_ray(ray, direction, a, b, c)
                        .filter(|&t| t <= length)
                        .map(cell);
                    if let Some(hit) = first {
                        index[axis] = hit;
                        hits[id(index)] += 1;
                    }
                    if face.n == 4 && (volume || first.is_none()) {
                        if let Some(hit) = triangle_ray(ray, direction, a, c, d)
                            .filter(|&t| t <= length)
                            .map(cell)
                            && Some(hit) != first
                        {
                            index[axis] = hit;
                            hits[id(index)] += 1;
                        }
                    }
                }
                if volume {
                    index[axis] = 0;
                    let mut inside = hits[id(index)] & 1 != 0;
                    if inside {
                        hits[id(index)] += 1;
                    }
                    for k in 0..n[axis] {
                        index[axis] = k;
                        let slot = &mut hits[id(index)];
                        let odd = *slot & 1 != 0;
                        *slot = u32::from(inside || odd);
                        inside ^= odd;
                    }
                }
            }
        }
    }
    let invert = flag & (1 << 26) != 0;
    let hex = flag & (1 << 24) != 0;
    let randomness = step * part.float("grid_rand");
    let seed = system.int("seed");
    let mut roots = Vec::new();
    for i in 0..n[0] {
        for j in 0..n[1] {
            for k in 0..n[2] {
                let index = [i, j, k];
                let birth_index = id(index);
                if (hits[birth_index] != 0) == invert {
                    continue;
                }
                let mut position = std::array::from_fn(|d| first[d] + index[d] as f32 * step);
                if hex {
                    position[0] += ((j & 1) + (k & 1)) as f32 * step * 0.5;
                    position[1] += (k & 1) as f32 * step * 0.5;
                }
                if randomness != 0. {
                    for (v, axis) in position.iter_mut().zip(0..3) {
                        *v += randomness * (psys_frand(seed, birth_index as u32 + 31 + axis) - 0.5);
                    }
                }
                roots.push(Root {
                    element: usize::MAX,
                    weights: [0.; 4],
                    corners: [u32::MAX; 4],
                    position,
                    normal: [0.; 3],
                    birth_index,
                });
            }
        }
    }
    Some(roots)
}
