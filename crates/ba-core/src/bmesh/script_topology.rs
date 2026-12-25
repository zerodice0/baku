use super::{Corner, EditSelection, Mesh, attrs::AttrElem, key};
use glam::{Vec2, Vec3};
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

    /// `mesh.poke` appends the new triangles in loop order and removes the original polygons.
    pub fn poke_selected_faces(&mut self, state: &EditSelection, center_mode: &str, offset: f32, relative: bool) -> bool {
        let ids: BTreeSet<_> = state.domain_ids(2).collect();
        if ids.is_empty() { return false; }
        let previous_faces = self.faces.len();
        for &i in &ids {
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
                self.edges.push([face.corners[j].vertex, added]);
                self.faces.push(face.child([face.corners[j], face.corners[next], Corner { vertex: added, uv }]));
                self.attrs.push_face(&data, &[corners[j].clone(), corners[next].clone(), mean.clone()]);
            }
        }
        self.retain_faces(|i| i >= previous_faces || !ids.contains(&i));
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
        // Surviving isolated points are deselected by the delete-loose selection flush.
        let loose=self.loose();
        if let Some(sel)=self.attrs.point_attrs.iter_mut().find(|a|a.name==".select_vert") {
            for (i,on) in loose.into_iter().enumerate() {
                if on {sel.values[i]=AttrElem::Bool(false);}
            }
        }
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

    pub fn collapse_selected_edges(&mut self, state: &EditSelection) -> bool {
        fn root(map: &mut [usize], mut i: usize) -> usize {
            while map[i] != i { map[i]=map[map[i]]; i=map[i]; }
            i
        }
        let mut map: Vec<_> = (0..self.positions.len()).collect();
        let mut any=false;
        for i in state.domain_ids(1) {
            let [a,b]=self.edges[i];
            let (a,b)=(root(&mut map,a),root(&mut map,b));
            map[a.max(b)]=a.min(b);
            any=true;
        }
        if !any { return false; }
        for i in 0..map.len() { map[i]=root(&mut map,i); }
        let mut components=vec![Vec::new();map.len()];
        for i in state.domain_ids(1) {
            let [a,b]=self.edges[i];
            components[map[a]].extend([a,b]);
        }
        for (i,group) in components.into_iter().enumerate().filter(|(_,g)|g.len()>1) {
            self.positions[i]=group.iter().map(|&v|self.positions[v]).sum::<Vec3>() / group.len() as f32;
            self.attrs.blend_vert_into(i,&group.into_iter().map(|v|(v,1.)).collect::<Vec<_>>());
        }
        let collapsed: BTreeSet<_>=state.domain_ids(1).map(|i|key(self.edges[i][0],self.edges[i][1])).collect();
        let mut uv: Vec<Vec<_>>=self.faces.iter().map(|f|f.corners.iter().map(|c|c.uv).collect()).collect();
        collapse_uvs(&self.faces,&mut uv,&collapsed);
        for (f,uv) in self.faces.iter_mut().zip(uv) {
            for (c,p) in f.corners.iter_mut().zip(uv) {c.uv=p;}
        }
        for layer in &mut self.attrs.corner_attrs {
            if !matches!(layer.default,AttrElem::Float2(_)){continue}
            let mut uv:Vec<Vec<_>>=layer.values.iter().map(|f|f.iter().map(|v|match v {
                AttrElem::Float2(p)=>Vec2::from_array(*p),_=>Vec2::ZERO
            }).collect()).collect();
            collapse_uvs(&self.faces,&mut uv,&collapsed);
            for (f,uv) in layer.values.iter_mut().zip(uv) {
                for (c,p) in f.iter_mut().zip(uv) {*c=AttrElem::Float2(p.to_array());}
            }
        }
        let keep=map.iter().enumerate().map(|(i,&v)|i==v).collect();
        self.weld_map_with_wires(&map,keep,true);
        true
    }

    pub fn rotate_selected_edges(&mut self, state: &EditSelection, ccw: bool) -> anyhow::Result<bool> {
        let uses=self.uses();
        let mut deleted_faces=BTreeSet::new();
        let mut deleted_edges=BTreeSet::new();
        let mut new_edges=BTreeSet::new();
        for i in state.domain_ids(1) {
            let [a,b]=self.edges[i];
            let old=key(a,b);
            let Some(&[(first,x),(second,y)])=uses.get(&old).map(Vec::as_slice) else {continue};
            if deleted_faces.contains(&first) || deleted_faces.contains(&second) {
                anyhow::bail!("'use_ccw={ccw}' is not supported for adjacent selected rotations sharing a face");
            }
            let af=self.faces[first].clone();
            let bf=self.faces[second].clone();
            let (an,bn)=(af.corners.len(),bf.corners.len());
            if af.corners[x].vertex==bf.corners[y].vertex {continue;}
            // Follow the outer boundary, skipping the old diagonal.
            let mut boundary:Vec<_>=(1..an).map(|j|(first,(x+j)%an)).collect();
            boundary.push((second,(y+1)%bn));
            boundary.extend((2..bn).map(|j|(second,(y+j)%bn)));
            let (start,end)=if ccw {(1,an)}else{(an-2,an+bn-3)};
            let at=|j:usize| {let (f,c)=boundary[j]; self.faces[f].corners[c].vertex};
            let (va,vb)=(at(start),at(end));
            let diagonal=key(va,vb);
            if va==vb || uses.contains_key(&diagonal) || self.edges.iter().any(|&[a,b]|key(a,b)==diagonal) {continue}
            let mut a=(start..=end).collect::<Vec<_>>();
            let mut b=(end..boundary.len()).chain(0..=start).collect::<Vec<_>>();
            a.rotate_left(1);
            if !ccw { b.rotate_right(1); }
            let parts=if ccw {[b,a]}else{[a,b]};
            let (ad,bd)=(self.attrs.capture_face(first),self.attrs.capture_face(second));
            let (ac,bc)=(self.attrs.capture_face_corners(first,an),self.attrs.capture_face_corners(second,bn));
            for (part,base,data) in [(&parts[0],&bf,&bd),(&parts[1],&af,&ad)] {
                let mut corners=Vec::new();
                let mut rows=Vec::new();
                for &j in part {
                    let (f,c)=boundary[j];
                    if f==first {corners.push(af.corners[c]); rows.push(ac[c].clone());}
                    else {corners.push(bf.corners[c]); rows.push(bc[c].clone());}
                }
                self.faces.push(base.child(corners));
                self.attrs.push_face(data,&rows);
            }
            self.edges.push([vb,va]);
            for attr in &mut self.attrs.edge_attrs {
                if let Some(&v)=attr.values.get(&old) {attr.values.insert(diagonal,v);}
            }
            deleted_faces.extend([first,second]);
            deleted_edges.insert(old);
            new_edges.insert(diagonal);
        }
        if new_edges.is_empty() {return Ok(false)}
        self.retain_faces(|i|!deleted_faces.contains(&i));
        self.retain_edges(|_,edge|!deleted_edges.contains(&edge));
        let mut after=EditSelection::from_mesh(self);
        after.reconcile(self,2);
        after.attach(self);
        Ok(true)
    }

    pub fn connect_selected_vertices(&mut self, state: &EditSelection) -> anyhow::Result<bool> {
        let usage=self.uses();
        let original=self.faces.len();
        let mut changed=false;
        let mut edges:BTreeSet<_>=self.edges.iter().map(|&[a,b]|key(a,b)).collect();
        let mut added=BTreeSet::new();
        for i in 0..original {
            if state.hidden[2][i]!=0 {continue}
            let face=self.faces[i].clone();
            let n=face.corners.len();
            let selected:Vec<_>=face.corners.iter().enumerate().filter_map(|(j,c)|
                (state.flags[0][c.vertex]!=0 && state.hidden[0][c.vertex]==0).then_some(j)).collect();
            if selected.len()<2 || selected.len()==n {continue}
            let mut polygon:Vec<_>=(0..n).collect();
            let data=self.attrs.capture_face(i);
            let rows=self.attrs.capture_face_corners(i,n);
            for (&a,&b) in selected.iter().zip(selected.iter().cycle().skip(1)) {
                let diagonal=key(face.corners[a].vertex,face.corners[b].vertex);
                if edges.contains(&diagonal) || usage.contains_key(&diagonal) {continue}
                let (Some(a),Some(b))=(polygon.iter().position(|&j|j==a),polygon.iter().position(|&j|j==b))else{continue};
                let (a,b)=(a.min(b),a.max(b));
                if b-a<=1 || b-a==polygon.len()-1 {continue}
                let new=polygon[a..=b].to_vec();
                polygon.drain(a+1..b);
                self.faces.push(face.child(new.iter().map(|&j|face.corners[j]).collect::<Vec<_>>()));
                self.attrs.push_face(&data,&new.iter().map(|&j|rows[j].clone()).collect::<Vec<_>>());
                self.edges.push(diagonal);
                edges.insert(diagonal); added.insert(diagonal);
                changed=true;
            }
            if polygon.len()!=n {
                self.faces[i]=face.child(polygon.iter().map(|&j|face.corners[j]).collect::<Vec<_>>());
                for (a,attr) in self.attrs.corner_attrs.iter_mut().enumerate() {
                    attr.values[i]=polygon.iter().map(|&j|rows[j][a]).collect();
                }
            }
        }
        if changed {
            let mut after=EditSelection::from_mesh(self);
            for (i,&[a,b]) in self.edges.iter().enumerate() {if added.contains(&key(a,b)) {after.flags[1][i]=1;}}
            after.reconcile(self,1);
            after.attach(self);
        }
        Ok(changed)
    }

    /// Cut face fans at selected edges, or separate every incident face at selected vertices.
    pub fn split_edit_fans(&mut self, state: &EditSelection, vertices: bool) -> bool {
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
                for &r in other {mapped[r]=self.add_copy(v,self.positions[v]);}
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

fn collapse_uvs(faces: &[super::Face], uv: &mut [Vec<Vec2>], collapsed: &BTreeSet<[usize;2]>) {
    let mut graph=BTreeMap::<(usize,[u32;2]),Vec<(usize,[u32;2])>>::new();
    for (face,uv) in faces.iter().zip(uv.iter()) {
        for (i,(a,b)) in face.pairs().enumerate() {
            if !collapsed.contains(&key(a.vertex,b.vertex)){continue}
            let x=(a.vertex,uv[i].to_array().map(f32::to_bits));
            let y=(b.vertex,uv[(i+1)%uv.len()].to_array().map(f32::to_bits));
            graph.entry(x).or_default().push(y);
            graph.entry(y).or_default().push(x);
        }
    }
    let mut positions=BTreeMap::new();
    while let Some((seed,neighbors))=graph.pop_first() {
        let mut group=vec![seed];
        let mut stack=neighbors;
        let (mut lo,mut hi)=(Vec2::from_array(seed.1.map(f32::from_bits)),Vec2::from_array(seed.1.map(f32::from_bits)));
        while let Some(v)=stack.pop() {
            if let Some(neighbors)=graph.remove(&v) {
                group.push(v); stack.extend(neighbors);
                let p=Vec2::from_array(v.1.map(f32::from_bits));
                lo=lo.min(p);hi=hi.max(p);
            }
        }
        for key in group {positions.insert(key,(lo+hi)*0.5);}
    }
    for (face,uv) in faces.iter().zip(uv) {
        for (c,p) in face.corners.iter().zip(uv) {
            if let Some(&dest)=positions.get(&(c.vertex,p.to_array().map(f32::to_bits))) {*p=dest;}
        }
    }
}
