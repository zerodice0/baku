use super::{Field, Record};
use crate::dom::{Handle, NativeEngine, Result, ShimError};
use ba_blend::{
    Value,
    hair::apidata::{blender_noise, cell_color, signed_noise, voronoi_metric},
};
use std::f32::consts::TAU;

pub(crate) const TEXTURES: &[(&str, i64)] = &[
    ("NONE", 0),
    ("CLOUDS", 1),
    ("WOOD", 2),
    ("MARBLE", 3),
    ("MAGIC", 4),
    ("BLEND", 5),
    ("STUCCI", 6),
    ("NOISE", 7),
    ("IMAGE", 8),
    ("MUSGRAVE", 11),
    ("VORONOI", 12),
    ("DISTORTED_NOISE", 13),
];
pub(crate) const META: &[(&str, i64)] = &[
    ("BALL", 0),
    ("TUBE", 4),
    ("PLANE", 5),
    ("ELLIPSOID", 6),
    ("CUBE", 7),
];
pub(crate) const PROBES: &[(&str, i64)] = &[("SPHERE", 0), ("PLANE", 1), ("VOLUME", 2)];
const BASES: &[(&str, i64)] = &[
    ("BLENDER_ORIGINAL", 0),
    ("ORIGINAL_PERLIN", 1),
    ("IMPROVED_PERLIN", 2),
    ("VORONOI_F1", 3),
    ("VORONOI_F2", 4),
    ("VORONOI_F3", 5),
    ("VORONOI_F4", 6),
    ("VORONOI_F2_F1", 7),
    ("VORONOI_CRACKLE", 8),
    ("CELL_NOISE", 14),
];
pub(super) fn mapping(v: Record<'_>, key: &str) -> Option<Field> {
    use Field::*;
    let f = match (v.ty(), key) {
        ("VPaint", "use_group_restrict") => Bit("flag", 1 << 7),
        ("MeshAutomaskingSettings", "use_automasking_topology") => Bit("flags", 1 << 0),
        ("MeshAutomaskingSettings", "use_automasking_face_sets") => Bit("flags", 1 << 1),
        ("MeshAutomaskingSettings", "use_automasking_boundary_edges") => Bit("flags", 1 << 2),
        ("MeshAutomaskingSettings", "use_automasking_boundary_face_sets") => Bit("flags", 1 << 3),
        ("MeshAutomaskingSettings", "use_automasking_cavity") => Bit("flags", 1 << 4),
        ("MeshAutomaskingSettings", "use_automasking_cavity_inverted") => Bit("flags", 1 << 5),
        ("MeshAutomaskingSettings", "use_automasking_custom_cavity_curve") => Bit("flags", 1 << 6),
        ("MeshAutomaskingSettings", "use_automasking_start_normal") => Bit("flags", 1 << 8),
        ("MeshAutomaskingSettings", "use_automasking_view_normal") => Bit("flags", 1 << 9),
        ("MeshAutomaskingSettings", "use_automasking_view_occlusion") => Bit("flags", 1 << 10),
        ("MeshAutomaskingSettings", "boundary_edges_propagation_steps") => Int("boundary_edges_propagation_steps", 1, 20),
        ("MeshAutomaskingSettings", "cavity_factor") => Number("cavity_factor", 0., 5.),
        ("MeshAutomaskingSettings", "cavity_blur_steps") => Int("cavity_blur_steps", 0, 25),
        ("MeshAutomaskingSettings", "start_normal_limit") => Number("start_normal_limit", 0.0001, std::f64::consts::PI),
        ("MeshAutomaskingSettings", "start_normal_falloff") => Number("start_normal_falloff", 0.0001, 1.),
        ("MeshAutomaskingSettings", "view_normal_limit") => Number("view_normal_limit", 0.0001, std::f64::consts::PI),
        ("MeshAutomaskingSettings", "view_normal_falloff") => Number("view_normal_falloff", 0.0001, 1.),
        ("Tex", "type") => Enum("type", TEXTURES),
        ("Tex", "use_color_ramp") => Bit("flag", 1),
        ("Tex", "use_clamp") => InvBit("flag", 1 << 10),
        ("Tex", "noise_scale") => Number("noisesize", 0.0001, 2.),
        ("Tex", "noise_depth") => Int("noisedepth", 0, 30),
        ("Tex", "noise_type") => Enum("noisetype", &[("SOFT_NOISE", 0), ("HARD_NOISE", 1)]),
        ("Tex", "noise_basis") => Enum("noisebasis", BASES),
        ("Tex", "noise_distortion") => Enum("noisebasis", BASES),
        ("Tex", "turbulence") => Number("turbul", 0., 200.),
        ("Tex", "intensity") => Number("bright", 0., 2.),
        ("Tex", "contrast") => Number("contrast", 0., 5.),
        ("Tex", "saturation") => Number("saturation", 0., 2.),
        ("Tex", "factor_red") => Number("rfac", 0., 2.),
        ("Tex", "factor_green") => Number("gfac", 0., 2.),
        ("Tex", "factor_blue") => Number("bfac", 0., 2.),
        ("Tex", "flip_axis") => Enum("flag", &[("HORIZONTAL", 0), ("VERTICAL", 2)]),
        ("Tex", "progression") => Enum(
            "stype",
            &[
                ("LINEAR", 0),
                ("QUADRATIC", 1),
                ("EASING", 2),
                ("DIAGONAL", 3),
                ("SPHERICAL", 4),
                ("QUADRATIC_SPHERE", 5),
                ("RADIAL", 6),
            ],
        ),
        ("Tex", "cloud_type") => Enum("stype", &[("GRAYSCALE", 0), ("COLOR", 1)]),
        ("Tex", "wood_type") => Enum(
            "stype",
            &[
                ("BANDS", 0),
                ("RINGS", 1),
                ("BANDNOISE", 2),
                ("RINGNOISE", 3),
            ],
        ),
        ("Tex", "marble_type") => Enum("stype", &[("SOFT", 0), ("SHARP", 1), ("SHARPER", 2)]),
        ("Tex", "stucci_type") => Enum("stype", &[("PLASTIC", 0), ("WALL_IN", 1), ("WALL_OUT", 2)]),
        ("Tex", "noise_basis_2") if matches!(v.int("type"), 2 | 3) => {
            Enum("noisebasis2", &[("SIN", 0), ("SAW", 1), ("TRI", 2)])
        }
        ("Tex", "noise_basis_2") => Enum("noisebasis2", BASES),
        ("Tex", "musgrave_type") => Enum(
            "stype",
            &[
                ("MULTIFRACTAL", 0),
                ("RIDGED_MULTIFRACTAL", 1),
                ("HYBRID_MULTIFRACTAL", 2),
                ("FBM", 3),
                ("HETERO_TERRAIN", 4),
            ],
        ),
        ("Tex", "dimension_max") => Number("mg_H", 0.0001, 2.),
        ("Tex", "lacunarity") => Number("mg_lacunarity", 0., 6.),
        ("Tex", "octaves") => Number("mg_octaves", 0., 8.),
        ("Tex", "offset") => Number("mg_offset", 0., 6.),
        ("Tex", "gain") => Number("mg_gain", 0., 6.),
        ("Tex", "distortion") => Number("dist_amount", 0., 10.),
        ("Tex", "noise_intensity") => Number("ns_outscale", 0., 10.),
        ("Tex", "minkovsky_exponent") => Number("vn_mexp", 0.01, 10.),
        ("Tex", "distance_metric") => Enum(
            "vn_distm",
            &[
                ("DISTANCE", 0),
                ("DISTANCE_SQUARED", 1),
                ("MANHATTAN", 2),
                ("CHEBYCHEV", 3),
                ("MINKOVSKY_HALF", 4),
                ("MINKOVSKY_FOUR", 5),
                ("MINKOVSKY", 6),
            ],
        ),
        ("Tex", "color_mode") => Enum(
            "vn_coltype",
            &[
                ("INTENSITY", 0),
                ("POSITION", 1),
                ("POSITION_OUTLINE", 2),
                ("POSITION_OUTLINE_INTENSITY", 3),
            ],
        ),
        ("Tex", "weight_1") => Number("vn_w1", -2., 2.),
        ("Tex", "weight_2") => Number("vn_w2", -2., 2.),
        ("Tex", "weight_3") => Number("vn_w3", -2., 2.),
        ("Tex", "weight_4") => Number("vn_w4", -2., 2.),
        ("Tex", "use_alpha") => Bit("imaflag", 2),
        ("Tex", "use_interpolation") => Bit("imaflag", 1),
        ("Tex", "extension") => Enum(
            "extend",
            &[
                ("EXTEND", 1),
                ("CLIP", 2),
                ("REPEAT", 3),
                ("CLIP_CUBE", 4),
                ("CHECKER", 5),
            ],
        ),
        ("Tex", "repeat_x") => Int("xrepeat", 1, 512),
        ("Tex", "repeat_y") => Int("yrepeat", 1, 512),
        ("Tex", "crop_min_x") => Number("cropxmin", -10., 10.),
        ("Tex", "crop_min_y") => Number("cropymin", -10., 10.),
        ("Tex", "crop_max_x") => Number("cropxmax", -10., 10.),
        ("Tex", "crop_max_y") => Number("cropymax", -10., 10.),
        ("MetaBall", "resolution") => Number("wiresize", 0.005, 100.),
        ("MetaBall", "render_resolution") => Number("rendersize", 0.005, 100.),
        ("MetaBall", "threshold") => Number("thresh", 0., 5.),
        ("MetaBall", "update_method") => Enum(
            "flag",
            &[
                ("UPDATE_ALWAYS", 0),
                ("HALFRES", 1),
                ("FAST", 2),
                ("NEVER", 3),
            ],
        ),
        ("MetaElem", "type") => Enum("type", META),
        ("MetaElem", "radius") => Number("rad", 0., f32::MAX as f64),
        ("MetaElem", "stiffness") => Number("s", 0., 10.),
        ("MetaElem", "size_x") => Number("expx", 0., 20.),
        ("MetaElem", "size_y") => Number("expy", 0., 20.),
        ("MetaElem", "size_z") => Number("expz", 0., 20.),
        ("MetaElem", "use_negative") => Bit("flag", 2),
        ("MetaElem", "hide") => Bit("flag", 8),
        ("MetaElem", "select") => Bit("flag", 1),
        ("Lattice", "use_outside") => Bit("flag", 2),
        ("Lattice", "vertex_group") => Text("vgroup"),
        ("Lattice", "interpolation_type_u") => Enum("typeu", LATTICE_INTERP),
        ("Lattice", "interpolation_type_v") => Enum("typev", LATTICE_INTERP),
        ("Lattice", "interpolation_type_w") => Enum("typew", LATTICE_INTERP),
        ("Text", "is_in_memory") => Bit("flags", 4),
        ("Text", "is_dirty") => Bit("flags", 1),
        ("LightProbe", "type") => Enum("type", PROBES),
        ("LightProbe", "influence_distance") => Number("distinf", 0., f32::MAX as f64),
        ("LightProbe", "falloff") => Number("falloff", 0., 1.),
        ("LightProbe", "clip_start") => Number("clipsta", 0.001, f32::MAX as f64),
        ("LightProbe", "clip_end") => Number("clipend", 0., f32::MAX as f64),
        ("Speaker", "volume") => Number("volume", 0., 1.),
        ("Speaker", "pitch") => Number("pitch", 0.1, 10.),
        ("Speaker", "distance_max") => Number("distance_max", 0., f32::MAX as f64),
        ("Speaker", "distance_reference") => Number("distance_reference", 0., f32::MAX as f64),
        ("Brush", "size") => Int("size", 1, 5000),
        ("Brush", "strength") => Number("alpha", 0., 10.),
        ("Brush", "use_paint_sculpt") => Bit("ob_mode", 2),
        ("bNodeLink", "is_valid") => Bit("flag", 2),
        ("bNodeLink", "is_muted") => Bit("flag", 16),
        ("bNodeLink", "multi_input_sort_id") => {
            Int("multi_input_sort_id", i32::MIN as i64, i32::MAX as i64)
        }
        ("bNodeSocket", "hide") => Bit("flag", 2),
        ("bNodeSocket", "select") => Bit("flag", 1),
        ("bNodeSocket", "is_unavailable") => Bit("flag", 8),
        ("bNodeSocket", "label") => Text("label"),
        ("bNodeSocket", "description") => Text("description"),
        ("bNodeSocket", "link_limit") => Int("limit", 1, 4095),
        _ => return None,
    };
    Some(f)
}
const LATTICE_INTERP: &[(&str, i64)] = &[
    ("KEY_LINEAR", 0),
    ("KEY_CARDINAL", 1),
    ("KEY_BSPLINE", 2),
    ("KEY_CATMULL_ROM", 3),
];

fn turbulence(p: [f32; 3], size: f32, basis: i64, oct: u32, hard: bool) -> f32 {
    let p = p.map(|x| {
        (x + if basis == 0 { 1. } else { 0. }) * if size != 0. { size.recip() } else { 1. }
    });
    let mut sum = 0.;
    let mut amp = 1.;
    let mut f = 1.;
    for _ in 0..=oct {
        let q = p.map(|x| x * f);
        let mut n = if basis == 0 {
            blender_noise(q)
        } else if (3..=8).contains(&basis) {
            let [(a, _), (b, _), (c, _), (d, _)] = voronoi_metric(q, 0, 2.);
            match basis {
                3 => a,
                4 => b,
                5 => c,
                6 => d,
                7 => b - a,
                _ => ((b - a) * 10.).min(1.),
            }
        } else {
            0.5 + 0.5 * signed_noise(q, basis)
        };
        if hard {
            n = (2. * n - 1.).abs();
        }
        sum += amp * n;
        amp *= 0.5;
        f *= 2.;
    }
    sum * ((1u32 << oct) as f32 / ((1u32 << (oct + 1)) - 1) as f32)
}
fn musgrave(v: Value<'_>, mut p: [f32; 3], basis: i64, sub: i64) -> f32 {
    let oct = v.float("mg_octaves").clamp(0., 30.);
    let lac = v.float("mg_lacunarity");
    let step = lac.powf(-v.float("mg_H"));
    let ofs = v.float("mg_offset");
    let gain = v.float("mg_gain");
    let sample = |p| signed_noise(p, basis);
    let mut pwr = 1.;
    let mut weight = 1.;
    let mut signal = 0.;
    let mut value = match sub {
        0 => 1.,
        1 => {
            signal = (ofs - sample(p).abs()).powi(2);
            signal
        }
        2 | 4 => ofs + sample(p),
        _ => 0.,
    };
    let start = usize::from(matches!(sub, 1 | 2 | 4));
    if sub == 2 {
        weight = gain * value;
    }
    if start > 0 {
        p = p.map(|v| v * lac);
        pwr *= step;
    }
    for _ in start..oct as usize {
        let s = sample(p);
        match sub {
            0 => value *= 1. + pwr * s,
            1 => {
                weight = (signal * gain).clamp(0., 1.);
                signal = (ofs - s.abs()).powi(2) * weight;
                value += signal * pwr;
            }
            2 => {
                if weight <= 0.001 {
                    break;
                }
                weight = weight.min(1.);
                signal = (ofs + s) * pwr;
                value += weight * signal;
                weight *= gain * signal;
            }
            4 => value += (ofs + s) * pwr * value,
            _ => value += pwr * s,
        }
        pwr *= step;
        p = p.map(|x| x * lac);
    }
    let rem = oct.fract();
    if rem != 0. && sub != 1 {
        let s = sample(p);
        match sub {
            0 => value *= 1. + rem * pwr * s,
            2 => value += rem * ((s + ofs) * pwr),
            4 => value += rem * ((s + ofs) * pwr * value),
            _ => value += rem * s * pwr,
        }
    }
    value * v.float("ns_outscale")
}

impl NativeEngine {
    pub fn apidata_texture_eval(
        &self,
        h: Handle,
        p: [f32; 3],
        image: Option<&crate::dom::media::ImagePixels>,
        random: u32,
    ) -> Result<[f32; 4]> {
        let v = self.value(h)?;
        let t = v.int("type");
        let sub = v.int("stype");
        let flag = v.int("flag");
        let [x, y, z] = p;
        let size = v.float("noisesize");
        let basis = v.int("noisebasis");
        let basis2 = v.int("noisebasis2");
        let hard = v.int("noisetype") != 0;
        let d = v.int("noisedepth").clamp(0, 30) as u32;
        let turb = v.float("turbul");
        let noise = |p, n| turbulence(p, size, basis, n, hard);
        let sc = |p: [f32; 3]| p.map(|x| x / size);
        let wave = |x: f32| match basis2 {
            1 => x.rem_euclid(TAU) / TAU,
            2 => {
                let b = x * TAU.recip();
                1. - 2. * ((b + 0.5).floor() - b).abs()
            }
            _ => 0.5 + 0.5 * x.sin(),
        };
        let mut rgb = None;
        let mut tin = match t {
            0 => return Ok([0.; 4]),
            1 => {
                let n = noise(p, d);
                if sub == 1 {
                    rgb = Some([n, noise([y, x, z], d), noise([y, z, x], d)]);
                }
                n
            }
            2 => wave(
                if sub & 1 == 0 {
                    (x + y + z) * 10.
                } else {
                    (x * x + y * y + z * z).sqrt() * 20.
                } + if sub >= 2 { turb * noise(p, 0) } else { 0. },
            ),
            3 => {
                let n = wave(5. * (x + y + z) + turb * noise(p, d));
                match sub {
                    1 => n.sqrt(),
                    2 => n.sqrt().sqrt(),
                    _ => n,
                }
            }
            4 => {
                let a = turb / 5.;
                let (mut x, mut y, mut z) = (
                    ((x + y + z) * 5.).sin(),
                    ((-x + y - z) * 5.).cos(),
                    -((-x - y + z) * 5.).cos(),
                );
                if d > 0 {
                    x *= a;
                    y *= a;
                    z *= a;
                    y = -(x - y + z).cos() * a;
                }
                if d > 1 {
                    x = (x - y - z).cos() * a;
                }
                if d > 2 {
                    z = (-x - y - z).sin() * a;
                }
                if d > 3 {
                    x = -(-x + y - z).cos() * a;
                }
                if d > 4 {
                    y = -(-x + y + z).sin() * a;
                }
                if d > 5 {
                    y = -(-x + y + z).cos() * a;
                }
                if d > 6 {
                    x = (x + y + z).cos() * a;
                }
                if d > 7 {
                    z = (x + y - z).sin() * a;
                }
                if d > 8 {
                    x = -(-x - y + z).cos() * a;
                }
                if d > 9 {
                    y = -(x - y + z).sin() * a;
                }
                if a != 0. {
                    x /= a * 2.;
                    y /= a * 2.;
                    z /= a * 2.;
                }
                let c = [0.5 - x, 0.5 - y, 0.5 - z];
                rgb = Some(c);
                (c[0] + c[1] + c[2]) * (1. / 3.)
            }
            5 => {
                let (x, y) = if flag & 2 != 0 { (y, x) } else { (x, y) };
                let f = (1. + x) * 0.5;
                match sub {
                    1 => f.max(0.).powi(2),
                    2 => {
                        let f = f.clamp(0., 1.);
                        let t = f * f;
                        3. * t - 2. * t * f
                    }
                    3 => (2. + x + y) * 0.25,
                    4 | 5 => {
                        let v = (1. - (x * x + y * y + z * z).sqrt()).max(0.);
                        if sub == 5 { v * v } else { v }
                    }
                    6 => y.atan2(x) / TAU + 0.5,
                    _ => f,
                }
            }
            6 => {
                let mut of = turb / 200.;
                if sub != 0 {
                    let n = noise(p, 0);
                    of *= n * n;
                }
                let n = noise([x, y, z + of], 0);
                (if sub == 2 { 1. - n } else { n }).max(0.)
            }
            7 => {
                let mut val = 1.;
                let mut div = 1.;
                for i in 0..=d.min(14) {
                    val *= ((random >> (29 - 2 * i)) & 3) as f32;
                    div *= 3.;
                }
                val / div
            }
            8 => {
                let Some(im) = image else {
                    return Ok([0.; 4]);
                };
                let u = (x + 1.) * 0.5;
                let w = (y + 1.) * 0.5;
                let uv = [
                    v.float("cropxmin") + (v.float("cropxmax") - v.float("cropxmin")) * u,
                    v.float("cropymin") + (v.float("cropymax") - v.float("cropymin")) * w,
                ];
                let uv = match v.int("extend") {
                    3 => [
                        (uv[0] * v.int("xrepeat") as f32).rem_euclid(1.),
                        (uv[1] * v.int("yrepeat") as f32).rem_euclid(1.),
                    ],
                    1 => uv.map(|x| x.clamp(0., 1.)),
                    _ if uv.iter().any(|x| !(0.0..=1.0).contains(x)) => return Ok([0.; 4]),
                    _ => uv,
                };
                let [px, py] = [
                    (uv[0] * im.width as f32) as usize,
                    (uv[1] * im.height as f32) as usize,
                ];
                let i = 4
                    * (py.min(im.height as usize - 1) * im.width as usize
                        + px.min(im.width as usize - 1));
                rgb = Some(im.rgba[i..i + 3].try_into().unwrap());
                if v.int("imaflag") & 2 != 0 {
                    im.rgba[i + 3]
                } else {
                    1.
                }
            }
            11 => musgrave(v, sc(p), basis, sub),
            12 => {
                let near = voronoi_metric(sc(p), v.int("vn_distm"), v.float("vn_mexp"));
                let w = ["vn_w1", "vn_w2", "vn_w3", "vn_w4"].map(|k| v.float(k));
                let total = w.iter().map(|f| f.abs()).sum::<f32>();
                let sc = if total > 0. {
                    v.float("ns_outscale") / total
                } else {
                    0.
                };
                let n = sc
                    * near
                        .iter()
                        .zip(w)
                        .map(|((d, _), w)| d * w)
                        .sum::<f32>()
                        .abs();
                let c = v.int("vn_coltype");
                if c != 0 {
                    let mut out = [0.; 3];
                    for ((_, pos), w) in near.into_iter().zip(w) {
                        for (x, y) in out.iter_mut().zip(cell_color(pos)) {
                            *x += w.abs() * y;
                        }
                    }
                    let sep = ((near[1].0 - near[0].0) * 10.).min(1.);
                    rgb = Some(out.map(|x| {
                        x * match c {
                            2 => sep * sc,
                            3 => sep * n,
                            _ => sc,
                        }
                    }));
                }
                n
            }
            13 => {
                let p = sc(p);
                let d = v.float("dist_amount");
                let a = [13.5, 0., -13.5].map(|o| signed_noise(p.map(|x| x + o), basis) * d);
                signed_noise(std::array::from_fn(|i| p[i] + a[i]), basis2)
            }
            _ => {
                return Err(ShimError::unsupported(format!(
                    "{}: texture type {t}",
                    v.id_name()
                )));
            }
        };
        let bright = v.float("bright");
        let contrast = v.float("contrast");
        let clamp = flag & (1 << 10) == 0;
        let grade = |x: f32| (x - 0.5) * contrast + bright - 0.5;
        if rgb.is_none() && t != 6 {
            tin = grade(tin);
            if clamp {
                tin = tin.clamp(0., 1.);
            }
        }
        let mut rgb = rgb.map_or([0.; 3], |c| {
            let fac = [v.float("rfac"), v.float("gfac"), v.float("bfac")];
            std::array::from_fn(|i| {
                let x = grade(c[i]) * fac[i];
                if clamp { x.max(0.) } else { x }
            })
        });
        if flag & 1 != 0
            && let Some(b) = v.follow("coba")
            && let Some(c) = crate::blend_bridge::apidata_colorband(b, tin)
        {
            rgb = [c[0], c[1], c[2]];
        }
        Ok([rgb[0], rgb[1], rgb[2], tin])
    }
}
