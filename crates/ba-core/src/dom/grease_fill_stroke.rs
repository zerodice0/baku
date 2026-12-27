use super::*;
use glam::Vec2;
use spade::{handles::FixedVertexHandle,ConstrainedDelaunayTriangulation,Point2,Triangulation};
use std::collections::{BTreeMap,VecDeque};

#[derive(Clone,Copy)]
struct Adjacency {triangle:usize,weight:f32}
#[derive(Clone,Copy)]
struct Triangle {edge:[Adjacency;3],cap:f32}

fn spread(tris:&[Triangle],seed:usize,label:usize,labels:&mut [usize],weights:&mut [f32]){
    labels[seed]=label;weights[seed]=tris[seed].cap;
    let mut queue=VecDeque::from([seed]);
    while let Some(i)=queue.pop_front(){
        for Adjacency{triangle,weight} in tris[i].edge {
            if triangle==usize::MAX {continue;}
            let next=weight.min(weights[i]);
            if next>weights[triangle] || next==weights[triangle] && labels[triangle]!=label {
                weights[triangle]=next;
                labels[triangle]=label;
                queue.push_back(triangle);
            }
        }
    }
}

impl NativeEngine {
    pub fn gp_fill_contours(segments:&[[Vec2;2]],hints:&[Vec2],invert:bool,gap:f32)->Result<Vec<Vec<Vec2>>> {
        if segments.is_empty(){return Ok(Vec::new());}
        let mut cdt=ConstrainedDelaunayTriangulation::<Point2<f64>>::new();
        let to_point=|p:Vec2|Point2::new(f64::from(p.x),f64::from(p.y));
        let err=|_|ShimError::range("Grease Pencil fill triangulation coordinate");
        let mut min=Vec2::splat(f32::INFINITY);let mut max=Vec2::splat(f32::NEG_INFINITY);
        let mut constraints=Vec::with_capacity(segments.len());
        for &[a,b] in segments {
            if a==b{continue;}
            if constraints.len()>=gp::MAX_POINTS {return Err(ShimError::range("Grease Pencil fill boundary size"));}
            min=min.min(a).min(b);max=max.max(a).max(b);
            constraints.push((cdt.insert(to_point(a)).map_err(err)?,cdt.insert(to_point(b)).map_err(err)?));
        }
        if constraints.is_empty(){return Ok(Vec::new());}
        let mut left=gp::MAX_POINTS.saturating_sub(cdt.num_vertices());
        for (a,b) in constraints {
            if !cdt.try_add_constraint(a,b).is_empty(){continue;}
            let count=cdt.get_conflicting_edges_between_vertices(a,b).count();
            left=left.checked_sub(count).ok_or_else(||ShimError::range("Grease Pencil fill intersections"))?;
            cdt.add_constraint_and_split(a,b,|p|p);
        }
        let pad=Vec2::splat((max-min).max_element()*1.1);
        min-=pad;max+=pad;
        let outer=cdt.num_vertices();
        for p in [min,Vec2::new(max.x,min.y),max,Vec2::new(min.x,max.y)]{cdt.insert(to_point(p)).map_err(err)?;}
        let mut tris=vec![None;cdt.num_inner_faces()+1];
        let mut boundary=None;
        let mut clicked=vec![false;tris.len()];
        let hints=hints.iter().copied().map(to_point).collect::<Vec<_>>();
        for f in cdt.inner_faces(){
            let outer=f.vertices().into_iter().any(|v|v.index()>=outer);
            let id=f.index();
            if outer{
                boundary.get_or_insert(id);
            }else{
                let [a,b,c]=f.positions();
                let side=|a:Point2<f64>,b:Point2<f64>,p:Point2<f64>|(b.x-a.x)*(p.y-a.y)-(b.y-a.y)*(p.x-a.x);
                clicked[id]=hints.iter().any(|&p|{
                    let s=[side(a,b,p),side(b,c,p),side(c,a,p)];
                    s.iter().all(|&s|s>=0.) || s.iter().all(|&s|s<=0.)
                });
            }
            let edge=f.adjacent_edges().map(|e|{
                let neighbor=e.rev().face().as_inner();
                if neighbor.is_none() || e.as_undirected().is_constraint_edge(){return Adjacency {triangle:usize::MAX,weight:0.};}
                let [a,b]=e.vertices().map(|p|p.position());
                Adjacency{triangle:neighbor.unwrap().index(),weight:(a.x-b.x).hypot(a.y-b.y) as f32}
            });
            let cap=edge.iter().map(|e|e.weight).fold(0.,f32::max);
            tris[id]=Some(Triangle{edge,cap});
        }
        let Some(boundary)=boundary else{return Ok(Vec::new());};
        let tris=tris.into_iter().map(|t|t.unwrap_or(Triangle{
            edge:[Adjacency{triangle:usize::MAX,weight:0.};3],cap:0.,
        })).collect::<Vec<_>>();
        let seeds=clicked.iter().enumerate().filter_map(|(i,&v)|v.then_some(i)).collect::<Vec<_>>();
        if seeds.is_empty() && !invert{return Ok(Vec::new());}
        let mut weights=vec![0.;tris.len()];let mut labels=vec![usize::MAX;tris.len()];
        let mut label=0;
        if gap>0. {
            if seeds.is_empty(){spread(&tris,boundary,0,&mut labels,&mut weights);}
            else {for &id in &seeds{spread(&tris,id,0,&mut labels,&mut weights);}}
            label+=1;
            while let Some(i)=(1..tris.len()).filter(|&i|weights[i]>0. && weights[i]<gap*tris[i].cap)
                .max_by(|&a,&b|weights[a].total_cmp(&weights[b]).then(b.cmp(&a)))
            {
                spread(&tris,i,label,&mut labels,&mut weights);
                label+=1;
            }
        }else {
            spread(&tris,boundary,0,&mut labels,&mut weights);
            label=1;
        }
        if !invert {for id in seeds{spread(&tris,id,label,&mut labels,&mut weights);}}
        let keep=|i:usize|if invert{labels[i]!=0}else{labels[i]==label};
        let mut edges=BTreeMap::<usize,Vec<usize>>::new();
        for face in cdt.inner_faces().filter(|f|keep(f.index())){
            for e in face.adjacent_edges() {
                let Some(other)=e.rev().face().as_inner() else {
                    if !invert{return Ok(Vec::new());}
                    continue;
                };
                if keep(other.index()){continue;}
                let [a,b]=e.vertices().map(|v|v.index());
                edges.entry(a).or_default().push(b);
            }
        }
        let xy=|i|{let p=cdt.vertex(FixedVertexHandle::from_index(i)).position();Vec2::new(p.x as f32,p.y as f32)};
        let mut result=Vec::new();
        while let Some((&first,_))=edges.first_key_value(){
            let mut next=first;
            let mut previous=None;
            let mut path=Vec::new();
            while let Some(targets)=edges.get_mut(&next){
                let p=xy(next);
                let slot=previous.map_or(0,|q:Vec2|{
                    let axis=p-q;
                    targets.iter().enumerate().map(|(i,&v)|{
                        let dir=xy(v)-p;
                        (i,axis.perp_dot(dir).atan2(axis.dot(dir)))
                    }).max_by(|a,b|a.1.total_cmp(&b.1)).map_or(0,|x|x.0)
                });
                let end=targets.swap_remove(slot);
                if targets.is_empty(){edges.remove(&next);}
                path.push(p);
                previous=Some(p);next=end;
                if next==first{break;}
            }
            if next==first && path.len()>=3{result.push(path);}
        }
        Ok(result)
    }
}
