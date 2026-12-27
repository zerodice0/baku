use super::refined;
use crate::{Particle,Solver,grid::{Grid,fill},solver::MantaRandom};
use glam::Vec3;

const SPRAY:i32=1<<1;
const BUBBLE:i32=1<<2;
const FOAM:i32=1<<3;
const TRACER:i32=1<<4;
const TYPES:i32=SPRAY|BUBBLE|FOAM;
const FLUID:u8=1;
const EMPTY:u8=2;
const SOLID:u8=4;
const OUTFLOW:u8=8;

#[derive(Clone,Copy)]
pub struct SecondarySettings {
    pub scale:usize,
    pub radius:usize,
    pub lifetime:[f32;2],
    pub air:[f32;2],
    pub wave:[f32;2],
    pub kinetic:[f32;2],
    pub rate:[f32;2],
    pub drag:f32,
    pub buoyancy:f32,
    pub push_out:bool,
    pub world_voxel:f32,
}

#[derive(Default)]
pub struct SecondaryBuilder {
    pub particles:Vec<Particle>,
    velocity:Vec<[f32;3]>,
    obstacle:Vec<f32>,
    fluid:Vec<f32>,
    centered:Vec<Vec3>,
    normals:Vec<Vec3>,
    flags:Vec<u8>,
    potentials:Vec<[f32;4]>,
}

fn gradient(g:Grid,data:&[f32],i:usize,c:[usize;3])->Vec3 {
    Vec3::from_array(std::array::from_fn(|a|{
        let p=g.adjacent(i,c,a,true).unwrap_or(i);
        let n=g.adjacent(i,c,a,false).unwrap_or(i);
        0.5*(data[p]-data[n])
    }))
}
fn potential(v:f32,[lo,hi]:[f32;2])->f32 {
    if lo==hi {return 0.;}
    (v.min(hi)-v.min(lo))/(hi-lo)
}
fn classify(ratio:f32)->i32 {
    if ratio<0.4 {SPRAY}else if ratio>0.77 {BUBBLE}else{FOAM}
}

impl SecondaryBuilder {
    pub fn potential_columns(&self)->[Vec<f32>;3] {
        std::array::from_fn(|a|self.potentials.iter().map(|v|v[a]).collect())
    }
    pub fn step(&mut self,solver:&Solver,p:SecondarySettings)->Option<[usize;3]> {
        let base=Grid::new(solver.settings.dims)?;
        let g=refined(base,p.scale)?;
        let scale=p.scale as f32;
        let dt=solver.settings.frame_dt;
        if p.scale>1 {
            self.velocity.resize(g.len,[0.;3]);
            self.fluid.resize(g.len,0.);
            self.obstacle.resize(g.len,0.);
            fill(&mut self.velocity,|i|base.interpolate_mac(&solver.previous_velocity,g.cell(i)/scale));
            fill(&mut self.fluid,|i|base.scalar(&solver.previous_levelset,g.cell(i)/scale));
            fill(&mut self.obstacle,|i|base.scalar(&solver.obstacle,g.cell(i)/scale));
        }
        let (velocity,phi,obstacle)=if p.scale>1 {(&self.velocity,&self.fluid,&self.obstacle)}
            else{(&solver.previous_velocity,&solver.previous_levelset,&solver.obstacle)};
        self.flags.resize(g.len,0);
        self.centered.resize(g.len,Vec3::ZERO);
        self.normals.resize(g.len,Vec3::ZERO);
        self.potentials.resize(g.len,[0.;4]);
        fill(&mut self.flags,|i|{
            if obstacle[i]<0. {SOLID}
            else if (if p.scale==1 {solver.outflow[i]}else{base.scalar(&solver.outflow,g.cell(i)/scale)})<0. {OUTFLOW}
            else if phi[i]<0. {FLUID}else{EMPTY}
        });
        let flags=&self.flags;
        fill(&mut self.centered,|i|g.centered(velocity,i,g.coord(i))*p.world_voxel);
        fill(&mut self.normals,|i|{
            let c=g.coord(i);
            if g.boundary(c){Vec3::ZERO}else{gradient(g,phi,i,c).normalize_or_zero()}
        });
        let centered=&self.centered;
        let normals=&self.normals;
        fill(&mut self.potentials,|i|{
            let c=g.coord(i);
            let radius=p.radius;
            if flags[i]!=FLUID || (0..3).any(|a|c[a]<radius || g.dims[a]-c[a]<=radius) {return [0.;4];}
            let pos=Vec3::from_array(c.map(|n|n as f32))*p.world_voxel;
            let vi=centered[i];
            let ni=normals[i];
            let h=1.732*radius as f32;
            let ranges:[std::ops::RangeInclusive<usize>;3]=std::array::from_fn(|a|c[a].saturating_sub(radius).max(1)..=(c[a]+radius).min(g.dims[a]-2));
            let mut air=0.;
            let mut crest=0.;
            let mut fluid=0;
            let mut count=0;
            for x in ranges[0].clone() {for y in ranges[1].clone() {for z in ranges[2].clone() {
                let j=g.index([x,y,z]);
                if i==j || flags[j]&(SOLID|OUTFLOW)!=0 {continue;}
                fluid+=usize::from(flags[j]==FLUID);
                count+=1;
                let delta=pos-Vec3::new(x as f32,y as f32,z as f32)*p.world_voxel;
                let axis=delta.normalize_or_zero();
                let dv=vi-centered[j];
                let falloff=1.-delta.length()/h;
                air+=dv.length()*(1.-dv.normalize_or_zero().dot(axis))*falloff;
                if axis.dot(ni)<0. {crest+=(1.-ni.dot(normals[j]))*falloff;}
            }}}
            [potential(air,p.air),if vi.normalize_or_zero().dot(ni)>=0.6 {potential(crest,p.wave)}else{0.},
                potential(62.5*vi.length_squared(),p.kinetic),fluid as f32/count.max(1) as f32]
        });
        let mut rng=MantaRandom::new(solver.settings.seed as u32);
        for (i,&[air,wave,kinetic,ratio]) in self.potentials.iter().enumerate() {
            let n=(kinetic*(p.rate[0]*air+p.rate[1]*wave)*dt) as usize;
            if n==0 {continue;}
            let origin=Vec3::from_array(g.coord(i).map(|n|n as f32))+Vec3::new(rng.real(),rng.real(),rng.real());
            let v=g.velocity(velocity,origin);
            let travel=dt*v;
            let u=Vec3::new(travel.z,0.,-travel.x).normalize_or_zero();
            let w=u.cross(travel).normalize_or_zero();
            let axis=v.normalize_or_zero();
            let length=travel.length();
            let life=p.lifetime[0]+(p.lifetime[1]-p.lifetime[0])*(kinetic+air+wave)/3.;
            let flags=classify(ratio);
            for _ in 0..n {
                let radius=0.5*rng.real().sqrt();
                let theta=rng.real()*std::f32::consts::TAU;
                let axial=rng.real()*length;
                let radial=radius*theta.cos()*u+radius*theta.sin()*w;
                self.particles.push(Particle{position:(origin+radial+axial*axis).to_array(),velocity:(v+radial).to_array(),
                    life:life+rng.real()*0.1,flags,..Particle::default()});
            }
        }
        let gravity=Vec3::from_array(solver.settings.gravity);
        let potentials=&self.potentials;
        self.particles.retain_mut(|particle|{
            let mut x=Vec3::from_array(particle.position);
            if particle.flags&TRACER==0 {
                let Some(i)=g.containing(x) else{return false;};
                let kind=classify(potentials[i][3]);
                particle.flags=(particle.flags&!TYPES)|kind;
                let mut v=Vec3::from_array(particle.velocity);
                if kind==FOAM {
                    x+=dt*g.velocity(velocity,x);
                }else{
                    if kind==SPRAY {v+=dt*gravity;}
                    else {v+=dt*(-p.buoyancy*gravity+p.drag*(g.velocity(velocity,x)-v)/dt);}
                    x+=dt*v;
                    particle.velocity=v.to_array();
                }
                particle.life-=dt;
                if particle.life<=0. {return false;}
            }
            if p.push_out {
                let Some(i)=g.containing(x) else{return false;};
                let phi=g.scalar(obstacle,x);
                if phi<0. {x+=(1.-phi)*gradient(g,obstacle,i,g.coord(i)).normalize_or_zero();}
            }
            particle.position=x.to_array();
            g.containing(x).is_some_and(|i|flags[i]&(SOLID|OUTFLOW)==0)
        });
        Some(g.dims)
    }
}
