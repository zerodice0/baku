use super::super::geom::bvh::TriBvh;
use ba_scene_graph::{Entity, H, Id, Snapshot};
use glam::{Mat4, Vec3};
use rustc_hash::FxHashMap;

pub(super) fn world(entity: &Entity) -> Mat4 {
    let t = entity.transform;
    Mat4::from_cols_array(&[t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0., t[3], t[7], t[11], 1.])
}

struct Instance { mesh: (H, H), inverse: Mat4, selectable: bool }

#[derive(Default)]
pub(super) struct Surfaces {
    scene: Option<(H, H, u32)>,
    instances: Vec<Instance>,
    trees: FxHashMap<(H, H), TriBvh>,
}

impl Surfaces {
    pub fn cast(&mut self, scene: &Snapshot, hidden: u32, selectable: bool, origin: Vec3, dir: Vec3, distance: f32)
        -> Option<(Vec3, Vec3)>
    {
        let root = scene.root_record();
        let key = (root.pages, root.geometry, hidden);
        if self.scene != Some(key) {
            self.scene = Some(key);
            self.instances.clear();
            let mut active = FxHashMap::<(H,H), ()>::default();
            let mut meshes = FxHashMap::<Id, Option<(H,H)>>::default();
            if hidden & (1 << 1) == 0 {
                for entity in crate::scene::entities(scene).filter(|entity| entity.visibility & 1 != 0 && entity.geometry != [0;16]) {
                    let Some(mesh) = *meshes.entry(entity.geometry).or_insert_with(|| {
                        let mesh = scene.mesh_view(entity.geometry)?;
                        let key = (mesh.record.positions, mesh.record.indices);
                        self.trees.entry(key).or_insert_with(|| {
                            let triangles = (0..mesh.indices.len()).map(|i| mesh.triangle(i).unwrap()).collect::<Vec<_>>();
                            let points = (0..mesh.positions.len()).map(|i| mesh.position(i).unwrap().map(f64::from)).collect::<Vec<_>>();
                            TriBvh::build(&points, &triangles)
                        });
                        Some(key)
                    }) else { continue; };
                    let matrix = world(&entity);
                    if matrix.determinant().abs() < f32::MIN_POSITIVE { continue; }
                    active.insert(mesh, ());
                    self.instances.push(Instance { mesh, inverse: matrix.inverse(), selectable: entity.flags & 2 == 0 });
                }
            }
            self.trees.retain(|mesh, _| active.contains_key(mesh));
        }
        let mut t = f64::from(distance);
        let mut result = None;
        for instance in &self.instances {
            if selectable && !instance.selectable { continue; }
            let inverse = instance.inverse;
            let local_origin = inverse.transform_point3(origin).to_array().map(f64::from);
            let local_dir = inverse.transform_vector3(dir).to_array().map(f64::from);
            if let Some(hit) = self.trees[&instance.mesh].raycast(local_origin, local_dir, t) {
                t = hit.t;
                let normal = inverse.transpose().transform_vector3(Vec3::from_array(hit.normal.map(|n| n as f32))).normalize_or_zero();
                result = Some((origin + dir * t as f32, normal));
            }
        }
        result
    }
}
