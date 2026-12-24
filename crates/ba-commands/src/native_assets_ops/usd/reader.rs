use super::{CameraData, Geometry, LightData, Node, geometry, shading::Materials, xform};
use crate::native_assets_ops::model::{
    Camera, Light, LightKind, Model, Projection, Target, rows, y_up_to_z_up,
};
use glam::{DMat4, Mat4};
use openusd::{
    sdf,
    usd::{Prim, PrimPredicate, Stage, TimeCode},
    vt::Value,
};
use std::collections::HashMap;

pub(super) fn at(prim: &Prim, key: &str, time: TimeCode) -> Result<Option<Value>, String> {
    prim.attribute(key)
        .get_at(time)
        .map_err(|e| format!("{}.{key}: {e}", prim.path()))
}

pub(super) fn scalar(value: Value) -> Option<f64> {
    match value {
        Value::Float(v) => Some(v.into()),
        Value::Double(v) => Some(v),
        Value::Half(v) => Some(v.to_f64()),
        Value::Int(v) => Some(v.into()),
        Value::Bool(v) => Some(if v { 1. } else { 0. }),
        _ => None,
    }
}

pub(super) fn vec2(value: Value) -> Option<[f64; 2]> {
    Some(match value {
        Value::Vec2d(v) => [v.x, v.y],
        Value::Vec2f(v) => [v.x.into(), v.y.into()],
        Value::Vec2h(v) => [v.x.to_f64(), v.y.to_f64()],
        _ => return None,
    })
}

pub(super) fn vec3(value: Value) -> Option<[f64; 3]> {
    Some(match value {
        Value::Vec3d(v) => [v.x, v.y, v.z],
        Value::Vec3f(v) => [v.x.into(), v.y.into(), v.z.into()],
        Value::Vec3h(v) => [v.x.to_f64(), v.y.to_f64(), v.z.to_f64()],
        _ => return None,
    })
}

pub(super) fn number(prim: &Prim, key: &str, time: TimeCode) -> Result<Option<f64>, String> {
    Ok(at(prim, key, time)?.and_then(scalar))
}

fn text(value: Value) -> Option<String> {
    match value {
        Value::Token(t) => Some(t.as_str().into()),
        Value::String(t) => Some(t),
        _ => None,
    }
}

pub(super) fn token(prim: &Prim, key: &str, time: TimeCode) -> Result<Option<String>, String> {
    let attr = prim.attribute(key);
    let Some(value) = attr.get_at::<Value>(time).map_err(|e| e.to_string())? else {
        if let Some(source) = attr
            .connections()
            .map_err(|e| e.to_string())?
            .into_iter()
            .next()
        {
            let source = prim.stage().attribute(source).map_err(|e| e.to_string())?;
            return source
                .get_at::<Value>(time)
                .map(|v| v.and_then(text))
                .map_err(|e| e.to_string());
        }
        return Ok(None);
    };
    Ok(text(value))
}

fn camera(
    prim: &Prim,
    time: TimeCode,
    name: String,
    world: Mat4,
    metres: f64,
) -> Result<(Camera, CameraData), String> {
    let field =
        |name, fallback| Ok::<_, String>(number(prim, name, time)?.unwrap_or(fallback) as f32);
    let focal = field("focalLength", 50.)?;
    let horizontal = field("horizontalAperture", 20.955)?;
    let vertical = field("verticalAperture", 15.2908)?;
    let offset = [
        field("horizontalApertureOffset", 0.)?,
        field("verticalApertureOffset", 0.)?,
    ];
    let clip = at(prim, "clippingRange", time)?
        .and_then(vec2)
        .unwrap_or([1., 1_000_000.]);
    let focal = focal.max(f32::EPSILON);
    let width = horizontal.max(f32::EPSILON);
    let height = vertical.max(f32::EPSILON);
    let unit = metres as f32;
    let ortho = token(prim, "projection", time)?.as_deref() == Some("orthographic");
    let projection = if ortho {
        Projection::Orthographic {
            xmag: width * unit / 20.,
            ymag: height * unit / 20.,
        }
    } else {
        Projection::Perspective {
            yfov: 2. * (height / (2. * focal)).atan(),
        }
    };
    Ok((
        Camera {
            name,
            transform: rows(world),
            projection,
            near: (clip[0] * metres) as f32,
            far: Some((clip[1] * metres) as f32),
        },
        CameraData {
            focal: focal * unit * 100.,
            sensor: [width * unit * 100., height * unit * 100.],
            shift: offset.map(|v| v / width.max(height)),
            focus: field("focusDistance", 0.)? * unit,
            f_stop: field("fStop", 0.)?,
        },
    ))
}

fn light(
    prim: &Prim,
    time: TimeCode,
    name: String,
    world: Mat4,
    schema: &str,
    metres: f64,
) -> Result<(Light, LightData), String> {
    let field = |key: &str, fallback| -> Result<f32, String> {
        let n = match number(prim, &format!("inputs:{key}"), time)? {
            Some(n) => n,
            None => number(prim, key, time)?.unwrap_or(fallback),
        };
        Ok(n as f32)
    };
    let spot = number(prim, "inputs:shaping:cone:angle", time)?;
    let softness = field("shaping:cone:softness", 0.)?.clamp(0., 1.);
    let half = (spot.unwrap_or(90.).clamp(0.5, 90.) as f32).to_radians();
    let unit = metres as f32;
    let kind = match schema {
        "DistantLight" => LightKind::Sun,
        "RectLight" | "DiskLight" => LightKind::Area,
        _ if spot.is_some() => LightKind::Spot {
            inner: half * (1. - softness.max(1e-6)),
            outer: half,
        },
        _ => LightKind::Point,
    };
    let color = at(prim, "inputs:color", time)?
        .or(at(prim, "color", time)?)
        .and_then(vec3)
        .unwrap_or([1.; 3]);
    let value = field("intensity", 1.)?;
    let energy = value
        * if kind == LightKind::Sun {
            4.
        } else {
            std::f32::consts::PI
        };
    let color = color.map(|c| c as f32);
    let radius = field("radius", 0.5)? * unit;
    Ok((
        Light {
            name,
            transform: rows(world),
            kind,
            color,
            intensity: energy
                * if kind == LightKind::Sun {
                    683.
                } else {
                    683. / (4. * std::f32::consts::PI)
                },
            range: None,
        },
        LightData {
            shape: if schema == "DiskLight" {
                "DISK"
            } else {
                "RECTANGLE"
            },
            size: if schema == "DiskLight" {
                [2. * radius; 2]
            } else {
                [field("width", 1.)? * unit, field("height", 1.)? * unit]
            },
            radius: if field("treatAsPoint", 0.)? != 0. {
                0.
            } else {
                radius
            },
            angle: (2. * field("angle", 0.53)?).to_radians(),
            spread: 2. * half,
            normalize: field("normalize", 0.)? != 0.,
            exposure: field("exposure", 0.)?,
            use_temperature: field("enableColorTemperature", 0.)? != 0.,
            temperature: field("colorTemperature", 6500.)?,
            diffuse: field("diffuse", 1.)?,
            specular: field("specular", 1.)?,
        },
    ))
}

pub(super) fn read(
    stage: &Stage,
    registry: &sdf::LayerRegistry,
    fps: f32,
) -> Result<Model, String> {
    let mut paths = Vec::new();
    stage
        .traverse(PrimPredicate::DEFAULT_PROXIES, |p| {
            if !p.is_abs_root() {
                paths.push(p.clone());
            }
        })
        .map_err(|e| format!("USD composition: {e}"))?;
    let metre_per_unit = stage
        .stage_metadata("metersPerUnit")
        .map_err(|e| e.to_string())?
        .and_then(scalar)
        .unwrap_or(0.01);
    if !metre_per_unit.is_finite() || metre_per_unit <= 0. {
        return Err("invalid USD metersPerUnit".into());
    }
    let up = stage
        .stage_metadata("upAxis")
        .map_err(|e| e.to_string())?
        .and_then(text)
        .unwrap_or_else(|| "Y".into());
    let axis = match up.as_str() {
        "Y" => y_up_to_z_up().as_dmat4(),
        "Z" => DMat4::IDENTITY,
        _ => return Err(format!("invalid USD upAxis '{up}'")),
    };
    let initial = if stage.has_authored_time_code_range() {
        TimeCode::new(stage.start_time_code())
    } else {
        TimeCode::EARLIEST
    };
    let tps = stage.time_codes_per_second();
    let rate = if tps.is_finite() && tps > 0. && fps.is_finite() && fps > 0. {
        f64::from(fps) / tps
    } else {
        1.
    };
    let mut model = Model::default();
    let mut materials = Materials {
        stage,
        registry,
        paths: HashMap::new(),
        images: HashMap::new(),
    };
    let mut parents: HashMap<sdf::Path, (Option<usize>, Mat4, bool, String)> = HashMap::new();
    let mut object_wrappers = HashMap::new();
    let mut generated_prefix = sdf::Path::abs_root();
    let mut total_samples = 0_usize;
    let mut skel = super::skel::State::default();
    for path in paths {
        let prim = stage.prim(path.clone()).map_err(|e| e.to_string())?;
        let schema = prim.type_name().map_err(|e| e.to_string())?;
        let schema = schema.as_ref().map_or("", |s| s.as_str());
        let ancestor = path.parent().and_then(|p| parents.get(&p));
        let visible = !ancestor.is_some_and(|p| !p.2)
            && token(&prim, "visibility", initial)?.as_deref() != Some("invisible");
        let purpose = match token(&prim, "purpose", initial)? {
            Some(p) if p != "default" => p,
            _ => ancestor
                .map(|p| p.3.clone())
                .unwrap_or_else(|| "default".into()),
        };
        let (parent, base) = ancestor.map_or((None, Mat4::IDENTITY), |p| (p.0, p.1));
        if !visible || !matches!(purpose.as_str(), "default" | "render" | "proxy" | "guide") {
            parents.insert(path, (parent, base, false, purpose));
            continue;
        }
        if matches!(schema, "Material" | "Shader" | "NodeGraph" | "GeomSubset") {
            continue;
        }
        if schema == "Scope" {
            let mut scene_children = false;
            for child in prim.children().map_err(|e| e.to_string())? {
                let ty = child.type_name().map_err(|e| e.to_string())?;
                if !ty.is_some_and(|ty| matches!(ty.as_str(), "Material" | "Shader" | "NodeGraph"))
                {
                    scene_children = true;
                    break;
                }
            }
            if !scene_children {
                parents.insert(path, (parent, base, true, purpose));
                continue;
            }
        }
        if matches!(schema, "Skeleton" | "SkelAnimation" | "BlendShape") {
            continue;
        }
        let (local, reset) = xform::local(&prim, initial)?;
        let root = parent.is_none() || reset;
        let m = xform::convert(local, metre_per_unit, axis, root);
        let world = if root { m } else { base * m };
        if !m.is_finite() || !world.is_finite() {
            return Err(format!(
                "{path}: transform exceeds Blender's coordinate range"
            ));
        }
        if matches!(schema, "Xform" | "SkelRoot")
            && parent.is_none()
            && path.parent().as_ref() == Some(&generated_prefix)
            && let Some(Value::Dictionary(data)) = prim
                .metadata::<Value>("customData")
                .map_err(|e| e.to_string())?
            && data.get_at("Blender:generated").is_some()
            && stage
                .prim(generated_prefix.clone())
                .map_err(|e| e.to_string())?
                .children()
                .map_err(|e| e.to_string())?
                .len()
                == 1
            && xform::order(&prim, initial)?.is_empty()
        {
            generated_prefix = path.clone();
            parents.insert(path, (None, Mat4::IDENTITY, true, purpose));
            continue;
        }
        let blender_object = token(&prim, "userProperties:blender:object_name", initial)?;
        let merge = if matches!(
            schema,
            "Mesh"
                | "Points"
                | "BasisCurves"
                | "Camera"
                | "SphereLight"
                | "DistantLight"
                | "DiskLight"
                | "RectLight"
        ) && let Some(parent) = parent
            && object_wrappers.get(&parent) == Some(&purpose)
            && model.usd.nodes[parent].target.is_none()
            && xform::order(&prim, initial)?.is_empty()
            && token(&prim, "userProperties:blender:data_name", initial)?.is_some()
        {
            Some(parent)
        } else {
            None
        };
        let name = merge
            .map(|parent| model.usd.nodes[parent].name.clone())
            .or(blender_object.clone())
            .unwrap_or_else(|| path.name().unwrap_or("Prim").to_owned());
        let mut shape = Geometry::Polygon { subdivision: None };
        let mut bind_matrix = None;
        let target = if purpose == "guide" {
            None
        } else {
            match schema {
                "Mesh" | "Points" | "BasisCurves" => {
                    let (mut mesh, geometry) = geometry::read(
                        &prim,
                        initial,
                        metre_per_unit,
                        &name,
                        schema,
                        &mut materials,
                        &mut model,
                    )?;
                    if mesh.positions.is_empty() {
                        model
                            .warnings
                            .push(format!("{path}: empty USD geometry was skipped"));
                        None
                    } else {
                        mesh.set_matrix(world);
                        let index = model.meshes.len();
                        model.meshes.push(mesh);
                        shape = geometry;
                        if schema == "Mesh" {
                            bind_matrix = skel.bind(
                                &prim,
                                index,
                                initial,
                                metre_per_unit,
                                axis,
                                rate,
                                &mut model,
                            )?;
                            let mut time_varying = false;
                            for field in
                                ["points", "faceVertexCounts", "faceVertexIndices", "normals"]
                            {
                                time_varying |= prim
                                    .attribute(field)
                                    .num_time_samples()
                                    .map_err(|e| e.to_string())?
                                    > 1;
                            }
                            if time_varying {
                                model.usd.cache_sources.insert(
                                    index,
                                    super::cache::Source {
                                        prim: path.to_string(),
                                        metres: metre_per_unit as f32,
                                    },
                                );
                            }
                        }
                        Some(Target::Mesh(index))
                    }
                }
                "Camera" => {
                    let (camera, data) =
                        camera(&prim, initial, name.clone(), world, metre_per_unit)?;
                    let index = model.cameras.len();
                    model.cameras.push(camera);
                    model.usd.cameras.push(data);
                    Some(Target::Camera(index))
                }
                "SphereLight" | "DistantLight" | "DiskLight" | "RectLight" => {
                    let (light, data) =
                        light(&prim, initial, name.clone(), world, schema, metre_per_unit)?;
                    let index = model.lights.len();
                    model.lights.push(light);
                    model.usd.lights.push(data);
                    Some(Target::Light(index))
                }
                "Xform" | "Scope" | "SkelRoot" | "" => None,
                _ => {
                    model
                        .warnings
                        .push(format!("{path}: unsupported USD prim type '{schema}'"));
                    None
                }
            }
        };
        if let Some(index) = merge
            && target.is_some()
        {
            let node = &mut model.usd.nodes[index];
            node.target = target;
            node.geometry = shape;
            if let Some(bind) = bind_matrix {
                node.local = bind;
                node.samples.clear();
            }
            parents.insert(path, (Some(index), world, true, purpose));
            continue;
        }
        let mut times = Vec::new();
        for op in xform::order(&prim, initial)? {
            let op = op.as_str().strip_prefix("!invert!").unwrap_or(op.as_str());
            if !op.starts_with("xformOp:") {
                continue;
            }
            let attr = prim.attribute(op);
            let n = attr.num_time_samples().map_err(|e| e.to_string())?;
            if times.len().saturating_add(n) > 100_000 {
                return Err(format!("{path}: too many USD transform samples"));
            }
            times.extend(attr.time_sample_times().map_err(|e| e.to_string())?);
        }
        times.sort_by(f64::total_cmp);
        times.dedup();
        total_samples = total_samples.saturating_add(times.len());
        if total_samples > 1_000_000 {
            return Err("too many USD transform samples".into());
        }
        let samples = times
            .into_iter()
            .map(|time| {
                let (value, _) = xform::local(&prim, TimeCode::new(time))?;
                let local = xform::convert(value, metre_per_unit, axis, root);
                let frame = time * rate;
                if !frame.is_finite() || !local.is_finite() {
                    return Err(format!("{}: invalid USD transform sample", prim.path()));
                }
                Ok((frame, local))
            })
            .collect::<Result<_, String>>()?;
        let index = model.usd.nodes.len();
        if schema == "Xform" && blender_object.is_some() {
            object_wrappers.insert(index, purpose.clone());
        }
        parents.insert(path, (Some(index), world, true, purpose.clone()));
        model.usd.nodes.push(Node {
            name,
            parent,
            target,
            local: bind_matrix.unwrap_or(m),
            reset,
            samples: if bind_matrix.is_some() {
                Vec::new()
            } else {
                samples
            },
            purpose,
            geometry: shape,
        });
    }
    model.warnings.extend(
        stage
            .composition_errors()
            .into_iter()
            .map(|e| format!("USD composition: {e:?}")),
    );
    if model.usd.nodes.is_empty() {
        return Err("the USD stage contains no supported scene prims".into());
    }
    model.sanitize()?;
    Ok(model)
}
