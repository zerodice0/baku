//! The `BLI` routines Blender's packer depends on, kept order-exact: ties in
//! the sorts, the heap and the hull decide which layout wins.

use glam::Vec2;

/// libstdc++ `std::stable_sort`. The packer's size comparator is not
/// transitive, so only this merge order reproduces Blender's island order.
pub(super) fn stable_sort<T: Copy>(v: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    if v.len() < 2 {
        return;
    }
    let half = v.len().div_ceil(2);
    let mut buffer = Vec::with_capacity(half);
    let (a, b) = v.split_at_mut(half);
    merge_sort(a, &mut buffer, less);
    merge_sort(b, &mut buffer, less);
    if a.len() <= b.len() {
        buffer.clear();
        buffer.extend_from_slice(a);
        let (mut i, mut j, mut out) = (0, half, 0);
        while i < buffer.len() && j < v.len() {
            if less(&v[j], &buffer[i]) {
                v[out] = v[j];
                j += 1;
            } else {
                v[out] = buffer[i];
                i += 1;
            }
            out += 1;
        }
        v[out..out + buffer.len() - i].copy_from_slice(&buffer[i..]);
    } else {
        buffer.clear();
        buffer.extend_from_slice(b);
        let (mut i, mut j, mut out) = (half, buffer.len(), v.len());
        while i > 0 && j > 0 {
            out -= 1;
            if less(&buffer[j - 1], &v[i - 1]) {
                v[out] = v[i - 1];
                i -= 1;
            } else {
                v[out] = buffer[j - 1];
                j -= 1;
            }
        }
        v[out - j..out].copy_from_slice(&buffer[..j]);
    }
}

fn merge_sort<T: Copy>(v: &mut [T], buffer: &mut Vec<T>, less: &impl Fn(&T, &T) -> bool) {
    const CHUNK: usize = 7;
    for chunk in v.chunks_mut(CHUNK) {
        insertion_sort(chunk, less);
    }
    if v.len() <= CHUNK {
        return;
    }
    buffer.clear();
    buffer.extend_from_slice(v);
    let mut step = CHUNK;
    while step < v.len() {
        merge_loop(v, buffer, step, less);
        step *= 2;
        merge_loop(buffer, v, step, less);
        step *= 2;
    }
}

fn insertion_sort<T: Copy>(v: &mut [T], less: &impl Fn(&T, &T) -> bool) {
    for i in 1..v.len() {
        let value = v[i];
        if less(&value, &v[0]) {
            v.copy_within(0..i, 1);
            v[0] = value;
        } else {
            let mut j = i;
            while less(&value, &v[j - 1]) {
                v[j] = v[j - 1];
                j -= 1;
            }
            v[j] = value;
        }
    }
}

fn merge_loop<T: Copy>(from: &[T], to: &mut [T], step: usize, less: &impl Fn(&T, &T) -> bool) {
    let merge = |a: &[T], b: &[T], out: &mut [T]| {
        let (mut i, mut j, mut k) = (0, 0, 0);
        while i < a.len() && j < b.len() {
            if less(&b[j], &a[i]) {
                out[k] = b[j];
                j += 1;
            } else {
                out[k] = a[i];
                i += 1;
            }
            k += 1;
        }
        let rest = a.len() - i;
        out[k..k + rest].copy_from_slice(&a[i..]);
        out[k + rest..].copy_from_slice(&b[j..]);
    };
    let mut at = 0;
    while from.len() - at >= 2 * step {
        let (a, b) = from[at..at + 2 * step].split_at(step);
        merge(a, b, &mut to[at..at + 2 * step]);
        at += 2 * step;
    }
    let (a, b) = from[at..].split_at(step.min(from.len() - at));
    merge(a, b, &mut to[at..]);
}

/// `BLI_qsort_r` (FreeBSD's quicksort); ties keep the order it leaves them in.
pub(super) fn qsort<T: Copy>(v: &mut [T], cmp: &impl Fn(T, T) -> i32) {
    fn insertion<T: Copy>(v: &mut [T], cmp: &impl Fn(T, T) -> i32) {
        for m in 1..v.len() {
            let mut l = m;
            while l > 0 && cmp(v[l - 1], v[l]) > 0 {
                v.swap(l, l - 1);
                l -= 1;
            }
        }
    }
    let med3 = |v: &[T], a: usize, b: usize, c: usize| {
        if cmp(v[a], v[b]) < 0 {
            if cmp(v[b], v[c]) < 0 { b } else if cmp(v[a], v[c]) < 0 { c } else { a }
        } else if cmp(v[b], v[c]) > 0 {
            b
        } else if cmp(v[a], v[c]) < 0 {
            a
        } else {
            c
        }
    };
    let mut v = v;
    loop {
        let n = v.len();
        if n < 7 {
            insertion(v, cmp);
            return;
        }
        let mut pm = n / 2;
        if n > 7 {
            let (mut pl, mut pn) = (0, n - 1);
            if n > 40 {
                let d = n / 8;
                pl = med3(v, pl, pl + d, pl + 2 * d);
                pm = med3(v, pm - d, pm, pm + d);
                pn = med3(v, pn - 2 * d, pn - d, pn);
            }
            pm = med3(v, pl, pm, pn);
        }
        v.swap(0, pm);
        let (mut pa, mut pb) = (1usize, 1usize);
        let (mut pc, mut pd) = (n - 1, n - 1);
        let mut swapped = false;
        loop {
            while pb <= pc {
                let r = cmp(v[pb], v[0]);
                if r > 0 {
                    break;
                }
                if r == 0 {
                    swapped = true;
                    v.swap(pa, pb);
                    pa += 1;
                }
                pb += 1;
            }
            while pb <= pc {
                let r = cmp(v[pc], v[0]);
                if r < 0 {
                    break;
                }
                if r == 0 {
                    swapped = true;
                    v.swap(pc, pd);
                    pd -= 1;
                }
                pc -= 1;
            }
            if pb > pc {
                break;
            }
            v.swap(pb, pc);
            swapped = true;
            pb += 1;
            pc -= 1;
        }
        if !swapped {
            insertion(v, cmp);
            return;
        }
        let r = pa.min(pb - pa);
        for k in 0..r {
            v.swap(k, pb - r + k);
        }
        let r = (pd - pc).min(n - pd - 1);
        for k in 0..r {
            v.swap(pb + k, n - r + k);
        }
        let left = pb - pa;
        if left > 1 {
            qsort(&mut v[..left], cmp);
        }
        let right = pd - pc;
        if right <= 1 {
            return;
        }
        v = &mut v[n - right..];
    }
}

fn is_left(p0: Vec2, p1: Vec2, p2: Vec2) -> f32 {
    (p1.x - p0.x) * (p2.y - p0.y) - (p2.x - p0.x) * (p1.y - p0.y)
}

/// `BLI_convexhull_2d`: indices of the counter-clockwise hull.
pub(super) fn convex_hull(points: &[Vec2]) -> Vec<u32> {
    if points.len() < 2 {
        return (0..points.len() as u32).collect();
    }
    let mut map: Vec<u32> = (0..points.len() as u32).collect();
    map.sort_unstable_by(|&a, &b| {
        let (a, b) = (points[a as usize], points[b as usize]);
        a.y.partial_cmp(&b.y)
            .unwrap_or(std::cmp::Ordering::Equal)
            .then_with(|| a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal))
    });
    let sorted: Vec<Vec2> = map.iter().map(|&i| points[i as usize]).collect();
    let mut stack = hull_sorted(&sorted);
    // Drop concave "ears" left where the chain closes.
    let (mut bot, mut top) = (0, stack.len() - 1);
    while top >= bot + 2 {
        let at = |i: usize| sorted[stack[i] as usize];
        if is_left(at(top - 1), at(bot), at(top)) >= 0. {
            top -= 1;
        } else if is_left(at(top), at(bot + 1), at(bot)) >= 0. {
            bot += 1;
        } else {
            break;
        }
    }
    stack.truncate(top + 1);
    stack.drain(..bot);
    for index in &mut stack {
        *index = map[*index as usize];
    }
    stack
}

/// Andrew's monotone chain over points sorted by ascending Y then X.
fn hull_sorted(points: &[Vec2]) -> Vec<u32> {
    fn push(points: &[Vec2], stack: &mut Vec<u32>, index: usize) {
        while stack.len() > 1 {
            let top = stack.len() - 1;
            let (a, b) = (points[stack[top - 1] as usize], points[stack[top] as usize]);
            if is_left(a, points[index], b) >= 0. {
                stack.pop();
            } else {
                break;
            }
        }
        stack.push(index as u32);
    }
    let count = points.len();
    let at = |i: usize| points[i];
    let mut stack = Vec::new();
    let maxmax = count - 1;
    let xmin = points[0].x;
    let mut i = 1;
    while i <= maxmax && points[i].x == xmin {
        i += 1;
    }
    let minmax = i - 1;
    if minmax == maxmax {
        push(points, &mut stack, 0);
        if points[minmax].y != points[0].y {
            push(points, &mut stack, minmax);
        }
        return stack;
    }
    let xmax = points[maxmax].x;
    let mut maxmin = maxmax;
    while maxmin > 0 && points[maxmin - 1].x == xmax {
        maxmin -= 1;
    }
    push(points, &mut stack, 0);
    let turns_left = |stack: &[u32], i: usize| {
        let top = stack.len() - 1;
        is_left(at(stack[top - 1] as usize), at(stack[top] as usize), at(i)) > 0.
    };
    let mut i = minmax + 1;
    while i <= maxmin {
        if !(i < maxmin && is_left(at(0), at(maxmin), at(i)) >= 0.) {
            while stack.len() > 1 && !turns_left(&stack, i) {
                stack.pop();
            }
            push(points, &mut stack, i);
        }
        i += 1;
    }
    if maxmax != maxmin {
        push(points, &mut stack, maxmax);
    }
    let bot = stack.len() - 1;
    let mut i = maxmin;
    while i > minmax {
        i -= 1;
        if i > minmax && is_left(at(maxmax), at(minmax), at(i)) >= 0. {
            continue;
        }
        while stack.len() - 1 > bot && !turns_left(&stack, i) {
            stack.pop();
        }
        if points[i] == points[stack[0] as usize] {
            return stack;
        }
        push(points, &mut stack, i);
    }
    if minmax != 0 && stack[0] != 0 {
        push(points, &mut stack, 0);
    }
    stack
}

/// The direction of an edge, or zero when it is too short to have one.
fn unit(v: Vec2) -> Option<Vec2> {
    let len = v.x * v.x + v.y * v.y;
    (len > 1.0e-35).then(|| v / len.sqrt())
}

/// Folds any direction into the quadrant with positive sine and cosine.
fn canonical(s: Vec2) -> Vec2 {
    if s.x < 0. {
        if s.y < 0. {
            -s
        } else if s.x == -1. && s.y == 0. {
            Vec2::new(-s.x, s.y)
        } else {
            Vec2::new(s.y, -s.x)
        }
    } else if s.y < 0. {
        Vec2::new(-s.y, s.x)
    } else if s.x == 0. && s.y == 1. {
        Vec2::new(s.y, s.x)
    } else {
        s
    }
}

#[derive(Clone, Copy, Default)]
struct Angle {
    sincos: Vec2,
    canonical: Vec2,
    index: usize,
}

/// `hull_angle_canonical_cmp(a, b) > 0`.
fn angle_after(a: Angle, b: Angle) -> bool {
    if a.canonical.x != b.canonical.x {
        a.canonical.x > b.canonical.x
    } else if a.canonical.y != b.canonical.y {
        a.canonical.y < b.canonical.y
    } else {
        a.index < b.index
    }
}

/// `BLI_convexhull_aabb_fit_points_2d_as_sincos`: the (sine, cosine) of the
/// rotation giving the smallest axis-aligned box.
pub(in crate::bmesh::uv) fn aabb_fit_sincos(points: &[Vec2]) -> Vec2 {
    let identity = Vec2::new(0., 1.);
    let hull: Vec<Vec2> = convex_hull(points).into_iter().map(|i| points[i as usize]).collect();
    let n = hull.len();
    if n <= 1 {
        return identity;
    }
    // Rotating calipers over the four extremes, visiting angles in order.
    let mut index = [[0usize; 2]; 2];
    let mut range = [[hull[0].x; 2], [hull[0].y; 2]];
    for (i, p) in hull.iter().enumerate().skip(1) {
        for axis in 0..2 {
            if range[axis][0] < p[axis] {
                range[axis][0] = p[axis];
                index[axis][0] = i;
            }
            if range[axis][1] > p[axis] {
                range[axis][1] = p[axis];
                index[axis][1] = i;
            }
        }
    }
    for (axis, sides) in index.iter_mut().enumerate() {
        for side in sides {
            let original = *side;
            let mut current = original;
            loop {
                let previous = (current + n - 1) % n;
                if previous == original {
                    break;
                }
                if let Some(s) = unit(hull[current] - hull[previous])
                    && (s[axis].abs() > 0.5 || canonical(s).x != 1.)
                {
                    break;
                }
                current = previous;
                *side = current;
            }
        }
    }
    // Step order: west, east, south, north, each stopping at the next extreme.
    let start = [index[0][0], index[0][1], index[1][0], index[1][1]];
    let limit = [start[2], start[3], start[1], start[0]];
    let mut cursor = start.map(Some);
    let mut angle = start.map(|index| Angle { index, ..Angle::default() });
    let step = |k: usize, cursor: &mut [Option<usize>; 4], angle: &mut [Angle; 4]| -> bool {
        while let Some(current) = cursor[k] {
            if current == limit[k] {
                break;
            }
            let next = (current + 1) % n;
            cursor[k] = Some(next);
            if let Some(sincos) = unit(hull[next] - hull[current]) {
                angle[k] = Angle { sincos, canonical: canonical(sincos), index: current };
                return true;
            }
        }
        cursor[k] = None;
        false
    };
    let mut queue = [0usize; 4];
    let mut queued = 0;
    let insert = |k: usize, queue: &mut [usize; 4], queued: &mut usize, angle: &[Angle; 4]| {
        let mut at = 0;
        while at < *queued && angle_after(angle[queue[at]], angle[k]) {
            at += 1;
        }
        queue.copy_within(at..*queued, at + 1);
        queue[at] = k;
        *queued += 1;
    };
    for k in 0..4 {
        if step(k, &mut cursor, &mut angle) {
            insert(k, &mut queue, &mut queued, &angle);
        }
    }
    let mut bounds = [[angle[1].index, angle[0].index], [angle[2].index, angle[3].index]];
    let extent = |sincos: Vec2, axis: usize, max: bool, at: &mut usize| {
        let value = |i: usize| {
            let p = hull[i];
            if axis == 0 { sincos.x * p.x + sincos.y * p.y } else { sincos.y * p.x - sincos.x * p.y }
        };
        let (start, mut best) = (*at, value(*at));
        for count in 1..n {
            let test = (start + count) % n;
            let v = value(test);
            if if max { v < best } else { v > best } {
                break;
            }
            best = v;
            *at = test;
        }
        best
    };
    let (mut area_best, mut sincos_best, mut index_best) = (f32::MAX, identity, usize::MAX);
    while queued > 0 {
        let k = queue[0];
        let c = angle[k].canonical;
        let x = [extent(c, 0, false, &mut bounds[0][0]), extent(c, 0, true, &mut bounds[0][1])];
        let y = [extent(c, 1, false, &mut bounds[1][0]), extent(c, 1, true, &mut bounds[1][1])];
        let area = (x[1] - x[0]) * (y[1] - y[0]);
        if area < area_best || (area == area_best && angle[k].index < index_best) {
            area_best = area;
            sincos_best = angle[k].sincos;
            index_best = angle[k].index;
        }
        queue.copy_within(1..queued, 0);
        queued -= 1;
        if step(k, &mut cursor, &mut angle) {
            insert(k, &mut queue, &mut queued, &angle);
        }
    }
    sincos_best
}

#[derive(Clone, Copy, Default)]
pub(super) struct BoxPack {
    pub w: f32,
    pub h: f32,
    pub x: f32,
    pub y: f32,
}

const NONE: u32 = u32::MAX;
// Box corners; a vertex's `free` flags and box links use the same order.
const BL: usize = 0;
const TR: usize = 1;
const TL: usize = 2;
const BR: usize = 3;
const BLF: u8 = 1;
const TRF: u8 = 2;
const TLF: u8 = 4;
const BRF: u8 = 8;

#[derive(Clone, Copy)]
struct Vert {
    x: f32,
    y: f32,
    free: u8,
    used: bool,
    bias: f32,
    /// The box lying to the top-right, bottom-left, ... of this vertex, by corner.
    boxes: [u32; 4],
    intersected: [u32; 4],
}

struct Boxes {
    verts: Vec<Vert>,
    corners: Vec<[u32; 4]>,
}

impl Boxes {
    fn lo(&self, i: usize) -> Vec2 {
        let v = &self.verts[self.corners[i][BL] as usize];
        Vec2::new(v.x, v.y)
    }
    fn hi(&self, i: usize) -> Vec2 {
        let v = &self.verts[self.corners[i][TR] as usize];
        Vec2::new(v.x, v.y)
    }
    fn overlap(&self, a: usize, b: usize) -> bool {
        const EPSILON: f32 = 0.0000001;
        let (al, ah, bl, bh) = (self.lo(a), self.hi(a), self.lo(b), self.hi(b));
        !(al.x + EPSILON >= bh.x
            || al.y + EPSILON >= bh.y
            || ah.x - EPSILON <= bl.x
            || ah.y - EPSILON <= bl.y)
    }
    fn set_x(&mut self, i: usize, lo: f32, hi: f32) {
        let c = self.corners[i];
        for (corner, x) in [(BL, lo), (TL, lo), (TR, hi), (BR, hi)] {
            self.verts[c[corner] as usize].x = x;
        }
    }
    fn set_y(&mut self, i: usize, lo: f32, hi: f32) {
        let c = self.corners[i];
        for (corner, y) in [(BL, lo), (BR, lo), (TR, hi), (TL, hi)] {
            self.verts[c[corner] as usize].y = y;
        }
    }
    /// Box `a`'s `av` corner and box `b`'s `bv` corner coincide: keep the used one.
    fn merge(&mut self, a: u32, av: usize, b: u32, bv: usize, mask: u8) {
        let at = self.corners[a as usize][av];
        let bt = self.corners[b as usize][bv];
        let (keep, drop) = if self.verts[at as usize].used { (at, bt) } else { (bt, at) };
        let free = self.verts[drop as usize].free;
        self.verts[keep as usize].free &= free & !mask;
        self.corners[a as usize][av] = keep;
        self.corners[b as usize][bv] = keep;
    }
    fn mask(&mut self, b: u32, corner: usize, mask: u8) {
        let v = self.corners[b as usize][corner] as usize;
        self.verts[v].free &= !mask;
    }
}

/// `BLI_box_pack_2d` without its own box sorting; returns the packed size.
pub(super) fn box_pack(boxes: &mut [BoxPack]) -> Vec2 {
    let len = boxes.len();
    if len == 0 {
        return Vec2::ZERO;
    }
    let blank = Vert { x: 0., y: 0., free: 0, used: false, bias: 0., boxes: [NONE; 4], intersected: [NONE; 4] };
    let mut all = Boxes { verts: vec![blank; 4 * len], corners: Vec::with_capacity(len) };
    for i in 0..len {
        let base = 4 * i;
        all.corners.push([base as u32, base as u32 + 1, base as u32 + 2, base as u32 + 3]);
        // Each corner may not receive a box overlapping its own.
        for (k, (inner, own)) in [(TRF, TR), (BLF, BL), (BRF, BR), (TLF, TL)].into_iter().enumerate() {
            let v = &mut all.verts[base + k];
            v.free = (BLF | TRF | TLF | BRF) & !inner;
            v.boxes[own] = i as u32;
        }
    }
    let bias = |v: &mut Vert| v.bias = (v.x * v.y) * 0.000001;
    all.verts[BL].free = 0;
    all.verts[BR].free &= !(BLF | BRF);
    all.verts[TL].free &= !(BLF | TLF);
    let mut total = Vec2::new(boxes[0].w, boxes[0].h);
    all.set_x(0, 0., 0. + boxes[0].w);
    all.set_y(0, 0., 0. + boxes[0].h);
    boxes[0].x = 0.;
    boxes[0].y = 0.;
    for v in &mut all.verts[..4] {
        v.used = true;
        bias(v);
    }
    let mut order: Vec<u32> = vec![1, 2, 3];
    order.reserve(3 * len);
    for index in 1..len {
        let (w, h) = (boxes[index].w, boxes[index].h);
        let verts = &all.verts;
        qsort(&mut order, &|a, b| {
            let (a, b) = (&verts[a as usize], &verts[b as usize]);
            match (a.free == 0, b.free == 0) {
                (true, true) => return 0,
                (true, false) => return 1,
                (false, true) => return -1,
                (false, false) => (),
            }
            let a1 = (a.x + w).max(a.y + h) + a.bias;
            let a2 = (b.x + w).max(b.y + h) + b.bias;
            i32::from(a1 > a2) - i32::from(a1 < a2)
        });
        // Strip vertices with no free quadrant from the end.
        let mut last = order.len() - 1;
        while last != 0 && all.verts[order[last] as usize].free == 0 {
            last -= 1;
        }
        order.truncate(last + 1);

        let mut intersecting = true;
        let mut i = 0;
        while i < order.len() && intersecting {
            let vert = order[i];
            let mut j = 0;
            while j < 4 && intersecting {
                let v = vert as usize;
                if all.verts[v].free & (1 << j) == 0 {
                    j += 1;
                    continue;
                }
                let (x, y) = (all.verts[v].x, all.verts[v].y);
                match j {
                    BL | TL => all.set_x(index, x - w, x),
                    _ => all.set_x(index, x, x + w),
                }
                match j {
                    BL | BR => all.set_y(index, y - h, y),
                    _ => all.set_y(index, y, y + h),
                }
                intersecting = false;
                let lo = all.lo(index);
                let cached = all.verts[v].intersected[j];
                if lo.x < 0. || lo.y < 0. || (cached != NONE && all.overlap(index, cached as usize)) {
                    intersecting = true;
                } else if let Some(hit) = (0..index).find(|&other| all.overlap(index, other)) {
                    all.verts[v].intersected[j] = hit as u32;
                    intersecting = true;
                }
                if !intersecting {
                    total = total.max(all.hi(index));
                    all.verts[v].free &= !(1 << j);
                    let corner = match j {
                        TR => BL,
                        TL => BR,
                        BR => TL,
                        _ => TR,
                    };
                    all.corners[index][corner] = vert;
                    all.verts[v].boxes[j] = index as u32;
                    place_flags(&mut all, boxes, index, vert);
                    for k in all.corners[index] {
                        let v = &mut all.verts[k as usize];
                        if !v.used {
                            v.used = true;
                            bias(v);
                            order.push(k);
                        }
                    }
                    let lo = all.lo(index);
                    boxes[index].x = lo.x;
                    boxes[index].y = lo.y;
                }
                j += 1;
            }
            i += 1;
        }
    }
    total
}

/// Retire the quadrants a newly placed box dominates.
fn place_flags(all: &mut Boxes, boxes: &[BoxPack], index: usize, vert: u32) {
    const MERGE: f32 = 0.00001;
    let lo = all.lo(index);
    if lo.x <= 0. {
        all.mask(index as u32, TL, TLF | BLF);
        all.mask(index as u32, BL, TLF | BLF);
    } else if lo.y <= 0. {
        all.mask(index as u32, BL, BRF | BLF);
        all.mask(index as u32, BR, BRF | BLF);
    }
    let new = index as u32;
    let v = vert as usize;
    let adjacent = |all: &Boxes, a: usize, b: usize| {
        let (a, b) = (all.verts[v].boxes[a], all.verts[v].boxes[b]);
        (a != NONE && b != NONE && (a == new || b == new)).then_some((a, b))
    };
    let h = |b: u32| boxes[b as usize].h;
    let w = |b: u32| boxes[b as usize].w;
    if let Some((tl, tr)) = adjacent(all, TL, TR) {
        if (h(tl) - h(tr)).abs() < MERGE {
            all.merge(tr, TL, tl, TR, BLF | BRF);
        } else if h(tl) > h(tr) {
            all.mask(tr, TL, TLF | BLF);
        } else {
            all.mask(tl, TR, TRF | BRF);
        }
    } else if let Some((bl, br)) = adjacent(all, BL, BR) {
        if (h(bl) - h(br)).abs() < MERGE {
            all.merge(bl, BR, br, BL, TRF | TLF);
        } else if h(bl) > h(br) {
            all.mask(br, BL, TLF | BLF);
        } else {
            all.mask(bl, BR, TRF | BRF);
        }
    }
    if let Some((tl, bl)) = adjacent(all, TL, BL) {
        if (w(tl) - w(bl)).abs() < MERGE {
            all.merge(bl, TL, tl, BL, TRF | BRF);
        } else if w(tl) > w(bl) {
            all.mask(bl, TL, TLF | TRF);
        } else {
            all.mask(tl, BL, BLF | BRF);
        }
    } else if let Some((tr, br)) = adjacent(all, TR, BR) {
        if (w(tr) - w(br)).abs() < MERGE {
            all.merge(br, TR, tr, BR, TLF | BLF);
        } else if w(tr) > w(br) {
            all.mask(br, TR, TLF | TRF);
        } else {
            all.mask(tr, BR, BLF | BRF);
        }
    }
}

fn cross_tri(a: Vec2, b: Vec2, c: Vec2) -> f32 {
    (a.x - b.x) * (b.y - c.y) + (a.y - b.y) * (c.x - b.x)
}

fn distance(a: Vec2, b: Vec2) -> f32 {
    let d = a - b;
    (d.x * d.x + d.y * d.y).sqrt()
}

/// `BLI_polyfill_beautify_quad_rotate_calc_ex`: negative when turning the
/// diagonal 2-4 into 1-3 improves the pair. Also returns the area scale.
pub(in crate::bmesh::uv) fn rotate_cost(v1: Vec2, v2: Vec2, v3: Vec2, v4: Vec2) -> (f32, f32) {
    const ZERO: f32 = 1e-12;
    let a234 = cross_tri(v2, v3, v4);
    let a241 = cross_tri(v2, v4, v1);
    let a123 = cross_tri(v1, v2, v3);
    let a134 = cross_tri(v1, v3, v4);
    let area = (a234.abs() + a241.abs() + a123.abs() + a134.abs()) / 8.;
    if (a123 >= 0.) != (a134 >= 0.) || a123.abs() <= ZERO || a134.abs() <= ZERO {
        return (f32::MAX, area);
    }
    if (a234 >= 0.) != (a241 >= 0.) || a234.abs() <= ZERO || a241.abs() <= ZERO {
        return (-f32::MAX, area);
    }
    let (l12, l23, l34, l41) = (distance(v1, v2), distance(v2, v3), distance(v3, v4), distance(v4, v1));
    let (l13, l24) = (distance(v1, v3), distance(v2, v4));
    let now = (a234.abs() / (l23 + l34 + l24)) + (a241.abs() / (l41 + l12 + l24));
    let next = (a123.abs() / (l12 + l23 + l13)) + (a134.abs() / (l34 + l41 + l13));
    (now - next, area)
}

/// `BLI_Heap` as used by the beautifier: a binary min-heap with stable handles.
#[derive(Default)]
struct Heap {
    tree: Vec<usize>,
    /// Per edge: its value, half edge and position, when queued.
    nodes: Vec<Option<(f32, usize, usize)>>,
}

impl Heap {
    fn value(&self, at: usize) -> f32 {
        self.nodes[self.tree[at]].map_or(f32::MAX, |n| n.0)
    }
    fn swap(&mut self, a: usize, b: usize) {
        self.tree.swap(a, b);
        for at in [a, b] {
            if let Some(n) = &mut self.nodes[self.tree[at]] {
                n.2 = at;
            }
        }
    }
    fn up(&mut self, mut i: usize) {
        while i > 0 {
            let p = (i - 1) >> 1;
            if self.value(p) < self.value(i) {
                break;
            }
            self.swap(p, i);
            i = p;
        }
    }
    fn down(&mut self, mut i: usize) {
        loop {
            let mut smallest = i;
            for child in [2 * i + 1, 2 * i + 2] {
                if child < self.tree.len() && self.value(child) < self.value(smallest) {
                    smallest = child;
                }
            }
            if smallest == i {
                break;
            }
            self.swap(i, smallest);
            i = smallest;
        }
    }
    fn set(&mut self, edge: usize, value: f32, half: usize) {
        if let Some((old, _, at)) = self.nodes[edge] {
            self.nodes[edge] = Some((value, half, at));
            if value < old {
                self.up(at);
            } else if value > old {
                self.down(at);
            }
        } else {
            let at = self.tree.len();
            self.tree.push(edge);
            self.nodes[edge] = Some((value, half, at));
            self.up(at);
        }
    }
    fn pop(&mut self) -> Option<(usize, usize)> {
        let edge = *self.tree.first()?;
        let half = self.nodes[edge]?.1;
        let last = self.tree.len() - 1;
        self.swap(0, last);
        self.tree.pop();
        self.nodes[edge] = None;
        if !self.tree.is_empty() {
            self.down(0);
        }
        Some((edge, half))
    }
    fn remove(&mut self, edge: usize) {
        let Some((_, _, mut i)) = self.nodes[edge] else { return };
        while i > 0 {
            let p = (i - 1) >> 1;
            self.swap(p, i);
            i = p;
        }
        self.pop();
    }
}

#[derive(Clone, Copy)]
struct Half {
    v: usize,
    next: usize,
    radial: usize,
    edge: usize,
}

/// `BLI_polyfill_beautify` on the triangles of one polygon.
pub(in crate::bmesh) fn beautify(coords: &[Vec2], tris: &mut [[usize; 3]]) {
    const UNSET: usize = usize::MAX;
    if tris.len() < 2 {
        return;
    }
    let last = coords.len() - 1;
    let mut halves = vec![Half { v: 0, next: 0, radial: UNSET, edge: UNSET }; 3 * tris.len()];
    let mut order = Vec::with_capacity(2 * (tris.len() - 1));
    for (i, tri) in tris.iter().enumerate() {
        let mut prev = 2;
        for curr in 0..3 {
            let (p, c) = (i * 3 + prev, i * 3 + curr);
            halves[p] = Half { v: tri[prev], next: c, radial: UNSET, edge: UNSET };
            let (a, b) = (tri[prev].min(tri[curr]), tri[prev].max(tri[curr]));
            if !(a + 1 == b || (a == 0 && b == last)) {
                order.push((a, b, p));
            }
            prev = curr;
        }
    }
    order.sort_unstable();
    let mut heap = Heap { tree: Vec::new(), nodes: vec![None; order.len() / 2] };
    for (edge, pair) in order.chunks_exact(2).enumerate() {
        let (a, b) = (pair[0].2, pair[1].2);
        halves[a].radial = b;
        halves[b].radial = a;
        halves[a].edge = edge;
        halves[b].edge = edge;
    }
    let cost = |halves: &[Half], e: usize| {
        let f = halves[e].radial;
        let other = |h: usize| halves[halves[halves[h].next].next].v;
        rotate_cost(coords[other(e)], coords[halves[e].v], coords[other(f)], coords[halves[f].v])
    };
    for e in 0..halves.len() {
        if halves[e].radial < e {
            let (value, _) = cost(&halves, e);
            if value < 0. {
                heap.set(halves[e].edge, value, e);
            }
        }
    }
    while let Some((_, e)) = heap.pop() {
        let e1 = halves[e].next;
        let e2 = halves[e1].next;
        let f = halves[e].radial;
        let f1 = halves[f].next;
        let f2 = halves[f1].next;
        halves[e].next = e2;
        halves[e1].next = f;
        halves[e2].next = f1;
        halves[f].next = f2;
        halves[f1].next = e;
        halves[f2].next = e1;
        halves[e].v = halves[f2].v;
        halves[f].v = halves[e2].v;
        let a = halves[e].next;
        let b = halves[halves[e].radial].next;
        for h in [a, halves[a].next, b, halves[b].next] {
            let edge = halves[h].edge;
            if edge == UNSET {
                continue;
            }
            let (value, area) = cost(&halves, h);
            if value < -1e-6 * area.max(1.) {
                heap.set(edge, value, h);
            } else {
                heap.remove(edge);
            }
        }
    }
    let mut out = 0;
    for i in 0..halves.len() {
        if halves[i].v == UNSET {
            continue;
        }
        let mut h = i;
        for k in 0..3 {
            tris[out][k] = halves[h].v;
            halves[h].v = UNSET;
            h = halves[h].next;
        }
        out += 1;
    }
}

/// `line_point_side_v2`.
fn side(a: Vec2, b: Vec2, p: Vec2) -> f32 {
    (b.x - a.x) * (p.y - a.y) - (p.x - a.x) * (b.y - a.y)
}

fn tri_tri_vert(a: [Vec2; 3], b: [Vec2; 3]) -> bool {
    let [a0, a1, a2] = a;
    let [b0, b1, b2] = b;
    if side(b2, b0, a1) >= 0. {
        if side(b2, b1, a1) <= 0. {
            if side(a0, b0, a1) > 0. {
                return side(a0, b1, a1) <= 0.;
            }
            return side(a0, b0, a2) >= 0. && side(a1, a2, b0) >= 0.;
        }
        return side(a0, b1, a1) <= 0. && side(b2, b1, a2) <= 0. && side(a1, a2, b1) >= 0.;
    }
    if side(b2, b0, a2) >= 0. {
        if side(a1, a2, b2) >= 0. {
            return side(a0, b0, a2) >= 0.;
        }
        if side(a1, a2, b1) >= 0. {
            return side(b2, a2, b1) >= 0.;
        }
    }
    false
}

fn tri_tri_edge(a: [Vec2; 3], b: [Vec2; 3]) -> bool {
    let [a0, a1, a2] = a;
    let [b0, _, b2] = b;
    if side(b2, b0, a1) >= 0. {
        if side(a0, b0, a1) >= 0. {
            return side(a0, a1, b2) >= 0.;
        }
        return side(a1, a2, b0) >= 0. && side(a2, a0, b0) >= 0.;
    }
    side(b2, b0, a2) >= 0.
        && side(a0, b0, a2) >= 0.
        && (side(a0, a2, b2) >= 0. || side(a1, a2, b2) >= 0.)
}

/// `isect_tri_tri_v2`.
pub(super) fn tri_tri(a: [Vec2; 3], b: [Vec2; 3]) -> bool {
    let ccw = |t: [Vec2; 3]| if side(t[0], t[1], t[2]) < 0. { [t[0], t[2], t[1]] } else { t };
    let a = ccw(a);
    let [b0, b1, b2] = ccw(b);
    let p = a[0];
    if side(b0, b1, p) >= 0. {
        if side(b1, b2, p) >= 0. {
            return side(b2, b0, p) >= 0. || tri_tri_edge(a, [b0, b1, b2]);
        }
        if side(b2, b0, p) >= 0. {
            return tri_tri_edge(a, [b2, b0, b1]);
        }
        return tri_tri_vert(a, [b0, b1, b2]);
    }
    if side(b1, b2, p) >= 0. {
        if side(b2, b0, p) >= 0. {
            return tri_tri_edge(a, [b1, b2, b0]);
        }
        return tri_tri_vert(a, [b1, b2, b0]);
    }
    tri_tri_vert(a, [b2, b0, b1])
}
