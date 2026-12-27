use super::{Corner, EditSelection, Mesh, attrs::AttrElem, key};
use glam::{Vec2, Vec3};
use rustc_hash::FxHashSet;
use std::collections::{BTreeMap, BTreeSet};

impl Mesh {
    /// Duplicate the selected submesh, optionally removing the disconnected original elements.
    pub fn duplicate_edit_selection(&mut self, state: &EditSelection, split: bool) -> bool {
        let mut vertices = state.domain_ids(0).peekable();
        if vertices.peek().is_none() { return false; }
        let mut copies = vec![usize::MAX; self.positions.len()];
        for i in vertices { copies[i] = self.add_copy(i, self.positions[i]); }
        let old_edges = self.edges.len();
        let old_faces = self.faces.len();
        for i in state.domain_ids(1) {
            let [a, b] = self.edges[i];
            let [ca, cb] = [copies[a], copies[b]];
            self.edges.push([ca, cb]);
            for attr in &mut self.attrs.edge_attrs {
                if let Some(&value) = attr.values.get(&key(a, b)) {
                    attr.values.insert(key(ca, cb), value);
                }
            }
        }
        for i in state.domain_ids(2) {
            let mut face = self.faces[i].clone();
            for c in &mut face.corners { c.vertex = copies[c.vertex]; }
            self.attrs.push_face(&self.attrs.capture_face(i), &self.attrs.capture_face_corners(i, face.corners.len()));
            self.faces.push(face);
        }
        let mut after = EditSelection::from_mesh(self);
        for (d, old) in [copies.len(), old_edges, old_faces].into_iter().enumerate() {
            after.flags[d][..old].fill(0);
            after.flags[d][old..].fill(1);
        }
        after.attach(self);
        if split {
            self.retain_faces(|i| i >= old_faces || state.flags[2][i] == 0 || state.hidden[2][i] != 0);
            let used = self.face_edges();
            self.retain_edges(|i, edge| i >= old_edges || state.flags[1][i] == 0 || state.hidden[1][i] != 0 || used.contains(&edge));
            let keep = (0..self.positions.len()).map(|i| i >= copies.len() || copies[i] == usize::MAX).collect();
            self.remove_unused(keep);
        }
        true
    }

    /// Fan each selected face, reusing the previous face's newly freed slot.
    pub fn poke_selected_faces(&mut self, state: &EditSelection, center_mode: &str, offset: f32, relative: bool) -> bool {
        let face_rows = self.attrs.face_attrs.iter().position(|a| a.name == super::attrs::ROW_TRACE);
        let mut vacant=None;
        for i in state.domain_ids(2) {
            let face = self.faces[i].clone();
            let len = face.corners.len();
            let mut weights = vec![1.; len];
            let at = |j: usize| self.positions[face.corners[j].vertex];
            let centroid = if center_mode == "BOUNDS" {
                let (mut lo, mut hi) = (at(0), at(0));
                for j in 1..len { let v = at(j); lo = lo.min(v); hi = hi.max(v); }
                (lo + hi) * 0.5
            } else {
                if center_mode == "MEDIAN_WEIGHTED" {
                    for (j, w) in weights.iter_mut().enumerate() {
                        *w = at(j).distance(at((j + len - 1) % len)) + at(j).distance(at((j + 1) % len));
                    }
                    if weights.iter().sum::<f32>() == 0. { weights.fill(1.); }
                }
                let sum = weights.iter().sum::<f32>();
                weights.iter().enumerate().map(|(j, w)| at(j) * *w).sum::<Vec3>() / sum
            };
            let mut distance = offset;
            if relative {
                distance *= (0..len).map(|j| centroid.distance(at(j))).sum::<f32>() / len as f32;
            }
            let normal = face.area(&self.positions).normalize_or_zero();
            let directions: Vec<_>=(0..len).map(|j|at(j)-centroid).collect();
            let distance_to: Vec<_>=directions.iter().map(|p|p.length()).collect();
            let mut weights=vec![1.;len];
            if let Some(i)=distance_to.iter().position(|&d|d<1e-8) {
                weights.fill(0.); weights[i]=1.;
            } else {
                let half: Vec<_>=(0..len).map(|i| {
                    let j=(i+1)%len;
                    let den=distance_to[i]*distance_to[j]+directions[i].dot(directions[j]);
                    if den.abs()>1e-15 {normal.dot(directions[i].cross(directions[j]))/den}else{0.}
                }).collect();
                for i in 0..len {weights[i]=(half[(i+len-1)%len]+half[i])/distance_to[i];}
                let sum=weights.iter().sum::<f32>();
                if sum.abs()>1e-8 {for w in &mut weights {*w/=sum;}} else {weights.fill(1./len as f32);}
            }
            let added = self.positions.len();
            self.positions.push(centroid + normal * distance);
            let sources: Vec<_> = face.corners.iter().zip(&weights).map(|(c,&w)| (c.vertex,w)).collect();
            self.attrs.push_vert_bary(&sources);
            let uv = face.corners.iter().zip(&weights).map(|(c,w)|c.uv**w).sum::<Vec2>();
            let data = self.attrs.capture_face(i);
            let corners = self.attrs.capture_face_corners(i, len);
            let mean: Vec<_> = self.attrs.corner_attrs.iter().enumerate().map(|(a, layer)| {
                let refs: Vec<_> = corners.iter().zip(&weights).map(|(row,&w)| (row[a],w)).collect();
                AttrElem::bary(&refs, layer.name == "custom_normal").unwrap_or(layer.default)
            }).collect();
            for j in 0..len {
                let next = (j + 1) % len;
                if j==0 {self.edges.push([added,face.corners[0].vertex]);}
                if next!=0 {self.edges.push([face.corners[next].vertex,added]);}
                self.faces.push(face.child([face.corners[j], face.corners[next], Corner { vertex: added, uv }]));
                self.attrs.push_face(&data, &[corners[j].clone(), corners[next].clone(), mean.clone()]);
                if let Some(slot)=vacant.take() {
                    self.faces.swap_remove(slot);
                    for layer in &mut self.attrs.face_attrs {layer.values.swap_remove(slot);}
                    for layer in &mut self.attrs.corner_attrs {layer.values.swap_remove(slot);}
                    if let Some(rows) = face_rows {
                        self.attrs.face_attrs[rows].values[slot] = AttrElem::Int(slot as i32);
                    }
                }
            }
            vacant=Some(i);
        }
        let Some(vacant)=vacant else{return false;};
        self.retain_faces(|i|i!=vacant);
        let mut after = EditSelection::from_mesh(self);
        after.reconcile(self, 4);
        after.attach(self);
        true
    }

    /// Loose faces have no edge shared with another face; wire edges and isolated vertices
    /// are tested after face deletion, in Blender's domain order.
    pub fn delete_selected_loose(&mut self, state: &EditSelection, verts: bool, edges: bool, faces: bool) {
        let mut removed_vertices = vec![false; self.positions.len()];
        if faces {
            let usage = self.uses();
            let drop: BTreeSet<_> = state.domain_ids(2).filter(|&i| self.faces[i].pairs()
                .all(|(a,b)| usage[&key(a.vertex,b.vertex)].len() == 1)).collect();
            self.retain_faces(|i| !drop.contains(&i));
            self.retain_edges(|_, edge| !usage.get(&edge).is_some_and(|uses| uses.iter().all(|&(i,_)| drop.contains(&i))));
            for (edge, uses) in usage {
                if uses.iter().all(|&(i,_)| drop.contains(&i)) {
                    for i in edge { removed_vertices[i] = true; }
                }
            }
        }
        if edges {
            let used = self.face_edges();
            let selected: BTreeSet<_> = self.attrs.edge_attrs.iter().find(|a| a.name == ".select_edge")
                .map(|a| a.values.iter().filter_map(|(k,v)| (*v == AttrElem::Bool(true)).then_some(*k)).collect()).unwrap_or_default();
            for &[a,b] in &selected {
                if !used.contains(&[a,b]) { removed_vertices[a] = true; removed_vertices[b] = true; }
            }
            self.retain_edges(|_, edge| used.contains(&edge) || !selected.contains(&edge));
        }
        let keep = (0..self.positions.len()).map(|i|
            !removed_vertices[i] && (!verts || state.flags[0][i] == 0 || state.hidden[0][i] != 0)
        ).collect();
        self.remove_unused(keep);
        self.attrs.point_attrs.retain(|a|a.name!=".select_vert");
        self.attrs.edge_attrs.retain(|a|a.name!=".select_edge");
        self.attrs.face_attrs.retain(|a|a.name!=".select_poly");
    }

    pub fn flip_selected_quad_diagonals(&mut self, state: &EditSelection) {
        for i in state.domain_ids(2).filter(|&i| self.faces[i].corners.len() == 4).collect::<Vec<_>>() {
            self.faces[i].corners.rotate_left(1);
            for layer in &mut self.attrs.corner_attrs { layer.values[i].rotate_left(1); }
        }
    }

    pub fn reorder_edit_elements(&mut self, vertices: &[usize], edges: &[usize], faces: &[usize]) {
        fn reorder<T: Clone>(data: &mut Vec<T>, order: &[usize]) {
            if !order.is_empty() { *data = order.iter().map(|&i| data[i].clone()).collect(); }
        }
        if !vertices.is_empty() {
            let mut remap = vec![0; vertices.len()];
            for (new, &old) in vertices.iter().enumerate() { remap[old] = new; }
            reorder(&mut self.positions, vertices);
            reorder(&mut self.attrs.vertex_weights, if self.attrs.vertex_group_names.is_empty() { &[] } else { vertices });
            for shape in &mut self.attrs.shape_keys { reorder(&mut shape.deltas, vertices); }
            for attr in &mut self.attrs.point_attrs { reorder(&mut attr.values, vertices); }
            for edge in &mut self.edges { *edge = edge.map(|i| remap[i]); }
            for c in self.faces.iter_mut().flat_map(|f| &mut f.corners) { c.vertex = remap[c.vertex]; }
            self.attrs.remap_edges(&remap);
        }
        reorder(&mut self.edges, edges);
        reorder(&mut self.faces, faces);
        for attr in &mut self.attrs.face_attrs { reorder(&mut attr.values, faces); }
        for attr in &mut self.attrs.corner_attrs { reorder(&mut attr.values, faces); }
    }

    /// Collapse every corner layer that interpolates: UVs and colors.
    pub(super) fn collapse_corner_data(&mut self, collapsed: &BTreeSet<[usize;2]>) {
        let mut uv: Vec<Vec<_>>=self.faces.iter().map(|f|f.corners.iter().map(|c|[c.uv.x,c.uv.y,0.,0.]).collect()).collect();
        collapse_layer(&self.faces,&mut uv,collapsed);
        for (f,uv) in self.faces.iter_mut().zip(uv) {
            for (c,p) in f.corners.iter_mut().zip(uv) {c.uv=Vec2::new(p[0],p[1]);}
        }
        for layer in &mut self.attrs.corner_attrs {
            let wide=|value:&AttrElem|match *value {
                AttrElem::Float2([x,y])=>[x,y,0.,0.],
                AttrElem::ColorFloat(v)=>v,
                AttrElem::ColorByte(v)=>v.map(f32::from),
                _=>[0.;4],
            };
            if !matches!(layer.default,AttrElem::Float2(_)|AttrElem::ColorFloat(_)|AttrElem::ColorByte(_)) {continue}
            let mut values:Vec<Vec<_>>=layer.values.iter().map(|f|f.iter().map(wide).collect()).collect();
            collapse_layer(&self.faces,&mut values,collapsed);
            for (f,row) in layer.values.iter_mut().zip(values) {
                for (c,p) in f.iter_mut().zip(row) {
                    *c=match layer.default {
                        AttrElem::Float2(_)=>AttrElem::Float2([p[0],p[1]]),
                        AttrElem::ColorFloat(_)=>AttrElem::ColorFloat(p),
                        _=>AttrElem::ColorByte(p.map(|v|v as u8)),
                    };
                }
            }
        }
    }

    /// `mesh.edge_collapse`: `bmo_collapse` with `uvs`.
    pub fn collapse_selected_edges(&mut self, state: &EditSelection) -> anyhow::Result<bool> {
        let edges: Vec<usize>=state.domain_ids(1).collect();
        if edges.is_empty() { return Ok(false); }
        let collapsed: BTreeSet<_>=edges.iter().map(|&i|key(self.edges[i][0],self.edges[i][1])).collect();
        self.collapse_corner_data(&collapsed);
        let mut map: Vec<_> = (0..self.positions.len()).collect();
        self.collapse_islands(&edges,&mut map)?;
        let keep=map.iter().enumerate().map(|(i,&v)|i==v).collect();
        self.weld_map_with_wires(&map,keep,true);
        Ok(true)
    }

    /// `mesh.edge_rotate`: rotate the selected edges whose two faces are
    /// equally selected. `false` when there is none to try.
    pub fn rotate_selected_edges(&mut self, state: &EditSelection, ccw: bool, mode: u8) -> anyhow::Result<bool> {
        let uses=self.uses();
        let tagged:Vec<usize>=state.domain_ids(1).filter(|&i| {
            let [a,b]=self.edges[i];
            matches!(uses.get(&key(a,b)).map(Vec::as_slice),Some(&[(f,_),(g,_)]) if (state.flags[2][f]!=0)==(state.flags[2][g]!=0))
        }).collect();
        if tagged.is_empty() {return Ok(false);}
        // The edges to rotate are deselected first, one by one, as
        // `BM_edge_select_set` does: a vertex goes with its last selected edge,
        // or in vertex mode with any.
        let mut before=state.clone();
        let mut selected_uses=vec![0u32;self.positions.len()];
        for (i,&[a,b]) in self.edges.iter().enumerate() {
            if before.flags[1][i]!=0 {selected_uses[a]+=1;selected_uses[b]+=1;}
        }
        let mut old_keys=Vec::with_capacity(tagged.len());
        for &i in &tagged {
            let [a,b]=self.edges[i];
            old_keys.push(key(a,b));
            if before.hidden[1][i]!=0 {continue;}
            if std::mem::take(&mut before.flags[1][i])!=0 {selected_uses[a]-=1;selected_uses[b]-=1;}
            for v in [a,b] {
                if mode&1!=0||selected_uses[v]==0 {before.flags[0][v]=0;}
            }
        }
        before.attach(self);
        let result=self.apply_bm(crate::blend_bridge::BmEditOp::RotateEdges { edges: &tagged, ccw })?;
        let mut after=EditSelection::from_mesh(self);
        // A rotated edge is unhidden and selected; one that refused is selected again.
        for &i in &result.edges {
            after.hidden[1][i]=0;
        }
        let mut chosen=result.edges.clone();
        if chosen.len()<tagged.len() {
            let failed:FxHashSet<_>=old_keys.into_iter().collect();
            chosen.extend(self.edges.iter().enumerate()
                .filter_map(|(i,&[a,b])| failed.contains(&key(a,b)).then_some(i)));
        }
        for i in chosen {
            if after.hidden[1][i]!=0 {continue;}
            after.flags[1][i]=1;
            for v in self.edges[i] {
                if after.hidden[0][v]==0 {after.flags[0][v]=1;}
            }
        }
        after.flush_up(self,mode);
        after.attach(self);
        Ok(true)
    }


    /// Cut face fans at selected edges, or separate every incident face at selected vertices.
    pub fn split_edit_fans(&mut self, state: &EditSelection, vertices: bool) -> anyhow::Result<bool> {
        let [points, edges] = [self.positions.len(), self.edges.len()];
        let repack = self.normals_to_vectors()?.is_some();
        self.apply_bm(crate::blend_bridge::BmEditOp::SplitEdges { selection: state, vertices })?;
        if repack { self.normals_from_vectors(false)?; }
        Ok(self.positions.len() != points || self.edges.len() != edges)
    }

    pub(super) fn split_edit_fans_with_sources(
        &mut self,
        state: &EditSelection,
        vertices: bool,
        mut sources: Option<&mut Vec<usize>>,
    ) -> bool {
        let uses = self.uses();
        let edge_ids: BTreeMap<_, _> = self.edges.iter().enumerate()
            .map(|(i, &[a,b])| (key(a,b),i)).collect();
        let offsets: Vec<_> = std::iter::once(0).chain(self.faces.iter().scan(0, |n, f| {
            *n += f.corners.len();
            Some(*n)
        })).collect();
        let mut parent: Vec<_> = (0..offsets[self.faces.len()]).collect();
        fn root(parent: &mut [usize], mut i: usize) -> usize {
            while parent[i] != i {
                parent[i] = parent[parent[i]];
                i = parent[i];
            }
            i
        }
        for (edge, faces) in &uses {
            let cut = state.flags[1][edge_ids[edge]] != 0 && state.hidden[1][edge_ids[edge]] == 0;
            if !vertices && cut {continue;}
            for v in *edge {
                if vertices && state.flags[0][v] != 0 && state.hidden[0][v] == 0 {continue;}
                let mut corners = faces.iter().map(|&(f,l)| {
                    let face = &self.faces[f];
                    let l = if face.corners[l].vertex == v {l} else {(l+1)%face.corners.len()};
                    offsets[f]+l
                });
                if let Some(a) = corners.next() {
                    let a = root(&mut parent,a);
                    for b in corners {
                        let b = root(&mut parent,b);
                        parent[b]=a;
                    }
                }
            }
        }
        let n=self.positions.len();
        let mut fans=vec![Vec::new();n];
        let mut mapped=vec![usize::MAX;parent.len()];
        for (f,face) in self.faces.iter().enumerate() {
            for (l,c) in face.corners.iter().enumerate() {
                let r=root(&mut parent,offsets[f]+l);
                if mapped[r]==usize::MAX {
                    fans[c.vertex].push(r);
                    mapped[r]=c.vertex;
                }
            }
        }
        for (v,groups) in fans.into_iter().enumerate() {
            if state.flags[0][v]==0 || state.hidden[0][v]!=0 {continue;}
            if let Some((_,other))=groups.split_last() {
                for &r in other {
                    mapped[r] = self.add_copy(v, self.positions[v]);
                    if let Some(sources) = &mut sources { sources.push(v); }
                }
            }
        }
        if self.positions.len()==n {return false;}
        let original: Vec<_> = self.edges.iter().map(|&[a,b]|key(a,b)).collect();
        let mut extra=Vec::new();
        for (i,edge) in self.edges.iter_mut().enumerate() {
            let old=original[i];
            let Some(faces)=uses.get(&old) else{continue;};
            let mut new=Vec::new();
            for &(f,l) in faces {
                let face=&self.faces[f];
                let next=(l+1)%face.corners.len();
                let a=mapped[root(&mut parent,offsets[f]+l)];
                let b=mapped[root(&mut parent,offsets[f]+next)];
                let new_edge=if edge[0]==face.corners[l].vertex {[a,b]}else{[b,a]};
                if !new.contains(&new_edge){new.push(new_edge);}
            }
            *edge=new[0];
            extra.extend(new.into_iter().skip(1).map(|e|(i,e)));
        }
        for attr in &mut self.attrs.edge_attrs {
            let old=std::mem::take(&mut attr.values);
            for (i,&[a,b]) in self.edges.iter().enumerate().chain(extra.iter().map(|(i,edge)|(*i,edge))) {
                if let Some(&value)=old.get(&original[i]) {attr.values.insert(key(a,b),value);}
            }
        }
        self.edges.extend(extra.into_iter().map(|(_,edge)|edge));
        for (f,face) in self.faces.iter_mut().enumerate() {
            for (l,c) in face.corners.iter_mut().enumerate() {
                c.vertex=mapped[root(&mut parent,offsets[f]+l)];
            }
        }
        true
    }

    pub fn edit_edge_uses(&self) -> BTreeMap<[usize; 2], Vec<(usize, usize)>> { self.uses() }
}

/// `bmo_collapse_uvs`: the corners of one layer that hold the same value along
/// collapsed edges move to the center of their bounds.
fn collapse_layer(faces: &[super::Face], values: &mut [Vec<[f32; 4]>], collapsed: &BTreeSet<[usize;2]>) {
    let mut graph=BTreeMap::<(usize,[u32;4]),Vec<(usize,[u32;4])>>::new();
    for (face,row) in faces.iter().zip(values.iter()) {
        for (i,(a,b)) in face.pairs().enumerate() {
            if !collapsed.contains(&key(a.vertex,b.vertex)){continue}
            let x=(a.vertex,row[i].map(f32::to_bits));
            let y=(b.vertex,row[(i+1)%row.len()].map(f32::to_bits));
            graph.entry(x).or_default().push(y);
            graph.entry(y).or_default().push(x);
        }
    }
    let mut merged=BTreeMap::new();
    while let Some((seed,neighbors))=graph.pop_first() {
        let mut group=vec![seed];
        let mut stack=neighbors;
        let mut lo=seed.1.map(f32::from_bits);
        let mut hi=lo;
        while let Some(v)=stack.pop() {
            if let Some(neighbors)=graph.remove(&v) {
                group.push(v); stack.extend(neighbors);
                let p=v.1.map(f32::from_bits);
                lo=std::array::from_fn(|i|lo[i].min(p[i]));
                hi=std::array::from_fn(|i|hi[i].max(p[i]));
            }
        }
        let center: [f32;4]=std::array::from_fn(|i|lo[i]*0.5+hi[i]*0.5);
        for key in group {merged.insert(key,center);}
    }
    for (face,row) in faces.iter().zip(values) {
        for (c,p) in face.corners.iter().zip(row) {
            if let Some(&dest)=merged.get(&(c.vertex,p.map(f32::to_bits))) {*p=dest;}
        }
    }
}
