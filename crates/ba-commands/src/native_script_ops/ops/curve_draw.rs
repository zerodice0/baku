use super::armature_edit::{FINISHED, boolean, reject_extra};
use super::{Handle, Map, NativeEngine, Rna, ShimError, Targets, Value, choice, number};
use ba_core::dom::{LegacyEditPoint as Point, LegacyEditSpline as Spline, fit_draw_stroke};
use glam::Vec3;
use std::f32::consts::PI;

fn has_attr(e: &NativeEngine, data: Handle, name: &str) -> Rna<bool> {
    Ok(e.value(data)?.array("geometry.attribute_storage.dna_attributes").any(|a| a.string("name") == name))
}

fn fill_float(e: &mut NativeEngine, data: Handle, name: &str, prefix: usize, width: usize, values: impl IntoIterator<Item=f32>) -> Rna<()> {
    let mut all = if has_attr(e, data, name)? { e.curves_attribute_get_floats(data, name, width)? } else { Vec::new() };
    if prefix * width > width && all.len() == width {
        all = all.repeat(prefix);
    }
    all.resize(prefix * width, 0.);
    all.extend(values);
    e.curves_attribute_set_floats(data, name, "POINT", width, &all)
}

fn modern_draw(e: &mut NativeEngine, data: Handle, points: &[Point], kind: u8, cyclic: bool) -> Rna<()> {
    let curve_count = e.curves_curve_count(data)?;
    let point_count = e.curves_point_count(data)?;
    let mut kinds = e.curves_int_attribute(data, "curve_type", "CURVE", 0)?;
    let existing_handles = kinds.contains(&2);
    let mut cycles = e.curves_int_attribute(data, "cyclic", "CURVE", 0)?;
    let cyclic_attr = has_attr(e, data, "cyclic")?;
    let fitted = kind != 1;
    let mut orders = if fitted { e.curves_int_attribute(data, "nurbs_order", "CURVE", 4)? } else { Vec::new() };
    let mut knots = if fitted { e.curves_int_attribute(data, "knots_mode", "CURVE", 0)? } else { Vec::new() };
    let mut handle_types = if kind == 2 {
        [e.curves_int_attribute(data, "handle_type_left", "POINT", 0)?, e.curves_int_attribute(data, "handle_type_right", "POINT", 0)?]
    } else { [Vec::new(), Vec::new()] };
    let selection = [".selection", ".selection_handle_left", ".selection_handle_right"];
    e.defer_evaluation(|e| {
        for name in selection {
            if has_attr(e, data, name)? { e.curves_remove_attribute(data, name, false)?; }
        }
        e.api_curves_edit(data, "add", &[points.len()], None)?;
        fill_float(e, data, "position", point_count, 3, points.iter().flat_map(|p| p.co.to_array()))?;
        fill_float(e, data, "radius", point_count, 1, points.iter().map(|p| p.radius))?;
        kinds.push(kind);
        e.curves_attribute_set_i8(data, "curve_type", true, kinds)?;
        if cyclic || cyclic_attr {
            cycles.push(u8::from(cyclic));
            e.curves_bool_attribute_set(data, "cyclic", true, cycles)?;
        }
        if kind == 2 {
            for (i, (name, mut types)) in ["left", "right"].into_iter().zip(handle_types.iter_mut().map(std::mem::take)).enumerate() {
                fill_float(e, data, &format!("handle_{name}"), point_count, 3, points.iter().flat_map(|p| p.handles[i].to_array()))?;
                types.extend(points.iter().map(|p| p.handle_types[i] as u8));
                e.curves_attribute_set_i8(data, &format!("handle_type_{name}"), false, types)?;
            }
        }
        if kind == 3 {
            let mut weights = if has_attr(e, data, "nurbs_weight")? { e.curves_attribute_get_floats(data, "nurbs_weight", 1)? } else { vec![1.; point_count] };
            if weights.len() == 1 && point_count > 1 { weights.resize(point_count, weights[0]); }
            weights.resize(point_count, 1.);
            weights.resize(point_count + points.len(), 1.);
            e.curves_attribute_set_floats(data, "nurbs_weight", "POINT", 1, &weights)?;
        }
        if fitted {
            orders.push(if kind == 3 { 4 } else { 0 });
            knots.push(if kind == 3 { if cyclic { 2 } else { 3 } } else { 0 });
            e.curves_attribute_set_i8(data, "nurbs_order", true, orders)?;
            e.curves_attribute_set_i8(data, "knots_mode", true, knots)?;
        }
        for (i, name) in selection.into_iter().enumerate() {
            if i == 0 || kind == 2 || existing_handles {
                let mut values = vec![0; curve_count];
                values.push(u8::from(i == 0 || kind == 2));
                e.curves_bool_attribute_set(data, name, true, values)?;
            }
        }
        Ok(())
    })
}

pub(super) fn draw(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, modern: bool) -> Rna<&'static str> {
    let object = t.active(e).ok_or_else(|| ShimError::invalid("no active curve object"))?;
    let data = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("curve data"))?;
    let raw = e.value(data)?;
    if !modern && raw.ptr("key") != 0 {
        return Err(ShimError::unsupported("curve drawing on legacy shape keys is not supported"));
    }
    if !modern {
        for other in t.selected(e)? {
            let v = e.value(other)?;
            if v.int("mode") & 1 != 0 && matches!(v.int("type"), 2 | 3) && v.ptr("data") != data.old() {
                return Err(ShimError::unsupported("drawing with multiple curve objects in edit mode is not supported"));
            }
        }
    }
    let threshold = number(k, "error_threshold", 0., 0., 10.)?;
    let angle = number(k, "corner_angle", 70f64.to_radians(), 0., PI.into())?;
    let refit = choice(k, "fit_method", "REFIT", &["REFIT", "SPLIT"])? == "REFIT";
    let cyclic = boolean(k, "use_cyclic", true)?;
    let _ = boolean(k, "wait_for_input", true)?;
    let twod = if modern { boolean(k, "is_curve_2d", false)? } else { raw.int("flag") & 1 == 0 };
    let as_nurbs = modern && boolean(k, "bezier_as_nurbs", false)?;
    let paint = e.value(t.scene(e)?)?.follow("toolsettings").and_then(|v| v.field("curve_paint_settings"));
    let bezier = paint.map_or(1, |p| p.int("curve_type")) == 1;
    let use_pressure = paint.is_some_and(|p| p.int("flag") & 2 != 0 || p.float("radius_taper_start") != 0. || p.float("radius_taper_end") != 0.);
    let (min, max) = paint.map_or((0.,1.), |p| (p.float("radius_min"), p.float("radius_max")));
    let radius = |p| if use_pressure { p * (max-min) + min } else { max };
    let stroke = k.get("stroke").and_then(Value::as_array).filter(|v| !v.is_empty())
        .ok_or_else(|| ShimError::value("The \"stroke\" cannot be empty; provide stroke[].location for background drawing"))?;
    if stroke.len() > 65_536 { return Err(ShimError::range("curve drawing exceeds the stroke budget")); }
    let world = super::mesh_edit::object_world_dmat4(e, object)?;
    if world.determinant() == 0. { return Err(ShimError::value("curve object transform is singular")); }
    let inverse = world.as_mat4().inverse();
    let mut samples = Vec::with_capacity(stroke.len());
    for sample in stroke {
        let sample = sample.as_object().ok_or_else(|| ShimError::value("expected a stroke sample object"))?;
        reject_extra(sample, &["name","location","mouse","mouse_event","pressure","size","x_tilt","y_tilt","time","is_start"])?;
        let location = super::vector3(sample, "location")?.ok_or_else(|| ShimError::unsupported("background drawing requires stroke[].location"))?;
        let location: [f32;3] = serde_json::from_value(location).map_err(|err| ShimError::invalid(err.to_string()))?;
        let p = inverse.transform_point3(Vec3::from_array(location));
        let pressure = number(sample, "pressure", 0., 0., 1.)?;
        samples.push([p.x,p.y,p.z,pressure]);
    }
    let point = |co: Vec3, handles, radius, h| Point {
        co, handles, radius, handle_types: [h; 2], selection: [true; 3], hidden: false,
        nurbs_weight: 1., tilt: 0., softbody_weight: 0.,
    };
    let xyz = |p: [f32;4]| Vec3::new(p[0], p[1], p[2]);
    let (kind, cyclic, points): (_, _, Vec<_>) = if bezier {
        let (controls, cyclic) = fit_draw_stroke(&mut samples, use_pressure, threshold, angle, refit, cyclic)?;
        if as_nurbs {
            if controls.len() < 2 { return Err(ShimError::unsupported("bezier_as_nurbs requires two or more fitted points")); }
            let skip = usize::from(!cyclic);
            let take = controls.len()*3 - skip*2;
            let points = controls.into_iter().flat_map(|(v, _)| v).skip(skip).take(take)
                .map(|p| point(xyz(p), [Vec3::ZERO;2], radius(p[3]), 0)).collect();
            (3, cyclic, points)
        } else {
            let points = controls.into_iter().map(|([left, co, right], corner)| {
                point(xyz(co), [xyz(left), xyz(right)], radius(co[3]), if corner { 0 } else { 3 })
            }).collect();
            (2, cyclic, points)
        }
    } else {
        let points = samples.into_iter().map(|[x,y,z,p]| point(Vec3::new(x,y,if twod { 0. } else { z }), [Vec3::ZERO;2], radius(p), 0)).collect::<Vec<_>>();
        (1, modern && cyclic && points.len() > 2, points)
    };
    if modern {
        modern_draw(e,data,&points,kind,cyclic)?;
    } else {
        let raw = e.value(data)?;
        let bezier = kind == 2;
        let spline = Spline {
            kind: i64::from(bezier), size: [points.len(), usize::from(!bezier)],
            flags: [i64::from(cyclic), 0], order: if bezier { [0,0] } else { [4,1] },
            resolution: [raw.int("resolu"), if bezier { raw.int("resolv") } else { 1 }],
            material: 0, smooth: true, points,
        };
        e.legacy_draw_spline(data, &spline)?;
    }
    Ok(FINISHED)
}

