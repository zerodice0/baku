use super::*;
use std::{collections::{BTreeMap, BTreeSet}, fs, io::Write, path::{Path, PathBuf}, process::{Command, Stdio}};

pub(super) fn source_path(engine: &NativeEngine, raw: &str) -> PathBuf {
    let Some(relative) = raw.strip_prefix("//") else { return raw.into(); };
    let document = PathBuf::from(engine.file_path());
    document.parent().unwrap_or_else(|| Path::new("")).join(relative)
}

pub(super) fn input(run: &Run<'_>, raw: &str) -> Rna<PathBuf> {
    run.jail.resolve("read", &source_path(run.engine, raw).to_string_lossy(), false)
        .map_err(ShimError::invalid)
}

pub(super) fn output(run: &Run<'_>, raw: &str) -> Rna<PathBuf> {
    run.jail.output("render", &source_path(run.engine, raw).to_string_lossy())
        .map_err(|e| ShimError::invalid(e.message))
}

pub(super) fn image_suffix(format: &str, extension: bool) -> Option<&'static str> {
    extension.then(|| operator::image_extension(format)).flatten()
}

pub(super) fn play(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(run.engine)?;
    let data = run.engine.value(scene)?;
    let base = run.engine.get_json(scene, "render.filepath")?;
    let base = base.as_str().unwrap_or_default();
    let format = run.engine.get_json(scene, "render.image_settings.file_format")?;
    let extension = run.engine.get_json(scene, "render.use_file_extension")?;
    let is_movie = format.as_str() == Some("FFMPEG");
    let preview = data.int("r.flag") & 1 != 0;
    let [start, end] = (if preview { ["r.psfra", "r.pefra"] } else { ["r.sfra", "r.efra"] })
        .map(|field| data.int(field) as i32);
    let rate = f64::from(data.int("r.frs_sec") as i32) / f64::from(data.float("r.frs_sec_base"));
    if !rate.is_finite() || rate <= 0. {
        return Err(ShimError::value("invalid output frame rate"));
    }
    let view = if data.int("r.im_format.views_format") == 0 {
        ba_core::dom::render::active_render_view(Some(data))
            .and_then(|name| data.list("r.views").find(|view| view.string("name") == name))
            .map_or("",|view| view.string("suffix"))
    } else { "" };
    let preset = run.engine.with_user_preferences(|prefs| Ok(prefs.int(prefs.root(),"anim_player_preset").unwrap_or(0)))?;
    let mut command = match preset {
        0 => Command::new("ffplay"),
        2 => Command::new("djv"),
        3 => Command::new("framecycler"),
        4 => Command::new("rv"),
        5 => Command::new("mplayer"),
        50 => {
            if run.policy.confined() {
                return Err(ShimError::unsupported("A file-carried script cannot launch the configured animation player"));
            }
            let player = run.engine.with_user_preferences(|prefs| Ok(prefs.text(prefs.root(),"anim_player").unwrap_or("").to_owned()))?;
            if player.is_empty() { return Err(ShimError::value("No custom animation player is configured")); }
            Command::new(player)
        }
        _ => return Err(ShimError::value("invalid animation player preference")),
    };
    if preset == 0 { command.args(["-hide_banner", "-loglevel", "error", "-autoexit"]); }
    let mut playlist = String::from("ffconcat version 1.0\n");
    let mut enqueue = |path: &Path, duration: Option<f64>| -> Rna<()> {
        let path = path.to_string_lossy();
        if path.contains(['\n', '\r']) { return Err(ShimError::value("rendered path contains a line break")); }
        playlist.push_str("file 'file:");
        playlist.push_str(&path.replace('\'', "'\\''"));
        playlist.push_str("'\n");
        if let Some(duration) = duration {
            playlist.push_str("duration ");
            playlist.push_str(&duration.to_string());
            playlist.push('\n');
        }
        Ok(())
    };
    let mut staging = None;
    let mut movie = None;
    if is_movie {
        let kind = data.int("r.ffcodecdata.type");
        let name = operator::movie_output_name(base,start,end,kind,extension.as_bool().unwrap_or(true))
            .ok_or_else(|| ShimError::value("invalid movie format"))?;
        let name = operator::output_view_suffix(&name,view);
        let autosplit = data.int("r.ffcodecdata.flags") & (1 << 1) != 0;
        if autosplit {
            let mut count = 0;
            let mut first = None;
            for index in 0.. {
                let path = operator::movie_split_name(Path::new(&name),index,view);
                let part = input(run,&path.to_string_lossy())?;
                if !part.is_file() {
                    if index == 0 { warnings.push(format!("File '{}' not found", part.display())); }
                    break;
                }
                count += 1;
                enqueue(&part,None)?;
                if first.is_none() { first = Some(part); }
            }
            if preset != 0 && count == 1 { movie = first; }
            if preset != 0 && count > 1 {
                let stage = playback_staging(run)?;
                let file = operator::movie_output_name("preview",start,end,kind,true).expect("validated movie container");
                let path = stage.path().join(file);
                let manifest = stage.path().join("parts.ffconcat");
                fs::write(&manifest,&playlist).map_err(invalid_cache)?;
                let result = Command::new("ffmpeg")
                    .args(["-hide_banner","-loglevel","error","-nostdin","-f","concat","-safe","0","-protocol_whitelist","file","-i"])
                    .arg(&manifest).args(["-map","0:v:0","-map","0:a?","-codec","copy"])
                    .arg(&path).output().map_err(invalid_cache)?;
                if !result.status.success() {
                    return Err(ShimError::invalid(format!("Cannot join rendered movie parts: {}",String::from_utf8_lossy(&result.stderr).trim())));
                }
                staging = Some(stage);
                movie = Some(path);
            }
        } else {
            let video = input(run, &name)?;
            if !video.is_file() {
                warnings.push(format!("File '{}' not found", video.display()));
                return Ok("CANCELLED");
            }
            movie = Some(video);
        }
    } else {
        let suffix = image_suffix(format.as_str().unwrap_or("PNG"), extension.as_bool().unwrap_or(true));
        let step = data.int("r.frame_step").max(1) as usize;
        let mut first = None;
        let mut mplayer_list = String::new();
        for frame in (start..=end).step_by(step) {
            let path = input(run, &operator::output_view_suffix(&operator::output_name(base, Some(frame), suffix),view))?;
            if !path.is_file() {
                if frame == start { warnings.push(format!("File '{}' not found", path.display())); }
                continue;
            }
            if preset == 0 { enqueue(&path,Some(step as f64/rate))?; }
            else {
                if preset == 5 {
                    let name = path.to_str().ok_or_else(|| ShimError::value("rendered paths must be UTF-8"))?;
                    if name.contains(['\n','\r']) { return Err(ShimError::value("rendered path contains a line break")); }
                    mplayer_list.push_str(name);
                    mplayer_list.push('\n');
                }
                if first.is_none() { first = Some(path); }
            }
        }
        if preset != 0 {
            let Some(file) = first else { return Ok("CANCELLED"); };
            match preset {
                2 => { command.arg(file).args(["-speed",&rate.to_string()]); }
                3 => { command.arg(file).arg(format!("{start}-{end}")); }
                4 => { command.args(["-fps",&rate.to_string(),"-play"]).arg(file); }
                5 => {
                    let stage = playback_staging(run)?;
                    let path = stage.path().join("frames.txt");
                    fs::write(&path,mplayer_list).map_err(invalid_cache)?;
                    command.arg(format!("mf://@{}",path.display()))
                        .args(["-mf",&format!("fps={:.4}",rate/step as f64),"-loop","0","-really-quiet","-fs"]);
                    staging = Some(stage);
                }
                _ => { command.arg(file); }
            }
            return launch(command,None,staging);
        }
    }
    if let Some(video) = movie {
        match preset {
            2 => { command.arg(video).args(["-speed",&rate.to_string()]); }
            3 => { command.arg(video).arg(format!("{start}-{end}")); }
            4 => { command.args(["-fps",&rate.to_string(),"-play"]).arg(video); }
            5 => { command.arg(video).args(["-loop","0","-really-quiet","-fs"]); }
            _ => { command.arg(video); }
        }
        return launch(command,None,staging);
    }
    if playlist == "ffconcat version 1.0\n" { return Ok("CANCELLED"); }
    command.args(["-f","concat","-safe","0","-protocol_whitelist","pipe,file","-i","pipe:0"]);
    launch(command,Some(playlist),None)
}

fn playback_staging(run: &Run<'_>) -> Rna<tempfile::TempDir> {
    let path = output(run,".baku-playback")?;
    tempfile::Builder::new().prefix(".baku-playback-")
        .tempdir_in(path.parent().ok_or_else(|| ShimError::value("playback path has no parent"))?).map_err(invalid_cache)
}

fn launch(mut command: Command, playlist: Option<String>, staging: Option<tempfile::TempDir>) -> Rna<&'static str> {
    let mut child = command.stdin(if playlist.is_some() { Stdio::piped() } else { Stdio::null() })
        .spawn().map_err(|e| {
            let argv = std::iter::once(command.get_program()).chain(command.get_args()).collect::<Vec<_>>();
            ShimError::new(ba_core::dom::BA_ERR_BLENDER, ba_core::dom::RNA_ERROR,
                format!("Couldn't run external animation player with command {argv:?}\n{e}"))
        })?;
    std::thread::spawn(move || {
        if let (Some(mut stdin),Some(playlist)) = (child.stdin.take(),playlist) { let _ = stdin.write_all(playlist.as_bytes()); }
        let _ = child.wait();
        drop(staging);
    });
    Ok("FINISHED")
}

thread_local! {
    static ACTIVE_PRESET: std::cell::RefCell<String> = const { std::cell::RefCell::new(String::new()) };
}

pub(super) fn preset(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let remove_active = operator_bool(k, "remove_active", false)?;
    let remove = remove_active || operator_bool(k, "remove_name", false)?;
    if t.invoked() && !remove { return Ok("INTERFACE"); }
    let original = if remove_active { ACTIVE_PRESET.with(|name| name.borrow().clone()) } else { text(k, "name")?.to_owned() };
    if original.trim().is_empty() { return Ok(if remove { "CANCELLED" } else { "FINISHED" }); }
    let safe = original.trim().chars().map(|ch| {
        if " !@#$%^&*(){}:\";'[]<>,.\\/?".contains(ch) { '_' } else { ch }
    }).collect::<String>().to_lowercase();
    let name = safe.trim_matches('_');
    if name.is_empty() { return Ok("CANCELLED"); }
    let file = format!("presets/render/{name}.py");
    if remove {
        let path = output(run, &file)?;
        match fs::remove_file(path) {
            Ok(()) => ACTIVE_PRESET.with(|name| name.borrow_mut().clear()),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok("CANCELLED"),
            Err(e) => return Err(ShimError::invalid(e.to_string())),
        }
    } else {
        let scene = t.scene(run.engine)?;
        let mut preset = String::from("import bpy\nscene = bpy.context.scene\n\n");
        for name in ["fps", "fps_base", "pixel_aspect_x", "pixel_aspect_y", "resolution_percentage", "resolution_x", "resolution_y"] {
            use std::fmt::Write;
            let key = format!("render.{name}");
            let value = run.engine.get_json(scene, &key)?;
            let _ = writeln!(preset, "scene.{key} = {value}");
        }
        let path = output(run, &file)?;
        fs::create_dir_all(path.parent().unwrap_or_else(|| Path::new("."))).and_then(|()| fs::write(&path, preset))
            .map_err(|e| ShimError::invalid(e.to_string()))?;
        ACTIVE_PRESET.with(|name| *name.borrow_mut() = original);
    }
    Ok("FINISHED")
}

const XYZ_TO_LINEAR: &str = "3.241_-1.537_-0.4986_0_-0.9692_1.876_0.04156_0_0.05563_-0.204_1.057_0";

fn invalid_cache(error: std::io::Error) -> ShimError { ShimError::invalid(error.to_string()) }

fn cache_sources(run: &Run<'_>, sequences: bool) -> Rna<BTreeMap<PathBuf, BTreeSet<(String, &'static str)>>> {
    let document = run.engine.document();
    let mut trees = Vec::new();
    trees.extend(document.ids("NT"));
    for code in ["MA", "WO", "LA"] {
        trees.extend(document.ids(code).filter_map(|owner| owner.follow("nodetree")));
    }
    let mut paths = BTreeMap::<_, BTreeSet<_>>::new();
    let mut seen = BTreeSet::new();
    for tree in trees.into_iter().filter(|tree| tree.int("type") == 0) {
        for image in tree.list("nodes").filter_map(|node| node.follow("id")).filter(|id| id.ty() == "Image") {
            if !seen.insert(image.old()) || image.ptr("packedfiles.first") != 0 || image.ptr("packedfile") != 0 { continue; }
            let raw = image.string("filepath");
            if raw.is_empty() { continue; }
            let color = image.string("colorspace_settings.name");
            let alpha = match image.int("alpha_mode") { 0 => "unassociated", 1 => "associated", 2 => "channel_packed", 3 => "ignore", _ => "auto" };
            let mut insert = |file: &str| -> Rna<()> {
                let path = input(run, file)?;
                if path.is_file() { paths.entry(path).or_default().insert((color.to_owned(), alpha)); }
                Ok(())
            };
            match image.int("source") {
                1 => insert(raw)?,
                2 if sequences => {
                    let path = input(run, raw)?;
                    let Some(stem) = path.file_stem().and_then(|s| s.to_str()) else { continue; };
                    let prefix = stem.trim_end_matches(|c: char| c.is_ascii_digit());
                    if prefix == stem { insert(raw)?; continue; }
                    let digits = stem.len() - prefix.len();
                    if let Some(entries) = path.parent().and_then(|p| fs::read_dir(p).ok()) {
                        for entry in entries.filter_map(Result::ok) {
                            let other = entry.path();
                            if other.extension() == path.extension() && other.file_stem().and_then(|s| s.to_str())
                                .and_then(|s| s.strip_prefix(prefix)).is_some_and(|s| s.len() == digits && s.bytes().all(|b| b.is_ascii_digit()))
                            { insert(&other.to_string_lossy())?; }
                        }
                    }
                }
                6 => {
                    for tile in image.list("tiles") {
                        let n = tile.int("tile_number");
                        if n < 1001 { continue; }
                        let path = raw.replace("<UDIM>", &n.to_string()).replace("<UVTILE>", &format!("u{}_v{}", (n - 1001) % 10 + 1, (n - 1001) / 10 + 1));
                        insert(&path)?;
                    }
                }
                _ => {}
            }
        }
    }
    Ok(paths)
}

fn cache_preference(run: &Run<'_>) -> Rna<PathBuf> {
    run.engine.with_user_preferences(|prefs| {
        let path = prefs.text(prefs.root(), "texture_cachedir").unwrap_or("");
        Ok(PathBuf::from(path))
    })
}

fn cache_path(source: &Path, directory: &Path, color: &str, alpha: &str) -> Option<PathBuf> {
    let base = source.file_name()?.to_str()?;
    let parent = source.parent()?;
    let data = matches!(color, "Non-Color" | "Raw" | "Data" | "__data");
    let color = if data { "data" } else { color };
    let mut key = format!("xyz_to_scene_linear:{XYZ_TO_LINEAR}colorspace:{color}alpha:{alpha}format:plain");
    if directory.is_absolute() {
        let mut src = source.components().peekable();
        let mut dst = directory.components().peekable();
        while src.peek().is_some() && src.peek() == dst.peek() { src.next(); dst.next(); }
        let relative: PathBuf = dst.map(|_| std::path::Component::ParentDir).chain(src).collect();
        key.push_str("filepath:");
        key.push_str(&relative.to_string_lossy().replace('\\', "/"));
    }
    let md5 = md5::compute(key.as_bytes());
    Some(parent.join(directory).join(format!("{base}.0-{md5:X}.tx")))
}

pub(super) fn generate_cache(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let files = cache_sources(run, t.invoked() || operator_bool(k, "generate_sequences", true)?)?;
    let directory = cache_preference(run)?;
    let default = Path::new("blender_tx");
    let directory = if directory.as_os_str().is_empty() { default } else { directory.as_path() };
    let mut pending = Vec::new();
    for (source, settings) in files {
        for (color, alpha) in settings {
            let Some(dest) = cache_path(&source, directory, &color, alpha) else { continue; };
            let mtime = |path: &Path| fs::metadata(path).and_then(|m| m.modified()).ok();
            let current = |path: &Path| mtime(path).zip(mtime(&source)).is_some_and(|(out,src)| out >= src);
            if current(&output(run, &dest.to_string_lossy())?) { continue; }
            if directory != default && let Some(fallback) = cache_path(&source, default, &color, alpha)
                && input(run, &fallback.to_string_lossy()).is_ok_and(|path| current(&path))
            { continue; }
            if t.invoked() { return Ok("INTERFACE"); }
            let dest = output(run, &dest.to_string_lossy())?;
            let parent = dest.parent().ok_or_else(|| ShimError::value("texture cache output has no directory"))?;
            fs::create_dir_all(parent).map_err(invalid_cache)?;
            let stage = tempfile::Builder::new().prefix(".baku-tx-").tempdir_in(parent).map_err(invalid_cache)?;
            let staged = stage.path().join("image.tx");
            pending.push((source.clone(),dest,color,alpha,stage,staged));
        }
    }
    let mut count = 0;
    if let Some(first) = pending.first() {
        let worker = ba_core::cycles_live::discover_binary(Path::new(""))
            .map_err(|error| ShimError::new(ba_core::dom::BA_ERR_IO, ba_core::dom::RNA_ERROR,
                format!("Failed to start Cycles texture cache worker: {error}")))?;
        let manifest = first.4.path().join("textures.json");
        let jobs: Vec<_> = pending.iter().map(|(source,_,color,alpha,_,staged)| (source,staged,color,alpha)).collect();
        serde_json::to_writer(fs::File::create(&manifest).map_err(invalid_cache)?, &jobs)
            .map_err(|error| ShimError::invalid(error.to_string()))?;
        let result = Command::new(worker).arg("--generate-texture-cache").arg(&manifest)
            .stdin(std::process::Stdio::null()).output().map_err(invalid_cache)?;
        if !result.status.success() {
            return Err(ShimError::invalid(String::from_utf8_lossy(&result.stderr).trim()));
        }
        let statuses: Vec<bool> = serde_json::from_slice(&result.stdout)
            .map_err(|error| ShimError::invalid(format!("Invalid Cycles texture cache response: {error}")))?;
        if statuses.len() != pending.len() {
            return Err(ShimError::invalid("Incomplete Cycles texture cache response"));
        }
        for ((source,dest,_,_,_stage,staged),success) in pending.into_iter().zip(statuses) {
            if success {
                ba_protocol::platform::replace_file(&staged,&dest).map_err(invalid_cache)?;
                count += 1;
            } else {
                warnings.push(format!("Could not generate texture cache for '{}'",source.display()));
            }
        }
    }
    warnings.push(format!("Generated {count} tx files"));
    Ok("FINISHED")
}

pub(super) fn clear_cache(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let files = cache_sources(run, true)?;
    let preference = cache_preference(run)?;
    let default = Path::new("blender_tx");
    let cache_dirs: Vec<_> = if preference.as_os_str().is_empty() || preference == default {
        vec![default]
    } else { vec![preference.as_path(), default] };
    let mut count = 0;
    let mut removed = BTreeSet::new();
    for (source, settings) in &files {
        let Some(base) = source.file_name().and_then(|s| s.to_str()) else { continue; };
        let Some(parent) = source.parent() else { continue; };
        for &directory in &cache_dirs {
            let folder = output(run, &parent.join(directory).to_string_lossy())?;
            let Ok(entries) = fs::read_dir(folder) else { continue; };
            let exact: BTreeSet<_> = if directory.is_absolute() {
                settings.iter().filter_map(|(color,alpha)| cache_path(source,directory,color,alpha))
                    .filter_map(|path| path.file_name().map(std::ffi::OsStr::to_owned)).collect()
            } else { BTreeSet::new() };
            for entry in entries.filter_map(Result::ok) {
                if directory.is_absolute() && !exact.contains(&entry.file_name()) { continue; }
                if !entry.file_type().is_ok_and(|kind| kind.is_file()) { continue; }
                let path = entry.path();
                if files.contains_key(&path) { continue; }
                let Some((version, hash)) = path.file_name().and_then(|s| s.to_str())
                    .and_then(|s| s.strip_prefix(base)).and_then(|s| s.strip_prefix('.'))
                    .and_then(|s| s.strip_suffix(".tx")).and_then(|s| s.split_once('-')) else { continue; };
                if version.is_empty() || !version.bytes().all(|b| b.is_ascii_digit()) || hash.len() != 32 || !hash.bytes().all(|b| b.is_ascii_hexdigit()) { continue; }
                let path = output(run, &path.to_string_lossy())?;
                if files.contains_key(&path) { continue; }
                if t.invoked() { return Ok("INTERFACE"); }
                if !removed.insert(path.clone()) { continue; }
                match fs::remove_file(&path) {
                    Ok(()) => count += 1,
                    Err(error) => warnings.push(format!("{}: {error}", path.display())),
                }
            }
        }
    }
    if t.invoked() { return Ok("CANCELLED"); }
    warnings.push(format!("Deleted {count} tx files"));
    Ok("FINISHED")
}
