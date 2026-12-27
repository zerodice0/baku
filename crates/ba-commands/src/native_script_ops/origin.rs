//! Where a program came from and what that lets it reach.
//!
//! A caller's own program has the session's authority. A program a .blend carries (a Text
//! data-block run on request, or a file's registered blocks) gets a closed profile of in-memory
//! scene editing. The profile is read at the host boundary below JavaScript: the command
//! dispatch, `bpy.ops`, the data functions that read files and the file helpers.

use ba_protocol::{CommandError, ErrorCode};
use serde_json::json;
use std::path::PathBuf;

/// Where the program being run came from, which is what decides its capabilities.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ScriptOrigin {
    /// The caller's own program: `script.run` with code or a path.
    Caller,
    /// A Text data-block the caller named (`script.run` with `text`): the program is the file's.
    BlendText,
    /// A file's registered Text data-blocks (`session.open` with `run_scripts`).
    BlendAutoRun,
}

impl ScriptOrigin {
    /// Whether the program is carried in the .blend rather than sent by the caller.
    pub fn is_file_carried(self) -> bool {
        !matches!(self, ScriptOrigin::Caller)
    }

    /// Whether a program from this origin may run the ba command `cmd`: the caller's may run any,
    /// a file's only the roots in [`FILE_SCRIPT_ALLOWED_ROOTS`].
    pub fn permits_command(self, cmd: &str) -> bool {
        if !self.is_file_carried() {
            return true;
        }
        let root = cmd.split('.').next().unwrap_or("");
        if FILE_SCRIPT_DENIED_ROOTS.contains(&root) {
            return false;
        }
        FILE_SCRIPT_ALLOWED_ROOTS.contains(&root)
    }

    /// The origin's name in an error.
    pub fn as_str(self) -> &'static str {
        match self {
            ScriptOrigin::Caller => "caller",
            ScriptOrigin::BlendText => "blend_text",
            ScriptOrigin::BlendAutoRun => "blend_autorun",
        }
    }
}

/// The command roots a program carried in a .blend may reach: reading and editing the open scene
/// in memory.
pub const FILE_SCRIPT_ALLOWED_ROOTS: &[&str] = &[
    "animation",
    "bulk",
    "camera",
    "collection",
    "inspect",
    "light",
    "material",
    "mesh",
    "modifier",
    "node",
    "object",
    "rig",
    "scene",
    "schema",
];

/// The command roots a program carried in a .blend is refused, named so a denial says which
/// capability was asked for (and so a future root cannot be allowed by omission).
pub const FILE_SCRIPT_DENIED_ROOTS: &[&str] = &[
    "asset",
    "bake",
    "config",
    "job",
    "jobs",
    "preferences",
    "render",
    "script",
    "session",
    "snapshot",
    "tasks",
];

/// The code a refused capability reports, under the wire's `SCRIPT_ERROR`.
pub const PERMISSION_DENIED: &str = "PERMISSION_DENIED";

/// A refused capability of a program carried in a .blend, as the error the host boundary returns.
pub fn denied(capability: &str, origin: ScriptOrigin, reason: &str) -> CommandError {
    CommandError::new(
        ErrorCode::ScriptError,
        format!(
            "{}: {} script may not {capability}: {reason}",
            PERMISSION_DENIED,
            origin.as_str()
        ),
    )
    .with_hint(
        "A program carried in a .blend runs with a closed profile: it reads and edits the open scene in memory (D, C, bpy.ops on scene data, scene/mesh/camera/schema commands) and has no configuration, session lifecycle, file access, render or snapshot authority. Send the program with script.run code or path for the session's full authority.",
    )
    .with_details(json!({
        "code": PERMISSION_DENIED,
        "capability": capability,
        "origin": origin.as_str(),
    }))
}

/// Canonical lowercase `category.name` form of an operator identifier (surrounding whitespace,
/// mixed case and the `CATEGORY_OT_name` form).
pub fn canonical_operator(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some((cat, name)) = trimmed.split_once("_OT_") {
        format!("{}.{}", cat.to_ascii_lowercase(), name.to_ascii_lowercase())
    } else {
        trimmed.to_ascii_lowercase()
    }
}

/// The operators that replace the open file or the preferences.
const FILE_LIFECYCLE_OPS: &[&str] = &[
    "wm.open_mainfile",
    "wm.recover_last_session",
    "wm.recover_auto_save",
    "wm.read_factory_settings",
    "wm.read_factory_userpref",
    "wm.read_homefile",
    "wm.read_userpref",
    "wm.save_as_mainfile",
    "wm.save_mainfile",
    "wm.save_userpref",
    "wm.revert_mainfile",
    "wm.save_auto_save",
    "wm.save_homefile",
    "wm.read_history",
    "wm.clear_recent_files",
    "wm.clear_recent_projects",
];

/// The operator roots that render or bake for output.
const FILE_DENIED_OP_ROOTS: &[&str] = &["bake", "render"];

/// The operators that read or write a file of their own.
const FILE_IO_OPS: &[&str] = &[
    "cycles.denoise_animation",
    "cycles.merge_images",
    "export_anim.bvh",
    "export_scene.fbx",
    "export_scene.gltf",
    "file.pack_libraries",
    "file.unpack_libraries",
    "image.import_as_mesh_planes",
    "import_anim.bvh",
    "import_curve.svg",
    "import_scene.fbx",
    "import_scene.gltf",
    "object.make_override_library",
    "poselib.copy_as_asset",
    "poselib.paste_asset",
    "sequencer.image_strip_add",
    "sequencer.movie_strip_add",
    "sequencer.sound_strip_add",
    "sequencer.export_subtitles",
    "uv.export_layout",
    "wm.alembic_export",
    "wm.alembic_import",
    "wm.append",
    "wm.fbx_import",
    "wm.lib_reload",
    "wm.link",
    "wm.obj_export",
    "wm.obj_import",
    "wm.stl_export",
    "wm.stl_import",
    "wm.spz_import",
    "wm.usd_export",
    "wm.usd_import",
];

/// The data functions that read or write a file: a program the .blend carries reaches none.
pub(super) const FILE_RNA_FUNCTIONS: &[(&str, &str)] = &[
    ("BlendDataFonts", "load"),
    ("BlendDataImages", "load"),
    ("BlendDataImages", "load_ex"),
    ("BlendDataLibraries", "load"),
    ("BlendDataLibraries", "write"),
    ("BlendDataMovieClips", "load"),
    ("BlendDataSounds", "load"),
    ("BlendDataTexts", "load"),
    ("CacheFile", "reload"),
    ("ID", "asset_generate_preview"),
    ("ID", "make_local"),
    ("Text", "is_modified"),
    ("Image", "frame_duration"),
    ("Image", "pack"),
    ("Image", "reload"),
    ("Image", "save"),
    ("Image", "save_render"),
    ("Image", "unpack"),
    ("Library", "reload"),
    ("Library", "unpack"),
    ("MovieClip", "fps"),
    ("MovieClip", "reload"),
    ("Sound", "pack"),
    ("Sound", "reload"),
    ("Strips", "new_image"),
    ("Strips", "new_movie"),
    ("Strips", "new_sound"),
    ("Text", "write"),
    ("Volume", "reload"),
];

fn denied_operator(canonical: &str) -> Option<&'static str> {
    let root = canonical.split('.').next().unwrap_or("");
    if FILE_DENIED_OP_ROOTS.contains(&root) {
        return Some("it renders or bakes output, which runs the scene for a file it writes");
    }
    if matches!(canonical, "grease_pencil.trace_image" | "file.pack_all" | "file.autopack_toggle" | "image.pack" | "image.unpack") {
        return Some("it can access external files named by the scene, not by a checked filepath");
    }
    if canonical == "object.volume_import" {
        return Some("it opens an external volume file");
    }
    if matches!(canonical, "rigidbody.bake_to_keyframes" | "rigidbody.mass_calculate") {
        return Some("it evaluates collision geometry, which may read external geometry caches");
    }
    for prefix in [
        "object.bake",
        "object.simulation_nodes_cache_",
        "object.geometry_node_bake_",
        "object.lineart_bake_strokes",
        "ptcache.bake",
        "ptcache.free",
        "particles.bake",
    ] {
        if canonical.starts_with(prefix) {
            return Some("it bakes output or frees a baked cache");
        }
    }
    None
}

pub(crate) fn rollback_refused(capability: &str) -> CommandError {
    CommandError::new(
        ErrorCode::ScriptError,
        format!("script.run rollback:true does not support {capability}"),
    )
    .with_hint("Use in-memory scene edits, fs.write, fs.write_bytes or ba.image.save. Run persistent operations separately.")
}

/// The scene operators a `rollback: true` probe may run: everything else can write a cache, the
/// preferences or a file without naming a path.
fn rollback_operator(op: &str) -> bool {
    matches!(
        op.split_once('.'),
        Some(("mesh" | "curve" | "transform" | "uv", _))
            | Some(("dpaint", "type_toggle"))
            | Some(("grease_pencil", "layer_add" | "layer_remove" | "layer_move" | "layer_duplicate" | "layer_mask_add" | "relative_layer_mask_add" | "layer_mask_remove" | "insert_blank_frame" | "set_material" | "stroke_simplify" | "stroke_smooth" | "stroke_subdivide" | "cyclical_set"))
            | Some((
                "object",
                "add"
                    | "text_add"
                    | "camera_add"
                    | "light_add"
                    | "empty_add"
                    | "grease_pencil_add"
                    | "convert"
                    | "join"
                    | "delete"
                    | "duplicate"
                    | "select_all"
                    | "mode_set"
                    | "origin_set"
                    | "transform_apply"
                    | "modifier_add"
                    | "modifier_apply"
                    | "modifier_apply_as_shapekey"
                    | "modifier_remove"
                    | "modifier_move_up"
                    | "modifier_move_down"
                    | "modifier_move_to_index"
                    | "modifier_copy_to_selected"
                    | "modifier_set_active"
                    | "shade_smooth"
                    | "shade_flat"
            ))
    ) && !ba_bl_ops::requires_file_io(op)
}

/// What a run may reach, by the origin it came from.
#[derive(Clone, Debug)]
pub struct Policy {
    pub origin: ScriptOrigin,
    /// Only permit effects covered by the atomic transaction.
    pub rollback: bool,
    /// The run's fs root, when one was given.
    pub root: Option<PathBuf>,
}

impl Policy {
    /// Whether the run is a program a .blend carries, with the closed profile.
    pub fn confined(&self) -> bool {
        self.origin.is_file_carried()
    }

    /// Why this run may not call the ba command `cmd`, if it may not.
    pub fn command_refusal(&self, cmd: &str) -> Option<CommandError> {
        if !self.origin.permits_command(cmd) {
            return Some(denied(
                &format!("run ba.{cmd}"),
                self.origin,
                "the command is outside the closed profile of in-memory scene editing (no configuration, session lifecycle, file, render, bake or snapshot authority)",
            ));
        }
        if self.rollback
            && !matches!(
                cmd,
                "camera.fit"
                    | "camera.project"
                    | "config.get"
                    | "image.save"
                    | "image.stats"
                    | "image.diff"
                    | "export.glb"
                    | "bake.maps"
                    | "texture.project"
                    | "texture.delight"
                    | "texture.extract"
                    | "mesh.bmesh_ops"
                    | "mesh.sculpt_strokes"
                    | "mesh.from_buffers"
                    | "mesh.inspect"
                    | "mesh.compare"
                    | "mesh.evaluate"
                    | "scene.inspect"
                    | "scene.object_inspect"
                    | "scene.overlaps"
                    | "scene.validate"
                    | "schema.describe"
                    | "schema.search"
                    | "session.info"
            )
        {
            return Some(rollback_refused(&format!("ba.{cmd}")));
        }
        None
    }

    /// Why this run may not call the operator `canonical` (see [`canonical_operator`]) with a
    /// file argument `path`, if it may not.
    pub fn operator_refusal(&self, canonical: &str, path: Option<&str>) -> Option<CommandError> {
        if self.confined() && matches!(canonical, "text.run_script" | "script.python_file_run" | "script.reload") {
            return Some(denied(
                &format!("call bpy.ops.{canonical}"),
                self.origin,
                "embedded Python is never executed automatically",
            ));
        }
        if self.rollback && !rollback_operator(canonical) {
            return Some(rollback_refused(&format!("bpy.ops.{canonical}")));
        }
        if !self.confined() {
            return None;
        }
        let call = format!("call bpy.ops.{canonical}");
        if FILE_LIFECYCLE_OPS.contains(&canonical) {
            return Some(denied(
                &call,
                self.origin,
                "it replaces the open file or the preferences; ba.session.open, session.save and session.reset do that for a caller's program",
            ));
        }
        if canonical.starts_with("file.")
            || canonical.starts_with("project.")
            || canonical.contains("_preset_")
            || matches!(canonical, "wm.path_open" | "wm.drop_import_file" | "buttons.file_browse"
                | "buttons.directory_browse" | "scene.freestyle_module_open"
                | "asset.browse_containing_blend_file" | "asset.open_containing_blend_file"
                | "asset.external_asset_rename" | "asset.asset_download" | "asset.assets_download"
                | "asset.library_reload_listing")
        {
            return Some(denied(&call, self.origin, "it accesses host files or configuration"));
        }
        if let Some(reason) = denied_operator(canonical) {
            return Some(denied(&call, self.origin, reason));
        }
        if FILE_IO_OPS.contains(&canonical) || ba_bl_ops::requires_file_io(canonical) {
            let Some(root) = &self.root else {
                return Some(denied(
                    &call,
                    self.origin,
                    "this run has no fs root, so a program the .blend carries touches no file",
                ));
            };
            let inside = path.is_some_and(|path| {
                super::fs::Jail::new(Some(root.clone()), Vec::new(), u64::MAX)
                    .resolve("path", path, false)
                    .is_ok()
            });
            if !inside {
                return Some(denied(
                    &call,
                    self.origin,
                    "its file is outside the run's fs root",
                ));
            }
        }
        None
    }

    /// Why this run may not call the operator `canonical` with the arguments `kwargs`, if it
    /// may not: [`Self::operator_refusal`] on its `filepath`, and for a program the .blend
    /// carries every other way an operator names files.
    pub fn operator_arguments_refusal(
        &self,
        canonical: &str,
        kwargs: &serde_json::Map<String, serde_json::Value>,
    ) -> Option<CommandError> {
        if canonical == "poselib.create_pose_asset"
            && kwargs.get("asset_library_reference").and_then(serde_json::Value::as_str)
                .is_some_and(|library| library != "LOCAL")
        {
            return Some(CommandError::new(
                ErrorCode::ValidationError,
                "poselib.create_pose_asset only supports LOCAL; external asset libraries require writing a separate file",
            ));
        }
        let path = kwargs.get("filepath").and_then(serde_json::Value::as_str);
        if let Some(error) = self.operator_refusal(canonical, path) {
            return Some(error);
        }
        if !self.confined()
            || !(FILE_IO_OPS.contains(&canonical) || ba_bl_ops::requires_file_io(canonical))
        {
            return None;
        }
        let call = format!("call bpy.ops.{canonical}");
        // The one file is `filepath`, checked above: no list, folder or pattern beside it.
        for key in ["files", "directory", "input_filepath", "output_filepath"] {
            if kwargs.get(key).is_some_and(|value| !value.is_null()) {
                return Some(denied(
                    &call,
                    self.origin,
                    "it may name one file, by filepath, under the run's fs root",
                ));
            }
        }
        if let (Some(root), Some(path)) = (&self.root, path) {
            let protected = path.contains(['#', '*'])
                || super::fs::Jail::new(Some(root.clone()), Vec::new(), u64::MAX)
                    .resolve("path", path, false)
                    .is_ok_and(|full| {
                        super::fs::refuse_protected_write("write", path, &full, root).is_err()
                    });
            if protected {
                return Some(denied(
                    &call,
                    self.origin,
                    "its file is a pattern or one of the session's own files",
                ));
            }
        }
        None
    }

    /// Why this run may not call the data function `ty.name`, if it may not.
    pub fn function_refusal(&self, ty: &str, name: &str) -> Option<CommandError> {
        let shown = format!("{ty}.{name}");
        if self.confined() && FILE_RNA_FUNCTIONS.contains(&(ty, name)) {
            return Some(denied(
                &format!("call {shown}"),
                self.origin,
                "it reads or writes a file, which a program the .blend carries may not do",
            ));
        }
        if self.rollback
            && (matches!(name, "save" | "save_render" | "unpack" | "load" | "load_ex" | "reload")
                || (name == "write" && ty != "Text"))
        {
            return Some(rollback_refused(&shown));
        }
        let alternative = match (ty, name) {
            ("Image", "save" | "save_render") if self.root.is_none() => {
                "Set a script.run root or use the image.save command."
            }
            ("BlendDataTexts", "load") if self.root.is_none() => {
                "Set a script.run root or read the body with fs.read and use Text.from_string."
            }
            ("Library", "reload") if self.root.is_none() => {
                "Set a script.run root or reopen the document with session.open."
            }
            ("Image", "unpack") => "Use the image.save command to export the pixels.",
            ("Depsgraph", "debug_relations_graphviz" | "debug_stats_gnuplot")
                if self.root.is_none() =>
            {
                "Set a script.run root; there is no equivalent Baku command."
            }
            ("VolumeGrids", "load") => "There is no equivalent Baku command.",
            ("Strips", "new_sound") if self.root.is_none() => {
                "Set a script.run root or add the source when assembling a render.sequence."
            }
            ("Strips", "new_image" | "new_movie") if self.root.is_none() => {
                "Set a script.run root and verify the source with fs.exists."
            }
            _ => return None,
        };
        Some(CommandError::new(
            ErrorCode::ScriptError,
            format!("{shown} touches files. {alternative}"),
        ).with_details(json!({"code": "RNA_DENIED", "capability": shown})))
    }
}
#[cfg(test)]
mod tests {
    use super::*;

    fn policy(origin: ScriptOrigin, rollback: bool, root: Option<PathBuf>) -> Policy {
        Policy {
            origin,
            rollback,
            root,
        }
    }

    #[test]
    fn a_file_s_program_reaches_only_the_open_roots() {
        for origin in [ScriptOrigin::BlendText, ScriptOrigin::BlendAutoRun] {
            assert!(origin.is_file_carried());
            for root in FILE_SCRIPT_ALLOWED_ROOTS {
                assert!(origin.permits_command(&format!("{root}.anything")));
                assert!(!FILE_SCRIPT_DENIED_ROOTS.contains(root));
            }
            for cmd in [
                "config.set",
                "session.open",
                "render.frame",
                "bake.maps",
                "unknown.x",
                "",
                "scene",
            ] {
                let refused = policy(origin, false, None).command_refusal(cmd);
                assert_eq!(refused.is_some(), cmd != "scene", "{cmd}");
                if let Some(error) = refused {
                    assert_eq!(error.code, ErrorCode::ScriptError);
                    assert!(error.message.starts_with(PERMISSION_DENIED));
                    let details = error.details.unwrap();
                    assert_eq!(details["origin"], origin.as_str());
                    assert_eq!(details["capability"], format!("run ba.{cmd}"));
                }
            }
        }
        let caller = policy(ScriptOrigin::Caller, false, None);
        assert!(caller.command_refusal("session.open").is_none());
        assert!(caller.operator_refusal("wm.save_mainfile", None).is_none());
        assert!(
            caller
                .function_refusal("BlendDataLibraries", "load")
                .is_none()
        );
    }

    #[test]
    fn a_file_s_program_runs_no_file_or_render_operator() {
        let dir = tempfile::tempdir().unwrap();
        let root = crate::native_script_ops::fs::plain(dir.path().canonicalize().unwrap());
        let inside = root.join("out.glb").to_string_lossy().into_owned();
        let confined = policy(ScriptOrigin::BlendText, false, None);
        let rooted = policy(ScriptOrigin::BlendText, false, Some(root));
        for op in [
            "wm.save_mainfile",
            "wm.open_mainfile",
            "render.render",
            "bake.anything",
            "object.bake",
            "ptcache.bake_all",
            "object.lineart_bake_strokes",
            "grease_pencil.trace_image",
            "wm.recover_auto_save",
        ] {
            assert!(confined.operator_refusal(op, None).is_some(), "{op}");
            assert!(rooted.operator_refusal(op, Some(&inside)).is_some(), "{op}");
        }
        // A file operator runs only for a path inside a root the caller gave.
        assert!(
            confined
                .operator_refusal("export_scene.gltf", Some(&inside))
                .is_some()
        );
        assert!(rooted.operator_refusal("export_scene.gltf", None).is_some());
        assert!(
            rooted
                .operator_refusal("export_scene.gltf", Some("/etc/passwd"))
                .is_some()
        );
        assert!(
            rooted
                .operator_refusal("export_scene.gltf", Some("../out.glb"))
                .is_some()
        );
        assert!(
            rooted
                .operator_refusal("export_scene.gltf", Some(&inside))
                .is_none()
        );
        assert!(
            confined
                .operator_refusal("object.select_all", None)
                .is_none()
        );
        assert!(
            confined
                .function_refusal("BlendDataLibraries", "load")
                .is_some()
        );
        assert!(confined.function_refusal("Image", "save").is_some());
        assert!(confined.function_refusal("Object", "select_set").is_none());
        assert_eq!(
            canonical_operator("  OBJECT_OT_Select_All "),
            "object.select_all"
        );
        assert_eq!(
            canonical_operator("Mesh.Primitive_Cube_Add"),
            "mesh.primitive_cube_add"
        );
    }

    #[test]
    fn a_probe_runs_only_what_its_transaction_covers() {
        let probe = policy(ScriptOrigin::Caller, true, None);
        for cmd in [
            "scene.inspect",
            "mesh.from_buffers",
            "image.save",
            "session.info",
        ] {
            assert!(probe.command_refusal(cmd).is_none(), "{cmd}");
        }
        for cmd in [
            "session.save",
            "render.frame",
            "snapshot.save",
            "asset.load",
            "config.set",
        ] {
            let error = probe.command_refusal(cmd).unwrap();
            assert!(
                error.message.contains("rollback:true does not support"),
                "{cmd}"
            );
        }
        for op in [
            "mesh.primitive_cube_add",
            "object.delete",
            "object.select_all",
            "transform.translate",
        ] {
            assert!(probe.operator_refusal(op, None).is_none(), "{op}");
        }
        for op in [
            "wm.save_mainfile",
            "render.render",
            "object.bake",
            "export_scene.gltf",
        ] {
            assert!(probe.operator_refusal(op, None).is_some(), "{op}");
        }
        assert!(
            probe
                .function_refusal("BlendDataLibraries", "load")
                .is_some()
        );
        assert!(probe.function_refusal("Image", "save").is_some());
        assert!(probe.function_refusal("Text", "write").is_none());
    }
}
