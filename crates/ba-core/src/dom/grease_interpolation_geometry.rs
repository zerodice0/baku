use super::*;
use crate::dom::grease_pencil_splines::update_bezier_handles;

type Sample=(usize,usize,f32);
#[derive(Clone,Copy)]
pub(super) struct Control {pub p:Vec3,pub h:[Vec3;2],pub types:[i32;2]}

fn neighbor(range:&Range<usize>,i:usize,delta:isize,cyclic:bool)->usize {
    let j=(i-range.start) as isize+delta;
    range.start+if cyclic{j.rem_euclid(range.len() as isize) as usize}else{j.clamp(0,range.len() as isize-1) as usize}
}

pub(super) fn controls(v:Value<'_>,range:Range<usize>,kind:i32,cyclic:bool,reverse:bool,samples:&[Sample])->Vec<Control>{
    let p=attribute(v,"position");
    let h=[attribute(v,"handle_left"),attribute(v,"handle_right")];
    let ty=[attribute(v,"handle_type_left"),attribute(v,"handle_type_right")];
    let pos=|i|Vec3::from_array(float(p,i,[0.;3]));
    let side=if reverse{[1,0]}else{[0,1]};
    let sign=if reverse{-1}else{1};
    let handles=|i|side.map(|j|Vec3::from_array(float(h[j],i,pos(i).to_array())));
    let types=|i|side.map(|j|int(ty[j],i,0));
    let at=|i,j:isize|neighbor(&range,i,j*sign,cyclic);
    let n=samples.len();
    let mut result=Vec::with_capacity(n);
    for (i,&(a,b,t)) in samples.iter().enumerate(){
        let prev=(i>0 || cyclic).then(||samples[(i+n-1)%n]);
        let next=(i+1<n || cyclic).then(||samples[(i+1)%n]);
        let left=match prev{Some((x,_,u)) if x==a=>t-u,Some((x,_,u)) if t==0. && x==at(a,-1)=>1.-u,_=>if t==0.{1.}else{t}};
        let right=match next{Some((x,_,u)) if x==a=>u-t,_=>1.-t};
        let p=pos(a);
        let c=match kind {
            0=>{
                let [a,b,c,d]=[-1,0,1,2].map(|j|pos(at(a,j)));
                let q=1.-t;
                let t2=t*t;
                let t3=t2*t;
                let p=(a*(-t+2.*t2-t3)+b*(2.-5.*t2+3.*t3)+c*(t+4.*t2-3.*t3)+d*(-t2+t3))*0.5;
                let dir=(a*(q*(3.*t-1.))+b*(9.*t2-10.*t)+c*(10.*q-9.*q*q)+d*(t*(3.*t-2.)))/6.;
                Control{p,h:[p-dir*left,p+dir*right],types:[3,3]}
            },
            2=>{
                let t0=types(a);
                if t==0.{
                    let h=handles(a);
                    Control{p,h:[p.lerp(h[0],left),p.lerp(h[1],right)],types:t0}
                }else{
                    let q=pos(b);
                    let x=handles(a)[1];let y=handles(b)[0];
                    let m=p.lerp(x,t);let n=x.lerp(y,t);let o=y.lerp(q,t);
                    let z=m.lerp(n,t);let w=n.lerp(o,t);
                    let p=z.lerp(w,t);
                    let deriv=w-z;
                    let ty=if t0[1]==2 && types(b)[0]==2{2}else{3};
                    Control{p,h:[p-deriv*left,p+deriv*right],types:[ty,ty]}
                }
            },
            _=>Control{p:p.lerp(pos(b),t),h:[p;2],types:[2,2]},
        };
        result.push(c);
    }
    if matches!(kind,1|3){
        for i in 0..n {
            let p=result[i].p;
            let [before,after]=neighbors(&result,i,cyclic);
            result[i].h=[p.lerp(before,1./3.),p.lerp(after,1./3.)];
        }
    }
    result
}

fn neighbors(control:&[Control],i:usize,cyclic:bool)->[Vec3;2]{
    let n=control.len();let p=control[i].p;
    if n<2{return [p;2];}
    let before=if cyclic || i>0{control[(i+n-1)%n].p}else{p*2.-control[1].p};
    let after=if cyclic || i+1<n{control[(i+1)%n].p}else{p*2.-control[n-2].p};
    [before,after]
}

pub(super) fn handle_type(a:i32,b:i32)->i32{
    if a==2 || b==2 {if a==b{2}else{0}}else if a==0 || b==0{0}else if a==3 || b==3{3}else{1}
}

pub(super) fn update_handles(control:&mut [Control],cyclic:bool){
    for i in 0..control.len(){
        let p=control[i];
        if p.types.iter().any(|&t|matches!(t,1|2)){
            control[i].h=update_bezier_handles(p.p,Some(neighbors(control,i,cyclic)),
                p.types.map(|k|if k==3{0}else{k}),p.h,false);
        }
    }
}

pub(super) fn custom_knots(v:Value<'_>,offsets:&[usize])->Result<Vec<Option<Vec<f32>>>> {
    let types=attribute(v,"curve_type");let mode=attribute(v,"knots_mode");let order=attribute(v,"nurbs_order");
    let mut data=v.data("geometry.custom_knots").unwrap_or_default();
    let endian=v.header().endian;
    offsets.windows(2).enumerate().map(|(i,r)|{
        if int(types,i,0)!=3 || int(mode,i,0)!=4{return Ok(None);}
        let n=r[1]-r[0]+int(order,i,4).max(0) as usize;
        let (window,tail)=data.split_at_checked(n*4).ok_or_else(||ShimError::range("truncated custom NURBS knot vector"))?;
        data=tail;
        let knots=window.as_chunks::<4>().0.iter().map(|&v|endian.f32(v)).collect::<Vec<_>>();
        if knots.iter().any(|k|!k.is_finite()) || knots.windows(2).any(|w|w[0]>w[1]){return Err(ShimError::value("invalid custom NURBS knots"));}
        Ok(Some(knots))
    }).collect()
}

pub(super) fn pad_knots(mut knots:Vec<f32>,count:usize,order:usize,reverse:bool)->Vec<f32>{
    if reverse && let Some(&end)=knots.last(){knots.reverse();for k in &mut knots{*k=end-*k;}}
    let n=count+order;
    if n==knots.len(){return knots;}
    let last=knots.len()-1;
    let source=last.saturating_sub(order.saturating_mul(2)).max(1);
    let target=n.saturating_sub(1).saturating_sub(order.saturating_mul(2)).max(1);
    (0..n).map(|i|{
        let u=if i<order{i as f32}else if i>=n.saturating_sub(order){(last+1-(n-i)) as f32}
            else{order as f32+(i-order) as f32*source as f32/target as f32};
        let a=(u.floor() as usize).min(last);
        knots[a]+(knots[(a+1).min(last)]-knots[a])*u.fract()
    }).collect()
}
