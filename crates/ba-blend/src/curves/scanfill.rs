//! Sweep-line polygon filling following Blender's `BLI_scanfill` as curve
//! filling calls it (removing doubles, one input polygon per contour, holes
//! joined by overlapping bounds), with the same vertex and triangle order.

const POLY_VALID: u8 = 1;

#[derive(Clone, Copy, PartialEq)]
enum Status {
    New,
    Available,
    ZeroLen,
}

struct Vert {
    xy: [f32; 2],
    poly: u32,
    edge_count: u8,
    status: Status,
    /// Replacement of a zero length vertex.
    merge: u32,
}

#[derive(Clone, Copy)]
struct Edge {
    v1: u32,
    v2: u32,
    poly: u32,
    internal: bool,
}

#[derive(Clone, Copy)]
struct Poly {
    edges: u32,
    verts: u32,
    min: [f32; 2],
    max: [f32; 2],
    valid: u8,
}

struct Fill {
    verts: Vec<Vert>,
    edges: Vec<Edge>,
    faces: Vec<[u32; 3]>,
}

/// Descending `y`, then ascending `x`.
fn order(a: [f32; 2], b: [f32; 2]) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    if a[1] < b[1] {
        Ordering::Greater
    } else if a[1] > b[1] {
        Ordering::Less
    } else if a[0] > b[0] {
        Ordering::Greater
    } else if a[0] < b[0] {
        Ordering::Less
    } else {
        Ordering::Equal
    }
}

/// Is `v3` to the right of `v1`..`v2`, excluding the segment ends.
fn right_side(v1: [f32; 2], v2: [f32; 2], v3: [f32; 2]) -> bool {
    let inp = (v2[0] - v1[0]) * (v1[1] - v3[1]) + (v1[1] - v2[1]) * (v1[0] - v3[0]);
    if inp < 0.0 {
        return false;
    }
    if inp == 0.0 && (v1 == v3 || v2 == v3) {
        return false;
    }
    true
}

fn corner_cos(p1: [f32; 2], p2: [f32; 2], p3: [f32; 2]) -> f32 {
    let normalize = |v: [f32; 2]| {
        let d = v[0] * v[0] + v[1] * v[1];
        if d > 1.0e-35 {
            let s = 1.0 / d.sqrt();
            [v[0] * s, v[1] * s]
        } else {
            [0.0, 0.0]
        }
    };
    let a = normalize([p2[0] - p1[0], p2[1] - p1[1]]);
    let b = normalize([p2[0] - p3[0], p2[1] - p3[1]]);
    a[0] * b[0] + a[1] * b[1]
}

/// Per sweep vertex: its edges sorted left to right.
struct Sweep {
    vert: u32,
    edges: Vec<u32>,
}

impl Fill {
    fn xy(&self, v: u32) -> [f32; 2] {
        self.verts[v as usize].xy
    }

    fn increment(&mut self, e: u32) {
        let Edge { v1, v2, .. } = self.edges[e as usize];
        self.verts[v1 as usize].edge_count = self.verts[v1 as usize].edge_count.wrapping_add(1);
        self.verts[v2 as usize].edge_count = self.verts[v2 as usize].edge_count.wrapping_add(1);
    }

    fn decrement(&mut self, e: u32) {
        let Edge { v1, v2, .. } = self.edges[e as usize];
        self.verts[v1 as usize].edge_count = self.verts[v1 as usize].edge_count.wrapping_sub(1);
        self.verts[v2 as usize].edge_count = self.verts[v2 as usize].edge_count.wrapping_sub(1);
    }

    fn decrement_above_one(&mut self, e: u32) {
        let Edge { v1, v2, .. } = self.edges[e as usize];
        for v in [v1, v2] {
            if self.verts[v as usize].edge_count > 1 {
                self.verts[v as usize].edge_count -= 1;
            }
        }
    }

    /// Insert `e` into the vertex list before the first edge to its right.
    /// Returns false when an edge to the same end already exists.
    fn insert_edge(&self, list: &mut Vec<u32>, e: u32) -> bool {
        if list.is_empty() {
            list.push(e);
            return true;
        }
        let edge = self.edges[e as usize];
        let [x, y] = self.xy(edge.v1);
        let slope = |v2: u32| {
            let [x2, y2] = self.xy(v2);
            let dy = y2 - y;
            if dy == 0.0 { 1.0e10 * (x2 - x) } else { (x - x2) / dy }
        };
        let own = slope(edge.v2);
        let mut at = list.len();
        for (i, &other) in list.iter().enumerate() {
            let other = self.edges[other as usize].v2;
            if other == edge.v2 {
                return false;
            }
            if slope(other) > own {
                at = i;
                break;
            }
        }
        list.insert(at, e);
        true
    }

    /// Add `e` below its upper-left vertex; returns that sweep index when the
    /// edge already exists.
    fn add_to_sweep(&mut self, sweep: &mut [Sweep], e: u32) -> Option<usize> {
        let edge = &mut self.edges[e as usize];
        let (a, b) = (self.verts[edge.v1 as usize].xy, self.verts[edge.v2 as usize].xy);
        if (a[1] == b[1] && a[0] > b[0]) || a[1] < b[1] {
            std::mem::swap(&mut edge.v1, &mut edge.v2);
        }
        let key = self.verts[edge.v1 as usize].xy;
        // Binary search returning whichever equal entry it meets first.
        let (mut lo, mut hi) = (0, sweep.len());
        while lo < hi {
            let mid = (lo + hi) / 2;
            match order(key, self.verts[sweep[mid].vert as usize].xy) {
                std::cmp::Ordering::Less => hi = mid,
                std::cmp::Ordering::Greater => lo = mid + 1,
                std::cmp::Ordering::Equal => {
                    let mut list = std::mem::take(&mut sweep[mid].edges);
                    let added = self.insert_edge(&mut list, e);
                    sweep[mid].edges = list;
                    return (!added).then_some(mid);
                }
            }
        }
        None
    }

    fn new_edge(&mut self, v1: u32, v2: u32, poly: u32) -> u32 {
        self.edges.push(Edge { v1, v2, poly, internal: true });
        self.edges.len() as u32 - 1
    }

    /// Fill one polygon group given its vertices and edges in list order.
    fn scanfill(&mut self, verts: &[u32], edges: &[u32], twoconnected: bool, total_verts: u32) {
        // Zero length edges merge their ends.
        for &e in edges {
            let Edge { v1, v2, .. } = self.edges[e as usize];
            if self.xy(v1) != self.xy(v2) {
                continue;
            }
            let z1 = self.verts[v1 as usize].status == Status::ZeroLen;
            let z2 = self.verts[v2 as usize].status == Status::ZeroLen;
            if z1 && !z2 {
                self.verts[v2 as usize].status = Status::ZeroLen;
                self.verts[v2 as usize].merge = self.verts[v1 as usize].merge;
            } else if z2 && !z1 {
                self.verts[v1 as usize].status = Status::ZeroLen;
                self.verts[v1 as usize].merge = self.verts[v2 as usize].merge;
            } else if z1 && z2 {
                self.verts[v1 as usize].merge = self.verts[v2 as usize].merge;
            } else {
                self.verts[v2 as usize].status = Status::ZeroLen;
                self.verts[v2 as usize].merge = v1;
            }
        }
        let mut sweep = Vec::with_capacity(total_verts as usize);
        for &v in verts {
            if self.verts[v as usize].status != Status::ZeroLen {
                self.verts[v as usize].status = Status::New;
                sweep.push(Sweep { vert: v, edges: Vec::new() });
            }
        }
        sweep.sort_by(|a, b| order(self.xy(a.vert), self.xy(b.vert)));
        for &e in edges {
            for end in [0, 1] {
                let edge = self.edges[e as usize];
                let mut v = if end == 0 { edge.v1 } else { edge.v2 };
                if self.verts[v as usize].status == Status::ZeroLen {
                    let first = v;
                    while self.verts[v as usize].status == Status::ZeroLen {
                        let next = self.verts[v as usize].merge;
                        if next == first || next == v {
                            break;
                        }
                        v = next;
                    }
                }
                let edge = &mut self.edges[e as usize];
                if end == 0 {
                    edge.v1 = v;
                } else {
                    edge.v2 = v;
                }
            }
            let edge = self.edges[e as usize];
            if edge.v1 != edge.v2 {
                self.add_to_sweep(&mut sweep, e);
            }
        }

        let count = sweep.len();
        let max_faces = 2 * count;
        let mut total = 0;
        let mut a = 0;
        while a < count {
            let mut i = 0;
            while i < sweep[a].edges.len() {
                let e = sweep[a].edges[i];
                let Edge { v1, v2, .. } = self.edges[e as usize];
                if self.verts[v1 as usize].edge_count == 1 || self.verts[v2 as usize].edge_count == 1 {
                    sweep[a].edges.remove(i);
                    self.decrement_above_one(e);
                } else {
                    self.verts[v2 as usize].status = Status::Available;
                    i += 1;
                }
            }
            let mut escaped = false;
            while let Some(&ed1) = sweep[a].edges.first() {
                let second = sweep[a].edges.get(1).copied();
                if total >= max_faces {
                    escaped = true;
                    break;
                }
                let Some(ed2) = second else {
                    sweep[a].edges.clear();
                    let v2 = self.edges[ed1 as usize].v2;
                    self.verts[v2 as usize].status = Status::New;
                    self.decrement(ed1);
                    continue;
                };
                let v1 = self.edges[ed1 as usize].v2;
                let v2 = self.edges[ed1 as usize].v1;
                let v3 = self.edges[ed2 as usize].v2;
                // A series of overlapping edges.
                if v1 == v2 || v2 == v3 {
                    break;
                }
                let (p1, p2, p3) = (self.xy(v1), self.xy(v2), self.xy(v3));
                let miny = if p1[1] < p3[1] { p1[1] } else { p3[1] };
                // The point inside the corner triangle with the sharpest angle.
                let mut best: Option<usize> = None;
                let mut best_cos = -1.0f32;
                let mut measured = false;
                for b in a + 1..count {
                    let v = sweep[b].vert;
                    if self.verts[v as usize].status != Status::New {
                        continue;
                    }
                    let p = self.xy(v);
                    if p[1] <= miny {
                        break;
                    }
                    if right_side(p1, p2, p) && right_side(p2, p3, p) && right_side(p3, p1, p) {
                        match best {
                            None => best = Some(b),
                            Some(current) => {
                                if !measured {
                                    best_cos = corner_cos(p2, p1, self.xy(sweep[current].vert));
                                    measured = true;
                                }
                                let test = corner_cos(p2, p1, p);
                                if test > best_cos {
                                    best = Some(b);
                                    best_cos = test;
                                }
                            }
                        }
                    }
                }
                if let Some(b) = best {
                    let v = sweep[b].vert;
                    let e = self.new_edge(v2, v, self.edges[ed1 as usize].poly);
                    sweep[a].edges.insert(1, e);
                    self.verts[v as usize].status = Status::Available;
                    self.verts[v2 as usize].edge_count = self.verts[v2 as usize].edge_count.wrapping_add(1);
                    self.verts[v as usize].edge_count = self.verts[v as usize].edge_count.wrapping_add(1);
                } else {
                    self.faces.push([v1, v2, v3]);
                    total += 1;
                    sweep[a].edges.remove(0);
                    let end = self.edges[ed1 as usize].v2;
                    self.verts[end as usize].status = Status::New;
                    self.decrement(ed1);
                    // A boundary second edge is spent too.
                    if !self.edges[ed2 as usize].internal && twoconnected {
                        sweep[a].edges.remove(0);
                        let end = self.edges[ed2 as usize].v2;
                        self.verts[end as usize].status = Status::New;
                        self.decrement(ed2);
                    }
                    let ed3 = self.new_edge(v1, v3, self.edges[ed1 as usize].poly);
                    self.verts[v1 as usize].edge_count = self.verts[v1 as usize].edge_count.wrapping_add(1);
                    self.verts[v3 as usize].edge_count = self.verts[v3 as usize].edge_count.wrapping_add(1);
                    if let Some(at) = self.add_to_sweep(&mut sweep, ed3) {
                        self.decrement(ed3);
                        let found = sweep[at].edges.iter().position(|&e| {
                            let Edge { v1: a, v2: b, .. } = self.edges[e as usize];
                            (a == v1 && b == v3) || (a == v3 && b == v1)
                        });
                        if let Some(k) = found
                            && twoconnected
                        {
                            let e = sweep[at].edges.remove(k);
                            self.decrement(e);
                        }
                    }
                }
                // Loose edges.
                let mut i = 0;
                while i < sweep[a].edges.len() {
                    let e = sweep[a].edges[i];
                    let Edge { v1, v2, .. } = self.edges[e as usize];
                    if self.verts[v1 as usize].edge_count < 2 || self.verts[v2 as usize].edge_count < 2 {
                        sweep[a].edges.remove(i);
                        self.decrement_above_one(e);
                    } else {
                        i += 1;
                    }
                }
            }
            if escaped {
                break;
            }
            a += 1;
        }
    }
}

/// Fill the closed `polys` projected along `normal`. Returns the vertices in
/// Blender's output order and counter-clockwise (in projection) triangles.
pub(super) fn fill(polys: &[&[[f32; 3]]], normal: [f32; 3]) -> Option<(Vec<[f32; 3]>, Vec<[u32; 3]>)> {
    let length = normal[0] * normal[0] + normal[1] * normal[1] + normal[2] * normal[2];
    if length <= 1.0e-35 {
        return None;
    }
    let s = 1.0 / length.sqrt();
    let n = [-normal[0] * s, -normal[1] * s, -normal[2] * s];
    let f = n[0] * n[0] + n[1] * n[1];
    let (axis_x, axis_y) = if f > f32::EPSILON {
        let d = 1.0 / f.sqrt();
        let n1 = [n[1] * d, -n[0] * d, 0.0];
        let n2 = [-n[2] * n1[1], n[2] * n1[0], n[0] * n1[1] - n[1] * n1[0]];
        (n1, n2)
    } else {
        ([if n[2] < 0.0 { -1.0 } else { 1.0 }, 0.0, 0.0], [0.0, 1.0, 0.0])
    };
    let dot = |a: [f32; 3], b: [f32; 3]| a[0] * b[0] + a[1] * b[1] + a[2] * b[2];

    let total: usize = polys.iter().map(|p| p.len()).sum();
    let mut fill = Fill { verts: Vec::with_capacity(total), edges: Vec::with_capacity(3 * total), faces: Vec::new() };
    let mut positions = Vec::with_capacity(total);
    for (poly, points) in polys.iter().enumerate() {
        let start = fill.verts.len() as u32;
        for (i, &co) in points.iter().enumerate() {
            positions.push(co);
            fill.verts.push(Vert {
                xy: [dot(axis_x, co), dot(axis_y, co)],
                poly: poly as u32,
                edge_count: 0,
                status: Status::New,
                merge: 0,
            });
            if i > 0 {
                let v = fill.verts.len() as u32 - 1;
                fill.edges.push(Edge { v1: v - 1, v2: v, poly: poly as u32, internal: false });
            }
        }
        if !points.is_empty() {
            let v = fill.verts.len() as u32 - 1;
            fill.edges.push(Edge { v1: v, v2: start, poly: poly as u32, internal: false });
        }
    }
    if fill.edges.is_empty() {
        return None;
    }
    for e in 0..fill.edges.len() {
        fill.increment(e as u32);
    }

    let count = polys.len();
    let mut groups = vec![
        Poly { edges: 0, verts: 0, min: [1.0e20; 2], max: [-1.0e20; 2], valid: 0 };
        count
    ];
    for e in &fill.edges {
        groups[e.poly as usize].edges += 1;
    }
    for v in &fill.verts {
        let g = &mut groups[v.poly as usize];
        g.verts += 1;
        for k in 0..2 {
            g.min[k] = if g.min[k] < v.xy[k] { g.min[k] } else { v.xy[k] };
            g.max[k] = if g.max[k] > v.xy[k] { g.max[k] } else { v.xy[k] };
        }
        if v.edge_count > 2 {
            g.valid = POLY_VALID;
        }
    }

    if count > 1 {
        let target = overlap_targets(&groups);
        let mut renamed = false;
        for a in 0..count {
            let dst = target[a];
            if dst != a {
                renamed = true;
                let src = groups[a];
                let g = &mut groups[dst];
                g.verts += src.verts;
                g.edges += src.edges;
                for k in 0..2 {
                    g.max[k] = g.max[k].max(src.max[k]);
                    g.min[k] = g.min[k].min(src.min[k]);
                }
                g.valid |= src.valid;
                groups[a].verts = 0;
                groups[a].edges = 0;
            }
        }
        if renamed {
            for v in &mut fill.verts {
                v.poly = target[v.poly as usize] as u32;
            }
            for e in &mut fill.edges {
                e.poly = target[e.poly as usize] as u32;
            }
        }
    }

    // Each group is moved to the fill list in turn; previously filled groups go
    // back to the end of the remaining list, which fixes the output order.
    let mut members: Vec<Vec<u32>> = vec![Vec::new(); count];
    for (i, v) in fill.verts.iter().enumerate() {
        members[v.poly as usize].push(i as u32);
    }
    let mut member_edges: Vec<Vec<u32>> = vec![Vec::new(); count];
    for (i, e) in fill.edges.iter().enumerate() {
        member_edges[e.poly as usize].push(i as u32);
    }
    let mut processed: Vec<usize> = Vec::new();
    for (g, group) in groups.iter().enumerate() {
        if group.edges > 1 {
            processed.push(g);
            let twoconnected = group.valid == 0;
            fill.scanfill(&members[g], &member_edges[g], twoconnected, group.verts);
        }
    }
    let mut output = Vec::with_capacity(total);
    if let Some(&last) = processed.last() {
        output.extend_from_slice(&members[last]);
    }
    // Remaining list: unprocessed vertices in original order, then each
    // earlier group as it was moved back.
    let mut extracted = vec![false; count];
    for &g in &processed {
        extracted[g] = true;
    }
    for (i, v) in fill.verts.iter().enumerate() {
        if !extracted[v.poly as usize] {
            output.push(i as u32);
        }
    }
    for &g in processed.iter().take(processed.len().saturating_sub(1)) {
        output.extend_from_slice(&members[g]);
    }
    if fill.faces.is_empty() {
        return None;
    }
    let mut index = vec![0u32; fill.verts.len()];
    for (i, &v) in output.iter().enumerate() {
        index[v as usize] = i as u32;
    }
    let verts = output.iter().map(|&v| positions[v as usize]).collect();
    let tris = fill.faces.iter().map(|f| f.map(|v| index[v as usize])).collect();
    Some((verts, tris))
}


/// Group polygons whose bounds touch, each to the lowest polygon reaching it.
fn overlap_targets(groups: &[Poly]) -> Vec<usize> {
    let n = groups.len();
    let touches = |a: &Poly, b: &Poly| {
        a.edges != 0
            && b.edges != 0
            && !(a.max[0] < b.min[0] || a.max[1] < b.min[1] || a.min[0] > b.max[0] || a.min[1] > b.max[1])
    };
    let mut target: Vec<usize> = (0..n).collect();
    for a in 0..n {
        if target[a] != a {
            continue;
        }
        // Depth-first walk matching the reference's recursion order.
        let mut stack = vec![(a, a + 1)];
        while let Some((test, mut b)) = stack.pop() {
            while b < n {
                if target[b] == b && touches(&groups[test], &groups[b]) {
                    target[b] = a;
                    stack.push((test, b + 1));
                    stack.push((b, a + 1));
                    break;
                }
                b += 1;
            }
        }
    }
    target
}
