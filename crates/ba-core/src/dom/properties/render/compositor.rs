use super::{Handle, Key, NativeEngine, Record, Result, ShimError, Value, json};

#[path = "whitepoint.rs"]
mod whitepoint;

const COLOR_MODES: &[(&str, i32)] = &[("RGB", 0), ("HSV", 1), ("HSL", 2), ("YCC", 3), ("YUV", 4)];
const YCC_MODES: &[(&str, i32)] = &[("ITUBT601", 0), ("ITUBT709", 1), ("JFIF", 2)];

pub(in crate::dom::properties) fn menu_items(
    idname: &str,
    identifier: &str,
) -> Option<&'static [(&'static str, i32)]> {
    Some(match (idname, identifier) {
        // Menu socket RNA exposes the menu item name, not a node RNA enum identifier.
        ("CompositorNodeAlphaOver", "Type") => {
            &[("Over", 0), ("Disjoint Over", 1), ("Conjoint Over", 2)]
        }
        ("CompositorNodeBlur", "Type") => &[
            ("Flat", 0),
            ("Tent", 1),
            ("Quadratic", 2),
            ("Cubic", 3),
            ("Gaussian", 5),
            ("Fast Gaussian", 7),
            ("Catrom", 4),
            ("Mitch", 6),
        ],
        ("CompositorNodeGlare", "Type") => &[
            ("Bloom", 4),
            ("Ghosts", 3),
            ("Streaks", 2),
            ("Fog Glow", 1),
            ("Simple Star", 0),
            ("Sun Beams", 5),
            ("Kernel", 6),
        ],
        ("CompositorNodeGlare", "Quality") => &[("High", 0), ("Medium", 1), ("Low", 2)],
        ("CompositorNodeGlare", "Kernel Data Type") => &[("Float", 0), ("Color", 1)],
        ("CompositorNodeColorBalance", "Type") => &[
            ("Lift/Gamma/Gain", 0),
            ("Offset/Power/Slope (ASC-CDL)", 1),
            ("White Point", 2),
        ],
        ("CompositorNodeSetAlpha", "Type") => &[("Apply Mask", 0), ("Replace Alpha", 1)],
        ("CompositorNodeLensdist", "Type") => &[("Radial", 0), ("Horizontal", 1)],
        ("CompositorNodeMovieDistortion", "Type") => &[("Undistort",0),("Distort",1)],
        ("CompositorNodeBoxMask" | "CompositorNodeEllipseMask", "Operation") => {
            &[("Add", 0), ("Subtract", 1), ("Multiply", 2), ("Not", 3)]
        }
        ("CompositorNodeScale", "Type") => &[
            ("Relative", 0),
            ("Absolute", 1),
            ("Scene Size", 2),
            ("Render Size", 3),
        ],
        ("CompositorNodeScale", "Frame Type") => &[("Stretch", 0), ("Fit", 1), ("Crop", 2)],
        (
            "CompositorNodeScale" | "CompositorNodeTransform" | "CompositorNodeTranslate",
            "Interpolation",
        ) => &[
            ("Nearest", 0),
            ("Bilinear", 1),
            ("Bicubic", 2),
            ("Anisotropic", 3),
        ],
        (
            "CompositorNodeScale" | "CompositorNodeTransform" | "CompositorNodeTranslate",
            "Extension X" | "Extension Y",
        ) => &[("Clip", 0), ("Extend", 1), ("Repeat", 2)],
        _ => return None,
    })
}

fn storage_enum(idname: &str, path: &str) -> Option<&'static [(&'static str, i32)]> {
    match (idname, path) {
        ("CompositorNodeSeparateColor" | "CompositorNodeCombineColor", "mode") => Some(COLOR_MODES),
        ("CompositorNodeSeparateColor" | "CompositorNodeCombineColor", "ycc_mode") => {
            Some(YCC_MODES)
        }
        _ => None,
    }
}

fn layer_scene<'a>(e: &'a NativeEngine, node: Record<'a>) -> Result<Record<'a>> {
    if let Some(scene) = node.follow("id") {
        return Ok(scene);
    }
    e.value(e.active_scene()?)
}

pub(super) fn get(e: &NativeEngine, node: Record<'_>, path: &str) -> Result<Option<Value>> {
    let idname = node.string("idname");
    if let Some(value) = whitepoint::get(node, path)? {
        return Ok(Some(value));
    }
    if idname == "CompositorNodeRLayers" && path == "layer" {
        let i = usize::try_from(node.int("custom1")).unwrap_or(usize::MAX);
        let layer = layer_scene(e, node)?
            .list("view_layers")
            .nth(i)
            .map_or("", |v| v.string("name"));
        return Ok(Some(json!(layer)));
    }
    if let Some(items) = storage_enum(idname, path) {
        let st = node
            .follow("storage")
            .ok_or_else(|| ShimError::missing("missing color node storage"))?;
        let v = st.int(path);
        let name = items
            .iter()
            .find(|(_, i)| v == i64::from(*i))
            .map(|(s, _)| *s)
            .ok_or_else(|| ShimError::value(format!("unknown {path} value {v}")))?;
        return Ok(Some(json!(name)));
    }
    Ok(None)
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let node = e.value(h)?;
    let idname = node.string("idname");
    if idname == "CompositorNodeColorBalance"
        && matches!(path, "input_whitepoint" | "output_whitepoint")
    {
        return whitepoint::set(e, h, path, value);
    }
    if idname == "CompositorNodeRLayers" && path == "layer" {
        let name = value
            .as_str()
            .ok_or_else(|| ShimError::value("expected a render layer name"))?;
        let i = layer_scene(e, node)?
            .list("view_layers")
            .position(|v| v.string("name") == name)
            .ok_or_else(|| ShimError::value(format!("unknown render layer {name:?}")))?;
        e.transaction(|e| {
            e.edit(|edit| edit.int(h.key, "custom1", i as i64))?;
            e.refresh_compositor_render_layer(h)
        })?;
        return Ok(true);
    }
    if let Some(items) = storage_enum(idname, path) {
        let code = value
            .as_str()
            .and_then(|v| items.iter().find(|(s, _)| *s == v))
            .map(|(_, i)| *i)
            .ok_or_else(|| ShimError::value(format!("invalid {path} enum value")))?;
        let old = node.ptr("storage");
        if old == 0 {
            return Err(ShimError::missing("missing color node storage"));
        }
        e.edit(|edit| edit.int(Key::data(h.owner(), old), path, i64::from(code)))?;
        return Ok(true);
    }
    Ok(false)
}
