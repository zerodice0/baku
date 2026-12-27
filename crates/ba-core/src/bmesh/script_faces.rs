use super::{Corner, EditSelection, Face, Mesh, attrs::AttrElem, key};
use anyhow::{Result, ensure};
use rustc_hash::{FxHashMap,FxHashSet};
use std::collections::{BTreeMap, BTreeSet};

#[derive(Clone,Copy,Default)]
struct NetVisit {
    pass:usize,
    side:bool,
    prev:usize,
    face:Option<usize>,
    mixed:bool,
}

struct SliceNet {
    radial:Vec<Vec<usize>>,
    lookup:FxHashMap<super::Edge,usize>,
    incident:Vec<Vec<usize>>,
    boundary:Vec<bool>,
    uses:Vec<(usize,Option<usize>)>,
    visits:Vec<NetVisit>,
    pass:usize,
}

impl SliceNet {
    fn usable(&self,e:usize)->bool {self.boundary[e] && self.uses[e].0<2}

    fn walk(&self,mut v:usize,out:&mut Vec<usize>){
        let side=self.visits[v].side;
        loop{
            out.push(v);
            v=self.visits[v].prev;
            if self.visits[v].side!=side {break;}
        }
    }

    fn path(&mut self,mesh:&Mesh,e:usize,budget:usize)->Option<(Vec<usize>,usize)> {
        self.pass+=1;
        let pass=self.pass;
        let [a,b]=mesh.edges[e];
        let face=self.uses[e].1;
        self.visits[a]=NetVisit{pass,side:false,prev:b,face,mixed:face.is_none()};
        self.visits[b]=NetVisit{pass,side:true,prev:a,face,mixed:face.is_none()};
        let mut frontier=vec![a,b];
        let mut next=Vec::new();
        let mut path=Vec::new();
        for cost in 0..budget{
            while let Some(mut v)=frontier.pop(){
                loop{
                    let old_size=next.len();
                    let mut neighbors=0;
                    let node=self.visits[v];
                    for &step in &self.radial[v]{
                        let [a,b]=mesh.edges[step];
                        let w=if v==a{b}else{a};
                        if w==node.prev{continue;}
                        neighbors+=1;
                        if !self.usable(step){continue;}
                        let other=self.visits[w];
                        if other.pass==pass {
                            if other.side==node.side || !(node.mixed || other.mixed){continue;}
                            path.clear();
                            self.walk(b,&mut path);
                            path.reverse();
                            self.walk(a,&mut path);
                            if path.len()<3{continue;}
                            let set=path.iter().copied().collect::<FxHashSet<_>>();
                            let overlap=path.iter().flat_map(|&v|&self.incident[v]).any(|&f|
                                mesh.faces[f].corners.iter().all(|c|set.contains(&c.vertex)));
                            if !overlap {return Some((path,cost));}
                        }else{
                            let face=self.uses[step].1;
                            self.visits[w]=NetVisit{pass,side:node.side,prev:v,face,
                                mixed:node.mixed || face.is_none() || face!=node.face};
                            next.push(w);
                        }
                    }
                    if neighbors!=1 || next.len()!=old_size+1{break;}
                    v=next.pop().unwrap();
                }
            }
            if next.is_empty(){self.boundary[e]=false;break;}
            std::mem::swap(&mut next,&mut frontier);
        }
        None
    }
}

#[derive(Clone, Copy)]
pub struct JoinTriangleLimits {
    pub face_angle: f32,
    pub shape_angle: f32,
    pub uv: bool,
    pub color: bool,
    pub seam: bool,
    pub sharp: bool,
    pub material: bool,
    pub deselect: bool,
    /// Weight of continuing the topology of neighbouring quads.
    pub topology: f32,
}

impl Mesh {
    /// `join_triangles` over the selected faces.
    pub fn join_edit_triangles(&mut self, s: &EditSelection, limits: JoinTriangleLimits) -> Result<()> {
        self.join_triangles_with_slots(s, limits, &[])
    }

    fn join_triangles_with_slots(
        &mut self, s: &EditSelection, limits: JoinTriangleLimits, vacant_faces: &[usize],
    ) -> Result<()> {
        let faces: Vec<usize> = (0..self.faces.len())
            .filter(|&f| s.flags[2][f] != 0 && s.hidden[2][f] == 0)
            .collect();
        if faces.is_empty() { return Ok(()); }
        let candidates = self.join_candidates(&faces, limits);
        let repack = self.normals_to_vectors()?.is_some();
        let joined = self.apply_bm(crate::blend_bridge::BmEditOp::JoinTriangles {
            faces: &faces,
            candidates: &candidates,
            topology_influence: limits.topology,
            tris_only: limits.deselect,
            vacant_faces,
        })?;
        if repack { self.normals_from_vectors(false)?; }
        if limits.deselect {
            let mut out = EditSelection::from_mesh(self);
            out.flags[2].fill(0);
            for f in joined.region {
                out.flags[2][f] = 1;
            }
            out.reconcile(self, 4);
            out.attach(self);
        }
        Ok(())
    }

    /// The edges between two of the triangles in `faces` that no delimit keeps apart.
    fn join_candidates(&self, faces: &[usize], limits: JoinTriangleLimits) -> Vec<usize> {
        use std::f32::consts::{FRAC_PI_2, PI};
        let mut input = vec![false; self.faces.len()];
        for &f in faces {
            input[f] = self.faces[f].corners.len() == 3;
        }
        let incidence = self.uses();
        let marked = |e, name| {
            self.attrs.edge_attrs.iter().find(|a| a.name == name).is_some_and(|a| a.values.get(&e) == Some(&AttrElem::Bool(true)))
        };
        let mut out = Vec::new();
        for (row, &[a, b]) in self.edges.iter().enumerate() {
            let edge = key(a, b);
            let Some(&[(f, j), (g, k)]) = incidence.get(&edge).map(Vec::as_slice) else { continue };
            let (left, right) = (&self.faces[f], &self.faces[g]);
            if !input[f] || !input[g]
                || limits.material && left.material != right.material
                || limits.seam && marked(edge, "uv_seam")
                || limits.sharp && marked(edge, "sharp_edge")
            {
                continue;
            }
            if limits.face_angle < PI {
                let x = left.area(&self.positions).normalize_or_zero();
                let y = right.area(&self.positions).normalize_or_zero();
                if x.dot(y) < limits.face_angle.cos() {
                    continue;
                }
            }
            // The corner of `right` on the same vertex as corner `j` of `left`, and on the next one.
            let start = left.corners[j].vertex;
            let (same, after) = if right.corners[k].vertex == start { (k, (k + 1) % 3) } else { ((k + 1) % 3, k) };
            if limits.shape_angle < PI {
                let quad = [
                    start,
                    right.corners[(k + 2) % 3].vertex,
                    left.corners[(j + 1) % 3].vertex,
                    left.corners[(j + 2) % 3].vertex,
                ]
                .map(|v| self.positions[v]);
                let side = [0, 1, 2, 3].map(|i| quad[i] - quad[(i + 1) % 4]);
                let turn = |i: usize| side[i].cross(side[(i + 1) % 4]);
                if turn(0).dot(turn(2)) < 0. || turn(1).dot(turn(3)) < 0. {
                    continue;
                }
                let unit = side.map(|v| v.normalize_or_zero());
                if (0..4).any(|i| (unit[i].angle_between(unit[(i + 1) % 4]) - FRAC_PI_2).abs() > limits.shape_angle) {
                    continue;
                }
            }
            let next = (j + 1) % 3;
            if limits.uv && (left.corners[j].uv != right.corners[same].uv || left.corners[next].uv != right.corners[after].uv) {
                continue;
            }
            let split = self.attrs.corner_attrs.iter().any(|layer| {
                let compared = match layer.default {
                    AttrElem::Float2(_) => limits.uv,
                    AttrElem::ColorFloat(_) | AttrElem::ColorByte(_) => limits.color,
                    _ => false,
                };
                compared && (layer.values[f][j] != layer.values[g][same] || layer.values[f][next] != layer.values[g][after])
            });
            if !split {
                out.push(row);
            }
        }
        out
    }

    pub fn fill_edit_holes(&mut self, s:&EditSelection, sides:usize)->Result<bool> {
        self.fill_hole_faces(s,sides)
    }

    pub fn fill_sculpt_slice(&mut self)->Result<()> {
        let n=self.faces.len();
        self.fill_edge_net(vec![true;self.edges.len()]);
        if self.faces.len()>n {
            self.triangulate(&serde_json::json!({"quad_method":"BEAUTY","ngon_method":"BEAUTY"}),
                &(n..self.faces.len()).collect())?;
        }
        if !self.faces.is_empty(){self.orient_islands(&(0..self.faces.len()).collect(),false)?;}
        Ok(())
    }

    fn fill_edge_net(&mut self, boundary: Vec<bool>) {
        let initial=self.uses();
        let mut net=SliceNet{
            radial:vec![Vec::new();self.positions.len()],
            lookup:FxHashMap::default(),
            incident:vec![Vec::new();self.positions.len()],
            boundary,
            uses:Vec::with_capacity(self.edges.len()),
            visits:vec![NetVisit::default();self.positions.len()],
            pass:0,
        };
        for (i,&[a,b]) in self.edges.iter().enumerate(){
            net.lookup.insert(key(a,b),i);
            let uses=initial.get(&key(a,b)).map_or(&[][..],Vec::as_slice);
            net.uses.push((uses.len(),uses.first().map(|&(f,_)|f)));
            net.radial[a].push(i);
            net.radial[b].push(i);
        }
        for (f,face) in self.faces.iter().enumerate(){
            for corner in &face.corners {net.incident[corner.vertex].push(f);}
        }
        let defaults=self.attrs.default_face();
        let edges_of=|ring:&[usize],lookup:&FxHashMap<super::Edge,usize>|{
            (0..ring.len()).map(|i|lookup[&key(ring[i],ring[(i+1)%ring.len()])]).collect::<Vec<_>>()
        };
        let mut pending=Vec::new();
        let mut start=0;
        loop{
            let edge=std::iter::from_fn(||pending.pop()).find(|&e|net.usable(e)).or_else(||{
                let e=(start..self.edges.len()).find(|&e|net.usable(e))?;
                start=e+1;
                Some(e)
            });
            let Some(edge)=edge else{break;};
            let Some((mut ring,mut cost))=net.path(self,edge,usize::MAX) else{continue;};
            for e in edges_of(&ring,&net.lookup) {
                if cost>0 && e!=edge && let Some((shorter,next_cost))=net.path(self,e,cost) {
                    ring=shorter;
                    cost=next_cost;
                }
            }
            let face=self.faces.len();
            for e in edges_of(&ring,&net.lookup){
                let (count,last)=&mut net.uses[e];
                *count+=1;
                *last=Some(face);
                if net.usable(e){pending.push(e);}
            }
            for &v in &ring{net.incident[v].push(face);}
            self.attrs.push_face(&defaults, &vec![Vec::new(); ring.len()]);
            self.faces.push(Face::new(ring));
        }
    }

    /// Flood attributes into the new faces using the same radial loop order as BMesh.
    fn fill_edge_net_attributes(&mut self, first: usize) -> Result<()> {
        let uses = self.uses();
        let mut tagged = vec![true; self.faces.len() - first];
        let mut flipped = vec![false; tagged.len()];
        let mut queue = Vec::new();
        let mut next = Vec::new();
        let mut radial = Vec::with_capacity(tagged.len());
        for (f, face) in self.faces.iter().enumerate().skip(first) {
            let neighbors: Vec<_> = face.pairs().enumerate().map(|(i, (a, b))| {
                let pair = uses.get(&key(a.vertex,b.vertex)).and_then(|rows| rows.iter().copied().find(|&(g,_)| g != f));
                if pair.is_some_and(|(g,_)| g < first) { queue.push((f, i)); }
                pair
            }).collect();
            radial.push(neighbors);
        }
        while !queue.is_empty() {
            while let Some((f, start)) = queue.pop() {
                if !std::mem::replace(&mut tagged[f-first], false) { continue; }
                let (src, src_corner) = radial[f-first][start].unwrap();
                let corner = |g, k, n| if g >= first && flipped[g-first] { n-1-k } else { k };
                let n = self.faces[f].corners.len();
                let src_corner = corner(src, src_corner, self.faces[src].corners.len());
                let flip = self.faces[f].corners[start].vertex == self.faces[src].corners[src_corner].vertex;
                self.faces[f].smooth = self.faces[src].smooth;
                self.faces[f].material = self.faces[src].material;
                for a in &mut self.attrs.face_attrs { a.values[f] = a.values[src]; }
                let mut copied = vec![false; n];
                for (j, pair) in radial[f-first].iter().copied().enumerate() {
                    let Some((g, k)) = pair else { continue };
                    if g >= first && tagged[g-first] { continue; }
                    let src = &self.faces[g].corners;
                    let k = corner(g,k,src.len());
                    let kn = (k+1) % src.len();
                    let jn = (j+1) % n;
                    let is_forward = self.faces[f].corners[j].vertex == src[k].vertex;
                    for (to, from) in if is_forward { [(j,k),(jn,kn)] } else { [(j,kn),(jn,k)] } {
                        if std::mem::replace(&mut copied[to], true) { continue; }
                        self.faces[f].corners[to].uv = self.faces[g].corners[from].uv;
                        for a in &mut self.attrs.corner_attrs { a.values[f][to] = a.values[g][from]; }
                    }
                }
                for i in 1..n {
                    if let Some((g, j)) = radial[f-first][(start+i) % n]
                        && g >= first && tagged[g-first]
                    {
                        next.push((g,j));
                    }
                }
                if flip {
                    // The adjacency stays indexed in the creation winding.
                    flipped[f-first] = true;
                    self.faces[f].corners[1..].reverse();
                    for a in &mut self.attrs.corner_attrs { a.values[f][1..].reverse(); }
                }
            }
            std::mem::swap(&mut queue, &mut next);
        }
        let unassigned: BTreeSet<_> = tagged.into_iter().enumerate().filter_map(|(i, t)| t.then_some(first+i)).collect();
        if !unassigned.is_empty() { self.orient_islands(&unassigned, false)?; }
        Ok(())
    }

    fn fill_hole_faces(&mut self,s:&EditSelection,sides:usize)->Result<bool> {
        let mut boundary = vec![false; self.edges.len()];
        for e in s.domain_ids(1) { boundary[e] = true; }
        let orig=self.faces.len();
        self.fill_edge_net(boundary);
        if sides != 0 {
            let keep: Vec<_> = self.faces.iter().enumerate().map(|(f, face)|
                f < orig || face.corners.len() <= sides).collect();
            self.retain_faces(|f| keep[f]);
        }
        if self.faces.len()==orig {return Ok(false);}
        self.fill_edge_net_attributes(orig)?;
        let mut out=EditSelection::from_mesh(self);
        out.flags[2][orig..].fill(1);
        out.reconcile(self,7);
        out.attach(self);
        Ok(true)
    }

    pub fn hull_edit_points(&mut self,s:&EditSelection,delete_unused:bool,reuse:bool,make_holes:bool,join:Option<JoinTriangleLimits>)->Result<bool> {
        let ids:Vec<_>=s.domain_ids(0).collect();
        if ids.len()<3 {return Ok(false);}
        let input:Vec<_>=ids.iter().map(|&i|self.positions[i]).collect();
        let polygons=super::bullet_hull::hull_faces(&input);
        let tris:Vec<_>=polygons.iter().filter(|p|p.len()>2).flat_map(|p|p[1..].windows(2).map(|w|[ids[p[0]],ids[w[0]],ids[w[1]]])).collect();
        let final_edges:FxHashSet<_>=tris.iter().flat_map(|&[a,b,c]|[key(a,b),key(b,c),key(c,a)]).collect();
        let used:FxHashSet<_>=tris.iter().flatten().copied().collect();
        let old_faces=self.faces.len();
        let old_edges=self.edges.len();
        let incidence=self.uses();
        let mut by_vertex=rustc_hash::FxHashMap::<usize,Vec<usize>>::default();
        for (i,f) in self.faces.iter().enumerate() {
            if f.corners.iter().all(|c|used.contains(&c.vertex)) {
                for c in &f.corners {by_vertex.entry(c.vertex).or_default().push(i);}
            }
        }
        let mut hole=vec![false;old_faces];
        let mut geometry=vec![false;old_faces];
        let mut new_edges=FxHashSet::default();
        let mut add=Vec::new();
        let mut added=FxHashSet::default();
        for [a,b,c] in tris {
            let candidates=by_vertex.get(&a).map_or(&[][..],Vec::as_slice);
            let mut existing=false;
            for &i in candidates {
                let f=&self.faces[i];
                if ![b,c].into_iter().all(|v|f.corners.iter().any(|c|c.vertex==v)) {continue;}
                if reuse && f.pairs().all(|(a,b)|final_edges.contains(&key(a.vertex,b.vertex))) {
                    hole[i]=true;
                    existing=true;
                }else if f.corners.len()==3 {
                    geometry[i]=true;
                    existing=true;
                }
            }
            // Bullet lists both sides of a flat hull; the second finds the first's face.
            let mut sorted=[a,b,c];
            sorted.sort_unstable();
            if !existing && added.insert(sorted) {
                add.push([a,b,c]);
                new_edges.extend([key(a,b),key(b,c),key(c,a)]);
            }
        }
        let mut holes=hole.clone();
        if make_holes {
            for (i,hole) in holes.iter_mut().enumerate() {
                *hole &= s.flags[2][i]!=0&&self.faces[i].pairs().all(|(a,b)|incidence[&key(a.vertex,b.vertex)].len()!=1);
            }
        }else{holes.fill(false);}
        let mut keep_verts=vec![true;self.positions.len()];
        if delete_unused {
            for &v in &ids {keep_verts[v]=used.contains(&v);}
            for (i,e) in self.edges.iter().enumerate() {
                if s.flags[1][i]==0 {for &v in e {keep_verts[v]=true;}}
            }
            for (f,face) in self.faces.iter().enumerate() {
                if s.flags[2][f]==0 {for c in &face.corners {keep_verts[c.vertex]=true;}}
            }
        }
        for [a,b,c] in add {
            let edges=[key(a,b),key(b,c),key(c,a)];
            let example=edges.into_iter().find_map(|key|incidence.get(&key)?.last().map(|&(f,_)|f));
            let mut face=Face::new([a,b,c]);
            let attrs=if let Some(f)=example {
                face.material=self.faces[f].material;
                face.smooth=self.faces[f].smooth;
                self.attrs.capture_face(f)
            }else{self.attrs.default_face()};
            let rows:Vec<_>=face.corners.iter_mut().enumerate().map(|(i,corner)| {
                let v=corner.vertex;
                if let Some((f,j))=[edges[i],edges[(i+2)%3]].into_iter().find_map(|key| {
                    let &(f,j)=incidence.get(&key)?.last()?;
                    let row=&self.faces[f].corners;
                    Some((f,if row[j].vertex==v {j}else{(j+1)%row.len()}))
                }) {
                    corner.uv=self.faces[f].corners[j].uv;
                    self.attrs.corner_attrs.iter().map(|a|a.values[f][j]).collect()
                }else{self.attrs.default_corner()}
            }).collect();
            self.attrs.push_face(&attrs,&rows);
            self.faces.push(face);
            geometry.push(true);
        }
        let keep_faces:Vec<_>=self.faces.iter().enumerate().map(|(i,f)|i>=old_faces
            ||(!holes[i]&&(!delete_unused||s.flags[2][i]==0||hole[i]||geometry[i])
                &&f.corners.iter().all(|c|keep_verts[c.vertex]))).collect();
        let mut out=EditSelection::from_mesh(self);
        for (i,&flag) in geometry.iter().enumerate() {if flag {out.flags[2][i]=1;}}
        let mut hull_selection=if join.is_some() {geometry.iter().zip(&keep_faces).filter_map(|(&h,&keep)|keep.then_some(i32::from(h))).collect()}else{Vec::new()};
        out.attach(self);
        self.retain_faces(|i|keep_faces[i]);
        self.retain_edges(|i,[a,b]| {
            if i>=old_edges {return true;}
            if !keep_verts[a]||!keep_verts[b] {return false;}
            let edge=key(a,b);
            let radial=incidence.get(&edge).map_or(&[][..],Vec::as_slice);
            if make_holes&&s.flags[1][i]!=0&&!new_edges.contains(&edge)
                &&!radial.is_empty()&&radial.iter().all(|&(f,_)|holes[f]) {return false;}
            !delete_unused||s.flags[1][i]==0||final_edges.contains(&edge)||radial.iter().any(|&(f,_)|s.flags[2][f]==0)
        });
        self.rebuild(&FxHashSet::default());
        self.remove_unused(keep_verts);
        let mut out=EditSelection::from_mesh(self);
        out.reconcile(self,7);
        out.attach(self);
        if let Some(limits)=join {
            std::mem::swap(&mut out.flags[2],&mut hull_selection);
            // The join is another BMesh op, not another BMesh conversion. Its
            // first quads can occupy slots freed when the hull removed faces.
            let vacant_faces: Vec<_> = [false, true].into_iter().flat_map(|hole| {
                keep_faces[..old_faces].iter().zip(&holes).enumerate()
                    .filter_map(move |(i, (&keep, &is_hole))| (!keep && is_hole == hole).then_some(i))
            }).collect();
            self.join_triangles_with_slots(&out,limits,&vacant_faces)?;
        }
        Ok(true)
    }

    pub fn delete_edit_loop(&mut self,s:&EditSelection,split:bool)->Result<bool> {
        let edges:Vec<_>=s.domain_ids(1).collect();
        if edges.is_empty() {return Ok(false);}
        // Faces beside the loop stay selected through the dissolve.
        let selected:FxHashSet<_>=edges.iter().map(|&i| {let [a,b]=self.edges[i];key(a,b)}).collect();
        let beside:FxHashSet<usize>=self.faces.iter().enumerate()
            .filter(|(_,f)|f.pairs().any(|(a,b)|selected.contains(&key(a.vertex,b.vertex))))
            .map(|(i,_)|i).collect();
        let result=self.apply_bm(crate::blend_bridge::BmEditOp::DissolveEdges {
            edges:&edges,use_verts:true,face_split:split,angle:std::f32::consts::PI,preserve_quads:false,
        })?;
        let mut out=EditSelection::from_mesh(self);
        for (i,source) in result.face_source.iter().enumerate() {
            if source.is_some_and(|f|beside.contains(&f)) && out.hidden[2][i]==0 {
                out.flags[2][i]=1;
                for c in &self.faces[i].corners {out.flags[0][c.vertex]=1;}
            }
        }
        out.reconcile(self,1);
        out.attach(self);
        Ok(true)
    }

    pub(super) fn split_edit_ngon(&mut self, f:usize, parts:&[Vec<usize>])->BTreeSet<[usize;2]> {
        let face=self.faces[f].clone();
        let old=self.face_edges();
        let rows=self.attrs.capture_face_corners(f,face.corners.len());
        let data=self.attrs.capture_face(f);
        for (i,part) in parts.iter().enumerate() {
            let child=face.child(part.iter().map(|&j|face.corners[j]).collect::<Vec<_>>());
            let layer_rows=part.iter().map(|&j|rows[j].clone()).collect::<Vec<_>>();
            if i==0 {
                self.faces[f]=child;
                for (layer,a) in self.attrs.corner_attrs.iter_mut().enumerate() {
                    a.values[f]=layer_rows.iter().map(|row|row[layer]).collect();
                }
            } else {
                self.faces.push(child);
                self.attrs.push_face(&data,&layer_rows);
            }
        }
        self.rebuild(&old);
        self.face_edges().difference(&old).copied().collect()
    }
}
