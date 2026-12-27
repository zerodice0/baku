use super::{Op, Rna, Targets, choice, count, object_author::{session_id, text}};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[
    Op { id: "scene.new", keys: &["type"], poll: scene, run: |e, a, t, _| new_scene(e, a, t, false) },
    Op { id: "scene.drop_scene_asset", keys: &["session_uid"], poll: scene, run: |e, a, _, _| {
        let Some(s) = session_id(e, a, Kind::Scene)? else { return Ok("CANCELLED"); };
        e.activate_scene(s)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.add_compositor_effect", keys: &[], poll: scene, run: |e, _, t, _| {
        e.add_scene_compositor_effect(target_scene(e,t)?, "Scene Effect", None)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.remove_compositor_effect", keys: &["name"], poll: scene, run: |e, a, t, _| {
        let scene = target_scene(e,t)?;
        let name = text(a, "name", "Name")?;
        let effect = effect_named(e, scene, name, false)?;
        e.remove_scene_compositor_effect(scene, effect)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.duplicate_compositor_effect", keys: &["name"], poll: scene, run: |e, a, t, _| {
        let scene = target_scene(e,t)?;
        let name = text(a, "name", "")?;
        let effect = effect_named(e, scene, name, true)?;
        let name = e.value(effect)?.string("name").to_owned();
        e.add_scene_compositor_effect(scene, &name, Some(effect))?;
        Ok("FINISHED")
    } },
    Op { id: "scene.set_active_compositor_effect", keys: &["name"], poll: scene, run: |e, a, t, _| {
        let scene = target_scene(e,t)?;
        let effect = effect_named(e, scene, text(a, "name", "")?, false)?;
        e.activate_scene_compositor_effect(scene, effect)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.move_compositor_effect_to_index", keys: &["name", "index"], poll: scene, run: |e, a, t, _| {
        let scene = target_scene(e,t)?;
        let name = text(a, "name", "")?;
        let effects = e.scene_compositor_effects(scene)?;
        let from = effects.iter().position(|&h| e.value(h).is_ok_and(|r| r.string("name") == name))
            .ok_or_else(|| ShimError::value(format!("No effect '{name}' in scene")))?;
        let to = count(a, "index", 0, 0, i32::MAX as u32)?;
        e.move_scene_compositor_effect(scene, effects, from, to)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.new_compositor_effect_node_group", keys: &[], poll: scene, run: |e, _, t, _| {
        let scene = target_scene(e,t)?;
        let tree = e.create_scene_effect_tree()?;
        let effect = match active_effect(e, scene)? {
            Some(effect) => effect,
            None => e.add_scene_compositor_effect(scene, "Scene Effect", None)?,
        };
        e.assign_scene_compositor_effect_tree(effect,Some(tree),e.value(effect)?.int("flags")&8!=0)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.duplicate_compositor_effect_node_group", keys: &[], poll: scene, run: |e, _, t, _| {
        let Some(effect) = active_effect(e, target_scene(e,t)?)? else { return Err(ShimError::value("No active effect to duplicate")); };
        let Some(tree) = e.ptr(effect, "node_group")? else { return Err(ShimError::value("No node group to duplicate")); };
        let copy = e.copy_id(tree)?;
        e.assign_scene_compositor_effect_tree(effect,Some(copy),true)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.add_compositor_effect_node_group_asset", keys: &["asset_library_type", "asset_library_identifier", "relative_asset_identifier", "session_uid"], poll: scene, run: |e, a, t, _| {
        let library = text(a, "asset_library_type", "LOCAL")?;
        let identifier = text(a, "asset_library_identifier", "")?;
        let relative = text(a, "relative_asset_identifier", "")?;
        let Some(tree) = session_id(e, a, Kind::ShaderNodeTree)? else {
            return Err(ShimError::unsupported(format!("asset_library_type={library}, asset_library_identifier={identifier:?}, relative_asset_identifier={relative:?}: a loaded Compositor Node Tree session_uid is required")));
        };
        let value = e.value(tree)?;
        if value.string("idname") != "CompositorNodeTree" { return Err(ShimError::value("Asset is not a compositing node group")); }
        let name = value.id_name().to_owned();
        let effect = e.add_scene_compositor_effect(target_scene(e,t)?, &name, None)?;
        e.assign_scene_compositor_effect_tree(effect,Some(tree),false)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.new_sequencer_scene", keys: &["type"], poll: scene, run: |e, a, t, _| new_scene(e, a, t, true) },
    Op { id: "scene.delete", keys: &[], poll: |e, t, m| scene(e, t, m) && e.items(Kind::Scene).len() > 1, run: |e, _, _, _| {
        e.remove_unlinking(e.active_scene()?)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.view_layer_add_aov", keys: &[], poll: view_layer, run: |e, _, t, _| {
        e.add_view_layer_aov(target_layer(e,t)?)?;
        Ok("FINISHED")
    } },
    Op { id: "scene.view_layer_remove_aov", keys: &[], poll: view_layer, run: |e, _, t, _| remove(e,t,"aovs","active_aov") },
    Op { id: "scene.view_layer_add_lightgroup", keys: &["name"], poll: view_layer, run: |e, a, t, _| {
        let name = text(a, "name", "Lightgroup")?;
        e.add_view_layer_lightgroup(target_layer(e,t)?, if name.is_empty() { "Lightgroup" } else { name })?;
        Ok("FINISHED")
    } },
    Op { id: "scene.view_layer_remove_lightgroup", keys: &[], poll: view_layer, run: |e, _, t, _| remove(e,t,"lightgroups","active_lightgroup") },
    Op { id: "scene.view_layer_remove_unused_lightgroups", keys: &[], poll: view_layer, run: |e, _, t, _| remove_unused(e,t) },
    Op { id: "scene.view_layer_add_used_lightgroups", keys: &[], poll: view_layer, run: |e, _, t, _| add_used(e,t) },
    Op { id: "material.new", keys: &[], poll: scene, run: |e, _, _, _| {
        let material = e.create(Kind::Material, "Material")?;
        e.enable_nodes(material)?;
        let tree = e.node_tree(material)?
            .ok_or_else(|| ShimError::missing("new material node tree"))?;
        let output = e.find_node(tree, "Material Output")?;
        e.node_tree_active_set(tree, Some(output))?;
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

pub(super) fn target_scene(e: &NativeEngine,t: &Targets) -> Rna<Handle> {
    if let Some(scene)=t.scene{e.value(scene)?;Ok(scene)}else{e.active_scene()}
}

pub(super) fn target_layer(e: &NativeEngine,t: &Targets) -> Rna<Handle> {
    let scene=target_scene(e,t)?;
    if let Some(layer)=t.member("view_layer") {
        if layer.owner()!=scene.old(){return Err(ShimError::value("view layer does not belong to the target scene"));}
        e.value(layer)?;
        return Ok(layer);
    }
    let current=e.view_layer()?;
    if current.owner()==scene.old(){return Ok(current);}
    let name=e.value(current)?.string("name");
    let layers=e.collection_items(scene,"view_layers")?;
    layers.iter().copied().find(|&layer|e.value(layer).is_ok_and(|v|v.string("name")==name))
        .or_else(||layers.first().copied()).ok_or_else(||ShimError::missing("no view layer in target scene"))
}

fn scene(e: &NativeEngine,t: &Targets,_: &str) -> bool { target_scene(e,t).is_ok() }
fn view_layer(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    target_layer(e,t).is_ok() && target_scene(e,t).and_then(|h|e.value(h)).is_ok_and(|v|v.ptr("id.lib")==0)
}
fn active(e: &NativeEngine,t: &Targets,field: &str) -> Rna<Option<Handle>> {e.ptr(target_layer(e,t)?,field)}

fn new_scene(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, sequencer: bool) -> Rna<&'static str> {
    let kind = choice(a, "type", "NEW", &["NEW", "EMPTY", "LINK_COPY", "FULL_COPY"])?;
    let workspace = if sequencer { t.member("workspace").or_else(|| e.screen_workspace(t.member("window"))) } else { None };
    let source = if sequencer {
        match t.sequencer_scene {
            Some(scene) => Some(scene),
            None => workspace.map(|workspace| e.screen_workspace_sequencer_scene(workspace)).transpose()?.flatten(),
        }
    } else {
        Some(target_scene(e, t)?)
    };
    e.transaction(|e| {
        let scene = match (kind, source) {
            ("NEW", _) | (_, None) => e.create(Kind::Scene, "Scene")?,
            ("LINK_COPY", Some(source)) => {
                let scene = e.vse_scene_copy(source, false)?;
                e.vse_editor_clear(scene)?;
                scene
            }
            ("EMPTY", Some(source)) => {
                let name = e.value(source)?.id_name().to_owned();
                e.copy_empty_scene(source, &name)?
            }
            (_, Some(source)) => e.vse_scene_copy(source, true)?,
        };
        if sequencer {
            e.vse_editor_create(scene)?;
            if let Some(workspace) = workspace { e.screen_set_workspace_sequencer_scene(workspace, scene)?; }
        }
        e.activate_scene(scene)?;
        Ok("FINISHED")
    })
}

fn remove(e: &mut NativeEngine,t: &Targets,list: &str,field: &str) -> Rna<&'static str> {
    let Some(pass)=active(e,t,field)? else{return Ok("FINISHED");};
    e.remove_view_layer_pass(target_layer(e,t)?,list,pass)?;
    Ok("FINISHED")
}

fn add_used(e: &mut NativeEngine,t: &Targets) -> Rna<&'static str> {
    let layer=target_layer(e,t)?;
    let scene=target_scene(e,t)?;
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

fn remove_unused(e: &mut NativeEngine,t: &Targets) -> Rna<&'static str> {
    let layer=target_layer(e,t)?;
    let mut used=std::collections::HashSet::new();
    let scene=target_scene(e,t)?;
    for object in e.collection_items(layer, "objects")?.into_iter().chain(e.ptr(scene, "world")?) {
        let name = e.get_json(object, "lightgroup")?;
        if let Some(name) = name.as_str().filter(|v| !v.is_empty()) { used.insert(name.to_owned()); }
    }
    for group in e.collection_items(layer, "lightgroups")? {
        if !used.contains(e.value(group)?.string("name")) { e.remove_view_layer_pass(layer, "lightgroups", group)?; }
    }
    Ok("FINISHED")
}
