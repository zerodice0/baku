//! Legacy sky shader models used by Blender's realtime World.
use anyhow::{Result, ensure};
use ba_imaging::view::ColorTransform;
use glam::Vec3;
use std::{cell::RefCell, f32::consts::{FRAC_PI_2, PI, TAU}, sync::Arc};

pub(super) struct Sky {
    model: Model,
    sun: Vec3,
    color: ColorTransform,
}

enum Model {
    Preetham { coefficients: [[f32; 5]; 3], radiance: [f32; 3] },
    Hosek([[f32; 10]; 3]),
    Nishita(Nishita),
}

impl Sky {
    pub fn decode(data: &[u8]) -> Result<Option<Self>> {
        if !data.starts_with(b"BASKY001") { return Ok(None); }
        ensure!(data.len() == 68, "invalid procedural sky asset extent");
        let word = |i: usize| u32::from_le_bytes(data[i*4..(i+1)*4].try_into().unwrap());
        let param = |i| f32::from_bits(word(4+i));
        let direction = Vec3::new(param(0),param(1),param(2));
        ensure!((0..13).all(|i| param(i).is_finite()), "non-finite procedural sky parameter");
        let theta = direction.z.clamp(-1.,1.).acos();
        let turbidity = param(3);
        let model = match word(2) {
            0 => Model::preetham(theta,turbidity),
            1 => Model::hosek(theta.min(FRAC_PI_2),turbidity,param(4)),
            mode @ (2 | 3) => Model::Nishita(Nishita::new(mode,word(3)!=0,
                std::array::from_fn(|i| param(i+5)))),
            _ => anyhow::bail!("invalid procedural sky model"),
        };
        let theta = if word(2) == 1 { theta.min(FRAC_PI_2) } else { theta };
        let phi = direction.x.atan2(direction.y);
        let sun = Vec3::new(phi.sin()*theta.sin(),phi.cos()*theta.sin(),theta.cos());
        let color = ColorTransform::new("XYZ", "Linear Rec.709").expect("scene color space");
        Ok(Some(Self { model, sun, color }))
    }

    pub(super) fn sun_disc(&self) -> Option<(Vec3, f32)> {
        let Model::Nishita(sky) = &self.model else { return None; };
        (sky.diameter > 0. && sky.intensity > 0.
            && sky.elevation + sky.diameter * 0.5 > sky.atmosphere.horizon)
            .then_some((sky.sun, sky.diameter * 0.5))
    }

    pub fn radiance(&self, direction: Vec3) -> Vec3 {
        if let Model::Nishita(sky) = &self.model {
            return Vec3::from_array(self.color.apply(sky.radiance(direction).to_array()));
        }
        let ctheta = direction.z.max(0.001_f32.sin());
        let cgamma = self.sun.dot(direction).clamp(-1.,1.);
        let gamma = cgamma.acos();
        let rayleigh = cgamma*cgamma;
        let xyz = match &self.model {
            Model::Preetham { coefficients, radiance } => {
                let [y_luma,x,y] = std::array::from_fn(|i| radiance[i]*perez(coefficients[i],ctheta,gamma,cgamma));
                if y == 0. { [0.,y_luma,0.] } else { [x*y_luma/y,y_luma,(1.-x-y)*y_luma/y] }
            }
            Model::Hosek(coefficients) => {
                let zenith = ctheta.sqrt();
                coefficients.map(|[a,b,c,d,e,f,g,h,i,power]| {
                    let m = 1.+i*i-2.*i*cgamma;
                    let mie = (1.+rayleigh)/(m*m.sqrt());
                    power*(1.+a*(b/(ctheta+0.01)).exp())*(c+d*(e*gamma).exp()+f*rayleigh+g*mie+h*zenith)
                })
            }
            Model::Nishita(_) => unreachable!("Nishita uses a texture lookup"),
        };
        Vec3::from_array(self.color.apply(xyz))
    }
}

const ATMOSPHERE_SIZE: [usize; 2] = [512,256];

struct Atmosphere {
    xyz: Box<[[f32;3]]>,
    bottom: Vec3,
    top: Vec3,
    horizon: f32,
}

struct Nishita {
    atmosphere: Arc<Atmosphere>,
    sun: Vec3,
    rotation: f32,
    elevation: f32,
    diameter: f32,
    intensity: f32,
}

thread_local! {
    static ATMOSPHERE: RefCell<Option<([u32;7],Arc<Atmosphere>)>> = const { RefCell::new(None) };
}

unsafe extern "C" {
    fn ba_sky_nishita(model: i32, xyz: *mut f32, width: i32, height: i32, parameters: *const f32,
        bottom: *mut f32, top: *mut f32) -> f32;
}

impl Nishita {
    fn new(model: u32, disc: bool, [size,intensity,mut elevation,mut rotation,altitude,air,aerosol,ozone]: [f32; 8]) -> Self {
        elevation %= TAU;
        if elevation.abs() >= PI { elevation -= TAU.copysign(elevation); }
        if elevation.abs() >= FRAC_PI_2 {
            elevation = PI.copysign(elevation)-elevation;
            rotation += PI;
        }
        rotation = TAU-rotation.rem_euclid(TAU);
        let diameter = size.max(0.0005);
        let (sa,ca) = elevation.sin_cos();
        let sun = Vec3::new(-ca*rotation.sin(),ca*rotation.cos(),sa);
        let parameters = [elevation,diameter,altitude,air,aerosol,ozone];
        let key = [model,elevation.to_bits(),diameter.to_bits(),altitude.to_bits(),air.to_bits(),aerosol.to_bits(),ozone.to_bits()];
        let atmosphere = ATMOSPHERE.with_borrow_mut(|cache| {
            if let Some((previous,data)) = cache && *previous==key { return Arc::clone(data); }
            let [w,h] = ATMOSPHERE_SIZE;
            let mut xyz = vec![[0.;3];w*h].into_boxed_slice();
            let mut bottom = [0.;3];
            let mut top = [0.;3];
            // The native constructor writes three XYZ components for every
            // texel plus two three-component values for the solar disc.
            let horizon = unsafe { ba_sky_nishita(model as i32,xyz.as_flattened_mut().as_mut_ptr(),
                w as i32,h as i32,parameters.as_ptr(),bottom.as_mut_ptr(),top.as_mut_ptr()) };
            let data = Arc::new(Atmosphere { xyz,bottom:Vec3::from_array(bottom),top:Vec3::from_array(top),horizon });
            *cache = Some((key,Arc::clone(&data)));
            data
        });
        Self { atmosphere,sun,rotation,elevation,diameter:if disc { diameter } else { 0. },intensity }
    }

    fn radiance(&self, ray: Vec3) -> Vec3 {
        let elevation = ray.z.atan2(ray.x.hypot(ray.y));
        let phi = ray.x.atan2(ray.y);
        let u = (phi+PI+self.rotation)/TAU;
        let v = 0.5+0.5*(elevation.abs()/FRAC_PI_2).sqrt().copysign(elevation);
        let [w,h] = ATMOSPHERE_SIZE;
        let x = u*w as f32-0.5;
        let y = v*h as f32-0.5;
        let (x0,y0) = (x.floor() as i32,y.floor() as i32);
        let point = |x: i32,y: i32| {
            let i = y.clamp(0,h as i32-1) as usize*w + x.rem_euclid(w as i32) as usize;
            Vec3::from_array(self.atmosphere.xyz[i])
        };
        let (tx,ty) = (x-x.floor(),y-y.floor());
        let mut xyz = point(x0,y0).lerp(point(x0+1,y0),tx)
            .lerp(point(x0,y0+1).lerp(point(x0+1,y0+1),tx),ty);
        if self.diameter>0. && elevation>self.atmosphere.horizon {
            let angle = 2.*(ray-self.sun).length().atan2((ray+self.sun).length());
            let fraction = 2.*angle/self.diameter;
            if fraction < 1. {
                let limb = 0.4+0.6*(1.-fraction*fraction).sqrt();
                let sun_y = (elevation-self.elevation)/self.diameter+0.5;
                xyz += self.atmosphere.bottom.lerp(self.atmosphere.top,sun_y)*(self.intensity*limb);
            }
        }
        xyz
    }
}

fn perez([a,b,c,d,e]: [f32; 5], ctheta: f32, gamma: f32, cgamma: f32) -> f32 {
    (1.+a*(b/ctheta).exp())*(1.+c*(d*gamma).exp()+e*cgamma*cgamma)
}

impl Model {
    fn preetham(theta: f32, t: f32) -> Self {
        let theta2 = theta*theta;
        let theta3 = theta2*theta;
        let chi = (4./9.-t/120.)*(PI-2.*theta);
        let y = ((4.0453*t-4.9710)*chi.tan()-0.2155*t+2.4192)*0.06;
        let x = (0.00166*theta3-0.00375*theta2+0.00209*theta)*t*t
            +(-0.02903*theta3+0.06377*theta2-0.03202*theta+0.00394)*t
            +(0.11693*theta3-0.21196*theta2+0.06052*theta+0.25886);
        let z = (0.00275*theta3-0.00610*theta2+0.00317*theta)*t*t
            +(-0.04214*theta3+0.08970*theta2-0.04153*theta+0.00516)*t
            +(0.15346*theta3-0.26756*theta2+0.06670*theta+0.26688);
        let coefficients = [
            [0.1787*t-1.4630,-0.3554*t+0.4275,-0.0227*t+5.3251,0.1206*t-2.5771,-0.0670*t+0.3703],
            [-0.0193*t-0.2592,-0.0665*t+0.0008,-0.0004*t+0.2125,-0.0641*t-0.8989,-0.0033*t+0.0452],
            [-0.0167*t-0.2608,-0.0950*t+0.0092,-0.0079*t+0.2102,-0.0441*t-1.6537,-0.0109*t+0.0529],
        ];
        let radiance = std::array::from_fn(|i| [y,x,z][i]/perez(coefficients[i],1.,theta,theta.cos()));
        Self::Preetham { coefficients,radiance }
    }

    fn hosek(theta: f32, turbidity: f32, albedo: f32) -> Self {
        let t = f64::from(turbidity.clamp(1.,10.));
        let low = t as usize-1;
        let high = (low+1).min(9);
        let mix = t.fract();
        let albedo = f64::from(albedo.clamp(0.,1.));
        let e = (1.0-f64::from(theta)/f64::from(FRAC_PI_2)).max(0.).cbrt();
        let weights = [1.,5.,10.,10.,5.,1.];
        let curve = |channel: usize, param: usize, ground: usize, turbidity: usize| {
            let base = channel*1200+if param==9 { 1080+(ground*10+turbidity)*6 }
                else { (ground*10+turbidity)*54+param };
            let stride = if param==9 { 1 } else { 9 };
            weights.iter().enumerate().map(|(i,w)| {
                let index = (base+i*stride)*8;
                let coefficient = f64::from_le_bytes(HOSEK_XYZ[index..index+8].try_into().unwrap());
                coefficient*w*e.powi(i as i32)*(1.-e).powi(5-i as i32)
            }).sum::<f64>()
        };
        Self::Hosek(std::array::from_fn(|channel|std::array::from_fn(|param| {
            let blend = |ground| curve(channel,param,ground,low)*(1.-mix)+curve(channel,param,ground,high)*mix;
            let value = blend(0)*(1.-albedo)+blend(1)*albedo;
            if param==9 { value as f32*(2.*PI/683.) } else { value as f32 }
        })))
    }
}

// CIE XYZ coefficients from Blender's intern/sky/source/sky_hosek_data.h.
// Copyright 2012–2013 Lukas Hosek and Alexander Wilkie. All rights reserved.
// Redistribution and use in source and binary forms, with or without
// modification, are permitted provided that the following conditions are met:
// 1. Redistributions of source code must retain the above copyright notice,
//    this list of conditions and the following disclaimer.
// 2. Redistributions in binary form must reproduce the above copyright notice,
//    this list of conditions and the following disclaimer in the documentation
//    and/or other materials provided with the distribution.
// 3. Neither the name of the copyright holder nor the names of its contributors
//    may be used to endorse or promote products derived from this software
//    without specific prior written permission.
// THIS SOFTWARE IS PROVIDED BY THE COPYRIGHT HOLDERS AND CONTRIBUTORS "AS IS"
// AND ANY EXPRESS OR IMPLIED WARRANTIES, INCLUDING, BUT NOT LIMITED TO, THE
// IMPLIED WARRANTIES OF MERCHANTABILITY AND FITNESS FOR A PARTICULAR PURPOSE
// ARE DISCLAIMED. IN NO EVENT SHALL THE COPYRIGHT HOLDER OR CONTRIBUTORS BE
// LIABLE FOR ANY DIRECT, INDIRECT, INCIDENTAL, SPECIAL, EXEMPLARY, OR
// CONSEQUENTIAL DAMAGES (INCLUDING, BUT NOT LIMITED TO, PROCUREMENT OF
// SUBSTITUTE GOODS OR SERVICES; LOSS OF USE, DATA, OR PROFITS; OR BUSINESS
// INTERRUPTION) HOWEVER CAUSED AND ON ANY THEORY OF LIABILITY, WHETHER IN
// CONTRACT, STRICT LIABILITY, OR TORT (INCLUDING NEGLIGENCE OR OTHERWISE)
// ARISING IN ANY WAY OUT OF THE USE OF THIS SOFTWARE, EVEN IF ADVISED OF THE
// POSSIBILITY OF SUCH DAMAGE.
const HOSEK_XYZ: &[u8; 28_800] = include_bytes!("hosek-xyz.bin");
