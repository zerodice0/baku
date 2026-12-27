use super::*;
use ba_core::dom::{Handle, media::{EditorRenderPass, ImagePixels}};
use crate::native_script_ops::fs::Jail;
use super::file_scope::{approved_input, approved_output, check_input_denial, with_read_scope};
use std::{collections::BTreeSet, sync::Arc};

mod movie;
mod multiview;
mod still;

pub(crate) fn image_extension(format: &str) -> Option<&'static str> {
    still::extension(format)
}


struct Placeholder(Option<PathBuf>);
impl Drop for Placeholder {
    fn drop(&mut self) {
        if let Some(path) = self.0.take() { let _ = std::fs::remove_file(path); }
    }
}

#[derive(Clone, Copy)]
pub(crate) struct ViewportRender {
    pub view: Option<preview_raster::Camera>,
    pub space: Option<Handle>,
    pub wireframe: bool,
    pub clipping: Option<[glam::Vec4;6]>,
}

pub(crate) struct Request<'a> {
    pub scene: Handle,
    pub frame: i32,
    pub subframe: f32,
    pub range: Option<(Option<i32>, Option<i32>)>,
    pub layer: Option<&'a str>,
    pub context_layer: Option<Handle>,
    pub camera: Option<Handle>,
    pub engine: Option<&'a str>,
    pub write_still: bool,
    pub sequencer: bool,
    pub viewport: Option<ViewportRender>,
    pub keyed: Option<&'a BTreeSet<i32>>,
}

fn frame_number(frame: i32, width: usize) -> String {
    let sign = if frame < 0 { "-" } else { "" };
    format!("{sign}{:0width$}", frame.unsigned_abs())
}

fn substitute_frames(base: &str, append: bool, format: impl FnOnce(usize) -> String) -> String {
    let file_start = base.rfind(['/', '\\']).map_or(0, |at| at + 1);
    let mut name = base.to_owned();
    if let Some(end) = base[file_start..].rfind('#').map(|at| file_start + at + 1) {
        let start = base[..end].trim_end_matches('#').len();
        name.replace_range(start..end, &format(end - start));
    } else if append {
        name.push_str(&format(4));
    }
    name
}

/// Blender substitutes the last group of hashes before appending the extension.
pub(crate) fn output_name(base: &str, frame: Option<i32>, suffix: Option<&str>) -> String {
    let mut name = if let Some(frame) = frame {
        substitute_frames(base, true, |width| frame_number(frame, width))
    } else if base.ends_with(['/', '\\']) || base.is_empty() {
        format!("{base}Untitled")
    } else { base.to_owned() };
    if let Some(ext) = suffix
        && !name.get(name.len().saturating_sub(ext.len())..).is_some_and(|end| end.eq_ignore_ascii_case(ext))
    {
        name.push_str(ext);
    }
    name
}

pub(crate) fn movie_output_name(base: &str, start: i32, end: i32, format: i64, extension: bool) -> Option<String> {
    movie::container(format).map(|container| movie::name(base, [start, end], container, extension))
}

pub(crate) fn output_view_suffix(name: &str, view: &str) -> String { multiview::suffix(name,view) }

pub(crate) fn movie_split_name(path: &Path, index: u32, view: &str) -> PathBuf {
    movie::split_name(path,index,view)
}

pub(crate) fn output_format(engine: &NativeEngine) -> (String, bool) {
    (rna_str(engine, "scene.render.image_settings.file_format").unwrap_or_else(|| "PNG".into()),
     rna_bool(engine, "scene.render.use_file_extension").unwrap_or(true))
}

pub(crate) fn render(
    engine: &mut NativeEngine,
    config: &ba_protocol::BaConfig,
    request: Request<'_>,
    jail: Arc<Jail>,
    warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    let blend = PathBuf::from(engine.file_path());
    let resolve = |name: &str| {
        if let Some(relative) = name.strip_prefix("//") {
            let path = blend.parent().unwrap_or_else(|| Path::new("")).join(relative);
            jail.destination("render", &path.to_string_lossy())
        } else {
            jail.destination("render", name)
        }
    };
    let original = engine.checkpoint();
    let rendered = with_read_scope(Arc::clone(&jail),false,|| {
        let outcome = (|| {
        if engine.active_scene().map_err(map_err)? != request.scene {
            engine.activate_scene(request.scene).map_err(map_err)?;
        }
        let effective = request.engine.map(str::to_owned).or_else(|| rna_str(engine,"scene.render.engine"));
        let _storm_device = (effective.as_deref()==Some(STORM))
            .then(|| StormDevice::reserve(config,"AUTO")).transpose()?;
        let _camera = if let Some(camera) = request.camera {
            let name = engine.value(camera).map_err(map_err)?.id_name().to_owned();
            Some(CameraOverride::through(engine, &name)?)
        } else {
            None
        };
        if !request.sequencer {
            engine.rna_set_bool("scene.render.use_sequencer", false).map_err(map_err)?;
        }
        let scene = engine.active_scene().map_err(map_err)?;
        let data = engine.value(scene).map_err(map_err)?;
        let path = rna_str(engine, "scene.render.filepath").unwrap_or_default();
        let (format, use_ext) = output_format(engine);
        let suffix = use_ext.then(|| still::extension(&format)).flatten();
        let step = data.int("r.frame_step").max(1) as usize;
        let (start, end) = request.range.map_or((request.frame, request.frame), |(start, end)| {
            (start.unwrap_or(data.int("r.sfra") as i32), end.unwrap_or(data.int("r.efra") as i32))
        });
        if start > end {
            return Err(invalid("Start frame is larger than end frame", "Adjust the animation frame range."));
        }
        let animation = request.range.is_some();
        let version = (engine.document().header().version, engine.document().ids("GLOB").next().map_or(0, |global| global.int("subversion")));
        let save_output = version < (502, 1) || data.int("r.mode") & (1 << 28) != 0;
        if animation && !save_output {
            if request.viewport.is_some() || vse::enabled(engine) {
                return Err(invalid("Render output disabled in Output properties", "Enable Save Output."));
            }
            if data.int("r.scemode") & (1 << 6) == 0 {
                return Err(invalid("Render output and compositing disabled in Output properties", "Enable Save Output or compositing."));
            }
            if !compositor::plan(engine)?.is_some_and(|plan| plan.has_file_outputs()) {
                return Err(invalid("Render output disabled and no active compositing File Output nodes", "Enable Save Output or connect a File Output node."));
            }
        }
        let write = if animation { save_output } else { request.write_still };
        let views = multiview::Views::read(data, &format)?;
        let movie_format = format == "FFMPEG";
        if movie_format && request.write_still && !animation {
            return Err(invalid("Cannot write a single file with an animation format selected", "Choose an image format or render the animation."));
        }
        if write && !movie_format && still::extension(&format).is_none() {
            return Err(invalid(format!("Unsupported render output format {format}"), "Choose a supported image format."));
        }
        let context_layer = (request.layer.is_none() && data.int("r.scemode") & (1 << 9) != 0)
            .then(|| request.context_layer.or_else(|| engine.view_layer().ok()))
            .flatten()
            .and_then(|layer| engine.value(layer).ok())
            .and_then(|layer| data.list("view_layers").find(|candidate| candidate.old() == layer.old()))
            .map(|layer| layer.string("name"));
        let layer = request.layer.filter(|name| data.list("view_layers").any(|v| v.string("name") == *name))
            .or(context_layer);
        let _selection = passes::SelectionGuard::render_operator(layer);
        let overwrite = data.int("r.mode") & (1 << 22) == 0;
        let placeholder = animation && request.viewport.is_none() && data.int("r.mode") & (1 << 23) != 0;
        let movie_settings = if request.viewport.is_some() && data.int("r.flag") & 1 != 0 {
            [data.int("r.psfra") as i32, data.int("r.pefra") as i32]
        } else {
            [data.int("r.sfra") as i32, data.int("r.efra") as i32]
        };
        let movie_type = data.int("r.ffcodecdata.type");
        let color_mode = rna_str(engine, "scene.render.image_settings.color_mode").unwrap_or_else(|| "RGBA".into());
        let color_depth = rna_str(engine, "scene.render.image_settings.color_depth").unwrap_or_else(|| "8".into());
        let exr_codec = rna_str(engine, "scene.render.image_settings.exr_codec").unwrap_or_else(|| "ZIP".into());
        let compression = rna_i32(engine, "scene.render.image_settings.compression").unwrap_or(15);
        let quality = rna_i32(engine, "scene.render.image_settings.quality").unwrap_or(90) as u8;
        let (w, h) = scale_dims(engine, 0, 0, 0);
        let (crop, border) = if request.viewport.is_none() { exr_windows(engine, [w, h])? } else { (None,None) };
        let uncropped_exr_border = if matches!(format.as_str(),"OPEN_EXR" | "OPEN_EXR_MULTILAYER") { border } else { None };
        let (display_view,_) = scene_display_view(engine).map_err(render_err)?;
        let settings = EncodeSettings {
            format: &format, color_mode: &color_mode, color_depth: &color_depth,
            jpeg_quality: quality, png_compression: compression, exr_codec: &exr_codec,
            uncropped_exr_border, display_view: &display_view,
        };
        let denoise = |eng: &mut NativeEngine, frame| denoise::render(eng, request.engine, |eng| {
            native_render_products(eng, request.engine, Some(frame), 0, 0, 0, 0, -1,
                None, false, true, None, None)
        });
        let mut movies = Vec::new();
        if animation && write && movie_format {
            let container = movie::container(movie_type).ok_or_else(|| invalid("Unsupported movie container", "Choose a supported FFmpeg container."))?;
            let filename = movie::name(&path, movie_settings, container, use_ext);
            for (index, filename) in views.paths(&filename).into_iter().enumerate() {
                let suffix = if matches!(views.packing,multiview::Packing::Individual) { &views.eyes[index].suffix } else { "" };
                let size = crop.map_or([w,h], |[_,_,w,h]| [w,h]);
                movies.push(movie::Writer::start(engine, resolve(&filename)?, container, views.packing.size(size),
                    [start, end], step, request.sequencer, suffix)?);
            }
        }
        let append_movies = |movies: &mut [movie::Writer], products: &[passes::Products]| -> Result<(), CommandError> {
            if movies.is_empty() { return Ok(()); }
            if matches!(views.packing, multiview::Packing::Stereo { .. }) {
                let mut image = views.packing.combine(&views, products)?;
                display_linear(&mut image, &display_view, 0.);
                movies[0].append(&image)
            } else {
                for (writer, products) in movies.iter_mut().zip(products) { writer.append(&products.image)?; }
                Ok(())
            }
        };
        let mut last: Vec<passes::Products> = Vec::new();
        let mut held: Vec<Vec<u8>> = Vec::new();
        'frames: for frame in (start..=end).step_by(step) {
            if super::super::jobs::is_cancelled() { return Err(cancelled_render()); }
            let paths = if write && !movie_format {
                views.paths(&output_name(&path, animation.then_some(frame), suffix)).iter()
                    .map(|name| resolve(name)).collect::<Result<Vec<_>, _>>()?
            } else { Vec::new() };
            if animation && !overwrite && paths.iter().any(|path| path.exists()) {
                continue;
            }
            let mut touched = Vec::new();
            if placeholder {
                for path in paths.iter().filter(|path| !path.exists()) {
                    ensure_parent(path)?;
                    match std::fs::OpenOptions::new().create_new(true).write(true).open(path) {
                        Ok(_) => touched.push(Placeholder(Some(path.clone()))),
                        Err(error) if error.kind() == std::io::ErrorKind::AlreadyExists => {
                            if !overwrite { continue 'frames; }
                        }
                        Err(error) => return Err(io_err(format!("Could not create placeholder: {error}"), "Check the render output path.")),
                    }
                }
            }
            if let Some(keys) = request.keyed && !keys.contains(&frame) && !last.is_empty() {
                engine.frame_set_for_render(frame).map_err(render_err)?;
                check_input_denial()?;
                append_movies(&mut movies,&last)?;
                for (path, bytes) in paths.iter().zip(&held) { write_bytes(path, bytes)?; }
                for placeholder in &mut touched { placeholder.0 = None; }
                continue;
            }
            if animation {
                if engine.frame() != frame || engine.subframe() != 0. {
                    engine.frame_set_subframe(frame, 0.).map_err(map_err)?;
                    engine.flush_deferred().map_err(render_err)?;
                }
            } else if engine.frame() != frame || engine.subframe() != request.subframe {
                engine.frame_set_subframe(frame, request.subframe).map_err(map_err)?;
            }
            let render_eye = |engine: &mut NativeEngine| -> Result<passes::Products, CommandError> { Ok(if let Some(viewport) = request.viewport {
                if engine.frame() != frame {
                    engine.frame_set_for_render(frame).map_err(render_err)?;
                    engine.flush_deferred().map_err(render_err)?;
                }
                if request.sequencer {
                    vse::render(engine, frame, w, h, 0, None, write && exports_exr_passes(&format, None))?
                } else {
                    if !viewport.wireframe && CAMERA_OVERRIDE_DEPTH.get() == 0 && request.camera.is_none() && viewport.view.is_none()
                        && let Some(camera) = crate::shots::scene_shots(engine,frame,frame).0.first().map(|s| s.camera.clone())
                        && rna_str(engine,"scene.camera").as_deref() != Some(&camera)
                    {
                        set_camera_pointer(engine,"scene.camera",Some(&camera))?;
                    }
                    engine.flush_confined_render().map_err(render_err)?;
                    let mut image = if viewport.wireframe {
                        let clipping = viewport.clipping.as_ref().map_or(&[][..],|planes| planes.as_slice());
                        engine.render_wireframe_view([w,h],viewport.view,film_transparent(engine),clipping).map_err(render_err)?
                    } else {
                        if viewport.view.is_none() && engine.value(engine.active_scene().map_err(render_err)?).map_err(render_err)?.ptr("camera") == 0 {
                            return Err(invalid("Scene has no camera", "Choose a camera or a saved 3D view."));
                        }
                        if request.engine.map_or_else(|| rna_str(engine,"scene.render.engine").as_deref() == Some(STORM), |name| name == STORM) {
                            ensure_render_device(engine, Some(STORM))?;
                            engine.render_storm([w, h], viewport.view, viewport.space, true, super::super::jobs::cancel_check()).map_err(render_err)?
                        } else {
                            engine.render_realtime_output(request.engine == Some("BLENDER_WORKBENCH"), [w, h],
                                0, raster_gpu(engine), viewport.view, viewport.space, super::super::jobs::cancel_check())
                                .map_err(render_err)?
                        }
                    };
                    if image.rgba.is_empty() {
                        display_linear(&mut image, &display_view, rna_f64(engine, "scene.render.dither_intensity").unwrap_or(1.) as f32);
                    }
                    passes::Products { image, exr_passes: Vec::new(), layers: Vec::new() }
                }
            } else {
                ensure_render_device(engine, request.engine)?;
                denoise(engine, frame)?
            }) };
            last.clear();
            let uses_camera = request.viewport.is_none_or(|viewport| viewport.view.is_none())
                && !(request.sequencer && (request.viewport.is_some() || vse::enabled(engine)));
            let cycles = request.viewport.is_none()
                && request.engine.map_or_else(|| rna_str(engine,"scene.render.engine").as_deref() == Some("CYCLES"),|name| name == "CYCLES");
            for eye in &views.eyes {
                last.push(views.draw(engine,eye,request.camera,uses_camera,cycles,render_eye)?);
            }
            passes::append_warnings(warnings);
            check_input_denial()?;
            append_movies(&mut movies,&last)?;
            if !paths.is_empty() {
                let encode_started = super::realtime_trace_start();
                held.clear();
                let mut save = |path: &Path, bytes: Vec<u8>| {
                    write_bytes(path, &bytes)?;
                    if request.keyed.is_some() { held.push(bytes); }
                    Ok::<_, CommandError>(())
                };
                match views.packing {
                    multiview::Packing::Individual => {
                        for (products, path) in last.iter().zip(&paths) {
                            let bytes = if exports_exr_passes(&format, None) && !products.exr_passes.is_empty() {
                                passes::encode_exr_borrowed(products.exr_passes.iter().map(|plane| ("", plane)), &[], [w, h], crop,
                                    settings.uncropped_exr_border, ba_imaging::ExrDepth::from_color_depth(&color_depth),
                                    ba_imaging::ExrCodec::parse(&exr_codec).map_err(|err| io_err(err, ""))?, None)?
                            } else { still::encode(&products.image, &settings, path)? };
                            save(path, bytes)?;
                        }
                    }
                    multiview::Packing::Stereo { .. } => {
                        let mut image = views.packing.combine(&views, &last)?;
                        display_linear(&mut image, &display_view, 0.);
                        save(&paths[0], still::encode(&image, &settings, &paths[0])?)?;
                    }
                    multiview::Packing::Exr => {
                        let names: Vec<_> = views.eyes.iter().map(|eye| eye.name.clone()).collect();
                        let planes = last.iter().zip(&names).flat_map(|(products, eye)| {
                            products.exr_passes.iter().map(move |plane| (eye.as_str(), plane))
                        });
                        save(&paths[0], passes::encode_exr_borrowed(planes, &names, [w, h], crop,
                            settings.uncropped_exr_border, ba_imaging::ExrDepth::from_color_depth(&color_depth),
                            ba_imaging::ExrCodec::parse(&exr_codec).map_err(|err| io_err(err, ""))?,
                            (format == "OPEN_EXR").then_some(color_mode.as_str()))?)?;
                    }
                }
                super::realtime_trace_end("encode_write",encode_started);
            }
            for placeholder in &mut touched { placeholder.0 = None; }
        }
        check_input_denial()?;
        for movie in movies { movie.finish()?; }
        Ok((last,views,[w,h],crop))
        })();
        check_input_denial()?;
        outcome
    });
    let restored = engine.restore(&original).map_err(map_err);
    let (mut last, views, canvas, crop) = rendered?;
    restored?;
    if !last.is_empty() {
        let mut editor_passes = Vec::new();
        for (eye, products) in views.eyes.iter().zip(&mut last) {
            let image = &mut products.image;
            let layer = products.layers.first().cloned().unwrap_or_default();
            let mut combined = EditorRenderPass::from_pixels(layer.clone(), "Combined".to_owned(), take_result_pixels(image)?, "RGBA", false);
            combined.view.clone_from(&eye.name);
            editor_passes.push(combined);
            for pass in &products.exr_passes {
                if pass.pass.name == "Combined" && pass.layer == layer { continue; }
                let pixels = result_pass_pixels(image,&pass.pixel,canvas,crop)?;
                let mut record = EditorRenderPass::from_pixels(pass.layer.clone(),pass.pass.name.clone(),
                    pixels,pass.pass.channels,pass.pass.data);
                record.view.clone_from(&eye.name);
                editor_passes.push(record);
            }
        }
        let mut image = last.into_iter().next().expect("rendered first view").image;
        engine.store_render_result_shared(Arc::clone(&editor_passes[0].pixels)).map_err(map_err)?;
        engine.image_editor_record_render(&mut image, editor_passes).map_err(map_err)?;
    }
    Ok(())
}

fn result_pass_pixels(image: &RenderOutput, plane: &[[f32;4]], canvas: [u32;2], crop: Option<[u32;4]>) -> Result<ImagePixels,CommandError> {
    if plane.len() == image.pixel_count() { return result_pixels(image,Some(plane)); }
    if let Some([x,y,w,h]) = crop
        && plane.len() == canvas[0] as usize * canvas[1] as usize
        && [image.width,image.height] == [w,h]
    {
        let mut rgba = Vec::with_capacity(image.pixel_count() * 4);
        for row in (y..y+h).rev() {
            let start = row as usize * canvas[0] as usize + x as usize;
            rgba.extend_from_slice(plane[start..start+w as usize].as_flattened());
        }
        let mut pixels = ImagePixels::new(w,h,rgba).map_err(map_err)?;
        pixels.depth = 128;
        return Ok(pixels);
    }
    Err(io_err("Render pass size does not match its canvas or crop",""))
}

/// The writer no longer needs the final scene-linear frame. Move it into the
/// render result and reverse its rows in place for Blender's bottom-up API.
fn take_result_pixels(image: &mut RenderOutput) -> Result<ImagePixels, CommandError> {
    if image.linear.len() != image.pixel_count() {
        return result_pixels(image,None);
    }
    let mut pixels = std::mem::take(&mut image.linear);
    let (width,height) = (image.width as usize,image.height as usize);
    for y in 0..height/2 {
        let (rows,mirror) = pixels.split_at_mut((height-1-y)*width);
        rows[y*width..(y+1)*width].swap_with_slice(&mut mirror[..width]);
    }
    let mut image = ImagePixels::new(image.width,image.height,pixels.into_flattened()).map_err(map_err)?;
    image.depth = 128;
    Ok(image)
}

fn result_pixels(image: &RenderOutput, linear: Option<&[[f32; 4]]>) -> Result<ImagePixels, CommandError> {
    let stride = image.width as usize;
    let mut rgba = Vec::with_capacity(image.pixel_count() * 4);
    if let Some(linear) = linear {
        for row in linear.chunks_exact(stride).rev() { rgba.extend_from_slice(row.as_flattened()); }
    } else {
        for row in image.rgba.chunks_exact(stride * 4).rev() { rgba.extend(row.iter().map(|&value| f32::from(value) / 255.)); }
    }
    let mut pixels = ImagePixels::new(image.width, image.height, rgba).map_err(map_err)?;
    pixels.depth = if linear.is_some() { 128 } else { 32 };
    Ok(pixels)
}
