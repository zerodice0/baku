//! The operators whose body is the session's own file reader or writer rather than a script:
//! BVH, SVG and UV-layout files, FBX and glTF scenes, and the Cycles file tools. `bpy.ops`
//! sends each here once the run's policy let it through; the table below is where a reader or
//! writer is bound to its operator.

use super::fs::{FileTracking, Jail};
use ba_core::dom::NativeEngine;
use ba_protocol::CommandError;
use serde_json::{Map, Value};

#[path = "ops/multires_io.rs"]
mod multires_io;

/// What a bound entry point is given: the document, the run's file roots and journal, and
/// the operator's arguments as it was called with them.
pub struct HostIoCall<'a> {
    pub engine: &'a mut NativeEngine,
    pub jail: &'a Jail,
    pub files: &'a mut dyn FileTracking,
    pub kwargs: &'a Map<String, Value>,
    pub overrides: Value,
    pub active_object: Option<ba_core::dom::Handle>,
    pub selected_objects: Option<Vec<ba_core::dom::Handle>>,
}

/// An entry point: it reads and writes under the jail, journals what it writes, and returns
/// the operator's result (`{"status": "FINISHED", ...}`).
pub type HostIo = fn(&mut HostIoCall<'_>) -> Result<Value, CommandError>;

/// One operator: its id, the entry point that serves it, and what a program can call until
/// that is bound.
pub(super) struct Binding {
    pub(super) op: &'static str,
    pub(super) entry: &'static str,
    pub(super) bound: Option<HostIo>,
    pub(super) meanwhile: &'static str,
}

const fn unbound(op: &'static str, entry: &'static str, meanwhile: &'static str) -> Binding {
    Binding {
        op,
        entry,
        bound: None,
        meanwhile,
    }
}

const fn bound(
    op: &'static str,
    entry: &'static str,
    meanwhile: &'static str,
    run: HostIo,
) -> Binding {
    Binding {
        op,
        entry,
        bound: Some(run),
        meanwhile,
    }
}

/// Every host-dispatched operator of the `bl_ops` table. To serve one, set its `bound`.
pub(super) const HOST_IO_BINDINGS: &[Binding] = &[
    bound(
        "object.multires_external_save",
        "Multires external data",
        "Pass a checked filepath under the script root.",
        multires_io::save,
    ),
    bound(
        "object.multires_external_pack",
        "Multires external data",
        "Load the Multires displacement file into the mesh.",
        multires_io::pack,
    ),
    bound(
        "import_anim.bvh",
        "native_assets_ops::bvh::import",
        "Build the armature and its keys with D and keyframe_insert.",
        crate::native_assets_ops::bvh::import,
    ),
    bound(
        "export_anim.bvh",
        "native_assets_ops::bvh::export",
        "Write the file with fs.write from the armature's bones and keys.",
        crate::native_assets_ops::bvh::export,
    ),
    bound(
        "import_curve.svg",
        "native_assets_ops::svg::import",
        "Read the file with fs.read and build the curves with D.",
        crate::native_assets_ops::svg::import,
    ),
    bound(
        "uv.export_layout",
        "native_assets_ops::uv_layout::export",
        "Read the UV map with bulk.mesh_read and write the layout with fs.write.",
        crate::native_assets_ops::uv_layout::export,
    ),
    bound(
        "import_scene.fbx",
        "asset.import",
        "Call ba.asset.import with the file's path.",
        crate::handlers::asset_operators::import_scene_fbx,
    ),
    bound(
        "export_scene.fbx",
        "asset.export",
        "Call ba.asset.export with the file's path.",
        crate::handlers::asset_operators::export_scene_fbx,
    ),
    bound(
        "import_scene.gltf",
        "asset.import",
        "Call ba.asset.import with the file's path.",
        crate::handlers::asset_operators::import_scene_gltf,
    ),
    bound(
        "export_scene.gltf",
        "asset.export",
        "Call ba.export.glb with the file's path.",
        crate::handlers::asset_operators::export_scene_gltf,
    ),
    bound(
        "wm.link",
        "asset.load",
        "Use D.libraries.load with link: true.",
        crate::handlers::asset_operators::wm_link,
    ),
    bound(
        "wm.append",
        "asset.load",
        "Use D.libraries.load.",
        crate::handlers::asset_operators::wm_append,
    ),
    bound(
        "wm.lib_reload",
        "Library.reload",
        "Call reload() on the library data-block.",
        crate::handlers::asset_operators::wm_lib_reload,
    ),
    bound(
        "object.make_override_library",
        "ID.override_hierarchy_create",
        "Use override_hierarchy_create on the linked data-block.",
        crate::handlers::asset_operators::object_make_override,
    ),
    bound(
        "file.pack_libraries",
        "library::pack",
        "Use file.pack_libraries() to pack external blend libraries.",
        crate::handlers::asset_operators::file_pack_libraries,
    ),
    bound(
        "file.unpack_libraries",
        "Library.unpack",
        "Call unpack() on the library data-block.",
        crate::handlers::asset_operators::file_unpack_libraries,
    ),
    bound(
        "wm.ply_import",
        "asset.import",
        "Call ba.asset.import with the .ply path.",
        crate::handlers::asset_operators::wm_ply_import,
    ),
    bound(
        "wm.ply_export",
        "asset.export",
        "Call ba.asset.export with the .ply path.",
        crate::handlers::asset_operators::wm_ply_export,
    ),
    bound(
        "wm.obj_import",
        "asset.import",
        "Call ba.asset.import with the .obj path.",
        crate::handlers::asset_operators::wm_obj_import,
    ),
    bound(
        "wm.obj_export",
        "asset.export",
        "Call ba.asset.export with the .obj path.",
        crate::handlers::asset_operators::wm_obj_export,
    ),
    bound(
        "wm.stl_import",
        "asset.import",
        "Call ba.asset.import with the .stl path.",
        crate::handlers::asset_operators::wm_stl_import,
    ),
    bound(
        "wm.stl_export",
        "asset.export",
        "Call ba.asset.export with the .stl path.",
        crate::handlers::asset_operators::wm_stl_export,
    ),
    bound(
        "wm.fbx_import",
        "asset.import",
        "Call ba.asset.import with the .fbx path.",
        crate::handlers::asset_operators::wm_fbx_import,
    ),
    bound(
        "wm.fbx_export",
        "asset.export",
        "Call ba.asset.export with the .fbx path.",
        crate::handlers::asset_operators::wm_fbx_export,
    ),
    bound(
        "wm.alembic_import",
        "asset.import",
        "Call ba.asset.import with the .abc path.",
        crate::handlers::asset_operators::wm_alembic_import,
    ),
    bound(
        "wm.alembic_export",
        "asset.export",
        "Call ba.asset.export with the .abc path.",
        crate::handlers::asset_operators::wm_alembic_export,
    ),
    bound(
        "wm.usd_import",
        "asset.import",
        "Call ba.asset.import with the .usd, .usda, .usdc or .usdz path.",
        crate::handlers::asset_operators::wm_usd_import,
    ),
    bound(
        "wm.usd_export",
        "asset.export",
        "Call ba.asset.export with the .usd, .usda, .usdc or .usdz path.",
        crate::handlers::asset_operators::wm_usd_export,
    ),
    bound(
        "object.bake",
        "render_bake::bpy_bake",
        "Call ba bake or bake into an image with a native renderer.",
        crate::render_bake::bpy_bake,
    ),
    bound(
        "object.bake_image",
        "render_bake::bpy_bake_image",
        "Call ba bake or bake into an image with a native renderer.",
        crate::render_bake::bpy_bake_image,
    ),
    bound("object.simulation_nodes_cache_bake", "simulation cache", "Use ba.bake.physics with GEONODES.", crate::native_physics_bake_ops::simzone::bpy_bake),
    bound("object.simulation_nodes_cache_calculate_to_frame", "simulation cache", "Set the scene frame to evaluate a simulation.", crate::native_physics_bake_ops::simzone::bpy_calculate),
    bound("object.simulation_nodes_cache_delete", "simulation cache", "Use ba.bake.clear with GEONODES.", crate::native_physics_bake_ops::simzone::bpy_delete),
    bound("object.geometry_node_bake_single", "simulation cache", "Bake a single Geometry Nodes state.", crate::native_physics_bake_ops::simzone::bpy_bake_single),
    bound("object.geometry_node_bake_delete_single", "simulation cache", "Free a single Geometry Nodes state.", crate::native_physics_bake_ops::simzone::bpy_delete_single),
    unbound(
        "cycles.denoise_animation",
        "the render commands",
        "Denoise with ba.render.frame or ba.render.sequence.",
    ),
    unbound(
        "cycles.merge_images",
        "the render commands",
        "Render the passes in one ba.render.frame call.",
    ),
];

/// The binding of a host-dispatched operator, by its canonical id.
pub(super) fn binding(op: &str) -> Option<&'static Binding> {
    HOST_IO_BINDINGS.iter().find(|binding| binding.op == op)
}

impl Binding {
    /// Why the operator cannot run while nothing is bound to it, and what to call instead.
    pub(super) fn unavailable(&self) -> String {
        format!(
            "bpy.ops.{} is not available: its body ({}) is not bound to this host yet. {}",
            self.op, self.entry, self.meanwhile
        )
    }
}
