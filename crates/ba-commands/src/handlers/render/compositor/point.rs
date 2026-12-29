mod curves;
pub(in crate::handlers::render) use curves::Curve;

use super::pixels::{Data, Pixel, ValueType, frame_pixels, lerp, lerp4, rgb_map, scalar};
use super::{Arg, BLACK, WHITE, node_error};
use ba_blend::Value as Record;
use ba_core::dom::NativeEngine;
use ba_protocol::CommandError;

#[derive(Clone)]
pub(super) enum Op {
    Alpha,
    AlphaConvert,
    Posterize,
    Dot(Pixel),
    Clamp(bool),
    Switch,
    SeparateXyz(usize),
    CombineXyz,
    FloatToInt(fn(f32) -> f32),
    VectorMath(i64),
    FloatCurve(Box<Curve>, Option<[f32; 2]>),
    VectorCurve(Box<[Curve; 3]>),
    ColorSpace(ba_imaging::ocio::ColorProcessor, bool),
    Display(Box<DisplayProcessors>),
    ChannelMatte { mask: bool, gpu: bool },
    ColorSpill,
    ColorCorrection,
    HueCorrect(Box<[Curve; 3]>),
    TimeCurve(Box<Curve>, i32),
    Matte { mode: i32, mask: bool },
    DistanceMatte { average: bool, mask: bool },
    Exposure,
    BrightContrast(bool),
    Gamma,
    HueSat,
    Balance,
    Curves(Box<curves::Curves>, Option<bool>),
    Ramp(Box<curves::Ramp>, bool),
    Invert,
    Mix {
        mode: i64,
        use_alpha: bool,
        mix_alpha: bool,
        clamp_factor: bool,
        clamp_result: bool,
    },
    MixValue {
        clamp: bool,
        vector_factor: bool,
    },
    Over,
    SetAlpha,
    Range {
        mode: i64,
        clamp: bool,
        vector: bool,
    },
    Math {
        op: i64,
        clamp: bool,
    },
    Separate {
        mode: i64,
        ycc: i64,
        channel: usize,
        gpu: bool,
    },
    Combine {
        mode: i64,
        ycc: i64,
    },
    Luminance,
}

#[derive(Clone)]
pub(super) struct DisplayProcessors {
    forward: Option<ba_imaging::ocio::Processor>,
    inverse: Option<ba_imaging::ocio::Processor>,
    gpu: bool,
}

pub(super) fn operation(
    eng: &NativeEngine,
    n: Record<'_>,
    output: &str,
    gpu: bool,
) -> Result<Option<(Op, Vec<Arg>)>, CommandError> {
    let f = Arg::float;
    let c = Arg::color;
    let m = Arg::menu;
    let img = c("Image|Color", WHITE);
    let fac = f("Fac|Factor", 1.);
    let storage = n.follow("storage");
    let legacy = |ty| storage.filter(|s| s.ty() == ty);
    let id = n.string("idname");
    let op = match id {
        "CompositorNodePremulKey" => (
            Op::AlphaConvert,
            vec![img, m("Type", n.int("custom1") as i32)],
        ),
        "CompositorNodePosterize" => (Op::Posterize, vec![img, f("Steps", 8.)]),
        "CompositorNodeNormal" if output == "Dot" => {
            let normal = n.list("outputs").find(|s| s.string("identifier") == "Normal")
                .map_or([0., 0., 1., 0.], |s| ValueType::Vector.default_value(s));
            (Op::Dot(normal), vec![Arg::vector3("Normal", [0., 0., 1.])])
        }
        "ShaderNodeClamp" => (
            Op::Clamp(n.int("custom1") != 0),
            vec![f("Value", 0.), f("Min", 0.), f("Max", 1.)],
        ),
        "ShaderNodeSeparateXYZ" => {
            let i = match output {
                "X" => 0,
                "Y" => 1,
                "Z" => 2,
                _ => return Err(node_error(n, "unknown Separate XYZ output")),
            };
            (Op::SeparateXyz(i), vec![Arg::vector3("Vector", [0.; 3])])
        }
        "ShaderNodeCombineXYZ" => (Op::CombineXyz, vec![f("X", 0.), f("Y", 0.), f("Z", 0.)]),
        "FunctionNodeFloatToInt" => {
            let round: fn(f32) -> f32 = match n.int("custom1") {
                0 => f32::round,
                1 => f32::floor,
                2 => f32::ceil,
                3 => f32::trunc,
                _ => return Err(node_error(n, "invalid Float to Integer rounding mode")),
            };
            (Op::FloatToInt(round), vec![f("Float", 0.)])
        }
        "ShaderNodeVectorMath" => {
            let kind = n.int("custom1");
            let v = |id| Arg::vector3(id, [0.; 3]);
            let mut args = vec![v("Vector")];
            match kind {
                9 | 11 | 13 | 14 | 16 | 17 | 21..=23 | 28 | 29 => {}
                10 => args.push(f("Scale", 1.)),
                20 | 25 | 26 => args.extend([v("Vector_001"), v("Vector_002")]),
                24 => args.extend([v("Vector_001"), f("Scale", 1.)]),
                0..=8 | 12 | 15 | 18 | 19 | 27 => args.push(v("Vector_001")),
                _ => return Err(node_error(n, "unsupported Vector Math operation")),
            }
            (Op::VectorMath(kind), args)
        }
        "ShaderNodeFloatCurve" => {
            let mapping = storage.ok_or_else(|| node_error(n, "missing Float Curve mapping"))?;
            let curve = Curve::mapping(mapping, 0)
                .ok_or_else(|| node_error(n, "invalid Float Curve mapping"))?;
            let clip = (mapping.int("flag") & 1 != 0)
                .then(|| [mapping.float("clipr.ymin"), mapping.float("clipr.ymax")]);
            (Op::FloatCurve(Box::new(curve), clip), vec![f("Value", 1.), fac])
        }
        "ShaderNodeVectorCurve" => {
            let mapping = storage.ok_or_else(|| node_error(n, "missing Vector Curves mapping"))?;
            let channel = |i| Curve::mapping(mapping, i)
                .ok_or_else(|| node_error(n, "invalid Vector Curves mapping"));
            (
                Op::VectorCurve(Box::new([channel(0)?, channel(1)?, channel(2)?])),
                vec![Arg::vector3("Vector", [0.; 3]), fac],
            )
        }
        "CompositorNodeConvertColorSpace" => {
            let store = storage.ok_or_else(|| node_error(n, "missing color space settings"))?;
            let space = |name, interop| {
                let value = store.string(name);
                if value.is_empty() { store.string(interop) } else { value }
            };
            let from = space("from_color_space", "from_interop_id");
            let to = space("to_color_space", "to_interop_id");
            let convert = eng.ocio_exact_transform(from, to)
                .map_err(|e| node_error(n, &format!("unsupported color space conversion {from:?} to {to:?}: {e}")))?;
            (Op::ColorSpace(convert, gpu), vec![img])
        }
        "CompositorNodeConvertToDisplay" => {
            let store = storage.ok_or_else(|| node_error(n, "missing display conversion settings"))?;
            let (display, view, look) = (
                store.string("display_settings.display_device"),
                store.string("view_settings.view_transform"),
                store.string("view_settings.look"),
            );
            let forward = eng.ocio_exact_display(display, view, look, false);
            let inverse = eng.ocio_exact_display(display, view, look, true);
            if let (Err(error), Err(_)) = (&forward, &inverse) {
                return Err(node_error(n, &error.to_string()));
            }
            (Op::Display(Box::new(DisplayProcessors {
                forward: forward.ok(), inverse: inverse.ok(), gpu,
            })), vec![img, Arg::boolean("Invert", false)])
        }
        "CompositorNodeHueCorrect" => {
            let mapping = storage.ok_or_else(|| node_error(n, "missing Hue Correct mapping"))?;
            let curve = |i| Curve::mapping(mapping, i).ok_or_else(|| node_error(n, "invalid Hue Correct curve"));
            (Op::HueCorrect(Box::new([curve(0)?, curve(1)?, curve(2)?])), vec![img, fac])
        }
        "CompositorNodeTime" => {
            let curve = storage.and_then(|s| Curve::mapping(s, 0))
                .ok_or_else(|| node_error(n, "invalid Time Curve mapping"))?;
            (Op::TimeCurve(Box::new(curve), eng.frame()), vec![
                f("Start Frame", n.int("custom1") as f32), f("End Frame", n.int("custom2") as f32),
            ])
        }
        "CompositorNodeColorCorrection" => (
            Op::ColorCorrection,
            vec![
                img, f("Mask", 1.),
                f("Master Saturation", 1.), f("Master Contrast", 1.), f("Master Gamma", 1.),
                f("Master Gain", 1.), f("Master Offset", 0.),
                f("Highlights Saturation", 1.), f("Highlights Contrast", 1.), f("Highlights Gamma", 1.),
                f("Highlights Gain", 1.), f("Highlights Offset", 0.),
                f("Midtones Saturation", 1.), f("Midtones Contrast", 1.), f("Midtones Gamma", 1.),
                f("Midtones Gain", 1.), f("Midtones Offset", 0.),
                f("Shadows Saturation", 1.), f("Shadows Contrast", 1.), f("Shadows Gamma", 1.),
                f("Shadows Gain", 1.), f("Shadows Offset", 0.),
                f("Midtones Start", 0.2), f("Midtones End", 0.7),
                f("Apply On Red", 1.), f("Apply On Green", 1.), f("Apply On Blue", 1.),
            ],
        ),
        "CompositorNodeChannelMatte" => {
            (Op::ChannelMatte { mask: output == "Matte", gpu }, vec![
                img, f("Minimum", 0.), f("Maximum", 1.), m("Color Space", 0),
                m("RGB Key Channel", 1), m("HSV Key Channel", 0),
                m("YUV Key Channel", 2), m("YCbCr Key Channel", 2),
                m("Limit Method", 1), m("RGB Limit Channel", 0), m("HSV Limit Channel", 1),
                m("YUV Limit Channel", 1), m("YCbCr Limit Channel", 1),
            ])
        }
        "CompositorNodeColorSpill" => (
            Op::ColorSpill,
            vec![
                img, fac, m("Spill Channel", 1), m("Limit Method", 0), m("Limit Channel", 0),
                f("Limit Strength", 1.), f("Use Spill Strength", 0.),
                c("Spill Strength", [0., 1., 0., 1.]),
            ],
        ),
        "CompositorNodeColorMatte" | "CompositorNodeChromaMatte" | "CompositorNodeLumaMatte" => {
            let chroma = legacy("NodeChroma");
            let old = |name, default| chroma.map_or(default, |s| s.float(name));
            let (mode, args) = match id {
                "CompositorNodeColorMatte" => (0, vec![
                    img, c("Key Color", WHITE), f("Hue", old("t1", 0.01)),
                    f("Saturation", old("t2", 0.1)), f("Value", old("t3", 0.1)),
                ]),
                "CompositorNodeChromaMatte" => (1, vec![
                    img, c("Key Color", WHITE),
                    f("Minimum", chroma.map_or(0.1, |s| s.float("t2").to_radians())),
                    f("Maximum", chroma.map_or(0.3, |s| s.float("t1").to_radians())),
                    f("Falloff", old("t3", 1.)),
                ]),
                _ => (2, vec![img, f("Minimum", old("t2", 0.)), f("Maximum", old("t1", 1.))]),
            };
            (Op::Matte { mode, mask: output == "Matte" }, args)
        }
        "CompositorNodeDiffMatte" | "CompositorNodeDistanceMatte" => {
            let average = id == "CompositorNodeDiffMatte";
            let chroma = legacy("NodeChroma");
            let old = |name| chroma.map_or(0.1, |s| s.float(name));
            (Op::DistanceMatte { average, mask: output == "Matte" }, vec![
                c(if average { "Image 1|Image" } else { "Image" }, WHITE),
                c(if average { "Image 2|Image_001" } else { "Key Color" }, WHITE),
                f("Tolerance", old("t1")), f("Falloff", old("t2")),
                m("Color Space", i32::from(chroma.is_some_and(|s| s.int("channel") == 2))),
            ])
        }
        "CompositorNodeExposure" => (Op::Exposure, vec![img, f("Exposure", 0.)]),
        "CompositorNodeBrightContrast" => (
            Op::BrightContrast(n.int("custom1") & 1 != 0),
            vec![img, f("Bright|Brightness", 0.), f("Contrast", 0.)],
        ),
        "CompositorNodeGamma" | "ShaderNodeGamma" => (Op::Gamma, vec![img, f("Gamma", 1.)]),
        "CompositorNodeHueSat" => (
            Op::HueSat,
            vec![img, f("Hue", 0.5), f("Saturation", 1.), f("Value", 1.), fac],
        ),
        "CompositorNodeColorBalance" => {
            let old = legacy("NodeColorBalance");
            let rgb = |name, default| old.map_or(default, |s| {
                let [r, g, b] = s.floats::<3>(name);
                [r, g, b, 1.]
            });
            let value = |name, default| old.map_or(default, |s| s.float(name));
            (Op::Balance, vec![
                img, fac, m("Type", n.int("custom1") as i32),
                f("Base Lift", 0.), c("Color Lift", rgb("lift", WHITE)),
                f("Base Gamma", 1.), c("Color Gamma", rgb("gamma", WHITE)),
                f("Base Gain", 1.), c("Color Gain", rgb("gain", WHITE)),
                f("Base Offset", value("offset_basis", 0.)), c("Color Offset", rgb("offset", BLACK)),
                f("Base Power", 1.), c("Color Power", rgb("power", WHITE)),
                f("Base Slope", 1.), c("Color Slope", rgb("slope", WHITE)),
                f("Input Temperature", value("input_temperature", 6500.)),
                f("Input Tint", value("input_tint", 10.)),
                f("Output Temperature", value("output_temperature", 6500.)),
                f("Output Tint", value("output_tint", 10.)),
            ])
        }
        "CompositorNodeCurveRGB" | "ShaderNodeRGBCurve" => {
            let curves = curves::Curves::read(n)?;
            (
                Op::Curves(Box::new(curves), (id == "ShaderNodeRGBCurve").then_some(gpu)),
                vec![img, fac, c("Black Level", BLACK), c("White Level", WHITE)],
            )
        }
        "CompositorNodeValToRGB" | "ShaderNodeValToRGB" => {
            let ramp = curves::Ramp::read(n)?;
            (
                Op::Ramp(Box::new(ramp), output == "Alpha"),
                vec![f("Fac|Factor", 0.5)],
            )
        }
        "CompositorNodeInvert" => (
            Op::Invert,
            vec![img, fac, f("Invert Color", 1.), f("Invert Alpha", 0.)],
        ),
        "CompositorNodeMixRGB" | "ShaderNodeMixRGB" => (
            Op::Mix {
                mode: blend_mode(n, match (id, n.int("custom1")) {
                    ("ShaderNodeMixRGB", 4) => 5,
                    ("ShaderNodeMixRGB", 5) => 4,
                    (_, mode) => mode,
                })?,
                use_alpha: id == "CompositorNodeMixRGB" && n.int("custom2") & 1 != 0,
                mix_alpha: false,
                clamp_factor: true,
                clamp_result: n.int("custom2") & 2 != 0,
            },
            vec![
                c("Color1|Image", [0.5, 0.5, 0.5, 1.]),
                c("Color2|Image_001", [0.5, 0.5, 0.5, 1.]),
                f("Fac|Factor", 0.5),
            ],
        ),
        "CompositorNodeMix" | "ShaderNodeMix" => {
            let clamp = storage.is_none_or(|s| s.int("clamp_factor") != 0);
            let vector_fac = storage.is_some_and(|s| s.int("factor_mode") == 1);
            let vector = |ids| Arg {
                ids,
                ty: ValueType::Vector,
                default: [0.; 4],
            };
            match output {
                "Result_Float" => (
                    Op::MixValue {
                        clamp,
                        vector_factor: false,
                    },
                    vec![f("A_Float", 0.), f("B_Float", 0.), f("Factor_Float", 1.)],
                ),
                "Result_Vector" => (
                    Op::MixValue {
                        clamp,
                        vector_factor: vector_fac,
                    },
                    vec![
                        vector("A_Vector"),
                        vector("B_Vector"),
                        if vector_fac {
                            vector("Factor_Vector")
                        } else {
                            f("Factor_Float", 1.)
                        },
                    ],
                ),
                "Result_Color" | "Result" => (
                    Op::Mix {
                        mode: blend_mode(n, storage.map_or(0, |s| s.int("blend_type")))?,
                        use_alpha: false,
                        mix_alpha: true,
                        clamp_factor: clamp,
                        clamp_result: storage.is_some_and(|s| s.int("clamp_result") != 0),
                    },
                    vec![
                        c("A_Color|A", [0.5, 0.5, 0.5, 1.]),
                        c("B_Color|B", [0.5, 0.5, 0.5, 1.]),
                        f("Factor_Float|Factor", 1.),
                    ],
                ),
                "Result_Rotation" => return Ok(None),
                _ => return Err(node_error(n, "unsupported Mix output type")),
            }
        }
        "CompositorNodeAlphaOver" => (
            Op::Over,
            vec![
                c("Background|Image", WHITE),
                c("Foreground|Image_001", WHITE),
                fac,
                m("Type", 0),
                f(
                    "Straight Alpha",
                    if n.int("custom1") != 0 { 1. } else {
                        legacy("NodeTwoFloats").map_or(0., |s| s.float("x"))
                    },
                ),
            ],
        ),
        "CompositorNodeSetAlpha" => (Op::SetAlpha, vec![img, f("Alpha", 1.), m("Type", 0)]),
        "CompositorNodeMapRange" | "ShaderNodeMapRange" => {
            let mode = storage.map_or(0, |s| s.int("interpolation_type"));
            if !(0..=3).contains(&mode) {
                return Err(node_error(n, "unsupported Map Range interpolation"));
            }
            let clamp = storage.is_none_or(|s| s.int("clamp") != 0);
            let vector = output == "Vector";
            let args = if vector {
                let v = |ids, d| Arg {
                    ids,
                    ty: ValueType::Vector,
                    default: [d; 4],
                };
                vec![
                    v("Vector", 0.),
                    v("From_Min_FLOAT3", 0.),
                    v("From_Max_FLOAT3", 1.),
                    v("To_Min_FLOAT3", 0.),
                    v("To_Max_FLOAT3", 1.),
                    v("Steps_FLOAT3", 4.),
                ]
            } else {
                vec![
                    f("Value", 1.),
                    f("From Min", 0.),
                    f("From Max", 1.),
                    f("To Min", 0.),
                    f("To Max", 1.),
                    f("Steps", 4.),
                ]
            };
            (
                Op::Range {
                    mode,
                    clamp,
                    vector,
                },
                args,
            )
        }
        "CompositorNodeMath" | "ShaderNodeMath" => {
            let op = n.int("custom1");
            let mut args = vec![f("Value", 0.5)];
            match op {
                4..=9 | 14 | 18 | 20..=32 => (),
                34..=36 | 38..=39 => args.extend([f("Value_001", 0.5), f("Value_002", 0.5)]),
                0..=3 | 10..=13 | 15..=17 | 19 | 33 | 37 | 40 => args.push(f("Value_001", 0.5)),
                _ => return Err(node_error(n, "unsupported Math operation")),
            }
            (
                Op::Math {
                    op,
                    clamp: n.int("custom2") & 1 != 0,
                },
                args,
            )
        }
        "CompositorNodeSeparateColor" | "CompositorNodeCombineColor"
        | "CompositorNodeSepRGBA" | "CompositorNodeCombRGBA"
        | "CompositorNodeSepHSVA" | "CompositorNodeCombHSVA"
        | "CompositorNodeSepYUVA" | "CompositorNodeCombYUVA"
        | "CompositorNodeSepYCCA" | "CompositorNodeCombYCCA" => {
            let legacy = |suffix: &str| id.ends_with(suffix);
            let mode = if legacy("HSVA") { 1 } else if legacy("YUVA") { 4 }
                else if legacy("YCCA") { 3 } else { storage.map_or(0, |s| s.int("mode")) };
            let ycc = if legacy("YCCA") { n.int("custom1") }
                else { storage.map_or(1, |s| s.int("ycc_mode")) };
            if !(0..=4).contains(&mode) || (mode == 3 && !(0..=2).contains(&ycc)) {
                return Err(node_error(n, "unknown color mode"));
            }
            if id.starts_with("CompositorNodeSep") {
                let channel = match output {
                    "R" | "Red" | "H" | "Hue" | "Y" | "Luminance" => 0,
                    "G" | "Green" | "S" | "Saturation" | "Cb" | "U" => 1,
                    "B" | "Blue" | "V" | "Value" | "Cr" => 2,
                    "A" | "Alpha" => 3,
                    _ => return Err(node_error(n, "unknown Separate Color output")),
                };
                (Op::Separate { mode, ycc, channel, gpu }, vec![img])
            } else {
                (
                    Op::Combine { mode, ycc },
                    vec![
                        f("Red|R|Hue|H|Y|Luminance", 0.),
                        f("Green|G|Saturation|S|Cb|U", 0.),
                        f("Blue|B|Value|V|Cr", 0.),
                        f("Alpha|A", 1.),
                    ],
                )
            }
        }
        "CompositorNodeRGBToBW" | "ShaderNodeRGBToBW" => (Op::Luminance, vec![img]),
        _ => return Ok(None),
    };
    Ok(Some(op))
}

fn vector_math(kind: i64, p: Pixel, get: &dyn Fn(usize) -> Pixel) -> Pixel {
    use glam::Vec3;
    let vec = |p: Pixel| Vec3::new(p[0], p[1], p[2]);
    let a = vec(p);
    let b = || vec(get(1));
    let c = || vec(get(2));
    let bin = |f: fn(f32, f32) -> f32| {
        let b = b();
        Vec3::new(f(a.x, b.x), f(a.y, b.y), f(a.z, b.z))
    };
    let v = match kind {
        0 => a + b(),
        1 => a - b(),
        2 => a * b(),
        3 => bin(|a, b| if b == 0. { 0. } else { a / b }),
        4 => a.cross(b()),
        5 => {
            let axis = b().normalize_or_zero();
            axis * a.dot(axis)
        }
        6 => a.reflect(b().normalize_or_zero()),
        7 => return scalar(a.dot(b())),
        8 => return scalar(a.distance(b())),
        9 => return scalar(a.length()),
        10 => a * get(1)[0],
        11 => a.normalize_or_zero(),
        12 => bin(|a, b| if b == 0. { 0. } else { (a / b).floor() * b }),
        13 => a.floor(),
        14 => a.ceil(),
        15 => bin(|a, b| if b == 0. { 0. } else { a % b }),
        16 => a - a.floor(),
        17 => a.abs(),
        18 => a.min(b()),
        19 => a.max(b()),
        20 => {
            let (b, c) = (b(), c());
            Vec3::from_array(std::array::from_fn(|i| math(34, a[i], b[i], c[i])))
        }
        21 => a.map(f32::sin),
        22 => a.map(f32::cos),
        23 => a.map(f32::tan),
        24 => a.refract(b().normalize_or_zero(), get(2)[0]),
        25 => if c().dot(b()) < 0. { a } else { -a },
        26 => a * b() + c(),
        27 => bin(|a, b| math(10, a, b, 0.)),
        28 => a.map(|v| math(25, v, 0., 0.)),
        29 => (a + Vec3::splat(0.5)).floor(),
        _ => unreachable!(),
    };
    [v.x, v.y, v.z, 0.]
}

fn blend_mode(n: Record<'_>, mode: i64) -> Result<i64, CommandError> {
    if (0..=18).contains(&mode) {
        Ok(mode)
    } else {
        Err(node_error(n, "unsupported blend mode"))
    }
}

#[derive(Default)]
pub(super) struct Uniforms<'a> {
    mode: i32,
    raster: bool,
    display: Option<(&'a ba_imaging::ocio::Processor, bool)>,
    white: Option<[[f32; 3]; 3]>,
    exposure: Option<f32>,
}

impl Op {
    pub(super) fn can_fuse(&self) -> bool {
        !matches!(self, Self::TimeCurve(..) | Self::Display(_) | Self::ColorSpace(..) | Self::Balance
            | Self::AlphaConvert | Self::Over | Self::SetAlpha
            | Self::DistanceMatte { average: false, .. })
    }

    pub(super) fn pixel_uniforms(&self, raster: bool, constant: impl Fn(usize) -> Option<Pixel>) -> Uniforms<'_> {
        Uniforms {
            raster,
            exposure: if matches!(self, Self::Exposure) { constant(1).map(|p| p[0].exp2()) } else { None },
            ..Uniforms::default()
        }
    }

    #[cfg(test)]
    pub(super) fn apply<'a>(&self, data: &[Data<'a>]) -> Result<Data<'a>, String> {
        self.apply_inner(data, None)
    }

    pub(super) fn apply_owned<'a>(&self, mut data: Vec<Data<'a>>) -> Result<Data<'a>, String> {
        let reusable = match data.first() {
            Some(Data::Owned(shape, pixels)) if std::sync::Arc::strong_count(pixels) == 1 => {
                let shape = *shape;
                let Data::Owned(_, pixels) = std::mem::replace(&mut data[0], Data::Constant([0.; 4])) else { unreachable!() };
                Some((shape, std::sync::Arc::into_inner(pixels).expect("exclusive image")))
            }
            _ => None,
        };
        self.apply_inner(&data, reusable)
    }

    fn apply_inner<'a>(
        &self, data: &[Data<'a>], reusable: Option<(super::pixels::Shape, Vec<Pixel>)>,
    ) -> Result<Data<'a>, String> {
        if let Self::TimeCurve(curve, frame) = self {
            let time_bound = |i: usize| data[i].constant("Frame").unwrap_or([0.; 4])[0] as i32;
            let (start, end) = (time_bound(0), time_bound(1));
            let normalized = if *frame < start { 0. } else if *frame > end { 1. }
                else if start == end { 0. } else { (*frame as f64 - start as f64) as f32 / (end as f64 - start as f64) as f32 };
            return Ok(Data::Constant(scalar(curve.eval(normalized).clamp(0., 1.))));
        }
        if let Self::ColorSpace(convert, true) = self
            && let Some(processor) = convert.gpu_processor()
        {
            let realized;
            let raster = if let Some((shape, pixels)) = &reusable {
                Some((*shape, pixels.as_slice()))
            } else {
                realized = data[0].realized();
                realized.plane()
            };
            if let Some((shape, input)) = raster
                && let Some(output) = NativeEngine::compositor_gpu_color(processor, [shape.w as u32, shape.h as u32], input)
            {
                return Ok(Data::owned(shape, output));
            }
        }
        let (domain, sampling, translation) = if let Some((shape, _)) = &reusable {
            (Some(*shape), None, [0.; 2])
        } else {
            data.iter().find_map(|d| d.shape().map(|shape| (Some(shape), d.realized_domain(), d.translation())))
                .unwrap_or((None, None, [0.; 2]))
        };
        let plain = |i: usize, name| data[i].scalar(name).map(|x| x as i32);
        let mode = match self {
            Self::AlphaConvert => plain(1, "Type")?,
            Self::Balance => plain(2, "Type")?,
            Self::Over => plain(3, "Type")?,
            Self::SetAlpha => plain(2, "Type")?,
            Self::DistanceMatte { average: false, .. } => plain(4, "Color Space")?,
            _ => 0,
        };
        if !matches!(mode, 0..=2) || (matches!(self, Self::SetAlpha) && mode == 2) {
            return Err(format!("unknown Type menu option {mode}"));
        }
        let display = if let Self::Display(processors) = self {
            let inverse = data[1].constant("Invert").unwrap_or([0.; 4])[0] != 0.;
            let processor = if inverse { &processors.inverse } else { &processors.forward };
            Some((processor.as_ref().ok_or("display transform is not available in the requested direction")?,
                processors.gpu && domain.is_some()))
        } else { None };
        let white = if matches!(self, Self::Balance) && mode == 2 {
            Some(white_matrix(
                data[15].scalar("Input Temperature")?,
                data[16].scalar("Input Tint")?,
                data[17].scalar("Output Temperature")?,
                data[18].scalar("Output Tint")?,
            ))
        } else {
            None
        };
        let mut uniforms = self.pixel_uniforms(domain.is_some(), |i| data[i].constant("input").ok());
        (uniforms.mode, uniforms.display, uniforms.white) = (mode, display, white);
        let eval = |get: &dyn Fn(usize) -> Pixel| self.eval_pixel(data.len(), &uniforms, get);
        let samplers = domain.filter(|_| data.iter().any(|d| matches!(d, Data::Transformed(_, _, s) if s.interpolation == 1)))
            .map(|shape| data.iter().map(|d| d.sampler_in_domain(shape, translation)).collect::<Vec<_>>());
        let data_pixel = |i: usize, shape, x, y| match &samplers {
            Some(samplers) => samplers[i](x, y),
            None => data[i].pixel_in_domain(shape, translation, x, y),
        };
        if let Some((d, mut pixels)) = reusable {
            super::pixels::for_rows(d, &mut pixels, |x, y, pixel| {
                let original = *pixel;
                *pixel = eval(&|i| if i == 0 { original } else { data_pixel(i, d, x, y) });
            });
            return Ok(Data::owned(d, pixels));
        }
        Ok(match domain {
            Some(d) => Data::owned(d, frame_pixels(d, |x, y| {
                eval(&|i| data_pixel(i, d, x, y))
            })).on_domain(d, sampling),
            None => Data::Constant(eval(&|i| {
                data[i].constant("input").expect("single-value domain")
            })),
        })
    }

    pub(super) fn eval_pixel(&self, argc: usize, uniforms: &Uniforms<'_>, get: &dyn Fn(usize) -> Pixel) -> Pixel {
            let Uniforms { mode, display, white, exposure, raster } = *uniforms;
            let get_f = |i| get(i)[0];
            let p = get(0);
            match self {
                Self::FloatToInt(round) => scalar(round(p[0]) as i32 as f32),
                Self::Alpha => scalar(p[3]),
                Self::AlphaConvert => {
                    if mode == 0 {
                        rgb_map(p, |v| v * p[3])
                    } else if p[3] == 0. || p[3] == 1. {
                        p
                    } else {
                        rgb_map(p, |v| v / p[3])
                    }
                }
                Self::Posterize => {
                    let steps = get_f(1).clamp(2., 1024.);
                    rgb_map(p, |v| (v * steps).floor() / steps)
                }
                Self::Dot(normal) => scalar(-p[..3].iter().zip(normal).map(|(a, b)| a * b).sum::<f32>()),
                Self::Clamp(range) => {
                    let (mut min, mut max) = (get_f(1), get_f(2));
                    if *range && max < min {
                        std::mem::swap(&mut min, &mut max);
                    }
                    scalar(p[0].max(min).min(max))
                }
                Self::Switch => if p[0] != 0. { get(2) } else { get(1) },
                Self::SeparateXyz(i) => scalar(p[*i]),
                Self::CombineXyz => [p[0], get_f(1), get_f(2), 0.],
                Self::VectorMath(kind) => vector_math(*kind, p, get),
                Self::FloatCurve(curve, clip) => {
                    let y = curve.eval(p[0]);
                    let y = clip.map_or(y, |[min, max]| y.max(min).min(max));
                    let f = get_f(1);
                    scalar(if f == 1. { y } else { lerp(p[0], y, f) })
                }
                Self::VectorCurve(curves) => [
                    lerp(p[0], curves[0].eval(p[0]), get_f(1)),
                    lerp(p[1], curves[1].eval(p[1]), get_f(1)),
                    lerp(p[2], curves[2].eval(p[2]), get_f(1)),
                    0.,
                ],
                Self::ColorSpace(convert, gpu) => {
                    let [r, g, b] = convert.apply_for_device([p[0], p[1], p[2]], *gpu && raster);
                    [r, g, b, p[3]]
                }
                Self::Display(_) => {
                    let (processor, premultiply) = display.expect("display processor");
                    let [r, g, b] = processor.apply_for_device([p[0], p[1], p[2]], premultiply);
                    let a = p[3];
                    if premultiply { [r * a, g * a, b * a, a] } else { [r, g, b, a] }
                }
                Self::ChannelMatte { mask, gpu } => {
                    let space = (get_f(3) as usize).min(3);
                    let channel = (get_f(4 + space) as usize).min(2);
                    let channels = if space == 1 && *gpu && raster {
                        rgb_to_hsv_gpu(p)
                    } else {
                        separate(p, [0, 1, 4, 3][space], 1)
                    };
                    let limit = if get_f(8) == 1. {
                        channels[(channel + 1) % 3].max(channels[(channel + 2) % 3])
                    } else {
                        channels[(get_f(9 + space) as usize).min(2)]
                    };
                    let (min, max) = (get_f(1), get_f(2));
                    let alpha = 1. - (channels[channel] - limit);
                    let alpha = if alpha > max { p[3] } else if alpha < min { 0. }
                        else { (alpha - min) / (max - min) };
                    let matte = alpha.min(p[3]);
                    if *mask { scalar(matte) } else { p.map(|v| v * matte) }
                }
                Self::TimeCurve(..) => unreachable!(),
                Self::ColorCorrection => color_correction(p, &get_f),
                Self::HueCorrect(curves) => {
                    let [h, s, v, a] = rgb_to_hsv(p);
                    let rgb = hsv_to_rgb([
                        (h + curves[0].eval(h) - 0.5).rem_euclid(1.),
                        (s * (curves[1].eval(h) * 2.)).clamp(0., 1.),
                        v * (curves[2].eval(h) * 2.),
                        a,
                    ]);
                    lerp4(p, rgb_map(rgb, |v| v.max(0.)), get_f(1))
                }
                Self::ColorSpill => {
                    let spill = (get_f(2) as usize).min(2);
                    let limit = if get_f(3) == 1. {
                        (p[(spill + 1) % 3] + p[(spill + 2) % 3]) / 2.
                    } else {
                        p[(get_f(4) as usize).min(2)]
                    };
                    let spill_amount = get_f(1) * p[spill] - get_f(5) * limit;
                    if spill_amount > 0. {
                        let mut strength = if get_f(6) != 0. { get(7) } else {
                            let mut strength = [0.; 4];
                            strength[spill] = 1.;
                            strength
                        };
                        strength[spill] *= -1.;
                        std::array::from_fn(|i| if i < 3 { p[i] + strength[i] * spill_amount } else { p[i] })
                    } else {
                        p
                    }
                }
                Self::Matte { mode, mask } => {
                    let k = get(1);
                    let matte = match mode {
                        0 => {
                            let [h, s, v, _] = rgb_to_hsv(p);
                            let [kh, ks, kv, _] = rgb_to_hsv(k);
                            let d = (h - kh).abs();
                            if d.min(1. - d) < get_f(2) * 0.5
                                && (s - ks).abs() < get_f(3)
                                && (v - kv).abs() < get_f(4)
                            { 0. } else { p[3] }
                        }
                        1 => {
                            let chroma = |c| {
                                let y = separate(c, 3, 1);
                                glam::Vec2::new(y[1] * 2. - 1., y[2] * 2. - 1.)
                            };
                            let uv = chroma(p);
                            let base = chroma(k).normalize_or_zero();
                            let x = base.dot(uv);
                            let y = base.perp_dot(uv);
                            let fg = x - y.abs() / (get_f(3) * 0.5).tan();
                            if fg > 0. {
                                if y.atan2(x).abs() < get_f(2) * 0.5 { 0. }
                                else { p[3].min(1. - fg / get_f(4)) }
                            } else { p[3] }
                        }
                        _ => {
                            let min = k[0];
                            let max = get_f(2);
                            let luma = p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722;
                            p[3].min(((luma - min) / (max - min)).clamp(0., 1.))
                        }
                    };
                    if *mask { scalar(matte) } else { p.map(|v| v * matte) }
                }
                Self::DistanceMatte { average, mask } => {
                    let key = get(1);
                    let (a, b) = if *average || mode == 0 { (p, key) }
                        else { (separate(p, 3, 1), separate(key, 3, 1)) };
                    let d = glam::Vec3::new(a[0] - b[0], a[1] - b[1], a[2] - b[2]);
                    let distance = if *average { d.abs().element_sum() / 3. } else { d.length() };
                    let tolerance = get_f(2);
                    let falloff = get_f(3);
                    let alpha = if distance > tolerance + falloff { p[3] }
                        else if falloff != 0. { (distance - tolerance).max(0.) / falloff } else { 0. };
                    let matte = alpha.min(p[3]);
                    if *mask { scalar(matte) } else { p.map(|v| v * matte) }
                }
                Self::Exposure => {
                    let s = exposure.unwrap_or_else(|| get_f(1).exp2());
                    rgb_map(p, |v| v * s)
                }
                Self::BrightContrast(premultiply) => {
                    let brightness = get_f(1) * 0.01;
                    let contrast = get_f(2) * 0.01;
                    let (m, t) = if contrast > 0. {
                        let m = 1. / (1. - contrast).max(f32::EPSILON);
                        (m, m * (brightness - 0.5 * contrast))
                    } else {
                        let m = (1. + contrast).max(0.);
                        (m, m * brightness - 0.5 * contrast)
                    };
                    if *premultiply {
                        rgb_map(p, |v| v * m + t * p[3])
                    } else {
                        rgb_map(p, |v| v * m + t)
                    }
                }
                Self::Gamma => {
                    let gamma = get_f(1);
                    rgb_map(p, |v| if v > 0. { v.powf(gamma) } else { v })
                }
                Self::HueSat => {
                    let [h, s, v, a] = rgb_to_hsv(p);
                    let result = hsv_to_rgb([
                        (h + get_f(1) + 0.5).rem_euclid(1.),
                        s * get_f(2),
                        v * get_f(3),
                        a,
                    ]);
                    lerp4(p, rgb_map(result, |v| v.max(0.)), get_f(4))
                }
                Self::Balance => {
                    let mut out = p;
                    for i in 0..3 {
                        let v = if let Some(matrix) = white {
                            (0..3).map(|j| matrix[i][j] * p[j]).sum()
                        } else if mode == 0 {
                            let lift = get_f(3) + get(4)[i];
                            let gamma = get_f(5) * get(6)[i];
                            let gain = get_f(7) * get(8)[i];
                            (((p[i] - 1.) * (2. - lift) + 1.) * gain)
                                .max(0.)
                                .powf(1. / gamma.max(1e-6))
                        } else {
                            let offset = get_f(9) + get(10)[i];
                            let power = get_f(11) * get(12)[i];
                            let slope = get_f(13) * get(14)[i];
                            (p[i] * slope + offset).max(0.).powf(power)
                        };
                        out[i] = lerp(p[i], v, get_f(1).min(1.));
                    }
                    out
                }
                Self::Curves(c, shader_gpu) => {
                    let mut color = c.eval(p, get_f(1), get(2), get(3));
                    // The shader node's CPU multi-function returns opaque color.
                    if shader_gpu.is_some_and(|gpu| !gpu || !raster) {
                        color[3] = 1.;
                    }
                    color
                }
                Self::Ramp(r, alpha) => {
                    let v = r.eval(p[0]);
                    if *alpha { scalar(v[3]) } else { v }
                }
                Self::Invert => {
                    let mask = [
                        get_f(2) != 0.,
                        get_f(2) != 0.,
                        get_f(2) != 0.,
                        get_f(3) != 0.,
                    ];
                    std::array::from_fn(|i| {
                        if mask[i] {
                            lerp(p[i], 1. - p[i], get_f(1))
                        } else {
                            p[i]
                        }
                    })
                }
                Self::Mix {
                    mode,
                    use_alpha,
                    mix_alpha,
                    clamp_factor,
                    clamp_result,
                } => {
                    let q = get(1);
                    let mut fac = get_f(2);
                    if *clamp_factor {
                        fac = fac.clamp(0., 1.);
                    }
                    if *use_alpha {
                        fac *= q[3];
                    }
                    let mut r = if *mode == 0 && *mix_alpha { lerp4(p, q, fac) } else { blend(p, q, fac, *mode) };
                    if *clamp_result {
                        r = r.map(|v| v.clamp(0., 1.));
                    }
                    r
                }
                Self::MixValue {
                    clamp,
                    vector_factor,
                } => {
                    let q = get(1);
                    let fac = get(2);
                    std::array::from_fn(|i| {
                        let f = fac[if *vector_factor { i.min(2) } else { 0 }];
                        lerp(p[i], q[i], if *clamp { f.clamp(0., 1.) } else { f })
                    })
                }
                Self::Over => alpha_over(p, get(1), get_f(2), mode, get_f(4) != 0.),
                Self::SetAlpha => {
                    let a = get_f(1);
                    if mode == 0 {
                        p.map(|v| v * a)
                    } else {
                        [p[0], p[1], p[2], a]
                    }
                }
                Self::Range {
                    mode,
                    clamp,
                    vector,
                } => {
                    let channel = |i| {
                        map_range(
                            p[i],
                            get(1)[i],
                            get(2)[i],
                            get(3)[i],
                            get(4)[i],
                            get(5)[i],
                            *mode,
                            *clamp,
                        )
                    };
                    if *vector {
                        [channel(0), channel(1), channel(2), 0.]
                    } else {
                        scalar(channel(0))
                    }
                }
                Self::Math { op, clamp } => {
                    let b = if argc > 1 { get_f(1) } else { 0. };
                    let c = if argc > 2 { get_f(2) } else { 0. };
                    let r = math(*op, p[0], b, c);
                    scalar(if *clamp { r.clamp(0., 1.) } else { r })
                }
                Self::Separate { mode: 1, channel, gpu: true, .. } => scalar(rgb_to_hsv_gpu(p)[*channel]),
                Self::Separate { mode, ycc, channel, .. } => scalar(separate(p, *mode, *ycc)[*channel]),
                Self::Combine { mode, ycc } => {
                    combine([p[0], get_f(1), get_f(2), get_f(3)], *mode, *ycc)
                }
                Self::Luminance => scalar(p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722),
            }
    }
}

fn color_correction(p: Pixel, f: &dyn Fn(usize) -> f32) -> Pixel {
    let level = (p[0] + p[1] + p[2]) / 3.;
    let (start, end) = (f(22), f(23));
    let (shadow, midtone, highlight) = if level < start - 0.1 {
        (1., 0., 0.)
    } else if level < start + 0.1 {
        let t = (level - start) * 5. + 0.5;
        (1. - t, t, 0.)
    } else if level < end - 0.1 {
        (0., 1., 0.)
    } else if level < end + 0.1 {
        let t = (level - end) * 5. + 0.5;
        (0., 1. - t, t)
    } else {
        (0., 0., 1.)
    };
    let setting = |i: usize| shadow * f(17 + i) + midtone * f(12 + i) + highlight * f(7 + i);
    let (saturation, contrast, gamma, gain, offset) = (
        setting(0) * f(2), setting(1) * f(3), (setting(2) * f(4)).recip(),
        setting(3) * f(5), setting(4) + f(6),
    );
    let luma = p[0] * 0.2126 + p[1] * 0.7152 + p[2] * 0.0722;
    let mask = f(1).min(1.);
    std::array::from_fn(|i| {
        if i == 3 || f(24 + i) == 0. { return p[i]; }
        let saturated = luma + saturation * (p[i] - luma);
        let corrected = p[i].min(0.).max((0.5 + (saturated - 0.5) * contrast) * gain + offset);
        let adjusted = corrected.powf(gamma);
        lerp(p[i], if adjusted.is_finite() { adjusted } else { corrected }, mask)
    })
}

fn safe_div(a: f32, b: f32) -> f32 {
    if b == 0. { 0. } else { a / b }
}

fn alpha_over(bg: Pixel, fg: Pixel, fac: f32, mode: i32, straight: bool) -> Pixel {
    let a = fg[3].clamp(0., 1.);
    let b = bg[3].clamp(0., 1.);
    let fg = if straight {
        [fg[0] * a, fg[1] * a, fg[2] * a, a]
    } else {
        fg
    };
    let weight = match mode {
        1 if a + b < 1. => 1.,
        1 => safe_div(1. - a, b),
        2 if a > b => 0.,
        2 => 1. - safe_div(a, b),
        _ => 1. - a,
    };
    lerp4(bg, std::array::from_fn(|i| fg[i] + bg[i] * weight), fac)
}

fn map_range(v: f32, a: f32, b: f32, c: f32, d: f32, steps: f32, mode: i64, clamp: bool) -> f32 {
    let t = safe_div(v - a, b - a);
    let t = match mode {
        1 => safe_div((t * (steps + 1.)).floor(), steps),
        2 => {
            let t = t.clamp(0., 1.);
            t * t * (3. - 2. * t)
        }
        3 => {
            let t = t.clamp(0., 1.);
            t * t * t * (t * (t * 6. - 15.) + 10.)
        }
        _ => t,
    };
    let v = c + (d - c) * t;
    if clamp {
        v.clamp(c.min(d), c.max(d))
    } else {
        v
    }
}

fn math(op: i64, a: f32, b: f32, c: f32) -> f32 {
    let flag = |cond| if cond { 1. } else { 0. };
    let smooth_min = |a: f32, b: f32| {
        if c > 0. {
            let h = (c - (a - b).abs()).max(0.) / c;
            a.min(b) - h * h * h * c / 6.
        } else {
            a.min(b)
        }
    };
    match op {
        0 => a + b,
        1 => a - b,
        2 => a * b,
        3 => safe_div(a, b),
        4 => a.sin(),
        5 => a.cos(),
        6 => a.tan(),
        7 => a.clamp(-1., 1.).asin(),
        8 => a.clamp(-1., 1.).acos(),
        9 => a.atan(),
        10 => {
            if a >= 0. || b == b.trunc() {
                a.powf(b)
            } else {
                0.
            }
        }
        11 => {
            if a > 0. && b > 0. {
                safe_div(a.ln(), b.ln())
            } else {
                0.
            }
        }
        12 => a.min(b),
        13 => a.max(b),
        14 => (a + 0.5).floor(),
        15 => flag(a < b),
        16 => flag(a > b),
        17 => {
            if b != 0. {
                a % b
            } else {
                0.
            }
        }
        18 => a.abs(),
        19 => a.atan2(b),
        20 => a.floor(),
        21 => a.ceil(),
        22 => a - a.floor(),
        23 => a.max(0.).sqrt(),
        24 => {
            if a > 0. {
                a.sqrt().recip()
            } else {
                0.
            }
        }
        25 => flag(a > 0.) - flag(a < 0.),
        26 => a.exp(),
        27 => a.to_radians(),
        28 => a.to_degrees(),
        29 => a.sinh(),
        30 => a.cosh(),
        31 => a.tanh(),
        32 => a.trunc(),
        33 => safe_div(a, b).floor() * b,
        34 => {
            if b == c {
                c
            } else {
                a - (b - c) * ((a - c) / (b - c)).floor()
            }
        }
        35 => flag((a - b).abs() <= c.max(f32::EPSILON)),
        36 => a.mul_add(b, c),
        37 => {
            if b == 0. {
                0.
            } else {
                let t = (a - b) / (b * 2.);
                ((t - t.floor()) * b * 2. - b).abs()
            }
        }
        38 => smooth_min(a, b),
        39 => -smooth_min(-a, -b),
        40 => {
            if b != 0. {
                a - (a / b).floor() * b
            } else {
                0.
            }
        }
        _ => unreachable!("validated op"),
    }
}

pub(super) fn rgb_to_hsv(p: Pixel) -> Pixel {
    let [mut r, mut g, mut b, a] = p;
    let mut k = 0.;
    if g < b {
        std::mem::swap(&mut g, &mut b);
        k = -1.;
    }
    let mut min = b;
    if r < g {
        std::mem::swap(&mut r, &mut g);
        k = -2. / 6. - k;
        min = g.min(b);
    }
    let chroma = r - min;
    [(k + (g - b) / (6. * chroma + 1e-20)).abs(), chroma / (r + 1e-20), r, a]
}

fn rgb_to_hsv_gpu([r, g, b, a]: Pixel) -> Pixel {
    let max = r.max(g.max(b));
    let chroma = max - r.min(g.min(b));
    let s = if max == 0. { 0. } else { chroma / max };
    if s == 0. { return [0., s, max, a]; }
    let inv = chroma.recip();
    let [r0, g0, b0] = [r, g, b].map(|v| max - v);
    // The shader contracts the subtract with the reciprocal multiplication.
    // At the red seam this can produce a tiny negative hue that wraps to 1.
    let h = (if r == max { b0.mul_add(inv, -(g0 * inv)) }
        else if g == max { r0.mul_add(inv, 2.) - b0 * inv }
        else { g0.mul_add(inv, 4.) - r0 * inv }) / 6.;
    [if h < 0. { h + 1. } else { h }, s, max, a]
}

pub(super) fn hsv_to_rgb([h, s, v, a]: Pixel) -> Pixel {
    let channel = |offset: f32| {
        let t = (h * 6. + offset).rem_euclid(6.);
        v * (1. - s * t.min(4. - t).clamp(0., 1.))
    };
    [channel(5.), channel(3.), channel(1.), a]
}

fn rgb_to_hsl(p: Pixel) -> Pixel {
    let hsv = rgb_to_hsv(p);
    let max = hsv[2];
    let min = p[0].min(p[1]).min(p[2]);
    let l = (max + min) * 0.5;
    let s = safe_div(max - min, 1. - (2. * l - 1.).abs());
    [hsv[0], s, l, p[3]]
}

fn hsl_to_rgb([h, s, l, a]: Pixel) -> Pixel {
    let chroma = (1. - (2. * l - 1.).abs()) * s;
    rgb_map(hsv_to_rgb([h, 1., chroma, a]), |v| v + l - chroma * 0.5)
}

fn blend(a: Pixel, b: Pixel, f: f32, mode: i64) -> Pixel {
    if f == 0. {
        return a;
    }
    if (12..=15).contains(&mode) {
        let x = rgb_to_hsv(a);
        let y = rgb_to_hsv(b);
        let v = match mode {
            12 if y[1] != 0. => [y[0], x[1], x[2], a[3]],
            13 if x[1] != 0. => [x[0], lerp(x[1], y[1], f), x[2], a[3]],
            14 => [x[0], x[1], lerp(x[2], y[2], f), a[3]],
            15 if y[1] != 0. => [y[0], y[1], x[2], a[3]],
            _ => return a,
        };
        let b = hsv_to_rgb(v);
        return if matches!(mode, 12 | 15) {
            lerp4(a, b, f)
        } else {
            b
        };
    }
    let mut out = a;
    for i in 0..3 {
        let (a, b) = (a[i], b[i]);
        let v = match mode {
            0 => b,
            1 => a + b,
            2 => a * b,
            3 => a - b,
            4 => {
                if b != 0. {
                    a / b
                } else {
                    a
                }
            }
            5 => 1. - (1. - a) * (1. - b),
            6 => (a - b).abs(),
            7 => a.min(b),
            8 => a.max(b),
            9 => {
                if a < 0.5 {
                    2. * a * b
                } else {
                    1. - 2. * (1. - a) * (1. - b)
                }
            }
            10 => {
                let d = 1. - f * b;
                out[i] = if a == 0. {
                    0.
                } else if d <= 0. {
                    1.
                } else {
                    (a / d).min(1.)
                };
                continue;
            }
            11 => {
                let d = lerp(1., b, f);
                out[i] = if d <= 0. {
                    0.
                } else {
                    (1. - (1. - a) / d).clamp(0., 1.)
                };
                continue;
            }
            16 => (1. - a) * b * a + a * (1. - (1. - b) * (1. - a)),
            17 => a + (2. * b - 1.),
            18 => (a + b - 2. * a * b).max(0.),
            _ => unreachable!("validated blend mode"),
        };
        out[i] = lerp(a, v, f);
    }
    out
}

pub(super) fn separate(p: Pixel, mode: i64, ycc: i64) -> Pixel {
    let [r, g, b, a] = p;
    match mode {
        1 => rgb_to_hsv(p),
        2 => rgb_to_hsl(p),
        3 => {
            let [y, cb, cr] = rgb_to_ycc_codes([r, g, b], ycc);
            [y / 255., cb / 255., cr / 255., a]
        }
        4 => [
            0.2126 * r + 0.7152 * g + 0.0722 * b,
            -0.09991 * r - 0.33609 * g + 0.436 * b,
            0.615 * r - 0.55861 * g - 0.05639 * b,
            a,
        ],
        _ => p,
    }
}

pub(super) fn rgb_to_ycc_codes([r, g, b]: [f32; 3], ycc: i64) -> [f32; 3] {
    let (r, g, b) = (255. * r, 255. * g, 255. * b);
    match ycc {
                0 => [
                    0.257 * r + 0.504 * g + 0.098 * b + 16.,
                    -0.148 * r - 0.291 * g + 0.439 * b + 128.,
                    0.439 * r - 0.368 * g - 0.071 * b + 128.,
                ],
                1 => [
                    0.183 * r + 0.614 * g + 0.062 * b + 16.,
                    -0.101 * r - 0.338 * g + 0.439 * b + 128.,
                    0.439 * r - 0.399 * g - 0.040 * b + 128.,
                ],
                _ => [
                    0.299 * r + 0.587 * g + 0.114 * b,
                    -0.16874 * r - 0.33126 * g + 0.5 * b + 128.,
                    0.5 * r - 0.41869 * g - 0.08131 * b + 128.,
                ],
    }
}

pub(super) fn combine(p: Pixel, mode: i64, ycc: i64) -> Pixel {
    let [y, u, v, a] = p;
    match mode {
        1 => hsv_to_rgb(p),
        2 => hsl_to_rgb(p),
        3 => {
            let [r, g, b] = ycc_codes_to_rgb([y * 255., u * 255., v * 255.], ycc);
            [r, g, b, a]
        }
        4 => [y + 1.28033 * v, y - 0.21482 * u - 0.38059 * v, y + 2.12798 * u, a],
        _ => p,
    }
}

pub(super) fn ycc_codes_to_rgb([y, u, v]: [f32; 3], ycc: i64) -> [f32; 3] {
    let rgb = match ycc {
                0 => {
                    let (y, u, v) = (1.164 * (y - 16.), u - 128., v - 128.);
                    [y + 1.596 * v, y - 0.813 * v - 0.392 * u, y + 2.017 * u]
                }
                1 => {
                    let (y, u, v) = (1.164 * (y - 16.), u - 128., v - 128.);
                    [y + 1.793 * v, y - 0.534 * v - 0.213 * u, y + 2.115 * u]
                }
                _ => [y + 1.402 * v - 179.456, y - 0.34414 * u - 0.71414 * v + 135.45984,
                      y + 1.772 * u - 226.816],
    };
    rgb.map(|v| v / 255.)
}

fn white_matrix(t1: f32, tint1: f32, t2: f32, tint2: f32) -> [[f32; 3]; 3] {
    use ba_imaging::view::white_balance_matrix;
    let a = white_balance_matrix(t1, tint1);
    let b = white_balance_matrix(t2, tint2);
    let cross = |x: [f32; 3], y: [f32; 3]| {
        [
            x[1] * y[2] - x[2] * y[1],
            x[2] * y[0] - x[0] * y[2],
            x[0] * y[1] - x[1] * y[0],
        ]
    };
    let adj = [cross(b[1], b[2]), cross(b[2], b[0]), cross(b[0], b[1])];
    let det: f32 = (0..3).map(|j| b[0][j] * adj[0][j]).sum();
    std::array::from_fn(|i| {
        std::array::from_fn(|j| (0..3).map(|k| adj[k][i] * a[k][j] / det).sum())
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parity_render_alpha_over_uses_premultiplied_foreground() {
        let result = alpha_over([0.2, 0.4, 0.6, 1.], [0.4, 0., 0., 0.5], 0.75, 0, false);
        for (a, b) in result.into_iter().zip([0.425, 0.25, 0.375, 1.]) {
            assert!((a - b).abs() < 1e-6);
        }
    }
}
