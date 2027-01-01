//! A .blend stores paths, not the loaded contents of external files.
//! A render runs in another process and reads those files itself, so a file
//! that changed after the session read it would render bytes the author never
//! saw. Stamp every external input when the session loads it: [`Inputs::loaded`]
//! for a file a program read; the walk that stamps the files of a scene that was
//! just opened is `render_inputs/scan.rs`. A refresh never blesses a path it has
//! not seen; an input without a load-time stamp fails closed.
mod scan;

#[cfg(feature = "farm")]
pub(crate) use scan::{library_chain, record_path, resolve_export_path};
pub use scan::library_owners;

use crate::file_rollback;
use ba_protocol::{CommandError, ErrorCode};
use serde_json::json;
use std::{
    cell::RefCell,
    collections::{BTreeMap, BTreeSet},
    ffi::OsString,
    path::{Path, PathBuf},
};

#[derive(Debug, Default, Clone)]
pub struct Inputs {
    libraries: BTreeMap<PathBuf, Option<ba_core::dom::LibraryRead>>,
    /// Ordinary inputs by path: images sharing one file cost one stamp.
    /// A path without a load-time stamp is unverified.
    files: BTreeMap<PathBuf, State>,
    /// A numbered image or volume can become a sequence on the next script line.
    /// Its sibling receipts belong to that Image or Volume session_uid, not to the
    /// global file table: they never authorize another ID or filepath.
    sequences: BTreeMap<MediaId, Sequence>,
    numbered_seen: BTreeSet<MediaId>,
    scanned_generation: Option<u64>,
    /// The id that names each path, so an error points at the scene.
    labels: BTreeMap<PathBuf, String>,
    /// External kinds that exist but name no file we can check (fail closed).
    unverified: BTreeSet<String>,
    has_cache: bool,
    live_cache: Option<String>,
    /// Document generation and count of objects with simulation modifiers.
    /// Absent if any modifier list could not be resolved within its owner.
    simulation_objects: Option<(u64, usize)>,
    /// The .blend relative paths resolve against, when the session has one.
    blend: Option<PathBuf>,
    inspection_error: Option<String>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct MediaId(i64, u64);

impl MediaId {
    fn of(record: ba_blend::Value<'_>) -> Self {
        let uid = record.int("id.session_uid");
        Self(uid, if uid == 0 { record.old() } else { 0 })
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
enum State {
    /// The content and identity observed when the session loaded the file.
    Loaded(Frame),
    /// The file did not exist at load; a render reads the same nothing.
    Absent,
    /// First seen by a refresh: no way to know what the session read.
    Unverified,
    /// A cache or bake directory, by the files it held at load.
    Dir(Vec<(OsString, Option<Frame>)>),
}

#[derive(Debug, PartialEq, Eq, Clone)]
struct Frame {
    target: Option<PathBuf>,
    identity: (u64, u64, u64),
    stamp: file_rollback::Stamp,
}

impl Frame {
    fn read(path: &Path) -> Option<Self> {
        if let Some(identity) = file_rollback::file_identity(path) {
            return Self::stamp(path, identity);
        }
        // Explicitly named assets can be symlinks. Retain the canonical target
        // with its identity and content, but keep the authored path as the key.
        if !std::fs::symlink_metadata(path).ok()?.is_symlink() {
            return None;
        }
        let target = path.canonicalize().ok()?;
        let mut frame = Self::read_regular(&target)?;
        if path.canonicalize().ok()? != target {
            return None;
        }
        frame.target = Some(target);
        Some(frame)
    }

    // Discovering a sequence or cache member is not an explicit asset load.
    fn read_regular(path: &Path) -> Option<Self> {
        Self::stamp(path, file_rollback::file_identity(path)?)
    }

    fn stamp(path: &Path, identity: (u64, u64, u64)) -> Option<Self> {
        let stamp = file_rollback::stamp(path).ok()?;
        (matches!(stamp, file_rollback::Stamp::File { .. })
            && file_rollback::file_identity(path)? == identity)
            .then_some(Self { target: None, identity, stamp })
    }
}

#[derive(Debug, Clone)]
struct Sequence {
    anchor: PathBuf,
    directory: PathBuf,
    frames: std::sync::Arc<BTreeMap<PathBuf, Option<Frame>>>,
    /// Only set during sequence playback. A still reads just its anchor.
    active: Option<(String, i64)>,
}

impl Sequence {
    fn capture(anchor: PathBuf, duration: i64) -> Option<Self> {
        let directory = sequence_directory(&anchor).canonicalize().ok()?;
        let frames = expand_path(&anchor, duration.max(1))?
            .into_iter()
            .map(|path| {
                let receipt = (!script_wrote(&path)).then(|| Frame::read_regular(&path)).flatten();
                (path, receipt)
            })
            .collect();
        Some(Self {
            anchor,
            directory,
            frames: std::sync::Arc::new(frames),
            active: None,
        })
    }

    fn verify(&self) -> Result<(), CommandError> {
        let Some((label, duration)) = &self.active else {
            return Ok(());
        };
        if sequence_directory(&self.anchor).canonicalize().ok().as_ref() != Some(&self.directory) {
            return Err(input_error(
                label,
                &self.anchor,
                "sequence directory changed",
            ));
        }
        // A warm worker can skip the RNA scan. Check membership here too;
        // Blender often reports duration 1 even for a longer sequence.
        let paths = expand_path(&self.anchor, *duration)
            .ok_or_else(|| invalid(format!("{label}: cannot verify an external input")))?;
        for path in paths {
            if !self.frames.contains_key(&path) {
                return Err(input_error(label, &path, "unverified file or path change"));
            }
        }
        // Walk the original list, not only today's directory entries: a
        // deleted or renamed sibling must not disappear from verification.
        for (path, before) in self.frames.iter() {
            if before.is_none() || Frame::read_regular(path) != *before {
                return Err(input_error(
                    label,
                    path,
                    "sequence frame changed, missing or unreadable",
                ));
            }
        }
        Ok(())
    }
}

fn input_error(label: &str, path: &Path, reason: &str) -> CommandError {
    let name = if label.is_empty() {
        path.display().to_string()
    } else {
        format!("{label}: {}", path.display())
    };
    invalid(format!("{name}: {reason}"))
        .with_details(json!({"inputs":[{"path":path,"reason":reason,"id":label}]}))
}

fn invalid(reason: impl Into<String>) -> CommandError {
    CommandError::new(ErrorCode::InvalidState, reason)
        .with_hint("Reload the changed input or reopen the scene before rendering.")
}

// Script writes are scoped to the synchronous host call, not a document checkpoint.
// Opening or rolling back a document must not lose the enclosing script's write history.
thread_local! {
    // The boolean records whether this exact path was absent before the first write.
    static SCRIPT_WRITES: RefCell<Option<BTreeMap<PathBuf, bool>>> = const { RefCell::new(None) };
}

pub(crate) struct ScriptWrites(bool);

impl ScriptWrites {
    pub(crate) fn track() -> Self {
        Self(SCRIPT_WRITES.with_borrow_mut(|writes| {
            if writes.is_some() {
                false
            } else {
                *writes = Some(BTreeMap::new());
                true
            }
        }))
    }

    pub(crate) fn note(path: &Path) {
        SCRIPT_WRITES.with_borrow_mut(|writes| {
            if let Some(writes) = writes
                && let Ok(path) = file_rollback::file_key(path)
            {
                writes.entry(path).or_insert_with_key(|path| {
                    std::fs::symlink_metadata(path).is_err_and(|error| {
                        error.kind() == std::io::ErrorKind::NotFound
                    })
                });
            }
        });
    }
}

impl Drop for ScriptWrites {
    fn drop(&mut self) {
        if self.0 {
            SCRIPT_WRITES.with_borrow_mut(|writes| *writes = None);
        }
    }
}

fn script_wrote(path: &Path) -> bool {
    script_write_affects(path, false)
}

fn script_write_affects(path: &Path, allow_created: bool) -> bool {
    SCRIPT_WRITES.with_borrow(|writes| {
        writes.as_ref().is_some_and(|writes| {
            !writes.is_empty()
                && file_rollback::file_key(path).is_ok_and(|key| {
                    writes.iter().any(|(written, created)| {
                        (written.starts_with(&key) || key.starts_with(written))
                            && !(allow_created && *created && key == *written)
                    })
                })
        })
    })
}

/// What the path holds now. Only a regular file (or a directory for a cache)
/// is a stamp; anything unreadable is never blessed.
fn load(path: &Path) -> State {
    match std::fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => dir_stamp(path),
        Ok(meta) if meta.is_file() || meta.is_symlink() => {
            Frame::read(path).map_or(State::Unverified, State::Loaded)
        }
        Ok(_) => State::Unverified,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => State::Absent,
        Err(_) => State::Unverified,
    }
}

/// A geometry-nodes bake may split metadata and blobs into subfolders.
/// Fail closed on links, unreadable entries, or a deeply nested walk.
fn dir_stamp(path: &Path) -> State {
    fn walk(
        base: &Path,
        path: &Path,
        out: &mut Vec<(OsString, Option<Frame>)>,
        depth: usize,
    ) -> Option<()> {
        if depth > 16 {
            return None;
        }
        for entry in std::fs::read_dir(path).ok()? {
            let entry = entry.ok()?;
            if entry.file_type().ok()?.is_symlink() {
                return None;
            }
            let meta = entry.metadata().ok()?;
            let file = entry.path();
            let name = file.strip_prefix(base).ok()?.as_os_str().to_owned();
            if meta.is_dir() {
                out.push((name, None));
                walk(base, &file, out, depth + 1)?;
            } else {
                out.push((name, Some(Frame::read_regular(&file)?)));
            }
        }
        Some(())
    }
    let mut stamps = Vec::new();
    if !std::fs::symlink_metadata(path).is_ok_and(|meta| meta.is_dir())
        || walk(path, path, &mut stamps, 0).is_none()
    {
        return State::Unverified;
    }
    stamps.sort_by(|a, b| a.0.cmp(&b.0));
    State::Dir(stamps)
}

impl Inputs {
    pub fn inspection_error(&self) -> Option<&str> {
        self.inspection_error
            .as_deref()
            .or(self.live_cache.as_deref())
    }
    /// Stamp the exact input just loaded, not newly discovered siblings.
    pub fn loaded(&mut self, path: &Path) {
        let path = self.resolve_loaded(path);
        let mut member = false;
        for sequence in self.sequences.values_mut() {
            if sequence.frames.contains_key(&path)
                && let Some(frame) = std::sync::Arc::make_mut(&mut sequence.frames).get_mut(&path)
            {
                *frame = Frame::read_regular(&path);
                member = true;
            }
        }
        if !member || self.files.contains_key(&path) {
            self.files.insert(path.clone(), load(&path));
        }
    }

    /// A journal restore can change the inode or timestamp, but does not authorize
    /// bytes the session never observed at a load boundary.
    pub(crate) fn restamp_restored(&mut self, path: &Path) {
        let path = self.resolve_loaded(path);
        let Some(now) = Frame::read(&path) else { return };
        let same = |before: &Frame| before.target == now.target && before.stamp.same(&now.stamp);
        for sequence in self.sequences.values_mut() {
            if sequence.frames.get(&path).and_then(Option::as_ref).is_some_and(same) {
                std::sync::Arc::make_mut(&mut sequence.frames).insert(path.clone(), Some(now.clone()));
            }
        }
        if let Some(State::Loaded(before)) = self.files.get_mut(&path) && same(before) {
            *before = now;
        }
    }

    pub(crate) fn file_loaded(&mut self, path: &Path) {
        let path = self.resolve_loaded(path);
        if !script_wrote(&path) {
            self.files.insert(path.clone(), load(&path));
        }
    }

    fn resolve_loaded(&self, path: &Path) -> PathBuf {
        let text = path.to_string_lossy();
        let Some(rest) = text.strip_prefix("//") else {
            return normalize(path.to_owned());
        };
        normalize(
            self.blend
                .as_ref()
                .and_then(|blend| blend.parent())
                .unwrap_or(Path::new(""))
                .join(rest),
        )
    }
    pub fn verify(&self) -> Result<(), CommandError> {
        if let Some(e) = &self.inspection_error {
            return Err(invalid(e));
        }
        if let Some(label) = self.unverified.first() {
            return Err(invalid(format!("{label}: cannot verify an external input")));
        }
        for (path, state) in &self.files {
            let reason = match state {
                State::Loaded(before) => match std::fs::metadata(path) {
                    Ok(meta) if meta.is_file() => {
                        if let file_rollback::Stamp::File { size, .. } = before.stamp
                            && meta.len() != size
                        {
                            "changed size"
                        } else if Frame::read(path).as_ref() == Some(before) {
                            continue;
                        } else {
                            "changed content, identity or modification time"
                        }
                    }
                    _ => "missing or unreadable",
                },
                State::Absent => match std::fs::symlink_metadata(path) {
                    Err(e) if e.kind() == std::io::ErrorKind::NotFound => continue,
                    _ => "appeared after the session read its inputs",
                },
                State::Unverified => "unverified file or path change",
                State::Dir(before) => match dir_stamp(path) {
                    State::Dir(now) if now == *before => continue,
                    State::Absent => "cache was removed",
                    State::Dir(_) => "cache changed",
                    _ => "cache is unreadable",
                },
            };
            let label = self
                .labels
                .get(path)
                .map(String::as_str)
                .unwrap_or_default();
            return Err(input_error(label, path, reason));
        }
        for sequence in self.sequences.values() {
            sequence.verify()?;
        }
        self.verify_libraries()
    }

    pub fn paths(&self) -> impl Iterator<Item = &Path> {
        self.files
            .keys()
            .chain(self.libraries.keys())
            .chain(
                self.sequences
                    .values()
                    .filter(|sequence| sequence.active.is_some())
                    .flat_map(|sequence| sequence.frames.keys()),
            )
            .map(PathBuf::as_path)
            .collect::<BTreeSet<_>>()
            .into_iter()
    }

    pub fn is_empty(&self) -> bool {
        self.files.is_empty()
            && self.unverified.is_empty()
            && self.libraries.is_empty()
            && !self.sequences.values().any(|sequence| sequence.active.is_some())
    }
}

fn sequence_directory(path: &Path) -> &Path {
    path.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."))
}

fn expand_path(path: &Path, frames: i64) -> Option<Vec<PathBuf>> {
    let text = path.to_string_lossy();
    let filename = path.file_name()?.to_str()?;
    let offset = text.len() - filename.len();
    let (hash, digits, first) = if let Some(hash) = filename.find('#').map(|n| offset + n) {
        (
            hash,
            text[hash..].chars().take_while(|c| *c == '#').count(),
            1,
        )
    } else if frames > 0 {
        // Most Blender sequences name an actual numbered frame, not a
        // template (smoke.0100.vdb or diffuse_0001.png).
        let stem = path.file_stem()?.to_str()?;
        let digits = stem.bytes().rev().take_while(u8::is_ascii_digit).count();
        if digits == 0 {
            return None;
        }
        let offset = stem.len() - digits;
        (
            text.len() - filename.len() + offset,
            digits,
            stem[offset..].parse::<i64>().ok()?,
        )
    } else {
        return Some(vec![path.to_owned()]);
    };
    if digits > 18 {
        return None;
    }
    let prefix = &text[..hash];
    let suffix = &text[hash + digits..];
    let directory = sequence_directory(path);
    let stem = prefix.rsplit(std::path::is_separator).next()?;
    let mut paths = BTreeSet::new();
    for entry in std::fs::read_dir(directory).ok()? {
        let entry = entry.ok()?;
        let name = entry.file_name();
        let Some(middle) = name.to_str().and_then(|name| name.strip_prefix(stem)?.strip_suffix(suffix)) else {
            continue;
        };
        // f_0001.png can reach f_10000.png but never f_2.png or f_00002.png.
        if middle.len() >= digits && (middle.len() == digits || !middle.starts_with('0'))
            && middle.bytes().all(|b| b.is_ascii_digit())
        {
            paths.insert(normalize(directory.join(&name)));
        }
    }
    for frame in first..first.checked_add(frames.max(0))? {
        paths.insert(PathBuf::from(format!(
            "{prefix}{frame:0width$}{suffix}",
            width = digits
        )));
    }
    Some(paths.into_iter().collect())
}

/// Lexically remove `.` and `..` so one file has one path across scans (a save
/// may rewrite a path as relative through its parent).
fn normalize(path: PathBuf) -> PathBuf {
    use std::path::Component;
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => match out.components().next_back() {
                Some(Component::Normal(name)) if name != ".." => {
                    out.pop();
                }
                _ => {
                    if !out.has_root() {
                        out.push("..");
                    }
                }
            },
            other => out.push(other.as_os_str()),
        }
    }
    out
}
