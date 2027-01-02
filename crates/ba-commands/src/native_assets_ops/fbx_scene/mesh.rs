//! `fbx_import_mesh.cc`: one mesh data-block per FBX mesh, one object per
//! instance, with vertex groups, shape keys and modifiers.
use super::{Colors, Import, dmat, id_of, inverse, name_or, vector};
use ba_core::dom::{
    Handle, Kind, MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues as Values,
    Result as DomResult, ShimError, mesh::MeshGeometry,
};
use glam::{DMat4, DVec3};
use serde_json::json;
use std::collections::{HashMap, HashSet};

pub(super) fn import(import: &mut Import) -> DomResult<()> {
    let scene = import.scene;
    for source in &scene.meshes {
        if source.element.instances.is_empty() {
            continue;
        }
        import.check_budget()?;
        let data = import.new_data(Kind::Mesh, &source.element.name, "Mesh")?;
        assign_materials(import, data, source)?;
        let typed = geometry(import, data, source)?;
        import.custom_properties(data, &source.element.props)?;
        let decal = import.options.alpha_decals
            && source.materials.iter().any(|m| is_transparent(m));
        let mut first: Option<Handle> = None;
        for node in &source.element.instances {
            let name = if node.is_geometry_transform_helper {
                let parent = node.parent.as_ref().map_or("", |p| &*p.element.name);
                format!("{parent}_GeomAdjust")
            } else {
                node.element.name.to_string()
            };
            let object = import.new_object(&name, "Mesh", Some(data))?;
            import.add_object(node, object)?;
            let is_first = first.is_none();
            if is_first {
                first = Some(object);
                shape_keys(import, data, object, source)?;
                vertex_groups(import, data, object, source)?;
            }
            object_materials(import, object, source, node)?;
            if decal {
                import.engine.set_json(object, "visible_shadow", json!(false))?;
            }
            let placed = skin(import, object, source, node)?;
            if import.options.subdivision
                && source.subdivision_display_mode != ufbx::SubdivisionDisplayMode::Disabled
                && (source.subdivision_preview_levels > 0 || source.subdivision_render_levels > 0)
            {
                let modifier = import.engine.create_modifier(object, "SUBSURF", "Subdivision")?;
                import.engine.set_json(modifier, "levels", json!(source.subdivision_preview_levels))?;
                import.engine.set_json(modifier, "render_levels", json!(source.subdivision_render_levels))?;
                let boundary = if source.subdivision_boundary == ufbx::SubdivisionBoundary::SharpCorners {
                    "PRESERVE_CORNERS"
                } else {
                    "ALL"
                };
                import.engine.set_json(modifier, "boundary_smooth", json!(boundary))?;
            }
            import.custom_properties(object, &node.element.props)?;
            if !placed {
                import.place(node, object)?;
            }
        }
        if typed && import.options.validate_meshes && import.engine.ptr(data, "key")?.is_none() {
            import.written_meshes.push(ba_core::dom::WrittenMesh { mesh: data, typed, new: true });
        }
    }
    Ok(())
}

fn is_transparent(material: &ufbx::Material) -> bool {
    let opacity = &material.pbr.opacity;
    (opacity.has_value && opacity.value_vec4.x < 1.)
        || opacity.texture.is_some()
        || material.fbx.transparency_color.texture.is_some()
}

fn geometry(import: &mut Import, data: Handle, source: &ufbx::Mesh) -> DomResult<bool> {
    let too_large = || ShimError::value("a mesh is too large to import");
    if source.num_vertices > i32::MAX as usize || source.num_indices > i32::MAX as usize {
        return Err(too_large());
    }
    let vertices: &[u32] = &source.vertex_indices;
    // Keep dense meshes in source order without allocating an identity index
    // for each face and corner. A discarded face is the first point that needs a map.
    let mut face_map: Option<Vec<usize>> = None;
    let mut corner_map: Option<Vec<usize>> = None;
    let mut face_offsets = Vec::with_capacity(source.num_faces + 1);
    let mut offset = 0;
    let mut seen = rustc_hash::FxHashSet::default();
    face_offsets.push(0);
    for (index, face) in source.faces.iter().enumerate() {
        let range = face.index_begin as usize..(face.index_begin + face.num_indices) as usize;
        if import.options.validate_meshes {
            let valid = match &vertices[range.clone()] {
                [a, b, c] => a != b && a != c && b != c,
                [a, b, c, d] => a != b && a != c && a != d && b != c && b != d && c != d,
                ring if ring.len() >= 3 => {
                    seen.clear();
                    ring.iter().all(|&c| seen.insert(c))
                }
                _ => false,
            };
            if !valid {
                face_map.get_or_insert_with(|| (0..index).collect());
                continue;
            }
        }
        if let Some(map) = &mut face_map {
            map.push(index);
        }
        if range.start != offset {
            corner_map.get_or_insert_with(|| (0..offset).collect());
        }
        offset += range.len();
        if let Some(map) = &mut corner_map {
            map.extend(range);
        }
        face_offsets.push(offset as i32);
    }
    let face_count = face_offsets.len() - 1;
    if face_count == 0 {
        face_offsets.clear();
    }
    let faces = || (0..face_count).map(|f| face_map.as_ref().map_or(f, |rows| rows[f]));
    let corners = || (0..offset).map(|c| corner_map.as_ref().map_or(c, |rows| rows[c]));
    let corner_verts: Vec<i32> = corners().map(|c| vertices[c] as i32).collect();

    let mut edges = Vec::with_capacity(source.num_edges);
    let has_edge_smoothing = source.edge_smoothing.len() == source.num_edges && source.num_edges > 0;
    let has_edge_crease = source.edge_crease.len() == source.num_edges && source.num_edges > 0;
    let keep_edge_indices = has_edge_smoothing || has_edge_crease;
    let mut kept_edges = Vec::with_capacity(if keep_edge_indices { source.num_edges } else { 0 });
    let mut unique = rustc_hash::FxHashSet::with_capacity_and_hasher(source.num_edges, Default::default());
    for (index, edge) in source.edges.iter().enumerate() {
        let (a, b) = (vertices[edge.a as usize] as i32, vertices[edge.b as usize] as i32);
        if a == b || !unique.insert((a.min(b), a.max(b))) {
            continue;
        }
        edges.push([a, b]);
        if keep_edge_indices {
            kept_edges.push(index);
        }
    }
    drop(unique);

    let scaled_offset = import.options.decal_offset;
    let turn = import.bake_turn().unwrap_or(DMat4::IDENTITY);
    let mut positions: Vec<[f32; 3]> =
        source.vertices.iter().map(|&v| turn.transform_point3(vector(v)).as_vec3().to_array()).collect();
    if scaled_offset != 0.
        && import.options.alpha_decals
        && source.materials.iter().any(|m| is_transparent(m))
        && source.vertex_normal.exists
    {
        let mut normals = vec![DVec3::ZERO; positions.len()];
        for c in corners() {
            let normal = source.vertex_normal.values[source.vertex_normal.indices[c] as usize];
            normals[vertices[c] as usize] += turn.transform_vector3(vector(normal));
        }
        for (position, normal) in positions.iter_mut().zip(normals) {
            let offset = normal.normalize_or_zero().as_vec3() * scaled_offset;
            *position = [position[0] + offset.x, position[1] + offset.y, position[2] + offset.z];
        }
    }

    let uv_names = unique_names(source.uv_sets.iter().map(|set| &*set.name), "UVMap");
    let uv = |set: &ufbx::UvSet| -> Vec<[f32; 2]> {
        corners().map(|c| {
                let v = set.vertex_uv.values[set.vertex_uv.indices[c] as usize];
                [v.x as f32, v.y as f32]
            })
            .collect()
    };
    let primary = uv_names.first().is_some_and(|name| name == "UVMap");
    let material_indices = if source.face_material.len() == source.num_faces {
        faces().map(|f| source.face_material[f] as i32).collect()
    } else {
        Vec::new()
    };
    let smoothing = source.face_smoothing.len() == source.num_faces && source.num_faces > 0;
    let sharp_face = if smoothing {
        faces().map(|f| !source.face_smoothing[f]).collect()
    } else {
        vec![false; face_count]
    };
    let sharp_edge = if has_edge_smoothing {
        kept_edges.iter().map(|&e| !source.edge_smoothing[e]).collect()
    } else {
        Vec::new()
    };
    let edge_count = edges.len();
    let typed = import.engine.mesh_replace_owned_with_proof(data, MeshGeometry {
        positions,
        edges,
        face_offsets,
        corner_verts,
        uvs: if primary { source.uv_sets.first().map_or_else(Vec::new, |set| uv(set)) } else { Vec::new() },
        material_indices,
        sharp_face,
        sharp_edge,
    }, false)?;

    for (index, (set, name)) in source.uv_sets.iter().zip(&uv_names).enumerate() {
        if index == 0 && primary {
            continue;
        }
        import.engine.mesh_attribute_set_owned_floats(data, name, Domain::Corner, Type::Float2,
            bytemuck::allocation::cast_vec(uv(set)))?;
    }
    if let Some(name) = uv_names.first() {
        import.engine.set_str(data, "active_uv_map_attribute", name)?;
        import.engine.set_str(data, "default_uv_map_attribute", name)?;
    }
    if has_edge_crease {
        // The Python importer squared the values it read.
        let mut creases: Vec<f32> =
            kept_edges.iter().map(|&e| (source.edge_crease[e] as f32).max(0.).sqrt()).collect();
        let total = import.engine.get_json(data, "edges_len").ok().and_then(|v| v.as_u64());
        creases.resize(total.map_or(edge_count, |t| t as usize), 0.);
        import.engine.mesh_attribute_set_owned_floats(data, "crease_edge", Domain::Edge, Type::Float, creases)?;
    }

    if import.options.colors != Colors::None {
        let names = unique_names(source.color_sets.iter().map(|set| &*set.name), "Color");
        for (set, name) in source.color_sets.iter().zip(&names) {
            let color = |c: usize| set.vertex_color.values[set.vertex_color.indices[c] as usize];
            if import.options.colors == Colors::Srgb {
                let byte = |v: f64| (v as f32 * 255. + 0.5).clamp(0., 255.) as u8;
                let values: Vec<u8> = corners()
                    .flat_map(|c| {
                        let v = color(c);
                        [byte(v.x), byte(v.y), byte(v.z), byte(v.w)]
                    })
                    .collect();
                import.engine.mesh_attribute_set(data, name, Domain::Corner, Type::ByteColor, Values::Bytes(&values))?;
            } else {
                let values: Vec<f32> = corners()
                    .flat_map(|c| {
                        let v = color(c);
                        [v.x as f32, v.y as f32, v.z as f32, v.w as f32]
                    })
                    .collect();
                import.engine.mesh_attribute_set_owned_floats(data, name, Domain::Corner, Type::FloatColor, values)?;
            }
        }
        if let Some(name) = names.first() {
            import.engine.set_str(data, "active_color_attribute", name)?;
            import.engine.set_str(data, "default_color_attribute", name)?;
        }
    }

    if import.options.custom_normals && source.vertex_normal.exists {
        if offset == 0 {
            import.engine.mesh_set_packed_corner_normals(data, &[])?;
        } else {
            let values: Vec<_> = corners().map(|c| {
                let normal = source.vertex_normal.values[source.vertex_normal.indices[c] as usize];
                turn.transform_vector3(vector(normal)).as_vec3().to_array()
            }).collect();
            import.engine.mesh_set_import_normals(data, &values, false)?;
        }
    }
    Ok(typed)
}

/// `BKE_attribute_calc_unique_name` over one kind of layer.
fn unique_names<'a>(names: impl Iterator<Item = &'a str>, fallback: &str) -> Vec<String> {
    let mut used = HashSet::new();
    names
        .map(|name| {
            let wanted = name_or(name, fallback);
            let mut unique = wanted.to_owned();
            let mut number = 0;
            while !used.insert(unique.clone()) {
                number += 1;
                unique = format!("{wanted}.{number:03}");
            }
            unique
        })
        .collect()
}

fn shape_keys(import: &mut Import, data: Handle, object: Handle, source: &ufbx::Mesh) -> DomResult<()> {
    // Blender adds the file's raw offsets to the baked basis, undoing neither
    // the unit scale nor the axis conversion for them.
    let turn = import.bake_turn().unwrap_or(DMat4::IDENTITY);
    let raw = import.legacy_bake_unit().recip() as f32;
    let mut positions = None;
    let mut key = None;
    for deformer in &source.blend_deformers {
        for channel in &deformer.channels {
            let Some(shape) = channel.target_shape.as_ref() else { continue };
            if key.is_none() {
                let basis = import.engine.shape_key_add(object, "Basis", false)?;
                import.engine.set_json(basis, "value", json!(if import.options.legacy { 1. } else { 0. }))?;
                key = import.engine.ptr(data, "key")?;
            }
            let block = import.engine.shape_key_add(object, name_or(&shape.element.name, "Key"), false)?;
            let mut points = positions.get_or_insert_with(|| {
                source.vertices.iter().map(|&v| turn.transform_point3(vector(v)).as_vec3().to_array()).collect::<Vec<_>>()
            }).clone();
            for (&vertex, &delta) in shape.offset_vertices.iter().zip(shape.position_offsets.iter()) {
                if let Some(point) = points.get_mut(vertex as usize) {
                    let delta = vector(delta).as_vec3() * raw;
                    *point = [point[0] + delta.x, point[1] + delta.y, point[2] + delta.z];
                }
            }
            import.engine.key_block_set_points_flat(block, points.as_flattened())?;
            let weight = channel.weight;
            if weight < 0. {
                import.engine.set_json(block, "slider_min", json!(weight))?;
            }
            if weight > 1. {
                import.engine.set_json(block, "slider_max", json!(weight))?;
            }
            import.engine.set_json(block, "value", json!(weight))?;
            if let Some(key) = key {
                import.map.shape_keys.insert(channel.element.element_id, key);
            }
        }
    }
    Ok(())
}

/// The bone groups of the skins, then Blender's per-shape `FullWeights` groups.
fn vertex_groups(import: &mut Import, data: Handle, object: Handle, source: &ufbx::Mesh) -> DomResult<()> {
    let count = source.num_vertices;
    let mut groups: Vec<(String, Vec<i32>, Vec<f32>)> = Vec::new();
    let mut slots = Vec::<rustc_hash::FxHashMap<u32, u32>>::new();
    let mut by_name = HashMap::new();
    let mut set = |name: &str, vertices: &[u32], weights: &[f64]| {
        let rows = vertices.len().min(weights.len());
        if rows == 0 {
            return;
        }
        let group = *by_name.entry(name.to_owned()).or_insert_with(|| {
            let capacity = rows.min(count);
            groups.push((name.to_owned(), Vec::with_capacity(capacity), Vec::with_capacity(capacity)));
            slots.push(rustc_hash::FxHashMap::with_capacity_and_hasher(capacity, Default::default()));
            groups.len() - 1
        });
        let (_, out_vertices, out_weights) = &mut groups[group];
        for (&vertex, &weight) in vertices.iter().zip(weights) {
            if vertex as usize >= count {
                continue;
            }
            let weight = if weight.is_finite() { weight.clamp(0., 1.) as f32 } else { 0. };
            match slots[group].entry(vertex) {
                std::collections::hash_map::Entry::Occupied(entry) => {
                    out_weights[*entry.get() as usize] = weight;
                }
                std::collections::hash_map::Entry::Vacant(entry) => {
                    entry.insert(out_vertices.len() as u32);
                    out_vertices.push(vertex as i32);
                    out_weights.push(weight);
                }
            }
        }
    };
    for skin in &source.skin_deformers {
        if !usable(source, skin) {
            continue;
        }
        for cluster in &skin.clusters {
            if cluster.num_weights == 0 {
                continue;
            }
            let name = cluster.bone_node.as_ref()
                .and_then(|bone| import.map.names.get(&id_of(bone)))
                .cloned()
                .unwrap_or_default();
            set(&name, &cluster.vertices, &cluster.weights);
        }
    }
    let mut shape_groups = Vec::new();
    for deformer in &source.blend_deformers {
        for channel in &deformer.channels {
            let Some(shape) = channel.target_shape.as_ref() else { continue };
            let weights: &[f64] = &shape.offset_weights;
            // All ones does nothing, and weights outside 0..1 are invalid files.
            if weights.len() != shape.num_offsets
                || weights.iter().all(|&w| w == 1.)
                || weights.iter().any(|&w| !(0. ..=1.).contains(&w))
            {
                continue;
            }
            let name = name_or(&shape.element.name, "Key").to_owned();
            set(&name, &shape.offset_vertices, weights);
            shape_groups.push(name);
        }
    }
    drop(slots);
    if groups.is_empty() {
        return Ok(());
    }
    import.engine.vertex_groups_assign_batch(object, &groups)?;
    if let Some(key) = import.engine.ptr(data, "key")? {
        for block in import.engine.collection_items(key, "key_blocks")? {
            let name = import.engine.value(block)?.string("name").to_owned();
            if shape_groups.contains(&name) {
                import.engine.set_str(block, "vertex_group", &name)?;
            }
        }
    }
    Ok(())
}

fn usable(mesh: &ufbx::Mesh, skin: &ufbx::SkinDeformer) -> bool {
    !skin.clusters.is_empty() && mesh.num_vertices > 0 && skin.vertices.len() == mesh.num_vertices
}

/// Whether each FBX mesh material has a slot, in slot order.
fn assign_materials(import: &mut Import, data: Handle, source: &ufbx::Mesh) -> DomResult<()> {
    for material in &source.materials {
        if let Some(&handle) = import.map.materials.get(&material.element.element_id) {
            import.engine.append_material(data, handle)?;
        }
    }
    Ok(())
}

/// Node materials differing from the mesh's are linked to the object.
fn object_materials(import: &mut Import, object: Handle, source: &ufbx::Mesh, node: &ufbx::Node) -> DomResult<()> {
    if source.materials.is_empty() || node.materials.len() != source.materials.len() {
        return Ok(());
    }
    let mut slot = 0;
    for (mesh_material, node_material) in source.materials.iter().zip(node.materials.iter()) {
        let of = |id: u32| import.map.materials.get(&id).copied();
        let (mesh_material, node_material) =
            (of(mesh_material.element.element_id), of(node_material.element.element_id));
        let Some(mesh_material) = mesh_material else { continue };
        if let Some(node_material) = node_material.filter(|&m| m != mesh_material) {
            import.engine.set_material_slot_link(object, slot, "OBJECT")?;
            import.engine.set_material_slot(object, slot, Some(node_material))?;
        }
        slot += 1;
    }
    Ok(())
}

/// Armature modifiers, and parenting to the first armature. Returns whether
/// the object's transform is set by that.
fn skin(import: &mut Import, object: Handle, source: &ufbx::Mesh, node: &ufbx::Node) -> DomResult<bool> {
    let mut placed = false;
    for skin in &source.skin_deformers {
        if !usable(source, skin) {
            continue;
        }
        let armature = skin.clusters.iter()
            .filter(|c| c.num_weights > 0)
            .find_map(|c| c.bone_node.as_ref().and_then(|b| import.map.bone_armature.get(&id_of(b))))
            .copied();
        let Some(armature) = armature else { continue };
        let name = import.engine.value(armature)?.id_name().to_owned();
        let modifier = import.engine.create_modifier(object, "ARMATURE", &name)?;
        import.engine.set_ptr(modifier, "object", Some(armature))?;
        if placed {
            continue;
        }
        placed = true;
        import.engine.set_ptr(object, "parent", Some(armature))?;
        import.map.parented.insert(object);
        import.map.armature_meshes.insert(object);
        let identity = glam::DMat4::IDENTITY;
        let to_node = import.map.armature_node.get(&armature).copied().unwrap_or(identity);
        let to_pose = import.map.armature_pose.get(&armature).copied().unwrap_or(identity);
        let matrix = to_node * import.geometry_world(node);
        // The mesh may be bound in a pose other than its node's.
        let bind = if import.options.legacy {
            // The Python importer binds every object using this Geometry
            // to the same cluster transform, not the individual Model pose.
            skin.clusters.iter().filter(|cluster| cluster.bone_node.as_ref().is_some_and(|bone| {
                import.map.bone_armature.get(&id_of(bone)) == Some(&armature)
            })).last().map(|cluster| {
                let mut bind = import.correction * dmat(&cluster.bind_to_world) * dmat(&cluster.geometry_to_bone);
                if import.options.bake_space_transform {
                    bind *= glam::DMat4::from_scale(DVec3::splat(import.scene.metadata.geometry_scale.recip()));
                }
                bind
            })
        } else {
            None
        }.unwrap_or_else(|| import.bind_matrix(node));
        // Baked data needs the conversion removed from the object; the bind
        // matrix shares it, so the parent inverse is the same. A skinned mesh's
        // bind removes the armature's unit conversion twice.
        let baked = if import.options.legacy && import.options.bake_space_transform {
            let unit = import.legacy_bake_unit();
            matrix * glam::DMat4::from_scale(DVec3::splat(unit * unit))
        } else {
            matrix
        };
        import.apply_matrix(object, baked)?;
        let parent_inverse = to_pose * (bind * inverse(matrix));
        import.engine.set_vec(object, "matrix_parent_inverse", &parent_inverse.as_mat4().to_cols_array())?;
    }
    Ok(placed)
}
