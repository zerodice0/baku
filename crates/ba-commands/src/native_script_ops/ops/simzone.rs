//! Headless node editor operators take the node tree in the context override.
use super::{Map, NativeEngine, Op, Rna, Targets, Value, choice};
use ba_core::dom::{Handle, ShimError};
use serde_json::json;

pub(super) const OPS: &[Op] = &[
    Op {
        id: "node.add_zone",
        keys: &[
            "input_node_type",
            "output_node_type",
            "add_default_geometry_link",
            "offset",
        ],
        poll: |_, t, _| t.node_tree.is_some(),
        run: add,
    },
    Op {
        id: "node.simulation_zone_item_add",
        keys: &[],
        poll: poll_item,
        run: item_add,
    },
    Op {
        id: "node.simulation_zone_item_remove",
        keys: &[],
        poll: poll_item,
        run: item_remove,
    },
];

fn poll_item(engine: &NativeEngine, targets: &Targets, _: &str) -> bool {
    active(engine, targets).is_ok_and(|h| {
        engine
            .value(h)
            .is_ok_and(|v| v.string("idname") == "GeometryNodeSimulationOutput")
    })
}

fn active(engine: &NativeEngine, targets: &Targets) -> Rna<Handle> {
    targets
        .active_node
        .or(match targets.node_tree {
            Some(tree) => engine.node_tree_active_get(tree)?,
            None => None,
        })
        .ok_or_else(|| ShimError::missing("the node editor has no active node"))
}

fn add(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let tree = targets.node_tree.ok_or_else(|| {
        ShimError::missing("pass a GeometryNodeTree in the node_tree context override")
    })?;
    let input = choice(
        kwargs,
        "input_node_type",
        "GeometryNodeSimulationInput",
        &[
            "GeometryNodeSimulationInput",
            "GeometryNodeRepeatInput",
            "GeometryNodeForeachGeometryElementInput",
        ],
    )?;
    let output = match input {
        "GeometryNodeSimulationInput" => "GeometryNodeSimulationOutput",
        "GeometryNodeRepeatInput" => "GeometryNodeRepeatOutput",
        _ => "GeometryNodeForeachGeometryElementOutput",
    };
    choice(kwargs, "output_node_type", output, &[output])?;
    let connect = match kwargs.get("add_default_geometry_link") {
        Some(value) => value
            .as_bool()
            .ok_or_else(|| ShimError::value("add_default_geometry_link expects a boolean"))?,
        None => false,
    };
    let offset = match kwargs.get("offset") {
        Some(value) => serde_json::from_value::<[f32; 2]>(value.clone())
            .map_err(|_| ShimError::value("offset expects two numbers"))?,
        None => [150.0, 0.0],
    };
    engine.transaction(|engine| {
        let a = engine.create_node(
            tree,
            input,
            NativeEngine::geometry_node_name(input).unwrap_or(input),
        )?;
        let b = engine.create_node(
            tree,
            output,
            NativeEngine::geometry_node_name(output).unwrap_or(output),
        )?;
        engine.geometry_pair_zone(a, b)?;
        engine.set_json(a, "location", json!([-offset[0], -offset[1]]))?;
        engine.set_json(b, "location", json!(offset))?;
        if connect {
            let socket = |engine: &NativeEngine, node, list| -> Rna<Handle> {
                engine
                    .collection_items(node, list)?
                    .into_iter()
                    .find(|&h| {
                        engine
                            .value(h)
                            .is_ok_and(|v| v.string("idname") == "NodeSocketGeometry")
                    })
                    .ok_or_else(|| ShimError::missing("zone has no geometry socket"))
            };
            engine.create_link(
                tree,
                a,
                socket(engine, a, "outputs")?,
                b,
                socket(engine, b, "inputs")?,
            )?;
        }
        engine.node_tree_active_set(tree, Some(b))?;
        Ok("FINISHED")
    })
}

fn item_add(
    engine: &mut NativeEngine,
    _: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let node = active(engine, targets)?;
    let id = engine.simzone_active_item(node)?;
    let items = engine.geometry_node_items(node, "state_items")?;
    let item = items.iter().find(|row| row["identifier"].as_i64() == id);
    engine.geometry_node_new_item(
        node,
        "state_items",
        item.and_then(|r| r["socket_type"].as_str())
            .unwrap_or("GEOMETRY"),
        item.and_then(|r| r["name"].as_str()).unwrap_or("Geometry"),
    )?;
    Ok("FINISHED")
}

fn item_remove(
    engine: &mut NativeEngine,
    _: &Map<String, Value>,
    targets: &Targets,
    _: &mut Vec<String>,
) -> Rna<&'static str> {
    let node = active(engine, targets)?;
    let Some(id) = engine.simzone_active_item(node)? else {
        return Ok("CANCELLED");
    };
    engine.geometry_item_edit(node, "state_items", "remove", id, 0, "")?;
    Ok("FINISHED")
}
