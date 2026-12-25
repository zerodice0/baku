pub mod anim;
pub mod asset;
pub mod bake;
pub mod bulk;
pub mod config;
pub mod image;
pub mod jobs;
pub mod macros;
pub mod mesh;
pub mod mocap;
pub mod program;
pub mod render;
pub mod rigid;
pub mod scene;
pub mod schema;
pub mod script;
pub mod session;
pub mod snapshot;
pub mod spatial;
pub mod texture;

use crate::job_options;
use crate::schema::CommandSpec;
use std::sync::LazyLock;

/// The lookup tables are fixed data; requests cannot insert cache entries.
macro_rules! family {
    ($build:expr) => {{
        static SPECS: LazyLock<Vec<CommandSpec>> = LazyLock::new($build);
        SPECS.as_slice()
    }};
}

fn normalize(specs: Vec<CommandSpec>) -> Vec<CommandSpec> {
    specs.into_iter().map(with_render_status).map(job_options::merge_into).collect()
}

macro_rules! commands {
    ($($family:ident => ($build:expr, $prefix:pat)),+ $(,)?) => {
        fn command_family(name: &str) -> Option<&'static [CommandSpec]> {
            if matches!(name, "scene.lint" | "scene.overlaps") {
                return Some(spatial_family());
            }
            Some(match name.split_once('.')?.0 {
                $($prefix => $family(),)+
                _ => return None,
            })
        }

        pub(crate) fn command_specs() -> impl Iterator<Item = &'static CommandSpec> {
            [$($family()),+].into_iter().flatten()
        }

        $(fn $family() -> &'static [CommandSpec] {
            family!(|| normalize($build))
        })+
    };
}

commands! {
    session_family => (session::specs(), "session"),
    anim_family => (anim::specs(), "anim" | "rig"),
    snapshot_family => (snapshot::specs(), "snapshot"),
    scene_family => (scene::specs(), "scene"),
    config_family => (config::specs(), "config"),
    jobs_family => (jobs::specs(), "job"),
    macro_family => (macros::specs(), "macro"),
    mesh_family => (mesh::specs(), "mesh"),
    mocap_family => (mocap::specs(), "mocap"),
    program_family => (program::specs(), "program"),
    render_family => (render::specs(), "render"),
    bake_family => (bake::specs(), "bake" | "snow"),
    rigid_family => (rigid::specs(), "rigid"),
    asset_family => (asset::specs(), "asset"),
    export_family => (vec![asset::glb()], "export"),
    image_family => (image::specs(), "image"),
    schema_family => (schema::specs(), "schema"),
    script_family => (script::specs(), "script"),
    spatial_family => (spatial::specs(), "spatial" | "camera"),
    texture_family => (texture::specs(), "texture"),
}

pub(crate) fn command(name: &str) -> Option<&'static CommandSpec> {
    command_family(name)?.iter().find(|s| s.name == name)
}

pub fn find_spec(name: &str) -> Option<CommandSpec> {
    command(name).cloned()
}

fn function_family(name: &str) -> Option<&'static [CommandSpec]> {
    Some(match name {
        "bulk" => family!(bulk::specs),
        "cloth" => family!(bake::cloth_functions),
        "softbody" => family!(bake::softbody_functions),
        _ => return None,
    })
}

pub(crate) fn script_function(name: &str) -> Option<&'static CommandSpec> {
    function_family(name.split_once('.')?.0)?.iter().find(|s| s.name == name)
}

pub(crate) fn script_function_specs() -> impl Iterator<Item = &'static CommandSpec> {
    ["bulk", "cloth", "softbody"].into_iter().filter_map(function_family).flatten()
}

/// script.run's functions with an argument schema (bulk.*): described like commands, never
/// dispatched as one.
pub fn script_functions() -> Vec<CommandSpec> {
    script_function_specs().cloned().collect()
}

pub fn all_specs() -> Vec<CommandSpec> {
    command_specs().cloned().collect()
}

/// Commands that can take a GPU slot for rendering or a fluid solve (see
/// `ba_commands::handlers::gpu`).
pub const GPU_SLOT_COMMANDS: &[&str] = &[
    "render.frame",
    "render.contact_sheet",
    "render.sequence",
    "bake.physics",
    "rigid.solve",
    "script.run",
    "program.run",
];

/// Commands whose result says where its time went (`ba_commands::phases`).
pub const PHASE_COMMANDS: &[&str] = &[
    "spatial.clearance",
    "render.frame",
    "render.contact_sheet",
    "render.sequence",
];

/// Add the optional renderer fields on just the commands that can return them.
fn with_render_status(mut spec: CommandSpec) -> CommandSpec {
    let inspect = matches!(
        spec.name.as_str(),
        "session.open" | "session.reset" | "session.save" | "snapshot.restore" | "asset.load"
    );
    let phases = PHASE_COMMANDS.contains(&spec.name.as_str());
    if !inspect && !phases && !GPU_SLOT_COMMANDS.contains(&spec.name.as_str()) {
        return spec;
    }
    // The top-level properties, or each oneOf branch's.
    let schema = &mut spec.result_schema;
    let branches: Vec<&mut serde_json::Value> = match schema.get("oneOf") {
        Some(_) => schema["oneOf"]
            .as_array_mut()
            .into_iter()
            .flatten()
            .collect(),
        None => vec![schema],
    };
    for branch in branches {
        let Some(props) = branch
            .get_mut("properties")
            .and_then(serde_json::Value::as_object_mut)
        else {
            continue;
        };
        if phases {
            for (key, description) in [
                (
                    "queue_wait_ms",
                    "Session queue (before elapsed_ms) plus GPU admission. Compact sheets and sequences omit gpu_wait_ms under 1 ms but include it here.",
                ),
                (
                    "eval_ms",
                    "Setup outside execution and waits: flushing edits, renderer startup and sync, staging, frame seeks and mesh evaluation.",
                ),
                (
                    "exec_ms",
                    "Render through output (including Blender's internal render sync), image composition and encoding, or BVH measurement.",
                ),
            ] {
                props.insert(
                    key.into(),
                    serde_json::json!({"type":"number","minimum":0,"description":description}),
                );
            }
            if spec.name == "spatial.clearance" {
                continue;
            }
        }
        if matches!(
            spec.name.as_str(),
            "session.open"
                | "session.save"
                | "render.frame"
                | "render.sequence"
                | "render.contact_sheet"
        ) {
            for (key, kind) in [
                ("canonical_path", "string"),
                ("blake3", "string"),
                ("shot", "string"),
                ("resolved_shot", "string"),
                ("stale_scene", "object"),
                ("source_warnings", "array"),
                ("stale_dependencies", "array"),
                ("auto_bake_skipped", "string"),
                ("auto_baked", "array"),
            ] {
                props.insert(key.into(), serde_json::json!({"type":kind}));
            }
        }
        if inspect {
            props.insert("render_input_error".into(),serde_json::json!({"type":"string","description":"Input inspection failed. Editing succeeded but GPU rendering is unavailable."}));
            continue;
        }
        if matches!(
            spec.name.as_str(),
            "render.contact_sheet" | "render.sequence"
        ) {
            props.insert("farm_ineligibility".into(), serde_json::json!({
                "type":"object",
                "description":"Why the farm could not delegate this render. Byte counts describe the worker quota or disk preflight.",
                "properties": {
                    "reason":{"type":"string"},
                    "worker":{"type":"string"},
                    "error_code":{"type":"string"},
                    "detail":{"type":"string"},
                    "required_bytes":{"type":"integer","minimum":0},
                    "available_bytes":{"type":"integer","minimum":0},
                    "missing_bytes":{"type":"integer","minimum":0},
                    "estimated_worker_s":{"type":"number","minimum":0},
                    "remaining_local_s":{"type":"number","minimum":0},
                    "mae_milli":{"type":"integer","minimum":0},
                    "p99_99":{"type":"integer","minimum":0,"maximum":255},
                    "outliers_gt32":{"type":"integer","minimum":0},
                    "max":{"type":"integer","minimum":0}
                },
                "required":["reason"],
                "additionalProperties":false
            }));
        }
        if matches!(
            spec.name.as_str(),
            "render.frame" | "render.sequence" | "render.contact_sheet"
        ) {
            props.insert("device_fallback_reason".into(), serde_json::json!({"type":"string","description":"Why Cycles AUTO used CPU, also included in warnings."}));
        }
        if spec.name == "render.sequence" {
            props.insert("frame_reuse".into(), serde_json::json!({
                "type":"object",
                "description":"Whether persistent frame reuse was eligible, and the first reason it was disabled.",
                "properties":{"enabled":{"type":"boolean"},"reason":{"type":["string","null"]}},
                "required":["enabled","reason"],
                "additionalProperties":false
            }));
        }
        props.insert(
            "kernel_compile_ms".into(),
            serde_json::json!({"type":"number", "description":"Wait for initial Cycles GPU kernel compilation, only when nonzero. Excluded from script.run timeout_ms."}),
        );
        props.insert(
            "gpu_wait_ms".into(),
            serde_json::json!({
                "type": "number",
                "description": "Time queued for a GPU slot and free VRAM. Excludes renderer startup, residency wait and scene sync. Absent without slot admission."
            }),
        );
        props.insert(
            "gpu_slot".into(),
            serde_json::json!({
                "type": "object",
                "description": "The GPU slot held while rendering, released when the call returned. Present with gpu_wait_ms.",
                "properties": {
                    "slot": {"type": "integer", "minimum": 1, "description": "1-based slot number."},
                    "slots": {"type": "integer", "minimum": 1, "description": "config.gpu_slots."},
                    "lock": {"type": "string", "description": "Slot lock file ('<gpu_slot_prefix>-<slot>.lock')."},
                    "waited_for": {"type": ["string", "null"], "enum": ["slot", "vram", null], "description": "What it queued for last. slot: all slots taken. vram: free VRAM below gpu_min_free_mib. null: granted at once."},
                    "min_free_mib": {"type": "integer", "description": "config.gpu_min_free_mib."},
                    "free_vram_mib": {"type": ["integer", "null"], "description": "Free VRAM of the card when the slot was granted; null when not checked."},
                    "reserved_mib": {"type": ["integer", "null"], "description": "VRAM this render reserved: the session's expected peak minus what it already held. null when not checked."},
                    "others_reserved_mib": {"type": ["integer", "null"], "description": "VRAM the other running renders still had reserved when this one was admitted. null when not checked."},
                    "vram_check": {"type": "string", "enum": ["off", "ok", "unknown"], "description": "off: gpu_min_free_mib is 0. ok: free VRAM reached it. unknown: VRAM not measurable on this machine, so not checked."},
                    "warnings": {"type": "array", "items": {"type": "object"}, "description": "VRAM_UNKNOWN once per daemon when gpu_min_free_mib is set but VRAM cannot be measured."}
                },
                "required": ["slot", "slots", "lock", "waited_for", "min_free_mib", "free_vram_mib", "reserved_mib", "others_reserved_mib", "vram_check", "warnings"],
                "additionalProperties": false
            }),
        );
    }
    spec
}
