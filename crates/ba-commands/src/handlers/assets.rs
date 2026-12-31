//! The asset, library, image and texture commands of `native_assets_ops`, run with the
//! session's files: a path a command reads or writes is confined to the running program's
//! roots when a program with roots made the call, and every file a command replaces is kept
//! in the session's journal first, so a snapshot restore or a failed atomic run puts it back.

use crate::native_assets_ops::files::{DirectFiles, FileHost, Input, Output};
use crate::native_assets_ops::{self, NativeContext};
use crate::native_script_ops::fs::Jail;
use crate::{CommandContext, HandlerFn, HandlerRegistry, SessionState};
use ba_protocol::{CommandError, ErrorCode};
use serde_json::Value;
use std::path::{Path, PathBuf};

const ROOT_HINT: &str =
    "In a script, pass root and keep outputs inside it. Module paths are read-only.";

fn refused(message: impl ToString) -> CommandError {
    CommandError::new(ErrorCode::ValidationError, message.to_string()).with_hint(ROOT_HINT)
}

/// Whether a program has file roots: without a root or a module path it has the session's
/// own reach.
fn has_roots(jail: &Jail) -> bool {
    jail.root.is_some() || !jail.modules.is_empty()
}

/// The roots of the program running on this thread, when it has any.
pub(super) fn program_roots() -> Option<std::sync::Arc<Jail>> {
    #[cfg(feature = "script")]
    return crate::native_script_ops::active_jail().filter(|jail| has_roots(jail));
    #[cfg(not(feature = "script"))]
    None
}

pub(super) fn source_in(jail: &Jail, path: &Path) -> Result<PathBuf, CommandError> {
    let raw = path.to_str().ok_or_else(|| refused("invalid path"))?;
    jail.resolve("command", raw, false).map_err(refused)
}

fn destination_in(jail: &Jail, path: &Path) -> Result<PathBuf, CommandError> {
    let raw = path.to_str().ok_or_else(|| refused("invalid path"))?;
    jail.destination("command", raw)
        .map_err(|error| CommandError {
            fix_hint: error.fix_hint.or_else(|| Some(ROOT_HINT.into())),
            ..error
        })
}

/// The file or directory a command may write under a program's roots.
pub(super) fn output_in(jail: &Jail, path: &Path) -> Result<PathBuf, CommandError> {
    let raw = path.to_str().ok_or_else(|| refused("invalid path"))?;
    jail.output("command", raw).map_err(|error| CommandError {
        fix_hint: error.fix_hint.or_else(|| Some(ROOT_HINT.into())),
        ..error
    })
}

/// The path a command may read under the running program's roots, or None outside one.
pub(super) fn confined_source(path: &Path) -> Option<Result<PathBuf, CommandError>> {
    program_roots().map(|jail| source_in(&jail, path))
}

/// Where the files a command replaces are kept for a rollback.
pub(crate) enum Journal<'a> {
    /// The session's journal, keeping at most this many bytes
    /// (config.file_rollback_max_bytes).
    Session(&'a mut SessionState, u64),
    /// The journal of the run a program's operator is part of.
    #[cfg(feature = "script")]
    Run(&'a mut dyn crate::native_script_ops::fs::FileTracking),
}

impl Journal<'_> {
    fn before_write(&mut self, path: &Path) -> Result<Option<PathBuf>, CommandError> {
        match self {
            Journal::Session(state, cap) => state.before_file_write(path, *cap),
            #[cfg(feature = "script")]
            Journal::Run(files) => files.before_write(path),
        }
    }

    fn after_write(&mut self, key: &Path) {
        match self {
            Journal::Session(state, _) => state.after_file_write(key),
            #[cfg(feature = "script")]
            Journal::Run(files) => files.after_write(key),
        }
    }

    fn position(&self) -> u64 {
        match self {
            Journal::Session(state, _) => state.files.next_seq(),
            #[cfg(feature = "script")]
            Journal::Run(files) => files.position(),
        }
    }

    fn abandon_since(&mut self, position: u64) {
        match self {
            Journal::Session(state, _) => {
                let store = state.file_store();
                state.files.abandon_since(&store, position);
            }
            #[cfg(feature = "script")]
            Journal::Run(files) => files.abandon_since(position),
        }
    }
}

/// The session as a native command's file authority.
pub(crate) struct SessionFiles<'a> {
    journal: Journal<'a>,
    /// The roots of the program that made the call, when it has any.
    roots: Option<&'a Jail>,
    direct: DirectFiles,
}

impl<'a> SessionFiles<'a> {
    pub(crate) fn new(journal: Journal<'a>, roots: Option<&'a Jail>) -> Self {
        Self {
            journal,
            roots: roots.filter(|jail| has_roots(jail)),
            direct: DirectFiles,
        }
    }
}

#[cfg(feature = "script")]
impl SessionFiles<'_> {
    /// Publish directory deletion as a set of sibling renames after keeping each entry.
    pub(crate) fn remove_trees(&mut self, roots: &[PathBuf]) -> Result<(), CommandError> {
        use std::fs;
        fn entries(files: &SessionFiles<'_>, path: &Path, paths: &mut Vec<PathBuf>) -> Result<bool,CommandError> {
            let metadata = match fs::symlink_metadata(path) {
                Ok(v) => v,
                Err(e) if e.kind()==std::io::ErrorKind::NotFound => return Ok(false),
                Err(e) => return Err(refused(e)),
            };
            if metadata.is_dir() {
                let p=files.locate(path)?;
                paths.push(p.clone());
                for item in fs::read_dir(&p).map_err(refused)? {
                    entries(files, &item.map_err(refused)?.path(), paths)?;
                }
            } else if metadata.is_file() {
                let p=files.destination(path)?;
                paths.push(p);
            } else {
                return Err(refused(format!("Cannot delete special entry '{}'",path.display())));
            }
            Ok(true)
        }
        let mut paths=Vec::new();
        let mut staged=Vec::new();
        for root in roots {
            let offset=paths.len();
            if entries(self,root,&mut paths)? {
                let path=paths[offset].clone();
                let parent=path.parent().ok_or_else(||refused("Cannot delete filesystem root"))?;
                let temporary=tempfile::Builder::new().prefix(".baku-remove-").tempdir_in(parent).map_err(refused)?;
                let dest=temporary.path().join("entry");
                staged.push((path,dest,temporary));
            }
        }
        let position=self.journal.position();
        let mut keys=Vec::new();
        for path in paths {
            match self.journal.before_write(&path) {
                Ok(key)=>keys.extend(key),
                Err(e)=>{
                    self.journal.abandon_since(position);
                    return Err(e);
                }
            }
        }
        for (i,(root, dest, _)) in staged.iter().enumerate() {
            if let Err(e)=fs::rename(root,dest) {
                let mut keep=Vec::new();
                for (source,destination,_) in staged[..i].iter().rev() {
                    if fs::symlink_metadata(source).is_ok() || fs::rename(destination,source).is_err() {
                        keep.push(destination.clone());
                    }
                }
                for (_,original,temporary) in staged {
                    if keep.contains(&original) {temporary.keep();}
                }
                self.journal.abandon_since(position);
                return Err(refused(format!("Cannot stage proxy deletion: {e}; retained copies: {keep:?}")));
            }
        }
        for k in keys {self.journal.after_write(&k);}
        Ok(())
    }

    pub(crate) fn remove_empty_dir(&mut self, path: &Path) {
        use std::fs;
        if !fs::symlink_metadata(path).is_ok_and(|v|v.is_dir()) {return;}
        let Ok(path)=self.locate(path) else{return;};
        let Ok(mut entries)=fs::read_dir(&path) else{return;};
        if entries.next().is_some(){return;}
        let point=self.journal.position();
        if let Ok(key)=self.journal.before_write(&path) {
            if fs::remove_dir(&path).is_ok() {
                if let Some(key)=key {self.journal.after_write(&key);}
            } else {self.journal.abandon_since(point);}
        }
    }

    pub(crate) fn remove_regular_file(&mut self, path: &Path) -> Result<(), CommandError> {
        let metadata = match std::fs::symlink_metadata(path) {
            Ok(metadata) => metadata,
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(error) => return Err(refused(error)),
        };
        if !metadata.is_file() { return Err(refused(format!("'{}' is not a regular file", path.display()))); }
        let path = self.destination(path)?;
        let key = self.journal.before_write(&path)?;
        std::fs::remove_file(&path).map_err(refused)?;
        if let Some(key) = key { self.journal.after_write(&key); }
        Ok(())
    }
}

impl FileHost for SessionFiles<'_> {
    fn locate(&self, path: &Path) -> Result<PathBuf, CommandError> {
        match self.roots {
            Some(jail) => {
                let raw = path.to_str().ok_or_else(|| refused("invalid path"))?;
                jail.resolve("command", raw, true).map_err(refused)
            }
            None => self.direct.locate(path),
        }
    }

    fn source(&self, path: &Path) -> Result<PathBuf, CommandError> {
        match self.roots {
            Some(jail) => source_in(jail, path),
            None => self.direct.source(path),
        }
    }

    fn read(&self, path: &Path) -> Result<Vec<u8>, CommandError> {
        match self.roots {
            Some(jail) => self.direct.read(&source_in(jail, path)?),
            None => self.direct.read(path),
        }
    }

    fn read_input(&self, path: &Path) -> Result<Input, CommandError> {
        match self.roots {
            Some(jail) => self.direct.read_input(&source_in(jail, path)?),
            None => self.direct.read_input(path),
        }
    }

    fn destination(&self, path: &Path) -> Result<PathBuf, CommandError> {
        let destination = match self.roots {
            Some(jail) => self.direct.destination(&destination_in(jail, path)?)?,
            None => self.direct.destination(path)?,
        };
        // Under a confined script root, a second hard-link name could lie outside the root.
        if self.roots.is_some()
            && crate::file_rollback::file_identity(&destination)
                .is_some_and(|(_, _, names)| names > 1)
        {
            return Err(refused(format!(
                "'{}' has more than one name (a hard link)",
                destination.display()
            )));
        }
        Ok(destination)
    }

    fn publish(&mut self, outputs: Vec<Output>) -> Result<(), CommandError> {
        let position = self.journal.position();
        let temp_batch = if outputs.len() > 1
            && let Journal::Session(state, _) = &mut self.journal
            && state.file_run.is_none()
        {
            state.file_run = Some(position);
            true
        } else {
            false
        };
        let mut tracked = Vec::new();
        let mut kept = Ok(());
        for output in &outputs {
            match self.journal.before_write(&output.path) {
                Ok(key) => tracked.extend(key),
                Err(error) => {
                    kept = Err(error);
                    break;
                }
            }
        }
        let result = kept.and_then(|()| {
            self.direct.publish_tracked(outputs, self.roots.is_none(), || {
                // An in-place attempt can partially write even when it returns an error.
                // Stamp it for the journal even if an earlier write kept the preimage.
                for key in &tracked {
                    self.journal.after_write(key);
                }
            })
        });
        // Only a publication that committed makes what the files hold the session's.
        match &result {
            Ok(()) => {
                for key in &tracked {
                    self.journal.after_write(key);
                }
            }
            Err(_) => self.journal.abandon_since(position),
        }
        if temp_batch
            && let Journal::Session(state, _) = &mut self.journal
        {
            state.file_run = None;
            if result.is_ok() && state.latest_file_point().is_none() {
                let store = state.file_store();
                state.files.abandon_since(&store, position);
            }
        }
        result
    }
}

/// Run one of `native_assets_ops`'s commands with the session's files. The registry already
/// expanded the paths.
fn run(ctx: &mut CommandContext<'_>, name: &str, params: &Value) -> Result<Value, CommandError> {
    let handler = native_assets_ops::handler(name).ok_or_else(|| {
        CommandError::new(
            ErrorCode::UnknownCommand,
            format!("Handler not registered for '{name}'"),
        )
    })?;
    let roots = program_roots();
    let mut files = SessionFiles::new(
        Journal::Session(&mut *ctx.state, ctx.config.file_rollback_max_bytes),
        roots.as_deref(),
    );
    let mut native = NativeContext {
        engine: &mut *ctx.engine,
        files: &mut files,
    };
    handler(&mut native, params)
}

macro_rules! command {
    ($name:literal) => {{
        fn handle(ctx: &mut CommandContext<'_>, params: &Value) -> Result<Value, CommandError> {
            run(ctx, $name, params)
        }
        ($name, handle as HandlerFn)
    }};
}

/// One handler per command of [`native_assets_ops::HANDLERS`].
const COMMANDS: &[(&str, HandlerFn)] = &[
    command!("asset.catalog"),
    command!("asset.export"),
    command!("asset.import"),
    command!("asset.library"),
    command!("asset.load"),
    command!("export.glb"),
    command!("image.diff"),
    command!("image.resize"),
    command!("image.save"),
    command!("image.stats"),
    command!("texture.delight"),
    command!("texture.extract"),
    command!("texture.project"),
];

pub fn register(reg: &mut HandlerRegistry) {
    for (name, handler) in COMMANDS {
        reg.register(name, *handler);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn every_native_asset_command_is_registered() {
        let mut served: Vec<&str> = COMMANDS.iter().map(|(name, _)| *name).collect();
        let mut native: Vec<&str> = native_assets_ops::HANDLERS
            .iter()
            .map(|(name, _)| *name)
            .collect();
        served.sort_unstable();
        native.sort_unstable();
        assert_eq!(served, native);
    }
    #[test]
    fn a_failed_publication_leaves_the_users_edit_the_users() {
        let dir = tempfile::tempdir().unwrap();
        let root = dir.path().canonicalize().unwrap();
        let mut state = SessionState::new(format!("assets-test-{}", std::process::id()));
        // A restore point: what the session writes from here on is put back by a restore.
        let point = state.files.next_seq();
        state.file_run = Some(point);
        let file = root.join("out.bin");
        let blocker = root.join("blocker");
        std::fs::write(&blocker, "a file, not a folder").unwrap();
        {
            let mut files = SessionFiles::new(Journal::Session(&mut state, u64::MAX), None);
            files
                .publish(vec![Output::bytes(&file, b"the session's".to_vec())])
                .unwrap();
            // The user replaces what the session wrote; then a publication to the same file
            // fails before it writes anything.
            std::fs::write(&file, "the user's").unwrap();
            files
                .publish(vec![
                    Output::bytes(&file, b"never written".to_vec()),
                    Output::bytes(blocker.join("inside.bin"), b"x".to_vec()),
                ])
                .unwrap_err();
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "the user's");
        // A restore reports the user's edit and leaves it: the failed publication did not
        // make it the session's own write.
        let plan = state.plan_files(point, u64::MAX, true, false).unwrap();
        let restored = state.apply_files(plan);
        assert_eq!(restored.changed_outside, std::slice::from_ref(&file));
        assert!(restored.removed.is_empty() && restored.restored.is_empty());
        assert_eq!(std::fs::read_to_string(&file).unwrap(), "the user's");
    }
}
