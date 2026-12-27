//! Blender asset metadata is owned DATA, not a scene-side annotation.
use super::{Handle, Key, NativeEngine, Result, ShimError, session_jobs::{JobControl, JobPoll, SessionJob}};
use ba_blend::Value as Record;
use serde_json::{Value, json};
use std::{collections::{BTreeMap, VecDeque}, fmt::Write, sync::{Arc, Mutex, atomic::{AtomicU64, Ordering}}};

pub(super) fn is_editable_brush(id: Record<'_>) -> bool {
    id.ty() == "Brush" && id.ptr("id.asset_data") != 0
        && id.follow("id.library_weak_reference").is_some_and(|weak| {
            weak.string("library_id_name").starts_with("BR")
                && id.follow("id.lib").is_some_and(|library| {
                    library.string("filepath") == weak.string("library_filepath")
                })
        })
}

impl NativeEngine {
    /// Append an original Blender Essentials node group and its owned dependencies.
    pub fn object_essentials_node_group(&mut self, name: &str) -> Result<Handle> {
        // Blender 5.3.1 Essentials: Smooth by Angle, Capture Rest Geometry and Hair Dynamics.
        static FILE: std::sync::LazyLock<Option<ba_blend::Blend<'static>>> =
            std::sync::LazyLock::new(|| ba_blend::Blend::parse(include_bytes!("blender_object_essentials.blend")).ok());
        let file = FILE.as_ref().ok_or_else(|| ShimError::invalid("cannot read bundled Essentials node groups"))?;
        let root = file.ids("NT").find(|v| v.id_name() == name && v.ptr("id.asset_data") != 0)
            .ok_or_else(|| ShimError::missing(format!("missing Essentials node group {name:?}")))?;
        use ba_blend::linker::{Mode, merge_document};
        let path = if name == "Hair Dynamics" { "nodes/geometry_nodes_dynamics_assets.blend" }
            else { "nodes/geometry_nodes_essentials.blend" };
        let document = self.file_path();
        let (blend, roots) = merge_document(self.document(), file, path, path, &[root.old()],
            Mode::AppendWith { recursive: true, set_fake: false, clear_asset_data: false, reuse_local: true },
            Some(document.as_str()), |path| {
                Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("bundled node dependency {path:?}")).into())
            })?;
        if !blend.same_bytes(self.document()) { self.replace_blend(blend, None)?; }
        self.handle(Key::id(roots[0]))
    }

    pub fn append_builtin_brush(&mut self, source: &ba_blend::Blend<'_>, path: &str, root: u64) -> Result<Handle> {
        use ba_blend::linker::{Mode, merge_document};
        let document = self.file_path();
        let (blend, roots) = merge_document(self.document(), source, path, path, &[root],
            Mode::Append, Some(document.as_str()), |path| {
                Err(std::io::Error::new(std::io::ErrorKind::NotFound, format!("bundled brush dependency {path:?}")).into())
            })?;
        if !blend.same_bytes(self.document()) {
            self.replace_blend(blend, None)?;
        }
        self.handle(Key::id(roots[0]))
    }

    pub fn link_editable_brush(&mut self, source: &ba_blend::Blend<'_>, path: &str, root: u64,
        mut read: impl FnMut(&str) -> Result<Vec<u8>>,
    ) -> Result<Handle> {
        let document = self.file_path();
        let (blend, roots) = ba_blend::linker::merge_document(self.document(),source,path,path,&[root],
            ba_blend::linker::Mode::Link,Some(document.as_str()),
            |path|read(path).map_err(|error|std::io::Error::other(error.message).into()))?;
        self.transaction(|engine| {
            if !blend.same_bytes(engine.document()) {engine.replace_blend(blend,None)?;}
            let brush=engine.handle(Key::id(roots[0]))?;
            let raw=engine.value(brush)?;
            let library=raw.follow("id.lib").ok_or_else(||ShimError::invalid("linked brush library missing"))?;
            let path=library.string("filepath").to_owned();
            let name=format!("BR{}",source.get(root).ok_or_else(||ShimError::missing("asset brush"))?.id_name());
            let old=raw.ptr("id.library_weak_reference");
            engine.edit(|edit|{
                let key=if old==0 {edit.add(brush.old(),"LibraryWeakReference",1)?}else{Key::data(brush.old(),old)};
                edit.string(key,"library_filepath",&path)?;
                edit.string(key,"library_id_name",&name)?;
                edit.ptr(brush.key,"id.library_weak_reference",key.old)
            })?;
            Ok(brush)
        })
    }

    pub fn remove_paint_brush(&mut self, brush: Handle) -> Result<()> {
        if self.value(brush)?.ty() != "Brush" {return Err(ShimError::value("expected a brush"));}
        self.remove_id_impl(brush,true,false).map(|_|())
    }

    pub fn asset_rename_weak_references(&mut self, library: &str, old: &str, new: &str) -> Result<()> {
        if old == new { return Ok(()); }
        let mut refs = std::collections::HashSet::new();
        let mut visit = |owner, weak: Record<'_>| {
            if weak.int("asset_library_type") == 100
                && weak.string("asset_library_identifier") == library
                && weak.string("relative_asset_identifier").replace('\\', "/") == old
            {
                refs.insert(Key::data(owner, weak.old()));
            }
        };
        for scene in self.document().ids("SC").filter(|v| v.ptr("id.lib") == 0) {
            let Some(settings) = scene.follow("toolsettings") else { continue; };
            for mode in ["vpaint", "wpaint", "sculpt", "gp_paint", "gp_vertexpaint",
                "gp_sculptpaint", "gp_weightpaint", "curves_sculpt", "imapaint"] {
                let Some(storage) = (if mode == "imapaint" { settings.field(mode) } else { settings.follow(mode) }) else { continue; };
                let paint = storage.field("paint").unwrap_or(storage);
                for field in ["brush_asset_reference", "tool_brush_bindings.main_brush_asset_reference"] {
                    if let Some(value) = paint.follow(field) { visit(scene.old(), value); }
                }
                for binding in paint.list("tool_brush_bindings.active_brush_per_brush_type") {
                    if let Some(value) = binding.follow("brush_asset_reference") { visit(scene.old(), value); }
                }
            }
        }
        if refs.is_empty() { return Ok(()); }
        let mut bytes = new.as_bytes().to_vec();
        bytes.push(0);
        self.edit(|e| {
            for key in refs {
                let value = e.raw(key.owner, &bytes)?;
                e.ptr(key, "relative_asset_identifier", value.old())?;
            }
            Ok(())
        })
    }
}

pub(super) type AssetJobHistory = VecDeque<(u64, Arc<AssetJob>)>;

/// Asset Browser metadata and exact transfer units; scheduling, progress
/// display and cancellation use the common session job queue.
pub struct AssetJob {
    key: String,
    label: String,
    kind: &'static str,
    control: Arc<JobControl>,
    total: AtomicU64,
    progress: AtomicU64,
    status: Mutex<(&'static str, Option<String>)>,
}

impl AssetJob {
    pub fn set_total(&self, total: u64) {
        self.total.store(total, Ordering::Relaxed);
    }

    pub fn advance(&self, amount: u64) {
        let completed = self.progress.fetch_add(amount, Ordering::Relaxed) + amount;
        let total = self.total.load(Ordering::Relaxed);
        if total != 0 { self.control.set_progress((completed as f64 / total as f64).min(1.0) as f32); }
    }

    pub fn check_cancelled(&self) -> Result<()> {
        if self.control.cancelled() { Err(ShimError::value("asset job cancelled")) } else { Ok(()) }
    }
}

type CatalogUpdate = (String, String);

struct AssetWorker {
    state: Arc<AssetJob>,
    result: std::sync::mpsc::Receiver<Result<Option<CatalogUpdate>>>,
}

impl SessionJob for AssetWorker {
    fn poll(&mut self, engine: &mut NativeEngine) -> Result<JobPoll> {
        let status = if self.state.control.cancelled() {
            ("CANCELLED", None)
        } else {
            let result = match self.result.try_recv() {
                Ok(result) => result,
                Err(std::sync::mpsc::TryRecvError::Empty) => return Ok(JobPoll::Running),
                Err(std::sync::mpsc::TryRecvError::Disconnected) => Err(ShimError::value("asset worker exited without a result")),
            };
            match result.and_then(|catalog| catalog.map_or(Ok(()), |(root, text)| engine.asset_catalog_load(&root, &text))) {
                Ok(()) => ("FINISHED", None),
                Err(error) => ("FAILED", Some(error.message)),
            }
        };
        *self.state.status.lock().unwrap_or_else(|e| e.into_inner()) = status;
        Ok(JobPoll::Finished)
    }
}

impl NativeEngine {
    pub fn asset_job_submit(
        &mut self, key: String, label: String, kind: &'static str, operator: &'static str,
        work: impl FnOnce(&AssetJob) -> Result<Option<(String, String)>> + Send + 'static,
    ) -> Result<()> {
        if self.asset_job_history.iter().any(|(_, job)| job.key == key
            && job.status.lock().unwrap_or_else(|e| e.into_inner()).0 == "RUNNING")
        { return Ok(()); }
        let control = Arc::new(JobControl::default());
        let job = Arc::new(AssetJob { key, label, kind, control: control.clone(), total: AtomicU64::new(0),
            progress: AtomicU64::new(0), status: Mutex::new(("RUNNING", None)) });
        let (sender, result) = std::sync::mpsc::sync_channel(1);
        let state = job.clone();
        std::thread::Builder::new().name("baku-asset".into()).spawn(move || {
            let result = state.check_cancelled().and_then(|()| work(&state));
            let _ = sender.send(result);
        }).map_err(ShimError::value)?;
        self.asset_job_history.retain(|(_, previous)| previous.key != job.key);
        if self.asset_job_history.len() >= 32
            && let Some(i) = self.asset_job_history.iter().position(|(_, job)| job.status.lock().unwrap_or_else(|e| e.into_inner()).0 != "RUNNING")
        { self.asset_job_history.remove(i); }
        let id = self.session_job_start(operator, control, Box::new(AssetWorker { state: job.clone(), result }));
        self.asset_job_history.push_back((id, job));
        Ok(())
    }

    pub fn asset_jobs_json(&self) -> Value {
        Value::Array(self.asset_job_history.iter().map(|(id, job)| {
            let status = job.status.lock().unwrap_or_else(|e| e.into_inner());
            json!({
                "id": id.to_string(), "label": job.label, "kind": job.kind, "status": status.0,
                "completed": job.progress.load(Ordering::Relaxed), "total": job.total.load(Ordering::Relaxed), "error": status.1,
            })
        }).collect())
    }
}

const FAKE_USER: i64 = 1 << 9;
const TEXT_FIELDS: &[&str] = &["author", "description", "copyright", "license"];
const CATALOG_PARTS: &[(&str, usize, usize)] = &[
    ("catalog_id.time_low", 0, 8),
    ("catalog_id.time_mid", 8, 12),
    ("catalog_id.time_hi_and_version", 12, 16),
    ("catalog_id.clock_seq_hi_and_reserved", 16, 18),
    ("catalog_id.clock_seq_low", 18, 20),
];

pub(super) fn catalog_id(v: Record<'_>) -> String {
    let [low, mid, hi, seq_hi, seq_lo] =
        std::array::from_fn::<_, 5, _>(|i| v.int(CATALOG_PARTS[i].0));
    let node = v
        .field("catalog_id.node")
        .and_then(|f| f.bytes().first_chunk::<6>())
        .copied()
        .unwrap_or_default();
    use std::fmt::Write;
    let mut id = format!(
        "{:08x}-{:04x}-{:04x}-{:02x}{:02x}-",
        low as u32, mid as u16, hi as u16, seq_hi as u8, seq_lo as u8
    );
    for byte in node {
        let _ = write!(id, "{byte:02x}");
    }
    id
}

const CATALOG_HEADER: &str = "\
# This is an Asset Catalog Definition file for Blender.\n\
#\n\
# Empty lines and lines starting with `#` will be ignored.\n\
# The first non-ignored line should be the version indicator.\n\
# Other lines are of the format \"UUID:catalog/path/for/assets:simple catalog name\"\n\
\nVERSION 1\n\n";

#[derive(Clone, Eq, PartialEq)]
struct Catalog {
    path: String,
    name: String,
}

type Catalogs = BTreeMap<String, Catalog>;
type CatalogDelta = Vec<(String, Option<Catalog>)>;

#[derive(Clone, Default)]
struct CatalogLibrary {
    initialized: bool,
    entries: Catalogs,
    saved: Catalogs,
    undo: Vec<Arc<CatalogDelta>>,
    redo: Vec<Arc<CatalogDelta>>,
}

#[derive(Clone, Default)]
pub(super) struct CatalogSession {
    libraries: BTreeMap<String, Arc<CatalogLibrary>>,
}

fn valid_uuid(text: &str) -> bool {
    text.len() == 36 && text.bytes().enumerate().all(|(i, b)| {
        if matches!(i, 8 | 13 | 18 | 23) { b == b'-' } else { b.is_ascii_hexdigit() }
    })
}

fn uuid() -> Result<String> {
    let mut bytes = [0; 16];
    getrandom::fill(&mut bytes).map_err(|err| ShimError::value(err.to_string()))?;
    bytes[6] = (bytes[6] & 15) | 64;
    bytes[8] = (bytes[8] & 63) | 128;
    let mut id = String::with_capacity(36);
    for (i, byte) in bytes.into_iter().enumerate() {
        if matches!(i, 4 | 6 | 8 | 10) { id.push('-'); }
        let _ = write!(id, "{byte:02x}");
    }
    Ok(id)
}

fn clean_catalog_path(path: &str) -> String {
    path.split(['/', '\\']).map(str::trim).filter(|s| !s.is_empty())
        .collect::<Vec<_>>().join("/").replace(':', "-")
}

fn parse_catalogs(text: &str) -> Result<Catalogs> {
    let mut lines = text.lines().map(str::trim).filter(|line| !line.is_empty() && !line.starts_with('#'));
    if let Some(version) = lines.next() && version != "VERSION 1" {
        return Err(ShimError::value("unsupported Asset Catalog Definition version"));
    }
    let mut rows = Catalogs::new();
    for line in lines {
        let mut parts = line.splitn(3, ':');
        let (Some(id), Some(path), Some(name)) = (parts.next(), parts.next(), parts.next()) else { continue; };
        let path = clean_catalog_path(path);
        if valid_uuid(id) && !path.is_empty() {
            rows.entry(id.to_ascii_lowercase()).or_insert_with(|| Catalog { path, name: name.to_owned() });
        }
    }
    Ok(rows)
}

fn catalog_changes(from: &Catalogs, to: &Catalogs) -> CatalogDelta {
    let mut changes = Vec::new();
    for (id, row) in from {
        if to.get(id) != Some(row) { changes.push((id.clone(), to.get(id).cloned())); }
    }
    for (id, row) in to {
        if !from.contains_key(id) { changes.push((id.clone(), Some(row.clone()))); }
    }
    changes
}

fn apply_catalog_changes(rows: &mut Catalogs, changes: &CatalogDelta) -> CatalogDelta {
    changes.iter().map(|(id, row)| {
        let previous = if let Some(row) = row { rows.insert(id.clone(), row.clone()) }
            else { rows.remove(id) };
        (id.clone(), previous)
    }).collect()
}

impl CatalogLibrary {
    fn change(&mut self, changes: CatalogDelta) {
        self.undo.push(Arc::new(apply_catalog_changes(&mut self.entries, &changes)));
        self.redo.clear();
    }

    fn merge_disk(&mut self, disk: Catalogs, save: bool) {
        let pending = catalog_changes(&self.saved, &self.entries);
        let mut merged = disk.clone();
        apply_catalog_changes(&mut merged, &pending);
        if save {
            let changes = catalog_changes(&self.entries, &merged);
            self.change(changes);
            self.saved = merged;
        } else {
            self.entries = merged;
            self.saved = disk;
        }
    }
}

impl NativeEngine {
    pub fn asset_bundle_has_external_files(&self) -> bool {
        let file = self.document();
        file.libraries().any(|library| library.packed.is_none() && !library.path.is_empty())
            || file.ids("IM").any(|v| matches!(v.int("source"), 1 | 2 | 3 | 6)
                && v.ptr("packedfiles.first") == 0 && !v.string("filepath").is_empty())
            || ["SO", "VF", "CF", "MC", "VO"].into_iter().any(|code| {
                file.ids(code).any(|v| v.ptr("packedfile") == 0 && !v.string("filepath").is_empty()
                    && v.string("filepath") != "<builtin>")
            })
    }

    fn catalog_library_mut(&mut self, key: &str) -> &mut CatalogLibrary {
        Arc::make_mut(Arc::make_mut(&mut self.doc.asset_catalog_session)
            .libraries.entry(key.to_owned()).or_default())
    }

    pub fn asset_browser_catalog(&self,params:Handle) -> Result<String> {
        Ok(catalog_id(self.value(params)?))
    }

    pub fn asset_browser_catalog_paths(&self,key:&str) -> Option<Vec<(String,String)>> {
        self.doc.asset_catalog_session.libraries.get(key).filter(|lib|lib.initialized)
            .map(|lib|lib.entries.iter().map(|(id,cat)|(id.clone(),cat.path.clone())).collect())
    }

    pub fn asset_catalog_initialized(&self, key: &str) -> bool {
        self.doc.asset_catalog_session.libraries.get(key).is_some_and(|library| library.initialized)
    }

    pub fn brush_catalog_from_metadata(&self, brush: Handle, text: Option<&str>) -> Result<Option<String>> {
        let Some(meta)=self.value(brush)?.follow("id.asset_data") else{return Ok(None);};
        let id=catalog_id(meta);
        let path=if let Some(text)=text {
            parse_catalogs(text)?.get(&id).map(|row|row.path.to_owned())
        }else{
            self.doc.asset_catalog_session.libraries.get("").and_then(|lib|lib.entries.get(&id)).map(|row|row.path.to_owned())
        };
        Ok(path)
    }

    pub fn asset_catalog_load(&mut self, key: &str, text: &str) -> Result<()> {
        let disk = parse_catalogs(text)?;
        let library = self.catalog_library_mut(key);
        library.merge_disk(disk, false);
        library.initialized = true;
        Ok(())
    }

    pub fn asset_catalog_rows(&self,key: &str,disk: &str) -> Result<Value> {
        let loaded;
        let entries=if let Some(library)=self.doc.asset_catalog_session.libraries.get(key).filter(|lib|lib.initialized){
            &library.entries
        }else{
            loaded=parse_catalogs(disk)?;
            &loaded
        };
        Ok(Value::Array(entries.iter().map(|(id,row)|json!({"id":id,"path":row.path,"simple_name":row.name})).collect()))
    }

    pub fn asset_catalog_rename(&mut self,key: &str,id: &str,leaf: &str) -> Result<()> {
        let library=self.catalog_library_mut(key);
        let old=&library.entries.get(id).ok_or_else(||ShimError::missing("asset catalog"))?.path;
        let (parent,_)=old.rsplit_once('/').unwrap_or(("",old));
        let candidate=clean_catalog_path(leaf);
        if candidate.is_empty(){return Err(ShimError::value("catalog name cannot be empty"));}
        let renamed=if parent.is_empty(){candidate}else{format!("{parent}/{candidate}")};
        if *old==renamed{return Ok(());}
        let edits=library.entries.iter().filter_map(|(id,entry)| {
            let suffix=entry.path.strip_prefix(old)?;
            if !suffix.is_empty()&&!suffix.starts_with('/'){return None;}
            let path=format!("{renamed}{suffix}");
            Some((id.clone(),Some(Catalog {name:path.replace('/',"-"),path})))
        }).collect();
        library.change(edits);
        Ok(())
    }

    pub fn asset_catalog_dirty(&self, key: &str) -> bool {
        self.doc.asset_catalog_session.libraries.get(key).is_some_and(|v| v.entries != v.saved)
    }

    pub fn asset_catalog_step_available(&self, key: &str, redo: bool) -> bool {
        self.doc.asset_catalog_session.libraries.get(key)
            .is_some_and(|v| if redo { !v.redo.is_empty() } else { !v.undo.is_empty() })
    }

    pub fn asset_catalog_undo_push(&mut self, key: &str) {
        self.catalog_library_mut(key).change(Vec::new());
    }

    pub fn asset_catalog_step(&mut self, key: &str, redo: bool) -> bool {
        let library = self.catalog_library_mut(key);
        let (from, to) = if redo { (&mut library.redo, &mut library.undo) }
            else { (&mut library.undo, &mut library.redo) };
        let Some(changes) = from.pop() else { return false; };
        to.push(Arc::new(apply_catalog_changes(&mut library.entries, &changes)));
        true
    }

    pub fn asset_catalog_new(&mut self, key: &str, parent: &str, browser: Handle) -> Result<()> {
        let id = uuid()?;
        let parent = clean_catalog_path(parent);
        let path = |leaf: &str| if parent.is_empty() { leaf.to_owned() } else { format!("{parent}/{leaf}") };
        let library = self.catalog_library_mut(key);
        let mut name = path("Catalog");
        let mut number = 1;
        while library.entries.values().any(|row| row.path == name) {
            name = path(&format!("Catalog.{number:03}"));
            number += 1;
        }
        library.change(vec![(id.clone(), Some(Catalog { name: name.replace('/', "-"), path: name }))]);
        self.asset_catalog_select(browser,1,Some(&id))
    }

    pub fn asset_catalog_select(&mut self,browser: Handle,visibility: i64,id: Option<&str>) -> Result<()> {
        if !(0..=2).contains(&visibility)||id.is_some_and(|id|!valid_uuid(id)){
            return Err(ShimError::value("invalid asset catalog selection"));
        }
        let params=self.ensure_file_browser_params(browser)?;
        if self.value(params)?.ty()!="FileAssetSelectParams"{return Err(ShimError::value("expected an Asset Browser"));}
        let digits: String=id.unwrap_or("00000000-0000-0000-0000-000000000000").chars().filter(|&c|c!='-').collect();
        let part=|a: usize,b: usize|i64::from_str_radix(&digits[a..b],16).expect("validated UUID");
        self.edit(|e| {
            for &(field, start, end) in CATALOG_PARTS { e.int(params.key, field, part(start, end))?; }
            let bytes: [u8; 6] = std::array::from_fn(|i| part(20 + 2 * i, 22 + 2 * i) as u8);
            e.field(params.key, "catalog_id.node")?.copy_from_slice(&bytes);
            e.int(params.key, "asset_catalog_visibility", visibility)
        })
    }

    pub fn asset_catalog_select_entry(&mut self,key:&str,browser:Handle,id:&str)->Result<bool> {
        if !valid_uuid(id)||!self.doc.asset_catalog_session.libraries.get(key).is_some_and(|v|v.entries.contains_key(id)) {return Ok(false);}
        if self.ptr(browser,"asset_params")?.is_none() {return Ok(false);}
        self.asset_catalog_select(browser,1,Some(id))?;
        Ok(true)
    }

    pub fn asset_catalog_relocate(&mut self,key:&str,id:&str,parent:Option<&str>,name:Option<&str>)->Result<bool> {
        let library=self.catalog_library_mut(key);
        let Some(current)=library.entries.get(id) else {return Ok(false);};
        let old=&current.path;
        let (dir,leaf)=old.rsplit_once('/').unwrap_or(("",old));
        let leaf=name.unwrap_or(leaf);
        if leaf.trim().is_empty()||leaf.contains(['/',':','\n','\r']) {return Err(ShimError::value("invalid catalog name"));}
        let parent=match parent {
            Some("")=>"",
            Some(id)=>library.entries.get(id).map(|c|c.path.as_str()).ok_or_else(||ShimError::missing("asset catalog parent"))?,
            None=>dir,
        };
        let prefix=format!("{old}/");
        if parent==old||parent.starts_with(&prefix) {return Err(ShimError::value("a catalog cannot contain itself"));}
        let dest=if parent.is_empty() {leaf.to_owned()}else{format!("{parent}/{leaf}")};
        if dest==*old {return Ok(false);}
        let changes=library.entries.iter().filter_map(|(id,row)|{
            let path=if row.path==*old {dest.clone()}else{format!("{dest}/{}",row.path.strip_prefix(&prefix)?)};
            Some((id.clone(),Some(Catalog {name:path.replace('/',"-"),path})))
        }).collect::<Vec<_>>();
        if changes.iter().filter_map(|(_,row)|row.as_ref()).any(|row|library.entries.values().any(|v|
            v.path!=*old&&!v.path.starts_with(&prefix)&&v.path==row.path))
        {return Err(ShimError::value("an asset catalog already uses this path"));}
        library.change(changes);
        Ok(true)
    }

    pub fn asset_catalog_delete(&mut self, key: &str, id: &str) -> bool {
        if !valid_uuid(id) { return false; }
        let library = self.catalog_library_mut(key);
        let id = id.to_ascii_lowercase();
        let changes = if let Some(root) = library.entries.get(&id) {
            let prefix = format!("{}/", root.path);
            library.entries.iter().filter(|(candidate, row)| **candidate == id || row.path.starts_with(&prefix))
                .map(|(id, _)| (id.clone(), None)).collect()
        } else { Vec::new() };
        library.change(changes);
        true
    }

    pub fn asset_ensure_catalog_path(&mut self, key: &str, id: Handle, path: &str) -> Result<()> {
        let path = clean_catalog_path(path);
        if path.is_empty() { return self.asset_mark(id); }
        let library = self.catalog_library_mut(key);
        let mut changes = Vec::new();
        let mut cursor = "";
        let mut selected = None;
        for component in path.split('/') {
            let end = if cursor.is_empty() { component.len() } else { cursor.len()+1+component.len() };
            cursor = &path[..end];
            let (id, name) = if let Some((id,row)) = library.entries.iter().find(|(_,r)| r.path == cursor) {
                (id.clone(),row.name.clone())
            } else {
                let id = uuid()?;
                let name = cursor.replace('/', "-");
                changes.push((id.clone(),Some(Catalog { path: cursor.to_owned(), name: name.clone() })));
                (id,name)
            };
            selected = Some((id,name));
        }
        library.change(changes);
        let (uuid,name) = selected.expect("nonempty catalog path");
        self.asset_assign_catalog(id,&uuid,&name)
    }

    pub fn brush_asset_blend_bytes(bytes: &[u8], name: &str, path: &str,
        mut read: impl FnMut(&str)->Result<Vec<u8>>,
    ) -> Result<Vec<u8>> {
        let file = ba_blend::Blend::parse(bytes)?.clone_shared();
        let global = file.ids("GLOB").next().ok_or_else(|| ShimError::missing("asset file header"))?;
        let brush = file.ids("BR").next().ok_or_else(|| ShimError::missing("asset brush"))?;
        let raw_name = format!("BR{name}");
        let max = brush.field("id.name").map_or(0,|f|f.bytes().len().saturating_sub(1));
        let mut edit = super::Edit::new(&file);
        edit.int(Key::id(global.old()), "fileflags", global.int("fileflags") | (1 << 29))?;
        edit.string(Key::id(brush.old()),"id.name",&raw_name[..raw_name.floor_char_boundary(raw_name.len().min(max))])?;
        let weak = brush.ptr("id.library_weak_reference");
        if weak != 0 {
            edit.ptr(Key::id(brush.old()),"id.library_weak_reference",0)?;
            edit.delete(Key::data(brush.old(),weak))?;
        }
        for asset in file.external_files() {
            let Some(id)=file.get(asset.old) else {continue;};
            if asset.kind!=ba_blend::library::ExternalKind::Image || asset.packed.is_some()
                || id.ptr("id.lib")!=0 || id.int("source")!=1
            {continue;}
            let filename=asset.path.strip_prefix("//").map_or_else(
                ||std::path::PathBuf::from(&asset.path),
                |name|std::path::Path::new(path).with_file_name(name));
            let Some(filename)=filename.to_str() else{continue;};
            let Ok(pixels)=read(filename) else{continue;};
            super::media::set_image_packed_bytes_in(&mut edit,Key::id(asset.old),&pixels,&asset.path,None)?;
        }
        let file=file.with_delta(edit.finish_meta()?.delta)?;
        Ok(file.into_bytes(ba_blend::Compression::Zstd)?)
    }

    pub fn asset_catalog_save_bytes(&mut self, key: &str, disk: &str) -> Result<Vec<u8>> {
        let disk = parse_catalogs(disk)?;
        let library = self.catalog_library_mut(key);
        library.merge_disk(disk, true);
        let mut rows: Vec<_> = library.entries.iter().collect();
        rows.sort_unstable_by(|(a_id, a), (b_id, b)| (&a.path, a_id).cmp(&(&b.path, b_id)));
        let mut text = String::from(CATALOG_HEADER);
        for (id, row) in rows { let _ = writeln!(text, "{id}:{}:{}", row.path, row.name); }
        Ok(text.into_bytes())
    }
}

pub(super) fn get(v: Record<'_>, field: &str) -> Option<Value> {
    if v.ty() != "AssetMetaData" {
        return None;
    }
    Some(match field {
        "catalog_id" => json!(catalog_id(v)),
        "catalog_simple_name" => json!(v.string(field)),
        name if TEXT_FIELDS.contains(&name) => {
            let bytes = v.data(name).unwrap_or_default();
            let end = bytes.iter().position(|&b| b == 0).unwrap_or(bytes.len());
            json!(String::from_utf8_lossy(&bytes[..end]))
        }
        _ => return None,
    })
}

pub(super) fn set(
    engine: &mut NativeEngine,
    h: Handle,
    field: &str,
    value: &Value,
) -> Result<bool> {
    let v = engine.value(h)?;
    if v.ty() != "AssetMetaData" {
        return Ok(false);
    }
    let string = || {
        value
            .as_str()
            .filter(|s| !s.contains('\0'))
            .ok_or_else(|| ShimError::value(format!("asset_data.{field} expects a string")))
    };
    if TEXT_FIELDS.contains(&field) {
        let text = string()?;
        let previous = v.ptr(field);
        engine.edit(|e| {
            let addr = if text.is_empty() {
                0
            } else {
                let mut b = text.as_bytes().to_vec();
                b.push(0);
                e.raw(h.owner(), &b)?.old
            };
            e.ptr(h.key, field, addr)?;
            if previous != 0 {
                e.delete(Key::data(h.owner(), previous))?;
            }
            Ok(())
        })?;
    } else if field == "catalog_id" {
        let text = string()?;
        if text.len() != 36
            || !text.bytes().enumerate().all(|(i, b)| {
                if matches!(i, 8 | 13 | 18 | 23) {
                    b == b'-'
                } else {
                    b.is_ascii_hexdigit()
                }
            })
        {
            return Err(ShimError::value("asset_data.catalog_id expects a UUID"));
        }
        let digits: String = text.chars().filter(|&ch| ch != '-').collect();
        let part =
            |a: usize, b: usize| i64::from_str_radix(&digits[a..b], 16).expect("validated UUID");
        let bytes: [u8; 6] = std::array::from_fn(|i| part(20 + i * 2, 22 + i * 2) as u8);
        let clear_name = catalog_id(v) != text.to_ascii_lowercase();
        engine.edit(|e| {
            for &(field, a, b) in CATALOG_PARTS {
                e.int(h.key, field, part(a, b))?;
            }
            e.field(h.key, "catalog_id.node")?.copy_from_slice(&bytes);
            if clear_name {
                e.string(h.key, "catalog_simple_name", "")?;
            }
            Ok(())
        })?;
    } else if field == "catalog_simple_name" {
        return Err(ShimError::read_only(field));
    } else {
        return Ok(false);
    }
    Ok(true)
}

impl NativeEngine {
    pub fn asset_mark(&mut self, id: Handle) -> Result<()> {
        let v = self.value(id)?;
        if v.field("id.asset_data").is_none() {
            return Err(ShimError::value("expected an ID data-block"));
        }
        if v.ptr("id.asset_data") != 0
            || v.ptr("id.lib") != 0
            || v.ptr("id.override_library") != 0
            || id.key != Key::id(id.old())
            || matches!(v.ty(), "Library" | "Key")
        {
            return Ok(());
        }
        let flags = v.int("id.flag");
        self.edit(|e| {
            let asset = e.add(id.owner(), "AssetMetaData", 1)?;
            e.ptr(id.key, "id.asset_data", asset.old)?;
            e.int(id.key, "id.flag", flags | FAKE_USER)
        })
    }

    pub fn asset_assign_catalog(&mut self, id: Handle, uuid: &str, name: &str) -> Result<()> {
        self.transaction(|e| {
            e.asset_mark(id)?;
            let meta = e
                .ptr(id, "asset_data")?
                .ok_or_else(|| ShimError::value("data-block cannot be marked as an asset"))?;
            e.set_json(meta, "catalog_id", json!(uuid))?;
            let v = e.value(meta)?;
            let size = v
                .field("catalog_simple_name")
                .map_or(0, |f| f.bytes().len());
            let name = &name[..name.floor_char_boundary(name.len().min(size.saturating_sub(1)))];
            e.edit(|e| e.string(meta.key, "catalog_simple_name", name))
        })
    }

    /// Assign a catalog in the current document without writing a catalog definition file.
    pub fn asset_assign_local_catalog(
        &mut self,
        id: Handle,
        path: &str,
        new_id: impl FnOnce() -> Result<String>,
    ) -> Result<()> {
        let path = clean_catalog_path(path);
        if path.is_empty() { return self.asset_mark(id); }
        if let Some((uuid, row)) = self.doc.asset_catalog_session.libraries.get("")
            .and_then(|library| library.entries.iter().find(|(_, row)| row.path == path))
            .map(|(id, row)| (id.clone(), row.clone()))
        {
            return self.asset_assign_catalog(id, &uuid, &row.name);
        }
        let name = path.replace('/', "-");
        let uuid = new_id()?;
        self.asset_assign_catalog(id, &uuid, &name)?;
        self.catalog_library_mut("").change(vec![(uuid, Some(Catalog { path, name }))]);
        Ok(())
    }

    pub fn asset_clear(&mut self, id: Handle) -> Result<()> {
        let v = self.value(id)?;
        if v.field("id.asset_data").is_none() {
            return Err(ShimError::value("expected an ID data-block"));
        }
        let old = v.ptr("id.asset_data");
        if old == 0 {
            return Ok(());
        }
        self.writable(id)?;
        let flags = v.int("id.flag");
        let owner = id.owner();
        self.edit(|e| {
            let key = Key::data(owner, old);
            let v = e.value(key)?;
            let tags: Vec<_> = v
                .list("tags")
                .map(|tag| Key::data(owner, tag.old()))
                .collect();
            let strings: Vec<_> = TEXT_FIELDS
                .iter()
                .map(|field| v.ptr(field))
                .filter(|&old| old != 0)
                .collect();
            let props = v.ptr("properties");
            e.ptr(id.key, "id.asset_data", 0)?;
            e.int(id.key, "id.flag", flags & !FAKE_USER)?;
            if props != 0 {
                super::custom::delete_property_tree(e, Key::data(owner, props))?;
            }
            for item in tags
                .into_iter()
                .chain(strings.into_iter().map(|s| Key::data(owner, s)))
            {
                e.delete(item)?;
            }
            e.delete(key)
        })
    }

    pub fn asset_tag_new(
        &mut self,
        meta: Handle,
        name: &str,
        skip_if_exists: bool,
    ) -> Result<Handle> {
        self.writable(meta)?;
        let v = self.value(meta)?;
        if v.ty() != "AssetMetaData" || name.is_empty() || name.contains('\0') {
            return Err(ShimError::value("asset tag needs a non-empty name"));
        }
        let max_len = v
            .file()
            .dna()
            .find("AssetTag")
            .and_then(|d| v.file().dna().field(d, "name"))
            .ok_or_else(|| ShimError::missing("AssetTag.name"))?
            .size
            .saturating_sub(1);
        let stem = &name[..name.floor_char_boundary(max_len.min(name.len()))];
        let mut name = stem.to_owned();
        let mut count = 0;
        let mut names = std::collections::HashSet::new();
        for tag in v.list("tags") {
            count += 1;
            if skip_if_exists && tag.string("name") == name {
                return self.handle(Key::data(meta.owner(), tag.old()));
            }
            names.insert(tag.string("name"));
        }
        for n in 1..=count + 1 {
            if !names.contains(name.as_str()) {
                break;
            }
            let suffix = format!(".{n:03}");
            let end =
                stem.floor_char_boundary(stem.len().min(max_len.saturating_sub(suffix.len())));
            name = format!("{}{suffix}", &stem[..end]);
        }
        let key = self.edit(|e| {
            let tag = e.add(meta.owner(), "AssetTag", 1)?;
            e.string(tag, "name", &name)?;
            e.push(meta.key, "tags", tag)?;
            e.int(meta.key, "tot_tags", count as i64 + 1)?;
            Ok(tag)
        })?;
        self.handle(key)
    }

    pub fn asset_tag_remove(&mut self, meta: Handle, tag: Handle) -> Result<()> {
        self.writable(meta)?;
        let v = self.value(meta)?;
        let mut found = false;
        let count = v
            .list("tags")
            .inspect(|t| found |= t.old() == tag.old() && tag.owner() == meta.owner())
            .count();
        if v.ty() != "AssetMetaData" || !found {
            return Err(ShimError::value("tag is not a member of this asset"));
        }
        self.edit(|e| {
            e.unlink(meta.key, "tags", tag.key)?;
            e.int(meta.key, "tot_tags", count as i64 - 1)?;
            e.delete(tag.key)
        })
    }
}
