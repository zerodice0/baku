use super::{Handle, NativeEngine, Op, Rna, ShimError, Targets};
use serde_json::{Map, Value};

const SETS: &str = "freestyle_settings.linesets";
const MODULES: &str = "freestyle_settings.modules";
const MODIFIERS: [&str; 4] = [
    "geometry_modifiers",
    "color_modifiers",
    "alpha_modifiers",
    "thickness_modifiers",
];

macro_rules! scene {
    ($name:literal,$poll:ident,$body:expr $(,$key:literal)*) => {
        Op {id:concat!("scene.freestyle_",$name), keys:&[$($key),*], poll:$poll, run:$body}
    }
}

pub(super) const OPS: &[Op] = &[
    scene!("stroke_material_create", has_active, |engine, _, _, _| {
        make_stroke_material(engine, active_style(engine)?)?;
        Ok("FINISHED")
    }),
    scene!("lineset_add", editor, |e, _, _, _| {
        let layer = e.view_layer()?;
        let count = e.collection_items(layer, SETS)?.len();
        let name = if count == 0 {
            "LineSet".into()
        } else {
            format!("LineSet {}", count + 1)
        };
        e.new_freestyle_lineset(layer, &name)?;
        Ok("FINISHED")
    }),
    scene!("lineset_copy", has_active, |e, _, _, _| {
        e.copy_freestyle_lineset(active_set(e)?)?;
        Ok("FINISHED")
    }),
    scene!("lineset_paste", has_active, |e, _, _, _| {
        e.paste_freestyle_lineset(e.view_layer()?, active_set(e)?)?;
        Ok("FINISHED")
    }),
    scene!("lineset_remove", has_set, |e, _, _, _| {
        let layer = e.view_layer()?;
        let active = active_set(e)?;
        e.remove_freestyle_item(layer, SETS, active)?;
        Ok("FINISHED")
    }),
    scene!(
        "lineset_move",
        has_set,
        |e, k, _, _| {
            let layer = e.view_layer()?;
            let active = active_set(e)?;
            moved(e, layer, SETS, active, k)
        },
        "direction"
    ),
    scene!("linestyle_new", has_set, |e, _, _, _| {
        let active = active_set(e)?;
        let style = if let Some(previous) = e.ptr(active, "linestyle")? {
            e.copy_id(previous)?
        } else {
            e.create(ba_core::dom::Kind::LineStyle, "LineStyle")?
        };
        e.set_ptr(active, "linestyle", Some(style))?;
        Ok("FINISHED")
    }),
    scene!("module_add", script, |e, _, _, _| {
        e.new_freestyle_module(e.view_layer()?)?;
        Ok("FINISHED")
    }),
    scene!("module_remove", has_module, |e, _, t, _| {
        let layer = e.view_layer()?;
        e.remove_freestyle_item(layer, MODULES, t.freestyle_module.unwrap())?;
        Ok("FINISHED")
    }),
    scene!(
        "module_move",
        has_module,
        |e, k, t, _| { moved(e, e.view_layer()?, MODULES, t.freestyle_module.unwrap(), k) },
        "direction"
    ),
    scene!(
        "geometry_modifier_add",
        has_style,
        |e, k, _, _| add(e, MODIFIERS[0], k, "SAMPLING"),
        "type"
    ),
    scene!(
        "color_modifier_add",
        has_style,
        |e, k, _, _| add(e, MODIFIERS[1], k, "ALONG_STROKE"),
        "type"
    ),
    scene!(
        "alpha_modifier_add",
        has_style,
        |e, k, _, _| add(e, MODIFIERS[2], k, "ALONG_STROKE"),
        "type"
    ),
    scene!(
        "thickness_modifier_add",
        has_style,
        |e, k, _, _| add(e, MODIFIERS[3], k, "ALONG_STROKE"),
        "type"
    ),
    scene!("modifier_remove", has_modifier, |e, _, t, _| {
        let (style, list, item) = modifier(e, t)?;
        e.remove_freestyle_item(style, list, item)?;
        Ok("FINISHED")
    }),
    scene!(
        "modifier_move",
        has_modifier,
        |e, k, t, _| {
            let (style, list, item) = modifier(e, t)?;
            moved(e, style, list, item, k)
        },
        "direction"
    ),
    scene!("modifier_copy", has_modifier, |e, _, t, _| {
        let (style, list, item) = modifier(e, t)?;
        e.copy_freestyle_modifier(style, list, item)?;
        Ok("FINISHED")
    }),
];

fn make_stroke_material(engine: &mut NativeEngine, style: Handle) -> Rna<()> {
    let style = engine.value(style)?;
    if style.int("use_nodes") != 0 && style.ptr("nodetree") != 0 {
        return Err(ShimError::unsupported(
            "Freestyle stroke material creation from a custom line-style node tree",
        ));
    }
    let material = engine.create(ba_core::dom::Kind::Material, "stroke_shader")?;
    engine.set_str(material, "blend_method", "HASHED")?;
    let tree = engine
        .node_tree(material)?
        .ok_or_else(|| ShimError::missing("Freestyle stroke material node tree"))?;
    for node in engine.collection_items(tree, "nodes")? {
        engine.remove_node(tree, node)?;
    }
    let mut add = |ty: &str, name: &str, xy| -> Rna<Handle> {
        let node = engine.create_node_at(tree, ty, name, xy)?;
        super::super::rna::populate_default_node_sockets(engine, tree, node, ty)?;
        Ok(node)
    };
    let color = add("ShaderNodeAttribute", "Attribute", [0., -200.])?;
    let base_color = add("ShaderNodeMixRGB", "Mix", [200., -200.])?;
    let alpha = add("ShaderNodeAttribute", "Attribute", [400., 300.])?;
    let base_alpha = add("ShaderNodeMixRGB", "Mix", [600., 300.])?;
    let emission = add("ShaderNodeEmission", "Emission", [400., -200.])?;
    let light_path = add("ShaderNodeLightPath", "Light Path", [400., 100.])?;
    let mix_color = add("ShaderNodeMixShader", "Mix Shader", [600., -100.])?;
    let transparent = add(
        "ShaderNodeBsdfTransparent",
        "Transparent BSDF",
        [600., 100.],
    )?;
    let mix_alpha = add("ShaderNodeMixShader", "Mix Shader", [800., 100.])?;
    let output = add("ShaderNodeOutputMaterial", "Material Output", [1000., 100.])?;
    engine.set_str(color, "attribute_name", "Color")?;
    engine.set_str(alpha, "attribute_name", "Alpha")?;
    let socket = |engine: &NativeEngine, node, list, index| {
        engine
            .collection_items(node, list)?
            .get(index)
            .copied()
            .ok_or_else(|| ShimError::missing("Freestyle stroke material node socket"))
    };
    engine.set_socket_float(socket(engine, base_color, "inputs", 0)?, 0.)?;
    engine.set_socket_float(socket(engine, base_alpha, "inputs", 0)?, 0.)?;
    for (from, to, input) in [
        (color, base_color, 1),
        (base_color, emission, 0),
        (emission, mix_color, 2),
        (light_path, mix_color, 0),
        (base_alpha, mix_alpha, 0),
        (alpha, base_alpha, 1),
        (transparent, mix_alpha, 1),
        (mix_color, mix_alpha, 2),
        (mix_alpha, output, 0),
    ] {
        engine.create_link(
            tree,
            from,
            socket(engine, from, "outputs", 0)?,
            to,
            socket(engine, to, "inputs", input)?,
        )?;
    }
    Ok(())
}

fn config(e: &NativeEngine) -> Option<i64> {
    let scene = e.value(e.active_scene().ok()?).ok()?;
    let layer = e.value(e.view_layer().ok()?).ok()?;
    ba_core::dom::render::freestyle::enabled(scene, layer)
        .then(|| layer.int("freestyle_config.mode"))
}
fn editor(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    config(e) == Some(2)
}
fn script(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    config(e) == Some(1)
}
fn active_set(e: &NativeEngine) -> Rna<Handle> {
    let layer = e.view_layer()?;
    let index = e.freestyle_active_index(layer)?;
    e.collection_items(layer, SETS)?
        .get(index as usize)
        .copied()
        .ok_or_else(|| ShimError::missing("active Freestyle line set"))
}
fn active_style(e: &NativeEngine) -> Rna<Handle> {
    e.ptr(active_set(e)?, "linestyle")?
        .ok_or_else(|| ShimError::missing("active Freestyle line style"))
}
fn has_active(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    active_set(e).is_ok()
}
fn has_set(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && active_set(e).is_ok()
}
fn has_style(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && active_style(e).is_ok()
}
fn has_module(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    script(e, t, mode)
        && t.freestyle_module.is_some_and(|m| {
            e.view_layer()
                .and_then(|h| e.collection_items(h, MODULES))
                .is_ok_and(|v| v.contains(&m))
        })
}
fn modifier(e: &NativeEngine, t: &Targets) -> Rna<(Handle, &'static str, Handle)> {
    let style = active_style(e)?;
    let item = t
        .freestyle_modifier
        .ok_or_else(|| ShimError::missing("Freestyle modifier in context"))?;
    let list = MODIFIERS
        .into_iter()
        .find(|list| {
            e.collection_items(style, list)
                .is_ok_and(|v| v.contains(&item))
        })
        .ok_or_else(|| {
            ShimError::missing("modifier is not owned by the active Freestyle line style")
        })?;
    Ok((style, list, item))
}
fn has_modifier(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editor(e, t, mode) && modifier(e, t).is_ok()
}
fn moved(
    e: &mut NativeEngine,
    parent: Handle,
    list: &str,
    item: Handle,
    k: &Map<String, Value>,
) -> Rna<&'static str> {
    let step = match k.get("direction").and_then(Value::as_str).unwrap_or("UP") {
        "UP" => -1,
        "DOWN" => 1,
        _ => return Err(ShimError::value("direction must be UP or DOWN")),
    };
    Ok(if e.move_freestyle_item(parent, list, item, step)? {
        "FINISHED"
    } else {
        "CANCELLED"
    })
}
fn add(
    e: &mut NativeEngine,
    list: &str,
    k: &Map<String, Value>,
    default: &str,
) -> Rna<&'static str> {
    let ty = k.get("type").and_then(Value::as_str).unwrap_or(default);
    e.new_freestyle_modifier(active_style(e)?, list, "", ty)?;
    Ok("FINISHED")
}
