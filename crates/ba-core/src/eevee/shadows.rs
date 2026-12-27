use super::{CaptureGeometry,Light,LightLinks,Material,Surface,incident,radical_inverse,rgb};
use crate::bmesh::Mesh;
use anyhow::Result;
use glam::{Mat4, Vec3};
use rayon::prelude::*;

/// Ray start offset for a surface at view position `p`. Rasterized positions
/// carry more error than f32 rounding, so a tighter offset self-shadows.
pub(super) fn bias(p: Vec3) -> f32 { (1. + p.abs().max_element()) / 16384. }

pub(super) struct Shadows<'a> {
    geometry: &'a CaptureGeometry,
    mesh: &'a Mesh,
    materials: &'a [Material],
    groups: &'a [u32],
    links: &'a [LightLinks],
    world: Mat4,
    words: usize,
}

impl<'a> Shadows<'a> {
    pub fn new(mesh: &'a Mesh, cache: &'a std::sync::OnceLock<CaptureGeometry>, world: Mat4,
        materials: &'a [Material], lights: &[Light], groups: &'a [u32], links: &'a [LightLinks],
    ) -> Option<Self> {
        if mesh.faces.is_empty() || (links.is_empty() && !lights.iter().any(|light| light.auxiliary[0] != 0.)) { return None; }
        let geometry = cache.get_or_init(|| CaptureGeometry::new(mesh));
        Some(Self { geometry,mesh,materials,groups,links,world,words:lights.len().div_ceil(32) })
    }

    pub fn words(&self) -> usize { self.words }

    pub(super) fn gpu_source(&self) -> Option<(&CaptureGeometry,Mat4)> {
        (self.links.is_empty() && self.materials.iter().all(|m| m.diffuse[3]>=1.))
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
        let link = self.links.get(index).and_then(|link| link.blockers.as_ref());
        self.geometry.0.any_hit_where(p,ray,(f64::from(distance)-f64::from(epsilon)).max(0.),|tri| {
            let slot = self.mesh.faces[tri as usize].material as usize;
            self.materials[slot].diffuse[3] >= 1. && link.is_none_or(|link| link.includes(self.groups[slot]))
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
        let blockers = link.and_then(|link| link.blockers.as_ref());
        self.geometry.0.any_hit_where(origin,ray,if sun { f64::INFINITY } else { f64::from(length-epsilon) },
            |tri| {
                let slot = self.mesh.faces[tri as usize].material as usize;
                self.materials[slot].diffuse[3] >= 1. && blockers.is_none_or(|link| link.includes(self.groups[slot]))
            })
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
                let hidden = |tri: u32| {
                    let slot = self.mesh.faces[tri as usize].material as usize;
                    self.materials[slot].diffuse[3] >= 1.
                        && link.and_then(|link| link.blockers.as_ref()).is_none_or(|blockers| blockers.includes(self.groups[slot]))
                };
                if n.dot(ray) <= 0. || self.geometry.0.any_hit_where(origin,self.world.transform_vector3(ray).as_dvec3().to_array(),
                    if sun { f64::INFINITY } else { f64::from(length-epsilon) },hidden)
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
