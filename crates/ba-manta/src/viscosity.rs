use glam::Vec3;
use crate::grid::{Grid,fill};

#[derive(Default)]
pub(crate) struct Viscosity {
    volume:Vec<f32>,
    weights:Vec<Weights>,
    result:Vec<[f32;3]>,
    residual:Vec<[f32;3]>,
    search:Vec<[f32;3]>,
    applied:Vec<[f32;3]>,
}

#[derive(Clone,Copy,Default)]
struct Weights {normal:f32,mass:[f32;3],shear:[f32;3]}

fn tet(mut p:[f32;4])->f32 {
    for (i,j) in [(0,1),(2,3),(0,2),(1,3),(1,2)] {
        if p[i]>p[j] {p.swap(i,j);}
    }
    let [a,b,c,d]=p;
    let cap=|a:f32,b:f32,c:f32,d:f32| a*a*a/((a-b)*(a-c)*(a-d));
    if d<=0. {1.}
    else if c<=0. {1.-cap(d,c,b,a)}
    else if b<=0. {
        let ac=a/(a-c);
        let ad=a/(a-d);
        let bd=b/(b-d);
        let bc=b/(b-c);
        ac*ad*(1.-bc)+ad*(1.-bd)*bc+bd*bc
    }else if a<=0. {cap(a,b,c,d)}else{0.}
}

fn cube(p:[f32;8])->f32 {
    if p.iter().all(|&v|v<=0.) {return 1.;}
    if p.iter().all(|&v|v>0.) {return 0.;}
    let t=|a,b,c,d|tet([p[a],p[b],p[c],p[d]]);
    (t(0,4,5,6)+t(0,5,1,3)+t(0,2,6,3)+t(5,6,7,3)+2.*t(0,6,5,3)
        +t(1,5,4,7)+t(1,4,0,2)+t(1,3,7,2)+t(4,7,6,2)+2.*t(1,7,4,2))/12.
}

impl Viscosity {
    fn prepare(&mut self,g:Grid) {
        for v in [&mut self.residual,&mut self.search,&mut self.applied] {
            v.resize(g.len,[0.;3]);
        }
    }

    pub(crate) fn stress(&mut self,g:Grid,phi:&[f32],valid:&[u8],vel:&mut[[f32;3]],dt:f32,viscosity:f32) {
        let Some(h)=Grid::new(g.dims.map(|n|n.saturating_mul(2))) else{return;};
        self.prepare(g);
        self.volume.resize(h.len,0.);
        self.weights.resize(g.len,Weights::default());
        let res=*g.dims.iter().max().unwrap() as f32;
        let offset=0.25/res;
        fill(&mut self.volume,|i|{
            let lower=Vec3::from_array(h.coord(i).map(|v|0.5*v as f32));
            let center=lower+Vec3::splat(offset);
            // A half-resolution cube crosses no base-grid interpolation knot in
            // its interior. Uniform-sign corners therefore need no tetrahedra.
            let mut values=[0.;8];
            for (j,v) in values.iter_mut().enumerate() {
                let p=center+offset*Vec3::new(if j&1==0 {-1.}else{1.},if j&2==0 {-1.}else{1.},if j&4==0 {-1.}else{1.});
                *v=g.scalar(phi,p);
            }
            cube(values)
        });
        let volume=&self.volume;
        fill(&mut self.weights,|i|{
            let c=g.coord(i);
            let weight=|shift:[bool;3]|{
                if (0..3).any(|a|shift[a] && c[a]==0) {return 0.;}
                let p=h.index(std::array::from_fn(|a|2*c[a]-usize::from(shift[a])));
                let mut sum=0.;
                for j in 0..8 {
                    let n=p+(j&1)+((j>>1)&1)*h.stride[1]+(j>>2)*h.stride[2];
                    sum+=volume[n];
                }
                sum*0.125
            };
            Weights{normal:weight([false;3]),mass:std::array::from_fn(|a|weight(std::array::from_fn(|b|b==a))),
                shear:std::array::from_fn(|a|weight(std::array::from_fn(|b|b!=a)))}
        });
        let dx=res.recip();
        let factor=(f64::from(dt)/(f64::from(dx)*f64::from(dx))) as f32;
        let stencil=Stress{grid:g,weights:&self.weights,valid,k:factor*viscosity};
        fill(&mut self.residual,|i|{
            let c=g.coord(i);
            std::array::from_fn(|a| {
                if g.boundary(c) || !stencil.open_face(i,c,a) {return 0.;}
                stencil.rhs(i,a,vel)
            })
        });
        self.result.resize(g.len,[0.;3]);
        self.result.fill([0.;3]);
        self.search.copy_from_slice(&self.residual);
        let mut rho=dot_components(&self.search,&self.residual).map(|r|r as f32);
        let mut running=rho.map(|r|r>0.);
        // Mantaflow advances three independent CG recurrences, but each
        // matrix product uses the search directions from all three axes.
        for _ in 0..(res*1.5) as usize {
            if !running.contains(&true) {break;}
            fill(&mut self.applied,|i|{
                let c=g.coord(i);
                std::array::from_fn(|a|if running[a] && !g.boundary(c) && stencil.open_face(i,c,a) {
                    stencil.row(i,a,|j,b| self.search[j][b])
                }else{0.})
            });
            let denominator=dot_components(&self.search,&self.applied).map(|d|d as f32);
            let alpha:[f32;3]=std::array::from_fn(|a|if running[a] && denominator[a]!=0. {rho[a]/denominator[a]}else{0.});
            for i in 0..g.len {for a in 0..3 {
                self.result[i][a]+=alpha[a]*self.search[i][a];
                self.residual[i][a]-=alpha[a]*self.applied[i][a];
            }}
            let next=dot_components(&self.residual,&self.residual).map(|r|r as f32);
            let beta:[f32;3]=std::array::from_fn(|a|{
                running[a] &= next[a]>=1e-9;
                if running[a] {next[a]/rho[a]}else{0.}
            });
            rho=next;
            for (p,r) in self.search.iter_mut().zip(&self.residual) {for a in 0..3 {
                if running[a] {p[a]=r[a]+beta[a]*p[a];}
            }}
        }
        vel.copy_from_slice(&self.result);
    }

    pub(crate) fn diffuse(&mut self,g:Grid,valid:&[u8],vel:&mut[[f32;3]],alpha:f32) {
        self.prepare(g);
        let laplace=|v:&[[f32;3]],i:usize|{
            let c=g.coord(i);
            if g.boundary(c) || valid[i]==0 {return Vec3::ZERO;}
            let mut lap=6.*Vec3::from_array(v[i]);
            for j in g.neighbors(i,c) {
                if valid[j]!=0 {lap-=Vec3::from_array(v[j]);}
            }
            alpha*lap
        };
        fill(&mut self.residual,|i|(-laplace(vel,i)).to_array());
        self.search.copy_from_slice(&self.residual);
        let mut rho=dot_components(&self.residual,&self.search);
        for _ in 0..*g.dims.iter().max().unwrap() {
            if rho.iter().all(|&r|r<1e-8) {break;}
            fill(&mut self.applied,|i|(Vec3::from_array(self.search[i])+laplace(&self.search,i)).to_array());
            let den=dot_components(&self.applied,&self.search);
            let a:[f32;3]=std::array::from_fn(|i|if rho[i]>=1e-8 && den[i]>0. {(rho[i]/den[i]) as f32}else{0.});
            for (i,v) in vel.iter_mut().enumerate() {for j in 0..3 {
                v[j]+=a[j]*self.search[i][j];
                self.residual[i][j]-=a[j]*self.applied[i][j];
            }}
            let next=dot_components(&self.residual,&self.residual);
            let beta:[f32;3]=std::array::from_fn(|i|if a[i]>0. {(next[i]/rho[i]) as f32}else{0.});
            for (p,r) in self.search.iter_mut().zip(&self.residual) {for i in 0..3 {p[i]=r[i]+beta[i]*p[i];}}
            rho=next;
        }
    }
}

fn dot_components(a:&[[f32;3]],b:&[[f32;3]])->[f64;3] {
    let mut dot=[0.;3];
    for (a,b) in a.iter().zip(b) {for i in 0..3 {dot[i]+=f64::from(a[i]*b[i]);}}
    dot
}

struct Stress<'a> {grid:Grid,weights:&'a[Weights],valid:&'a[u8],k:f32}
impl Stress<'_> {
    fn open_face(&self,i:usize,c:[usize;3],a:usize)->bool {
        c[a]>0 && self.valid[i]!=0 && self.valid[i-self.grid.stride[a]]!=0
    }
    fn coefficients(&self,i:usize,a:usize)->([f32;3],[f32;3]) {
        let mut plus=[0.;3];
        let mut minus=[0.;3];
        for (b,s) in self.grid.stride.into_iter().enumerate() {
            (plus[b],minus[b])=if b==a {
                (2.*self.k*self.weights[i].normal,2.*self.k*self.weights[i-s].normal)
            }else{
                let axis=3-a-b;
                (self.k*self.weights[i+s].shear[axis],self.k*self.weights[i].shear[axis])
            };
        }
        (plus,minus)
    }
    // The transverse terms couple face velocities across an edge.
    fn transverse(&self,i:usize,a:usize,plus:[f32;3],minus:[f32;3],mut term:impl FnMut(usize,usize,f32)) {
        let s=self.grid.stride[a];
        for (b,d) in self.grid.stride.into_iter().enumerate() {
            if a==b {continue;}
            term(i+d,b,-plus[b]);
            term(i+d-s,b,plus[b]);
            term(i,b,minus[b]);
            term(i-s,b,-minus[b]);
        }
    }
    fn rhs(&self,i:usize,a:usize,vel:&[[f32;3]])->f32 {
        let (plus,minus)=self.coefficients(i,a);
        let mut rhs=self.weights[i].mass[a]*vel[i][a];
        let mut term=|j,b,weight|{
            if !self.open_face(j,self.grid.coord(j),b) {rhs-=vel[j][b]*weight;}
        };
        for (b,d) in self.grid.stride.into_iter().enumerate() {
            term(i+d,a,-plus[b]);
            term(i-d,a,-minus[b]);
        }
        self.transverse(i,a,plus,minus,term);
        rhs
    }
    fn row(&self,i:usize,a:usize,value:impl Fn(usize,usize)->f32)->f32 {
        let (plus,minus)=self.coefficients(i,a);
        let diagonal=(0..3).fold(self.weights[i].mass[a],|d,b|d+plus[b]+minus[b]);
        let mut sum=value(i,a)*diagonal;
        for (b,d) in self.grid.stride.into_iter().enumerate() {sum+=value(i+d,a)*-plus[b];}
        for (b,d) in self.grid.stride.into_iter().enumerate() {sum+=value(i-d,a)*-minus[b];}
        let mut cross=0.;
        self.transverse(i,a,plus,minus,|j,b,w|cross+=value(j,b)*w);
        sum+cross
    }
}
