//! Pure-Rust SDNA library append/link/override and library ID inspection.
//!
//! Merge copies a transitive closure of data-blocks from one blend into another,
//! remapping every SDNA pointer (including arrays of pointers and owning-ID-scoped
//! `DATA` addresses) without touching the target's existing blocks. Append makes
//! the copied IDs local; Link associates them with a real `Library` (`LI`) ID;
//! Override additionally creates local edits with real `IDOverrideLibrary` data.
//!
//! Inspect lists an ID's two-letter code, unprefixed name and asset metadata stored
//! in its `AssetMetaData` data-block, including catalog UUID/simple name and tags.

use crate::codec::{BlockPayload, SerializedChunk};
use crate::{AddedBlockSpec, Blend, Block, BlockDelta, Compression, Dna, Endian, Error, Header, Result, Value};
use std::borrow::Cow;
use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;

mod packed;
mod library_file;
pub use library_file::{Projection, read_selected};

/// How [`merge`] attaches copied data-blocks to the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Append editable local copies of the complete dependency closure.
    Append,
    /// Append with the caller's recursive, fake-user and asset metadata options.
    AppendWith { recursive: bool, set_fake: bool, clear_asset_data: bool, reuse_local: bool },
    /// Link copies to a real `Library` (`LI`) datablock at the given path.
    Link,
    /// Embed linked IDs in Blender 5.3 archive libraries.
    Pack,
    /// Link the originals and create local, editable overrides with `IDOverrideLibrary`.
    Override,
    /// Make standalone overrides of the requested IDs, not their dependencies.
    OverrideSingle,
    /// Localize the requested IDs and their owned data; keep other dependencies linked.
    Localize,
    /// Localize an ID used exclusively by local data without changing its address.
    LocalizeInPlace,
    /// Copy local data into a partial file, preserving external library references.
    Write,
}

/// The merged blend bytes and the target addresses of the requested roots, in
/// the same order as the `roots` argument.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Merge {
    pub bytes: Vec<u8>,
    pub roots: Vec<u64>,
}

/// One listed ID datablock.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Entry {
    /// Block address in the inspected file.
    pub old: u64,
    /// ID name without its two-letter code prefix.
    pub name: String,
    /// Two-letter ID code (e.g. `OB`, `ME`, `MA`).
    pub code: String,
    /// The bpy.data collection name corresponding to `code` when known.
    pub plural: String,
    /// Raw `id.lib` Library address, zero for local IDs.
    pub library: u64,
    /// Alias of [`Entry::library`].
    pub lib: u64,
    /// Whether the ID has a non-null `id.lib` pointer.
    pub linked: bool,
    /// Whether the ID carries a non-null `asset_data` pointer.
    pub asset: bool,
    /// Alias of [`Entry::asset`].
    pub is_asset: bool,
    pub description: String,
    pub author: String,
    pub license: String,
    pub copyright: String,
    /// Asset catalog UUID formatted as Blender prints it (all zeroes when unset).
    pub catalog_id: String,
    /// Asset catalog simple name stored in the blend.
    pub catalog: String,
    /// Alias of [`Entry::catalog`].
    pub catalog_simple_name: String,
    pub tags: Vec<String>,
}

/// List ID datablocks in `file`. With `assets_only`, only IDs carrying real
/// `AssetMetaData` are returned. Library (`LI`) records are not data-block
/// library entries and are omitted.
pub fn inspect(file: &Blend<'_>, assets_only: bool) -> Vec<Entry> {
    let mut out = Vec::new();
    for block in file.blocks() {
        if block.code == *b"DATA" {
            continue;
        }
        let Some(id) = id_value(file, block) else {
            continue;
        };
        let full = id.string("name");
        if full.len() < 2 || !full.as_bytes()[..2].is_ascii() {
            continue;
        }
        let code = &full[..2];
        if code == "LI" {
            continue;
        }
        let name = &full[2..];
        if name.is_empty() {
            continue;
        }
        let library = id.ptr("lib");
        let meta_ptr = id.ptr("asset_data");
        let meta = if meta_ptr != 0 {
            id.get(meta_ptr)
                .filter(|value| value.ty() == "AssetMetaData")
                .or_else(|| {
                    id.follow("asset_data")
                        .filter(|value| value.ty() == "AssetMetaData")
                })
        } else {
            None
        };
        let asset = meta.is_some();
        if assets_only && !asset {
            continue;
        }
        let mut entry = Entry {
            old: block.old,
            name: name.to_owned(),
            code: code.to_owned(),
            plural: plural_for_code(code).to_owned(),
            library,
            lib: library,
            linked: library != 0,
            asset,
            is_asset: asset,
            description: String::new(),
            author: String::new(),
            license: String::new(),
            copyright: String::new(),
            catalog_id: ZERO_UUID.to_owned(),
            catalog: String::new(),
            catalog_simple_name: String::new(),
            tags: Vec::new(),
        };
        if let Some(meta) = meta {
            entry.description = meta.string("description").to_owned();
            entry.author = meta.string("author").to_owned();
            entry.license = meta.string("license").to_owned();
            entry.copyright = meta.string("copyright").to_owned();
            let simple = meta.string("catalog_simple_name").to_owned();
            entry.catalog_id = uuid_string(meta);
            entry.catalog = simple.clone();
            entry.catalog_simple_name = simple;
            let mut ptr = meta.ptr("tags.first");
            let mut seen = HashSet::new();
            while ptr != 0 && seen.insert(ptr) {
                let Some(tag) = meta.get(ptr).filter(|value| value.ty() == "AssetTag") else {
                    break;
                };
                let tag_name = tag.string("name");
                if !tag_name.is_empty() {
                    entry.tags.push(tag_name.to_owned());
                }
                ptr = tag.ptr("next");
            }
        }
        out.push(entry);
    }
    out
}

const ZERO_UUID: &str = "00000000-0000-0000-0000-000000000000";

/// One entry in blender_assets.cats.txt. Catalog paths are independent of
/// local filesystem paths and retain forward slashes on every host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Catalog {
    pub id: String,
    pub path: String,
    pub simple_name: String,
}

pub fn catalogs(library: &Path) -> Result<Vec<Catalog>> {
    let root = if library.is_dir() {
        library
    } else {
        library.parent().unwrap_or(Path::new("."))
    };
    let text = match std::fs::read_to_string(root.join("blender_assets.cats.txt")) {
        Ok(s) => s,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(Vec::new()),
        Err(e) => return Err(e.into()),
    };
    let mut result = Vec::new();
    for line in text
        .lines()
        .map(str::trim)
        .filter(|s| !s.is_empty() && !s.starts_with('#'))
    {
        if line == "VERSION 1" {
            continue;
        }
        if line.starts_with("VERSION") {
            return Err(Error::Invalid("unsupported catalog version"));
        }
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(path)) = (fields.next(), fields.next()) else {
            continue;
        };
        if path.is_empty()
            || id.len() != 36
            || !id.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            })
        {
            continue;
        }
        result.push(Catalog {
            id: id.to_ascii_lowercase(),
            path: path.to_owned(),
            simple_name: fields
                .next()
                .map_or_else(|| path.replace('/', "-"), str::to_owned),
        });
    }
    Ok(result)
}

fn uuid_string(meta: Value<'_>) -> String {
    let low = meta.int("catalog_id.time_low") as u32;
    let mid = meta.int("catalog_id.time_mid") as u16;
    let hi = meta.int("catalog_id.time_hi_and_version") as u16;
    let seq_hi = meta.int("catalog_id.clock_seq_hi_and_reserved") as u8;
    let seq_lo = meta.int("catalog_id.clock_seq_low") as u8;
    let node = meta
        .field("catalog_id.node")
        .and_then(|v| v.bytes().first_chunk::<6>())
        .copied()
        .unwrap_or_default();
    let mut id = format!("{low:08x}-{mid:04x}-{hi:04x}-{seq_hi:02x}{seq_lo:02x}-");
    use std::fmt::Write;
    for byte in node {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

fn plural_for_code(code: &str) -> &'static str {
    match code {
        "AC" => "actions",
        "AR" => "armatures",
        "BR" => "brushes",
        "CA" => "cameras",
        "CF" => "cache_files",
        "CU" => "curves",
        "CV" => "hair_curves",
        "GP" => "grease_pencils",
        "GR" => "collections",
        "IM" => "images",
        "LA" => "lights",
        "LP" => "lightprobes",
        "LS" => "linestyles",
        "LT" => "lattices",
        "MA" => "materials",
        "MB" => "metaballs",
        "MC" => "movieclips",
        "ME" => "meshes",
        "MS" => "masks",
        "NT" => "node_groups",
        "OB" => "objects",
        "PA" => "particles",
        "PC" => "paint_curves",
        "PL" => "palettes",
        "PT" => "pointclouds",
        "SC" => "scenes",
        "SN" | "SR" => "screens",
        "SO" => "sounds",
        "SK" => "speakers",
        "TE" => "textures",
        "TX" => "texts",
        "VF" => "fonts",
        "VO" => "volumes",
        "WO" => "worlds",
        "WS" => "workspaces",
        _ => "",
    }
}

/// ID types Blender records a weak reference for after appending.
pub fn append_reusable(code: &str) -> bool {
    matches!(code, "GD" | "AR" | "CF" | "CA" | "GR" | "CU" | "CV" | "GP" | "IM" | "LT"
        | "LA" | "LP" | "LS" | "MS" | "MA" | "MB" | "ME" | "MC" | "NT" | "PT" | "SO" | "SK"
        | "TX" | "TE" | "VF" | "VO" | "WO")
}

fn id_value<'a>(file: &'a Blend<'a>, block: &Block) -> Option<Value<'a>> {
    let value = Value::new(file, block, 0)?;
    let id = if value.ty() == "ID" {
        value
    } else {
        value.field("id")?
    };
    (id.ty() == "ID").then_some(id)
}

/// Merge data-blocks from `source` into `target`.
/// Merge a dependency closure. All addresses in a plan refer to block indices,
/// never bare serialized addresses: unrelated IDs may reuse DATA addresses.
pub fn merge(
    target: &Blend<'_>,
    source: &Blend<'_>,
    path: &str,
    roots: &[u64],
    mode: Mode,
) -> Result<Merge> {
    merge_with(target, source, path, path, roots, mode, |_| {
        Err(Error::Invalid("external library needs a resolver"))
    })
}

/// Load nested LI/ID references through the caller's file policy. `source_path`
/// is the actual source path; `stored_path` may be relative to the destination.
/// No filesystem access is performed by `merge` itself.
pub fn merge_with(
    target: &Blend<'_>,
    source: &Blend<'_>,
    source_path: &str,
    stored_path: &str,
    roots: &[u64],
    mode: Mode,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<Merge> {
    merge_into(target, source, source_path, stored_path, roots, mode, None, &mut read)
}

pub fn merge_into(
    target: &Blend<'_>,
    source: &Blend<'_>,
    source_path: &str,
    stored_path: &str,
    roots: &[u64],
    mode: Mode,
    target_path: Option<&str>,
    read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<Merge> {
    let (file, roots) = merge_document(target, source, source_path, stored_path, roots, mode, target_path, read)?;
    Ok(Merge { bytes: file.into_bytes(Compression::Raw)?, roots })
}

/// Graft the dependency closure onto the target block overlay without
/// serializing it. Relocated headers own their bytes; unchanged DATA blocks
/// can keep a reference to the original source buffer.
pub fn merge_document(
    target: &Blend<'_>,
    source: &Blend<'_>,
    source_path: &str,
    stored_path: &str,
    roots: &[u64],
    mode: Mode,
    target_path: Option<&str>,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<(Blend<'static>, Vec<u64>)> {
    let digest = if mode == Mode::Pack && !roots.is_empty() { Some(packed::source_hash(&read(source_path)?)) } else { None };
    merge_document_hashed(target, source, source_path, stored_path, roots, mode, target_path, digest, &mut read, None)
}

pub fn merge_packed_document(
    target: &Blend<'_>, source: &Blend<'_>, source_path: &str, stored_path: &str,
    roots: &[u64], target_path: Option<&str>, source_hash: u128,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<(Blend<'static>, Vec<u64>)> {
    merge_document_hashed(target, source, source_path, stored_path, roots, Mode::Pack, target_path, Some(source_hash), &mut read, None)
}

pub fn packed_source_hash(bytes: &[u8]) -> u128 { packed::source_hash(bytes) }

pub type ProjectionReader<'a> = dyn FnMut(&str, Projection<'_>) -> Result<Option<Blend<'static>>> + 'a;

/// Merge a selected input and resolve nested libraries using the same projection.
pub fn merge_projected_document(
    target: &Blend<'_>, source: &Blend<'_>, source_path: &str, stored_path: &str,
    roots: &[u64], mode: Mode, target_path: Option<&str>,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>, project: &mut ProjectionReader<'_>,
) -> Result<(Blend<'static>, Vec<u64>)> {
    merge_document_hashed(target, source, source_path, stored_path, roots, mode, target_path, None,
        &mut read, Some(project))
}

fn merge_document_hashed(
    target: &Blend<'_>, source: &Blend<'_>, source_path: &str, stored_path: &str,
    roots: &[u64], mode: Mode, target_path: Option<&str>, digest: Option<u128>,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>>, project: Option<&mut ProjectionReader<'_>>,
) -> Result<(Blend<'static>, Vec<u64>)> {
    let mut out = Output::new(target, target_path);
    let mut context = Context { read, project, visiting: HashSet::new(), imported: HashMap::new() };
    let roots = context.import(&mut out, source, source_path, stored_path, roots, mode, digest, None)?;
    Ok((out.finish()?, roots))
}

/// Replace a previously expanded library, keeping ID addresses used by local records.
pub fn reload(
    target: &Blend<'_>,
    source: &Blend<'_>,
    target_path: &str,
    library: &crate::library::Library,
    source_path: &str,
    read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
    reload_document(target, source, target_path, library, source_path, read)?.into_bytes(Compression::Raw)
}

pub fn reload_document(
    target: &Blend<'_>, source: &Blend<'_>, target_path: &str,
    library: &crate::library::Library, source_path: &str,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<Blend<'static>> {
    let mut out = Output::new(target, Some(target_path));
    let mut old_ids = Vec::new();
    for id in target.linked_ids_from(library.old) {
        let key = (id.library, id.code, id.name);
        out.linked_ids.remove(&key);
        out.replacing.insert(key, id.old);
        old_ids.push(id.old);
    }
    let mut plan = Plan::new(target);
    let mut required = HashSet::new();
    for owner in plan.ids.values().copied().collect::<Vec<_>>() {
        let block = &target.blocks()[owner];
        if id_value(target, block).is_some_and(|id| id.ptr("lib") == 0) {
            local_id_references(&mut plan, owner, |_, _, position| {
                required.insert(target.blocks()[position].old);
                Ok(())
            })?;
        }
    }
    out.replace_existing.extend(old_ids);
    let mut roots = Vec::new();
    for ((_, code, name), old) in &out.replacing {
        if code == "KE" {
            continue;
        }
        if let Some(id) = source.find_id(code, name).filter(|v| v.ptr("id.lib") == 0 && v.ty() != "ID") {
            roots.push(id.old());
        } else if required.contains(old) {
            return Err(Error::Invalid("reloaded library no longer contains a used datablock"));
        }
    }
    roots.sort_unstable();
    let mut context = Context { read: &mut read, project: None, visiting: HashSet::new(), imported: HashMap::new() };
    context.import(&mut out, source, source_path, &library.path, &roots, Mode::Link, None, None)?;
    out.finish()
}

struct Context<'r, 'p> {
    read: &'r mut dyn FnMut(&str) -> Result<Vec<u8>>,
    project: Option<&'r mut ProjectionReader<'p>>,
    visiting: HashSet<String>,
    imported: HashMap<(String, String), u64>,
}
impl Context<'_, '_> {
    fn import(
        &mut self,
        out: &mut Output<'_>,
        source: &Blend<'_>,
        source_path: &str,
        path: &str,
        roots: &[u64],
        mode: Mode,
        digest: Option<u128>,
        packed_source: Option<&[u8]>,
    ) -> Result<Vec<u64>> {
        let target = out.file;
        if roots.is_empty() {
            return Ok(Vec::new());
        }
        if !self.visiting.insert(source_path.to_owned()) {
            return Err(Error::Invalid("cyclic library references"));
        }
        if source.header().pointer_size != target.header().pointer_size
            || source.header().endian != target.header().endian
        {
            return Err(Error::Invalid("incompatible blend pointer layout"));
        }
        let mut plan = Plan::new(source);
        let roots = roots
            .iter()
            .map(|old| plan.id(*old))
            .collect::<Result<Vec<_>>>()?;
        plan.collect(&roots)?;
        let mut linked = HashMap::new();
        let mut external = std::collections::BTreeMap::<String, Vec<(usize, String)>>::new();
        let libraries: HashMap<_, _> = source.libraries().map(|l| (l.old, l)).collect();
        let mut whole_packed = HashMap::new();
        let mut embedded = std::collections::BTreeMap::new();
        for &i in plan.owners.keys() {
            let id = id_value(source, &source.blocks()[i])
                .ok_or(Error::Invalid("missing library ID"))?;
            let lib = id.ptr("lib");
            if lib != 0 {
                let library = libraries.get(&lib)
                    .ok_or(Error::Invalid("missing library for linked ID"))?;
                if library.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0 {
                    let parent = libraries.get(&library.archive_parent)
                        .ok_or(Error::Invalid("packed library archive has no parent"))?;
                    let hash = packed::stored_hash(id).ok_or(Error::Invalid("missing packed ID deep hash"))?;
                    let path = crate::linked::resolve_library_path(Some(source_path), &parent.path);
                    embedded.insert(i, (path, hash));
                    continue;
                }
                let resolved = crate::linked::resolve_library_path(Some(source_path), &library.path);
                if library.packed.is_some() {
                    let payload = library.packed_bytes(source)
                        .ok_or(Error::Invalid("corrupt packed library"))?;
                    whole_packed.insert(resolved.clone(), payload);
                }
                external
                    .entry(resolved)
                    .or_default()
                    .push((i, plan.name(i)?.to_owned()));
            }
        }
        for (resolved, requests) in external {
            let mut missing = Vec::new();
            for (i, name) in requests {
                if let Some(&dest) = self.imported.get(&(resolved.clone(), name.clone())) {
                    linked.insert(i, dest);
                } else {
                    missing.push((i, name));
                }
            }
            if missing.is_empty() {
                continue;
            }
            let whole_packed_source = whole_packed.get(&resolved).copied();
            let (nested, nested_hash) = if let Some(data) = whole_packed_source {
                (Blend::parse(data)?, (mode == Mode::Pack).then(|| packed::source_hash(data)))
            } else {
                let projected = if mode != Mode::Pack && let Some(project) = self.project.as_deref_mut() {
                    let selection: Vec<_> = missing.iter().map(|(_, name)| name.split_at(2)).collect();
                    project(&resolved, Projection::Names(&selection))?
                } else { None };
                if let Some(file) = projected { (file, None) } else {
                    let data = (self.read)(&resolved)?;
                    let nested_hash = (mode == Mode::Pack).then(|| packed::source_hash(&data));
                    let nested = Blend::from_owned(data).map_err(|source| Error::LinkedLibrary {
                        path: resolved.clone(),
                        source: Box::new(source),
                    })?;
                    (nested, nested_hash)
                }
            };
            let targets = missing
                .iter()
                .map(|(_, name)| {
                    let code = &name[..2];
                    let local = nested
                        .ids(code)
                        .find(|v| v.id_name() == &name[2..] && v.ptr("id.lib") == 0)
                        .map(|v| v.old());
                    local
                        .or_else(|| {
                            nested
                                .linked_ids()
                                .find(|l| l.code == code && l.name == name[2..])
                                .map(|l| l.old)
                        })
                        .ok_or(Error::Invalid("missing nested library dependency"))
                })
                .collect::<Result<Vec<_>>>()?;
            let nested_mode = match mode {
                Mode::Append | Mode::AppendWith { recursive: true, .. } | Mode::Pack => mode,
                _ => Mode::Link,
            };
            let mut explicit = Vec::new();
            let mut indirect = Vec::new();
            for (request, target) in missing.into_iter().zip(targets) {
                let explicit_operation = match mode {
                    Mode::AppendWith { recursive: false, .. } => roots.contains(&request.0),
                    Mode::Override => matches!(&request.1[..2], "OB" | "GR"),
                    _ => false,
                };
                if explicit_operation {
                    explicit.push((request, target));
                } else {
                    indirect.push((request, target));
                }
            }
            for (requests, operation) in [(explicit, mode), (indirect, nested_mode)] {
                if requests.is_empty() {
                    continue;
                }
                let targets: Vec<_> = requests.iter().map(|(_, old)| *old).collect();
                let assigned = self.import(out, &nested, &resolved, &resolved, &targets,
                    operation, nested_hash, whole_packed_source)?;
                for (((i, name), _), address) in requests.into_iter().zip(assigned) {
                    self.imported.insert((resolved.clone(), name), address);
                    linked.insert(i, address);
                }
            }
        }
        let external_ids = linked.clone();
        if mode == Mode::Pack {
            let mut known = HashMap::new();
            for (&owner, &dest) in &linked {
                let hash = out.archive_hashes.get(&dest).ok_or(Error::Invalid("packed dependency has no deep hash"))?;
                known.insert(source.blocks()[owner].old, *hash);
            }
            let mut hashes = packed::Hashes::new(source, digest.ok_or(Error::Invalid("missing packed source file hash"))?, known);
            // Follow each requested root in Blender's foreach-ID order before
            // assigning hashes to the remaining serialized dependencies.
            for &owner in &roots { hashes.deep(source.blocks()[owner].old)?; }
            let parent = if plan.owners.len() > linked.len() + embedded.len() {
                Some(out.ensure_library(source_path, path, None)?)
            } else { None };
            let local: Vec<_> = plan.owners.keys().copied()
                .filter(|owner| !linked.contains_key(owner) && !embedded.contains_key(owner)).collect();
            let mut keys = Vec::new();
            for owner in local {
                let block = &source.blocks()[owner];
                let hash = hashes.deep(block.old)?;
                if plan.name(owner)?.starts_with("KE") {
                    keys.push((owner, hash));
                    continue;
                }
                plan.place_packed(out, owner, parent.ok_or(Error::Invalid("missing archive parent"))?,
                    path, hash, None, &mut linked)?;
            }
            for (key, hash) in keys { plan.place_packed_key(out, key, hash, &mut linked)?; }
        }
        let localize_archive = matches!(mode, Mode::Append | Mode::AppendWith { recursive: true, .. });
        let explicitly_appended: HashSet<_> = if matches!(mode, Mode::AppendWith { recursive: false, .. }) {
            roots.iter().filter_map(|owner| embedded.get(owner).map(|(path, _)| path.clone())).collect()
        } else { HashSet::new() };
        let mut embedded_keys = Vec::new();
        for (owner, (path, hash)) in embedded {
            if localize_archive || explicitly_appended.contains(&path) { continue; }
            if plan.name(owner)?.starts_with("KE") {
                embedded_keys.push((owner, hash));
                continue;
            }
            let parent = out.ensure_library(&path, &path, None)?;
            plan.place_packed(out, owner, parent, &path, hash, None, &mut linked)?;
        }
        for (key, hash) in embedded_keys { plan.place_packed_key(out, key, hash, &mut linked)?; }
        if let Mode::AppendWith { reuse_local, .. } = mode {
            plan.reuse_appended(out, source_path, reuse_local, &mut linked)?;
        }
        let has_local_source = plan.owners.keys().any(|i| !linked.contains_key(i) && !plan.archived.contains_key(i));
        let library = if matches!(mode, Mode::Append | Mode::AppendWith { .. } | Mode::Write | Mode::Pack) || !has_local_source {
            0
        } else {
            let address = out.ensure_library(source_path, path, packed_source)?;
            for &i in plan.owners.keys() {
                if linked.contains_key(&i) || plan.archived.contains_key(&i) { continue; }
                let id = plan.name(i)?;
                let key = (address, id[..2].to_owned(), id[2..].to_owned());
                if let Some(&old) = out.linked_ids.get(&key) {
                    if target.block(old).is_some_and(|b| b.code == *b"ID\0\0")
                        && !out.replacing.contains_key(&key)
                    {
                        out.linked_ids.remove(&key);
                        out.replacing.insert(key, old);
                        out.replace_existing.insert(old);
                    } else {
                        linked.insert(i, old);
                    }
                }
            }
            address
        };
        if mode != Mode::Write {
            plan.source_path = source_path;
        }
        plan.append_identity = matches!(mode, Mode::Append | Mode::AppendWith { .. }) && !source_path.is_empty()
            && target.dna().find("LibraryWeakReference").is_some();
        if let Mode::AppendWith { set_fake, clear_asset_data, .. } = mode {
            plan.append_flags = Some((set_fake, clear_asset_data));
        }
        let mapped = match mode {
            Mode::Override | Mode::OverrideSingle | Mode::Localize | Mode::LocalizeInPlace => {
                if matches!(mode, Mode::Override | Mode::OverrideSingle)
                    && roots.iter().any(|root| external_ids.contains_key(root))
                {
                    return Err(Error::Invalid("override needs an ID defined in the selected library"));
                }
                let (linked_map, linked_copied) = plan.allocate(out, library, linked)?;
                let mut local = linked_map.clone();
                let mut selected = HashSet::new();
                for &owner in plan.owners.keys() {
                    if external_ids.contains_key(&owner) {
                        continue;
                    }
                    let name = plan.name(owner)?;
                    if roots.contains(&owner)
                        || (mode == Mode::Override && matches!(&name[..2], "OB" | "GR"))
                    {
                        selected.insert(owner);
                        let key = plan.file.get(plan.file.blocks()[owner].old).map_or(0, |v| v.ptr("key"));
                        if key != 0 {
                            selected.insert(plan.id(key)?);
                        }
                    }
                }
                if mode == Mode::Override {
                    // A dependency that references the editable hierarchy must
                    // also become local, otherwise it would still read the
                    // linked object (e.g. a material driver reading its user).
                    let mut dependents = HashMap::<usize, Vec<usize>>::new();
                    for owner in plan.owners.keys().copied().collect::<Vec<_>>() {
                        if !external_ids.contains_key(&owner) {
                            local_id_references(&mut plan, owner, |_, _, target| {
                                dependents.entry(target).or_default().push(owner);
                                Ok(())
                            })?;
                        }
                    }
                    let mut pending: Vec<_> = selected.iter().copied().collect();
                    while let Some(target) = pending.pop() {
                        if let Some(owners) = dependents.remove(&target) {
                            for owner in owners {
                                if selected.insert(owner) {
                                    pending.push(owner);
                                }
                            }
                        }
                    }
                }
                for owner in selected {
                    if mode == Mode::LocalizeInPlace {
                        let name = plan.name(owner)?;
                        let old = linked_map[&owner];
                        out.replacing.insert((0, name[..2].to_owned(), name[2..].to_owned()), old);
                        out.replace_existing.insert(old);
                    }
                    for i in plan.group(owner) {
                        local.remove(&i);
                    }
                }
                let (local_map, local_copied) = plan.allocate(out, 0, local)?;
                if matches!(mode, Mode::Localize | Mode::LocalizeInPlace) {
                    // Localized assets gain a fake user; other localized IDs have none.
                    plan.append_flags = Some((false, false));
                }
                let overrides = match mode {
                    Mode::Override => Some((&linked_map, false)),
                    Mode::OverrideSingle => Some((&linked_map, true)),
                    _ => None,
                };
                plan.emit(out, 0, &local_map, &local_copied, overrides)?;
                plan.emit(out, library, &linked_map, &linked_copied, None)?;
                local_map
            }
            _ => plan.copy(out, library, linked, None)?,
        };
        let roots = roots.into_iter().map(|i| mapped[&i]).collect();
        self.visiting.remove(source_path);
        Ok(roots)
    }
}

struct Output<'a> {
    file: &'a Blend<'a>,
    used: HashSet<u64>,
    names: HashSet<String>,
    libraries: HashMap<String, u64>,
    archives: HashMap<u64, Vec<u64>>,
    archive_hashes: HashMap<u64, u128>,
    packed_ids: HashMap<u128, u64>,
    packed_keys: HashMap<u64, u64>,
    linked_ids: HashMap<(u64, String, String), u64>,
    replacing: HashMap<(u64, String, String), u64>,
    replace_existing: HashSet<u64>,
    changed_ids: Vec<(u64, Vec<u8>)>,
    deleted_data: Vec<(u64, u64)>,
    appended: Option<HashMap<(String, String), (u64, u64)>>,
    target_path: Option<String>,
    next: u64,
    added: Vec<AddedBlockSpec>,
    current_owner: Option<u64>,
}

impl<'a> Output<'a> {
    fn new(file: &'a Blend<'a>, target_path: Option<&str>) -> Self {
        let names = file
            .blocks()
            .iter()
            .filter(|b| b.code != *b"DATA")
            .filter_map(|b| id_value(file, b))
            .filter(|id| id.ptr("lib") == 0)
            .map(|id| id.string("name").to_owned())
            .collect();
        let mut libraries = HashMap::new();
        let mut archives = HashMap::<u64, Vec<u64>>::new();
        let mut archived = HashSet::new();
        for library in file.libraries() {
            if library.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0 {
                archives.entry(library.archive_parent).or_default().push(library.old);
                archived.insert(library.old);
            } else {
                libraries.entry(crate::linked::resolve_library_path(target_path, &library.path)).or_insert(library.old);
            }
        }
        let mut archive_hashes = HashMap::new();
        let mut packed_ids = HashMap::new();
        let mut packed_keys = HashMap::new();
        let mut linked_ids = HashMap::new();
        for linked in file.linked_ids() {
            if archived.contains(&linked.library)
                && let Some(hash) = file.block(linked.old).and_then(|b| id_value(file, b)).and_then(packed::stored_hash)
            {
                archive_hashes.insert(linked.old, hash);
                packed_ids.entry(hash).or_insert(linked.old);
                if let Some(value) = file.get(linked.old) && value.ptr("key") != 0 {
                    packed_keys.insert(linked.old, value.ptr("key"));
                }
            }
            linked_ids
                .entry((linked.library, linked.code, linked.name))
                .or_insert(linked.old);
        }
        Self {
            file,
            used: file.blocks().iter().map(|b| b.old).collect(),
            names,
            libraries,
            archives,
            archive_hashes,
            packed_ids,
            packed_keys,
            linked_ids,
            replacing: HashMap::new(),
            replace_existing: HashSet::new(),
            changed_ids: Vec::new(),
            deleted_data: Vec::new(),
            appended: None,
            target_path: target_path.map(str::to_owned),
            next: 0x10000,
            added: Vec::new(),
            current_owner: None,
        }
    }
    fn library_payload(&mut self, path: &str) -> Result<(usize, Vec<u8>)> {
        if path.trim().is_empty() || path.contains('\0') { return Err(Error::Invalid("invalid library path")); }
        let sdna = self.ty("Library")?;
        let dna = self.file.dna();
        let mut data = vec![0; dna.structure(sdna).ok_or(Error::Invalid("missing Library SDNA"))?.size];
        let stem = Path::new(path).file_name().and_then(|p| p.to_str()).unwrap_or("Library");
        let capacity = dna.field(self.ty("ID")?, "name").ok_or(Error::Invalid("missing ID name"))?.size;
        let end = stem.floor_char_boundary(stem.len().min(capacity.saturating_sub(3)));
        let name = self.unique(&format!("LI{}", &stem[..end]))?;
        write_text_field(dna, sdna, &mut data, "id.name", &name)?;
        let field = if dna.field(sdna, "filepath").is_some() { "filepath" } else { "name" };
        write_text_field(dna, sdna, &mut data, field, path)?;
        write_int_field(dna, sdna, &mut data, "id.us", 1, self.file.header().endian)?;
        Ok((sdna, data))
    }

    fn ensure_library(&mut self, source_path: &str, path: &str, whole_packed: Option<&[u8]>) -> Result<u64> {
        let key = crate::linked::normalize_library_path(source_path);
        if let Some(&old) = self.libraries.get(&key) { return Ok(old); }
        let address = self.alloc()?;
        let (sdna, mut data) = self.library_payload(path)?;
        if let Some(bytes) = whole_packed {
            let dna = self.file.dna();
            let h = self.file.header();
            let pf = self.alloc()?;
            let raw = self.alloc()?;
            let pf_sdna = self.ty("PackedFile")?;
            let mut header = vec![0; dna.structure(pf_sdna).ok_or(Error::Invalid("missing PackedFile SDNA"))?.size];
            write_ptr_field(dna, sdna, &mut data, "packedfile", pf, h)?;
            let size = i32::try_from(bytes.len()).map_err(|_| Error::Invalid("packed library is too large"))?;
            write_int_field(dna, pf_sdna, &mut header, "size", size as u64, h.endian)?;
            write_ptr_field(dna, pf_sdna, &mut header, "data", raw, h)?;
            self.emit(*b"LI\0\0", address, sdna, 1, data)?;
            self.emit(*b"DATA", pf, pf_sdna, 1, header)?;
            let mut aligned = bytes.to_vec();
            aligned.resize(aligned.len().next_multiple_of(4), 0);
            self.emit(*b"DATA", raw, 0, 1, aligned)?;
        } else {
            self.emit(*b"LI\0\0", address, sdna, 1, data)?;
        }
        self.libraries.insert(key, address);
        Ok(address)
    }

    fn ensure_archive(&mut self, parent: u64, path: &str, code: &str, name: &str) -> Result<u64> {
        let code = code.to_owned();
        let name = name.to_owned();
        if let Some(old) = self.archives.get(&parent).and_then(|archives| archives.iter().copied().find(|&old|
            !self.linked_ids.contains_key(&(old, code.clone(), name.clone()))))
        { return Ok(old); }
        let address = self.alloc()?;
        let (sdna, mut data) = self.library_payload(path)?;
        let h = self.file.header();
        let dna = self.file.dna();
        write_int_field(dna, sdna, &mut data, "flag", u64::from(crate::linked::LIBRARY_FLAG_IS_ARCHIVE), h.endian)?;
        write_ptr_field(dna, sdna, &mut data, "archive_parent_library", parent, h)?;
        self.emit(*b"LI\0\0", address, sdna, 1, data)?;
        self.archives.entry(parent).or_default().push(address);
        Ok(address)
    }

    fn ty(&self, ty: &str) -> Result<usize> {
        self.file
            .dna()
            .find(ty)
            .ok_or(Error::Invalid("missing target SDNA structure"))
    }
    fn alloc(&mut self) -> Result<u64> {
        while !self.used.insert(self.next) {
            self.next = self
                .next
                .checked_add(8)
                .ok_or(Error::Invalid("address space exhausted"))?;
        }
        Ok(self.next)
    }
    fn unique(&mut self, name: &str) -> Result<String> {
        if self.names.insert(name.to_owned()) {
            return Ok(name.to_owned());
        }
        let stem = name
            .rsplit_once('.')
            .filter(|(_, s)| !s.is_empty() && s.bytes().all(|c| c.is_ascii_digit()))
            .map_or(name, |(stem, _)| stem);
        let size = self
            .file
            .dna()
            .field(self.ty("ID")?, "name")
            .ok_or(Error::Invalid("missing ID name"))?
            .size;
        for i in 1..=self.names.len() + 1 {
            let suffix = format!(".{i:03}");
            let end =
                stem.floor_char_boundary(stem.len().min(size.saturating_sub(suffix.len() + 1)));
            let name = format!("{}{suffix}", &stem[..end]);
            if self.names.insert(name.clone()) {
                return Ok(name);
            }
        }
        Err(Error::Invalid("no free ID name"))
    }
    fn emit(
        &mut self,
        code: [u8; 4],
        old: u64,
        sdna: usize,
        count: usize,
        payload: impl Into<BlockPayload>,
    ) -> Result<()> {
        let owner = if code == *b"DATA" {
            Some(self.current_owner.ok_or(Error::Invalid("missing library data owner"))?)
        } else {
            self.current_owner = Some(old);
            None
        };
        self.added.push(AddedBlockSpec { owner, code, old, sdna, count, payload: payload.into() });
        Ok(())
    }

    fn appended(&mut self) -> &mut HashMap<(String, String), (u64, u64)> {
        self.appended.get_or_insert_with(|| {
            let mut ids = HashMap::new();
            for block in self.file.blocks().iter().filter(|block| block.code != *b"DATA") {
                let Some(id) = id_value(self.file, block).filter(|id| id.ptr("lib") == 0 && id.ptr("override_library") == 0) else {
                    continue;
                };
                let Some(weak) = id.follow("library_weak_reference") else { continue; };
                let path = crate::linked::resolve_library_path(self.target_path.as_deref(), weak.string("library_filepath"));
                ids.insert((path, weak.string("library_id_name").to_owned()), (block.old, weak.old()));
            }
            ids
        })
    }

    fn finish(mut self) -> Result<Blend<'static>> {
        let mut file = self.file.clone_shared();
        if !self.replace_existing.is_empty() {
            let mut added = self.added.iter().peekable();
            let mut unchanged = HashSet::new();
            while let Some(id) = added.next() {
                if id.owner.is_some() { continue; }
                if self.replace_existing.contains(&id.old)
                    && !added.peek().is_some_and(|next| next.owner == Some(id.old))
                    && self.file.owned_data(id.old).next().is_none()
                    && let Some(old) = self.file.block(id.old)
                    && (old.code, old.sdna, old.count, self.file.payload(old))
                        == (id.code, id.sdna, id.count, &*id.payload)
                {
                    unchanged.insert(id.old);
                }
            }
            self.added.retain(|id| id.owner.is_some() || !unchanged.contains(&id.old));
            self.replace_existing.retain(|old| !unchanged.contains(old));
            file.apply_delta_in_place(BlockDelta {
                deleted_ids: self.replace_existing.into_iter().collect(),
                ..Default::default()
            })?;
        }
        file.apply_delta_in_place(BlockDelta {
            added: self.added, changed_ids: self.changed_ids, deleted_data: self.deleted_data,
            ..Default::default()
        })?;
        Ok(file)
    }
}

/// Each occurrence is classified by the SDNA declaration that points to it.
/// Only `**field` denotes a raw pointer table. Pixel and vertex data must
/// never be scanned as addresses, even if their bit patterns happen to match.
#[derive(Clone, Copy)]
pub(crate) struct Pointer {
    pub(crate) offset: usize,
    array: bool,
    global: bool,
    clear: bool,
}

pub(crate) fn pointers(dna: &Dna, sdna: usize, base: usize, output: &mut Vec<Pointer>) -> Result<()> {
    enum Step {
        Enter(usize, usize),
        Exit(usize),
        Emit(Pointer),
    }
    let mut stack = vec![Step::Enter(sdna, base)];
    let mut active = HashSet::new();
    while let Some(step) = stack.pop() {
        match step {
            Step::Exit(id) => {
                active.remove(&id);
            }
            Step::Emit(pointer) => output.push(pointer),
            Step::Enter(id, base) => {
                if !active.insert(id) {
                    return Err(Error::Invalid("SDNA nesting cycle"));
                }
                stack.push(Step::Exit(id));
                let st = dna.structure(id).ok_or(Error::Invalid("bad SDNA index"))?;
                for field in st.fields.iter().rev() {
                    let ty = dna.type_name(field.ty);
                    let member = dna.field_name(field);
                    if field.pointer {
                        let clear = st.name == "ID"
                            && matches!(
                                bare_ident(member),
                                "lib" | "next" | "prev" | "newid" | "orig_id" | "override_library"
                                    | "library_weak_reference"
                            );
                        let array = member.starts_with("**");
                        let global = ty == "ID"
                            || dna
                                .find(ty)
                                .and_then(|i| dna.field(i, "id"))
                                .is_some_and(|f| !f.pointer && dna.type_name(f.ty) == "ID");
                        for i in (0..field.count).rev() {
                            stack.push(Step::Emit(Pointer {
                                offset: base + field.offset + i * dna.pointer_size(),
                                array,
                                global,
                                clear,
                            }));
                        }
                    } else if let Some(sub) = dna.find(ty) {
                        let width = dna.type_size(field.ty);
                        if width == 0 {
                            continue;
                        }
                        for i in (0..field.count).rev() {
                            stack.push(Step::Enter(sub, base + field.offset + i * width));
                        }
                    }
                }
            }
        }
    }
    Ok(())
}

type CopyList = Vec<(usize, usize)>;

struct Plan<'a> {
    file: &'a Blend<'a>,
    source_path: &'a str,
    append_identity: bool,
    append_flags: Option<(bool, bool)>,
    archived: HashMap<usize, (u64, u64, u128)>,
    // Global ID and per-owner DATA namespaces.
    ids: HashMap<u64, usize>,
    data: HashMap<(usize, u64), usize>,
    owners: std::collections::BTreeMap<usize, usize>,
    // Source block -> [(byte offset, destination block or null)].
    reloc: HashMap<usize, Vec<(usize, Option<usize>)>>,
    layouts: HashMap<usize, Vec<Pointer>>,
}

impl<'a> Plan<'a> {
    fn new(file: &'a Blend<'a>) -> Self {
        let mut ids = HashMap::new();
        let mut data = HashMap::new();
        let mut owner = 0;
        for (i, b) in file.blocks().iter().enumerate() {
            if b.code == *b"DATA" {
                if b.old != 0 {
                    data.insert((owner, b.old), i);
                }
            } else {
                owner = i;
                if b.old != 0 && id_value(file, b).is_some() {
                    ids.insert(b.old, i);
                }
            }
        }
        Self {
            file,
            source_path: "",
            append_identity: false,
            append_flags: None,
            archived: HashMap::new(),
            ids,
            data,
            owners: Default::default(),
            reloc: HashMap::new(),
            layouts: HashMap::new(),
        }
    }
    fn place_packed(&mut self, out: &mut Output<'_>, owner: usize, parent: u64, path: &str, hash: u128,
        owner_archive: Option<u64>, aliases: &mut HashMap<usize, u64>,
    ) -> Result<()> {
        if owner_archive.is_none() && let Some(&old) = out.packed_ids.get(&hash) {
            aliases.insert(owner, old);
            return Ok(());
        }
        let name = self.name(owner)?;
        let (code, name) = name.split_at(2);
        let archive = match owner_archive {
            Some(archive) => archive,
            None => out.ensure_archive(parent, path, code, name)?,
        };
        let old = out.alloc()?;
        self.archived.insert(owner, (archive, old, hash));
        out.linked_ids.insert((archive, code.to_owned(), name.to_owned()), old);
        out.archive_hashes.insert(old, hash);
        out.packed_ids.entry(hash).or_insert(old);
        Ok(())
    }

    fn place_packed_key(
        &mut self, out: &mut Output<'_>, key: usize, hash: u128, aliases: &mut HashMap<usize, u64>,
    ) -> Result<()> {
        let source = self.file.get(self.file.blocks()[key].old).ok_or(Error::Invalid("missing packed shape key"))?;
        let owner = self.id(source.ptr("from"))?;
        if let Some(&old) = aliases.get(&owner) {
            let key_old = out.packed_keys.get(&old).copied()
                .ok_or(Error::Invalid("reused packed ID is missing its shape key"))?;
            aliases.insert(key, key_old);
            return Ok(());
        }
        let &(archive, owner_old, _) = self.archived.get(&owner)
            .ok_or(Error::Invalid("packed shape key is missing its geometry owner"))?;
        let key_old = out.alloc()?;
        self.archived.insert(key, (archive, key_old, hash));
        out.packed_keys.insert(owner_old, key_old);
        out.archive_hashes.insert(key_old, hash);
        Ok(())
    }

    fn id(&self, old: u64) -> Result<usize> {
        self.ids
            .get(&old)
            .copied()
            .ok_or(Error::Invalid("unknown library ID"))
    }
    fn name(&self, i: usize) -> Result<&'a str> {
        let b = &self.file.blocks()[i];
        let id = id_value(self.file, b).ok_or(Error::Invalid("missing source ID"))?;
        let name = id.string("name");
        if name.len() <= 2
            || !name.as_bytes()[..2].is_ascii()
            || (id.ptr("lib") == 0 && name.as_bytes()[..2] != crate::codec::id_code(b.code)[..2])
            || name.starts_with("LI")
        {
            return Err(Error::Invalid("invalid or unresolved library ID"));
        }
        Ok(name)
    }
    fn group(&self, owner: usize) -> std::ops::Range<usize> {
        let count = self.file.blocks()[owner + 1..]
            .iter()
            .take_while(|b| b.code == *b"DATA")
            .count();
        owner..owner + 1 + count
    }
    fn resolve(&self, owner: usize, addr: u64, global: bool) -> Option<usize> {
        let local = self.data.get(&(owner, addr));
        let global_id = self.ids.get(&addr);
        if global {
            global_id.or(local)
        } else {
            local.or(global_id)
        }
        .copied()
    }
    fn collect(&mut self, roots: &[usize]) -> Result<()> {
        self.collect_if(roots, |_| true)
    }
    fn collect_if(&mut self, roots: &[usize], include: impl Fn(&Block) -> bool) -> Result<()> {
        self.collect_from(roots, 0, include)
    }
    fn collect_from(&mut self, roots: &[usize], resident_library: u64, include: impl Fn(&Block) -> bool) -> Result<()> {
        let file = self.file;
        let h = file.header();
        let root_set: HashSet<usize> = roots.iter().copied().collect();
        let mut queue: VecDeque<_> = roots
            .iter()
            .map(|&i| {
                // Keep parented OB descendants under their topmost ancestor in `roots`
                // so a linked hierarchy shares one `IDOverrideLibrary.hierarchy_root`.
                let mut top = i;
                let mut seen = HashSet::new();
                while seen.insert(top) {
                    let b = &file.blocks()[top];
                    if b.code != *b"OB\0\0" {
                        break;
                    }
                    let Some(parent_addr) = Value::new(file, b, 0).map(|v| v.ptr("parent")) else {
                        break;
                    };
                    if parent_addr == 0 {
                        break;
                    }
                    let Some(&parent_idx) = self.ids.get(&parent_addr) else {
                        break;
                    };
                    if !root_set.contains(&parent_idx) {
                        break;
                    }
                    top = parent_idx;
                }
                (i, top)
            })
            .collect();
        let mut arrays = HashSet::new();
        while let Some((owner, root)) = queue.pop_front() {
            if self.owners.contains_key(&owner) {
                continue;
            }
            self.name(owner)?;
            self.owners.insert(owner, root);
            if id_value(file, &file.blocks()[owner]).is_some_and(|id| {
                id.ptr("lib") != 0 && id.ptr("lib") != resident_library && !id.follow("lib").is_some_and(|library|
                    library.int("flag") as u16 & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0)
            }) {
                continue;
            }
            for i in self.group(owner) {
                let block = &file.blocks()[i];
                if block.sdna == 0 || block.count == 0 {
                    continue;
                }
                if let std::collections::hash_map::Entry::Vacant(entry) =
                    self.layouts.entry(block.sdna)
                {
                    let mut layout = Vec::new();
                    pointers(file.dna(), block.sdna, 0, &mut layout)?;
                    entry.insert(layout);
                }
                let width = block.len / block.count;
                for p in &self.layouts[&block.sdna] {
                    for n in 0..block.count {
                        let at = n * width + p.offset;
                        let src = file
                            .payload(block)
                            .get(at..at + h.pointer_size)
                            .ok_or(Error::Invalid("pointer outside block"))?;
                        let addr = read_ptr(src, h.pointer_size, h.endian);
                        if addr == 0 {
                            continue;
                        }
                        let dest = if p.clear {
                            None
                        } else {
                            self.resolve(owner, addr, p.global && !p.array)
                        };
                        self.reloc.entry(i).or_default().push((at, dest));
                        let Some(dest) = dest else { continue };
                        let target = &file.blocks()[dest];
                        if target.code != *b"DATA" {
                            if include(target) { queue.push_back((dest, root)); }
                        } else if p.array && target.sdna == 0 && arrays.insert(dest) {
                            if !target.len.is_multiple_of(h.pointer_size) {
                                return Err(Error::Invalid("truncated pointer array"));
                            }
                            for (k, word) in file
                                .payload(target)
                                .chunks_exact(h.pointer_size)
                                .enumerate()
                            {
                                let addr = read_ptr(word, h.pointer_size, h.endian);
                                if addr == 0 {
                                    continue;
                                }
                                let to = self
                                    .resolve(owner, addr, p.global)
                                    .ok_or(Error::Invalid("dangling library pointer array"))?;
                                if file.blocks()[to].code != *b"DATA" && include(&file.blocks()[to]) {
                                    queue.push_back((to, root));
                                }
                                self.reloc
                                    .entry(dest)
                                    .or_default()
                                    .push((k * h.pointer_size, Some(to)));
                            }
                        }
                    }
                }
            }
        }
        Ok(())
    }
    fn reuse_appended(
        &self, out: &mut Output<'_>, source_path: &str, reuse: bool,
        mapped: &mut HashMap<usize, u64>,
    ) -> Result<()> {
        let mut known = HashMap::new();
        for &owner in self.owners.keys() {
            if mapped.contains_key(&owner) || self.archived.contains_key(&owner) { continue; }
            let name = self.name(owner)?;
            if !append_reusable(&name[..2]) { continue; }
            let path = (source_path.to_owned(), name.to_owned());
            if let Some((old, weak)) = out.appended().get(&path).copied() {
                known.insert(owner, (path, old, weak));
            }
        }
        let mut eligible = HashSet::new();
        if reuse {
            eligible.extend(known.keys().copied());
            let mut dependents = HashMap::<usize, Vec<usize>>::new();
            let mut dirty = Vec::new();
            for &owner in &eligible {
                let mut open = vec![owner];
                let mut expanded = HashSet::new();
                while let Some(id) = open.pop() {
                    if !expanded.insert(id) { continue; }
                    for block in self.group(id) {
                        for target in self.reloc.get(&block).into_iter().flatten().filter_map(|&(_, target)| target) {
                            if target == owner || !self.owners.contains_key(&target) || mapped.contains_key(&target)
                                || self.archived.contains_key(&target) { continue; }
                            if self.name(target)?.starts_with("KE") {
                                open.push(target);
                            } else if known.contains_key(&target) {
                                dependents.entry(target).or_default().push(owner);
                            } else {
                                dirty.push(owner);
                            }
                        }
                    }
                }
            }
            while let Some(owner) = dirty.pop() {
                if eligible.remove(&owner) { dirty.extend(dependents.remove(&owner).into_iter().flatten()); }
            }
        }
        for (owner, (path, old, weak)) in known {
            if eligible.contains(&owner) {
                mapped.insert(owner, old);
                let source = self.file.get(self.file.blocks()[owner].old);
                if let Some(key) = source.map(|id| id.ptr("key")).filter(|&key| key != 0)
                    && let Some(existing) = out.file.get(old).map(|id| id.ptr("key")).filter(|&key| key != 0)
                {
                    mapped.insert(self.id(key)?, existing);
                }
            } else {
                let block = out.file.block(old).ok_or(Error::Invalid("missing reusable local ID"))?;
                let mut payload = out.file.payload(block).to_vec();
                write_ptr_field(out.file.dna(), block.sdna, &mut payload,
                    "id.library_weak_reference", 0, out.file.header())?;
                out.changed_ids.push((old, payload));
                out.deleted_data.push((old, weak));
                out.appended().remove(&path);
            }
        }
        Ok(())
    }

    fn allocate(
        &self,
        out: &mut Output<'_>,
        library: u64,
        mut map: HashMap<usize, u64>,
    ) -> Result<(HashMap<usize, u64>, CopyList)> {
        let mut copied = Vec::new();
        for (&owner, &root) in &self.owners {
            if map.contains_key(&owner) {
                continue;
            }
            copied.push((owner, root));
            let name = self.name(owner)?;
            let key = (library, name[..2].to_owned(), name[2..].to_owned());
            let old = if let Some(&(_, old, _)) = self.archived.get(&owner) { old }
            else {
                match out.replacing.get(&key) { Some(&old) => old, None => out.alloc()? }
            };
            map.insert(owner, old);
            for i in self.group(owner).skip(1) {
                map.insert(i, out.alloc()?);
            }
        }
        Ok((map, copied))
    }
    fn emit(
        &self,
        out: &mut Output<'_>,
        library: u64,
        map: &HashMap<usize, u64>,
        copied: &CopyList,
        overrides: Option<(&HashMap<usize, u64>, bool)>,
    ) -> Result<()> {
        let h = out.file.header();
        let dna = out.file.dna();
        let mut checked = HashSet::new();
        let mut override_addrs = HashMap::new();
        if overrides.is_some() {
            for &(owner, _) in copied {
                if !self.name(owner)?.starts_with("KE") {
                    override_addrs.insert(owner, out.alloc()?);
                }
            }
        }
        for &(owner, root) in copied {
            let archive = self.archived.get(&owner).filter(|&&(_, old, _)| old == map[&owner]);
            let library = archive.map_or(library, |&(library, _, _)| library);
            let override_addr = override_addrs.get(&owner).copied().unwrap_or(0);
            let weak = if self.append_identity && library == 0
                && append_reusable(&self.name(owner)?[..2])
                && dna.field(out.ty("ID")?, "library_weak_reference").is_some()
            {
                let ty = out.ty("LibraryWeakReference")?;
                let mut payload = vec![0; dna.structure(ty).unwrap().size];
                write_text_field(dna, ty, &mut payload, "library_filepath", self.source_path)?;
                write_text_field(dna, ty, &mut payload, "library_id_name", self.name(owner)?)?;
                Some((out.alloc()?, ty, payload))
            } else {
                None
            };
            for i in self.group(owner) {
                let b = &self.file.blocks()[i];
                let sdna = if b.sdna == 0 {
                    0
                } else {
                    compatible_type(self.file.dna(), dna, b.sdna, &mut checked)?
                };
                let reloc = self.reloc.get(&i).filter(|reloc| !reloc.is_empty());
                let layout = library_layout(self.file.dna(), dna, b.sdna, sdna);
                if i != owner && reloc.is_none() && layout == LibraryLayout::Identical {
                    let payload = self.file.shared_payload_at(i)
                        .ok_or(Error::Invalid("missing library data payload"))?;
                    out.emit(b.code, map[&i], sdna, b.count, payload)?;
                    continue;
                }
                let mut payload = self.file.payload(b).to_vec();
                if let Some(reloc) = reloc {
                    for &(offset, dest) in reloc {
                        let addr = match dest {
                            Some(index) => *map
                                .get(&index)
                                .ok_or(Error::Invalid("missing library dependency"))?,
                            None => 0,
                        };
                        write_ptr(
                            &mut payload[offset..offset + h.pointer_size],
                            addr,
                            h.pointer_size,
                            h.endian,
                        );
                    }
                }
                layout.convert(dna, sdna, &mut payload)?;
                if i == owner {
                    let source = self.name(owner)?;
                    let name = if library == 0 {
                        out.unique(source)?
                    } else {
                        source.to_owned()
                    };
                    write_text_field(dna, sdna, &mut payload, "id.name", &name)?;
                    write_ptr_field(dna, sdna, &mut payload, "id.lib", library, h)?;
                    const PACKED_LINK: u64 = 1 << 15;
                    const INDIRECT_WEAK: u64 = 1 << 11;
                    const FAKE_USER: u64 = 1 << 9;
                    let id = id_value(self.file, b).ok_or(Error::Invalid("missing copied ID"))?;
                    if let Some(&(_, _, hash)) = archive {
                        let bytes = field_mut(dna, sdna, &mut payload, "id.deep_hash")?;
                        if bytes.len() != 16 { return Err(Error::Invalid("invalid packed ID hash storage")); }
                        bytes.copy_from_slice(&packed::hash_bytes(hash));
                        write_int_field(dna, sdna, &mut payload, "id.flag",
                            (id.int("flag") as u64 | PACKED_LINK) & !FAKE_USER, h.endian)?;
                    } else if library != 0 {
                        write_int_field(dna, sdna, &mut payload, "id.flag", id.int("flag") as u64 & !FAKE_USER, h.endian)?;
                    } else if let Ok(bytes) = field_mut(dna, sdna, &mut payload, "id.deep_hash") {
                        bytes.fill(0);
                    }
                    if let Some((address, _, _)) = weak.as_ref() {
                        write_ptr_field(dna, sdna, &mut payload, "id.library_weak_reference", *address, h)?;
                    }
                    if library == 0 {
                        if !self.source_path.is_empty() && matches!(&source[..2], "IM" | "SO" | "VF" | "CF" | "MC" | "VO" | "TX") {
                            let value = Value::new(self.file, b, 0)
                                .ok_or(Error::Invalid("missing copied ID"))?;
                            let path = if value.field("filepath").is_some() { "filepath" }
                                else if matches!(&source[..2], "IM" | "MC" | "VF" | "SO") { "name" }
                                else { "" };
                            if !path.is_empty() && value.string(path).starts_with("//") {
                                let absolute = crate::linked::resolve_library_path(Some(self.source_path), value.string(path));
                                write_text_field(dna, sdna, &mut payload, path, &absolute)?;
                            }
                        }
                        let mut flags = id.int("flag") as u64 & !(PACKED_LINK | INDIRECT_WEAK | (1 << 12));
                        if let Some((fake, clear)) = self.append_flags {
                            let asset = id.ptr("asset_data") != 0 && !clear;
                            let fake = asset || (fake && !matches!(&source[..2], "OB" | "GR"));
                            flags = (flags & !FAKE_USER) | if fake { FAKE_USER } else { 0 };
                            let users = id.int("us") - (id.int("flag") as u64 & FAKE_USER != 0) as i64 + fake as i64;
                            write_int_field(dna, sdna, &mut payload, "id.us", users.max(0) as u64, h.endian)?;
                            if clear {
                                write_ptr_field(dna, sdna, &mut payload, "id.asset_data", 0, h)?;
                            }
                        }
                        if overrides.is_some() && source.starts_with("KE") {
                            flags |= 1 << 12; // Shape keys are virtual overrides of their owner.
                        }
                        write_int_field(dna, sdna, &mut payload, "id.flag", flags, h.endian)?;
                    }
                    if override_addr != 0 {
                        write_ptr_field(dna, sdna, &mut payload, "id.asset_data", 0, h)?;
                        write_int_field(dna, sdna, &mut payload, "id.flag",
                            id.int("flag") as u64 & !(FAKE_USER | PACKED_LINK | INDIRECT_WEAK | (1 << 12)), h.endian)?;
                        write_ptr_field(
                            dna,
                            sdna,
                            &mut payload,
                            "id.override_library",
                            override_addr,
                            h,
                        )?;
                    }
                    if library != 0 {
                        out.linked_ids
                            .entry((library, source[..2].to_owned(), source[2..].to_owned()))
                            .or_insert(map[&i]);
                    }
                }
                out.emit(b.code, map[&i], sdna, b.count, payload)?;
            }
            if let Some((address, ty, payload)) = weak {
                out.emit(*b"DATA", address, ty, 1, payload)?;
            }
            if let Some((linked, standalone)) = overrides.filter(|_| override_addr != 0) {
                let hierarchy_root = if standalone { owner } else { root };
                let payload = make_override_payload(
                    dna, h, linked[&owner], map[&hierarchy_root], standalone,
                )?;
                out.emit(
                    *b"DATA",
                    override_addr,
                    out.ty("IDOverrideLibrary")?,
                    1,
                    payload,
                )?;
            }
        }
        Ok(())
    }
    fn copy(
        &self,
        out: &mut Output<'_>,
        library: u64,
        map: HashMap<usize, u64>,
        overrides: Option<(&HashMap<usize, u64>, bool)>,
    ) -> Result<HashMap<usize, u64>> {
        let (map, copied) = self.allocate(out, library, map)?;
        self.emit(out, library, &map, &copied, overrides)?;
        Ok(map)
    }
}

/// Visit typed ID references in one local block group, including raw `**` tables.
fn local_id_references(
    plan: &mut Plan<'_>,
    owner: usize,
    mut visit: impl FnMut(&Block, usize, usize) -> Result<()>,
) -> Result<()> {
    let file = plan.file;
    let header = file.header();
    let mut arrays = HashMap::new();
    for i in plan.group(owner) {
        let block = &file.blocks()[i];
        if block.sdna == 0 || block.count == 0 {
            continue;
        }
        let layout = match plan.layouts.entry(block.sdna) {
            std::collections::hash_map::Entry::Occupied(entry) => entry.into_mut(),
            std::collections::hash_map::Entry::Vacant(entry) => {
                let mut layout = Vec::new();
                pointers(file.dna(), block.sdna, 0, &mut layout)?;
                entry.insert(layout)
            }
        };
        let width = block.len / block.count;
        for p in layout {
            let is_override = file.dna().structure(block.sdna)
                .is_some_and(|sdna| sdna.name == "IDOverrideLibrary"
                    || sdna.name == "IDOverrideLibraryPropertyOperation");
            for n in 0..block.count {
                let offset = n * width + p.offset;
                let bytes = file.payload(block)
                    .get(offset..offset + header.pointer_size)
                    .ok_or(Error::Invalid("pointer outside block"))?;
                let address = read_ptr(bytes, header.pointer_size, header.endian);
                if address == 0 || p.clear {
                    continue;
                }
                let Some(target) = plan.data.get(&(owner, address))
                    .filter(|_| !p.global || p.array)
                    .or_else(|| plan.ids.get(&address))
                    .copied()
                else {
                    continue;
                };
                if file.blocks()[target].code != *b"DATA" {
                    if !is_override || p.global {
                        visit(block, offset, target)?;
                    }
                } else if p.array && file.blocks()[target].sdna == 0 {
                    arrays.insert(target, p.global);
                }
            }
        }
    }
    for (i, global) in arrays {
        let block = &file.blocks()[i];
        for (n, bytes) in file.payload(block).chunks_exact(header.pointer_size).enumerate() {
            let address = read_ptr(bytes, header.pointer_size, header.endian);
            if let Some(target) = plan.resolve(owner, address, global)
                && file.blocks()[target].code != *b"DATA"
            {
                visit(block, n * header.pointer_size, target)?;
            }
        }
    }
    Ok(())
}

fn object_hierarchy(
    file: &Blend<'_>,
    roots: impl IntoIterator<Item = u64>,
    include: impl Fn(Value<'_>) -> bool,
) -> Vec<u64> {
    let mut children = HashMap::<u64, Vec<u64>>::new();
    for object in file.ids("OB").filter(|&object| include(object)) {
        let parent = object.ptr("parent");
        if parent != 0 {
            children.entry(parent).or_default().push(object.old());
        }
    }
    let mut seen = HashSet::new();
    let mut objects: Vec<_> = roots.into_iter().filter(|&root| seen.insert(root)).collect();
    let mut cursor = 0;
    while let Some(&parent) = objects.get(cursor) {
        if let Some(children) = children.remove(&parent) {
            objects.extend(children.into_iter().filter(|&child| seen.insert(child)));
        }
        cursor += 1;
    }
    objects
}

/// Materialize Blender's linked ID headers while preserving their addresses.
/// A missing source stays a header; an unreadable or invalid source is an error.
pub fn materialize_file_links(
    file: &mut Blend<'static>,
    path: &Path,
    mut read: impl FnMut(&Path) -> std::io::Result<Vec<u8>>,
) -> Result<()> {
    if !file.blocks().iter().any(|block| block.code == *b"ID\0\0") {
        return Ok(());
    }
    use crate::linked::resolve_library_path;

    let Some(name) = path.file_name() else {
        return Ok(());
    };
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let document = dir.canonicalize()?.join(name);
    let document = document.to_string_lossy();
    let library_error = |path: &str, source| Error::LinkedLibrary {
        path: path.to_owned(),
        source: Box::new(source),
    };
    let mut read = |path: &str| {
        read(Path::new(path)).map_err(|source| library_error(path, Error::Io(source)))
    };
    let missing = |err: &Error| {
        matches!(err, Error::LinkedLibrary { source, .. }
            if matches!(source.as_ref(), Error::Io(err) if err.kind() == std::io::ErrorKind::NotFound))
    };
    let mut placeholders = std::collections::BTreeMap::<u64, Vec<_>>::new();
    for id in file.ids("ID") {
        let address = id.ptr("lib");
        if address != 0
            && let Some(code) = id.string("name").get(..2)
        {
            placeholders.entry(address).or_default()
                .push((id.old(), code.to_owned(), id.id_name().to_owned()));
        }
    }
    let hierarchy_references: HashSet<_> = file.ids("OB").filter_map(|object| {
        let over = object.follow("id.override_library")?;
        (over.ptr("hierarchy_root") == object.old() && over.int("flag") & 1 == 0)
            .then(|| over.ptr("reference"))
    }).collect();
    let libraries: Vec<_> = file.libraries().collect();
    for library in libraries {
        if library.flag != 0 || library.archive_parent != 0 {
            continue;
        }
        let Some(ids) = placeholders.remove(&library.old) else {
            continue;
        };
        let resolved = resolve_library_path(Some(&document), &library.path);
        if resolved.is_empty() || resolved == document {
            continue;
        }
        let source = if library.packed.is_some() {
            library.packed_bytes(file)
                .ok_or_else(|| library_error(&resolved, Error::Invalid("corrupt packed library")))
                .and_then(|bytes| Blend::parse(bytes).map_err(|err| library_error(&resolved, err)))?
        } else {
            let bytes = match read(&resolved) {
                Ok(bytes) => bytes,
                Err(err) if missing(&err) => continue,
                Err(err) => return Err(err),
            };
            Blend::from_owned(bytes).map_err(|err| library_error(&resolved, err))?
        };
        let mut hierarchies = Vec::new();
        let roots: Vec<_> = ids.iter().filter_map(|(address, code, name)| {
            if file.block(*address).is_none_or(|b| b.code != *b"ID\0\0") {
                return None;
            }
            let source = source.ids(code)
                .find(|v| v.id_name() == name.as_str() && v.ptr("id.lib") == 0)?.old();
            if code == "OB" && hierarchy_references.contains(address) {
                hierarchies.push(source);
            }
            Some(source)
        }).collect();
        if roots.is_empty() {
            continue;
        }
        let mut roots = roots;
        if !hierarchies.is_empty() {
            let mut known: HashSet<_> = roots.iter().copied().collect();
            roots.extend(object_hierarchy(&source, hierarchies, |object| object.ptr("id.lib") == 0)
                .into_iter().filter(|&address| known.insert(address)));
        }
        match merge_document(
            file, &source, &resolved, &library.path, &roots, Mode::Link, Some(&document), &mut read,
        ) {
            Ok((merged, _)) => *file = merged,
            Err(err) if missing(&err) => continue,
            Err(err @ Error::LinkedLibrary { .. }) => return Err(err),
            Err(err) => return Err(library_error(&resolved, err)),
        }
    }
    Ok(())
}

pub(crate) fn library_stream<'a>(file: &'a Blend<'_>) -> Result<Cow<'a, [u8]>> {
    library_stream_selected(file, &[])
}

pub fn library_stream_selected<'a>(file: &'a Blend<'_>, roots: &[u64]) -> Result<Cow<'a, [u8]>> {
    let Some(chunks) = library_chunks(file, roots)? else {
        return Ok(Cow::Borrowed(file.as_bytes()));
    };
    let mut bytes = Vec::with_capacity(chunks.iter().map(|chunk| chunk.as_ref().len()).sum());
    write_chunks(&chunks, &mut bytes, Compression::Raw)?;
    Ok(Cow::Owned(bytes))
}

pub(crate) fn write_library_stream(file: &Blend<'_>, out: impl std::io::Write, mode: Compression) -> Result<()> {
    let Some(chunks) = library_chunks(file, &[])? else {
        return file.write(out, mode);
    };
    write_chunks(&chunks, out, mode)
}

fn write_chunks(chunks: &[SerializedChunk<'_>], mut out: impl std::io::Write, mode: Compression) -> Result<()> {
    match mode {
        Compression::Raw => {
            for chunk in chunks {
                out.write_all(chunk.as_ref())?;
            }
            Ok(())
        }
        Compression::Zstd => crate::compression::write_zstd_chunks(chunks.iter().map(SerializedChunk::as_ref), None, &[], out),
    }
}

fn library_chunks<'a>(file: &'a Blend<'_>, roots: &[u64]) -> Result<Option<Vec<SerializedChunk<'a>>>> {
    let mut libraries: Vec<_> = file.libraries().collect();
    if libraries.is_empty() && file.linked_ids().next().is_none() {
        return Ok(None);
    }
    let mut seen = HashSet::new();
    for library in &libraries {
        if library.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE == 0
            && !seen.insert(crate::linked::normalize_library_path(&library.path))
        {
            return Err(Error::Invalid("duplicate library path"));
        }
    }
    let by_library: HashMap<_, _> = libraries.iter().map(|lib| (lib.old, lib.flag)).collect();
    let mut identities = HashSet::new();
    let mut ids = HashMap::new();
    let mut has_expanded = false;
    for id in file.linked_ids() {
        if !by_library.contains_key(&id.library) {
            return Err(Error::Invalid("linked ID has no library"));
        }
        if !identities.insert((id.library, id.code.clone(), id.name)) {
            return Err(Error::Invalid("duplicate linked ID name"));
        }
        if by_library[&id.library] & crate::linked::LIBRARY_FLAG_IS_ARCHIVE == 0
            && file.block(id.old).is_some_and(|b| b.code != *b"ID\0\0")
        {
            has_expanded = true;
        }
        ids.insert(id.old, (id.library, id.code));
    }
    let blocks = file.blocks();
   // Blender deserializes members into the most recently declared Library.
   // A member inserted at the end of the document may belong to an earlier
   // archive even though there are no expanded ordinary links to convert.
   if !has_expanded {
       let parents: HashMap<_, _> = libraries.iter().map(|lib| (lib.old, lib.archive_parent)).collect();
       let mut current = 0;
       let mut parent = 0;
       let grouped = blocks.iter().all(|block| {
           if block.code == *b"DATA" { return true; }
           if let Some(&owner) = parents.get(&block.old) {
               current = block.old;
               if owner == 0 { parent = current; }
               return owner == 0 || owner == parent;
           }
           if let Some((owner, _)) = ids.get(&block.old) { return *owner == current; }
           current == 0 || id_value(file, block).is_none()
       });
       if grouped { return Ok(None); }
   }

    let mut plan = Plan::new(file);
    let mut references = HashMap::<u64, (usize, bool)>::new();
    for &old in roots {
        if ids.contains_key(&old) {
            references.insert(old, (1, true));
        }
    }
    let mut owners: Vec<_> = plan.ids.values().copied().collect();
    owners.sort_unstable();
    for owner in owners {
        let old = blocks[owner].old;
        if ids.contains_key(&old) || by_library.contains_key(&old) {
            continue;
        }
        local_id_references(&mut plan, owner, |block, _, target| {
            let old = blocks[target].old;
            if ids.contains_key(&old) {
                let (users, strong) = references.entry(old).or_default();
                *users += 1;
                // View-layer pointers need a placeholder but must not promote an indirect link.
                *strong |= !file.dna().structure(block.sdna)
                    .is_some_and(|ty| matches!(ty.name.as_str(), "Base" | "LayerCollection"));
            }
            Ok(())
        })?;
    }

    let h = file.header();
    let dna = file.dna();
    let sdna = dna.find("ID").ok_or(Error::Invalid("missing ID SDNA"))?;
    let name_size = dna.structure(sdna).ok_or(Error::Invalid("missing ID SDNA"))?.size;
    let mut groups = HashMap::<u64, Vec<usize>>::new();
    let mut out = vec![SerializedChunk::Bytes(file.file_header_bytes())];
    let mut tail = None;
    let mut globals = Vec::new();
    let mut i = 0;
    while i < blocks.len() {
        let block = &blocks[i];
        let group = plan.group(i);
        let old = block.old;
        if matches!(&block.code, b"DNA1" | b"ENDB") {
            tail = Some(i);
            break;
        }
        if let Some((library, code)) = ids.get(&old) {
            let archived = by_library[library] & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0;
            if block.code == *b"ID\0\0" || archived || references.contains_key(&old) {
                if !archived && block.code != *b"ID\0\0" && plural_for_code(code).is_empty() {
                    return Err(Error::Invalid("local data directly references a non-linkable ID"));
                }
                groups.entry(*library).or_default().push(i);
            }
        } else if block.code == *b"GLOB" {
            globals.push(group.clone());
        } else if !by_library.contains_key(&old) {
            file.append_serialized_blocks(group.clone(), &mut out)?;
        }
        i = group.end;
    }
    let archive_parents: HashSet<_> = libraries.iter().map(|lib| lib.archive_parent).collect();
    let index: HashMap<_, _> = blocks.iter().enumerate().filter(|(_, b)| b.code == *b"LI\0\0")
        .map(|(i, b)| (b.old, i)).collect();
    libraries.sort_by_key(|lib| (index.get(&if lib.archive_parent == 0 { lib.old } else { lib.archive_parent })
        .copied().unwrap_or(usize::MAX), lib.archive_parent != 0));
    for library in libraries {
        let members = groups.remove(&library.old).unwrap_or_default();
        if members.is_empty() && library.packed.is_none() && !archive_parents.contains(&library.old) {
            continue;
        }
        let group = plan.group(index[&library.old]);
        let b = &blocks[group.start];
        let mut payload = file.payload(b).to_vec();
        write_int_field(dna, b.sdna, &mut payload, "id.us", members.len().max(1) as u64, h.endian)?;
        out.push(file.serialized_block_header(group.start)?);
        out.push(SerializedChunk::Owned(payload));
        file.append_serialized_blocks(group.start + 1..group.end, &mut out)?;
        for i in members {
            let source = &blocks[i];
            if source.code == *b"ID\0\0" || library.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0 {
                file.append_serialized_blocks(plan.group(i), &mut out)?;
                continue;
            }
            let id = id_value(file, source).ok_or(Error::Invalid("missing linked ID"))?;
            let mut payload = vec![0; name_size];
            write_text_field(dna, sdna, &mut payload, "name", id.string("name"))?;
            write_ptr_field(dna, sdna, &mut payload, "lib", library.old, h)?;
            const INDIRECT_WEAK_LINK: u64 = 1 << 11;
            let (users, strong) = references[&source.old];
            let flag = (id.int("flag") as u64 & !INDIRECT_WEAK_LINK)
                | if strong { 0 } else { INDIRECT_WEAK_LINK };
            write_int_field(dna, sdna, &mut payload, "flag", flag, h.endian)?;
            write_int_field(dna, sdna, &mut payload, "us", users as u64, h.endian)?;
            write_int_field(dna, sdna, &mut payload, "session_uid", id.int("session_uid") as u64, h.endian)?;
            let block = Block {
                code: *b"ID\0\0", sdna, count: 1, len: payload.len(), start: 0, old: source.old,
            };
            out.push(SerializedChunk::Header(block.encoded(h)?));
            out.push(SerializedChunk::Owned(payload));
        }
    }
    for group in globals {
        file.append_serialized_blocks(group, &mut out)?;
    }
    if let Some(tail) = tail {
        file.append_serialized_blocks(tail..blocks.len(), &mut out)?;
    }
    Ok(Some(out))
}

/// Make an archived ID editable without reopening the archive parent's file.
pub fn derive_archived_id(
    file: &Blend<'_>, old: u64, source_path: &str, mode: Mode,
) -> Result<(Blend<'static>, u64)> {
    let mut plan = Plan::new(file);
    plan.source_path = source_path;
    let root = plan.id(old)?;
    let value = file.get(old).ok_or(Error::Invalid("packed ID is missing"))?;
    let mut selection = vec![root];
    if value.ptr("key") != 0 { selection.push(plan.id(value.ptr("key"))?); }
    plan.collect_if(&selection, |_| false)?;
    let mut out = Output::new(file, None);
    let mut preserve = HashMap::new();
    for &owner in plan.reloc.values().flatten().filter_map(|(_, dest)| dest.as_ref()) {
        let block = &file.blocks()[owner];
        if block.code != *b"DATA" && !selection.contains(&owner) {
            preserve.insert(owner, block.old);
        }
    }
    if mode == Mode::LocalizeInPlace {
        for &owner in &selection {
            let name = plan.name(owner)?;
            let old = file.blocks()[owner].old;
            out.replacing.insert((0, name[..2].to_owned(), name[2..].to_owned()), old);
            out.replace_existing.insert(old);
        }
    }
    let (map, copies) = plan.allocate(&mut out, 0, preserve)?;
    if matches!(mode, Mode::Localize | Mode::LocalizeInPlace) {
        plan.append_flags = Some((false, false));
    }
    let originals = selection.iter().map(|&index| (index, file.blocks()[index].old)).collect();
    let overrides = matches!(mode, Mode::Override | Mode::OverrideSingle)
        .then_some((&originals, mode == Mode::OverrideSingle));
    if selection.len() > 1 {
        // Shape keys are a dependent root in the stream, but belong to the
        // editable copy of their owner rather than to a separate hierarchy.
        plan.owners.insert(selection[1], root);
    }
    plan.emit(&mut out, 0, &map, &copies, overrides)?;
    Ok((out.finish()?, map[&root]))
}

/// Whether localization can retain the ID address without retargeting linked users.
pub fn can_localize_in_place(file: &Blend<'_>, old: u64) -> Result<bool> {
    let Some(target) = file.get(old).filter(|id| id.ty() != "ID") else { return Ok(false) };
    let key = target.ptr("key");
    let mut plan = Plan::new(file);
    let owners: Vec<_> = plan.ids.values().copied().collect();
    for owner in owners {
        let block = &file.blocks()[owner];
        if block.old == 0 || block.old == old || block.old == key {
            continue;
        }
        let Some(id) = id_value(file, block) else { continue };
        if id.ptr("override_library") != 0
            && id.follow("override_library").is_some_and(|over| over.ptr("reference") == old)
        {
            return Ok(false);
        }
        if id.ptr("lib") == 0 {
            continue;
        }
        if block.code == *b"ID\0\0" {
            // The placeholder's dependencies are in its source file, not this document.
            return Ok(false);
        }
        let mut used = false;
        local_id_references(&mut plan, owner, |_, _, index| {
            let dest = file.blocks()[index].old;
            used |= dest == old || (key != 0 && dest == key);
            Ok(())
        })?;
        if used {
            return Ok(false);
        }
    }
    Ok(true)
}

mod apidata;
mod override_resync;
pub use apidata::{apidata_owned_subtree, apidata_references};
pub use override_resync::{resident_override_hierarchy, unchanged_override_members};

/// Remap local usages on shared backing, optionally retargeting override references.
pub fn remap_local_document(
    file: &Blend<'_>, replacements: &HashMap<u64, u64>, retarget_overrides: bool,
) -> Result<Option<Blend<'static>>> {
    if replacements.is_empty() { return Ok(None); }
    let mut plan = Plan::new(file);
    let owners: Vec<_> = plan.ids.values().copied().collect();
    let header = file.header();
    let mut delta = BlockDelta::default();
    for owner in owners {
        if id_value(file, &file.blocks()[owner]).is_none_or(|id| id.ptr("lib") != 0) {
            continue;
        }
        let mut changed = HashMap::new();
        local_id_references(&mut plan, owner, |block, offset, target| {
            if !retarget_overrides && file.dna().structure(block.sdna)
                .is_some_and(|s| s.name.starts_with("IDOverrideLibrary")) { return Ok(()); }
            if let Some(&replacement) = replacements.get(&file.blocks()[target].old) {
                let payload = changed.entry((block.code, block.old)).or_insert_with(|| file.payload(block).to_vec());
                write_ptr(&mut payload[offset..offset + header.pointer_size], replacement, header.pointer_size, header.endian);
            }
            Ok(())
        })?;
        for ((code, old), bytes) in changed {
            if code == *b"DATA" { delta.changed_data.push((file.blocks()[owner].old, old, bytes)); }
            else { delta.changed_ids.push((old, bytes)); }
        }
    }
    if delta.changed_ids.is_empty() && delta.changed_data.is_empty() { return Ok(None); }
    let mut updated = file.clone_shared();
    updated.apply_delta_in_place(delta)?;
    Ok(Some(updated))
}

/// Set the original file recorded in an autosave, or clear it for a regular save.
pub fn save_recovery_filepath<'a>(file: &'a Blend<'a>, path: Option<&str>) -> Result<Option<Blend<'static>>> {
    let Some(g) = file.blocks().iter().find(|b| b.code == *b"GLOB") else { return Ok(None); };
    let field = if file.dna().field(g.sdna,"filepath").is_some() { "filepath" } else { "filename" };
    let Some(gv) = Value::new(file,g,0).filter(|v| v.field(field).is_some()) else { return Ok(None); };
    let path = path.unwrap_or("");
    if gv.string(field) == path { return Ok(None); }
    let mut updated = file.clone_shared();
    let mut payload = file.payload(g).to_vec();
    write_text_field(file.dna(),g.sdna,&mut payload,field,path)?;
    updated.replace_file_global(payload)?;
    Ok(Some(updated))
}

/// Clear the content of a startup Main without dropping its scenes or layout.
pub fn empty_startup(file: &mut Blend<'static>) -> Result<()> {
    let keep = |b: &Block| matches!(&crate::codec::id_code(b.code)[..2], b"SC" | b"WM" | b"WS" | b"SR");
    let mut plan = Plan::new(file);
    let mut delta = BlockDelta::default();
    let mut survivors = Vec::new();
    for &index in plan.ids.values() {
        let block = &file.blocks()[index];
        if keep(block) { survivors.push(index); }
        else { delta.deleted_ids.push(block.old); }
    }
    let header = file.header();
    for index in survivors {
        let mut payloads = std::collections::BTreeMap::new();
        local_id_references(&mut plan, index, |block, offset, target| {
            if !keep(&file.blocks()[target]) {
                let bytes = &mut payloads.entry(block.old)
                    .or_insert_with(|| (block.code, file.payload(block).to_vec())).1;
                bytes[offset..offset+header.pointer_size].fill(0);
            }
            Ok(())
        })?;
        let owner = file.blocks()[index].old;
        for (old,(code,bytes)) in payloads {
            if code == *b"DATA" { delta.changed_data.push((owner,old,bytes)); }
            else { delta.changed_ids.push((old,bytes)); }
        }
    }
    file.apply_delta_in_place(delta)
}

/// Keep the existing layout while replacing Main. UI dependencies outside the
/// retained window, workspace and screen IDs are looked up in the incoming file.
pub fn reuse_layout(incoming: &Blend<'_>, prior: &Blend<'_>, incoming_path: &str, prior_path: &str) -> Result<Blend<'static>> {
    let is_ui = |b: &Block| matches!(&crate::codec::id_code(b.code)[..2], b"WM" | b"WS" | b"SR");
    let mut plan = Plan::new(prior);
    let mut roots = plan.ids.values().copied().filter(|&i| is_ui(&prior.blocks()[i])).collect::<Vec<_>>();
    roots.sort_unstable();
    if roots.is_empty() {
        return Ok(incoming.clone_shared());
    }
    let h = incoming.header();
    if h.endian != prior.header().endian || h.pointer_size != prior.header().pointer_size {
        return Err(Error::Invalid("layout has a different byte order or pointer width"));
    }

    plan.collect_if(&roots, is_ui)?;
    // The window manager owns the hook, but the active layout is DATA owned by
    // its workspace. Ordinary ID-local relocation does not resolve this link.
    for &owner in &roots {
        if &prior.blocks()[owner].code[..2] != b"WM" { continue; }
        for i in plan.group(owner).skip(1) {
            let hook = &prior.blocks()[i];
            if hook.count != 1 || prior.dna().structure(hook.sdna).is_none_or(|ty| ty.name != "WorkSpaceInstanceHook") {
                continue;
            }
            let Some(workspace) = prior.dna().field(hook.sdna, "active") else { continue; };
            let Some(layout) = prior.dna().field(hook.sdna, "act_layout") else { continue; };
            let read = |offset| read_ptr(&prior.payload(hook)[offset..offset + h.pointer_size], h.pointer_size, h.endian);
            let target = plan.ids.get(&read(workspace.offset))
                .and_then(|&workspace| plan.data.get(&(workspace, read(layout.offset))))
                .copied();
            if let Some(target) = target
                && let Some((_, destination)) = plan.reloc.get_mut(&i).into_iter().flatten().find(|(offset, _)| *offset == layout.offset)
            {
                *destination = Some(target);
            }
        }
    }
    let mut out = Output::new(incoming, Some(incoming_path));
    for b in incoming.blocks().iter().filter(|b| is_ui(b)) {
        out.replace_existing.insert(b.old);
        if let Some(id) = id_value(incoming, b) {
            out.names.remove(id.string("name"));
        }
    }
    let mut remapped = HashMap::new();
    let from = prior.libraries().into_iter().map(|l| (
        l.old, crate::linked::resolve_library_path(Some(prior_path), &l.path),
    )).collect::<HashMap<_, _>>();
    let scene = incoming.ids("GLOB").next().and_then(|g| g.follow("curscene"))
        .or_else(|| incoming.ids("SC").next());
    let scene_old = scene.map_or(0, |s| s.old());
    let names = incoming.blocks().iter().filter(|b| b.code != *b"DATA")
        .filter_map(|b| id_value(incoming, b).filter(|id| id.ptr("lib")==0)
            .map(|id| (id.string("name"), b.old)))
        .collect::<HashMap<_, _>>();
    for &index in plan.reloc.values().flatten().filter_map(|(_, index)| index.as_ref()) {
        if plan.owners.contains_key(&index) || prior.blocks()[index].code == *b"DATA" { continue; }
        remapped.entry(index).or_insert_with(|| {
            let Some(id) = id_value(prior, &prior.blocks()[index]) else { return 0; };
            let name = id.string("name");
            if let Some(path) = from.get(&id.ptr("lib")) {
                if let (Some(&lib), Some((code, name))) = (out.libraries.get(path), name.split_at_checked(2)) {
                    return out.linked_ids.get(&(lib, code.to_owned(), name.to_owned())).copied().unwrap_or(0);
                }
                return 0;
            }
            names.get(name).copied().unwrap_or(if name.starts_with("SC") { scene_old } else { 0 })
        });
    }
    let (mapped, copied) = plan.allocate(&mut out, 0, remapped)?;
    plan.emit(&mut out, 0, &mapped, &copied, None)?;

    // A scene may have the same name but a different layer list in the new file.
    let scene_names = incoming.ids("SC").map(|sc| (sc.old(), sc)).collect::<HashMap<_, _>>();
    for entry in &mut out.added {
        if entry.code != *b"DATA" || incoming.dna().structure(entry.sdna).is_none_or(|s| s.name != "wmWindow") || entry.count != 1 {
            continue;
        }
        let Some(field) = incoming.dna().field(entry.sdna, "scene") else { continue; };
        let mut payload = vec![0; entry.payload.len()];
        entry.payload.read_at(0, &mut payload).ok_or(Error::Invalid("truncated window payload"))?;
        let addr = read_ptr(&payload[field.offset..field.offset+field.size], h.pointer_size, h.endian);
        let Some(sc) = scene_names.get(&addr).copied().or(scene) else { continue; };
        let Some(view) = incoming.dna().field(entry.sdna, "view_layer_name") else { continue; };
        let name = &payload[view.offset..view.offset+view.size];
        let name = std::str::from_utf8(name.split(|&b| b==0).next().unwrap_or_default()).unwrap_or("");
        if addr == sc.old() && sc.list("view_layers").any(|vl| vl.string("name")==name) { continue; }
        write_ptr_field(incoming.dna(), entry.sdna, &mut payload, "scene", sc.old(), h)?;
        if let Some(first) = sc.list("view_layers").next() {
            write_text_field(incoming.dna(), entry.sdna, &mut payload, "view_layer_name", first.string("name"))?;
        }
        entry.payload = payload.into();
    }

    let g = incoming.blocks().iter().find(|b| b.code == *b"GLOB");
    let kept_screen = prior.ids("GLOB").next().map_or(0, |g| g.ptr("curscreen"));
    let new_screen = plan.ids.get(&kept_screen).and_then(|i| mapped.get(i)).copied()
        .or_else(|| roots.iter().find(|&&i| &crate::codec::id_code(prior.blocks()[i].code)[..2]==b"SR").and_then(|i| mapped.get(i)).copied())
        .unwrap_or(0);
    let mut result = out.finish()?;
    if let Some(g) = g {
        let mut payload = incoming.payload(g).to_vec();
        write_ptr_field(incoming.dna(), g.sdna, &mut payload, "curscreen", new_screen, h)?;
        result.replace_file_global(payload)?;
    }
    Ok(result)
}

pub(crate) fn compatible_type(
    src: &Dna,
    dst: &Dna,
    sdna: usize,
    checked: &mut HashSet<usize>,
) -> Result<usize> {
    let st = src
        .structure(sdna)
        .ok_or(Error::Invalid("bad source type"))?;
    let target = dst
        .find(&st.name)
        .ok_or(Error::Invalid("missing destination type"))?;
    if !checked.insert(sdna) {
        return Ok(target);
    }
    let other = dst.structure(target).unwrap();
    let layout = library_layout(src, dst, sdna, target);
    let remove = if let LibraryLayout::RemoveAssetWebpage(offset) = layout { Some(offset) } else { None };
    let insert = if let LibraryLayout::InsertAssetWebpage(offset) = layout { Some(offset) } else { None };
    if st.size + 8 * usize::from(insert.is_some()) != other.size + 8 * usize::from(remove.is_some())
        || st.fields.len() + usize::from(insert.is_some()) != other.fields.len() + usize::from(remove.is_some())
    {
        return Err(Error::IncompatibleSdnaField {
            structure: st.name.clone(),
            source_member: format!("{} bytes", st.size),
            destination_member: format!("{} bytes", other.size),
        });
    }
    let source = st.fields.iter().filter(|field| remove != Some(field.offset));
    let destination = other.fields.iter().filter(|field| insert != Some(field.offset));
    for (a, b) in source.zip(destination) {
        if a.offset == b.offset && layout == LibraryLayout::NodeIdentifierPadding(a.offset) {
            continue;
        }
        let source_offset = a.offset - 8 * usize::from(remove.is_some_and(|offset| a.offset > offset));
        let destination_offset = b.offset - 8 * usize::from(insert.is_some_and(|offset| b.offset > offset));
        if source_offset != destination_offset
            || a.size != b.size
            || a.count != b.count
            || a.pointer != b.pointer
            || src.field_name(a) != dst.field_name(b)
            || src.type_name(a.ty) != dst.type_name(b.ty)
        {
            return Err(Error::IncompatibleSdnaField {
                structure: st.name.clone(),
                source_member: src.field_name(a).to_owned(),
                destination_member: dst.field_name(b).to_owned(),
            });
        }
        if !a.pointer
            && let Some(sub) = src.find(src.type_name(a.ty))
        {
            compatible_type(src, dst, sub, checked)?;
        }
    }
    Ok(target)
}
// Stock 5.3.1 uses these four bytes as padding; Baku's canonical schema has
// the earlier node identifier cache in the same slot. Never import padding as
// a live field or write a cache value into a destination's padding.
fn node_identifier_padding(src: &Dna, dst: &Dna, source: usize, target: usize) -> Option<usize> {
    if src.structure(source)?.name != "bNodeTree" || dst.structure(target)?.name != "bNodeTree" {
        return None;
    }
    let find = |dna: &Dna, sdna, name, ty, count| {
        dna.field(sdna, name)
            .filter(|field| !field.pointer && field.size == 4 && field.count == count
                && dna.type_name(field.ty) == ty)
            .map(|field| field.offset)
    };
    let seed = |dna, sdna| find(dna, sdna, "next_node_identifier_seed", "int", 1);
    let pad = |dna, sdna| find(dna, sdna, "_pad[4]", "char", 4);
    if let Some(offset) = seed(src, source) {
        (seed(dst, target).is_none() && pad(dst, target) == Some(offset)).then_some(offset)
    } else if let Some(offset) = seed(dst, target) {
        (pad(src, source) == Some(offset)).then_some(offset)
    } else {
        None
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LibraryLayout {
    Identical,
    NodeIdentifierPadding(usize),
    InsertAssetWebpage(usize),
    RemoveAssetWebpage(usize),
}

fn library_layout(src: &Dna, dst: &Dna, source: usize, target: usize) -> LibraryLayout {
    match src.structure(source).map(|st| st.name.as_str()) {
        Some("bNodeTree") => node_identifier_padding(src, dst, source, target)
            .map_or(LibraryLayout::Identical, LibraryLayout::NodeIdentifierPadding),
        Some("AssetMetaData") => {
            let webpage = |dna: &Dna, ty| dna.field(ty, "webpage")
                .filter(|f| f.pointer && f.size == 8 && f.count == 1 && dna.type_name(f.ty) == "char")
                .map(|f| f.offset);
            match (webpage(src, source), webpage(dst, target)) {
                (Some(offset), None) => LibraryLayout::RemoveAssetWebpage(offset),
                (None, Some(offset)) => LibraryLayout::InsertAssetWebpage(offset),
                _ => LibraryLayout::Identical,
            }
        }
        _ => LibraryLayout::Identical,
    }
}

impl LibraryLayout {
    fn convert(self, dst: &Dna, ty: usize, payload: &mut Vec<u8>) -> Result<()> {
        if self == Self::Identical { return Ok(()); }
        let size = dst.structure(ty).unwrap().size;
        let source_size = match self {
            Self::InsertAssetWebpage(_) => size - 8,
            Self::RemoveAssetWebpage(_) => size + 8,
            _ => size,
        };
        if !payload.len().is_multiple_of(source_size) {
            return Err(Error::Invalid("incompatible SDNA payload size"));
        }
        let count = payload.len() / source_size;
        match self {
            Self::NodeIdentifierPadding(offset) => {
                for row in payload.chunks_exact_mut(size) {
                    row[offset..offset + 4].fill(0);
                }
            }
            Self::InsertAssetWebpage(offset) => {
                payload.resize(count * size, 0);
                for row in (0..count).rev() {
                    let src = row * source_size;
                    let dst = row * size;
                    payload.copy_within(src + offset..src + source_size, dst + offset + 8);
                    payload.copy_within(src..src + offset, dst);
                    payload[dst + offset..dst + offset + 8].fill(0);
                }
            }
            Self::RemoveAssetWebpage(offset) => {
                for row in 0..count {
                    let src = row * source_size;
                    let dst = row * size;
                    payload.copy_within(src..src + offset, dst);
                    payload.copy_within(src + offset + 8..src + source_size, dst + offset);
                }
                payload.truncate(count * size);
            }
            Self::Identical => {}
        }
        Ok(())
    }
}

// Preferences also copy typed records between independent SDNA tables.
pub(crate) fn convert_compatible_payload(
    src: &Dna, dst: &Dna, source: usize, target: usize, payload: &mut Vec<u8>,
) -> Result<()> {
    library_layout(src, dst, source, target).convert(dst, target, payload)
}

fn read_ptr(bytes: &[u8], _width: usize, _e: Endian) -> u64 {
    u64::from_le_bytes(bytes.try_into().unwrap())
}

fn write_ptr(dst: &mut [u8], value: u64, width: usize, _e: Endian) {
    dst.copy_from_slice(&value.to_le_bytes()[..width]);
}
fn bare_ident(name: &str) -> &str {
    name.trim_start_matches('*')
        .split('[')
        .next()
        .unwrap_or_default()
}
fn field_mut<'a>(
    dna: &Dna,
    mut sdna: usize,
    mut payload: &'a mut [u8],
    path: &str,
) -> Result<&'a mut [u8]> {
    let mut fields = path.split('.').peekable();
    while let Some(name) = fields.next() {
        let field = dna
            .field(sdna, name)
            .ok_or(Error::Invalid("missing SDNA field"))?;
        payload = payload
            .get_mut(field.offset..field.offset + field.size)
            .ok_or(Error::Invalid("field outside block"))?;
        if fields.peek().is_some() {
            if field.pointer {
                return Err(Error::Invalid("expected inline record"));
            }
            sdna = dna
                .find(dna.type_name(field.ty))
                .ok_or(Error::Invalid("missing inline type"))?;
        }
    }
    Ok(payload)
}
fn write_int_field(
    dna: &Dna,
    sdna: usize,
    dst: &mut [u8],
    path: &str,
    value: u64,
    e: Endian,
) -> Result<()> {
    let field = field_mut(dna, sdna, dst, path)?;
    if !matches!(field.len(), 1 | 2 | 4 | 8) {
        return Err(Error::Invalid("bad integer field"));
    }
    write_ptr(field, value, field.len(), e);
    Ok(())
}
fn write_ptr_field(
    dna: &Dna,
    sdna: usize,
    dst: &mut [u8],
    path: &str,
    value: u64,
    h: Header,
) -> Result<()> {
    let field = field_mut(dna, sdna, dst, path)?;
    if field.len() != h.pointer_size {
        return Err(Error::Invalid("bad pointer field"));
    }
    write_ptr(field, value, h.pointer_size, h.endian);
    Ok(())
}
fn write_text_field(dna: &Dna, sdna: usize, dst: &mut [u8], path: &str, text: &str) -> Result<()> {
    let field = field_mut(dna, sdna, dst, path)?;
    if text.len() >= field.len() || text.contains('\0') {
        return Err(Error::Invalid("invalid or oversized ID name/path"));
    }
    field.fill(0);
    field[..text.len()].copy_from_slice(text.as_bytes());
    Ok(())
}
fn make_override_payload(
    dna: &Dna, h: Header, reference: u64, root: u64, standalone: bool,
) -> Result<Vec<u8>> {
    let sdna = dna
        .find("IDOverrideLibrary")
        .ok_or(Error::Invalid("missing IDOverrideLibrary"))?;
    let mut bytes = vec![0; dna.structure(sdna).unwrap().size];
    write_ptr_field(dna, sdna, &mut bytes, "reference", reference, h)?;
    write_ptr_field(dna, sdna, &mut bytes, "hierarchy_root", root, h)?;
    if standalone {
        write_int_field(dna, sdna, &mut bytes, "flag", 1, h.endian)?;
    }
    Ok(bytes)
}

fn block_group(file: &Blend<'_>, owner: usize) -> std::ops::Range<usize> {
    let count = file.blocks()[owner + 1..]
        .iter()
        .take_while(|b| b.code == *b"DATA")
        .count();
    owner..owner + 1 + count
}

fn field_slice<'a>(
    dna: &Dna,
    mut sdna: usize,
    mut payload: &'a [u8],
    path: &str,
) -> Option<&'a [u8]> {
    let mut fields = path.split('.').peekable();
    while let Some(name) = fields.next() {
        let field = dna.field(sdna, name)?;
        payload = payload.get(field.offset..field.offset + field.size)?;
        if fields.peek().is_some() {
            if field.pointer {
                return None;
            }
            sdna = dna.find(dna.type_name(field.ty))?;
        }
    }
    Some(payload)
}

/// Mask out all pointer fields and any embedded `ID` header inside `payload`
/// so two SDNA blocks can be compared purely by their authored non-pointer data.
fn normalize_block_for_diff(
    dna: &Dna,
    block: &Block,
    payload: &[u8],
    layouts: &mut HashMap<usize, Vec<Pointer>>,
) -> Vec<u8> {
    let mut out = payload.to_vec();
    if block.sdna == 0 || block.count == 0 {
        return out;
    }
    let ptrs = layouts.entry(block.sdna).or_insert_with(|| {
        let mut v = Vec::new();
        let _ = pointers(dna, block.sdna, 0, &mut v);
        v
    });
    let width = block.len / block.count;
    let ptr_size = dna.pointer_size();
    let id_range = dna.structure(block.sdna).and_then(|st| {
        if st.name == "ID" {
            Some((0usize, st.size))
        } else {
            dna.field(block.sdna, "id")
                .filter(|f| !f.pointer && dna.type_name(f.ty) == "ID")
                .map(|f| (f.offset, f.size))
        }
    });
    for n in 0..block.count {
        let base = n * width;
        if let Some((off, len)) = id_range
            && let Some(slice) = out.get_mut(base + off..base + off + len)
        {
            slice.fill(0);
        }
        for p in ptrs.iter() {
            if let Some(slice) = out.get_mut(base + p.offset..base + p.offset + ptr_size) {
                slice.fill(0);
            }
        }
    }
    out
}

/// Collect all `DATA` block indices inside `owner`'s group reachable from `root_addr`.
fn collect_data_subgraph(
    file: &Blend<'_>,
    owner: usize,
    root_addr: u64,
    layouts: &mut HashMap<usize, Vec<Pointer>>,
) -> Vec<usize> {
    if root_addr == 0 {
        return Vec::new();
    }
    let group = block_group(file, owner);
    let mut by_addr: HashMap<u64, usize> = HashMap::new();
    for idx in group.start + 1..group.end {
        let b = &file.blocks()[idx];
        if b.old != 0 {
            by_addr.insert(b.old, idx);
        }
    }
    let Some(&start_idx) = by_addr.get(&root_addr) else {
        return Vec::new();
    };
    let h = file.header();
    let dna = file.dna();
    let mut visited = HashSet::new();
    let mut order = Vec::new();
    let mut queue = VecDeque::new();
    visited.insert(start_idx);
    queue.push_back(start_idx);
    while let Some(idx) = queue.pop_front() {
        order.push(idx);
        let b = &file.blocks()[idx];
        if b.sdna == 0 || b.count == 0 {
            continue;
        }
        let ptrs = layouts.entry(b.sdna).or_insert_with(|| {
            let mut v = Vec::new();
            let _ = pointers(dna, b.sdna, 0, &mut v);
            v
        });
        let width = b.len / b.count;
        let payload = file.payload(b);
        for n in 0..b.count {
            for p in ptrs.iter() {
                let at = n * width + p.offset;
                let Some(src) = payload.get(at..at + h.pointer_size) else {
                    continue;
                };
                let addr = read_ptr(src, h.pointer_size, h.endian);
                if addr == 0 {
                    continue;
                }
                if let Some(&next) = by_addr.get(&addr)
                    && visited.insert(next)
                {
                    queue.push_back(next);
                }
            }
        }
    }
    order
}

/// DATA addresses owned by `owner` and reachable from one of its pointers.
pub fn owned_data_subgraph<'a>(file: &'a Blend<'_>, owner: u64, root: u64) -> impl Iterator<Item = u64> + 'a {
    let blocks = file.blocks();
    let indices = blocks.iter().position(|block| block.old == owner && block.code != *b"DATA")
        .map_or_else(Vec::new, |index| collect_data_subgraph(file, index, root, &mut HashMap::new()));
    indices.into_iter().map(|index| blocks[index].old)
}

fn data_subgraphs_equal(
    file: &Blend<'_>,
    owner_a: usize,
    root_a: u64,
    owner_b: usize,
    root_b: u64,
    layouts: &mut HashMap<usize, Vec<Pointer>>,
) -> bool {
    if root_a == 0 && root_b == 0 {
        return true;
    }
    if root_a == 0 || root_b == 0 {
        return false;
    }
    let sub_a = collect_data_subgraph(file, owner_a, root_a, layouts);
    let sub_b = collect_data_subgraph(file, owner_b, root_b, layouts);
    if sub_a.len() != sub_b.len() {
        return false;
    }
    let dna = file.dna();
    for (&ia, &ib) in sub_a.iter().zip(&sub_b) {
        let ba = &file.blocks()[ia];
        let bb = &file.blocks()[ib];
        if ba.sdna != bb.sdna || ba.count != bb.count || ba.len != bb.len {
            return false;
        }
        let na = normalize_block_for_diff(dna, ba, file.payload(ba), layouts);
        let nb = normalize_block_for_diff(dna, bb, file.payload(bb), layouts);
        if na != nb {
            return false;
        }
    }
    true
}

/// `(old_addr, sdna, count, payload)` for a relocated `DATA` block copy.
type ClonedDataBlock = (u64, usize, usize, Vec<u8>);

/// Copy a `DATA` block subgraph from `old_owner`'s group, allocating fresh non-colliding
/// addresses and relocating internal `DATA` pointers (plus optional global ID remaps).
fn clone_data_subgraph(
    file: &Blend<'_>,
    old_owner: usize,
    root_addr: u64,
    alloc: &mut impl FnMut() -> Result<u64>,
    id_remap: &HashMap<u64, u64>,
    layouts: &mut HashMap<usize, Vec<Pointer>>,
) -> Result<Option<(u64, Vec<ClonedDataBlock>)>> {
    let nodes = collect_data_subgraph(file, old_owner, root_addr, layouts);
    if nodes.is_empty() {
        return Ok(None);
    }
    let h = file.header();
    let dna = file.dna();
    let mut addr_map: HashMap<u64, u64> = HashMap::with_capacity(nodes.len());
    for &idx in &nodes {
        let old = file.blocks()[idx].old;
        addr_map.insert(old, alloc()?);
    }
    let mut emitted = Vec::with_capacity(nodes.len());
    for &idx in &nodes {
        let b = &file.blocks()[idx];
        let mut payload = file.payload(b).to_vec();
        if b.sdna != 0 && b.count != 0 {
            let ptrs = layouts.entry(b.sdna).or_insert_with(|| {
                let mut v = Vec::new();
                let _ = pointers(dna, b.sdna, 0, &mut v);
                v
            });
            let width = b.len / b.count;
            for n in 0..b.count {
                for p in ptrs.iter() {
                    let at = n * width + p.offset;
                    let Some(src) = payload.get(at..at + h.pointer_size) else {
                        continue;
                    };
                    let addr = read_ptr(src, h.pointer_size, h.endian);
                    if addr == 0 {
                        continue;
                    }
                    let mapped = addr_map
                        .get(&addr)
                        .copied()
                        .or_else(|| id_remap.get(&addr).copied());
                    if let Some(new_addr) = mapped {
                        write_ptr(
                            &mut payload[at..at + h.pointer_size],
                            new_addr,
                            h.pointer_size,
                            h.endian,
                        );
                    }
                }
            }
        }
        emitted.push((addr_map[&b.old], b.sdna, b.count, payload));
    }
    Ok(Some((addr_map[&root_addr], emitted)))
}

/// Collect `DATA` block indices inside `owner`'s group that are targeted by a `**field`
/// pointer-array declaration (e.g. `Mesh.mat` or `Object.mat`, where `sdna == 0` holds raw
/// 64-bit ID pointers rather than authored scalar/vertex bytes).
fn collect_pointer_array_blocks(
    file: &Blend<'_>,
    owner: usize,
    layouts: &mut HashMap<usize, Vec<Pointer>>,
) -> HashSet<usize> {
    let group = block_group(file, owner);
    let mut by_addr: HashMap<u64, usize> = HashMap::new();
    for idx in group.start + 1..group.end {
        let b = &file.blocks()[idx];
        if b.old != 0 {
            by_addr.insert(b.old, idx);
        }
    }
    let h = file.header();
    let dna = file.dna();
    let mut arrays = HashSet::new();
    for idx in group {
        let b = &file.blocks()[idx];
        if b.sdna == 0 || b.count == 0 {
            continue;
        }
        let ptrs = layouts.entry(b.sdna).or_insert_with(|| {
            let mut v = Vec::new();
            let _ = pointers(dna, b.sdna, 0, &mut v);
            v
        });
        let width = b.len / b.count;
        let payload = file.payload(b);
        for n in 0..b.count {
            for p in ptrs.iter().filter(|p| p.array) {
                let at = n * width + p.offset;
                let Some(src) = payload.get(at..at + h.pointer_size) else {
                    continue;
                };
                let addr = read_ptr(src, h.pointer_size, h.endian);
                if addr != 0
                    && let Some(&target_idx) = by_addr.get(&addr)
                    && file.blocks()[target_idx].sdna == 0
                {
                    arrays.insert(target_idx);
                }
            }
        }
    }
    arrays
}

/// Canonical linked identity for an address in a raw pointer table: local override IDs
/// resolve to their `IDOverrideLibrary.reference` so they compare equal to the linked
/// snapshot's pointer to the same datablock.
fn canonical_id_address(file: &Blend<'_>, addr: u64) -> Option<u64> {
    if addr == 0 {
        return None;
    }
    let value = file.get(addr)?;
    let id = if value.ty() == "ID" {
        value
    } else {
        value.field("id").filter(|id| id.ty() == "ID")?
    };
    let reference = id
        .follow("override_library")
        .map(|over| over.ptr("reference"))
        .unwrap_or(0);
    Some(if reference != 0 { reference } else { addr })
}

/// Compare two raw pointer-table blocks (e.g. `Mesh.mat`, `Curves.mat`, `Object.mat`)
/// by resolved target ID identity rather than relocated local vs linked addresses.
fn pointer_arrays_match(file: &Blend<'_>, ov_idx: usize, ref_idx: usize) -> bool {
    let h = file.header();
    let ov_payload = file.payload(&file.blocks()[ov_idx]);
    let ref_payload = file.payload(&file.blocks()[ref_idx]);
    if ov_payload.len() != ref_payload.len() || !ov_payload.len().is_multiple_of(h.pointer_size) {
        return false;
    }
    for (a, b) in ov_payload
        .chunks_exact(h.pointer_size)
        .zip(ref_payload.chunks_exact(h.pointer_size))
    {
        let va = read_ptr(a, h.pointer_size, h.endian);
        let vb = read_ptr(b, h.pointer_size, h.endian);
        if va == vb {
            continue;
        }
        if (va == 0) != (vb == 0) {
            return false;
        }
        match (
            canonical_id_address(file, va),
            canonical_id_address(file, vb),
        ) {
            (Some(ca), Some(cb)) if ca == cb => {}
            // Non-ID DATA targets are relocated per copy; preserve prior opaque handling.
            (None, None) => {}
            _ => return false,
        }
    }
    true
}

/// Check whether a local override data ID (`ME`, `MA`, `NT`, `CA`, `LA`, etc.) was
/// locally modified compared to its stored linked reference snapshot `ref_owner`.
fn is_override_locally_modified(
    file: &Blend<'_>,
    ov_owner: usize,
    ref_owner: usize,
    layouts: &mut HashMap<usize, Vec<Pointer>>,
) -> bool {
    let ov_block = &file.blocks()[ov_owner];
    let ref_block = &file.blocks()[ref_owner];
    let Some(ov_val) = Value::new(file, ov_block, 0) else {
        return true;
    };
    if let Some(over) = ov_val.follow("id.override_library")
        && over.ptr("properties.first") != 0
    {
        return true;
    }
    if ov_block.sdna != ref_block.sdna
        || ov_block.count != ref_block.count
        || ov_block.len != ref_block.len
    {
        return true;
    }
    let dna = file.dna();
    let na = normalize_block_for_diff(dna, ov_block, file.payload(ov_block), layouts);
    let nb = normalize_block_for_diff(dna, ref_block, file.payload(ref_block), layouts);
    if na != nb {
        return true;
    }
    let ov_ptr = ov_val.ptr("id.override_library");
    let skip: HashSet<usize> = collect_data_subgraph(file, ov_owner, ov_ptr, layouts)
        .into_iter()
        .collect();
    let ov_ptr_arrays = collect_pointer_array_blocks(file, ov_owner, layouts);
    let ref_ptr_arrays = collect_pointer_array_blocks(file, ref_owner, layouts);
    let ov_group = block_group(file, ov_owner);
    let ref_group = block_group(file, ref_owner);
    let ov_data: Vec<usize> = (ov_group.start + 1..ov_group.end)
        .filter(|idx| !skip.contains(idx))
        .collect();
    let ref_data: Vec<usize> = (ref_group.start + 1..ref_group.end).collect();
    if ov_data.len() != ref_data.len() {
        return true;
    }
    for (&ia, &ib) in ov_data.iter().zip(&ref_data) {
        let ba = &file.blocks()[ia];
        let bb = &file.blocks()[ib];
        if ba.sdna != bb.sdna || ba.count != bb.count || ba.len != bb.len {
            return true;
        }
        // Raw pointer tables (e.g. `Mesh.mat`) store relocated local vs linked ID addresses;
        // compare their resolved target identity so material-slot edits are preserved.
        if ov_ptr_arrays.contains(&ia) && ref_ptr_arrays.contains(&ib) {
            if !pointer_arrays_match(file, ia, ib) {
                return true;
            }
            continue;
        }
        let na = normalize_block_for_diff(dna, ba, file.payload(ba), layouts);
        let nb = normalize_block_for_diff(dna, bb, file.payload(bb), layouts);
        if na != nb {
            return true;
        }
    }
    false
}

/// Reload all reachable linked `Library` (`LI`) datablocks from disk relative to `doc_path`
/// and resync local `IDOverrideLibrary` datablocks against the fresh masters while preserving
/// local override edits (transforms, animation data, visibility, custom properties, etc.).
///
/// Returns `Ok(None)` when `target` contains no linked libraries or none could be opened.
pub fn reload_libraries(target: &Blend<'_>, doc_path: &Path) -> Result<Option<Vec<u8>>> {
    let doc_canon = std::fs::canonicalize(doc_path).ok();
    reload_libraries_with(target, Some(doc_path), |resolved| {
        if let Some(ref dc) = doc_canon
            && std::fs::canonicalize(resolved).ok().as_ref() == Some(dc)
        {
            return Ok(None);
        }
        match std::fs::read(resolved) {
            Ok(bytes) => Ok(Some(bytes)),
            Err(err) if err.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(err) => Err(Error::Io(err)),
        }
    })
}

/// Reload reachable linked libraries using a caller-supplied file loader `read`.
/// Returning `Ok(None)` from `read` skips an unavailable library gracefully.
pub fn reload_libraries_with(
    target: &Blend<'_>,
    doc_path: Option<&Path>,
    mut read: impl FnMut(&str) -> Result<Option<Vec<u8>>>,
) -> Result<Option<Vec<u8>>> {
    let doc_str = doc_path.and_then(|p| p.to_str());
    let mut loaded_libs: Vec<(u64, Vec<u8>)> = Vec::new();
    for lib in target.libraries() {
        // A packed source is authoritative, and a virtual archive is not an
        // independent file that can be refreshed from disk.
        if lib.packed.is_some()
            || lib.archive_parent != 0
            || lib.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0
        {
            continue;
        }
        let resolved = crate::linked::resolve_library_path(doc_str, &lib.path);
        if resolved.is_empty() {
            continue;
        }
        if let Some(bytes) = read(&resolved)? {
            loaded_libs.push((lib.old, bytes));
        }
    }
    if loaded_libs.is_empty() {
        return Ok(None);
    }

    let h = target.header();
    let dna = target.dna();

    let mut parsed_libs: Vec<(u64, Blend<'_>)> = Vec::new();
    for (lib_old, bytes) in &loaded_libs {
        let src = Blend::parse(bytes)?;
        if src.header().pointer_size != h.pointer_size || src.header().endian != h.endian {
            continue;
        }
        parsed_libs.push((*lib_old, src));
    }
    if parsed_libs.is_empty() {
        return Ok(None);
    }

    // Index existing linked IDs belonging to loaded libraries and local overrides referencing them.
    let loaded_set: HashSet<u64> = parsed_libs.iter().map(|(old, _)| *old).collect();
    let mut linked_by_lib: HashMap<u64, HashMap<(String, String), usize>> = HashMap::new();
    let mut linked_owner_by_addr: HashMap<u64, (u64, usize)> = HashMap::new();
    // (lib_old, hierarchy_root) -> Vec<(target_ov_idx, target_ref_idx, code, name)>
    #[allow(clippy::type_complexity)]
    let mut overrides_by_hierarchy: HashMap<(u64, u64), Vec<(usize, usize, String, String)>> =
        HashMap::new();

    for (i, b) in target.blocks().iter().enumerate() {
        if b.code == *b"DATA" {
            continue;
        }
        let Some(id) = id_value(target, b) else {
            continue;
        };
        let lib_ptr = id.ptr("lib");
        if lib_ptr != 0 && loaded_set.contains(&lib_ptr) {
            let full = id.string("name");
            if full.len() > 2 && full.as_bytes()[..2].is_ascii() {
                let code = full[..2].to_owned();
                let name = full[2..].to_owned();
                linked_by_lib
                    .entry(lib_ptr)
                    .or_default()
                    .insert((code, name), i);
                linked_owner_by_addr.insert(b.old, (lib_ptr, i));
            }
        }
    }
    for (i, b) in target.blocks().iter().enumerate() {
        if b.code == *b"DATA" {
            continue;
        }
        let Some(id) = id_value(target, b) else {
            continue;
        };
        if id.ptr("lib") != 0 {
            continue;
        }
        let Some(over) = id.follow("override_library") else {
            continue;
        };
        let ref_addr = over.ptr("reference");
        let Some(&(lib_old, ref_idx)) = linked_owner_by_addr.get(&ref_addr) else {
            continue;
        };
        let ref_id = id_value(target, &target.blocks()[ref_idx]);
        let Some(ref_id) = ref_id else {
            continue;
        };
        let ref_full = ref_id.string("name");
        if ref_full.len() <= 2 {
            continue;
        }
        let hier = over.ptr("hierarchy_root");
        let root_key = if hier != 0 { hier } else { b.old };
        overrides_by_hierarchy
            .entry((lib_old, root_key))
            .or_default()
            .push((
                i,
                ref_idx,
                ref_full[..2].to_owned(),
                ref_full[2..].to_owned(),
            ));
    }

    let mut used: HashSet<u64> = target.blocks().iter().map(|b| b.old).collect();
    let mut next_addr: u64 = 0x10000;
    let mut alloc = || -> Result<u64> {
        while !used.insert(next_addr) {
            next_addr = next_addr
                .checked_add(8)
                .ok_or(Error::Invalid("address space exhausted"))?;
        }
        Ok(next_addr)
    };

    let mut replacements = HashMap::new();
    let mut replacement_blocks = Vec::new();
    let mut new_overrides = Vec::new();
    let mut new_links = Vec::new();
    let mut target_layouts: HashMap<usize, Vec<Pointer>> = HashMap::new();
    let mut any_reloaded = false;

    let emit_block = |buf: &mut Vec<u8>,
                      code: [u8; 4],
                      old: u64,
                      sdna: usize,
                      count: usize,
                      payload: &[u8]|
     -> Result<()> {
        let block = Block {
            code,
            old,
            sdna,
            count,
            len: payload.len(),
            start: 0,
        };
        buf.extend(block.encode(h)?);
        buf.extend_from_slice(payload);
        Ok(())
    };

    for (lib_old, source) in &parsed_libs {
        let Some(existing_linked) = linked_by_lib.get(lib_old) else {
            continue;
        };
        // Match existing linked IDs in `target` to fresh IDs in `source`.
        let mut matched_roots: Vec<usize> = Vec::new();
        for (code, name) in existing_linked.keys() {
            let found = source
                .blocks()
                .iter()
                .enumerate()
                .find(|(_, b)| {
                    b.code != *b"DATA"
                        && id_value(source, b).is_some_and(|id| {
                            id.ptr("lib") == 0
                                && id.string("name").starts_with(code.as_str())
                                && &id.string("name")[2..] == name.as_str()
                        })
                })
                .or_else(|| {
                    source.blocks().iter().enumerate().find(|(_, b)| {
                        b.code != *b"DATA"
                            && id_value(source, b).is_some_and(|id| {
                                id.string("name").starts_with(code.as_str())
                                    && &id.string("name")[2..] == name.as_str()
                            })
                    })
                })
                .map(|(idx, _)| idx);
            if let Some(src_idx) = found
                && !matched_roots.contains(&src_idx)
            {
                matched_roots.push(src_idx);
            }
        }
        if matched_roots.is_empty() {
            continue;
        }
        let mut plan = Plan::new(source);
        plan.collect(&matched_roots)?;
        let mut checked = HashSet::new();

        // Build linked_map: reuse existing linked ID addresses in `target` for address stability.
        let mut linked_map: HashMap<usize, u64> = HashMap::new();
        for &src_owner in plan.owners.keys() {
            let full = plan.name(src_owner)?;
            let key = (full[..2].to_owned(), full[2..].to_owned());
            let owner_addr = if let Some(&t_idx) = existing_linked.get(&key) {
                target.blocks()[t_idx].old
            } else {
                alloc()?
            };
            linked_map.insert(src_owner, owner_addr);
            for d in plan.group(src_owner).skip(1) {
                linked_map.insert(d, alloc()?);
            }
        }

        // Emit fresh linked reference blocks.
        for &src_owner in plan.owners.keys() {
            let prior = linked_owner_by_addr.get(&linked_map[&src_owner]).map(|&(_, index)| index);
            let out = if prior.is_some() { &mut replacement_blocks } else { &mut new_links };
            let start = out.len();
            for i in plan.group(src_owner) {
                let b = &source.blocks()[i];
                let mut payload = source.payload(b).to_vec();
                let sdna = if b.sdna == 0 {
                    0
                } else {
                    compatible_type(source.dna(), dna, b.sdna, &mut checked)?
                };
                if let Some(reloc) = plan.reloc.get(&i) {
                    for &(offset, dest) in reloc {
                        let addr = match dest {
                            Some(index) => *linked_map
                                .get(&index)
                                .ok_or(Error::Invalid("missing library dependency"))?,
                            None => 0,
                        };
                        write_ptr(
                            &mut payload[offset..offset + h.pointer_size],
                            addr,
                            h.pointer_size,
                            h.endian,
                        );
                    }
                }
                convert_compatible_payload(source.dna(), dna, b.sdna, sdna, &mut payload)?;
                if i == src_owner {
                    let src_name = plan.name(src_owner)?;
                    write_text_field(dna, sdna, &mut payload, "id.name", src_name)?;
                    write_ptr_field(dna, sdna, &mut payload, "id.lib", *lib_old, h)?;
                    if let Some(existing) = target.block(linked_map[&src_owner])
                        && let Some(id) = id_value(target, existing)
                    {
                        // Users belong to this document, not the freshly loaded library.
                        write_int_field(dna, sdna, &mut payload, "id.us", id.int("us") as u64, h.endian)?;
                    }
                }
                emit_block(out, b.code, linked_map[&i], sdna, b.count, &payload)?;
            }
            if let Some(index) = prior
                && replacements.insert(index, start..out.len()).is_some()
            {
                return Err(Error::Invalid("duplicate ID address"));
            }
        }

        // Resync every local override hierarchy referencing this library.
        let mut hier_keys: Vec<(u64, u64)> = overrides_by_hierarchy
            .keys()
            .copied()
            .filter(|(l, _)| l == lib_old)
            .collect();
        hier_keys.sort_unstable();

        // Index all existing local overrides for this library so cross-hierarchy references
        // (e.g. a shared material or a separately-rooted parent from the same library) reuse
        // their existing local override instead of being duplicated into every hierarchy.
        let mut lib_ov_by_name: HashMap<(String, String), Vec<u64>> = HashMap::new();
        for &hk in &hier_keys {
            for &(t_ov_idx, _, ref code, ref name) in &overrides_by_hierarchy[&hk] {
                lib_ov_by_name
                    .entry((code.clone(), name.clone()))
                    .or_default()
                    .push(target.blocks()[t_ov_idx].old);
            }
        }
        let mut src_owner_by_name: HashMap<(String, String), usize> = HashMap::new();
        for &src_owner in plan.owners.keys() {
            let full = plan.name(src_owner)?;
            src_owner_by_name.insert((full[..2].to_owned(), full[2..].to_owned()), src_owner);
        }

        for hier_key in hier_keys {
            let hier_root_old = hier_key.1;
            let entries = &overrides_by_hierarchy[&hier_key];
            // Map (code, name) -> (target_ov_idx, target_ref_idx)
            let mut ov_by_name: HashMap<(String, String), (usize, usize)> = HashMap::new();
            let mut ref_to_ov_addr: HashMap<u64, u64> = HashMap::new();
            for &(t_ov_idx, t_ref_idx, ref code, ref name) in entries {
                ov_by_name.insert((code.clone(), name.clone()), (t_ov_idx, t_ref_idx));
                ref_to_ov_addr.insert(
                    target.blocks()[t_ref_idx].old,
                    target.blocks()[t_ov_idx].old,
                );
            }

            // Collect only `src_owner`s belonging to this hierarchy plus any newly-added
            // transitive dependencies in the updated master.
            let mut hier_emit: Vec<usize> = Vec::new();
            let mut hier_seen: HashSet<usize> = HashSet::new();
            let mut hier_queue: VecDeque<usize> = VecDeque::new();
            let mut local_map: HashMap<usize, u64> = HashMap::new();
            // The queue's order is the order of the new addresses: seed it in file order, so
            // reloading the same files always gives the same bytes.
            let mut seeds: Vec<usize> = ov_by_name
                .keys()
                .filter_map(|key| src_owner_by_name.get(key).copied())
                .collect();
            seeds.sort_unstable();
            for src_owner in seeds {
                if hier_seen.insert(src_owner) {
                    hier_queue.push_back(src_owner);
                }
            }
            while let Some(src_owner) = hier_queue.pop_front() {
                let full = plan.name(src_owner)?;
                let key = (full[..2].to_owned(), full[2..].to_owned());
                if let Some(&(t_ov_idx, _)) = ov_by_name.get(&key) {
                    local_map.insert(src_owner, target.blocks()[t_ov_idx].old);
                } else if let Some(others) = lib_ov_by_name.get(&key)
                    && others.len() == 1
                {
                    // Owned by a sibling override hierarchy of the same library; point to it
                    // without emitting a duplicate copy here.
                    local_map.insert(src_owner, others[0]);
                    continue;
                } else {
                    local_map.insert(src_owner, alloc()?);
                }
                hier_emit.push(src_owner);
                for d in plan.group(src_owner).skip(1) {
                    local_map.insert(d, alloc()?);
                }
                for i in plan.group(src_owner) {
                    if let Some(reloc) = plan.reloc.get(&i) {
                        for &(_, dest) in reloc {
                            if let Some(dep) = dest
                                && plan.owners.contains_key(&dep)
                                && hier_seen.insert(dep)
                            {
                                hier_queue.push_back(dep);
                            }
                        }
                    }
                }
            }
            hier_emit.sort_unstable();

            for src_owner in hier_emit {
                let full = plan.name(src_owner)?;
                let code = &full[..2];
                let key = (code.to_owned(), full[2..].to_owned());
                let existing = ov_by_name.get(&key).copied();

                // For non-OB/GR data IDs that were explicitly modified locally in target,
                // keep the local override untouched (updating only IDOverrideLibrary.reference).
                if let Some((t_ov_idx, t_ref_idx)) = existing
                    && !matches!(code, "OB" | "GR")
                    && is_override_locally_modified(
                        target,
                        t_ov_idx,
                        t_ref_idx,
                        &mut target_layouts,
                    )
                {
                    continue;
                }

                // Prepare fresh source owner block + fresh DATA blocks relocated via `local_map`.
                let owner_block = &source.blocks()[src_owner];
                let owner_sdna =
                    compatible_type(source.dna(), dna, owner_block.sdna, &mut checked)?;
                let mut owner_payload = source.payload(owner_block).to_vec();
                if let Some(reloc) = plan.reloc.get(&src_owner) {
                    for &(offset, dest) in reloc {
                        let addr = match dest {
                            Some(index) => *local_map
                                .get(&index)
                                .ok_or(Error::Invalid("missing local override dependency"))?,
                            None => 0,
                        };
                        write_ptr(
                            &mut owner_payload[offset..offset + h.pointer_size],
                            addr,
                            h.pointer_size,
                            h.endian,
                        );
                    }
                }

                convert_compatible_payload(source.dna(), dna, owner_block.sdna, owner_sdna, &mut owner_payload)?;

                // Preserve existing local override ID name if present.
                let local_name = existing
                    .and_then(|(t_ov_idx, _)| id_value(target, &target.blocks()[t_ov_idx]))
                    .map(|id| id.string("name").to_owned())
                    .unwrap_or_else(|| full.to_owned());
                write_text_field(dna, owner_sdna, &mut owner_payload, "id.name", &local_name)?;
                write_ptr_field(dna, owner_sdna, &mut owner_payload, "id.lib", 0, h)?;

                let mut extra_data: Vec<(u64, usize, usize, Vec<u8>)> = Vec::new();

                // For Object (`OB`) overrides, overlay all locally edited fields and DATA subgraphs
                // (transforms, animation data `adt`, visibility, local parent, custom properties,
                // object-linked material overrides, armature pose) onto the fresh master Object.
                if code == "OB"
                    && let Some((t_ov_idx, t_ref_idx)) = existing
                {
                    let old_ov_b = &target.blocks()[t_ov_idx];
                    let old_ref_b = &target.blocks()[t_ref_idx];
                    let old_ov_payload = target.payload(old_ov_b);
                    let old_ref_payload = target.payload(old_ref_b);

                    const OB_INLINE_FIELDS: &[&str] = &[
                        "loc",
                        "dloc",
                        "rot",
                        "drot",
                        "quat",
                        "dquat",
                        "rotAxis",
                        "rotAngle",
                        "drotAxis",
                        "drotAngle",
                        "rotmode",
                        "scale",
                        "size",
                        "dscale",
                        "obmat",
                        "parentinv",
                        "visibility_flag",
                        "restrictflag",
                        "partype",
                        "parsubstr",
                        "col",
                        "empty_drawsize",
                        "empty_drawtype",
                        "pass_index",
                    ];
                    for &field_path in OB_INLINE_FIELDS {
                        if let (Some(ov_bytes), Some(ref_bytes)) = (
                            field_slice(dna, old_ov_b.sdna, old_ov_payload, field_path),
                            field_slice(dna, old_ref_b.sdna, old_ref_payload, field_path),
                        ) && ov_bytes != ref_bytes
                            && let Ok(dst) =
                                field_mut(dna, owner_sdna, &mut owner_payload, field_path)
                            && dst.len() == ov_bytes.len()
                        {
                            dst.copy_from_slice(ov_bytes);
                        }
                    }

                    if let (Some(old_ov_val), Some(old_ref_val)) = (
                        Value::new(target, old_ov_b, 0),
                        Value::new(target, old_ref_b, 0),
                    ) {
                        // Local parent override.
                        let ov_parent = old_ov_val.ptr("parent");
                        let ref_parent = old_ref_val.ptr("parent");
                        let expected_parent = ref_to_ov_addr
                            .get(&ref_parent)
                            .copied()
                            .unwrap_or(ref_parent);
                        if ov_parent != expected_parent {
                            let _ = write_ptr_field(
                                dna,
                                owner_sdna,
                                &mut owner_payload,
                                "parent",
                                ov_parent,
                                h,
                            );
                        }

                        // Local data replacement: keep a local object's pointer to locally
                        // authored data (or a different local override) instead of reverting
                        // it to the master's data-block on reload.
                        let ov_data = old_ov_val.ptr("data");
                        let ref_data = old_ref_val.ptr("data");
                        let local_data = target.get(ov_data).and_then(|value| {
                            let id = if value.ty() == "ID" {
                                Some(value)
                            } else {
                                value.field("id")
                            };
                            id.filter(|id| id.ty() == "ID")
                        });
                        if ov_data != 0
                            && let Some(local_id) = local_data
                            && local_id.ptr("lib") == 0
                        {
                            let over_ref = local_id
                                .follow("override_library")
                                .map(|over| over.ptr("reference"))
                                .unwrap_or(0);
                            if over_ref == 0 || over_ref != ref_data {
                                let _ = write_ptr_field(
                                    dna,
                                    owner_sdna,
                                    &mut owner_payload,
                                    "data",
                                    ov_data,
                                    h,
                                );
                            }
                        }

                        let empty_remap = HashMap::new();
                        // Local AnimData (`adt`, pointing to local `bAction` / NLA / drivers).
                        let ov_adt = old_ov_val.ptr("adt");
                        let ref_adt = old_ref_val.ptr("adt");
                        let adt_action_changed = old_ov_val.follow("adt").map(|a| a.ptr("action"))
                            != old_ref_val.follow("adt").map(|a| {
                                let act = a.ptr("action");
                                ref_to_ov_addr.get(&act).copied().unwrap_or(act)
                            });
                        if ov_adt != 0
                            && (ref_adt == 0
                                || adt_action_changed
                                || !data_subgraphs_equal(
                                    target,
                                    t_ov_idx,
                                    ov_adt,
                                    t_ref_idx,
                                    ref_adt,
                                    &mut target_layouts,
                                ))
                            && let Some((new_adt, blocks)) = clone_data_subgraph(
                                target,
                                t_ov_idx,
                                ov_adt,
                                &mut alloc,
                                &empty_remap,
                                &mut target_layouts,
                            )?
                        {
                            let _ = write_ptr_field(
                                dna,
                                owner_sdna,
                                &mut owner_payload,
                                "adt",
                                new_adt,
                                h,
                            );
                            extra_data.extend(blocks);
                        }

                        // Local custom IDProperties (`id.properties`).
                        let ov_props = old_ov_val.ptr("id.properties");
                        let ref_props = old_ref_val.ptr("id.properties");
                        if ov_props != 0
                            && !data_subgraphs_equal(
                                target,
                                t_ov_idx,
                                ov_props,
                                t_ref_idx,
                                ref_props,
                                &mut target_layouts,
                            )
                            && let Some((new_props, blocks)) = clone_data_subgraph(
                                target,
                                t_ov_idx,
                                ov_props,
                                &mut alloc,
                                &empty_remap,
                                &mut target_layouts,
                            )?
                        {
                            let _ = write_ptr_field(
                                dna,
                                owner_sdna,
                                &mut owner_payload,
                                "id.properties",
                                new_props,
                                h,
                            );
                            extra_data.extend(blocks);
                        }

                        // Local armature `pose`.
                        let ov_pose = old_ov_val.ptr("pose");
                        let ref_pose = old_ref_val.ptr("pose");
                        if ov_pose != 0
                            && !data_subgraphs_equal(
                                target,
                                t_ov_idx,
                                ov_pose,
                                t_ref_idx,
                                ref_pose,
                                &mut target_layouts,
                            )
                            && let Some((new_pose, blocks)) = clone_data_subgraph(
                                target,
                                t_ov_idx,
                                ov_pose,
                                &mut alloc,
                                &empty_remap,
                                &mut target_layouts,
                            )?
                        {
                            let _ = write_ptr_field(
                                dna,
                                owner_sdna,
                                &mut owner_payload,
                                "pose",
                                new_pose,
                                h,
                            );
                            extra_data.extend(blocks);
                        }

                        // Local object-level material slot overrides (`matbits[s] != 0`).
                        let ov_matbits = old_ov_val.data("matbits");
                        let ref_matbits = old_ref_val.data("matbits");
                        let has_local_mat_override = ov_matbits.is_some_and(|mb| {
                            mb.iter().any(|&b| b != 0) && ov_matbits != ref_matbits
                        });
                        if has_local_mat_override {
                            if let (Some(ov_tot), Ok(dst)) = (
                                field_slice(dna, old_ov_b.sdna, old_ov_payload, "totcol"),
                                field_mut(dna, owner_sdna, &mut owner_payload, "totcol"),
                            ) && dst.len() == ov_tot.len()
                            {
                                dst.copy_from_slice(ov_tot);
                            }
                            if let Some((new_mat, blocks)) = clone_data_subgraph(
                                target,
                                t_ov_idx,
                                old_ov_val.ptr("mat"),
                                &mut alloc,
                                &empty_remap,
                                &mut target_layouts,
                            )? {
                                let _ = write_ptr_field(
                                    dna,
                                    owner_sdna,
                                    &mut owner_payload,
                                    "mat",
                                    new_mat,
                                    h,
                                );
                                extra_data.extend(blocks);
                            }
                            if let Some((new_mb, blocks)) = clone_data_subgraph(
                                target,
                                t_ov_idx,
                                old_ov_val.ptr("matbits"),
                                &mut alloc,
                                &empty_remap,
                                &mut target_layouts,
                            )? {
                                let _ = write_ptr_field(
                                    dna,
                                    owner_sdna,
                                    &mut owner_payload,
                                    "matbits",
                                    new_mb,
                                    h,
                                );
                                extra_data.extend(blocks);
                            }
                        }
                    }
                }

                // Attach `IDOverrideLibrary` (preserving existing property operations when present).
                let override_attached = if let Some((t_ov_idx, t_ref_idx)) = existing
                    && let Some(old_ov_val) = Value::new(target, &target.blocks()[t_ov_idx], 0)
                    && old_ov_val.ptr("id.override_library") != 0
                {
                    let mut id_remap = HashMap::new();
                    id_remap.insert(target.blocks()[t_ref_idx].old, linked_map[&src_owner]);
                    if let Some((new_ov, blocks)) = clone_data_subgraph(
                        target,
                        t_ov_idx,
                        old_ov_val.ptr("id.override_library"),
                        &mut alloc,
                        &id_remap,
                        &mut target_layouts,
                    )? {
                        write_ptr_field(
                            dna,
                            owner_sdna,
                            &mut owner_payload,
                            "id.override_library",
                            new_ov,
                            h,
                        )?;
                        extra_data.extend(blocks);
                        true
                    } else {
                        false
                    }
                } else {
                    false
                };
                if !override_attached {
                    let ov_addr = alloc()?;
                    write_ptr_field(
                        dna,
                        owner_sdna,
                        &mut owner_payload,
                        "id.override_library",
                        ov_addr,
                        h,
                    )?;
                    let ov_sdna = dna
                        .find("IDOverrideLibrary")
                        .ok_or(Error::Invalid("missing IDOverrideLibrary"))?;
                    let ov_payload =
                        make_override_payload(dna, h, linked_map[&src_owner], hier_root_old, false)?;
                    extra_data.push((ov_addr, ov_sdna, 1, ov_payload));
                }

                // Emit the refreshed local override ID block, its fresh source DATA blocks,
                // and any preserved local DATA subgraphs (adt, properties, override_library).
                let out = if existing.is_some() { &mut replacement_blocks } else { &mut new_overrides };
                let start = out.len();
                emit_block(
                    out,
                    owner_block.code,
                    local_map[&src_owner],
                    owner_sdna,
                    owner_block.count,
                    &owner_payload,
                )?;
                for d in plan.group(src_owner).skip(1) {
                    let b = &source.blocks()[d];
                    let mut payload = source.payload(b).to_vec();
                    let sdna = if b.sdna == 0 {
                        0
                    } else {
                        compatible_type(source.dna(), dna, b.sdna, &mut checked)?
                    };
                    if let Some(reloc) = plan.reloc.get(&d) {
                        for &(offset, dest) in reloc {
                            let addr = match dest {
                                Some(index) => *local_map
                                    .get(&index)
                                    .ok_or(Error::Invalid("missing local override dependency"))?,
                                None => 0,
                            };
                            write_ptr(
                                &mut payload[offset..offset + h.pointer_size],
                                addr,
                                h.pointer_size,
                                h.endian,
                            );
                        }
                    }
                    convert_compatible_payload(source.dna(), dna, b.sdna, sdna, &mut payload)?;
                    emit_block(
                        out,
                        b.code,
                        local_map[&d],
                        sdna,
                        b.count,
                        &payload,
                    )?;
                }
                for (addr, sdna, count, payload) in extra_data {
                    emit_block(out, *b"DATA", addr, sdna, count, &payload)?;
                }
                if let Some((index, _)) = existing
                    && replacements.insert(index, start..out.len()).is_some()
                {
                    return Err(Error::Invalid("duplicate ID address"));
                }
            }
        }
        any_reloaded = true;
    }

    if !any_reloaded {
        return Ok(None);
    }

    // Keep existing IDs in their original order. Reloading a library without
    // any content change must not reorder the scene's datablock groups.
    let blocks = target.blocks();
    let Some(dna_idx) = blocks.iter().position(|b| b.code == *b"DNA1") else {
        return Err(Error::Invalid("missing DNA1 block"));
    };
    let header_len = blocks
        .first()
        .map_or(0, |b| b.start.saturating_sub(h.block_size()));
    let dna_start = blocks[dna_idx].start - h.block_size();
    let raw = target.as_bytes();
    let mut result = Vec::with_capacity(raw.len() + replacement_blocks.len() + new_overrides.len() + new_links.len());
    result.extend_from_slice(&raw[..header_len]);

    let mut idx = 0;
    while idx < dna_idx {
        let group = block_group(target, idx);
        let group_end = group.end.min(dna_idx);
        if let Some(range) = replacements.get(&idx) {
            result.extend_from_slice(&replacement_blocks[range.clone()]);
        } else {
            let start_byte = blocks[idx].start - h.block_size();
            let last = &blocks[group_end - 1];
            let end_byte = last.start + last.len;
            result.extend_from_slice(&raw[start_byte..end_byte]);
        }
        idx = group_end;
    }
    result.extend_from_slice(&new_overrides);
    result.extend_from_slice(&new_links);
    result.extend_from_slice(&raw[dna_start..]);
    Ok(Some(result))
}
#[cfg(test)]
mod merge_checks {
    use super::*;
    use crate::{Compression, writer};
    #[test]
    fn parity_library_same_source_relative_and_absolute_reuses_shape_key_dependency() -> Result<()> {
        let base = writer::Scene::default().encode(Compression::Raw)?;
        let empty = Blend::parse(&base)?;
        let source = Blend::parse(include_bytes!("../../ba-core/tests/fixtures/eval/eval.blend"))?;
        let root = source.ids("OB").find(|v| v.id_name() == "Skin").unwrap().old();
        let load = |target: &Blend<'_>, stored, mode| {
            merge_into(target, &source, "/shot/asset.blend", stored, &[root], mode,
                Some("/shot/scene.blend"), |_| Err(Error::Invalid("unexpected library")))
        };
        let linked = load(&empty, "//asset.blend", Mode::Link)?;
        let file = Blend::parse(&linked.bytes)?;
        let overrides = load(&file, "/shot/asset.blend", Mode::OverrideSingle)?;
        let file = Blend::parse(&overrides.bytes)?;
        assert_eq!(file.libraries().count(), 1);
        assert_eq!(file.linked_ids().filter(|id| id.code == "KE").count(), 1);
        let local = file.get(overrides.roots[0]).unwrap();
        let over = local.follow("id.override_library").unwrap();
        assert_eq!(over.ptr("reference"), linked.roots[0]);
        assert_eq!(over.ptr("hierarchy_root"), local.old());
        assert_eq!(over.int("flag") & 1, 1);
        assert!(local.follow("data").unwrap().follow("key").is_some());
        Ok(())
    }

    #[test]
    fn linked_closure_is_reusable_and_local_copies_are_distinct() -> Result<()> {
        let source = writer::Scene::default().encode(Compression::Raw)?;
        let doc = Blend::parse(&source)?;
        let camera = doc
            .ids("OB")
            .find(|v| v.id_name() == "Camera")
            .unwrap()
            .old();
        let path = "//rig.blend";
        let copied = merge(&doc, &doc, path, &[camera, camera], Mode::Append)?;
        assert_eq!(copied.roots[0], copied.roots[1]);
        let local = Blend::parse(&copied.bytes)?;
        let ob = local.get(copied.roots[0]).unwrap();
        assert_eq!(ob.id_name(), "Camera.001");
        assert_eq!(ob.follow("data").unwrap().id_name(), "Camera.001");
        assert_eq!(local.ids("LA").count(), 1);
        let linked = merge(&doc, &doc, path, &[camera], Mode::Link)?;
        let file = Blend::parse(&linked.bytes)?;
        let lib = file.libraries().next().unwrap();
        assert_eq!(lib.path, path);
        assert_eq!(file.linked_ids_from(lib.old).count(), 2);
        let again = merge(&file, &doc, path, &[camera], Mode::Link)?;
        assert_eq!(again.bytes, linked.bytes);
        assert_eq!(again.roots, linked.roots);
        let overrides = merge(&file, &doc, path, &[camera], Mode::Override)?;
        let file = Blend::parse(&overrides.bytes)?;
        let local = file.get(overrides.roots[0]).unwrap();
        assert_eq!(local.ptr("id.lib"), 0);
        let ov = local.follow("id.override_library").unwrap();
        assert_eq!(ov.ptr("reference"), linked.roots[0]);
        assert_eq!(ov.ptr("hierarchy_root"), local.old());
        assert!(merge(&file, &doc, path, &[u64::MAX], Mode::Append).is_err());
        Ok(())
    }
    #[test]
    fn catalogs_preserve_paths_and_names() -> Result<()> {
        let dir = tempfile::tempdir()?;
        std::fs::write(
            dir.path().join("blender_assets.cats.txt"),
            "# library\nVERSION 1\n11111111-2222-3333-4444-555555555555:Materials/Stone:Tiles\n",
        )?;
        let entries = catalogs(&dir.path().join("sample.blend"))?;
        assert_eq!(entries[0].path, "Materials/Stone");
        assert_eq!(entries[0].simple_name, "Tiles");
        Ok(())
    }
}
#[cfg(test)]
mod review5_checks {
    use super::*;
    use crate::{Compression, writer};

    fn triangle() -> writer::Geometry {
        writer::Geometry {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
            edges: vec![[0, 1], [1, 2], [2, 0]],
            face_offsets: vec![0, 3],
            corner_verts: vec![0, 1, 2],
            material_indices: vec![0],
            ..Default::default()
        }
    }

    fn material_scene() -> writer::Scene {
        writer::Scene {
            materials: vec![writer::Shader::default()],
            ..Default::default()
        }
    }

    fn mesh_scene(name: &str) -> writer::Scene {
        writer::Scene {
            materials: vec![writer::Shader::default()],
            meshes: vec![writer::MeshObject {
                name: name.into(),
                geometry: triangle(),
                ..Default::default()
            }],
            ..Default::default()
        }
    }

    fn default_bytes() -> Result<Vec<u8>> {
        writer::Scene::default().encode(Compression::Raw)
    }

    #[test]
    fn a_compressed_library_projects_the_requested_ids_across_frames() -> Result<()> {
        let mut scene = mesh_scene("Tiny");
        scene.meshes.push(writer::MeshObject {
            name: "Big".into(),
            geometry: writer::Geometry {
                positions: (0..400_000).map(|i| [i as f32, 1., 2.]).collect(),
                face_offsets: vec![0],
                ..Default::default()
            },
            ..Default::default()
        });
        let compressed = scene.encode(Compression::Zstd)?;
        let read = |projection| {
            read_selected(std::io::Cursor::new(&compressed), projection)?
                .ok_or(Error::Invalid("not projected"))
        };
        let file = read(Projection::Names(&[("OB", "Tiny")]))?;
        assert_eq!(file.ids("OB").map(|v| v.id_name()).collect::<Vec<_>>(), ["Tiny"]);
        assert_eq!(file.ids("ME").map(|v| v.int("totvert")).collect::<Vec<_>>(), [3]);
        let file = read(Projection::Names(&[("OB", "Big")]))?;
        assert_eq!(file.ids("ME").map(|v| v.int("totvert")).collect::<Vec<_>>(), [400_000]);
        let listed = read(Projection::Metadata)?;
        let mut names: Vec<_> = listed.ids("OB").map(|v| v.id_name()).collect();
        names.sort_unstable();
        // The writer's scene also holds a camera and a light.
        assert_eq!(names, ["Big", "Camera", "Light", "Tiny"]);
        Ok(())
    }

    #[test]
    fn override_emits_local_overrides_before_linked_references() -> Result<()> {
        let target_bytes = default_bytes()?;
        let target = Blend::parse(&target_bytes)?;
        let source_bytes = mesh_scene("Prop").encode(Compression::Raw)?;
        let source = Blend::parse(&source_bytes)?;
        let object = source
            .ids("OB")
            .find(|v| v.id_name() == "Prop")
            .unwrap()
            .old();
        let merged = merge(
            &target,
            &source,
            "/libs/props.blend",
            &[object],
            Mode::Override,
        )?;
        let doc = Blend::parse(&merged.bytes)?;
        let local = doc
            .ids("OB")
            .find(|v| v.id_name() == "Prop" && v.ptr("id.lib") == 0)
            .unwrap();
        let linked = doc
            .ids("OB")
            .find(|v| v.id_name() == "Prop" && v.ptr("id.lib") != 0)
            .unwrap();
        let local_pos = doc
            .blocks()
            .iter()
            .position(|b| b.old == local.old())
            .unwrap();
        let linked_pos = doc
            .blocks()
            .iter()
            .position(|b| b.old == linked.old())
            .unwrap();
        assert!(
            local_pos < linked_pos,
            "local override emitted after linked reference"
        );
        let ov = local.follow("id.override_library").unwrap();
        assert_eq!(ov.ptr("reference"), linked.old());
        assert_eq!(ov.ptr("hierarchy_root"), local.old());
        Ok(())
    }

    #[test]
    fn id_codes_map_to_blender_collection_plurals() {
        for (code, plural) in [
            ("PL", "palettes"),
            ("VO", "volumes"),
            ("PT", "pointclouds"),
            ("CV", "hair_curves"),
            ("LT", "lattices"),
            ("SK", "speakers"),
            ("MS", "masks"),
            ("GP", "grease_pencils"),
            ("SN", "screens"),
            ("SR", "screens"),
        ] {
            assert_eq!(plural_for_code(code), plural, "{code}");
        }
        assert_eq!(plural_for_code("HA"), "");
        assert_eq!(plural_for_code("VS"), "");
    }

    #[test]
    fn nested_link_resolves_two_hop_linked_ids() -> Result<()> {
        let c_bytes = material_scene().encode(Compression::Raw)?;
        let c = Blend::parse(&c_bytes)?;
        let c_mat = c.ids("MA").next().unwrap().old();
        let base_bytes = default_bytes()?;
        let base = Blend::parse(&base_bytes)?;
        let b_bytes = merge(&base, &c, "/libs/C.blend", &[c_mat], Mode::Link)?.bytes;
        let b = Blend::parse(&b_bytes)?;
        assert!(b.ids("MA").any(|v| v.ptr("id.lib") != 0));
        let a_bytes = merge(&base, &c, "/libs/B.blend", &[c_mat], Mode::Link)?.bytes;
        let a = Blend::parse(&a_bytes)?;
        let a_mat = a.ids("MA").find(|v| v.ptr("id.lib") != 0).unwrap().old();
        let merged = merge_with(
            &base,
            &a,
            "/libs/A.blend",
            "/libs/A.blend",
            &[a_mat],
            Mode::Link,
            |path| match path {
                "/libs/B.blend" => Ok(b_bytes.clone()),
                "/libs/C.blend" => Ok(c_bytes.clone()),
                _ => Err(Error::Invalid("unexpected library path")),
            },
        )?;
        let doc = Blend::parse(&merged.bytes)?;
        let mat = doc.get(merged.roots[0]).unwrap();
        assert_eq!(mat.id_name(), "Material");
        let lib = doc
            .libraries()
            .find(|l| l.old == mat.ptr("id.lib"))
            .unwrap();
        assert_eq!(lib.path, "/libs/C.blend");
        Ok(())
    }

    #[test]
    fn diamond_import_reuses_library_and_linked_ids() -> Result<()> {
        let c_bytes = mesh_scene("SourceMesh").encode(Compression::Raw)?;
        let c = Blend::parse(&c_bytes)?;
        let c_mat = c.ids("MA").find(|v| v.ptr("id.lib") == 0).unwrap().old();
        let c_object = c
            .ids("OB")
            .find(|v| v.id_name() == "SourceMesh")
            .unwrap()
            .old();

        let base_bytes = default_bytes()?;
        let base = Blend::parse(&base_bytes)?;
        let b0_bytes = mesh_scene("BridgeMesh").encode(Compression::Raw)?;
        let b0 = Blend::parse(&b0_bytes)?;
        let b1_bytes = merge(&b0, &c, "/libs/C.blend", &[c_mat], Mode::Link)?.bytes;
        let mut b1 = Blend::parse(&b1_bytes)?;
        let linked_mat = b1.ids("MA").find(|v| v.ptr("id.lib") != 0).unwrap().old();
        let bridge = b1.ids("OB").find(|v| v.id_name() == "BridgeMesh").unwrap();
        let bridge_mesh = bridge.follow("data").unwrap();
        let mat_array = bridge_mesh.ptr("mat");
        let slot = &mut b1.data_mut_in(bridge_mesh.old(), mat_array)?[..8];
        slot.copy_from_slice(&linked_mat.to_le_bytes());
        let b_bytes = b1.as_bytes().to_vec();
        let b = Blend::parse(&b_bytes)?;
        let bridge_old = b
            .ids("OB")
            .find(|v| v.id_name() == "BridgeMesh")
            .unwrap()
            .old();

        let a1_bytes = merge_with(
            &base,
            &b,
            "/libs/B.blend",
            "/libs/B.blend",
            &[bridge_old],
            Mode::Link,
            |path| match path {
                "/libs/C.blend" => Ok(c_bytes.clone()),
                _ => Err(Error::Invalid("unexpected library path")),
            },
        )?
        .bytes;
        let a1 = Blend::parse(&a1_bytes)?;
        let a_bytes = merge_with(
            &a1,
            &c,
            "/libs/C.blend",
            "/libs/C.blend",
            &[c_object],
            Mode::Link,
            |_| Err(Error::Invalid("unexpected library path")),
        )?
        .bytes;
        let a = Blend::parse(&a_bytes)?;
        let roots: Vec<u64> = a
            .ids("OB")
            .filter(|v| v.ptr("id.lib") != 0 && matches!(v.id_name(), "BridgeMesh" | "SourceMesh"))
            .map(|v| v.old())
            .collect();
        assert_eq!(roots.len(), 2);

        let merged = merge_with(
            &base,
            &a,
            "/libs/A.blend",
            "/libs/A.blend",
            &roots,
            Mode::Link,
            |path| match path {
                "/libs/B.blend" => Ok(b_bytes.clone()),
                "/libs/C.blend" => Ok(c_bytes.clone()),
                _ => Err(Error::Invalid("unexpected library path")),
            },
        )?;
        let doc = Blend::parse(&merged.bytes)?;
        let c_libs: Vec<_> = doc
            .libraries()
            .filter(|l| l.path == "/libs/C.blend")
            .collect();
        assert_eq!(c_libs.len(), 1);
        let mats: Vec<_> = doc
            .linked_ids_from(c_libs[0].old)
            .filter(|l| l.code == "MA")
            .collect();
        assert_eq!(mats.len(), 1);
        assert_eq!(doc.ids("MA").count(), 1);
        Ok(())
    }

    #[test]
    fn reload_libraries_propagates_mesh_and_material_while_keeping_ob_override() -> Result<()> {
        let mut master_v1 = writer::Scene::default();
        master_v1.materials.push(writer::Shader {
            name: "HeroMat".into(),
            base_color: [0.05, 0.15, 0.92, 1.0],
            ..Default::default()
        });
        master_v1.meshes.push(writer::MeshObject {
            name: "Hero".into(),
            geometry: writer::Geometry {
                positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                edges: vec![[0, 1], [1, 2], [2, 0]],
                face_offsets: vec![0, 3],
                corner_verts: vec![0, 1, 2],
                material_indices: vec![0],
                ..Default::default()
            },
            ..Default::default()
        });
        let v1_bytes = master_v1.encode(Compression::Raw)?;
        let v1 = Blend::parse(&v1_bytes)?;
        let v1_hero = v1.ids("OB").find(|v| v.id_name() == "Hero").unwrap().old();

        let base_bytes = default_bytes()?;
        let base = Blend::parse(&base_bytes)?;
        let merged = merge(
            &base,
            &v1,
            "//assets/hero.blend",
            &[v1_hero],
            Mode::Override,
        )?;
        let mut shot = Blend::parse(&merged.bytes)?;

        // Locally move the override OB Hero to [3.0, 4.0, 5.0].
        let ov_hero_old = merged.roots[0];
        let loc_off = shot
            .dna()
            .field(
                shot.blocks()
                    .iter()
                    .find(|b| b.old == ov_hero_old)
                    .unwrap()
                    .sdna,
                "loc",
            )
            .unwrap()
            .offset;
        let mut shot_bytes = merged.bytes.clone();
        let ob_start = shot
            .blocks()
            .iter()
            .find(|b| b.old == ov_hero_old)
            .unwrap()
            .start;
        for (k, val) in [3.0f32, 4.0, 5.0].iter().enumerate() {
            shot_bytes[ob_start + loc_off + k * 4..ob_start + loc_off + (k + 1) * 4]
                .copy_from_slice(&val.to_le_bytes());
        }
        shot = Blend::parse(&shot_bytes)?;

        // Update master to v2: wider geometry AND brand new red material.
        let mut master_v2 = writer::Scene::default();
        master_v2.materials.push(writer::Shader {
            name: "HeroRed".into(),
            base_color: [0.95, 0.05, 0.05, 1.0],
            ..Default::default()
        });
        master_v2.meshes.push(writer::MeshObject {
            name: "Hero".into(),
            geometry: writer::Geometry {
                positions: vec![[0., 0., 0.], [5., 0., 0.], [0., 6., 0.]],
                edges: vec![[0, 1], [1, 2], [2, 0]],
                face_offsets: vec![0, 3],
                corner_verts: vec![0, 1, 2],
                material_indices: vec![0],
                ..Default::default()
            },
            ..Default::default()
        });
        let v2_bytes = master_v2.encode(Compression::Raw)?;

        let reloaded_bytes =
            reload_libraries_with(&shot, Some(Path::new("/proj/shot.blend")), |p| {
                assert_eq!(p, "/proj/assets/hero.blend");
                Ok(Some(v2_bytes.clone()))
            })?
            .expect("reload must return updated bytes");

        let reloaded = Blend::parse(&reloaded_bytes)?;
        let ob = reloaded
            .get(ov_hero_old)
            .expect("override Hero preserved at same addr");
        assert_eq!(
            ob.floats::<3>("loc"),
            [3.0, 4.0, 5.0],
            "local OB.loc override preserved"
        );
        let mesh = ob.follow("data").expect("Hero mesh");
        let mat_ptrs: Vec<u64> = mesh.pointers("mat").collect();
        let mat = reloaded.get(mat_ptrs[0]).expect("updated material");
        assert_eq!(mat.id_name(), "HeroRed", "new master material propagated");
        Ok(())
    }

    /// Reloading must not depend on hash order: new addresses are bytes of the document.
    #[test]
    fn reload_libraries_gives_the_same_bytes_every_time() -> Result<()> {
        let mut master = writer::Scene::default();
        let names: Vec<String> = (0..12).map(|i| format!("Pine.{i:03}")).collect();
        for name in &names {
            master.materials.push(writer::Shader {
                name: name.clone(),
                ..Default::default()
            });
            master.meshes.push(writer::MeshObject {
                name: name.clone(),
                geometry: writer::Geometry {
                    positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                    edges: vec![[0, 1], [1, 2], [2, 0]],
                    face_offsets: vec![0, 3],
                    corner_verts: vec![0, 1, 2],
                    material_indices: vec![master.materials.len() as i32 - 1],
                    ..Default::default()
                },
                ..Default::default()
            });
        }
        let master_bytes = master.encode(Compression::Raw)?;
        let source = Blend::parse(&master_bytes)?;
        let roots: Vec<u64> = source
            .ids("OB")
            .filter(|v| names.iter().any(|name| name == v.id_name()))
            .map(|v| v.old())
            .collect();
        assert_eq!(roots.len(), names.len());
        let base_bytes = default_bytes()?;
        let base = Blend::parse(&base_bytes)?;
        let merged = merge(&base, &source, "/proj/pines.blend", &roots, Mode::Override)?;
        let shot = Blend::parse(&merged.bytes)?;
        let reload = || -> Result<Vec<u8>> {
            Ok(reload_libraries_with(&shot, None, |_| Ok(Some(master_bytes.clone())))?
                .expect("the library was read"))
        };
        let first = reload()?;
        for _ in 0..8 {
            assert!(reload()? == first, "a reload gave other bytes");
        }
        Ok(())
    }
}
#[cfg(test)]
mod closure_checks {
    use super::*;
    use crate::{Compression, writer};
    #[test]
    fn material_table_is_relocated_but_opaque_bytes_are_not() -> Result<()> {
        let scene = writer::Scene {
            meshes: vec![writer::MeshObject {
                name: "Tri".into(),
                geometry: writer::Geometry {
                    positions: vec![[0., 0., 0.], [1., 0., 0.], [0., 1., 0.]],
                    edges: vec![[0, 1], [1, 2], [2, 0]],
                    corner_verts: vec![0, 1, 2],
                    face_offsets: vec![0, 3],
                    material_indices: vec![0],
                    ..Default::default()
                },
                ..Default::default()
            }],
            materials: vec![writer::Shader::default()],
            ..Default::default()
        };
        let bytes = scene.encode(Compression::Raw)?;
        let mut source = Blend::parse(&bytes)?;
        let object = source
            .ids("OB")
            .find(|o| o.id_name() == "Tri")
            .unwrap()
            .old();
        let address = source.ids("LA").next().unwrap().old();
        let mesh = source.get(object).unwrap().follow("data").unwrap();
        let (owner, opaque) = (mesh.old(), mesh.ptr("poly_offset_indices"));
        // The two packed face offsets are arbitrary bytes to the linker.
        // Make them look *exactly* like an unrelated light pointer.
        let collision = address.to_le_bytes();
        let offsets = source.data_mut_in(owner, opaque)?;
        assert_eq!(offsets.len(), 8);
        offsets.copy_from_slice(&collision);
        let target_bytes = writer::Scene::default().encode(Compression::Raw)?;
        let target = Blend::parse(&target_bytes)?;
        let result = merge(&target, &source, "//library.blend", &[object], Mode::Append)?;
        let merged = Blend::parse(&result.bytes)?;
        assert_eq!(merged.ids("LA").count(), 1);
        let mesh = merged.get(result.roots[0]).unwrap().follow("data").unwrap();
        assert_eq!(mesh.data("poly_offset_indices"), Some(collision.as_slice()));
        let slot = mesh.pointers("mat").next().unwrap();
        let material = merged.get(slot).unwrap();
        assert_eq!(material.id_name(), "Material");
        assert_eq!(
            material.follow("nodetree").unwrap().list("nodes").count(),
            5
        );
        Ok(())
    }
}
#[cfg(test)]
mod linked_fixture {
    use super::*;
    #[test]
    fn follows_a_linked_mesh_into_a_sibling_library() -> Result<()> {
        let track = Blend::parse(include_bytes!(
            "../../ba-core/tests/fixtures/eval/track4.blend"
        ))?;
        let nested = include_bytes!("../../ba-core/tests/fixtures/eval/eval.blend");
        let root = track.ids("OB").find(|ob| ob.id_name() == "Skin").unwrap();
        for mode in [Mode::Append, Mode::Link, Mode::Override] {
            let merged = merge_with(
                &track,
                &track,
                "/fixtures/track4.blend",
                "//track4.blend",
                &[root.old()],
                mode,
                |path| {
                    assert_eq!(path, "/fixtures/eval.blend");
                    Ok(nested.to_vec())
                },
            )?;
            let result = Blend::parse(&merged.bytes)?;
            let object = result.get(merged.roots[0]).unwrap();
            let mesh = object.follow("data").unwrap();
            assert_eq!(mesh.ty(), "Mesh");
            assert!(!result.mesh(mesh.old())?.positions.is_empty());
            assert_eq!(mesh.ptr("id.lib") == 0, mode == Mode::Append);
        }
        Ok(())
    }
}
