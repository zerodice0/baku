use super::*;

fn seg_dist(p: Vec2, a: Vec2, b: Vec2) -> f32 {
    let d = b - a;
    if d.length_squared() == 0.0 { return p.distance_squared(a); }
    p.distance_squared(a + d * (d.dot(p - a) / d.length_squared()).clamp(0.0, 1.0))
}

fn corner(mesh: &Mesh, f: usize, c: usize) -> (Corner, Corner, Corner) {
    let l = &mesh.faces[f].corners;
    (l[(c + l.len() - 1) % l.len()], l[c], l[(c + 1) % l.len()])
}

fn around(mesh: &Mesh, f: usize, c: usize, v: usize) -> Edge {
    let (prev, start, _) = corner(mesh, f, c);
    let face = &mesh.faces[f].corners;
    if start.vertex == v { key(v, prev.vertex) } else { key(v, face[(c + 2) % face.len()].vertex) }
}

fn side_score(mesh: &Mesh, other: (usize, usize), mouse: Vec2, xy: &impl Fn(Vec3) -> Vec2) -> f32 {
    let (f,c) = other;
    let (prev, a, b) = corner(mesh, f, c);
    let p = &mesh.positions;
    let next = mesh.faces[f].corners[(c + 2) % mesh.faces[f].corners.len()].vertex;
    let [va,vb] = [p[a.vertex], p[b.vertex]];
    let [u,v] = [xy(va),xy(vb)];
    let toward = xy((p[prev.vertex] + p[next]) * 0.5) - xy((va + vb) * 0.5);
    let delta = toward.normalize_or_zero() * 0.01;
    u.distance(v) * if seg_dist(mouse - delta, u, v) > seg_dist(mouse, u, v) { 1.0 } else { -1.0 }
}

fn connected_faces(mesh:&Mesh, uses:&BTreeMap<Edge,Vec<(usize,usize)>>, v:usize, seed:usize) -> BTreeSet<usize> {
    let mut connected=BTreeSet::new();
    let mut queue=vec![seed];
    while let Some(f)=queue.pop() {
        if !connected.insert(f) { continue; }
        let i=mesh.faces[f].corners.iter().position(|c| c.vertex==v).unwrap();
        let (a,_,b)=corner(mesh,f,i);
        for p in [a.vertex,b.vertex] {
            queue.extend(uses[&key(v,p)].iter().map(|&(f,_)|f));
        }
    }
    connected
}

fn fan_loop_distance(mesh:&Mesh,f:usize,v:usize,mouse:Vec2,xy:&impl Fn(Vec3)->Vec2) -> f32 {
    let i=mesh.faces[f].corners.iter().position(|c| c.vertex==v).unwrap();
    let (a,_,b)=corner(mesh,f,i);
    let p=mesh.positions[v];
    let [u,w]=[a.vertex,b.vertex].map(|i| mesh.positions[i]-p);
    let (a,b)=(u.normalize_or_zero(),-w.normalize_or_zero());
    let face=mesh.faces[f].area(&mesh.positions).normalize_or_zero();
    let normal=if a.abs_diff_eq(b,f32::EPSILON*10.) {face}else{
        let n=a.cross(b);
        if n.dot(face)<0. {-n}else{n}
    };
    let tangent=(a+b).cross(normal).normalize_or_zero();
    let (a,b)=(xy(p),xy(p+tangent*(u.length()+w.length())*0.5));
    let inset=(b-a).normalize_or_zero()*0.00001;
    seg_dist(mouse,a+inset,b-inset)
}

fn loop_edge(mesh: &Mesh, f: usize, c: usize) -> Edge {
    let (_, a, b) = corner(mesh, f, c);
    [a.vertex, b.vertex]
}

// Blender labels contiguous selected edge runs before expanding the cut.
// Walk those runs on the split topology: the face that owns a copy of an
// edge is arbitrary, but the vertex shared with the next copy identifies
// which side of the rip it belongs to.
fn select_rip_runs(
    mesh: &Mesh,
    original: &[Edge],
    uses: &BTreeMap<Edge, Vec<(usize, usize)>>,
    fans: &[Vec<usize>],
    selected: &[usize],
    duplicates: &[usize],
    mouse: Vec2,
    xy: &impl Fn(Vec3) -> Vec2,
) -> FxHashSet<Edge> {
    let mut pending = vec![false; original.len()];
    let mut keep = FxHashSet::default();
    for &i in selected {
        match radials_for(uses, original[i]) {
            [_, _] => pending[i] = true,
            row => for &(f, c) in row {
                let [a, b] = loop_edge(mesh, f, c);
                keep.insert(key(a, b));
            },
        }
    }
    let mut path = Vec::new();
    let mut prefix = Vec::new();
    let original_count = mesh.positions.len() - duplicates.len();
    let source = |v: usize| v.checked_sub(original_count).map_or(v, |i| duplicates[i]);
    let mut sides = [Vec::new(), Vec::new()];
    for &seed in selected {
        if !pending[seed] { continue; }
        path.clear();
        prefix.clear();
        let v0 = original[seed][0];
        for chain in [&mut path, &mut prefix] {
            let mut v = v0;
            while let Some(i) = fans[v].iter().copied().find(|&i| pending[i]) {
                pending[i] = false;
                v = original[i][usize::from(original[i][0] == v)];
                chain.push(i);
            }
        }
        let mut run = path.iter().rev().chain(prefix.iter()).copied();
        let Some(first) = run.next() else { continue; };
        let row = radials_for(uses, original[first]);
        let mut scores = [0.0; 2];
        for ((edges, score), &start) in sides.iter_mut().zip(&mut scores).zip(row) {
            edges.clear();
            let mut previous = first;
            *score = side_score(mesh, start, mouse, xy);
            let mut edge = loop_edge(mesh, start.0, start.1);
            edges.push(key(edge[0], edge[1]));
            for i in run.clone() {
                let common = original[previous].iter().copied().find(|v| original[i].contains(v));
                let Some(common) = common else { break; };
                let shared = edge[usize::from(source(edge[0]) != common)];
                let row = radials_for(uses, original[i]);
                let Some(next) = row.iter().copied().find(|&(f, c)| loop_edge(mesh, f, c).contains(&shared))
                    else { break; };
                previous = i;
                *score += side_score(mesh, next, mouse, xy);
                edge = loop_edge(mesh, next.0, next.1);
                edges.push(key(edge[0], edge[1]));
            }
        }
        let far = usize::from(scores[0] <= scores[1]);
        // Unwalked branches stay selected: Blender only clears the far-side
        // edges it could reach by their consecutive loop identifiers.
        let far_edges: FxHashSet<_> = sides[far].iter().copied().collect();
        for i in std::iter::once(first).chain(run) {
            for &(f, c) in radials_for(uses, original[i]) {
                let [a, b] = loop_edge(mesh, f, c);
                let edge = key(a, b);
                if !far_edges.contains(&edge) { keep.insert(edge); }
            }
        }
    }
    keep
}

fn fill_rip(mesh: &mut Mesh, pairs: &[[(usize, usize); 2]]) {
    for &[(f,c),(g,d)] in pairs {
        let [a,b] = loop_edge(mesh,f,c);
        let [x,y] = loop_edge(mesh,g,d);
        if key(a,b) == key(x,y) { continue; }
        let (x,y,j,k) = if mesh.positions[x] == mesh.positions[a] { (x,y,d,(d + 1) % mesh.faces[g].corners.len()) }
            else { (y,x,(d + 1) % mesh.faces[g].corners.len(),d) };
        let mut items = vec![(a,f,c),(x,g,j),(y,g,k),(b,f,(c + 1) % mesh.faces[f].corners.len())];
        items.dedup_by_key(|item| item.0);
        if items.first().unwrap().0 == items.last().unwrap().0 { items.pop(); }
        if items.len() < 3 { continue; }
        let attrs = mesh.attrs.capture_face(f);
        let corners: Vec<_> = items.iter().map(|&(v,f,j)| Corner { vertex:v, uv:mesh.faces[f].corners[j].uv }).collect();
        let rows: Vec<_> = items.iter().map(|&(_,f,j)| mesh.attrs.corner_attrs.iter().map(|layer| layer.values[f][j]).collect()).collect();
        mesh.attrs.push_face(&attrs, &rows);
        mesh.faces.push(mesh.faces[f].child(corners));
    }
    mesh.rebuild(&FxHashSet::default());
}

impl Mesh {
    pub fn rip_mesh(&mut self, state: &mut EditSelection, mouse: Vec2, xy: impl Fn(Vec3) -> Vec2, fill: bool) -> bool {
        if state.domain_ids(2).next().is_some() { return false; }
        let selected: Vec<_> = state.domain_ids(1).collect();
        let verts: Vec<_> = state.domain_ids(0).collect();
        if verts.is_empty() { return false; }
        let uses = self.uses();
        let mut fans = vec![Vec::new(); self.positions.len()];
        let mut edge_id = FxHashMap::default();
        for (i, &[a,b]) in self.edges.iter().enumerate() {
            edge_id.insert(key(a,b), i);
            fans[a].push(i);
            fans[b].push(i);
        }
        if selected.is_empty() {
            let &[v] = verts.as_slice() else { return false; };
            let fan = &fans[v];
            let radials = |i: usize| { let [a,b] = self.edges[i]; uses.get(&key(a,b)).map(Vec::as_slice).unwrap_or_default() };
            let mut around_faces = BTreeSet::new();
            let mut boundary = 0;
            for &i in fan {
                let row = radials(i);
                if row.len() < 2 { boundary += 1; }
                around_faces.extend(row.iter().map(|&(f,_)| f));
            }
            let p = self.positions[v];
            let connected=around_faces.first().is_none_or(|&f| connected_faces(self,&uses,v,f).len()==around_faces.len());
            let edge_distance = |i: usize| {
                let [a,b] = self.edges[i].map(|j| xy(self.positions[j]));
                let d = (b-a).normalize_or_zero() * 0.00001;
                seg_dist(mouse, a+d, b-d)
            };
            let mut best=fan.iter().copied().filter(|&i|state.hidden[1][i]==0
                &&(!connected||radials(i).len()==2))
                .min_by(|&a,&b|edge_distance(a).total_cmp(&edge_distance(b)));
            if fan.len()==3&&around_faces.len()==3&&connected {
                let score=best.map_or(f32::INFINITY,edge_distance);
                if let Some(f)=around_faces.iter().copied().min_by(|&a,&b| {
                    fan_loop_distance(self,a,v,mouse,&xy).total_cmp(&fan_loop_distance(self,b,v,mouse,&xy))
                }).filter(|&f|fan_loop_distance(self,f,v,mouse,&xy)<score) {
                    best=fan.iter().copied().find(|&i| {
                        let [a,b]=self.edges[i];
                        !self.faces[f].pairs().any(|(x,y)|key(a,b)==key(x.vertex,y.vertex))
                    });
                }
            }
            let component_split=if around_faces.is_empty() {boundary>1}else{boundary>2};
            let row=best.map_or(&[][..],radials);
            let mut isolated=!connected&&!row.is_empty();
            let mut moved_faces=BTreeSet::new();
            let mut moved_wires=FxHashSet::default();
            let mut original_selected=false;
            if isolated {
                moved_faces=connected_faces(self,&uses,v,row[0].0);
            }else if component_split {
                let mut pending:FxHashSet<_>=fan.iter().copied().collect();
                let mut components=Vec::new();
                for &seed in fan {
                    if !pending.contains(&seed) {continue;}
                    let faces=radials(seed).first().map_or_else(BTreeSet::new,|r|connected_faces(self,&uses,v,r.0));
                    if faces.is_empty() {pending.remove(&seed);}
                    else {pending.retain(|&edge|!radials(edge).iter().any(|&(f,_)|faces.contains(&f)));}
                    let score=if faces.is_empty() {
                        let other=self.edges[seed].into_iter().find(|&p|p!=v).unwrap();
                        if state.hidden[1][seed]==0 {
                            seg_dist(mouse,xy(p),xy((p+self.positions[other])*0.5))
                        }else{f32::INFINITY}
                    }else{
                        faces.iter().filter(|&&f|state.hidden[2][f]==0).map(|&f|fan_loop_distance(self,f,v,mouse,&xy))
                            .fold(f32::INFINITY,f32::min)
                    };
                    components.push((seed,faces,score));
                }
                if components.len()<2 {return false;}
                let last=components.len()-1;
                // The last disk component remains on the original vertex.
                let chosen=(0..components.len()).rev().min_by(|&a,&b|components[a].2.total_cmp(&components[b].2)).unwrap();
                original_selected=chosen==last;
                if original_selected {
                    for (wire,faces,_) in components.drain(..last) {
                        if faces.is_empty() {moved_wires.insert(wire);}
                        moved_faces.extend(faces);
                    }
                }else{
                    let (wire,faces,_)=components.swap_remove(chosen);
                    if faces.is_empty() {moved_wires.insert(wire);}
                    moved_faces=faces;
                }
                isolated=true;
            }else{
                if around_faces.len()<2||row.is_empty()||row.len()>2 {return false;}
                if row.len()==1||around_faces.len()==2 {moved_faces.insert(row[0].0);}
                else {moved_faces.extend(row.iter().map(|&(f,_)|f));}
            }
            let pairs: Vec<_> = fan.iter().filter_map(|&i| {
                let row = radials(i);
                (row.len() == 2 && moved_faces.contains(&row[0].0) != moved_faces.contains(&row[1].0)).then(|| [row[0],row[1]])
            }).collect();
            let start = if isolated { f32::INFINITY } else {
                around_faces.iter().filter(|&&f| !moved_faces.contains(&f))
                    .map(|&f| fan_loop_distance(self,f,v,mouse,&xy)).min_by(f32::total_cmp).unwrap_or(f32::INFINITY)
            };
            let end = moved_faces.iter().map(|&f| fan_loop_distance(self,f,v,mouse,&xy))
                .min_by(f32::total_cmp).unwrap_or(f32::INFINITY);
            let active = state.history.contains(&[0,v]);
            let split = self.add_copy(v,p);
            for &i in fan {
                let row = radials_for(&uses, self.edges[i]);
                let source = self.edges[i];
                let wire=moved_wires.contains(&i);
                if wire || row.iter().any(|&(f,_)| moved_faces.contains(&f)) {
                    let edge = source.map(|p| if p == v { split } else { p });
                    if wire || row.iter().all(|&(f,_)| moved_faces.contains(&f)) {
                        self.edges[i] = edge;
                    } else { self.edges.push(edge); }
                    self.attrs.propagate_edge_split(key(source[0],source[1]), &edge);
                }
            }
            for f in moved_faces { for c in &mut self.faces[f].corners { if c.vertex == v { c.vertex = split; } } }
            if fill {
                if isolated {self.edges.push(if original_selected {[split,v]}else{[v,split]});}
                else { fill_rip(self,&pairs); }
            }
            self.rebuild(&FxHashSet::default());
            let mut state_after = EditSelection::from_mesh(self);
            state_after.flags.iter_mut().for_each(|f| f.fill(0));
            let picked=if !original_selected&&(isolated||end<start) {split}else{v};
            state_after.flags[0][picked] = 1;
            if active { state_after.history.push([0,picked]); }
            state_after.active_face = state.active_face;
            *state = state_after;
            return true;
        }
        let original: Vec<_> = self.edges.clone();
        let radials = |i| radials_for(&uses, original[i]);
        let mut cuts = state.clone();
        cuts.flags.iter_mut().for_each(|f| f.fill(0));
        let mut pick = FxHashMap::default();
        for &i in &selected {
            let row = radials(i);
            if row.is_empty() { continue; }
            cuts.flags[1][i] = 1;
            let last=*row.last().unwrap();
            let facing=if side_score(self,row[0],mouse,&xy)<side_score(self,last,mouse,&xy) {row[0]}else{last};
            pick.insert(i, facing);
            for v in original[i] { cuts.flags[0][v] = 1; }
        }
        for v in verts {
            let live: Vec<_> = fans[v].iter().copied().filter(|&i| !radials(i).is_empty() && state.hidden[1][i] == 0).collect();
            let mut selected_at = live.iter().copied().filter(|&i| state.flags[1][i] != 0);
            let Some(i) = selected_at.next() else { continue; };
            if selected_at.next().is_some() || !pick.contains_key(&i) { continue; }
            let (f,c) = pick[&i];
            let all_manifold = fans[v].iter().all(|&j| radials(j).len() == 2);
            let mut j = edge_id[&around(self,f,c,v)];
            if live.len()==3 || live.len()==4 || !all_manifold {
                if let Some(&(g,d))=radials(j).iter().find(|&&(g,_)| g!=f).filter(|_| radials(j).len()==2) {
                    if live.len()!=3 { j=edge_id[&around(self,g,d,v)]; }
                    cuts.flags[1][j]=1;
                }
            } else {
                let (mut face,corner)=radials(i)[0];
                let mut next=edge_id[&around(self,face,corner,v)];
                let mut ring=vec![i];
                while next!=i && ring.len()<fans[v].len() {
                    let [a,b]=radials(next) else { break; };
                    let (g,d)=if a.0==face { *b } else { *a };
                    ring.push(next);
                    face=g;
                    next=edge_id[&around(self,g,d,v)];
                }
                if next==i { cuts.flags[1][ring[ring.len()/2]]=1; }
            }
        }
        let pairs: Vec<_> = if fill { cuts.domain_ids(1).filter_map(|i| <[(usize,usize);2]>::try_from(radials(i)).ok()).collect() } else { Vec::new() };
        let mut duplicates = Vec::new();
        if !self.split_edit_fans_with_sources(&cuts, false, Some(&mut duplicates)) { return false; }
        let selected = select_rip_runs(self, &original, &uses, &fans, &selected, &duplicates, mouse, &xy);
        if fill { fill_rip(self,&pairs); }
        let mut after = EditSelection::from_mesh(self);
        after.flags.iter_mut().for_each(|f| f.fill(0));
        for (i,&[a,b]) in self.edges.iter().enumerate() {
            if selected.contains(&key(a,b)) { after.flags[1][i] = 1; after.flags[0][a] = 1; after.flags[0][b] = 1; }
        }
        after.active_face = state.active_face;
        *state = after;
        true
    }
}

fn radials_for(uses: &BTreeMap<Edge, Vec<(usize,usize)>>, [a,b]: Edge) -> &[(usize,usize)] {
    uses.get(&key(a,b)).map(Vec::as_slice).unwrap_or_default()
}
