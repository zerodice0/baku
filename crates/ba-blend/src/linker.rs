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

/// How [`merge`] attaches copied data-blocks to the target.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Mode {
    /// Append editable local copies (no `id.lib`).
    Append,
    /// Link copies to a real `Library` (`LI`) datablock at the given path.
    Link,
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
        "PC" => "particle_settings",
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
    let mut out = Output::new(target, target_path);
    let mut context = Context {
        read: &mut read,
        visiting: HashSet::new(),
        imported: HashMap::new(),
    };
    let roots = context.import(&mut out, source, source_path, stored_path, roots, mode, None)?;
    Ok((out.finish()?, roots))
}

/// Replace a previously expanded library, keeping ID addresses used by local records.
pub fn reload(
    target: &Blend<'_>,
    source: &Blend<'_>,
    target_path: &str,
    library: &crate::library::Library,
    source_path: &str,
    mut read: impl FnMut(&str) -> Result<Vec<u8>>,
) -> Result<Vec<u8>> {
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
        if let Some(id) = source.ids(code).find(|v| v.id_name() == name && v.ptr("id.lib") == 0) {
            roots.push(id.old());
        } else if required.contains(old) {
            return Err(Error::Invalid("reloaded library no longer contains a used datablock"));
        }
    }
    roots.sort_unstable();
    let mut context = Context { read: &mut read, visiting: HashSet::new(), imported: HashMap::new() };
    context.import(&mut out, source, source_path, &library.path, &roots, Mode::Link, None)?;
    out.finish()?.into_bytes(Compression::Raw)
}

struct Context<'a> {
    read: &'a mut dyn FnMut(&str) -> Result<Vec<u8>>,
    visiting: HashSet<String>,
    imported: HashMap<(String, String), u64>,
}
impl Context<'_> {
    fn import(
        &mut self,
        out: &mut Output<'_>,
        source: &Blend<'_>,
        source_path: &str,
        path: &str,
        roots: &[u64],
        mode: Mode,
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
        let mut packed = HashMap::new();
        for &i in plan.owners.keys() {
            let id = id_value(source, &source.blocks()[i])
                .ok_or(Error::Invalid("missing library ID"))?;
            let lib = id.ptr("lib");
            if lib != 0 {
                let library = libraries.get(&lib)
                    .ok_or(Error::Invalid("missing library for linked ID"))?;
                if library.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0 {
                    return Err(Error::Invalid("packed ID archives are not supported by this library importer"));
                }
                let resolved = crate::linked::resolve_library_path(Some(source_path), &library.path);
                if library.packed.is_some() {
                    let payload = library.packed_bytes(source)
                        .ok_or(Error::Invalid("corrupt packed library"))?;
                    packed.insert(resolved.clone(), payload);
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
            let nested = match packed.get(&resolved) {
                Some(&data) => Blend::parse(data)?,
                None => Blend::from_owned((self.read)(&resolved)?)?,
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
            let nested_mode = if mode == Mode::Append {
                Mode::Append
            } else {
                Mode::Link
            };
            let assigned = self.import(out, &nested, &resolved, &resolved, &targets,
                nested_mode, packed.get(&resolved).copied())?;
            for ((i, name), address) in missing.into_iter().zip(assigned) {
                self.imported.insert((resolved.clone(), name), address);
                linked.insert(i, address);
            }
        }
        let external_ids = linked.clone();
        let has_local_source = plan.owners.len() != linked.len();
        let library = if matches!(mode, Mode::Append | Mode::Write) || !has_local_source {
            0
        } else {
            if path.trim().is_empty() || path.contains('\0') {
                return Err(Error::Invalid("invalid library path"));
            }
            let source_key = crate::linked::normalize_library_path(source_path);
            let address = if let Some(&lib) = out.libraries.get(&source_key) {
                lib
            } else {
                let addr = out.alloc()?;
                let sdna = out.ty("Library")?;
                let mut payload = vec![0; target.dna().structure(sdna).unwrap().size];
                let stem = Path::new(path)
                    .file_name()
                    .and_then(|p| p.to_str())
                    .unwrap_or("Library");
                let capacity = target.dna().field(out.ty("ID")?, "name")
                    .ok_or(Error::Invalid("missing ID name"))?.size;
                let end = stem.floor_char_boundary(stem.len().min(capacity.saturating_sub(3)));
                let name = out.unique(&format!("LI{}", &stem[..end]))?;
                write_text_field(target.dna(), sdna, &mut payload, "id.name", &name)?;
                let field = if target.dna().field(sdna, "filepath").is_some() {
                    "filepath"
                } else {
                    "name"
                };
                write_text_field(target.dna(), sdna, &mut payload, field, path)?;
                write_int_field(
                    target.dna(),
                    sdna,
                    &mut payload,
                    "id.us",
                    1,
                    target.header().endian,
                )?;
                if let Some(bytes) = packed_source {
                    let dna = target.dna();
                    let h = target.header();
                    let pf = out.alloc()?;
                    let raw = out.alloc()?;
                    let pf_sdna = out.ty("PackedFile")?;
                    let mut header = vec![0; dna.structure(pf_sdna).unwrap().size];
                    write_ptr_field(dna, sdna, &mut payload, "packedfile", pf, h)?;
                    let size = i32::try_from(bytes.len()).map_err(|_| Error::Invalid("packed library is too large"))?;
                    write_int_field(dna, pf_sdna, &mut header, "size", size as u64, h.endian)?;
                    write_ptr_field(dna, pf_sdna, &mut header, "data", raw, h)?;
                    out.emit(*b"LI\0\0", addr, sdna, 1, payload)?;
                    out.emit(*b"DATA", pf, pf_sdna, 1, header)?;
                    let mut aligned = bytes.to_vec();
                    aligned.resize(aligned.len().next_multiple_of(4), 0);
                    out.emit(*b"DATA", raw, 0, 1, aligned)?;
                } else {
                    out.emit(*b"LI\0\0", addr, sdna, 1, payload)?;
                }
                out.libraries.insert(source_key, addr);
                addr
            };
            for &i in plan.owners.keys() {
                if linked.contains_key(&i) {
                    continue;
                }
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
        plan.append_identity = mode == Mode::Append && !source_path.is_empty()
            && target.dna().find("LibraryWeakReference").is_some();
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
    linked_ids: HashMap<(u64, String, String), u64>,
    replacing: HashMap<(u64, String, String), u64>,
    replace_existing: HashSet<u64>,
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
        for library in file.libraries() {
            libraries
                .entry(crate::linked::resolve_library_path(target_path, &library.path))
                .or_insert(library.old);
        }
        let mut linked_ids = HashMap::new();
        for linked in file.linked_ids() {
            linked_ids
                .entry((linked.library, linked.code, linked.name))
                .or_insert(linked.old);
        }
        Self {
            file,
            used: file.blocks().iter().map(|b| b.old).collect(),
            names,
            libraries,
            linked_ids,
            replacing: HashMap::new(),
            replace_existing: HashSet::new(),
            next: 0x10000,
            added: Vec::new(),
            current_owner: None,
        }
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

    fn finish(self) -> Result<Blend<'static>> {
        let mut file = self.file.clone_shared();
        if !self.replace_existing.is_empty() {
            file.apply_delta_in_place(BlockDelta {
                deleted_ids: self.replace_existing.into_iter().collect(),
                ..Default::default()
            })?;
        }
        file.apply_delta_in_place(BlockDelta { added: self.added, ..Default::default() })?;
        Ok(file)
    }
}

/// Each occurrence is classified by the SDNA declaration that points to it.
/// Only `**field` denotes a raw pointer table. Pixel and vertex data must
/// never be scanned as addresses, even if their bit patterns happen to match.
#[derive(Clone, Copy)]
struct Pointer {
    offset: usize,
    array: bool,
    global: bool,
    clear: bool,
}

fn pointers(dna: &Dna, sdna: usize, base: usize, output: &mut Vec<Pointer>) -> Result<()> {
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
            ids,
            data,
            owners: Default::default(),
            reloc: HashMap::new(),
            layouts: HashMap::new(),
        }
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
            || (id.ptr("lib") == 0 && name.as_bytes()[..2] != b.code[..2])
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
        let file = self.file;
        let h = file.header();
        let mut queue: VecDeque<_> = roots.iter().map(|&i| (i, i)).collect();
        let mut arrays = HashSet::new();
        while let Some((owner, root)) = queue.pop_front() {
            if self.owners.contains_key(&owner) {
                continue;
            }
            self.name(owner)?;
            self.owners.insert(owner, root);
            if id_value(file, &file.blocks()[owner]).is_some_and(|v| v.ptr("lib") != 0) {
                continue;
            }
            for i in self.group(owner) {
                let block = &file.blocks()[i];
                if block.sdna == 0 {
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
                            queue.push_back((dest, root));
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
                                if file.blocks()[to].code != *b"DATA" {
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
            let old = match out.replacing.get(&key) {
                Some(&old) => old,
                None => out.alloc()?,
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
            let override_addr = override_addrs.get(&owner).copied().unwrap_or(0);
            let weak = if self.append_identity && library == 0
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
                if i != owner && reloc.is_none() {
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
                if i == owner {
                    let source = self.name(owner)?;
                    let name = if library == 0 {
                        out.unique(source)?
                    } else {
                        source.to_owned()
                    };
                    write_text_field(dna, sdna, &mut payload, "id.name", &name)?;
                    write_ptr_field(dna, sdna, &mut payload, "id.lib", library, h)?;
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
                        let id = id_value(self.file, b).ok_or(Error::Invalid("missing copied ID"))?;
                        let mut flags = id.int("flag") as u64 & !(1 << 12);
                        if overrides.is_some() && source.starts_with("KE") {
                            flags |= 1 << 12; // Shape keys are virtual overrides of their owner.
                        }
                        write_int_field(dna, sdna, &mut payload, "id.flag", flags, h.endian)?;
                    }
                    if override_addr != 0 {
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

/// Materialize Blender's linked ID headers for authoring while preserving their
/// addresses. Unavailable IDs stay as headers so a subsequent save can keep them.
pub fn materialize_file_links(file: &mut Blend<'static>, path: &Path) -> Result<()> {
    if !file.blocks().iter().any(|block| block.code == *b"ID\0\0") {
        return Ok(());
    }
    use crate::library::FileLibraryProvider;
    use crate::linked::{LibraryProvider, LibraryRequest, resolve_library_path};

    let Some(name) = path.file_name() else {
        return Ok(());
    };
    let dir = path.parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let Ok(dir) = dir.canonicalize() else {
        return Ok(());
    };
    let Some(mut provider) = FileLibraryProvider::new(&dir) else {
        return Ok(());
    };
    let document = dir.join(name);
    let document = document.to_string_lossy();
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
    let libraries: Vec<_> = file.libraries().collect();
    for library in libraries {
        if library.flag != 0 || library.archive_parent != 0 {
            continue;
        }
        let Some(ids) = placeholders.remove(&library.old) else {
            continue;
        };
        let resolved = resolve_library_path(Some(&document), &library.path);
        let mut read = |path: &str| -> Result<Vec<u8>> {
            provider.load(&LibraryRequest {
                from_file: 0,
                library_old: library.old,
                raw_path: path,
                declaring_path: Some(&document),
                resolved_path: path.to_owned(),
                depth: 1,
                flag: 0,
            }).map_err(std::io::Error::other)?
                .ok_or_else(|| Error::Invalid("linked library is not available"))
        };
        let source = if let Some(bytes) = library.packed_bytes(file) {
            Blend::parse(bytes)
        } else if let Ok(bytes) = read(&resolved) {
            Blend::from_owned(bytes)
        } else {
            continue;
        };
        let Ok(source) = source else {
            continue;
        };
        let roots: Vec<_> = ids.iter().filter_map(|(address, code, name)| {
            if file.block(*address).is_none_or(|b| b.code != *b"ID\0\0") {
                return None;
            }
            source.ids(code)
                .find(|v| v.id_name() == name.as_str() && v.ptr("id.lib") == 0)
                .map(|v| v.old())
        }).collect();
        if roots.is_empty() {
            continue;
        }
        if let Ok((merged, _)) = merge_document(
            file, &source, &resolved, &library.path, &roots, Mode::Link, Some(&document), read,
        ) {
            *file = merged;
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
        Compression::Zstd => crate::compression::write_zstd_chunks(chunks.iter().map(SerializedChunk::as_ref), out),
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
    // Blender reads full ID blocks after a Library into that Library's Main.
    // New local IDs can be appended there even when every link is already
    // serialized as a placeholder or belongs to a packed archive.
    if !has_expanded && !blocks.iter().skip_while(|b| b.code != *b"LI\0\0").any(|b| {
        b.code != *b"DATA" && !by_library.contains_key(&b.old) && !ids.contains_key(&b.old)
            && id_value(file, b).is_some()
    }) {
        return Ok(None);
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
    libraries.sort_by_key(|lib| lib.flag & crate::linked::LIBRARY_FLAG_IS_ARCHIVE != 0);
    let archive_parents: HashSet<_> = libraries.iter().map(|lib| lib.archive_parent).collect();
    let index: HashMap<_, _> = blocks.iter().enumerate().filter(|(_, b)| b.code == *b"LI\0\0")
        .map(|(i, b)| (b.old, i)).collect();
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
pub use apidata::{apidata_owned_subtree, apidata_references};

/// Replace local usages of an ID without touching its defining library or override references.
pub fn remap_local_ids(file: &Blend<'_>, replacements: &HashMap<u64, u64>) -> Result<Option<Vec<u8>>> {
    let mut plan = Plan::new(file);
    let owners: Vec<_> = plan.ids.values().copied().collect();
    let header = file.header();
    let mut bytes = None;
    for owner in owners {
        if id_value(file, &file.blocks()[owner]).is_none_or(|id| id.ptr("lib") != 0) {
            continue;
        }
        local_id_references(&mut plan, owner, |block, offset, target| {
            if file.dna().structure(block.sdna)
                .is_some_and(|s| s.name.starts_with("IDOverrideLibrary"))
            {
                return Ok(());
            }
            if let Some(&replacement) = replacements.get(&file.blocks()[target].old) {
                let dest = bytes.get_or_insert_with(|| file.as_bytes().to_vec());
                let offset = block.start + offset;
                write_ptr(&mut dest[offset..offset + header.pointer_size],
                          replacement, header.pointer_size, header.endian);
            }
            Ok(())
        })?;
    }
    Ok(bytes)
}

fn compatible_type(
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
    if st.size != other.size || st.fields.len() != other.fields.len() {
        return Err(Error::Invalid("incompatible SDNA"));
    }
    for (a, b) in st.fields.iter().zip(&other.fields) {
        if a.offset != b.offset
            || a.size != b.size
            || a.count != b.count
            || a.pointer != b.pointer
            || src.field_name(a) != dst.field_name(b)
            || src.type_name(a.ty) != dst.type_name(b.ty)
        {
            return Err(Error::Invalid("incompatible SDNA field"));
        }
        if !a.pointer
            && let Some(sub) = src.find(src.type_name(a.ty))
        {
            compatible_type(src, dst, sub, checked)?;
        }
    }
    Ok(target)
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
