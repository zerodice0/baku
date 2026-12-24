//! Object-local and depsgraph scene surface queries.
use super::geom::bvh::TriBvh;
use super::{Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{mesh::Mesh, scene::InstanceMode};
use glam::{DMat4, DVec3};
use std::collections::{HashMap, HashSet};

type LocalHit = (bool, [f32; 3], [f32; 3], i32);
const MISS: LocalHit = (false, [0.; 3], [0.; 3], -1);

struct Surface {
    bvh: TriBvh,
    faces: Vec<i32>,
}

impl Surface {
    fn of(mesh: Mesh) -> Result<Self> {
        let positions: Vec<_> = mesh.positions.iter().map(|v| v.map(f64::from)).collect();
        let mut triangles = Vec::new();
        let mut faces = Vec::new();
        let mut corners = Vec::new();
        for (face, bounds) in mesh.face_offsets.windows(2).enumerate() {
            let Some(verts) = mesh
                .corner_verts
                .get(bounds[0] as usize..bounds[1] as usize)
            else {
                continue;
            };
            if verts.len() < 3 || verts.iter().any(|&v| v as usize >= positions.len()) {
                continue;
            }
            crate::triangulate::triangles(
                verts.len(),
                |i| mesh.positions[verts[i] as usize],
                &mut corners,
            )?;
            for tri in &corners {
                triangles.push(tri.map(|i| verts[i] as u32));
                faces.push(face as i32);
            }
        }
        Ok(Self {
            bvh: TriBvh::build(&positions, &triangles),
            faces,
        })
    }
}

pub struct SceneSurfaceHit {
    pub object: Handle,
    pub position: [f32; 3],
    pub normal: [f32; 3],
    pub polygon: i32,
    pub matrix: [f32; 16],
}

fn point(p: [f32; 3]) -> DVec3 {
    DVec3::from_array(p.map(f64::from))
}
fn narrow(p: [f64; 3]) -> [f32; 3] {
    p.map(|x| x as f32)
}

impl NativeEngine {
    fn ray_surface(&self, object: Handle) -> Result<Option<Surface>> {
        let v = self.value(object)?;
        let mesh = if v.ty() == "Object"
            && v.int("type") == 1
            && v.ptr("modifiers.first") == 0
            && v.follow("data").is_some_and(|data| data.ptr("key") == 0)
        {
            // Evaluating the scene cannot change this object's local topology or vertices.
            Some(self.mesh_read(object)?)
        } else {
            self.object_polygon_mesh(object, true, &mut Vec::new())?
        };
        mesh.map(Surface::of).transpose()
    }

    fn object_surface(&self, object: Handle) -> Result<Surface> {
        self.ray_surface(object)?.ok_or_else(|| {
            ShimError::value(format!(
                "Object '{}' has no evaluated mesh data",
                self.value(object).map_or("", |v| v.id_name())
            ))
        })
    }

    pub fn object_ray_cast(
        &self,
        object: Handle,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<LocalHit> {
        let surface = self.object_surface(object)?;
        let Some(dir) = point(direction).try_normalize() else {
            return Ok(MISS);
        };
        let Some(hit) =
            surface
                .bvh
                .raycast(origin.map(f64::from), dir.to_array(), f64::from(distance))
        else {
            return Ok(MISS);
        };
        Ok((
            true,
            narrow(hit.point),
            narrow(hit.normal),
            surface.faces[hit.triangle as usize],
        ))
    }

    pub fn object_closest_point(
        &self,
        object: Handle,
        origin: [f32; 3],
        distance: f32,
    ) -> Result<LocalHit> {
        let surface = self.object_surface(object)?;
        let Some(hit) = surface
            .bvh
            .closest_point(origin.map(f64::from))
            .filter(|hit| hit.distance <= f64::from(distance))
        else {
            return Ok(MISS);
        };
        let [a, b, c] = surface
            .bvh
            .triangle(hit.triangle)
            .expect("hit belongs to its BVH")
            .map(DVec3::from_array);
        let normal = (b - a).cross(c - a).normalize_or_zero().to_array();
        Ok((
            true,
            narrow(hit.point),
            narrow(normal),
            surface.faces[hit.triangle as usize],
        ))
    }

    /// Ray cast against the session's active view layer.
    pub fn scene_ray_cast(
        &self,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<Option<SceneSurfaceHit>> {
        self.scene_ray_cast_layer(self.view_layer()?, origin, direction, distance)
    }
    pub fn scene_ray_cast_layer(
        &self,
        view_layer: Handle,
        origin: [f32; 3],
        direction: [f32; 3],
        distance: f32,
    ) -> Result<Option<SceneSurfaceHit>> {
        let Some(dir) = point(direction).try_normalize() else {
            return Ok(None);
        };
        let origin = point(origin);
        let objects = self.apidata_context_objects(view_layer, "depsgraph")?;
        let mut roots = HashSet::new();
        let mut has_instances = false;
        let mut surfaces = HashMap::<Handle, Option<Surface>>::new();
        let mut closest = None;
        let mut limit = f64::from(distance);
        let mut test = |object: Handle, rows: [f32; 16]| -> Result<()> {
            let matrix = DMat4::from_cols_array(&rows.map(f64::from));
            if matrix.determinant() == 0. {
                return Ok(());
            }
            let inverse = matrix.inverse();
            let local_origin = inverse.transform_point3(origin);
            // Retaining the direction's length keeps the ray's t in world-space units.
            let local_dir = inverse.transform_vector3(dir);
            if !local_dir.is_finite() || !local_origin.is_finite() {
                return Ok(());
            }
            let surface = match surfaces.entry(object) {
                std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(self.ray_surface(object)?)
                }
            };
            let Some(surface) = surface else {
                return Ok(());
            };
            let Some(hit) =
                surface
                    .bvh
                    .raycast(local_origin.to_array(), local_dir.to_array(), limit)
            else {
                return Ok(());
            };
            if hit.t < limit {
                limit = hit.t;
                let normal = inverse
                    .transpose()
                    .transform_vector3(DVec3::from_array(hit.normal))
                    .normalize_or_zero();
                closest = Some(SceneSurfaceHit {
                    object,
                    position: narrow((origin + hit.t * dir).to_array()),
                    normal: narrow(normal.to_array()),
                    polygon: surface.faces[hit.triangle as usize],
                    matrix: rows,
                });
            }
            Ok(())
        };
        for object in objects {
            let v = self.value(object)?;
            let flags = if v.field("visibility_flag").is_some() {
                v.int("visibility_flag")
            } else {
                v.int("restrictflag")
            };
            if flags & (1 | (1 << 14) | (1 << 15)) != 0 {
                continue;
            }
            roots.insert(object.old());
            has_instances |= v.int("transflag") & (1 << 8) != 0;
            if !matches!(v.int("type"), 1..=5) {
                continue;
            }
            let value = self.get_json(object, "matrix_world")?;
            let rows = value.as_array().expect("Object.matrix_world is an array");
            test(
                object,
                std::array::from_fn(|i| rows[i].as_f64().unwrap_or_default() as f32),
            )?;
        }
        if has_instances {
            let file = self.document();
            let all: Vec<_> = file.objects().collect();
            for instance in file.collection_instances_with(
                &all,
                &roots,
                InstanceMode::Viewport,
                Default::default(),
            )? {
                if instance.visibility.hide_viewport
                    || instance.visibility.hide_surface_pick
                    || instance.visibility.hide_raycast
                {
                    continue;
                }
                let object = self.handle(Key::id(instance.object_old()))?;
                if self.kind(object)? == Kind::Object {
                    test(
                        object,
                        *instance
                            .matrix
                            .as_flattened()
                            .first_chunk::<16>()
                            .expect("4x4 matrix"),
                    )?;
                }
            }
        }
        Ok(closest)
    }
}
