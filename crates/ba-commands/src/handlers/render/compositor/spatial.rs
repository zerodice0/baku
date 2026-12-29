use ba_blend::Value as Record;
use ba_protocol::CommandError;
use glam::DVec2;

use super::pixels::{Data, Pixel, Sampling, Shape, accum, frame_pixels, lerp, sample, scalar};
use super::{Arg, WHITE, node_error};

pub(super) mod filters;
mod kuwahara;
mod vector_blur;

#[derive(Clone, Copy)]
pub(super) enum Op {
    Blur,
    LegacyBlur { size: [f32; 2], relative: bool, aspect: i64 },
    AntiAliasing,
    Affine(Affine, bool),
    Flip,
    Crop(bool),
    Normalize,
    Filter,
    Despeckle,
    Dilate(bool),
    Pixelate,
    Blank,
    MapUv,
    Displace,
    Split,
    ZCombine(bool),
    Levels(usize),
    BokehImage,
    BokehBlur,
    Defocus(Defocus),
    BilateralBlur,
    DirectionalBlur,
    ToneMap,
    IdMask,
    Keying(KeyOutput, bool),
    Kuwahara,
    Convolve,
    CornerPin(bool),
    MaskToSdf(bool),
    DoubleEdge,
    Inpaint(bool),
    VectorBlur,
    RelativeToPixel { dimension: i64, vector_in: bool, vector_out: bool },
    Mask(bool),
    Lens,
}

#[derive(Clone, Copy)]
pub(super) enum Affine { Scale(f32), Translate, Transform, Rotate }

#[derive(Clone, Copy, PartialEq, Eq)]
pub(super) enum KeyOutput { Image, Matte, Edges }

#[derive(Clone, Copy)]
pub(super) struct Defocus {
    pub focal: f32,
    pub sensor: [f32; 2],
    pub sensor_fit: i64,
    pub distance: f32,
    pub blades: i32,
    pub rotation: f32,
    pub fstop: f32,
    pub max: f32,
    pub depth: bool,
    pub scale: f32,
}

pub(super) fn operation(
    n: Record<'_>,
    output: &str,
    render_percent: f32,
    gpu: bool,
) -> Result<Option<(Op, Vec<Arg>)>, CommandError> {
    let f = Arg::float;
    let m = Arg::menu;
    let c = Arg::color;
    let v = Arg::vector;
    let image = c("Image", WHITE);
    let id = n.string("idname");
    let storage = n.follow("storage");
    let (op, mut args) = match id {
        "CompositorNodeKuwahara" => (Op::Kuwahara, vec![
            image, f("Size", 6.), m("Type", 1), f("Uniformity", 4.),
            f("Sharpness", 1.), f("Eccentricity", 1.), f("High Precision", 0.),
        ]),
        "CompositorNodeConvolve" => (Op::Convolve, vec![
            image, m("Kernel Data Type", 0), f("Float Kernel", 0.),
            c("Color Kernel", [0.; 4]), f("Normalize Kernel", 1.),
        ]),
        "CompositorNodeCornerPin" => (Op::CornerPin(output == "Plane"), vec![
            image, v("Upper Left", 0., 1.), v("Upper Right", 1., 1.),
            v("Lower Left", 0., 0.), v("Lower Right", 1., 0.),
            m("Interpolation", 1), m("Extension X", 0), m("Extension Y", 0),
        ]),
        "CompositorNodeMaskToSDF" => (Op::MaskToSdf(output == "Nearest Pixel"), vec![
            Arg::boolean("Mask", false),
        ]),
        "CompositorNodeDoubleEdgeMask" => (Op::DoubleEdge, vec![
            f("Outer Mask", 0.8), f("Inner Mask", 0.8),
            Arg::boolean("Image Edges", false), Arg::boolean("Only Inside Outer", false),
        ]),
        "CompositorNodeInpaint" => (Op::Inpaint(gpu), vec![image, f("Size", 0.)]),
        "CompositorNodeVecBlur" => (Op::VectorBlur, vec![
            image, Arg::vector4("Speed", [0.; 4]), f("Z", 0.), f("Samples", 32.), f("Shutter", 0.5),
        ]),
        "CompositorNodeRelativeToPixel" => {
            let vector_in = n.int("custom1") == 1;
            (Op::RelativeToPixel {
                dimension: n.int("custom2"),
                vector_in,
                vector_out: output == "Vector Value",
            }, vec![if vector_in { v("Vector Value|Value", 0., 0.) } else { f("Float Value|Value", 0.) }, image])
        }
        "CompositorNodeKeying" => {
            let output = match output {
                "Image" => KeyOutput::Image,
                "Matte" => KeyOutput::Matte,
                "Edges" => KeyOutput::Edges,
                _ => return Ok(None),
            };
            let old_f = |field, default| storage.and_then(|s| s.field(field)).map_or(default, |v| v.float(""));
            let old_i = |field, default| storage.and_then(|s| s.field(field)).map_or(default, |v| v.int("") as f32);
            (Op::Keying(output, gpu), vec![
                image, Arg::color("Key Color|Screen Color", [1.; 4]),
                f("Preprocess Blur Size", old_i("blur_pre", 0.)),
                f("Key Balance", old_f("screen_balance", 0.5)),
                f("Black Level", old_f("clip_black", 0.)),
                f("White Level", old_f("clip_white", 1.)),
                f("Edge Search Size", old_i("edge_kernel_radius", 3.)),
                f("Edge Tolerance", old_f("edge_kernel_tolerance", 0.1)),
                f("Garbage Matte", 0.), f("Core Matte", 0.),
                f("Postprocess Blur Size", old_i("blur_post", 0.)),
                f("Postprocess Dilate Size", old_i("dilate_distance", 0.)),
                f("Postprocess Feather Size", old_i("feather_distance", 0.)),
                m("Feather Falloff", old_i("feather_falloff", 0.) as i32),
                f("Despill Strength", old_f("despill_factor", 1.)),
                f("Despill Balance", old_f("despill_balance", 0.5)),
            ])
        }
        "CompositorNodeAntiAliasing" => {
            let old = storage.filter(|s| s.ty() == "NodeAntiAliasingData");
            (Op::AntiAliasing, vec![
                image,
                f("Threshold", old.map_or(0.2, |s| s.float("threshold"))),
                f("Contrast Limit", old.map_or(2., |s| s.float("contrast_limit") * 10.)),
                f("Corner Rounding", old.map_or(0.25, |s| s.float("corner_rounding"))),
            ])
        }
        "CompositorNodeIDMask" => (
            Op::IdMask,
            vec![f("ID value|ID Value", 1.), f("Index", n.int("custom1") as f32), f("Anti-Alias", n.int("custom2") as f32)],
        ),
        "CompositorNodeTonemap" => {
            let old = storage.filter(|s| s.ty() == "NodeTonemap");
            let opt = |name, default| old.map_or(default, |s| s.float(name));
            (Op::ToneMap, vec![
                image, m("Type", old.map_or(1, |s| s.int("type") as i32)),
                f("Key", opt("key", 0.18)), f("Balance", opt("offset", 1.)), f("Gamma", opt("gamma", 1.)),
                f("Intensity", opt("f", 0.)), f("Contrast", opt("m", 0.)),
                f("Light Adaptation", opt("a", 0.)), f("Chromatic Adaptation", opt("c", 0.)),
            ])
        }
        "CompositorNodeBilateralblur" => (
            Op::BilateralBlur,
            vec![
                image, c("Determinator", WHITE),
                f("Size", storage.map_or(0., |s| s.float("sigma_space").round())),
                f("Threshold", storage.map_or(0.1, |s| s.float("sigma_color"))),
            ],
        ),
        "CompositorNodeDBlur" => (
            Op::DirectionalBlur,
            vec![
                image, f("Samples", storage.map_or(1., |s| s.int("iter") as f32)),
                v("Center", storage.map_or(0.5, |s| s.float("center_x")), storage.map_or(0.5, |s| s.float("center_y"))),
                f("Rotation", storage.map_or(0., |s| s.float("spin"))),
                f("Scale", storage.map_or(1., |s| 1. + s.float("zoom"))),
                f("Translation Amount", storage.map_or(0., |s| s.float("distance"))),
                f("Translation Direction", storage.map_or(0., |s| s.float("angle"))),
            ],
        ),
        "CompositorNodeBokehImage" => (
            Op::BokehImage,
            vec![
                f("Flaps", storage.map_or(5., |s| s.int("flaps") as f32)),
                f("Angle", storage.map_or(0., |s| s.float("angle"))),
                f("Roundness", storage.map_or(0., |s| s.float("rounding"))),
                f("Catadioptric Size", storage.map_or(0., |s| s.float("catadioptric"))),
                f("Color Shift", storage.map_or(0., |s| s.float("lensshift"))),
            ],
        ),
        "CompositorNodeBokehBlur" => (
            Op::BokehBlur,
            vec![image, c("Bokeh", WHITE), f("Size", 1.), f("Mask|Bounding Box", 1.), f("Extend Bounds", 0.)],
        ),
        "CompositorNodeMapUV" => (
            Op::MapUv,
            vec![image, Arg::vector3("UV", [0., 0., 1.]), m("Interpolation", 1), m("Extension X", 0), m("Extension Y", 0)],
        ),
        "CompositorNodeDisplace" => (
            Op::Displace,
            vec![image, v("Displacement|Vector", 0., 0.), f("X Scale", 1.), f("Y Scale", 1.), m("Interpolation", 1), m("Extension X", 0), m("Extension Y", 0)],
        ),
        "CompositorNodeSplit" => (
            Op::Split,
            vec![
                image, c("Image_001", WHITE), v("Position", 0.5, 0.5),
                f("Rotation", std::f32::consts::FRAC_PI_4),
            ],
        ),
        "CompositorNodeZcombine" => (
            Op::ZCombine(matches!(output, "Z" | "Depth")),
            vec![
                c("A|Image", WHITE), f("Depth A|Z|Depth", 1.), c("B|Image_001", WHITE),
                f("Depth B|Z_001|Depth_001", 1.),
                Arg::boolean("Use Alpha", n.int("custom1") != 0),
                Arg::boolean("Anti-Alias", n.int("custom2") == 0),
            ],
        ),
        "CompositorNodeLevels" => (
            Op::Levels(match output {
                "Mean" => 0,
                "Std Dev" | "Standard Deviation" => 1,
                "Minimum" => 2,
                "Maximum" => 3,
                _ => return Err(node_error(n, "unknown Levels output")),
            }),
            vec![image, m("Channel", n.int("custom1").max(1) as i32)],
        ),
        "CompositorNodeBlur" => {
            if let Some(st) = storage.filter(|s| s.ty() == "NodeBlurData")
                && !n.list("inputs").any(|socket| socket.string("identifier") == "Type")
            {
                let relative = st.int("relative") != 0;
                let size = if relative { [st.float("percentx") * 0.01, st.float("percenty") * 0.01] }
                    else { [st.int("sizex") as f32, st.int("sizey") as f32] };
                (Op::LegacyBlur { size, relative, aspect: st.int("aspect") }, vec![
                    image, f("Size", 1.), m("Type", st.int("filtertype") as i32),
                    f("Extend Bounds", f32::from(n.int("custom1") & (1 << 1) != 0)),
                    f("Separable", f32::from(st.int("bokeh") == 0)),
                ])
            } else {
                (Op::Blur, vec![image, v("Size", 0., 0.), m("Type", 5), f("Extend Bounds", 0.), f("Separable", 1.)])
            }
        }
        "CompositorNodeScale" => (
            Op::Affine(Affine::Scale(render_percent), gpu),
            vec![
                image,
                f("X", 1.),
                f("Y", 1.),
                m("Type", n.int("custom1") as i32),
                m("Frame Type", n.int("custom2") as i32),
            ],
        ),
        "CompositorNodeTranslate" => (Op::Affine(Affine::Translate, gpu), vec![image, f("X", 0.), f("Y", 0.)]),
        "CompositorNodeRotate" => (Op::Affine(Affine::Rotate, gpu), vec![image, f("Angle|Degr", 0.)]),
        "CompositorNodeFlip" => (
            Op::Flip,
            vec![
                image,
                f("Flip X", if n.int("custom1") != 1 { 1. } else { 0. }),
                f("Flip Y", if n.int("custom1") != 0 { 1. } else { 0. }),
            ],
        ),
        "CompositorNodeCrop" => {
            let legacy = storage.filter(|s| s.ty() == "NodeTwoXYs");
            let relative = legacy.is_some() && n.int("custom2") != 0;
            let [x, y, w, h] = legacy.map_or([0., 0., 1920., 1080.], |s| {
                let [x1, x2, y1, y2] = if relative {
                    ["fac_x1", "fac_x2", "fac_y1", "fac_y2"].map(|key| s.float(key))
                } else {
                    ["x1", "x2", "y1", "y2"].map(|key| s.int(key) as f32)
                };
                [x1, y2, x2 - x1, y1 - y2]
            });
            (Op::Crop(relative), vec![
                image, f("X", x), f("Y", y), f("Width", w), f("Height", h),
                f("Alpha Crop", f32::from(legacy.is_some() && n.int("custom1") == 0)),
            ])
        }
        "CompositorNodeNormalize" => (Op::Normalize, vec![f("Value", 0.)]),
        "CompositorNodeFilter" => (Op::Filter, vec![image, f("Fac|Factor", 1.), m("Type", n.int("custom1") as i32)]),
        "CompositorNodeDespeckle" => (Op::Despeckle, vec![
            image, f("Fac|Factor", 1.), f("Color Threshold", 0.5), f("Neighbor Threshold", 0.5),
        ]),
        "CompositorNodeDilateErode" => (
            Op::Dilate(gpu),
            vec![f("Mask", 0.), f("Size", n.int("custom2") as f32), m("Type", n.int("custom1") as i32), f("Falloff Size", 0.), m("Falloff", 0)],
        ),
        "CompositorNodePixelate" => (Op::Pixelate, vec![c("Color|Image", WHITE), f("Size", 1.)]),
        "CompositorNodeBlankImage" => (Op::Blank, vec![c("Color", [0., 0., 0., 1.]), v("Size", 1920., 1080.)]),
        "CompositorNodeTransform" => (
            Op::Affine(Affine::Transform, gpu),
            vec![
                image,
                f("X", 0.),
                f("Y", 0.),
                f("Angle", 0.),
                f("Scale", 1.),
            ],
        ),
        "CompositorNodeBoxMask" | "CompositorNodeEllipseMask" => (
            Op::Mask(id == "CompositorNodeEllipseMask"),
            vec![
                f("Mask", 0.),
                f("Value", 1.),
                v("Position", storage.map_or(0.5, |s| s.float("x")), storage.map_or(0.5, |s| s.float("y"))),
                v("Size", storage.map_or(0.2, |s| s.float("width")), storage.map_or(0.1, |s| s.float("height"))),
                f("Rotation", storage.map_or(0., |s| s.float("rotation"))),
                m("Operation", n.int("custom1") as i32),
            ],
        ),
        "CompositorNodeLensdist" => (
            Op::Lens,
            vec![
                image,
                m("Type", i32::from(storage.is_some_and(|s| s.int("proj") != 0))),
                f("Distortion", 0.),
                f("Dispersion", 0.),
                f("Jitter", f32::from(u8::from(storage.is_some_and(|s| s.int("jit") != 0)))),
                f("Fit", f32::from(u8::from(storage.is_some_and(|s| s.int("fit") != 0)))),
            ],
        ),
        _ => return Ok(None),
    };
    if matches!(op, Op::Affine(..)) {
        args.extend([
            m("Interpolation", 1),
            m("Extension X", 0),
            m("Extension Y", 0),
        ]);
    }
    let expected = match op {
        Op::Mask(_) | Op::Dilate(_) | Op::DoubleEdge => "Mask",
        Op::Normalize => "Value",
        Op::IdMask => "Alpha",
        Op::Pixelate => "Color",
        Op::ZCombine(false) if output == "Result" => "Result",
        Op::CornerPin(true) => "Plane",
        Op::MaskToSdf(false) => "SDF",
        Op::MaskToSdf(true) => "Nearest Pixel",
        Op::Keying(KeyOutput::Matte, _) => "Matte",
        Op::Keying(KeyOutput::Edges, _) => "Edges",
        _ => "Image",
    };
    if output != expected && !matches!(op, Op::Levels(_) | Op::ZCombine(true) | Op::RelativeToPixel { .. })
        && !(matches!(op, Op::Pixelate) && output == "Image")
    {
        return Err(node_error(n, "unknown spatial output"));
    }
    Ok(Some((op, args)))
}

impl Op {
    pub(super) fn apply<'a>(self, a: &[Data<'a>], frame: Shape) -> Result<Data<'a>, String> {
        match self {
            Self::Kuwahara => Ok(kuwahara::apply(a)),
            Self::Convolve => filters::convolve(a),
            Self::CornerPin(mask) => filters::corner_pin(a, mask),
            Self::MaskToSdf(nearest) => Ok(filters::mask_to_sdf(&a[0], nearest)),
            Self::DoubleEdge => Ok(filters::double_edge(a)),
            Self::Inpaint(gpu) => Ok(filters::inpaint(a, gpu)),
            Self::VectorBlur => Ok(vector_blur::apply(a)),
            Self::Blur => blur(a),
            Self::LegacyBlur { mut size, relative, aspect } => {
                if relative && let Some(s) = a[0].shape() {
                    size[0] *= if aspect == 1 { s.h } else { s.w } as f32;
                    size[1] *= if aspect == 2 { s.w } else { s.h } as f32;
                }
                let size = a[1].clone().map(|p| [size[0] * p[0], size[1] * p[0], 0., 0.]);
                blur(&[a[0].clone(), size, a[2].clone(), a[3].clone(), a[4].clone()])
            }
            Self::AntiAliasing => {
                let threshold = a[1].scalar("Threshold")?.clamp(0., 1.) / 2.;
                let contrast = a[2].scalar("Contrast Limit")?.max(0.);
                let corners = (a[3].scalar("Corner Rounding")?.clamp(0., 1.) * 100.).trunc() / 100.;
                Ok(super::smaa::apply(a[0].clone(), [0.2126, 0.7152, 0.0722], threshold, contrast, corners))
            }
            Self::Mask(ellipse) => mask(a, frame, ellipse),
            Self::Lens => lens(a),
            Self::Affine(affine, gpu) => transform(affine, gpu, a, frame),
            Self::Flip => flip(a),
            Self::Crop(relative) => crop(a, relative),
            Self::Normalize => Ok(normalize(&a[0])),
            Self::Filter => filter(a),
            Self::Despeckle => despeckle(a),
            Self::Dilate(gpu) => dilate(a, gpu),
            Self::Pixelate => pixelate(a),
            Self::MapUv => map_uv(a),
            Self::Displace => displace(a),
            Self::Split => split(a, frame),
            Self::ZCombine(depth) => z_combine(a, depth),
            Self::Levels(statistic) => levels(a, statistic),
            Self::BokehImage => bokeh_image(a),
            Self::BokehBlur => bokeh_blur(a, false, None),
            Self::Defocus(settings) => defocus(a, settings),
            Self::BilateralBlur => bilateral_blur(a),
            Self::DirectionalBlur => directional_blur(a),
            Self::ToneMap => tone_map(a),
            Self::RelativeToPixel { dimension, vector_in, vector_out } => {
                let s = a[1].shape().unwrap_or(Shape { w: 1, h: 1 });
                let (w, h) = (s.w as f32, s.h as f32);
                let d = match dimension {
                    0 => [w, h],
                    1 => [w; 2],
                    2 => [h; 2],
                    3 => [w.max(h); 2],
                    4 => [w.min(h); 2],
                    5 => [w.hypot(h); 2],
                    _ => return Err("unknown Relative to Pixel reference dimension".into()),
                };
                Ok(a[0].clone().map_domain(|p| {
                    if vector_out { [p[0] * d[0], p[usize::from(vector_in)] * d[1], 0., 0.] }
                    else { scalar(p[0] * d[0]) }
                }))
            }
            Self::Keying(output, gpu) => keying(a, output, gpu),
            Self::IdMask => {
                let index = a[1].scalar("Index")?.max(0.);
                let mask = a[0].clone().map(|p| scalar(f32::from(p[0].round() == index)));
                Ok(if a[2].scalar("Anti-Alias")? != 0. {
                    super::smaa::apply(mask, [1., 0., 0.], 0.1, 2., 0.25)
                } else { mask })
            }
            Self::Blank => {
                // Blender's single-value inputs use a zero value when a loaded file
                // contains a link from an image instead of a single value.
                let [w, h, ..] = a[1].constant("Size").unwrap_or([0.; 4]);
                let shape = Shape::new(w.max(1.) as u32, h.max(1.) as u32).map_err(|e| e.to_string())?;
                let color = a[0].constant("Color").unwrap_or([0.; 4]);
                Ok(Data::owned(shape, vec![color; shape.len()]))
            }
        }
    }
}

fn mask(a: &[Data<'_>], frame: Shape, ellipse: bool) -> Result<Data<'static>, String> {
    let shape = a[0].shape().or_else(|| a[1].shape()).unwrap_or(frame);
    let [px, py, ..] = a[2].constant("Position")?;
    let [w, h, ..] = a[3].constant("Size")?;
    let (sin, cos) = a[4].scalar("Rotation")?.sin_cos();
    let op = a[5].scalar("Operation")? as i32;
    if !(0..=3).contains(&op) {
        return Err(format!("unknown mask operation {op}"));
    }
    let aspect = shape.h as f32 / shape.w as f32;
    Ok(Data::owned(
        shape,
        frame_pixels(shape, |x, y| {
            let u = x as f32 / shape.w.saturating_sub(1).max(1) as f32 - px;
            let v =
                ((shape.h - 1 - y) as f32 / shape.h.saturating_sub(1).max(1) as f32 - py) * aspect;
            let (u, v) = (cos * u + sin * v, cos * v - sin * u);
            let inside = if ellipse {
                (2. * u / w).powi(2) + (2. * v / h).powi(2) < 1.
            } else {
                u.abs() < w / 2. && v.abs() < h / 2.
            };
            let base = a[0].pixel(shape, x, y)[0];
            let val = a[1].pixel(shape, x, y)[0];
            scalar(if inside {
                match op {
                    0 => base.max(val),
                    1 => (base - val).clamp(0., 1.),
                    2 => base * val,
                    _ => {
                        if base > 0. {
                            0.
                        } else {
                            val
                        }
                    }
                }
            } else if op == 2 {
                0.
            } else {
                base
            })
        }),
    ))
}

fn transform<'a>(op: Affine, gpu: bool, a: &[Data<'a>], frame: Shape) -> Result<Data<'a>, String> {
    let Some(input) = a[0].shape() else {
        return Ok(a[0].clone());
    };
    let get = |i: usize, name| a[i].scalar(name);
    let n = a.len();
    let interp = get(n - 3, "Interpolation")? as i32;
    let extension = [
        get(n - 2, "Extension X")? as i32,
        get(n - 1, "Extension Y")? as i32,
    ];
    if !(0..=3).contains(&interp) || extension.iter().any(|e| !(0..=2).contains(e)) {
        return Err("unsupported interpolation or extension option".into());
    }
    let size = [input.w as f32, input.h as f32];
    let (mut scale, angle, translation) = match op {
        Affine::Translate => ([1.; 2], 0., [get(1, "X")?, get(2, "Y")?]),
        Affine::Rotate => ([1.; 2], get(1, "Angle")?, [0.; 2]),
        Affine::Transform => (
            [get(4, "Scale")?; 2],
            get(3, "Angle")?,
            [get(1, "X")?, get(2, "Y")?],
        ),
        Affine::Scale(percent) => {
            let method = get(3, "Type")? as i32;
            let resize = match method {
                0 if a[1].shape().is_some() || a[2].shape().is_some() => {
                    let source = a[0].realized();
                    let (_, p) = source.plane().expect("realized input");
                    return Ok(Data::owned(
                        input,
                        frame_pixels(input, |x, y| {
                            let sx = a[1].pixel(input, x, y)[0];
                            let sy = a[2].pixel(input, x, y)[0];
                            if sx == 0. || sy == 0. {
                                return [0.; 4];
                            }
                            let cx = (size[0] - 1.) * 0.5;
                            let cy = (size[1] - 1.) * 0.5;
                            sample(
                                p,
                                input,
                                cx + (x as f32 - cx) / sx,
                                cy + (y as f32 - cy) / sy,
                                interp,
                                extension,
                            )
                        }),
                    ));
                }
                0 => [get(1, "X")?, get(2, "Y")?],
                1 => [get(1, "X")? / size[0], get(2, "Y")? / size[1]],
                2 => [percent; 2],
                3 => {
                    let sx = frame.w as f32 / size[0];
                    let sy = frame.h as f32 / size[1];
                    match get(4, "Frame Type")? as i32 {
                        0 => [sx, sy],
                        1 => [sx.min(sy); 2],
                        2 => [sx.max(sy); 2],
                        _ => return Err("unknown Frame Type option".into()),
                    }
                }
                _ => return Err("unknown Scale Type option".into()),
            };
            (resize, 0., [0.; 2])
        }
    };
    if scale.iter().any(|v| !v.is_finite())
        || !angle.is_finite()
        || translation.iter().any(|v| !v.is_finite())
    {
        return Err("non-finite transform".into());
    }
    scale.iter_mut().for_each(|v| {
        if v.abs() < 0.0001 {
            *v = 0.0001f32.copysign(*v);
        }
    });
    if scale == [1.; 2] && angle == 0. && translation == [0.; 2] {
        return Ok(a[0].clone());
    }
    let (sin, cos) = angle.sin_cos();
    let [tx, ty] = translation;
    let [sx, sy] = scale;
    let inverse = [
        [cos / sx, sin / sx, (-cos * tx - sin * ty) / sx],
        [-sin / sy, cos / sy, (sin * tx - cos * ty) / sy],
    ];
    a[0].transformed_to_bounds(Sampling {
        forward: [[cos * sx, -sin * sy, tx], [sin * sx, cos * sy, ty]],
        inverse,
        interpolation: interp,
        extension,
        gpu_filter: (gpu && interp == 3).then(|| super::pixels::GpuFootprint::new(inverse)),
    }).map_err(|e| e.to_string())
}

fn flip<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let Some(shape) = a[0].shape() else { return Ok(a[0].clone()) };
    let sx = if a[1].scalar("Flip X")? != 0. { -1. } else { 1. };
    let sy = if a[2].scalar("Flip Y")? != 0. { -1. } else { 1. };
    let matrix = [[sx, 0., 0.], [0., sy, 0.]];
    Ok(if sx == 1. && sy == 1. {
        a[0].clone()
    } else {
        a[0].transformed(shape, Sampling {
            forward: matrix, inverse: matrix, interpolation: 0, extension: [0; 2], gpu_filter: None,
        })
    })
}

fn crop<'a>(a: &[Data<'a>], relative: bool) -> Result<Data<'a>, String> {
    let Some(input) = a[0].shape() else { return Ok(a[0].clone()) };
    let scale = if relative { [input.w as f32, input.h as f32] } else { [1.; 2] };
    let x = ((a[1].scalar("X")? * scale[0]) as usize).min(input.w - 1);
    let y = ((a[2].scalar("Y")? * scale[1]) as usize).min(input.h - 1);
    let w = ((a[3].scalar("Width")? * scale[0]) as usize).clamp(1, input.w - x);
    let h = ((a[4].scalar("Height")? * scale[1]) as usize).clamp(1, input.h - y);
    let top = input.h - y - h;
    if w == input.w && h == input.h {
        return Ok(a[0].clone());
    }
    if a[5].scalar("Alpha Crop")? != 0. {
        Ok(Data::owned(input, frame_pixels(input, |u, v| {
            if (x..x + w).contains(&u) && (top..top + h).contains(&v) {
                a[0].pixel(input, u, v)
            } else { [0.; 4] }
        })))
    } else {
        let output = Shape { w, h };
        Ok(Data::owned(output, frame_pixels(output, |u, v| a[0].pixel(input, u + x, v + top))))
    }
}

fn despeckle<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let Some(shape) = a[0].shape() else { return Ok(a[0].clone()); };
    let color_threshold = a[2].scalar("Color Threshold")?.max(0.);
    let neighbor_threshold = a[3].scalar("Neighbor Threshold")?.clamp(0., 1.);
    let corner = std::f32::consts::FRAC_1_SQRT_2;
    let weights = [[corner, 1., corner], [1., 0., 1.], [corner, 1., corner]];
    let total = 4. + 4. * corner;
    let equal_color = |x: Pixel, y: Pixel| (0..3).all(|i| (x[i] - y[i]).abs() <= color_threshold);
    let source = a[0].realized();
    let (_, pixels) = source.plane().expect("realized input");
    Ok(Data::owned(shape, frame_pixels(shape, |x, y| {
        let center = pixels[y * shape.w + x];
        let mut sum = [0.; 4];
        let mut different = [0.; 4];
        let mut count = 0.;
        for (j, row) in weights.iter().enumerate() {
            let y = (y + j).saturating_sub(1).min(shape.h - 1);
            for (i, &weight) in row.iter().enumerate() {
                if weight == 0. { continue; }
                let x = (x + i).saturating_sub(1).min(shape.w - 1);
                let c = pixels[y * shape.w + x].map(|v| v * weight);
                for k in 0..4 { sum[k] += c[k]; }
                if !equal_color(center, c) {
                    count += weight;
                    for k in 0..4 { different[k] += c[k]; }
                }
            }
        }
        if count == 0. || count / total < neighbor_threshold || equal_color(center, sum.map(|v| v / total)) {
            center
        } else {
            super::pixels::lerp4(center, different.map(|v| v / count), a[1].pixel(shape, x, y)[0])
        }
    })))
}

fn pixelate<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    use rayon::prelude::*;
    let Some(shape) = a[0].shape() else { return Ok(a[0].clone()) };
    let size = (a[1].scalar("Size")? as usize).clamp(1, shape.w.max(shape.h));
    if size == 1 { return Ok(a[0].clone()); }
    let source = a[0].realized();
    let (_, input) = source.plane().expect("realized input");
    let mut output = vec![[0.; 4]; shape.len()];
    let w = shape.w;
    let edge = shape.h % size * w;
    let process = |src: &[Pixel], dst: &mut [Pixel]| {
        let rows = src.len() / w;
        for x in (0..w).step_by(size) {
            let end = x.saturating_add(size).min(w);
            let mut sum = [0.; 4];
            for row in src.chunks_exact(w).rev() {
                for &p in &row[x..end] { accum(&mut sum, p, 1.); }
            }
            let mean = sum.map(|c| c / ((end - x) * rows) as f32);
            for row in dst.chunks_exact_mut(w) { row[x..end].fill(mean); }
        }
    };
    if edge != 0 { process(&input[..edge], &mut output[..edge]); }
    let row_block = size.min(shape.h) * w;
    if shape.len() >= 65_536 {
        input[edge..].par_chunks(row_block).zip(output[edge..].par_chunks_mut(row_block))
            .for_each(|(src, dst)| process(src, dst));
    } else {
        input[edge..].chunks(row_block).zip(output[edge..].chunks_mut(row_block))
            .for_each(|(src, dst)| process(src, dst));
    }
    Ok(Data::owned(shape, output))
}

fn normalize<'a>(image: &Data<'a>) -> Data<'a> {
    let image = image.realized();
    let Some((_, pixels)) = image.plane() else { return image; };
    let (lo, hi) = pixels.iter().map(|p| p[0]).filter(|v| (-10_000. ..=10_000.).contains(v))
        .fold((10_000f32, -10_000f32), |(lo, hi), v| (lo.min(v), hi.max(v)));
    let scale = if lo == hi { 0. } else { (hi - lo).recip() };
    image.map(|p| scalar(((p[0] - lo) * scale).clamp(0., 1.)))
}

fn filter<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let Some(shape) = a[0].shape() else { return Ok(a[0].clone()); };
    let translation = a[0].translation();
    let input = a[0].realize_in_domain(shape, translation);
    let factor_at = a[1].typed_sampler_in_domain(shape, translation, false);
    let (_, p) = input.plane().expect("realized filter input");
    let (k, edge) = match a[2].scalar("Type")? as i32 {
        0 => ([[1., 2., 1.], [2., 4., 2.], [1., 2., 1.]].map(|r| r.map(|x| x / 16.)), false),
        1 => ([[-1., -1., -1.], [-1., 9., -1.], [-1., -1., -1.]], false),
        2 => ([[-0.125; 3], [-0.125, 1., -0.125], [-0.125; 3]], true),
        3 => ([[1., 0., -1.], [2., 0., -2.], [1., 0., -1.]], true),
        4 => ([[1., 0., -1.]; 3], true),
        5 => ([[5., -3., -2.]; 3], true),
        6 => ([[1., 2., 1.], [0., 1., 0.], [-1., -2., -1.]], false),
        7 => ([[0., -1., 0.], [-1., 5., -1.], [0., -1., 0.]], false),
        _ => return Err("unknown Filter Type".into()),
    };
    Ok(Data::owned(shape, frame_pixels(shape, |x, y| {
        let f = factor_at(x, y)[0];
        let original = p[y * shape.w + x];
        let mut horizontal = [0.; 4];
        let mut vertical = [0.; 4];
        for (j, row) in k.iter().enumerate() {
            for (i, &weight) in row.iter().enumerate() {
                let u = (x + i).saturating_sub(1).min(shape.w - 1);
                let v = (y + 1).saturating_sub(j).min(shape.h - 1);
                let sample = p[v * shape.w + u];
                accum(&mut horizontal, sample, weight);
                if edge {
                    accum(&mut vertical, sample, k[i][j]);
                }
            }
        }
        if edge {
            let mut result = original;
            for i in 0..3 {
                result[i] = lerp(original[i], horizontal[i].hypot(vertical[i]), f);
            }
            result
        } else {
            super::pixels::lerp4(original, horizontal, f).map(|v| v.max(0.))
        }
    })).on_domain(shape, a[0].realized_domain()))
}

fn sampling_args(a: &[Data<'_>]) -> Result<(i32, [i32; 2]), String> {
    let interpolation = a[0].scalar("Interpolation")? as i32;
    let extension = [a[1].scalar("Extension X")? as i32, a[2].scalar("Extension Y")? as i32];
    if !(0..=3).contains(&interpolation) || extension.iter().any(|e| !(0..=2).contains(e)) {
        return Err("unsupported interpolation or extension".into());
    }
    Ok((interpolation, extension))
}

fn raster_jacobian(x: usize, y: usize, coordinate: impl Fn(usize, usize) -> DVec2) -> (DVec2, DVec2) {
    let left = x & !1;
    let bottom = y & !1;
    let dx = coordinate(left + 1, y) - coordinate(left, y);
    let dy = coordinate(x, bottom + 1) - coordinate(x, bottom);
    (dx, dy)
}

fn map_uv<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let (interp, extension) = sampling_args(&a[2..])?;
    let image = a[0].realized();
    if interp == 3
        && let (Some(size), Some((source, pixels))) = (a[1].shape(), image.plane())
    {
        let uv = |x: usize, y: usize| a[1].pixel(size, x.min(size.w - 1), size.h - 1 - y.min(size.h - 1));
        let coordinate = |x, y| {
            let [u, v, ..] = uv(x, y);
            DVec2::new(u.into(), v.into())
        };
        return Ok(Data::owned(size, frame_pixels(size, |x, row| {
            let y = size.h - 1 - row;
            let [u, v, alpha, _] = uv(x, y);
            let (dx, dy) = raster_jacobian(x, y, coordinate);
            super::tracking::sample_projective_extended(pixels, source, DVec2::new(u.into(), v.into()), dx, dy, [0; 2])
                .map(|v| v * alpha)
        })));
    }
    let sample_uv = |uv: Pixel| {
        let p = match &image {
            Data::Constant(p) => *p,
            _ => {
                let (s, pixels) = image.plane().unwrap();
                sample(pixels, s, uv[0] * s.w as f32 - 0.5, (1. - uv[1]) * s.h as f32 - 0.5, interp, extension)
            }
        };
        p.map(|v| v * uv[2])
    };
    Ok(a[1].clone().map(sample_uv))
}

fn displace<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let (interp, extension) = sampling_args(&a[4..])?;
    let Some(s) = a[0].shape() else { return Ok(a[0].clone()); };
    let translation = a[0].translation();
    let domain = a[0].realized_domain();
    let [vector_at, x_scale_at, y_scale_at] = std::array::from_fn(|i| a[i + 1].typed_sampler_in_domain(s, translation, false));
    let offset = |x, y| {
        let v = vector_at(x, y);
        [v[0] * x_scale_at(x, y)[0], v[1] * y_scale_at(x, y)[0]]
    };
    if a[1..4].iter().all(|d| d.shape().is_none()) {
        let [x, y] = offset(0, 0);
        return Ok(a[0].transformed(s, Sampling {
            forward: [[1., 0., x], [0., 1., y]],
            inverse: [[1., 0., -x], [0., 1., -y]],
            interpolation: interp, extension, gpu_filter: None,
        }));
    }
    let input = a[0].realize_in_domain(s, translation);
    let (_, pixels) = input.plane().expect("realized displacement input");
    if interp == 3 {
        let dim = DVec2::new(s.w as f64, s.h as f64);
        let coordinate = |x: usize, y: usize| {
            let [u, v] = offset(x.min(s.w - 1), s.h - 1 - y.min(s.h - 1));
            (DVec2::new(x as f64 - f64::from(u), y as f64 - f64::from(v)) + 0.5) / dim
        };
        return Ok(Data::owned(s, frame_pixels(s, |x, row| {
            let y = s.h - 1 - row;
            let (dx, dy) = raster_jacobian(x, y, coordinate);
            super::tracking::sample_projective_extended(pixels, s, coordinate(x, y), dx, dy, [0; 2])
        })).on_domain(s, domain));
    }
    Ok(Data::owned(s, frame_pixels(s, |x, y| {
        let [u, v] = offset(x, y);
        sample(pixels, s, x as f32 - u, y as f32 + v, interp, extension)
    })).on_domain(s, domain))
}

fn split<'a>(a: &[Data<'a>], frame: Shape) -> Result<Data<'a>, String> {
    let s = a[0].shape().or_else(|| a[1].shape()).unwrap_or(frame);
    let [u, v, ..] = a[2].constant("Position")?;
    let (sin, cos) = a[3].scalar("Rotation")?.sin_cos();
    Ok(Data::owned(s, frame_pixels(s, |x, y| {
        let dot = -sin * (u * s.w as f32 - x as f32)
            + cos * (v * s.h as f32 - (s.h - 1 - y) as f32);
        a[usize::from(dot > 0.)].pixel(s, x, y)
    })))
}

fn z_combine<'a>(a: &[Data<'a>], depth: bool) -> Result<Data<'a>, String> {
    let alpha = a[4].scalar("Use Alpha")? != 0.;
    let s = a[..4].iter().find_map(Data::shape);
    let mask = |z, w| f32::from(z < w);
    let mix = |front: Pixel, back: Pixel, alpha_out| {
        let mut color = if alpha { super::pixels::lerp4(back, front, front[3]) } else { front };
        if alpha { color[3] = alpha_out; }
        color
    };
    let Some(s) = s else {
        let get = |i: usize| a[i].constant("input").unwrap();
        let (first, z, second, w) = (get(0), get(1)[0], get(2), get(3)[0]);
        let t = mask(z, w) * if alpha { first[3] } else { 1. };
        let result = if depth { scalar(lerp(w, z, t)) } else {
            let mut color = super::pixels::lerp4(second, first, t);
            if alpha { color[3] = first[3].max(second[3]); }
            color
        };
        return Ok(Data::Constant(result));
    };
    if depth {
        return Ok(Data::owned(s, frame_pixels(s, |x, y| scalar(
            a[1].pixel(s, x, y)[0].min(a[3].pixel(s, x, y)[0]),
        ))));
    }
    let edges = if a[5].scalar("Anti-Alias")? != 0. {
        let mask = Data::owned(s, frame_pixels(s, |x, y| scalar(mask(
            a[1].pixel(s, x, y)[0], a[3].pixel(s, x, y)[0],
        ))));
        Some(super::smaa::apply(mask, [1., 0., 0.], 0.1, 2., 0.25))
    } else { None };
    Ok(Data::owned(s, frame_pixels(s, |x, y| {
        let first = a[0].pixel(s, x, y);
        let second = a[2].pixel(s, x, y);
        let t = edges.as_ref().map_or_else(
            || mask(a[1].pixel(s, x, y)[0], a[3].pixel(s, x, y)[0]),
            |edges| edges.pixel(s, x, y)[0],
        );
        let (front, back) = if t == 0. { (second, first) } else if t == 1. { (first, second) } else {
            (super::pixels::lerp4(second, first, t), super::pixels::lerp4(first, second, t))
        };
        mix(front, back, first[3].max(second[3]))
    })))
}

fn levels<'a>(a: &[Data<'a>], statistic: usize) -> Result<Data<'a>, String> {
    let channel = a[1].scalar("Channel")? as i32;
    let select = |rgb: [f64; 3]| match channel {
        2..=4 => rgb[(channel - 2) as usize],
        _ => 0.2126 * rgb[0] + 0.7152 * rgb[1] + 0.0722 * rgb[2],
    };
    let input = a[0].realized();
    let Some((s, pixels)) = input.plane() else {
        let p = input.constant("Image")?;
        return Ok(Data::Constant(scalar(if statistic == 1 { 0. } else {
            select([p[0] as f64, p[1] as f64, p[2] as f64]) as f32
        })));
    };
    let value = std::array::from_fn(|i| {
        let vals = || pixels.iter().map(|p| p[i] as f64);
        match statistic {
            2 => vals().fold(f64::INFINITY, f64::min),
            3 => vals().fold(f64::NEG_INFINITY, f64::max),
            _ => {
                let size = s.len() as f64;
                let mean = vals().sum::<f64>() / size;
                if statistic == 0 { mean } else {
                    (vals().map(|v| (v - mean).powi(2)).sum::<f64>() / size).sqrt()
                }
            }
        }
    });
    Ok(Data::Constant(scalar(select(value) as f32)))
}

fn tone_map<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let input = a[0].realized();
    let Some((s, pixels)) = input.plane() else { return Ok(input); };
    let mode = a[1].scalar("Type")? as i32;
    let light = |p: Pixel| 0.2126 * p[0] + 0.7152 * p[1] + 0.0722 * p[2];
    let safe_divide = |x, y| if y == 0. { 0. } else { x / y };
    let mut sum_log = 0.0f64;
    let (mut min, mut max) = (f32::INFINITY, f32::NEG_INFINITY);
    let mut sum = [0.0f64; 3];
    for &p in pixels {
        let l = light(p).max(1e-5);
        sum_log += f64::from(l.ln());
        if mode == 1 {
            min = min.min(l);
            max = max.max(l);
            for i in 0..3 { sum[i] += f64::from(p[i]); }
        }
    }
    let log_mean = (sum_log / s.len() as f64) as f32;
    match mode {
        0 => {
            let scale = safe_divide(a[2].scalar("Key")?.max(0.), log_mean.exp());
            let balance = a[3].scalar("Balance")?.max(0.);
            let gamma = safe_divide(1., a[4].scalar("Gamma")?.max(0.));
            Ok(input.map(|p| super::pixels::rgb_map(p, |c| {
                let scaled = c * scale;
                let value = safe_divide(scaled, balance + scaled);
                if gamma == 0. { value } else { value.max(0.).powf(gamma) }
            })))
        }
        1 => {
            let intensity = (-a[5].scalar("Intensity")?).exp();
            let contrast = a[6].scalar("Contrast")?.max(0.);
            let contrast = if contrast > 0. { contrast } else if max == min { 1. } else {
                0.3 + 0.7 * ((max.ln() - log_mean) / (max.ln() - min.ln())).max(0.).powf(1.4)
            };
            let la = a[7].scalar("Light Adaptation")?.clamp(0., 1.);
            let ca = a[8].scalar("Chromatic Adaptation")?.clamp(0., 1.);
            let [r, g, b] = sum.map(|x| (x / s.len() as f64) as f32);
            let mean = light([r, g, b, 1.]);
            let global = [r, g, b].map(|v| lerp(mean, v, ca));
            Ok(input.map(|mut p| {
                let l = light(p);
                for i in 0..3 {
                    let adapt = lerp(global[i], lerp(l, p[i], ca), la);
                    p[i] = safe_divide(p[i], p[i] + (intensity * adapt).powf(contrast));
                }
                p
            }))
        }
        _ => Err(format!("unsupported Tone Map type {mode}")),
    }
}

fn bilateral_blur<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let r = a[2].scalar("Size")?.max(0.) as usize;
    let threshold = a[3].scalar("Threshold")?.max(0.) * 3.;
    let Some(s) = a[0].shape().filter(|_| r != 0 && a[1].shape().is_some()) else {
        return Ok(a[0].clone());
    };
    let r = r.min(s.w.max(s.h)) as i64;
    Ok(Data::owned(s, frame_pixels(s, |x, y| {
        let center = a[1].pixel(s, x, y);
        let mut sum = [0.; 4];
        let mut n = 0usize;
        for dy in -r..=r {
            let v = (y as i64 + dy).clamp(0, s.h as i64 - 1) as usize;
            for dx in -r..=r {
                let u = (x as i64 + dx).clamp(0, s.w as i64 - 1) as usize;
                let d = a[1].pixel(s, u, v);
                let dist = (d[0] - center[0]).abs() + (d[1] - center[1]).abs() + (d[2] - center[2]).abs();
                if dist < threshold {
                    accum(&mut sum, a[0].pixel(s, u, v), 1.);
                    n += 1;
                }
            }
        }
        if n == 0 { [0., 0., 0., 1.] } else { sum.map(|c| c / n as f32) }
    })))
}

fn directional_blur<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let input = a[0].realized();
    let Some((s, pixels)) = input.plane() else { return Ok(input); };
    let [x, y, ..] = a[2].constant("Center")?;
    let rotation = a[3].scalar("Rotation")?;
    let scale = a[4].scalar("Scale")?.max(1e-5);
    let amount = a[5].scalar("Translation Amount")?.clamp(-1., 1.);
    let direction = a[6].scalar("Translation Direction")?;
    if rotation == 0. && scale == 1. && amount == 0. { return Ok(input); }
    let diag = (s.w as f32).hypot(s.h as f32);
    let iters = (1usize << (a[1].scalar("Samples")?.clamp(1., 29.) as usize)).min(diag.ceil() as usize);
    let (cx, cy) = (x.clamp(0., 1.) * s.w as f32, y.clamp(0., 1.) * s.h as f32);
    let (ts, tc) = direction.sin_cos();
    let (rs, rc) = (rotation / iters as f32).sin_cos();
    let step = amount * diag / iters as f32;
    let (step_x, step_y, step_scale) = (step * tc, -step * ts, (scale - 1.) / iters as f32);
    let (mut current, mut sin, mut cos, mut tx, mut ty) = (1f32, 0f32, 1f32, 0f32, 0f32);
    let transforms: Vec<_> = (0..=iters).map(|_| {
        let transform = (current.recip(), sin, cos, tx, ty);
        current += step_scale;
        tx += step_x;
        ty += step_y;
        (sin, cos) = (sin * rc + cos * rs, cos * rc - sin * rs);
        transform
    }).collect();
    let p = frame_pixels(s, |x, y| {
        let [u, v] = [x as f32 + 0.5 - cx, s.h as f32 - y as f32 - 0.5 - cy];
        let mut sum = [0.; 4];
        for &(scale, sin, cos, tx, ty) in &transforms {
            let dx = u * scale + tx;
            let dy = v * scale + ty;
            accum(&mut sum, sample(pixels, s,
                cx + dx * cos + dy * sin - 0.5,
                s.h as f32 - (cy - dx * sin + dy * cos) - 0.5,
                1, [0; 2]), 1.);
        }
        sum.map(|v| v / transforms.len() as f32)
    });
    Ok(Data::owned(s, p))
}

fn bokeh_image<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let sides = a[0].scalar("Flaps")?.clamp(3., 24.) as i32;
    let rotation = a[1].scalar("Angle")?;
    let roundness = a[2].scalar("Roundness")?.clamp(0., 1.);
    let hole = a[3].scalar("Catadioptric Size")?.clamp(0., 1.);
    let shift = a[4].scalar("Color Shift")?.clamp(-1., 1.);
    Ok(bokeh_kernel(Shape { w: 512, h: 512 }, sides, rotation, roundness, hole, shift))
}

fn bokeh_kernel(s: Shape, sides: i32, rotation: f32, roundness: f32, hole: f32, shift: f32) -> Data<'static> {
    let exterior = std::f32::consts::TAU / sides as f32;
    let rotation = rotation - std::f32::consts::FRAC_PI_2 + exterior;
    let radius = s.w as f32 / 2.;
    Data::owned(s, frame_pixels(s, |x, y| {
        let p = glam::Vec2::new(x as f32 + 0.5 - radius, radius - y as f32 - 0.5);
        let length = p.length();
        let vertex = (p.y.atan2(p.x) + rotation).rem_euclid(std::f32::consts::TAU) / exterior;
        let ray = |i: f32| {
            let (sin, cos) = (i * exterior - rotation).sin_cos();
            glam::Vec2::new(cos, sin)
        };
        let first = ray(vertex.floor());
        let diff = ray(vertex.floor() + 1.) - first;
        let weight = |r: f32| {
            if r == 0. { return 0.; }
            let distance = (first * r + diff * ((p - first * r).dot(diff) / diff.length_squared())).length();
            let outer = lerp(distance, r, roundness);
            let coverage = (outer - length).clamp(0., 1.);
            if hole == 0. { coverage } else { coverage.min((length - hole * outer).clamp(0., 1.)) }
        };
        let min = weight(radius * (1. - shift.abs()));
        let mid = weight(radius * (1. - shift.abs() * 0.5));
        let max = weight(radius);
        let (r, b) = if shift < 0. { (max, min) } else { (min, max) };
        [r, mid, b, (r + mid + b) / 3.]
    }))
}

fn defocus<'a>(a: &[Data<'a>], p: Defocus) -> Result<Data<'a>, String> {
    let Some(s) = a[0].shape().filter(|_| p.max >= 1.) else { return Ok(a[0].clone()); };
    let focal = p.focal.max(1e-6);
    let fstop = p.fstop.max(1e-3);
    let distance = p.distance.max(1e-5);
    let ppm = if p.sensor_fit == 2 || (p.sensor_fit == 0 && s.w < s.h) {
        s.h as f32 / p.sensor[1].max(1e-6)
    } else {
        s.w as f32 / p.sensor[0].max(1e-6)
    };
    let vp = focal * distance / (distance - focal);
    let limit = if p.depth { ((vp / (fstop * focal) - focal / fstop).abs() * ppm * 0.5).min(p.max) }
        else { p.max };
    let max_radius = limit.ceil().min(s.w.max(s.h) as f32);
    if max_radius < 1. { return Ok(a[0].clone()); }
    let radii = a[1].clone().map(|z| {
        let r = if p.depth {
            // Equivalent stable form of the thin-lens circle of confusion.
            ((1. - vp * (z[0] - focal) / (focal * z[0])) * (focal / fstop)).abs() * ppm * 0.5
        } else { z[0] * p.scale };
        scalar(r.max(0.).min(p.max))
    });
    let radii = if p.depth && radii.shape().is_some() {
        dilate(&[radii, Data::Constant(scalar(-limit.round())), Data::Constant(scalar(0.)),
            Data::Constant(scalar(0.)), Data::Constant(scalar(0.))], false)?
    } else { radii };
    let side = max_radius as u32 * 2 + 1;
    let kernel = bokeh_kernel(
        Shape::new(side, side).map_err(|e| e.to_string())?,
        p.blades.clamp(3, 24), p.rotation, f32::from(p.blades == 0), 0., 0.,
    );
    bokeh_blur(&[
        a[0].clone(), kernel, radii, Data::Constant(scalar(1.)), Data::Constant(scalar(0.)),
    ], true, Some(max_radius))
}

fn bokeh_blur<'a>(a: &[Data<'a>], defocus: bool, limit: Option<f32>) -> Result<Data<'a>, String> {
    let Some(src) = a[0].shape() else { return Ok(a[0].clone()); };
    let variable = a[2].shape().is_some();
    let fixed = if variable { 0 } else { a[2].scalar("Size")?.max(0.) as usize };
    if (!variable && fixed == 0) || matches!(a[3], Data::Constant(p) if p[0] == 0.) {
        return Ok(a[0].clone());
    }
    let extend = !variable && a[4].scalar("Extend Bounds")? != 0.;
    let pad = if extend { fixed } else { 0 };
    let s = Shape::new(
        u32::try_from(src.w.saturating_add(pad.saturating_mul(2))).map_err(|_| "Bokeh Blur width overflow")?,
        u32::try_from(src.h.saturating_add(pad.saturating_mul(2))).map_err(|_| "Bokeh Blur height overflow")?,
    ).map_err(|e| e.to_string())?;
    let weights = a[1].realized();
    let source = a[0].realized();
    let (_, pixels) = source.plane().unwrap();
    let extension = if extend { [0; 2] } else { [1; 2] };
    let max_radius = limit.unwrap_or(s.w.max(s.h) as f32);
    Ok(Data::owned(s, frame_pixels(s, |x, y| {
        let (x, y) = (x as i64 - pad as i64, y as i64 - pad as i64);
        let coords = |x: i64, y: i64| (x.clamp(0, src.w as i64 - 1) as usize, y.clamp(0, src.h as i64 - 1) as usize);
        let (cx, cy) = coords(x, y);
        let radius_at = |x, y| a[2].pixel(src, x, y)[0].max(0.);
        let center = if variable { radius_at(cx, cy) } else { fixed.min(max_radius as usize) as f32 };
        if a[3].pixel(src, cx, cy)[0] == 0. || center < 1. {
            return sample(pixels, src, x as f32, y as f32, 0, extension);
        }
        let r = center.min(max_radius) as i64;
        let mut out = [0.; 4];
        let mut sum = [0.; 4];
        for dy in -r..=r {
            for dx in -r..=r {
                let radius = if variable {
                    let (u, v) = coords(x + dx, y + dy);
                    center.min(radius_at(u, v))
                } else { center };
                if dx.abs().max(dy.abs()) as f32 > radius { continue; }
                let weight = if variable && !defocus && dx == 0 && dy == 0 {
                    [1.; 4]
                } else if let Some((ws, p)) = weights.plane() {
                    let d = radius * 2. + 1.;
                    sample(p, ws,
                        (0.5 - dx as f32 / d) * ws.w as f32 - 0.5,
                        (0.5 - dy as f32 / d) * ws.h as f32 - 0.5, 1, [1; 2])
                } else { weights.constant("Bokeh").unwrap() };
                let p = sample(pixels, src, (x + dx) as f32, (y + dy) as f32, 0, extension);
                for i in 0..4 {
                    out[i] += p[i] * weight[i];
                    sum[i] += weight[i];
                }
            }
        }
        std::array::from_fn(|i| if sum[i] == 0. { 0. } else { out[i] / sum[i] })
    })))
}

fn dilate<'a>(a: &[Data<'a>], gpu: bool) -> Result<Data<'a>, String> {
    let Some(shape) = a[0].shape() else { return Ok(a[0].clone()); };
    let signed = a[1].scalar("Size")? as i32;
    let mode = a[2].scalar("Type")? as i32;
    if signed == 0 && mode != 1 {
        return Ok(a[0].clone());
    }
    let radius = (signed.unsigned_abs() as usize).min(shape.w.max(shape.h));
    let extrema = if signed >= 0 { f32::max } else { f32::min };
    let get = |x, y| a[0].pixel(shape, x, y)[0];
    if mode == 0 {
        let rows = frame_pixels(shape, |x, y| {
            scalar((x.saturating_sub(radius)..=(x + radius).min(shape.w - 1))
                .map(|u| get(u, y)).fold(get(x, y), extrema))
        });
        return Ok(Data::owned(shape, frame_pixels(shape, |x, y| {
            scalar((y.saturating_sub(radius)..=(y + radius).min(shape.h - 1))
                .map(|v| rows[v * shape.w + x][0]).fold(get(x, y), extrema))
        })));
    }
    if !(1..=3).contains(&mode) {
        return Err("unknown Dilate/Erode Type".into());
    }
    if mode == 3 {
        let falloff = a[4].scalar("Falloff")? as i32;
        return Ok(feather_matte(&a[0], shape, signed, falloff));
    }
    let falloff_size = a[3].scalar("Falloff Size")?.max(0.);
    let inside = (mode == 1).then(|| distance_field(shape, |x, y| get(x, y) > 0.5));
    let outside = (mode == 1).then(|| distance_field(shape, |x, y| get(x, y) <= 0.5));
    Ok(Data::owned(shape, frame_pixels(shape, |x, y| {
        let value = get(x, y);
        let r = radius as f32;
        let ix = y * shape.w + x;
        scalar(match mode {
            1 => {
                let delta = outside.as_ref().unwrap()[ix] - inside.as_ref().unwrap()[ix] + signed as f32;
                if falloff_size > 0. { (0.5 + delta / (2. * falloff_size)).clamp(0., 1.) }
                else { f32::from(delta > 0.) }
            }
            2 if gpu => {
                // Blender's GPU distance shader uses the *vertical* upper
                // bound on both loops, then clamps reads to the texture edge.
                let r = radius as isize;
                let end = (y + 1).min(radius + 1) as isize;
                let mut best = value;
                for dy in -((shape.h - 1 - y).min(radius) as isize)..end {
                    let v = y.saturating_add_signed(-dy);
                    for dx in -(x.min(radius) as isize)..end {
                        if dx * dx + dy * dy <= r * r {
                            let u = x.saturating_add_signed(dx).min(shape.w - 1);
                            best = extrema(best, get(u, v));
                        }
                    }
                }
                best
            }
            2 => {
                let mut best = value;
                for v in y.saturating_sub(radius)..=(y + radius).min(shape.h - 1) {
                    let dy = y.abs_diff(v) as f32;
                    let dx = (r * r - dy * dy).max(0.).sqrt() as usize;
                    for u in x.saturating_sub(dx)..=(x + dx).min(shape.w - 1) {
                        best = extrema(best, get(u, v));
                    }
                }
                best
            }
            _ => unreachable!(),
        })
    })))
}

fn feather_matte<'a>(input: &Data<'a>, shape: Shape, distance: i32, falloff: i32) -> Data<'a> {
    let r = distance.unsigned_abs() as usize;
    let mut weights: Vec<_> = (0..=r).map(|i| {
        let x = i as f32 / r as f32;
        let t = 1. - x;
        let falloff = match falloff {
            0 => t * t * (3. - 2. * t),
            1 => (t * (2. - t)).sqrt(),
            2 => t.sqrt(),
            3 => t * t,
            7 => t * (2. - t),
            _ => t,
        };
        (filter_weight(5, x), falloff)
    }).collect();
    let sum = weights[0].0 + 2. * weights[1..].iter().map(|p| p.0).sum::<f32>();
    weights.iter_mut().for_each(|v| v.0 /= sum);
    let invert = |p| if distance < 0 { 1. - p } else { p };
    let pass = |sample: &dyn Fn(isize) -> f32, signs: [isize; 2]| {
        let center = invert(sample(0));
        let mut mean = center * weights[0].0;
        let mut best = center;
        let mut mix = 1.;
        for (i, &(w, f)) in weights.iter().enumerate().skip(1) {
            for sign in signs {
                let value = invert(sample(sign * i as isize));
                mean += value * w;
                if value * f > best { (best, mix) = (value * f, f); }
            }
        }
        invert(lerp(mean, best, mix))
    };
    let mid = super::pixels::raster(shape, |x, y| {
        pass(&|d| input.pixel(shape, x.saturating_add_signed(d).min(shape.w - 1), y)[0], [-1, 1])
    });
    Data::owned(shape, frame_pixels(shape, |x, y| {
        scalar(pass(&|d| mid[y.saturating_add_signed(d).min(shape.h - 1) * shape.w + x], [1, -1]))
    }))
}

fn distance_field(s: Shape, feature: impl Fn(usize, usize) -> bool) -> Vec<f32> {
    // Two separable lower envelopes of parabolas produce the exact Euclidean distance.
    fn transform(input: &[f32], output: &mut [f32], locations: &mut [usize], edges: &mut [f32]) {
        let mut count = 0;
        for (q, &height) in input.iter().enumerate().filter(|(_, h)| h.is_finite()) {
            let mut edge = f32::NEG_INFINITY;
            while count > 0 {
                let p = locations[count - 1];
                edge = (height - input[p]) / (2. * (q - p) as f32) + (p + q) as f32 * 0.5;
                if edge > edges[count - 1] { break; }
                count -= 1;
            }
            locations[count] = q;
            edges[count] = if count == 0 { f32::NEG_INFINITY } else { edge };
            count += 1;
        }
        if count == 0 {
            output.fill(f32::INFINITY);
            return;
        }
        let mut i = 0;
        for (q, out) in output.iter_mut().enumerate() {
            while i + 1 < count && edges[i + 1] < q as f32 { i += 1; }
            let p = locations[i];
            *out = input[p] + (p.abs_diff(q) as f32).powi(2);
        }
    }
    let mut row_distance = vec![0.; s.len()];
    let mut field = vec![0.; s.len()];
    let max = s.w.max(s.h);
    let mut input = vec![0.; max];
    let mut output = vec![0.; s.h];
    let mut locations = vec![0; max];
    let mut edges = vec![0.; max];
    for (y, row) in row_distance.chunks_exact_mut(s.w).enumerate() {
        for (x, pixel) in input[..s.w].iter_mut().enumerate() {
            *pixel = if feature(x, y) { 0. } else { f32::INFINITY };
        }
        transform(&input[..s.w], row, &mut locations, &mut edges);
    }
    for x in 0..s.w {
        for (y, val) in input[..s.h].iter_mut().enumerate() { *val = row_distance[y * s.w + x]; }
        transform(&input[..s.h], &mut output, &mut locations, &mut edges);
        for (y, &val) in output.iter().enumerate() { field[y * s.w + x] = val.sqrt(); }
    }
    field
}

fn keying<'a>(a: &[Data<'a>], output: KeyOutput, gpu: bool) -> Result<Data<'a>, String> {
    let Some(s) = a[0].shape() else {
        return Ok(if output == KeyOutput::Image { a[0].clone() } else { Data::Constant(scalar(0.)) });
    };
    let number = |i: usize, label| a[i].scalar(label);
    let blur_size = number(2, "Preprocess Blur Size")?.max(0.) / 2.;
    let balance = number(3, "Key Balance")?.clamp(0., 1.);
    let blur_by = |input, r, filter| blur(&[
        input, Data::Constant([r, r, 0., 0.]), Data::Constant(scalar(filter)),
        Data::Constant(scalar(0.)), Data::Constant(scalar(1.)),
    ]);
    let source = if blur_size > 0. {
        let chroma = a[0].clone().map(|p| {
            let [_, cb, cr, _] = super::point::separate(p, 3, 1);
            [cb, cr, 0., 0.]
        });
        let soft = blur_by(chroma, blur_size, 0.)?;
        Data::owned(s, frame_pixels(s, |x, y| {
            let [r, g, b, alpha] = a[0].pixel(s, x, y);
            let [luma, ..] = super::point::rgb_to_ycc_codes([r, g, b], 1);
            let [cb, cr, ..] = soft.pixel(s, x, y);
            let [r, g, b] = super::point::ycc_codes_to_rgb([luma, cb * 255., cr * 255.], 1);
            [r, g, b, alpha]
        }))
    } else { a[0].clone() };
    let indices = |p: Pixel| match (p[0] > p[1], p[0] > p[2], p[1] > p[2]) {
        (true, true, _) => [0, 2, 1],
        (false, _, true) => [1, 2, 0],
        _ => [2, 1, 0],
    };
    let matte = Data::owned(s, frame_pixels(s, |x, y| {
        let p = source.pixel(s, x, y);
        if p.iter().all(|&v| v > 1.) { return scalar(1.); }
        let key = a[1].pixel(s, x, y);
        let [i, j, k] = indices(key);
        let saturation = |p: Pixel| {
            let average = lerp(p[j], p[k], balance);
            (p[i] - average) * (1. - average).abs()
        };
        let x = saturation(p);
        let k = saturation(key);
        scalar(if x < 0. { 1. } else if x >= k { 0. } else { (1. - x / k).clamp(0., 1.) })
    }));
    let black = number(4, "Black Level")?.clamp(0., 1.);
    let white = number(5, "White Level")?.clamp(0., 1.);
    let tolerance = number(7, "Edge Tolerance")?.clamp(0., 1.);
    let radius = number(6, "Edge Search Size")?.clamp(0., 100.) as i64;
    let edge = |x: usize, y: usize, value: f32| {
        if output != KeyOutput::Edges && (black == 0. && white == 1. || black == white) { return false; }
        let mut similar = 0;
        for j in -radius..=radius {
            for i in -radius..=radius {
                let xx = (x as i64 + i).clamp(0, s.w as i64 - 1) as usize;
                let yy = (y as i64 + j).clamp(0, s.h as i64 - 1) as usize;
                similar += i64::from((value - matte.pixel(s, xx, yy)[0]).abs() < tolerance);
            }
        }
        10 * similar < 9 * (2 * radius + 1).pow(2)
    };
    let mut mask = Data::owned(s, frame_pixels(s, |x, y| {
        let value = matte.pixel(s, x, y)[0];
        let edge = edge(x, y, value);
        if output == KeyOutput::Edges { return scalar(f32::from(edge)); }
        let value = if edge || white == black { value } else { ((value - black) / (white - black)).clamp(0., 1.) };
        scalar(value.min(1. - a[8].pixel(s, x, y)[0]).max(a[9].pixel(s, x, y)[0]))
    }));
    if output == KeyOutput::Edges { return Ok(mask); }
    let post_blur = number(10, "Postprocess Blur Size")?.max(0.) / 2.;
    if post_blur > 0. { mask = blur_by(mask, post_blur, 0.)?; }
    let distance = number(11, "Postprocess Dilate Size")?;
    if distance != 0. {
        mask = dilate(&[mask, Data::Constant(scalar(distance)), Data::Constant(scalar(2.)),
            Data::Constant(scalar(0.)), Data::Constant(scalar(0.))], gpu)?;
    }
    let feather = number(12, "Postprocess Feather Size")?;
    if feather != 0. {
        let falloff = number(13, "Feather Falloff")?;
        mask = dilate(&[mask, Data::Constant(scalar(feather)), Data::Constant(scalar(3.)),
            Data::Constant(scalar(0.)), Data::Constant(scalar(falloff))], gpu)?;
    }
    if output == KeyOutput::Matte { return Ok(mask); }
    let factor = number(14, "Despill Strength")?.max(0.);
    let balance = number(15, "Despill Balance")?.clamp(0., 1.);
    Ok(Data::owned(s, frame_pixels(s, |x, y| {
        let mut p = a[0].pixel(s, x, y).map(|c| c * mask.pixel(s, x, y)[0]);
        let [i, j, k] = indices(a[1].pixel(s, x, y));
        p[i] -= ((p[i] - lerp(p[j], p[k], balance)) * factor).max(0.);
        p
    })))
}

fn blur<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let Some(shape) = a[0].shape() else { return Ok(a[0].clone()); };
    let translation = a[0].translation();
    let domain = a[0].realized_domain();
    let radius_at = a[1].typed_sampler_in_domain(shape, translation, false);
    let filter = a[2].scalar("Type")? as i32;
    if !(0..=7).contains(&filter) {
        return Err(format!("unsupported Blur Type {filter}"));
    }
    let extend = a[3].scalar("Extend Bounds")? != 0.;
    let separable = a[4].scalar("Separable")? != 0. || filter >= 5;
    let size = a[1].constant("Size").ok();
    let r = if let Some([x, y, ..]) = size {
        [x.max(0.), y.max(0.)]
    } else {
        (0..shape.h).fold([0f32; 2], |r, y| {
            (0..shape.w).fold(r, |r, x| {
                let [a, b, ..] = radius_at(x, y);
                [r[0].max(a), r[1].max(b)]
            })
        })
    };
    if r == [0.; 2] {
        return Ok(a[0].clone());
    }
    if r.iter().any(|&r| !r.is_finite() || r > 2048.) {
        return Err("blur radius exceeds 2048 pixels".into());
    }
    let input = a[0].realize_in_domain(shape, translation);
    let (_, p) = input.plane().expect("realized Blur input");
    if filter == 7 && size.is_some() && r.into_iter().any(|v| v >= 9.) {
        let result = fast_gaussian(shape, p, r, extend)?;
        let shape = result.shape().expect("Fast Gaussian output");
        return Ok(result.on_domain(shape, domain));
    }
    let filter = if filter == 7 { 5 } else { filter };
    let radius = [r[0].ceil() as i64, r[1].ceil() as i64];
    let pad = if extend { radius } else { [0; 2] };
    let out = Shape::new(
        (shape.w as i64 + 2 * pad[0]) as u32,
        (shape.h as i64 + 2 * pad[1]) as u32,
    )
    .map_err(|e| e.to_string())?;
    let finish = |pixels| Ok(Data::owned(out, pixels).on_domain(out, domain));
    let read = |x: i64, y: i64| {
        let (x, y) = (
            x.clamp(0, out.w as i64 - 1) - pad[0],
            y.clamp(0, out.h as i64 - 1) - pad[1],
        );
        if x < 0 || y < 0 || x >= shape.w as i64 || y >= shape.h as i64 {
            if extend {
                return [0.; 4];
            }
        }
        p[(y.clamp(0, shape.h as i64 - 1) as usize) * shape.w
            + x.clamp(0, shape.w as i64 - 1) as usize]
    };
    if size.is_some() && separable {
        let weights = |r: f32| {
            let mut w: Vec<_> = (0..=r.ceil() as i64)
                .map(|i| filter_weight(filter, if r > 0. { i as f32 / r } else { 0. }))
                .collect();
            let inv = (w[0] + 2. * w[1..].iter().sum::<f32>()).recip();
            w.iter_mut().for_each(|v| *v *= inv);
            w
        };
        let wx = weights(r[0]);
        let wy = weights(r[1]);
        let xpass = |x: usize, y: usize| blur_axis(&wx, |i| read(x as i64 + i, y as i64 + pad[1]));
        if r[1] == 0. {
            return finish(frame_pixels(out, xpass));
        }
        let rows = (wy.len() * 2).max(48);
        if out.h >= rows * 2 && out.len() >= 65_536 {
            return finish(blur_tiles(shape, out, pad[1] as usize, rows, &wy, |scratch, y, span| {
                if extend {
                    scratch.extend(span.map(|x| xpass(x, y)));
                } else {
                    let input = &p[y * shape.w..(y + 1) * shape.w];
                    let first = scratch.len();
                    scratch.extend(input[span.clone()].iter().map(|p| p.map(|v| 0. + v * wx[0])));
                    blur_scanline(input, &mut scratch[first..], span.start, &wx[1..]);
                }
            }));
        }
        let mid = frame_pixels(
            Shape {
                w: out.w,
                h: shape.h,
            },
            xpass,
        );
        return finish(frame_pixels(out, |x, y| {
            blur_axis(&wy, |i| {
                let yy = (y as i64 + i).clamp(0, out.h as i64 - 1) - pad[1];
                if yy < 0 || yy >= shape.h as i64 {
                    [0.; 4]
                } else {
                    mid[yy as usize * out.w + x]
                }
            })
        }));
    }
    let (rw, rh) = (radius[0] as usize + 1, radius[1] as usize + 1);
    let weight_grid: Vec<_> = (0..rh)
        .flat_map(|y| {
            (0..rw).map(move |x| {
                let u = if r[0] > 0. { x as f32 / r[0] } else { 0. };
                let v = if r[1] > 0. { y as f32 / r[1] } else { 0. };
                filter_weight(filter, u.hypot(v))
            })
        })
        .collect();
    let weight = |x: f32, y: f32| {
        let x = x.clamp(0., (rw - 1) as f32);
        let y = y.clamp(0., (rh - 1) as f32);
        let ix = x as usize;
        let iy = y as usize;
        let at = |i, j| weight_grid[j * rw + i];
        lerp(
            lerp(at(ix, iy), at((ix + 1).min(rw - 1), iy), x - ix as f32),
            lerp(
                at(ix, (iy + 1).min(rh - 1)),
                at((ix + 1).min(rw - 1), (iy + 1).min(rh - 1)),
                x - ix as f32,
            ),
            y - iy as f32,
        )
    };
    finish(frame_pixels(out, |x, y| {
        let [sx, sy] = if size.is_some() {
            r
        } else {
            let [u, v, ..] = radius_at(
                (x as i64 - pad[0]).clamp(0, shape.w as i64 - 1) as usize,
                (y as i64 - pad[1]).clamp(0, shape.h as i64 - 1) as usize,
            );
            [u.max(0.), v.max(0.)]
        };
        let (ax, ay) = (sx.ceil() as i64, sy.ceil() as i64);
        let mut p = [0.; 4];
        let mut sum = 0.;
        for j in -ay..=ay {
            for i in -ax..=ax {
                let (u, v) = (i.unsigned_abs() as f32, j.unsigned_abs() as f32);
                let w = if size.is_some() || (u == 0. && v == 0.) {
                    weight(u, v)
                } else {
                    weight(
                        (u + 0.5) / (sx + 1.) * rw as f32 - 0.5,
                        (v + 0.5) / (sy + 1.) * rh as f32 - 0.5,
                    )
                };
                accum(&mut p, read(x as i64 + i, y as i64 + j), w);
                sum += w;
            }
        }
        if sum == 0. { p } else { p.map(|v| v / sum) }
    }))
}

fn fast_gaussian<'a>(shape: Shape, pixels: &[Pixel], radius: [f32; 2], extend: bool) -> Result<Data<'a>, String> {
    use rayon::prelude::*;
    let [px, py] = radius.map(|v| if extend { v.ceil() as usize } else { 0 });
    let out = Shape::new((shape.w + 2 * px) as u32, (shape.h + 2 * py) as u32)
        .map_err(|e| e.to_string())?;
    let axis = |w: usize, h: usize, r: f32, get: &(dyn Fn(usize, usize) -> Pixel + Sync)| {
        let mut output = vec![[0.; 4]; w * h];
        if r < 9. {
            let mut weights: Vec<_> = (0..=r.ceil() as usize).map(|i| {
                filter_weight(5, if r == 0. { 0. } else { i as f32 / r })
            }).collect();
            let scale = (weights[0] + 2. * weights[1..].iter().sum::<f32>()).recip();
            weights.iter_mut().for_each(|w| *w *= scale);
            output.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
                for (x, dest) in row.iter_mut().enumerate() {
                    *dest = blur_axis(&weights, |k| {
                        let x = (x as i64 + k).clamp(0, w as i64 - 1) as usize;
                        get(x, y)
                    });
                }
            });
            return output;
        }
        let s = f64::from(r) / 3.;
        let (a0, a1, c0, c1) = (1.6797292232361107, 3.734829826910358, -0.6802783501806897, -0.2598144889094561);
        let (b0, b1) = ((-1.7831904292414847 / s).exp(), (-1.7228297663338028 / s).exp());
        let (sw0, cw0) = (0.6318113174569493 / s).sin_cos();
        let (sw1, cw1) = (1.996927683248777 / s).sin_cos();
        let n = [
            a0 + c0,
            b1 * (c1 * sw1 - (c0 + 2. * a0) * cw1) + b0 * (a1 * sw0 - (2. * c0 + a0) * cw0),
            2. * b0 * b1 * ((a0 + c0) * cw1 * cw0 - cw1 * a1 * sw0 - cw0 * c1 * sw1)
                + c0 * b0 * b0 + a0 * b1 * b1,
            b1 * b0 * b0 * (c1 * sw1 - cw1 * c0) + b0 * b1 * b1 * (a1 * sw0 - cw0 * a0),
        ];
        let d = [-2. * (b1 * cw1 + b0 * cw0), 4. * cw1 * cw0 * b0 * b1 + b1 * b1 + b0 * b0,
            -2. * (cw0 * b0 * b1 * b1 + cw1 * b1 * b0 * b0), b0 * b0 * b1 * b1];
        let m = [n[1] - d[0] * n[0], n[2] - d[1] * n[0], n[3] - d[2] * n[0], -d[3] * n[0]];
        let c = n.iter().sum::<f64>();
        let a = m.iter().sum::<f64>();
        let normalization = (1. + d.iter().sum::<f64>()) / (c + a);
        output.par_chunks_mut(w).enumerate().for_each(|(y, row)| {
            for reverse in [false, true] {
                let edge = if extend { [0.; 4] } else { get(if reverse { w - 1 } else { 0 }, y) };
                let numerator = if reverse { m } else { n };
                let steady = if reverse { a } else { c } / (c + a);
                let mut xhist = [edge.map(f64::from); 4];
                let mut yhist = [edge.map(|v| f64::from(v) * steady); 4];
                for i in 0..w {
                    let x = if reverse { w - 1 - i } else { i };
                    let pixel = get(x, y).map(f64::from);
                    if !reverse {
                        xhist.rotate_right(1);
                        xhist[0] = pixel;
                    }
                    let value = std::array::from_fn(|c| {
                        (0..4).map(|j| numerator[j] * xhist[j][c] * normalization - d[j] * yhist[j][c]).sum::<f64>()
                    });
                    yhist.rotate_right(1);
                    yhist[0] = value;
                    if reverse {
                        xhist.rotate_right(1);
                        xhist[0] = pixel;
                        for c in 0..4 { row[x][c] += value[c] as f32; }
                    } else {
                        row[x] = value.map(|v| v as f32);
                    }
                }
            }
        });
        output
    };
    let first = axis(out.w, shape.h, radius[0], &|x, y| {
        x.checked_sub(px).filter(|&x| x < shape.w).map_or([0.; 4], |x| pixels[y * shape.w + x])
    });
    if radius[1] == 0. { return Ok(Data::owned(out, first)); }
    let second = axis(out.h, out.w, radius[1], &|y, x| {
        y.checked_sub(py).filter(|&y| y < shape.h).map_or([0.; 4], |y| first[y * out.w + x])
    });
    Ok(Data::owned(out, frame_pixels(out, |x, y| second[x * out.h + y])))
}

fn blur_tiles(
    src: Shape, dst: Shape, padding: usize, rows: usize, weights: &[f32],
    horizontal: impl Fn(&mut Vec<Pixel>, usize, std::ops::Range<usize>) + Sync,
) -> Vec<Pixel> {
    use rayon::prelude::*;
    let halo = weights.len() - 1;
    // The horizontal halo is read from the source, and the vertical halo is
    // computed once per tile. Keep the scratch inside cache even for wide images.
    let cols = (256 * 1024 / ((rows + halo * 2) * std::mem::size_of::<Pixel>()) / 32).max(1) * 32;
    let mut result = Vec::<Pixel>::with_capacity(dst.len());
    result.spare_capacity_mut()[..dst.len()]
        .par_chunks_mut(rows * dst.w)
        .enumerate()
        .for_each_init(Vec::new, |scratch: &mut Vec<Pixel>, (tile, output)| {
            let first = tile * rows;
            let top = first.saturating_sub(halo + padding).min(src.h);
            let bottom = (first + output.len() / dst.w + halo).saturating_sub(padding).min(src.h);
            for x in (0..dst.w).step_by(cols) {
                let span = x..(x + cols).min(dst.w);
                let width = span.len();
                scratch.clear();
                for y in top..bottom {
                    horizontal(scratch, y, span.clone());
                }
                for (row, output) in output.chunks_exact_mut(dst.w).enumerate() {
                    let output = &mut output[span.clone()];
                    let y = (first + row) as i64;
                    let row_start = |dy: i64| {
                        let iy = (y + dy).clamp(0, dst.h as i64 - 1) - padding as i64;
                        (0..src.h as i64).contains(&iy).then(|| (iy as usize - top) * width)
                    };
                    if let Some(at) = row_start(0) {
                        for (out, &value) in output.iter_mut().zip(&scratch[at..at + width]) {
                            out.write(value.map(|v| 0. + v * weights[0]));
                        }
                    } else {
                        for out in output.iter_mut() { out.write([0. + 0. * weights[0]; 4]); }
                    }
                    // The entire destination span was written above.
                    let output = unsafe { std::slice::from_raw_parts_mut(output.as_mut_ptr().cast::<Pixel>(), width) };
                    // Keep the original +tap/-tap accumulation order.
                    for (i, &weight) in weights.iter().enumerate().skip(1) {
                        let plus = row_start(i as i64);
                        let minus = row_start(-(i as i64));
                        match (plus, minus) {
                            (Some(p), Some(m)) => accum_pair(output, &scratch[p..p + width], &scratch[m..m + width], weight),
                            _ => for at in [plus, minus] {
                                if let Some(at) = at {
                                    accum_row(output, &scratch[at..at + width], weight);
                                } else if !weight.is_finite() {
                                    for sample in output.iter_mut() { accum(sample, [0.; 4], weight); }
                                }
                            }
                        }
                    }
                }
            }
        });
    // All scanlines were written by their corresponding destination tile.
    unsafe { result.set_len(dst.len()) };
    result
}

fn accum_row(output: &mut [Pixel], input: &[Pixel], weight: f32) {
    for (out, &sample) in output.as_flattened_mut().iter_mut().zip(input.as_flattened()) {
        *out += sample * weight;
    }
}

fn accum_pair(output: &mut [Pixel], plus: &[Pixel], minus: &[Pixel], weight: f32) {
    #[cfg(target_arch = "x86_64")]
    {
        use std::arch::x86_64::*;
        // One pixel per SSE2 vector, with a single load/store of the accumulator.
        unsafe {
            let weight = _mm_set1_ps(weight);
            for ((out, p), m) in output.iter_mut().zip(plus).zip(minus) {
                let sum = _mm_add_ps(_mm_loadu_ps(out.as_ptr()), _mm_mul_ps(_mm_loadu_ps(p.as_ptr()), weight));
                let sum = _mm_add_ps(sum, _mm_mul_ps(_mm_loadu_ps(m.as_ptr()), weight));
                _mm_storeu_ps(out.as_mut_ptr(), sum);
            }
        }
    }
    #[cfg(not(target_arch = "x86_64"))]
    {
        accum_row(output, plus, weight);
        accum_row(output, minus, weight);
    }
}

fn blur_scanline(input: &[Pixel], output: &mut [Pixel], start: usize, weights: &[f32]) {
    let last = input.len() - 1;
    let end = start + output.len();
    for (i, &weight) in weights.iter().enumerate() {
        let step = (i + 1).min(last);
        let lo = step.clamp(start, end);
        let hi = (input.len() - step).clamp(lo, end);
        let (left, output) = output.split_at_mut(lo - start);
        let (inside, right) = output.split_at_mut(hi - lo);
        let edge = |start: usize, pixels: &mut [Pixel]| {
            for (x, pixel) in (start..).zip(pixels) {
                accum(pixel, input[(x + step).min(last)], weight);
                accum(pixel, input[x.saturating_sub(step)], weight);
            }
        };
        edge(start, left);
        if !inside.is_empty() {
            accum_pair(inside, &input[lo + step..hi + step], &input[lo - step..hi - step], weight);
        }
        edge(hi, right);
    }
}

fn blur_axis(weights: &[f32], sample: impl Fn(i64) -> Pixel) -> Pixel {
    let mut sum = [0.; 4];
    accum(&mut sum, sample(0), weights[0]);
    for (i, &weight) in weights.iter().enumerate().skip(1) {
        accum(&mut sum, sample(i as i64), weight);
        accum(&mut sum, sample(-(i as i64)), weight);
    }
    sum
}

fn filter_weight(filter: i32, r: f32) -> f32 {
    let x = r * 1.6;
    match filter {
        0 => {
            if r <= 1. {
                1.
            } else {
                0.
            }
        }
        1 => (1. - r).max(0.),
        2 if x < 0.5 => 0.75 - x * x,
        2 if x < 1.5 => 0.5 * (x - 1.5).powi(2),
        3 if x < 1. => 0.5 * x.powi(3) - x * x + 2. / 3.,
        3 if x < 2. => (2. - x).powi(3) / 6.,
        4 if x < 1. => 1.5 * x.powi(3) - 2.5 * x * x + 1.,
        4 if x < 2. => -0.5 * x.powi(3) + 2.5 * x * x - 4. * x + 2.,
        5 => (-4.5 * r * r).exp(),
        6 if x < 1. => (21. * x.powi(3) - 36. * x * x + 16.) / 18.,
        6 if x < 2. => (-7. * x.powi(3) + 36. * x * x - 60. * x + 32.) / 18.,
        _ => 0.,
    }
}

pub(super) fn gaussian(shape: Shape, p: &[Pixel], radius: f32) -> Vec<Pixel> {
    let a = [
        Data::Borrowed(shape, p),
        Data::Constant([radius, radius, 0., 0.]),
        Data::Constant(scalar(5.)),
        Data::Constant(scalar(0.)),
        Data::Constant(scalar(1.)),
    ];
    blur(&a)
        .expect("bounded glare prefilter radius")
        .into_frame(shape)
}

fn lens<'a>(a: &[Data<'a>]) -> Result<Data<'a>, String> {
    let input = a[0].realized();
    let Some((shape, p)) = input.plane() else {
        return Ok(input);
    };
    let mode = a[1].scalar("Type")? as i32;
    let d = a[2].scalar("Distortion")?.clamp(-0.999, 1.);
    let dispersion = a[3].scalar("Dispersion")?.clamp(0., 1.);
    if mode == 1 {
        if dispersion == 0. {
            return Ok(a[0].clone());
        }
        let shift = dispersion * 5.;
        return Ok(Data::owned(
            shape,
            frame_pixels(shape, |x, y| {
                let r = sample(p, shape, x as f32 + shift, y as f32, 1, [0; 2]);
                let b = sample(p, shape, x as f32 - shift, y as f32, 1, [0; 2]);
                let g = p[y * shape.w + x];
                [r[0], g[1], b[2], (r[3] + g[3] + b[3]) / 3.]
            }),
        ));
    }
    if mode != 0 {
        return Err("unknown lens distortion type".into());
    }
    let jitter = a[4].scalar("Jitter")? != 0.;
    if !jitter && d == 0. && dispersion == 0. {
        return Ok(a[0].clone());
    }
    let dr = [
        (d + dispersion / 4.).clamp(-0.999, 1.),
        d,
        (d - dispersion / 4.).clamp(-0.999, 1.),
    ];
    let scale = 1.
        / (1.
            + dr[0]
                * if a[5].scalar("Fit")? != 0. && dr[0] > 0. {
                    2.
                } else {
                    1.
                });
    Ok(Data::owned(
        shape,
        frame_pixels(shape, |x, y| {
            let px = shape.w as f32;
            let py = shape.h as f32;
            let (u, v) = (
                scale * (2. * (x as f32 + 0.5) / px - 1.),
                scale * (2. * (y as f32 + 0.5) / py - 1.),
            );
            let r = 4. * (u * u + v * v);
            if dr[0] * r > 1. {
                return [0.; 4];
            }
            let coordinate = |d: f32| {
                let f = 1. / (1. + (1f32 - d * r).max(0.).sqrt());
                [(0.5 + u * f) * px - 0.5, (0.5 + v * f) * py - 0.5]
            };
            let mut p_out = [0.; 4];
            let mut count = [0.; 4];
            for c in 0..2 {
                let a = coordinate(dr[c]);
                let b = coordinate(dr[c + 1]);
                let distance = (a[0] - b[0]).hypot(a[1] - b[1]);
                let n = if !jitter { (distance + 1.) as usize }
                    else if distance < 4. { 2 }
                    else { (distance + 1.).sqrt() as usize };
                for i in 0..n {
                    let offset = if jitter {
                        ba_core::compositor::pixel_sample_noise(x as u32, (shape.h - 1 - y) as u32, (c * n + i) as u32)
                    } else { 0.5 };
                    let t = (i as f32 + offset) / n as f32;
                    let [xx, yy] = coordinate(dr[c] + t * (dr[c + 1] - dr[c]));
                    let color = sample(p, shape, xx, yy, 1, [0; 2]);
                    p_out[c] += color[c] * (1. - t);
                    p_out[c + 1] += color[c + 1] * t;
                    p_out[3] += color[3];
                }
                count[c] += n as f32 * 0.5;
                count[c + 1] += n as f32 * 0.5;
                count[3] += n as f32;
            }
            std::array::from_fn(|i| p_out[i] / count[i])
        }),
    ))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn distance_dilate_keeps_gpu_mattes_vertical_boundary() {
        let shape = Shape { w: 4, h: 3 };
        let mut pixels = [scalar(0.); 12];
        pixels[2] = scalar(1.);
        let args = [Data::Borrowed(shape, &pixels), Data::Constant(scalar(1.)),
            Data::Constant(scalar(2.)), Data::Constant(scalar(0.)), Data::Constant(scalar(0.))];
        let cpu = dilate(&args, false).unwrap();
        let gpu = dilate(&args, true).unwrap();
        assert_eq!(cpu.pixel(shape, 1, 0)[0], 1.);
        assert_eq!(gpu.pixel(shape, 1, 0)[0], 0.);
        assert_eq!(gpu.pixel(shape, 2, 1)[0], 1.);
    }

    #[test]
    fn parity_render_soften_retains_bicubic_for_output_crop() {
        let shape = Shape { w: 5, h: 1 };
        let pixels = [scalar(0.), scalar(0.), scalar(1.), scalar(0.), scalar(0.)];
        let image = Data::Borrowed(shape, &pixels).transformed(shape, Sampling {
            inverse: [[1., 0., 0.], [0., 1., 0.]],
            forward: [[1., 0., 0.], [0., 1., 0.]],
            interpolation: 2,
            extension: [1; 2],
            gpu_filter: None,
        });
        let softened = filter(&[image.clone(), Data::Constant(scalar(1.)), Data::Constant(scalar(0.))]).unwrap();
        let crop = softened.into_frame(Shape { w: 3, h: 1 });
        for (pixel, expected) in crop.iter().zip([1. / 4., 5. / 12., 1. / 4.]) {
            assert!((pixel[0] - expected).abs() < 1e-6);
        }

        let args = [image, Data::Constant([1., 0., 0., 0.]), Data::Constant(scalar(0.)),
            Data::Constant(scalar(0.)), Data::Constant(scalar(1.))];
        let crop = blur(&args).unwrap().into_frame(Shape { w: 3, h: 1 });
        for (pixel, expected) in crop.iter().zip([5. / 18., 1. / 3., 5. / 18.]) {
            assert!((pixel[0] - expected).abs() < 1e-6);
        }
    }

    #[test]
    fn parity_render_scaled_white_noise_coordinates_are_bit_exact() {
        let shape = Shape { w: 64, h: 32 };
        let source = [scalar(0.); 64 * 32];
        let input = Data::Borrowed(shape, &source).image_domain(super::super::pixels::ImageDomainOutput::Uniform);
        let input = input.transformed_to_bounds(Sampling {
            inverse: [[1. / 1.1, 0., 0.], [0., 1. / 1.1, 0.]],
            forward: [[1.1, 0., 0.], [0., 1.1, 0.]],
            interpolation: 1, extension: [2; 2], gpu_filter: None,
        }).unwrap();
        let sample = input.sampler_in_domain(shape, [0.; 2]);
        let vector = input.typed_sampler_in_domain(shape, [0.; 2], false);
        // Blender 5.3.1 CPU, FULL. White Noise depends on these exact float bits.
        let [vx, vy, ..] = vector(0, 31);
        assert_eq!([vx.to_bits(), vy.to_bits()], [0xbf651746, 0xbee1745c]);
        for (x, y, expected) in [
            (0, 31, [0xbf651745, 0xbee1745c]),
            (26, 14, [0xbe200000, 0x3d2e8ba0]),
            (48, 19, [0x3eeffffd, 0xbdcba2e8]),
        ] {
            let [x, y, ..] = sample(x, y);
            assert_eq!([x.to_bits(), y.to_bits()], expected);
        }
    }

    #[test]
    fn gpu_affine_averages_two_texels_only_along_minified_axis() {
        let shape = Shape { w: 4, h: 3 };
        let mut pixels = [scalar(0.); 12];
        pixels[5] = scalar(1.);
        let map = |inverse| {
            Data::Borrowed(shape, &pixels).transformed(shape, Sampling {
                inverse, forward: [[1., 0., 0.], [0., 1., 0.]],
                interpolation: 3, extension: [0; 2],
                gpu_filter: Some(super::super::pixels::GpuFootprint::new(inverse)),
            })
        };
        let stretched = map([[1.5, 0., 0.25], [0., 1., 0.]]);
        assert_eq!(stretched.pixel(shape, 1, 1)[0], 0.75);
        let uniform = map([[2., 0., 0.5], [0., 2., 0.]]);
        assert_eq!(uniform.pixel(shape, 1, 1)[0], 1.);
    }

    #[test]
    fn gpu_inpaint_truncates_the_radius_at_a_diagonal_boundary() {
        let shape = Shape { w: 3, h: 2 };
        let pixels = [[0.5, 0., 0., 0.5], [0.5, 0., 0., 0.5], [0.5, 0., 0., 0.5],
                      [0., 0., 0., 0.5], [0.5, 0., 0., 0.5], [0.5, 0., 0., 0.5]];
        let args = [Data::Borrowed(shape, &pixels), Data::Constant(scalar(3.))];
        let cpu = filters::inpaint(&args, false);
        let gpu = filters::inpaint(&args, true);
        assert_eq!(gpu.pixel(shape, 0, 1), [0., 0., 0., 1.]);
        assert!(cpu.pixel(shape, 0, 1)[0] > 0.);
    }

    #[test]
    fn tiled_box_blur_keeps_impulse_across_horizontal_and_vertical_tile_edges() {
        let shape = Shape { w: 773, h: 102 };
        let (center_x, center_y) = (287, 47);
        let mut pixels = vec![[0.; 4]; shape.len()];
        pixels[center_y * shape.w + center_x] = [1., 0.5, 0.25, 1.];
        let output = blur(&[Data::Borrowed(shape, &pixels), Data::Constant([3., 3., 0., 0.]),
            Data::Constant(scalar(0.)), Data::Constant(scalar(0.)), Data::Constant(scalar(1.))]).unwrap();
        for y in (center_y - 4)..=(center_y + 4) {
            for x in (center_x - 4)..=(center_x + 4) {
                let weight = if x.abs_diff(center_x) <= 3 && y.abs_diff(center_y) <= 3 { 1. / 49. } else { 0. };
                let expected = [weight, weight * 0.5, weight * 0.25, weight];
                for (actual, expected) in output.pixel(shape, x, y).into_iter().zip(expected) {
                    assert!((actual - expected).abs() < 1e-7, "{x}, {y}: {actual} != {expected}");
                }
            }
        }
    }

    #[test]
    fn parity_render_translates_without_clipping_intermediate_image() {
        let shape = Shape { w: 2, h: 1 };
        let image = [[0.25, 0.5, 1., 1.], [0.; 4]];
        let args = |data, x| {
            [
                data,
                Data::Constant(scalar(x)),
                Data::Constant(scalar(0.)),
                Data::Constant(scalar(1.)),
                Data::Constant(scalar(0.)),
                Data::Constant(scalar(0.)),
            ]
        };
        let a = transform(
            Affine::Translate, false,
            &args(Data::Borrowed(shape, &image), 20.),
            shape,
        )
        .unwrap();
        let b = transform(Affine::Translate, false, &args(a, -20.), shape).unwrap();
        assert_eq!(b.into_frame(shape), image);
    }

    #[test]
    fn parity_render_gaussian_matches_stock_float_impulse() {
        let shape = Shape { w: 5, h: 1 };
        let image = [[0.; 4], [0.; 4], [4., 2., 1., 0.25], [0.; 4], [0.; 4]];
        let args = [
            Data::Borrowed(shape, &image),
            Data::Constant([1., 0., 0., 0.]),
            Data::Constant(scalar(5.)),
            Data::Constant(scalar(0.)),
            Data::Constant(scalar(1.)),
        ];
        let pixels = blur(&args).unwrap().into_frame(shape);
        let stock = [
            [0.043470167, 0.021735083, 0.010867542, 0.0027168854],
            [3.9130597, 1.9565299, 0.9782649, 0.24456623],
        ];
        for (actual, expected) in pixels[1..=2].iter().zip(stock) {
            for (a, b) in actual.iter().copied().zip(expected) {
                assert!((a - b).abs() < 1e-6);
            }
        }
        assert_eq!(pixels[1], pixels[3]);
    }

    #[test]
    fn parity_render_box_blur_extends_boundary_pixels() {
        let s = Shape { w: 4, h: 1 };
        let p = [[1.; 4], [1.; 4], [0.; 4], [0.; 4]];
        let a = [
            Data::Borrowed(s, &p),
            Data::Constant([1., 0., 0., 0.]),
            Data::Constant([0.; 4]),
            Data::Constant([0.; 4]),
            Data::Constant([1.; 4]),
        ];
        let image = blur(&a).unwrap().into_frame(s);
        for (pixel, reference) in image.into_iter().zip([1., 2. / 3., 1. / 3., 0.]) {
            for c in pixel {
                assert!((c - reference).abs() < 1e-6);
            }
        }
    }
}
