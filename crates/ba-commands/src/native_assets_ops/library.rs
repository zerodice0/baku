//! "asset.library", "asset.load" and "asset.catalog".
//!
//! Listing and loading run on the document's Rust linker (`ba_blend::linker`
//! through `NativeEngine::library_json`): the library's index is read without
//! opening it, and a load copies or links the named data-blocks with their
//! dependency closure. Catalogs live in blender_assets.cats.txt beside the
//! library; that file is read and appended to here.
use super::{
    NativeContext, elapsed_ms, failed,
    files::{FileHost, Output},
    flag, import, invalid, names,
};
use ba_blend::{Blend, Block, Endian, linker};
#[cfg(feature = "script")]
use super::files::Payload;
#[cfg(feature = "script")]
use ba_core::dom::Handle;
use ba_core::dom::NativeEngine;
use ba_protocol::{CommandError, ErrorCode};
use serde_json::{Map, Value, json};
use std::collections::BTreeMap;
use std::fmt::Write as _;
use std::path::{Path, PathBuf};
use std::time::Instant;

/// Blender's name for the catalog definition file of a library.
pub const CATALOG_FILE: &str = "blender_assets.cats.txt";

fn path_param(params: &Value) -> Result<(String, PathBuf), CommandError> {
    let raw = super::required_text(
        params,
        "path",
        "Pass the library's path, e.g. {\"path\": \"/assets/characters.blend\"}.",
    )?;
    Ok((raw.to_owned(), PathBuf::from(raw)))
}

/// An existing library file at 'path'.
fn library_path(
    ctx: &NativeContext<'_>,
    params: &Value,
) -> Result<(String, PathBuf), CommandError> {
    let (_, path) = path_param(params)?;
    let path = ctx.files.source(&path)?;
    let metadata = std::fs::metadata(&path).map_err(|e| {
        CommandError::new(
            ErrorCode::NotFound,
            format!("Library file not found: '{}' ({e})", path.display()),
        )
        .with_hint("Check the path; it must be an existing .blend file.")
    })?;
    if !metadata.is_file() {
        return Err(invalid(
            format!("Library path is not a file: '{}'", path.display()),
            "Pass the .blend file's path, not a directory.",
        ));
    }
    Ok((path.to_string_lossy().into_owned(), path))
}

pub(crate) fn read_library_file(files: &dyn FileHost, path: &str) -> Result<Vec<u8>, ba_core::dom::ShimError> {
    let path = Path::new(path);
    let source = files.source(path).map_err(|error| ba_core::dom::ShimError::invalid(error.message))?;
    files.read(&source).map_err(|error| ba_core::dom::ShimError::invalid(error.message))
}

pub(crate) fn project_library(files: &dyn FileHost, path: &str, selection: linker::Projection<'_>)
    -> ba_blend::Result<Option<Blend<'static>>>
{
    let source = files.source(Path::new(path)).map_err(|e| std::io::Error::other(e.message))?;
    if !std::fs::metadata(&source)?.is_file() {
        return Err(ba_blend::Error::Invalid("library must be a regular file"));
    }
    let file = std::fs::File::open(source)?;
    if !file.metadata()?.is_file() { return Err(ba_blend::Error::Invalid("library must be a regular file")); }
    linker::read_selected(file, selection)
}

pub(crate) fn library_json(
    engine: &mut NativeEngine,
    files: &dyn FileHost,
    op: &str,
    payload: &Value,
) -> Result<Value, CommandError> {
    let raw = engine.library_json_with_projection(op, &payload.to_string(),
        |path| read_library_file(files, path), |path, selected| project_library(files, path, selected))?;
    serde_json::from_str(&raw).map_err(|e| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("Invalid library {op} output: {e}"),
        )
    })
}

/// Absolute paths of the libraries the document links data from.
pub fn linked_libraries(engine: &NativeEngine) -> Vec<String> {
    let document = document_path(engine);
    engine
        .document()
        .libraries()
        .map(|library| {
            let resolved = ba_blend::linked::resolve_library_path(Some(&document), &library.path);
            match std::path::absolute(&resolved) {
                Ok(path) if !resolved.is_empty() => path.to_string_lossy().into_owned(),
                _ => resolved,
            }
        })
        .collect()
}

fn catalog_values(catalogs: &[linker::Catalog]) -> Value {
    json!(
        catalogs
            .iter()
            .map(|catalog| json!({
                "id": catalog.id,
                "path": catalog.path,
                "simple_name": catalog.simple_name,
            }))
            .collect::<Vec<_>>()
    )
}

/// The catalogs of a definition file's text, by the linker's rules: version 1,
/// one `UUID:path:simple name` per line, anything else skipped.
fn parse_catalogs(text: &str) -> Result<Vec<linker::Catalog>, String> {
    let mut out = Vec::new();
    for line in text.lines().map(str::trim) {
        if line.is_empty() || line.starts_with('#') || line == "VERSION 1" {
            continue;
        }
        if line.starts_with("VERSION") {
            return Err("unsupported catalog version".into());
        }
        let mut fields = line.splitn(3, ':');
        let (Some(id), Some(path)) = (fields.next(), fields.next()) else {
            continue;
        };
        let uuid = id.len() == 36
            && id.bytes().enumerate().all(|(i, c)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    c == b'-'
                } else {
                    c.is_ascii_hexdigit()
                }
            });
        if path.is_empty() || !uuid {
            continue;
        }
        out.push(linker::Catalog {
            id: id.to_ascii_lowercase(),
            path: path.to_owned(),
            simple_name: fields
                .next()
                .map_or_else(|| path.replace('/', "-"), str::to_owned),
        });
    }
    Ok(out)
}

/// A catalog file's text and catalogs, read through the host; none when absent.
fn read_catalogs(
    files: &dyn FileHost,
    file: &Path,
) -> Result<(String, Vec<linker::Catalog>), CommandError> {
    if !file.is_file() {
        return Ok((String::new(), Vec::new()));
    }
    let unreadable = |e: String| failed(format!("Cannot read '{}': {e}", file.display()));
    let text = String::from_utf8(files.read(file)?).map_err(|e| unreadable(e.to_string()))?;
    let catalogs = parse_catalogs(&text).map_err(unreadable)?;
    Ok((text, catalogs))
}

/// The document's path, or a name in the working directory for one unsaved,
/// for resolving `//` as the engine does.
fn document_path(engine: &NativeEngine) -> String {
    let path = engine.file_path();
    if !path.is_empty() {
        return path;
    }
    std::env::current_dir()
        .unwrap_or_default()
        .join("untitled.blend")
        .to_string_lossy()
        .into_owned()
}

/// asset.library: what another .blend contains, read from its index.
pub fn library(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let started = Instant::now();
    let (path, file) = library_path(ctx, params)?;
    let payload = json!({
        "path": path,
        "assets_only": flag(params, "assets_only", false)?,
        "types": names(params, "types")?,
    });
    let mut result = library_json(ctx.engine, &*ctx.files, "list", &payload)?;
    list_catalogs(&*ctx.files, &file, &mut result);
    result["elapsed_ms"] = elapsed_ms(started);
    Ok(result)
}

pub(crate) fn list_catalogs(files: &dyn FileHost, file: &Path, result: &mut Value) {
    // A .blend stores a catalog's UUID; its path comes from the catalog file.
    // A catalog file this reader cannot parse leaves the listing without paths.
    let catalogs = files
        .source(&catalog_file(file))
        .and_then(|file| read_catalogs(files, &file))
        .map(|(_, catalogs)| catalogs)
        .unwrap_or_default();
    for asset in result["assets"].as_array_mut().into_iter().flatten() {
        let found = asset["catalog_id"]
            .as_str()
            .and_then(|id| catalogs.iter().find(|catalog| catalog.id == id))
            .map(|catalog| catalog.path.clone());
        if let Some(path) = found {
            asset["catalog"] = json!(path);
        }
    }
    result["catalogs"] = catalog_values(&catalogs);
}

/// asset.load: append or link named data-blocks from a library .blend.
pub fn load(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let started = Instant::now();
    let (path, file) = library_path(ctx, params)?;
    if file
        .extension()
        .and_then(|ext| ext.to_str())
        .is_some_and(|ext| ext.eq_ignore_ascii_case("glb") || ext.eq_ignore_ascii_case("gltf"))
    {
        if params.get("datablocks").is_some()
            || ["link", "pack", "override", "assets_only", "reuse_local", "relative"]
                .iter()
                .any(|key| params[key] == true)
        {
            return Err(invalid(
                "Library options apply only to .blend files",
                "Pass only path to import the glTF scene.",
            ));
        }
        return import::asset_import(ctx, params);
    }
    let link = flag(params, "link", false)?;
    let make_override = flag(params, "override", false)?;
    let assets_only = flag(params, "assets_only", false)?;
    if make_override && !link {
        return Err(invalid(
            "override needs link: an appended data-block is local already",
            "Pass link: true with override: true, or drop override to append an editable copy.",
        ));
    }
    let requested: Map<String, Value> = params
        .get("datablocks")
        .and_then(Value::as_object)
        .cloned()
        .filter(|blocks| !blocks.is_empty())
        .ok_or_else(|| {
            invalid(
                "Missing required field 'datablocks'",
                "Name what to load per bpy.data collection, e.g. {\"datablocks\": {\"collections\": [\"Hero\"]}}; asset.library lists a library's data-blocks.",
            )
        })?;
    let mut wanted: BTreeMap<String, Vec<String>> = BTreeMap::new();
    for plural in requested.keys() {
        let listed = names(&Value::Object(requested.clone()), plural).map_err(|e| {
            invalid(
                format!("datablocks.{plural}: {}", e.message),
                "Each entry is an exact name.",
            )
        })?;
        if listed.is_empty() {
            return Err(invalid(
                format!("datablocks.{plural} is empty"),
                "Leave the type out, or name at least one data-block.",
            ));
        }
        wanted.insert(plural.clone(), listed);
    }

    let payload = json!({
        "path": path,
        "link": link,
        "pack": flag(params, "pack", false)?,
        "override": make_override,
        "relative": flag(params, "relative", false)?,
        "assets_only": assets_only,
        "reuse_local": flag(params, "reuse_local", false)?,
        "datablocks": wanted,
        "require_all": true,
    });
    let mut result = library_json(ctx.engine, &*ctx.files, "load", &payload).map_err(|error| {
        if assets_only && error.code == ErrorCode::NotFound && error.fix_hint.is_none() {
            error.with_hint("List the library with asset.library and assets_only enabled, or turn assets_only off to load an unmarked data-block.")
        } else {
            error
        }
    })?;
    if let Some(object) = result.as_object_mut() {
        object.remove("addresses");
        object.remove("missing");
        object.remove("missing_count");
        // Present only when something loaded is outside every scene.
        if object
            .get("not_in_scene")
            .and_then(Value::as_array)
            .is_some_and(Vec::is_empty)
        {
            object.remove("not_in_scene");
        }
        object.insert("elapsed_ms".into(), elapsed_ms(started));
    }
    Ok(result)
}

#[cfg(feature = "script")]
pub(crate) fn pack(engine: &mut NativeEngine, files: &dyn FileHost) -> Result<usize, CommandError> {
    let pending: Vec<_> = engine.document().libraries()
        .filter(|lib| lib.packed.is_none() && lib.flag == 0)
        .map(|lib| engine.library_id(&lib.old.to_string())).collect::<Result<_, _>>()?;
    engine.transaction(|engine| {
        for &library in &pending {
            let path = engine.library_path(library)?;
            let bytes = read_library_file(files, &path)?;
            engine.library_set_packed(library, Some(&bytes))?;
        }
        Ok(pending.len())
    }).map_err(Into::into)
}

#[cfg(feature = "script")]
pub(crate) fn unpack(
    engine: &mut NativeEngine, files: &mut dyn FileHost, libraries: &[Handle], method: &str,
) -> Result<usize, CommandError> {
    let (local, overwrite, remove) = match method {
        "USE_ORIGINAL" => (false, false, false),
        "WRITE_ORIGINAL" => (false, true, false),
        "USE_LOCAL" => (true, false, false),
        "WRITE_LOCAL" => (true, true, false),
        "REMOVE" => (false, false, true),
        "KEEP" => return Ok(0),
        _ => return Err(invalid(format!("Unknown unpack method '{method}'"), "Use USE_ORIGINAL, WRITE_ORIGINAL, USE_LOCAL, WRITE_LOCAL, REMOVE, or KEEP.")),
    };
    let file = engine.document();
    let mut outputs = Vec::new();
    let mut changes = Vec::new();
    for &handle in libraries {
        let lib = file.libraries().find(|v| v.old == handle.old())
            .ok_or_else(|| failed("expected a Library"))?;
        if lib.packed.is_none() {
            continue;
        }
        let bytes = lib.packed_bytes(file).ok_or_else(|| failed("Packed library is corrupt"))?;
        let old = PathBuf::from(engine.library_path(handle)?);
        let path = if local {
            let name = old.file_name().ok_or_else(|| failed("Packed library has no filename"))?;
            Path::new(&document_path(engine)).parent().unwrap_or_else(|| Path::new("."))
                .join("libraries").join(name)
        } else {
            old
        };
        let mut new_path = None;
        if !remove {
            let path = files.destination(&path)?;
            if overwrite || !path.exists() {
                if let Some(existing) = outputs.iter().find(|output: &&Output| output.path == path) {
                    if !matches!(&existing.data, Payload::Bytes(data) if data[..] == bytes[..]) {
                        return Err(failed(format!("Two packed libraries would overwrite '{}'", path.display())));
                    }
                } else {
                    outputs.push(Output::bytes(path.clone(), bytes.to_vec()));
                }
            }
            new_path = local.then(|| path.to_string_lossy().into_owned());
        }
        changes.push((handle, new_path));
    }

    engine.transaction(|engine| {
        for (handle, path) in &changes {
            engine.library_set_packed(*handle, None)?;
            if let Some(path) = path {
                engine.library_set_path(*handle, path)?;
            }
        }
        files.publish(outputs).map_err(|error| ba_core::dom::ShimError::invalid(error.message))?;
        Ok(changes.len())
    }).map_err(Into::into)
}

/// Blender's simple name for a catalog path: '-' for '/', within MAX_NAME.
fn simple_name_for(path: &str) -> String {
    within(&path.replace('/', "-"), 63).to_owned()
}

/// The longest prefix of at most `limit` bytes that ends between characters.
fn within(text: &str, limit: usize) -> &str {
    let mut end = text.len().min(limit);
    while !text.is_char_boundary(end) {
        end -= 1;
    }
    &text[..end]
}

/// A random version 4 UUID, as asset catalog ids are.
pub(crate) fn random_uuid() -> Result<String, CommandError> {
    let mut buf = [0u8; 16];
    getrandom::fill(&mut buf).map_err(|e| {
        CommandError::new(
            ErrorCode::InternalError,
            format!("Cannot read random bytes for a catalog id: {e}"),
        )
    })?;
    buf[6] = (buf[6] & 0x0f) | 0x40;
    buf[8] = (buf[8] & 0x3f) | 0x80;
    let mut out = String::with_capacity(36);
    for (index, byte) in buf.iter().enumerate() {
        if matches!(index, 4 | 6 | 8 | 10) {
            out.push('-');
        }
        let _ = write!(out, "{byte:02x}");
    }
    Ok(out)
}

/// The catalog definition file next to a library .blend, or in a directory.
pub fn catalog_file(path: &Path) -> PathBuf {
    if path.is_dir() || (!path.exists() && path.extension().is_none()) {
        path.join(CATALOG_FILE)
    } else if path.file_name() == Some(std::ffi::OsStr::new(CATALOG_FILE)) {
        path.to_path_buf()
    } else {
        path.parent().unwrap_or(Path::new(".")).join(CATALOG_FILE)
    }
}

const CATALOG_HEADER: &str = "# This is an Asset Catalog Definition file for Blender.\n\
#\n\
# Empty lines and lines starting with `#` will be ignored.\n\
# The first non-ignored line should be the version indicator.\n\
# Other lines are of the format \"UUID:catalog/path/for/assets:simple catalog name\"\n\
\n\
VERSION 1\n\
\n";

/// asset.catalog: read, and with create extend, a library's asset catalogs.
pub fn catalog(ctx: &mut NativeContext<'_>, params: &Value) -> Result<Value, CommandError> {
    let (_, path) = path_param(params)?;
    let requested = names(params, "create")?;
    let file = catalog_file(&ctx.files.source(&path)?);
    let file = if requested.is_empty() {
        ctx.files.source(&file)?
    } else {
        ctx.files.destination(&file)?
    };
    let existed = file.is_file();
    let (text, mut catalogs) = read_catalogs(&*ctx.files, &file)?;
    // A path already in the file keeps its UUID: the same path twice is one catalog.
    let mut appended = if text.is_empty() {
        CATALOG_HEADER.to_owned()
    } else if text.ends_with('\n') {
        text.clone()
    } else {
        format!("{text}\n")
    };
    let mut created = Vec::new();
    for wanted in requested {
        let wanted = wanted.trim().trim_matches('/').trim().to_owned();
        if wanted.is_empty() || wanted.contains([':', '\n', '\r']) {
            return Err(invalid(
                "'create' contains an invalid catalog path",
                "Use '/'-separated paths without ':' or line breaks, e.g. \"character/hero\".",
            ));
        }
        if catalogs.iter().any(|catalog| catalog.path == wanted) {
            continue;
        }
        let entry = linker::Catalog {
            id: random_uuid()?,
            simple_name: simple_name_for(&wanted),
            path: wanted.clone(),
        };
        let _ = writeln!(
            appended,
            "{}:{}:{}",
            entry.id, entry.path, entry.simple_name
        );
        catalogs.push(entry);
        created.push(wanted);
    }
    if !created.is_empty() {
        ctx.files
            .publish(vec![Output::bytes(file.clone(), appended.into_bytes())])?;
    }
    Ok(json!({
        "file": file.display().to_string(),
        "exists": existed,
        "catalogs": catalog_values(&catalogs),
        "created": created,
    }))
}

fn put(bytes: &mut [u8], at: usize, value: &[u8]) -> Result<(), String> {
    bytes
        .get_mut(at..at + value.len())
        .ok_or("asset metadata field lies outside its record")?
        .copy_from_slice(value);
    Ok(())
}

/// Mark the data-block `name` of bpy.data collection `plural` as an asset in
/// `catalog`, returning the library's new bytes. The data-block gains an
/// `AssetMetaData` record, or its existing one is given the catalog.
pub fn tag_asset(
    library: &[u8],
    plural: &str,
    name: &str,
    catalog: &linker::Catalog,
) -> Result<Vec<u8>, String> {
    let file = Blend::parse(library).map_err(|e| e.to_string())?;
    let header = file.header();
    if header.endian != Endian::Little || header.pointer_size != 8 {
        return Err("only little-endian 64-bit .blend files can be tagged".into());
    }
    let entry = linker::inspect(&file, false)
        .into_iter()
        .find(|entry| entry.plural == plural && entry.name == name && !entry.linked)
        .ok_or_else(|| format!("the library has no local {plural} '{name}'"))?;
    let dna = file.dna();
    let meta_sdna = dna
        .find("AssetMetaData")
        .ok_or("the file's SDNA has no AssetMetaData")?;
    let meta_size = dna.structure(meta_sdna).map_or(0, |s| s.size);
    let field = |name: &str| {
        dna.field(meta_sdna, name)
            .map(|field| (field.offset, field.size))
            .ok_or_else(|| format!("AssetMetaData has no {name}"))
    };
    let (uuid_at, _) = field("catalog_id")?;
    let (name_at, name_size) = field("catalog_simple_name")?;
    let digits: Vec<u8> = catalog.id.bytes().filter(|b| *b != b'-').collect();
    if digits.len() != 32 || !digits.iter().all(u8::is_ascii_hexdigit) {
        return Err("the catalog id is not a UUID".into());
    }
    let nibble = |digit: u8| (digit as char).to_digit(16).unwrap_or(0) as u8;
    let hex: Vec<u8> = digits
        .chunks(2)
        .map(|pair| nibble(pair[0]) << 4 | nibble(pair[1]))
        .collect();
    let fill = |record: &mut [u8]| -> Result<(), String> {
        // bUUID: time_low, time_mid, time_hi_and_version, two clock bytes, node.
        put(
            record,
            uuid_at,
            &[
                hex[3], hex[2], hex[1], hex[0], hex[5], hex[4], hex[7], hex[6],
            ],
        )?;
        put(record, uuid_at + 8, &hex[8..])?;
        let mut simple = vec![0u8; name_size];
        let text = within(&catalog.simple_name, name_size.saturating_sub(1)).as_bytes();
        simple[..text.len()].copy_from_slice(text);
        put(record, name_at, &simple)
    };
    let id = file
        .get(entry.old)
        .ok_or("the data-block is not readable")?;
    let pointer = id
        .field("id.asset_data")
        .map(|field| field.offset())
        .ok_or("this file's ID has no asset_data")?;
    let existing = id.ptr("id.asset_data");
    let fresh = (file.blocks().iter().map(|b| b.old).max().unwrap_or(0) / 16 * 16)
        .checked_add(4096)
        .ok_or("the file has no free block address")?;
    let mut out = header.encode().map_err(|e| e.to_string())?;
    let mut owner = 0;
    let mut tagged = false;
    for block in file.blocks() {
        // Only an ID owns the DATA that follows it. Blocks outside the ID map
        // may reuse an address, so the code decides; a screen is stored as SN.
        let code = &block.code[..2];
        let is_id = !matches!(
            &block.code,
            b"DATA" | b"REND" | b"TEST" | b"GLOB" | b"DNA1" | b"ENDB"
        );
        if is_id {
            owner = block.old;
        }
        let mut payload = file.payload(block).to_vec();
        let mut extra = None;
        let named = code == entry.code.as_bytes() || (entry.code == "SR" && code == b"SN");
        let target = is_id && block.old == entry.old && named;
        if target {
            if existing == 0 {
                put(&mut payload, pointer, &fresh.to_le_bytes())?;
                let mut record = vec![0u8; meta_size];
                fill(&mut record)?;
                extra = Some(record);
                tagged = true;
            }
        } else if block.code == *b"DATA"
            && owner == entry.old
            && existing != 0
            && block.old == existing
            && block.sdna == meta_sdna
        {
            fill(&mut payload)?;
            tagged = true;
        }
        out.extend(block.encode(header).map_err(|e| e.to_string())?);
        out.extend_from_slice(&payload);
        if let Some(record) = extra {
            let meta = Block {
                code: *b"DATA",
                old: fresh,
                sdna: meta_sdna,
                count: 1,
                len: record.len(),
                start: 0,
            };
            out.extend(meta.encode(header).map_err(|e| e.to_string())?);
            out.extend_from_slice(&record);
        }
    }
    if !tagged {
        return Err(format!(
            "the asset metadata of {plural} '{name}' is not readable"
        ));
    }
    Blend::parse(&out).map_err(|e| e.to_string())?;
    Ok(out)
}
