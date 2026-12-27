use super::*;

fn matches(face: &Face, vertices: &[usize]) -> bool {
    let len = vertices.len();
    if face.corners.len() != len { return false; }
    let Some(start) = face.corners.iter().position(|c| c.vertex == vertices[0]) else { return false; };
    [1,len-1].into_iter().any(|step| {
        vertices.iter().enumerate().all(|(i,&v)| face.corners[(start+i*step)%len].vertex == v)
    })
}

impl Mesh {
    pub fn intersect_edit_exact(
        &mut self,
        state: &mut EditSelection,
        action: Action,
        swap: bool,
        use_self: bool,
        select_mode: u8,
    ) -> Result<bool> {
        let (unary,separation) = match action {
            Action::Knife { self_intersect:true,separation:Separation::Cut } => (true,Some(Separation::All)),
            Action::Knife { self_intersect,separation } => (self_intersect,Some(separation)),
            _ => (false,None),
        };
        let shape = state.flags[2].iter().zip(&state.hidden[2]).map(|(&selected,&hidden)| {
            if hidden != 0 || (unary && selected == 0) { IGNORE }
            else {usize::from(!unary && ((selected != 0) != swap))}
        }).collect();
        let n = self.positions.len();
        let vertices = [0,n,n];
        let solved = ExactBoolean::solve(self,shape,&vertices[..if unary {2}else{3}],action,unary||use_self,false)?;
        let mut changed = false;
        let mut keep_vertices = vec![false; n];
        let uses = self.uses();
        let mut keep_edges = FxHashSet::default();
        for (&[a,b],&hidden) in self.edges.iter().zip(&state.hidden[1]) {
            let edge = key(a,b);
            if hidden != 0 || !uses.contains_key(&edge) { keep_edges.insert(edge); }
        }
        let mut keep_faces: Vec<_> = state.hidden[2].iter().map(|&h| h != 0).collect();
        keep_vertices.iter_mut().zip(&state.hidden[0]).for_each(|(keep,&hidden)| *keep = hidden != 0);
        for &[a,b] in &keep_edges {
            keep_vertices[a] = true;
            keep_vertices[b] = true;
        }
        for (face, &hidden) in self.faces.iter().zip(&state.hidden[2]) {
            if hidden != 0 {
                for corner in &face.corners { keep_vertices[corner.vertex] = true; }
            }
        }
        let alive: Vec<_> = solved.vertex_sources.iter().zip(&solved.positions).map(|(&src,&pos)| {
            if let Some(v) = src {
                keep_vertices[v] = true;
                v
            } else {
                let v = self.positions.len();
                self.positions.push(Vec3::from_array(pos));
                v
            }
        }).collect();
        if self.positions.len() > n { changed = true; }
        state.attach(self);
        for _ in n..self.positions.len() { self.attrs.push_vert_default(); }
        let original_edges = self.edges.len();
        let mut edge_ids: FxHashSet<_> = self.edges.iter().map(|&[a,b]| key(a,b)).collect();
        let mut face_ids: FxHashMap<Edge, Vec<usize>> = uses.into_iter()
            .map(|(edge,uses)| (edge,uses.into_iter().map(|(f,_)| f).collect())).collect();
        let mut vertices = Vec::new();
        let mut projected = Vec::new();
        let mut cut_edges = FxHashSet::default();
        let mut edge_attributes = FxHashMap::<Edge,(Option<usize>,bool)>::default();
        for span in solved.face_offsets.windows(2) {
            let face = &solved.corner_verts[span[0]..span[1]];
            for (i,(&a,&b)) in face.iter().zip(face.iter().cycle().skip(1)).enumerate() {
                let c = span[0]+i;
                let slot = edge_attributes.entry(key(a,b)).or_default();
                let source = solved.corner_sources[c];
                if source != IGNORE { slot.0 = Some(source); }
                slot.1 |= solved.cut_corners[c];
            }
        }
        for (span,&(src,_)) in solved.face_offsets.windows(2).zip(&solved.face_sources) {
            let face = &solved.corner_verts[span[0]..span[1]];
            vertices.clear();
            vertices.extend(face.iter().map(|&v| alive[v]));
            let first = key(vertices[0],vertices[1]);
            if let Some(existing) = face_ids.get(&first).and_then(|row| row.iter().copied().find(|&f| matches(&self.faces[f],&vertices))) {
                keep_faces[existing] = true;
                continue;
            }
            let example = &self.faces[src];
            let axes = exact::interpolation_axes(example.area(&self.positions).normalize_or_zero());
            let project = |v: usize| axes.map(|axis| axis.dot(self.positions[v]));
            projected.clear();
            projected.extend(example.corners.iter().map(|c| project(c.vertex)));
            let loop_attrs = self.attrs.capture_face_corners(src,example.corners.len());
            let mut pairs = Vec::with_capacity(loop_attrs.len());
            let mut corners = Vec::with_capacity(vertices.len());
            let mut rows = Vec::with_capacity(vertices.len());
            for &v in &vertices {
                let weights = interp_weights_poly(&projected,project(v));
                let uv = example.corners.iter().zip(&weights).map(|(c,&w)| c.uv*w).sum();
                pairs.clear();
                pairs.extend(loop_attrs.iter().zip(weights).map(|(row,w)| (row.as_slice(),w)));
                corners.push(Corner {vertex:v,uv});
                rows.push(self.attrs.bary_corner(&pairs));
            }
            let child = example.child(corners);
            let attr = self.attrs.capture_face(src);
            for ([a,b],[u,v]) in face.iter().zip(face.iter().cycle().skip(1)).map(|(&a,&b)| ([a,b],[alive[a],alive[b]])) {
                let edge = key(u,v);
                let (source,cut) = edge_attributes[&key(a,b)];
                if cut { cut_edges.insert(edge); }
                if edge_ids.insert(edge) {
                    if let Some(src) = source.filter(|&src| src<original_edges) {
                        let [p,q] = self.edges[src];
                        let from = key(p,q);
                        for layer in &mut self.attrs.edge_attrs {
                            if let Some(&value) = layer.values.get(&from) { layer.values.insert(edge,value); }
                        }
                    }
                    self.edges.push([u,v]);
                }
                face_ids.entry(edge).or_default().push(self.faces.len());
            }
            self.faces.push(child);
            self.attrs.push_face(&attr,&rows);
            keep_faces.push(true);
            changed = true;
        }
        changed |= keep_faces.contains(&false);
        // The separating pass in Blender runs after BM_face_kill_loose.
        // Record its free list in face/loop deletion order so copied edges
        // occupy the old slots rather than moving all copies to the end.
        let old_edges = self.edges.len();
        let mut free = Vec::new();
        if separation.is_some_and(|mode| !matches!(mode,Separation::None)) {
            let slots: FxHashMap<_,_> = self.edges.iter().enumerate().map(|(i,&[a,b])| (key(a,b),i)).collect();
            for (f, &keep) in self.faces.iter().zip(&keep_faces) {
                if keep { continue; }
                for (a,b) in f.pairs() {
                    let e = key(a.vertex,b.vertex);
                    let owners = face_ids.get_mut(&e).unwrap();
                    owners.pop();
                    if owners.is_empty() && !keep_edges.contains(&e) {
                        free.push(slots[&e]);
                    }
                }
            }
        }
        self.retain_faces(|i| keep_faces[i]);
        let used = self.face_edges();
        let mut edge_slots = Vec::new();
        let split = separation.is_some_and(|mode| !matches!(mode,Separation::None));
        self.retain_edges(|i,e| {
            let keep = used.contains(&e) || keep_edges.contains(&e);
            if keep && split { edge_slots.push(i); }
            keep
        });
        changed |= old_edges != self.edges.len();
        if let Some(map) = self.compact_vertices(keep_vertices) {
            cut_edges = cut_edges.into_iter().filter_map(|[a,b]| {
                let [a,b] = [map[a],map[b]];
                (a!=usize::MAX && b!=usize::MAX).then(|| key(a,b))
            }).collect();
            changed = true;
        }

        let mut split_sources = Vec::new();
        let pre_split = self.positions.len();
        let mut separated = false;
        if matches!(separation, Some(Separation::Cut)) {
            let mut before = EditSelection::from_mesh(self);
            let sides: Vec<_> = before.flags[2].iter().map(|&flag| usize::from(flag==0)).collect();
            separated = self.separate_side(&sides,changed,&mut before,&mut split_sources);
            if separated && !free.is_empty() {
                let mut next = old_edges;
                for _ in edge_slots.len()..self.edges.len() {
                    edge_slots.push(free.pop().unwrap_or_else(|| { let i=next; next+=1; i }));
                }
                let mut rows: Vec<_> = edge_slots.into_iter().zip(self.edges.iter().copied()).collect();
                rows.sort_unstable_by_key(|&(i,_)| i);
                self.edges.iter_mut().zip(rows).for_each(|(dst,(_,e))| *dst=e);
            }
        } else if matches!(separation, Some(Separation::All)) {
            split_intersection_fans(self,&cut_edges,edge_slots,free,old_edges,&mut split_sources);
            separated = self.positions.len() != pre_split;
        }
        if changed || separated {
            let mut after = EditSelection::from_mesh(self);
            if changed {
                after.flags.iter_mut().for_each(|row| row.fill(0));
                if select_mode & 3 != 0 {
                    let source = |v| if v<pre_split {v}else{split_sources[v-pre_split]};
                    for (i,&[a,b]) in self.edges.iter().enumerate() {
                        if cut_edges.contains(&key(source(a),source(b))) {
                            after.flags[1][i] = 1;
                            after.flags[0][a] = 1;
                            after.flags[0][b] = 1;
                        }
                    }
                    for attr in &mut self.attrs.corner_attrs {
                        if attr.name.starts_with(".uv_select_") {
                            attr.values.iter_mut().for_each(|row| row.fill(attrs::AttrElem::Bool(false)));
                        }
                    }
                }
            }
            after.history.clear();
            // Without a cut Blender leaves the selection alone, separated copies unselected.
            if changed { after.reconcile(self,select_mode); }
            *state = after;
        }
        Ok(changed || separated)
    }
}

struct SplitEdge {
    vertices: Edge,
    loops: Vec<(usize,usize)>,
    source: Edge,
    slot: usize,
    tagged: bool,
}

/// Exact Knife's edge split walks the live edge pool, then the disk around
/// each tagged endpoint. Duplicated radial edges can fill slots from deleted
/// faces, but the copies are appended to the endpoint's disk.
fn split_intersection_fans(
    mesh: &mut Mesh, cut: &FxHashSet<Edge>, slots: Vec<usize>, mut free: Vec<usize>,
    slot_count: usize, sources: &mut Vec<usize>,
) {
    if cut.is_empty() { return; }
    let mut pool = vec![None;slot_count];
    let mut disks = vec![Vec::new();mesh.positions.len()];
    let mut tagged = vec![false;disks.len()];
    let mut edges = Vec::with_capacity(mesh.edges.len());
    let mut ids = FxHashMap::default();
    for (i,(&[a,b],slot)) in mesh.edges.iter().zip(slots).enumerate() {
        let source = key(a,b);
        let cut_edge = cut.contains(&source);
        pool[slot] = Some(i);
        for v in [a,b] {
            disks[v].push(i);
            tagged[v] |= cut_edge;
        }
        ids.insert(source,i);
        edges.push(SplitEdge {vertices:[a,b],loops:Vec::new(),source,slot,tagged:cut_edge});
    }
    let mut loops: Vec<Vec<_>> = mesh.faces.iter().enumerate().map(|(f,face)| {
        face.pairs().enumerate().map(|(l,(a,b))| {
            let i = ids[&key(a.vertex,b.vertex)];
            edges[i].loops.push((f,l));
            i
        }).collect()
    }).collect();
    drop(ids);
    // Append makes the newest loop the radial head; its next is the oldest.
    for edge in &mut edges {
        if !edge.loops.is_empty() { edge.loops.rotate_right(1); }
    }

    let mut groups = Vec::<(usize,Vec<usize>)>::new();
    let mut pending = Vec::new();
    let mut fan = Vec::new();
    let mut visited = FxHashSet::default();
    let mut slot = 0;
    while slot < pool.len() {
        let Some(i) = pool[slot].filter(|&i| edges[i].tagged) else {slot+=1;continue;};
        for end in 0..2 {
            let v = edges[i].vertices[end];
            if v >= tagged.len() || !std::mem::take(&mut tagged[v]) { continue; }
            let count = disks[v].len();
            groups.clear();
            for di in 0..count {
                let e = disks[v][di];
                if !edges[e].tagged || edges[e].loops.len()<2 { continue; }
                let mut radial = std::mem::take(&mut edges[e].loops);
                edges[e].loops.push(radial.pop().unwrap());
                let mut copies = Vec::with_capacity(radial.len());
                for (f,l) in radial {
                    let j = edges.len();
                    let s = if let Some(s) = free.pop() {s} else {pool.push(None);pool.len()-1};
                    pool[s] = Some(j);
                    let SplitEdge {vertices,source,..} = edges[e];
                    let other = if vertices[0]==v {vertices[1]} else {vertices[0]};
                    disks[v].push(j);
                    disks[other].push(j);
                    edges.push(SplitEdge {vertices,source,slot:s,loops:vec![(f,l)],tagged:true});
                    loops[f][l] = j;
                    copies.push(j);
                }
                groups.push((e,copies));
            }
            visited.clear();
            let len = disks[v].len();
            for di in 0..len {
                let e = disks[v][di];
                if !visited.insert(e) { continue; }
                pending.push(e);
                fan.clear();
                while let Some(e) = pending.pop() {
                    fan.push(e);
                    for &(f,l) in &edges[e].loops {
                        let n = loops[f].len();
                        let next = if mesh.faces[f].corners[l].vertex==v {(l+n-1)%n} else {(l+1)%n};
                        let edge = loops[f][next];
                        if visited.insert(edge) { pending.push(edge); }
                    }
                }
                // The last fan stays in the original vertex slot.
                if visited.len()==len { break; }
                let copy = mesh.add_copy(v,mesh.positions[v]);
                sources.push(v);
                disks.push(Vec::with_capacity(fan.len()));
                for e in fan.drain(..).rev() {
                    let edge = &mut edges[e];
                    let end = usize::from(edge.vertices[1]==v);
                    edge.vertices[end] = copy;
                    disks[copy].push(e);
                    for &(f,l) in &edge.loops {
                        let start = mesh.faces[f].corners[l].vertex;
                        let c = if start==v || start==copy {l} else {(l+1)%loops[f].len()};
                        if mesh.faces[f].corners[c].vertex==v { mesh.faces[f].corners[c].vertex=copy; }
                    }
                }
            }
            disks[v].retain(|&e| edges[e].vertices.contains(&v));
            // A crack that ends here can leave radial copies with identical
            // endpoints. Keep the original, then the most recent copy.
            for (e,copies) in groups.drain(..).rev() {
                let mut same = FxHashMap::default();
                for j in std::iter::once(e).chain(copies.into_iter().rev()) {
                    let xy = edges[j].vertices;
                    let i = *same.entry(xy).or_insert(j);
                    if i==j { continue; }
                    let mut row = std::mem::take(&mut edges[j].loops);
                    if !row.is_empty() { row.rotate_left(1); }
                    for (f,l) in row {
                        loops[f][l] = i;
                        let radial = &mut edges[i].loops;
                        let tail = std::mem::replace(&mut radial[0],(f,l));
                        radial.push(tail);
                    }
                    for v in xy { disks[v].retain(|&x| x!=j); }
                    pool[edges[j].slot] = None;
                    free.push(edges[j].slot);
                }
            }
        }
        slot+=1;
    }
    for attr in &mut mesh.attrs.edge_attrs {
        let old = std::mem::take(&mut attr.values);
        for e in pool.iter().flatten().map(|&i| &edges[i]) {
            if let Some(&value) = old.get(&e.source) {
                let [a,b] = e.vertices;
                attr.values.insert(key(a,b),value);
            }
        }
    }
    mesh.edges.clear();
    mesh.edges.extend(pool.into_iter().flatten().map(|i| edges[i].vertices));
}
