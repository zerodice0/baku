//! Session-owned preferences; scene undo and file replacement must not touch them.
use super::{NativeEngine, Result, ShimError, reset};
use ba_blend::{Blend, preferences::UserPreferences};
use serde_json::Value;
use std::{fs, io::Write, path::{Path, PathBuf}, sync::LazyLock};

#[derive(Default)]
pub(super) struct PreferenceState {
    user: Option<UserPreferences>,
    dirty: bool,
    seeded: bool,
    revision: u64,
    interface: PreferencesInterface,
    translation: Translation,
}

#[derive(Default)]
struct Translation {
    revision:u64,
    locale:String,
    messages:serde_json::Map<String,Value>,
}

const LOCALES:&[(i64,&str)]=&[
    (0,"DEFAULT"),(45,"ab"),(21,"ar_EG"),(25,"az"),(42,"eu_EU"),(52,"be"),(22,"bg_BG"),
    (10,"ca_AD"),(13,"zh_HANS"),(14,"zh_HANT"),(16,"hr"),(11,"cs_CZ"),(53,"da"),(3,"nl_NL"),
    (57,"en_GB"),(1,"en_US"),(35,"eo"),(6,"fi_FI"),(8,"fr_FR"),(48,"ka"),(5,"de_DE"),(23,"el_GR"),
    (33,"he_IL"),(40,"hi_IN"),(31,"hu_HU"),(27,"id_ID"),(4,"it_IT"),(2,"ja_JP"),(24,"ko_KR"),
    (29,"ky_KG"),(56,"lt"),(58,"ml"),(59,"nb"),(26,"fa_IR"),(19,"pl_PL"),(32,"pt_BR"),(12,"pt_PT"),
    (20,"ro_RO"),(15,"ru_RU"),(17,"sr_RS"),(28,"sr_RS@latin"),(47,"sk_SK"),(54,"sl"),(9,"es"),
    (51,"sw"),(7,"sv_SE"),(49,"ta"),(46,"th_TH"),(30,"tr_TR"),(18,"uk_UA"),(55,"ur"),(41,"vi_VN"),
];

impl NativeEngine {
    pub fn user_language(&self)->Result<&'static str> {
        let id=self.with_user_preferences(|u|Ok(u.int(u.root(),"language").unwrap_or(1)))?;
        Ok(LOCALES.iter().find_map(|&(i,name)|(i==id).then_some(name)).unwrap_or("en_US"))
    }

    pub fn set_user_language(&mut self,locale:&str)->Result<()> {
        let id=LOCALES.iter().find_map(|&(i,name)|(name==locale).then_some(i))
            .ok_or_else(||ShimError::value("unknown interface language"))?;
        self.edit_user_preference(|u|Ok(u.set_int(u.root(),"language",id)?))
    }

    pub fn translation_revision(&self)->u64 {
        self.preferences.lock().unwrap_or_else(|e|e.into_inner()).translation.revision
    }

    pub fn translation_snapshot(&self)->Value {
        let prefs=self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        let catalog=&prefs.translation;
        serde_json::json!({"revision":catalog.revision,"locale":catalog.locale,"messages":catalog.messages})
    }

    pub fn set_translation_catalog(&self,locale:String,messages:serde_json::Map<String,Value>) {
        let mut prefs=self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        prefs.translation=Translation {revision:prefs.translation.revision.wrapping_add(1),locale,messages};
    }
}

/// Transient Preferences and extension-browser state. Unlike UserDef, this is not serialized.
#[derive(Default)]
pub struct PreferencesInterface {
    pub marks: std::collections::BTreeSet<(usize, String)>,
    pub expanded: std::collections::BTreeSet<(usize, String)>,
    pub locks: Vec<PathBuf>,
    pub status: Vec<String>,
    pub errors: Vec<String>,
    pub active_operation: bool,
    pub extension_search: String,
    pub addon_search: String,
    pub extension_type: String,
    pub installed_only: Option<bool>,
    pub disabled_tags: std::collections::BTreeMap<String, std::collections::BTreeSet<String>>,
    pub disable_tag_filter: bool,
    pub focused_filter: Option<u64>,
    pub search_filters: std::collections::BTreeMap<u64, String>,
    pub expanded_addons: std::collections::BTreeSet<String>,
}

fn config_file() -> PathBuf { ba_protocol::platform::config_dir().join("userpref.blend") }

fn template_component(name: &str) -> Result<&str> {
    if name.is_empty() || name == "." || name == ".." || name.contains(['/', '\\', ':', '\0']) {
        return Err(ShimError::value("invalid application template name"));
    }
    Ok(name)
}

fn template_config(name: &str) -> Result<PathBuf> {
    Ok(ba_protocol::platform::config_dir().join(template_component(name)?))
}

fn env_path(key: &str) -> Option<PathBuf> {
    std::env::var_os(key).filter(|path| !path.is_empty()).map(PathBuf::from)
}

fn template_install(name: &str) -> Result<Option<PathBuf>> {
    let name = template_component(name)?;
    let user = env_path("BLENDER_USER_SCRIPTS")
        .or_else(|| env_path("BLENDER_USER_RESOURCES").map(|p| p.join("scripts")));
    let system = env_path("BLENDER_SYSTEM_SCRIPTS")
        .or_else(|| env_path("BLENDER_SYSTEM_RESOURCES").map(|p| p.join("scripts")));
    let user = user.into_iter().chain(std::iter::once(ba_protocol::platform::config_dir().join("scripts")));
    let system = system.into_iter().chain(if cfg!(target_os="linux") {
        Some(PathBuf::from("/usr/share/blender/5.3/scripts"))
    } else { None });
    Ok(user.map(|p| p.join("startup/bl_app_templates_user").join(name))
        .chain(system.map(|p| p.join("startup/bl_app_templates_system").join(name)))
        .find(|p| p.is_dir()))
}

fn read_template(name: &str, defaults_only: bool) -> Result<UserPreferences> {
    if !defaults_only && let Some(saved) = read_config(&template_config(name)?.join("userpref.blend"))? {
        return Ok(saved);
    }
    if let Some(dir) = template_install(name)? && let Some(user) = read_config(&dir.join("userpref.blend"))? {
        return Ok(user);
    }
    factory()
}

fn write_config(path: &Path, user: &UserPreferences) -> Result<()> {
    let bytes = user.encode()?;
    let parent = path.parent().ok_or_else(|| ShimError::invalid("configuration directory is missing"))?;
    fs::create_dir_all(parent)?;
    let mut output = tempfile::NamedTempFile::new_in(parent)?;
    output.write_all(&bytes)?;
    output.as_file().sync_all()?;
    output.persist(path).map_err(|e|e.error)?;
    Ok(())
}

fn read_config(path: &Path) -> Result<Option<UserPreferences>> {
    match fs::symlink_metadata(path) {
        Ok(meta) if meta.is_file() => Ok(Some(UserPreferences::read(fs::read(path)?)?)),
        Ok(_) => Err(ShimError::invalid("Baku userpref.blend must be a regular file")),
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => Ok(None),
        Err(error) => Err(error.into()),
    }
}

// Scalar and aggregate defaults are transcribed from Blender 5.3's DNA_userdef_types.h
// and release/datafiles/userdef/userdef_default_theme.c, using the serialized SDNA names.
static FACTORY: LazyLock<Result<UserPreferences>> = LazyLock::new(build_factory);
static DEFAULTS: LazyLock<Value> = LazyLock::new(||serde_json::from_str(include_str!("preferences_defaults.json")).expect("generated Blender preferences"));
fn factory() -> Result<UserPreferences> { (*FACTORY).clone() }

fn build_factory() -> Result<UserPreferences> {
    let blend = Blend::parse(reset::DEFAULT_DOCUMENT)?;
    let mut user = UserPreferences::new(&blend)?;
    let root = user.root();
    let defaults = &*DEFAULTS;
    let theme = user.add("bTheme")?;
    user.push(root,"themes",theme)?;
    for (addr, fields) in [(root,&defaults["user"]),(theme,&defaults["theme"])] {
        for (path, v) in fields.as_object().unwrap() { set_factory_value(&mut user,addr,path,v)?; }
    }
    // KEYING_FLAG_XYZ2RGB | AUTOKEY_FLAG_INSERTNEEDED | AUTOKEY_FLAG_INSERTAVAILABLE.
    user.set_int(root, "keying_flag", (1 << 3) | (1 << 1) | (1 << 0))?;
    let style = user.add("uiStyle")?;
    user.push(root,"uistyles",style)?;
    default_style(&mut user,style)?;
    for name in ["io_anim_bvh","io_curve_svg","io_mesh_uv_layout","io_scene_fbx","io_scene_gltf2","cycles","pose_library","bl_pkg"] {
        let addon = user.add("bAddon")?;
        user.set_text(addon,"module",name)?;
        user.push(root,"addons",addon)?;
    }
    for (name,module,source,url,flag) in [
        ("extensions.blender.org","blender_org",0,"https://extensions.blender.org/api/v1/extensions/",26),
        ("User Default","user_default",0,"",0), ("System","system",1,"",0),
    ] {
        let repo = user.add("bUserExtensionRepo")?;
        user.set_text(repo,"name",name)?;
        user.set_text(repo,"module",module)?;
        user.set_text(repo,"remote_url",url)?;
        user.set_int(repo,"flag",flag)?;
        user.set_int(repo,"source",source)?;
        user.push(root,"extension_repos",repo)?;
    }
    Ok(user)
}

fn default_style(user: &mut UserPreferences, style: u64) -> Result<()> {
    user.set_text(style,"name","Default Style")?;
    for (prefix,size,shadow) in [("paneltitle",12.,3),("grouplabel",12.,3),("widget",11.,1),("tooltip",11.,1)] {
        user.set_float(style,&format!("{prefix}.points"),size)?;
        user.set_float(style,&format!("{prefix}.shadowalpha"),0.5)?;
        user.set_float(style,&format!("{prefix}.shadowcolor"),0.)?;
        for (path,v) in [("character_weight",400),("shadow",shadow),("shadx",0),("shady",-1)] {
            user.set_int(style,&format!("{prefix}.{path}"),v)?;
        }
    }
    user.set_float(style,"panelzoom",1.)?;
    for (k,v) in [("columnspace",8),("templatespace",5),("boxspace",5),("buttonspacex",8),("buttonspacey",2),("panelspace",8),("panelouter",4)] {
        user.set_int(style,k,v)?;
    }
    Ok(())
}

fn set_factory_value(user: &mut UserPreferences, addr: u64, path: &str, value: &Value) -> Result<()> {
    let Some(ty) = user.field_type(addr,path) else { return Ok(()); };
    if let Some(text) = value.as_str() { user.set_text(addr,path,text)?; }
    else if let Some(items) = value.as_array() {
        if items.iter().any(|v| !v.is_number()) { return Ok(()); }
        if ty == "float" {
            let dest = user.field_mut(addr,path)?;
            for (x,slot) in items.iter().zip(dest.chunks_exact_mut(4)) { slot.copy_from_slice(&(x.as_f64().unwrap() as f32).to_le_bytes()); }
        } else {
            let dest = user.field_mut(addr,path)?;
            for (x,slot) in items.iter().zip(dest.iter_mut()) { *slot=x.as_i64().unwrap_or(0) as u8; }
        }
    } else if ty == "float" { user.set_float(addr,path,value.as_f64().unwrap_or(0.) as f32)?; }
    else { user.set_int(addr,path,value.as_i64().or_else(||value.as_u64().map(|n|n as i64)).unwrap_or(0))?; }
    Ok(())
}

impl PreferenceState {
    fn user(&mut self) -> Result<&mut UserPreferences> {
        if self.user.is_none() {
            let mut user = match read_config(&config_file())? { Some(user)=>user, None=>factory()? };
            if let Some(name) = user.text(user.root(),"app_template").filter(|s| !s.is_empty()) {
                let fields = read_template(name, false)?;
                user.apply_app_template(&fields)?;
            }
            self.user = Some(user);
        }
        Ok(self.user.as_mut().unwrap())
    }
}

impl NativeEngine {
    pub fn preferences_revision(&self)->u64 {
        self.preferences.lock().unwrap_or_else(|error|error.into_inner()).revision
    }

    pub fn preferences_interface<T>(&self, edit: impl FnOnce(&mut PreferencesInterface) -> T) -> T {
        edit(&mut self.preferences.lock().unwrap_or_else(|e| e.into_inner()).interface)
    }

    pub fn with_user_preferences<T>(&self, inspect: impl FnOnce(&UserPreferences) -> Result<T>) -> Result<T> {
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        inspect(state.user()?)
    }

    pub fn edit_user_preferences<T>(&self, edit: impl FnOnce(&mut UserPreferences) -> Result<T>) -> Result<T> {
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        // Preference collections are small; do not publish a partial list on error.
        let mut next = state.user()?.clone();
        let result = edit(&mut next)?;
        state.user = Some(next);
        state.dirty = true;
        state.revision+=1;
        Ok(result)
    }

    pub fn edit_user_preference<T>(&self, edit: impl FnOnce(&mut UserPreferences) -> Result<T>) -> Result<T> {
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        let result = edit(state.user()?)?;
        state.dirty = true;
        state.revision+=1;
        Ok(result)
    }

    pub fn set_user_preferences_dirty(&self, dirty: bool) {
        let mut state=self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        if state.dirty!=dirty {state.dirty=dirty;state.revision+=1;}
    }

    pub fn user_preferences_dirty(&self) -> bool {
        self.preferences.lock().unwrap_or_else(|e|e.into_inner()).dirty
    }

    pub fn reset_user_theme(&self) -> Result<()> {
        self.edit_user_preferences(|u| {
            let root = u.root();
            let existing = u.list(root,"themes").next();
            let theme = match existing {
                Some(theme) => theme,
                None => { let theme = u.add("bTheme")?; u.push(root,"themes",theme)?; theme }
            };
            for (path,value) in DEFAULTS["theme"].as_object().unwrap() { set_factory_value(u,theme,path,value)?; }
            u.set_text(theme,"filepath","")?;
            u.set_int(theme,"tv3d.background_type",0)?;
            let style = u.list(root,"uistyles").next();
            let style = match style {
                Some(style) => style,
                None => { let style = u.add("uiStyle")?; u.push(root,"uistyles",style)?; style }
            };
            default_style(u,style)
        })
    }

    pub fn load_user_preferences(&self, reset: bool) -> Result<()> {
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        let current = state.user()?;
        let section = current.int(current.root(),"space_data.section_active").unwrap_or(0);
        let mut user = if reset { factory()? } else { match read_config(&config_file())? { Some(user)=>user, None=>factory()? } };
        if reset {
            user.set_text(user.root(),"app_template",current.text(current.root(),"app_template").unwrap_or(""))?;
        }
        if let Some(name) = user.text(user.root(),"app_template").filter(|s| !s.is_empty()) {
            let fields = read_template(name, reset)?;
            user.apply_app_template(&fields)?;
        }
        user.set_int(user.root(),"space_data.section_active",section)?;
        state.user = Some(user);
        state.dirty = reset;
        state.revision+=1;
        Ok(())
    }

    pub fn app_template_startup_path(&self, name: &str) -> Result<PathBuf> {
        Ok(template_config(name)?.join("startup.blend"))
    }

    pub fn app_template_startup(&self, name: &str, defaults_only: bool) -> Result<Option<PathBuf>> {
        if !defaults_only {
            let path = self.app_template_startup_path(name)?;
            if path.is_file() { return Ok(Some(path)); }
        }
        if super::startup::packed(name, false).is_some() {
            return Ok(None);
        }
        Ok(template_install(name)?.map(|p| p.join("startup.blend")).filter(|p| p.is_file()))
    }

    pub fn switch_app_template(&self, name: &str, factory: bool, reset_general: bool) -> Result<()> {
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        let user = state.user()?;
        let section = user.int(user.root(),"space_data.section_active").unwrap_or(0);
        let previous = user.text(user.root(),"app_template").unwrap_or("");
        if !factory && previous == name { return Ok(()); }
        let mut next = if reset_general { (*FACTORY).clone()? } else { user.clone() };
        if !name.is_empty() {
            let fields = read_template(name, factory)?;
            next.apply_app_template(&fields)?;
        } else if !previous.is_empty() {
            let general = if factory { None } else { read_config(&config_file())? };
            match general {
                Some(user) => next.apply_app_template(&user)?,
                None => next.apply_app_template(FACTORY.as_ref().map_err(Clone::clone)?)?,
            }
        }
        next.set_text(next.root(),"app_template",name)?;
        next.set_int(next.root(),"space_data.section_active",section)?;
        state.user = Some(next);
        state.dirty |= factory;
        state.revision+=1;
        Ok(())
    }

    pub fn save_user_preferences(&self) -> Result<PathBuf> {
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        let path = config_file();
        let user = state.user()?;
        if let Some(name) = user.text(user.root(),"app_template").filter(|s| !s.is_empty()) {
            let regular = match read_config(&path)? { Some(user) => user, None => factory()? };
            let mut next = user.clone();
            next.apply_app_template(&regular)?;
            write_config(&template_config(name)?.join("userpref.blend"),user)?;
            write_config(&path,&next)?;
        } else {
            write_config(&path,user)?;
        }
        if state.dirty {state.dirty=false;state.revision+=1;}
        Ok(path)
    }

    pub fn swap_preference_state(&mut self, other: &mut Self) {
        std::mem::swap(&mut self.preferences, &mut other.preferences);
    }

    /// Import legacy Baku config entries once into the same USER list used by RNA.
    pub fn seed_user_asset_libraries(&self, libraries: &[ba_protocol::config::AssetLibraryPreference]) -> Result<()> {
        if libraries.is_empty() { return Ok(()); }
        let mut state = self.preferences.lock().unwrap_or_else(|e|e.into_inner());
        if state.seeded { return Ok(()); }
        let mut user = state.user()?.clone();
        let root = user.root();
        for library in libraries {
            if user.list(root,"asset_libraries").any(|addr|user.text(addr,"name")==Some(library.name.as_str())) { continue; }
            let addr = user.add("bUserAssetLibrary")?;
            let path = library.directory.to_str().ok_or_else(||ShimError::value("asset library path is not UTF-8"))?;
            user.set_text(addr,"name",&library.name)?;
            user.set_text(addr,"dirpath",path)?;
            user.set_text(addr,"resolved_dirpath",path)?;
            user.set_int(addr,"flag",1)?;
            user.set_int(addr,"import_method",3)?;
            let uuid = user.field_mut(addr,"uuid")?;
            getrandom::fill(uuid).map_err(|e|ShimError::invalid(e.to_string()))?;
            let [_,_,_,_,_,_,_,version,variant,..] = uuid else { return Err(ShimError::invalid("invalid asset library UUID schema")); };
            *version = (*version&15)|64;
            *variant = (*variant&63)|128;
            user.push(root,"asset_libraries",addr)?;
        }
        state.user=Some(user);
        state.seeded=true;
        state.revision+=1;
        Ok(())
    }

    pub fn user_asset_library_path(&self, name: &str) -> Result<Option<PathBuf>> {
        if let Some(project) = self.blender_project()
            && let Some(library) = project.list("asset_libraries").iter().find(|l|l.get("name").and_then(super::ProjectValue::as_str)==Some(name))
        {
            if !project.asset_library_enabled(library) {return Ok(None);}
            return library.get("path").and_then(super::ProjectValue::as_str)
                .map(|path|project.resolve_path_template(path).map(|path|project.root.join(path))).transpose();
        }
        self.with_user_preferences(|u| {
            Ok(u.list(u.root(),"asset_libraries").find(|&a|u.text(a,"name")==Some(name) && u.int(a,"flag").unwrap_or(0)&2==0)
                .and_then(|a|u.text(a,"dirpath")).filter(|p|!p.is_empty()).map(PathBuf::from))
        })
    }

    pub fn user_asset_libraries(&self) -> Result<Vec<(String, String)>> {
        self.with_user_preferences(|u| Ok(u.list(u.root(),"asset_libraries").filter(|&a|u.int(a,"flag").unwrap_or(0)&2==0)
            .filter_map(|a|Some((u.text(a,"name")?.to_owned(),u.text(a,"dirpath")?.to_owned()))).collect()))
    }

    pub fn user_addon_string(&self, module: &str, key: &str) -> Result<Option<String>> {
        self.with_user_preferences(|u| {
            let Some(addon) = u.list(u.root(),"addons").find(|&a|u.text(a,"module")==Some(module)) else { return Ok(None); };
            let root = u.int(addon,"prop").unwrap_or(0) as u64;
            Ok(u.list(root,"data.group").find(|&a|u.text(a,"name")==Some(key))
                .and_then(|a|u.text_pointer(a,"data.pointer")).map(str::to_owned))
        })
    }

    pub fn user_addon_bool(&self, module: &str, key: &str) -> Result<Option<bool>> {
        self.with_user_preferences(|u| {
            let Some(addon) = u.list(u.root(),"addons").find(|&a|u.text(a,"module")==Some(module)) else { return Ok(None); };
            let root = u.int(addon,"prop").unwrap_or(0) as u64;
            Ok(Some(u.list(root,"data.group").find(|&a|u.text(a,"name")==Some(key))
                .and_then(|a|u.int(a,"data.val")).is_some_and(|v|v!=0)))
        })
    }

    #[cfg(test)]
    fn with_factory_preferences(&self) {
        self.preferences.lock().unwrap().user = Some(factory().unwrap());
    }

    pub fn set_user_addon_bool(&self, module: &str, key: &str, value: bool) -> Result<()> {
        self.edit_user_preferences(|u| {
            let addon = u.list(u.root(),"addons").find(|&a|u.text(a,"module")==Some(module)).ok_or_else(||ShimError::missing(module))?;
            let mut root = u.int(addon,"prop").unwrap_or(0) as u64;
            if root == 0 {
                root = u.add("IDProperty")?;
                u.set_int(root,"type",6)?;
                u.set_int(addon,"prop",root as i64)?;
            }
            let old = u.list(root,"data.group").find(|&a|u.text(a,"name")==Some(key));
            let field = if let Some(old) = old { old } else {
                let field = u.add("IDProperty")?;
                u.set_text(field,"name",key)?;
                u.set_int(field,"type",10)?;
                u.push(root,"data.group",field)?;
                let count = u.int(root,"len").unwrap_or(0)+1;
                u.set_int(root,"len",count)?;
                field
            };
            if !matches!(u.int(field,"type"),Some(1 | 10)) { return Err(ShimError::rna_type("add-on property is not a boolean")); }
            u.set_int(field,"data.val",i64::from(value))?;
            Ok(())
        })
    }

    pub fn editor_node_margin(&self) -> Result<f32> {
        self.with_user_preferences(|u| Ok(u.int(u.root(),"node_margin").unwrap_or(40).max(0) as f32))
    }

    pub fn editor_node_auto_offset(&self) -> Result<bool> {
        self.with_user_preferences(|u| Ok(u.int(u.root(),"uiflag").unwrap_or(1<<12) & (1<<12) != 0))
    }

    /// The render cache folder and the temporary folder it falls back to.
    pub fn editor_render_cache(&self) -> Result<(String, String)> {
        self.with_user_preferences(|u| {
            let text = |name| u.text(u.root(),name).unwrap_or_default().to_owned();
            Ok((text("render_cachedir"),text("tempdir")))
        })
    }

    /// Name, folder and import method of each local asset library.
    pub fn editor_asset_libraries(&self) -> Result<Vec<(String, PathBuf, i64)>> {
        let mut libraries: Vec<_> = self.with_user_preferences(|u| Ok(u.list(u.root(),"asset_libraries").filter_map(|a| {
            let (name,path) = (u.text(a,"name")?,u.text(a,"dirpath")?);
            (!name.is_empty() && !path.is_empty() && u.int(a,"flag").unwrap_or(0)&2==0)
                .then(|| (name.to_owned(),PathBuf::from(path),u.int(a,"import_method").unwrap_or(0)))
        }).collect()))?;
        if let Some(project)=self.blender_project() {
            use super::ProjectValue as Value;
            for entry in project.list("asset_libraries") {
                if !project.asset_library_enabled(entry) { continue; }
                let get=|key|entry.get(key).and_then(Value::as_str).filter(|s|!s.is_empty());
                let (Some(name),Some(path))=(get("name"),get("path")) else {continue;};
                let method=match get("import_method") {Some("LINK")=>0,Some("APPEND")=>1,Some("APPEND_REUSE")=>2,_=>3};
                let path=project.root.join(project.resolve_path_template(path)?);
                libraries.push((name.to_owned(),path,method));
            }
        }
        Ok(libraries)
    }

    pub fn gltf_settings_node_ui(&self) -> Result<bool> {
        Ok(self.user_addon_bool("io_scene_gltf2","settings_node_ui")?.unwrap_or(false))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_files_factory_preferences_enable_only_available_auto_keys() {
        let user = factory().unwrap();
        let root = user.root();
        let stored = user.int(root, "keying_flag").unwrap();
        assert_eq!(stored & 0b11, 0b11);
        assert_eq!(stored & (1 << 11), 0);
        let reopened = UserPreferences::read(user.encode().unwrap()).unwrap();
        assert_eq!(reopened.int(reopened.root(), "keying_flag"), Some(stored));
    }

    #[test]
    fn userdef_roundtrip_keeps_addon_properties_without_scene_ids() {
        let mut engine = NativeEngine::from_bytes(reset::DEFAULT_DOCUMENT).unwrap();
        engine.with_factory_preferences();
        engine.set_user_addon_bool("io_scene_gltf2","settings_node_ui",true).unwrap();
        engine.file_reset(320,180,1,24).unwrap();
        let encoded = engine.with_user_preferences(|u|Ok(u.encode()?)).unwrap();
        let reopened = UserPreferences::read(encoded).unwrap();
        let addon = reopened.list(reopened.root(),"addons")
            .find(|&a| reopened.text(a,"module")==Some("io_scene_gltf2")).unwrap();
        let props = reopened.int(addon,"prop").unwrap() as u64;
        let value = reopened.list(props,"data.group")
            .find(|&id|reopened.text(id,"name")==Some("settings_node_ui")).unwrap();
        assert_eq!(reopened.int(value,"data.val"),Some(1));
    }
}
