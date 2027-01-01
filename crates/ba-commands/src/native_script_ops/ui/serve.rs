//! Studio's records, drawn by one VM that keeps `bl_ui` loaded. While the document is as it
//! was, a region is answered without running any interface code; after an edit it is drawn
//! again and resent only when its record differs.

use super::super::budget::{Budget, with_budget};
use super::super::fs::Jail;
use super::super::modules::{self, STUB};
use super::super::origin::{Policy, ScriptOrigin};
use super::super::scope::{Refs, Run, Stats, enter};
use super::super::{Session, vm};
use crate::handlers::script_modules::{Roots, SourceLimits};
use ba_protocol::{CommandError, ErrorCode};
use psychoscript::{HostValue, Limits, LiveSession, ProgramOptions, Runtime, Val};
use serde_json::{Value, json};
use std::cell::RefCell;
use std::collections::HashMap;
use std::sync::Arc;
use std::time::Instant;

/// The program the VM starts with: it keeps `bl_ui` and gives the host one function.
const ENTRY: &str = r#"
import * as __studio_ui from "bl_ui";
globalThis.__studio_draw = text => {
    const params = JSON.parse(text);
    const draw = () => {
        const members = {};
        for (const [name, path] of Object.entries(params.members ?? {})) members[name] = __studio_ui.resolve(path);
        return __studio_ui.draw({ ...params, members });
    };
    if (params.window === undefined || params.window === null) return draw();
    const window = C.window_manager.windows.find(w => w.session_uid === params.window);
    if (window === undefined) throw Error("The editor window was closed");
    return C.temp_override({ window }, draw);
};
"#;

/// Handles the VM may collect before it is started again, so a long session does not grow.
const MAX_HANDLES: usize = 1 << 19;
const MAX_RECORDS: usize = 512;
/// A draw that runs this long is stuck.
const DRAW_MS: u64 = 10_000;

/// What draw code reads: the document and the session state beside it.
#[derive(PartialEq, Eq)]
struct Environment {
    document: u64,
    file: u64,
    preferences: u64,
    project: u64,
    jobs: usize,
    addons: usize,
}

impl Environment {
    fn of(session: &mut Session<'_>) -> Self {
        Self {
            document: session.engine.doc_generation(),
            file: session.engine.file_generation(),
            preferences: session.engine.preferences_revision(),
            project: session.engine.project_revision(),
            jobs: session.engine.session_jobs().count(),
            addons: session.commands.python_session().map_or(0, |python| python.registered.len()),
        }
    }
}

struct Record {
    etag: u64,
    environment: Environment,
    packed: Arc<str>,
}

struct Warm {
    live: LiveSession,
    refs: Refs,
    file: u64,
}

#[derive(Default)]
struct Studio {
    warm: Option<Warm>,
    records: HashMap<String, Record>,
    etag: u64,
}

thread_local! {
    static STUDIO: RefCell<Studio> = RefCell::default();
}

fn failed(message: impl std::fmt::Display) -> CommandError {
    CommandError::new(ErrorCode::InternalError, format!("interface draw: {message}"))
}

/// Runs `f` with a run of `session` on this thread, as a program's host calls expect one.
fn with_session<T>(session: &mut Session<'_>, refs: &mut Refs, f: impl FnOnce() -> T) -> T {
    let budget = Arc::new(Budget::new(DRAW_MS, "interface draw", Instant::now()));
    let checkpoint = session.engine.checkpoint();
    let mut run = Run {
        config: session.config,
        background: false,
        engine: &mut *session.engine,
        commands: &mut *session.commands,
        cancel: session.cancel.clone(),
        budget: Arc::clone(&budget),
        policy: Policy { origin: ScriptOrigin::Caller, rollback: false, root: None },
        jail: Arc::new(Jail::new(None, Vec::new(), 0)),
        refs: std::mem::take(refs),
        apidata_mains: Default::default(),
        apidata_graphs: Default::default(),
        mesh_column: None,
        scalar_property: None,
        bmeshes: Vec::new(),
        shapes: Default::default(),
        shape_pending_pose: Default::default(),
        shape_pending_presentation: None,
        shape_bounds: Default::default(),
        stats: Stats::default(),
        warnings: Vec::new(),
        save_problems: None,
        files: Vec::new(),
        previews: Vec::new(),
        touched: false,
        wrote: false,
        import_generation: None,
        saved: Vec::new(),
        operators: Vec::new(),
        redo_operator: None,
        script_repeat: None,
        replaced: None,
        max_array_length: u64::MAX,
        max_heap_bytes: u64::MAX,
        asset_pins: Default::default(),
        held: Default::default(),
        driven_writes: Default::default(),
        clean: checkpoint,
        modes: Default::default(),
        held_values: Default::default(),
        pending_actions: Default::default(),
        clobbered: Default::default(),
        clobber_events: Default::default(),
    };
    let result = enter(&mut run, || with_budget(budget, f));
    *refs = std::mem::take(&mut run.refs);
    result
}

fn start(session: &mut Session<'_>) -> Result<Warm, CommandError> {
    let registry = ba_ext::Registry::new(None, &json!({})).map_err(|e| failed(format!("{e:?}")))?;
    let source = format!("{STUB} {} \n{ENTRY}", super::super::shape::BIND);
    let limits = Limits::default();
    let max_source = session.config.script_max_source_bytes as usize + source.len();
    let (module_system, _) = modules::system(
        &Roots::default(),
        None,
        SourceLimits { entry: max_source, module: max_source },
        &registry,
        None,
        ScriptOrigin::Caller,
    );
    let compiled = module_system
        .prepare_entry(&source, "<studio-ui>", false)
        .map_err(failed)?
        .compile(&Runtime::make().limits(Limits { max_source_bytes: Some(max_source), ..limits }))
        .map_err(|diagnostic| failed(diagnostic.message_lossy()))?;
    let bindings = Arc::new(vm::HostBindings::new(Vec::new(), false));
    let runtime = vm::with_globals(
        modules::runtime(&module_system).map_err(failed)?,
        module_system,
        bindings,
        Value::Null,
        HostValue::Undefined,
        None,
        false,
    )
    .limits(limits);
    let mut refs = Refs::default();
    let live = with_session(session, &mut refs, || runtime.live_session(&compiled, &ProgramOptions::new()))
        .map_err(|diagnostic| failed(diagnostic.message_lossy()))?;
    Ok(Warm { live, refs, file: session.engine.file_generation() })
}

/// The packed record of `params`.
fn draw(warm: &mut Warm, session: &mut Session<'_>, params: &str) -> Result<String, String> {
    let Warm { live, refs, .. } = warm;
    let drawn = with_session(session, refs, || {
        live.enter(|ctx| {
            let outcome = ctx.get_global("__studio_draw").and_then(|draw| {
                let params = ctx.string(params);
                ctx.call(draw, Val::undefined(), &[params])
            });
            match outcome {
                Ok(packed) => ctx.text(packed).map(|text| text.into_owned()).ok_or_else(|| "no record".to_owned()),
                Err(thrown) => Err(ctx.format_val(thrown)),
            }
        })
    });
    let _ = live.take_logs();
    let _ = live.take_unhandled_rejections();
    let packed = drawn.map_err(|diagnostic| diagnostic.message_lossy())??;

    Ok(packed)
}

/// Answers one window's requests, `{params, etag}` each, in order: `{same: true}` when the
/// record the client holds still stands, else `{etag, record}` or `{error}`. An empty list only
/// starts the VM.
pub fn serve(session: &mut Session<'_>, requests: &[Value]) -> Result<Vec<Value>, CommandError> {
    STUDIO.with_borrow_mut(|studio| {
        let environment = Environment::of(session);
        if studio.warm.as_ref().is_some_and(|warm| {
            warm.file != environment.file || warm.live.is_fatal() || warm.refs.len() > MAX_HANDLES
        }) {
            studio.warm = None;
            studio.records.clear();
        }
        let mut replies = Vec::with_capacity(requests.len());
        if requests.is_empty() && studio.warm.is_none() {
            studio.warm = Some(start(session)?);
        }
        static TRACE: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
        let trace = *TRACE.get_or_init(|| std::env::var_os("BA_STUDIO_VIEWPORT_PERF").is_some());
        for request in requests {
            let request_params=&request["params"];
            let params = request_params.to_string();
            let held = request["etag"].as_u64();
            // Menus poll operators, whose answers may rest on state no data-block records.
            let cached = request["params"]["what"] != "menu";
            if cached
                && let Some(record) = studio.records.get(&params)
                && record.environment == Environment::of(session)
            {
                replies.push(if held == Some(record.etag) {
                    json!({"same": true})
                } else {
                    json!({"etag": record.etag, "record": &*record.packed})
                });
                continue;
            }
            let warm = match &mut studio.warm {
                Some(warm) => warm,
                empty => empty.insert(start(session)?),
            };
            let started=trace.then(Instant::now);
            let drawn=draw(warm, session, &params);
            if let Some(us)=started.map(|at|at.elapsed().as_micros()).filter(|&us|us>=5_000) {
                eprintln!("BA_STUDIO_RECORD what={} region={} name={} space={} context={} us={us}",
                    request_params["what"].as_str().unwrap_or("-"),request_params["region"].as_str().unwrap_or("-"),
                    request_params["name"].as_str().unwrap_or("-"),request_params["space"].as_str().unwrap_or("-"),
                    request_params["context"].as_str().unwrap_or("-"));
            }
            match drawn {
                Ok(packed) => {
                    let previous = studio.records.get(&params);
                    // Most edits leave most records as they were.
                    let etag = match previous {
                        Some(record) if *record.packed == *packed => record.etag,
                        _ => {
                            studio.etag += 1;
                            studio.etag
                        }
                    };
                    replies.push(if held == Some(etag) {
                        json!({"same": true})
                    } else {
                        json!({"etag": etag, "record": packed})
                    });
                    if studio.records.len() >= MAX_RECORDS {
                        studio.records.clear();
                    }
                    let environment = Environment::of(session);
                    studio.records.insert(params, Record { etag, environment, packed: packed.into() });
                }
                Err(error) => {
                    studio.records.remove(&params);
                    replies.push(json!({"error": error}));
                }
            }
        }
        Ok(replies)
    })
}
