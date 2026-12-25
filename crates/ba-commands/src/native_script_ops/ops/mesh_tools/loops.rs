use super::*;
use glam::{DMat3, DVec2};

pub(super) fn circularize(m: &mut Mesh, s: &EditSelection, k: &Kw) -> Rna<bool> {
    let method=choice(k,"fit_method","LEAST_SQUARE",&["LEAST_SQUARE","CONTRACT"])?;
    unsupported(k,"fit_method",json!("LEAST_SQUARE"))?;
    let factor=f64::from(number(k,"factor",1.,0.,1.)?);
    let angle=f64::from(number(k,"angle",0.,-std::f64::consts::TAU,std::f64::consts::TAU)?);
    let flatten=f64::from(number(k,"flatten",1.,0.,1.)?);
    let radius=if flag(k,"use_custom_radius",false)? {
        Some(f64::from(number(k,"custom_radius",1.,0.,f32::MAX.into())?))
    }else{None};
    let regular=flag(k,"regular",true)?;
    let locked=k.get("lock").map_or(Ok([false;3]), |raw| -> Rna<[bool;3]> {
        let invalid=||ShimError::value(format!("'lock={raw}' expects three booleans"));
        let a=raw.as_array().filter(|a|a.len()==3).ok_or_else(invalid)?;
        Ok([a[0].as_bool().ok_or_else(invalid)?,a[1].as_bool().ok_or_else(invalid)?,a[2].as_bool().ok_or_else(invalid)?])
    })?;
    let mut neighbors=vec![Vec::new();m.positions.len()];
    for i in s.domain_ids(1) {
        let [a,b]=m.edges[i];
        neighbors[a].push(b);
        neighbors[b].push(a);
    }
    let mut done=vec![false;m.positions.len()];
    let mut changed=false;
    for start in 0..neighbors.len() {
        if done[start]||neighbors[start].is_empty(){continue;}
        let mut chain=Vec::new();
        let mut prev=usize::MAX;
        let mut p=start;
        loop {
            let [a,b]=neighbors[p].as_slice() else {
                return Err(ShimError::unsupported(format!("'fit_method={method}' requires closed, unbranched selected edge loops")));
            };
            done[p]=true;
            chain.push(p);
            let next=if *a==prev{*b}else{*a};
            if next==start{break;}
            if done[next]{return Err(ShimError::value("selected edge loop repeats a vertex"));}
            (prev,p)=(p,next);
        }
        let count=chain.len() as f64;
        let at=|i:usize|m.positions[i].as_dvec3();
        let center=chain.iter().map(|&i|at(i)).sum::<DVec3>()/count;
        let normal=chain.iter().zip(chain.iter().cycle().skip(1)).map(|(&i,&j)| {
            (at(i)-center).cross(at(j)-center)
        }).sum::<DVec3>().normalize_or_zero();
        if normal==DVec3::ZERO{continue;}
        let mut u=at(start)-center;
        u=(u-normal*normal.dot(u)).normalize_or_zero();
        if u==DVec3::ZERO{continue;}
        let v=normal.cross(u);
        let projected:Vec<_>=chain.iter().map(|&i| {
            let a=at(i)-center;
            (DVec2::new(a.dot(u),a.dot(v)),a.dot(normal))
        }).collect();
        if projected.iter().any(|(_,h)|h.abs()>1e-5) {
            return Err(ShimError::unsupported(format!("'fit_method={method}' on a nonplanar edge loop")));
        }
        // Solve x²+y² = 2 c·p + d in the loop plane.
        let (ata,atb)=projected.iter().fold((DMat3::ZERO,DVec3::ZERO),|(m,b),(p,_)| {
            let a=DVec3::new(p.x*2.,p.y*2.,1.);
            (m+DMat3::from_cols(a*a.x,a*a.y,a),b+a*p.length_squared())
        });
        if ata.determinant().abs()<1e-14{continue;}
        let fit=ata.inverse()*atb;
        let offset=fit.truncate();
        let radius=radius.unwrap_or_else(||(fit.z+offset.length_squared()).max(0.).sqrt());
        let step=std::f64::consts::TAU/count;
        let phase=if regular {
            let direction=projected.iter().enumerate().map(|(i,(p,_))|{
                let p=*p-offset;
                let a=p.y.atan2(p.x)-step*i as f64;
                DVec2::from_angle(a)
            }).sum::<DVec2>();
            direction.y.atan2(direction.x)
        }else{0.};
        for (j, (&i,(p,h))) in chain.iter().zip(projected).enumerate() {
            let p=p-offset;
            let theta=if regular{phase+step*j as f64}else{p.y.atan2(p.x)};
            let p=offset+DVec2::from_angle(theta-angle)*radius;
            let v_new=center+u*p.x+v*p.y+normal*(h*(1.-flatten));
            let old=m.positions[i].as_dvec3();
            let mut next=old.lerp(v_new,factor);
            for j in 0..3{if locked[j]{next[j]=old[j];}}
            m.positions[i]=next.as_vec3();
        }
        changed=true;
    }
    Ok(changed)
}

pub(super) fn smooth(m:&mut Mesh,s:&EditSelection,k:&Kw)->Rna<bool>{
    let factor=number(k,"factor",0.,-10.,10.)?;
    let repeat=count(k,"repeat",1,1,1000)?;
    let enabled=[flag(k,"xaxis",true)?,flag(k,"yaxis",true)?,flag(k,"zaxis",true)?];
    let mut neighbors=vec![Vec::new();m.positions.len()];
    for &[a,b] in &m.edges{neighbors[a].push(b);neighbors[b].push(a);}
    let selected:Vec<_>=s.domain_ids(0).filter(|&i|!neighbors[i].is_empty()).collect();
    let mut out=Vec::with_capacity(selected.len());
    for _ in 0..repeat{
        out.clear();
        for &i in &selected{
            let mut p=neighbors[i].iter().map(|&n|m.positions[n]).sum::<Vec3>()/neighbors[i].len() as f32;
            let original=m.positions[i];
            p=original.lerp(p,factor);
            for axis in 0..3 {if !enabled[axis]{p[axis]=original[axis];}}
            out.push(p);
        }
        for (&i,&p) in selected.iter().zip(&out){m.positions[i]=p;}
    }
    Ok(true)
}
