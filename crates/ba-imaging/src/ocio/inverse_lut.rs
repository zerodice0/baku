// Adapted from OpenColorIO's inverse 3D LUT renderer.
// SPDX-License-Identifier: BSD-3-Clause
// Copyright Contributors to the OpenColorIO Project.

use glam::{DVec3, Vec3};

#[derive(Clone, Copy)]
struct Bounds { lo: Vec3, hi: Vec3 }

impl Bounds {
    const EMPTY: Self = Self { lo: Vec3::splat(f32::INFINITY), hi: Vec3::splat(f32::NEG_INFINITY) };

    fn include(&mut self, other: Self) {
        self.lo = self.lo.min(other.lo);
        self.hi = self.hi.max(other.hi);
    }

    fn contains(self, p: Vec3) -> bool {
        self.lo.cmple(p).all() && p.cmple(self.hi).all()
    }
}

struct Level {
    sizes: [usize; 3],
    cells: Vec<Bounds>,
}

#[inline]
fn offset([r, g, b]: [usize; 3], sizes: [usize; 3]) -> usize {
    (b * sizes[1] + g) * sizes[0] + r
}

fn indices(sizes: [usize; 3]) -> impl Iterator<Item = [usize; 3]> {
    (0..sizes[2]).flat_map(move |b| {
        (0..sizes[1]).flat_map(move |g| (0..sizes[0]).map(move |r| [r, g, b]))
    })
}

pub(super) struct InverseLut {
    sizes: [usize; 3],
    table: Vec<Vec3>,
    levels: Vec<Level>,
}

impl InverseLut {
    pub(super) fn new(input: [usize; 3], table: &[[f32; 3]]) -> Self {
        let sizes = input.map(|s| s + 2);
        let table: Vec<_> = indices(sizes).map(|i| {
            let source = std::array::from_fn(|axis| i[axis].saturating_sub(1).min(input[axis] - 1));
            let color = Vec3::from_array(table[offset(source, input)]);
            if (0..3).any(|a| i[a] == 0 || i[a] + 1 == sizes[a]) {
                (color - Vec3::splat(0.5)) * 4. + Vec3::splat(0.5)
            } else { color }
        }).collect();
        let mut grid = sizes.map(|s| s - 1);
        let cells = indices(grid).map(|base| {
            let mut bounds = Bounds::EMPTY;
            for corner in indices([2; 3]) {
                let c = table[offset(std::array::from_fn(|i| base[i] + corner[i]), sizes)];
                bounds.include(Bounds { lo: c, hi: c });
            }
            bounds
        }).collect();
        let mut levels = vec![Level { sizes: grid, cells }];
        while grid != [1; 3] {
            let previous = levels.last().unwrap();
            grid = grid.map(|s| s.div_ceil(2));
            let cells = indices(grid).map(|parent| {
                let mut bounds = Bounds::EMPTY;
                for child in indices([2; 3]) {
                    let at = std::array::from_fn(|i| parent[i] * 2 + child[i]);
                    if (0..3).all(|i| at[i] < previous.sizes[i]) {
                        bounds.include(previous.cells[offset(at, previous.sizes)]);
                    }
                }
                bounds
            }).collect();
            levels.push(Level { sizes: grid, cells });
        }
        Self { sizes, table, levels }
    }

    fn invert_cell(&self, base: [usize; 3], target: DVec3) -> Option<[f32; 3]> {
        const EPSILON: f64 = 1e-9;
        // The first two replacements complete the shared factorization.
        // Subsequent replacements visit the six tetrahedra in OCIO's order.
        const REPLACEMENTS: [(usize, [usize; 3]); 8] = [
            (2, [1, 0, 0]), (1, [1, 1, 1]), (0, [1, 1, 0]), (2, [0, 1, 0]),
            (0, [0, 1, 1]), (2, [0, 0, 1]), (0, [1, 0, 1]), (2, [1, 0, 0]),
        ];
        const PATHS: [[usize; 3]; 6] = [[0, 1, 2], [1, 0, 2], [1, 2, 0], [2, 1, 0], [2, 0, 1], [0, 2, 1]];
        let at = |p| self.table[offset(p, self.sizes)].as_dvec3();
        let origin = at(base);
        let mut rhs = (target - origin).to_array();
        let mut u = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
        let (mut rows, mut cols) = ([0, 1, 2], [0, 1, 2]);
        let mut sweeps: [(usize, usize, f64); 24] = [(0, 0, 0.); 24];
        let mut len = 0;
        for (step, (entering, vertex)) in REPLACEMENTS.into_iter().enumerate() {
            let mut delta = (at(std::array::from_fn(|i| base[i] + vertex[i])) - origin).to_array();
            for &(dst, src, factor) in &sweeps[..len] {
                delta[dst] -= factor * delta[src];
            }
            for i in 0..3 {
                u[i][entering] = delta[i];
            }
            let leaving = cols.iter().position(|&col| col == entering).unwrap();
            if leaving == 0 { cols.swap(0, 1); }
            for j in leaving..2 {
                let mut pivot = j;
                let mut magnitude = u[rows[j]][cols[j]].abs();
                for k in j + 1..3 {
                    let m = u[rows[k]][cols[j]].abs();
                    if m > magnitude { (magnitude, pivot) = (m, k); }
                }
                if magnitude < EPSILON {
                    let mut column = j;
                    for h in j + 1..3 {
                        for k in j..3 {
                            let m = u[rows[k]][cols[h]].abs();
                            if m > magnitude { (magnitude, pivot, column) = (m, k, h); }
                        }
                        if magnitude > EPSILON { cols.swap(j, column); }
                    }
                }
                rows.swap(j, pivot);
                let src = rows[j];
                let head = u[src][cols[j]];
                for k in j + 1..3 {
                    let dst = rows[k];
                    let tail = u[dst][cols[j]];
                    if tail.abs() < EPSILON { continue; }
                    let factor = tail / head;
                    u[dst][cols[j]] = 0.;
                    for &col in &cols[j + 1..] { u[dst][col] -= factor * u[src][col]; }
                    rhs[dst] -= factor * rhs[src];
                    sweeps[len] = (dst, src, factor);
                    len += 1;
                }
            }
            if step < 2 { continue; }
            let mut weights = [0.; 3];
            let mut sum = 0.;
            let mut feasible = true;
            for j in (0..3).rev() {
                let row = rows[j];
                let denom = u[row][cols[j]];
                if denom.abs() < EPSILON {
                    if rhs[row].abs() > EPSILON { feasible = false; break; }
                    continue;
                }
                let future: f64 = (j + 1..3).map(|k| u[row][cols[k]] * weights[cols[k]]).sum();
                let w = (rhs[row] - future) / denom;
                sum += w;
                if w < -EPSILON || sum > 1. + EPSILON { feasible = false; break; }
                weights[cols[j]] = w;
            }
            if feasible {
                let [a, b, c] = PATHS[step - 2];
                let mut result = [0.; 3];
                result[c] = weights[1] as f32;
                result[b] = (weights[0] + f64::from(result[c])) as f32;
                result[a] = (weights[2] + f64::from(result[b])) as f32;
                return Some(std::array::from_fn(|i| result[i] + base[i] as f32));
            }
        }
        None
    }

    fn search(&self, level: usize, at: [usize; 3], target: Vec3) -> Option<[f32; 3]> {
        let grid = &self.levels[level];
        if (0..3).any(|i| at[i] >= grid.sizes[i]) || !grid.cells[offset(at, grid.sizes)].contains(target) {
            return None;
        }
        if level == 0 { return self.invert_cell(at, target.as_dvec3()); }
        indices([2; 3]).find_map(|child| {
            self.search(level - 1, std::array::from_fn(|i| at[i] * 2 + child[i]), target)
        })
    }

    pub(super) fn sample(&self, rgb: [f32; 3], min: [f32; 3], max: [f32; 3]) -> [f32; 3] {
        let rgb = Vec3::from_array(rgb.map(|x| x.max(0.).min(1.)));
        let index = self.search(self.levels.len() - 1, [0; 3], rgb).unwrap_or([0.; 3]);
        std::array::from_fn(|i| {
            let dim = (self.sizes[i] - 3) as f32;
            let t = (index[i] - 1.).clamp(0., dim) * dim.recip();
            min[i] + t * (max[i] - min[i])
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_flat_channel_inverts_as_ocio_does() {
        let table: Vec<_> = indices([2; 3]).map(|[r, g, _]| [r as f32, g as f32, 0.5]).collect();
        let inverse = InverseLut::new([2; 3], &table);
        let rgb = inverse.sample([0.5; 3], [0.; 3], [1.; 3]);
        // PyOpenColorIO for the same table: the search leaves the grid along the flat axis.
        assert_eq!(rgb, [0.79999995, 0.79999995, 0.]);
    }
}
