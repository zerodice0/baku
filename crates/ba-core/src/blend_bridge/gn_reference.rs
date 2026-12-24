//! Upstream GN reference for parity cases deferred to the geometry lane.
//! Product scenes use eval::nodes_mesh exclusively.
#[path = "gn_reference/gn_curves.rs"]
pub mod gn_curves;
#[path = "gn_reference/gn_mesh_ops.rs"]
pub mod gn_mesh_ops;
#[path = "gn_reference/gn_volume.rs"]
pub mod gn_volume;
#[path = "gn_reference/gn_zones.rs"]
pub mod gn_zones;
#[path = "gn_reference/mesh_nodes.rs"]
pub mod mesh_nodes;
#[path = "gn_reference/nodes_mesh.rs"]
pub mod nodes_mesh;
#[path = "gn_reference/gn_blur.rs"]
pub mod gn_blur;
#[path = "gn_reference/gn_distribute.rs"]
pub mod gn_distribute;
#[path = "gn_reference/gn_drivers.rs"]
pub mod gn_drivers;
#[path = "gn_reference/gn_instances.rs"]
pub mod gn_instances;
#[path = "gn_reference/gn_merge.rs"]
pub mod gn_merge;
#[path = "gn_reference/gn_textures.rs"]
pub mod gn_textures;
#[path = "gn_reference/mesh_subdiv.rs"]
pub mod mesh_subdiv;
#[path = "gn_parity_tests.rs"]
mod gn_parity_tests;

use super::{self as eval, geometry, node_noise, stack_geometry};
use anyhow::{Context, Result};
use ba_scene_graph::Mesh as RenderMesh;
use ba_blend::{Blend, mesh::Mesh};
use nodes_mesh::NodesContext;

fn charge(remaining: &mut usize, cost: usize) -> Result<()> {
    *remaining = remaining.checked_sub(cost).context("scene modifier work limit")?;
    Ok(())
}

fn fork_context<'a>(nodes: &NodesContext<'a>) -> eval::NodesContext<'a> {
    let context = eval::NodesContext::new(nodes.objects, nodes.skins, nodes.worlds, nodes.poses);
    let context = if let Some(dir) = nodes.base_dir { context.with_simzone_dir(dir) } else { context };
    if let Some(meshes) = nodes.cache_meshes { context.with_cache_meshes(meshes) } else { context }
}

fn target_mesh(file: &Blend<'_>, old: u64, remaining: &mut usize, nodes: &NodesContext<'_>) -> Result<Mesh> {
    eval::target_mesh(file, old, remaining, &fork_context(nodes))
}

fn target_geometry(file: &Blend<'_>, old: u64, remaining: &mut usize, nodes: &NodesContext<'_>) -> Result<RenderMesh> {
    eval::target_geometry(file, old, remaining, &fork_context(nodes))
}
