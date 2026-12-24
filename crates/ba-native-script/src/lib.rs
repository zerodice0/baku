//! Native authoring transactions. A script owns a private draft, never a live
//! SceneStore. Only a successful run may publish its validated BSG1 head and
//! release its file writes. A caught JS exception cannot clear a fallback.
#![forbid(unsafe_code)]
mod action_blocks;
mod boolean;
mod bulk_api;
mod commands;
mod edit;
mod export;
mod extra;
mod fixed;
mod fs_api;
mod graph;
mod images;
mod imports;
mod mesh;
mod modifiers;
mod polygons;
mod prelude;
mod primitives;
mod ramp;
mod settings;
mod shader;
mod shape;
pub use shape::model;
mod shape_blend;
mod snapshot;
mod storage;
mod studio;
mod text;
mod topology;
mod vm;

use anyhow::{Context, Result, ensure};
use glam::{EulerRot, Mat4, Quat};
use serde::{Deserialize, Serialize};
use serde_json::{Value, json};
use std::{
    fs::{self, File},
    io::Write,
    path::{Path, PathBuf},
    sync::Arc,
};
use tempfile::NamedTempFile;

#[derive(Debug, thiserror::Error)]
#[error("FallbackRequired: {reason}")]
pub struct FallbackRequired {
    pub reason: String,
}

impl FallbackRequired {
    /// Preserve source compatibility with CLI callers that construct this
    /// error with a single reason field.
    pub fn api(&self) -> &str {
        self.reason
            .split_once(": ")
            .map_or(&self.reason, |(api, _)| api)
    }
}

fn fallback(reason: impl Into<String>) -> anyhow::Error {
    FallbackRequired {
        reason: reason.into(),
    }
    .into()
}

/// An owned, indexed Blender checkpoint before compression.
pub type RawBlendDocument = ba_blend::Blend<'static>;

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Document {
    active: Option<String>,
    revision: u64,
    meshes: Vec<Object>,
    materials: Vec<Material>,
    camera: Option<Camera>,
    light: Option<Light>,
    // JSON-valued RNA metadata is encoded separately: postcard cannot
    // deserialize self-describing Values. Geometry stays in compact binary.
    #[serde(skip)]
    studio: Arc<Value>,
    #[serde(skip)]
    bulk: Arc<storage::Bulk>,
    #[serde(skip)]
    warnings: Vec<String>,
}

impl Document {
    pub(crate) fn warn(&mut self, text: String) {
        if self.warnings.len() < 20 && !self.warnings.contains(&text) {
            self.warnings.push(text);
        }
    }
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct Object {
    name: String,
    transform: Transform,
    geometry: mesh::Mesh,
    material: Option<String>,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct Geometry {
    pub positions: Vec<[f32; 3]>,
    pub indices: Vec<[u32; 3]>,
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default)]
struct Transform {
    location: [f32; 3],
    #[serde(alias = "rotation_euler")]
    rotation: [f32; 3],
    scale: [f32; 3],
}

impl Default for Transform {
    fn default() -> Self {
        Self {
            location: [0.; 3],
            rotation: [0.; 3],
            scale: [1.; 3],
        }
    }
}

impl Transform {
    fn matrix(&self) -> Mat4 {
        let [x, y, z] = self.rotation;
        Mat4::from_scale_rotation_translation(
            self.scale.into(),
            Quat::from_euler(EulerRot::ZYX, z, y, x),
            self.location.into(),
        )
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct Material {
    name: String,
    base_color: [f32; 4],
    roughness: f32,
    metallic: f32,
    noise_scale: f32,
    bump_strength: f32,
}

impl Default for Material {
    fn default() -> Self {
        Self {
            name: "Material".into(),
            base_color: [0.8, 0.8, 0.8, 1.],
            roughness: 0.5,
            metallic: 0.,
            noise_scale: 5.,
            bump_strength: 0.,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Camera {
    transform: Transform,
    lens: f32,
}

impl Default for Camera {
    fn default() -> Self {
        Self {
            transform: Transform::default(),
            lens: 50.,
        }
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
struct Light {
    transform: Transform,
    kind: String,
    color: [f32; 3],
    energy: f32,
    size: f32,
}

impl Default for Light {
    fn default() -> Self {
        Self {
            transform: Transform::default(),
            kind: "POINT".into(),
            color: [1.; 3],
            energy: 1000.,
            size: 1.,
        }
    }
}

#[derive(Default)]
struct Draft {
    root: Option<PathBuf>,
    output_root: Option<PathBuf>,
    doc: Document,
    dirty: bool,
    writes: Vec<(PathBuf, Vec<u8>, bool)>,
}

pub fn lower_imports(source: &str) -> Result<String> {
    imports::lower_checked(source)
}

fn stage_file(path: &Path, bytes: &[u8]) -> Result<NamedTempFile> {
    let mut file = NamedTempFile::new_in(path.parent().context("missing output directory")?)?;
    file.write_all(bytes)?;
    file.as_file().sync_all()?;
    Ok(file)
}

/// Serialize opaque saved-head copies with document writers and pack GC.
pub fn writer_lock(directory: &Path) -> Result<File> {
    fs::create_dir_all(directory)?;
    lock_directory(directory)
}

fn lock_directory(directory: &Path) -> Result<File> {
    let lock = File::options()
        .read(true)
        .write(true)
        .create(true)
        .truncate(false)
        .open(directory.join("writer.lock"))?;
    lock.lock()?;
    Ok(lock)
}

/// Load a saved session and derive what its next command needs. Returns false
/// when there is no document yet or a command is using it.
pub fn preload(directory: &Path) -> Result<bool> {
    if !directory.join("scene.bin").try_exists()? {
        return Ok(false);
    }
    let lock = File::options().read(true).write(true).create(true).truncate(false)
        .open(directory.join("writer.lock"))?;
    match lock.try_lock() {
        Ok(()) => {}
        Err(fs::TryLockError::WouldBlock) => return Ok(false),
        Err(fs::TryLockError::Error(e)) => return Err(e.into()),
    }
    if let storage::Head::Editable(editable) = storage::load(&directory.canonicalize()?)? {
        graph::session(&*studio::evaluated(&editable.doc)?)?;
    }
    Ok(true)
}

/// Execute and publish one command under the exclusive writer lock.
pub fn execute(directory: &Path, command: &str, params: &Value) -> Result<Value> {
    let mut staged = stage(directory, None, command, params)?;
    let reply = staged.take_reply();
    staged.commit()?;
    Ok(reply)
}

/// Run a command on a private draft; dropping it leaves the session unchanged.
pub fn stage(
    directory: &Path,
    output_root: Option<&Path>,
    command: &str,
    params: &Value,
) -> Result<Staged> {
    let output_root = output_root.map(fs::canonicalize).transpose()?;
    let mut staged = Staged::load(directory, output_root, matches!(command, "session.info" | "session.ping"))?;
    staged.reply = staged.run(command, params)?;
    Ok(staged)
}

/// Open the current editable draft without executing a command.
pub fn open(directory: &Path) -> Result<Staged> {
    let staged = Staged::load(directory, None, false)?;
    if matches!(staged.head, storage::Head::Pinned(_)) {
        return Err(snapshot::read_only("session.save"));
    }
    Ok(staged)
}

/// [`open`] when GLB needs the full `.blend` form for armatures or imported data.
/// A read-only snapshot holds only one evaluated frame.
pub fn open_rigged(directory: &Path) -> Result<Option<Staged>> {
    let staged = Staged::load(directory, None, false)?;
    let rigged = match &staged.head {
        storage::Head::Editable(editable) => {
            editable.doc.studio["armatures"].as_array().is_some_and(|list| !list.is_empty())
                || crate::shape::blend_import::is_rich(&editable.doc)
        }
        storage::Head::Header(..) | storage::Head::Pinned(_) => false,
    };
    Ok(rigged.then_some(staged))
}

/// A private session draft that owns the writer lock.
pub struct Staged {
    directory: PathBuf,
    output_root: Option<PathBuf>,
    head: storage::Head,
    pending_pin: Option<NamedTempFile>,
    outputs: Vec<storage::Output>,
    dirty: bool,
    reply: Value,
    _lock: File,
}

impl Staged {
    fn load(directory: &Path, output_root: Option<PathBuf>, header_only: bool) -> Result<Self> {
        fs::create_dir_all(directory)?;
        let directory = directory.canonicalize()?;
        let lock = lock_directory(&directory)?;
        let header = if header_only { storage::peek(&directory)? } else { None };
        let head = match header {
            Some(head) => head,
            None => storage::load(&directory)?,
        };
        Ok(Self {
            directory,
            output_root,
            head,
            pending_pin: None,
            outputs: Vec::new(),
            dirty: false,
            reply: Value::Null,
            _lock: lock,
        })
    }

    pub fn reply(&self) -> &Value {
        &self.reply
    }

    pub fn take_reply(&mut self) -> Value {
        std::mem::take(&mut self.reply)
    }

    fn hydrate(&mut self) -> Result<()> {
        if matches!(self.head, storage::Head::Header(..)) {
            self.head = storage::load(&self.directory)?;
        }
        Ok(())
    }

    pub fn run(&mut self, command: &str, params: &Value) -> Result<Value> {
        let status = matches!(command, "session.info" | "session.ping");
        if status {
            let known = match &self.head {
                storage::Head::Header(revision, info) => Some((*revision, *info)),
                storage::Head::Editable(editable) => editable.info.map(|info| (editable.doc.revision, info)),
                storage::Head::Pinned(_) => None,
            };
            if let Some((revision, info)) = known {
                let mut result = json!({ "revision": revision });
                add_head_info(&mut result, info);
                return Ok(result);
            }
        }
        self.hydrate()?;
        if command == "session.open" {
            let revision = match &self.head {
                storage::Head::Editable(editable) => editable.doc.revision,
                storage::Head::Pinned(revision) => *revision,
                storage::Head::Header(..) => unreachable!(),
            };
            let (file, reply) = snapshot::open(&self.directory.join("scene.bin"), revision, params)?;
            self.pending_pin = Some(file);
            self.head = storage::Head::Pinned(revision + 1);
            self.dirty = true;
            return Ok(reply);
        }
        let reset;
        let base = match &self.head {
            storage::Head::Editable(editable) => editable,
            storage::Head::Pinned(revision) if command == "session.reset" => {
                reset = storage::Editable {
                    doc: Arc::new(Document { revision: *revision, ..Default::default() }),
                    ..Default::default()
                };
                &reset
            }
            storage::Head::Pinned(revision) => {
                let path;
                let head = if let Some(file) = &self.pending_pin {
                    file.path()
                } else {
                    path = self.directory.join("scene.bin");
                    &path
                };
                let (reply, output) = snapshot::execute(
                    head, *revision, self.output_root.as_deref(), command, params,
                )?;
                self.outputs(output.into_iter().collect())?;
                return Ok(reply);
            }
            storage::Head::Header(..) => unreachable!(),
        };
        let mut draft = Draft {
            output_root: self.output_root.clone(),
            ..Default::default()
        };
        let (mut result, materialized) = match command {
            "script.run" => vm::run_on(&mut draft, &base.doc, params)?,
            "session.info" | "session.ping" => (json!({}), false),
            _ => {
                draft.doc = base.doc.as_ref().clone();
                (draft.call(command, params)?, true)
            }
        };
        let reports_head = status || command == "script.run";
        let mut info = base.info;
        if draft.dirty {
            draft.doc.revision = draft.doc.revision.checked_add(1).context("revision exhausted")?;
        }
        let projected = if materialized { &draft.doc } else { base.doc.as_ref() };
        if draft.dirty || reports_head && info.is_none() {
            let evaluated = studio::evaluated(projected)?;
            info = Some(storage::Info {
                root: graph::session(&evaluated)?.root(),
                entities: evaluated.meshes.len() + studio::device_count(&evaluated),
            });
        }
        result["revision"] = json!(projected.revision);
        if reports_head {
            add_head_info(&mut result, info.context("missing projected scene")?);
        }
        let next = storage::Editable {
            doc: if draft.dirty { Arc::new(draft.doc) } else { Arc::clone(&base.doc) },
            info,
            locations: base.locations.clone(),
        };
        let files = draft.writes.into_iter().map(|(path, bytes, overwrite)| {
            ensure!(!path.is_dir(), "output is a directory");
            ensure!(
                overwrite || !path.try_exists()? && !self.outputs.iter().any(|o| o.path == path),
                "output exists: {}",
                path.display()
            );
            let file = stage_file(&path, &bytes)?.into_temp_path();
            Ok(storage::Output { file, path, overwrite })
        }).collect::<Result<Vec<_>>>()?;
        self.outputs(files)?;
        self.pending_pin = None;
        self.head = storage::Head::Editable(next);
        self.dirty |= draft.dirty;
        Ok(result)
    }

    fn outputs(&mut self, files: Vec<storage::Output>) -> Result<()> {
        if self.output_root.is_some() {
            for file in files {
                file.publish()?;
            }
        } else {
            self.outputs.extend(files);
        }
        Ok(())
    }

    /// Name, vertex count and triangle count of each mesh, before modifiers.
    pub fn mesh_counts(&self) -> impl Iterator<Item = (&str, usize, usize)> {
        let meshes = match &self.head {
            storage::Head::Editable(editable) => editable.doc.meshes.as_slice(),
            storage::Head::Header(..) | storage::Head::Pinned(_) => &[],
        };
        meshes.iter().map(|o| (o.name.as_str(), o.geometry.positions.len(), o.geometry.indices.len()))
    }

    /// Export an indexed, uncompressed document for the caller's checkpoint.
    pub fn blend_document_raw(&mut self) -> Result<(RawBlendDocument, Value)> {
        self.hydrate()?;
        let storage::Head::Editable(editable) = &self.head else {
            return Err(snapshot::read_only("session.save"));
        };
        let evaluated = studio::evaluated(&editable.doc)?;
        let file = export::encode_blend_document(&evaluated)?;
        let mut report = export::blend_stats(&evaluated, file.as_bytes().len());
        report["revision"] = json!(editable.doc.revision);
        Ok((file, report))
    }

    /// Export the authored document with serializable modifier stacks intact.
    pub fn blend_document_with_stacks_raw(&mut self) -> Result<(RawBlendDocument, Value)> {
        self.hydrate()?;
        let storage::Head::Editable(editable) = &self.head else {
            return Err(snapshot::read_only("session.save"));
        };
        let (file, mut report) = export::blend_document(&editable.doc)?;
        report["revision"] = json!(editable.doc.revision);
        Ok((file, report))
    }

    /// Export to a private path owned by the caller. The caller publishes it.
    pub fn save_blend(&mut self, path: &Path) -> Result<Value> {
        let path = std::path::absolute(path)?;
        let (file, mut report) = self.blend_document_with_stacks_raw()?;
        let bytes = file.into_bytes(ba_blend::Compression::Zstd)?;
        fs::write(&path, &bytes)?;
        report["path"] = json!(path);
        report["bytes"] = json!(bytes.len());
        Ok(report)
    }

    pub fn commit(self) -> Result<()> {
        let editable = match self.head {
            storage::Head::Editable(editable) => Some(editable),
            storage::Head::Header(..) | storage::Head::Pinned(_) => None,
        };
        let head = if self.dirty && let Some(editable) = &editable {
            Some(storage::stage_head(&self.directory, editable)?)
        } else {
            None
        };
        for output in self.outputs {
            output.publish()?;
        }
        if let Some(pinned) = self.pending_pin {
            pinned.persist(self.directory.join("scene.bin"))?;
            storage::forget(&self.directory);
            storage::collect_after_publish(&self.directory, &Default::default());
        } else if let Some(editable) = editable {
            if let Some(head) = head {
                head.publish(&self.directory, editable)?;
            } else {
                storage::remember_loaded(&self.directory, &editable);
            }
        }
        Ok(())
    }
}

fn add_head_info(reply: &mut Value, info: storage::Info) {
    reply["engine"] = json!("ba-core");
    reply["libbaku_loaded"] = json!(false);
    reply["entities"] = json!(info.entities);
    reply["subscribers"] = json!(0);
    reply["root"] = json!(blake3::Hash::from_bytes(info.root).to_hex().as_str());
}

/// Copy a document and its packs into an independent session directory.
pub fn fork(from: &Path, to: &Path) -> Result<()> {
    let directory = from.canonicalize()?;
    fork_head(&directory.join("scene.bin"), &directory, to)
}

/// Copy a saved head from `<session>/snapshots/` into another session.
pub fn fork_snapshot(file: &Path, to: &Path) -> Result<()> {
    let snapshots = file.parent().context("missing snapshot directory")?.canonicalize()?;
    let directory = snapshots.parent().context("missing session directory")?;
    let file = snapshots.join(file.file_name().context("missing snapshot filename")?);
    fork_head(&file, directory, to)
}

fn fork_head(file: &Path, directory: &Path, to: &Path) -> Result<()> {
    fs::create_dir_all(to)?;
    let to = to.canonicalize()?;
    let (first, second) = if directory <= to.as_path() {
        (directory, to.as_path())
    } else {
        (to.as_path(), directory)
    };
    let _first = lock_directory(first)?;
    let _second = (first != second).then(|| lock_directory(second)).transpose()?;
    storage::fork(file, directory, &to)
}
