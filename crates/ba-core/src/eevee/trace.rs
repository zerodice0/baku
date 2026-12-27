use super::{Material,Surface,SurfaceRaster,rgb};
use ba_blend::Value;
use glam::{Vec2,Vec3,Vec4};
use rayon::prelude::*;

#[derive(Clone,Copy)]
pub(crate) struct TraceOptions {
    pub(super) quality: f32,
    pub(super) thickness: f32,
    pub(super) roughness: f32,
    pub(super) scale: usize,
    denoise: i64,
    backface: f32,
}

impl TraceOptions {
    pub(crate) fn read(scene: Value<'_>) -> Option<Self> {
        if scene.int("eevee.flag") & (1<<14) == 0 || scene.int("eevee.ray_tracing_method") != 1 { return None; }
        let settings = scene.field("eevee.ray_tracing_options")?;
        let flag = settings.int("flag");
        Some(Self {
            quality:settings.float("screen_trace_quality").clamp(0.,1.),
            thickness:settings.float("screen_trace_thickness").max(1e-5),
            roughness:settings.float("trace_max_roughness").clamp(0.,1.),
            scale:settings.int("resolution_scale").clamp(1,16) as usize,
            denoise:if flag&1 != 0 { settings.int("denoise_stages") } else { 0 },
            backface:if flag&2 != 0 { settings.float("backface_radiance_scale").clamp(0.,1.) } else { 0. },
        })
    }
}

#[derive(Default)]
pub(super) struct Trace {
    trace: Vec<Vec4>,
    filtered: Vec<Vec4>,
    history: Vec<(Vec4,f32,u32)>,
}

#[derive(Clone,Copy)]
pub(super) struct Projection<'a> {
    pub raster: &'a SurfaceRaster,
    pub jitter: Vec2,
    pub shift: Vec3,
    pub clip: [f32;2],
    pub orthographic: bool,
}

fn end_parameter(start: Vec2, delta: Vec2, size: Vec2) -> f32 {
    let axis = |from: f32, dir: f32, max: f32| if dir > 0. { (max-from)/dir } else if dir < 0. { -from/dir } else { 1. };
    1_f32.min(axis(start.x,delta.x,size.x)).min(axis(start.y,delta.y,size.y))
}

fn hit(index: usize, size: [usize;2], surfaces: &[Surface], screen: Projection<'_>,
    direction: Vec3, thickness: f32, stride: f32,
) -> Option<(usize,f32)> {
    let [width,height] = size;
    let origin = Vec3::from_array(surfaces[index].view)-screen.shift;
    let depth = -origin.z;
    let limit = if direction.z > 0. { (depth-screen.clip[0])/direction.z }
        else if direction.z < 0. { (depth-screen.clip[1])/direction.z }
        else { screen.clip[1] };
    if limit <= 0. { return None; }
    let start = screen.raster.project_view_point(origin);
    let end = screen.raster.project_view_point(origin+direction*limit);
    let start_pixel = start.truncate()-screen.jitter;
    let delta = end.truncate()-start.truncate();
    let span = delta.abs().max_element();
    if !span.is_finite() || span < 1. { return None; }
    let end_t = end_parameter(start_pixel,delta,Vec2::new(width as f32,height as f32));
    let dt = stride/span;
    let depth_at = |t: f32| if screen.orthographic { start.z+(end.z-start.z)*t }
        else { (start.z.recip()+(end.z.recip()-start.z.recip())*t).recip() };
    let mut t = dt;
    let mut previous = depth;
    while t < end_t {
        let point = (start_pixel+delta*t).floor();
        let current = depth_at(t);
        if point.x >= 0. && point.y >= 0. && point.x < width as f32 && point.y < height as f32 {
            let i = point.y as usize*width+point.x as usize;
            let z = surfaces[i].axial_depth();
            if i != index && z.is_finite() && current.max(previous) >= z
                && current.min(previous) <= z+thickness
            {
                let n = Vec3::from_array(surfaces[i].normal);
                let edge = point.min(Vec2::new(width as f32,height as f32)-point).min_element();
                return Some((i,(edge/8.).clamp(0.,1.)*if n.dot(direction) > 0. { -1. } else { 1. }));
            }
        }
        previous = current;
        t += dt;
    }
    None
}

impl Trace {
    pub fn apply(&mut self, size: [usize;2], surfaces: &[Surface], materials: &mut [Material],
        fallback: &[Vec3], screen: Projection<'_>, options: TraceOptions, sample: u32,
        radiance: impl Fn(usize,&[Material]) -> Vec3 + Sync,
    ) {
        let count = surfaces.len();
        self.trace.resize(count,Vec4::ZERO);
        let stride = (1.+(1.-options.quality)*3.)*options.scale as f32;
        let scale = 1 << options.scale.ilog2();
        let [w,h] = size;
        let seed = sample*13+1;
        let noise_shift = Vec2::new(super::radical_inverse(seed,5),super::radical_inverse(seed,7));
        let trace = |(index,dst): (usize,&mut Vec4)| {
            *dst = Vec4::ZERO;
            let surface = &surfaces[index];
            let material = &materials[index];
            let mut n = Vec3::from_array(surface.normal);
            let roughness = material.specular[3];
            if n == Vec3::ZERO || roughness >= options.roughness || rgb(material.specular) == Vec3::ZERO { return; }
            let eye = if screen.orthographic { Vec3::Z } else { -Vec3::from_array(surface.view).normalize_or_zero() };
            if n.dot(eye) < 0. { n = -n; }
            let [x,y] = [index%w/scale,(h-1-index/w)/scale];
            let noise = (super::screen::blue_noise(x,y).truncate().truncate()+noise_shift).fract();
            let direction = super::refraction::reflection(n,eye,roughness,noise);
            let Some((i,confidence)) = hit(index,size,surfaces,screen,direction,options.thickness,stride) else { return; };
            let confidence = if confidence < 0. { -confidence*options.backface } else { confidence };
            let rough_fade = ((options.roughness-roughness)*10.).clamp(0.,1.);
            let blend = confidence*rough_fade*materials[i].diffuse[3];
            if blend > 0. { *dst = ((radiance(i,materials)-fallback[index])*blend).extend(blend); }
        };
        if count >= 128*1024 { self.trace.par_iter_mut().enumerate().for_each(trace); }
        else { self.trace.iter_mut().enumerate().for_each(trace); }

        let compatible = |a: usize,b: usize| {
            let a = &surfaces[a];
            let b = &surfaces[b];
            a.material == b.material && (a.axial_depth()-b.axial_depth()).abs() <= options.thickness
                && Vec3::from_array(a.normal).dot(Vec3::from_array(b.normal)) >= 0.9
        };
        let mut filter = |radius: usize,bilateral: bool| {
            self.filtered.resize(count,Vec4::ZERO);
            let [w,h] = size;
            let resolve = |(i,out): (usize,&mut Vec4)| {
                let [x,y] = [i%w,i/w];
                let center = self.trace[i];
                let mut value = center*2.;
                let mut weight = 2.;
                for [x,y] in [[x.saturating_sub(radius),y],[(x+radius).min(w-1),y],[x,y.saturating_sub(radius)],[x,(y+radius).min(h-1)]] {
                    let j = y*w+x;
                    if j == i || !compatible(i,j) { continue; }
                    let other = self.trace[j];
                    let factor = if bilateral { (1.+(center.truncate()-other.truncate()).length_squared()).recip() } else { 1. };
                    value += other*factor;
                    weight += factor;
                }
                *out = value/weight;
            };
            if count >= 128*1024 { self.filtered.par_iter_mut().enumerate().for_each(resolve); }
            else { self.filtered.iter_mut().enumerate().for_each(resolve); }
            std::mem::swap(&mut self.filtered,&mut self.trace);
        };
        if options.denoise&1 != 0 { filter(options.scale,false); }
        if options.denoise&4 != 0 { filter(1,true); }
        if options.denoise&2 != 0 {
            self.history.resize(count,(Vec4::ZERO,f32::INFINITY,u32::MAX));
            for ((current,previous),surface) in self.trace.iter_mut().zip(&mut self.history).zip(surfaces) {
                let z = surface.axial_depth();
                if previous.2 == surface.material && (previous.1-z).abs() <= options.thickness {
                    let lo = current.min(Vec4::ZERO)*2.;
                    let hi = current.max(Vec4::ZERO)*2.;
                    *current = current.lerp(previous.0.max(lo).min(hi),0.65);
                }
                *previous = (*current,z,surface.material);
            }
        }
        for (surface,trace) in materials.iter_mut().zip(&self.trace) {
            if trace.w > 0. {
                surface.emission = (rgb(surface.emission)+trace.truncate()*rgb(surface.specular))
                    .extend(surface.emission[3]).to_array();
            }
        }
    }
}
