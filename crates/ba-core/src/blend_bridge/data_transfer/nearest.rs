//! Blender's `BLI_kdopbvh` (tree type 2, XYZ slabs) over triangles, with the same
//! split order and depth-first nearest walk, so that triangles at equal distance
//! resolve to the one Blender picks.

#[derive(Clone, Copy)]
struct Node {
    /// `min_x, max_x, min_y, max_y, min_z, max_z`.
    bv: [f32; 6],
    children: [u32; 2],
    count: u8,
    main_axis: u8,
    /// Triangle index of a leaf (`count == 0`).
    triangle: u32,
}

const EMPTY: [f32; 6] = [f32::MAX, -f32::MAX, f32::MAX, -f32::MAX, f32::MAX, -f32::MAX];

pub(super) struct NearestTree {
    triangles: Vec<[[f32; 3]; 3]>,
    nodes: Vec<Node>,
    root: usize,
}

/// The last result of a `BVHTreeNearest` that is reused between queries.
pub(super) type Previous = Option<(u32, [f32; 3])>;

impl NearestTree {
    pub(super) fn build(triangles: Vec<[[f32; 3]; 3]>) -> Self {
        let n = triangles.len();
        let mut nodes = Vec::with_capacity(n * 2);
        for (i, tri) in triangles.iter().enumerate() {
            let mut bv = EMPTY;
            for p in tri {
                for axis in 0..3 {
                    bv[2 * axis] = bv[2 * axis].min(p[axis]);
                    bv[2 * axis + 1] = bv[2 * axis + 1].max(p[axis]);
                }
            }
            for axis in 0..3 {
                bv[2 * axis] -= f32::EPSILON;
                bv[2 * axis + 1] += f32::EPSILON;
            }
            nodes.push(Node { bv, children: [0; 2], count: 0, main_axis: 0, triangle: i as u32 });
        }
        if n == 0 {
            return Self { triangles, nodes, root: 0 };
        }
        // Branch `j` (1-based) lives at `n + j - 1`.
        let branches = (n - 1).max(1);
        nodes.resize(n + branches, Node { bv: EMPTY, children: [0; 2], count: 0, main_axis: 0, triangle: 0 });
        let mut order: Vec<u32> = (0..n as u32).collect();
        let root = n;
        if n == 1 {
            let bv = nodes[0].bv;
            nodes[root] = Node { bv, children: [0; 2], count: 1, main_axis: largest_axis(&bv) / 2, triangle: 0 };
            return Self { triangles, nodes, root };
        }
        let shape = Implicit::new(n);
        let (mut first, mut depth) = (1usize, 1usize);
        while first <= branches {
            let next = first * 2;
            for j in first..next.min(branches + 1) {
                let level = j - first;
                let begin = shape.leafs_index(depth, level);
                let end = shape.leafs_index(depth, level + 1);
                let mut bv = EMPTY;
                for &leaf in &order[begin..end] {
                    let child = &nodes[leaf as usize].bv;
                    for axis in 0..3 {
                        bv[2 * axis] = bv[2 * axis].min(child[2 * axis]);
                        bv[2 * axis + 1] = bv[2 * axis + 1].max(child[2 * axis + 1]);
                    }
                }
                let split = largest_axis(&bv);
                let child_level = |k: usize| j * 2 + k - next;
                let middle = shape.leafs_index(depth + 1, child_level(1));
                if begin < end && middle < end {
                    partition_nth(&mut order, &nodes, begin, end, middle, split as usize);
                }
                let mut children = [0u32; 2];
                let mut count = 0;
                for k in 0..2 {
                    let level = child_level(k);
                    let b = shape.leafs_index(depth + 1, level);
                    let e = shape.leafs_index(depth + 1, level + 1);
                    if e > b + 1 {
                        children[k] = (n + j * 2 + k - 1) as u32;
                    } else if e == b + 1 {
                        children[k] = order[b];
                    } else {
                        break;
                    }
                    count += 1;
                }
                nodes[n + j - 1] = Node { bv, children, count, main_axis: split / 2, triangle: 0 };
            }
            first = next;
            depth += 1;
        }
        Self { triangles, nodes, root }
    }

    /// `mesh_remap_bvhtree_query_nearest`: returns the triangle, the closest point
    /// and its distance. `previous` seeds the search bound and survives misses.
    pub(super) fn nearest(
        &self, co: [f32; 3], max_dist_sq: f32, previous: &mut Previous,
    ) -> Option<(u32, [f32; 3], f32)> {
        if self.triangles.is_empty() {
            return None;
        }
        let mut best = Best { found: *previous, dist_sq: max_dist_sq };
        if let Some((_, point)) = best.found {
            best.dist_sq = distance_sq(co, point);
            if best.dist_sq > max_dist_sq {
                best = Best { found: None, dist_sq: max_dist_sq };
            }
        }
        if bound_distance_sq(co, &self.nodes[self.root].bv) < best.dist_sq {
            self.walk(self.root, co, &mut best);
        }
        *previous = best.found;
        let (triangle, point) = best.found?;
        (best.dist_sq <= max_dist_sq).then(|| (triangle, point, best.dist_sq.sqrt()))
    }

    fn walk(&self, index: usize, co: [f32; 3], best: &mut Best) {
        let node = &self.nodes[index];
        if node.count == 0 {
            let [a, b, c] = self.triangles[node.triangle as usize];
            let point = closest_on_triangle(co, a, b, c);
            let dist_sq = distance_sq(co, point);
            if dist_sq < best.dist_sq {
                *best = Best { found: Some((node.triangle, point)), dist_sq };
            }
            return;
        }
        let axis = node.main_axis as usize;
        let count = node.count as usize;
        let forward = co[axis] <= self.nodes[node.children[0] as usize].bv[axis * 2 + 1];
        for i in 0..count {
            let child = node.children[if forward { i } else { count - 1 - i }] as usize;
            if bound_distance_sq(co, &self.nodes[child].bv) < best.dist_sq {
                self.walk(child, co, best);
            }
        }
    }
}

#[derive(Clone, Copy)]
struct Best {
    found: Previous,
    dist_sq: f32,
}

/// `BVHBuildHelper` for a binary tree.
struct Implicit {
    leafs: usize,
    per_child: [usize; 34],
    on_level: [usize; 34],
    remain: usize,
}

impl Implicit {
    fn new(leafs: usize) -> Self {
        let mut per_child = [0; 34];
        let mut on_level = [0; 34];
        per_child[0] = leafs.next_power_of_two();
        on_level[0] = 1;
        let mut depth = 1;
        while depth < 32 && per_child[depth - 1] != 0 {
            on_level[depth] = on_level[depth - 1] * 2;
            per_child[depth] = per_child[depth - 1] / 2;
            depth += 1;
        }
        let remain = leafs - per_child[1];
        Self { leafs, per_child, on_level, remain: remain * 2 }
    }

    fn leafs_index(&self, depth: usize, child: usize) -> usize {
        let min = child * self.per_child[depth - 1];
        if min <= self.remain {
            min
        } else if self.per_child[depth] != 0 {
            self.leafs - (self.on_level[depth - 1] - child) * self.per_child[depth]
        } else {
            self.remain
        }
    }
}

fn largest_axis(bv: &[f32; 6]) -> u8 {
    let [x, y, z] = [bv[1] - bv[0], bv[3] - bv[2], bv[5] - bv[4]];
    if x > y {
        if x > z { 1 } else { 5 }
    } else if y > z {
        3
    } else {
        5
    }
}

/// `partition_nth_element`: median-of-three quicksort steps, then insertion sort.
fn partition_nth(a: &mut [u32], nodes: &[Node], mut begin: usize, mut end: usize, n: usize, axis: usize) {
    let key = |leaf: u32| nodes[leaf as usize].bv[axis];
    while end - begin > 3 {
        let (lo, mid, hi) = (key(a[begin]), key(a[(begin + end) / 2]), key(a[end - 1]));
        let pivot = if mid < lo {
            if hi < mid { mid } else if hi < lo { hi } else { lo }
        } else if hi < mid {
            if hi < lo { lo } else { hi }
        } else {
            mid
        };
        let (mut i, mut j) = (begin, end);
        let cut = loop {
            while key(a[i]) < pivot {
                i += 1;
            }
            j -= 1;
            while pivot < key(a[j]) {
                j -= 1;
            }
            if i >= j {
                break i;
            }
            a.swap(i, j);
            i += 1;
        };
        if cut <= n {
            begin = cut;
        } else {
            end = cut;
        }
    }
    for i in begin..end {
        let leaf = a[i];
        let value = key(leaf);
        let mut j = i;
        while j != begin && value < key(a[j - 1]) {
            a[j] = a[j - 1];
            j -= 1;
        }
        a[j] = leaf;
    }
}

fn distance_sq(a: [f32; 3], b: [f32; 3]) -> f32 {
    let d = [a[0] - b[0], a[1] - b[1], a[2] - b[2]];
    d[0] * d[0] + d[1] * d[1] + d[2] * d[2]
}

fn bound_distance_sq(co: [f32; 3], bv: &[f32; 6]) -> f32 {
    let near = std::array::from_fn(|i| bv[2 * i + 1].min(bv[2 * i].max(co[i])));
    distance_sq(co, near)
}

/// `closest_on_tri_to_point_v3`, in single precision.
fn closest_on_triangle(p: [f32; 3], a: [f32; 3], b: [f32; 3], c: [f32; 3]) -> [f32; 3] {
    let sub = |x: [f32; 3], y: [f32; 3]| [x[0] - y[0], x[1] - y[1], x[2] - y[2]];
    let dot = |x: [f32; 3], y: [f32; 3]| x[0] * y[0] + x[1] * y[1] + x[2] * y[2];
    let along = |from: [f32; 3], by: [f32; 3], t: f32| [from[0] + by[0] * t, from[1] + by[1] * t, from[2] + by[2] * t];
    let (ab, ac, ap) = (sub(b, a), sub(c, a), sub(p, a));
    let (d1, d2) = (dot(ab, ap), dot(ac, ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return a;
    }
    let bp = sub(p, b);
    let (d3, d4) = (dot(ab, bp), dot(ac, bp));
    if d3 >= 0.0 && d4 <= d3 {
        return b;
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        let length = d1 - d3;
        return if length == 0.0 { a } else { along(a, ab, d1 / length) };
    }
    let cp = sub(p, c);
    let (d5, d6) = (dot(ab, cp), dot(ac, cp));
    if d6 >= 0.0 && d5 <= d6 {
        return c;
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        let length = d2 - d6;
        return if length == 0.0 { a } else { along(a, ac, d2 / length) };
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        let length = (d4 - d3) + (d5 - d6);
        return if length == 0.0 { b } else { along(b, sub(c, b), (d4 - d3) / length) };
    }
    // A degenerate triangle yields NaN here, which never wins the `<` test.
    let inverse = 1.0 / (va + vb + vc);
    let (v, w) = (vb * inverse, vc * inverse);
    [a[0] + ab[0] * v + ac[0] * w, a[1] + ab[1] * v + ac[1] * w, a[2] + ab[2] * v + ac[2] * w]
}
