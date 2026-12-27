//! Sparse Cholesky for the normal equations of conformal unwrapping.
//!
//! Each triangle is one complex equation `sum g_j z_j = 0` over `z = u + iv`,
//! so the system `G^H G z = rhs` is Hermitian with one complex unknown per
//! vertex. It is ordered by nested dissection and factored up-looking.

use super::ConformalTriangle;
use glam::{DMat2, DVec2, DVec3};

const NONE: u32 = u32::MAX;
/// Sets this small are not worth dissecting further.
const LEAF: usize = 64;

/// `conj(a) * b`.
#[inline]
fn conj_mul(a: DVec2, b: DVec2) -> DVec2 {
    DVec2::new(a.x * b.x + a.y * b.y, a.x * b.y - a.y * b.x)
}
#[inline]
fn mul(a: DVec2, b: DVec2) -> DVec2 {
    DVec2::new(a.x * b.x - a.y * b.y, a.x * b.y + a.y * b.x)
}

/// Neighbors of every vertex through shared equations.
struct Graph {
    start: Vec<u32>,
    list: Vec<u32>,
}

impl Graph {
    fn new(n: usize, rows: &[ConformalTriangle]) -> Self {
        Self::from_pairs(n, || {
            rows.iter().flat_map(|row| {
                let [a, b, c] = row.points;
                [(a, b), (b, c), (c, a)]
                    .into_iter()
                    .filter(|&(a, b)| a != b && a != ConformalTriangle::FIXED && b != ConformalTriangle::FIXED)
            })
        })
    }

    fn from_pairs<I: Iterator<Item = (u32, u32)>>(n: usize, pairs: impl Fn() -> I) -> Self {
        let mut start = vec![0u32; n + 1];
        for (a, b) in pairs() {
            start[a as usize + 1] += 1;
            start[b as usize + 1] += 1;
        }
        for i in 0..n {
            start[i + 1] += start[i];
        }
        let mut fill = start.clone();
        let mut list = vec![0; start[n] as usize];
        for (a, b) in pairs() {
            for (from, to) in [(a, b), (b, a)] {
                list[fill[from as usize] as usize] = to;
                fill[from as usize] += 1;
            }
        }
        // Interior edges arrive twice.
        let mut out = 0;
        let mut from = 0;
        for i in 0..n {
            let to = start[i + 1] as usize;
            let around = &mut list[from..to];
            around.sort_unstable();
            start[i] = out as u32;
            let mut previous = NONE;
            for k in from..to {
                if list[k] != previous {
                    previous = list[k];
                    list[out] = previous;
                    out += 1;
                }
            }
            from = to;
        }
        start[n] = out as u32;
        list.truncate(out);
        Self { start, list }
    }

    #[inline]
    fn around(&self, v: u32) -> &[u32] {
        &self.list[self.start[v as usize] as usize..self.start[v as usize + 1] as usize]
    }
}

/// Geometric nested dissection: split a set across its longest axis and order
/// both halves before the vertices joining them.
struct Dissection<'a> {
    graph: &'a Graph,
    points: &'a [DVec3],
    /// Marks the upper half of the set being split.
    upper: Vec<u32>,
    stamp: u32,
}

impl Dissection<'_> {
    fn order(&mut self, set: &mut [u32]) {
        if set.len() <= LEAF {
            return;
        }
        let points = self.points;
        let (lo, hi) = set.iter().fold((DVec3::MAX, DVec3::MIN), |(lo, hi), &v| {
            (lo.min(points[v as usize]), hi.max(points[v as usize]))
        });
        let extent = hi - lo;
        let axis = if extent.x >= extent.y && extent.x >= extent.z { 0 } else if extent.y >= extent.z { 1 } else { 2 };
        let half = set.len() / 2;
        set.select_nth_unstable_by(half, |&a, &b| {
            points[a as usize][axis].total_cmp(&points[b as usize][axis]).then(a.cmp(&b))
        });
        self.stamp += 1;
        for &v in &set[half..] {
            self.upper[v as usize] = self.stamp;
        }
        // Move the lower vertices that touch the upper half to the very end.
        let mut inner = 0;
        for i in 0..half {
            if !self.graph.around(set[i]).iter().any(|&w| self.upper[w as usize] == self.stamp) {
                set.swap(inner, i);
                inner += 1;
            }
        }
        set[inner..].rotate_left(half - inner);
        let (lower, rest) = set.split_at_mut(inner);
        self.order(lower);
        let upper = rest.len() - (half - inner);
        self.order(&mut rest[..upper]);
    }
}

/// Columns of row `k`'s factor entries, in elimination order, from the tail of
/// `stack`. `column` lists the matrix rows above the diagonal of column `k`.
fn reach(column: &[u32], k: usize, parent: &[u32], mark: &mut [u32], path: &mut Vec<u32>, stack: &mut [u32]) -> usize {
    let mut top = stack.len();
    mark[k] = k as u32;
    for &row in column {
        let mut i = row;
        path.clear();
        while mark[i as usize] != k as u32 {
            path.push(i);
            mark[i as usize] = k as u32;
            i = parent[i as usize];
        }
        for &p in path.iter().rev() {
            top -= 1;
            stack[top] = p;
        }
    }
    top
}

pub(super) struct Factor {
    order: Vec<u32>,
    start: Vec<usize>,
    row: Vec<u32>,
    values: Vec<DVec2>,
}

pub(super) fn factorize(points: &[DVec3], rows: &[ConformalTriangle]) -> Option<Factor> {
    let n = points.len();
    let graph = Graph::new(n, rows);
    let mut old: Vec<u32> = (0..n as u32).collect();
    Dissection { graph: &graph, points, upper: vec![0; n], stamp: 0 }.order(&mut old);
    let mut new = vec![0u32; n];
    for (i, &v) in old.iter().enumerate() {
        new[v as usize] = i as u32;
    }

    // Upper triangle of the permuted matrix by column.
    let mut start = vec![0u32; n + 1];
    for k in 0..n {
        let above = graph.around(old[k]).iter().filter(|&&w| (new[w as usize] as usize) < k).count();
        start[k + 1] = start[k] + above as u32;
    }
    let mut row_of = vec![0u32; start[n] as usize];
    for k in 0..n {
        let mut at = start[k] as usize;
        for &w in graph.around(old[k]) {
            if (new[w as usize] as usize) < k {
                row_of[at] = new[w as usize];
                at += 1;
            }
        }
    }
    drop(graph);
    let mut value = vec![DVec2::ZERO; row_of.len()];
    let mut diagonal = vec![0f64; n];
    for row in rows {
        for (a, &i) in row.points.iter().enumerate() {
            if i == ConformalTriangle::FIXED {
                continue;
            }
            let column = new[i as usize] as usize;
            diagonal[column] += row.gradients[a].length_squared();
            for (b, &j) in row.points.iter().enumerate() {
                if j == ConformalTriangle::FIXED || j == i {
                    continue;
                }
                let r = new[j as usize];
                if (r as usize) < column {
                    let span = start[column] as usize..start[column + 1] as usize;
                    if let Some(at) = row_of[span.clone()].iter().position(|&v| v == r) {
                        value[span.start + at] += conj_mul(row.gradients[b], row.gradients[a]);
                    }
                }
            }
        }
    }
    drop(new);
    for d in &mut diagonal {
        if *d == 0. {
            *d = 1.;
        }
    }

    // Elimination tree, then the factor's column sizes.
    let mut parent = vec![NONE; n];
    let mut ancestor = vec![NONE; n];
    for k in 0..n {
        for &row in &row_of[start[k] as usize..start[k + 1] as usize] {
            let mut i = row;
            while i != NONE && (i as usize) < k {
                let next = ancestor[i as usize];
                ancestor[i as usize] = k as u32;
                if next == NONE {
                    parent[i as usize] = k as u32;
                }
                i = next;
            }
        }
    }
    drop(ancestor);
    let mut mark = vec![NONE; n];
    let mut path = Vec::new();
    let mut stack = vec![0u32; n];
    let mut size = vec![1usize; n];
    for k in 0..n {
        let column = &row_of[start[k] as usize..start[k + 1] as usize];
        let top = reach(column, k, &parent, &mut mark, &mut path, &mut stack);
        for &i in &stack[top..] {
            size[i as usize] += 1;
        }
    }
    let mut lower = vec![0usize; n + 1];
    for k in 0..n {
        lower[k + 1] = lower[k] + size[k];
    }
    drop(size);
    // Each column holds its reciprocal diagonal first, then entries by row.
    let mut factor_row = vec![0u32; lower[n]];
    let mut factor = vec![DVec2::ZERO; lower[n]];
    let mut filled: Vec<usize> = lower[..n].to_vec();
    let mut work = vec![DVec2::ZERO; n];
    mark.fill(NONE);
    for k in 0..n {
        let span = start[k] as usize..start[k + 1] as usize;
        for p in span.clone() {
            work[row_of[p] as usize] = value[p];
        }
        let mut d = diagonal[k];
        let top = reach(&row_of[span], k, &parent, &mut mark, &mut path, &mut stack);
        for &i in &stack[top..] {
            let i = i as usize;
            let y = std::mem::take(&mut work[i]) * factor[lower[i]].x;
            for p in lower[i] + 1..filled[i] {
                work[factor_row[p] as usize] -= mul(factor[p], y);
            }
            d -= y.length_squared();
            let p = filled[i];
            filled[i] += 1;
            factor_row[p] = k as u32;
            factor[p] = DVec2::new(y.x, -y.y);
        }
        if !(d > diagonal[k] * 1e-14 && d.is_finite()) {
            return None;
        }
        let p = filled[k];
        filled[k] += 1;
        factor_row[p] = k as u32;
        factor[p] = DVec2::new(d.sqrt().recip(), 0.);
    }

    Some(Factor { order: old, start: lower, row: factor_row, values: factor })
}

/// Up-looking sparse block LDLᵀ for SLIM's symmetric 2×2 vertex couplings.
/// Its ordering, elimination reach, and storage are reused across iterations.
pub(super) struct BlockFactor {
    order: Vec<u32>,
    permutation: Vec<u32>,
    upper: Vec<usize>,
    upper_row: Vec<u32>,
    coefficients: Vec<DMat2>,
    lower: Vec<usize>,
    lower_row: Vec<u32>,
    factors: Vec<DMat2>,
    reach: Vec<u32>,
    reach_start: Vec<usize>,
    filled: Vec<usize>,
    inverse: Vec<DMat2>,
    work: Vec<DMat2>,
    solution: Vec<DVec2>,
}

impl BlockFactor {
    pub(super) fn new(points: &[DVec3], tris: &[[usize; 3]], pinned: &[bool]) -> Option<Self> {
        let n = points.len();
        let graph = Graph::from_pairs(n, || tris.iter().flat_map(|&[a, b, c]| {
            [(a, b), (b, c), (c, a)].into_iter()
                .filter(|&(i, j)| i != j && !pinned[i] && !pinned[j])
                .map(|(i, j)| (i as u32, j as u32))
        }));
        let mut order: Vec<_> = (0..n as u32).collect();
        Dissection { graph: &graph, points, upper: vec![0; n], stamp: 0 }.order(&mut order);
        let mut permutation = vec![0; n];
        for (i, &j) in order.iter().enumerate() { permutation[j as usize] = i as u32; }
        let mut upper = Vec::with_capacity(n + 1);
        let mut upper_row = Vec::new();
        upper.push(0);
        for (k, &j) in order.iter().enumerate() {
            upper_row.extend(graph.around(j).iter().map(|&i| permutation[i as usize]).filter(|&i| (i as usize) < k));
            upper.push(upper_row.len());
        }
        drop(graph);
        let mut parent = vec![NONE; n];
        let mut ancestor = vec![NONE; n];
        for k in 0..n {
            for &row in &upper_row[upper[k]..upper[k + 1]] {
                let mut i = row;
                while i != NONE && (i as usize) < k {
                    let next = std::mem::replace(&mut ancestor[i as usize], k as u32);
                    if next == NONE { parent[i as usize] = k as u32; }
                    i = next;
                }
            }
        }
        let mut mark = vec![NONE; n];
        let mut path = Vec::new();
        let mut stack = vec![0u32; n];
        let mut sizes = vec![0; n];
        let mut reach_start = Vec::with_capacity(n + 1);
        let mut schedule = Vec::new();
        reach_start.push(0);
        for k in 0..n {
            let top = reach(&upper_row[upper[k]..upper[k + 1]], k, &parent, &mut mark, &mut path, &mut stack);
            // Keep memory bounded for a dense separator or a single huge island.
            if schedule.len() + n - top > 1 << 20 { return None; }
            for &i in &stack[top..] { sizes[i as usize] += 1; }
            schedule.extend_from_slice(&stack[top..]);
            reach_start.push(schedule.len());
        }
        let mut lower = vec![0; n + 1];
        for k in 0..n { lower[k + 1] = lower[k] + sizes[k]; }
        let coefficients = vec![DMat2::ZERO; upper_row.len()];
        let filled = lower[..n].to_vec();
        Some(Self {
            order, permutation, upper, upper_row, coefficients, filled,
            lower_row: vec![0; lower[n]], factors: vec![DMat2::ZERO; lower[n]], lower,
            reach: schedule, reach_start, inverse: vec![DMat2::ZERO; n],
            work: vec![DMat2::ZERO; n], solution: vec![DVec2::ZERO; n],
        })
    }

    pub(super) fn clear(&mut self) { self.coefficients.fill(DMat2::ZERO); }

    /// Each edge contributes a symmetric block, so only one matrix half is stored.
    pub(super) fn add_edge(&mut self, i: usize, j: usize, value: DMat2) {
        let i = self.permutation[i];
        let j = self.permutation[j];
        let (row, column) = (i.min(j), i.max(j) as usize);
        let start = self.upper[column];
        let index = self.upper_row[start..self.upper[column + 1]].iter().position(|&r| r == row).unwrap();
        self.coefficients[start + index] += value;
    }

    pub(super) fn solve(&mut self, diagonal: &[DMat2], rhs: &[DVec2], out: &mut [DVec2]) -> bool {
        let n = self.order.len();
        self.filled.copy_from_slice(&self.lower[..n]);
        self.work.fill(DMat2::ZERO);
        for k in 0..n {
            let old = self.order[k] as usize;
            for p in self.upper[k]..self.upper[k + 1] {
                self.work[self.upper_row[p] as usize] = self.coefficients[p];
            }
            let mut d = diagonal[old];
            for &i in &self.reach[self.reach_start[k]..self.reach_start[k + 1]] {
                let i = i as usize;
                let w = std::mem::replace(&mut self.work[i], DMat2::ZERO);
                let u = self.inverse[i] * w;
                for p in self.lower[i]..self.filled[i] {
                    self.work[self.lower_row[p] as usize] -= self.factors[p] * w;
                }
                d -= w.transpose() * u;
                let p = self.filled[i];
                self.filled[i] += 1;
                self.lower_row[p] = k as u32;
                self.factors[p] = u.transpose();
            }
            let det = d.determinant();
            if d.x_axis.x <= 0. || det <= 0. || !det.is_finite() { return false; }
            self.inverse[k] = d.inverse();
            self.solution[k] = rhs[old];
        }
        for k in 0..n {
            let z = self.solution[k];
            for p in self.lower[k]..self.lower[k + 1] {
                self.solution[self.lower_row[p] as usize] -= self.factors[p] * z;
            }
        }
        for k in (0..n).rev() {
            let mut z = self.inverse[k] * self.solution[k];
            for p in self.lower[k]..self.lower[k + 1] {
                z -= self.factors[p].transpose() * self.solution[self.lower_row[p] as usize];
            }
            self.solution[k] = z;
        }
        if !self.solution.iter().all(|v| v.is_finite()) { return false; }
        for (&old, &z) in self.order.iter().zip(&self.solution) { out[old as usize] = z; }
        true
    }
}

impl Factor {
    /// Vertices not used by any equation receive zero. Leaves `x` untouched on failure.
    pub(super) fn solve(&self, rhs: &[DVec2], x: &mut [DVec2]) -> bool {
        let Self { order, start, row, values } = self;
        let mut z: Vec<_> = order.iter().map(|&v| rhs[v as usize]).collect();
        for k in 0..order.len() {
            z[k] *= values[start[k]].x;
            let head = z[k];
            for p in start[k] + 1..start[k + 1] {
                z[row[p] as usize] -= mul(values[p], head);
            }
        }
        for k in (0..order.len()).rev() {
            let mut sum = z[k];
            for p in start[k] + 1..start[k + 1] {
                sum -= conj_mul(values[p], z[row[p] as usize]);
            }
            z[k] = sum * values[start[k]].x;
        }
        if !z.iter().all(|v| v.is_finite()) {
            return false;
        }
        for (&v, value) in order.iter().zip(z) {
            x[v as usize] = value;
        }
        true
    }
}
