use super::data_blocks::operator_bool;
use super::mesh_edit;
use super::*;

const FINISHED: &str = "FINISHED";

pub(super) const OPS: &[Op] = &[
    Op { id: "clip.add_marker", keys: &["location"], poll: has_clip, run: clip_marker },
    Op { id: "clip.select_all", keys: &["action"], poll: has_clip, run: clip_select },
    Op { id: "clip.set_active_clip", keys: &[], poll: has_clip, run: clip_activate },
    Op { id: "paint.add_simple_uvs", keys: &[], poll: texture_paint, run: simple_uvs },
    Op { id: "paint.add_texture_paint_slot", keys: &["type", "slot_type", "name", "color", "width", "height", "alpha", "generated_type", "float", "tiled", "domain", "data_type"], poll: paint_slot_poll, run: paint_slot },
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
    let frame = clip_mask::current(e,t)?;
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

fn simple_uvs(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let object = t.active(e).ok_or_else(|| ShimError::missing("no paint object"))?;
    super::uv::paint_simple_uvs(e, object, warnings)
}

fn paint_slot_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|object| {
        object.int("type") == 1 && object.int("visibility_flag") & 1 == 0
            && (object.ptr("id.lib") == 0 || object.ptr("id.override_library") != 0)
            && object.follow("data").is_some_and(|mesh| {
                mesh.ty() == "Mesh" && mesh.ptr("id.lib") == 0 && mesh.ptr("id.override_library") == 0
            })
    }))
}

/// Place `src` to the left of the input it feeds (`node_position_relative`).
fn paint_position(e: &mut NativeEngine, src: Handle, out: Handle, dst: Handle, input: Handle) -> Rna<()> {
    let to = e.inputs(dst)?.iter().position(|&s| s == input).unwrap_or_default() + e.outputs(dst)?.len();
    let from = e.outputs(src)?.iter().position(|&s| s == out).unwrap_or_default();
    let [x, y] = e.value(dst)?.floats::<2>("location");
    let width = e.value(src)?.float("width");
    e.set_json(src, "location", json!([x - width - 50., y - 20. * (to as f32 - from as f32)]))?;
    Ok(())
}

fn paint_slot(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let kind = choice(k, "type", "BASE_COLOR", &["BASE_COLOR", "SPECULAR", "ROUGHNESS", "METALLIC", "NORMAL", "BUMP", "DISPLACEMENT"])?;
    use ba_core::dom::{MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues as Values};
    let slot_type = choice(k, "slot_type", "IMAGE", &["IMAGE", "COLOR_ATTRIBUTE"])?;
    let domain = if choice(k, "domain", "POINT", &["POINT", "CORNER"])? == "POINT" { Domain::Point } else { Domain::Corner };
    let color_type = if choice(k, "data_type", "FLOAT_COLOR", &["FLOAT_COLOR", "BYTE_COLOR"])? == "FLOAT_COLOR" {
        Type::FloatColor
    } else { Type::ByteColor };
    let generated = choice(k, "generated_type", "BLANK", &["BLANK", "UV_GRID", "COLOR_GRID"])?;
    let name = match k.get("name") {
        Some(v) => v.as_str().ok_or_else(|| ShimError::value("'name' expects a string"))?,
        None => "Untitled",
    };
    let width = count(k, "width", 1024, 1, i32::MAX as u32)? as u32;
    let height = count(k, "height", 1024, 1, i32::MAX as u32)? as u32;
    let tiled = operator_bool(k, "tiled", false)?;
    let float = operator_bool(k, "float", false)?;
    let alpha = operator_bool(k, "alpha", true)?;
    let mut color = [0., 0., 0., 1.];
    if let Some(v) = k.get("color") {
        let rgba = v.as_array().filter(|a| a.len() == 4).ok_or_else(|| ShimError::value("'color' expects four components"))?;
        for (dst, item) in color.iter_mut().zip(rgba) {
            *dst = item.as_f64().filter(|x| x.is_finite()).ok_or_else(|| ShimError::value("'color' expects finite components"))?.clamp(0., f64::from(f32::MAX)) as f32;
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
    let (node_type, node_name) = if slot_type == "COLOR_ATTRIBUTE" && e.value(object)?.int("mode") & 2 != 0 {
        ("ShaderNodeAttribute", "Attribute")
    } else { ("ShaderNodeTexImage", "Image Texture") };
    let texture = e.create_node_at(tree, node_type, node_name, [0.; 2])?;
    super::super::rna::populate_default_node_sockets(e, tree, texture, node_type)?;
    if node_type == "ShaderNodeAttribute" {
        let mesh = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("no paint mesh"))?;
        let attributes = e.mesh_attributes(mesh)?;
        let base = if name.is_empty() { "Attribute" } else { name };
        let name = if attributes.iter().any(|a| a.name == base) {
            (1..).map(|i| format!("{base}.{i:03}")).find(|n| !attributes.iter().any(|a| a.name == *n)).unwrap()
        } else { base.to_owned() };
        for channel in &mut color[..3] {
            *channel = if *channel <= 0.04045 { *channel / 12.92 } else { ((*channel + 0.055) / 1.055).powf(2.4) };
        }
        let values = color.repeat(e.mesh_attribute_domain_count(mesh, domain)?);
        e.mesh_attribute_set(mesh, &name, domain, color_type, Values::Floats(&values))?;
        e.set_str(mesh, "active_color_attribute", &name)?;
        if e.value(mesh)?.ptr("default_color_attribute") == 0 { e.set_str(mesh, "default_color_attribute", &name)?; }
        e.set_str(texture, "attribute_name", &name)?;
    } else {
        let image = e.create(Kind::Image, name)?;
        if !alpha { color[3] = 1.; }
        e.set_image_generated_meta(image, width, height, color, float, alpha)?;
        if kind != "BASE_COLOR" { e.set_str(image, "colorspace_settings.name", "Non-Color")?; }
        if tiled { e.set_str(image, "source", "TILED")?; }
        e.apidata_media_field(image, "generated_type", Some(json!(generated)))?;
        e.set_ptr(texture, "image", Some(image))?;
    }
    e.node_tree_active_set(tree, Some(texture))?;
    let (idname, input) = match kind {
        "BASE_COLOR" => ("ShaderNodeBsdfPrincipled", "Base Color"),
        "SPECULAR" => ("ShaderNodeBsdfPrincipled", "Specular IOR Level"),
        "ROUGHNESS" => ("ShaderNodeBsdfPrincipled", "Roughness"),
        "METALLIC" => ("ShaderNodeBsdfPrincipled", "Metallic"),
        "NORMAL" | "BUMP" => ("ShaderNodeBsdfPrincipled", "Normal"),
        _ => ("ShaderNodeOutputMaterial", "Displacement"),
    };
    let nodes = e.nodes(tree)?;
    let find_node = |id: &str| nodes.iter().copied().find(|&n| e.value(n).is_ok_and(|v| v.string("idname") == id));
    if find_node("ShaderNodeBsdfPrincipled").is_some()
        && let Some(dst) = find_node(idname)
    {
        let socket = e.find_socket(dst, input)?;
        let out_color = e.find_socket(texture, "Color")?;
        let aux = match kind {
            "NORMAL" => Some(("ShaderNodeNormalMap", "Normal Map", "Color")),
            "BUMP" => Some(("ShaderNodeBump", "Bump", "Height")),
            _ => None,
        };
        let free = !e.links(tree)?.into_iter().any(|l| e.value(l).is_ok_and(|v| v.ptr("tosock") == socket.old()));
        if let Some((node_type, name, input)) = aux {
            let node = e.create_node_at(tree, node_type, name, [0.; 2])?;
            super::super::rna::populate_default_node_sockets(e, tree, node, node_type)?;
            let aux_in = e.find_socket(node, input)?;
            let out = e.outputs(node)?.into_iter().find(|&s| e.value(s).is_ok_and(|v| v.string("name") == "Normal"))
                .ok_or_else(|| ShimError::missing("normal output socket"))?;
            e.create_link(tree, texture, out_color, node, aux_in)?;
            if free {
                e.create_link(tree, node, out, dst, socket)?;
                paint_position(e, node, out, dst, socket)?;
            }
            paint_position(e, texture, out_color, node, aux_in)?;
        } else if free {
            e.create_link(tree, texture, out_color, dst, socket)?;
            paint_position(e, texture, out_color, dst, socket)?;
        }
    }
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
