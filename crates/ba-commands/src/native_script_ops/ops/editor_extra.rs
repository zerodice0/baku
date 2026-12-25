use super::data_blocks::operator_bool;
use super::mesh_edit;
use super::*;

const FINISHED: &str = "FINISHED";

pub(super) const OPS: &[Op] = &[
    Op { id: "clip.add_marker", keys: &["location"], poll: has_clip, run: clip_marker },
    Op { id: "clip.select_all", keys: &["action"], poll: has_clip, run: clip_select },
    Op { id: "clip.set_active_clip", keys: &[], poll: has_clip, run: clip_activate },
    Op { id: "paint.add_simple_uvs", keys: &[], poll: texture_paint, run: simple_uvs },
    Op { id: "paint.add_texture_paint_slot", keys: &["type", "slot_type", "name", "color", "width", "height", "alpha", "generated_type", "float", "tiled", "domain", "data_type"], poll: texture_paint, run: paint_slot },
    Op { id: "view3d.edit_mesh_extrude_individual_move", keys: &[], poll: view_extrude, run: extrude::<0> },
    Op { id: "view3d.edit_mesh_extrude_move_normal", keys: &["dissolve_and_intersect"], poll: view_extrude, run: extrude::<1> },
    Op { id: "view3d.edit_mesh_extrude_move_shrink_fatten", keys: &[], poll: view_extrude, run: extrude::<2> },
    Op { id: "view3d.edit_mesh_extrude_manifold_normal", keys: &[], poll: view_extrude, run: extrude::<3> },
];

fn clip(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    let Some((20, space)) = t.area_space(e) else { return Err(ShimError::missing("no clip editor")); };
    e.ptr(space, "clip")?.ok_or_else(|| ShimError::missing("no clip in the editor"))
}
fn has_clip(e: &NativeEngine, t: &Targets, _: &str) -> bool { clip(e, t).is_ok() }

fn clip_marker(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut location = [0.; 2];
    if let Some(raw) = k.get("location") {
        let coordinates = raw.as_array().filter(|v| v.len() == 2).ok_or_else(|| ShimError::value("'location' expects two coordinates"))?;
        for (value, coord) in location.iter_mut().zip(coordinates) {
            *value = coord.as_f64().map(|n| n as f32).filter(|n| n.is_finite()).ok_or_else(|| ShimError::value("'location' expects finite coordinates"))?;
        }
    }
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as i32;
    e.clip_add_marker(clip(e, t)?, frame, location)?;
    Ok(FINISHED)
}

fn clip_select(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = choice(k, "action", "TOGGLE", &["TOGGLE", "SELECT", "DESELECT", "INVERT"])?;
    e.clip_select_tracks(clip(e, t)?, action)?;
    Ok(FINISHED)
}

fn clip_activate(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.set_ptr(t.scene(e)?, "active_clip", Some(clip(e, t)?))?;
    Ok(FINISHED)
}

fn texture_paint(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "TEXTURE_PAINT" && t.active(e).is_some_and(|object| {
        e.value(object).is_ok_and(|v| v.follow("data").is_some_and(|mesh| mesh.ty() == "Mesh"))
    })
}

fn simple_uvs(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
    use glam::{Vec2, Vec3};
    let object = t.active(e).ok_or_else(|| ShimError::missing("no paint object"))?;
    let mesh = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("no paint mesh"))?;
    let geometry = e.mesh_read(mesh)?;
    let project = |p: Vec3, axis| match axis {
        0 => Vec2::new(p.z, -p.y),
        1 => Vec2::new(p.z, -p.x),
        _ => Vec2::new(p.y, -p.x),
    };
    let unsupported = || ShimError::unsupported("paint.add_simple_uvs cannot pack this mesh's projected UV islands");
    let faces = geometry.face_offsets.windows(2).map(|w| w[0] as usize..w[1] as usize).collect::<Vec<_>>();
    if faces.is_empty() { return Ok("CANCELLED"); }
    let mut charts = Vec::with_capacity(faces.len());
    let mut box_faces = 0;
    for corners in &faces {
        let mut iter = corners.clone().map(|i| Vec3::from_array(geometry.positions[geometry.corner_verts[i] as usize]));
        let first = iter.next().ok_or_else(unsupported)?;
        let mut previous = iter.next().ok_or_else(unsupported)?;
        let mut normal = Vec3::ZERO;
        for p in iter {
            normal += (previous - first).cross(p - first);
            previous = p;
        }
        let absolute = normal.abs();
        let axis = if absolute.x >= absolute.y && absolute.x >= absolute.z { 0 } else if absolute.y >= absolute.z { 1 } else { 2 };
        if absolute[axis] <= f32::EPSILON { return Err(unsupported()); }
        let negative = normal[axis] < 0.;
        let points = corners.clone().map(|i| project(Vec3::from_array(geometry.positions[geometry.corner_verts[i] as usize]), axis));
        let (min, max) = points.fold((Vec2::splat(f32::INFINITY), Vec2::splat(f32::NEG_INFINITY)), |(lo, hi), p| (lo.min(p), hi.max(p)));
        if corners.len() == 4 && absolute[axis] == absolute.element_sum() {
            box_faces |= 1 << (axis * 2 + usize::from(negative));
        }
        charts.push((axis, negative, min, max));
    }
    let extent = (charts[0].3 - charts[0].2).x;
    let stack = faces.len() == 6 && geometry.positions.len() == 8 && box_faces == 0b11_1111
        && charts.iter().all(|&(_, _, min, max)| (max - min - Vec2::splat(extent)).abs().max_element() <= 1e-6);
    if faces.len() != 1 && !stack { return Err(unsupported()); }
    let mut uv = Vec::with_capacity(2 * geometry.corner_verts.len());
    let margin = 1e-4;
    let cell = if stack { 0.5 } else { 1. };
    for (range, &(axis, negative, min, max)) in faces.iter().zip(&charts) {
        let span = max - min;
        let scale = (cell - 2. * margin) / span.max_element();
        let flip = !stack && span.x > span.y;
        let offset = if stack && negative != charts[0].1 { cell } else { 0. };
        for i in range.clone() {
            let p = Vec3::from_array(geometry.positions[geometry.corner_verts[i] as usize]);
            let q = (project(p, axis) - min) * scale;
            uv.extend(if flip { [span.y * scale - q.y + margin, q.x + margin] } else { [q.x + margin, q.y + offset + margin] });
        }
    }
    let record = e.value(mesh)?;
    let layer = geometry.uv_map(record.string("active_uv_map_attribute"))
        .or_else(|| geometry.uv_map(record.string("default_uv_map_attribute")))
        .or_else(|| geometry.uv_maps.first());
    if let Some(layer) = layer {
        e.foreach_set_floats(mesh, "uv_layers", &format!("{}.uv", layer.name), &uv)?;
    } else {
        let attributes = e.mesh_attributes(mesh)?;
        let mut name = "UVMap".to_owned();
        for i in 1..=attributes.len() {
            if !attributes.iter().any(|a| a.name == name) { break; }
            name = format!("UVMap.{i:03}");
        }
        e.mesh_attribute_set(mesh, &name, MeshAttributeDomain::Corner, MeshAttributeType::Float2, MeshAttributeValues::Floats(&uv))?;
        e.set_json(mesh, "active_uv_map_attribute", json!(name))?;
    }
    Ok(FINISHED)
}

fn paint_slot(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind = choice(k, "type", "BASE_COLOR", &["BASE_COLOR", "SPECULAR", "ROUGHNESS", "METALLIC", "NORMAL", "BUMP", "DISPLACEMENT"])?;
    choice(k, "slot_type", "IMAGE", &["IMAGE", "COLOR_ATTRIBUTE"])?;
    choice(k, "domain", "POINT", &["POINT", "CORNER"])?;
    choice(k, "data_type", "FLOAT_COLOR", &["FLOAT_COLOR", "BYTE_COLOR"])?;
    let generated = choice(k, "generated_type", "BLANK", &["BLANK", "UV_GRID", "COLOR_GRID"])?;
    let name = match k.get("name") {
        Some(v) => v.as_str().ok_or_else(|| ShimError::value("'name' expects a string"))?,
        None => "Untitled",
    };
    let width = count(k, "width", 1024, 1, 32768)? as u32;
    let height = count(k, "height", 1024, 1, 32768)? as u32;
    let tiled = operator_bool(k, "tiled", false)?;
    let float = operator_bool(k, "float", false)?;
    let alpha = operator_bool(k, "alpha", true)?;
    let mut color = [0., 0., 0., 1.];
    if let Some(v) = k.get("color") {
        let rgba = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| ShimError::value("'color' expects four components"))?;
        for (dst, item) in color.iter_mut().zip(rgba) {
            *dst = item.as_f64().filter(|x| x.is_finite()).ok_or_else(|| ShimError::value("'color' expects finite components"))?.clamp(0., 1.) as f32;
        }
    }
    let object = t.active(e).ok_or_else(|| ShimError::missing("no paint object"))?;
    let slot = (e.value(object)?.int("actcol") - 1).max(0) as usize;
    let slots = e.material_slots(object)?;
    let mat = if let Some(m) = slots.get(slot).copied().flatten() { m } else {
        let mat = e.create(Kind::Material, "Material")?;
        if slot < slots.len() { e.set_material_slot(object, slot, Some(mat))?; }
        else { e.append_material(object, mat)?; }
        mat
    };
    e.enable_nodes(mat)?;
    let tree = e.node_tree(mat)?.ok_or_else(|| ShimError::missing("no paint material tree"))?;
    let (idname, input) = match kind {
        "BASE_COLOR" => ("ShaderNodeBsdfPrincipled", "Base Color"),
        "SPECULAR" => ("ShaderNodeBsdfPrincipled", "Specular IOR Level"),
        "ROUGHNESS" => ("ShaderNodeBsdfPrincipled", "Roughness"),
        "METALLIC" => ("ShaderNodeBsdfPrincipled", "Metallic"),
        "NORMAL" | "BUMP" => ("ShaderNodeBsdfPrincipled", "Normal"),
        _ => ("ShaderNodeOutputMaterial", "Displacement"),
    };
    let dst = e.nodes(tree)?.into_iter().find(|&node| e.value(node).is_ok_and(|v| v.string("idname") == idname))
        .ok_or_else(|| ShimError::unsupported(format!("'type'={kind:?} requires a {idname} node")))?;
    let socket = e.find_socket(dst, input)?;
    for link in e.links(tree)? {
        if e.value(link)?.ptr("tosock") == socket.old() { e.remove_link(tree, link)?; }
    }
    let dst_loc = e.get_json(dst, "location")?;
    let location = |i| dst_loc.get(i).and_then(Value::as_f64).unwrap_or_default() as f32;
    let [x, y] = [location(0), location(1)];
    let image = e.create(Kind::Image, name)?;
    e.set_image_generated_meta(image, width, height, color, float, alpha)?;
    if kind != "BASE_COLOR" { e.set_str(image, "colorspace_settings.name", "Non-Color")?; }
    if tiled { e.set_str(image, "source", "TILED")?; }
    e.apidata_media_field(image, "generated_type", Some(json!(generated)))?;
    let aux = match kind {
        "NORMAL" => Some(("ShaderNodeNormalMap", "Normal Map", "Color", 210.)),
        "BUMP" => Some(("ShaderNodeBump", "Bump", "Height", 190.)),
        _ => None,
    };
    let offset = aux.map_or(0., |(_, _, _, offset)| offset);
    let texture = e.create_node_at(tree, "ShaderNodeTexImage", "Image Texture", [x - 290. - offset, y])?;
    super::super::rna::populate_default_node_sockets(e, tree, texture, "ShaderNodeTexImage")?;
    e.set_ptr(texture, "image", Some(image))?;
    let color = e.find_socket(texture, "Color")?;
    if let Some((node_type, name, input, offset)) = aux {
        let node = e.create_node_at(tree, node_type, name, [x - offset, y])?;
        super::super::rna::populate_default_node_sockets(e, tree, node, node_type)?;
        e.create_link(tree, texture, color, node, e.find_socket(node, input)?)?;
        // The Bump node has a Normal input and output; use the latter.
        let out = e.outputs(node)?.into_iter().find(|&socket| e.value(socket).is_ok_and(|v| v.string("name") == "Normal"))
            .ok_or_else(|| ShimError::missing("normal output socket"))?;
        e.create_link(tree, node, out, dst, socket)?;
    } else {
        e.create_link(tree, texture, color, dst, socket)?;
    }
    e.node_tree_active_set(tree, Some(texture))?;
    Ok(FINISHED)
}

fn view_extrude(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| ty == 1) && mesh_edit::edit_poll(e, t, mode)
}

fn extrude<const KIND: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let mode = e.mesh_select_mode()?;
    let dissolve = operator_bool(k, "dissolve_and_intersect", false)?;
    let weld = KIND == 3 || dissolve && mode & 4 != 0;
    let keys = Map::new();
    let command = if KIND == 0 {
        match mode {
            1 => "extrude_verts_indiv",
            2 => "extrude_edges_indiv",
            mode if mode & 4 != 0 => "extrude_faces_indiv",
            _ => "extrude_context",
        }
    } else { "extrude_context" };
    if !weld { return mesh_edit::run_edit(e, command, &keys, t, warnings); }
    // Execute mode has zero displacement. Only the original extrusion selection and
    // its coincident copies participate in the weld, not the rest of the mesh.
    let mut original = Vec::new();
    for object in mesh_edit::edit_objects(e, t)? {
        let state = e.mesh_edit_selection(object)?;
        original.push((object, state.flags[0].clone()));
    }
    let status = mesh_edit::run_edit(e, command, &keys, t, warnings)?;
    if status != FINISHED { return Ok(status); }
    for (object, before) in original {
        let mut state = e.mesh_edit_selection(object)?;
        for (now, old) in state.flags[0].iter_mut().zip(before) { *now |= old; }
        e.mesh_write_edit_selection(object, &state)?;
    }
    let weld = Map::from_iter([("threshold".into(), json!(1e-7)), ("use_centroid".into(), json!(false))]);
    mesh_edit::run_edit(e, "remove_doubles", &weld, t, warnings)
}
