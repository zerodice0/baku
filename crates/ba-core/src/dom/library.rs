//! Native .blend library access: listing, append/link/override loading and
//! reopen-loss reporting. This replaces the shim's ba_library_json on the
//! native DOM and writes through ba_blend::linker::merge.

use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};
use ba_blend::{Blend, Compression, Value as Record};
use ba_blend::linker::{self, Mode};
use serde_json::{Map, Value as Json, json};
use std::cell::RefCell;
use std::collections::{BTreeMap, HashMap, HashSet};
use std::fs::File;
use std::io::Read;
use std::path::{Component, Path, PathBuf};

/// Linkable ID codes in the order Blender's ID type table reports them,
/// paired with their bpy.data collection names.
pub(super) const LINKABLE: &[(&str, &str)] = &[
    ("SC", "scenes"),
    ("OB", "objects"),
    ("ME", "meshes"),
    ("CU", "curves"),
    ("CV", "hair_curves"),
    ("MB", "metaballs"),
    ("LA", "lights"),
    ("LP", "lightprobes"),
    ("CA", "cameras"),
    ("TE", "textures"),
    ("IM", "images"),
    ("BR", "brushes"),
    ("LT", "lattices"),
    ("AR", "armatures"),
    ("AC", "actions"),
    ("NT", "node_groups"),
    ("MA", "materials"),
    ("WO", "worlds"),
    ("GR", "collections"),
    ("SR", "screens"),
    ("WS", "workspaces"),
    ("PL", "palettes"),
    ("PA", "particles"),
    ("PC", "paint_curves"),
    ("PT", "pointclouds"),
    ("CF", "cache_files"),
    ("TX", "texts"),
    ("SO", "sounds"),
    ("SK", "speakers"),
    ("MC", "movieclips"),
    ("MS", "masks"),
    ("LS", "linestyles"),
    ("VF", "fonts"),
    ("GP", "grease_pencils"),
    ("VO", "volumes"),
];

fn plural_for_code(code: &str) -> Option<&'static str> {
    LINKABLE
        .iter()
        .find_map(|&(c, plural)| (c == code).then_some(plural))
}

fn code_for_plural(plural: &str) -> Option<&'static str> {
    LINKABLE
        .iter()
        .find_map(|&(code, p)| (p == plural).then_some(code))
}

fn linkable_plurals() -> String {
    LINKABLE
        .iter()
        .map(|&(_, plural)| plural)
        .collect::<Vec<_>>()
        .join(", ")
}

fn unknown_type(name: &str) -> ShimError {
    ShimError::invalid(format!(
        "Unknown data-block type '{name}'; one of: {}",
        linkable_plurals()
    ))
}

fn io_library_error(path: &str) -> ShimError {
    ShimError::from(std::io::Error::other(format!(
        "Cannot read .blend library: {path}"
    )))
}

fn read_library(path: &str) -> Result<Vec<u8>> {
    std::fs::read(path).map_err(|_| io_library_error(path))
}

fn parse_library<'a>(bytes: &'a [u8], path: &str) -> Result<Blend<'a>> {
    Blend::parse(bytes).map_err(|_| io_library_error(path))
}

/// Proof from the actual library read. A disk-backed read need not hash or retain
/// the contents at open time; it can hash the same revision when a caller needs it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum LibraryRead {
    Bytes { hash: blake3::Hash, length: Option<u64> },
    File(LibraryFileStamp),
}

pub enum LibraryChange {
    Size,
    ChangedOrMissing,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct LibraryFileStamp {
    len: u64,
    modified: std::time::SystemTime,
    #[cfg(unix)]
    identity: (u64, u64, i64, i64),
    #[cfg(not(unix))]
    created: std::time::SystemTime,
}

impl LibraryFileStamp {
    fn capture(meta: std::fs::Metadata) -> std::io::Result<Self> {
        if !meta.is_file() {
            return Err(std::io::Error::other("library must be a regular file"));
        }
        #[cfg(unix)]
        use std::os::unix::fs::MetadataExt;
        Ok(Self {
            len: meta.len(),
            modified: meta.modified()?,
            #[cfg(unix)]
            identity: (meta.dev(), meta.ino(), meta.ctime(), meta.ctime_nsec()),
            #[cfg(not(unix))]
            created: meta.created()?,
        })
    }

    fn matches(&self, meta: std::io::Result<std::fs::Metadata>) -> bool {
        meta.and_then(Self::capture).is_ok_and(|now| *self == now)
    }
}

impl LibraryRead {
    pub fn from_parked_hash(hash: blake3::Hash) -> Self {
        Self::Bytes { hash, length: None }
    }

    pub fn content_hash(&self, path: &Path) -> Option<blake3::Hash> {
        match self {
            Self::Bytes { hash, .. } => Some(*hash),
            Self::File(before) => {
                if !before.matches(std::fs::metadata(path)) {
                    return None;
                }
                let mut file = File::open(path).ok()?;
                if !before.matches(file.metadata()) {
                    return None;
                }
                let mut hasher = blake3::Hasher::new();
                hasher.update_reader(&mut file).ok()?;
                (before.matches(file.metadata()) && before.matches(std::fs::metadata(path)))
                    .then(|| hasher.finalize())
            }
        }
    }

    pub fn check_current(&self, path: &Path) -> std::result::Result<(), LibraryChange> {
        use LibraryChange::{ChangedOrMissing, Size};
        let meta = std::fs::metadata(path).ok().filter(|meta| meta.is_file())
            .ok_or(ChangedOrMissing)?;
        let length = match self {
            Self::File(before) => Some(before.len),
            Self::Bytes { length, .. } => *length,
        };
        if length.is_some_and(|length| length != meta.len()) {
            return Err(Size);
        }
        match self {
            Self::File(before) => before.matches(Ok(meta)).then_some(()).ok_or(ChangedOrMissing),
            Self::Bytes { hash, .. } => {
                let mut file = File::open(path).map_err(|_| ChangedOrMissing)?;
                let before = file.metadata().and_then(LibraryFileStamp::capture)
                    .map_err(|_| ChangedOrMissing)?;
                let mut hasher = blake3::Hasher::new();
                if hasher.update_reader(&mut file).is_ok() && *hash == hasher.finalize()
                    && before.matches(file.metadata()) && before.matches(std::fs::metadata(path))
                {
                    Ok(())
                } else {
                    Err(ChangedOrMissing)
                }
            }
        }
    }
}

#[derive(Default)]
pub(super) struct LibraryReads(BTreeMap<PathBuf, LibraryRead>);

impl LibraryReads {
    fn record_bytes(&mut self, path: &str, bytes: &[u8]) {
        let proof = LibraryRead::Bytes { hash: blake3::hash(bytes), length: Some(bytes.len() as u64) };
        self.0.insert(PathBuf::from(absolute_path("", path)), proof);
    }

    fn record_file(&mut self, path: &str, file: &File, before: LibraryFileStamp) -> std::io::Result<()> {
        if !before.matches(file.metadata()) {
            return Err(std::io::Error::other("library changed while reading"));
        }
        self.0.insert(PathBuf::from(absolute_path("", path)), LibraryRead::File(before));
        Ok(())
    }

    pub(super) fn capture(&mut self, path: &str, bytes: Vec<u8>) -> Vec<u8> {
        self.record_bytes(path, &bytes);
        bytes
    }

    pub(super) fn read_external(&mut self, path: &Path) -> std::io::Result<Vec<u8>> {
        let mut file = crate::blend_bridge::external_open(path)?;
        let before = LibraryFileStamp::capture(file.metadata()?)?;
        let mut bytes = Vec::new();
        file.read_to_end(&mut bytes)?;
        self.record_file(&path.to_string_lossy(), &file, before)?;
        Ok(bytes)
    }

    pub(super) fn bind(
        &self, file: &Blend<'_>, document: &Path, include: impl FnMut(u64) -> bool,
    ) -> im::OrdMap<u64, (PathBuf, LibraryRead)> {
        if self.0.is_empty() {
            return im::OrdMap::new();
        }
        bind_library_reads(file, document, include, |path| self.0.get(path).cloned())
    }
}

fn library_source_path(file: &Blend<'_>, document: &str, library: &ba_blend::library::Library) -> PathBuf {
    let mut parent = file.get(library.old).map_or(0, |record| record.ptr("parent"));
    if parent == 0 {
        return stored_library_path(document, &library.path).into();
    }
    let mut parents = Vec::new();
    while parent != 0 {
        if parents.contains(&parent) {
            return PathBuf::new();
        }
        parents.push(parent);
        let Some(record) = file.get(parent).filter(|record| record.ty() == "Library") else {
            return PathBuf::new();
        };
        parent = record.ptr("parent");
    }
    let mut base = document.to_owned();
    for parent in parents.into_iter().rev() {
        let Some(record) = file.get(parent) else { return PathBuf::new(); };
        let field = if record.field("filepath").is_some() { "filepath" } else { "name" };
        base = stored_library_path(&base, record.string(field));
    }
    stored_library_path(&base, &library.path).into()
}

fn bind_library_reads(
    file: &Blend<'_>, document: &Path, mut include: impl FnMut(u64) -> bool,
    mut get: impl FnMut(&Path) -> Option<LibraryRead>,
) -> im::OrdMap<u64, (PathBuf, LibraryRead)> {
    let document = document.to_string_lossy();
    file.libraries().filter(|library| {
        library.packed.is_none() && library.archive_parent == 0 && include(library.old)
    }).filter_map(|library| {
        let path = library_source_path(file, &document, &library);
        get(&path).map(|read| (library.old, (path, read)))
    }).collect()
}

fn project_library_file(
    mut file: File,
    selection: linker::Projection<'_>,
    reads: Option<(&mut LibraryReads, &str)>,
) -> ba_blend::Result<Option<Blend<'static>>> {
    let metadata = file.metadata()?;
    if !metadata.is_file() {
        return Err(ba_blend::Error::Invalid("library must be a regular file"));
    }
    let before = reads.is_some().then(|| LibraryFileStamp::capture(metadata)).transpose()?;
    let blend = linker::read_selected(&mut file, selection)?;
    if let (Some(before), Some((reads, path)), Some(_)) = (before, reads, &blend) {
        reads.record_file(path, &file, before)?;
    }
    Ok(blend)
}

/// Resolve a path payload the way Blender's BLI_path_abs/normalize does:
/// `//` is relative to the open .blend, anything else relative is relative
/// to the current directory, and `.`/`..` are folded lexically.
fn absolute_path(document: &str, raw: &str) -> String {
    let path = Path::new(raw);
    let joined = if let Some(rest) = raw.strip_prefix("//") {
        let base = Path::new(document);
        let dir = if base.as_os_str().is_empty() {
            std::env::current_dir().unwrap_or_default()
        } else {
            base.parent().unwrap_or_else(|| Path::new("")).to_path_buf()
        };
        dir.join(rest)
    } else if path.is_absolute() {
        path.to_path_buf()
    } else {
        std::env::current_dir().unwrap_or_default().join(path)
    };
    lexical_normalize(joined)
}

fn lexical_normalize(path: PathBuf) -> String {
    let mut out = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                if !out.pop() && !out.has_root() {
                    out.push("..");
                }
            }
            other => out.push(other.as_os_str()),
        }
    }
    out.to_string_lossy().into_owned()
}

/// A library path as stored in the target file; relative stores `//...`.
pub(super) fn storage_path(document: &str, absolute: &str, relative: bool) -> String {
    if !relative {
        return absolute.to_string();
    }
    let base_dir = if document.is_empty() {
        std::env::current_dir().unwrap_or_default()
    } else {
        Path::new(document).parent().unwrap_or_else(|| Path::new("")).to_path_buf()
    };
    let base_parts: Vec<String> = Path::new(&lexical_normalize(base_dir))
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    let target_parts: Vec<String> = Path::new(absolute)
        .components()
        .map(|c| c.as_os_str().to_string_lossy().into_owned())
        .collect();
    if base_parts.first() != target_parts.first() {
        return absolute.to_string();
    }
    let common = base_parts
        .iter()
        .zip(&target_parts)
        .take_while(|(a, b)| a == b)
        .count();
    let mut parts: Vec<String> = Vec::new();
    for _ in common..base_parts.len() {
        parts.push("..".into());
    }
    parts.extend(target_parts.into_iter().skip(common));
    if parts.is_empty() {
        return "//.".into();
    }
    format!("//{}", parts.join("/"))
}

/// Resolve a stored Library.filepath into the absolute form reported in load results.
pub(super) fn stored_library_path(document: &str, stored: &str) -> String {
    if stored.starts_with("//") {
        absolute_path(document, stored)
    } else if Path::new(stored).is_absolute() {
        lexical_normalize(PathBuf::from(stored))
    } else if stored.is_empty() {
        String::new()
    } else {
        absolute_path(document, stored)
    }
}

fn asset_json(plural: &str, name: &str, meta: &linker::Entry) -> Json {
    json!({
        "type": plural,
        "name": name,
        "description": meta.description,
        "author": meta.author,
        "license": meta.license,
        "catalog_id": meta.catalog_id,
        "catalog": meta.catalog,
        "tags": meta.tags,
    })
}

fn payload_object(payload: &str) -> Result<Map<String, Json>> {
    let value: Json = serde_json::from_str(payload)?;
    Ok(value.as_object().cloned().unwrap_or_default())
}

fn list_library(
    engine: &NativeEngine, payload: &Map<String, Json>,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
    project: &mut linker::ProjectionReader<'_>,
) -> Result<String> {
    let raw_path = payload.get("path").and_then(Json::as_str).unwrap_or("");
    let path = absolute_path(&engine.file_path(), raw_path);
    let assets_only = payload
        .get("assets_only")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let mut only_types: HashSet<&'static str> = HashSet::new();
    if let Some(types) = payload.get("types").and_then(Json::as_array) {
        for value in types {
            let Some(name) = value.as_str() else {
                continue;
            };
            let code = code_for_plural(name).ok_or_else(|| unknown_type(name))?;
            only_types.insert(code);
        }
    }

    let bytes;
    let file = if let Some(file) = project(&path, linker::Projection::Metadata)? { file } else {
        bytes = read(&path)?;
        parse_library(&bytes, &path)?
    };
    let version = file.header().version;
    let rna_listing = payload.get("rna_listing") == Some(&Json::Bool(true));
    let mut datablocks: BTreeMap<String, Vec<String>> = BTreeMap::new();
    if payload.get("include_empty") == Some(&Json::Bool(true)) {
        for &(code, name) in LINKABLE {
            if only_types.is_empty() || only_types.contains(code) {
                datablocks.insert(name.to_owned(), Vec::new());
            }
        }
    }
    let mut assets = Vec::new();
    let mut total = 0usize;
    let mut asset_total = 0usize;

    for entry in linker::inspect(&file, false) {
        let code = entry.code.trim_end_matches('\0');
        // Blender's RNA reader matches the serialized block code. Screens have
        // SR IDs, but normal Blender saves them as SN blocks.
        if rna_listing && code == "SR" && file.block(entry.old).is_some_and(|b| b.code == *b"SN\0\0") {
            continue;
        }
        let Some(plural) = plural_for_code(code) else {
            continue;
        };
        if !only_types.is_empty() && !only_types.contains(code) {
            continue;
        }
        if assets_only && !entry.asset {
            continue;
        }
        datablocks
            .entry(plural.to_string())
            .or_default()
            .push(entry.name.clone());
        total += 1;
        if entry.asset {
            let mut asset=asset_json(plural,&entry.name,&entry);
            if let Some(id)=file.get(entry.old){
                if code=="NT"{asset["bl_idname"]=json!(id.string("idname"));}
                if let Some(meta)=id.follow("id.asset_data").filter(|meta|meta.int("flag")&1!=0) {
                    asset["preferred_import_method"]=json!(meta.int("preferred_import_method"));
                }
            }
            assets.push(asset);
            asset_total += 1;
        }
    }
    if rna_listing {
        for &(code, plural) in LINKABLE {
            if only_types.is_empty() || only_types.contains(code) {
                datablocks.entry(plural.to_owned()).or_default();
            }
        }
    }

    let mut blocks = Map::new();
    for (plural, names) in datablocks {
        blocks.insert(
            plural,
            Json::Array(names.into_iter().map(Json::String).collect()),
        );
    }
    Ok(json!({
        "path": path,
        "version": [version / 100, version % 100, 0],
        "datablocks": Json::Object(blocks),
        "assets": assets,
        "datablock_count": total,
        "asset_count": asset_total,
    })
    .to_string())
}

fn library_previews(
    engine: &NativeEngine, payload: &Map<String, Json>,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
) -> Result<String> {
    let path = payload.get("path").and_then(Json::as_str).ok_or_else(|| ShimError::value("expected a library path"))?;
    let requests = payload.get("requests").and_then(Json::as_array).filter(|r| r.len() <= 128)
        .ok_or_else(|| ShimError::value("expected at most 128 preview requests"))?;
    let path = absolute_path(&engine.file_path(), path);
    let bytes = read(&path)?;
    let file = parse_library(&bytes, &path)?;
    let mut remaining_pixels = 1024 * 1024;
    let mut previews = Vec::with_capacity(requests.len());
    for request in requests {
        let kind = request.get("type").and_then(Json::as_str).ok_or_else(|| ShimError::value("expected a data-block type"))?;
        let code = code_for_plural(kind).ok_or_else(|| unknown_type(kind))?;
        let name = request.get("name").and_then(Json::as_str).ok_or_else(|| ShimError::value("expected a data-block name"))?;
        let scale = match request.get("scale").and_then(Json::as_str) {
            Some("icon") => 0,
            Some("image") => 1,
            _ => return Err(ShimError::value("expected icon or image preview scale")),
        };
        let result = file.find_id(code, name).and_then(|id| id.follow("preview")).and_then(|p| {
            let size = |field| usize::try_from(p.field(field)?.at(scale)?.int("")).ok();
            let (w,h) = (size("w")?,size("h")?);
            let count = w.checked_mul(h).filter(|&n| n > 0 && n <= remaining_pixels)?;
            let rect = p.field("rect")?.at(scale)?.ptr("");
            let pixels = file.payload(file.block(rect)?).get(..count * 4)?;
            remaining_pixels -= count;
            Some(json!([[w,h],pixels.chunks_exact(4).map(|p| i32::from_le_bytes(p.try_into().unwrap())).collect::<Vec<_>>()]))
        });
        previews.push(result);
    }
    Ok(serde_json::to_string(&previews)?)
}

#[derive(Clone)]
struct Request {
    plural: String,
    code: &'static str,
    name: String,
    resolution: Resolution,
    root: Option<u64>,
}

#[derive(Clone, Copy)]
enum Resolution {
    Missing,
    Reused,
    Merge(usize),
}

#[derive(Clone)]
struct Root {
    old: u64,
    code: &'static str,
}

fn scene_membership(file: &Blend<'_>) -> (HashSet<u64>, HashSet<u64>) {
    scene_membership_in(file, None)
}

fn scene_membership_in(file: &Blend<'_>, scene: Option<u64>) -> (HashSet<u64>, HashSet<u64>) {
    let mut objects = HashSet::new();
    let mut collections = HashSet::new();
    for scene in file.ids("SC").filter(|id| scene.is_none_or(|old| id.old() == old)) {
        if scene.field("master_collection").is_some() {
            let Some(root) = scene.follow("master_collection") else {
                continue;
            };
            let mut pending = vec![root];
            let mut visited = HashSet::new();
            let mut budget = file.blocks().len().saturating_mul(2).max(64);
            while let Some(collection) = pending.pop() {
                if budget == 0 || !visited.insert(collection.old()) {
                    continue;
                }
                budget -= 1;
                collections.insert(collection.old());
                for link in collection.list("gobject") {
                    let object = link.ptr("ob");
                    if object != 0 && objects.insert(object) {
                        if let Some(instance) = file.get(object)
                            .and_then(|v| v.follow("instance_collection").or_else(|| v.follow("dup_group")))
                        {
                            pending.push(instance);
                        }
                    }
                }
                for child in collection.list("children") {
                    if let Some(child) = child
                        .follow("collection")
                        .or_else(|| file.get(child.ptr("collection")))
                    {
                        pending.push(child);
                    }
                }
            }
        } else if scene.field("base").is_some() {
            for base in scene.list("base") {
                let object = base.ptr("object");
                if object != 0 {
                    objects.insert(object);
                }
            }
        }
    }
    (objects, collections)
}

fn empty_library(source: &Blend<'_>) -> Result<Vec<u8>> {
    let h = source.header();
    let mut empty = h.encode()?;
    for block in source.blocks().iter().filter(|b| matches!(&b.code, b"GLOB" | b"DNA1" | b"ENDB")) {
        empty.extend(block.encode(h)?);
        if block.code != *b"GLOB" {
            empty.extend_from_slice(source.payload(block));
            continue;
        }
        let at = empty.len();
        empty.extend_from_slice(source.payload(block));
        for name in ["curscreen", "curscene", "cur_view_layer"] {
            if let Some(field) = source.dna().field(block.sdna, name) {
                empty[at + field.offset..at + field.offset + field.size].fill(0);
            }
        }
    }
    Ok(empty)
}

fn load_library(
    engine: &mut NativeEngine, payload: &Map<String, Json>,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
    project: &mut linker::ProjectionReader<'_>,
) -> Result<String> {
    let raw_path = payload.get("path").and_then(Json::as_str).unwrap_or("");
    let document_path = engine.file_path();
    let base = if document_path.is_empty() {
        absolute_path("", "untitled.blend")
    } else {
        document_path.clone()
    };
    let path = absolute_path(&document_path, raw_path);
    if !document_path.is_empty() {
        let own = absolute_path("", &document_path);
        let candidate = if Path::new(&path).is_absolute() {
            path.clone()
        } else {
            absolute_path("", &path)
        };
        let canonical = matches!(
            (
                std::fs::canonicalize(&document_path),
                std::fs::canonicalize(&path)
            ),
            (Ok(own), Ok(candidate)) if own == candidate
        );
        if own == candidate || canonical {
            return Err(ShimError::invalid(format!(
                "'{path}': cannot use current file as library"
            )));
        }
    }
    let pack = payload.get("pack").and_then(Json::as_bool).unwrap_or(false);
    let link = pack || payload.get("link").and_then(Json::as_bool).unwrap_or(false);
    let legacy_override = payload.get("override").and_then(Json::as_bool).unwrap_or(false);
    let make_override = legacy_override
        || payload.get("create_liboverrides").and_then(Json::as_bool).unwrap_or(false);
    let placement = payload.get("placement").and_then(Json::as_str)
        .unwrap_or(if legacy_override { "scene" } else { "none" });
    let relative = payload
        .get("relative")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let assets_only = payload
        .get("assets_only")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    let reuse_local = payload
        .get("reuse_local")
        .and_then(Json::as_bool)
        .unwrap_or(false);
    if make_override && pack {
        return Err(ShimError::invalid("create_liboverrides must be false if pack is true"));
    }
    if make_override && !link {
        return Err(ShimError::invalid(
            "override needs link: an appended data-block is local already",
        ));
    }
    let selection = payload
        .get("datablocks")
        .and_then(Json::as_object)
        .ok_or_else(|| {
            ShimError::invalid(
                "datablocks required: names per bpy.data collection, e.g. {\"objects\": [\"Hero\"]}",
            )
        })?;

    let mut requests: Vec<Request> = Vec::new();
    for (plural, listed) in selection {
        let code = code_for_plural(plural).ok_or_else(|| unknown_type(plural))?;
        let names = listed.as_array().ok_or_else(|| {
            ShimError::invalid(format!("datablocks.{plural} must be an array of names"))
        })?;
        for value in names {
            let name = value.as_str().ok_or_else(|| {
                ShimError::value(format!("datablocks.{plural} expects data-block names"))
            })?;
            requests.push(Request {
                plural: plural.clone(),
                code,
                name: name.to_string(),
                resolution: Resolution::Missing,
                root: None,
            });
        }
    }
    if requests.is_empty() {
        return Err(ShimError::invalid("No data-block names to load"));
    }

    let projected = if pack { None } else {
        let selection: Vec<_> = requests.iter().map(|request| (request.code, request.name.as_str())).collect();
        project(&path, linker::Projection::Names(&selection))?
    };
    let (source, source_hash) = if let Some(file) = projected { (file, None) } else {
        let bytes = read(&path)?;
        let hash = pack.then(|| linker::packed_source_hash(&bytes));
        (Blend::from_owned(bytes).map_err(|_| io_library_error(&path))?, hash)
    };
    let mut index: HashMap<(&'static str, String), (u64, bool, bool)> = HashMap::new();
    for entry in linker::inspect(&source, false) {
        let raw_code = entry.code.trim_end_matches('\0');
        let Some(&(code, _)) = LINKABLE.iter().find(|&&(c, _)| c == raw_code) else {
            continue;
        };
        let local = entry.library == 0;
        let slot = index
            .entry((code, entry.name))
            .or_insert((entry.old, entry.asset, local));
        if local && !slot.2 {
            *slot = (entry.old, entry.asset, local);
        }
    }

    let mut roots: Vec<Root> = Vec::new();
    let mut root_index: HashMap<u64, usize> = HashMap::new();
    for request in &mut requests {
        if link && request.code == "WS" { continue; }
        let Some(&(old, has_asset, _)) = index.get(&(request.code, request.name.clone())) else {
            continue;
        };
        if assets_only && !has_asset {
            continue;
        }
        if make_override && payload.get("reuse_liboverrides") == Some(&Json::Bool(true)) {
            let file = engine.document();
            let reused = file.ids(request.code).find(|v| {
                let Some(over) = v.follow("id.override_library") else { return false };
                let Some(reference) = over.follow("reference") else { return false };
                let (library, name) = if reference.ty() == "ID" {
                    (reference.follow("lib"), reference.id_name())
                } else {
                    (reference.follow("id.lib"), reference.id_name())
                };
                name == request.name && library.is_some_and(|l| {
                    let field = if l.field("filepath").is_some() { "filepath" } else { "name" };
                    stored_library_path(&document_path, l.string(field)) == path
                })
            });
            if let Some(reused) = reused {
                request.resolution = Resolution::Reused;
                request.root = Some(reused.old());
                continue;
            }
        }
        let merged = *root_index.entry(old).or_insert_with(|| {
            let position = roots.len();
            roots.push(Root {
                old,
                code: request.code,
            });
            position
        });
        request.resolution = Resolution::Merge(merged);
    }

    if payload.get("require_all") == Some(&Json::Bool(true))
        && let Some(request) = requests.iter().find(|req| matches!(req.resolution, Resolution::Missing))
    {
        return Err(ShimError::missing(format!(
            "Library '{path}' has no {} named '{}'; nothing was loaded", request.plural, request.name
        )));
    }
    let unordered_roots = roots.iter().map(|root| root.old).collect::<Vec<_>>();
    let merged_roots = if unordered_roots.is_empty() {
        Vec::new()
    } else {
        let mode = if make_override {
            Mode::Override
        } else if link {
            Mode::Link
        } else {
            Mode::AppendWith {
                recursive: payload.get("recursive").and_then(Json::as_bool).unwrap_or(false),
                set_fake: payload.get("set_fake") == Some(&Json::Bool(true)),
                clear_asset_data: payload.get("clear_asset_data") == Some(&Json::Bool(true)),
                reuse_local,
            }
        };
        let stored_path = storage_path(&document_path, &path, relative);
        let reader = |path: &str| read(path).map_err(|e| std::io::Error::other(e.message).into());
        let (blend, merged_roots) = if let Some(hash) = source_hash {
            linker::merge_packed_document(engine.document(), &source, &path, &stored_path,
                &unordered_roots, Some(&base), hash, reader)?
        } else {
            linker::merge_projected_document(engine.document(), &source, &path, &stored_path,
                &unordered_roots, mode, Some(&base), reader, project)?
        };
        let linked_kinds: Vec<(u64, &'static str)> = merged_roots
            .iter()
            .enumerate()
            .map(|(index, &old)| (old, roots.get(index).map_or("", |root| root.code)))
            .collect();
        engine.transaction(|staged| {
            if !blend.same_bytes(staged.document()) {
                staged.replace_blend(blend, None)?;
                staged.doc.validate_library_geometry = !make_override;
            }
            if placement != "none" {
                let scene = staged.active_scene()?;
                let master = staged.ptr(scene, "master_collection")?
                    .ok_or_else(|| ShimError::missing("scene has no master collection"))?;
                let collection = if let Some(name) = payload.get("collection").and_then(Json::as_str) {
                    staged.find(Kind::Collection, name).or_else(|error| {
                        (staged.value(master)?.id_name() == name).then_some(master).ok_or(error)
                    })?
                } else if payload.get("active_collection") == Some(&Json::Bool(true)) {
                    staged.ptr(staged.view_layer()?, "active_layer_collection")?
                        .and_then(|layer| staged.ptr(layer, "collection").ok().flatten())
                        .unwrap_or(master)
                } else {
                    master
                };
                let (objects, collections) = scene_membership(staged.document());
                let mut selected = Vec::new();
                for (old, code) in &linked_kinds {
                    let handle = staged.handle(Key::id(*old))?;
                    match *code {
                        "GR" if placement == "instance" => {
                            let name = staged.value(handle)?.id_name().to_owned();
                            let instance = staged.create_unlinked_object(&name, None)?;
                            staged.set_json(instance, "instance_type", json!("COLLECTION"))?;
                            staged.set_ptr(instance, "instance_collection", Some(handle))?;
                            staged.link_object(collection, instance)?;
                            selected.push(instance);
                        }
                        "GR" if !collections.contains(old) => {
                            staged.link_child(collection, handle)?;
                            selected.extend(staged.collection_items(handle, "all_objects")?);
                        }
                        "OB" if !objects.contains(old) => {
                            staged.link_object(collection, handle)?;
                            selected.push(handle);
                        }
                        "ME" | "CA" | "LA" | "AR" | "CU" | "CV" | "LT" | "MB" | "VO" | "SK"
                            if payload.get("instance_object_data") == Some(&Json::Bool(true)) =>
                        {
                            let name = staged.value(handle)?.id_name().to_owned();
                            let object = staged.create_unlinked_object(&name, Some(handle))?;
                            staged.link_object(collection, object)?;
                            selected.push(object);
                        }
                        _ => {}
                    }
                }
                if payload.get("autoselect") == Some(&Json::Bool(true)) && !selected.is_empty() {
                    staged.select(&selected, selected.first().copied())?;
                }
            }
            if make_override {
                staged.record_override_operations(false)?;
            }
            Ok(())
        })?;
        merged_roots
    };

    for request in &mut requests {
        if let Resolution::Merge(index) = request.resolution {
            let old = *merged_roots
                .get(index)
                .ok_or_else(|| ShimError::unsupported("library merge omitted a requested root"))?;
            request.root = Some(old);
        }
    }

    let file = engine.document();
    let (in_scene_objects, in_scene_collections) = scene_membership(file);
    let mut datablocks: BTreeMap<String, Vec<String>> = BTreeMap::new();
    let mut missing = Vec::new();
    let mut shadowed = Vec::new();
    let mut not_in_scene = Vec::new();
    let mut loaded: Vec<(String, &'static str, u64, String)> = Vec::new();
    for request in &requests {
        let Some(old) = request.root else {
            missing.push(json!({"type": request.plural, "name": request.name}));
            continue;
        };
        let name = file
            .get(old)
            .map(|value| value.id_name().to_string())
            .unwrap_or_else(|| request.name.clone());
        datablocks
            .entry(request.plural.clone())
            .or_default()
            .push(name.clone());
        loaded.push((request.plural.clone(), request.code, old, name));
    }
    for (plural, code, old, name) in &loaded {
        if file
            .ids(code)
            .any(|value| value.old() != *old && value.id_name() == name)
        {
            shadowed.push(json!({"type": plural, "name": name}));
        }
        let outside = match *code {
            "GR" => !in_scene_collections.contains(old),
            "OB" => !in_scene_objects.contains(old),
            _ => false,
        };
        if outside {
            not_in_scene.push(json!({"type": plural, "name": name}));
        }
    }
    let libraries: Vec<String> = file
        .ids("LI")
        .map(|value| {
            let stored = if value.field("filepath").is_some() {
                value.string("filepath")
            } else {
                value.string("name")
            };
            stored_library_path(&document_path, stored)
        })
        .collect();
    let mut blocks = Map::new();
    for (plural, names) in datablocks {
        blocks.insert(
            plural,
            Json::Array(names.into_iter().map(Json::String).collect()),
        );
    }
    let missing_count = missing.len();
    let loaded_count = loaded.len();
    let mut addresses: BTreeMap<String, Vec<Option<String>>> = BTreeMap::new();
    for request in &requests {
        addresses.entry(request.plural.clone()).or_default()
            .push(request.root.map(|old| old.to_string()));
    }
    Ok(json!({
        "path": path,
        "link": link,
        "override": make_override,
        "datablocks": Json::Object(blocks),
        "addresses": addresses,
        "loaded_count": loaded_count,
        "missing": missing,
        "missing_count": missing_count,
        "shadowed": shadowed,
        "not_in_scene": not_in_scene,
        "libraries": libraries,
    })
    .to_string())
}

pub(super) const IDP_FLAG_OVERRIDABLE_LIBRARY: i64 = 1;
pub(super) const IDOVERRIDE_LIBRARY_OP_REPLACE: i64 = 1;
pub(super) const LIBOVERRIDE_OP_FLAG_IDPOINTER_MATCH_REFERENCE: i64 = 1 << 8;
const LIBOVERRIDE_OP_FLAG_IDPOINTER_ITEM_USE_ID: i64 = 1 << 9;
const PROP_COLLECTION: i64 = 6;

/// Format a custom property name as Blender's RNA path `["escaped"]`.
fn idprop_rna_path(name: &str) -> String {
    let mut out = String::with_capacity(name.len() + 4);
    out.push_str("[\"");
    for ch in name.chars() {
        if ch == '\\' || ch == '"' {
            out.push('\\');
        }
        out.push(ch);
    }
    out.push_str("\"]");
    out
}

/// Compare two `IDProperty` DNA records for value equality (scalars, strings, arrays, groups).
fn idprop_equals(a: ba_blend::Value<'_>, b: ba_blend::Value<'_>) -> bool {
    let ta = a.int("type");
    if ta != b.int("type") {
        return false;
    }
    match ta {
        // IDP_STRING = 0
        0 => a.data("data.pointer") == b.data("data.pointer"),
        // IDP_INT = 1, IDP_FLOAT = 2, IDP_BOOLEAN = 10
        1 | 2 | 10 => a.int("data.val") == b.int("data.val"),
        // IDP_DOUBLE = 8
        8 => a.int("data.val") == b.int("data.val") && a.int("data.val2") == b.int("data.val2"),
        // IDP_ARRAY = 5
        5 => {
            a.int("len") == b.int("len")
                && a.int("subtype") == b.int("subtype")
                && a.data("data.pointer") == b.data("data.pointer")
        }
        // IDP_GROUP = 6
        6 => {
            let mut am = std::collections::BTreeMap::new();
            for item in a.list("data.group") {
                am.insert(item.string("name"), item);
            }
            let mut bm = std::collections::BTreeMap::new();
            for item in b.list("data.group") {
                bm.insert(item.string("name"), item);
            }
            if am.len() != bm.len() {
                return false;
            }
            am.iter()
                .all(|(k, av)| bm.get(k).is_some_and(|bv| idprop_equals(*av, *bv)))
        }
        // IDP_ID = 9
        9 => a.ptr("data.pointer") == b.ptr("data.pointer"),
        _ => a.int("data.val") == b.int("data.val"),
    }
}

/// Collect custom properties absent from the reference or changed without a
/// current override, a stored replacement, or animation.
fn collect_reset_custom_props(
    owner_id: ba_blend::Value<'_>,
    local_group: Option<ba_blend::Value<'_>>,
    ref_group: Option<ba_blend::Value<'_>>,
    prefix: &str,
    out: &mut Vec<String>,
) {
    let Some(local) = local_group else {
        return;
    };
    let adt = owner_id.follow("adt");
    let action = std::cell::OnceCell::new();
    let animated = |path: &str| adt.is_some_and(|adt| {
        adt.list("drivers").any(|drv| drv.string("rna_path") == path)
            || action.get_or_init(|| adt.follow("action").and_then(ba_blend::rig::action))
                .as_ref()
                .is_some_and(|action| super::drivers::action_animates(
                    action, adt.int("action_slot_handle") as i32, path, -1,
                ))
    });
    for prop in local.list("data.group") {
        let name = prop.string("name");
        if name.is_empty() || name == "_RNA_UI" {
            continue;
        }
        let path = format!("{prefix}{}", idprop_rna_path(name));
        let ref_prop = ref_group.and_then(|rg| {
            rg.list("data.group")
                .find(|rp| rp.string("name") == name)
        });
        if let Some(rp) = ref_prop {
            let overridable = prop.int("flag") & IDP_FLAG_OVERRIDABLE_LIBRARY != 0;
            // Resync restores the reference's flag but still applies a saved REPLACE.
            if overridable
                || idprop_equals(prop, rp)
                || animated(&path)
                || owner_id.follow("id.override_library").is_some_and(|over| {
                    over.list("properties").any(|property| {
                        property.string("rna_path") == path
                            && property.list("operations").any(|op| op.int("operation") == IDOVERRIDE_LIBRARY_OP_REPLACE)
                    })
                })
            {
                continue;
            }
        }
        out.push(path);
    }
}

pub(super) fn material_slot_property(path: &str) -> Option<(usize, &str)> {
    let (index, field) = path.strip_prefix("material_slots[")?.split_once("].")?;
    Some((index.parse().ok()?, field))
}

/// Detect stale override operations on `id` (matching Blender's `stale_operations`):
/// 1) object-linked `material_slots[N].material` ordered before `material_slots[N].link`;
/// 2) `PROP_COLLECTION` ID-pointer operations whose `subitem_local_id` disagrees with the
///    item currently stored in the collection (e.g. `materials`).
fn collect_stale_operations(
    code: &str,
    id: ba_blend::Value<'_>,
    over: ba_blend::Value<'_>,
    out: &mut Vec<String>,
) {
    let mut material_op: HashMap<usize, usize> = HashMap::new();
    let mut link_op: HashMap<usize, usize> = HashMap::new();
    for (order, prop) in over.list("properties").enumerate() {
        let rna_path = prop.string("rna_path");
        if code == "OB" && let Some((slot, field)) = material_slot_property(rna_path) {
            match field {
                "material" => {
                    material_op.insert(slot, order);
                }
                "link" => {
                    link_op.insert(slot, order);
                }
                _ => {}
            }
        }
        if prop.int("rna_prop_type") != PROP_COLLECTION {
            continue;
        }
        for op in prop.list("operations") {
            let flag = op.int("flag");
            let local_id = op.ptr("subitem_local_id");
            if flag & LIBOVERRIDE_OP_FLAG_IDPOINTER_ITEM_USE_ID == 0
                || flag & LIBOVERRIDE_OP_FLAG_IDPOINTER_MATCH_REFERENCE != 0
                || local_id == 0
            {
                continue;
            }
            let current_id = resolve_collection_item_id(code, id, rna_path, op);
            if let Some(actual) = current_id
                && actual != local_id
            {
                out.push(rna_path.to_owned());
                break;
            }
        }
    }
    if code == "OB" {
        let totcol = id.int("totcol").max(0) as usize;
        let matbits = id.data("matbits");
        let mut stale_slots: Vec<usize> = link_op
            .iter()
            .filter_map(|(&slot, &link_order)| {
                let mat_order = *material_op.get(&slot)?;
                let linked_to_ob = matbits
                    .and_then(|b| b.get(slot))
                    .is_some_and(|&bit| bit != 0);
                (mat_order < link_order && slot < totcol && linked_to_ob).then_some(slot)
            })
            .collect();
        stale_slots.sort_unstable();
        for slot in stale_slots {
            out.push(format!("material_slots[{slot}].material"));
        }
    }
}

fn resolve_collection_item_id(
    code: &str,
    id: ba_blend::Value<'_>,
    rna_path: &str,
    op: ba_blend::Value<'_>,
) -> Option<u64> {
    if rna_path == "materials" && matches!(code, "ME" | "CU" | "MB") {
        let totcol = id.int("totcol").max(0) as usize;
        let mat_bytes = id.data("mat")?;
        let idx = op.int("subitem_local_index");
        if idx >= 0 {
            let i = idx as usize;
            if i < totcol && (i + 1) * 8 <= mat_bytes.len() {
                return Some(u64::from_le_bytes(
                    mat_bytes[i * 8..(i + 1) * 8].try_into().ok()?,
                ));
            }
        } else {
            let wanted = op.string("subitem_local_name");
            if !wanted.is_empty() {
                for i in 0..totcol {
                    if (i + 1) * 8 > mat_bytes.len() {
                        break;
                    }
                    let ptr = u64::from_le_bytes(mat_bytes[i * 8..(i + 1) * 8].try_into().ok()?);
                    if ptr != 0
                        && let Some(mat) = id.get(ptr)
                        && mat.id_name() == wanted
                    {
                        return Some(ptr);
                    }
                }
            }
        }
    }
    None
}

/// Resolve a linked reference ID block from its library file on disk (when present).
fn resolve_reference_in_libraries<'a, 'b>(
    resolved: &'a Option<(ba_blend::linked::LinkedGraph, Vec<ba_blend::Blend<'b>>)>,
    ref_old: u64,
) -> Option<ba_blend::Value<'a>> {
    let (graph, files) = resolved.as_ref()?;
    let loc = graph.id(0, ref_old)?.original.as_ref()?;
    files.get(loc.file)?.get(loc.old)
}

fn duplicate_overrides(file: &Blend<'_>) -> Vec<(u64, u64, &'static str)> {
    let mut groups = BTreeMap::<(u64, u64), Vec<_>>::new();
    for code in LINKABLE.iter().map(|&(code, _)| code) {
        for value in file.ids(code) {
            if value.ptr("id.lib") != 0 {
                continue;
            }
            let Some(over) = value.follow("id.override_library") else {
                continue;
            };
            let reference = over.ptr("reference");
            let root = over.ptr("hierarchy_root");
            if reference == 0 {
                continue;
            }
            groups.entry((root, reference)).or_default().push((
                value.old(), value.int("id.session_uid"), value.int("id.us"), code,
            ));
        }
    }
    let mut copies = Vec::new();
    for mut group in groups.into_values().filter(|g| g.len() > 1) {
        if group.iter().any(|entry| entry.2 > 0) {
            group.retain(|entry| entry.2 > 0);
        }
        group.sort_unstable_by_key(|entry| (entry.1, entry.0));
        if let Some((kept, redundant)) = group.split_first() {
            copies.extend(redundant.iter().map(|&(old, _, _, code)| (old, kept.0, code)));
        }
    }
    copies
}

/// What a reopen loses from library override data and unresolved libraries.
pub(super) fn reopen_losses(file: &Blend<'_>, document_path: &str, limit: usize) -> Json {
    let mut out = Map::new();

    let copies = duplicate_overrides(file);
    let copy_olds: HashSet<u64> = copies.iter().map(|&(old, _, _)| old).collect();
    if !copies.is_empty() {
        let total = copies.len();
        let items: Vec<Json> = copies
            .iter()
            .take(limit)
            .filter_map(|&(old, kept, code)| {
                let plural = plural_for_code(code)?;
                Some(json!({
                    "type": plural_name_singular(plural),
                    "collection": plural,
                    "name": file.get(old)?.id_name(),
                    "copy_of": file.get(kept)?.id_name(),
                }))
            })
            .collect();
        out.insert(
            "override_copies".into(),
            json!({"total": total, "items": items}),
        );
    }

    // Resolve external library files once so we can compare override custom properties
    // against their linked library references.
    let resolved_libs = file
        .libraries()
        .next()
        .and_then(|_| ba_blend::library::resolve_file_libraries(file, Path::new(document_path)));

    let mut prop_losses: Vec<(String, String, String)> = Vec::new();
    let mut stale_losses: Vec<(String, String, String)> = Vec::new();
    for code in LINKABLE.iter().map(|&(code, _)| code) {
        let plural = plural_for_code(code).unwrap_or("other");
        for value in file.ids(code) {
            if value.ptr("id.lib") != 0 || copy_olds.contains(&value.old()) {
                continue;
            }
            let Some(over) = value.follow("id.override_library") else {
                continue;
            };
            let reference_old = over.ptr("reference");
            if reference_old == 0 {
                continue;
            }
            let name = value.id_name().to_string();

            // 1. Custom properties that will reset on reopen (ID + pose bones)
            let ref_value = resolve_reference_in_libraries(&resolved_libs, reference_old)
                .or_else(|| value.get(reference_old).filter(|reference| reference.ty() == value.ty()));
            let mut dropped_props = Vec::new();
            if let Some(reference) = ref_value {
                collect_reset_custom_props(
                    value,
                    value.follow("id.properties"),
                    reference.follow("id.properties"),
                    "",
                    &mut dropped_props,
                );
            }
            if code == "OB" && ref_value.is_some()
                && let Some(pose) = value.follow("pose")
            {
                let ref_pose = ref_value.and_then(|rv| rv.follow("pose"));
                for pchan in pose.list("chanbase") {
                    let bname = pchan.string("name");
                    let ref_pchan = ref_pose.and_then(|rp| {
                        rp.list("chanbase")
                            .find(|c| c.string("name") == bname)
                    });
                    let mut esc = String::with_capacity(bname.len());
                    for ch in bname.chars() {
                        if ch == '\\' || ch == '"' {
                            esc.push('\\');
                        }
                        esc.push(ch);
                    }
                    let prefix = format!("pose.bones[\"{esc}\"]");
                    collect_reset_custom_props(
                        value,
                        pchan.follow("prop"),
                        ref_pchan.and_then(|c| c.follow("prop")),
                        &prefix,
                        &mut dropped_props,
                    );
                }
            }
            for prop_path in dropped_props {
                prop_losses.push((plural.to_string(), name.clone(), prop_path));
            }

            // 2. Stale override operations
            let mut stale = Vec::new();
            collect_stale_operations(code, value, over, &mut stale);
            for prop_path in stale {
                stale_losses.push((plural.to_string(), name.clone(), prop_path));
            }
        }
    }
    if !prop_losses.is_empty() {
        let total = prop_losses.len();
        let items: Vec<Json> = prop_losses
            .iter()
            .take(limit)
            .map(|(plural, name, prop)| {
                json!({
                    "type": plural_name_singular(plural),
                    "collection": plural,
                    "name": name,
                    "property": prop,
                })
            })
            .collect();
        out.insert(
            "override_properties".into(),
            json!({"total": total, "items": items}),
        );
    }
    if !stale_losses.is_empty() {
        let total = stale_losses.len();
        let items: Vec<Json> = stale_losses
            .iter()
            .take(limit)
            .map(|(plural, name, prop)| {
                json!({
                    "type": plural_name_singular(plural),
                    "collection": plural,
                    "name": name,
                    "property": prop,
                })
            })
            .collect();
        out.insert(
            "override_stale_operations".into(),
            json!({"total": total, "items": items}),
        );
    }

    let mut used_libraries: HashSet<u64> = HashSet::new();
    let mut codes = Vec::new();
    for block in file.blocks() {
        if block.code == *b"DATA" || block.code[2..] != [0, 0] {
            continue;
        }
        let code = [block.code[0], block.code[1]];
        if codes.contains(&code) {
            continue;
        }
        codes.push(code);
        let code = String::from_utf8_lossy(&code);
        for value in file.ids(&code) {
            let (lib, users) = if value.ty() == "ID" {
                (value.ptr("lib"), value.int("us"))
            } else if let Some(id) = value.field("id").filter(|id| id.ty() == "ID") {
                (id.ptr("lib"), id.int("us"))
            } else {
                continue;
            };
            if lib != 0 && (value.ty() == "ID" || users > 0) {
                used_libraries.insert(lib);
            }
        }
    }
    let mut missing_libraries = Vec::new();
    let mut total_missing = 0usize;
    for library in file.ids("LI") {
        if !used_libraries.contains(&library.old()) {
            continue;
        }
        let stored = if library.field("filepath").is_some() {
            library.string("filepath")
        } else {
            library.string("name")
        };
        let resolved = stored_library_path(document_path, stored);
        if resolved.is_empty() || library.ptr("packedfile") != 0 || Path::new(&resolved).exists() {
            continue;
        }
        total_missing += 1;
        if missing_libraries.len() < limit {
            let name = Path::new(&resolved)
                .file_name()
                .map(|name| name.to_string_lossy().into_owned())
                .unwrap_or_else(|| library.id_name().to_string());
            missing_libraries.push(json!({"name": name, "filepath": resolved}));
        }
    }
    if total_missing > 0 {
        out.insert(
            "missing_libraries".into(),
            json!({"total": total_missing, "items": missing_libraries}),
        );
    }

    Json::Object(out)
}

fn plural_name_singular(plural: &str) -> &'static str {
    match plural {
        "collections" => "Collection",
        "objects" => "Object",
        "meshes" => "Mesh",
        "materials" => "Material",
        "node_groups" => "NodeTree",
        "armatures" => "Armature",
        "actions" => "Action",
        "images" => "Image",
        "worlds" => "World",
        "texts" => "Text",
        "scenes" => "Scene",
        _ => "ID",
    }
}

#[derive(Clone, Copy)]
struct OverrideValue {
    path: &'static str,
    fields: &'static [&'static str],
    ty: i32,
}

const OBJECT_OVERRIDE_VALUES: &[OverrideValue] = &[
    OverrideValue { path: "location", fields: &["loc"], ty: 2 },
    OverrideValue { path: "rotation_euler", fields: &["rot"], ty: 2 },
    OverrideValue { path: "rotation_quaternion", fields: &["quat"], ty: 2 },
    OverrideValue { path: "rotation_axis_angle", fields: &["rotAngle", "rotAxis"], ty: 2 },
    OverrideValue { path: "rotation_mode", fields: &["rotmode"], ty: 4 },
    OverrideValue { path: "scale", fields: &["scale"], ty: 2 },
    OverrideValue { path: "delta_location", fields: &["dloc"], ty: 2 },
    OverrideValue { path: "delta_rotation_euler", fields: &["drot"], ty: 2 },
    OverrideValue { path: "delta_rotation_quaternion", fields: &["dquat"], ty: 2 },
    OverrideValue { path: "delta_scale", fields: &["dscale"], ty: 2 },
    OverrideValue { path: "pass_index", fields: &["index"], ty: 1 },
];
const MATERIAL_OVERRIDE_VALUES: &[OverrideValue] = &[
    OverrideValue { path: "roughness", fields: &["roughness"], ty: 2 },
    OverrideValue { path: "metallic", fields: &["metallic"], ty: 2 },
    OverrideValue { path: "diffuse_color", fields: &["r", "g", "b", "a"], ty: 2 },
];
const CAMERA_OVERRIDE_VALUES: &[OverrideValue] = &[
    OverrideValue { path: "lens", fields: &["lens"], ty: 2 },
    OverrideValue { path: "ortho_scale", fields: &["ortho_scale"], ty: 2 },
];
const LIGHT_OVERRIDE_VALUES: &[OverrideValue] = &[
    OverrideValue { path: "energy", fields: &["energy"], ty: 2 },
    OverrideValue { path: "color", fields: &["r", "g", "b"], ty: 2 },
];

pub(super) fn supports_override_value(ty: &str, path: &str) -> bool {
    matches!(path, "name" | "use_fake_user")
        || (ty == "Object" && matches!(path, "hide_viewport" | "hide_render"))
        || override_values(ty).iter().any(|field| field.path == path)
}

fn override_values(ty: &str) -> &'static [OverrideValue] {
    match ty {
        "Object" => OBJECT_OVERRIDE_VALUES,
        "Material" => MATERIAL_OVERRIDE_VALUES,
        "Camera" => CAMERA_OVERRIDE_VALUES,
        "Light" | "Lamp" => LIGHT_OVERRIDE_VALUES,
        _ => &[],
    }
}

fn editable_field(value: ba_blend::Value<'_>, field: &'static str) -> &'static str {
    if value.ty() == "Object" && field == "scale" && value.field(field).is_none() {
        "size"
    } else {
        field
    }
}

/// Full scalar fields with stored REPLACE operations already have the right
/// local value. A difference there alone does not warrant rebuilding the ID.
pub(super) fn scalar_override_ranges(value: ba_blend::Value<'_>) -> Vec<std::ops::Range<usize>> {
    let mut ranges = Vec::new();
    let fields = override_values(value.ty());
    for prop in value.follow("id.override_library").into_iter().flat_map(|over| over.list("properties")) {
        if let Some(entry) = fields.iter().find(|entry| entry.path == prop.string("rna_path"))
            && prop.list("operations").any(|op| {
                op.int("operation") == IDOVERRIDE_LIBRARY_OP_REPLACE
                    && op.int("subitem_local_index") < 0 && op.int("subitem_reference_index") < 0
            })
        {
            ranges.extend(entry.fields.iter().filter_map(|field| {
                let field = value.field(editable_field(value, field))?;
                Some(field.offset()..field.offset() + field.bytes().len())
            }));
        }
    }
    ranges.sort_unstable_by_key(|range| range.start);
    ranges
}

#[derive(Clone, Copy)]
struct OverrideOp {
    local: u64,
    reference: u64,
    collection: bool,
    /// An indexed replacement is a user edit, not an automatic ID match.
    index: Option<i64>,
}

fn add_override_property(
    e: &mut Edit<'_>, over: Key, rna_path: &str, ty: i32, relations: &[OverrideOp],
) -> Result<()> {
    let mut raw_path = rna_path.as_bytes().to_vec();
    raw_path.push(0);
    let path_block = e.raw(over.owner, &raw_path)?;
    let prop = e.add(over.owner, "IDOverrideLibraryProperty", 1)?;
    e.ptr(prop, "rna_path", path_block.old)?;
    e.int(prop, "rna_prop_type", i64::from(ty))?;
    let mut relation_iter = relations.iter().map(Some).peekable();
    let scalar = relation_iter.peek().is_none();
    for relation in relation_iter.chain(scalar.then_some(None)) {
        let op = e.add(over.owner, "IDOverrideLibraryPropertyOperation", 1)?;
        e.int(op, "operation", IDOVERRIDE_LIBRARY_OP_REPLACE)?;
        let index = relation.and_then(|relation| relation.index).unwrap_or(-1);
        e.int(op, "subitem_reference_index", index)?;
        e.int(op, "subitem_local_index", index)?;
        if let Some(relation) = relation {
            let flag = if relation.index.is_none() { LIBOVERRIDE_OP_FLAG_IDPOINTER_MATCH_REFERENCE } else { 0 }
                | if relation.collection { LIBOVERRIDE_OP_FLAG_IDPOINTER_ITEM_USE_ID } else { 0 };
            e.int(op, "flag", flag)?;
            if relation.collection {
                for (role, address) in [("reference", relation.reference), ("local", relation.local)] {
                    if address == 0 { continue; }
                    let name = e.value(Key::id(address))?.id_name();
                    let mut text = name.as_bytes().to_vec();
                    text.push(0);
                    let name = e.raw(over.owner, &text)?;
                    e.ptr(op, &format!("subitem_{role}_name"), name.old())?;
                    e.ptr(op, &format!("subitem_{role}_id"), address)?;
                }
            }
        }
        e.push(prop, "operations", op)?;
    }
    e.push(over, "properties", prop)
}

impl NativeEngine {
    pub(super) fn restore_override_values_on_open(&mut self) -> Result<()> {
        let file = self.document();
        if file.ids("LI").next().is_none() {
            return Ok(());
        }
        let copies = duplicate_overrides(file);
        let mut slots = Vec::new();
        let mut props = Vec::new();
        let path = self.file_path();
        let libraries = ba_blend::library::resolve_file_libraries(file, Path::new(&path));
        for &(code, _) in LINKABLE {
            for id in file.ids(code) {
                let Some(over) = id.follow("id.override_library") else { continue };
                let Some(reference) = resolve_reference_in_libraries(&libraries, over.ptr("reference"))
                    .or_else(|| over.follow("reference").filter(|r| r.ty() == id.ty()))
                else { continue };
                if id.ptr("id.lib") != 0 || copies.iter().any(|&(old, _, _)| old == id.old()) {
                    continue;
                }
                let handle = self.handle(Key::id(id.old()))?;
                if code == "OB" {
                    let mut stale = Vec::new();
                    collect_stale_operations(code, id, over, &mut stale);
                    slots.extend(stale.iter().filter_map(|path| {
                        let i = path.strip_prefix("material_slots[")?.strip_suffix("].material")?.parse::<usize>().ok()?;
                        Some((handle, i))
                    }));
                }
                let (local, original) = (id.follow("id.properties"), reference.follow("id.properties"));
                let mut dropped = Vec::new();
                collect_reset_custom_props(id, local, original, "", &mut dropped);
                for path in dropped {
                    let name: String = serde_json::from_str(&path[1..path.len() - 1])
                        .map_err(|e| ShimError::invalid(e.to_string()))?;
                    let value = original.and_then(|g| g.list("data.group").find(|p| p.string("name") == name))
                        .map(|p| super::custom::prop_to_json(p, 0)).transpose()?;
                    props.push((handle, name, value));
                }
            }
        }
        if copies.is_empty() && slots.is_empty() && props.is_empty() {
            return Ok(());
        }
        self.transaction(|engine| {
            if !copies.is_empty() {
                let replacements = copies.iter().map(|&(old, kept, _)| (old, kept)).collect();
                if let Some(file) = linker::remap_local_document(engine.document(), &replacements, false)? {
                    engine.replace_blend(file, None)?;
                }
                for (old, _, _) in copies {
                    engine.remove(engine.handle(Key::id(old))?)?;
                }
            }
            for (handle, index) in slots {
                engine.set_material_slot(handle, index, None)?;
            }
            for (handle, name, value) in props {
                if let Some(value) = value {
                    engine.idprop_set(handle, &name, value)?;
                } else {
                    engine.idprop_remove(handle, &name)?;
                }
            }
            Ok(())
        })
    }

    /// Write a sealed linked scene without duplicating loaded library data.
    /// Preserve unsaved override edits when the worker resolves the references.
    pub fn write_linked_scene(&self, out: impl std::io::Write) -> Result<()> {
        let file = self.document_for_save()?;
        if LINKABLE.iter().any(|&(code, _)| {
            file.ids(code).any(|id| id.ptr("id.override_library") != 0)
        }) {
            let mut staged = self.preview_candidate();
            staged.record_override_operations(false)?;
            let file = staged.document_for_save()?;
            ba_blend::linked::write_library_references(file, out, Compression::Raw)?;
        } else {
            ba_blend::linked::write_library_references(file, out, Compression::Raw)?;
        }
        Ok(())
    }

    /// Synthesize `IDOverrideLibraryProperty` diff operations for local library overrides
    /// whose fields or overridable custom properties differ from their linked reference
    /// (`BKE_lib_override_library_main_operations_create` parity on save).
    pub fn synthesize_override_operations(&mut self) -> Result<usize> {
        self.record_override_operations(true)
    }

    pub fn record_override_operations(&mut self, read_external: bool) -> Result<usize> {
        let mut to_add = Vec::new();
        {
            let file = self.document();
            if file.ids("LI").next().is_none() {
                return Ok(0);
            }
            let doc_path = self.file_path();
            let path = if doc_path.is_empty() { Path::new(".") } else { Path::new(&doc_path) };
            let resolved_libs = read_external
                .then(|| ba_blend::library::resolve_file_libraries(file, path)).flatten();

            for code in LINKABLE.iter().map(|&(code, _)| code) {
                for value in file.ids(code) {
                    if value.ptr("id.lib") != 0 {
                        continue;
                    }
                    let Some(over) = value.follow("id.override_library") else {
                        continue;
                    };
                    let ref_old = over.ptr("reference");
                    if ref_old == 0 {
                        continue;
                    }
                    let Some(ref_val) = file.get(ref_old).filter(|v| v.ty() == value.ty())
                        .or_else(|| resolve_reference_in_libraries(&resolved_libs, ref_old))
                    else { continue };
                    let existing: HashSet<String> = over
                        .list("properties")
                        .map(|p| p.string("rna_path").to_owned())
                        .collect();
                    let mut missing_paths = Vec::new();
                    for entry in override_values(value.ty()) {
                        if !existing.contains(entry.path) && entry.fields.iter().any(|&field| {
                            match (value.field(editable_field(value, field)), ref_val.field(editable_field(ref_val, field))) {
                                (Some(a), Some(b)) => a.bytes() != b.bytes(),
                                _ => false,
                            }
                        }) {
                            missing_paths.push((entry.path.to_owned(), entry.ty, Vec::new()));
                        }
                    }
                    if code == "OB" {
                        let vf = if value.field("visibility_flag").is_some() { "visibility_flag" } else { "restrictflag" };
                        for (path, mask) in [("hide_viewport", 1), ("hide_render", 4)] {
                            if !existing.contains(path) && (value.int(vf) ^ ref_val.int(vf)) & mask != 0 {
                                missing_paths.push((path.into(), 0, Vec::new()));
                            }
                        }
                    }
                    if file.get(ref_old).is_some_and(|v| v.ty() == value.ty()) && over.int("flag") & 1 == 0 {
                        let relation = |destination: u64, reference: u64, collection: bool| {
                            if reference == 0 || destination == reference {
                                return None;
                            }
                            let target = file.get(destination)?;
                            let original = target.follow("id.override_library")?;
                            (original.ptr("reference") == reference).then_some(OverrideOp {
                                local: destination, reference, collection, index: None,
                            })
                        };
                        match code {
                            "OB" => {
                                for path in ["parent", "data"] {
                                    let local = value.ptr(path);
                                    let reference = ref_val.ptr(path);
                                    if !existing.contains(path) && local != reference {
                                        let ops = relation(local, reference, false).into_iter().collect();
                                        missing_paths.push((path.into(), 5, ops));
                                    }
                                }
                                let local_slots = super::shader_slots::object_materials_value(file, value);
                                let ref_slots = super::shader_slots::object_materials_value(file, ref_val);
                                for (i, (&local, &reference)) in local_slots.iter().zip(&ref_slots).enumerate() {
                                    let bit = |object: ba_blend::Value<'_>| {
                                        object.data("matbits").and_then(|bits| bits.get(i))
                                            .is_some_and(|&bit| bit != 0)
                                    };
                                    let link = format!("material_slots[{i}].link");
                                    if bit(value) != bit(ref_val) && !existing.contains(&link) {
                                        missing_paths.push((link, 4, Vec::new()));
                                    }
                                    let path = format!("material_slots[{i}].material");
                                    if local != reference && !existing.contains(&path) {
                                        missing_paths.push((path, 5, relation(local, reference, false).into_iter().collect()));
                                    }
                                }
                                let active = |object: ba_blend::Value<'_>, slots: &[u64]| {
                                    usize::try_from(object.int("actcol") - 1).ok()
                                        .and_then(|i| slots.get(i)).copied().unwrap_or(0)
                                };
                                let local = active(value, &local_slots);
                                let reference = active(ref_val, &ref_slots);
                                if local != reference && !existing.contains("active_material") {
                                    missing_paths.push(("active_material".into(), 5, relation(local, reference, false).into_iter().collect()));
                                }
                                for modifier in value.list("modifiers") {
                                    let name = modifier.string("modifier.name");
                                    let Some(original) = ref_val.list("modifiers")
                                        .find(|m| m.string("modifier.name") == name)
                                    else { continue };
                                    let local = modifier.ptr("object");
                                    let reference = original.ptr("object");
                                    if local != reference {
                                        let path = format!("modifiers{}.object", idprop_rna_path(name));
                                        if !existing.contains(&path) {
                                            missing_paths.push((path, 5, relation(local, reference, false).into_iter().collect()));
                                        }
                                    }
                                }
                            }
                            "ME" | "CU" | "MB" if !existing.contains("materials") => {
                                let ops = value.pointers("mat").zip(ref_val.pointers("mat")).enumerate()
                                    .filter_map(|(i, (local, reference))| {
                                        if local == reference { return None; }
                                        relation(local, reference, true).or_else(|| {
                                            Some(OverrideOp { local, reference, collection: true, index: Some(i as i64) })
                                        })
                                    })
                                    .collect::<Vec<_>>();
                                if !ops.is_empty() {
                                    missing_paths.push(("materials".into(), PROP_COLLECTION as i32, ops));
                                }
                            }
                            "GR" => for (path, list, field) in [("objects", "gobject", "ob"), ("children", "children", "collection")] {
                                if existing.contains(path) {
                                    continue;
                                }
                                let ops = value.list(list).zip(ref_val.list(list))
                                    .filter_map(|(a, b)| relation(a.ptr(field), b.ptr(field), true))
                                    .collect::<Vec<_>>();
                                if !ops.is_empty() {
                                    missing_paths.push((path.into(), 6, ops));
                                }
                            },
                            _ => {}
                        }
                    }
                    // Overridable custom properties that differ from reference
                    if let (Some(local_grp), Some(ref_grp)) = (
                        value.follow("id.properties"),
                        ref_val.follow("id.properties"),
                    ) {
                        for prop in local_grp.list("data.group") {
                            let pname = prop.string("name");
                            if pname.is_empty() || pname == "_RNA_UI" {
                                continue;
                            }
                            if prop.int("flag") & IDP_FLAG_OVERRIDABLE_LIBRARY == 0 {
                                continue;
                            }
                            if let Some(rp) = ref_grp
                                .list("data.group")
                                .find(|rp| rp.string("name") == pname)
                                && !idprop_equals(prop, rp)
                            {
                                let path = idprop_rna_path(pname);
                                if !existing.contains(&path) {
                                    let ty = match prop.int("type") {
                                        0 => 3, // IDP_STRING
                                        1 => 1, // IDP_INT
                                        2 | 8 => 2, // IDP_FLOAT / IDP_DOUBLE
                                        5 => if prop.int("subtype") == 1 { 1 } else { 2 },
                                        10 => 0, // IDP_BOOLEAN
                                        _ => continue,
                                    };
                                    missing_paths.push((path, ty, Vec::new()));
                                }
                            }
                        }
                    }
                    if !missing_paths.is_empty() {
                        to_add.push((value.old(), over.old(), missing_paths));
                    }
                }
            }
        }
        if to_add.is_empty() {
            return Ok(0);
        }
        let total: usize = to_add.iter().map(|(_, _, p)| p.len()).sum();
        self.edit(move |e| {
            if e.file.dna().find("IDOverrideLibraryProperty").is_none()
                || e.file
                    .dna()
                    .find("IDOverrideLibraryPropertyOperation")
                    .is_none()
            {
                return Err(ShimError::unsupported("the file's SDNA cannot store override property operations"));
            }
            for (owner, over_old, paths) in to_add {
                let over_key = Key::data(owner, over_old);
                for (rna_path, ty, relations) in paths {
                    add_override_property(e, over_key, &rna_path, ty, &relations)?;
                }
            }
            Ok(())
        })?;
        Ok(total)
    }

    pub fn library_json(&mut self, op: &str, payload: &str) -> Result<String> {
        self.library_json_with_projection(op, payload, read_library, |path| {
            if !std::fs::metadata(path)?.is_file() {
                return Err(ba_blend::Error::Invalid("library must be a regular file"));
            }
            Ok(Some(File::open(path)?))
        })
    }

    pub fn library_json_with_reader(
        &mut self, op: &str, payload: &str,
        read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<String> {
        self.library_json_with_projection(op, payload, read, |_| Ok(None))
    }

    pub fn library_json_with_projection(
        &mut self, op: &str, payload: &str,
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
        mut open: impl FnMut(&str) -> ba_blend::Result<Option<File>>,
    ) -> Result<String> {
        let payload = payload_object(payload)?;
        match op {
            "list" => list_library(self, &payload, &mut read, &mut |path, selection| {
                open(path)?.map_or(Ok(None), |file| project_library_file(file, selection, None))
            }),
            "previews" => library_previews(self, &payload, &mut read),
            "load" => {
                let reads = RefCell::new(LibraryReads::default());
                let before = self.document().clone_shared();
                let loaded = load_library(self, &payload, &mut |path| {
                    read(path).map(|bytes| reads.borrow_mut().capture(path, bytes))
                }, &mut |path, selection| {
                    open(path)?.map_or(Ok(None), |file| {
                        project_library_file(file, selection, Some((&mut reads.borrow_mut(), path)))
                    })
                })?;
                self.record_library_merge(&before, reads.into_inner());
                Ok(loaded)
            }
            "reopen_losses" => {
                let limit = payload.get("limit").and_then(Json::as_u64).unwrap_or(3) as usize;
                Ok(reopen_losses(self.document(), &self.file_path(), limit).to_string())
            }
            other => Err(ShimError::invalid(format!("Unknown library op: {other}"))),
        }
    }
}

impl NativeEngine {
    pub(super) fn rebase_id_path(&self, path: String, source: Record<'_>, target: u64) -> Result<String> {
        if path.is_empty() {
            return Ok(path);
        }
        let document = self.file_path();
        let id_base = |id: Record<'_>| -> Result<String> {
            let library = id.ptr("id.lib");
            if library == 0 {
                Ok(document.clone())
            } else {
                self.library_path(self.handle(Key::id(library))?)
            }
        };
        let source_base = id_base(source)?;
        let path = if let Some(tail) = path.strip_prefix("//") {
            if source_base.is_empty() {
                lexical_normalize(tail.trim_start_matches('/').into())
            } else {
                absolute_path(&source_base, &path)
            }
        } else {
            lexical_normalize(path.into())
        };
        let target_base = self.document().get(target)
            .map(id_base).transpose()?.unwrap_or(document);
        Ok(if !target_base.is_empty() && Path::new(&path).is_absolute() {
            storage_path(&target_base, &path, true)
        } else {
            path
        })
    }

    /// Proof for every external Library ID currently naming this source.
    pub fn loaded_library(&self, path: &Path) -> Option<&LibraryRead> {
        let file = self.document();
        let document = self.doc.path.to_string_lossy();
        let mut proof = None;
        for library in file.libraries().filter(|library| library.packed.is_none() && library.archive_parent == 0) {
            if library_source_path(file, &document, &library) != path {
                continue;
            }
            let read = self.loaded_library_at(library.old, path)?;
            if proof.is_some_and(|previous| previous != read) {
                return None;
            }
            proof = Some(read);
        }
        proof
    }

    /// Look up a receipt for an already-resolved Library ID and source path.
    pub fn loaded_library_at(&self, id: u64, path: &Path) -> Option<&LibraryRead> {
        let (origin, read) = self.doc.library_reads.get(&id)?;
        (origin == path).then_some(read)
    }

    /// Restore content receipts authenticated by a parked session's exact scene.
    pub fn restore_library_receipts(&mut self, mut get: impl FnMut(&Path) -> Option<blake3::Hash>) {
        self.doc.library_reads = bind_library_reads(self.document(), &self.doc.path, |_| true, |path| {
            get(path).map(LibraryRead::from_parked_hash)
        });
    }

    fn record_library_merge(&mut self, before: &Blend<'_>, reads: LibraryReads) {
        // An ordinary link does not refresh already-materialized IDs; only reload does.
        let new = reads.bind(self.document(), &self.doc.path, |old| before.get(old).is_none());
        self.doc.library_reads.extend(new);
    }

    pub fn library_id(&self, address: &str) -> Result<Handle> {
        let address = address.parse().map_err(|_| ShimError::invalid("invalid library ID address"))?;
        self.handle(Key::id(address))
    }

    pub fn library_path(&self, library: Handle) -> Result<String> {
        let v = self.value(library)?;
        if v.ty() != "Library" {
            return Err(ShimError::value("expected a Library"));
        }
        let field = if v.field("filepath").is_some() { "filepath" } else { "name" };
        Ok(stored_library_path(&self.file_path(), v.string(field)))
    }

    pub fn library_refresh_renamed_asset(
        &mut self, kind: Kind, original: &str, renamed: &str, source: &str, dest: &str,
    ) -> Result<()> {
        let main = self.file_path();
        let field = if self.document().dna().find("Library").is_some_and(|idx| self.document().dna().field(idx, "filepath").is_some()) {
            "filepath"
        } else { "name" };
        let libraries: Vec<_> = self.document().ids("LI")
            .filter(|v| stored_library_path(&main, v.string(field)) == source)
            .map(|v| (v.old(), v.string(field).starts_with("//"))).collect();
        if libraries.is_empty() { return Ok(()); }
        let code = kind.code();
        let raw_name = format!("{code}{original}");
        let new_name = format!("{code}{renamed}");
        self.edit(|edit| {
            for (address, relative) in libraries {
                let key = Key::id(address);
                if dest != source { edit.string(key, field, &storage_path(&main, dest, relative))?; }
                let file = edit.file;
                for id in file.ids(code).chain(file.ids("ID")) {
                    let (lib, name) = if id.ty() == "ID" { ("lib", "name") } else { ("id.lib", "id.name") };
                    if id.ptr(lib) == address && id.string(name) == raw_name {
                        edit.string(Key::id(id.old()), name, &new_name)?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn library_reload(
        &mut self, library: Handle, mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<()> {
        let path = self.library_path(library)?;
        let mut reads = LibraryReads::default();
        let bytes = reads.capture(&path, read(&path)?);
        let source = parse_library(&bytes, &path)?;
        let record = self.document().libraries().find(|l| l.old == library.old())
            .ok_or_else(|| ShimError::removed("library no longer exists"))?;
        if record.flag != 0 {
            return Err(ShimError::unsupported("cannot reload a virtual library"));
        }
        let document = self.file_path();
        let base = if document.is_empty() { absolute_path("", "untitled.blend") } else { document };
        self.transaction(|engine| {
            engine.record_override_operations(false)?;
            let output = linker::reload_document(engine.document(), &source, &base, &record,
                &path, |path| read(path).map(|bytes| reads.capture(path, bytes))
                    .map_err(|e| std::io::Error::other(e.message).into()))?;
            let before = engine.document().clone_shared();
            engine.replace_blend(output, None)?;
            if record.packed.is_some() {
                engine.library_set_packed(library, Some(&bytes))?;
            }
            engine.resync_library_overrides(&HashSet::from([library.old()]))?;
            let key = Path::new(&path);
            if record.packed.is_none() && let Some((key, read)) = reads.0.remove_entry(key) {
                engine.doc.library_reads.insert(library.old(), (key, read));
            }
            engine.record_library_merge(&before, reads);
            Ok(())
        })
    }

    pub fn outliner_remove_library(&mut self, library: Handle) -> Result<()> {
        if self.kind(library)? != Kind::Library { return Err(ShimError::value("expected a Library")); }
        let ids = self.document().linked_ids_from(library.old()).map(|item| item.old).collect::<Vec<_>>();
        self.transaction(|engine| {
            for address in ids {
                if let Ok(id) = engine.handle(Key::id(address)) {
                    engine.outliner_delete_id(id)?;
                }
            }
            engine.remove_unlinking(library)?;
            Ok(())
        })
    }

    pub fn library_find_session_uid(&self, uid: u64, code: Option<&str>) -> Option<Handle> {
        let handle = self.id_session_handle(uid)?;
        self.value(handle).ok()?;
        let block = self.document().id_block_meta(handle.old())?;
        let matches = |code: &str| {
            let mut expected = [0; 4];
            let Some(prefix) = expected.get_mut(..code.len()) else { return false; };
            prefix.copy_from_slice(code.as_bytes());
            block.code == expected
        };
        code.map_or_else(|| LINKABLE.iter().any(|(code, _)| matches(code)), matches).then_some(handle)
    }

    pub fn library_linked_can_relocate(&self, id: Handle) -> bool {
        self.document().linked_ids().any(|linked| linked.old == id.old())
            && !self.document().id_referrers().of(id.old()).iter().any(|hit| {
                self.document().get(hit.owner).is_some_and(|v| v.ptr("id.lib") != 0 || v.ptr("lib") != 0)
            })
    }

    fn library_relocate_sources(
        &mut self,
        mut requests: Vec<(u64, String, String)>,
        paths: &[String],
        relative: bool,
        read: &mut dyn FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<usize> {
        let document = self.file_path();
        let base = if document.is_empty() { absolute_path("", "untitled.blend") } else { document.clone() };
        let mut replacements = HashMap::new();
        for raw in paths {
            if requests.is_empty() { break; }
            let path = absolute_path(&document, raw);
            if path == absolute_path("", &base) { return Err(ShimError::value("Cannot relocate library to current blend file")); }
            let mut reads = LibraryReads::default();
            let bytes = read(&path)?;
            let source = parse_library(&bytes, &path)?;
            let mut matched = Vec::new();
            requests.retain(|(old, code, name)| {
                if let Some(id) = source.find_id(code, name).filter(|v| v.ptr("id.lib") == 0 && v.ty() != "ID") {
                    matched.push((*old, id.old()));
                    false
                } else { true }
            });
            if matched.is_empty() { continue; }
            let roots = matched.iter().map(|(_, id)| *id).collect::<Vec<_>>();
            let stored = storage_path(&document, &path, relative);
            let (file, result) = linker::merge_document(self.document(), &source, &path, &stored, &roots,
                linker::Mode::Link, Some(&base), |p| read(p).map(|bytes| reads.capture(p, bytes))
                    .map_err(|e| std::io::Error::other(e.message).into()))?;
            reads.capture(&path, bytes);
            let before = self.document().clone_shared();
            self.replace_blend(file, None)?;
            self.record_library_merge(&before, reads);
            for ((old, _), new) in matched.into_iter().zip(result) {
                if old != new { replacements.insert(old, new); }
            }
        }
        if replacements.is_empty() { return Ok(0); }
        self.record_override_operations(false)?;
        if let Some(file) = linker::remap_local_document(self.document(), &replacements, true)? {
            self.replace_blend(file, None)?;
        }
        let libraries = replacements.values().filter_map(|&id| self.document().get(id))
            .map(|id| id.ptr("id.lib")).filter(|&old| old != 0).collect();
        self.resync_library_overrides(&libraries)?;
        let unused: Vec<_> = replacements.keys().copied().filter(|&old| {
            let users = self.doc.users_cache.all(self.document());
            users.get(&old).copied().unwrap_or(0) == 0
                && !self.document().id_referrers().of(old).iter().any(|hit| {
                    self.document().get(hit.owner).is_some_and(|v| v.ptr("id.lib") != 0 || v.ptr("lib") != 0)
                })
        }).collect();
        self.edit(|edit| {
            for id in unused { edit.delete(Key::id(id))?; }
            Ok(())
        })?;
        Ok(replacements.len())
    }

    pub fn library_relocate(
        &mut self, library: Handle, paths: &[String], relative: bool, mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<usize> {
        let old_path = self.library_path(library)?;
        if paths.first().is_some_and(|path| absolute_path(&self.file_path(), path) == old_path) {
            self.library_reload(library, read)?;
            return Ok(1);
        }
        let requests = self.document().linked_ids_from(library.old())
            .filter(|id| id.code != "KE").map(|id| (id.old, id.code, id.name)).collect();
        self.transaction(|engine| {
            let changed = engine.library_relocate_sources(requests, paths, relative, &mut read)?;
            if changed != 0 && engine.document().linked_ids_from(library.old()).next().is_none() {
                engine.remove_unlinking(library)?;
            }
            Ok(changed)
        })
    }

    pub fn library_relocate_id(
        &mut self, id: Handle, code: &str, name: &str, path: &str, relative: bool,
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<bool> {
        let old = self.document().linked_ids().find(|row| row.old == id.old())
            .ok_or_else(|| ShimError::value("No valid existing linked ID given to relocate"))?;
        if old.code != code { return Err(ShimError::value("Replacement ID has a different type")); }
        if old.name == name && self.library_path(self.handle(Key::id(old.library))?)? == absolute_path(&self.file_path(), path) {
            return Err(ShimError::value("Selected ID is the same as the relocated ID, use Reload instead"));
        }
        self.transaction(|engine| {
            engine.library_relocate_sources(vec![(id.old(), code.to_owned(), name.to_owned())],
                &[path.to_owned()], relative, &mut read).map(|count| count != 0)
        })
    }

    pub fn library_set_path(&mut self, library: Handle, absolute: &str) -> Result<()> {
        let record = self.value(library)?;
        if record.ty() != "Library" {
            return Err(ShimError::value("expected a Library"));
        }
        let field = if record.field("filepath").is_some() { "filepath" } else { "name" };
        let stored = storage_path(&self.file_path(), absolute, record.string(field).starts_with("//"));
        self.edit(|e| e.string(Key::id(library.old()), field, &stored))
    }

    pub fn library_set_packed(&mut self, library: Handle, bytes: Option<&[u8]>) -> Result<()> {
        let record = self.value(library)?;
        if record.ty() != "Library" {
            return Err(ShimError::value("expected a Library"));
        }
        if let Some(bytes) = bytes {
            Blend::parse(bytes)?;
        }
        let old = record.follow("packedfile");
        let old_addresses = old.map(|p| (p.old(), p.ptr("data")));
        if bytes.is_none() && old_addresses.is_none() {
            return Ok(());
        }
        self.edit(|edit| {
            let packed = if let Some(bytes) = bytes {
                let block = edit.add(library.old(), "PackedFile", 1)?;
                let data = edit.raw(library.old(), bytes)?;
                edit.int(block, "size", i64::from(i32::try_from(bytes.len())
                    .map_err(|_| ShimError::range("packed library exceeds Blender's size limit"))?))?;
                edit.ptr(block, "data", data.old())?;
                block.old()
            } else {
                0
            };
            edit.ptr(Key::id(library.old()), "packedfile", packed)?;
            if let Some((old, data)) = old_addresses {
                edit.delete(Key::data(library.old(), old))?;
                if data != 0 {
                    edit.delete(Key::data(library.old(), data))?;
                }
            }
            Ok(())
        })
    }

    pub fn library_override_property_status(&self,id:Handle,path:&str,index:i32)->Result<(bool,bool)> {
        let raw=self.value(id)?;
        let Some(over)=raw.follow("id.override_library").filter(|v|raw.ptr("id.lib")==0&&v.ptr("reference")!=0) else {
            return Ok((false,false));
        };
        let overrideable=over.int("flag")&2==0
            && (self.operator_path_is_pointer(id,path)||self.operator_path_get(id,path).is_ok());
        let overridden=over.list("properties").find(|p|p.string("rna_path")==path).is_some_and(|prop|
            prop.list("operations").any(|op|{
                let at=op.int("subitem_local_index");
                at<0||index<0||at==i64::from(index)
            }));
        Ok((overrideable,overridden))
    }

    pub fn library_override_edit_property(&mut self,id:Handle,path:&str,index:i32,add:bool)->Result<bool> {
        let (can_add,can_remove)=self.library_override_property_status(id,path,index)?;
        if add&&!can_add||!add&&!can_remove {return Ok(false);}
        self.writable(id)?;
        let over=self.value(id)?.follow("id.override_library").ok_or_else(||ShimError::missing("library override"))?;
        let over_key=Key::data(id.old(),over.old());
        let prop=over.list("properties").find(|p|p.string("rna_path")==path);
        if add {
            let local=if self.operator_path_is_pointer(id,path) {None}else{Some(self.operator_path_get(id,path)?)};
            let index=if let Some(v)=&local {
                if let Some(a)=v.as_array() {
                    if index>=0&&index as usize>=a.len() {return Err(ShimError::range("override component index"));}
                    index
                }else{-1}
            }else{-1};
            let leaf=local.as_ref().and_then(|v|v.as_array().and_then(|a|a.first()).or(Some(v)));
            let ty=match leaf {
                None=>5,
                Some(Json::Bool(_))=>0,
                Some(Json::Number(n)) if n.is_f64()=>2,
                Some(Json::Number(_))=>1,
                Some(Json::String(_)) if self.operator_path_enum(id,path).is_ok()=>4,
                Some(Json::String(_))=>3,
                _=>return Err(ShimError::unsupported("overriding this property type")),
            };
            let prop_key=prop.map(|p|Key::data(id.old(),p.old()));
            let existing=prop.and_then(|p|p.list("operations").find(|op|op.int("subitem_local_index")==i64::from(index)))
                .map(|v|Key::data(id.old(),v.old()));
            self.edit(|edit| {
                let prop=if let Some(key)=prop_key {key}else{
                    let raw=edit.raw(id.old(),&[path.as_bytes(),&[0]].concat())?;
                    let key=edit.add(id.old(),"IDOverrideLibraryProperty",1)?;
                    edit.ptr(key,"rna_path",raw.old)?;
                    edit.int(key,"rna_prop_type",ty)?;
                    edit.push(over_key,"properties",key)?;
                    key
                };
                let op=if let Some(key)=existing {key}else{
                    let key=edit.add(id.old(),"IDOverrideLibraryPropertyOperation",1)?;
                    edit.int(key,"subitem_reference_index",i64::from(index))?;
                    edit.int(key,"subitem_local_index",i64::from(index))?;
                    edit.push(prop,"operations",key)?;
                    key
                };
                edit.int(op,"operation",IDOVERRIDE_LIBRARY_OP_REPLACE)
            })?;
            return Ok(true);
        }
        let prop=prop.ok_or_else(||ShimError::missing("override property"))?;
        let item=self.handle(Key::data(id.old(),prop.old()))?;
        if index<0 {return self.outliner_override_remove(id,item,None);}
        let exact=prop.list("operations").find(|op|op.int("subitem_local_index")==i64::from(index));
        if let Some(op)=exact {
            let operation=self.handle(Key::data(id.old(),op.old()))?;
            return self.outliner_override_remove(id,item,Some(operation));
        }
        let generic=prop.list("operations").find(|op|op.int("subitem_local_index")<0)
            .ok_or_else(||ShimError::missing("override operation"))?;
        let operation=generic.int("operation");
        let flag=generic.int("flag");
        let reference=self.handle(Key::id(over.ptr("reference")))?;
        let expected=self.operator_path_get(reference,path)?;
        let Some(component)=expected.as_array().and_then(|a|a.get(index as usize)) else {
            return self.outliner_override_remove(id,item,None);
        };
        let mut value=self.operator_path_get(id,path)?;
        let Some(array)=value.as_array_mut() else {return Ok(false);};
        if index as usize>=array.len() {return Err(ShimError::range("override component index"));}
        array[index as usize]=component.clone();
        let len=array.len();
        let old=Key::data(id.old(),generic.old());
        self.operator_path_set(id,path,value)?;
        self.edit(|edit| {
            edit.unlink(item.key,"operations",old)?;
            for field in ["subitem_reference_name","subitem_local_name","label","tooltip"] {
                let ptr=edit.value(old)?.ptr(field);
                if ptr!=0 {edit.delete(Key::data(id.old(),ptr))?;}
            }
            edit.delete(old)?;
            for i in (0..len).filter(|&i|i!=index as usize) {
                let new=edit.add(id.old(),"IDOverrideLibraryPropertyOperation",1)?;
                edit.int(new,"operation",operation)?;
                edit.int(new,"flag",flag)?;
                edit.int(new,"subitem_reference_index",i as i64)?;
                edit.int(new,"subitem_local_index",i as i64)?;
                edit.push(item.key,"operations",new)?;
            }
            Ok(())
        })?;
        if self.value(item)?.ptr("operations.first")==0 {
            let override_handle=self.handle(over_key)?;
            self.library_override_remove_property(override_handle,item)?;
        }
        Ok(true)
    }

    pub fn library_override_remove_property(&mut self, over: Handle, item: Handle) -> Result<()> {
        self.writable(over)?;
        let record = self.value(over)?;
        let value = self.value(item)?;
        if record.ty() != "IDOverrideLibrary" || value.ty() != "IDOverrideLibraryProperty"
            || item.owner() != over.owner()
            || !record.list("properties").any(|prop| prop.old() == item.old())
        {
            return Err(ShimError::value("expected a property of this library override"));
        }
        let mut owned = vec![value.ptr("rna_path")];
        for op in value.list("operations") {
            owned.extend([op.old(), op.ptr("subitem_reference_name"), op.ptr("subitem_local_name")]);
        }
        self.edit(|e| {
            e.unlink(over.key, "properties", item.key)?;
            for old in owned.into_iter().filter(|&old| old != 0) {
                e.delete(Key::data(item.owner(), old))?;
            }
            e.delete(item.key)
        })
    }

    pub fn outliner_override_for_reference(&self, source: Handle) -> Option<Handle> {
        let kind = self.kind(source).ok()?;
        self.document().ids(kind.code()).find(|id| id.ptr("id.lib") == 0
            && id.follow("id.override_library").is_some_and(|ov| ov.ptr("reference") == source.old()))
            .and_then(|id| self.handle(Key::id(id.old())).ok())
    }

    pub fn outliner_override_remove(&mut self, id: Handle, item: Handle, operation: Option<Handle>) -> Result<bool> {
        let Some(over) = self.value(id)?.follow("id.override_library") else { return Ok(false); };
        let Ok(prop) = self.value(item) else { return Ok(false); };
        let path = prop.string("rna_path").to_owned();
        let reference = self.handle(Key::id(over.ptr("reference")))?;
        let over = self.handle(Key::data(id.old(), over.old()))?;
        let index = if let Some(operation) = operation {
            let op = self.value(operation)?;
            if matches!(op.int("operation"), 201 | 202) { return Ok(false); }
            op.int("subitem_reference_index")
        } else { -1 };
        if prop.int("rna_prop_type") == 5 {
            let target = self.operator_path_pointer(reference, &path)?;
            self.outliner_override_rebind(id, &path, target)?;
        } else {
            let mut value = self.operator_path_get(reference, &path)?;
            if index >= 0 && let Some(member) = value.as_array_mut().and_then(|values| values.get_mut(index as usize)) {
                let mut local = self.operator_path_get(id, &path)?;
                if let Some(local) = local.as_array_mut().and_then(|values| values.get_mut(index as usize)) {
                    std::mem::swap(local, member);
                }
                value = local;
            }
            self.operator_path_set(id, &path, value)?;
        }
        if let Some(op) = operation && self.value(item)?.list("operations").count() > 1 {
            let v = self.value(op)?;
            let owned = ["subitem_reference_name", "subitem_local_name", "label", "tooltip"].map(|field| v.ptr(field));
            self.edit(|e| {
                e.unlink(item.key, "operations", op.key)?;
                for old in owned.into_iter().filter(|&old| old != 0) { e.delete(Key::data(id.old(), old))?; }
                e.delete(op.key)
            })?;
        } else {
            self.library_override_remove_property(over, item)?;
        }
        Ok(true)
    }

    pub fn library_override_editable(&mut self, local: Handle) -> Result<()> {
        self.writable(local)?;
        let record = self.value(local)?.follow("id.override_library")
            .ok_or_else(|| ShimError::value("expected a local library override"))?;
        let key = Key::data(local.old(), record.old());
        let flag = record.int("flag") & !2;
        self.edit(|e| e.int(key, "flag", flag))
    }

    /// Copy linked datablocks into Blender 5.3 ID archives. `path` and all delegated
    /// dependency paths are absolute; the returned handles follow `roots` order.
    pub fn load_packed_ids(
        &mut self, source: &Blend<'_>, path: &str, roots: &[u64],
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Vec<Handle>> {
        if roots.is_empty() { return Ok(Vec::new()); }
        let document = self.file_path();
        let (blend, roots) = linker::merge_document(self.document(), source, path, path,
            roots, Mode::Pack, (!document.is_empty()).then_some(document.as_str()),
            |path| read(path).map_err(|e| std::io::Error::other(e.message).into()))?;
        if !blend.same_bytes(self.document()) {
            self.replace_blend(blend, None)?;
            self.doc.validate_library_geometry = true;
        }
        roots.into_iter().map(|id| self.handle(Key::id(id))).collect()
    }

    pub fn library_derive(
        &mut self, id: Handle, mode: Mode, remap: bool, clear_asset_data: bool,
        clear_liboverride: bool, mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Handle> {
        let v = self.value(id)?;
        let prefix = if v.ty() == "ID" { "" } else { "id." };
        let library = v.ptr(&format!("{prefix}lib"));
        if library == 0 {
            if mode != Mode::Localize {
                return Err(ShimError::value("only linked data-blocks can be overridden"));
            }
            if let Some(over) = v.follow("id.override_library").filter(|_| clear_liboverride) {
                let owner = id.old();
                let key = v.ptr("key");
                let mut dead = vec![over.old()];
                for prop in over.list("properties") {
                    dead.extend([prop.old(), prop.ptr("rna_path")]);
                    for op in prop.list("operations") {
                        dead.push(op.old());
                        dead.extend(["subitem_reference_name", "subitem_local_name", "label", "tooltip"]
                            .map(|field| op.ptr(field)));
                    }
                }
                dead.sort_unstable();
                dead.dedup();
                self.edit(|e| {
                    e.ptr(Key::id(owner), "id.override_library", 0)?;
                    for old in dead.into_iter().filter(|old| *old != 0) {
                        let key = Key::data(owner, old);
                        if e.value(key).is_ok() {
                            e.delete(key)?;
                        }
                    }
                    if key != 0 && let Ok(record) = e.value(Key::id(key)) {
                        e.int(Key::id(key), "id.flag", record.int("id.flag") & !(1 << 12))?;
                    }
                    Ok(())
                })?;
            }
            if clear_asset_data && self.value(id)?.ptr("id.asset_data") != 0 {
                self.edit(|edit| edit.ptr(id.key, "id.asset_data", 0))?;
            }
            return Ok(id);
        }
        let record = self.document().libraries().find(|l| l.old == library)
            .ok_or_else(|| ShimError::removed("missing linked library"))?;
        let raw_id = if v.ty() == "ID" { v } else {
            v.field("id").ok_or_else(|| ShimError::value("expected an ID data-block"))?
        };
        let name = raw_id.string("name").to_owned();
        let (code, name) = name.split_at(2);
        if plural_for_code(code).is_none() {
            return Err(ShimError::unsupported("this data-block type cannot be linked independently"));
        }
        let document = self.file_path();
        let path = stored_library_path(&document, &record.path);
        let base = if document.is_empty() { absolute_path("", "untitled.blend") } else { document };
        let mode = if mode == Mode::Localize && linker::can_localize_in_place(self.document(), id.old())? {
            Mode::LocalizeInPlace
        } else {
            mode
        };
        let (blend, local) = if record.archive_parent != 0 {
            linker::derive_archived_id(self.document(), id.old(), &path, mode)?
        } else {
            let bytes = if let Some(bytes) = record.packed_bytes(self.document()) {
                std::borrow::Cow::Borrowed(bytes)
            } else {
                std::borrow::Cow::Owned(read(&path)?)
            };
            let source = parse_library(&bytes, &path)?;
            let root = source.ids(code).find(|v| v.id_name() == name && v.ptr("id.lib") == 0)
                .ok_or_else(|| ShimError::missing("linked data-block no longer exists in its library"))?;
            let (blend, roots) = linker::merge_document(self.document(), &source, &path, &record.path,
                &[root.old()], mode, Some(&base),
                |path| read(path).map_err(|e| std::io::Error::other(e.message).into()))?;
            (blend, roots[0])
        };
        self.transaction(|engine| {
            engine.replace_blend(blend, None)?;
            let local_id = engine.handle(Key::id(local))?;
            if clear_asset_data && engine.value(local_id)?.ptr("id.asset_data") != 0 {
                let flag = engine.value(local_id)?.int("id.flag");
                engine.edit(|edit| {
                    edit.ptr(local_id.key, "id.asset_data", 0)?;
                    edit.int(local_id.key, "id.flag", flag & !(1 << 9))
                })?;
            }
            if remap && local != id.old() {
                let replacements = HashMap::from([(id.old(), local)]);
                if let Some(file) = linker::remap_local_document(engine.document(), &replacements, false)? {
                    engine.replace_blend(file, None)?;
                }
            }
            engine.handle(Key::id(local))
        })
    }

    pub fn library_set_hierarchy_editability(
        &mut self, root: Handle, editable_sources: &[Handle],
    ) -> Result<()> {
        let mut changes = Vec::new();
        for &(code, _) in LINKABLE {
            for id in self.document().ids(code) {
                let Some(over) = id.follow("id.override_library") else { continue };
                if id.ptr("id.lib") != 0 || over.ptr("hierarchy_root") != root.old() {
                    continue;
                }
                let editable = editable_sources.iter().any(|source| source.old() == over.ptr("reference"));
                let flags = (over.int("flag") & !2) | if editable { 0 } else { 2 };
                if flags != over.int("flag") {
                    changes.push((Key::data(id.old(), over.old()), flags));
                }
            }
        }
        if changes.is_empty() {
            return Ok(());
        }
        self.edit(|edit| {
            for (key, flags) in changes {
                edit.int(key, "flag", flags)?;
            }
            Ok(())
        })
    }

    /// A library is rooted by local ID users. Otherwise the nearest library
    /// using its IDs is its parent in the dependency hierarchy.
    pub(super) fn library_parent(&self, library: Handle) -> Result<Option<Handle>> {
        use std::collections::{HashMap, HashSet, VecDeque};

        let record = self.value(library)?;
        if record.ty() != "Library" {
            return Err(ShimError::value("expected a Library"));
        }
        let file = self.document();
        let address = library.old();
        let archives: HashSet<_> = file.ids("LI").filter(|lib| lib.int("flag") & 1 != 0)
            .map(|lib| lib.old()).collect();
        let resolve = |old| self.handle(Key::id(old)).ok();
        if archives.contains(&address) {
            return Ok(resolve(record.ptr("archive_parent_library")));
        }

        let referrers = file.id_referrers();
        let mut direct = HashSet::new();
        let mut parents = HashMap::<u64, Vec<u64>>::new();
        let mut children = HashMap::<u64, Vec<u64>>::new();
        let mut libraries = HashSet::new();
        for id in file.linked_ids().filter(|id| !archives.contains(&id.library)) {
            libraries.insert(id.library);
            for reference in referrers.of(id.old) {
                let Some(owner) = file.get(reference.owner) else { continue };
                if matches!(owner.ty(), "Library" | "wmWindowManager" | "bScreen" | "WorkSpace") {
                    continue;
                }
                let owner_library = owner.field("id").unwrap_or(owner).ptr("lib");
                if owner_library == 0 {
                    if id.library == address { return Ok(None); }
                    direct.insert(id.library);
                } else if owner_library != id.library && !archives.contains(&owner_library) {
                    let list = parents.entry(id.library).or_default();
                    if !list.contains(&owner_library) {
                        list.push(owner_library);
                        children.entry(owner_library).or_default().push(id.library);
                    }
                }
            }
        }
        let Some(candidates) = parents.get(&address) else { return Ok(None) };
        let mut distance = HashMap::new();
        let mut queue = VecDeque::new();
        for lib in libraries {
            if direct.contains(&lib) || !parents.contains_key(&lib) {
                distance.insert(lib, 0usize);
                queue.push_back(lib);
            }
        }
        while let Some(lib) = queue.pop_front() {
            let depth = distance[&lib] + 1;
            for &child in children.get(&lib).into_iter().flatten() {
                if let std::collections::hash_map::Entry::Vacant(slot) = distance.entry(child) {
                    slot.insert(depth);
                    queue.push_back(child);
                }
            }
        }
        Ok(candidates.iter().filter_map(|&parent| Some((distance.get(&parent)?, parent)))
            .min_by_key(|&(depth, _)| depth)
            .and_then(|(_, parent)| resolve(parent)))
    }

    /// Blender tags a linked ID indirect until local data uses it, and
    /// `ID.make_local()` leaves such an ID linked.
    pub fn library_id_is_indirect(&self, id: Handle) -> bool {
        let file = self.document();
        !file.id_referrers().of(id.old()).iter().any(|hit| {
            hit.owner != id.old() && file.get(hit.owner).is_some_and(|v| {
                !matches!(v.ty(), "wmWindowManager" | "bScreen" | "WorkSpace")
                    && v.ptr("id.lib") == 0 && v.ptr("lib") == 0
            })
        })
    }

    pub fn library_place_override(&mut self, local: Handle) -> Result<()> {
        let scene = self.active_scene()?;
        let (objects, collections) = scene_membership_in(self.document(), Some(scene.old()));
        let collection = self.ptr(scene, "collection")?
            .ok_or_else(|| ShimError::missing("scene has no master collection"))?;
        match self.kind(local)? {
            Kind::Collection if !collections.contains(&local.old()) => self.link_child(collection, local),
            Kind::Object if !objects.contains(&local.old()) => self.link_object(collection, local),
            _ => Ok(()),
        }
    }

    pub fn library_replace_collection_instance(&mut self, object: Handle, local: Handle) -> Result<()> {
        let scene = self.active_scene()?;
        let (objects, collections) = scene_membership_in(self.document(), Some(scene.old()));
        if !objects.contains(&object.old()) {
            return self.library_place_override(local);
        }
        let master = self.ptr(scene, "collection")?
            .ok_or_else(|| ShimError::missing("scene has no master collection"))?;
        let mut parents = Vec::new();
        let mut stack = vec![master];
        let mut visited = HashSet::new();
        while let Some(parent) = stack.pop() {
            if !collections.contains(&parent.old()) || !visited.insert(parent.old())
                || self.value(parent)?.ptr("id.lib") != 0
            {
                continue;
            }
            if self.collection_items(parent, "objects")?.contains(&object) {
                parents.push(parent);
            }
            stack.extend(self.collection_items(parent, "children")?);
        }
        for parent in parents {
            if !self.value(parent)?.list("children").any(|node| node.ptr("collection") == local.old()) {
                self.link_child(parent, local)?;
            }
            self.unlink_object(parent, object)?;
        }
        Ok(())
    }

    pub fn library_encode(
        &self, ids: &[Handle], filepath: &str, path_remap: &str,
        fake_user: bool, compress: bool,
        read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let old: Vec<_> = ids.iter().map(|&h| {
            let v = self.value(h)?;
            if h.key != Key::id(h.old()) || (v.field("id").is_none() && v.ty() != "ID") {
                return Err(ShimError::value("libraries.write expects ID data-blocks"));
            }
            if v.ptr("id.override_library") != 0 {
                return Err(ShimError::unsupported("writing an override as a library root is not supported; make it local first"));
            }
            Ok(h.old())
        }).collect::<Result<_>>()?;
        self.library_encode_from(self.document(), &old, filepath, path_remap, fake_user, compress, read)
    }

    pub fn brush_asset_encode(&self, brush: Handle, path: &str, name: &str,
        mut read: impl FnMut(&str)->Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let source=self.document();
        let raw=self.value(brush)?;
        let original=raw.follow("id.library_weak_reference").map(|weak|weak.string("library_filepath"));
        let library=raw.follow("id.lib").or_else(||{
            source.ids("LI").find(|lib|original==Some(lib.string("filepath")))
        });
        let bytes=if let Some(library)=library {
            let location=stored_library_path(&self.file_path(),library.string("filepath"));
            let mut edit=Edit::new(source);
            for block in source.blocks() {
                if block.code[2]!=0 || block.code[3]!=0 {continue;}
                let Some(id)=source.get(block.old).filter(|id| id.ptr("id.lib")==library.old()) else{continue;};
                let key=Key::id(block.old);
                edit.ptr(key,"id.lib",0)?;
                if matches!(id.ty(),"Image"|"VFont"|"bSound") {
                    let stored=id.string("filepath");
                    if stored.starts_with("//") {
                        edit.string(key,"filepath",&absolute_path(&location,stored))?;
                    }
                }
            }
            let file=source.with_delta(edit.finish_meta()?.delta)?;
            self.library_encode_from(&file,&[brush.old()],path,"RELATIVE",true,false,&mut read)?
        }else{
            self.library_encode(&[brush],path,"RELATIVE",true,false,&mut read)?
        };
        Self::brush_asset_blend_bytes(&bytes,name,path,read)
    }

    fn library_encode_from(&self, source: &Blend<'_>, old: &[u64], filepath: &str, path_remap: &str,
        fake_user: bool, compress: bool, mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let empty = empty_library(source)?;
        let document = self.file_path();
        let merged = linker::merge_with(
            &Blend::parse(&empty)?, source, &document, filepath, old, Mode::Write,
            |path| read(path).map_err(|e| std::io::Error::other(e.message).into()),
        )?;
        let mut file = Blend::from_reader(std::io::Cursor::new(merged.bytes), usize::MAX)?;
        if !matches!(path_remap, "NONE" | "RELATIVE" | "RELATIVE_ALL" | "ABSOLUTE") {
            return Err(ShimError::value("unknown libraries.write path_remap"));
        }
        if fake_user || path_remap != "NONE" {
            let mut edit = Edit::new(&file);
            if fake_user {
                for &old in &merged.roots {
                    if let Some(v) = file.get(old).filter(|v| v.ptr("id.lib") == 0) {
                        edit.int(Key::id(old), "id.flag", v.int("id.flag") | 512)?;
                        edit.int(Key::id(old), "id.us", v.int("id.us").max(1))?;
                    }
                }
            }
            if path_remap != "NONE" {
                for ext in file.external_files() {
                    let link = ext.kind == ba_blend::library::ExternalKind::Library;
                    if !link && file.get(ext.old).is_some_and(|v| v.ptr("id.lib") != 0) {
                        continue;
                    }
                    let relative = ext.path.starts_with("//");
                    if (relative || path_remap == "RELATIVE_ALL") && !ext.path.starts_with('<') {
                        let field = if file.get(ext.old).is_some_and(|v| v.field("filepath").is_some()) {
                            "filepath"
                        } else { "name" };
                        let absolute = absolute_path(&document, &ext.path);
                        let path = storage_path(filepath, &absolute, path_remap != "ABSOLUTE");
                        edit.string(Key::id(ext.old), field, &path)?;
                    }
                }
            }
            file = Blend::from_reader(edit.finish()?.as_slice(), usize::MAX)?;
        }
        let method = if compress { ba_blend::Compression::Zstd } else { ba_blend::Compression::Raw };
        if let std::borrow::Cow::Owned(stream) = linker::library_stream_selected(&file, &merged.roots)? {
            return if compress { Ok(Blend::parse(&stream)?.to_bytes(method)?) } else { Ok(stream) };
        }
        Ok(file.into_bytes(method)?)
    }

    /// Import a batch as one publication. Returned handles preserve selection
    /// order, including aliases when a caller requests the same root twice.
    pub fn load_ids(
        &mut self,
        source: &Blend<'_>,
        path: &str,
        roots: &[u64],
        mode: Mode,
    ) -> Result<Vec<super::Handle>> {
        // An overlay on the open file, so a save still shares what the import left alone.
        let (blend, merged) = linker::merge_document(self.document(), source, path, path, roots, mode, None,
            |_| Err(ba_blend::Error::Invalid("external library needs a resolver")))?;
        self.transaction(|engine| {
            if !blend.same_bytes(engine.document()) {
                let before = engine.document().clone_shared();
                engine.replace_blend(blend, None)?;
                if matches!(mode, Mode::Link | Mode::Override) {
                    let mut reads = LibraryReads::default();
                    reads.record_bytes(path, source.as_bytes());
                    engine.record_library_merge(&before, reads);
                }
            }
            merged.into_iter().map(|old| engine.handle(Key::id(old))).collect()
        })
    }

    pub fn load_ids_with_source_path(
        &mut self,
        source: &Blend<'_>,
        source_path: &str,
        stored_path: &str,
        roots: &[u64],
        mode: Mode,
    ) -> Result<Vec<super::Handle>> {
        let mut reads = LibraryReads::default();
        let merged = linker::merge_with(
            self.document(),
            source,
            source_path,
            stored_path,
            roots,
            mode,
            |nested| std::fs::read(nested).map(|bytes| reads.capture(nested, bytes))
                .map_err(ba_blend::Error::Io),
        )?;
        if matches!(mode, Mode::Link | Mode::Override) {
            reads.record_bytes(source_path, source.as_bytes());
        }
        self.transaction(|engine| {
            let before = engine.document().clone_shared();
            engine.replace_bytes(merged.bytes)?;
            engine.record_library_merge(&before, reads);
            merged
                .roots
                .into_iter()
                .map(|old| engine.handle(Key::id(old)))
                .collect()
        })
    }

    pub fn library_read_action_names(&self, filepath: &str) -> Result<Json> {
        let path = absolute_path(&self.file_path(), filepath);
        let bytes = read_library(&path)?;
        let source = parse_library(&bytes, &path)?;
        let names: Vec<Json> = linker::inspect(&source, false)
            .into_iter()
            .filter(|entry| entry.code == "AC")
            .map(|entry| json!({"name": entry.name, "is_asset": entry.asset}))
            .collect();
        Ok(Json::Array(names))
    }
    pub fn library_append_single_action(&mut self, filepath: &str, name: &str) -> Result<String> {
        let path = absolute_path(&self.file_path(), filepath);
        let bytes = read_library(&path)?;
        let source = parse_library(&bytes, &path)?;
        let old = source
            .ids("AC")
            .filter(|v| v.id_name() == name)
            .min_by_key(|v| v.ptr("id.lib") != 0)
            .ok_or_else(|| ShimError::missing(name))?
            .old();
        let (blend, roots) = linker::merge_document(
            self.document(),
            &source,
            &path,
            &path,
            &[old],
            Mode::Append,
            None,
            |path| Ok(std::fs::read(path)?),
        )?;
        let root = *roots
            .first()
            .ok_or_else(|| ShimError::unsupported("library merge omitted the action root"))?;
        let imported = self.transaction(move |engine| {
            engine.replace_blend(blend, None)?;
            engine.handle(Key::id(root))
        })?;
        Ok(self.value(imported)?.id_name().to_owned())
    }
    pub fn library_write_action(&self, name: &str, filepath: &str) -> Result<()> {
        let path = absolute_path(&self.file_path(), filepath);
        let action = self.find(super::Kind::Action, name)?;
        let source = self.document();
        let h = source.header();
        let mut empty = h.encode()?;
        for b in source
            .blocks()
            .iter()
            .filter(|b| matches!(&b.code, b"DNA1" | b"ENDB"))
        {
            empty.extend(b.encode(h)?);
            empty.extend_from_slice(source.payload(b));
        }
        let merged = linker::merge(
            &Blend::parse(&empty)?,
            source,
            "",
            &[action.old()],
            Mode::Append,
        )?;
        crate::file_source::replace_file(Path::new(&path), source, 0, |out| {
            Ok::<_, ShimError>(std::io::Write::write_all(out, &merged.bytes)?)
        })?;
        Ok(())
    }
}
#[cfg(test)]
mod tests {
    #[test]
    fn parity_library_reload_preserves_local_references_and_override_edits() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = source_scene(&dir)?;
        let mut engine = NativeEngine::new()?;
        let answer: Json = serde_json::from_str(&engine.library_json("load", &json!({
            "path": &path, "link": true, "override": true,
            "datablocks": {"objects": ["Camera"]},
        }).to_string())?)?;
        let override_id = engine.library_id(answer["addresses"]["objects"][0].as_str().unwrap())?;
        let library = engine.items(Kind::Library)[0];
        let reference = engine.ptr(engine.ptr(override_id, "override_library")?.unwrap(), "reference")?.unwrap();
        engine.set_vec(override_id, "location", &[2.75, 1., 0.])?;
        let mut source = NativeEngine::open(&path)?;
        let camera = source.find(Kind::Object, "Camera")?;
        source.set_vec(camera, "location", &[4., 5., 6.])?;
        source.set_vec(camera, "scale", &[1., 2., 3.])?;
        std::fs::write(&path, source.exact_save())?;
        engine.library_reload(library, read_library)?;
        assert_eq!(engine.get_json(reference, "location")?, json!([4., 5., 6.]));
        assert_eq!(engine.get_json(override_id, "location")?, json!([2.75, 1., 0.]));
        assert_eq!(engine.get_json(override_id, "scale")?, json!([1., 2., 3.]));
        Ok(())
    }

    #[test]
    fn action_library_retains_layer_and_keys_without_unrelated_ids() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("actions.blend");
        let path = path.to_str().unwrap();
        let mut engine = NativeEngine::new()?;
        let actor = engine.create_object("Actor", None)?;
        engine.set_vec(actor, "location", &[2., 0., 0.])?;
        engine.keyframe_insert(actor, "location", 0, Some(4.))?;
        let action = engine.items(Kind::Action)[0];
        let name = engine.value(action)?.id_name().to_owned();
        engine.library_write_action(&name, path)?;
        assert_eq!(
            engine.library_read_action_names(path)?,
            json!([{"name": name, "is_asset": false}])
        );
        let imported = engine.library_append_single_action(path, &name)?;
        assert_ne!(imported, name);
        assert_eq!(engine.items(Kind::Object), vec![actor]);
        let action = engine
            .document()
            .actions()
            .find(|a| a.name == imported)
            .unwrap();
        let curve = &action.layers[0].strips[0].channelbags[0].fcurves[0];
        assert_eq!(curve.rna_path, "location");
        assert_eq!(curve.keyframes.len(), 1);
        Ok(())
    }
    use super::*;
    use ba_blend::Compression;
    use ba_blend::writer;

    fn source_scene(dir: &tempfile::TempDir) -> Result<String> {
        let path = dir.path().join("library.blend");
        let bytes = writer::Scene::default().encode(Compression::Raw)?;
        std::fs::write(&path, bytes)?;
        Ok(path.to_string_lossy().into_owned())
    }

    struct IdBlockSpec<'a> {
        code: &'a str,
        ty: &'a str,
        name: &'a str,
        lib: u64,
        us: i32,
        path: Option<&'a str>,
    }

    fn encode_id_blocks(specs: &[IdBlockSpec<'_>]) -> Result<Vec<u8>> {
        let base_bytes = writer::Scene::default().encode(Compression::Raw)?;
        let base = Blend::parse(&base_bytes)?;
        let header = base.header();
        let dna = base.dna();
        let endian = header.endian;
        let put_u32 = |value: u32| match endian {
            ba_blend::Endian::Little => value.to_le_bytes(),
            ba_blend::Endian::Big => value.to_be_bytes(),
        };
        let put_u64 = |value: u64| match endian {
            ba_blend::Endian::Little => value.to_le_bytes(),
            ba_blend::Endian::Big => value.to_be_bytes(),
        };
        let id_sdna = dna
            .find("ID")
            .ok_or_else(|| ShimError::missing("ID SDNA"))?;
        let id_name = dna
            .field(id_sdna, "name")
            .ok_or_else(|| ShimError::missing("ID.name"))?;
        let id_us = dna
            .field(id_sdna, "us")
            .ok_or_else(|| ShimError::missing("ID.us"))?;
        let id_lib = dna
            .field(id_sdna, "lib")
            .ok_or_else(|| ShimError::missing("ID.lib"))?;
        let mut bytes = header.encode()?;
        for (index, spec) in specs.iter().enumerate() {
            let sdna = dna
                .find(spec.ty)
                .ok_or_else(|| ShimError::missing(format!("SDNA type {}", spec.ty)))?;
            let len = dna
                .structure(sdna)
                .ok_or_else(|| ShimError::missing(format!("SDNA structure {}", spec.ty)))?
                .size;
            let mut data = vec![0u8; len];
            let id_base = if sdna == id_sdna {
                0
            } else {
                dna.field(sdna, "id").map_or(0, |field| field.offset)
            };
            let name_offset = id_base + id_name.offset;
            data[name_offset..name_offset + spec.name.len()].copy_from_slice(spec.name.as_bytes());
            let us_offset = id_base + id_us.offset;
            data[us_offset..us_offset + 4].copy_from_slice(&put_u32(spec.us as u32));
            let lib_offset = id_base + id_lib.offset;
            if header.pointer_size == 8 {
                data[lib_offset..lib_offset + 8].copy_from_slice(&put_u64(spec.lib));
            } else {
                data[lib_offset..lib_offset + 4].copy_from_slice(&put_u32(spec.lib as u32));
            }
            if let Some(path) = spec.path {
                let field = dna
                    .field(sdna, "filepath")
                    .or_else(|| dna.field(sdna, "name"))
                    .ok_or_else(|| ShimError::missing("Library.filepath"))?;
                data[field.offset..field.offset + path.len()].copy_from_slice(path.as_bytes());
            }
            let mut code = [0u8; 4];
            code[..spec.code.len()].copy_from_slice(spec.code.as_bytes());
            let old = 0x1000 + (index as u64 + 1) * 0x100;
            let block = ba_blend::Block {
                code,
                old,
                sdna,
                count: 1,
                len,
                start: 0,
            };
            bytes.extend(block.encode(header)?);
            bytes.extend(data);
        }
        for block in base
            .blocks()
            .iter()
            .filter(|block| matches!(&block.code, b"DNA1" | b"ENDB"))
        {
            bytes.extend(block.encode(header)?);
            bytes.extend(base.payload(block));
        }
        Ok(bytes)
    }

    #[test]
    fn action_library_resolves_relative_paths_and_reports_assets() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let scene_path = dir.path().join("scene.blend");
        let scene_path = scene_path.to_string_lossy().into_owned();
        let actions_path = dir.path().join("actions.blend");
        let mut engine = NativeEngine::new()?;
        let actor = engine.create_object("Actor", None)?;
        engine.set_vec(actor, "location", &[2., 0., 0.])?;
        engine.keyframe_insert(actor, "location", 0, Some(4.))?;
        let action = engine.items(Kind::Action)[0];
        let action_old = action.old();
        let name = engine.value(action)?.id_name().to_owned();
        engine.edit(|e| -> Result<()> {
            let meta = e.add(action_old, "AssetMetaData", 1)?;
            e.ptr(Key::id(action_old), "id.asset_data", meta.old)?;
            Ok(())
        })?;
        engine.file_save_exact(&scene_path)?;
        engine.file_set_filepath(Some(&scene_path))?;
        engine.library_write_action(&name, "//actions.blend")?;
        assert!(actions_path.is_file());
        assert_eq!(
            engine.library_read_action_names("//actions.blend")?,
            json!([{"name": name, "is_asset": true}])
        );
        let imported = engine.library_append_single_action("//actions.blend", &name)?;
        assert_ne!(imported, name);
        Ok(())
    }

    #[test]
    fn list_includes_palette_volume_and_pointcloud_ids() -> Result<()> {
        let bytes = encode_id_blocks(&[
            IdBlockSpec {
                code: "VO",
                ty: "Volume",
                name: "VOFluid",
                lib: 0,
                us: 1,
                path: None,
            },
            IdBlockSpec {
                code: "PL",
                ty: "Palette",
                name: "PLInk",
                lib: 0,
                us: 1,
                path: None,
            },
            IdBlockSpec {
                code: "PT",
                ty: "PointCloud",
                name: "PTPoints",
                lib: 0,
                us: 1,
                path: None,
            },
        ])?;
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("ids.blend");
        std::fs::write(&path, bytes)?;
        let mut engine = NativeEngine::new()?;
        let listed: Json = serde_json::from_str(
            &engine.library_json("list", &json!({"path": path.to_string_lossy()}).to_string())?,
        )?;
        assert_eq!(listed["datablocks"]["volumes"], json!(["Fluid"]));
        assert_eq!(listed["datablocks"]["palettes"], json!(["Ink"]));
        assert_eq!(listed["datablocks"]["pointclouds"], json!(["Points"]));
        let filtered: Json = serde_json::from_str(
            &engine.library_json(
                "list",
                &json!({
                    "path": path.to_string_lossy(),
                    "types": ["volumes", "palettes", "pointclouds"],
                })
                .to_string(),
            )?,
        )?;
        assert_eq!(filtered["datablocks"]["volumes"], json!(["Fluid"]));
        assert_eq!(filtered["datablocks"]["palettes"], json!(["Ink"]));
        assert_eq!(filtered["datablocks"]["pointclouds"], json!(["Points"]));
        Ok(())
    }

    #[test]
    fn library_load_refuses_the_current_file() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let own = dir.path().join("own.blend");
        let mut engine =
            NativeEngine::from_bytes(&writer::Scene::default().encode(Compression::Raw)?)?;
        engine.save(&own)?;
        let own_str = own.to_string_lossy().into_owned();
        for flags in [
            json!({"link": true}),
            json!({"link": true, "override": true}),
            json!({}),
        ] {
            let mut request = json!({
                "path": "//own.blend",
                "datablocks": {"objects": ["Camera"]},
            });
            if let (Some(request), Some(flags)) = (request.as_object_mut(), flags.as_object()) {
                request.extend(flags.clone());
            }
            let err = engine
                .library_json("load", &request.to_string())
                .unwrap_err();
            assert!(
                err.message.contains("cannot use current file as library"),
                "{err:?}"
            );
            let request = json!({
                "path": own_str,
                "datablocks": {"objects": ["Camera"]},
            });
            let err = engine
                .library_json("load", &request.to_string())
                .unwrap_err();
            assert!(
                err.message.contains("cannot use current file as library"),
                "{err:?}"
            );
        }
        Ok(())
    }

    #[test]
    fn reopen_losses_reports_missing_library_from_id_placeholders() -> Result<()> {
        let bytes = encode_id_blocks(&[
            IdBlockSpec {
                code: "LI",
                ty: "Library",
                name: "LIGone",
                lib: 0,
                us: 1,
                path: Some("//gone.blend"),
            },
            IdBlockSpec {
                code: "ID",
                ty: "ID",
                name: "OBCube",
                lib: 0x1100,
                us: 1,
                path: None,
            },
        ])?;
        let mut engine = NativeEngine::from_bytes(&bytes)?;
        let dir = tempfile::tempdir()?;
        let scene = dir.path().join("scene.blend");
        let scene = scene.to_string_lossy().into_owned();
        engine.file_set_filepath(Some(&scene))?;
        let losses: Json = serde_json::from_str(&engine.library_json("reopen_losses", "{}")?)?;
        assert_eq!(losses["missing_libraries"]["total"], json!(1), "{losses}");
        assert_eq!(
            losses["missing_libraries"]["items"][0]["name"],
            json!("gone.blend"),
            "{losses}"
        );
        Ok(())
    }

    #[test]
    fn reopen_losses_skips_zero_user_override_copies() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = dir.path().join("props.blend");
        let mut source = writer::Scene::default();
        source.meshes.push(writer::MeshObject {
            name: "Prop".into(),
            geometry: writer::Geometry {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                face_offsets: vec![0, 3],
                corner_verts: vec![0, 1, 2],
                ..Default::default()
            },
            ..Default::default()
        });
        std::fs::write(&library, source.encode(Compression::Raw)?)?;
        let mut engine = NativeEngine::new()?;
        let _: Json = serde_json::from_str(
            &engine.library_json(
                "load",
                &json!({
                    "path": library.to_string_lossy(),
                    "link": true,
                    "override": true,
                    "datablocks": {"objects": ["Prop"]},
                })
                .to_string(),
            )?,
        )?;
        let local = engine
            .document()
            .ids("OB")
            .find(|value| {
                value.id_name() == "Prop"
                    && value.ptr("id.lib") == 0
                    && value.ptr("id.override_library") != 0
            })
            .map(|value| value.old())
            .expect("local override");
        engine.edit(|e| -> Result<()> {
            let (reference, root, uid) = {
                let value = e.value(Key::id(local))?;
                let over = value
                    .follow("id.override_library")
                    .ok_or_else(|| ShimError::missing("override library"))?;
                (
                    over.ptr("reference"),
                    over.ptr("hierarchy_root"),
                    value.int("id.session_uid"),
                )
            };
            e.int(Key::id(local), "id.us", 1)?;
            let copy = e.add_id(Kind::Object, "PropCopy")?;
            let copy_over = e.add(copy.old, "IDOverrideLibrary", 1)?;
            e.ptr(copy_over, "reference", reference)?;
            e.ptr(copy_over, "hierarchy_root", root)?;
            e.ptr(copy, "id.override_library", copy_over.old)?;
            e.int(copy, "id.session_uid", uid + 1)?;
            e.int(copy, "id.us", 0)?;
            Ok(())
        })?;
        let losses: Json = serde_json::from_str(&engine.library_json("reopen_losses", "{}")?)?;
        assert!(losses.get("override_copies").is_none(), "{losses}");
        Ok(())
    }

    #[test]
    fn list_reports_linkable_types_and_filters() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = source_scene(&dir)?;
        let mut engine = NativeEngine::new()?;
        let listed: Json = serde_json::from_str(
            &engine.library_json("list", &json!({"path": path}).to_string())?,
        )?;
        assert_eq!(listed["path"], json!(path));
        assert_eq!(listed["version"], json!([5, 3, 0]));
        assert_eq!(listed["datablocks"]["objects"], json!(["Camera", "Light"]));
        // A scene master collection is embedded, not a linkable GR record.
        assert!(listed["datablocks"].get("collections").is_none());
        assert!(listed["datablocks"].get("materials").is_none());
        let total: usize = listed["datablocks"]
            .as_object()
            .unwrap()
            .values()
            .map(|names| names.as_array().unwrap().len())
            .sum();
        assert_eq!(listed["datablock_count"], json!(total));
        assert_eq!(listed["asset_count"], json!(0));

        let typed: Json = serde_json::from_str(&engine.library_json(
            "list",
            &json!({"path": path, "types": ["objects"]}).to_string(),
        )?)?;
        assert_eq!(typed["datablocks"], json!({"objects": ["Camera", "Light"]}));
        assert!(typed["datablocks"].get("collections").is_none());

        let err = engine
            .library_json(
                "list",
                &json!({"path": path, "types": ["object"]}).to_string(),
            )
            .unwrap_err();
        assert!(err.message.contains("object"), "{}", err.message);
        assert!(err.message.contains("objects"), "{}", err.message);
        Ok(())
    }

    #[test]
    fn list_reads_asset_metadata() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = dir.path().join("assets.blend");
        let mut author =
            NativeEngine::from_bytes(&writer::Scene::default().encode(Compression::Raw)?)?;
        let object = author
            .document()
            .ids("OB")
            .find(|value| value.id_name() == "Camera")
            .map(|value| value.old())
            .unwrap();
        author.edit(|e: &mut Edit<'_>| {
            let meta = e.add(object, "AssetMetaData", 1)?;
            let description = e.raw(object, b"Hero camera\0")?;
            let tag_a = e.add(object, "AssetTag", 1)?;
            let tag_b = e.add(object, "AssetTag", 1)?;
            e.ptr(meta, "description", description.old)?;
            e.string(tag_a, "name", "show")?;
            e.string(tag_b, "name", "hero")?;
            e.push(meta, "tags", tag_a)?;
            e.push(meta, "tags", tag_b)?;
            e.int(meta, "catalog_id.time_low", 0x1234_5678)?;
            e.ptr(Key::id(object), "id.asset_data", meta.old)?;
            Ok(())
        })?;
        author.file_save_exact(&library)?;
        let mut reader = NativeEngine::new()?;
        let listed: Json = serde_json::from_str(&reader.library_json(
            "list",
            &json!({"path": library.to_string_lossy()}).to_string(),
        )?)?;
        assert_eq!(listed["asset_count"], json!(1));
        assert_eq!(listed["assets"][0]["name"], json!("Camera"));
        assert_eq!(listed["assets"][0]["type"], json!("objects"));
        assert_eq!(listed["assets"][0]["description"], json!("Hero camera"));
        assert_eq!(listed["assets"][0]["tags"], json!(["show", "hero"]));
        assert_eq!(
            listed["assets"][0]["catalog_id"],
            json!("12345678-0000-0000-0000-000000000000")
        );
        let only: Json = serde_json::from_str(&reader.library_json(
            "list",
            &json!({"path": library.to_string_lossy(), "assets_only": true}).to_string(),
        )?)?;
        assert_eq!(only["datablocks"], json!({"objects": ["Camera"]}));
        assert_eq!(only["asset_count"], json!(1));
        Ok(())
    }

    #[test]
    fn load_append_and_link_report_loaded_roots() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = source_scene(&dir)?;
        let mut engine = NativeEngine::new()?;
        let appended: Json = serde_json::from_str(&engine.library_json(
            "load",
            &json!({"path": path, "datablocks": {"objects": ["Light"]}}).to_string(),
        )?)?;
        assert_eq!(appended["link"], json!(false));
        assert_eq!(appended["override"], json!(false));
        assert_eq!(appended["datablocks"]["objects"], json!(["Light"]));
        assert_eq!(appended["loaded_count"], json!(1));
        assert_eq!(appended["libraries"], json!([]));
        assert_eq!(
            appended["not_in_scene"],
            json!([{"type": "objects", "name": "Light"}])
        );
        assert!(engine.find(Kind::Object, "Light").is_ok());

        let mut linked = NativeEngine::new()?;
        let result: Json = serde_json::from_str(
            &linked.library_json(
                "load",
                &json!({
                    "path": path,
                    "link": true,
                    "datablocks": {"objects": ["Light"]},
                })
                .to_string(),
            )?,
        )?;
        assert_eq!(result["link"], json!(true));
        assert_eq!(result["datablocks"]["objects"], json!(["Light"]));
        assert_eq!(result["libraries"], json!([path]));
        Ok(())
    }

    #[test]
    fn append_suffixes_duplicates_and_override_links_into_scene() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let library = dir.path().join("props.blend");
        let mut source = writer::Scene::default();
        source.meshes.push(writer::MeshObject {
            name: "Prop".into(),
            geometry: writer::Geometry {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                face_offsets: vec![0, 3],
                corner_verts: vec![0, 1, 2],
                ..Default::default()
            },
            ..Default::default()
        });
        std::fs::write(&library, source.encode(Compression::Raw)?)?;
        let path = library.to_string_lossy().into_owned();

        for link in [false, true] {
            let mut engine = NativeEngine::new()?;
            let before = engine.checkpoint();
            engine.library_json("load", &json!({
                "path": path, "link": link, "placement": "scene", "datablocks": {"objects": ["Prop"]},
            }).to_string())?;
            engine.validate_command_edits(&before)?;
            let mesh = engine.evaluated_mesh_named("Prop")?;
            assert_eq!(mesh.positions, source.meshes[0].geometry.positions);
            assert_eq!(mesh.triangles, [[0, 1, 2]]);
        }

        let mut engine = NativeEngine::new()?;
        let req = json!({"path": path, "datablocks": {"objects": ["Prop"]}}).to_string();
        let first: Json = serde_json::from_str(&engine.library_json("load", &req)?)?;
        assert_eq!(first["datablocks"]["objects"], json!(["Prop"]));
        let second: Json = serde_json::from_str(&engine.library_json("load", &req)?)?;
        assert_eq!(second["datablocks"]["objects"], json!(["Prop.001"]));

        let mut overridden = NativeEngine::new()?;
        let result: Json = serde_json::from_str(
            &overridden.library_json(
                "load",
                &json!({
                    "path": path,
                    "link": true,
                    "override": true,
                    "datablocks": {"objects": ["Prop"]},
                })
                .to_string(),
            )?,
        )?;
        assert_eq!(result["override"], json!(true));
        assert_eq!(result["datablocks"]["objects"], json!(["Prop"]));
        assert_eq!(result["not_in_scene"], json!([]));
        let file = overridden.document();
        let local = file
            .ids("OB")
            .find(|value| {
                value.id_name() == "Prop"
                    && value.ptr("id.lib") == 0
                    && value.ptr("id.override_library") != 0
            })
            .map(|value| value.old())
            .expect("local override object");
        let (in_scene, _) = scene_membership(file);
        assert!(in_scene.contains(&local));
        Ok(())
    }

    #[test]
    fn parity_library_collection_instance_uses_only_the_requested_parent() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = dir.path().join("library.blend");
        let mut source = NativeEngine::new()?;
        let root = source.create(Kind::Collection, "Top")?;
        let member = source.create_unlinked_object("Prop", None)?;
        source.link_object(root, member)?;
        std::fs::write(&path, source.exact_save())?;
        let mut target = NativeEngine::new()?;
        let master = target.ptr(target.active_scene()?, "collection")?.unwrap();
        let parent = target.create(Kind::Collection, "Imported")?;
        target.link_child(master, parent)?;
        target.library_json("load", &json!({
            "path": path, "link": true, "datablocks": {"collections": ["Top"]},
            "placement": "instance", "collection": "Imported", "autoselect": true,
        }).to_string())?;
        let instance = target.active_object().unwrap();
        let linked = target.ptr(instance, "instance_collection")?.unwrap();
        assert_eq!(target.value(linked)?.id_name(), "Top");
        assert!(target.collection_items(parent, "objects")?.contains(&instance));
        assert!(!target.collection_items(master, "objects")?.contains(&instance));
        let local = target.library_derive(linked, Mode::Override, false, false, false, read_library)?;
        target.library_replace_collection_instance(instance, local)?;
        assert!(!target.collection_items(parent, "objects")?.contains(&instance));
        assert!(target.collection_items(parent, "children")?.contains(&local));
        Ok(())
    }

    #[test]
    fn parity_library_make_local_preserves_address_for_exclusively_local_users() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = source_scene(&dir)?;
        let mut engine = NativeEngine::new()?;
        let req = json!({"path": path, "link": true, "datablocks": {"objects": ["Camera"]}});
        let linked: Json = serde_json::from_str(&engine.library_json("load", &req.to_string())?)?;
        let camera = engine.library_id(linked["addresses"]["objects"][0].as_str().unwrap())?;
        let data = engine.ptr(camera, "data")?.unwrap();
        let master = engine.ptr(engine.active_scene()?, "collection")?.unwrap();
        engine.link_object(master, camera)?;

        let read = |path: &str| Ok(std::fs::read(path)?);
        let copy = engine.library_derive(data, Mode::Localize, true, true, false, read)?;
        assert_ne!(copy.old(), data.old(), "the linked object still uses its linked camera data");
        assert_eq!(engine.ptr(camera, "data")?, Some(data));
        let local = engine.library_derive(camera, Mode::Localize, true, true, false, read)?;
        assert_eq!(local.old(), camera.old());
        assert_eq!(engine.value(local)?.ptr("id.lib"), 0);
        assert!(engine.collection_items(master, "objects")?.contains(&local));
        Ok(())
    }

    #[test]
    fn reuse_local_and_missing_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        let path = source_scene(&dir)?;
        let mut engine = NativeEngine::new()?;
        let req = json!({"path": path, "datablocks": {"cameras": ["Camera"]}}).to_string();
        let _: Json = serde_json::from_str(&engine.library_json("load", &req)?)?;
        let reuse: Json = serde_json::from_str(
            &engine.library_json(
                "load",
                &json!({
                    "path": path,
                    "reuse_local": true,
                    "datablocks": {"cameras": ["Camera"]},
                })
                .to_string(),
            )?,
        )?;
        assert_eq!(reuse["datablocks"]["cameras"], json!(["Camera"]));
        assert_eq!(reuse["loaded_count"], json!(1));

        let missing: Json = serde_json::from_str(
            &engine.library_json(
                "load",
                &json!({
                    "path": path,
                    "datablocks": {"objects": ["DoesNotExist"]},
                })
                .to_string(),
            )?,
        )?;
        assert_eq!(missing["loaded_count"], json!(0));
        assert_eq!(missing["missing_count"], json!(1));
        assert_eq!(
            missing["missing"],
            json!([{"type": "objects", "name": "DoesNotExist"}])
        );
        Ok(())
    }
}
