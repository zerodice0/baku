use super::{field::Field, integer::{Grid,Union}, math, quotient, topology::{self,Directed,NONE,next,prev}};
use glam::{DVec3,IVec2};
use std::collections::{BTreeMap,BinaryHeap,HashMap,HashSet};

pub(super) struct Quads { pub positions:Vec<DVec3>, pub faces:Vec<[usize;4]>, pub sets:Vec<Vec<usize>> }

pub(super) fn clusters(field:&Field,grid:&Grid)->(usize,Vec<usize>) {
    let mut tree=Union::new(field.p.len());
    for (&[a,b],&d) in grid.ends.iter().zip(&grid.delta) { if d==IVec2::ZERO {tree.merge(a,b);} }
    tree.compact()
}

pub(super) fn fan<const D:usize>(start:usize,opp:&[usize])->Vec<usize> {
    let mut result=Vec::new();
    if start==NONE { return result; }
    let mut e=start;
    loop {
        result.push(e);
        e=opp[prev::<D>(e)];
        if e==start { return result; }
        if e==NONE { break; }
        // A directed edge used twice leaves `opp` one-sided, and the walk
        // can then circle without returning to its start.
        if result.len()==opp.len() { return result; }
    }
    let initial_len=result.len();
    e=start;
    loop {
        e=opp[e];
        if e==NONE { break; }
        e=next::<D>(e);
        if e==start || result.len()==opp.len() { break; }
        result.push(e);
    }
    result[initial_len..].reverse();
    result.rotate_left(initial_len);
    result
}

fn duplicate<const D:usize>(f:[usize;D])->bool {
    (0..D).any(|i|f[..i].contains(&f[i]))
}

pub(super) fn run(field:&Field,grid:&Grid)->Option<Quads> {
    let upper=quotient::extract_levels(grid);
    let mut opp=upper.directed()?;
    let (n,cluster)=clusters(field,grid);
    let mut base_sets=vec![Vec::new();n];
    let mut base_p=vec![DVec3::ZERO;n];
    let mut base_n=vec![DVec3::ZERO;n];
    for (i,&v) in cluster.iter().enumerate() {
        base_p[v]+=field.o[i];
        base_n[v]=math::normalized(base_n[v]*base_sets[v].len() as f64+field.n[i]);
        base_sets[v].push(i);
    }
    for (i,p) in base_p.iter_mut().enumerate() { *p/=base_sets[i].len() as f64; }
    let mut p=Vec::new(); let mut normal=Vec::new(); let mut sets=Vec::new();
    let mut tris=vec![[NONE;3];upper.ids.len()];
    for f in 0..tris.len() {
        for j in 0..3 {
            if tris[f][j]!=NONE { continue; }
            let i=cluster[field.triangles[upper.source(f)][j]];
            for e in fan::<3>(f*3+j,&opp) { tris[e/3][e%3]=p.len(); }
            p.push(base_p[i]); normal.push(base_n[i]); sets.push(base_sets[i].clone());
        }
    }
    loop {
        let n=p.len();
        let mut uses=vec![Vec::new();n];
        for (i,&t) in tris.iter().enumerate() {
            if duplicate(t) {
                for j in 0..3 { let o=opp[i*3+j]; if o!=NONE {opp[o]=NONE;} opp[i*3+j]=NONE; }
            } else {
                for j in 0..3 { uses[t[j]].push(i*3+j); }
            }
        }
        let mut seen=vec![false;opp.len()];
        for (i,uses) in uses.iter().enumerate() {
            let mut count=0;
            for &e in uses {
                if seen[e] { continue; }
                let ring=fan::<3>(e,&opp);
                let mut labels=vec![count;ring.len()];
                count+=1;
                let mut loc=HashMap::new();
                for (k,&d) in ring.iter().enumerate() {
                    seen[d]=true;
                    let key=(tris[d/3][d%3],tris[d/3][(d+1)%3]);
                    if let Some(&start)=loc.get(&key) {
                        for x in start..k {
                            let a:usize=ring[x];
                            loc.remove(&(tris[a/3][a%3],tris[a/3][(a+1)%3]));
                            labels[x]=count;
                        }
                        count+=1;
                    }
                    loc.insert(key,k);
                }
                for (&d,&label) in ring.iter().zip(&labels) { if label>0 { tris[d/3][d%3]=p.len()+label-1; } }
            }
            for _ in 1..count { p.push(p[i]); normal.push(normal[i]); sets.push(sets[i].clone()); }
        }
        if n==p.len() { break; }
    }
    let mut diag=BTreeMap::<[usize;2],([usize;3],Option<[usize;3]>)>::new();
    for (i,&t) in tris.iter().enumerate() {
        if duplicate(t) { continue; }
        for j in 0..3 {
            let e=upper.ids[i][j];
            let d=upper.delta[e];
            if d.x.abs()!=1 || d.y.abs()!=1 { continue; }
            let [a,b,c]=[t[j],t[(j+1)%3],t[(j+2)%3]];
            diag.entry(topology::edge(a,b)).and_modify(|x|x.1=Some([a,b,c])).or_insert(([a,b,c],None));
        }
    }
    let mut faces:Vec<_>=diag.into_values().filter_map(|([a,b,c],second)| {
        let [_,_,d]=second?;
        let q=[b,c,a,d];
        (!duplicate(q)).then_some(q)
    }).collect();
    fix_holes(&mut faces,&p,&normal);
    fix_valence(&mut faces,&mut p,&mut sets);
    let mut used=vec![NONE;p.len()];
    for &v in faces.iter().flatten() { used[v]=0; }
    let mut num=0;
    for v in &mut used { if *v!=NONE { *v=num;num+=1; } }
    let mut i=0;
    p.retain(|_|{let keep=used[i]!=NONE;i+=1;keep});
    i=0;
    sets.retain(|_|{let keep=used[i]!=NONE;i+=1;keep});
    for f in &mut faces { for v in f { *v=used[*v]; } }
    (!faces.is_empty()).then_some(Quads{positions:p,faces,sets})
}

fn quad_energy(loop_vs:&[usize],p:&[DVec3],n:&[DVec3])->(f64,Vec<[usize;4]>) {
    if loop_vs.len()<4 { return (0.0,Vec::new()); }
    if loop_vs.len()==4 {
        let mut energy=0.0;
        for j in 0..4 {
            let (a,b,c)=(loop_vs[j],loop_vs[(j+3)%4],loop_vs[(j+1)%4]);
            let v=math::normalized(p[b]-p[a]);
            let w=math::normalized(p[c]-p[a]);
            let x=v.cross(w);
            let s=if x.dot(n[a])<0.0 {-x.length()} else {x.length()};
            let angle=s.atan2(v.dot(w))/3.141592654*180.0;
            energy+=if angle<0.0 {(angle+360.0).powi(2)} else {angle.powi(2)};
        }
        return (energy,vec![[loop_vs[0],loop_vs[3],loop_vs[2],loop_vs[1]]]);
    }
    let mut best=(1e30,Vec::new());
    for i in (2..loop_vs.len()).step_by(2) {
        for j in (i+1..loop_vs.len()).step_by(2) {
            let (mut energy,mut faces)=quad_energy(&[loop_vs[0],loop_vs[1],loop_vs[i],loop_vs[j]],p,n);
            for sub in [&loop_vs[1..=i],&loop_vs[i..=j]] {
                let (v,quads)=quad_energy(sub,p,n); energy+=v;faces.extend(quads);
            }
            if j+1!=loop_vs.len() {
                let mut sub=loop_vs[j..].to_vec(); sub.push(loop_vs[0]);
                let (v,quads)=quad_energy(&sub,p,n);energy+=v;faces.extend(quads);
            }
            if energy<best.0 {best=(energy,faces);}
        }
    }
    best
}

fn fix_holes(quads:&mut Vec<[usize;4]>,p:&[DVec3],n:&[DVec3]) {
    let topology=Directed::new(quads,p.len());
    let mut seen=vec![false;topology.opp.len()];
    let mut edges:HashSet<_>=quads.iter().flat_map(|f|(0..4).map(|i|(f[i],f[(i+1)%4]))).collect();
    for (e,&op) in topology.opp.iter().enumerate() {
        if op!=NONE || seen[e] { continue; }
        let mut a=e;
        let mut vs=Vec::new();
        while !seen[a] {
            seen[a]=true;
            vs.push(quads[a/4][a%4]);
            a=next::<4>(a);
            while topology.opp[a]!=NONE { a=next::<4>(topology.opp[a]); }
        }
        if vs.len()>=25 { continue; }
        let mut loops=Vec::new();
        let mut map=HashMap::new();
        for (i,&v) in vs.iter().enumerate() {
            if let Some(&j)=map.get(&v) {
                let mut part=Vec::new();
                if i-j>3 && (i-j)%2==0 { part.extend(vs[j..i].iter().copied().filter(|v|map.remove(v).is_some())); }
                loops.push(part);
            }
            map.insert(v,i);
        }
        if map.len()>=3 {loops.push(vs.iter().copied().filter(|v|map.remove(v).is_some()).collect());}
        for part in loops {
            if part.is_empty(){break;}
            for q in quad_energy(&part,p,n).1 {
                if (0..4).any(|j|edges.contains(&(q[j],q[(j+1)%4]))){continue;}
                for j in 0..4 {edges.insert((q[j],q[(j+1)%4]));}
                quads.push(q);
            }
        }
    }
}

fn fix_valence(faces:&mut Vec<[usize;4]>,p:&mut Vec<DVec3>,sets:&mut Vec<Vec<usize>>) {
    loop {
        let topology=Directed::new(faces,p.len());
        let mut mark=vec![false;p.len()];
        let mut erase=vec![false;faces.len()];
        let mut changed=false;
        for (v,&start) in topology.first.iter().enumerate() {
            if mark[v] || start==NONE {continue;}
            let mut e=start;
            let mut ring=[NONE;2];
            let mut count=0;
            loop {
                if count==2 {count+=1;break;}
                ring[count]=e;count+=1;
                e=topology.opp[prev::<4>(e)];
                if e==NONE || e==start {break;}
            }
            if count!=2{continue;}
            let [a,b]=ring;
            let q=[faces[a/4][(a+1)%4],faces[a/4][(a+2)%4],faces[b/4][(b+1)%4],faces[b/4][(b+2)%4]];
            if q.iter().any(|&i|mark[i]){continue;}
            for i in q {mark[i]=true;}
            if duplicate(q){erase[a/4]=true;}else{faces[a/4]=q;}
            erase[b/4]=true;changed=true;
        }
        if !changed {break;}
        let mut i=0;
        faces.retain(|_|{let keep=!erase[i];i+=1;keep});
    }
    let topology=Directed::new(faces,p.len());
    let mut uses=vec![Vec::new();p.len()];
    for (f,face) in faces.iter().enumerate(){for (j,&v) in face.iter().enumerate(){uses[v].push(f*4+j);}}
    let mut seen=vec![false;faces.len()*4];
    for (v,edges) in uses.iter().enumerate(){
        let mut separated=false;
        for &e in edges{
            if seen[e]{continue;}
            let a=if separated {let i=p.len();p.push(p[v]);sets.push(sets[v].clone());i}else{v};
            for d in fan::<4>(e,&topology.opp){seen[d]=true;faces[d/4][d%4]=a;}
            separated=true;
        }
    }
    loop {
        let topology=Directed::new(faces,p.len());
        let mut valences=vec![0;p.len()];
        let mut queue=BinaryHeap::new();
        for (v,valence) in valences.iter_mut().enumerate(){
            *valence=topology.ring::<4>(v).map(|e|1+usize::from(topology.opp[e]==NONE)).sum();
            if *valence>5{queue.push((*valence,v));}
        }
        let mut marked=vec![false;p.len()];
        let mut change=false;
        while let Some((val,v))=queue.pop(){
            if marked[v]{continue;}
            let ring:Vec<_>=topology.ring::<4>(v).collect();
            let vs:Vec<_>=ring.iter().map(|&e|faces[e/4][(e+1)%4]).collect();
            if vs.iter().any(|&i|marked[i]){continue;}
            let step=val.div_ceil(2);
            let mut best=(usize::MAX,usize::MAX);
            let mut split=0;
            for i in 0..vs.len().saturating_sub(step){
                let (a,b)=(valences[vs[i]],valences[vs[i+step]]);
                let candidate=(a.max(b),a.min(b));
                if candidate<best{best=candidate;split=i+1;}
            }
            if best.0>=val{continue;}
            let new=p.len();
            for &e in &ring[split..split+step]{faces[e/4][e%4]=new;}
            faces.push([new,vs[split-1],v,vs[split+step-1]]);
            marked[v]=true;
            for u in vs{marked[u]=true;}
            p.push(p[v]);sets.push(sets[v].clone());
            change=true;
        }
        if !change{break;}
    }
}
