//! Native render-authoring operators.

use super::{
    Map, NativeEngine, Op, Placement, Rna, SIZE_MAX, Targets, Value, add_object, choice, number,
};
use ba_core::dom::Kind;
use serde_json::json;

pub(super) const OPS: &[Op] = &[
    Op {
        id: "cycles.use_shading_nodes",
        keys: &[],
        poll: |_, targets, _| targets.light.is_some(),
        // Since Blender 5.1, Light.use_nodes is always true and this operator's setter is a no-op.
        run: |_, _, _, _| Ok("FINISHED"),
    },
    Op {
        id: "object.camera_add",
        keys: &[],
        poll: |_, _, _| true,
        run: camera_add,
    },
    Op {
        id: "object.light_add",
        keys: &["type", "radius"],
        poll: |_, _, _| true,
        run: light_add,
    },
];

fn camera_add(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    _targets: &Targets,
    _warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let placement = Placement::of(kwargs)?;
    let camera = engine.create(Kind::Camera, "Camera")?;
    add_object(engine, "Camera", Some(camera), &placement)?;
    Ok("FINISHED")
}

fn light_add(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    _targets: &Targets,
    _warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let placement = Placement::of(kwargs)?;
    let kind = choice(kwargs, "type", "POINT", &["POINT", "SUN", "SPOT", "AREA"])?;
    let radius = number(kwargs, "radius", 1., 0., SIZE_MAX)?;
    let name = match kind {
        "SUN" => "Sun",
        "SPOT" => "Spot",
        "AREA" => "Area",
        _ => "Point",
    };
    let light = engine.create(Kind::Light, name)?;
    engine.set_json(light, "type", json!(kind))?;
    if kwargs.contains_key("radius") {
        engine.set_json(light, "shadow_soft_size", json!(radius))?;
    }
    add_object(engine, name, Some(light), &placement)?;
    Ok("FINISHED")
}
