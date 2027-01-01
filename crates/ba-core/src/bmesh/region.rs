use super::*;

fn inset_weights(c: &[Corner], i: usize, positions: &[Vec3], delta: Vec3) -> (f32, f32) {
    let b = c[i];
    let a = c[(i + c.len() - 1) % c.len()];
    let d = c[(i + 1) % c.len()];
    let x = positions[a.vertex] - positions[b.vertex];
    let y = positions[d.vertex] - positions[b.vertex];
    let n = x.cross(y);
    let n2 = n.length_squared();
    if n2 == 0. {
        return (0.0, 0.0);
    }
    (delta.cross(y).dot(n) / n2, x.cross(delta).dot(n) / n2)
}

fn inset_uv(c: &[Corner], i: usize, positions: &[Vec3], delta: Vec3) -> Vec2 {
    let b = c[i];
    let a = c[(i + c.len() - 1) % c.len()];
    let d = c[(i + 1) % c.len()];
    let (w1, w2) = inset_weights(c, i, positions, delta);
    b.uv + (a.uv - b.uv) * w1 + (d.uv - b.uv) * w2
}

fn miter(v: Vec3, even: bool) -> Vec3 {
    if even && v.length_squared() > 1e-8 {
        v / v.length_squared()
    } else {
        v.normalize_or_zero()
    }
}

fn inset_shell(cosine: f32) -> f32 {
    let cosine = cosine.abs();
    if cosine < 1e-8 { 1. } else { cosine.recip() }
}
#[derive(Clone, Copy)]
struct InsetBoundary {
    inner: usize,
    outer: usize,
    face: usize,
    corner: usize,
    vertices: [usize; 2],
    length: f32,
    normal: Vec3,
}

#[derive(Clone, Copy)]
struct InsetRimCorner {
    wall: usize,
    inner: usize,
    outer: usize,
    source: (usize,usize),
}

fn inset_data_equal(a: attrs::AttrElem,b: attrs::AttrElem) -> bool {
    use attrs::AttrElem::*;
    match (a,b) {
        (Float2(a),Float2(b))=>(Vec2::from_array(a)-Vec2::from_array(b)).length_squared()<1e-5,
        (ColorFloat(a),ColorFloat(b))=>a.into_iter().zip(b).map(|(x,y)|(x-y)*(x-y)).sum::<f32>()<0.001,
        (ColorByte(a),ColorByte(b))=>a==b,
        _=>false,
    }
}

fn inset_data_mix(a: attrs::AttrElem,b: attrs::AttrElem) -> attrs::AttrElem {
    use attrs::AttrElem::*;
    match (a,b) {
        (ColorFloat(a),ColorFloat(b)) if b[3]!=0.=>{
            ColorFloat(std::array::from_fn(|i| (a[i]+((1.-b[3])*a[i]+b[i]))*0.5))
        }
        (ColorByte(a),ColorByte(b)) if b[3]!=0=>{
            let a=a.map(u32::from);
            let b=b.map(u32::from);
            let divide=|x:u32,y:u32|(x+y/2)/y;
            let alpha=(255-b[3])*a[3]+b[3]*255;
            let mix_alpha=divide(alpha,255);
            let w=[128*a[3],127*mix_alpha];
            ColorByte(std::array::from_fn(|i| if i==3 {divide(w[0]+w[1],255) as u8}else{
                let mixed=divide((255-b[3])*a[3]*a[i]+b[3]*255*b[i],alpha);
                divide(w[0]*a[i]+w[1]*mixed,w[0]+w[1]) as u8
            }))
        }
        (ColorFloat(_),ColorFloat(_))|(ColorByte(_),ColorByte(_))=>a,
        _=>attrs::AttrElem::lerp(a,b,0.5,false),
    }
}

fn inset_join_rim(
    faces:&mut [Face], layers:&mut [attrs::CornerDomainAttr], inside:&[bool],
    a:InsetRimCorner,b:InsetRimCorner, incident:&[(usize,usize)],
) {
    if a.source.0==b.source.0 {return;}
    let v=faces[a.wall].corners[a.inner].vertex;
    let [af,bf]=[a.source.0,b.source.0];
    let [ai,bi]=[a.source.1,b.source.1];
    let adjacent=|f:usize,c:usize| {
        let row=&faces[f].corners;
        [row[(c+1)%row.len()].vertex,row[(c+row.len()-1)%row.len()].vertex]
    };
    let [an,ap]=adjacent(af,ai);
    let [bn,bp]=adjacent(bf,bi);
    let spread=an!=bp&&ap!=bn;
    let other=||incident.iter().copied().filter(|&(f,i)| {
        inside[f]&&(f,i)!=a.source&&(f,i)!=b.source
    });
    let uv_eq=|x:Vec2,y:Vec2|(x-y).length_squared()<1e-5;
    if uv_eq(faces[a.wall].corners[a.outer].uv,faces[b.wall].corners[b.outer].uv) {
        let au=faces[a.wall].corners[a.inner].uv;
        let bu=faces[b.wall].corners[b.inner].uv;
        let uv=faces[af].corners[ai].uv.lerp(faces[bf].corners[bi].uv,0.5);
        if spread {
            for (f,i) in other() {
                let c=&mut faces[f].corners[i];
                if c.vertex==v&&(uv_eq(c.uv,au)||uv_eq(c.uv,bu)) {c.uv=uv;}
            }
        }
        for (f,i) in [a.source,b.source,(a.wall,a.inner),(b.wall,b.inner)] {faces[f].corners[i].uv=uv;}
    }
    for layer in layers {
        let rows=&mut layer.values;
        if !inset_data_equal(rows[a.wall][a.outer],rows[b.wall][b.outer]) {continue;}
        let au=rows[a.wall][a.inner];
        let bu=rows[b.wall][b.inner];
        let x=inset_data_mix(rows[af][ai],rows[bf][bi]);
        if spread {
            for (f,i) in other() {
                if faces[f].corners[i].vertex==v&&(inset_data_equal(rows[f][i],au)||inset_data_equal(rows[f][i],bu)) {
                    rows[f][i]=x;
                }
            }
        }
        for (f,i) in [a.source,b.source,(a.wall,a.inner),(b.wall,b.inner)] {rows[f][i]=x;}
    }
}

fn inset_corner_angle(face: &Face, corner: usize, positions: &[Vec3]) -> f32 {
    let n=face.corners.len();
    let center=positions[face.corners[corner].vertex];
    let a=positions[face.corners[(corner+n-1)%n].vertex]-center;
    let b=positions[face.corners[(corner+1)%n].vertex]-center;
    if a.length_squared()==0.||b.length_squared()==0. {0.}else{a.angle_between(b)}
}

fn inset_depth_lengths(
    positions: &FxHashSet<usize>, edge_lengths: impl Iterator<Item=(Edge,f32)>,
    edges: impl Iterator<Item=Edge>,
) -> FxHashMap<usize,f32> {
    let mut sums=FxHashMap::<usize,(f32,usize)>::default();
    for ([a,b],length) in edge_lengths {
        for v in [a,b] {
            if positions.contains(&v) {
                let row=sums.entry(v).or_default();
                row.0+=length;
                row.1+=1;
            }
        }
    }
    let mut lengths=FxHashMap::default();
    let mut frontier=Vec::new();
    for (v,(total,count)) in sums.drain() {
        lengths.insert(v,total/count as f32);
        frontier.push(v);
    }
    if frontier.is_empty()||lengths.len()==positions.len() {return lengths;}
    let mut neighbors=FxHashMap::<usize,Vec<usize>>::default();
    for [a,b] in edges {
        if positions.contains(&a)&&positions.contains(&b) {
            neighbors.entry(a).or_default().push(b);
            neighbors.entry(b).or_default().push(a);
        }
    }
    frontier.sort_unstable();
    while !frontier.is_empty() {
        for v in frontier.drain(..) {
            for &u in neighbors.get(&v).into_iter().flatten() {
                if !lengths.contains_key(&u) {
                    let row=sums.entry(u).or_default();
                    row.0+=lengths[&v];
                    row.1+=1;
                }
            }
        }
        for (v,(total,count)) in sums.drain() {
            lengths.insert(v,total/count as f32);
            frontier.push(v);
        }
        frontier.sort_unstable();
    }
    lengths
}

fn fan_root(parents: &mut [usize], mut at: usize) -> usize {
    while parents[at] != at {
        parents[at] = parents[parents[at]];
        at = parents[at];
    }
    at
}

impl Mesh {
    /// Repeat extrusion on the same authored cage and serialize only its final state.
    pub fn extrude_repeat_edit(&mut self, mut state: EditSelection, offset: Vec3, steps: usize)
        -> Result<Option<EditSelection>>
    {
        if steps==0 || state.domain_ids(0).next().is_none() {return Ok(None);}
        let op=serde_json::json!({"op":"extrude","blender_side_uv":true,"offset":offset.to_array()});
        let history=state.capture_history(self,false);
        let active=state.active_face.map(|f| {
            let index=self.attrs.face_attrs.len();
            let mut values=vec![attrs::AttrElem::Bool(false);self.faces.len()];
            values[f]=attrs::AttrElem::Bool(true);
            self.attrs.face_attrs.push(attrs::DomainAttr {name:String::new(),data_type:0,values});
            index
        });
        for _ in 0..steps {
            let (domain,ids)=[(Domain::Face,2),(Domain::Edge,1),(Domain::Vert,0)]
                .into_iter().find_map(|(d,i)| {
                    let mut selected=state.domain_ids(i).peekable();
                    selected.peek()?;
                    Some((d,selected.collect()))
                }).expect("extrusion output is selected");
            let selection=Selection {domain,ids};
            self.check_growth("extrude",&op,&selection)?;
            state.attach(self);
            let verts=self.positions.len();
            let edges=self.face_edges();
            let loose=self.loose();
            self.region(&op,&selection)?;
            self.rebuild(&edges);
            self.remove_unused(loose);
            state=EditSelection::from_mesh(self);
            if domain==Domain::Face {
                state.reconcile(self,4);
            } else {
                state.flags.iter_mut().for_each(|f|f.fill(0));
                state.flags[0][verts..].fill(1);
                state.reconcile(self,1);
            }
            if state.domain_ids(0).next().is_none() {break;}
        }
        state.remap_captured_history(self,history);
        if let Some(active)=active {
            let row=self.attrs.face_attrs.remove(active);
            let mut candidates=row.values.iter().enumerate().filter_map(|(i,v)|(*v==attrs::AttrElem::Bool(true)).then_some(i));
            state.active_face=candidates.clone().find(|&i|state.flags[2][i]!=0).or_else(||candidates.next());
        }
        self.validate()?;
        Ok(Some(state))
    }

    pub(super) fn region(&mut self, op: &Value, sel: &Selection) -> Result<()> {
        if op["op"] == "inset" {
            return if flag(op, "individual", false) {
                self.inset_edit_individual(op, &sel.ids)
            } else {
                self.inset_edit_region(op, &sel.ids)
            };
        }
        self.region_faces(op, sel, None, None)
    }

    pub(super) fn region_faces(
        &mut self,
        op: &Value,
        sel: &Selection,
        mut tops: Option<&mut Vec<usize>>,
        stock_keep_originals: Option<bool>,
    ) -> Result<()> {
        let delta = vector(op, "offset", Vec3::ZERO)?;
        let scale = number(op, "scale", 1.);
        if sel.domain != Domain::Face {
            let verts = if sel.domain == Domain::Vert {
                sel.ids.clone()
            } else {
                sel.ids.iter().flat_map(|&i| self.edges[i]).collect()
            };
            let center =
                verts.iter().map(|&i| self.positions[i]).sum::<Vec3>() / verts.len() as f32;
            let mut copies = BTreeMap::new();
            for v in verts {
                let new = self.add_copy(v, center + (self.positions[v] - center) * scale + delta);
                copies.insert(v, new);
                if sel.domain == Domain::Vert {
                    self.edges.push([v, new]);
                }
            }
            if sel.domain == Domain::Edge {
                let mut adj:FxHashMap<_,Option<((usize,usize,usize),usize)>>=FxHashMap::default();
                for &i in &sel.ids {
                    let [a,b]=self.edges[i];
                    let [u,v]=[copies[&a],copies[&b]];
                    self.edges.push([u,v]);
                    self.attrs.propagate_edge_split(key(a,b),&[u,v]);
                    adj.insert(key(a,b),None);
                }
                for (fi, f) in self.faces.iter().enumerate() {
                    let n=f.corners.len();
                    for (ci,(a,b)) in f.pairs().enumerate() {
                        if let Some(row)=adj.get_mut(&key(a.vertex,b.vertex)) {
                            let (_,last)=row.get_or_insert(((fi,ci,(ci+1)%n),a.vertex));
                            *last=a.vertex;
                        }
                    }
                }
                let mut connected=FxHashSet::default();
                let flip=flag(op,"use_normal_flip",false);
                let reverse = super::edit_topology::single_wire_bucket(sel.ids.len(), self.edges.len() - sel.ids.len())
                    && adj.values().all(Option::is_none);
                let mut order = sel.ids.iter();
                while let Some(&i) = if reverse { order.next_back() } else { order.next() } {
                    let [mut a, mut b] = self.edges[i];
                    let adjacent=adj[&key(a,b)];
                    if adjacent.is_none_or(|(_,last)|last==a)!=flip {
                        std::mem::swap(&mut a,&mut b);
                    }
                    if connected.insert(a) {self.edges.push([copies[&a],a]);}
                    if connected.insert(b) {self.edges.push([b,copies[&b]]);}
                    let adj_info=adjacent.map(|(first,_)|first);
                    if let Some((fi, ci, ni)) = adj_info {
                        let f_ref = &self.faces[fi];
                        let (ca, cb) = if f_ref.corners[ci].vertex == a {
                            (f_ref.corners[ci], f_ref.corners[ni])
                        } else {
                            (f_ref.corners[ni], f_ref.corners[ci])
                        };
                        let quad = Face {
                            corners: vec![
                                Corner { vertex: a, uv: ca.uv },
                                Corner { vertex: b, uv: cb.uv },
                                Corner { vertex: copies[&b], uv: cb.uv },
                                Corner { vertex: copies[&a], uv: ca.uv },
                            ],
                            material: f_ref.material,
                            smooth: f_ref.smooth,
                        };
                        let f_attr = self.attrs.capture_face(fi);
                        let fc = self.attrs.capture_face_corners(fi, f_ref.corners.len());
                        let (ea, eb) = if f_ref.corners[ci].vertex == a {
                            (fc[ci].clone(), fc[ni].clone())
                        } else {
                            (fc[ni].clone(), fc[ci].clone())
                        };
                        self.faces.push(quad);
                        self.attrs.push_face(&f_attr, &[ea.clone(), eb.clone(), eb, ea]);
                    } else {
                        self.faces.push(Face::new([a,b,copies[&b],copies[&a]]));
                        let df = self.attrs.default_face();
                        let dc = self.attrs.default_corner();
                        self.attrs
                            .push_face(&df, &[dc.clone(), dc.clone(), dc.clone(), dc]);
                    }
                }
            }
            return Ok(());
        }
        let individual = flag(op, "individual", false);
        if individual&&op["op"]=="extrude"&&stock_keep_originals.is_none() {
            self.extrude_discrete_faces(op,&sel.ids,delta,scale);
            return Ok(());
        }
        let outset=op["op"]=="inset"&&!individual&&flag(op,"use_outset",false);
        let depth=number(op,"depth",0.);
        let outside;
        let ids=if outset {
            let hidden=self.attrs.face_attrs.iter().find(|a|a.name==".hide_poly");
            outside=(0..self.faces.len()).filter(|i|!sel.ids.contains(i)
                &&hidden.is_none_or(|a|a.values[*i]!=attrs::AttrElem::Bool(true))).collect();
            &outside
        }else{&sel.ids};
        let mut all = FxHashMap::<Edge, usize>::default();
        if stock_keep_originals.is_none() {
            for f in &self.faces {
                for (a, b) in f.pairs() {
                    *all.entry(key(a.vertex, b.vertex)).or_default() += 1;
                }
            }
        }
        if individual {
            for &i in ids {
                self.offset_region(op, &[i], |edge| all.get(&edge).copied().unwrap_or(1), tops.as_deref_mut(), stock_keep_originals, None)?;
            }
        } else {
            let mut incident = BTreeMap::<Edge, Vec<usize>>::new();
            for &i in ids {
                for (a, b) in self.faces[i].pairs() {
                    incident.entry(key(a.vertex, b.vertex)).or_default().push(i);
                }
            }
            // A native face selection includes its edges. Blender copies
            // them in mesh edge order before creating the side walls.
            let input_edges = (op["op"] == "extrude" && stock_keep_originals.is_none()).then(|| {
                self.edges.iter().copied().enumerate().filter_map(|(i, edge @ [a, b])| {
                    let pair = key(a, b);
                    incident.contains_key(&pair).then_some((pair, (i, edge)))
                }).collect::<FxHashMap<_, _>>()
            });
            let mut remaining = ids.clone();
            while let Some(root) = remaining.pop_first() {
                let mut island = vec![root];
                let mut j = 0;
                while j < island.len() {
                    for (a, b) in self.faces[island[j]].pairs() {
                        for &id in &incident[&key(a.vertex, b.vertex)] {
                            if remaining.remove(&id) {
                                island.push(id);
                            }
                        }
                    }
                    j += 1;
                }
                self.offset_region(op, &island, |edge| all.get(&edge).copied().unwrap_or(1), tops.as_deref_mut(), stock_keep_originals, input_edges.as_ref())?;
            }
        }
        if outset&&depth!=0. {
            let mut normals=FxHashMap::<usize,Vec3>::default();
            for &i in &sel.ids {
                let n=self.faces[i].area(&self.positions).normalize_or_zero();
                for c in &self.faces[i].corners {*normals.entry(c.vertex).or_default()+=n;}
            }
            for (i,n) in normals {self.positions[i]+=n.normalize_or_zero()*depth;}
        }
        Ok(())
    }
    fn extrude_discrete_faces(&mut self,op:&Value,selected:&BTreeSet<usize>,delta:Vec3,scale:f32) {
        let normal_offset=number(op,"normal_offset",0.);
        for &i in selected {
            let face=self.faces[i].clone();
            let n=face.corners.len();
            let start=self.positions.len();
            let lift=delta+if normal_offset!=0. {face.area(&self.positions).normalize_or_zero()*normal_offset}else{Vec3::ZERO};
            let center=if scale==1. {Vec3::ZERO}else{
                face.corners.iter().map(|c|self.positions[c.vertex]).sum::<Vec3>()/n as f32
            };
            let mut cap=face.clone();
            for corner in &mut cap.corners {
                let source=corner.vertex;
                let p=self.positions[source];
                corner.vertex=self.add_copy(source,center+(p-center)*scale+lift);
            }
            for j in 0..n {
                let next=(j+1)%n;
                self.edges.push([start+next,start+j]);
                self.attrs.propagate_edge_split(key(face.corners[j].vertex,face.corners[next].vertex),&[start+j,start+next]);
            }
            let mut fa=self.attrs.capture_face(i);
            let ca=self.attrs.capture_face_corners(i,n);
            self.faces.push(cap);
            self.attrs.push_face(&fa,&ca);
            if let Some(index)=self.attrs.face_attrs.iter().position(|a|a.name==".select_poly") {
                fa[index]=attrs::AttrElem::Bool(false);
            }
            for j in 0..n {
                let next=(j+1)%n;
                let [a,b]=[face.corners[j],face.corners[next]];
                let [u,v]=[Corner {vertex:start+j,..a},Corner {vertex:start+next,..b}];
                if next!=0 {self.edges.push([b.vertex,v.vertex]);}
                if j==0 {self.edges.push([u.vertex,a.vertex]);}
                self.faces.push(face.child([b,v,u,a]));
                self.attrs.push_face(&fa,&[ca[next].clone(),ca[next].clone(),ca[j].clone(),ca[j].clone()]);
            }
        }
        self.retain_faces(|i|!selected.contains(&i));
    }

    fn inset_edit_individual(&mut self, op: &Value, selected: &BTreeSet<usize>) -> Result<()> {
        let even = flag(op, "use_even_offset", true);
        let relative = flag(op, "use_relative_offset", false);
        let interpolate = flag(op, "use_interpolate", true);
        let thickness = number(op, "thickness", 0.05);
        let depth = number(op, "depth", 0.);
        // Only boundary edges of the selected faces need radial use counts.
        let mut slots = FxHashMap::<Edge, (usize, usize)>::default();
        for &f in selected {
            for (a,b) in self.faces[f].pairs() {
                slots.entry(key(a.vertex,b.vertex)).or_default();
            }
        }
        for (e, &[a,b]) in self.edges.iter().enumerate() {
            if let Some(slot) = slots.get_mut(&key(a,b)) { slot.0 = e; }
        }
        for face in &self.faces {
            for (a,b) in face.pairs() {
                if let Some(slot) = slots.get_mut(&key(a.vertex,b.vertex)) { slot.1 += 1; }
            }
        }
        for &f in selected {
            let face = self.faces[f].clone();
            let outer = &face.corners;
            let n = outer.len();
            let normal = face.area(&self.positions).normalize_or_zero();
            let [x, y] = ortho_basis(normal);
            let project = |p: Vec3| [x.dot(p), y.dot(p)];
            let src_pos: Vec<_> = outer.iter().map(|c| self.positions[c.vertex]).collect();
            let src_plane = interpolate.then(|| src_pos.iter().copied().map(project).collect::<Vec<_>>());
            let tangent: Vec<_> = (0..n).map(|i| {
                let d = src_pos[(i + 1) % n] - src_pos[i];
                (normal.cross(d).normalize_or_zero(), d.length())
            }).collect();
            let face_data = self.attrs.capture_face(f);
            let outer_data = self.attrs.capture_face_corners(f, n);
            let mut inner = Vec::with_capacity(n);
            let mut inner_data = Vec::with_capacity(n);
            for (i, c) in outer.iter().enumerate() {
                let (previous, left) = tangent[(i + n - 1) % n];
                let (next, right) = tangent[i];
                let mut dir = (previous + next).normalize_or_zero();
                if even {
                    dir *= inset_shell(previous.dot(dir));
                }
                let length = if relative { (left + right) * 0.5 } else { 1. };
                dir *= length;
                let point = src_pos[i] + dir * thickness + normal * (depth * length);
                let vertex = self.add_copy(c.vertex, point);
                let (uv, data) = if let Some(plane) = &src_plane {
                    let weights = crate::blend_bridge::interp_weights_poly(plane, project(point));
                    let corners: Vec<_> = outer_data.iter().zip(&weights).map(|(data,&w)| (data.as_slice(),w)).collect();
                    let sources: Vec<_> = outer.iter().zip(&weights).map(|(c,&w)| (c.vertex,w)).collect();
                    self.attrs.blend_vert_into(vertex, &sources);
                    if !self.attrs.shape_keys.is_empty() {
                        let base = src_pos.iter().zip(&weights).map(|(&p,&w)| p*w).sum::<Vec3>();
                        self.attrs.offset_untransformed_shape_keys(vertex, base - point);
                    }
                    (outer.iter().zip(&weights).map(|(c,&w)| c.uv*w).sum(), self.attrs.bary_corner(&corners))
                } else {
                    if !self.attrs.shape_keys.is_empty() {
                        self.attrs.offset_untransformed_shape_keys(vertex, src_pos[i] - point);
                    }
                    (c.uv, outer_data[i].clone())
                };
                inner.push(Corner { vertex, uv });
                inner_data.push(data);
            }
            let mut detached = vec![false; n];
            for i in 0..n {
                for j in [i, (i + n - 1) % n] {
                    if std::mem::replace(&mut detached[j], true) { continue; }
                    let next = (j + 1) % n;
                    let a = outer[j].vertex;
                    let b = outer[next].vertex;
                    let orig = key(a,b);
                    let (slot, users) = slots[&orig];
                    let ends = if self.edges[slot] == [a,b] { [inner[j].vertex,inner[next].vertex] }
                        else { [inner[next].vertex,inner[j].vertex] };
                    let target = key(ends[0],ends[1]);
                    for attr in &mut self.attrs.edge_attrs {
                        if attr.name == attrs::ROW_TRACE {
                            if users == 1 && let Some(trace) = attr.values.remove(&orig) {
                                attr.values.insert(target, trace);
                            }
                        } else if let Some(&value) = attr.values.get(&orig) {
                            attr.values.insert(target, value);
                        }
                    }
                    if users == 1 { self.edges[slot] = ends; }
                    else { self.edges.push(ends); }
                }
            }
            for i in 0..n {
                let j = (i + 1) % n;
                let a = outer[i];
                let b = outer[j];
                let restored = slots.get_mut(&key(a.vertex,b.vertex)).unwrap();
                if restored.1 == 1 {
                    restored.0 = self.edges.len();
                    self.edges.push([a.vertex,b.vertex]);
                }
                if i == 0 { self.edges.push([inner[i].vertex,a.vertex]); }
                if j != 0 { self.edges.push([b.vertex,inner[j].vertex]); }
                self.faces.push(face.child([a,b,inner[j],inner[i]]));
                self.attrs.push_face(&face_data,&[
                    outer_data[i].clone(),outer_data[j].clone(),inner_data[j].clone(),inner_data[i].clone(),
                ]);
            }
            self.faces[f].corners = inner;
            for (i,row) in inner_data.into_iter().enumerate() {
                for (layer,value) in self.attrs.corner_attrs.iter_mut().zip(row) { layer.values[f][i] = value; }
            }
        }
        Ok(())
    }

    fn inset_edit_region(&mut self, op: &Value, selected: &BTreeSet<usize>) -> Result<()> {
        let outset=flag(op,"use_outset",false);
        let boundary=!outset&&flag(op,"use_boundary",true);
        let even=flag(op,"use_even_offset",true);
        let rail=flag(op,"use_edge_rail",false);
        let relative=flag(op,"use_relative_offset",false);
        let interpolate=flag(op,"use_interpolate",true);
        let thickness=number(op,"thickness",0.05);
        let depth=number(op,"depth",0.);
        let hidden=self.attrs.face_attrs.iter().find(|a|a.name==".hide_poly");
        let inside:Vec<_>=(0..self.faces.len()).map(|i| {
            if !outset {selected.contains(&i)}else{
                !selected.contains(&i)&&hidden.is_none_or(|a|a.values[i]!=attrs::AttrElem::Bool(true))
            }
        }).collect();
        let edge_count=self.edges.len();
        let vertex_count=self.positions.len();
        let mut radial=FxHashMap::<Edge,(usize,usize,usize,usize)>::default();
        let mut candidates=|f:usize| {
            for (a,b) in self.faces[f].pairs() {
                radial.entry(key(a.vertex,b.vertex)).or_default();
            }
        };
        for &f in selected {candidates(f);}
        if let Some(hidden)=hidden.filter(|_|outset) {
            for (f,flag) in hidden.values.iter().enumerate() {
                if *flag==attrs::AttrElem::Bool(true) {candidates(f);}
            }
        }
        for (f,face) in self.faces.iter().enumerate() {
            for (c,(a,b)) in face.pairs().enumerate() {
                if let Some((total,tagged,last_f,last_c))=radial.get_mut(&key(a.vertex,b.vertex)) {
                    *total+=1;
                    if inside[f] {
                        *tagged+=1;
                        (*last_f,*last_c)=(f,c);
                    }
                }
            }
        }
        let mut cuts=Vec::new();
        let mut edge_source=FxHashMap::default();
        let mut split_edge=FxHashMap::default();
        let mut disk=FxHashMap::<usize,Vec<usize>>::default();
        for e in 0..edge_count {
            let vertices=self.edges[e];
            let pair=key(vertices[0],vertices[1]);
            let Some(&(total,1,f,c))=radial.get(&pair) else{continue};
            if total==1&&!boundary {continue;}
            let new=self.edges.len();
            self.edges.push(vertices);
            for &v in &vertices {disk.entry(v).or_default();}
            edge_source.insert(new,pair);
            let (inner,outer)=if total==1 {(e,new)}else{(new,e)};
            split_edge.insert((f,c),inner);
            let face=&self.faces[f];
            let a=self.positions[face.corners[c].vertex];
            let b=self.positions[face.corners[(c+1)%face.corners.len()].vertex];
            cuts.push(InsetBoundary {inner,outer,face:f,corner:c,vertices,length:a.distance(b),
                normal:face.area(&self.positions).normalize_or_zero().cross(b-a).normalize_or_zero()});
        }
        if cuts.is_empty()&&depth==0. {return Ok(());}
        let mut edge_lookup=FxHashMap::default();
        for (e,&[a,b]) in self.edges.iter().enumerate() {
            let (da,db)=(disk.contains_key(&a),disk.contains_key(&b));
            if da {disk.get_mut(&a).unwrap().push(e);}
            if db {disk.get_mut(&b).unwrap().push(e);}
            if (da||db)&&e<edge_count {
                let pair=key(a,b);
                edge_lookup.insert(pair,e);
                edge_source.insert(e,pair);
            }
        }
        let mut corners=FxHashMap::<usize,Vec<(usize,usize)>>::default();
        let mut touched_faces=BTreeSet::new();
        if !disk.is_empty() {
            for (f,face) in self.faces.iter().enumerate() {
                for (c,l) in face.corners.iter().enumerate() {
                    if disk.contains_key(&l.vertex) {
                        corners.entry(l.vertex).or_default().push((f,c));
                        touched_faces.insert(f);
                    }
                }
            }
        }
        let edge_at=|f:usize,i:usize,face:&Face| {
            split_edge.get(&(f,i)).copied().unwrap_or_else(|| {
                let [a,b]=[face.corners[i].vertex,face.corners[(i+1)%face.corners.len()].vertex];
                edge_lookup[&key(a,b)]
            })
        };
        let rim_source:Vec<_>=if interpolate {
            cuts.iter().map(|c| {
                let face=&self.faces[c.face];
                let j=c.corner;
                let k=(j+1)%face.corners.len();
                let row=|i|self.attrs.corner_attrs.iter().map(|l|l.values[c.face][i]).collect::<Vec<_>>();
                ([face.corners[j].uv,face.corners[k].uv],[row(j),row(k)])
            }).collect()
        }else{Vec::new()};
        let cut_by_edge:FxHashMap<_,_>=cuts.iter().map(|c|(c.inner,*c)).collect();
        let mut visited=FxHashSet::default();
        let mut moved=FxHashMap::<usize,Vec3>::default();
        let mut face_normals=FxHashMap::<usize,Vec3>::default();
        let mut vertex_normals=FxHashMap::<usize,Vec3>::default();
        if depth!=0. {
            for &f in selected {
                vertex_normals.extend(self.faces[f].corners.iter().map(|c|(c.vertex,Vec3::ZERO)));
            }
            for (f,face) in self.faces.iter().enumerate() {
                let mut normal=None;
                for (i,c) in face.corners.iter().enumerate() {
                    if let Some(v)=vertex_normals.get_mut(&c.vertex) {
                        let n=*normal.get_or_insert_with(||face.area(&self.positions).normalize_or_zero());
                        *v+=n*inset_corner_angle(face,i,&self.positions);
                    }
                }
                if let Some(n)=normal {face_normals.insert(f,n);}
            }
            for cut in &cuts {
                face_normals.entry(cut.face).or_insert_with(|| self.faces[cut.face].area(&self.positions).normalize_or_zero());
            }
        }
        let mut origin=Vec::new();
        let mut slots=Vec::new();
        let mut free=Vec::new();
        let mut next_slot=0;
        let mut map=FxHashMap::default();
        let mut parents=Vec::new();
        let mut groups=Vec::<Vec<usize>>::new();
        for cut in &cuts {
            for v in cut.vertices {
                if !visited.insert(v) {continue;}
                let edges=&disk[&v];
                map.clear();
                map.extend(edges.iter().enumerate().map(|(i,&e)|(e,i)));
                parents.clear();
                parents.extend(0..edges.len());
                for &(f,i) in &corners[&v] {
                    let face=&self.faces[f];
                    let n=face.corners.len();
                    let a=fan_root(&mut parents,map[&edge_at(f,i,face)]);
                    let b=fan_root(&mut parents,map[&edge_at(f,(i+n-1)%n,face)]);
                    parents[b]=a;
                }
                groups.clear();
                let mut by_root=vec![usize::MAX;edges.len()];
                for (i,&e) in edges.iter().enumerate() {
                    let root=fan_root(&mut parents,i);
                    if by_root[root]==usize::MAX {
                        by_root[root]=groups.len();
                        groups.push(Vec::new());
                    }
                    groups[by_root[root]].push(e);
                }
                if groups.len()==1 {continue;}
                let last=groups.len()-1;
                let mut selected_groups=vec![false;groups.len()];
                for &(f,i) in &corners[&v] {
                    if inside[f] {
                        let root=fan_root(&mut parents,map[&edge_at(f,i,&self.faces[f])]);
                        selected_groups[by_root[root]]=true;
                    }
                }
                let outside=std::iter::once(last).chain((0..last).rev()).find(|&i|!selected_groups[i]);
                let mut vertices=Vec::with_capacity(groups.len());
                for i in 0..groups.len() {
                    let dest=if i==last {v}else{
                        origin.push(v);
                        slots.push(free.pop().unwrap_or_else(|| {
                            let slot=next_slot;
                            next_slot+=1;
                            slot
                        }));
                        self.add_copy(v,self.positions[v])
                    };
                    vertices.push(dest);
                }
                // Blender glues outside fans newest first, releasing the discarded
                // copies' slots before splitting the next rim vertex.
                for i in (0..last).rev() {
                    if !selected_groups[i] && Some(i)!=outside {
                        free.push(std::mem::replace(&mut slots[vertices[i]-vertex_count],usize::MAX));
                    }
                }
                let base=self.positions[v];
                for (i,edges) in groups.iter().enumerate() {
                    let dest=if selected_groups[i] {vertices[i]}else{vertices[outside.unwrap_or(i)]};
                    for &e in edges {
                        let slot=usize::from(self.edges[e][0]!=v);
                        self.edges[e][slot]=dest;
                    }
                    let mut rims=edges.iter().filter_map(|e|cut_by_edge.get(e));
                    let Some(a)=rims.next() else{continue};
                    let b=rims.next();
                    let adjacent=|c:&InsetBoundary| {
                        let face=&self.faces[c.face];
                        let n=face.corners.len();
                        if face.corners[c.corner].vertex==v {face.corners[(c.corner+n-1)%n].vertex}
                        else{face.corners[(c.corner+2)%n].vertex}
                    };
                    let (mut dir,len,project)=if let Some(b)=b {
                        let a_other=adjacent(a);
                        let use_rail=rail&&a.face!=b.face&&a_other==adjacent(b);
                        let dir=if use_rail {(self.positions[a_other]-base).normalize_or_zero()}
                            else{(a.normal+b.normal).normalize_or_zero()};
                        let project = if !use_rail || dir.distance_squared(a.normal) > dir.distance_squared(b.normal) {
                            a.normal
                        } else {
                            b.normal
                        };
                        (dir,(a.length+b.length)*0.5,project)
                    }else {
                        (if even {(self.positions[adjacent(a)]-base).normalize_or_zero()}else{a.normal},a.length,a.normal)
                    };
                    if even {
                        dir *= inset_shell(dir.dot(project));
                    }
                    if relative {
                        dir *= len;
                    }
                    if thickness!=0. {moved.insert(dest,base+dir*thickness);}
                }
            }
        }
        let source_vert=|v:usize|if v<vertex_count {v}else{origin[v-vertex_count]};
        let mut new_vertex=Vec::new();
        let mut point_interpolation=FxHashMap::<usize,Vec<(usize,f32)>>::default();
        let interpolate_points=interpolate&&(self.attrs.point_attrs.iter().any(|a| a.name != attrs::ROW_TRACE)
            ||!self.attrs.vertex_weights.is_empty()||!self.attrs.shape_keys.is_empty());
        for &f in &touched_faces {
            let face=&mut self.faces[f];
            new_vertex.clear();
            for (i,c) in face.corners.iter().enumerate() {
                if disk.contains_key(&c.vertex) {
                    let [a,b]=self.edges[edge_at(f,i,face)];
                    new_vertex.push(if source_vert(a)==c.vertex {a}else{b});
                }else {
                    new_vertex.push(c.vertex);
                }
            }
            if interpolate_points || interpolate&&new_vertex.iter().any(|v|moved.contains_key(v)) {
                let [x,y]=ortho_basis(face.area(&self.positions).normalize_or_zero());
                let project=|p:Vec3|[x.dot(p),y.dot(p)];
                let points:Vec<_>=face.corners.iter().map(|c|project(self.positions[c.vertex])).collect();
                let uv:Vec<_>=face.corners.iter().map(|c|c.uv).collect();
                let rows = self.attrs.capture_face_corners(f,face.corners.len());
                for (i,&v) in new_vertex.iter().enumerate() {
                    let Some(&p)=moved.get(&v) else {
                        // Blender visits every corner of each touched face.
                        // Sampling an unchanged vertex still runs its callbacks,
                        // including deform group ordering and removal of zero weights.
                        if interpolate_points { point_interpolation.insert(v,vec![(face.corners[i].vertex,1.)]); }
                        continue;
                    };
                    let weights=crate::blend_bridge::interp_weights_poly(&points,project(p));
                    if interpolate_points {
                        point_interpolation.insert(v,face.corners.iter().zip(&weights).map(|(c,&w)|(c.vertex,w)).collect());
                    }
                    for (attr, layer) in self.attrs.corner_attrs.iter_mut().enumerate() {
                        let original = rows[i][attr];
                        layer.values[f][i] = original.bmesh_interp(rows.iter().zip(&weights).map(|(r,&w)|(r[attr],w)));
                    }
                    face.corners[i].uv=weights.iter().zip(&uv).map(|(&w,&uv)|uv*w).sum();
                }
            }
            for (c,&v) in face.corners.iter_mut().zip(&new_vertex) {c.vertex=v;}
        }
        if !point_interpolation.is_empty() {
            // Stage all rows before overwriting any source point values.
            let targets:Vec<_>=point_interpolation.into_iter().map(|(v,weights)|{
                let point = moved.get(&v).copied().unwrap_or(self.positions[v]);
                self.attrs.push_interp_vert(&weights, &self.positions, point, Some(v));
                v
            }).collect();
            let count=self.positions.len();
            if !self.attrs.vertex_weights.is_empty() {
                for (v,row) in targets.iter().copied().zip(self.attrs.vertex_weights.split_off(count)) {self.attrs.vertex_weights[v]=row;}
            }
            for a in &mut self.attrs.point_attrs {
                for (v,row) in targets.iter().copied().zip(a.values.drain(count..).collect::<Vec<_>>()) {a.values[v]=row;}
            }
            for a in &mut self.attrs.shape_keys {
                for (v,row) in targets.iter().copied().zip(a.deltas.drain(count..).collect::<Vec<_>>()) {a.deltas[v]=row;}
            }
        }
        for (v,p) in moved {
            if !interpolate {
                self.attrs.offset_untransformed_shape_keys(v, self.positions[v] - p);
            }
            self.positions[v]=p;
        }
        if !self.attrs.edge_attrs.is_empty() {
            let mut changes:Vec<_>=edge_source.into_iter().filter_map(|(e,src)| {
                let [a,b]=self.edges[e];
                let dst=key(a,b);
                (src!=dst||e>=edge_count).then_some((e,src,dst))
            }).collect();
            changes.sort_unstable_by_key(|row|row.0);
            let mut values=Vec::new();
            for layer in &mut self.attrs.edge_attrs {
                values.extend(changes.iter().map(|(_,src,_)|layer.values.get(src).copied()));
                for &(e,src,_) in &changes {
                    if e<edge_count {layer.values.remove(&src);}
                }
                for ((_,_,dst),value) in changes.iter().zip(values.drain(..)) {
                    if let Some(value)=value {layer.values.insert(*dst,value);}
                }
            }
        }
        let mut connectors=FxHashMap::<Edge,(InsetRimCorner,usize)>::default();
        let mut wall_edges=FxHashSet::default();
        let mut joins=Vec::new();
        for (i,cut) in cuts.iter().enumerate() {
            let face=&self.faces[cut.face];
            let j=cut.corner;
            let k=(j+1)%face.corners.len();
            let (a,b)=(face.corners[j],face.corners[k]);
            let [u,v]=self.edges[cut.outer];
            let (outer_a,outer_b)=if source_vert(u)==source_vert(a.vertex) {(u,v)}else{(v,u)};
            let mut ring=vec![b,a];
            let keep_a=outer_a!=a.vertex;
            let keep_b=outer_b!=b.vertex;
            if !keep_a&&!keep_b {continue;}
            // BM_face_create_verts creates the closing edge before advancing
            // from the first corner around the new wall.
            for (keep, [u, v]) in [(keep_b, [outer_b,b.vertex]), (keep_a, [a.vertex,outer_a])] {
                if keep && wall_edges.insert(key(u,v)) {self.edges.push([u,v]);}
            }
            let attrs=self.attrs.capture_face(cut.face);
            let row=|i:usize|self.attrs.corner_attrs.iter().map(|l|l.values[cut.face][i]).collect::<Vec<_>>();
            let mut data=vec![row(k),row(j)];
            if keep_a {
                ring.push(Corner{vertex:outer_a,uv:rim_source.get(i).map_or(a.uv,|r|r.0[0])});
                data.push(rim_source.get(i).map_or_else(||row(j),|r|r.1[0].clone()));
            }
            if keep_b {
                ring.push(Corner{vertex:outer_b,uv:rim_source.get(i).map_or(b.uv,|r|r.0[1])});
                data.push(rim_source.get(i).map_or_else(||row(k),|r|r.1[1].clone()));
            }
            let wall=face.child(ring);
            let wall_idx=self.faces.len();
            self.attrs.push_face(&attrs,&data);
            if depth!=0. {face_normals.insert(wall_idx,face_normals[&cut.face]);}
            self.faces.push(wall);
            if interpolate {
                for (keep,inner,outer,corner,v,u) in [
                    (keep_a,1,2,j,a.vertex,outer_a),
                    (keep_b,0,2+usize::from(keep_a),k,b.vertex,outer_b),
                ] {
                    if !keep {continue;}
                    let side=InsetRimCorner{wall:wall_idx,inner,outer,source:(cut.face,corner)};
                    let edge=key(v,u);
                    let (first,n)=connectors.entry(edge).or_insert((side,0));
                    *n+=1;
                    if *n==2 {
                        // Orient the first wall with its inner corner preceding its outer corner.
                        let flip=(side.inner+1)%self.faces[wall_idx].corners.len()==side.outer;
                        let pair=if flip {(side,*first)}else{(*first,side)};
                        joins.push((edge,source_vert(v),pair));
                    }
                }
            }
        }
        for (edge,source,(a,b)) in joins {
            if connectors[&edge].1==2 {
                inset_join_rim(&mut self.faces,&mut self.attrs.corner_attrs,&inside,a,b,&corners[&source]);
            }
        }
        if depth!=0. {
            let mut rim_normals=FxHashMap::<usize,Vec3>::default();
            for cut in &cuts {
                for v in self.edges[cut.inner] {
                    *rim_normals.entry(v).or_default()+=face_normals[&cut.face];
                }
            }
            let tagged:FxHashSet<_>=selected.iter()
                .flat_map(|&f|self.faces[f].corners.iter().map(|c|c.vertex)).collect();
            let mut normals:FxHashMap<_,_>=tagged.iter().map(|&v| {
                let n=rim_normals.get(&v).or_else(|| vertex_normals.get(&source_vert(v))).copied().unwrap_or_default();
                (v,n.normalize_or_zero())
            }).collect();
            let lengths=relative.then(|| {
                let mut edges=BTreeSet::new();
                for &f in selected {
                    edges.extend(self.faces[f].pairs().map(|(a,b)|key(a.vertex,b.vertex)));
                }
                for cut in &cuts {let [a,b]=self.edges[cut.inner];edges.insert(key(a,b));}
                inset_depth_lengths(&tagged,cuts.iter().map(|c|(self.edges[c.inner],c.length)),edges.into_iter())
            });
            let shell=even.then(|| {
                let mut sums=FxHashMap::<usize,(f32,f32)>::default();
                for (f,face) in self.faces.iter().enumerate() {
                    let Some(&normal)=face_normals.get(&f) else{continue;};
                    for (i,c) in face.corners.iter().enumerate() {
                        let Some(n)=normals.get(&c.vertex) else{continue;};
                        let angle=inset_corner_angle(face,i,&self.positions);
                        let dot=n.dot(normal).abs();
                        let row=sums.entry(c.vertex).or_default();
                        row.0+=angle*if dot<1e-8 {1.}else{dot.recip()};
                        row.1+=angle;
                    }
                }
                sums
            });
            for (v,n) in normals.drain() {
                let length=lengths.as_ref().map_or(1.,|m|m.get(&v).copied().unwrap_or(0.));
                let factor=shell.as_ref().and_then(|m|m.get(&v))
                    .map_or(1.,|&(sum,angle)|if angle==0. {1.}else{sum/angle});
                let offset = n*(depth*length*factor);
                self.attrs.offset_untransformed_shape_keys(v, -offset);
                self.positions[v] += offset;
            }
        }
        if !slots.iter().copied().filter(|&slot| slot!=usize::MAX).is_sorted() {
            let mut new: Vec<_> = (vertex_count..self.positions.len()).collect();
            new.sort_unstable_by_key(|&v| (slots[v-vertex_count],v));
            let order: Vec<_> = (0..vertex_count).chain(new).collect();
            self.reorder_edit_elements(&order,&[],&[]);
        }
        Ok(())
    }

    fn offset_region(
        &mut self,
        op: &Value,
        ids: &[usize],
        face_uses: impl Fn(Edge) -> usize,
        mut output_tops: Option<&mut Vec<usize>>,
        stock_keep_originals: Option<bool>,
        input_edges: Option<&FxHashMap<Edge, (usize, Edge)>>,
    ) -> Result<()> {
        let extrude = op["op"] == "extrude";
        let mut delta = vector(op, "offset", Vec3::ZERO)?;
        if extrude && op.get("normal_offset").is_some() {
            let normal = ids.iter().map(|&i| self.faces[i].area(&self.positions)).sum::<Vec3>();
            delta += normal.normalize_or_zero() * number(op, "normal_offset", 0.);
        }
        let mut uses = BTreeMap::<Edge, usize>::new();
        let mut normals = BTreeMap::<usize, Vec3>::new();
        for &i in ids {
            let face = &self.faces[i];
            let n = face.area(&self.positions).normalize_or_zero();
            for (a, b) in face.pairs() {
                *uses.entry(key(a.vertex, b.vertex)).or_default() += 1;
                *normals.entry(a.vertex).or_default() += n;
            }
        }
        let mut border = vec![];
        let mut inward = BTreeMap::<usize, Vec3>::new();
        let mut inset_border = FxHashMap::<usize,Vec<(usize,usize,f32,Vec3)>>::default();
        let individual=flag(op,"individual",false)||op["op"]=="inset_individual";
        let outset=!individual&&flag(op,"use_outset",false);
        let even=flag(op,"use_even_offset",true);
        let rail=!individual&&flag(op,"use_edge_rail",false);
        let relative=flag(op,"use_relative_offset",false);
        let interpolate=flag(op,"use_interpolate",true);
        let boundary=individual||(!outset&&flag(op,"use_boundary",true));
        let thickness=number(op,"thickness",0.05);
        let depth=if outset {0.}else{number(op,"depth",0.)};
        for &i in ids {
            let face = &self.faces[i];
            let n = face.area(&self.positions).normalize_or_zero();
            for (j, (a, b)) in face.pairs().enumerate() {
                let key=key(a.vertex,b.vertex);
                if uses[&key]!=1||(!extrude&&!boundary&&face_uses(key)==1) {continue;}
                let edge=self.positions[b.vertex]-self.positions[a.vertex];
                let side=n.cross(edge).normalize_or_zero();
                for (v,w) in [(a.vertex,b.vertex),(b.vertex,a.vertex)] {
                    *inward.entry(v).or_default()+=side*0.5;
                    if !extrude {
                        let l=if a.vertex==v {j}else{(j+1)%face.corners.len()};
                        let neighbor=if a.vertex==v {(l+face.corners.len()-1)%face.corners.len()}else{(l+1)%face.corners.len()};
                        inset_border.entry(v).or_default().push((w,face.corners[neighbor].vertex,edge.length(),side));
                    }
                }
                border.push((i, j, a, b));
            }
        }
        let cap = stock_keep_originals.unwrap_or_else(|| extrude
            && (flag(op, "use_keep_orig", false) || (!flag(op, "no_base", false)
                && !flag(op, "individual", false)
                && border.iter().all(|(_, _, a, b)| face_uses(key(a.vertex, b.vertex)) == 1))));
        let center =
            normals.keys().map(|&v| self.positions[v]).sum::<Vec3>() / normals.len() as f32;
        let mut copy = BTreeMap::new();
        let displacement=|axis:Vec3,n:Vec3| {
            let d=axis.dot(n).abs();
            if d>1e-8 {axis/d}else{axis}
        };
        let mut local_lengths=FxHashMap::<usize,(f32,usize)>::default();
        if relative&&depth!=0.&&!extrude {
            for &[a,b] in &self.edges {
                if normals.contains_key(&a)&&normals.contains_key(&b) {
                    let length=self.positions[a].distance(self.positions[b]);
                    for v in [a,b] {let row=local_lengths.entry(v).or_default();row.0+=length;row.1+=1;}
                }
            }
        }
        let ordered_edges = input_edges.map(|edges| {
            let mut ordered: Vec<_> = uses.keys().filter_map(|edge| edges.get(edge).copied()).collect();
            ordered.sort_unstable_by_key(|&(i, _)| i);
            ordered
        });
        let ordered = ordered_edges.as_ref().map(|edges| {
            let mut vertices = Vec::with_capacity(normals.len());
            for &(_, edge) in edges {
                for v in edge {
                    if let Some(normal) = normals.remove(&v) {
                        vertices.push((v, normal));
                    }
                }
            }
            vertices
        });
        let scale = number(op, "scale", 1.);
        let mut deferred_depth=Vec::new();
        for (v, n) in ordered.into_iter().flatten().chain(normals) {
            let p = self.positions[v];
            let q = if stock_keep_originals.is_some() {
                p
            } else if extrude {
                center + (p - center) * scale + delta
            } else {
                let border=inset_border.get(&v).map_or(&[][..],Vec::as_slice);
                let mut dir=miter(inward.get(&v).copied().unwrap_or_default(),even);
                match border {
                    &[(_,adj,_,side)] if even && !individual=>dir=displacement((self.positions[adj]-p).normalize_or_zero(),side),
                    &[(_,a,_,na),(_,b,_,nb),..] if rail&&a==b=>{
                        dir=(self.positions[a]-p).normalize_or_zero();
                        if even {dir=displacement(dir,if dir.dot(na)<dir.dot(nb) {na}else{nb});}
                    },
                    _=>(),
                }
                let scale=if relative&&!border.is_empty() {border.iter().take(2).map(|x|x.2).sum::<f32>()/border.len().min(2) as f32}else{1.};
                let depth_scale=if relative&&border.is_empty() {local_lengths.get(&v).map_or(1.,|&(sum,n)|sum/n as f32)}else{scale};
                let axis=n.normalize_or_zero();
                let lift=axis*(depth*depth_scale);
                if !individual&&depth!=0. {deferred_depth.push((v,lift));}
                p+dir*(thickness*scale)+if individual {lift}else{Vec3::ZERO}
            };
            let next = if stock_keep_originals.is_some() || cap || inward.contains_key(&v) {
                self.add_copy(v, q)
            } else {
                self.positions[v] = q;
                v
            };
            copy.insert(v, next);
        }
        if let Some(edges) = ordered_edges {
            // Keep the duplicated cap edges in their input order and
            // orientation; a subsequent extrusion uses these as input.
            for (_, edge @ [a, b]) in edges {
                let next = [copy[&a], copy[&b]];
                if next != edge {
                    self.edges.push(next);
                }
            }
        }
        if !self.attrs.edge_attrs.is_empty() {
            for &i in ids {
                for (a,b) in self.faces[i].pairs() {
                    let source=key(a.vertex,b.vertex);
                    let target=key(copy[&a.vertex],copy[&b.vertex]);
                    if source==target { continue; }
                    for attr in &mut self.attrs.edge_attrs {
                        if let Some(&value)=attr.values.get(&source) {
                            attr.values.insert(target,value);
                        }
                    }
                }
            }
        }
        let mut orig_corners_ca: BTreeMap<usize, Vec<Vec<attrs::AttrElem>>> = BTreeMap::new();
        for &i in ids {
            let fc = self.attrs.capture_face_corners(i, self.faces[i].corners.len());
            orig_corners_ca.insert(i, fc);
        }
        let mut tops = BTreeMap::new();
        let select = self.attrs.face_attrs.iter().position(|a| a.name==".select_poly");
        for &i in ids {
            let orig_ca = &orig_corners_ca[&i];
            let target = if cap || stock_keep_originals.is_some() {
                let f_attr = self.attrs.capture_face(i);
                let target = self.faces.len();
                self.faces.push(self.faces[i].clone());
                self.attrs.push_face(&f_attr,orig_ca);
                if cap && !flag(op, "skip_input_flip", false) {
                    self.faces[i].corners[1..].reverse();
                    for attr in &mut self.attrs.corner_attrs { attr.values[i][1..].reverse(); }
                }
                if let Some(j)=select { self.attrs.face_attrs[j].values[i]=attrs::AttrElem::Bool(false); }
                target
            } else { i };
            tops.insert(i,target);
            if let Some(output) = &mut output_tops {
                output.push(target);
            }
            let source = self.faces[target].corners.clone();
            let n = source.len();
            let mut updated_ca = orig_ca.clone();
            for (j, c) in self.faces[target].corners.iter_mut().enumerate() {
                let v = copy[&c.vertex];
                if !extrude && v != c.vertex && interpolate {
                    let diff = self.positions[v] - self.positions[c.vertex];
                    c.uv = inset_uv(&source, j, &self.positions, diff);
                    if !self.attrs.corner_attrs.is_empty() {
                        let (w1, w2) = inset_weights(&source, j, &self.positions, diff);
                        let prev = (j + n - 1) % n;
                        let next = (j + 1) % n;
                        updated_ca[j] = self.attrs.tangent_corner(
                            &orig_ca[j],
                            &orig_ca[prev],
                            &orig_ca[next],
                            w1,
                            w2,
                        );
                    }
                }
                c.vertex = v;
            }
            for (k, attr) in self.attrs.corner_attrs.iter_mut().enumerate() {
                if let Some(row) = attr.values.get_mut(target) {
                    for (j, slot) in row.iter_mut().enumerate() {
                        *slot = updated_ca[j][k];
                    }
                }
            }
        }
        let existing = if flag(op, "blender_side_uv", false) {
            let top_faces: BTreeSet<_> = tops.values().copied().collect();
            let mut adjacent = BTreeMap::new();
            for (f, face) in self.faces.iter().enumerate() {
                if top_faces.contains(&f) || (cap && ids.contains(&f)) {
                    continue;
                }
                for (j, (a, b)) in face.pairs().enumerate() {
                    let edge = key(a.vertex, b.vertex);
                    if uses.get(&edge) == Some(&1) {
                        let next = (j + 1) % face.corners.len();
                        adjacent.entry(edge).or_insert((f, j, next));
                    }
                }
            }
            Some(adjacent)
        } else {
            None
        };
        let first_side = self.faces.len();
        let flip = extrude && flag(op, "use_normal_flip", false);
        for &(i, j, a, b) in &border {
            let target = tops[&i];
            let face = &self.faces[target];
            let ring = &face.corners;
            let nj = (j + 1) % ring.len();
            let mut quad = face.child([a,b,ring[nj],ring[j]]);
            let mut f_attr = self.attrs.capture_face(target);
            if extrude && let Some(k) = select {
                f_attr[k] = attrs::AttrElem::Bool(false);
            }
            let orig_ca = &orig_corners_ca[&i];
            let cur_ca = self.attrs.capture_face_corners(target, ring.len());
            let mut data = [
                orig_ca[j].clone(),
                orig_ca[nj].clone(),
                cur_ca[nj].clone(),
                cur_ca[j].clone(),
            ];
            if let Some(adjacent) = &existing {
                let uv = adjacent.get(&key(a.vertex, b.vertex)).map(|&(f, mut a_i, mut b_i)| {
                    if self.faces[f].corners[b_i].vertex == a.vertex {
                        std::mem::swap(&mut a_i, &mut b_i);
                    }
                    (f, a_i, b_i)
                });
                for (c, end) in [0, 1, 1, 0].into_iter().enumerate() {
                    let src = uv.map(|(f, a, b)| (f, if end == 0 { a } else { b }));
                    quad.corners[c].uv = src.map_or(Vec2::ZERO, |(f,l)| self.faces[f].corners[l].uv);
                    for (k, layer) in self.attrs.corner_attrs.iter().enumerate() {
                        if matches!(layer.default, attrs::AttrElem::Float2(_)) {
                            data[c][k] = src.map_or(attrs::AttrElem::Float2([0.;2]), |(f,l)| layer.values[f][l]);
                        }
                    }
                }
            }
            if flip {
                quad.corners.swap(0, 1);
                quad.corners.swap(2, 3);
                data.swap(0, 1);
                data.swap(2, 3);
            }
            self.faces.push(quad);
            self.attrs.push_face(&f_attr, &data);
        }
        for (v,lift) in deferred_depth {self.positions[copy[&v]]+=lift;}
        if extrude && !cap && flag(op, "use_dissolve_ortho_edges", false) {
            self.dissolve_ortho_sides(ids, &border, first_side);
        }
        Ok(())
    }

    /// Side walls whose neighbor face is perpendicular to the extrusion merge into it,
    /// and boundary vertices left with two edges collapse.
    fn dissolve_ortho_sides(&mut self, region: &[usize], border: &[(usize, usize, Corner, Corner)], first_side: usize) {
        let average = region.iter().map(|&i| self.faces[i].area(&self.positions).normalize_or_zero())
            .sum::<Vec3>().normalize_or(Vec3::Z);
        let mut keep = vec![true; self.faces.len()];
        let mut collapse = BTreeSet::new();
        for (k, &(_, _, a, b)) in border.iter().enumerate() {
            let side = first_side + k;
            let pair = [a.vertex, b.vertex];
            let joins: Vec<_> = (0..first_side).filter(|f| !region.contains(f)).filter_map(|f| {
                let ring = &self.faces[f].corners;
                (0..ring.len()).find(|&p| {
                    let (x, y) = (ring[p].vertex, ring[(p + 1) % ring.len()].vertex);
                    (x == pair[0] && y == pair[1]) || (x == pair[1] && y == pair[0])
                }).map(|p| (f, p))
            }).collect();
            let &[(join, p)] = joins.as_slice() else { continue };
            if average.dot(self.faces[join].area(&self.positions).normalize_or_zero()).abs() > 1e-4 {
                continue;
            }
            let ring = &self.faces[join].corners;
            let (x, y) = (ring[p].vertex, ring[(p + 1) % ring.len()].vertex);
            let quad = self.faces[side].corners.clone();
            let n = quad.len();
            let Some(at) = quad.iter().position(|c| c.vertex == x) else { continue };
            let step = if quad[(at + 1) % n].vertex == y { n - 1 } else { 1 };
            for (offset, hop) in [1, 2].into_iter().enumerate() {
                let from = (at + step * hop) % n;
                self.faces[join].corners.insert(p + 1 + offset, quad[from]);
                for attr in &mut self.attrs.corner_attrs {
                    let value = attr.values[side][from];
                    attr.values[join].insert(p + 1 + offset, value);
                }
            }
            keep[side] = false;
            collapse.extend(pair);
        }
        if collapse.is_empty() {
            return;
        }
        self.retain_faces(|i| keep[i]);
        for v in collapse {
            let mut neighbors = BTreeSet::new();
            for face in &self.faces {
                for (a, b) in face.pairs() {
                    if a.vertex == v { neighbors.insert(b.vertex); }
                    if b.vertex == v { neighbors.insert(a.vertex); }
                }
            }
            if neighbors.len() != 2 {
                continue;
            }
            for f in 0..self.faces.len() {
                if let Some(c) = self.faces[f].corners.iter().position(|c| c.vertex == v) {
                    self.faces[f].corners.remove(c);
                    for attr in &mut self.attrs.corner_attrs { attr.values[f].remove(c); }
                }
            }
        }
        let keep: Vec<_> = self.faces.iter().map(|f| f.corners.len() >= 3).collect();
        self.retain_faces(|i| keep[i]);
    }
}