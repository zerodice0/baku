use super::*;
use std::path::Path;

pub(super) fn tool_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    space(e, t).and_then(|h| e.value(h).ok()).is_some_and(|s| {
        s.string("tree_idname") == "GeometryNodeTree" && (s.int("node_tree_sub_type") == 1 || s.int("geometry_nodes_type") == 1)
    })
}

pub(super) fn tool(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(s) = space(e, t) else { return Ok(CANCELLED); };
    let object = t.active(e).and_then(|o| e.value(o).ok());
    let object_type = match object.map(|v| v.int("type")) {
        Some(27) => 1 << 4, Some(28) => 1 << 5, Some(30) => 1 << 9, _ => 1 << 3,
    };
    let mode = match object.map(|v| v.int("mode")).unwrap_or(0) {
        n if n & 1 != 0 => 1 << 1,
        n if n & (2 | (1 << 9) | (1 << 12)) != 0 => 1 << 2,
        n if n & (1 << 8) != 0 => 1 << 10,
        _ => 1 << 7,
    };
    e.transaction(|e| {
        let group = e.create_node_group("Tool", "GeometryNodeTree")?;
        e.tree_interface_new_socket(group, "Geometry", "INPUT", "NodeSocketGeometry", "")?;
        e.tree_interface_new_socket(group, "Geometry", "OUTPUT", "NodeSocketGeometry", "")?;
        let input = make_node(e, group, "NodeGroupInput", [-340., 0.])?;
        let output = make_node(e, group, "NodeGroupOutput", [200., 0.])?;
        e.sync_group_node_sockets(input, Some(group))?;
        e.sync_group_node_sockets(output, Some(group))?;
        let from = e.collection_items(input, "outputs")?[0];
        let to = e.collection_items(output, "inputs")?[0];
        e.create_link(group, input, from, output, to)?;
        e.editor_set_node_flags(&[(input, 0), (output, 64)], 65)?;
        e.set_bool(group, "use_fake_user", true)?;
        e.editor_install_node_tool(s, group, 1 | object_type | mode)?;
        e.editor_node_path_start(s, window_region(e, t), group)?;
        Ok(FINISHED)
    })
}

fn compositor_modifier(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    let scene = t.sequencer_scene.or_else(|| t.scene(e).ok());
    let Some(scene) = scene else { return Ok(None); };
    let Some(editing) = e.ptr(scene, "sequence_editor")? else { return Ok(None); };
    let Some(strip) = e.ptr(editing, "active_strip")? else { return Ok(None); };
    e.editor_active_strip_compositor(strip)
}

pub(super) fn sequencer_modifier_poll(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

pub(super) fn duplicate_compositor_modifier(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(modifier) = compositor_modifier(e, t)? else { return Ok(CANCELLED); };
    let Some(group) = e.ptr(modifier, "node_group")? else { return Ok(CANCELLED); };
    e.transaction(|e| {
        let copy = e.copy_id(group)?;
        if let (Some(target), Some(prop)) = (t.member("button_pointer"), t.member_value("button_prop").and_then(Value::as_str)) {
            e.set_ptr(target, prop, Some(copy))?;
        } else if let Some(space) = space(e, t) {
            e.editor_node_path_start(space, window_region(e, t), copy)?;
        } else {
            e.set_ptr(modifier, "node_group", Some(copy))?;
        }
        Ok(FINISHED)
    })
}

fn import_asset(
    engine: &mut NativeEngine, path: &str, asset: &str, method: i64, mut bytes: Vec<u8>,
    max_bytes: u64, mut read: impl FnMut(&str) -> Rna<Vec<u8>>,
) -> Rna<Option<Handle>> {
    let source = ba_blend::Blend::parse_with_limit(&bytes, max_bytes.min(usize::MAX as u64) as usize)?;
    let Some(root) = source.ids("NT").find(|id| id.id_name() == asset && id.ptr("id.asset_data") != 0) else { return Ok(None); };
    let method = root.follow("id.asset_data").filter(|meta| meta.int("flag") & 1 != 0)
        .map_or(method, |meta| meta.int("preferred_import_method"));
    if method == 3 {
        return Ok(engine.load_packed_ids(&source, path, &[root.old()], |requested| {
            if requested == path { Ok(bytes.clone()) } else { read(requested) }
        })?.into_iter().next());
    }
    drop(source);
    let payload = json!({"path": path, "assets_only": true, "link": method == 0,
        "reuse_local": method == 2, "datablocks": {"node_groups": [asset]}});
    let answer = engine.library_json_with_reader("load", &payload.to_string(), |requested| {
        if requested == path && !bytes.is_empty() { Ok(std::mem::take(&mut bytes)) } else { read(requested) }
    })?;
    let answer: Value = serde_json::from_str(&answer)?;
    answer.pointer("/addresses/node_groups/0").and_then(Value::as_str)
        .map(|id| engine.library_id(id)).transpose()
}

pub(in super::super) fn resolve_asset(run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets) -> Rna<Option<Handle>> {
    if let Some(local) = t.member("asset").filter(|&h| run.engine.kind(h).ok() == Some(Kind::ShaderNodeTree)) { return Ok(Some(local)); }
    let library = operator_string(kw, "asset_library_type", "LOCAL")?;
    let identifier = operator_string(kw, "asset_library_identifier", "")?;
    let relative = operator_string(kw, "relative_asset_identifier", "")?.replace('\\', "/");
    let exploded = relative.match_indices("/NodeTree/").find_map(|(split, _)| {
        let path = &relative[..split];
        [".blend", ".blend.gz", ".ble"].iter().any(|ext| path.ends_with(ext))
            .then_some((path, &relative[split + "/NodeTree/".len()..]))
    });
    if library == "LOCAL" || library == "ALL" && exploded.is_none() {
        let name = relative.strip_prefix("NodeTree/").unwrap_or(&relative);
        return Ok(run.engine.find(Kind::ShaderNodeTree, name).ok().filter(|&h| run.engine.value(h).is_ok_and(|v| v.ptr("id.asset_data") != 0)));
    }
    if run.policy.confined() { return Err(ShimError::unsupported("node assets require a caller-authorized library")); }
    let Some((blend, asset)) = exploded else { return Ok(None); };
    let mut roots = Vec::new();
    if matches!(library, "CUSTOM" | "ALL") {
        roots.extend(run.engine.editor_asset_libraries()?.into_iter().filter_map(|(name, path, method)| {
            (identifier.is_empty() || name == identifier).then_some((path, method))
        }));
        let path = Path::new(identifier);
        if roots.is_empty() && path.is_absolute() { roots.push((path.to_path_buf(), 2)); }
    }
    if matches!(library, "ESSENTIALS" | "ALL") {
        let data = std::env::var_os("BLENDER_SYSTEM_DATAFILES").map(std::path::PathBuf::from)
            .or_else(|| std::env::var_os("BLENDER_SYSTEM_RESOURCES").map(|p| std::path::PathBuf::from(p).join("5.3/datafiles")))
            .or_else(|| std::env::current_exe().ok().and_then(|p| p.parent().map(|p| p.join("5.3/datafiles"))));
        if let Some(data) = data { roots.push((data.join("assets"), 3)); }
        roots.push((std::path::PathBuf::from("/usr/share/blender/5.3/datafiles/assets"), 3));
    }
    let jail = &run.jail;
    let limits = (run.max_array_length, run.max_heap_bytes);
    let read = |source: &str| jail.read_bytes("node asset dependency", source, 0, None, limits.0, limits.1)
        .map_err(|e| ShimError::value(e.message));
    if library=="CUSTOM"&&t.member_value("asset").and_then(|a|a.get("is_online")).and_then(Value::as_bool)==Some(true) {
        let method=roots.first().map_or(3,|(_,method)|*method);
        let (path,bytes)=super::super::read_online_asset(run,Some(&identifier),&relative)?;
        let path=path.to_str().ok_or_else(||ShimError::value("downloaded asset path is not UTF-8"))?;
        return import_asset(run.engine,path,asset,method,bytes,limits.1,read);
    }
    for (root, method) in roots {
        let path = root.join(blend);
        let Some(path) = path.to_str() else { continue; };
        let Ok(resolved) = jail.resolve("node asset", path, false) else { continue; };
        if !resolved.is_file() { continue; }
        let resolved = resolved.to_str().ok_or_else(|| ShimError::value("node asset path is not UTF-8"))?;
        if let Some(id) = import_asset(run.engine, resolved, asset, method, read(resolved)?, limits.1, read)? {
            return Ok(Some(id));
        }
    }
    if matches!(library, "ONLINE_ESSENTIALS" | "ALL") {
        let (path, bytes) = super::super::read_online_asset(run,None,&relative)?;
        let path = path.to_str().ok_or_else(|| ShimError::value("downloaded asset path is not UTF-8"))?;
        return import_asset(run.engine, path, asset, 3, bytes, limits.1, read);
    }
    Ok(None)
}

pub(super) fn color_preset(run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let name = operator_string(kw, "name", "")?;
    let remove_name = operator_bool(kw, "remove_name", false)?;
    let remove_active = operator_bool(kw, "remove_active", false)?;
    let removal = remove_name || remove_active;
    let e = &mut *run.engine;
    let name = if remove_active { e.editor_active_node_color_preset().unwrap_or("") } else { name };
    if name.trim().is_empty() { return Ok(if removal { CANCELLED } else { FINISHED }); }
    let name_len = name.floor_char_boundary(name.len().min(64));
    let name = name[..name_len].trim().chars().flat_map(char::to_lowercase).map(|c| {
        if c.is_whitespace() || " !@#$%^&*(){}:\";'[]<>,.\\/?".contains(c) { '_' } else { c }
    }).collect::<String>();
    let name = name.trim_matches('_');
    if name.is_empty() { return Ok(CANCELLED); }
    let dir = super::super::files_presets::session::scripts()?.join("presets/node_color");
    let path = dir.join(format!("{name}.py"));
    let filename = path.to_str().ok_or_else(|| ShimError::value("preset path is not UTF-8"))?;
    if removal {
        let path = run.jail.destination("remove node color preset", filename).map_err(|error| ShimError::value(error.message))?;
        match std::fs::remove_file(path) {
            Ok(()) => e.editor_set_active_node_color_preset(None),
            Err(error) if error.kind() == std::io::ErrorKind::NotFound => return Ok(CANCELLED),
            Err(error) => return Err(error.into()),
        }
        return Ok(FINISHED);
    }
    let graph = tree(e, t)?;
    let Some(node) = active(e, t, graph)? else { return Ok(CANCELLED); };
    let record = e.value(node)?;
    let [r, g, b] = record.floats::<3>("color");
    let custom = if record.int("flag") & (1 << 15) != 0 { "True" } else { "False" };
    let text = format!("import bpy\nnode = bpy.context.active_node\n\nnode.color = [{r:?}, {g:?}, {b:?}]\nnode.use_custom_color = {custom}\n");
    if run.jail.destination("write node color preset", filename).map_err(|error| ShimError::value(error.message))?.exists() {
        reports.push(format!("Cannot create preset {name:?}, as the name already exists"));
        return Ok(CANCELLED);
    }
    run.jail.write("write node color preset", filename, text.as_bytes(), &mut |_| Ok(()))
        .map_err(|error| ShimError::value(error.message))?;
    e.editor_set_active_node_color_preset(Some(name.to_owned()));
    Ok(FINISHED)
}

pub(super) fn asset_group(run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(event) = event_point(t, false)? else { return Ok(PASS_THROUGH); };
    let [x, y] = select::view_point(run.engine, t, event)?;
    let Some(group) = resolve_asset(run, kw, t)? else { return Ok(CANCELLED); };
    let graph = tree(run.engine, t)?;
    let name = run.engine.value(group)?.id_name().to_owned();
    let node = add::place_group(run.engine, graph, group, [x - 30., y + 10.], false)?;
    run.engine.editor_node_unique_name(graph, node, &name)?;
    if event_point(t, true)?.is_some() { insert::translate::<true>(run, &Map::new(), t, &mut Vec::new())?; }
    Ok(FINISHED)
}
