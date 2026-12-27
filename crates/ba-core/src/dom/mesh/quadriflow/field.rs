use super::{math::{self, FieldRng, Frame, TINY}, topology::{self, Directed, NONE}};
use glam::DVec3;
use rayon::prelude::*;

#[derive(Clone, Copy)]
struct Constraint { q: DVec3, o: DVec3 }

type Graph = Vec<Vec<(usize, f64)>>;

struct Level {
    p: Vec<DVec3>,
    n: Vec<DVec3>,
    area: Vec<f64>,
    adj: Graph,
    groups: Vec<Vec<usize>>,
    children: Vec<[usize; 2]>,
    q: Vec<DVec3>,
    o: Vec<DVec3>,
    constraints: Vec<Option<Constraint>>,
}

impl Level {
    fn new(p: Vec<DVec3>, n: Vec<DVec3>, area: Vec<f64>, adj: Graph, children: Vec<[usize; 2]>) -> Self {
        let mut colors = vec![NONE; adj.len()];
        let mut groups = Vec::<Vec<_>>::new();
        let mut used = Vec::<usize>::new();
        // The non-TBB build's pcg32::shuffle returns immediately for begin <= end.
        for (i, links) in adj.iter().enumerate() {
            for &(j, _) in links {
                if colors[j] != NONE { used[colors[j]] = i; }
            }
            let c = used.iter().position(|&last| last != i).unwrap_or(used.len());
            if c == groups.len() { groups.push(Vec::new()); used.push(NONE); }
            groups[c].push(i);
            colors[i] = c;
        }
        let constraints = vec![None; p.len()];
        Self { p, n, area, adj, groups, children, constraints, q: Vec::new(), o: Vec::new() }
    }

    fn coarsen(&self) -> Self {
        let mut candidates = Vec::with_capacity(self.adj.iter().map(Vec::len).sum());
        for (i, links) in self.adj.iter().enumerate() {
            for &(j, _) in links {
                let (a,b) = (self.area[i].max(self.area[j]), self.area[i].min(self.area[j]));
                let ratio = if b == 0.0 { 1.0 } else { a / b };
                candidates.push((self.n[i].dot(self.n[j]) * ratio, i, j));
            }
        }
        candidates.sort_by(|a,b| b.0.partial_cmp(&a.0).unwrap_or(std::cmp::Ordering::Equal));
        let mut parents = vec![NONE; self.p.len()];
        let mut children = Vec::with_capacity(self.p.len());
        let mut p = Vec::with_capacity(self.p.len());
        let mut n = Vec::with_capacity(self.p.len());
        let mut area = Vec::with_capacity(self.p.len());
        for (_,i,j) in candidates {
            if parents[i] != NONE || parents[j] != NONE { continue; }
            parents[i] = children.len();
            parents[j] = children.len();
            children.push([i,j]);
            let (a,b) = (self.area[i], self.area[j]);
            let ab = a + b;
            area.push(ab);
            p.push(if ab > TINY { (self.p[i] * a + self.p[j] * b) / ab } else { (self.p[i] + self.p[j]) * 0.5 });
            let normal = self.n[i] * a + self.n[j] * b;
            let norm = normal.length();
            n.push(if norm > TINY { normal / norm } else { DVec3::X });
        }
        for (i,parent) in parents.iter_mut().enumerate() {
            if *parent != NONE { continue; }
            *parent = children.len();
            children.push([i,NONE]);
            p.push(self.p[i]); n.push(self.n[i]); area.push(self.area[i]);
        }
        let mut adj = Vec::with_capacity(p.len());
        let mut links = Vec::<(usize,f64)>::new();
        for (k, children) in children.iter().enumerate() {
            links.clear();
            for &i in children {
                if i == NONE { continue; }
                links.extend(self.adj[i].iter().map(|&(j,w)| (parents[j],w)).filter(|&(j,_)| j != k));
            }
            links.sort_unstable_by_key(|&(j,_)| j);
            let mut out = Vec::<(usize,f64)>::with_capacity(links.len());
            for &(j,w) in &links {
                if let Some((_, weight)) = out.last_mut().filter(|link| link.0 == j) {
                    *weight += w;
                } else { out.push((j,w)); }
            }
            adj.push(out);
        }
        Self::new(p,n,area,adj,children)
    }

    fn frame(&self, i: usize, o: DVec3, orientations: &[DVec3]) -> Frame {
        Frame { p: self.p[i], n: self.n[i], q: orientations[i], o }
    }

    fn orientation(&self, i: usize) -> DVec3 {
        let n = self.n[i];
        let mut weight = 0.0;
        let mut q = self.q[i];
        for &(j,w) in &self.adj[i] {
            let (a,b) = math::align(q,n,self.q[j],self.n[j]);
            q = a * weight + b * w;
            q -= n * n.dot(q);
            weight += w;
            let length = q.length();
            if length > TINY { q /= length; }
        }
        if let Some(c) = self.constraints[i] {
            let (_,b) = math::align(q,n,c.q,n);
            q = b - n * n.dot(b);
            let length = f64::from(q.length() as f32);
            if length > TINY { q /= length; }
        }
        if weight > 0.0 { q } else { self.q[i] }
    }

    fn position(&self, i: usize, scale: f64, orientations: &[DVec3]) -> DVec3 {
        let mut frame = self.frame(i, self.o[i], orientations);
        let mut weight = 0.0;
        for &(j,w) in &self.adj[i] {
            let (a,b,_,_) = math::compatible(frame,self.frame(j,self.o[j],orientations),scale,false);
            frame.o = a * weight + b * w;
            weight += w;
            if weight > TINY { frame.o /= weight; }
            frame.o -= frame.n.dot(frame.o - frame.p) * frame.n;
        }
        if let Some(c) = self.constraints[i] {
            let d = c.o - frame.o;
            frame.o += d - c.q.dot(d) * c.q;
            frame.o -= frame.n.dot(frame.o - frame.p) * frame.n;
        }
        if weight > 0.0 { math::snap(frame,scale) } else { self.o[i] }
    }
}

pub(super) struct Field {
    pub p: Vec<DVec3>,
    pub n: Vec<DVec3>,
    pub q: Vec<DVec3>,
    pub o: Vec<DVec3>,
    pub triangles: Vec<[usize; 3]>,
    pub topology: Directed,
    pub sharp: Vec<bool>,
    pub singular: Vec<bool>,
    pub scale: f64,
}

fn relax(level: &mut Level, orientations: Option<&[DVec3]>, scale: f64, scratch: &mut Vec<DVec3>) {
    for _ in 0..6 {
        for i in 0..level.groups.len() {
            let group = &level.groups[i];
            let update = |&v: &usize| match orientations {
                Some(q) => level.position(v, scale, q),
                None => level.orientation(v),
            };
            if group.len() >= 1024 {
                group.par_iter().map(update).collect_into_vec(scratch);
            } else {
                scratch.clear();
                scratch.extend(group.iter().map(update));
            }
            let values = if orientations.is_some() { &mut level.o } else { &mut level.q };
            for (&v, &value) in group.iter().zip(scratch.iter()) { values[v] = value; }
        }
    }
}

pub(super) fn optimize(
    mut p: Vec<DVec3>, mut triangles: Vec<[usize; 3]>, target: i32,
    seed: u32, sharp_edges: bool, boundary: bool, mut trace: Option<&mut super::trace::Trace>,
) -> Option<Field> {
    let mut area = 0.0;
    let mut length = 0.0;
    let mut largest = 0.0_f64;
    for &tri in &triangles {
        let [a,b,c] = tri.map(|i| p[i]);
        area += 0.5 * (b-a).cross(c-a).length();
        for len in [(b-a).length(), (c-b).length(), (a-c).length()] {
            largest = largest.max(len);
            length += len;
        }
    }
    let size = if target > 0 { f64::from(target) } else { p.len() as f64 };
    let scale = (area / size).sqrt();
    let edge_size = (scale * 0.5).min(2.0 * (length / (triangles.len() * 3) as f64));
    if !edge_size.is_finite() || edge_size <= 0.0 { return None; }
    if edge_size < largest { topology::subdivide(&mut triangles, &mut p, edge_size); }
    let topology = Directed::new(&triangles,p.len());
    let face_n: Vec<_> = if sharp_edges { triangles.iter().map(|&[i,j,k]| math::normalized((p[j]-p[i]).cross(p[k]-p[i]))).collect() } else { Vec::new() };
    let cos = (60.0_f64 / 180.0 * 3.141592654).cos();
    let sharp: Vec<_> = topology.opp.iter().enumerate().map(|(e,&o)| {
        (o == NONE && boundary) || sharp_edges && face_n[e/3].dot(face_n[if o == NONE { 0 } else { o/3 }]) < cos
    }).collect();
    let (n, area, adj) = topology::vertex_metrics(&p,&triangles,&topology,&sharp);
    let mut levels = vec![Level::new(p,n,area,adj,Vec::new())];
    for i in 0..25 {
        let next = levels[i].coarsen();
        let settled = next.p.len() == 1;
        levels.push(next);
        if settled { break; }
    }
    let mut rng = FieldRng::new(seed);
    for level in &mut levels {
        level.q.reserve(level.p.len());
        level.o.reserve(level.p.len());
        for (&p,&n) in level.p.iter().zip(&level.n) {
            let (s,t) = math::basis(n);
            let angle = rng.next() * 2.0 * std::f64::consts::PI;
            let x = rng.next() * 2.0 - 1.0;
            let y = rng.next() * 2.0 - 1.0;
            level.q.push(s * angle.cos() + t * angle.sin());
            level.o.push(p + (s*x + t*y)*scale);
        }
    }
    if boundary {
        let base = &mut levels[0];
        for (e,&o) in topology.opp.iter().enumerate() {
            if o != NONE { continue; }
            let (i,j) = (triangles[e/3][e%3],triangles[e/3][(e+1)%3]);
            let q = math::normalized(base.p[j] - base.p[i]);
            if q == DVec3::ZERO { continue; }
            base.constraints[i] = Some(Constraint { q, o: base.p[i] });
            base.constraints[j] = Some(Constraint { q, o: base.p[j] });
        }
        for l in 1..levels.len() {
            let (lower,upper) = levels.split_at_mut(l);
            let (prev,level) = (&lower[l-1],&mut upper[0]);
            for (i,&[a,b]) in level.children.iter().enumerate() {
                let v = prev.constraints[a];
                let w = prev.constraints.get(b).copied().flatten();
                let mut c = match (v,w) {
                    (None,None) => continue,
                    (Some(c),None) | (None,Some(c)) => c,
                    (Some(v),Some(w)) => {
                        let (x,y) = math::align(v.q,v.q,w.q,w.q);
                        let (o,p,_,_) = math::compatible(Frame { p:prev.p[a],n:prev.n[a],q:v.q,o:v.o },Frame { p:prev.p[b],n:prev.n[b],q:w.q,o:w.o },scale,false);
                        Constraint { q:x+y,o:(o+p)*0.5 }
                    }
                };
                let n = level.n[i];
                if c.q != DVec3::ZERO {
                    c.q -= n.dot(c.q) * n;
                    if c.q.length_squared() > TINY { c.q = math::normalized(c.q); }
                }
                if c.o != DVec3::ZERO { c.o -= n.dot(c.q-level.p[i]) * n; }
                level.constraints[i] = Some(c);
            }
        }
    }
    let mut record = |stage, base: &Level| {
        if let Some(t) = trace.as_mut() {
            let _ = t.fields(stage, scale, &triangles, &base.p, &base.n, &base.q, &base.o);
        }
    };
    record("initial", &levels[0]);
    let mut scratch = Vec::new();
    for l in (0..levels.len()).rev() {
        let (lower,upper) = levels.split_at_mut(l);
        let level = &mut upper[0];
        relax(level,None,scale,&mut scratch);
        if let Some(prev) = lower.last_mut() {
            for (i, children) in level.children.iter().enumerate() {
                let q = level.q[i];
                for &j in children.iter().filter(|&&j| j != NONE) { prev.q[j] = q - prev.n[j] * prev.n[j].dot(q); }
            }
        }
    }
    for l in 1..levels.len() {
        let (lower,upper) = levels.split_at_mut(l);
        let (prev,level) = (&lower[l-1],&mut upper[0]);
        for (i,&[a,b]) in level.children.iter().enumerate() {
            let mut q = prev.q[a];
            if b != NONE { let (x,y) = math::align(q,prev.n[a],prev.q[b],prev.n[b]); q = x+y; }
            q -= level.n[i].dot(q) * level.n[i];
            if q.length_squared() > TINY { q = math::normalized(q); }
            level.q[i] = q;
        }
    }
    let mut singular = vec![false; triangles.len()];
    let base = &mut levels[0];
    for (f,t) in triangles.iter().enumerate() {
        let mut total = 0;
        for k in 0..3 {
            let (a,b) = (t[k],t[(k+1)%3]);
            let (i,j) = math::rank(base.q[a],base.n[a],base.q[b],base.n[b]);
            total += j-i;
        }
        if total.rem_euclid(4) & 1 != 0 {
            singular[f] = true;
            if !(0..4).contains(&total) { base.q[t[0]] = -base.q[t[0]]; }
        }
    }
    record("orientation", base);
    let mut orientations = Vec::new();
    for l in (0..levels.len()).rev() {
        let (lower,upper) = levels.split_at_mut(l);
        let level = &mut upper[0];
        orientations.clear();
        orientations.extend(level.q.iter().copied().map(math::normalized));
        relax(level,Some(&orientations),scale,&mut scratch);
        if let Some(prev) = lower.last_mut() {
            for (i,children) in level.children.iter().enumerate() {
                let o = level.o[i];
                for &j in children.iter().filter(|&&j| j != NONE) { prev.o[j] = o - prev.n[j] * prev.n[j].dot(o - prev.p[j]); }
            }
        }
    }
    record("position", &levels[0]);
    let Level { p,n,q,o,.. } = levels.swap_remove(0);
    Some(Field { p,n,q,o,triangles,topology,sharp,singular,scale })
}
