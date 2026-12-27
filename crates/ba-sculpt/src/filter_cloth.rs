use super::{Bounds,Index,SculptSurface,SurfaceRays,triangle_bounds};
use crate::mesh::Groups;
use glam::{Mat3,Mat4,Vec3};
use std::collections::HashSet;

#[derive(Clone, Copy)]
pub enum ClothFilter { Gravity, Inflate, Expand, Pinch, Scale }

pub struct ClothFilterSettings<'a> {
    pub mode:ClothFilter,
    pub mass:f32,
    pub damping:f32,
    pub gravity:Vec3,
    pub view_gravity:bool,
    pub axis:Vec3,
    pub axis_space:Mat3,
    pub unlocked:Vec3,
    pub start_vertex:Option<usize>,
    pub face_set:Option<i32>,
    pub face_sets:&'a [i32],
    pub collisions:Option<&'a ClothCollisions>,
    pub automask:&'a [f32],
}

pub struct TriangleSurface {
    positions:Vec<[f32;3]>,
    surface:SurfaceRays,
}

impl TriangleSurface {
    pub fn new(positions:Vec<[f32;3]>,tris:Vec<[i32;3]>)->Self {
        let surface=SurfaceRays::new(&positions,tris,Vec::new());
        Self{positions,surface}
    }

    pub fn swept(positions:Vec<[f32;3]>,triangles:Vec<[i32;3]>,end:&[[f32;3]])->Self {
        // Blender queries the start mesh and indexes the entire swept interval.
        let bounds=|i|triangle_bounds(triangles[i],&positions).union(triangle_bounds(triangles[i],end));
        let index=Index::from_bounds(triangles.len(),bounds,|i,axis|{
            let b=bounds(i);
            (b.min[axis]+b.max[axis])*0.5
        });
        let surface=SurfaceRays{triangles,index,face_triangles:Vec::new(),leaves:Vec::new()};
        Self{positions,surface}
    }

    pub(super) fn ray_distance(&self,origin:Vec3,direction:Vec3,max:f32)->Option<f32> {
        self.surface.raycast(&self.positions,origin,direction,max,None,|_|true)
            .map(|(point,_)|(point-origin).dot(direction))
    }
}

pub struct ClothCollisions {
    object_to_world:Mat4,
    world_to_object:Mat4,
    colliders:Vec<TriangleSurface>,
}

impl ClothCollisions {
    pub fn new(object_to_world:Mat4,colliders:Vec<TriangleSurface>)->Self {
        Self{world_to_object:object_to_world.inverse(),object_to_world,colliders}
    }

    fn solve(&self,previous:Vec3,mut next:Vec3)->Vec3 {
        let origin=self.object_to_world.transform_point3(previous);
        for collider in &self.colliders {
            let end=self.object_to_world.transform_point3(next);
            let ray=end-origin;
            let len=ray.length();
            if len==0.{break;}
            let Some((hit,tri))=collider.surface.raycast(&collider.positions,origin,ray/len,len,None,|_|true) else{continue;};
            let [a,b,c]=collider.surface.triangles[tri].map(|v|Vec3::from(collider.positions[v as usize]));
            let normal=(b-a).cross(c-a).normalize_or_zero();
            let travel=end-hit;
            let tangential=travel-normal*travel.dot(normal);
            next=self.world_to_object.transform_point3(hit+tangential*0.35+normal*0.005);
        }
        next
    }
}

#[derive(Clone,Copy)]
pub struct ClothBrush {
    pub mode:i64,
    pub planar:bool,
    pub area:i64,
    pub mass:f32,
    pub damping:f32,
    pub limit:f32,
    pub falloff:f32,
    pub softbody:f32,
    pub pin:bool,
}

impl ClothBrush {
    pub(super) fn simulation_factor(self,radius:f32,center:Vec3,p:Vec3)->f32 {
        if self.area==1{return 1.;}
        let limit=radius+radius*self.limit;
        let inner=radius+radius*self.limit*self.falloff;
        let dist=center.distance(p);
        if dist>limit {0.}
        else if dist<inner {1.}
        else {let f=1.-(dist-inner)/(limit-inner);3.*f*f-2.*f*f*f}
    }
}

#[derive(Clone,Copy)]
enum ConstraintKind { Length(usize), Target, Softbody, Pin }

struct Constraint { node:usize, vertex:usize, kind:ConstraintKind, rest:f32, strength:f32 }

pub(super) struct MeshLeaf {
    pub vertices:Vec<usize>,
    pub bounds:Bounds,
    pub sealed:bool,
    active:bool,
}

pub(super) fn leaf_order(surface:&SculptSurface)->Vec<MeshLeaf> {
    fn partition(faces:&mut[usize],accept:impl Fn(usize)->bool)->usize {
        let (mut i,mut j)=(0,faces.len());
        while i<j {
            if accept(faces[i]){i+=1;continue;}
            j-=1;
            while j>i && !accept(faces[j]){j-=1;}
            if j==i{break;}
            faces.swap(i,j);
            i+=1;
        }
        i
    }

    fn build(faces:&mut[usize],centers:&[Vec3],materials:&[i32],bounds:Bounds,
        leaves:&mut Vec<Option<(usize,usize)>>,node:usize,start:usize,depth:usize) {
        if faces.is_empty(){return;}
        let material=|f|materials.get(f).copied().unwrap_or(0);
        let m=material(faces[0]);
        let split=if faces.len()<=2500 || depth>=99 {
            if faces.iter().all(|&f|material(f)==m){faces.len()}
            else {partition(faces,|f|material(f)==m)}
        }else{
            let dim=bounds.max-bounds.min;
            let axis=if dim.x>dim.y && dim.x>dim.z{0}else if dim.y>dim.z{1}else{2};
            let mid=(bounds.min[axis]+bounds.max[axis])*0.5;
            partition(faces,|f|centers[f][axis]>=mid)
        };
        if split==faces.len() && faces.len()<=2500 || depth>=99 && split==faces.len() {
            leaves[node]=Some((start,start+faces.len()));
            return;
        }
        let split=if split==0 || split==faces.len(){faces.len()/2}else{split};
        let child=leaves.len();
        leaves.extend([None,None]);
        let (left,right)=faces.split_at_mut(split);
        for (i,part) in [left,right].into_iter().enumerate() {
            let bounds=part.iter().fold(Bounds::empty(),|b,&f|b.point(centers[f]));
            build(part,centers,materials,bounds,leaves,child+i,start+if i==0{0}else{split},depth+1);
        }
    }

    let mut faces:Vec<_>=(0..surface.offsets.len().saturating_sub(1)).collect();
    if faces.is_empty(){return Vec::new();}
    let scan=|f:usize,b:Bounds|{
        let r=surface.offsets[f] as usize..surface.offsets[f+1] as usize;
        surface.corners[r].iter().fold(b,|b,&v|b.point(surface.position(v as usize,false)))
    };
    let bounds=faces.iter().fold(Bounds::empty(),|b,&f|scan(f,b));
    let centers:Vec<_>=faces.iter().map(|&f|{
        let b=scan(f,Bounds::empty());
        (b.min+b.max)*0.5
    }).collect();
    let mut nodes=vec![None];
    build(&mut faces,&centers,&surface.face_materials,bounds,&mut nodes,0,0,0);
    let mut owned=vec![false;surface.positions.len()];
    nodes.into_iter().flatten().map(|(start,end)|{
        let mut vertices=Vec::new();
        let mut bounds=Bounds::empty();
        for &f in &faces[start..end]{
            let r=surface.offsets[f] as usize..surface.offsets[f+1] as usize;
            vertices.extend(surface.corners[r].iter().map(|&v|v as usize));
            bounds=scan(f,bounds);
        }
        vertices.sort_unstable();
        vertices.dedup();
        vertices.retain(|&v|!std::mem::replace(&mut owned[v],true));
        MeshLeaf{vertices,bounds,sealed:false,active:false}
    }).collect()
}

#[derive(Clone,Copy)]
pub(super) enum ClothArea { Filter{scale:bool}, Target, Brush(ClothBrush) }

pub(super) struct ClothSimulation {
    pub init:Vec<Vec3>,
    pos:Vec<Vec3>,
    previous:Vec<Vec3>,
    last_iteration:Vec<Vec3>,
    pub target:Vec<Vec3>,
    pub influence:Vec<f32>,
    pub force:Vec<Vec3>,
    pub length:Vec<f32>,
    softbody:Vec<Vec3>,
    factors:Vec<f32>,
    prepared:Vec<bool>,
    prepared_rows:Vec<usize>,
    links:Groups,
    constraints:Vec<Constraint>,
    leaves:Vec<MeshLeaf>,
    active:Vec<usize>,
    seen:HashSet<(usize,usize)>,
}

impl ClothSimulation {
    pub(super) fn new(s:&SculptSurface,area:ClothArea,collisions:bool)->Self {
        let init:Vec<_>=s.positions.iter().copied().map(Vec3::from).collect();
        let n=init.len();
        let deform=matches!(area,ClothArea::Filter{scale:true}|ClothArea::Target) ||
            matches!(area,ClothArea::Brush(b) if matches!(b.mode,2|7));
        let soft=matches!(area,ClothArea::Brush(b) if b.softbody>0.);
        Self{
            pos:init.clone(),previous:init.clone(),last_iteration:if collisions{init.clone()}else{Vec::new()},
            target:if deform{init.clone()}else{Vec::new()},influence:if deform{vec![1.;n]}else{Vec::new()},
            force:vec![Vec3::ZERO;n],length:if matches!(area,ClothArea::Filter{..}) ||
                matches!(area,ClothArea::Brush(b) if b.mode==6){vec![0.;n]}else{Vec::new()},
            softbody:if soft{init.clone()}else{Vec::new()},init,factors:vec![0.;n],
            prepared:vec![false;n],prepared_rows:Vec::new(),
            links:s.make_visible_neighbors(),constraints:Vec::new(),leaves:leaf_order(s),
            active:Vec::new(),seen:HashSet::new(),
        }
    }

    pub(super) fn select(&mut self,s:&SculptSurface,area:ClothArea,center:Vec3,brush_center:Vec3,
        radius:f32,initial:f32,query:Option<(Vec3,f32,Option<Vec3>)>,activate:bool,falloff:&impl Fn(f32)->f32) {
        self.active.clear();
        self.seen.clear();
        for (node,leaf) in self.leaves.iter_mut().enumerate() {
            leaf.active=false;
            let b=leaf.bounds;
            if query.is_some_and(|(point,r,tube)|{
                if let Some(view)=tube {
                    let half=(b.max-b.min)*0.5;
                    super::project_plane(b.min+half-point,view).length()>half.length()+r
                }else{point.distance_squared(point.clamp(b.min,b.max))>r*r}
            }) {continue;}
            if activate {
                leaf.active=true;
                self.active.extend_from_slice(&leaf.vertices);
            }
            if leaf.sealed{continue;}
            leaf.sealed=activate || matches!(area,ClothArea::Filter{..});
            for &v in &leaf.vertices {
                if s.hidden[v]!=0{continue;}
                let d=self.init[v].distance_squared(center);
                let structural=!matches!(area,ClothArea::Brush(p) if p.area==0 && d>=(initial+initial*p.limit).powi(2));
                let add=|constraints:&mut Vec<Constraint>,kind,rest,strength| {
                    if strength!=0.{constraints.push(Constraint{node,vertex:v,kind,rest,strength});}
                };
                if structural {
                    if !self.softbody.is_empty(){add(&mut self.constraints,ConstraintKind::Softbody,0.,1.);}
                    let ns=self.links.get(v);
                    let mut length=|a:usize,b:usize|{
                        if a!=b && self.seen.insert((a.min(b),a.max(b))){
                            self.constraints.push(Constraint{node,vertex:a,kind:ConstraintKind::Length(b),
                                rest:self.init[a].distance(self.init[b]),strength:1.});
                        }
                    };
                    for &w in ns{length(v,w);}
                    for (i,&a) in ns.iter().enumerate(){for &b in &ns[i+1..]{length(a,b);}}
                }
                let t=match area {
                    ClothArea::Brush(p) if p.mode==2 && p.planar=>0.1,
                    ClothArea::Brush(p) if p.mode==2 && d<initial*initial=>0.1*falloff(d.sqrt()/radius),
                    ClothArea::Brush(p) if p.mode==7=>0.35,
                    ClothArea::Filter{scale:true}|ClothArea::Target=>0.01,
                    _=>0.,
                };
                add(&mut self.constraints,ConstraintKind::Target,0.,t);
                if let ClothArea::Brush(p)=area && p.pin && p.area!=2 {
                    add(&mut self.constraints,ConstraintKind::Pin,0.,1.-p.simulation_factor(initial,brush_center,self.init[v]));
                }
            }
        }
    }

    pub(super) fn vertices(&self)->&[usize] {&self.active}

    pub(super) fn apply_targets(&mut self,rows:&[(usize,[f32;3])]) {
        for &(v,p) in rows {self.target[v]=p.into();}
    }

    pub(super) fn step(&mut self,s:&SculptSurface,physics:(f32,f32,f32),unlocked:Vec3,collisions:Option<&ClothCollisions>,
        factor:impl Fn(usize,Vec3)->(f32,f32,f32),rows:&mut Vec<(usize,[f32;3])>) {
        let (mass,damping,plasticity)=physics;
        let inverse_mass=if mass>0.{mass.recip()}else{0.};
        let mut prepare=|v:usize|{
            if !std::mem::replace(&mut self.prepared[v],true) {
                self.prepared_rows.push(v);
                self.pos[v]=s.positions[v].into();
                self.factors[v]=factor(v,self.init[v]).0;
            }
        };
        for &v in &self.active {prepare(v);}
        for constraint in &self.constraints {
            if !self.leaves[constraint.node].active {continue;}
            prepare(constraint.vertex);
            if let ConstraintKind::Length(v)=constraint.kind {prepare(v);}
        }
        for v in self.prepared_rows.drain(..) {self.prepared[v]=false;}
        for _ in 0..5 {
            for constraint in &self.constraints {
                if !self.leaves[constraint.node].active {continue;}
                let a=constraint.vertex;
                let position=|v:usize|self.pos[v];
                let (b,end,weight)=match constraint.kind {
                    ConstraintKind::Length(b)=>(b,position(b),1.),
                    ConstraintKind::Target=>(a,self.target[a],self.influence[a]),
                    ConstraintKind::Softbody=>(a,self.softbody[a],1.),
                    ConstraintKind::Pin=>(a,self.init[a],1.),
                };
                let offset=end-position(a);
                let current=offset.length();
                let rest=constraint.rest+self.length.get(a).copied().unwrap_or(0.)*0.5+
                    self.length.get(b).copied().unwrap_or(0.)*0.5;
                let change=offset*0.6*(if current>0.{1.-rest/current}else{1.})*0.5;
                if matches!(constraint.kind,ConstraintKind::Softbody){
                    self.pos[a]+=change*(self.factors[a]*constraint.strength*plasticity);
                    self.softbody[a]-=change*self.factors[a]*constraint.strength*(1.-plasticity);
                }else{
                    self.pos[a]+=change*self.factors[a]*constraint.strength*weight;
                    if a!=b{self.pos[b]-=change*self.factors[b]*constraint.strength*weight;}
                }
            }
        }
        rows.clear();
        for &v in &self.active {
            let p=self.pos[v];
            let (_,motion,falloff)=factor(v,self.init[v]);
            let acceleration=self.force[v]*inverse_mass;
            let velocity=(p-self.previous[v])*(motion*(1.-damping)*falloff);
            let mut q=p+acceleration*motion*0.01+velocity;
            self.previous[v]=p;
            self.force[v]=Vec3::ZERO;
            if let Some(collisions)=collisions {
                q=collisions.solve(self.last_iteration[v],q);
                self.last_iteration[v]=q;
            }
            let original=Vec3::from(s.positions[v]);
            let p=(original+(q-original)*unlocked).to_array();
            if p!=s.positions[v]{rows.push((v,p));}
        }
    }
}

impl SculptSurface {
    pub fn set_face_materials(&mut self,materials:Vec<i32>){self.face_materials=materials;}

    pub fn cloth_filter(&mut self,s:&ClothFilterSettings<'_>,steps:&[f32])->Vec<super::SculptPositionChange> {
        if steps.is_empty(){return Vec::new();}
        let area=ClothArea::Filter{scale:matches!(s.mode,ClothFilter::Scale)};
        let mut sim=ClothSimulation::new(self,area,s.collisions.is_some());
        sim.select(self,area,Vec3::ZERO,Vec3::ZERO,1.,1.,None,true,&|_|1.);
        let mask:Vec<_>=self.hidden.iter().enumerate().map(|(v,&hidden)|
            if hidden!=0 {0.}else{1.-self.mask.get(v).copied().unwrap_or(0.)}).collect();
        let factors:Vec<_>=mask.iter().enumerate().map(|(v,&f)|f*s.automask.get(v).copied().unwrap_or(1.)).collect();
        let force:Vec<_>=factors.iter().enumerate().map(|(v,&f)|{
            let Some(set)=s.face_set else{return f;};
            if self.incident_faces(v).any(|i|s.face_sets.get(i)==Some(&set)){f}else{0.}
        }).collect();
        let inverse=s.axis_space.inverse();
        let gravity=inverse*if s.view_gravity{-Vec3::Y}else{-Vec3::Z};
        let pinch=s.start_vertex.map_or(Vec3::ZERO,|v|sim.init[v]);
        let mut rows=Vec::new();
        let active=sim.active.clone();
        for &strength in steps {
            for &v in &active {
                let f=force[v]*strength;
                sim.force[v]=s.gravity*strength+match s.mode {
                    ClothFilter::Gravity=>gravity*f,
                    ClothFilter::Inflate=>self.normal(v,false)*f,
                    ClothFilter::Pinch=>(pinch-self.position(v,false)).normalize_or_zero()*f,
                    ClothFilter::Expand=>{sim.length[v]+=f*0.01;Vec3::ZERO}
                    ClothFilter::Scale=>{
                        let p=sim.init[v];
                        sim.target[v]=p+inverse*((s.axis_space*(p*f))*s.axis);
                        Vec3::ZERO
                    }
                };
            }
            sim.step(self,(s.mass,s.damping,0.),s.unlocked,s.collisions,|v,_|(factors[v],mask[v],1.),&mut rows);
            self.apply_dab(&rows,true);
        }
        self.refit(false);
        std::mem::take(&mut self.original).into_iter().filter_map(|(v,before)|{
            let after=self.positions[v];
            (after!=before).then_some(super::SculptPositionChange{vertex:v,before,after})
        }).collect()
    }
}
