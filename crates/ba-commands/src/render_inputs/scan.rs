//! Native dependency scan behind `super::Inputs`.
//!
//! Reads external dependencies straight from the native `NativeEngine` document.
//! Only an open, import or targeted media load stamps newly discovered files; `refresh` leaves
//! unseen paths unverified so a render fails closed if a script wrote a path it
//! never loaded.
use super::*;
use ba_blend::{Blend, Value as Record};
use ba_core::dom::{Checkpoint, LibraryChange, LibraryRead, NativeEngine};

const LIBRARIES_MAGIC: &[u8; 4] = b"BLRC";
const LIBRARIES_VERSION: u32 = 1;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Boundary {
    Import,
    Media(MediaId),
    Refresh,
}

#[derive(Default)]
struct Found {
    libraries: BTreeMap<PathBuf, Option<LibraryRead>>,
    files: Vec<(String, PathBuf, Option<MediaId>)>,
    numbered: Vec<(MediaId, PathBuf, Option<(String, i64)>)>,
    unverified: BTreeSet<String>,
    has_cache: bool,
    live_cache: Option<String>,
    simulation_objects: Option<usize>,
}

fn resolve(raw: &str, base: &Path) -> Option<PathBuf> {
    if raw.is_empty() {
        return None;
    }
    let path = match raw.strip_prefix("//") {
        Some(rest) => base.parent().unwrap_or(Path::new("")).join(rest),
        None => PathBuf::from(raw),
    };
    Some(normalize(path))
}

/// Resolve a dependency path against its owning file's folder without touching
/// the filesystem.
#[cfg(feature = "farm")]
pub(crate) fn resolve_export_path(raw: &str, base: &Path) -> Option<PathBuf> {
    resolve(raw, base)
}

/// Return the owning-library filepath of `rec` (`filepath` if present and
/// non-empty, else `name`).
pub(crate) fn record_path(rec: Record<'_>) -> String {
    if rec.field("filepath").is_some() {
        let fp = rec.string("filepath");
        if !fp.is_empty() {
            return fp.to_owned();
        }
    }
    rec.string("name").to_owned()
}

/// Resolve ownership of a nested library chain without retaining handles or
/// opening files. Rejects cycles and chains deeper than 256 levels.
pub fn library_owners<T>(
    mut library: T,
    mut read: impl FnMut(T) -> Result<(i64, String, Option<T>), String>,
) -> Result<Vec<String>, String> {
    let mut visited = BTreeSet::new();
    let mut chain = Vec::new();
    loop {
        let (uid, raw, owner) = read(library)?;
        if !visited.insert(uid) || visited.len() > 256 {
            return Err(format!(
                "circular or excessively deep library chain at {raw}"
            ));
        }
        chain.push(raw);
        let Some(owner) = owner else {
            break;
        };
        library = owner;
    }
    chain.reverse();
    Ok(chain)
}

/// Return the raw filepath chain from the root `.blend` down to `lib_old`
/// (outermost parent first).
pub(crate) fn library_chain(file: &Blend<'_>, lib_old: u64) -> Result<Vec<String>, String> {
    let library = |addr| {
        file.get(addr)
            .filter(|rec| rec.ty() == "Library")
            .ok_or_else(|| "dangling library pointer".to_owned())
    };
    library_owners(lib_old, |addr| {
        let rec = library(addr)?;
        let raw = record_path(rec);
        // An archive's filepath is already complete. Its archive owner is
        // bookkeeping, not another directory in the resolution chain.
        let mut owner = rec.ptr("archive_parent_library");
        if owner != 0 {
            let mut visited = BTreeSet::from([addr]);
            while owner != 0 {
                if !visited.insert(owner) {
                    return Err(format!("circular archive library at {raw}"));
                }
                let owner_rec = library(owner)?;
                if owner_rec.ptr("archive_parent_library") != 0
                    || owner_rec.int("flag")
                        & i64::from(ba_blend::linked::LIBRARY_FLAG_IS_ARCHIVE)
                        != 0
                {
                    return Err(format!("circular or nested archive library at {raw}"));
                }
                owner = owner_rec.ptr("parent");
            }
        }
        let parent = rec.ptr("parent");
        Ok((addr as i64, raw, (parent != 0).then_some(parent)))
    })
}

fn library_base(file: &Blend<'_>, lib_old: u64, blend: &Path) -> Result<PathBuf, String> {
    let mut cur = blend.to_owned();
    for raw in library_chain(file, lib_old)? {
        cur = resolve(&raw, &cur).ok_or_else(|| "empty library filepath".to_owned())?;
    }
    Ok(cur)
}

fn id_base(file: &Blend<'_>, rec: Record<'_>, blend: &Path) -> Result<PathBuf, String> {
    let lib = rec.ptr("id.lib");
    if lib != 0 {
        return library_base(file, lib, blend);
    }
    // A local override of a linked datablock (such as an Image created by
    // `s.link_asset(..., true)`) keeps the master's `//`-relative filepath
    // until edited locally; resolve it against its reference's owning library.
    if let Some(over) = rec.follow("id.override_library")
        && let Some(reference) = over.follow("reference")
    {
        let ref_lib = reference.ptr("id.lib");
        if ref_lib != 0 && record_path(rec) == record_path(reference) {
            return library_base(file, ref_lib, blend);
        }
    }
    Ok(blend.to_owned())
}

fn scan_libraries(eng: &NativeEngine, blend: &Path) -> Result<BTreeMap<PathBuf, Option<LibraryRead>>, String> {
    let file = eng.document();
    let mut out = BTreeMap::new();
    for lib in file.ids("LI") {
        if lib.ptr("packedfile") != 0 {
            continue;
        }
        let path = library_base(file, lib.old(), blend)?;
        if lib.ptr("archive_parent_library") != 0 {
            continue;
        }
        let receipt = eng.loaded_library_at(lib.old(), &path).cloned();
        out.entry(path).and_modify(|prior| {
            if *prior != receipt {
                *prior = None;
            }
        }).or_insert(receipt);
    }
    Ok(out)
}

fn is_simulation_modifier_type(ty: i64) -> bool {
    // Exact Blender 5.3 ModifierType values (matching ba_blend::scene):
    // SOFT_BODY(10), PARTICLE_SYSTEM(19), PARTICLE_INSTANCE(20), EXPLODE(21),
    // CLOTH(22), FLUID_SIM(26), OCEAN(39), DYNAMIC_PAINT(40),
    // MESH_CACHE(46), MESH_SEQUENCE_CACHE(52), FLUID(56).
    matches!(ty, 10 | 19..=22 | 26 | 39 | 40 | 46 | 52 | 56)
}

fn object_simulation(object: Record<'_>) -> (bool, bool) {
    let mut next = object.ptr("modifiers.first");
    if next == 0 { return (false, true); }
    let mut local = true;
    for modifier in object.list("modifiers") {
        local &= object.has_local_block(modifier.old());
        if is_simulation_modifier_type(modifier.int("modifier.type")) {
            return (true, local);
        }
        next = modifier.ptr_at(0);
    }
    // A missing or cyclic link is not a proof of locality. Keep the full
    // walk for that file, including Blender's global-address fallback.
    (false, local && next == 0)
}

fn scan(
    eng: &NativeEngine,
    blend: &Path,
    skip_targets: Option<&serde_json::Value>,
    cached_simulations: Option<usize>,
) -> Result<Found, String> {
    let mut found = Found {
        libraries: scan_libraries(eng, blend)?,
        ..Default::default()
    };
    let file = eng.document();
    for img in file.ids("IM") {
        let source = img.int("source");
        let name = img.id_name();
        if matches!(source, 0 | 4 | 5)
            || (source == 1 && skip_targets.is_some_and(|targets| targets.get(name).is_some()))
        {
            continue;
        }
        let raw = record_path(img);
        if raw.is_empty() || (img.ptr("packedfile") != 0 && img.ptr("packedfiles.first") == 0) {
            continue;
        }
        let base = id_base(file, img, blend)?;
        let label = format!("image:{name}");
        let id = MediaId::of(img);
        if source == 6 {
            let tiles = img.list("tiles");
            if !raw.contains("<UDIM>") && !raw.contains("<UVTILE>") && tiles.count() > 1 {
                found.unverified.insert(label);
                continue;
            }
            for tile in img.list("tiles") {
                let number = tile.int("tile_number");
                if !img.list("packedfiles").any(|pack| pack.int("tile_number") == number) {
                    let raw = ba_core::dom::media::image_udim_path(raw.clone(), number as u32);
                    found.add(&label, &raw, &base, Some(id));
                }
            }
        } else if img.ptr("packedfiles.first") == 0 {
            found.media(label, &raw, &base, id, source == 1, (source == 2).then_some(1));
        }
    }

    let (simulations, local) = cached_simulations.map_or_else(|| {
        file.objects_with_any_pointer(["modifiers.first"]).fold((0, true), |(count, local), object| {
            let (has_simulation, object_local) = object_simulation(object);
            (count + usize::from(has_simulation), local && object_local)
        })
    }, |count| (count, true));
    found.has_cache = simulations != 0;
    found.simulation_objects = local.then_some(simulations);

    for (code, kind) in [("VO", "volume"), ("CF", "cache"), ("VF", "font"), ("SO", "sound"), ("MC", "movie clip")] {
        for item in file.ids(code) {
            if item.ptr("packedfile") != 0 {
                continue;
            }
            let raw = record_path(item);
            if raw.is_empty() || raw.starts_with('<') || raw == ".Bfont" {
                continue;
            }
            let base = id_base(file, item, blend)?;
            let label = format!("{kind}:{}", item.id_name());
            if code == "VO" || code == "CF" {
                found.has_cache = true;
                let duration = (item.int("is_sequence") != 0).then(|| item.int("frame_duration").max(1));
                found.media(label, &raw, &base, MediaId::of(item), code == "VO", duration);
            } else {
                found.add(&label, &raw, &base, None);
            }
        }
    }

    if simulations != 0 {
        for object in file.objects_with_any_pointer(["modifiers.first"]) {
            let base = id_base(file, object, blend)?;
            for modifier in object.list("modifiers") {
                if modifier.ty() == "MeshCacheModifierData" {
                    found.add("mesh cache", modifier.string("filepath"), &base, None);
                }
                if let Some(cache) = modifier.follow("point_cache").or_else(|| modifier.list("ptcaches").next()) {
                    found.point_cache(cache, &base);
                }
            }
            for system in object.list("particlesystem") {
                if let Some(cache) = system.follow("pointcache").or_else(|| system.list("ptcaches").next()) {
                    found.point_cache(cache, &base);
                }
            }
            if let Some(soft) = object.follow("soft")
                && let Some(cache) = soft.follow("shared").and_then(|s| s.follow("pointcache"))
                    .or_else(|| soft.follow("pointcache"))
            {
                found.point_cache(cache, &base);
            }
        }
    }

    for code in ["NT", "MA", "WO", "LA", "SC"] {
        for owner in file.ids(code) {
            let Some(tree) = (if code == "NT" { Some(owner) } else { owner.follow("nodetree") }) else {
                continue;
            };
            for node in tree.list("nodes") {
                if let Some(storage) = node.follow("storage")
                    && matches!(storage.ty(), "NodeShaderTexIES" | "NodeShaderScript")
                    && storage.int("mode") == 1
                {
                    let base = id_base(file, owner, blend)?;
                    found.add(node.string("name"), storage.string("filepath"), &base, None);
                }
            }
        }
    }

    Ok(found)
}

impl Found {
    fn add(&mut self, label: &str, raw: &str, base: &Path, id: Option<MediaId>) {
        if let Some(path) = resolve(raw, base) {
            self.files.push((label.to_owned(), path, id));
        }
    }

    fn media(
        &mut self,
        label: String,
        raw: &str,
        base: &Path,
        id: MediaId,
        remember_siblings: bool,
        duration: Option<i64>,
    ) {
        let Some(path) = resolve(raw, base) else { return };
        let numbered = path.file_stem().and_then(|stem| stem.as_encoded_bytes().last())
            .is_some_and(u8::is_ascii_digit);
        if duration.is_some() && (numbered || raw.contains('#')) {
            self.numbered.push((id, path, duration.map(|duration| (label, duration))));
        } else {
            if remember_siblings && numbered {
                self.numbered.push((id, path.clone(), None));
            }
            self.files.push((label, path, Some(id)));
        }
    }

    fn point_cache(&mut self, cache: Record<'_>, base: &Path) {
        const DISK: i64 = 1 << 6;
        const EXTERNAL: i64 = 1 << 9;
        if cache.int("flag") & (DISK | EXTERNAL) == 0 {
            return;
        }
        let raw = cache.string("path");
        if !raw.is_empty() {
            self.add("point cache", raw, base, None);
        } else if cache.int("flag") & EXTERNAL == 0
            && let Some(stem) = base.file_stem().and_then(|stem| stem.to_str())
        {
            self.add("point cache", &format!("//blendcache_{stem}"), base, None);
        }
    }
}

impl Inputs {
    /// Only the load boundary can introduce a verified path. A later scan sees
    /// file names, not which bytes the session read.
    pub fn rebase(&mut self, eng: &NativeEngine) -> Result<(), CommandError> {
        self.libraries.clear();
        self.files.clear();
        self.sequences.clear();
        self.numbered_seen.clear();
        self.imported(eng)
    }

    pub fn imported(&mut self, eng: &NativeEngine) -> Result<(), CommandError> {
        self.rescan(eng, Boundary::Import, None)
    }

    fn scan_is_current(&self, eng: &NativeEngine) -> bool {
        self.scanned_generation == Some(eng.doc_generation())
            && self.blend.as_deref().unwrap_or(Path::new("")) == Path::new(&eng.file_path())
    }

    pub fn refresh(&mut self, eng: &NativeEngine) -> Result<(), CommandError> {
        if self.scan_is_current(eng) {
            return Ok(());
        }
        self.rescan(eng, Boundary::Refresh, None)
    }

    pub(crate) fn media_loaded(&mut self, eng: &NativeEngine, handle: ba_core::dom::Handle) {
        if let Ok(record) = eng.value(handle) {
            let _ = self.rescan(eng, Boundary::Media(MediaId::of(record)), None);
        }
    }

    /// The file inventory and receipts still use the normal refresh rules.
    /// Owner-local modifier lists only need inspecting on touched objects.
    pub(crate) fn refresh_after(&mut self, eng: &NativeEngine, before: &Checkpoint) -> Result<(), CommandError> {
        if self.scan_is_current(eng) {
            return Ok(());
        }
        let simulations = (|| {
            let (generation, mut count) = self.simulation_objects?;
            // Moving a file changes resolved input paths, not which local
            // objects have simulation data. The inventory is still resolved
            // again below against the new location.
            if generation != before.doc_generation() {
                return None;
            }
            let current = eng.document();
            let previous = before.document();
            let simulation = |file: &Blend<'_>, owner| {
                if file.id_block_meta(owner).is_some_and(|meta| meta.code == *b"OB\0\0")
                    && let Some(object) = file.get(owner)
                {
                    let (found, local) = object_simulation(object);
                    return local.then_some(found);
                }
                Some(false)
            };
            for owner in current.touched_owners_since(previous)? {
                let had = simulation(previous, owner)? as isize;
                let has = simulation(current, owner)? as isize;
                count = count.checked_add_signed(has - had)?;
            }
            Some(count)
        })();
        self.rescan(eng, Boundary::Refresh, simulations)
    }

    fn rescan(&mut self, eng: &NativeEngine, boundary: Boundary, simulations: Option<usize>) -> Result<(), CommandError> {
        let blend = PathBuf::from(eng.file_path());
        self.scanned_generation = None;
        self.simulation_objects = None;
        self.inspection_error = Some("Could not resolve external render inputs".into());
        let found = scan(eng, &blend, None, simulations)
            .map_err(invalid)
            .inspect_err(|e| self.inspection_error = Some(e.message.clone()))?;
        self.simulation_objects = found.simulation_objects.map(|count| (eng.doc_generation(), count));
        self.adopt(blend, found, boundary);
        self.scanned_generation = Some(eng.doc_generation());
        self.inspection_error = None;
        Ok(())
    }

    #[cfg(test)]
    pub(crate) fn has_cache(&self) -> bool {
        self.has_cache
    }

    pub(crate) fn restore_library_receipts(&self, engine: &mut NativeEngine) {
        engine.restore_library_receipts(|path| self.libraries.get(path)?.as_ref()?.content_hash(path));
    }

    pub(crate) fn library_receipts(&self) -> BTreeMap<PathBuf, Option<String>> {
        self.libraries.iter()
            .map(|(path, receipt)| {
                let hash = receipt.as_ref().and_then(|read| read.content_hash(path));
                (path.clone(), hash.map(|hash| hash.to_hex().to_string()))
            })
            .collect()
    }

    /// The linked libraries' receipts, for a parked session: magic, version, count, then each
    /// path and hash (empty when unverified) as a length and UTF-8, all little-endian. `None`
    /// when nothing is linked.
    pub(crate) fn encode_libraries(&self) -> Result<Option<Vec<u8>>, String> {
        if self.libraries.is_empty() {
            return Ok(None);
        }
        let len = |n: usize| {
            u32::try_from(n)
                .map(u32::to_le_bytes)
                .map_err(|_| "library receipts are too large".to_string())
        };
        let mut out = LIBRARIES_MAGIC.to_vec();
        out.extend(LIBRARIES_VERSION.to_le_bytes());
        out.extend(len(self.libraries.len())?);
        for (path, receipt) in &self.libraries {
            let hash = receipt.as_ref().and_then(|read| read.content_hash(path)).map(|hash| hash.to_hex());
            let path = path
                .to_str()
                .ok_or_else(|| format!("library path {} is not UTF-8", path.display()))?;
            for text in [path, hash.as_ref().map_or("", |hash| hash.as_str())] {
                out.extend(len(text.len())?);
                out.extend(text.as_bytes());
            }
        }
        Ok(Some(out))
    }

    /// The inputs of a woken session: the receipts it parked with, so a library edited since
    /// is still refused. `imported` adds the rest.
    pub(crate) fn from_libraries(bytes: &[u8]) -> Result<Self, String> {
        fn take<'a>(rest: &mut &'a [u8], n: usize) -> Result<&'a [u8], String> {
            let (head, tail) = rest
                .split_at_checked(n)
                .ok_or("truncated library receipts")?;
            *rest = tail;
            Ok(head)
        }
        fn number(rest: &mut &[u8]) -> Result<u32, String> {
            let bytes = take(rest, 4)?.try_into().map_err(|_| "bad length")?;
            Ok(u32::from_le_bytes(bytes))
        }
        fn text(rest: &mut &[u8]) -> Result<String, String> {
            let n = number(rest)? as usize;
            String::from_utf8(take(rest, n)?.to_vec()).map_err(|e| e.to_string())
        }
        let mut rest = bytes;
        if take(&mut rest, 4)? != LIBRARIES_MAGIC || number(&mut rest)? != LIBRARIES_VERSION {
            return Err("unsupported library receipts".into());
        }
        let mut inputs = Self::default();
        for _ in 0..number(&mut rest)? {
            let path = PathBuf::from(text(&mut rest)?);
            let hash = text(&mut rest)?;
            let hash = (!hash.is_empty()).then(|| blake3::Hash::from_hex(&hash)).transpose()
                .map_err(|e| format!("invalid library receipt: {e}"))?;
            inputs.libraries.insert(path, hash.map(LibraryRead::from_parked_hash));
        }
        if !rest.is_empty() {
            return Err("trailing bytes in library receipts".into());
        }
        Ok(inputs)
    }

    pub(crate) fn verify_render(&self) -> Result<(), CommandError> {
        if let Some(label) = &self.live_cache {
            return Err(CommandError::new(
                ErrorCode::InvalidState,
                format!("Cannot copy {label}: unbaked or unverified simulation state"),
            )
            .with_hint(
                "Bake the simulation to a portable cache or render locally with Cycles CPU. \
                 Live simulation buffers cannot be copied to a GPU worker.",
            )
            .with_details(json!({"simulation": label})));
        }
        self.verify()
    }

    pub(crate) fn verify_bake(
        &self,
        engine: &NativeEngine,
        targets: &serde_json::Value,
    ) -> Result<(), CommandError> {
        if self.verify_render().is_ok() {
            return Ok(());
        }
        let blend = PathBuf::from(engine.file_path());
        let found = scan(engine, &blend, Some(targets), None).map_err(invalid)?;
        let mut inputs = self.clone();
        inputs.adopt(blend, found, Boundary::Refresh);
        inputs.verify_render()
    }

    pub(crate) fn refresh_libraries(&mut self, eng: &NativeEngine) -> Result<(), CommandError> {
        let blend = PathBuf::from(eng.file_path());
        self.libraries = scan_libraries(eng, &blend).map_err(invalid)?;
        Ok(())
    }

    fn adopt(&mut self, blend: PathBuf, mut found: Found, boundary: Boundary) {
        self.libraries = found.libraries;
        let mut sequences = BTreeMap::new();
        let mut numbered_seen = BTreeSet::new();
        for (id, path, active) in found.numbered {
            numbered_seen.insert(id);
            let previous = self.sequences.remove(&id).filter(|sequence| sequence.anchor == path);
            let duration = active.as_ref().map_or(1, |(_, duration)| *duration);
            let receipt = match boundary {
                Boundary::Media(target) if target == id => Sequence::capture(path, duration),
                Boundary::Import if !self.numbered_seen.contains(&id) => Sequence::capture(path, duration),
                _ => previous,
            };
            if let Some(mut sequence) = receipt {
                sequence.active = active;
                sequences.insert(id, sequence);
            } else if let Some((label, _)) = active {
                found.unverified.insert(label);
            }
        }
        self.sequences = sequences;
        self.numbered_seen = numbered_seen;
        self.blend = (!blend.as_os_str().is_empty()).then_some(blend);
        let mut files = BTreeMap::new();
        let mut labels = BTreeMap::new();
        for (label, path, id) in found.files {
            let stamp = || {
                if script_wrote(&path) { State::Unverified } else { load(&path) }
            };
            if matches!(boundary, Boundary::Media(target) if Some(target) == id) {
                // Loading a newly authored file is its first observation. An overwrite
                // is not a second chance to approve an existing input in the same run.
                let first_load = !files.contains_key(&path) && !self.files.contains_key(&path);
                let state = if script_write_affects(&path, first_load) { State::Unverified } else { load(&path) };
                files.insert(path.clone(), state);
            } else if !files.contains_key(&path) {
                let state = self.files.remove(&path).unwrap_or_else(|| match boundary {
                    Boundary::Import => stamp(),
                    _ => State::Unverified,
                });
                files.insert(path.clone(), state);
            }
            labels.entry(path).or_insert(label);
        }
        self.files = files;
        self.labels = labels;
        self.unverified = found.unverified;
        self.has_cache = found.has_cache;
        self.live_cache = found.live_cache;
    }

    pub(crate) fn verify_libraries(&self) -> Result<(), CommandError> {
        for (path, before) in &self.libraries {
            let label = self
                .labels
                .get(path)
                .map(String::as_str)
                .unwrap_or("linked library");
            let Some(receipt) = before else {
                return Err(input_error(
                    label,
                    path,
                    "missing or unverified linked library",
                ));
            };
            if let Err(change) = receipt.check_current(path) {
                let reason = match change {
                    LibraryChange::Size => "linked library changed size; reopen the shot",
                    LibraryChange::ChangedOrMissing => "linked library changed or missing; reopen the shot",
                };
                return Err(input_error(label, path, reason));
            }
        }
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use ba_blend::Block;

    fn write_cstr(dst: &mut [u8], text: &str) {
        let bytes = text.as_bytes();
        let n = bytes.len().min(dst.len().saturating_sub(1));
        dst[..n].copy_from_slice(&bytes[..n]);
    }

    #[test]
    fn rebase_and_refresh_on_empty_native_scene() {
        let eng = NativeEngine::new().unwrap();
        let mut inputs = Inputs::default();
        inputs.rebase(&eng).unwrap();
        assert!(inputs.is_empty());
        assert!(!inputs.has_cache());
        inputs.refresh(&eng).unwrap();
        inputs.verify_render().unwrap();
        inputs.verify_libraries().unwrap();
    }

    fn compare_incremental_refresh(inputs: &mut Inputs, engine: &NativeEngine, before: &Checkpoint) {
        let describe = |e: CommandError| (e.code, e.message, e.details);
        let mut full = inputs.clone();
        assert_eq!(inputs.refresh_after(engine, before).map_err(describe), full.refresh(engine).map_err(describe));
        assert_eq!(inputs.files, full.files);
        assert_eq!(inputs.labels, full.labels);
        assert_eq!(inputs.libraries, full.libraries);
        assert_eq!(inputs.unverified, full.unverified);
        assert_eq!(inputs.simulation_objects, full.simulation_objects);
        assert_eq!(inputs.has_cache(), full.has_cache());
        assert_eq!(inputs.verify_render().map_err(describe), full.verify_render().map_err(describe));
        assert_eq!(inputs.verify_libraries().map_err(describe), full.verify_libraries().map_err(describe));
    }

    #[test]
    fn local_modifier_refresh_preserves_file_receipts_and_follows_undo_and_relative_paths() {
        use ba_core::dom::{Kind, ResetSpec};
        let work = tempfile::tempdir().unwrap();
        let base = work.path().join("shot");
        let alternate = work.path().join("alternate");
        std::fs::create_dir(&base).unwrap();
        std::fs::create_dir(&alternate).unwrap();
        let tex = base.join("input.png");
        std::fs::write(&tex, b"loaded bytes").unwrap();
        std::fs::write(alternate.join("input.png"), b"different root").unwrap();

        let factory = ResetSpec { factory: true, ..Default::default() }.encode().unwrap();
        let mut eng = NativeEngine::from_bytes(&factory).unwrap();
        eng.file_set_filepath(Some(base.join("shot.blend").to_str().unwrap())).unwrap();
        let img = eng.create(Kind::Image, "External").unwrap();
        eng.set_image_filepath(img, "//input.png").unwrap();
        let cube = eng.find(Kind::Object, "Cube").unwrap();
        eng.editor_undo_push().unwrap();

        let mut inputs = Inputs::default();
        inputs.rebase(&eng).unwrap();
        assert!(inputs.verify_render().is_ok());
        assert!(!inputs.has_cache());

        let before = eng.checkpoint();
        let cloth = eng.create_modifier(cube, "CLOTH", "Local Cloth").unwrap();
        compare_incremental_refresh(&mut inputs, &eng, &before);
        assert!(inputs.has_cache());
        eng.editor_undo_push().unwrap();
        let with_cloth = eng.checkpoint();

        std::fs::write(&tex, b"modified file bytes").unwrap();
        eng.set_vec(cube, "location", &[1., 2., 3.]).unwrap();
        compare_incremental_refresh(&mut inputs, &eng, &with_cloth);
        assert!(inputs.verify_render().is_err());

        let before = eng.checkpoint();
        eng.remove_modifier(cube, cloth).unwrap();
        compare_incremental_refresh(&mut inputs, &eng, &before);
        assert!(!inputs.has_cache());
        eng.editor_undo_push().unwrap();

        let before = eng.checkpoint();
        assert!(eng.editor_undo_step(false).unwrap());
        compare_incremental_refresh(&mut inputs, &eng, &before);
        assert!(inputs.has_cache());
        assert!(inputs.verify_render().is_err());

        let before = eng.checkpoint();
        eng.file_set_filepath(Some(alternate.join("shot.blend").to_str().unwrap())).unwrap();
        compare_incremental_refresh(&mut inputs, &eng, &before);
        assert_eq!(inputs.files.get(&alternate.join("input.png")), Some(&State::Unverified));
        assert!(inputs.verify_render().is_err());

        let before = eng.checkpoint();
        eng.restore(&with_cloth).unwrap();
        compare_incremental_refresh(&mut inputs, &eng, &before);
        assert!(inputs.has_cache());
    }

    #[cfg(unix)]
    #[test]
    fn loaded_image_link_cannot_be_retargeted_without_reloading() {
        let dir = tempfile::tempdir().unwrap();
        let image = dir.path().join("image.png");
        let original = dir.path().join("original.png");
        let replacement = dir.path().join("replacement.png");
        std::fs::write(&original, b"image").unwrap();
        std::fs::hard_link(&original, &replacement).unwrap();
        std::os::unix::fs::symlink(&original, &image).unwrap();

        let mut inputs = Inputs::default();
        inputs.loaded(&image);
        inputs.verify().unwrap();

        std::fs::remove_file(&image).unwrap();
        std::os::unix::fs::symlink(&replacement, &image).unwrap();
        let refused = inputs.verify().unwrap_err();
        assert!(refused.message.contains("changed content, identity or modification time"), "{refused:?}");

        inputs.loaded(&image);
        inputs.verify().unwrap();
    }

    #[test]
    fn library_owners_rejects_cycles() {
        let err = library_owners(1i64, |id| match id {
            1 => Ok((1, "//a.blend".into(), Some(2))),
            2 => Ok((2, "//b.blend".into(), Some(1))),
            _ => unreachable!(),
        })
        .unwrap_err();
        assert!(err.contains("circular"));
    }

    #[test]
    fn verify_bake_skips_target_image_even_when_listed_by_external_paths() {
        let dir = tempfile::tempdir().unwrap();
        let blend_path = dir.path().join("scene.blend");
        let bake_path = dir.path().join("baked.png");
        let other_path = dir.path().join("other.png");
        std::fs::write(&bake_path, b"before").unwrap();
        std::fs::write(&other_path, b"other").unwrap();

        let mut eng = NativeEngine::new().unwrap();
        eng.file_set_filepath(Some(blend_path.to_str().unwrap()))
            .unwrap();
        let img = eng
            .create(ba_core::dom::Kind::Image, "BakeTarget")
            .unwrap();
        eng.set_image_filepath(img, "//baked.png").unwrap();

        // Without rebasing, BakeTarget is unverified.
        let mut inputs = Inputs::default();
        inputs.refresh(&eng).unwrap();
        assert!(inputs.verify_render().is_err());
        // verify_bake ignores BakeTarget (including from external_paths_json).
        inputs
            .verify_bake(&eng, &json!({"BakeTarget": ["Cube"]}))
            .unwrap();
        // A second unverified image still fails verify_bake.
        let other = eng.create(ba_core::dom::Kind::Image, "OtherImg").unwrap();
        eng.set_image_filepath(other, "//other.png").unwrap();
        assert!(
            inputs
                .verify_bake(&eng, &json!({"BakeTarget": ["Cube"]}))
                .is_err()
        );
    }

    fn insert_libraries(raw: &mut Vec<u8>, entries: &[(u64, &str, u16, u64)]) {
        let base = Blend::parse(raw).unwrap();
        let (dna, header) = (base.dna(), base.header());
        let ptr_sz = header.pointer_size;
        let sdna = dna.find("Library").unwrap();
        let size = dna.structure(sdna).unwrap().size;
        let name = dna.field(dna.find("ID").unwrap(), "name").unwrap();
        let filepath = dna.field(sdna, "filepath").unwrap();
        let flag = dna.field(sdna, "flag").unwrap();
        let archive_parent = dna.field(sdna, "archive_parent_library").unwrap();
        let insert_at = base.blocks().iter().find(|b| b.code == *b"DNA1").unwrap().start
            - header.block_size();
        let mut inserted = Vec::new();
        for (i, &(old, path, flags, owner)) in entries.iter().enumerate() {
            let mut payload = vec![0; size];
            write_cstr(
                &mut payload[name.offset..name.offset + name.size],
                &format!("LILibrary.{i:03}"),
            );
            write_cstr(&mut payload[filepath.offset..filepath.offset + filepath.size], path);
            payload[flag.offset..flag.offset + flag.size]
                .copy_from_slice(&flags.to_le_bytes()[..flag.size]);
            payload[archive_parent.offset..archive_parent.offset + ptr_sz]
                .copy_from_slice(&owner.to_le_bytes()[..ptr_sz]);
            inserted.extend(
                Block { code: *b"LI\0\0", old, sdna, count: 1, len: size, start: 0 }
                    .encode(header)
                    .unwrap(),
            );
            inserted.extend(payload);
        }
        raw.splice(insert_at..insert_at, inserted);
    }

    #[test]
    fn linked_image_resolves_against_owning_library() {
        use ba_blend::linked::LIBRARY_FLAG_IS_ARCHIVE;

        let dir = tempfile::tempdir().unwrap();
        let lib_dir = dir.path().join("assets");
        let lib_blend = lib_dir.join("rig.blend");
        let tex_path = lib_dir.join("tex").join("albedo.png");
        std::fs::create_dir_all(tex_path.parent().unwrap()).unwrap();
        std::fs::write(&tex_path, b"png").unwrap();

        let mut eng = NativeEngine::new().unwrap();
        let img = eng.create(ba_core::dom::Kind::Image, "Albedo").unwrap();
        eng.set_image_filepath(img, "//tex/albedo.png").unwrap();
        eng.file_save_exact(&lib_blend).unwrap();
        let base = eng.document();
        let owner = base.blocks().iter().map(|b| b.old).max().unwrap_or(0) + 0x2000;
        let archive = owner + 0x2000;
        let ptr_sz = base.header().pointer_size;
        let id_lib = base.dna().field(base.dna().find("ID").unwrap(), "lib").unwrap();
        let im = base.ids("IM").find(|v| v.id_name() == "Albedo").unwrap();
        let lib_at = base.block(im.old()).unwrap().start + id_lib.offset;
        let lib_path = "//assets/rig.blend";
        let root_blend = dir.path().join("main.blend");

        for linked_lib in [owner, archive] {
            let mut raw = base.as_bytes().to_vec();
            raw[lib_at..lib_at + ptr_sz].copy_from_slice(&linked_lib.to_le_bytes()[..ptr_sz]);
            insert_libraries(
                &mut raw,
                &[
                    (owner, lib_path, 0, 0),
                    (archive, lib_path, LIBRARY_FLAG_IS_ARCHIVE, owner),
                ],
            );
            std::fs::write(&root_blend, raw).unwrap();
            let patched = NativeEngine::open(&root_blend).unwrap();
            assert_eq!(library_chain(patched.document(), archive).unwrap(), [lib_path]);
            assert_eq!(
                scan_libraries(&patched, &root_blend).unwrap().into_keys().collect::<Vec<_>>(),
                [normalize(lib_blend.clone())],
            );
            let mut inputs = Inputs::default();
            inputs.rebase(&patched).unwrap();
            inputs.verify_libraries().unwrap();
            inputs.verify_render().unwrap();
            assert_eq!(inputs.paths().collect::<Vec<_>>(), [lib_blend.as_path(), tex_path.as_path()]);
        }
    }

    #[test]
    fn archive_library_rejects_dangling_cyclic_and_nested_owners() {
        use ba_blend::linked::LIBRARY_FLAG_IS_ARCHIVE as ARCHIVE;

        let eng = NativeEngine::new().unwrap();
        let base = eng.document();
        let archive = base.blocks().iter().map(|b| b.old).max().unwrap_or(0) + 0x2000;
        let owner = archive + 0x2000;
        let path = "//assets/rig.blend";

        for (extra, expected) in [
            (None, "dangling"),
            (Some((owner, path, ARCHIVE, archive)), "circular"),
            (Some((owner, path, ARCHIVE, 0)), "nested archive"),
        ] {
            let mut raw = base.as_bytes().to_vec();
            let mut entries = vec![(archive, path, ARCHIVE, owner)];
            entries.extend(extra);
            insert_libraries(&mut raw, &entries);
            let file = Blend::parse(&raw).unwrap();
            let err = library_chain(&file, archive).unwrap_err();
            assert!(err.contains(expected), "{err}");
        }
    }

    #[test]
    fn overridden_linked_image_resolves_against_owning_library() {
        let dir = tempfile::tempdir().unwrap();
        let lib_dir = dir.path().join("assets");
        let lib_blend = lib_dir.join("prop.blend");
        let tex_path = lib_dir.join("tex").join("paint.png");
        std::fs::create_dir_all(tex_path.parent().unwrap()).unwrap();
        std::fs::write(&tex_path, b"png").unwrap();

        let mut master = NativeEngine::new().unwrap();
        let img = master.create(ba_core::dom::Kind::Image, "Paint").unwrap();
        master.set_image_filepath(img, "//tex/paint.png").unwrap();
        master.file_save_exact(&lib_blend).unwrap();

        let master_bytes = std::fs::read(&lib_blend).unwrap();
        let parsed = Blend::parse(&master_bytes).unwrap();
        let img_old = parsed
            .ids("IM")
            .find(|v| v.id_name() == "Paint")
            .unwrap()
            .old();

        // Unsaved shot session linking the image with Mode::Override.
        let mut shot = NativeEngine::new().unwrap();
        let lib_str = lib_blend.to_str().unwrap();
        shot.load_ids_with_source_path(
            &parsed,
            lib_str,
            lib_str,
            &[img_old],
            ba_blend::linker::Mode::Override,
        )
        .unwrap();

        let mut inputs = Inputs::default();
        inputs.imported(&shot).unwrap();
        inputs.verify_libraries().unwrap();
        inputs.verify_render().unwrap();
        let tracked: Vec<&Path> = inputs.paths().collect();
        assert_eq!(tracked, vec![lib_blend.as_path(), tex_path.as_path()]);

        let before = shot.checkpoint();
        let new_tex = lib_dir.join("tex").join("paint-new.png");
        std::fs::write(&new_tex, b"new image").unwrap();
        master.set_image_filepath(img, "//tex/paint-new.png").unwrap();
        master.file_save_exact(&lib_blend).unwrap();
        compare_incremental_refresh(&mut inputs, &shot, &before);
        assert!(inputs.verify_libraries().is_err());

        let updated_bytes = std::fs::read(&lib_blend).unwrap();
        let updated = Blend::parse(&updated_bytes).unwrap();
        let mut reopened = NativeEngine::new().unwrap();
        reopened.load_ids_with_source_path(&updated, lib_str, lib_str, &[img_old], ba_blend::linker::Mode::Override).unwrap();
        inputs.rebase(&reopened).unwrap();
        assert_eq!(inputs.paths().collect::<Vec<_>>(), vec![lib_blend.as_path(), new_tex.as_path()]);
        assert!(inputs.verify_libraries().is_ok());
        assert!(inputs.verify_render().is_ok());
    }
}