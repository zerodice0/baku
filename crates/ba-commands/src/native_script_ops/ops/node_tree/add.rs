use super::*;
use std::collections::HashSet;
use std::path::Path;

pub(super) fn placement(e: &NativeEngine, t: &Targets) -> [f32; 2] {
    let [x, y] = cursor(e, t);
    [x - 30., y + 10.]
}

pub(super) fn id(e: &NativeEngine, kw: &Map<String, Value>, kind: Kind) -> Rna<Option<Handle>> {
    if let Some(value) = kw.get("session_uid") {
        let uid = value.as_u64().ok_or_else(|| ShimError::value("session_uid must be an integer"))?;
        if uid != 0 { return Ok(e.id_from_session_uid(kind, uid)); }
    }
    let name = operator_string(kw, "name", "")?;
    Ok((!name.is_empty()).then(|| e.find(kind, name).ok()).flatten())
}

pub(super) fn group_type(kind: &str) -> Option<&'static str> {
    Some(match kind {
        "CompositorNodeTree" => "CompositorNodeGroup", "GeometryNodeTree" => "GeometryNodeGroup",
        "ShaderNodeTree" => "ShaderNodeGroup", "TextureNodeTree" => "TextureNodeGroup", _ => return None,
    })
}

pub(super) fn standard(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| group_type(v.string("idname")).is_some())
}

pub(super) fn image_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    space(e, t).and_then(|h| e.value(h).ok()).is_some_and(|s| {
        s.ptr("nodetree") != 0 && group_type(s.string("tree_idname")).is_some()
    })
}

pub(super) fn place_group(e: &mut NativeEngine, graph: Handle, group: Handle, location: [f32; 2], options: bool) -> Rna<Handle> {
    let ty = group_type(e.value(graph)?.string("idname")).ok_or_else(|| ShimError::value("unsupported group tree type"))?;
    if e.value(group)?.string("idname") != e.value(graph)?.string("idname") { return Err(ShimError::value("group has a different node tree type")); }
    let mut visited = HashSet::new();
    let mut stack = vec![group];
    while let Some(candidate) = stack.pop() {
        if candidate == graph { return Err(ShimError::value("node group would contain itself")); }
        if !visited.insert(candidate) { continue; }
        for node in e.nodes(candidate)? {
            if e.value(node)?.string("idname") == ty && let Some(nested) = e.ptr(node, "node_tree")? { stack.push(nested); }
        }
    }
    e.transaction(|e| {
        deselect(e, graph)?;
        let node = make_node(e, graph, ty, location)?;
        let width = e.value(group)?.int("default_group_node_width") as f32;
        if width > 0. { e.set_json(node, "width", Value::from(width))?; }
        e.set_ptr(node, "node_tree", Some(group))?;
        if !options { e.editor_set_node_flags(&[(node, 0)], 2)?; }
        e.node_tree_active_set(graph, Some(node))?;
        Ok(node)
    })
}

pub(super) fn group(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(group) = id(e, kw, Kind::ShaderNodeTree)? else { return Ok(CANCELLED); };
    let options = operator_bool(kw, "show_datablock_in_node", true)?;
    place_group(e, tree(e, t)?, group, placement(e, t), options)?;
    Ok(FINISHED)
}

pub(super) fn id_poll<const TYPE: u8>(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && tree(e, t).and_then(|h| e.value(h)).is_ok_and(|v| match TYPE {
        0 => matches!(v.string("idname"), "GeometryNodeTree" | "CompositorNodeTree"),
        1 | 2 => v.string("idname") == "GeometryNodeTree",
        _ => v.string("idname") == "CompositorNodeTree",
    })
}

pub(super) fn from_id<const TYPE: u8>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (kind, node_type, port) = match TYPE {
        0 => (Kind::Object, "GeometryNodeObjectInfo", Some("Object")),
        1 => (Kind::Collection, "GeometryNodeCollectionInfo", Some("Collection")),
        2 => (Kind::Material, "GeometryNodeInputMaterial", None),
        _ => (Kind::Mask, "CompositorNodeMask", None),
    };
    let Some(target) = id(e, kw, kind)? else { return Ok(CANCELLED); };
    let graph = tree(e, t)?;
    let at = placement(e, t);
    e.transaction(|e| {
        deselect(e, graph)?;
        let node = make_node(e, graph, node_type, at)?;
        if let Some(port) = port {
            let socket = e.find_socket(node, port)?;
            e.set_ptr(socket, "default_value", Some(target))?;
        } else {
            e.editor_set_node_datablock(node, Some(target))?;
        }
        e.node_tree_active_set(graph, Some(node))?;
        Ok(FINISHED)
    })
}

fn paths(kw: &Map<String, Value>) -> Rna<Vec<String>> {
    let dir = operator_string(kw, "directory", "")?;
    let filepath = operator_string(kw, "filepath", "")?;
    let mut paths = Vec::new();
    if let Some(files) = kw.get("files") {
        for entry in files.as_array().ok_or_else(|| ShimError::value("files expects a file-entry array"))? {
            let name = entry.get("name").and_then(Value::as_str).ok_or_else(|| ShimError::value("file entry requires name"))?;
            paths.push(Path::new(dir).join(name).to_string_lossy().into_owned());
        }
    }
    if paths.is_empty() && !filepath.is_empty() { paths.push(filepath.to_owned()); }
    Ok(paths)
}

pub(super) fn import(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(e, t)?;
    let geo = e.value(graph)?.string("idname") == "GeometryNodeTree";
    let [x, y] = placement(e, t);
    let paths = paths(kw)?;
    e.transaction(|e| {
        let mut nodes = Vec::new();
        for path in &paths {
            let ty = match Path::new(path).extension().and_then(|v| v.to_str()) {
                Some("csv") if geo => "GeometryNodeImportCSV", Some("obj") if geo => "GeometryNodeImportOBJ",
                Some("ply") if geo => "GeometryNodeImportPLY", Some("spz") if geo => "GeometryNodeImportSPZ",
                Some("stl") if geo => "GeometryNodeImportSTL", Some("vdb") if geo => "GeometryNodeImportVDB",
                Some("txt") => "GeometryNodeImportText", _ => continue,
            };
            if nodes.is_empty() { deselect(e, graph)?; }
            let node = make_node(e, graph, ty, [x, y - nodes.len() as f32 * 54.])?;
            let input = e.find_socket(node, "Path")?;
            e.set_socket_string(input, path)?;
            nodes.push(node);
        }
        let Some(&first) = nodes.first() else { return Ok(CANCELLED); };
        e.node_tree_active_set(graph, Some(first))?;
        Ok(FINISHED)
    })
}

pub(super) fn image(run: &mut Run<'_>, kw: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let graph = tree(run.engine, t)?;
    let multiview = operator_bool(kw, "use_multiview", false)?.then(|| t.scene(run.engine)).transpose()?;
    let [x, y] = if let Some(event) = event_point(t, false)? {
        let [x, y] = select::view_point(run.engine, t, event)?;
        [x - 30., y + 10.]
    } else { placement(run.engine, t) };
    let world = space(run.engine, t).is_some_and(|h| run.engine.value(h).is_ok_and(|v| v.int("shaderfrom") == 1));
    let ty = match run.engine.value(graph)?.string("idname") {
        "ShaderNodeTree" => if world { "ShaderNodeTexEnvironment" } else { "ShaderNodeTexImage" },
        "TextureNodeTree" => "TextureNodeImage", "CompositorNodeTree" => "CompositorNodeImage",
        "GeometryNodeTree" => "GeometryNodeImageTexture", _ => return Ok(CANCELLED),
    };
    let files = paths(kw)?;
    let mut images = Vec::new();
    if files.is_empty() {
        if let Some(image) = id(run.engine, kw, Kind::Image)? { images.push(image); }
    } else {
        if run.policy.confined() { return Err(ShimError::unsupported("image loading requires a caller-authorized script")); }
        let relative = operator_bool(kw, "relative_path", true)?;
        for path in &files {
            match load_image(run, path, relative, multiview) {
                Ok(image) if multiview.is_none() || !images.contains(&image) => images.push(image),
                Ok(_) => {}
                Err(error) => reports.push(format!("Could not load {path}: {error}")),
            }
        }
    }
    if images.is_empty() { return Ok(CANCELLED); }
    let e = &mut *run.engine;
    deselect(e, graph)?;
    let mut y = y;
    let mut first = None;
    for image in images {
        let node = make_node(e, graph, ty, [x, y])?;
        if ty == "GeometryNodeImageTexture" {
            e.set_ptr(e.find_socket(node, "Image")?, "default_value", Some(image))?;
        } else {
            e.editor_set_node_datablock(node, Some(image))?;
        }
        y = select::rect(e, node)?[2] - 20.;
        if first.is_none() { first = Some(node); }
    }
    e.node_tree_active_set(graph, first)?;
    Ok(FINISHED)
}

fn load_image(run: &mut Run<'_>, path: &str, relative: bool, multiview: Option<Handle>) -> Rna<Handle> {
    let blend = run.engine.file_path();
    let expanded = crate::expand_path(path, &blend).map_err(|err| ShimError::value(err.message))?;
    let resolved = run.jail.resolve("image", &expanded, false).map_err(ShimError::value)?;
    let filename = resolved.to_str().ok_or_else(|| ShimError::value("image path is not UTF-8"))?;
    let stored = if relative && !blend.is_empty() {
        Path::new(&blend).parent().and_then(|p| resolved.strip_prefix(p).ok())
            .map(|rel| format!("//{}", rel.display())).unwrap_or_else(|| filename.to_owned())
    } else { filename.to_owned() };
    for image in run.engine.items(Kind::Image) {
        let data = run.engine.value(image)?;
        let is_multiview = data.int("flag") & (1 << 14) != 0;
        if multiview.is_some() != is_multiview { continue; }
        let raw = run.engine.image_filepath(image)?;
        if raw == stored || raw == filename || is_multiview && data.list("views").any(|v| v.string("filepath") == stored || v.string("filepath") == filename) {
            return Ok(image);
        }
    }
    let views = multiview.map(|scene| -> Rna<_> {
        let scene = run.engine.value(scene)?;
        let format = scene.int("r.im_format.views_format");
        let stereo = ["r.im_format.stereo3d_format.flag", "r.im_format.stereo3d_format.display_mode",
            "r.im_format.stereo3d_format.anaglyph_type", "r.im_format.stereo3d_format.interlace_type"].map(|field| scene.int(field));
        let mut views = Vec::new();
        if format == 1 {
            views.extend(["left", "right"].map(|view| (view.to_owned(), stored.clone())));
        } else {
            let active = scene.list("r.views").filter(|view| {
                view.int("viewflag") & 1 == 0 && (scene.int("r.views_format") != 0 || matches!(view.string("name"), "left" | "right"))
            }).collect::<Vec<_>>();
            let stem = resolved.file_stem().and_then(|s| s.to_str()).unwrap_or("");
            let extension = resolved.extension().and_then(|s| s.to_str()).unwrap_or("");
            if let Some(prefix) = active.iter().find_map(|view| {
                let suffix = view.string("suffix");
                (!suffix.is_empty()).then(|| stem.strip_suffix(suffix)).flatten()
            }).filter(|prefix| !prefix.is_empty()) {
                for view in active {
                    let mut candidate = resolved.with_file_name(format!("{}{}", prefix, view.string("suffix")));
                    if !extension.is_empty() { candidate.set_extension(extension); }
                    let Some(path) = candidate.to_str() else { continue; };
                    let Ok(authorized) = run.jail.resolve("image view", path, false) else { continue; };
                    if !authorized.is_file() { continue; }
                    let path = if relative && !blend.is_empty() {
                        Path::new(&blend).parent().and_then(|p| candidate.strip_prefix(p).ok())
                            .map_or_else(|| path.to_owned(), |p| format!("//{}", p.display()))
                    } else { path.to_owned() };
                    views.push((view.string("name").to_owned(), path));
                }
                views.sort_by_key(|(name, _)| match name.as_str() { "left" => 0, "right" => 1, _ => 2 });
                if views.len() < 2 { views.clear(); }
            }
        }
        Ok((format, stereo, views))
    }).transpose()?;
    use crate::native_script_ops::rna::apidata::{is_movie, movie_info};
    let movie = is_movie(&resolved);
    let (size, pixels) = if movie {
        (movie_info(&resolved)?.size, None)
    } else {
        let bytes = run.jail.read_bytes("image", filename, 0, None, run.max_array_length, run.max_heap_bytes)
            .map_err(|err| ShimError::value(err.message))?;
        let pixels = ba_core::dom::media::decode_bounded_image_pixels(&bytes)?;
        ([pixels.width, pixels.height], Some(pixels))
    };
    let name = resolved.file_name().and_then(|n| n.to_str()).unwrap_or("Image");
    let image = run.engine.transaction(|e| {
        let image = e.create(Kind::Image, name)?;
        e.set_image_external_meta(image, &stored, size[0], size[1])?;
        if movie { e.apidata_image_movie_meta(image)?; }
        if let Some((format, stereo, views)) = &views { e.editor_image_set_views(image, *format, *stereo, views)?; }
        Ok(image)
    })?;
    if let Some(pixels) = pixels {
        run.engine.apidata_remember_pixels(image, 0, Some(resolved.clone()), pixels);
    }
    run.commands.media_imported(run.engine, Some(&resolved));
    Ok(image)
}

fn visible_inputs(e: &NativeEngine, graph: Handle, all_panels: bool) -> Rna<HashSet<String>> {
    let mut sockets = HashSet::new();
    for item in e.geometry_interface_items(graph)? {
        let v = e.value(item)?;
        if v.ty() != "bNodeTreeInterfaceSocket" || v.int("flag") & 1 == 0 { continue; }
        let mut selected = v.int("flag") & (1 << 11) != 0;
        let mut parent = e.geometry_interface_parent(item)?;
        while !selected && let Some(panel) = parent {
            let p = e.value(panel)?;
            let toggle = p.pointers("items_array").next().and_then(|old| p.get(old)).is_some_and(|s| s.int("flag") & 256 != 0);
            selected = p.int("flag") & 16 != 0 && (all_panels || !toggle);
            parent = e.geometry_interface_parent(panel)?;
        }
        if selected { sockets.insert(v.string("identifier").to_owned()); }
    }
    Ok(sockets)
}

pub(super) fn group_input_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable(e, t, mode) && tree(e, t).and_then(|graph| visible_inputs(e, graph, false)).is_ok_and(|v| !v.is_empty())
}

pub(super) fn group_input(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let tree = tree(e, t)?;
    let only = operator_bool(kw, "only_selected_sockets", true)?;
    let all = operator_bool(kw, "all_panel_contents", false)?;
    let shown = if only { Some(visible_inputs(e, tree, all)?) } else { None };
    let at = placement(e, t);
    e.transaction(|e| {
        deselect(e, tree)?;
        let node = make_node(e, tree, "NodeGroupInput", at)?;
        e.sync_group_node_sockets(node, Some(tree))?;
        if let Some(shown) = shown {
            for socket in e.collection_items(node, "outputs")? {
                if !shown.contains(e.value(socket)?.string("identifier")) { e.set_bool(socket, "hide", true)?; }
            }
        }
        e.node_tree_active_set(tree, Some(node))?;
        Ok(FINISHED)
    })
}
