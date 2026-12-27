//! Native render-authoring operators.

use super::{
    Map, NativeEngine, Op, Rna, SIZE_MAX, Targets, Value, add_object, choice, number,
    object_author::{placement, placement_aligned},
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
        keys: &["enter_editmode", "align", "location", "rotation", "scale"],
        poll: |e, t, mode| mode == "OBJECT" && t.scene(e).is_ok(),
        run: camera_add,
    },
    Op {
        id: "object.light_add",
        keys: &["type", "radius", "align", "location", "rotation", "scale"],
        poll: |e, t, mode| mode == "OBJECT" && t.scene(e).is_ok(),
        run: light_add,
    },
];

fn camera_add(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let mut placement = placement_aligned(engine, kwargs, targets, true)?;
    placement.enter_editmode = false;
    placement.scale = None;
    let scene = targets.scene(engine)?;
    let viewport = targets.member("space_data")
        .or_else(|| targets.area_space(engine).map(|(_, space)| space))
        .filter(|&space| engine.value(space).is_ok_and(|v| v.ty() == "View3D"));
    let camera = engine.create(Kind::Camera, "Camera")?;
    let object = add_object(engine, "Camera", Some(camera), &placement)?;
    engine.initialize_camera_view(scene, viewport, object, camera)?;
    Ok("FINISHED")
}

fn light_add(
    engine: &mut NativeEngine,
    kwargs: &Map<String, Value>,
    targets: &Targets,
    _warnings: &mut Vec<String>,
) -> Rna<&'static str> {
    let mut placement = placement(engine, kwargs, targets)?;
    placement.enter_editmode = false;
    placement.scale = None;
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
    let multiplier = radius * match kind { "AREA" => 4.0, "SUN" => 0.5, _ => 1.0 };
    if multiplier != 1.0 { engine.scale_new_light(light, multiplier)?; }
    if kind == "SUN" { engine.set_f64(light, "energy", 1.0)?; }
    add_object(engine, name, Some(light), &placement)?;
    Ok("FINISHED")
}
