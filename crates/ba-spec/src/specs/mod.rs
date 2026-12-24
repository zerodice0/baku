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

pub(crate) fn command(name: &str) -> Option<&'static CommandSpec> {
    let prefix = name.split_once('.')?.0;
    let candidates = match prefix {
        "session" => family!(|| normalize(session::specs())),
        "anim" | "rig" => family!(|| normalize(anim::specs())),
        "snapshot" => family!(|| normalize(snapshot::specs())),
        "scene" if name == "scene.lint" => family!(|| normalize(vec![spatial::lint_spec()])),
        "spatial" => family!(|| normalize(vec![
            spatial::clearance_spec(),
            spatial::section_spec(),
            spatial::lasso_spec(),
        ])),
        _ if prefix == "camera" || name == "scene.overlaps" => {
            family!(|| normalize(spatial::specs()))
        }
        "scene" => family!(|| normalize(scene::specs())),
        "config" => family!(|| normalize(config::specs())),
        "job" => family!(|| normalize(jobs::specs())),
        "macro" => family!(|| normalize(macros::specs())),
        "mesh" => family!(|| normalize(mesh::specs())),
        "mocap" => family!(|| normalize(mocap::specs())),
        "render" => family!(|| normalize(render::specs())),
        "bake" => family!(|| normalize(bake::specs())),
        "rigid" => family!(|| normalize(rigid::specs())),
        "asset" => family!(|| normalize(asset::specs())),
        "export" => family!(|| normalize(vec![asset::glb()])),
        "image" => family!(|| normalize(image::specs())),
        "texture" => family!(|| normalize(texture::specs())),
        "schema" => family!(|| normalize(schema::specs())),
        "script" => family!(|| normalize(script::specs())),
        "program" => family!(|| normalize(program::specs())),
        "snow" => family!(|| normalize(vec![bake::snow_spec()])),
        _ => return None,
    };
    candidates.iter().find(|s| s.name == name)
}

pub fn find_spec(name: &str) -> Option<CommandSpec> {
    command(name).cloned()
}

pub(crate) fn script_function(name: &str) -> Option<&'static CommandSpec> {
    let candidates = match name.split_once('.')?.0 {
        "bulk" => family!(bulk::specs),
        "cloth" => family!(bake::cloth_functions),
        "softbody" => family!(bake::softbody_functions),
        _ => return None,
    };
    candidates.iter().find(|s| s.name == name)
}

/// script.run's functions with an argument schema (bulk.*): described like commands, never
/// dispatched as one.
pub fn script_functions() -> Vec<CommandSpec> {
    let mut functions = bulk::specs();
    functions.extend(bake::cloth_functions());
    functions.extend(bake::softbody_functions());
    functions
}

pub fn all_specs() -> Vec<CommandSpec> {
    let mut out = Vec::new();
    out.extend(session::specs());
    out.extend(anim::specs());
    out.extend(snapshot::specs());
    out.extend(scene::specs());
    out.extend(config::specs());
    out.extend(jobs::specs());
    out.extend(macros::specs());
    out.extend(mesh::specs());
    out.extend(mocap::specs());
    out.extend(program::specs());
    out.extend(render::specs());
    out.extend(bake::specs());
    out.extend(rigid::specs());
    out.extend(asset::specs());
    out.push(asset::glb());
    out.extend(image::specs());
    out.extend(schema::specs());
    out.extend(script::specs());
    out.extend(spatial::specs());
    out.extend(texture::specs());
    normalize(out)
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
