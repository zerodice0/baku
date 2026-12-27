use super::{Intrinsics, M, Obs, Pose, V2, V3, bundle, common, dehom, essential_pose, fundamental, h, homography, intersect, projection_derivative, solve_linear};

fn residual(f: M, inv: M, a: V2, b: V2, epipolar: bool) -> [f64; 4] {
    if epipolar {
        let x = f * h(a);
        let y = f.transpose() * h(b);
        let d = h(b).dot(x);
        [d / x.truncate().length(), d / y.truncate().length(), 0., 0.]
    } else {
        let x = dehom(f * h(a)) - b;
        let y = dehom(inv * h(b)) - a;
        [x.x, x.y, y.x, y.y]
    }
}

fn geometric_fit(mut model: M, pairs: &[(V2, V2)], epipolar: bool) -> M {
    let mut p = model.to_cols_array();
    let fixed = (0..9).max_by(|&a,&b| p[a].abs().total_cmp(&p[b].abs())).unwrap();
    let scale = p[fixed];
    p.iter_mut().for_each(|v| *v /= scale);
    let inv = |m: M| if epipolar { M::IDENTITY } else { m.inverse() };
    let cost = |m| {
        let i = inv(m);
        pairs.iter().flat_map(|&(a,b)| residual(m,i,a,b,epipolar)).map(|v|v*v).sum::<f64>()
    };
    model = M::from_cols_array(&p);
    let mut error = cost(model);
    let mut damping = 1e-3;
    for _ in 0..50 {
        if error <= 1e-16 * pairs.len() as f64 { break; }
        let mut lhs = [0.; 81];
        let mut rhs = [0.; 9];
        let inverse = inv(model);
        let perturbed: [(M,M);9] = std::array::from_fn(|i| {
            let mut q=p;
            q[i]+=1e-7;
            let q=M::from_cols_array(&q);
            (q,inv(q))
        });
        for &(a,b) in pairs {
            let r = residual(model,inverse,a,b,epipolar);
            let jac = std::array::from_fn::<_,9,_>(|i| {
                if i==fixed {return [0.;4];}
                let (m,m_inv)=perturbed[i];
                let next=residual(m,m_inv,a,b,epipolar);
                std::array::from_fn(|j|(next[j]-r[j])*1e7)
            });
            for i in 0..9 {
                rhs[i]-=(0..4).map(|k|jac[i][k]*r[k]).sum::<f64>();
                for j in 0..9 { lhs[9*i+j]+=(0..4).map(|k|jac[i][k]*jac[j][k]).sum::<f64>(); }
            }
        }
        for i in 0..9 { lhs[10*i]+=damping*lhs[10*i].max(1e-12); }
        if !solve_linear(&mut lhs,&mut rhs) { break; }
        let q=std::array::from_fn(|i|p[i]+rhs[i]);
        let candidate=M::from_cols_array(&q);
        let next=cost(candidate);
        if next<error {
            p=q;
            model=candidate;
            if error-next<1e-18 {break;}
            error=next;
            damping*=0.3;
        } else {
            damping*=10.;
            if damping>1e12 {break;}
        }
    }
    model
}

fn gric(model: M, pairs: &[(V2,V2)], lens: Intrinsics, epipolar: bool) -> f64 {
    let (d,k) = if epipolar {(3.,7.)} else {(2.,8.)};
    let n = pairs.len() as f64;
    let inverse = if epipolar { M::IDENTITY } else { model.inverse() };
    let errors = pairs.iter().map(|&(a,b)| {
        let e = residual(model,inverse,lens.project(a),lens.project(b),epipolar).iter().map(|v|v*v).sum::<f64>();
        (e*e/0.01).min(2.*(4.-d))
    });
    errors.sum::<f64>() + 4_f64.ln()*d*n + (4.*n).ln()*k
}

const BLOCK: usize = 19;
const AXES: [V3;3] = [V3::X,V3::Y,V3::Z];

// The seven similarity directions constrain the nullspace of JᵀJ. Eliminate the
// independent point blocks before inverting the fixed-size bordered camera system.
fn covariance(poses: [Pose;2], points: &[Option<V3>], matches: &[(Obs,Obs)]) -> Option<f64> {
    let mut reduced = [0.;BLOCK*BLOCK];
    let mut gram = [0.;BLOCK*BLOCK];
    let mut trace = 0.;
    let mut count = 0;
    for (i,p) in poses.into_iter().enumerate() {
        for (a,axis) in AXES.into_iter().enumerate() {
            let delta=-(p.rotation*axis);
            for j in 0..3 {
                let row=6*i+j;
                reduced[row*BLOCK+15+a]=delta[j];
                reduced[(15+a)*BLOCK+row]=delta[j];
                let row=row+3;
                reduced[row*BLOCK+12+a]=delta[j];
                reduced[(12+a)*BLOCK+row]=delta[j];
            }
        }
        for j in 0..3 {
            let row=6*i+3+j;
            reduced[row*BLOCK+18]=p.translation[j];
            reduced[18*BLOCK+row]=p.translation[j];
        }
    }
    for (&p,&(first,second)) in points.iter().zip(matches) {
        let Some(p)=p else {continue;};
        let mut diagonal=M::ZERO;
        let mut cross=[V3::ZERO;BLOCK];
        for (i,(pose,marker)) in poses.into_iter().zip([first,second]).enumerate() {
            let rotated=pose.rotation*p;
            let cam=rotated+pose.translation;
            let xyz=AXES.map(|e|projection_derivative(cam,pose.rotation*e)*marker.weight);
            let mut camera=[V2::ZERO;6];
            for (j,e) in AXES.into_iter().enumerate(){
                camera[j]=projection_derivative(cam,e.cross(rotated))*marker.weight;
                camera[j+3]=projection_derivative(cam,e)*marker.weight;
            }
            diagonal+=M::from_cols_array_2d(&std::array::from_fn(|j|std::array::from_fn(|k|xyz[j].dot(xyz[k]))));
            for j in 0..6 {
                let row=6*i+j;
                cross[row]=V3::from_array(xyz.map(|v|v.dot(camera[j])));
                for k in 0..6 {reduced[row*BLOCK+6*i+k]+=camera[j].dot(camera[k]);}
            }
        }
        cross[12..15].copy_from_slice(&AXES);
        for (i,e) in AXES.into_iter().enumerate(){cross[15+i]=e.cross(p);}
        cross[18]=p;
        let inverse=diagonal.inverse();
        if !inverse.is_finite(){return None;}
        let eliminated=cross.map(|v|inverse*v);
        for i in 0..BLOCK {for j in 0..BLOCK {
            reduced[i*BLOCK+j]-=cross[i].dot(eliminated[j]);
            gram[i*BLOCK+j]+=eliminated[i].dot(eliminated[j]);
        }}
        trace+=inverse.x_axis.x+inverse.y_axis.y+inverse.z_axis.z;
        count+=1;
    }
    if count<5 {return None;}
    for i in 0..BLOCK {
        let mut a=reduced;
        let mut b=[0.;BLOCK];
        b[i]=1.;
        if !solve_linear(&mut a,&mut b){return None;}
        trace+=(0..BLOCK).map(|j|b[j]*gram[i*BLOCK+j]).sum::<f64>();
    }
    let count=f64::from(count);
    (trace.is_finite() && trace>0.).then(||(count+12.)/(3.*count).powi(2)*trace)
}

pub(super) fn select(frames: &[i32], obs: &[Obs], by_frame: &[Vec<usize>], lens: Intrinsics, progress:&impl Fn(f32)->bool) -> Option<(usize,usize)> {
    let k = M::from_cols(V3::new(lens.focal,0.,0.),V3::new(0.,lens.focal*lens.aspect,0.),h(V2::from_array(lens.principal)));
    let n = k.inverse();
    let mut a=frames.partition_point(|&frame|frame<1);
    let mut best=None;
    let mut best_ratio=0.;
    let mut matches=Vec::new();
    let mut pairs=Vec::new();
    let mut from=Vec::new();
    let mut to=Vec::new();
    let mut points=Vec::new();
    let mut normalized=Vec::new();
    while a+1<frames.len() {
        let mut candidate=None;
        for b in a+1..frames.len() {
            let fraction=(a as f32+(b-a) as f32/frames.len() as f32)/frames.len() as f32;
            if !progress(fraction){return None;}
            matches.clear();
            matches.extend(common(a,b,obs,by_frame));
            if matches.len()<8 || 10*matches.len()<4*(by_frame[a].len()+by_frame[b].len()) {continue;}
            pairs.clear();from.clear();to.clear();
            for &(x,y) in &matches {pairs.push((x.xy,y.xy));from.push(x.xy.to_array());to.push(y.xy.to_array());}
            let Some(linear)=homography(&from,&to) else {continue;};
            let h0 = M::from_cols_array_2d(&linear).transpose();
            let Some(f0)=fundamental(&pairs) else {continue;};
            let hp = k*geometric_fit(h0,&pairs,false)*n;
            let fp = k*geometric_fit(f0,&pairs,true)*n;
            if gric(hp,&pairs,lens,false)<=gric(fp,&pairs,lens,true) {continue;}
            let Some(pose)=essential_pose(pairs[0],n*fp*k) else {continue;};
            points.clear();normalized.clear();
            let mut good=0;
            for (track,&(x,y)) in matches.iter().enumerate() {
                let point=intersect([(Pose::IDENTITY,x.xy,x.weight),(pose,y.xy,y.weight)].into_iter());
                good+=usize::from(point.is_some());
                points.push(point);
                normalized.push(Obs{camera:0,track,..x});
                normalized.push(Obs{camera:1,track,..y});
            }
            let ratio=good as f64/pairs.len() as f64;
            if ratio<best_ratio {continue;}
            best_ratio=ratio;
            let mut poses=[Some(Pose::IDENTITY),Some(pose)];
            bundle(&mut poses,&mut points,&mut Intrinsics::new(1.,[0,0]),&normalized,0,&Default::default(),&|_|progress(fraction),false);
            if !progress(fraction){return None;}
            let Some(score)=covariance([poses[0]?,poses[1]?],&points,&matches) else {continue;};
            if candidate.is_none_or(|(_,old)|score<=old){candidate=Some((b,score));}
        }
        if let Some((b,score))=candidate {
            if best.is_none_or(|(_,_,old)|score<old){best=Some((a,b,score));}
            a=b;
        } else {
            a=frames.partition_point(|&frame|frame<frames[a].saturating_add(10));
        }
    }
    best.map(|(a,b,_)|(a,b))
}
