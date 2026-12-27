use super::{Corner, Edge, EditSelection, LIMIT, Mesh, attrs::AttrElem, edge_loop_edit::edge_chains, key};
use anyhow::{Result, ensure};
use glam::{Quat, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};

pub(super) fn rim_center(verts: &[usize], positions: &[Vec3]) -> Vec3 {
    let (mut sum, mut total) = (Vec3::ZERO, 0.);
    for (&a,&b) in verts.iter().zip(verts.iter().cycle().skip(1)) {
        let [a,b]=[positions[a],positions[b]];
        let w=a.distance(b);
        sum+=(a+b)*w;
        total+=w;
    }
    if total==0. {Vec3::ZERO} else {sum*(0.5/total)}
}

fn rim_normal(verts: &[usize], positions: &[Vec3], aligned: Vec3) -> Vec3 {
    let pairs=||verts.iter().zip(verts.iter().cycle().skip(1)).map(|(&a,&b)|(positions[a],positions[b]));
    let v=pairs().map(|(a,b)|a.cross(b)).sum::<Vec3>();
    if v.length_squared()>1e-20 {return v.normalize();}
    aligned_normal(verts,positions,aligned)
}

pub(super) fn aligned_normal(verts:&[usize],positions:&[Vec3],aligned:Vec3)->Vec3 {
    let v=verts.iter().zip(verts.iter().cycle().skip(1)).map(|(&a,&b)| {
        let d=positions[b]-positions[a];
        d.cross(aligned.cross(d))
    }).sum::<Vec3>();
    if v.length_squared()>1e-20 {v.normalize()}else{Vec3::Z}
}

fn bezier(a:Vec3,b:Vec3,na:Vec3,nb:Vec3,smooth:f32) -> [Vec3;4] {
    let dot=na.dot(nb);
    let scale=if dot<0. {1.333333*(1.+dot)-0.75*dot}else{1.333333};
    let axis=na.cross(nb);
    let length2=axis.length_squared();
    let delta=b-a;
    let d=if length2>f32::EPSILON {delta-axis*(delta.dot(axis)/length2)} else {delta};
    let h=d.length()*0.5*scale*smooth;
    [a,a+na*h,b+nb*h,b]
}

fn point([a,h,j,b]:[Vec3;4],t:f32) -> Vec3 {
    let u=1.-t;
    a*(u*u*u)+h*(3.*u*u*t)+j*(3.*u*t*t)+b*(t*t*t)
}

fn profile(mode:&str,t:f32) -> f32 {
    let x=1.-2.*(t-0.5).abs();
    match mode {
        "SMOOTH"=>3.*x*x-2.*x*x*x,
        "SPHERE"=>(2.*x-x*x).sqrt(),
        "ROOT"=>x.sqrt(),
        "SHARP"=>x*x,
        "INVERSE_SQUARE"=>x*(2.-x),
        _=>x,
    }
}

fn order_rim(a:&[usize], b:&mut [usize], closed:bool, edges:&FxHashMap<Edge,usize>) {
    let linked=|a,b|edges.contains_key(&key(a,b));
    if closed {
        if let Some(i)=b.iter().position(|&v|linked(a[0],v)) {b.rotate_left(i);}
        if !linked(a[1],b[1]) && linked(a[1],b[b.len()-1]) {b[1..].reverse();}
    } else if !linked(a[0],b[0]) {b.reverse();}
}

struct RingPair {
    rails: Vec<(usize,bool)>,
    faces: Vec<usize>,
    centers:[Vec3;2],
    directions:[Vec3;2],
    normals: FxHashMap<usize,Vec3>,
}

#[derive(Clone)]
struct Loop {
    corner: Corner,
    attrs: Vec<AttrElem>,
    next:usize,
    prev:usize,
}

struct FaceLoop { first:usize,id:usize,len:usize }

impl Mesh {
    pub fn subdivide_edit_edge_ring(&mut self,s:&EditSelection,cuts:usize,mode:&str,smooth:f32,shape:&str,amount:f32)->Result<bool> {
        if cuts==0 || s.domain_ids(1).nth(1).is_none() {return Ok(false);}
        let uses=self.uses();
        let indices:FxHashMap<_,_>=self.edges.iter().enumerate().map(|(i,&[a,b])|(key(a,b),i)).collect();
        let mut rim=vec![false;self.edges.len()];
        let mut out=vec![false;self.faces.len()];
        for edge in s.domain_ids(1) {
            let [a,b]=self.edges[edge];
            let Some(radial)=uses.get(&key(a,b)) else {continue;};
            for &(i,_) in radial {
                let f=&self.faces[i];
                if out[i] || f.corners.len()>4 {continue;}
                let mut edge_ids=[0;4];
                let mut rings=0;
                for (j,(a,b)) in f.pairs().enumerate() {
                    let e=indices[&key(a.vertex,b.vertex)];
                    edge_ids[j]=e;
                    rings+=usize::from(s.flags[1][e]!=0);
                }
                if rings<2 {continue;}
                out[i]=true;
                for &e in &edge_ids[..f.corners.len()] {rim[e]=s.flags[1][e]==0;}
            }
        }
        let ids:Vec<_>=rim.iter().enumerate().filter_map(|(i,&r)|r.then_some(i)).collect();
        if ids.len()<2 {return Ok(false);}
        let mut disk:Vec<Vec<usize>>=vec![Vec::new();self.positions.len()];
        for (e,&[a,b]) in self.edges.iter().enumerate() {disk[a].push(e);disk[b].push(e);}
        let rims=edge_chains(|i|self.edges[i],&ids,self.positions.len());
        let rims:Vec<_>=rims.into_iter().filter(|r|r.verts.iter().all(|&v|disk[v].iter().filter(|&&e|rim[e]).take(3).count()<=2)).collect();
        if rims.len()<2 {return Ok(false);}
        let mut membership=vec![usize::MAX;self.positions.len()];
        for (i,r) in rims.iter().enumerate() {for &v in &r.verts {membership[v]=i;}}
        let other=|e:usize,v:usize|self.edges[e][usize::from(self.edges[e][0]==v)];
        let mut pairs=Vec::new();
        let mut seen=FxHashSet::default();
        if rims.len()==2 {pairs.push([0,1]);}
        else {
            for (a,r) in rims.iter().enumerate() {
                let v=r.verts[0];
                for &e in &disk[v] {
                    if s.flags[1][e]==0 {continue;}
                    let b=membership[other(e,v)];
                    if b==a || b==usize::MAX {continue;}
                    let pair=key(a,b);
                    if seen.insert(pair) {pairs.push(pair);}
                }
            }
        }
        if pairs.is_empty() {return Ok(false);}
        let normals=(mode=="SURFACE").then(||self.faces.iter().map(|f|f.area(&self.positions).normalize_or_zero()).collect::<Vec<_>>());
        let mut plans=Vec::new();
        let mut used=FxHashSet::default();
        for [a,b] in pairs {
            let [ra,rb]=[&rims[a],&rims[b]];
            let linked=|v:usize,r|disk[v].iter().any(|&e|membership[other(e,v)]==r);
            if !ra.verts.iter().all(|&v|linked(v,b)) || !rb.verts.iter().all(|&v|linked(v,a)) {continue;}
            let p=&self.positions;
            let mut ordered=rb.verts.clone();
            order_rim(&ra.verts,&mut ordered,ra.closed&&rb.closed,&indices);
            let centers=[rim_center(&ra.verts,p),rim_center(&ordered,p)];
            let delta=centers[1]-centers[0];
            let d=delta.normalize_or_zero();
            let mut directions=[rim_normal(&ra.verts,p,d),rim_normal(&ordered,p,d)];
            if directions[0].dot(delta)<0. {directions[0]=-directions[0];}
            if directions[1].dot(delta)>0. {directions[1]=-directions[1];}
            let mut rails=Vec::new();
            let mut faces=Vec::new();
            let mut seen_face=FxHashSet::default();
            for &v in &ra.verts {
                for &i in &disk[v] {
                    let w=other(i,v);
                    if membership[w]!=b || !used.insert(i) {continue;}
                    rails.push((i,self.edges[i][0]==v));
                    if let Some(radial)=uses.get(&key(v,w)) {
                        faces.extend(radial.iter().filter_map(|&(f,_)|(out[f]&&seen_face.insert(f)).then_some(f)));
                    }
                }
            }
            if rails.is_empty() {continue;}
            let mut tangents=FxHashMap::default();
            if let Some(normals)=&normals {
                for &v in ra.verts.iter().chain(&rb.verts) {
                    let (mut inner,mut outer)=(Vec3::ZERO,Vec3::ZERO);
                    let (mut has_inner,mut has_outer,mut shared_outer)=(false,false,false);
                    for &e in &disk[v] {
                        if !rim[e] {continue;}
                        let Some(radial)=uses.get(&key(v,other(e,v))) else {continue;};
                        for &(f,j) in radial {
                            let face=&self.faces[f];
                            let [x,y]=[face.corners[j].vertex,face.corners[(j+1)%face.corners.len()].vertex];
                            let tangent=(p[x]-p[y]).cross(normals[f]).normalize_or_zero();
                            if face.corners.iter().all(|c|matches!(membership[c.vertex],r if r==a || r==b)) {
                                has_inner=true;
                                inner+=tangent;
                            } else {
                                has_outer=true;
                                shared_outer|=out[f];
                                outer+=tangent;
                            }
                        }
                    }
                    let tangent=if has_inner&&shared_outer {(inner.normalize_or_zero()-outer.normalize_or_zero()).normalize_or_zero()}
                        else if has_outer {(-outer).normalize_or_zero()} else {inner.normalize_or_zero()};
                    tangents.insert(v,tangent);
                }
            }
            plans.push(RingPair {rails,faces,centers,directions,normals:tangents});
        }
        if plans.is_empty() {return Ok(false);}
        let total_rails:usize=plans.iter().map(|p|p.rails.len()).sum();
        let total_faces:usize=plans.iter().map(|p|p.faces.len()).sum();
        ensure!(self.positions.len()+total_rails*cuts<=LIMIT && self.faces.len()+total_faces*cuts<=LIMIT,"ring subdivision budget exceeded");
        let mut split=FxHashMap::default();
        let mut pending=Vec::new();
        let mut seen_faces=FxHashSet::default();
        let mut edge_flags=s.flags[1].clone();
        let mut edge_hidden=s.hidden[1].clone();
        let old_vert=self.positions.len();
        for p in plans {
            let [a,b]=p.centers;
            let [na,nb]=p.directions;
            let spline=bezier(a,b,na,nb,smooth);
            let size=|t|1.+amount*profile(shape,t);
            let step=1./(cuts+1) as f32;
            let centers:Vec<_>=if mode=="PATH" || (mode=="SURFACE" && amount!=0.) {
                (0..cuts+2).map(|j|point(spline,j as f32*step)).collect()
            }else{Vec::new()};
            let frames:Vec<_>=if mode=="PATH" {
                let normal=na.try_normalize().unwrap_or(Vec3::Z);
                let dirs=std::iter::once(normal).chain(centers.windows(3).map(|w| {
                    ((w[1]-w[0]).normalize_or_zero()+(w[2]-w[1]).normalize_or_zero()).normalize_or_zero()
                })).chain(std::iter::once(-nb));
                let mut previous=normal;
                let mut rotation=Quat::from_rotation_arc(Vec3::Z,normal);
                dirs.map(|dir| {
                    if let Some(dir)=dir.try_normalize() {
                        rotation=(Quat::from_rotation_arc(previous,dir)*rotation).normalize();
                        previous=dir;
                    }
                    rotation
                }).collect()
            }else{Vec::new()};
            for (e,forward) in p.rails.into_iter().rev() {
                let [v,w]=self.edges[e];
                let [x,y]=if forward {[v,w]}else{[w,v]};
                let [px,py]=[self.positions[x],self.positions[y]];
                let curve=(mode=="SURFACE").then(||bezier(px,py,p.normals[&x],p.normals[&y],smooth));
                let start=self.positions.len();
                let mut from=w;
                for j in 0..cuts {
                    let i=if forward {cuts-j}else{j+1};
                    let t=i as f32*step;
                    let flat=px.lerp(py,t);
                    let scale=size(t);
                    let dst=match mode {
                        "PATH"=> {
                            let u=frames[0].conjugate()*(px-a);
                            let v=frames[cuts+1].conjugate()*(py-b);
                            let mut q=u.lerp(v,t);
                            q.x*=scale;q.y*=scale;
                            centers[i]+frames[i]*q
                        },
                        "SURFACE"=> {
                            let q=point(curve.unwrap(),t);
                            if amount==0. {q}else{centers[i].lerp(q,scale)}
                        },
                        _=>a.lerp(b,t).lerp(flat,scale),
                    };
                    let q=self.add_lerp(x,y,t,dst);
                    if flat!=dst {self.attrs.offset_untransformed_shape_keys(q,flat-dst);}
                    self.edges.push([from,q]);
                    edge_flags.push(s.flags[1][e]);
                    edge_hidden.push(s.hidden[1][e]);
                    from=q;
                }
                self.edges[e]=[v,from];
                let chain:Vec<_>=std::iter::once(v).chain((start..start+cuts).rev()).chain(std::iter::once(w)).collect();
                let k=key(v,w);
                self.attrs.propagate_edge_split(k,&chain);
                for attr in &mut self.attrs.edge_attrs {attr.values.remove(&k);}
                split.insert(k,(v,start));
            }
            pending.extend(p.faces.into_iter().rev().filter(|&f|seen_faces.insert(f)));
        }
        let mut affected=FxHashMap::<usize,usize>::default();
        for edge in split.keys() {
            if let Some(radial)=uses.get(edge) {
                for &(f,_) in radial {*affected.entry(f).or_default()+=1;}
            }
        }
        let mut hidden_faces=s.hidden[2].clone();
        let mut temp=Vec::new();
        for (&f,&n) in &affected {
            if seen_faces.contains(&f) {continue;}
            self.ring_face_loops(f,n,cuts,&split,&mut temp);
            self.write_ring_face(f,&temp,0,temp.len());
        }
        for f in pending {
            let Some(&n)=affected.get(&f) else {continue;};
            let rim_start=self.faces[f].pairs().position(|(a,b)|rim[indices[&key(a.vertex,b.vertex)]]);
            let Some(rim_start)=rim_start else {
                self.ring_face_loops(f,n,cuts,&split,&mut temp);
                self.write_ring_face(f,&temp,0,temp.len());
                continue;
            };
            let first_vertex=self.faces[f].corners[rim_start].vertex;
            self.ring_face_loops(f,n,cuts,&split,&mut temp);
            let rim_loop=temp.iter().position(|l|l.corner.vertex==first_vertex).unwrap();
            let face_data=self.attrs.capture_face(f);
            let mut active=FaceLoop {first:0,len:temp.len(),id:f};
            let mut cut=rim_loop;
            for _ in 0..cuts {
                let a=temp[cut].prev;
                let b=temp[temp[cut].next].next;
                if a==b || temp[a].next==b || temp[a].prev==b {break;}
                let ap=temp[a].prev;
                let bp=temp[b].prev;
                let short=[a,temp[a].next,temp[temp[a].next].next];
                let contains=short.contains(&active.first);
                let duplicate_b=temp.len();
                let duplicate_a=duplicate_b+1;
                temp.push(Loop {next:a,prev:bp,..temp[b].clone()});
                temp.push(Loop {next:b,prev:ap,..temp[a].clone()});
                temp[a].prev=duplicate_b;temp[b].prev=duplicate_a;
                temp[ap].next=duplicate_a;temp[bp].next=duplicate_b;
                self.edges.push([temp[a].corner.vertex,temp[b].corner.vertex]);
                edge_flags.push(0);edge_hidden.push(0);
                let new_first=if !contains {active.first}
                    else if temp[active.first].prev==duplicate_b {temp[duplicate_a].prev}
                    else if temp[active.first].next==duplicate_b {temp[duplicate_a].next}else{duplicate_a};
                let old_first=if contains {active.first}
                    else if temp[active.first].prev==duplicate_a {temp[duplicate_b].prev}
                    else if temp[active.first].next==duplicate_a {temp[duplicate_b].next}else{duplicate_b};
                let new_id=self.faces.len();
                self.faces.push(self.faces[f].child([]));
                self.attrs.push_face(&face_data,&[]);
                hidden_faces.push(s.hidden[2][f]);
                let old=FaceLoop {first:old_first,len:4,id:active.id};
                let new=FaceLoop {first:new_first,len:active.len-2,id:new_id};
                if new.len<old.len {
                    self.write_ring_face(new.id,&temp,new.first,new.len);
                    active=old;
                    cut=duplicate_b;
                } else {
                    self.write_ring_face(old.id,&temp,old.first,old.len);
                    active=new;
                    cut=duplicate_a;
                }
            }
            self.write_ring_face(active.id,&temp,active.first,active.len);
        }
        let mut state=EditSelection::from_mesh(self);
        state.flags[0][old_vert..].fill(0);
        state.flags[1]=edge_flags;
        state.hidden[1]=edge_hidden;
        state.flags[2][s.flags[2].len()..].fill(0);
        state.hidden[2]=hidden_faces;
        state.attach(self);
        Ok(true)
    }

    fn ring_face_loops(&self,f:usize,n:usize,cuts:usize,split:&FxHashMap<Edge,(usize,usize)>,out:&mut Vec<Loop>) {
        out.clear();
        let face=&self.faces[f];
        let len=face.corners.len()+n*cuts;
        out.reserve(len);
        let rows=self.attrs.capture_face_corners(f,face.corners.len());
        for (j,(a,b)) in face.pairs().enumerate() {
            out.push(Loop {corner:a,attrs:rows[j].clone(),next:0,prev:0});
            if let Some(&(forward,first))=split.get(&key(a.vertex,b.vertex)) {
                let next=(j+1)%rows.len();
                for k in 1..=cuts {
                    let t=k as f32/(cuts+1) as f32;
                    let id=if a.vertex==forward {first+cuts-k}else{first+k-1};
                    out.push(Loop {corner:Corner {vertex:id,uv:a.uv.lerp(b.uv,t)},attrs:self.attrs.lerp_corner(&rows[j],&rows[next],t),next:0,prev:0});
                }
            }
        }
        for (i,l) in out.iter_mut().enumerate() {l.next=(i+1)%len;l.prev=(i+len-1)%len;}
    }

    fn write_ring_face(&mut self,f:usize,loops:&[Loop],first:usize,len:usize) {
        let order=||std::iter::successors(Some(first),|&i|Some(loops[i].next)).take(len);
        let corners=&mut self.faces[f].corners;
        corners.clear();
        corners.extend(order().map(|i|loops[i].corner));
        for (j,a) in self.attrs.corner_attrs.iter_mut().enumerate() {
            a.values[f].clear();
            a.values[f].extend(order().map(|i|loops[i].attrs[j]));
        }
    }
}
