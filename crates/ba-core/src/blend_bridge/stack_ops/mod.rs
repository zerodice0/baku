//! Mesh kernels which consume the evaluated result of the preceding stage.
pub(super) mod array_merge;
mod build;
pub(in crate::blend_bridge) mod decimate;
mod hook;
pub(super) mod mirror_bisect;
mod normal;
mod remesh;
pub(super) mod repeat;
mod screw;
pub(super) mod triangulate;
mod uv;
pub(super) mod volume_to_mesh;
mod weights;
mod weld;
pub(in crate::blend_bridge) mod wireframe;

use super::{nodes_mesh::NodesContext, stack_geometry};
use anyhow::{Context, Result};
use ba_blend::{
    Blend,
    mesh::{CustomNormals, Mesh, MeshDomain},
    scene::{ModifierSummary, Object},
};
use glam::{Mat4, Vec3};

pub(super) type Kernel = fn(
    &Blend<'_>,
    &Object,
    &ModifierSummary,
    &Mesh,
    &NodesContext<'_>,
    &mut usize,
    bool,
) -> Result<Mesh>;

pub(super) fn lookup(kind: &str) -> Option<Kernel> {
    Some(match kind {
        "BUILD" => build::apply,
        "HOOK" => hook::apply,
        "NORMAL_EDIT" => normal::apply,
        "TRIANGULATE" => triangulate::apply,
        "UV_PROJECT" => uv::project,
        "UV_WARP" => uv::warp,
        "VERTEX_WEIGHT_EDIT" | "WEIGHT_VG_EDIT" => weights::edit,
        "VERTEX_WEIGHT_PROXIMITY" | "WEIGHT_VG_PROXIMITY" => weights::proximity,
        "WELD" => weld::apply,
        "SCREW" => screw::apply,
        "WIREFRAME" => wireframe::apply,
        "DECIMATE" => decimate::apply,
        "REMESH" => remesh::apply,
        "VOLUME_TO_MESH" => volume_to_mesh::apply,
        _ => return None,
    })
}

pub(super) const ORIGINAL_POINT: &str = ".ba_modifier_original_point";
pub(super) const ORIGINAL_FACE: &str = ".ba_pi..projection_face";

pub(super) fn original_point(i: usize) -> [f32; 4] {
    let tag = i + 1;
    let [a, b, c] = [0, 11, 22].map(|shift| ((tag >> shift) & 2047) as f32);
    [a, b, c, a * a + b * b + c * c]
}

pub(super) fn original_index(tag: [f32; 4]) -> Result<Option<u32>> {
    let [a, b, c, checksum] = tag;
    if tag == [0.; 4] {
        return Ok(None);
    }
    anyhow::ensure!(
        [a, b, c]
            .into_iter()
            .all(|v| (0. ..=2047.).contains(&v) && v.fract() == 0.)
            && c <= 1023. && checksum == a * a + b * b + c * c,
        "indexed Hook cannot use interpolated original vertex indices"
    );
    Ok((a as u32 | (b as u32) << 11 | (c as u32) << 22).checked_sub(1))
}
const NEW: usize = usize::MAX;

fn world(file: &Blend<'_>, nodes: &NodesContext<'_>, id: u64) -> Result<Mat4> {
    nodes
        .worlds
        .get(&id)
        .copied()
        .or_else(|| file.object_world(id).map(|m| Mat4::from_cols_array_2d(&m)))
        .context("missing modifier target transform")
}

fn bone_world(file: &Blend<'_>, nodes: &NodesContext<'_>, id: u64, bone: &str) -> Result<Mat4> {
    let world = world(file, nodes, id)?;
    if !bone.is_empty() {
        if let Some((matrix, _)) = nodes.poses.get(&id).and_then(|p| p.bones.get(bone)) {
            return Ok(world * *matrix);
        }
        if let Some(channel) = file
            .get(id)
            .and_then(|o| o.follow("pose"))
            .and_then(|pose| pose.list("chanbase").find(|c| c.string("name") == bone))
        {
            return Ok(world * Mat4::from_cols_array(&channel.floats("pose_mat")));
        }
    }
    Ok(world)
}

fn group(mesh: &Mesh, name: &str) -> Option<u32> {
    if name.is_empty() {
        return None;
    }
    mesh.vertex_groups
        .iter()
        .position(|g| g == name)
        .map(|i| i as u32)
}

fn weight(mesh: &Mesh, vertex: usize, group: u32) -> f32 {
    mesh.weights
        .get(vertex)
        .and_then(|w| w.iter().find(|(i, _)| *i == group))
        .map_or(0.0, |(_, w)| *w)
}

fn face_normal(mesh: &Mesh, face: &[i32]) -> Vec3 {
    let mut n = Vec3::ZERO;
    for w in face
        .iter()
        .copied()
        .zip(face.iter().copied().cycle().skip(1))
    {
        n += Vec3::from(mesh.positions[w.0 as usize])
            .cross(Vec3::from(mesh.positions[w.1 as usize]));
    }
    n.normalize_or_zero()
}

pub(super) fn original_cage(mesh: &Mesh) -> Result<std::borrow::Cow<'_, Mesh>> {
    if mesh.corner_edges.len() == mesh.corner_verts.len()
        && (!mesh.edges.is_empty() || mesh.corner_verts.is_empty())
    {
        return Ok(std::borrow::Cow::Borrowed(mesh));
    }
    let mut mesh = mesh.clone();
    stack_geometry::edges(&mut mesh)?;
    Ok(std::borrow::Cow::Owned(mesh))
}

/// Destination-to-source indices. New elements take the attribute's default.
#[derive(Default)]
pub(crate) struct Remap {
    pub(crate) point: Vec<usize>,
    pub(crate) edge: Vec<usize>,
    pub(crate) face: Vec<usize>,
    pub(crate) corner: Vec<usize>,
    /// A BMesh tool: elements without a source get `CustomData` defaults.
    pub(crate) bmesh: bool,
}

fn gather<T: Clone + Default>(src: &[T], map: &[usize]) -> Vec<T> {
    if src.is_empty() {
        return Vec::new();
    }
    map.iter()
        .map(|&i| src.get(i).cloned().unwrap_or_default())
        .collect()
}

impl Remap {
    fn map(&self, domain: MeshDomain) -> &[usize] {
        match domain {
            MeshDomain::Point => &self.point,
            MeshDomain::Edge => &self.edge,
            MeshDomain::Face => &self.face,
            MeshDomain::Corner => &self.corner,
            MeshDomain::Other => &[],
        }
    }

    pub(super) fn attributes(&self, src: &Mesh, out: &mut Mesh) {
        out.name.clone_from(&src.name);
        out.old = src.old;
        out.vertex_groups.clone_from(&src.vertex_groups);
        out.weights = if src.weights.is_empty() { Default::default() } else {
            self.point.iter().map(|&i| src.weights.get(i).unwrap_or_default()).collect()
        };
        out.material_indices = gather(&src.material_indices, &self.face).into();
        out.sharp_edge = gather(&src.sharp_edge, &self.edge).into();
        out.sharp_face = gather(&src.sharp_face, &self.face).into();
        out.crease_vertices = gather(&src.crease_vertices, &self.point).into();
        out.crease_edges = gather(&src.crease_edges, &self.edge).into();
        if !src.layers.is_empty() {
            // Tools that do not track edges keep those their end points name.
            let edge = if self.edge.len() == out.edges.len() {
                std::borrow::Cow::Borrowed(self.edge.as_slice())
            } else {
                std::borrow::Cow::Owned(super::layer_maps::edges_by_points(&src.edges, &out.edges, &self.point))
            };
            out.layers = src.layers.iter().map(|layer| {
                let map = match layer.domain {
                    MeshDomain::Point => &self.point[..],
                    MeshDomain::Edge => &edge[..],
                    MeshDomain::Face => &self.face[..],
                    MeshDomain::Corner => &self.corner[..],
                    MeshDomain::Other => return layer.clone(),
                };
                layer.gather_with(map, self.bmesh)
            }).collect();
        }
        let remap_float2 = |f: &ba_blend::mesh::Float2Attribute| ba_blend::mesh::Float2Attribute {
            name: f.name.clone(),
            domain: f.domain,
            values: gather(&f.values, self.map(f.domain)).into(),
        };
        out.uv_maps = src.uv_maps.iter().map(remap_float2).collect();
        out.uvs = src
            .uv_maps
            .iter()
            .position(|layer| std::sync::Arc::ptr_eq(&layer.values, &src.uvs))
            .map(|index| out.uv_maps[index].values.clone())
            .unwrap_or_else(|| gather(&src.uvs, &self.corner).into());
        out.float2_attributes = src
            .float2_attributes
            .iter()
            .map(|f| {
                if let Some(index) = src
                    .uv_maps
                    .iter()
                    .position(|uv| std::sync::Arc::ptr_eq(&uv.values, &f.values))
                {
                    let mut mirror = out.uv_maps[index].clone();
                    mirror.name.clone_from(&f.name);
                    mirror
                } else {
                    remap_float2(f)
                }
            })
            .collect();
        out.colors = src
            .colors
            .iter()
            .map(|c| ba_blend::mesh::ColorAttribute {
                name: c.name.clone(),
                domain: c.domain,
                values: gather(&c.values, self.map(c.domain)),
            })
            .collect();
        out.custom_normals = src.custom_normals.as_ref().map(|n| match n {
            CustomNormals::Float(d, values) => {
                CustomNormals::Float(*d, gather(values, self.map(*d)))
            }
            CustomNormals::Encoded(d, values) => {
                CustomNormals::Encoded(*d, gather(values, self.map(*d)))
            }
        });
    }

    fn face(
        &mut self,
        mesh: &mut Mesh,
        face: usize,
        verts: impl IntoIterator<Item = (i32, usize)>,
    ) {
        for (v, c) in verts {
            mesh.corner_verts.push(v);
            self.corner.push(c);
        }
        mesh.face_offsets.push(mesh.corner_verts.len() as i32);
        self.face.push(face);
    }

    /// Rebuild edge topology and recover inherited edge attributes where the
    /// original endpoints still identify an authored edge.
    fn edges(&mut self, src: &Mesh, out: &mut Mesh) -> Result<()> {
        stack_geometry::edges(out)?;
        let ordered = |a, b| if a < b { (a, b) } else { (b, a) };
        let source: rustc_hash::FxHashMap<_, _> = src
            .edges
            .iter()
            .enumerate()
            .map(|(i, &[a, b])| (ordered(a as usize, b as usize), i))
            .collect();
        self.edge = out
            .edges
            .iter()
            .map(|&[a, b]| {
                source
                    .get(&ordered(self.point[a as usize], self.point[b as usize]))
                    .copied()
                    .unwrap_or(NEW)
            })
            .collect();
        Ok(())
    }
}
