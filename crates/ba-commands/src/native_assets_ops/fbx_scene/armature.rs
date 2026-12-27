//! `fbx_import_armature.cc`: armatures for bone hierarchies, their rest bones
//! from the bind matrices and their pose from the node transforms.
use super::{Import, dmat, id_of, inverse, name_or, vector};
use ba_core::dom::{Handle, Kind, NativeEngine, Result as DomResult, ShimError};
use glam::{DMat3, DMat4, DQuat, DVec3, Mat3};
use serde_json::json;
use std::collections::{HashMap, HashSet};

struct Bone<'s> {
    node: &'s ufbx::Node,
    name: String,
    parent: Option<usize>,
    /// Rest matrix in armature space, with unit axes.
    matrix: DMat4,
    length: f64,
    tail: DVec3,
    connected: bool,
}

pub(super) fn import(import: &mut Import) -> DomResult<()> {
    let scene = import.scene;
    // Bind matrices: bind poses, overridden by skin clusters.
    for pose in &scene.poses {
        if !pose.is_bind_pose {
            continue;
        }
        for bone in &pose.bone_poses {
            let matrix = import.correction * dmat(&bone.bone_to_world);
            import.map.bind.insert(id_of(&bone.bone_node), matrix);
        }
    }
    for skin in &scene.skin_deformers {
        for cluster in &skin.clusters {
            let Some(bone) = cluster.bone_node.as_ref() else { continue };
            let matrix = import.correction * dmat(&cluster.bind_to_world);
            import.map.bind.insert(id_of(bone), matrix);
            import.map.skinned.insert(id_of(bone));
        }
    }
    find_armatures(import, &scene.root_node)
}

pub(super) fn needs_armature(node: &ufbx::Node) -> bool {
    node.bone.as_ref().is_some_and(|bone| bone.is_root)
        || node.children.iter().any(|child| child.bone.as_ref().is_some_and(|bone| !bone.is_root))
}

/// Every bone below `root`, and the nodes between them that Blender has to
/// make bones of.
fn bone_nodes(root: &ufbx::Node) -> HashSet<u32> {
    fn visit<'s>(node: &'s ufbx::Node, ancestors: &mut Vec<&'s ufbx::Node>, found: &mut HashSet<u32>) {
        if node.bone.is_some() {
            found.insert(id_of(node));
            // The root itself stays the armature object.
            for ancestor in ancestors.iter().skip(1) {
                if ancestor.bone.is_none() {
                    found.insert(id_of(ancestor));
                }
            }
        }
        ancestors.push(node);
        for child in &node.children {
            visit(child, ancestors, found);
        }
        ancestors.pop();
    }
    let mut found = HashSet::new();
    visit(root, &mut Vec::new(), &mut found);
    found
}

fn find_armatures(import: &mut Import, node: &ufbx::Node) -> DomResult<()> {
    if needs_armature(node) {
        import.check_budget()?;
        build(import, node)?;
    }
    for child in &node.children {
        if !import.map.blender_bones.contains(&id_of(child)) {
            find_armatures(import, child)?;
        }
    }
    Ok(())
}

/// The armature object of `node`, and the matrix taking the world to it.
fn armature_object(import: &mut Import, node: &ufbx::Node) -> DomResult<(Handle, Handle, DMat4)> {
    let data = import.new_data(Kind::Armature, &node.element.name, "Armature")?;
    let object = import.new_object(&node.element.name, "Armature", Some(data))?;
    import.engine.set_json(object, "show_in_front", json!(true))?;
    import.map.imported.push(object);
    let (to_node, to_pose) = if node.is_root {
        // Root armatures turn and scale as `ufbx` converts every other node.
        let root = import.scene.metadata.root_rotation;
        let global = import.correction
            * DMat4::from_scale_rotation_translation(
                DVec3::splat(import.scene.metadata.root_scale),
                DQuat::from_xyzw(root.x, root.y, root.z, root.w),
                DVec3::ZERO,
            );
        let global = import.unbaked_world(global);
        import.apply_matrix(object, global)?;
        (inverse(global), inverse(global))
    } else {
        import.map.objects.insert(id_of(node), object);
        import.map.object_nodes.push(id_of(node));
        import.custom_properties(object, &node.element.props)?;
        import.place(node, object)?;
        let world = import.world(node);
        let to_node = inverse(import.unbaked_world(world));
        let posed = node.bind_pose.as_ref()
            .filter(|pose| pose.is_bind_pose)
            .and_then(|pose| pose.bone_poses.iter().find(|bone| id_of(&bone.bone_node) == id_of(node)))
            .map(|bone| inverse(import.unbaked_world(import.correction * dmat(&bone.bone_to_world))));
        (to_node, posed.unwrap_or(to_node))
    };
    import.map.armature_node.insert(object, to_node);
    import.map.armature_pose.insert(object, to_pose);
    Ok((object, data, to_pose))
}

fn unit_axes(m: DMat4) -> DMat4 {
    DMat4::from_cols(
        m.x_axis.truncate().normalize_or_zero().extend(0.),
        m.y_axis.truncate().normalize_or_zero().extend(0.),
        m.z_axis.truncate().normalize_or_zero().extend(0.),
        m.w_axis,
    )
}

#[allow(clippy::too_many_arguments)]
fn collect<'s>(
    import: &mut Import,
    node: &'s ufbx::Node,
    armature: Handle,
    members: &HashSet<u32>,
    parent: Option<usize>,
    parent_matrix: DMat4,
    to_armature: DMat4,
    parent_length: f64,
    used: &mut HashSet<String>,
    bones: &mut Vec<Bone<'s>>,
) -> DomResult<()> {
    let wanted = if node.is_geometry_transform_helper {
        let parent = node.parent.as_ref().map_or("", |p| &*p.element.name);
        format!("{}_GeomAdjust", name_or(parent, "Bone"))
    } else {
        name_or(&node.element.name, "Bone").to_owned()
    };
    let wanted = &wanted[..wanted.floor_char_boundary(wanted.len().min(63))];
    let mut name = wanted.to_owned();
    let mut number = 0;
    while !used.insert(name.clone()) {
        number += 1;
        name = format!("{wanted}.{number:03}");
    }
    let id = id_of(node);
    import.map.names.insert(id, name.clone());
    import.map.blender_bones.insert(id);
    import.map.bone_armature.insert(id, armature);

    let mut matrix = unit_axes(to_armature * import.bone_bind_matrix(node));
    let mut length = 0.;
    let mut children = 0;
    for child in &node.children {
        if !members.contains(&id_of(child)) {
            continue;
        }
        // The posed position when the child is skinned or posed.
        length += if import.map.bind.contains_key(&id_of(child)) {
            import.local_bind_matrix(child, to_armature).w_axis.truncate().length()
        } else {
            vector(child.local_transform.translation).length() / import.legacy_bake_unit()
        };
        children += 1;
    }
    if children > 0 {
        length /= f64::from(children);
    } else {
        length = parent_length;
        if !import.map.bind.contains_key(&id) {
            matrix = unit_axes(parent_matrix * import.bone_local(dmat(&ufbx::transform_to_matrix(&node.local_transform))));
        }
    }
    // Zero-length bones would collapse into their parent.
    let length = length.max(0.01);
    import.map.lengths.insert(id, length);
    let head = matrix.w_axis.truncate();
    let tail = head + matrix.y_axis.truncate() * length;
    // Connected when the head sits on the parent's tail at rest and as posed.
    let mut connected = false;
    if let Some(above) = parent
        && head.distance_squared(bones[above].tail) < 1e-8
        && let Some(parent_node) = node.parent.as_ref()
    {
        let own = import.world(node).w_axis.truncate();
        let parent_world = import.world(parent_node);
        let end = import.unbaked_world(parent_world).transform_point3(DVec3::new(0., parent_length, 0.));
        connected = own.distance_squared(end) < 1e-8;
    }
    let index = bones.len();
    bones.push(Bone { node, name, parent, matrix, length, tail, connected });

    for child in &node.children {
        if !members.contains(&id_of(child)) {
            continue;
        }
        if import.options.ignore_leaf_bones
            && node.children.len() == 1
            && child.children.is_empty()
            && !import.map.skinned.contains(&id_of(child))
        {
            // Recorded so that no empty is made for it either.
            import.map.blender_bones.insert(id_of(child));
            continue;
        }
        collect(import, child, armature, members, Some(index), matrix, to_armature, length, used, bones)?;
    }
    Ok(())
}

/// The axis-aligned direction `v` mostly points along.
fn dominant_axis(v: DVec3) -> DVec3 {
    let sign = |x: f64| if x >= 0. { 1. } else { -1. };
    let a = v.abs();
    if a.x > a.y && a.x > a.z {
        DVec3::new(sign(v.x), 0., 0.)
    } else if a.y > a.z && a.y >= a.x {
        DVec3::new(0., sign(v.y), 0.)
    } else {
        DVec3::new(0., 0., sign(v.z))
    }
}

/// `automatic_bone_orientation` and the bone axis options: turn each rest bone
/// about its head.
fn orient(import: &mut Import, bones: &mut [Bone]) {
    let turn = |forward: DVec3, up: DVec3| {
        DMat4::from_mat3(DMat3::from_cols(forward, up, forward.cross(up)))
    };
    let automatic = import.options.automatic_bone_orientation;
    let (primary, secondary) = (import.options.primary_bone_axis, import.options.secondary_bone_axis);
    let fixed = (primary != DVec3::Y || secondary != DVec3::X) && primary.dot(secondary) == 0.;
    if !automatic && !fixed {
        return;
    }
    let mut turns = vec![DMat4::IDENTITY; bones.len()];
    let mut targets = vec![Vec::new(); bones.len()];
    for (i, bone) in bones.iter().enumerate() {
        if let Some(parent) = bone.parent {
            targets[parent].push(i);
        }
    }
    for i in 0..bones.len() {
        turns[i] = if automatic {
            let to_bone = inverse(bones[i].matrix);
            let towards = targets[i].iter()
                .map(|&child| (to_bone * bones[child].matrix).w_axis.truncate())
                .map(DVec3::normalize_or_zero)
                .fold(DVec3::ZERO, |a, b| a + b);
            if towards == DVec3::ZERO {
                bones[i].parent.map_or(DMat4::IDENTITY, |p| turns[p])
            } else {
                let up = dominant_axis(towards);
                let forward = if up.x == 0. { DVec3::X } else { DVec3::Y };
                turn(forward, up)
            }
        } else {
            turn(secondary, primary)
        };
    }
    for (bone, turn) in bones.iter_mut().zip(turns) {
        if turn != DMat4::IDENTITY {
            import.map.corrections.insert(id_of(bone.node), turn);
            bone.matrix *= turn;
            bone.tail = bone.matrix.w_axis.truncate() + bone.matrix.y_axis.truncate() * bone.length;
        }
    }
}

/// `force_connect_children`: bring each tail to its children's mean head.
fn connect(bones: &mut [Bone]) {
    let mut children = vec![Vec::new(); bones.len()];
    for (i, bone) in bones.iter().enumerate() {
        if let Some(parent) = bone.parent {
            children[parent].push(i);
        }
    }
    let close = |a: DVec3, b: DVec3| a.abs_diff_eq(b, 1e-6);
    for i in 0..bones.len() {
        let tail = bones[i].tail;
        let mut apart = Vec::new();
        let mut matched = false;
        for &child in &children[i] {
            let head = bones[child].matrix.w_axis.truncate();
            if close(tail, head) {
                bones[child].connected = true;
                matched = true;
            } else {
                apart.push(child);
            }
        }
        // A child already on the tail keeps the tail where it is.
        if matched || apart.is_empty() {
            continue;
        }
        let head = bones[i].matrix.w_axis.truncate();
        let mut end = apart.iter().map(|&c| bones[c].matrix.w_axis.truncate())
            .fold(DVec3::ZERO, |a, b| a + b) / apart.len() as f64;
        if end.distance(head) < 1e-2 {
            end = head + (bones[i].tail - head).normalize_or_zero() * 0.01;
        }
        bones[i].tail = end;
        for child in apart {
            if close(end, bones[child].matrix.w_axis.truncate()) {
                bones[child].connected = true;
            }
        }
    }
}

fn build(import: &mut Import, node: &ufbx::Node) -> DomResult<()> {
    let (object, data, to_armature) = armature_object(import, node)?;
    let members = bone_nodes(node);
    let name = import.engine.value(object)?.id_name().to_owned();
    import.map.names.insert(id_of(node), name);
    let mut bones = Vec::new();
    let mut used = HashSet::new();
    for child in &node.children {
        if members.contains(&id_of(child)) {
            collect(import, child, object, &members, None, DMat4::IDENTITY, to_armature, 1., &mut used, &mut bones)?;
        }
    }
    orient(import, &mut bones);
    if import.options.force_connect_children {
        connect(&mut bones);
    }
    let mut handles = Vec::with_capacity(bones.len());
    for bone in &bones {
        let head = bone.matrix.w_axis.truncate().as_vec3();
        let tail = bone.tail.as_vec3();
        let z = bone.matrix.z_axis.truncate().as_vec3();
        let rest = Mat3::from_cols_array(&NativeEngine::bone_rest_matrix((tail - head).to_array(), 0.));
        let local = rest.transpose() * z;
        let roll = local.x.atan2(local.z);
        let parent = bone.parent.map(|p| handles[p]);
        let handle = import.engine.create_bone_with_roll(
            data, &bone.name, head.to_array(), tail.to_array(), parent, roll,
        )?;
        if bone.connected {
            import.engine.set_json(handle, "use_connect", json!(true))?;
        }
        if bone.node.inherit_mode == ufbx::InheritMode::IgnoreParentScale {
            import.engine.set_json(handle, "inherit_scale", json!("NONE"))?;
        }
        handles.push(handle);
    }
    if bones.is_empty() {
        return Ok(());
    }

    let pose = import.engine.ensure_object_pose(object)?.ok_or_else(|| ShimError::missing("armature pose"))?;
    let mut channels = HashMap::new();
    for channel in import.engine.collection_items(pose, "bones")? {
        channels.insert(import.engine.value(channel)?.string("name").to_owned(), channel);
    }
    for bone in &bones {
        let Some(&channel) = channels.get(&bone.name) else { continue };
        import.user_properties(channel, &bone.node.element.props)?;
        if !import.map.bind.contains_key(&id_of(bone.node)) {
            continue;
        }
        let rest = import.local_bind_matrix(bone.node, to_armature);
        let local = if bone.node.node_depth <= 1 {
            let world = import.world(bone.node);
            to_armature * import.unbaked_world(world)
        } else {
            import.bone_local(dmat(&ufbx::transform_to_matrix(&bone.node.local_transform)))
        };
        let basis = import.pose_matrix(bone.node, local, inverse(rest));
        let (location, rotation, scale) = super::trs(basis);
        import.engine.set_vec(channel, "location", &location.to_array())?;
        import.engine.set_vec(channel, "rotation_quaternion", &[rotation.w, rotation.x, rotation.y, rotation.z])?;
        import.engine.set_vec(channel, "scale", &scale.to_array())?;
    }
    Ok(())
}
