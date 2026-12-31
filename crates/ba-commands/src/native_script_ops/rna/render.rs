//! Render, image and compositor RNA extensions.

use super::*;
use ba_core::dom::NativeEngine;

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("vlset", view_layer_set),
    ("vlactive", view_layer_active),
    ("vlsetactive", view_layer_set_active),
    ("imgload", image_load),
    ("imgpack", image_pack),
    ("imgpacked", image_packed_file),
    ("imgsize", image_size),
    ("imgpxlen", image_pixels_len),
    ("imgpxat", image_pixel_get),
    ("imgpxset", image_pixel_set),
    ("imgcolumn", image_column),
    ("imgdirty", image_dirty_fn),
    ("imgscale", image_scale_fn),
    ("imgreload", image_reload_fn),
    ("imgstudio", image_studio_texture),
];
pub(super) const DIRECT: &[(&str, Direct)] = &[("imgpx", image_pixels_foreach)];

pub(super) fn create(
    run: &mut Run<'_>,
    owner: &Handle,
    key: &str,
    args: &[HostValue],
) -> Rna<Option<Handle>> {
    Ok(Some(match (run.engine.value(*owner)?.ty(), key) {
        ("Scene", "view_layers") => run.engine.new_view_layer(*owner, &text(args, 1)?)?,
        ("Scene", "render.views") => {
            let name = optional_text(args, 1).or_else(|| {
                args.get(1)
                    .and_then(|obj| obj.get("name"))
                    .and_then(HostValue::as_str)
                    .map(str::to_owned)
            });
            run.engine
                .add_render_view(*owner, name.as_deref().unwrap_or(""))?
        }
        ("ViewLayer", "aovs") => run.engine.add_view_layer_aov(*owner)?,
        ("ViewLayer", "lightgroups") => run
            .engine
            .add_view_layer_lightgroup(*owner, &text(args, 1)?)?,
        _ => return Ok(None),
    }))
}

pub(super) fn item_named(
    run: &Run<'_>,
    owner: Handle,
    key: &str,
    name: &str,
) -> Rna<Option<Handle>> {
    Ok(run
        .engine
        .collection_items(owner, key)?
        .into_iter()
        .find(|&handle| {
            run.engine
                .value(handle)
                .ok()
                .and_then(|v| v.follow("collection"))
                .is_some_and(|v| v.id_name() == name)
        }))
}

pub(super) fn remove(run: &mut Run<'_>, owner: Handle, key: &str, item: Handle) -> Rna<bool> {
    match (run.engine.value(owner)?.ty(), key) {
        ("Scene", "view_layers") => run.engine.remove_view_layer(owner, item)?,
        ("Scene", "render.views") => run.engine.remove_render_view(owner, item)?,
        ("ViewLayer", "aovs" | "lightgroups") => {
            run.engine.remove_view_layer_pass(owner, key, item)?
        }
        _ => return Ok(false),
    }
    Ok(true)
}

pub(super) fn clear(_run: &mut Run<'_>, _owner: Handle, _key: &str) -> Rna<bool> {
    Ok(false)
}

pub(super) fn name(idname: &str) -> Option<&'static str> {
    Some(match idname {
        "ShaderNodeOutputAOV" => "AOV Output",
        "CompositorNodeRLayers" => "Render Layers",
        "CompositorNodeViewer" => "Viewer",
        "CompositorNodeImage" => "Image",
        "CompositorNodeMovieClip" => "Movie Clip",
        "CompositorNodeMovieDistortion" => "Movie Distortion",
        "CompositorNodeImageCoordinates" => "Image Coordinates",
        "CompositorNodeImageInfo" => "Image Info",
        "CompositorNodeRGB" => "Color",
        "CompositorNodeValue" => "Value",
        "CompositorNodeExposure" => "Exposure",
        "CompositorNodeBrightContrast" => "Brightness/Contrast",
        "CompositorNodeHueSat" => "Hue/Saturation/Value",
        "CompositorNodeColorBalance" => "Color Balance",
        "CompositorNodeCurveRGB" => "RGB Curves",
        "CompositorNodeInvert" => "Invert Color",
        "CompositorNodeAlphaOver" => "Alpha Over",
        "CompositorNodeSetAlpha" => "Set Alpha",
        "CompositorNodeBlur" => "Blur",
        "CompositorNodeGlare" => "Glare",
        "CompositorNodeLensdist" => "Lens Distortion",
        "CompositorNodeSeparateColor" => "Separate Color",
        "CompositorNodeCombineColor" => "Combine Color",
        "CompositorNodeScale" => "Scale",
        "CompositorNodeTranslate" => "Translate",
        "CompositorNodeTransform" => "Transform",
        "CompositorNodeBoxMask" => "Box Mask",
        "CompositorNodeEllipseMask" => "Ellipse Mask",
        _ => return None,
    })
}

pub(in super::super) fn sockets(
    engine: &mut NativeEngine,
    _tree: Handle,
    node: Handle,
    idname: &str,
) -> Rna<bool> {
    match idname {
        "CompositorNodeRLayers" => {
            let scene = engine.active_scene()?;
            engine.set_ptr(node, "scene", Some(scene))?;
            engine.refresh_compositor_render_layer(node)?;
        }
        "CompositorNodeMovieClip" => {
            compositor_sockets(engine,node,idname)?;
            engine.set_node_storage(node,"MovieClipUser",&[ba_core::dom::StorageField::Int("framenr",1)])?;
            let clip=engine.ptr(engine.active_scene()?,"active_clip")?;
            engine.set_ptr(node,"clip",clip)?;
        }
        "CompositorNodeMovieDistortion" => {
            compositor_sockets(engine,node,idname)?;
            let clip=engine.ptr(engine.active_scene()?,"active_clip")?;
            engine.set_ptr(node,"clip",clip)?;
        }
        "CompositorNodeCurveRGB" => {
            compositor_sockets(engine, node, idname)?;
            engine.init_compositor_rgb_curves(node)?;
        }
        _ => return compositor_sockets(engine, node, idname),
    }
    Ok(true)
}

#[derive(Clone, Copy)]
enum CompositorSocket {
    Color([f32; 4]),
    Float(f32),
    Vector2([f32; 2]),
    IntVector2,
    Bool(bool),
    Int(i32),
    Menu(i32),
}

fn compositor_sockets(engine: &mut NativeEngine, node: Handle, idname: &str) -> Rna<bool> {
    use CompositorSocket::*;
    const WHITE: CompositorSocket = Color([1.; 4]);
    const BLACK: CompositorSocket = Color([0., 0., 0., 1.]);
    const GRAY: CompositorSocket = Color([0.5, 0.5, 0.5, 1.]);
    const IMAGE: (&str, &str, CompositorSocket) = ("Image", "Image", WHITE);
    const FAC: (&str, &str, CompositorSocket) = ("Factor", "Fac", Float(1.));
    const SAMPLING: [(&str, &str, CompositorSocket); 3] = [
        ("Interpolation", "Interpolation", Menu(1)),
        ("Extension X", "Extension X", Menu(0)),
        ("Extension Y", "Extension Y", Menu(0)),
    ];
    type Sockets = &'static [(&'static str, &'static str, CompositorSocket)];
    let (inputs, outputs): (Sockets, Sockets) = match idname {
        "CompositorNodeImage" => (&[], &[IMAGE, ("Alpha", "Alpha", Float(0.))]),
        "CompositorNodeMovieClip" => (&[], &[IMAGE,("Alpha","Alpha",Float(1.)),
            ("Offset X","Offset X",Float(0.)),("Offset Y","Offset Y",Float(0.)),
            ("Scale","Scale",Float(1.)),("Angle","Angle",Float(0.))]),
        "CompositorNodeMovieDistortion" => (&[IMAGE,("Type","Type",Menu(0))], &[IMAGE]),
        "CompositorNodeImageCoordinates" => (
            &[IMAGE],
            &[
                ("Uniform", "Uniform", Vector2([0.; 2])),
                ("Normalized", "Normalized", Vector2([0.; 2])),
                ("Pixel", "Pixel", IntVector2),
            ],
        ),
        "CompositorNodeImageInfo" => (
            &[IMAGE],
            &[
                ("Dimensions", "Dimensions", IntVector2),
                ("Resolution", "Resolution", IntVector2),
                ("Location", "Location", Vector2([0.; 2])),
                ("Rotation", "Rotation", Float(0.)),
                ("Scale", "Scale", Vector2([0.; 2])),
            ],
        ),
        "CompositorNodeRGB" => (&[], &[("Color", "Color", GRAY)]),
        "CompositorNodeValue" => (&[], &[("Value", "Value", Float(0.))]),
        "CompositorNodeViewer" | "CompositorNodeComposite" => (&[("Image", "Image", BLACK)], &[]),
        "CompositorNodeExposure" => (&[IMAGE, ("Exposure", "Exposure", Float(0.))], &[IMAGE]),
        "CompositorNodeBrightContrast" => (
            &[
                IMAGE,
                ("Brightness", "Bright", Float(0.)),
                ("Contrast", "Contrast", Float(0.)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeHueSat" => (
            &[
                IMAGE,
                ("Hue", "Hue", Float(0.5)),
                ("Saturation", "Saturation", Float(1.)),
                ("Value", "Value", Float(1.)),
                FAC,
            ],
            &[IMAGE],
        ),
        "CompositorNodeCurveRGB" => (
            &[
                IMAGE,
                FAC,
                ("Black Level", "Black Level", BLACK),
                ("White Level", "White Level", WHITE),
            ],
            &[IMAGE],
        ),
        "CompositorNodeInvert" => (
            &[
                ("Color", "Color", WHITE),
                FAC,
                ("Invert Color", "Invert Color", Bool(true)),
                ("Invert Alpha", "Invert Alpha", Bool(false)),
            ],
            &[("Color", "Color", WHITE)],
        ),
        "CompositorNodeMixRGB" => (
            &[
                ("Factor", "Fac", Float(0.5)),
                ("Color1", "Color1", GRAY),
                ("Color2", "Color2", GRAY),
            ],
            &[("Color", "Color", GRAY)],
        ),
        "CompositorNodeAlphaOver" => (
            &[
                ("Background", "Background", WHITE),
                ("Foreground", "Foreground", WHITE),
                FAC,
                ("Type", "Type", Menu(0)),
                ("Straight Alpha", "Straight Alpha", Bool(false)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeSetAlpha" => (
            &[
                IMAGE,
                ("Alpha", "Alpha", Float(1.)),
                ("Type", "Type", Menu(0)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeBlur" => (
            &[
                IMAGE,
                ("Size", "Size", Vector2([0., 0.])),
                ("Type", "Type", Menu(5)),
                ("Extend Bounds", "Extend Bounds", Bool(false)),
                ("Separable", "Separable", Bool(true)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeGlare" => (
            &[
                IMAGE,
                ("Type", "Type", Menu(2)),
                ("Quality", "Quality", Menu(1)),
                ("Threshold", "Highlights Threshold", Float(1.)),
                ("Smoothness", "Highlights Smoothness", Float(0.1)),
                ("Clamp", "Clamp Highlights", Bool(false)),
                ("Maximum", "Maximum Highlights", Float(10.)),
                ("Strength", "Strength", Float(1.)),
                ("Saturation", "Saturation", Float(1.)),
                ("Tint", "Tint", WHITE),
                ("Size", "Size", Float(0.5)),
                ("Streaks", "Streaks", Int(4)),
                ("Streaks Angle", "Streaks Angle", Float(0.)),
                ("Iterations", "Iterations", Int(3)),
                ("Fade", "Fade", Float(0.9)),
                ("Color Modulation", "Color Modulation", Float(0.25)),
                ("Diagonal", "Diagonal Star", Bool(true)),
                ("Sun Position", "Sun Position", Vector2([0.5, 0.5])),
                ("Jitter", "Jitter", Float(0.)),
                ("Kernel Data Type", "Kernel Data Type", Menu(0)),
                ("Kernel", "Float Kernel", Float(0.)),
                ("Kernel", "Color Kernel", BLACK),
            ],
            &[
                IMAGE,
                ("Glare", "Glare", BLACK),
                ("Highlights", "Highlights", BLACK),
            ],
        ),
        "CompositorNodeLensdist" => (
            &[
                IMAGE,
                ("Type", "Type", Menu(0)),
                ("Distortion", "Distortion", Float(0.)),
                ("Dispersion", "Dispersion", Float(0.)),
                ("Jitter", "Jitter", Bool(false)),
                ("Fit", "Fit", Bool(false)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeColorBalance" => (
            &[
                IMAGE,
                FAC,
                ("Type", "Type", Menu(0)),
                ("Lift", "Base Lift", Float(0.)),
                ("Lift", "Color Lift", WHITE),
                ("Gamma", "Base Gamma", Float(1.)),
                ("Gamma", "Color Gamma", WHITE),
                ("Gain", "Base Gain", Float(1.)),
                ("Gain", "Color Gain", WHITE),
                ("Offset", "Base Offset", Float(0.)),
                ("Offset", "Color Offset", BLACK),
                ("Power", "Base Power", Float(1.)),
                ("Power", "Color Power", WHITE),
                ("Slope", "Base Slope", Float(1.)),
                ("Slope", "Color Slope", WHITE),
                ("Temperature", "Input Temperature", Float(6500.)),
                ("Tint", "Input Tint", Float(10.)),
                ("Temperature", "Output Temperature", Float(6500.)),
                ("Tint", "Output Tint", Float(10.)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeSeparateColor" => (
            &[IMAGE],
            &[
                ("Red", "Red", Float(0.)),
                ("Green", "Green", Float(0.)),
                ("Blue", "Blue", Float(0.)),
                ("Alpha", "Alpha", Float(0.)),
            ],
        ),
        "CompositorNodeCombineColor" => (
            &[
                ("Red", "Red", Float(0.)),
                ("Green", "Green", Float(0.)),
                ("Blue", "Blue", Float(0.)),
                ("Alpha", "Alpha", Float(1.)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeScale" => (
            &[
                IMAGE,
                ("Type", "Type", Menu(0)),
                ("X", "X", Float(1.)),
                ("Y", "Y", Float(1.)),
                ("Frame Type", "Frame Type", Menu(0)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeTranslate" => (
            &[IMAGE, ("X", "X", Float(0.)), ("Y", "Y", Float(0.))],
            &[IMAGE],
        ),
        "CompositorNodeTransform" => (
            &[
                ("Image", "Image", Color([0.8, 0.8, 0.8, 1.])),
                ("X", "X", Float(0.)),
                ("Y", "Y", Float(0.)),
                ("Angle", "Angle", Float(0.)),
                ("Scale", "Scale", Float(1.)),
            ],
            &[IMAGE],
        ),
        "CompositorNodeBoxMask" | "CompositorNodeEllipseMask" => (
            &[
                ("Operation", "Operation", Menu(0)),
                ("Mask", "Mask", Float(0.)),
                ("Value", "Value", Float(1.)),
                ("Position", "Position", Vector2([0.5, 0.5])),
                ("Size", "Size", Vector2([0.2, 0.1])),
                ("Rotation", "Rotation", Float(0.)),
            ],
            &[("Mask", "Mask", Float(0.))],
        ),
        _ => return Ok(false),
    };
    let add = |engine: &mut NativeEngine,
               input,
               &(name, id, value): &(&str, &str, CompositorSocket)|
     -> Rna<()> {
        let ty = match value {
            Color(_) => "NodeSocketColor",
            Float(_) => match (idname, id) {
                ("CompositorNodeImageInfo", _) => "NodeSocketFloat",
                (_, "Angle" | "Rotation" | "Streaks Angle") => "NodeSocketFloatAngle",
                ("CompositorNodeTranslate" | "CompositorNodeTransform", "X" | "Y") => {
                    "NodeSocketFloatPixel"
                }
                (_, "Fac")
                | ("CompositorNodeHueSat", "Hue" | "Saturation" | "Value")
                | (
                    "CompositorNodeGlare",
                    "Highlights Smoothness"
                    | "Strength"
                    | "Saturation"
                    | "Size"
                    | "Fade"
                    | "Color Modulation",
                )
                | ("CompositorNodeLensdist", "Distortion" | "Dispersion")
                | ("CompositorNodeCombineColor", _)
                | ("CompositorNodeBoxMask" | "CompositorNodeEllipseMask", "Mask" | "Value")
                    if input =>
                {
                    "NodeSocketFloatFactor"
                }
                _ => "NodeSocketFloat",
            },
            IntVector2 => "NodeSocketIntVector2D",
            Vector2(_)
                if matches!(
                    idname,
                    "CompositorNodeImageCoordinates" | "CompositorNodeImageInfo"
                ) =>
            {
                "NodeSocketVector2D"
            }
            Vector2(_) if idname == "CompositorNodeBlur" => "NodeSocketVectorPixel2D",
            Vector2(_) => "NodeSocketVectorFactor2D",
            Bool(_) => "NodeSocketBool",
            Int(_) => "NodeSocketInt",
            Menu(_) => "NodeSocketMenu",
        };
        let socket = engine.create_socket(node, input, ty, id, name)?;
        if input
            && matches!(
                idname,
                "CompositorNodeImageCoordinates" | "CompositorNodeImageInfo"
            )
        {
            engine.set_bool(socket, "hide_value", true)?;
        }
        match value {
            IntVector2 => (),
            Color(v) => engine.set_socket_color(
                socket,
                if !input && idname != "CompositorNodeRGB" {
                    [0.8, 0.8, 0.8, 1.]
                } else {
                    v
                },
            )?,
            Float(v) => engine.set_socket_float(socket, v)?,
            Bool(v) => engine.set_socket_bool(socket, v)?,
            Int(v) => engine.set_socket_int(socket, v)?,
            Menu(v) => engine.set_compositor_menu_default(socket, v)?,
            Vector2([x, y]) => {
                engine.set_socket_vector(socket, [x, y, 0.])?;
                engine.set_compositor_vector_dimensions(socket, 2)?;
            }
        }
        Ok(())
    };
    for entry in inputs {
        add(engine, true, entry)?;
    }
    if matches!(
        idname,
        "CompositorNodeScale" | "CompositorNodeTranslate" | "CompositorNodeTransform"
    ) {
        for entry in &SAMPLING {
            add(engine, true, entry)?;
        }
    }
    for entry in outputs {
        add(engine, false, entry)?;
    }
    Ok(true)
}

fn view_layer_set(args: Vec<HostValue>) -> Host {
    step("window.view_layer", |run| {
        let layer = run.refs.record(number(&args, 0)?)?;
        run.engine.set_view_layer(layer)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn view_layer_active(args: Vec<HostValue>) -> Host {
    step("ViewLayer.objects.active", |run| {
        let layer = run.refs.record(number(&args, 0)?)?;
        Ok(run
            .engine
            .view_layer_active_object(layer)?
            .map_or(HostValue::Null, |object| wrap_record(run, object)))
    })
}

fn view_layer_set_active(args: Vec<HostValue>) -> Host {
    step("ViewLayer.objects.active", |run| {
        let layer = run.refs.record(number(&args, 0)?)?;
        let object = if matches!(args.get(1), Some(HostValue::Null)) {
            None
        } else {
            Some(run.refs.record(number(&args, 1)?)?)
        };
        run.engine.set_view_layer_active_object(layer, object)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn image_load(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some(error) = run.policy.function_refusal("BlendDataImages", "load") {
            return Err(refused(run, error));
        }
        let path = text(&args, 0).map_err(|e| thrown(&e))?;
        let check_existing = matches!(args.get(1), Some(HostValue::Bool(true)));
        let step_res = (|| -> Rna<Handle> {
            let resolved = resolve_caller_media_path(run, &path, "images.load")?;
            let canon = std::fs::canonicalize(&resolved).ok();
            if check_existing {
                for existing in run.engine.items(Kind::Image) {
                    if run.engine.value(existing)?.ptr("id.lib") != 0 {
                        continue;
                    }
                    let ep = run.engine.image_filepath(existing)?;
                    if ep == path {
                        return Ok(existing);
                    }
                    if let (Some(c), Ok(er)) =
                        (&canon, resolve_caller_media_path(run, &ep, "images.load"))
                        && std::fs::canonicalize(&er).ok().as_ref() == Some(c)
                    {
                        return Ok(existing);
                    }
                }
            }
            let movie = super::apidata::is_movie(&resolved);
            let (pixels,passes,colorspace) = if movie {(None,None,None)}else{
                super::file_exr::load_image(&super::apidata::read_bounded(&resolved)?,true)?
            };
            let [width,height]=if movie {
                super::apidata::movie_info(&resolved)?.size
            }else if let Some(px)=pixels.as_ref(){
                [px.width,px.height]
            }else{
                passes.as_ref().and_then(|p|p.first()).map(|p|p.display_size)
                    .ok_or_else(||ShimError::missing("EXR has no flat image passes"))?
            };
            let name = basename_or(&path, "Image");
            let made = run.engine.transaction(|engine| {
                let img = engine.create(Kind::Image, &name)?;
                engine.set_image_external_meta(img, &path, width, height)?;
                if let Some(colorspace)=colorspace {engine.set_str(img,"colorspace_settings.name",colorspace)?;}
                if movie {
                    engine.apidata_image_movie_meta(img)?;
                }else if passes.is_some(){
                    engine.image_editor_file_type(img,true)?;
                }
                Ok(img)
            })?;
            if let Some(passes)=passes {run.engine.image_editor_cache_render(made,passes)?;}
            if let Some(px) = pixels {
                run.engine
                    .apidata_remember_pixels(made, 0, Some(resolved.clone()), px);
            }
            run.touched = true;
            run.commands.media_id_loaded(run.engine, made);
            Ok(made)
        })();
        step_res
            .map(|h| wrap_record(run, h))
            .map_err(|e| thrown(&e))
    });
    outcome.unwrap_or_else(|| Err(not_serving("D.images.load")))
}

fn image_pack(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some(error) = run.policy.function_refusal("Image", "pack") {
            return Err(refused(run, error));
        }
        let handle = run
            .refs
            .record(number(&args, 0).map_err(|e| thrown(&e))?)
            .map_err(|e| thrown(&e))?;
        let step_res = (|| -> Rna<()> {
            let ephemeral = run.engine.image_is_ephemeral_packed(handle);
            let dirty = run.engine.image_is_dirty(handle);
            if run.engine.image_packed_bytes(handle)?.is_some() && !ephemeral && !dirty {
                return Ok(());
            }
            let (source, is_float) = {
                let v = run.engine.value(handle)?;
                (v.int("source"), v.int("gen_flag") & 1 != 0)
            };
            if source == 6 {
                let raw = run.engine.image_filepath(handle)?;
                let tiles = run.engine.value(handle)?.list("tiles");
                let mut entries = Vec::new();
                for tile in tiles {
                    let number = tile.int("tile_number");
                    let path = ba_core::dom::media::image_udim_path(raw.clone(), number as u32);
                    let resolved = resolve_caller_media_path(run, &path, "Image.pack")?;
                    entries.push((0, number, path, apidata::read_bounded(&resolved)?));
                }
                run.engine.replace_image_pack_entries(handle, &entries)?;
                run.engine.image_clear_dirty(handle, true);
            } else if source == 4 || ephemeral || dirty {
                let pixels = image_pixels_for_run(run, handle)?;
                let fmt = if is_float || pixels.rgba.iter().any(|&v| !(0.0..=1.0).contains(&v)) {
                    "OPEN_EXR"
                } else {
                    "PNG"
                };
                run.engine.set_image_pixels_as(handle, &pixels, fmt)?;
                run.engine.image_clear_dirty(handle, true);
            } else {
                let raw = run.engine.image_filepath(handle)?;
                let resolved = resolve_caller_media_path(run, &raw, "Image.pack")?;
                let bytes = apidata::read_bounded(&resolved)?;
                let _ = ba_core::dom::media::decode_bounded_image_pixels(&bytes)?;
                run.engine.set_image_packed_bytes(handle, &bytes)?;
                run.engine.image_clear_dirty(handle, true);
            }
            run.touched = true;
            Ok(())
        })();
        step_res
            .map(|()| HostValue::Undefined)
            .map_err(|e| thrown(&e))
    });
    outcome.unwrap_or_else(|| Err(not_serving("Image.pack")))
}

fn image_packed_file(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        if run.engine.image_is_ephemeral_packed(handle) {
            return Ok(HostValue::Null);
        }
        Ok(match run.engine.image_packed_bytes(handle)? {
            Some(bytes) => HostValue::object([("size", HostValue::Number(bytes.len() as f64))]),
            None => HostValue::Null,
        })
    })
}

fn image_size(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let (w, h) = match image_pixels_for_run(run, handle) {
            Ok(px) => (px.width as f64, px.height as f64),
            Err(_) => {
                let v = run.engine.value(handle)?;
                if v.int("source") == 5 && v.int("type") == 4 { (0., 0.) }
                else { (v.int("gen_x").max(0) as f64, v.int("gen_y").max(0) as f64) }
            }
        };
        Ok(HostValue::array([
            HostValue::Number(w),
            HostValue::Number(h),
        ]))
    })
}

pub(in crate::native_script_ops) fn studio_sample_line(
    px:&ba_core::dom::media::ImagePixels, from:[f32;2],to:[f32;2],display:Option<&ba_imaging::view::DisplayView>,
)->[[f32;256];5] {
    let size=[px.width as f32,px.height as f32];
    let a=std::array::from_fn::<_,2,_>(|i|(from[i]*size[i]).round());
    let b=std::array::from_fn::<_,2,_>(|i|(to[i]*size[i]).round());
    let mut line=[[0.;256];5];
    for i in 0..256 {
        let [x,y]=std::array::from_fn::<_,2,_>(|j|(0.5+a[j]+i as f32*(b[j]-a[j])/255.) as i64);
        if x<0||y<0||x>=i64::from(px.width)||y>=i64::from(px.height) {continue;}
        let start=(y as usize*px.width as usize+x as usize)*4;
        let mut p:[f32;4]=px.rgba[start..start+4].try_into().expect("RGBA pixel");
        if let Some(display)=display {display.apply_rgba(&mut p,false);}
        let luma=p[0]*0.2126+p[1]*0.7152+p[2]*0.0722;
        line[0][i]=if display.is_none(){(luma*255.).round()/255.}else{luma};
        for (channel,value) in line[1..].iter_mut().zip(p) {channel[i]=value;}
    }
    line
}

pub(super) fn studio_window_stereo(window:Option<ba_blend::Value<'_>>)->crate::native_assets_ops::image::Stereo {
    use crate::native_assets_ops::image::Stereo;
    window.and_then(|w|w.follow("stereo3d_format")).map_or_else(Stereo::default,Stereo::from_format)
}

fn image_studio_texture(args: Vec<HostValue>) -> Host {
    use base64::Engine as _;
    step("Image", |run| {
        let image = run.refs.record(number(&args, 0)?)?;
        let index = |i: usize| match args.get(i) {
            Some(HostValue::Number(v)) => Some(*v as i64),
            _ => None,
        };
        let tile = index(1);
        let frame = index(2);
        let channels = text_ref(&args, 3)?;
        let side = number(&args, 4)?;
        if !(1.0..=i32::MAX as f64).contains(&side) || side.fract() != 0.0 {
            return Err(ShimError::value("invalid display texture dimension"));
        }
        let side = side as usize;
        super::file_exr::ensure_passes(run,image)?;
        let record = run.engine.value(image)?;
        let viewer = record.int("source") == 5;
        let with_view = viewer || record.int("flag") & (1 << 11) != 0;
        let color_space = record.string("colorspace_settings.name");
        let associated = viewer || record.int("alpha_mode") == 1;
        let space = match args.get(5) {Some(HostValue::Number(id))=>Some(run.refs.record(*id)?),_=>None};
        let depth=channels=="Z_BUFFER";
        let [near,far]=if depth {
            run.engine.value(run.engine.active_scene()?)?.follow("camera").and_then(|ob|ob.follow("data"))
                .map(|camera|[camera.float("clip_start"),camera.float("clip_end")])
                .filter(|[n,f]|*f>*n).unwrap_or([0.,100.])
        } else { [0.,1.] };
        let user=space.map(|h|run.engine.value(h)).transpose()?;
        let rows=run.engine.image_editor_render_passes(image);
        let selected=ImagePassChoices::new(rows,Some(record),user);
        let window=match args.get(7) {Some(HostValue::Number(h))=>Some(run.engine.value(run.refs.record(*h)?)?),_=>None};
        let stereo=selected.stereo.filter(|_|user.is_some_and(|u|u.int("iuser.flag")&(1<<4)!=0))
            .map(|eyes|(studio_window_stereo(window),eyes));
        let load=|view|{
            let pass=rows.and_then(|rows|selected.pick_view(rows,depth,view));
            let px=if let Some(pass)=pass {std::sync::Arc::clone(&pass.pixels)}
            else if rows.is_some() {return Err(ShimError::missing(if depth{"image depth pass for this view"}else{"image render pass for this view"}));}
            else if space.is_some()&&record.int("source")==1&&record.int("type")==1 {
                super::file_exr::pixels(run,image,[selected.layer,selected.pass,view])?
            }
            else if space.is_some() {image_user_view_pixels(run,image,frame,tile,view)?}
            else {image_user_pixels(run,image,frame,tile)?};
            if depth && pass.is_none() && !px.scalar {return Err(ShimError::missing("image depth channel"));}
            Ok::<_,ShimError>((px,pass.and_then(|p|selected.depth_channel(p))))
        };
        let (left,left_z)=load(stereo.map_or(selected.view,|(_,eyes)|eyes[0]))?;
        let other=stereo.map(|(_,eyes)|load(eyes[1])).transpose()?;
        let (eye_w,eye_h)=(left.width as usize,left.height as usize);
        if other.as_ref().is_some_and(|(px,_)|px.width!=left.width||px.height!=left.height) {
            return Err(ShimError::value("stereo images have different dimensions"));
        }
        let mode=stereo.map_or(-1,|(format,_)|format.fields()[0]);
        let source_w=eye_w*if mode==3{2}else{1};
        let source_h=eye_h*if mode==4{2}else{1};
        let source = if depth || channels == "ALPHA" { None } else {
            let path = if !viewer && color_space.is_empty() { run.engine.image_filepath(image)? } else { String::new() };
            let input = (!viewer).then_some((color_space, path.as_str(), left.depth > 32));
            run.engine.ocio_image_color_transform(input, with_view)?
        };
        let display = if with_view && source.is_some() {
            Some(crate::handlers::render::scene_display_view(run.engine)?.0)
        } else { None };
        let repeat=matches!(args.get(6),Some(HostValue::Bool(true)));
        let (width,height)=if repeat&&source_w.max(source_h)>side {
            let max=source_w.max(source_h);
            ((source_w*side/max).max(1),(source_h*side/max).max(1))
        } else {(source_w,source_h)};
        let chan=|n:f32|(n.clamp(0.,1.)*255.).round() as u8;
        let rgba=|eye:usize,x:usize,y:usize|{
            use ba_core::dom::media::RenderChannel;
            let (px,z)=if eye==0 {(&left,left_z)}else{
                let (right,z)=other.as_ref().expect("stereo eye");
                (right,*z)
            };
            let i=y*eye_w+x;
            let pixel=&px.rgba[i*4..i*4+4];
            let alpha=pixel[3];
            if depth {
                let top=(eye_h-1-y)*eye_w+x;
                let z=match z {
                    Some(RenderChannel::Plane(v))=>v[top],
                    Some(RenderChannel::Unsigned(v))=>v[top] as f32,
                    Some(RenderChannel::Rgba(c))=>pixel[*c],
                    None=>pixel[0],
                };
                let z=((far-z)/(far-near)).clamp(0.,1.);
                let l=chan(z*z*(3.-2.*z));
                return [l,l,l,255];
            }
            if channels=="ALPHA" {let a=chan(alpha);return [a,a,a,255];}
            let mut rgb=[pixel[0],pixel[1],pixel[2]];
            if associated&&alpha!=0.&&alpha!=1. {rgb=rgb.map(|n|n/alpha);}
            if let Some(source)=&source {rgb=source.apply(rgb);}
            if let Some(display)=&display {rgb=display.apply(rgb);}
            let [r,g,b]=match channels.as_ref() {"RED"=>[rgb[0];3],"GREEN"=>[rgb[1];3],"BLUE"=>[rgb[2];3],_=>rgb}.map(chan);
            [r,g,b,if channels=="COLOR_ALPHA"{chan(alpha)}else{255}]
        };
        let anaglyph=stereo.map(|(f,_)|f.channel_eyes());
        let sample=|phase,x,y|{
            let x=x*source_w/width;
            let y=y*source_h/height;
            let Some((format,_))=stereo else{return rgba(0,x,y);};
            match mode {
                0=>{
                    let l=rgba(0,x,y);let r=rgba(1,x,y);let plane=[l,r];
                    let [red,green,blue]=anaglyph.unwrap();
                    [plane[red][0],plane[green][1],plane[blue][2],l[3].max(r[3])]
                }
                1=>rgba(format.interlace_eye(x,y),x,y),
                2=>rgba(phase,x,y),
                3=>rgba(format.slot(0,x/eye_w),x%eye_w,y),
                4=>rgba(format.slot(1,y/eye_h),x,y%eye_h),
                _=>rgba(0,x,y),
            }
        };
        let stamp = [selected.layer, selected.pass, selected.view];
        let token = |rev| format!("{rev:x}:{:x}:{tile:?}:{frame:?}:{channels}:{side}:{repeat}:{stamp:?}", image.old());
        let delta = if !depth && !viewer && stereo.is_none() && width == eye_w && height == eye_h {
            run.engine.apidata_paint_bounds(image,tile).and_then(|(before,[x0,y0,x1,y1])| {
                (matches!(args.get(8),Some(HostValue::String(s)) if s.to_string_lossy() == token(before))
                    && x0 < x1 && y0 < y1 && x1 <= width && y1 <= height)
                    .then_some([x0,height-y1,x1,height-y0])
            })
        } else {None};
        let [x0,y0,x1,y1] = delta.unwrap_or([0,0,width,height]);
        let mut scratch=Vec::new();
        let mut chunks=|phase|{
            let mut result=Vec::new();
            for band in (y0/side*side..y1).step_by(side) {
                let y=y0.max(band);
                let h=(band+side).min(y1)-y;
                for part in (x0/side*side..x1).step_by(side) {
                    let x=x0.max(part);
                    let w=(part+side).min(x1)-x;
                    scratch.clear();scratch.reserve(w*h*4);
                    for row in (height-y-h..height-y).rev() {
                        for col in x..x+w {scratch.extend(sample(phase,col,row));}
                    }
                    result.push(HostValue::array([HostValue::Number(x as f64),HostValue::Number(y as f64),
                        HostValue::Number(w as f64),HostValue::Number(h as f64),
                        HostValue::from(base64::engine::general_purpose::STANDARD.encode(&scratch))]));
                }
            }
            HostValue::array(result)
        };
        Ok(HostValue::object([
            ("tile",tile.map_or(HostValue::Null,|n|HostValue::Number(n as f64))),
            ("w",HostValue::Number(width as f64)),("h",HostValue::Number(height as f64)),
            ("chunks",chunks(0)),("alternate",if mode==2{chunks(1)}else{HostValue::Null}),
            ("version",HostValue::from(token(run.engine.authored_rev()))),("partial",HostValue::Bool(delta.is_some())),
        ]))
    })
}

fn image_pixels_len(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let n = match image_pixels_for_run(run, handle) {
            Ok(px) => px.rgba.len(),
            Err(_) => {
                let v = run.engine.value(handle)?;
                if v.int("source") == 3 { return Ok(HostValue::Number(0.)); }
                (v.int("gen_x").max(0) as usize)
                    .saturating_mul(v.int("gen_y").max(0) as usize)
                    .saturating_mul(4)
            }
        };
        Ok(HostValue::Number(n as f64))
    })
}

/// The whole pixel buffer as little-endian f32 bytes; a second argument replaces it.
fn image_column(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let px = image_pixels_for_run(run, handle)?;
        let Some(HostValue::Bytes(bytes)) = args.get(1) else {
            return Ok(HostValue::Bytes(px.rgba.iter().flat_map(|v| v.to_le_bytes()).collect()));
        };
        let values = float_column(bytes);
        if values.len() != px.rgba.len() || values.iter().any(|v| !v.is_finite()) {
            return Err(ShimError::value(format!("Image.pixels: expected {} finite floats", px.rgba.len())));
        }
        let mut replacement = ba_core::dom::media::ImagePixels::new(px.width, px.height, values)?;
        replacement.depth = px.depth;
        replacement.resolution = px.resolution;
        write_image_pixels(run, handle, &replacement)?;
        Ok(HostValue::Undefined)
    })
}

fn image_pixel_get(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)?;
        if !idx.is_finite() || idx.fract() != 0. || idx < 0. {
            return Ok(HostValue::Undefined);
        }
        let px = image_pixels_for_run(run, handle)?;
        Ok(match px.rgba.get(idx as usize) {
            Some(&v) => HostValue::Number(f64::from(v)),
            None => HostValue::Undefined,
        })
    })
}

fn image_pixel_set(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let idx = number(&args, 1)?;
        let val = number(&args, 2)?;
        if !val.is_finite() {
            return Err(ShimError::value("non-finite pixel value"));
        }
        let px = image_pixels_for_run(run, handle)?;
        if idx < 0. || idx.fract() != 0. || idx as usize >= px.rgba.len() {
            return Err(ShimError::range("pixel index out of range"));
        }
        let mut px = std::sync::Arc::unwrap_or_clone(px);
        px.rgba[idx as usize] = val as f32;
        write_image_pixels(run, handle, &px)?;
        Ok(HostValue::Undefined)
    })
}

fn image_dirty_fn(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        Ok(HostValue::Bool(run.engine.image_is_dirty(handle)))
    })
}

fn image_scale_fn(args: Vec<HostValue>) -> Host {
    step("Image", |run| {
        let handle = run.refs.record(number(&args, 0)?)?;
        let w = number(&args, 1)?;
        let h = number(&args, 2)?;
        if !w.is_finite()
            || !h.is_finite()
            || w.fract() != 0.0
            || h.fract() != 0.0
            || w < 1.0
            || h < 1.0
        {
            return Err(ShimError::range(
                "Image.scale(width, height): dimensions must be positive integers",
            ));
        }
        let current = image_pixels_for_run(run, handle)?;
        run.engine
            .image_scale(handle, w as u32, h as u32, &current)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn image_reload_fn(args: Vec<HostValue>) -> Host {
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(HostValue::Interrupt);
        }
        if let Some(error) = run.policy.function_refusal("Image", "reload") {
            return Err(refused(run, error));
        }
        let handle = run
            .refs
            .record(number(&args, 0).map_err(|e| thrown(&e))?)
            .map_err(|e| thrown(&e))?;
        let step_res = (|| -> Rna<()> {
            let raw = run.engine.image_filepath(handle)?;
            let source = run.engine.value(handle)?.int("source");
            if source == 6 && (raw.contains("<UDIM>") || raw.contains("<UVTILE>")) {
                if run.engine.image_pack_entries(handle)?.is_empty() || run.engine.image_is_ephemeral_packed(handle) {
                    super::super::ops::reload_tiled(run, handle, &raw)?;
                } else {
                    run.engine.apidata_image_buffers_free(handle)?;
                }
            } else if !raw.is_empty() {
                let first = if source == 2 {
                    super::apidata::image_raw_path(run.engine, handle, 1, None)?
                } else {
                    raw.clone()
                };
                let resolved = resolve_caller_media_path(run, &first, "Image.reload")?;
                run.engine.apidata_image_buffers_free(handle)?;
                if super::apidata::is_movie(&resolved) {
                    let info = super::apidata::movie_info(&resolved)?;
                    run.engine
                        .set_image_external_meta(handle, &raw, info.size[0], info.size[1])?;
                    run.engine.apidata_image_movie_meta(handle)?;
                } else {
                    let px = ba_core::dom::media::decode_bounded_image_pixels(
                        &super::apidata::read_bounded(&resolved)?,
                    )?;
                    let source = run.engine.value(handle)?.int("source");
                    if source == 1 {
                        run.engine
                            .set_image_external_meta(handle, &raw, px.width, px.height)?;
                    }
                    run.engine
                        .apidata_remember_pixels(handle, 0, Some(resolved.clone()), px);
                }
                run.commands.media_id_loaded(run.engine, handle);
            } else {
                run.engine.apidata_image_buffers_free(handle)?;
            }
            run.touched = true;
            Ok(())
        })();
        step_res
            .map(|()| HostValue::Undefined)
            .map_err(|e| thrown(&e))
    });
    outcome.unwrap_or_else(|| Err(not_serving("Image.reload")))
}

fn image_pixels_foreach<'a>(cx: &mut HostCtx<'a>, args: Args<'a>) -> Result<Val<'a>, Val<'a>> {
    let fail = |cx: &mut HostCtx<'a>, error: &ShimError| {
        let thrown = cx.error(&error.message);
        let code = cx.string(error.kind);
        let _ = cx.set(thrown, "code", code);
        thrown
    };
    let Some(id) = args.get(0).as_f64() else {
        return Err(cx.error("imgpx: expected image handle"));
    };
    let write = args.get(2).as_bool() == Some(true);
    let kind = cx
        .text(args.get(3))
        .map(|t| t.into_owned())
        .unwrap_or_default();
    if kind != "Float32Array" {
        return Err(fail(
            cx,
            &ShimError::value("Image.pixels.foreach_get/set requires a Float32Array"),
        ));
    }
    let Some(bytes) = cx.bytes_mut(args.get(1)) else {
        return Err(fail(cx, &ShimError::value("expected a Float32Array")));
    };
    let outcome = with_run(|run| {
        if run.cancelled() {
            return Err(ShimError::invalid("script.run cancelled"));
        }
        let handle = run.refs.record(id)?;
        let px = image_pixels_for_run(run, handle)?;
        let items = bytes.len() / 4;
        if items != px.rgba.len() {
            return Err(ShimError::value(format!(
                "Image.pixels: expected {} floats, got {items}",
                px.rgba.len()
            )));
        }
        if write {
            let vals = float_column(bytes);
            if vals.iter().any(|v| !v.is_finite()) {
                return Err(ShimError::value("non-finite pixel value"));
            }
            let mut replacement = ba_core::dom::media::ImagePixels::new(px.width, px.height, vals)?;
            replacement.depth = px.depth;
            replacement.resolution = px.resolution;
            write_image_pixels(run, handle, &replacement)?;
        } else {
            for (slot, value) in bytes.as_chunks_mut::<4>().0.iter_mut().zip(&px.rgba) {
                *slot = value.to_le_bytes();
            }
        }
        Ok(())
    });
    match outcome {
        Some(Ok(())) => Ok(Val::undefined()),
        Some(Err(e)) => Err(fail(cx, &e)),
        None => Err(cx.error("Image.pixels: session not serving")),
    }
}

pub(super) fn image_pixels_for_run(
    run: &Run<'_>,
    image: Handle,
) -> Rna<std::sync::Arc<ba_core::dom::media::ImagePixels>> {
    image_user_pixels(run, image, None, None)
}

pub(in crate::native_script_ops) fn image_user_pixels(
    run: &Run<'_>,
    image: Handle,
    index: Option<i64>,
    tile: Option<i64>,
) -> Rna<std::sync::Arc<ba_core::dom::media::ImagePixels>> {
    image_user_view_pixels(run,image,index,tile,0)
}

pub(super) struct ImagePassChoices<'a> {
    pub layers:Vec<&'a str>,
    pub passes:Vec<&'a str>,
    pub views:Vec<&'a str>,
    pub stereo:Option<[usize;2]>,
    pub eye:usize,
    pub layer:usize,
    pub pass:usize,
    pub view:usize,
}

impl<'a> ImagePassChoices<'a> {
    pub(super) fn new(rows:Option<&'a [ba_core::dom::media::EditorRenderPass]>,image:Option<ba_blend::Value<'a>>,user:Option<ba_blend::Value<'_>>)->Self {
        let index=|field|user.map_or(0,|u|u.int(field).max(0) as usize);
        let layer=index("iuser.layer");
        let pass=index("iuser.pass");
        let eye=index("iuser.multiview_eye").min(1);
        let mut views=image.into_iter().flat_map(|im|im.list("views")).map(|v|v.string("name")).collect::<Vec<_>>();
        if views.is_empty()&&image.is_some_and(|im|crate::native_assets_ops::image::Stereo::from_image(im).is_some()) {
            views.extend(["left","right"]);
        }
        let mut layers=Vec::new();
        let mut passes=Vec::new();
        for row in rows.into_iter().flatten() {
            if !layers.contains(&row.layer.as_str()) {layers.push(row.layer.as_str());}
            if !row.view.is_empty()&&!views.contains(&row.view.as_str()) {views.push(row.view.as_str());}
        }
        for row in rows.into_iter().flatten().filter(|p|layers.get(layer).is_some_and(|name|*name==p.layer)) {
            if !passes.contains(&row.pass.as_str()){passes.push(row.pass.as_str());}
        }
        if let Some(combined)=passes.iter().position(|p|*p=="Combined"){passes[..=combined].rotate_right(1);}
        let stereo=views.iter().position(|v|v.eq_ignore_ascii_case("left")).zip(
            views.iter().position(|v|v.eq_ignore_ascii_case("right"))).map(|(left,right)|[left,right]);
        let view=if user.is_some_and(|u|u.int("iuser.flag")&(1<<4)!=0) {
            stereo.map_or(index("iuser.view"),|pair|pair[eye])
        } else {index("iuser.view")};
        Self {layers,passes,views,stereo,eye,layer,pass,view}
    }

    fn depth_name(name:&str)->bool {
        matches!(name.rsplit('.').next().unwrap_or(name),"Z"|"z"|"Depth"|"depth"|"ZDepth"|"ZDEPTH")
    }

    fn depth_channel<'r>(&self,row:&'r ba_core::dom::media::EditorRenderPass)->Option<&'r ba_core::dom::media::RenderChannel> {
        row.channels.iter().find(|(name,_)|Self::depth_name(name)).or_else(||
            (Self::depth_name(&row.pass)||row.pixels.scalar).then(||row.channels.first()).flatten()).map(|(_,chan)|chan)
    }

    pub(super) fn pick<'r>(&self,rows:&'r [ba_core::dom::media::EditorRenderPass],depth:bool)->Option<&'r ba_core::dom::media::EditorRenderPass> {
        self.pick_view(rows,depth,self.view)
    }

    pub(super) fn pick_view<'r>(&self,rows:&'r [ba_core::dom::media::EditorRenderPass],depth:bool,view:usize)->Option<&'r ba_core::dom::media::EditorRenderPass> {
        let layer=*self.layers.get(self.layer)?;
        let pass=self.passes.get(self.pass).or_else(||self.passes.first()).copied();
        let view=self.views.get(view).or_else(||self.views.first()).copied().unwrap_or("");
        let mut best=None;
        let mut rank=0;
        for row in rows.iter().filter(|r|r.layer==layer&&(r.view==view||self.stereo.is_none()&&r.view.is_empty())) {
            let active=Some(row.pass.as_str())==pass;
            let priority=if depth {
                if Self::depth_name(&row.pass)||row.channels.iter().any(|(name,_)|Self::depth_name(name)) {
                    if active{3}else{2}
                } else if active&&row.pixels.scalar{1}else{continue;}
            } else if active {1} else {continue;};
            let candidate=priority*2+usize::from(row.view==view);
            if candidate>rank {best=Some(row);rank=candidate;}
        }
        best
    }
}

pub(in crate::native_script_ops) fn image_editor_pixels(
    run: &Run<'_>,
    space: Handle,
    image: Handle,
    frame: i64,
    tile: Option<i64>,
) -> Rna<std::sync::Arc<ba_core::dom::media::ImagePixels>> {
    let user=run.engine.value(space)?;
    let data=run.engine.value(image)?;
    let rows=run.engine.image_editor_render_passes(image);
    let selected=ImagePassChoices::new(rows,Some(data),Some(user));
    let selection=[selected.layer,selected.pass,selected.view];
    if let Some(rows)=rows {
        return selected.pick(rows,false).map(|p|std::sync::Arc::clone(&p.pixels))
            .ok_or_else(||ShimError::missing("image render pass for this view"));
    }
    if data.int("source") == 1 && data.int("type") == 1 {
        return super::file_exr::pixels(run, image, selection);
    }
    image_user_view_pixels(run, image, Some(frame), tile, selection[2])
}

pub(in crate::native_script_ops) fn image_user_view_pixels(
    run:&Run<'_>,image:Handle,index:Option<i64>,tile:Option<i64>,view:usize,
) -> Rna<std::sync::Arc<ba_core::dom::media::ImagePixels>> {
    use ba_core::dom::media::ImagePixels;
    let v = run.engine.value(image)?;
    let source = v.int("source");
    let stereo=crate::native_assets_ops::image::Stereo::from_image(v);
    let split=|pixels| match stereo {
        Some(s)=>s.split(pixels,view).map_err(ShimError::value),
        None=>Ok(pixels),
    };
    if source == 5 {
        let pixels = match v.int("type") {
            4 => run.engine.image_editor_render_pixels(image, Some([0, 0, view])),
            5 => run.engine.editor_current_viewer_pixels(),
            _ => None,
        };
        if let Some(pixels) = pixels {
            return Ok(pixels);
        }
    }
    if source==1 && v.int("type")==1 {
        return super::file_exr::pixels(run,image,[0,0,view]);
    }
    let frame = if source == 3 || source == 2 {
        index.unwrap_or_else(|| v.int("lastframe").max(1))
    } else {
        0
    };
    let tile = if source == 6 {
        tile.or_else(|| v.follow("tiles.first").map(|v| v.int("tile_number")))
    } else {
        None
    };
    let slot = if view==0 { tile.unwrap_or(frame) } else { -((view as i64)<<32 | (tile.unwrap_or(frame)&0xFFFF_FFFF)) };
    if view==0 && matches!(source, 2 | 3) && let Some(pixels) = run.engine.image_editor_sequence_get(image, frame) {
        return Ok(pixels);
    }
    if let Some(pixels) = run.engine.apidata_cached_pixels(image, slot, None) {
        return Ok(pixels);
    }
    // Before a render Blender has no buffer for its result, and a 256 px placeholder for a viewer.
    if source == 5 && matches!(v.int("type"), 4 | 5) {
        if v.int("type") == 4 {
            return Err(ShimError::missing("no render result"));
        }
        return Ok(std::sync::Arc::new(ImagePixels::new(256, 256, vec![0.; 256 * 256 * 4])?));
    }
    if let Some(pixels) = run.engine.apidata_inline_view(image,tile,if stereo.is_some() {0} else {view})? {
        let pixels=split(pixels)?;
        return Ok(run
            .engine
            .apidata_remember_pixels(image, slot, None, pixels));
    }
    if !run.policy.confined() {
        let raw = super::apidata::image_raw_view_path(run.engine, image, frame, tile,view)?;
        if !raw.is_empty() {
            let resolved = resolve_caller_media_path(run, &raw, "image")?;
            if let Some(px) = run
                .engine
                .apidata_cached_pixels(image, slot, Some(&resolved))
            {
                return Ok(px);
            }
            let pixels = if source == 3 {
                let index = u32::try_from(frame.saturating_sub(1))
                    .map_err(|_| ShimError::range("invalid image movie frame"))?;
                let rgb = ba_edit::codec::movie_frame_clamped(&resolved, index)
                    .map_err(|err| ShimError::missing(format!("{}: {err}", resolved.display())))?;
                let (w, h) = rgb.dimensions();
                let row = w as usize * 3;
                let mut rgba = Vec::with_capacity(w as usize * h as usize * 4);
                for row in rgb.as_raw().chunks_exact(row).rev() {
                    for c in row.chunks_exact(3) {
                        rgba.extend([
                            c[0] as f32 / 255.,
                            c[1] as f32 / 255.,
                            c[2] as f32 / 255.,
                            1.,
                        ]);
                    }
                }
                let mut px = ImagePixels::new(w, h, rgba)?;
                px.depth = 24;
                px
            } else {
                super::file_exr::load_image(&super::apidata::read_bounded(&resolved)?,false)?.0
                    .ok_or_else(||ShimError::missing("file has no flat image pixels"))?
            };
            return Ok(run
                .engine
                .apidata_remember_pixels(image, slot, Some(resolved), split(pixels)?));
        }
    }
    let name = v.id_name();
    Err(ShimError::missing(format!(
        "Image '{name}' has no packed or readable pixels"
    )))
}

fn write_image_pixels(
    run: &mut Run<'_>,
    handle: Handle,
    pixels: &ba_core::dom::media::ImagePixels,
) -> Rna<()> {
    let image = run.engine.value(handle)?;
    let tile = if image.int("source") == 6 {
        Some(image.follow("tiles.first")
            .ok_or_else(|| ShimError::missing("tiled image has no first tile"))?
            .int("tile_number"))
    } else {
        None
    };
    let is_float = image.int("gen_flag") & 1 != 0
        || pixels
            .rgba
            .iter()
            .any(|&v| !(0.0..=1.0).contains(&v) || (v * 255.0 - (v * 255.0).round()).abs() > 1e-4);
    let fmt = if is_float { "OPEN_EXR" } else { "PNG" };
    let encoded = ba_core::dom::media::encode_image_pixels(fmt, pixels)?;
    run.engine.image_editor_store_pixels(handle, tile, &encoded)?;
    run.touched = true;
    Ok(())
}
