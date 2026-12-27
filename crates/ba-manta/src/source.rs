use glam::Vec3;
use crate::grid::{Grid, fill};

const EMISSION_BLOCK:usize=256;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Behavior { Inflow, Outflow, Geometry, Obstacle, Guide }

pub struct Source {
    pub behavior: Behavior,
    pub distance: Vec<f32>,
    pub(crate) outflow_bounds:Option<([usize;3],[usize;3])>,
    pub velocity:[f32;3],
    velocity_samples:Vec<[f32;3]>,
    emission_samples:Vec<f32>,
    emission_blocks:Vec<usize>,
    emission_index_dirty:bool,
    raster_tris:Vec<Tri>,
    raster_nodes:Vec<Tree>,
    pub density: f32,
    pub heat:f32,
    pub color:[f32;3],
    pub fuel: f32,
    pub absolute: bool,
    pub volume_density: f32,
    pub surface_distance: f32,
    pub guide_mode: i32,
}

impl Source {
    pub fn new(behavior: Behavior) -> Self {
        Self{behavior,density:0.,heat:0.,color:[0.7;3],fuel:0.,distance:Vec::new(),outflow_bounds:None,velocity:[0.;3],velocity_samples:Vec::new(),emission_samples:Vec::new(),emission_blocks:Vec::new(),emission_index_dirty:false,raster_tris:Vec::new(),raster_nodes:Vec::new(),absolute:true,volume_density:0.,surface_distance:0.,guide_mode:2}
    }

    fn bounds_in_grid(dims:[usize;3],lo:Vec3,hi:Vec3)->Option<([usize;3],[usize;3])> {
        let clamp=|p:Vec3|std::array::from_fn(|a|(p[a] as usize).min(dims[a]));
        let (lo,hi)=(clamp(lo),clamp(hi));
        (0..3).all(|a|lo[a]<hi[a]).then_some((lo,hi))
    }

    pub(crate) fn velocity_at(&self,i:usize)->[f32;3] {
        self.velocity_samples.get(i).copied().unwrap_or(self.velocity)
    }

    pub(crate) fn has_sampled_velocity(&self)->bool {!self.velocity_samples.is_empty()}

    pub(crate) fn emission_at(&self,i:usize)->f32 {
        self.emission_samples.get(i).copied().unwrap_or(0.)
    }

    pub(crate) fn occupied_emission(&self)->impl Iterator<Item=(usize,f32)>+'_ {
        let (blocks,dense):(&[usize],&[f32])=if self.emission_index_dirty {
            (&[],&self.emission_samples)
        } else {(&self.emission_blocks,&[])};
        blocks.iter().flat_map(|&begin|{
            let end=(begin+EMISSION_BLOCK).min(self.emission_samples.len());
            self.emission_samples[begin..end].iter().copied().enumerate().map(move |(i,value)|(begin+i,value))
        }).chain(dense.iter().copied().enumerate()).filter(|&(_,value)|value!=0.)
    }

    fn index_emission(&mut self) {
        self.emission_index_dirty=false;
        self.emission_blocks.clear();
        self.emission_blocks.extend(self.emission_samples.chunks(EMISSION_BLOCK).enumerate()
            .filter(|(_,block)|block.iter().any(|&value|value!=0.))
            .map(|(i,_)|i*EMISSION_BLOCK));
    }

    pub fn copy_region(&mut self,src:&Self,storage:[usize;3],start:[usize;3],dims:[usize;3])->Option<()> {
        let old=Grid::new(storage)?;
        let new=Grid::new(dims)?;
        let offset=start.map(|n|n as i64);
        self.behavior=src.behavior;
        self.outflow_bounds=src.outflow_bounds.map(|(lo,hi)|{
            let local=|p:[usize;3]|std::array::from_fn(|a|p[a].saturating_sub(start[a]).min(dims[a]));
            (local(lo),local(hi))
        });
        self.velocity=src.velocity;
        self.density=src.density;
        self.heat=src.heat;
        self.color=src.color;
        self.fuel=src.fuel;
        self.absolute=src.absolute;
        self.volume_density=src.volume_density;
        self.surface_distance=src.surface_distance;
        self.guide_mode=src.guide_mode;
        fn column<T:Copy>(dst:&mut Vec<T>,src:&[T],old:Grid,new:Grid,offset:[i64;3],empty:T) {
            if src.len()!=old.len {dst.clear();return;}
            dst.resize(new.len,empty);
            crate::grid::copy_overlap(old,src,new,dst,offset);
        }
        column(&mut self.distance,&src.distance,old,new,offset,9999.);
        column(&mut self.emission_samples,&src.emission_samples,old,new,offset,0.);
        column(&mut self.velocity_samples,&src.velocity_samples,old,new,offset,[0.;3]);
        self.index_emission();
        Some(())
    }

    pub fn clear_samples(&mut self) {
        self.outflow_bounds=None;
        self.distance.clear();
        self.emission_samples.clear();
        self.emission_blocks.clear();
        self.velocity_samples.clear();
    }

    pub fn accumulate_sample(&mut self,sample:&Source,weight:f32) {
        if let Some((lo,hi))=sample.outflow_bounds {
            self.outflow_bounds=Some(self.outflow_bounds.map_or((lo,hi),|(a,b)|{
                (std::array::from_fn(|i|a[i].min(lo[i])),std::array::from_fn(|i|b[i].max(hi[i])))
            }));
        }
        if sample.distance.is_empty(){return;}
        self.distance.resize(sample.distance.len(),9999.);
        for (out,&d) in self.distance.iter_mut().zip(&sample.distance) {*out=out.min(d);}
        if !sample.emission_samples.is_empty() {
            self.emission_index_dirty=true;
            self.emission_samples.resize(sample.distance.len(),0.);
            for (out,&value) in self.emission_samples.iter_mut().zip(&sample.emission_samples) {
                *out=if sample.absolute {out.max(value)}else{*out+weight*value};
            }
        }
        if !sample.velocity_samples.is_empty() {
            self.velocity_samples.resize(sample.distance.len(),[0.;3]);
            for (out,&v) in self.velocity_samples.iter_mut().zip(&sample.velocity_samples) {
                for (out,v) in out.iter_mut().zip(v) {
                    *out=if v>0. {(*out+v).min(out.max(v))}else{(*out+v).max(out.min(v))};
                }
            }
        }
    }

    pub fn swap_samples(&mut self,other:&mut Source) {
        std::mem::swap(&mut self.outflow_bounds,&mut other.outflow_bounds);
        std::mem::swap(&mut self.distance,&mut other.distance);
        std::mem::swap(&mut self.emission_samples,&mut other.emission_samples);
        std::mem::swap(&mut self.velocity_samples,&mut other.velocity_samples);
        std::mem::swap(&mut self.emission_blocks,&mut other.emission_blocks);
        std::mem::swap(&mut self.emission_index_dirty,&mut other.emission_index_dirty);
        if self.emission_index_dirty {self.index_emission();}
    }

    pub fn rasterize_particles(&mut self,dims:[usize;3],particles:impl IntoIterator<Item=([f32;3],[f32;3])>,radius:Option<f32>,velocity:bool)->bool {
        let Some(g)=Grid::new(dims)else{return false;};
        if self.behavior==Behavior::Outflow {
            self.clear_samples();
            let (lo,hi)=particles.into_iter().map(|(p,_)|Vec3::from_array(p)).filter(|p|p.is_finite())
                .fold((Vec3::splat(f32::INFINITY),Vec3::splat(f32::NEG_INFINITY)),|(lo,hi),p|(lo.min(p),hi.max(p)));
            let pad=Vec3::splat(radius.map_or(1.,|r|(r.max(0.)+0.5).ceil()));
            self.outflow_bounds=Self::bounds_in_grid(dims,lo.floor()-pad,hi.ceil()+pad);
            return true;
        }
        self.outflow_bounds=None;
        self.distance.resize(g.len,9999.);
        self.distance.fill(9999.);
        self.emission_samples.resize(g.len,0.);
        self.emission_samples.fill(0.);
        if velocity {
            self.velocity_samples.resize(g.len,[0.;3]);
            self.velocity_samples.fill([0.;3]);
        }else{self.velocity_samples.clear();}
        for (p,v) in particles {
            let p=Vec3::from_array(p);
            if !p.is_finite(){continue;}
            if let Some(r)=radius {
                let r=r.max(0.);
                let outer=r+0.5;
                let lo=(p-Vec3::splat(outer+0.5)).ceil().max(Vec3::ZERO).to_array().map(|x|x as usize);
                let hi=(p+Vec3::splat(outer-0.5)).floor().to_array().map(|x|(x as isize).saturating_add(1).max(0) as usize);
                for z in lo[2]..hi[2].min(dims[2]) {for y in lo[1]..hi[1].min(dims[1]) {for x in lo[0]..hi[0].min(dims[0]) {
                    let i=g.index([x,y,z]);
                    let d=(p-g.cell(i)).length_squared();
                    if d>=outer*outer || d>=self.distance[i] {continue;}
                    self.distance[i]=d;
                    self.emission_samples[i]=1.-2.*(d.sqrt()-r).max(0.);
                    if velocity {self.velocity_samples[i]=v;}
                }}}
            }else if let Some(i)=g.containing(p) {
                self.emission_samples[i]=1.;
                if velocity {for (dst,v) in self.velocity_samples[i].iter_mut().zip(v) {*dst+=v;}}
            }
        }
        // Particle emission marks an influence, not a liquid/obstacle level set.
        self.distance.fill(9999.);
        self.index_emission();
        true
    }

    pub fn rasterize(&mut self,dims:[usize;3],mesh:RasterMesh<'_>)->bool {
        let Some(grid)=Grid::new(dims) else{return false;};
        let n=mesh.vertices.len();
        if mesh.velocity.is_some_and(|v|v.len()!=n) || mesh.normals.is_some_and(|v|v.len()!=n) || mesh.weights.is_some_and(|v|v.len()!=n) {return false;}
        let tris=&mut self.raster_tris;
        tris.clear();
        tris.reserve(mesh.triangles.len());
        for (face,&ids) in mesh.triangles.iter().enumerate() {
            let [a,b,c]=ids;
            let Some((&a,&b,&c))=mesh.vertices.get(a).zip(mesh.vertices.get(b)).zip(mesh.vertices.get(c)).map(|((a,b),c)|(a,b,c)) else{return false;};
            let [a,b,c]=[a,b,c].map(Vec3::from_array);
            if a.is_finite() && b.is_finite() && c.is_finite() && (b-a).cross(c-a).length_squared()>1e-16 {
                tris.push(Tri{a,b,c,min:a.min(b).min(c),max:a.max(b).max(c),ids,face});
            }
        }
        self.distance.resize(grid.len,9999.);
        if tris.is_empty(){self.outflow_bounds=None;self.distance.fill(9999.);self.emission_samples.clear();self.emission_blocks.clear();self.velocity_samples.clear();return true;}
        let nodes=&mut self.raster_nodes;
        nodes.clear();
        build(tris,0,nodes);
        let tris=tris.as_slice();
        let nodes=nodes.as_slice();
        let width=self.surface_distance;
        let rays = RAYS.map(SourceRay::new);
        let threshold=(1.732f32*1.732+width).max(0.).sqrt();
        let pad=Vec3::splat(6.);
        let bounds=(nodes[0].min.floor()-pad,nodes[0].max.ceil()+pad);
        self.outflow_bounds=if self.behavior==Behavior::Outflow {Self::bounds_in_grid(dims,bounds.0,bounds.1)}else{None};
        let point=|i|{
            let p=grid.cell(i);
            (p.cmpge(bounds.0).all() && p.cmplt(bounds.1).all()).then_some(p)
        };
        let distances=|p:Vec3,sample:&mut Nearest|{
            if mesh.shell {
                query(&nodes,&tris,0,p,sample);
                if sample.square<=threshold*threshold {-sample.square.sqrt()}else{9999.}
            }else{
                let mut distance: f32=9999.;
                let mut missed=false;
                let mut all_inward=true;
                for direction in &rays {
                    let hit=ray(nodes,tris,p,direction,9999.);
                    if let Some((d,outward))=hit {
                        distance=distance.min(d);
                        all_inward&=!outward;
                    }else{missed=true;}
                }
                let d=if missed || all_inward {distance}else{-distance};
                (d-width).clamp(-9999.,9999.)
            }
        };
        if mesh.gas_emission || mesh.velocity.is_some() {
            // Store the nearest triangle only while its attributes are needed.
            // Query once per cell, then write directly to the three raster columns.
            if mesh.gas_emission {self.emission_samples.resize(grid.len,0.);}else{self.emission_samples.clear();}
            if mesh.velocity.is_some() {self.velocity_samples.resize(grid.len,[0.;3]);}else{self.velocity_samples.clear();}
            let volume=self.volume_density;
            let emission=|p:Vec3,sample:Nearest,mask:&dyn Fn([f32;3],usize,[f32;3])->f32|{
                let d=sample.square.sqrt();
                let surface=if d<1.732 && width>0. {(1.-d/width).max(0.).sqrt()}else{0.};
                let surface=if let Some(weights)=mesh.weights {
                    let mask=interpolate(sample,tris[sample.face],|j|weights[j]);
                    surface*mask
                }else{surface};
                let inside=volume!=0. && ray(nodes,tris,p,&rays[0],9999.).is_some_and(|(_,outward)|outward)
                    && ray(nodes,tris,p,&rays[3],9999.).is_some();
                let surface=if surface>0. {surface*mask(p.to_array(),tris[sample.face].face,sample.bary)}else{0.};
                surface.max(if inside {volume}else{0.})
            };
            let velocity=|sample:Nearest,e:f32|{
                if sample.square>=1.732f32.powi(2) || (mesh.gas_emission && e==0.) {return [0.;3];}
                let tri=tris[sample.face];
                let motion=interpolate(sample,tri,|j|Vec3::from_array(mesh.velocity.unwrap()[j]));
                let outward=mesh.normals.map_or(Vec3::ZERO,|n|interpolate(sample,tri,|j|Vec3::from_array(n[j])).normalize_or_zero());
                (Vec3::from_array(self.velocity)+motion+outward*mesh.normal_velocity).to_array()
            };
            let write=|i,dst:&mut f32,e:Option<&mut f32>,v:Option<&mut[f32;3]>,mask:&dyn Fn([f32;3],usize,[f32;3])->f32|{
                let (distance,strength,motion)=point(i).map_or((9999.,0.,[0.;3]),|p|{
                    let mut sample=Nearest{square:36_f32.max(threshold*threshold+1.),face:0,bary:[1.,0.,0.]};
                    if !mesh.shell {query(&nodes,&tris,0,p,&mut sample);}
                    let d=distances(p,&mut sample);
                    let m=if mesh.gas_emission {emission(p,sample,mask)}else{0.};
                    (d,m,if v.is_some(){velocity(sample,m)}else{[0.;3]})
                });
                *dst=distance;
                if let Some(e)=e {*e=strength;}
                if let Some(v)=v {*v=motion;}
            };
            use rayon::prelude::*;
            let attr=(mesh.gas_emission,mesh.velocity.is_some());
            let constant=|_,_,_|1.;
            if grid.len<65_536 || mesh.texture.is_some() {
                let mask=mesh.texture.unwrap_or(&constant);
                for (i,d) in self.distance.iter_mut().enumerate() {
                    write(i,d,self.emission_samples.get_mut(i),self.velocity_samples.get_mut(i),mask);
                }
            }else{match attr {
                (true,true)=>self.distance.par_iter_mut().zip(&mut self.emission_samples).zip(&mut self.velocity_samples).enumerate().for_each(|(i,((d,e),v))|write(i,d,Some(e),Some(v),&constant)),
                (true,false)=>self.distance.par_iter_mut().zip(&mut self.emission_samples).enumerate().for_each(|(i,(d,e))|write(i,d,Some(e),None,&constant)),
                (false,true)=>self.distance.par_iter_mut().zip(&mut self.velocity_samples).enumerate().for_each(|(i,(d,v))|write(i,d,None,Some(v),&constant)),
                (false,false)=>unreachable!(),
            }}
        }else{
            self.emission_samples.clear();
            self.velocity_samples.clear();
            fill(&mut self.distance,|i|point(i).map_or(9999.,|p|{
                let mut nearest=Nearest{square:threshold*threshold+1.,face:0,bary:[1.,0.,0.]};
                distances(p,&mut nearest)
            }));
        }
        self.index_emission();
        true
    }
}

pub struct RasterMesh<'a> {
    pub vertices:&'a[[f32;3]],
    pub triangles:&'a[[usize;3]],
    pub velocity:Option<&'a[[f32;3]]>,
    pub normals:Option<&'a[[f32;3]]>,
    pub weights:Option<&'a[f32]>,
    pub texture:Option<&'a dyn Fn([f32;3],usize,[f32;3])->f32>,
    pub normal_velocity:f32,
    pub gas_emission:bool,
    pub shell:bool,
}

fn interpolate<T>(s:Nearest,t:Tri,v:impl Fn(usize)->T)->T where T:std::ops::Mul<f32,Output=T>+std::ops::Add<Output=T> {
    v(t.ids[0])*s.bary[0]+v(t.ids[1])*s.bary[1]+v(t.ids[2])*s.bary[2]
}

#[derive(Clone, Copy)]
struct Tri {a:Vec3,b:Vec3,c:Vec3,min:Vec3,max:Vec3,ids:[usize;3],face:usize}

struct Tree { min: Vec3, max: Vec3, start: usize, end: usize, child: Option<[usize; 2]> }

fn build(tris: &mut [Tri], base: usize, nodes: &mut Vec<Tree>) -> usize {
    let min = tris.iter().fold(Vec3::splat(f32::INFINITY), |m, t| m.min(t.min));
    let max = tris.iter().fold(Vec3::splat(f32::NEG_INFINITY), |m, t| m.max(t.max));
    let at = nodes.len();
    nodes.push(Tree { min, max, start: base, end: base + tris.len(), child: None });
    if tris.len() > 8 {
        let span = max - min;
        let axis = if span.x >= span.y && span.x >= span.z { 0 } else if span.y >= span.z { 1 } else { 2 };
        let mid = tris.len() / 2;
        tris.select_nth_unstable_by(mid, |a, b| (a.min[axis] + a.max[axis]).total_cmp(&(b.min[axis] + b.max[axis])));
        let (a, b) = tris.split_at_mut(mid);
        let left = build(a, base, nodes);
        let right = build(b, base + mid, nodes);
        nodes[at].child = Some([left, right]);
    }
    at
}

fn seg(p:Vec3,a:Vec3,b:Vec3)->(f32,f32) {
    let d=b-a;
    let t=((p-a).dot(d)/d.length_squared()).clamp(0.,1.);
    ((p-a-t*d).length_squared(),t)
}
fn axes(t: Tri) -> (Vec3, Vec3) { (t.b - t.a, t.c - t.a) }

fn bary(t: Tri, p: Vec3) -> Option<(f32, f32)> {
    let (ab, ac) = axes(t);
    let ap = p - t.a;
    let (aa, bb, cc) = (ab.dot(ab), ab.dot(ac), ac.dot(ac));
    let d = aa * cc - bb * bb;
    (d > f32::MIN_POSITIVE).then(|| ((cc * ap.dot(ab) - bb * ap.dot(ac)) / d, (aa * ap.dot(ac) - bb * ap.dot(ab)) / d))
}
fn distance(t:Tri,p:Vec3)->(f32,[f32;3]) {
    if let Some((u,v))=bary(t,p).filter(|&(u,v)|u>=0. && v>=0. && u+v<=1.) {
        let (ab,ac)=axes(t);
        let n=ab.cross(ac);
        let d=(p-t.a).dot(n);
        (d*d/n.length_squared(),[1.-u-v,u,v])
    }else{
        let (ab,u)=seg(p,t.a,t.b);
        let (bc,v)=seg(p,t.b,t.c);
        let (ca,w)=seg(p,t.c,t.a);
        if ab<=bc && ab<=ca {(ab,[1.-u,u,0.])}
        else if bc<=ca {(bc,[0.,1.-v,v])}
        else {(ca,[w,0.,1.-w])}
    }
}

const DIAG:f32=std::f32::consts::FRAC_1_SQRT_2;
const OCT:f32=0.577_350_26;
const RAYS:[Vec3;26]=[
    Vec3::X,Vec3::Y,Vec3::Z,Vec3::NEG_X,Vec3::NEG_Y,Vec3::NEG_Z,
    Vec3::new(DIAG,DIAG,0.),Vec3::new(DIAG,-DIAG,0.),Vec3::new(-DIAG,DIAG,0.),Vec3::new(-DIAG,-DIAG,0.),
    Vec3::new(DIAG,0.,DIAG),Vec3::new(DIAG,0.,-DIAG),Vec3::new(-DIAG,0.,DIAG),Vec3::new(-DIAG,0.,-DIAG),
    Vec3::new(0.,DIAG,DIAG),Vec3::new(0.,DIAG,-DIAG),Vec3::new(0.,-DIAG,DIAG),Vec3::new(0.,-DIAG,-DIAG),
    Vec3::new(OCT,OCT,OCT),Vec3::new(OCT,-OCT,OCT),Vec3::new(-OCT,OCT,OCT),Vec3::new(-OCT,-OCT,OCT),
    Vec3::new(OCT,OCT,-OCT),Vec3::new(OCT,-OCT,-OCT),Vec3::new(-OCT,OCT,-OCT),Vec3::new(-OCT,-OCT,-OCT),
];
struct SourceRay {
    axis: [usize;3],
    shear: [f32;2],
    inverse: Vec3,
}

impl SourceRay {
    fn new(dir:Vec3)->Self {
        let [x,y,z]=dir.abs().to_array();
        let z=if x>y {if x>z {0}else{2}}else if y>z {1}else{2};
        let mut x=(z+1)%3;
        let mut y=(x+1)%3;
        if dir[z]<0. {std::mem::swap(&mut x,&mut y);}
        let inverse=dir.recip();
        Self{axis:[x,y,z],shear:[dir[x]*inverse[z],dir[y]*inverse[z]],inverse}
    }

    fn triangle(&self,p:Vec3,tri:Tri)->Option<(f32,bool)> {
        let [x,y,z]=self.axis;
        let [sx,sy]=self.shear;
        let a=tri.a-p;
        let b=tri.b-p;
        let c=tri.c-p;
        // Shared triangle edges use the same projected endpoints in both
        // tests. A missed edge would classify an interior voxel as exterior.
        let ax=a[x]-sx*a[z];
        let ay=a[y]-sy*a[z];
        let bx=b[x]-sx*b[z];
        let by=b[y]-sy*b[z];
        let cx=c[x]-sx*c[z];
        let cy=c[y]-sy*c[z];
        let u=cx*by-cy*bx;
        let v=ax*cy-ay*cx;
        let w=bx*ay-by*ax;
        if u.min(v).min(w)<0. && u.max(v).max(w)>0. {return None;}
        let det=u+v+w;
        if det==0. || !det.is_finite() {return None;}
        let t=((u*a[z]+v*b[z]+w*c[z])*self.inverse[z])*det.recip();
        (t>=0.).then_some((t,det<0.))
    }
}

fn ray(nodes:&[Tree],tris:&[Tri],p:Vec3,ray:&SourceRay,limit:f32)->Option<(f32,bool)> {
    let mut hit=(limit,false);
    fn visit(nodes:&[Tree],tris:&[Tri],n:usize,p:Vec3,ray:&SourceRay,hit:&mut(f32,bool)) {
        let node=&nodes[n];
        let (mut lo,mut hi)=(0f32,hit.0);
        for a in 0..3 {
            let inv=ray.inverse[a];
            if inv.is_infinite() {
                if p[a]<node.min[a] || p[a]>node.max[a] {return;}
            }else{
                let l=(node.min[a]-p[a])*inv;
                let h=(node.max[a]-p[a])*inv;
                lo=lo.max(l.min(h).next_down());
                hi=hi.min(l.max(h).next_up());
                if hi<lo {return;}
            }
        }
        if let Some([a,b])=node.child {
            visit(nodes,tris,a,p,ray,hit);
            visit(nodes,tris,b,p,ray,hit);
        }else{
            for &tri in &tris[node.start..node.end] {
                if let Some(candidate)=ray.triangle(p,tri) && candidate.0<hit.0 {*hit=candidate;}
            }
        }
    }
    visit(nodes,tris,0,p,ray,&mut hit);
    (hit.0<limit).then_some(hit)
}
#[derive(Clone,Copy)]
struct Nearest {square:f32,face:usize,bary:[f32;3]}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ray_crosses_shared_triangle_edge_without_leaking() {
        let a=Vec3::new(1.8,1.4,1.4);
        let b=Vec3::new(2.8,1.4,1.4);
        let c=Vec3::new(2.8,2.4,1.4);
        let d=Vec3::new(1.8,2.4,1.4);
        let triangle=|a:Vec3,b:Vec3,c:Vec3| Tri {
            a,b,c,min:a.min(b).min(c),max:a.max(b).max(c),ids:[0;3],face:0,
        };
        let mut tris=[triangle(b,c,a),triangle(c,d,a)];
        let mut nodes=Vec::new();
        build(&mut tris,0,&mut nodes);
        let ray_origin=Vec3::new(1.3,1.9,0.4);
        let (depth,outward)=ray(&nodes,&tris,ray_origin,&SourceRay::new(Vec3::new(DIAG,0.,DIAG)),4.)
            .expect("a closed face must be hit at the shared edge");
        assert!(outward);
        assert!((depth-2f32.sqrt()).abs()<1e-6);
    }
}

fn query(nodes:&[Tree],tris:&[Tri],n:usize,p:Vec3,closest:&mut Nearest) {
    let node=&nodes[n];
    if (node.min-p).max(p-node.max).max(Vec3::ZERO).length_squared()>closest.square {return;}
    if let Some([a,b])=node.child {
        query(nodes,tris,a,p,closest);
        query(nodes,tris,b,p,closest);
    }else{
        for (id,&tri) in tris[node.start..node.end].iter().enumerate() {
            let (square,bary)=distance(tri,p);
            if square<closest.square {*closest=Nearest{square,face:node.start+id,bary};}
        }
    }
}
