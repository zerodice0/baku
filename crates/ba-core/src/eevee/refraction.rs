use super::{radical_inverse, refraction_roughness, screen::{self, Depth, HiZ, Ray, ThicknessEstimate}, trace::{Projection, TraceOptions}};
use glam::{Vec2, Vec3, Vec4};

fn refract(incident: Vec3, n: Vec3, eta: f32) -> Vec3 {
    let cos = n.dot(incident);
    let k = 1. - eta*eta*(1.-cos*cos);
    if k < 0. { Vec3::ZERO } else { incident*eta - n*(eta*cos + k.sqrt()) }
}

pub(super) fn dominant_direction(n: Vec3, v: Vec3, eta: f32, roughness: f32) -> Vec3 {
    let m = roughness*roughness;
    let smooth = 1.-m;
    (-n).lerp(refract(-v,n,eta),smooth*(smooth.sqrt()+m)).normalize_or_zero()
}

pub(super) fn far_interface(n: Vec3, v: Vec3, ior: f32, roughness: f32, thickness: f32, slab: bool) -> (Vec3,Vec3,Vec3) {
    if thickness == 0. || ior == 0. { return (Vec3::ZERO,n,v); }
    let inside = dominant_direction(n,v,ior.recip(),refraction_roughness(roughness,ior));
    let cosine = inside.dot(-n);
    if slab {
        let offset = if cosine > 0. { inside*(thickness/cosine) } else { Vec3::ZERO };
        (offset,n,-inside)
    } else {
        let distance = 2.*cosine;
        (inside*(cosine*thickness),-(n + inside*distance).normalize_or_zero(),-inside)
    }
}

// Duff et al. orthonormal basis, shared with Blender's from_up_axis.
fn tangent_basis(n: Vec3) -> (Vec3,Vec3) {
    let sign = if n.z >= 0. { 1. } else { -1. };
    let a = -1./(sign+n.z);
    let b = n.x*n.y*a;
    (Vec3::new(1.+sign*n.x*n.x*a,sign*b,-sign*n.x),
     Vec3::new(b,sign+n.y*n.y*a,-n.y))
}

fn visible_ggx_normal(v: Vec3, alpha: f32, rnd: Vec2, bounded: bool) -> Vec3 {
    let h = (v*Vec3::new(alpha,alpha,1.)).normalize_or_zero();
    let bound = if bounded {
        let alpha2 = alpha*alpha;
        let a = (1.+v.truncate().length()).powi(2);
        (1.-alpha2)*a/(a + alpha2*v.z*v.z)
    } else { 1. };
    let u = 1. - 0.92*rnd.x;
    let cosine = (-h.z*bound)*(1.-u) + u;
    let l = (screen::circle(rnd.y)*(1.-cosine*cosine).max(0.).sqrt()).extend(cosine);
    let h = h + l;
    Vec3::new(alpha*h.x,alpha*h.y,h.z.max(0.)).normalize_or_zero()
}

pub(super) fn reflection(n: Vec3, v: Vec3, roughness: f32, rnd: Vec2) -> Vec3 {
    let alpha = roughness*roughness;
    if alpha < 0.02_f32.powi(2) { return 2.*v.dot(n)*n-v; }
    let (x,y) = tangent_basis(n);
    let local = Vec3::new(v.dot(x),v.dot(y),v.dot(n));
    let h = visible_ggx_normal(local,alpha,rnd,true);
    let l = 2.*local.dot(h)*h-local;
    x*l.x + y*l.y + n*l.z
}

fn ray_direction(n: Vec3, v: Vec3, alpha: f32, ior: f32, thick: bool, rnd: Vec2) -> Vec3 {
    if alpha < 0.02_f32.powi(2) {
        return if ior == 0. { -v } else { refract(-v,n,if thick { ior } else { ior.recip() }) };
    }
    let (x,y) = tangent_basis(n);
    let v = Vec3::new(v.dot(x),v.dot(y),v.dot(n));
    let normal = visible_ggx_normal(v,alpha,rnd,ior == 0.);
    let l = if ior == 0. {
        let r = 2.*v.dot(normal)*normal - v;
        Vec3::new(r.x,r.y,-r.z)
    } else { refract(-v,normal,if thick { ior } else { ior.recip() }) };
    x*l.x + y*l.y + n*l.z
}

/// Isotropic GGX transmission throughput, without Fresnel (already in the closure color).
pub(super) fn direct(n: Vec3, v: Vec3, l: Vec3, ior: f32, eta: f32, roughness: f32) -> f32 {
    let nv = n.dot(v);
    let nl = -n.dot(l);
    if nv <= 0. || nl <= 0. { return 0.; }
    let alpha_sq = roughness.powi(4).max(1e-6);
    let h0 = if ior == 0. { v + l + 2.*nl*n } else {
        let h = v + l/eta;
        if eta < 1. { -h } else { h }
    };
    let h = h0.normalize_or_zero();
    let nh = n.dot(h);
    if nh <= 0. { return 0.; }
    let vh = v.dot(h);
    let lh = l.dot(h);
    let g1 = |cos: f32| 2.*cos/(cos + ((1.-alpha_sq)*cos*cos+alpha_sq).sqrt());
    let d = (nh*alpha_sq - nh)*nh + 1.;
    let distribution = alpha_sq / (std::f32::consts::PI*d*d);
    let visible = g1(nv)*g1(nl);
    if ior == 0. { return distribution*visible/(4.*nv); }
    let ratio = eta.recip();
    let lv = l.dot(v);
    if if ratio < 1. { lv >= -ratio } else { lv*ratio >= -1. } { return 0.; }
    let jacobian = (eta*vh + lh).powi(2);
    if vh <= 0. || lh >= 0. || jacobian == 0. { return 0.; }
    distribution*visible*(vh*lh).abs() / (nv*jacobian)
}

pub(super) struct BackLayer<'a> {
    pub hiz: &'a HiZ,
    pub colors: &'a [[f32;4]],
    pub size: [usize;2],
}

impl BackLayer<'_> {
    #[allow(clippy::too_many_arguments)]
    pub fn trace(&self, index: usize, projection: Projection<'_>, settings: TraceOptions, step: u32,
        p: Vec3, n: Vec3, v: Vec3, roughness: f32, ior: f32, thickness: f32, slab: bool,
    ) -> Option<(Vec3,f32)> {
        let apparent = refraction_roughness(roughness,ior);
        let weight = ((settings.roughness + 0.2 - apparent)*5.).clamp(0.,1.);
        if weight == 0. { return None; }
        let [w,h] = self.size;
        let scale = 1 << settings.scale.ilog2();
        let [x,y] = [index%w/scale,(h-1-index/w)/scale];
        let rng_index = step*13 + 1;
        let offset = Vec2::new(radical_inverse(rng_index,5),radical_inverse(rng_index,7));
        let rng = (Vec2::new(x as f32,y as f32) + Vec2::new(47.,17.)*(0.695*5.))
            .dot(Vec2::new(0.06711056,0.00583715));
        let rand_stride = (offset.x + 52.9829189*rng.fract()).fract();
        let rand_direction = (screen::blue_noise(x,y).truncate().truncate()+offset).fract();
        let (exit,n,v) = far_interface(n,v,ior,roughness,thickness,slab);
        let direction = ray_direction(n,v,roughness*roughness,ior,thickness != 0.,rand_direction);
        if direction == Vec3::ZERO { return None; }
        let origin = p + exit;
        let depth = Depth::new(projection);
        let [near,far] = projection.clip;
        let mut length = far-near;
        if !projection.orthographic && direction.z > 0. {
            length = length.min((projection.shift.z-near-origin.z)/direction.z);
        }
        if length <= 0. { return None; }
        let ray = Ray::new(projection,depth,origin,origin+direction*length,self.size);
        let max_time = ray.max_time.max(1.1);
        let mut z = depth.device(projection.shift.z-origin.z);
        let mut estimate = ThicknessEstimate::new(z);
        let mut previous_z = ray.origin.z;
        let mut delta = z - previous_z;
        let quality = 1. - 0.95*settings.quality;
        let lod_factor = (screen::sqrt_fast(apparent)*2. - 0.4).clamp(0.,1.);
        let radius = projection.raster.pixel_scale().recip().length()*3.;
        let mut time = 1.001;
        let mut start = time;
        for i in 1..255 {
            if time >= max_time { break; }
            let stride = 1. + i as f32*quality;
            let previous_time = time;
            let previous_delta = delta;
            time = (start + stride*rand_stride).min(max_time);
            start += stride;
            let ss = ray.origin + ray.direction*time;
            z = self.hiz.at(ss.truncate(),(stride.log2()*lod_factor).floor());
            let min_thickness = depth.thickness(depth.axial(z),radius,settings.thickness);
            let z_max = z + estimate.sample(z,time,min_thickness) + (ss.z-previous_z).abs();
            delta = z - ss.z;
            previous_z = ss.z;
            if ss.z >= z && ss.z <= z_max {
                if z == 1. { return None; }
                let blend = (previous_delta / (previous_delta-delta)).clamp(0.,1.);
                let hit = ray.origin + ray.direction*(previous_time + (time-previous_time)*blend);
                let pixel = hit.truncate();
                if self.hiz.at(pixel,0.) == 1. { return None; }
                let p = screen::view_position(projection,depth,pixel,hit.z);
                let w = if projection.orthographic { 1. } else { projection.shift.z - p.z };
                let footprint = apparent*0.05*(p-origin).length() * (2.*projection.raster.pixel_scale().x) / w;
                let color = if footprint <= 1. { self.color(pixel) } else {
                    let r = (footprint-1.).clamp(0.,1.);
                    let mut sum = Vec3::ZERO;
                    for corner in [Vec2::ONE,Vec2::new(-1.,1.),Vec2::new(1.,-1.),-Vec2::ONE] {
                        let v = self.color(pixel + corner*r).max(Vec3::ZERO);
                        sum += Vec3::new(v.x.ln_1p(),v.y.ln_1p(),v.z.ln_1p());
                    }
                    let v = sum*0.25;
                    Vec3::new(v.x.exp_m1(),v.y.exp_m1(),v.z.exp_m1())
                };
                return Some((color,weight));
            }
        }
        None
    }

    fn color(&self, p: Vec2) -> Vec3 {
        let [w,h] = self.size;
        let center = (p - 0.5).clamp(Vec2::ZERO,Vec2::new((w-1) as f32,(h-1) as f32));
        let lerp = center.fract();
        let (x,y) = (center.x as usize,center.y as usize);
        let (i,j) = ((x+1).min(w-1),(y+1).min(h-1));
        let get = |x,y| Vec4::from_array(self.colors[y*w+x]).truncate();
        get(x,y).lerp(get(i,y),lerp.x).lerp(get(x,j).lerp(get(i,j),lerp.x),lerp.y)
    }
}
