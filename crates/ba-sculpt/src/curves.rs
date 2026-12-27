use glam::{Vec2,Vec3};

pub fn segment_factor(p:Vec3,a:Vec3,b:Vec3)->f32 {
    let v=b-a;
    let n=v.length_squared();
    if n!=0. { ((p-a).dot(v)/n).clamp(0.,1.) } else { 0. }
}

pub fn segment_distance(p:Vec3,a:Vec3,b:Vec3)->f32 {p.distance(a.lerp(b,segment_factor(p,a,b)))}

pub fn segment_pair(a:Vec3,b:Vec3,c:Vec3,d:Vec3)->(f32,f32) {
    let u=b-a;
    let v=d-c;
    let w=a-c;
    let (uu,uv,vv,uw,vw)=(u.dot(u),u.dot(v),v.dot(v),u.dot(w),v.dot(w));
    if uu==0. {return (0.,segment_factor(a,c,d));}
    if vv==0. {return (segment_factor(c,a,b),0.);}
    let denom=uu*vv-uv*uv;
    let s=if denom>0. {((uv*vw-vv*uw)/denom).clamp(0.,1.)}else{0.};
    let t=((uv*s+vw)/vv).clamp(0.,1.);
    (((uv*t-uw)/uu).clamp(0.,1.),t)
}

pub fn accumulate_lengths(points:&[Vec3], out:&mut Vec<f32>) {
    out.clear();
    if points.is_empty() {return;}
    out.push(0.);
    let mut length=0.;
    for pair in points.windows(2) {
        length+=pair[0].distance(pair[1]);
        out.push(length);
    }
}

pub fn constrain_segments(points:&mut [Vec3], original:&[f32]) {
    for i in 1..points.len() {
        let d=points[i]-points[i-1];
        points[i]=points[i-1]+d.normalize_or_zero()*original[i-1];
    }
}

pub fn resample(points:&[Vec3],lengths:&[f32],target:f32)->Vec3 {
    let n=lengths.partition_point(|&len|len<=target).max(1).min(points.len());
    if n==points.len() {return points[n-1];}
    let delta=lengths[n]-lengths[n-1];
    let t=if delta==0. {0.} else {((target-lengths[n-1])/delta).clamp(0.,1.)};
    points[n-1].lerp(points[n],t)
}

#[derive(Default)]
pub struct CurveResample { lengths:Vec<f32>, old:Vec<Vec3> }
impl CurveResample {
    pub fn move_tip(&mut self, points:&mut [Vec3], tip:Vec3) {
        let n=points.len();
        if n==0 {return;}
        if n>2 {
            accumulate_lengths(points,&mut self.lengths);
            let original=self.lengths[n-1];
            let next=self.lengths[n-2]+points[n-2].distance(tip);
            self.old.clear();
            self.old.extend_from_slice(points);
            let scale=if original>0. {next/original}else{0.};
            for (p,&length) in points[..n-1].iter_mut().zip(&self.lengths) {
                *p=resample(&self.old,&self.lengths,length*scale);
            }
        }
        points[n-1]=tip;
    }

    pub fn change_length(&mut self, points:&mut [Vec3], amount:f32, minimum:f32, uniform:bool) {
        let n=points.len();
        if amount==0. || n<=1 {return;}
        if !uniform && amount>0. {
            let direction=(points[n-1]-points[if n>2 {n/2}else{0}]).normalize_or_zero();
            self.move_tip(points,points[n-1]+direction*amount);
            return;
        }
        accumulate_lengths(points,&mut self.lengths);
        let length=self.lengths[n-1];
        if length==0. {return;}
        let scale=(length+amount).max(minimum)/length;
        if uniform {
            let root=points[0];
            for p in &mut points[1..] {*p=root+(*p-root)*scale;}
        } else {
            self.old.clear();
            self.old.extend_from_slice(points);
            for (p,&length) in points.iter_mut().zip(&self.lengths) {
                *p=resample(&self.old,&self.lengths,length*scale.min(1.));
            }
        }
    }
}

pub fn puff(points:&mut [Vec3], n:Vec3, weights:&[f32], scratch:&mut Vec<f32>) {
    accumulate_lengths(points,scratch);
    let root=points[0];
    for ((p,&length),&weight) in points.iter_mut().zip(&*scratch).zip(weights).skip(1) {
        let old=p.distance(root);
        let moved=p.lerp(root+n*length,weight);
        let delta=moved-root;
        *p=if delta.length_squared()<old*old { root+delta.normalize_or_zero()*old } else { moved };
    }
}

pub fn brush_entry(a:Vec3,b:Vec3,center:Vec3,radius:f32)->f32 {
    let d=b-a;
    let p=a-center;
    let dd=d.length_squared();
    if dd==0. {return 0.;}
    let pd=p.dot(d);
    ((-pd-(pd*pd-dd*(p.length_squared()-radius*radius)).max(0.).sqrt())/dd).clamp(0.,1.)
}

pub fn curve_cut_chance(mouse:Vec2,distance_squared:f32)->f32 {
    fn finish(mut a:u32,mut b:u32,mut c:u32)->u32 {
        c=(c^b).wrapping_sub(b.rotate_left(14));
        a=(a^c).wrapping_sub(c.rotate_left(11));
        b=(b^a).wrapping_sub(a.rotate_left(25));
        c=(c^b).wrapping_sub(b.rotate_left(16));
        a=(a^c).wrapping_sub(c.rotate_left(4));
        b=(b^a).wrapping_sub(a.rotate_left(14));
        (c^b).wrapping_sub(b.rotate_left(24))
    }
    let hash1=|x:u32| {
        let base=0xdead_beef_u32+17;
        finish(base.wrapping_add(x),base,base)
    };
    let bits=|x:f32|if x==0.{0}else{x.to_bits()};
    let position=bits(mouse.x)^bits(mouse.y).wrapping_mul(19349669);
    let base=0xdead_beef_u32+21;
    let point=finish(base.wrapping_add(hash1(distance_squared.to_bits())),base.wrapping_add(position),base);
    hash1(point) as f32 / u32::MAX as f32
}

pub fn symmetric_signs(mask:i64)->impl Iterator<Item=Vec3> {
    (0..8).map(|i:i64|((i&1)<<2)|(i&2)|((i&4)>>2)).filter(move|&i|i & !mask==0).map(|i|Vec3::new(
        if i&1==0 {1.} else {-1.}, if i&2==0 {1.} else {-1.}, if i&4==0 {1.} else {-1.}))
}

pub fn spaced_polyline(points:impl IntoIterator<Item=Vec2>, spacing:f32, mut output:impl FnMut(Vec2)) {
    let mut previous=None;
    let mut to_next=spacing;
    for p in points {
        if let Some(last)=previous {
            let delta:Vec2=p-last;
            let length=delta.length();
            if length!=0. {
                while to_next<=length {
                    output(last+delta*(to_next/length));
                    to_next+=spacing;
                }
                to_next-=length;
            }
        } else {output(p);}
        previous=Some(p);
    }
}
