use super::*;
use serde::Deserialize;
use sha2::{Digest, Sha256};
use std::{collections::BTreeMap, fs, io::{self, Read, Write}, path::{Component, Path, PathBuf}};

pub(super) const MANIFEST: &str = "blender_manifest.toml";
const INDEX: &str = "index.json";
const PRIVATE: &str = ".blender_ext";
const LOCK: &str = "index.lock";

#[derive(Clone)]
pub(super) struct Repo {
    pub index: usize,
    pub name: String,
    pub module: String,
    pub dir: PathBuf,
    pub remote: String,
    pub system: bool,
    pub(super) access_token: Option<String>,
    pub active: bool,
}

pub(super) fn repositories(engine: &NativeEngine) -> Rna<Vec<Repo>> {
    engine.with_user_preferences(|user| {
        let root = user.root();
        let active = user.int(root, "active_extension_repo").unwrap_or(0);
        let home = ba_protocol::platform::config_dir().join("extensions");
        Ok(user.list(root, "extension_repos").enumerate().filter_map(|(raw, row)| {
            let flags = user.int(row, "flag").unwrap_or(0);
            let module = user.text(row, "module").filter(|name| identifier(name))?;
            if flags & 2 != 0 { return None; }
            let dir = if flags & 4 != 0 { PathBuf::from(user.text(row,"custom_dirpath")?) } else { home.join(module) };
            if !dir.is_absolute() || dir.parent().is_none() { return None; }
            let remote = if flags & 8 != 0 {
                user.text(row,"remote_url").filter(|s| !s.is_empty())?.to_owned()
            } else { String::new() };
            Some(Repo { index: 0, name: user.text(row,"name").unwrap_or(module).into(), module: module.into(), dir, remote,
                system: user.int(row,"source").unwrap_or(0) != 0 && flags & 8 == 0,
                access_token: (flags & 32 != 0).then(||user.text_pointer(row,"access_token"))
                    .flatten().filter(|token|!token.is_empty()).map(str::to_owned),
                active: raw as i64 == active })
        }).enumerate().map(|(index, mut repo)| { repo.index=index; repo }).collect())
    })
}

pub(super) fn identifier(name: &str) -> bool {
    name.as_bytes().first().is_some_and(|b| b.is_ascii_alphabetic() || *b == b'_')
        && name.bytes().all(|b| b.is_ascii_alphanumeric() || b == b'_')
}

#[derive(Clone, Deserialize)]
pub(super) struct Manifest {
    pub id: String,
    pub name: String,
    pub version: String,
    #[serde(rename = "type")]
    pub kind: String,
    #[serde(default)]
    pub tags: Vec<String>,
    #[serde(default)]
    asset_library: Option<AssetLibrary>,
    #[serde(default)]
    schema_version: String,
    #[serde(default)]
    blender_version_min: String,
    #[serde(default)]
    blender_version_max: String,
    #[serde(default)]
    platforms: Vec<String>,
    #[serde(default)]
    archive_url: String,
    #[serde(default)]
    archive_size: u64,
    #[serde(default)]
    archive_hash: String,
}

#[derive(Clone, Deserialize)]
struct AssetLibrary { remote_url: String }

fn release(version: &str) -> Option<[u64; 3]> {
    let mut parts = version.split(['-', '+']).next()?.split('.');
    Some([parts.next()?.parse().ok()?, parts.next()?.parse().ok()?, parts.next().unwrap_or("0").parse().ok()?])
        .filter(|_| parts.next().is_none())
}

impl Manifest {
    pub(super) fn asset_url(&self) -> Option<&str> {
        self.asset_library.as_ref().map(|asset|asset.remote_url.trim_end_matches('/')).filter(|url|!url.is_empty())
    }
    fn check(&self) -> Rna<()> {
        if !identifier(&self.id) || self.name.trim().is_empty() || release(&self.version).is_none()
            || !matches!(self.kind.as_str(), "add-on" | "theme" | "asset-library")
            || release(&self.schema_version).is_none_or(|v| v[0] != 1)
            || release(&self.blender_version_min).is_none()
            || (!self.blender_version_max.is_empty() && release(&self.blender_version_max).is_none())
        { return Err(ShimError::value(format!("invalid extension manifest for {:?}",self.id))); }
        Ok(())
    }
    fn compatible(&self) -> bool {
        let blender = [5, 3, 1];
        let platform = if cfg!(target_os="macos") {"macos"} else { std::env::consts::OS };
        let arch = if cfg!(target_arch="aarch64") {"arm64"} else {std::env::consts::ARCH};
        release(&self.blender_version_min).is_some_and(|v| v <= blender)
            && release(&self.blender_version_max).is_none_or(|v| blender < v)
            && (self.platforms.is_empty() || self.platforms.iter().any(|p| p.split_once('-') == Some((platform,arch))))
    }
}

fn parse(source: &str) -> Rna<Manifest> {
    let pkg: Manifest = toml::from_str(source).map_err(|e|ShimError::value(e.to_string()))?;
    pkg.check()?;
    Ok(pkg)
}

fn checked_dir(path: &Path, create: bool) -> Rna<bool> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_dir() => Ok(true),
        Ok(_) => Err(ShimError::value(format!("not a regular directory: {}",path.display()))),
        Err(e) if e.kind() == io::ErrorKind::NotFound => {
            if create { fs::create_dir_all(path)?; }
            Ok(create)
        }
        Err(e) => Err(e.into()),
    }
}

pub(super) fn read_regular(path: &Path) -> Rna<fs::File> {
    if !fs::symlink_metadata(path)?.is_file() { return Err(ShimError::value(format!("not a regular file: {}",path.display()))); }
    Ok(fs::File::open(path)?)
}

pub(super) fn local(repo: &Repo) -> Rna<BTreeMap<String, Manifest>> {
    if !checked_dir(&repo.dir,false)? { return Ok(BTreeMap::new()); }
    let mut packages = BTreeMap::new();
    for entry in fs::read_dir(&repo.dir)? {
        let entry = entry?;
        let name = entry.file_name();
        let Some(id) = name.to_str().filter(|name| identifier(name)) else { continue; };
        if !entry.file_type()?.is_dir() { continue; }
        let file = entry.path().join(MANIFEST);
        let Ok(mut file) = read_regular(&file) else { continue; };
        let mut source=String::new();
        file.read_to_string(&mut source)?;
        let Ok(pkg) = parse(&source) else { continue; };
        if pkg.id == id { packages.insert(pkg.id.clone(),pkg); }
    }
    Ok(packages)
}

#[derive(Deserialize)]
struct Index {
    version: String,
    data: Vec<Manifest>,
    #[serde(default)]
    blocklist: Vec<Blocked>,
}

#[derive(Deserialize)]
struct Blocked { id: String }

fn read_index(reader: impl Read) -> Rna<BTreeMap<String, Manifest>> {
    let index: Index = serde_json::from_reader(io::BufReader::new(reader)).map_err(|e|ShimError::value(e.to_string()))?;
    if index.version != "v1" { return Err(ShimError::value("unsupported repository index version")); }
    let mut packages = BTreeMap::<String,Manifest>::new();
    for pkg in index.data {
        pkg.check()?;
        if !pkg.compatible() || index.blocklist.iter().any(|b| b.id==pkg.id) { continue; }
        if packages.get(&pkg.id).is_none_or(|old| release(&old.version) < release(&pkg.version)) {
            packages.insert(pkg.id.clone(),pkg);
        }
    }
    Ok(packages)
}

pub(super) fn remote(repo: &Repo) -> Rna<BTreeMap<String, Manifest>> {
    if repo.remote.is_empty() { return local(repo); }
    let metadata = repo.dir.join(PRIVATE);
    if !checked_dir(&repo.dir,false)? || !checked_dir(&metadata,false)? { return Ok(BTreeMap::new()); }
    let path = metadata.join(INDEX);
    if !path.exists() { return Ok(BTreeMap::new()); }
    read_index(read_regular(&path)?)
}

fn index_url(repo: &Repo) -> Rna<url::Url> {
    let mut url = url::Url::parse(&repo.remote).map_err(|e|ShimError::value(e.to_string()))?;
    if !url.path().ends_with("/index.json") {
        url.path_segments_mut().map_err(|_|ShimError::value("invalid repository URL"))?.pop_if_empty().push(INDEX);
    }
    Ok(url)
}

fn source(repo: &Repo, url: &url::Url, online: bool) -> Rna<Box<dyn Read>> {
    if url.scheme() == "file" {
        let base = index_url(repo)?.to_file_path().map_err(|_|ShimError::value("expected a local repository URL"))?;
        let base = base.parent().ok_or_else(||ShimError::value("invalid local repository URL"))?.canonicalize()?;
        let input = url.to_file_path().map_err(|_| ShimError::value("invalid package file URL"))?;
        if !input.canonicalize()?.starts_with(&base) { return Err(ShimError::value("package file is outside the local repository")); }
        return Ok(Box::new(read_regular(&input)?));
    }
    if !online { return Err(ShimError::unsupported("allow online access before syncing remote extensions")); }
    if let Some(token)=repo.access_token.as_deref() {
        return ba_ext::download_asset_https(url.as_str(),&repo.remote,token)
            .map_err(|_|ShimError::value("authenticated extension download failed"));
    }
    ba_ext::download_public_https(url.as_str()).map_err(|e|ShimError::value(e.to_string()))
}

fn write_atomic(path: &Path, copy: impl FnOnce(&mut fs::File) -> Rna<()>) -> Rna<()> {
    let parent = path.parent().ok_or_else(||ShimError::value("output needs a parent directory"))?;
    let mut stage = tempfile::NamedTempFile::new_in(parent)?;
    copy(stage.as_file_mut())?;
    stage.as_file().sync_all()?;
    stage.persist(path).map_err(|e|e.error)?;
    Ok(())
}

pub(super) fn sync(repo: &Repo, online: bool) -> Rna<()> {
    if repo.system { return Ok(()); }
    let metadata = repo.dir.join(PRIVATE);
    checked_dir(&repo.dir,true)?;
    checked_dir(&metadata,true)?;
    write_atomic(&metadata.join(INDEX), |out| {
        if repo.remote.is_empty() {
            let mut rows = Vec::new();
            for (id, _) in local(repo)? {
                let mut input = String::new();
                read_regular(&repo.dir.join(id).join(MANIFEST))?.read_to_string(&mut input)?;
                let row: toml::Value = toml::from_str(&input).map_err(|e|ShimError::value(e.to_string()))?;
                rows.push(row);
            }
            serde_json::to_writer(&mut *out,&serde_json::json!({"version":"v1", "blocklist":[], "data":rows}))
                .map_err(|e|ShimError::value(e.to_string()))?;
        } else {
            let url = index_url(repo)?;
            io::copy(&mut source(repo,&url,online)?,out)?;
            io::Seek::rewind(out)?;
            read_index(out)?;
        }
        Ok(())
    })
}

pub(super) fn acquire(repo: &Repo, cookie: &Path) -> Rna<PathBuf> {
    checked_dir(&repo.dir,true)?;
    let metadata=repo.dir.join(PRIVATE);
    checked_dir(&metadata,true)?;
    let lock=metadata.join(LOCK);
    if let Some(owner)=lock_owner(&lock)? {
        if owner.exists() { return Err(ShimError::invalid(format!("repository {} is locked",repo.name))); }
        fs::remove_file(&lock)?;
    }
    let mut file=fs::OpenOptions::new().write(true).create_new(true).open(&lock)?;
    if let Err(error)=file.write_all(cookie.as_os_str().as_encoded_bytes()) {
        drop(file);
        let _=fs::remove_file(&lock);
        return Err(error.into());
    }
    Ok(lock)
}

fn lock_owner(path: &Path) -> Rna<Option<PathBuf>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => {
            let mut owner=String::new();
            read_regular(path)?.take(16384).read_to_string(&mut owner)?;
            Ok(Some(PathBuf::from(owner)))
        }
        Ok(_) => Err(ShimError::value("invalid extension repository lock")),
        Err(e) if e.kind()==io::ErrorKind::NotFound => Ok(None),
        Err(e) => Err(e.into()),
    }
}

pub(super) fn lock_file(repo: &Repo) -> PathBuf { repo.dir.join(PRIVATE).join(LOCK) }
pub(super) fn foreign_lock(repo: &Repo, cookie: Option<&Path>) -> Rna<bool> {
    if !checked_dir(&repo.dir,false)? || !checked_dir(&repo.dir.join(PRIVATE),false)? { return Ok(false); }
    Ok(lock_owner(&lock_file(repo))?.is_some_and(|p|Some(p.as_path())!=cookie))
}

pub(super) fn release_lock(path: &Path, cookie: &Path) -> Rna<()> {
    if lock_owner(path)?.as_deref()==Some(cookie) { fs::remove_file(path)?; }
    Ok(())
}

pub(super) struct Lock<'a> { path: PathBuf, cookie: &'a Path }
impl<'a> Lock<'a> {
    pub(super) fn new(repo: &Repo, cookie: &'a Path) -> Rna<Self> { Ok(Self {path:acquire(repo,cookie)?,cookie}) }
}
impl Drop for Lock<'_> { fn drop(&mut self) { let _=release_lock(&self.path,self.cookie); } }

fn archive_path(name: &str) -> Rna<&Path> {
    let path=Path::new(name);
    if name.contains(['\\',':','\0']) || path.components().any(|p|!matches!(p,Component::Normal(_))) {
        return Err(ShimError::value(format!("invalid extension archive path {name:?}")));
    }
    Ok(path)
}

pub(super) fn unpack(reader: fs::File, stage: &Path) -> Rna<Option<Manifest>> {
    let mut archive=zip::ZipArchive::new(io::BufReader::new(reader)).map_err(|e|ShimError::value(e.to_string()))?;
    let mut candidates=Vec::new();
    for index in 0..archive.len() {
        let entry=archive.by_index(index).map_err(|e|ShimError::value(e.to_string()))?;
        let name=entry.name().map_err(|e|ShimError::value(e.to_string()))?;
        let name=archive_path(&name)?;
        if name.file_name().is_some_and(|f|f==MANIFEST) && !entry.is_dir() {
            candidates.push((name.components().count(),index,name.parent().unwrap().to_owned()));
        }
    }
    candidates.sort_by_key(|&(depth,_,_)|depth);
    let manifest=if let Some((depth,index,_))=candidates.first() {
        if *depth>1 && candidates.get(1).is_some_and(|other|other.0==*depth) { return Err(ShimError::value("archive has multiple extension manifests")); }
        let mut text=String::new();
        archive.by_index(*index).map_err(|e|ShimError::value(e.to_string()))?.read_to_string(&mut text)?;
        let manifest=parse(&text)?;
        if !manifest.compatible() { return Err(ShimError::value("extension is incompatible with this Blender version or platform")); }
        Some(manifest)
    } else { None };
    let prefix=candidates.first().map_or(Path::new(""),|(_,_,prefix)|prefix.as_path());
    for index in 0..archive.len() {
        let mut entry=archive.by_index(index).map_err(|e|ShimError::value(e.to_string()))?;
        let name=entry.name().map_err(|e|ShimError::value(e.to_string()))?;
        let Ok(rel)=archive_path(&name)?.strip_prefix(prefix) else { continue; };
        if rel.as_os_str().is_empty() { continue; }
        let path=stage.join(rel);
        if entry.unix_mode().is_some_and(|mode|!matches!(mode&0o170000,0|0o100000|0o040000)) {
            return Err(ShimError::value("extension archives cannot contain links or special files"));
        }
        if entry.is_dir() { fs::create_dir_all(path)?; }
        else {
            fs::create_dir_all(path.parent().unwrap())?;
            let mut file=fs::OpenOptions::new().write(true).create_new(true).open(path)?;
            io::copy(&mut entry,&mut file)?;
        }
    }
    Ok(manifest)
}

pub(super) fn publish_package(repo: &Repo, stage: &Path, manifest: &Manifest) -> Rna<()> {
    let target=repo.dir.join(&manifest.id);
    if checked_dir(&target,false)? {
        if !local(repo)?.contains_key(&manifest.id) { return Err(ShimError::value("existing directory is not this extension")); }
        let backup=tempfile::tempdir_in(&repo.dir)?;
        let previous=backup.path().join(&manifest.id);
        fs::rename(&target,&previous)?;
        if let Err(error)=fs::rename(stage,&target) {
            fs::rename(previous,target)?;
            return Err(error.into());
        }
    } else { fs::rename(stage,&target)?; }
    Ok(())
}

pub(super) fn archive_url(repo:&Repo, manifest:&Manifest) -> Rna<url::Url> {
    index_url(repo)?.join(&manifest.archive_url).map_err(|e|ShimError::value(e.to_string()))
}

pub(super) fn install_remote(repo: &Repo, planned: &Manifest, online: bool) -> Rna<Manifest> {
    let url=archive_url(repo,planned)?;
    let mut input=source(repo,&url,online)?;
    let mut spool=tempfile::tempfile_in(&repo.dir)?;
    let mut hash=Sha256::new();
    let mut total=0u64;
    let mut buffer=[0;32768];
    loop {
        let n=input.read(&mut buffer)?;
        if n==0 {break;}
        total+=n as u64;
        if total>planned.archive_size { return Err(ShimError::value("archive exceeds its indexed size")); }
        hash.update(&buffer[..n]);
        spool.write_all(&buffer[..n])?;
    }
    if total!=planned.archive_size || format!("sha256:{:x}",hash.finalize())!=planned.archive_hash {
        return Err(ShimError::value("archive does not match its indexed size and hash"));
    }
    io::Seek::rewind(&mut spool)?;
    let temp=tempfile::tempdir_in(&repo.dir)?;
    let dir=temp.path().join("package");
    fs::create_dir(&dir)?;
    let unpacked=unpack(spool,&dir)?.ok_or_else(||ShimError::value("archive has no extension manifest"))?;
    if unpacked.id!=planned.id || unpacked.version!=planned.version || unpacked.kind!=planned.kind {
        return Err(ShimError::value("archive manifest disagrees with repository index"));
    }
    publish_package(repo,&dir,&unpacked)?;
    Ok(unpacked)
}

pub(super) fn remove_files(repo:&Repo,cookie:&Path,custom:bool,reports:&mut Vec<String>) -> Rna<()> {
    if !checked_dir(&repo.dir,false)? {return Ok(());}
    if custom {
        {
            let _lock=Lock::new(repo,cookie)?;
            for id in local(repo)?.into_keys() { fs::remove_dir_all(repo.dir.join(id))?; }
            let metadata=repo.dir.join(PRIVATE);
            for filename in [INDEX,"index.json.etag"] {
                let path=metadata.join(filename);
                if fs::symlink_metadata(&path).is_ok_and(|m|m.is_file()) {fs::remove_file(path)?;}
            }
            let cache=metadata.join("cache");
            if fs::symlink_metadata(&cache).is_ok_and(|m|m.is_dir()) {fs::remove_dir_all(cache)?;}
        }
        for path in [repo.dir.join(PRIVATE),repo.dir.clone()] {
            if let Err(error)=fs::remove_dir(&path) {
                reports.push(format!("Kept {}: {error}",path.display()));
            }
        }
    } else {
        let _lock=Lock::new(repo,cookie)?;
        fs::remove_dir_all(&repo.dir)?;
    }
    let user_dir=ba_protocol::platform::config_dir().join("extensions/user").join(&repo.module);
    if checked_dir(&user_dir,false)? {fs::remove_dir_all(user_dir)?;}
    Ok(())
}

pub(super) fn obsolete(repo: &Repo, id: &str) -> Rna<()> {
    let path=repo.dir.join(id).join(MANIFEST);
    let mut input=String::new();
    read_regular(&path)?.read_to_string(&mut input)?;
    let mut manifest: toml::Value=toml::from_str(&input).map_err(|e|ShimError::value(e.to_string()))?;
    manifest["version"]=toml::Value::String("0.0.0".into());
    let updated=toml::to_string(&manifest).map_err(|e|ShimError::value(e.to_string()))?;
    write_atomic(&path,|out|{out.write_all(updated.as_bytes())?; Ok(())})
}
