use super::SculptSurface;
use crate::mesh::{Faces,Groups,visible_neighbors};
use glam::{Vec2,Vec3};
use std::collections::{HashMap,HashSet};

#[derive(Clone, Copy)]
pub enum ExpandFalloff { Geodesic, Topology, Diagonals, Normals, Sphere, Boundary, FaceSetBoundary, ActiveFaceSet }

pub struct ExpandSettings<'a> {
    pub falloff:ExpandFalloff,
    pub start:(usize,usize),
    pub end:Option<usize>,
    pub mirror:usize,
    pub face_sets:&'a [i32],
    pub next_set:Option<i32>,
    pub modify_active:bool,
    pub invert:bool,
    pub preserve:bool,
    pub gradient:bool,
    pub gradient_curve:Option<&'a dyn Fn(f32)->f32>,
    pub loops:usize,
    pub auto_boundary:bool,
    pub snap:Option<&'a HashSet<i32>>,
    pub recursion:Option<(&'a [bool],bool)>,
    pub distortion:Option<(&'a dyn Fn(Vec3)->f32,f32)>,
    pub track_enabled:bool,
    pub normals_smooth:usize,
    pub reposition:bool,
}

pub struct Expanded {
    pub factors:Vec<f32>,
    pub enabled:Vec<bool>,
    pub affected:Vec<bool>,
    pub face_sets:Option<Vec<i32>>,
    pub pivot:Option<[f32;3]>,
}

fn tri_distance(p:Vec3,a:Vec3,b:Vec3,da:f32,db:f32)->f32 {
    let edge=b-a;
    let q=p-a;
    let len=edge.length();
    if len>0. && da!=0. && db!=0. {
        let u=edge/len;
        let v=edge.cross(q).normalize_or_zero().cross(u);
        let x=Vec2::new(q.dot(u),q.dot(v).abs());
        let a=0.5*(1.+(da*da-db*db)/(len*len));
        let hh=da*da-a*a*len*len;
        if hh>0. {
            let h=hh.sqrt();
            let source=Vec2::new(a*len,-h);
            let t=source.x+h*(x.x-source.x)/(x.y+h);
            let dist=x.distance(source);
            if t>=0. && t<=len && dist>=da.min(db) {return dist;}
        }
    }
    (da+q.length()).min(db+p.distance(b))
}

fn key(a:usize,b:usize)->(usize,usize) {(a.min(b),a.max(b))}

struct EdgeMap {
    by_vert:Groups,
    by_edge:Groups,
}

impl EdgeMap {
    fn new(surface:&SculptSurface,faces:&Faces<'_>) -> Self {
        let mut index=HashMap::with_capacity(surface.edges.len());
        for (i,&[a,b]) in surface.edges.iter().enumerate() {index.insert(key(a as usize,b as usize),i);}
        let index=&index;
        let by_edge=Groups::from_pairs(surface.edges.len(),||{
            (0..faces.len()).flat_map(|f|{
                let verts=faces.vertices(f);
                verts.iter().zip(verts.iter().cycle().skip(1)).filter_map(move |(&a,&b)|
                    index.get(&key(a as usize,b as usize)).map(|&e|(e,f)))
            })
        });
        let by_vert=Groups::from_pairs(surface.positions.len(),||surface.edges.iter().enumerate()
            .flat_map(|(e,&[a,b])|[(a as usize,e),(b as usize,e)]));
        Self{by_vert,by_edge}
    }

    fn geodesic(&self,surface:&SculptSurface,faces:&Faces<'_>,hidden:&[i32],seeds:&[usize])->Vec<f32> {
        let mut distances=vec![f32::MAX;surface.positions.len()];
        for &v in seeds {distances[v]=0.;}
        let point=|v:usize|Vec3::from(surface.positions[v]);
        let mut stack=Vec::new();
        let mut next=Vec::new();
        let mut tagged=vec![false;surface.edges.len()];
        for (i,&[a,b]) in surface.edges.iter().enumerate() {
            if distances[a as usize]==0. || distances[b as usize]==0. {stack.push(i);}
        }
        while !stack.is_empty() {
            while let Some(i)=stack.pop() {
                let [mut a,mut b]=surface.edges[i].map(|v|v as usize);
                if distances[a]==f32::MAX || distances[b]==f32::MAX {
                    if distances[a]>distances[b]{std::mem::swap(&mut a,&mut b);}
                    distances[b]=distances[a]+point(a).distance(point(b));
                }
                for &f in self.by_edge.get(i) {
                    if hidden[f]!=0 {continue;}
                    for &v in faces.vertices(f) {
                        let v=v as usize;
                        if distances[v]<=distances[a] || distances[v]<=distances[b] {continue;}
                        let distance=tri_distance(point(v),point(a),point(b),distances[a],distances[b]);
                        if distance>=distances[v] {continue;}
                        distances[v]=distance;
                        for &other in self.by_vert.get(v) {
                            let [u,w]=surface.edges[other].map(|v|v as usize);
                            let neighbor=if u==v {w}else{u};
                            if other!=i && !tagged[other] && (self.by_edge.get(other).is_empty() || distances[neighbor]!=f32::MAX) {
                                tagged[other]=true;
                                next.push(other);
                            }
                        }
                    }
                }
            }
            for &e in &next {tagged[e]=false;}
            std::mem::swap(&mut next,&mut stack);
        }
        distances
    }
}

fn flood(seeds:&[usize],count:usize,mut visit:impl FnMut(usize,&mut dyn FnMut(usize)),mut step:impl FnMut(usize,usize))->Vec<bool> {
    let mut q=seeds.to_vec();
    let mut seen=vec![false;count];
    for &s in seeds {seen[s]=true;}
    let mut i=0;
    while i<q.len(){
        let v=q[i];
        visit(v,&mut|n|{
            if seen[n]{return;}
            seen[n]=true;
            step(v,n);
            q.push(n);
        });
        i+=1;
    }
    seen
}

impl SculptSurface {
    pub fn expand_fully_enabled_sets(&self,sets:&[i32],enabled:&[bool])->HashSet<i32>{
        let mut included=sets.iter().copied().collect::<HashSet<_>>();
        for (face,span) in self.offsets.windows(2).enumerate(){
            if self.corners[span[0] as usize..span[1] as usize].iter().any(|&v|!enabled[v as usize]){
                included.remove(&sets[face]);
            }
        }
        included
    }

    pub fn expand(&self,s:&ExpandSettings<'_>)->Expanded {
        let n=self.positions.len();
        let faces=Faces{offsets:&self.offsets,verts:&self.corners};
        let hidden:Vec<_>=self.rays.face_triangles.windows(2).map(|w|i32::from(w[0]==w[1])).collect();
        let links=visible_neighbors(&faces,n,&hidden);
        let map=EdgeMap::new(self,&faces);
        let start=self.position(s.start.0,false);
        let mut seeds=vec![s.start.0];
        for bits in 1..=s.mirror {
            if bits&!s.mirror!=0{continue;}
            let p=start*Vec3::from_array(std::array::from_fn(|i|if bits&(1<<i)==0{1.}else{-1.}));
            let mut best=None;
            let mut d=f32::MAX;
            super::nearest_point(&self.index,0,p,&mut d,&mut|v,d|{
                if self.hidden[v]!=0{return;}
                let x=self.position(v,false).distance_squared(p);
                if x<*d {*d=x;best=Some(v);}
            });
            if let Some(v)=best {seeds.push(v);}
        }
        seeds.sort_unstable();seeds.dedup();
        let visit=|v:usize,append:&mut dyn FnMut(usize)|{
            for &w in links.get(v) {if self.hidden[w]==0 {append(w);}}
        };
        let component=flood(&seeds,n,visit,|_,_|{});
        let boundary_edge=|e:usize|map.by_edge.get(e).len()<2 || map.by_edge.get(e).iter().any(|&f|hidden[f]!=0);
        let boundary=|v|map.by_vert.get(v).iter().any(|&e|boundary_edge(e));
        let mode=if s.auto_boundary && boundary(s.start.0){ExpandFalloff::Boundary}else{s.falloff};
        let topology=matches!(mode,ExpandFalloff::Geodesic|ExpandFalloff::Topology|ExpandFalloff::Diagonals|ExpandFalloff::Boundary|ExpandFalloff::Normals);
        let set=s.face_sets[s.start.1];
        let mut d=vec![0.;n];
        if let Some((enabled,geodesic))=s.recursion{
            let boundary=(0..n).filter(|&v|enabled[v] && links.get(v).iter().any(|&w|!enabled[w])).collect::<Vec<_>>();
            if geodesic {d=map.geodesic(self,&faces,&hidden,&boundary);}
            else {flood(&boundary,n,visit,|v,w|d[w]=d[v]+1.);}
        }else{match mode {
            ExpandFalloff::Geodesic=> {d=map.geodesic(self,&faces,&hidden,&seeds);}
            ExpandFalloff::Topology=> {flood(&seeds,n,visit,|v,w|d[w]=d[v]+1.);}
            ExpandFalloff::Diagonals=>{
                flood(&seeds,n,|v,append|{
                    for f in self.incident_faces(v) {
                        if hidden[f]!=0 {continue;}
                        for &w in faces.vertices(f){if self.hidden[w as usize]==0{append(w as usize);}}
                    }
                },|v,w|d[w]=d[v]+1.);
            }
            ExpandFalloff::Sphere=>{
                for (v,f) in d.iter_mut().enumerate(){let p=self.position(v,false);*f=seeds.iter()
                    .map(|&w|p.distance(self.position(w,false))).fold(f32::MAX,f32::min);}
            }
            ExpandFalloff::Boundary=>{
                let closest=seeds.iter().filter_map(|&v|{
                    if boundary(v){return Some(v);}
                    let p=self.position(v,false);
                    (0..n).filter(|&w|component[w] && boundary(w) && self.hidden[w]==0)
                        .min_by(|&a,&b|p.distance_squared(self.position(a,false)).total_cmp(&p.distance_squared(self.position(b,false))))
                }).collect::<Vec<_>>();
                let border=flood(&closest,n,|v,append|{
                    for &e in map.by_vert.get(v) {
                        if boundary_edge(e) {
                            let [a,b]=self.edges[e].map(|v|v as usize);
                            let w=if a==v {b}else{a};
                            if self.hidden[w]==0 {append(w);}
                        }
                    }
                },|_,_|{});
                let seeds:Vec<_>=border.iter().enumerate().filter_map(|(v,&yes)|yes.then_some(v)).collect();
                flood(&seeds,n,visit,|v,w|d[w]=d[v]+1.);
            }
            ExpandFalloff::Normals=>{
                let normals:Vec<_>=(0..n).map(|v|self.normal(v,false)).collect();
                let normal=normals[s.start.0];
                let mut edge=vec![1_f32;n];
                for &v in &seeds {d[v]=normal.dot(normals[v]).clamp(0.,1.);}
                flood(&seeds,n,visit,|v,w|{
                    d[w]=(normal.dot(normals[w])*edge[v].powi(300)).clamp(0.,1.);
                    edge[w]=normals[v].dot(normals[w])*edge[v];
                });
                let mut next=vec![0.;n];
                for _ in 0..s.normals_smooth {
                    for (v,q) in next.iter_mut().enumerate(){
                        let ns=links.get(v);
                        *q=if ns.is_empty(){d[v]}else{ns.iter().map(|&w|d[w]).sum::<f32>()/ns.len() as f32};
                    }
                    std::mem::swap(&mut d,&mut next);
                }
                for f in &mut d{*f=1.-*f;}
            }
            ExpandFalloff::FaceSetBoundary | ExpandFalloff::ActiveFaceSet=>{
                let mut active=vec![false;n];
                let mut internal=vec![false;n];
                for v in 0..n {
                    let mut fs=self.incident_faces(v);
                    active[v]=fs.clone().any(|f|s.face_sets[f]==set);
                    internal[v]=active[v] && fs.all(|f|s.face_sets[f]==set);
                }
                let seeds:Vec<_>=(0..n).filter(|&v|internal[v] && links.get(v).iter().any(|&w|!internal[w])).collect();
                d=map.geodesic(self,&faces,&hidden,&seeds);
                if matches!(mode,ExpandFalloff::ActiveFaceSet) {
                    for (v,f) in d.iter_mut().enumerate(){if active[v]{*f=0.;}}
                }else{
                    let mut min=0.0_f32;
                    for (v,f) in d.iter_mut().enumerate(){if internal[v] && *f!=f32::MAX{*f=-*f;min=min.min(*f);}}
                    for f in &mut d{if *f!=f32::MAX{*f-=min;}}
                }
            }
        }
        }
        let max=d.iter().enumerate().filter(|&(v,&d)|d<f32::MAX && (!topology || component[v]))
            .map(|(_,d)|*d).fold(0.,f32::max);
        let stretch=s.distortion.map_or(0.,|(_,amount)|amount);
        let threshold=(max+0.5*stretch*max)/s.loops as f32+0.00001;
        let active=s.end.map_or(max,|v|d[v]);
        let vertex_threshold=active%threshold;
        let distorted=s.distortion.map(|(texture,amount)|d.iter().enumerate().map(|(v,&base)|{
            if base==f32::MAX {base}else{base+(texture(self.position(v,false))-0.5)*amount*max}
        }).collect::<Vec<_>>());
        let vertex=distorted.as_deref().unwrap_or(&d);
        let enabled=|v:usize|s.end.is_none() || ((!topology || component[v]) && self.hidden[v]==0 &&
            if let Some(sets)=s.snap {
                self.incident_faces(v).any(|f|sets.contains(&s.face_sets[f]))
            }else{vertex[v]%threshold<vertex_threshold});
        if s.track_enabled {
            return Expanded{enabled:(0..n).map(|v|enabled(v)!=s.invert).collect(),factors:Vec::new(),
                affected:Vec::new(),face_sets:None,pivot:None};
        }
        let affected=(0..n).map(|v|!topology || component[v]).collect();
        let factors=(0..n).map(|v|{
            if enabled(v)==s.invert {return 0.;}
            if !s.gradient {return 1.;}
            let linear=if s.invert {(vertex[v]%threshold-vertex_threshold)/(threshold-vertex_threshold)}
                else if vertex_threshold!=0. {1.-(vertex[v]%threshold)/vertex_threshold}else{0.};
            s.gradient_curve.map_or(linear,|f|f(linear))
        }).collect();
        let face_sets=s.next_set.map(|next|{
            let mut result=s.face_sets.to_vec();
            if s.modify_active && result.iter().enumerate().any(|(f,&id)|id!=next && component[faces.vertices(f)[0] as usize]) {
                let mut queue:Vec<_>=(0..faces.len()).filter(|&f|result[f]==next).collect();
                let mut waiting=Vec::new();
                while !queue.is_empty() {
                    let mut progress=false;
                    while let Some(f)=queue.pop(){
                        let mut id=next;
                        for &v in faces.vertices(f) {
                            let v=v as usize;
                            for other in self.incident_faces(v) {
                                if s.face_sets[other]>0 && result[other]!=next {id=result[other];}
                            }
                        }
                        if id==next{waiting.push(f);}else{result[f]=id;progress=true;}
                    }
                    if !progress{break;}
                    std::mem::swap(&mut queue,&mut waiting);
                }
            }
            let distances=(0..faces.len()).map(|f|{
                let vs=faces.vertices(f);
                let mut sum=0.;
                for &v in vs {sum+=d[v as usize];}
                sum/(vs.len() as f32)
            }).collect::<Vec<_>>();
            let max=distances.iter().enumerate()
                .filter(|&(f,&d)|d<f32::MAX && (!topology || component[faces.vertices(f)[0] as usize]))
                .map(|(_,d)|*d).fold(0.,f32::max);
            let face_threshold=max/s.loops as f32+0.00001;
            let limit=active%face_threshold;
            for (f,output) in result.iter_mut().enumerate() {
                let vs=faces.vertices(f);
                if hidden[f]!=0 || (topology && !component[vs[0] as usize]) {continue;}
                let enable=s.snap.map_or_else(||distances[f]%face_threshold<limit,|sets|sets.contains(&s.face_sets[f]))
                    && !(matches!(mode,ExpandFalloff::ActiveFaceSet) && *output==set);
                if if s.end.is_none(){!s.invert}else{enable!=s.invert} {
                    *output=if s.preserve {output.saturating_add(next)}else{next};
                }
            }
            result
        });
        let pivot=if s.reposition {
            let mut sum=glam::DVec3::ZERO;
            let mut count=0;
            for v in 0..n {
                if !component[v] || !enabled(v) || (!links.get(v).iter().any(|&w|!enabled(w)) &&
                    (matches!(mode,ExpandFalloff::Boundary)||!boundary(v))) {continue;}
                let p=self.position(v,false);
                if (0..3).any(|i|s.mirror&(1<<i)!=0 && ((start[i]==0. && p[i]>0.) || start[i]*p[i]<0.)){continue;}
                sum+=p.as_dvec3();count+=1;
            }
            if count!=0 {Some((sum/(count as f64)).as_vec3().to_array())}else{None}
        }else{None};
        Expanded{factors,enabled:Vec::new(),affected,face_sets,pivot}
    }
}
