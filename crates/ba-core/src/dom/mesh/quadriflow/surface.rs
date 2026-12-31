use super::super::{MeshGeometry, Result, ShimError};
use ba_blend::mesh::Mesh;
use glam::Vec3;
use std::{collections::HashMap,ops::Range};

fn key(a:i32,b:i32)->[i32;2]{[a.min(b),a.max(b)]}

pub(super) fn manifold(mesh:&Mesh)->bool{
    if mesh.corner_verts.len()!=mesh.corner_edges.len(){return false;}
    let mut used=vec![None;mesh.edges.len()];
    let mut count=vec![0_u8;mesh.edges.len()];
    for (&v,&e) in mesh.corner_verts.iter().zip(&mesh.corner_edges){
        let j=e as usize;
        if j>=used.len()||used[j]==Some(v)||count[j]>=2{return false;}
        used[j]=Some(v);count[j]+=1;
    }
    mesh.edges.iter().zip(count).all(|(&[a,b],n)|{
        n!=0 && !(0..3).all(|k|(mesh.positions[a as usize][k]-mesh.positions[b as usize][k]).abs()<=1e-4)
    })
}

struct CutMesh {
    points:Vec<[f32;3]>,
    edges:Vec<[i32;2]>,
    faces:Vec<Vec<i32>>,
}

fn between(ring:&[i32],a:usize,b:usize)->Vec<i32> {
    if a<=b {return ring[a..=b].to_vec();}
    let mut out=Vec::with_capacity(ring.len()-a+b+1);
    out.extend_from_slice(&ring[a..]);out.extend_from_slice(&ring[..=b]);
    out
}

fn cut_face(faces:&mut Vec<Vec<i32>>,face:usize,a:i32,b:i32)->Option<usize> {
    let ring=&faces[face];
    let i=ring.iter().position(|&v|v==a)?;
    let j=ring.iter().position(|&v|v==b)?;
    if i==j||(i+1)%ring.len()==j||(j+1)%ring.len()==i{return None;}
    let mut old=between(ring,i,j);
    let mut new=between(ring,j,i);
    // The first loop remains with its old ring; the other ring starts near the cut.
    if i==0 || i>j&&j!=0 {
        let start=if i==0 {0}else{ring.len()-i};
        old.rotate_left(start);
        let start=if i==0{new.len()-2}else if j==1{0}else{new.len()-1};
        new.rotate_left(start);
    }else{
        let start=if j==0{0}else{ring.len()-j};
        new.rotate_left(start);
        let start=if j==0{old.len()-2}else if i==1{0}else{old.len()-1};
        old.rotate_left(start);
    }
    faces[face]=old;
    let index=faces.len();faces.push(new);Some(index)
}

impl CutMesh {
    fn bisect(&mut self,axis:usize) {
        use std::collections::HashSet;
        let sides:Vec<_>=self.points.iter().map(|p|if p[axis]<0.0{-1_i8}else if p[axis]>0.0{1}else{0}).collect();
        let edge_count=self.edges.len();
        let edge_ids:HashMap<_,_>=self.edges.iter().enumerate().map(|(i,&[a,b])|(key(a,b),i)).collect();
        let mut radial=vec![(0usize,usize::MAX);edge_count];
        let mut incidences:Vec<(usize,usize)>=Vec::with_capacity(self.faces.iter().map(Vec::len).sum());
        let mut faces_at_center=vec![usize::MAX;self.points.len()];
        let mut center_links=Vec::new();
        for (face,ring) in self.faces.iter().enumerate() {
            for (i,&a) in ring.iter().enumerate() {
                let b=ring[(i+1)%ring.len()];
                let id=edge_ids[&key(a,b)];
                let entry=&mut radial[id];
                if entry.1==usize::MAX{entry.0=incidences.len();}else{incidences[entry.1].1=incidences.len();}
                entry.1=incidences.len();incidences.push((face,usize::MAX));
                if sides[a as usize]==0 {
                    center_links.push((face,faces_at_center[a as usize]));
                    faces_at_center[a as usize]=center_links.len()-1;
                }
            }
        }
        let mut queued=vec![false;self.faces.len()];
        let mut stack=Vec::new();
        let mut enqueue=|f:usize|{
            if !queued[f]{queued[f]=true;stack.push(f);}
        };
        let mut center_visited=vec![false;self.points.len()];
        let mut splits=vec![-1;edge_count];
        for e in 0..edge_count {
            let [a,b]=self.edges[e];
            let (x,y)=(a as usize,b as usize);
            if sides[x]*sides[y]<0 {
                let (first,last)=radial[e];
                if last!=usize::MAX {
                    enqueue(incidences[last].0);
                    let mut i=first;
                    while i!=last{enqueue(incidences[i].0);i=incidences[i].1;}
                }
                let p=self.points[x];let q=self.points[y];
                let t=p[axis]/(p[axis]-q[axis]);
                let v=self.points.len() as i32;
                self.points.push(std::array::from_fn(|i|p[i]+(q[i]-p[i])*t));
                splits[e]=v;
                self.edges[e]=[v,b];
                self.edges.push([a,v]);
            }else{
                for v in [x,y] {
                    if sides[v]!=0||center_visited[v]{continue;}
                    center_visited[v]=true;
                    let mut next=faces_at_center[v];
                    while next!=usize::MAX{let (f,i)=center_links[next];enqueue(f);next=i;}
                }
            }
        }
        let side=|v:i32|sides.get(v as usize).copied().unwrap_or(0);
        let mut cut=Vec::new();
        let mut ring=Vec::new();
        let mut skipped=HashSet::new();
        let mut children=Vec::new();
        let mut edge_seen:HashSet<_>=self.edges.iter().map(|&[a,b]|key(a,b)).collect();
        let p=|v:i32|Vec3::from_array(self.points[v as usize]);
        for f in stack.into_iter().rev() {
            let original=&self.faces[f];
            if !original.iter().any(|&v|side(v)<0)||!original.iter().any(|&v|side(v)>0){continue;}
            ring.clear();cut.clear();
            for (i,&a) in original.iter().enumerate() {
                let b=original[(i+1)%original.len()];
                ring.push(a);
                let v=splits[edge_ids[&key(a,b)]];
                if v>=0{ring.push(v);}
            }
            for (i,&v) in ring.iter().enumerate(){if side(v)==0{cut.push((v,i));}}
            if cut.len()<2{continue;}
            std::mem::swap(&mut self.faces[f],&mut ring);
            if cut.len()==2{
                let (a,b)=(cut[0].0,cut[1].0);
                if cut_face(&mut self.faces,f,a,b).is_some()&&edge_seen.insert(key(a,b)){self.edges.push([a,b]);}
                continue;
            }

            let vs=&self.faces[f];
            let n=vs.len();
            let mut normal=Vec3::ZERO;
            let mut a=p(vs[n-1]);
            for &v in vs {
                let b=p(v);
                normal+=Vec3::new((a.y-b.y)*(a.z+b.z),(a.z-b.z)*(a.x+b.x),(a.x-b.x)*(a.y+b.y));
                a=b;
            }
            let mut plane=Vec3::ZERO;plane[axis]=1.0;
            let mut dir=normal.cross(plane).normalize_or_zero();
            if dir==Vec3::ZERO {
                let origin=p(cut[0].0);
                let Some(delta)=cut.iter().map(|&(v,_)|origin-p(v)).find(|&d|d!=Vec3::ZERO)else{continue;};
                dir=delta.normalize_or_zero();
            }
            cut.sort_unstable_by(|&(a,_),&(b,_)|p(a).dot(dir).total_cmp(&p(b).dot(dir)));
            skipped.clear();
            let first=vs.iter().position(|&v|side(v)!=0).expect("face crosses the plane");
            let mut k=1;
            while k<n {
                if side(vs[(first+k)%n])!=0 {k+=1;continue;}
                let begin=k;
                while k<n&&side(vs[(first+k)%n])==0{k+=1;}
                if side(vs[(first+begin-1)%n])==side(vs[(first+k)%n]){
                    skipped.extend((begin..k).map(|i|vs[(first+i)%n]));
                }else if k-begin>2{
                    skipped.extend((begin+1..k-1).map(|i|vs[(first+i)%n]));
                }
            }
            children.clear();children.push(f);
            let mut inside=false;
            for pair in cut.windows(2) {
                let [(a,i),(b,j)]=[pair[0],pair[1]];
                if (i+1)%n==j||(j+1)%n==i{continue;}
                if !skipped.contains(&a){inside=!inside;}
                if !inside{continue;}
                if let Some(next)=children.iter().find_map(|&face|cut_face(&mut self.faces,face,a,b)){
                    children.push(next);
                    if edge_seen.insert(key(a,b)){self.edges.push([a,b]);}
                }
            }
        }
        let mut map=vec![-1;self.points.len()];
        let mut count=0;
        let mut vertex=0;
        self.points.retain(|p|{
            let keep=p[axis]<=0.0;
            if keep{map[vertex]=count;count+=1;}
            vertex+=1;keep
        });
        self.edges.retain_mut(|e|{
            *e=e.map(|v|map[v as usize]);e.iter().all(|&v|v>=0)
        });
        self.faces.retain_mut(|face|{
            if face.iter().any(|&v|map[v as usize]<0){return false;}
            for v in face{*v=map[*v as usize];}
            true
        });
    }
}

pub(super) fn bisect(input:&Mesh,axes:u8)->(Vec<[f32;3]>,Vec<i32>,Vec<i32>){
    let mut mesh=CutMesh{
        points:input.positions.to_vec(),edges:input.edges.to_vec(),
        faces:input.face_offsets.windows(2).map(|f|input.corner_verts[f[0] as usize..f[1] as usize].to_vec()).collect(),
    };
    for axis in 0..3{if axes&(1<<axis)!=0{mesh.bisect(axis);}}
    let mut corners=Vec::with_capacity(mesh.faces.iter().map(Vec::len).sum());
    let mut offsets=Vec::with_capacity(mesh.faces.len()+1);
    offsets.push(0);
    for f in mesh.faces{corners.extend(f);offsets.push(corners.len() as i32);}
    (mesh.points,corners,offsets)
}

pub(super) fn polygon_geometry(points:Vec<[f32;3]>,quads:Vec<[usize;4]>)->Result<MeshGeometry>{
    let corner_count=quads.len().checked_mul(4).and_then(|v|i32::try_from(v).ok()).ok_or_else(||ShimError::range("too many mesh corners"))?;
    if points.len()>i32::MAX as usize{return Err(ShimError::range("too many mesh vertices"));}
    if points.iter().flatten().any(|x|!x.is_finite()){return Err(ShimError::value("non-finite remesher output"));}
    let threads=std::thread::available_parallelism().map_or(1,usize::from).min(8);
    let mask=if quads.len()>=1000{(1<<threads.ilog2())-1}else{0};
    let mut buckets:[Vec<[i32;2]>;8]=Default::default();
    let mut found=std::collections::HashSet::new();
    let mut corners=Vec::with_capacity(corner_count as usize);
    for q in quads{
        let q=q.map(|v|v as i32);
        let mut a=q[3];
        for b in q{
            let edge=key(a,b);
            if found.insert(edge){buckets[edge[0] as usize&mask].push(edge);}
            a=b;
        }
        corners.extend(q);
    }
    Ok(MeshGeometry{positions:points,edges:buckets.into_iter().flatten().collect(),face_offsets:(0..=corner_count).step_by(4).collect(),corner_verts:corners,..Default::default()})
}

pub(super) fn mirror(geometry:&mut MeshGeometry,axes:u8)->Result<()> {
    for axis in 0..3 {
        if axes&(1<<axis)==0{continue;}
        let n=geometry.positions.len();
        let edges=geometry.edges.len();
        let mut adj=Vec::with_capacity(n);
        for i in 0..n {
            let mut p=geometry.positions[i];
            let distance=2.0*p[axis];
            if distance*distance<0.005_f32*0.005_f32 {geometry.positions[i][axis]=0.0;adj.push(i as i32);}
            else{
                p[axis]=-p[axis];
                adj.push(i32::try_from(geometry.positions.len()).map_err(|_|ShimError::range("too many mesh vertices"))?);
                geometry.positions.push(p);
            }
        }
        let mut unique:std::collections::HashSet<_>=geometry.edges.iter().map(|&[a,b]|key(a,b)).collect();
        for i in 0..edges {
            let edge=geometry.edges[i].map(|a|adj[a as usize]);
            if unique.insert(key(edge[0],edge[1])){geometry.edges.push(edge);}
        }
        let nfaces=geometry.face_offsets.len()-1;
        for i in 0..nfaces {
            let a=geometry.face_offsets[i] as usize;
            let b=geometry.face_offsets[i+1] as usize;
            let q:[i32;4]=geometry.corner_verts[a..b].try_into().expect("quad");
            let r=q.map(|v|adj[v as usize]);
            if q==r{continue;}
            geometry.corner_verts.extend([r[0],r[3],r[2],r[1]]);
            geometry.face_offsets.push(i32::try_from(geometry.corner_verts.len()).map_err(|_|ShimError::range("too many mesh corners"))?);
        }
    }
    Ok(())
}

fn group_partition(faces:&mut [usize],predicate:impl Fn(usize)->bool)->usize{
    let mut i=0;let mut j=faces.len();
    loop{
        while i<j&&predicate(faces[i]){i+=1;}
        loop{
            if i==j{return i;}
            j-=1;
            if i==j{return i;}
            if predicate(faces[j]){break;}
        }
        faces.swap(i,j);i+=1;
    }
}

struct Spatial<'a>{
    bounds:Vec<(Vec3,Vec3)>,
    centers:Vec<Vec3>,
    material:&'a [i32],
    groups:Vec<Option<Range<usize>>>,
}
impl Spatial<'_>{
    fn split(&mut self,faces:&mut [usize],start:usize,slot:usize,depth:usize){
        if faces.is_empty(){return;}
        let small=faces.len()<=2500||depth>=99;
        let split=if small{
            if self.material.is_empty()||faces.iter().all(|&f|self.material[f]==self.material[faces[0]]){
                self.groups[slot]=Some(start..start+faces.len());return;
            }
            let mat=self.material[faces[0]];
            group_partition(faces,|f|self.material[f]==mat)
        }else{
            let (mut low,mut high)=(Vec3::splat(f32::MAX),Vec3::splat(f32::MIN));
            for &f in faces.iter(){
                if depth==0 {low=low.min(self.bounds[f].0);high=high.max(self.bounds[f].1);}
                else {low=low.min(self.centers[f]);high=high.max(self.centers[f]);}
            }
            let d=(high-low).to_array();
            let axis=if d[0]>d[1]&&d[0]>d[2]{0}else if d[1]>d[2]{1}else{2};
            let mid=(low[axis]+high[axis])*0.5;
            group_partition(faces,|f|self.centers[f][axis]>=mid)
        };
        let children=self.groups.len();self.groups.extend([None,None]);
        let (a,b)=faces.split_at_mut(split);
        self.split(a,start,children,depth+1);
        self.split(b,start+split,children+1,depth+1);
    }
}

pub(super) fn organize(geometry:&mut MeshGeometry)->(Vec<usize>,Vec<usize>){
    let n=geometry.face_offsets.len()-1;
    if n<=2500&&geometry.material_indices.windows(2).all(|pair|pair[0]==pair[1]){return(Vec::new(),Vec::new());}
    let bounds:Vec<_>=geometry.corner_verts.chunks_exact(4).map(|corners|{
        let mut lo=Vec3::splat(f32::MAX);let mut hi=Vec3::splat(f32::MIN);
        for &v in corners{let p=Vec3::from_array(geometry.positions[v as usize]);lo=lo.min(p);hi=hi.max(p);}
        (lo,hi)
    }).collect();
    let centers=bounds.iter().map(|&(lo,hi)|(lo+hi)*0.5).collect();
    let mut spatial=Spatial{bounds,centers,material:&geometry.material_indices,groups:vec![None]};
    let mut indices:Vec<_>=(0..n).collect();
    spatial.split(&mut indices,0,0,0);
    let mut points=Vec::with_capacity(geometry.positions.len());
    let mut seen=vec![false;geometry.positions.len()];
    let mut faces=Vec::with_capacity(n);
    let mut group=Vec::new();
    for range in spatial.groups.into_iter().flatten(){
        group.clear();
        for &f in &indices[range]{
            faces.push(f);
            for &v in &geometry.corner_verts[f*4..f*4+4]{let v=v as usize;if !seen[v]{seen[v]=true;group.push(v);}}
        }
        group.sort_unstable();points.extend_from_slice(&group);
    }
    points.extend(seen.iter().enumerate().filter_map(|(i,&b)|(!b).then_some(i)));
    let mut inverse=vec![0;points.len()];
    for (i,&v) in points.iter().enumerate(){inverse[v]=i as i32;}
    geometry.positions=points.iter().map(|&v|geometry.positions[v]).collect();
    for edge in &mut geometry.edges{*edge=edge.map(|v|inverse[v as usize]);}
    geometry.corner_verts=faces.iter().flat_map(|&f|geometry.corner_verts[f*4..f*4+4].iter().map(|&v|inverse[v as usize])).collect();
    if !geometry.material_indices.is_empty(){geometry.material_indices=faces.iter().map(|&f|geometry.material_indices[f]).collect();}
    (points,faces)
}
