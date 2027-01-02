//! Evaluate on the authored polygon cage. Triangulating first would turn
//! every quad diagonal into a subdivision edge and split UV seams into cracks.
//! A reporting caller can keep the evaluated prefix when a stage is unsupported.
#[path = "adjacent_geometry.rs"]
mod adjacent_geometry;
#[path = "arc_geometry.rs"]
mod arc_geometry;
#[path = "bm_bevel.rs"]
mod bm_bevel;
pub(crate) use bm_bevel::{BmEditOp, BmEdited, ConnectInput, bevel_edit_mesh, bm_edit, interp_weights_poly};
#[path = "boolean.rs"]
pub(super) mod boolean;
pub(crate) use boolean::sculpt_trim_mesh;
pub(crate) use boolean::solver_triangles;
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
#[path = "../dom/eval/fluid_stack.rs"]
pub(super) mod fluid_stack;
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
#[path = "geometry_randomization.rs"]
pub(crate) mod geometry_randomization;
#[path = "mesh_subdiv.rs"]
mod mesh_subdiv;
#[path = "meshdeform_geometry.rs"]
mod meshdeform_geometry;
#[path = "multires_geometry.rs"]
pub(crate) mod multires_geometry;
#[path = "node_curve.rs"]
mod node_curve;
#[path = "node_noise.rs"]
pub(crate) mod node_noise;
#[path = "ocean_geometry.rs"]
mod ocean_geometry;
#[path = "nodes_geometry.rs"]
pub(super) mod nodes_geometry;
#[path = "nodes_mesh.rs"]
pub(crate) mod nodes_mesh;
#[path = "noise_geometry.rs"]
mod noise_geometry;
#[path = "nonmesh.rs"]
pub(super) mod nonmesh;
#[path = "osd_limit.rs"]
pub(super) mod osd_limit;
#[path = "alembic_subd.rs"]
pub(super) mod alembic_subd;
pub(crate) use alembic_subd::{coarse_limit_coordinates,coarse_limit_positions};
#[path = "particle_geometry.rs"]
mod particle_geometry;
pub(crate) use particle_geometry::{viewport_particle_placements, viewport_particle_sources};
pub(crate) mod particles;
pub(super) mod particle_points;
#[path = "particle_hair.rs"]
pub(super) mod particle_hair;
#[path = "selective_bevel.rs"]
mod selective_bevel;
#[path = "layer_maps.rs"]
mod layer_maps;
#[path = "shrinkwrap_geometry.rs"]
pub(super) mod shrinkwrap_geometry;
#[path = "smooth_geometry.rs"]
mod smooth_geometry;
#[path = "smooth_modifier.rs"]
mod smooth_modifier;
#[path = "laplacian_smooth.rs"]
mod laplacian_smooth;
#[path = "solidify_nonmanifold.rs"]
mod solidify_nonmanifold;
#[path = "solidify_extrude.rs"]
mod solidify_extrude;
#[path = "stack_geometry.rs"]
pub(super) mod stack_geometry;
#[path = "stack_ops/mod.rs"]
pub(super) mod stack_ops;
#[path = "subdiv_order.rs"]
mod subdiv_order;
#[path = "subdivision.rs"]
mod subdivision;
#[path = "eval/unwrap_surface.rs"]
mod unwrap_surface;
pub use unwrap_surface::{UnwrapSurface, unwrap_surface};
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
use ba_blend::{Blend, mesh::{CustomNormals, DeformWeights, Mesh, MeshColumn, MeshDomain}, scene::Object};
use ba_geonodes_gpu::{Engine, Mesh as Cage, Modifier, Topology};
use ba_scene_graph::{Id, Mesh as RenderMesh};
use glam::Vec3;
use std::sync::Arc;
pub(super) use nodes_mesh::NodesContext;
pub use nodes_mesh::simzone::{ExternalReadResolver, with_external_read_resolver, without_external_reads};
pub(super) use nodes_mesh::simzone::external_reads_allowed;
pub(crate) use nodes_mesh::simzone::{external_metadata, external_open, external_path, external_read, external_read_dir, external_reads_confined, external_touches, note_external_lookup};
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

pub(super) fn charge(remaining: &mut usize, cost: usize) -> Result<()> {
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
    ArrayUv(Modifier, [f32; 2]),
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
    Reflection(glam::Mat4, Option<f32>, bool, Option<modifiers::MirrorUv>),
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
    weights: DeformWeights,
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
            DeformWeights::default()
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
            let before = &self.weights;
            let rows = before.iter().chain(new_point_sources.iter().map(|&i| &before[i]));
            self.weights = if let Some(ord) = compact_order {
                let len = before.len();
                ord.iter().map(|&i| {
                    if i < len { &before[i] } else { &before[new_point_sources[i - len]] }
                }).collect()
            } else {
                rows.collect()
            };
        }
    }

    fn remap_op(
        &mut self,
        op: &Modifier,
        before: &Cage,
        after: &Cage,
        subsurf_uv: Option<corner_uv::SubsurfUv<'_>>,
        array_uv: Option<[f32; 2]>,
    ) {
        self.uv_maps.retain_mut(|(_, active, vals)| {
            if *active {
                return true;
            }
            let mapped = if let Some(offset) = array_uv {
                corner_uv::array_uv(op, before, after, vals, offset)
            } else {
                corner_uv::remap_corner_attributes(op, before, after, vals, subsurf_uv)
            };
            match mapped {
                Ok(next) => {
                    *vals = next;
                    true
                }
                Err(_) => false,
            }
        });
        self.float2_attrs.retain_mut(|(name, domain, vals)| {
            let res = match domain {
                ba_blend::mesh::MeshDomain::Corner if name.as_str()==crate::dom::PARTICLE_ORIGINAL_SPACE => {
                    // Legacy particle face coordinates are ptex-linear, independent of UV smoothing.
                    corner_uv::remap_corners(op, before, after, vals)
                }
                ba_blend::mesh::MeshDomain::Corner => {
                    corner_uv::remap_corner_attributes(op, before, after, vals, subsurf_uv)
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
            let arc: std::sync::Arc<Vec<[f32; 2]>> = if active {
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
    mut provenance: Option<&mut layer_maps::Provenance>,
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
    let mut renumbered = None;
    if let Some(provenance) = provenance.as_deref_mut() {
        // Reflected edges that land on a source edge merge into it.
        provenance.copy_edges(|v| remap[v as usize]);
    }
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
        renumbered = Some(order);
    }
    if let Some(provenance) = provenance {
        let old_corners = provenance.corner.len();
        let mut points: Vec<usize> = (0..orig_len).chain(new_point_sources.iter().copied()).collect();
        if let Some(sources) = &compact_src {
            points = sources.iter().map(|&i| points[i]).collect();
        }
        if let Some(order) = renumbered {
            provenance.renumber_points(|v| order[v as usize]);
        }
        provenance.point = provenance.point.select(points);
        let added: Vec<_> = mirrored_faces.iter().map(|&f| provenance.face[f]).collect();
        provenance.face.extend(added);
        provenance.corner = provenance.corner.select((0..old_corners).chain(mirrored_corners.iter().copied()));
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
    Shared(Arc<Vec<[f32; 2]>>),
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

    fn into_shared(self) -> Arc<Vec<[f32; 2]>> {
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
    let mut provenance = layer_maps::Provenance::new(mesh);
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
    )) {
        Cage::subdivision_cage(&engine, positions, topo, materials, smooth)?
    } else {
        Cage::from_parts(&engine, positions, engine.upload(&[])?, topo, materials, smooth)?
    };
    let mut sharp = Vec::new();
    if mesh.sharp_edge.contains(&true)
        && stack.iter().all(|step| match step {
            Step::Reflection(..) => true,
            Step::Geometry(Modifier::Array(a), _) | Step::ArrayUv(Modifier::Array(a), _) => a.merge.is_none(),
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
    let repeated = stack.iter().any(|s| matches!(s, Step::Geometry(..) | Step::ArrayUv(..)));
    if stack.iter().all(|s| match s {
        Step::Reflection(..) => true,
        Step::Geometry(Modifier::Array(a), _) | Step::ArrayUv(Modifier::Array(a), _) => a.merge.is_none(),
        _ => false,
    }) && (!repeated || mesh.edges.len() <= mesh.corner_verts.len())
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
    let mut custom_normals = None;
    for (index, step) in stack.iter().enumerate() {
        match step {
            Step::Reflection(matrix, tolerance, keep_source, uv_transform) => {
                charge_factor(2, &cage, remaining)?;
                let first = cage.topology.indices.len();
                cage = reflect(
                    &engine,
                    &cage,
                    uv.edit(),
                    &mut extra,
                    *matrix,
                    *tolerance,
                    *keep_source,
                    [&mut sharp, &mut ordered],
                    provenance.as_mut(),
                )?;
                if let Some(transform) = uv_transform {
                    if !uv.is_empty() { transform.transform(&mut uv.edit()[first..]); }
                    for (_, active, values) in &mut extra.uv_maps {
                        if !*active { transform.transform(&mut values[first..]); }
                    }
                }
                cage.validate()?;
            }
            Step::Boolean(operand) => {
                extra.clear_all();
                if let Some(provenance) = &mut provenance { provenance.lost = true; }
                cage = boolean::apply(&engine, &cage, uv.edit(), operand, remaining)?;
                cage.validate()?;
                ensure!(
                    uv.is_empty() || uv.len() == cage.topology.indices.len(),
                    "UV topology mismatch"
                );
                continue;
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
                if let Some(provenance) = &mut provenance { provenance.lost = true; }
                cage = selective_bevel::apply_with_options(
                    &engine, &cage, uv.edit(), op, options, limit, remaining,
                )?;
                cage.validate()?;
            }
            Step::Geometry(op, _) | Step::Subdivision(op, _) | Step::SubdivisionUv(op, _, _) | Step::ArrayUv(op, _) => {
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
                    if let Some(provenance) = &mut provenance { provenance.lost = true; }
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
                    && index == 0
                    && let Some(next) = adjacent_geometry::apply(
                        &engine,
                        mesh,
                        &cage,
                        b.width,
                        b.segments as usize,
                        false,
                    )
                {
                    extra.clear_all();
                    if let Some(provenance) = &mut provenance { provenance.lost = true; }
                    next.validate()?;
                    cage = next;
                    continue;
                }
                if let Modifier::Subsurf(s) = op
                    && (s.levels >= 2 || (s.levels == 1 && index > 0))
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
                    Step::SubdivisionUv(_, quality, flags) => Some(corner_uv::SubsurfUv {
                        smooth: flags & 7,
                        quality: *quality,
                        point_creases: if flags & alembic_subd::USE_CREASES != 0
                            && cage.vertex_count() == mesh.crease_vertices.len()
                        { &mesh.crease_vertices } else { &[] },
                    }),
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
                    if !creased && !matches!(step, Step::SubdivisionUv(_, _, flags)
                        if flags & alembic_subd::RECURSIVE != 0)
                    {
                        subdivision::project(&engine, &mut next, corners, source_has_two_faces_per_edge)?;
                    }
                }
                next.validate()?;
                if let Step::SubdivisionUv(Modifier::Subsurf(subsurf), _, flags) = step
                    && flags & alembic_subd::CUSTOM_NORMALS != 0 && subsurf.levels > 0
                {
                    let source_normals = if let Some(CustomNormals::Float(MeshDomain::Corner, normals)) =
                        &mesh.custom_normals
                    {
                        std::borrow::Cow::Borrowed(normals.as_slice())
                    } else if mesh.corner_edges.len() == mesh.corner_verts.len()
                        && !matches!(mesh.custom_normals, Some(CustomNormals::Encoded(MeshDomain::Corner, _)))
                    {
                        std::borrow::Cow::Owned(mesh.auto_corner_normals()?)
                    } else {
                        let mut input = mesh.clone();
                        stack_geometry::edges(&mut input)?;
                        input.decode_corner_normals()?;
                        std::borrow::Cow::Owned(match input.custom_normals.take() {
                            Some(CustomNormals::Float(MeshDomain::Corner, normals)) => normals,
                            _ => input.auto_corner_normals()?,
                        })
                    };
                    let normals = corner_uv::subdivide_normals(&source_normals, &cage.topology, subsurf.levels)?;
                    ensure!(normals.len() == next.topology.indices.len(), "invalid interpolated subdivision normals");
                    custom_normals = Some(CustomNormals::Float(MeshDomain::Corner, normals));
                }
                let array_uv = match step { Step::ArrayUv(_, offset) => Some(*offset), _ => None };
                if !uv.is_empty() {
                    uv = if let Some(offset) = array_uv {
                        CornerUvs::Owned(corner_uv::array_uv(op, &cage, &next, &uv, offset)?)
                    } else if matches!(op, Modifier::Subsurf(_)) {
                        CornerUvs::Shared(corner_uv::remap_uv(op, &cage, &next, &uv, subsurf_uv)?)
                    } else {
                        CornerUvs::Owned(corner_uv::remap(op, &cage, &next, &uv)?)
                    };
                    ensure!(
                        uv.len() == next.topology.indices.len(),
                        "UV topology mismatch"
                    );
                }
                extra.remap_op(op, &cage, &next, subsurf_uv, array_uv);
                if let Some(provenance) = &mut provenance {
                    provenance.step(op, &cage, &next)?;
                }
                if let Modifier::Bevel(bevel) = op
                    && bevel.mode == ba_geonodes_gpu::BevelMode::Edges
                    && bevel.segments == 3
                {
                    if index == 0 {
                        trihedral::refine(&engine, mesh, &mut next, uv.edit(), bevel.width)?;
                    } else if let [Step::Geometry(Modifier::Array(array), _) | Step::ArrayUv(Modifier::Array(array), _)] = &stack[..index]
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
        evaluated_material_slots: mesh.evaluated_material_slots.clone(),
        sharp_face: cage.smooth.cpu()?.iter().map(|&s| s == 0).collect(),
        uvs: uv.into_shared(),
        custom_normals,
        old: mesh.old,
        ..Mesh::default()
    };
    if mesh.material_indices.is_empty() && result.material_indices.iter().all(|&i| i == 0) {
        result.material_indices.clear();
    }
    if mesh.sharp_face.is_empty() && !result.sharp_face.contains(&true) {
        result.sharp_face.clear();
    }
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
    if let Some(provenance) = &provenance {
        provenance.attach_elements(&mesh.layers, &mut result);
    }
    if let Some((base, levels)) = coarse {
        subdivision::restore_level_order(mesh, &base, levels, &mut result, provenance.as_mut());
    }
    if let Some(provenance) = &provenance {
        provenance.attach_edges(&mesh.layers, &mut result)?;
    }
    Ok(result)
}

pub(super) fn modifier_visible(file: &Blend<'_>, modifier: &ba_blend::scene::ModifierSummary) -> bool {
    // MOD_bevel `is_disabled`: a zero width leaves the mesh untouched.
    if modifier.kind == "BEVEL" && modifier.value(file).is_some_and(|raw| raw.float("value") == 0.) {
        return false;
    }
    match file.evaluation() {
        ba_blend::scene::InstanceMode::Viewport => modifier.show_viewport,
        ba_blend::scene::InstanceMode::Render => modifier.show_render,
    }
}

/// The mesh's active key is per object, even when its Key datablock is shared.
pub(super) fn object_geometry_binding(file: &Blend<'_>, object: &Object) -> bool {
    if object.object_type == 3 && object.data == object.old {return false;}
    object.modifiers.iter().any(|m| modifier_visible(file, m))
        || (super::shapes::locked_key(file, object.old).is_some()
            && file.get(object.data).is_some_and(|mesh| mesh.ptr("key") != 0))
}

pub(super) struct MeshPositions<'a> {
    mesh: &'a mut Mesh,
    old: Option<(MeshColumn<[f32; 3]>, MeshColumn<[f32; 3]>, Option<ba_blend::mesh::CustomNormals>)>,
}

impl<'a> MeshPositions<'a> {
    pub(super) fn new(mesh: &'a mut Mesh, positions: Option<Vec<[f32; 3]>>) -> Self {
        let old = positions.map(|positions| (
            std::mem::replace(&mut mesh.positions, positions.into()),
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
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>,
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
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>,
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
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>,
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
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>,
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
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>,
    remaining: &mut usize,
    nodes: &NodesContext<'_>,
    evaluated_cage: Option<&mut Option<std::sync::Arc<Mesh>>>,
    warnings: &mut Vec<String>,
) -> Result<std::sync::Arc<RenderMesh>> {
    use std::sync::Arc;
    if let Some(cage_out) = evaluated_cage {
        let return_hit = |(mut render, cage): (Arc<RenderMesh>, Arc<Mesh>),
                          out: &mut Option<Arc<Mesh>>| {
            let resolved = cage_render_slots(&cage,object,slots);
            if render.slots != resolved.as_ref() {
                Arc::make_mut(&mut render).slots = resolved.into_owned();
            }
            *out = Some(cage);
            render
        };
        let reuse = |cache: &evaluated_geometry_cache::GeometryCache, key, remaining: &mut usize,
                     warnings: &mut Vec<String>| -> Result<Option<(Arc<RenderMesh>, Arc<Mesh>)>> {
            if let Some(hit) = cache.get(key, remaining, warnings) {
                return Ok(Some(hit));
            }
            let Some((cage, conversion, cost)) = cache.prepared_polygon(key) else { return Ok(None) };
            let Some(budget) = remaining.checked_sub(cost) else { return Ok(None) };
            let resolved = cage_render_slots(&cage,object,slots);
            let mut render = Arc::new(match conversion {
                CageRender::Plain => geometry::lower(&cage, resolved.into_owned())?,
                CageRender::FlatCaps => lower_cage(&cage, &resolved)?,
            });
            *remaining = budget;
            cache.insert(key, &mut render, &cage, cost, &[]);
            Ok(Some((render, cage)))
        };
        let cache_key = nodes.geometry_cache
            .filter(|_| skin.is_none() && !nodes.vertex_parents.is_some_and(|parents| parents.contains(&object.old)))
            .and_then(|cache| {
                evaluated_geometry_cache::key_with_worlds(file, Some(mesh), object, slots, Some(nodes.worlds))
                    .map(|key| (cache, key))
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
        let mut perf = super::exact_geometry::BooleanTrace::start_when(||
            object.modifiers.iter().any(|m| m.kind=="BOOLEAN"));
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
        perf.phase("boolean evaluated cache commit");
        return Ok(result);
    }
    lower_stack(
        file, CageInput::Mutable(mesh), object, slots, skin, remaining, nodes,
        StackEnd::Render, None, warnings, true,
    ).map(|result| Arc::new(result.render()))
}

/// Cycles dices only an adaptive Subsurf that is the object's last modifier.
pub(super) fn adaptive_subdivision_modifier(file: &Blend<'_>, object: &Object) -> Option<u64> {
    let last = object.modifiers.last()?;
    (last.kind == "SUBSURF"
        && modifier_visible(file, last)
        && !(object.hide_viewport && object.hide_render)
        && file.get(last.old).is_some_and(|raw| raw.int("flags") & (1 << 7) != 0))
        .then_some(last.old)
}

#[allow(clippy::too_many_arguments)]
pub(super) fn adaptive_subdivision_cage(
    file: &Blend<'_>, mesh: &mut Mesh, object: &Object, slots: &[Id],
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>, remaining: &mut usize, nodes: &NodesContext<'_>,
) -> Result<Option<(Mesh, u64)>> {
    let Some(last) = adaptive_subdivision_modifier(file, object) else { return Ok(None); };
    let result = lower_stack(
        file, CageInput::Mutable(mesh), object, slots, skin, remaining, nodes,
        StackEnd::Before(last), None, &mut Vec::new(), false,
    )?;
    let StackResult::Mesh(mut cage, _) = result else {
        return Ok(None);
    };
    if cage.face_count() == 0 {
        return Ok(None);
    }
    charge(remaining, cage.corner_verts.len().max(cage.positions.len()))?;
    stack_geometry::edges(&mut cage)?;
    layer_maps::prune(&mut cage);
    Ok(Some((cage, last)))
}

pub(super) fn polygon_cage(
    file: &Blend<'_>, mesh: Arc<Mesh>, object: &Object, slots: &[Id],
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>, remaining: &mut usize, nodes: &NodesContext<'_>,
    warnings: &mut Vec<String>,
) -> Result<(Arc<Mesh>, Option<CageRender>)> {
    let StackResult::Mesh(mut mesh, conversion) = lower_stack(
        file, CageInput::Shared(mesh), object, slots, skin, remaining, nodes,
        StackEnd::Cage { charge_base: true }, None, warnings, true,
    )? else {
        anyhow::bail!("the modifiers leave no polygon mesh");
    };
    let conversion = reusable_polygon_conversion(&mesh, conversion);
    if !paint_provenance(file, object) { mesh.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT); }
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
        file, owner, mesh, true, active, slots, remaining, nodes, StackEnd::Cage { charge_base: true },
        None, warnings, true,
    )? else {
        unreachable!("local subdivision produces a polygon cage");
    };
    let conversion = reusable_polygon_conversion(&cage, conversion)
        .filter(|_| evaluated_geometry_cache::mode_independent(file, owner));
    if !paint_provenance(file, owner) { cage.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT); }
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
    skin: Option<ba_scene_graph::MeshArray<[f32; 3]>>,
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
    let active_modifiers: Vec<_> = object
        .modifiers
        .iter()
        .filter(|m| modifier_visible(&file, m) && !skip_in_stack(&m.kind))
        .collect();
    let mut active = active_modifiers.into_iter().peekable();
    let armature = skin.is_some() && active.peek().is_some_and(|m| m.kind == "ARMATURE");
    let full_cache = active
        .peek()
        .is_some_and(|m| m.kind == "MESH_SEQUENCE_CACHE")
        .then(|| {
            nodes
                .cache_meshes
                .and_then(|map| map.get(&object.old))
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
    let position_cache = cached && active.peek().is_some_and(|m| {
        matches!(m.kind.as_str(), "MESH_CACHE" | "MESH_SEQUENCE_CACHE")
    });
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
    if let Some(cached) = full_cache {
        let mut working = cached.mesh.clone();
        if let Some(velocities) = cached.motion_velocities() {
            set_mesh_velocity(&mut working, velocities.iter().copied());
        }
        if active.clone().any(|m| m.kind == "NODES") {
            for attr in &cached.generic_attributes {
                if attr.name != "velocity" {
                    carry_cache_attribute(&mut working, attr);
                }
            }
        }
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
        if paint_provenance(file,object) {
            for (name,domain,count) in [
                (stack_ops::ORIGINAL_POINT,ba_blend::mesh::MeshDomain::Point,working.positions.len()),
                (stack_ops::ORIGINAL_FACE,ba_blend::mesh::MeshDomain::Face,working.face_count()),
            ] {
                working.colors.push(ba_blend::mesh::ColorAttribute {name:name.into(),domain,values:vec![[0.;4];count]});
            }
        }
        let mut cage_slot = None;
        let out = run_stack(
            file,
            object,
            &working,
            false,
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
        // Both a cache and a skin keep the normal pairs, not their interpretation
        // in the undeformed fan spaces.
        let packed = (armature || position_cache)
            .then(|| cache_geometry::authored_cache_normal_pairs(file, &mesh))
            .flatten();
        let preserve_normals = armature || position_cache
            || matches!(mesh.custom_normals, Some(CustomNormals::Encoded(MeshDomain::Corner, _)))
                && mesh.corner_edges.len() == mesh.corner_verts.len();
        let positions: ba_blend::mesh::MeshColumn<_> =
            positions.into_shared_vec().map(Into::into).unwrap_or_default();
        match mesh {
            CageInput::Mutable(mesh) => {
                let old_positions = std::mem::replace(&mut mesh.positions, positions);
                let normals = std::mem::take(&mut mesh.normals);
                let custom = if let Some(encoded) = packed {
                    Some(mesh.custom_normals.replace(encoded))
                } else if !preserve_normals {
                    Some(mesh.custom_normals.take())
                } else {
                    None
                };
                let result = run_stack(
                    file, object, mesh, true, active, slots, remaining, nodes, end,
                    evaluated_cage, warnings, partial_on_unsupported,
                );
                if let Some(custom) = custom { mesh.custom_normals = custom; }
                mesh.normals = normals;
                mesh.positions = old_positions;
                result
            }
            CageInput::Shared(mesh) => {
                let mut mesh = mesh.with_replaced_positions(positions, preserve_normals && packed.is_none());
                if packed.is_some() {
                    mesh.custom_normals = packed;
                }
                if matches!(end, StackEnd::Cage { .. }) && active.peek().is_none() {
                    charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?;
                    return Ok(StackResult::Mesh(mesh, None));
                }
                run_stack(
                    file, object, &mesh, true, active, slots, remaining, nodes, end,
                    evaluated_cage, warnings, partial_on_unsupported,
                )
            }
        }
    } else {
        run_stack(
            file,
            object,
            &mesh,
            true,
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
    Viewer(nodes_mesh::gn_viewer::Capture),
}

impl StackResult {
    fn render(self) -> RenderMesh {
        match self {
            Self::Render(mesh) => mesh,
            Self::Mesh(..) | Self::Viewer(_) => unreachable!("render stack has a render mesh"),
        }
    }
}

#[derive(Clone, Copy)]
enum StackEnd {
    Render,
    Cage { charge_base: bool },
    Before(u64),
}

/// The components an object's Geometry Nodes modifiers output, other than the
/// polygon mesh. `None` when no Geometry Nodes modifier produces them.
pub(crate) fn geometry_components(
    source: &Blend<'_>, directory: &std::path::Path, owner: u64,
) -> Result<Option<GeometryComponents>> {
    let file = source.clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
    let frame = nodes_mesh::saved_frame(&file)?;
    let mut objects = file.objects().collect::<Vec<_>>();
    super::animation::sample(&file, &mut objects, frame);
    let object = objects.iter().find(|o| o.old == owner).context("object is missing")?;
    if !object.modifiers.iter().any(|m| m.kind == "NODES") {
        return Ok(None);
    }
    let mut mesh = match object.object_type {
        1 => file.mesh(object.data)?,
        27 | 28 => Mesh::default(),
        _ => return Ok(None),
    };
    if mesh.old != 0 && file.get(mesh.old).is_some_and(|raw| raw.ptr("key") != 0) {
        mesh.positions = super::shapes::positions_for_object(&file, owner, &mesh, frame)?.into();
        mesh.normals.clear();
        mesh.custom_normals = None;
    }
    let worlds = objects.iter().map(|o| (o.old, glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let sample = super::rigs::evaluate_pose(&file, directory, &objects, frame);
    let mut nodes = NodesContext::new(&objects, &sample.skins, &worlds, &sample.poses).with_simzone_dir(directory);
    nodes.captured = Some((owner, Default::default()));
    nodes.active.borrow_mut().push(owner);
    let stack = object.modifiers.iter().filter(|m| modifier_visible(&file, m) && !skip_in_stack(&m.kind));
    let slots = vec![[0; 16]; object.material_slots.len().max(1)];
    run_stack(&file, object, &mesh, object.object_type == 1, stack, &slots, &mut 64_000_000, &nodes,
        StackEnd::Cage { charge_base: false }, None, &mut Vec::new(), false)?;
    let captured = nodes.captured.take().and_then(|(_, geo)| geo.into_inner());
    captured.map(nodes_mesh::gn_viewer::component_set).transpose()
}

pub use nodes_mesh::gn_viewer::GeometryComponents;
pub(crate) use nodes_mesh::gn_viewer::Path as GeometryViewerPath;

pub(crate) fn geometry_viewer(
    source: &Blend<'_>, generation: u64, directory: &std::path::Path, owner: u64, path: GeometryViewerPath,
) -> Result<serde_json::Value> {
    nodes_mesh::gn_viewer::page(generation,owner,path,|path| capture_viewer(source,directory,owner,path))
}

fn capture_viewer(
    source: &Blend<'_>, directory: &std::path::Path, owner: u64, path: GeometryViewerPath,
) -> Result<nodes_mesh::gn_viewer::Capture> {
    use nodes_mesh::gn_viewer::{Modifier, Request};
    let file = source.clone_shared().with_evaluation(ba_blend::scene::InstanceMode::Viewport);
    let frame = nodes_mesh::saved_frame(&file)?;
    let mut objects = file.objects().collect::<Vec<_>>();
    super::animation::sample(&file, &mut objects, frame);
    let object = objects.iter().find(|o| o.old == owner).context("Viewer owner is missing")?;
    let modifier = object.modifiers.iter().find(|m| m.kind == "NODES" && match &path.modifier {
        Modifier::Name(name) => &m.name == name,
        Modifier::PersistentUid(uid) => &m.persistent_uid == uid,
    }).context("Viewer modifier is missing")?;
    let mut mesh = match object.object_type {
        1 => file.mesh(object.data)?,
        27 => Mesh::default(),
        _ => anyhow::bail!("Viewer evaluation requires a Mesh or Curves object"),
    };
    if mesh.old != 0 && file.get(mesh.old).is_some_and(|raw| raw.ptr("key") != 0) {
        mesh.positions = super::shapes::positions_for_object(&file, owner, &mesh, frame)?.into();
        mesh.normals.clear();
        mesh.custom_normals = None;
    }
    let worlds = objects.iter().map(|o| (o.old, glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let sample = super::rigs::evaluate_pose(&file,directory,&objects,frame);
    let request = Request {owner,modifier:modifier.old,path};
    let mut nodes = NodesContext::new(&objects,&sample.skins,&worlds,&sample.poses).with_simzone_dir(directory);
    nodes.viewer = Some(&request);
    nodes.active.borrow_mut().push(owner);
    let prefix = object.modifiers.iter().take_while(|m| m.old != modifier.old)
        .filter(|m| modifier_visible(&file,m) && !skip_in_stack(&m.kind)).chain(std::iter::once(modifier));
    let slots = vec![[0;16]; object.material_slots.len().max(1)];
    match run_stack(&file,object,&mesh,object.object_type==1,prefix,&slots,&mut 64_000_000,&nodes,
        StackEnd::Cage{charge_base:false},None,&mut Vec::new(),false)? {
        StackResult::Viewer(geometry) => Ok(geometry),
        _ => anyhow::bail!("Viewer modifier did not run"),
    }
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
    modifier_cage(file, object_old, modifier_old, false, true, Some(source), false)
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
    Ok(modifier_cage(file, object_old, modifier_old, true, true, None, false)?.face_count())
}

pub(crate) fn mesh_before_modifier(file: &Blend<'_>, object_old: u64, modifier_old: u64) -> Result<Mesh> {
    modifier_cage(file, object_old, modifier_old, true, false, None, false)
}

pub(crate) fn edit_cage(file: &Blend<'_>, object: u64, cage: Option<u64>, source: &Mesh) -> Result<Option<Vec<[f32;3]>>> {
    let Some(last)=cage else {
        if file.get(source.old).is_none_or(|v| v.ptr("key")==0) { return Ok(None); }
        let frame=nodes_mesh::saved_frame(file)?;
        return super::shapes::positions_for_object(file,object,source,frame).map(Some);
    };
    let evaluated=modifier_cage(file,object,last,true,true,Some(source),true)?;
    if edit_cage_aligned(source,&evaluated) {return Ok(Some(evaluated.positions.into_vec()));}
    Ok(mapped_edit_cage_positions(source,&evaluated))
}

pub(crate) fn edit_cage_aligned(source:&Mesh,evaluated:&Mesh)->bool {
    evaluated.positions.len()==source.positions.len()
        &&evaluated.face_offsets==source.face_offsets&&evaluated.corner_verts==source.corner_verts
}

pub(crate) fn mapped_edit_cage_positions(source:&Mesh,evaluated:&Mesh)->Option<Vec<[f32;3]>> {
    let tags=paint_provenance_columns(evaluated).0?;
    let mut mapped=source.positions.clone();
    let mut written=vec![false;source.positions.len()];
    for (&tag,&point) in tags.iter().zip(&evaluated.positions) {
        if let Ok(Some(index))=stack_ops::original_index(tag) {
            let index=index as usize;
            if index<mapped.len()&&!written[index] {
                mapped[index]=point;
                written[index]=true;
            }
        }
    }
    Some(mapped.into_vec())
}

pub(crate) fn evaluated_edit_cage(file:&Blend<'_>,object:u64,source:&Mesh)->Result<Option<Mesh>> {
    last_edit_cage_modifier(file,object)
        .map(|last|modifier_cage(file,object,last,true,true,Some(source),true)).transpose()
}

pub(super) fn modifier_cage(
    file: &Blend<'_>,
    object_old: u64,
    modifier_old: u64,
    include_prefix: bool,
    include_modifier: bool,
    source: Option<&Mesh>,
    edit_cage: bool,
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
            decoded.positions = super::shapes::positions_for_object(&file, object_old, &decoded, frame)?.into();
            decoded.normals.clear();
            decoded.custom_normals = None;
        }
        &decoded
    };
    let worlds = objects.iter().map(|o| (o.old, glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let active = object.modifiers.iter().take_while(|m| m.old != modifier_old)
        .filter(|m| include_prefix && modifier_visible(&file,m) && !skip_in_stack(&m.kind)
            && (!edit_cage || m.show_in_editmode && m.mode&(1<<31)==0 && edit_mapping(&m.kind).is_some()))
        .chain(include_modifier.then_some(modifier));
    let keep_provenance=edit_cage&&active.clone().any(|m|edit_mapping(&m.kind)==Some(false));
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
        &file, object, source, true, active, &slots, &mut 64_000_000,
        &nodes, StackEnd::Cage { charge_base: false }, None, &mut warnings, keep_provenance,
    )? {
        StackResult::Mesh(mut mesh, _) => {
            ensure!(warnings.is_empty(), "modifier application warning: {}", warnings.join("; "));
            stack_geometry::edges(&mut mesh)?;
            if !edit_cage {mesh.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT);}
            Ok(mesh)
        }
        StackResult::Render(_) | StackResult::Viewer(_) => unreachable!("polygon-only evaluation"),
    }
}

/// Edit-mode modifiers that preserve an original vertex map.
fn edit_mapping(kind:&str)->Option<bool> {
    match kind {
        "ARMATURE"|"CAST"|"CORRECTIVE_SMOOTH"|"CURVE"|"DISPLACE"|"HOOK"|"LAPLACIAN_DEFORM"
        |"LAPLACIAN_SMOOTH"|"LATTICE"|"MESH_CACHE"|"MESH_DEFORM"|"SHRINKWRAP"|"SIMPLE_DEFORM"
        |"SMOOTH"|"SURFACE_DEFORM"|"WARP"|"WAVE"|"DATA_TRANSFER"|"NORMAL_EDIT"|"UV_PROJECT"
        |"VERTEX_WEIGHT_EDIT"|"VERTEX_WEIGHT_MIX"|"VERTEX_WEIGHT_PROXIMITY"|"WEIGHTED_NORMAL"=>Some(true),
        "ARRAY"|"EDGE_SPLIT"|"MASK"|"MIRROR"|"MULTIRES"|"NODES"|"SOLIDIFY"|"SUBSURF"|"TRIANGULATE"|"WELD"=>Some(false),
        _=>None,
    }
}

pub(crate) fn last_edit_cage_modifier(file:&Blend<'_>,object:u64)->Option<u64> {
    let object=file.object(object)?;
    let mut cage=None;
    for modifier in &object.modifiers {
        if !modifier.show_viewport||!modifier.show_in_editmode||modifier.mode&(1<<31)!=0 {continue;}
        if edit_mapping(&modifier.kind).is_none() {
            if matches!(modifier.kind.as_str(),"BEVEL"|"BOOLEAN"|"OCEAN"|"REMESH"|"SCREW"|"SKIN"|"WIREFRAME") {break;}
            continue;
        }
        if modifier.show_on_cage {cage=Some(modifier.old);}
    }
    cage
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
    nodes: &NodesContext<'_>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    particle_geometry::instances(file, dir, scene, key, objects, remaining, dupli_order, nodes, warnings)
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
        true,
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
        StackResult::Render(_) | StackResult::Viewer(_) => anyhow::bail!("particle modifier not in stack"),
    }
}

fn position_only(kind: &str) -> bool {
    matches!(
        kind,
        "ARMATURE" | "CAST" | "CLOTH" | "COLLISION" | "CORRECTIVE_SMOOTH" | "CURVE" | "DISPLACE"
            | "HOOK" | "LAPLACIAN_DEFORM" | "LAPLACIAN_SMOOTH" | "LATTICE" | "MESH_CACHE"
            | "MESH_DEFORM" | "PARTICLE_SYSTEM" | "SHRINKWRAP" | "SIMPLE_DEFORM" | "SMOOTH"
            | "SOFT_BODY" | "SURFACE" | "SURFACE_DEFORM" | "WARP" | "WAVE" | "VERTEX_WEIGHT_MIX"
            | "VERTEX_WEIGHT_EDIT" | "VERTEX_WEIGHT_PROXIMITY" | "UV_PROJECT" | "UV_WARP"
            | "DYNAMIC_PAINT"
    )
}

fn hair_deform_only(kind: &str) -> bool {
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
}

fn surface_spline_eligible(kind:&str)->bool {
    hair_deform_only(kind) && !matches!(kind,"SMOOTH") || matches!(kind,"MESH_DEFORM"|"SOFT_BODY")
}

fn surface_modifier_stack(
    file:&Blend<'_>, object:&Object, mesh:Mesh, modifiers:&[&ba_blend::scene::ModifierSummary],
)->Result<Mesh>{
    if modifiers.is_empty(){return Ok(mesh);}
    if modifiers.iter().all(|m|m.kind=="LATTICE") {
        let mut mesh=mesh;
        for m in modifiers {mesh=lattice_geometry::apply(file,object,m.old,&mesh).context("surface lattice")?;}
        return Ok(mesh);
    }
    let needs_context=modifiers.iter().any(|m|!evaluated_geometry_cache::independent(file,m));
    let mut objects=if needs_context {file.objects().filter(|o|o.old!=object.old).collect::<Vec<_>>()}else{Vec::new()};
    objects.push(object.clone());
    let frame=nodes_mesh::saved_frame(file)?;
    // The full scene sample collects surfaces and would re-enter this stack.
    super::animation::sample_actions(file,&mut objects,frame,&mut Vec::new(),None,None);
    let object=objects.last().context("missing surface object")?;
    let worlds=objects.iter().map(|o|(o.old,glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let sample=if needs_context {super::rigs::surface_pose(file,&objects,frame)}
        else {super::rigs::Sample::default()};
    let nodes=NodesContext::new(&objects,&sample.skins,&worlds,&sample.poses);
    nodes.active.borrow_mut().push(object.old);
    let slots=vec![[0;16];object.material_slots.len().max(1)];
    let mut warnings=Vec::new();
    match run_stack(file,object,&mesh,true,modifiers.iter().copied(),&slots,&mut 64_000_000,&nodes,
        StackEnd::Cage{charge_base:false},None,&mut warnings,false)? {
        StackResult::Mesh(mut mesh,_)=>{
            mesh.colors.retain(|c|c.name!=stack_ops::ORIGINAL_POINT);
            Ok(mesh)
        }
        StackResult::Render(_) | StackResult::Viewer(_)=>unreachable!("surface cage returns native geometry"),
    }
}

pub(crate) fn hair_emitter_topology_modifiers(file:&Blend<'_>,object:u64,modifier:u64)->bool{
    file.object(object).is_some_and(|object|object.modifiers.iter().take_while(|m|m.old!=modifier)
        .any(|m|m.show_viewport&&!skip_in_stack(&m.kind)&&!hair_deform_only(&m.kind)))
}

pub(crate) fn hair_edit_emitter(
    file: &Blend<'_>, mut source: Mesh, object_old: u64, modifier_old: u64, use_stack: bool,
    frame: Option<f32>, dir: &std::path::Path,
) -> Result<Mesh> {
    let file = file.clone_shared().with_root_bound(None)
        .with_evaluation(ba_blend::scene::InstanceMode::Viewport);
    let mut object = file.object(object_old).context("missing hair emitter object")?;
    let has_shape = file.get(source.old).is_some_and(|v| v.ptr("key") != 0);
    let has_prefix = object.modifiers.iter().take_while(|m|m.old != modifier_old)
        .any(|m| modifier_visible(&file,m) && !skip_in_stack(&m.kind) && (use_stack || hair_deform_only(&m.kind)));
    if !has_shape && !has_prefix {return Ok(source);}
    let frame = match frame {Some(frame)=>frame,None=>nodes_mesh::saved_frame(&file)?};
    if has_shape {
        source.positions = super::shapes::positions_for_object(&file, object_old, &source, frame)?.into();
        source.normals.clear();
        source.custom_normals = None;
    }
    if !has_prefix {return Ok(source);}
    if let Some(last) = object.modifiers.iter().position(|m|m.old==modifier_old) {
        object.modifiers.truncate(last+1);
    }
    let needs_context = object.modifiers.iter().take_while(|m|m.old!=modifier_old)
        .any(|m| modifier_visible(&file,m) && !skip_in_stack(&m.kind) && (use_stack || hair_deform_only(&m.kind))
            && !evaluated_geometry_cache::independent(&file,m));
    let mut all_objects;
    let objects = if needs_context {
        all_objects = file.objects().filter(|o|o.old != object_old).collect::<Vec<_>>();
        all_objects.push(object);
        &mut all_objects[..]
    } else {
        std::slice::from_mut(&mut object)
    };
    super::animation::sample(&file,objects,frame);
    let emitter=objects.last().context("missing evaluated hair emitter")?;
    let worlds=objects.iter().map(|o|(o.old,glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let sample=if needs_context {super::rigs::evaluate_pose(&file,dir,objects,frame)}else{super::rigs::Sample::default()};
    let context=NodesContext::new(objects,&sample.skins,&worlds,&sample.poses);
    context.active.borrow_mut().push(object_old);
    hair_emitter_pair(&file,&source,emitter,modifier_old,use_stack,&mut 64_000_000,&context)
        .map(|(mesh,_)|mesh)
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
    let prefix: Vec<_> = object
        .modifiers
        .iter()
        .take_while(|m| m.old != modifier_old)
        .filter(|m| modifier_visible(&file, m) && !skip_in_stack(&m.kind))
        .filter(|m| use_modifier_stack || hair_deform_only(&m.kind))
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
        working.positions = pts.into_shared_vec().map(Into::into).unwrap_or_default();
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
        true,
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
        StackResult::Render(_) | StackResult::Viewer(_) => anyhow::bail!("hair emitter sentinel missed"),
    }
}

/// Replay the non-deform part of the stack on the cloth rest shape.
pub(in crate::blend_bridge) fn cloth_orco(
    file: &Blend<'_>, object: &Object, modifier: u64, index: usize,
    nodes: &nodes_mesh::NodesContext<'_>,
) -> Result<Option<Vec<[f32; 3]>>> {
    let Some(raw) = file.get(object.data) else { return Ok(None); };
    let count = raw.int("verts_num").max(raw.int("totvert"));
    let Some(rest) = usize::try_from(count).ok()
        .and_then(|count| ba_blend::shape::positions_at(raw, index, count)) else { return Ok(None); };
    let Some(stop) = object.modifiers.iter().position(|m| m.old == modifier) else { return Ok(None); };
    let construct = |m: &&ba_blend::scene::ModifierSummary| modifier_visible(file,m) && !matches!(
        m.kind.as_str(),
        "ARMATURE" | "CAST" | "CLOTH" | "COLLISION" | "CORRECTIVE_SMOOTH" | "CURVE"
        | "DISPLACE" | "HOOK" | "LAPLACIAN_DEFORM" | "LAPLACIAN_SMOOTH" | "LATTICE"
        | "MESH_CACHE" | "MESH_DEFORM" | "PARTICLE_SYSTEM" | "SHRINKWRAP"
        | "SIMPLE_DEFORM" | "SMOOTH" | "SOFT_BODY" | "SURFACE" | "SURFACE_DEFORM"
        | "WARP" | "WAVE"
    );
    if !object.modifiers[..stop].iter().any(|m| construct(&m)) {
        return Ok(Some(rest));
    }
    let mut source = file.mesh(object.data)?;
    source.positions = rest.into();
    source.normals.clear();
    source.custom_normals = None;
    let prefix = object.modifiers[..stop].iter().filter(construct)
        .chain(std::iter::once(&object.modifiers[stop]));
    let mut remaining = usize::MAX;
    match run_stack(file, object, &source, true, prefix, &[], &mut remaining, nodes,
        StackEnd::Before(modifier), None, &mut Vec::new(), false)? {
        StackResult::Mesh(mesh, _) => Ok(Some(mesh.positions.into_vec())),
        StackResult::Render(_) | StackResult::Viewer(_) => anyhow::bail!("cloth rest-shape stack did not return a polygon cage"),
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
            mesh.positions = super::shapes::positions_for_object(file, object_old, &mesh, nodes_mesh::saved_frame(file)?)?.into();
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

pub(crate) fn curve_edit_deformation(
    file:&Blend<'_>, owner:u64, directory:&std::path::Path,
)->Result<Option<(Vec<[f32;3]>,Vec<glam::Mat3>)>> {
    use mesh_nodes::{Data,Domain,Storage};
    use nodes_mesh::{Input,gn_surface_curves};
    const INDICES:&str=".ba_curve_edit_point";
    let Some(raw)=file.get(owner).filter(|v|v.int("type")==27 && v.ptr("modifiers.first")!=0)
        else{return Ok(None);};
    let data=raw.follow("data").context("missing Curves data")?;
    let mut budget=64_000_000;
    let mut geometry=gn_surface_curves::read_controls(data,&mut budget)?;
    let count=geometry.positions.len();
    if count==0 {return Ok(None);}
    let mut objects=file.objects().collect::<Vec<_>>();
    let frame=nodes_mesh::saved_frame(file)?;
    super::animation::sample(file,&mut objects,frame);
    let target=objects.iter().find(|o|o.old==owner).context("missing Curves object")?;
    let active=target.modifiers.iter().filter(|m|modifier_visible(file,m) && !skip_in_stack(&m.kind));
    if !active.clone().any(|m|m.kind=="NODES"){return Ok(None);}
    let worlds=objects.iter().map(|o|(o.old,glam::Mat4::from_cols_array_2d(&o.matrix_world))).collect();
    let sample=super::rigs::evaluate_pose(file,directory,&objects,frame);
    let nodes=NodesContext::new(&objects,&sample.skins,&worlds,&sample.poses).with_simzone_dir(directory);
    nodes.active.borrow_mut().push(owner);
    geometry.set_attr(INDICES,Domain::Point,Data::Int((0..count as i32).collect()),Storage::Array);
    for (i,name) in gn_surface_curves::EDIT_BASIS.into_iter().enumerate() {
        let basis=glam::Mat3::IDENTITY.col(i).to_array();
        geometry.set_attr(name,Domain::Point,Data::Vector(vec![basis;count]),Storage::Array);
    }
    let mut positions=geometry.positions.clone();
    let mut matrices=vec![glam::Mat3::IDENTITY;count];
    let mut seen=vec![false;count];
    for modifier in active {
        if modifier.kind!="NODES"{break;}
        let Some(result)=nodes_mesh::evaluate(file,modifier.old,Input::Geo(Box::new(geometry)),&mut budget,Some(&nodes),owner)
            else{break;};
        geometry=result?;
        if geometry.curves.is_none() || geometry.positions.len()!=count {break;}
        let Some(Data::Int(indices))=geometry.attr(INDICES).map(|a|&a.data) else{break;};
        if indices.len()!=count {break;}
        seen.fill(false);
        if !indices.iter().all(|&i|seen.get_mut(i as usize).is_some_and(|slot|!std::mem::replace(slot,true))) {break;}
        let basis=gn_surface_curves::EDIT_BASIS.map(|name|
            geometry.attr(name).and_then(|a|match &a.data {Data::Vector(v) if v.len()==count=>Some(v.as_slice()),_=>None}));
        for (i,(&index,&position)) in indices.iter().zip(&geometry.positions).enumerate() {
            let index=index as usize;
            positions[index]=position;
            if let [Some(x),Some(y),Some(z)]=basis {
                matrices[index]=glam::Mat3::from_cols_array_2d(&[x[i],y[i],z[i]]);
            }
        }
    }
    Ok(Some((positions,matrices)))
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
        mesh.positions = super::shapes::positions_for_object(file, object_old, &mesh, nodes_mesh::saved_frame(file)?)?.into();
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

pub(super) fn paint_provenance(file:&Blend<'_>, object:&Object) -> bool {
    file.evaluation()!=ba_blend::scene::InstanceMode::Render
        && file.get(object.old).is_some_and(|o|o.int("mode")&30!=0)
}

pub(crate) fn paint_provenance_columns(mesh:&Mesh) -> (Option<&[[f32;4]]>,Option<&[[f32;4]]>) {
    let get=|name,domain| mesh.colors.iter().find(|c|c.name==name && c.domain==domain)
        .map(|c|c.values.as_slice());
    (get(stack_ops::ORIGINAL_POINT,ba_blend::mesh::MeshDomain::Point),
     get(stack_ops::ORIGINAL_FACE,ba_blend::mesh::MeshDomain::Face))
}

pub(crate) fn paint_source_point(tag:[f32;4]) -> Option<usize> {
    stack_ops::original_index(tag).ok().flatten().map(|i|i as usize)
}

#[allow(clippy::too_many_arguments)]
fn run_stack<'a>(
    file: &Blend<'_>,
    object: &Object,
    source: &Mesh,
    mut source_authored: bool,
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
    let paint = paint_provenance(file, object);
    let keep_provenance = paint || nodes.vertex_parents.is_some_and(|parents| parents.contains(&object.old));
    let has_nodes = active.iter().any(|m| m.kind == "NODES");
    let has_bevel = active.iter().any(|m| m.kind == "BEVEL");
    let mut enriched_source: Option<Mesh> = None;
    let has_polygon_kernel = active.iter().any(|m| stack_ops::lookup(&m.kind).is_some());
    if (has_nodes || has_polygon_kernel)
        && !has_bevel
        && source_authored
        && source.old != 0
        && !source.colors.iter().any(|c| c.name.starts_with(".ba_p") && c.name != ".ba_pv.velocity")
        && let Ok((gattrs, _)) = file.generic_attributes(source)
    {
        let mut extra_cols = Vec::new();
        for ga in gattrs {
            if ga.name == "velocity" && ga.domain == ba_blend::mesh::MeshDomain::Point
                && matches!(&ga.values, ba_blend::mesh::AttributeValues::Vector(_))
            {
                continue; // Already decoded on the authored cage.
            }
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
    // Paint selection is on the authored mesh; polygon kernels gather this face
    // carrier along with the other face attributes and invalidate generated rows.
    if source.old!=0 && !active.is_empty()
        && (paint || evaluated_cage.is_some() &&
            file.get(source.old).is_some_and(|mesh|mesh.int("editflag")&(1<<3)!=0))
        && !enriched_source.as_ref().unwrap_or(source).colors.iter().any(|c|c.name==stack_ops::ORIGINAL_FACE)
    {
        enriched_source.get_or_insert_with(||source.clone()).colors.push(ba_blend::mesh::ColorAttribute {
            name:stack_ops::ORIGINAL_FACE.into(),domain:ba_blend::mesh::MeshDomain::Face,
            values:(1..=source.face_count()).map(|i|[f32::from_bits(i as u32),0.,0.,1.]).collect(),
        });
    }
    if (keep_provenance && !active.is_empty() || active.iter().skip(1).any(|m| {
        m.kind == "HOOK" && file.get(m.old).is_some_and(|v| v.ptr("indexar") != 0)
    })) && !source.colors.iter().any(|c|c.name==stack_ops::ORIGINAL_POINT) {
        let carrier = ba_blend::mesh::ColorAttribute {
            name: stack_ops::ORIGINAL_POINT.into(),
            domain: ba_blend::mesh::MeshDomain::Point,
            values: (0..source.positions.len()).map(stack_ops::original_point).collect(),
        };
        enriched_source.get_or_insert_with(|| source.clone()).colors.push(carrier);
    }
    // Generic attributes follow the mesh through the stack: deforms share
    // them, topology tools remap them.
    if source_authored
        && !active.is_empty()
        && source.layers.is_empty()
        && file.get(source.old).is_some_and(|value| value.ty() == "Mesh")
    {
        let layers = file.attribute_layers(source)?;
        if !layers.is_empty() {
            let cage = enriched_source.get_or_insert_with(|| source.clone());
            // Kernels edit the layers; a carrier of the same attribute would
            // restore the values they changed. Node graphs still read carriers.
            if !has_nodes {
                cage.colors.retain(|color| !color.name.strip_prefix(".ba_p")
                    .and_then(|rest| rest.get(2..))
                    .is_some_and(|name| layers.iter().any(|layer| layer.name == name)));
            }
            cage.layers = layers;
        }
    }
    let source = enriched_source.as_ref().unwrap_or(source);
    let mut current: Option<Mesh> = None;
    // Attributes of `current` while it is the result of a node graph.
    let mut carry: Option<mesh_nodes::Geo> = None;
    let stage_points = matches!(end, StackEnd::Render)
        && file.evaluation() == ba_blend::scene::InstanceMode::Render
        && nodes.active.borrow().is_empty();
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
    let mut prev_deform_cos: Option<MeshColumn<[f32; 3]>> = None;
    let mut face_strength: Option<Vec<i32>> = None;
    let mut stack = Vec::new();
    let last_bevel = active.iter().rposition(|m| m.kind == "BEVEL");
    let mut active = active.into_iter().enumerate().peekable();
    while let Some((index, m)) = active.next() {
        if matches!(end, StackEnd::Before(old) if old == m.old) {
            let mesh = if stack.is_empty() {
                current.take().unwrap_or_else(|| source.clone())
            } else {
                evaluate_keeping_order(current.as_ref().unwrap_or(source), &stack, remaining)?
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
        // Blender's encoded corner normals are ordinary corner data: moving
        // points does not drop them.
        let deforms = position_only(&m.kind);
        let deform_normals = deforms
            .then(|| match &current.as_ref().unwrap_or(source).custom_normals {
                Some(normals @ CustomNormals::Encoded(MeshDomain::Corner, _)) => Some(normals.clone()),
                _ => None,
            })
            .flatten();
        let step_result = (|| -> Result<StepFlow> {
        if m.kind == "FLUID" {
            if let Some(domain) = file.get(m.old).and_then(|v|v.follow("domain"))
                && let Some(dir) = nodes.simzone_dir
                && external_reads_allowed()
                && let Some(cache) = crate::dom::eval::fluid_cache::Playback::open(dir,domain,nodes_mesh::saved_frame(file)? as i32,
                    nodes.geometry_cache.and_then(|c|c.fluid_replay_frame(domain)))?
            {
                match fluid_stack::load(file, &cache, domain, current.as_ref().unwrap_or(source), object, remaining)? {
                    fluid_stack::Stage::Keep => (),
                    fluid_stack::Stage::Mesh(mesh) => {
                        stack.clear();
                        current = Some(mesh);
                        carry = None;
                        ordered_current = true;
                        source_authored = false;
                        if stage_points {
                            nodes.point_outputs.borrow_mut().remove(&object.old);
                        }
                    }
                    fluid_stack::Stage::Grids(geo) => {
                        stack.clear();
                        current = Some(Mesh { face_offsets: vec![0].into(), ..Default::default() });
                        carry = Some(geo);
                    }
                    fluid_stack::Stage::Volume(volume) => {
                        stack.clear();
                        current = Some(Mesh { face_offsets: vec![0].into(), ..Default::default() });
                        carry = None;
                        if matches!(end, StackEnd::Render) && nodes.active.borrow().is_empty() {
                            nodes.volume_outputs.borrow_mut().entry(object.old).or_default().push(volume);
                        }
                    }
                }
            }
            return Ok(StepFlow::Continue);
        }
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
        // A leading cache modifier is applied with the staged positions.
        if m.kind == "MESH_CACHE" {
            let raw = file.get(m.old).context("missing mesh cache modifier")?;
            if !stack.is_empty() {
                current = Some(evaluate_ordered(current.as_ref().unwrap_or(source), &stack, remaining, None)?);
                stack.clear();
                flushed_this_step = true;
                ordered_current = true;
            }
            if external_reads_allowed() {
                let original = file.mesh(object.data)?;
                let mesh = current.get_or_insert_with(|| source.clone());
                let dir = nodes.simzone_dir.unwrap_or_else(|| std::path::Path::new("."));
                if let Some(positions) = cache_geometry::mesh_cache_positions(
                    raw, mesh, &original, dir, f64::from(nodes_mesh::saved_frame(file)?), cache_geometry::saved_fps(file),
                ) && positions.len() == mesh.positions.len()
                {
                    mesh.positions = positions.into();
                    mesh.normals.clear();
                }
            }
            carry = None;
            return Ok(StepFlow::Continue);
        }
        if matches!(m.kind.as_str(), "CLOTH" | "SOFT_BODY") {
            let raw = file.get(m.old).context("missing deformable modifier")?;
            if !stack.is_empty() {
                current = Some(evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?);
                stack.clear();
                flushed_this_step = true;
            }
            let mesh = current.get_or_insert_with(|| source.clone());
            if cache_geometry::apply_deformable(file, nodes, object, m, raw, mesh, warnings)? {
                if let Some(mut g) = carried {
                    g.positions.clear(); g.positions.extend_from_slice(&mesh.positions);
                    carry = Some(g);
                }
                ordered_current = true;
            } else {
                carry = carried;
                beveled = after_bevel;
                masked_current = after_mask;
                ordered_current = after_ordered;
            }
            return Ok(StepFlow::Continue);
        }
        if m.kind == "DYNAMIC_PAINT" {
            let raw = file.get(m.old).context("missing Dynamic Paint modifier")?;
            let is_canvas = raw.int("type") == 1 && raw.follow("canvas").is_some_and(|canvas|
                canvas.list("surfaces").any(|s| s.int("format") == 1 && s.int("flags") & 1 != 0));
            if !is_canvas {
                carry = carried;
                beveled = after_bevel;
                masked_current = after_mask;
                ordered_current = after_ordered;
                return Ok(StepFlow::Continue);
            }
            if !stack.is_empty() {
                current = Some(evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?);
                stack.clear();
                flushed_this_step = true;
            }
            let mesh = current.get_or_insert_with(|| source.clone());
            cache_geometry::apply_paint(file, nodes, object, raw, mesh)?;
            return Ok(StepFlow::Continue);
        }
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
        {
            let from_authored = current.is_none();
            let generated = if stack.is_empty() {
                if let Some(cur) = current.as_mut() {
                    stack_geometry::edges(cur)?;
                }
                None
            } else {
                let mut mesh = evaluate_keeping_order(current.as_ref().unwrap_or(source), &stack, remaining)?;
                stack_geometry::edges(&mut mesh)?;
                Some(mesh)
            };
            let input = generated.as_ref().or(current.as_ref()).unwrap_or(source);
            let selected = input.layer(".select_poly").map(|layer| layer.bools())
                .or_else(|| (from_authored && stack.is_empty())
                    .then(|| file.selected_faces(source).ok().flatten())
                    .flatten())
                .filter(|flags| flags.contains(&true) && flags.contains(&false));
            let weights: Option<Vec<f32>> = if extra.use_vgroup {
                let inp = input;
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
                            None
                        } else {
                            // MOD_bevel.cc: edge bevel with VGROUP tags an edge
                            // when both endpoints have weight >= 0.5, using the
                            // full bevel width.
                            Some(inp.edges
                                    .iter()
                                    .map(|&[a, b]| {
                                        if vw(a as usize) >= 0.5 && vw(b as usize) >= 0.5 {
                                            1.0
                                        } else {
                                            0.0
                                        }
                                    })
                                    .collect())
                        }
                    } else {
                        // Missing/empty vertex group: MOD_get_vgroup returns
                        // null so all edges/vertices are beveled.
                        params.limit = bm_bevel::Limit::None;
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
                    extra.vert_weights = input.layer(attr_name)
                        .filter(|a| a.domain == MeshDomain::Point)
                        .and_then(|a| a.float_components());
                    None
                } else {
                    let name = raw.string("edge_weight_name");
                    let name = if name.is_empty() { "bevel_weight_edge" } else { name };
                    input.layer(name).filter(|a| a.domain == MeshDomain::Edge)
                        .and_then(|a| a.float_components())
                        .or_else(|| (from_authored && stack.is_empty())
                            .then(|| file.bevel_weights(source, name).ok().flatten())
                            .flatten())
                }
            } else {
                None
            };
            if input.corner_edges.len() == input.corner_verts.len()
                && let cost = input
                    .corner_verts
                    .len()
                    .max(input.positions.len())
                    .saturating_mul(4 * (1 + params.seg))
                && charge(remaining, cost).is_ok()
                && let Some((mut output, mut out_strength)) = bm_bevel::apply_with_extra_and_strength(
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
                if !input.layers.is_empty() {
                    layer_maps::bmesh_round_trip(&mut output, true);
                }
                geometry_randomization::mesh(&mut output, out_strength.as_mut());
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
            let mut output = kernel(file, object, m, mesh, nodes, remaining, current.is_none())?;
            if matches!(m.kind.as_str(),"BEVEL"|"DECIMATE"|"REMESH"|"EDGE_SPLIT") {
                geometry_randomization::mesh(&mut output, None);
            }
            if m.kind == "HOOK"
                && let Some(mut geo) = carried
                && geo.positions.len() == output.positions.len()
            {
                geo.positions.clear(); geo.positions.extend_from_slice(&output.positions);
                carry = Some(geo);
            }
            ordered_current = m.kind != "HOOK" || after_ordered || current.is_none();
            current = Some(output);
            return Ok(StepFlow::Continue);
        }
        // A topology planner has no provenance for custom split fans.
        // Edge Split remaps them; Weighted Normal replaces them.
        // Subsurf drops them by design unless UseCustomNormals is set.
        if stack.is_empty()
            && !deforms
            && !matches!(
                m.kind.as_str(),
                "EDGE_SPLIT"
                    | "WEIGHTED_NORMAL"
                    | "DATA_TRANSFER"
                    | "SUBSURF"
                    | "MULTIRES"
                    | "OCEAN"
                    | "BOOLEAN"
                    | "NODES"
                    // Vertex normals mix the custom corner normals.
                    | "WIREFRAME"
            )
            && !(m.kind == "DISPLACE"
                && file.get(m.old).is_some_and(|v| v.int("direction") == displace_image::DIR_CUSTOM_NORMAL))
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
                // The packed column, when the cage carries it, restores the normals.
                if current.as_ref().unwrap_or(source).layer("custom_normal").is_none() {
                    warnings.push(format!(
                        "Object '{}': modifier '{}' ({}) dropped custom split normals",
                        object.name, m.name, m.kind
                    ));
                }
                let mut dropped = current.take().unwrap_or_else(|| source.clone());
                dropped.custom_normals = None;
                current = Some(dropped);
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
                | "LAPLACIAN_SMOOTH"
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
                    "LAPLACIAN_SMOOTH" => laplacian_smooth::apply(
                        file.get(m.old).context("missing laplacian smooth")?,
                        file,
                        mesh,
                    ),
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
                    _ => deform::apply(file, m.old, mesh, object.old, nodes),
                }
                .context("unsupported deformation")?,
            );
            if m.kind == "EDGE_SPLIT" {
                let output = current.as_mut().unwrap();
                if !output.layers.is_empty() {
                    layer_maps::bmesh_round_trip(output, true);
                }
                geometry_randomization::mesh(output, None);
            } else {
                ordered_current = after_ordered || masked_current || index == 0;
                if !matches!(m.kind.as_str(), "MASK" | "DATA_TRANSFER")
                    && let (Some(mut g), Some(cur)) = (carried, current.as_ref())
                    && g.positions.len() == cur.positions.len()
                {
                    g.positions.clear(); g.positions.extend_from_slice(&cur.positions);
                    carry = Some(g);
                }
            }
            return Ok(StepFlow::Continue);
        }
        if m.kind == "OCEAN"
            && let Some(raw) = file.get(m.old)
        {
            let mesh = if stack.is_empty() {
                if partial_on_unsupported { current.as_ref().unwrap_or(source).clone() }
                else { current.take().unwrap_or_else(|| source.clone()) }
            } else {
                let mesh = evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?;
                stack.clear();
                flushed_this_step = true;
                mesh
            };
            let frame = nodes_mesh::saved_frame(file)? as i32;
            let dir = nodes.simzone_dir.unwrap_or(std::path::Path::new("."));
            let result = ocean_geometry::apply(file, raw, mesh, frame, dir, remaining)?;
            if raw.int("geometry_mode") == 1 && let Some(mut g) = carried {
                g.positions.clear(); g.positions.extend_from_slice(&result.positions);
                carry = Some(g);
            }
            current = Some(result);
            return Ok(StepFlow::Continue);
        }
        if m.kind == "MULTIRES" {
            let render = file.evaluation() == ba_blend::scene::InstanceMode::Render;
            let sculpt = !render && file.get(object.old).is_some_and(|o| o.int("mode") == 2);
            if sculpt && matches!(end, StackEnd::Cage { charge_base: true })
                && file.get(m.old).is_some_and(|modifier| modifier.int("flags") & (1 << 4) == 0)
            {
                // Blender attaches the SubdivCCG to the evaluated cage's runtime;
                // the grids do not replace its polygon/vertex RNA data.
                return Ok(StepFlow::Continue);
            }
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
            if sculpt {
                stage.settings.level = stage.settings.sculpt_level;
            } else if let Some(cap) = super::simplify_subdiv_cap(file) {
                stage.settings.render_level = stage.settings.render_level.min(cap);
                stage.settings.level = stage.settings.level.min(cap);
            }
            if stage.level(render) == 0 {
                // Disabled subdivision is an identity. Finish through
                // the usual cage path (budget and flat cap handling).
                return Ok(StepFlow::Continue);
            }
            let mut output = stage.evaluate(mesh, render, remaining)?;
            output.evaluated_material_slots = mesh.evaluated_material_slots.clone();
            if active.peek().is_none() && matches!(end, StackEnd::Render) {
                // The subdivision planner has already checked its 3M
                // corner limit. Stream the final cage straight to BSG1.
                let resolved = cage_render_slots(&output,object,slots);
                let result = lower_evaluated(output, &resolved, &mut evaluated_cage, false, keep_provenance);
                return Ok(StepFlow::Return(Box::new(StackResult::Render(result?))));
            }
            current = Some(output);
            return Ok(StepFlow::Continue);
        }
        if m.kind == "SKIN" {
            let raw = file.get(m.old).context("missing skin")?;
            let mut mesh = current.take().unwrap_or_else(|| source.clone());
            if !stack.is_empty() {
                if mesh.corner_verts.is_empty() {
                    // On a mesh of loose edges Subsurf inserts spline
                    // points; there are no polygon stencils to evaluate.
                    for step in &stack {
                        mesh = match step {
                            Step::Subdivision(Modifier::Subsurf(s), _)
                            | Step::SubdivisionUv(Modifier::Subsurf(s), _, _) => {
                                bm_bevel::subdivide_wire(&mesh, s.levels, s.simple)
                                    .context("invalid loose edges")?
                            }
                            step => evaluate(&mesh, std::slice::from_ref(step), remaining)?,
                        };
                    }
                } else {
                    mesh = evaluate_keeping_order(&mesh, &stack, remaining)?;
                }
                stack.clear(); flushed_this_step = true;
            }
            let skin = bm_bevel::skin_mesh(
                &mesh,
                bm_bevel::SkinOptions {
                    smooth_shade: raw.int("flag") & 1 != 0,
                    symmetry_axes: raw.int("symmetry_axes") as u8,
                    branch_smoothing: raw.float("branch_smoothing"),
                },
            )
            .context("invalid skin graph")?;
            charge(remaining, skin.corner_verts.len().max(skin.positions.len()))?;
            current = Some(skin);
            return Ok(StepFlow::Continue);
        }
        if m.kind == "ARMATURE" {
            // Armatures without a prebound skin (below other modifiers, or one
            // of several) deform the mesh here, with the propagated weights.
            if armature_moves_nothing(file, current.as_ref().unwrap_or(source), m) {
                return Ok(StepFlow::Continue);
            }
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
            if mesh.weights.is_empty() {
                mesh.weights = DeformWeights::empty_rows(mesh.positions.len());
            }
            ensure!(
                mesh.weights.len() == mesh.positions.len(),
                "missing generated armature weights"
            );
            charge(remaining, super::rigs::generated_skin_cost(file, object)?)?;
            let saved_prev = mesh.positions.clone();
            mesh.positions =
                super::rigs::skin_generated(file, object, m, &mesh, prev_cos.as_deref(), nodes, true)
                    .context("unsupported armature stack")?.into();
            // A chain of multi-modifiers keeps blending with the first input.
            let multi = file.get(m.old).is_some_and(|v| v.int("multi") != 0);
            prev_deform_cos = prev_cos.clone().filter(|_| multi).or(Some(saved_prev));
            mesh.normals.clear();
            if let Some(packed) = layer_maps::packed_normals(&mesh) {
                mesh.custom_normals = Some(packed);
                stack_geometry::edges(&mut mesh)?;
            }
            ordered_current = was_ordered;
            if let Some(mut g) = carried
                && g.positions.len() == mesh.positions.len()
            {
                g.positions.clear(); g.positions.extend_from_slice(&mesh.positions);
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
                && source.weights.has_entries()
                && mesh.weights.len() != mesh.positions.len();
            let trusted =
                (carried.is_some() || ordered) && last_bevel.is_none_or(|bevel| bevel < index);
            let input = match carried {
                Some(geo) => nodes_mesh::Input::Geo(Box::new(geo)),
                None if current.is_none() && object.object_type==27 => {
                    let data = file.get(object.data).context("missing native Curves data")?;
                    nodes_mesh::Input::Geo(Box::new(nodes_mesh::gn_surface_curves::read_controls(data,remaining)?))
                }
                None if current.is_none() && object.object_type == 28 => {
                    nodes_mesh::Input::Geo(Box::new(nodes_mesh::read_point_cloud(file, object, remaining)?))
                }
                None if !source_authored => nodes_mesh::Input::EvaluatedMesh(mesh),
                None => nodes_mesh::Input::Mesh(mesh, current.as_ref().map(|_| source)),
            };
            if let Some(request) = nodes.viewer.filter(|request| request.owner == object.old && request.modifier == m.old) {
                ensure!(!unweighted && trusted, "unsupported Viewer modifier input order");
                let geometry = nodes_mesh::gn_viewer::evaluate(file,request,input,remaining,nodes)?;
                return Ok(StepFlow::Return(Box::new(StackResult::Viewer(geometry))));
            }
            // The attribute-carrying interpreter follows Blender's element
            // order; graphs outside it fall to the constant-chain decoder.
            let mut first_error = None;
            if !unweighted && trusted
                && let Some(result) =
                    nodes_mesh::evaluate(file, m.old, input, remaining, Some(nodes), object.old)
            {
                match result.and_then(|mut geo| {
                    let keep = active.peek().is_some()
                        || nodes.captured.as_ref().is_some_and(|(owner, _)| *owner == object.old)
                        || geo.instances.is_some() || geo.curves.is_some() || geo.cloud
                        || geo.volume.is_some() || geo.layers.is_some() || !geo.components.is_empty();
                    let mesh = nodes_mesh::lower(&mut geo, mesh, matches!(end, StackEnd::Render), keep, remaining)?;
                    Ok((mesh, keep.then_some(geo)))
                }) {
                    Ok((generated, geo)) => {
                        if let Some((owner, captured)) = &nodes.captured && *owner == object.old {
                            if active.peek().is_none() {
                                *captured.borrow_mut() = geo;
                                return Ok(StepFlow::Return(Box::new(StackResult::Mesh(generated, None))));
                            }
                            *captured.borrow_mut() = geo.clone();
                        }
                        if stage_points {
                            let points = if let Some(geo) = &geo { nodes_mesh::render_points(geo, remaining)? } else { None };
                            let mut outputs = nodes.point_outputs.borrow_mut();
                            if let Some(points) = points {
                                outputs.insert(object.old, points);
                            } else {
                                outputs.remove(&object.old);
                            }
                        }
                        current = Some(generated);
                        ordered_current = true;
                        carry = geo;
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
            generated.material_indices = vec![slot as i32; generated.face_count()].into();
            current = Some(generated);
            return Ok(StepFlow::Continue);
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
                .is_some_and(|v| v.ty() == "ArrayModifierData"
                    && (v.int("fit_type") != 0 || v.int("flags") & 3 == 3
                        || v.ptr("start_cap") != 0 || v.ptr("end_cap") != 0))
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
            if operand.noop() { return Ok(StepFlow::Continue); }
            let authored = current.is_none() && stack.is_empty();
            if !stack.is_empty() {
                current = Some(evaluate(current.as_ref().unwrap_or(source),&stack,remaining)?);
                stack.clear();
                flushed_this_step = true;
            }
            let mut result = boolean::apply_geometry(file,current.as_ref().unwrap_or(source),authored,&operand,remaining,nodes.geometry_cache)?;
            if geometry_randomization::enabled() { geometry_randomization::mesh(&mut result,None); }
            current = Some(result);
            carry = None;
            return Ok(StepFlow::Continue);
        }
        if m.kind == "SOLIDIFY"
            && let Some(raw) = file.get(m.old)
        {
            if !stack.is_empty() {
                current = Some(evaluate_ordered(current.as_ref().unwrap_or(source), &stack, remaining, None)?);
                stack.clear();
                flushed_this_step = true;
            }
            let input = current.as_ref().unwrap_or(source);
            let has_deform = modifiers::has_deform_weights(file, input)?;
            let mut output = if raw.int("mode") == 1 {
                charge(remaining, input.corner_verts.len().max(input.positions.len()))?;
                solidify_nonmanifold::apply(raw, object, input, has_deform)?
            } else {
                solidify_extrude::apply(raw, object, input, has_deform, remaining)?
            };
            if geometry_randomization::enabled() { geometry_randomization::mesh(&mut output, None); }
            current = Some(output);
            ordered_current = true;
            carry = None;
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
                let displaced = match displace_image::apply(file, object.old, m.old, cur_mesh, nodes) {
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
        if let Modifier::Array(array) = &op
            && (raw.ptr("start_cap") != 0 || raw.ptr("end_cap") != 0 || array.merge.is_some())
        {
            let caps = [raw.ptr("start_cap"), raw.ptr("end_cap")];
            let settings = stack_ops::array_merge::Options {
                caps,
                merge_ends: raw.int("flags") & 2 != 0,
                uv_offset: raw.floats::<2>("uv_offset"),
            };
            let evaluated;
            let (mesh, array) = if stack.is_empty() {
                (mesh, array.clone())
            } else {
                evaluated = evaluate_keeping_order(mesh, &stack, remaining)?;
                let Modifier::Array(array) = modifiers::decode_checked(file, object, &evaluated, m)
                    .map_err(anyhow::Error::msg)?
                else { unreachable!("Array decode changed modifier type") };
                (&evaluated, array)
            };
            current = Some(stack_ops::array_merge::apply(
                file, object, mesh, array, settings, nodes, remaining,
            )?);
            if !stack.is_empty() {
                stack.clear();
                flushed_this_step = true;
            }
            ordered_current = true;
            return Ok(StepFlow::Continue);
        }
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
            let flags = raw.int("flag");
            let bisect_axis = |axis| flags & (1i64 << (8 + axis)) != 0;
            let bisect = mirror.axes.iter().enumerate().any(|(axis, enabled)| *enabled && bisect_axis(axis));
            if bisect && !stack.is_empty() {
                current = Some(evaluate(current.as_ref().unwrap_or(source), &stack, remaining)?);
                stack.clear(); flushed_this_step = true;
            }
            let mut staged = None;
            for (axis, enabled) in mirror.axes.into_iter().enumerate() {
                if !enabled { continue; }
                let matrix = modifiers::mirror_axis_matrix(owner, reference, axis)
                    .context("invalid reflection")?;
                let reflection = Step::Reflection(
                    matrix,
                    mirror.merge,
                    raw.int("use_correct_order_on_merge") != 0,
                    modifiers::MirrorUv::new(raw),
                );
                if bisect {
                    let input = staged.as_ref().or(current.as_ref()).unwrap_or(source);
                    let cut;
                    let input = if bisect_axis(axis) {
                        cut = stack_ops::mirror_bisect::half(
                            input, owner, reference, axis, flags & (1 << (11 + axis)) != 0,
                            raw.float("bisect_threshold"), remaining,
                        )?;
                        &cut
                    } else {
                        input
                    };
                    staged = Some(evaluate(input, &[reflection], remaining)?);
                } else {
                    stack.push(reflection);
                }
            }
            if let Some(result) = staged {
                current = Some(result);
                ordered_current = true;
            }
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
                let flags = raw.int("flags");
                if flags & 32 != 0 && !stack.is_empty() {
                    current = Some(evaluate(mesh, &stack, remaining)?);
                    stack.clear(); flushed_this_step = true;
                }
                let input = current.as_ref().unwrap_or(source);
                // The last modifier's mesh wrapper also interpolates automatic normals.
                let use_normals = flags & 32 != 0 && (active.peek().is_none()
                    || matches!(input.custom_normals, Some(CustomNormals::Encoded(MeshDomain::Corner, _)
                        | CustomNormals::Float(MeshDomain::Corner, _))));
                stack.push(Step::SubdivisionUv(
                    op,
                    quality.clamp(1, 10) as u32,
                    uv_smooth | (u8::from(flags & 16 != 0) * alembic_subd::USE_CREASES)
                        | (u8::from(raw.int("boundary_smooth") == 1) * alembic_subd::PRESERVE_BOUNDARY_CORNERS)
                        | (u8::from(flags & 64 != 0) * alembic_subd::RECURSIVE)
                        | (u8::from(use_normals) * alembic_subd::CUSTOM_NORMALS),
                ));
                ordered_current = after_ordered;
                // A following Mirror compacts the source and copy in
                // vertex-index order. Establish Blender's coarse-edge
                // and face-grid order before it builds those maps.
                if stack.len() == 1 && (use_normals
                    || active.peek().is_some_and(|(_, next)| {
                        matches!(next.kind.as_str(), "MIRROR" | "SOLIDIFY" | "DISPLACE")
                    }))
                {
                    current = Some(evaluate_keeping_order(input, &stack, remaining)?);
                    stack.clear(); flushed_this_step = true;
                }
            } else if matches!(op, Modifier::Array(_)) && raw.floats::<2>("uv_offset") != [0.; 2] {
                stack.push(Step::ArrayUv(op, raw.floats::<2>("uv_offset")));
            } else {
                stack.push(Step::Geometry(op, angle));
            }
        }
        Ok(StepFlow::Continue)
        })();
        match step_result {
            Ok(StepFlow::Continue) => {
                if deforms && let Some(cur) = current.as_mut()
                    && cur.custom_normals.is_none()
                {
                    cur.custom_normals = deform_normals.filter(|normal| {
                        matches!(normal, CustomNormals::Encoded(_, pairs)
                            if cur.corner_verts.len() == pairs.len())
                    }).or_else(|| layer_maps::packed_normals(cur));
                    if cur.custom_normals.is_some() {
                        stack_geometry::edges(cur)?;
                    }
                }
            }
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
        let mut mesh = if stack.is_empty() {
            if charge_base && current.is_none() {
                charge(remaining, source.positions.len().max(source.corner_verts.len()))?;
            }
            current.unwrap_or_else(|| source.clone())
        } else {
            evaluate_keeping_order(current.as_ref().unwrap_or(source), &stack, remaining)?
        };
        layer_maps::prune(&mut mesh);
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
        let mut perf = super::exact_geometry::BooleanTrace::start_when(||
            object.modifiers.iter().any(|m| m.kind=="BOOLEAN"));
        let resolved = cage_render_slots(&mesh,object,slots);
        let result = lower_cage(&mesh, &resolved);
        perf.phase("boolean render mesh");
        store_cage(&mut evaluated_cage, keep_provenance, || mesh);
        return Ok(StackResult::Render(result?));
    }
    let mesh = current.as_ref().unwrap_or(source);
    let resolved = cage_render_slots(mesh,object,slots);
    if stack.is_empty() && let Some(cache) = nodes.geometry_cache {
        charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?;
        store_cage(&mut evaluated_cage, keep_provenance, || mesh.clone());
        let mut render = cache.topology.lower(mesh, resolved.into_owned())?;
        cap_geometry::flat_caps(mesh, &mut render);
        return Ok(StackResult::Render(render));
    }
    Ok(StackResult::Render(finish_with_cage(
        mesh,
        &stack,
        &resolved,
        remaining,
        evaluated_cage,
        keep_provenance,
    )?))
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
/// [`evaluate`] with Blender's edge order. Subdivisions number
/// their elements as Blender does only after [`evaluate_ordered`] restores
/// them; steps that only move points keep the input's edges.
fn evaluate_keeping_order(input: &Mesh, stack: &[Step], remaining: &mut usize) -> Result<Mesh> {
    let ordered = stack.iter().any(|step| matches!(step,
        Step::Geometry(Modifier::Subsurf(_), _)
        | Step::Subdivision(Modifier::Subsurf(_), _) | Step::SubdivisionUv(Modifier::Subsurf(_), _, _)));
    if ordered && let Ok(mesh) = evaluate_ordered(input, stack, remaining, None) {
        return Ok(mesh);
    }
    let mut output = evaluate(input, stack, remaining)?;
    keep_input_edges(input, &mut output);
    Ok(output)
}

/// A step that leaves the topology alone keeps the edge domain of its input;
/// the cage evaluator renumbers edges in face-corner order.
fn keep_input_edges(input: &Mesh, output: &mut Mesh) {
    if output.positions.len() == input.positions.len()
        && output.corner_verts == input.corner_verts
        && output.face_offsets == input.face_offsets
        && !input.edges.is_empty()
        && input.corner_edges.len() == input.corner_verts.len()
        && (output.edges.is_empty() || output.edges.len() == input.edges.len())
    {
        output.edges.clone_from(&input.edges);
        output.corner_edges.clone_from(&input.corner_edges);
        output.sharp_edge.clone_from(&input.sharp_edge);
        for layer in output.layers.iter_mut().filter(|layer| layer.domain == MeshDomain::Edge) {
            if let Some(source) = input.layer(&layer.name) {
                *layer = source.clone();
            }
        }
    }
}

fn evaluate_ordered(
    base: &Mesh,
    stack: &[Step],
    remaining: &mut usize,
    mut selected: Option<&mut Vec<bool>>,
) -> Result<Mesh> {
    let mut mesh: Option<Mesh> = None;
    for step in stack {
        let input = mesh.as_ref().unwrap_or(base);
        let mut output = evaluate_unpacked(input, std::slice::from_ref(step), remaining)?;
        match step {
            Step::Geometry(Modifier::Subsurf(s), _)
            | Step::Subdivision(Modifier::Subsurf(s), _)
            | Step::SubdivisionUv(Modifier::Subsurf(s), _, _) => {
                subdiv_order::restore(input, s.levels, &mut output).context("unordered subsurf")?;
                if matches!(step, Step::SubdivisionUv(_, _, flags) if flags & alembic_subd::CUSTOM_NORMALS != 0) {
                    pack_subsurf_corner_normals(&mut output)?;
                }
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
            Step::Reflection(..) | Step::Geometry(Modifier::Array(_), _) | Step::ArrayUv(..) => {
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

fn carry_cache_attribute(mesh: &mut Mesh, attr: &ba_blend::mesh::GenericAttribute) {
    use ba_blend::mesh::{AttributeValues, ColorAttribute, MeshDomain};
    let size = match attr.domain {
        MeshDomain::Point => mesh.positions.len(),
        MeshDomain::Edge => mesh.edges.len(),
        MeshDomain::Face => mesh.face_count(),
        MeshDomain::Corner => mesh.corner_verts.len(),
        MeshDomain::Other => return,
    };
    let (kind, values) = match &attr.values {
        AttributeValues::Float(v) if v.len() == size =>
            ('f', v.iter().map(|&x| [x, 0., 0., 1.]).collect()),
        AttributeValues::Vector(v) if v.len() == size =>
            ('v', v.iter().map(|&[x, y, z]| [x, y, z, 1.]).collect()),
        AttributeValues::Bool(v) if v.len() == size =>
            ('b', v.iter().map(|&x| [f32::from(u8::from(x)), 0., 0., 1.]).collect()),
        AttributeValues::Int(v) if v.len() == size =>
            ('i', v.iter().map(|&x| [f32::from_bits(x as u32), 0., 0., 1.]).collect()),
        _ => return,
    };
    mesh.colors.push(ColorAttribute {
        name: format!(".ba_p{kind}.{}", attr.name), domain: attr.domain, values,
    });
}

fn set_mesh_velocity(mesh: &mut Mesh, velocities: impl Iterator<Item = [f32; 3]>) {
    mesh.colors.retain(|a| a.name != ".ba_pv.velocity");
    let values: Vec<_> = velocities.map(|[x, y, z]| [x, y, z, 1.]).collect();
    if values.len() == mesh.positions.len() {
        mesh.colors.push(ba_blend::mesh::ColorAttribute {
            name: ".ba_pv.velocity".into(),
            domain: ba_blend::mesh::MeshDomain::Point,
            values,
        });
    }
}

fn cage_render_slots<'a>(mesh:&Mesh,object:&Object,slots:&'a [Id])->std::borrow::Cow<'a,[Id]> {
    let Some(evaluated) = mesh.evaluated_material_slots.as_deref().filter(|s|!s.is_empty()) else {
        return std::borrow::Cow::Borrowed(slots);
    };
    let own: Vec<_> = object.material_slots.iter().map(|slot| (slot.linked_to_object, slot.material)).collect();
    let resolved = nodes_mesh::slot_materials(evaluated, &own).into_iter().take(evaluated.len()).enumerate().map(|(i, effective)| {
        // An empty or unlisted material keeps the slot's ID: a snapshot rejects the null one.
        object.material_slots.iter().position(|slot| slot.material==effective)
            .and_then(|at| slots.get(at))
            .or_else(|| slots.get(i)).or_else(|| slots.first()).copied().unwrap_or([0u8; 16])
    }).collect();
    std::borrow::Cow::Owned(resolved)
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

fn store_cage(evaluated: &mut Option<&mut Option<Mesh>>, keep_provenance:bool, mesh: impl FnOnce() -> Mesh) {
    if let Some(out) = evaluated {
        let mut cage = mesh();
        if !keep_provenance { cage.colors.retain(|c| c.name != stack_ops::ORIGINAL_POINT); }
        **out = Some(cage);
    }
}

fn lower_evaluated(
    mut mesh: Mesh, slots: &[Id], evaluated: &mut Option<&mut Option<Mesh>>, split_caps: bool,
    keep_provenance: bool,
) -> Result<RenderMesh> {
    if !split_caps && evaluated.is_some() {
        let result = geometry::lower(&mesh, slots.to_vec());
        store_cage(evaluated, keep_provenance, || mesh);
        return result;
    }
    store_cage(evaluated, keep_provenance, || mesh.clone());
    if split_caps {
        cap_geometry::split(&mut mesh);
    }
    geometry::lower_owned(mesh, slots.to_vec())
}

#[cfg(test)]
fn finish(mesh: &Mesh, stack: &[Step], slots: &[Id], remaining: &mut usize) -> Result<RenderMesh> {
    finish_with_cage(mesh, stack, slots, remaining, None, false)
}

fn finish_with_cage(
    mesh: &Mesh,
    stack: &[Step],
    slots: &[Id],
    remaining: &mut usize,
    mut evaluated_cage: Option<&mut Option<Mesh>>,
    keep_provenance: bool,
) -> Result<RenderMesh> {
    if stack.is_empty() {
        charge(remaining, mesh.positions.len().max(mesh.corner_verts.len()))?;
        store_cage(&mut evaluated_cage, keep_provenance, || mesh.clone());
        return lower_cage(mesh, slots);
    }
    let mut final_mesh = evaluate(mesh, stack, remaining)?;
    keep_input_edges(mesh, &mut final_mesh);
    let split_caps = matches!(stack.last(), Some(Step::Geometry(Modifier::Bevel(_), _)));
    lower_evaluated(final_mesh, slots, &mut evaluated_cage, split_caps, keep_provenance)
}

fn compact_polygon_domain(mesh: &mut Mesh) -> Option<()> {
    let mut used_v = vec![false; mesh.positions.len()];
    let mut used_e = vec![false; mesh.edges.len()];
    for &v in &mesh.corner_verts {
        *used_v.get_mut(v as usize)? = true;
    }
    for &e in &mesh.corner_edges {
        *used_e.get_mut(e as usize)? = true;
    }
    if !mesh.corner_verts.is_empty() && !used_v.contains(&false) && !used_e.contains(&false) {
        return Some(());
    }
    let used = |flags: &[bool]| flags.iter().enumerate().filter_map(|(i, &u)| u.then_some(i)).collect::<Vec<_>>();
    let remap = stack_ops::Remap {
        point: used(&used_v),
        edge: used(&used_e),
        face: (0..mesh.face_count()).collect(),
        corner: (0..mesh.corner_verts.len()).collect(),
        bmesh: false,
    };
    let mut v_map = vec![-1i32; mesh.positions.len()];
    for (new, &old) in remap.point.iter().enumerate() {
        v_map[old] = new as i32;
    }
    let mut e_map = vec![-1i32; mesh.edges.len()];
    for (new, &old) in remap.edge.iter().enumerate() {
        e_map[old] = new as i32;
    }
    let mut out = Mesh {
        positions: remap.point.iter().map(|&i| mesh.positions[i]).collect(),
        face_offsets: if mesh.corner_verts.is_empty() { vec![0].into() } else { mesh.face_offsets.clone() },
        ..Default::default()
    };
    for &i in &remap.edge {
        let [a, b] = mesh.edges[i];
        let pair = [*v_map.get(a as usize)?, *v_map.get(b as usize)?];
        if pair[0] < 0 || pair[1] < 0 {
            return None;
        }
        out.edges.push(pair);
    }
    for &v in &mesh.corner_verts {
        out.corner_verts.push(v_map.get(v as usize).copied().filter(|&v| v >= 0)?);
    }
    for &e in &mesh.corner_edges {
        out.corner_edges.push(e_map.get(e as usize).copied().filter(|&e| e >= 0)?);
    }
    remap.attributes(mesh, &mut out);
    out.evaluated_material_slots = mesh.evaluated_material_slots.clone();
    *mesh = out;
    Some(())
}

fn evaluate(mesh: &Mesh, stack: &[Step], remaining: &mut usize) -> Result<Mesh> {
    let mut evaluated = evaluate_unpacked(mesh, stack, remaining)?;
    if let [
        Step::Geometry(Modifier::Subsurf(s), _)
        | Step::Subdivision(Modifier::Subsurf(s), _)
        | Step::SubdivisionUv(Modifier::Subsurf(s), _, _),
    ] = stack
        && !subdivision::capturing_tangents()
    {
        // A non-polygon operation may have flushed the stack before Subsurf.
        // Use that operation's directed coarse edges, not face-loop order.
        if subdiv_order::restore(mesh, s.levels, &mut evaluated).is_none() && s.levels == 1 {
            subdivision::restore_loop_order(mesh, 1, &mut evaluated);
        }
    }
    if let [Step::SubdivisionUv(Modifier::Subsurf(_), _, flags)] = stack
        && flags & alembic_subd::CUSTOM_NORMALS != 0
    {
        pack_subsurf_corner_normals(&mut evaluated)?;
    }
    Ok(evaluated)
}

fn evaluate_unpacked(mesh: &Mesh, stack: &[Step], remaining: &mut usize) -> Result<Mesh> {
    if mesh.corner_verts.is_empty() && mesh.edges.is_empty()
        && (mesh.positions.is_empty() || stack.iter().all(|s| matches!(s,
            Step::Subdivision(..) | Step::SubdivisionUv(..) | Step::Geometry(Modifier::Subsurf(_), _)
        )))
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
            face_offsets: vec![0].into(),
            ..Default::default()
        });
    }
    ensure!(!mesh.corner_verts.is_empty() || stack.iter().all(|s| matches!(s, Step::Reflection(..))),
        "empty modifier cage");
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
    if evaluated.custom_normals.is_none()
        && evaluated.layer("custom_normal").is_some()
        && evaluated.corner_verts == mesh.corner_verts
        && evaluated.face_offsets == mesh.face_offsets
        && let Some(packed) = layer_maps::packed_normals(&evaluated)
    {
        keep_input_edges(mesh, &mut evaluated);
        stack_geometry::edges(&mut evaluated)?;
        evaluated.custom_normals = Some(packed);
    }
    // Subdivision does not carry string attributes.
    if stack.iter().any(|step| matches!(step,
        Step::Geometry(Modifier::Subsurf(_), _) | Step::Subdivision(Modifier::Subsurf(_), _)
        | Step::SubdivisionUv(Modifier::Subsurf(_), _, _)))
    {
        evaluated.layers.retain(|layer| layer.data_type != ba_blend::mesh::ATTR_STRING);
    }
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

fn pack_subsurf_corner_normals(mesh: &mut Mesh) -> Result<()> {
    if !matches!(mesh.custom_normals, Some(CustomNormals::Float(MeshDomain::Corner, _))) {
        return Ok(());
    }
    let Some(CustomNormals::Float(_, normals)) = mesh.custom_normals.take() else { unreachable!() };
    stack_geometry::edges(mesh)?;
    let (pairs, sharp) = mesh.encode_evaluated_corner_normals(&normals)?;
    mesh.set_layer(ba_blend::mesh::AttributeLayer::from_short_pairs("custom_normal", MeshDomain::Corner, &pairs));
    mesh.set_layer(ba_blend::mesh::AttributeLayer::from_bools("sharp_edge", MeshDomain::Edge, &sharp));
    mesh.custom_normals = Some(CustomNormals::Encoded(MeshDomain::Corner, pairs));
    mesh.sharp_edge = sharp.into();
    Ok(())
}

#[cfg(test)]
mod tests {
    #[test]
    fn cached_replication_matches_full_stack_after_coordinate_edits() -> anyhow::Result<()> {
        use super::*;
        use ba_blend::mesh::{Float2Attribute, MeshDomain};
        use ba_geonodes_gpu::{Array, Direction, Displace, Texture};
        let uv: std::sync::Arc<Vec<[f32; 2]>> = (0..7)
            .map(|i| [i as f32 / 8., i as f32 / 16.])
            .collect::<Vec<_>>()
            .into();
        let mut mesh = Mesh {
            corner_verts: vec![0, 1, 2, 3, 1, 4, 2].into(),
            face_offsets: vec![0, 4, 7].into(),
            edges: vec![[1, 2], [2, 3], [3, 0], [0, 1], [1, 4], [4, 2], [3, 4]].into(),
            positions: vec![[0., -0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.], [2., 0., 0.]].into(),
            material_indices: vec![2, 3].into(),
            sharp_face: vec![true, false].into(),
            uvs: uv.clone(),
            uv_maps: vec![Float2Attribute { name: "UV".to_owned(), domain: MeshDomain::Corner, values: uv }],
            ..Mesh::default()
        };
        let matrix = glam::Mat4::from_scale(Vec3::new(-1., 1., 1.));
        let steps = [
            Step::Reflection(matrix, None, true, None),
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
        let tree = engine.create_node_group("Missing OBJ graph", "GeometryNodeTree")?;
        engine.tree_interface_new_socket(tree, "Geometry", "OUTPUT", "NodeSocketGeometry", "")?;
        let import = engine.create_node(tree, "GeometryNodeImportOBJ", "Import OBJ")?;
        let path = engine.collection_items(import, "inputs")?.into_iter().next().context("OBJ path socket")?;
        engine.set_json(path, "default_value", serde_json::json!("//does-not-exist/wavefront.obj"))?;
        let geometry = engine.collection_items(import, "outputs")?.into_iter().next().context("OBJ instances socket")?;
        let output = engine.create_node(tree, "NodeGroupOutput", "Group Output")?;
        let target = engine.create_input_socket(output, "NodeSocketGeometry", "Geometry", "Geometry")?;
        engine.create_link(tree, import, geometry, output, target)?;
        let modifier = engine.create_modifier(cube, "NODES", "Nodes")?;
        engine.set_ptr(modifier, "node_group", Some(tree))?;
        engine.depsgraph_update()?;

        assert!(engine.warnings().iter().any(|warning| {
            warning.contains("'Nodes' (NODES)") && warning.contains("GeometryNodeImportOBJ") &&
                warning.contains("cannot open geometry") && warning.contains("wavefront.obj")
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
            ].into(),
            corner_verts: vec![0, 1, 2, 3, 0, 1, 4, 5].into(),
            face_offsets: vec![0, 4, 8].into(),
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
        mesh.corner_verts = vec![0, 1, 2, 3, 0, 4, 5, 0, 5, 6, 0, 6, 4, 4, 6, 5].into();
        mesh.face_offsets = vec![0, 4, 7, 10, 13, 16].into();
        let result = evaluate(&mesh, &[op], &mut 4096)?;
        assert_eq!(result.positions[0], [0.; 3]);
        assert!((result.positions[4][0] + 5. / 12.).abs() < 1e-6);
        Ok(())
    }

    #[test]
    fn subdivision_distinguishes_single_from_uniform_edge_selection() -> Result<()> {
        let mut mesh = Mesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]].into(),
            edges: vec![[0, 1], [1, 2], [2, 3], [3, 0]].into(),
            corner_edges: vec![0, 1, 2, 3].into(),
            corner_verts: vec![0, 1, 2, 3].into(),
            face_offsets: vec![0, 4].into(),
            ..Default::default()
        };
        let op = Step::Subdivision(
            Modifier::Subsurf(ba_geonodes_gpu::Subsurf { levels: 1, simple: true }), 3,
        );
        for (single, selected) in [(false, 8), (true, 12)] {
            let mut layer = ba_blend::mesh::AttributeLayer::from_bools(
                ".select_edge", MeshDomain::Edge, &[true; 4],
            );
            layer.single = single;
            mesh.set_layer(layer);
            let result = evaluate_keeping_order(&mesh, std::slice::from_ref(&op), &mut 4096)?;
            let layer = result.layer(".select_edge").context("missing selection layer")?;
            assert_eq!(result.edges.len(), 12);
            assert_eq!(layer.bools().iter().filter(|&&on| on).count(), selected);
            assert_eq!(layer.single, single);
        }
        Ok(())
    }

    #[test]
    fn object_mirror_welds_only_corresponding_seam_vertices() -> Result<()> {
        let mesh = Mesh {
            positions: vec![[1.001, 0., 0.], [1.001, 0.001, 0.], [2., 0., 0.]].into(),
            face_offsets: vec![0, 3].into(),
            corner_verts: vec![0, 1, 2].into(),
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
            &[Step::Reflection(matrix, Some(0.01), true, None)],
            &mut 64,
        )?;
        assert_eq!(
            out.positions,
            [[1., 0., 0.], [1., 0.001, 0.], [2., 0., 0.], [0., 0., 0.]]
        );
        assert_eq!(out.corner_verts, [0, 1, 2, 0, 3, 1]);
        assert_eq!(out.uvs[4], mesh.uvs[2]);
        assert_eq!(
            polygon_mesh(&mesh, &[Step::Reflection(matrix, Some(0.), true, None)], &mut 64)?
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
            face_offsets: vec![0].into(),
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
            positions: vec![[0., 0., 0.], [1., 0., 0.], [2., 2., 0.], [0., 1., 0.]].into(),
            corner_verts: vec![0, 1, 2, 3].into(),
            face_offsets: vec![0, 4].into(),
            material_indices: vec![3].into(),
            sharp_face: vec![true].into(),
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
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]].into(),
            corner_verts: vec![0, 1, 2].into(),
            face_offsets: vec![0, 3].into(),
            material_indices: vec![0].into(),
            uvs: vec![[0., 0.], [1., 0.], [0., 1.]].into(),
            ..Mesh::default()
        };
        let settings = solidify_extrude::Settings {
            flag: solidify_extrude::RIM_FLAG | solidify_extrude::EVEN_FLAG,
            offset: 0.2,
            ..Default::default()
        };
        let mut budget = 1000;
        let output = solidify_extrude::build(&settings, 0, &mesh, false, &mut budget)?;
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
