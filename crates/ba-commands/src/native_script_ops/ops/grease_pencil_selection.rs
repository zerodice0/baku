use super::data_blocks::{operator_bool, operator_int};
use super::grease_pencil::{LAYER, active, active_layer};
use super::*;
use ba_core::dom::GpSelectionEdit as Edit;

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";

macro_rules! op {
    ($name:literal, $poll:ident, $run:expr $(, $key:literal)*) => {
        Op { id: concat!("grease_pencil.", $name), keys: &[$($key),*], poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    op!("active_frame_delete", gp_editable, delete_frame::<false>, "all"),
    op!("delete_frame", gp_editable, delete_frame::<true>, "type"),
    op!("frame_clean_duplicate", gp_editable, clean_duplicate_frames, "selected"),
    op!("frame_duplicate", gp_editable, duplicate_frame, "all"),
    op!("interpolate_sequence", gp_editable, interpolate, "step", "layers", "exclude_breakdowns", "use_selection", "flip", "smooth_steps", "smooth_factor", "type", "easing", "back", "amplitude", "period"),
    op!("join_fills", gp_editable, join_fills),
    op!("move_to_layer", gp_editable, move_to_layer, "target_layer_name", "target_group_name", "add_new_layer"),
    op!("reorder", gp_editable, reorder, "direction"),
    op!("select_by_stroke_type", gp_editable, type_selection, "type", "deselect"),
    op!("select_fill", gp_editable, fill_selection),
    op!("select_less", gp_point_editable, less_selection),
    op!("select_linked", gp_point_editable, linked_selection, "deselect"),
    op!("select_more", gp_point_editable, more_selection),
    op!("select_similar", gp_editable, similar_selection, "mode", "threshold"),
    op!("set_selection_mode", gp_editable, selection_mode, "mode"),
    op!("set_uniform_opacity", gp_editable, opacity, "opacity_stroke", "opacity_fill"),
    op!("snap_cursor_to_selected", gp_editable, snap_cursor),
    op!("stroke_split", gp_editable, split_stroke),
    op!("stroke_switch_direction", gp_editable, reverse_stroke),
    op!("delete", gp_editable, delete, "mode"),
    op!("dissolve", gp_editable, dissolve, "type"),
    op!("duplicate", gp_editable, duplicate::<false>),
    op!("duplicate_move", gp_editable, duplicate::<true>, "GREASE_PENCIL_OT_duplicate", "TRANSFORM_OT_translate"),
    op!("extrude", gp_editable, extrude::<false>),
    op!("extrude_move", gp_editable, extrude::<true>, "GREASE_PENCIL_OT_extrude", "TRANSFORM_OT_translate"),
    op!("select_all", gp_editable, select_all, "action"),
    op!("select_random", gp_editable, select_random, "ratio", "seed", "action"),
    op!("select_alternate", gp_editable, alternate, "deselect_ends"),
    op!("select_ends", gp_editable, ends, "amount_start", "amount_end"),
    op!("set_uniform_thickness", gp_editable, thickness, "thickness"),
    op!("stroke_subdivide_smooth", gp_editable, subdivide_smooth, "GREASE_PENCIL_OT_stroke_subdivide", "GREASE_PENCIL_OT_stroke_smooth"),
    op!("paintmode_toggle", gp_object, toggle::<256>, "back"),
    op!("sculptmode_toggle", gp_object, toggle::<512>, "back"),
    op!("weightmode_toggle", gp_object, toggle::<1024>, "back"),
    op!("vertexmode_toggle", gp_object, toggle::<2048>, "back"),
];

fn gp_object(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active(e, t).is_ok_and(|(ob, _)| e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0))
}

fn gp_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "EDIT" | "PAINT_GREASE_PENCIL" | "SCULPT_GREASE_PENCIL") && gp_object(e, t, mode)
}

fn select_random(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    use super::blender_random::{BlenderRandom, seed};
    let seed = seed(k)?;
    let ratio = number(k, "ratio", 0.5, 0., 1.)? as f32;
    choice(k, "action", "SELECT", &["SELECT", "DESELECT"])?;
    let scene = e.value(t.scene(e)?)?;
    let mode = scene.follow("toolsettings").map_or(0, |settings| settings.int("gpencil_selectmode_edit"));
    let (data, drawings) = drawings(e, t)?;
    for (index, (_, drawing)) in drawings.into_iter().enumerate() {
        let mut rng = BlenderRandom::new(seed ^ (index as u32).wrapping_mul(0x12740a5));
        e.gp_random_selection(data, drawing, mode == 1, mode == 2, || rng.probability() <= ratio)?;
    }
    Ok(FINISHED)
}

fn layers(e: &NativeEngine, t: &Targets) -> Rna<(Handle, Vec<Handle>)> {
    let (_, data) = active(e, t)?;
    let mut out = Vec::new();
    for layer in e.gp_nodes(data, None, LAYER)? {
        if e.gp_layer_editable(layer)? { out.push(layer); }
    }
    Ok((data, out))
}

fn frame(e: &NativeEngine, t: &Targets) -> Rna<i32> {
    Ok(e.get_json(t.scene(e)?, "frame_current")?.as_i64().unwrap_or(1) as i32)
}

fn drawings(e: &NativeEngine, t: &Targets) -> Rna<(Handle, Vec<(Handle, Handle)>)> {
    let (data, layers) = layers(e, t)?;
    let current = frame(e, t)?;
    let mut seen = std::collections::HashSet::new();
    let mut out = Vec::new();
    for layer in layers {
        for (_, _, drawing) in e.gp_editable_layer_frames(layer, current)? {
            if seen.insert(drawing) { out.push((layer, drawing)); }
        }
    }
    Ok((data, out))
}

fn apply(e: &mut NativeEngine, t: &Targets, operation: Edit) -> Rna<&'static str> {
    let (data, drawings) = drawings(e, t)?;
    for (_, drawing) in drawings { e.gp_selection_edit(data, drawing, operation)?; }
    Ok(FINISHED)
}

fn interpolate(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let current=frame(e,t)?;
    let step=operator_int(k,"step",1)?.clamp(1,100) as usize;
    let all=choice(k,"layers","ACTIVE",&["ACTIVE","ALL"])?=="ALL";
    let exclude=operator_bool(k,"exclude_breakdowns",false)?;
    let flip=choice(k,"flip","AUTO",&["AUTO","NONE","FLIP"])?;
    let method=choice(k,"type","LINEAR",&["LINEAR","CUSTOM","SINE","QUAD","CUBIC","QUART","QUINT","EXPO","CIRC","BACK","BOUNCE","ELASTIC"])?;
    if method!="LINEAR"{return Err(ShimError::unsupported(format!("'type'={method:?} is not supported for Grease Pencil interpolation")));}
    let smooth=number(k,"smooth_factor",0.,0.,1.)?;
    if smooth!=0.{return Err(ShimError::unsupported(format!("'smooth_factor'={smooth} is not supported")));}
    if operator_bool(k,"use_selection",false)?{return Err(ShimError::unsupported("'use_selection'=true is not supported"));}
    let targets=if all{layers(e,t)?.1}else{active_layer(e,t).into_iter().collect()};
    for layer in targets {
        if !e.gp_layer_editable(layer)?{continue;}
        let mut prior=None;let mut before=None;let mut after=None;
        for key in e.gp_frames(layer)? {
            if exclude && e.gp_frame_property(layer,key,"keyframe_type")?=="BREAKDOWN"{continue;}
            if key<=current{prior=before;before=Some(key);}else{after=Some(key);break;}
        }
        if let Some((a,b))=before.zip(after).or_else(||prior.zip(before)){e.gp_interpolate_between(layer,a,b,step,flip)?;}
    }
    Ok(FINISHED)
}

fn join_fills(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let target=active_layer(e,t)?;
    let (_,source)=drawings(e,t)?;
    e.gp_move_selected_curves(&source,target,frame(e,t)?,true)?;
    Ok(FINISHED)
}

fn move_to_layer(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let (data,source)=drawings(e,t)?;
    let name=super::data_blocks::operator_string(k,"target_layer_name","")?;
    let group=super::data_blocks::operator_string(k,"target_group_name","")?;
    let find=|e: &NativeEngine,kind,needle: &str| -> Rna<Option<Handle>> {
        Ok(e.gp_nodes(data,None,kind)?.into_iter().find(|&h|e.gp_get(h,"name").is_ok_and(|v|v==needle)))
    };
    let target=if operator_bool(k,"add_new_layer",false)? {
        let parent=if group.is_empty(){None}else{Some(find(e,"GreasePencilLayerTreeGroup",group)?.ok_or_else(||ShimError::missing(format!("'target_group_name'={group:?}")))? )};
        e.gp_add_node(data,if name.is_empty(){"Layer"}else{name},false,parent,false)?
    } else {find(e,LAYER,name)?.ok_or_else(||ShimError::missing(format!("'target_layer_name'={name:?}")))?};
    if !e.gp_layer_editable(target)? {return Err(ShimError::unsupported(format!("'target_layer_name'={name:?} is locked or hidden")));}
    e.gp_move_selected_curves(&source,target,frame(e,t)?,false)?;
    Ok(FINISHED)
}

fn duplicate_frame(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let current = frame(e,t)?;
    let targets = if operator_bool(k,"all",false)? { layers(e,t)?.1 } else { active_layer(e,t).into_iter().collect() };
    for layer in targets {
        let Some(key)=e.gp_frame_at(layer,current)? else {continue;};
        if key==current || !e.gp_layer_editable(layer)? {continue;}
        e.gp_edit_frame(layer,"copy",key,current,false)?;
        e.gp_set_frame(layer,current,"select",&json!(false))?;
    }
    Ok(FINISHED)
}

fn gp_point_editable(e: &NativeEngine,t: &Targets,mode: &str)->bool {
    gp_editable(e,t,mode)&&t.scene(e).and_then(|s|e.ptr(s,"tool_settings")).ok().flatten()
        .is_some_and(|tool|e.get_json(tool,"gpencil_selectmode_edit").is_ok_and(|v|v!="STROKE"))
}

fn batch_selection(e: &mut NativeEngine,t: &Targets, action: &str, option: &str, flag: bool, threshold: f32) -> Rna<&'static str> {
    let (data,drawings)=drawings(e,t)?;
    e.gp_batch_select(data,&drawings,action,option,flag,threshold)?;
    Ok(FINISHED)
}

fn type_selection(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let mode=choice(k,"type","STROKE",&["STROKE","FILL"])?;
    batch_selection(e,t,"type",mode,operator_bool(k,"deselect",false)?,0.)
}

fn linked_selection(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    batch_selection(e,t,"linked","",operator_bool(k,"deselect",false)?,0.)
}

fn fill_selection(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    batch_selection(e,t,"fill","",false,0.)
}

fn less_selection(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    batch_selection(e,t,"less","",false,0.)
}

fn more_selection(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    batch_selection(e,t,"more","",false,0.)
}

fn similar_selection(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let mode=choice(k,"mode","LAYER",&["LAYER","MATERIAL","VERTEX_COLOR","RADIUS","OPACITY"])?;
    if mode=="VERTEX_COLOR" {return Err(ShimError::unsupported("'mode'=VERTEX_COLOR requires color similarity"));}
    batch_selection(e,t,"similar",mode,false,number(k,"threshold",0.1,0.,1.)? as f32)
}

fn selection_mode(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let mode=choice(k,"mode","POINT",&["POINT","STROKE","SEGMENT"])?;
    let scene=t.scene(e)?;
    let tool=e.ptr(scene,"tool_settings")?.ok_or_else(||ShimError::missing("tool settings"))?;
    let (_,data)=active(e,t)?;
    let mut seen=std::collections::HashSet::new();
    for layer in e.gp_nodes(data,None,LAYER)? {
        for key in e.gp_frames(layer)? {
            if let Some(d)=e.gp_frame_drawing(layer,key)? && seen.insert(d) {
                e.gp_set_drawing_selection_domain(d,mode=="STROKE")?;
            }
        }
    }
    e.set_json(tool,"gpencil_selectmode_edit",json!(mode))?;
    Ok(FINISHED)
}

fn curve_edit(e: &mut NativeEngine,t: &Targets,action: &str,direction: &str) -> Rna<&'static str> {
    let (data,drawings)=drawings(e,t)?;
    for (_,d) in drawings {e.gp_batch_curve_edit(data,d,action,direction)?;}
    Ok(FINISHED)
}

fn reorder(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    curve_edit(e,t,"reorder",choice(k,"direction","TOP",&["TOP","UP","DOWN","BOTTOM"])?)
}

fn split_stroke(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    curve_edit(e,t,"split","")
}

fn reverse_stroke(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    curve_edit(e,t,"reverse","")
}

fn opacity(e: &mut NativeEngine,k: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let stroke=number(k,"opacity_stroke",1.,0.,1.)? as f32;
    let fill=number(k,"opacity_fill",0.5,0.,1.)? as f32;
    let (data,drawings)=drawings(e,t)?;
    for (_,d) in drawings {e.gp_batch_opacity(data,d,stroke,fill)?;}
    Ok(FINISHED)
}

fn snap_cursor(e: &mut NativeEngine,_: &Map<String, Value>,t: &Targets,_: &mut Vec<String>) -> Rna<&'static str> {
    let (object,data)=active(e,t)?;
    let world=super::mesh_edit::object_world_dmat4(e,object)?;
    let mut sum=glam::DVec3::ZERO; let mut count=0;
    for (layer,drawing) in drawings(e,t)?.1 {
        let (s,n)=e.gp_selected_position_sum(data,layer,drawing)?;
        sum+=world.transform_vector3(s)+world.w_axis.truncate()*n as f64;count+=n;
    }
    if count==0 {return Ok(CANCELLED);}
    e.set_json(t.scene(e)?,"cursor.location",json!((sum/count as f64).to_array()))?;
    Ok(FINISHED)
}

fn delete_frame<const TYPE: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let all = if TYPE { choice(k, "type", "ACTIVE_FRAME", &["ACTIVE_FRAME", "ALL_FRAMES"])? == "ALL_FRAMES" }
        else { operator_bool(k, "all", false)? };
    let layers = if all { layers(e, t)?.1 }
        else if let Ok(layer) = active_layer(e, t) { if e.gp_layer_editable(layer)? { vec![layer] } else { Vec::new() } }
        else { Vec::new() };
    let current = frame(e, t)?;
    let mut changed = false;
    for layer in layers {
        if let Some(key) = e.gp_frame_at(layer, current)? {
            e.gp_edit_frame(layer, "remove", key, 0, false)?;
            changed = true;
        }
    }
    Ok(if changed { FINISHED } else { CANCELLED })
}

fn clean_duplicate_frames(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let selected = operator_bool(k, "selected", false)?;
    for layer in layers(e, t)?.1 { e.gp_clean_duplicate_frames(layer, selected)?; }
    Ok(FINISHED)
}

fn delete(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = match choice(k, "mode", "ALL", &["ALL", "STROKES", "FILLS"])? {
        "STROKES" => Edit::DeleteStrokes,
        "FILLS" => Edit::DeleteFills,
        _ => Edit::DeletePoints,
    };
    apply(e, t, mode)
}

fn dissolve(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mode = match choice(k, "type", "POINTS", &["POINTS", "BETWEEN", "UNSELECT"])? {
        "BETWEEN" => Edit::DissolveBetween,
        "UNSELECT" => Edit::DissolveUnselected,
        _ => Edit::DissolvePoints,
    };
    apply(e, t, mode)
}

fn select_all(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = choice(k, "action", "TOGGLE", &["TOGGLE", "SELECT", "DESELECT", "INVERT"])?;
    let (data, drawings) = drawings(e, t)?;
    let edit = match action {
        "INVERT" => Edit::Invert,
        "SELECT" => Edit::Select(true),
        "DESELECT" => Edit::Select(false),
        _ => {
            let mut any = false;
            for &(_, drawing) in &drawings { if e.gp_selected_in_editable(data, drawing)? { any = true; break; } }
            Edit::Select(!any)
        }
    };
    for (_, drawing) in drawings { e.gp_selection_edit(data, drawing, edit)?; }
    Ok(FINISHED)
}

fn alternate(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    apply(e, t, Edit::Alternate { deselect_ends: operator_bool(k, "deselect_ends", false)? })
}

fn ends(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let start = operator_int(k, "amount_start", 0)?.max(0) as usize;
    let end = operator_int(k, "amount_end", 1)?.max(0) as usize;
    apply(e, t, Edit::Ends { start, end })
}

fn thickness(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let radius = number(k, "thickness", 0.1, 0., f32::MAX.into())? * 0.5;
    apply(e, t, Edit::Thickness(radius))
}

fn translate(e: &NativeEngine, t: &Targets, k: &Map<String, Value>, op: &str) -> Rna<[f32; 3]> {
    if let Some(nested) = k.get(op) && !nested.as_object().is_some_and(Map::is_empty) {
        return Err(ShimError::unsupported(format!("'{op}'={nested} has unsupported arguments")));
    }
    let Some(nested) = k.get("TRANSFORM_OT_translate") else { return Ok([0.; 3]); };
    let args = nested.as_object().ok_or_else(|| ShimError::value("'TRANSFORM_OT_translate' expects named arguments"))?;
    if let Some((key, value)) = args.iter().find(|(key, _)| *key != "value") {
        return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.{key}'={value} is not supported")));
    }
    let Some(value) = args.get("value") else { return Ok([0.; 3]); };
    let items = value.as_array().filter(|p| p.len() == 3).ok_or_else(|| ShimError::value("'TRANSFORM_OT_translate.value' expects three numbers"))?;
    let mut delta = [0.; 3];
    for (out, input) in delta.iter_mut().zip(items) {
        *out = input.as_f64().map(|n| n as f32).filter(|v| v.is_finite()).ok_or_else(|| ShimError::value("'TRANSFORM_OT_translate.value' expects finite numbers"))?;
    }
    if delta == [0.; 3] { return Ok(delta); }
    let (ob, _) = active(e, t)?;
    let world = super::mesh_edit::object_world_dmat4(e, ob)?;
    if world.determinant() == 0. {
        return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.value'={value} cannot be applied to a singular object transform")));
    }
    Ok(world.inverse().transform_vector3(glam::Vec3::from_array(delta).as_dvec3()).as_vec3().to_array())
}

fn apply_move(e: &mut NativeEngine, t: &Targets, delta: [f32; 3], edit: fn([f32; 3]) -> Edit) -> Rna<&'static str> {
    let (data, drawings) = drawings(e, t)?;
    for (layer, drawing) in drawings {
        let local = if delta == [0.; 3] { delta } else { e.gp_layer_local_delta(layer, delta)? };
        e.gp_selection_edit(data, drawing, edit(local))?;
    }
    Ok(FINISHED)
}

fn duplicate<const MOVE: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let delta = if MOVE { translate(e, t, k, "GREASE_PENCIL_OT_duplicate")? } else { [0.; 3] };
    apply_move(e, t, delta, Edit::Duplicate)
}

fn extrude<const MOVE: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let delta = if MOVE { translate(e, t, k, "GREASE_PENCIL_OT_extrude")? } else { [0.; 3] };
    apply_move(e, t, delta, Edit::Extrude)
}

fn subdivide_smooth(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut subdivide = Map::new();
    let mut smooth = Map::new();
    for (member, args, supported) in [
        ("GREASE_PENCIL_OT_stroke_subdivide", &mut subdivide, &["number_cuts", "only_selected"][..]),
        ("GREASE_PENCIL_OT_stroke_smooth", &mut smooth, &["iterations", "factor", "smooth_ends", "keep_shape", "smooth_position", "smooth_radius", "smooth_opacity"][..]),
    ] {
        if let Some(value) = k.get(member) {
            let named = value.as_object().ok_or_else(|| ShimError::value(format!("'{member}' expects named arguments")))?;
            for (key, value) in named {
                if !supported.contains(&key.as_str()) { return Err(ShimError::unsupported(format!("'{member}.{key}'={value} is not supported"))); }
                args.insert(key.clone(), value.clone());
            }
        }
    }
    operator_int(&subdivide, "number_cuts", 1)?;
    operator_bool(&subdivide, "only_selected", true)?;
    operator_int(&smooth, "iterations", 10)?;
    number(&smooth, "factor", 1., 0., 1.)?;
    for key in ["smooth_ends", "keep_shape", "smooth_position", "smooth_radius", "smooth_opacity"] { operator_bool(&smooth, key, false)?; }
    smooth.insert("clip_to_selection".into(), json!(true));
    let (_, drawings) = drawings(e, t)?;
    for (_, drawing) in drawings {
        e.gp_edit_strokes(drawing, "stroke_subdivide", &subdivide)?;
        e.gp_edit_strokes(drawing, "stroke_smooth", &smooth)?;
    }
    Ok(FINISHED)
}

fn toggle<const MODE: i32>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (object, data) = active(e, t)?;
    let old_mode = e.value(object)?.int("mode");
    e.toggle_authored_object_mode(object, MODE, operator_bool(k, "back", false)?)?;
    if MODE == 256 && old_mode != 256 {
        let mut seen = std::collections::HashSet::new();
        for layer in e.gp_nodes(data, None, LAYER)? {
            for frame in e.gp_frames(layer)? {
                if let Some(drawing) = e.gp_frame_drawing(layer, frame)? && seen.insert(drawing) {
                    e.gp_selection_to_curves(drawing)?;
                }
            }
        }
    }
    Ok(FINISHED)
}
