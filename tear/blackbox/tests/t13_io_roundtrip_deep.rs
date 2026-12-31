//! T13 deep: .blend, .glb/.gltf, .usd/.usda, .obj, .stl, .ply, and .fbx round-trip parity.
#![cfg(unix)]

#[path = "common_g2/mod.rs"]
mod shared;

mod common {
    pub use super::shared::*;
    use ba_tear_bb::Sandbox;
    use serde_json::Value;

    pub(super) fn run_blood(
        sb: &Sandbox,
        session: &str,
        script: &str,
        reset: bool,
        args: &[(String, String)],
        prop: &str,
    ) -> Value {
        if reset {
            // Exact export oracles describe just the objects authored by the fixture.
            reset_scene(sb, session, prop);
        }
        super::shared::run_blood(sb, session, script, false, args, prop)
    }

    pub(super) fn only_mesh_name(sb: &Sandbox, session: &str, prop: &str) -> String {
        let detail = rpc_ok(
            sb, session, "scene.inspect",
            serde_json::json!({"detail": true, "type_filter": ["MESH"]}), prop,
        );
        let meshes = detail["objects"].as_array().expect("scene object rows");
        assert_eq!(meshes.len(), 1, "{prop}: expected exactly one mesh: {meshes:?}");
        meshes[0]["name"].as_str().expect("mesh name").to_owned()
    }
}

#[path = "t13_io_roundtrip_deep/s01_blend_fidelity.rs"]
mod s01_blend_fidelity;
#[path = "t13_io_roundtrip_deep/s02_gltf_geom_pbr.rs"]
mod s02_gltf_geom_pbr;
#[path = "t13_io_roundtrip_deep/s03_gltf_rig_anim_morph.rs"]
mod s03_gltf_rig_anim_morph;
#[path = "t13_io_roundtrip_deep/s04_usd_obj_stl_ply.rs"]
mod s04_usd_obj_stl_ply;
#[path = "t13_io_roundtrip_deep/s05_fbx_cross_corrupt.rs"]
mod s05_fbx_cross_corrupt;
