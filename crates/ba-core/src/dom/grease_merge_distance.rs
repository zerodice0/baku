use super::*;

impl NativeEngine {
    pub fn gp_merge_distance(&mut self,object:Handle,data:Handle,scene:Handle,distance:f32,unselected:bool) -> Result<()> {
        let distance_squared=distance*distance;
        let styles=self.gp_edit_styles(object)?;
        for (layer,drawing) in self.gp_edit_drawings(data,scene,"EDIT")? {
            let d=Drawing::new(self,layer,drawing)?;
            let n=d.count(POINT);
            let pos=d.attr("position");
            let cyclic=d.attr("cyclic");
            let mut parents:Vec<_>=(0..n).collect();
            let mut changed=false;
            let mut candidates=Vec::new();
            for (c,span) in d.curves() {
                if span.is_empty() || !d.editable(&styles,c) { continue; }
                let is_cyclic=int(cyclic,c,0)!=0;
                let spline=crate::dom::grease_pencil_splines::Spline::read(d.value,c,&d.offsets);
                let point=|i|Vec3::from_array(float(pos,span.start+i,[0.;3]));
                let mut evaluated=Vec::new();
                spline.sample_prefix(span.len(),is_cyclic,span.len(),point,|p,_|evaluated.push(p));
                let coordinate=|i|evaluated.get(i).copied().unwrap_or_else(||point(i));
                let mut length=0.;
                let mut previous=coordinate(0);
                candidates.clear();
                for (i,p) in span.clone().enumerate() {
                    let co=coordinate(i);
                    length+=previous.distance(co);
                    previous=co;
                    if unselected || gp_point_selection(d.selection,c,p) {
                        candidates.push((length,p));
                    }
                }
                changed|=!candidates.is_empty();
                if candidates.len()>1 && distance>0. {
                    merge_candidates(&candidates,distance,distance_squared,&mut parents);
                }
            }
            if !changed || parents.iter().enumerate().all(|(i,&p)|i==p) &&
                d.value.ptr("geometry.custom_knots")==0 && d.value.int("geometry.point_data.totlayer")==0 &&
                !gp::attributes(d.value,gp::GEOMETRY).any(|a|a.domain==POINT&&a.kind.0==12) { continue; }
            let mut offsets=vec![0];
            let mut dest=vec![0;n];
            let mut counts=Vec::new();
            for (_,span) in d.curves() {
                for p in span {
                    if parents[p]==p { dest[p]=counts.len(); counts.push(0usize); }
                }
                offsets.push(counts.len());
            }
            for (p,&parent) in parents.iter().enumerate() {
                dest[p]=dest[parent];
                counts[dest[p]]+=1;
            }
            let mut ends=Vec::with_capacity(counts.len()+1);
            ends.push(0);
            for &n in &counts { ends.push(ends.last().unwrap()+n); }
            let mut cursor=ends[..counts.len()].to_vec();
            let mut source=vec![0;n];
            for (p,&i) in dest.iter().enumerate() {
                source[cursor[i]]=p; cursor[i]+=1;
            }
            self.writable(drawing)?;
            self.edit(|e| {
                let v=e.value(drawing.key)?;
                for a in gp::attributes(v,gp::GEOMETRY).filter(|a|a.domain==POINT&&!a.single()) {
                    let width=a.kind.size().ok_or_else(||ShimError::unsupported("merging unknown point attribute type"))?;
                    let mut bytes=Vec::with_capacity(counts.len()*width);
                    if a.kind.0==12 {
                        bytes.resize(counts.len()*width,0);
                    }else{
                        for w in ends.windows(2) {mix(a,&source[w[0]..w[1]],&mut bytes)?;}
                    }
                    attrs::store(e,drawing.key,gp::GEOMETRY,a.name,a.kind,POINT,counts.len(),&bytes)?;
                }
                discard_custom_knots(e,drawing.key,offsets.len()-1)?;
                discard_deform(e,drawing.key)?;
                write_offsets(e,drawing.key,&offsets)
            })?;
        }
        Ok(())
    }
}

// Blender visits the array of one-dimensional k-d nodes in storage order. Already
// strictly increasing arc lengths need no partitioning; equal keys retain Blender's
// quickselect swaps because their representative order affects mixed attributes.
fn merge_candidates(points:&[(f32,usize)],distance:f32,distance_squared:f32,parents:&mut[usize]) {
    let mut order=Vec::new();
    if points.windows(2).any(|w|w[0].0==w[1].0) {
        order.extend(0..points.len());
        balance(&mut order,points);
    }
    let mut available:Vec<_>=(0..=points.len()).collect();
    for k in 0..points.len() {
        let i=order.get(k).copied().unwrap_or(k);
        let (co,p)=points[i];
        if next_unclaimed(&mut available,i)!=i { continue; }
        let a=points.partition_point(|x|x.0<=co-distance);
        let b=points.partition_point(|x|x.0<co+distance);
        let mut q=next_unclaimed(&mut available,a);
        let mut keep=false;
        while q<b {
            let shift=points[q].0-co;
            if q==i || shift*shift>distance_squared {
                q=next_unclaimed(&mut available,q+1);
                continue;
            }
            parents[points[q].1]=p;
            let next=next_unclaimed(&mut available,q+1);
            available[q]=next;
            q=next;
            keep=true;
        }
        if keep { available[i]=next_unclaimed(&mut available,i+1); }
    }
}

fn next_unclaimed(available:&mut[usize],mut i:usize)->usize {
    while available[i]!=i {
        available[i]=available[available[i]];
        i=available[i];
    }
    i
}

fn balance(order:&mut[usize],points:&[(f32,usize)]) {
    if order.len()<2 || order.windows(2).all(|w|points[w[0]].0<points[w[1]].0) {return;}
    let median=select_median(order,|&i|points[i].0);
    let (low,high)=order.split_at_mut(median);
    balance(low,points);
    balance(&mut high[1..],points);
}

pub(super) fn select_median<T>(order:&mut[T],coordinate:impl Fn(&T)->f32)->usize {
    let median=order.len()/2;
    let (mut left,mut right)=(0,order.len()-1);
    while right>left {
        let pivot=coordinate(&order[right]);
        let (mut a,mut b)=(left,right-1);
        loop {
            while coordinate(&order[a])<pivot {a+=1;}
            while b>left&&coordinate(&order[b])>pivot {b-=1;}
            if a>=b {break;}
            order.swap(a,b);
            a+=1;
            b-=1;
        }
        order.swap(a,right);
        if a>=median {right=a-1;}
        if a<=median {left=a+1;}
    }
    median
}

fn expmap([w,x,y,z]:[f32;4])->Vec3 {
    let axis=Vec3::new(x,y,z);
    let half=axis.length();
    if half<0.0005 {Vec3::ZERO} else {(axis/half)*(2.*half.atan2(w))}
}

fn expmap_quaternion(v:Vec3)->glam::Quat {
    let angle=v.length();
    if angle==0. { return glam::Quat::IDENTITY; }
    let pi=std::f32::consts::PI;
    let angle_wrapped=(angle+pi).rem_euclid(2.*pi)-pi;
    glam::Quat::from_axis_angle(v/angle,angle_wrapped)
}

fn decompose(m:Mat4)->(Vec3,Vec3,Vec3) {
    let [mut a,mut b,mut c]=[m.x_axis.truncate(),m.y_axis.truncate(),m.z_axis.truncate()];
    let mut scale=Vec3::new(a.length(),b.length(),c.length());
    a=a.normalize_or_zero(); b=b.normalize_or_zero(); c=c.normalize_or_zero();
    if a.cross(b).dot(c)<0. { a=-a;b=-b;c=-c;scale=-scale; }
    let cy=a.x.hypot(a.y);
    let angles=if cy>16.*f32::EPSILON {
        let u=Vec3::new(b.z.atan2(c.z),(-a.z).atan2(cy),a.y.atan2(a.x));
        let v=Vec3::new((-b.z).atan2(-c.z),(-a.z).atan2(-cy),(-a.y).atan2(-a.x));
        if v.abs().element_sum()<u.abs().element_sum() {v}else{u}
    } else {Vec3::new((-c.y).atan2(b.y),(-a.z).atan2(cy),0.)};
    let q=glam::Quat::from_euler(glam::EulerRot::XYZEx,angles.x,angles.y,angles.z);
    (m.w_axis.truncate(),expmap([q.w,q.x,q.y,q.z]),scale)
}

fn mix(a:gp::Attribute<'_>,group:&[usize],out:&mut Vec<u8>)->Result<()> {
    let elem=|p|a.element(p).ok_or_else(||ShimError::value("truncated point attribute"));
    if group.len()==1 { out.extend_from_slice(elem(group[0])?); return Ok(()); }
    let endian=a.record.header().endian;
    let n=a.kind.components();
    let f=1./group.len() as f32;
    match a.kind.0 {
        0=>out.push(u8::from(group.iter().any(|&p|a.int(p).unwrap_or(0)!=0))),
        1=>out.push(group.iter().map(|&p|a.int(p).unwrap_or(0) as f32*f).sum::<f32>().round() as i8 as u8),
        2|3|4=>{
            let mut value=[0f64;2];
            for &p in group {
                let b=elem(p)?;
                for (i,v) in value.iter_mut().enumerate().take(n) {
                    let x=if a.kind.0==2 { endian.u16(b[i*2..i*2+2].try_into().unwrap()) as i16 as i32 }
                        else { endian.u32(b[i*4..i*4+4].try_into().unwrap()) as i32 };
                    *v+=x as f64*f64::from(f);
                }
            }
            for v in value.into_iter().take(n) {
                if a.kind.0==2 { out.extend_from_slice(&(v.round() as i16).to_le_bytes()); }
                else { out.extend_from_slice(&(v.round() as i32).to_le_bytes()); }
            }
        }
        5..=7|10|13=>{
            let mut value=[0f32;4];
            for &p in group {
                for (v,b) in value.iter_mut().zip(elem(p)?.as_chunks::<4>().0) { *v+=f32::from_bits(endian.u32(*b))*f; }
            }
            for v in value.into_iter().take(n) { out.extend_from_slice(&v.to_le_bytes()); }
        }
        8=>{
            let (mut loc,mut angle,mut scale)=(Vec3::ZERO,Vec3::ZERO,Vec3::ZERO);
            for &p in group {
                let raw=elem(p)?.as_chunks::<4>().0;
                let m=Mat4::from_cols_array(&std::array::from_fn(|i|endian.f32(raw[i])));
                let (l,a,s)=decompose(m);
                loc+=l; angle+=a; scale+=s;
            }
            let mat=Mat4::from_scale_rotation_translation(scale*f,expmap_quaternion(angle*f),loc*f);
            out.extend_from_slice(&floats::<16,64>(mat.to_cols_array()));
        }
        11=>{
            let mut angle=Vec3::ZERO;
            for &p in group {
                let raw=elem(p)?.as_chunks::<4>().0;
                angle+=expmap(std::array::from_fn(|i|endian.f32(raw[i])))*f;
            }
            let q=expmap_quaternion(angle);
            out.extend_from_slice(&floats::<4,16>([q.w,q.x,q.y,q.z]));
        }
        9=>{
            let mut value=[0f32;4];
            for &p in group { for (v,&b) in value.iter_mut().zip(elem(p)?) { *v+=f32::from(b)*f; } }
            out.extend(value.map(|x|x as u8));
        }
        _=>return Err(ShimError::unsupported(format!("merging {} point attribute",a.kind.name()))),
    }
    Ok(())
}
