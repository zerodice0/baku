use super::{fs::{FileTracking, RunFiles}, origin::canonical_operator, rna, scope::{self, Run}};
use super::ops::files_presets::builtin;
use ba_core::dom::{NativeEngine, RnaRef, ShimError};
use ba_protocol::{CommandError, ErrorCode};
use ba_pybridge::{Python, Value};
use psychoscript::HostValue;
use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::time::Instant;

type Host = Result<HostValue, HostValue>;
const OPERATORS: &str = include_str!("operators.txt");

fn off_error(id: &str) -> CommandError {
    CommandError::new(ErrorCode::ScriptError, format!("Cannot call bpy.ops.{id}: Python is disabled, so Baku refuses it. Set python_interpreter to a locally installed interpreter."))
        .with_hint("Set the host's python_interpreter or BAKU_PYTHON_INTERPRETER to enable Python; Blender's own operators work without Python where Baku implements them natively.")
}

fn label(args: &[HostValue]) -> String {
    args.first().and_then(HostValue::as_str).map(canonical_operator).unwrap_or_default()
}

fn requires_python(id: &str) -> bool {
    if id.starts_with("extensions.") { return false; }
    if id.starts_with("preferences.") { return matches!(id, "preferences.addon_enable" | "preferences.addon_disable" | "preferences.addon_refresh" | "preferences.addon_expand" | "preferences.addon_show"); }
    !matches!(id,
        "text.autocomplete" | "text.copy" | "text.cursor_set" | "text.cut" | "text.jump_to_file_at_point"
        | "text.line_number" | "text.open" | "text.paste" | "text.reload" | "text.resolve_conflict"
        | "text.save" | "text.save_as" | "text.scroll" | "text.scroll_bar" | "text.selection_set"
        | "text.start_find" | "text.update_shader" | "text_editor.preset_add")
        && OPERATORS.lines().any(|op| op == id)
}

fn polls_without_interpreter(id: &str) -> bool {
    matches!(
        id,
        "preferences.addon_enable" | "preferences.addon_disable" | "script.execute_preset"
    )
}

pub(crate) fn python_operator_poll_error(config: &ba_protocol::BaConfig, id: &str) -> Option<String> {
    (config.python_interpreter.is_empty() && requires_python(id) && !polls_without_interpreter(id))
        .then(|| off_error(id).message)
}

fn runs_natively(run: &Run<'_>, id: &str, args: &[HostValue]) -> bool {
    if matches!(args.get(1), Some(HostValue::Bool(true))) {
        return polls_without_interpreter(id);
    }
    let path = args.get(2).and_then(HostValue::as_str);
    match id {
        "preferences.addon_enable" | "preferences.addon_disable" => {
            args.get(3).and_then(HostValue::as_str) == Some(ba_core::dom::render::storm::ADDON)
        }
        "script.execute_preset" => path.is_some_and(|path| builtin::native(run, &path)),
        "script.python_file_run" => path.is_some_and(|path| builtin::bundled(&path)),
        _ => false,
    }
}

pub(super) fn off(args: Vec<HostValue>) -> Host {
    let id = label(&args);
    scope::with_run(|run| {
        if !run.config.python_interpreter.is_empty() { return Ok(HostValue::Bool(false)); }
        if let Some(session) = run.commands.python_session()
            && session.child.is_some()
        { *session = Default::default(); }
        if !requires_python(&id) || runs_natively(run, &id, &args) { return Ok(HostValue::Bool(false)); }
        if matches!(args.get(1), Some(HostValue::Bool(true))) { return Ok(HostValue::Bool(true)); }
        Err(rna::refused(run, off_error(&id)))
    }).unwrap_or(Ok(HostValue::Bool(false)))
}

pub(super) fn registered(args: Vec<HostValue>) -> Host {
    let id = label(&args);
    Ok(HostValue::Bool(scope::with_run(|run| {
        !run.config.python_interpreter.is_empty() && !run.policy.confined() && !run.policy.rollback
            && run.commands.python_session().is_some_and(|s| s.registered.contains(&id))
    }).unwrap_or(false)))
}

pub(super) fn panels(args: Vec<HostValue>) -> Host {
    scope::with_run(|run| {
        let empty=|| HostValue::array([]);
        if run.config.python_interpreter.is_empty()||run.policy.confined()||run.policy.rollback{return Ok(empty());}
        let Some(session)=run.commands.python_session() else{return Ok(empty());};
        let Some(context)=args.first().and_then(HostValue::as_str) else{
            return Ok(HostValue::array(session.panels.iter().map(as_host)));
        };
        if session.child.is_none()||session.enabled.is_empty(){return Ok(empty());}
        let context=serde_json::from_str(context)
            .map_err(|e|rna::thrown(&ShimError::value(format!("invalid panel context: {e}"))))?;
        execute_with_context(run,Value::map([("action","panels".into())]),Some(context))
            .map(|value|as_host(&value)).map_err(|e|rna::thrown(&e))
    }).unwrap_or_else(||Ok(HostValue::array([])))
}

pub(super) fn draw(args:Vec<HostValue>)->Host {
    scope::with_run(|run|{
        let empty=||HostValue::array([]);
        if run.policy.confined() || run.policy.rollback || run.config.python_interpreter.is_empty() || !run.engine.screen_editor_attached() {
            return Ok(empty());
        }
        let Some(session)=run.commands.python_session() else{return Ok(empty());};
        let Some(space)=args.first().and_then(HostValue::as_str) else {
            return Ok(HostValue::array(session.draw_spaces.iter().map(|space|HostValue::from(space.as_str()))));
        };
        if !session.draw_spaces.contains(space) {return Ok(empty());}
        let input=rna::to_json(args.get(1).unwrap_or(&HostValue::Null)).map_err(|e|rna::thrown(&e))?;
        let overrides=args.get(2).and_then(HostValue::as_str).map(serde_json::from_str).transpose()
            .map_err(|e|rna::thrown(&ShimError::value(e.to_string())))?;
        execute_with_context(run,Value::map([
            ("action",Value::from("draw")),
            ("space",Value::from(space)),
            ("view",take_host(HostValue::from_json(&input))),
        ]),overrides).map(|v|as_host(&v)).map_err(|e|rna::thrown(&e))
    }).unwrap_or_else(||Err(rna::not_serving("Python draw")))
}

pub(super) fn console(args: Vec<HostValue>) -> Host {
    Ok(scope::with_run(|run| {
        let lookup = || HostValue::array(std::iter::empty::<HostValue>());
        if run.config.python_interpreter.is_empty() || run.policy.confined() { return lookup(); }
        let Some(space) = rna::number(&args, 0).ok().and_then(|id| run.refs.record(id).ok()) else { return lookup(); };
        run.engine.console_lines(space, false).map_or_else(|_| lookup(), |rows| {
            HostValue::array(rows.into_iter().map(|row| HostValue::object([
                ("type",HostValue::from(console_kind(row.kind))),
                ("text",HostValue::from(row.text)),
            ])))
        })
    }).unwrap_or_else(|| HostValue::array(std::iter::empty::<HostValue>())))
}

pub(super) fn console_kind(kind: i32) -> &'static str {
    match kind { 1 => "INPUT", 2 => "INFO", 3 => "ERROR", _ => "OUTPUT" }
}

pub(super) fn installed_module(engine: &NativeEngine, id: &str) -> Option<String> {
    let installed = find_addons(engine);
    if installed.contains_key(id) { return Some(id.to_owned()); }
    let mut matching = installed.into_keys().filter(|n| n.rsplit('.').next() == Some(id));
    let candidate = matching.next()?;
    matching.next().is_none().then_some(candidate)
}

pub(in crate::native_script_ops) fn refresh_inventory(engine: &NativeEngine) -> Value {
    Value::map(find_addons(engine).into_iter().map(|(id, path)| (id, Value::from(path.to_string_lossy().as_ref()))))
}

pub(super) fn addons(_: Vec<HostValue>) -> Host {
    Ok(scope::with_run(|run| {
        if run.policy.confined() || run.config.python_interpreter.is_empty() { return HostValue::array([]); }
        let session = run.commands.python_session();
        HostValue::array(find_addons(run.engine).into_iter().map(|(module, path)| {
            let enabled = session.as_ref().is_some_and(|s| s.enabled.contains(&module));
            HostValue::object([("module", HostValue::from(module)), ("path", HostValue::from(path.to_string_lossy().as_ref())), ("enabled", HostValue::Bool(enabled))])
        }))
    }).unwrap_or_else(|| HostValue::array([])))
}

pub(super) fn xr_start(args: Vec<HostValue>) -> Host {
    scope::with_run(|run| {
        if run.policy.confined() || run.policy.rollback
            || !run.commands.python_session().is_some_and(|session| session.child.is_some())
        {
            return Ok(HostValue::Null);
        }
        let overrides = args.first().and_then(HostValue::as_str)
            .map(serde_json::from_str).transpose()
            .map_err(|e| rna::thrown(&ShimError::value(e.to_string())))?;
        execute_with_context(run, Value::map([("action", Value::from("xr_start"))]), overrides)
            .map(|_| HostValue::Null).map_err(|e| rna::thrown(&e))
    }).unwrap_or(Ok(HostValue::Null))
}

pub(super) fn invoke(args: Vec<HostValue>) -> Host {
    let id = label(&args);
    let poll = !matches!(args.get(1), Some(HostValue::String(_)));
    scope::with_run(|run| {
        if run.policy.confined() || run.policy.rollback || run.config.python_interpreter.is_empty() {
            return if poll { Ok(HostValue::Bool(false)) } else { Err(rna::refused(run, off_error(&id))) };
        }
        let decode = |index| match args.get(index).and_then(HostValue::as_str) {
            Some(json) => serde_json::from_str::<serde_json::Value>(json)
                .map_err(|e| rna::thrown(&ShimError::invalid(e.to_string()))),
            None => Ok(serde_json::Value::Null),
        };
        let kwargs = decode(1)?;
        let overrides = decode(2)?;
        let started = Instant::now();
        let repeat = !poll && run.engine.editor_undo_initialized()
            && run.operators.is_empty() && run.script_repeat.is_none()
            && run.commands.python_session().is_some_and(|s| s.repeatable.contains(&id));
        let (overrides, repeat) = if repeat {
            (overrides.clone(), Some((overrides, run.engine.checkpoint())))
        } else {
            (overrides, None)
        };
        let name = format!("bpy.ops.{id}");
        let result = execute_with_context(run, Value::map([
            ("action", Value::from(if poll { "poll" } else { "operator" })),
            ("id", id.clone().into()),
            ("kwargs", take_host(HostValue::from_json(&kwargs))),
        ]), Some(overrides)).and_then(|value| {
            if let (Some((context, before)), Value::List(statuses)) = (repeat, &value)
                && statuses.iter().any(|status| status.text() == Some("FINISHED"))
            {
                super::ops::remember_python_repeat(run, id, kwargs, context, before)?;
            }
            Ok(value)
        });
        let result = result.map_err(rna::shim_command_error);
        run.stats.record(&name, &result, None, started);
        result.map(|v| as_host(&v)).map_err(|e| rna::command_thrown(&name, &e))
    }).unwrap_or_else(|| Err(rna::not_serving("Python")))
}

pub(in crate::native_script_ops) fn check(run: &Run<'_>) -> Result<(), ShimError> {
    if run.config.python_interpreter.is_empty() {
        return Err(ShimError::unsupported("Python is disabled; set python_interpreter to a locally installed interpreter"));
    }
    if run.policy.confined() { return Err(ShimError::unsupported("Python cannot be started by a script carried in a .blend")); }
    if run.policy.rollback { return Err(ShimError::unsupported("Python cannot be started from a rollback-only script")); }
    Ok(())
}

fn blender_script_roots() -> impl Iterator<Item=PathBuf> {
    let configured=std::env::var_os("BLENDER_SYSTEM_SCRIPTS").filter(|path|!path.is_empty()).map(PathBuf::from);
    std::iter::once(PathBuf::from("/usr/share/blender/5.3/scripts")).chain(configured)
}

fn find_addons(engine: &NativeEngine) -> BTreeMap<String, PathBuf> {
    let config = std::env::var_os("XDG_CONFIG_HOME").map(PathBuf::from)
        .or_else(|| std::env::var_os("HOME").map(|h| PathBuf::from(h).join(".config")));
    let mut roots:Vec<_>=blender_script_roots().map(|path|(String::new(),path.join("addons_core"))).collect();
    if let Some(config) = config {
        let base = config.join("blender/5.3");
        roots.push((String::new(), base.join("scripts/addons")));
        if let Ok(repositories) = std::fs::read_dir(base.join("extensions")) {
            for repo in repositories.flatten() {
                let name = repo.file_name().to_string_lossy().into_owned();
                if module_name(&name) { roots.push((format!("bl_ext.{name}."), repo.path())); }
            }
        }
    }
    let baku = ba_protocol::platform::config_dir();
    roots.push((String::new(),baku.join("scripts/addons")));
    if let Ok(configured) = engine.with_user_preferences(|user| {
        let mut directories = Vec::new();
        for entry in user.list(user.root(),"script_directories") {
            if let Some(path) = user.text(entry,"dir_path").filter(|p| !p.is_empty()) {
                directories.push((String::new(),Path::new(path).join("addons")));
            }
        }
        for entry in user.list(user.root(),"extension_repos") {
            let flags = user.int(entry,"flag").unwrap_or(0);
            let Some(module) = user.text(entry,"module").filter(|m|module_name(m)) else { continue; };
            if flags & 2 != 0 { continue; }
            let directory = if flags & 4 != 0 {
                PathBuf::from(user.text(entry,"custom_dirpath").unwrap_or(""))
            } else {
                baku.join("extensions").join(module)
            };
            if !directory.as_os_str().is_empty() { directories.push((format!("bl_ext.{module}."),directory)); }
        }
        Ok(directories)
    }) { roots.extend(configured); }
    let mut packages = BTreeMap::new();
    for (prefix, root) in roots {
        let Ok(entries) = std::fs::read_dir(&root) else { continue; };
        for entry in entries.flatten() {
            let path = entry.path();
            let (name, source) = if path.is_dir() {
                (entry.file_name(), path.join("__init__.py"))
            } else if path.extension().is_some_and(|ext| ext == "py") {
                (path.file_stem().unwrap_or_default().to_os_string(), path)
            } else { continue; };
            let Some(name) = name.to_str().filter(|name| module_name(name) && !name.starts_with('_')) else { continue; };
            if let Ok(path) = source.canonicalize() { packages.insert(format!("{prefix}{name}"), path); }
        }
    }
    packages
}

fn module_name(name: &str) -> bool {
    name.as_bytes().first().is_some_and(|c| c.is_ascii_alphabetic() || *c == b'_')
        && name.bytes().all(|c| c.is_ascii_alphanumeric() || c == b'_')
}

pub(in crate::native_script_ops) fn execute(run: &mut Run<'_>, request: Value) -> Result<Value, ShimError> {
    execute_with_context(run, request, None)
}

fn execute_with_context(run: &mut Run<'_>, request: Value, overrides: Option<serde_json::Value>) -> Result<Value, ShimError> {
    check(run)?;
    let interpreter = run.config.python_interpreter.clone();
    let needs_start = run.commands.python_session().ok_or_else(|| ShimError::unsupported("this runner does not own a Python session"))?
        .child.as_ref().is_none_or(|child| child.interpreter != interpreter);
    let mut session = std::mem::take(run.commands.python_session().unwrap());
    let result = (|| {
        let console_id = if let Value::Map(fields) = &request
            && fields.get("action").and_then(Value::text) == Some("console") {
            fields.get("space").and_then(Value::text).map(str::to_owned)
        } else { None };
        let (package_map, import_paths) = if needs_start {
            session = Default::default();
            let addons = find_addons(run.engine);
            let mut imports:Vec<PathBuf>=blender_script_roots().flat_map(|path|[path.join("modules"),path.join("startup")])
                .chain(run.config.script_module_paths.iter().cloned())
                .filter_map(|p|p.canonicalize().ok()).collect();
            let import_paths = Value::List(imports.iter().filter(|p|p.is_dir())
                .map(|p|Value::from(p.to_string_lossy().as_ref())).collect());
            for path in addons.values() {
                if path.file_name().is_some_and(|name| name == "__init__.py") {
                    if let Some(dir) = path.parent() { imports.push(dir.to_owned()); }
                } else { imports.push(path.clone()); }
            }
            imports.sort_unstable(); imports.dedup();
            let scratch = run.commands.private_tempdir().ok_or_else(|| ShimError::unsupported("this session has no private Python scratch storage"))?;
            session.child = Some(Python::start(&interpreter, imports, scratch, run.max_heap_bytes)
                .map_err(|e| ShimError::unsupported(format!("cannot start confined python_interpreter {interpreter:?}: {e}")))?);
            (Value::map(addons.into_iter().map(|(id, path)| (id, Value::from(path.to_string_lossy().as_ref())))), import_paths)
        } else { (Value::Null, Value::Null) };
        let mut overrides = overrides.unwrap_or_default();
        import_references(&mut overrides, &run.refs, &mut session.refs)?;
        let checkpoint = run.engine.checkpoint();
        std::mem::swap(&mut run.refs, &mut session.refs);
        std::mem::swap(&mut run.bmeshes, &mut session.bmeshes);
        let before_touched = run.touched;
        let before_wrote = run.wrote;
        let scratch = session.child.as_ref().unwrap().scratch().to_owned();
        let draw_only=matches!(&request,Value::Map(fields) if fields.get("action").and_then(Value::text)==Some("draw"));
        let panel_query=matches!(&request,Value::Map(fields) if fields.get("action").and_then(Value::text)==Some("panels"));
        let mut effects = Effects {
            files: BTreeMap::new(), file_bytes: 0, preferences: BTreeMap::new(),
            scratch, draw_only, panel_query, storm_registered: session.storm_registered,
        };
        let budget = run.budget.clone();
        let cancel = run.cancel.clone();
        let gpu=&mut session.gpu;
        let result = session.child.as_mut().unwrap().run(
            Value::List(vec![request, package_map, take_host(HostValue::from_json(&overrides)), Value::from(effects.scratch.to_string_lossy().as_ref()), import_paths]),
            run.max_heap_bytes,
            || if cancel.as_ref().is_some_and(|c| c()) { None } else { budget.remaining() },
            |message| match effects.call(run, message,gpu) {
                Ok(response) => Value::List(vec!["ok".into(), response]),
                Err(error) => Value::List(vec!["error".into(), error.into()]),
            },
        );
        std::mem::swap(&mut run.refs, &mut session.refs);
        std::mem::swap(&mut run.bmeshes, &mut session.bmeshes);
        let result = result.map_err(|e| ShimError::invalid(format!("Python: {e}"))).and_then(|out| {
            let Value::Map(mut out) = out else { return Err(ShimError::invalid("invalid Python result")); };
            if run.cancelled() { return Err(ShimError::invalid("Python call cancelled")); }
            let storm_registered = effects.storm_registered;
            effects.publish(run)?;
            session.storm_registered = storm_registered;
            let strings = |value| match value {
                Some(Value::List(items)) => items.into_iter().filter_map(|item| match item { Value::Text(s) => Some(s), _ => None }).collect(),
                _ => Default::default(),
            };
            session.registered = strings(out.remove("operators"));
            session.repeatable = strings(out.remove("repeatable_operators"));
            session.enabled = strings(out.remove("addons"));
            let draw_spaces = strings(out.remove("draw_spaces"));
            run.touched |= draw_spaces != session.draw_spaces;
            session.draw_spaces = draw_spaces;
            if let Some(Value::List(panels)) = out.remove("panels") { session.panels = panels; }
            if let Some(key) = console_id { session.consoles.insert(key); }
            if let Some(Value::List(log)) = out.remove("reports") {
                run.warnings.extend(log.into_iter().filter_map(|line| if let Value::Text(s) = line { Some(s) } else { None }));
            }
            Ok(out.remove("value").unwrap_or(Value::Null))
        });
        if result.is_err() {
            // Python objects and closures can refer to rolled-back records. Reuse neither their
            // process state nor a handle table from a failed call.
            session = Default::default();
            run.held.clear();
            run.held_values.clear();
            run.pending_actions.clear();
            run.modes.clear();
            run.touched = before_touched;
            run.wrote = before_wrote;
            if run.engine.authored_changed_since(&checkpoint) { run.engine.restore(&checkpoint)?; }
        }
        result
    })();
    *run.commands.python_session().unwrap() = session;
    result
}

fn import_references(value: &mut serde_json::Value, source: &scope::Refs, dest: &mut scope::Refs) -> Result<(), ShimError> {
    if let Some(id) = value.get("__r").and_then(serde_json::Value::as_f64) {
        *value = serde_json::json!({"__r": dest.intern(source.get(id)?)});
    } else if let Some(fields) = value.as_object_mut() {
        for field in fields.values_mut() { import_references(field, source, dest)?; }
    } else if let Some(items) = value.as_array_mut() {
        for item in items { import_references(item, source, dest)?; }
    }
    Ok(())
}

struct Effects {
    files: BTreeMap<PathBuf, Vec<u8>>,
    file_bytes: u64,
    preferences: BTreeMap<&'static str, String>,
    scratch: PathBuf,
    draw_only:bool,
    panel_query: bool,
    storm_registered: bool,
}

impl Effects {
    fn call(&mut self, run: &mut Run<'_>, payload: Value, gpu: &mut Option<ba_edit::python_draw::Offscreen>) -> Result<Value, String> {
        if self.storm_registered {
            ba_core::dom::render::storm::with_storm_registered(|| self.dispatch(run, payload, gpu))
        } else {
            self.dispatch(run, payload, gpu)
        }
    }

    fn dispatch(&mut self, run: &mut Run<'_>, payload: Value, gpu: &mut Option<ba_edit::python_draw::Offscreen>) -> Result<Value, String> {
        let Value::List(mut parts) = payload else { return Err("invalid callback".into()); };
        if parts.is_empty() { return Err("empty callback".into()); }
        let Value::Text(method) = parts.remove(0) else { return Err("invalid callback method".into()); };
        if run.cancelled() { return Err("Python call cancelled".into()); }
        if self.draw_only && !matches!(method.as_str(),"root"|"info"|"get"|"len"|"at"|"key"|"items"|"pg"|"pk"|"iddata"|"selget"|"active"|"text"|"uid"|"properties"|"mlen"|"mget"|"meshcolint"|"uvnames"|"imgsize"|"imgpxlen"|"imgpxat"|"gpu_offscreen"|"apidatameta"|"attrs")
            && !(method=="meshcolumn" && matches!(parts.last(),Some(Value::Int(_))) || method=="imgcolumn" && parts.len()==1) {
            return Err("Studio draw callbacks may only read scene data".into());
        }
        if self.panel_query {
            let read=matches!(method.as_str(),"root"|"info"|"get"|"len"|"at"|"key"|"items"|"pg"|"pk"|"iddata"|
                "selget"|"active"|"text"|"uid"|"properties"|"file_path"|"flip_name"|"apidatameta")
                || matches!(method.as_str(),"sysprop"|"text_editor_preference")&&parts.len()<=if method=="sysprop"{2}else{1}
                || method=="operator"&&matches!(parts.get(1),Some(Value::Null));
            if !read {return Err("panel poll and draw may only read document data".into());}
        }
        let arg = |i: usize| -> Result<&str, String> { parts.get(i).and_then(Value::text).ok_or_else(|| "expected string".into()) };
        let in_scratch = |path: &str| {
            let path = Path::new(path);
            path.starts_with(&self.scratch)
                && !path.components().any(|c| c == std::path::Component::ParentDir)
        };
        let scratch_file = match method.as_str() {
            "imgload" | "imgsave" => parts.iter().filter_map(Value::text).any(in_scratch),
            "libwrite" => arg(0).is_ok_and(in_scratch),
            "lib" => arg(1).ok().and_then(|payload| serde_json::from_str::<serde_json::Value>(payload).ok())
                .is_some_and(|payload| payload["path"].as_str().is_some_and(in_scratch)),
            "imgsize" | "imgpxlen" | "imgpxat" | "imgpxset" | "imgcolumn" => {
                parts.first().and_then(|v| match v { Value::Int(id) => run.refs.record(*id as f64).ok(), _ => None })
                    .and_then(|image| run.engine.image_filepath(image).ok())
                    .is_some_and(|path| in_scratch(&path))
            }
            _ => false,
        };
        match method.as_str() {
            "hydra_engine_registration" => {
                if arg(0)? != ba_core::dom::render::storm::ENGINE || arg(1)? != "HdStormRendererPlugin" {
                    return Err("unknown Hydra render engine or delegate".into());
                }
                let Some(Value::Bool(registered)) = parts.get(2) else {
                    return Err("expected Hydra render engine registration state".into());
                };
                self.storm_registered = *registered;
                Ok(Value::Null)
            }
            "gpu_offscreen"=>{
                let input=parts.first().ok_or("expected a Python GPU frame")?;
                let frame=serde_json::from_value(rna::to_json(&as_host(input)).map_err(|e|e.message)?)
                    .map_err(|e|format!("invalid Python GPU frame: {e}"))?;
                if gpu.is_none(){*gpu=Some(ba_edit::python_draw::Offscreen::new().map_err(|e|e.to_string())?);}
                let timeout=run.budget.remaining().ok_or("Python GPU draw exceeded its deadline")?;
                gpu.as_mut().unwrap().read(&frame,run.max_heap_bytes,timeout).map(Value::Bytes).map_err(|e|e.to_string())
            }
            "file_scandir" => {
                let full = run.jail.resolve("python", arg(0)?, false)?;
                let mut result = Vec::new();
                let mut bytes = 0;
                for entry in std::fs::read_dir(full).map_err(|e| e.to_string())? {
                    let name = entry.map_err(|e| e.to_string())?.file_name();
                    let name = name.into_string().map_err(|_| "directory name is not UTF-8")?;
                    bytes += name.len() + std::mem::size_of::<Value>();
                    if result.len() as u64 >= run.max_array_length || bytes as u64 > run.max_heap_bytes {
                        return Err("directory entries exceed the script budget".into());
                    }
                    result.push(Value::Text(name));
                }
                Ok(Value::List(result))
            }
            "file_read" | "file_exists" => {
                let raw = arg(0)?;
                let full = run.jail.resolve("python", raw, false)?;
                if method == "file_exists" { return Ok(Value::Bool(self.files.contains_key(&full) || full.is_file())); }
                if let Some(data) = self.files.get(&full) { return Ok(Value::Bytes(data.clone())); }
                run.jail.read_bytes("python", raw, 0, None, run.max_array_length, run.max_heap_bytes)
                    .map(Value::Bytes).map_err(|e| e.message)
            }
            "file_write" => {
                let path = run.jail.destination("python", arg(0)?).map_err(|e| e.message)?;
                let Some(Value::Bytes(bytes)) = parts.pop() else { return Err("expected file bytes".into()); };
                let previous = self.files.get(&path).map_or(0, |b| b.len() as u64);
                let used = self.file_bytes - previous + bytes.len() as u64;
                if used > run.max_heap_bytes { return Err("Python writes exceed the script heap budget".into()); }
                self.file_bytes = used;
                self.files.insert(path, bytes);
                Ok(Value::Null)
            }
            "operator" => {
                let id = canonical_operator(arg(0)?);
                let id = id.as_str();
                // File operators on this allowlist use only the worker's private
                // scratch, never the caller's file roots.
                let private_io = matches!(id,
                    "import_scene.gltf" | "export_scene.gltf" | "import_scene.fbx" | "export_scene.fbx" |
                    "import_anim.bvh" | "import_curve.svg" | "uv.export_layout" | "render.render"
                );
                if !private_io && (super::host_io::binding(id).is_some() || ba_bl_ops::requires_file_io(id)
                    || OPERATORS.lines().any(|op| op == id)
                    || matches!(id.split('.').next(), Some("wm" | "file" | "screen" | "script" | "preferences" | "extensions" | "render")))
                { return Err(format!("bpy.ops.{id} is not available to the confined Python worker")); }
                let to_json = |value: &Value| rna::to_json(&as_host(value)).map_err(|e| e.message);
                let args = [
                    HostValue::from(id),
                    match parts.get(1) { Some(Value::Map(_)) => HostValue::from(to_json(&parts[1])?.to_string()), _ => HostValue::Null },
                    match parts.get(2) { Some(Value::Map(_)) => HostValue::from(to_json(&parts[2])?.to_string()), _ => HostValue::Null },
                ];
                let result = if private_io {
                    let private = std::sync::Arc::new(super::fs::Jail::new(Some(self.scratch.clone()),Vec::new(),run.config.script_max_source_bytes));
                    let save = std::mem::replace(&mut run.jail,private.clone());
                    let result = scope::with_jail(private,|| scope::enter(run, || super::ops::call(Vec::from(args))));
                    run.jail = save;
                    result
                } else {
                    scope::enter(run, || super::ops::call(Vec::from(args)))
                };
                result.map(take_host).map_err(host_message)
            }
            "operator_dialog" => {
                if !run.engine.screen_editor_attached() {return Err("Python dialogs require Studio".into());}
                let kind=match arg(0)? {
                    "FILE_SELECTOR"=>"FILE_SELECTOR",
                    "PROPS_DIALOG"=>"PROPS_DIALOG",
                    "CONFIRM"=>"CONFIRM",
                    _=>return Err("unknown Python dialog kind".into()),
                };
                let mode=match arg(3)? {
                    "open"=>"open","save"=>"save","directory"=>"directory",
                    "properties"=>"properties","confirm"=>"confirm",
                    _=>return Err("unknown Python dialog mode".into()),
                };
                let mut properties=serde_json::Map::new();
                for (key,index) in [("dialog",1),("title",4)] {
                    properties.insert(key.into(),serde_json::Value::from(arg(index)?));
                }
                for (key,index) in [("options",5),("layout",6)] {
                    if let Some(value)=parts.get(index) {
                        properties.insert(key.into(),rna::to_json(&as_host(value)).map_err(|e|e.message)?);
                    }
                }
                run.engine.push_file_editor_request(ba_core::dom::FileEditorRequest{
                    kind,operator:"script.python_operator",title:"Python Operator",mode,
                    filepath:arg(2)?.to_owned(),properties,
                });
                Ok(Value::Null)
            }
            "properties" => {
                let Some(Value::List(ids)) = parts.first() else { return Err("expected record indices".into()); };
                let Some(Value::List(keys)) = parts.get(1) else { return Err("expected property names".into()); };
                Ok(Value::List(ids.iter().map(|id| Value::List(keys.iter().map(|key| {
                    rna::python_call(run, "get", vec![as_host(id), as_host(key)]).map_or(Value::Missing, take_host)
                }).collect())).collect()))
            }
            "clipboard" => {
                let buffer = run.commands.clipboard().ok_or("this runner has no clipboard")?;
                if let Some(Value::Text(text)) = parts.pop() { *buffer = text; return Ok(Value::Null); }
                Ok(Value::from(buffer.as_str()))
            }
            "set_many" => {
                let Some(Value::List(rows)) = parts.pop() else { return Err("expected RNA rows".into()); };
                for row in rows {
                    let Value::List(args) = row else { return Err("expected RNA row".into()); };
                    rna::python_call(run, "set", args.iter().map(as_host).collect()).map_err(host_message)?;
                }
                Ok(Value::Null)
            }
            "file_path" => Ok(Value::from(run.engine.file_path())),
            "flip_name" => {
                let source=arg(0)?;
                let name=if matches!(parts.get(1),Some(Value::Bool(true))) {
                    source.rsplit_once('.').filter(|(_,suffix)|!suffix.is_empty() && suffix.bytes().all(|b|b.is_ascii_digit()))
                        .map_or(source,|(stem,_)|stem)
                }else{source};
                Ok(Value::from(ba_core::dom::apimesh::flip_side(name).as_str()))
            }
            "refresh_addon_inventory" => Ok(refresh_inventory(run.engine)),
            "extension_preferences" => {
                let home = ba_protocol::platform::config_dir().join("extensions");
                run.engine.with_user_preferences(|user| {
                    let root = user.root();
                    let rows = user.list(root, "extension_repos").filter_map(|row| {
                        let module = user.text(row, "module").filter(|name| module_name(name))?;
                        let flags = user.int(row, "flag").unwrap_or(0);
                        let directory = if flags & 4 == 0 { home.join(module) }
                            else { PathBuf::from(user.text(row, "custom_dirpath").unwrap_or("")) };
                        Some(Value::map([
                            ("name", Value::from(user.text(row, "name").unwrap_or(module))),
                            ("module", Value::from(module)),
                            ("directory", Value::from(directory.to_string_lossy().as_ref())),
                            ("remote_url", Value::from(user.text(row, "remote_url").unwrap_or(""))),
                            ("source", Value::from(if user.int(row, "source").unwrap_or(0) == 0 { "USER" } else { "SYSTEM" })),
                            ("enabled", Value::Bool(flags & 2 == 0)),
                            ("use_remote_url", Value::Bool(flags & 8 != 0)),
                            ("use_cache", Value::Bool(flags & 1 == 0)),
                            ("asset_library_auth", Value::Bool(flags & (1 << 7) != 0)),
                        ]))
                    }).collect();
                    let active = user.int(root, "active_extension_repo").unwrap_or(0);
                    Ok(Value::map([("active_repo", Value::Int(active)), ("repos", Value::List(rows))]))
                }).map_err(|e| e.message)
            }
            "asset_library_preferences" => run.engine.with_user_preferences(|user| {
                Ok(Value::List(user.list(user.root(), "asset_libraries").map(|row| {
                    let flags = user.int(row, "flag").unwrap_or(0);
                    Value::map([
                        ("name", Value::from(user.text(row, "name").unwrap_or(""))),
                        ("path", Value::from(user.text(row, "dirpath").unwrap_or(""))),
                        ("remote_url", Value::from(user.text(row, "remote_url").unwrap_or(""))),
                        ("extension_id", Value::from(user.text(row, "extension_id").unwrap_or(""))),
                        ("enabled", Value::Bool(flags & 2 == 0)),
                        ("use_remote_url", Value::Bool(flags & 4 != 0)),
                    ])
                }).collect()))
            }).map_err(|e| e.message),
            "remote_asset_libraries_preference" => run.engine.with_user_preferences(|user| {
                Ok(Value::Bool(user.int(user.root(), "experimental.use_remote_asset_libraries").unwrap_or(0) != 0))
            }).map_err(|e| e.message),
            "cycles_addon_features" => {
                let (osl, oidn) = ba_core::cycles_live::cycles_addon_features().map_err(|e| e.to_string())?;
                Ok(Value::List(vec![Value::Bool(osl), Value::Bool(oidn)]))
            }
            "cycles_debug_preference" => run.engine.with_user_preferences(|user| {
                Ok(Value::Bool(user.int(user.root(), "experimental.use_cycles_debug").unwrap_or(0) != 0))
            }).map_err(|e| e.message),
            "text_editor_preference" => {
                let key = match arg(0)? {
                    "text_editor" => "text_editor", "text_editor_args" => "text_editor_args",
                    _ => return Err("unsupported text editor preference".into()),
                };
                if parts.len() > 1 {
                    let setting = arg(1)?;
                    let max = if key == "text_editor" { 1023 } else { 255 };
                    self.preferences.insert(key,setting[..setting.floor_char_boundary(setting.len().min(max))].to_owned());
                    return Ok(Value::Null);
                }
                if let Some(setting) = self.preferences.get(key) { return Ok(Value::from(setting.as_str())); }
                run.engine.with_user_preferences(|u|Ok(Value::from(u.text(u.root(),key).unwrap_or("")))).map_err(|e| e.message)
            }
            "active" if parts.is_empty() => Ok(run.engine.active_object().map_or(Value::Null, |h| {
                Value::map([("__r", Value::Float(run.refs.intern(RnaRef::Record(h))))])
            })),
            // Python's private scratch is outside the caller's file roots.
            _ if scratch_file => {
                let private = std::sync::Arc::new(super::fs::Jail::new(Some(self.scratch.clone()),Vec::new(),run.config.script_max_source_bytes));
                let save = std::mem::replace(&mut run.jail,private.clone());
                let result = scope::with_jail(private,|| rna::python_call(run,&method,parts.iter().map(as_host).collect()));
                run.jail = save;
                result.map(take_host).map_err(host_message)
            }
            _ => rna::python_call(run,&method,parts.into_iter().map(|arg|match arg{
                Value::Bytes(bytes)=>HostValue::Bytes(bytes),
                other=>as_host(&other),
            }).collect()).map(take_host).map_err(host_message),
        }
    }

    fn publish(self, run: &mut Run<'_>) -> Result<(), ShimError> {
        if self.files.is_empty() { return self.publish_preferences(run); }
        let scratch = run.commands.private_tempdir().ok_or_else(|| ShimError::unsupported("Python writes require session scratch storage"))?;
        let mut local = RunFiles::new(&scratch.join("python"), run.config.file_rollback_max_bytes);
        local.begin(true);
        let journal = run.commands.files();
        let position = journal.position();
        let result = (|| {
            for (path, bytes) in self.files {
                let mut own_key = None;
                let mut outer_key = None;
                run.jail.write("python", &path.to_string_lossy(), &bytes, &mut |full| {
                    own_key = local.before_write(full)?;
                    outer_key = journal.before_write(full)?;
                    Ok(())
                })?;
                if let Some(key) = own_key { local.after_write(&key); }
                if let Some(key) = outer_key { journal.after_write(&key); }
            }
            Ok::<(), CommandError>(())
        })();
        let result = result.and_then(|()| {
            if self.preferences.is_empty() { return Ok(()); }
            run.engine.edit_user_preferences(|u| {
                for (key,setting) in self.preferences { u.set_text(u.root(),key,&setting)?; }
                Ok(())
            }).map_err(rna::shim_command_error)
        });
        if let Err(error) = result {
            let rolled_back = local.rollback();
            journal.abandon_since(position);
            local.end();
            rolled_back.map_err(|e| ShimError::invalid(e.message))?;
            return Err(ShimError::invalid(error.message));
        }
        local.end();
        Ok(())
    }
}

impl Effects {
    fn publish_preferences(self, run: &Run<'_>) -> Result<(), ShimError> {
        if self.preferences.is_empty() { return Ok(()); }
        run.engine.edit_user_preferences(|u| {
            for (key,setting) in self.preferences { u.set_text(u.root(),key,&setting)?; }
            Ok(())
        })
    }
}

fn host_message(error: HostValue) -> String {
    match error {
        HostValue::Error(e) | HostValue::Located(e) => e.message.to_string_lossy().into_owned(),
        HostValue::Interrupt => "Python call cancelled".into(),
        _ => "Python RNA callback failed".into(),
    }
}

fn as_host(value: &Value) -> HostValue {
    match value {
        Value::Null => HostValue::Null,
        Value::Missing => HostValue::Undefined,
        Value::Bool(b) => HostValue::Bool(*b),
        Value::Int(i) => HostValue::Number(*i as f64),
        Value::Float(n) => HostValue::Number(*n),
        Value::Text(s) => HostValue::from(s.as_str()),
        Value::Bytes(b) => HostValue::Bytes(b.clone()),
        Value::List(v) => HostValue::array(v.iter().map(as_host)),
        Value::Map(m) => HostValue::object(m.iter().map(|(k, v)| (k.as_str(), as_host(v)))),
    }
}

pub(super) fn take_host(value: HostValue) -> Value {
    match value {
        HostValue::Null => Value::Null,
        HostValue::Bool(b) => Value::Bool(b),
        HostValue::Number(n) if n.fract() == 0. && n.abs() < 9.0e15 => Value::Int(n as i64),
        HostValue::Number(n) => Value::Float(n),
        HostValue::String(s) => Value::Text(s.to_string_lossy().into_owned()),
        HostValue::Bytes(b) | HostValue::Buffer(b) => Value::Bytes(b),
        HostValue::TypedArray(a) => Value::Bytes(a.with_bytes(|b| b.to_vec())),
        HostValue::Array(v) => Value::List(v.into_iter().map(|v| v.map_or(Value::Missing, take_host)).collect()),
        HostValue::Object(m) => Value::map(m.into_iter().map(|(k, v)| (k.to_string_lossy().into_owned(), take_host(v)))),
        _ => Value::Missing,
    }
}
