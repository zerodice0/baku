use super::{SculptSurface, project_plane};
use crate::mesh::{Faces, visible_neighbors};
use glam::{Mat3, Vec3};
use rayon::prelude::*;

#[derive(Clone, Copy)]
pub enum MeshFilter {
    Smooth,
    Scale,
    Inflate,
    Sphere,
    Random(u32),
    Relax,
    RelaxFaceSets,
    SurfaceSmooth { alpha:f32, beta:f32 },
    Sharpen { smooth:f32, detail:f32, iterations:usize },
    EnhanceDetails,
    EraseDisplacement,
}

pub struct MeshFilterSettings<'a> {
    pub kind: MeshFilter,
    pub axis_space: Mat3,
    pub axis: Vec3,
    pub unlocked: Vec3,
    pub face_sets: &'a [i32],
    pub automask: &'a [f32],
    pub limit_positions: &'a [[f32;3]],
}

pub(super) fn hash_2d(x:u32,y:u32)->u32 {
    let mut c=0xdead_beef_u32+21;
    let mut a=c.wrapping_add(x);
    let mut b=c.wrapping_add(y);
    c=(c^b).wrapping_sub(b.rotate_left(14));
    a=(a^c).wrapping_sub(c.rotate_left(11));
    b=(b^a).wrapping_sub(a.rotate_left(25));
    c=(c^b).wrapping_sub(b.rotate_left(16));
    a=(a^c).wrapping_sub(c.rotate_left(4));
    b=(b^a).wrapping_sub(a.rotate_left(14));
    (c^b).wrapping_sub(b.rotate_left(24))
}

fn average(values:&[[f32;3]],v:usize,ns:&[usize])->Vec3 {
    if ns.is_empty(){return Vec3::from(values[v]);}
    ns.iter().map(|&n|Vec3::from(values[n])).sum::<Vec3>()/(ns.len() as f32)
}

fn collect<T:Send>(n:usize,dest:&mut Vec<T>,f:impl Fn(usize)->T+Sync+Send) {
    if n>=8192 {(0..n).into_par_iter().with_min_len(1024).map(f).collect_into_vec(dest);}
    else {dest.clear();dest.extend((0..n).map(f));}
}

impl SculptSurface {
    pub fn filter_positions(&mut self,s:&MeshFilterSettings<'_>,strengths:&[f32])->Vec<super::SculptPositionChange> {
        if strengths.is_empty(){return Vec::new();}
        let n=self.positions.len();
        let mode=s.kind;
        let unchanged=self.positions.clone();
        let mut normals=Vec::new();
        if matches!(mode,MeshFilter::Inflate|MeshFilter::Random(_)) {
            collect(n,&mut normals,|v|self.normal(v,false));
        }
        let original_normals=normals;
        let hide_faces:Vec<_>=self.rays.face_triangles.windows(2).map(|w|i32::from(w[0]==w[1])).collect();
        let neighbors=matches!(mode,MeshFilter::Sharpen{..}|MeshFilter::EnhanceDetails|MeshFilter::SurfaceSmooth{..}|MeshFilter::Relax|MeshFilter::RelaxFaceSets)
            .then(||visible_neighbors(&Faces{offsets:&self.offsets,verts:&self.corners},n,&hide_faces));
        let smooth=matches!(mode,MeshFilter::Smooth|MeshFilter::Relax|MeshFilter::RelaxFaceSets)
            .then(||self.smooth_neighbors.take().unwrap_or_else(||self.make_smooth_neighbors()));
        let mut detail=Vec::new();
        if matches!(mode,MeshFilter::EnhanceDetails|MeshFilter::Sharpen{..}) {
            let links=neighbors.as_ref().unwrap();
            collect(n,&mut detail,|v|(average(&unchanged,v,links.get(v))-Vec3::from(unchanged[v])).to_array());
        }
        let mut sharp=Vec::new();
        if let MeshFilter::Sharpen{iterations,..}=mode {
            let max=detail.iter().map(|&d|Vec3::from(d).length()).fold(0.,f32::max);
            let inv=if max==0.{0.}else{max.recip()};
            sharp.extend(detail.iter().map(|&d|1.-(1.-Vec3::from(d).length()*inv).powi(2)));
            let links=neighbors.as_ref().unwrap();
            let (mut a,mut b)=(Vec::new(),Vec::new());
            for _ in 0..iterations {
                collect(n,&mut a,|v|average(&detail,v,links.get(v)).to_array());
                collect(n,&mut b,|v|{
                    let ns=links.get(v);
                    if ns.is_empty(){sharp[v]}else{ns.iter().map(|&v|sharp[v]).sum::<f32>()/(ns.len() as f32)}
                });
                std::mem::swap(&mut detail,&mut a);
                std::mem::swap(&mut sharp,&mut b);
            }
        }
        let mut borders=Vec::new();
        if matches!(mode,MeshFilter::RelaxFaceSets) && !s.face_sets.is_empty() {
            collect(n,&mut borders,|v|{
                let mut faces=self.incident_faces(v);
                faces.next().is_some_and(|f|faces.any(|i|s.face_sets[i]!=s.face_sets[f]))
            });
        }
        let active=|mask:&[f32],hidden:&[i32],v:usize|if hidden[v]!=0{0.}else{1.-mask.get(v).copied().unwrap_or(0.)};
        let to_local=s.axis_space.inverse();
        let axes=|delta:Vec3| ->Vec3 {
            let delta=if s.axis==Vec3::ONE {delta}else{to_local*((s.axis_space*delta)*s.axis)};
            delta*s.unlocked
        };
        let mut next=Vec::new();
        let mut laplacian=Vec::new();
        for (step,&strength) in strengths.iter().enumerate() {
            let factor=|v|active(&self.mask,&self.hidden,v)*s.automask.get(v).copied().unwrap_or(1.)*strength;
            if let MeshFilter::SurfaceSmooth{alpha,beta}=mode {
                let links=neighbors.as_ref().unwrap();
                collect(n,&mut laplacian,|v|{
                    let p=Vec3::from(self.positions[v]);
                    (average(&self.positions,v,links.get(v))-(Vec3::from(unchanged[v])*alpha+p*(1.-alpha))).to_array()
                });
                collect(n,&mut next,|v|{
                    let p=Vec3::from(self.positions[v]);
                    let delta=average(&self.positions,v,links.get(v))-p;
                    let f=factor(v).clamp(0.,1.);
                    let correction=average(&laplacian,v,links.get(v))*(1.-beta)+Vec3::from(laplacian[v])*beta;
                    (p+axes(delta*f)-axes(correction*f)).to_array()
                });
            } else {
                collect(n,&mut next,|v|{
                    let f=factor(v);
                    if f==0. {return self.positions[v];}
                    let p=Vec3::from(self.positions[v]);
                    let delta=match mode {
                        MeshFilter::Inflate=>original_normals[v]*f,
                        MeshFilter::Scale=>Vec3::from(unchanged[v])*f,
                        MeshFilter::Sphere=>(p.normalize_or_zero()-p)*(0.5*f.abs()),
                        MeshFilter::Random(seed)=>{
                            let [x,y,z]=self.positions[v].map(f32::to_bits);
                            let h=hash_2d(x,y)^hash_2d(z,seed);
                            original_normals[v]*((h as f32*(1./(u32::MAX as f32))-0.5)*f)
                        }
                        MeshFilter::Smooth=>(average(&self.positions,v,smooth.as_ref().unwrap().get(v))-p)*f.clamp(-1.,1.),
                        MeshFilter::EnhanceDetails=>Vec3::from(detail[v])*-f.abs(),
                        MeshFilter::EraseDisplacement=>(Vec3::from(s.limit_positions[v])-p)*f.clamp(-1.,1.),
                        MeshFilter::Relax|MeshFilter::RelaxFaceSets=>{
                            let move_border=matches!(mode,MeshFilter::RelaxFaceSets) && step%3!=0;
                            let is_border=borders.get(v).copied().unwrap_or(false);
                            if matches!(mode,MeshFilter::RelaxFaceSets) && move_border!=is_border {return self.positions[v];}
                            let ns=neighbors.as_ref().unwrap().get(v);
                            if ns.len()<=2 {return self.positions[v];}
                            let set=smooth.as_ref().unwrap().get(v);
                            let mut count=0;
                            let mut sum=Vec3::ZERO;
                            let mut edge_normal=Vec3::ZERO;
                            for &neighbor in set {
                                if move_border && !borders[neighbor] {continue;}
                                let x=Vec3::from(self.positions[neighbor]);
                                sum+=x;
                                edge_normal+=(x-p).normalize_or_zero();
                                count+=1;
                            }
                            if count==0 {return self.positions[v];}
                            let normal=if count==2 && set.len()!=ns.len(){edge_normal.normalize_or_zero()}else{self.normal(v,false)};
                            if normal==Vec3::ZERO {return self.positions[v];}
                            project_plane(sum/(count as f32)-p,normal)*f.clamp(0.,1.)
                        }
                        MeshFilter::Sharpen{smooth,detail:gain,..}=>{
                            let ns=neighbors.as_ref().unwrap().get(v);
                            let d=ns.iter().map(|&w|(Vec3::from(self.positions[w])-p)*sharp[w]).sum::<Vec3>();
                            let avg=average(&self.positions,v,ns)-p;
                            (d*(1.-sharp[v])+avg*smooth*sharp[v].powi(2)-Vec3::from(detail[v])*gain*sharp[v])*f.clamp(0.,0.5)
                        }
                        MeshFilter::SurfaceSmooth{..}=>unreachable!(),
                    };
                    (p+axes(delta)).to_array()
                });
            }
            std::mem::swap(&mut self.positions,&mut next);
        }
        if smooth.is_some(){self.smooth_neighbors=smooth;}
        let mut rows=Vec::new();
        for (i,(&p,before)) in self.positions.iter().zip(unchanged).enumerate() {
            if p==before{continue;}
            rows.push(super::SculptPositionChange{vertex:i,before,after:p});
            self.index.touch(i,&mut self.leaves);
            for &f in super::vertex_faces(&self.vertex_offsets,&self.vertex_faces,i) {self.rays.touch_face(f as usize);}
        }
        self.refit(false);
        rows
    }
}
