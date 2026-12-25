use super::*;
use std::collections::HashMap;

pub(super) fn move_axis(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let ty=choice(k,"type","UDIM",&["UDIM","PIXEL","DYNAMIC"])?;
    let axis=usize::from(choice(k,"axis","X",&["X","Y"])?=="Y");
    let distance=k.get("distance").map_or(Ok(1),|v|v.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(||ShimError::value(format!("'distance={v}' expects an integer"))))?;
    if ty!="UDIM" {return Err(ShimError::unsupported(format!("'type={ty}' needs the UV editor image size or grid spacing")));}
    if distance==0 {return OK;}
    let s=Settings::read(e)?;
    for mut m in load(e,t,s)? {
        let loops:Vec<_>=m.selected_loops(s).collect();
        if loops.is_empty() {continue;}
        for l in loops {m.coords[l][axis]+=f64::from(distance);}
        m.save_uv(e)?;
    }
    OK
}

type Cell = [i64;2];
fn cell(p: DVec2, threshold: f64) -> Cell {
    (p/threshold).floor().to_array().map(|v|v as i64)
}
fn neighbors([x,y]:Cell)->impl Iterator<Item=Cell> {
    (-1i64..=1).flat_map(move|i| (-1i64..=1).map(move|j|[x.saturating_add(i),y.saturating_add(j)]))
}
fn root(parent:&mut [usize],mut i:usize)->usize {
    while parent[i]!=i {parent[i]=parent[parent[i]];i=parent[i];}
    i
}

pub(super) fn merge(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let threshold=f64::from(super::super::number(k,"threshold",0.02,0.,1.)?);
    if threshold==0. {return OK;}
    let limit=threshold*threshold;
    let to_unselected=flag(k,"use_unselected")?;
    let shared=flag(k,"use_shared_vertex")?;
    let s=Settings::read(e)?;
    let mut meshes=load(e,t,s)?;
    if !to_unselected && shared {
        for m in &mut meshes {
            if merge_shared(m,s,limit) { m.save_uv(e)?; }
        }
        return OK;
    }
    let mut chosen=Vec::new();
    let mut targets=HashMap::<Cell,Vec<(usize,DVec2)>>::new();
    for (o,m) in meshes.iter().enumerate() {
        for f in 0..m.visible.len() {
            if !m.visible[f] {continue;}
            for l in m.range(f) {
                let p=m.coords[l];
                if m.selected(f,l,s) {
                    let i=chosen.len();
                    chosen.push((o,l,p));
                    if !to_unselected {targets.entry(cell(p,threshold)).or_default().push((i,p));}
                } else if to_unselected {
                    targets.entry(cell(p,threshold)).or_default().push((0,p));
                }
            }
        }
    }
    let mut new=vec![None;chosen.len()];
    if to_unselected {
        for (i,&(_,_,p)) in chosen.iter().enumerate() {
            let mut best=limit;
            let mut tie=false;
            for (_,q) in neighbors(cell(p,threshold)).filter_map(|id|targets.get(&id)).flatten() {
                let dist=p.distance_squared(*q);
                if dist<best {best=dist;new[i]=Some(*q);tie=false;}
                else if dist==best && new[i].is_some_and(|a|a!=*q) {tie=true;}
            }
            if tie {return Err(ShimError::unsupported(format!("'threshold={threshold}' finds equally near distinct unselected UVs")));}
        }
    } else {
        let mut parent:Vec<_>=(0..chosen.len()).collect();
        for (i,&(_,_,p)) in chosen.iter().enumerate() {
            for &(j,q) in neighbors(cell(p,threshold)).filter_map(|id|targets.get(&id)).flatten() {
                if j<i && p.distance_squared(q)<=limit {
                    let a=root(&mut parent,i);
                    let b=root(&mut parent,j);
                    if a!=b {parent[a.max(b)]=a.min(b);}
                }
            }
        }
        let mut groups=HashMap::<usize,Vec<usize>>::new();
        for i in 0..parent.len() {groups.entry(root(&mut parent,i)).or_default().push(i);}
        for group in groups.values().filter(|g|g.len()>1) {
            let mut hi=DVec2::splat(f64::NEG_INFINITY);
            let mut lo=DVec2::splat(f64::INFINITY);
            let mut sum=DVec2::ZERO;
            for &i in group {let p=chosen[i].2;hi=hi.max(p);lo=lo.min(p);sum+=p;}
            if hi.distance_squared(lo)>limit && group.iter().enumerate().any(|(i,&a)|group[..i].iter().any(|&b|chosen[a].2.distance_squared(chosen[b].2)>limit)) {
                return Err(ShimError::unsupported(format!("'threshold={threshold}' yields overlapping distance clusters without a unique merge")));
            }
            let mean=sum/(group.len() as f64);
            for &i in group {new[i]=Some(mean);}
        }
    }
    let mut dirty=vec![false;meshes.len()];
    for ((o,l,p),q) in chosen.into_iter().zip(new) {
        if let Some(q)=q.filter(|&q|q!=p) {meshes[o].coords[l]=q;dirty[o]=true;}
    }
    for (m,on) in meshes.iter().zip(dirty) {if on {m.save_uv(e)?;}}
    OK
}

fn merge_shared(m:&mut Uv,s:Settings,limit:f64)->bool {
    let mut points=HashMap::<i32,Vec<usize>>::new();
    for l in m.selected_loops(s) {points.entry(m.mesh.corner_verts[l]).or_default().push(l);}
    let mut changed=false;
    for row in points.values_mut() {
        while row.len()>1 {
            let mean=row.iter().map(|&l|m.coords[l]).sum::<DVec2>()/row.len() as f64;
            let reference=row.iter().enumerate().min_by(|&(_,a),&(_,b)|mean.distance_squared(m.coords[*a]).total_cmp(&mean.distance_squared(m.coords[*b]))).unwrap().0;
            let reference=row.swap_remove(reference);
            let p=m.coords[reference];
            let mut sum=p;
            let mut members=vec![reference];
            let mut i=0;
            while i<row.len() {
                let l=row[i];
                let q=m.coords[l];
                if p.distance_squared(q)<limit {sum+=q;members.push(row.swap_remove(i));changed|=p!=q;}
                else {i+=1;}
            }
            let v=sum/members.len() as f64;
            for l in members {m.coords[l]=v;}
        }
    }
    changed
}

pub(super) fn copy_mirrored(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let axis=choice(k,"mesh_axis","POS_X",&["POS_X","POS_Y","POS_Z","NEG_X","NEG_Y","NEG_Z"])?;
    let back=axis.starts_with("NEG");
    let axis=match axis.as_bytes()[4] { b'X'=>0,b'Y'=>1,_=>2 };
    let uv_axis=usize::from(choice(k,"uv_axis","X",&["X","Y"])?=="Y");
    let digits=super::super::count(k,"precision",3,1,16)?;
    let scale=10f32.powi(digits as i32);
    let s=Settings::read(e)?;
    for mut m in load(e,t,s)? {
        let fully_selected=|m:&Uv,f|m.visible[f] && m.range(f).all(|l|m.selected(f,l,s));
        let quant=|p:[f32;3]|p.map(|n| (n*scale).round() as i64);
        let mut vertices=HashMap::new();
        for (i,&p) in m.mesh.positions.iter().enumerate() {
            if vertices.insert(quant(p),i as i32).is_some() {
                return Err(ShimError::unsupported(format!("'precision={digits}' has overlapping mirrored vertices")));
            }
        }
        let mirror:Vec<_>=m.mesh.positions.iter().map(|&p|{let mut q=quant(p);q[axis]=q[axis].saturating_neg();vertices.get(&q).copied()}).collect();
        let mut face_indices=HashMap::new();
        for f in 0..m.visible.len() {
            if !fully_selected(&m,f) {continue;}
            let mut verts=m.mesh.corner_verts[m.range(f)].to_vec();verts.sort_unstable();
            if face_indices.insert(verts,f).is_some() {
                return Err(ShimError::unsupported("duplicate faces prevent unique mirrored UV mapping"));
            }
        }
        let center=|m:&Uv,f| m.range(f).map(|l|m.mesh.positions[m.mesh.corner_verts[l] as usize][axis]).sum::<f32>();
        let mut changed=false;
        for f in 0..m.visible.len() {
            if !fully_selected(&m,f) {continue;}
            let sign=center(&m,f);
            if (sign>0. && back) || (sign<0. && !back) {continue;}
            let Some(mut mirrored)=m.range(f).map(|l|mirror[m.mesh.corner_verts[l] as usize]).collect::<Option<Vec<_>>>() else {continue;};
            mirrored.sort_unstable();
            let Some(&src)=face_indices.get(&mirrored) else {continue;};
            if src==f {continue;}
            if sign==0. && center(&m,src)==0. {return Err(ShimError::unsupported("two mirrored faces centered on the mirror plane"));}
            for l in m.range(f) {
                let v=mirror[m.mesh.corner_verts[l] as usize].unwrap();
                let mut p=m.coords[m.range(src).find(|&j|m.mesh.corner_verts[j]==v).unwrap()];
                p[uv_axis]=1.-p[uv_axis];
                changed|=p!=m.coords[l];m.coords[l]=p;
            }
        }
        if changed {m.save_uv(e)?;}
    }
    OK
}
