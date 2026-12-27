use super::{Result, ShimError, material::Library};
use crate::{blend_bridge::BlendSidecar, preview_raster::Camera, scene};
use ba_scene_graph::{H, Id, Snapshot};
use glam::{Mat3, Vec3};
use rustc_hash::FxHashMap;
use std::ops::Range;

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Zeroable, bytemuck::Pod)]
pub(super) struct Vertex {
    pub position: [f32; 3],
    pub material: u32,
    pub normal: [f32; 3],
    pub uv: [f32; 2],
}

pub(super) struct Geometry {
    pub vertices: Vec<Vertex>,
    pub indices: Vec<u32>,
    pub primitives: Vec<Primitive>,
}

pub(super) struct Primitive {
    pub bounds: [Vec3; 2],
    pub indices: Range<u32>,
    pub lines: bool,
}

fn bounds(mut points: impl Iterator<Item = Vec3>) -> [Vec3; 2] {
    let first = points.next().unwrap_or(Vec3::ZERO);
    points.fold([first; 2], |[min, max], p| [min.min(p), max.max(p)])
}

fn index(value: usize) -> Result<u32> {
    u32::try_from(value).map_err(|_| ShimError::range("Storm mesh index overflow"))
}

fn float(raw: &[u8]) -> f32 { f32::from_le_bytes(raw[..4].try_into().unwrap()) }
fn xyz(raw: &[u8]) -> Vec3 { Vec3::new(float(raw), float(&raw[4..]), float(&raw[8..])) }
fn word(raw: &[u8]) -> usize { u32::from_le_bytes(raw[..4].try_into().unwrap()) as usize }

pub(super) fn collect(snapshot: &Snapshot, sidecar: &BlendSidecar, materials: &mut Library<'_>, camera: Camera,
    cancelled: &mut impl FnMut() -> bool) -> Result<Geometry>
{
    let mut geometry = Geometry { vertices: Vec::new(), indices: Vec::new(), primitives: Vec::new() };
    let mut hair = FxHashMap::<(&H, &H), &[u8]>::default();
    for id in scene::ids(snapshot, snapshot.root_record().assets) {
        let Some(asset) = snapshot.asset(id) else { continue; };
        if asset.starts_with(b"BAHAIR01") && asset.len() >= 80 {
            hair.insert((asset[8..40].try_into().unwrap(), asset[40..72].try_into().unwrap()), asset);
        }
    }
    let point_clouds = sidecar.blend().ids("OB").filter(|ob| ob.int("type") == 28)
        .map(|ob| sidecar.object_key(ob.old())).collect::<rustc_hash::FxHashSet<_>>();
    let mut shadow_only = FxHashMap::<Id, bool>::default();
    for entity in scene::entities(snapshot) {
        if cancelled() { return Err(ShimError::value("render cancelled")); }
        if entity.visibility & 1 == 0 || point_clouds.contains(&entity.id) { continue; }
        let Some(mesh) = snapshot.mesh_view(entity.geometry) else { continue; };
        let offset = index(geometry.indices.len())?;
        let vstart = geometry.vertices.len();
        let slot_ids = super::super::entity_slot_ids(snapshot, &entity, mesh.slots);
        let mut slots = Vec::with_capacity(slot_ids.len());
        for id in slot_ids {
            let volume = *shadow_only.entry(id).or_insert_with(|| super::super::is_volume_only_material(snapshot, id));
            slots.push(if volume { None } else { Some(materials.slot(id)?) });
        }
        let matrix = Mat3::from_cols_array(&[
            entity.transform[0], entity.transform[4], entity.transform[8],
            entity.transform[1], entity.transform[5], entity.transform[9],
            entity.transform[2], entity.transform[6], entity.transform[10],
        ]);
        let origin = Vec3::new(entity.transform[3], entity.transform[7], entity.transform[11]);
        let strands = hair.get(&(&mesh.record.positions, &mesh.record.indices));
        if let Some(bytes) = strands {
            let mat = slots.first().copied().flatten().unwrap_or(0);
            geometry.strands(bytes,camera,matrix,origin,mat)?;
        } else {
            let reflected = matrix.determinant() < 0.;
            let normal_mat = if matrix.determinant() != 0. { matrix.inverse().transpose() } else { Mat3::ZERO };
            let material = |slot| slots.get(slot).copied().unwrap_or(Some(0));
            let point = |i| mesh.position(i).map(|p| matrix * Vec3::from_array(p) + origin)
                .ok_or_else(|| ShimError::value("Storm mesh index outside position stream"));
            let normal = |i: usize| mesh.normals.and_then(|n| n.get(i)).map_or(Vec3::ZERO, |n| (normal_mat * xyz(&n[..])).normalize_or_zero());
            let uv = slots.iter().flatten().any(|&i| materials.uses_uv(i));
            let shared = slots.len() <= 1 && !uv && mesh.record.flags & 1 == 0 &&
                (mesh.tri_flags.iter().all(|&f| f & 1 == 0) || mesh.tri_flags.iter().all(|&f| f & 1 != 0));
            let tri_material = |tri: usize| mesh.tri_material.get(tri).map_or(0, |row| word(&row[..]));
            if shared {
                let Some(mat) = material(0) else { continue; };
                let base = index(vstart)?;
                let smooth = mesh.tri_flags.first().is_none_or(|f| f & 1 != 0);
                geometry.vertices.reserve(mesh.positions.len());
                for i in 0..mesh.positions.len() {
                    geometry.vertices.push(Vertex {
                        position: point(i)?.to_array(), material: mat,
                        normal: if smooth { normal(i).to_array() } else { [0.; 3] }, uv: [0.; 2],
                    });
                }
                geometry.indices.reserve(mesh.indices.len() * 3);
                for i in 0..mesh.indices.len() {
                    let Some([a, b, c]) = mesh.triangle(i) else { continue; };
                    let [a, b, c] = if reflected { [a, c, b] } else { [a, b, c] };
                    if a.max(b).max(c) as usize >= mesh.positions.len() { return Err(ShimError::value("invalid Storm vertex index")); }
                    geometry.indices.extend([base + a, base + b, base + c]);
                }
            } else {
                for i in 0..mesh.indices.len() {
                    let Some(mat) = material(tri_material(i)) else { continue; };
                    let Some(triangle) = mesh.triangle(i) else { continue; };
                    let smooth = mesh.tri_flags.get(i).is_none_or(|f| f & 1 != 0);
                    let start = index(geometry.vertices.len())?;
                    let order = if reflected { [0, 2, 1] } else { [0, 1, 2] };
                    for corner in order {
                        let at = triangle[corner] as usize;
                        let row = i * 3 + corner;
                        let position = point(at)?.to_array();
                        let normal = if smooth { normal(if mesh.record.flags & 1 != 0 { row } else { at }).to_array() } else { [0.; 3] };
                        let uv = if uv { mesh.uv.and_then(|col| col.get(row)).map_or([0.; 2], |p| [float(p), float(&p[4..])]) }
                            else { [0.; 2] };
                        geometry.vertices.push(Vertex { position, material: mat, normal, uv });
                    }
                    geometry.indices.extend([start, start + 1, start + 2]);
                }
            }
        }
        let end = index(geometry.indices.len())?;
        if end != offset {
            let bounds = bounds(geometry.vertices[vstart..].iter().map(|v| Vec3::from_array(v.position)));
            geometry.primitives.push(Primitive { bounds, indices: offset..end, lines:strands.is_some() });
        }
    }
    Ok(geometry)
}

impl Geometry {
    fn strands(&mut self, data: &[u8], camera: Camera, matrix: Mat3, origin: Vec3, material: u32) -> Result<()> {
        let n = word(&data[72..]);
        let strands = word(&data[76..]);
        let coords = data.get(80..).and_then(|b| b.get(..n * 12)).ok_or_else(|| ShimError::value("invalid strand positions"))?;
        let ends = data.get(80 + n * 16..).and_then(|b| b.get(..(strands + 1) * 4)).ok_or_else(|| ShimError::value("invalid strand offsets"))?;
        let at = |i| matrix * xyz(&coords[i * 12..]) + origin;
        let normal = (camera.eye-camera.target).normalize_or_zero().to_array();
        for limits in ends.windows(8).step_by(4) {
            let first = word(limits);
            let end = word(&limits[4..]);
            if end > n || first + 1 >= end { continue; }
            let base = index(self.vertices.len())?;
            // Hydra's unrefined smooth-hull basis curves use one-pixel line primitives.
            for i in first..end {
                self.vertices.push(Vertex { position:at(i).to_array(), material, normal,
                    uv:[0.,(i-first) as f32 / (end-first-1) as f32] });
                if i != first {
                    let a = base + (i-first-1) as u32;
                    self.indices.extend([a,a+1]);
                }
            }
        }
        Ok(())
    }
}
