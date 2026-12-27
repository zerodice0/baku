use super::SculptSurface;
use crate::mesh::Groups;
use glam::{Quat,Vec3};
use std::collections::BTreeSet;

#[derive(Clone,Copy)]
pub struct PoseBrush {
    pub mode:i64,pub origin:i64,pub segments:usize,pub smooth:usize,pub offset:f32,
    pub anchored:bool,pub lock_rotation:bool,pub disconnected_distance:f32,
}

fn pose_direction(v:Vec3)->Vec3 {
    let squared=v.length_squared();
    if !(squared>1e-35) {return Vec3::ZERO;}
    let length=squared.sqrt();
    Vec3::new(v.x/length,v.y/length,v.z/length)
}

fn rotation_between(from:Vec3,to:Vec3)->Quat {
    use std::f32::consts::PI;
    let rotation_axis=from.cross(to);
    let sin=rotation_axis.length();
    let cos=from.dot(to);
    if sin>f32::EPSILON {
        let angle=if cos>=0. {2.*(0.5*from.distance(to)).min(1.).asin()}
            else{PI-2.*(0.5*from.distance(-to)).min(1.).asin()};
        Quat::from_axis_angle(rotation_axis*sin.recip(),angle)
    }else if cos<=0. && from!=Vec3::ZERO {
        let a=from.abs();
        let Vec3{x,y,z}=from;
        let perpendicular=if a.x>a.y && a.x>a.z {Vec3::new(-y-z,x,x)}
            else if a.y>a.z {Vec3::new(y,-x-z,y)}
            else{Vec3::new(z,z,-x-y)};
        Quat::from_axis_angle(perpendicular.normalize_or_zero(),PI)
    }else{
        Quat::IDENTITY
    }
}

struct Segment {original:Vec3,head:Vec3,origin:Vec3,weights:Vec<f32>}

pub(super) struct PoseStroke {segments:Vec<Segment>,vertices:Vec<usize>,location:Vec3}

fn queue_mean(s:&SculptSurface,list:&[usize],fallback:Vec3)->Vec3 {
    if list.is_empty(){fallback}else{list.iter().map(|&v|s.position(v,false)).sum::<Vec3>()/list.len() as f32}
}

fn flood(s:&SculptSurface,ns:&Groups,seed:usize,mut visit:impl FnMut(usize,usize)->bool) {
    let mut visited=vec![false;s.positions.len()];
    let mut queue=vec![seed];
    let mut i=0;
    while i<queue.len() {
        let v=queue[i];
        i+=1;
        for &w in ns.get(v) {
            if s.hidden[w]==0 && !std::mem::replace(&mut visited[w],true) && visit(v,w) {
                queue.push(w);
            }
        }
    }
}

fn grow(s:&SculptSurface,ns:&Groups,marked:&mut[bool],mut frontier:Vec<usize>,target:Vec3,limit:f32,closer:bool)->(Vec<usize>,Vec3) {
    let mut collected=Vec::new();
    let mut prev=f32::INFINITY;
    loop {
        let mut next=Vec::new();
        for v in frontier {
            for &w in ns.get(v){
                if s.hidden[w]==0 && !std::mem::replace(&mut marked[w],true){next.push(w);}
            }
        }
        if next.is_empty(){return (collected,target);}
        let center=queue_mean(s,&next,target);
        let dist=center.distance(target);
        if (closer && dist>=prev) || (!closer && dist>=limit) {
            for v in next{marked[v]=false;}
            return (collected,center);
        }
        prev=dist;
        collected.extend_from_slice(&next);
        frontier=next;
    }
}

pub(super) fn topology(s:&SculptSurface,max_distance:f32)->(Groups,Option<Groups>) {
    let neighbors=s.make_visible_neighbors();
    if max_distance<=0.{return (neighbors,None);}
    let n=s.positions.len();
    let mut parent:Vec<_>=(0..n).collect();
    fn root(parent:&mut[usize],mut v:usize)->usize {
        while parent[v]!=v {
            parent[v]=parent[parent[v]];
            v=parent[v];
        }
        v
    }
    for &[a,b] in &s.edges {
        let a=root(&mut parent,a as usize);
        let b=root(&mut parent,b as usize);
        if a!=b{parent[a.max(b)]=a.min(b);}
    }
    for i in 0..n {parent[i]=root(&mut parent,i);}
    if parent.first().is_none_or(|a|parent.iter().all(|b|a==b)){return (neighbors,None);}
    let mut fake=vec![usize::MAX;n];
    for v in 0..n {
        if fake[v]!=usize::MAX{continue;}
        let p=s.position(v,true);
        let mut best=max_distance*max_distance;
        let mut nearest=None;
        super::nearest_point(&s.index,0,p,&mut best,&mut |w,best|{
            if s.hidden[w]!=0 || parent[v]==parent[w] || fake[w]!=usize::MAX{ return; }
            let dist=p.distance_squared(s.position(w,true));
            if dist<*best || dist==*best && nearest.is_some_and(|i|w<i){
                *best=dist;
                nearest=Some(w);
            }
        });
        if let Some(w)=nearest{fake[v]=w;fake[w]=v;}
    }
    let connected=fake.iter().any(|&w|w!=usize::MAX).then(||neighbors.with_extra_neighbors(&fake));
    (neighbors,connected)
}

impl PoseStroke {
    pub(super) fn new(s:&SculptSurface,brush:PoseBrush,active:(usize,usize),start:Vec3,radius:f32,sets:&[i32],
        neighbors:&(Groups,Option<Groups>))->Option<Self> {
        let ns=neighbors.1.as_ref().unwrap_or(&neighbors.0);
        let count=if brush.mode==0{brush.segments.max(1)}else{1};
        let n=s.positions.len();
        let mut chain=Vec::new();
        let mut marked=vec![false;n];
        let mut head=start;
        let point=|v|s.position(v,false);
        let set_ids=|v:usize|s.incident_faces(v).map(|f|
            sets.get(s.face_sources.get(f).copied().unwrap_or(f)).copied().unwrap_or(0));
        let unique=|v|{let mut it=set_ids(v);let first=it.next()?;it.all(|id|id==first).then_some(first)};
        let has_set=|v,id|set_ids(v).any(|set|set==id);
        let max_set=|v|set_ids(v).max().unwrap_or(0).max(0);
        if brush.origin==2 {
            let active_set=sets.get(s.face_sources.get(active.1).copied().unwrap_or(active.1)).copied().unwrap_or(0);
            let mut step=vec![0;n];
            step[active.0]=1;
            let mut visited=BTreeSet::new();
            let (mut target_set,mut stop,mut max_step)=(0,0,0);
            flood(s,ns,active.0,|v,w|{
                step[w]=step[v]+1;
                let to=max_set(w);
                if unique(w).is_some() && unique(v).is_none() && has_set(v,to) && visited.insert(to) {
                    if step[w]>=max_step {max_step=step[w];stop=to;}
                    if target_set==0 {target_set=to;}
                }
                has_set(w,active_set)
            });
            let pivot=|target|{
                let mut count=0;
                let mut sum=Vec3::ZERO;
                for (v,&step) in step.iter().enumerate() {
                    if step!=0 && has_set(v,active_set) && has_set(v,target) {sum+=point(v);count+=1;}
                }
                (count!=0).then(||sum/count as f32)
            };
            let origin=pivot(stop).unwrap_or_default();
            if target_set!=stop {head=pivot(target_set).unwrap_or(start);}
            let mut weights=vec![0.;n];
            flood(s,ns,active.0,|_,w|{weights[w]=1.;!has_set(w,stop)});
            chain.push(Segment{original:origin,head,origin,weights});
        }else if brush.origin==1 {
            let mut seed=active.0;
            let mut set=0;
            let mut visited=BTreeSet::new();
            head=point(seed);
            for i in 0..count {
                visited.insert(set);
                let center=point(seed);
                let mut weights=vec![0.;n];
                let (mut border,mut border_count)=(Vec3::ZERO,0);
                let (mut fallback,mut fallback_count)=(Vec3::ZERO,0);
                let mut next=None;
                flood(s,ns,seed,|_,w|{
                    let p=point(w);
                    if set==0 {
                        weights[w]=1.;
                        marked[w]=true;
                        let id=max_set(w);
                        if p.distance_squared(center)>=radius*radius {set=id;}
                        visited.insert(id);
                        return true;
                    }
                    if !set_ids(w).any(|id|if i==0{visited.contains(&id)}else{id==set}) {return false;}
                    let visit=!std::mem::replace(&mut marked[w],true);
                    if visit {weights[w]=1.;}
                    fallback+=p;
                    fallback_count+=1;
                    if unique(w).is_none() && let Some((v,id))=neighbors.0.get(w).iter()
                        .filter_map(|&v|unique(v).map(|id|(v,id))).find(|&(_,id)|!visited.contains(&id)) {
                        next.get_or_insert((v,id));
                        border+=p;
                        border_count+=1;
                    }
                    visit
                });
                let origin=if border_count!=0{border/border_count as f32}
                    else if fallback_count!=0{fallback/fallback_count as f32}else{Vec3::ZERO};
                chain.push(Segment{original:origin,head,origin,weights});
                head=origin;
                let Some((v,id))=next else{break;};
                seed=v;
                set=id;
            }
        }else{
            let mut queue=vec![active.0];
            marked[active.0]=true;
            let mut edge=Vec::new();
            let mut far=start;
            let mut i=0;
            while i<queue.len(){
                let v=queue[i];i+=1;
                if point(v).distance_squared(start)>far.distance_squared(start){far=point(v);}
                if point(v).distance_squared(start)>=radius*radius{edge.push(v);continue;}
                for &w in ns.get(v){if s.hidden[w]==0 && !std::mem::replace(&mut marked[w],true){queue.push(w);}}
            }
            let origin=queue_mean(s,&edge,far);
            let origin=origin+(origin-start).normalize_or_zero()*(radius*brush.offset);
            let mut frontier=edge;
            if brush.offset!=0. {
                let (grown,_)=grow(s,ns,&mut marked,frontier.clone(),origin,0.,true);
                if !grown.is_empty(){frontier=grown;}
            }
            let weights=marked.iter().map(|&b|if b{1.}else{0.}).collect();
            chain.push(Segment{original:origin,head,origin,weights});
            head=origin;
            for _ in 1..count {
                let (grown,origin)=grow(s,ns,&mut marked,frontier,head,radius*(1.+brush.offset),false);
                let mut weights=vec![0.;n];
                for &v in &grown{weights[v]=1.;}
                chain.push(Segment{original:origin,head,origin,weights});
                frontier=grown;
                head=origin;
            }
        }
        if chain.is_empty(){return None;}
        let mut output=vec![0.;n];
        for segment in &mut chain {
            for _ in 0..brush.smooth{
                for (v,out) in output.iter_mut().enumerate(){
                    let row=neighbors.0.get(v);
                    *out=if row.is_empty(){segment.weights[v]}else{row.iter().map(|&w|segment.weights[w]).sum::<f32>()/row.len() as f32};
                }
                std::mem::swap(&mut output,&mut segment.weights);
            }
        }
        let vertices=(0..n).filter(|&v|s.hidden[v]==0 && chain.iter().any(|seg|seg.weights[v]>0.)).collect();
        Some(Self{segments:chain,vertices,location:start})
    }

    pub(super) fn deform(&mut self,s:&SculptSurface,b:PoseBrush,drag:Vec3,mouse_dx:f32,strength:f32,invert:bool,axes:Vec3,
        falloff:&impl Fn(f32)->f32,clip:&impl Fn([f32;3])->bool,filter:&impl Fn(&SculptSurface,usize)->f32,rows:&mut Vec<(usize,[f32;3])>) {
        let first=&self.segments[0];
        let location=self.location+drag*strength;
        let mut target=if b.mode==0 && b.origin==2{location+(first.head-self.location)}else{location};
        let first_axis=pose_direction(first.head-first.original);
        let len=(first.head-first.original).length();
        let scale=if b.mode==0 || invert && b.mode==1{1.}else{len/(len-(location.dot(first_axis)-first.head.dot(first_axis)))};
        if !scale.is_finite(){return;}
        let mut transforms=Vec::with_capacity(self.segments.len());
        let count=self.segments.len() as f32;
        for (i,seg) in self.segments.iter_mut().enumerate(){
            let axis=pose_direction(seg.head-seg.original);
            let current=pose_direction(target-seg.origin);
            let mut rot=Quat::IDENTITY;
            let p=match (b.mode,invert){
                (0,true)=>{
                    if axis!=Vec3::ZERO{rot=Quat::from_axis_angle(axis,mouse_dx*strength*0.02*falloff(i as f32/count));}
                    seg.origin
                }
                (1,true)=>seg.original+drag*strength,
                (0|1,false) if b.mode==0 || !b.lock_rotation=>{
                    rot=rotation_between(axis,current);
                    let head=seg.origin+current*seg.head.distance(seg.original);
                    seg.origin+(target-head)
                }
                _=>seg.origin,
            };
            seg.origin=p;
            target=p;
            transforms.push((rot,p,axis));
        }
        if b.anchored && (!invert || b.mode==2) && (b.mode==0 || b.mode==1 && !b.lock_rotation){
            let last=self.segments.last().unwrap();
            let shift=last.original-last.origin;
            for ((_,p,_),seg) in transforms.iter_mut().zip(&mut self.segments){*p+=shift;seg.origin+=shift;}
        }
        let squash=if scale.abs()<1e-5{0.}else{scale.signum()/scale.abs().sqrt()};
        for &v in &self.vertices {
            if v>=s.positions.len() || s.hidden[v]!=0 || clip(s.positions[v]){continue;}
            let p=s.position(v,true);
            let mut delta=Vec3::ZERO;
            for (seg,&(rot,origin,axis)) in self.segments.iter().zip(&transforms){
                if seg.weights[v]==0.{continue;}
                let local=p-seg.original;
                let deformed=if b.mode==2 {
                    let along=axis*local.dot(axis);
                    (local-along)*squash+along*scale
                }else{rot*(local*scale)};
                delta+=(origin+deformed-p)*seg.weights[v];
            }
            let q=(p+delta*axes*(1.-s.mask.get(v).copied().unwrap_or(0.))*filter(s,v)).to_array();
            if q!=s.positions[v]{rows.push((v,q));}
        }
    }
}
