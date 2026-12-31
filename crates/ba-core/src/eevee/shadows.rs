use super::{CaptureGeometry,Light,LightLinks,LinkSet,Material,Surface,incident,pointcloud,radical_inverse,rgb};
use crate::{bmesh::Mesh, dom::{geom::TriBvh, render::entity_slot_ids}, scene};
use anyhow::{Result, ensure};
use ba_scene_graph::Snapshot;
use glam::{Mat4, Vec3};
use rayon::prelude::*;

/// Ray start offset for a surface at view position `p`. Rasterized positions
/// carry more error than f32 rounding, so a tighter offset self-shadows.
pub(super) fn bias(p: Vec3) -> f32 { (1. + p.abs().max_element()) / 16384. }

/// EEVEE shadow rays use the shadow visibility bit independently of the camera.
#[derive(Default)]
struct Casters {
    disabled_groups: Vec<u32>,
    extra: Option<(TriBvh, Vec<u32>)>,
}

impl Casters {
    fn read(snapshot: &Snapshot) -> Result<Self> {
        const CAMERA: u32 = 1;
        const SHADOW: u32 = 1 << 5;
        let mut result = Self::default();
        let (mut positions, mut triangles, mut groups) = (Vec::new(), Vec::new(), Vec::new());
        let mut opaque = rustc_hash::FxHashMap::default();
        for (index, entity) in scene::entities(snapshot).enumerate() {
            if entity.geometry == [0; 16] { continue; }
            let group = index as u32 + 1;
            if entity.visibility & CAMERA != 0 {
                if entity.visibility & SHADOW == 0 { result.disabled_groups.push(group); }
                continue;
            }
            if entity.visibility & SHADOW == 0 { continue; }
            let Some(mesh) = snapshot.mesh_view(entity.geometry) else { continue; };
            let slots = entity_slot_ids(snapshot, &entity, mesh.slots);
            let casts = |id| snapshot.material(id).and_then(|graph| super::material::surface(&graph).ok())
                .is_none_or(|material| material.diffuse[3] >= 1.);
            let slots: Vec<_> = slots.into_iter().map(|id| *opaque.entry(id).or_insert_with(|| casts(id))).collect();
            let start = u32::try_from(positions.len())?;
            ensure!(mesh.positions.len() <= (u32::MAX - start) as usize, "shadow vertex index overflow");
            let before = triangles.len();
            for i in 0..mesh.indices.len() {
                let slot = mesh.tri_material.get(i).map_or(0, |&slot| u32::from_le_bytes(slot) as usize);
                if slots.get(slot).copied().unwrap_or(true) && let Some(triangle) = mesh.triangle(i)
                {
                    triangles.push(triangle.map(|v| v + start));
                    groups.push(group);
                }
            }
            if triangles.len() == before { continue; }
            let t = &entity.transform;
            for i in 0..mesh.positions.len() {
                let Some([x,y,z]) = mesh.position(i) else { unreachable!("validated mesh position"); };
                positions.push([
                    t[0]*x + t[1]*y + t[2]*z + t[3],
                    t[4]*x + t[5]*y + t[6]*z + t[7],
                    t[8]*x + t[9]*y + t[10]*z + t[11],
                ].map(f64::from));
            }
        }
        if !triangles.is_empty() { result.extra = Some((TriBvh::build(&positions,&triangles),groups)); }
        Ok(result)
    }
}

pub(super) struct Shadows<'a> {
    geometry: &'a CaptureGeometry,
    mesh: &'a Mesh,
    materials: &'a [Material],
    groups: &'a [u32],
    links: &'a [LightLinks],
    world: Mat4,
    words: usize,
    casters: Casters,
    points: Option<(&'a pointcloud::Clouds<'a>, &'a pointcloud::ShadowCoverage<'a>)>,
}

impl<'a> Shadows<'a> {
    pub fn new(mesh: &'a Mesh, cache: &'a std::sync::OnceLock<CaptureGeometry>, world: Mat4,
        materials: &'a [Material], lights: &[Light], groups: &'a [u32], links: &'a [LightLinks],
        snapshot: Option<&Snapshot>, points: Option<(&'a pointcloud::Clouds<'a>, &'a pointcloud::ShadowCoverage<'a>)>,
    ) -> Result<Option<Self>> {
        if (mesh.faces.is_empty() && points.is_none()) || (links.is_empty() && !lights.iter().any(|light| light.auxiliary[0] != 0.)) {
            return Ok(None);
        }
        let geometry = cache.get_or_init(|| CaptureGeometry::new(mesh));
        let casters = snapshot.map(Casters::read).transpose()?.unwrap_or_default();
        Ok(Some(Self { geometry,mesh,materials,groups,links,world,words:lights.len().div_ceil(32),casters,points }))
    }

    pub fn words(&self) -> usize { self.words }

    pub(super) fn gpu_source(&self) -> Option<(&CaptureGeometry,Mat4)> {
        (self.points.is_none() && self.links.is_empty() && self.casters.extra.is_none() && self.casters.disabled_groups.is_empty()
            && self.materials.iter().all(|m| m.diffuse[3]>=1.))
            .then_some((self.geometry,self.world))
    }

    pub(super) fn capture_blocked(&self,index: usize,light: &Light,p: Vec3,ray: Vec3) -> bool {
        let distance = if light.position[3]==2. { f32::INFINITY } else { (rgb(light.position)-p).length() };
        self.volume_blocked(index,light,p,ray,distance)
    }

    pub(super) fn volume_blocked(&self,index: usize,light: &Light,p: Vec3,ray: Vec3,distance: f32) -> bool {
        if light.auxiliary[0] == 0. || ray == Vec3::ZERO { return false; }
        self.ray_blocked(index,p,ray,distance)
    }

    pub(super) fn ray_blocked(&self,index: usize,p: Vec3,ray: Vec3,distance: f32) -> bool {
        let epsilon = bias(p);
        let p = self.world.transform_point3(p+ray*epsilon).as_dvec3().to_array();
        let ray = self.world.transform_vector3(ray).as_dvec3().to_array();
        let link = self.links.get(index).and_then(|link| link.blockers.as_deref());
        self.blocked(p,ray,(f64::from(distance)-f64::from(epsilon)).max(0.),link)
    }

    fn blocked(&self, origin: [f64;3], ray: [f64;3], limit: f64, link: Option<&LinkSet>) -> bool {
        let linked = |group| link.is_none_or(|set| set.includes(group));
        self.geometry.0.any_hit_where(origin,ray,limit,|tri| {
            let slot = self.mesh.faces[tri as usize].material as usize;
            let group = self.groups.get(slot).copied().unwrap_or(0);
            self.materials[slot].diffuse[3] >= 1. && linked(group)
                && self.casters.disabled_groups.binary_search(&group).is_err()
        }) || self.casters.extra.as_ref().is_some_and(|(geometry, groups)|
            geometry.any_hit_where(origin,ray,limit,|tri| linked(groups[tri as usize])))
            || self.points.is_some_and(|(points,coverage)| {
                let origin = glam::DVec3::from_array(origin).as_vec3();
                let ray = glam::DVec3::from_array(ray).as_vec3();
                let limit = limit as f32;
                let light = limit.is_finite().then(|| origin+ray*limit);
                points.ray(origin,ray,0.,limit,light,ray.any_orthonormal_pair().0,pointcloud::RayPass::Shadow,
                    |_,group| linked(group),coverage).is_some()
            })
    }

    #[allow(clippy::too_many_arguments)]
    pub fn transmission_blocked(&self, slot: usize, p: Vec3, n: Vec3, light: &Light, index: usize,
        thickness: f32, step: u32,
    ) -> bool {
        let link = self.links.get(index);
        if link.and_then(|link| link.receivers.as_ref()).is_some_and(|receivers| !receivers.includes(self.groups[slot])) {
            return true;
        }
        if light.auxiliary[0] == 0. { return false; }
        let sun = light.position[3] == 2.;
        let (axis,_) = incident(light,p);
        let behind = n.dot(axis) < 0.;
        let epsilon = bias(p);
        let distance = if sun { thickness } else { thickness.min((rgb(light.position)-p).length()-0.01).max(0.) };
        let origin = if behind {
            p + distance*axis + (n - 2.*n.dot(axis)*axis)*epsilon
        } else { p + n*epsilon };
        let emitter_normal = if light.position[3] == 4. { rgb(light.direction) } else { axis };
        let (u,v) = emitter_normal.any_orthonormal_pair();
        let angle = radical_inverse(step,11)*std::f32::consts::TAU;
        let (sin,cos) = angle.sin_cos();
        let offset = (u*cos+v*sin)*(radical_inverse(step,13).sqrt()*light.auxiliary[1]);
        let ray = if sun { axis+offset } else { rgb(light.position)+offset-origin };
        let length = ray.length();
        if length <= epsilon { return false; }
        let ray = self.world.transform_vector3(ray/length).as_dvec3().to_array();
        let origin = self.world.transform_point3(origin).as_dvec3().to_array();
        let blockers = link.and_then(|link| link.blockers.as_deref());
        self.blocked(origin,ray,if sun { f64::INFINITY } else { f64::from(length-epsilon) },blockers)
    }

    pub fn sample(&self, surfaces: &[Surface], lights: &[Light], step: u32, orthographic: bool, out: &mut Vec<u32>) -> Result<()> {
        let len = surfaces.len().checked_mul(self.words).ok_or_else(|| anyhow::anyhow!("shadow mask dimensions overflow"))?;
        out.try_reserve(len.saturating_sub(out.len()))?;
        out.resize(len, 0);
        let angle = radical_inverse(step, 11) * std::f32::consts::TAU;
        let (sin, cos) = angle.sin_cos();
        let radius = radical_inverse(step, 13).sqrt();
        let fill = |(surface, bits): (&Surface, &mut [u32])| {
            bits.fill(0);
            let mut n = Vec3::from_array(surface.normal);
            if n == Vec3::ZERO { return; }
            let p = Vec3::from_array(surface.view);
            if n.dot(if orthographic { Vec3::Z } else { -p }) < 0. { n = -n; }
            let epsilon = bias(p);
            let origin = self.world.transform_point3(p+n*epsilon).as_dvec3().to_array();
            for (i, light) in lights.iter().enumerate() {
                let link = self.links.get(i);
                if let Some(receivers) = link.and_then(|link| link.receivers.as_ref())
                    && !receivers.includes(self.groups[surface.material as usize])
                {
                    bits[i/32] |= 1<<(i%32);
                    continue;
                }
                if light.auxiliary[0] == 0. { continue; }
                let (axis, attenuation) = incident(light, p);
                if attenuation == 0. || n.dot(axis) <= 0. { continue; }
                let sun = light.position[3] == 2.;
                let emitter_normal = if light.position[3] == 4. { rgb(light.direction) } else { axis };
                let (x, y) = emitter_normal.any_orthonormal_pair();
                let offset = (x * cos + y * sin) * (radius * light.auxiliary[1]);
                let ray = if sun { axis + offset } else { rgb(light.position) - p + offset };
                let length = ray.length();
                if length <= epsilon { continue; }
                let ray = ray / length;
                if n.dot(ray) <= 0. || self.blocked(origin,self.world.transform_vector3(ray).as_dvec3().to_array(),
                    if sun { f64::INFINITY } else { f64::from(length-epsilon) },
                    link.and_then(|link| link.blockers.as_deref()))
                {
                    bits[i / 32] |= 1 << (i % 32);
                }
            }
        };
        if surfaces.len() >= 128 * 1024 { surfaces.par_iter().zip(out.par_chunks_mut(self.words)).for_each(fill); }
        else { surfaces.iter().zip(out.chunks_mut(self.words)).for_each(fill); }
        Ok(())
    }
}
