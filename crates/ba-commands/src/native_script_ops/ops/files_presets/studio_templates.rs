use std::{io::{Cursor, Read}, path::PathBuf, sync::LazyLock};

const ROOT: &str = "builtin:/scripts";
const APP_TEMPLATE_DIR: &str = "startup/bl_app_templates_system";
static TEXT: LazyLock<zip::ZipArchive<Cursor<&'static [u8]>>> = LazyLock::new(|| {
    zip::ZipArchive::new(Cursor::new(&include_bytes!("studio_templates.zip")[..]))
        .expect("generated Blender text templates")
});

/// Only the known bundled files are visible to a menu. A trailing slash marks a directory.
pub(in crate::native_script_ops) fn folder(dir: &str) -> Option<(PathBuf, Vec<String>)> {
    let files = if dir == APP_TEMPLATE_DIR {
        ba_core::dom::APP_TEMPLATES.iter().filter(|(_, id, _)| !id.is_empty())
            .map(|(_, id, _)| format!("{id}/")).collect()
    } else {
        if !matches!(dir, "templates_py" | "templates_osl" | "templates_toml") { return None; }
        TEXT.file_names().filter_map(|name| name.ok()?.strip_prefix(dir)?.strip_prefix('/').map(str::to_owned)).collect()
    };
    Some((PathBuf::from(format!("{ROOT}/{dir}")), files))
}

/// Reading a built-in template does not grant access to external files or execute the text.
pub(in crate::native_script_ops) fn text(path: &str) -> Option<String> {
    let name = path.strip_prefix(ROOT)?.strip_prefix('/')?;
    if !matches!(name.split('/').next()?, "templates_py" | "templates_osl" | "templates_toml") { return None; }
    let mut archive = TEXT.clone();
    let mut file = archive.by_name(name).ok()?;
    let mut text = String::new();
    file.read_to_string(&mut text).ok()?;
    Some(text)
}
