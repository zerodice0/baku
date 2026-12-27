use super::{NativeEngine, Result, ShimError};
use std::{collections::{BTreeMap, BTreeSet}, path::{Path, PathBuf}};
pub use toml::{Table as ProjectTable, Value as ProjectValue};

const CONFIG: &str = ".blender_project/project.toml";

#[derive(Clone)]
pub struct BlenderProject {
    pub root: PathBuf,
    pub table: ProjectTable,
    pub active_variable: Option<usize>,
    pub active_asset_library: Option<usize>,
    disabled_asset_libraries: BTreeSet<String>,
    pub ocio_use_path: bool,
    pub dirty: bool,
}

impl BlenderProject {
    pub fn path(&self) -> PathBuf { self.root.join(CONFIG) }
    pub fn find_root(path: &Path) -> Option<&Path> {
        path.ancestors().find(|dir| dir.join(CONFIG).is_file())
    }
    pub fn new(root: PathBuf, name: &str) -> Self {
        let table = ProjectTable::from_iter([
            ("schema_version".into(), ProjectValue::Integer(1)),
            ("name".into(), ProjectValue::String(name.into())),
        ]);
        Self { root, table, active_variable: None, active_asset_library: None,
            disabled_asset_libraries: BTreeSet::new(), ocio_use_path:false, dirty: true }
    }
    pub fn read(root: PathBuf, contents: &str) -> Result<Self> {
        let mut table = parse_project_table(contents)?;
        if let Some(libraries)=table.get_mut("asset_libraries").and_then(ProjectValue::as_array_mut) {
            for library in libraries.iter_mut().filter_map(ProjectValue::as_table_mut) {
                if let Some(invalid)=library.remove("invalid_uuid") {
                    library.insert("uuid".into(),invalid);
                }
            }
        }
        if table.get("schema_version").and_then(ProjectValue::as_integer) != Some(1) {
            return Err(ShimError::value("unsupported Blender project schema version"));
        }
        if table.get("name").and_then(ProjectValue::as_str).is_none_or(str::is_empty) {
            return Err(ShimError::value("Blender project has no name"));
        }
        Ok(Self { root, table, active_variable: None, active_asset_library: None,
            disabled_asset_libraries: BTreeSet::new(), ocio_use_path:false, dirty: false })
    }
    pub fn name(&self) -> &str { self.table["name"].as_str().unwrap_or("") }
    pub fn asset_library_valid(library: &ProjectValue) -> bool {
        library.get("uuid").is_none_or(|uuid| uuid.as_str().is_some_and(|uuid| {
            uuid.is_empty() || uuid.len()==36 && uuid.bytes().enumerate().all(|(i,b)| {
                if matches!(i,8|13|18|23) { b==b'-' } else { b.is_ascii_hexdigit() }
            })
        }))
    }
    pub fn asset_library_enabled(&self, library: &ProjectValue) -> bool {
        Self::asset_library_valid(library) && library.get("name").and_then(ProjectValue::as_str)
            .is_none_or(|name| !self.disabled_asset_libraries.contains(name))
    }

    /// Blender stores this on the live library, not in project.toml.
    pub fn set_asset_library_enabled(&mut self, name: &str, enabled: bool) {
        if enabled { self.disabled_asset_libraries.remove(name); }
        else if !self.disabled_asset_libraries.contains(name) {
            self.disabled_asset_libraries.insert(name.to_owned());
        }
    }

    pub fn rename_asset_library(&mut self, old: &str, new: &str) {
        if old != new && self.disabled_asset_libraries.remove(old) {
            self.disabled_asset_libraries.insert(new.to_owned());
        }
    }

    pub fn resolve_path_template(&self, text: &str) -> Result<String> {
        let mut out = String::with_capacity(text.len());
        self.expand_path(text,&mut out)?;
        Ok(out)
    }

    fn expand_path(&self, mut text: &str, out: &mut String) -> Result<()> {
        while let Some(i) = text.find(['{','}']) {
            out.push_str(&text[..i]);
            text = &text[i..];
            if text.starts_with("{{") || text.starts_with("}}") {
                out.push(char::from(text.as_bytes()[0]));
                text = &text[2..];
                continue;
            }
            let Some(end) = text.strip_prefix('{').and_then(|x|x.find('}')).map(|i|i+1) else {
                return Err(ShimError::value("invalid project path template"));
            };
            let key = &text[1..end];
            if key == "project_root" { out.push_str(&self.root.to_string_lossy()); }
            else if key=="project_name" { path_component(self.name(),out); }
            else {
                let var = self.list("variables").iter().find(|v|v.get("name").and_then(ProjectValue::as_str)==Some(key))
                    .ok_or_else(||ShimError::missing(format!("project path variable {key}")))?;
                match var.get("value").ok_or_else(||ShimError::missing(format!("missing value for project variable {key}")))? {
                    ProjectValue::String(value) if var.get("subtype").and_then(ProjectValue::as_str)==Some("FILEPATH") => out.push_str(value),
                    ProjectValue::String(value) => path_component(value,out),
                    ProjectValue::Integer(value) => out.push_str(&value.to_string()),
                    ProjectValue::Float(value) => out.push_str(&value.to_string()),
                    _ => return Err(ShimError::value(format!("invalid project path variable {key}"))),
                }
            }
            text = &text[end+1..];
        }
        out.push_str(text);
        Ok(())
    }
    pub fn list(&self, key: &str) -> &[ProjectValue] {
        self.table.get(key).and_then(ProjectValue::as_array).map_or(&[], Vec::as_slice)
    }
    pub fn list_mut(&mut self, key: &str) -> Result<&mut Vec<ProjectValue>> {
        self.dirty = true;
        self.table.entry(key).or_insert_with(|| ProjectValue::Array(Vec::new())).as_array_mut()
            .ok_or_else(|| ShimError::value(format!("invalid Blender project {key} array")))
    }
    pub fn set_string(&mut self, key: &str, value: &str) {
        if value.is_empty() { self.table.remove(key); }
        else { self.table.insert(key.into(), ProjectValue::String(value.into())); }
        self.dirty = true;
    }
}

fn path_component(text: &str, out: &mut String) {
    out.extend(text.chars().map(|c|if c.is_control() || matches!(c,'/'|'\\'|':'|'*'|'?'|'"'|'<'|'>'|'|') {'_'} else {c}));
}

pub fn parse_project_table(contents: &str) -> Result<ProjectTable> {
    toml::from_str(contents).map_err(|e| ShimError::value(e.to_string()))
}
pub fn encode_project_table(table: &ProjectTable) -> Result<String> {
    toml::to_string_pretty(table).map_err(|e| ShimError::value(e.to_string()))
}

#[derive(Clone, Default)]
pub(super) struct ProjectState {
    project: Option<BlenderProject>,
    presets: BTreeMap<String, String>,
    revision: u64,
}

impl NativeEngine {
    pub fn blender_project(&self) -> Option<&BlenderProject> { self.project_state.project.as_ref() }
    pub fn blender_project_mut(&mut self) -> Option<&mut BlenderProject> {
        let project = self.project_state.project.as_mut()?;
        self.project_state.revision = self.project_state.revision.wrapping_add(1);
        Some(project)
    }
    pub fn set_blender_project(&mut self, project: Option<BlenderProject>) {
        self.project_state.project = project;
        self.project_state.revision = self.project_state.revision.wrapping_add(1);
    }
    pub fn project_revision(&self) -> u64 { self.project_state.revision }
    pub fn active_preset(&self, group: &str) -> Option<&str> { self.project_state.presets.get(group).map(String::as_str) }
    pub fn set_active_preset(&mut self, group: &str, name: Option<String>) {
        if let Some(name) = name { self.project_state.presets.insert(group.into(), name); }
        else { self.project_state.presets.remove(group); }
    }
}
