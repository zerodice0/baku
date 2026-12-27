use super::*;
use super::uv_selection::{Domain, Settings, Uv, distance_to_segment, load, nearest, scale};
use ba_core::bmesh::uv::editor_topology::NONE;
use glam::Vec2;
use std::collections::VecDeque;

struct Options { step: bool, topology: bool, fill: bool, nth: i64, skip: i64, offset: i64 }
impl Options {
    fn read(k: &Kw) -> Rna<Self> {
        let nth = i64::from(operator_int(k, "nth", 1)?.max(1));
        let skip = i64::from(operator_int(k, "skip", 0)?.max(0));
        Ok(Self { step: operator_bool(k, "use_face_step", false)?, topology: operator_bool(k, "use_topology_distance", false)?, fill: operator_bool(k, "use_fill", false)?, nth, skip, offset: i64::from(operator_int(k, "offset", 0)?).rem_euclid(nth + skip) })
    }
    fn include(&self, i: usize) -> bool { self.skip == 0 || (self.offset + i as i64 - 1) % (self.skip + self.nth) >= self.skip }
}

fn group(m: &Uv, d: Domain, i: usize) -> usize {
    match d { Domain::Vertex => m.topology.vertex[i], Domain::Edge => m.topology.edge[i], Domain::Face => i }
}
fn representative(m: &Uv, d: Domain, i: usize) -> usize {
    match d { Domain::Vertex => m.topology.vertex_rep[i], Domain::Edge => m.topology.edge_rep[i], Domain::Face => i }
}
fn count(m: &Uv, d: Domain) -> usize {
    match d { Domain::Vertex => m.topology.vertex_rep.len(), Domain::Edge => m.topology.edge_rep.len(), Domain::Face => m.face.len() }
}
fn cut_cost(a: Vec2, b: Vec2, c: Vec2, first: bool, last: bool) -> f32 {
    let u = b - a;
    let v = c - b;
    let l = if first { 0. } else { u.length() } + if last { 0. } else { v.length() };
    l * (1. + 0.5 * (2. - u.normalize_or_zero().dot(v.normalize_or_zero()).abs().sqrt()))
}
fn face_center(m: &Uv, i: usize, aspect: Vec2) -> Vec2 {
    let mut total = 0.;
    let mut center = Vec2::ZERO;
    for i in m.loops(i) {
        let a = m.uv[i] * aspect;
        let b = m.uv[m.topology.next[i]] * aspect;
        let w = a.distance(b);
        center += (a + b) * w;
        total += 2. * w;
    }
    if total == 0. { Vec2::ZERO } else { center / total }
}
fn crossing(a: Vec2, b: Vec2, u: Vec2, v: Vec2) -> Vec2 {
    let e = v - u;
    let d = b - a;
    let div = e.perp_dot(d);
    if div == 0. { u } else { u + e * ((a - u).perp_dot(d) / div).clamp(0., 1.) }
}

#[derive(Clone, Copy)]
struct Link { cost: f32, index: usize }
#[derive(Default)]
struct PathHeap(Vec<Link>);

impl PathHeap {
    // Blender's heap does not swap equal values; an inserted node and a
    // replacement root therefore take different positions among equal costs.
    fn push(&mut self,node:Link) {
        let mut i=self.0.len();
        self.0.push(node);
        while i>0 {
            let parent=(i-1)/2;
            if self.0[parent].cost<=node.cost { break; }
            self.0[i]=self.0[parent];
            i=parent;
        }
        self.0[i]=node;
    }

    fn pop(&mut self) -> Option<Link> {
        let first=*self.0.first()?;
        let last=self.0.pop()?;
        if !self.0.is_empty() {
            let mut i=0;
            loop {
                let left=i*2+1;
                let Some(child)=self.0.get(left) else { break; };
                let right=left+1;
                let min=if self.0.get(right).is_some_and(|r|r.cost<child.cost) {right} else {left};
                if last.cost<=self.0[min].cost { break; }
                self.0[i]=self.0[min];
                i=min;
            }
            self.0[i]=last;
        }
        Some(first)
    }
}

fn shortest_vertex(m: &Uv, [source, target]: [usize; 2], aspect: Vec2, o: &Options) -> Vec<usize> {
    let top = &m.topology;
    let target = top.vertex[target];
    let mut visited = vec![false; top.vertex_rep.len()];
    let mut dist = vec![f32::INFINITY; m.uv.len()];
    let mut pred = vec![NONE; dist.len()];
    let mut radial_start = vec![NONE; m.mesh.edges.len()];
    for (l, &e) in m.mesh.corner_edges.iter().enumerate() {
        radial_start[e as usize] = l;
    }
    let mut neighboring = Vec::new();
    let mut heap = PathHeap::default();
    dist[source] = 0.;
    heap.push(Link { cost: 0., index: source });
    while let Some(Link { cost, index: a }) = heap.pop() {
        if top.vertex[a] == target {
            let mut path = Vec::new();
            let mut i = a;
            while i != NONE { path.push(i); i = pred[i]; }
            path.reverse();
            return path;
        }
        if std::mem::replace(&mut visited[top.vertex[a]], true) { continue; }
        neighboring.clear();
        neighboring.extend(top.equivalent_vertex(a));
        // BMesh's vertex iterator traverses edge insertion order; each radial
        // cycle starts at the last inserted loop and then wraps to the first.
        neighboring.sort_unstable_by_key(|&l| {
            let edge = m.mesh.corner_edges[l] as usize;
            (edge, l != radial_start[edge], l)
        });
        let point = m.uv[a] * aspect;
        for &l in &neighboring {
            let mut b = top.next[l];
            loop {
                if !visited[top.vertex[b]] {
                    let next = cost + if o.topology { 1. } else { point.distance(m.uv[b] * aspect) };
                    if next < dist[b] {
                        dist[b] = next;
                        pred[b] = a;
                        heap.push(Link { cost: next, index: b });
                    }
                }
                b = if o.step { top.next[b] } else if b != top.prev[l] { top.prev[l] } else { l };
                if b == l { break; }
            }
        }
    }
    Vec::new()
}

fn shortest(m: &Uv, d: Domain, ends: [usize; 2], aspect: Vec2, o: &Options) -> Vec<usize> {
    if d == Domain::Vertex {
        return shortest_vertex(m, ends, aspect, o);
    }
    let top = &m.topology;
    let [source, target] = ends.map(|i| group(m, d, i));
    let mut dist = vec![f32::INFINITY; count(m,d)];
    let mut pred = vec![NONE; dist.len()];
    let mut at = vec![NONE; dist.len()];
    let mut heap = PathHeap::default();
    let centers = if o.topology || (d == Domain::Edge && !o.step) { Vec::new() }
        else { (0..m.face.len()).map(|f| if m.visible[f] { face_center(m, f, aspect) } else { Vec2::ZERO }).collect() };
    let uv = |i| m.uv[i] * aspect;
    dist[source] = 0.;
    at[source] = ends[0];
    heap.push(Link { cost: 0., index: source });
    while let Some(Link { cost, index }) = heap.pop() {
        if cost > dist[index] { continue; }
        if index == target {
            let mut path = Vec::new();
            let mut i = index;
            while i != NONE { path.push(at[i]); i = pred[i]; }
            path.reverse();
            return path;
        }
        let a = at[index];
        let previous = pred[index];
        let old_link = if previous == NONE { NONE } else { at[previous] };
        let mut offer = |b, step| {
            let dest = group(m,d,b);
            let next = cost + if o.topology { 1. } else { step };
            if next < dist[dest] {
                dist[dest] = next;
                pred[dest] = index;
                at[dest] = b;
                heap.push(Link { cost: next, index: dest });
            }
        };
        match d {
            Domain::Vertex => unreachable!(),
            Domain::Edge if o.step => for i in top.equivalent_edge(a) {
                for j in m.loops(top.face[i]) {
                    if j != i { offer(j, if o.topology { 0. } else { cut_cost(uv(a), uv(j), centers[top.face[i]], false, false) }); }
                }
            },
            Domain::Edge => for pivot in [a, top.next[a]] {
                let pivot_id = top.vertex[pivot];
                if old_link != NONE && (top.vertex[old_link] == pivot_id || top.vertex[top.next[old_link]] == pivot_id) { continue; }
                let outer = if pivot == a { top.next[a] } else { a };
                for l in top.equivalent_vertex(pivot) {
                    for (edge, end) in [(l, top.next[l]), (top.prev[l], top.prev[l])] {
                        offer(edge, if o.topology { 0. } else { cut_cost(uv(outer), uv(pivot), uv(end), false, false) });
                    }
                }
            },
            Domain::Face => for l in m.loops(a) {
                for j in top.equivalent_edge(l) {
                    let b = top.face[j];
                    if a == b { continue; }
                    offer(b, if o.topology { 0. } else { cut_cost(centers[a], crossing(centers[a],centers[b],uv(j),uv(top.next[j])), centers[b], a == source, b == target) });
                }
                if o.step {
                    for j in top.equivalent_vertex(l) {
                        let b = top.face[j];
                        if a == b || [j, top.prev[j]].iter().any(|&j| [l, top.prev[l]].iter().any(|&l| m.mesh.corner_edges[l] == m.mesh.corner_edges[j])) { continue; }
                        offer(b, if o.topology { 0. } else { cut_cost(centers[a], uv(l), centers[b], a == source, b == target) });
                    }
                }
            },
        }
    }
    Vec::new()
}

fn endpoint(m: &Uv, d: Domain, i: usize) -> impl Iterator<Item=usize> + '_ {
    let top = &m.topology;
    let a = match d { Domain::Vertex | Domain::Edge => i..i+1, Domain::Face => m.loops(i) };
    let b = (d == Domain::Edge).then(|| top.next[i]);
    a.chain(b).map(|i| top.vertex[i])
}
fn flood(m: &Uv, seeds: &[usize], goals: &[usize]) -> Option<(Vec<usize>, usize)> {
    let top = &m.topology;
    let mut depths = vec![NONE; top.vertex_rep.len()];
    let mut queue = VecDeque::new();
    for &i in seeds { if depths[i] == NONE { depths[i] = 0; queue.push_back(i); } }
    while let Some(i) = queue.pop_front() {
        let depth = depths[i] + 1;
        for l in top.equivalent_vertex(top.vertex_rep[i]) {
            for j in [top.next[l],top.prev[l]] {
                let k = top.vertex[j];
                if depths[k] == NONE { depths[k] = depth; queue.push_back(k); }
            }
        }
        if queue.front().is_none_or(|&i| depths[i] == depth) && goals.iter().all(|&i| depths[i] != NONE) { return Some((depths, depth)); }
    }
    None
}
fn region(m: &Uv, d: Domain, ends: [usize; 2]) -> Vec<usize> {
    let [a, b] = ends.map(|i| endpoint(m,d,i).collect::<Vec<_>>());
    let Some((da, _)) = flood(m, &a, &b) else { return Vec::new(); };
    let Some((db, max)) = flood(m, &b, &a) else { return Vec::new(); };
    let top = &m.topology;
    let vertex = |i: usize| { let g = top.vertex[i]; da[g] != NONE && db[g] != NONE && da[g] + db[g] <= max };
    (0..count(m,d)).map(|i| representative(m,d,i)).filter(|&i| match d {
        Domain::Vertex => vertex(i),
        Domain::Edge => vertex(i) && vertex(top.next[i]),
        Domain::Face => m.visible[i] && m.loops(i).filter(|&j| !vertex(j)).count() <= usize::from(m.loops(i).len() > 3),
    }).collect()
}

fn path(e: &mut NativeEngine, m: &mut Uv, s: Settings, ends: [usize; 2], aspect: Vec2, o: &Options, track: bool) -> Rna<()> {
    let d = s.domain;
    let mut ids = if ends[0] == ends[1] { Vec::new() } else if o.fill { region(m, d, ends) } else { shortest(m, d, ends, aspect, o) };
    let ordered = !ids.is_empty() && !o.fill;
    if ids.is_empty() { ids.push(ends[1]); }
    let selected = |i| match d {
        Domain::Vertex => m.topology.equivalent_vertex(i).all(|j| m.v[j]),
        Domain::Edge => m.topology.equivalent_edge(i).all(|j| m.edge[j]),
        Domain::Face => m.face[i],
    };
    let on = !ids.iter().copied().all(selected);
    let mut active = ends[1];
    if ordered {
        let mut n = 0;
        ids.retain(|&i| { let include = o.include(n); n += 1; if include { active = i; } include });
    }
    if d != Domain::Face {
        let mut loops = Vec::new();
        for i in ids {
            if d == Domain::Edge { loops.extend(m.topology.equivalent_edge(i)); }
            else { loops.extend(m.topology.equivalent_vertex(i)); }
        }
        ids = loops;
    }
    if !ids.is_empty() {
        if s.path_uses_raw_uv(s.cached(e, m.handle, &m.layer, &m.state).is_some()) {
            // The path operator does not initialize synchronization like
            // gestures do. The path changes the raw UV flags, not mesh selection.
            m.store_unflushed_path(e, d, &ids, on)?;
        } else {
            m.apply(d, &ids, on, s);
        }
    }
    if track { m.active = Some((d, active)); }
    Ok(())
}

pub(super) fn select<const PICK: bool>(e: &mut NativeEngine, k: &Kw, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let s = Settings::read(e,t)?;
    let o = Options::read(k)?;
    let aspect = super::view::aspect(e,t);
    let mut work = load(e,t,s)?;
    let mut found = false;
    if PICK {
        let explicit = !t.invoked()||k.contains_key("index");
        let mut mouse=None;
        let hit = if explicit {
            let obj = operator_int(k, "object_index", -1)?;
            let dest = operator_int(k, "index", -1)?;
            (obj >= 0 && dest >= 0).then_some((obj as usize, dest as usize))
        } else if let Some([x,y]) = event_position(t)? {
            let Ok((a,b))=axes(e,t) else {return Ok("CANCELLED");};
            let p=Vec2::new(a.view(x),b.view(y));
            mouse=Some(p);
            nearest(&work,p,scale(e,t),s.domain,f32::INFINITY,false,0.)
        } else { None };
        if let Some((obj,dst)) = hit && let Some(m) = work.get_mut(obj) {
            let valid = |i| if s.domain == Domain::Face { m.visible.get(i).copied().unwrap_or(false) }
                else { m.topology.face.get(i).is_some_and(|&f| m.visible[f]) };
            let src = if s.domain == Domain::Face { m.state.active_face } else {
                let edge=s.domain==Domain::Edge;
                let active=e.uv_editor_active_loop(m.handle,edge);
                if let Some(p)=mouse {
                    if s.sync&&s.cached(e,m.handle,&m.layer,&m.state).is_none() {
                        let domain=usize::from(edge);
                        m.state.history.last().filter(|h|h[0]==domain).and_then(|h|{
                            let column=if edge {&m.mesh.corner_edges}else{&m.mesh.corner_verts};
                            let d=|i:usize|if edge {distance_to_segment(p,m.uv[i],m.uv[m.topology.next[i]])}
                                else{p.distance_squared(m.uv[i])};
                            column.iter().enumerate().filter(|&(i,&v)| v as usize==h[1]&&valid(i))
                                .map(|(i,_)|i).min_by(|&a,&b|d(a).total_cmp(&d(b)))
                        })
                    }else{
                        active.filter(|&i|valid(i)&&(m.v[i]||(edge&&m.v[m.topology.next[i]])))
                    }
                }else{active}
            };
            if let Some(src) = src.filter(|&i| valid(i)) && valid(dst) {
                path(e,m,s,[src,dst],aspect,&o,true)?;
                found = true;
            }
        }
    } else {
        for mut m in work {
            let d = s.domain;
            let ends = {
                let mut seen = vec![false; count(&m,d)];
                let mut ids = m.faces().flat_map(|f| if d == Domain::Face { f..f+1 } else { m.loops(f) })
                    .filter(|&i| m.selected(d,i) && !std::mem::replace(&mut seen[group(&m,d,i)], true));
                match (ids.next(),ids.next(),ids.next()) { (Some(a),Some(b),None) => Some([a,b]), _ => None }
            };
            if let Some(ends) = ends {
                found = true;
                path(e, &mut m, s, ends, aspect, &o, false)?;
                m.store(e, s)?;
            }
        }
        if !found { reports.push("Path selection requires two matching elements to be selected".to_owned()); }
        return Ok(if found { "FINISHED" } else { "CANCELLED" });
    }
    if found { for m in work { m.store(e,s)?; } }
    Ok(if found { "FINISHED" } else { "CANCELLED" })
}
