use super::{BrushKind,SculptSurface,nearest_point,mirror_axes};
use crate::mesh::{Faces,Groups,boundary_mask,visible_neighbors};
use glam::Vec3;
use std::collections::{HashMap,HashSet};

#[derive(Default)]
pub struct StrokeAutomask {
    pub flags:i64,
    pub steps:usize,
    pub brush_normal:[f32;2],
    pub view_normal:[f32;2],
    pub cavity_steps:usize,
    pub cavity_strength:f32,
    pub cavity_curve:Option<Box<dyn Fn(f32)->f32+Send+Sync>>,
    pub view_eye:Option<Vec3>,
    pub sets:Vec<i32>,
}

pub(super) struct AutoMask {
    boundary:Vec<f32>,
    face_boundary:Vec<f32>,
    topology:Topology,
    active_set:Option<i32>,
    orig_normal:Vec3,
    cavity:Vec<f32>,
    leaves:Vec<super::filter_cloth::MeshLeaf>,
    occlusion:Vec<u8>,
    cavity_links:Option<Groups>,
    queue:Vec<(usize,usize)>,
    seen:HashSet<usize>,
}

enum Topology { Off, Limited(Vec<bool>), Islands(Vec<usize>,[usize;8]) }

impl AutoMask {
    pub fn new(surface:&SculptSurface,settings:&StrokeAutomask,active:usize,face:usize,symmetry:usize,tube:bool,kind:BrushKind,radius:f32) -> Self {
        let n=surface.positions.len();
        let show_edges=settings.flags&4!=0;
        let show_sets=settings.flags&8!=0 && !settings.sets.is_empty();
        let needs_cavity=settings.flags&48!=0;
        let use_topology=settings.flags&1!=0;
        let faces=Faces{offsets:&surface.offsets,verts:&surface.corners};
        let hidden:Vec<_>=if show_edges || show_sets || needs_cavity || use_topology {
            surface.rays.face_triangles.windows(2).map(|w|i32::from(w[0]==w[1])).collect()
        }else{Vec::new()};
        let mut boundary=Vec::new();
        let mut face_boundary=Vec::new();
        let steps=settings.steps.max(1);
        if show_edges {
            boundary.resize(n,0.);
            let edges=surface.edges.iter().enumerate().map(|(i,&[a,b])|((a.min(b),a.max(b)),i as i32)).collect::<HashMap<_,_>>();
            let mut corners=Vec::with_capacity(surface.corners.len());
            for f in 0..faces.len() {
                let verts=faces.vertices(f);
                corners.extend(verts.iter().zip(verts.iter().cycle().skip(1)).filter_map(|(&a,&b)|edges.get(&(a.min(b),a.max(b))).copied()));
            }
            boundary_mask(Faces{..faces},&surface.edges,&corners,&hidden,None,true,steps,&mut boundary);
        }
        if show_sets {
            face_boundary.resize(n,0.);
            let remapped;
            let sets=if surface.face_sources.is_empty(){&settings.sets}else{
                remapped=surface.face_sources.iter().map(|&f|settings.sets.get(f).copied().unwrap_or(0)).collect::<Vec<_>>();
                &remapped
            };
            boundary_mask(Faces{..faces},&[],&[],&hidden,Some(sets),false,steps,&mut face_boundary);
        }
        let constrained=!tube && matches!(kind,BrushKind::Grab|BrushKind::Thumb|BrushKind::Rotate);
        let mut links=(use_topology || needs_cavity).then(||visible_neighbors(&faces,n,&hidden));
        let topology=if !use_topology {Topology::Off}else{
            let origin=surface.position(active,false);
            let mut seeds=[usize::MAX;8];
            seeds[0]=active;
            let cap=if constrained{radius*radius}else{f32::MAX};
            for (id,seed) in seeds.iter_mut().enumerate().take(symmetry+1).skip(1) {
                if id&!symmetry!=0{continue;}
                let p=origin*mirror_axes(id);
                let mut best=cap;
                nearest_point(&surface.index,0,p,&mut best,&mut|v,best|{
                    let d=p.distance_squared(surface.position(v,false));
                    if surface.hidden[v]==0 && d<*best {*best=d;*seed=v;}
                });
            }
            let links=links.as_ref().unwrap();
            let mut queue=Vec::new();
            if constrained || ((show_edges||show_sets) && steps>1) {
                let mut factors=vec![false;n];
                queue.extend(seeds.iter().copied().filter(|&v|v!=usize::MAX));
                let mut i=0;
                while i<queue.len() {
                    let v=queue[i];i+=1;
                    for &w in links.get(v) {
                        if factors[w] || surface.hidden[w]!=0{continue;}
                        factors[v]=true;factors[w]=true;
                        if !constrained || (0..=symmetry).filter(|&id|id&!symmetry==0)
                            .any(|id|surface.position(w,false).distance_squared(origin*mirror_axes(id))<cap){queue.push(w);}
                    }
                }
                Topology::Limited(factors)
            }else{
                let mut island=vec![usize::MAX;n];
                for root in 0..n {
                    if island[root]!=usize::MAX{continue;}
                    island[root]=root;
                    queue.clear();queue.push(root);
                    let mut i=0;
                    while i<queue.len(){
                        let v=queue[i];i+=1;
                        for &w in links.get(v){if island[w]==usize::MAX{island[w]=root;queue.push(w);}}
                    }
                }
                let initial=seeds.map(|v|island.get(v).copied().unwrap_or(usize::MAX));
                Topology::Islands(island,initial)
            }
        };
        let active_set=settings.sets.get(surface.face_sources.get(face).copied().unwrap_or(face)).copied().filter(|&i|i>0);
        AutoMask{boundary,face_boundary,topology,active_set,
            orig_normal:if settings.flags&256!=0{surface.normal(active,false)}else{Vec3::ZERO},
            cavity:if needs_cavity{vec![f32::NAN;n]}else{Vec::new()},cavity_links:if needs_cavity{links.take()}else{None},
            leaves:Vec::new(),
            occlusion:if settings.flags&1536==1536{vec![0;n]}else{Vec::new()},
            queue:Vec::new(),seen:HashSet::new()}
    }

    pub fn prepare_leaves(&mut self,surface:&SculptSurface,settings:&StrokeAutomask,
        query:Option<(Vec3,f32,Option<Vec3>)>,cached_normals:bool) {
        if self.cavity_links.is_none(){return;}
        let mut leaves=std::mem::take(&mut self.leaves);
        if leaves.is_empty(){leaves=super::filter_cloth::leaf_order(surface);}
        for leaf in &mut leaves {
            if leaf.sealed || query.is_some_and(|(center,radius,tube)|!leaf.bounds.intersects(center,radius,tube)){
                continue;
            }
            leaf.sealed=true;
            for &v in &leaf.vertices {self.prepare_cavity(surface,settings,v,cached_normals);}
        }
        self.leaves=leaves;
    }

    pub fn prepare(&mut self,surface:&SculptSurface,settings:&StrokeAutomask,view:Vec3,
        candidates:impl Iterator<Item=usize>,cached_normals:bool){
        if self.cavity_links.is_none() && self.occlusion.is_empty(){return;}
        for v in candidates {
            if self.occlusion.get(v)==Some(&0) {
                let p=surface.position(v,true);
                let toward=settings.view_eye.map_or(view,|eye|(eye-p).normalize_or_zero());
                let origin=p+toward*0.002;
                let distance=settings.view_eye.map_or(f32::MAX,|eye|eye.distance(origin));
                let hidden=toward!=Vec3::ZERO && surface.rays.raycast(
                    &surface.positions,origin,toward,distance,Some(&surface.original),|_|true,
                ).is_some();
                self.occlusion[v]=if hidden{2}else{1};
            }
            self.prepare_cavity(surface,settings,v,cached_normals);
        }
    }

    fn prepare_cavity(&mut self,surface:&SculptSurface,settings:&StrokeAutomask,v:usize,cached_normals:bool){
        let Some(links)=&self.cavity_links else{return;};
        if !self.cavity[v].is_nan(){return;}
        let limit=settings.cavity_steps+1;
        self.queue.clear();self.seen.clear();
        self.queue.push((v,0));self.seen.insert(v);
        let start=surface.position(v,false);
        let (mut all,mut inner,mut normal,mut inner_count,mut dist)=(Vec3::ZERO,Vec3::ZERO,Vec3::ZERO,0,0.);
        let mut i=0;
        while i<self.queue.len() {
            let (w,depth)=self.queue[i];i+=1;
            let p=surface.position(w,false);
            all+=p;dist+=p.distance(start);
            if depth<limit {
                inner+=p;normal+=surface.normal(w,cached_normals);inner_count+=1;
                for &x in links.get(w) {if self.seen.insert(x){self.queue.push((x,depth+1));}}
            }
        }
        let count=self.queue.len() as f32;
        let normal=normal.try_normalize().unwrap_or_else(||surface.normal(v,cached_normals));
        let curvature=if dist==0.{0.}else{(all/count-inner/inner_count as f32).dot(normal)/(dist/count)};
        let factor=(curvature.abs()*settings.cavity_strength*50.*curvature.signum()*0.5+0.5).clamp(0.,1.);
        let inverted=settings.flags&32!=0;
        let raw=if inverted{1.-factor}else{factor};
        self.cavity[v]=settings.cavity_curve.as_ref().map_or(raw,|curve|{
            if inverted {1.-curve(1.-raw)} else {curve(raw)}
        });
    }

    pub fn factor(&self,surface:&SculptSurface,settings:&StrokeAutomask,v:usize,kind:BrushKind,mirror:Vec3,rotation:glam::Quat,view:Vec3)->f32 {
        if self.occlusion.get(v)==Some(&2){return 0.;}
        let sym=usize::from(mirror.x<0.) | (usize::from(mirror.y<0.)<<1) | (usize::from(mirror.z<0.)<<2);
        match &self.topology {
            Topology::Off=>{},
            Topology::Limited(factors) if !factors[v]=>return 0.,
            Topology::Islands(ids,seeds) if ids[v]!=seeds[sym]=>return 0.,
            _=>{},
        }
        let incident=surface.incident_faces(v);
        let face_set=|f|settings.sets.get(surface.face_sources.get(f).copied().unwrap_or(f)).copied().unwrap_or(0);
        if settings.flags&2!=0 && let Some(set)=self.active_set &&
            !incident.clone().any(|f|face_set(f)==set){return 0.;}
        let boundary=1.-self.boundary.get(v).copied().unwrap_or(0.);
        let paint_same=matches!(kind,BrushKind::FaceSet(id) if settings.steps==1 &&
            (self.active_set.is_none() || incident.map(face_set).max()==Some(id)));
        let mut factor=boundary*if paint_same{1.}else{1.-self.face_boundary.get(v).copied().unwrap_or(0.)};
        if settings.flags&768!=0 {
            let normal=surface.normal(v,true);
            if settings.flags&256!=0 {
                let [limit,falloff]=settings.brush_normal;
                let range=std::f32::consts::PI*0.5*falloff;
                factor*=normal_factor(normal,rotation*(self.orig_normal*mirror),limit-range,limit+range);
            }
            if settings.flags&512!=0 {
                let [limit,falloff]=settings.view_normal;
                factor*=normal_factor(normal,view,limit,limit+std::f32::consts::PI*falloff);
            }
        }
        factor*self.cavity.get(v).copied().filter(|f|!f.is_nan()).unwrap_or(1.)
    }
}

impl SculptSurface {
    pub fn filter_automask(&self,settings:&StrokeAutomask,hit:Option<(usize,usize)>,view:Vec3)->Vec<f32>{
        if self.positions.is_empty(){return Vec::new();}
        let (v,face)=hit.unwrap_or((0,usize::MAX));
        let mut auto=AutoMask::new(self,settings,v,face,0,false,BrushKind::Draw,f32::MAX);
        auto.prepare(self,settings,view,(0..self.positions.len()).filter(|&v|self.hidden[v]==0 && self.mask.get(v).copied().unwrap_or(0.)<1.),false);
        (0..self.positions.len()).map(|v|auto.factor(self,settings,v,BrushKind::Draw,Vec3::ONE,glam::Quat::IDENTITY,view)).collect()
    }
}

fn normal_factor(a:Vec3,b:Vec3,lower:f32,upper:f32)->f32 {
    let angle=a.dot(b).clamp(-1.,1.).acos();
    if angle>lower && angle<upper {
        let t=1.-(angle-lower)/(upper-lower);
        t*t*(3.-2.*t)
    }else if angle>upper {0.}else{1.}
}
