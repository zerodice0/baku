use super::{Corner,EditSelection,Face,LIMIT,Mesh,edge_loop_edit::edge_chains,flag,integer,key};
use anyhow::{Result,ensure};
use glam::{Mat3,Vec2,Vec3};
use rustc_hash::FxHashSet;
use super::editor_topology::{apply_swaps, swap_order};
use serde_json::Value;

fn walk(row:&[usize])->impl Iterator<Item=(usize,usize)>+'_ {row.windows(2).map(|v|(v[0],v[1]))}

struct Slots {
    free: Vec<usize>,
    next: usize,
}

impl Slots {
    fn allocate(&mut self) -> usize {
        self.free.pop().unwrap_or_else(|| {
            let at = self.next;
            self.next += 1;
            at
        })
    }
}

fn route(adj:&[Vec<usize>],start:usize,end:usize)->Option<Vec<usize>> {
    let mut pending=vec![start];
    let mut prev=vec![usize::MAX;adj.len()];
    prev[start]=start;
    let mut i=0;
    while i<pending.len() {
        let v=pending[i];
        if v==end {break;}
        for &w in &adj[v] {if prev[w]==usize::MAX {prev[w]=v;pending.push(w);}}
        i+=1;
    }
    if prev[end]==usize::MAX {return None;}
    let mut row=vec![end];
    let mut v=end;
    while v!=start {v=prev[v];row.push(v);}
    row.reverse();
    Some(row)
}

fn weights(x:f32,y:f32)->[f32;4] {
    let d=[y,x,1.-y,1.-x];
    if let Some(i)=d.iter().position(|&d|d<f32::EPSILON) {
        let mut w=[0.;4];w[i]=1.;return w;
    }
    let w=d.map(|d|d.recip());
    let total=w.iter().sum::<f32>();
    w.map(|w|w/total)
}

fn tri([a,b]:[Vec3;2],[c,d]:[Vec3;2],prev:Option<[Vec3;2]>,flip:bool)->[Vec3;3] {
    let norm=|x:Vec3,y:Vec3|(x.normalize_or_zero()+y.normalize_or_zero()).normalize_or_zero();
    let mut n=norm(c-a,d-b);
    if let Some([e,f])=prev {n=(n+norm(a-e,b-f)).normalize_or_zero();}
    [a,b,(a+b)*0.5+n*a.distance(b)*if flip {-1.}else{1.}]
}

struct RowFrame { matrix:Mat3,origin:Vec3,area:f32 }
impl RowFrame {
    fn new([a,b,c]:[Vec3;3])->Self {
        let u=b-a;let v=c-a;let cross=u.cross(v);
        Self {matrix:Mat3::from_cols(u,v,cross.normalize_or_zero()),origin:a,area:cross.length().sqrt()}
    }
    fn map(&self,other:&Self,p:Vec3)->Option<Vec3> {
        if self.area==0. || other.area==0. {return None;}
        let mut q=self.matrix.inverse()*(p-self.origin);
        q.z*=other.area/self.area;
        Some(other.origin+other.matrix*q)
    }
}

fn fit_len(row:&mut Vec<usize>,n:usize)->Vec<[usize;2]> {
    // The split vertices are collapsed after filling, so represent them by
    // their surviving endpoint while retaining the original edge for UVs.
    let mut old:Vec<_>=walk(row).map(|(a,b)|(a,key(a,b))).collect();
    let end=*row.last().unwrap();
    old.push((end,[usize::MAX;2]));
    let mut from_here=true;
    while old.len()<n {
        let src=old.len();
        let double=src*2<n;
        let extra=if double {src}else{n-src};
        let mut marked=(0..extra).map(|i|((2*i+1)*src-1)/(2*extra)).peekable();
        let mut out=Vec::with_capacity(src+extra);
        for (i,&(v,e)) in old.iter().enumerate() {
            if marked.next_if_eq(&i).is_none() {out.push((v,e));continue;}
            if i+1<src {
                out.push((v,e));
                out.push((if from_here {v}else{old[i+1].0},e));
            }else{
                let (prev,edge)=*out.last().unwrap();
                out.push((if from_here {v}else{prev},edge));
                out.push((v,e));
            }
            from_here=!from_here;
        }
        if double {from_here=!from_here;}
        old=out;
    }
    row.clear();
    row.extend(old.iter().map(|&(v,_)|v));
    old.pop();
    old.into_iter().map(|(_,e)|e).collect()
}

impl Mesh {
    pub fn grid_fill_edit(&mut self,opts:&Value,state:&EditSelection,material:u32)->Result<bool> {
        let uses=self.uses();
        let in_island=state.domain_ids(2).next().is_some();
        let selected=|f:usize|state.flags[2][f]!=0&&state.hidden[2][f]==0;
        let radial=|a,b|uses.get(&key(a,b)).into_iter().flatten().filter(|&&(f,_)|!in_island||selected(f));
        let ids:Vec<_>=if in_island {self.edges.iter().enumerate().filter_map(|(i,&[a,b])|
            (radial(a,b).take(2).count()==1).then_some(i)).collect()}
            else {state.domain_ids(1).collect()};
        if ids.is_empty() {return Ok(false);}
        let mut degree=vec![0usize;self.positions.len()];
        for &i in &ids {for v in self.edges[i] {degree[v]+=1;}}
        let mut loops=edge_chains(|i|self.edges[i],&ids,self.positions.len());
        if in_island && degree.iter().any(|&x|x>2) {return Ok(false);}
        loops.retain(|r|r.verts.iter().all(|&v|degree[v]<=2));
        let mut excluded=FxHashSet::default();
        if let [chain]=loops.as_mut_slice() {
            let len=chain.verts.len();
            if !chain.closed || len<4 || len%2!=0 {return Ok(false);}
            let angles=|v:&[usize]|(0..v.len()).map(|i| {
                let p=self.positions[v[i]];
                let u=(self.positions[v[(i+len-1)%len]]-p).normalize_or_zero();
                let w=(self.positions[v[(i+1)%len]]-p).normalize_or_zero();
                (std::f32::consts::PI-u.dot(w).clamp(-1.,1.).acos()).abs()
            }).collect::<Vec<_>>();
            let at=state.history.last().and_then(|&[d,i]|(d==0).then_some(i)).and_then(|v|chain.verts.iter().position(|&i|i==v))
                .unwrap_or_else(|| {
                    let angular=angles(&chain.verts);
                    (0..len).reduce(|a,b|if angular[b]>angular[a] {b}else{a}).unwrap()
                });
            let off=opts.get("offset").map(integer).transpose()?.unwrap_or(0);
            chain.verts.rotate_left((at as i64+off).rem_euclid(len as i64) as usize);
            let mut span=if let Some(s)=opts.get("span") {integer(s)?.clamp(1,(len/2-1) as i64) as usize}
                else {
                    let mut angular=angles(&chain.verts);
                    angular[0]=0.;angular[len/2]=0.;
                    let mut order:Vec<_>=(0..len).collect();
                    order.sort_by(|&a,&b|angular[b].total_cmp(&angular[a]));
                    if angular[order[0]]-angular[order[len-3]]>1e-3 {order[0]}else{len/4}
                };
            let start=if span>len/2 {span=len-span;len/2-span}else{0};
            for j in start..start+span {
                for i in [j,j+len/2] {excluded.insert(key(chain.verts[i],chain.verts[(i+1)%len]));}
            }
            let filtered:Vec<_>=ids.iter().copied().filter(|&i| {
                let [a,b]=self.edges[i];!excluded.contains(&key(a,b))
            }).collect();
            loops=edge_chains(|i|self.edges[i],&filtered,self.positions.len());
        }
        let [first,second]=loops.as_mut_slice() else {return Ok(false);};
        if first.closed || second.closed {return Ok(false);}
        let mut adj=vec![Vec::new();self.positions.len()];
        for (i,&[a,b]) in self.edges.iter().enumerate() {
            if state.hidden[1][i]!=0 {continue;}
            let radial=radial(a,b).take(2).count();
            if (in_island&&radial!=1)||radial>1 {continue;}
            adj[a].push(b);adj[b].push(a);
        }
        for (a,b) in walk(&first.verts).chain(walk(&second.verts)) {
            adj[a].retain(|&v|v!=b);adj[b].retain(|&v|v!=a);
        }
        let af=first.verts[0];let al=*first.verts.last().unwrap();
        let bf=second.verts[0];let bl=*second.verts.last().unwrap();
        let ab=|x,y|route(&adj,af,x).zip(route(&adj,al,y));
        let (mut left,mut right)=if let Some(routes)=ab(bf,bl) {routes}
            else if let Some(routes)=ab(bl,bf) {second.verts.reverse();routes}
            else {return Ok(false);};
        let right_verts:FxHashSet<_>=right.iter().copied().collect();
        if left.iter().any(|v|right_verts.contains(v)) {return Ok(false);}
        let [bottom,top]=[&mut first.verts,&mut second.verts];
        let x=bottom.len().max(top.len());let y=left.len().max(right.len());
        if x<2 || y<2 {return Ok(false);}
        ensure!(self.positions.len()+x*y<=LIMIT && self.faces.len()+x*y<=LIMIT,"grid fill exceeds mesh budget");
        let vote=|row:&[usize],s:i32|walk(row).filter_map(|(a,b)| {
            let mut fs=radial(a,b);
            let &(f,j)=fs.next()?;
            if fs.next().is_some() {return None;}
            Some(if self.faces[f].corners[j].vertex==a {s}else{-s})
        }).sum::<i32>();
        let flip=vote(bottom,-1)+vote(top,1)+vote(&left,1)+vote(&right,-1)<0;
        let smooth=state.domain_ids(1).filter_map(|i| {
            let [a,b]=self.edges[i];uses.get(&key(a,b)).and_then(|r|r.last()).map(|&(f,_)|if self.faces[f].smooth {1}else{-1})
        }).sum::<i32>()>0;
        let src=|row:&[usize],edges:Vec<[usize;2]>|row.windows(2).zip(edges).map(|(r,[a,b])| {
            let &(f,j)=radial(a,b).next()?;
            let next=(j+1)%self.faces[f].corners.len();
            let slot=|v|if self.faces[f].corners[j].vertex==v {j}else{next};
            Some([(f,slot(r[0])),(f,slot(r[1]))])
        }).collect::<Vec<_>>();
        let [eb,el,et,er]=[fit_len(bottom,x),fit_len(&mut left,y),fit_len(top,x),fit_len(&mut right,y)];
        let mut donors=[src(bottom,eb),src(&left,el),src(top,et),src(&right,er)];
        let [db,dl,dt,dr]=&mut donors;
        for (a,b) in db.iter_mut().zip(dt).chain(dl.iter_mut().zip(dr)) {
            match (*a,*b) {
                (Some([u,v]),None)=>*b=Some([v,u]),
                (None,Some([u,v]))=>*a=Some([v,u]),
                _=>(),
            }
        }
        let [db,dl,dt,dr]=&donors;
        let pos=|u,v|self.positions[[left[v],right[v]][u]];
        let sides=|j:usize|[pos(0,j),pos(1,j)];
        let simple=flag(opts,"use_interp_simple",false);
        let top_frame=(!simple).then(||RowFrame::new(tri(sides(y-1),sides(y-2),None,true)));
        let bottom_frame=(!simple).then(||RowFrame::new(tri(sides(0),sides(1),None,false)));
        let mut grid=vec![0;x*y];
        grid[..x].copy_from_slice(bottom);
        grid[(y-1)*x..].copy_from_slice(top);
        for j in 0..y {grid[j*x]=left[j];grid[j*x+x-1]=right[j];}
        let mut rim=if in_island {bottom.iter().chain(top.iter()).chain(&left).chain(&right).copied().collect::<Vec<_>>()}else{Vec::new()};
        rim.sort_unstable();rim.dedup();
        let mut remap:Vec<_>=if in_island {(0..self.positions.len()).collect()}else{Vec::new()};
        ensure!(self.positions.len()+rim.len()+x*y<=LIMIT,"grid fill exceeds mesh budget");
        for &v in &rim {remap[v]=self.add_copy(v,self.positions[v]);}
        let old_vertices=remap.len();
        for j in 1..y-1 {
            let v=j as f32/(y-1) as f32;
            let sides=|j:usize|[self.positions[left[j]],self.positions[right[j]]];
            let frame=(!simple).then(||RowFrame::new(tri(sides(j),sides(j+1),Some(sides(j-1)),false)));
            for i in 1..x-1 {
                let u=i as f32/(x-1) as f32;
                let src=[bottom[i],left[j],top[i],right[j]];
                let w=weights(u,v);
                let p=src.into_iter().zip(w).map(|(v,w)|self.positions[v]*w).sum::<Vec3>();
                let p=frame.as_ref().and_then(|frame| {
                    let a=bottom_frame.as_ref()?.map(frame,self.positions[bottom[i]])?;
                    let b=top_frame.as_ref()?.map(frame,self.positions[top[i]])?;
                    Some(a.lerp(b,v))
                }).unwrap_or(p);
                let weights = std::array::from_fn::<_,4,_>(|k|(src[k],w[k]));
                self.attrs.push_interp_vert(&weights, &self.positions, p, None);
                grid[j*x+i]=self.positions.len();
                self.positions.push(p);
            }
        }
        let old_faces=self.faces.len();
        let original_edges=self.edges.len();
        let mut edge_rows=Vec::new();
        let mut edge_slots=Slots {free:Vec::new(),next:original_edges};
        let mut unused_split_slots=Vec::new();
        if in_island {
            edge_rows.extend(0..original_edges);
            // Duplicate the tagged island before deleting its old faces.
            // Edges reused by the fill retain these duplicate slots.
            for i in 0..original_edges {
                let [a,b]=self.edges[i];
                let Some(faces)=uses.get(&key(a,b)) else {continue;};
                if !faces.iter().any(|&(f,_)|selected(f)) {continue;}
                let slot=edge_slots.next;
                edge_slots.next+=1;
                if remap[a]!=a && remap[b]!=b {
                    let [u,v]=[remap[a],remap[b]];
                    self.attrs.propagate_edge_split(key(a,b), &[u,v]);
                    self.edges.push([u,v]);
                    edge_rows.push(slot);
                } else {
                    // Interior split edges that the new grid cannot reuse.
                    unused_split_slots.push(slot);
                }
                if faces.iter().all(|&(f,_)|selected(f)) {edge_slots.free.push(i);}
            }
        }
        let mut edges:FxHashSet<_>=self.edges.iter().map(|&[a,b]|key(a,b)).collect();
        let mut filled_edges=FxHashSet::default();
        for i in 0..x-1 {for j in 0..y-1 {
            let order=if flip {[(0,0),(0,1),(1,1),(1,0)]}else{[(1,0),(1,1),(0,1),(0,0)]};
            let donor=db[i].or(dl[j]).map(|v|v[0].0);
            let mut face=Face::new([]);
            let template=donor.map(|f|self.attrs.capture_face(f)).unwrap_or_else(||self.attrs.default_face());
            face.material=material;
            face.smooth=smooth||donor.is_some_and(|f|self.faces[f].smooth);
            let mut rows=Vec::with_capacity(4);
            for (dx,dy) in order {
                let vertex=grid[(j+dy)*x+i+dx];
                if face.corners.iter().any(|c|c.vertex==vertex) {continue;}
                let u=(i+dx) as f32/(x-1) as f32;
                let v=(j+dy) as f32/(y-1) as f32;
                let mut corner=Corner {vertex:remap.get(vertex).copied().unwrap_or(vertex),uv:Vec2::ZERO};
                let entries=match (db[i],dl[j],dt[i],dr[j]) {
                    (Some(a),Some(b),Some(c),Some(d))=>[a[dx],b[dy],c[dx],d[dy]].into_iter().zip(weights(u,v)).collect::<Vec<_>>(),
                    (Some(a),None,Some(c),None)=>vec![(a[dx],1.-v),(c[dx],v)],
                    (None,Some(b),None,Some(d))=>vec![(b[dy],1.-u),(d[dy],u)],
                    _=>Vec::new(),
                };
                let attr=if entries.is_empty() {self.attrs.default_corner()}else{
                    let source:Vec<_>=entries.into_iter().map(|((f,j),w)| {
                        corner.uv+=self.faces[f].corners[j].uv*w;
                        (self.attrs.corner_attrs.iter().map(|a|a.values[f][j]).collect::<Vec<_>>(),w)
                    }).collect();
                    self.attrs.bary_corner(&source.iter().map(|(row,w)|(row.as_slice(),*w)).collect::<Vec<_>>())
                };
                face.corners.push(corner);rows.push(attr);
            }
            if face.corners.len()<3 {continue;}
            let mut prev=face.corners.last().unwrap().vertex;
            for c in &face.corners {
                let edge=key(prev,c.vertex);
                if in_island {filled_edges.insert(edge);}
                if edges.insert(edge) {
                    self.edges.push([prev,c.vertex]);
                    if in_island {edge_rows.push(edge_slots.allocate());}
                }
                prev=c.vertex;
            }
            if in_island {
                // Blender reverses the selected faces after creating their edges.
                face.corners[1..].reverse();
                rows[1..].reverse();
            }
            self.attrs.push_face(&template,&rows);
            self.faces.push(face);
        }}
        let built=self.faces.len()-old_faces;
        let mut selected_rows=Vec::new();
        if in_island {
            let mut orphan=vec![false;old_vertices];
            let mut edge_order=Vec::with_capacity(self.edges.len());
            remap.extend(old_vertices..self.positions.len());
            for (i,&[a,b]) in self.edges.iter().enumerate() {
                if i<original_edges {
                    if uses.get(&key(a,b)).is_some_and(|r|r.iter().all(|&(f,_)|selected(f))) {
                        orphan[a]=true;orphan[b]=true;
                        continue;
                    }
                } else if !filled_edges.contains(&key(a,b)) {
                    unused_split_slots.push(edge_rows[i]);
                    continue;
                }
                edge_order.push(i);
            }
            unused_split_slots.sort_unstable();
            edge_slots.free.extend(unused_split_slots);
            edge_order.sort_unstable_by_key(|&i|edge_rows[i]);
            let redirected=|[a,b]:[usize;2]|remap[a]!=a||remap[b]!=b;
            let weld=|[a,b]:[usize;2]|key(remap[a],remap[b]);
            let mut targets:FxHashSet<_>=edge_order.iter().map(|&i|self.edges[i])
                .filter(|&e|!redirected(e)).map(weld).collect();
            // Weld allocates redirected copies in pool order; only after the
            // pass does it remove the originals.
            edge_order.retain(|&i| {
                let edge=self.edges[i];
                if !redirected(edge) {return true;}
                if !targets.insert(weld(edge)) {return false;}
                edge_rows[i]=edge_slots.allocate();
                true
            });
            edge_order.sort_unstable_by_key(|&i|edge_rows[i]);
            let mut live_edges=vec![false;self.edges.len()];
            for &i in &edge_order {live_edges[i]=true;}
            self.retain_edges(|i,_|live_edges[i]);
            let mut at=0;
            for (i,live) in live_edges.into_iter().enumerate() {
                if live {edge_rows[i]=at;at+=1;}
            }
            for row in &mut edge_order {*row=edge_rows[*row];}
            let (_,swaps)=swap_order(&edge_order);
            apply_swaps(&mut self.edges,&swaps);

            let mut face_slots=Slots {free:state.domain_ids(2).collect(),next:old_faces};
            face_slots.next+=face_slots.free.len();
            let mut slots:Vec<_>=(0..old_faces).filter(|&f|!selected(f)).collect();
            let kept=slots.len();
            slots.extend((0..built).map(|_|face_slots.allocate()));
            self.retain_faces(|i|i>=old_faces||!selected(i));
            let mut order:Vec<_>=(0..slots.len()).collect();
            order.sort_unstable_by_key(|&i|slots[i]);
            selected_rows.extend(order.iter().enumerate().filter_map(|(i,&old)|(old>=kept).then_some(i)));
            let (_,swaps)=swap_order(&order);
            apply_swaps(&mut self.faces,&swaps);
            for attr in &mut self.attrs.face_attrs {apply_swaps(&mut attr.values,&swaps);}
            for attr in &mut self.attrs.corner_attrs {apply_swaps(&mut attr.values,&swaps);}
            let mut keep=vec![true;self.positions.len()];
            for (i,&v) in remap.iter().enumerate() {if i!=v {keep[i]=false;}}
            for (i,seen) in orphan.into_iter().enumerate() {if seen && remap[i]==i {keep[i]=false;}}
            self.remap(&remap);
            self.remove_unused(keep);
        }
        let mut out=EditSelection::from_mesh(self);
        out.flags.iter_mut().for_each(|r|r.fill(0));
        if in_island {
            for f in selected_rows {out.flags[2][f]=1;}
        } else {
            let start=self.faces.len().saturating_sub(built);
            out.flags[2][start..].fill(1);
        }
        out.reconcile(self,4);
        out.attach(self);
        Ok(built!=0)
    }
}
