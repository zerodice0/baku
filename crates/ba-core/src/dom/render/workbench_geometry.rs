use super::{Camera, Corner, Face, Mesh, Projection, Result, ShimError, affine_to_mat4};
use crate::blend_bridge::pointcloud_instances::{BAPCLD02_FLAG_SPLAT, DecodedInstanceCloud, DecodedPointCloud, decode_bainst01, decode_bapcld02};
use ba_scene_graph::{Entity, Id, Snapshot};
use glam::{Mat4, Vec2, Vec3, Vec4};
use rustc_hash::FxHashMap;

#[derive(Clone, Copy, PartialEq)]
pub(super) struct PointView {
    eye: Vec3,
    forward: Vec3,
    up: Vec3,
    orthographic: bool,
}

impl PointView {
    pub(super) fn new(camera: Camera) -> Self {
        let forward = (camera.eye - camera.target).normalize_or_zero();
        let up = forward.cross(camera.up.cross(forward)).normalize_or_zero();
        Self { eye: camera.eye, forward, up, orthographic: matches!(camera.projection, Projection::Orthographic { .. }) }
    }

    fn normals(self, center: Vec3, reflected: bool) -> [Vec3; 5] {
        let mut facing = if self.orthographic { self.forward } else { (self.eye - center).normalize_or_zero() };
        if facing == Vec3::ZERO { facing = self.forward; }
        let mut y = self.up.cross(facing).normalize_or_zero();
        if y == Vec3::ZERO { y = self.up.cross(self.forward).normalize_or_zero(); }
        let x = y.cross(facing);
        let side = if reflected { -1. } else { 1. };
        [x, y, -x, -y, facing].map(|normal| normal * side)
    }
}

#[derive(Default)]
pub(super) struct Groups {
    entities: u32,
    parents: Vec<(u32, bool)>,
}

impl Groups {
    pub(super) fn source(&self, group: u32) -> usize {
        if group <= self.entities { return group as usize; }
        self.parents.get((group - self.entities - 1) as usize).map_or(group, |&(source, _)| source) as usize
    }

    pub(super) fn has_uv(&self, group: u32) -> Option<bool> {
        self.parents.get(group.checked_sub(self.entities + 1)? as usize).map(|&(_, uv)| uv)
    }

    pub(super) fn instance(&mut self, source: u32, uv: bool) -> u32 {
        if source == 0 { return 0; }
        self.parents.push((source, uv));
        self.entities + self.parents.len() as u32
    }
}

pub(super) struct Assets<'a> {
    instances: Vec<DecodedInstanceCloud<'a>>,
    points: Vec<DecodedPointCloud<'a>>,
    instancers: rustc_hash::FxHashSet<Id>,
    source_groups: FxHashMap<Id, u32>,
    pub(super) view: Option<PointView>,
}

fn rows<const N: usize>(bytes: &[u8]) -> impl Iterator<Item = [f32; N]> + '_ {
    bytes.chunks_exact(N * 4).map(|row| {
        let (words, _) = row.as_chunks::<4>();
        std::array::from_fn(|i| f32::from_le_bytes(words[i]))
    })
}

impl<'a> Assets<'a> {
    pub(super) fn new(snapshot: &'a Snapshot, camera: Camera, grouped: bool) -> Self {
        let mut instances = Vec::new();
        let mut points = Vec::new();
        let mut instancers = rustc_hash::FxHashSet::default();
        for data in crate::scene::ids(snapshot, snapshot.root_record().assets).filter_map(|id| snapshot.asset(id)) {
            if let Some(cloud) = decode_bainst01(data) {
                instancers.insert(cloud.entity);
                instances.push(cloud);
            } else if let Some(cloud) = decode_bapcld02(data).filter(|cloud| cloud.flags & BAPCLD02_FLAG_SPLAT == 0) {
                points.push(cloud);
            }
        }
        let view = (!points.is_empty()).then(|| PointView::new(camera));
        let source_groups: FxHashMap<_, _> = if grouped && (!instances.is_empty() || !points.is_empty()) {
            crate::scene::entities(snapshot).enumerate().map(|(i, entity)| (entity.id, i as u32 + 1)).collect()
        } else { FxHashMap::default() };
        Self { instances, points, instancers, source_groups, view }
    }

    pub(super) fn is_empty(&self) -> bool { self.instances.is_empty() && self.points.is_empty() }

    pub(super) fn is_instancer(&self, id: Id) -> bool { self.instancers.contains(&id) }

    pub(super) fn groups(&self) -> Groups {
        Groups { entities: self.source_groups.len() as u32, ..Groups::default() }
    }

    pub(super) fn instances<'b>(&'b self, snapshot: &'b Snapshot, color: bool)
        -> impl Iterator<Item = (u32, Entity, Option<Vec4>)> + 'b
    {
        self.instances.iter().filter_map(move |cloud| {
            let mut entity = snapshot.entity(cloud.entity)?;
            if entity.visibility & 1 == 0 { return None; }
            let source = self.source_groups.get(&entity.id).copied().unwrap_or_default();
            let parent = affine_to_mat4(&entity.transform);
            entity.geometry = cloud.geometry;
            let colors = color.then_some(cloud.colors_le).flatten().map(rows::<4>);
            Some(rows::<12>(cloud.transforms_le).zip(colors.into_iter().flatten().map(Some).chain(std::iter::repeat(None)))
                .map(move |(transform, rgba)| {
                    let [x, y, z, w] = (parent * affine_to_mat4(&transform)).to_cols_array_2d();
                    let mut instance = entity.clone();
                    instance.transform = [x[0], y[0], z[0], w[0], x[1], y[1], z[1], w[1], x[2], y[2], z[2], w[2]];
                    (source, instance, rgba.map(|value| Vec3::from_slice(&value).extend(1.)))
                }))
        }).flatten()
    }

    pub(super) fn append_points(&self, snapshot: &Snapshot, mesh: &mut Mesh,
        ids: &mut Vec<Id>, mut groups: Option<&mut Vec<u32>>, mut colors: Option<&mut Vec<[Vec4; 3]>>,
        normals: &mut Vec<[Vec3; 3]>, mut is_volume: impl FnMut(Id) -> bool,
    ) -> Result<()> {
        let Some(view) = self.view else { return Ok(()); };
        for points in &self.points {
            let Some(entity) = snapshot.entity(points.entity) else { continue; };
            if entity.visibility & 1 == 0 || is_volume(points.material) { continue; }
            let parent = if points.flags & 1 != 0 { Mat4::IDENTITY } else { affine_to_mat4(&entity.transform) };
            let squared_scale = [parent.x_axis, parent.y_axis, parent.z_axis].map(Vec4::length_squared).into_iter().sum::<f32>();
            let radius_scale = (squared_scale / 3.).sqrt();
            let reflected = parent.determinant() < 0.;
            let attr = colors.is_some().then(|| points.attrs.iter().find(|a| a.name == "color" && a.components >= 3)).flatten();
            let slot = ids.len() as u32;
            ids.push(points.material);
            if let Some(groups) = &mut groups { groups.push(self.source_groups[&entity.id]); }
            for (index, [x, y, z, radius]) in rows::<4>(points.points_le).enumerate() {
                if radius <= 0. { continue; }
                let center = parent.transform_point3(Vec3::new(x, y, z));
                let radius = radius * radius_scale;
                if !(center.is_finite() && radius.is_finite()) { return Err(ShimError::value("non-finite Workbench point")); }
                let n = view.normals(center, reflected);
                let base = mesh.positions.len();
                mesh.positions.extend(n.map(|n| center + n * radius));
                let rgba = attr.map_or(Vec4::ZERO, |a| {
                    let row = &a.values_le[index * a.components as usize * 4..];
                    let (words, _) = row[..12].as_chunks::<4>();
                    Vec3::from_array(std::array::from_fn(|i| f32::from_le_bytes(words[i]))).extend(1.)
                });
                // The Workbench point draw uses only the view-facing half of an octahedron.
                for i in 0..4 {
                    let mut tri = [i, (i + 1) % 4, 4];
                    if reflected { tri.swap(0, 1); }
                    mesh.faces.push(Face { corners: tri.map(|i| Corner { vertex: base + i, uv: Vec2::ZERO }).into(), material: slot, smooth: true });
                    normals.push(tri.map(|i| n[i]));
                    if let Some(colors) = &mut colors { colors.push([rgba; 3]); }
                }
            }
        }
        Ok(())
    }
}

