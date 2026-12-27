use super::{Handle, NativeEngine, Op, Rna, ShimError, Targets, scene_author::target_layer};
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
    scene!("stroke_material_create", has_layer, |engine, _, t, reports| {
        let Ok(style) = active_style(engine, t) else {
            reports.push("No active line style in the current scene".into());
            return Ok("CANCELLED");
        };
        engine.transaction(|engine| make_stroke_material(engine, style))?;
        Ok("FINISHED")
    }),
    scene!("lineset_add", has_layer, |e, _, t, _| {
        let layer = target_layer(e,t)?;
        let count = e.collection_items(layer, SETS)?.len();
        let name = if count == 0 {
            "LineSet".into()
        } else {
            format!("LineSet {}", count + 1)
        };
        e.new_freestyle_lineset(layer, &name)?;
        Ok("FINISHED")
    }),
    scene!("lineset_copy", has_active, |e, _, t, _| {
        e.copy_freestyle_lineset(active_set(e,t)?)?;
        Ok("FINISHED")
    }),
    scene!("lineset_paste", has_active, |e, _, t, _| {
        e.paste_freestyle_lineset(target_layer(e,t)?, active_set(e,t)?)?;
        Ok("FINISHED")
    }),
    scene!("lineset_remove", has_active, |e, _, t, _| {
        let layer = target_layer(e,t)?;
        let active = active_set(e,t)?;
        e.remove_freestyle_item(layer, SETS, active)?;
        Ok("FINISHED")
    }),
    scene!(
        "lineset_move",
        has_active,
        |e, k, t, _| {
            let layer = target_layer(e,t)?;
            let active = active_set(e,t)?;
            moved(e, layer, SETS, active, k)
        },
        "direction"
    ),
    scene!("linestyle_new", has_active, |e, _, t, _| {
        let active = active_set(e,t)?;
        let style = if let Some(previous) = e.ptr(active, "linestyle")? {
            e.copy_id(previous)?
        } else {
            e.create(ba_core::dom::Kind::LineStyle, "LineStyle")?
        };
        e.set_ptr(active, "linestyle", Some(style))?;
        Ok("FINISHED")
    }),
    scene!("module_add", has_layer, |e, _, t, _| {
        e.new_freestyle_module(target_layer(e,t)?)?;
        Ok("FINISHED")
    }),
    scene!("module_remove", has_module, |e, _, t, _| {
        let layer = target_layer(e,t)?;
        e.remove_freestyle_item(layer, MODULES, t.freestyle_module.unwrap())?;
        Ok("FINISHED")
    }),
    scene!(
        "module_move",
        has_module,
        |e, k, t, _| { moved(e, target_layer(e,t)?, MODULES, t.freestyle_module.unwrap(), k) },
        "direction"
    ),
    scene!(
        "geometry_modifier_add",
        has_active,
        |e, k, t, _| add(e, t, MODIFIERS[0], k, "SAMPLING"),
        "type"
    ),
    scene!(
        "color_modifier_add",
        has_active,
        |e, k, t, _| add(e, t, MODIFIERS[1], k, "ALONG_STROKE"),
        "type"
    ),
    scene!(
        "alpha_modifier_add",
        has_active,
        |e, k, t, _| add(e, t, MODIFIERS[2], k, "ALONG_STROKE"),
        "type"
    ),
    scene!(
        "thickness_modifier_add",
        has_active,
        |e, k, t, _| add(e, t, MODIFIERS[3], k, "ALONG_STROKE"),
        "type"
    ),
    scene!("modifier_remove", has_active, |e, _, t, _| {
        let (style, list, item) = modifier(e, t)?;
        e.remove_freestyle_item(style, list, item)?;
        Ok("FINISHED")
    }),
    scene!(
        "modifier_move",
        has_active,
        |e, k, t, _| {
            let (style, list, item) = modifier(e, t)?;
            moved(e, style, list, item, k)
        },
        "direction"
    ),
    scene!("modifier_copy", has_active, |e, _, t, _| {
        let (style, list, item) = modifier(e, t)?;
        e.copy_freestyle_modifier(style, list, item)?;
        Ok("FINISHED")
    }),
];

fn make_stroke_material(engine: &mut NativeEngine, style: Handle) -> Rna<()> {
    let source = if engine.value(style)?.int("use_nodes") != 0 { engine.node_tree(style)? } else { None };
    let material = engine.create(ba_core::dom::Kind::Material, "stroke_shader")?;
    engine.set_str(material, "blend_method", "HASHED")?;
    let tree = if let Some(source) = source {
        engine.copy_freestyle_stroke_tree(source, material)?
    } else {
        let tree = engine.node_tree(material)?.ok_or_else(|| ShimError::missing("Freestyle stroke material node tree"))?;
        for node in engine.collection_items(tree, "nodes")? { engine.remove_node(tree, node)?; }
        tree
    };
    let copied_nodes = engine.collection_items(tree, "nodes")?;
    let style_output = copied_nodes.iter().copied().find(|&node| engine.value(node).is_ok_and(|v|
        v.string("idname") == "ShaderNodeOutputLineStyle" && v.int("flag") & (1 << 6) != 0
    ));
    let mut add = |ty: &str, name: &str, xy| -> Rna<Handle> {
        let node = engine.create_node_at(tree, ty, name, xy)?;
        super::super::rna::populate_default_node_sockets(engine, tree, node, ty)?;
        Ok(node)
    };
    let color = add("ShaderNodeAttribute", "Attribute", [0., -200.])?;
    let base_color = add("ShaderNodeMixRGB", "Mix (Legacy)", [200., -200.])?;
    let alpha = add("ShaderNodeAttribute", "Attribute", [400., 300.])?;
    let base_alpha = add("ShaderNodeMixRGB", "Mix (Legacy)", [600., 300.])?;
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
    if let Some(style_output) = style_output {
        engine.freestyle_stroke_blend(style_output, base_color)?;
        let links = engine.collection_items(tree, "links")?.into_iter()
            .map(|link| Ok((link, engine.editor_link_endpoints(link)?))).collect::<Rna<Vec<_>>>()?;
        for (index, (mix, input)) in [(base_color, 2), (base_color, 0), (base_alpha, 2), (base_alpha, 0)].into_iter().enumerate() {
            let source = socket(engine, style_output, "inputs", index)?;
            let dest = socket(engine, mix, "inputs", input)?;
            if let Some((_, [node, from, ..])) = links.iter().find(|(_, endpoints)| endpoints[3] == source) {
                engine.create_link(tree, *node, *from, mix, dest)?;
                continue;
            }
            let value = engine.value(source)?.follow("default_value")
                .ok_or_else(|| ShimError::missing("line style socket default"))?;
            match index {
                0 => engine.set_socket_color(dest, value.floats("value"))?,
                2 => engine.set_socket_color(dest, [value.float("value"), value.float("value"), value.float("value"), 1.])?,
                _ => engine.set_socket_float(dest, value.float("value"))?,
            }
        }
        let links = engine.collection_items(tree, "links")?.into_iter()
            .map(|link| Ok((link, engine.editor_link_endpoints(link)?))).collect::<Rna<Vec<_>>>()?;
        for node in copied_nodes {
            let raw = engine.value(node)?;
            if raw.string("idname") != "ShaderNodeUVAlongStroke" { continue; }
            let [x, y] = raw.floats("location");
            let map = if raw.int("custom1") & 1 != 0 { "along_stroke_tips" } else { "along_stroke" };
            let old = socket(engine, node, "outputs", 0)?;
            let uv = engine.create_node_at(tree, "ShaderNodeUVMap", "UV Map", [x - 200., y])?;
            super::super::rna::populate_default_node_sockets(engine, tree, uv, "ShaderNodeUVMap")?;
            engine.set_str(uv, "uv_map", map)?;
            let new = socket(engine, uv, "outputs", 0)?;
            for (link, [_, from, to, input]) in &links {
                if *from != old { continue; }
                engine.remove_link(tree, *link)?;
                engine.create_link(tree, uv, new, *to, *input)?;
            }
        }
    }
    engine.node_tree_active_set(tree, Some(output))
}

fn has_layer(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    target_layer(e,t).is_ok()
}
fn active_set(e: &NativeEngine,t: &Targets) -> Rna<Handle> {
    let layer=target_layer(e,t)?;
    let index = e.freestyle_active_index(layer)?;
    e.collection_items(layer, SETS)?
        .get(index as usize)
        .copied()
        .ok_or_else(|| ShimError::missing("active Freestyle line set"))
}
fn active_style(e: &NativeEngine,t: &Targets) -> Rna<Handle> {
    e.ptr(active_set(e,t)?, "linestyle")?
        .ok_or_else(|| ShimError::missing("active Freestyle line style"))
}
fn has_active(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    active_set(e,t).is_ok()
}
fn has_module(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.freestyle_module.is_some_and(|m| {
        target_layer(e,t)
            .and_then(|h| e.collection_items(h, MODULES))
            .is_ok_and(|v| v.contains(&m))
    })
}
fn modifier(e: &NativeEngine, t: &Targets) -> Rna<(Handle, &'static str, Handle)> {
    let style = active_style(e,t)?;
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
    e.move_freestyle_item(parent, list, item, step)?;
    Ok("FINISHED")
}
fn add(
    e: &mut NativeEngine,
    t: &Targets,
    list: &str,
    k: &Map<String, Value>,
    default: &str,
) -> Rna<&'static str> {
    let ty = k.get("type").and_then(Value::as_str).unwrap_or(default);
    e.new_freestyle_modifier(active_style(e,t)?, list, "", ty)?;
    Ok("FINISHED")
}
