use super::*;

const NULL: usize = usize::MAX;

pub(super) fn dot(a: Vec3, b: Vec3) -> f32 { (a.x*b.x + a.y*b.y) + a.z*b.z }
pub(super) fn norm(a: Vec3) -> Vec3 {
    let len = dot(a,a);
    if len > 1.0e-35 { a * (1.0 / len.sqrt()) } else { Vec3::ZERO }
}
fn length_sq(a: Vec3) -> f32 { dot(a,a) }
fn mix(a: Vec3, b: Vec3, t: f32) -> Vec3 { a*(1.0-t) + b*t }
fn factor(p: Vec3, a: Vec3, b: Vec3) -> f32 {
    let d = b-a;
    let len = length_sq(d);
    if len == 0.0 { 0.0 } else { dot(p-a,d)/len }
}

fn line_pair(u: Vec3, v: Vec3, a: Vec3, b: Vec3) -> Option<[Vec3;2]> {
    let d = v-u;
    let e = b-a;
    let cross = d.cross(e);
    let len = length_sq(cross);
    if len == 0.0 { return None; }
    if dot(a-u,cross) == 0.0 {
        let p = u+d*(dot((a-u).cross(e),cross)/len);
        return Some([p,p]);
    }
    let offset = cross*(dot(u-a,cross)/len);
    let start = a+offset;
    let end = b+offset;
    let e = end-start;
    let cross = d.cross(e);
    let p = u+d*(dot((start-u).cross(e),cross)/length_sq(cross));
    Some([p,p-offset])
}

fn segment_triangle(u: Vec3, v: Vec3, [a,b,c]: [Vec3;3]) -> Option<f32> {
    let (e1,e2,d) = (b-a,c-a,v-u);
    let p = d.cross(e2);
    let det = dot(e1,p);
    if det == 0.0 { return None; }
    let inv = 1.0/det;
    let s = u-a;
    let x = inv*dot(s,p);
    if !(0.0..=1.0).contains(&x) { return None; }
    let q = s.cross(e1);
    let y = inv*dot(d,q);
    if y < 0.0 || x+y > 1.0 { return None; }
    Some(inv*dot(e2,q))
}

fn point_triangle(p: Vec3, tri: [Vec3;3], eps_sq: f32) -> bool {
    for i in 0..3 {
        let [a,b,c] = [tri[i], tri[(i+1)%3], tri[(i+2)%3]];
        let n = (b + (c-b)*factor(a,b,c)) - a;
        let sq = length_sq(n);
        if sq == 0.0 { return false; }
        let f = dot(n,p-a)/sq;
        if f < 0.0 || f > 1.0 { return false; }
    }
    let [a,b,c] = tri;
    let n = (a-b).cross(b-c);
    let len = length_sq(n);
    if len == 0.0 { return false; }
    let q = p - n*((dot(n,p)-dot(n,a))/len);
    length_sq(q-p) <= eps_sq
}

#[derive(Clone, Copy)]
struct Epsilon { base: f32, double: f32, double_sq: f32, margin: f32, margin_sq: f32 }
impl Epsilon {
    fn new(base: f32) -> Self {
        let double = 2.0*base;
        let margin = 10.0*double;
        Self { base, double, double_sq: double*double, margin, margin_sq: margin*margin }
    }
}

fn line_triangle(u: Vec3, v: Vec3, tri: [Vec3;3], normal: Vec3, e: Epsilon) -> Option<(usize,Vec3)> {
    let dir = norm(u-v);
    let interior = |x| (e.margin..=1.0-e.margin).contains(&x);
    for i in 0..3 {
        let [a,b] = [tri[i],tri[(i+1)%3]];
        if dot(dir,norm(a-b)).abs() >= 1.0-e.base { continue; }
        if let Some([p,q]) = line_pair(u,v,a,b)
            && length_sq(p-q) <= e.margin_sq && interior(factor(q,a,b)) && interior(factor(p,u,v))
        { return Some((i,p)); }
    }
    if dot(dir,normal).abs() < e.base { return None; }
    let t = segment_triangle(u,v,tri)?;
    if !interior(t) { return None; }
    let p = mix(u,v,t);
    tri.into_iter().all(|q| length_sq(q-p) >= e.margin_sq).then_some((3,p))
}

#[derive(Default)]
struct Contacts { ids: [usize; 12], len: usize }
impl Contacts {
    fn slice(&self) -> &[usize] { &self.ids[..self.len] }
    fn has(&self, i: usize) -> bool { self.slice().contains(&i) }
    fn push(&mut self, i: usize) {
        if !self.has(i) {
            self.ids[self.len] = i;
            self.len += 1;
        }
    }
}

type Hit = Option<(usize,Vec3)>;
struct PairTests {
    hits: [Contacts;2],
    on_edges: [[Option<(Edge,usize)>;3];2],
    crossings: Option<[[Hit;3];2]>,
}

const BUCKETS: [usize; 27] = [5,11,17,37,67,131,257,521,1031,2053,4099,8209,16411,32771,
    65537,131101,262147,524309,1048583,2097169,4194319,8388617,16777259,33554467,67108879,134217757,268435459];

fn int_hash(mut k: usize) -> usize {
    k = k.wrapping_add(!(k << 16));
    k ^= k >> 5;
    k = k.wrapping_add(k << 3);
    k ^= k >> 13;
    k = k.wrapping_add(!(k << 9));
    k ^= k >> 17;
    k as u32 as usize
}

struct BucketLists {
    hash: fn(usize) -> usize,
    buckets: Vec<usize>,
    size: usize,
    rows: Vec<(usize,usize,Vec<usize>)>,
}
impl BucketLists {
    fn new(hash: fn(usize) -> usize) -> Self { Self { hash, buckets: vec![NULL; BUCKETS[0]], size: 0, rows: Vec::new() } }
    fn prepend(&mut self, key: usize, value: usize) {
        let b = (self.hash)(key) % self.buckets.len();
        let mut i = self.buckets[b];
        while i != NULL {
            let (k,next,row) = &mut self.rows[i];
            if *k == key {
                if !row.contains(&value) { row.push(value); }
                return;
            }
            i = *next;
        }
        self.rows.push((key,self.buckets[b],vec![value]));
        self.buckets[b] = self.rows.len()-1;
        if self.rows.len() <= self.buckets.len()*3/4 || self.size+1 == BUCKETS.len() { return; }
        self.size += 1;
        let mut table = vec![NULL;BUCKETS[self.size]];
        for &head in &self.buckets {
            let mut i = head;
            while i != NULL {
                let (k,next,_) = &mut self.rows[i];
                let b = (self.hash)(*k) % table.len();
                let old = *next;
                *next = table[b];
                table[b] = i;
                i = old;
            }
        }
        self.buckets = table;
    }
    fn ordered_rows(&mut self) -> impl Iterator<Item=(usize,Vec<usize>)> + '_ {
        self.buckets.iter().copied()
            .filter(|&i| i != NULL).flat_map(|mut i| {
                let rows = &self.rows;
                std::iter::from_fn(move || {
                    if i == NULL { return None; }
                    let row = i;
                    i = rows[i].1;
                    Some(row)
                })
            }).collect::<Vec<_>>().into_iter().map(|i| {
                let (key,_,row) = &mut self.rows[i];
                (*key,std::mem::take(row))
            })
    }
}

// The original edges are dense. Only edges created, split or removed by the cut
// need hash lookups, and only at vertices whose edge index changed.
struct EdgeIndex {
    offsets: Vec<u32>,
    rows: Vec<[u32;2]>,
    changed: Vec<bool>,
    edits: FxHashMap<u64,u32>,
}

impl EdgeIndex {
    fn new(mesh: &Mesh) -> Self {
        let mut offsets = vec![0u32; mesh.positions.len()+1];
        for &[a,b] in &mesh.edges { offsets[a.min(b)] += 1; }
        let mut total = 0;
        for n in &mut offsets {
            total += *n;
            *n = total;
        }
        let mut rows = vec![[0;2]; mesh.edges.len()];
        for (i,&[a,b]) in mesh.edges.iter().enumerate().rev() {
            let [a,b] = key(a,b);
            offsets[a] -= 1;
            rows[offsets[a] as usize] = [b as u32,i as u32];
        }
        Self { offsets, rows, changed: Vec::new(), edits: FxHashMap::default() }
    }

    fn edit(&mut self, [a,b]: Edge, value: u32) {
        if a >= self.changed.len() { self.changed.resize(a+1,false); }
        self.changed[a] = true;
        self.edits.insert(packed_edge([a,b]),value);
    }

    fn get(&self, [a,b]: Edge) -> Option<usize> {
        if self.changed.get(a) == Some(&true) {
            if let Some(&e) = self.edits.get(&packed_edge([a,b])) {
                return (e != u32::MAX).then_some(e as usize);
            }
        }
        if a+1 >= self.offsets.len() { return None; }
        self.rows[self.offsets[a] as usize..self.offsets[a+1] as usize]
            .iter().rev().find(|row| row[0] == b as u32).map(|row| row[1] as usize)
    }
}

pub(super) struct Cuts {
    eps: Epsilon,
    cache: FxHashMap<[usize;4], usize>,
    ids: EdgeIndex,
    original_edges: usize,
    edge_source: Vec<u32>,
    evaluate: bool,
    trim: bool,
    edge_verts: BucketLists,
    face_edges: BucketLists,
    pub(super) wire: FxHashSet<usize>,
    pub(super) dissolve: Vec<usize>,
    pub(super) disks: FxHashMap<usize,Vec<usize>>,
    pub(super) disk_anchor: FxHashMap<usize,usize>,
    pub(super) dead: FxHashSet<usize>,
    pub(super) modified_faces: Vec<usize>,
}

impl Cuts {
    pub(super) fn new(mesh: &Mesh, eps: f32, edit: bool, evaluate: bool, trim: bool) -> Self {
        Self { eps: Epsilon::new(eps), cache: FxHashMap::default(),
            ids: EdgeIndex::new(mesh), trim,
            original_edges:mesh.edges.len(), edge_source:Vec::new(),evaluate,
            edge_verts: BucketLists::new(if edit { |edge| edge.wrapping_mul(5) } else {
                |edge| edge.wrapping_mul(72) >> 4
            }),
            face_edges: BucketLists::new(int_hash), wire: FxHashSet::default(),
            dissolve: Vec::new(), disks: FxHashMap::default(), disk_anchor:FxHashMap::default(),
            dead: FxHashSet::default(), modified_faces:Vec::new() }
    }

    pub(super) fn edge(&self, [a,b]: Edge) -> Option<usize> {
        self.ids.get(key(a,b))
    }

    pub(super) fn disk(&self, v: usize) -> impl DoubleEndedIterator<Item=usize> + '_ {
        let row = self.disks.get(&v).map_or(&[][..],Vec::as_slice);
        let anchor = self.disk_anchor.get(&v)
            .and_then(|e| row.iter().position(|item| item == e)).unwrap_or(0);
        row[anchor..].iter().chain(&row[..anchor]).copied()
    }

    fn append_to_disk(&mut self, v: usize, e: usize) {
        if let Some(row) = self.disks.get_mut(&v) {
            match self.disk_anchor.get(&v).and_then(|a| row.iter().position(|item| item == a)) {
                Some(i) if i != 0 => row.insert(i,e),
                _ => row.push(e),
            }
        }
    }

    fn remove_from_disk(&mut self, v: usize, e: usize) {
        let Some(row) = self.disks.get_mut(&v) else { return; };
        let Some(i) = row.iter().position(|&item| item == e) else { return; };
        row.remove(i);
        if self.disk_anchor.get(&v) == Some(&e) {
            if let Some(&next) = row.get(i).or_else(|| row.first()) {
                self.disk_anchor.insert(v,next);
            } else {
                self.disk_anchor.remove(&v);
            }
        }
    }

    pub(super) fn reattach_disk_edges(&mut self, v: usize, edges: &[usize]) {
        let row = self.disks.get_mut(&v).unwrap();
        if let Some(anchor) = self.disk_anchor.remove(&v)
            && let Some(i) = row.iter().position(|&e| e == anchor)
        {
            row.rotate_left(i);
        }
        row.retain(|e| !edges.contains(e));
        row.extend_from_slice(edges);
    }

    pub(super) fn source(&self, e: usize) -> u32 {
        if e < self.original_edges { e as u32 }
        else { self.edge_source[e-self.original_edges] }
    }

    pub(super) fn create_edge(&mut self, mesh: &mut Mesh, edge: Edge) -> usize {
        let [a,b] = edge;
        let index = mesh.edges.len();
        mesh.edges.push(edge);
        self.ids.edit(key(a,b),index as u32);
        if self.evaluate { self.edge_source.push(u32::MAX); }
        for v in edge { self.append_to_disk(v,index); }
        index
    }

    fn edge_triangle(&mut self, mesh: &mut Mesh, edge: Edge, tri: &Triangle, id: usize,
        evaluate: impl FnOnce(Vec3,Vec3,Epsilon) -> Hit) -> Option<usize>
    {
        let [a,b] = key(edge[0],edge[1]);
        let verts = tri.vertices();
        let keys = std::array::from_fn::<_,4,_>(|i| {
            if i == 3 { return [a,b,id,NULL]; }
            let [c,d] = key(verts[i],verts[(i+1)%3]);
            if a > c { [c,d,a,b] } else { [a,b,c,d] }
        });
        for k in &keys {
            if let Some(&v) = self.cache.get(k) { return Some(v); }
        }
        let (side, p) = evaluate(mesh.positions[a],mesh.positions[b],self.eps)?;
        let v = mesh.positions.len();
        mesh.positions.push(p);
        mesh.attrs.push_vert_default();
        if self.trim { mesh.white_trim_vertices(v); }
        if let Some(edge) = self.edge([a,b]) { self.edge_verts.prepend(edge,v); }
        else { self.dissolve.push(v); }
        if side != 3 && let Some(edge) = self.edge([verts[side],verts[(side+1)%3]]) {
            self.edge_verts.prepend(edge,v);
        }
        self.cache.insert(keys[side],v);
        Some(v)
    }

    fn prepare(&self, mesh: &Mesh, pair: [&Triangle;2], knife: bool, parallel: bool) -> Option<PairTests> {
        let [a,b] = pair;
        if a.face == b.face { return None; }
        let shared = a.ids.iter().any(|v| b.ids.contains(v));
        if !knife && shared { return None; }
        if knife && shared && mesh.faces[a.face as usize].pairs().any(|(p,q)| mesh.faces[b.face as usize].pairs().any(|(u,v)| {
            key(p.vertex,q.vertex) == key(u.vertex,v.vertex)
        })) { return None; }
        let verts = pair.map(Triangle::vertices);
        let coords = pair.map(|t| t.coordinates(&mesh.positions));
        let mut hits = [Contacts::default(), Contacts::default()];
        let mut on_edges = [[None;3];2];
        let close = self.eps.double_sq;
        for i in 0..3 {
            for j in 0..3 {
                if length_sq(coords[0][i]-coords[1][j]) <= close {
                    hits[0].push(verts[0][i]);
                    hits[1].push(verts[1][j]);
                }
            }
        }
        for side in 0..2 {
            let other = 1-side;
            for (i,&p) in coords[side].iter().enumerate() {
                let v = verts[side][i];
                if hits[side].has(v) { continue; }
                for j in 0..3 {
                    let k = (j+1)%3;
                    let edge = [verts[other][j],verts[other][k]];
                    if edge.into_iter().any(|v| hits[other].has(v)) { continue; }
                    let [q,r] = [coords[other][j],coords[other][k]];
                    let t = factor(p,q,r);
                    if t > -self.eps.base && t < 1.0+self.eps.base && length_sq(mix(q,r,t)-p)<=close {
                        hits[other].push(v);
                        on_edges[side][i] = Some((edge,v));
                        break;
                    }
                }
            }
        }
        for side in 0..2 {
            let [a,b,c] = coords[1-side];
            let center = (a+b+c)*(1.0/3.0);
            let tri = [a,b,c].map(|p| center+(p-center)*(1.0-self.eps.double));
            for (i,&p) in coords[side].iter().enumerate() {
                let v = verts[side][i];
                if !hits[side].has(v) && point_triangle(p,tri,close) {
                    hits[0].push(v); hits[1].push(v);
                }
            }
        }
        let crossings = (parallel && (hits[0].len < 3 || hits[1].len < 3)).then(|| {
            let normals = coords.map(|[a,b,c]| norm((a-b).cross(b-c)));
            std::array::from_fn(|side| std::array::from_fn(|i| {
                let j = (i+1)%3;
                let [a,b] = [verts[side][i],verts[side][j]];
                if hits[side].has(a) || hits[side].has(b) { return None; }
                let (a,b) = if a < b { (i,j) } else { (j,i) };
                line_triangle(coords[side][a],coords[side][b],coords[1-side],normals[1-side],self.eps)
            }))
        });
        Some(PairTests { hits,on_edges,crossings })
    }

    fn apply(&mut self, mesh: &mut Mesh, pair: [&Triangle;2], tri_ids: [usize;2], tests: PairTests) {
        let PairTests { mut hits,on_edges,crossings } = tests;
        for (edge,vert) in on_edges.into_iter().flatten().flatten() {
            if let Some(edge) = self.edge(edge) { self.edge_verts.prepend(edge,vert); }
        }
        if hits[0].len >= 3 && hits[1].len >= 3 { return; }
        let verts = pair.map(Triangle::vertices);
        let geo = crossings.is_none().then(|| {
            let coords = pair.map(|t| t.coordinates(&mesh.positions));
            (coords,coords.map(|[a,b,c]| norm((a-b).cross(b-c))))
        });
        for side in 0..2 {
            let other = 1-side;
            for i in 0..3 {
                let e = [verts[side][i],verts[side][(i+1)%3]];
                if e.into_iter().any(|v| hits[side].has(v)) { continue; }
                let evaluate = |a,b,eps| match geo {
                    Some((coords,normals)) => line_triangle(a,b,coords[other],normals[other],eps),
                    None => crossings.unwrap()[side][i],
                };
                if let Some(v) = self.edge_triangle(mesh,e,pair[other],tri_ids[other],evaluate) {
                    hits[0].push(v); hits[1].push(v);
                }
            }
        }
        for (tri,hits) in pair.into_iter().zip(hits) {
            let &[v,w] = hits.slice() else { continue; };
            let edge = self.edge([v,w]).unwrap_or_else(|| self.create_edge(mesh,[v,w]));
            self.wire.insert(edge);
            let f = tri.face as usize;
            if !mesh.faces[f].pairs().any(|(a,b)| key(a.vertex,b.vertex) == key(v,w)) {
                self.face_edges.prepend(f,edge);
            }
        }
    }

    pub(super) fn intersect(&mut self, mesh: &mut Mesh, tris: &[Triangle], pairs: Vec<Vec<[u32;2]>>, knife: bool) {
        let triangles = |ids: [u32;2]| ids.map(|i| &tris[i as usize]);
        // Perform read-only intersection work in parallel, but insert vertices
        // and consult the shared intersection cache in the original BVH order.
        let mut tests = Vec::new();
        for row in pairs {
            for chunk in row.chunks(4096) {
                if chunk.len() >= 512 {
                    chunk.par_iter().map(|&ids| self.prepare(mesh,triangles(ids),knife,true)).collect_into_vec(&mut tests);
                    for (&ids,test) in chunk.iter().zip(tests.drain(..)) {
                        if let Some(test) = test { self.apply(mesh,triangles(ids),ids.map(|i| i as usize),test); }
                    }
                } else {
                    for &ids in chunk {
                        let pair = triangles(ids);
                        if let Some(test) = self.prepare(mesh,pair,knife,false) {
                            self.apply(mesh,pair,ids.map(|i| i as usize),test);
                        }
                    }
                }
            }
        }
    }

    pub(super) fn net_faces(&self) -> impl Iterator<Item=usize> + '_ {
        self.face_edges.rows.iter().map(|row| row.0)
    }

    pub(super) fn splices(&mut self, mesh: &mut Mesh, mut original: Option<&mut FaceEdges<'_>>) {
        self.cache = FxHashMap::default();
        for (f,_,_) in &self.face_edges.rows {
            for c in &mesh.faces[*f].corners { self.disks.entry(c.vertex).or_default(); }
        }
        for &v in self.face_edges.rows.iter().flat_map(|(_,_,es)| es).flat_map(|&e| &mesh.edges[e]) {
            self.disks.entry(v).or_default();
        }
        for &v in self.wire.iter().flat_map(|&e| &mesh.edges[e]) { self.disks.entry(v).or_default(); }
        for &(e,_,ref vs) in &self.edge_verts.rows {
            for &v in mesh.edges[e].iter().chain(vs) { self.disks.entry(v).or_default(); }
        }
        if self.disks.is_empty() { return; }
        let mut cut = vec![false;mesh.positions.len()];
        for &v in self.disks.keys() { cut[v] = true; }
        for (e,&[a,b]) in mesh.edges.iter().enumerate() {
            if cut[a] { self.disks.get_mut(&a).unwrap().push(e); }
            if cut[b] { self.disks.get_mut(&b).unwrap().push(e); }
        }
        if self.edge_verts.rows.is_empty() { return; }
        let mut radial = FxHashMap::<usize,Vec<usize>>::default();
        for &(e,_,_) in &self.edge_verts.rows { radial.insert(e,Vec::new()); }
        if let Some(input) = original.as_ref() {
            let mut cut_edges = vec![false;mesh.edges.len()];
            for &e in radial.keys() { cut_edges[e] = true; }
            for (i,&e) in input.input.corner_edges.iter().enumerate() {
                if cut_edges[e as usize] {
                    let f = input.input.offsets.partition_point(|&o| o as usize <= i)-1;
                    input.load(mesh,f);
                    radial.get_mut(&(e as usize)).unwrap().push(f);
                }
            }
        } else {
            for (f,face) in mesh.faces.iter().enumerate() {
                for (a,b) in face.pairs() {
                    if let Some(e) = self.edge([a.vertex,b.vertex]) && let Some(row) = radial.get_mut(&e) {
                        row.push(f);
                    }
                }
            }
        }
        let rows: Vec<_> = self.edge_verts.ordered_rows().collect();
        for (e,mut row) in rows {
            let [mut from,to] = mesh.edges[e];
            let origin = mesh.positions[from];
            row.reverse();
            row.sort_unstable_by(|&a,&b| length_sq(mesh.positions[a]-origin).total_cmp(&length_sq(mesh.positions[b]-origin)));
            for target in row {
                let [a,b] = mesh.edges[e];
                if from != a && from != b { continue; }
                let p = mesh.positions[target];
                let fac = factor(p,mesh.positions[a],mesh.positions[b]).clamp(0.0,1.0);
                let old = key(a,b);
                // A splice keeps the previously allocated vertex and its own point data.
                let splice = target != to && target != from && self.edge([from,target]).is_none()
                    && self.edge([to,target]).is_none()
                    && radial[&e].iter().all(|&f| mesh.faces[f].corners.iter().all(|c| c.vertex != target));
                let v = if splice { target } else {
                    let v = mesh.add_lerp(from,to,fac,p);
                    for attr in &mut mesh.attrs.point_attrs {
                        if matches!(attr.name.as_str(),".select_vert"|".hide_vert") {
                            attr.values[v] = attrs::AttrElem::Bool(false);
                        }
                    }
                    v
                };
                self.ids.edit(old,u32::MAX);
                mesh.edges[e] = if a == from { [v,b] } else { [a,v] };
                self.ids.edit(key(v,to),e as u32);
                let disk = self.disks.entry(from).or_default();
                disk.retain(|&id| id != e);
                self.disks.entry(v).or_default().push(e);
                let left = self.create_edge(mesh,[from,v]);
                if self.evaluate {
                    let source = self.source(e);
                    self.edge_source[left-self.original_edges] = source;
                }
                if self.wire.contains(&e) { self.wire.insert(left); }
                mesh.attrs.propagate_edge_split(old,&[from,v,to]);
                for layer in &mut mesh.attrs.edge_attrs { layer.values.remove(&old); }
                for &f in &radial[&e] {
                    let face = &mut mesh.faces[f];
                    let Some(i) = face.pairs().position(|(a,b)| key(a.vertex,b.vertex) == old) else { continue; };
                    self.modified_faces.push(f);
                    if let Some(input) = original.as_deref_mut() { input.dirty[f] = true; }
                    let j = (i+1)%face.corners.len();
                    let t = if face.corners[i].vertex == from { fac } else { 1.0-fac };
                    let uv = face.corners[i].uv*(1.0-t)+face.corners[j].uv*t;
                    face.corners.insert(i+1,Corner { vertex:v,uv });
                    for attr in &mut mesh.attrs.corner_attrs {
                        let row = &mut attr.values[f];
                        let val = attrs::AttrElem::lerp(row[i],row[j],t,attr.name == "custom_normal");
                        row.insert(i+1,val);
                    }
                }
                from = target;
            }
        }
    }

    pub(super) fn kill_edge(&mut self, mesh: &Mesh, e: usize) {
        self.dead.insert(e);
        self.wire.remove(&e);
        let [a,b] = mesh.edges[e];
        self.ids.edit(key(a,b),u32::MAX);
        for v in [a,b] { self.remove_from_disk(v,e); }
    }

    pub(super) fn move_endpoint(&mut self, mesh: &mut Mesh, e: usize, from: usize, to: usize) {
        let old = mesh.edges[e];
        let new = old.map(|v| if v == from { to } else { v });
        let k = key(old[0],old[1]);
        let new_key = key(new[0],new[1]);
        self.ids.edit(k,u32::MAX);
        self.ids.edit(new_key,e as u32);
        mesh.edges[e] = new;
        self.remove_from_disk(from,e);
        self.disks.entry(to).or_default();
        self.append_to_disk(to,e);
        for attr in &mut mesh.attrs.edge_attrs {
            if let Some(value) = attr.values.remove(&k) { attr.values.insert(new_key,value); }
        }
    }

    pub(super) fn has_net(&self) -> bool { !self.face_edges.rows.is_empty() }

    pub(super) fn nets(&mut self) -> Vec<(usize,Vec<usize>)> {
        self.face_edges.ordered_rows().map(|(face,mut row)| { row.reverse(); (face,row) }).collect()
    }
}
