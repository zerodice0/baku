use super::{Op, Rna, Targets, choice, count, object_author::{session_id, text}};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "scene.new", keys: &["type"], poll: scene, run: |e, a, _, _| new_scene(e, a, false) },
    Op { id: "scene.drop_scene_asset", keys: &["session_uid"], poll: scene, run: |e, a, _, _| {
        let Some(s) = session_id(e, a, Kind::Scene)? else { return Ok("CANCELLED"); };
        e.activate_scene(s)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.add_compositor_effect", keys: &[], poll: scene, run: |e, _, _, _| {
        e.add_scene_compositor_effect(e.active_scene()?, "Scene Effect", None)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.remove_compositor_effect", keys: &["name"], poll: scene, run: |e, a, _, _| {
        let scene = e.active_scene()?;
        let name = text(a, "name", "Name")?;
        let effect = effect_named(e, scene, name, false)?;
        e.remove_scene_compositor_effect(scene, effect)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.duplicate_compositor_effect", keys: &["name"], poll: scene, run: |e, a, _, _| {
        let scene = e.active_scene()?;
        let name = text(a, "name", "")?;
        let effect = effect_named(e, scene, name, true)?;
        let name = e.value(effect)?.string("name").to_owned();
        e.add_scene_compositor_effect(scene, &name, Some(effect))?;
        Ok("FINISHED")
    } },
    Op { id: "scene.set_active_compositor_effect", keys: &["name"], poll: scene, run: |e, a, _, _| {
        let scene = e.active_scene()?;
        let effect = effect_named(e, scene, text(a, "name", "")?, false)?;
        e.activate_scene_compositor_effect(scene, effect)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.move_compositor_effect_to_index", keys: &["name", "index"], poll: scene, run: |e, a, _, _| {
        let scene = e.active_scene()?;
        let name = text(a, "name", "")?;
        let effects = e.scene_compositor_effects(scene)?;
        let from = effects.iter().position(|&h| e.value(h).is_ok_and(|r| r.string("name") == name))
            .ok_or_else(|| ShimError::value(format!("No effect '{name}' in scene")))?;
        let to = count(a, "index", 0, 0, i32::MAX as u32)?;
        e.move_scene_compositor_effect(scene, effects, from, to)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.new_compositor_effect_node_group", keys: &[], poll: scene, run: |e, _, _, _| {
        let scene = e.active_scene()?;
        let tree = e.create_scene_effect_tree()?;
        let effect = match active_effect(e, scene)? {
            Some(effect) => effect,
            None => e.add_scene_compositor_effect(scene, "Scene Effect", None)?,
        };
        e.assign_scene_compositor_effect_tree(effect, tree, e.value(effect)?.int("flags") & 8 != 0)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.duplicate_compositor_effect_node_group", keys: &[], poll: scene, run: |e, _, _, _| {
        let Some(effect) = active_effect(e, e.active_scene()?)? else { return Err(ShimError::value("No active effect to duplicate")); };
        let Some(tree) = e.ptr(effect, "node_group")? else { return Err(ShimError::value("No node group to duplicate")); };
        let copy = e.copy_id(tree)?;
        e.assign_scene_compositor_effect_tree(effect, copy, true)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.add_compositor_effect_node_group_asset", keys: &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "session_uid"], poll: scene, run: |e, a, _, _| {
        let library = text(a, "asset_library_type", "LOCAL")?;
        let identifier = text(a, "asset_library_identifier", "")?;
        let relative = text(a, "relative_asset_identifier", "")?;
        let Some(tree) = session_id(e, a, Kind::ShaderNodeTree)? else {
            return Err(ShimError::unsupported(format!("asset_library_type={library}, asset_library_identifier={identifier:?}, relative_asset_identifier={relative:?}: a loaded Compositor Node Tree session_uid is required")));
        };
        let value = e.value(tree)?;
        if value.string("idname") != "CompositorNodeTree" { return Err(ShimError::value("Asset is not a compositing node group")); }
        let name = value.id_name().to_owned();
        let effect = e.add_scene_compositor_effect(e.active_scene()?, &name, None)?;
        e.assign_scene_compositor_effect_tree(effect, tree, false)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.new_sequencer_scene", keys: &["type"], poll: scene, run: |e, a, _, _| new_scene(e, a, true) },
    Op { id: "scene.delete", keys: &[], poll: |e, t, m| scene(e, t, m) && e.items(Kind::Scene).len() > 1, run: |e, _, _, _| {
        e.remove_unlinking(e.active_scene()?)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.view_layer_add_aov", keys: &[], poll: view_layer, run: |e, _, _, _| {
        e.add_view_layer_aov(e.view_layer()?)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.view_layer_remove_aov", keys: &[], poll: |e, t, m| view_layer(e, t, m) && active(e, "active_aov").is_ok_and(|p| p.is_some()), run: |e, _, _, _| remove(e, "aovs", "active_aov") },
    Op { id: "scene.view_layer_add_lightgroup", keys: &["name"], poll: view_layer, run: |e, a, _, _| {
        let name = text(a, "name", "Lightgroup")?;
        e.add_view_layer_lightgroup(e.view_layer()?, if name.is_empty() { "Lightgroup" } else { name })?;
        Ok("FINISHED")
    } },
    Op { id: "scene.view_layer_remove_lightgroup", keys: &[], poll: |e, t, m| view_layer(e, t, m) && active(e, "active_lightgroup").is_ok_and(|p| p.is_some()), run: |e, _, _, _| remove(e, "lightgroups", "active_lightgroup") },
    Op { id: "scene.view_layer_remove_unused_lightgroups", keys: &[], poll: view_layer, run: |e, _, _, _| remove_unused(e) },
    Op { id: "scene.view_layer_add_used_lightgroups", keys: &[], poll: view_layer, run: |e, _, _, _| add_used(e) },
    Op { id: "material.new", keys: &[], poll: scene, run: |e, _, _, _| {
        let material = e.create(Kind::Material, "Material")?;
        e.enable_nodes(material)?;
        Ok("FINISHED")
    } },
];

fn active_effect(e: &NativeEngine, scene: Handle) -> Rna<Option<Handle>> {
    Ok(e.scene_compositor_effects(scene)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.int("flags") & 4 != 0)))
}

fn effect_named(e: &NativeEngine, scene: Handle, name: &str, default_active: bool) -> Rna<Handle> {
    if name.is_empty() && default_active {
        return active_effect(e, scene)?.ok_or_else(|| ShimError::value("No active effect in scene"));
    }
    e.scene_compositor_effects(scene)?.into_iter().find(|&h| e.value(h).is_ok_and(|v| v.string("name") == name))
        .ok_or_else(|| ShimError::value(format!("No effect '{name}' in scene")))
}

fn scene(e: &NativeEngine, _: &Targets, _: &str) -> bool { e.active_scene().is_ok() }
fn view_layer(e: &NativeEngine, _: &Targets, _: &str) -> bool {
    e.view_layer().is_ok() && e.active_scene().and_then(|h| e.value(h)).is_ok_and(|v| v.ptr("id.lib") == 0)
}
fn active(e: &NativeEngine, field: &str) -> Rna<Option<Handle>> { e.ptr(e.view_layer()?, field) }

fn new_scene(e: &mut NativeEngine, a: &Map<String, Value>, sequencer: bool) -> Rna<&'static str> {
    let kind = choice(a, "type", "NEW", &["NEW", "EMPTY", "LINK_COPY", "FULL_COPY"])?;
    let current = e.active_scene()?;
    let name = e.value(current)?.id_name().to_owned();
    if sequencer && e.value(current)?.follow("ed").is_some_and(|ed| ed.list("seqbase").next().is_some()) {
        return Err(ShimError::unsupported(format!("type={kind}: adding a new scene to a nonempty sequencer is not supported")));
    }
    let scene = match if sequencer { "NEW" } else { kind } {
        "NEW" => e.create(Kind::Scene, &name)?,
        "LINK_COPY" => e.copy_id(current)?,
        "EMPTY" => e.copy_empty_scene(current, &name)?,
        _ => return Err(ShimError::unsupported(format!("type={kind}: a full scene and dependency copy is not supported"))),
    };
    e.activate_scene(scene)?;
    Ok("FINISHED")
}

fn remove(e: &mut NativeEngine, list: &str, field: &str) -> Rna<&'static str> {
    let Some(pass) = active(e, field)? else { return Ok("CANCELLED"); };
    e.remove_view_layer_pass(e.view_layer()?, list, pass)?;
    Ok("FINISHED")
}

fn add_used(e: &mut NativeEngine) -> Rna<&'static str> {
    let layer = e.view_layer()?;
    let scene = e.active_scene()?;
    let mut unique = e.collection_items(layer, "lightgroups")?.into_iter()
        .map(|group| Ok(e.value(group)?.string("name").to_owned())).collect::<Rna<std::collections::HashSet<_>>>()?;
    for owner in e.ptr(scene, "world")?.into_iter().chain(e.collection_items(layer, "objects")?.into_iter().rev()) {
        let name = e.get_json(owner, "lightgroup")?;
        if let Some(name) = name.as_str().filter(|v| !v.is_empty() && unique.insert((*v).to_owned())) {
            e.add_view_layer_lightgroup(layer, name)?;
        }
    }
    Ok("FINISHED")
}

fn remove_unused(e: &mut NativeEngine) -> Rna<&'static str> {
    let layer = e.view_layer()?;
    let mut used = std::collections::HashSet::new();
    let scene = e.active_scene()?;
    for object in e.collection_items(layer, "objects")?.into_iter().chain(e.ptr(scene, "world")?) {
        let name = e.get_json(object, "lightgroup")?;
        if let Some(name) = name.as_str().filter(|v| !v.is_empty()) { used.insert(name.to_owned()); }
    }
    for group in e.collection_items(layer, "lightgroups")? {
        if !used.contains(e.value(group)?.string("name")) { e.remove_view_layer_pass(layer, "lightgroups", group)?; }
    }
    Ok("FINISHED")
}
