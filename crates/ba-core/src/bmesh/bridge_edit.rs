use super::{EditSelection, Edge, Face, LIMIT, Mesh, edge_loop_edit::{Chain,edge_chains}, flag, integer, key, number, ring_subdivide::{aligned_normal,rim_center}};
use anyhow::{Result, ensure};
use glam::Vec3;
use rustc_hash::FxHashSet;
use serde_json::Value;
use std::collections::BTreeMap;

fn pairs(verts:&[usize],closed:bool)->impl Iterator<Item=(usize,usize)>+'_ {
    verts.iter().copied().zip(verts.iter().copied().cycle().skip(1)).take(verts.len()-usize::from(!closed))
}

fn closed_normal(v:&[usize],p:&[Vec3])->Vec3 {
    pairs(v,true).map(|(a,b)|p[a].cross(p[b])).sum::<Vec3>().try_normalize().unwrap_or(Vec3::Z)
}

fn ordered(loops:&[Chain],centers:&[Vec3],positions:&[Vec3],pairs:bool)->Vec<usize> {
    if loops.len()<=2 {return (0..loops.len()).collect();}
    let mean=centers.iter().copied().sum::<Vec3>()/loops.len() as f32;
    let first=(0..loops.len()).reduce(|a,b|if mean.distance_squared(centers[b])>mean.distance_squared(centers[a]) {b}else{a}).unwrap();
    let normals=pairs.then(||loops.iter().map(|c|closed_normal(&c.verts,positions)).collect::<Vec<_>>());
    let mut prev=first;
    let mut seen=vec![false;loops.len()];
    seen[first]=true;
    let mut order=vec![first];
    while order.len()<loops.len() {
        let cost=|i| {
            let delta:Vec3=centers[prev]-centers[i];
            if let Some(normals)=&normals {
                let d=delta.normalize_or_zero();
                delta.length()*(2.-d.dot(normals[prev]).abs()-d.dot(normals[i]).abs())
            }else{delta.length_squared()}
        };
        let next=(0..loops.len()).filter(|&i|!seen[i]).reduce(|a,b|if cost(b)<cost(a) {b}else{a}).unwrap();
        order.push(next);
        seen[next]=true;
        prev=next;
    }
    order
}

fn expand(v:&mut Vec<usize>,n:usize) {
    if v.len()==n {return;}
    let mut copies=1;
    while v.len()*copies*2<n {copies*=2;}
    let src=v.len()*copies;
    let extra=n-src;
    let mut more=(0..extra).map(|i|((2*i+1)*src-1)/(2*extra)).peekable();
    let mut row=Vec::with_capacity(n);
    for i in 0..src {
        row.push(v[i/copies]);
        if more.next_if_eq(&i).is_some() {row.push(v[i/copies]);}
    }
    *v=row;
}

impl Mesh {
    pub fn bridge_edit(&mut self,opts:&Value,selection:&EditSelection,mode:u8)->Result<bool> {
        if selection.domain_ids(0).next().is_none() {return Ok(false);}
        let uses=self.uses();
        let face_selected=selection.domain_ids(2).next().is_some();
        let mut selected=FxHashSet::default();
        let mut remove=FxHashSet::default();
        for i in selection.domain_ids(1) {
            let [a,b]=self.edges[i];
            let e=key(a,b);
            if let Some(r)=uses.get(&e).filter(|r|face_selected&&r.len()>1) {
                let mut exterior=false;
                for &(f,_) in r {
                    if selection.flags[2][f]!=0 {remove.insert(f);}else{exterior=true;}
                }
                if !exterior {continue;}
            }
            selected.insert(e);
        }
        let changed=!remove.is_empty();
        let ids:Vec<_>=self.edges.iter().enumerate().filter_map(|(i,&[a,b])|selected.contains(&key(a,b)).then_some(i)).collect();
        let mut degree=vec![0u32;self.positions.len()];
        for &i in &ids {for v in self.edges[i] {degree[v]+=1;}}
        let mut loops=edge_chains(|i|self.edges[i],&ids,self.positions.len());
        loops.retain(|r|r.verts.iter().all(|&v|degree[v]<=2));
        if changed {
            let mut orphan=vec![false;self.positions.len()];
            let kill:Vec<_>=self.edges.iter().map(|&[a,b]| {
                let erase=uses.get(&key(a,b)).is_some_and(|r|r.len()>1 && r.iter().all(|&(f,_)|remove.contains(&f)));
                if erase {orphan[a]=true;orphan[b]=true;}
                erase
            }).collect();
            self.retain_edges(|i,_|!kill[i]);
            self.retain_faces(|i|!remove.contains(&i));
            for e in &self.edges {for &v in e {orphan[v]=false;}}
            if orphan.iter().any(|&b|b) {
                let remap=self.compact_vertices(orphan.iter().map(|&b|!b).collect()).unwrap();
                loops.retain_mut(|r| {
                    if r.verts.iter().any(|&v|remap[v]==usize::MAX) {return false;}
                    for v in &mut r.verts {*v=remap[*v];}
                    true
                });
            }
        }
        let pair_mode=opts["type"]=="PAIRS";
        let merge=flag(opts,"use_merge",false);
        let cyclic=opts["type"]=="CLOSED" && !merge;
        if loops.len()<2 || (pair_mode&&loops.len()%2!=0) || (merge&&loops.iter().any(|l|l.verts.len()!=loops[0].verts.len())) {
            return Ok(changed);
        }
        let centers:Vec<_>=loops.iter().map(|c|rim_center(&c.verts,&self.positions)).collect();
        let order=ordered(&loops,&centers,&self.positions,pair_mode);
        let n=order.len();
        let pair_count=if pair_mode {n/2}else if cyclic&&n>2 {n}else{n-1};
        let factor=number(opts,"merge_factor",0.5);
        let twist=opts.get("twist_offset").map(integer).transpose()?.unwrap_or(0);
        let mut selected_faces=FxHashSet::default();
        let mut rails=FxHashSet::default();
        let mut merge_map:Vec<_>=if merge {(0..self.positions.len()).collect()}else{Vec::new()};
        let mut edge_keys:FxHashSet<_>=self.edges.iter().map(|&[a,b]|key(a,b)).collect();
        let mut uses=if changed {self.uses()}else{uses};
        for i in 0..pair_count {
            let j=if pair_mode {2*i}else{i};
            let [mut first,mut second]=[order[j],order[(j+1)%n]];
            if loops[first].verts.len()<loops[second].verts.len() {std::mem::swap(&mut first,&mut second);}
            let closed=loops[first].closed&&loops[second].closed;
            let [mut a,mut b]=[loops[first].verts.clone(),loops[second].verts.clone()];
            let dir=centers[first]-centers[second];
            let pos=&self.positions;
            let [an,mut bn]=if closed {[closed_normal(&a,pos),closed_normal(&b,pos)]}else{
                let axis=dir.normalize_or_zero();
                let da=pos[a[0]]-pos[*a.last().unwrap()];
                let db=pos[b[0]]-pos[*b.last().unwrap()];
                let [xa,xb]=[da-axis*da.dot(axis),db-axis*db.dot(axis)];
                if if xa==Vec3::ZERO || xb==Vec3::ZERO {da.dot(db)<0.}else{xa.dot(xb)<0.} {b.reverse();}
                [aligned_normal(&a,pos,axis),aligned_normal(&b,pos,axis)]
            };
            let [dot_a,dot_b]=[an.dot(dir),bn.dot(dir)];
            let eps=1e-5;
            if if dir.length_squared()<eps || (dot_a.abs()<eps && dot_b.abs()<eps) {an.dot(bn)<0.}else{(dot_a<0.)!=(dot_b<0.)} {
                b.reverse();bn=-bn;
            }
            if !merge {
                if (an+bn).dot(dir)<0. {a.reverse();b.reverse();}
                let votes=|row:&[usize],sign:i32|pairs(row,closed).filter_map(|(a,b)| {
                    let &[(f,k)]=uses.get(&key(a,b))?.as_slice() else {return None;};
                    Some(if self.faces[f].corners[k].vertex==a {sign}else{-sign})
                }).sum::<i32>();
                let [mut va,mut vb]=[votes(&a,1),votes(&b,-1)];
                let fa=dot_a.abs()<eps&&va<0;
                let fb=dot_b.abs()<eps&&vb<0;
                if fa {va=-va;}
                if fb {vb=-vb;}
                let flip=va+vb<0;
                if fa!=flip {a.reverse();}
                if fb!=flip {b.reverse();}
            }
            let unequal=a.len()!=b.len();
            expand(&mut b,a.len());
            if closed {
                let mut best=f32::INFINITY;
                let mut at=0;
                for offset in 0..b.len() {
                    let mut d=0.;
                    for (&a,&b) in a.iter().zip(b[offset..].iter().chain(&b[..offset])) {
                        d+=pos[a].distance(pos[b]);
                        if d>=best {break;}
                    }
                    if d<best {best=d;at=offset;}
                }
                // BLI_rfindlink counts backward starting at the last node.
                let n = b.len() as i64;
                let back = if twist == 0 { 0 } else { 1 + twist.rem_euclid(n) };
                b.rotate_left((at as i64 - back).rem_euclid(n) as usize);
            }
            if merge {
                let resolve=|mut v:usize,map:&[usize]| {while map[v]!=v {v=map[v];}v};
                for (&a,&b) in a.iter().zip(&b) {
                    let a=resolve(a,&merge_map);let b=resolve(b,&merge_map);
                    if a==b {continue;}
                    self.positions[b]=self.positions[a].lerp(self.positions[b],factor);
                    self.attrs.blend_vert_into(b,&[(a,1.-factor),(b,factor)]);
                    merge_map[a]=b;
                }
                continue;
            }
            let count=a.len()-usize::from(!closed);
            ensure!(self.faces.len()+count*2<=LIMIT,"bridge exceeds mesh budget");
            let donor=|v,w,uses:&BTreeMap<Edge,Vec<(usize,usize)>>,faces:&[Face]| {
                if let Some(&(f,k))=uses.get(&key(v,w)).and_then(|r|r.first()) {
                    let face=&faces[f];
                    Some((f,if face.corners[k].vertex==v {k}else{(k+1)%face.corners.len()}))
                } else {
                    faces.iter().enumerate().find_map(|(i,f)|f.corners.iter().position(|c|c.vertex==v).map(|k|(i,k)))
                }
            };
            let mut batch=Vec::new();
            for k in 0..count {
                let n=(k+1)%a.len();
                let (x,y,z,w)=(b[k],b[n],a[n],a[k]);
                let row=[(x,y),(y,x),(z,w),(w,z)];
                let corners:Vec<_>=if x!=y {row.to_vec()}else{vec![row[0],row[2],row[3]]};
                if corners.iter().enumerate().any(|(i,p)|corners[..i].iter().any(|q|q.0==p.0)) {continue;}
                let mut src:Vec<_>=corners.iter().map(|&(v,w)|donor(v,w,&uses,&self.faces)).collect();
                let end=src.len()-1;
                let example=src[end].or(src[end-1]).or(src[0]).or(src[usize::from(x!=y)]).map(|(f,_)|f);
                src[end]=src[end].or(src[end-1]);
                src[end-1]=src[end-1].or(src[end]);
                if x!=y {
                    src[0]=src[0].or(src[1]);
                    src[1]=src[1].or(src[0]);
                }
                let mut face=Face::new(corners.iter().map(|p|p.0));
                let data=example.map(|f|self.attrs.capture_face(f)).unwrap_or_else(||self.attrs.default_face());
                if let Some(existing)=uses.get(&key(face.corners[0].vertex,face.corners[1].vertex)).and_then(|r|r.iter().find_map(|&(f,_)| {
                    let that=&self.faces[f];
                    (that.corners.len()==face.corners.len() && that.corners.iter().all(|c|face.corners.iter().any(|v|v.vertex==c.vertex))).then_some(f)
                })) {
                    if let Some(f)=example.filter(|&f|f!=existing) {
                        self.faces[existing].material=self.faces[f].material;
                        self.faces[existing].smooth=self.faces[f].smooth;
                        for (layer,value) in self.attrs.face_attrs.iter_mut().zip(data) {layer.values[existing]=value;}
                    }
                    batch.push(existing);
                    continue;
                }
                if let Some(f)=example {face.material=self.faces[f].material;face.smooth=self.faces[f].smooth;}
                let rows:Vec<_>=src.into_iter().zip(&mut face.corners).map(|(src,c)| {
                    if let Some((f,j))=src {
                        c.uv=self.faces[f].corners[j].uv;
                        self.attrs.corner_attrs.iter().map(|a|a.values[f][j]).collect()
                    }else{self.attrs.default_corner()}
                }).collect();
                let id=self.faces.len();
                let len=face.corners.len();
                for k in 0..len {
                    let j=(k+len-1)%len;
                    let (u,v)=(face.corners[j].vertex,face.corners[k].vertex);
                    let pair=key(u,v);
                    if edge_keys.insert(pair) {self.edges.push([u,v]);}
                    uses.entry(pair).or_default().push((id,j));
                }
                self.attrs.push_face(&data,&rows);
                self.faces.push(face);
                batch.push(id);
            }
            if unequal&&!batch.is_empty() {
                batch.sort_unstable();
                batch.dedup();
                let first=self.faces.len();
                self.triangulate_faces(batch.iter().copied(),"BEAUTY",true,&mut edge_keys,false)?;
                batch.extend(first..self.faces.len());
                let mut state=EditSelection::from_mesh(self);
                state.flags.iter_mut().for_each(|r|r.fill(0));
                let side:FxHashSet<_>=b.iter().copied().collect();
                for &f in &batch {state.flags[2][f]=1;}
                for (i,&[u,v]) in self.edges.iter().enumerate() {
                    if side.contains(&u)!=side.contains(&v) {state.flags[1][i]=1;}
                }
                if self.beautify_edit_triangles_between(&state,std::f32::consts::PI,Some(&side)) {
                    edge_keys=self.edges.iter().map(|&[u,v]|key(u,v)).collect();
                }
                uses=self.uses();
            }
            for f in batch {
                selected_faces.insert(f);
                for (u,v) in self.faces[f].pairs() {rails.insert(key(u.vertex,v.vertex));}
            }
            for (u,v) in pairs(&a,closed).chain(pairs(&b,closed)) {rails.remove(&key(u,v));}
        }
        if merge {
            for i in 0..merge_map.len() {
                let mut v=merge_map[i];
                while v!=merge_map[v] {v=merge_map[v];}
                merge_map[i]=v;
            }
            self.weld_preserving_targets(&merge_map);
        }else{
            let mut state=EditSelection::from_mesh(self);
            state.flags.iter_mut().for_each(|r|r.fill(0));
            for i in selected_faces {state.flags[2][i]=1;}
            let cuts=opts["number_cuts"].as_u64().unwrap_or(0) as usize;
            if cuts!=0 && !rails.is_empty() {
                state.attach(self);
                for (i,&[a,b]) in self.edges.iter().enumerate() {state.flags[1][i]=i32::from(rails.contains(&key(a,b)));}
                let start=self.faces.len();
                if self.subdivide_edit_edge_ring(&state,cuts,opts["interpolation"].as_str().unwrap_or("PATH"),
                    number(opts,"smoothness",1.),opts["profile_shape"].as_str().unwrap_or("SMOOTH"),number(opts,"profile_shape_factor",0.))? {
                    state=EditSelection::from_mesh(self);
                    state.flags[2][start..].fill(1);
                }
            }
            state.reconcile(self,mode|4);
            state.attach(self);
        }
        Ok(true)
    }
}
