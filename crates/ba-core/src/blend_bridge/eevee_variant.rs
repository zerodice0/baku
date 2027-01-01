use super::{Material, MaterialGraph, NodeTree, Scene, Target, displacement_method, eevee_shader,
    graph_with_context, shader_attributes, unlit};
use crate::blend_bridge::{BlendSidecar, animation, key, source_scene};
use ba_scene_graph::{Snapshot, SnapshotPatch};
use std::{collections::HashSet, path::Path};

fn differs(tree: ba_blend::Value<'_>, output: &str) -> bool {
    let mut pending = vec![tree];
    let mut seen = HashSet::new();
    while let Some(inner) = pending.pop() {
        if !seen.insert(inner.old()) {
            continue;
        }
        for node in inner.list("nodes") {
            let id = node.string("idname");
            if eevee_shader::eevee_only(id)
                || id == "ShaderNodeScript"
                || (inner.old() == tree.old() && id == output && node.int("custom1") != 0)
                || (id == "ShaderNodeVectorTransform"
                    && node.follow("storage").is_some_and(|s| s.int("convert_from") == 3 || s.int("convert_to") == 3))
            {
                return true;
            }
            if id == "ShaderNodeGroup" && let Some(group) = node.follow("id").filter(|v| v.ty() == "bNodeTree") {
                pending.push(group);
            }
        }
    }
    false
}

pub(crate) fn snapshot(
    base: &Snapshot,
    sidecar: &BlendSidecar,
    directory: &Path,
) -> anyhow::Result<Option<Snapshot>> {
    let file = sidecar.blend();
    let root = base.root_record();
    let frame = root.frame as f32 + root.subframe;
    let mut scene = Scene { frame: root.frame, subframe: root.subframe, ..Default::default() };
    let mut patch = SnapshotPatch::default();
    let mut warnings = Vec::new();
    for raw in file.ids("MA") {
        let Some(tree) = raw.follow("nodetree").filter(|v| v.ty() == "bNodeTree") else { continue };
        let output = "ShaderNodeOutputMaterial";
        if !differs(tree, output) {
            continue;
        }
        let id = key(sidecar.namespace(), b"MA", raw.old());
        if base.material_hash(id).is_none() {
            continue;
        }
        let mut material = Material::from_value(raw);
        animation::sample_material(file, raw, frame, &mut material);
        let Some(tree) = material.node_tree() else { continue; };
        let context = format!("Material '{}'", material.name);
        let mut graph = graph_with_context(file, tree, &mut scene, directory, output,
            displacement_method(file, &material), None, &context, &mut warnings,
            Target::Eevee)?.unwrap_or_else(unlit);
        shader_attributes::stage(file, &material, &mut graph, &mut scene);
        patch.materials_put.push((id, graph));
    }
    let mut lower = |owner: ba_blend::Value<'_>, output: &str, context: &str|
        -> anyhow::Result<Option<MaterialGraph>> {
        let Some(raw) = owner.follow("nodetree").filter(|v| v.ty() == "bNodeTree") else { return Ok(None) };
        if !differs(raw, output) {
            return Ok(None);
        }
        let mut tree = NodeTree::from_value(raw);
        animation::sample_node_tree(file, raw, frame, &mut tree);
        Ok(Some(graph_with_context(file, &tree, &mut scene, directory, output,
            "bump", None, context, &mut warnings, Target::Eevee)?.unwrap_or_else(unlit)))
    };
    let world_graph = if let Some(world) = source_scene(file).and_then(|scene| scene.follow("world")) {
        lower(world, "ShaderNodeOutputWorld", &format!("World '{}'", world.id_name()))?
    } else {
        None
    };
    let mut lights = Vec::new();
    for object in file.ids("OB") {
        let Some(data) = object.follow("data").filter(|v| v.ty() == "Light") else { continue };
        let id = sidecar.object_key(object.old());
        let Some(light) = base.light(id) else { continue };
        if let Some(graph) = lower(data, "ShaderNodeOutputLight", &format!("Light '{}'", data.id_name()))? {
            lights.push((id, light, graph));
        }
    }
    if !warnings.is_empty() {
        anyhow::bail!(warnings.join("; "));
    }
    if let Some(graph) = world_graph {
        let mut world = base.world();
        world.shader = scene.resources.material(&graph)?;
        patch.world = Some(world);
    }
    for (id, mut light, graph) in lights {
        light.shader = scene.resources.material(&graph)?;
        patch.lights_put.push((id, light));
    }
    if patch.materials_put.is_empty() && patch.world.is_none() && patch.lights_put.is_empty() {
        return Ok(None);
    }
    patch.assets_put = scene.assets.0.into_iter().filter(|(id, _)| base.asset(*id).is_none())
        .map(|(id, asset)| (id, asset.into_vec())).collect();
    patch.resources = scene.resources;
    Ok(Some(base.patch_incremental(patch)?))
}
