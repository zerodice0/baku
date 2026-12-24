use super::{CameraData, Geometry, LightData, Node};
use crate::native_assets_ops::{
    model::{LightKind, Mesh, Model, Target},
    scene::{decompose, id_name, unroll_euler},
};
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use ba_protocol::CommandError;
use glam::Mat4;
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(in super::super) fn create_nonmesh(
    engine: &mut NativeEngine,
    mesh: &Mesh,
    geometry: &Geometry,
    materials: &[Handle],
) -> DomResult<Option<(Handle, Handle, &'static str)>> {
    let name = id_name(engine, &mesh.name, "Geometry");
    let (data, plural) = match geometry {
        Geometry::Polygon { .. } => return Ok(None),
        Geometry::Points { widths } => {
            let data = engine.create(Kind::PointCloud, &name)?;
            let radii: Vec<_> = widths.iter().map(|w| w * 0.5).collect();
            let scalars: &[(&str, &[f32])] = if radii.is_empty() {
                &[]
            } else {
                &[("radius", &radii)]
            };
            engine.pointcloud_upload(data, &mesh.positions, &[], scalars, None)?;
            (data, "pointclouds")
        }
        Geometry::Curves {
            counts,
            cyclic,
            widths,
        } => {
            let data = engine.create(Kind::Curves, &name)?;
            engine.curves_add(data, counts)?;
            engine.curves_set_polyline_shape(data, *cyclic)?;
            engine.curves_attribute_set_floats(
                data,
                "position",
                "POINT",
                3,
                mesh.positions.as_flattened(),
            )?;
            if !widths.is_empty() {
                let radii: Vec<_> = widths.iter().map(|w| w * 0.5).collect();
                engine.curves_attribute_set_floats(data, "radius", "POINT", 1, &radii)?;
            }
            (data, "hair_curves")
        }
    };
    let object = engine.create_object(&name, Some(data))?;
    if let Some(Some(material)) = mesh.slots.first() {
        engine.append_material(object, materials[*material])?;
    }
    Ok(Some((object, data, plural)))
}

pub(in super::super) fn attach(
    engine: &mut NativeEngine,
    model: &Model,
    meshes: &[Handle],
    cameras: &[Handle],
    lights: &[Handle],
    warnings: &mut Vec<String>,
) -> DomResult<Vec<Handle>> {
    let mut handles = Vec::with_capacity(model.usd.nodes.len());
    let mut empties = Vec::new();
    let mut geometry_cache = None;
    for node in &model.usd.nodes {
        let object = match node.target {
            Some(Target::Mesh(i)) => meshes[i],
            Some(Target::Camera(i)) => cameras[i],
            Some(Target::Light(i)) => lights[i],
            None => {
                let object = engine.create_object(&id_name(engine, &node.name, "Empty"), None)?;
                empties.push(object);
                object
            }
        };
        if node.purpose != "default" {
            engine.idprop_set(object, "usd_purpose", json!(node.purpose))?;
        }
        // Keep the USD namespace parent even though Blender cannot suppress its transform.
        let skin = matches!(node.target, Some(Target::Mesh(i)) if model.meshes[i].skin.is_some());
        let parent = node.parent.filter(|_| !skin).map(|i| handles[i]);
        let decomposed = decompose(node.local);
        if node.reset
            && let Some(parent) = parent
        {
            let name = engine.value(parent)?.id_name().to_owned();
            engine.idprop_set(object, "usd_reset_parent", json!(name))?;
        }
        let parent = parent.filter(|_| !node.reset);
        if let Some(parent) = parent {
            engine.set_ptr(object, "parent", Some(parent))?;
        } else if decomposed.is_none() && !skin {
            let root = engine.create_object(
                &id_name(engine, &format!("{}_Basis", node.name), "USD Basis"),
                None,
            )?;
            empties.push(root);
            engine.idprop_set(root, "usd_basis_helper", json!(true))?;
            engine.set_ptr(object, "parent", Some(root))?;
        }
        if let Some((location, rotation, scale)) = decomposed {
            engine.set_vec(object, "location", &location)?;
            engine.set_vec(object, "rotation_euler", &rotation)?;
            engine.set_vec(object, "scale", &scale)?;
        } else {
            // Parent inverse can store a full affine matrix without rebaking
            // vertices or losing shear inherited by descendants.
            engine.set_vec(object, "matrix_parent_inverse", &node.local.to_cols_array())?;
        }
        if !node.samples.is_empty() {
            let decomposed = node
                .samples
                .iter()
                .map(|(frame, m)| decompose(*m).map(|pose| (*frame, pose)))
                .collect::<Option<Vec<_>>>();
            if let Some(poses) = decomposed.filter(|_| decompose(node.local).is_some()) {
                let mut locations = Vec::with_capacity(poses.len());
                let mut rotations = Vec::with_capacity(poses.len());
                let mut scales = Vec::with_capacity(poses.len());
                let mut previous = None;
                for (frame, (loc, mut rot, scale)) in poses {
                    unroll_euler(&mut rot, &mut previous);
                    locations.push((frame, loc.to_vec()));
                    rotations.push((frame, rot.to_vec()));
                    scales.push((frame, scale.to_vec()));
                }
                engine.keyframes_insert(object, "location", &locations)?;
                engine.keyframes_insert(object, "rotation_euler", &rotations)?;
                engine.keyframes_insert(object, "scale", &scales)?;
            } else {
                warnings.push(format!("'{}': animated shear or singular transforms are imported at the initial frame only", node.name));
            }
        }
        if let Some(Target::Mesh(index)) = node.target {
            super::cache::attach(engine, &model.usd, index, object, &mut geometry_cache)?;
        }
        if let Geometry::Polygon {
            subdivision: Some(scheme),
        } = node.geometry
            && matches!(node.target, Some(Target::Mesh(_)))
        {
            let modifier = engine.create_modifier(object, "SUBSURF", "USD Subdivision")?;
            engine.set_json(modifier, "subdivision_type", json!(scheme))?;
        }
        handles.push(object);
    }
    Ok(empties)
}

pub(in super::super) fn set_camera(
    engine: &mut NativeEngine,
    data: Handle,
    camera: CameraData,
    ortho: bool,
) -> DomResult<()> {
    if !ortho {
        for (key, value) in [
            ("lens", camera.focal.max(1.)),
            ("sensor_width", camera.sensor[0].max(1.)),
            ("sensor_height", camera.sensor[1].max(1.)),
        ] {
            engine.set_json(data, key, json!(value))?;
        }
    }
    engine.set_json(
        data,
        "sensor_fit",
        json!(if camera.sensor[0] >= camera.sensor[1] {
            "HORIZONTAL"
        } else {
            "VERTICAL"
        }),
    )?;
    engine.set_json(data, "shift_x", json!(camera.shift[0]))?;
    engine.set_json(data, "shift_y", json!(camera.shift[1]))?;
    if camera.focus > 0. {
        engine.set_json(data, "dof.focus_distance", json!(camera.focus))?;
    }
    if camera.f_stop > 0. {
        engine.set_json(data, "dof.use_dof", json!(true))?;
        engine.set_json(data, "dof.aperture_fstop", json!(camera.f_stop))?;
    }
    Ok(())
}

pub(in super::super) fn set_light(
    engine: &mut NativeEngine,
    data: Handle,
    light: LightData,
    kind: LightKind,
) -> DomResult<()> {
    match kind {
        LightKind::Sun => engine.set_json(
            data,
            "angle",
            json!(f64::from(light.angle).min(std::f64::consts::PI)),
        )?,
        LightKind::Area => {
            engine.set_json(data, "shape", json!(light.shape))?;
            engine.set_json(data, "size", json!(light.size[0]))?;
            engine.set_json(data, "size_y", json!(light.size[1]))?;
            engine.set_json(
                data,
                "spread",
                json!(f64::from(light.spread).min(std::f64::consts::PI)),
            )?;
        }
        _ => engine.set_json(data, "shadow_soft_size", json!(light.radius))?,
    }
    engine.set_json(data, "normalize", json!(light.normalize))?;
    engine.set_json(data, "exposure", json!(light.exposure))?;
    engine.set_json(data, "use_temperature", json!(light.use_temperature))?;
    engine.set_json(
        data,
        "temperature",
        json!(light.temperature.clamp(800., 20000.)),
    )?;
    engine.set_json(data, "diffuse_factor", json!(light.diffuse))?;
    engine.set_json(data, "specular_factor", json!(light.specular))?;
    Ok(())
}

fn export_parent(engine: &NativeEngine, object: Handle) -> DomResult<(Option<Handle>, bool)> {
    let parent = engine.ptr(object, "parent")?;
    if parent.is_none()
        || parent.is_some_and(|p| {
            engine
                .idprop_get(p, "usd_basis_helper")
                .ok()
                .and_then(|v| v.as_bool())
                == Some(true)
        })
    {
        if let Ok(value) = engine.idprop_get(object, "usd_reset_parent")
            && let Some(parent) = value
                .as_str()
                .and_then(|name| engine.find(Kind::Object, name).ok())
        {
            return Ok((Some(parent), true));
        }
    }
    Ok((parent, false))
}

fn world(engine: &NativeEngine, object: Handle) -> DomResult<Mat4> {
    let value = engine.get_json(object, "matrix_world")?;
    let cols: [f32; 16] = serde_json::from_value(value)
        .map_err(|_| ShimError::value("expected an evaluated 4x4 matrix"))?;
    Ok(Mat4::from_cols_array(&cols))
}

fn value_number(engine: &NativeEngine, data: Handle, key: &str, fallback: f32) -> f32 {
    engine
        .get_json(data, key)
        .ok()
        .and_then(|value| value.as_f64())
        .map_or(fallback, |v| v as f32)
}

fn capture_camera(engine: &NativeEngine, object: Handle, aspect: f32) -> DomResult<CameraData> {
    let data = engine
        .ptr(object, "data")?
        .ok_or_else(|| ShimError::missing("camera data"))?;
    let number = |key, fallback| value_number(engine, data, key, fallback);
    let fit = engine.get_json(data, "sensor_fit")?;
    let fitted_width = match fit.as_str() {
        Some("HORIZONTAL") => true,
        Some("VERTICAL") => false,
        _ => aspect >= 1.,
    };
    let fitted_aperture = if fit.as_str() == Some("VERTICAL") {
        number("sensor_height", 24.)
    } else {
        number("sensor_width", 36.)
    };
    let sensor = if fitted_width {
        [fitted_aperture, fitted_aperture / aspect]
    } else {
        [fitted_aperture * aspect, fitted_aperture]
    };
    let shift_factor = fitted_aperture / sensor[0].max(sensor[1]);
    Ok(CameraData {
        focal: number("lens", 50.),
        sensor,
        shift: [
            number("shift_x", 0.) * shift_factor,
            number("shift_y", 0.) * shift_factor,
        ],
        focus: number("dof.focus_distance", 0.),
        f_stop: if engine.get_json(data, "dof.use_dof")?.as_bool() == Some(true) {
            number("dof.aperture_fstop", 0.)
        } else {
            0.
        },
    })
}

fn capture_light(engine: &NativeEngine, object: Handle) -> DomResult<LightData> {
    let data = engine
        .ptr(object, "data")?
        .ok_or_else(|| ShimError::missing("light data"))?;
    let number = |key, fallback| value_number(engine, data, key, fallback);
    let boolean = |key, fallback| {
        engine
            .get_json(data, key)
            .ok()
            .and_then(|v| v.as_bool())
            .unwrap_or(fallback)
    };
    let shape = engine.get_json(data, "shape")?;
    let shape = match shape.as_str() {
        Some("DISK") => "DISK",
        Some("ELLIPSE") => "ELLIPSE",
        Some("RECTANGLE") => "RECTANGLE",
        _ => "SQUARE",
    };
    let width = number("size", 1.);
    Ok(LightData {
        shape,
        size: [
            width,
            if matches!(shape, "RECTANGLE" | "ELLIPSE") {
                number("size_y", 1.)
            } else {
                width
            },
        ],
        radius: number("shadow_soft_size", 0.),
        angle: number("angle", 0.00925),
        spread: number("spread", std::f32::consts::PI),
        normalize: boolean("normalize", true),
        exposure: number("exposure", 0.),
        use_temperature: boolean("use_temperature", false),
        temperature: number("temperature", 6500.),
        diffuse: number("diffuse_factor", 1.),
        specular: number("specular_factor", 1.),
    })
}

fn strand_data(engine: &NativeEngine, object: Handle) -> Option<(Vec<[f32; 3]>, Geometry)> {
    if !engine.modifiers(object).ok()?.is_empty() {
        return None;
    }
    let data = engine.ptr(object, "data").ok()??;
    match engine.value(data).ok()?.ty() {
        "PointCloud" => {
            let (positions, radius) =
                ba_blend::strands::point_cloud_points(engine.document(), data.old())?;
            Some((
                positions,
                Geometry::Points {
                    widths: radius.into_iter().map(|r| r * 2.).collect(),
                },
            ))
        }
        "Curves" => {
            let curves = ba_blend::strands::polylines(engine.document(), data.old())?;
            Some((
                curves.positions,
                Geometry::Curves {
                    counts: curves.counts,
                    cyclic: curves.cyclic,
                    widths: curves.radii.into_iter().map(|r| r * 2.).collect(),
                },
            ))
        }
        _ => None,
    }
}

fn mesh_kind(mesh: &mut Mesh, warnings: &mut Vec<String>) -> Geometry {
    if mesh.face_count() > 0 {
        if !mesh.edges.is_empty() {
            warnings.push(format!(
                "'{}': loose edges alongside faces are not written to USD",
                mesh.name
            ));
        }
        Geometry::default()
    } else if !mesh.edges.is_empty() {
        let counts = vec![2; mesh.edges.len()];
        mesh.positions = mesh
            .edges
            .iter()
            .flat_map(|edge| edge.map(|i| mesh.positions[i as usize]))
            .collect();
        mesh.edges.clear();
        Geometry::Curves {
            counts,
            cyclic: false,
            widths: Vec::new(),
        }
    } else {
        Geometry::Points { widths: Vec::new() }
    }
}

pub(in super::super) fn collect_hierarchy(
    engine: &mut NativeEngine,
    model: &mut Model,
    mesh_names: &[String],
    wanted: Option<&HashSet<String>>,
    animation: Option<(i64, i64)>,
    warnings: &mut Vec<String>,
) -> Result<(), CommandError> {
    let scene = engine.active_scene()?;
    let number = |key, fallback| value_number(engine, scene, key, fallback);
    let aspect = number("render.resolution_x", 1920.) * number("render.pixel_aspect_x", 1.)
        / (number("render.resolution_y", 1080.) * number("render.pixel_aspect_y", 1.));
    let aspect = if aspect.is_finite() && aspect > 0. {
        aspect
    } else {
        1.
    };
    let mut targets = HashMap::new();
    let mut order = Vec::new();
    let mut generated = Vec::new();
    for (target, name) in mesh_names
        .iter()
        .enumerate()
        .map(|(i, n)| (Target::Mesh(i), n))
        .chain(
            model
                .cameras
                .iter()
                .enumerate()
                .map(|(i, c)| (Target::Camera(i), &c.name)),
        )
        .chain(
            model
                .lights
                .iter()
                .enumerate()
                .map(|(i, l)| (Target::Light(i), &l.name)),
        )
    {
        let Ok(object) = engine.find(Kind::Object, name) else {
            if let Target::Mesh(i) = target {
                let mesh = &mut model.meshes[i];
                generated.push(Node {
                    name: name.clone(),
                    parent: None,
                    target: Some(target),
                    local: mesh.matrix(),
                    reset: false,
                    samples: Vec::new(),
                    purpose: "default".into(),
                    geometry: mesh_kind(mesh, warnings),
                });
                if animation.is_some() {
                    warnings.push(format!(
                        "'{name}': generated instance transforms are not animated in USD"
                    ));
                }
            }
            continue;
        };
        targets.insert(object, target);
        order.push(object);
        match target {
            Target::Camera(_) => model
                .usd
                .cameras
                .push(capture_camera(engine, object, aspect)?),
            Target::Light(_) => {
                let light = capture_light(engine, object)?;
                if light.shape == "ELLIPSE" {
                    warnings.push(format!(
                        "'{name}': USD approximates ellipse lights as disks"
                    ));
                }
                model.usd.lights.push(light);
            }
            Target::Mesh(_) => {}
        }
    }
    let mut strands = HashMap::new();
    for object in engine.items(Kind::Object) {
        let name = engine.value(object)?.id_name().to_owned();
        if wanted.is_some_and(|wanted| !wanted.contains(&name)) {
            continue;
        }
        let Some(data) = engine.ptr(object, "data")? else {
            if engine
                .idprop_get(object, "usd_basis_helper")
                .ok()
                .and_then(|v| v.as_bool())
                != Some(true)
            {
                order.push(object);
            }
            continue;
        };
        if !matches!(engine.value(data)?.ty(), "PointCloud" | "Curves") {
            continue;
        }
        if let Some((positions, shape)) = strand_data(engine, object) {
            let mut mesh = Mesh::named(name);
            mesh.positions = positions;
            let index = if let Some(&Target::Mesh(i)) = targets.get(&object) {
                mesh.slots = std::mem::take(&mut model.meshes[i].slots);
                model.meshes[i] = mesh;
                i
            } else {
                for handle in engine.material_slots(object)? {
                    let index = if let Some(handle) = handle {
                        let material_name = engine.value(handle)?.id_name();
                        if let Some(index) =
                            model.materials.iter().position(|m| m.name == material_name)
                        {
                            Some(index)
                        } else {
                            let material =
                                super::super::scene::read_material(engine, handle, model)?;
                            model.materials.push(material);
                            Some(model.materials.len() - 1)
                        }
                    } else {
                        None
                    };
                    mesh.slots.push(index);
                }
                let i = model.meshes.len();
                model.meshes.push(mesh);
                targets.insert(object, Target::Mesh(i));
                order.push(object);
                i
            };
            strands.insert(index, shape);
        } else if targets.contains_key(&object) {
            warnings.push(format!("'{name}': USD writes evaluated mesh geometry for unsupported strands or point attributes"));
        } else {
            warnings.push(format!(
                "'{name}': USD cannot export this strand or point geometry"
            ));
        }
    }
    let mut indices = HashMap::new();
    let mut nodes = Vec::new();
    let mut handles = Vec::new();
    let mut worlds: Vec<Mat4> = Vec::new();
    let mut chain = Vec::new();
    for object in order {
        let mut next = Some(object);
        while let Some(object) = next {
            if indices.contains_key(&object) {
                break;
            }
            if chain.len() >= 1024 {
                return Err(ShimError::value(
                    "USD object hierarchy is cyclic or too deeply nested",
                )
                .into());
            }
            chain.push(object);
            next = export_parent(engine, object)?.0;
        }
        while let Some(object) = chain.pop() {
            let (parent, explicit_reset) = export_parent(engine, object)?;
            let parent = parent.and_then(|p| indices.get(&p).copied());
            let name = engine.value(object)?.id_name().to_owned();
            let target = targets.get(&object).copied();
            let geometry = match target {
                Some(Target::Mesh(i)) => strands
                    .remove(&i)
                    .unwrap_or_else(|| mesh_kind(&mut model.meshes[i], warnings)),
                _ => Geometry::default(),
            };
            let value = world(engine, object)?;
            let reset = explicit_reset
                || parent.is_some_and(|p: usize| worlds[p].determinant().abs() <= 1e-20);
            let local = parent
                .filter(|_| !reset)
                .map_or(value, |p| worlds[p].inverse() * value);
            let purpose = engine
                .idprop_get(object, "usd_purpose")
                .ok()
                .and_then(|v| v.as_str().map(str::to_owned))
                .unwrap_or_else(|| "default".into());
            indices.insert(object, nodes.len());
            handles.push(object);
            worlds.push(value);
            nodes.push(Node {
                name,
                parent,
                target,
                local,
                reset,
                samples: Vec::new(),
                purpose,
                geometry,
            });
        }
    }
    if let Some((start, end)) = animation {
        let moving_geometry: Vec<_> = handles
            .iter()
            .map(|&h| {
                engine.value(h).is_ok_and(|o| {
                    o.ptr("modifiers.first") != 0
                        || o.follow("data").is_some_and(|m| m.ptr("key") != 0)
                })
            })
            .collect();
        let frames = end
            .checked_sub(start)
            .and_then(|n| n.checked_add(1))
            .ok_or_else(|| ShimError::value("USD frame range overflow"))?;
        if frames <= 0 || (frames as usize).saturating_mul(nodes.len()) > 1_000_000 {
            return Err(
                ShimError::value("USD frame range produces too many transform samples").into(),
            );
        }
        let checkpoint = engine.checkpoint();
        let sampled = (|| -> Result<(), CommandError> {
            let mut local_worlds: Vec<Mat4> = Vec::with_capacity(handles.len());
            let mut sampled_elements = 0usize;
            for frame in start..=end {
                engine.frame_set(
                    i32::try_from(frame)
                        .map_err(|_| ShimError::value("USD frame is out of range"))?,
                )?;
                local_worlds.clear();
                for (i, (&object, node)) in handles.iter().zip(&mut nodes).enumerate() {
                    let w = world(engine, object)?;
                    if let Some(parent) = node.parent.filter(|_| !node.reset) {
                        if local_worlds[parent].determinant().abs() <= 1e-20 {
                            return Err(ShimError::value(format!(
                                "'{}': its parent becomes singular at frame {frame}",
                                node.name
                            ))
                            .into());
                        }
                        node.samples
                            .push((frame as f64, local_worlds[parent].inverse() * w));
                    } else {
                        node.samples.push((frame as f64, w));
                    }
                    debug_assert_eq!(i, local_worlds.len());
                    local_worlds.push(w);
                    if moving_geometry[i]
                        && let Some(Target::Mesh(mesh)) = node.target
                        && matches!(node.geometry, Geometry::Polygon { .. })
                        && model.meshes[mesh].rig.is_none()
                        && model.meshes[mesh].morphs.is_empty()
                    {
                        let sample = super::cache::sample(engine, node, object, warnings)?;
                        sampled_elements = sampled_elements
                            .saturating_add(sample.positions.len())
                            .saturating_add(sample.corners.len());
                        if sampled_elements > 32_000_000 {
                            return Err(ShimError::value(
                                "USD frame range produces too many polygon samples",
                            )
                            .into());
                        }
                        model
                            .usd
                            .mesh_samples
                            .entry(mesh)
                            .or_default()
                            .push((frame, sample));
                    }
                }
            }
            Ok(())
        })();
        let restored = engine.restore(&checkpoint);
        sampled?;
        restored?;
        for node in &mut nodes {
            if node
                .samples
                .windows(2)
                .all(|pair| pair[0].1.abs_diff_eq(pair[1].1, 1e-6))
            {
                if let Some(&(_, first)) = node.samples.first() {
                    node.local = first;
                }
                node.samples.clear();
            }
        }
        model.usd.mesh_samples.retain(|&index, frames| {
            if let Some((_, first)) = frames.first() {
                super::cache::assign_base(&mut model.meshes[index], first);
            }
            !frames.windows(2).all(|pair| pair[0].1 == pair[1].1)
        });
        model.usd.range = Some((start, end));
        model.usd.fps = Some(super::super::animation::fps(engine)?);
        if nodes.iter().all(|node| node.samples.is_empty()) && model.usd.mesh_samples.is_empty() {
            warnings.push(
                "no USD object transforms or polygons change in the requested frame range".into(),
            );
        }
    }
    nodes.extend(generated);
    model.usd.nodes = nodes;
    Ok(())
}
