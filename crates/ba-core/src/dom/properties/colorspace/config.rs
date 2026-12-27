//! OCIO profile selection, metadata, and cached native processor configurations.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, LazyLock, Mutex};
use std::time::SystemTime;

#[derive(Default)]
pub(super) struct Space {
    pub name: String,
    pub interop: String,
    pub family: String,
    pub encoding: String,
    pub is_data: bool,
    aliases: Vec<String>,
    legacy_interop: bool,
}

#[derive(Default)]
pub(super) struct Config {
    spaces: Vec<Space>,
    roles: HashMap<String, String>,
    displays: HashMap<String, Vec<String>>,
    active_displays: Vec<String>,
    active_views: Vec<String>,
    pub native: Option<ba_imaging::ocio::Config>,
}

impl Config {
    pub fn named(&self, name: &str) -> Option<&Space> {
        let name = self.roles.get(name).map_or(name, String::as_str);
        self.spaces.iter().find(|space| space.name.eq_ignore_ascii_case(name)
            || space.aliases.iter().any(|alias| alias.eq_ignore_ascii_case(name)))
    }

    pub fn role(&self, name: &str) -> Option<&Space> {
        self.roles.get(name).and_then(|space| self.named(space))
    }

    fn primary(&self, space: &Space) -> bool {
        !space.interop.is_empty() && self.named(&space.interop).map_or(space.legacy_interop,
            |owner| std::ptr::eq(owner, space))
    }

    fn alternate<'a>(&self, space: &'a Space) -> Option<&'a str> {
        let (prefix, alternate) = if let Some(prefix) = space.interop.strip_suffix("_scene") {
            (prefix, "_display")
        } else {
            (space.interop.strip_suffix("_display")?, "_scene")
        };
        space.aliases.iter().find(|alias| alias.strip_prefix(prefix) == Some(alternate)).map(String::as_str)
    }

    pub fn interop<'a>(&self, space: &'a Space, saved: &str) -> Option<&'a str> {
        if !self.primary(space) {
            return None;
        }
        Some(self.alternate(space).filter(|id| *id == saved).unwrap_or(&space.interop))
    }

    pub fn space_for_interop(&self, interop: &str) -> Option<&Space> {
        self.spaces.iter().find(|space| self.primary(space)
            && (space.interop == interop || self.alternate(space) == Some(interop)))
    }

    pub fn scene_linear_spaces(&self) -> Vec<(String, String)> {
        self.spaces.iter().filter(|space| !space.is_data && (
            space.encoding == "scene-linear" || self.role("scene_linear").is_some_and(|working| std::ptr::eq(*space, working))
        )).map(|space| (space.name.clone(), space.interop.clone())).collect()
    }

    pub fn has_view(&self, display: &str, view: &str) -> bool {
        (self.active_displays.is_empty() || self.active_displays.iter().any(|name| name == display))
            && self.displays.get(display).is_some_and(|views| view.is_empty()
                || (views.iter().any(|name| name == view)
                    && (self.active_views.is_empty() || self.active_views.iter().any(|name| name == view))))
    }
}

pub(super) struct Active {
    pub path: Option<PathBuf>,
    pub source: &'static str,
    pub config: Option<Arc<Config>>,
    pub failed: bool,
    pub error: Option<String>,
    /// Reads the profile's LUT files. Only a profile named by the document is a
    /// script input; environment and bundled profiles belong to the process.
    pub resolve: fn(&Path) -> Result<PathBuf, String>,
}

fn unconfined(path: &Path) -> Result<PathBuf, String> {
    Ok(path.to_owned())
}

fn builtin(path: &Path) -> bool {
    path.to_str().is_some_and(|name| name.starts_with("ocio://"))
}

pub(super) fn resolve(path: &Path) -> Result<PathBuf, String> {
    crate::blend_bridge::external_path(path).map(std::borrow::Cow::into_owned)
        .map_err(|error| format!("OpenColorIO cannot read {}: {error}", path.display()))
}

pub(super) fn active(engine: &super::NativeEngine) -> Active {
    static BUNDLED: LazyLock<Option<PathBuf>> = LazyLock::new(crate::cycles_live::bundled_ocio_config);
    // The daemon seeds `OCIO` with the bundled profile for the render worker;
    // that is not an override and keeps the built-in transform tables.
    let bundled = |path: &Path| BUNDLED.as_ref().is_some_and(|bundled| {
        path == bundled || matches!((path.canonicalize(), bundled.canonicalize()), (Ok(a), Ok(b)) if a == b)
    });
    let env = std::env::var_os("BLENDER_OCIO").map(|path| (path, "BLENDER_OCIO"))
        .or_else(|| std::env::var_os("OCIO").map(|path| (path, "OCIO")))
        .filter(|(path, _)| !path.is_empty() && !bundled(Path::new(path)));
    let mut error = None;
    let mut external = |path: PathBuf, source, resolve: fn(&Path) -> Result<PathBuf, String>| {
        let resolved = if builtin(&path) { Ok(path.clone()) } else { resolve(&path) };
        match resolved.and_then(|resolved| load(&resolved, true)) {
            Ok(config) => Some(Active { path: Some(path), source, config: Some(config), failed: false, error: None, resolve }),
            Err(message) => { error = Some(message); None }
        }
    };
    if let Some((path, source)) = env {
        if let Some(active) = external(PathBuf::from(path), source, unconfined) { return active; }
    } else if let Some(project) = engine.blender_project()
        && let Some(template) = project.table.get("ocio_config").and_then(|v| v.as_str()).filter(|s| !s.is_empty())
    {
        let path = if builtin(Path::new(template)) {
            Ok(PathBuf::from(template))
        } else {
            project.resolve_path_template(template).map(|resolved| project.root.join(resolved))
                .map_err(|error| format!("OpenColorIO project profile path: {error}"))
        };
        match path {
            Ok(path) => if let Some(active) = external(path, "PROJECT", resolve) { return active; },
            Err(message) => error = Some(message),
        }
    }
    if let Some(path) = BUNDLED.as_ref()
        && let Ok(config) = load(path, false)
    {
        return Active { path: Some(path.clone()), source: "BLENDER", config: Some(config), failed: error.is_some(), error, resolve: unconfined };
    }
    Active { path: None, source: "FALLBACK", config: None, failed: error.is_some(), error, resolve: unconfined }
}

struct Cached {
    modified: Option<SystemTime>,
    len: u64,
    config: Result<Arc<Config>, String>,
}

fn load(path: &Path, external: bool) -> Result<Arc<Config>, String> {
    const MAX_PROFILE: u64 = 4 * 1024 * 1024;
    const MAX_ARCHIVE: u64 = 64 * 1024 * 1024;
    static CACHE: LazyLock<Mutex<HashMap<(PathBuf, bool), Cached>>> = LazyLock::new(|| Mutex::new(HashMap::new()));
    let uri = builtin(path);
    let archive = path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ocioz"));
    let (modified, len) = if uri {
        (None, 0)
    } else {
        let meta = path.metadata().map_err(|error| format!("OpenColorIO profile {}: {error}", path.display()))?;
        if !meta.is_file() || meta.len() > if archive { MAX_ARCHIVE } else { MAX_PROFILE } {
            return Err(format!("invalid OpenColorIO profile file {}", path.display()));
        }
        (meta.modified().ok(), meta.len())
    };
    let key = (path.to_owned(), external);
    let mut cache = CACHE.lock().unwrap_or_else(|error| error.into_inner());
    if let Some(cached) = cache.get(&key).filter(|c| c.modified == modified && c.len == len) {
        return cached.config.clone();
    }
    let config = ba_imaging::ocio::Config::open(path).map(|native| {
        let metadata = native.metadata();
        let data_name = metadata.roles.get("data").map(String::as_str);
        let spaces = metadata.spaces.into_iter().map(|space| {
            let mut interop = space.interop_id;
            let mut legacy_interop = false;
            if interop.is_empty() && let Some(id) = space.aliases.iter().find_map(|alias| legacy(alias)) {
                interop = id.into();
                legacy_interop = true;
            }
            if data_name == Some(space.name.as_str()) && interop.is_empty() {
                interop = "data".into();
            }
            Space { name: space.name, interop, family: space.family, encoding: space.encoding,
                is_data: space.is_data, aliases: space.aliases, legacy_interop }
        }).collect();
        Arc::new(Config { spaces, roles: metadata.roles, displays: metadata.displays,
            active_displays: metadata.active_displays, active_views: metadata.active_views,
            native: (external || uri || archive).then_some(native) })
    });
    cache.insert(key, Cached { modified, len, config: config.clone() });
    config
}

fn legacy(alias: &str) -> Option<&str> {
    Some(match alias {
        "srgb_display" => "srgb_rec709_display",
        "displayp3_display" => "srgb_p3d65_display",
        "displayp3_hdr_display" => "srgbe_p3d65_display",
        "p3d65_display" => "g26_p3d65_display",
        "rec1886_rec709_display" => "g24_rec709_display",
        "g24_rec2020_display" => "blender:g24_rec2020_display",
        "rec2100_pq_display" => "pq_rec2020_display",
        "rec2100_hlg_display" => "hlg_rec2020_display",
        "st2084_p3d65_display" => "pq_p3d65_display",
        "lin_rec709_srgb" | "lin_rec709" => "lin_rec709_scene",
        "lin_rec2020" => "lin_rec2020_scene",
        "lin_p3d65" | "lin_displayp3" => "lin_p3d65_scene",
        _ if ["lin_", "srgb_", "g18_", "g22_", "g24_", "g26_", "pq_", "hlg_"].iter().any(|p| alias.starts_with(p))
            && (alias.ends_with("_scene") || alias.ends_with("_display")) => alias,
        _ => return None,
    })
}

