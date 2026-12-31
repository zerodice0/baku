use super::{Mat4,Material,Snapshot,Surface,Vec3,Vec4,material,program,volume,world};
use anyhow::{Context,Result,ensure};
use ba_scene_graph::Id;
use rustc_hash::FxHashMap;

#[derive(Clone, Copy)]
pub struct ProbeSample {
    pub position: [f32;3],
    pub normal: [f32;3],
    pub uv: [f32;2],
}

#[derive(Clone, Copy, Default)]
pub struct ProbeMaterial {
    pub diffuse: [f32;3],
    pub emission: [f32;3],
    pub opacity: f32,
}

impl From<Material> for ProbeMaterial {
    fn from(material: Material) -> Self {
        let [r,g,b,opacity] = material.diffuse;
        let [er,eg,eb,_] = material.emission;
        Self { diffuse:[r,g,b],emission:[er,eg,eb],opacity }
    }
}

enum Shader {
    Constant(Material),
    Program(program::Program),
}

pub struct ProbeEvaluator<'a> {
    snapshot: &'a Snapshot,
    sky: volume::Sky,
    shaders: FxHashMap<Id,Shader>,
    bounds: FxHashMap<Id,(Vec3,Vec3)>,
    scratch: program::Scratch,
}

pub(super) struct Irradiance<'a> {
    rows: [&'a [[u8;12]];4],
    valid: &'a [u8],
    size: [usize;3],
    inverse: Mat4,
    extent: f32,
    intensity: f32,
    threshold: u8,
    big_endian: bool,
}

pub(super) fn irradiance<'a>(snapshot: &Snapshot, sidecar: &'a crate::blend_bridge::BlendSidecar) -> Vec<Irradiance<'a>> {
    let blend = sidecar.blend();
    let big_endian = matches!(blend.header().endian,ba_blend::Endian::Big);
    let mut grids: Vec<_> = blend.ids("OB").filter_map(|object| {
        let probe = object.follow("data").filter(|p| p.ty() == "LightProbe" && p.int("type") == 2)?;
        let grid = object.follow("lightprobe_cache")?.follow("grid_static_cache")?;
        if grid.int("data_layout") != 0 { return None; }
        let entity = snapshot.entity(sidecar.object_key(object.old()))?;
        if entity.visibility & 1 == 0 { return None; }
        let size_field = grid.field("size")?;
        let size = [0,1,2].map(|i| size_field.at(i).map_or(0,|v| usize::try_from(v.int("")).unwrap_or(0)));
        let count = size.into_iter().try_fold(1usize,usize::checked_mul)?;
        if count == 0 { return None; }
        let [a,b,c,d] = ["irradiance.L0","irradiance.L1_a","irradiance.L1_b","irradiance.L1_c"].map(|key| {
            grid.data(key)?.as_chunks::<12>().0.get(..count)
        });
        let t = entity.transform;
        let matrix = Mat4::from_cols(Vec4::new(t[0],t[4],t[8],0.),Vec4::new(t[1],t[5],t[9],0.),
            Vec4::new(t[2],t[6],t[10],0.),Vec4::new(t[3],t[7],t[11],1.));
        let extent = matrix.determinant().abs();
        if extent <= 1e-30 { return None; }
        let valid = grid.data("connectivity.validity").and_then(|bytes| bytes.get(..count)).unwrap_or(&[]);
        Some(Irradiance { rows:[a?,b?,c?,d?],valid,size,inverse:matrix.inverse(),extent,
            intensity:probe.float("intensity"),threshold:(probe.float("grid_validity_threshold").clamp(0.,1.)*255.) as u8,big_endian })
    }).collect();
    grids.sort_by(|a,b| a.extent.total_cmp(&b.extent));
    grids
}

impl Irradiance<'_> {
    pub(super) fn sample(&self, world: Vec3, normal: Vec3) -> Option<Vec3> {
        let local = self.inverse.transform_point3(world);
        if local.abs().max_element() > 1. { return None; }
        let size = Vec3::from_array(self.size.map(|n| n as f32));
        let grid = ((local+Vec3::ONE)*0.5*(size+Vec3::ONE)-Vec3::ONE).clamp(Vec3::ZERO,size-Vec3::ONE);
        let lo = grid.floor().to_array().map(|v| v as usize);
        let hi = std::array::from_fn::<_,3,_>(|i| (lo[i]+1).min(self.size[i]-1));
        let frac = grid.fract().to_array();
        let lambert = [0.2820948,-0.325735*normal.y,0.325735*normal.z,-0.325735*normal.x];
        let mut sum = Vec3::ZERO;
        let mut weight = 0.;
        for corner in 0..8 {
            let mut w = 1.;
            let [x,y,z] = [0,1,2].map(|i| {
                if corner&(1<<i) != 0 { w *= frac[i]; hi[i] } else { w *= 1.-frac[i]; lo[i] }
            });
            let index = x+self.size[0]*(y+self.size[1]*z);
            if w == 0. || self.valid.get(index).is_some_and(|&v| v < self.threshold) { continue; }
            let value = self.rows.iter().zip(lambert).fold(Vec3::ZERO,|sum,(row,band)| {
                let bytes = row[index].as_chunks::<4>().0;
                let rgb = [0,1,2].map(|c| if self.big_endian { f32::from_be_bytes(bytes[c]) } else { f32::from_le_bytes(bytes[c]) });
                sum+Vec3::from_array(rgb)*band
            });
            sum += value*w;
            weight += w;
        }
        (weight > 0.).then(|| (sum*(self.intensity/weight)).max(Vec3::ZERO))
    }
}

#[derive(Clone,Copy)]
enum ReflectionKind {
    Sphere { influence_box: bool, parallax_box: bool, radius: f32, falloff: f32 },
    Plane { normal: Vec3 },
}

pub(super) struct Reflection {
    kind: ReflectionKind,
    inverse: Mat4,
    center: Vec3,
    size: f32,
    near: f32,
    far: f32,
    visibility: Option<(rustc_hash::FxHashSet<u32>,bool)>,
}

pub(super) struct CaptureRay {
    pub origin: Vec3,
    pub direction: Vec3,
    pub near: f32,
    pub far: f32,
    pub influence: f32,
    pub clip: Option<Vec4>,
}

pub(super) fn reflections(snapshot: &Snapshot, sidecar: &crate::blend_bridge::BlendSidecar) -> Vec<Reflection> {
    let mut reflectors: Vec<_> = sidecar.blend().ids("OB").filter_map(|object| {
        let probe = object.follow("data").filter(|probe| probe.ty() == "LightProbe")?;
        let which = probe.int("type");
        if !matches!(which,0|1) { return None; }
        let entity = snapshot.entity(sidecar.object_key(object.old()))?;
        if entity.visibility&1 == 0 { return None; }
        let distance = probe.float("distinf");
        if distance <= 0. { return None; }
        let t = entity.transform;
        let (mut x,mut y,mut z) = (Vec3::new(t[0],t[4],t[8]),Vec3::new(t[1],t[5],t[9]),Vec3::new(t[2],t[6],t[10]));
        let center = Vec3::new(t[3],t[7],t[11]);
        let kind = if which == 0 {
            x *= distance;
            y *= distance;
            z *= distance;
            let influence_box = probe.int("attenuation_type") == 1;
            let custom = probe.int("flag")&1 != 0;
            let radius = if custom { probe.float("distpar").max(distance)/distance } else { 1. };
            ReflectionKind::Sphere { influence_box,parallax_box:if custom { probe.int("parallax_type") == 1 } else { influence_box },
                radius,falloff:probe.float("falloff").max(1e-8) }
        } else {
            let normal = x.cross(y).normalize_or_zero();
            z = z.normalize_or_zero()*distance;
            ReflectionKind::Plane { normal }
        };
        let matrix = Mat4::from_cols(x.extend(0.),y.extend(0.),z.extend(0.),center.extend(1.));
        let size = matrix.determinant().abs();
        if size <= 1e-30 { return None; }
        let visibility = probe.follow("visibility_grp").map(|root| {
            let mut pending = vec![root];
            let mut seen = rustc_hash::FxHashSet::default();
            let mut objects = rustc_hash::FxHashSet::default();
            while let Some(collection) = pending.pop() {
                if !seen.insert(collection.old()) { continue; }
                pending.extend(collection.list("children").filter_map(|entry| entry.follow("collection")));
                objects.extend(collection.list("gobject").filter_map(|entry| entry.follow("ob"))
                    .map(|object| sidecar.object_key(object.old())));
            }
            let groups = crate::scene::entities(snapshot).enumerate()
                .filter_map(|(i,entity)| objects.contains(&entity.id).then_some(i as u32+1)).collect();
            (groups,probe.int("flag") & (1<<5) != 0)
        });
        Some(Reflection { kind,inverse:matrix.inverse(),center,size,near:probe.float("clipsta"),far:probe.float("clipend"),visibility })
    }).collect();
    reflectors.sort_by(|a,b| {
        let plane = |probe: &Reflection| matches!(probe.kind,ReflectionKind::Plane { .. });
        plane(b).cmp(&plane(a)).then_with(|| a.size.total_cmp(&b.size))
    });
    reflectors
}

impl Reflection {
    pub(super) fn is_planar(&self) -> bool { matches!(self.kind,ReflectionKind::Plane { .. }) }

    pub(super) fn contains(&self, group: u32) -> bool {
        self.visibility.as_ref().is_none_or(|(groups,invert)| groups.contains(&group) != *invert)
    }

    pub(super) fn ray(&self, position: Vec3, normal: Vec3, direction: Vec3) -> Option<CaptureRay> {
        let p = self.inverse.transform_point3(position);
        let d = self.inverse.transform_vector3(direction);
        match self.kind {
            ReflectionKind::Plane { normal: plane } => {
                if p.abs().max_element() > 1. || normal.dot(plane) <= 0. || direction.dot(plane) <= 0. { return None; }
                let epsilon = 1e-5 * position.abs().max_element().max(1.);
                Some(CaptureRay { origin:position,direction,near:epsilon,far:self.far,influence:1.-p.z.abs(),
                    clip:Some(plane.extend(-plane.dot(self.center)-self.near)) })
            }
            ReflectionKind::Sphere { influence_box,parallax_box,radius,falloff } => {
                let distance = if influence_box { p.abs().max_element() } else { p.length() };
                let influence = ((1.-distance)/falloff).clamp(0.,1.);
                if influence == 0. { return None; }
                let t = if parallax_box {
                    let axis = |p: f32,d: f32| if d == 0. { f32::INFINITY } else { (radius.copysign(d)-p)/d };
                    axis(p.x,d.x).min(axis(p.y,d.y)).min(axis(p.z,d.z))
                } else {
                    let b = p.dot(d);
                    let a = d.length_squared();
                    (-b + (b*b+a*(radius*radius-p.length_squared())).max(0.).sqrt())/a
                };
                let direction = (position+direction*t-self.center).normalize_or_zero();
                (direction != Vec3::ZERO).then(|| {
                    // Capture uses six 90-degree perspective faces. The clip
                    // planes measure depth along each face's major axis.
                    let axial = direction.abs().max_element();
                    CaptureRay { origin:self.center,direction,near:self.near/axial,far:self.far/axial,influence,clip:None }
                })
            }
        }
    }
}

pub(crate) struct CaptureGeometry(pub(super) crate::dom::geom::TriBvh,pub(super) u64);

impl CaptureGeometry {
    pub(crate) fn new(mesh: &super::Mesh) -> Self {
        let positions: Vec<_> = mesh.positions.iter().map(|p| p.to_array().map(f64::from)).collect();
        let triangles: Vec<_> = mesh.faces.iter().map(|face| std::array::from_fn(|i| face.corners[i].vertex as u32)).collect();
        use std::sync::atomic::{AtomicU64,Ordering};
        static GENERATION: AtomicU64 = AtomicU64::new(1);
        Self(crate::dom::geom::TriBvh::build(&positions,&triangles),GENERATION.fetch_add(1,Ordering::Relaxed))
    }

    pub(super) fn first_hit(&self, ray: &CaptureRay, visible: impl Fn(u32) -> bool) -> Option<crate::dom::geom::RayHit> {
        let mut start = ray.near;
        if let Some(clip) = ray.clip {
            let distance = clip.dot(ray.origin.extend(1.));
            let alignment = clip.truncate().dot(ray.direction);
            if distance < 0. {
                if alignment <= 0. { return None; }
                start = start.max(-distance/alignment);
            }
        }
        if start >= ray.far { return None; }
        let origin = ray.origin+ray.direction*start;
        self.0.raycast_where(origin.to_array().map(f64::from),ray.direction.to_array().map(f64::from),f64::from(ray.far-start),visible)
    }
}

impl<'a> ProbeEvaluator<'a> {
    pub fn new(snapshot: &'a Snapshot) -> Result<Self> {
        Ok(Self { snapshot,sky:world(snapshot)?.0,shaders:FxHashMap::default(),
            bounds:FxHashMap::default(),scratch:program::Scratch::default() })
    }

    pub fn world_radiance(&self, direction: [f32;3]) -> [f32;3] {
        self.sky.radiance(Vec3::from_array(direction)).to_array()
    }

    pub fn evaluate(&mut self, material: Id, geometry: Id, world_from_local: [f32;16],
        points: &[ProbeSample], output: &mut [ProbeMaterial],
    ) -> Result<()> {
        ensure!(points.len() == output.len(),"probe material output size differs from the sample count");
        use std::collections::hash_map::Entry;
        let shader = match self.shaders.entry(material) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(if let Some(graph) = self.snapshot.material(material) {
                match material::surface(&graph) {
                    Ok(surface) => Shader::Constant(surface),
                    Err(_) => Shader::Program(program::Program::compile(&graph,self.snapshot)?),
                }
            } else { Shader::Constant(Material::default_surface()) }),
        };
        let program = match shader {
            Shader::Constant(material) => { output.fill((*material).into()); return Ok(()); }
            Shader::Program(program) => program,
        };
        let (origin,size) = *match self.bounds.entry(geometry) {
            Entry::Occupied(entry) => entry.into_mut(),
            Entry::Vacant(entry) => entry.insert(super::generated_bounds(self.snapshot,geometry).context("missing probe surface geometry")?),
        };
        let world = Mat4::from_cols_array(&world_from_local);
        ensure!(world.determinant().abs() > 1e-30,"singular probe surface transform");
        let coords = program::Coordinates::new(world.inverse(),origin,size);
        const TILE: usize = 8;
        let mut hits = [Surface::shader_input([0.;3],[0.;3]);TILE];
        let mut uv = [Vec4::ZERO;TILE];
        let mut result = [Material::EMPTY;TILE];
        for (points,output) in points.chunks(TILE).zip(output.chunks_mut(TILE)) {
            for (i,point) in points.iter().enumerate() {
                hits[i] = Surface::shader_input(point.position,point.normal);
                uv[i] = Vec4::new(point.uv[0],point.uv[1],0.,0.);
            }
            let count = points.len();
            let frame = program::Frame { world:Mat4::IDENTITY, orthographic:false, material_index:0., vertex:true,
            attributes:None,point_attributes:None,point_clouds:None,lighting:None };
            program.run(&mut self.scratch,&hits[..count],&uv[..count],&[],&mut result[..count],frame,coords);
            for (dst,&src) in output.iter_mut().zip(&result[..count]) { *dst = src.into(); }
        }
        Ok(())
    }
}
