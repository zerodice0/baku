use super::{SculptPositionChange,SculptSurface,Vec3};
use crate::mesh::Groups;
use glam::DVec3;
use std::collections::HashMap;

impl SculptSurface {
    pub fn fair_face_set(&mut self,sets:&[i32],active:i32,tangency:bool,strength:f32,locks:usize)
        ->Vec<SculptPositionChange> {
        if strength==0.{return Vec::new();}
        let n=self.positions.len();
        let rings=||self.offsets.windows(2).map(|s|&self.corners[s[0] as usize..s[1] as usize]);
        let mut border=HashMap::<[i32;2],usize>::new();
        let mut selected=vec![true;n];
        let mut present=vec![false;n];
        for (face,ring) in rings().enumerate(){
            let hidden=self.rays.face_triangles[face]==self.rays.face_triangles[face+1];
            for (&v,&w) in ring.iter().zip(ring.iter().cycle().skip(1)) {
                present[v as usize]=true;
                selected[v as usize]&=!hidden && sets.get(face).copied().unwrap_or(1)==active;
                if !hidden{*border.entry([v.min(w),v.max(w)]).or_default()+=1;}
            }
        }
        for [v,w] in self.edges.iter().copied(){
            if border.get(&[v.min(w),v.max(w)])!=Some(&2){selected[v as usize]=false;selected[w as usize]=false;}
        }
        let ids=(0..n).filter(|&v|selected[v] && present[v]).collect::<Vec<_>>();
        if ids.is_empty() || ids.len()==n{return Vec::new();}
        let links=Groups::from_pairs(n,||rings().flat_map(|r|r.iter().copied().zip(r.iter().copied().cycle().skip(1))
            .map(|(v,w)|(v as usize,w as usize))));
        let mut p=self.positions.iter().map(|&p|Vec3::from(p).as_dvec3()).collect::<Vec<_>>();
        let mut weights=(0..n).map(|v|1./(links.get(v).len().max(1) as f64)).collect::<Vec<_>>();
        solve(&links,&ids,&weights,&mut p,tangency);
        weights.fill(0.);
        for ring in rings(){
            for (i,&v) in ring.iter().enumerate(){
                let a=p[v as usize];
                let b=p[ring[(i+1)%ring.len()] as usize]-a;
                let c=p[ring[(i+ring.len()-1)%ring.len()] as usize]-a;
                let normal=b.cross(c);
                let d=if b.dot(c)>0. && normal.length_squared()>0. {
                    (normal.cross(b)*c.length_squared()+c.cross(normal)*b.length_squared())/(2.*normal.length_squared())
                }else{(b+c)*0.5};
                weights[v as usize]+=0.25*(b.cross(d).length()+d.cross(c).length());
            }
        }
        for weight in &mut weights{*weight=if *weight==0.{1e12}else{weight.recip()};}
        solve(&links,&ids,&weights,&mut p,tangency);
        let axis=Vec3::from_array(std::array::from_fn(|i|if locks&(1<<i)==0{1.}else{0.}));
        let mut rows=Vec::new();
        for vertex in ids {
            let before=self.positions[vertex];
            let original=Vec3::from(before);
            let after=(original+(p[vertex].as_vec3()-original)*axis*strength).to_array();
            if before!=after && after.iter().all(|v|v.is_finite()){
                self.positions[vertex]=after;
                rows.push(SculptPositionChange{vertex,before,after});
                self.index.touch(vertex,&mut self.leaves);
                for &f in super::vertex_faces(&self.vertex_offsets,&self.vertex_faces,vertex){self.rays.touch_face(f as usize);}
            }
        }
        self.refit(false);
        rows
    }
}

// Solve the restricted Laplacian (or its square) with fixed boundary rows.
fn solve(links:&Groups,ids:&[usize],weights:&[f64],p:&mut [DVec3],tangency:bool){
    let n=p.len();
    let mut scratch=vec![DVec3::ZERO;n];
    let mut input=vec![DVec3::ZERO;n];
    let mut output=vec![DVec3::ZERO;n];
    let laplace=|x:&[DVec3],y:&mut[DVec3]|{
        for (v,out) in y.iter_mut().enumerate(){
            let row=links.get(v);
            *out=(x[v]*row.len() as f64-row.iter().map(|&w|x[w]).sum::<DVec3>())*weights[v];
        }
    };
    let mut apply=|x:&[DVec3],y:&mut[DVec3]|{
        if tangency{laplace(x,&mut scratch);laplace(&scratch,y);}else{laplace(x,y);}
    };
    apply(p,&mut output);
    let mut r=ids.iter().map(|&v|-output[v]).collect::<Vec<_>>();
    let shadow=r.clone();
    let inner=|x:&[DVec3],y:&[DVec3]|x.iter().zip(y).map(|(&a,&b)|a.dot(b)).sum::<f64>();
    let limit=inner(&r,&r)*1e-24+1e-30;
    let mut x=vec![DVec3::ZERO;ids.len()];
    let mut d=x.clone();
    let mut q=x.clone();
    let (mut prev,mut alpha,mut omega)=(1.0_f64,1.0_f64,1.0_f64);
    for _ in 0..ids.len().saturating_mul(2) {
        if inner(&r,&r)<=limit{break;}
        let rho=inner(&shadow,&r);
        if rho.abs()<f64::MIN_POSITIVE || omega.abs()<f64::MIN_POSITIVE{break;}
        let beta=(rho/prev)*(alpha/omega);
        for (i,&v) in ids.iter().enumerate(){d[i]=r[i]+(d[i]-q[i]*omega)*beta; input[v]=d[i];}
        apply(&input,&mut output);
        for (i,&v) in ids.iter().enumerate(){q[i]=output[v];}
        let denom=inner(&shadow,&q);
        if denom.abs()<f64::MIN_POSITIVE{break;}
        alpha=rho/denom;
        for (i,&v) in ids.iter().enumerate(){x[i]+=d[i]*alpha;r[i]-=q[i]*alpha;input[v]=r[i];}
        if inner(&r,&r)<=limit{break;}
        apply(&input,&mut output);
        let denom=ids.iter().map(|&v|output[v].length_squared()).sum::<f64>();
        if denom<f64::MIN_POSITIVE{break;}
        omega=ids.iter().enumerate().map(|(i,&v)|output[v].dot(r[i])).sum::<f64>()/denom;
        for (i,&v) in ids.iter().enumerate(){x[i]+=r[i]*omega;r[i]-=output[v]*omega;}
        prev=rho;
    }
    for (i,&v) in ids.iter().enumerate(){if x[i].is_finite(){p[v]+=x[i];}}
}
