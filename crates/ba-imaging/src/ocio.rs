//! OpenColorIO profiles compiled to immutable color processors.
use crate::view::ColorTransform;
use rayon::prelude::*;
use serde_yaml_ng::Value as Yaml;
use std::{collections::HashMap, io::{Cursor, Read}, path::{Component, Path, PathBuf}, sync::Arc};

mod aces2;
mod gpu;
mod lut;
mod transform;
pub use gpu::{GpuColorLut, GpuColorLutData, GpuColorProgram};
use transform::Op;

type Result<T, E = String> = std::result::Result<T, E>;
const MAX_PROFILE: u64 = 4 * 1024 * 1024;
const MAX_LUT: u64 = 128 * 1024 * 1024;

#[derive(Clone)]
pub enum ColorProcessor {
    Bundled(ColorTransform),
    Custom(Processor),
}

impl ColorProcessor {
    pub fn gpu_processor(&self) -> Option<&Processor> {
        match self {
            Self::Custom(processor) if processor.has_gpu_color_program() => Some(processor),
            _ => None,
        }
    }

    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        self.apply_for_device(rgb, false)
    }

    pub fn apply_for_device(&self, rgb: [f32; 3], gpu: bool) -> [f32; 3] {
        match self {
            Self::Bundled(processor) => processor.apply(rgb),
            Self::Custom(processor) => processor.apply_for_device(rgb, gpu),
        }
    }
}

#[derive(Clone)]
pub struct Processor(Arc<[Op]>);

impl Processor {
    pub fn apply(&self, rgb: [f32; 3]) -> [f32; 3] {
        self.apply_for_device(rgb, false)
    }

    pub fn apply_for_device(&self, [r, g, b]: [f32; 3], gpu: bool) -> [f32; 3] {
        let mut rgba = [r, g, b, 1.];
        for op in self.0.iter() { op.apply_for_device(&mut rgba, gpu); }
        [rgba[0], rgba[1], rgba[2]]
    }

    pub fn apply_rgba(&self, rgba: &mut [f32], associated: bool) {
        rgba.par_chunks_exact_mut(4).with_min_len(256).for_each(|pixel| {
            let scale = if associated && pixel[3] != 0. { pixel[3].recip() } else { 1. };
            let rgb = self.apply([pixel[0] * scale, pixel[1] * scale, pixel[2] * scale]);
            pixel[..3].copy_from_slice(&rgb);
        });
    }
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Reference { Scene, Display }

struct Space { reference: Reference, node: Yaml }

#[derive(Default, Clone)]
struct View {
    name: String,
    space: String,
    transform: String,
    looks: String,
}

impl View {
    fn read(node: &Yaml) -> Result<Self> {
        Ok(Self {
            name: required(node, "name")?.to_owned(),
            space: text(node, "display_colorspace").or_else(|| text(node, "colorspace")).unwrap_or("").to_owned(),
            transform: text(node, "view_transform").unwrap_or("").to_owned(),
            looks: text(node, "looks").unwrap_or("").to_owned(),
        })
    }
}

enum Source {
    Disk(PathBuf),
    Archive(Arc<[u8]>, String),
    Builtin,
}

pub struct SpaceMetadata {
    pub name: String,
    pub aliases: Vec<String>,
    pub interop_id: String,
    pub family: String,
    pub encoding: String,
    pub is_data: bool,
}

pub struct ConfigMetadata {
    pub spaces: Vec<SpaceMetadata>,
    pub roles: HashMap<String, String>,
    pub displays: HashMap<String, Vec<String>>,
    pub active_displays: Vec<String>,
    pub active_views: Vec<String>,
}

pub struct Config {
    source: Source,
    paths: Vec<PathBuf>,
    environment: HashMap<String, String>,
    spaces: HashMap<String, Space>,
    space_order: Vec<String>,
    aliases: HashMap<String, String>,
    roles: HashMap<String, String>,
    named: HashMap<String, Yaml>,
    looks: HashMap<String, Yaml>,
    view_transforms: HashMap<String, Yaml>,
    displays: HashMap<String, Vec<View>>,
    display_order: Vec<String>,
    view_order: Vec<String>,
    default_view_transform: String,
    file_rules: Vec<Yaml>,
}

fn file_limited(path: &Path, limit: u64) -> Result<Vec<u8>> {
    let file = std::fs::File::open(path).map_err(|error| format!("{}: {error}", path.display()))?;
    if !file.metadata().map_err(|e| e.to_string())?.is_file() { return Err("OCIO input is not a regular file".into()); }
    read_limited(file, limit)
}

fn read_limited(input: impl Read, limit: u64) -> Result<Vec<u8>> {
    let mut bytes = Vec::new();
    input.take(limit + 1).read_to_end(&mut bytes).map_err(|e| e.to_string())?;
    if bytes.len() as u64 > limit { return Err("OCIO resource exceeds its size limit".into()); }
    Ok(bytes)
}

fn archive_member(bytes: &[u8], name: &str, limit: u64) -> Result<Vec<u8>> {
    let mut zip = zip::ZipArchive::new(Cursor::new(bytes)).map_err(|error| error.to_string())?;
    let entry = zip.by_name(name).map_err(|error| format!("{name}: {error}"))?;
    if !entry.is_file() || entry.size() > limit { return Err(format!("invalid OCIO archive member {name}")); }
    read_limited(entry, limit)
}

fn relative_member(path: &Path) -> Option<String> {
    let mut parts = Vec::new();
    for part in path.components() {
        match part {
            Component::Normal(name) => parts.push(name.to_str()?),
            Component::CurDir => (),
            _ => return None,
        }
    }
    Some(parts.join("/"))
}

impl Config {
    pub fn open(path: &Path) -> Result<Self> {
        if let Some(preset) = path.to_str().and_then(|path| path.strip_prefix("ocio://")) {
            let preset = if preset.is_empty() || preset == "default" { "cg-config-v5.0.0_aces-v2.1_ocio-v2.6" } else { preset };
            let bytes = archive_member(lut::REFERENCE, &format!("config/{preset}.ocio"), MAX_PROFILE)
                .map_err(|_| format!("unknown OpenColorIO built-in configuration {preset:?}"))?;
            return Self::parse(bytes, Source::Builtin);
        }
        if path.extension().is_some_and(|ext| ext.eq_ignore_ascii_case("ocioz")) {
            let bytes: Arc<[u8]> = file_limited(path, MAX_LUT)?.into();
            let prefix = {
                let zip = zip::ZipArchive::new(Cursor::new(bytes.as_ref())).map_err(|error| error.to_string())?;
                let mut entry = None;
                for name in zip.file_names() {
                    let name = name.map_err(|error| error.to_string())?;
                    if name == "config.ocio" {
                        entry = Some(name);
                        break;
                    }
                    if entry.is_none() && name.ends_with("/config.ocio") { entry = Some(name); }
                }
                let entry = entry.ok_or("OCIOZ archive has no config.ocio")?;
                relative_member(Path::new(entry.as_ref())).ok_or("invalid OCIOZ profile path")?
            };
            let profile = archive_member(&bytes, &prefix, MAX_PROFILE)?;
            let prefix = prefix.strip_suffix("config.ocio").unwrap_or("").to_owned();
            return Self::parse(profile, Source::Archive(bytes, prefix));
        }
        Self::parse(file_limited(path, MAX_PROFILE)?, Source::Disk(path.parent().unwrap_or(Path::new(".")).to_owned()))
    }

    pub fn metadata(&self) -> ConfigMetadata {
        ConfigMetadata {
            spaces: self.space_order.iter().map(|key| {
                let space = &self.spaces[key];
                let node = &space.node;
                let value = |key| text(node, key).unwrap_or("").to_owned();
                SpaceMetadata { name: value("name"), aliases: strings(node, "aliases"),
                    interop_id: value("interop_id"), family: value("family"), encoding: value("encoding"),
                    is_data: data(space) }
            }).collect(),
            roles: self.roles.clone(),
            displays: self.displays.iter().map(|(display, views)| {
                (display.clone(), views.iter().map(|view| view.name.clone()).collect())
            }).collect(),
            active_displays: self.display_order.clone(),
            active_views: self.view_order.clone(),
        }
    }

    fn parse(bytes: Vec<u8>, source: Source) -> Result<Self> {
        let metadata = String::from_utf8(bytes).map_err(|e| e.to_string())?;
        let root: Yaml = serde_yaml_ng::from_str(&local_tags(&metadata)).map_err(|error| format!("OpenColorIO YAML: {error}"))?;
        let major = match prop(&root, "ocio_profile_version") {
            Some(Yaml::Number(version)) => version.as_f64().map(|n| n.trunc() as i64),
            Some(Yaml::String(version)) => version.split('.').next().and_then(|n| n.parse().ok()),
            _ => None,
        };
        if !matches!(major, Some(1 | 2)) { return Err("unsupported ocio_profile_version".into()); }
        let mut spaces = HashMap::new();
        let mut space_order = Vec::new();
        let mut aliases = HashMap::new();
        let mut roles = HashMap::new();
        for (key, reference) in [("colorspaces", Reference::Scene), ("display_colorspaces", Reference::Display)] {
            for node in seq(&root, key) {
                let name = required(node, "name")?.to_lowercase();
                for alias in strings(node, "aliases") {
                    aliases.insert(alias.to_lowercase(), name.clone());
                }
                if spaces.insert(name.clone(), Space { reference, node: node.clone() }).is_some() {
                    return Err(format!("duplicate OpenColorIO color space {name:?}"));
                }
                space_order.push(name);
            }
        }
        for (role, name) in map(&root, "roles") {
            let role = role.as_str().ok_or("invalid OCIO role name")?;
            let name = name.as_str().ok_or("invalid OCIO role color space")?.to_lowercase();
            let name = aliases.get(&name).cloned().unwrap_or(name);
            let space = spaces.get(&name).ok_or_else(|| format!("OCIO role {role:?} references missing color space {name:?}"))?;
            roles.insert(role.to_lowercase(), required(&space.node, "name")?.to_owned());
            aliases.insert(role.to_lowercase(), name);
        }
        if !aliases.contains_key("scene_linear") { return Err("OpenColorIO profile needs a scene_linear role".into()); }
        let mut displays = HashMap::new();
        let shared: HashMap<_, _> = seq(&root, "shared_views").iter().map(View::read)
            .map(|view| view.map(|view| (view.name.clone(), view))).collect::<Result<_>>()?;
        let mut ordered = Vec::new();
        for (display, views) in map(&root, "displays") {
            let display = display.as_str().ok_or("invalid OCIO display name")?;
            let mut list = Vec::new();
            for node in untag(views).as_sequence().ok_or("invalid OCIO display view list")? {
                if let Some(values) = untag(node).as_sequence() {
                    for name in values.iter().filter_map(Yaml::as_str) {
                        list.push(shared.get(name).ok_or_else(|| format!("unknown OCIO shared view {name:?}"))?.clone());
                    }
                } else {
                    list.push(View::read(node)?);
                }
            }
            ordered.push(display.to_owned());
            displays.insert(display.to_owned(), list);
        }
        let named = named_nodes(&root, "named_transforms")?;
        let looks = named_nodes(&root, "looks")?;
        let view_transforms = named_nodes(&root, "view_transforms")?;
        let active = strings(&root, "active_displays");
        let display_order = if active.is_empty() { ordered } else { active };
        let view_order = strings(&root, "active_views");
        let paths = match prop(&root, "search_path") {
            Some(Yaml::Sequence(paths)) => paths.iter().filter_map(Yaml::as_str).map(PathBuf::from).collect(),
            Some(Yaml::String(paths)) if !paths.is_empty() => paths.split(':').map(str::trim).map(PathBuf::from).collect(),
            _ => Vec::new(),
        };
        let environment = map(&root, "environment").filter_map(|(key, value)| Some((key.as_str()?.into(), value.as_str()?.into()))).collect();
        let default_view_transform = text(&root, "default_view_transform").unwrap_or("").to_owned();
        let file_rules = seq(&root, "file_rules").to_vec();
        let config = Self { source, paths, environment, spaces, space_order, aliases, roles, named, looks,
            view_transforms, displays, display_order, view_order, default_view_transform, file_rules };
        config.validate()?;
        Ok(config)
    }

    fn validate(&self) -> Result<()> {
        for (display, views) in &self.displays {
            for view in views {
                let name = display_space(display, view);
                self.space(name)?;
                if !view.transform.is_empty() && !self.view_transforms.contains_key(&view.transform) {
                    return Err(format!("OCIO view {:?} uses unknown view transform {:?}", view.name, view.transform));
                }
            }
        }
        for node in self.looks.values() { self.space(required(node, "process_space")?)?; }
        for rule in &self.file_rules {
            if let Some(space) = text(rule, "colorspace") { self.space(space)?; }
            if let Some(regex) = text(rule, "regex") {
                regex_automata::meta::Regex::new(regex).map_err(|e| format!("OCIO file_rule regular expression: {e}"))?;
            }
        }
        Ok(())
    }

    pub fn file_color_space(&self, path: &str) -> Option<&str> {
        let name = Path::new(path).file_name()?.to_str()?;
        for rule in &self.file_rules {
            let space = text(rule, "colorspace");
            if text(rule, "name") == Some("Default") { return space; }
            if text(rule, "name") == Some("ColorSpaceNamePathSearch") {
                if let Some(found) = self.spaces.keys().filter(|space| name.to_lowercase().contains(space.as_str())).max_by_key(|space| space.len()) {
                    return self.spaces.get(found).and_then(|space| text(&space.node, "name"));
                }
            } else if let Some(regex) = text(rule, "regex") {
                if regex_automata::meta::Regex::new(regex).is_ok_and(|regex| regex.is_match(path)) { return space; }
            } else if text(rule, "pattern").is_none_or(|pattern| glob(pattern, name))
                && text(rule, "extension").is_none_or(|pattern| name.rsplit_once('.').is_some_and(|(_, ext)| glob(pattern, ext)))
            {
                return space;
            }
        }
        None
    }

    pub fn convert(
        &self, from: &str, to: &str, resolve: impl Fn(&Path) -> Result<PathBuf>,
    ) -> Result<Processor> {
        self.compile(&resolve, |compiler| compiler.convert(from, to, false))
    }

    pub fn display(
        &self, from: &str, display: &str, view: &str, look: &str, resolve: impl Fn(&Path) -> Result<PathBuf>,
    ) -> Result<Processor> {
        self.display_direction(from, display, view, look, false, resolve)
    }

    pub fn display_direction(
        &self, from: &str, display: &str, view: &str, look: &str, inverse: bool,
        resolve: impl Fn(&Path) -> Result<PathBuf>,
    ) -> Result<Processor> {
        self.compile(&resolve, |compiler| compiler.display(from, display, view,
            (!matches!(look, "" | "None")).then_some(look), inverse))
    }

    fn compile(
        &self, resolve: &dyn Fn(&Path) -> Result<PathBuf>, compile: impl FnOnce(&mut Compiler<'_>) -> Result<()>,
    ) -> Result<Processor> {
        let mut compiler = Compiler { config: self, ops: Vec::new(), depth: 0, resolve };
        compile(&mut compiler)?;
        let mut ops = Vec::with_capacity(compiler.ops.len());
        for op in compiler.ops {
            if let (Some(Op::Matrix(previous)), Op::Matrix(next)) = (ops.last_mut(), &op) {
                previous.append(next);
            } else {
                ops.push(op);
            }
        }
        Ok(Processor(ops.into()))
    }

    fn space(&self, name: &str) -> Result<&Space> {
        let key = name.to_lowercase();
        self.spaces.get(self.aliases.get(&key).unwrap_or(&key)).ok_or_else(|| format!("unknown OpenColorIO color space {name:?}"))
    }

    fn resource(&self, name: &str, resolve: &dyn Fn(&Path) -> Result<PathBuf>) -> Result<Vec<u8>> {
        let filename = Path::new(name);
        let read = |path: &Path| match &self.source {
            Source::Disk(root) => resolve(&root.join(path)).and_then(|path| file_limited(&path, MAX_LUT)),
            Source::Archive(bytes, prefix) => {
                let path = relative_member(path).ok_or("OCIOZ LUT escapes the archive")?;
                archive_member(bytes, &format!("{prefix}{path}"), MAX_LUT)
            }
            Source::Builtin => Err("built-in OCIO config has no external LUTs".into()),
        };
        if filename.is_absolute() || self.paths.is_empty() { return read(filename); }
        let mut failure = String::new();
        for path in &self.paths {
            let result = path.to_str().ok_or_else(|| "invalid OCIO search path".to_string())
                .and_then(|path| self.expand(path))
                .and_then(|path| read(&Path::new(path.trim()).join(filename)));
            match result { Ok(data) => return Ok(data), Err(error) => failure = error }
        }
        Err(format!("OpenColorIO LUT {name:?}: {failure}"))
    }

    fn expand(&self, input: &str) -> Result<String> {
        let mut input = input;
        let mut output = String::with_capacity(input.len());
        while let Some(index) = input.find('$') {
            output.push_str(&input[..index]);
            input = &input[index + 1..];
            let (name, remaining) = if let Some(braced) = input.strip_prefix('{') {
                braced.split_once('}').ok_or("unterminated OCIO context variable")?
            } else {
                let len = input.bytes().take_while(|b| b.is_ascii_alphanumeric() || *b == b'_').count();
                input.split_at(len)
            };
            let variable = std::env::var(name).ok().or_else(|| self.environment.get(name).cloned())
                .ok_or_else(|| format!("undefined OCIO context variable {name:?}"))?;
            output.push_str(&variable);
            input = remaining;
        }
        output.push_str(input);
        Ok(output)
    }
}

fn glob(pattern: &str, value: &str) -> bool {
    let (pattern, value) = (pattern.as_bytes(), value.as_bytes());
    let (mut p, mut v, mut star, mut retry) = (0, 0, None, 0);
    while v < value.len() {
        if pattern.get(p) == Some(&b'*') { star = Some(p); p += 1; retry = v; }
        else if pattern.get(p).is_some_and(|&b| b == b'?' || b.eq_ignore_ascii_case(&value[v])) { p += 1; v += 1; }
        else if let Some(s) = star { retry += 1; v = retry; p = s + 1; }
        else { return false; }
    }
    pattern[p..].iter().all(|&b| b == b'*')
}

fn named_nodes(root: &Yaml, key: &str) -> Result<HashMap<String, Yaml>> {
    let mut result = HashMap::new();
    for node in seq(root, key) {
        let name = required(node, "name")?;
        if result.insert(name.to_owned(), node.clone()).is_some() { return Err(format!("duplicate {key} entry {name:?}")); }
    }
    Ok(result)
}

/// OCIO writes verbatim tags (`!<Name>`), which `serde_yaml_ng` drops. Rewrite
/// them as local tags (`!Name`) so transforms keep their type.
fn local_tags(text: &str) -> String {
    let mut out = String::with_capacity(text.len());
    let mut rest = text;
    while let Some(start) = rest.find("!<") {
        let (head, tail) = rest.split_at(start);
        out.push_str(head);
        out.push('!');
        let tail = &tail[2..];
        match tail.find(|c: char| !c.is_ascii_alphanumeric()) {
            Some(end) if tail[end..].starts_with('>') => {
                out.push_str(&tail[..end]);
                rest = &tail[end + 1..];
            }
            _ => {
                out.push('<');
                rest = tail;
            }
        }
    }
    out.push_str(rest);
    out
}

fn display_space<'a>(display: &'a str, view: &'a View) -> &'a str {
    if view.space == "<USE_DISPLAY_NAME>" { display } else { &view.space }
}

fn untag(node: &Yaml) -> &Yaml { if let Yaml::Tagged(tag) = node { &tag.value } else { node } }
fn prop<'a>(node: &'a Yaml, key: &str) -> Option<&'a Yaml> { untag(node).get(key) }
fn text<'a>(node: &'a Yaml, key: &str) -> Option<&'a str> { prop(node, key).and_then(Yaml::as_str) }
fn required<'a>(node: &'a Yaml, key: &str) -> Result<&'a str> { text(node, key).filter(|name| !name.is_empty()).ok_or_else(|| format!("OCIO entry has no {key}")) }
fn seq<'a>(node: &'a Yaml, key: &str) -> &'a [Yaml] { prop(node, key).and_then(Yaml::as_sequence).map_or(&[], Vec::as_slice) }
fn strings(node: &Yaml, key: &str) -> Vec<String> { seq(node, key).iter().filter_map(Yaml::as_str).map(str::to_owned).collect() }
fn map<'a>(node: &'a Yaml, key: &str) -> impl Iterator<Item = (&'a Yaml, &'a Yaml)> { prop(node, key).and_then(Yaml::as_mapping).into_iter().flatten() }

struct Compiler<'a> {
    config: &'a Config,
    ops: Vec<Op>,
    depth: u32,
    resolve: &'a dyn Fn(&Path) -> Result<PathBuf>,
}

impl<'a> Compiler<'a> {
    fn transform(&mut self, yaml: &Yaml, invert: bool) -> Result<()> {
        if self.depth == 64 { return Err("recursive OpenColorIO transform".into()); }
        self.depth += 1;
        let result = self.transform_inner(yaml, invert);
        self.depth -= 1;
        result
    }

    fn transform_inner(&mut self, yaml: &Yaml, invert: bool) -> Result<()> {
        let Yaml::Tagged(tag) = yaml else { return Err("OCIO transform has no type tag".into()); };
        let tag_name = tag.tag.to_string();
        let kind = tag_name.trim_matches(['!', '<', '>']);
        let fields = &tag.value;
        let invert = invert ^ (text(fields, "direction") == Some("inverse"));
        match kind {
            "GroupTransform" => {
                let children = seq(fields, "children");
                for index in 0..children.len() {
                    self.transform(&children[if invert { children.len() - index - 1 } else { index }], invert)?;
                }
            }
            "ColorSpaceTransform" => self.convert(required(fields, "src")?, required(fields, "dst")?, invert)?,
            "LookTransform" => self.look_transform(required(fields, "src")?, required(fields, "dst")?, text(fields, "looks").unwrap_or(""), invert)?,
            "DisplayViewTransform" => self.display(required(fields, "src")?, required(fields, "display")?, required(fields, "view")?,
                (prop(fields, "looks_bypass").and_then(Yaml::as_bool) == Some(true)).then_some(""), invert)?,
            "FileTransform" => {
                let name = self.config.expand(required(fields, "src")?)?;
                let data = self.config.resource(&name, self.resolve)?;
                self.ops.extend(lut::parse(&name, &data, text(fields, "interpolation").unwrap_or("default"), invert)?);
            }
            "BuiltinTransform" => self.ops.extend(lut::builtin(required(fields, "style")?, invert)?),
            _ => self.ops.extend(transform::primitive(kind, fields, invert)?),
        }
        Ok(())
    }

    fn space_direction(&mut self, space: &'a Space, forward: bool) -> Result<()> {
        let keys = match space.reference {
            Reference::Scene => [["to_scene_reference", "to_reference"], ["from_scene_reference", "from_reference"]],
            Reference::Display => [["to_display_reference", "to_reference"], ["from_display_reference", "from_reference"]],
        };
        let part = |side: usize| keys[side].iter().find_map(|key| prop(&space.node, key));
        let side = usize::from(!forward);
        if let Some(transform) = part(side) { self.transform(transform, false)?; }
        else if let Some(transform) = part(1 - side) { self.transform(transform, true)?; }
        Ok(())
    }

    fn bridge(&mut self, view: &'a Yaml, reference: Reference, invert: bool) -> Result<()> {
        let k = match reference { Reference::Scene => "scene", Reference::Display => "display" };
        let forward = if invert { "to" } else { "from" };
        let inverse = if invert { "from" } else { "to" };
        if let Some(transform) = prop(view, &format!("{forward}_{k}_reference")) { self.transform(transform, false) }
        else if let Some(transform) = prop(view, &format!("{inverse}_{k}_reference")) { self.transform(transform, true) }
        else { Err(format!("OCIO view transform {:?} has no {k} reference transform", text(view, "name").unwrap_or(""))) }
    }

    fn convert(&mut self, from: &str, to: &str, invert: bool) -> Result<()> {
        let (from, to) = if invert { (to, from) } else { (from, to) };
        let config = self.config;
        if let Some(named) = config.named.get(from) {
            let transform = prop(named, "inverse_transform").or_else(|| prop(named, "transform")).ok_or("missing OCIO named transform")?;
            return self.transform(transform, prop(named, "inverse_transform").is_none());
        } else if let Some(named) = config.named.get(to) {
            let transform = prop(named, "transform").or_else(|| prop(named, "inverse_transform")).ok_or("missing OCIO named transform")?;
            return self.transform(transform, prop(named, "transform").is_none());
        }
        let (from, to) = (config.space(from)?, config.space(to)?);
        if std::ptr::eq(from, to) || data(from) || data(to) { return Ok(()); }
        if let Some(group) = text(&from.node, "equalitygroup").filter(|s| !s.is_empty())
            && text(&to.node, "equalitygroup") == Some(group) { return Ok(()); }
        self.space_direction(from, true)?;
        if from.reference != to.reference {
            let view = config.view_transforms.get(&config.default_view_transform)
                .ok_or("OCIO conversion crosses reference spaces without a default view transform")?;
            self.bridge(view, Reference::Scene, from.reference == Reference::Display)?;
        }
        self.space_direction(to, false)
    }

    fn looks(&self, expression: &str) -> Result<Vec<(&'a Yaml, bool)>> {
        if expression.is_empty() || expression == "None" { return Ok(Vec::new()); }
        for option in expression.split('|') {
            let mut chosen = Vec::new();
            for item in option.split(',').map(str::trim).filter(|item| !item.is_empty()) {
                let invert = item.starts_with('-');
                let Some(look) = self.config.looks.get(item.trim_start_matches(['+', '-'])) else { break; };
                chosen.push((look, invert));
            }
            if chosen.len() == option.split(',').filter(|s| !s.trim().is_empty()).count() { return Ok(chosen); }
        }
        Err(format!("unknown OpenColorIO look expression {expression:?}"))
    }

    fn append_looks(&mut self, mut source: &'a str, looks: &[(&'a Yaml, bool)]) -> Result<&'a str> {
        for &(look, backwards) in looks {
            let process = required(look, "process_space")?;
            self.convert(source, process, false)?;
            let (primary, secondary) = if backwards { ("inverse_transform", "transform") } else { ("transform", "inverse_transform") };
            if let Some(transform) = prop(look, primary) { self.transform(transform, false)?; }
            else if let Some(transform) = prop(look, secondary) { self.transform(transform, true)?; }
            source = process;
        }
        Ok(source)
    }

    fn look_transform(&mut self, source: &str, dest: &str, looks: &str, invert: bool) -> Result<()> {
        let (source, dest) = if invert { (dest, source) } else { (source, dest) };
        let mut looks = self.looks(looks)?;
        if invert { looks.reverse(); for (_, inverse) in &mut looks { *inverse = !*inverse; } }
        let source = required(&self.config.space(source)?.node, "name")?;
        let end = self.append_looks(source, &looks)?;
        self.convert(end, dest, false)
    }

    fn display(&mut self, source: &str, display: &str, view: &str, look: Option<&str>, invert: bool) -> Result<()> {
        let config = self.config;
        let display = if display.is_empty() { config.display_order.first().map(String::as_str).ok_or("OCIO profile has no display")? } else { display };
        let views = config.displays.get(display).ok_or_else(|| format!("unknown OpenColorIO display {display:?}"))?;
        let view = if view.is_empty() {
            config.view_order.iter().find_map(|name| views.iter().find(|view| &view.name == name)).or_else(|| views.first())
        } else { views.iter().find(|entry| entry.name == view) }.ok_or_else(|| format!("unknown OpenColorIO view {view:?} on {display:?}"))?;
        let source = required(&config.space(source)?.node, "name")?;
        let to = config.space(display_space(display, view))?;
        let looks = self.looks(look.unwrap_or(&view.looks))?;
        if invert {
            let emitted = looks.last().map(|(look, _)| required(look, "process_space")).transpose()?.unwrap_or(source);
            self.display_stage(emitted, to, view, true)?;
            let looks: Vec<_> = looks.into_iter().rev().map(|(node, inverse)| (node, !inverse)).collect();
            let end = self.append_looks(emitted, &looks)?;
            self.convert(end, source, false)?;
        } else {
            let end = self.append_looks(source, &looks)?;
            if data(to) && !looks.is_empty() { self.convert(end, source, false)?; }
            self.display_stage(end, to, view, false)?;
        }
        Ok(())
    }

    fn display_stage(&mut self, source: &str, to: &'a Space, view: &View, invert: bool) -> Result<()> {
        let from = self.config.space(source)?;
        if data(from) || data(to) { return Ok(()); }
        if view.transform.is_empty() {
            return self.convert(source, required(&to.node, "name")?, invert);
        }
        let transform = self.config.view_transforms.get(&view.transform).ok_or_else(|| format!("unknown OCIO view transform {:?}", view.transform))?;
        if invert { self.space_direction(to, true)?; }
        else { self.space_direction(from, true)?; }
        self.bridge(transform, if prop(transform, "from_display_reference").is_some() || prop(transform, "to_display_reference").is_some() {
            Reference::Display
        } else { Reference::Scene }, invert)?;
        if invert { self.space_direction(from, false) } else { self.space_direction(to, false) }
    }
}

fn data(space: &Space) -> bool { prop(&space.node, "isdata").and_then(Yaml::as_bool).unwrap_or(false) }
