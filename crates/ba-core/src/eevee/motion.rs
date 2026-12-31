use ba_scene_graph::Snapshot;
use glam::{IVec2, Mat4, Vec2, Vec3, Vec4};
use rayon::prelude::*;

use crate::{bmesh::Mesh, preview_raster::{Camera, SurfaceRaster}};

pub(super) struct Motion {
    cameras: [SurfaceRaster; 2],
    transforms: Vec<[Mat4; 2]>,
}

impl Motion {
    pub fn new(snapshot: &Snapshot, neighbors: &[std::sync::Arc<Snapshot>; 2], cameras: [Camera; 2], size: [usize; 2]) -> anyhow::Result<Self> {
        let [width, height] = size;
        let empty = Mesh::default();
        let project = |camera| SurfaceRaster::new(&empty, camera, width, height, false, &[], &[], &[], false,false);
        let cameras = [project(cameras[0])?, project(cameras[1])?];
        let transforms = std::iter::once([Mat4::IDENTITY; 2]).chain(crate::scene::entities(snapshot).map(|entity| {
            let matrix = |t: [f32; 12]| Mat4::from_cols(
                Vec4::new(t[0], t[4], t[8], 0.),
                Vec4::new(t[1], t[5], t[9], 0.),
                Vec4::new(t[2], t[6], t[10], 0.),
                Vec4::new(t[3], t[7], t[11], 1.),
            );
            let current = matrix(entity.transform);
            if current.determinant().abs() < 1e-20 { return [Mat4::IDENTITY; 2]; }
            let inverse = current.inverse();
            std::array::from_fn(|step| {
                neighbors[step].entity(entity.id).filter(|other| other.geometry != [0; 16] && other.transform != entity.transform)
                    .map_or(Mat4::IDENTITY, |other| matrix(other.transform) * inverse)
            })
        })).collect();
        Ok(Self { cameras, transforms })
    }

    pub fn sample(&self, group: u32, world: Vec3, pixel: Vec2, background: bool, size: [usize; 2]) -> [f32; 4] {
        let positions = if background { [world;2] } else {
            self.transforms.get(group as usize).copied().unwrap_or([Mat4::IDENTITY;2])
                .map(|transform| transform.transform_point3(world))
        };
        self.project(positions,pixel,background,size)
    }

    pub fn sample_points(&self, positions: [Vec3;2], pixel: Vec2, size: [usize;2]) -> [f32;4] {
        self.project(positions,pixel,false,size)
    }

    fn project(&self, positions: [Vec3;2], pixel: Vec2, background: bool, [width,height]: [usize;2]) -> [f32;4] {
        let extent = Vec2::new(width as f32, height as f32);
        let [previous, next] = std::array::from_fn(|step| {
            let view = self.cameras[step].world_to_view();
            let view_point = if background { view.transform_vector3(positions[step]) }
                else { view.transform_point3(positions[step]) };
            let dest = self.cameras[step].project_view_point(view_point).truncate();
            let ndc = dest / extent * 2. - Vec2::ONE;
            if !ndc.is_finite() || ndc.abs().max_element() > 5. { pixel } else { dest }
        });
        [previous.x - pixel.x, pixel.y - previous.y, pixel.x - next.x, next.y - pixel.y]
    }
}

const TILE: usize = 32;
const GATHER: usize = 8;

#[derive(Default)]
pub(super) struct Blur {
    velocities: Vec<[Vec2;2]>,
    max_motion: Vec<[Vec2;2]>,
    indirection: Vec<[(u32,usize);2]>,
    output: Vec<[f32;4]>,
}

#[derive(Default)]
struct Gather {
    foreground: Vec4,
    background: Vec4,
    weight: Vec3,
}

impl Blur {
    /// Spread the two shutter endpoint velocities through intersected tiles,
    /// then recover foreground and background separately along each vector.
    pub(super) fn apply(&mut self, colors: &mut Vec<[f32;4]>, surfaces: &[super::Surface],
        size: [usize;2], depth_scale: f32, far: f32, step: u32,
        velocity: impl Fn(usize,&super::Surface) -> [f32;4] + Sync,
    ) {
        let [width,height] = size;
        let extent = Vec2::new(width as f32,height as f32);
        let reach = extent.length();
        let clamp_motion = |v: Vec2| v.clamp_length_max(reach);
        let index = |x: usize,y: usize| (height-1-y)*width+x;
        self.velocities.resize(surfaces.len(),[Vec2::ZERO;2]);
        let vectors = |(i,(out,surface)): (usize,(&mut [Vec2;2],&super::Surface))| {
            let [px,py,nx,ny] = velocity(i,surface);
            *out = [clamp_motion(Vec2::new(px,py)),clamp_motion(Vec2::new(-nx,-ny))];
        };
        if surfaces.len() >= 128*1024 {
            self.velocities.par_iter_mut().zip(surfaces).enumerate().for_each(vectors);
        } else {
            self.velocities.iter_mut().zip(surfaces).enumerate().for_each(vectors);
        }
        let [cols,rows] = size.map(|n| n.div_ceil(TILE));
        let tiles = cols*rows;
        self.max_motion.resize(tiles,[Vec2::ZERO;2]);
        let flatten = |(tile,out): (usize,&mut [Vec2;2])| {
            let (tx,ty) = (tile%cols,tile/cols);
            let mut largest = [0;2];
            *out = [Vec2::ZERO;2];
            for ly in 0..TILE.min(height-ty*TILE) {
                for lx in 0..TILE.min(width-tx*TILE) {
                    let (x,y) = (tx*TILE+lx,ty*TILE+ly);
                    let p = Vec2::new(x as f32+0.5,y as f32+0.5);
                    for (step,&v) in self.velocities[index(x,y)].iter().enumerate() {
                        let edge = Vec2::select(v.cmpgt(Vec2::ZERO),extent-p,-p);
                        let clip = Vec2::select(v.cmpne(Vec2::ZERO),edge/v,Vec2::splat(f32::INFINITY)).min_element().clamp(0.,1.);
                        let vector = clip*v;
                        let payload = ((vector.length().ceil() as u32).min(65535)<<16) | ((ly as u32)<<8) | lx as u32;
                        if payload > largest[step] { largest[step]=payload;out[step]=vector; }
                    }
                }
            }
        };
        if tiles >= 128 { self.max_motion.par_iter_mut().enumerate().for_each(flatten); }
        else { self.max_motion.iter_mut().enumerate().for_each(flatten); }
        if self.max_motion.iter().all(|vectors| vectors.iter().all(|v| v.length_squared() < 0.25)) { return; }
        self.indirection.clear();
        self.indirection.resize(tiles,[(0,0);2]);
        for (tile,&motion) in self.max_motion.iter().enumerate() {
            let p = IVec2::new((tile%cols) as i32,(tile/cols) as i32);
            let limits = IVec2::new(cols as i32-1,rows as i32-1);
            let payload = motion.map(|v| ((v.length().ceil() as u32).min(0x3fff)<<18)
                | (((p.x as u32)&511)<<9) | ((p.y as u32)&511));
            for v in motion {
                let end = p + (v.signum()*(v.abs()/TILE as f32).ceil()).as_ivec2();
                let min = p.min(end).max(IVec2::ZERO);
                let max = p.max(end).min(limits);
                let n = v.perp().normalize_or_zero();
                for y in min.y..=max.y {
                    for x in min.x..=max.x {
                        let d = IVec2::new(x,y)-p;
                        if d.as_vec2().dot(n).abs() >= std::f32::consts::SQRT_2 { continue; }
                        let dest = &mut self.indirection[y as usize*cols+x as usize];
                        for step in 0..2 {
                            if payload[step] > dest[step].0 { dest[step]=(payload[step],tile); }
                        }
                    }
                }
            }
        }
        let depth = |i: usize| -surfaces[i].axial_depth().min(far);
        let offset = super::radical_inverse(step+1,2);
        let noise = |p: Vec2, seed: f32| {
            let p = p + seed*(Vec2::new(47.,17.)*0.695);
            (offset + 52.982_918 * p.dot(Vec2::new(0.067_110_56,0.005_837_15)).fract()).fract()
        };
        self.output.resize(colors.len(),[0.;4]);
        let gather = |(i,out): (usize,&mut [f32;4])| {
            let p = Vec2::new((i%width) as f32,(height-1-i/width) as f32);
            let jitter = ((noise(p,0.)*2.-1.)*TILE as f32*0.25) as i32;
            let tile = ((p.as_ivec2()+IVec2::splat(jitter))/TILE as i32).max(IVec2::ZERO)
                .min(IVec2::new(cols as i32-1,rows as i32-1));
            let cell = self.indirection[tile.y as usize*cols+tile.x as usize];
            let center = self.velocities[i];
            let color = Vec4::from_array(colors[i]);
            let z = depth(i);
            let mut accum = Gather { weight:Vec3::Z,..Gather::default() };
            for step in 0..2 {
                let mut limit = self.max_motion[cell[step].1][step];
                let center_len = center[step].length();
                if limit.length_squared() < center_len*center_len { limit = center[step]; }
                let t0 = noise(p,1.);
                for v in [limit,center[step]] {
                    let len = v.length();
                    if len < 0.5 { continue; }
                    for k in 0..GATHER {
                        let t = (k as f32+t0)/GATHER as f32;
                        let delta = v*t;
                        let q = (p+Vec2::splat(0.5)-delta).floor().clamp(Vec2::ZERO,extent-Vec2::ONE);
                        let j = index(q.x as usize,q.y as usize);
                        let sample = self.velocities[j][step];
                        let sample_len = sample.length();
                        if sample_len >= 0.5 && delta.dot(sample) <= 0. { continue; }
                        let dz = depth_scale*(depth(j)-z);
                        let weights = (Vec2::new(0.5-dz,0.5+dz)).clamp(Vec2::ZERO,Vec2::ONE)
                            * (Vec2::new(center_len,sample_len)-len*t+1.).clamp(Vec2::ZERO,Vec2::ONE);
                        let sample = Vec4::from_array(colors[j]);
                        accum.background += sample*weights.x;
                        accum.foreground += sample*weights.y;
                        accum.weight += weights.extend(1.);
                    }
                }
            }
            let w = if accum.weight.x < 1. && center[0].length()+center[1].length() < 0.5 { 1. } else { 1./(50.*GATHER as f32*4.) };
            accum.background += color*w;
            accum.weight.x += w;
            let blend = (1.-(accum.weight.x+accum.weight.y)/accum.weight.z).clamp(0.,1.);
            *out = ((accum.foreground+accum.background)/accum.weight.z
                + accum.background*(blend/accum.weight.x)).to_array();
        };
        if surfaces.len() >= 128*1024 { self.output.par_iter_mut().enumerate().for_each(gather); }
        else { self.output.iter_mut().enumerate().for_each(gather); }
        std::mem::swap(colors,&mut self.output);
    }
}
