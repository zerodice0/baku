use std::fmt::Write;

use super::{Op, Processor, transform::LogChannel};

pub struct GpuColorLut {
    pub width: u32,
    pub height: u32,
    pub data: GpuColorLutData,
}

pub enum GpuColorLutData {
    Mono(Vec<f32>),
    Rgb(Vec<[f32; 4]>),
}

pub struct GpuColorProgram {
    pub source: String,
    pub luts: Vec<GpuColorLut>,
}

impl Processor {
    /// Use the device for logarithmic color conversions where shader arithmetic
    /// and texture interpolation can shift HDR values by multiple float ULPs.
    pub fn has_gpu_color_program(&self) -> bool {
        let mut needed = false;
        for op in self.0.iter() {
            match op {
                Op::Matrix(_) | Op::Range { .. } => (),
                Op::Log(_, _) => needed = true,
                Op::Allocation { log, .. } => needed |= *log,
                Op::Lut1(lut) if lut.gpu_half_table().is_some() => needed = true,
                _ => return false,
            }
        }
        needed
    }

    pub fn gpu_color_program(&self, max_width: u32, filterable: bool) -> Option<GpuColorProgram> {
        if max_width < 2 || !self.has_gpu_color_program() { return None; }
        let mut luts = Vec::new();
        let mut globals = String::from(HEADER);
        let mut body = String::from(ENTRY);
        for op in self.0.iter() {
            match op {
                Op::Matrix(matrix) => {
                    let (columns, offset, diagonal) = matrix.gpu_coefficients();
                    if diagonal {
                        let scale = std::array::from_fn(|i| columns[i][i]);
                        writeln!(body, "    color = color * {} + {};", vector::<4>(scale), vector(offset)).unwrap();
                    } else {
                        let [a, b, c, d] = columns.map(vector::<4>);
                        writeln!(body, "    color = mat4x4<f32>({a}, {b}, {c}, {d}) * color + {};", vector(offset)).unwrap();
                    }
                }
                Op::Range { scale, offset, min, max } => {
                    writeln!(body, "    color = vec4<f32>(color.rgb * {scale:?} + vec3<f32>({offset:?}), color.a);").unwrap();
                    if let Some(lo) = min {
                        writeln!(body, "    color = vec4<f32>(max(color.rgb, vec3<f32>({lo:?})), color.a);").unwrap();
                    }
                    if let Some(hi) = max {
                        writeln!(body, "    color = vec4<f32>(min(color.rgb, vec3<f32>({hi:?})), color.a);").unwrap();
                    }
                }
                Op::Log(channels, inverse) => log(&mut body, channels, *inverse),
                Op::Allocation { log, min, max, offset, inverse } => {
                    let span = max - min;
                    if *inverse {
                        writeln!(body, "    color = vec4<f32>(color.rgb * {span:?} + vec3<f32>({min:?}), color.a);").unwrap();
                        if *log {
                            writeln!(body, "    color = vec4<f32>(exp2(color.rgb) - vec3<f32>({offset:?}), color.a);").unwrap();
                        }
                    } else {
                        if *log {
                            writeln!(body, "    color = vec4<f32>(log2(max(color.rgb + vec3<f32>({offset:?}), vec3<f32>(1.17549435e-38))), color.a);").unwrap();
                        }
                        writeln!(body, "    color = vec4<f32>((color.rgb - vec3<f32>({min:?})) / {span:?}, color.a);").unwrap();
                    }
                }
                Op::Lut1(lut) => {
                    let rows = lut.gpu_half_table()?;
                    let slot = luts.len();
                    if slot == 0 {
                        globals.push_str(HALF_COORDINATES);
                        if filterable {
                            globals.push_str("@group(0) @binding(2) var lut_sampler: sampler;\n");
                        } else { globals.push_str(MANUAL_SAMPLE); }
                    }
                    let binding = slot + 3;
                    let width = max_width.min(65536) as usize;
                    let stride = width - 1;
                    let height = rows[0].len().div_ceil(stride);
                    let indices = || (0..height).flat_map(|y| (0..width).map(move |x| (y * stride + x).min(65535)));
                    let mono = rows[0] == rows[1] && rows[0] == rows[2];
                    let data = if mono {
                        GpuColorLutData::Mono(indices().map(|i| rows[0][i]).collect())
                    } else {
                        GpuColorLutData::Rgb(indices().map(|i| [rows[0][i], rows[1][i], rows[2][i], 0.]).collect())
                    };
                    luts.push(GpuColorLut { width: width as u32, height: height as u32, data });
                    writeln!(globals, "@group(0) @binding({binding}) var lut{slot}: texture_2d<f32>;").unwrap();
                    let sample = |channel: char| {
                        let coord = format!("lut_position(color.{channel}, vec2<f32>({width}.0, {height}.0))");
                        let fetched = if filterable {
                            format!("textureSampleLevel(lut{slot}, lut_sampler, {coord}, 0.0)")
                        } else { format!("sample_linear(lut{slot}, {coord})") };
                        format!("{fetched}.{}", if mono { 'r' } else { channel })
                    };
                    writeln!(body, "    color = vec4<f32>({}, {}, {}, color.a);", sample('r'), sample('g'), sample('b')).unwrap();
                }
                _ => return None,
            }
        }
        body.push_str("    textureStore(output_tex, ivec, color);\n}\n");
        globals.push_str(&body);
        Some(GpuColorProgram { source: globals, luts })
    }
}

fn vector<const N: usize>(values: [f32; N]) -> String {
    let values: Vec<_> = values.iter().map(|v| format!("{v:?}")).collect();
    format!("vec{N}<f32>({})", values.join(", "))
}

fn log(body: &mut String, channels: &[LogChannel; 3], inverse: bool) {
    let field = |f: fn(LogChannel) -> f32| vector(channels.map(f));
    let log_off = field(|v| v.log_offset);
    let lin_off = field(|v| v.lin_offset);
    let base = field(|v| v.base);
    body.push_str("    {\n");
    if inverse {
        let log_inv = field(|v| v.log_slope.recip());
        let lin_inv = field(|v| v.lin_slope.recip());
        writeln!(body, "        let power = (color.rgb - {log_off}) * {log_inv};\n        var result = (pow({base}, power) - {lin_off}) * {lin_inv};").unwrap();
    } else {
        let lin = field(|v| v.lin_slope);
        let log = field(|v| v.log_slope / v.base.log2());
        writeln!(body, "        let arg = max(color.rgb * {lin} + {lin_off}, vec3<f32>(1.17549435e-38));\n        var result = log2(arg) * {log} + {log_off};").unwrap();
    }
    for (channel, p) in ['r', 'g', 'b'].into_iter().zip(channels) {
        if let Some((split, cutoff, slope)) = p.toe {
            let v = format!("color.{channel}");
            let code = if inverse {
                format!("select(result.{channel}, {split:?} + ({v} - {cutoff:?}) / {slope:?}, ({v} - {cutoff:?}) * {slope:?} < 0.0)")
            } else {
                format!("select(result.{channel}, {cutoff:?} + ({v} - {split:?}) * {slope:?}, {v} < {split:?})")
            };
            writeln!(body, "        result.{channel} = {code};").unwrap();
        }
    }
    body.push_str("        color = vec4<f32>(result, color.a);\n    }\n");
}

const HEADER: &str = "\
@group(0) @binding(0) var input_tex: texture_2d<f32>;
@group(0) @binding(1) var output_tex: texture_storage_2d<rgba32float, write>;
";

const ENTRY: &str = "\
@compute @workgroup_size(16, 16)
fn main(@builtin(global_invocation_id) invocation: vec3<u32>) {
    let xy = invocation.xy;
    let ok = xy < textureDimensions(input_tex);
    if !all(ok) { return; }
    let ivec = vec2<i32>(xy);
    var color = textureLoad(input_tex, ivec, 0);
";

const HALF_COORDINATES: &str = "\
fn lut_position(value: f32, dims: vec2<f32>) -> vec2<f32> {
    let magnitude = abs(value);
    var address: f32;
    if magnitude > 0.00006103515625 {
        let finite = min(magnitude, 65504.0);
        let hi = floor(log2(finite));
        let lo = pow(2.0, hi);
        address = dot(vec3<f32>(hi, (finite - lo) / lo, 15.0), vec3<f32>(1024.0));
    } else {
        address = magnitude * 16777216.0;
    }
    address += select(0.0, 32768.0, value < 0.0);
    let band = floor(address / (dims.x - 1.0));
    let x = address - band * (dims.x - 1.0);
    return (vec2<f32>(x, band) + vec2<f32>(0.5)) / dims;
}
";

const MANUAL_SAMPLE: &str = "\
fn sample_linear(lut: texture_2d<f32>, uv: vec2<f32>) -> vec4<f32> {
    let dims = textureDimensions(lut);
    let px = clamp(uv * vec2<f32>(dims) - vec2<f32>(0.5), vec2<f32>(0.0), vec2<f32>(dims - vec2<u32>(1)));
    let i = vec2<i32>(floor(px));
    let j = min(i + vec2<i32>(1), vec2<i32>(dims) - vec2<i32>(1));
    let f = fract(px);
    let a = mix(textureLoad(lut, i, 0), textureLoad(lut, vec2<i32>(j.x, i.y), 0), f.x);
    let b = mix(textureLoad(lut, vec2<i32>(i.x, j.y), 0), textureLoad(lut, j, 0), f.x);
    return mix(a, b, f.y);
}
";
