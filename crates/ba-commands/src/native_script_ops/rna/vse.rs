use super::*;
use ba_core::dom::vse::{NewStrip, fps};
use std::path::Path;

pub(super) const PLAIN: &[(&str, Plain)] = &[("vse", dispatch), ("vseOwner", collection_owner)];
fn collection_owner(args: Vec<HostValue>) -> Host {
    step("strips", |run| {
        let r = run.refs.get(number(&args, 0)?)?;
        match r {
            RnaRef::Children(h, key) if key == "strips" => Ok(wrap_record(run, h)),
            _ => Err(ShimError::value("not a strips collection")),
        }
    })
}

pub(crate) fn media_metadata(path: &Path, kind: &str, rate: f64) -> Rna<(i32, [u32; 2], f32)> {
    let failed = |e: anyhow::Error| ShimError::value(format!("{}: {e:#}", path.display()));
    Ok(match kind {
        "IMAGE" => {
            let size = image::image_dimensions(path).map_err(|e| failed(e.into()))?;
            (1, [size.0, size.1], 0.0)
        }
        "MOVIE" => {
            let info = ba_edit::codec::movie_info(path).map_err(failed)?;
            (
                i32::try_from(info.frames).map_err(|_| ShimError::range("movie length"))?,
                info.size,
                info.fps,
            )
        }
        "SOUND" => {
            if std::fs::metadata(path).map_err(|e| failed(e.into()))?.len() > 512 << 20 {
                return Err(ShimError::range("sound file exceeds 512 MiB"));
            }
            let pcm = ba_edit::decode_audio_48k_stereo(path).map_err(failed)?;
            (
                ((pcm.len() / 2) as f64 * rate / 48000.0).round().max(1.0) as i32,
                [0; 2],
                0.0,
            )
        }
        _ => return Err(ShimError::value("not a media strip")),
    })
}

fn integer(args: &[HostValue], i: usize) -> Rna<i32> {
    let n = number(args, i)?;
    if n.fract() != 0.0 || n < f64::from(i32::MIN) || n > f64::from(i32::MAX) {
        return Err(ShimError::range("expected integer"));
    }
    Ok(n as i32)
}
fn dispatch(args: Vec<HostValue>) -> Host {
    with_run(|run| {
        let action = text(&args, 0).map_err(|e| thrown(&e))?;
        let media = match action.as_str() {
            "new_image" | "new_movie" | "new_sound" => Some(action.as_str()),
            _ => None,
        };
        if let Some(f) = media
            && let Some(e) = run.policy.function_refusal("Strips", f)
        {
            return Err(refused(run, e));
        }
        let outcome = (|| -> Rna<HostValue> {
            let h = record_of(run, args.get(1))?;
            let result = match action.as_str() {
                "ensure" => {
                    run.touched = true;
                    let editor = run.engine.vse_editor_create(h)?;
                    wrap_record(run, editor)
                }
                "clear" => {
                    run.touched = true;
                    run.engine.vse_editor_clear(h)?;
                    HostValue::Undefined
                }
                "move_to_meta" => {
                    let target = record_of(run, args.get(2))?;
                    run.touched = true;
                    run.engine.vse_move_to_meta(h, target)?;
                    HostValue::Undefined
                }
                "parent" => {
                    let parent = run.engine.vse_parent(h)?;
                    wrap_record(run, parent)
                }
                "split" => {
                    let frame = integer(&args, 2)?;
                    let hard = match text(&args, 3)?.as_str() {
                        "HARD" => true,
                        "SOFT" => false,
                        _ => return Err(ShimError::value("strip split method must be SOFT or HARD")),
                    };
                    let right = run.engine.transaction(|e| super::super::ops::vse::split_strip(e, h, frame, hard))?;
                    run.touched |= right.is_some();
                    right.map(|s| wrap_record(run, s)).unwrap_or(HostValue::Null)
                }
                "copy" => {
                    run.touched = true;
                    let copy = run.engine.vse_duplicate(h)?;
                    wrap_record(run, copy)
                }
                "elements" | "retiming_keys" => {
                    HostValue::from(json!(run.engine.vse_array(h, &action)?).to_string())
                }
                "element_append" => {
                    let filename = text(&args, 2)?;
                    run.touched = true;
                    run.engine.vse_edit_elements(h, &[&filename], None)?;
                    HostValue::Undefined
                }
                "element_pop" => {
                    run.touched = true;
                    run.engine
                        .vse_edit_elements(h, &[], Some(integer(&args, 2)?))?;
                    HostValue::Undefined
                }
                "eq_add" => {
                    run.touched = true;
                    let band = run.engine.vse_eq_add(
                        h,
                        number(&args, 2)? as f32,
                        number(&args, 3)? as f32,
                    )?;
                    wrap_record(run, band)
                }
                "eq_clear" => {
                    run.touched = true;
                    run.engine.vse_eq_clear(h)?;
                    HostValue::Undefined
                }
                "mask_count" => HostValue::from(run.engine.value(h)?.int("tot_point") as f64),
                "mask_add_points" | "mask_remove_point" => {
                    let n = usize::try_from(integer(&args, 2)?)
                        .map_err(|_| ShimError::range("mask point index or count"))?;
                    run.touched = true;
                    if action == "mask_add_points" {
                        run.engine.vse_mask_points_resize(h, n, None)?;
                    } else {
                        run.engine.vse_mask_points_resize(h, 0, Some(n))?;
                    }
                    HostValue::Undefined
                }
                "mask_point" => {
                    let n = usize::try_from(integer(&args, 2)?)
                        .map_err(|_| ShimError::range("mask point index"))?;
                    let property = text(&args, 3)?;
                    if let Some(value) = args.get(4) {
                        run.touched = true;
                        run.engine
                            .vse_mask_point_set(h, n, &property, &to_json(value)?)?;
                        HostValue::Undefined
                    } else {
                        HostValue::from_json(&run.engine.vse_mask_point_get(h, n, &property)?)
                    }
                }
                "element_set" => {
                    run.touched = true;
                    run.engine.vse_element_set(
                        h,
                        integer(&args, 2)?
                            .try_into()
                            .map_err(|_| ShimError::range("strip element"))?,
                        &text(&args, 3)?,
                    )?;
                    HostValue::Undefined
                }
                "retime" => {
                    run.touched = true;
                    run.engine.vse_retime(
                        h,
                        &text(&args, 2)?,
                        integer(&args, 3)?,
                        number(&args, 4)?,
                    )?;
                    HostValue::Undefined
                }
                k if k.starts_with("new_") => {
                    let name = text(&args, 2)?;
                    let source = optional_text(&args, 3).unwrap_or_default();
                    let fit = optional_text(&args, 7).unwrap_or_default();
                    let channel = integer(&args, 4)?;
                    let start = integer(&args, 5)?;
                    let length = integer(&args, 6)?;
                    let stream = integer(&args, 8)?;
                    if !(0..=i32::from(i16::MAX)).contains(&stream) {
                        return Err(ShimError::range("strip media stream index"));
                    }
                    let (kind, id) = match k {
                        "new_image" => ("IMAGE", None),
                        "new_movie" => ("MOVIE", None),
                        "new_sound" => ("SOUND", None),
                        "new_scene" => ("SCENE", Some(record_of(run, args.get(3))?)),
                        "new_clip" => ("MOVIECLIP", Some(record_of(run, args.get(3))?)),
                        "new_mask" => ("MASK", Some(record_of(run, args.get(3))?)),
                        "new_meta" => ("META", None),
                        "new_effect" => (source.as_str(), None),
                        _ => return Err(ShimError::missing("unknown strip initializer")),
                    };
                    let (length, size, source_fps, stored) = if media.is_some() {
                        let path = resolve_caller_media_path(run, &source, k)?;
                        let scene = run
                            .engine
                            .document()
                            .get(h.owner())
                            .ok_or_else(|| ShimError::missing("strip scene"))?;
                        let (len, size, rate) = media_metadata(&path, kind, fps(scene))?;
                        let stored = if source.starts_with("//") {
                            source.clone()
                        } else {
                            path.to_string_lossy().into_owned()
                        };
                        (len, size, rate, stored)
                    } else {
                        (length, [0; 2], 0.0, String::new())
                    };
                    let read = |i| match args.get(i) {
                        None | Some(HostValue::Null | HostValue::Undefined) => Ok(None),
                        other => record_of(run, other).map(Some),
                    };
                    let inputs = [read(9)?, read(10)?];
                    run.touched = true;
                    let strip = run.engine.vse_new_strip(
                        h,
                        NewStrip {
                            name: &name,
                            kind,
                            channel,
                            start,
                            length,
                            path: &stored,
                            dimensions: size,
                            source_fps,
                            fit: &fit,
                            stream,
                            source: id,
                            inputs,
                        },
                    )?;
                    wrap_record(run, strip)
                }
                _ => return Err(ShimError::missing("unknown sequencer operation")),
            };
            Ok(result)
        })();
        outcome.map_err(|error| thrown(&error))
    })
    .unwrap_or_else(|| Err(not_serving("VSE")))
}

pub(super) fn create(
    run: &mut Run<'_>,
    owner: Handle,
    key: &str,
    args: &[HostValue],
) -> Rna<Option<Handle>> {
    if key != "modifiers" {
        return Ok(None);
    }
    let first = args.get(1);
    let (name, kind) = match first {
        Some(HostValue::Object(_)) => (
            first
                .and_then(|o| o.get("name"))
                .and_then(HostValue::as_str)
                .map(str::to_owned)
                .unwrap_or_else(|| "Modifier".into()),
            first
                .and_then(|o| o.get("type"))
                .and_then(HostValue::as_str)
                .map(str::to_owned)
                .ok_or_else(|| ShimError::value("expected modifier type"))?,
        ),
        _ => (text(args, 1)?, text(args, 2)?),
    };
    run.engine.vse_modifier_new(owner, &name, &kind).map(Some)
}

pub(super) fn remove(run: &mut Run<'_>, owner: Handle, key: &str, item: Handle) -> Rna<bool> {
    match key {
        "strips" => run.engine.vse_remove_strip(owner, item)?,
        "modifiers" => run.engine.vse_modifier_remove(owner, item)?,
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn type_name(sdna: &str) -> Option<&'static str> {
    Some(match sdna {
        "Editing" => "SequenceEditor",
        "Sequence" => "Strip",
        "MaskLayer" => "MaskLayer",
        "MaskSpline" => "MaskSpline",
        "SeqTimelineChannel" => "SequenceTimelineChannel",
        "StripElem" => "StripElement",
        "bSound" => "Sound",
        "ColorBalanceModifierData" => "ColorBalanceModifier",
        "CurvesModifierData" => "CurvesModifier",
        "HueCorrectModifierData" => "HueCorrectModifier",
        "BrightContrastModifierData" => "BrightContrastModifier",
        "SequencerMaskModifierData" => "MaskModifier",
        "WhiteBalanceModifierData" => "WhiteBalanceModifier",
        "SequencerTonemapModifierData" => "TonemapModifier",
        "SoundEqualizerModifierData" => "SoundEqualizerModifier",
        "SequencerCompositorModifierData" => "CompositorModifier",
        "PitchModifierData" => "PitchModifier",
        "EchoModifierData" => "EchoModifier",
        _ => return None,
    })
}
