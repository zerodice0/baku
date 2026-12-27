use super::*;
use serde::{Deserialize, Serialize};
use ba_core::dom::AssetJob;
use sha2::{Digest, Sha256};
use std::{collections::{BTreeMap, BTreeSet}, hash::{DefaultHasher, Hash, Hasher},
    io::{Read, Write}, path::{Component, Path, PathBuf}};

const ESSENTIALS: &str = "https://cdn.extensions.blender.org/asset-libraries/essentials/";
const META: &str = "_asset-library-meta.json";
const CATALOG: &str = "blender_assets.cats.txt";
const CACHE: &str = "_v1/baku-listing.json";

#[derive(Clone)]
struct Library { id: String, root: PathBuf, url: String, custom_index: Option<usize>, token: Option<String> }
#[derive(Deserialize)]
struct Reference { url: String, hash: String }
#[derive(Deserialize)]
struct Meta { api_versions: BTreeMap<String, Reference> }
#[derive(Deserialize)]
struct Index { pages: Vec<Reference>, #[serde(default)] catalogs: Vec<Catalog> }
#[derive(Deserialize)]
struct Catalog { path: String, simple_name: Option<String>, uuids: Vec<String> }
#[derive(Deserialize)]
struct Page { assets: Vec<Asset>, files: Vec<File> }
#[derive(Deserialize, Serialize)]
struct Asset { name: String, id_type: String, files: Vec<String>, #[serde(flatten)] metadata: BTreeMap<String, Value> }
#[derive(Deserialize, Serialize)]
struct File { path: String, #[serde(default)] url: String, size_in_bytes: u64, hash: String }
#[derive(Deserialize, Serialize)]
struct Listing {
    assets: Vec<Asset>,
    files: BTreeMap<String, File>,
    #[serde(default)]
    catalog_paths: BTreeMap<String, String>,
}

struct Transfer {
    jail: crate::native_script_ops::fs::Jail,
    limit: u64,
}

impl Transfer {
    fn new(library: &Library, limit: u64) -> Self {
        Self { jail: crate::native_script_ops::fs::Jail::new(Some(library.root.clone()), Vec::new(), limit), limit }
    }

    fn resolve(&self, name: &str, write: bool) -> Rna<PathBuf> {
        let name = safe_path(name, true)?.to_str().ok_or_else(|| ShimError::value("asset cache path is not UTF-8"))?;
        self.jail.resolve(if write { "write" } else { "read" }, name, write).map_err(ShimError::value)
    }

    fn json<T: serde::de::DeserializeOwned>(&self, reader: impl Read) -> Rna<T> {
        serde_json::from_reader(std::io::BufReader::new(reader.take(self.limit)))
            .map_err(|err| ShimError::value(format!("could not parse remote asset listing: {err}")))
    }

    fn cached_listing(&self) -> Rna<Option<Listing>> {
        let path = self.resolve(CACHE, false)?;
        match std::fs::File::open(path) {
            Ok(input) => self.json(input).map(Some),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(error) => Err(ShimError::value(error)),
        }
    }
}

fn check_cancelled(job: Option<&AssetJob>) -> Rna<()> {
    job.map_or(Ok(()), AssetJob::check_cancelled)
}

fn internet(e: &NativeEngine) -> bool {
    e.with_user_preferences(|u| Ok(u.int(u.root(), "flag").unwrap_or(0) & (1 << 9) != 0)).unwrap_or(false)
}

fn libraries(e: &NativeEngine) -> Vec<Library> {
    e.with_user_preferences(|u| {
        let mut result = Vec::new();
        let cache=std::env::var_os("XDG_CACHE_HOME").map(PathBuf::from).filter(|path|path.is_absolute())
            .or_else(||ba_protocol::platform::home_dir().map(|home|home.join(".cache")));
        if u.int(u.root(), "asset_flag").unwrap_or(1) & 1 != 0 {
            if let Some(cache)=&cache {
                result.push(Library { id: "ESSENTIALS".to_owned(), root: cache.join("baku/remote-assets/online-essentials"),
                    url: ESSENTIALS.to_owned(), custom_index: None, token: None });
            }
        }
        for (index, entry) in u.list(u.root(), "asset_libraries").enumerate() {
            let flag = u.int(entry, "flag").unwrap_or(0);
            if flag & 6 != 4 { continue; }
            let (Some(id), Some(url)) = (u.text(entry, "name"), u.text(entry, "remote_url")) else { continue; };
            let dir = u.text(entry, "resolved_dirpath").filter(|path| !path.is_empty())
                .or_else(|| u.text(entry, "dirpath")).unwrap_or("");
            if Path::new(dir).is_absolute() && url.starts_with("https://") {
                let token = (flag & 8 != 0).then(|| u.text_pointer(entry, "auth_token").filter(|t| !t.is_empty()).map(str::to_owned)).flatten();
                result.push(Library { id: id.to_owned(), root: dir.into(), url: url.to_owned(), custom_index: Some(index), token });
            }
        }
        if let (Some(project),Some(cache))=(e.blender_project(),cache) {
            use ba_core::dom::ProjectValue;
            let offset=u.list(u.root(),"asset_libraries").count();
            for (index,entry) in project.list("asset_libraries").iter().enumerate() {
                let field=|key|entry.get(key).and_then(ProjectValue::as_str).filter(|v|!v.is_empty());
                let (Some(id),Some(url))=(field("name"),field("url")) else {continue;};
                // A project entry with the same name must not affect a user-level remote library.
                if !project.asset_library_enabled(entry) || !url.starts_with("https://")
                    || result.iter().any(|item|item.id==id) {continue;}
                let name=field("uuid").map(str::to_ascii_lowercase).unwrap_or_else(||format!("{:x}",Sha256::digest(url.as_bytes())));
                let root=cache.join("baku/remote-assets/project").join(name);
                result.push(Library{id:id.to_owned(),root,url:url.to_owned(),custom_index:Some(offset+index),
                    token:field("access_token").map(str::to_owned)});
            }
        }
        Ok(result)
    }).unwrap_or_default()
}

fn context_libraries(e: &NativeEngine, t: &Targets) -> Vec<Library> {
    let mut libraries = libraries(e);
    let active = t.member_value("asset_library_reference");
    let ident = active.and_then(|v| v.get("asset_library_identifier").or_else(|| v.get("name"))).and_then(Value::as_str);
    let ty = active.and_then(|v| v.get("type")).and_then(Value::as_str);
    if let Some(ident) = ident.filter(|id| !id.is_empty()) {
        libraries.retain(|library| library.id == ident);
    } else if let Some(ty) = ty {
        match ty {
            "LOCAL" => libraries.clear(),
            "CUSTOM" => {
                let dir = active.and_then(|value| value.get("directory")).and_then(Value::as_str).map(Path::new);
                libraries.retain(|library| dir == Some(library.root.as_path()));
            }
            "ESSENTIALS" | "ONLINE_ESSENTIALS" => libraries.retain(|library| library.custom_index.is_none()),
            _ => {}
        }
    } else if let Some((5, space)) = t.area_space(e) {
        let kind = e.value(space).ok().and_then(|v| v.follow("asset_params"));
        match kind.map(|v| v.int("asset_library_ref.type")) {
            Some(1) | None => libraries.clear(),
            Some(3 | 4) => libraries.retain(|library| library.custom_index.is_none()),
            Some(100..) => {
                let index = kind.and_then(|v| usize::try_from(v.int("asset_library_ref.custom_library_index")).ok());
                libraries.retain(|library| index.is_some() && library.custom_index == index);
            }
            _ => {}
        }
    } else { libraries.clear(); }
    libraries
}

fn admitted(run: &Run<'_>) -> Rna<()> {
    if run.policy.confined() || run.policy.rollback { return Err(ShimError::value("remote downloads are not permitted in this run")); }
    if !internet(run.engine) { return Err(ShimError::value("Online access is disabled in the Preferences")); }
    Ok(())
}

fn safe_path(path: &str, internal: bool) -> Rna<&Path> {
    let p = Path::new(path);
    if path.is_empty() || path.contains(['\\', ':', '\0']) || path.split('/').any(|x| x.is_empty() || matches!(x, "." | ".."))
        || !p.components().all(|item| matches!(item, Component::Normal(_)))
        || !internal && path.starts_with('_') { return Err(ShimError::value("invalid asset library relative path")); }
    Ok(p)
}

fn remote(library: &Library, path: &str, hash: Option<&str>) -> Rna<Box<dyn Read>> {
    let base = library.url.strip_suffix(META).unwrap_or(&library.url).trim_end_matches('/');
    let endpoint = if path.starts_with("https://") { path.to_owned() }
        else if path.starts_with('/') && !path.starts_with("//") {
            let offset = base[8..].find('/').map(|n| n + 8).unwrap_or(base.len());
            format!("{}{path}", &base[..offset])
        } else { format!("{base}/{path}") };
    let request = if let Some(hash) = hash {
        let hash = digest_hex(hash)?;
        format!("{endpoint}{}hash={hash}", if endpoint.contains('?') { '&' } else { '?' })
    } else { endpoint };
    match library.token.as_deref() {
        Some(token) => ba_ext::download_asset_https(&request, &library.url, token),
        None => ba_ext::download_public_https(&request),
    }.map_err(ShimError::value)
}

fn digest_hex(hash: &str) -> Rna<&str> {
    let Some((algo, hex)) = hash.split_once(':') else { return Err(ShimError::value("missing asset hash algorithm")); };
    if !algo.eq_ignore_ascii_case("SHA256") || hex.len() != 64 || !hex.bytes().all(|c| c.is_ascii_hexdigit()) {
        return Err(ShimError::value("invalid asset SHA256 digest"));
    }
    Ok(hex)
}

fn listing(transfer: &Transfer, library: &Library, job: Option<&AssetJob>, count_pages: bool) -> Rna<(Listing, String)> {
    check_cancelled(job)?;
    let path = transfer.resolve(CACHE, true)?;
    let catalog_path = transfer.resolve(CATALOG, true)?;
    let meta: Meta = transfer.json(remote(library, META, None)?)?;
    let endpoint = meta.api_versions.get("v1").ok_or_else(|| ShimError::value("asset library does not provide v1 listings"))?;
    check_cancelled(job)?;
    let index: Index = transfer.json(remote(library, &endpoint.url, Some(&endpoint.hash))?)?;
    let mut entries = Listing { assets: Vec::new(), files: BTreeMap::new(), catalog_paths: BTreeMap::new() };
    let pages = job.filter(|_| count_pages);
    if let Some(pages) = pages { pages.set_total(index.pages.len() as u64); }
    for endpoint in index.pages {
        check_cancelled(job)?;
        let page: Page = transfer.json(remote(library, &endpoint.url, Some(&endpoint.hash))?)?;
        for file in page.files {
            safe_path(&file.path, false)?;
            digest_hex(&file.hash)?;
            entries.files.insert(file.path.clone(), file);
        }
        entries.assets.extend(page.assets);
        if let Some(pages) = pages { pages.advance(1); }
    }
    if entries.assets.iter().any(|asset| asset.files.is_empty() || asset.files.iter().any(|path| !entries.files.contains_key(path))) {
        return Err(ShimError::value("asset listing references a file that is not in the listing"));
    }
    let mut catalogs = String::from("# This is an Asset Catalog Definition file for Blender.\nVERSION 1\n\n");
    for catalog in index.catalogs {
        if catalog.path.contains(['\r', '\n', ':']) { continue; }
        let simple_name = catalog.simple_name.unwrap_or_else(|| catalog.path.replace('/', "-"));
        if simple_name.contains(['\r', '\n']) { continue; }
        for uuid in catalog.uuids {
            if uuid.contains(['\r', '\n', ':']) { continue; }
            use std::fmt::Write;
            writeln!(catalogs, "{uuid}:{}:{simple_name}", catalog.path).expect("writing to a String");
            entries.catalog_paths.insert(uuid, catalog.path.clone());
        }
    }
    check_cancelled(job)?;
    std::fs::create_dir_all(path.parent().ok_or_else(|| ShimError::value("asset listing needs a parent directory"))?).map_err(ShimError::value)?;
    ba_supervisor::durable::write_atomic(&catalog_path, catalogs.as_bytes()).map_err(ShimError::value)?;
    ba_supervisor::durable::write_atomic(&path, &serde_json::to_vec(&entries).map_err(ShimError::value)?).map_err(ShimError::value)?;
    Ok((entries, catalogs))
}

pub(super) fn reload_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { internet(e) && !context_libraries(e, t).is_empty() }

pub(super) fn reload(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    admitted(run)?;
    let libraries = context_libraries(run.engine, t);
    if libraries.is_empty() { return Ok(CANCELLED); }
    for library in libraries {
        let transfer = Transfer::new(&library, run.max_heap_bytes);
        run.engine.asset_job_submit(format!("listing:{}", library.id), library.id.clone(),
            "LISTING", "asset.library_reload_listing", move |job| {
                let (_, catalogs) = listing(&transfer, &library, Some(job), true)?;
                Ok(Some((library.root.to_string_lossy().into_owned(), catalogs)))
            })?;
    }
    Ok(FINISHED)
}

fn selected(t: &Targets) -> Vec<&Value> {
    if let Some(items) = t.member_value("selected_assets").and_then(Value::as_array).filter(|v| !v.is_empty()) {
        items.iter().collect()
    } else { t.member_value("asset").into_iter().collect() }
}

pub(super) fn download_poll(e: &NativeEngine, _: &Targets, _: &str) -> bool { internet(e) }
pub(super) fn downloads_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    internet(e) && selected(t).into_iter().any(|v| v.get("needs_download").and_then(Value::as_bool)
        .or_else(|| v.get("is_online").and_then(Value::as_bool)).unwrap_or(false))
}

fn download_file(transfer: &Transfer, lib: &Library, file: &File, online: bool, job: Option<&AssetJob>) -> Rna<()> {
    check_cancelled(job)?;
    let dest = transfer.resolve(&file.path, online)?;
    let expected = digest_hex(&file.hash)?;
    if let Ok(existing) = std::fs::File::open(&dest) && existing.metadata().is_ok_and(|m| m.len() == file.size_in_bytes) {
        let mut digest = Sha256::new();
        std::io::copy(&mut std::io::BufReader::new(existing), &mut digest).map_err(ShimError::value)?;
        if format!("{:x}", digest.finalize()).eq_ignore_ascii_case(expected) {
            if let Some(job) = job { job.advance(file.size_in_bytes); }
            return Ok(());
        }
    }
    if !online { return Err(ShimError::missing("the asset is not available offline")); }
    let dir = dest.parent().ok_or_else(|| ShimError::value("asset path needs a parent directory"))?;
    std::fs::create_dir_all(dir).map_err(ShimError::value)?;
    let mut output = tempfile::NamedTempFile::new_in(dir).map_err(ShimError::value)?;
    let url = if file.url.is_empty() { &file.path } else { &file.url };
    let mut reader = remote(lib, url, None)?.take(file.size_in_bytes.saturating_add(1));
    let mut digest = Sha256::new();
    let mut total = 0;
    let mut buf = [0; 65536];
    loop {
        check_cancelled(job)?;
        let n = reader.read(&mut buf).map_err(ShimError::value)?;
        if n == 0 { break; }
        total += n as u64;
        if total > file.size_in_bytes {
            return Err(ShimError::value("asset download exceeds the advertised file size"));
        }
        digest.update(&buf[..n]);
        output.write_all(&buf[..n]).map_err(ShimError::value)?;
        if let Some(job) = job { job.advance(n as u64); }
    }
    if total != file.size_in_bytes || !format!("{:x}", digest.finalize()).eq_ignore_ascii_case(expected) {
        return Err(ShimError::value(format!("asset data does not match its listing: {}", file.path)));
    }
    output.as_file().sync_all().map_err(ShimError::value)?;
    check_cancelled(job)?;
    output.persist(&dest).map_err(ShimError::value)?;
    Ok(())
}

pub(super) fn download<const MANY: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    admitted(run)?;
    let mut requests = BTreeSet::new();
    if MANY {
        for item in selected(t) {
            if !item.get("needs_download").or_else(|| item.get("is_online")).and_then(Value::as_bool).unwrap_or(false) { continue; }
            let id = item.get("asset_library_identifier").and_then(Value::as_str).unwrap_or("");
            let ty = item.get("asset_library_type").and_then(Value::as_str).unwrap_or("CUSTOM");
            let Some(relative) = item.get("relative_asset_identifier").and_then(Value::as_str) else { continue; };
            requests.insert((ty, id, relative.replace('\\', "/")));
        }
    } else {
        let ty = operator_string(k, "asset_library_type", "LOCAL")?;
        let id = operator_string(k, "asset_library_identifier", "")?;
        if ty == "LOCAL" { return Ok(CANCELLED); }
        let relative = operator_string(k, "relative_asset_identifier", "")?;
        if relative.is_empty() { return Ok(CANCELLED); }
        requests.insert((ty, id, relative.replace('\\', "/")));
    }
    let mut scheduled = false;
    for library in libraries(run.engine) {
        let requests: BTreeSet<_> = requests.iter().filter(|(ty, id, _)| match *ty {
            "ESSENTIALS" | "ONLINE_ESSENTIALS" => library.custom_index.is_none(),
            "CUSTOM" => library.custom_index.is_some() && *id == library.id,
            _ => false,
        }).map(|(_, _, relative)| relative.clone()).collect();
        if requests.is_empty() { continue; }
        let mut hash = DefaultHasher::new();
        requests.hash(&mut hash);
        let key = format!("download:{}:{:016x}", library.id, hash.finish());
        scheduled = true;
        let transfer = Transfer::new(&library, run.max_heap_bytes);
        let operator = if MANY { "asset.assets_download" } else { "asset.asset_download" };
        run.engine.asset_job_submit(key, library.id.clone(), "DOWNLOAD", operator, move |job| {
            let (entries, catalogs) = match transfer.cached_listing()? {
                Some(entries) => (entries, None),
                None => {
                    let (entries, catalogs) = listing(&transfer, &library, Some(job), false)?;
                    (entries, Some(catalogs))
                }
            };
            let mut files = BTreeSet::new();
            for asset in &entries.assets {
                let Some(file) = asset.files.first() else { continue; };
                for relative in &requests {
                    if matches_asset(asset, file, relative) {
                        files.extend(asset.files.iter().map(String::as_str));
                    }
                }
            }
            if files.is_empty() { return Err(ShimError::missing("asset not found in its remote library listing")); }
            let files = files.into_iter().map(|path| entries.files.get(path).filter(|file| file.path == path)
                .ok_or_else(|| ShimError::value("invalid remote asset file record"))).collect::<Rna<Vec<_>>>()?;
            job.set_total(files.iter().fold(0u64, |total, file| total.saturating_add(file.size_in_bytes)));
            for file in files {
                safe_path(&file.path, false)?;
                download_file(&transfer, &library, file, true, Some(job))?;
            }
            Ok(catalogs.map(|text| (library.root.to_string_lossy().into_owned(), text)))
        })?;
    }
    Ok(if scheduled || MANY { FINISHED } else { CANCELLED })
}

fn matches_asset(asset: &Asset, file: &str, relative: &str) -> bool {
    relative.strip_prefix(file).and_then(|rest| rest.strip_prefix('/')).and_then(|rest| rest.split_once('/'))
        .is_some_and(|(group, name)| (group.eq_ignore_ascii_case(&asset.id_type) || group == id_group(&asset.id_type)) && name == asset.name)
}

pub(in crate::native_script_ops) fn read_online_asset(run:&Run<'_>,library_id:Option<&str>,identifier:&str)->Rna<(PathBuf,Vec<u8>)> {
    if run.policy.confined() || run.policy.rollback {
        return Err(ShimError::value("remote asset imports are not permitted in this run"));
    }
    let library=libraries(run.engine).into_iter().find(|library|match library_id {
        Some(id)=>library.custom_index.is_some()&&library.id==id,
        None=>library.custom_index.is_none(),
    }).ok_or_else(||ShimError::missing("the requested online asset library is unavailable"))?;
    let transfer = Transfer::new(&library, run.max_heap_bytes);
    let online = internet(run.engine);
    let entries = match transfer.cached_listing()? {
        Some(entries) => entries,
        None if online => listing(&transfer, &library, None, false)?.0,
        None => return Err(ShimError::missing("the online asset listing is not cached")),
    };
    let identifier = identifier.replace('\\', "/");
    let asset = entries.assets.iter().find(|asset| asset.files.first().is_some_and(|file| matches_asset(asset, file, &identifier)))
        .ok_or_else(|| ShimError::missing("asset not found in the online library listing"))?;
    let primary = &asset.files[0];
    let file = |path: &str| entries.files.get(path).filter(|file| file.path == path)
        .ok_or_else(|| ShimError::value("invalid remote asset file record"));
    if file(primary)?.size_in_bytes > run.max_heap_bytes {
        return Err(ShimError::range("asset exceeds the script memory limit"));
    }
    for path in &asset.files {
        if run.cancelled() { return Err(ShimError::value("asset import cancelled")); }
        safe_path(path, false)?;
        download_file(&transfer, &library, file(path)?, online, None)?;
    }
    let path = transfer.resolve(primary, false)?;
    let bytes = std::fs::read(&path).map_err(ShimError::value)?;
    Ok((path, bytes))
}

pub(in crate::native_script_ops) fn browser_listing(run: &Run<'_>) -> Rna<Value> {
    if run.policy.confined() { return Err(ShimError::value("remote library listings are editor-only")); }
    let mut rows = Vec::new();
    for library in libraries(run.engine) {
        let transfer = Transfer::new(&library, run.max_heap_bytes);
        let Some(listing) = transfer.cached_listing()? else { continue; };
        let mut files = std::collections::HashMap::new();
        for asset in &listing.assets {
            let Some(primary) = asset.files.first() else { continue; };
            for path in &asset.files {
                if files.contains_key(path.as_str()) { continue; }
                let resolved = transfer.resolve(path, false)?;
                let exists = listing.files.get(path).is_some_and(|file| std::fs::metadata(&resolved)
                    .is_ok_and(|info| info.is_file() && info.len() == file.size_in_bytes));
                files.insert(path.as_str(), (resolved, exists));
            }
            let needs_download = asset.files.iter().any(|path| !files[path.as_str()].1);
            let full_path = &files[primary.as_str()].0;
            let catalog_path = asset.metadata.get("meta").and_then(|meta| meta.get("catalog_id"))
                .and_then(Value::as_str).and_then(|uuid| listing.catalog_paths.get(uuid));
            let group = id_group(&asset.id_type);
            rows.push(serde_json::json!({
                "asset_library_type": if library.custom_index.is_none() { "ONLINE_ESSENTIALS" } else { "CUSTOM" },
                "asset_library_identifier": library.id, "relative_asset_identifier": format!("{primary}/{group}/{}", asset.name),
                "name": asset.name, "id_type": asset.id_type, "full_library_path": full_path,
                "needs_download": needs_download, "is_online": true, "metadata": asset.metadata, "catalog_path": catalog_path,
            }));
        }
    }
    Ok(Value::Array(rows))
}

fn id_group(kind: &str) -> String {
    let mut kind = kind.to_ascii_lowercase();
    let group = match kind.as_str() {
        "nodetree" => "NodeTree", "movieclip" => "MovieClip", "paintcurve" => "PaintCurve",
        "pointcloud" => "PointCloud", "greasepencil" => "GreasePencil", "lightprobe" => "LightProbe",
        "particlesettings" => "ParticleSettings", "cachefile" => "CacheFile", "linestyle" => "FreestyleLineStyle",
        "metaball" => "Metaball", "vectorfont" => "VectorFont",
        _ => {
            if let Some(first) = kind.get_mut(..1) { first.make_ascii_uppercase(); }
            return kind;
        }
    };
    group.to_owned()
}
