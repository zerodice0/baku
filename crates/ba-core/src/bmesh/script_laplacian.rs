use super::{EditSelection, Mesh, key};
use anyhow::{ensure, Result};
use glam::{DVec3, Vec3};
use std::collections::BTreeMap;

impl Mesh {
    pub fn smooth_edit_laplacian(&mut self,s:&EditSelection,lambda:f32,border:f32,repeats:usize,axes:[bool;3],preserve_volume:bool)->Result<()> {
        if self.faces.is_empty() || !axes.contains(&true) {return Ok(());}
        let ids:Vec<_>=s.domain_ids(0).collect();
        let mut indices=vec![None;self.positions.len()];
        for (i,&v) in ids.iter().enumerate(){indices[v]=Some(i);}
        let uses=self.uses();
        let mut boundary=vec![false;self.positions.len()];
        let boundary_edges:Vec<_>=self.edges.iter().enumerate().filter_map(|(i,&[a,b])| {
            if uses.get(&key(a,b)).is_some_and(|l|l.len()==1) {
                boundary[a]=true;boundary[b]=true;
                if s.flags[1][i]==0 {return Some([a,b]);}
            }
            None
        }).collect();
        let mut triples=Vec::new();
        for (i,f) in self.faces.iter().enumerate(){
            if s.flags[2][i]==0 {for c in &f.corners {boundary[c.vertex]=true;}}
            else {
                let n=f.corners.len();
                triples.extend((0..n).map(|c|[(c+n-1)%n,c,(c+1)%n].map(|j|f.corners[j].vertex)));
            }
        }
        let n=self.positions.len();
        let mut rows=vec![BTreeMap::new();n];
        let mut area=vec![0.;n];
        let mut cotangent=vec![0.;n];
        let mut lengths=vec![0.;n];
        let mut invalid=vec![false;n];
        for _ in 0..repeats {
            for r in &mut rows {r.clear();}
            area.fill(0.);cotangent.fill(0.);lengths.fill(0.);invalid.fill(false);
            let mut faces=Vec::with_capacity(triples.len());
            for verts@[a,b,c] in triples.iter().copied(){
                let [p,q,r]=verts.map(|v|self.positions[v]);
                let twice=(q-p).cross(r-p).length();
                if twice*0.5<1e-5 {invalid[b]=true;}
                let cot=|u:Vec3,v:Vec3|if twice>0. {0.5*u.dot(v)/twice}else{0.};
                let weights=[cot(q-p,r-p),cot(p-q,r-q),cot(p-r,q-r)];
                for (k,v) in [a,b,c].into_iter().enumerate(){
                    area[v]+=twice*0.5;
                    cotangent[v]+=weights[(k+1)%3]+weights[(k+2)%3];
                }
                faces.push((verts,weights));
            }
            let mut edges=Vec::with_capacity(boundary_edges.len());
            for &[a,b] in &boundary_edges {
                let l=self.positions[a].distance(self.positions[b]);
                if l>1e-5 {let w=l.recip();lengths[a]+=w;lengths[b]+=w;edges.push(([a,b],w));}
                else {invalid[a]=true;invalid[b]=true;}
            }
            let mut rhs=vec![DVec3::ZERO;n];
            for (i,&v) in ids.iter().enumerate() {
                rhs[v]=self.positions[v].as_dvec3();
                let mut diagonal=1.;
                if !invalid[v]&&area[v]!=0. {
                    diagonal+=if boundary[v] {2.*border}else{lambda/(4.*area[v])};
                }
                rows[v].insert(i,f64::from(diagonal));
            }
            for (verts,weights) in faces {
                for i in 0..3 {
                    let v=verts[i];
                    if invalid[v]||boundary[v]{continue;}
                    let w=if indices[v].is_some(){
                        let sum=cotangent[v]*area[v];
                        if sum==0.{0.}else{-lambda/(4.*sum)}
                    }else{cotangent[v]};
                    for j in [(i+1)%3,(i+2)%3] {
                        if let Some(dst)=indices[verts[j]] {
                            *rows[v].entry(dst).or_insert(0.)+=f64::from(weights[3-i-j]*w);
                        }
                    }
                }
            }
            for ([a,b],w) in edges {
                if invalid[a]||invalid[b] {continue;}
                for (v,u) in [(a,b),(b,a)] {
                    if let Some(i)=indices[u] {
                        let factor=if indices[v].is_some(){
                            if lengths[v]==0.{0.}else{-2.*border/lengths[v]}
                        }else{lengths[v]};
                        *rows[v].entry(i).or_insert(0.)+=f64::from(w*factor);
                    }
                }
            }
            let initial:Vec<_>=ids.iter().map(|&i|self.positions[i].as_dvec3()).collect();
            let output=least_squares(&rows,&rhs,initial)?;
            for &[a,b] in &self.edges {
                let prev=self.positions[a].distance(self.positions[b]);
                let out=|i:usize|indices[i].map_or(Vec3::ZERO,|j|output[j].as_vec3());
                let next=out(a).distance(out(b));
                if next>prev*1.8 || next<prev*0.15 {invalid[a]=true;invalid[b]=true;}
            }
            let initial=if preserve_volume {mesh_volume(self)}else{0.};
            for (&id,p) in ids.iter().zip(output) {
                if !invalid[id] {
                    for a in 0..3 {if axes[a] {self.positions[id][a]=p[a] as f32;}}
                }
            }
            if preserve_volume {
                let final_volume=mesh_volume(self);
                if final_volume!=0. {
                    let scale=(initial/final_volume).cbrt() as f32;
                    for &id in &ids {for a in 0..3 {if axes[a] {self.positions[id][a]*=scale;}}}
                }
            }
        }
        Ok(())
    }
}

fn mesh_volume(m:&Mesh)->f64 {
    m.faces.iter().map(|f| {
        let a=m.positions[f.corners[0].vertex].as_dvec3();
        f.corners[1..].windows(2).map(|w|{
            a.dot(m.positions[w[0].vertex].as_dvec3().cross(m.positions[w[1].vertex].as_dvec3()))
        }).sum::<f64>()
    }).sum::<f64>().abs()/6.
}

fn least_squares(rows:&[BTreeMap<usize,f64>],rhs:&[DVec3],mut x:Vec<DVec3>)->Result<Vec<DVec3>> {
    let at=|v:&[DVec3],o:&mut [DVec3]|{
        o.fill(DVec3::ZERO);
        for (row,b) in rows.iter().zip(v) {for (&i,&a) in row {o[i]+=a**b;}}
    };
    let a=|v:&[DVec3],o:&mut [DVec3]| {
        for (y,row) in o.iter_mut().zip(rows) {*y=row.iter().map(|(&i,&a)|a*v[i]).sum();}
    };
    let inner=|u:&[DVec3],v:&[DVec3]|u.iter().zip(v).map(|(&u,&v)|u*v).sum::<DVec3>();
    let ratio=|u:DVec3,v:DVec3|DVec3::from_array([0,1,2].map(|i|if v[i]>0. {u[i]/v[i]}else{0.}));
    let mut t=vec![DVec3::ZERO;rows.len()];
    let mut res=vec![DVec3::ZERO;x.len()];
    a(&x,&mut t);
    for (t,b) in t.iter_mut().zip(rhs){*t=*b-*t;}
    at(&t,&mut res);
    let mut slope=res.clone();
    let mut next=vec![DVec3::ZERO;x.len()];
    let mut square=inner(&res,&res);
    let initial=square.max(DVec3::ONE);
    for _ in 0..x.len().max(4).min(2048) {
        if (square/initial).max_element()<=1e-20 {return Ok(x);}
        a(&slope,&mut t);
        at(&t,&mut next);
        let alpha=ratio(square,inner(&t,&t));
        for (((x,res),slope),next) in x.iter_mut().zip(&mut res).zip(&slope).zip(&next){*x+=alpha**slope;*res-=alpha**next;}
        let new=inner(&res,&res);
        let beta=ratio(new,square);
        for (p,&r) in slope.iter_mut().zip(&res){*p=r+beta**p;}
        square=new;
    }
    ensure!(square.is_finite()&&(square/initial).max_element()<=1e-14,"Laplacian least-squares smoothing did not converge");
    Ok(x)
}
