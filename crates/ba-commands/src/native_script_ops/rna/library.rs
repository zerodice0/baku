//! Library and linked media RNA operations.

use super::{
    Handle, Host, HostError, HostValue, Kind, Plain, Rna, ShimError, Value, basename_or,
    command_thrown, not_serving, record_of, refused, resolve_caller_media_path, text, thrown,
    with_run, wrap_record,
};
use crate::handlers::assets::{Journal, SessionFiles};
use crate::native_script_ops::fs::Jail;
use crate::native_assets_ops::{
    files::{DirectFiles, FileHost, Output},
    library::{project_library, read_library_file},
};
use ba_blend::linker::Mode;
use std::path::Path;

const POSE_CLIPBOARD: &str = "poselib_copy_session.blend";

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("lib", library),
    ("libcatalog", asset_catalog),
    ("assetLocalCatalog", asset_local_catalog),
    ("librecord", library_record),
    ("libid", library_id),
    ("libwrite", library_write),
    ("libraryWriteAction", library_write_action),
    ("tempdir", private_tempdir),
    ("clipboard", clipboard),
    ("fontload", font_load),
];

/// `D.libraries.load`: list a library or import from it, through the engine's linker. A load
/// that cannot find every name it was given imports nothing.
pub(super) fn library(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        let op = text(&args, 0).map_err(|e| thrown(&e))?;
        let payload = text(&args, 1).map_err(|e| thrown(&e))?;
        if let Some(error) = run.policy.function_refusal("BlendDataLibraries", "load") {
            return Err(refused(run, error));
        }
        let mut payload: Value = serde_json::from_str(&payload).map_err(|e| thrown(&e.into()))?;
        if op == "load" {
            run.commands.before_media_import(run.engine);
        }
        let jail = std::sync::Arc::clone(&run.jail);
        let clipboard = if !run.policy.confined() {
            run.commands.private_tempdir().map(|dir| (
                dir.join(POSE_CLIPBOARD), Jail::new(Some(dir.to_path_buf()),Vec::new(),jail.max_bytes),
            ))
        } else { None };
        let files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
        if let Some(raw) = payload["path"].as_str() {
            if !raw.starts_with("//") && !raw.is_empty() {
                let expanded = crate::expand_path(raw, &run.engine.file_path())
                    .map_err(|e| command_thrown("D.libraries", &e))?;
                if !clipboard.as_ref().is_some_and(|(expected,_)|Path::new(&expanded)==expected.as_path()) {
                    let path = files.source(Path::new(&expanded))
                        .map_err(|e| command_thrown("D.libraries", &e))?;
                    payload["path"] = Value::from(path.to_string_lossy().into_owned());
                }
            }
        }
        let loaded = run
            .engine
            .library_json_with_projection(&op, &payload.to_string(), |path| {
                if let Some((expected,private))=&clipboard
                    && Path::new(path)==expected.as_path()
                {
                    let resolved=private.resolve("command",path,false).map_err(ShimError::invalid)?;
                    if resolved.as_path()!=expected.as_path() {
                        return Err(ShimError::invalid("The pose asset clipboard file cannot be redirected"));
                    }
                    return DirectFiles.read(&resolved).map_err(|error|ShimError::invalid(error.message));
                }
                read_library_file(&files, path)
            }, |path, selected| {
                if clipboard.as_ref().is_some_and(|(expected, _)| Path::new(path) == expected.as_path()) {
                    return Ok(None);
                }
                project_library(&files, path, selected)
            })
            .map(|answer| {
                if op != "list" {
                    return answer;
                }
                let Ok(mut result) = serde_json::from_str::<Value>(&answer) else {
                    return answer;
                };
                if let Some(raw) = result["path"].as_str() {
                    let file = std::path::PathBuf::from(raw);
                    crate::native_assets_ops::library::list_catalogs(&files, &file, &mut result);
                }
                result.to_string()
            });
        drop(files);
        if op == "load" && loaded.is_ok() {
            run.touched = true;
            run.commands.media_imported(run.engine, None);
        }
        loaded
            .map(|answer| {
                if let Ok(value) = serde_json::from_str::<Value>(&answer)
                    && let Some(missing) = value["missing"].as_array()
                {
                    for id in missing {
                        run.warnings.push(format!(
                            "D.libraries: no {} named '{}'",
                            id["type"].as_str().unwrap_or("data-block"),
                            id["name"].as_str().unwrap_or_default()
                        ));
                    }
                }
                HostValue::from(answer)
            })
            .map_err(|error| {
                HostValue::Error(Box::new(
                    HostError::new(format!("D.libraries: {}", error.message))
                        .with_field("code", error.kind),
                ))
            })
    });
    outcome.unwrap_or_else(|| Err(not_serving("D.libraries")))
}

/// Baku's synchronous catalog helper; use the same journal and catalog implementation
/// as asset.catalog so script rollback also restores the sidecar.
fn asset_catalog(args: Vec<HostValue>) -> Host {
    use serde_json::json;
    with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        let id = record_of(run, args.first()).map_err(|e| thrown(&e))?;
        let requested = match args.get(1) {
            None | Some(HostValue::Undefined) => None,
            Some(_) => Some(text(&args, 1).map_err(|e| thrown(&e))?),
        };
        let operation = if requested.is_some() { "write" } else { "load" };
        if let Some(error) = run.policy.function_refusal("BlendDataLibraries", operation) {
            return Err(refused(run, error));
        }
        let name = "D.libraries.catalog";
        let path = run.engine.file_path();
        if path.is_empty() {
            return Err(thrown(&ShimError::value(
                "The .blend file has no path; save it first",
            )));
        }
        if requested.is_some() {
            let value = run.engine.value(id).map_err(|e| thrown(&e))?;
            if value.ptr("id.lib") != 0
                || value.ptr("id.override_library") != 0
                || value.field("id.asset_data").is_none()
            {
                return Err(thrown(&ShimError::value(
                    "expected a local asset data-block",
                )));
            }
        }
        let (wanted, uuid) = match requested {
            Some(path) => (Some(path.trim().trim_matches('/').trim().to_owned()), None),
            None => {
                let Some(meta) = run.engine.ptr(id, "asset_data").map_err(|e| thrown(&e))? else {
                    return Ok(HostValue::Null);
                };
                (
                    None,
                    Some(
                        run.engine
                            .get_json(meta, "catalog_id")
                            .map_err(|e| thrown(&e))?,
                    ),
                )
            }
        };
        let jail = std::sync::Arc::clone(&run.jail);
        let mut files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
        let mut params = json!({"path": path});
        if let Some(wanted) = &wanted {
            params["create"] = json!([wanted]);
        }
        let catalog = crate::native_assets_ops::library::catalog(
            &mut crate::native_assets_ops::NativeContext {
                engine: run.engine,
                files: &mut files,
            },
            &params,
        )
        .map_err(|e| command_thrown(name, &e))?;
        let entry = catalog["catalogs"]
            .as_array()
            .into_iter()
            .flatten()
            .find(|row| {
                wanted.as_ref().is_some_and(|path| row["path"] == *path)
                    || uuid.as_ref().is_some_and(|uuid| row["id"] == *uuid)
            });
        let Some(entry) = entry else {
            return Ok(HostValue::Null);
        };
        let mut result = entry.clone();
        if let Some(wanted) = wanted {
            let uuid = entry["id"].as_str().expect("catalog UUID");
            let name = entry["simple_name"].as_str().unwrap_or("");
            run.engine
                .asset_assign_catalog(id, uuid, name)
                .map_err(|e| thrown(&e))?;
            run.touched = true;
            result["created"] = json!(
                catalog["created"]
                    .as_array()
                    .is_some_and(|paths| paths.iter().any(|path| path == &wanted))
            );
        }
        Ok(HostValue::from_json(&result))
    })
    .unwrap_or_else(|| Err(not_serving("D.libraries.catalog")))
}

fn asset_local_catalog(args: Vec<HostValue>) -> Host {
    super::step("local asset catalog", |run| {
        let action = run.refs.record(super::number(&args, 0)?)?;
        let path = text(&args, 1)?;
        run.engine.asset_assign_local_catalog(action, &path, || {
            crate::native_assets_ops::library::random_uuid().map_err(|e| ShimError::value(e.message))
        })?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

pub(super) fn library_id(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        let old = text(&args, 0).map_err(|e| thrown(&e))?;
        let id = run.engine.library_id(&old).map_err(|e| thrown(&e))?;
        Ok(wrap_record(run, id))
    })
    .unwrap_or_else(|| Err(not_serving("D.libraries")))
}

pub(super) fn library_record(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        let op = text(&args, 0).map_err(|e| thrown(&e))?;
        let id = record_of(run, args.get(1)).map_err(|e| thrown(&e))?;
        let owner = match op.as_str() {
            "make_local"
            | "override_create"
            | "override_hierarchy_create"
            | "is_property_overridable_library"
            | "property_overridable_library_set" => "ID",
            "pack_linked_ids_hierarchy" => "BlendData",
            _ => "Library",
        };
        if let Some(error) = run.policy.function_refusal(owner, &op) {
            return Err(refused(run, error));
        }
        if matches!(
            op.as_str(),
            "is_property_overridable_library" | "property_overridable_library_set"
        ) {
            let name = text(&args, 2).map_err(|e| thrown(&e))?;
            let set = if op == "property_overridable_library_set" {
                let Some(HostValue::Bool(value)) = args.get(3) else {
                    return Err(thrown(&ShimError::value("overridable expects a boolean")));
                };
                Some(*value)
            } else {
                None
            };
            let result = run
                .engine
                .property_overridable_library(id, &name, set)
                .map_err(|e| thrown(&e))?;
            run.touched |= set.is_some() && result;
            return Ok(HostValue::Bool(result));
        }
        let bool_arg = |i| matches!(args.get(i), Some(HostValue::Bool(true)));
        let jail = std::sync::Arc::clone(&run.jail);
        let mut files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
        if matches!(op.as_str(), "version" | "is_editable" | "is_archive" | "needs_liboverride_resync" | "archive_libraries") {
            let library = run.engine.value(id).map_err(|e| thrown(&e))?;
            if library.ty() != "Library" {
                return Err(thrown(&ShimError::value("expected a Library")));
            }
            return match op.as_str() {
                "is_editable" => Ok(HostValue::Bool(library.int("undo_runtime_tag") & 2 != 0)),
                "is_archive" => Ok(HostValue::Bool(library.int("flag") & 1 != 0)),
                "needs_liboverride_resync" => Ok(HostValue::Bool(library.int("undo_runtime_tag") & 1 != 0)),
                "archive_libraries" => {
                    let children = run.engine.items(Kind::Library).into_iter()
                        .filter(|&child| run.engine.value(child)
                            .is_ok_and(|value| value.ptr("archive_parent_library") == id.old()))
                        .collect::<Vec<_>>();
                    Ok(HostValue::array(children.into_iter().map(|child| wrap_record(run, child))))
                }
                _ => {
                    let external;
                    let bytes = if let Some(bytes) = library.follow("packedfile").and_then(|packed| packed.data("data")) {
                        bytes
                    } else if run.policy.confined() {
                        return Err(thrown(&ShimError::unsupported("external library reads are blocked in a file-carried script")));
                    } else {
                        let path = run.engine.library_path(id).map_err(|e| thrown(&e))?;
                        external = read_library_file(&files, &path).map_err(|e| thrown(&e))?;
                        &external
                    };
                    let file = ba_blend::Blend::parse(bytes).map_err(|e| thrown(&ShimError::from(e)))?;
                    let version = u32::from(file.header().version);
                    let sub = file.ids("GLOB").next().map_or(0, |global| global.int("subversion"));
                    Ok(HostValue::array(vec![HostValue::from(f64::from(version / 100)), HostValue::from(f64::from(version % 100)), HostValue::from(sub as f64)]))
                }
            };
        }
        if matches!(op.as_str(), "override_create" | "override_hierarchy_create") {
            let value = run.engine.value(id).map_err(|e| thrown(&e))?;
            let record = if value.ty() == "ID" { value } else {
                value.field("id").ok_or_else(|| thrown(&ShimError::value("expected an ID data-block")))?
            };
            if record.ptr("lib") == 0 || record.int("tag") & 8 != 0
                || record.int("flag") & (1 << 10) != 0 || value.ty() == "Scene"
                || run.engine.library_id_is_indirect(id)
            {
                return Ok(HostValue::Null);
            }
        }
        let result: Rna<Option<Handle>> = match op.as_str() {
            "operations_update" => run.engine.record_override_operations(false).map(|n| {
                run.touched |= n != 0;
                None
            }),
            "reload" => run
                .engine
                .library_reload(id, |path| read_library_file(&files, path))
                .map(|_| None),
            "unpack" => {
                let method = text(&args, 2).map_err(|e| thrown(&e))?;
                crate::native_assets_ops::library::unpack(run.engine, &mut files, &[id], &method)
                    .map(|_| None)
                    .map_err(|e| ShimError::invalid(e.message))
            }
            "pack_linked_ids_hierarchy" => {
                let packed = run.engine.apidata_id_get(id, "is_linked_packed").map_err(|e| thrown(&e))?;
                let value = run.engine.value(id).map_err(|e| thrown(&e))?;
                let record = if value.ty() == "ID" { Some(value) } else { value.field("id") };
                if record.is_none_or(|value| value.ptr("lib") == 0) {
                    Err(ShimError::value("Error: Only linked IDs can be packed\n"))
                } else if packed == Some(Value::Bool(true)) {
                    return Ok(wrap_record(run, id));
                } else {
                    let can_read = !run.policy.confined();
                    run.engine.library_derive(id, Mode::Pack, false, false, false, |path| {
                        if !can_read {
                            return Err(ShimError::unsupported("external library reads are blocked in a file-carried script"));
                        }
                        read_library_file(&files, path)
                    }).map(Some)
                }
            }
            "override_create" | "override_hierarchy_create" | "make_local" => {
                let mode = match op.as_str() {
                    "override_create" => Mode::OverrideSingle,
                    "override_hierarchy_create" => Mode::Override,
                    _ => Mode::Localize,
                };
                let can_read = !run.policy.confined();
                let fully_editable = bool_arg(3);
                run.engine.transaction(|engine| {
                    let (clear_asset_data, clear_liboverride) = if mode == Mode::Localize {
                        let value = engine.value(id)?;
                        let id_record = if value.ty() == "ID" {
                            value
                        } else {
                            value
                                .field("id")
                                .ok_or_else(|| ShimError::value("expected an ID data-block"))?
                        };
                        let linked = id_record.ptr("lib") != 0;
                        if linked && engine.library_id_is_indirect(id) {
                            return Ok(Some(id));
                        }
                        (
                            linked && bool_arg(3),
                            bool_arg(4) || !linked && id_record.ptr("override_library") != 0,
                        )
                    } else {
                        (false, bool_arg(4))
                    };
                    let local = engine.library_derive(
                        id,
                        mode,
                        bool_arg(2),
                        clear_asset_data,
                        clear_liboverride,
                        |path| {
                            if !can_read {
                                return Err(ShimError::unsupported(
                                    "external library reads are blocked in a file-carried script",
                                ));
                            }
                            read_library_file(&files, path)
                        },
                    )?;
                    if mode == Mode::Override {
                        if !fully_editable {
                            engine.library_set_hierarchy_editability(local, &[])?;
                        }
                        engine.library_place_override(local)?;
                    }
                    Ok(Some(local))
                })
            }
            _ => Err(ShimError::invalid("unknown library ID operation")),
        };
        drop(files);
        match result {
            Ok(id) => {
                run.touched |= op != "operations_update";
                Ok(id.map_or(HostValue::Undefined, |id| wrap_record(run, id)))
            }
            Err(error) => Err(thrown(&error)),
        }
    })
    .unwrap_or_else(|| Err(not_serving("Library")))
}

fn private_tempdir(_args: Vec<HostValue>) -> Host {
    with_run(|run| {
        let path = if run.policy.confined() {
            None
        } else {
            run.commands.private_tempdir()
        };
        HostValue::from(path.and_then(|path| path.to_str()).unwrap_or(""))
    })
    .ok_or_else(|| not_serving("bpy.app.tempdir"))
}

fn clipboard(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        if run.policy.confined() {
            return Err(thrown(&ShimError::unsupported(
                "A program the .blend carries may not access the session clipboard",
            )));
        }
        let clipboard = run
            .commands
            .clipboard()
            .ok_or_else(|| not_serving("WindowManager.clipboard"))?;
        if !args.is_empty() {
            *clipboard = text(&args, 0).map_err(|e| thrown(&e))?;
        }
        Ok(HostValue::from(clipboard.as_str()))
    })
    .unwrap_or_else(|| Err(not_serving("WindowManager.clipboard")))
}

fn library_write_action(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        if let Some(error) = run.policy.function_refusal("BlendDataLibraries", "write") {
            return Err(refused(run, error));
        }
        let name = text(&args, 0).map_err(|e| thrown(&e))?;
        let path = text(&args, 1).map_err(|e| thrown(&e))?;
        let Some(dir) = run.commands.private_tempdir() else {
            return Err(not_serving("pose asset clipboard"));
        };
        let expected = dir.join(POSE_CLIPBOARD);
        let private = Jail::new(Some(dir.to_path_buf()), Vec::new(), run.jail.max_bytes);
        // This owned file is separate from the script's production root.
        if Path::new(&path) != expected {
            return Err(thrown(&ShimError::invalid(
                "The pose asset clipboard writes only to its private session file",
            )));
        }
        let action = run
            .engine
            .find(Kind::Action, &name)
            .map_err(|e| thrown(&e))?;
        let jail = std::sync::Arc::clone(&run.jail);
        let files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
        let bytes = run
            .engine
            .library_encode(&[action], &path, "NONE", true, true, |p| {
                read_library_file(&files, p)
            })
            .map_err(|e| thrown(&e))?;
        drop(files);
        let mut files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&private));
        let destination = files.destination(&expected)
            .map_err(|e| command_thrown("pose asset clipboard", &e))?;
        if destination != expected {
            return Err(thrown(&ShimError::invalid(
                "The pose asset clipboard file cannot be redirected",
            )));
        }
        files.publish(vec![Output::bytes(destination, bytes)])
            .map_err(|e| command_thrown("pose asset clipboard", &e))?;
        Ok(HostValue::Bool(true))
    })
    .unwrap_or_else(|| Err(not_serving("pose asset clipboard")))
}

pub(super) fn library_write(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some(error) = run.policy.function_refusal("BlendDataLibraries", "write") {
            return Err(refused(run, error));
        }
        let raw = text(&args, 0).map_err(|e| thrown(&e))?;
        let expanded = crate::expand_path(&raw, &run.engine.file_path())
            .map_err(|e| command_thrown("D.libraries.write", &e))?;
        let Some(HostValue::Array(handles)) = args.get(1) else {
            return Err(thrown(&ShimError::value(
                "libraries.write expects ID data-blocks",
            )));
        };
        if handles.is_empty() {
            return Err(thrown(&ShimError::value(
                "libraries.write requires at least one ID data-block",
            )));
        }
        let handles = handles
            .iter()
            .map(|v| record_of(run, v.as_ref()))
            .collect::<Rna<Vec<_>>>()
            .map_err(|e| thrown(&e))?;
        let bool_arg = |i| matches!(args.get(i), Some(HostValue::Bool(true)));
        let jail = std::sync::Arc::clone(&run.jail);
        let mut files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
        let path = files
            .destination(Path::new(&expanded))
            .map_err(|e| command_thrown("D.libraries.write", &e))?;
        let path_remap = text(&args, 2).map_err(|e| thrown(&e))?;
        let bytes = run
            .engine
            .library_encode(
                &handles,
                &path.to_string_lossy(),
                &path_remap,
                bool_arg(3),
                bool_arg(4),
                |p| read_library_file(&files, p),
            )
            .map_err(|e| thrown(&e))?;
        files
            .publish(vec![Output::bytes(path, bytes)])
            .map_err(|e| command_thrown("D.libraries.write", &e))?;
        Ok(HostValue::Undefined)
    })
    .unwrap_or_else(|| Err(not_serving("D.libraries.write")))
}

fn font_load(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some(error) = run.policy.function_refusal("BlendDataFonts", "load") {
            return Err(refused(run, error));
        }
        let path = text(&args, 0).map_err(|e| thrown(&e))?;
        let check_existing = matches!(args.get(1), Some(HostValue::Bool(true)));
        let step_res = (|| -> Rna<Handle> {
            let resolved = resolve_caller_media_path(run, &path, "fonts.load")?;
            let canon = std::fs::canonicalize(&resolved).ok();
            if check_existing {
                for existing in run.engine.items(Kind::Font) {
                    if run.engine.value(existing)?.ptr("id.lib") != 0 {
                        continue;
                    }
                    let ep = run.engine.font_filepath(existing)?;
                    if ep == path {
                        return Ok(existing);
                    }
                    if let (Some(c), Ok(er)) =
                        (&canon, resolve_caller_media_path(run, &ep, "fonts.load"))
                        && std::fs::canonicalize(&er).ok().as_ref() == Some(c)
                    {
                        return Ok(existing);
                    }
                }
            }
            let name = basename_or(&path, "Font");
            let made = run.engine.transaction(|engine| {
                let font = engine.create(Kind::Font, &name)?;
                engine.set_font_filepath(font, &path)?;
                Ok(font)
            })?;
            run.touched = true;
            run.commands.media_imported(run.engine, Some(&resolved));
            Ok(made)
        })();
        step_res
            .map(|h| wrap_record(run, h))
            .map_err(|e| thrown(&e))
    });
    outcome.unwrap_or_else(|| Err(not_serving("D.fonts.load")))
}
