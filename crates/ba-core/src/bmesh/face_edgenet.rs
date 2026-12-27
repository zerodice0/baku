use super::*;
use std::collections::VecDeque;

fn signed_area(polygon: impl Iterator<Item = Vec2> + Clone) -> f32 {
    polygon.clone().zip(polygon.clone().cycle().skip(1)).map(|(a, b)| a.perp_dot(b)).sum()
}

fn in_polygon(point: Vec2, polygon: &[Vec2]) -> bool {
    let mut inside = false;
    for (&a, &b) in polygon.iter().zip(polygon.iter().cycle().skip(1)) {
        if (a.y > point.y) != (b.y > point.y)
            && point.x < a.x + (b.x - a.x) * (point.y - a.y) / (b.y - a.y)
        { inside = !inside; }
    }
    inside
}

fn area_projection(n: Vec3) -> impl Fn(Vec3) -> Vec2 {
    let n = n.abs();
    let axis = if n.x >= n.y && n.x >= n.z { 0 } else if n.y >= n.z { 1 } else { 2 };
    move |p| Vec2::new(p[(axis + 1) % 3], p[(axis + 2) % 3])
}

impl Mesh {
    /// Use attached wire edges as boundaries of new faces, carrying each source loop's data.
    pub fn split_faces_by_selected_wires(&mut self, state: &mut EditSelection, mode: u8) -> Result<bool> {
        let selected_faces: Vec<_> = state.domain_ids(2).collect();
        if selected_faces.is_empty() { return Ok(false); }
        let uses = self.uses();
        let mut wire = vec![Vec::new(); self.positions.len()];
        let edges: Vec<_> = state.domain_ids(1).filter(|&i| {
            let [a,b] = self.edges[i];
            !uses.contains_key(&key(a,b))
        }).collect();
        if edges.is_empty() { return Ok(false); }
        let mut vertices = vec![Vec::new(); self.positions.len()];
        for &f in &selected_faces {
            for c in &self.faces[f].corners { vertices[c.vertex].push(f); }
        }
        let mut owner = vec![None;self.edges.len()];
        let mut at_face = BTreeMap::<usize,Vec<usize>>::new();
        for &i in &edges {
            let [a,b] = self.edges[i];
            for (v,other) in [(a,b),(b,a)] {
                wire[v].push(i);
                let origin = self.positions[v];
                let direction = (self.positions[other]-origin).normalize_or_zero();
                let found = match vertices[v].as_slice() {
                    [f] => Some(*f),
                    row => row.iter().copied().filter_map(|f| {
                        let face = &self.faces[f];
                        let n = face.area(&self.positions).normalize_or_zero();
                        let prev = face.pairs().find(|(_,c)| c.vertex == v)?.0.vertex;
                        let next = face.pairs().find(|(c,_)| c.vertex == v)?.1.vertex;
                        let from = self.positions[prev]-origin;
                        let toward = self.positions[next]-origin;
                        let angle = |u: Vec3| (-n.dot(from.cross(u))).atan2(from.dot(u)).rem_euclid(std::f32::consts::TAU);
                        (angle(direction)<angle(toward)).then_some((direction.dot(n).abs(), f))
                    }).min_by(|a,b| a.0.total_cmp(&b.0)).map(|(_,f)| f),
                };
                if found.is_some() { owner[i]=found; }
            }
            if let Some(f)=owner[i] { at_face.entry(f).or_default().push(i); }
        }
        state.attach(self);
        let mut changed=false;
        let mut queue=VecDeque::new();
        for (f,seeds) in at_face {
            queue.extend(seeds.iter().copied());
            let mut net: Vec<_> = seeds.into_iter().map(|i| self.edges[i]).collect();
            while let Some(i)=queue.pop_front() {
                for v in self.edges[i] {
                    for &edge in &wire[v] {
                        if owner[edge].is_none() {
                            owner[edge]=Some(f);
                            queue.push_back(edge);
                            net.push(self.edges[edge]);
                        }
                    }
                }
            }
            changed |= self.split_face_edge_net(f,&net)!=0;
        }
        if changed { self.rebuild(&FxHashSet::default()); }
        let uses=self.uses();
        let remaining: Vec<_> = edges.into_iter().filter(|&i| {
            let [a,b]=self.edges[i];
            !uses.contains_key(&key(a,b))
        }).collect();
        if !remaining.is_empty() {
            changed |= self.split_wire_islands(&remaining,&uses)?;
        }
        if changed {
            self.rebuild(&FxHashSet::default());
            let mut selection=EditSelection::from_mesh(self);
            selection.reconcile(self,mode);
            *state=selection;
        }
        Ok(changed)
    }

    fn split_wire_islands(&mut self, wires: &[usize], uses: &BTreeMap<Edge,Vec<(usize,usize)>>) -> Result<bool> {
        use crate::dom::geom::bvh::TriBvh;
        let mut row=Vec::new();
        let mut triangles=Vec::new();
        let mut source=Vec::new();
        let faces=EditSelection::from_mesh(self);
        for f in faces.domain_ids(2) {
            let face=&self.faces[f];
            let vertex=|i:usize| face.corners[i].vertex;
            crate::triangulate::triangles(face.corners.len(),|i| self.positions[vertex(i)].to_array(),&mut row)?;
            triangles.extend(row.iter().map(|t| t.map(|i| vertex(i) as u32)));
            source.extend(std::iter::repeat_n(f,row.len()));
        }
        let positions: Vec<_> = self.positions.iter().map(|p| p.to_array().map(f64::from)).collect();
        let bvh=TriBvh::build(&positions,&triangles);
        let mut nets=BTreeMap::<usize,Vec<usize>>::new();
        let mut incident=FxHashMap::<usize,Vec<usize>>::default();
        for &i in wires.iter().rev() {
            let [a,b]=self.edges[i];
            let midpoint=((self.positions[a]+self.positions[b])*0.5).to_array().map(f64::from);
            if let Some(hit)=bvh.closest_point(midpoint) {
                let f=source[hit.triangle as usize];
                nets.entry(f).or_default().push(i);
                incident.entry(a).or_default().push(f);
                incident.entry(b).or_default().push(f);
            }
        }
        let edge_ids: FxHashMap<_,_> = self.edges.iter().enumerate().map(|(i,&[a,b])| (key(a,b),i)).collect();
        let mut splices=BTreeMap::<usize,Vec<(f32,usize)>>::new();
        let mut seen=FxHashSet::default();
        for (&f,net) in &nets {
            let face=&self.faces[f];
            for &v in net.iter().flat_map(|&i| self.edges[i].iter()) {
                if seen.contains(&v) || face.corners.iter().any(|c| c.vertex==v) { continue; }
                let attached=&incident[&v];
                let crosses=attached.iter().any(|&i| i!=f);
                if !crosses && attached.len()>1 { continue; }
                let nearest=face.pairs().filter_map(|(a,b)| {
                    if edge_ids.contains_key(&key(a.vertex,v)) || edge_ids.contains_key(&key(b.vertex,v)) { return None; }
                    let e=key(a.vertex,b.vertex);
                    let radial=&uses[&e];
                    if attached.iter().any(|g| !radial.iter().any(|(i,_)| i==g))
                        || radial.iter().any(|&(g,_)| self.faces[g].corners.iter().any(|c| c.vertex==v)) {
                        return None;
                    }
                    let id=edge_ids[&e];
                    let [from,to]=self.edges[id].map(|v| self.positions[v]);
                    let d=to-from;
                    let t=if d.length_squared()>0.0 { ((self.positions[v]-from).dot(d)/d.length_squared()).clamp(0.0,1.0) } else { 0.0 };
                    Some((from.lerp(to,t).distance_squared(self.positions[v]),id,t))
                }).min_by(|a,b| a.0.total_cmp(&b.0));
                if let Some((_,edge,t))=nearest {
                    splices.entry(edge).or_default().push((t,v));
                    seen.insert(v);
                }
            }
        }

        let mut changed=!splices.is_empty();
        let mut proxies: Vec<_> = (0..self.positions.len()).collect();
        for (edge,mut row) in splices {
            let [mut from,to]=self.edges[edge];
            let radial=&uses[&key(from,to)];
            let [a,b]=[self.positions[from],self.positions[to]];
            row.sort_by(|a,b| a.0.total_cmp(&b.0));
            let mut prev=0.;
            for (t,v) in row {
                let factor=if prev<1.0 {(t-prev)/(1.0-prev)} else {0.0};
                let next=self.split_edge_radial(edge,from,factor,a.lerp(b,t),radial);
                if let Some(attr)=self.attrs.point_attrs.iter_mut().find(|a| a.name==".select_vert") {
                    attr.values[next]=attrs::AttrElem::Bool(true);
                }
                proxies[v]=next;
                proxies.push(next);
                prev=t;
                from=next;
            }
        }
        if changed { self.remap(&proxies); }
        let mut bridges=Vec::new();
        for (f,net) in nets {
            let mut net: Vec<_> = net.into_iter().map(|i| key(self.edges[i][0],self.edges[i][1])).collect();
            let n=net.len();
            self.connect_face_edge_net(f,&mut net);
            self.connect_partial_islands(f,&mut net);
            if self.split_face_edge_net(f,&net)!=0 {
                changed=true;
                bridges.extend_from_slice(&net[n..]);
            }
        }
        if !bridges.is_empty() {
            self.rebuild(&FxHashSet::default());
            // A connection can become redundant after a one-point attachment is restored.
            bridges.sort_by(|a,b| {
                let length=|&[a,b]:&Edge| self.positions[a].distance_squared(self.positions[b]);
                length(b).total_cmp(&length(a))
            });
            for edge in bridges {
                let radial=self.uses();
                let Some(&[(a,_),(b,_)])=radial.get(&edge).map(Vec::as_slice) else { continue; };
                let b=&self.faces[b].corners;
                let shared=self.faces[a].corners.iter().filter(|v| b.iter().any(|c| v.vertex==c.vertex)).count();
                if shared==2 { self.join_faces_across(&BTreeSet::from([edge]))?; }
            }
        }
        if changed {
            let keep: Vec<_> = proxies.into_iter().enumerate().map(|(i,v)| i==v).collect();
            self.compact_vertices(keep);
        }
        Ok(changed)
    }

    /// Join enclosed wire islands to the surrounding edge net with two visible
    /// connections, casting from the extreme vertices in opposite directions.
    pub(super) fn connect_face_edge_net(&self, f: usize, edges: &mut Vec<Edge>) {
        let face = &self.faces[f];
        let boundary: Vec<_> = face.pairs().map(|(a,b)| key(a.vertex,b.vertex)).collect();
        let mut links = FxHashMap::<usize, Vec<usize>>::default();
        for &[a,b] in boundary.iter().chain(edges.iter()) {
            links.entry(a).or_default().push(b);
            links.entry(b).or_default().push(a);
        }
        let project = area_projection(face.area(&self.positions));
        let coords = |v| project(self.positions[v]);
        let compare = |a: usize,b: usize| {
            let (a,b) = (coords(a),coords(b));
            a.x.total_cmp(&b.x).then_with(|| a.y.total_cmp(&b.y))
        };
        let mut visited = FxHashSet::default();
        let mut groups = Vec::new();
        let mut stack = Vec::new();
        for start in std::iter::once(face.corners[0].vertex).chain(edges.iter().flatten().copied()) {
            if visited.contains(&start) { continue; }
            stack.push(start);
            let mut group = Vec::new();
            while let Some(v) = stack.pop() {
                if !visited.insert(v) { continue; }
                group.push(v);
                stack.extend(links[&v].iter().copied());
            }
            group.sort_unstable_by(|&a,&b| compare(a,b));
            groups.push(group);
        }
        if groups.len() == 1 { return; }
        groups[1..].sort_unstable_by(|a,b| compare(a[0],b[0]));
        let mut group_id = FxHashMap::default();
        for (i,group) in groups.iter().enumerate() {
            group_id.extend(group.iter().map(|&v| (v,i)));
        }
        let mut forward_link = vec![false;groups.len()];
        let intersects = |p: Vec2,d: Vec2,[a,b]: Edge| {
            let (a,b) = (coords(a),coords(b));
            let s = b-a;
            let det = d.perp_dot(s);
            if det == 0.0 { return None; }
            let u = (a-p).perp_dot(d)/det;
            let t = (a-p).perp_dot(s)/det;
            ((0.0..=1.0).contains(&u) && t > 0.0).then_some(t)
        };
        let mut candidates = Vec::new();
        let mut tried = FxHashSet::default();
        for (i,group) in groups.iter().enumerate().skip(1) {
            for forward in [false,true] {
                if !forward && forward_link[i] { continue; }
                let a = if forward { group[group.len()-1] } else { group[0] };
                let origin = coords(a);
                let direction = if forward { Vec2::X } else { -Vec2::X };
                let allowed = |v| group_id[&v] != i && (coords(v)-origin).dot(direction) > 0.0;
                let check = |line: Vec2, limit: f32, end: Option<usize>| {
                    boundary.iter().chain(edges.iter()).copied()
                        .filter(|e| !e.contains(&a) && end.is_none_or(|v| !e.contains(&v)))
                        .filter_map(|e| intersects(origin,line,e).filter(|&t| t < limit).map(|t| (t,e)))
                        .min_by(|a,b| a.0.total_cmp(&b.0)).map(|(_,e)| e)
                };
                let Some(mut hit) = check(direction,f32::INFINITY,None) else { continue; };
                candidates.clear();
                tried.clear();
                let mut destination = None;
                loop {
                    hit.sort_unstable_by(|&a,&b| origin.distance_squared(coords(b)).total_cmp(&origin.distance_squared(coords(a))));
                    candidates.extend(hit.into_iter().filter(|&v| allowed(v) && tried.insert(v)));
                    let Some(b) = candidates.pop() else { break; };
                    if let Some(blocked) = check(coords(b)-origin,1.0,Some(b)) { hit = blocked; }
                    else { destination = Some(b); break; }
                }
                if let Some(b) = destination {
                    if forward { forward_link[group_id[&b]] = true; }
                    edges.push(key(a,b));
                }
            }
        }
    }

    /// Add a second connection where an inner component touches the outer
    /// net at only one vertex. Otherwise the exterior face would repeat it.
    pub(super) fn connect_partial_islands(&self, f: usize, edges: &mut Vec<Edge>) {
        let face=&self.faces[f];
        let boundary: Vec<_>=face.pairs().map(|(a,b)| key(a.vertex,b.vertex)).collect();
        let project=area_projection(face.area(&self.positions));
        let xy=|v:usize| project(self.positions[v]);
        let polygon:Vec<_>=face.corners.iter().map(|c| xy(c.vertex)).collect();
        let root=face.corners[0].vertex;
        let mut graph=FxHashMap::<usize,Vec<usize>>::default();
        for &[a,b] in boundary.iter().chain(edges.iter()) {
            graph.entry(a).or_default().push(b);
            graph.entry(b).or_default().push(a);
        }
        let mut pivots: Vec<_> = graph.iter().filter_map(|(&v,row)| (row.len()>2).then_some(v)).collect();
        pivots.sort_unstable();
        let mut mark=FxHashMap::<usize,usize>::default();
        let mut nodes=Vec::new();
        let mut queue=VecDeque::new();
        for pivot in pivots {
            mark.clear();
            mark.insert(pivot,usize::MAX);
            let start=if root==pivot { face.corners[1].vertex } else {root};
            nodes.clear();
            // Keep the group reachable from the exterior boundary first.
            for v in std::iter::once(start).chain(graph[&pivot].iter().copied()) {
                if mark.contains_key(&v) { continue; }
                let group=nodes.len();
                nodes.push(Vec::new());
                queue.push_back(v);
                mark.insert(v,group);
                while let Some(v)=queue.pop_front() {
                    nodes[group].push(v);
                    for &w in &graph[&v] {
                        if let std::collections::hash_map::Entry::Vacant(entry)=mark.entry(w) {
                            entry.insert(group);
                            queue.push_back(w);
                        }
                    }
                }
            }
            if nodes.len()<2 { continue; }
            for group in nodes.iter().skip(1) {
                if group.len()<2 || !group.iter().any(|v| graph[v].len()>1) { continue; }
                let allowed=|a,b| {
                    let (p,q)=(xy(a),xy(b));
                    if p==q || !in_polygon((p+q)*0.5,&polygon) { return false; }
                    let r=q-p;
                    boundary.iter().chain(edges.iter()).all(|&[u,v]| {
                        if [u,v].contains(&a) || [u,v].contains(&b) { return true; }
                        let u=xy(u);
                        let s=xy(v)-u;
                        let d=r.perp_dot(s);
                        if d==0.0 { return true; }
                        let t=(u-p).perp_dot(s)/d;
                        let w=(u-p).perp_dot(r)/d;
                        !(t>0.0 && t<1.0 && (0.0..=1.0).contains(&w))
                    })
                };
                let mut candidate=None::<(f32,Edge)>;
                for &a in group {
                    for &b in &nodes[0] {
                        let distance=xy(a).distance_squared(xy(b));
                        if candidate.is_none_or(|(d,e)| distance<d || distance==d && key(a,b)<e) && allowed(a,b) {
                            candidate=Some((distance,key(a,b)));
                        }
                    }
                }
                if let Some((_,[a,b]))=candidate {
                    graph.get_mut(&a).unwrap().push(b);
                    graph.get_mut(&b).unwrap().push(a);
                    edges.push(key(a,b));
                }
            }
        }
    }

    /// Split a polygon into closed regions along an edge net. The original
    /// face keeps its index; the additional faces are appended.
    pub fn split_face_edge_net(&mut self, f: usize, edges: &[Edge]) -> usize {
        let paths = self.projected_edge_net_paths(f, edges);
        self.replace_face_edge_paths(f, paths)
    }

    pub(crate) fn split_face_edge_net_rooted(&mut self, f: usize, edges: &[Edge]) -> usize {
        let mut paths = self.projected_edge_net_paths(f, edges);
        if paths.len() < 2 { return 0; }
        let mut stack = vec![self.faces[f].corners[0].vertex];
        let mut ordered = Vec::with_capacity(paths.len());
        while let Some(v) = stack.pop() {
            let Some(i) = paths.iter().position(|p| p.contains(&v)) else { continue; };
            let mut path = paths.remove(i);
            let root = path.iter().position(|&p| p == v).unwrap();
            path.rotate_left(root);
            stack.extend(path.iter().copied().filter(|&u| paths.iter().any(|p| p.contains(&u))));
            ordered.push(path);
        }
        ordered.extend(paths);
        self.replace_face_edge_paths(f, ordered)
    }

    fn projected_edge_net_paths(&self, f: usize, edges: &[Edge]) -> Vec<Vec<usize>> {
        let face=&self.faces[f];
        let project=area_projection(face.area(&self.positions));
        let coords=|v|project(self.positions[v]);
        let area=signed_area(face.corners.iter().map(|c|coords(c.vertex)));
        if area==0. {return Vec::new();}
        self.face_edge_paths(f,edges,area>0.,|center,a,b| {
            let origin=coords(center);
            let angle=|v| {let d=coords(v)-origin; d.y.atan2(d.x)};
            angle(a).total_cmp(&angle(b))
        },|ring|signed_area(ring.iter().copied().map(coords))*area>0.)
    }

    pub(super) fn face_edge_paths(&self,f:usize,edges:&[Edge],ccw:bool,
        order:impl Fn(usize,usize,usize)->std::cmp::Ordering, accepts:impl Fn(&[usize])->bool) -> Vec<Vec<usize>>
    {
            let face=&self.faces[f];
            let mut graph = FxHashMap::<usize, Vec<usize>>::default();
            for [a,b] in face.pairs().map(|(a,b)| [a.vertex,b.vertex]).chain(edges.iter().copied()) {
                if a==b || graph.get(&a).is_some_and(|row| row.contains(&b)) { continue; }
                graph.entry(a).or_default().push(b);
                graph.entry(b).or_default().push(a);
            }
            let mut leaf: Vec<_> = graph.iter().filter_map(|(&v,row)| (row.len()==1).then_some(v)).collect();
            while let Some(v)=leaf.pop() {
                let Some([w])=graph.get(&v).map(Vec::as_slice) else { continue; };
                let w=*w;
                graph.remove(&v);
                let row=graph.get_mut(&w).unwrap();
                row.retain(|&u| u!=v);
                if row.len()==1 { leaf.push(w); }
            }
            for (&a, row) in &mut graph {
                row.sort_unstable_by(|&b,&c|order(a,b,c).then_with(||b.cmp(&c)));
            }
            let mut visited = FxHashSet::default();
            let mut paths = Vec::new();
            let corners = face.pairs().map(|(a,b)| [a.vertex,b.vertex]);
            for seed in corners.chain(edges.iter().flat_map(|&[a,b]| [[a,b], [b,a]])) {
                if !graph.get(&seed[0]).is_some_and(|row| row.contains(&seed[1])) { continue; }
                let mut visit = seed;
                let mut path = Vec::new();
                while visited.insert(visit) {
                    let [a,b] = visit;
                    path.push(a);
                    let neighbors = &graph[&b];
                    let slot = neighbors.iter().position(|&v| v == a).unwrap();
                    let next = (slot + if ccw { neighbors.len() - 1 } else { 1 }) % neighbors.len();
                    visit = [b,neighbors[next]];
                }
                if visit != seed || path.len() < 3 { continue; }
                if !accepts(&path) {continue;}
                // Traversing a dead end doubles back along a bridge and does not add a face.
                let unique: FxHashSet<_> = path.iter().copied().collect();
                if unique.len() != path.len() { continue; }
                paths.push(path);
            }
            paths
    }

    pub(super) fn replace_face_edge_paths(&mut self,f:usize,paths:Vec<Vec<usize>>) -> usize {
            if paths.len() < 2 { return 0; }
            let added = paths.len() - 1;
            let face=&self.faces[f];
            let project=area_projection(face.area(&self.positions));
            let coords=|v|project(self.positions[v]);
            let poly:Vec<_>=face.corners.iter().map(|c|coords(c.vertex)).collect();
            let boundary:FxHashMap<_,_>=face.corners.iter().enumerate().map(|(i,c)|(c.vertex,i)).collect();
            let data = self.attrs.capture_face(f);
            let rows = self.attrs.capture_face_corners(f, poly.len());
            let raw_poly: Vec<_> = poly.iter().map(|p| p.to_array()).collect();
            let mut output = Vec::with_capacity(paths.len());
            let mut interpolation = FxHashMap::<usize, (Corner, Vec<attrs::AttrElem>)>::default();
            for path in paths {
                let mut child = Vec::with_capacity(path.len());
                let mut custom = Vec::with_capacity(path.len());
                for v in path {
                    if let Some(&i) = boundary.get(&v) {
                        child.push(face.corners[i]);
                        custom.push(rows[i].clone());
                    } else {
                        let (c, a) = interpolation.entry(v).or_insert_with(|| {
                            let weights = crate::blend_bridge::interp_weights_poly(&raw_poly, coords(v).to_array());
                            let uv = face.corners.iter().zip(&weights).map(|(c,w)| c.uv * *w).sum();
                            let attrs: Vec<_> = rows.iter().zip(weights).map(|(row,w)| (row.as_slice(), w)).collect();
                            (Corner { vertex: v, uv }, self.attrs.bary_corner(&attrs))
                        });
                        child.push(*c);
                        custom.push(a.clone());
                    }
                }
                output.push((face.child(child), custom));
            }
            let mut output = output.into_iter();
            let (first, custom) = output.next().unwrap();
            self.faces[f] = first;
            for (i, attr) in self.attrs.corner_attrs.iter_mut().enumerate() {
                attr.values[f] = custom.iter().map(|row| row[i]).collect();
            }
            for (face, corner) in output {
                self.faces.push(face);
                self.attrs.push_face(&data, &corner);
            }
            added
    }
}
