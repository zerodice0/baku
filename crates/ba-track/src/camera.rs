use glam::DVec2 as V;

#[derive(Clone,Copy,Debug,Default,PartialEq,Eq)]
pub enum Distortion { #[default] Polynomial, Division, Nuke, Brown }

#[derive(Clone,Copy,Debug)]
pub struct Intrinsics {
    pub focal: f64,
    pub aspect: f64,
    pub principal: [f64;2],
    pub image_size: [usize;2],
    pub distortion: Distortion,
    pub radial: [f64;4],
    pub tangential: [f64;2],
}
impl Intrinsics {
    pub fn new(focal:f64,image_size:[usize;2])->Self {
        Self{focal,aspect:1.,principal:image_size.map(|s|s as f64*0.5),image_size,distortion:Distortion::Polynomial,radial:[0.;4],tangential:[0.;2]}
    }
    fn f(self) -> V { V::new(self.focal,self.focal*self.aspect) }

    /// Convert between distorted and ideal coordinates in the calibrated image.
    pub fn map_normalized(self,p:V,undistort:bool)->V {
        let size=V::from_array(self.image_size.map(|n|n as f64));
        let center=V::from_array(self.principal);
        let p=p*size;
        (if undistort{self.unproject(p)*self.f()+center}else{self.project((p-center)/self.f())})/size
    }
    pub fn project(self, world:V)->V {
        let p=V::from_array(self.principal);
        let f=self.f();
        let [k1,k2,k3,k4]=self.radial;let [p1,p2]=self.tangential;
        let V{x,y}=world;
        let r=world.length_squared();
        let distorted=match self.distortion {
            Distortion::Polynomial=>world*(1.+((k3*r+k2)*r+k1)*r) + V::new(2.*p1*x*y+p2*(r+2.*x*x),2.*p2*x*y+p1*(r+2.*y*y)),
            Distortion::Division=>world/(1.+(k2*r+k1)*r),
            Distortion::Brown=>world*(1.+(((k4*r+k3)*r+k2)*r+k1)*r) + V::new(p1*(r+2.*x*x)+2.*p2*x*y,p2*(r+2.*y*y)+2.*p1*x*y),
            Distortion::Nuke=>{
                let half=self.image_size.into_iter().max().unwrap_or(0) as f64*0.5;
                if half==0. {return p;}
                let undistorted=world*f/half;
                let a=invert(undistorted,|q|self.nuke_inverse(q));
                return p+a*half;
            }
        };
        p+f*distorted
    }
    pub(crate) fn project_jacobian(self, q: V, lens: bool) -> (V, [V; 2], [V; 9]) {
        let center = V::from_array(self.principal);
        let f = self.f();
        let [k1, k2, k3, k4] = self.radial;
        let [p1, p2] = self.tangential;
        let V { x, y } = q;
        let r = q.length_squared();
        let base = [V::X, V::Y];
        let mut params = [V::ZERO; 9];
        let (pixel, space) = match self.distortion {
            Distortion::Polynomial | Distortion::Brown => {
                let brown = self.distortion == Distortion::Brown;
                let k4 = if brown { k4 } else { 0. };
                let (t1, t2) = if brown { (p2, p1) } else { (p1, p2) };
                let a = V::new(2. * x * y, r + 2. * y * y);
                let b = V::new(r + 2. * x * x, 2. * x * y);
                let s = 1. + (((k4 * r + k3) * r + k2) * r + k1) * r;
                let radial_slope = 2. * (((4. * k4 * r + 3. * k3) * r + 2. * k2) * r + k1);
                let xy = 2. * (t1 * x + t2 * y);
                let dx = V::new(s + 2. * t1 * y + 6. * t2 * x, xy) + q * (radial_slope * x);
                let dy = V::new(xy, s + 6. * t1 * y + 2. * t2 * x) + q * (radial_slope * y);
                let pixel = f * (q * s + t1 * a + t2 * b);
                if lens {
                    params[0] = pixel;
                    params[3] = f * q * r;
                    for i in 4..=6 { params[i] = params[i - 1] * r; }
                    if brown { params[7] = f * b; params[8] = f * a; }
                    else { params[6] = V::ZERO; params[7] = f * a; params[8] = f * b; }
                }
                (pixel, [f * dx, f * dy])
            }
            Distortion::Division => {
                let s = 1. + (k2 * r + k1) * r;
                let pixel = f * q / s;
                let slope = 2. * (2. * k2 * r + k1) / s;
                if lens {
                    params[0] = pixel;
                    params[3] = -pixel * (r / s);
                    params[4] = params[3] * r;
                }
                (pixel, [f * V::X / s - pixel * (slope * x), f * V::Y / s - pixel * (slope * y)])
            }
            Distortion::Nuke => {
                let half = self.image_size.into_iter().max().unwrap_or(0) as f64 * 0.5;
                if half == 0. { return (center, [V::ZERO; 2], params); }
                let u = q * f / half;
                let p = invert(u, |p| self.nuke_inverse(p));
                let l = p.length_squared();
                let s = 1. + (k1 + k2 * l) * l;
                let den = V::new(s + p1 * p.y * p.y, s + p2 * p.x * p.x);
                let dd = 2. * (k1 + 2. * k2 * l);
                let scale = p / (den * den);
                let jx = V::X / den - scale * (V::splat(dd * p.x) + V::new(0., 2. * p2 * p.x));
                let jy = V::Y / den - scale * (V::splat(dd * p.y) + V::new(2. * p1 * p.y, 0.));
                let det = jx.perp_dot(jy);
                let inverse = |b: V| V::new(b.perp_dot(jy), jx.perp_dot(b)) / det;
                if lens {
                    params[0] = inverse(u) * half;
                    params[3] = inverse(scale * l) * half;
                    params[4] = params[3] * l;
                    params[7] = inverse(scale * V::X * (p.y * p.y)) * half;
                    params[8] = inverse(scale * V::Y * (p.x * p.x)) * half;
                }
                (p * half, base.map(|v| inverse(f * v)))
            }
        };
        if lens {
            params[1] = V::X * self.image_size[0] as f64;
            params[2] = V::Y * self.image_size[1] as f64;
        }
        (center + pixel, space, params)
    }
    pub fn unproject(self,pixel:V)->V {
        let centered=pixel-V::from_array(self.principal);
        if self.distortion==Distortion::Nuke {
            let half=self.image_size.into_iter().max().unwrap_or(0) as f64*0.5;
            return if half>0. {self.nuke_inverse(centered/half)*half/self.f()} else {V::ZERO};
        }
        let estimate=centered/self.f();
        if self.radial==[0.;4] && self.tangential==[0.;2] {return estimate;}
        invert(estimate,|x|(self.project(x)-V::from_array(self.principal))/self.f())
    }
    fn nuke_inverse(self,p:V)->V {
        let [k1,k2,_,_]=self.radial;let [p1,p2]=self.tangential;
        let r=p.length_squared();let s=1.+(k2*r+k1)*r;
        p/V::new(s+p1*p.y*p.y,s+p2*p.x*p.x)
    }
}

fn invert(point:V,map:impl Fn(V)->V)->V {
    let mut x=point;
    let step=1e-6;
    for _ in 0..30 {
        let value=map(x);let residual=value-point;
        if residual.length_squared()<1e-24 {break;}
        let dx=(map(x+V::new(step,0.))-value)/step;
        let dy=(map(x+V::new(0.,step))-value)/step;
        let det=dx.perp_dot(dy);
        if !det.is_finite() || det.abs()<1e-12 {break;}
        let delta=V::new(residual.perp_dot(dy),dx.perp_dot(residual))/det;
        let next=x-delta;
        if !next.is_finite() {break;}
        x=next;
    }
    x
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn analytic_projection_jacobian_matches_all_lens_models() {
        for distortion in [Distortion::Polynomial,Distortion::Division,Distortion::Brown,Distortion::Nuke] {
            let lens=Intrinsics {distortion,radial:[0.08,-0.02,0.004,0.0005],tangential:[0.005,-0.003],aspect:1.1,..Intrinsics::new(850.,[1920,1080])};
            let p=V::new(-0.65,0.47);
            let (pixel,image,intrinsics)=lens.project_jacobian(p,true);
            assert!(pixel.distance(lens.project(p))<1e-9);
            let eps=1e-6;
            for (d,derivative) in [V::X,V::Y].into_iter().zip(image){
                let finite=(lens.project(p+d*eps)-lens.project(p-d*eps))/(2.*eps);
                assert!(finite.distance(derivative)<1e-5,"{distortion:?} image: {finite:?} vs {derivative:?}");
            }
            for (i,derivative) in intrinsics.into_iter().enumerate(){
                let perturb=|s:f64|{
                    let mut k=lens;
                    match i{
                        0=>k.focal*=(s*eps).exp(),
                        1|2=>k.principal[i-1]+=s*eps*k.image_size[i-1] as f64,
                        3..=6=>k.radial[i-3]+=s*eps,
                        _=>k.tangential[i-7]+=s*eps
                    }
                    k.project(p)
                };
                let finite=(perturb(1.)-perturb(-1.))/(2.*eps);
                assert!(finite.distance(derivative)<1e-5,"{distortion:?} parameter {i}: {finite:?} vs {derivative:?}");
            }
        }
    }
    #[test]
    fn lens_roundtrips() {
        for distortion in [Distortion::Polynomial,Distortion::Division,Distortion::Brown,Distortion::Nuke] {
            let lens=Intrinsics {distortion,radial:[0.08,-0.02,0.004,0.0005],tangential:[0.005,-0.003],aspect:1.1,..Intrinsics::new(850.,[1920,1080])};
            for p in [V::new(-0.8,0.5),V::new(0.9,-0.6),V::ZERO] {
                assert!(p.distance(lens.unproject(lens.project(p)))<1e-9);
            }
        }
    }
}
