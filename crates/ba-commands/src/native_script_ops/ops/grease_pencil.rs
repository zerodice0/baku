use super::*;

pub(super) const LAYER: &str = "GreasePencilLayer";

pub(super) fn active(e: &NativeEngine, t: &Targets) -> Rna<(Handle, Handle)> {
    let ob = t
        .active(e)
        .ok_or_else(|| ShimError::invalid("no active Grease Pencil object"))?;
    if e.value(ob)?.int("type") != 30 {
        return Err(ShimError::invalid("active object is not Grease Pencil"));
    }
    let data = e
        .ptr(ob, "data")?
        .ok_or_else(|| ShimError::missing("Grease Pencil object data"))?;
    Ok((ob, data))
}
pub(super) fn active_layer(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    e.gp_active_node(active(e, t)?.1, false)?
        .ok_or_else(|| ShimError::missing("active Grease Pencil layer"))
}
fn context(e: &NativeEngine, t: &Targets, _mode: &str) -> bool {
    active(e, t).is_ok()
}
fn layer_context(e: &NativeEngine, t: &Targets, _mode: &str) -> bool {
    active_layer(e, t).is_ok()
}
fn group_context(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t)
        .and_then(|(_, g)| e.gp_active_node(g, true))
        .is_ok_and(|g| g.is_some())
}
/// `editable_grease_pencil_poll`: in any mode, a visible, editable active Grease Pencil object.
pub(super) fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).is_ok_and(|(object, data)| {
        e.value(object).is_ok_and(|v| v.ptr("id.lib") == 0 && ba_blend::scene::object_restrict_bits(v) & 1 == 0)
            && e.value(data).is_ok_and(|v| v.ptr("id.lib") == 0)
    })
}

fn layer_masks(e: &NativeEngine, t: &Targets) -> usize {
    active_layer(e, t).and_then(|layer| Ok(e.collection_items(layer, "mask_layers")?.len())).unwrap_or(0)
}
fn has_mask(e: &NativeEngine, t: &Targets, _: &str) -> bool { layer_masks(e, t) > 0 }
fn has_masks(e: &NativeEngine, t: &Targets, _: &str) -> bool { layer_masks(e, t) > 1 }

fn reproject_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    t.area_space(e).is_none_or(|(kind, _)| kind == 1) && editable(e, t, mode)
}

fn clipboard_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool { editable(e, t, mode) }

fn clipboard_has_strokes(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    clipboard_editable(e,t,mode) && e.gp_has_clipboard()
}
fn trace_context(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT"
        && t.active(e).is_some_and(|o| {
            e.value(o).is_ok_and(|v| {
                v.int("type") == 0
                    && v.follow("data").is_some_and(|data| {
                        data.ty() == "Image" && matches!(data.int("source"), 1..=3)
                    })
            })
        })
}
fn switch(k: &Map<String, Value>, p: &str, default: bool) -> Rna<bool> {
    match k.get(p) {
        None => Ok(default),
        Some(v) => v
            .as_bool()
            .ok_or_else(|| ShimError::value(format!("'{p}' expects a boolean"))),
    }
}

macro_rules! gp_op {
    ($id:literal,$poll:ident,$run:expr,$($key:literal),*) => {Op {id:concat!("grease_pencil.",$id), keys:&[$($key),*],poll:$poll,run:$run}};
}
pub(super) const OPS: &[Op] = &[
    gp_op!("copy", clipboard_editable, |e, _, t, _| {
        let (object, data) = active(e,t)?;
        Ok(if e.gp_copy_clipboard(object,data,t.scene(e)?)? { "FINISHED" } else { "CANCELLED" })
    },),
    gp_op!("paste", clipboard_has_strokes, |e, k, t, _| {
        let (object,data) = active(e,t)?;
        let by_layer = choice(k,"type","ACTIVE",&["ACTIVE","LAYER"])? == "LAYER";
        let back = switch(k,"paste_back",false)?;
        let world = switch(k,"keep_world_transform",false)?;
        e.gp_paste_clipboard(object,data,t.scene(e)?,by_layer,back,world)?;
        Ok("FINISHED")
    },"type","paste_back","keep_world_transform"),
    gp_op!(
        "join_selection",
        context,
        |e, k, t, _| {
            let mode = choice(
                k,
                "type",
                "JOINSTROKES",
                &["JOINSTROKES", "SPLITCOPY", "SPLIT"],
            )?;
            Ok(if e.gp_join_selection(active(e, t)?.1, mode)? {
                "FINISHED"
            } else {
                "CANCELLED"
            })
        },
        "type"
    ),
    gp_op!(
        "layer_merge",
        context,
        |e, k, t, _| {
            let mode = choice(k, "mode", "ACTIVE", &["ACTIVE", "GROUP", "ALL"])?;
            Ok(if e.gp_merge_layers(active(e, t)?.1, mode)? {
                "FINISHED"
            } else {
                "CANCELLED"
            })
        },
        "mode"
    ),
    gp_op!(
        "layer_duplicate_object",
        layer_context,
        |e, k, t, _| {
            let (ob, data) = active(e, t)?;
            let mut objects = t.selected(e)?;
            objects.retain(|&o| o != ob);
            let mode = choice(k, "mode", "ALL", &["ALL", "ACTIVE"])?;
            e.gp_duplicate_to_objects(
                data,
                &objects,
                switch(k, "only_active", true)?,
                mode == "ACTIVE",
            )?;
            Ok("FINISHED")
        },
        "only_active",
        "mode"
    ),
    gp_op!(
        "layer_group_color_tag",
        group_context,
        |e, k, t, _| {
            let mode = choice(
                k,
                "color_tag",
                "NONE",
                &[
                    "NONE", "COLOR1", "COLOR2", "COLOR3", "COLOR4", "COLOR5", "COLOR6", "COLOR7",
                    "COLOR8",
                ],
            )?;
            let group = e
                .gp_active_node(active(e, t)?.1, true)?
                .ok_or_else(|| ShimError::missing("active Grease Pencil layer group"))?;
            e.gp_set(group, "color_tag", &json!(mode))?;
            Ok("FINISHED")
        },
        "color_tag"
    ),
    gp_op!(
        "trace_image",
        trace_context,
        |e, k, t, w| {
            let image = t
                .active(e)
                .ok_or_else(|| ShimError::invalid("no active image empty"))?;
            let target = if choice(k, "target", "NEW", &["NEW", "SELECTED"])? == "SELECTED" {
                t.selected(e)?.into_iter().find(|&o| o != image)
            } else {
                None
            };
            e.gp_trace_image(image, target, k, w)?;
            Ok("FINISHED")
        },
        "target",
        "threshold",
        "turnpolicy",
        "mode",
        "use_current_frame",
        "frame_number"
    ),
    gp_op!(
        "separate",
        editable,
        |e, k, t, _| {
            let mode = choice(k, "mode", "SELECTED", &["SELECTED", "MATERIAL", "LAYER"])?;
            let (ob, _) = active(e, t)?;
            Ok(if e.gp_separate_object(ob, mode)? {
                "FINISHED"
            } else {
                "CANCELLED"
            })
        },
        "mode"
    ),
    Op {
        id: "object.lineart_bake_strokes",
        keys: &["bake_all"],
        poll: context,
        run: |e, k, t, w| {
            Ok(
                if e.gp_lineart_bake(active(e, t)?.0, switch(k, "bake_all", false)?, w)? {
                    "FINISHED"
                } else {
                    "CANCELLED"
                },
            )
        },
    },
    Op {
        id: "object.lineart_clear",
        keys: &["clear_all"],
        poll: context,
        run: |e, k, t, _| {
            Ok(
                if e.gp_lineart_clear(active(e, t)?.0, switch(k, "clear_all", false)?)? {
                    "FINISHED"
                } else {
                    "CANCELLED"
                },
            )
        },
    },
    Op {
        id: "object.grease_pencil_add",
        keys: &[
            "type",
            "radius",
            "use_in_front",
            "use_lights",
            "stroke_depth_order",
            "stroke_depth_offset",
        ],
        poll: |_, _, mode| mode == "OBJECT",
        run: |e, k, t, _| add(e, k, t),
    },
    gp_op!(
        "layer_active",
        editable,
        |e, k, t, _| {
            let id = active(e, t)?.1;
            let i = k.get("layer").and_then(Value::as_u64).unwrap_or(0) as usize;
            let Some(&l) = e.gp_nodes(id, None, LAYER)?.get(i) else {
                return Ok("CANCELLED");
            };
            if e.gp_active_node(id, false)? == Some(l) {
                return Ok("CANCELLED");
            }
            e.gp_set_active(id, Some(l))?;
            Ok("FINISHED")
        },
        "layer"
    ),
    gp_op!(
        "layer_group_add",
        context,
        |e, k, t, _| {
            let id = active(e, t)?.1;
            let group = e.gp_active_node(id, true)?.or(e
                .gp_active_node(id, false)?
                .map(|l| e.gp_ptr_get(l, "parent_group"))
                .transpose()?
                .flatten());
            let name = k
                .get("new_layer_group_name")
                .and_then(Value::as_str)
                .filter(|s| !s.is_empty())
                .unwrap_or("Group");
            e.gp_add_node(id, name, true, group, true)?;
            Ok("FINISHED")
        },
        "new_layer_group_name"
    ),
    gp_op!(
        "layer_group_remove",
        context,
        |e, k, t, _| {
            let Some(g) = e.gp_active_node(active(e, t)?.1, true)? else {
                return Ok("CANCELLED");
            };
            e.gp_remove_node(g, switch(k, "keep_children", false)?)?;
            Ok("FINISHED")
        },
        "keep_children"
    ),
    gp_op!(
        "layer_hide",
        context,
        |e, k, t, _| visibility(e, k, t, "hide"),
        "unselected"
    ),
    gp_op!("layer_reveal", context, |e, k, t, _| visibility(
        e, k, t, "reveal"
    ),),
    gp_op!(
        "layer_isolate",
        layer_context,
        |e, k, t, _| visibility(e, k, t, "isolate"),
        "affect_visibility"
    ),
    gp_op!(
        "layer_lock_all",
        context,
        |e, k, t, _| visibility(e, k, t, "lock"),
        "lock"
    ),
    gp_op!(
        "layer_mask_reorder",
        has_masks,
        |e, k, t, _| {
            let delta = if choice(k, "direction", "UP", &["UP", "DOWN"])? == "UP" {
                -1
            } else {
                1
            };
            Ok(if e.gp_move_active_mask(active_layer(e, t)?, delta)? {
                "FINISHED"
            } else {
                "CANCELLED"
            })
        },
        "direction"
    ),
    gp_op!(
        "layer_add",
        context,
        |e, k, t, _| layer_add(e, k, t),
        "new_layer_name"
    ),
    gp_op!("layer_remove", layer_context, |e, _, t, _| {
        e.gp_remove_node(active_layer(e, t)?, false)?;
        Ok("FINISHED")
    },),
    gp_op!(
        "layer_move",
        context,
        |e, k, t, _| {
            let id = active(e, t)?.1;
            let layer = e
                .gp_active_node(id, false)?
                .or(e.gp_active_node(id, true)?)
                .ok_or_else(|| ShimError::missing("active layer or group"))?;
            e.gp_move_node(layer, choice(k, "direction", "UP", &["UP", "DOWN"])?, None)?;
            Ok("FINISHED")
        },
        "direction"
    ),
    gp_op!(
        "layer_duplicate",
        layer_context,
        |e, k, t, _| {
            e.gp_duplicate_layer(active_layer(e, t)?, switch(k, "empty_keyframes", false)?)?;
            Ok("FINISHED")
        },
        "empty_keyframes"
    ),
    gp_op!(
        "layer_mask_add",
        layer_context,
        |e, k, t, _| mask(e, k, t, false),
        "name"
    ),
    gp_op!(
        "relative_layer_mask_add",
        layer_context,
        |e, k, t, _| mask(e, k, t, true),
        "mode"
    ),
    gp_op!("layer_mask_remove", has_mask, |e, _, t, _| {
        let l = active_layer(e, t)?;
        let i = e.gp_get(l, "active_mask_index")?.as_u64().unwrap_or(0) as usize;
        let Some(&mask) = e.gp_masks(l)?.get(i) else {
            return Ok("CANCELLED");
        };
        e.gp_remove_mask(l, mask)?;
        Ok("FINISHED")
    },),
    gp_op!(
        "insert_blank_frame",
        context,
        |e, k, t, _| insert_frame(e, k, t),
        "all_layers",
        "duration"
    ),
    gp_op!(
        "set_material",
        context,
        |e, k, t, _| set_material(e, k, t),
        "slot"
    ),
    gp_op!(
        "set_curve_type",
        editable,
        |e, k, t, _| edit(e, k, t, "set_curve_type"),
        "type",
        "use_handles"
    ),
    gp_op!(
        "reproject",
        reproject_poll,
        |e, k, t, _| edit(e, k, t, "reproject"),
        "type",
        "keep_original",
        "offset"
    ),
    gp_op!(
        "outline",
        editable,
        |e, k, t, _| edit(e, k, t, "outline"),
        "type",
        "radius",
        "offset_factor",
        "corner_subdivisions"
    ),
    gp_op!(
        "convert_curve_type",
        editable,
        |e, k, t, _| edit(e, k, t, "convert_curve_type"),
        "type",
        "threshold"
    ),
    gp_op!(
        "stroke_simplify",
        editable,
        |e, k, t, _| edit(e, k, t, "stroke_simplify"),
        "factor",
        "length",
        "distance",
        "steps",
        "mode"
    ),
    gp_op!(
        "stroke_smooth",
        editable,
        |e, k, t, _| edit(e, k, t, "stroke_smooth"),
        "iterations",
        "factor",
        "smooth_ends",
        "keep_shape",
        "smooth_position",
        "smooth_radius",
        "smooth_opacity"
    ),
    gp_op!(
        "stroke_subdivide",
        editable,
        |e, k, t, _| edit(e, k, t, "stroke_subdivide"),
        "number_cuts",
        "only_selected"
    ),
    gp_op!(
        "cyclical_set",
        editable,
        |e, k, t, _| edit(e, k, t, "cyclical_set"),
        "type",
        "subdivide_cyclic_segment"
    ),
];

fn visibility(
    e: &mut NativeEngine,
    k: &Map<String, Value>,
    t: &Targets,
    op: &str,
) -> Rna<&'static str> {
    let id = active(e, t)?.1;
    let active = e.gp_active_node(id, false)?.or(e.gp_active_node(id, true)?);
    let layers = e.gp_nodes(id, None, LAYER)?;
    if op == "isolate" {
        let affect = switch(k, "affect_visibility", false)?;
        let isolate = layers.iter().any(|&l| {
            e.value(l)
                .is_ok_and(|v| v.int("base.flag") & 2 == 0 || affect && v.int("base.flag") & 1 == 0)
        });
        for l in layers {
            let off = isolate && Some(l) != active;
            e.gp_set(l, "lock", &json!(off))?;
            if affect {
                e.gp_set(l, "hide", &json!(off))?;
            }
        }
        return Ok("FINISHED");
    }
    let groups = e.gp_nodes(id, None, "GreasePencilLayerTreeGroup")?;
    if op == "lock" {
        let val = json!(switch(k, "lock", true)?);
        if layers.is_empty() && groups.is_empty() {
            return Ok("CANCELLED");
        }
        for node in layers.into_iter().chain(groups) {
            e.gp_set(node, "lock", &val)?;
        }
        return Ok("FINISHED");
    }
    let Some(active) = active else {
        return Ok("CANCELLED");
    };
    if op == "hide" && !switch(k, "unselected", false)? {
        e.gp_set(active, "hide", &json!(true))?;
        return Ok("FINISHED");
    }
    let within = |e: &NativeEngine, child: Handle, parent: Handle| {
        let mut v = e.value(child).ok();
        for _ in 0..4096 {
            let Some(p) = v else { break };
            if p.old() == parent.old() {
                return true;
            }
            v = p.follow("base.parent");
        }
        false
    };
    for node in layers.into_iter().chain(groups) {
        let hide = op == "hide" && !within(e, node, active) && !within(e, active, node);
        e.gp_set(node, "hide", &json!(hide))?;
    }
    Ok("FINISHED")
}
fn add(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ty = choice(k, "type", "EMPTY", &["EMPTY", "STROKE", "MONKEY", "LINEART_SCENE", "LINEART_COLLECTION", "LINEART_OBJECT"])?;
    let lineart=ty.starts_with("LINEART_");
    let mut placement=super::object_author::placement(e,k,t)?;
    placement.scale=None;
    if !k.contains_key("rotation") && k.get("align").and_then(Value::as_str)==Some("VIEW")
        && super::viewport::region_data(e,t).is_some()
        && let Some(Value::Array(rotation))=&mut placement.rotation
    {
        rotation[0]=json!(rotation[0].as_f64().unwrap_or(0.)-std::f64::consts::FRAC_PI_2);
    }
    let radius = k.get("radius").and_then(Value::as_f64).unwrap_or(1.) as f32;
    if radius < 0. || !radius.is_finite() {
        return Err(ShimError::range("invalid Grease Pencil primitive radius"));
    }
    let lights = switch(k, "use_lights", true)?;
    let front = switch(k, "use_in_front", true)? && (!t.invoked() || lineart);
    let order=choice(k,"stroke_depth_order","3D",&["2D","3D"])?;
    let offset=k.get("stroke_depth_offset").and_then(Value::as_f64).unwrap_or(0.05).max(0.);
    let source=t.active(e);
    let collection=if ty=="LINEART_COLLECTION" {
        Some(t.member("collection").map_or_else(||super::object_author::current_collection(e),Ok)?)
    } else {None};
    // Preset points, materials and per-domain attributes were exported from
    // OBJECT_OT_grease_pencil_add in stock Blender 5.3.1 at radius 1. Suzanne
    // drawing by Matias Mendiola (grease_pencil_add.cc, GPL-2.0-or-later).
    static PRESETS: std::sync::LazyLock<Value> = std::sync::LazyLock::new(|| {
        serde_json::from_str(include_str!("grease_pencil_primitives.json"))
            .expect("valid Blender primitive source data")
    });
    let preset = &PRESETS[if lineart {"EMPTY"}else{ty}];
    let name = if lineart {"LineArt"}else{preset["name"].as_str().unwrap()};
    let data = e.create(Kind::GreasePencil, name)?;
    let ob = super::object_author::place(e,name,Some(data),&placement)?;
    e.gp_object_display(ob, front, lights)?;
    for mat in preset["materials"].as_array().unwrap() {
        let m = e.create_gp_material(mat["name"].as_str().unwrap())?;
        let style = e.gp_ptr_get(m, "grease_pencil")?.unwrap();
        for (name, v) in mat["properties"].as_object().unwrap() {
            e.gp_set(style, name, v)?;
        }
        e.gp_edit_material(data, "append", Some(m), 0)?;
    }
    e.gp_object_material_slot(ob, 0)?;
    let frame = e.value(t.scene(e)?)?.int("r.cfra") as i32;
    for row in preset["layers"].as_array().unwrap() {
        let layer = e.gp_add_node(data, row["name"].as_str().unwrap(), false, None, true)?;
        e.gp_set(layer, "use_lights", &json!(lights))?;
        e.gp_edit_frame(layer, "new", frame, 0, false)?;
        let d = e.gp_frame_drawing(layer, frame)?.unwrap();
        let offsets = row["offsets"]
            .as_array()
            .unwrap()
            .iter()
            .map(|i| i.as_u64().unwrap() as usize)
            .collect::<Vec<_>>();
        e.gp_define_drawing(d, &offsets, row["attributes"].as_object().unwrap(), radius)?;
    }
    if lineart {
        let modifier=e.add_object_modifier(ob,"LINEART",Some("Lineart"))?;
        e.set_str(modifier,"source_type",match ty {
            "LINEART_COLLECTION"=>"COLLECTION", "LINEART_OBJECT"=>"OBJECT", _=>"SCENE",
        })?;
        if ty=="LINEART_OBJECT" {e.set_ptr(modifier,"source_object",source)?;}
        if collection.is_some() {e.set_ptr(modifier,"source_collection",collection)?;}
        let layer=e.gp_active_node(data,false)?.ok_or_else(||ShimError::missing("Line Art layer"))?;
        let layer=e.gp_get(layer,"name")?;
        e.set_str(modifier,"target_layer",layer.as_str().unwrap_or_default())?;
        let material=e.gp_materials(data)?.first().copied().flatten();
        e.set_ptr(modifier,"target_material",material)?;
        if !front {
            if order=="3D" {e.gp_set(data,"stroke_depth_order",&json!("3D"))?;}
            e.set_f64(modifier,"stroke_depth_offset",offset)?;
        }
    }
    Ok("FINISHED")
}
fn layer_add(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let id = active(e, t)?.1;
    let current = e.gp_active_node(id, false)?;
    let group = if let Some(layer) = current {
        e.gp_ptr_get(layer, "parent_group")?
    } else {
        e.gp_active_node(id, true)?
    };
    let name = k
        .get("new_layer_name")
        .and_then(Value::as_str)
        .unwrap_or("Layer");
    let new = e.gp_add_node(id, name, false, group, true)?;
    if let Some(current) = current {
        let siblings = e.gp_nodes(id, group, "roots")?;
        if let Some(i) = siblings.iter().position(|&h| h == current) {
            for _ in 0..siblings.len().saturating_sub(i + 2) {
                e.gp_move_node(new, "DOWN", None)?;
            }
        }
    }
    e.gp_edit_frame(new, "new", e.frame(), 0, false)?;
    Ok("FINISHED")
}
fn mask(
    e: &mut NativeEngine,
    k: &Map<String, Value>,
    t: &Targets,
    relative: bool,
) -> Rna<&'static str> {
    let id = active(e, t)?.1;
    let active = active_layer(e, t)?;
    let nodes = e.gp_nodes(id, None, LAYER)?;
    let target = if let Some(name) = k.get("name").and_then(Value::as_str) {
        nodes
            .iter()
            .copied()
            .find(|node| e.gp_get(*node, "name").ok().is_some_and(|v| v == name))
    } else if relative {
        let i = nodes
            .iter()
            .position(|h| *h == active)
            .ok_or_else(|| ShimError::missing("active layer"))?;
        let mode = choice(k, "mode", "ABOVE", &["ABOVE", "BELOW"])?;
        match mode {
            "ABOVE" | "UP" => nodes.get(i + 1),
            "BELOW" | "DOWN" => i.checked_sub(1).and_then(|i| nodes.get(i)),
            _ => None,
        }
        .copied()
    } else {
        None
    };
    let Some(target) = target.filter(|h| *h != active) else {
        return Ok("CANCELLED");
    };
    e.gp_add_mask(active, target)?;
    Ok("FINISHED")
}
fn insert_frame(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let all = switch(k, "all_layers", false)?;
    let id = active(e, t)?.1;
    let layers = if all {
        e.gp_nodes(id, None, LAYER)?
    } else {
        let Some(layer) = e.gp_active_node(id, false)? else {
            return Ok("CANCELLED");
        };
        vec![layer]
    };
    let frame = e.frame();
    for layer in layers {
        if all
            && (e.gp_get(layer, "hide")?.as_bool() == Some(true)
                || e.gp_get(layer, "lock")?.as_bool() == Some(true))
        {
            continue;
        }
        if !e.gp_frames(layer)?.contains(&frame) {
            e.gp_edit_frame(layer, "new", frame, 0, false)?;
        }
    }
    Ok("FINISHED")
}
fn set_material(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let (ob, id) = active(e, t)?;
    let materials = e.gp_materials(id)?;
    let slot = match k.get("slot") {
        Some(Value::String(name)) => materials
            .iter()
            .position(|m| m.is_some_and(|m| e.value(m).is_ok_and(|m| m.id_name() == name))),
        Some(v) => v
            .as_u64()
            .and_then(|i| i.checked_sub(1))
            .map(|i| i as usize),
        None => None,
    };
    let Some(i) = slot.filter(|i| *i < materials.len()) else {
        return Ok("CANCELLED");
    };
    e.gp_object_material_slot(ob, i)?;
    Ok("FINISHED")
}
fn edit(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (object, id) = active(e, t)?;
    if op == "reproject" {
        let viewport = match super::viewport::Viewport::from_context(e, t) {
            Ok(viewport) => viewport,
            Err(_) => super::viewport::Viewport::render_camera(e, e.value(t.scene(e)?)?)?,
        };
        e.gp_reproject(object, id, k, &ba_core::dom::GpView {
            view: viewport.view,
            perspective: viewport.is_perspective,
            ray: &|world| viewport.clipped_ray(viewport.project(world)?),
        })?;
        return Ok("FINISHED");
    }
    let view = if op == "outline" {
        super::viewport::Viewport::from_context(e, t).map_or(glam::Mat4::IDENTITY, |v| v.view)
    } else {
        glam::Mat4::IDENTITY
    };
    let frame = e.frame();
    let mut seen = std::collections::HashSet::new();
    for layer in e.gp_nodes(id, None, LAYER)? {
        if !e.gp_layer_editable(layer)? {
            continue;
        }
        if let Some(key) = e.gp_frame_at(layer, frame)?
            && let Some(d) = e.gp_frame_drawing(layer, key)?
            && seen.insert(d)
        {
            if op == "outline" {
                e.gp_outline_edit(object, layer, d, k, view)?;
            } else {
                e.gp_edit_strokes(d, op, k)?;
            }
        }
    }
    Ok("FINISHED")
}
