use glam::Vec3;
use rayon::prelude::*;
use crate::{Behavior, Source, grid::{AXIS, Grid, advect, advect_mac, fill, fill_cells, update, update_cells, update_pair_cells}, pressure::Pressure};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Mode { Gas, Flip, Apic }

#[derive(Clone, Debug)]
pub struct Settings {
    pub dims: [usize; 3],
    pub mode: Mode,
    pub frame_dt: f32,
    pub time_scale: f32,
    pub gravity: [f32; 3],
    /// Collisions ordered -X, +X, -Y, +Y, -Z, +Z.
    pub closed: [bool; 6],
    pub delete_in_obstacle: bool,
    pub cfl: f32,
    pub substeps: [u32; 2],
    pub flip_ratio: f32,
    pub particle_number: usize,
    pub particle_minimum: usize,
    pub particle_maximum: usize,
    pub particle_limit: usize,
    pub particle_radius: f32,
    pub particle_band: f32,
    pub obstacle_distance: f32,
    pub particle_randomness: f32,
    pub fractions: Option<f32>,
    pub adaptive: Option<(usize, f32)>,
    pub viscosity: f32,
    pub diffusion: f32,
    pub surface_tension: f32,
    pub buoyancy: [f32; 2],
    pub vorticity: f32,
    pub dissolve: Option<(f32, bool)>,
    pub combustion:[f32;4],
    pub flame_color:[f32;3],
    pub flame_vorticity:f32,
    pub guide_strength: f32,
    pub guide_blur: usize,
    pub guide_factor: f32,
    pub seed: u64,
}

impl Default for Settings {
    fn default() -> Self {
        Self { dims: [32; 3], mode: Mode::Gas, frame_dt: 0.1, time_scale: 1., gravity: [0., 0., -9.81], closed: [true; 6], delete_in_obstacle: false, cfl: 2., substeps: [1,4], flip_ratio: 0.97, particle_number: 2, particle_minimum: 8, particle_maximum: 16, particle_limit: 0, particle_radius: 1., particle_band: 3., obstacle_distance: 0.5, particle_randomness: 0.1, fractions: None, adaptive: None, viscosity: 0., diffusion: 0., surface_tension: 0., buoyancy: [1.; 2], vorticity: 0., dissolve: None, combustion: [0.75,1.,1.5,3.], flame_color:[0.7;3], flame_vorticity:0.5, guide_strength: 0., guide_blur: 5, guide_factor: 2., seed: 0 }
    }
}

#[derive(Clone, Copy, Debug, Default)]
pub struct Particle {
    pub position: [f32; 3],
    pub velocity: [f32; 3],
    pub affine: [[f32; 3]; 3],
    pub flags: i32,
    pub life: f32,
}

pub struct Solver {
    pub settings: Settings,
    grid: Grid,
    pub velocity: Vec<[f32; 3]>,
    pub previous_velocity: Vec<[f32;3]>,
    pub density: Vec<f32>,
    pub density_inflow: Vec<f32>,
    pub fuel_inflow: Vec<f32>,
    pub react_inflow: Vec<f32>,
    pub heat:Vec<f32>,
    pub heat_inflow:Vec<f32>,
    pub color:[Vec<f32>;3],
    pub color_inflow:[Vec<f32>;3],
    pub fuel: Vec<f32>,
    pub react: Vec<f32>,
    pub flame: Vec<f32>,
    pub levelset: Vec<f32>,
    pub previous_levelset: Vec<f32>,
    pub particle_levelset: Vec<f32>,
    pub obstacle: Vec<f32>,
    pub inflow: Vec<f32>,
    pub outflow: Vec<f32>,
    pub emission: Vec<f32>,
    guide: Vec<[f32; 3]>,
    pub particles: Vec<Particle>,
    primary_delete_chunk:usize,
    pub frames: u64,
    pub time: f32,
    pub dt: f32,
    pub window: ([usize;3],[usize;3]),
    guide_weight: Vec<f32>,
    guide_pd: Option<GuidePd>,
    source_velocity: Vec<[f32; 3]>,
    external_force:Vec<[f32;3]>,
    wall: Vec<[f32; 3]>,
    faces: Vec<[f32; 3]>,
    valid: Vec<u8>,
    fluid: Vec<u8>,
    scratch: Vec<f32>,
    scratch2: Vec<f32>,
    curvature: Vec<f32>,
    v1: Vec<[f32; 3]>,
    v2: Vec<[f32; 3]>,
    old: Vec<[f32; 3]>,
    weights: Vec<[f32; 3]>,
    counts: Vec<usize>,
    band_queue: Vec<usize>,
    has_obstacle_mesh: bool,
    pressure: Pressure,
    viscosity: crate::viscosity::Viscosity,
}

struct GuidePd {
    kernel:Vec<f32>,
    q:Vec<[f32;3]>,
    blur:Vec<[f32;3]>,
    x:Vec<[f32;3]>,
    y:Vec<[f32;3]>,
    z:Vec<[f32;3]>,
    previous:Vec<[f32;3]>,
}

impl GuidePd {
    fn new(n:usize,radius:usize)->Self {
        let vec=||vec![[0.;3];n];
        let width=2*radius+1;
        let sigma=width as f32;
        let mut kernel=(0..width).map(|i|{
            let x=i.abs_diff(radius) as f32/sigma;
            (-0.5*x*x).exp()
        }).collect::<Vec<_>>();
        let sum=kernel.iter().sum::<f32>();
        kernel.iter_mut().for_each(|w|*w/=sum);
        Self{kernel,q:vec(),blur:vec(),x:vec(),y:vec(),z:vec(),previous:vec()}
    }
}

fn gaussian_mac(grid:Grid,valid:&[u8],kernel:&[f32],field:&mut[[f32;3]],first:&mut[[f32;3]],second:&mut[[f32;3]]) {
    if kernel.len()==1 {return;}
    let pass=|axis:usize,src:&[[f32;3]],dst:&mut[[f32;3]]| {
        fill(dst,|i|{
            let c=grid.coord(i)[axis];
            let radius=kernel.len()/2;
            let stride=grid.stride[axis];
            let base=i-c*stride;
            let lo=c.saturating_sub(radius);
            let hi=(c+radius).min(grid.dims[axis]-1);
            let mut v=Vec3::ZERO;
            for j in lo..=hi {v+=Vec3::from_array(src[base+j*stride])*kernel[radius+j-c];}
            v.to_array()
        });
    };
    pass(0,field,first);
    pass(1,first,second);
    pass(2,second,first);
    for i in 0..grid.len {
        let c=grid.coord(i);
        if valid[i]!=0 && !(0..3).any(|a|grid.adjacent(i,c,a,false).is_some_and(|j|valid[j]==0)) {
            field[i]=first[i];
        }
    }
}

pub(crate) struct MantaRandom { state:[u32;624], next:usize }
impl MantaRandom {
    pub(crate) fn new(seed:u32)->Self {
        let mut state=[0u32;624];
        state[0]=seed;
        for i in 1..624 {
            let prev=state[i-1];
            state[i]=(prev^(prev>>30)).wrapping_mul(1_812_433_253).wrapping_add(i as u32);
        }
        Self {state,next:624}
    }
    pub(crate) fn integer(&mut self)->u32 {
        if self.next==624 {
            for i in 0..624 {
                let next=self.state[(i+1)%624];
                let hi=(self.state[i]&0x8000_0000)|(next&0x7fff_ffff);
                self.state[i]=self.state[(i+397)%624]^(hi>>1)^(0x9908_b0df & 0u32.wrapping_sub(next&1));
            }
            self.next=0;
        }
        let mut x=self.state[self.next];
        self.next+=1;
        x^=x>>11;
        x^=(x<<7)&0x9d2c_5680;
        x^=(x<<15)&0xefc6_0000;
        x^=x>>18;
        x
    }

    pub(crate) fn real(&mut self)->f32 {(f64::from(self.integer())/4294967295.) as f32}
}

#[derive(Clone,Copy,PartialEq,Eq)]
enum Boundary { Interior, Open, Closed }

fn boundary_kind(g:Grid,c:[usize;3],closed:[bool;6],width:usize)->Boundary {
    let mut kind=Boundary::Interior;
    for a in 0..3 {
        if c[a]<=width {kind=if closed[2*a]{Boundary::Closed}else{Boundary::Open};}
        if g.dims[a]-c[a]<=width+1 {kind=if closed[2*a+1]{Boundary::Closed}else{Boundary::Open};}
    }
    kind
}

fn push_from_obstacle(g: Grid, sdf: &[f32], p: Vec3, threshold: f32) -> Vec3 {
    let Some(i) = g.containing(p) else { return p; };
    let d = g.scalar(sdf, p);
    if d >= threshold { return p; }
    // Mantaflow's getGradient keeps the central stencil inside the grid.
    let c = g.coord(i);
    let c: [usize; 3] = std::array::from_fn(|a| c[a].clamp(1, g.dims[a].saturating_sub(2).max(1)));
    let gradient = if g.dims.iter().any(|&n| n < 3) { Vec3::ZERO } else {
        let center = g.index(c);
        Vec3::from_array(std::array::from_fn(|a| sdf[center + g.stride[a]] - sdf[center - g.stride[a]]))
    };
    p + (threshold - d) * gradient.normalize_or_zero()
}

fn face_fraction(a:f32,b:f32,threshold:f32)->f32 {
    if a>0. && b>0. {return 1.;}
    if a<0. && b<0. {return 0.;}
    let neg=a.min(b);
    let denom=neg-a.max(b);
    if denom> -1e-4 {return 0.5;}
    let f=1.-neg/denom;
    if f<threshold {0.}else{f.min(1.)}
}

pub(crate) fn extend_levelset(g:Grid,phi:&mut[f32],layer:&mut[usize],queue:&mut Vec<usize>,distance:usize,direction:f32) {
    queue.clear();
    fill_cells(g,layer,|i,c|usize::from(phi[i]*direction<0. && !g.boundary(c)));
    for z in 0..g.dims[2] {for y in 0..g.dims[1] {
        let row=g.index([0,y,z]);
        for x in 0..g.dims[0] {
            let i=row+x;
            if layer[i]!=0 {continue;}
            let c=[x,y,z];
            if !g.boundary(c) && g.neighbors(i,c).any(|j|layer[j]==1) {layer[i]=2;queue.push(i);}
        }
    }}
    let mut begin=0;
    for depth in 2..=distance {
        let end=queue.len();
        for i in begin..end {
            let item=queue[i];
            let item_c=g.coord(item);
            for j in g.neighbors(item,item_c) {
                let c=g.coord(j);
                if layer[j]!=0 || g.boundary(c) {continue;}
                let (sum,n)=g.neighbors(j,c).filter(|&k|layer[k]==depth).fold((0.,0),|(sum,n),k|(sum+phi[k],n+1));
                layer[j]=depth+1;
                phi[j]=sum/n as f32+direction;
                queue.push(j);
            }
        }
        if queue.len()==end {break;}
        begin=end;
    }
    for z in 0..g.dims[2] {for y in 0..g.dims[1] {
        let row=g.index([0,y,z]);
        for x in 0..g.dims[0] {
            let i=row+x;
            let c=[x,y,z];
            if layer[i]==0 && !g.boundary(c) {phi[i]=direction*(distance+2) as f32;}
        }
    }}
}

fn extrapolate_centered(g:Grid,phi:&[f32],field:&mut[[f32;3]],layer:&mut[u8],queue:&mut Vec<usize>,inside:bool,dist:u8) {
    queue.clear();
    fill_cells(g,layer,|i,c|{
        u8::from(!g.boundary(c) && if inside {phi[i]>0.}else{phi[i]<0.})
    });
    for z in 0..g.dims[2] {for y in 0..g.dims[1] {
        let row=g.index([0,y,z]);
        for x in 0..g.dims[0] {
            let i=row+x;
            if layer[i]!=0 {continue;}
            let c=[x,y,z];
            if !g.boundary(c) && g.neighbors(i,c).any(|j|layer[j]==1) {
                layer[i]=2;
                queue.push(i);
            }
        }
    }}
    let mut begin=0;
    for depth in 2..=dist {
        let end=queue.len();
        for i in begin..end {
            let item=queue[i];
            let item_c=g.coord(item);
            for j in g.neighbors(item,item_c) {
                if layer[j]!=0 {continue;}
                let c=g.coord(j);
                if g.boundary(c) {continue;}
                let (sum,n)=g.neighbors(j,c).filter(|&k|layer[k]==depth)
                    .fold((Vec3::ZERO,0),|(sum,n),k|(sum+Vec3::from_array(field[k]),n+1));
                layer[j]=depth+1;
                field[j]=(sum/n as f32).to_array();
                queue.push(j);
            }
        }
        if queue.len()==end {break;}
        begin=end;
    }
    for z in 0..g.dims[2] {for y in 0..g.dims[1] {
        let row=g.index([0,y,z]);
        for x in 0..g.dims[0] {
            let i=row+x;
            let c=[x,y,z];
            if layer[i]==0 && !g.boundary(c) {field[i]=[0.;3];}
        }
    }}
}

fn extrapolate_effector(g:Grid,phi:&[f32],field:&mut[[f32;3]],layer:&mut[u8],queue:&mut Vec<usize>,mac:&mut[[f32;3]]) {
    extrapolate_centered(g,phi,field,layer,queue,true,6);
    extrapolate_centered(g,phi,field,layer,queue,false,3);
    fill_cells(g,mac,|i,c|{
        if g.boundary(c) {[0.;3]}else{std::array::from_fn(|a|0.5*(field[i][a]+field[i-g.stride[a]][a]))}
    });
    field.copy_from_slice(mac);
}

fn evolve_smoke(settings: &Settings, dt: f32, fire: bool,
    density: &mut [f32], heat: &mut [f32], fuel: &mut [f32], react: &mut [f32],
    color: &mut [Vec<f32>; 3],
) {
    if !fire && settings.dissolve.is_none() { return; }
    let [rate, smoke, ignition, max_temp] = settings.combustion;
    let fade = settings.dissolve.map(|(frames, log)| {
        ((dt / (settings.frame_dt / settings.time_scale)) / frames.max(1.), log)
    });
    let evolve = |density: &mut [f32], heat: &mut [f32], fuel: &mut [f32], react: &mut [f32],
                  mut color: Option<[&mut [f32]; 3]>| {
        if fade.is_none() && rate >= 0. && (rate * dt).is_finite() && smoke.is_finite()
            && fuel.iter().zip(&*react).all(|(&f, &r)| f.to_bits() == 0 && r.to_bits() == 0)
            && density.iter().all(|&d| (0.0..=1.0).contains(&d) && !d.is_sign_negative())
        {
            return;
        }
        for i in 0..density.len() {
            if fire {
                let old = fuel[i];
                fuel[i] = (old-rate*dt).max(0.);
                react[i] *= if old > 1e-8 { fuel[i]/old } else { 0. };
                let flame = react[i].sqrt();
                if flame > 0. { heat[i] = ignition + flame*(max_temp-ignition); }
                let new_smoke=(0.5+0.5*(1.-old).max(0.))*(old-fuel[i])*0.1*smoke;
                let added = density[i]+new_smoke;
                density[i]=added.clamp(0.,1.);
                if new_smoke>f32::EPSILON && let Some(channels) = &mut color {
                    for a in 0..3 {
                        channels[a][i]=(channels[a][i]+settings.flame_color[a]*new_smoke)*(density[i]/added);
                    }
                }
            }
            if let Some((k, log)) = fade {
                let old = density[i];
                let factor = if log {
                    let f = 1. - k;
                    density[i] *= f;
                    heat[i] *= f;
                    Some(f)
                } else {
                    density[i] = (old - k).max(0.);
                    let h = &mut heat[i];
                    if h.abs() < k { *h = 0.; }
                    else if *h > 0. { *h -= k; }
                    else if *h < 0. { *h += k; }
                    (old > 0.).then(|| density[i] / old)
                };
                if let (Some(f), Some(channels)) = (factor, &mut color) {
                    for field in channels { field[i] *= f; }
                }
            }
        }
    };
    let colored = !color[0].is_empty();
    let [red, green, blue] = color;
    if density.len() < 65_536 {
        evolve(density, heat, fuel, react, colored.then_some([red.as_mut_slice(), green.as_mut_slice(), blue.as_mut_slice()]));
        return;
    }
    const BLOCK: usize = 512;
    let fields = density.par_chunks_mut(BLOCK).zip(heat.par_chunks_mut(BLOCK))
        .zip(fuel.par_chunks_mut(BLOCK)).zip(react.par_chunks_mut(BLOCK));
    if colored {
        fields.zip(red.par_chunks_mut(BLOCK)).zip(green.par_chunks_mut(BLOCK))
            .zip(blue.par_chunks_mut(BLOCK))
            .for_each(|((((((d,h),f),a),r),g),b)| evolve(d,h,f,a,Some([r,g,b])));
    } else {
        fields.for_each(|(((d,h),f),a)| evolve(d,h,f,a,None));
    }
}

fn add_if_lower(current:f32,force:f32)->f32 {
    if force>0. {(current+force).min(current.max(force))}
    else {(current+force).max(current.min(force))}
}

// Min and the radius shift commute with sqrt for nonnegative distances.
fn finish_particle_levelset(distance_sq: f32, radius: f32) -> f32 {
    if distance_sq.is_finite() { radius.min(distance_sq.sqrt() - radius) } else { radius }
}

fn insert_buffered(particles:&mut Vec<Particle>,first:usize,limit:usize,seed:u32) {
    for p in &mut particles[..first] {p.flags&=!1;}
    let take=if limit==0 {particles.len()-first}else{limit.saturating_sub(first).min(particles.len()-first)};
    let mut rng=MantaRandom::new(seed);
    let mut end=particles.len();
    for _ in 0..take {
        let remaining=end-first;
        let index=((rng.real()*remaining as f32) as usize).min(remaining-1);
        end-=1;
        particles.swap(first+index,end);
        particles[end].flags|=1;
    }
    particles[end..].reverse();
    particles.copy_within(end..,first);
    particles.truncate(first+take);
}

const PARTICLE_DELETED:i32=1<<10;

fn retain_primary_particles(particles:&mut Vec<Particle>,delete_chunk:&mut usize,mut keep:impl FnMut(&Particle)->bool) {
    // The deletion threshold is recomputed at compaction, not bulk insertion.
    // Compaction fills dead records from the tail, matching cache and FLIP order.
    let mut first=particles.len();
    let mut deleted=0;
    for (i,p) in particles.iter_mut().enumerate() {
        if p.flags&PARTICLE_DELETED!=0 || !keep(p) {
            p.flags|=PARTICLE_DELETED;
            first=first.min(i);
            deleted+=1;
        }
    }
    if deleted<=*delete_chunk {return;}
    let mut i=first;
    while i<particles.len() {
        if particles[i].flags&PARTICLE_DELETED!=0 {particles.swap_remove(i);}
        else{i+=1;}
    }
    *delete_chunk=particles.len()/20;
}

impl Solver {
    pub fn new(settings: Settings) -> Option<Self> {
        let grid = Grid::new(settings.dims)?;
        if !settings.frame_dt.is_finite() || settings.frame_dt <= 0. || settings.substeps[0] == 0 || settings.substeps[0] > settings.substeps[1] || settings.particle_number == 0 { return None; }
        let n = grid.len;
        let gas = settings.mode == Mode::Gas;
        let guide_pd=(settings.guide_strength>0.).then(||GuidePd::new(n,settings.guide_blur));
        let gas_scalar = || if gas { vec![0.; n] } else { Vec::new() };
        Some(Self {
            settings, grid, pressure:Pressure::new(grid), viscosity:crate::viscosity::Viscosity::default(),
            velocity:vec![[0.;3];n], previous_velocity:vec![[0.;3];n],
            density:gas_scalar(), density_inflow:gas_scalar(), fuel_inflow:gas_scalar(), react_inflow:gas_scalar(),
            heat:gas_scalar(),heat_inflow:gas_scalar(),fuel:gas_scalar(),react:gas_scalar(),flame:gas_scalar(),emission:gas_scalar(),
            color:Default::default(),color_inflow:Default::default(),
            levelset:vec![0.5;n], previous_levelset:if gas{Vec::new()}else{vec![0.5;n]}, particle_levelset:if gas{Vec::new()}else{vec![0.5;n]}, obstacle:vec![9999.;n], inflow:vec![9999.;n], outflow:vec![9999.;n],
            guide: Vec::new(), guide_weight: Vec::new(), guide_pd,
            wall:vec![[0.;3];n], faces:vec![[1.;3];n], source_velocity:Vec::new(), external_force:Vec::new(),
            valid: vec![0; n], fluid: vec![0; n], counts: if gas { Vec::new() } else { vec![0; n] },
            scratch: vec![0.; n], scratch2: vec![0.; n], curvature: Vec::new(), v1: vec![[0.; 3]; n], v2: vec![[0.; 3]; n],
            old: if gas { Vec::new() } else { vec![[0.; 3]; n] }, weights: if gas { Vec::new() } else { vec![[0.; 3]; n] },
            particles:Vec::new(),primary_delete_chunk:0,frames:0,dt:0.,time:0.,band_queue:Vec::new(),has_obstacle_mesh:false,
            window: ([0;3],grid.dims),
        })
    }

    pub(crate) fn valid_cells(&self)->&[u8] {&self.valid}

    pub(crate) fn velocity_center(&self,i:usize)->Vec3 {
        self.grid.centered(&self.velocity,i,self.grid.coord(i))
    }

    pub fn build_sources(&mut self, sources: &[Source]) {
        let g = self.grid;
        self.obstacle.fill(9999.);
        self.outflow.fill(9999.);
        self.inflow.fill(9999.);
        self.wall.fill([0.; 3]);
        self.has_obstacle_mesh = false;
        let moving_wall=sources.iter().any(|s|s.behavior==Behavior::Obstacle && s.has_sampled_velocity());
        let moving_guide=sources.iter().any(|s|s.behavior==Behavior::Guide && s.has_sampled_velocity());
        let takes_velocity = |s: &Source| s.has_sampled_velocity() || s.velocity != [0.; 3];
        if sources.iter().any(|s| matches!(s.behavior, Behavior::Inflow | Behavior::Geometry) && takes_velocity(s)) {
            self.source_velocity.resize(g.len, [0.; 3]);
            self.source_velocity.fill([0.; 3]);
        } else {
            self.source_velocity.clear();
        }
        if self.guide_pd.is_some() || moving_guide {
            self.guide.resize(g.len, [0.; 3]);
            self.guide.fill([0.; 3]);
        } else {
            self.guide.clear();
        }
        if moving_wall {self.scratch.fill(0.);}
        if moving_guide {
            self.scratch2.fill(9999.);
            self.guide_weight.resize(g.len, 0.);
            self.guide_weight.fill(0.);
        }
        for s in sources.iter().filter(|s| s.distance.len() == g.len) {
            self.has_obstacle_mesh |= s.behavior == Behavior::Obstacle;
            let sampled=s.has_sampled_velocity();
            let has_velocity=sampled || s.velocity!=[0.;3];
            for (i, &d) in s.distance.iter().enumerate() {
                match s.behavior {
                    Behavior::Obstacle=>{
                        self.obstacle[i]=self.obstacle[i].min(d);
                        if moving_wall && d<0. {
                            for (dst,v) in self.wall[i].iter_mut().zip(s.velocity_at(i)) {*dst+=v;}
                            self.scratch[i]+=1.;
                        }
                    }
                    Behavior::Guide if moving_guide=>{
                        self.scratch2[i]=self.scratch2[i].min(d);
                        if d<0. {
                            let v=Vec3::from_array(s.velocity_at(i));
                            let v=match s.guide_mode {0=>v.abs(),1=>Vec3::ZERO,3=>0.5*v,_=>v};
                            self.guide[i]=(Vec3::from_array(self.guide[i])+v).to_array();
                            self.guide_weight[i]+=1.;
                        }
                    }
                    Behavior::Outflow=>self.outflow[i]=self.outflow[i].min(d),
                    Behavior::Inflow|Behavior::Geometry if s.behavior==Behavior::Inflow || self.frames==0=>{
                        self.inflow[i]=self.inflow[i].min(d);
                        if has_velocity && (sampled || d<0. || s.emission_at(i)>0.) {
                            let v=s.velocity_at(i);
                            let dst=&mut self.source_velocity[i];
                            if Vec3::from_array(v).length_squared()>Vec3::from_array(*dst).length_squared() {*dst=v;}
                        }
                    }
                    _ => (),
                }
            }
        }
        if moving_wall {
            for (v,&n) in self.wall.iter_mut().zip(&self.scratch) {if n>1. {for x in v {*x/=n;}}}
            extrapolate_effector(g,&self.obstacle,&mut self.wall,&mut self.valid,&mut self.band_queue,&mut self.v1);
        }
        if moving_guide {
            for (v,&n) in self.guide.iter_mut().zip(&self.guide_weight) {if n>1. {for x in v {*x/=n;}}}
            extrapolate_effector(g,&self.scratch2,&mut self.guide,&mut self.valid,&mut self.band_queue,&mut self.v1);
        }
        let width=usize::from(self.settings.fractions.is_some());
        let store_obstacle_mesh = self.has_obstacle_mesh && self.settings.mode != Mode::Gas;
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let c=[x,y,z];
                let i=row+x;
                if store_obstacle_mesh { self.scratch2[i] = self.obstacle[i]; }
                let w=width as f32;
                for a in 0..3 {
                    if self.settings.closed[2*a] {
                        self.obstacle[i]=self.obstacle[i].min(c[a] as f32-w-0.5);
                        if c[a]<=width {self.wall[i]=[0.;3];}
                    }
                    if self.settings.closed[2*a+1] {
                        self.obstacle[i]=self.obstacle[i].min((g.dims[a]-c[a]) as f32-1.5-w);
                        if g.dims[a]-c[a]<=width+1 {self.wall[i]=[0.;3];}
                    }
                }
                if boundary_kind(g,c,self.settings.closed,width)==Boundary::Open {
                    self.outflow[i]=self.outflow[i].min(-0.5);
                }
            }
        }}
        self.use_cached_material_mask();
    }

    pub fn sample_force_field(&mut self,mut sample:impl FnMut(usize,[f32;3],[f32;3])->[f32;3]) {
        let g=self.grid;
        self.external_force.resize(g.len,[0.;3]);
        let gas=self.settings.mode==Mode::Gas;
        let velocity=&self.velocity;
        for (i,result) in self.external_force.iter_mut().enumerate() {
            *result=if (gas && self.density[i].max(self.fuel[i])<f32::EPSILON) || self.obstacle[i]<0. {
                [0.;3]
            } else {
                sample(i,g.cell(i).to_array(),velocity[i])
            };
        }
    }

    pub fn adaptive_region(&self,storage:[usize;3],reserve:usize,old_min:[i32;3],shift:[i32;3],sources:&[Source],noise:Option<(&crate::NoiseBuilder,usize)>,dt:f32)->Option<([i32;3],[usize;3])> {
        let (margin,threshold)=self.settings.adaptive?;
        let g=self.grid;
        let full=Grid::new(storage)?;
        let reserve=i64::try_from(reserve).ok()?;
        let mut lo=[i64::MAX;3];
        let mut hi=[i64::MIN;3];
        let mut min_v=Vec3::ZERO;
        let mut max_v=Vec3::ZERO;
        let old=std::array::from_fn::<_,3,_>(|a|i64::from(old_min[a])-i64::from(shift[a]));
        let include=|lo:&mut[i64;3],hi:&mut[i64;3],c:[i64;3]| {
            for a in 0..3 {lo[a]=lo[a].min(c[a]);hi[a]=hi[a].max(c[a]);}
        };
        // Mantaflow skips the volume already enclosed by qualifying cells.
        // Only velocities from visited cells contribute to the expansion.
        for x in 0..g.dims[0] {for y in 0..g.dims[1] {for z in 0..g.dims[2] {
            let co=[x,y,z];
            let shifted=std::array::from_fn(|a|old[a]+co[a] as i64);
            if (0..3).all(|a|lo[a]<=shifted[a] && shifted[a]<=hi[a]) {continue;}
            let i=g.index(co);
            let vel=Vec3::from_array(self.velocity[i]);
            min_v=min_v.min(vel);
            max_v=max_v.max(vel);
            if self.density[i].max(self.fuel[i]).max(self.heat[i])>=threshold
                || noise.is_some_and(|(noise,scale)|noise.contains(co,g.dims,scale,threshold))
            {
                include(&mut lo,&mut hi,shifted);
            }
        }}}
        for source in sources.iter().filter(|s|s.distance.len()==full.len) {
            if threshold<=0. {
                for i in 0..full.len {
                    if source.emission_at(i)>=threshold {include(&mut lo,&mut hi,full.coord(i).map(|n|n as i64-reserve));}
                }
            } else {
                for (i,value) in source.occupied_emission() {
                    if value>=threshold {include(&mut lo,&mut hi,full.coord(i).map(|n|n as i64-reserve));}
                }
            }
        }
        if hi==[i64::MIN;3] {return Some(([0;3],[1;3]));}
        let margin=i64::try_from(margin).ok()?.saturating_add(1);
        for a in 0..3 {
            let end=full.dims[a] as i64-reserve;
            lo[a]=lo[a].saturating_sub(margin).saturating_add((min_v[a]*dt).floor() as i64).clamp(-reserve,end);
            hi[a]=hi[a].saturating_add(margin).saturating_add((max_v[a]*dt).ceil() as i64).clamp(-reserve,end);
        }
        if (0..3).any(|a|hi[a]<=lo[a]) {return Some(([0;3],[1;3]));}
        Some((lo.map(|v|v as i32),std::array::from_fn(|a|(hi[a]-lo[a]) as usize)))
    }

    pub fn resize_gas(&mut self,dims:[usize;3],offset:[i64;3])->Option<()> {
        let old=self.grid;
        if dims==old.dims && offset==[0;3] {return Some(());}
        let g=Grid::new(dims)?;
        let remap=crate::grid::remap_column;
        for field in [&mut self.density,&mut self.fuel,&mut self.heat,&mut self.react,&mut self.flame,&mut self.emission]
            .into_iter().chain(&mut self.color)
        {
            remap(field,&mut self.scratch,old,g,offset,0.);
        }
        for field in [&mut self.velocity,&mut self.previous_velocity] {
            crate::grid::remap_column(field,&mut self.v1,old,g,offset,[0.;3]);
        }
        for f in [&mut self.density_inflow,&mut self.fuel_inflow,&mut self.react_inflow,&mut self.heat_inflow,
            &mut self.guide_weight,&mut self.scratch,&mut self.scratch2].into_iter().chain(&mut self.color_inflow) {
            if !f.is_empty() {f.resize(g.len,0.);}
        }
        for f in [&mut self.levelset,&mut self.obstacle,&mut self.inflow,&mut self.outflow] {f.resize(g.len,9999.);}
        for f in [&mut self.guide, &mut self.source_velocity] {
            if !f.is_empty() { f.resize(g.len, [0.; 3]); }
        }
        for f in [&mut self.wall,&mut self.faces,&mut self.v1,&mut self.v2] {f.resize(g.len,[0.;3]);}
        self.external_force.clear();
        self.valid.resize(g.len,0);
        self.fluid.resize(g.len,0);
        if let Some(pd)=&mut self.guide_pd {
            for f in [&mut pd.q,&mut pd.blur,&mut pd.x,&mut pd.y,&mut pd.z,&mut pd.previous] {f.resize(g.len,[0.;3]);}
        }
        if dims!=old.dims {self.pressure.resize(g);}
        self.grid=g;
        self.settings.dims=dims;
        self.window=([0;3],dims);
        Some(())
    }

    pub fn enable_colors(&mut self,tint:[f32;3]) {
        if self.color[0].is_empty() {
            for (a,value) in tint.into_iter().enumerate() {
                self.color[a].extend(self.density.iter().map(|d|d*value));
                self.color_inflow[a].resize(self.grid.len,0.);
            }
        }
    }

    pub fn cell_flag(&self,i:usize)->i32 {
        if self.valid[i]==0 {return 2;}
        let c=self.grid.coord(i);
        if self.outflow[i]<0. || boundary_kind(self.grid,c,self.settings.closed,usize::from(self.settings.fractions.is_some()))==Boundary::Open {
            return 4|16;
        }
        if self.inflow[i]<0. {return 1|8;}
        if self.settings.mode==Mode::Gas || self.fluid[i]!=0 {1}else{4}
    }

    pub fn apply_cached_flags(&mut self,start:usize,flags:&[i32]) {
        for (i,&flag) in (start..).zip(flags) {
            if flag!=0 {
                self.valid[i]=u8::from(flag&2==0);
                self.fluid[i]=u8::from(flag&1!=0);
            }
        }
    }

    pub fn use_cached_material_mask(&mut self) {
        let g=self.grid;
        let (lo,hi)=self.window;
        let inside=|c:[usize;3]|(0..3).all(|a|c[a]>=lo[a] && c[a]<hi[a]);
        let closed=self.settings.closed;
        let obs=&self.obstacle;
        let fractions=self.settings.fractions;
        let width=usize::from(fractions.is_some());
        fill(&mut self.faces,|i|{
            let c=g.coord(i);
            if !inside(c) {return [0.;3];}
            if let Some(minimum)=fractions {
                if g.boundary(c) {return [0.;3];}
                std::array::from_fn(|a|face_fraction(obs[i],obs[i-g.stride[a]],minimum))
            }else {
                std::array::from_fn(|a|{
                    let valid=obs[i]>=0.;
                    let other=g.adjacent(i,c,a,false).map_or(!closed[2*a],|j|obs[j]>=0. && inside(g.coord(j)));
                    f32::from(u8::from(valid && other))
                })
            }
        });
        if fractions.is_some() {
            for i in 0..g.len {
                let c=g.coord(i);
                if g.boundary(c) || !inside(c) || obs[i]<0. {continue;}
                for a in 0..3 {
                    let n=c[a];
                    if n<=width+1 && boundary_kind(g,g.coord(i-g.stride[a]),closed,width)==Boundary::Open {
                        self.faces[i]=[1.;3];
                    }
                    let max_coord=if a==2 {c[1]}else{n};
                    if max_coord.saturating_add(width+2)>=g.dims[a] && boundary_kind(g,g.coord(i+g.stride[a]),closed,width)==Boundary::Open {
                        self.faces[i+g.stride[a]]=[1.;3];
                    }
                }
            }
        }
        let faces=&self.faces;
        fill(&mut self.valid,|i|{
            let c=g.coord(i);
            if !inside(c) {return 0;}
            if fractions.is_some() && !g.boundary(c) {
                u8::from((0..3).any(|a|faces[i][a]>0. || faces[i+g.stride[a]][a]>0.))
            }else if g.boundary(c) {
                u8::from(boundary_kind(g,c,closed,width)!=Boundary::Closed)
            }else{
                u8::from(obs[i]>=0.)
            }
        });
    }

    pub fn step(&mut self, sources: &[Source]) {
        self.build_sources(sources);
        self.advance(|solver,elapsed,dt| -> Result<(),std::convert::Infallible> {
            solver.simulate(sources,elapsed,dt);
            Ok(())
        }).unwrap_or_else(|never|match never{});
    }

    pub fn guide_velocity(&mut self) -> &[[f32; 3]] {
        self.guide.resize(self.grid.len, [0.; 3]);
        &self.guide
    }

    pub fn set_guide(&mut self, dims: [usize; 3], velocity: &[[f32; 3]]) {
        if let Some(from) = Grid::new(dims).filter(|g|g.len==velocity.len()) {
            let scale=Vec3::from_array(dims.map(|x|x as f32))/Vec3::from_array(self.grid.dims.map(|x|x as f32));
            let g=self.grid;
            self.guide.resize(g.len, [0.; 3]);
            fill(&mut self.guide,|i|(from.velocity(velocity,g.cell(i)*scale)/scale).to_array());
        }
    }

    pub fn step_with_guide(&mut self, sources: &[Source], dims: [usize; 3], velocity: &[[f32; 3]]) {
        self.build_sources(sources);
        self.set_guide(dims,velocity);
        self.advance(|solver,elapsed,dt| -> Result<(),std::convert::Infallible> {
            solver.simulate(sources,elapsed,dt);
            Ok(())
        }).unwrap_or_else(|never|match never{});
    }

    pub fn step_resampled<E>(
        &mut self,sources:&mut Vec<Source>,
        mut sample:impl FnMut(&mut Self,&mut Vec<Source>,f32,f32)->Result<(),E>,
        guide:Option<([usize;3],&[[f32;3]])>,
    )->Result<(),E> {
        self.advance(|solver,elapsed,dt| {
            sample(solver,sources,elapsed,dt)?;
            if let Some((dims,vel))=guide {solver.set_guide(dims,vel);}
            solver.simulate(sources,elapsed,dt);
            Ok(())
        })
    }

    fn simulate(&mut self,sources:&[Source],elapsed:f32,dt:f32) {
        if self.grid.len<=1 {return;}
        if self.settings.mode==Mode::Gas {self.gas(sources,dt);}else{self.liquid(dt,elapsed==0.);}
    }

    fn advance<E>(&mut self,mut step:impl FnMut(&mut Self,f32,f32)->Result<(),E>)->Result<(),E> {
        let frame_dt = self.settings.frame_dt;
        let max_steps = self.settings.substeps[1];
        let mut elapsed = 0.;
        let lower = frame_dt / max_steps as f32;
        let upper = frame_dt / self.settings.substeps[0] as f32;
        let mut locked = false;
        self.emission.fill(0.);
        while elapsed+f32::EPSILON<frame_dt {
            let mut dt=if self.dt>0. {self.dt}else{frame_dt};
            if self.settings.cfl>0. && !locked {
                let vmax=self.velocity.iter().map(|v|Vec3::from_array(*v).length_squared()).fold(0.,f32::max).sqrt();
                dt=(dt*(self.settings.cfl/(vmax*dt+1e-5))).clamp(lower,upper);
                if elapsed+dt*1.05>frame_dt {dt=frame_dt-elapsed+1e-4;}
                else if elapsed+dt+lower>frame_dt || elapsed+dt*1.25>frame_dt {
                    dt=(frame_dt-elapsed+1e-4)*0.5;
                    locked=true;
                }
            }else if self.settings.cfl<=0. {
                dt=frame_dt;
            }
            self.dt=dt;
            step(self,elapsed,dt)?;
            elapsed+=dt;
        }
        self.frames+=1;
        self.time+=frame_dt;
        Ok(())
    }

    fn project(&mut self, dt: f32) {
        let g = self.grid;
        if self.settings.surface_tension != 0. {
            self.curvature.resize(g.len, 0.);
            fill_cells(g, &mut self.curvature, |i,c| {
                if self.fluid[i] == 0 { return 0.; }
                let mut lap = 0.;
                for a in 0..3 { for plus in [false,true] {
                    if let Some(j) = g.adjacent(i,c,a,plus) { lap += self.levelset[j] - self.levelset[i]; }
                } }
                dt * self.settings.surface_tension * lap.clamp(-1.,1.)
            });
        }
        let liquid=(self.settings.mode!=Mode::Gas).then_some((self.valid.as_slice(),self.outflow.as_slice()));
        let phi=(liquid.is_some() && self.guide_pd.is_some()).then_some(self.levelset.as_slice());
        let open=self.settings.closed.map(|x|!x);
        let mic=liquid.is_some() && !open.contains(&true);
        self.pressure.prepare(phi,&self.fluid,&self.faces,open,mic);
        let Some(pd)=&mut self.guide_pd else {
            self.pressure.project(&mut self.velocity,phi,&self.fluid,&self.faces,&self.wall,open,&self.curvature,liquid);
            return;
        };
        // Chambolle-Pock iterations, with Mantaflow's two Gaussian passes for the
        // approximate inverse in the guiding proximal operator. The constraint
        // matrix is unchanged between iterates; only its divergence RHS varies.
        let sigma=0.99;
        let inv=(2.*self.settings.guide_strength.powi(2)+sigma).max(0.01).recip();
        pd.x.fill([0.;3]); pd.y.fill([0.;3]); pd.z.fill([0.;3]);
        for i in 0..g.len {
            pd.q[i]=(Vec3::from_array(self.guide[i])*self.settings.guide_factor-Vec3::from_array(self.velocity[i])).to_array();
        }
        let mut gaussian=|field:&mut[[f32;3]]| {
            for _ in 0..2 {gaussian_mac(g,&self.valid,&pd.kernel,field,&mut self.v1,&mut self.v2);}
        };
        gaussian(&mut pd.q);
        for i in 0..g.len {
            pd.q[i]=(2.*Vec3::from_array(pd.q[i])-sigma*Vec3::from_array(self.velocity[i])).to_array();
        }
        for step in 0..200 {
            for i in 0..g.len {
                let dual=Vec3::from_array(pd.x[i])+sigma*Vec3::from_array(pd.y[i]);
                pd.x[i]=dual.to_array();
                pd.blur[i]=((dual+Vec3::from_array(pd.q[i]))*inv).to_array();
            }
            gaussian(&mut pd.blur);
            pd.previous.copy_from_slice(&pd.z);
            for i in 0..g.len {
                let dual=Vec3::from_array(pd.x[i]);
                let prox=(dual+Vec3::from_array(pd.q[i])-2.*Vec3::from_array(pd.blur[i]))*inv+Vec3::from_array(self.velocity[i]);
                let x=dual-sigma*prox;
                pd.x[i]=x.to_array();
                pd.z[i]=(Vec3::from_array(pd.z[i])-x).to_array();
            }
            self.pressure.project(&mut pd.z,phi,&self.fluid,&self.faces,&self.wall,open,&self.curvature,liquid);
            let mut error=0f32;
            let mut max=0f32;
            for i in 0..g.len {
                let z=Vec3::from_array(pd.z[i]);
                let delta=z-Vec3::from_array(pd.previous[i]);
                pd.y[i]=(z+delta).to_array();
                error=error.max(delta.abs().max_element());
                max=max.max(z.abs().max_element());
            }
            if step>0 && error<0.001*(3f32.sqrt()+max) {break;}
        }
        std::mem::swap(&mut self.velocity,&mut pd.z);
    }

    fn gas(&mut self, sources: &[Source], dt: f32) {
        let g = self.grid;
        let mut fire=false;
        let colored=!self.color[0].is_empty();
        if colored {
            for (src,dst) in self.color.iter().zip(&mut self.color_inflow) {dst.copy_from_slice(src);}
        }
        self.density_inflow.copy_from_slice(&self.density);
        self.heat_inflow.copy_from_slice(&self.heat);
        self.fuel_inflow.copy_from_slice(&self.fuel);
        self.react_inflow.copy_from_slice(&self.react);
        let (lo,hi)=self.window;
        let cropped=lo!=[0;3] || hi!=g.dims;
        for s in sources {
            if s.behavior==Behavior::Outflow {
                // Blender clears incoming gas across the source map's bounds.
                // Its signed surface controls the later simulation outflow.
                if let Some((a,b))=s.outflow_bounds {
                    let start=std::array::from_fn::<_,3,_>(|axis|lo[axis].max(a[axis]));
                    let end=std::array::from_fn::<_,3,_>(|axis|hi[axis].min(b[axis]));
                    if (0..3).all(|axis|start[axis]<end[axis]) {
                        for z in start[2]..end[2] {for y in start[1]..end[1] {
                            let l=g.index([start[0],y,z]);
                            let r=l+end[0]-start[0];
                            for field in [&mut self.density_inflow,&mut self.heat_inflow,&mut self.fuel_inflow,&mut self.react_inflow]
                                .into_iter().chain(self.color_inflow.iter_mut().filter(|f|!f.is_empty()))
                            {
                                field[l..r].fill(0.);
                            }
                        }}
                    }
                }
                continue;
            }
            if s.distance.len()!=g.len || !(s.behavior==Behavior::Inflow || (s.behavior==Behavior::Geometry && self.frames==0)) {continue;}
            fire|=s.fuel>0.;
            for (i,e) in s.occupied_emission() {
                if cropped {
                    let c=g.coord(i);
                    if (0..3).any(|a|c[a]<lo[a] || c[a]>=hi[a]) {continue;}
                }
                self.emission[i]=self.emission[i].max(e);
                let emit=|current:f32,value:f32,limit:f32|if s.absolute {current.max(e*value)}else{(current+e*value).clamp(0.,limit)};
                let new_density=e*s.density;
                if colored && new_density>0. {
                    let factor=self.density[i]/(self.density[i]+new_density);
                    for a in 0..3 {self.color_inflow[a][i]=(self.color[a][i]+s.color[a]*new_density)*factor;}
                }
                self.density_inflow[i]=emit(self.density_inflow[i],s.density,1.);
                self.heat_inflow[i]=add_if_lower(self.heat[i],s.heat);
                self.fuel_inflow[i]=emit(self.fuel_inflow[i],s.fuel,10.);
                let target=1.-(1.-e)*(1.-e);
                if self.fuel_inflow[i]>f32::EPSILON && target>self.react[i] {
                    let ratio=e*s.fuel/self.fuel_inflow[i];
                    self.react_inflow[i]=(target*ratio+(1.-ratio)*self.react[i]).clamp(0.,target);
                }
            }
        }
        self.density.copy_from_slice(&self.density_inflow);
        self.heat.copy_from_slice(&self.heat_inflow);
        self.fuel.copy_from_slice(&self.fuel_inflow);
        self.react.copy_from_slice(&self.react_inflow);
        if colored {
            for (dst,src) in self.color.iter_mut().zip(&self.color_inflow) {dst.copy_from_slice(src);}
        }
        self.previous_velocity.copy_from_slice(&self.velocity);
        fire |= self.fuel.iter().any(|v|*v > 0.);
        evolve_smoke(&self.settings, dt, fire, &mut self.density, &mut self.heat,
            &mut self.fuel, &mut self.react, &mut self.color);
        for f in [&mut self.density,&mut self.heat].into_iter().chain(self.color.iter_mut().filter(|f|!f.is_empty())) {
            advect(g,&self.velocity,&self.valid,dt,f,&mut self.scratch,&mut self.scratch2);
        }
        if fire { for f in [&mut self.fuel, &mut self.react] { advect(g, &self.velocity, &self.valid, dt, f, &mut self.scratch, &mut self.scratch2); } }
        advect_mac(g, &self.valid, dt, &mut self.velocity, &mut self.v1, &mut self.v2);
        let vorticity=self.settings.vorticity!=0. || (fire && self.settings.flame_vorticity!=0.);
        if vorticity {
            fill(&mut self.v1, |i| {
                let p = g.cell(i);
                let derivative: [Vec3; 3] = AXIS.map(|a| (g.velocity(&self.velocity,p+a) - g.velocity(&self.velocity,p-a)) * 0.5);
                Vec3::new(derivative[1].z-derivative[2].y, derivative[2].x-derivative[0].z, derivative[0].y-derivative[1].x).to_array()
            });
            fill(&mut self.scratch, |i| Vec3::from_array(self.v1[i]).length());
        }
        let clear = |i: usize| self.outflow[i] < 0.
            || (self.settings.delete_in_obstacle && self.valid[i] == 0);
        for field in [&mut self.density, &mut self.heat, &mut self.react, &mut self.fuel]
            .into_iter().chain(self.color.iter_mut().filter(|f| !f.is_empty()))
        {
            update(field, |i, value| if clear(i) { *value = 0.; });
        }
        fill(&mut self.flame, |i| self.react[i].sqrt());
        fill(&mut self.fluid, |i| u8::from(self.valid[i] != 0 && self.outflow[i] >= 0.));
        fill(&mut self.levelset, |i| if self.valid[i] != 0 { -1. } else { 1. });
        update_cells(g, &mut self.velocity, |i,c,velocity| {
            if self.valid[i] == 0 {
                if self.settings.delete_in_obstacle { *velocity = [0.; 3]; }
                return;
            }
            if self.outflow[i] < 0. { return; }
            if g.boundary(c) { return; }
            if vorticity {
                let p=g.cell(i);
                let grad=Vec3::from_array(AXIS.map(|a|g.scalar(&self.scratch,p+a)-g.scalar(&self.scratch,p-a))).normalize_or_zero();
                let strength=self.settings.vorticity+if fire {self.fuel[i]*self.settings.flame_vorticity}else{0.};
                let force=grad.cross(Vec3::from_array(self.v1[i]))*strength*dt
                    /(self.settings.frame_dt/self.settings.time_scale);
                *velocity = (Vec3::from_array(*velocity)+force).to_array();
            }
            for a in 0..3 {
                let left=g.adjacent(i,c,a,false).unwrap_or(i);
                if self.valid[left]==0 || self.outflow[left]<0. {continue;}
                let buoyancy = |j: usize| self.settings.buoyancy[0] * self.density[j] + self.settings.buoyancy[1] * self.heat[j];
                velocity[a]-=self.settings.gravity[a]*dt*0.5*(buoyancy(i)+buoyancy(left));
                if !self.external_force.is_empty() {
                    velocity[a]+=0.5*(self.external_force[i][a]+self.external_force[left][a]);
                }
                if !self.source_velocity.is_empty() {
                    velocity[a] = add_if_lower(velocity[a], 0.5 * (self.source_velocity[i][a] + self.source_velocity[left][a]));
                }
            }
        });
        self.project(dt);
    }

    fn seed_particles(&mut self) {
        let g = self.grid;
        let m = self.settings.particle_number;
        let scale = 1. / m as f32;
        let jitter=self.settings.particle_randomness*scale;
        let first=self.particles.len();
        let mut random=MantaRandom::new(self.settings.seed as u32);
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let i=row+x;
                if self.inflow[i] >= 1.733 || self.valid[i] == 0 { continue; }
                let c = Vec3::new(x as f32+0.5,y as f32+0.5,z as f32+0.5) - Vec3::splat(0.5);
                for z in 0..m { for y in 0..m { for x in 0..m {
                    let p = c + (Vec3::new(x as f32,y as f32,z as f32)+Vec3::splat(0.5))*scale
                        + jitter * Vec3::from_array(std::array::from_fn(|_|1.-2.*random.real()));
                    if g.scalar(&self.inflow,p) <= 0. {
                        let velocity=if self.source_velocity.is_empty() {[0.;3]}
                            else {g.centered_vector(&self.source_velocity,p).to_array()};
                        self.particles.push(Particle { position:p.to_array(), velocity, ..Particle::default() });
                    }
                } } }
            }
        }}
        insert_buffered(&mut self.particles,first,self.settings.particle_limit,9832);
    }

    fn liquid(&mut self, dt: f32, first:bool) {
        let g = self.grid;
        extend_levelset(g,&mut self.inflow,&mut self.counts,&mut self.band_queue,6,-1.);
        extend_levelset(g,&mut self.inflow,&mut self.counts,&mut self.band_queue,3,1.);
        if !self.source_velocity.is_empty() {
            extrapolate_centered(g,&self.inflow,&mut self.source_velocity,&mut self.fluid,&mut self.band_queue,true,6);
        }
        let new = self.particles.len();
        self.seed_particles();
        // Domain walls constrain the velocity and particle positions, not the liquid SDF.
        // Mantaflow only subtracts the mesh effector SDF before advecting liquid.
        let obstacle_mesh = self.has_obstacle_mesh.then_some(self.scratch2.as_slice());
        update(&mut self.levelset, |i, phi| {
            *phi = phi.min(self.inflow[i]);
            if let Some(obstacle) = obstacle_mesh { *phi = phi.max(-obstacle[i]); }
        });
        if first {
            self.previous_levelset.copy_from_slice(&self.levelset);
            self.previous_velocity.copy_from_slice(&self.velocity);
        }
        let limits = Vec3::from_array(g.dims.map(|x| (x - 1) as f32));
        let clearance = self.settings.fractions.is_some().then_some(self.settings.obstacle_distance).unwrap_or(0.);
        let radius = (self.settings.particle_radius+0.01)*0.5*3f32.sqrt();
        update(&mut self.particles, |i, part| {
            if part.flags&PARTICLE_DELETED!=0 {return;}
            let p = Vec3::from_array(part.position);
            let sample = |p| {
                if self.settings.delete_in_obstacle
                    && !g.containing(p).is_some_and(|i| self.valid[i] != 0 && !g.boundary(g.coord(i)))
                {
                    None
                } else {
                    Some(g.velocity(&self.velocity, p))
                }
            };
            let integrate = || {
                let k1 = sample(p)?;
                let k2 = sample(p+0.5*dt*k1)?;
                let k3 = sample(p+0.5*dt*k2)?;
                let k4 = sample(p+dt*k3)?;
                Some(p + (dt/6.)*(k1+2.*k2+2.*k3+k4))
            };
            let Some(mut q) = (if i<new {integrate()} else {Some(p)}) else {
                part.flags|=PARTICLE_DELETED;
                return;
            };
            if i<new && self.settings.delete_in_obstacle
                && !g.containing(q).is_some_and(|i| self.valid[i] != 0 && !g.boundary(g.coord(i)))
            {
                part.flags|=PARTICLE_DELETED;
                return;
            }
            if g.containing(q).is_none() { q = q.clamp(Vec3::ZERO, limits); }
            if clearance > 0. && let Some(obstacle) = obstacle_mesh {
                q = push_from_obstacle(g, obstacle, q, clearance);
            }
            q = push_from_obstacle(g, &self.obstacle, q, 0.);
            part.position = q.to_array();
        });
        retain_primary_particles(&mut self.particles,&mut self.primary_delete_chunk,|p|g.containing(Vec3::from_array(p.position)).is_some_and(|i|self.valid[i]!=0 && self.outflow[i]>=0.));
        fill(&mut self.fluid,|i|u8::from(self.levelset[i]<=0. && self.valid[i]!=0 && self.outflow[i]>=0.));
        fill_cells(g, &mut self.scratch, |i,c| {
            if g.boundary(c) {return 1.;}
            let p=Vec3::from_array(c.map(|x|x as f32+0.5));
            g.scalar(&self.levelset,p-dt*g.centered(&self.velocity,i,c))+1.
        });
        std::mem::swap(&mut self.scratch,&mut self.levelset);
        crate::grid::advect_liquid_mac(g,&self.fluid,dt,&mut self.velocity,&mut self.old,&mut self.v2);
        self.particle_levelset.fill(f32::INFINITY);
        self.v1.fill([0.;3]);
        self.weights.fill([0.;3]);
        let apic = self.settings.mode == Mode::Apic;
        let distance_limit_sq = 4. * radius * radius;
        for part in &self.particles {
            if part.flags&PARTICLE_DELETED!=0 {continue;}
            let p = Vec3::from_array(part.position);
            let center = p.floor().to_array().map(|v|v as usize);
            let radius_cells = radius as usize + 1;
            let lo: [usize;3] = std::array::from_fn(|a|center[a].saturating_sub(radius_cells));
            let hi: [usize;3] = std::array::from_fn(|a|center[a].saturating_add(radius_cells).min(g.dims[a]-1));
            for z in lo[2]..=hi[2] {
                let zf=z as f32+0.5;
                for y in lo[1]..=hi[1] {
                    let yf=y as f32+0.5;
                    let base=y*g.stride[1]+z*g.stride[2];
                    for x in lo[0]..=hi[0] {
                        let i = base+x;
                        let d=(Vec3::new(x as f32+0.5,yf,zf)-p).length_squared();
                        if d < distance_limit_sq {
                            self.particle_levelset[i] = self.particle_levelset[i].min(d);
                        }
                    }
                }
            }
            for a in 0..3 {
                if apic {
                    let (ids,w,coords) = g.stencil(p,Vec3::splat(0.5)-0.5*AXIS[a]);
                    let c = Vec3::from_array(part.affine[a]);
                    for j in 0..8 {
                        let value = part.velocity[a] + c.dot(coords[j]-p);
                        self.v1[ids[j]][a] += w[j]*value;
                        self.weights[ids[j]][a] += w[j];
                    }
                } else {
                    let (ids,w)=g.stencil_weights(p,Vec3::splat(0.5)-0.5*AXIS[a]);
                    for j in 0..8 {
                        let value = part.velocity[a] + 0.;
                        self.v1[ids[j]][a] += w[j]*value;
                        self.weights[ids[j]][a] += w[j];
                    }
                }
            }
        }
        update_pair_cells(g, &mut self.particle_levelset, &mut self.levelset, |_, c, particle, phi| {
            *particle = if g.boundary(c) { 0.5 } else { finish_particle_levelset(*particle, radius) };
            *phi = phi.min(*particle);
        });
        extend_levelset(g,&mut self.levelset,&mut self.counts,&mut self.band_queue,5,-1.);
        extend_levelset(g,&mut self.levelset,&mut self.counts,&mut self.band_queue,3,1.);
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let c=[x,y,z];
                let i=row+x;
                if g.boundary(c) {
                    let inner=std::array::from_fn(|a|c[a].clamp(1,g.dims[a]-2));
                    self.levelset[i]=self.levelset[g.index(inner)];
                }
                if self.outflow[i]<0. {self.levelset[i]=0.5;}
                self.fluid[i]=u8::from(self.levelset[i]<=0. && self.valid[i]!=0);
            }
        }}
        if apic {
            for (v, (&sum,&weight)) in self.velocity.iter_mut().zip(self.v1.iter().zip(&self.weights)) {
                *v=std::array::from_fn(|a|if weight[a]>0. {sum[a]/weight[a]}else{0.});
            }
        }else{
            for (v,w) in self.v1.iter_mut().zip(&self.weights) {
                for a in 0..3 {if w[a]>0. {v[a]/=w[a];}}
            }
            self.extend_particle_velocities();
        }
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let c=[x,y,z];
                let i=row+x;
                let cell=Vec3::new(x as f32+0.5,y as f32+0.5,z as f32+0.5);
                for a in 0..3 {
                    let face=cell-0.5*AXIS[a];
                    if !apic && self.weights[i][a]>0. && g.scalar(&self.levelset,face)>= -2. {self.velocity[i][a]=self.v1[i][a];}
                    self.old[i][a] = self.velocity[i][a];
                    if !g.boundary(c) && self.valid[i]!=0 {
                        let j=i-g.stride[a];
                        if self.valid[j]==0 || (self.fluid[i]==0 && self.fluid[j]==0) {continue;}
                        self.velocity[i][a]+=dt*self.settings.gravity[a];
                        if !self.external_force.is_empty() {
                            self.velocity[i][a]+=0.5*(self.external_force[i][a]+self.external_force[i-g.stride[a]][a]);
                        }
                    }
                }
            }
        }}
        let cut_cells = self.settings.fractions.is_some();
        self.extrapolate_mac(2, cut_cells);
        if self.settings.diffusion > 0. {
            self.set_liquid_walls(cut_cells);
            self.viscosity.diffuse(g, &self.valid, &mut self.velocity, self.settings.diffusion * dt);
        }
        self.set_liquid_walls(cut_cells);
        if self.settings.viscosity > 0. {
            self.viscosity.stress(g,&self.levelset,&self.valid,&mut self.velocity,dt,self.settings.viscosity);
        }
        self.set_liquid_walls(cut_cells);
        self.project(dt);
        self.extrapolate_mac(4, cut_cells);
        self.set_liquid_walls(cut_cells);
        if !cut_cells {
            self.extrapolate_mac(4, false);
        }
        self.counts.fill(0);
        let max = self.settings.particle_maximum;
        retain_primary_particles(&mut self.particles,&mut self.primary_delete_chunk,|p| {
            let pos = Vec3::from_array(p.position);
            let Some(i)=g.containing(pos) else {return false;};
            let phi=g.scalar(&self.levelset,pos);
            let band=self.settings.particle_band;
            if phi>0. || (band>0. && phi< -band) {return false;}
            if self.counts[i]>max && phi<= -2.*radius {return false;}
            self.counts[i]+=1;
            true
        });
        let first=self.particles.len();
        let mut random=MantaRandom::new(self.settings.seed as u32);
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let i=row+x;
                let phi=self.levelset[i];
                if self.fluid[i]==0 || self.obstacle[i]<0. || phi> -2.*radius || (self.settings.particle_band>0. && phi< -self.settings.particle_band) {continue;}
                let cell = [x,y,z];
                for _ in self.counts[i]..self.settings.particle_minimum {
                    let position = cell.map(|c| c as f32 + random.real());
                    self.particles.push(Particle{position,velocity:g.velocity(&self.velocity,Vec3::from_array(position)).to_array(),..Particle::default()});
                }
            }
        }}
        insert_buffered(&mut self.particles,first,self.settings.particle_limit,9832);
        let flip = self.settings.flip_ratio;
        update(&mut self.particles, |_, p| {
            if p.flags&PARTICLE_DELETED!=0 {return;}
            let pos = Vec3::from_array(p.position);
            let pic = g.velocity(&self.velocity, pos);
            p.velocity = if apic {
                p.affine = std::array::from_fn(|a| g.component_gradient(&self.velocity, pos, a));
                pic
            } else {
                let before = Vec3::from_array(p.velocity);
                let delta = pic - g.velocity(&self.old, pos);
                flip * (before + delta) + (1. - flip) * pic
            }.to_array();
        });
    }

    fn extend_particle_velocities(&mut self) {
        let g=self.grid;
        for a in 0..3 {
            for z in 0..g.dims[2] {for y in 0..g.dims[1] {
                let row=g.index([0,y,z]);
                for x in 0..g.dims[0] {
                    let i=row+x;
                    let w=&mut self.weights[i];
                    if !g.boundary([x,y,z]) && w[a]>0. {w[a]=1.;}
                }
            }}
            // Only the preceding layer is read; each pass can update in place.
            for depth in [1.,2.] {
                for z in 0..g.dims[2] {for y in 0..g.dims[1] {
                    let row=g.index([0,y,z]);
                    for x in 0..g.dims[0] {
                        let i=row+x;
                        if self.weights[i][a]!=0. || g.boundary([x,y,z]) {continue;}
                        let mut sum=0.;
                        let mut count=0;
                        for s in g.stride {
                            for j in [i+s,i-s] {
                                if self.weights[j][a]==depth {
                                    sum+=self.v1[j][a];
                                    count+=1;
                                }
                            }
                        }
                        if count!=0 {
                            self.weights[i][a]=depth+1.;
                            self.v1[i][a]=sum/count as f32;
                        }
                    }
                }}
            }
        }
    }

    fn set_liquid_walls(&mut self, cut_cells: bool) {
        let g = self.grid;
        let fluid = &self.fluid;
        let valid = &self.valid;
        if !cut_cells {
            update_cells(g, &mut self.velocity, |i, c, v| {
                let solid = valid[i] == 0;
                if solid || fluid[i] != 0 {
                    for (a, va) in v.iter_mut().enumerate() {
                        if let Some(j) = g.adjacent(i, c, a, false)
                            && (valid[j] == 0 || (solid && fluid[j] != 0))
                        {
                            *va = self.wall[i][a];
                        }
                    }
                }
            });
            return;
        }
        let phi = &self.obstacle;
        let velocity = &self.velocity;
        fill_cells(g, &mut self.v1, |i,c| {
            let solid = valid[i] == 0;
            let mut v = velocity[i];
            if (!solid && fluid[i] == 0) || g.boundary(c) {
                return v;
            }
            for (a, va) in v.iter_mut().enumerate() {
                let j = i - g.stride[a];
                if !solid && valid[j] != 0 {
                    continue;
                }
                let pair = 0.5 * (phi[i] + phi[j]);
                let normal = Vec3::from_array(std::array::from_fn(|b| {
                    if b == a {
                        phi[i] - phi[j]
                    } else {
                        let d = g.stride[b];
                        0.5 * (pair + 0.5 * (phi[i + d] + phi[j + d]))
                            - 0.5 * (pair + 0.5 * (phi[i - d] + phi[j - d]))
                    }
                })).normalize_or_zero();
                let face_v = Vec3::from_array(std::array::from_fn(|b| {
                    if b == a {
                        *va
                    } else {
                        let d = g.stride[b];
                        0.25 * (velocity[i][b] + velocity[j][b] + velocity[i + d][b] + velocity[j + d][b])
                    }
                }));
                *va -= normal.dot(face_v) * normal[a];
            }
            v
        });
        std::mem::swap(&mut self.velocity, &mut self.v1);
    }

    fn extrapolate_mac(&mut self, distance: u8, into_obstacles: bool) {
        let g = self.grid;
        let fluid = &self.fluid;
        let valid = &self.valid;
        let layer = &mut self.counts;
        let queue = &mut self.band_queue;
        for (axis, stride) in g.stride.into_iter().enumerate() {
            layer.fill(0);
            queue.clear();
            for z in 0..g.dims[2] {for y in 0..g.dims[1] {
                let row=g.index([0,y,z]);
                for x in 0..g.dims[0] {
                    let i=row+x;
                    if g.boundary([x,y,z]) { continue; }
                    let j = i - stride;
                    if (fluid[i] != 0 || fluid[j] != 0)
                        && (!into_obstacles || (valid[i] != 0 && valid[j] != 0))
                    {
                        layer[i] = 1;
                        queue.push(i);
                    }
                }
            }}
            let mut start = 0;
            for level in 1..=usize::from(distance) {
                let end = queue.len();
                if start == end { break; }
                for index in start..end {
                    let i = queue[index];
                    for j in g.neighbors(i, g.coord(i)) {
                        if layer[j] != 0 { continue; }
                        let c = g.coord(j);
                        if g.boundary(c) { continue; }
                        let (sum, count) = g.neighbors(j, c).filter(|&k| layer[k] == level)
                            .fold((0., 0u8), |(sum, count), k| (sum + self.velocity[k][axis], count + 1));
                        self.velocity[j][axis] = sum / f32::from(count);
                        layer[j] = level + 1;
                        queue.push(j);
                    }
                }
                start = end;
            }
        }
        // knExtrapolateIntoBnd: the last boundary axis supplies the vector,
        // inward components are clipped in solids, and the axis count divides.
        self.v1.copy_from_slice(&self.velocity);
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let c=[x,y,z];
                let i=row+x;
                let mut value = [0.; 3];
                let mut axes = 0u8;
                for a in 0..3 {
                    let inward = if c[a] == 0 { i + g.stride[a] }
                        else if c[a] + 1 == g.dims[a] { i - g.stride[a] }
                        else { continue };
                    value = self.v1[inward];
                    if self.valid[i] == 0 && (if c[a] == 0 { value[a] < 0. } else { value[a] > 0. }) {
                        value[a] = 0.;
                    }
                    axes += 1;
                }
                if axes > 0 {
                    self.velocity[i] = value.map(|v| v / f32::from(axes));
                }
            }
        }}
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn gas_particle_outflow_clears_only_its_source_map_in_source_order() {
        let settings=Settings{dims:[10;3],gravity:[0.;3],..Settings::default()};
        let mut inflow=Source::new(Behavior::Inflow);
        inflow.density=1.;
        let near=[3.5;3];
        let far=[7.5,3.5,3.5];
        assert!(inflow.rasterize_particles(settings.dims,[(near,[0.;3]),(far,[0.;3])],None,false));
        let mut outflow=Source::new(Behavior::Outflow);
        assert!(outflow.rasterize_particles(settings.dims,[(near,[0.;3])],None,false));
        let mut sources=[inflow,outflow];
        let mut solver=Solver::new(settings.clone()).unwrap();
        solver.step(&sources);
        let i=solver.grid.index([3;3]);
        let j=solver.grid.index([7,3,3]);
        assert_eq!([solver.density[i],solver.density[j]],[0.,1.]);

        sources.swap(0,1);
        let mut solver=Solver::new(settings).unwrap();
        solver.step(&sources);
        assert_eq!([solver.density[i],solver.density[j]],[1.,1.]);
    }

    #[test]
    fn liquid_particle_levelset_matches_per_splat_square_root() {
        for radius in [0.875_f32, 0., -0., -1., f32::INFINITY, f32::NEG_INFINITY, f32::NAN] {
            let limit = 4. * radius * radius;
            for distances in [
                &[1.5_f32, 0.25, 2., 0.125, 3., 0.25][..],
                &[0.875 * 0.875, 0.0, 0.0],
                &[f32::NAN, f32::INFINITY, 17.],
                &[],
            ] {
                let mut reference = radius;
                let mut distance_sq = f32::INFINITY;
                for &d in distances {
                    if d < limit {
                        reference = reference.min(d.sqrt() - radius);
                        distance_sq = distance_sq.min(d);
                    }
                }
                assert_eq!(finish_particle_levelset(distance_sq, radius).to_bits(), reference.to_bits());
            }
        }
    }

    #[test]
    fn liquid_compacts_deleted_particles_from_tail() {
        let mut particles=(0..6).map(|i|Particle {
            position:[i as f32,0.,0.],
            velocity:[0.,i as f32,0.],
            ..Particle::default()
        }).collect();
        retain_primary_particles(&mut particles,&mut 0,|p|!matches!(p.position[0] as i32,1|4));
        let cache_order=particles.iter().map(|p|(p.position[0],p.velocity[1])).collect::<Vec<_>>();
        assert_eq!(cache_order,[(0.,0.),(5.,5.),(2.,2.),(3.,3.)]);
    }

    #[test]
    fn liquid_keeps_deleted_particle_slots_until_next_compaction() {
        let mut particles=(0..44).map(|i|Particle{position:[i as f32,0.,0.],..Particle::default()}).collect::<Vec<_>>();
        let mut chunk=0;
        retain_primary_particles(&mut particles,&mut chunk,|p|p.position[0]!=0.);
        assert_eq!(particles[0].position[0],43.);
        retain_primary_particles(&mut particles,&mut chunk,|p|!matches!(p.position[0] as u32,1|2));
        assert_eq!(particles.len(),43);
        assert_eq!((particles[1].flags,particles[2].flags),(PARTICLE_DELETED,PARTICLE_DELETED));
        retain_primary_particles(&mut particles,&mut chunk,|p|p.position[0]!=3.);
        let positions=particles[..4].iter().map(|p|p.position[0]).collect::<Vec<_>>();
        assert_eq!(positions,[43.,42.,41.,40.]);
        assert_eq!(particles.len(),40);
    }

    #[test]
    fn liquid_cut_cell_boundary_preserves_sloping_wall_tangent() {
        let mut s = Solver::new(Settings {
            dims: [6; 3],
            mode: Mode::Flip,
            fractions: Some(0.05),
            ..Settings::default()
        }).unwrap();
        let g = s.grid;
        for i in 0..g.len {
            let [x, y, _] = g.coord(i);
            s.obstacle[i] = (x + y) as f32 - 4.5;
            s.valid[i] = u8::from(x + y >= 5);
            s.fluid[i] = s.valid[i];
        }
        s.velocity.fill([3., 1., 2.]);
        s.set_liquid_walls(true);
        let v = s.velocity[g.index([3, 2, 2])];
        assert!((v[0] - 1.).abs() < 1e-6 && (v[1] + 1.).abs() < 1e-6);
        assert_eq!(v[2], 2.);
        assert_eq!(s.velocity[g.index([4, 4, 2])], [3., 1., 2.]);
    }
}
