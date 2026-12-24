//! Color Balance RNA aliases to the temperature and tint input sockets.
use super::{Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};
use glam::{Mat3, Vec2, Vec3};

// Blender's factory OCIO conversion from XYZ D65 to scene-linear Rec.709,
// computed from its ACES interchange processor and OCIO_matrix.hh.
const XYZ_TO_RGB: Mat3 = Mat3::from_cols_array(&[
    3.2409701,
    -0.96924347,
    0.055629876,
    -1.5373845,
    1.875967,
    -0.2039765,
    -0.49861142,
    0.041554686,
    1.0569711,
]);

// Robertson's CIE 1960 Planckian locus table, as in Blender's math_color.cc.
const LOCUS: [(f32, f32, f32, f32); 31] = [
    (0., 0.18006, 0.26352, -0.24341),
    (10., 0.18066, 0.26589, -0.25479),
    (20., 0.18133, 0.26846, -0.26876),
    (30., 0.18208, 0.27119, -0.28539),
    (40., 0.18293, 0.27407, -0.30470),
    (50., 0.18388, 0.27709, -0.32675),
    (60., 0.18494, 0.28021, -0.35156),
    (70., 0.18611, 0.28342, -0.37915),
    (80., 0.18740, 0.28668, -0.40955),
    (90., 0.18880, 0.28997, -0.44278),
    (100., 0.19032, 0.29326, -0.47888),
    (125., 0.19462, 0.30141, -0.58204),
    (150., 0.19962, 0.30921, -0.70471),
    (175., 0.20525, 0.31647, -0.84901),
    (200., 0.21142, 0.32312, -1.0182),
    (225., 0.21807, 0.32909, -1.2168),
    (250., 0.22511, 0.33439, -1.4512),
    (275., 0.23247, 0.33904, -1.7298),
    (300., 0.24010, 0.34308, -2.0637),
    (325., 0.24792, 0.34655, -2.4681),
    (350., 0.25591, 0.34951, -2.9641),
    (375., 0.26400, 0.35200, -3.5814),
    (400., 0.27218, 0.35407, -4.3633),
    (425., 0.28039, 0.35577, -5.3762),
    (450., 0.28863, 0.35714, -6.7262),
    (475., 0.29685, 0.35823, -8.5955),
    (500., 0.30505, 0.35907, -11.324),
    (525., 0.31320, 0.35968, -15.628),
    (550., 0.32129, 0.36011, -23.325),
    (575., 0.32931, 0.36038, -40.770),
    (600., 0.33724, 0.36051, -116.45),
];

fn uv_rgb(temperature: f32, tint: f32) -> Vec3 {
    let mired = (1e6 / temperature).clamp(0., 600.);
    let i = LOCUS.partition_point(|x| x.0 < mired).max(1);
    let (lo, u0, v0, t0) = LOCUS[i - 1];
    let (hi, u1, v1, t1) = LOCUS[i];
    let f = (mired - lo) / (hi - lo);
    let uv = Vec2::new(u0, v0).lerp(Vec2::new(u1, v1), f);
    let isotherm = Vec2::new(1., t0)
        .normalize()
        .lerp(Vec2::new(1., t1).normalize(), f)
        .normalize();
    let uv = uv - isotherm * tint / 3000.;
    let denom = 2. * uv.x - 8. * uv.y + 4.;
    let x = 3. * uv.x / denom;
    let y = 2. * uv.y / denom;
    XYZ_TO_RGB * Vec3::new(x / y, 1., (1. - x - y) / y)
}

fn rgb_uv(rgb: Vec3) -> Option<(f32, f32)> {
    let xyz = XYZ_TO_RGB.inverse() * rgb;
    let uv = Vec2::new(4. * xyz.x, 6. * xyz.y) / xyz.dot(Vec3::new(1., 15., 3.));
    let dist = |&(_, u, v, t): &(f32, f32, f32, f32)| uv.y - v - t * (uv.x - u);
    let i = LOCUS.partition_point(|entry| dist(entry) >= 0.);
    if i == 0 || i == LOCUS.len() {
        return None;
    }
    let low = LOCUS[i - 1];
    let high = LOCUS[i];
    let d0 = dist(&low) / (1. + low.3 * low.3).sqrt();
    let d1 = dist(&high) / (1. + high.3 * high.3).sqrt();
    let f = d0 / (d0 - d1);
    let target = Vec2::new(low.1, low.2).lerp(Vec2::new(high.1, high.2), f);
    let tint = (uv - target).length() * 3000.;
    if !tint.is_finite() || tint > 150. {
        return None;
    }
    Some((
        1e6 / (low.0 * (1. - f) + high.0 * f),
        if uv.x < target.x { tint } else { -tint },
    ))
}

fn sockets<'a>(node: Record<'a>, path: &str) -> Result<Option<[Record<'a>; 2]>> {
    let identifiers = match (node.string("idname"), path) {
        ("CompositorNodeColorBalance", "input_whitepoint") => ["Input Temperature", "Input Tint"],
        ("CompositorNodeColorBalance", "output_whitepoint") => {
            ["Output Temperature", "Output Tint"]
        }
        _ => return Ok(None),
    };
    let socket = |id| {
        node.list("inputs")
            .find(|s| s.string("identifier") == id)
            .and_then(|s| s.follow("default_value"))
            .ok_or_else(|| ShimError::missing("missing Color Balance whitepoint socket"))
    };
    Ok(Some([socket(identifiers[0])?, socket(identifiers[1])?]))
}

pub(super) fn get(node: Record<'_>, path: &str) -> Result<Option<Value>> {
    Ok(sockets(node, path)?
        .map(|[temp, tint]| json!(uv_rgb(temp.float("value"), tint.float("value")).to_array())))
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let Some([temp, tint]) = sockets(e.value(h)?, path)? else {
        return Ok(false);
    };
    let rgb = value
        .as_array()
        .filter(|a| a.len() == 3)
        .ok_or_else(|| ShimError::value("expected an RGB whitepoint"))?;
    let mut color = [0.; 3];
    for (dst, channel) in color.iter_mut().zip(rgb) {
        *dst = channel
            .as_f64()
            .map(|v| v.clamp(0., f32::MAX as f64) as f32)
            .ok_or_else(|| ShimError::value("expected numeric RGB channels"))?;
    }
    if let Some((temperature, cast)) = rgb_uv(Vec3::from_array(color)) {
        let t = Key::data(h.owner(), temp.old());
        let c = Key::data(h.owner(), tint.old());
        e.edit(|edit| {
            edit.floats(t, "value", &[temperature])?;
            edit.floats(c, "value", &[cast])
        })?;
    }
    Ok(true)
}
