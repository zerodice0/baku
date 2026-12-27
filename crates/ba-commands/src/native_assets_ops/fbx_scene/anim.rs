//! `fbx_import_anim.cc`: one action per animation layer, with a slot per
//! animated object, camera, material and shape key block.
use super::{Import, dmat, euler_xyz, id_of, inverse, name_or, trs};
use ba_core::dom::{Handle, Kind, Result as DomResult, ShimError};
use glam::{DMat4, Quat};
use std::collections::{BTreeSet, HashMap, HashSet};

/// `(data path, array index, group, interpolation, [frame, value])`.
type Curve = (String, i32, String, u8, Vec<[f32; 2]>);
const LINEAR: u8 = 1;

struct Animated<'s> {
    element: &'s ufbx::Element,
    target: Handle,
    slot_kind: &'static str,
    order: usize,
    position: Option<&'s ufbx::AnimProp>,
    rotation: Option<&'s ufbx::AnimProp>,
    scale: Option<&'s ufbx::AnimProp>,
    shape: Option<&'s ufbx::AnimProp>,
    focal_length: Option<&'s ufbx::AnimProp>,
    focus_distance: Option<&'s ufbx::AnimProp>,
    diffuse: Option<&'s ufbx::AnimProp>,
}

/// The data-block a property animates, and its slot type.
fn target(import: &mut Import, element: &ufbx::Element, property: &str) -> DomResult<Option<(Handle, &'static str)>> {
    Ok(match property {
        "DeformPercent" => import.map.shape_keys.get(&element.element_id).map(|&key| (key, "KEY")),
        "FocalLength" | "FocusDistance" => {
            let object = element.instances.first()
                .and_then(|node| import.map.objects.get(&id_of(node)).copied());
            match object {
                Some(object) => match import.engine.ptr(object, "data")? {
                    Some(data) if import.engine.value(data)?.ty() == "Camera" => Some((data, "CAMERA")),
                    _ => None,
                },
                None => None,
            }
        }
        "DiffuseColor" => import.map.materials.get(&element.element_id).map(|&m| (m, "MATERIAL")),
        _ => {
            let object = ufbx::as_node(element)
                .and_then(|node| import.map.bone_armature.get(&id_of(node)))
                .or_else(|| import.map.objects.get(&element.element_id))
                .copied();
            // Animation of a mesh rigged to an armature is left out.
            object.filter(|o| !import.map.armature_meshes.contains(o)).map(|o| (o, "OBJECT"))
        }
    })
}

/// The animated properties of a layer, in file order.
fn gather<'s>(import: &mut Import, layer: &'s ufbx::AnimLayer) -> DomResult<Vec<Animated<'s>>> {
    let mut elements: HashMap<u32, Animated<'s>> = HashMap::new();
    for (order, prop) in layer.anim_props.iter().enumerate() {
        if prop.anim_value.curves.iter().all(Option::is_none) {
            continue;
        }
        let property: &str = &prop.prop_name;
        if !matches!(property, "Lcl Translation" | "Lcl Rotation" | "Lcl Scaling" | "DeformPercent"
            | "FocalLength" | "FocusDistance" | "DiffuseColor")
        {
            continue;
        }
        let element: &'s ufbx::Element = &prop.element;
        let Some((handle, slot_kind)) = target(import, element, property)? else { continue };
        let entry = elements.entry(element.element_id).or_insert_with(|| Animated {
            element,
            target: handle,
            slot_kind,
            order,
            position: None,
            rotation: None,
            scale: None,
            shape: None,
            focal_length: None,
            focus_distance: None,
            diffuse: None,
        });
        (entry.target, entry.slot_kind, entry.order) = (handle, slot_kind, order);
        match property {
            "Lcl Translation" => entry.position = Some(prop),
            "Lcl Rotation" => entry.rotation = Some(prop),
            "Lcl Scaling" => entry.scale = Some(prop),
            "DeformPercent" => entry.shape = Some(prop),
            "FocalLength" => entry.focal_length = Some(prop),
            "FocusDistance" => entry.focus_distance = Some(prop),
            _ => entry.diffuse = Some(prop),
        }
    }
    let mut animated: Vec<_> = elements.into_values().collect();
    animated.sort_by_key(|a| a.order);
    Ok(animated)
}

fn escape(name: &str) -> String {
    name.replace('\\', r"\\").replace('"', r#"\""#)
}

/// One curve's keys as they are, values mapped.
fn keys(prop: &ufbx::AnimProp, channel: usize, fps: f64, offset: f64, value: impl Fn(f64) -> f64) -> Vec<[f32; 2]> {
    prop.anim_value.curves[channel].as_ref().map_or_else(Vec::new, |curve| {
        curve.keyframes.iter()
            .map(|key| [(key.time * fps + offset) as f32, value(key.value) as f32])
            .collect()
    })
}

/// Blender's importer samples cubic keys as linear ones.
fn linearize(curve: &ufbx::AnimCurve) {
    let keys = curve.keyframes.data.cast_mut();
    for index in 0..curve.keyframes.count {
        // SAFETY: `index` is within the scene's key array, which ufbx allocated
        // as writable memory; no reference into the array is alive here and the
        // importer reads the scene from this thread only.
        unsafe {
            let interpolation = &raw mut (*keys.add(index)).interpolation;
            if matches!(interpolation.read(), ufbx::Interpolation::Cubic) {
                interpolation.write(ufbx::Interpolation::Linear);
            }
        }
    }
}

/// Location, rotation and scale keys wherever any input curve has one.
fn transform_curves(
    import: &mut Import,
    anim: &ufbx::Anim,
    node: &ufbx::Node,
    animated: &Animated,
    fps: f64,
    curves: &mut Vec<Curve>,
) -> DomResult<()> {
    let id = id_of(node);
    let bone = import.map.blender_bones.contains(&id);
    let to_armature = if bone && (node.node_depth > 1 || import.legacy_bake_unit() != 1.) {
        import.map.bone_armature.get(&id)
            .and_then(|arm| import.map.armature_pose.get(arm))
            .copied()
            .unwrap_or(DMat4::IDENTITY)
    } else {
        DMat4::IDENTITY
    };
    let inverse_bind = if bone {
        inverse(import.local_bind_matrix(node, to_armature))
    } else {
        DMat4::IDENTITY
    };
    // Times as ordered bits: they are finite and `-0.0` is folded into zero.
    let order = |time: f64| {
        let bits = (time + 0.).to_bits() as i64;
        bits ^ (((bits >> 63) as u64) >> 1) as i64
    };
    let mut times = BTreeSet::new();
    let mut at = HashMap::new();
    for prop in [animated.position, animated.rotation, animated.scale].into_iter().flatten() {
        for curve in prop.anim_value.curves.iter().flatten() {
            linearize(curve);
            for key in curve.keyframes.iter() {
                times.insert(order(key.time));
                at.insert(order(key.time), key.time);
            }
        }
    }
    let channels = if bone { 4 } else { 3 };
    let mut columns: Vec<Vec<[f32; 2]>> = vec![Vec::with_capacity(times.len()); 6 + channels];
    let mut previous: Option<Quat> = None;
    for &step in &times {
        if step & 63 == 0 {
            import.check_budget()?;
        }
        let time = at[&step];
        let frame = (time * fps + import.options.anim_offset) as f32;
        let transform = ufbx::evaluate_transform(anim, node, time);
        let mut matrix = dmat(&ufbx::transform_to_matrix(&transform));
        if node.node_depth == 1 {
            matrix = import.correction * matrix;
        }
        matrix = if bone {
            let local = if node.node_depth <= 1 {
                to_armature * import.unbaked_world(matrix)
            } else {
                import.bone_local(matrix)
            };
            import.pose_matrix(node, local, inverse_bind)
        } else {
            import.object_bake_basis(node, matrix, node.node_depth <= 1)
        };
        let (location, mut rotation, scale) = trs(matrix);
        let turned: Vec<f32> = if bone {
            // Adjacent antipodal quaternions would take the long way round.
            if previous.is_some_and(|p| rotation.dot(p) < 0.) {
                rotation = -rotation;
            }
            previous = Some(rotation);
            vec![rotation.w, rotation.x, rotation.y, rotation.z]
        } else {
            euler_xyz(rotation).to_vec()
        };
        for (column, value) in columns.iter_mut()
            .zip(location.to_array().into_iter().chain(turned).chain(scale.to_array()))
        {
            column.push([frame, value]);
        }
    }
    let element: &str = &animated.element.name;
    let (prefix, group, rotation) = if bone {
        let name = import.map.names.get(&id).cloned().unwrap_or_default();
        (format!("pose.bones[\"{}\"].", escape(&name)), name, "rotation_quaternion")
    } else {
        (String::new(), element.to_owned(), "rotation_euler")
    };
    let paths = [("location", 3), (rotation, channels), ("scale", 3)];
    let mut columns = columns.into_iter();
    for (property, count) in paths {
        for index in 0..count {
            let keys = columns.next().unwrap_or_default();
            curves.push((format!("{prefix}{property}"), index as i32, group.clone(), LINEAR, keys));
        }
    }
    Ok(())
}

fn write(import: &mut Import, bag: Handle, curves: &[Curve]) -> DomResult<()> {
    if curves.is_empty() {
        return Ok(());
    }
    for curve in import.engine.action_channelbag_fcurves_bake(bag, curves)? {
        import.engine.fcurve_update(curve)?;
    }
    Ok(())
}

/// The channelbag of `target` in `action`, which it starts playing unless it
/// already has an action.
fn channelbag(
    import: &mut Import,
    action: Handle,
    strip: Handle,
    target: Handle,
    kind: &str,
) -> DomResult<Handle> {
    let name = import.engine.value(target)?.id_name().to_owned();
    let slot = import.engine.action_slot_new(action, kind, &name)?;
    let handle = import.engine.value(slot)?.int("handle") as i32;
    let data = import.engine.animation_data_create(target)?;
    if import.engine.ptr(data, "action")?.is_none() {
        import.engine.bind_action(target, Some((action, handle)))?;
    }
    import.engine.action_channelbag(strip, slot, true)?.ok_or_else(|| ShimError::missing("channelbag"))
}

fn new_action(import: &mut Import, name: &str) -> DomResult<(Handle, Handle)> {
    let name = super::id_name(import.engine, name_or(name, "Action"), "Action");
    let action = import.engine.create(Kind::Action, &name)?;
    import.engine.set_json(action, "use_fake_user", serde_json::json!(true))?;
    let layer = import.engine.action_layer_new(action, "Layer")?;
    let strip = import.engine.action_strip_new(layer, "KEYFRAME")?;
    Ok((action, strip))
}

pub(super) fn import(import: &mut Import, fps: f64) -> DomResult<()> {
    let scene = import.scene;
    let offset = import.options.anim_offset;
    for stack in &scene.anim_stacks {
        for layer in &stack.layers {
            let animated = gather(import, layer)?;
            if animated.is_empty() {
                continue;
            }
            let stack_name: &str = &stack.element.name;
            let layer_name: &str = &layer.element.name;
            let name = if stack_name != layer_name && (import.options.legacy || stack.layers.len() != 1) {
                format!("{stack_name}|{layer_name}")
            } else {
                stack_name.to_owned()
            };
            let shared = if import.options.legacy {
                None
            } else {
                Some(new_action(import, &name)?)
            };

            let mut targets = Vec::new();
            let mut seen = HashSet::new();
            for entry in &animated {
                if seen.insert(entry.target) {
                    targets.push((entry.target, entry.slot_kind));
                }
            }
            for (target, kind) in targets {
                import.check_budget()?;
                let (action, strip) = if let Some(shared) = shared {
                    shared
                } else {
                    let target_name = import.engine.value(target)?.id_name();
                    new_action(import, &format!("{target_name}|{name}"))?
                };
                let bag = channelbag(import, action, strip, target, kind)?;
                let mut curves = Vec::new();
                let mut diffuse = Vec::new();
                for entry in animated.iter().filter(|a| a.target == target) {
                    if (entry.position.is_some() || entry.rotation.is_some() || entry.scale.is_some())
                        && let Some(node) = ufbx::as_node(entry.element)
                    {
                        transform_curves(import, &layer.anim, node, entry, fps, &mut curves)?;
                    }
                    if let Some(prop) = entry.focal_length {
                        curves.push(("lens".into(), 0, String::new(), LINEAR, keys(prop, 0, fps, offset, |v| v)));
                    }
                    if let Some(prop) = entry.focus_distance {
                        // Stored in thousandths of the file's unit.
                        let unit = scene.metadata.geometry_scale * scene.metadata.root_scale / 1000.;
                        curves.push(("dof.focus_distance".into(), 0, String::new(), LINEAR,
                            keys(prop, 0, fps, offset, |v| v * unit)));
                    }
                    if let Some(prop) = entry.diffuse {
                        for channel in 0..3 {
                            let values = keys(prop, channel, fps, offset, |v| v);
                            curves.push(("diffuse_color".into(), channel as i32, String::new(), LINEAR, values.clone()));
                            diffuse.push((r#"nodes["Principled BSDF"].inputs[0].default_value"#.to_owned(),
                                channel as i32, String::new(), LINEAR, values));
                        }
                    }
                    if let Some(prop) = entry.shape
                        && let Some(channel) = ufbx::as_blend_channel(entry.element)
                        && let Some(shape) = channel.target_shape.as_ref()
                    {
                        let path = format!("key_blocks[\"{}\"].value", escape(&shape.element.name));
                        // Shape weights are percentages.
                        curves.push((path, 0, String::new(), LINEAR, keys(prop, 0, fps, offset, |v| v / 100.)));
                    }
                }
                write(import, bag, &curves)?;
                if !diffuse.is_empty()
                    && let Some(tree) = import.engine.node_tree(target)?
                {
                    let bag = channelbag(import, action, strip, tree, "NODETREE")?;
                    write(import, bag, &diffuse)?;
                }
            }
        }
    }
    Ok(())
}
