//! Editor creation operators whose data paths also run in the background.

use super::{Kind, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};

const FINISHED: &str = "FINISHED";

pub(super) const OPS: &[Op] = &[
    Op { id: "world.new", keys: &[], poll: available, run: new_world },
    Op { id: "palette.new", keys: &[], poll: available, run: new_palette },
    Op { id: "node.new_node_tree", keys: &["type", "name"], poll: available, run: new_node_tree },
    Op { id: "node.new_compositing_node_group", keys: &["name"], poll: available, run: new_compositing_tree },
    Op { id: "file.autopack_toggle", keys: &[], poll: available, run: autopack_toggle },
    Op { id: "asset.clear_single", keys: &["set_fake_user"], poll: asset_is_marked, run: clear_asset },
];

fn available(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

pub(super) fn operator_string<'a>(kw: &'a Map<String, Value>, name: &str, default: &'a str) -> Rna<&'a str> {
    let value = match kw.get(name) {
        None => default,
        Some(Value::String(value)) => value,
        _ => return Err(ShimError::rna_type(format!("'{name}' expects a string"))),
    };
    if value.contains('\0') {
        return Err(ShimError::value(format!("'{name}' cannot contain NUL")));
    }
    Ok(value)
}

pub(super) fn operator_bool(kw: &Map<String, Value>, name: &str, default: bool) -> Rna<bool> {
    match kw.get(name) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        _ => Err(ShimError::rna_type(format!("'{name}' expects a boolean"))),
    }
}

pub(super) fn operator_int(kw: &Map<String, Value>, name: &str, default: i32) -> Rna<i32> {
    match kw.get(name) {
        None => Ok(default),
        Some(value) => value.as_i64().and_then(|n| i32::try_from(n).ok())
            .ok_or_else(|| ShimError::value(format!("'{name}' expects a 32-bit integer"))),
    }
}

fn new_world(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let world = match t.world {
        Some(old) => {
            if e.value(old)?.ptr("adt") != 0 {
                return Err(ShimError::unsupported("copying animated worlds is not supported by world.new"));
            }
            e.copy_id(old)?
        }
        None => e.create(Kind::World, "World")?,
    };
    e.apidata_add_initial_user(world)?;
    Ok(FINISHED)
}

fn new_palette(e: &mut NativeEngine, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let palette = e.create(Kind::Palette, "Palette")?;
    e.set_bool(palette, "use_fake_user", true)?;
    Ok(FINISHED)
}

fn new_node_tree(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.area_space(e).is_some_and(|(ty, _)| ty == 16) {
        return Err(ShimError::unsupported("assigning a new node tree to a live node editor is not supported"));
    }
    let ty = if kw.contains_key("type") {
        choice(kw, "type", "", &["GeometryNodeTree", "CompositorNodeTree", "ShaderNodeTree", "TextureNodeTree"])?
    } else {
        return Ok("CANCELLED");
    };
    let default_name = match ty {
        "GeometryNodeTree" => "Geometry Node Editor",
        "CompositorNodeTree" => "Compositor",
        "ShaderNodeTree" => "Shader Editor",
        _ => "Texture Node Editor",
    };
    let name = operator_string(kw, "name", default_name)?;
    let tree = e.create_node_group(if name.is_empty() { "NodeTree" } else { name }, ty)?;
    e.apidata_add_initial_user(tree)?;
    Ok(FINISHED)
}

fn new_compositing_tree(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.area_space(e).is_some_and(|(ty, _)| ty == 16) {
        return Err(ShimError::unsupported("assigning a new node tree to a live node editor is not supported"));
    }
    let name = operator_string(kw, "name", "")?;
    let tree = e.create_node_group(if name.is_empty() { "NodeTree" } else { name }, "CompositorNodeTree")?;
    e.tree_interface_new_socket(tree, "Image", "INPUT", "NodeSocketColor", "")?;
    e.tree_interface_new_socket(tree, "Image", "OUTPUT", "NodeSocketColor", "")?;
    let output_port = e.geometry_interface_items(tree)?.pop()
        .ok_or_else(|| ShimError::missing("new compositor interface output"))?;
    e.geometry_interface_move(tree, output_port, None, 0)?;
    let output = e.create_node_at(tree, "NodeGroupOutput", "Group Output", [200., 100.])?;
    let input = e.create_node_at(tree, "NodeGroupInput", "Group Input", [-290., 100.])?;
    e.sync_group_node_sockets(output, Some(tree))?;
    e.sync_group_node_sockets(input, Some(tree))?;
    e.create_link(tree, input, e.find_socket(input, "Image")?, output, e.find_socket(output, "Image")?)?;
    e.set_bool(output, "select", true)?;
    e.set_bool(input, "select", true)?;
    e.node_tree_active_set(tree, Some(input))?;
    e.apidata_add_initial_user(tree)?;
    Ok(FINISHED)
}

fn autopack_toggle(e: &mut NativeEngine, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let enabled = !e.use_autopack();
    if enabled {
        e.pack_all_external()?;
    }
    e.set_use_autopack(enabled)?;
    Ok(FINISHED)
}

fn asset_is_marked(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.id.and_then(|id| e.value(id).ok()).is_some_and(|v| v.ptr("id.asset_data") != 0)
}

fn clear_asset(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let keep = operator_bool(kw, "set_fake_user", false)?;
    let id = t.id.ok_or_else(|| ShimError::missing("context has no ID"))?;
    e.asset_clear(id)?;
    if keep {
        e.set_bool(id, "use_fake_user", true)?;
    }
    Ok(FINISHED)
}
