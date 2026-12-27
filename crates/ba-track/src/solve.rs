use crate::{Distortion, Intrinsics, numeric::{eigen,null,outer,solve_linear}};
use glam::{DMat3 as M,DQuat as Q,DVec2 as V2,DVec3 as V3};
use rayon::prelude::*;
use std::collections::BTreeMap;

mod keyframes;
mod schur;

#[derive(Clone,Copy,Debug)]
pub struct Observation { pub frame:i32,pub track:usize,pub pixel:[f64;2],pub weight:f64 }
#[derive(Clone,Copy,Debug)]
pub struct Pose { pub rotation:Q, pub translation:V3 }
impl Pose {
    pub const IDENTITY:Self=Self{rotation:Q::IDENTITY,translation:V3::ZERO};
    pub fn transform(self,p:V3)->V3 { self.rotation*p+self.translation }
    pub fn center(self)->V3 { -(self.rotation.conjugate()*self.translation) }
    fn step(self,d:&[f64])->Self {
        Self{rotation:(Q::from_scaled_axis(V3::new(d[0],d[1],d[2]))*self.rotation).normalize(),
            translation:if d.len()==6 {self.translation+V3::new(d[3],d[4],d[5])}else{self.translation}}
    }
}
#[derive(Clone,Copy,Debug,Default)]
pub struct Refine { pub focal:bool,pub principal:bool,pub radial:[bool;4],pub tangential:[bool;2] }
#[derive(Clone,Copy,Debug)]
pub struct SolveOptions { pub keyframes:Option<[i32;2]>, pub select_keyframes:bool, pub tripod:bool, pub refine:Refine, pub iterations:usize }
impl Default for SolveOptions {
    fn default()->Self {Self{keyframes:None,select_keyframes:false,tripod:false,refine:Refine::default(),iterations:100}}
}
#[derive(Debug)]
pub struct Reconstruction {
    pub intrinsics:Intrinsics, pub poses:Vec<(i32,Pose)>, pub points:Vec<Option<[f64;3]>>,
    pub keyframes:Option<[i32;2]>,
    pub error:f64,pub frame_errors:Vec<f64>,pub track_errors:Vec<f64>,
}

fn matrix(a:[f64;9])->M {
    M::from_cols(V3::new(a[0],a[3],a[6]),V3::new(a[1],a[4],a[7]),V3::new(a[2],a[5],a[8]))
}
fn h(v:V2)->V3 {v.extend(1.)}
fn dehom(v:V3)->V2 {v.truncate()/v.z}

pub fn project_homography(m:[[f64;3];3],p:[f64;2])->Option<[f64;2]> {
    let m=matrix([m[0][0],m[0][1],m[0][2],m[1][0],m[1][1],m[1][2],m[2][0],m[2][1],m[2][2]]);
    let q=dehom(m*h(V2::from_array(p)));
    q.is_finite().then_some(q.to_array())
}
fn normalize_2d(points:impl Iterator<Item=V2>+Clone)->Option<M> {
    let count=points.clone().count() as f64;
    let c=points.clone().sum::<V2>()/count;
    let d=points.map(|p|p.distance(c)).sum::<f64>()/count;
    if !d.is_finite() || d<=f64::EPSILON {return None;}
    let s=std::f64::consts::SQRT_2/d;
    Some(M::from_cols(V3::new(s,0.,0.),V3::new(0.,s,0.),V3::new(-s*c.x,-s*c.y,1.)))
}

pub fn homography(from:&[[f64;2]],to:&[[f64;2]])->Option<[[f64;3];3]> {
    if from.len()!=to.len() || from.len()<4 {return None;}
    let pairs=from.iter().zip(to).map(|(&a,&b)|(V2::from_array(a),V2::from_array(b)));
    let a=normalize_2d(pairs.clone().map(|p|p.0))?;
    let b=normalize_2d(pairs.clone().map(|p|p.1))?;
    let mut n=[[0.;9];9];
    for (x,y) in pairs {
        let [u,v,_]=(a*h(x)).to_array();let [x,y,_]=(b*h(y)).to_array();
        outer(&mut n,[u,v,1.,0.,0.,0.,-x*u,-x*v,-x]);
        outer(&mut n,[0.,0.,0.,u,v,1.,-y*u,-y*v,-y]);
    }
    let m=b.inverse()*matrix(null(n))*a;
    if !m.is_finite() || m.determinant().abs()<1e-15 {return None;}
    let scale=if m.z_axis.z.abs()>1e-15 {m.z_axis.z}else{m.x_axis.length().max(m.y_axis.length()).max(m.z_axis.length())};
    Some((m*(1./scale)).transpose().to_cols_array_2d())
}

pub fn plane_homography(from:&[[f64;2]],to:&[[f64;2]])->Option<[[f64;3];3]> {
    let count=from.len();
    if count<4||count!=to.len(){return None;}
    let points=from.iter().zip(to).map(|(&a,&b)|(V2::from_array(a),V2::from_array(b)));
    let condition=|p:fn((V2,V2))->V2|{
        let mean=points.clone().map(p).sum::<V2>()/count as f64;
        let variance=points.clone().map(p).map(|v|(v-mean)*(v-mean)).sum::<V2>()/count as f64;
        let (s,c)=if variance.length()<1e-8{(1.,V2::ONE)}else{((2./variance.length()).sqrt(),mean)};
        M::from_cols(V3::X*s,V3::Y*s,(-c*s).extend(1.))
    };
    let a=condition(|p|p.0);
    let b=condition(|p|p.1);
    let mut rows=Vec::with_capacity(3*count);
    for (x,y) in points.clone(){
        let [x,y1,_]=(a*h(x)).to_array();
        let [u,v,_]=(b*h(y)).to_array();
        rows.extend([[x,y1,1.,0.,0.,0.,-u*x,-u*y1,u],
            [0.,0.,0.,x,y1,1.,-v*x,-v*y1,v],[v*x,v*y1,v,-u*x,-u*y1,-u,0.,0.,0.]]);
    }
    // Full pivoting preserves the same independent equations even when the markers
    // do not all follow one homography.
    let mut permutation=[0,1,2,3,4,5,6,7];
    for i in 0..8{
        let mut pivot=(0.,i,i);
        for (r,row) in rows.iter().enumerate().skip(i){
            for (c,v) in row.iter().enumerate().take(8).skip(i){
                if v.abs()>pivot.0{pivot=(v.abs(),r,c);}
            }
        }
        if pivot.0<1e-14{return None;}
        let (_,r,c)=pivot;
        rows.swap(r,i);permutation.swap(c,i);
        for row in &mut rows{row.swap(i,c);}
        let row=rows[i];
        for dst in &mut rows[i+1..]{
            let f=dst[i]/row[i];
            for j in i+1..9{dst[j]-=f*row[j];}
        }
    }
    let mut permuted=[0.;8];
    for i in (0..8).rev(){permuted[i]=(rows[i][8]-dot(&rows[i][i+1..8],&permuted[i+1..]))/rows[i][i];}
    let mut coefficients=[0.;9];coefficients[8]=1.;
    for (i,&j) in permutation.iter().enumerate(){coefficients[j]=permuted[i];}
    let mut m=b.inverse()*matrix(coefficients)*a;
    if !m.is_finite()||m.determinant().abs()<1e-15{return None;}
    let residual=|m:M,x:V2,y:V2|dehom(m*h(x)).distance_squared(y)+dehom(m.inverse()*h(y)).distance_squared(x);
    let cost=|m|points.clone().map(|(x,y)|residual(m,x,y)).sum::<f64>();
    let mut value=cost(m);
    let mut damping=1e-4;
    for _ in 0..50{
        if points.clone().last().is_some_and(|(x,y)|residual(m,x,y)/count as f64<=1e-16){break;}
        let inv=m.inverse();
        let mut normal=[0.;81];let mut rhs=[0.;9];
        for (x,y) in points.clone(){
            let z=m*h(x);let u=inv*h(y);
            let rf=y-dehom(z);let rb=x-dehom(u);
            let mut jac=[(V2::ZERO,V2::ZERO);9];
            for (i,d) in [V3::X,V3::Y,V3::Z].into_iter().enumerate(){
                for (j,(xc,uc)) in h(x).to_array().into_iter().zip(u.to_array()).enumerate(){
                    jac[i+3*j]=(projection_derivative(z,xc*d),projection_derivative(u,-uc*(inv*d)));
                }
            }
            for (i,(jf,jb)) in jac.into_iter().enumerate(){
                rhs[i]+=jf.dot(rf)+jb.dot(rb);
                for (j,(kf,kb)) in jac.into_iter().enumerate(){normal[9*i+j]+=jf.dot(kf)+jb.dot(kb);}
            }
        }
        for i in 0..9{normal[10*i]+=damping*normal[10*i].max(1e-12);}
        if !solve_linear(&mut normal,&mut rhs){break;}
        let next=m+M::from_cols_array(&rhs);
        let next_cost=cost(next);
        if next_cost<value{
            m=next;
            if value-next_cost<=1e-6*value{break;}
            value=next_cost;damping=(damping*0.3_f64).max(1e-12);
        }else{
            damping*=10.;
        }
    }
    m.is_finite().then(||m.transpose().to_cols_array_2d())
}

fn svd_basis(m:M)->Option<(M,M)> {
    let (e,v)=eigen((m.transpose()*m).to_cols_array_2d());
    let mut order=[0,1,2];order.sort_by(|&a,&b|e[b].total_cmp(&e[a]));
    let get=|i|V3::new(v[0][i],v[1][i],v[2][i]);
    let x=get(order[0]);let y=get(order[1]);
    let u=(m*x).try_normalize()?;let b=m*y;let w=(b-u*u.dot(b)).try_normalize()?;
    Some((M::from_cols(u,w,u.cross(w)),M::from_cols(x,y,x.cross(y))))
}
fn orthogonal(m:M)->Option<M> {let (u,v)=svd_basis(m)?;Some(u*v.transpose())}
fn fundamental(pairs:&[(V2,V2)])->Option<M> {
    if pairs.len()<8 {return None;}
    let a=normalize_2d(pairs.iter().map(|p|p.0))?;
    let b=normalize_2d(pairs.iter().map(|p|p.1))?;
    let mut n=[[0.;9];9];
    for &(x,y) in pairs {
        let [u,v,_]=(a*h(x)).to_array();let [x,y,_]=(b*h(y)).to_array();
        outer(&mut n,[x*u,x*v,x,y*u,y*v,y,u,v,1.]);
    }
    let m=matrix(null(n));
    let (_,v)=svd_basis(m)?;
    let projected=M::from_cols(m*v.x_axis,m*v.y_axis,V3::ZERO)*v.transpose();
    Some(b.transpose()*projected*a)
}

fn algebraic_point(samples:impl IntoIterator<Item=(Pose,V2)>)->Option<V3> {
    let mut a=[[0.;4];4];
    let mut count=0;
    for (pose,xy) in samples {
        let r=M::from_quat(pose.rotation).transpose();
        let p=[r.x_axis.extend(pose.translation.x),r.y_axis.extend(pose.translation.y),r.z_axis.extend(pose.translation.z)];
        outer(&mut a,(p[0]-xy.x*p[2]).to_array());
        outer(&mut a,(p[1]-xy.y*p[2]).to_array());
        count+=1;
    }
    if count<2 {return None;}
    let [x,y,z,w]=null(a);
    let p=V3::new(x,y,z)/w;
    p.is_finite().then_some(p)
}

fn projection_derivative(p:V3, delta:V3)->V2 {
    (delta.truncate()-dehom(p)*delta.z)/p.z
}

fn intersect(samples:impl Iterator<Item=(Pose,V2,f64)>+Clone)->Option<V3> {
    let mut point=algebraic_point(samples.clone().map(|(p,xy,_)|(p,xy)))?;
    let cost=|x|samples.clone().map(|(p,xy,w)|dehom(p.transform(x)).distance_squared(xy)*w*w).sum::<f64>();
    let mut error=cost(point);
    let mut damping=1e-4;
    for _ in 0..50 {
        let mut a=[0.;9];
        let mut b=[0.;3];
        for (p,xy,w) in samples.clone() {
            let camera=p.transform(point);
            let residual=(xy-dehom(camera))*w;
            let jac=[V3::X,V3::Y,V3::Z].map(|axis|projection_derivative(camera,p.rotation*axis)*w);
            for i in 0..3 {
                b[i]+=jac[i].dot(residual);
                for j in 0..3 {a[3*i+j]+=jac[i].dot(jac[j]);}
            }
        }
        for i in 0..3 {a[4*i]+=damping*a[4*i].max(1e-12);}
        if !solve_linear(&mut a,&mut b){break;}
        let candidate=point+V3::from_array(b);
        let next=cost(candidate);
        if next<error {
            point=candidate;
            if error-next<1e-24 {break;}
            error=next;
            damping*=0.3;
        } else {
            damping*=10.;
            if damping>1e12 {break;}
        }
    }
    (point.is_finite() && samples.clone().all(|(p,_,_)|p.transform(point).z>=0.)).then_some(point)
}

fn essential_pose(pair:(V2,V2),e:M)->Option<Pose> {
    let (u,v)=svd_basis(e)?;
    let w=M::from_cols(V3::Y,-V3::X,V3::Z);
    for w in [w,w.transpose()] {for t in [u.z_axis,-u.z_axis] {
        let p=Pose{rotation:Q::from_mat3(&(u*w*v.transpose())).normalize(),translation:t};
        if algebraic_point([(Pose::IDENTITY,pair.0),(p,pair.1)]).is_some_and(|x|x.z>0. && p.transform(x).z>0.) {
            return Some(p);
        }
    }}
    None
}

#[derive(Clone,Copy)]
struct Obs {camera:usize,track:usize,xy:V2,weight:f64}
fn common<'a>(a:usize,b:usize, obs:&'a [Obs], by_frame:&'a [Vec<usize>])->impl Iterator<Item=(Obs,Obs)>+'a {
    let (mut i,mut j)=(0,0);
    std::iter::from_fn(move || {
        while i<by_frame[a].len() && j<by_frame[b].len() {
            let x=obs[by_frame[a][i]];let y=obs[by_frame[b][j]];
            match x.track.cmp(&y.track) {
                std::cmp::Ordering::Less=>i+=1,
                std::cmp::Ordering::Greater=>j+=1,
                std::cmp::Ordering::Equal=>{i+=1;j+=1;return Some((x,y));}
            }
        }
        None
    })
}

fn refine_seed(lens:Intrinsics,pairs:&[(V2,V2)])->Intrinsics {
    // Constrain the pixel-space fundamental matrix to equal essential singular values.
    let Some(f)=fundamental(pairs) else {return lens;};
    let cost=|scale:f64| {
        let k=M::from_diagonal(V3::new(scale,scale,1.));
        let e=k*f*k;
        let l=e*e.transpose();
        let tr=l.x_axis.x+l.y_axis.y+l.z_axis.z;
        let r=l*e-e*(0.5*tr);
        (r.x_axis.length_squared()+r.y_axis.length_squared()+r.z_axis.length_squared())/tr.powi(3)
    };
    let half=std::f64::consts::LN_2;
    let mut best=(0.,cost(1.));
    for i in -16..=16 {
        let z=f64::from(i)*half/8.;let c=cost(z.exp());
        if c<best.1 {best=(z,c);}
    }
    if best.1>=cost(1.)*0.99 {return lens;}
    let mut lo=best.0-half/8.;let mut hi=best.0+half/8.;
    for _ in 0..30 {
        let a=(2.*lo+hi)/3.;let b=(lo+2.*hi)/3.;
        if cost(a.exp())<cost(b.exp()) {hi=b;}else{lo=a;}
    }
    Intrinsics{focal:lens.focal*((lo+hi)*0.5).exp(),..lens}
}

fn resect(known:&[(V3,V2,f64)])->Option<Pose> {
    if known.len()<6 {return None;}
    let c=known.iter().map(|p|p.0).sum::<V3>()/known.len() as f64;
    let d=known.iter().map(|p|p.0.distance(c)).sum::<f64>()/known.len() as f64;
    if d<1e-12 {return None;}
    let s=3_f64.sqrt()/d;
    let mut n=[[0.;12];12];
    for &(x,y,w) in known {
        let V3{x:a,y:b,z:c}=(x-c)*s;
        let (u,v)=(y.x,y.y);
        outer(&mut n,[a,b,c,1.,0.,0.,0.,0.,-u*a,-u*b,-u*c,-u].map(|x|x*w));
        outer(&mut n,[0.,0.,0.,0.,a,b,c,1.,-v*a,-v*b,-v*c,-v].map(|x|x*w));
    }
    let p=null(n);
    let m=matrix([p[0],p[1],p[2],p[4],p[5],p[6],p[8],p[9],p[10]]);
    let scale=((m.x_axis.length()+m.y_axis.length()+m.z_axis.length())*s/3.).copysign(m.determinant());
    let rot=orthogonal(m*(s/scale))?;
    let translation=V3::new(p[3],p[7],p[11])/scale-rot*c;
    translation.is_finite().then(||Pose{rotation:Q::from_mat3(&rot).normalize(),translation})
}

fn projection(p:Pose,x:V3,k:Intrinsics)->V2 {k.project(dehom(p.transform(x)))}
fn pose_cost(p:Pose,known:&[(V3,V2,f64)])->f64 {
    known.iter().map(|&(x,y,w)|dehom(p.transform(x)).distance_squared(y)*w*w).sum()
}
fn fit_pose(mut p:Pose,known:&[(V3,V2,f64)],tripod:bool)->Pose {
    let n=if tripod {3}else{6};
    let mut old=pose_cost(p,known);let mut damping=1e-4;
    for _ in 0..50 {
        let mut a=[0.;36];let mut b=[0.;6];
        for &(x,y,w) in known {
            let rot=p.rotation*x;
            let camera=rot+p.translation;
            let f=dehom(camera);let residual=(y-f)*w;
            let inv=w/camera.z;
            let j=[V3::X.cross(rot),V3::Y.cross(rot),V3::Z.cross(rot),V3::X,V3::Y,V3::Z]
                .map(|v|(v.truncate()-f*v.z)*inv);
            for i in 0..n {
                b[i]+=j[i].dot(residual);
                for k in 0..=i {a[i*n+k]+=j[i].dot(j[k]);}
            }
        }
        for i in 0..n {
            for k in 0..i {a[k*n+i]=a[i*n+k];}
            a[i*n+i]+=damping*a[i*n+i].max(1e-10);
        }
        if !solve_linear(&mut a[..n*n],&mut b[..n]) || dot(&b[..n],&b[..n])<1e-24 {break;}
        let q=p.step(&b[..n]);let cost=pose_cost(q,known);
        if cost<old {p=q;if old-cost<1e-22{break;}old=cost;damping*=0.3;}else{damping*=10.;}
    }
    p
}

fn slots(refine:Refine,k:Intrinsics)->Vec<usize> {
    let mut out=Vec::new();
    if refine.focal {out.push(0);}
    if refine.principal {out.extend([1,2]);}
    let order=match k.distortion {Distortion::Brown=>4,Distortion::Polynomial=>3,_=>2};
    out.extend((0..order).filter(|&i|refine.radial[i]).map(|i|i+3));
    if k.distortion!=Distortion::Division {out.extend((0..2).filter(|&i|refine.tangential[i]).map(|i|i+7));}
    out
}
fn adjust(k:&mut Intrinsics,i:usize,delta:f64) {
    match i {
        0=>k.focal*=delta.exp(), 1|2=>k.principal[i-1]+=delta*k.image_size[i-1] as f64,
        3..=6=>k.radial[i-3]+=delta, _=>k.tangential[i-7]+=delta,
    }
}

#[derive(Clone, Default)]
struct Row {pt:usize,pose:[V2;6],point:[V2;3],lens:[V2;9],r:V2}

fn accumulate<const N:usize>(block:&mut [[f64;N];N],rhs:&mut [f64],jac:&[V2],r:V2){
    for (i,&v) in jac.iter().enumerate(){
        rhs[i]+=v.dot(r);
        for (a,&u) in block[i].iter_mut().zip(&jac[..=i]){*a+=v.dot(u);}
    }
}

fn factor_block<const N:usize>(block:&mut [[f64;N];N],n:usize,lambda:f64){
    for i in 0..n{
        block[i][i]+=lambda*block[i][i].max(1e-10);
        for j in 0..=i{
            let v=block[i][j]-dot(&block[i][..j],&block[j][..j]);
            block[i][j]=if i==j{v.max(f64::MIN_POSITIVE).sqrt()}else{v/block[j][j]};
        }
    }
}

fn dot(a:&[f64],b:&[f64])->f64 {a.iter().zip(b).map(|(x,y)|x*y).sum()}
fn evaluate(p:&[Option<Pose>],x:&[Option<V3>],k:Intrinsics,obs:&[Obs])->f64 {
    let error=|o:&Obs|Some(projection(p[o.camera]?,x[o.track]?,k).distance_squared(o.xy)*o.weight*o.weight);
    if obs.len()>=2048{obs.par_chunks(1024).map(|v|v.iter().filter_map(error).sum::<f64>()).sum()}
    else{obs.iter().filter_map(error).sum()}
}

fn bundle(poses:&mut [Option<Pose>],points:&mut [Option<V3>],lens:&mut Intrinsics,obs:&[Obs],anchor:usize,options:&SolveOptions,progress:&impl Fn(f32)->bool,profile:bool) {
    use std::time::{Duration,Instant};
    let mut clock=profile.then(Instant::now);
    let mut times=[Duration::ZERO;4];
    let mut mark=|phase:usize|{if let Some(start)=clock{let now=Instant::now();times[phase]+=now-start;clock=Some(now);}};
    let intrinsics=slots(options.refine,*lens);
    let d=if options.tripod {3}else{6};
    let point_offset=poses.len()*d;
    let g=point_offset+points.len()*3;
    let n=g+intrinsics.len();
    let mut old=evaluate(poses,points,*lens,obs);
    let mut lambda=1e-3;
    let eligible;
    let obs=if poses.iter().all(Option::is_some)&&points.iter().all(Option::is_some){obs}
        else{eligible=obs.iter().copied().filter(|o|poses[o.camera].is_some()&&points[o.track].is_some()).collect::<Vec<_>>();&eligible};
    let mut rows=vec![Row::default();obs.len()];
    let mut system=schur::System::new(obs,poses.len(),points.len(),d,intrinsics.len(),anchor);
    let mut trial_x=points.to_vec();let mut trial_p=poses.to_vec();
    let mut step=vec![0.;n];
    mark(0);
    for iteration in 0..options.iterations {
        if old<1e-20 || !progress(iteration as f32/options.iterations as f32) {break;}
        let k=*lens;
        let linearize=|o:&Obs|{
            let (p,x)=(poses[o.camera].unwrap(),points[o.track].unwrap());
            let rotation=M::from_quat(p.rotation);
            let rot=rotation*x;
            let world=rot+p.translation;
            let xy=dehom(world);
            let (f,[dx,dy],lens_jac)=k.project_jacobian(xy,!intrinsics.is_empty());
            let weight=o.weight/world.z;
            let jac=|v:V3|(dx*(v.x-xy.x*v.z)+dy*(v.y-xy.y*v.z))*weight;
            let r=(o.xy-f)*o.weight;
            let axes=[V3::X,V3::Y,V3::Z];
            let mut row=Row{pt:o.track,r,..Row::default()};
            if o.camera!=anchor {
                for i in 0..3 {row.pose[i]=jac(axes[i].cross(rot));}
                if d==6 {for i in 0..3 {row.pose[3+i]=jac(axes[i]);}}
            }
            row.point=[jac(rotation.x_axis),jac(rotation.y_axis),jac(rotation.z_axis)];
            for (i,&slot) in intrinsics.iter().enumerate(){row.lens[i]=lens_jac[slot]*o.weight;}
            row
        };
        if obs.len()>=2048{
            rows.par_iter_mut().with_min_len(512).zip(obs).for_each(|(row,o)|*row=linearize(o));
        }else{
            for (row,o) in rows.iter_mut().zip(obs){*row=linearize(o);}
        }
        mark(1);
        let solved=system.solve(&rows,lambda,&mut step);
        mark(2);
        if !solved{
            lambda*=10.;
            if lambda>1e16{break;}
            continue;
        }
        let mut trial_k=k;
        for (i,&slot) in intrinsics.iter().enumerate(){adjust(&mut trial_k,slot,step[g+i]);}
        for (i,&p) in poses.iter().enumerate(){trial_p[i]=p.map(|p|p.step(&step[i*d..i*d+d]));}
        let offset=poses.len()*d;
        for (i,&x) in points.iter().enumerate(){
            let j=offset+3*i;
            trial_x[i]=x.map(|x|x+V3::new(step[j],step[j+1],step[j+2]));
        }
        let cost=evaluate(&trial_p,&trial_x,trial_k,obs);
        mark(3);
        if cost<old {
            poses.copy_from_slice(&trial_p);points.copy_from_slice(&trial_x);*lens=trial_k;
            lambda=(lambda*0.3_f64).max(1e-12);
            if old-cost<1e-18 || old-cost<=1e-6*old {break;}old=cost;
        }else{
            lambda*=10.;
            if lambda>1e16 {break;}
        }
    }
    if profile{
        let [setup,jacobian,schur,trial]=times.map(|d|d.as_secs_f64()*1000.);
        eprintln!("ba-track bundle rows={} setup_ms={setup:.3} jacobian_ms={jacobian:.3} schur_ms={schur:.3} trial_ms={trial:.3}",obs.len());
    }
}

pub fn solve(observations:&[Observation],lens:Intrinsics,options:&SolveOptions)->Option<Reconstruction> {
    solve_with_progress(observations,lens,options,|_|true)
}

pub fn solve_with_progress(observations:&[Observation],mut lens:Intrinsics,options:&SolveOptions,progress:impl Fn(f32)->bool)->Option<Reconstruction> {
    if !progress(0.){return None;}
    if !lens.focal.is_finite() || lens.focal<=0. || lens.aspect<=0. {return None;}
    let profile=std::env::var_os("BAKU_PROFILE_TRACK_SOLVE").is_some();
    let mut stamp=profile.then(std::time::Instant::now);
    let mut phase=|name|{if let Some(start)=stamp{
        let now=std::time::Instant::now();
        eprintln!("ba-track solve {name}_ms={:.3}",(now-start).as_secs_f64()*1000.);
        stamp=Some(now);
    }};
    let frames=observations.iter().filter(|o|o.weight>0.).map(|o|o.frame).collect::<std::collections::BTreeSet<_>>();
    let frames=frames.into_iter().enumerate().map(|(i,f)|(f,i)).collect::<BTreeMap<_,_>>();
    if frames.len()<2 {return None;}
    let point_count=observations.iter().map(|o|o.track).max()?.checked_add(1)?;
    let mut obs=Vec::with_capacity(observations.len());
    for o in observations {
        let xy=V2::from_array(o.pixel);
        if o.weight>0. && o.weight.is_finite() && xy.is_finite(){obs.push(Obs{camera:frames[&o.frame],track:o.track,xy,weight:o.weight});}
    }
    obs.sort_unstable_by_key(|o|(o.camera,o.track));obs.dedup_by_key(|o|(o.camera,o.track));
    let mut by_frame=vec![Vec::new();frames.len()];let mut by_point=vec![Vec::new();point_count];
    for (i,o) in obs.iter().enumerate(){by_frame[o.camera].push(i);by_point[o.track].push(i);}
    let mut poses=vec![None;frames.len()];let mut points=vec![None;point_count];
    let anchor;
    let mut selected=None;
    if options.tripod {
        anchor=0;
        let mut prev=Pose::IDENTITY;
        for (i,markers) in by_frame.iter().enumerate(){
            if !progress(0.6*i as f32/by_frame.len() as f32){return None;}
            if markers.is_empty(){continue;}
            let known=markers.iter().filter_map(|&j|{let o=obs[j];Some((points[o.track]?,lens.unproject(o.xy),o.weight))}).collect::<Vec<(V3,V2,f64)>>();
            let mut cross=M::ZERO;
            for &(x,y,w) in &known {
                let x=x.normalize();let y=h(y).normalize()*(w*w);
                cross+=M::from_cols(y*x.x,y*x.y,y*x.z);
            }
            if let Some(r)=orthogonal(cross){prev.rotation=Q::from_mat3(&r).normalize();}
            if !known.is_empty(){prev=fit_pose(prev,&known,true);}
            poses[i]=Some(prev);
            for &j in markers {let o=obs[j];if points[o.track].is_none(){points[o.track]=Some(prev.rotation.conjugate()*h(lens.unproject(o.xy)).normalize()*5.);}}
        }
    }else{
        let mut normalized=obs.iter().map(|&o|Obs{xy:lens.unproject(o.xy),..o}).collect::<Vec<_>>();
        let frame_ids=frames.keys().copied().collect::<Vec<_>>();
        let pair=if options.select_keyframes||options.keyframes.is_none(){
            keyframes::select(&frame_ids,&normalized,&by_frame,lens,&|p|progress(p*0.25))
        }else{None};
        if !progress(0.25){return None;}
        if let Some((a,b))=pair {selected=Some([frame_ids[a],frame_ids[b]]);}
        let (first,second)=pair.or_else(||{
            let [a,b]=options.keyframes?;
            let (a,b)=(a.min(b),a.max(b));
            Some((*frames.get(&a)?,*frames.get(&b)?))
        })?;
        if first==second {return None;}
        anchor=first;
        let mut matching=common(first,second,&normalized,&by_frame).map(|(a,b)|(a.xy,b.xy)).collect::<Vec<_>>();
        if options.refine.focal {
            lens=refine_seed(lens,&matching);
            for (norm,pixel) in normalized.iter_mut().zip(&obs){norm.xy=lens.unproject(pixel.xy);}
            matching.clear();
            matching.extend(common(first,second,&normalized,&by_frame).map(|(a,b)|(a.xy,b.xy)));
        }
        poses[first]=Some(Pose::IDENTITY);
        poses[second]=Some(essential_pose(*matching.first()?,fundamental(&matching)?)?);
        let triangulate=|poses:&[Option<Pose>], points:&mut [Option<V3>]| {
            for (i,markers) in by_point.iter().enumerate(){
                if points[i].is_some() {continue;}
                let samples=markers.iter().filter_map(|&j|{let o=normalized[j];Some((poses[o.camera]?,o.xy,o.weight))});
                if let Some(p)=intersect(samples){points[i]=Some(p);}
            }
        };
        let mut normalized_lens=Intrinsics::new(1.,[0,0]);
        let initialization=SolveOptions{refine:Refine::default(),..*options};
        triangulate(&poses,&mut points);
        phase("seed");
        bundle(&mut poses,&mut points,&mut normalized_lens,&normalized,anchor,&initialization,&|p|progress(0.25+0.15*p),profile);
        phase("seed_bundle");
        let mut solved=2;
        if points.iter().all(Option::is_some) {
            // Once all points have been triangulated, each remaining camera
            // can be initialized independently against the fixed geometry.
            let endpoints=[(first,poses[first]?),(second,poses[second]?)];
            let init=|(i,p): (usize,&mut Option<Pose>),known:&mut Vec<(V3,V2,f64)>|{
                if p.is_some(){return;}
                known.clear();
                known.extend(by_frame[i].iter().map(|&j|{let o=normalized[j];(points[o.track].unwrap(),o.xy,o.weight)}));
                if known.len()<5{return;}
                let previous=endpoints.into_iter().min_by_key(|(frame,_)|i.abs_diff(*frame)).unwrap().1;
                let guess=resect(known).filter(|&p|pose_cost(p,known)<pose_cost(previous,known)).unwrap_or(previous);
                *p=Some(fit_pose(guess,known,false));
            };
            if poses.len()>=8{
                poses.par_iter_mut().with_min_len(4).enumerate().for_each_init(Vec::new,|known,p|init(p,known));
            }else{
                let mut known=Vec::new();
                for p in poses.iter_mut().enumerate(){init(p,&mut known);}
            }
            solved=poses.iter().filter(|p|p.is_some()).count();
        }
        loop {
            if !progress(0.4+0.2*solved as f32/frames.len() as f32){return None;}
            let Some((count,i))=by_frame.iter().enumerate().filter(|(i,_)|poses[*i].is_none())
                .map(|(i,v)|(v.iter().filter(|&&j|points[obs[j].track].is_some()).count(),i)).max() else {break;};
            if count<5 {break;}
            let known=by_frame[i].iter().filter_map(|&j|{let o=normalized[j];Some((points[o.track]?,o.xy,o.weight))}).collect::<Vec<_>>();
            let previous=poses.iter().enumerate().filter_map(|(j,p)|p.map(|p|(j.abs_diff(i),p))).min_by_key(|p|p.0)?.1;
            let guess=resect(&known).filter(|&p|pose_cost(p,&known)<pose_cost(previous,&known)).unwrap_or(previous);
            poses[i]=Some(fit_pose(guess,&known,false));
            solved+=1;
            triangulate(&poses,&mut points);
        }
        phase("resection");
        bundle(&mut poses,&mut points,&mut normalized_lens,&normalized,anchor,&initialization,&|p|progress(0.6+0.2*p),profile);
        phase("global_bundle");
    }
    if !progress(0.8){return None;}
    if options.tripod || !slots(options.refine,lens).is_empty(){
        bundle(&mut poses,&mut points,&mut lens,&obs,anchor,options,&|p|progress(0.8+0.18*p),profile);
        phase("intrinsics_bundle");
    }
    if !progress(0.98){return None;}
    let center=poses.iter().flatten().map(|p|p.translation).sum::<V3>()/poses.iter().flatten().count() as f64;
    let radius=poses.iter().flatten().map(|p|p.translation.distance_squared(center)).fold(0.,f64::max).sqrt();
    if radius>0.{
        for pose in poses.iter_mut().flatten(){pose.translation/=radius;}
        for point in points.iter_mut().flatten(){*point/=radius;}
    }
    let mut frame_errors=vec![(0.,0usize);frames.len()];let mut track_errors=vec![(0.,0usize);point_count];
    let mut sum=0.;let mut count=0;
    for o in &obs {
        let (Some(p),Some(x))=(poses[o.camera],points[o.track]) else{continue;};
        let r=projection(p,x,lens).distance(o.xy);
        sum+=r;count+=1;
        frame_errors[o.camera].0+=r;frame_errors[o.camera].1+=1;
        track_errors[o.track].0+=r;track_errors[o.track].1+=1;
    }
    if count==0 || !sum.is_finite() || !progress(1.){return None;}
    let mean=|(s,n):(f64,usize)|s/n.max(1) as f64;
    Some(Reconstruction{intrinsics:lens,error:sum/count as f64,keyframes:selected,
        frame_errors:frames.values().filter_map(|&i|poses[i].map(|_|mean(frame_errors[i]))).collect(),
        poses:frames.into_iter().filter_map(|(f,i)|poses[i].map(|p|(f,p))).collect(),
        points:points.into_iter().map(|v|v.map(|v|v.to_array())).collect(),track_errors:track_errors.into_iter().map(mean).collect()})
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn recover_focal_from_four_frames() {
        let lens=Intrinsics::new(860.,[1440,900]);
        let mut obs=Vec::new();
        for frame in 0..4 {
            let f=f64::from(frame);
            let pose=Pose{rotation:Q::from_scaled_axis(V3::new(-0.035*f,0.08*f,0.015*f)),translation:V3::new(0.2*f,0.02*f*f,0.13*f)};
            for track in 0..42 {
                let point=V3::new((track%7) as f64*0.37-1.,(track/7) as f64*0.25-0.7,3.4+((track*13)%19) as f64*0.16);
                obs.push(Observation{frame,track,pixel:projection(pose,point,lens).to_array(),weight:1.});
            }
        }
        let r=solve(&obs,Intrinsics::new(720.,[1440,900]),&SolveOptions{keyframes:Some([0,3]),refine:Refine{focal:true,..Refine::default()},..SolveOptions::default()}).unwrap();
        assert_eq!(r.poses.len(),4);
        assert!(r.error<0.01,"{}",r.error);
        assert!((r.intrinsics.focal-860.).abs()<0.1,"{}",r.intrinsics.focal);
    }
}
