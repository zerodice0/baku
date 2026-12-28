use super::*;

fn interp(a:Vec3,b:Vec3,t:f32) -> Vec3 { a*(1.-t)+b*t }

fn spherical_edge(a:Vec3,b:Vec3,na:Vec3,nb:Vec3,axis:Vec3,t:f32) -> Vec3 {
    if na.distance_squared(nb)<1e-5 {return interp(a,b,t);}
    let plane=(na+nb).normalize_or_zero().cross(axis).normalize_or_zero();
    let u=plane.cross(na);
    let v=plane.cross(nb);
    let cross=u.cross(v);
    let v_plane=v.cross(plane);
    let plane_u=plane.cross(u);
    let det=u.x*v_plane.x+v.x*plane_u.x+plane.x*cross.x;
    let center=if det!=0. {
        (v_plane*u.dot(a)+plane_u*v.dot(b)+cross*plane.dot(b))*det.recip()
    } else {(a+b)*0.5};
    let [u,v]=[a-center,b-center];
    let (ra,rb)=(u.length(),v.length());
    if ra==0. || rb==0. {return interp(a,b,t);}
    let (u,v)=(u*ra.recip(),v*rb.recip());
    let cosine=u.dot(v);
    if cosine<(-1.+f32::EPSILON) {return interp(a,b,t);}
    let [wa,wb]=if cosine.abs()<1.-1e-4 {
        let angle=cosine.acos();
        let sin=angle.sin();
        [((1.-t)*angle).sin()/sin,(t*angle).sin()/sin]
    } else {
        [1.-t,t]
    };
    center+(u*wa+v*wb)*(ra*(1.-t)+rb*t)
}

fn smooth_edge(a:Vec3,b:Vec3,na:Vec3,nb:Vec3,t:f32,amount:f32,falloff:&str,even:bool) -> Vec3 {
    let axis=(a-b).normalize_or_zero();
    let reflect=|n:Vec3|n-2.*n.dot(axis)*axis;
    let left=spherical_edge(a,b,na,reflect(na),axis,t);
    let right=spherical_edge(a,b,reflect(nb),nb,axis,t);
    let f=1.-2.*(0.5-t).abs();
    let weight=match falloff {
        "SMOOTH"=>1.+f*f*(3.-2.*f),
        "SPHERE"=>1.+(f*(2.-f)).sqrt(),
        "ROOT"=>1.+f.sqrt(),
        "SHARP"=>1.+f*f,
        "INVERSE_SQUARE"=>1.+f*(2.-f),
        _=>1.,
    };
    let shell=if even {na.dot((na+nb).normalize_or_zero()).abs()} else {1.};
    interp(interp(a,b,t),interp(left,right,t),amount*weight/if shell>1e-8 {shell}else{1.})
}

fn fractal_offset(seed:u32) -> Vec3 {
    let draw=|state:&mut u64| {
        *state=state.wrapping_mul(0x5deece66d).wrapping_add(11)&0xffffffffffff;
        (*state>>17) as u32
    };
    let init=|seed:u32| {
        let seed=seed.wrapping_add(u32::from(ba_anim::fmodifier::LEGACY_NOISE_HASH[(seed&255) as usize]));
        (u64::from(seed)<<16)|0x330e
    };
    let mut rng=init(seed);
    for _ in 0..2 {rng=init(draw(&mut rng));}
    Vec3::from_array(std::array::from_fn(|_|draw(&mut rng) as f32*(200./2147483648.)))
}

/// The smoothing and fractal displacement of Blender's `alter_co`.
struct Alter<'a> {
    smoothness:f32,falloff:&'a str,even:bool,strength:f32,along:f32,offset:Vec3,
    /// Vertex normals, followed by those of the verts added since.
    normals:Vec<Vec3>,
}

impl Alter<'_> {
    fn fractal(&self,at:Vec3,[na,nb]:[Vec3;2],length:f32) -> Vec3 {
        let normal=(na+nb)*0.5;
        let xy=normal.truncate().length_squared();
        let (u,v)=if xy>f32::EPSILON {
            let u=Vec3::new(normal.y,-normal.x,0.)/xy.sqrt();
            (u,normal.cross(u))
        } else {(if normal.z<0. {-Vec3::X}else{Vec3::X},Vec3::Y)};
        let [x,y,z]=((at+self.offset)*10.).to_array();
        let noise=|p|ba_blend::hair::improved_turbulence(1.,p,15,false)-0.5;
        (normal*noise([x,y,z])+(u*noise([y,x,z])+v*noise([y,z,x]))*(1.-self.along))*(length*self.strength)
    }

    /// Where the vert cut at `t` between `a` and `b`, flat at `flat`, ends up.
    fn place(&self,[a,b]:[usize;2],[pa,pb]:[Vec3;2],t:f32,flat:Vec3) -> Vec3 {
        let ends=[self.normals[a],self.normals[b]];
        let mut p=flat;
        if self.smoothness!=0. {
            p=smooth_edge(pa,pb,ends[0],ends[1],t,self.smoothness,self.falloff,self.even);
        }
        if self.strength!=0. {p+=self.fractal(flat,ends,pa.distance(pb));}
        p
    }
}

#[cfg(test)]
#[test]
fn subdivide_keeps_the_old_edge_slot_and_appends_each_cut() -> Result<()> {
    let mut mesh=Mesh {
        positions:[Vec3::ZERO,Vec3::X,Vec3::Y,Vec3::Z].into(),
        edges:vec![[1,0],[0,2],[2,3]],
        ..Default::default()
    };
    mesh.subdivide(&serde_json::json!({"cuts":2,"edit_subdivide":true}), &[0,2].into())?;
    assert_eq!(mesh.edges, [[5,0],[0,2],[7,3],[1,4],[4,5],[2,6],[6,7]]);
    assert!(mesh.positions[4].x>mesh.positions[5].x);
    Ok(())
}

#[cfg(test)]
#[test]
fn subdivide_keeps_untouched_layers_and_quad_grid_order() -> Result<()> {
    use attrs::{AttrElem::{Float, Int}, CornerDomainAttr, DomainAttr};
    use serde_json::json;

    let mut mesh = Mesh::default();
    for x in [0., 3., 6.] {
        let start = mesh.positions.len();
        mesh.positions.extend([
            Vec3::new(x, 0., 0.), Vec3::new(x + 1., 0., 0.),
            Vec3::new(x + 1., 1., 0.), Vec3::new(x, 1., 0.),
        ]);
        mesh.faces.push(Face::new(start..start + 4));
    }
    mesh.attrs.face_attrs.push(DomainAttr {
        name: "face id".into(), data_type: 11, values: vec![Int(3), Int(7), Int(11)],
    });
    mesh.attrs.corner_attrs.push(CornerDomainAttr {
        name: "x".into(), data_type: 10, default: Float(-1.0),
        values: vec![
            vec![Float(0.), Float(1.), Float(1.), Float(0.)],
            vec![Float(3.), Float(4.), Float(4.)],
            vec![Float(6.), Float(7.), Float(7.), Float(6.)],
        ],
    });
    for edit in [false, true] {
        let output = mesh.apply(&[json!({
            "op":"subdivide","cuts":2,"edit_subdivide":edit,
            "selection":{"edges":[0,1,2,3,8,9,10,11]}
        })])?;
        assert_eq!(output.positions.len(), 36);
        assert_eq!(output.faces.len(), 19);
        let (mut ids, unchanged) = if edit {
            (vec![Int(3), Int(7), Int(11)], 1)
        } else {
            (vec![Int(3); 9], 9)
        };
        if edit {
            ids.extend([Int(11); 8]);
            ids.extend([Int(3); 8]);
        } else {
            ids.push(Int(7));
            ids.extend([Int(11); 9]);
        }
        assert_eq!(output.attrs.face_attrs[0].values, ids);
        assert_eq!(output.faces[unchanged], mesh.faces[1]);
        assert_eq!(output.attrs.corner_attrs[0].values[unchanged], [Float(3.), Float(4.), Float(4.), Float(-1.)]);
        for (k, position) in output.positions[28..].iter().enumerate() {
            let x = if k < 4 { 6. } else { 0. } + (k % 4 / 2 + 1) as f32 / 3.;
            let y = (k % 2 + 1) as f32 / 3.;
            assert!(position.abs_diff_eq(Vec3::new(x, y, 0.), 1e-6));
        }
        for (i, face) in output.faces.iter().enumerate().filter(|(i, _)| *i != unchanged) {
            let layer = &output.attrs.corner_attrs[0].values[i];
            assert_eq!(layer.len(), face.corners.len());
            for (&value, corner) in layer.iter().zip(&face.corners) {
                let Float(x) = value else { panic!("corner interpolation changed type") };
                assert!((x - output.positions[corner.vertex].x).abs() < 1e-6);
            }
        }
    }
    Ok(())
}

fn split_subdivide_face(faces:&mut Vec<Vec<usize>>, a:usize, b:usize, mid:&[usize]) -> bool {
    let Some((index,i,j))=faces.iter().enumerate().filter_map(|(index,face)| {
        let i=face.iter().position(|&v|v==a)?;
        let j=face.iter().position(|&v|v==b)?;
        let distance=i.abs_diff(j);
        (distance>1&&distance+1<face.len()).then_some((index,i,j))
    }).min_by_key(|&(index,_,_)| faces[index].len()) else {return false;};
    let face=&mut faces[index];
    let ring=|from,to| {
        let len=(to+face.len()-from)%face.len();
        (0..=len).map(|k|face[(from+k)%face.len()]).collect::<Vec<_>>()
    };
    let mut forward=ring(i,j);
    let mut backward=ring(j,i);
    // BMesh keeps the forward arc in the old face slot, even if the old
    // first loop lies in the new face. The anchor determines only rotation.
    let (f1,f2)=super::edit_topology::face_split_first_loops(face.len(), i, j);
    forward.extend(mid.iter().rev().copied());
    backward.extend_from_slice(mid);
    forward.rotate_left(f1);
    backward.rotate_left(f2);
    *face=forward;
    faces.push(backward);
    true
}

impl Mesh {
    pub(super) fn subdivide(&mut self, op: &Value, ids: &BTreeSet<usize>) -> Result<()> {
        self.subdivide_directed(op,ids,None)
    }

    pub(super) fn subdivide_directed(&mut self, op: &Value, ids: &BTreeSet<usize>, directions: Option<&BTreeMap<Edge,Edge>>) -> Result<()> {
        self.subdivide_tagged(op, ids, directions, None)
    }

    pub(super) fn subdivide_tagged(
        &mut self, op: &Value, ids: &BTreeSet<usize>,
        directions: Option<&BTreeMap<Edge, Edge>>,
        mut tags: Option<&mut super::stock::SubdivisionTags>,
    ) -> Result<()> {
        let n = count(op, "cuts", 1, 1_000_000)? + 1;
        let slide = number(op,"slide",0.);
        ensure!(slide.is_finite() && (-1. ..=1.).contains(&slide),"invalid edge slide fraction");
        ensure!(slide==0. || (n==2 && directions.is_some()),"edge slide currently requires one cut");
        let factor = |a,b,j| {
            let t=j as f32/n as f32;
            if slide==0. { return t; }
            if directions.and_then(|row| row.get(&key(a,b))).is_some_and(|&e| e==[a,b]) {
                t+slide*0.5
            } else { t-slide*0.5 }
        };
        let start = self.positions.len();
        ensure!(
            start + (n - 1) * ids.len() <= LIMIT,
            "subdivision budget exceeded"
        );
        let smoothness=number(op,"smoothness",0.);
        let smooth_falloff=op["smooth_falloff"].as_str().unwrap_or("LINEAR");
        let smooth_even=flag(op,"use_smooth_even",false);
        let strength=number(op,"fractal",0.);
        let along=number(op,"fractal_along_normal",0.);
        let offset=if strength!=0. {fractal_offset(seed(op)?)} else {Vec3::ZERO};
        let mut alter=(smoothness!=0. || strength!=0.).then(||Alter {
            smoothness,falloff:smooth_falloff,even:smooth_even,strength,along,offset,normals:self.normals(),
        });
        let mut splits = FxHashMap::with_capacity_and_hasher(ids.len(), Default::default());
        // Each incident split accumulates its displacement in the shape keys,
        // but only the last temporary coordinate becomes the base position.
        let keyed=!self.attrs.shape_keys.is_empty();
        let edit=flag(op,"edit_subdivide",false);
        let mut moved=FxHashMap::<usize,Vec3>::default();
        let edge_count = self.edges.len();
        self.edges.reserve_exact((n - 1) * ids.len());
        let mut chain = Vec::with_capacity(n + 1);
        for i in ids.iter().copied().take_while(|&i|i<edge_count) {
            let [a,b]=self.edges[i];
            let first = self.positions.len() as u32;
            chain.clear();
            chain.push(a);
            for j in 1..n {
                let t = factor(a,b,j);
                let source = if edit { [*chain.last().unwrap(), b] } else { [a, b] };
                let local = if edit && slide == 0. { 1. / (n + 1 - j) as f32 } else { t };
                chain.push(self.add_altered([a,b],t,alter.as_mut(),(source,local,edit)));
            }
            chain.push(b);
            if strength!=0. && let Some(alter)=&alter {
                let length=self.positions[a].distance(self.positions[b]);
                for v in [a,b] {
                    let offset=alter.fractal(self.positions[v],[alter.normals[a],alter.normals[b]],length);
                    moved.insert(v,offset);
                    if keyed {self.attrs.offset_untransformed_shape_keys(v,offset);}
                }
            }
            self.attrs.propagate_edge_split(key(a, b), &chain);
            if let Some(tags) = &mut tags {
                tags.split_edges.extend(chain.windows(2).map(|w| key(w[0], w[1])));
            }
            // BM_edge_split retains the segment to v2 in the original slot.
            self.edges[i]=[chain[n-1],b];
            self.edges.extend(chain[..n].windows(2).map(|w| [w[0], w[1]]));
            // New vertices for one edge occupy a contiguous run.
            splits.insert(packed_edge(key(a, b)), (first << 1) | u32::from(a < b));
        }

        for (v,last) in moved {
            let shift=if keyed {last*2.} else {last};
            self.positions[v]+=shift;
            if keyed {self.attrs.offset_untransformed_shape_keys(v,-shift);}
        }
        if let Some(tags) = &mut tags {
            tags.split_vert_end = self.positions.len();
        }
        let old_faces = std::mem::take(&mut self.faces);
        // `quad_4edge_subdivide` joins the first edge's cuts to the opposite ones and
        // cuts each join; Blender takes the faces from a stack, last first.
        let mut inner = Vec::new();
        if flag(op, "use_grid_fill", true) {
            let split = |a: usize, b: usize| splits.get(&packed_edge(key(a, b))).copied();
            let cut_vert = |a: usize, b: usize, split: u32| {
                let forward = (a < b) == (split & 1 != 0);
                move |j| (split >> 1) as usize + if forward { j - 1 } else { n - j - 1 }
            };
            for (fi, f) in old_faces.iter().enumerate().rev() {
                let [c0, c1, c2, c3] = match f.corners[..] {
                    [a, b, c, d] => [a.vertex, b.vertex, c.vertex, d.vertex],
                    _ => continue,
                };
                let (Some(bottom), Some(top)) = (split(c0, c1), split(c3, c2)) else { continue };
                if split(c1, c2).is_none() || split(c3, c0).is_none() {
                    continue;
                }
                ensure!(self.positions.len() + n * n <= LIMIT, "grid budget exceeded");
                let start = self.positions.len();
                let bottom = cut_vert(c0, c1, bottom);
                let top = cut_vert(c3, c2, top);
                for i in 1..n {
                    let (a, b) = (bottom(i), top(i));
                    for k in 1..n {
                        let t = k as f32 / n as f32;
                        let source = if edit && k > 1 { [self.positions.len() - 1, b] } else { [a,b] };
                        let local = if edit { 1. / (n + 1 - k) as f32 } else { t };
                        self.add_altered([a,b], t, alter.as_mut(), (source,local,edit));
                    }
                }
                // Every inner grid vertex is appended in column-major order.
                inner.push((fi, start));
            }
        }
        let mut old_attrs = attrs::MeshAttrs {
            face_attrs: self.attrs.face_attrs.iter_mut().map(|a| attrs::DomainAttr {
                name: String::new(), data_type: a.data_type, values: std::mem::take(&mut a.values),
            }).collect(),
            corner_attrs: self.attrs.corner_attrs.iter_mut().map(|a| attrs::CornerDomainAttr {
                name: String::new(), data_type: a.data_type, default: a.default, values: std::mem::take(&mut a.values),
            }).collect(),
            ..Default::default()
        };
        let mut old_face_slots=edit.then(||vec![0..0;old_faces.len()]);
        let (mut cuts, mut splits_on_face) = (Vec::new(), Vec::new());
        let (mut ring, mut ring_ca) = (Vec::new(), Vec::new());
        let mut inner = inner.into_iter();
        let mut faces=old_faces.into_iter().enumerate();
        while let Some((fi,f))=if edit {faces.next_back()}else{faces.next()} {
            let sides = f.corners.len();
            let start_face = self.faces.len();
            splits_on_face.clear();
            splits_on_face.extend(f.pairs().map(|(a,b)| splits.get(&packed_edge(key(a.vertex,b.vertex))).copied()));
            let cut = splits_on_face.iter().filter(|s| s.is_some()).count();
            if cut == 0 {
                for (dst, src) in self.attrs.face_attrs.iter_mut().zip(&old_attrs.face_attrs) {
                    dst.values.push(src.values.get(fi).copied().unwrap_or(attrs::AttrElem::Float(0.0)));
                }
                for (dst, src) in self.attrs.corner_attrs.iter_mut().zip(&mut old_attrs.corner_attrs) {
                    let mut row = src.values.get_mut(fi).map(std::mem::take).unwrap_or_default();
                    row.resize(sides, src.default);
                    dst.values.push(row);
                }
                self.faces.push(f);
                if let Some(slots) = &mut old_face_slots { slots[fi] = start_face..start_face + 1; }
                continue;
            }
            let next = if edit { inner.as_slice().first() } else { inner.as_slice().last() };
            let inside = next.filter(|&&(face, _)| face == fi).copied().map(|(_, start)| {
                if edit { inner.next(); } else { inner.next_back(); }
                start
            });
            let f_attr = old_attrs.capture_face(fi);
            let c_attrs = old_attrs.capture_face_corners(fi, sides);
            ring.clear();
            ring_ca.clear();
            cuts.clear();
            let loops = sides + cut * (n - 1);
            ring.reserve(loops);
            ring_ca.reserve(loops);
            for (ci, split) in splits_on_face.iter().copied().enumerate() {
                let ni = (ci + 1) % sides;
                let a = f.corners[ci];
                let b = f.corners[ni];
                ring.push(a);
                ring_ca.push(c_attrs[ci].clone());
                if let Some(split) = split {
                    cuts.push((ci, ring.len() - 1));
                    let first = (split >> 1) as usize;
                    let forward = (a.vertex < b.vertex) == (split & 1 != 0);
                    let new_start = ring.len();
                    let (from, to) = if !edit || forward { (ci, ni) } else { (ni, ci) };
                    let (from_corner, to_corner) = (f.corners[from], f.corners[to]);
                    for j in 1..n {
                        let t = factor(from_corner.vertex,to_corner.vertex,j);
                        let local = if edit && slide == 0. { 1. / (n + 1 - j) as f32 } else { t };
                        let source = if edit && j > 1 { ring.last().unwrap().uv } else { from_corner.uv };
                        let attrs = if edit && j > 1 { ring_ca.last().unwrap() } else { &c_attrs[from] };
                        let vertex = first + if edit || forward { j - 1 } else { n - j - 1 };
                        let uv = if edit { source * (1. - local) + to_corner.uv * local } else { source.lerp(to_corner.uv, local) };
                        ring.push(Corner { vertex, uv });
                        ring_ca.push(if edit { self.attrs.edge_cut_corner(attrs,&c_attrs[to],local,forward) }
                            else { self.attrs.lerp_corner(attrs,&c_attrs[to],local) });
                    }
                    if edit && !forward {
                        ring[new_start..].reverse();
                        ring_ca[new_start..].reverse();
                    }
                }
            }
            if edit && let Some(inside) = inside {
                self.subdivide_edit_quad(&f,&f_attr,&mut ring,&mut ring_ca,n,inside);
            } else if !edit && sides == 4 && cut == 2 && cuts[1].0 - cuts[0].0 == 2 {
                ensure!(self.faces.len() + n <= LIMIT, "strip budget exceeded");
                let first = cuts[0].1;
                let second = cuts[1].1;
                for j in 0..n {
                    let indices = [first+j, first+j+1, (second+n-j-1)%ring.len(), (second+n-j)%ring.len()];
                    self.faces.push(f.child(indices.map(|k| ring[k])));
                    self.attrs.push_face_rows(&f_attr, indices.into_iter().map(|k| ring_ca[k].as_slice()));
                }
            } else if cut == sides && sides <= 4 && flag(op, "use_grid_fill", true) {
                ensure!(
                    self.positions.len() + n * n <= LIMIT && self.faces.len() + n * n <= LIMIT,
                    "grid budget exceeded"
                );
                self.grid(&f, &f_attr, &ring, &ring_ca, n, inside, alter.as_mut());
            } else if edit {
                let corner=op["quadcorner"].as_str().unwrap_or("STRAIGHT_CUT");
                let triangulate=!flag(op,"ring_only",false);
                self.subdivide_edit_face(&f,&f_attr,std::mem::take(&mut ring),std::mem::take(&mut ring_ca),&cuts,n-1,corner,triangulate);
            } else if flag(op, "ring_only", false)
                || (cut == 1 && flag(op, "keep_single_edge_face", true))
            {
                self.faces.push(f.child(std::mem::take(&mut ring)));
                self.attrs.push_face(&f_attr, &ring_ca);
            } else {
                ensure!(
                    self.faces.len() + ring.len() <= LIMIT,
                    "fan budget exceeded"
                );
                let inv = 1.0 / sides as f32;
                let p = f
                    .corners
                    .iter()
                    .map(|c| self.positions[c.vertex])
                    .sum::<Vec3>()
                    * inv;
                let uv = f.corners.iter().map(|c| c.uv).sum::<Vec2>() * inv;
                let vert_sources: Vec<(usize, f32)> =
                    f.corners.iter().map(|c| (c.vertex, inv)).collect();
                let center = Corner {
                    vertex: self.add_bary(&vert_sources, p),
                    uv,
                };
                let ca_sources: Vec<(&[attrs::AttrElem], f32)> =
                    c_attrs.iter().map(|row| (row.as_slice(), inv)).collect();
                let center_ca = self.attrs.bary_corner(&ca_sources);
                for i in 0..ring.len() {
                    let ni = (i + 1) % ring.len();
                    self.faces.push(f.child([ring[i], ring[ni], center]));
                    self.attrs.push_face_rows(
                        &f_attr,
                        [&ring_ca[i], &ring_ca[ni], &center_ca].into_iter().map(Vec::as_slice),
                    );
                }
            }
            let group=start_face..self.faces.len();
            if let Some(slots)=&mut old_face_slots {slots[fi]=group;}
            else if cut!=0 && let Some(tags)=&mut tags {tags.face_groups.push(group);}
        }
        if let Some(slots)=old_face_slots {
            let mut dest=vec![0;self.faces.len()];
            for (i,g) in slots.iter().enumerate() {dest[g.start]=i;}
            let mut next=slots.len();
            for g in slots.into_iter().rev() {
                for src in g.start+1..g.end {dest[src]=next;next+=1;}
            }
            for i in 0..dest.len() {
                while dest[i]!=i {
                    let j=dest[i];
                    self.faces.swap(i,j);
                    for a in &mut self.attrs.face_attrs {a.values.swap(i,j);}
                    for a in &mut self.attrs.corner_attrs {a.values.swap(i,j);}
                    dest.swap(i,j);
                }
            }
        }
        if edit && let Some(crease) = self.attrs.point_attrs.iter_mut()
            .find(|attr| attr.name == "crease_vert"
                && matches!(attr.values.first(), Some(attrs::AttrElem::Float(_))))
        {
            crease.values[start..].fill(attrs::AttrElem::Float(0.));
        }
        Ok(())
    }

    fn subdivide_edit_quad(
        &mut self, face:&Face, attrs:&[attrs::AttrElem], ring:&mut Vec<Corner>,
        rows:&mut Vec<Vec<attrs::AttrElem>>, n:usize, inner:usize,
    ) {
        let mut pieces=vec![(0..ring.len()).collect::<Vec<_>>()];
        let mut lines=Vec::with_capacity(n+1);
        lines.push((0..=n).map(|j|(4*n-j)%(4*n)).collect::<Vec<_>>());
        for i in 1..n {
            let (a,b)=(i,3*n-i);
            let first=ring.len();
            for j in 1..n {
                let t=j as f32/n as f32;
                ring.push(Corner {vertex:inner+(i-1)*(n-1)+j-1,uv:ring[a].uv.lerp(ring[b].uv,t)});
                rows.push(self.attrs.lerp_corner(&rows[a],&rows[b],t));
            }
            let line:Vec<_>=std::iter::once(a).chain(first..ring.len()).chain([b]).collect();
            if split_subdivide_face(&mut pieces,a,b,&line[1..n]) {
                self.edges.push([ring[line[n-1]].vertex,ring[b].vertex]);
                self.edges.extend(line[..n].windows(2).map(|p|[ring[p[0]].vertex,ring[p[1]].vertex]));
            }
            lines.push(line);
        }
        lines.push((n..=2*n).collect());
        for pair in lines.windows(2) {
            for j in 1..n {
                let (a,b)=(pair[1][j],pair[0][j]);
                if split_subdivide_face(&mut pieces,a,b,&[]) {self.edges.push([ring[a].vertex,ring[b].vertex]);}
            }
        }
        // The transverse cut has two radial loops. Its interior vertices
        // inherit non-interpolating layers from opposite ends on the two sides.
        let discrete: Vec<_> = self.attrs.corner_attrs.iter().enumerate()
            .filter_map(|(i, a)| (!a.default.has_bmesh_interp()).then_some(i)).collect();
        let line_of = (!discrete.is_empty()).then(|| {
            let mut ids = vec![0;ring.len()];
            for (i,line) in lines.iter().enumerate() {
                for &v in line { ids[v]=i; }
            }
            ids
        });
        for piece in pieces {
            self.faces.push(face.child(piece.iter().map(|&i|ring[i]).collect::<Vec<_>>()));
            let low = line_of.as_ref().map(|ids|piece.iter().map(|&i|ids[i]).min().unwrap());
            self.attrs.push_face(attrs,&piece.into_iter().map(|i| {
                let mut row = rows[i].clone();
                if i >= 4*n && let Some(low) = low {
                    let line = (i-4*n)/(n-1)+1;
                    if line == low {
                        for &layer in &discrete { row[layer]=rows[3*n-line][layer]; }
                    }
                }
                row
            }).collect::<Vec<_>>());
        }
    }

    /// Add the vert cut at `t` along `[a, b]`, smoothed and displaced by `alter`.
    fn add_altered(&mut self,[a,b]:[usize;2],t:f32,alter:Option<&mut Alter>,
                   ([from,to],factor,split):([usize;2],f32,bool)) -> usize {
        let ends=[self.positions[a],self.positions[b]];
        let flat=ends[0].lerp(ends[1],t);
        let i = self.positions.len();
        let Some(alter)=alter else {
            self.positions.push(flat);
            self.attrs.push_vert_interpolated(from,to,factor,split);
            return i;
        };
        let p=alter.place([a,b],ends,t,flat);
        // With shape keys Blender applies the displacement to the position twice.
        let position=if self.attrs.shape_keys.is_empty() {p} else {p+(p-flat)};
        self.positions.push(position);
        self.attrs.push_vert_interpolated(from,to,factor,split);
        if !self.attrs.shape_keys.is_empty() {
            let source_base=self.positions[from].lerp(self.positions[to],factor);
            self.attrs.offset_untransformed_shape_keys(i,source_base-position+(p-flat));
        }
        alter.normals.resize(i,Vec3::ZERO);
        alter.normals.push(alter.normals[a].lerp(alter.normals[b],t).normalize_or_zero());
        i
    }

    #[allow(clippy::too_many_arguments)]
    fn subdivide_edit_face(
        &mut self,face:&Face,attrs:&[attrs::AttrElem],mut ring:Vec<Corner>,
        mut rows:Vec<Vec<attrs::AttrElem>>,cuts:&[(usize,usize)],n:usize,corner:&str,triangulate:bool,
    ) {
        let sides=face.corners.len();
        let mut pieces=vec![(0..ring.len()).collect::<Vec<_>>()];
        // Blender's patterns index the ring starting at the first inserted vertex.
        let start=if cuts.len()==2&&sides==4&&cuts[0].0==0&&cuts[1].0==3 {cuts[1].1}
            else if cuts.len()==3&&sides==4 {
                cuts.iter().find(|(edge,_)|!cuts.iter().any(|(other,_)|(*other+1)%4==*edge))
                    .map_or(cuts[0].1,|&(_,index)|index)
            }else{cuts[0].1};
        let ring_len=ring.len();
        let at=|i:usize|(start+1+i)%ring_len;
        let mut join=Vec::new();
        let mut connect=|a:usize,b:usize| {
            if split_subdivide_face(&mut pieces,a,b,&[]) {join.push([a,b]);}
        };
        match (sides,cuts.len(),corner,triangulate) {
            (4,2,_,_) if cuts[1].0-cuts[0].0==2=>{
                for i in 0..n {connect(cuts[0].1+1+i,cuts[1].1+n-i);}
            }
            (4,2,"FAN",_)=>{
                for i in 0..n {
                    connect(at(i),at(2*n+2));
                    connect(at(2*n-i),at(2*n+2));
                }
            }
            (4,2,"PATH",_)=>{
                for i in 0..n {connect(at(i),at(2*n-i));}
                connect(at(2*n+3),at(2*n+1));
            }
            (4,2,"INNERVERT",_)=>{
                let mut previous=at(n);
                for i in (0..n).rev() {
                    let a=at(i);
                    let b=at(2*n-i);
                    let v=self.add_lerp(ring[a].vertex,ring[b].vertex,0.5,
                        (self.positions[ring[a].vertex]+self.positions[ring[b].vertex])*0.5);
                    let id=ring.len();
                    ring.push(Corner {vertex:v,uv:ring[a].uv.lerp(ring[b].uv,0.5)});
                    rows.push(self.attrs.lerp_corner(&rows[a],&rows[b],0.5));
                    // The new mid-edge corner is shared by both sides of the split.
                    if split_subdivide_face(&mut pieces,a,b,&[id]) {join.extend([[id,b],[a,id]]);}
                    if i!=n-1 && split_subdivide_face(&mut pieces,previous,id,&[]) {join.push([previous,id]);}
                    previous=id;
                }
                if split_subdivide_face(&mut pieces,previous,at(2*n+2),&[]) {join.push([previous,at(2*n+2)]);}
            }
            (3,1,_,true)=>{
                for i in 0..n {connect(at(i),at(n+1));}
            }
            (4,1,_,true)=>{
                let mut extra=2;
                for i in 0..n {
                    if n%2==0&&i==n/2 {extra-=1;}
                    connect(at(i),at(n+extra));
                    if n%2!=0&&i==n/2 {extra-=1;connect(at(i),at(n+extra));}
                }
            }
            (4,3,_,_)=>{
                let mut extra=0;
                for i in 0..n {
                    if i==n/2 {
                        if n%2!=0 {connect(at(n-i-1+extra),at(i+n+1));}
                        extra=2*n+2;
                    }
                    connect(at(n-i-1+extra),at(i+n+1));
                }
                for i in 0..=n/2 {connect(at(i),at(3*n+1-i));}
            }
            (_,2,_,_)=>{
                let a=cuts[0].1;
                let b=cuts[1].1;
                if (self.positions[ring[a].vertex]-self.positions[ring[a+1].vertex]).normalize_or_zero().dot(
                    (self.positions[ring[b].vertex]-self.positions[ring[b+1].vertex]).normalize_or_zero()).abs()<=0.99995
                    || (cuts[0].0+1)%sides!=cuts[1].0&&(cuts[1].0+1)%sides!=cuts[0].0
                {
                    for i in 0..n {connect(a+1+i,b+n-i);}
                }
            }
            _=>{}
        }
        self.edges.extend(join.into_iter().map(|[a,b]|[ring[a].vertex,ring[b].vertex]));
        for piece in pieces {
            self.faces.push(face.child(piece.iter().map(|&i|ring[i]).collect::<Vec<_>>()));
            self.attrs.push_face(attrs,&piece.into_iter().map(|i|rows[i].clone()).collect::<Vec<_>>());
        }
    }

    fn grid(
        &mut self,
        f: &Face,
        f_attr: &[attrs::AttrElem],
        ring: &[Corner],
        ring_ca: &[Vec<attrs::AttrElem>],
        n: usize,
        // Start of a quad's contiguous inner vertices, in column-major order.
        inner: Option<usize>,
        mut alter: Option<&mut Alter>,
    ) {
        let tri = f.corners.len() == 3;
        let mut last = ring[..=n].to_vec();
        let mut last_ca = ring_ca[..=n].to_vec();
        let mut row = Vec::with_capacity(n + 1);
        let mut row_ca = Vec::with_capacity(n + 1);
        for j in 1..=n {
            let width = if tri { n - j } else { n };
            let left_idx = ring.len() - j;
            let right_idx = n + j;
            let left = ring[left_idx];
            let right = ring[right_idx];
            let left_ca = &ring_ca[left_idx];
            let right_ca = &ring_ca[right_idx];
            row.clear();
            row_ca.clear();
            row.push(left);
            row_ca.push(left_ca.clone());
            for i in 1..width {
                if j == n {
                    row.push(ring[3 * n - i]);
                    row_ca.push(ring_ca[3 * n - i].clone());
                    continue;
                }
                if let Some(inner) = inner {
                    let (bottom, top, t) = (i, 3 * n - i, j as f32 / n as f32);
                    row.push(Corner {
                        vertex: inner + (i - 1) * (n - 1) + j - 1,
                        uv: ring[bottom].uv.lerp(ring[top].uv, t),
                    });
                    row_ca.push(self.attrs.lerp_corner(&ring_ca[bottom], &ring_ca[top], t));
                    continue;
                }
                let t = i as f32 / width as f32;
                let ends = [left.vertex, right.vertex];
                let vertex = self.add_altered(ends, t, alter.as_deref_mut(), (ends,t,false));
                row.push(Corner {
                    vertex,
                    uv: left.uv.lerp(right.uv, t),
                });
                row_ca.push(self.attrs.lerp_corner(left_ca, right_ca, t));
            }
            if width > 0 {
                row.push(right);
                row_ca.push(right_ca.clone());
            }
            for i in 0..width {
                if tri {
                    self.faces.push(f.child([last[i], last[i + 1], row[i]]));
                    self.attrs.push_face_rows(
                        f_attr,
                        [&last_ca[i], &last_ca[i + 1], &row_ca[i]].into_iter().map(Vec::as_slice),
                    );
                    self.faces
                        .push(f.child([row[i], last[i + 1], row[i + 1]]));
                    self.attrs.push_face_rows(
                        f_attr,
                        [&row_ca[i], &last_ca[i + 1], &row_ca[i + 1]].into_iter().map(Vec::as_slice),
                    );
                } else {
                    self.faces
                        .push(f.child([last[i], last[i + 1], row[i + 1], row[i]]));
                    self.attrs.push_face_rows(
                        f_attr,
                        [&last_ca[i], &last_ca[i + 1], &row_ca[i + 1], &row_ca[i]].into_iter().map(Vec::as_slice),
                    );
                }
            }
            if tri {
                self.faces
                    .push(f.child([last[width], last[width + 1], row[width]]));
                self.attrs.push_face_rows(
                    f_attr,
                    [&last_ca[width], &last_ca[width + 1], &row_ca[width]].into_iter().map(Vec::as_slice),
                );
            }
            std::mem::swap(&mut last, &mut row);
            std::mem::swap(&mut last_ca, &mut row_ca);
        }
    }
}