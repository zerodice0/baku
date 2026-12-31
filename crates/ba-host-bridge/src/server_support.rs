//! Stateless server-side protocol, admission, and work-kind helpers moved out
//! of the retired daemon server.

use ba_commands::Admitted;
use ba_commands::HandlerRegistry;
use ba_protocol::{CommandError, ErrorCode, PROTOCOL_VERSION, Request, Response};
use ba_spec::SpecRegistry;
use serde_json::{Value, json};
use std::sync::OnceLock;

pub(crate) use crate::bku2_ext;
pub(crate) use crate::bku2_session;
pub(crate) use crate::studio;

pub(crate) enum Work {
    Command(Admitted),
    Panel(Admitted),
    Invoke(Admitted),
    #[allow(dead_code)]
    SetFrame(i32),
    #[cfg(feature = "farm")]
    #[allow(dead_code)]
    FarmPreflight(Admitted, bool, bool, Vec<String>),
}

pub(crate) mod session_rpc {
    use super::{Work, admit};
    use ba_protocol::watch::Query;
    use ba_protocol::{Request, Response};
    use ba_ui_rpc::binary::Call;
    use serde_json::{Value, json};
    use std::collections::HashMap;
    use std::io;
    use std::path::{Path, PathBuf};
    use std::sync::{Arc, LazyLock, Mutex};
    use std::time::UNIX_EPOCH;

    pub(crate) const BKU2_ANIM_EDIT_OPS: [&str; 5] = [
        "anim.keys.set",
        "anim.keys.delete",
        "anim.track.add",
        "anim.clip.set_length",
        "anim.clip.set_loop",
    ];

    #[derive(Clone, Copy, PartialEq, Eq)]
    struct FileMetaStamp {
        mtime_ns: u128,
        len: u64,
    }

    fn stat_stamp(path: &Path) -> Option<FileMetaStamp> {
        let meta = std::fs::metadata(path).ok()?;
        let mtime_ns = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map_or(0, |duration| duration.as_nanos());
        Some(FileMetaStamp { mtime_ns, len: meta.len() })
    }

    struct CachedRegistryEntry {
        lock: Option<FileMetaStamp>,
        lock_hash: Option<blake3::Hash>,
        project_policy: Option<FileMetaStamp>,
        user_policy: Option<FileMetaStamp>,
        registry: Arc<ba_ext::Registry>,
    }

    pub(crate) fn resolve_extensions_project(extensions: Option<&str>) -> Option<PathBuf> {
        extensions
            .filter(|v| !v.is_empty())
            .map(PathBuf::from)
            .or_else(|| {
                std::env::var_os("BAKU_SESSION_EXTENSIONS")
                    .map(PathBuf::from)
                    .filter(|p| p.is_absolute())
            })
            .or_else(ba_ext::env_extensions_project)
    }

    /// Reuse the registry while its extension lockfile and policies are unchanged.
    pub(crate) fn cached_registry(project: Option<PathBuf>) -> io::Result<Arc<ba_ext::Registry>> {
        static CACHE: LazyLock<Mutex<HashMap<Option<PathBuf>, CachedRegistryEntry>>> =
            LazyLock::new(|| Mutex::new(HashMap::new()));

        let key = project
            .as_ref()
            .map(|path| std::fs::canonicalize(path).unwrap_or_else(|_| path.clone()));
        let lock_path = key.as_ref().map(|dir| dir.join(ba_ext::LOCKFILE_NAME));
        let lock = lock_path.as_deref().and_then(stat_stamp);
        let project_policy = key
            .as_ref()
            .and_then(|dir| stat_stamp(&dir.join(".baku/extensions/policy.json")));
        let user_policy = ba_ext::user_extensions_config_path().as_deref().and_then(stat_stamp);

        let same_policies = |entry: &CachedRegistryEntry| {
            entry.project_policy == project_policy && entry.user_policy == user_policy
        };
        {
            let entries = CACHE.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(entry) = entries.get(&key)
                && entry.lock == lock
                && same_policies(entry)
            {
                return Ok(Arc::clone(&entry.registry));
            }
        }

        let lock_hash = match lock_path.as_deref() {
            Some(path) if lock.is_some() => Some(blake3::hash(&std::fs::read(path)?)),
            _ => None,
        };

        {
            let mut entries = CACHE.lock().unwrap_or_else(|error| error.into_inner());
            if let Some(entry) = entries.get_mut(&key)
                && entry.lock_hash == lock_hash
                && same_policies(entry)
            {
                entry.lock = lock;
                return Ok(Arc::clone(&entry.registry));
            }
        }

        let registry = Arc::new(ba_ext::Registry::new(project, &Value::Null).map_err(io::Error::other)?);
        CACHE.lock().unwrap_or_else(|error| error.into_inner()).insert(
            key,
            CachedRegistryEntry {
                lock,
                lock_hash,
                project_policy,
                user_policy,
                registry: Arc::clone(&registry),
            },
        );
        Ok(registry)
    }

    pub(crate) fn extensions_list(registry: &ba_ext::Registry) -> io::Result<Value> {
        let mut items = Vec::new();
        for manifest in registry.manifests().map_err(io::Error::other)? {
            let mut item = json!({
                "id": manifest.id,
                "version": manifest.version,
                "summary": manifest.summary,
                "operations": manifest.operations.keys().collect::<Vec<_>>(),
            });
            if let Some(spec) = manifest.panel {
                item["panel"] = json!(spec);
            }
            items.push(item);
        }
        Ok(json!({"extensions": items}))
    }

    pub(crate) enum ReplyKind {
        Panel(Box<ba_ext::PanelSpec>),
        Overlay,
        Raw,
        Frame,
        Invoke,
        AnimEdit,
    }

    impl ReplyKind {
        pub(crate) fn message(self, response: Response, binary: bool) -> io::Result<Value> {
            if let Some(error) = response.error {
                return Ok(json!({"error": error}));
            }
            let mut receipt = response.result.ok_or_else(|| io::Error::other("missing operation result"))?;
            Ok(match self {
                Self::Frame => {
                    if !binary && let Some(object) = receipt.as_object_mut() {
                        object.remove("scene_revision");
                    }
                    receipt
                }
                Self::Raw => receipt,
                Self::AnimEdit => {
                    let revision = receipt.as_object_mut()
                        .and_then(|object| object.remove("scene_revision")).unwrap_or(Value::Null);
                    json!({"anim_edit": true, "result": receipt, "scene_revision": revision})
                }
                Self::Panel(spec) => {
                    let result = receipt["result"].take();
                    ba_ext::validate_panel(&spec, &result).map_err(io::Error::other)?;
                    result
                }
                Self::Overlay => {
                    let result = receipt["result"].take();
                    ba_ext::validate_overlay(&result).map_err(io::Error::other)?;
                    result
                }
                Self::Invoke => {
                    let result = receipt["result"].take();
                    if binary {
                        json!({"result": result, "scene_revision": receipt["scene_revision"]})
                    } else {
                        json!({"result": result})
                    }
                }
            })
        }
    }

    pub(crate) enum Plan {
        Immediate(Value),
        Dispatch(Request, Work, ReplyKind),
    }

    pub(crate) fn binary_query(call: Call) -> Result<Query, Call> {
        Ok(match call {
            Call::SetFrame { session, frame } => Query::SetFrame { session, frame },
            Call::ExtList { session } => Query::ExtList { session },
            Call::ExtPanel { session, id, selection } => Query::ExtPanel { session, id, selection: Some(selection) },
            Call::ExtOverlay { session, id, selection } => Query::ExtOverlay { session, id, selection },
            Call::ExtInvoke { session, id, operation, input } => Query::ExtInvoke {
                session, id, operation, input: input.into_input(),
            },
            Call::AnimKeysList { session } => Query::AnimKeysList { session },
            Call::AnimKeysEdit { session, operation, input } => Query::AnimKeysEdit {
                session, operation, input: input.into_input(),
            },
            other => return Err(other),
        })
    }

    pub(crate) fn prepare(q: Query, extensions: Option<&str>) -> io::Result<Plan> {
        match q {
            Query::SetFrame { frame, .. } => {
                return Ok(Plan::Dispatch(
                    Request::new("scene.set_frame", json!({"frame": frame})),
                    Work::SetFrame(frame),
                    ReplyKind::Frame,
                ));
            }
            Query::AnimKeysList { .. } => {
                let req = Request::new("anim.keys.list", json!({}));
                let admitted = admit(&req).map_err(io::Error::other)?;
                return Ok(Plan::Dispatch(req, Work::Panel(admitted), ReplyKind::Raw));
            }
            Query::AnimKeysEdit { operation, input, .. } => {
                if !BKU2_ANIM_EDIT_OPS.contains(&operation.as_str()) {
                    return Err(io::Error::new(io::ErrorKind::InvalidInput, "unknown keyframe edit operation"));
                }
                let req = Request::new(&operation, input);
                let admitted = admit(&req).map_err(io::Error::other)?;
                return Ok(Plan::Dispatch(req, Work::Invoke(admitted), ReplyKind::AnimEdit));
            }
            _ => {}
        }

        let project = resolve_extensions_project(extensions);
        let registry = cached_registry(project.clone())?;
        #[derive(Clone, Copy, PartialEq, Eq)]
        enum ExtKind {
            Panel,
            Overlay,
            Invoke,
        }
        let (id, operation, mut input, kind) = match q {
            Query::ExtList { .. } => return Ok(Plan::Immediate(extensions_list(&registry)?)),
            Query::ExtPanel { id, selection, .. } => {
                let spec = registry.panel(&id).map_err(io::Error::other)?
                    .ok_or_else(|| io::Error::other("no enabled panel"))?;
                (id, spec.state_op, json!({"selection": selection.unwrap_or_default()}), ExtKind::Panel)
            }
            Query::ExtOverlay { id, selection, .. } => {
                let spec = registry.panel(&id).map_err(io::Error::other)?
                    .ok_or_else(|| io::Error::other("no enabled panel"))?;
                let op = spec.overlay_op.ok_or_else(|| io::Error::other("panel declares no overlay_op"))?;
                (id, op, json!({"selection": selection}), ExtKind::Overlay)
            }
            Query::ExtInvoke { id, operation, input, .. } => (id, operation, input, ExtKind::Invoke),
            _ => return Err(io::ErrorKind::InvalidInput.into()),
        };

        let read = kind != ExtKind::Invoke;
        let selector = registry.selector(&id, Some(&operation)).map_err(io::Error::other)?;
        let op = registry.resolve(&selector).map_err(io::Error::other)?;
        let panel = op.package.manifest.panel.as_ref();
        let panel_ok = match (kind, panel) {
            (ExtKind::Panel, Some(spec)) => operation == spec.state_op,
            (ExtKind::Overlay, Some(spec)) => spec.overlay_op.as_deref() == Some(operation.as_str()),
            (ExtKind::Invoke, _) => true,
            _ => false,
        };
        if op.id != id || op.op != operation || !panel_ok {
            return Err(io::Error::other("INDEX_CHANGED"));
        }
        // Only discard a selection when the operation has explicitly ruled it out.
        if read
            && op.schema["additionalProperties"] == false
            && op.schema["properties"].get("selection").is_none()
        {
            input = json!({});
        }
        // The verified facade validates a brief adapter's normalized result.
        if !(op.has_brief_adapter && input["brief"].is_string()) {
            op.validate_input(&input).map_err(io::Error::other)?;
        }

        let mut script = Request::new(
            "script.run",
            json!({
                "code": "return (await ba.extensions.use(params)).output;",
                "params": {"module": selector, "input": input},
                "atomic": true, "rollback": read, "max_result_mb": 1,
            }),
        );
        script.extensions = project.map(|p| p.to_string_lossy().into_owned());
        let admitted = admit(&script).map_err(io::Error::other)?.inline_script_result();
        let (work, reply_kind) = match kind {
            ExtKind::Invoke => (Work::Invoke(admitted), ReplyKind::Invoke),
            ExtKind::Panel => (Work::Panel(admitted), ReplyKind::Panel(Box::new(panel.unwrap().clone()))),
            ExtKind::Overlay => (Work::Panel(admitted), ReplyKind::Overlay),
        };
        Ok(Plan::Dispatch(script, work, reply_kind))
    }
}

pub(crate) fn protocol_error(client: u32) -> CommandError {
    let theirs = match client {
        0 => "none (a client from before protocol versions, ba 0.4.0 or older)".to_string(),
        version => version.to_string(),
    };
    let restart = if client > PROTOCOL_VERSION {
        "The daemon is the older one: restart the session (ba daemon restart --session NAME)."
    } else {
        "Restart your ba CLI / MCP server so it runs the same ba as this daemon."
    };
    CommandError::new(
        ErrorCode::InvalidState,
        format!(
            "ba protocol mismatch: this daemon (build {}) speaks protocol {PROTOCOL_VERSION}, the request carried protocol {theirs}; the command did not run. {restart}",
            build()
        ),
    )
    .with_hint(restart)
    .with_details(json!({
        "daemon_build": build(),
        "daemon_protocol": PROTOCOL_VERSION,
        "client_protocol": client,
    }))
}

/// The answer to a request a stopping daemon will not run.
pub(crate) fn stopping_error() -> CommandError {
    CommandError::new(
        ErrorCode::SessionStopping,
        "the session's daemon is shutting down; the command did not run",
    )
}

/// Commands that replace the whole scene.
const SCENE_REPLACING: [&str; 2] = ["session.open", "session.reset"];

/// Whether `cmd` discards the scene it would run on.
pub(crate) fn replaces_scene(cmd: &str) -> bool {
    SCENE_REPLACING.contains(&cmd)
}

fn normalized(params: &Value) -> Value {
    if params.is_null() {
        json!({})
    } else {
        params.clone()
    }
}

/// The request's params with unambiguous strings read as their schema types
/// (`ba_spec::coerce_params`), as dispatch does for scene commands.
pub(crate) fn request_params(req: &Request) -> Value {
    let mut params = normalized(&req.params);
    if let Some(spec) = specs().get(&req.cmd) {
        ba_spec::coerce_params(&mut params, &spec.params_schema);
    }
    params
}

/// Attach deprecated-parameter warnings to a successful response.
pub(crate) fn with_deprecations(mut response: Response, warnings: &[String]) -> Response {
    if let Some(result) = response.result.as_mut() {
        ba_spec::deprecated::attach_warnings(result, warnings);
    }
    response
}

/// The build id stamped on every outgoing response (clients report a mismatch, never block).
pub(crate) fn build() -> &'static str {
    env!("BA_BUILD_COMMIT")
}

pub(crate) fn specs() -> &'static SpecRegistry {
    static SPECS: OnceLock<SpecRegistry> = OnceLock::new();
    SPECS.get_or_init(SpecRegistry::load_all)
}

/// The command validation of every request that goes to the actor, done as it arrives.
pub(crate) fn admit(req: &Request) -> Result<Admitted, CommandError> {
    HandlerRegistry::shared().admit(&req.cmd, &req.params, specs())
}

/// Validate control-plane params against the command's spec.
pub(crate) fn validate_job_params(cmd: &str, params: &Value) -> Result<(), CommandError> {
    let Some(spec) = specs().get(cmd) else {
        return Ok(());
    };
    ba_spec::check(cmd, params, &spec.params_schema).map_err(|invalid| {
        CommandError::new(ErrorCode::ValidationError, invalid.message)
            .with_hint(invalid.hint)
            .with_details(invalid.details)
    })
}
