use super::*;
use super::uv_selection::{Domain, Settings, Uv, load};
use ba_core::bmesh::uv::editor_topology::{NONE, chain};
use glam::Vec2;

fn root(links: &mut [usize], mut i: usize) -> usize {
    while links[i] != i { links[i] = links[links[i]]; i = links[i]; }
    i
}
fn join(links: &mut [usize], a: usize, b: usize) {
    let a = root(links,a);
    let b = root(links,b);
    links[a.max(b)] = a.min(b);
}

struct Edge { corners: [usize; 2], lp: usize, mesh: usize, boundary: bool }
struct Layout {
    vertex: Vec<usize>,
    reps: Vec<usize>,
    island: Vec<usize>,
    islands: usize,
    edges: Vec<Edge>,
    edge: Vec<usize>,
    vertex_head: Vec<usize>,
    vertex_link: Vec<usize>,
    edge_head: Vec<usize>,
    edge_link: Vec<usize>,
}

fn layout(m: &Uv, seam: &[bool]) -> Layout {
    let top = &m.topology;
    let mut winding = vec![false; m.face.len()];
    let mut parents = (0..m.uv.len()).collect::<Vec<_>>();
    let mut faces = (0..m.face.len()).collect::<Vec<_>>();
    for f in m.faces() {
        winding[f] = m.loops(f).map(|i| m.uv[i].perp_dot(m.uv[top.next[i]])).sum::<f32>() > 0.;
    }
    let endpoint = |i:usize| {
        let j = top.next[i];
        if m.mesh.corner_verts[i] <= m.mesh.corner_verts[j] { [i,j] } else { [j,i] }
    };
    for f in m.faces() {
        for i in m.loops(f) {
            if seam[m.mesh.corner_edges[i] as usize] { continue; }
            let [a,b] = endpoint(i);
            for j in chain(&top.shared_edge, top.shared_edge[i]) {
                let g = top.face[j];
                if winding[f] != winding[g] { continue; }
                let [c,d] = endpoint(j);
                if (m.uv[a] - m.uv[c]).abs().max_element() >= 0.0001 || (m.uv[b] - m.uv[d]).abs().max_element() >= 0.0001 { continue; }
                if m.v[a] == m.v[c] { join(&mut parents,a,c); join(&mut faces,f,g); }
                if m.v[b] == m.v[d] { join(&mut parents,b,d); join(&mut faces,f,g); }
            }
        }
    }
    let mut island_id = vec![NONE; m.face.len()];
    let mut islands = 0;
    for f in m.faces() {
        let r = root(&mut faces,f);
        if island_id[r] == NONE { island_id[r] = islands; islands += 1; }
        island_id[f] = island_id[r];
    }
    let mut reps = Vec::new();
    let mut vertex = vec![NONE; m.uv.len()];
    let mut island = Vec::new();
    for f in m.faces() {
        for i in m.loops(f) {
            let r = root(&mut parents,i);
            if vertex[r] == NONE { vertex[r] = reps.len(); reps.push(i); island.push(island_id[f]); }
            vertex[i] = vertex[r];
        }
    }
    let mut sorted: Vec<_> = m.faces().flat_map(|f| m.loops(f)).map(|i| {
        let [a,b] = endpoint(i).map(|j| vertex[j]);
        (a,b,i)
    }).collect();
    sorted.sort_unstable();
    let mut edge = vec![NONE; m.uv.len()];
    let mut edges = Vec::new();
    for group in sorted.chunk_by(|a,b| a.0 == b.0 && a.1 == b.1) {
        let (a,b,lp) = group[0];
        for &(_,_,i) in group { edge[i] = edges.len(); }
        edges.push(Edge { corners: [a,b], lp, mesh: m.mesh.corner_edges[lp] as usize, boundary: group.len() == 1 });
    }
    let mut vertex_head = vec![NONE; m.mesh.positions.len()];
    let mut vertex_link = vec![NONE; reps.len()];
    for (i, &lp) in reps.iter().enumerate().rev() {
        vertex_link[i] = std::mem::replace(&mut vertex_head[m.mesh.corner_verts[lp] as usize], i);
    }
    let mut edge_head = vec![NONE; m.mesh.edges.len()];
    let mut edge_link = vec![NONE; edges.len()];
    let mut boundary = vec![false;m.mesh.edges.len()];
    for (i, e) in edges.iter().enumerate().rev() {
        edge_link[i] = std::mem::replace(&mut edge_head[e.mesh],i);
        boundary[e.mesh] |= e.boundary;
    }
    for (edge, head) in edge_head.iter_mut().enumerate() {
        if !boundary[edge] { *head=NONE; }
    }
    Layout { vertex, reps, island, islands, edges, edge, vertex_head, vertex_link, edge_head, edge_link }
}

struct Options { edge: bool, stored_edge: bool, midpoint: bool, snap: bool, clear: bool, limit: f32, original: bool }
struct Prepared { layout: Layout, selected: Vec<bool>, active: Vec<bool>, seam: Vec<bool>, seam_attr: &'static str, eligible: Vec<bool> }
impl Prepared {
    fn near(&self, m: &Uv, a: usize, b: usize, o: &Options) -> bool {
        if a == b || (!self.eligible.is_empty()&&(!self.eligible[self.island(a,o)]||!self.eligible[self.island(b,o)])) { return false; }
        let p = |i: usize| m.uv[self.layout.reps[i]];
        let test = |a,b| (p(a) - p(b)).abs().max_element() < o.limit;
        if o.edge {
            let [u,v] = self.layout.edges[a].corners;
            let [x,y] = self.layout.edges[b].corners;
            test(u,x) && test(v,y)
        } else { test(a,b) }
    }
    fn island(&self, i: usize, o: &Options) -> usize {
        self.layout.island[if o.edge { self.layout.edges[i].corners[0] } else { i }]
    }
    fn linked(&self, m: &Uv, i: usize, edge: bool) -> impl Iterator<Item=usize> + '_ {
        let l = &self.layout;
        let (links, first) = if edge {
            let e = &l.edges[i];
            (&l.edge_link, l.edge_head[e.mesh])
        } else { (&l.vertex_link, l.vertex_head[m.mesh.corner_verts[l.reps[i]] as usize]) };
        chain(links,first)
    }
    fn prepare(e: &NativeEngine, m: &Uv, o: &Options, redo: &[Value]) -> Rna<Self> {
        let seam_attr=super::super::uv::seam_attribute(e,m.handle)?;
        let seam = super::super::uv::flags(e,m.handle,seam_attr,m.mesh.edges.len())?;
        let layout = layout(m,&seam);
        let islands = layout.islands;
        let mut prep = Self { layout, selected: Vec::new(), active: vec![false; islands], seam, seam_attr, eligible:Vec::new() };
        let l = &prep.layout;
        let stored = if redo.is_empty() { o.edge } else { o.stored_edge };
        let mut selected = vec![false; if stored { l.edges.len() } else { l.reps.len() }];
        let mut add = |lp: usize| {
            let i = if stored { l.edge[lp] } else { l.vertex[lp] };
            for j in prep.linked(m,i,stored) { selected[j] = true; }
        };
        if redo.is_empty() {
            for f in m.faces() { for i in m.loops(f) { if if stored { m.edge[i] } else { m.v[i] } { add(i); } } }
        } else {
            for item in redo.iter().rev() {
                let f = item.get("face_index").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()).filter(|&f| m.visible.get(f).copied().unwrap_or(false)).ok_or_else(|| ShimError::value("invalid stitch face index"))?;
                let j = item.get("element_index").and_then(Value::as_u64).and_then(|i| usize::try_from(i).ok()).ok_or_else(|| ShimError::value("invalid stitch element index"))?;
                let i = m.loops(f).nth(j).ok_or_else(|| ShimError::value("invalid stitch element index"))?;
                add(i);
            }
        }
        prep.selected = if stored == o.edge { selected } else if o.edge {
            l.edges.iter().map(|e| e.corners.iter().all(|&i| selected[i])).collect()
        } else {
            let mut v = vec![false; l.reps.len()];
            for (edge, on) in l.edges.iter().zip(selected) { if on { v[edge.corners[0]] = true; v[edge.corners[1]] = true; } }
            v
        };
        if o.original {
            let l=&prep.layout;
            let mut selected=vec![false;islands];
            for f in m.faces() {
                for i in m.loops(f) {
                    if m.v[i]&&m.v[m.topology.next[i]] {
                        selected[l.island[l.vertex[i]]]=true;
                    }
                }
            }
            prep.eligible=vec![false;islands];
            for edge in &l.edges {
                let i=l.island[edge.corners[0]];
                prep.eligible[i]|=selected[i]&&edge.boundary&&!prep.seam[edge.mesh];
            }
        }
        let mut active = vec![false; islands];
        for (i,&selected) in prep.selected.iter().enumerate() {
            if !selected { continue; }
            for j in prep.linked(m,i,o.edge) {
                if prep.near(m,i,j,o) {
                    active[prep.island(i,o)] = true;
                    active[prep.island(j,o)] = true;
                }
            }
        }
        prep.active = active;
        Ok(prep)
    }
}

#[derive(Clone, Copy, Default)]
struct Transform { delta: Vec2, center: Vec2, n: usize, angle: [f32; 2], counts: [usize; 2] }
impl Transform {
    fn rotation(&mut self, a: Vec2, b: Vec2, half: bool) {
        let d = usize::from(a.perp_dot(b) <= 0.);
        self.counts[d] += 1;
        self.angle[d] += a.dot(b).clamp(-1.,1.).acos() * if half { 0.5 } else { 1. };
    }
    fn apply(self, p: Vec2, aspect: Vec2) -> Vec2 {
        if self.n == 0 { return p; }
        let [a,b] = self.angle;
        let [pa,pb] = self.counts.map(|n| n as f32);
        let turn = if pa + pb == 0. { 0. } else if pa == 0. || pb == 0. || a / pa + b / pb < std::f32::consts::FRAC_PI_2 { (a - b) / (pa + pb) }
            else { (a + std::f32::consts::TAU * pb - b) / (pa + pb) };
        let mid = self.center / self.n as f32;
        mid + Vec2::from_angle(turn).rotate((p - mid) * aspect) / aspect + self.delta / self.n as f32
    }
}

fn weld(e: &mut NativeEngine, mut m: Uv, mut prep: Prepared, o: &Options, base: usize, aspect: Vec2, s: Settings) -> Rna<()> {
    let l = &prep.layout;
    let p = |i:usize| m.uv[l.reps[i]];
    let mut destination = vec![None; l.reps.len()];
    let mut stitched = vec![false; l.edges.len()];
    let pair = |i,j| {
        let a = prep.island(i,o);
        let b = prep.island(j,o);
        (a != b || (!o.snap && o.midpoint)) && prep.near(&m,i,j,o)
    };
    for (i,&selected) in prep.selected.iter().enumerate() {
        if !selected { continue; }
        let island = prep.island(i,o);
        if !prep.linked(&m,i,o.edge).any(|j| pair(i,j) && (island == base || prep.island(j,o) == base)) { continue; }
        let vertices = if o.edge { stitched[i] = true; &l.edges[i].corners[..] } else { std::slice::from_ref(&i) };
        let mut next = [Vec2::ZERO; 2];
        for (j,&v) in vertices.iter().enumerate() { next[j] = p(v); }
        let mut n = 1;
        if !(o.snap && island == base && !o.midpoint) {
            for j in prep.linked(&m,i,o.edge).filter(|&j| pair(i,j)) {
                if !o.midpoint && prep.island(j,o) != base { continue; }
                let others = if o.edge { &l.edges[j].corners[..] } else { std::slice::from_ref(&j) };
                for (v,&from) in next.iter_mut().zip(others) {
                    if o.midpoint { *v += p(from); } else { *v = p(from); }
                }
                if o.midpoint { n += 1; }
            }
        }
        for (&v, d) in vertices.iter().zip(next) { destination[v] = Some(d / n as f32); }
    }
    let mut transforms = vec![Transform::default(); l.islands];
    if o.snap {
        for (i,d) in destination.iter().enumerate() {
            if let Some(d) = d {
                let tf = &mut transforms[l.island[i]];
                tf.delta += d - p(i);
                tf.center += p(i);
                tf.n += 1;
            }
        }
        for (i, edge) in l.edges.iter().enumerate() {
            let [a,b] = edge.corners;
            if let (Some(u),Some(v)) = (destination[a],destination[b]) {
                if (o.edge && stitched[i]) || (!o.edge && edge.boundary) {
                    transforms[l.island[a]].rotation(((p(b)-p(a))*aspect).normalize_or_zero(), ((v-u)*aspect).normalize_or_zero(), false);
                }
            }
        }
        if !o.edge {
            let mut normals = vec![Vec2::ZERO; l.reps.len()];
            for edge in &l.edges {
                if !edge.boundary { continue; }
                let tangent = (m.uv[m.topology.next[edge.lp]] - m.uv[edge.lp]) * aspect;
                let normal = -tangent.perp().normalize_or_zero();
                for i in edge.corners { normals[i] = (normals[i] + normal).normalize_or_zero(); }
            }
            let using_edges: Vec<_> = transforms.iter().map(|tf| tf.counts != [0,0]).collect();
            for (i,d) in destination.iter().enumerate() {
                let island = l.island[i];
                if d.is_none() || using_edges[island] || (island == base && !o.midpoint) { continue; }
                for j in prep.linked(&m,i,false).filter(|&j| pair(i,j) && (o.midpoint || l.island[j] == base)) {
                    transforms[island].rotation(-normals[i], normals[j], o.midpoint);
                }
            }
        }
    }
    let mut changed_seams = false;
    if o.snap && o.clear {
        for (i, edge) in l.edges.iter().enumerate() {
            let [a,b] = edge.corners;
            if (o.edge && stitched[i]) || (!o.edge && destination[a].is_some() && destination[b].is_some()) {
                changed_seams |= std::mem::replace(&mut prep.seam[edge.mesh],false);
            }
        }
    }
    let mut changed = false;
    let mut select = Vec::new();
    for (lp, &i) in l.vertex.iter().enumerate() {
        if i == NONE { continue; }
        let island = l.island[i];
        let old = m.uv[lp];
        let next = if let Some(d) = destination[i] { select.push(lp); d }
            else if o.snap && (island != base || o.midpoint) { transforms[island].apply(old,aspect) } else { old };
        changed |= next != old;
        m.uv[lp] = next;
    }
    if changed { m.store_uv(e)?; }
    if changed_seams { super::super::uv::set_flags(e,m.handle,prep.seam_attr,MeshAttributeDomain::Edge,&prep.seam)?; }
    if !select.is_empty() { m.apply(Domain::Vertex,&select,true,s.without_sticky()); }
    if o.original { m.store_initialized_sync(e, s)?; }
    if !select.is_empty() { m.store(e,s)?; }
    Ok(())
}

pub(in super::super) fn for_original_bounds(e:&mut NativeEngine,t:&Targets) -> Rna<bool> {
    let s=Settings::read(e,t)?;
    let o=Options {edge:false,stored_edge:false,midpoint:false,snap:true,clear:false,limit:f32::INFINITY,original:true};
    let mut initialized=false;
    for m in load(e,t,s)? {
        let prep=Prepared::prepare(e,&m,&o,&[])?;
        initialized|=prep.layout.islands!=0;
        if let Some(base)=prep.active.iter().position(|&yes|yes) {
            let aspect=super::view::aspect(e,t);
            weld(e,m,prep,&o,base,aspect,s)?;
        } else {
            m.store_initialized_sync(e, s)?;
        }
    }
    Ok(initialized)
}

pub(super) fn stitch(e: &mut NativeEngine, k: &Kw, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e,t)?;
    let edge = choice(k,"mode", if s.domain == Domain::Vertex { "VERTEX" } else { "EDGE" }, &["VERTEX","EDGE"])? == "EDGE";
    let o = Options { edge, stored_edge: choice(k,"stored_mode","VERTEX", &["VERTEX","EDGE"])? == "EDGE",
        midpoint: operator_bool(k,"midpoint_snap",false)?, snap: operator_bool(k,"snap_islands",true)?, clear: operator_bool(k,"clear_seams",true)?,
        limit: if operator_bool(k,"use_limit",false)? { number(k,"limit",0.01)?.max(0.) } else { f32::INFINITY }, original:false };
    let mut work = load(e,t,s)?;
    if work.is_empty() { reports.push("No objects selected".to_owned()); return Ok("CANCELLED"); }
    if work.len() > 64 { return Err(ShimError::range("Stitching only works with at most 64 edit objects")); }
    let counts = k.get("objects_selection_count").and_then(Value::as_array);
    let selection = k.get("selection").and_then(Value::as_array);
    let mut cursor = 0usize;
    let mut prepared = Vec::with_capacity(work.len());
    for (i,m) in work.iter().enumerate() {
        let rows = if let (Some(counts), Some(rows)) = (counts, selection) {
            let n = counts.get(i).map_or(Some(0), Value::as_u64).and_then(|i| usize::try_from(i).ok()).ok_or_else(|| ShimError::value("invalid stitch selection count"))?;
            let end = cursor.checked_add(n).filter(|&end| end <= rows.len()).ok_or_else(|| ShimError::value("invalid stitch selection length"))?;
            let slice = &rows[cursor..end];
            cursor = end;
            slice
        } else { &[] };
        let prep = Prepared::prepare(e,m,&o,rows)?;
        if prep.layout.islands != 0 { prepared.push((i,prep)); }
    }
    if let Some(rows) = selection.filter(|_| counts.is_some()) && rows.len() != cursor { return Err(ShimError::value("invalid stitch selection length")); }
    if prepared.is_empty() { return Ok("CANCELLED"); }
    let object = operator_int(k,"active_object_index",0)?.max(0) as usize % prepared.len();
    let island = operator_int(k,"static_island",0)?.max(0) as usize;
    let hit = (0..prepared.len()).map(|n| (object+n)%prepared.len()).find_map(|i| {
        let p = &prepared[i].1;
        let start = if i == object { island } else { 0 } % p.layout.islands;
        (0..p.layout.islands).map(|n| (start+n)%p.layout.islands).find(|&j| p.active[j]).map(|j| (i,j))
    });
    if let Some((i,base)) = hit {
        let (i,prep) = prepared.swap_remove(i);
        let aspect = super::view::aspect(e,t);
        weld(e,work.swap_remove(i),prep,&o,base,aspect,s)?;
    }
    Ok("FINISHED")
}
