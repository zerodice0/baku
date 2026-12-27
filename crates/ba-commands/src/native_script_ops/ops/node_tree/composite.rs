use super::*;
use crate::handlers::render::{load_node_editor_exr, render_node_editor_layer, render_node_editor_viewer};
use std::sync::Arc;

fn render_scene(e: &NativeEngine, node: Handle) -> Rna<Option<Handle>> {
    let v = e.value(node)?;
    if v.string("idname") == "CompositorNodeRLayers"
        || matches!(v.string("idname"), "CompositorNodeCryptomatte" | "CompositorNodeCryptomatteV2") && v.int("custom1") == 0
    {
        return Ok(e.ptr(node, "id")?.filter(|&h| e.kind(h).ok() == Some(Kind::Scene)));
    }
    Ok(None)
}

pub(super) fn read_layers(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let graph = tree(e, t)?;
    let mut scenes = std::collections::HashSet::new();
    let mut nodes = Vec::new();
    for node in e.nodes(graph)? {
        let Some(scene) = render_scene(e, node)? else { continue; };
        scenes.insert(scene);
        nodes.push(node);
    }
    e.transaction(|e| {
        for node in nodes {
            if e.value(node)?.string("idname") == "CompositorNodeRLayers" {
                e.refresh_compositor_render_layer(node)?;
            }
        }
        Ok(())
    })?;
    if scenes.is_empty() { return Ok(FINISHED); }
    let (root, temp) = e.editor_render_cache()?;
    let raw_document = e.file_path();
    let absolute = (!raw_document.is_empty()).then(|| std::path::absolute(&raw_document).ok()).flatten();
    let document = absolute.as_deref().and_then(std::path::Path::to_str).unwrap_or(&raw_document);
    for scene in scenes {
        if let Some(path) = super::render_cache::cache_path(document, e.value(scene)?.id_name(), &root, &temp)
            && let Some(path) = path.to_str()
            && let Ok(file) = run.jail.resolve("render cache", path, false)
            && file.is_file()
        {
            let result = run.jail.read_bytes("render cache", path, 0, None, run.max_array_length, run.max_heap_bytes)
                .and_then(|bytes| load_node_editor_exr(e, scene, &bytes, run.max_heap_bytes));
            if let Err(error) = result { warnings.push(error.message); }
        }
    }
    e.editor_invalidate_viewer();
    Ok(FINISHED)
}

pub(super) fn render_changed(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if run.policy.confined() { return Err(ShimError::unsupported("layer rendering requires a caller-authorized session")); }
    let e = &mut *run.engine;
    let scene = t.scene(e)?;
    let value = e.value(scene)?;
    let chosen = value.list("compositor_effects").filter_map(|effect| effect.follow("node_group"))
        .flat_map(|graph| graph.list("nodes")).find(|node| node.ptr("id") == scene.old())
        .and_then(|node| usize::try_from(node.int("custom1")).ok());
    let Some(index) = chosen else { return Ok(CANCELLED); };
    let Some(layer) = e.collection_items(scene, "view_layers")?.get(index).copied() else { return Ok(CANCELLED); };
    let checkpoint = (e.active_scene()? != scene).then(|| e.checkpoint());
    if checkpoint.is_some() { e.activate_scene(scene)?; }
    let result = render_node_editor_layer(e, layer).map_err(|e| ShimError::invalid(e.message));
    if let Some(cp) = checkpoint { e.restore(&cp)?; }
    result?;
    e.editor_invalidate_viewer();
    Ok(FINISHED)
}

pub(super) fn sample(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let Some(space) = space(e, t) else { return Ok(CANCELLED); };
    let typ = t.member_value("event").and_then(|v| v.get("type")).and_then(Value::as_str);
    let release = t.member_value("event").and_then(|v| v.get("value")).and_then(Value::as_str) == Some("RELEASE");
    if typ == Some("ESC") || release && matches!(typ, Some("LEFTMOUSE" | "RIGHTMOUSE")) {
        e.editor_set_viewer_sample(space, None);
        return Ok(CANCELLED);
    }
    let Some(point) = event_point(t, true)?.or(event_point(t, false)?) else { return Ok("PASS_THROUGH"); };
    let graph = tree(e, t)?;
    let view = e.value(space)?;
    if view.int("flag") & 2 == 0 { return Ok(CANCELLED); }
    let [xof, yof, zoom] = [view.float("xof"), view.float("yof"), view.float("zoom")];
    let Some(region) = window_region(e, t) else { return Ok(CANCELLED); };
    let r = e.value(region)?;
    let width = r.int("winx") as f32;
    let height = r.int("winy") as f32;
    let in_view = select::view_point(e, t, point)?;
    if select::hit(e, graph, in_view)?.is_some() || select::socket_hit(e, graph, in_view)?.is_some() { return Ok("PASS_THROUGH"); }
    let pixels = if let Some(frame) = e.editor_viewer_pixels(graph) { frame }
    else if let Some(frame) = e.find(Kind::Image, "Viewer Node").ok()
        .map(|image| e.apidata_inline_image(image)).transpose()?.flatten() { Arc::new(frame) }
    else {
        if run.policy.confined() { return Err(ShimError::unsupported("compositor evaluation requires a caller-authorized session")); }
        let Some(frame) = render_node_editor_viewer(e, graph).map_err(|e| ShimError::invalid(e.message))? else { return Ok(CANCELLED); };
        e.editor_set_viewer_pixels(graph, frame)
    };
    let sample = if zoom > 0. {
        let fx = (point[0] - width * 0.5 - xof) / (pixels.width as f32 * zoom) + 0.5;
        let fy = (point[1] - height * 0.5 - yof) / (pixels.height as f32 * zoom) + 0.5;
        if (0. ..1.).contains(&fx) && (0. ..1.).contains(&fy) {
            let x = (fx * pixels.width as f32) as u32;
            let y = (fy * pixels.height as f32) as u32;
            let offset = (y as usize * pixels.width as usize + x as usize) * 4;
            Some((x, y, pixels.rgba[offset..offset + 4].try_into().unwrap()))
        } else { None }
    } else { None };
    e.editor_set_viewer_sample(space, sample);
    Ok(FINISHED)
}
