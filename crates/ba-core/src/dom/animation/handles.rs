//! Blender's F-Curve handle calculation (`BKE_fcurve_handles_recalc`).

use super::{KeyData, is_auto_handle};

fn automatic(key: &KeyData) -> bool {
    is_auto_handle(key.handle_left_type) && is_auto_handle(key.handle_right_type)
}

fn aligned(kind: u8) -> bool {
    matches!(kind, 3 | 5)
}

/// Handles of every key as `[left, right]`, for a curve with these settings.
/// `cycle` is the curve's Cycles-modifier state; `constant` its extrapolation.
pub(super) fn fcurve_handles(
    keys: &[KeyData], smoothing: bool, cycle: bool, constant: bool,
) -> Vec<[[f32; 2]; 2]> {
    let mut handles: Vec<_> = keys.iter().map(|k| [k.handle_left, k.handle_right]).collect();
    if keys.len() < 2 {
        return handles;
    }
    let n = keys.len() - 1;
    let cycle = cycle && automatic(&keys[0]) && automatic(&keys[n]);
    // Keys whose handles the smoothing pass must leave alone.
    let mut locked = vec![false; keys.len()];
    let shifted = |i: usize, from: usize, to: usize| {
        [keys[i].frame + (keys[to].frame - keys[from].frame), keys[i].value + (keys[to].value - keys[from].value)]
    };
    let point = |k: &KeyData| [k.frame, k.value];
    for (i, key) in keys.iter().enumerate() {
        let prev = i.checked_sub(1).map(|j| point(&keys[j])).or_else(|| cycle.then(|| shifted(n - 1, n, 0)));
        let next = keys.get(i + 1).map(point).or_else(|| cycle.then(|| shifted(1, 0, n)));
        let handle = &mut handles[i];
        // A handle never reaches its own key's time, where alignment would be lost.
        handle[0][0] = handle[0][0].min((key.frame - 0.001).next_down());
        handle[1][0] = handle[1][0].max((key.frame + 0.001).next_up());
        locked[i] = key_handles(key, prev, next, smoothing, handle);
        if constant && !cycle && (i == 0 || i == n) && automatic(key) {
            handle[0][1] = key.value;
            handle[1][1] = key.value;
            locked[i] = true;
        }
        if prev.is_some_and(|p| p[0] >= key.frame) {
            locked[i] = true;
            if i > 0 {
                locked[i - 1] = true;
            }
        }
    }
    if cycle && (locked[0] || locked[n]) {
        for i in [0, n] {
            handles[i][0][1] = keys[i].value;
            handles[i][1][1] = keys[i].value;
            locked[i] = true;
        }
    }
    if smoothing {
        smooth(keys, &mut handles, &locked, cycle);
    }
    handles
}

/// `calchandleNurb_intern` for one F-Curve key; returns whether auto clamping locked it.
fn key_handles(
    key: &KeyData, prev: Option<[f32; 2]>, next: Option<[f32; 2]>, smoothing: bool,
    handle: &mut [[f32; 2]; 2],
) -> bool {
    let types = [key.handle_left_type, key.handle_right_type];
    if types == [0, 0] || prev.is_none() && next.is_none() {
        return false;
    }
    let p2 = [key.frame, key.value];
    let p1 = prev.unwrap_or_else(|| {
        let n = next.unwrap_or(p2);
        [2.0 * p2[0] - n[0], 2.0 * p2[1] - n[1]]
    });
    let p3 = next.unwrap_or([2.0 * p2[0] - p1[0], 2.0 * p2[1] - p1[1]]);
    let dvec_a = [p2[0] - p1[0], p2[1] - p1[1]];
    let dvec_b = [p3[0] - p2[0], p3[1] - p2[1]];
    let mut len_a = if dvec_a[0] == 0.0 { 1.0 } else { dvec_a[0] };
    let mut len_b = if dvec_b[0] == 0.0 { 1.0 } else { dvec_b[0] };
    let [left, right] = handle;
    let mut locked = false;
    if types.into_iter().any(is_auto_handle) {
        let tvec = [dvec_b[0] / len_b + dvec_a[0] / len_a, dvec_b[1] / len_b + dvec_a[1] / len_a];
        // With smoothing the handle X is a third of the interval.
        let len = if smoothing { 6.0 / 2.5614 } else { tvec[0] } * 2.5614;
        if len != 0.0 {
            if !smoothing {
                len_a = len_a.min(5.0 * len_b);
                len_b = len_b.min(5.0 * len_a);
            }
            let mut violate = [false; 2];
            let neighbors = prev.zip(next).map(|(a, b)| [a[1], b[1]]);
            for (side, out, length, sign) in [(0, &mut *left, len_a / len, -1.0), (1, &mut *right, len_b / len, 1.0)] {
                if !is_auto_handle(types[side]) {
                    continue;
                }
                *out = [p2[0] + sign * tvec[0] * length, p2[1] + sign * tvec[1] * length];
                let Some(values) = neighbors.filter(|_| types[side] == 4) else { continue; };
                let [ydiff1, ydiff2] = values.map(|y| y - p2[1]);
                if (ydiff1 <= 0.0 && ydiff2 <= 0.0) || (ydiff1 >= 0.0 && ydiff2 >= 0.0) {
                    out[1] = p2[1];
                    locked = true;
                    continue;
                }
                // Stay within the neighbour on this side.
                let bound = values[side];
                let beyond = if (side == 0) == (ydiff1 <= 0.0) { bound > out[1] } else { bound < out[1] };
                if beyond {
                    out[1] = bound;
                    violate[side] = true;
                }
            }
            if violate[0] || violate[1] {
                let h1_x = left[0] - p2[0];
                let h2_x = p2[0] - right[0];
                if violate[0] && h1_x != 0.0 {
                    right[1] = p2[1] + ((p2[1] - left[1]) / h1_x) * h2_x;
                } else if violate[1] && h2_x != 0.0 {
                    left[1] = p2[1] + ((p2[1] - right[1]) / h2_x) * h1_x;
                }
            }
        }
    }
    if types[0] == 2 {
        *left = [p2[0] - dvec_a[0] / 3.0, p2[1] - dvec_a[1] / 3.0];
    }
    if types[1] == 2 {
        *right = [p2[0] + dvec_b[0] / 3.0, p2[1] + dvec_b[1] / 3.0];
    }
    if !types.contains(&0) && types.into_iter().any(aligned) {
        align(key, left, right);
    }
    locked
}

fn align(key: &KeyData, left: &mut [f32; 2], right: &mut [f32; 2]) {
    let point = [key.frame, key.value];
    let length = |p: [f32; 2]| {
        let length = (p[0] - point[0]).hypot(p[1] - point[1]);
        if length == 0.0 { 1.0 } else { length }
    };
    let [len_a, len_b] = [length(*left), length(*right)];
    let ratio = len_a / len_b;
    let mirror = |target: &mut [f32; 2], other: [f32; 2], scale: f32| {
        for axis in 0..2 {
            target[axis] = point[axis] + scale * (point[axis] - other[axis]);
        }
    };
    // The selected side leads.
    let order = if key.f1 & 1 != 0 { [1, 0] } else { [0, 1] };
    for side in order {
        if side == 1 && aligned(key.handle_right_type) {
            mirror(right, *left, ratio.recip());
        } else if side == 0 && aligned(key.handle_left_type) {
            mirror(left, *right, ratio);
        }
    }
}

#[derive(Default)]
struct System {
    dx: Vec<f32>,
    dy: Vec<f32>,
    l: Vec<f32>,
    eq: [Vec<f32>; 4],
    base: [Vec<f32>; 4],
    h: Vec<f32>,
    hmin: Vec<f32>,
    hmax: Vec<f32>,
    /// Whether each unknown is locked, and how often it was released.
    locks: Vec<(bool, u8)>,
    work: Vec<f64>,
    adjust: Vec<f32>,
}

/// `BKE_nurb_handle_smooth_fcurve`: solve each run of free auto keys for continuous acceleration.
fn smooth(keys: &[KeyData], handles: &mut [[[f32; 2]; 2]], locked: &[bool], cycle: bool) {
    let total = keys.len();
    let free = |i: usize| automatic(&keys[i]) && !locked[i];
    let cycle = cycle && free(0) && free(total - 1);
    let mut system = System::default();
    let mut search_base = 0;
    if cycle {
        search_base = (1..total - 1).find(|&i| !free(i)).unwrap_or(0);
        if search_base == 0 {
            system.segment(keys, handles, locked, 0, total, true);
            return;
        }
    }
    let (mut start, mut count, mut j) = (search_base, 1, search_base + 1);
    for _ in 1..total {
        if cycle && j == total - 1 {
            j = 0;
        }
        if !free(j) {
            system.segment(keys, handles, locked, start, count + 1, cycle);
            start = j;
            count = 1;
        } else {
            count += 1;
        }
        j += 1;
    }
    if count > 1 {
        system.segment(keys, handles, locked, start, count, cycle);
    }
}

impl System {
    /// `bezier_handle_calc_smooth_fcurve` for `count` keys from `start`, wrapping when cyclic.
    fn segment(
        &mut self, keys: &[KeyData], handles: &mut [[[f32; 2]; 2]], locked: &[bool],
        start: usize, count: usize, cycle: bool,
    ) {
        let total = keys.len();
        if count < 2 || start >= total - 1 {
            return;
        }
        let full = start == 0 && count == total && cycle;
        let last = if start + count > total { start + count - total } else { start + count - 1 };
        let solves = |i: usize, kind: u8, end: bool| kind == 2 || end && is_auto_handle(kind) && !locked[i];
        let mut solve_first = solves(start, keys[start].handle_right_type, start == 0);
        let mut solve_last = solves(last, keys[last].handle_left_type, start + count == total);
        if count == 2 && !full && solve_first == solve_last {
            return;
        }
        // The last key of a cycle is the first one again.
        let step = |j: usize| if cycle && j == total - 1 { 1 } else { j + 1 };
        let clamped = |i: usize| keys[i].handle_left_type == 4 || keys[i].handle_right_type == 4;
        for column in [&mut self.dx, &mut self.dy, &mut self.l, &mut self.h] {
            column.clear();
            column.resize(count, 0.0);
        }
        for column in self.eq.iter_mut() {
            column.clear();
            column.resize(count, 0.0);
        }
        self.hmin.clear();
        self.hmin.resize(count, -f32::MAX);
        self.hmax.clear();
        self.hmax.resize(count, f32::MAX);
        let mut j = start + 1;
        for i in 1..count {
            self.dx[i] = keys[j].frame - keys[j - 1].frame;
            self.dy[i] = keys[j].value - keys[j - 1].value;
            j = step(j);
        }
        if full {
            self.dx[0] = self.dx[count - 1];
            self.dy[0] = self.dy[count - 1];
            self.l[0] = self.dx[1] / self.dx[0];
            self.l[count - 1] = self.l[0];
        } else {
            self.l[0] = 1.0;
            self.l[count - 1] = 1.0;
        }
        for i in 1..count - 1 {
            self.l[i] = self.dx[i + 1] / self.dx[i];
        }
        let (mut clamp, mut j) = (clamped(start), start + 1);
        for i in 1..count {
            let previous = clamp;
            clamp = clamped(j);
            if cycle && j == total - 1 {
                j = 0;
                clamp |= clamped(0);
            }
            bound(&mut self.hmin, &mut self.hmax, i - 1, self.dy[i], previous);
            bound(&mut self.hmin, &mut self.hmax, i, self.dy[i] * self.l[i], clamp);
            j += 1;
        }
        let [a, b, c, d] = &mut self.eq;
        let (l, dx, dy) = (&self.l, &self.dx, &self.dy);
        let continuous = |a: &mut [f32], b: &mut [f32], c: &mut [f32], d: &mut [f32], i: usize| {
            a[i] = l[i] * l[i];
            b[i] = 2.0 * (l[i] + 1.0);
            c[i] = 1.0 / l[i + 1];
            d[i] = dy[i] * l[i] * l[i] + dy[i + 1];
        };
        let mut solve_count = count;
        let (mut first_adjust, mut last_adjust) = (0.0, 0.0);
        if full {
            solve_count = count - 1;
            self.hmin[0] = self.hmin[0].max(self.hmin[solve_count]);
            self.hmax[0] = self.hmax[0].min(self.hmax[solve_count]);
            solve_first = true;
            solve_last = true;
            continuous(a, b, c, d, 0);
        } else {
            // Fixed handles whose X differs from a third of the interval correct their neighbour.
            let adjust = |mut size: [f32; 2], dx: f32| {
                let factor = dx / (size[0] + dx / 3.0);
                if factor < 1.0 {
                    size = [size[0] * factor, size[1] * factor];
                }
                (1.0 - 3.0 * size[0] / dx, size[1])
            };
            if solve_first {
                b[0] = 2.0;
                c[0] = 1.0 / l[1];
                d[0] = dy[1];
            } else {
                let right = handles[start][1];
                let (factor, y) = adjust([right[0] - keys[start].frame, right[1] - keys[start].value], dx[1]);
                first_adjust = factor;
                b[0] = 1.0;
                d[0] = y;
            }
            let i = count - 1;
            if solve_last {
                a[i] = l[i] * l[i];
                b[i] = 2.0 * l[i];
                d[i] = dy[i] * l[i] * l[i];
            } else {
                let left = handles[last][0];
                let (factor, y) = adjust([keys[last].frame - left[0], keys[last].value - left[1]], dx[i]);
                last_adjust = factor;
                b[i] = 1.0;
                d[i] = y;
            }
        }
        for i in 1..count - 1 {
            continuous(a, b, c, d, i);
        }
        if !full {
            if count > 2 || solve_last {
                b[1] += l[1] * first_adjust;
            }
            if count > 2 || solve_first {
                b[count - 2] += last_adjust;
            }
        }
        if !self.solve(solve_count) {
            return;
        }
        if full {
            self.h[count - 1] = self.h[0];
        }
        let mut j = start + 1;
        for i in 1..count - 1 {
            let end = j == total - 1;
            output(keys, handles, j, false, -self.h[i] / self.l[i], end);
            if end {
                j = 0;
            }
            output(keys, handles, j, true, self.h[i], end);
            j += 1;
        }
        if solve_first {
            output(keys, handles, start, true, self.h[0], start == 0);
        }
        if solve_last {
            let dy = -self.h[count - 1] / self.l[count - 1];
            output(keys, handles, last, false, dy, start + count == total);
        }
    }

    /// `tridiagonal_solve_with_limits`: lock values that leave their range, release those
    /// that want to come back.
    fn solve(&mut self, count: usize) -> bool {
        for (base, row) in self.base.iter_mut().zip(&self.eq) {
            base.clear();
            base.extend_from_slice(&row[..count]);
        }
        self.locks.clear();
        self.locks.resize(count, (false, 0));
        self.h.resize(self.eq[0].len(), 0.0);
        loop {
            if !self.cyclic(count) {
                return false;
            }
            let (mut all, mut locked, mut overshoot, mut unlocked) = (false, false, false, false);
            loop {
                for i in 0..count {
                    let h = self.h[i];
                    if h >= self.hmin[i] && h <= self.hmax[i] {
                        continue;
                    }
                    overshoot = true;
                    let target = if h > self.hmax[i] { self.hmax[i] } else { self.hmin[i] };
                    if target != 0.0 || all {
                        self.locks[i].0 = true;
                        self.eq[0][i] = 0.0;
                        self.eq[1][i] = 1.0;
                        self.eq[2][i] = 0.0;
                        self.eq[3][i] = target;
                        locked = true;
                    }
                }
                all = true;
                if !overshoot || locked {
                    break;
                }
            }
            if !locked {
                for i in 0..count {
                    if !self.locks[i].0 || self.locks[i].1 >= 2 {
                        continue;
                    }
                    let [a, b, c, d] = &self.base;
                    let state = a[i] * self.h[(i + count - 1) % count] + b[i] * self.h[i]
                        + c[i] * self.h[(i + 1) % count] - d[i];
                    let relax = -state * b[i];
                    if relax > 0.0 && self.h[i] < self.hmax[i] || relax < 0.0 && self.h[i] > self.hmin[i] {
                        for (row, base) in self.eq.iter_mut().zip(&self.base) {
                            row[i] = base[i];
                        }
                        self.locks[i] = (false, self.locks[i].1 + 1);
                        unlocked = true;
                    }
                }
            }
            if !overshoot && !unlocked {
                return true;
            }
        }
    }

    /// `BLI_tridiagonal_solve_cyclic` into `h`.
    fn cyclic(&mut self, count: usize) -> bool {
        let Self { eq: [a, b, c, d], h, work, adjust, .. } = self;
        let (a, b, c, d) = (&a[..count], &b[..count], &c[..count], &d[..count]);
        let h = &mut h[..count];
        match count {
            0 => false,
            1 => {
                h[0] = d[0] / (a[0] + b[0] + c[0]);
                h[0].is_finite()
            }
            2 => tridiagonal(&[0.0, a[1] + c[1]], b, &[a[0] + c[0], 0.0], d, h, work),
            _ => {
                let (a0, last) = (a[0], c[count - 1]);
                if a0 == 0.0 && last == 0.0 {
                    return tridiagonal(a, b, c, d, h, work);
                }
                let mut diagonal = b.to_vec();
                diagonal[0] -= a0;
                diagonal[count - 1] -= last;
                let mut corner = vec![0.0; count];
                corner[0] = a0;
                corner[count - 1] = last;
                adjust.clear();
                adjust.resize(count, 0.0);
                if !(tridiagonal(a, &diagonal, c, &corner, adjust, work) && tridiagonal(a, &diagonal, c, d, h, work)) {
                    return false;
                }
                let coefficient = (h[0] + h[count - 1]) / (1.0 + adjust[0] + adjust[count - 1]);
                for (x, t) in h.iter_mut().zip(adjust.iter()) {
                    *x -= coefficient * t;
                }
                true
            }
        }
    }
}

fn tridiagonal(a: &[f32], b: &[f32], c: &[f32], d: &[f32], x: &mut [f32], work: &mut Vec<f64>) -> bool {
    let count = x.len();
    work.clear();
    work.resize(count * 2, 0.0);
    let (upper, rhs) = work.split_at_mut(count);
    let mut previous = [f64::from(c[0]) / f64::from(b[0]), f64::from(d[0]) / f64::from(b[0])];
    [upper[0], rhs[0]] = previous;
    for i in 1..count {
        let denominator = f64::from(b[i]) - f64::from(a[i]) * previous[0];
        previous = [f64::from(c[i]) / denominator, (f64::from(d[i]) - f64::from(a[i]) * previous[1]) / denominator];
        [upper[i], rhs[i]] = previous;
    }
    let mut value = previous[1];
    x[count - 1] = value as f32;
    for i in (0..count - 1).rev() {
        value = rhs[i] - upper[i] * value;
        x[i] = value as f32;
    }
    value.is_finite()
}

/// Auto clamping keeps a key's handle from reversing or overshooting its neighbour.
fn bound(hmin: &mut [f32], hmax: &mut [f32], i: usize, dy: f32, clamp: bool) {
    if !clamp {
        return;
    }
    if dy > 0.0 {
        hmax[i] = hmax[i].min(dy);
        hmin[i] = 0.0;
    } else if dy < 0.0 {
        hmax[i] = 0.0;
        hmin[i] = hmin[i].max(dy);
    } else {
        hmin[i] = 0.0;
        hmax[i] = 0.0;
    }
}

fn output(
    keys: &[KeyData], handles: &mut [[[f32; 2]; 2]], i: usize, right: bool, dy: f32, endpoint: bool,
) {
    let key = &keys[i];
    let types = [key.handle_left_type, key.handle_right_type];
    let side = usize::from(right);
    let [own, other] = [types[side], types[1 - side]];
    if !matches!(own, 1 | 2 | 4) {
        return;
    }
    let point = [key.frame, key.value];
    handles[i][side][1] = key.value + dy;
    let new = handles[i][side];
    let opposite = &mut handles[i][1 - side];
    if aligned(other) {
        let length = |p: [f32; 2]| (p[0] - point[0]).hypot(p[1] - point[1]);
        let ratio = length(*opposite) / length(new);
        *opposite = [point[0] + (point[0] - new[0]) * ratio, point[1] + (point[1] - new[1]) * ratio];
    } else if endpoint && matches!(other, 1 | 2 | 4) {
        *opposite = [2.0 * point[0] - new[0], 2.0 * point[1] - new[1]];
    }
}
