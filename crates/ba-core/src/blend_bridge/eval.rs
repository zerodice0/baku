//! Evaluate on the authored polygon cage. Triangulating first would turn
//! every quad diagonal into a subdivision edge and split UV seams into cracks.
//! A reporting caller can keep the evaluated prefix when a stage is unsupported.
#[path = "adjacent_geometry.rs"]
mod adjacent_geometry;
#[path = "arc_geometry.rs"]
mod arc_geometry;
#[path = "bm_bevel.rs"]
mod bm_bevel;
pub(crate) use bm_bevel::bevel_edit_mesh;
#[path = "boolean.rs"]
mod boolean;
#[path = "cache_geometry.rs"]
pub(super) mod cache_geometry;
#[path = "evaluated_geometry_cache.rs"]
pub(super) mod evaluated_geometry_cache;
#[path = "cap_geometry.rs"]
pub(super) mod cap_geometry;
#[path = "cast_geometry.rs"]
mod cast_geometry;
#[path = "clouds.rs"]
pub(super) mod clouds;
#[path = "curve_geometry.rs"]
mod curve_geometry;
#[path = "data_transfer.rs"]
pub(super) mod data_transfer;
#[path = "deform.rs"]
mod deform;
#[path = "displace_image.rs"]
mod displace_image;
#[path = "even_shell.rs"]
mod even_shell;
#[path = "gn_blur.rs"]
pub(super) mod gn_blur;
#[path = "gn_distribute.rs"]
pub(super) mod gn_distribute;
#[path = "gn_drivers.rs"]
pub(super) mod gn_drivers;
#[path = "gn_instances.rs"]
pub(super) mod gn_instances;
#[path = "gn_merge.rs"]
pub(super) mod gn_merge;
#[path = "grid_bevel.rs"]
mod grid_bevel;
#[path = "lattice_geometry.rs"]
pub(super) mod lattice_geometry;
#[path = "mask_geometry.rs"]
mod mask_geometry;
#[path = "mesh_nodes.rs"]
mod mesh_nodes;
#[path = "mesh_subdiv.rs"]
mod mesh_subdiv;
#[path = "meshdeform_geometry.rs"]
mod meshdeform_geometry;
#[path = "multires_geometry.rs"]
mod multires_geometry;
#[path = "node_curve.rs"]
mod node_curve;
#[path = "node_noise.rs"]
pub(super) mod node_noise;
#[path = "nodes_geometry.rs"]
pub(super) mod nodes_geometry;
#[path = "nodes_mesh.rs"]
pub(super) mod nodes_mesh;
#[path = "noise_geometry.rs"]
mod noise_geometry;
#[path = "nonmesh.rs"]
pub(super) mod nonmesh;
#[path = "osd_limit.rs"]
mod osd_limit;
#[path = "alembic_subd.rs"]
mod alembic_subd;
#[path = "particle_geometry.rs"]
mod particle_geometry;
pub(crate) mod particles;
mod particle_points;
#[path = "particle_hair.rs"]
pub(super) mod particle_hair;
#[path = "selective_bevel.rs"]
mod selective_bevel;
#[path = "shell_order.rs"]
mod shell_order;
#[path = "shrinkwrap_geometry.rs"]
pub(super) mod shrinkwrap_geometry;
#[path = "skin_geometry.rs"]
mod skin_geometry;
#[path = "smooth_geometry.rs"]
mod smooth_geometry;
#[path = "smooth_modifier.rs"]
mod smooth_modifier;
#[path = "stack_geometry.rs"]
pub(super) mod stack_geometry;
#[path = "stack_ops/mod.rs"]
pub(super) mod stack_ops;
#[path = "subdiv_order.rs"]
mod subdiv_order;
#[path = "subdivision.rs"]
mod subdivision;
#[path = "surface_geometry.rs"]
pub(super) mod surface_geometry;
#[path = "trihedral.rs"]
mod trihedral;
#[path = "../glb/viewport.rs"]
mod viewport_export;
#[path = "warp_geometry.rs"]
mod warp_geometry;
#[path = "weight_mix_geometry.rs"]
mod weight_mix_geometry;
#[path = "weighted_geometry.rs"]
mod weighted_geometry;

use super::{corner_uv, geometry, modifiers};
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, mesh::Mesh, scene::Object};
use ba_geonodes_gpu::{Engine, Mesh as Cage, Modifier, Solidify, Topology};
use ba_scene_graph::{Id, Mesh as RenderMesh};
use glam::Vec3;
use std::sync::Arc;
pub(super) use nodes_mesh::NodesContext;
pub use nodes_mesh::simzone::without_external_reads;
pub(super) use nodes_mesh::simzone::external_reads_allowed;
pub(crate) use nodes_mesh::simzone::{Files as SimzoneFiles, capture_simzone_frame, disk_dir as simzone_disk_dir, forget_simzone, simzone_scene_range};
use selective_bevel::{BevelLimit, bevel_geometry::BevelGeometryOptions};

impl super::LoadedBlend {
    /// Evaluate the saved frame's direct MESH objects for viewport inspection
    /// or mesh export. This is the polygon domain of Object.evaluated_get,
    /// not the render graph: hair/curve surfaces and duplis are separate
    /// evaluated components, never appended to their emitter's polygons.
    /// Use load_blend_to_store for the complete render scene.
    pub fn viewport_mesh_scene(path: impl AsRef<std::path::Path>) -> Result<ba_scene_graph::Scene> {
        Self::viewport_scene(path.as_ref(), false)
    }

    /// Current-frame glTF projection, including tessellated text, curves
    /// and drawable instances of evaluated viewport prototypes.
    pub fn viewport_export_scene(
        path: impl AsRef<std::path::Path>,
    ) -> Result<ba_scene_graph::Scene> {
        Self::viewport_scene(path.as_ref(), true)
    }

    fn viewport_scene(path: &std::path::Path, export: bool) -> Result<ba_scene_graph::Scene> {
        let file = Blend::from_reader(std::fs::File::open(path)?, usize::MAX)?
            .with_evaluation(ba_blend::scene::InstanceMode::Viewport);
        let document = blake3::hash(file.as_bytes()).as_bytes()[..16]
            .try_into()
            .unwrap();
        let namespace = super::key(document, b"viewport", 0);
        let dir = path
            .parent()
            .filter(|p| !p.as_os_str().is_empty())
            .unwrap_or_else(|| std::path::Path::new("."));
        let mut scene = super::lower(&file, document, namespace, dir)?;
        if export {
            viewport_export::append(&file, path, namespace, &mut scene)?;
        }
        viewport_export::round_normals(&mut scene);
        Ok(scene)
    }
}

fn charge(remaining: &mut usize, cost: usize) -> Result<()> {
    *remaining = remaining
        .checked_sub(cost)
        .context("scene modifier work limit")?;
    Ok(())
}

fn charge_factor(factor: usize, cage: &Cage, remaining: &mut usize) -> Result<()> {
    let size = cage.vertex_count().max(cage.topology.indices.len());
    ensure!(factor > 0, "invalid expansion");
    charge(remaining, size.saturating_mul(factor))
}

fn preflight(op: &Modifier, cage: &Cage, remaining: &mut usize) -> Result<()> {
    let factor = match op {
        Modifier::Array(a) => a.count as usize,
        Modifier::Mirror(m) => 1 << m.axes.iter().filter(|&&axis| axis).count(),
        Modifier::Solidify(_) => 6,
        Modifier::Bevel(b) => 4 * (1 + b.segments as usize),
        Modifier::Subsurf(s) => {
            ensure!(s.levels <= 11, "subdivision level limit");
            let cost = cage
                .topology
                .indices
                .len()
                .max(cage.vertex_count())
                .saturating_mul(4usize.pow(s.levels));
            let work = if s.levels > 1 { cost / 4 * 3 } else { cost };
            *remaining = remaining
                .checked_sub(work)
                .context("scene modifier work limit")?;
            return Ok(());
        }
        Modifier::Displace(_) => 1,
        Modifier::Armature(_) => {
            anyhow::bail!("skinning must precede cage evaluation")
        }
    };
    charge_factor(factor, cage, remaining)
}

// The evaluator bevels every edge. Never apply it to coplanar grid
// edges that Blender excludes via the angle limit.
fn all_edges_selected(cage: &Cage, angle: f32) -> Result<bool> {
    let threshold = (angle + 0.000000175).cos();
    let pos = cage.positions.cpu()?;
    let mut adjacent = std::collections::HashMap::new();
    for face in cage.topology.faces() {
        let edges = || {
            face.iter()
                .copied()
                .zip(face.iter().copied().cycle().skip(1))
        };
        let origin = pos[face[0] as usize].truncate();
        let normal = edges()
            .map(|(a, b)| {
                (pos[a as usize].truncate() - origin).cross(pos[b as usize].truncate() - origin)
            })
            .sum::<Vec3>()
            .normalize_or_zero();
        for (a, b) in edges() {
            if let Some(other) = adjacent.insert((a.min(b), a.max(b)), normal)
                && normal.dot(other) >= threshold
            {
                return Ok(false);
            }
        }
    }
    Ok(true)
}

enum Step {
    Geometry(Modifier, Option<f32>),
    #[allow(dead_code)]
    Subdivision(Modifier, u32),
    SubdivisionUv(Modifier, u32, u8),
    Profile {
        op: ba_geonodes_gpu::Bevel,
        options: BevelGeometryOptions,
        angle: Option<f32>,
        weights: Option<Vec<(u32, u32, f32)>>,
        outer_arc: bool,
        material: Option<i32>,
    },
    Reflection(glam::Mat4, Option<f32>, bool),
    Shell {
        op: Solidify,
        even: bool,
        flip: bool,
    },
    QualityShell(Solidify, bool, bool),
    Clouds(clouds::Clouds),
    VectorNoise(noise_geometry::Displacement),
    Boolean(boolean::Operand),
}

// Preserve corner data by loop, never by vertex ID.
struct ExtraLayers {
    uv_maps: Vec<(String, bool, Vec<[f32; 2]>)>,
    float2_attrs: Vec<(String, ba_blend::mesh::MeshDomain, Vec<[f32; 2]>)>,
    colors: Vec<ba_blend::mesh::ColorAttribute>,
    vertex_groups: Vec<String>,
    weights: Vec<Vec<(u32, f32)>>,
}

impl ExtraLayers {
    fn from_mesh(mesh: &Mesh) -> Self {
        let corners = mesh.corner_verts.len();
        let nverts = mesh.positions.len();
        let uv_maps = mesh
            .uv_maps
            .iter()
            .filter(|l| l.domain == ba_blend::mesh::MeshDomain::Corner && l.values.len() == corners)
            .map(|l| {
                let active = std::sync::Arc::ptr_eq(&mesh.uvs, &l.values);
                (
                    l.name.clone(),
                    active,
                    if active {
                        Vec::new()
                    } else {
                        l.values.to_vec()
                    },
                )
            })
            .collect();
        let float2_attrs = mesh
            .float2_attributes
            .iter()
            .filter(|l| match l.domain {
                ba_blend::mesh::MeshDomain::Corner => {
                    l.values.len() == corners && !mesh.uv_maps.iter().any(|u| u.name == l.name)
                }
                ba_blend::mesh::MeshDomain::Point => l.values.len() == nverts,
                ba_blend::mesh::MeshDomain::Face => l.values.len() == mesh.face_count(),
                _ => false,
            })
            .map(|l| (l.name.clone(), l.domain, l.values.to_vec()))
            .collect();
        let colors = mesh
            .colors
            .iter()
            .filter(|c| match c.domain {
                ba_blend::mesh::MeshDomain::Corner => c.values.len() == corners,
                ba_blend::mesh::MeshDomain::Point => c.values.len() == nverts,
                ba_blend::mesh::MeshDomain::Face => c.values.len() == mesh.face_count(),
                _ => false,
            })
            .cloned()
            .collect();
        let weights = if mesh.weights.len() == nverts {
            mesh.weights.clone()
        } else {
            Vec::new()
        };
        Self {
            uv_maps,
            float2_attrs,
            colors,
            vertex_groups: mesh.vertex_groups.clone(),
            weights,
        }
    }

    fn clear_all(&mut self) {
        self.uv_maps.clear();
        self.float2_attrs.clear();
        self.colors.clear();
        self.weights.clear();
    }

    fn extend_mirrored(
        &mut self,
        mirrored_corners: &[usize],
        new_point_sources: &[usize],
        compact_order: Option<&[usize]>,
        mirrored_faces: &[usize],
    ) {
        for (_, active, vals) in &mut self.uv_maps {
            if !*active {
                let extra: Vec<_> = mirrored_corners.iter().map(|&c| vals[c]).collect();
                vals.extend(extra);
            }
        }
        for (_, domain, vals) in &mut self.float2_attrs {
            match domain {
                ba_blend::mesh::MeshDomain::Corner => {
                    let extra: Vec<_> = mirrored_corners.iter().map(|&c| vals[c]).collect();
                    vals.extend(extra);
                }
                ba_blend::mesh::MeshDomain::Point => {
                    let extra: Vec<_> = new_point_sources.iter().map(|&i| vals[i]).collect();
                    vals.extend(extra);
                    if let Some(ord) = compact_order {
                        *vals = ord.iter().map(|&i| vals[i]).collect();
                    }
                }
                ba_blend::mesh::MeshDomain::Face => {
                    let extra: Vec<_> = mirrored_faces.iter().map(|&f| vals[f]).collect();
                    vals.extend(extra);
                }
                _ => {}
            }
        }
        for c in &mut self.colors {
            match c.domain {
                ba_blend::mesh::MeshDomain::Corner => {
                    let extra: Vec<_> = mirrored_corners.iter().map(|&idx| c.values[idx]).collect();
                    c.values.extend(extra);
                }
                ba_blend::mesh::MeshDomain::Point => {
                    let extra: Vec<_> = new_point_sources.iter().map(|&i| c.values[i]).collect();
                    c.values.extend(extra);
                    if let Some(ord) = compact_order {
                        c.values = ord.iter().map(|&i| c.values[i]).collect();
                    }
                }
                ba_blend::mesh::MeshDomain::Face => {
                    let extra: Vec<_> = mirrored_faces.iter().map(|&f| c.values[f]).collect();
                    c.values.extend(extra);
                }
                _ => {}
            }
        }
        if !self.weights.is_empty() {
            let extra: Vec<_> = new_point_sources
                .iter()
                .map(|&i| self.weights[i].clone())
                .collect();
            self.weights.extend(extra);
            if let Some(ord) = compact_order {
                let old = std::mem::take(&mut self.weights);
                self.weights = ord.iter().map(|&i| old[i].clone()).collect();
            }
        }
    }

    fn remap_op(
        &mut self,
        op: &Modifier,
        before: &Cage,
        after: &Cage,
        subsurf_uv: Option<(u8, u32)>,
    ) {
        self.uv_maps.retain_mut(|(_, active, vals)| {
            if *active {
                return true;
            }
            match corner_uv::remap_corners_uv(op, before, after, vals, subsurf_uv) {
                Ok(next) => {
                    *vals = next;
                    true
                }
                Err(_) => false,
            }
        });
        self.float2_attrs.retain_mut(|(_, domain, vals)| {
            let res = match domain {
                ba_blend::mesh::MeshDomain::Corner => {
                    corner_uv::remap_corners_uv(op, before, after, vals, subsurf_uv)
                }
                ba_blend::mesh::MeshDomain::Point => {
                    corner_uv::remap_points(op, before, after, vals)
                }
                ba_blend::mesh::MeshDomain::Face => {
                    corner_uv::remap_faces(op, before, after, vals)
                }
                _ => return false,
            };
            match res {
                Ok(next) => {
                    *vals = next;
                    true
                }
                Err(_) => false,
            }
        });
        self.colors.retain_mut(|c| {
            if matches!(op, Modifier::Subsurf(_))
                && (c.name.starts_with(".ba_pi.") || c.name.starts_with(".ba_pb."))
            {
                return false;
            }
            let res = match c.domain {
                ba_blend::mesh::MeshDomain::Corner => {
                    corner_uv::remap_corners(op, before, after, &c.values)
                }
                ba_blend::mesh::MeshDomain::Point => {
                    corner_uv::remap_points(op, before, after, &c.values)
                }
                ba_blend::mesh::MeshDomain::Face => {
                    corner_uv::remap_faces(op, before, after, &c.values)
                }
                _ => return false,
            };
            match res {
                Ok(next) => {
                    c.values = next;
                    true
                }
                Err(_) => false,
            }
        });
        if !self.weights.is_empty() {
            match corner_uv::remap_weights(op, before, after, &self.weights) {
                Ok(next) => self.weights = next,
                Err(_) => self.weights.clear(),
            }
        }
    }

    fn attach(self, result: &mut Mesh) {
        let corners = result.corner_verts.len();
        let nverts = result.positions.len();
        for (name, active, vals) in self.uv_maps {
            let arc: std::sync::Arc<[[f32; 2]]> = if active {
                if result.uvs.len() != corners {
                    continue;
                }
                result.uvs.clone()
            } else {
                if vals.len() != corners {
                    continue;
                }
                vals.into()
            };
            result.uv_maps.push(ba_blend::mesh::Float2Attribute {
                name: name.clone(),
                domain: ba_blend::mesh::MeshDomain::Corner,
                values: arc.clone(),
            });
            result
                .float2_attributes
                .push(ba_blend::mesh::Float2Attribute {
                    name,
                    domain: ba_blend::mesh::MeshDomain::Corner,
                    values: arc,
                });
        }
        for (name, domain, vals) in self.float2_attrs {
            let expected = match domain {
                ba_blend::mesh::MeshDomain::Corner => corners,
                ba_blend::mesh::MeshDomain::Point => nverts,
                ba_blend::mesh::MeshDomain::Face => result.face_count(),
                _ => continue,
            };
            if vals.len() == expected {
                result
                    .float2_attributes
                    .push(ba_blend::mesh::Float2Attribute {
                        name,
                        domain,
                        values: vals.into(),
                    });
            }
        }
        for c in self.colors {
            let expected = match c.domain {
                ba_blend::mesh::MeshDomain::Corner => corners,
                ba_blend::mesh::MeshDomain::Point => nverts,
                ba_blend::mesh::MeshDomain::Face => result.face_count(),
                _ => continue,
            };
            if c.values.len() == expected {
                result.colors.push(c);
            }
        }
        if self.weights.len() == nverts {
            result.vertex_groups = self.vertex_groups;
            result.weights = self.weights;
        }
    }
}

// Unlike array welding, a mirror can merge only a vertex with its own
// reflection. Even two arbitrarily close vertices on a seam stay distinct.
#[allow(clippy::too_many_arguments)]
fn reflect(
    engine: &Engine,
    cage: &Cage,
    uv: &mut Vec<[f32; 2]>,
    extra: &mut ExtraLayers,
    matrix: glam::Mat4,
    tolerance: Option<f32>,
    keep_source: bool,
    streams: [&mut Vec<[u32; 2]>; 2],
) -> Result<Cage> {
    ensure!(
        tolerance.is_none_or(|t| t.is_finite() && t >= 0.),
        "invalid mirror tolerance"
    );
    let mut positions = cage.positions.cpu()?.to_vec();
    let orig_len = positions.len();
    let mut new_point_sources = Vec::new();
    let mut remap = Vec::with_capacity(orig_len);
    for i in 0..orig_len {
        let p = positions[i];
        let q = matrix * p;
        ensure!(q.is_finite(), "invalid reflected point");
        if tolerance.is_some_and(|t| p.distance_squared(q) < t * t) {
            positions[i] = p.lerp(q, 0.5);
            remap.push(i as u32);
        } else {
            remap.push(positions.len() as u32);
            positions.push(q);
            new_point_sources.push(i);
        }
    }
    let mut topology = (*cage.topology).clone();
    let mut mirrored = Vec::new();
    let mut mirrored_corners = Vec::new();
    let mut owners: Vec<u32> = (0..cage.topology.face_count() as u32).collect();
    let mut mirrored_faces = Vec::new();
    for (f, face) in cage.topology.faces().enumerate() {
        // A polygon wholly on the seam becomes a duplicate after the
        // pairwise merge. Keep its original UVs and material only once.
        if face.iter().all(|&i| remap[i as usize] == i) {
            continue;
        }
        owners.push(f as u32);
        mirrored_faces.push(f);
        let offset = cage.topology.face_offsets[f] as usize;
        mirrored.clear();
        for i in std::iter::once(0).chain((1..face.len()).rev()) {
            mirrored.push(remap[face[i] as usize]);
            mirrored_corners.push(offset + i);
            if !uv.is_empty() {
                uv.push(uv[offset + i]);
            }
        }
        topology.push(&mirrored);
    }
    // Carry source edge identity across a reflection, including seam
    // pairs that use the legacy copy as their surviving vertex.
    let mut streams = streams;
    for sharp in &mut streams {
        for i in 0..sharp.len() {
            let edge = sharp[i];
            let reflected = edge.map(|v| remap[v as usize]);
            if reflected != edge {
                sharp.push(reflected);
            }
        }
    }
    let mut compact_src = None;
    // Older Mirror records target the copied vertex. Blender compacts
    // unmerged originals first, then all reflected vertices in source order.
    if !keep_source && positions.len() != 2 * remap.len() {
        let mut compact = Vec::with_capacity(positions.len());
        let mut src_idx = Vec::with_capacity(positions.len());
        let mut order = vec![0u32; positions.len()];
        for (i, &target) in remap.iter().enumerate() {
            if target as usize != i {
                order[i] = compact.len() as u32;
                compact.push(positions[i]);
                src_idx.push(i);
            }
        }
        for target in remap {
            order[target as usize] = compact.len() as u32;
            compact.push(positions[target as usize]);
            src_idx.push(target as usize);
        }
        for v in &mut topology.indices {
            *v = order[*v as usize];
        }
        for edge in streams.into_iter().flatten() {
            *edge = edge.map(|v| order[v as usize]);
        }
        positions = compact;
        compact_src = Some(src_idx);
    }
    extra.extend_mirrored(
        &mirrored_corners,
        &new_point_sources,
        compact_src.as_deref(),
        &mirrored_faces,
    );
    Cage::from_parts(
        engine,
        engine.upload_owned(positions)?,
        engine.upload(&[])?,
        topology,
        ba_geonodes_gpu::gather(engine, &cage.materials, &owners)?,
        ba_geonodes_gpu::gather(engine, &cage.smooth, &owners)?,
    )
}

enum CornerUvs {
    Shared(Arc<[[f32; 2]]>),
    Owned(Vec<[f32; 2]>),
}

impl CornerUvs {
    fn edit(&mut self) -> &mut Vec<[f32; 2]> {
        if let Self::Shared(values) = self {
            *self = Self::Owned(values.to_vec());
        }
        match self {
            Self::Owned(values) => values,
            Self::Shared(_) => unreachable!(),
        }
    }

    fn into_shared(self) -> Arc<[[f32; 2]]> {
        match self {
            Self::Shared(values) => values,
            Self::Owned(values) => values.into(),
        }
    }
}

impl std::ops::Deref for CornerUvs {
    type Target = [[f32; 2]];

    fn deref(&self) -> &Self::Target {
        match self {
            Self::Shared(values) => values,
            Self::Owned(values) => values,
        }
    }
}

fn polygon_mesh(mesh: &Mesh, stack: &[Step], remaining: &mut usize) -> Result<Mesh> {
    // Charge every stage before allocating, including unsuccessful attempts.
    charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?;
    if let [step] = stack
        && let Some(result) = stack_ops::repeat::evaluate(mesh, step, remaining)?
    {
        return Ok(result);
    }
    polygon_mesh_general(mesh, stack, remaining)
}

fn polygon_mesh_general(mesh: &Mesh, stack: &[Step], remaining: &mut usize) -> Result<Mesh> {
    let engine = Engine::cpu();
    let topo = Topology {
        indices: mesh.corner_verts.iter().map(|&i| i as u32).collect(),
        face_offsets: mesh.face_offsets.iter().map(|&i| i as u32).collect(),
    };
    let mut uv = CornerUvs::Shared(Arc::clone(&mesh.uvs));
    let mut extra = ExtraLayers::from_mesh(mesh);
    ensure!(
        uv.is_empty() || uv.len() == topo.indices.len(),
        "invalid UV domain"
    );
    let positions = engine.upload_owned(
        mesh.positions.iter().map(|&p| Vec3::from(p).extend(1.)).collect(),
    )?;
    let materials = engine.upload_owned(
        (0..mesh.face_count())
            .map(|i| mesh.material_indices.get(i).copied().unwrap_or(0).max(0) as u32)
            .collect(),
    )?;
    let smooth = engine.upload_owned(
        (0..mesh.face_count())
            .map(|i| u32::from(!mesh.sharp_face.get(i).copied().unwrap_or(false)))
            .collect(),
    )?;
    let mut cage = if stack.iter().all(|step| matches!(
        step,
        Step::Geometry(Modifier::Subsurf(_), _)
            | Step::Subdivision(Modifier::Subsurf(_), _)
            | Step::SubdivisionUv(Modifier::Subsurf(_), _, _)
    )) || matches!(stack, [Step::QualityShell(..) | Step::Shell { even: true, .. }]) {
        Cage::subdivision_cage(&engine, positions, topo, materials, smooth)?
    } else {
        Cage::from_parts(&engine, positions, engine.upload(&[])?, topo, materials, smooth)?
    };
    let mut sharp = Vec::new();
    if mesh.sharp_edge.contains(&true)
        && stack.iter().all(|step| match step {
            Step::Reflection(..) => true,
            Step::Geometry(Modifier::Array(a), _) => a.merge.is_none(),
            _ => false,
        })
    {
        for (&edge, &selected) in mesh.edges.iter().zip(&mesh.sharp_edge) {
            if selected && edge.iter().all(|&i| (i as usize) < mesh.positions.len()) {
                sharp.push(edge.map(|i| i as u32));
            }
        }
    }
    // Mirror duplicates edges in authored order, omitting welded seam
    // duplicates. Face traversal order cannot reconstruct that ordering.
    let mut ordered = Vec::new();
    // Array repeats them once per copy.
    let repeated = stack.iter().any(|s| matches!(s, Step::Geometry(..)));
    if stack.iter().all(|s| match s {
        Step::Reflection(..) => true,
        Step::Geometry(Modifier::Array(a), _) => a.merge.is_none(),
        _ => false,
    }) && mesh.edges.len() <= mesh.corner_verts.len()
    {
        for &edge in &mesh.edges {
            ensure!(
                edge.iter().all(|&i| (i as usize) < mesh.positions.len()),
                "bad mirror edge"
            );
            ordered.push(edge.map(|i| i as u32));
        }
    }
    let mut coarse = None;
    for (index, step) in stack.iter().enumerate() {
        match step {
            Step::Reflection(matrix, tolerance, keep_source) => {
                charge_factor(2, &cage, remaining)?;
                cage = reflect(
                    &engine,
                    &cage,
                    uv.edit(),
                    &mut extra,
                    *matrix,
                    *tolerance,
                    *keep_source,
                    [&mut sharp, &mut ordered],
                )?;
                cage.validate()?;
            }
            Step::Boolean(operand) => {
                extra.clear_all();
                cage = boolean::apply(&engine, &cage, uv.edit(), operand, remaining)?;
                cage.validate()?;
                ensure!(
                    uv.is_empty() || uv.len() == cage.topology.indices.len(),
                    "UV topology mismatch"
                );
                continue;
            }
            Step::Shell { op, even, flip } | Step::QualityShell(op, even, flip) => {
                charge_factor(6, &cage, remaining)?;
                let normals = index + 1 != stack.len();
                let next = if matches!(step, Step::QualityShell(..)) || *even {
                    even_shell::offset_shell(
                        &engine, &cage, op, *flip, *even,
                        matches!(step, Step::QualityShell(..)), normals,
                    )?
                } else {
                    op.apply_cage(&engine, &cage, true, normals)?
                };
                next.validate()?;
                let solidify_mod = Modifier::Solidify(op.clone());
                if !uv.is_empty() {
                    uv = CornerUvs::Owned(corner_uv::remap(&solidify_mod, &cage, &next, &uv)?);
                    ensure!(
                        uv.len() == next.topology.indices.len(),
                        "UV topology mismatch"
                    );
                }
                extra.remap_op(&solidify_mod, &cage, &next, None);
                cage = next;
            }
            Step::VectorNoise(settings) => {
                charge(
                    remaining,
                    cage.vertex_count().saturating_mul(1 + settings.depth),
                )?;
                cage = settings.apply(&engine, &cage)?;
            }
            Step::Clouds(settings) => {
                charge_factor(1 + settings.detail as usize, &cage, remaining)?;
                let next = clouds::apply(&engine, &cage, settings)?;
                next.validate()?;
                ensure!(
                    uv.is_empty() || uv.len() == next.topology.indices.len(),
                    "UV topology mismatch"
                );
                cage = next;
                continue;
            }
            Step::Profile {
                op,
                options,
                angle,
                weights,
                outer_arc,
                material,
            } => {
                let limit = if let Some(weights) = weights {
                    BevelLimit::Weight { weights }
                } else if let Some(a) = angle {
                    BevelLimit::Angle(*a)
                } else {
                    BevelLimit::None
                };
                ensure!(!outer_arc && material.is_none(), "unsupported bevel fan");
                extra.clear_all();
                cage = selective_bevel::apply_with_options(
                    &engine, &cage, uv.edit(), op, options, limit, remaining,
                )?;
                cage.validate()?;
            }
            Step::Geometry(op, _) | Step::Subdivision(op, _) | Step::SubdivisionUv(op, _, _) => {
                let limit = match step {
                    Step::Geometry(_, angle) => angle.as_ref(),
                    _ => None,
                };
                preflight(op, &cage, remaining)?;
                if let Some(angle) = limit
                    && !all_edges_selected(&cage, *angle)?
                {
                    let Modifier::Bevel(bevel) = op else {
                        anyhow::bail!("partial bevel edge mask");
                    };
                    extra.clear_all();
                    cage =
                        selective_bevel::apply(&engine, &cage, uv.edit(), bevel, *angle, remaining)?;
                    cage.validate()?;
                    ensure!(
                        uv.is_empty() || uv.len() == cage.topology.indices.len(),
                        "UV topology mismatch"
                    );
                    continue;
                }
                if let Modifier::Bevel(b) = op
                    && b.mode == ba_geonodes_gpu::BevelMode::Edges
                    && limit.is_some()
                    && uv.is_empty()
                    && (index == 0
                        || (index == 1
                            && matches!(
                                &stack[0],
                                Step::Shell { .. }
                                    | Step::QualityShell(..)
                                    | Step::Geometry(Modifier::Solidify(_), _)
                            )))
                    && let Some(next) = adjacent_geometry::apply(
                        &engine,
                        mesh,
                        &cage,
                        b.width,
                        b.segments as usize,
                        index == 1,
                    )
                {
                    extra.clear_all();
                    next.validate()?;
                    cage = next;
                    continue;
                }
                if let Modifier::Subsurf(s) = op
                    && ((2..=6).contains(&s.levels) || (s.levels == 1 && index > 0))
                    && index + 1 == stack.len()
                {
                    coarse = Some((cage.clone(), s.levels));
                }
                if let Modifier::Array(a) = op
                    && !sharp.is_empty()
                {
                    let count = sharp.len();
                    for copy in 1..a.count {
                        let base = copy * cage.vertex_count() as u32;
                        for i in 0..count {
                            sharp.push(sharp[i].map(|v| base + v));
                        }
                    }
                }
                if let Modifier::Array(a) = op {
                    let count = ordered.len();
                    for copy in 1..a.count {
                        let base = copy * cage.vertex_count() as u32;
                        for i in 0..count {
                            ordered.push(ordered[i].map(|v| base + v));
                        }
                    }
                }
                let subsurf_uv = match step {
                    Step::Subdivision(_, quality) => Some((0, *quality)),
                    Step::SubdivisionUv(_, quality, uv_smooth) => Some((uv_smooth & 7, *quality)),
                    _ => None,
                };
                let (mut next, source_has_two_faces_per_edge) = match op {
                    Modifier::Subsurf(subsurf) => subsurf.apply_with_source_domain(&engine, &cage)?,
                    Modifier::Solidify(shell) if index + 1 == stack.len() => {
                        (shell.apply_cage(&engine, &cage, false, false)?, false)
                    }
                    _ => (op.apply(&engine, &cage)?, false),
                };
                if let Modifier::Subsurf(s) = op
                    && s.levels > 0
                    && !s.simple
                {
                    let corners = match step {
                        Step::Subdivision(_, quality) | Step::SubdivisionUv(_, quality, _) => {
                            Some((&cage, s.levels, *quality))
                        }
                        _ => None,
                    };
                    let creased = if let Step::SubdivisionUv(_, quality, flags) = step {
                        alembic_subd::project(&engine, mesh, &cage, &mut next, s.levels, *quality, *flags)?
                    } else { false };
                    if !creased {
                        subdivision::project(&engine, &mut next, corners, source_has_two_faces_per_edge)?;
                    }
                }
                next.validate()?;
                if !uv.is_empty() {
                    uv = if matches!(op, Modifier::Subsurf(_)) {
                        CornerUvs::Shared(corner_uv::remap_uv(op, &cage, &next, &uv, subsurf_uv)?)
                    } else {
                        CornerUvs::Owned(corner_uv::remap(op, &cage, &next, &uv)?)
                    };
                    ensure!(
                        uv.len() == next.topology.indices.len(),
                        "UV topology mismatch"
                    );
                }
                extra.remap_op(op, &cage, &next, subsurf_uv);
                if let Modifier::Bevel(bevel) = op
                    && bevel.mode == ba_geonodes_gpu::BevelMode::Edges
                    && bevel.segments == 3
                {
                    if index == 0 {
                        trihedral::refine(&engine, mesh, &mut next, uv.edit(), bevel.width)?;
                    } else if let [Step::Geometry(Modifier::Array(array), _)] = &stack[..index]
                        && array.merge.is_none()
                        && let Some(source) =
                            stack_geometry::array_source(mesh, &cage, array.count as usize)
                    {
                        trihedral::refine(&engine, &source, &mut next, uv.edit(), bevel.width)?;
                    }
                }
                cage = next;
            }
        }
    }
    let mut result = Mesh {
        positions: cage
            .positions
            .cpu()?
            .iter()
            .map(|p| p.truncate().to_array())
            .collect(),
        face_offsets: cage
            .topology
            .face_offsets
            .iter()
            .map(|&i| i as i32)
            .collect(),
        corner_verts: cage.topology.indices.iter().map(|&i| i as i32).collect(),
        material_indices: cage.materials.cpu()?.iter().map(|&i| i as i32).collect(),
        sharp_face: cage.smooth.cpu()?.iter().map(|&s| s == 0).collect(),
        uvs: uv.into_shared(),
        old: mesh.old,
        ..Mesh::default()
    };
    extra.attach(&mut result);
    if !ordered.is_empty() {
        let mut lookup = std::collections::HashMap::new();
        for [a, b] in ordered {
            let (a, b) = (a as i32, b as i32);
            lookup.insert((a.min(b), a.max(b)), result.edges.len() as i32);
            result.edges.push([a, b]);
        }
        'faces: for w in result.face_offsets.windows(2) {
            let face = &result.corner_verts[w[0] as usize..w[1] as usize];
            for (&a, &b) in face.iter().zip(face.iter().cycle().skip(1)) {
                match lookup.get(&(a.min(b), a.max(b))) {
                    Some(&edge) => result.corner_edges.push(edge),
                    None if repeated => {
                        result.edges.clear();
                        result.corner_edges.clear();
                        break 'faces;
                    }
                    None => anyhow::bail!("unknown mirror edge"),
                }
            }
        }
    }
    if !sharp.is_empty() {
        stack_geometry::edges(&mut result)?;
        let key = |[a, b]: [u32; 2]| (a.min(b), a.max(b));
        let selected = sharp
            .into_iter()
            .map(key)
            .collect::<std::collections::HashSet<_>>();
        result.sharp_edge = result
            .edges
            .iter()
            .map(|edge| selected.contains(&key(edge.map(|i| i as u32))))
            .collect();
    }
    if let Some((base, levels)) = coarse {
        subdivision::restore_level_order(mesh, &base, levels, &mut result);
    }
    Ok(result)
}

pub(super) fn modifier_visible(file: &Blend<'_>, modifier: &ba_blend::scene::ModifierSummary) -> bool {
    match file.evaluation() {
        ba_blend::scene::InstanceMode::Viewport => modifier.show_viewport,
        ba_blend::scene::InstanceMode::Render => modifier.show_render,
    }
}

/// The mesh's active key is per object, even when its Key datablock is shared.
pub(super) fn object_geometry_binding(file: &Blend<'_>, object: &Object) -> bool {
    object.modifiers.iter().any(|m| modifier_visible(file, m))
        || (super::shapes::locked_key(file, object.old).is_some()
            && file.get(object.data).is_some_and(|mesh| mesh.ptr("key") != 0))
}

pub(super) struct MeshPositions<'a> {
    mesh: &'a mut Mesh,
    old: Option<(Vec<[f32; 3]>, Vec<[f32; 3]>, Option<ba_blend::mesh::CustomNormals>)>,
}

impl<'a> MeshPositions<'a> {
    pub(super) fn new(mesh: &'a mut Mesh, positions: Option<Vec<[f32; 3]>>) -> Self {
        let old = positions.map(|positions| (
            std::mem::replace(&mut mesh.positions, positions),
            std::mem::take(&mut mesh.normals),
            mesh.custom_normals.take(),
        ));
        Self { mesh, old }
    }

    pub(super) fn mesh(&mut self) -> &mut Mesh { self.mesh }
}

impl Drop for MeshPositions<'_> {
    fn drop(&mut self) {
        if let Some((positions, normals, custom)) = self.old.take() {
            self.mesh.positions = positions;
            self.mesh.normals = normals;
            self.mesh.custom_normals = custom;
        }
    }
}

pub(super) fn lower(
    file: &Blend<'_>,
    mesh: &mut Mesh,
    object: &Object,
    slots: &[Id],
    skin: Option<Vec<[f32; 3]>>,
    remaining: &mut usize,
) -> Result<RenderMesh> {
    if !(object.hide_viewport && object.hide_render) {
        let mut single = object
            .modifiers
            .iter()
            .filter(|m| modifier_visible(file, m) && m.kind != "COLLISION")
            .peekable();
        if let Some(&m) = single.peek()
            && m.kind == "PARTICLE_SYSTEM"
            && single.clone().count() == 1
            && particle_geometry::is_path_hair(file, m.old)
            && let Some(raw) = file.get(m.old)
        {
            return particle_geometry::lower(raw, object, mesh, slots, remaining);
        }
    }
    lower_with_cage(file, mesh, object, slots, skin, remaining, None)
}

pub(super) fn lower_with_cage(
    file: &Blend<'_>,
    mesh: &mut Mesh,
    object: &Object,
    slots: &[Id],
    skin: Option<Vec<[f32; 3]>>,
    remaining: &mut usize,
    evaluated_cage: Option<&mut Option<Mesh>>,
) -> Result<RenderMesh> {
    let objects = [];
    let skins = std::collections::HashMap::new();
    let worlds = std::collections::HashMap::new();
    let poses = std::collections::HashMap::new();
    let nodes = NodesContext::new(&objects, &skins, &worlds, &poses);
    lower_in_with_cage(
        file,
        mesh,
        object,
        slots,
        skin,
        remaining,
        &nodes,
        evaluated_cage,
    )
}

pub(super) fn lower_in(
    file: &Blend<'_>,
    mesh: &mut Mesh,
    object: &Object,
    slots: &[Id],
    skin: Option<Vec<[f32; 3]>>,
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
) -> Result<RenderMesh> {
    lower_in_with_cage(file, mesh, object, slots, skin, remaining, nodes, None)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn lower_in_with_cage(
    file: &Blend<'_>,
    mesh: &mut Mesh,
    object: &Object,
    slots: &[Id],
    skin: Option<Vec<[f32; 3]>>,
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
    mut evaluated_cage: Option<&mut Option<Mesh>>,
) -> Result<RenderMesh> {
    let mut warnings = Vec::new();
    let result = lower_stack(
        file, CageInput::Mutable(mesh), object, slots, skin, remaining, nodes,
        StackEnd::Render, evaluated_cage.as_deref_mut(), &mut warnings, false,
    ).map(StackResult::render);
    if let Some(mesh) = evaluated_cage.and_then(Option::as_mut) {
        let _ = stack_geometry::cage_edges(mesh);
    }
    result
}

#[allow(dead_code)]
#[allow(clippy::too_many_arguments)]
pub(super) fn lower_in_with_cage_warnings(
    file: &Blend<'_>,
    mesh: &mut Mesh,
    object: &Object,
    slots: &[Id],
    skin: Option<Vec<[f32; 3]>>,
    remaining: &mut usize,
    nodes: &NodesContext<'_>,
    evaluated_cage: Option<&mut Option<std::sync::Arc<Mesh>>>,
    warnings: &mut Vec<String>,
) -> Result<std::sync::Arc<RenderMesh>> {
    use std::sync::Arc;
    if let Some(cage_out) = evaluated_cage {
        let return_hit = |(mut render, cage): (Arc<RenderMesh>, Arc<Mesh>),
                          out: &mut Option<Arc<Mesh>>| {
            *out = Some(cage);
            if render.slots != slots {
                Arc::make_mut(&mut render).slots = slots.to_vec();
            }
            render
        };
        let reuse = |cache: &evaluated_geometry_cache::GeometryCache, key, remaining: &mut usize,
                     warnings: &mut Vec<String>| -> Result<Option<(Arc<RenderMesh>, Arc<Mesh>)>> {
            if let Some(hit) = cache.get(key, remaining, warnings) {
                return Ok(Some(hit));
            }
            let Some((cage, conversion, cost)) = cache.prepared_polygon(key) else { return Ok(None) };
            let Some(budget) = remaining.checked_sub(cost) else { return Ok(None) };
            let mut render = Arc::new(match conversion {
                CageRender::Plain => geometry::lower(&cage, slots.to_vec())?,
                CageRender::FlatCaps => lower_cage(&cage, slots)?,
            });
            *remaining = budget;
            cache.insert(key, &mut render, &cage, cost, &[]);
            Ok(Some((render, cage)))
        };
        let cache_key = nodes.geometry_cache.filter(|_| skin.is_none()).and_then(|cache| {
            evaluated_geometry_cache::key(file, Some(mesh), object, slots).map(|key| (cache, key))
        });
        if let Some((cache, revision)) = cache_key {
            if let Some(hit) = reuse(cache, revision, remaining, warnings)? {
                return Ok(return_hit(hit, cage_out));
            }
            let diagnostic = evaluated_geometry_cache::diagnostic_key(revision, &object.name, *remaining);
            if let Some(hit) = cache.get(diagnostic, remaining, warnings) {
                return Ok(return_hit(hit, cage_out));
            }
        }
        let content = cache_key.and_then(|(cache, _)| {
            evaluated_geometry_cache::content_key(file, mesh, object, slots)
                .map(|key| (cache, key))
        });
        let _flight = content.map(|(cache, key)| cache.reserve(key));
        let initial_budget = *remaining;
        let partial_content = content.map(|(_, key)| {
            evaluated_geometry_cache::diagnostic_content_key(key, object, mesh, initial_budget)
        });
        if let (Some((cache, revision)), Some((_, key))) = (cache_key, content) {
            if let Some(hit) = reuse(cache, key, remaining, warnings)? {
                cache.alias(revision, key, object.old);
                return Ok(return_hit(hit, cage_out));
            }
            if let Some((partial, hit)) = partial_content.and_then(|key| {
                cache.get(key, remaining, warnings).map(|hit| (key, hit))
            }) {
                let diagnostic = evaluated_geometry_cache::diagnostic_key(revision, &object.name, initial_budget);
                cache.alias(diagnostic, partial, object.old);
                return Ok(return_hit(hit, cage_out));
            }
        }
        let initial_warnings = warnings.len();
        let mut cage = None;
        let mut result = Arc::new(lower_stack(
            file, CageInput::Mutable(mesh), object, slots, skin, remaining, nodes,
            StackEnd::Render, Some(&mut cage), warnings, true,
        )?.render());
        *cage_out = cage.map(Arc::new);
        if let Some((cache, revision)) = cache_key && let Some(cage) = cage_out {
            let diagnostics = &warnings[initial_warnings..];
            let (key, alias) = if diagnostics.is_empty() {
                (content.map_or(revision, |(_, key)| key), revision)
            } else {
                let diagnostic = evaluated_geometry_cache::diagnostic_key(revision, &object.name, initial_budget);
                (partial_content.unwrap_or(diagnostic), diagnostic)
            };
            cache.insert(key, &mut result, cage, initial_budget - *remaining, diagnostics);
            cache.alias(alias, key, object.old);
        }
        return Ok(result);
    }
    lower_stack(
        file, CageInput::Mutable(mesh), object, slots, skin, remaining, nodes,
        StackEnd::Render, None, warnings, true,
    ).map(|result| Arc::new(result.render()))
}

pub(super) fn polygon_cage(
    file: &Blend<'_>, mesh: Arc<Mesh>, object: &Object, slots: &[Id],
    skin: Option<Vec<[f32; 3]>>, remaining: &mut usize, nodes: &NodesContext<'_>,
    warnings: &mut Vec<String>,
) -> Result<(Arc<Mesh>, Option<CageRender>)> {
    let StackResult::Mesh(mut mesh, conversion) = lower_stack(
        file, CageInput::Shared(mesh), object, slots, skin, remaining, nodes,
        StackEnd::Cage { charge_base: true }, None, warnings, true,
    )? else {
        anyhow::bail!("the modifiers leave no polygon mesh");
    };
    let conversion = reusable_polygon_conversion(&mesh, conversion);
    mesh.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT);
    Ok((Arc::new(mesh), conversion))
}

pub(super) fn subdivision_polygon(
    file: &Blend<'_>, mesh: &Mesh, owner: &Object, slots: &[Id], remaining: &mut usize,
    nodes: &NodesContext, warnings: &mut Vec<String>,
    cache_key: Option<(&evaluated_geometry_cache::GeometryCache, evaluated_geometry_cache::Key)>,
) -> Result<Arc<Mesh>> {
    let content = cache_key.and_then(|(cache, _)| {
        evaluated_geometry_cache::content_key(file, mesh, owner, slots).map(|key| (cache, key))
    });
    let _flight = content.map(|(cache, key)| cache.reserve(key));
    if let (Some((cache, revision)), Some((_, key))) = (cache_key, content)
        && let Some(cage) = cache.polygon(key, Some(remaining))
    {
        cache.alias(revision, key, owner.old);
        return Ok(cage);
    }

    ensure!(!(owner.hide_viewport && owner.hide_render), "disabled mesh uses the shared authored binding");
    let initial = *remaining;
    let warnings_before = warnings.len();
    let active = owner.modifiers.iter()
        .filter(|m| modifier_visible(file, m) && !skip_in_stack(&m.kind));
    let StackResult::Mesh(mut cage, conversion) = run_stack(
        file, owner, mesh, active, slots, remaining, nodes, StackEnd::Cage { charge_base: true },
        None, warnings, true,
    )? else {
        unreachable!("local subdivision produces a polygon cage");
    };
    let conversion = reusable_polygon_conversion(&cage, conversion)
        .filter(|_| evaluated_geometry_cache::mode_independent(file, owner));
    cage.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT);
    let cage = Arc::new(cage);

    if let Some((cache, revision)) = cache_key
        && warnings.len() == warnings_before
    {
        let key = content.map_or(revision, |(_, key)| key);
        cache.insert_polygon(key, &cage, initial - *remaining, conversion);
        cache.alias(revision, key, owner.old);
    }
    Ok(cage)
}

/// Whether an armature modifier leaves every vertex where it is: it has no armature, or no bone
/// of it reaches the mesh through a vertex group or an envelope.
fn armature_moves_nothing(
    file: &Blend<'_>,
    mesh: &Mesh,
    modifier: &ba_blend::scene::ModifierSummary,
) -> bool {
    fn reaches(bone: ba_blend::Value<'_>, groups: Option<&[String]>) -> bool {
        groups.is_none_or(|groups| groups.iter().any(|group| group == bone.string("name")))
            || bone.list("childbase").any(|child| reaches(child, groups))
    }
    let Some(target) = modifier.target else {
        return true;
    };
    let (Some(record), Some(armature)) = (
        file.get(modifier.old),
        file.get(target).and_then(|target| target.follow("data")),
    ) else {
        return false;
    };
    let by = record.int("deformflag");
    armature.ty() == "bArmature"
        && (by & 3 == 0
            || !armature
                .list("bonebase")
                .any(|bone| reaches(bone, (by & 2 == 0).then_some(&mesh.vertex_groups))))
}

enum CageInput<'a> {
    Mutable(&'a mut Mesh),
    Shared(Arc<Mesh>),
}

impl std::ops::Deref for CageInput<'_> {
    type Target = Mesh;

    fn deref(&self) -> &Mesh {
        match self {
            Self::Mutable(mesh) => mesh,
            Self::Shared(mesh) => mesh,
        }
    }
}

#[allow(clippy::too_many_arguments)]
fn lower_stack(
    file: &Blend<'_>,
    mesh: CageInput<'_>,
    object: &Object,
    slots: &[Id],
    skin: Option<Vec<[f32; 3]>>,
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
    end: StackEnd,
    evaluated_cage: Option<&mut Option<Mesh>>,
    warnings: &mut Vec<String>,
    partial_on_unsupported: bool,
) -> Result<StackResult> {
    // Fully disabled objects stay available as authored cages for
    // round-tripping. They have no active viewport or render stack.
    ensure!(
        !(object.hide_viewport && object.hide_render),
        "disabled mesh uses the shared authored binding"
    );
    // Collision publishes a physics dependency; it never deforms the
    // polygon stream consumed by the next modifier.
    let mut single = object
        .modifiers
        .iter()
        .filter(|m| modifier_visible(file, m) && m.kind != "COLLISION")
        .peekable();
    if let Some(&m) = single.peek()
        && m.kind == "PARTICLE_SYSTEM"
        && single.clone().count() == 1
        && particle_geometry::is_path_hair(file, m.old)
    {
        let raw = file.get(m.old).context("missing particle modifier")?;
        let instanced = raw
            .follow("psys")
            .and_then(|s| s.follow("part"))
            .is_some_and(|p| {
                !(p.int("type") == 2 && p.int("ren_as") == 6) && matches!(p.int("ren_as"), 7 | 8)
            });
        if instanced {
            return particle_geometry::lower(raw, object, &mesh, slots, remaining).map(StackResult::Render);
        }
    }
    // A particle system modifier records the emitter at its stack position
    // and leaves the mesh untouched (MOD_particlesystem.cc, deform_verts).
    let mut active_modifiers: Vec<_> = object
        .modifiers
        .iter()
        .filter(|m| modifier_visible(&file, m) && !skip_in_stack(&m.kind))
        .collect();
    if partial_on_unsupported
        && skin.is_none()
        && active_modifiers
            .first()
            .is_some_and(|m| m.kind == "ARMATURE")
    {
        let skipped = active_modifiers.remove(0);
        if !armature_moves_nothing(file, &mesh, skipped) {
            warnings.push(format!(
                "Object '{}': unsupported modifier '{}' (ARMATURE): unsupported armature settings (e.g. bone envelopes)",
                object.name, skipped.name
            ));
        }
    }
    let mut active = active_modifiers.into_iter().peekable();
    let armature = skin.is_some() && active.peek().is_some_and(|m| m.kind == "ARMATURE");
    let full_cache = active
        .peek()
        .is_some_and(|m| m.kind == "MESH_SEQUENCE_CACHE")
        .then(|| {
            nodes
                .cache_meshes
                .and_then(|map| map.get(&object.old))
                .map(|staged| &staged.mesh)
        })
        .flatten();
    let mut cached = full_cache.is_none()
        && active
            .peek()
            .is_some_and(|m| cache_geometry::is_cache_modifier(&m.kind));
    if cached && skin.is_none() && partial_on_unsupported {
        if let Some(skipped) = active.next() {
            warnings.push(format!(
                "Object '{}': unsupported modifier '{}' ({}): unresolved saved cache",
                object.name, skipped.name, skipped.kind
            ));
        }
        cached = false;
    }
    if armature || cached || full_cache.is_some() {
        active.next();
    }
    if armature {
        // The skin already went through the lattices that follow the rig.
        for _ in lattice_geometry::following(file, object) {
            active.next();
        }
    }
    // A full mesh-sequence cache (e.g. USD) can change vertex and face topology
    // on every frame; run any remaining modifiers on top of the cached frame mesh.
    if let Some(cached_mesh) = full_cache {
        let mut working = cached_mesh.clone();
        working.old = mesh.old;
        working.name = mesh.name.clone();
        // Preserve a secondary UV map selected by `shader_attributes.rs`.
        if mesh.uvs.len() == working.corner_verts.len()
            && working
                .uv_maps
                .iter()
                .any(|u| std::sync::Arc::ptr_eq(&u.values, &mesh.uvs))
        {
            working.uvs = std::sync::Arc::clone(&mesh.uvs);
        }
        // Preserve any staged custom attributes that `shader_attributes.rs`
        // attached to `mesh.colors` (prefix `.ba_stage.`).
        for staged_attr in &mesh.colors {
            if staged_attr.name.starts_with(".ba_stage.")
                && !working.colors.iter().any(|c| c.name == staged_attr.name)
            {
                working.colors.push(staged_attr.clone());
            }
        }
        let mut cage_slot = None;
        let out = run_stack(
            file,
            object,
            &working,
            active,
            slots,
            remaining,
            nodes,
            end,
            Some(&mut cage_slot),
            warnings,
            partial_on_unsupported,
        );
        if let Some(target_cage) = evaluated_cage {
            *target_cage = cage_slot.or(Some(working));
        }
        out
    } else if armature || cached {
        let positions = skin.context("unresolved armature or saved cache")?;
        ensure!(
            positions.len() == mesh.positions.len(),
            "skin vertex count mismatch"
        );
        let mut active = active;
        match mesh {
            CageInput::Mutable(mesh) => {
                let old_positions = std::mem::replace(&mut mesh.positions, positions);
                let normals = std::mem::take(&mut mesh.normals);
                let custom = mesh.custom_normals.take();
                let result = run_stack(
                    file, object, mesh, active, slots, remaining, nodes, end,
                    evaluated_cage, warnings, partial_on_unsupported,
                );
                mesh.custom_normals = custom;
                mesh.normals = normals;
                mesh.positions = old_positions;
                result
            }
            CageInput::Shared(mesh) => {
                let mesh = mesh.with_deformed_positions(positions);
                if matches!(end, StackEnd::Cage { .. }) && active.peek().is_none() {
                    charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?;
                    return Ok(StackResult::Mesh(mesh, None));
                }
                run_stack(
                    file, object, &mesh, active, slots, remaining, nodes, end,
                    evaluated_cage, warnings, partial_on_unsupported,
                )
            }
        }
    } else {
        run_stack(
            file,
            object,
            &mesh,
            active,
            slots,
            remaining,
            nodes,
            end,
            evaluated_cage,
            warnings,
            partial_on_unsupported,
        )
    }
}

#[derive(Clone, Copy)]
pub(super) enum CageRender {
    Plain,
    FlatCaps,
}

fn reusable_polygon_conversion(mesh: &Mesh, conversion: Option<CageRender>) -> Option<CageRender> {
    // RNA reads the raw cage until an edge column is requested. The only
    // difference from the renderer's input is the removed internal point map.
    conversion.filter(|_| mesh.colors.iter().all(|c| c.name != stack_ops::ORIGINAL_POINT))
}

enum StackResult {
    Render(RenderMesh),
    Mesh(Mesh, Option<CageRender>),
}

impl StackResult {
    fn render(self) -> RenderMesh {
        match self {
            Self::Render(mesh) => mesh,
            Self::Mesh(..) => unreachable!("render stack has a render mesh"),
        }
    }
}

#[derive(Clone, Copy)]
enum StackEnd {
    Render,
    Cage { charge_base: bool },
    Before(u64),
}

/// Evaluate just the named modifier on the object's authored polygon cage.
///
/// Apply ignores the viewport toggle and does not bake earlier stages of the
/// retained stack. The result may be empty, loose, or surface geometry.
pub(crate) fn apply_modifier_cage(
    file: &Blend<'_>,
    object_old: u64,
    modifier_old: u64,
    source: &Mesh,
) -> Result<Mesh> {
    modifier_cage(file, object_old, modifier_old, false, true, Some(source))
}

/// [`apply_modifier_cage`] for an armature, which only moves points: `mesh`
/// needs just the stored positions, vertex groups and weights.
pub(crate) fn apply_armature_positions(
    file: &Blend<'_>,
    object_old: u64,
    modifier_old: u64,
    mesh: &Mesh,
) -> Result<Vec<[f32; 3]>> {
    let file = file.clone_shared().with_root_bound(None)
        .with_evaluation(ba_blend::scene::InstanceMode::Viewport);
    let mut objects: Vec<_> = file.objects().collect();
    let frame = nodes_mesh::saved_frame(&file)?;
    super::animation::sample(&file, &mut objects, frame);
    let object = objects.iter().find(|o| o.old == object_old).context("missing modifier owner")?;
    let modifier = object.modifiers.iter().find(|m| m.old == modifier_old).context("modifier is not on the owner")?;
    ensure!(modifier.kind == "ARMATURE", "not an armature modifier");
    let points = mesh.positions.len();
    ensure!(mesh.weights.len() == points, "missing generated armature weights");
    ensure!(
        super::rigs::generated_skin_cost(&file, object)?.saturating_add(points) <= 64_000_000,
        "skin exceeds the application budget"
    );
    let worlds = objects.iter().map(|o| (o.old, glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let sample = super::rigs::evaluate_poses(&file, std::path::Path::new("."), &objects, frame);
    let nodes = NodesContext::new(&objects, &sample.skins, &worlds, &sample.poses);
    super::rigs::skin_generated(&file, object, modifier, mesh, None, &nodes, false)
}

pub(crate) fn decimate_face_count(file: &Blend<'_>, object_old: u64, modifier_old: u64) -> Result<usize> {
    Ok(modifier_cage(file, object_old, modifier_old, true, true, None)?.face_count())
}

pub(crate) fn mesh_before_modifier(file: &Blend<'_>, object_old: u64, modifier_old: u64) -> Result<Mesh> {
    modifier_cage(file, object_old, modifier_old, true, false, None)
}

fn modifier_cage(
    file: &Blend<'_>,
    object_old: u64,
    modifier_old: u64,
    include_prefix: bool,
    include_modifier: bool,
    source: Option<&Mesh>,
) -> Result<Mesh> {
    let file = file.clone_shared().with_root_bound(None)
        .with_evaluation(ba_blend::scene::InstanceMode::Viewport);
    let frame = nodes_mesh::saved_frame(&file)?;
    let local = if !include_prefix && include_modifier && source.is_some()
        && file.get(object_old).is_some_and(|raw| {
            raw.ptr("adt") == 0 || ba_anim::action::anim_data(raw).is_some_and(|data| {
                data.tracks.is_empty() && raw.follow("adt").is_some_and(|a| a.ptr("drivers.first") == 0)
                    && file.action(data.action).is_some_and(|action| action.all_fcurves().all(|curve| {
                        crate::dom::eval::is_transform_animation_path(curve.path())
                    }))
            })
        })
    {
        file.object(object_old).filter(|object| object.modifiers.iter().any(|modifier| {
            modifier.old == modifier_old && evaluated_geometry_cache::independent(&file, modifier)
        })).map(|mut object| {
            super::animation::sample(&file, std::slice::from_mut(&mut object), frame);
            object
        })
    } else {
        None
    };
    let mut all_objects;
    let objects = if let Some(object) = &local {
        std::slice::from_ref(object)
    } else {
        all_objects = file.objects().collect::<Vec<_>>();
        super::animation::sample(&file, &mut all_objects, frame);
        &all_objects
    };
    let object = objects.iter().find(|o| o.old == object_old).context("missing modifier owner")?;
    let modifier = object.modifiers.iter().find(|m| m.old == modifier_old).context("modifier is not on the owner")?;
    ensure!(!skip_in_stack(&modifier.kind), "modifier is not a mesh operation");
    let mut decoded;
    let source = if let Some(source) = source {
        source
    } else {
        decoded = file.mesh(object.data)?;
        if include_prefix && file.get(decoded.old).is_some_and(|v| v.ptr("key") != 0) {
            decoded.positions = super::shapes::positions_for_object(&file, object_old, &decoded, frame)?;
            decoded.normals.clear();
            decoded.custom_normals = None;
        }
        &decoded
    };
    let worlds = objects.iter().map(|o| (o.old, glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let active = object.modifiers.iter().take_while(|m| m.old != modifier_old)
        .filter(|m| include_prefix && modifier_visible(&file, m) && !skip_in_stack(&m.kind))
        .chain(include_modifier.then_some(modifier));
    let sample = if active.clone().any(|m| matches!(m.kind.as_str(), "ARMATURE" | "HOOK" | "LATTICE" | "UV_WARP")) {
        super::rigs::evaluate_pose(&file, std::path::Path::new("."), objects, frame)
    } else {
        super::rigs::Sample::default()
    };
    let nodes = NodesContext::new(objects, &sample.skins, &worlds, &sample.poses);
    let slots = vec![[0; 16]; object.material_slots.len().max(1)];
    let mut warnings = Vec::new();
    nodes.active.borrow_mut().push(object.old);
    match run_stack(
        &file, object, source, active, &slots, &mut 64_000_000,
        &nodes, StackEnd::Cage { charge_base: false }, None, &mut warnings, false,
    )? {
        StackResult::Mesh(mut mesh, _) => {
            ensure!(warnings.is_empty(), "modifier application warning: {}", warnings.join("; "));
            stack_geometry::edges(&mut mesh)?;
            mesh.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT);
            Ok(mesh)
        }
        StackResult::Render(_) => unreachable!("polygon-only evaluation"),
    }
}

pub(super) fn skip_in_stack(kind: &str) -> bool {
    matches!(kind, "COLLISION" | "PARTICLE_SYSTEM")
}

#[allow(clippy::too_many_arguments)]
pub(super) fn particle_instances(
    file: &Blend<'_>,
    dir: &std::path::Path,
    scene: &mut ba_scene_graph::Scene,
    key: &impl Fn(&[u8], u64) -> Id,
    objects: &[Object],
    remaining: &mut usize,
    dupli_order: &mut std::collections::HashMap<u64, Vec<Id>>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    particle_geometry::instances(file, dir, scene, key, objects, remaining, dupli_order, warnings)
}

/// Evaluate the emitter mesh at the particle system modifier's position.
pub(super) fn emitter_mesh(
    file: &Blend<'_>,
    source: &Mesh,
    object: &Object,
    modifier_old: u64,
    remaining: &mut usize,
) -> Result<Mesh> {
    let mut active = object
        .modifiers
        .iter()
        .filter(|m| {
            m.show_render
                && m.kind != "COLLISION"
                && (m.old == modifier_old || m.kind != "PARTICLE_SYSTEM")
        })
        .peekable();
    ensure!(
        !active
            .peek()
            .is_some_and(|m| matches!(m.kind.as_str(), "ARMATURE")
                || cache_geometry::is_cache_modifier(&m.kind)),
        "unsupported particle emitter skin"
    );
    let objects = [];
    let skins = std::collections::HashMap::new();
    let worlds = std::collections::HashMap::new();
    let poses = std::collections::HashMap::new();
    let nodes = NodesContext::new(&objects, &skins, &worlds, &poses);
    let mut warnings = Vec::new();
    match run_stack(
        file,
        object,
        source,
        active,
        &[],
        remaining,
        &nodes,
        StackEnd::Before(modifier_old),
        None,
        &mut warnings,
        false,
    )? {
        StackResult::Mesh(mesh, _) => Ok(mesh),
        StackResult::Render(_) => anyhow::bail!("particle modifier not in stack"),
    }
}

pub(in crate::blend_bridge) fn hair_emitter_pair(
    file: &Blend<'_>,
    source: &Mesh,
    object: &Object,
    modifier_old: u64,
    use_modifier_stack: bool,
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
) -> Result<(Mesh, bool)> {
    let is_deform_only = |kind: &str| {
        matches!(
            kind,
            "ARMATURE"
                | "MESH_DEFORM"
                | "LATTICE"
                | "WARP"
                | "CAST"
                | "SMOOTH"
                | "SIMPLE_DEFORM"
                | "WAVE"
                | "CURVE"
                | "CORRECTIVE_SMOOTH"
                | "SHRINKWRAP"
                | "DATA_TRANSFER"
                | "VERTEX_WEIGHT_MIX"
                | "VERTEX_WEIGHT_EDIT"
                | "VERTEX_WEIGHT_PROXIMITY"
                | "HOOK"
        ) || cache_geometry::is_cache_modifier(kind)
    };
    let prefix: Vec<_> = object
        .modifiers
        .iter()
        .take_while(|m| m.old != modifier_old)
        .filter(|m| modifier_visible(&file, m) && !skip_in_stack(&m.kind))
        .filter(|m| use_modifier_stack || is_deform_only(&m.kind))
        .collect();
    if prefix.is_empty() {
        return Ok((source.clone(), true));
    }
    let skin = nodes.skins.get(&object.old).cloned();
    let mut working = source.clone();
    let first_arm = skin.is_some() && prefix.first().is_some_and(|m| m.kind == "ARMATURE");
    let first_cache = skin.is_some()
        && prefix
            .first()
            .is_some_and(|m| cache_geometry::is_cache_modifier(&m.kind));
    let mut start_idx = 0usize;
    if first_arm || first_cache {
        let pts = skin.context("missing emitter skin")?;
        ensure!(pts.len() == working.positions.len(), "emitter skin count");
        working.positions = pts;
        working.normals.clear();
        working.custom_normals = None;
        start_idx = 1;
        if first_arm {
            let skip_lat = lattice_geometry::following(file, object).count();
            while start_idx < prefix.len()
                && start_idx <= skip_lat
                && prefix[start_idx].kind == "LATTICE"
            {
                start_idx += 1;
            }
        }
    }
    let tail = &prefix[start_idx..];
    if tail.is_empty() {
        let deformed_only = working.positions.len() == source.positions.len()
            && working.face_offsets == source.face_offsets;
        return Ok((working, deformed_only));
    }
    let sentinel = object
        .modifiers
        .iter()
        .find(|m| m.old == modifier_old)
        .context("missing hair modifier summary")?;
    let chain = tail.iter().copied().chain(std::iter::once(sentinel));
    let mut warnings = Vec::new();
    match run_stack(
        file,
        object,
        &working,
        chain,
        &[],
        remaining,
        nodes,
        StackEnd::Before(modifier_old),
        None,
        &mut warnings,
        false,
    )? {
        StackResult::Mesh(mesh, _) => {
            let deformed_only = !use_modifier_stack
                && mesh.positions.len() == source.positions.len()
                && mesh.face_offsets == source.face_offsets;
            Ok((mesh, deformed_only))
        }
        StackResult::Render(_) => anyhow::bail!("hair emitter sentinel missed"),
    }
}

pub(super) fn target_mesh(
    file: &Blend<'_>,
    object_old: u64,
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
) -> Result<Mesh> {
    ensure!(
        !nodes.active.borrow().contains(&object_old),
        "cyclic object info dependency"
    );
    if let Some(cached) = nodes.target_cache.borrow().get(&object_old).cloned() {
        return cached
            .map(|m| (*m).clone())
            .context("cached unsupported target mesh");
    }
    let result = (|| -> Result<Mesh> {
        let outside_scene;
        let object = if let Some(object) = nodes.objects.iter().find(|o| o.old == object_old) {
            object
        } else {
            outside_scene = file.object(object_old).context("missing object info target")?;
            &outside_scene
        };
        ensure!(
            object.ty == ba_blend::scene::ObjectType::Mesh,
            "unsupported object info target type"
        );
        let mut mesh = file.mesh(object.data)?;
        let skin = nodes.skins.get(&object_old).cloned();
        if skin.is_none() && file.get(mesh.old).is_some_and(|v| v.ptr("key") != 0) {
            mesh.positions = super::shapes::positions_for_object(file, object_old, &mesh, nodes_mesh::saved_frame(file)?)?;
            mesh.normals.clear();
            mesh.custom_normals = None;
        }
        if !object
            .modifiers
            .iter()
            .any(|m| modifier_visible(&file, m) && !skip_in_stack(&m.kind))
        {
            return Ok(mesh);
        }
        let slots: Vec<Id> = vec![[0u8; 16]; object.material_slots.len().max(1)];
        let mut eval_cage = None;
        nodes.active.borrow_mut().push(object_old);
        let result = lower_in_with_cage(
            file,
            &mut mesh,
            object,
            &slots,
            skin,
            remaining,
            nodes,
            Some(&mut eval_cage),
        );
        nodes.active.borrow_mut().pop();
        result?;
        eval_cage.context("target modifier stack did not produce a polygon mesh")
    })();
    match result {
        Ok(mesh) => {
            nodes
                .target_cache
                .borrow_mut()
                .insert(object_old, Some(std::sync::Arc::new(mesh.clone())));
            Ok(mesh)
        }
        Err(err) => {
            if !err
                .chain()
                .any(|cause| cause.to_string().contains("cyclic object info dependency"))
            {
                nodes.target_cache.borrow_mut().insert(object_old, None);
            }
            Err(err)
        }
    }
}

pub(super) fn target_geometry(
    file: &Blend<'_>,
    object_old: u64,
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
) -> Result<RenderMesh> {
    ensure!(
        !nodes.active.borrow().contains(&object_old),
        "cyclic object info dependency"
    );
    let outside_scene;
    let object = if let Some(object) = nodes.objects.iter().find(|o| o.old == object_old) {
        object
    } else {
        outside_scene = file.object(object_old).context("missing object info target")?;
        &outside_scene
    };
    ensure!(
        object.ty == ba_blend::scene::ObjectType::Mesh,
        "unsupported object info target type"
    );
    let mut mesh = file.mesh(object.data)?;
    let skin = nodes.skins.get(&object_old).cloned();
    if skin.is_none() && file.get(mesh.old).is_some_and(|v| v.ptr("key") != 0) {
        mesh.positions = super::shapes::positions_for_object(file, object_old, &mesh, nodes_mesh::saved_frame(file)?)?;
        mesh.normals.clear();
        mesh.custom_normals = None;
    }
    let slots: Vec<Id> = vec![[0u8; 16]; object.material_slots.len().max(1)];
    nodes.active.borrow_mut().push(object_old);
    let result = lower_in(file, &mut mesh, object, &slots, skin, remaining, nodes);
    nodes.active.borrow_mut().pop();
    result
}

// Flush polygon operations only when the next stage needs a full Mesh
// domain. The original cage stays borrowed; a failed stage discards the
// whole replacement rather than publishing a partially evaluated stack.
enum StepFlow {
    Continue,
    Return(Box<StackResult>),
}

#[allow(clippy::too_many_arguments)]
fn run_stack<'a>(
    file: &Blend<'_>,
    object: &Object,
    source: &Mesh,
    active: impl Iterator<Item = &'a ba_blend::scene::ModifierSummary>,
    slots: &[Id],
    remaining: &mut usize,
    nodes: &nodes_mesh::NodesContext,
    end: StackEnd,
    mut evaluated_cage: Option<&mut Option<Mesh>>,
    warnings: &mut Vec<String>,
    partial_on_unsupported: bool,
) -> Result<StackResult> {
    let active: Vec<_> = active.collect();
    let has_nodes = active.iter().any(|m| m.kind == "NODES");
    let has_bevel = active.iter().any(|m| m.kind == "BEVEL");
    let mut enriched_source: Option<Mesh> = None;
    let has_polygon_kernel = active.iter().any(|m| stack_ops::lookup(&m.kind).is_some());
    if (has_nodes || has_polygon_kernel)
        && !has_bevel
        && source.old != 0
        && !source.colors.iter().any(|c| c.name.starts_with(".ba_p"))
        && let Ok((gattrs, _)) = file.generic_attributes(source)
    {
        let mut extra_cols = Vec::new();
        for ga in gattrs {
            if !has_polygon_kernel && (ga.name.starts_with('.') || ga.domain != ba_blend::mesh::MeshDomain::Point) {
                continue;
            }
            let domain = ga.domain;
            let size = match domain {
                ba_blend::mesh::MeshDomain::Point => source.positions.len(),
                ba_blend::mesh::MeshDomain::Edge => source.edges.len(),
                ba_blend::mesh::MeshDomain::Face => source.face_count(),
                ba_blend::mesh::MeshDomain::Corner => source.corner_verts.len(),
                ba_blend::mesh::MeshDomain::Other => continue,
            };
            match ga.values {
                ba_blend::mesh::AttributeValues::Float(f) if f.len() == size => {
                    extra_cols.push(ba_blend::mesh::ColorAttribute {
                        name: format!(".ba_pf.{}", ga.name),
                        domain,
                        values: f.iter().map(|&v| [v, 0.0, 0.0, 1.0]).collect(),
                    });
                    if !source.colors.iter().any(|c| c.name == ga.name) {
                        extra_cols.push(ba_blend::mesh::ColorAttribute {
                            name: ga.name,
                            domain,
                            values: f.into_iter().map(|v| [v, v, v, 1.0]).collect(),
                        });
                    }
                }
                ba_blend::mesh::AttributeValues::Vector(v) if v.len() == size => {
                    extra_cols.push(ba_blend::mesh::ColorAttribute {
                        name: format!(".ba_pv.{}", ga.name),
                        domain,
                        values: v.iter().map(|&[x, y, z]| [x, y, z, 1.0]).collect(),
                    });
                    if !source.colors.iter().any(|c| c.name == ga.name) {
                        extra_cols.push(ba_blend::mesh::ColorAttribute {
                            name: ga.name,
                            domain,
                            values: v.into_iter().map(|[x, y, z]| [x, y, z, 1.0]).collect(),
                        });
                    }
                }
                ba_blend::mesh::AttributeValues::Bool(values) if values.len() == size => {
                    extra_cols.push(ba_blend::mesh::ColorAttribute {
                        name: format!(".ba_pb.{}", ga.name),
                        domain,
                        values: values.into_iter().map(|v| [if v { 1. } else { 0. }, 0., 0., 1.]).collect(),
                    });
                }
                ba_blend::mesh::AttributeValues::Int(values) if values.len() == size => {
                    extra_cols.push(ba_blend::mesh::ColorAttribute {
                        name: format!(".ba_pi.{}", ga.name),
                        domain,
                        values: values.into_iter().map(|v| [f32::from_bits(v as u32), 0., 0., 1.]).collect(),
                    });
                }
                _ => {}
            }
        }
        if !extra_cols.is_empty() {
            let mut cloned = source.clone();
            cloned.colors.extend(extra_cols);
            enriched_source = Some(cloned);
        }
    }
    if active.iter().skip(1).any(|m| {
        m.kind == "HOOK" && file.get(m.old).is_some_and(|v| v.ptr("indexar") != 0)
    }) {
        let carrier = ba_blend::mesh::ColorAttribute {
            name: stack_ops::ORIGINAL_POINT.into(),
            domain: ba_blend::mesh::MeshDomain::Point,
            values: (0..source.positions.len()).map(stack_ops::original_point).collect(),
        };
        enriched_source.get_or_insert_with(|| source.clone()).colors.push(carrier);
    }
    let source = enriched_source.as_ref().unwrap_or(source);
    let mut current: Option<Mesh> = None;
    // Attributes of `current` while it is the result of a node graph.
    let mut carry: Option<mesh_nodes::Geo> = None;
    // MOD_bevel clamps its material to the object's own slots, the first
    // of the resolved table; `bind` may have appended more.
    let own_slots = file
        .get(object.old)
        .and_then(|value| usize::try_from(value.int("totcol")).ok())
        .filter(|&count| count <= object.material_slots.len());
    // True while `current` is what the general bevel just returned for the
    // authored mesh itself.
    let mut beveled = false;
    let mut masked_current = false;
    let mut ordered_current = false;
    let mut prev_deform_cos: Option<Vec<[f32; 3]>> = None;
    let mut face_strength: Option<Vec<i32>> = None;
    let mut stack = Vec::new();
    let last_bevel = active.iter().rposition(|m| m.kind == "BEVEL");
    let mut active = active.into_iter().enumerate().peekable();
    while let Some((index, m)) = active.next() {
        if matches!(end, StackEnd::Before(old) if old == m.old) {
            let mesh = if stack.is_empty() {
                current.take().unwrap_or_else(|| source.clone())
            } else {
                evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?
            };
            return Ok(StackResult::Mesh(mesh, None));
        }
        let saved_carry = if partial_on_unsupported { carry.clone() } else { None };
        let saved_beveled = beveled;
        let saved_masked = masked_current;
        let saved_ordered = ordered_current;
        let saved_prev_deform = if partial_on_unsupported {
            prev_deform_cos.clone()
        } else {
            None
        };
        let saved_face_strength = if partial_on_unsupported {
            face_strength.clone()
        } else {
            None
        };
        let prior_stack_len = stack.len();
        let mut flushed_this_step = false;
        let step_result = (|| -> Result<StepFlow> {
        let carried = carry.take();
        let after_bevel = std::mem::take(&mut beveled);
        let after_mask = std::mem::take(&mut masked_current);
        let mut after_ordered = std::mem::take(&mut ordered_current);
        let prev_cos = if m.kind == "ARMATURE" {
            prev_deform_cos.take()
        } else {
            prev_deform_cos = None;
            None
        };
        // The general bevel follows Blender's bmesh_bevel.cc. It prefers the
        // authored mesh or an ordered replay of pending steps; when an earlier
        // modifier already produced `current`, it also runs on `current` (with
        // edges reconstructed if needed) so hardened normals, vertex bevels,
        // miters, vertex-group limits and face-strength modes work anywhere in
        // a modifier stack. MOD_bevel clamps the material to the object's own
        // slots.
        if m.kind == "BEVEL"
            && let Some(raw) = file.get(m.old)
            && let Some(own) = own_slots
            && let Some((mut params, mut extra)) = bm_bevel::Params::decode_with_extra(raw, own)
            && (params.limit != bm_bevel::Limit::Weight
                || extra.use_vgroup
                || (stack.is_empty()
                    && current.as_ref().is_none_or(|c| {
                        c.edges.len() == source.edges.len()
                            && c.positions.len() == source.positions.len()
                    })))
        {
            let from_authored = current.is_none();
            let mut selected = if from_authored {
                match file.selected_faces(source) {
                    Ok(Some(flags)) if flags.contains(&false) => Some(Some(flags)),
                    Ok(_) => Some(None),
                    Err(_) => None,
                }
            } else {
                Some(None)
            };
            let mut generated = None;
            if from_authored && !stack.is_empty() {
                if source.uv_maps.len() <= 1
                    && source.float2_attributes.len() == source.uv_maps.len()
                    && source.colors.is_empty()
                    && source.custom_normals.is_none()
                    && let Some(selected) = selected.as_mut()
                {
                    generated =
                        evaluate_ordered(source, &stack, remaining, selected.as_mut()).ok();
                }
                if generated.is_none()
                    && (extra.harden_normals
                        || extra.affect_vertices
                        || extra.use_vgroup
                        || extra.face_str_mode != 0
                        || params.miter_outer != bm_bevel::Miter::Sharp
                        || params.miter_inner != bm_bevel::Miter::Sharp)
                    && let Ok(mut flushed) = evaluate(source, &stack, remaining)
                    && stack_geometry::edges(&mut flushed).is_ok()
                {
                    selected = Some(None);
                    generated = Some(flushed);
                }
            } else if !from_authored {
                if !stack.is_empty() {
                    if let Some(cur) = current.as_ref()
                        && let Ok(mut flushed) = evaluate(cur, &stack, remaining)
                        && stack_geometry::edges(&mut flushed).is_ok()
                    {
                        generated = Some(flushed);
                    }
                } else if let Some(cur) = current.as_mut()
                    && cur.corner_edges.len() != cur.corner_verts.len()
                {
                    let _ = stack_geometry::edges(cur);
                }
            }
            let input = if !stack.is_empty() {
                generated.as_ref()
            } else if let Some(cur) = current.as_ref() {
                Some(cur)
            } else {
                Some(source)
            };
            let weights: Option<Option<Vec<f32>>> = if extra.use_vgroup {
                if let Some(inp) = input {
                    let grp = if extra.vgroup_name.is_empty()
                        || inp.weights.len() != inp.positions.len()
                    {
                        None
                    } else {
                        inp.vertex_groups
                            .iter()
                            .position(|g| g == &extra.vgroup_name)
                    };
                    if let Some(grp) = grp {
                        let vw = |v: usize| -> f32 {
                            let raw_w = inp.weights[v]
                                .iter()
                                .find(|&&(g, _)| g as usize == grp)
                                .map_or(0.0, |&(_, w)| w);
                            if extra.invert_vgroup {
                                1.0 - raw_w
                            } else {
                                raw_w
                            }
                        };
                        if extra.affect_vertices {
                            // MOD_bevel.cc: vertex bevel with VGROUP selects
                            // vertices with weight >= 0.5 and scales offset by
                            // that weight.
                            extra.vert_weights = Some(
                                (0..inp.positions.len())
                                    .map(|v| {
                                        let w = vw(v);
                                        if w >= 0.5 { w } else { 0.0 }
                                    })
                                    .collect(),
                            );
                            Some(None)
                        } else {
                            // MOD_bevel.cc: edge bevel with VGROUP tags an edge
                            // when both endpoints have weight >= 0.5, using the
                            // full bevel width.
                            Some(Some(
                                inp.edges
                                    .iter()
                                    .map(|&[a, b]| {
                                        if vw(a as usize) >= 0.5 && vw(b as usize) >= 0.5 {
                                            1.0
                                        } else {
                                            0.0
                                        }
                                    })
                                    .collect(),
                            ))
                        }
                    } else {
                        // Missing/empty vertex group: MOD_get_vgroup returns
                        // null so all edges/vertices are beveled.
                        params.limit = bm_bevel::Limit::None;
                        Some(None)
                    }
                } else {
                    None
                }
            } else if params.limit == bm_bevel::Limit::Weight {
                if extra.affect_vertices {
                    let attr_name = {
                        let n = raw.string("vertex_weight_name");
                        if n.is_empty() {
                            "bevel_weight_vert"
                        } else {
                            n
                        }
                    };
                    let vw = file.generic_attributes(source).ok().and_then(|(attrs, _)| {
                        attrs.into_iter().find_map(|a| {
                            if a.name == attr_name
                                && a.domain == ba_blend::mesh::MeshDomain::Point
                                && let ba_blend::mesh::AttributeValues::Float(vals) = a.values
                            {
                                Some(vals)
                            } else {
                                None
                            }
                        })
                    });
                    extra.vert_weights = vw;
                    Some(None)
                } else {
                    file.bevel_weights(source, raw.string("edge_weight_name"))
                        .ok()
                }
            } else {
                Some(None)
            };
            // The bevel does not carry custom corner normals. It may run
            // on them when harden_normals replaces them, or ahead of a
            // modifier that writes a fresh corner normal layer.
            let replaced = extra.harden_normals
                || active.peek().is_some_and(|(_, next)| {
                    (next.kind == "SUBSURF" && next.render_levels.is_some_and(|l| l > 0))
                        || next.kind == "WEIGHTED_NORMAL"
                });
            let allow_current = from_authored
                || extra.harden_normals
                || extra.affect_vertices
                || extra.use_vgroup
                || extra.face_str_mode != 0
                || params.miter_outer != bm_bevel::Miter::Sharp
                || params.miter_inner != bm_bevel::Miter::Sharp
                || params.limit == bm_bevel::Limit::Weight;
            if allow_current
                && let Some(weights) = weights
                && let Some(selected) = selected
                && let Some(input) = input
                && (replaced
                    || input.custom_normals.as_ref().is_none_or(|custom| {
                        matches!(custom, ba_blend::mesh::CustomNormals::Encoded(_, v) if v.iter().all(|n| *n == [0, 0]))
                    }))
                && (stack.is_empty()
                    || extra.harden_normals
                    || !matches!(
                        input.custom_normals,
                        Some(ba_blend::mesh::CustomNormals::Float(..))
                    ))
                && input.corner_edges.len() == input.corner_verts.len()
                && let cost = input
                    .corner_verts
                    .len()
                    .max(input.positions.len())
                    .saturating_mul(4 * (1 + params.seg))
                && charge(remaining, cost).is_ok()
                && let Some((output, out_strength)) = bm_bevel::apply_with_extra_and_strength(
                    input,
                    &params,
                    &extra,
                    weights.as_deref(),
                    selected.as_deref(),
                    face_strength.as_deref(),
                    cost,
                    remaining,
                )
            {
                face_strength = out_strength;
                current = Some(output);
                // A replay keeps the UV values but not the layer's name.
                beveled = from_authored && stack.is_empty();
                stack.clear();
                flushed_this_step = true;
                return Ok(StepFlow::Continue);
            }
        }
        if let Some(kernel) = stack_ops::lookup(&m.kind) {
            if !stack.is_empty() {
                current = Some(evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?);
                stack.clear();
                flushed_this_step = true;
                after_ordered = false;
            }
            let mesh = current.as_ref().unwrap_or(source);
            let output = kernel(file, object, m, mesh, nodes, remaining, current.is_none())?;
            if m.kind == "HOOK"
                && let Some(mut geo) = carried
                && geo.positions.len() == output.positions.len()
            {
                geo.positions.clone_from(&output.positions);
                carry = Some(geo);
            }
            ordered_current = m.kind != "HOOK" || after_ordered || current.is_none();
            current = Some(output);
            return Ok(StepFlow::Continue);
        }
        // A topology planner has no provenance for custom split fans.
        // Edge Split remaps them; Weighted Normal replaces them.
        // Subsurf drops them by design unless UseCustomNormals is set
        // (the decoder rejects that option).
        if stack.is_empty()
            && !matches!(
                m.kind.as_str(),
                "EDGE_SPLIT"
                    | "WEIGHTED_NORMAL"
                    | "DATA_TRANSFER"
                    | "SUBSURF"
                    | "MULTIRES"
                    | "BOOLEAN"
                    | "NODES"
            )
        {
            let unsupported_custom = current
                .as_ref()
                .unwrap_or(source)
                .custom_normals
                .as_ref()
                .is_some_and(|custom| {
                    !matches!(
                        custom,
                        ba_blend::mesh::CustomNormals::Encoded(_, v)
                            if v.iter().all(|n| *n == [0, 0])
                    )
                });
            if unsupported_custom {
                if partial_on_unsupported {
                    warnings.push(format!(
                        "Object '{}': modifier '{}' ({}) dropped custom split normals (unsupported custom-normal propagation)",
                        object.name, m.name, m.kind
                    ));
                    if let Some(cur) = current.as_mut() {
                        cur.custom_normals = None;
                    } else {
                        let mut dropped = source.clone();
                        dropped.custom_normals = None;
                        current = Some(dropped);
                    }
                } else {
                    anyhow::bail!("unsupported custom-normal propagation");
                }
            }
        }
        if matches!(
            m.kind.as_str(),
            "EDGE_SPLIT"
                | "SIMPLE_DEFORM"
                | "WAVE"
                | "CORRECTIVE_SMOOTH"
                | "CURVE"
                | "SMOOTH"
                | "LATTICE"
                | "MASK"
                | "WEIGHTED_NORMAL"
                | "SHRINKWRAP"
                | "DATA_TRANSFER"
                | "MESH_DEFORM"
                | "CAST"
                | "WARP"
                | "VERTEX_WEIGHT_MIX"
                | "WEIGHT_VG_MIX"
        ) {
            if !stack.is_empty() {
                let subsurf_ord = (current.is_none() || after_ordered)
                    && stack.len() == 1
                    && matches!(
                        &stack[0],
                        Step::Subdivision(Modifier::Subsurf(s), _)
                            | Step::SubdivisionUv(Modifier::Subsurf(s), _, _)
                            if !s.simple && (1..=6).contains(&s.levels)
                    );
                current = Some(evaluate(
                    current.as_ref().unwrap_or(source),
                    &stack,
                    remaining,
                )?);
                stack.clear(); flushed_this_step = true;
                after_ordered = subsurf_ord;
            }
            if m.kind == "MASK"
                && let Some(cur) = current.as_mut()
            {
                stack_geometry::edges(cur)?;
            }
            if matches!(m.kind.as_str(), "EDGE_SPLIT" | "WEIGHTED_NORMAL")
                && let Some(generated) = current.as_mut()
            {
                let raw = file.get(m.old).context("missing modifier settings")?;
                let keep_sharp = if m.kind == "EDGE_SPLIT" {
                    raw.int("flags") & 4 != 0
                } else {
                    raw.int("flag") & 1 != 0
                };
                ensure!(
                    !keep_sharp
                        || !source.sharp_edge.contains(&true)
                        || !generated.sharp_edge.is_empty(),
                    "missing generated sharp edges"
                );
                let needs_edges = m.kind == "EDGE_SPLIT"
                    || keep_sharp
                    || !raw.string("defgrp_name").is_empty();
                if needs_edges {
                    stack_geometry::edges(generated)?;
                }
            }
            let mesh = current.as_ref().unwrap_or(source);
            charge(remaining, mesh.corner_verts.len().max(mesh.positions.len()))?;
            current = Some(
                match m.kind.as_str() {
                    "CORRECTIVE_SMOOTH" => {
                        let mut output = if partial_on_unsupported {
                            current.as_ref().unwrap_or(source).clone()
                        } else {
                            current.take().unwrap_or_else(|| source.clone())
                        };
                        stack_geometry::corrective(
                            file,
                            object,
                            file.get(m.old).context("missing corrective smooth")?,
                            &mut output,
                            remaining,
                        )?;
                        Some(output)
                    }
                    "MASK" => {
                        ensure!(
                            current.is_none() || !mesh.weights.is_empty(),
                            "missing generated mask weights"
                        );
                        let mut masked =
                            mask_geometry::apply(file.get(m.old).context("missing mask")?, mesh)
                                .context("unsupported mask")?;
                        let keep_loose = active.peek().is_none_or(|(_, next)| {
                            matches!(
                                next.kind.as_str(),
                                "NODES"
                                    | "MASK"
                                    | "ARMATURE"
                                    | "LATTICE"
                                    | "SMOOTH"
                                    | "CORRECTIVE_SMOOTH"
                                    | "MESH_DEFORM"
                                    | "SHRINKWRAP"
                                    | "DATA_TRANSFER"
                                    | "CAST"
                                    | "WARP"
                                    | "CURVE"
                                    | "VERTEX_WEIGHT_MIX"
                                    | "VERTEX_WEIGHT_EDIT"
                                    | "VERTEX_WEIGHT_PROXIMITY"
                                    | "HOOK"
                                    | "SIMPLE_DEFORM"
                            )
                        });
                        if !keep_loose {
                            compact_polygon_domain(&mut masked)
                                .context("invalid mask polygon compaction")?;
                        }
                        masked_current = true;
                        Some(masked)
                    }
                    "CURVE" => curve_geometry::apply(file, object, m.old, mesh),
                    "SMOOTH" => smooth_modifier::apply(
                        file.get(m.old).context("missing smooth")?,
                        object,
                        file,
                        mesh,
                    ),
                    "LATTICE" => lattice_geometry::apply_in_stack(file, object, m.old, mesh, nodes),
                    "SHRINKWRAP" => {
                        shrinkwrap_geometry::apply(file, object, m.old, mesh, remaining, nodes)
                    }
                    "DATA_TRANSFER" => {
                        data_transfer::apply(file, object, m.old, mesh, remaining, nodes)
                    }
                    "MESH_DEFORM" => {
                        let saved_prev = mesh.positions.clone();
                        let res =
                            meshdeform_geometry::apply(file, object, m.old, mesh, remaining, nodes);
                        if res.is_some() {
                            prev_deform_cos = Some(saved_prev);
                        }
                        res
                    }
                    "CAST" => cast_geometry::apply(file, object, m.old, mesh, nodes),
                    "WARP" => warp_geometry::apply(file, object, m.old, mesh, nodes),
                    "VERTEX_WEIGHT_MIX" | "WEIGHT_VG_MIX" => {
                        weight_mix_geometry::apply(file, m.old, mesh)
                    }
                    "WEIGHTED_NORMAL" => {
                        let raw_wn = file.get(m.old).context("missing weighted normal")?;
                        let mut output = if partial_on_unsupported {
                            current.as_ref().unwrap_or(source).clone()
                        } else {
                            current.take().unwrap_or_else(|| source.clone())
                        };
                        let authored_strength = if raw_wn.int("flag") & (1 << 2) != 0
                            && face_strength
                                .as_ref()
                                .is_none_or(|s| s.len() != output.face_count())
                            && output.face_count() == source.face_count()
                        {
                            file.generic_attributes(source).ok().and_then(|(attrs, _)| {
                                attrs.into_iter().find_map(|a| {
                                    if a.name == weighted_geometry::FACE_STRENGTH_ATTR
                                        && a.domain == ba_blend::mesh::MeshDomain::Face
                                        && let ba_blend::mesh::AttributeValues::Int(vals) =
                                            a.values
                                    {
                                        Some(vals)
                                    } else {
                                        None
                                    }
                                })
                            })
                        } else {
                            None
                        };
                        let strength_slice = face_strength
                            .as_deref()
                            .filter(|s| s.len() == output.face_count())
                            .or(authored_strength.as_deref());
                        weighted_geometry::apply_with_strength(raw_wn, &mut output, strength_slice)
                            .map(|()| output)
                    }
                    "WAVE" => deform::apply_wave(file, m.old, mesh, object.old, nodes),
                    _ => deform::apply(file, m.old, mesh),
                }
                .context("unsupported deformation")?,
            );
            if m.kind != "EDGE_SPLIT" {
                ordered_current = after_ordered || masked_current || index == 0;
                if !matches!(m.kind.as_str(), "MASK" | "DATA_TRANSFER")
                    && let (Some(mut g), Some(cur)) = (carried, current.as_ref())
                    && g.positions.len() == cur.positions.len()
                {
                    g.positions.clone_from(&cur.positions);
                    carry = Some(g);
                }
            }
            return Ok(StepFlow::Continue);
        }
        if m.kind == "MULTIRES" {
            // MDisps is indexed by the authored loops. Earlier topology
            // changes cannot borrow grids from an unrelated cage.
            ensure!(stack.is_empty(), "multires requires original topology");
            let mesh = current.as_ref().unwrap_or(source);
            ensure!(
                mesh.corner_verts == source.corner_verts
                    && mesh.face_offsets == source.face_offsets
                    && mesh.positions.len() == source.positions.len(),
                "missing multires grid provenance"
            );
            let mut stage = multires_geometry::Multires::decode(file, source, m)?
                .context("invalid multires modifier")?;
            if let Some(cap) = super::simplify_subdiv_cap(file) {
                stage.settings.render_level = stage.settings.render_level.min(cap);
                stage.settings.level = stage.settings.level.min(cap);
            }
            let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
            if stage.level(render) == 0 {
                // Disabled subdivision is an identity. Finish through
                // the usual cage path (budget and flat cap handling).
                return Ok(StepFlow::Continue);
            }
            let output = stage.evaluate(mesh, render, remaining)?;
            if active.peek().is_none() && matches!(end, StackEnd::Render) {
                // The subdivision planner has already checked its 3M
                // corner limit. Stream the final cage straight to BSG1.
                let result = lower_evaluated(output, slots, &mut evaluated_cage, false);
                return Ok(StepFlow::Return(Box::new(StackResult::Render(result?))));
            }
            current = Some(output);
            return Ok(StepFlow::Continue);
        }
        if m.kind == "SKIN" {
            // On a loose edge Subsurf inserts spline-interpolated
            // points; there are no polygon stencils to evaluate.
            let (levels, simple) = match stack.as_slice() {
                [] => (0, true),
                [
                    Step::Subdivision(Modifier::Subsurf(s), _)
                    | Step::SubdivisionUv(Modifier::Subsurf(s), _, _),
                ] => (s.levels, s.simple),
                _ => anyhow::bail!("unsupported pre-skin stack"),
            };
            current = Some(
                skin_geometry::apply(
                    file,
                    file.get(m.old).context("missing skin")?,
                    current.as_ref().unwrap_or(source),
                    levels,
                    simple,
                    remaining,
                )
                .context("unsupported skin graph")?,
            );
            stack.clear(); flushed_this_step = true;
            return Ok(StepFlow::Continue);
        }
        if m.kind == "ARMATURE" {
            // Only an armature below other modifiers reaches this point: it
            // deforms what they generated, with the weights they propagated.
            let was_ordered = stack.is_empty() && (current.is_none() || after_ordered);
            let mut mesh = if stack.is_empty() {
                if partial_on_unsupported {
                    current.as_ref().unwrap_or(source).clone()
                } else {
                    current.take().unwrap_or_else(|| source.clone())
                }
            } else {
                let evaluated = evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?;
                stack.clear(); flushed_this_step = true;
                if partial_on_unsupported {
                    current = Some(evaluated);
                    current.as_ref().unwrap().clone()
                } else {
                    evaluated
                }
            };
            charge(remaining, mesh.corner_verts.len().max(mesh.positions.len()))?;
            ensure!(
                mesh.weights.len() == mesh.positions.len(),
                "missing generated armature weights"
            );
            charge(remaining, super::rigs::generated_skin_cost(file, object)?)?;
            let saved_prev = mesh.positions.clone();
            mesh.positions =
                super::rigs::skin_generated(file, object, m, &mesh, prev_cos.as_deref(), nodes, true)
                    .context("unsupported armature stack")?;
            prev_deform_cos = Some(saved_prev);
            mesh.normals.clear();
            ordered_current = was_ordered;
            if let Some(mut g) = carried
                && g.positions.len() == mesh.positions.len()
            {
                g.positions.clone_from(&mesh.positions);
                carry = Some(g);
            }
            current = Some(mesh);
            return Ok(StepFlow::Continue);
        }
        if m.kind == "NODES"
            && let Some(angle) = smooth_geometry::decode(file, m.old)
        {
            let mut mesh = if stack.is_empty() {
                if partial_on_unsupported {
                    current.as_ref().unwrap_or(source).clone()
                } else {
                    current.take().unwrap_or_else(|| source.clone())
                }
            } else {
                let evaluated = evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?;
                stack.clear(); flushed_this_step = true;
                if partial_on_unsupported {
                    current = Some(evaluated);
                    current.as_ref().unwrap().clone()
                } else {
                    evaluated
                }
            };
            charge(remaining, mesh.corner_verts.len().max(mesh.positions.len()))?;
            smooth_geometry::apply(&mut mesh, angle)?;
            current = Some(mesh);
            return Ok(StepFlow::Continue);
        }
        if m.kind == "NODES" {
            // The interpreter reads Blender's element order off a mesh: the
            // authored one, or the general bevel's result with every layer
            // the authored mesh had, or an order-preserving deform/Subsurf step.
            if !stack.is_empty() {
                let subsurf_ord = (current.is_none() || after_ordered)
                    && stack.len() == 1
                    && matches!(
                        &stack[0],
                        Step::Subdivision(Modifier::Subsurf(s), _)
                            | Step::SubdivisionUv(Modifier::Subsurf(s), _, _)
                            if !s.simple && (1..=6).contains(&s.levels)
                    );
                current = Some(evaluate(
                    current.as_ref().unwrap_or(source),
                    &stack,
                    remaining,
                )?);
                stack.clear(); flushed_this_step = true;
                after_ordered = subsurf_ord;
            }
            if let Some(cur) = current.as_mut() {
                stack_geometry::edges(cur)?;
            }
            let ordered = current.is_none()
                || after_ordered
                || (after_bevel && source.custom_normals.is_none())
                || after_mask;
            let mesh = current.as_ref().unwrap_or(source);
            // An earlier step that dropped the vertex weights leaves a mesh
            // the interpreter cannot hand on: it would give every vertex
            // an empty list where Blender still has the weights.
            let unweighted = carried.is_none()
                && source.weights.iter().any(|list| !list.is_empty())
                && mesh.weights.len() != mesh.positions.len();
            let trusted =
                (carried.is_some() || ordered) && last_bevel.is_none_or(|bevel| bevel < index);
            let input = match carried {
                Some(geo) => nodes_mesh::Input::Geo(Box::new(geo)),
                None if current.is_none() && object.object_type==27 => {
                    let data = file.get(object.data).context("missing native Curves data")?;
                    nodes_mesh::Input::Geo(Box::new(nodes_mesh::gn_surface_curves::read_controls(data,remaining)?))
                }
                None => nodes_mesh::Input::Mesh(mesh, current.as_ref().map(|_| source)),
            };
            // The attribute-carrying interpreter follows Blender's element
            // order; graphs outside it fall to the constant-chain decoder.
            let mut first_error = None;
            if !unweighted && trusted
                && let Some(result) =
                    nodes_mesh::evaluate(file, m.old, input, remaining, Some(nodes), object.old)
            {
                match result.and_then(|geo| {
                    nodes_mesh::lower(file, &geo, object, mesh, matches!(end, StackEnd::Render), remaining).map(|mesh| (mesh, geo))
                }) {
                    Ok((generated, geo)) => {
                        current = Some(generated);
                        ordered_current = true;
                        carry = Some(geo);
                        return Ok(StepFlow::Continue);
                    }
                    Err(error) => first_error = Some(error),
                }
            }
            if let Some(generated) =
                surface_geometry::evaluate(file, object, m.old, mesh, remaining)
            {
                current = Some(generated);
                return Ok(StepFlow::Continue);
            }
            if let Some(generated) = nodes_geometry::evaluate(file, object, m.old, mesh, remaining)
            {
                match generated {
                    Ok(generated) => {
                        current = Some(generated);
                        return Ok(StepFlow::Continue);
                    }
                    Err(error) => {
                        first_error.get_or_insert(error);
                    }
                }
            }
            if index != 0 || active.peek().is_some() {
                return Err(first_error.unwrap_or_else(|| anyhow::anyhow!(
                    "unsupported geometry nodes stack"
                )));
            }
            let (mut generated, slot) = node_curve::evaluate(file, m.old, remaining)
                .context("unsupported geometry nodes")
                .and_then(|(mesh, material)| {
                    let slot = object.material_slots.iter().position(|s| s.material == material)
                        .context("missing generated material")?;
                    Ok((mesh, slot))
                })
                .map_err(|error| first_error.unwrap_or(error))?;
            generated.material_indices = vec![slot as i32; generated.face_count()];
            current = Some(generated);
            return Ok(StepFlow::Continue);
        }
        if matches!(m.kind.as_str(), "SUBSURF" | "MIRROR")
            && matches!(
                stack.as_slice(),
                [Step::Shell { .. }
                    | Step::QualityShell(..)
                    | Step::Geometry(Modifier::Solidify(_), _)]
            )
        {
            let mesh = current.as_ref().unwrap_or(source);
            let mut shell = evaluate(mesh, &stack, remaining)?;
            if shell_order::restore(mesh, &mut shell).is_some() && m.kind == "MIRROR" {
                shell_sharp_edges(mesh, &mut shell);
            }
            current = Some(shell);
            stack.clear(); flushed_this_step = true;
        }
        if matches!(m.kind.as_str(), "SUBSURF" | "SOLIDIFY")
            && !stack.is_empty()
            && stack.iter().all(|s| matches!(s, Step::Reflection(..)))
        {
            current = Some(evaluate(
                current.as_ref().unwrap_or(source),
                &stack,
                remaining,
            )?);
            stack.clear(); flushed_this_step = true;
        }
        if m.kind == "ARRAY"
            && !stack.is_empty()
            && file
                .get(m.old)
                .is_some_and(|v| v.ty() == "ArrayModifierData" && v.int("fit_type") != 0)
        {
            current = Some(evaluate(
                current.as_ref().unwrap_or(source),
                &stack,
                remaining,
            )?);
            stack.clear(); flushed_this_step = true;
        }
        let mesh = current.as_ref().unwrap_or(source);
        if m.kind == "BOOLEAN" {
            let pushed_self = !nodes.active.borrow().contains(&object.old);
            if pushed_self {
                nodes.active.borrow_mut().push(object.old);
            }
            let decoded = boolean::decode_with_nodes(file, object, m, remaining, Some(nodes));
            if pushed_self {
                nodes.active.borrow_mut().pop();
            }
            let operand = decoded.context("boolean modifier decode failed")?;
            if let Some(cur) = current.as_mut() {
                cur.custom_normals = None;
            }
            stack.push(Step::Boolean(operand));
            return Ok(StepFlow::Continue);
        }
        if m.kind == "DISPLACE"
            && let Some(settings) = noise_geometry::decode(file, object, m.old)
        {
            stack.push(Step::VectorNoise(settings));
            return Ok(StepFlow::Continue);
        }
        if m.kind == "DISPLACE"
            && let Some(settings) = clouds::decode(file, m)
        {
            stack.push(Step::Clouds(settings));
            return Ok(StepFlow::Continue);
        }
        if m.kind == "DISPLACE" {
            let decoded = modifiers::decode_checked(file, object, mesh, m);
            if let Err(reason) = decoded {
                if !stack.is_empty() {
                    current = Some(evaluate(
                        current.as_ref().unwrap_or(source),
                        &stack,
                        remaining,
                    )?);
                    stack.clear(); flushed_this_step = true;
                }
                let cur_mesh = current.as_ref().unwrap_or(source);
                charge(
                    remaining,
                    cur_mesh.corner_verts.len().max(cur_mesh.positions.len()),
                )?;
                let displaced = match displace_image::apply(file, m.old, cur_mesh) {
                    Some(displaced) => displaced,
                    None if partial_on_unsupported => {
                        return Err(anyhow::Error::msg(reason));
                    }
                    None => anyhow::bail!("unsupported image displace"),
                };
                current = Some(displaced);
                return Ok(StepFlow::Continue);
            }
        }
        let op = match modifiers::decode_checked(file, object, mesh, m) {
            Ok(op) => op,
            Err(reason) => {
                let err = anyhow::Error::msg(reason);
                return Err(if partial_on_unsupported {
                    err
                } else {
                    err.context("unsupported modifier")
                });
            }
        };
        let raw = file.get(m.old).context("missing modifier")?;
        if let Modifier::Mirror(ref mirror) = op {
            // Blender merges corresponding pairs per axis, testing the
            // distance to the reflected point, never to unrelated vertices.
            let (owner, reference) = if raw.ptr("mirror_ob") == 0 {
                (glam::Mat4::IDENTITY, glam::Mat4::IDENTITY)
            } else {
                let owner = file
                    .object_world(object.old)
                    .context("unsupported mirror owner")?;
                let reference = file
                    .object_world(raw.ptr("mirror_ob"))
                    .context("unsupported mirror parent")?;
                (
                    glam::Mat4::from_cols_array_2d(&owner),
                    glam::Mat4::from_cols_array_2d(&reference),
                )
            };
            for (axis, enabled) in mirror.axes.into_iter().enumerate() {
                if enabled {
                    let matrix = modifiers::mirror_axis_matrix(owner, reference, axis)
                        .context("invalid reflection")?;
                    stack.push(Step::Reflection(
                        matrix,
                        mirror.merge,
                        raw.int("use_correct_order_on_merge") != 0,
                    ));
                }
            }
        } else if let Modifier::Solidify(ref shell) = op
            && raw.int("flag") & 4 != 0
        {
            stack.push(Step::QualityShell(
                shell.clone(),
                raw.int("flag") & 2 != 0,
                raw.int("flag") & 32 != 0,
            ));
        } else if let Modifier::Solidify(ref shell) = op
            && raw.int("flag") & (2 | 32) != 0
        {
            stack.push(Step::Shell {
                op: shell.clone(),
                even: raw.int("flag") & 2 != 0,
                flip: raw.int("flag") & 32 != 0,
            });
        } else {
            let angle = (m.kind == "BEVEL" && raw.int("lim_flags") & 8 != 0)
                .then(|| raw.float("bevel_angle"));
            if let Modifier::Bevel(bevel) = &op
                && (raw.float("profile") != 0.5
                    || raw.int("flags") & (1 << 13) != 0
                    || raw.int("lim_flags") == 16
                    || raw.int("mat") >= 0
                    || raw.int("miter_outer") != 0)
            {
                ensure!(
                    bevel.mode == ba_geonodes_gpu::BevelMode::Edges
                        && raw.int("flags") & (1 << 15) == 0,
                    "unsupported vertex or hardened bevel profile"
                );
                if !stack.is_empty() {
                    current = Some(evaluate(mesh, &stack, remaining)?);
                    stack.clear(); flushed_this_step = true;
                }
                let weights = if raw.int("lim_flags") == 16 {
                    ensure!(current.is_none(), "missing authored weights");
                    let values = file
                        .bevel_weights(source, raw.string("edge_weight_name"))?
                        .context("missing bevel weights")?;
                    Some(
                        source
                            .edges
                            .iter()
                            .zip(values)
                            .map(|(&[a, b], w)| (a as u32, b as u32, w))
                            .collect(),
                    )
                } else {
                    None
                };
                if let Some(mesh) = current.as_mut() {
                    stack_geometry::edges(mesh)?;
                }
                stack.push(Step::Profile {
                    op: bevel.clone(),
                    options: BevelGeometryOptions {
                        profile: raw.float("profile"),
                        clamp_overlap: raw.int("flags") & (1 << 13) == 0,
                    },
                    angle,
                    weights,
                    outer_arc: raw.int("miter_outer") == 2,
                    material: (raw.int("mat") >= 0 && !slots.is_empty())
                        .then(|| raw.int("mat").min(slots.len() as i64 - 1) as i32),
                });
                if active.peek().is_some() {
                    current = Some(evaluate(
                        current.as_ref().unwrap_or(source),
                        &stack,
                        remaining,
                    )?);
                    stack.clear(); flushed_this_step = true;
                }
                return Ok(StepFlow::Continue);
            }
            if let Modifier::Bevel(bevel) = &op
                && raw.int("flags") & (1 << 15) != 0
            {
                if !stack.is_empty() {
                    current = Some(evaluate(mesh, &stack, remaining)?);
                    stack.clear();
                    flushed_this_step = true;
                }
                let base = current.as_ref().unwrap_or(source);
                let segments = bevel.segments as usize;
                let mut output = evaluate(base, &[Step::Geometry(op, angle)], remaining)?;
                stack_geometry::harden(base, &mut output, segments)?;
                current = Some(output);
                return Ok(StepFlow::Continue);
            }
            if let Modifier::Subsurf(s) = &op {
                if s.levels == 0 {
                    return Ok(StepFlow::Continue);
                }
                // Blender 2.80 migration sets missing quality to min(renderLevels, 3)
                // and converts legacy eSubsurfModifierFlag_SubsurfUv_DEPRECATED (1 << 3)
                // into SUBSURF_UV_SMOOTH_PRESERVE_CORNERS (1).
                let quality = raw
                    .field("quality")
                    .map_or_else(|| raw.int("renderLevels").min(3), |v| v.int(""));
                let uv_smooth = raw.field("uv_smooth").map_or_else(
                    || u8::from(raw.int("flags") & (1 << 3) != 0),
                    |v| v.int("").clamp(0, 5) as u8,
                );
                stack.push(Step::SubdivisionUv(
                    op,
                    quality.clamp(1, 10) as u32,
                    uv_smooth | (u8::from(raw.int("flags") & 16 != 0) * alembic_subd::USE_CREASES)
                        | (u8::from(raw.int("boundary_smooth") == 1) * alembic_subd::PRESERVE_BOUNDARY_CORNERS),
                ));
                ordered_current = after_ordered;
                // A following Mirror compacts the source and copy in
                // vertex-index order. Establish Blender's coarse-edge
                // and face-grid order before it builds those maps.
                if stack.len() == 1
                    && active.peek().is_some_and(|(_, next)| {
                        matches!(next.kind.as_str(), "MIRROR" | "SOLIDIFY" | "DISPLACE")
                    })
                {
                    current = Some(evaluate(mesh, &stack, remaining)?);
                    stack.clear(); flushed_this_step = true;
                }
            } else {
                stack.push(Step::Geometry(op, angle));
            }
        }
        Ok(StepFlow::Continue)
        })();
        match step_result {
            Ok(StepFlow::Continue) => {}
            Ok(StepFlow::Return(result)) => return Ok(*result),
            Err(err) => {
                if !partial_on_unsupported {
                    return Err(err);
                }
                carry = saved_carry;
                beveled = saved_beveled;
                masked_current = saved_masked;
                ordered_current = saved_ordered;
                prev_deform_cos = saved_prev_deform;
                face_strength = saved_face_strength;
                if flushed_this_step {
                    stack.clear();
                } else {
                    stack.truncate(prior_stack_len);
                    if !stack.is_empty() {
                        let base = current.as_ref().unwrap_or(source);
                        let flushed = evaluate(base, &stack, remaining)?;
                        current = Some(flushed);
                        stack.clear();
                    }
                }
                warnings.push(format!(
                    "Object '{}': unsupported modifier '{}' ({}): {:#}",
                    object.name, m.name, m.kind, err
                ));
            }
        }
    }
    if let StackEnd::Cage { charge_base } = end {
        let conversion = match stack.last() {
            Some(Step::Geometry(Modifier::Bevel(_), _)) => None,
            Some(_) => Some(CageRender::Plain),
            None => Some(CageRender::FlatCaps),
        };
        let mesh = if stack.is_empty() {
            if charge_base && current.is_none() {
                charge(remaining, source.positions.len().max(source.corner_verts.len()))?;
            }
            current.unwrap_or_else(|| source.clone())
        } else {
            evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?
        };
        return Ok(StackResult::Mesh(mesh, conversion));
    }
    if let Some(geo) = carry.as_ref()
        && nodes.active.borrow().is_empty()
    {
        let outputs = nodes_mesh::gn_volume_codec::render_outputs(geo,remaining)?;
        if !outputs.is_empty() { nodes.volume_outputs.borrow_mut().insert(object.old,outputs); }
        if nodes_mesh::gn_surface_curves::has_curves(geo) {
            let (proxy,hair) = nodes_mesh::gn_surface_curves::render_output(geo,source,remaining)?;
            if let Some(hair) = hair { nodes.curve_outputs.borrow_mut().insert(object.old,hair); }
            current = Some(proxy);
        }
    }
    if stack.is_empty()
        && let Some(mesh) = current
    {
        let result = lower_cage(&mesh, slots);
        store_cage(&mut evaluated_cage, || mesh);
        return Ok(StackResult::Render(result?));
    }
    Ok(StackResult::Render(finish_with_cage(
        current.as_ref().unwrap_or(source),
        &stack,
        slots,
        remaining,
        evaluated_cage,
    )?))
}

// Solidify copies the edge attributes to both shells (`edge_interp.copy` in
// MOD_solidify_extrude.cc); the rim edges are new. `shell` has the edges of
// `shell_order::restore`: outer, inner, rim.
fn shell_sharp_edges(source: &Mesh, shell: &mut Mesh) {
    let count = source.edges.len();
    if source.sharp_edge.contains(&true) {
        shell.sharp_edge = (0..shell.edges.len())
            .map(|e| e < 2 * count && source.sharp_edge.get(e % count) == Some(&true))
            .collect();
    }
}

// Solidify copies the face attributes to both shells and gives each rim face
// those of the one face on its boundary edge; rim faces follow in edge order.
fn shell_selection(source: &Mesh, shell: &Mesh, flags: &[bool]) -> Option<Vec<bool>> {
    let count = source.face_count();
    if flags.len() != count {
        return None;
    }
    let mut users = vec![(0u32, 0usize); source.edges.len()];
    for (face, w) in source.face_offsets.windows(2).enumerate() {
        for &edge in source.corner_edges.get(w[0] as usize..w[1] as usize)? {
            let user = users.get_mut(usize::try_from(edge).ok()?)?;
            *user = (user.0.saturating_add(1), face);
        }
    }
    let mut out = [flags, flags].concat();
    if shell.face_count() != 2 * count {
        out.extend(
            users
                .iter()
                .filter(|user| user.0 == 1)
                .map(|user| flags[user.1]),
        );
    }
    (out.len() == shell.face_count()).then_some(out)
}

// True when every corner's edge joins it to the next corner of its face and
// no edge is loose: the cage evaluator can then replay the edge list.
fn edges_follow_faces(mesh: &Mesh) -> bool {
    mesh.edges.len() <= mesh.corner_verts.len()
        && mesh.corner_edges.len() == mesh.corner_verts.len()
        && mesh.face_offsets.windows(2).all(|w| {
            let (start, end) = (w[0] as usize, w[1] as usize);
            mesh.corner_verts.get(start..end).is_some_and(|face| {
                face.iter()
                    .zip(face.iter().cycle().skip(1))
                    .zip(&mesh.corner_edges[start..end])
                    .all(|((&a, &b), &edge)| {
                        usize::try_from(edge)
                            .ok()
                            .and_then(|edge| mesh.edges.get(edge))
                            .is_some_and(|&[x, y]| (x, y) == (a, b) || (x, y) == (b, a))
                    })
            })
        })
}

// Evaluate pending steps one at a time, restoring after each the edge and
// corner order that the cage evaluator does not carry, for a consumer that
// depends on Blender's element order.
fn evaluate_ordered(
    base: &Mesh,
    stack: &[Step],
    remaining: &mut usize,
    mut selected: Option<&mut Vec<bool>>,
) -> Result<Mesh> {
    let mut mesh: Option<Mesh> = None;
    for step in stack {
        let input = mesh.as_ref().unwrap_or(base);
        let mut output = evaluate(input, std::slice::from_ref(step), remaining)?;
        match step {
            Step::Shell { .. }
            | Step::QualityShell(..)
            | Step::Geometry(Modifier::Solidify(_), _) => {
                shell_order::restore(input, &mut output).context("unordered solidify")?;
                shell_sharp_edges(input, &mut output);
                if let Some(flags) = selected.as_deref_mut() {
                    *flags = shell_selection(input, &output, flags)
                        .context("unordered face selection")?;
                }
            }
            Step::Geometry(Modifier::Subsurf(s), _)
            | Step::Subdivision(Modifier::Subsurf(s), _)
            | Step::SubdivisionUv(Modifier::Subsurf(s), _, _) => {
                subdiv_order::restore(input, s.levels, &mut output).context("unordered subsurf")?;
                if let Some(flags) = selected.as_deref_mut() {
                    let cells = 1usize
                        .checked_shl(s.levels)
                        .context("subdivision too deep")?;
                    let per_face = cells.checked_mul(cells).context("subdivision too deep")?;
                    ensure!(
                        flags.len().checked_mul(per_face) == Some(output.face_count()),
                        "unordered face selection"
                    );
                    let mut expanded = Vec::with_capacity(output.face_count());
                    for flag in flags.iter() {
                        expanded.extend(std::iter::repeat_n(*flag, per_face));
                    }
                    *flags = expanded;
                }
            }
            // The cage evaluator replays the edge list through a mirror or
            // an array. Where it cannot, it numbers the edges of a mesh
            // with sharp edges by face traversal: not Blender's order.
            Step::Reflection(..) | Step::Geometry(Modifier::Array(_), _) => {
                ensure!(selected.is_none(), "unordered face selection");
                ensure!(
                    !input.sharp_edge.contains(&true) || edges_follow_faces(input),
                    "unordered sharp edges"
                );
            }
            // Any other step keeps the order only by keeping the topology,
            // and then the edge attributes with it.
            _ => {
                ensure!(
                    output.corner_verts == input.corner_verts
                        && output.face_offsets == input.face_offsets,
                    "unordered modifier step"
                );
                output.edges.clone_from(&input.edges);
                output.corner_edges.clone_from(&input.corner_edges);
                output.sharp_edge.clone_from(&input.sharp_edge);
            }
        }
        // A step that leaves no edge list has no Blender edge order here.
        ensure!(
            !output.edges.is_empty() && output.corner_edges.len() == output.corner_verts.len(),
            "unordered modifier step"
        );
        mesh = Some(output);
    }
    mesh.context("empty modifier stack")
}

fn lower_cage(mesh: &Mesh, slots: &[Id]) -> Result<RenderMesh> {
    let mut output = geometry::lower(mesh, slots.to_vec())?;
    cap_geometry::flat_caps(mesh, &mut output);
    Ok(output)
}

pub(super) fn complete_cage(cage: &mut std::sync::Arc<Mesh>) {
    if cage.corner_edges.len() != cage.corner_verts.len() && cage.corner_edges.is_empty() {
        let _ = stack_geometry::cage_edges(std::sync::Arc::make_mut(cage));
    }
}

fn store_cage(evaluated: &mut Option<&mut Option<Mesh>>, mesh: impl FnOnce() -> Mesh) {
    if let Some(out) = evaluated {
        let mut cage = mesh();
        cage.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT);
        **out = Some(cage);
    }
}

fn lower_evaluated(
    mut mesh: Mesh, slots: &[Id], evaluated: &mut Option<&mut Option<Mesh>>, split_caps: bool,
) -> Result<RenderMesh> {
    if !split_caps && evaluated.is_some() {
        let result = geometry::lower(&mesh, slots.to_vec());
        store_cage(evaluated, || mesh);
        return result;
    }
    store_cage(evaluated, || mesh.clone());
    if split_caps {
        cap_geometry::split(&mut mesh);
    }
    geometry::lower_owned(mesh, slots.to_vec())
}

#[cfg(test)]
fn finish(mesh: &Mesh, stack: &[Step], slots: &[Id], remaining: &mut usize) -> Result<RenderMesh> {
    finish_with_cage(mesh, stack, slots, remaining, None)
}

fn finish_with_cage(
    mesh: &Mesh,
    stack: &[Step],
    slots: &[Id],
    remaining: &mut usize,
    mut evaluated_cage: Option<&mut Option<Mesh>>,
) -> Result<RenderMesh> {
    if stack.is_empty() {
        charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?;
        store_cage(&mut evaluated_cage, || mesh.clone());
        return lower_cage(mesh, slots);
    }
    let final_mesh = evaluate(mesh, stack, remaining)?;
    let split_caps = matches!(stack.last(), Some(Step::Geometry(Modifier::Bevel(_), _)));
    lower_evaluated(final_mesh, slots, &mut evaluated_cage, split_caps)
}

fn compact_polygon_domain(mesh: &mut Mesh) -> Option<()> {
    if mesh.corner_verts.is_empty() {
        mesh.positions.clear();
        mesh.weights.clear();
        mesh.edges.clear();
        mesh.sharp_edge.clear();
        mesh.corner_edges.clear();
        mesh.face_offsets = vec![0];
        mesh.material_indices.clear();
        mesh.sharp_face.clear();
        mesh.uvs = Vec::new().into();
        mesh.uv_maps.clear();
        mesh.float2_attributes.clear();
        mesh.colors.clear();
        mesh.normals.clear();
        mesh.custom_normals = None;
        return Some(());
    }
    let mut used_v = vec![false; mesh.positions.len()];
    let mut used_e = vec![false; mesh.edges.len()];
    for &v in &mesh.corner_verts {
        *used_v.get_mut(v as usize)? = true;
    }
    for &e in &mesh.corner_edges {
        *used_e.get_mut(e as usize)? = true;
    }
    if !used_v.contains(&false) && !used_e.contains(&false) {
        return Some(());
    }
    let mut v_map = vec![-1i32; mesh.positions.len()];
    let mut new_pos = Vec::new();
    let mut new_weights = Vec::new();
    let mut kept_points = Vec::new();
    for (i, &keep) in used_v.iter().enumerate() {
        if keep {
            v_map[i] = new_pos.len() as i32;
            new_pos.push(mesh.positions[i]);
            if let Some(w) = mesh.weights.get(i) {
                new_weights.push(w.clone());
            }
            kept_points.push(i);
        }
    }
    let mut e_map = vec![-1i32; mesh.edges.len()];
    let mut new_edges = Vec::new();
    let mut new_sharp_edge = Vec::new();
    for (i, &keep) in used_e.iter().enumerate() {
        if keep {
            let [a, b] = mesh.edges[i];
            let (na, nb) = (*v_map.get(a as usize)?, *v_map.get(b as usize)?);
            if na < 0 || nb < 0 {
                return None;
            }
            e_map[i] = new_edges.len() as i32;
            new_edges.push([na, nb]);
            new_sharp_edge.push(mesh.sharp_edge.get(i).copied().unwrap_or(false));
        }
    }
    for v in &mut mesh.corner_verts {
        *v = *v_map.get(*v as usize)?;
        if *v < 0 {
            return None;
        }
    }
    for e in &mut mesh.corner_edges {
        *e = *e_map.get(*e as usize)?;
        if *e < 0 {
            return None;
        }
    }
    for attr in &mut mesh.float2_attributes {
        if attr.domain == ba_blend::mesh::MeshDomain::Point
            && attr.values.len() == mesh.positions.len()
        {
            attr.values = kept_points.iter().map(|&p| attr.values[p]).collect();
        }
    }
    for color in &mut mesh.colors {
        if color.domain == ba_blend::mesh::MeshDomain::Point
            && color.values.len() == mesh.positions.len()
        {
            color.values = kept_points.iter().map(|&p| color.values[p]).collect();
        }
    }
    mesh.positions = new_pos;
    mesh.weights = new_weights;
    mesh.edges = new_edges;
    mesh.sharp_edge = new_sharp_edge;
    mesh.normals.clear();
    mesh.custom_normals = None;
    Some(())
}

fn evaluate(mesh: &Mesh, stack: &[Step], remaining: &mut usize) -> Result<Mesh> {
    if mesh.corner_verts.is_empty() && mesh.edges.is_empty()
        && stack.iter().all(|s| matches!(s,
            Step::Subdivision(..) | Step::SubdivisionUv(..) | Step::Geometry(Modifier::Subsurf(_), _)
        ))
    {
        charge(remaining, mesh.positions.len())?;
        return Ok(mesh.clone());
    }
    if mesh.corner_verts.is_empty()
        && (mesh.positions.is_empty()
            || stack.iter().all(|s| {
                matches!(
                    s,
                    Step::Subdivision(..)
                        | Step::SubdivisionUv(..)
                        | Step::Geometry(Modifier::Subsurf(_), _)
                )
            }))
    {
        return Ok(Mesh {
            old: mesh.old,
            face_offsets: vec![0],
            ..Default::default()
        });
    }
    ensure!(!mesh.corner_verts.is_empty(), "empty modifier cage");
    if let [
        Step::Profile {
            op,
            options,
            angle: Some(angle),
            weights: None,
            material,
            outer_arc,
        },
    ] = stack
        && mesh.corner_verts.len().saturating_mul(16) <= *remaining
    {
        if let Some(mut grid) =
            grid_bevel::apply_with_options(mesh, op.width, op.segments as usize, *angle, options)
        {
            charge(remaining, mesh.corner_verts.len() * 16)?;
            if let Some(slot) = material {
                grid.material_indices[mesh.face_count()..].fill(*slot);
            }
            arc_geometry::restore_sharp(mesh, &mut grid, 0..mesh.corner_verts.len())
                .context("invalid bevel edges")?;
            return Ok(grid);
        }
        if *outer_arc
            && op.segments == 3
            && mesh.corner_verts.len().saturating_mul(24) <= *remaining
        {
            charge(remaining, mesh.corner_verts.len() * 24)?;
            return arc_geometry::apply(mesh, op.width, *angle, options, *material)
                .context("unsupported outer arc fan");
        }
    }
    if let [Step::Geometry(Modifier::Bevel(bevel), Some(angle))] = stack
        && bevel.mode == ba_geonodes_gpu::BevelMode::Edges
        && (2..=3).contains(&bevel.segments)
        && mesh.corner_verts.len().saturating_mul(16) <= *remaining
        && let Some(mut grid) =
            grid_bevel::apply(mesh, bevel.width, bevel.segments as usize, *angle)
    {
        charge(remaining, mesh.corner_verts.len() * 16)?;
        arc_geometry::restore_sharp(mesh, &mut grid, 0..mesh.corner_verts.len())
            .context("invalid bevel edges")?;
        return Ok(grid);
    }
    let mut evaluated = polygon_mesh(mesh, stack, remaining)?;
    if let [
        Step::Geometry(Modifier::Subsurf(s), _)
        | Step::Subdivision(Modifier::Subsurf(s), _)
        | Step::SubdivisionUv(Modifier::Subsurf(s), _, _),
    ] = stack
        && s.levels == 1
    {
        subdivision::restore_order(mesh, &mut evaluated);
    }
    Ok(evaluated)
}

#[cfg(test)]
mod tests {
    #[test]
    fn cached_replication_matches_full_stack_after_coordinate_edits() -> anyhow::Result<()> {
        use super::*;
        use ba_blend::mesh::{Float2Attribute, MeshDomain};
        use ba_geonodes_gpu::{Array, Direction, Displace, Texture};
        let uv: std::sync::Arc<[[f32; 2]]> = (0..7)
            .map(|i| [i as f32 / 8., i as f32 / 16.])
            .collect::<Vec<_>>()
            .into();
        let mut mesh = Mesh {
            corner_verts: vec![0, 1, 2, 3, 1, 4, 2],
            face_offsets: vec![0, 4, 7],
            edges: vec![[1, 2], [2, 3], [3, 0], [0, 1], [1, 4], [4, 2], [3, 4]],
            positions: vec![[0., -0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.], [2., 0., 0.]],
            material_indices: vec![2, 3],
            sharp_face: vec![true, false],
            uvs: uv.clone(),
            uv_maps: vec![Float2Attribute { name: "UV".to_owned(), domain: MeshDomain::Corner, values: uv }],
            ..Mesh::default()
        };
        let matrix = glam::Mat4::from_scale(Vec3::new(-1., 1., 1.));
        let steps = [
            Step::Reflection(matrix, None, true),
            Step::Geometry(Modifier::Array(Array {
                count: 3, constant: Vec3::Y, relative: Vec3::X,
                object: matrix, merge: None,
            }), None),
            Step::Geometry(Modifier::Displace(Displace {
                direction: Direction::Z, strength: 0.125, midlevel: 0.5,
                texture: Texture::Height { size: [1, 1], pixels: vec![1.] },
            }), None),
        ];
        let bits = |mesh: &Mesh| mesh.positions.iter().map(|p| p.map(f32::to_bits)).collect::<Vec<_>>();
        let mut seed = 17u32;
        for _ in 0..12 {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            mesh.positions[(seed as usize) % 5][2] += (seed >> 24) as f32 / 128.;
            for step in &steps {
                let stack = std::slice::from_ref(step);
                let cached = polygon_mesh(&mesh, stack, &mut 4096)?;
                let expected = polygon_mesh_general(&mesh, stack, &mut 4096)?;
                assert_eq!(bits(&cached), bits(&expected));
                assert_eq!(cached.corner_verts, expected.corner_verts);
                assert_eq!(cached.face_offsets, expected.face_offsets);
                assert_eq!(cached.edges, expected.edges);
                assert_eq!(cached.corner_edges, expected.corner_edges);
                assert_eq!(cached.material_indices, expected.material_indices);
                assert_eq!(cached.sharp_face, expected.sharp_face);
                assert_eq!(cached.uvs, expected.uvs);
                assert_eq!(cached.uv_maps[0].values, expected.uv_maps[0].values);
            }
        }
        Ok(())
    }

    #[test]
    fn parity_modifiers_geometry_nodes_report_the_first_decoder_error() -> anyhow::Result<()> {
        use crate::dom::{Kind, NativeEngine, ResetSpec};

        let bytes = ResetSpec { factory: true, ..Default::default() }.encode()?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let cube = engine.find(Kind::Object, "Cube")?;
        let tree = engine.create_node_group("Unsupported graph", "GeometryNodeTree")?;
        engine.tree_interface_new_socket(tree, "Geometry", "OUTPUT", "NodeSocketGeometry", "")?;
        let unknown = engine.create_node(tree, "GeometryNodeImportOBJ", "Import OBJ")?;
        let geometry = engine.create_output_socket(unknown, "NodeSocketGeometry", "Instances", "Instances")?;
        let output = engine.create_node(tree, "NodeGroupOutput", "Group Output")?;
        let target = engine.create_input_socket(output, "NodeSocketGeometry", "Geometry", "Geometry")?;
        engine.create_link(tree, unknown, geometry, output, target)?;
        let modifier = engine.create_modifier(cube, "NODES", "Nodes")?;
        engine.set_ptr(modifier, "node_group", Some(tree))?;
        engine.depsgraph_update()?;

        assert!(engine.warnings().iter().any(|warning| {
            warning.contains("'Nodes' (NODES)") && warning.contains("unsupported node GeometryNodeImportOBJ")
        }), "{:?}", engine.warnings());
        Ok(())
    }

    use super::*;

    #[test]
    fn subdivision_pins_disconnected_fans_and_opposite_winding_junctions() -> Result<()> {
        let mut mesh = Mesh {
            positions: vec![
                [0., 0., 0.],
                [2., 0., 0.],
                [2., 2., 0.],
                [0., 2., 0.],
                [2., -2., 0.],
                [0., -2., 0.],
            ],
            corner_verts: vec![0, 1, 2, 3, 0, 1, 4, 5],
            face_offsets: vec![0, 4, 8],
            ..Default::default()
        };
        let op = Step::Subdivision(
            Modifier::Subsurf(ba_geonodes_gpu::Subsurf {
                levels: 1,
                simple: false,
            }),
            3,
        );
        let result = evaluate(&mesh, std::slice::from_ref(&op), &mut 4096)?;
        assert_eq!(result.positions[0], [0.; 3]);
        assert_eq!(result.positions[1], [2., 0., 0.]);
        assert_eq!(result.positions[6], [1., 0., 0.]);
        mesh.positions.truncate(4);
        mesh.positions
            .extend([[-1., 0., 0.], [0., -1., 0.], [0., 0., 1.]]);
        mesh.corner_verts = vec![0, 1, 2, 3, 0, 4, 5, 0, 5, 6, 0, 6, 4, 4, 6, 5];
        mesh.face_offsets = vec![0, 4, 7, 10, 13, 16];
        let result = evaluate(&mesh, &[op], &mut 4096)?;
        assert_eq!(result.positions[0], [0.; 3]);
        assert!((result.positions[4][0] + 5. / 12.).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn object_mirror_welds_only_corresponding_seam_vertices() -> Result<()> {
        let mesh = Mesh {
            positions: vec![[1.001, 0., 0.], [1.001, 0.001, 0.], [2., 0., 0.]],
            face_offsets: vec![0, 3],
            corner_verts: vec![0, 1, 2],
            uvs: vec![[0., 0.], [0., 1.], [1., 0.]].into(),
            ..Default::default()
        };
        let matrix = modifiers::mirror_axis_matrix(
            glam::Mat4::IDENTITY,
            glam::Mat4::from_translation(Vec3::X),
            0,
        )
        .unwrap();
        let out = polygon_mesh(
            &mesh,
            &[Step::Reflection(matrix, Some(0.01), true)],
            &mut 64,
        )?;
        assert_eq!(
            out.positions,
            [[1., 0., 0.], [1., 0.001, 0.], [2., 0., 0.], [0., 0., 0.]]
        );
        assert_eq!(out.corner_verts, [0, 1, 2, 0, 3, 1]);
        assert_eq!(out.uvs[4], mesh.uvs[2]);
        assert_eq!(
            polygon_mesh(&mesh, &[Step::Reflection(matrix, Some(0.), true)], &mut 64)?
                .positions
                .len(),
            6
        );
        Ok(())
    }

    #[test]
    fn rounded_cuboid_has_spherical_corners_and_no_flat_caps() -> Result<()> {
        let file = Blend::parse(include_bytes!("../../tests/fixtures/eval/track4.blend"))?;
        let mut input = file.mesh(file.objects().find(|o| o.name == "Hollow").unwrap().data)?;
        for point in &mut input.positions {
            point[1] *= 1.25;
            point[2] *= 2.;
        }
        for width in [0.01, 0.1, 0.375] {
            let op = Modifier::Bevel(ba_geonodes_gpu::Bevel::edges(width, 3));
            let result = polygon_mesh(&input, &[Step::Geometry(op, Some(0.5))], &mut 10000)?;
            assert_eq!(result.positions.len(), 96);
            assert_eq!(result.face_count(), 6 + 12 * 3 + 8 * 7);
            assert_eq!(result.uvs.len(), result.corner_verts.len());
            for p in result.positions {
                let offset = Vec3::from(p).abs() - Vec3::new(1., 1.25, 2.) + Vec3::splat(width);
                assert!((offset.length() - width).abs() < 1e-5);
            }
        }
        Ok(())
    }
    #[test]
    fn orthogonal_reflex_corner_does_not_use_convex_stencil() -> Result<()> {
        let mut source = Mesh {
            face_offsets: vec![0],
            ..Mesh::default()
        };
        let ring = [
            [-1., -1.],
            [1., -1.],
            [1., 0.],
            [0., 0.],
            [0., 1.],
            [-1., 1.],
        ];
        for z in [0., 2.] {
            source.positions.extend(ring.map(|[x, y]| [x, y, z]));
        }
        let mut faces = vec![vec![5, 4, 3, 2, 1, 0], vec![6, 7, 8, 9, 10, 11]];
        for a in 0..6 {
            let b = (a + 1) % 6;
            source.edges.extend([[a, b], [a + 6, b + 6], [a, a + 6]]);
            faces.push(vec![a, b, b + 6, a + 6]);
        }
        for face in faces {
            source.corner_verts.extend(face);
            source.face_offsets.push(source.corner_verts.len() as i32);
        }
        let step = Step::Geometry(Modifier::Bevel(ba_geonodes_gpu::Bevel::edges(0.1, 3)), None);
        let out = polygon_mesh(&source, &[step], &mut 10000)?;
        // All 12 corners keep the planner's nine boundary vertices;
        // do not insert bogus interior points on the two reflex caps.
        assert_eq!(out.positions.len(), 108);
        Ok(())
    }

    #[test]
    fn shortest_diagonal_before_subdivision() -> Result<()> {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [2., 2., 0.], [0., 1., 0.]],
            corner_verts: vec![0, 1, 2, 3],
            face_offsets: vec![0, 4],
            material_indices: vec![3],
            sharp_face: vec![true],
            uvs: vec![[0., 0.], [1., 0.], [1., 1.], [0., 1.]].into(),
            ..Mesh::default()
        };
        let mut budget = 100;
        let mesh = stack_ops::triangulate::construct(&mesh, 4, 3, 0, false, &mut budget)?;
        let steps = [Step::Geometry(
            Modifier::Subsurf(ba_geonodes_gpu::Subsurf {
                levels: 1,
                simple: true,
            }),
            None,
        )];
        let output = polygon_mesh(&mesh, &steps, &mut budget)?;
        assert_eq!(output.face_count(), 6);
        assert_eq!(output.material_indices, [3; 6]);
        assert_eq!(output.sharp_face, [true; 6]);
        assert_eq!(output.uvs.len(), 24);
        assert!(output.positions.contains(&[0.5, 0.5, 0.]));
        Ok(())
    }

    #[test]
    fn solidify_even_and_rim_preserve_budget_and_uv() -> Result<()> {
        let mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            corner_verts: vec![0, 1, 2],
            face_offsets: vec![0, 3],
            material_indices: vec![0],
            uvs: vec![[0., 0.], [1., 0.], [0., 1.]].into(),
            ..Mesh::default()
        };
        let steps = [Step::Shell {
            even: true,
            flip: false,
            op: Solidify {
                thickness: 0.2,
                offset: 0.0,
                rim: true,
            },
        }];
        let mut budget = 1000;
        let output = polygon_mesh(&mesh, &steps, &mut budget)?;
        assert_eq!(output.positions.len(), 6);
        assert_eq!(output.face_count(), 5);
        assert_eq!(output.uvs.len(), 18);
        assert_eq!(budget, 1000 - 3 - 18);
        assert!(output.positions.iter().flatten().all(|v| v.is_finite()));
        Ok(())
    }
}

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track5a.rs"]
mod pbt_parity_track5a;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track6a.rs"]
mod pbt_parity_track6a;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track7a.rs"]
mod pbt_parity_track7a;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track8a.rs"]
mod pbt_parity_track8a;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track9a.rs"]
mod pbt_parity_track9a;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track10a.rs"]
mod pbt_parity_track10a;

#[cfg(all(test, feature = "standalone-mbt"))]
#[path = "../../../../tear/tests/pbt_parity_track11.rs"]
mod pbt_parity_track11;
