//! Blender's bundled presets, embedded as property assignments
//! (tools/blender_studio_presets.py), and the application of those and of the ones
//! `*.preset_add` saves without a Python interpreter.

use super::*;
use std::{collections::BTreeMap, sync::LazyLock};

/// The folder `bpy.utils.preset_paths` lists the bundled presets under. It names no file.
const ROOT: &str = "builtin:/presets";

#[derive(Clone, Debug, serde::Deserialize)]
#[serde(untagged)]
pub(in crate::native_script_ops) enum Statement {
    Set(String, Value),
    /// `data_path = bpy.data.<collection>.get(name)`, as a saved preset writes a data-block.
    Point { point: String, name: Option<String> },
    Differs { differs: (String, Value), then: Vec<Statement>, r#else: Vec<Statement> },
    System { system: String, then: Vec<Statement>, r#else: Vec<Statement> },
}

#[derive(serde::Deserialize)]
#[serde(untagged)]
enum Preset {
    Statements(Vec<Statement>),
    Theme(String),
    /// A key configuration: Baku carries the keymaps itself.
    Listed,
}

static BUNDLED: LazyLock<BTreeMap<String, BTreeMap<String, Preset>>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("builtin_presets.json")).expect("generated preset data")
});

/// The bundled folder for one preset subdirectory and its file names.
pub(super) fn folder(dir: &str) -> Option<(PathBuf, Vec<String>)> {
    BUNDLED.get(dir).map(|files| (PathBuf::from(format!("{ROOT}/{dir}")), files.keys().cloned().collect()))
}

pub(super) fn find(dir: &str, leaf: &str) -> Option<PathBuf> {
    BUNDLED.get(dir)?.contains_key(leaf).then(|| PathBuf::from(format!("{ROOT}/{dir}/{leaf}")))
}

fn get(path: &str) -> Option<&'static Preset> {
    let rest = path.strip_prefix(ROOT)?.trim_start_matches(['/', '\\']);
    let at = rest.rfind(['/', '\\'])?;
    BUNDLED.get(&rest[..at].replace('\\', "/"))?.get(&rest[at + 1..])
}

/// Whether a path names a bundled preset.
pub(in crate::native_script_ops) fn bundled(path: &str) -> bool { get(path).is_some() }

enum Source {
    Statements(std::borrow::Cow<'static, [Statement]>),
    Theme(std::borrow::Cow<'static, str>),
}

/// What a preset file does, when Baku can do it itself: a bundled preset, a theme, or a
/// Python preset that only assigns properties.
fn load(run: &Run<'_>, raw: &str) -> Option<Source> {
    if let Some(preset) = get(raw) {
        return match preset {
            Preset::Statements(list) => Some(Source::Statements(list.as_slice().into())),
            Preset::Theme(xml) => Some(Source::Theme(xml.as_str().into())),
            Preset::Listed => None,
        };
    }
    let theme = Path::new(raw).extension().is_some_and(|e| e.eq_ignore_ascii_case("xml"));
    if !theme && !Path::new(raw).extension().is_some_and(|e| e.eq_ignore_ascii_case("py")) { return None; }
    let source = run.jail.read(&resolve_blender(raw, run.engine).to_string_lossy()).ok()?;
    if theme { return Some(Source::Theme(source.into())); }
    parse(&source).map(|list| Source::Statements(list.into()))
}

/// Whether `script.execute_preset` can apply `raw` without Python.
pub(in crate::native_script_ops) fn native(run: &Run<'_>, raw: &str) -> bool { load(run, raw).is_some() }

/// Applies the preset at `raw`; `None` when it needs Python. As Blender's, a statement that
/// fails stops the preset, is reported and leaves the earlier ones applied.
pub(in crate::native_script_ops) fn apply(run: &mut Run<'_>, t: &Targets, raw: &str, reports: &mut Vec<String>)
    -> Rna<Option<&'static str>>
{
    let Some(source) = load(run, raw) else { return Ok(None) };
    let done = match source {
        Source::Statements(list) => execute(run, t, &list),
        Source::Theme(xml) => theme(run, raw, &xml),
    };
    if let Err(error) = done {
        reports.push(format!("Failed to execute the preset: {}", error.message));
    }
    // The preset menu and `remove_active` take their name from the last preset applied.
    if let Some((dir, leaf)) = raw.replace('\\', "/").rsplit_once('/')
        && let Some((_, dir)) = dir.split_once("presets/")
        && let Some(stem) = Path::new(leaf).file_stem().and_then(|stem| stem.to_str())
    {
        run.engine.set_active_preset(dir, Some(stem.to_owned()));
    }
    Ok(Some(FINISHED))
}

/// `reset_default_theme`, the XML, then the theme's `filepath`.
fn theme(run: &mut Run<'_>, path: &str, xml: &str) -> Rna<()> {
    host_preferences(run)?;
    run.engine.reset_user_theme()?;
    super::ui_presets::apply_theme(run.engine, Path::new(path), xml)
}

fn host_preferences(run: &Run<'_>) -> Rna<()> {
    if run.policy.confined() || run.policy.rollback {
        return Err(ShimError::unsupported("only a caller-authorized script may edit host preferences"));
    }
    Ok(())
}

fn set_filepath_preference(run: &Run<'_>, field: &str, value: &Value) -> Rna<()> {
    host_preferences(run)?;
    let string_field = match field {
        "font_directory" => "fontdir",
        "texture_directory" => "textudir",
        "render_output_directory" => "renderdir",
        "i18n_branches_directory" => "i18ndir",
        "sound_directory" => "sounddir",
        "temporary_directory" => "tempdir",
        "render_cache_directory" => "render_cachedir",
        "texture_cache_directory" => "texture_cachedir",
        "animation_player" => "anim_player",
        "image_editor" | "text_editor" | "text_editor_args" => field,
        _ => "",
    };
    if !string_field.is_empty() {
        let text = value.as_str().ok_or_else(|| ShimError::rna_type(format!("{field} expects a string")))?;
        return run.engine.edit_user_preference(|u| {
            u.set_text(u.root(), string_field, text)?;
            Ok(())
        });
    }
    let boolean = match field {
        "show_hidden_files_datablocks" => Some(("uiflag", 16, true)),
        "use_filter_files" => Some(("uiflag", 3, false)),
        "show_recent_locations" => Some(("uiflag", 28, true)),
        "show_system_bookmarks" => Some(("uiflag", 31, true)),
        "use_relative_paths" => Some(("flag", 20, false)),
        "use_file_compression" => Some(("flag", 15, false)),
        "use_load_ui" => Some(("flag", 23, true)),
        "use_tabs_as_spaces" => Some(("flag", 25, true)),
        "use_auto_save_temporary_files" => Some(("flag", 0, false)),
        "use_extension_online_access_handled" => Some(("extension_flag", 0, false)),
        _ => None,
    };
    if let Some((storage, bit, inverted)) = boolean {
        let on = value.as_bool().ok_or_else(|| ShimError::rna_type(format!("{field} expects a boolean")))?
            ^ inverted;
        return run.engine.edit_user_preference(|u| {
            let mask = 1i64 << bit;
            let flags = u.int(u.root(), storage).unwrap_or(0);
            u.set_int(u.root(), storage, (flags & !mask) | if on { mask } else { 0 })?;
            Ok(())
        });
    }
    let number = |lo, hi| value.as_i64().map(|n| n.clamp(lo, hi))
        .ok_or_else(|| ShimError::rna_type(format!("{field} expects an integer")));
    let enum_value = |choices: &[(&str, i64)]| {
        choices.iter().find_map(|&(name, code)| (value.as_str() == Some(name)).then_some(code))
            .ok_or_else(|| ShimError::rna_type(format!("invalid enum value for {field}")))
    };
    let (storage, number) = match field {
        "save_version" => ("versions", number(0, 32)?),
        "auto_save_time" => ("savetime", number(1, 60)?),
        "recent_files" => (field, number(0, 1000)?),
        "active_asset_library" => (field, number(i64::from(i32::MIN), i64::from(i32::MAX))?),
        "file_preview_type" => (field, enum_value(&[("NONE", 0), ("AUTO", 1), ("SCREENSHOT", 2), ("CAMERA", 3)])?),
        "save_modified_images" => (field, enum_value(&[("ASK", 0), ("ALWAYS_SAVE", 1), ("NEVER_SAVE", 2)])?),
        "animation_player_preset" => ("anim_player_preset", enum_value(&[
            ("INTERNAL", 0), ("DJV", 2), ("FRAMECYCLER", 3), ("RV", 4), ("MPLAYER", 5), ("CUSTOM", 50),
        ])?),
        "use_scripts_auto_execute" => {
            return Err(ShimError::read_only("Automatic script execution is controlled by the host"));
        }
        "asset_libraries" | "script_directories" => {
            return Err(ShimError::read_only(format!("bpy_struct: attribute \"{field}\" from \"PreferencesFilePaths\" is read-only")));
        }
        _ => return Err(ShimError::missing(format!("'PreferencesFilePaths' object has no attribute '{field}'"))),
    };
    run.engine.edit_user_preference(|u| {
        u.set_int(u.root(), storage, number)?;
        Ok(())
    })
}

fn execute(run: &mut Run<'_>, t: &Targets, list: &[Statement]) -> Rna<()> {
    for statement in list {
        match statement {
            Statement::Set(path, value) => {
                if let Some(field) = path.strip_prefix("preferences.filepaths.") {
                    set_filepath_preference(run, field, value)?;
                    continue;
                }
                let (owner, rest) = owner(run.engine, t, path)?;
                run.engine.operator_path_set(owner, rest, value.clone())?;
            }
            Statement::Point { point, name } => {
                let (owner, rest) = owner(run.engine, t, point)?;
                run.engine.operator_path_set_id(owner, rest, name.as_deref().unwrap_or(""))?;
            }
            Statement::Differs { differs: (path, other), then, r#else } => {
                let (owner, rest) = owner(run.engine, t, path)?;
                let current = run.engine.operator_path_get(owner, rest)?;
                let same = match (current.as_f64(), other.as_f64()) {
                    (Some(a), Some(b)) => a == b,
                    _ => &current == other,
                };
                execute(run, t, if same { r#else } else { then })?;
            }
            Statement::System { system, then, r#else } => {
                let host = if cfg!(windows) { "Windows" } else if cfg!(target_os = "macos") { "Darwin" } else { "Linux" };
                execute(run, t, if system == host { then } else { r#else })?;
            }
        }
    }
    Ok(())
}

/// The record a `bpy.context` data path starts at, and the rest of the path below it.
fn owner<'a>(e: &NativeEngine, t: &Targets, path: &'a str) -> Rna<(Handle, &'a str)> {
    const HEADS: &[&str] = &[
        "edit_movieclip.tracking.tracks.active.",
        "object.active_material.grease_pencil.",
        "object.active_material.",
        "tool_settings.gpencil_paint.brush.",
    ];
    let (head, rest) = match HEADS.iter().find_map(|head| path.strip_prefix(head).map(|rest| (&head[..head.len() - 1], rest))) {
        Some(found) => found,
        None => path.split_once('.').ok_or_else(|| ShimError::value(format!("{path} assigns no property")))?,
    };
    Ok((super::presets::context(e, t, head)?, rest))
}

/// Reads a Python preset as `*.preset_add` writes it: `import bpy`, names for context records,
/// then literal assignments. `None` for anything else, which only Python could run.
fn parse(source: &str) -> Option<Vec<Statement>> {
    let mut names = BTreeMap::<&str, String>::new();
    let mut list = Vec::new();
    let identifier = |s: &str| !s.is_empty() && s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_');
    let resolve = |names: &BTreeMap<&str, String>, text: &str| -> Option<String> {
        if !text.split('.').all(identifier) { return None; }
        if let Some(rest) = text.strip_prefix("bpy.context.") { return Some(rest.to_owned()); }
        let (head, rest) = text.split_once('.').map_or((text, None), |(h, r)| (h, Some(r)));
        let base = names.get(head)?;
        Some(rest.map_or_else(|| base.clone(), |rest| format!("{base}.{rest}")))
    };
    for line in source.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') || line == "import bpy" { continue; }
        let (target, value) = line.split_once('=')?;
        let (target, value) = (target.trim_end(), value.trim_start());
        if target.starts_with(char::is_whitespace) { return None; }
        if identifier(target) {
            let path = resolve(&names, value)?;
            names.insert(target, path);
            continue;
        }
        let path = resolve(&names, target)?;
        if let Some(call) = value.strip_prefix("bpy.data.") {
            let (collection, argument) = call.split_once(".get(")?;
            if !identifier(collection) { return None; }
            let name = super::keyconfig_literal::literal(argument.strip_suffix(')')?)?;
            list.push(Statement::Point { point: path, name: Some(name.as_str()?.to_owned()) });
        } else {
            list.push(Statement::Set(path, super::keyconfig_literal::literal(value)?));
        }
    }
    Some(list)
}
