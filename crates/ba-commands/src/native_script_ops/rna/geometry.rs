//! Geometry and function node RNA extensions.

use super::{
    Handle, Host, HostValue, Plain, Rna, ShimError, number, optional_text, record_of, step, text,
    to_json, wrap_record,
};
use ba_core::dom::NativeEngine;

pub(super) const PLAIN: &[(&str, Plain)] = &[
    ("geoInterfaceCopy", interface_copy),
    ("geoInterfaceItems", interface_items),
    ("geoInterfaceNew", interface_new),
    ("geoInterfaceParent", interface_parent),
    ("geoInterfaceMove", interface_move),
    ("geoInterfaceRemove", interface_remove),
    ("geoNodeItems", node_items),
    ("geoNodeNewItem", node_new_item),
    ("geoEditItem", edit_item),
    ("geoActiveIndex", active_index),
    ("geoItemFormat", item_format),
    ("geoSetItemFormat", set_item_format),
    ("geoPairZone", pair_zone),
    ("geoPairedOutput", paired_output),
    ("geoModifierInputs", modifier_inputs),
];

pub(super) fn name(idname: &str) -> Option<&'static str> {
    NativeEngine::geometry_node_name(idname)
}

pub(super) fn sockets(
    engine: &mut NativeEngine,
    tree: Handle,
    node: Handle,
    idname: &str,
) -> Rna<bool> {
    let geometry_tree = engine.value(tree)?.string("idname") == "GeometryNodeTree";
    if geometry_tree
        && (idname.starts_with("GeometryNode") || idname.starts_with("FunctionNode"))
        && ba_core::dom::NativeEngine::geometry_node_name(idname).is_some()
    {
        // These node declarations were initialized with their storage in create_node.
        return Ok(true);
    }
    if matches!(idname, "NodeGroupInput" | "NodeGroupOutput")
        && engine.value(tree)?.string("idname") == "GeometryNodeTree"
    {
        engine.sync_group_node_sockets(node, Some(tree))?;
        return Ok(true);
    }
    if geometry_tree {
        return engine.init_geometry_shared_node(tree, node, idname);
    }
    Ok(false)
}

fn interface_items(args: Vec<HostValue>) -> Host {
    step("NodeTree.interface.items_tree", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let items = run.engine.geometry_interface_items(tree)?;
        Ok(HostValue::array(
            items.into_iter().map(|h| wrap_record(run, h)),
        ))
    })
}

fn interface_new(args: Vec<HostValue>) -> Host {
    step("NodeTree.interface.new", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let parent = match args.get(1) {
            None | Some(HostValue::Null | HostValue::Undefined) => None,
            value => Some(record_of(run, value)?),
        };
        let name = text(&args, 2)?;
        let description = text(&args, 3)?;
        let idname = optional_text(&args, 4);
        let output = match optional_text(&args, 5).as_deref() {
            Some("OUTPUT") => true,
            None | Some("INPUT") => false,
            _ => return Err(ShimError::value("in_out must be INPUT or OUTPUT")),
        };
        let collapsed = matches!(args.get(6), Some(HostValue::Bool(true)));
        let h = run.engine.geometry_interface_new(
            tree,
            parent,
            &name,
            &description,
            idname.as_deref().map(|id| (id, output)),
            collapsed,
        )?;
        run.touched = true;
        Ok(wrap_record(run, h))
    })
}

fn interface_parent(args: Vec<HostValue>) -> Host {
    step("NodeTreeInterfaceItem.parent", |run| {
        let item = run.refs.record(number(&args, 0)?)?;
        let parent = run.engine.geometry_interface_parent(item)?;
        Ok(parent.map_or(HostValue::Null, |h| wrap_record(run, h)))
    })
}

fn interface_move(args: Vec<HostValue>) -> Host {
    step("NodeTree.interface.move", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let item = record_of(run, args.get(1))?;
        let parent = match args.get(2) {
            None | Some(HostValue::Undefined) => run.engine.geometry_interface_parent(item)?,
            Some(HostValue::Null) => None,
            value => Some(record_of(run, value)?),
        };
        let pos = number(&args, 3)?;
        if !pos.is_finite() || pos.fract() != 0. || pos < 0. {
            return Err(ShimError::value(
                "interface position must be a nonnegative integer",
            ));
        }
        run.engine
            .geometry_interface_move(tree, item, parent, pos as usize)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn interface_remove(args: Vec<HostValue>) -> Host {
    step("NodeTree.interface.remove", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let item = record_of(run, args.get(1))?;
        let move_content = !matches!(args.get(2), Some(HostValue::Bool(false)));
        run.engine
            .geometry_interface_remove(tree, item, move_content)?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn interface_copy(args: Vec<HostValue>) -> Host {
    step("NodeTree.interface.copy", |run| {
        let tree = run.refs.record(number(&args, 0)?)?;
        let item = record_of(run, args.get(1))?;
        let copy = run.engine.geometry_interface_copy(tree, item)?;
        run.touched = true;
        Ok(wrap_record(run, copy))
    })
}

fn node_items(args: Vec<HostValue>) -> Host {
    step("Node.socket_items", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let key = text(&args, 1)?;
        if let Some(HostValue::Number(id)) = args.get(2) {
            let item = run.engine.geometry_node_item(node, &key, *id as i64)?;
            return Ok(item
                .as_ref()
                .map_or(HostValue::Undefined, HostValue::from_json));
        }
        match run.engine.geometry_node_items(node, &key) {
            Ok(rows) => Ok(HostValue::array(rows.iter().map(HostValue::from_json))),
            Err(err) if err.code == super::BA_ERR_NOT_FOUND => Ok(HostValue::Undefined),
            Err(err) => Err(err),
        }
    })
}

fn node_new_item(args: Vec<HostValue>) -> Host {
    step("Node.socket_items.new", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let row = run.engine.geometry_node_new_item(
            node,
            &text(&args, 1)?,
            &text(&args, 2)?,
            &text(&args, 3)?,
        )?;
        run.touched = true;
        Ok(HostValue::from_json(&row))
    })
}

fn edit_item(args: Vec<HostValue>) -> Host {
    step("Node.socket_items.edit", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        run.engine.geometry_item_edit(
            node,
            &text(&args, 1)?,
            &text(&args, 2)?,
            number(&args, 3)? as i64,
            number(&args, 4)? as i64,
            &text(&args, 5)?,
        )?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn item_format(args: Vec<HostValue>) -> Host {
    step("Node.file_output_items.format", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let value =
            run.engine
                .file_output_item_format(node, number(&args, 1)? as i64, &text(&args, 2)?)?;
        Ok(value
            .as_ref()
            .map_or(HostValue::Undefined, HostValue::from_json))
    })
}

fn set_item_format(args: Vec<HostValue>) -> Host {
    step("Node.file_output_items.format", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        let value = to_json(args.get(3).unwrap_or(&HostValue::Undefined))?;
        run.engine.set_file_output_item_format(
            node,
            number(&args, 1)? as i64,
            &text(&args, 2)?,
            &value,
        )?;
        run.touched = true;
        Ok(HostValue::Undefined)
    })
}

fn active_index(args: Vec<HostValue>) -> Host {
    step("Node.active_index", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        match run.engine.geometry_active_index(node, &text(&args, 1)?) {
            Ok(Some(index)) => Ok(HostValue::Number(index as f64)),
            Ok(None) => Ok(HostValue::Undefined),
            Err(err) if err.code == super::BA_ERR_NOT_FOUND => Ok(HostValue::Undefined),
            Err(err) => Err(err),
        }
    })
}

fn paired_output(args: Vec<HostValue>) -> Host {
    step("Node.paired_output", |run| {
        let node = run.refs.record(number(&args, 0)?)?;
        Ok(run
            .engine
            .geometry_paired_output(node)?
            .map_or(HostValue::Null, |h| wrap_record(run, h)))
    })
}

fn pair_zone(args: Vec<HostValue>) -> Host {
    step("Node.pair_with_output", |run| {
        let input = run.refs.record(number(&args, 0)?)?;
        let output = record_of(run, args.get(1))?;
        run.engine.geometry_pair_zone(input, output)?;
        run.touched = true;
        Ok(HostValue::Bool(true))
    })
}

fn modifier_inputs(args: Vec<HostValue>) -> Host {
    step("NodesModifier.properties.inputs", |run| {
        let modifier = run.refs.record(number(&args, 0)?)?;
        let keys = run.engine.geometry_modifier_inputs(modifier)?;
        Ok(HostValue::array(keys.into_iter().map(HostValue::from)))
    })
}
