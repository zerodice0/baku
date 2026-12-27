//! Cameras, lights, the dome light's world, volumes and point instancers.
use super::values::{self, Column};
use super::{Reading, geometry::Attribute};
use glam::DMat4;
use openusd::{usd::Prim, vt::Value};
use std::f64::consts::PI;

#[derive(Default)]
pub(super) struct Camera {
    /// RNA values set at creation.
    pub values: Vec<(&'static str, serde_json::Value)>,
    /// Keyed RNA paths.
    pub animation: Vec<(&'static str, Vec<(f64, f32)>)>,
}

fn pair(value: &Value) -> Option<[f32; 2]> {
    values::vec2(value)
}

/// The value at time 0 with the schema fallback, and the samples when keyed.
fn channel(prim: &Prim, name: &str, fallback: f32) -> Result<(f32, Vec<(f64, f32)>), String> {
    let attr = prim.attribute(name);
    let value = values::value(&attr)?.as_ref().and_then(values::scalar).map_or(fallback, |v| v as f32);
    let mut samples = Vec::new();
    if values::varies(&attr) {
        for time in values::samples(&attr)? {
            if let Some(v) = values::at(&attr, time)?.as_ref().and_then(values::scalar) {
                samples.push((time, v as f32));
            }
        }
    }
    Ok((value, samples))
}

fn scaled(samples: &[(f64, f32)], factor: f32) -> Vec<(f64, f32)> {
    samples.iter().map(|&(t, v)| (t, v * factor)).collect()
}

const APERTURES: [(&str, f32); 4] = [
    ("horizontalAperture", 20.955),
    ("verticalAperture", 15.2908),
    ("horizontalApertureOffset", 0.0),
    ("verticalApertureOffset", 0.0),
];

pub(super) fn camera(prim: &Prim, reading: &Reading<'_>) -> Result<Camera, String> {
    // Camera lengths are in tenths of a stage unit.
    let tenth = (100.0 * reading.metres_per_unit) as f32;
    let scale = reading.scene_scale;
    let mut camera = Camera::default();
    let (focal, samples) = channel(prim, "focalLength", 50.0)?;
    camera.values.push(("lens", (focal * tenth).into()));
    if !samples.is_empty() {
        camera.animation.push(("lens", scaled(&samples, tenth)));
    }
    let (focus, samples) = channel(prim, "focusDistance", 0.0)?;
    camera.values.push(("dof.focus_distance", (focus * scale).into()));
    if !samples.is_empty() {
        camera.animation.push(("dof.focus_distance", scaled(&samples, scale)));
    }
    let (fstop, samples) = channel(prim, "fStop", 0.0)?;
    camera.values.push(("dof.aperture_fstop", fstop.into()));
    camera.values.push(("dof.use_dof", (fstop != 0.0).into()));
    if !samples.is_empty() {
        camera.animation.push(("dof.aperture_fstop", samples.clone()));
        camera.animation.push((
            "dof.use_dof",
            samples.iter().map(|&(t, v)| (t, f32::from(u8::from(v != 0.0)))).collect(),
        ));
    }
    let clip_attr = prim.attribute("clippingRange");
    let clamp = |[near, far]: [f32; 2]| [(near * scale).max(1e-6), far * scale];
    let [near, far] = clamp(values::value(&clip_attr)?.as_ref().and_then(pair).unwrap_or([1.0, 1_000_000.0]));
    camera.values.push(("clip_start", near.into()));
    camera.values.push(("clip_end", far.into()));
    if values::varies(&clip_attr) {
        let mut starts = Vec::new();
        let mut ends = Vec::new();
        for time in values::samples(&clip_attr)? {
            if let Some(range) = values::at(&clip_attr, time)?.as_ref().and_then(pair) {
                let [near, far] = clamp(range);
                starts.push((time, near));
                ends.push((time, far));
            }
        }
        camera.animation.push(("clip_start", starts));
        camera.animation.push(("clip_end", ends));
    }
    let attrs = APERTURES.map(|(name, _)| prim.attribute(name));
    let read = |time: Option<f64>| -> Result<[f32; 4], String> {
        let mut out = APERTURES.map(|(_, fallback)| fallback);
        for (slot, attr) in out.iter_mut().zip(&attrs) {
            let value = match time {
                Some(t) => values::at(attr, t)?,
                None => values::value(attr)?,
            };
            if let Some(v) = value.as_ref().and_then(values::scalar) {
                *slot = v as f32;
            }
        }
        Ok(out)
    };
    let fit = |[h, v, x, y]: [f32; 4]| {
        let (sx, sy) = (h * tenth, v * tenth);
        let size = sx.max(sy);
        (sx, sy, h >= v, x * tenth / size, y * tenth / size)
    };
    let [h, v, x, y] = read(None)?;
    let (sx, sy, horizontal, shift_x, shift_y) = fit([h, v, x, y]);
    camera.values.extend([
        ("sensor_width", sx.into()),
        ("sensor_height", sy.into()),
        ("sensor_fit", if horizontal { "HORIZONTAL" } else { "VERTICAL" }.into()),
        ("shift_x", shift_x.into()),
        ("shift_y", shift_y.into()),
    ]);
    let sized = values::varies(&attrs[0]) || values::varies(&attrs[1]);
    if sized || values::varies(&attrs[2]) || values::varies(&attrs[3]) {
        let mut times = Vec::new();
        for attr in &attrs {
            times.extend(values::samples(attr)?);
        }
        times.sort_by(f64::total_cmp);
        times.dedup();
        let mut curves: [Vec<(f64, f32)>; 5] = Default::default();
        for time in times {
            let (sx, sy, horizontal, x, y) = fit(read(Some(time))?);
            let vertical = f32::from(u8::from(!horizontal));
            for (curve, value) in curves.iter_mut().zip([sx, sy, 1.0 + vertical, x, y]) {
                curve.push((time, value));
            }
        }
        let [width, height, sensor_fit, x, y] = curves;
        if sized {
            camera.animation.extend([("sensor_width", width), ("sensor_height", height), ("sensor_fit", sensor_fit)]);
        }
        camera.animation.extend([("shift_x", x), ("shift_y", y)]);
    }
    let perspective = values::token(prim, "projection")?.is_none_or(|p| p == "perspective");
    camera.values.push(("type", if perspective { "PERSP" } else { "ORTHO" }.into()));
    if !perspective {
        camera.values.push(("ortho_scale", h.max(v).into()));
    }
    Ok(camera)
}

#[derive(Default)]
pub(super) struct Light {
    pub values: Vec<(&'static str, serde_json::Value)>,
}

fn light_number(prim: &Prim, name: &str, fallback: f32) -> Result<f32, String> {
    Ok(values::number(prim, &format!("inputs:{name}"))?.map_or(fallback, |v| v as f32))
}

fn flag(prim: &Prim, name: &str) -> Result<bool, String> {
    Ok(values::number(prim, name)?.is_some_and(|v| v != 0.0))
}

fn light_color(prim: &Prim) -> Result<[f32; 3], String> {
    let attr = prim.attribute("inputs:color");
    let mut color = values::value(&attr)?
        .as_ref()
        .and_then(values::vec3)
        .map_or([1.0; 3], |c| c.map(|v| v as f32));
    if values::srgb_encoded(&attr) {
        color = color.map(values::linear);
    }
    Ok(color)
}

pub(super) fn light(prim: &Prim, type_name: &str, reading: &Reading<'_>) -> Result<Light, String> {
    let mut light = Light::default();
    let v = &mut light.values;
    let mut sun = false;
    match type_name {
        "DiskLight" => {
            v.extend([
                ("type", "AREA".into()),
                ("shape", "DISK".into()),
                ("size", (light_number(prim, "radius", 0.5)? * 2.0).into()),
            ]);
        }
        "RectLight" => {
            v.extend([
                ("type", "AREA".into()),
                ("shape", "RECTANGLE".into()),
                ("size", light_number(prim, "width", 1.0)?.into()),
                ("size_y", light_number(prim, "height", 1.0)?.into()),
            ]);
        }
        "SphereLight" => {
            let radius = if flag(prim, "treatAsPoint")? { 0.0 } else { light_number(prim, "radius", 0.5)? };
            let cone = prim.attribute("inputs:shaping:cone:angle");
            if values::authored(&cone) {
                let angle = light_number(prim, "shaping:cone:angle", 90.0)?;
                v.extend([
                    ("type", "SPOT".into()),
                    ("spot_size", (angle.to_radians() * 2.0).min(std::f32::consts::PI).into()),
                    ("spot_blend", light_number(prim, "shaping:cone:softness", 0.0)?.clamp(0.0, 1.0).into()),
                ]);
            } else {
                v.push(("type", "POINT".into()));
            }
            v.push(("shadow_soft_size", radius.into()));
        }
        "DistantLight" => {
            sun = true;
            v.extend([
                ("type", "SUN".into()),
                ("angle", (light_number(prim, "angle", 0.53)? * 2.0).to_radians().into()),
            ]);
        }
        _ => v.push(("type", "POINT".into())),
    }
    let intensity = light_number(prim, "intensity", if sun { 50_000.0 } else { 1.0 })?;
    let energy = if sun { intensity * 4.0 } else { (f64::from(intensity) * PI) as f32 };
    v.extend([
        ("energy", (energy * reading.options.light_intensity_scale).into()),
        ("exposure", light_number(prim, "exposure", 0.0)?.into()),
        ("color", serde_json::json!(light_color(prim)?)),
        ("use_temperature", flag(prim, "inputs:enableColorTemperature")?.into()),
        ("temperature", light_number(prim, "colorTemperature", 6500.0)?.into()),
        ("diffuse_factor", light_number(prim, "diffuse", 1.0)?.into()),
        ("specular_factor", light_number(prim, "specular", 1.0)?.into()),
        ("normalize", flag(prim, "inputs:normalize")?.into()),
    ]);
    Ok(light)
}

pub(super) struct Dome {
    pub strength: f32,
    pub color: Option<[f32; 3]>,
    /// The environment image and the mapping rotation, when textured.
    pub texture: Option<(Option<usize>, [f32; 3])>,
}

/// `get_authored_value` with the attribute names of older USD.
fn authored_attribute(prim: &Prim, name: &str) -> Option<openusd::usd::Attribute> {
    [format!("inputs:{name}"), name.to_owned()]
        .iter()
        .map(|n| prim.attribute(n.as_str()))
        .find(values::authored)
}

pub(super) fn dome(
    prim: &Prim,
    type_name: &str,
    world: DMat4,
    reading: &mut Reading<'_>,
) -> Result<Dome, String> {
    let intensity = match authored_attribute(prim, "intensity") {
        Some(a) => values::value(&a)?.as_ref().and_then(values::scalar).unwrap_or(1.0),
        None => 1.0,
    };
    let color = match authored_attribute(prim, "color") {
        Some(a) => values::value(&a)?.as_ref().and_then(values::vec3).map(|c| {
            let c = c.map(|v| v as f32);
            if values::srgb_encoded(&a) { c.map(values::linear) } else { c }
        }),
        None => None,
    };
    let pole = if type_name == "DomeLight" {
        "Y".to_owned()
    } else {
        match authored_attribute(prim, "poleAxis") {
            Some(a) => values::value(&a)?.as_ref().and_then(values::text).unwrap_or_else(|| "scene".into()),
            None => "scene".into(),
        }
    };
    let texture = match authored_attribute(prim, "texture:file") {
        Some(attr) => {
            let image = reading.materials.texture(&reading.source, &attr, "sRGB", &mut reading.warnings)?;
            let z_up = !reading.y_up;
            let adjust = if z_up && matches!(pole.as_str(), "Z" | "scene") || reading.y_up && pole == "Z" {
                DMat4::from_rotation_y(PI / 2.0)
            } else if reading.y_up {
                DMat4::from_rotation_x(PI / 2.0)
            } else {
                DMat4::IDENTITY
            };
            let m = adjust
                * world
                * DMat4::from_rotation_x(-PI / 2.0)
                * DMat4::from_rotation_z(-PI / 2.0);
            let [rotation, _] = super::euler_xyz(super::skel::decompose(m).1);
            Some((image, (-rotation).as_vec3().to_array()))
        }
        None => None,
    };
    Ok(Dome {
        strength: intensity as f32 * reading.options.light_intensity_scale,
        color,
        texture,
    })
}

#[derive(Default)]
pub(super) struct Volume {
    pub filepath: String,
    /// `frame_start`, `frame_duration`, `frame_offset` of a sequence.
    pub sequence: Option<[i32; 3]>,
}

/// `BLI_path_sequence_decode`: the last number before the extension.
fn sequence_number(path: &str) -> i32 {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(stem, _)| stem);
    let end = stem.rfind(|c: char| c.is_ascii_digit()).map_or(0, |i| i + 1);
    let start = stem[..end].rfind(|c: char| !c.is_ascii_digit()).map_or(0, |i| i + 1);
    stem[start..end].parse().unwrap_or(0)
}

pub(super) fn volume(prim: &Prim, reading: &mut Reading<'_>) -> Result<Volume, String> {
    let mut volume = Volume::default();
    let mut fields = prim
        .authored_relationships_in_namespace("field")
        .map_err(|e| e.to_string())?;
    fields.sort_by(|a, b| a.name().cmp(b.name()));
    for rel in fields {
        let Some(path) = rel.forwarded_targets().map_err(|e| e.to_string())?.into_iter().next() else {
            continue;
        };
        let field = reading.source.stage.prim(path).map_err(|e| e.to_string())?;
        if !super::material::is_type(&field, "OpenVDBAsset")? {
            continue;
        }
        let attr = field.attribute("filePath");
        if !values::authored(&attr) {
            continue;
        }
        let Some(Value::AssetPath(asset)) = values::value(&attr)? else { continue };
        volume.filepath = match reading.source.asset(asset.resolved_path(), asset.asset_path()) {
            Some(super::material::Asset::File(path)) => path.to_string_lossy().into_owned(),
            Some(super::material::Asset::Packaged { display, .. }) => display,
            None => String::new(),
        };
        if values::varies(&attr) {
            let times = values::samples(&attr)?;
            if let (Some(&first), Some(&last)) = (times.first(), times.last()) {
                let (start, end) = (first as i32, last as i32);
                volume.sequence = Some([start, end - start + 1, sequence_number(&volume.filepath) - 1]);
            }
        }
    }
    Ok(volume)
}

#[derive(Default)]
pub(super) struct Instancer {
    pub count: usize,
    pub attributes: Vec<Attribute>,
    /// Per prototype relationship target, the objects read from it.
    pub prototypes: Vec<Vec<usize>>,
    pub varies: bool,
}

const INSTANCER_ATTRIBUTES: [&str; 6] =
    ["positions", "scales", "orientations", "protoIndices", "ids", "invisibleIds"];

pub(super) fn instancer(prim: &Prim) -> Result<Instancer, String> {
    let read = |name: &str| values::get(prim, name);
    let positions = read("positions")?.and_then(values::float3s).unwrap_or_default();
    let count = positions.len();
    let scales = read("scales")?.and_then(values::float3s).unwrap_or_default();
    let orientations = read("orientations")?.and_then(values::quats).unwrap_or_default();
    let ids = read("ids")?.and_then(values::ints).unwrap_or_default();
    let indices = read("protoIndices")?.and_then(values::ints).unwrap_or_default();
    let mut hidden: std::collections::HashSet<i64> = match read("invisibleIds")? {
        Some(Value::Int64Vec(v)) => v.into_iter().collect(),
        Some(v) => values::ints(v).unwrap_or_default().into_iter().map(i64::from).collect(),
        None => Default::default(),
    };
    if let Ok(Some(Value::Int64ListOp(op))) = prim.metadata::<Value>("inactiveIds") {
        let listed = [op.explicit_items(), op.added_items(), op.prepended_items(), op.appended_items()];
        hidden.extend(listed.iter().flat_map(|items| items.iter().copied()));
    }
    let point = |name: &str, column| Attribute { name: name.into(), curve: false, column };
    let mask = (0..count)
        .map(|i| {
            let id = ids.get(i).map_or(i as i64, |&v| i64::from(v));
            i32::from(!hidden.contains(&id))
        })
        .collect();
    let mut attributes = vec![
        point("position", Column::Float3(positions)),
        point("scale", Column::Float3((0..count).map(|i| scales.get(i).copied().unwrap_or([1.0; 3])).collect())),
        point(
            "orientation",
            Column::Quat((0..count).map(|i| orientations.get(i).copied().unwrap_or([1.0, 0.0, 0.0, 0.0])).collect()),
        ),
    ];
    if !ids.is_empty() {
        attributes.push(point("id", Column::Int((0..count).map(|i| ids.get(i).copied().unwrap_or(0)).collect())));
    }
    attributes.push(point(
        "proto_index",
        Column::Int((0..count).map(|i| indices.get(i).copied().unwrap_or(0)).collect()),
    ));
    attributes.push(point("mask", Column::Bool(mask)));
    Ok(Instancer {
        count,
        attributes,
        prototypes: Vec::new(),
        varies: INSTANCER_ATTRIBUTES.iter().any(|n| values::varies(&prim.attribute(*n))),
    })
}
