use super::*;
use ba_core::dom::{
    deformable::paint::{Kind, Options, Session},
    media::{ImagePixels, encode_image_pixels},
};
use std::path::Path;
pub(super) mod jobs;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

pub(super) const OPS: &[Op] = &[
    Op { id: "dpaint.output_toggle", keys: &["output"], poll: paint_poll, run: output },
    Op { id: "dpaint.surface_slot_add", keys: &[], poll: paint_poll, run: surface_slot::<true> },
    Op { id: "dpaint.surface_slot_remove", keys: &[], poll: paint_poll, run: surface_slot::<false> },
    Op { id: "ptcache.add", keys: &[], poll: cache_poll::<true>, run: cache_slot::<true> },
    Op { id: "ptcache.bake_from_cache", keys: &[], poll: cache_poll::<false>, run: bake_from_cache },
    Op { id: "ptcache.remove", keys: &[], poll: cache_poll::<true>, run: cache_slot::<false> },
];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("dpaint.bake", &[], paint_poll, bake),
];

fn paint_poll(engine: &NativeEngine, targets: &Targets, _: &str) -> bool {
    targets.active(engine).is_some_and(|object| {
        engine.value(object).is_ok_and(|ob| {
            ob.ty() == "Object" && ob.ptr("id.lib") == 0 && ob.ptr("id.override_library") == 0
                && (ob.int("visibility_flag") & 1 == 0 || ob.int("mode") & 1 != 0)
        })
    })
}
 
fn cache_poll<const EDIT: bool>(engine: &NativeEngine, targets: &Targets, _: &str) -> bool {
    targets.point_cache.is_some_and(|cache| engine.point_cache_editable(cache, EDIT))
}

fn executed(changed: bool) -> &'static str { if changed { FINISHED } else { CANCELLED } }

fn output(engine: &mut NativeEngine, kwargs: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let output = usize::from(choice(kwargs, "output", "A", &["A", "B"])? == "B");
    let Some(object) = targets.active(engine) else { return Ok(CANCELLED); };
    Ok(executed(engine.dynamic_paint_output_toggle(object, output)?))
}

fn surface_slot<const ADD: bool>(engine: &mut NativeEngine, _: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(object) = targets.active(engine) else { return Ok(CANCELLED); };
    Ok(executed(engine.dynamic_paint_surface_slot(object, ADD)?))
}

fn cache_slot<const ADD: bool>(engine: &mut NativeEngine, _: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(cache) = targets.point_cache else { return Ok(CANCELLED); };
    engine.point_cache_edit_slot(cache, ADD)?;
    Ok(FINISHED)
}

fn bake_from_cache(engine: &mut NativeEngine, _: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(cache) = targets.point_cache else { return Ok(CANCELLED); };
    engine.point_cache_bake_from_cache(cache)?;
    Ok(FINISHED)
}

fn output_name(base: &str, frame: i32, ext: &str) -> String {
    let framed = if let Some(end) = base.rfind('#') {
        let start = base[..end].rfind(|c| c != '#').map_or(0, |i| base[..end][i..].chars().next().unwrap().len_utf8() + i);
        format!("{}{:0width$}{}", &base[..start], frame, &base[end+1..], width = end-start+1)
    } else {
        format!("{base}{frame:04}")
    };
    if framed.to_ascii_lowercase().ends_with(ext) { framed } else { format!("{framed}{ext}") }
}

fn bake(run: &mut Run<'_>, _: &Map<String, Value>, targets: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let engine = &*run.engine;
    let Some(object) = targets.active(engine) else { return Ok(CANCELLED); };
    let missing_modifier = || ShimError::invalid("Bake failed: no Dynamic Paint modifier found");
    let missing_canvas = || ShimError::invalid("Bake failed: invalid canvas");
    let modifier = engine.modifiers(object)?.into_iter().find(|&m| {
        engine.value(m).is_ok_and(|v| v.ty() == "DynamicPaintModifierData")
    }).ok_or_else(missing_modifier)?;
    let canvas = engine.dynamic_paint_canvas(object)?.ok_or_else(missing_canvas)?;
    let surface_handle = engine.dynamic_paint_active_surface(canvas)?.ok_or_else(missing_canvas)?;
    let surface = engine.value(surface_handle)?;
    let options = Options::new(surface);
    let Some(size) = options.resolution else {
        return Err(ShimError::invalid("Bake failed: surface must use Image Sequence format"));
    };
    if options.start > options.end {
        return Err(ShimError::invalid("Bake failed: No frames to bake"));
    }
    let path = engine.file_path();
    let dir = Path::new(&path).parent().filter(|dir| !dir.as_os_str().is_empty()).unwrap_or_else(|| Path::new("."));
    let base = surface.string("image_output_path");
    let out = if let Some(relative) = base.strip_prefix("//") {
        dir.join(relative)
    } else {
        Path::new(base).to_path_buf()
    };
    let scene = targets.scene(engine)?;
    if jobs::interactive(run, targets) {
        let file = engine.document_arc();
        let dir = dir.to_owned();
        let jail = run.jail.clone();
        return jobs::start(run.engine, "dpaint.bake", move |control| {
            jobs::confined(jail.clone(), || {
                let scene = file.get(scene.old()).ok_or_else(missing_canvas)?;
                let surface = file.get(surface_handle.old()).ok_or_else(missing_canvas)?;
                let mut paint = Session::new(&file, &dir, scene, object.old(), modifier.old(), surface)
                    .map_err(ShimError::value)?;
                let count = (options.end - options.start + 1) as f32;
                paint_frames(&mut paint, &options, size, surface, &out,
                    || control.cancelled(),
                    |path, bytes| jobs::write(&jail, "dpaint.bake", path, bytes),
                    |frame| control.set_progress((frame - options.start + 1) as f32 / count))?;
                Ok(())
            })
        }, |(), _| Ok(()));
    }
    let mut paint = Session::new(engine.document(), dir, engine.value(scene)?, object.old(), modifier.old(), surface)
        .map_err(|error| ShimError::invalid(format!("Bake failed: {error:#}")))?;
    let cancelled = || run.cancel.as_ref().is_some_and(|check| check());
    let mut write = |filename: &Path, bytes: &[u8]| {
        let mut tracked = None;
        let files = run.commands.files();
        let result = run.jail.write("dpaint.bake", &filename.to_string_lossy(), bytes, &mut |path| {
            tracked = files.before_write(path)?;
            Ok(())
        });
        if let Some(key) = tracked { files.after_write(&key); }
        let full = result.map_err(|error| ShimError::invalid(error.message))?.to_string_lossy().into_owned();
        if !run.files.contains(&full) { run.files.push(full); }
        Ok(())
    };
    let complete = paint_frames(&mut paint, &options, size, surface, &out, cancelled, &mut write, |_| {})?;
    Ok(if complete { FINISHED } else { CANCELLED })
}

fn paint_frames(
    paint: &mut Session<'_>, options: &Options, size: u32, surface: ba_blend::Value<'_>, out: &Path,
    mut cancelled: impl FnMut() -> bool, mut write: impl FnMut(&Path, &[u8]) -> Rna<()>,
    mut progress: impl FnMut(i32),
) -> Rna<bool> {
    let (format, ext) = if options.exr { ("OPEN_EXR", ".exr") } else { ("PNG", ".png") };
    for frame in options.start..=options.end {
        if cancelled() { return Ok(false); }
        paint.step(frame).map_err(|error| ShimError::invalid(format!("Bake failed: {error:#}")))?;
        for (bit, wet, key) in [(1 << 10, false, "output_name"), (1 << 11, true, "output_name2")] {
            if options.flags & bit == 0 || (wet && options.kind != Kind::Paint) { continue; }
            let rgba = paint.canvas().image(wet).ok_or_else(|| ShimError::invalid("Bake failed: invalid surface"))?;
            let pixels = ImagePixels::new(size, size, rgba)?;
            let bytes = encode_image_pixels(format, &pixels)?;
            write(&out.join(output_name(surface.string(key), frame, ext)), &bytes)?;
        }
        progress(frame);
    }
    Ok(true)
}
