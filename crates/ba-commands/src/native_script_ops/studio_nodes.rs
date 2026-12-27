//! Native reader for the node editor's packed draw data.

use super::rna;
use ba_core::dom::{Handle, Kind, NativeEngine, RnaRef, RnaValue};
use ba_ui_rpc::bku2::studio::{
    self, DocHeader, LinkRow, NodeData, OptionRow, PanelRow, Snapshot, SocketRow, Value as PValue,
    WireStyle, Zone,
};
use serde_json::Value as Json;
use std::collections::{HashMap, HashSet};

const SOCKET_TYPES: &[(&str, i64)] = &[
    ("CUSTOM", -1), ("VALUE", 0), ("VECTOR", 1), ("RGBA", 2), ("SHADER", 3),
    ("BOOLEAN", 4), ("INT", 6), ("STRING", 7), ("OBJECT", 8), ("IMAGE", 9),
    ("GEOMETRY", 10), ("COLLECTION", 11), ("TEXTURE", 12), ("MATERIAL", 13),
    ("ROTATION", 14), ("MENU", 15), ("MATRIX", 16), ("BUNDLE", 17), ("CLOSURE", 18),
    ("FONT", 19), ("SCENE", 20), ("TEXT", 21), ("MASK", 22), ("SOUND", 23),
    ("INT_VECTOR", 24),
];
const SOCKET_SHAPES: &[&str] = &[
    "CIRCLE", "SQUARE", "DIAMOND", "CIRCLE_DOT", "SQUARE_DOT", "DIAMOND_DOT", "LINE",
    "VOLUME_GRID", "LIST",
];

fn socket_type_name(code: i64) -> String {
    SOCKET_TYPES.iter().find(|(_, v)| *v == code).map_or("CUSTOM", |(n, _)| n).to_owned()
}

fn json(engine: &NativeEngine, h: Handle, key: &str) -> Json {
    engine.get_json(h, key).unwrap_or(Json::Null)
}

fn json_str(engine: &NativeEngine, h: Handle, key: &str) -> String {
    json(engine, h, key).as_str().unwrap_or("").to_owned()
}

fn json_bool(engine: &NativeEngine, h: Handle, key: &str) -> bool {
    json(engine, h, key).as_bool().unwrap_or(false)
}

fn ptr(engine: &NativeEngine, h: Handle, key: &str) -> Option<Handle> {
    engine.ptr(h, key).ok().flatten()
}

fn type_metadata(ty: &str) -> Option<&'static Json> {
    rna::apidata::rna_type_metadata(ty)
}

fn chain_property(ty: &str, key: &str) -> Option<&'static Json> {
    let mut current = Some(ty.to_owned());
    while let Some(name) = current {
        let meta = type_metadata(&name)?;
        if let Some(prop) = meta.get("properties").and_then(|p| p.get(key)) {
            return Some(prop);
        }
        current = meta.get("base").and_then(Json::as_str).map(str::to_owned);
    }
    None
}

fn enum_pairs(prop: &Json) -> Vec<(String, String)> {
    let Some(items) = prop.get("enum_items").and_then(Json::as_object) else {
        return Vec::new();
    };
    items.iter().map(|(id, item)| {
        (id.clone(), item.get("name").and_then(Json::as_str).unwrap_or(id).to_owned())
    }).collect()
}

fn node_info_label(idname: &str) -> Option<&'static str> {
    rna::apidata::node_metadata(idname).and_then(|m| m.get("bl_label")).and_then(Json::as_str)
}

fn vec_value(v: &Json) -> PValue {
    match v {
        Json::Number(n) => n.as_f64().map_or(PValue::Null, PValue::Number),
        Json::Bool(b) => PValue::Bool(*b),
        Json::String(s) => PValue::Text(s.clone()),
        Json::Array(rows) => {
            let mut out = Vec::with_capacity(rows.len());
            for row in rows {
                let Some(n) = row.as_f64() else { return PValue::Null };
                out.push(n);
            }
            PValue::Array(out)
        }
        _ => PValue::Null,
    }
}

fn socket_value(engine: &NativeEngine, h: Handle) -> PValue {
    match engine.get_json(h, "default_value") {
        Ok(v) => vec_value(&v),
        Err(_) => PValue::Null,
    }
}

struct Context {
    window: Option<Handle>,
    screen: Handle,
    area: Handle,
    space: Handle,
    scene: Handle,
    object: Option<Handle>,
    data: Option<Handle>,
    pin_id: Option<Handle>,
    tree: Option<Handle>,
}

/// The tree the editor shows, following the same context the editor's scripts use.
fn resolve_tree(
    engine: &NativeEngine, space: Handle, scene: Handle, layer: Option<Handle>, object: Option<Handle>,
) -> Option<Handle> {
    if let Some(t) = ptr(engine, space, "edit_tree") {
        return Some(t);
    }
    let own = ptr(engine, space, "node_tree");
    if own.is_some() && json_bool(engine, space, "pin") {
        return own;
    }
    let tree_of = |owner: Option<Handle>| owner.and_then(|h| ptr(engine, h, "node_tree"));
    let sub_type = || json_str(engine, space, "node_tree_sub_type");
    match json_str(engine, space, "tree_type").as_str() {
        "CompositorNodeTree" if sub_type() == "SCENE" => ptr(engine, scene, "compositing_node_group"),
        "GeometryNodeTree" if sub_type() == "MODIFIER" => {
            let modifiers = engine.collection_items(object?, "modifiers").ok()?;
            let nodes = |m: &Handle| json_str(engine, *m, "type") == "NODES";
            let active = modifiers.iter().copied().find(|m| nodes(m) && json_bool(engine, *m, "is_active"));
            active.or_else(|| modifiers.iter().copied().find(nodes)).and_then(|m| ptr(engine, m, "node_group"))
        }
        "ShaderNodeTree" => match json_str(engine, space, "shader_type").as_str() {
            "WORLD" => tree_of(ptr(engine, scene, "world")),
            "LINESTYLE" => tree_of(line_style(engine, layer)),
            _ if object.is_some_and(|o| json_str(engine, o, "type") == "LIGHT") => tree_of(ptr(engine, object?, "data")),
            _ => tree_of(active_material(engine, object?)),
        },
        "TextureNodeTree" => {
            let texture = if json_str(engine, space, "texture_type") == "LINESTYLE" {
                line_style(engine, layer).and_then(|l| ptr(engine, l, "active_texture"))
            } else {
                let sculpt = object.is_some_and(|o| json_str(engine, o, "mode") == "SCULPT");
                ptr(engine, scene, "tool_settings")
                    .and_then(|t| ptr(engine, t, if sculpt { "sculpt" } else { "image_paint" }))
                    .and_then(|paint| ptr(engine, paint, "brush"))
                    .and_then(|brush| ptr(engine, brush, "texture"))
            };
            tree_of(texture).or(own)
        }
        _ => own,
    }
}

/// The window's scene and view layer, which differ from the main window's in a second one.
fn window_layer(engine: &NativeEngine, window: Option<Handle>) -> Result<(Handle, Option<Handle>), String> {
    let scene = window.and_then(|w| ptr(engine, w, "scene"));
    let Some(scene) = scene else {
        return Ok((engine.active_scene().map_err(|e| e.message)?, engine.view_layer().ok()));
    };
    let layers = engine.collection_items(scene, "view_layers").map_err(|e| e.message)?;
    let name = window.and_then(|w| engine.value(w).ok()).map(|w| w.string("view_layer_name").to_owned());
    let named = layers.iter().copied()
        .find(|&l| engine.value(l).is_ok_and(|v| Some(v.string("name")) == name.as_deref()));
    Ok((scene, named.or_else(|| layers.first().copied())))
}

fn line_style(engine: &NativeEngine, layer: Option<Handle>) -> Option<Handle> {
    let layer = layer?;
    let index = json(engine, layer, "freestyle_settings.linesets.active_index").as_i64()?;
    let fs = ptr(engine, layer, "freestyle_settings")?;
    let linesets = engine.collection_items(fs, "linesets").ok()?;
    let set = *linesets.get(usize::try_from(index).ok()?)?;
    ptr(engine, set, "linestyle")
}

fn active_material(engine: &NativeEngine, object: Handle) -> Option<Handle> {
    let slots = engine.material_slots(object).ok()?;
    if slots.is_empty() {
        return None;
    }
    let index = json(engine, object, "active_material_index").as_f64().unwrap_or(0.) as isize;
    let at = index.clamp(0, slots.len() as isize - 1) as usize;
    slots.get(at).copied().flatten()
}

fn context(engine: &mut NativeEngine, window: Option<u64>, area: usize) -> Result<Context, String> {
    let window_handle = match window {
        Some(token) => Some(engine.screen_window_from_token(token).ok_or("The editor window was closed")?),
        None => engine.screen_window(),
    };
    let screen = engine.screen_active(window_handle).ok_or("The editor window has no screen")?;
    let areas = engine.collection_items(screen, "areas").map_err(|e| e.message)?;
    let area_handle = *areas.get(area).ok_or("Editor area is not available")?;
    let spaces = match RnaRef::Record(area_handle).get(engine, "spaces").map_err(|e| e.message)? {
        RnaValue::Ref(r) => r.items(engine).map_err(|e| e.message)?,
        _ => return Err("The area has no spaces".into()),
    };
    let space = *spaces.first().ok_or("The area has no space")?;
    let (scene, layer) = window_layer(engine, window_handle)?;
    let object = layer.and_then(|l| engine.view_layer_active_object(l).ok().flatten());
    let data = object.and_then(|o| ptr(engine, o, "data"));
    let pin_id = ptr(engine, space, "id");
    let tree = resolve_tree(engine, space, scene, layer, object);
    Ok(Context { window: window_handle, screen, area: area_handle, space, scene, object, data, pin_id, tree })
}

fn group_ids(engine: &NativeEngine) -> Vec<(u64, String)> {
    let Ok(RnaValue::Ref(ids)) = RnaRef::Data.get(engine, "node_groups") else { return Vec::new() };
    let mut out = Vec::new();
    for h in ids.items(engine).unwrap_or_default() {
        if let Ok(v) = engine.value(h) {
            out.push((h.old(), format!("{}\u{1}{}", v.string("idname"), v.id_name())));
        }
    }
    out
}

fn image_names(engine: &NativeEngine) -> Vec<String> {
    let Ok(RnaValue::Ref(ids)) = RnaRef::Data.get(engine, "images") else { return Vec::new() };
    let mut out = Vec::new();
    for h in ids.items(engine).unwrap_or_default() {
        if let Ok(v) = engine.value(h) {
            out.push(v.id_name().to_owned());
        }
    }
    out
}

fn panel_states(engine: &NativeEngine, node: Handle) -> HashMap<i64, bool> {
    let mut out = HashMap::new();
    let items = match RnaRef::Record(node).get(engine, "panel_states") {
        Ok(RnaValue::Ref(r)) => r.items(engine).unwrap_or_default(),
        _ => return out,
    };
    for state in items {
        if let Ok(v) = engine.value(state) {
            let id = v.int("identifier");
            let collapsed = v.int("flag") & 1 != 0;
            out.insert(id, collapsed);
        }
    }
    out
}

fn interface_panels(engine: &NativeEngine, group: Handle, states: &HashMap<i64, bool>) -> Option<Vec<PanelRow>> {
    let items = engine.geometry_interface_items(group).ok()?;
    let mut parent_old: HashMap<u64, Option<u64>> = HashMap::new();
    let mut uid_of: HashMap<u64, i64> = HashMap::new();
    let mut sockets_by_parent: HashMap<u64, Vec<String>> = HashMap::new();
    for &item in &items {
        let parent = engine.geometry_interface_parent(item).ok().flatten().map(Handle::old);
        parent_old.insert(item.old(), parent);
        let Ok(v) = engine.value(item) else { continue };
        if v.ty() == "bNodeTreeInterfacePanel" {
            uid_of.insert(item.old(), v.int("identifier") as i64);
        } else if v.ty() == "bNodeTreeInterfaceSocket" {
            uid_of.insert(item.old(), v.int("persistent_uid") as i64);
            if json_str(engine, item, "in_out") == "INPUT"
                && let Some(Some(parent)) = parent_old.get(&item.old())
            {
                sockets_by_parent.entry(*parent).or_default().push(v.string("identifier").to_owned());
            }
        }
    }
    let mut rows = Vec::new();
    for &item in &items {
        let Ok(v) = engine.value(item) else { continue };
        if v.ty() != "bNodeTreeInterfacePanel" { continue; }
        let uid = v.int("identifier") as i64;
        let parent = parent_old.get(&item.old()).copied().flatten()
            .and_then(|p| uid_of.get(&p).copied());
        let default_closed = v.int("flag") & 1 != 0;
        let sockets = sockets_by_parent.get(&item.old()).cloned().unwrap_or_default();
        rows.push(PanelRow {
            id: uid,
            parent,
            title: v.string("name").to_owned(),
            closed: default_closed,
            sockets,
            collapsed: states.get(&uid).copied().unwrap_or(default_closed),
        });
    }
    if rows.is_empty() { None } else { Some(rows) }
}

const PRINCIPLED_PANELS: &[(i64, &str, &[&str])] = &[
    (9, "Diffuse", &["Diffuse Roughness"]),
    (11, "Subsurface", &["Subsurface Weight", "Subsurface Radius", "Subsurface Scale", "Subsurface IOR", "Subsurface Anisotropy"]),
    (18, "Specular", &["Specular IOR Level", "Specular Tint", "Anisotropic", "Anisotropic Rotation", "Tangent"]),
    (25, "Transmission", &["Transmission Weight", "Transmission Dispersion Scale", "Transmission Dispersion Abbe Number"]),
    (29, "Coat", &["Coat Weight", "Coat Roughness", "Coat IOR", "Coat Tint", "Coat Normal"]),
    (35, "Sheen", &["Sheen Weight", "Sheen Roughness", "Sheen Tint"]),
    (39, "Emission", &["Emission Color", "Emission Strength"]),
    (42, "Thin Film", &["Thin Film Thickness", "Thin Film IOR"]),
];

fn panels(engine: &NativeEngine, node: Handle, idname: &str, group: Option<Handle>) -> Option<Vec<PanelRow>> {
    if group.is_none() && idname != "ShaderNodeBsdfPrincipled" {
        return None;
    }
    let states = panel_states(engine, node);
    if let Some(group) = group {
        return interface_panels(engine, group, &states);
    }
    Some(PRINCIPLED_PANELS.iter().map(|&(id, title, sockets)| PanelRow {
        id,
        parent: None,
        title: title.to_owned(),
        closed: true,
        sockets: sockets.iter().map(|s| (*s).to_owned()).collect(),
        collapsed: states.get(&id).copied().unwrap_or(true),
    }).collect())
}

fn socket_meta_choices(idname: &str) -> Vec<(String, String)> {
    chain_property(idname, "default_value").map(enum_pairs).unwrap_or_default()
}

struct SocketOpts<'a> {
    linked: &'a HashSet<u64>,
    /// Output sockets show a value only on value nodes; inputs show theirs when unlinked.
    output_value: Option<bool>,
    transform_mode: Option<bool>,
    transform_menu: bool,
}

fn read_socket(engine: &NativeEngine, handle: Handle, opts: &SocketOpts<'_>) -> SocketRow {
    let Ok(v) = engine.value(handle) else {
        return SocketRow {
            identifier: String::new(), name: String::new(), kind: String::new(), hidden: true, multi: false,
            value: PValue::Null, display_shape: String::new(), direction: false, factor: false, choices: None,
            transform_menu: false,
        };
    };
    let identifier = v.string("identifier").to_owned();
    let idname = v.string("idname").to_owned();
    let name = v.string("name").to_owned();
    let kind = socket_type_name(v.int("type"));
    let flag = v.int("flag");
    let unavailable = flag & (1 << 3) != 0;
    let hidden_base = (flag & 2 != 0) || unavailable;
    let transform_hidden = match opts.transform_mode {
        Some(mode) => {
            if identifier == "Transform" {
                Some(!mode)
            } else if mode && matches!(identifier.as_str(), "Translation" | "Rotation" | "Scale") {
                Some(true)
            } else {
                None
            }
        }
        None => None,
    };
    let hide = hidden_base || transform_hidden.unwrap_or(false);
    let hide_value = flag & (1 << 7) != 0;
    let value_ok = opts.output_value.unwrap_or_else(|| !hide_value && !opts.linked.contains(&handle.old()));
    let value = if !hide && value_ok { socket_value(engine, handle) } else { PValue::Null };
    let plain = !matches!(value, PValue::Null);
    let mut choices = if kind == "MENU" && plain {
        Some(socket_meta_choices(&idname))
    } else {
        None
    };
    if opts.transform_menu && choices.as_ref().is_some_and(Vec::is_empty) {
        choices = Some(vec![
            ("COMPONENTS".to_owned(), "Components".to_owned()),
            ("MATRIX".to_owned(), "Matrix".to_owned()),
        ]);
    }
    let display_shape = {
        let code = v.int("display_shape");
        SOCKET_SHAPES.get(code.clamp(0, SOCKET_SHAPES.len() as i64 - 1) as usize)
            .copied().unwrap_or("CIRCLE").to_owned()
    };
    SocketRow {
        identifier,
        name,
        kind,
        hidden: hide,
        multi: flag & (1 << 11) != 0,
        value,
        display_shape,
        direction: idname.contains("Direction"),
        factor: idname.ends_with("Factor"),
        choices,
        transform_menu: opts.transform_menu,
    }
}

fn draw_option_keys(engine: &NativeEngine, node: Handle, idname: &str) -> Option<Vec<String>> {
    let string = |key: &str| json_str(engine, node, key);
    let flag = |key: &str| json_bool(engine, node, key);
    let presence = |key: &str| ptr(engine, node, key);
    let keys: Vec<&str> = match idname {
        "ShaderNodeOutputMaterial" | "ShaderNodeOutputWorld" | "ShaderNodeOutputLight" => vec!["target"],
        "ShaderNodeMath" | "CompositorNodeMath" | "TextureNodeMath" => vec!["operation", "use_clamp"],
        "ShaderNodeVectorMath" => vec!["operation"],
        "ShaderNodeMix" => {
            let mut keys = vec!["data_type"];
            let data_type = string("data_type");
            if data_type == "VECTOR" { keys.push("factor_mode"); }
            if data_type == "RGBA" { keys.extend(["blend_type", "clamp_result"]); }
            keys.push("clamp_factor");
            keys
        }
        "ShaderNodeOutputLineStyle" | "ShaderNodeMixRGB" | "CompositorNodeMixRGB" | "TextureNodeMixRGB" => {
            vec!["blend_type", "use_clamp"]
        }
        "ShaderNodeSeparateColor" | "ShaderNodeCombineColor" | "CompositorNodeSeparateColor" | "CompositorNodeCombineColor" => {
            vec!["mode"]
        }
        "ShaderNodeTexNoise" => {
            let mut keys = vec!["noise_dimensions", "noise_type"];
            if string("noise_type") == "FBM" { keys.push("normalize"); }
            keys
        }
        "ShaderNodeTexImage" => {
            let mut keys = vec!["image", "interpolation", "projection"];
            if string("projection") == "BOX" { keys.push("projection_blend"); }
            keys.push("extension");
            keys
        }
        "ShaderNodeTexEnvironment" => vec!["image", "interpolation", "projection"],
        "ShaderNodeUVAlongStroke" => vec!["use_tips"],
        "TextureNodeOutput" => vec!["filepath"],
        "ShaderNodeTexSky" => {
            let sky = string("sky_type");
            let mut keys = vec!["sky_type"];
            if matches!(sky.as_str(), "PREETHAM" | "HOSEK_WILKIE") {
                keys.extend(["sun_direction", "turbidity"]);
                if sky == "HOSEK_WILKIE" { keys.push("ground_albedo"); }
            } else {
                keys.push("sun_disc");
                if flag("sun_disc") { keys.extend(["sun_size", "sun_intensity"]); }
                keys.extend(["sun_elevation", "sun_rotation", "altitude", "air_density", "aerosol_density", "ozone_density"]);
            }
            keys
        }
        "CompositorNodeImage" => {
            let mut keys = vec!["image"];
            if let Some(image) = presence("image") {
                keys.push("image.source");
                let source = json_str(engine, image, "source");
                if matches!(source.as_str(), "SEQUENCE" | "MOVIE") {
                    keys.extend(["frame_duration", "frame_start", "frame_offset", "use_cyclic", "use_auto_refresh"]);
                }
                if flag("has_layers") { keys.push("layer"); }
                keys.push("image.colorspace_settings.name");
                if source != "GENERATED" { keys.push("image.alpha_mode"); }
            }
            keys
        }
        "TextureNodeImage" => vec!["image"],
        _ => return None,
    };
    Some(keys.into_iter().map(str::to_owned).collect())
}

fn draw_options(engine: &NativeEngine, node: Handle, idname: &str) -> Option<Vec<OptionRow>> {
    let keys = draw_option_keys(engine, node, idname)?;
    let images = image_names(engine);
    let mut rows = Vec::new();
    for key in keys {
        let parts: Vec<&str> = key.split('.').collect();
        let Some(field) = parts.last().copied() else { continue };
        let mut owner = node;
        let mut owner_type = idname.to_owned();
        let mut resolved = true;
        let mut group = String::new();
        for part in &parts[..parts.len() - 1] {
            let Some(prop) = chain_property(&owner_type, part) else { resolved = false; break };
            match ptr(engine, owner, part) {
                Some(next) => owner = next,
                // Settings groups are embedded in their owner and read by dotted path.
                None => { group.push_str(part); group.push('.'); }
            }
            let next_type = prop.get("fixed_type").and_then(Json::as_str)
                .or_else(|| prop.get("srna").and_then(Json::as_str));
            let Some(next_type) = next_type else { resolved = false; break };
            owner_type = next_type.to_owned();
        }
        if !resolved { continue; }
        let Some(prop) = chain_property(&owner_type, field) else { continue };
        let prop_name = prop.get("name").and_then(Json::as_str).unwrap_or(field);
        if key == "image" {
            let value = ptr(engine, owner, "image")
                .and_then(|h| engine.value(h).ok().map(|v| v.id_name().to_owned()))
                .unwrap_or_default();
            rows.push(OptionRow {
                key: key.clone(),
                label: prop_name.to_owned(),
                value: PValue::Text(value),
                choices: images.iter().map(|n| (n.clone(), n.clone())).collect(),
                image: true,
                subtype: prop.get("subtype").and_then(Json::as_str).map(str::to_owned),
            });
            continue;
        }
        let label = if key == "image.colorspace_settings.name" { "Color Space" } else { prop_name };
        let value = engine.get_json(owner, &format!("{group}{field}")).map(|v| vec_value(&v)).unwrap_or(PValue::Null);
        rows.push(OptionRow {
            key: key.clone(),
            label: label.to_owned(),
            value,
            choices: enum_pairs(prop),
            image: false,
            subtype: prop.get("subtype").and_then(Json::as_str).map(str::to_owned),
        });
    }
    Some(rows)
}

fn node_title(engine: &NativeEngine, node: Handle, idname: &str, name: &str, label: &str, group_name: Option<&str>) -> String {
    if !label.is_empty() { return label.to_owned(); }
    if let Some(group) = group_name && !group.is_empty() { return group.to_owned(); }
    if idname == "CompositorNodeImage"
        && let Some(image) = ptr(engine, node, "image")
        && let Ok(v) = engine.value(image)
    {
        return v.id_name().to_owned();
    }
    if idname == "NodeGroupInput" { return "Group Input".into(); }
    if idname == "NodeGroupOutput" { return "Group Output".into(); }
    if let Ok(op) = engine.get_json(node, "operation") {
        if let Some(op) = op.as_str() {
            if let Some(prop) = chain_property(idname, "operation") {
                for (identifier, title) in enum_pairs(prop) {
                    if identifier == op { return title; }
                }
            }
        }
    }
    if let Some(title) = node_info_label(idname) { return title.to_owned(); }
    name.to_owned()
}

pub fn node_snapshot(engine: &mut NativeEngine, window: Option<u64>, area: usize) -> Result<Snapshot, String> {
    let ctx = context(engine, window, area)?;
    let view = engine.screen_node_view_bounds(ctx.space, None, None).ok();
    let e: &NativeEngine = engine;
    let tree = ctx.tree;
    let tree_value = tree.and_then(|t| e.value(t).ok());
    let tree_name = tree_value.map(|v| v.id_name().to_owned()).unwrap_or_default();
    let tree_idname = tree_value.map(|v| v.string("idname").to_owned()).unwrap_or_default();
    let tree_kind = {
        let space_kind = json_str(e, ctx.space, "tree_type");
        if space_kind.is_empty() { tree_idname.clone() } else { space_kind }
    };
    let readonly = tree_value.is_some_and(|v| v.ptr("id.lib") != 0);
    let mut path = Vec::new();
    if let Ok(RnaValue::Ref(children)) = RnaRef::Record(ctx.space).get(e, "path")
        && let Ok(items) = children.items(e)
    {
        for p in items {
            if e.value(p).is_ok() {
                path.push((
                    ptr(e, p, "node_tree").and_then(|t| e.value(t).ok()).map(|t| t.id_name().to_owned())
                        .unwrap_or_default(),
                    json_str(e, p, "name"),
                ));
            }
        }
    }
    let overlay_show_path = json_bool(e, ctx.space, "show_context_path");
    let overlays = json_bool(e, ctx.space, "show_overlays");
    let timing = json_bool(e, ctx.space, "show_timing");
    let wires = json_bool(e, ctx.space, "show_wire_color");
    let owner_names = [
        ctx.object.map(|o| e.value(o).map(|v| v.id_name().to_owned()).unwrap_or_default()).unwrap_or_default(),
        ctx.data.map(|d| e.value(d).map(|v| v.id_name().to_owned()).unwrap_or_default()).unwrap_or_default(),
        ctx.pin_id.map(|p| e.value(p).map(|v| v.id_name().to_owned()).unwrap_or_default()).unwrap_or_default(),
    ];
    let engine_name = json_str(e, ctx.scene, "render.engine");
    let light = ctx.object.is_some_and(|o| json_str(e, o, "type") == "LIGHT")
        || ptr(e, ctx.space, "id_from").is_some_and(|id| e.kind(id).ok() == Some(Kind::Light));
    let tool = e.screen_workspace(ctx.window)
        .and_then(|ws| e.screen_workspace_tool(ws, 16, 0, false).ok().flatten().map(str::to_owned))
        .unwrap_or_else(|| "builtin.select_box".to_owned());
    let groups_all = group_ids(e);
    let group = tree.is_some_and(|t| {
        let td = e.value(t).ok();
        let name = td.map(|v| v.id_name().to_owned()).unwrap_or_default();
        groups_all.iter().any(|(old, text)| {
            let mut split = text.splitn(2, '\u{1}');
            let _idname = split.next().unwrap_or("");
            let gname = split.next().unwrap_or("");
            *old == t.old() && gname == name
        })
    });
    let groups: Vec<String> = groups_all.iter().filter_map(|(_, text)| {
        let (idname, name) = text.split_once('\u{1}')?;
        (idname == tree_kind && name != tree_name && !name.starts_with('.')).then(|| name.to_owned())
    }).collect();
    let zones = tree.map(|t| e.editor_node_zones(t).ok()).flatten().map(parse_zones).unwrap_or_default();
    let wire_style = tree.map(|t| e.editor_node_wire_styles(t).ok()).flatten().map(parse_wire_style)
        .unwrap_or(WireStyle { curving: 4.0, dash: 0.5, links: Vec::new() });

    let node_handles = tree.and_then(|t| e.collection_items(t, "nodes").ok()).unwrap_or_default();
    let node_index: HashMap<u64, u32> = node_handles.iter().enumerate().map(|(i, h)| (h.old(), i as u32)).collect();
    let active = tree.and_then(|t| e.node_tree_active_get(t).ok().flatten())
        .and_then(|h| node_index.get(&h.old()).copied());

    // Links first, to know which input sockets are linked.
    let mut links_raw = Vec::new();
    let mut linked = HashSet::new();
    if let Some(tree) = tree
        && let Ok(tv) = e.value(tree)
    {
        for link in tv.list("links") {
            let flag = link.int("flag");
            let from_node_old = link.ptr("fromnode");
            let to_node_old = link.ptr("tonode");
            let from_sock = link.follow("fromsock");
            let to_sock = link.follow("tosock");
            let from_source_sock = from_sock.map(|s| s.old());
            let from = from_sock.map(|s| s.string("identifier").to_owned()).unwrap_or_default();
            let to = to_sock.map(|s| s.string("identifier").to_owned()).unwrap_or_default();
            if let Some(s) = to_sock {
                linked.insert(s.old());
            }
            let from_idx = node_index.get(&from_node_old).copied().unwrap_or(u32::MAX);
            let to_idx = node_index.get(&to_node_old).copied().unwrap_or(u32::MAX);
            let hidden = from_sock.is_some_and(|s| {
                let sf = s.int("flag");
                sf & (2 | (1 << 3)) != 0
            }) || to_sock.is_some_and(|s| {
                let sf = s.int("flag");
                sf & (2 | (1 << 3)) != 0
            });
            let _ = from_source_sock;
            links_raw.push((LinkRow {
                from_node: from_idx,
                to_node: to_idx,
                muted: flag & 16 != 0,
                invalid: flag & 2 == 0,
                order: link.int("multi_input_socket_index") as i64,
                hidden,
            }, from, to));
        }
    }

    let preview_trees = matches!(tree_idname.as_str(), "CompositorNodeTree" | "ShaderNodeTree" | "TextureNodeTree");
    let mut nodes = Vec::with_capacity(node_handles.len());
    let mut socket_hidden: HashMap<u64, bool> = HashMap::new();
    for &node in &node_handles {
        let Ok(v) = e.value(node) else { continue };
        let name = json_str(e, node, "name");
        let idname = v.string("idname").to_owned();
        let label = v.string("label").to_owned();
        let flag = v.int("flag");
        let group = ptr(e, node, "node_tree");
        let group_name = group.and_then(|g| e.value(g).ok().map(|v| v.id_name().to_owned()));
        let location = e.get_json(node, "location_absolute").ok()
            .or_else(|| e.get_json(node, "location").ok())
            .and_then(|j| {
                let arr: Vec<f64> = j.as_array()?.iter().filter_map(Json::as_f64).collect();
                (arr.len() >= 2).then(|| (arr[0] as f32, arr[1] as f32))
            })
            .unwrap_or((0.0, 0.0));
        let width = e.get_json(node, "width").ok().and_then(|j| j.as_f64()).unwrap_or(140.0) as f32;
        let height = e.get_json(node, "height").ok().and_then(|j| j.as_f64()).unwrap_or(100.0) as f32;
        let output_value = matches!(idname.as_str(), "ShaderNodeValue" | "ShaderNodeRGB");
        let input_handles = e.inputs(node).unwrap_or_default();
        let output_handles = e.outputs(node).unwrap_or_default();
        let (mut matrix, mut mode_old) = (None, None);
        if idname == "GeometryNodeTransform"
            && let Some(mode) = input_handles.iter().copied().find(|&h| {
                e.value(h).ok().is_some_and(|v| v.string("identifier") == "Mode")
            })
        {
            mode_old = Some(mode.old());
            let mv = e.value(mode).ok();
            let is_linked = mv.is_some_and(|v| v.int("flag") & 4 != 0);
            if !is_linked {
                let value = e.get_json(mode, "default_value").ok();
                matrix = Some(value.as_ref().and_then(Json::as_str)
                    .is_some_and(|s| s.eq_ignore_ascii_case("MATRIX")));
            }
        }
        let inputs: Vec<SocketRow> = input_handles.iter().map(|&h| {
            let opts = SocketOpts {
                linked: &linked,
                output_value: None,
                transform_mode: matrix,
                transform_menu: mode_old == Some(h.old()),
            };
            let row = read_socket(e, h, &opts);
            socket_hidden.insert(h.old(), row.hidden);
            row
        }).collect();
        let outputs: Vec<SocketRow> = output_handles.iter().map(|&h| {
            let opts = SocketOpts {
                linked: &linked,
                output_value: Some(output_value),
                transform_mode: None,
                transform_menu: false,
            };
            let row = read_socket(e, h, &opts);
            socket_hidden.insert(h.old(), row.hidden);
            row
        }).collect();
        let execution = e.editor_node_execution(node).ok().flatten();
        let time = if timing { execution.map(|x| x.elapsed.as_secs_f64()) } else { None };
        let warnings = execution.map(|x| x.warnings.clone()).unwrap_or_default();
        let viewer = e.editor_node_is_active_viewer(node).unwrap_or(false);
        let parent = {
            let parent_old = v.ptr("parent");
            node_index.get(&parent_old).copied()
        };
        let label_size = v.field("label_size").map(|f| f.float("")).unwrap_or(20.0);
        let show_options = flag & 2 != 0;
        let preview = preview_trees && flag & 4 != 0;
        let active_output = e.get_json(node, "is_active_output").ok().and_then(|j| j.as_bool()).unwrap_or(false);
        let option_rows = if flag & 8 != 0 || !show_options {
            None
        } else {
            draw_options(e, node, &idname)
        };
        let node_panel_rows = panels(e, node, &idname, group);
        nodes.push(NodeData {
            title: node_title(e, node, &idname, &name, &label, group_name.as_deref()),
            name,
            kind: idname,
            label,
            x: location.0,
            y: location.1,
            width,
            height,
            selected: flag & 1 != 0,
            collapsed: flag & 8 != 0,
            muted: flag & 512 != 0,
            color: (flag & 32768 != 0 && v.field("color").is_some()).then(|| {
                let c = v.floats::<3>("color");
                [c[0], c[1], c[2], 1.0]
            }),
            group_name,
            panels: node_panel_rows,
            inputs,
            outputs,
            time,
            warnings,
            viewer,
            show_options,
            parent,
            label_size,
            preview,
            active_output,
            options: option_rows,
        });
    }
    // Recompute hidden flags on links now that every socket's hidden state is known.
    let mut link_hidden = Vec::with_capacity(links_raw.len());
    if let Some(tree) = tree
        && let Ok(tv) = e.value(tree)
    {
        for link in tv.list("links") {
            let hidden = ["fromsock", "tosock"].iter().any(|key| {
                link.follow(key).is_some_and(|s| {
                    socket_hidden.get(&s.old()).copied().unwrap_or_else(|| {
                        let sf = s.int("flag");
                        sf & (2 | (1 << 3)) != 0
                    })
                })
            });
            link_hidden.push(hidden);
        }
    }
    for (i, row) in links_raw.iter_mut().enumerate() {
        if let Some(h) = link_hidden.get(i) { row.0.hidden = *h; }
    }

    let header = DocHeader {
        tree: tree_name,
        kind: tree_kind,
        readonly,
        path,
        view,
        shader: json_str(e, ctx.space, "shader_type"),
        subtype: json_str(e, ctx.space, "node_tree_sub_type"),
        engine: engine_name,
        light,
        show_path: overlay_show_path,
        owner: owner_names,
        active,
        overlays,
        timing,
        wires,
        backdrop: json_bool(e, ctx.space, "show_backdrop"),
        sidebar: json_bool(e, ctx.space, "show_region_ui"),
        toolbar: json_bool(e, ctx.space, "show_region_toolbar"),
        shelf: json_bool(e, ctx.space, "show_region_asset_shelf"),
        tool,
        group,
        groups,
        zones,
        wire_style,
    };
    let header_bytes = studio::encode_header(&header).map_err(|e| e.to_string())?;
    let mut node_bytes = Vec::with_capacity(nodes.len());
    for node in &nodes {
        node_bytes.push(studio::encode_node(node).map_err(|e| e.to_string())?);
    }
    let links_bytes = studio::encode_links(&links_raw).map_err(|e| e.to_string())?;
    Ok(Snapshot { header: header_bytes, nodes: node_bytes, links: links_bytes })
}

fn parse_zones(value: Json) -> Vec<Zone> {
    let mut out = Vec::new();
    for row in value.as_array().into_iter().flatten() {
        let get = |i: usize| row.get(i).and_then(Json::as_u64).unwrap_or(0) as u32;
        let nums = |i: usize| -> Vec<u32> {
            row.get(i).and_then(Json::as_array).into_iter().flatten()
                .filter_map(Json::as_u64).map(|n| n as u32).collect()
        };
        out.push(Zone { input: get(0), output: get(1), members: nums(2), children: nums(3) });
    }
    out
}

fn parse_wire_style(value: Json) -> WireStyle {
    let curving = value.get("curving").and_then(Json::as_f64).unwrap_or(4.0) as f32;
    let dash = value.get("dash").and_then(Json::as_f64).unwrap_or(0.5) as f32;
    let links = value.get("links").and_then(Json::as_array).into_iter().flatten().map(|row| {
        let flags = row.get(0).and_then(Json::as_i64).unwrap_or(0);
        let field = row.get(1).and_then(Json::as_bool).unwrap_or(false);
        (flags, field)
    }).collect();
    WireStyle { curving, dash, links }
}
