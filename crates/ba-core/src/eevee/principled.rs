//! EEVEE's Principled BSDF layering (`gpu_shader_material_principled.bsl.hh`),
//! with the split-sum tables of `eevee_lut.cc`.
use super::Material;
use glam::{Vec3, Vec4};
use std::sync::LazyLock;

const SIZE: usize = 64;

fn floats(bytes: &[u8]) -> Box<[f32]> {
    bytes.chunks_exact(4).map(|b| f32::from_le_bytes([b[0],b[1],b[2],b[3]])).collect()
}

/// `brdf_ggx[y][x]`: scale, bias, F82 bias; x is roughness, y `sqrt(1 - cos)`.
static BRDF: LazyLock<Box<[f32]>> = LazyLock::new(|| floats(include_bytes!("brdf_ggx.bin")));
/// `btdf_ggx[z][y][x]` transmission factor for IOR above one.
static BTDF: LazyLock<Box<[f32]>> = LazyLock::new(|| floats(include_bytes!("btdf_ggx.bin")));
/// `bsdf_ggx[z][y][x]`: scale, bias, transmission factor for IOR below one, as unorm16.
static BSDF: LazyLock<Box<[f32]>> = LazyLock::new(|| include_bytes!("bsdf_ggx.bin").chunks_exact(2)
    .map(|b| f32::from(u16::from_le_bytes([b[0],b[1]]))/65535.).collect());

fn axis(coord: f32) -> (usize, usize, f32) {
    let at = coord.clamp(0.,1.)*(SIZE-1) as f32;
    let low = (at as usize).min(SIZE-1);
    (low,(low+1).min(SIZE-1),at-low as f32)
}

fn brdf(cos: f32, roughness: f32) -> Vec3 {
    let (x0,x1,tx) = axis(roughness);
    let (y0,y1,ty) = axis((1.-cos).clamp(0.,1.).sqrt());
    let at = |x: usize, y: usize| Vec3::from_slice(&BRDF[(y*SIZE+x)*3..]);
    at(x0,y0).lerp(at(x1,y0),tx).lerp(at(x0,y1).lerp(at(x1,y1),tx),ty)
}

fn btdf(cos: f32, roughness: f32, f0: f32) -> f32 {
    let (x0,x1,tx) = axis(f0.max(0.).sqrt());
    let (y0,y1,ty) = axis((1.-cos).clamp(0.,1.).sqrt());
    let layer = roughness.clamp(0.,1.)*16.;
    let (z0,tz) = ((layer as usize).min(15),layer.fract());
    let slice = |z: usize| {
        let at = |x: usize, y: usize| BTDF[(z*SIZE+y)*SIZE+x];
        let low = at(x0,y0)+(at(x1,y0)-at(x0,y0))*tx;
        let high = at(x0,y1)+(at(x1,y1)-at(x0,y1))*tx;
        low+(high-low)*ty
    };
    let low = slice(z0);
    low+(slice((z0+1).min(15))-low)*tz
}

fn f0_from_ior(ior: f32) -> f32 { (ior-1.)/(ior+1.) }

/// The IOR below one table: scale, bias and transmission factor.
fn bsdf(cos: f32, roughness: f32, ior: f32) -> Vec3 {
    let critical = (1.-ior*ior).max(0.).sqrt();
    let v = cos-critical;
    let v = v/(if v > 0. { 1.-critical } else { critical })*0.5+0.5;
    let (x0,x1,tx) = axis(ior*ior);
    let (y0,y1,ty) = axis(v);
    let layer = roughness.clamp(0.,1.)*16.;
    let (z0,tz) = ((layer as usize).min(15),layer.fract());
    let slice = |z: usize| {
        let at = |x: usize, y: usize| Vec3::from_slice(&BSDF[((z*SIZE+y)*SIZE+x)*3..]);
        at(x0,y0).lerp(at(x1,y0),tx).lerp(at(x0,y1).lerp(at(x1,y1),tx),ty)
    };
    slice(z0).lerp(slice((z0+1).min(15)),tz)
}

/// Reflectance and transmittance of a dielectric GGX interface (`bsdf_lut`).
fn interface(f0_color: Vec3, f90: Vec3, tint: Vec3, cos: f32, roughness: f32, ior: f32, multiscatter: bool) -> (Vec3,Vec3) {
    if ior == 1. { return (Vec3::ZERO,tint); }
    let f0 = f0_from_ior(ior);
    let (f90,lut) = if ior > 1. {
        let f90 = if f90 == Vec3::ONE { Vec3::splat((2.33/0.33*f0).clamp(0.,1.)) } else { f90 };
        (f90,brdf(cos,roughness).truncate().extend(btdf(cos,roughness,f0)))
    } else { (f90,bsdf(cos,roughness,ior)) };
    let mut reflectance = f0_color*lut.x + f90*lut.y;
    let mut transmittance = (Vec3::ONE-f0_color)*lut.z*tint;
    if multiscatter {
        let real_f0 = f0*f0;
        let energy = real_f0*lut.x + lut.y + (1.-real_f0)*lut.z;
        let average = if tint == Vec3::ZERO { f0_color + (f90-f0_color)/21. } else { tint };
        let scale = (Vec3::ONE - (1.-energy)*average).recip();
        reflectance *= scale;
        transmittance *= scale;
    }
    (reflectance,transmittance)
}

/// The white dielectric reflectance and transmittance at `ior`.
fn dielectric(cos: f32, roughness: f32, ior: f32, multiscatter: bool) -> (f32,f32) {
    let f0 = Vec3::splat(f0_from_ior(ior).powi(2));
    let (r,t) = interface(f0,Vec3::ONE,Vec3::ONE,cos,roughness,ior,multiscatter);
    (r.x,t.x)
}

/// A split-sum BRDF lobe with a constant `f90` (`brdf_lut`).
fn lobe(f0: Vec3, f90: Vec3, cos: f32, roughness: f32, multiscatter: bool) -> Vec3 {
    let lut = brdf(cos,roughness);
    let single = f0*lut.x + f90*lut.y;
    if !multiscatter { return single; }
    let average = f0 + (f90-f0)/21.;
    single/(Vec3::ONE - (1.-lut.x-lut.y)*average)
}

/// The metal layer's F82-tint reflectance (`brdf_f82_tint_lut`).
fn metal(f0: Vec3, f82: Vec3, cos: f32, roughness: f32, multiscatter: bool) -> Vec3 {
    let lut = brdf(cos,roughness);
    let single = f0*lut.x + Vec3::splat(lut.y);
    let mut reflectance = if multiscatter {
        let average = f0 + (Vec3::ONE-f0)/21.;
        single/(Vec3::ONE - (1.-lut.x-lut.y)*average)
    } else { single };
    let f = 6.0f32/7.;
    let schlick = f0.lerp(Vec3::ONE,f.powi(5));
    reflectance -= schlick*(7./f.powi(6))*(Vec3::ONE-f82)*lut.z;
    reflectance
}

fn fuzz(cos: f32, roughness: f32) -> f32 {
    let (r,n) = (roughness,cos);
    let den = 35.6694*r*r - 24.4269*r*n - 0.1405*n*n + 6.1211*r + 0.28105*n - 0.1405;
    let num = 58.5299*r*r - 85.0941*r*n + 9.8955*n*n + 1.9250*r + 74.2268*n - 0.2246;
    (den/num).clamp(0.,1.)
}

/// The closures of one shaded point. Reflection colors are view dependent, so
/// `emission.w` marks them as needing no further Fresnel term.
#[derive(Clone, Copy, Default)]
pub(super) struct Closures {
    pub diffuse: Vec3, pub reflection: Vec3, pub roughness: f32, pub emission: Vec3, pub alpha: f32,
    pub refraction: Vec3, pub ior: f32, pub refraction_roughness: f32, pub translucent: Vec3,
}

impl Closures {
    pub fn opaque() -> Self { Self { alpha:1., ior:1., ..Self::default() } }

    pub fn material(self) -> Material {
        Material {
            diffuse:self.diffuse.extend(self.alpha).to_array(),
            specular:self.reflection.extend(self.roughness).to_array(),
            emission:self.emission.extend(1.).to_array(),
            transmission:self.refraction.extend(self.ior).to_array(),
            translucent:self.translucent.extend(self.refraction_roughness).to_array(),
        }
    }
}

/// `node_bsdf_glossy`: a tinted GGX lobe without Fresnel.
pub(super) fn glossy(color: Vec3, roughness: f32, cos: f32, multiscatter: bool) -> Material {
    let (color,roughness) = (color.max(Vec3::ZERO),roughness.clamp(0.,1.));
    Closures { reflection:lobe(color,color,cos.clamp(0.,1.),roughness,multiscatter), roughness, ..Closures::opaque() }.material()
}

/// `node_bsdf_metallic`, with either the F82 tint or the conductor Fresnel term.
pub(super) fn metallic(base: Vec3, edge: Vec3, conductor: Option<(Vec3,Vec3)>, roughness: f32, cos: f32, multiscatter: bool) -> Material {
    let (f0,f82) = conductor.map_or((base,edge),|(n,k)| (fresnel_conductor(1.,n,k),fresnel_conductor(1./7.,n,k)));
    let roughness = roughness.clamp(0.,1.);
    let reflection = metal(f0.clamp(Vec3::ZERO,Vec3::ONE),f82.clamp(Vec3::ZERO,Vec3::ONE),cos.clamp(0.,1.),roughness,multiscatter);
    Closures { reflection, roughness, ..Closures::opaque() }.material()
}

fn fresnel_conductor(cos: f32, n: Vec3, k: Vec3) -> Vec3 {
    let channel = |n: f32, k: f32| {
        let c2 = cos*cos;
        let s2 = 1.-c2;
        let t0 = n*n-k*k-s2;
        let a2b2 = (t0*t0+4.*n*n*k*k).sqrt();
        let t1 = a2b2+c2;
        let a = (0.5*(a2b2+t0)).max(0.).sqrt();
        let t2 = 2.*cos*a;
        let rs = (t1-t2)/(t1+t2);
        let t3 = c2*a2b2+s2*s2;
        let t4 = t2*s2;
        let rp = rs*(t3-t4)/(t3+t4);
        0.5*(rp+rs)
    };
    Vec3::new(channel(n.x,k.x),channel(n.y,k.y),channel(n.z,k.z))
}

/// `node_bsdf_glass` and, without its reflection, `node_bsdf_refraction`.
pub(super) fn glass(color: Vec3, roughness: f32, ior: f32, cos: f32, reflect: bool, multiscatter: bool) -> Material {
    let (color,roughness,ior) = (color.max(Vec3::ZERO),roughness.clamp(0.,1.),ior.max(1e-5));
    let (r,t) = if reflect { dielectric(cos.clamp(0.,1.),roughness,ior,multiscatter) } else { (0.,1.) };
    Closures { reflection:color*r, roughness, refraction:color*t, ior, refraction_roughness:roughness, ..Closures::opaque() }.material()
}

/// `node_eevee_specular`.
#[allow(clippy::too_many_arguments)]
pub(super) fn specular(diffuse: Vec3, specular: Vec3, roughness: f32, emissive: Vec3, transparency: f32,
    coat: f32, coat_roughness: f32, cos: f32, coat_cos: f32,
) -> Material {
    let roughness = roughness.clamp(0.,1.);
    let alpha = (1.-transparency).clamp(0.,1.);
    let mut reflection = lobe(specular.max(Vec3::ZERO),Vec3::ONE,cos.clamp(0.,1.),roughness,false);
    let coat_roughness = coat_roughness.clamp(0.,1.);
    reflection += lobe(Vec3::splat(0.04),Vec3::ONE,coat_cos.clamp(0.,1.),coat_roughness,false)*coat.clamp(0.,1.)*0.25;
    // The film multiplies by the opacity, so emission is stored unattenuated.
    Closures { diffuse:diffuse.max(Vec3::ZERO), reflection, roughness,
        emission:emissive.max(Vec3::ZERO)/alpha.max(f32::MIN_POSITIVE), alpha, ..Closures::opaque() }.material()
}

#[derive(Clone, Copy)]
pub(super) struct Principled {
    pub base: Vec3, pub metallic: f32, pub roughness: f32, pub ior: f32, pub specular_level: f32,
    pub alpha: f32, pub specular_tint: Vec3, pub emission: Vec3,
    pub coat_weight: f32, pub coat_roughness: f32, pub coat_ior: f32, pub coat_tint: Vec3,
    pub sheen_weight: f32, pub sheen_roughness: f32, pub sheen_tint: Vec3,
    pub subsurface_weight: f32, pub multiscatter: bool, pub transmission: f32, pub thin_wall: bool,
}

/// Fixed material parameters and one angular column of the split-sum tables.
pub(super) struct Opaque {
    pub base: Vec3, pub metallic: f32, pub emission: Vec3, pub roughness: f32,
    pub metal_f0: Vec3, pub metal_bias: Vec3, pub f0: Vec3, pub f90: f32, pub dielectric_f0: f32,
    pub multiscatter: bool, pub interface: bool, pub table: [Vec4;SIZE],
}

impl Opaque {
    pub fn evaluate(&self, cos: f32) -> Material {
        let (y0,y1,t) = axis((1.-cos).clamp(0.,1.).sqrt());
        let lut = self.table[y0].lerp(self.table[y1],t);
        let mut reflection = Vec3::ZERO;
        if self.metallic > 0. {
            let single = self.metal_f0*lut.x+Vec3::splat(lut.y);
            let average = self.metal_f0+(Vec3::ONE-self.metal_f0)/21.;
            reflection = (if self.multiscatter { single/(Vec3::ONE-(1.-lut.x-lut.y)*average) } else { single }
                - self.metal_bias*lut.z)*self.metallic;
        }
        let mut reflectance = Vec3::ZERO;
        if self.interface {
            reflectance = self.f0*lut.x+Vec3::splat(self.f90*lut.y);
            if self.multiscatter {
                let energy = self.dielectric_f0*lut.x+lut.y+(1.-self.dielectric_f0)*lut.w;
                reflectance *= (Vec3::ONE-(1.-energy)*(self.f0+(Vec3::splat(self.f90)-self.f0)/21.)).recip();
            }
        }
        let weight = 1.-self.metallic;
        reflection += weight*reflectance;
        Closures { diffuse:self.base*(weight*(1.-reflectance.max_element()).max(0.)),
            reflection,roughness:self.roughness,emission:self.emission,..Closures::opaque() }.material()
    }
}

impl Principled {
    fn specular_ior(self) -> f32 {
        let weight = (self.specular_level*2.).max(0.);
        let ior = self.ior.max(1e-5);
        if weight == 1. { return ior; }
        let f = (weight*f0_from_ior(ior).powi(2)).clamp(0.,0.99).sqrt();
        let modulated = (-f-1.)/(f-1.);
        if ior < 1. { 1./modulated } else { modulated }
    }

    pub fn prepare_opaque(self) -> Option<Opaque> {
        if !(self.alpha>=1. && self.ior>=1. && self.transmission<=0. && self.sheen_weight<=0.
            && self.coat_weight<=0. && self.subsurface_weight<=0.) { return None; }
        let roughness = self.roughness.clamp(0.,1.);
        let ior = self.specular_ior();
        let f = f0_from_ior(ior);
        let dielectric_f0 = f*f;
        let (x0,x1,tx) = axis(roughness);
        let (u0,u1,tu) = axis(f.max(0.).sqrt());
        let layer = roughness*16.;
        let (z,tz) = ((layer as usize).min(15),layer.fract());
        let table = std::array::from_fn(|y| {
            let at = |x| Vec3::from_slice(&BRDF[(y*SIZE+x)*3..]);
            let reflect = at(x0).lerp(at(x1),tx);
            let transmit = if self.multiscatter && ior>1. {
                let sample = |z: usize| {
                    let row = (z*SIZE+y)*SIZE;
                    let lo = BTDF[row+u0];
                    lo+(BTDF[row+u1]-lo)*tu
                };
                let lo = sample(z);
                lo+(sample((z+1).min(15))-lo)*tz
            } else { 0. };
            reflect.extend(transmit)
        });
        let base = self.base.max(Vec3::ZERO);
        let metal_f0 = base.min(Vec3::ONE);
        let edge = 6.0f32/7.;
        let metal_bias = metal_f0.lerp(Vec3::ONE,edge.powi(5))*(7./edge.powi(6))
            *(Vec3::ONE-self.specular_tint.clamp(Vec3::ZERO,Vec3::ONE));
        Some(Opaque { base, metallic:self.metallic.clamp(0.,1.), emission:self.emission, roughness,metal_f0,metal_bias,
            f0:(self.specular_tint.max(Vec3::ZERO)*dielectric_f0).clamp(Vec3::ZERO,Vec3::ONE),
            f90:(2.33/0.33*f).clamp(0.,1.),dielectric_f0,multiscatter:self.multiscatter,interface:ior!=1.,table })
    }

    /// The closure weights seen along `cos = dot(N, incoming)`. `specular.rgb`
    /// is the view-dependent reflectance; `emission.w` marks it as such.
    pub fn evaluate(self, cos: f32) -> Material {
        let metallic = self.metallic.clamp(0.,1.);
        let base = self.base.max(Vec3::ZERO);
        let clamped = base.min(Vec3::ONE);
        let roughness = self.roughness.clamp(0.,1.);
        let cos = cos.clamp(0.,1.);
        let mut weight = Vec3::ONE;
        let mut diffuse = Vec3::ZERO;
        let mut reflection = Vec3::ZERO;
        let (mut rough_sum, mut rough_weight) = (0., 0.);
        let mut reflect = |color: Vec3, rough: f32| {
            reflection += color;
            let w = color.element_sum();
            rough_sum += rough*w;
            rough_weight += w;
        };
        if self.sheen_weight > 0. {
            let color = self.sheen_tint.max(Vec3::ZERO)*(self.sheen_weight*fuzz(cos,self.sheen_roughness.clamp(0.,1.)));
            diffuse += weight*color;
            weight *= (1.-color.max_element()).max(0.);
        }
        if self.coat_weight > 0. {
            let coat = self.coat_weight.clamp(0.,1.);
            let ior = self.coat_ior.max(1.);
            let reflectance = dielectric(cos,self.coat_roughness.clamp(0.,1.),ior,false).0;
            reflect(weight*coat*reflectance,self.coat_roughness.clamp(0.,1.));
            let mut tint = self.coat_tint.max(Vec3::ZERO);
            if tint != Vec3::ONE {
                // Beer-Lambert along the refracted path through the coat.
                let path = ior/(ior*ior - (1.-cos*cos)).sqrt();
                tint = Vec3::new(tint.x.powf(path),tint.y.powf(path),tint.z.powf(path));
            }
            weight *= (Vec3::ONE - (Vec3::ONE - tint*(1.-reflectance))*coat).clamp(Vec3::ZERO,Vec3::ONE);
        }
        let emission = self.emission*weight;
        if metallic > 0. {
            let color = metal(clamped,self.specular_tint.clamp(Vec3::ZERO,Vec3::ONE),cos,roughness,self.multiscatter);
            reflect(weight*metallic*color,roughness);
            weight *= (1.-metallic).max(0.);
        }
        let mut refraction = Vec3::ZERO;
        let (mut refraction_ior, mut refraction_roughness) = (1., 0.);
        let transmission = self.transmission.clamp(0.,1.);
        if transmission > 0. {
            let ior = self.ior.max(1e-5);
            let tint = self.specular_tint.max(Vec3::ZERO);
            let color_tint = if self.thin_wall { Vec3::ONE } else {
                Vec3::new(clamped.x.sqrt(),clamped.y.sqrt(),clamped.z.sqrt())
            };
            let (mut r,mut t) = interface(tint*f0_from_ior(ior).powi(2),Vec3::ONE,color_tint,cos,roughness,ior,self.multiscatter);
            (refraction_ior,refraction_roughness) = (ior,roughness);
            if self.thin_wall {
                // Internal reflections of a thin slab, along the refracted path.
                let path = ior/(ior*ior - (1.-cos*cos)).max(0.).sqrt();
                let c = Vec3::new(clamped.x.powf(path),clamped.y.powf(path),clamped.z.powf(path));
                let denominator = Vec3::ONE - (r*c)*(r*c);
                t = Vec3::select(denominator.cmpeq(Vec3::ZERO),Vec3::ZERO,c*t*t/denominator);
                r *= Vec3::ONE + t*c;
                // A thin wall is marked by a zero IOR.
                refraction_ior = 0.;
                refraction_roughness = (roughness*(3.4*(ior-1.)*(ior-0.5).powi(2)/(ior*ior*ior)).max(0.).sqrt()).clamp(0.,1.);
            }
            reflect(weight*transmission*r,roughness);
            refraction = weight*transmission*t;
            weight *= 1.-transmission;
        }
        let ior = self.specular_ior();
        let f0 = (self.specular_tint.max(Vec3::ZERO)*f0_from_ior(ior).powi(2)).clamp(Vec3::ZERO,Vec3::ONE);
        let reflectance = interface(f0,Vec3::ONE,Vec3::ZERO,cos,roughness,ior,self.multiscatter).0;
        reflect(weight*reflectance,roughness);
        weight *= (1.-reflectance.max_element()).max(0.);
        if self.subsurface_weight > 0. {
            let sss = self.subsurface_weight.clamp(0.,1.);
            diffuse += clamped*weight*sss;
            weight *= 1.-sss;
        }
        diffuse += weight*base;
        Closures {
            diffuse, reflection, emission, alpha:self.alpha.clamp(0.,1.),
            roughness:if rough_weight > 0. { rough_sum/rough_weight } else { roughness },
            refraction, ior:refraction_ior, refraction_roughness, translucent:Vec3::ZERO,
        }.material()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn prepared_opaque_preserves_split_sum_lobes() {
        let inputs = Principled {
            base:Vec3::new(1.2,0.35,0.07),metallic:0.,roughness:0.31,ior:1.47,specular_level:0.58,alpha:1.,
            specular_tint:Vec3::new(0.7,0.9,0.1),emission:Vec3::new(0.01,0.05,0.1),coat_weight:0.,
            coat_roughness:0.03,coat_ior:1.5,coat_tint:Vec3::ONE,sheen_weight:0.,sheen_roughness:0.5,
            sheen_tint:Vec3::ONE,subsurface_weight:0.,multiscatter:true,transmission:0.,thin_wall:false,
        };
        for (metallic,roughness,ior,multiscatter) in [(0.,0.31,1.47,true),(0.53,0.82,1.47,true),
            (1.,1.,1.,false),(0.43,0.,2.6,false)]
        {
            let p = Principled { metallic,roughness,ior,multiscatter,..inputs };
            let prepared = p.prepare_opaque().unwrap();
            for cosine in [0.,0.002,0.105,0.499,0.995,1.] {
                let split_sum = p.evaluate(cosine);
                let fixed = prepared.evaluate(cosine);
                for (expected,actual) in [split_sum.diffuse,split_sum.specular,split_sum.emission]
                    .as_flattened().iter().zip([fixed.diffuse,fixed.specular,fixed.emission].as_flattened())
                {
                    assert!((expected-actual).abs()<2e-6,"{expected} != {actual} at {cosine}");
                }
            }
        }
    }

    /// A white dielectric keeps its energy: what the specular layer does not
    /// reflect reaches the diffuse layer.
    #[test]
    fn specular_reflectance_is_taken_from_diffuse() {
        let material = Principled {
            base:Vec3::ONE, metallic:0., roughness:0.5, ior:1.5, specular_level:0.5, alpha:1.,
            specular_tint:Vec3::ONE, emission:Vec3::ZERO, coat_weight:0., coat_roughness:0.03, coat_ior:1.5,
            coat_tint:Vec3::ONE, sheen_weight:0., sheen_roughness:0.5, sheen_tint:Vec3::ONE, subsurface_weight:0.,
            multiscatter:true, transmission:0., thin_wall:false,
        }.evaluate(1.);
        let reflectance = material.specular[0];
        assert!((0.02..0.08).contains(&reflectance),"{reflectance}");
        assert!((material.diffuse[0] + reflectance - 1.).abs() < 1e-4);
    }

    #[test]
    fn normal_incidence_table_matches_the_fresnel_term() {
        let lut = brdf(1.,0.);
        assert!((lut.truncate() - glam::Vec2::X).length() < 1e-3);
    }
}
