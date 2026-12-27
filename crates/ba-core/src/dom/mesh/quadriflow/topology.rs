use super::math::{TINY, fast_acos};
use glam::DVec3;
use std::{collections::{BinaryHeap, HashMap}, cmp::Ordering};

pub(super) const NONE: usize = usize::MAX;
pub(super) fn next<const D: usize>(e: usize) -> usize { e / D * D + (e % D + 1) % D }
pub(super) fn prev<const D: usize>(e: usize) -> usize { e / D * D + (e % D + D - 1) % D }
pub(super) fn edge(a: usize, b: usize) -> [usize; 2] { [a.min(b), a.max(b)] }

pub(super) struct Directed {
    pub first: Vec<usize>,
    pub opp: Vec<usize>,
    pub non_manifold: Vec<bool>,
}

impl Directed {
    pub fn new<const D: usize>(faces: &[[usize; D]], verts: usize) -> Self {
        let mut first = vec![NONE; verts];
        let mut opp = vec![NONE; faces.len() * D];
        let mut non_manifold = vec![false; verts];
        let mut directed = HashMap::with_capacity(opp.len());
        for (f, face) in faces.iter().enumerate() {
            for j in 0..D {
                let (a, b) = (face[j], face[(j + 1) % D]);
                if a == b { continue; }
                let e = f * D + j;
                if first[a] == NONE { first[a] = e; }
                directed.entry((a, b)).and_modify(|x| *x = NONE).or_insert(e);
            }
        }
        for (f, face) in faces.iter().enumerate() {
            for j in 0..D {
                let (a, b) = (face[j], face[(j + 1) % D]);
                if a == b { continue; }
                let Some(&o) = directed.get(&(b, a)) else { continue };
                let e = f * D + j;
                if o == NONE {
                    non_manifold[a] = true;
                    non_manifold[b] = true;
                } else if e < o {
                    opp[e] = o;
                    opp[o] = e;
                }
            }
        }
        for (v, start) in first.iter_mut().enumerate() {
            if *start == NONE || non_manifold[v] { *start = NONE; continue; }
            let mut e = *start;
            let mut minimum = e;
            loop {
                minimum = minimum.min(e);
                let o = opp[prev::<D>(e)];
                if o == NONE { minimum = e; break; }
                e = o;
                if e == *start { break; }
            }
            *start = minimum;
        }
        Self { first, opp, non_manifold }
    }

    pub fn ring<const D: usize>(&self, v: usize) -> impl Iterator<Item = usize> + '_ {
        let start = self.first[v];
        let mut edge = start;
        std::iter::from_fn(move || {
            if edge == NONE { return None; }
            let out = edge;
            let opposite = self.opp[edge];
            edge = if opposite == NONE { NONE } else { next::<D>(opposite) };
            if edge == start { edge = NONE; }
            Some(out)
        })
    }

    fn bind(&mut self, a: usize, b: usize) {
        self.opp[a] = b;
        if b != NONE { self.opp[b] = a; }
    }

    pub fn split(&mut self, faces: &mut Vec<[usize; 3]>, e: usize, vn: usize) -> Split {
        let r = self.opp[e];
        let f = e / 3;
        let g = if r == NONE { NONE } else { r / 3 };
        let [a, b, c] = [faces[f][e % 3], faces[f][(e + 1) % 3], faces[f][(e + 2) % 3]];
        let ep = self.opp[prev::<3>(e)];
        let en = self.opp[next::<3>(e)];
        faces[f] = [vn, c, a];
        let mut h = NONE;
        let mut d = NONE;
        let mut rp = NONE;
        let mut rn = NONE;
        if g != NONE {
            h = faces.len();
            d = faces[g][(r + 2) % 3];
            rp = self.opp[prev::<3>(r)];
            rn = self.opp[next::<3>(r)];
            faces[g] = [vn, a, d];
            faces.push([vn, d, b]);
        }
        let k = faces.len();
        faces.push([vn, b, c]);
        self.opp.resize(faces.len() * 3, NONE);
        self.bind(f * 3, k * 3 + 2);
        self.bind(f * 3 + 1, ep);
        self.bind(k * 3 + 1, en);
        if g == NONE {
            self.bind(f * 3 + 2, NONE);
            self.bind(k * 3, NONE);
        } else {
            self.bind(f * 3 + 2, g * 3);
            self.bind(g * 3 + 1, rn);
            self.bind(g * 3 + 2, h * 3);
            self.bind(h * 3 + 1, rp);
            self.bind(h * 3 + 2, k * 3);
            self.first[d] = g * 3 + 2;
        }
        self.first[a] = f * 3 + 2;
        self.first[b] = k * 3 + 1;
        self.first[c] = f * 3 + 1;
        self.first.push(f * 3);
        self.non_manifold.push(false);
        Split { vertices: [a, b, c, d], faces: [f, g, h, k], reverse: r }
    }
}

pub(super) struct Split {
    pub vertices: [usize; 4],
    pub faces: [usize; 4],
    pub reverse: usize,
}

#[derive(Clone, Copy, PartialEq)]
struct MetricEdge(f64, usize);
impl Eq for MetricEdge {}
impl PartialOrd for MetricEdge {
    fn partial_cmp(&self, rhs: &Self) -> Option<Ordering> { Some(self.cmp(rhs)) }
}
impl Ord for MetricEdge {
    fn cmp(&self, rhs: &Self) -> Ordering {
        self.0.total_cmp(&rhs.0).then_with(|| self.1.cmp(&rhs.1))
    }
}

pub(super) fn subdivide(faces: &mut Vec<[usize; 3]>, points: &mut Vec<DVec3>, target: f64) {
    let mut topology = Directed::new(faces, points.len());
    let mut queue = BinaryHeap::new();
    let mut rho = vec![1.0_f64; points.len()];
    let limit = target * target;
    let schedule = |e: usize, faces: &[[usize; 3]], points: &[DVec3], rho: &[f64], queue: &mut BinaryHeap<MetricEdge>| {
        let f = faces[e / 3];
        let (a, b) = (f[e % 3], f[(e + 1) % 3]);
        let len = (points[a] - points[b]).length_squared();
        if len > limit || len > (limit * 0.75).max(rho[a].min(rho[b])) { queue.push(MetricEdge(len, e)); }
    };
    for (e, &o) in topology.opp.iter().enumerate() {
        let [a, b, _] = [faces[e / 3][e % 3], faces[e / 3][(e + 1) % 3], faces[e / 3][(e + 2) % 3]];
        if o > e && !topology.non_manifold[a] && !topology.non_manifold[b] {
            schedule(e, faces, points, &rho, &mut queue);
        }
    }
    while let Some(MetricEdge(len, e)) = queue.pop() {
        let (a, b) = (faces[e / 3][e % 3], faces[e / 3][(e + 1) % 3]);
        if (points[a] - points[b]).length_squared() != len { continue; }
        let mid = (points[a] + points[b]) * 0.5;
        if mid == points[a] || mid == points[b] { continue; }
        let s = topology.split(faces, e, points.len());
        points.push(mid);
        rho.push(0.5 * rho[b]);
        for &f in &[s.faces[0], s.faces[2], s.faces[1], s.faces[3]] {
            if f == NONE { continue; }
            for j in 0..3 { schedule(3 * f + j, faces, points, &rho, &mut queue); }
        }
    }
}

pub(super) fn vertex_metrics(
    points: &[DVec3], tris: &[[usize; 3]], topology: &Directed, sharp: &[bool],
) -> (Vec<DVec3>, Vec<f64>, Vec<Vec<(usize, f64)>>) {
    let normals: Vec<_> = tris.iter().map(|&[a,b,c]| {
        let n = (points[b] - points[a]).cross(points[c] - points[a]);
        let l = n.length();
        if l < TINY { DVec3::X } else { n / l }
    }).collect();
    let mut vertex_normals = vec![DVec3::X; points.len()];
    let mut areas = vec![0.0; points.len()];
    let mut adj = Vec::with_capacity(points.len());
    for v in 0..points.len() {
        let mut links = Vec::new();
        for e in topology.ring::<3>(v) {
            let tri = tris[e / 3];
            let k = e % 3;
            let (a,b,c) = (points[v], points[tri[(k+1)%3]], points[tri[(k+2)%3]]);
            let center = (a + c + b) * f64::from(1.0_f32 / 3.0);
            let p = a - (a + c) * 0.5;
            let q = a - (a + b) * 0.5;
            areas[v] += 0.5 * (p.cross(a - center).length() + q.cross(a - center).length());
            if links.is_empty() { links.push((tri[(k+2)%3], 1.0)); }
            let o = topology.opp[e];
            if o == NONE || next::<3>(o) != topology.first[v] { links.push((tri[(k+1)%3], 1.0)); }
        }
        adj.push(links);
        let start = topology.first[v];
        if start == NONE { continue; }
        let mut e = start;
        while !sharp[e] {
            let o = topology.opp[e];
            if o == NONE { e = start; break; }
            e = next::<3>(o);
            if e == start { break; }
        }
        let stop = e;
        let mut n = DVec3::ZERO;
        loop {
            let tri = tris[e / 3];
            let d = points[tri[(e+1)%3]] - points[v];
            let p = points[tri[(e+2)%3]] - points[v];
            let angle = fast_acos(d.dot(p) / (d.length_squared() * p.length_squared()).sqrt());
            if angle.is_finite() { n += normals[e / 3] * angle; }
            let o = topology.opp[e];
            if o == NONE { break; }
            e = next::<3>(o);
            if e == stop || sharp[e] { break; }
        }
        let l = n.length();
        if l > TINY { vertex_normals[v] = n / l; }
    }
    (vertex_normals, areas, adj)
}
