use super::{Card,list};
use egui::{Pos2,Rect,Vec2,pos2,vec2};
use serde_json::Value;

pub(super) struct Zone {
    pub input:usize,
    pub output:usize,
    members:Vec<usize>,
    children:Vec<usize>,
}

impl Zone {
    pub(super) fn from_doc(rows:&[ba_ui_rpc::bku2::studio::Zone])->Vec<Self> {
        rows.iter().map(|r|Self {input:r.input as usize,output:r.output as usize,
            members:r.members.iter().map(|&n|n as usize).collect(),
            children:r.children.iter().map(|&n|n as usize).collect()}).collect()
    }
}

#[derive(Default)]
pub(super) struct Outline {
    pub hull:Vec<Pos2>,
    pub rounded:Vec<Pos2>,
}
impl Outline {
    pub(super) fn bounds(&self)->Rect {
        let mut bounds=Rect::NOTHING;
        for &p in &self.hull {bounds.extend_with(p);}
        bounds
    }
}

pub(super) fn outlines(zones:&[Zone],cards:&[Card],offset:impl Fn(usize)->Vec2,
    dragged:Option<(usize,Pos2)>)->Vec<Outline> {
    fn fill(i:usize,zones:&[Zone],cards:&[Card],offset:&impl Fn(usize)->Vec2,
        dragged:Option<(usize,Pos2)>,built:&mut [Option<Outline>],has_drag:&mut [bool]) {
        if built[i].is_some(){return;}
        let zone=&zones[i];
        let mut points=Vec::new();
        let mut drag_inside=false;
        let corners=|r:Rect|[r.left_top(),r.left_bottom(),r.right_top(),r.right_bottom()];
        for &child in &zone.children {
            fill(child,zones,cards,offset,dragged,built,has_drag);
            drag_inside|=has_drag[child];
            if let Some(outline)=&built[child] {
                for &p in &outline.hull {points.extend(corners(Rect::from_center_size(p,Vec2::splat(12.))));}
            }
        }
        for (node,boundary) in zone.members.iter().copied().map(|n|(n,0)).chain([(zone.input,1),(zone.output,2)]) {
            let Some(card)=cards.get(node)else{continue;};
            let original=card.bounds.translate(offset(node));
            let mut rect=original.expand(20.);
            if boundary==1 {rect.min.x=original.left()+original.width()*0.25;}
            if boundary==2 {rect.max.x=original.left()+original.width()*0.75;}
            points.extend(corners(rect));
            drag_inside|=boundary!=2&&dragged.is_some_and(|(from,_)|node==from);
        }
        if drag_inside&&let Some((_,to))=dragged {points.extend(corners(Rect::from_center_size(to,Vec2::splat(40.))));}
        has_drag[i]=drag_inside||dragged.is_some_and(|(from,_)|from==zone.output);
        let hull=hull(points);
        let rounded=fillet(&hull);
        built[i]=Some(Outline{hull,rounded});
    }
    let mut built=(0..zones.len()).map(|_|None).collect::<Vec<_>>();
    let mut has_drag=vec![false;zones.len()];
    for i in 0..zones.len(){fill(i,zones,cards,&offset,dragged,&mut built,&mut has_drag);}
    built.into_iter().map(Option::unwrap_or_default).collect()
}

fn hull(mut points:Vec<Pos2>)->Vec<Pos2> {
    points.sort_unstable_by(|a,b|a.x.total_cmp(&b.x).then(a.y.total_cmp(&b.y)));
    points.dedup();
    if points.len()<3{return Vec::new();}
    let mut result=Vec::<Pos2>::new();
    for reverse in [false,true] {
        let first=result.len();
        for i in 0..points.len() {
            let p=points[if reverse{points.len()-i-1}else{i}];
            while result.len()>first+1 {
                let a=result[result.len()-2];let b=result[result.len()-1];
                if cross(b-a,p-b)>0. {break;}
                result.pop();
            }
            result.push(p);
        }
        result.pop();
    }
    result
}

fn fillet(positions:&[Pos2])->Vec<Pos2> {
    let n=positions.len();
    if n<3{return Vec::new();}
    let dir=(0..n).map(|i|(positions[(i+1)%n]-positions[i]).normalized()).collect::<Vec<_>>();
    let angle=(0..n).map(|i|cross(dir[(i+n-1)%n],dir[i]).atan2(dir[(i+n-1)%n].dot(dir[i]))).collect::<Vec<_>>();
    let radius=4.;
    let tangent=angle.iter().map(|a|(a*0.5).tan()*radius).collect::<Vec<_>>();
    let mut out=Vec::with_capacity(n*6);
    for (i,&p) in positions.iter().enumerate() {
        let prev=(i+n-1)%n;let next=(i+1)%n;
        let limit=|j:usize|(p.distance(positions[j])/(tangent[i]+tangent[j])).min(1.);
        let factor=limit(prev).min(limit(next));
        let entry=p-dir[prev]*(tangent[i]*factor);
        let normal=vec2(-dir[prev].y,dir[prev].x);
        let r=radius*factor;
        let center=entry+normal*r;
        for step in 0..=5 {
            let a=angle[i]*step as f32/5.;let (sin,cos)=a.sin_cos();
            let v=vec2(normal.y*sin-normal.x*cos,-normal.x*sin-normal.y*cos)*r;
            out.push(pos2(center.x+v.x,center.y+v.y));
        }
    }
    out
}

fn cross(a:Vec2,b:Vec2)->f32 {a.x*b.y-a.y*b.x}
