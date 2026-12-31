use super::*;
use crate::handlers::assets::{Journal, SessionFiles};
use super::file_exr::load_image as loaded_file;
use crate::native_assets_ops::{files::{FileHost, Output}, image as codecs};
use crate::native_script_ops::rna::{apidata, render::{image_user_pixels,image_user_view_pixels}, resolve_caller_media_path};
use ba_core::dom::media::{ImagePixels, decode_bounded_image_pixels, image_save_format_from_path};
use std::{path::{Path, PathBuf}, sync::Arc};

fn file_error(err: CommandError) -> ShimError { ShimError::value(err.message) }
fn image_required(e: &NativeEngine, t: &Targets) -> Rna<Handle> { active_image(e, t).ok_or_else(|| ShimError::missing("no active image")) }
fn user_owner(e: &NativeEngine, t: &Targets) -> Option<Handle> { space(e, t).or_else(|| t.member("texture")) }
fn frame(e: &NativeEngine, t: &Targets) -> Option<i64> {
    user_owner(e, t).and_then(|h| e.value(h).ok()).map(|v| v.int("iuser.framenr")).filter(|&v| v > 0)
}
fn active_tile(e: &NativeEngine, h: Handle) -> Rna<Option<i64>> {
    e.apidata_tile_active(h)?.map(|t| e.value(t).map(|v| v.int("tile_number"))).transpose()
}

pub(super) fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_image(e, t).is_some_and(|h| e.apidata_check_image_writable(h).is_ok())
}
pub(super) fn unpacked(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_image(e, t).is_some_and(|h| e.image_is_ephemeral_packed(h)
        || e.value(h).is_ok_and(|v| v.ptr("packedfiles.first") == 0 && v.ptr("packedfile") == 0))
}
pub(super) fn has_pixels(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_image(e, t).is_some_and(|h| e.apidata_image_has_data(h).unwrap_or(false) || e.value(h).is_ok_and(|v| {
        matches!(v.int("source"), 1 | 2 | 3 | 6) && e.image_filepath(h).is_ok_and(|p| !p.is_empty())
    }))
}
pub(super) fn editable_pixels(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && has_pixels(e, t, mode)
}
pub(super) fn dirty(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    e.items(Kind::Image).iter().any(|&h| e.image_is_dirty(h) && e.value(h).is_ok_and(|v| !matches!(v.int("source"), 2 | 3 | 5)))
}

fn source_path(run: &Run<'_>, p: &str, what: &str) -> Rna<PathBuf> { resolve_caller_media_path(run, p, what) }

fn sequence_number(name: &str) -> Option<(&str, &str, &str)> {
    let dot = name.rfind('.')?;
    let start = name.as_bytes()[..dot].iter().rposition(|v| !v.is_ascii_digit()).map_or(0, |i| i + 1);
    (start < dot).then(|| (&name[..start], &name[start..dot], &name[dot..]))
}

fn stored_path(engine:&NativeEngine,input:&str,absolute:&Path,relative:bool) -> String {
    if relative && input.starts_with("//") { return input.to_owned(); }
    if relative {
        let blend=engine.file_path();
        if let Some(parent) = Path::new(&blend).parent().filter(|p| !p.as_os_str().is_empty()) {
            if let Ok(path) = absolute.strip_prefix(parent) { return format!("//{}", path.display()); }
        }
    }
    absolute.to_string_lossy().into_owned()
}

fn set_active_image(e: &mut NativeEngine, t: &Targets, image: Handle, frames: i32, offset: i32) -> Rna<()> {
    if let Some(dst) = user_owner(e, t) {
        e.image_editor_set_user(dst, image, t.scene(e)?, frames, offset, (offset.saturating_add(1)).max(1))?;
    }
    Ok(())
}

fn uv_tile(s: &str) -> Option<i64> {
    let (x,y) = s.strip_prefix('u')?.split_once("_v")?;
    if x.is_empty() || x.len() > 2 || y.is_empty() || y.len() > 3 || !x.bytes().chain(y.bytes()).all(|b| b.is_ascii_digit()) { return None; }
    Some(1001 + x.parse::<i64>().ok()? - 1 + 10 * (y.parse::<i64>().ok()? - 1))
}

fn tile_token(name: &str) -> Option<(&str, &str, &str)> {
    for token in ["<UDIM>", "<UVTILE>"] {
        if let Some((head,tail)) = name.split_once(token) { return Some((head,token,tail)); }
    }
    let b = name.as_bytes();
    let delimiter = |c| matches!(c, b'.' | b'_' | b'-');
    for i in (1..b.len().saturating_sub(4)).rev() {
        if delimiter(b[i-1]) && delimiter(b[i+4]) && matches!(b[i], b'1' | b'2') && b[i..i+4].iter().all(u8::is_ascii_digit) {
            return Some((&name[..i], "<UDIM>", &name[i+4..]));
        }
    }
    for (i, _) in name.rmatch_indices('u') {
        let rest = &name[i..];
        let Some((x, y)) = rest.split_once("_v") else { continue; };
        let n = y.bytes().take_while(u8::is_ascii_digit).count();
        let end = x.len()+2+n;
        if let Some(tail) = rest.get(end..).filter(|s| !s.is_empty()) && uv_tile(&rest[..end]).is_some() {
            return Some((&name[..i], "<UVTILE>", tail));
        }
    }
    None
}

fn discover_tiles(run: &Run<'_>, raw: &str) -> Rna<Option<(String, Vec<(i64, PathBuf)>)>> {
    if run.policy.confined() { return Err(ShimError::unsupported("image file access denied in confined script")); }
    let expanded = crate::expand_path(raw, &run.engine.file_path()).map_err(file_error)?;
    let full = Path::new(&expanded);
    let name = full.file_name().and_then(|n| n.to_str()).unwrap_or("");
    let Some((prefix, token, suffix)) = tile_token(name) else { return Ok(None); };
    let dir = full.parent().filter(|p| !p.as_os_str().is_empty()).unwrap_or(Path::new("."));
    let dir = if run.policy.root.is_some() {
        run.jail.resolve("image.open tiles", &dir.to_string_lossy(), false).map_err(ShimError::value)?
    } else { dir.to_path_buf() };
    let mut tiles = Vec::new();
    for entry in std::fs::read_dir(&dir)? {
        let entry = entry?;
        if !entry.file_type()?.is_file() { continue; }
        let fname = entry.file_name();
        let Some(middle) = fname.to_str().and_then(|n| n.strip_prefix(prefix)?.strip_suffix(suffix)) else { continue; };
        let n = if token == "<UVTILE>" { uv_tile(middle) } else { middle.parse::<i64>().ok().filter(|_| middle.bytes().all(|b| b.is_ascii_digit())) };
        let Some(n) = n else { continue; };
        if !(1001..=2000).contains(&n) { return Ok(None); }
        let Ok(path) = source_path(run, &entry.path().to_string_lossy(), "image.open tile") else { continue; };
        tiles.push((n,path));
    }
    if tiles.is_empty() { return Ok(None); }
    tiles.sort_unstable_by_key(|(n,_)| *n);
    tiles.dedup_by_key(|(n,_)| *n);
    Ok(Some((format!("{prefix}{token}{suffix}"),tiles)))
}

type Layers=Vec<ba_core::dom::media::EditorRenderPass>;

fn file_size(px:&Option<ImagePixels>,passes:&Option<Layers>) -> Option<[u32;2]> {
    px.as_ref().map(|p|[p.width,p.height]).or_else(||passes.as_ref()?.first().map(|p|p.display_size))
}

fn remember_file(e:&mut NativeEngine,h:Handle,slot:i64,path:&Path,px:Option<ImagePixels>,passes:Option<Layers>,space:Option<&str>) -> Rna<()> {
    if let Some(space)=space {e.set_str(h,"colorspace_settings.name",space)?;}
    if e.value(h)?.int("source")==1 {
        e.image_editor_file_type(h,passes.is_some())?;
    }
    if let Some(passes)=passes {e.image_editor_cache_render(h,passes)?;}
    if let Some(px)=px {e.apidata_remember_pixels(h,slot,Some(path.to_path_buf()),px);}
    Ok(())
}

fn open_one(run: &mut Run<'_>, raw: &str, relative: bool, tile_detection: bool, mut length: i32, mut offset: i32, label: Option<&str>) -> Rna<(Handle, i32, i32)> {
    let found = if tile_detection && !apidata::is_movie(Path::new(raw)) { discover_tiles(run, raw)? } else { None };
    let (path, tile_name, tiles) = if let Some((name, tiles)) = found {
        offset = 0;
        length = 1;
        (tiles[0].1.clone(), Some(name), tiles)
    } else { (source_path(run, raw, "image.open")?, None, Vec::new()) };
    let name = tile_name.as_deref().or_else(|| path.file_name().and_then(|s| s.to_str())).unwrap_or("Image");
    let movie = apidata::is_movie(&path);
    let (px,passes,colorspace) = if movie {(None,None,None)} else {loaded_file(&apidata::read_bounded(&path)?,tiles.is_empty()&&length<=1)?};
    let size = if movie {apidata::movie_info(&path)?.size} else {file_size(&px,&passes).ok_or_else(||ShimError::missing("EXR has no flat image layers"))?};
    let stored = if let Some(name) = tile_name.as_deref() {
        let raw_prefix = raw.rfind(['/', '\\']).map_or("", |i| &raw[..=i]);
        let raw = format!("{raw_prefix}{name}");
        stored_path(run.engine,&raw,&path.with_file_name(name),relative)
    } else {stored_path(run.engine,raw,&path,relative)};
    let existing = run.engine.items(Kind::Image).into_iter().find(|&h| {
        if !run.engine.value(h).is_ok_and(|v| v.ptr("id.lib") == 0) { return false; }
        let Ok(old) = run.engine.image_filepath(h) else { return false; };
        old == stored || (!old.is_empty() && crate::expand_path(&old, &run.engine.file_path()).is_ok_and(|p| Path::new(&p) == path))
    });
    let h = if let Some(h) = existing {
        run.engine.set_image_filepath(h, &stored)?;
        h
    } else {
        let h = run.engine.create(Kind::Image, label.unwrap_or(name))?;
        run.engine.set_image_external_meta(h, &stored, size[0], size[1])?;
        if movie { run.engine.apidata_image_movie_meta(h)?; }
        else if let Some((first,_)) = tiles.first() {
            run.engine.apidata_image_make_tiled(h)?;
            run.engine.image_editor_set_tile_number(h, 0, *first)?;
            for (tile,_) in &tiles[1..] { run.engine.apidata_image_item(h, "tiles", None, *tile, "")?; }
        } else if length > 1 {
            run.engine.image_editor_sequence_source(h, i64::from(offset) + 1)?;
        }
        run.engine.apidata_user_real(h)?;
        h
    };
    let slot = if let Some((number,_)) = tiles.first() { *number } else if length > 1 { i64::from(offset) + 1 } else { 0 };
    if existing.is_none() || !run.engine.image_is_dirty(h) {
        remember_file(run.engine,h,slot,&path,px,passes,colorspace)?;
    }
    run.commands.media_id_loaded(run.engine, h);
    let source = run.engine.value(h)?.int("source");
    Ok(match source { 3 | 6 => (h, 1, 0), 2 => (h, length, offset), _ => (h, 1, offset) })
}

fn view_parts(path:&str) -> (&str,&str) {
    let filename=path.rsplit(['/', '\\']).next().unwrap_or(path);
    let start=path.len()-filename.len();
    path[start..].rfind('.').map_or((path,""),|i|path.split_at(start+i))
}

fn scene_views(scene:ba_blend::Value<'_>) -> impl Iterator<Item=(&str,&str)> {
    let stereo=scene.int("r.views_format")==0;
    scene.list("r.views").filter_map(move|v|{
        let name=v.string("name");
        (v.int("viewflag")&1==0 && (!stereo || matches!(name,"left"|"right"))).then(||(name,v.string("suffix")))
    })
}

fn format_override<'a>(e:&'a NativeEngine,t:&Targets) -> Option<ba_blend::Value<'a>> {
    let v=e.value(t.member("image_format")?).ok()?;
    match v.ty() {
        "ImageFormatData"=>Some(v),
        "Scene"=>v.field("r.im_format"),
        _=>None,
    }
}

fn open_views(run:&mut Run<'_>,t:&Targets,h:Handle,enabled:bool,relative:bool) -> Rna<()> {
    if !enabled || run.engine.value(h)?.int("flag")&(1<<14)!=0 {return Ok(());}
    if let Some(format)=format_override(run.engine,t).filter(|v|v.int("views_format")==1)
        .and_then(|v|v.field("stereo3d_format"))
    {
        return run.engine.image_editor_set_stereo(h,codecs::Stereo::from_format(format).fields());
    }
    let scene=run.engine.value(t.scene(run.engine)?)?;
    let raw=run.engine.image_filepath(h)?;
    let (stem,ext)=view_parts(&raw);
    let mut rows=Vec::new();
    if scene.int("r.scemode") & (1<<21)!=0
        && let Some(base)=scene_views(scene).find_map(|(_,suffix)|(!suffix.is_empty()).then(||stem.strip_suffix(suffix)).flatten())
    {
        for (name,suffix) in scene_views(scene) {
            let path=format!("{base}{suffix}{ext}");
            let probe=if run.engine.value(h)?.int("source")==6 {
                let tile=active_tile(run.engine,h)?.unwrap_or(1001);
                path.replace("<UDIM>",&tile.to_string()).replace("<UVTILE>",&format!("u{}_v{}",(tile-1001)%10+1,(tile-1001)/10+1))
            } else { path.clone() };
            if let Ok(absolute)=source_path(run,&probe,"image.open view") && absolute.is_file() {
                let stored=if probe==path {stored_path(run.engine,&path,&absolute,relative)}else{path};
                rows.push((name.to_owned(),stored));
            }
        }
    }
    // The default image-user view starts at zero, so its initial cached image
    // must not refer to a different eye from the persisted first ImageView.
    if rows.first().is_some_and(|row|row.1!=raw) { run.engine.apidata_image_buffers_free(h)?; }
    run.engine.image_editor_set_views(h,&rows,true)
}

pub(super) fn open<const DROP: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let filepath = if DROP { "" } else { operator_string(k, "filepath", "")? };
    let directory = operator_string(k, "directory", "")?;
    let relative = operator_bool(k, "relative_path", true)?;
    let sequence = operator_bool(k, "use_sequence_detection", true)?;
    let tiles = operator_bool(k, if DROP { "use_udim_detection" } else { "use_udim_detecting" }, true)?;
    let multiview=operator_bool(k,"use_multiview",false)?;
    let token_paths = operator_bool(k, "allow_path_tokens", true)?;
    let mut files = Vec::new();
    if let Some(value) = k.get("files") {
        for item in value.as_array().ok_or_else(|| ShimError::value("files expects a file list"))? {
            let name = item.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("files expects entries with a name"))?;
            if Path::new(name).components().count() != 1 || Path::new(name).file_name().is_none() {
                return Err(ShimError::value("image file list entries must be file names"));
            }
            files.push(name);
        }
    }
    if files.is_empty() {
        if DROP || filepath.is_empty() { return Ok("CANCELLED"); }
        let is_token = Path::new(filepath).file_name().and_then(|n| n.to_str()).is_some_and(|n| n.contains("<UDIM>") || n.contains("<UVTILE>"));
        let offset = Path::new(filepath).file_name().and_then(|n| n.to_str()).and_then(sequence_number)
            .and_then(|(_, n, _)| n.parse::<i32>().ok()).unwrap_or(0).saturating_sub(1);
        let (h,n,o) = open_one(run, filepath, relative, tiles && (token_paths || !is_token), 1, offset, None)?;
        open_views(run,t,h,multiview,relative)?;
        set_active_image(run.engine,t,h,n,o)?;
        return Ok("FINISHED");
    }
    let inferred_dir = Path::new(filepath).parent().and_then(Path::to_str).unwrap_or("");
    let dir = if directory.is_empty() { inferred_dir } else { directory };
    if DROP && dir.is_empty() { return Ok("CANCELLED"); }
    let mut groups: Vec<(Option<(&str, &str, usize)>, Vec<(i32, &str)>)> = Vec::new();
    let mut group_indices = std::collections::HashMap::new();
    for file in files {
        let path = Path::new(file);
        if DROP && !apidata::is_movie(path)
            && !path.extension().and_then(|ext| ext.to_str()).is_some_and(|ext| matches!(ext.to_ascii_lowercase().as_str(), "png" | "jpg" | "jpeg" | "tif" | "tiff" | "exr" | "hdr" | "bmp" | "tga" | "webp" | "jp2" | "j2c" | "dpx" | "cin" | "psd" | "pdd" | "psb" | "sgi" | "rgb" | "rgba" | "tx" | "avif" | "dds")) {
            continue;
        }
        let info = sequence_number(file).and_then(|(p, n, s)| n.parse::<i32>().ok().map(|v| ((p,s,if DROP { n.len() } else { 0 }),v)));
        if let Some((key,n)) = info.filter(|_| sequence || (DROP && tiles)) {
            let i = if DROP {
                *group_indices.entry(key).or_insert(groups.len())
            } else if groups.last().is_some_and(|g| g.0 == Some(key)) { groups.len()-1 }
            else { groups.len() };
            if i == groups.len() { groups.push((Some(key), Vec::new())); }
            groups[i].1.push((n,file));
        } else { groups.push((None, vec![(info.map_or(0, |(_,n)| n),file)])); }
    }
    if DROP { groups.sort_by_key(|g| g.0.is_some()); }
    let mut first = None;
    for (group_id, mut group) in groups {
        group.sort_unstable_by_key(|&(n,_)| n);
        let (lo,file) = group[0];
        let length = if sequence { group.iter().zip(i64::from(lo)..).take_while(|((n,_), f)| i64::from(*n) == *f).count() as i32 } else { 1 };
        let separate = !sequence && group.len() > 1 && !(tiles && (1001..=2000).contains(&lo) && group.last().is_some_and(|x| x.0 <= 2000));
        let length = length.max(1);
        let label = if DROP && group.len() > 1 && sequence && let Some((prefix,ext,width)) = group_id
            && !(tiles && tile_token(file).is_some()) {
            Some(format!("{prefix}{}{ext}", "#".repeat(width)))
        } else { None };
        let files = if separate { &group[..] } else { &group[..1] };
        for &(n,file) in files {
            let path = Path::new(dir).join(file);
            let found = open_one(run, &path.to_string_lossy(), relative, tiles, length, n.saturating_sub(1), label.as_deref())?;
            open_views(run,t,found.0,multiview,relative)?;
            if DROP { set_active_image(run.engine,t,found.0,found.1,found.2)?; }
            first.get_or_insert(found);
        }
    }
    if !DROP && let Some((h, frames, offset)) = first { set_active_image(run.engine,t,h,frames,offset)?; }
    Ok(if DROP || first.is_some() { "FINISHED" } else { "CANCELLED" })
}

pub(super) fn replace<const BROWSE: bool>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let raw = operator_string(k, "filepath", "")?;
    let h = if BROWSE { image_required(run.engine, t)? } else { space(run.engine, t).and_then(|s| run.engine.ptr(s, "image").ok().flatten()).ok_or_else(|| ShimError::missing("no image in editor"))? };
    if t.invoked() && !k.contains_key("filepath") { return Ok("INTERFACE"); }
    if raw.is_empty() && BROWSE { return Ok("CANCELLED"); }
    if raw.is_empty() {
        run.engine.image_editor_replace_empty(h)?;
        return Ok("FINISHED");
    }
    if BROWSE && run.engine.value(h)?.int("source") == 6 {
        let path = Path::new(raw);
        let name = path.file_name().and_then(|s| s.to_str()).ok_or_else(|| ShimError::value("expected a tiled image filename"))?;
        let (prefix, token, suffix) = tile_token(name).ok_or_else(|| ShimError::value("expected a UDIM/UVTILE filename"))?;
        let directory = raw.rfind(['/', '\\']).map_or("", |i| &raw[..=i]);
        run.engine.set_image_filepath(h, &format!("{directory}{prefix}{token}{suffix}"))?;
        return reload(run, k, t, &mut Vec::new());
    }
    let path = source_path(run, raw, "image path")?;
    let movie = apidata::is_movie(&path);
    let (size,px,passes,colorspace) = if movie { (apidata::movie_info(&path)?.size,None,None,None) } else {
        let (px,passes,colorspace)=loaded_file(&apidata::read_bounded(&path)?,!BROWSE||run.engine.value(h)?.int("source")!=2)?;
        (file_size(&px,&passes).ok_or_else(||ShimError::missing("EXR has no flat image layers"))?,px,passes,colorspace)
    };
    let raw=stored_path(run.engine,raw,&path,operator_bool(k,"relative_path",true)?);
    run.engine.image_editor_clear_sequence(h);
    run.engine.apidata_image_buffers_free(h)?;
    let old_source = run.engine.value(h)?.int("source");
    run.engine.set_image_external_meta(h, &raw, size[0], size[1])?;
    if movie { run.engine.apidata_image_movie_meta(h)?; }
    else if BROWSE && old_source == 2 {
        let frame = frame(run.engine, t).unwrap_or(1);
        run.engine.image_editor_sequence_source(h, frame)?;
    } else {remember_file(run.engine,h,0,&path,px,passes,colorspace)?;}
    run.commands.media_id_loaded(run.engine, h);
    Ok("FINISHED")
}

pub(in crate::native_script_ops) fn reload_tiled(run: &mut Run<'_>, image: Handle, raw: &str) -> Rna<()> {
    let (_, tiles) = discover_tiles(run, raw)?
        .ok_or_else(|| ShimError::missing(format!("No tiles found for '{raw}'")))?;
    let (first, path) = &tiles[0];
    let (px, passes, colorspace) = loaded_file(&apidata::read_bounded(path)?, false)?;
    let size = file_size(&px, &passes).ok_or_else(|| ShimError::missing("EXR has no flat image layers"))?;
    run.engine.apidata_image_buffers_free(image)?;
    run.engine.image_editor_file_size(image, size)?;
    for (number, _) in &tiles {
        if !run.engine.value(image)?.list("tiles").any(|tile| tile.int("tile_number") == *number) {
            run.engine.apidata_image_item(image, "tiles", None, *number, "")?;
        }
    }
    remember_file(run.engine, image, *first, path, px, passes, colorspace)?;
    run.commands.media_id_loaded(run.engine, image);
    Ok(())
}

pub(super) fn reload(run: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(h) = active_image(run.engine, t) else { return Ok("CANCELLED"); };
    let e = &mut *run.engine;
    let image=e.value(h)?;
    let permanent=(image.ptr("packedfiles.first")!=0||image.ptr("packedfile")!=0)&&!e.image_is_ephemeral_packed(h);
    let packed_file=permanent && image.int("source")==1;
    let packed=if packed_file {e.image_packed_bytes(h)?}else{None};
    e.image_editor_clear_sequence(h);
    e.apidata_image_buffers_free(h)?;
    if let Some(bytes)=packed {
        let (px,passes,colorspace)=loaded_file(&bytes,true)?;
        let size=file_size(&px,&passes).ok_or_else(||ShimError::missing("EXR has no flat image layers"))?;
        e.image_editor_file_size(h,size)?;
        if let Some(colorspace)=colorspace {e.set_str(h,"colorspace_settings.name",colorspace)?;}
        e.image_editor_file_type(h,passes.is_some())?;
        if let Some(passes)=passes {e.image_editor_cache_render(h,passes)?;}
        if let Some(px)=px {e.apidata_remember_pixels(h,0,None,px);}
        run.commands.media_id_loaded(run.engine, h);
        return Ok("FINISHED");
    }
    if !permanent && e.value(h)?.int("source") == 6 {
        let raw = e.image_filepath(h)?;
        if raw.contains("<UDIM>") || raw.contains("<UVTILE>") {
            reload_tiled(run, h, &raw)?;
            return Ok("FINISHED");
        }
    }
    let raw = apidata::image_raw_path(e, h, frame(e, t).unwrap_or(1), active_tile(e, h)?)?;
    if permanent || raw.is_empty() { return Ok("FINISHED"); }
    let path = source_path(run, &raw, "image.reload")?;
    let source = run.engine.value(h)?.int("source");
    if source == 1 {
        let (px,passes,colorspace)=loaded_file(&apidata::read_bounded(&path)?,true)?;
        let [w,hg]=file_size(&px,&passes).ok_or_else(||ShimError::missing("EXR has no flat image layers"))?;
        run.engine.set_image_external_meta(h,&raw,w,hg)?;
        remember_file(run.engine,h,0,&path,px,passes,colorspace)?;
    } else {
        image_user_pixels(run, h, frame(run.engine, t), active_tile(run.engine, h)?)?;
    }
    run.commands.media_id_loaded(run.engine, h);
    Ok("FINISHED")
}

pub(super) fn encoded(px: &ImagePixels, fmt: &str, precision: u32) -> Rna<Vec<u8>> {
    match fmt {
        "PNG" => codecs::encode_png_image_metadata(px, precision, px.depth != 24 && px.depth != 96),
        "OPEN_EXR" => codecs::encode_exr(px, 32),
        "TIFF" => codecs::encode_tiff_as(px, precision, px.depth != 24 && px.depth != 96),
        "JPEG" => codecs::encode_jpeg(px,90),
        _ => return px.encoded(fmt),
    }.map_err(ShimError::value)
}

pub(super) fn transform<const OP: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = image_required(run.engine, t)?;
    let source = run.engine.value(h)?.int("source");
    if source == 5 { return Err(ShimError::unsupported("the selected render buffer cannot be edited")); }
    let x = OP == 0 && operator_bool(k, "use_flip_x", false)?;
    let y = OP == 0 && operator_bool(k, "use_flip_y", false)?;
    let angle = if OP == 1 { choice(k, "degrees", "90", &["90", "180", "270"])? } else { "" };
    let mut invert = [false; 4];
    if OP == 2 {
        for (b, key) in invert.iter_mut().zip(["invert_r", "invert_g", "invert_b", "invert_a"]) { *b = operator_bool(k, key, false)?; }
    }
    let mut target = None;
    if OP == 3 && let Some(v) = k.get("size") {
        let parts = v.as_array().filter(|x| x.len() == 2).ok_or_else(|| ShimError::value("size expects two integers"))?;
        let dim = |v: &Value| v.as_i64().and_then(|n| i32::try_from(n).ok()).map(|n| n.max(1) as u32).ok_or_else(|| ShimError::value("size expects two integers"));
        target = Some([dim(&parts[0])?, dim(&parts[1])?]);
    }
    if source==1 && run.engine.value(h)?.int("type")==1 {
        use super::file_exr::{self,Edit};
        if OP==0&&!x&&!y {return Ok("FINISHED");}
        let mut exr=file_exr::read(&file_exr::stored(run,h)?)?;
        let current=exr.attributes.display_window.size;
        let edit=match OP {
            0=>Edit::Flip(x,y),1=>Edit::Rotate(match angle {"90"=>90,"180"=>180,_=>270}),
            2=>Edit::Invert(invert),
            _=>Edit::Resize(target.map(|s|s.map(|n|n as usize)).unwrap_or([current.0,current.1])),
        };
        file_exr::transform(&mut exr,edit)?;
        let bytes=file_exr::encode(&exr)?;
        let layers=file_exr::passes(exr)?;
        let size=layers.first().ok_or_else(||ShimError::missing("EXR has no flat image layers"))?.display_size;
        run.engine.image_editor_store_pixels(h,None,&bytes)?;
        if size!=[current.0 as u32,current.1 as u32] {run.engine.image_editor_file_size(h,size)?;}
        run.engine.image_editor_cache_render(h,layers)?;
        return Ok("FINISHED");
    }
    let all = OP == 3 && operator_bool(k, "all_udims", false)?;
    let tiles: Vec<_> = if all && source == 6 { run.engine.value(h)?.list("tiles").map(|v| Some(v.int("tile_number"))).collect() }
        else { vec![active_tile(run.engine, h)?] };
    for tnum in tiles {
        let current = image_user_pixels(run, h, frame(run.engine, t), tnum)?;
        let [w, hg] = [current.width as usize, current.height as usize];
        if OP == 3 { target.get_or_insert([current.width, current.height]); }
        if OP == 0 && !x && !y { continue; }
        if (OP == 2 && !invert.contains(&true)) || (OP == 3 && target == Some([current.width, current.height])) {
            if matches!(source, 2 | 3) {
                let index = frame(run.engine,t).unwrap_or_else(|| run.engine.value(h).map_or(1, |v| v.int("lastframe").max(1)));
                run.engine.image_editor_store_sequence_frame(h,index,current)?;
            } else {
                let ephemeral = run.engine.image_is_ephemeral_packed(h);
                run.engine.image_mark_painted(h,ephemeral);
            }
            continue;
        }
        let float = current.depth > 32;
        let result = if OP == 3 {
            let [width, height] = target.unwrap();
            let rgba = ba_imaging::editor_pixels::resize_box(&current.rgba, [w, hg],
                [width as usize, height as usize], !float)
                .ok_or_else(|| ShimError::range("resized pixel buffer does not fit"))?;
            ImagePixels { width, height, rgba, ..*current }
        } else {
            let mut result = run.engine.apidata_take_pixels(current);
            match OP {
                0 => ba_imaging::editor_pixels::flip(&mut result.rgba, w, x, y),
                1 if angle == "180" => result.rgba.as_chunks_mut::<4>().0.reverse(),
                1 => {
                    result.rgba = ba_imaging::editor_pixels::rotate_quarter(&result.rgba, w, angle == "90");
                    std::mem::swap(&mut result.width, &mut result.height);
                }
                _ => for p in result.rgba.as_chunks_mut::<4>().0 {
                    for (c, do_invert) in p.iter_mut().zip(invert) { if do_invert { *c = 1. - *c; } }
                },
            }
            result
        };
        if matches!(source, 2 | 3) {
            let index = frame(run.engine, t).unwrap_or_else(|| run.engine.value(h).map_or(1, |v| v.int("lastframe").max(1)));
            run.engine.image_editor_store_sequence_frame(h, index, Arc::new(result))?;
        } else {
            let bytes = encoded(&result, if float { "OPEN_EXR" } else { "PNG" }, 8)?;
            run.engine.image_editor_store_pixels(h, tnum, &bytes)?;
            run.engine.apidata_remember_pixels(h, tnum.unwrap_or(0), None, result);
        }
    }
    Ok("FINISHED")
}

pub(super) fn clip_copy(run: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = image_required(run.engine, t)?;
    let index=frame(run.engine,t).unwrap_or(1);
    let tile=active_tile(run.engine,h)?;
    let px=if let Some(space)=space(run.engine,t) {super::scopes::pixels(run,space,h,index,tile)?}
        else {image_user_pixels(run,h,Some(index),tile)?};
    let v = run.engine.value(h)?;
    let color = v.string("colorspace_settings.name");
    let as_render = v.int("flag") & (1 << 11) != 0 || v.int("source") == 5;
    let linear=color.starts_with("Linear") || v.int("source")==5 && px.depth>32;
    let associated=v.int("alpha_mode")==1 || v.int("source")==5 && px.depth>32;
    let managed=if matches!(color,"Non-Color"|"Raw") {px}
        else if as_render && (v.int("source")!=5 || px.depth>32) {
            Arc::new(codecs::colour_managed(run.engine.value(t.scene(run.engine)?)?,v.id_name(),
                Arc::unwrap_or_clone(px),linear,associated,false,"PNG").map_err(file_error)?)
        } else if linear {
            let mut pixels=Arc::unwrap_or_clone(px);
            for [r,g,b,a] in pixels.rgba.as_chunks_mut::<4>().0 {
                let scale=if associated && *a>0. {a.recip()} else {1.};
                for c in [r,g,b] {
                    let x=*c*scale;
                    *c=if x<=0.0031308 {12.92*x} else {1.055*x.powf(1./2.4)-0.055};
                }
            }
            Arc::new(pixels)
        } else {px};
    if !run.policy.confined() && !run.policy.rollback && run.commands.has_image_clipboard() {
        let png = codecs::encode_png_image_metadata(&managed,8,true).map_err(ShimError::value)?;
        run.commands.set_image_clipboard_png(&png).map_err(file_error)?;
    }
    run.engine.image_editor_copy(managed);
    Ok("FINISHED")
}

pub(super) fn clip_paste(run: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let bytes = if !run.policy.confined() && run.commands.has_image_clipboard() {
        run.commands.image_clipboard_png().map_err(file_error)?
    } else { None };
    let (bytes,decoded) = if let Some(bytes) = bytes {
        if !bytes.starts_with(b"\x89PNG\r\n\x1a\n") { return Err(ShimError::value("clipboard image is not PNG")); }
        let pixels=decode_bounded_image_pixels(&bytes)?;
        (bytes,Some(pixels))
    } else if let Some(px) = run.engine.image_editor_clipboard() {
        (codecs::encode_png_image_metadata(&px,8,true).map_err(ShimError::value)?,None)
    } else { return Ok("CANCELLED"); };
    let h = run.engine.create_packed_image("Clipboard", "", &bytes)?;
    run.engine.image_mark_painted(h, true);
    if let Some(decoded)=decoded {run.engine.apidata_remember_pixels(h,0,None,decoded);}
    set_active_image(run.engine, t, h, 1, 0)?;
    Ok("FINISHED")
}

fn fmt_for(path: &str) -> Rna<&'static str> {
    image_save_format_from_path(Path::new(path)).ok_or_else(|| ShimError::value("unknown image format"))
}

fn save_direct(run: &mut Run<'_>, t: &Targets, h: Handle, raw: &str, copy: bool, as_render: bool, relative: Option<bool>) -> Rna<()> {
    if run.policy.confined() { return Err(ShimError::unsupported("image file access denied in confined script")); }
    let v = run.engine.value(h)?;
    let tiled=v.int("source")==6;
    let as_render=as_render||v.int("source")==5;
    let scene=run.engine.value(t.scene(run.engine)?)?;
    let override_format=format_override(run.engine,t);
    let format=override_format.or_else(||scene.field("r.im_format"));
    let fmt=match image_save_format_from_path(Path::new(raw)) {
        Some(fmt)=>fmt,
        None if as_render=>match format.map_or(0,|f|f.int("imtype")) {
            17=>"PNG",
            4=>"JPEG",
            22=>"TIFF",
            23|28=>"OPEN_EXR",
            35=>"WEBP",
            _=>return Err(ShimError::value("unsupported scene image format")),
        },
        None=>image_save_format_from_path(Path::new(v.string("filepath"))).unwrap_or("PNG"),
    };
    let mut outputs=Vec::new();
    let mut views=Vec::new();
    if v.int("flag") & (1<<14)!=0 && v.int("views_format")==0 {
        let (stem,ext)=view_parts(raw);
        let base=scene_views(scene).find_map(|(_,suffix)|(!suffix.is_empty()).then(||stem.strip_suffix(suffix)).flatten()).unwrap_or(stem);
        for view in v.list("views") {
            let name=view.string("name");
            let suffix=scene_views(scene).find_map(|(n,s)|(n==name).then_some(s));
            views.push((name.to_owned(),match suffix {
                Some(suffix)=>format!("{base}{suffix}{ext}"),
                None=>format!("{base}_{name}{ext}"),
            }));
        }
    }
    let file_layers=v.int("source")==1&&v.int("type")==1;
    let exr_source=fmt=="OPEN_EXR"&&v.int("source")==1&&!as_render
        &&image_save_format_from_path(Path::new(v.string("filepath")))==Some("OPEN_EXR");
    let original_exr=exr_source&&relative.is_none()&&!run.engine.image_is_dirty(h);
    if file_layers && fmt!="OPEN_EXR" && !copy {
        return Err(ShimError::value("A layered OpenEXR must be saved as OpenEXR; use Save Copy to export a flat image"));
    }
    let layered=fmt=="OPEN_EXR"&&v.int("source")==5&&format.is_some_and(|f|f.int("imtype")==28);
    if file_layers&&fmt=="OPEN_EXR" {views.clear();}
    if layered&&format.is_some_and(|f|f.int("views_format")==0) {
        let (stem,ext)=view_parts(raw);
        let base=scene_views(scene).find_map(|(_,suffix)|(!suffix.is_empty()).then(||stem.strip_suffix(suffix)).flatten()).unwrap_or(stem);
        for pass in run.engine.image_editor_render_passes(h).unwrap_or_default() {
            let name=&pass.view;
            if !name.is_empty()&&!views.iter().any(|(found,_)|found==name) {
                let path=scene_views(scene).find(|(v,_)|v==name)
                    .map_or_else(||format!("{base}_{name}{ext}"),|(_,suffix)|format!("{base}{suffix}{ext}"));
                views.push((name.clone(),path));
            }
        }
    }
    let stereo=format.filter(|f|f.int("views_format")==1)
        .filter(|_|override_format.is_some()||v.int("source")==5)
        .and_then(|f|f.field("stereo3d_format")).map(codecs::Stereo::from_format)
        .or_else(||codecs::Stereo::from_image(v));
    let render_passes=run.engine.image_editor_render_passes(h).unwrap_or_default();
    let eyes=if stereo.is_some()&&v.int("source")==5 {
        let find=|name|render_passes.iter().find(|p|p.pass=="Combined"&&p.view==name).map(|p|Arc::clone(&p.pixels));
        Some([find("left").ok_or_else(||ShimError::missing("Render Result has no left view"))?,
            find("right").ok_or_else(||ShimError::missing("Render Result has no right view"))?])
    }else{None};
    let stereo=stereo.filter(|_|eyes.is_some()||v.list("views").count()>=2||codecs::Stereo::from_image(v).is_some());
    if stereo.is_some()&&!layered {views.clear();}
    let single=[(String::new(),raw.to_owned())];
    let paths=if views.is_empty() { &single[..] } else { &views };
    for (view,(name,raw)) in paths.iter().enumerate() {
    if fmt=="OPEN_EXR" && (file_layers||original_exr&&views.is_empty()&&stereo.is_none()) {
        let dest=crate::expand_path(raw,&run.engine.file_path()).map_err(file_error)?;
        outputs.push(Output::bytes(PathBuf::from(dest),super::file_exr::stored(run,h)?));
        continue;
    }
    if layered {
        let bytes=crate::handlers::render::encode_image_editor_exr(run.engine,h,format.unwrap(),
            (!name.is_empty()).then_some(name.as_str())).map_err(file_error)?;
        let dest=crate::expand_path(raw,&run.engine.file_path()).map_err(file_error)?;
        outputs.push(Output::bytes(PathBuf::from(dest),bytes));
        continue;
    }
    for tile in v.list("tiles").map(|t| Some(t.int("tile_number"))).take(if tiled { usize::MAX } else { 0 }).chain((!tiled).then_some(None)) {
        let dest = if let Some(tile) = tile {
            if !raw.contains("<UDIM>") && !raw.contains("<UVTILE>") { return Err(ShimError::value("saving a tiled image requires a UDIM/UVTILE path")); }
            raw.replace("<UDIM>", &tile.to_string()).replace("<UVTILE>", &format!("u{}_v{}", (tile - 1001) % 10 + 1, (tile - 1001) / 10 + 1))
        } else { raw.to_owned() };
        let dest = crate::expand_path(&dest, &run.engine.file_path()).map_err(file_error)?;
        let px=if let Some(stereo)=stereo {
            let combined=if let Some([left,right])=&eyes {stereo.combine(left,right)}else{
                let left=image_user_view_pixels(run,h,frame(run.engine,t),tile,0)?;
                let right=image_user_view_pixels(run,h,frame(run.engine,t),tile,1)?;
                stereo.combine(&left,&right)
            };
            Arc::new(combined.map_err(ShimError::value)?)
        }else if file_layers && let Some(space)=space(run.engine,t) {
            super::scopes::pixels(run,space,h,frame(run.engine,t).unwrap_or(1),tile)?
        }else{image_user_view_pixels(run,h,frame(run.engine,t),tile,view)?};
        let bytes = if as_render {
            let color = v.string("colorspace_settings.name");
            let float = px.depth > 32;
            codecs::encode_as_render(run.engine.value(t.scene(run.engine)?)?, v.id_name(), Arc::unwrap_or_clone(px), color.starts_with("Linear") || float,
                v.int("alpha_mode") == 1, matches!(color, "Non-Color" | "Raw"), fmt, None).map_err(file_error)?
        }else if exr_source && stereo.is_none() && views.is_empty() && relative.is_some() {
            file_exr::encode_flat_pixels(&px,&file_exr::stored(run,h)?)?
        }else if fmt == "PNG" {
            codecs::encode_png_image_compression(&px, if px.depth > 32 {16} else {8},
                px.depth != 24 && px.depth != 96, override_format.map_or(15, |f| f.int("compress")))
                .map_err(ShimError::value)?
        }else{encoded(&px,fmt,if px.depth>32 {16}else{8})?};
        outputs.push(Output::bytes(PathBuf::from(dest), bytes));
    }
    }
    let jail = Arc::clone(&run.jail);
    let mut files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&jail));
    for o in &mut outputs { o.path = files.destination(&o.path).map_err(file_error)?; }
    let path = if let Some(relative) = relative.filter(|_| !copy) {
        let absolute = crate::expand_path(raw, &run.engine.file_path()).map_err(file_error)?;
        let absolute = files.locate(Path::new(&absolute)).map_err(file_error)?;
        let blend = run.engine.file_path();
        let base = Path::new(&blend).parent().filter(|p| !p.as_os_str().is_empty());
        if relative && let Some(path) = base.and_then(|p| absolute.strip_prefix(p).ok()) {
            format!("//{}", path.display())
        } else { absolute.to_string_lossy().into_owned() }
    } else { raw.to_owned() };
    if !copy {
        run.engine.image_editor_finish_save(h,&path,relative.is_some())?;
        for (_,raw) in &mut views {
            let absolute=crate::expand_path(raw,&run.engine.file_path()).map_err(file_error)?;
            let absolute=files.locate(Path::new(&absolute)).map_err(file_error)?;
            *raw=stored_path(run.engine,raw,&absolute,relative.unwrap_or(raw.starts_with("//")));
        }
        if !views.is_empty() { run.engine.image_editor_set_views(h,&views,true)?; }
    }
    files.publish(outputs).map_err(file_error)
}

fn save_image(run: &mut Run<'_>, t: &Targets, h: Handle) -> Rna<bool> {
    let source = run.engine.value(h)?.int("source");
    if matches!(source, 2 | 3 | 5) { return Ok(false); }
    let raw = run.engine.image_filepath(h)?;
    let packed = run.engine.value(h)?.ptr("packedfiles.first") != 0 && !run.engine.image_is_ephemeral_packed(h);
    if packed {
        run.engine.image_clear_dirty(h,true);
    } else if raw.is_empty() {
        return Err(ShimError::value("Could not write image: no file path"));
    }
    else { save_direct(run, t, h, &raw, false, false, None)?; }
    Ok(true)
}

pub(super) fn save<const OP: u8>(run: &mut Run<'_>, k: &Kw, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    if OP == 2 {
        let mut ok = false;
        for h in run.engine.items(Kind::Image) {
            if run.engine.image_is_dirty(h) { ok |= save_image(run, t, h)?; }
        }
        return Ok(if ok { "FINISHED" } else { "CANCELLED" });
    }
    let h = image_required(run.engine, t)?;
    if OP == 0 {
        let v=run.engine.value(h)?;
        if t.invoked() && run.engine.image_filepath(h)?.is_empty()
            && (v.ptr("packedfiles.first")==0 && v.ptr("packedfile")==0 || run.engine.image_is_ephemeral_packed(h))
        { return Ok("INTERFACE"); }
        return Ok(if save_image(run,t,h)? {"FINISHED"} else {"CANCELLED"});
    }
    if OP == 1 {
        let raw = operator_string(k, "filepath", "")?;
        if t.invoked() && !k.contains_key("filepath") { return Ok("INTERFACE"); }
        let copy=operator_bool(k,"copy",run.engine.value(h)?.int("source")==5)?;
        if raw.is_empty() {
            if !copy { run.engine.image_editor_discard_packed_files(h)?; }
            return Ok("FINISHED");
        }
        let as_render = operator_bool(k, "save_as_render", false)?;
        let relative = operator_bool(k, "relative_path", true)?;
        let allow_tokens = operator_bool(k, "allow_path_tokens", true)?;
        if !allow_tokens && run.engine.value(h)?.int("source") == 6 {
            return Err(ShimError::value("a tiled image requires path tokens"));
        }
        save_direct(run, t, h, raw, copy, as_render, Some(relative))?;
        return Ok("FINISHED");
    }
    if run.engine.value(h)?.int("source") != 2 { return Err(ShimError::value("Can only save sequence on image sequences")); }
    let frames = run.engine.image_editor_sequence_frames(h);
    if frames.is_empty() { reports.push("No images have been changed".to_owned()); return Ok("CANCELLED"); }
    if run.policy.confined() { return Err(ShimError::unsupported("sequence file access denied in confined script")); }
    let mut outputs = Vec::with_capacity(frames.len());
    for (i, px) in frames {
        let raw = apidata::image_raw_path(run.engine, h, i, None)?;
        let path = crate::expand_path(&raw, &run.engine.file_path()).map_err(file_error)?;
        outputs.push(Output::bytes(PathBuf::from(path), encoded(&px, fmt_for(&raw)?, 8)?));
    }
    let mut files = SessionFiles::new(Journal::Run(run.commands.files()), Some(&run.jail));
    for o in &mut outputs { o.path = files.destination(&o.path).map_err(file_error)?; }
    files.publish(outputs).map_err(file_error)?;
    run.engine.image_editor_clear_sequence(h);
    Ok("FINISHED")
}

pub(super) fn match_movie(run: &mut Run<'_>, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(h) = active_image(run.engine, t).or_else(|| t.member("texture").and_then(|v| run.engine.ptr(v, "image").ok().flatten())) else { return Ok("CANCELLED"); };
    let Some(owner) = user_owner(run.engine, t) else { return Ok("CANCELLED"); };
    if run.engine.value(h)?.int("source") != 3 { return Ok("CANCELLED"); }
    let path = source_path(run, &run.engine.image_filepath(h)?, "movie length")?;
    let info = apidata::movie_info(&path)?;
    let u = run.engine.value(owner)?;
    let scene = t.scene(run.engine)?;
    let f = run.engine.value(scene)?.int("r.cfra") - u.int("iuser.sfra") + 1;
    let n = i64::from(info.frames).max(1);
    let frame = if u.int("iuser.cycl") != 0 { (f - 1).rem_euclid(n) + 1 } else { f.clamp(1, n) };
    run.engine.image_editor_movie_length(owner, n, frame + u.int("iuser.offset"))?;
    Ok("FINISHED")
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn png_round_trip_keeps_bottom_up_rgba_and_pixel_density() {
        let mut px = ImagePixels::new(1, 2, vec![1., 0., 0., 0., 0., 1., 0., 1.]).unwrap();
        px.resolution = [11811.,5906.];
        let result = decode_bounded_image_pixels(&encoded(&px, "PNG", 8).unwrap()).unwrap();
        assert_eq!([result.width, result.height], [1,2]);
        assert_eq!(result.rgba,px.rgba);
        assert_eq!(result.resolution,px.resolution);
    }

    #[test]
    fn tile_pattern_preserves_nonterminal_suffix() {
        assert_eq!(tile_token("body.1012.roughness.png"), Some(("body.", "<UDIM>", ".roughness.png")));
        assert_eq!(tile_token("body_u2_v3.png"), Some(("body_", "<UVTILE>", ".png")));
        assert_eq!(uv_tile("u2_v3"), Some(1022));
        assert_eq!(tile_token("body.0012.png"), None);
    }
}
