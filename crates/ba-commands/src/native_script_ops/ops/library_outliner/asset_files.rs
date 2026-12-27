use super::*;
use base64::{Engine as _, engine::general_purpose::STANDARD};
use std::path::{Path, PathBuf};

struct Selection {
    path: PathBuf,
    name: String,
    group: String,
    kind: Kind,
    local: bool,
    online: bool,
    library: Option<(String, PathBuf)>,
}

fn editable_library(e: &NativeEngine, path: &Path) -> Option<(String, PathBuf)> {
    e.user_asset_libraries().ok()?.into_iter().filter_map(|(name, dir)| {
        let root = PathBuf::from(dir);
        (root.is_absolute() && path.starts_with(&root)).then_some((name, root))
    }).max_by_key(|(_, root)| root.components().count())
}

fn selection(e: &NativeEngine, t: &Targets) -> Option<Selection> {
    if let Some(id) = t.member("asset") {
        let data = e.value(id).ok()?;
        if data.ptr("id.asset_data") == 0 { return None; }
        let lib = e.ptr(id, "library").ok().flatten();
        let path = PathBuf::from(match lib {
            Some(lib) => e.library_path(lib).ok()?,
            None => e.file_path(),
        });
        let kind = e.kind(id).ok()?;
        let group = match kind {
            Kind::Armature => "Armature", Kind::Action => "Action", Kind::ShaderNodeTree => "NodeTree",
            Kind::Light => "Light", Kind::Texture => "Texture", Kind::Font => "Font", _ => data.ty(),
        }.to_owned();
        return Some(Selection { library: editable_library(e, &path), path, name: data.id_name().to_owned(), group, kind, local: lib.is_none(), online: false });
    }
    let data = t.member_value("asset")?;
    let local = data.get("local_id").is_some_and(|v| !v.is_null() && v.as_bool() != Some(false));
    let online = data.get("is_online").and_then(Value::as_bool).unwrap_or(false);
    let path = PathBuf::from(if local { e.file_path() } else { data.get("full_library_path")?.as_str()?.to_owned() });
    let group = data.get("id_type").and_then(Value::as_str).unwrap_or("");
    let kind = match group.to_ascii_uppercase().as_str() {
        "ACTION" => Kind::Action, "ARMATURE" => Kind::Armature, "BRUSH" => Kind::Brush,
        "COLLECTION" => Kind::Collection, "MATERIAL" => Kind::Material, "NODETREE" => Kind::ShaderNodeTree,
        "OBJECT" => Kind::Object, "IMAGE" => Kind::Image, "WORLD" => Kind::World, "LIGHT" => Kind::Light,
        "SCENE" => Kind::Scene, "TEXTURE" => Kind::Texture, _ => Kind::Other,
    };
    let group = match kind {
        Kind::Action => "Action", Kind::Armature => "Armature", Kind::Brush => "Brush", Kind::Collection => "Collection",
        Kind::Material => "Material", Kind::ShaderNodeTree => "NodeTree", Kind::Object => "Object", Kind::Image => "Image",
        Kind::World => "World", Kind::Light => "Light", Kind::Scene => "Scene", Kind::Texture => "Texture", _ => group,
    };
    Some(Selection { library: editable_library(e, &path), path, local, online, kind, group: group.to_owned(),
        name: data.get("name").and_then(Value::as_str).unwrap_or("").to_owned() })
}

fn suffix(path: &Path, suffix: &str) -> bool {
    path.file_name().and_then(|v| v.to_str()).is_some_and(|name| name.to_ascii_lowercase().ends_with(suffix))
}

pub(super) fn browse_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    selection(e, t).is_some_and(|asset| !asset.online && !asset.path.as_os_str().is_empty())
}

pub(super) fn open_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    selection(e, t).is_some_and(|asset| !asset.online && !asset.local && asset.library.is_some()
        && suffix(&asset.path, ".blend") && !suffix(&asset.path, ".asset.blend"))
}

pub(super) fn open<const BROWSE: bool>(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let asset = selection(run.engine, t).ok_or_else(|| ShimError::missing("no active asset"))?;
    if run.policy.confined() || run.policy.rollback { return Err(ShimError::value("opening an asset externally is not allowed in this run")); }
    if BROWSE {
        let directory = asset.path.parent().ok_or_else(|| ShimError::missing("no containing directory"))?;
        return super::super::files_presets::session::use_external(run, directory);
    }
    let (_, root) = asset.library.ok_or_else(|| ShimError::missing("asset does not belong to an editable library"))?;
    let jail = crate::native_script_ops::fs::Jail::new(Some(root), Vec::new(), run.max_heap_bytes);
    let path = jail.resolve("open", &asset.path.to_string_lossy(), false).map_err(ShimError::value)?;
    if !path.is_file() { return Ok(CANCELLED); }
    run.engine.asset_job_submit(format!("edit:{}", path.display()), path.to_string_lossy().into_owned(),
        "EXTERNAL_EDIT", "asset.open_containing_blend_file", move |job| {
            let editor = std::env::var_os("BAKU_ASSET_EDITOR").unwrap_or_else(|| "blender".into());
            job.set_total(1);
            // Canceling the monitor must not close an editor with unsaved work.
            let status = std::process::Command::new(editor).arg(path).status().map_err(ShimError::value)?;
            job.advance(1);
            if status.success() { Ok(None) }
            else { Err(ShimError::value(format!("asset editor exited with {status}"))) }
        })?;
    Ok("RUNNING_MODAL")
}

pub(super) fn rename_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    selection(e, t).is_some_and(|asset| !asset.local && !asset.online && asset.library.is_some()
        && asset.kind != Kind::Other && !asset.name.is_empty() && suffix(&asset.path, ".asset.blend"))
}

pub(super) fn screenshot_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    (t.member("window_capture").is_some_and(|h| e.kind(h).is_ok_and(|kind| kind == Kind::Image))
        || t.member_value("window_capture").is_some_and(|v| v.get("rgba").is_some_and(Value::is_string)))
        && selection(e, t).is_some_and(|a| a.local || !a.online && a.library.is_some() && suffix(&a.path, ".asset.blend"))
}

pub(super) fn screenshot(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    enum Capture {
        Window(image::RgbaImage),
        Image(std::sync::Arc<ba_core::dom::media::ImagePixels>),
    }
    let source = if let Some(v) = t.member_value("window_capture") {
        let dim = |key| v.get(key).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok()).filter(|&n| n > 0);
        let w = dim("width").ok_or_else(|| ShimError::value("invalid screenshot width"))?;
        let h = dim("height").ok_or_else(|| ShimError::value("invalid screenshot height"))?;
        let size = u64::from(w).checked_mul(u64::from(h)).and_then(|n| n.checked_mul(4))
            .filter(|&n| n <= run.max_heap_bytes).and_then(|n| usize::try_from(n).ok())
            .ok_or_else(|| ShimError::range("window capture is too large"))?;
        let encoded = v.get("rgba").and_then(Value::as_str).ok_or_else(|| ShimError::value("window capture needs RGBA8 pixels"))?;
        if encoded.len() != size.div_ceil(3).saturating_mul(4) {
            return Err(ShimError::value("window capture dimensions do not match its pixels"));
        }
        let rgba = STANDARD.decode(encoded).map_err(ShimError::value)?;
        Capture::Window(image::RgbaImage::from_raw(w, h, rgba).filter(|v| v.as_raw().len() == size)
            .ok_or_else(|| ShimError::value("window capture dimensions do not match its pixels"))?)
    } else {
        let capture = t.member("window_capture").ok_or_else(|| ShimError::missing("window screenshot pixels"))?;
        Capture::Image(crate::native_script_ops::rna::render::image_user_pixels(run, capture, None, None)?)
    };
    let (width, height) = match &source {
        Capture::Window(pixels) => pixels.dimensions(),
        Capture::Image(pixels) => (pixels.width, pixels.height),
    };
    let bounds = [width - 1, height - 1];
    let point = |key| -> Rna<[u32; 2]> {
        let Some(value) = k.get(key) else { return Ok([0, 0]); };
        let values = value.as_array().filter(|a| a.len() == 2).ok_or_else(|| ShimError::value(format!("'{key}' expects two integers")))?;
        let clamp = |axis: usize| values[axis].as_i64().map(|p| p.clamp(0, i64::from(bounds[axis])) as u32)
            .ok_or_else(|| ShimError::value(format!("'{key}' expects two integers")));
        Ok([clamp(0)?, clamp(1)?])
    };
    let p1 = point("p1")?;
    let mut p2 = point("p2")?;
    if operator_bool(k, "force_square", true)? {
        let limit = [0, 1].map(|i| if p2[i] < p1[i] { p1[i] } else { bounds[i] - p1[i] });
        let side = p1[0].abs_diff(p2[0]).max(p1[1].abs_diff(p2[1])).min(limit[0]).min(limit[1]);
        p2 = [0, 1].map(|i| if p2[i] < p1[i] { p1[i] - side } else { p1[i] + side });
    }
    let [x, y] = [p1[0].min(p2[0]), p1[1].min(p2[1])];
    let (w, h) = (p1[0].abs_diff(p2[0]), p1[1].abs_diff(p2[1]));
    if w < 16 || h < 16 { return Err(ShimError::value("Screenshot cannot be smaller than 16 pixels on a side")); }
    let w = (w + 2).min(width - x);
    let h = (h + 2).min(height - y);
    let crop = match source {
        Capture::Window(frame) => image::imageops::crop_imm(&frame, x, height - y - h, w, h).to_image(),
        Capture::Image(pixels) => image::RgbaImage::from_fn(w, h, |u, v| {
            let i = 4 * (((y + h - 1 - v) as usize) * width as usize + (x + u) as usize);
            image::Rgba([0, 1, 2, 3].map(|chan| (pixels.rgba[i + chan].clamp(0., 1.) * 255.).round() as u8))
        }),
    };
    let asset = selection(run.engine, t).ok_or_else(|| ShimError::missing("no active asset"))?;
    if asset.local {
        let id = match t.member("asset") { Some(id) => id, None => run.engine.find(asset.kind, &asset.name)? };
        run.engine.editor_preview_store_screenshot(id, crop)?;
    } else {
        if run.policy.confined() || run.policy.rollback { return Err(ShimError::value("editing an external asset is not allowed in this run")); }
        let path = asset.path.to_str().ok_or_else(|| ShimError::value("asset path is not UTF-8"))?;
        let dest = previews::write_path(run, path)?;
        let bytes = previews::read_file(run, path)?;
        let mut e = NativeEngine::from_bytes_at(&bytes, dest.clone(), false)?;
        let id = e.find(asset.kind, &asset.name)?;
        if e.value(id)?.ptr("id.asset_data") == 0 { return Err(ShimError::value("the named data-block is not an asset")); }
        e.editor_preview_store_screenshot(id, crop)?;
        e.file_save(&dest, true, true)?;
    }
    Ok(FINISHED)
}

#[cfg(target_os = "linux")]
fn trash_asset(path: &Path) -> std::io::Result<()> {
    let output = std::process::Command::new("gio").args(["trash", "--"]).arg(path).output()?;
    if output.status.success() { Ok(()) }
    else { Err(std::io::Error::other(String::from_utf8_lossy(&output.stderr).trim().to_owned())) }
}

#[cfg(target_os = "macos")]
fn trash_asset(path: &Path) -> std::io::Result<()> {
    use std::{ffi::{CString, c_char, c_void}, os::unix::ffi::OsStrExt, ptr::null_mut};
    type Obj = *mut c_void;
    #[link(name = "Foundation", kind = "framework")]
    unsafe extern "C" {}
    #[link(name = "objc")]
    unsafe extern "C" {
        fn objc_getClass(name: *const c_char) -> Obj;
        fn sel_registerName(name: *const c_char) -> Obj;
        fn objc_msgSend();
        fn objc_autoreleasePoolPush() -> Obj;
        fn objc_autoreleasePoolPop(token: Obj);
    }
    let path = CString::new(path.as_os_str().as_bytes()).map_err(std::io::Error::other)?;
    // SAFETY: the signatures here are NSFileManager and NSURL's Objective-C declarations.
    unsafe {
        let pool = objc_autoreleasePoolPush();
        let get: unsafe extern "C" fn(Obj, Obj) -> Obj = std::mem::transmute(objc_msgSend as *const ());
        let url: unsafe extern "C" fn(Obj, Obj, *const c_char, i8, Obj) -> Obj = std::mem::transmute(objc_msgSend as *const ());
        let trash: unsafe extern "C" fn(Obj, Obj, Obj, *mut Obj, *mut Obj) -> i8 = std::mem::transmute(objc_msgSend as *const ());
        let file = url(objc_getClass(c"NSURL".as_ptr()), sel_registerName(c"fileURLWithFileSystemRepresentation:isDirectory:relativeToURL:".as_ptr()),
            path.as_ptr(), 0, null_mut());
        let manager = get(objc_getClass(c"NSFileManager".as_ptr()), sel_registerName(c"defaultManager".as_ptr()));
        let result = !file.is_null() && !manager.is_null()
            && trash(manager, sel_registerName(c"trashItemAtURL:resultingItemURL:error:".as_ptr()), file, null_mut(), null_mut()) != 0;
        objc_autoreleasePoolPop(pool);
        if result { Ok(()) } else { Err(std::io::Error::other("NSFileManager could not move the file to Trash")) }
    }
}

#[cfg(windows)]
fn trash_asset(path: &Path) -> std::io::Result<()> {
    use std::os::windows::ffi::OsStrExt;
    use windows::{Win32::{
        System::Com::{CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, CoCreateInstance, CoInitializeEx, CoUninitialize},
        UI::Shell::{FOFX_RECYCLEONDELETE, FOF_ALLOWUNDO, FOF_NOCONFIRMATION, FOF_NOERRORUI, FOF_SILENT,
            FileOperation, IFileOperation, IShellItem, SHCreateItemFromParsingName},
    }, core::PCWSTR};
    let path: Vec<_> = path.as_os_str().encode_wide().chain([0]).collect();
    // Shell file operations run on an STA even when the daemon uses the MTA.
    let worker = std::thread::Builder::new().spawn(move || unsafe {
        CoInitializeEx(None, COINIT_APARTMENTTHREADED).ok().map_err(std::io::Error::other)?;
        let result = (|| {
            let shell: IFileOperation = CoCreateInstance(&FileOperation, None, CLSCTX_INPROC_SERVER).map_err(std::io::Error::other)?;
            let item: IShellItem = SHCreateItemFromParsingName(PCWSTR(path.as_ptr()), None).map_err(std::io::Error::other)?;
            shell.SetOperationFlags(FOFX_RECYCLEONDELETE | FOF_ALLOWUNDO | FOF_NOCONFIRMATION | FOF_NOERRORUI | FOF_SILENT)
                .map_err(std::io::Error::other)?;
            shell.DeleteItem(&item, None).map_err(std::io::Error::other)?;
            shell.PerformOperations().map_err(std::io::Error::other)?;
            if shell.GetAnyOperationsAborted().map_err(std::io::Error::other)?.as_bool() {
                return Err(std::io::Error::other("the Recycle Bin operation was cancelled"));
            }
            Ok(())
        })();
        CoUninitialize();
        result
    })?;
    worker.join().map_err(|_| std::io::Error::other("the Recycle Bin worker stopped"))?
}

#[cfg(not(any(target_os = "linux", target_os = "macos", windows)))]
fn trash_asset(_: &Path) -> std::io::Result<()> {
    Err(std::io::Error::new(std::io::ErrorKind::Unsupported, "no system trash integration"))
}

fn relative_identifier(root: &Path, path: &Path, group: &str, name: &str) -> Rna<String> {
    let path = path.strip_prefix(root).ok().and_then(Path::to_str)
        .ok_or_else(|| ShimError::value("asset file is outside its configured library"))?;
    Ok(format!("{}/{group}/{name}", path.replace('\\', "/")))
}

pub(super) fn rename(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() { return Ok("INTERFACE"); }
    if run.policy.confined() || run.policy.rollback { return Err(ShimError::value("editing an external asset is not allowed in this run")); }
    let asset = selection(run.engine, t).ok_or_else(|| ShimError::missing("no active asset"))?;
    let (library, root) = asset.library.ok_or_else(|| ShimError::missing("asset library is not editable"))?;
    let name = operator_string(k, "new_name", "")?;
    if name.is_empty() || name == asset.name { return Ok(CANCELLED); }
    let source = asset.path.to_str().ok_or_else(|| ShimError::value("asset path is not UTF-8"))?;
    let old_path = previews::write_path(run, source)?;
    let bytes = previews::read_file(run, source)?;
    let mut file = NativeEngine::from_bytes_at(&bytes, old_path.clone(), false)?;
    let id = file.find(asset.kind, &asset.name)?;
    if file.value(id)?.ptr("id.asset_data") == 0 { return Err(ShimError::value("the named data-block is not an asset")); }
    let result = file.apidata_rename(id, name, "ALWAYS")?;
    if result.starts_with("UNCHANGED") { return Ok(CANCELLED); }
    let actual = file.value(id)?.id_name().to_owned();
    let dest = if asset.kind == Kind::Brush { old_path.clone() } else {
        let folder = file.data_collection_for_id(id)?;
        let mut folder = folder.replace('_', " ");
        folder.get_mut(..1).ok_or_else(|| ShimError::value("empty asset type"))?.make_ascii_uppercase();
        let dir = root.join("Saved").join(folder);
        let basename: String = name.chars().map(|c| if c.is_control() || "\\/:*?\"<>|".contains(c) { '_' } else { c }).collect();
        let mut candidates = std::iter::once(dir.join(format!("{basename}.asset.blend")))
            .chain((1..).map(|n| dir.join(format!("{basename}_{n}.asset.blend"))));
        let target = candidates.find(|p| !p.exists()).ok_or_else(|| ShimError::value("cannot choose an asset filename"))?;
        let path = previews::write_path(run, target.to_str().ok_or_else(|| ShimError::value("asset path is not UTF-8"))?)?;
        std::fs::create_dir_all(path.parent().ok_or_else(|| ShimError::value("missing asset directory"))?).map_err(ShimError::value)?;
        path
    };
    let old_reference = relative_identifier(&root, &asset.path, &asset.group, &asset.name)?;
    let new_reference = relative_identifier(&root, &dest, &asset.group, &actual)?;
    if let (Some(from), Some(to)) = (old_path.parent(), dest.parent()) {
        file.remap_relative_paths(from, to)?;
    }
    file.file_save(&dest, true, true)?;
    run.engine.library_refresh_renamed_asset(asset.kind, &asset.name, &actual,
        &old_path.to_string_lossy(), &dest.to_string_lossy())?;
    run.engine.asset_rename_weak_references(&library, &old_reference, &new_reference)?;
    if dest != old_path && let Err(err) = trash_asset(&old_path) {
        warnings.push(format!("Could not move old asset file to the trash: {err}"));
    }
    Ok(FINISHED)
}
