use super::refined;
use crate::{Solver, grid::{Grid, advect, advect_centered_vec, fill, fill_cells}, solver::MantaRandom};
use glam::Vec3;
use std::sync::LazyLock;

const TILE:usize=128;
const TILE_CELLS:usize=TILE*TILE*TILE;
const DOWN:[f32;32]=[
    0.000334,-0.001528,0.000410,0.003545,-0.000938,-0.008233,0.002172,0.019120,
    -0.005040,-0.044412,0.011655,0.103311,-0.025936,-0.243780,0.033979,0.655340,
    0.655340,0.033979,-0.243780,-0.025936,0.103311,0.011655,-0.044412,-0.005040,
    0.019120,0.002172,-0.008233,-0.000938,0.003546,0.000410,-0.001528,0.000334,
];
const UP:[f32;4]=[0.25,0.75,0.75,0.25];

// Low-pass in separable lines. A single half-line buffer is enough even with
// an in-place destination because the downsample precedes every upsample.
fn lowpass(g:Grid,field:&mut[f32],half:&mut[f32],periodic:bool) {
    for a in 0..3 {
        let n=g.dims[a];
        if n<2 {continue;}
        let stride=g.stride[a];
        let bound=|i:isize,n:usize|if periodic {i.rem_euclid(n as isize) as usize}else{i.clamp(0,n as isize-1) as usize};
        let b=(a+1)%3;
        let c=(a+2)%3;
        for k in 0..g.dims[c] {for j in 0..g.dims[b] {
            let base=j*g.stride[b]+k*g.stride[c];
            for (i,dst) in half[..n/2].iter_mut().enumerate() {
                let left=2*i as isize-16;
                let mut x=0.;
                for (tap,&w) in DOWN.iter().enumerate() {
                    x+=w*field[base+stride*bound(left+tap as isize,n)];
                }
                *dst=x;
            }
            for i in 0..n {
                let left=(i/2) as isize-1;
                let mut x=0.;
                for (tap,&w) in UP.iter().enumerate() {x+=0.5*w*half[bound(left+tap as isize,n/2)];}
                field[base+i*stride]=x;
            }
        }}
    }
}

struct WaveletTile {samples:Box<[[f32;3]]>,offset:Vec3}
static WAVES:LazyLock<WaveletTile>=LazyLock::new(||{
        let mut rng=MantaRandom::new(13_322_223);
        let mut samples=vec![[0.;3];TILE_CELLS].into_boxed_slice();
        let mut tile=vec![0.;TILE_CELLS];
        let mut coarse=vec![0.;TILE_CELLS];
        let g=Grid::new([TILE;3]).unwrap();
        let mut half=[0.;TILE/2];
        for channel in 0..3 {
            for x in &mut tile {
                let r=(f64::from(rng.integer())+0.5)/4294967296.;
                let angle=std::f64::consts::TAU*(f64::from(rng.integer())/4294967296.);
                *x=((-2.*(1.-r).ln()).sqrt()*angle.cos()) as f32;
            }
            coarse.copy_from_slice(&tile);
            lowpass(g,&mut coarse,&mut half,true);
            for (x,y) in tile.iter_mut().zip(&coarse) {*x-=y;}
            // Mantaflow's odd-offset tile walks X outermost here, unlike storage.
            fill(&mut coarse,|i| {
                let [z,y,x]=g.coord(i);
                tile[g.index([(x+65)&127,(y+65)&127,(z+65)&127])]
            });
            for (x,y) in tile.iter_mut().zip(&coarse) {*x+=y;}
            for (sample,&value) in samples.iter_mut().zip(&tile) {sample[channel]=value;}
        }
        let mut rng=MantaRandom::new(265);
        let offset=Vec3::new(rng.real(),rng.real(),rng.real()).normalize_or_zero();
        WaveletTile{samples,offset}
});

impl WaveletTile {
    #[inline(always)]
    fn curl(&self,p:Vec3,scale:Vec3,res:f32,time:f32)->Vec3 {
        let pos=(p/res+self.offset+Vec3::splat(time))*scale;
        let q=pos-Vec3::splat(0.5);
        let center=q.ceil();
        let t=(center-q).to_array();
        let center=center.to_array().map(|v|v as i32);
        let shape=t.map(|v|{let left=0.5*v*v;let right=0.5*(1.-v)*(1.-v);[left,1.-left-right,right]});
        let derivative=t.map(|v|[-v,2.*v-1.,1.-v]);
        let xs=[-1,0,1].map(|d|((center[0]+d)&127) as usize);
        let ys=[-1,0,1].map(|d|((center[1]+d)&127) as usize*TILE);
        let zs=[-1,0,1].map(|d|((center[2]+d)&127) as usize*TILE*TILE);
        // Only six partial derivatives contribute to the curl. Keep each
        // reduction's original z, y, x order and multiplication grouping.
        let (mut ax,mut ay,mut bx,mut bz,mut cy,mut cz)=(0.,0.,0.,0.,0.,0.);
        for z in 0..3 {for y in 0..3 {
            let base=zs[z]+ys[y];
            let (wy,wz)=(shape[1][y],shape[2][z]);
            let (dy,dz)=(derivative[1][y],derivative[2][z]);
            for (x,&offset) in xs.iter().enumerate() {
                let i=base+offset;
                let wx=shape[0][x];
                let dx=derivative[0][x]*wy*wz;
                let dy=wx*dy*wz;
                let dz=wx*wy*dz;
                let [a,b,c]=self.samples[i];
                ax+=dx*a;
                ay+=dy*a;
                bx+=dx*b;
                bz+=dz*b;
                cy+=dy*c;
                cz+=dz*c;
            }
        }}
        Vec3::new(ay-bz,cz-ax,bx-cy)
    }
}

/// Persistent high-resolution fields and the pair of animated UV grids.
#[derive(Default)]
pub struct NoiseBuilder {
    pub density:Vec<f32>,
    pub fuel:Vec<f32>,
    pub react:Vec<f32>,
    pub flame:Vec<f32>,
    zero_fire:Vec<f32>,
    pub color:[Vec<f32>;3],
    pub uv:[Vec<[f32;3]>;2],
    uv_origin:[i32;3],
    velocity:Vec<[f32;3]>,
    scalar:[Vec<f32>;2],
    uv_scratch:[Vec<[f32;3]>;2],
    valid:Vec<u8>,
    energy:Vec<f32>,
    filtered:Vec<f32>,
    half:Vec<f32>,
    mask:Vec<u8>,
    depth:Vec<u8>,
}

impl NoiseBuilder {
    pub fn prepare(&mut self,base_dims:[usize;3],scale:usize,fire:bool)->Option<[usize;3]> {
        let g=Grid::new(base_dims)?;
        let h=refined(g,scale)?;
        if self.uv[0].len()!=g.len {
            for uv in &mut self.uv {
                uv.resize(g.len,[0.;3]);
                let origin=self.uv_origin;
                fill(uv,|i|std::array::from_fn(|a|g.coord(i)[a] as f32+origin[a] as f32));
            }
        }
        self.density.resize(h.len,0.);
        for f in &mut self.scalar {f.resize(h.len,0.);}
        if fire {
            if self.fuel.is_empty() {self.fuel=std::mem::take(&mut self.zero_fire);}
            for f in [&mut self.fuel,&mut self.react,&mut self.flame] {f.resize(h.len,0.);}
        }
        for f in &mut self.uv_scratch {f.resize(g.len,[0.;3]);}
        self.velocity.resize(h.len,[0.;3]);
        self.valid.resize(h.len,0);
        self.energy.resize(g.len,0.);
        self.filtered.resize(g.len,0.);
        self.half.resize(*g.dims.iter().max()?/2,0.);
        self.mask.resize(g.len,0);
        self.depth.resize(g.len,0);
        Some(h.dims)
    }

    pub fn fire_cache(&self)->[&[f32];3] {
        if self.fuel.is_empty() {[self.zero_fire.as_slice();3]}
        else {[&self.flame,&self.fuel,&self.react]}
    }

    pub fn enable_colors(&mut self,tint:[f32;3]) {
        if self.color[0].is_empty(){
            for (dst,c) in self.color.iter_mut().zip(tint) {dst.extend(self.density.iter().map(|d|c*d));}
        }
    }

    pub(crate) fn contains(&self,coord:[usize;3],base_dims:[usize;3],scale:usize,threshold:f32)->bool {
        if self.density.is_empty() {return false;}
        let Some(high)=Grid::new(base_dims).and_then(|g|refined(g,scale)) else{return false;};
        if self.density.len()!=high.len {return false;}
        let [x,y,z]=coord.map(|n|n*scale);
        for z in z..z+scale {for y in y..y+scale {
            let start=high.index([x,y,z]);
            if (start..start+scale).any(|i|self.density[i].max(self.fuel.get(i).copied().unwrap_or(0.))>=threshold) {return true;}
        }}
        false
    }

    pub fn regrid(&mut self,old_dims:[usize;3],dims:[usize;3],origin:[i32;3],offset:[i64;3],scale:usize)->Option<()> {
        let g=Grid::new(dims)?;
        let old=Grid::new(old_dims)?;
        self.uv_origin=origin;
        if self.density.is_empty() {return Some(());}
        if old_dims==dims && offset==[0;3] {return Some(());}
        let high=refined(g,scale)?;
        let old_high=refined(old,scale)?;
        let high_offset=offset.map(|n|n.saturating_mul(scale as i64));
        for field in [&mut self.density,&mut self.fuel,&mut self.react,&mut self.flame].into_iter().chain(&mut self.color) {
            crate::grid::remap_column(field,&mut self.scalar[0],old_high,high,high_offset,0.);
        }
        for uv in &mut self.uv {
            if uv.is_empty() {continue;}
            let scratch=&mut self.uv_scratch[0];
            scratch.resize(g.len,[0.;3]);
            fill(scratch,|i|std::array::from_fn(|a|g.coord(i)[a] as f32+origin[a] as f32));
            if old.len>1 && g.len>1 {crate::grid::copy_overlap(old,uv,g,scratch,offset);}
            std::mem::swap(uv,scratch);
        }
        Some(())
    }

    pub fn step(&mut self,solver:&Solver,scale:usize,base_resolution:[usize;3],offset:usize,strength:f32,spatial:f32,temporal:f32,use_obstacle:bool,use_fire:bool,tint:[f32;3])->Option<[usize;3]> {
        let g=Grid::new(solver.settings.dims)?;
        let initialize=self.uv[0].is_empty();
        let fire=solver.fuel.iter().any(|&v|v>0.) || self.fuel.iter().any(|&v|v>0.);
        let fire_storage=fire || !self.fuel.is_empty();
        let h=Grid::new(self.prepare(g.dims,scale,fire_storage)?)?;
        // Blender can request fire cache columns even if no cell has fuel.
        // Such columns share one zero grid until combustion actually begins.
        if use_fire && !fire_storage {self.zero_fire.resize(h.len,0.);}
        if !solver.color[0].is_empty() {self.enable_colors(tint);}
        if g.len==1 {return Some(h.dims);}
        if initialize && offset!=0 {
            for uv in &mut self.uv {fill(uv,|i|g.coord(i).map(|n|n as f32-offset as f32));}
        }
        let zoom=scale as f32;
        let dt=solver.settings.frame_dt;
        let mut phase_weights=[0.;2];
        let mut phase=[0.;2];
        let reset=10.*dt;
        let time=solver.time+dt;
        let fold_phase=|t:f32|(t/reset)%1.;
        for i in 0..2 {
            phase[i]=fold_phase(time+i as f32*0.5*reset);
            let w=2.*phase[i];
            phase_weights[i]=if w>1. {2.-w}else{w};
        }
        let norm=phase_weights[0]+phase_weights[1];
        let (lo,hi)=solver.window;
        let first_cell=g.index(lo);
        let [first,result]=&mut self.uv_scratch;
        for i in 0..2 {
            let uv=&mut self.uv[i];
            advect_centered_vec(g,&solver.velocity,solver.valid_cells(),solver.dt,uv,first,result);
            if phase[i]<fold_phase(time+i as f32*0.5*reset-solver.dt) {
                let origin=self.uv_origin;
                fill(uv,|j|std::array::from_fn(|a|g.coord(j)[a] as f32+origin[a] as f32-offset as f32));
            }
            uv[first_cell]=[if norm>1e-6 {phase_weights[i]/norm}else{1.},0.,0.];
        }
        let low_valid=solver.valid_cells();
        let use_outflow=solver.outflow.iter().any(|&v|v<0.);
        let high_lo=lo.map(|n|n*scale);
        let high_hi=hi.map(|n|n*scale);
        fill_cells(h,&mut self.valid,|_,c|{
            if (0..3).any(|a|c[a]<=high_lo[a] || c[a]+1>=high_hi[a]) {return 0;}
            if use_obstacle || use_outflow {
                let p=Vec3::from_array(c.map(|v|v as f32+0.5))/zoom;
                if (use_obstacle && g.scalar(&solver.obstacle,p)<0.) ||
                    (use_outflow && g.scalar(&solver.outflow,p)<0.) {return 0;}
            }
            1
        });
        self.compute_energy(g,solver,low_valid);
        let (mut has_inflow,mut has_emission)=(false,false);
        let (mut inflow_lo,mut inflow_hi)=( [usize::MAX;3],[0;3]);
        let (mut emission_lo,mut emission_hi)=( [usize::MAX;3],[0;3]);
        for z in 0..g.dims[2] {
            for y in 0..g.dims[1] {
                let row=g.index([0,y,z]);
                for x in 0..g.dims[0] {
                    let i=row+x;
                    if solver.inflow[i]<0. {
                        has_inflow=true;
                        inflow_lo=[inflow_lo[0].min(x),inflow_lo[1].min(y),inflow_lo[2].min(z)];
                        inflow_hi=[inflow_hi[0].max(x),inflow_hi[1].max(y),inflow_hi[2].max(z)];
                    }
                    if solver.emission[i]!=0. {
                        has_emission=true;
                        emission_lo=[emission_lo[0].min(x),emission_lo[1].min(y),emission_lo[2].min(z)];
                        emission_hi=[emission_hi[0].max(x),emission_hi[1].max(y),emission_hi[2].max(z)];
                    }
                }
            }
        }
        let expand=|(lo,hi):([usize;3],[usize;3])| (
            std::array::from_fn::<_,3,_>(|a|lo[a].saturating_sub(1)*scale),
            std::array::from_fn::<_,3,_>(|a|(hi[a]+2).saturating_mul(scale).saturating_sub(1)),
        );
        let inflow_box=has_inflow.then(||expand((inflow_lo,inflow_hi)));
        let emission_box=has_emission.then(||expand((emission_lo,emission_hi)));
        let includes=|(x,y,z):(usize,usize,usize),range:Option<([usize;3],[usize;3])>| range.is_some_and(|(lo,hi)|
            x>=lo[0] && y>=lo[1] && z>=lo[2] && x<=hi[0] && y<=hi[1] && z<=hi[2]);
        let colored=!self.color[0].is_empty();
        let valid=&self.valid;
        let [rate,smoke,_,_]=solver.settings.combustion;
        for z in 0..h.dims[2] {
            for y in 0..h.dims[1] {
                let row=h.index([0,y,z]);
                for x in 0..h.dims[0] {
                    let i=row+x;
                    if valid[i]==0 {
                        self.density[i]=0.;
                        if fire_storage {self.fuel[i]=0.;self.react[i]=0.;}
                        if colored {for c in &mut self.color {c[i]=0.;}}
                        continue;
                    }
                    let in_inflow=includes((x,y,z),inflow_box);
                    let in_emission=includes((x,y,z),emission_box);
                    if in_inflow || in_emission {
                        let p=Vec3::new(x as f32+0.5,y as f32+0.5,z as f32+0.5)/zoom;
                        if (in_inflow && g.scalar(&solver.inflow,p)<0.)
                            || (in_emission && g.scalar(&solver.emission,p)!=0.) {
                            self.density[i]=zoom*g.scalar(&solver.density_inflow,p);
                            if colored {
                                for (dst,src) in self.color.iter_mut().zip(&solver.color_inflow) {dst[i]=g.scalar(src,p);}
                            }
                            if fire {
                                self.fuel[i]=g.scalar(&solver.fuel_inflow,p);
                                self.react[i]=g.scalar(&solver.react_inflow,p);
                            }
                        }
                    }
                    if fire && !h.boundary([x,y,z]) {
                        let fuel=self.fuel[i];
                        self.fuel[i]=(fuel-rate*dt).max(0.);
                        self.react[i]*=if fuel>1e-6 {self.fuel[i]/fuel}else{0.};
                        let new_smoke=(0.5+(1.-fuel).max(0.)*0.5)*(fuel-self.fuel[i])*0.1*smoke;
                        let density=self.density[i]+new_smoke;
                        self.density[i]=density.clamp(0.,1.);
                        if colored && new_smoke>f32::EPSILON {
                            for (c,tint) in self.color.iter_mut().zip(solver.settings.flame_color) {
                                c[i]=(c[i]+tint*new_smoke)*(self.density[i]/density);
                            }
                        }
                    }
                    if let Some((frames,log))=solver.settings.dissolve {
                        let k=(solver.dt/(dt/solver.settings.time_scale))/frames.max(1.);
                        let old=self.density[i];
                        let factor = if log {
                            let f = 1. - k;
                            self.density[i] *= f;
                            Some(f)
                        } else {
                            self.density[i] = (old-k).max(0.);
                            (old > 0.).then(|| self.density[i]/old)
                        };
                        if colored && let Some(f) = factor {
                            for c in &mut self.color {c[i]*=f;}
                        }
                    }
                }
            }
        }

        let weight=&self.energy;
        let uv=&self.uv;
        let tile=(strength!=0.).then(||&*WAVES);
        // Here positions are positive grid coordinates. Their half-cell
        // subtraction is exact up to 2^23, or clamps to zero below 0.5.
        let shared_mac=g.dims.into_iter().all(|n|n<=1<<23);
        let noise_scale=Vec3::from_array(base_resolution.map(|n|n as f32))/spatial.max(1e-6);
        let high_res=(0..3).map(|a|hi[a]-lo[a]).max()? as f32*zoom;
        let time_anim=solver.time/high_res*temporal;
        let octaves=(zoom.log2()+0.5).floor().max(1.) as usize;
        fill_cells(h,&mut self.velocity,|i,c|{
            let cell=Vec3::from_array(c.map(|n|n as f32));
            let p=(cell+Vec3::splat(0.5))/zoom;
            let mut velocity=if scale==1 {solver.previous_velocity[i]}else{
                if shared_mac {g.centered_stencil(p).mac(&solver.previous_velocity)}
                else {g.interpolate_mac(&solver.previous_velocity,p)}
            };
            if let Some(tile)=tile.filter(|_|valid[i]!=0) {
                let stencil=(scale!=1).then(||g.centered_stencil(cell/zoom));
                let energy=stencil.as_ref().map_or_else(||weight[i],|s|s.scalar(weight));
                if energy!=0. {
                    let mut f=2.;
                    let mut amplitude=strength;
                    let uvs=uv.each_ref().map(|u|stencil.as_ref().map_or_else(||Vec3::from_array(u[i]),|s|s.vector(u)*zoom));
                    let mut v=Vec3::from_array(velocity);
                    for _ in 0..octaves {
                        for j in 0..2 {
                            let amp=amplitude*uv[j][first_cell][0];
                            if amp!=0. {v+=tile.curl(uvs[j]*f,noise_scale,high_res,time_anim)*amp*energy;}
                        }
                        amplitude*=0.06;
                        f*=2.;
                    }
                    velocity=v.to_array();
                }
            }
            velocity
        });
        let [first,result]=&mut self.scalar;
        for _ in 0..scale {
            advect(h,&self.velocity,valid,dt,&mut self.density,first,result);
            if colored {for c in &mut self.color {advect(h,&self.velocity,valid,dt,c,first,result);}}
            if fire {
                advect(h,&self.velocity,valid,dt,&mut self.fuel,first,result);
                advect(h,&self.velocity,valid,dt,&mut self.react,first,result);
            }
        }
        if fire {fill(&mut self.flame,|i|self.react[i].max(0.).sqrt());}
        else {self.flame.fill(0.);}
        Some(h.dims)
    }

    fn compute_energy(&mut self,g:Grid,solver:&Solver,valid:&[u8]) {
        fill_cells(g,&mut self.energy,|i,c|if valid[i]!=0 {0.5*g.centered(&solver.velocity,i,c).length_squared()}else{0.});
        self.mask.copy_from_slice(valid);
        self.depth.copy_from_slice(valid);
        for d in 1..=2 {
            for z in 0..g.dims[2] {for y in 0..g.dims[1] {
                let row=g.index([0,y,z]);
                for x in 0..g.dims[0] {
                    let i=row+x;
                    if self.depth[i]==0 && g.neighbors(i,[x,y,z]).any(|j|self.depth[j]==d) {
                        self.depth[i]=d+1;
                        self.mask[i]=1;
                    }
                }
            }}
        }
        self.depth.copy_from_slice(&self.mask);
        for d in 1..=6 {
            for z in 0..g.dims[2] {for y in 0..g.dims[1] {
                let row=g.index([0,y,z]);
                for x in 0..g.dims[0] {
                    let i=row+x;
                    if self.depth[i]!=0 {continue;}
                    let (e,n)=g.neighbors(i,[x,y,z]).filter(|&j|self.depth[j]==d).fold((0.,0),|(e,n),j|(e+self.energy[j],n+1));
                    if n>0 {self.depth[i]=d+1;self.energy[i]=e/n as f32;}
                }
            }}
        }
        self.filtered.copy_from_slice(&self.energy);
        lowpass(g,&mut self.filtered,&mut self.half,false);
        for (f,&e) in self.filtered.iter_mut().zip(&self.energy) {*f=(e-*f).abs().sqrt();}
        for z in 0..g.dims[2] {for y in 0..g.dims[1] {
            let row=g.index([0,y,z]);
            for x in 0..g.dims[0] {
                let c=[x,y,z];
                let i=row+x;
                if !g.boundary(c) {self.energy[i]=g.neighbors(i,c).map(|j|self.filtered[j]).sum::<f32>()/6.;}
            }
        }}
    }
}
