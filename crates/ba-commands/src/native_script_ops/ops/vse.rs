use super::*;
use super::data_blocks::operator_bool;
use ba_core::dom::vse::{NewStrip, bounds, fps};
use std::path::Path;

// Blender reports an import error after updating selection (and importing any other valid inputs).
pub(super) const MEDIA_REPORT: &str = "VSE_MEDIA_REPORT";

pub(super) const OPS: &[Op] = &[
    Op { id: "sequencer.image_strip_add", keys: MEDIA.split_at(1).1, poll: |e, _, _| e.active_scene().is_ok(), run: image },
    media_op("sequencer.movie_strip_add", movie),
    media_op("sequencer.sound_strip_add", sound),
    op(
        "sequencer.split",
        &["frame", "type", "side", "ignore_selection", "channel", "use_cursor_position", "all_channels", "only_selected", "ignore_connections"],
        split,
    ),
    op(
        "sequencer.cut",
        &["frame", "type", "side", "ignore_selection"],
        split,
    ),
    op("sequencer.delete", &["delete_data", "confirm"], delete),
    op("sequencer.duplicate", &["linked"], duplicate),
    op(
        "sequencer.move",
        &["frame_offset", "channel_offset"],
        move_strips,
    ),
    op("sequencer.trim", &["frame", "side"], trim),
    op("sequencer.meta_make", &[], meta_make),
    op("sequencer.meta_separate", &[], meta_separate),
    op("sequencer.gap_remove", &["all"], gap_remove),
    op("sequencer.swap", &["side"], swap),
    op("sequencer.set_range_to_strips", &["preview"], set_range),
    Op { id: "sequencer.retiming_key_add", keys: &["timeline_frame"], poll: super::sequencer_media::retiming_poll, run: retime_add },
    Op { id: "sequencer.retiming_reset", keys: &[], poll: super::sequencer_media::retiming_poll, run: retime_reset },
    Op { id: "sequencer.retiming_key_delete", keys: &["timeline_frame"], poll: super::sequencer_media::retiming_poll, run: retime_remove },
    Op { id: "sequencer.retiming_freeze_frame_add", keys: &["timeline_frame", "duration"], poll: super::sequencer_media::retiming_poll, run: retime_freeze },
    Op { id: "sequencer.retiming_transition_add", keys: &["timeline_frame", "duration"], poll: super::sequencer_media::retiming_poll, run: retime_transition },
    Op { id: "sequencer.retiming_segment_speed_set", keys: &["timeline_frame", "speed", "keep_retiming"], poll: super::sequencer_media::retiming_poll, run: retime_speed },
];

type RunOp =
    fn(&mut NativeEngine, &Map<String, Value>, &Targets, &mut Vec<String>) -> Rna<&'static str>;
const fn op(id: &'static str, keys: &'static [&'static str], run: RunOp) -> Op {
    Op {
        id,
        keys,
        poll: has_editor,
        run,
    }
}
const fn media_op(id: &'static str, run: RunOp) -> Op {
    Op { id, keys: MEDIA, poll: |e, _, _| e.active_scene().is_ok(), run }
}
const MEDIA: &[&str] = &[
    "filepath",
    "directory",
    "files",
    "frame_start",
    "frame_end",
    "channel",
    "relative_path",
    "fit_method",
    "stream_index",
    "sound",
    "use_framerate",
    "replace_sel",
    "overlap",
    "overlap_shuffle_override",
    "set_view_transform",
    "use_multiview",
    "use_performance_mode",
    "use_proxy",
    "filter_glob",
    "length",
    "check_existing",
    "filter_blender",
    "filter_backup",
    "filter_image",
    "filter_movie",
    "filter_python",
    "filter_font",
    "filter_sound",
    "filter_text",
    "filter_archive",
    "filter_btx",
    "filter_alembic",
    "filter_usd",
    "filter_obj",
    "filter_volume",
    "filter_blenlib",
    "filter_folder",
    "filemode",
    "display_type",
    "sort_method",
    "show_multiview",
    "hide_props_region",
    "move_strips_after_add",
    "overlap_mode",
    "skip_locked_or_muted_channels",
    "image_import_type",
    "use_sequence_detection",
    "use_placeholders",
    "adjust_playback_rate",
    "cache",
    "mono",
];

fn has_editor(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    e.active_scene()
        .and_then(|s| e.ptr(s, "sequence_editor"))
        .ok()
        .flatten()
        .is_some()
}
fn editor(e: &NativeEngine) -> Rna<Handle> {
    e.ptr(e.active_scene()?, "sequence_editor")?
        .ok_or_else(|| ShimError::missing("no sequence editor"))
}
fn list(e: &NativeEngine, owner: Handle) -> Rna<Vec<Handle>> {
    e.collection_items(owner, "strips")
}
fn selected(e: &NativeEngine, owner: Handle) -> Rna<Vec<Handle>> {
    Ok(list(e, owner)?
        .into_iter()
        .filter(|&s| {
            e.value(s)
                .is_ok_and(|v| v.int("flag") & 1 != 0 && v.int("flag") & (1 << 14) == 0)
        })
        .collect())
}
fn active(e: &NativeEngine) -> Rna<Handle> {
    e.ptr(editor(e)?, "active_strip")?
        .ok_or_else(|| ShimError::missing("no active strip"))
}
fn num(p: &Map<String, Value>, k: &str, default: i32) -> i32 {
    p.get(k)
        .and_then(Value::as_i64)
        .and_then(|n| n.try_into().ok())
        .unwrap_or(default)
}
fn mode<'a>(p: &'a Map<String, Value>, k: &str, default: &'a str) -> &'a str {
    p.get(k).and_then(Value::as_str).unwrap_or(default)
}
fn field(e: &NativeEngine, h: Handle, k: &str) -> Rna<i32> {
    Ok(e.get_json(h, k)?.as_f64().unwrap_or_default() as i32)
}
fn put(e: &mut NativeEngine, h: Handle, k: &str, n: i32) -> Rna<()> {
    e.set_json(h, k, json!(n))
}
fn finished() -> Rna<&'static str> {
    Ok("FINISHED")
}

fn image_groups(paths: &[String], import: &str) -> Rna<Vec<std::ops::Range<usize>>> {
    use super::sequencer_media::image_number;
    if import=="SEQUENCE" {return Ok(vec![0..paths.len()]);}
    if !matches!(import,"DETECT"|"INDIVIDUAL") {return Err(ShimError::value("invalid image import type"));}
    let parts=|i:usize| Path::new(&paths[i]).file_name().and_then(|s|s.to_str()).and_then(image_number);
    let mut groups=Vec::new();
    let mut first=0;
    while first<paths.len() {
        let mut end=first+1;
        if import=="DETECT" && let Some((head,tail,_,_))=parts(first) {
            while end<paths.len() && parts(end).is_some_and(|(h,t,_,_)|h==head&&t==tail) {end+=1;}
        }
        groups.push(first..end);
        first=end;
    }
    Ok(groups)
}

fn free_media_channel(e:&NativeEngine,owner:Handle,channel:i32,p:&Map<String,Value>)->Rna<i32>{
    let mut blocked=[false;129];
    if p.get("skip_locked_or_muted_channels")!=Some(&Value::Bool(false)) {
        for row in e.value(owner)?.list("channels").filter(|c|c.int("flag")&3!=0) {
            if let Some(slot)=blocked.get_mut(row.int("index") as usize){*slot=true;}
        }
    }
    (channel.clamp(1,128)..=128).find(|&c|!blocked[c as usize]).ok_or_else(||ShimError::range("no available strip channel"))
}

/// `load_data_init_from_operator` stores the path relative to the .blend unless told not to.
fn stored_media_path(e:&NativeEngine,p:&Map<String,Value>,raw:&str,path:&Path)->Rna<String>{
    if raw.starts_with("//") { return Ok(raw.to_owned()); }
    if p.get("relative_path")!=Some(&Value::Bool(false)) && let Some(relative)=super::sequencer_media::relative_to_blend(e,path) {
        return Ok(relative);
    }
    Ok(path.to_str().ok_or_else(||ShimError::value("media path is not UTF-8"))?.to_owned())
}

fn add_images(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,editor:Handle,owner:Handle,paths:&[String],mut start:i32,channel:i32,rate:f64,fit:&str)->Rna<&'static str>{
    use super::sequencer_media::image_number;
    let import=mode(p,"image_import_type","DETECT");
    if import=="SEQUENCE" && !p.get("files").and_then(Value::as_array).is_some_and(|a|!a.is_empty()){return Ok("CANCELLED");}
    let placeholders=import=="DETECT"&&p.get("use_placeholders")==Some(&Value::Bool(true));
    let groups=image_groups(paths,import)?;
    let mut added=Vec::new();
    for group in groups {
        let mut files=paths[group].iter().map(|raw| {
            let path=super::super::rna::resolve_operator_media_path(e,raw,"sequencer media")?;
            let name=path.file_name().and_then(|s|s.to_str()).ok_or_else(||ShimError::value("image filename is not UTF-8"))?.to_owned();
            Ok((raw,path,name))
        }).collect::<Rna<Vec<_>>>()?;
        if import=="DETECT" {files.sort_by_key(|(_,_,name)|image_number(name).map_or(0,|part|part.2));}
        let (raw,first,name)=&files[0];
        if files.iter().any(|(_,path,_)|path.parent()!=first.parent()) {
            return Err(ShimError::value("image sequence requires a shared directory"));
        }
        let (_,dimensions,_)=super::super::rna::vse::media_metadata(first,"IMAGE",rate)?;
        let numbered=if import=="DETECT"{image_number(name)}else{None};
        let names=if let Some((head,tail,first_frame,width))=numbered {
            let number=|name:&str|image_number(name).map_or(first_frame,|part|part.2);
            if placeholders {
                let last=number(&files[files.len()-1].2);
                if i64::from(last)-i64::from(first_frame)>=1_048_574{return Err(ShimError::range("image sequence exceeds Blender strip limits"));}
                (first_frame..=last).map(|n|format!("{head}{n:0width$}{tail}")).collect::<Vec<_>>()
            }else{
                files.iter().map(|(_,_,name)|format!("{head}{:0width$}{tail}",number(name))).collect()
            }
        }else{files.iter().map(|(_,_,name)|name.clone()).collect()};
        let duration=if names.len()==1 {
            num(p,"length",num(p,"frame_end",start.saturating_add(1)).saturating_sub(start)).max(1)
        }else{i32::try_from(names.len()).map_err(|_|ShimError::range("image sequence length"))?};
        let stored=&stored_media_path(e,p,raw,first)?;
        let end=start.saturating_add(duration);
        let channel=free_media_channel(e,owner,channel,p)?;
        let strip=e.vse_new_strip(owner,NewStrip{name,kind:"IMAGE",channel,start,length:duration,path:stored,dimensions,fit,..Default::default()})?;
        if names.len()>1 {
            let directory=e.value(strip)?.follow("data").map(|d|d.string("dirpath").to_owned()).unwrap_or_default();
            e.vse_replace_images(strip,&directory,&names.iter().map(String::as_str).collect::<Vec<_>>(),dimensions)?;
            e.vse_handles(strip,[start as f32,end as f32])?;
        }
        if p.get("replace_sel")!=Some(&Value::Bool(false)){e.set_ptr(editor,"active_strip",Some(strip))?;}
        added.push(strip);
        start=end;
    }
    if p.get("overlap")!=Some(&Value::Bool(true)) { super::sequencer_media::place_added_strips(e,t,&added,p)?; }
    finished()
}

fn media(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, kind: &str) -> Rna<&'static str> {
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let mut rate = fps(e.value(scene)?);
    let start = num(p, "frame_start", if t.invoked() { e.value(scene)?.int("r.cfra") as i32 } else { 0 });
    let channel = num(p, "channel", 1);
    let fit = if kind == "SOUND" {
        "ORIGINAL"
    } else {
        mode(p, "fit_method", "FIT")
    };
    let stream = num(p, "stream_index", 0);
    if !(0..=i32::from(i16::MAX)).contains(&stream) {
        return Err(ShimError::range("strip media stream index"));
    }
    let raw = mode(p, "filepath", "");
    let files = p.get("files").and_then(Value::as_array);
    let paths = if let Some(files) = files.filter(|files| !files.is_empty() && (raw.is_empty() || p.contains_key("directory"))) {
        let dir = mode(p, "directory", "");
        files.iter().filter_map(|f| f.get("name").and_then(Value::as_str))
            .filter(|name|!name.is_empty()).map(|f|Path::new(dir).join(f).to_string_lossy().into_owned()).collect()
    } else if !raw.is_empty() {
        vec![raw.to_owned()]
    } else {
        Vec::new()
    };
    if t.invoked() && paths.is_empty() { return Ok("INTERFACE"); }
    let editor = e.vse_editor_create(scene)?;
    let ed = e.vse_current_parent(editor)?;
    let move_after = p.get("move_strips_after_add") != Some(&Value::Bool(false));
    let replace = p.get("replace_sel") != Some(&Value::Bool(false));
    let adopt_rate = p.get("use_framerate").and_then(Value::as_bool)
        .unwrap_or(!t.invoked() || e.value(ed)?.ptr("seqbase.first") == 0);
    let adjust_rate = p.get("adjust_playback_rate") != Some(&Value::Bool(false));
    if move_after || replace {
        let flags = list(e, ed)?.into_iter().map(|s| e.value(s).map(|r| (s, r.int("flag"))))
            .collect::<Rna<Vec<_>>>()?.into_iter().filter(|&(_, flag)| flag & 7 != 0)
            .map(|(s, flag)| (s, flag & !7)).collect::<Vec<_>>();
        e.vse_strip_flag_updates(&flags)?;
        e.vse_retiming_selection(ed, true, &[])?;
    }
    if paths.is_empty() { return Ok("CANCELLED"); }
    if kind=="IMAGE" {return add_images(e,p,t,editor,ed,&paths,start,channel,rate,fit);}
    let mut start = start;
    let mut added = Vec::new();
    let mut load_errors = Vec::new();
    for raw in paths {
        let fail = if kind == "MOVIE" { "has no streams to load" } else { "could not be loaded" };
        let Some(path) = super::super::rna::try_operator_media_file(e, &raw, "sequencer media")? else {
            load_errors.push(format!("File '{raw}' {fail}"));
            continue;
        };
        let name = path.file_name().and_then(|s| s.to_str()).unwrap_or("Strip");
        let (length, dimensions, source_fps) = if kind=="MOVIE" {
            let Ok(info) = ba_edit::codec::movie_info_stream(&path, stream as u32) else {
                load_errors.push(format!("File '{raw}' {fail}"));
                continue;
            };
            if adopt_rate {
                e.vse_set_movie_frame_rate(scene, info.rate)?;
                rate = fps(e.value(scene)?);
            }
            (i32::try_from(info.frames).map_err(|_|ShimError::range("movie length"))?,info.size,info.fps)
        }else{
            let Ok(info) = super::super::rna::vse::media_metadata(&path, kind, rate) else {
                load_errors.push(format!("File '{raw}' {fail}"));
                continue;
            };
            info
        };
        let stored = &stored_media_path(e,p,&raw,&path)?;
        let duration = if kind == "MOVIE" && adjust_rate && source_fps > 0. {
            ((length as f32 / (source_fps / rate as f32)) as i32).max(1)
        } else { length };
        let end=start.saturating_add(duration);
        let channel=free_media_channel(e,ed,channel,p)?;
        let h = e.vse_new_strip(
            ed,
            NewStrip {
                name,
                kind,
                channel,
                start,
                length,
                path: stored,
                dimensions,
                source_fps,
                stream,
                fit,
                ..Default::default()
            },
        )?;
        if kind=="SOUND" {
            e.vse_sound_options(h,p.get("mono")==Some(&Value::Bool(true)),p.get("cache")==Some(&Value::Bool(true)))?;
        }
        if kind == "MOVIE" && adjust_rate {
            let flags = e.value(h)?.int("flag") | (1 << 17);
            e.vse_strip_flag_updates(&[(h, flags)])?;
            e.vse_handles(h, [start as f32, end as f32])?;
        }
        // `seq_build_proxy`: the preference turns proxies on for added movies.
        if kind=="MOVIE" && e.with_user_preferences(|u|Ok(u.int(u.root(),"sequencer_proxy_setup")!=Some(0)))? {e.set_json(h,"use_proxy",json!(true))?;}
        if kind == "MOVIE" && p.get("sound") != Some(&Value::Bool(false)) {
            if let Ok((length, _, _)) = super::super::rna::vse::media_metadata(&path, "SOUND", rate)
            {
                let sound = e.vse_new_strip(
                    ed,
                    NewStrip {
                        name,
                        kind: "SOUND",
                        channel: if channel > 1 { channel - 1 } else { 2 },
                        start,
                        length,
                        path: stored,
                        ..Default::default()
                    },
                )?;
                e.vse_connection_edit(ed, &[h, sound], true, false)?;
                added.push(sound);
            }
        }
        if replace { e.set_ptr(editor, "active_strip", Some(h))?; }
        added.push(h);
        start=end;
    }
    if !added.is_empty() && p.get("overlap")!=Some(&Value::Bool(true)) {
        super::sequencer_media::place_added_strips(e,t,&added,p)?;
    }
    if !load_errors.is_empty() {
        return Err(ShimError::new(ba_core::dom::BA_ERR_IO, MEDIA_REPORT, load_errors.join("\n")));
    }
    Ok(if added.is_empty() { "CANCELLED" } else { "FINISHED" })
}
fn image(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    media(e, p, t, "IMAGE")
}
fn movie(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    media(e, p, t, "MOVIE")
}
fn sound(e: &mut NativeEngine, p: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    media(e, p, t, "SOUND")
}

fn split(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    t: &Targets,
    notes: &mut Vec<String>,
) -> Rna<&'static str> {
    super::sequencer_media::split_at(e, p, t, notes)
}

pub(in crate::native_script_ops) fn preview_overlay(e: &NativeEngine, sequencer_scene: Handle, area: Handle,
    jail: &crate::native_script_ops::fs::Jail) -> Rna<Value> {
    super::sequencer_media::preview_overlay_data(e, sequencer_scene, area, jail)
}

pub(in crate::native_script_ops) fn split_strip(
    e: &mut NativeEngine, h: Handle, at: i32, hard: bool,
) -> Rna<Option<Handle>> {
    let s = e.value(h)?;
    let scene = e.document().get(h.owner()).ok_or_else(|| ShimError::missing("strip scene"))?;
    let [left, right] = bounds(s, fps(scene));
    if at <= left || at >= right || s.ptr("input1") != 0 || s.ptr("input2") != 0 {
        return Ok(None);
    }
    let new = e.vse_duplicate_for_split(h)?;
    if hard {
        e.vse_split_hard_handles(h, new, at)?;
    } else {
        put(e, h, "right_handle", at)?;
        put(e, new, "left_handle", at)?;
    }
    Ok(Some(new))
}

fn delete(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let selected = selected(e, ed)?;
    if selected.is_empty() {
        return Ok("CANCELLED");
    }
    for h in selected {
        if e.value(h).is_ok() {
            e.vse_remove_strip(ed, h)?;
        }
    }
    finished()
}
fn duplicate(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    t: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let scene=t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let ed=e.ptr(scene,"sequence_editor")?.ok_or_else(||ShimError::missing("sequence editor"))?;
    let owner=e.vse_current_parent(ed)?;
    let current=e.ptr(ed,"active_strip")?;
    let strips=list(e,owner)?;
    let selected=strips.iter().copied().filter(|&h|e.value(h).is_ok_and(|s|s.int("flag")&1!=0)).collect::<Vec<_>>();
    if selected.is_empty() { return Ok("CANCELLED"); }
    let copies=e.vse_duplicate_strips(&selected,p.get("linked")==Some(&Value::Bool(true)))?;
    let mut flags=Vec::new();
    for h in strips {
        let flag=e.value(h)?.int("flag");
        if flag&7!=0 {flags.push((h,flag&!7));}
    }
    for (original,copy) in selected.into_iter().zip(copies) {
        flags.push((copy,(e.value(copy)?.int("flag")&!(6|(1<<14)))|1));
        if Some(original)==current {e.set_ptr(ed,"active_strip",Some(copy))?;}
    }
    e.vse_strip_flag_updates(&flags)?;
    finished()
}
fn move_strips(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let strips = selected(e, editor(e)?)?;
    for s in strips {
        if e.value(s)?.ptr("input1") == 0 {
            let start = field(e, s, "content_start")?;
            put(
                e,
                s,
                "content_start",
                start.saturating_add(num(p, "frame_offset", 0)),
            )?;
        }
        let ch = field(e, s, "channel")?;
        put(
            e,
            s,
            "channel",
            ch.saturating_add(num(p, "channel_offset", 0)).clamp(1, 128),
        )?;
    }
    finished()
}
/// Slips the strips in `picked`, or the selection.
pub(super) fn slip(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    t: &Targets,
    picked: Option<&std::collections::HashSet<u64>>,
) -> Rna<&'static str> {
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let ed = e.ptr(scene, "sequence_editor")?.ok_or_else(|| ShimError::missing("sequence editor"))?;
    let parent = e.vse_current_parent(ed)?;
    let rate = fps(e.value(scene)?);
    let blocked = e.value(parent)?.list("channels").filter(|c| c.int("flag") & 1 != 0)
        .map(|c| c.int("index")).collect::<std::collections::HashSet<_>>();
    let mut delta = p.get("offset").or_else(|| p.get("frame_offset"))
        .and_then(Value::as_f64).unwrap_or(0.).clamp(-1_048_574., 1_048_574.) as f32;
    let mut targets = Vec::new();
    let mut limits = Vec::new();
    let mut can_clamp = false;
    let mut clamp = e.with_user_preferences(|u| Ok(u.int(u.root(), "sequencer_editor_flag").unwrap_or(0) & (1 << 2) != 0))?;
    for s in list(e, parent)? {
        let row = e.value(s)?;
        let flags = row.int("flag");
        if !picked.map_or(flags & 1 != 0, |rows| rows.contains(&s.old())) || flags & ((1 << 14) | (1 << 18)) != 0 || blocked.contains(&row.int("channel")) {
            continue;
        }
        let [left, right] = bounds(row, rate);
        let start = row.float("start") + row.float("sound_offset");
        let length = ba_core::dom::vse::content_length(row, rate);
        let fits = length >= right - left;
        can_clamp |= fits;
        clamp &= row.float("startofs") >= 0. && row.float("endofs") >= 0.;
        limits.push((left as f32, right as f32, start, start + length as f32, fits));
        targets.push(s);
    }
    if targets.is_empty() { return Ok("CANCELLED"); }
    if can_clamp {
        for (left, right, start, end, fits) in limits {
            if clamp && fits {
                if start + delta > left { delta = left - start; }
                else if end + delta < right { delta = right - end; }
            } else {
                if start + delta > right - 1. { delta = right - 1. - start; }
                if end + delta < left + 1. { delta = left + 1. - end; }
            }
        }
    }
    e.vse_slip_strips(scene, &targets, delta, operator_bool(p, "slip_keyframes", false)?)?;
    finished()
}
fn trim(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let at = num(p, "frame", e.frame());
    for s in selected(e, editor(e)?)? {
        if e.value(s)?.ptr("input1") == 0 {
            put(
                e,
                s,
                if mode(p, "side", "RIGHT") == "LEFT" {
                    "left_handle"
                } else {
                    "right_handle"
                },
                at,
            )?;
        }
    }
    finished()
}
fn meta_make(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    t: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    use std::collections::{HashMap, HashSet};
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let ed = e.ptr(scene, "sequence_editor")?.ok_or_else(|| ShimError::missing("sequence editor"))?;
    let parent = e.vse_current_parent(ed)?;
    let rate = fps(e.value(scene)?);
    let rows = list(e, parent)?;
    let mut graph = HashMap::<u64, Vec<u64>>::new();
    let mut group = HashSet::new();
    for &h in &rows {
        let r = e.value(h)?;
        if r.int("flag") & 1 != 0 { group.insert(h.old()); }
        for dependency in [r.ptr("input1"), r.ptr("input2")].into_iter()
            .chain(r.list("connections").map(|c| c.ptr("strip_ref"))).filter(|&id| id != 0)
        {
            graph.entry(h.old()).or_default().push(dependency);
            graph.entry(dependency).or_default().push(h.old());
        }
    }
    if group.is_empty() { return Ok("CANCELLED"); }
    let mut work = group.iter().copied().collect::<Vec<_>>();
    while let Some(id) = work.pop() {
        for &next in graph.get(&id).into_iter().flatten() {
            if group.insert(next) { work.push(next); }
        }
    }
    let mut low = i64::MAX;
    let mut high = 1;
    let mut start = i32::MAX;
    let mut end = i32::MIN;
    let mut flags = Vec::with_capacity(group.len());
    for &h in &rows {
        if !group.contains(&h.old()) { continue; }
        let r = e.value(h)?;
        let [a,b] = bounds(r, rate);
        start = start.min(a);
        end = end.max(b);
        low = low.min(r.int("channel"));
        high = high.max(r.int("channel"));
        flags.push((h, r.int("flag") & !7));
    }
    let channel = if let Some(h) = e.ptr(ed, "active_strip")? { field(e, h, "channel")? } else { high as i32 };
    let meta = e.vse_new_strip(parent, NewStrip {
        name: "MetaStrip", kind: "META", channel, start, length: (end - start).max(1), ..Default::default()
    })?;
    e.vse_copy_meta_channels(parent, meta, low..=high)?;
    for &(h, _) in &flags { e.vse_move_to_meta(h, meta)?; }
    e.vse_strip_flag_updates(&flags)?;
    e.set_ptr(ed, "active_strip", Some(meta))?;
    super::sequencer_media::place_timeline_group(e, t, &[meta], false)?;
    finished()
}
fn meta_separate(
    e: &mut NativeEngine,
    _: &Map<String, Value>,
    t: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let ed = e.ptr(scene, "sequence_editor")?.ok_or_else(|| ShimError::missing("sequence editor"))?;
    let parent = e.vse_current_parent(ed)?;
    let Some(meta) = e.ptr(ed, "active_strip")? else { return Ok("CANCELLED"); };
    let raw = e.value(meta)?;
    if raw.int("type") != 1 || raw.int("flag") & 1 == 0 { return Ok("CANCELLED"); }
    let mut flags = Vec::new();
    for child in list(e, meta)? {
        let flag = e.value(child)?.int("flag");
        e.vse_move_to_meta(child, parent)?;
        flags.push((child, (flag & !7) | 1));
    }
    e.vse_remove_strip(parent, meta)?;
    e.vse_strip_flag_updates(&flags)?;
    let group = selected(e, parent)?;
    super::sequencer_media::place_timeline_group(e, t, &group, false)?;
    finished()
}
fn gap_remove(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    t: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    super::sequencer_media::remove_gaps(e, t, p.get("all") == Some(&Value::Bool(true)))?;
    Ok("FINISHED")
}
fn swap(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let anchor = active(e)?;
    let channel = field(e, anchor, "channel")?;
    let l = field(e, anchor, "left_handle")?;
    let left = mode(p, "side", "RIGHT") == "LEFT";
    let other = list(e, editor(e)?)?
        .into_iter()
        .filter(|&h| h != anchor && field(e, h, "channel").ok() == Some(channel))
        .filter_map(|h| {
            field(e, h, "left_handle")
                .ok()
                .filter(|&x| if left { x < l } else { x > l })
                .map(|x| (h, x))
        })
        .min_by_key(|&(_, x)| x.abs_diff(l));
    let Some((other, o)) = other else {
        return Ok("CANCELLED");
    };
    let a = field(e, anchor, "content_start")?;
    let b = field(e, other, "content_start")?;
    let [ad, bd] = [field(e, anchor, "duration")?, field(e, other, "duration")?];
    let (ns, no) = if left {
        (o, l + ad - bd)
    } else {
        (o + bd - ad, l)
    };
    put(e, anchor, "content_start", a + ns - l)?;
    put(e, other, "content_start", b + no - o)?;
    finished()
}
fn set_range(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let fps = fps(e.value(e.active_scene()?)?);
    let sel = selected(e, ed)?;
    let rows = if sel.is_empty() { list(e, ed)? } else { sel };
    let Some([l, r]) = rows
        .into_iter()
        .filter_map(|h| e.value(h).ok())
        .map(|s| bounds(s, fps))
        .reduce(|[a, b], [l, r]| [a.min(l), b.max(r)])
    else {
        return Ok("CANCELLED");
    };
    let scene = e.active_scene()?;
    let (a, b) = if p.get("preview") == Some(&Value::Bool(true)) {
        e.set_json(scene, "use_preview_range", json!(true))?;
        ("frame_preview_start", "frame_preview_end")
    } else {
        ("frame_start", "frame_end")
    };
    put(e, scene, b, r.saturating_sub(1))?;
    put(e, scene, a, l)?;
    finished()
}
fn retime(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    kind: &str,
    amount: f64,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let frame = num(p, "timeline_frame", e.frame());
    let strips = if kind == "reset" {
        selected(e, ed)?
    } else {
        vec![active(e)?]
    };
    for h in strips {
        e.vse_retime(h, kind, frame, amount)?;
    }
    finished()
}
/// Strips with selected retiming keys, and the timeline frames of those keys.
fn retiming_selection(e: &NativeEngine, ed: Handle) -> Rna<Vec<(Handle, Vec<i32>)>> {
    let mut out = Vec::new();
    for h in list(e, ed)? {
        let frames = e.vse_selected_retime_frames(h)?;
        if !frames.is_empty() {
            out.push((h, frames));
        }
    }
    Ok(out)
}
fn retime_add(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let ed = editor(e)?;
    let frame = num(p, "timeline_frame", e.frame());
    let mut strips = selected(e, ed)?;
    if strips.is_empty() {
        strips = retiming_selection(e, ed)?.into_iter().map(|(h, _)| h).collect();
    }
    let mut inserted = false;
    for h in strips {
        // A strip that cannot take a key at this frame is left alone.
        if e.vse_retime(h, "add", frame, 0.0).is_ok() {
            // The strip's ends get their keys too.
            e.vse_retime(h, "realize", frame, 0.0)?;
            let flags = e.value(h)?.int("flag") | (1 << 19);
            e.vse_strip_flag_updates(&[(h, flags)])?;
            inserted = true;
        }
    }
    Ok(if inserted { "FINISHED" } else { "CANCELLED" })
}
fn retime_reset(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(e, p, "reset", 0.0)
}
fn retime_remove(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    if p.contains_key("timeline_frame") {
        return retime(e, p, "remove", 0.0);
    }
    let selection = retiming_selection(e, editor(e)?)?;
    if selection.is_empty() {
        return Ok("CANCELLED|PASS_THROUGH");
    }
    for (h, frames) in selection {
        for frame in frames {
            // The partner of a removed transition key is already gone.
            if e.vse_retiming_frames(h)?.iter().any(|&(at, selected)| at == frame && selected) {
                e.vse_retime(h, "remove", frame, 0.0)?;
            }
        }
    }
    finished()
}
fn retime_freeze(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    t: &Targets,
    notes: &mut Vec<String>,
) -> Rna<&'static str> {
    let duration = f64::from(num(p, "duration", 1));
    if p.contains_key("timeline_frame") {
        return retime(e, p, "freeze", duration);
    }
    super::sequencer_media::retime_selection::<false>(e, duration, t, notes)
}
fn retime_transition(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    t: &Targets,
    notes: &mut Vec<String>,
) -> Rna<&'static str> {
    let duration = f64::from(num(p, "duration", 1));
    if p.contains_key("timeline_frame") {
        return retime(e, p, "transition", duration);
    }
    super::sequencer_media::retime_selection::<true>(e, duration, t, notes)
}
fn retime_speed(
    e: &mut NativeEngine,
    p: &Map<String, Value>,
    _: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    retime(
        e,
        p,
        "speed",
        p.get("speed").and_then(Value::as_f64).unwrap_or(100.0),
    )
}
