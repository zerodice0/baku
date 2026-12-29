use super::{Light, Mat4, PI, Vec3, Vec4, program::{Program, Scratch, Texture}, rgb};
use glam::Vec2;
use rayon::prelude::*;
use anyhow::{Context, Result, bail, ensure};
use ba_scene_graph::{Id, Snapshot, shader::{MaterialGraph, Value}};
use crate::dom::geom::TriBvh;
use rustc_hash::FxHashMap;
use std::sync::Arc;

#[derive(Clone, Copy, Default, PartialEq)]
pub(super) struct Medium {
    scattering: Vec3,
    extinction: Vec3,
    emission: Vec3,
    anisotropy: f32,
    absorbs_world: bool,
}

fn link<'a>(graph: &'a MaterialGraph, id: u32, input: &str) -> Option<&'a ba_scene_graph::shader::Link> {
    graph.links.iter().find(|link| link.dst == id && link.inlet == input)
}

fn value<'a>(graph: &'a MaterialGraph, id: u32, input: &str) -> Result<Option<&'a Value>> {
    if let Some(link) = link(graph, id, input) {
        let node = &graph.nodes[&link.src];
        ensure!(matches!(node.ty, "color" | "value"), "heterogeneous world volume input {} is not supported", node.ty);
        Ok(node.params.get("value"))
    } else { Ok(graph.nodes[&id].params.get(input)) }
}

#[derive(Clone, Copy)]
pub(crate) struct StudioEnvironment<'a> {
    pub name: &'a str,
    pub rotation: f32,
    pub camera_space: bool,
    pub background_opacity: f32,
    pub intensity: f32,
    pub blur: f32,
}

fn embedded_studio(name: &str) -> Option<&'static [u8]> {
    macro_rules! assets {
        ($($name:literal),+) => {
            match name {
                $($name => Some(include_bytes!(concat!("studiolights/world/",$name)).as_slice()),)+
                _ => None,
            }
        };
    }
    assets!("city.exr","courtyard.exr","forest.exr","interior.exr","night.exr","studio.exr","sunrise.exr","sunset.exr")
}

#[derive(Default)]
pub(super) struct Sky {
    constant: Vec3,
    maps: Vec<(Texture,bool,f32)>,
    program: Option<(Program,f32)>,
    procedural: Vec<(super::sky::Sky,f32)>,
    transform: Option<Mat4>,
    sun_threshold: f32,
}

pub(super) struct WorldSun {
    pub direction: Vec3,
    pub irradiance: Vec3,
    pub half_angle: f32,
}

impl Sky {
    pub(super) fn studio(options: &StudioEnvironment<'_>, view: Mat4) -> Result<(Self,Vec3)> {
        let name = if options.name.is_empty() { "forest.exr" } else { options.name };
        let image = match super::workbench::resource("world",name) {
            Ok(path) => image::open(path)?,
            Err(error) => image::load_from_memory(embedded_studio(name).ok_or(error)?)?,
        };
        let texture = Texture::studio(image)?;
        let rotation = Mat4::from_rotation_z(options.rotation);
        let transform = if options.camera_space {
            rotation * Mat4::from_rotation_x(-PI*0.5) * Mat4::from_scale(Vec3::new(1.,-1.,1.)) * view
        } else { rotation };
        let mut sky = Self { maps:vec![(texture,false,options.intensity)],transform:Some(transform),..Self::default() };
        let ambient = sky.ambient();
        if options.blur > 0. && options.background_opacity > 0. { sky.maps[0].0.blur(options.blur); }
        Ok((sky,ambient))
    }

    pub(super) fn dynamic(&self) -> bool {
        !self.maps.is_empty() || !self.procedural.is_empty() || self.program.is_some()
    }

    pub(super) fn radiance(&self, direction: Vec3) -> Vec3 {
        let direction = self.transform.map_or(direction,|matrix| matrix.transform_vector3(direction));
        if let Some((program,strength)) = &self.program {
            thread_local! { static SCRATCH: std::cell::RefCell<Scratch> = Default::default(); }
            return SCRATCH.with_borrow_mut(|scratch| program.world_radiance(scratch,direction)) * *strength;
        }
        let image = self.maps.iter().fold(self.constant,|sum,(texture,mirror,strength)| {
            sum + texture.sample_environment(direction,*mirror).truncate() * *strength
        });
        self.procedural.iter().fold(image,|sum,(model,strength)| sum+model.radiance(direction) * *strength)
    }
    pub(super) fn indirect_radiance(&self, direction: Vec3) -> Vec3 {
        let rgb = self.radiance(direction);
        if self.sun_threshold > 0. { clamp_brightness(rgb, self.sun_threshold) } else { rgb }
    }

    pub(super) fn extract_procedural_sun(&mut self, threshold: f32) -> Option<WorldSun> {
        if threshold <= 0. { return None; }
        // Uniform solid-angle quadrature over the analytic disc. The disc may
        // be smaller than an environment-map texel; do not rely on hitting it
        // in the low-frequency ambient integration or storing it as f16.
        const RADIAL: u32 = 8;
        const AZIMUTH: u32 = 16;
        let (mut irradiance, mut moment, mut weight) = (Vec3::ZERO, Vec3::ZERO, 0.);
        for (sky, strength) in &self.procedural {
            let Some((axis, half_angle)) = sky.sun_disc() else { continue; };
            if *strength <= 0. { continue; }
            let (u, v) = axis.any_orthonormal_pair();
            let radius = (half_angle * 0.5).sin();
            let solid_angle = 4. * PI * radius * radius;
            let da = solid_angle / (RADIAL * AZIMUTH) as f32;
            for i in 0..RADIAL {
                let angle = 2. * (radius * ((i as f32 + 0.5) / RADIAL as f32).sqrt()).asin();
                let (sin, cos) = angle.sin_cos();
                for j in 0..AZIMUTH {
                    let (y, x) = ((2. * PI / AZIMUTH as f32) * (j as f32 + 0.5 * (i % 2) as f32)).sin_cos();
                    let ray = axis * cos + (u * x + v * y) * sin;
                    let radiance = sky.radiance(ray) * *strength;
                    let contribution = (radiance - clamp_brightness(radiance, threshold)) * da;
                    let sample_weight = contribution.element_sum().max(0.);
                    irradiance += contribution;
                    weight += sample_weight;
                    moment += ray * sample_weight;
                }
            }
        }
        if weight == 0. { return None; }
        let direction = moment.try_normalize()?;
        // Mean resultant length of a uniformly illuminated spherical cap.
        let half_angle = (2. * (moment.length() / weight) - 1.).clamp(-1., 1.).acos();
        self.sun_threshold = threshold;
        Some(WorldSun { direction, irradiance, half_angle })
    }

    pub(super) fn ambient(&self) -> Vec3 {
        if !self.dynamic() { return self.constant; }
        const N: usize = 128;
        (0..N).fold(Vec3::ZERO,|sum,i| {
            let z = 2. * (i as f32 + 0.5) / N as f32 - 1.;
            let phi = 2.399_963_1 * i as f32;
            let r = (1. - z*z).sqrt();
            sum + self.indirect_radiance(Vec3::new(r*phi.cos(),r*phi.sin(),z))
        }) / N as f32
    }
}

fn clamp_brightness(rgb: Vec3, threshold: f32) -> Vec3 {
    rgb * (threshold / rgb.max_element().max(threshold))
}

pub(super) fn world(snapshot: &Snapshot, graph: &MaterialGraph, strength: f32) -> Result<(Sky,Medium)> {
    let mut sky = Sky::default();
    let shader_inputs = graph.links.iter().any(|edge| {
        let Some(target) = graph.nodes.get(&edge.dst) else { return false; };
        let source = &graph.nodes[&edge.src];
        match (target.ty,edge.inlet) {
            ("background_shader","color") if matches!(source.ty,"environment_texture" | "sky_texture") =>
                link(graph,edge.src,"vector").is_some(),
            ("background_shader" | "emission","color" | "strength") | ("mix_closure","fac") =>
                !matches!(source.ty,"color" | "value"),
            _ => false,
        }
    });
    let mut medium = match link(graph,0,"surface") {
        Some(_) if shader_inputs => {
            sky.program = Some((Program::compile(graph,snapshot)?,strength));
            Medium::default()
        }
        Some(root) => closure(snapshot,graph,root.src,&mut sky,1.)?,
        None => Medium::default(),
    };
    if let Some(root) = link(graph,0,"volume") {
        medium = medium.plus(object_medium(snapshot,graph,root.src)?);
    }
    sky.constant *= strength;
    for (_,_,weight) in &mut sky.maps { *weight *= strength; }
    for (_,weight) in &mut sky.procedural { *weight *= strength; }
    Ok((sky,medium))
}

fn marker<'a>(snapshot: &'a Snapshot, graph: &MaterialGraph, id: u32) -> Option<&'a [u8]> {
    let node = graph.nodes.get(&link(graph,id,"color")?.src)?;
    let Value::Asset(hash) = node.params.get("filename").or_else(|| node.params.get("image"))? else { return None; };
    let bytes = snapshot.bytes(*hash).or_else(|| snapshot.asset(hash[..16].try_into().ok()?))?;
    (matches!(bytes.get(8),Some(1..=3)) && (bytes.starts_with(b"BACL0001") || bytes.starts_with(b"BACL0002")))
        .then_some(bytes)
}

pub(super) fn is_volume_node(snapshot: &Snapshot, graph: &MaterialGraph, id: u32) -> bool {
    matches!(graph.nodes[&id].ty,"absorption_volume"|"scatter_volume"|"principled_volume")
        || (graph.nodes[&id].ty == "emission" && marker(snapshot,graph,id).is_some())
}

fn object_medium(snapshot: &Snapshot, graph: &MaterialGraph, id: u32) -> Result<Medium> {
    let node = &graph.nodes[&id];
    if matches!(node.ty,"add_closure"|"mix_closure") {
        let [a,b] = ["closure1","closure2"].map(|key| {
            link(graph,id,key).map_or(Ok(Medium::default()),|l| object_medium(snapshot,graph,l.src))
        });
        let (mut a,mut b) = (a?,b?);
        if node.ty == "mix_closure" && (a.active() || b.active()) {
            let mix = match value(graph,id,"fac")? { Some(Value::F32(v)) => v.clamp(0.,1.), _ => 0.5 };
            a = a.scaled(1.-mix);
            b = b.scaled(mix);
        }
        Ok(a.plus(b))
    } else if is_volume_node(snapshot,graph,id) {
        closure(snapshot,graph,id,&mut Sky::default(),1.)
    } else { Ok(Medium::default()) }
}

/// Premultiplied radiance and spectral transmission over a ray segment.
#[derive(Clone,Copy)]
pub(super) struct Transfer {
    pub light: Vec3,
    pub transmission: Vec3,
}

impl Transfer {
    const EMPTY: Self = Self { light:Vec3::ZERO,transmission:Vec3::ONE };

    fn then(self, behind: Self) -> Self {
        Self {
            light:self.light+self.transmission*behind.light,
            transmission:self.transmission*behind.transmission,
        }
    }

    fn lerp(self,b: Self,t: f32) -> Self {
        Self { light:self.light.lerp(b.light,t),transmission:self.transmission.lerp(b.transmission,t) }
    }

    pub fn over(self, pixel: Vec4) -> Vec4 {
        let alpha = 1.-(1.-pixel.w)*self.transmission.element_sum()/3.;
        (self.light+self.transmission*pixel.truncate()).extend(alpha)
    }
}

pub(super) struct VolumeLight {
    pub light: Light,
    pub power: Vec3,
    pub inverse_radius_squared: f32,
    pub shape_radius: f32,
    pub axis: [Vec3;2],
    pub half_size: Vec2,
    pub spot_scale: Vec2,
    pub ellipse: bool,
}

impl VolumeLight {
    fn incoming(&self,p: Vec3) -> (Vec3,f32,f32) {
        let light = &self.light;
        let kind = light.position[3] as u32;
        if kind == 2 { return (rgb(light.direction),1.,f32::INFINITY); }
        let mut delta = rgb(light.position)-p;
        if kind == 4 {
            let point = Vec2::new(-delta.dot(self.axis[0]),-delta.dot(self.axis[1]));
            let closest = if self.ellipse { point/(point/self.half_size).length().max(1.) }
                else { point.clamp(-self.half_size,self.half_size) };
            delta += self.axis[0]*closest.x+self.axis[1]*closest.y;
        }
        let d2 = delta.length_squared();
        if d2<=f32::MIN_POSITIVE { return (Vec3::ZERO,0.,0.); }
        let distance = d2.sqrt();
        let l = delta/distance;
        let axis = rgb(light.direction).dot(l);
        let angular = match kind {
            3 if axis>0. => {
                let local = Vec2::new(l.dot(self.axis[0]),l.dot(self.axis[1]))*self.spot_scale/axis;
                let ellipse = (1.+local.length_squared()).sqrt().recip();
                let t = ((ellipse-light.power[3])/light.auxiliary[3].max(1e-8)).clamp(0.,1.);
                t*t*(3.-2.*t)
            }
            3 => 0.,
            4 => axis.clamp(0.,1.),
            _ => 1.,
        };
        let influence = (1.-(d2*self.inverse_radius_squared).powi(2)).clamp(0.,1.).powi(2);
        let f = d2+self.shape_radius*self.shape_radius;
        (l,2.*influence*angular/(f+distance*f.sqrt()),distance)
    }
}

pub(super) struct Lighting<'a,'mesh> {
    pub lights: &'a [VolumeLight],
    pub shadows: Option<&'a super::shadows::Shadows<'mesh>>,
    pub ambient: Vec3,
    pub world_extinction: Vec3,
    pub self_shadow: bool,
}

pub(crate) struct ObjectMedia(Vec<(Arc<TriBvh>,Mat4,Medium)>);

impl ObjectMedia {
    pub(crate) fn new(snapshot: &Snapshot, enabled: bool) -> Result<Self> {
        let mut objects = Vec::new();
        if !enabled { return Ok(Self(objects)); }
        let mut materials = FxHashMap::<Id,Medium>::default();
        let mut geometry = FxHashMap::<Id,Arc<TriBvh>>::default();
        for entity in crate::scene::entities(snapshot) {
            if entity.geometry == [0;16] || entity.visibility&1 == 0 { continue; }
            let Some(mesh) = snapshot.mesh_view(entity.geometry) else { continue; };
            let mut medium = None;
            for material in crate::dom::render::entity_slot_ids(snapshot,&entity,mesh.slots) {
                use std::collections::hash_map::Entry;
                let candidate = *match materials.entry(material) {
                    Entry::Occupied(entry) => entry.into_mut(),
                    Entry::Vacant(entry) => {
                        let mut medium = Medium::default();
                        if let Some(graph) = snapshot.material(material) {
                            // BACL procedural volumes still arrive through the surface.
                            for port in ["surface","volume"] {
                                if let Some(root) = link(&graph,0,port) {
                                    medium = medium.plus(object_medium(snapshot,&graph,root.src)?);
                                }
                            }
                        }
                        entry.insert(medium)
                    }
                };
                if candidate.active() {
                    ensure!(medium.is_none_or(|old| old == candidate),"multiple distinct volume materials on one realtime mesh");
                    medium = Some(candidate);
                }
            }
            let Some(medium) = medium else { continue; };
            let t = entity.transform;
            let matrix = Mat4::from_cols(
                Vec4::new(t[0],t[4],t[8],0.),Vec4::new(t[1],t[5],t[9],0.),
                Vec4::new(t[2],t[6],t[10],0.),Vec4::new(t[3],t[7],t[11],1.));
            if matrix.determinant().abs() <= 1e-30 { continue; }
            let bvh = geometry.entry(entity.geometry).or_insert_with(|| {
                let positions: Vec<_> = (0..mesh.positions.len()).map(|i| mesh.position(i).unwrap_or_default().map(f64::from)).collect();
                let triangles: Vec<_> = (0..mesh.indices.len()).filter_map(|i| mesh.triangle(i)).collect();
                Arc::new(TriBvh::build(&positions,&triangles))
            });
            objects.push((Arc::clone(bvh),matrix.inverse(),medium));
        }
        Ok(Self(objects))
    }

    pub fn active(&self) -> bool { !self.0.is_empty() }

    pub(super) fn depth_range(&self,view: Mat4) -> Option<[f32;2]> {
        let mut range = [f32::INFINITY,f32::NEG_INFINITY];
        for (geometry,to_local,_) in &self.0 {
            let Some((min,max)) = geometry.bounds() else { continue; };
            let to_view = view*to_local.inverse();
            for corner in 0..8 {
                let p = Vec3::from_array(std::array::from_fn(|axis| {
                    (if corner&(1<<axis)==0 { min[axis] } else { max[axis] }) as f32
                }));
                let depth = -to_view.transform_point3(p).z;
                range[0] = range[0].min(depth);
                range[1] = range[1].max(depth);
            }
        }
        (range[0]<range[1]).then_some(range)
    }

    fn intervals(&self,origin: Vec3,ray: Vec3,view_to_world: Mat4,range: [f32;2],intervals: &mut Vec<(f32,f32,Medium)>) {
        intervals.clear();
        if self.0.is_empty() { return; }
        let world_origin = view_to_world.transform_point3(origin);
        let world_ray = view_to_world.transform_vector3(ray);
        for (bvh,to_local,medium) in &self.0 {
            let eye = to_local.transform_point3(world_origin).to_array().map(f64::from);
            let dir = to_local.transform_vector3(world_ray).to_array().map(f64::from);
            let hits = bvh.raycast_all(eye,dir,f64::INFINITY);
            let mut crossings = hits.into_iter().filter(|hit| hit.normal.iter().zip(dir).map(|(n,d)| n*d).sum::<f64>().abs() > 1e-10)
                .map(|hit| hit.t as f32).collect::<Vec<_>>();
            crossings.dedup_by(|a,b| (*a-*b).abs() <= f32::EPSILON*a.abs().max(b.abs()).max(1.));
            let mut start = if crossings.len()%2 != 0 { Some(0_f32) } else { None };
            for hit in crossings {
                if let Some(a) = start.take() {
                    let a = a.max(range[0]);
                    let b = hit.min(range[1]);
                    if a < b { intervals.push((a,b,*medium)); }
                } else { start = Some(hit); }
                if hit >= range[1] { break; }
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    pub(super) fn integrate(&self, world: Medium, origin: Vec3, ray: Vec3,
        view_to_world: Mat4, range: [f32;2], lighting: &Lighting<'_, '_>, samples: u32, jitter: f32,
    ) -> Transfer {
        if range[1] <= range[0] { return Transfer::EMPTY; }
        let mut intervals = Vec::new();
        self.intervals(origin,ray,view_to_world,range,&mut intervals);
        if intervals.is_empty() { return world.integrate(origin,ray,range,lighting,samples,jitter); }
        let mut edges = Vec::with_capacity(2+2*intervals.len());
        edges.extend(range);
        for &(a,b,_) in &intervals { edges.extend([a,b]); }
        edges.sort_unstable_by(f32::total_cmp);
        edges.dedup();
        let mut result = Transfer::EMPTY;
        for edge in edges.windows(2) {
            let a = edge[0];
            let b = edge[1];
            let medium = intervals.iter().filter(|&&(start,end,_)| start <= a && b <= end)
                .fold(world,|sum,&(_,_,medium)| sum.plus(medium));
            result = result.then(medium.integrate(origin,ray,[a,b],lighting,samples,jitter));
            if result.transmission.max_element() < 1e-6 { break; }
        }
        result
    }
}

pub(super) struct DepthGrid {
    range: [f32;2],
    distribution: f32,
    exponent: f32,
    boundaries: Vec<f32>,
}

impl DepthGrid {
    pub fn new(range: [f32;2],count: u32,distribution: f32,perspective: bool) -> Option<Self> {
        if range[1]<=range[0] { return None; }
        let distribution = if perspective { 4.*(1.-distribution).max(0.01) } else { 0. };
        let exponent = if perspective { (1./distribution).exp2()-1. } else { 0. };
        let mut grid = Self { range,distribution,exponent,boundaries:Vec::new() };
        grid.boundaries = (0..=count).map(|i| grid.depth(i as f32/count as f32)).collect();
        Some(grid)
    }

    fn depth(&self,t: f32) -> f32 {
        let mapped = if self.distribution!=0. { ((t/self.distribution).exp2()-1.)/self.exponent } else { t };
        self.range[0]+(self.range[1]-self.range[0])*mapped
    }

    fn coord(&self,z: f32) -> f32 {
        let t = (z-self.range[0])/(self.range[1]-self.range[0]);
        if self.distribution!=0. { self.distribution*(1.+t*self.exponent).max(1e-8).log2() } else { t }
    }

    fn slices(&self) -> usize { self.boundaries.len()-1 }
}

pub(super) struct Froxels<'a> {
    size: [usize;2],
    height: usize,
    tile: usize,
    depth: &'a DepthGrid,
    values: Vec<Transfer>,
}

impl<'a> Froxels<'a> {
    #[allow(clippy::too_many_arguments)]
    pub fn new(media: &ObjectMedia, world: Medium, depth: &'a DepthGrid, lighting: &Lighting<'_, '_>, view_to_world: Mat4,
        [width,height]: [usize;2], tile: usize,jitter: f32, ray: impl Fn(Vec2) -> (Vec3,Vec3) + Sync,
    ) -> Option<Self> {
        let slices = depth.slices();
        let (nx,ny) = (width.div_ceil(tile),height.div_ceil(tile));
        let count = nx.checked_mul(ny)?.checked_mul(slices)?;
        // For an oversized grid preserve the render extent and integrate rays
        // without allocating a second full-resolution 3D image.
        if count.checked_mul(size_of::<Transfer>())?>128*1024*1024 { return None; }
        let mut values = vec![Transfer::EMPTY;count];
        let fill = |intervals: &mut Vec<_>,(column,output): (usize,&mut [Transfer])| {
            let (x,y) = (column%nx,column/nx);
            let xy = Vec2::new((x as f32+0.5)*tile as f32,height as f32-(ny as f32-y as f32-0.5)*tile as f32);
            let (origin,dir) = ray(xy);
            media.intervals(origin,dir,view_to_world,depth.range,intervals);
            let speed = dir.length();
            let toward = dir/speed;
            // Blender's volume jitter is per column and measured in slices.
            let noise = (52.9829189*((0.06711056*x as f32+0.00583715*(ny-1-y) as f32).fract())+jitter).fract();
            let mut total = Transfer::EMPTY;
            for (i,(dst,bounds)) in output.iter_mut().zip(depth.boundaries.windows(2)).enumerate() {
                let sample = ((i as f32+0.5-noise)/slices as f32).max(0.);
                let z = depth.depth(sample);
                let medium = intervals.iter().filter(|&&(a,b,_)| a<=z && z<b).fold(world,|sum,&(_,_,m)| sum.plus(m));
                if medium.active() && total.transmission.max_element()>1e-6 {
                    let source = medium.source(origin+dir*z,toward,lighting);
                    total = total.then(medium.step(source,(bounds[1]-bounds[0])*speed));
                }
                *dst = total;
            }
        };
        if count>=16*1024 { values.par_chunks_mut(slices).enumerate().for_each_init(Vec::new,fill); }
        else {
            let mut intervals = Vec::new();
            values.chunks_mut(slices).enumerate().for_each(|column| fill(&mut intervals,column));
        }
        Some(Self { size:[nx,ny],height,tile,depth,values })
    }

    pub fn segment(&self, x: usize, y: usize, range: [f32; 2]) -> Transfer {
        let [near, far] = range;
        if far <= near { return Transfer::EMPTY; }
        let end = self.resolve(x, y, far);
        if near <= self.depth.range[0] { return end; }
        // The grid stores camera-to-depth transfers. Remove the shared front
        // transfer to composite successive surface and Gaussian depth events.
        let start = self.resolve(x, y, near);
        let inverse = Vec3::select(start.transmission.cmpgt(Vec3::ZERO),
            start.transmission.recip(), Vec3::ZERO);
        Transfer {
            light: ((end.light - start.light) * inverse).max(Vec3::ZERO),
            transmission: (end.transmission * inverse).clamp(Vec3::ZERO, Vec3::ONE),
        }
    }

    pub fn resolve(&self,x: usize,y: usize,z: f32) -> Transfer {
        let slices = self.depth.slices();
        let axis = |v: f32,max: usize| {
            let p = v.clamp(0.,(max-1) as f32);
            let i = p as usize;
            (i,(i+1).min(max-1),p-i as f32)
        };
        let (x0,x1,tx) = axis((x as f32+0.5)/self.tile as f32-0.5,self.size[0]);
        let padded_top = (self.size[1]*self.tile-self.height) as f32;
        let (y0,y1,ty) = axis((y as f32+padded_top+0.5)/self.tile as f32-0.5,self.size[1]);
        let (z0,z1,tz) = axis(self.depth.coord(z)*slices as f32-1.5,slices);
        let at = |x: usize,y: usize,z: usize| self.values[(y*self.size[0]+x)*slices+z];
        let sample = |z| at(x0,y0,z).lerp(at(x1,y0,z),tx).lerp(at(x0,y1,z).lerp(at(x1,y1,z),tx),ty);
        sample(z0).lerp(sample(z1),tz)
    }
}

fn blackbody(temperature: f32, intensity: f32, tint: Vec3) -> Vec3 {
    if intensity <= 1e-3 { return Vec3::ZERO; }
    let t4 = temperature.max(0.).powi(4);
    let flux = (5.670373e-14/PI)*intensity.mul_add(t4-1.,1.);
    if flux <= 1e-5 { return Vec3::ZERO; }
    Vec3::from_array(crate::blend_bridge::light_temperature_rgb(temperature))*tint*flux
}

fn closure(snapshot: &Snapshot, graph: &MaterialGraph, id: u32, sky: &mut Sky, weight: f32) -> Result<Medium> {
    let node = &graph.nodes[&id];
    let scalar = |key, fallback| Ok::<_, anyhow::Error>(match value(graph, id, key)? {
        Some(Value::F32(v)) => *v, Some(Value::F3(v)) => Vec3::from_array(*v).dot(Vec3::splat(1. / 3.)), _ => fallback,
    });
    let color = |key, fallback| Ok::<_, anyhow::Error>(match value(graph, id, key)? {
        Some(Value::F3(v)) => Vec3::from_array(*v), Some(Value::F32(v)) => Vec3::splat(*v), _ => Vec3::splat(fallback),
    });
    let empty = Medium::default();
    let build = |kind, density: f32, c: Vec3, anisotropy: f32, absorption: Vec3, emission| {
        let density = if kind==3 && density<=1e-5 { 0. } else { density.max(0.) };
        let c = c.max(Vec3::ZERO);
        let scattering = if kind == 1 { Vec3::ZERO } else { c * density };
        let extinction = match kind {
            1 => (Vec3::ONE - c).max(Vec3::ZERO) * density,
            2 => scattering,
            _ => scattering + (Vec3::ONE-c).max(Vec3::ZERO)
                * (Vec3::ONE-Vec3::from_array(absorption.max(Vec3::ZERO).to_array().map(f32::sqrt))).max(Vec3::ZERO)*density,
        };
        Medium { scattering, extinction, emission, anisotropy: anisotropy.clamp(-0.999, 0.999),absorbs_world:true }
    };
    match node.ty {
        "background_shader" => {
            let strength = weight * scalar("strength",1.)?;
            let input = link(graph,id,"color").map(|link| (&graph.nodes[&link.src],link.src));
            if let Some((texture,node)) = input.filter(|(node,_)| node.ty == "environment_texture") {
                ensure!(link(graph,node,"vector").is_none(),"linked environment texture coordinates are not supported");
                let bytes = super::program::texture_asset(texture,snapshot)?;
                if let Some(model) = super::sky::Sky::decode(bytes)? {
                    sky.procedural.push((model,strength));
                } else {
                    let mirror = matches!(texture.params.get("projection"),Some(Value::Enum(v)) if v == "mirror_ball");
                    sky.maps.push((Texture::load(texture,snapshot)?,mirror,strength));
                }
            } else { sky.constant += color("color",0.05)? * strength; }
            Ok(empty)
        }
        "add_closure" | "mix_closure" => {
            let (wa, wb) = if node.ty == "mix_closure" { let f = scalar("fac",0.5)?.clamp(0.,1.); (1.-f,f) } else { (1.,1.) };
            let mut child = |key,w| link(graph,id,key).map_or(Ok(empty), |l| closure(snapshot,graph,l.src,sky,weight*w));
            let x = child("closure1",wa)?;
            let y = child("closure2",wb)?;
            let scattering = wa*x.scattering + wb*y.scattering;
            let g = wa*x.scattering.element_sum()*x.anisotropy + wb*y.scattering.element_sum()*y.anisotropy;
            Ok(Medium { scattering, extinction: wa*x.extinction + wb*y.extinction,
                emission: wa*x.emission + wb*y.emission, anisotropy: g / scattering.element_sum().max(f32::MIN_POSITIVE),
                absorbs_world:x.absorbs_world || y.absorbs_world })
        }
        "absorption_volume" => Ok(build(1, scalar("density",1.)?,color("color",0.8)?,0.,Vec3::ZERO,Vec3::ZERO)),
        "scatter_volume" => {
            ensure!(matches!(node.params.get("phase"), None) || matches!(node.params.get("phase"), Some(Value::Enum(v)) if v == "Henyey-Greenstein"), "unsupported realtime world scattering phase");
            Ok(build(2, scalar("density",1.)?,color("color",0.8)?,scalar("anisotropy",0.)?,Vec3::ZERO,Vec3::ZERO))
        }
        "principled_volume" => {
            let emission = color("emission_color",1.)?*scalar("emission_strength",0.)?
                + blackbody(scalar("temperature",1000.)?,scalar("blackbody_intensity",0.)?,color("blackbody_tint",1.)?);
            Ok(build(3,scalar("density",1.)?,color("color",0.5)?,scalar("anisotropy",0.)?,color("absorption_color",0.)?,emission))
        }
        "emission" => {
            if let Some(bytes) = marker(snapshot,graph,id) {
                ensure!(!bytes.starts_with(b"BACL0002"),"heterogeneous realtime volume grids are not supported");
                    let word = |i: usize| -> Result<u32> { Ok(u32::from_le_bytes(bytes.get(i*4..i*4+4).context("truncated world closure")?.try_into()?)) };
                    let f = |i| word(i).map(f32::from_bits);
                    let color = |i| Ok::<_,anyhow::Error>(Vec3::new(f(i)?,f(i+1)?,f(i+2)?));
                    let (kind, density, c) = (word(2)?, scalar("strength",1.)?, color(3)?);
                    let medium = match kind {
                        1 => build(1,density,c,0.,Vec3::ZERO,Vec3::ZERO),
                        2 => {
                            ensure!(word(11)? == 0, "unsupported realtime world scattering phase");
                            build(2,density,c,f(6)?,Vec3::ZERO,Vec3::ZERO)
                        }
                        3 => {
                            let emission = color(13)?*f(7)?+blackbody(f(9)?,f(8)?,color(16)?);
                            build(3,density,c,f(6)?,color(10)?,emission)
                        }
                        _ => bail!("unsupported realtime world closure kind {kind}"),
                    };
                    return Ok(medium);
            }
            sky.constant += color("color",1.)? * (weight * scalar("strength",1.)?);
            Ok(empty)
        }
        _ => bail!("unsupported realtime world closure {}", node.ty),
    }
}

impl Medium {
    pub fn active(self) -> bool { self.extinction != Vec3::ZERO || self.emission != Vec3::ZERO }

    pub fn absorbs_world(self) -> bool { self.absorbs_world }

    pub fn extinction(self) -> Vec3 { self.extinction }

    fn scaled(self,w: f32) -> Self {
        Self { scattering:self.scattering*w,extinction:self.extinction*w,emission:self.emission*w,..self }
    }

    fn plus(self,other: Self) -> Self {
        let scattering = self.scattering+other.scattering;
        let g = self.anisotropy*self.scattering.element_sum()+other.anisotropy*other.scattering.element_sum();
        Self { scattering,extinction:self.extinction+other.extinction,emission:self.emission+other.emission,
            anisotropy:g/scattering.element_sum().max(f32::MIN_POSITIVE),absorbs_world:self.absorbs_world || other.absorbs_world }
    }

    fn source(self,p: Vec3,dir: Vec3,lighting: &Lighting<'_, '_>) -> Vec3 {
        if self.scattering==Vec3::ZERO { return self.emission; }
        let g = self.anisotropy;
        let mut radiance = lighting.ambient;
        for (index,light) in lighting.lights.iter().enumerate() {
            if light.power==Vec3::ZERO { continue; }
            let (l,power,distance) = light.incoming(p);
            if power<1e-6 { continue; }
            // Blender evaluates HG against the camera ray, not the vector
            // from the froxel back towards the camera.
            let denom = (1.+g*g-2.*g*l.dot(dir)).max(1e-6);
            let phase = (1.-g*g)/(4.*PI*denom*denom.sqrt());
            if lighting.shadows.is_some_and(|shadows| shadows.volume_blocked(index,&light.light,p,l,distance)) {
                continue;
            }
            let through = if lighting.self_shadow && light.light.auxiliary[0]!=0.
                && distance.is_finite() && lighting.world_extinction!=Vec3::ZERO
            { (-lighting.world_extinction*distance).exp() } else { Vec3::ONE };
            radiance += light.power*through*(power*phase);
        }
        self.emission+self.scattering*radiance
    }

    fn step(self,source: Vec3,distance: f32) -> Transfer {
        let transmission = (self.extinction*-distance).exp();
        let attenuation = Vec3::from_array(std::array::from_fn(|c| {
            let x = self.extinction[c];
            if x<1e-8 { distance } else { -(-x*distance).exp_m1()/x }
        }));
        Transfer { light:attenuation*source,transmission }
    }

    fn integrate(self, origin: Vec3, ray: Vec3, range: [f32;2], lighting: &Lighting<'_, '_>, samples: u32,jitter: f32) -> Transfer {
        if range[1] <= range[0] || !self.active() { return Transfer::EMPTY; }
        let speed = ray.length();
        let dir = ray/speed;
        let varying = self.scattering != Vec3::ZERO && !lighting.lights.is_empty();
        let count = if varying { samples.max(1) } else { 1 };
        let boundary = |i: u32| {
            // Concentrate cells near the eye where point and spot light
            // attenuation and view-space disocclusions change most rapidly.
            let t = i as f32 / count as f32;
            range[0] + t.powi(2) * (range[1] - range[0])
        };
        let mut total = Transfer::EMPTY;
        let mut start = range[0];
        for i in 0..count {
            let end = boundary(i+1);
            let source = self.source(origin+(start+(end-start)*jitter)*ray,dir,lighting);
            total = total.then(self.step(source,(end-start)*speed));
            start = end;
            if total.transmission.max_element()<1e-6 { break; }
        }
        total
    }
}
