use super::*;
use std::collections::HashMap;

pub(super) fn move_axis(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    let ty=choice(k,"type","UDIM",&["UDIM","PIXEL","DYNAMIC"])?;
    let axis=usize::from(choice(k,"axis","X",&["X","Y"])?=="Y");
    let distance=k.get("distance").map_or(Ok(1),|v|v.as_i64().and_then(|n|i32::try_from(n).ok()).ok_or_else(||ShimError::value(format!("'distance={v}' expects an integer"))))?;
    let divisor=match ty {
        "PIXEL"=>super::super::uv_image::image_size(e,t)[axis],
        "DYNAMIC"=> {
            let space=super::super::uv_image::space(e,t).ok_or_else(||ShimError::missing("no UV editor"))?;
            let size=e.value(space)?.field("custom_grid_subdiv").and_then(|a|a.at(axis)).map_or(1,|v|v.int(""));
            size.max(1) as f32
        }
        _=>1.,
    };
    if distance==0 {return OK;}
    let delta=f64::from(distance as f32/divisor);
    let s=Settings::read(e)?;
    for mut m in load(e,t,s)? {
        let loops:Vec<_>=m.selected_loops(s).collect();
        if loops.is_empty() {continue;}
        for l in loops {m.coords[l][axis]+=delta;}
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
fn uv_kd_balance(ids:&mut [usize],points:&[(usize,usize,DVec2)],axis:usize) {
    if ids.len()<2 {return;}
    let median=ids.len()/2;
    let (mut left,mut right)=(0,ids.len()-1);
    let axis_value=|id:usize|points[id].2[axis] as f32;
    while left<right {
        let pivot=axis_value(ids[right]);
        let mut i=left;
        let mut j=right-1;
        loop {
            while axis_value(ids[i])<pivot {i+=1;}
            while axis_value(ids[j])>pivot&&j>left {j-=1;}
            if i>=j {break;}
            ids.swap(i,j);
            i+=1;
            j-=1;
        }
        ids.swap(i,right);
        if i>=median {right=i-1;}
        if i<=median {left=i+1;}
    }
    let (lo,hi)=ids.split_at_mut(median);
    uv_kd_balance(lo,points,1-axis);
    uv_kd_balance(&mut hi[1..],points,1-axis);
}

fn uv_kd_mark(ids:&[usize],points:&[(usize,usize,DVec2)],root:usize,range:f32,axis:usize,owners:&mut [usize]) -> bool {
    if ids.is_empty() {return false;}
    let median=ids.len()/2;
    let i=ids[median];
    let axis=if ids.len()==1 {0}else{axis};
    let p=points[root].2.as_vec2();
    let q=points[i].2.as_vec2();
    let mut found=false;
    if p[axis]+range<=q[axis] {
        return uv_kd_mark(&ids[..median],points,root,range,1-axis,owners);
    }
    if p[axis]-range>=q[axis] {
        return uv_kd_mark(&ids[median+1..],points,root,range,1-axis,owners);
    }
    if i!=root&&owners[i]==usize::MAX&&p.distance_squared(q)<=range*range {
        owners[i]=root;
        found=true;
    }
    found|=uv_kd_mark(&ids[..median],points,root,range,1-axis,owners);
    found|=uv_kd_mark(&ids[median+1..],points,root,range,1-axis,owners);
    found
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
                    chosen.push((o,l,p));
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
            for (_,q) in neighbors(cell(p,threshold)).filter_map(|id|targets.get(&id)).flatten() {
                let dist=p.distance_squared(*q);
                if dist<best {best=dist;new[i]=Some(*q);}
            }
        }
    } else {
        let mut ids:Vec<_>=(0..chosen.len()).collect();
        let mut owners=vec![usize::MAX;ids.len()];
        uv_kd_balance(&mut ids,&chosen,0);
        for &i in &ids {
            if owners[i]==usize::MAX&&uv_kd_mark(&ids,&chosen,i,threshold as f32,0,&mut owners) {
                owners[i]=i;
            }
        }
        let mut sums=vec![(glam::Vec2::ZERO,0u32);ids.len()];
        for (i,&root) in owners.iter().enumerate() {
            if root!=usize::MAX {
                let entry=&mut sums[root];
                entry.0+=chosen[i].2.as_vec2();
                entry.1+=1;
            }
        }
        for (i,root) in owners.into_iter().enumerate() {
            if root!=usize::MAX {
                let (sum,n)=sums[root];
                new[i]=Some((sum/n as f32).as_dvec2());
            }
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

pub(super) fn copy_mirrored(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let axis=choice(k,"mesh_axis","POS_X",&["POS_X","POS_Y","POS_Z","NEG_X","NEG_Y","NEG_Z"])?;
    let back=axis.starts_with("NEG");
    let axis=match axis.as_bytes()[4] { b'X'=>0,b'Y'=>1,_=>2 };
    let uv_axis=usize::from(choice(k,"uv_axis","X",&["X","Y"])?=="Y");
    let digits=super::super::count(k,"precision",3,1,16)?;
    let scale=10f32.powi(digits as i32);
    let s=Settings::read(e)?;
    let (mut duplicates,mut affected)=(0,0);
    for mut m in load(e,t,s)? {
        let fully_selected=|m:&Uv,f|m.visible[f] && m.range(f).all(|l|m.selected(f,l,s));
        let quant=|p:[f32;3]|p.map(|n| {
            let q=(n*scale).round();
            if q==0. {0} else {q.to_bits()}
        });
        let mut vertices=HashMap::new();
        let mut count=0;
        for (i,&p) in m.mesh.positions.iter().enumerate() {
            let q=quant(p);
            if vertices.insert(q,i as i32).is_some() {
                count+=if q[axis]==0 {2}else{1};
            }
        }
        duplicates+=count;
        affected+=usize::from(count!=0);
        let mut mirror=vec![None;m.mesh.positions.len()];
        for (&q,&i) in &vertices {
            let mut other=q;
            if other[axis]!=0 {other[axis]^=1<<31;}
            mirror[i as usize]=vertices.get(&other).copied();
        }
        let mut faces=Vec::new();
        let mut face_indices=HashMap::new();
        for f in 0..m.visible.len() {
            let mut verts=m.mesh.corner_verts[m.range(f)].to_vec();
            if verts.iter().any(|&v|mirror[v as usize].is_none()) {continue;}
            verts.sort_unstable();
            if let std::collections::hash_map::Entry::Vacant(slot)=face_indices.entry(verts) {
                slot.insert(f);
                faces.push(f);
            }
        }
        let mut changed=false;
        for f in faces {
            if !fully_selected(&m,f) {continue;}
            let sign=m.range(f).map(|l|m.mesh.positions[m.mesh.corner_verts[l] as usize][axis]).sum::<f32>();
            if (sign>0. && back) || (sign<0. && !back) {continue;}
            let mut mirrored=m.range(f).map(|l|mirror[m.mesh.corner_verts[l] as usize].unwrap()).collect::<Vec<_>>();
            mirrored.sort_unstable();
            let Some(&src)=face_indices.get(&mirrored) else {continue;};
            if src==f || !fully_selected(&m,src) {continue;}
            for l in m.range(f) {
                let v=mirror[m.mesh.corner_verts[l] as usize].unwrap();
                let mut p=m.coords[m.range(src).find(|&j|m.mesh.corner_verts[j]==v).unwrap()];
                p[uv_axis]=f64::from(-(p[uv_axis] as f32-0.5)+0.5);
                changed|=p!=m.coords[l];m.coords[l]=p;
            }
        }
        if changed {m.save_uv(e)?;}
    }
    if duplicates!=0 {reports.push(format!("{duplicates} duplicates found in {affected} mesh(es), mirror may be incomplete"));}
    OK
}
