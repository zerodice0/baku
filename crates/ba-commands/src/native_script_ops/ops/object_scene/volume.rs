use super::*;
use std::{io, path::Path};

fn inspect(path: &Path, worker: Option<&Path>) -> io::Result<(bool, bool)> {
    let worker = worker.ok_or_else(|| io::Error::other("OpenVDB decoder not installed"))?;
    let output = std::process::Command::new(worker).arg("--inspect-vdb").arg(path).output()?;
    let result = String::from_utf8_lossy(&output.stdout);
    match result.lines().find_map(|line| line.strip_prefix("BAVDBINSPECT ")) {
        Some("OK 0 0") if output.status.success() => Ok((false, false)),
        Some("OK 1 0") if output.status.success() => Ok((true, false)),
        Some("OK 0 1") if output.status.success() => Ok((false, true)),
        Some("OK 1 1") if output.status.success() => Ok((true, true)),
        Some("UNAVAILABLE") => Err(io::Error::other("this worker was built without OpenVDB")),
        Some(status) => Err(io::Error::other(status.strip_prefix("ERROR ").unwrap_or(status).to_owned())),
        None if output.status.code().is_none() => Err(io::Error::other("OpenVDB decoder terminated")),
        None => Err(io::Error::other("installed worker does not support OpenVDB decoding")),
    }
}

fn frame_number(name: &str) -> Option<((&str, &str), i32)> {
    let dot = name.rfind('.').unwrap_or(name.len());
    let end = name.as_bytes()[..dot].iter().rposition(u8::is_ascii_digit)? + 1;
    let start = name.as_bytes()[..end].iter().rposition(|v| !v.is_ascii_digit()).map_or(0, |i| i + 1);
    Some(((&name[..start], &name[end..]), name[start..end].parse().ok()?))
}

pub(in super::super) fn import(r: &mut Run<'_>, args: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let filepath = text(args, "filepath", "")?;
    let dir = text(args, "directory", "")?;
    let relative = flag(args, "relative_path", true)?;
    let sequence = flag(args, "use_sequence_detection", true)?;
    let mut place_at = super::super::object_author::placement(r.engine, args, t)?;
    place_at.scale = None;
    let mut files = Vec::new();
    if let Some(items) = args.get("files") {
        for item in items.as_array().ok_or_else(|| ShimError::value("files expects a file list"))? {
            let name = item.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("files expects entries with a name"))?;
            let mut components = Path::new(name).components();
            if !matches!(components.next(), Some(std::path::Component::Normal(_))) || components.next().is_some() {
                return Err(ShimError::value("volume file list entries must be file names"));
            }
            files.push(name);
        }
    }
    let mut ranges = Vec::new();
    if files.is_empty() {
        if filepath.is_empty() {
            return if t.invoked() && !args.contains_key("filepath") {
                super::super::files_presets::select_volume(r, args, t)
            } else { Ok("CANCELLED") };
        }
        ranges.push((filepath.to_owned(), 1, 0));
    } else {
        let dir = if dir.is_empty() { Path::new(filepath).parent().unwrap_or(Path::new("")) } else { Path::new(dir) };
        let mut groups: Vec<(Option<(&str, &str)>, Vec<(i32, &str)>)> = Vec::new();
        for name in files {
            if let Some((key, frame)) = sequence.then(|| frame_number(name)).flatten() {
                if groups.last().is_none_or(|(previous, _)| *previous != Some(key)) { groups.push((Some(key), Vec::new())); }
                groups.last_mut().unwrap().1.push((frame, name));
            } else { groups.push((None, vec![(0, name)])); }
        }
        for (_, mut group) in groups {
            group.sort_by_key(|&(frame, _)| frame);
            let (first, name) = group[0];
            let length = group.iter().zip(i64::from(first)..).take_while(|((n, _), i)| i64::from(*n) == *i).count() as i32;
            ranges.push((dir.join(name).to_string_lossy().into_owned(), length, first.saturating_sub(1)));
        }
    }
    let worker = ba_core::cycles_live::discover_worker(&[]).ok();
    let mut imported = false;
    for (raw, length, offset) in ranges {
        let name = Path::new(&raw).file_stem().and_then(|name| name.to_str()).unwrap_or("Volume");
        let resolved = match super::super::super::rna::resolve_caller_media_path(r, &raw, "object.volume_import") {
            Ok(path) => path,
            Err(err) => { warnings.push(format!("Volume {name:?} failed to load: {err}")); continue; }
        };
        let y_up = match inspect(&resolved, worker.as_deref()) {
            Ok((_, true)) => { warnings.push(format!("Volume {name:?} contains points, only voxel grids are supported")); continue; }
            Ok((y_up, false)) => y_up,
            Err(err) => { warnings.push(format!("Volume {name:?} failed to load: {err}")); continue; }
        };
        let stored = if relative && raw.starts_with("//") { raw.clone() }
            else {
                r.engine.object_relative_file_path(&resolved.to_string_lossy(), relative && !r.engine.file_path().is_empty())
            };
        let volume = r.engine.create(Kind::Volume, name)?;
        r.engine.set_volume_filepath(volume, &stored)?;
        r.engine.set_json(volume, "is_sequence", serde_json::json!(length > 1))?;
        r.engine.set_json(volume, "frame_start", serde_json::json!(1))?;
        r.engine.set_json(volume, "frame_duration", serde_json::json!(if length > 1 { length } else { 0 }))?;
        r.engine.set_json(volume, "frame_offset", serde_json::json!(if length > 1 { offset } else { 0 }))?;
        let object = super::super::object_author::place(r.engine, name, Some(volume), &place_at)?;
        if y_up {
            let mut angles = r.engine.value(object)?.floats::<3>("rot");
            angles[0] += std::f32::consts::FRAC_PI_2;
            r.engine.set_json(object, "rotation_euler", serde_json::json!(angles))?;
        }
        r.commands.media_imported(r.engine, Some(&resolved));
        imported = true;
    }
    Ok(status(imported))
}
