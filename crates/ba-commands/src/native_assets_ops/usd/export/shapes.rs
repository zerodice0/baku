//! Blender's camera, light, curves, point cloud, volume and hair writers.
use super::layer::Value;
use super::{Out, State, matrix_world, mesh, names};
use ba_core::dom::{Handle, NativeEngine, Result as DomResult, ShimError};
use glam::Vec3;
use std::borrow::Cow;
use std::collections::HashSet;

fn data_of(engine: &NativeEngine, object: Handle) -> DomResult<Handle> {
    engine.ptr(object, "data")?.ok_or_else(|| ShimError::missing("object data"))
}

fn scene_number(engine: &NativeEngine, key: &str, fallback: f32) -> f32 {
    engine
        .active_scene()
        .and_then(|scene| engine.get_json(scene, key))
        .ok()
        .and_then(|v| v.as_f64())
        .map_or(fallback, |v| v as f32)
}

pub(super) fn camera(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    let data = data_of(engine, object)?;
    let camera = engine.evaluated_value(data)?;
    let meters = state.options.meters_per_unit as f32;
    let tenth = 100. * meters * scene_number(engine, "unit_settings.scale_length", 1.);
    // `camera_sensor_size_for_render`.
    let size = [
        scene_number(engine, "render.resolution_x", 1920.) * scene_number(engine, "render.pixel_aspect_x", 1.),
        scene_number(engine, "render.resolution_y", 1080.) * scene_number(engine, "render.pixel_aspect_y", 1.),
    ];
    let fit_mode = camera.int("sensor_fit");
    let fit = match fit_mode {
        0 if size[0] >= size[1] => 1,
        0 => 2,
        fit => fit,
    };
    let sensor = if fit_mode == 2 { camera.float("sensor_y") } else { camera.float("sensor_x") };
    let aperture = if fit == 2 {
        [sensor * size[0] / size[1], sensor]
    } else {
        [sensor, sensor * size[1] / size[0]]
    };
    out.attr(None, "projection", "token", Value::Token("perspective".into()), None);
    let float = |out: &mut Out, name: &str, value: f32, fallback: f32| {
        out.sparse(name, "float", Value::Float(value), Value::Float(fallback), time);
    };
    out.attr(None, "focalLength", "float", Value::Float(camera.float("lens") / tenth), time);
    float(out, "horizontalAperture", aperture[0] / tenth, 20.955);
    float(out, "verticalAperture", aperture[1] / tenth, 15.2908);
    float(out, "horizontalApertureOffset", sensor * camera.float("shiftx") / tenth, 0.);
    float(out, "verticalApertureOffset", sensor * camera.float("shifty") / tenth, 0.);
    let clip = [camera.float("clipsta") / meters, camera.float("clipend") / meters];
    out.sparse("clippingRange", "float2", Value::Float2(clip), Value::Float2([1., 1_000_000.]), time);
    if camera.int("dof.flag") & 1 != 0 {
        let focus = engine.value(data)?.follow("dof.focus_object");
        let distance = match focus {
            Some(focus) => {
                let view = matrix_world(engine, object)?;
                let target = engine
                    .items(ba_core::dom::Kind::Object)
                    .into_iter()
                    .find(|o| o.old() == focus.old());
                let target = match target {
                    Some(target) => matrix_world(engine, target)?.w_axis.truncate(),
                    None => glam::DVec3::ZERO,
                };
                let direction = view.z_axis.truncate().normalize_or_zero();
                direction.dot(view.w_axis.truncate() - target).abs() as f32
            }
            None => camera.float("dof.focus_distance"),
        };
        float(out, "fStop", camera.float("dof.aperture_fstop"), 0.);
        float(out, "focusDistance", distance.max(1e-5) / meters, 0.);
    } else {
        float(out, "fStop", 0., 0.);
    }
    Ok(())
}

pub(super) fn light(
    engine: &NativeEngine,
    _state: &mut State,
    object: Handle,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    let data = data_of(engine, object)?;
    let light = engine.evaluated_value(data)?;
    let mode = light.int("mode");
    let kind = light.int("type");
    let float = |out: &mut Out, name: &str, value: f32, fallback: f32| {
        out.sparse(name, "float", Value::Float(value), Value::Float(fallback), time);
    };
    let (size, size_y) = (light.float("area_size"), light.float("area_sizey"));
    let mut extent = None;
    let type_name = match kind {
        4 => match light.int("area_shape") {
            0 | 1 => {
                let height = if light.int("area_shape") == 0 { size } else { size_y };
                float(out, "inputs:width", size, 1.);
                float(out, "inputs:height", height, 1.);
                extent = Some([size / 2., height / 2., 0.]);
                "RectLight"
            }
            shape => {
                let radius = if shape == 4 { size / 2. } else { (size + size_y) / 4. };
                float(out, "inputs:radius", radius, 0.5);
                extent = Some([radius, radius, 0.]);
                "DiskLight"
            }
        },
        1 => {
            float(out, "inputs:angle", (light.float("sun_angle") / 2.).to_degrees(), 0.53);
            "DistantLight"
        }
        _ => {
            let radius = light.float("radius");
            float(out, "inputs:radius", radius, 0.5);
            out.sparse("treatAsPoint", "bool", Value::Bool(radius == 0.), Value::Bool(false), time);
            extent = Some([radius; 3]);
            if kind == 2 {
                out.prim.api("ShapingAPI");
                float(out, "inputs:shaping:cone:angle", light.float("spotsize").to_degrees() / 2., 90.);
                float(out, "inputs:shaping:cone:softness", light.float("spotblend"), 0.);
            }
            "SphereLight"
        }
    };
    out.prim.type_name = type_name;
    let energy = light.float(if light.field("energy_new").is_some() { "energy_new" } else { "energy" });
    // Approximately matches Karma, as Blender's conversion.
    let intensity = if kind == 1 { energy / 4. } else { energy / std::f32::consts::PI };
    float(out, "inputs:intensity", intensity, if kind == 1 { 50_000. } else { 1. });
    float(out, "inputs:exposure", light.float("exposure"), 0.);
    let color = [light.float("r"), light.float("g"), light.float("b")];
    out.sparse("inputs:color", "color3f", Value::Float3(color), Value::Float3([1.; 3]), time);
    let temperature = mode & (1 << 24) != 0;
    out.sparse("inputs:enableColorTemperature", "bool", Value::Bool(temperature), Value::Bool(false), time);
    float(out, "inputs:colorTemperature", light.float("temperature"), 6500.);
    float(out, "inputs:diffuse", light.float("diff_fac"), 1.);
    float(out, "inputs:specular", light.float("spec_fac"), 1.);
    out.sparse("inputs:normalize", "bool", Value::Bool(mode & (1 << 25) == 0), Value::Bool(false), time);
    out.prim.api("ColorSpaceAPI");
    out.attr(None, "colorSpace:name", "token", Value::Token("lin_rec709_scene".into()), None).uniform = true;
    if let Some([x, y, z]) = extent {
        out.attr(None, "extent", "float3[]", Value::Float3s(Cow::Owned(vec![[-x, -y, -z], [x, y, z]])), time);
    }
    Ok(())
}

/// Point control data of one Curves object, ready for USD.
struct Controls {
    positions: Vec<[f32; 3]>,
    radii: Vec<f32>,
    counts: Vec<u32>,
    kinds: Vec<i8>,
    cyclic: Vec<bool>,
    left: Vec<[f32; 3]>,
    right: Vec<[f32; 3]>,
    weights: Vec<f32>,
    orders: Vec<i8>,
    knot_modes: Vec<i8>,
    custom_knots: Vec<f32>,
}

/// `curve_legacy_to_curves` for the splines of a legacy curve.
fn legacy(curve: ba_blend::Value<'_>) -> Controls {
    let mut c = Controls {
        positions: Vec::new(),
        radii: Vec::new(),
        counts: Vec::new(),
        kinds: Vec::new(),
        cyclic: Vec::new(),
        left: Vec::new(),
        right: Vec::new(),
        weights: Vec::new(),
        orders: Vec::new(),
        knot_modes: Vec::new(),
        custom_knots: Vec::new(),
    };
    for nurb in curve.list("nurb") {
        let ty = nurb.int("type") & 7;
        let flag = nurb.int("flagu");
        let start = c.positions.len();
        match ty {
            1 => {
                let count = nurb.int("pntsu").max(0) as usize;
                for t in nurb.array("bezt").take(count) {
                    let v = t.floats::<9>("vec");
                    c.left.push([v[0], v[1], v[2]]);
                    c.positions.push([v[3], v[4], v[5]]);
                    c.right.push([v[6], v[7], v[8]]);
                    c.radii.push(t.float("radius"));
                    c.weights.push(1.);
                }
                c.kinds.push(2);
                c.knot_modes.push(0);
            }
            _ => {
                let count = (nurb.int("pntsu").max(0) * nurb.int("pntsv").max(1)) as usize;
                for p in nurb.array("bp").take(count) {
                    let [x, y, z, w] = p.floats::<4>("vec");
                    c.positions.push([x, y, z]);
                    c.left.push([x, y, z]);
                    c.right.push([x, y, z]);
                    c.radii.push(p.float("radius"));
                    c.weights.push(if ty == 4 { w } else { 1. });
                }
                c.kinds.push(if ty == 4 { 3 } else { 1 });
                // `CU_NURB_ENDPOINT` and `CU_NURB_BEZIER` pick the knot mode.
                c.knot_modes.push(match (flag & 2 != 0, flag & 4 != 0) {
                    (false, false) => 0,
                    (true, false) => 1,
                    (false, true) => 2,
                    (true, true) => 3,
                });
            }
        }
        c.counts.push((c.positions.len() - start) as u32);
        c.cyclic.push(flag & 1 != 0);
        c.orders.push(nurb.int("orderu").clamp(2, 127) as i8);
    }
    c
}

pub(super) fn curves(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    let data = data_of(engine, object)?;
    let value = engine.value(data)?;
    let name = value.id_name();
    let is_legacy = value.ty() != "Curves";
    let c = if is_legacy {
        legacy(engine.evaluated_value(data)?)
    } else {
        let Some(c) = ba_blend::strands::alembic::authored(engine.document(), data.old()) else {
            state.warn(format!("'{name}': its curve data cannot be read"));
            return Ok(());
        };
        Controls {
            positions: c.positions,
            radii: c.radii,
            counts: c.counts,
            kinds: c.kinds,
            cyclic: c.cyclic,
            left: c.left,
            right: c.right,
            weights: c.weights,
            orders: c.orders,
            knot_modes: c.knot_modes,
            custom_knots: c.custom_knots,
        }
    };
    // Blender leaves a bare Xform for mixed types or cyclicity.
    if c.kinds.windows(2).any(|w| w[0] != w[1]) {
        state.warn("Cannot export mixed curve types in the same Curves object".into());
        out.prim.type_name = "";
        return Ok(());
    }
    if c.cyclic.windows(2).any(|w| w[0] != w[1]) {
        state.warn("Cannot export mixed cyclic and non-cyclic curves in the same Curves object".into());
        out.prim.type_name = "";
        return Ok(());
    }
    let kind = c.kinds.first().copied().unwrap_or(if is_legacy { 2 } else { 0 });
    let cyclic = c.cyclic.first().copied().unwrap_or(false);
    let mut points = Vec::new();
    let mut widths = Vec::new();
    let mut counts = Vec::with_capacity(c.counts.len());
    let mut segments = 0usize;
    let mut knots = Vec::new();
    let mut point_weights = Vec::new();
    let mut orders = Vec::new();
    let mut start = 0;
    for (curve, &n) in c.counts.iter().enumerate() {
        let n = n as usize;
        let range = start..start + n;
        start += n;
        let before = points.len();
        match kind {
            2 => {
                for i in range.clone() {
                    points.push(c.positions[i]);
                    if i + 1 < range.end {
                        points.push(c.right[i]);
                        points.push(c.left[i + 1]);
                    }
                }
                if cyclic && n > 0 {
                    points.push(c.right[range.end - 1]);
                    points.push(c.left[range.start]);
                }
                widths.extend(c.radii[range.clone()].iter().map(|r| r * 2.));
                let total = points.len() - before;
                segments += if cyclic { total / 3 } else { total.saturating_sub(4) / 3 + 1 };
            }
            3 => {
                let order = c.orders.get(curve).map_or(4, |&o| usize::from(o.max(2) as u8));
                let repeat = if cyclic { (order - 1).min(n) } else { 0 };
                for i in range.clone().chain(range.start..range.start + repeat) {
                    points.push(c.positions[i]);
                    widths.push(c.radii[i] * 2.);
                    point_weights.push(f64::from(c.weights.get(i).copied().unwrap_or(1.)));
                }
                orders.push(order as i32);
            }
            _ => {
                points.extend_from_slice(&c.positions[range.clone()]);
                widths.extend(c.radii[range.clone()].iter().map(|r| r * 2.));
                segments += if cyclic {
                    n
                } else if kind == 0 {
                    n.saturating_sub(4) + 1
                } else {
                    n.saturating_sub(1)
                };
            }
        }
        counts.push((points.len() - before) as i32);
    }
    let interpolation = if widths.len() == points.len() {
        Some("vertex")
    } else {
        let varying = segments + if cyclic { 0 } else { counts.len() };
        if widths.len() == varying { Some("varying") } else {
            state.warn(format!("'{name}': curve width size not supported for USD interpolation"));
            None
        }
    };
    if kind == 3 {
        out.prim.type_name = "NurbsCurves";
        let source = ba_blend::strands::alembic::CurveControls {
            positions: c.positions.clone(),
            radii: Vec::new(),
            counts: c.counts.clone(),
            kinds: c.kinds.clone(),
            cyclic: c.cyclic.clone(),
            resolution: Vec::new(),
            left: Vec::new(),
            right: Vec::new(),
            weights: c.weights.clone(),
            orders: c.orders.clone(),
            knot_modes: c.knot_modes.clone(),
            custom_knots: c.custom_knots.clone(),
        };
        knots = usd_knots(&source, &orders, cyclic);
        out.attr(None, "knots", "double[]", Value::Doubles(Cow::Owned(knots.clone())), time);
        out.attr(None, "pointWeights", "double[]", Value::Doubles(Cow::Owned(point_weights)), time);
        out.attr(None, "order", "int[]", Value::Ints(Cow::Owned(orders.clone())), time);
    } else {
        let cubic = kind != 1;
        out.attr(None, "type", "token", Value::Token(if cubic { "cubic" } else { "linear" }.into()), None).uniform = true;
        if cubic {
            let basis = if kind == 2 { "bezier" } else { "catmullRom" };
            out.attr(None, "basis", "token", Value::Token(basis.into()), None).uniform = true;
        }
        let wrap = if cyclic {
            "periodic"
        } else if kind == 0 {
            "pinned"
        } else {
            "nonperiodic"
        };
        out.attr(None, "wrap", "token", Value::Token(wrap.into()), None).uniform = true;
    }
    let extent = bounds(&points);
    out.attr(None, "points", "point3f[]", Value::Float3s(Cow::Owned(points)), time);
    out.attr(None, "curveVertexCounts", "int[]", Value::Ints(Cow::Owned(counts)), time);
    out.attr(None, "widths", "float[]", Value::Floats(Cow::Owned(widths)), time).interpolation = interpolation;
    if let Some(extent) = extent {
        out.attr(None, "extent", "float3[]", Value::Float3s(Cow::Owned(extent)), time);
    }
    bind_first(engine, state, object, out)?;
    if !is_legacy && !(cyclic && kind == 3) {
        primvars(engine, state, data, c.positions.len(), c.counts.len(), kind == 2, out, time)?;
    }
    Ok(())
}

/// Blender's NURBS knots, with the end knots USD requires.
fn usd_knots(src: &ba_blend::strands::alembic::CurveControls, orders: &[i32], cyclic: bool) -> Vec<f64> {
    let mut knots = Vec::new();
    let mut custom = 0;
    for (curve, &n) in src.counts.iter().enumerate() {
        let order = orders.get(curve).copied().unwrap_or(4).max(2) as usize;
        let n = n as usize;
        let count = n + order + if cyclic { order - 1 } else { 0 };
        let mode = src.knot_modes.get(curve).copied().unwrap_or(0);
        let mut row = vec![0.0f64; count];
        if mode == 4 {
            // Custom knots are stored for the open curve.
            let stored = (n + order).min(src.custom_knots.len().saturating_sub(custom));
            for (slot, &k) in row.iter_mut().zip(&src.custom_knots[custom..custom + stored]) {
                *slot = f64::from(k);
            }
            custom += n + order;
            if cyclic && stored > 0 {
                let shift = row[stored - 1] - row[order - 1];
                let tail = count - (order - 1);
                for k in 0..order - 1 {
                    row[tail + k] = row[order + k] + shift;
                }
            }
        } else {
            calculate_knots(mode, order, cyclic, &mut row);
        }
        if count >= 3 {
            if cyclic {
                row[0] = row[1] - (row[count - 2] - row[count - 3]);
                row[count - 1] = row[count - 2] + (row[2] - row[1]);
            } else {
                row[0] = row[1];
                row[count - 1] = row[count - 2];
            }
        }
        knots.extend(row);
    }
    knots
}

/// `bke::curves::nurbs::calculate_knots` for the computed modes.
fn calculate_knots(mode: i8, order: usize, cyclic: bool, knots: &mut [f64]) {
    let is_bezier = mode == 2 || mode == 3;
    let is_end = mode == 1 || mode == 3;
    let repeat = if is_bezier { order - 1 } else { 1 };
    let head = if is_end {
        order - usize::from(cyclic)
    } else if is_bezier {
        repeat.min(2)
    } else {
        1
    };
    let tail = if cyclic {
        2 * order - 1
    } else if is_end {
        order
    } else {
        0
    };
    let mut r = head;
    let mut current = 0.;
    let offset = usize::from(is_end && cyclic);
    if offset != 0 {
        knots[0] = current;
        current += 1.;
    }
    let size = knots.len();
    for i in offset..size.saturating_sub(tail) {
        knots[i] = current;
        r = r.saturating_sub(1);
        if r == 0 {
            current += 1.;
            r = repeat;
        }
    }
    let tail_index = size.saturating_sub(tail);
    for i in 0..tail.min(size) {
        knots[tail_index + i] = current + (knots[i] - knots[0]);
    }
}

fn bounds(points: &[[f32; 3]]) -> Option<Vec<[f32; 3]>> {
    let first = *points.first()?;
    let (min, max) = points.iter().fold((first, first), |(mut min, mut max), p| {
        for k in 0..3 {
            min[k] = min[k].min(p[k]);
            max[k] = max[k].max(p[k]);
        }
        (min, max)
    });
    Some(vec![min, max])
}

/// Bind the first non-empty material slot, as curve and hair writers do.
fn bind_first(engine: &NativeEngine, state: &mut State, object: Handle, out: &mut Out) -> DomResult<()> {
    if !state.options.materials {
        return Ok(());
    }
    let slots = mesh::slots(engine, object, None)?;
    if slots.is_empty() {
        return Ok(());
    }
    let mut culled = false;
    if let Some(material) = slots.iter().flatten().next().copied() {
        let path = state.materials.add(engine, material, "", &state.options)?;
        out.prim.api("MaterialBindingAPI");
        out.prim.relate("material:binding", vec![path]);
        culled = engine.get_json(material, "use_backface_culling").ok().and_then(|v| v.as_bool()) == Some(true);
    }
    out.attr(None, "doubleSided", "bool", Value::Bool(!culled), None).uniform = true;
    Ok(())
}

fn srgb_to_linear(v: u8) -> f32 {
    let c = f32::from(v) / 255.;
    if c <= 0.04045 { c / 12.92 } else { ((c + 0.055) / 1.055).powf(2.4) }
}

/// Decode `count` elements of a stored attribute of `AttrType` `data_type`.
fn decode(attribute: &ba_blend::strands::StoredAttribute<'_>, count: usize) -> Option<(&'static str, Value<'static>)> {
    let bytes = attribute.bytes;
    let single = attribute.single;
    let width = match attribute.data_type {
        0 => 1,
        3 | 5 | 9 => 4,
        6 => 8,
        7 => 12,
        8 => 64,
        10 => 16,
        _ => return None,
    };
    let elements = bytes.len() / width;
    if elements == 0 || !single && elements < count {
        return None;
    }
    let at = move |i: usize| &bytes[if single { 0 } else { i * width }..][..width];
    let f = |b: &[u8], k: usize| f32::from_le_bytes([b[4 * k], b[4 * k + 1], b[4 * k + 2], b[4 * k + 3]]);
    Some(match attribute.data_type {
        0 => ("bool[]", Value::Bools(Cow::Owned((0..count).map(|i| at(i)[0] != 0).collect()))),
        3 => ("int[]", Value::Ints(Cow::Owned((0..count).map(|i| f(at(i), 0).to_bits() as i32).collect()))),
        5 => ("float[]", Value::Floats(Cow::Owned((0..count).map(|i| f(at(i), 0)).collect()))),
        6 => ("float2[]", Value::Float2s(Cow::Owned((0..count).map(|i| [f(at(i), 0), f(at(i), 1)]).collect()))),
        7 => (
            "float3[]",
            Value::Float3s(Cow::Owned((0..count).map(|i| [f(at(i), 0), f(at(i), 1), f(at(i), 2)]).collect())),
        ),
        8 => ("matrix4d[]", Value::Matrices((0..count).map(|i| {
            let bytes = at(i);
            std::array::from_fn(|j| f(bytes, (j % 4) * 4 + j / 4) as f64)
        }).collect())),
        9 => (
            "color4f[]",
            Value::Float4s(Cow::Owned(
                (0..count)
                    .map(|i| {
                        let b = at(i);
                        [srgb_to_linear(b[0]), srgb_to_linear(b[1]), srgb_to_linear(b[2]), f32::from(b[3]) / 255.]
                    })
                    .collect(),
            )),
        ),
        _ => (
            "color4f[]",
            Value::Float4s(Cow::Owned((0..count).map(|i| [f(at(i), 0), f(at(i), 1), f(at(i), 2), f(at(i), 3)]).collect())),
        ),
    })
}

/// Generic curve attributes as primvars.
#[allow(clippy::too_many_arguments)]
fn primvars(
    engine: &NativeEngine,
    state: &mut State,
    data: Handle,
    points: usize,
    curves: usize,
    bezier: bool,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    const BUILTIN: &[&str] = &[
        "position", "radius", "resolution", "id", "cyclic", "curve_type", "normal_mode", "handle_left",
        "handle_right", "handle_type_left", "handle_type_right", "knots_mode", "nurbs_order", "nurbs_weight",
    ];
    let attributes = ba_blend::strands::stored_attributes(engine.document(), data.old()).unwrap_or_default();
    for attribute in attributes {
        let name = attribute.name.as_str();
        if name.starts_with('.') || BUILTIN.contains(&name) {
            continue;
        }
        let (count, mode) = match attribute.domain {
            0 => (points, if bezier { "varying" } else { "vertex" }),
            4 => (curves, "uniform"),
            _ => continue,
        };
        let Some((type_name, value)) = decode(&attribute, count) else {
            state.warn(format!("Attribute '{name}' cannot be converted to USD"));
            continue;
        };
        if name == "velocity" {
            if attribute.domain == 0 && type_name == "float3[]" {
                out.attr(None, "velocities", "vector3f[]", value, time);
            }
            continue;
        }
        let type_name = if attribute.domain == 4 && type_name == "float2[]" {
            if !state.options.uvmaps {
                continue;
            }
            "texCoord2f[]"
        } else {
            type_name
        };
        let key = format!("primvars:{}", names::primvar(name, state.options.unicode));
        out.attr(None, &key, type_name, value, time).interpolation = Some(mode);
    }
    Ok(())
}

pub(super) fn points(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    let data = data_of(engine, object)?;
    let name = engine.value(data)?.id_name();
    let Some((positions, radii)) = ba_blend::strands::point_cloud_points(engine.document(), data.old()) else {
        state.warn(format!("'{name}': point cloud has unsupported data"));
        return Ok(());
    };
    let count = positions.len();
    let extent = bounds(&positions);
    out.attr(None, "points", "point3f[]", Value::Float3s(Cow::Owned(positions)), time);
    let widths: Vec<f32> = radii.iter().map(|r| r * 2.).collect();
    if widths.len() == count {
        out.attr(None, "widths", "float[]", Value::Floats(Cow::Owned(widths)), time);
    }
    if let Some(extent) = extent {
        out.attr(None, "extent", "float3[]", Value::Float3s(Cow::Owned(extent)), time);
    }
    let attributes = ba_blend::strands::stored_attributes(engine.document(), data.old()).unwrap_or_default();
    for attribute in attributes {
        let name = attribute.name.as_str();
        if name.starts_with('.') || matches!(name, "position" | "radius") || attribute.domain != 0 {
            continue;
        }
        let Some((type_name, value)) = decode(&attribute, count) else {
            state.warn(format!("Attribute '{name}' cannot be converted to USD"));
            continue;
        };
        match (name, value) {
            ("velocity", value @ Value::Float3s(_)) => {
                out.attr(None, "velocities", "vector3f[]", value, time);
            }
            ("id", Value::Ints(ids)) => {
                let ids = ids.iter().map(|&i| i64::from(i)).collect();
                out.attr(None, "ids", "int64[]", Value::Int64s(Cow::Owned(ids)), time);
            }
            (name, value) => {
                let key = format!("primvars:{}", names::primvar(name, state.options.unicode));
                out.attr(None, &key, type_name, value, time).interpolation = Some("varying");
            }
        }
    }
    Ok(())
}

/// The `.vdb` file of the frame: sequences replace the number before the
/// extension.
fn volume_file(engine: &NativeEngine, data: ba_blend::Value<'_>) -> Option<std::path::PathBuf> {
    let given = data.string("filepath");
    if given.is_empty() {
        return None;
    }
    let expanded = crate::expand_path(given, &engine.file_path()).ok()?;
    let path = std::path::PathBuf::from(expanded);
    if data.int("is_sequence") == 0 {
        return Some(path);
    }
    let stem = path.file_stem()?.to_str()?;
    let digits = stem.len() - stem.trim_end_matches(|c: char| c.is_ascii_digit()).len();
    if digits == 0 {
        return Some(path);
    }
    let duration = data.int("frame_duration");
    let mut frame = i64::from(engine.frame()) - data.int("frame_start") + 1 + data.int("frame_offset");
    if duration > 0 {
        frame = frame.clamp(1, duration);
    }
    let extension = path.extension()?.to_str()?;
    let name = format!("{}{frame:0digits$}.{extension}", &stem[..stem.len() - digits]);
    Some(path.with_file_name(name))
}

/// `path` is the volume prim's own path.
pub(super) fn volume(
    engine: &NativeEngine,
    state: &mut State,
    object: Handle,
    path: &str,
    out: &mut Out,
    time: Option<f64>,
) -> DomResult<()> {
    let data = engine.value(data_of(engine, object)?)?;
    let name = data.id_name();
    let Some(file) = volume_file(engine, data) else {
        return Ok(());
    };
    let grids = match ba_manta::cache::vdb::Archive::open(&file).and_then(|a| a.grid_names()) {
        Ok(grids) => grids,
        Err(error) => {
            state.warn(format!("USD Export: failed to read .vdb file for object '{name}': {error}"));
            return Ok(());
        }
    };
    let asset = if state.options.relative_paths {
        state.materials.relative(&file)
    } else {
        file.display().to_string()
    };
    let mut used = HashSet::new();
    for grid in grids {
        let id = names::unique(state.safe(&grid), &mut used);
        out.child(&id, "OpenVDBAsset");
        out.attr(Some(&id), "fieldName", "token", Value::Token(Cow::Owned(grid)), time);
        out.attr(Some(&id), "filePath", "asset", Value::Asset(Cow::Owned(asset.clone())), time);
        out.prim.relate(&format!("field:{id}"), vec![format!("{path}/{id}")]);
    }
    Ok(())
}

/// Blender's hair writer: one `BasisCurves` per visible hair system.
pub(super) fn hair(engine: &NativeEngine, state: &mut State, object: Handle) -> DomResult<Vec<Out>> {
    let value = engine.value(object)?;
    if value.int("type") != 1 {
        return Ok(Vec::new());
    }
    let mode = if state.options.render { 2 } else { 1 };
    let mut out = Vec::new();
    let mut rest = None;
    let mut evaluated = None;
    let mut used = HashSet::new();
    for modifier in value
        .list("modifiers")
        .filter(|m| m.ty() == "ParticleSystemModifierData" && m.int("modifier.mode") & mode != 0)
    {
        let Some(system) = modifier.follow("psys") else {
            continue;
        };
        let Some(settings) = system.follow("part") else {
            continue;
        };
        // `PART_HAIR`.
        if settings.int("type") != 2 {
            continue;
        }
        if rest.is_none() {
            rest = Some(engine.mesh_read(object)?);
            let mut warnings = Vec::new();
            evaluated = engine.object_polygon_mesh(object, true, &mut warnings)?;
        }
        let Some(rest) = rest.as_ref() else {
            continue;
        };
        let use_stack = settings.int("use_modifier_stack") != 0;
        let emitter = match &evaluated {
            Some(mesh) if use_stack || mesh.positions.len() == rest.positions.len() => mesh,
            _ => rest,
        };
        let label = system.string("name");
        let Some(strands) =
            ba_blend::hair::particle_strands_with_rest(modifier, emitter, rest, !use_stack, 1., false)
        else {
            state.warn(format!("'{}': hair system '{label}' has no evaluated strands", value.id_name()));
            continue;
        };
        let counts: Vec<i32> = strands.offsets.windows(2).map(|w| (w[1] - w[0]) as i32).collect();
        let mut prim = Out::new(names::unique(state.safe(label), &mut used), "BasisCurves");
        // `PART_HAIR_BSPLINE`.
        let bspline = settings.int("flag") & (1 << 1) != 0;
        let basis = if bspline { "bspline" } else { "catmullRom" };
        prim.attr(None, "basis", "token", Value::Token(basis.into()), None).uniform = true;
        prim.attr(None, "type", "token", Value::Token("cubic".into()), None).uniform = true;
        if !bspline {
            prim.attr(None, "wrap", "token", Value::Token("pinned".into()), None).uniform = true;
        }
        let extent = bounds(&strands.positions);
        prim.attr(None, "points", "point3f[]", Value::Float3s(Cow::Owned(strands.positions)), None);
        prim.attr(None, "curveVertexCounts", "int[]", Value::Ints(Cow::Owned(counts)), None);
        if let Some(extent) = extent {
            prim.attr(None, "extent", "float3[]", Value::Float3s(Cow::Owned(extent)), None);
        }
        let slots = mesh::slots(engine, object, None)?;
        let slot = usize::try_from(settings.int("omat") - 1).ok();
        if let Some(material) = slot.and_then(|s| slots.get(s)).copied().flatten() {
            let color = crate::native_assets_ops::scene::floats::<4>(engine.get_json(material, "diffuse_color").ok())
                .map_or([0.8; 3], |c| [c[0], c[1], c[2]]);
            prim.attr(None, "primvars:displayColor", "color3f[]", Value::Float3s(Cow::Owned(vec![Vec3::from_array(color).to_array()])), None);
            if state.options.materials {
                let path = state.materials.add(engine, material, "", &state.options)?;
                prim.prim.api("MaterialBindingAPI");
                prim.prim.relate("material:binding", vec![path]);
            }
        }
        out.push(prim);
    }
    Ok(out)
}
