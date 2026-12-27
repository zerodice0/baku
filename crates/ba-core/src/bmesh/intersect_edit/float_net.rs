use super::*;

fn other([a,b]: Edge, v: usize) -> usize { if v == a { b } else { a } }

pub(super) fn basis(n: Vec3) -> [Vec3;2] {
    let f = n.x*n.x+n.y*n.y;
    if f > f32::EPSILON {
        let d = 1.0/f.sqrt();
        let u = Vec3::new(n.y*d,-n.x*d,0.0);
        [u, Vec3::new(-n.z*u.y,n.z*u.x,n.x*u.y-n.y*u.x)]
    } else { [if n.z < 0.0 { -Vec3::X } else { Vec3::X }, Vec3::Y] }
}

pub(super) fn project([a,b]: [Vec3;2], p: Vec3) -> Vec2 { Vec2::new(dot(a,p),dot(b,p)) }

fn unit_2d(v: Vec2) -> Vec2 {
    let d = v.length_squared();
    if d > 1e-35 { v * (1.0/d.sqrt()) } else { Vec2::ZERO }
}

#[derive(Clone, Copy)]
struct Radial { count: u8, from: usize, source: bool }

struct Net<'a> {
    mesh: &'a Mesh,
    cuts: &'a mut Cuts,
    normal: Vec3,
    basis: [Vec3;2],
    radial: FxHashMap<usize,Radial>,
}

impl Net<'_> {
    fn disk(&self, v: usize) -> impl DoubleEndedIterator<Item=usize> + '_ {
        self.cuts.disk(v).filter(|e| self.radial.contains_key(e))
    }

    fn pair(&self, v: usize) -> Option<[usize;2]> {
        let mut boundary = self.disk(v).rev().filter(|e| self.radial[e].count == 1);
        let b = boundary.next()?;
        let mut wire = self.disk(v).rev().filter(|e| self.radial[e].count == 0).peekable();
        let mut candidates: &mut dyn Iterator<Item=usize> = if wire.peek().is_some() { &mut wire } else { &mut boundary };
        let mut w = candidates.next()?;
        let co = |e| self.mesh.positions[other(self.mesh.edges[e],v)] - self.mesh.positions[v];
        let ray = unit_2d(project(self.basis,co(b)));
        let mut best = ray.dot(unit_2d(project(self.basis,co(w))));
        for e in &mut candidates {
            let score = ray.dot(unit_2d(project(self.basis,co(e))));
            if score > best { w = e; best = score; }
        }
        let r = self.radial[&b];
        if r.source != (r.from != v) { Some([w,b]) } else { Some([b,w]) }
    }

    fn can_seed(&self, v: usize) -> bool {
        let mut boundary = false;
        let mut wire = false;
        for e in self.disk(v) {
            match self.radial[&e].count {
                0 => wire = true,
                1 if boundary => return true,
                1 => boundary = true,
                _ => (),
            }
        }
        boundary && wire
    }

    fn path(&mut self, seed: usize, pair: [usize;2]) -> Option<Vec<usize>> {
        let [a,b] = pair.map(|e| other(self.mesh.edges[e],seed));
        let mut next = vec![a];
        let mut backlog = Vec::new();
        // The walk uses each vertex's disk anchor as its predecessor. Blender
        // retains the updated anchors when it starts the next face.
        self.cuts.disk_anchor.insert(a,pair[0]);
        let mut seen = FxHashSet::default();
        let mut order = Vec::new();
        while let Some(mut v) = next.pop() {
            loop {
                if v == b {
                    let mut path = vec![seed];
                    let mut reverse_seen = FxHashSet::default();
                    while v != seed && reverse_seen.insert(v) {
                        path.push(v);
                        v = other(self.mesh.edges[*self.cuts.disk_anchor.get(&v)?],v);
                    }
                    return (v == seed && path.len() >= 3).then_some(path);
                }
                let from = self.cuts.disk_anchor[&v];
                let disk = self.cuts.disks.get(&v)?;
                let start = disk.iter().position(|&e| e == from)?;
                order.clear();
                for &e in disk[start+1..].iter().chain(&disk[..start]) {
                    if self.radial.get(&e).is_none_or(|r| r.count >= 2) { continue; }
                    let w = other(self.mesh.edges[e],v);
                    if !seen.contains(&w) {
                        self.cuts.disk_anchor.insert(w,e);
                        order.push(w);
                    }
                }
                match order.len() {
                    0 => {
                        if !backlog.is_empty() { std::mem::swap(&mut next,&mut backlog); }
                        break;
                    }
                    1 => { v = order[0]; }
                    _ => {
                        let coords = &self.mesh.positions;
                        let axis = self.normal;
                        let incoming = coords[other(self.mesh.edges[from],v)]-coords[v];
                        let plane_x = incoming-axis*dot(incoming,axis);
                        let x = norm(plane_x);
                        let angle = |w: usize| {
                            let outgoing = coords[w]-coords[v];
                            let plane_y = outgoing-axis*dot(outgoing,axis);
                            let y = norm(plane_y);
                            let length = |v| dot(v,v).sqrt();
                            let asin = |v| (0.5f32*length(v)).min(1.0).asin();
                            let angle = if dot(x,y) >= 0.0 { 2.0*asin(x-y) }
                                else { std::f32::consts::PI-2.0*asin(x+y) };
                            if dot(plane_y.cross(plane_x),axis) < 0.0 { std::f32::consts::TAU-angle }
                            else { angle }
                        };
                        order.sort_by(|&a,&b| angle(b).total_cmp(&angle(a)));
                        seen.insert(v);
                        backlog.extend(order.iter().rev().copied());
                        std::mem::swap(&mut next,&mut backlog);
                        break;
                    }
                }
            }
        }
        None
    }
}

pub(super) fn split(mesh: &mut Mesh, cuts: &mut Cuts, f: usize, edges: &[usize], normal: Vec3, partial: bool,
    exists: impl Fn(&Mesh,&[usize]) -> bool) -> usize
{
    if edges.is_empty() { return 0; }
    let bridges = connect_islands(mesh,cuts,f,edges,normal,partial);
    let face = &mesh.faces[f];
    let mut radial = FxHashMap::default();
    for &e in edges.iter().chain(&bridges) { radial.insert(e,Radial { count:0,from:0,source:false }); }
    for (a,b) in face.pairs() {
        if let Some(e) = cuts.edge([a.vertex,b.vertex]) {
            radial.insert(e,Radial { count:1,from:a.vertex,source:true });
        }
    }
    let mut net = Net { mesh,cuts,normal,basis:basis(normal),radial };
    let root = face.corners[0].vertex;
    let mut stack = vec![root];
    let mut queued = FxHashSet::default();
    queued.insert(root);
    let mut paths: Vec<Vec<usize>> = Vec::new();
    while let Some(v) = stack.pop() {
        queued.remove(&v);
        let Some(pair) = net.pair(v) else { continue; };
        let Some(path) = net.path(v,pair) else { continue; };
        if exists(net.mesh,&path) || paths.iter().any(|p| same_ring(&path,p.len(),|i| p[i])) { continue; }
        for (&a,&b) in path.iter().zip(path.iter().cycle().skip(1)) {
            let e = net.cuts.edge([a,b]).unwrap();
            let row = net.radial.get_mut(&e).unwrap();
            if row.count == 0 { row.from = a; }
            row.count += 1;
        }
        for &v in &path {
            if net.can_seed(v) && queued.insert(v) { stack.push(v); }
        }
        paths.push(path);
    }
    write_paths(mesh,f,paths,normal)
}

fn connect_islands(mesh: &mut Mesh, cuts: &mut Cuts, f: usize, edges: &[usize], normal: Vec3, partial: bool) -> Vec<usize> {
    let face = &mesh.faces[f];
    let root = mesh.positions[face.corners[0].vertex];
    let axis = basis(normal);
    let boundary: Vec<_> = face.pairs().filter_map(|(a,b)| cuts.edge([a.vertex,b.vertex])).collect();
    let mut ids = Vec::with_capacity(edges.len()+boundary.len());
    let mut indices = FxHashMap::default();
    let mut add = |ids: &mut Vec<_>,e| if let std::collections::hash_map::Entry::Vacant(entry) = indices.entry(e) {
        entry.insert(ids.len());
        ids.push(e);
    };
    for &e in edges {
        if !boundary.contains(&e) { add(&mut ids,e); }
    }
    let n_net = ids.len();
    for e in boundary { add(&mut ids,e); }
    let mut all: Vec<_> = ids.iter().map(|&e| mesh.edges[e]).collect();
    let mut disks: FxHashMap<usize,Vec<usize>> = FxHashMap::default();
    for &v in all.iter().flatten() {
        disks.entry(v).or_insert_with(|| {
            cuts.disk(v).filter_map(|e| indices.get(&e).copied()).collect()
        });
    }
    let first_virtual = mesh.positions.len();
    let mut virtuals = Vec::new();
    if partial {
        let fallback = |v, net: &[Edge]| cuts.disk(v).find_map(|e| {
            if let Some(&i) = indices.get(&e) {
                net[i].contains(&v).then(|| other(net[i],v))
            } else {
                Some(other(mesh.edges[e],v))
            }
        });
        split_delimiters(&mut all,&mut disks,n_net,first_virtual,&mut virtuals,fallback);
    }
    let physical = |v| if v < first_virtual { v } else { virtuals[v-first_virtual] };
    let co = |v| mesh.positions[physical(v)];
    let mut unvisited = vec![true;all.len()];
    let mut remaining = all.len();
    let mut group = Vec::new();
    let mut stack = Vec::new();
    let mut visited = FxHashSet::default();
    let mut row = Vec::new();
    for e in (0..all.len()).rev() {
        if !unvisited[e] { continue; }
        let v = all[e][0];
        stack.push(v);
        visited.insert(v);
        row.clear();
        while let Some(v) = stack.pop() {
            for &e in &disks[&v] {
                if std::mem::replace(&mut unvisited[e],false) {
                    remaining -= 1;
                    row.push(e);
                    let w = other(all[e],v);
                    if visited.insert(w) { stack.push(w); }
                }
            }
        }
        if remaining == 0 && group.is_empty() && virtuals.is_empty() { return Vec::new(); }
        let xy = |v| project(axis,co(v));
        let mut extremes = all[row[row.len()-1]];
        for &e in row.iter().rev() {
            for v in all[e] {
                if cmp(xy(v),xy(extremes[0])).is_lt() { extremes[0] = v; }
                if cmp(xy(v),xy(extremes[1])).is_gt() { extremes[1] = v; }
            }
        }
        group.push((extremes,std::mem::take(&mut row)));
    }
    let xy = |v| project(axis,co(v));
    group.sort_by(|(a,_),(b,_)| cmp(xy(a[0]),xy(b[0])).then_with(|| cmp(xy(a[1]),xy(b[1]))));
    let mut relative = FxHashMap::default();
    let mut group_id = FxHashMap::default();
    for (i,(_,row)) in group.iter().enumerate() {
        for &e in row {
            for v in all[e] {
                relative.entry(v).or_insert_with(|| project(axis,co(v)-root));
                group_id.insert(v,i);
            }
        }
    }
    let hulls: Vec<_> = if group.len() > 1 { all.iter().map(|&[a,b]| {
        let [a,b] = [relative[&a].extend(0.0),relative[&b].extend(0.0)];
        Hull::triangle([a,b,b],1e-4)
    }).collect() } else { Vec::new() };
    let tree = Tree::new((0..hulls.len() as u32).collect(),&hulls);
    let mut forward_link = vec![false;group.len()];
    let mut bridges = Vec::with_capacity(2*group.len().saturating_sub(1));
    let mut candidates = Vec::new();
    let mut tried = FxHashSet::default();
    for (g,&(ends,_)) in group.iter().enumerate().skip(1) {
        for forward in [false,true] {
            if !forward && forward_link[g] { continue; }
            let v = ends[usize::from(forward)];
            let origin = relative[&v];
            let dir = if forward { Vec2::X } else { -Vec2::X };
            let ray_hit = |[a,b]: [usize;2], d: Vec2, limit: f32, endpoint: Option<usize>, original: bool| {
                if a == v || b == v || endpoint.is_some_and(|v| a == v || b == v) { return None; }
                let [a,b] = [relative[&a],relative[&b]];
                let t = if endpoint.is_some() { segment_parameter(origin,d,a,b)? }
                    else { ray_parameter(origin,d,a,b)? };
                (t < limit && (!original || t > 0.0)).then_some(t)
            };
            let hit = |dir: Vec2, end: Option<usize>| {
                let best = |seq: &[[usize;2]],limit| seq.iter().copied().filter_map(|[a,b]| {
                    ray_hit([a,b],dir,limit,end,false).map(|d| (d,[a,b]))
                }).min_by(|a,b| a.0.total_cmp(&b.0));
                let limit = if end.is_some() { 1.0 } else { f32::INFINITY };
                let found = tree.nearest_2d(origin,dir,&hulls,limit,|i| {
                    let edge = all[i];
                    if group_id[&edge[0]] == g { return None; }
                    ray_hit(edge,dir,limit,end,true)
                }).map(|(t,i)| (t,all[i]));
                if end.is_some() { found.or_else(||best(&bridges,1.0)) }
                else { found.and_then(|h| best(&bridges,h.0).or(Some(h))) }
            };
            let Some((_,mut segment)) = hit(dir,None) else { continue; };
            candidates.clear();
            tried.clear();
            let mut fallback = None;
            let end = loop {
                let [a,b] = segment;
                if origin.distance_squared(relative[&a]) <= origin.distance_squared(relative[&b]) {
                    segment.swap(0,1);
                }
                candidates.extend(segment.into_iter().filter(|v| (relative[v]-origin).dot(dir)>0.0 && tried.insert(*v)));
                let Some(w) = candidates.pop() else { break fallback; };
                match hit(relative[&w]-origin,Some(w)) {
                    Some((_,blocker)) => { fallback = Some(w); segment = blocker; }
                    None => break Some(w),
                }
            };
            if let Some(w) = end {
                if forward { forward_link[group_id[&w]] = true; }
                if physical(v) != physical(w) { bridges.push([v,w]); }
            }
        }
    }
    let mut result = Vec::with_capacity(bridges.len());
    let mut moved = vec![Vec::new();virtuals.len()];
    for (i,row) in moved.iter_mut().enumerate() {
        row.extend(disks[&(first_virtual+i)].iter().copied().map(|e| ids[e]));
    }
    for ends in bridges {
        let e = ends.map(physical);
        if let Some(id) = cuts.edge(e) {
            if virtuals.is_empty() && !edges.contains(&id) && !result.contains(&id) { result.push(id); }
        } else {
            let edge = cuts.create_edge(mesh,e);
            result.push(edge);
            for v in ends {
                if v >= first_virtual { moved[v-first_virtual].push(edge); }
            }
        }
    }
    for (i,row) in moved.into_iter().enumerate().rev() {
        cuts.reattach_disk_edges(virtuals[i],&row);
    }
    result
}

fn ray_parameter(origin: Vec2, d: Vec2, a: Vec2, b: Vec2) -> Option<f32> {
    let (a,b) = (a-origin,b-origin);
    let edge = b-a;
    let det = d.perp_dot(edge);
    if det == 0.0 { return None; }
    let p = (d*a.perp_dot(b))/det;
    let t = p.dot(d)/d.length_squared();
    let u = edge.dot(b-p)/edge.length_squared();
    (t >= 0.0 && (0.0..=1.0).contains(&u)).then_some(t)
}

fn segment_parameter(origin: Vec2, d: Vec2, a: Vec2, b: Vec2) -> Option<f32> {
    let edge = b-a;
    let s = b-origin;
    let det = d.perp_dot(edge);
    let range = -1e-4..=1.0+1e-4;
    let length = d.length_squared();
    if det == 0.0 {
        if d.perp_dot(s) != 0.0 || edge.perp_dot(s) != 0.0 { return None; }
        let [a,b] = [(a-origin).dot(d)/length,s.dot(d)/length];
        let start = a.min(b).max(0.0);
        return (start == a.max(b).min(1.0)).then_some(start);
    }
    let (t,u) = (s.perp_dot(edge)/det,d.perp_dot(s)/det);
    if !range.contains(&t) || !range.contains(&u) { return None; }
    let p = origin+d*t;
    let u = (p-a).dot(edge)/edge.length_squared();
    range.contains(&u).then(|| (p-origin).dot(d)/length)
}

fn cmp(a: Vec2,b: Vec2) -> std::cmp::Ordering {
    a.x.partial_cmp(&b.x).unwrap_or(std::cmp::Ordering::Equal)
        .then_with(|| a.y.partial_cmp(&b.y).unwrap_or(std::cmp::Ordering::Equal))
}

// Separate an island attached to the boundary by only one vertex for the
// visibility search, then map its duplicate endpoint back before splitting.
fn split_delimiters(edges: &mut [Edge], disks: &mut FxHashMap<usize,Vec<usize>>,
    n_net: usize, first_virtual: usize, virtuals: &mut Vec<usize>, fallback: impl Fn(usize,&[Edge]) -> Option<usize>)
{
    let mut visit = FxHashSet::default();
    let mut stack = Vec::new();
    let mut moving = Vec::new();
    for i in 0..n_net {
        for end in 0..2 {
            let v = edges[i][end];
            loop {
                let disk = &disks[&v];
                if disk.len() <= 2 { break; }
                let start = disk.iter().rfind(|&&e| e >= n_net).map(|&e| other(edges[e],v))
                    .or_else(|| (v < first_virtual).then(|| fallback(v,edges)).flatten())
                    .unwrap_or_else(|| other(edges[disk[0]],v));
                visit.clear();
                visit.extend([v,start]);
                stack.push(start);
                while let Some(v) = stack.pop() {
                    for &e in disks.get(&v).into_iter().flatten() {
                        let w = other(edges[e],v);
                        if visit.insert(w) { stack.push(w); }
                    }
                }
                moving.clear();
                // BMesh collects the flagged edges in a prepended list, then
                // appends them to the temporary vertex in that list's order.
                moving.extend(disk.iter().rev().copied().filter(|&e| e < n_net && !visit.contains(&other(edges[e],v))));
                if moving.is_empty() { break; }
                let new = first_virtual+virtuals.len();
                virtuals.push(if v < first_virtual { v } else { virtuals[v-first_virtual] });
                disks.get_mut(&v).unwrap().retain(|e| !moving.contains(e));
                disks.insert(new,moving.clone());
                for &e in &moving {
                    let side = usize::from(edges[e][1] == v);
                    edges[e][side] = new;
                }
            }
        }
    }
}

fn write_paths(mesh: &mut Mesh, f: usize, paths: Vec<Vec<usize>>, normal: Vec3) -> usize {
    if paths.is_empty() { return 0; }
    let added = paths.len()-1;
    let face = &mesh.faces[f];
    let data = mesh.attrs.capture_face(f);
    let rows = mesh.attrs.capture_face_corners(f,face.corners.len());
    let axis = basis(normal);
    let xy = |v| project(axis,mesh.positions[v]).to_array();
    let orig: Vec<_> = face.corners.iter().map(|c| xy(c.vertex)).collect();
    let mut interior = FxHashMap::<usize,(Corner,Vec<attrs::AttrElem>)>::default();
    let mut children = Vec::with_capacity(paths.len());
    for path in paths {
        let mut corners = Vec::with_capacity(path.len());
        let mut layers = Vec::with_capacity(path.len());
        for v in path {
            if let Some(i) = face.corners.iter().position(|c| c.vertex == v) {
                corners.push(face.corners[i]);
                layers.push(rows[i].clone());
            } else {
                let (c,layer) = interior.entry(v).or_insert_with(|| {
                    let weights = crate::blend_bridge::interp_weights_poly(&orig,xy(v));
                    let uv = face.corners.iter().zip(&weights).map(|(c,&w)| c.uv*w).sum();
                    let weights: Vec<_> = rows.iter().zip(weights).map(|(row,w)| (row.as_slice(),w)).collect();
                    (Corner { vertex:v,uv },mesh.attrs.bary_corner(&weights))
                });
                corners.push(*c);
                layers.push(layer.clone());
            }
        }
        children.push((face.child(corners),layers));
    }
    let mut children = children.into_iter();
    let (source,layers) = children.next().unwrap();
    mesh.faces[f] = source;
    for (i,attr) in mesh.attrs.corner_attrs.iter_mut().enumerate() {
        attr.values[f] = layers.iter().map(|row| row[i]).collect();
    }
    for (face, layers) in children {
        mesh.faces.push(face);
        mesh.attrs.push_face(&data,&layers);
    }
    added
}
