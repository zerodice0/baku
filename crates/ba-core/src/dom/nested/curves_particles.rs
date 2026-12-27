use super::{Handle, Key, NativeEngine, Result, ShimError, particle_cache};
use crate::dom::geom::TriBvh;
use ba_blend::hair::particle_cloth_rest::{HairKey, Strand};
use glam::{Mat4, Vec3};

pub(in crate::dom) fn triangle_weights([a, b, c]: [Vec3; 3], p: Vec3, n: Vec3) -> [f32; 4] {
    let total = (b-a).cross(c-a).dot(n);
    let u = (b-p).cross(c-p).dot(n) / total;
    let v = (c-p).cross(a-p).dot(n) / total;
    [u, v, 1.-u-v, 0.]
}

pub(in crate::dom) fn quad_weights(v: [Vec3;4], p: Vec3) -> [f32;4] {
    let directions = v.map(|x| x-p);
    let lengths = directions.map(Vec3::length);
    let epsilon = 16. * f32::EPSILON * directions.iter().map(|d| d.abs().max_element()).fold(0., f32::max);
    let mut tangents = [0.;4];
    for i in 0..4 {
        if lengths[i] <= epsilon {
            let mut weights = [0.;4]; weights[i] = 1.; return weights;
        }
        let j = (i+1)%4;
        let edge = v[j]-v[i];
        let t = ((p-v[i]).dot(edge) / edge.length_squared()).clamp(0.,1.);
        if (v[i]+edge*t).distance_squared(p) < epsilon*epsilon {
            let mut weights = [0.;4]; weights[i] = 1.-t; weights[j] = t; return weights;
        }
        let area = directions[i].cross(directions[j]).length();
        if area != 0. {
            let tan = (lengths[i]*lengths[j] - directions[i].dot(directions[j]))/area;
            if tan.is_finite() { tangents[i] = tan; }
        }
    }
    let weights: [f32;4] = std::array::from_fn(|i| (tangents[(i+3)%4]+tangents[i])/lengths[i]);
    let total: f32 = weights.iter().sum();
    if total != 0. { weights.map(|v| v/total) } else { weights }
}

impl NativeEngine {
    /// Convert native Curves point sequences to face-attached legacy hair keys.
    pub fn curves_to_particle_system(&mut self, sources: &[Handle]) -> Result<()> {
        let mut patches = Vec::new();
        for &source in sources {
            let raw = self.value(source)?;
            if raw.int("type") != 27 { continue; }
            let Some(curves) = self.ptr(source, "data")? else { continue; };
            let Some(surface) = self.ptr(curves, "surface")? else { continue; };
            if self.value(surface)?.int("type") != 1 { continue; }
            self.writable(surface)?;
            let offsets = self.api_curves_offsets(curves)?;
            if offsets.windows(2).all(|p| p[1]-p[0] < 2) { continue; }
            let mesh = self.ptr(surface, "data")?.ok_or_else(|| ShimError::missing("particle emitter mesh"))?;
            let region = self.mesh_read(mesh)?;
            if region.face_count()==0 {
                return Err(ShimError::unsupported("hair conversion requires a surface with faces"));
            }
            if (0..region.face_count()).any(|i| region.face_verts(i).is_none_or(|f| !(3..=4).contains(&f.len()))) {
                return Err(ShimError::unsupported("hair conversion cannot determine Blender's legacy n-gon tessface ordering"));
            }
            if self.value(mesh)?.array("fdata_legacy.layers").any(|l| l.int("type") == 26) {
                return Err(ShimError::unsupported("hair conversion with legacy original-space face coordinates is not supported"));
            }
            let tris = crate::dom::api_mesh_triangles(&region)?;
            let triangles: Vec<_> = tris.iter().map(|(corners, _)| corners.map(|i| region.corner_verts[i] as u32)).collect();
            let vertices: Vec<_> = region.positions.iter().map(|p| p.map(f64::from)).collect();
            let surface_tree = TriBvh::build(&vertices, &triangles);
            let matrix = |h| crate::dom::properties::parse_flat_matrix(&self.get_json(h, "matrix_world")?);
            let surface_world = matrix(surface)?;
            if surface_world.determinant() == 0. { return Err(ShimError::value("singular hair surface transform")); }
            let to_surface: Mat4 = surface_world.inverse()*matrix(source)?;
            let coords = self.curves_attribute_get_floats(curves, "position", 3)?;
            if coords.len() != offsets.last().copied().unwrap_or(0)*3 {
                return Err(ShimError::value("invalid Curves position attribute"));
            }
            let mut strands = Vec::new();
            for p in offsets.windows(2).filter(|p| p[1]-p[0] >= 2) {
                let point = |i| to_surface.transform_point3(Vec3::from_slice(&coords[i*3..i*3+3]));
                let root = point(p[0]);
                let hit = surface_tree.closest_point(root.as_dvec3().to_array())
                    .ok_or_else(|| ShimError::value("the hair root could not be attached to a surface face"))?;
                let face = tris[hit.triangle as usize].1;
                let corners = region.face_verts(face).ok_or_else(|| ShimError::missing("hair surface face"))?;
                let n = corners.len();
                let mut v = [Vec3::ZERO;4];
                for (dest, &index) in v.iter_mut().zip(corners) { *dest = Vec3::from_array(region.positions[index as usize]); }
                // Legacy MFace reserves zero in the last two corner slots of a quad.
                if n==4 && (corners[2]==0 || corners[3]==0) { v.rotate_left(2); }
                let a = (v[1]-v[0]).try_normalize().ok_or_else(|| ShimError::value("degenerate hair surface edge"))?;
                let normal = (v[0]-v[1]).cross(v[1]-v[2]).try_normalize().ok_or_else(|| ShimError::value("degenerate hair surface face"))?;
                let fuv = if n==4 { quad_weights(v,root) } else { triangle_weights([v[0],v[1],v[2]],root,normal) };
                let tangent = a.cross(normal);
                let count = p[1]-p[0];
                let keys = (p[0]..p[1]).enumerate().map(|(j,i)| {
                    let local = point(i)-root;
                    let t = j as f32/(count-1) as f32;
                    HairKey { co:[tangent.dot(local), a.dot(local), normal.dot(local)], time:t*100., weight:1.-t }
                }).collect::<Vec<_>>();
                if !fuv.iter().chain(keys.iter().flat_map(|k| k.co.iter())).all(|v| v.is_finite()) {
                    return Err(ShimError::value("non-finite surface attachment"));
                }
                strands.push(Strand { particle: strands.len(), face, fuv, size: 0., keys });
            }
            let name = raw.id_name().to_owned();
            let matching = self.collection_items(surface,"particle_systems")?.into_iter()
                .find(|h|self.value(*h).is_ok_and(|v|v.string("name")==name));
            if let Some(system) = matching {
                let raw = self.value(system)?;
                let part = raw.follow("part").ok_or_else(|| ShimError::missing("particle settings"))?;
                if part.int("type") != 2 || part.int("from") != 1 || raw.int("flag") & 6 != 0
                    || raw.ptr("child") != 0 || raw.ptr("clmd") != 0
                {
                    return Err(ShimError::unsupported("replacing particle systems other than static face-attached hair is not supported"));
                }
                self.writable(system)?;
                if let Some(part) = self.ptr(system,"part")? { self.writable(part)?; }
            }
            patches.push((surface,name,matching,strands));
        }
        if patches.is_empty() { return Ok(()); }
        self.defer_evaluation(move |e| {
            for (surface, name, old, strands) in patches {
                let system = if let Some(old) = old { old } else {
                    let modifier = e.create_modifier(surface,"PARTICLE_SYSTEM",&name)?;
                    e.ptr(modifier,"psys")?.ok_or_else(|| ShimError::missing("authored particle system"))?
                };
                let part = e.ptr(system,"part")?.ok_or_else(|| ShimError::missing("particle settings"))?;
                e.edit(|edit| {
                    let ps = edit.value(system.key)?;
                    let old_rows = ps.ptr("particles");
                    if old_rows != 0 {
                        for row in ps.array("particles") {
                            let keys = row.ptr("hair");
                            if keys != 0 { edit.delete(Key::data(system.owner(),keys))?; }
                        }
                        edit.delete(Key::data(system.owner(),old_rows))?;
                    }
                    if old.is_none() {
                        edit.string(system.key,"name",&name)?;
                        edit.int(part.key,"draw_step",3)?;
                        edit.int(part.key,"ren_as",6)?;
                    }
                    edit.int(part.key,"type",2)?;
                    edit.int(part.key,"totpart",0)?;
                    if let Some(cache) = ps.follow("pointcache") {
                        particle_cache::remove_frames(edit, Key::data(system.owner(),cache.old()))?;
                    }
                    particle_cache::hair_bake::persist_keys(edit,system.key,&strands,false)?;
                    edit.int(system.key,"flag",ps.int("flag") | (1 << 9) | (1 << 11))
                })?;
            }
            Ok(())
        })
    }
}
