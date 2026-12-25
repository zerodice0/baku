use super::*;
use glam::Vec3;
use std::collections::VecDeque;

pub(super) fn slide(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let arg=|key,default|k.get(key).map_or(Ok(default),|v|v.as_bool().ok_or_else(||ShimError::value(format!("'{key}={v}' expects a boolean"))));
    let clamp=arg("use_clamp",true)?;
    let raw=scalar(k,"value",0.)? as f32;
    let amount=if clamp {raw.clamp(-1.,1.)}else{raw};
    let even=flag(k,"use_even")?;
    let single=flag(k,"single_side")?;
    let flipped=flag(k,"flipped")?^single;
    let mut any=false;
    for work in prepare_edit(e,t)? {
        let mesh=e.bmesh_read(work.handle)?;
        let state=e.mesh_edit_selection(work.handle)?;
        let mut links=vec![Vec::<(usize,usize)>::new();mesh.positions.len()];
        let incidence=mesh.edit_edge_uses();
        let edge=|a:usize,b:usize|[a.min(b),a.max(b)];
        for i in state.domain_ids(1){
            let [a,b]=mesh.edges[i];
            if incidence.get(&edge(a,b)).is_none_or(|uses|uses.len()>2) {continue;}
            links[a].push((b,i));links[b].push((a,i));
        }
        let selected=state.domain_ids(0).collect::<Vec<_>>();
        if selected.is_empty()||selected.iter().any(|&v|!(1..=2).contains(&links[v].len())){continue;}
        if amount==0. && !even {any=true;continue;}
        for opt in ["mirror","snap"] {unsupported(k,opt,json!(false))?;}
        if arg("correct_uv",true)?&&!e.mesh_read(work.handle)?.uv_maps.is_empty(){
            return Err(ShimError::unsupported("'correct_uv=true' requires UV reprojection for this mesh"));
        }
        if let Some(key)=e.ptr(work.handle,"key")? && (e.value(work.object)?.int("shapenr")>1 || e.value(key)?.int("type")!=1) {
            return Err(ShimError::unsupported("'value' cannot slide a non-basis or absolute shape key"));
        }
        let mut seen=vec![false;mesh.positions.len()];
        let mut directions=vec![[None;2];mesh.positions.len()];
        let mut global=None::<(f32,Vec3)>;
        let mut groups=Vec::new();
        for &seed in &selected {
            if seen[seed] {continue;}
            let mut start=seed;
            if let Some(&(mut next,_))=links[seed].get(1) {
                while next!=seed {
                    let last=next;
                    next=links[last].iter().find(|&&(n,_)|n!=start).map_or(seed,|(n,_)|*n);
                    start=last;
                }
                if links[start].len()>1 {start=seed;}
            }
            let mut todo=VecDeque::from([start]);
            let mut group=Vec::new();
            let mut relative=None::<(f32,Vec3)>;
            seen[start]=true;
            while let Some(a)=todo.pop_front() {
                group.push(a);
                for &(b,_) in &links[a] {
                    if seen[b] {continue;}
                    seen[b]=true;todo.push_back(b);
                    for &(f,l) in &incidence[&edge(a,b)] {
                        let face=&mesh.faces[f].corners;
                        if face.len()!=4 || state.hidden[2][f]!=0 {
                            return Err(ShimError::unsupported(format!("'value={raw}' requires visible quads along the selected edge loop")));
                        }
                        let v=|i:usize|face[(l+i)%4].vertex;
                        let [c,d]=if v(0)==a {[v(3),v(2)]}else{[v(2),v(3)]};
                        let side=directions[a].iter().position(|v|*v==Some(c)).or_else(||directions[a].iter().position(Option::is_none));
                        let Some(side)=side else {return Err(ShimError::unsupported(format!("'value={raw}' for a forked slide rail")));};
                        if links[a].iter().any(|&(v,_)|v==c) || links[b].iter().any(|&(v,_)|v==d){
                            return Err(ShimError::unsupported(format!("'value={raw}' requires slide rails outside the selected edges")));
                        }
                        directions[a][side]=Some(c);directions[b][side]=Some(d);
                    }
                }
            }
            if group.len()>2 && group.iter().all(|&v|links[v].len()==2) {
                return Err(ShimError::unsupported(format!("'value={raw}' on closed loops requires cyclic slide rail matching")));
            }
            for &v in &group {
                let [a,b]=directions[v].map(|i|mesh.positions[i.unwrap_or(v)]+Vec3::ONE);
                let d=b-a;
                let s=d.x*d.x+d.y*d.y;
                if s<=0.1 {continue;}
                let near=(-a.dot(Vec3::new(d.x,d.y,0.))/s).clamp(0.,1.);
                let p=a+d*near;
                let distance=p.x*p.x+p.y*p.y;
                if relative.is_none_or(|(r,_)|distance<r){relative=Some((distance,d));}
                if global.is_none_or(|(r,_)|distance<r){global=Some((distance,d));}
            }
            groups.push((group,relative));
        }
        let mut rails=vec![None;mesh.positions.len()];
        for (group,orientation) in groups {
            let swap=!single && global.zip(orientation).is_some_and(|((_,a),(_,b))|a.x*b.x+a.y*b.y<0.);
            let single_side=if single {
                let mut sum=[0.;2];
                for &v in &group {for (i,p) in directions[v].iter().enumerate(){if let Some(p)=p{sum[i]+=mesh.positions[v].distance(mesh.positions[*p]);}}}
                usize::from(sum[1]>sum[0])
            }else{0};
            for v in group {
                let at=|slot:usize|mesh.positions[directions[v][slot].unwrap_or(v)]-mesh.positions[v];
                rails[v]=Some(if single {[at(single_side),Vec3::ZERO]}else {[at(usize::from(swap)),at(usize::from(!swap))]});
            }
        }
        let reference=rails.iter().flatten().next().map(|[a,b]|a.distance(*b)).unwrap_or(0.);
        if even&&rails.iter().flatten().any(|[a,b]|(a.distance(*b)-reference).abs()>1e-6){
            return Err(ShimError::unsupported("'use_even=true' requires a viewport reference vertex for unequal rails"));
        }
        let inverse=inverse(work.world)?;
        apply_vertices(e,work,|i,p,_|Ok(rails[i].map(|[mut a,mut b]| {
            let delta=if even {
                if flipped {std::mem::swap(&mut a,&mut b);}
                let d=b-a;
                if d.length_squared()>0. {
                    let mid=(-a.dot(d)/d.length_squared()).clamp(0.,1.);
                    let t=((if flipped {amount}else{-amount})+1.)*0.5;
                    if t<mid && mid>0. {a*(1.-t/mid)}else if mid<1. {b*((t-mid)/(1.-mid))}else{b}
                }else {Vec3::ZERO}
            } else if clamp {
                if amount<0. {b*(-amount)}else{a*amount}
            } else if a!=Vec3::ZERO {a*amount}else{b*(-amount)};
            inverse.transform_point3(p)+delta.as_dvec3()
        })))?;
        any=true;
    }
    if any {FINISHED}else{CANCELLED}
}
