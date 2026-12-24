use super::*;

pub(super) const PLAIN: &[(&str, Plain)] = &[("gpencil", dispatch)];

fn index(args: &[HostValue], i: usize) -> Rna<i32> {
    let n = number(args, i)?;
    if n.fract() != 0. || !(f64::from(i32::MIN)..=f64::from(i32::MAX)).contains(&n) {
        return Err(ShimError::range("Grease Pencil integer argument"));
    }
    Ok(n as i32)
}
fn flag(args: &[HostValue], i: usize) -> bool {
    matches!(args.get(i), Some(HostValue::Bool(true)))
}
fn sequence(args: &[HostValue], i: usize) -> Rna<Option<Vec<usize>>> {
    let Some(value) = args
        .get(i)
        .filter(|v| !matches!(v, HostValue::Null | HostValue::Undefined))
    else {
        return Ok(None);
    };
    let value = to_json(value)?;
    Ok(Some(
        value
            .as_array()
            .filter(|v| v.len() <= 65_536)
            .ok_or_else(|| ShimError::value("expected a bounded array of indices or sizes"))?
            .iter()
            .map(|v| {
                v.as_u64()
                    .and_then(|n| usize::try_from(n).ok())
                    .ok_or_else(|| ShimError::range("Grease Pencil index or size"))
            })
            .collect::<Rna<_>>()?,
    ))
}
fn optional_record(run: &Run<'_>, args: &[HostValue], i: usize) -> Rna<Option<Handle>> {
    match reference_of(run, args.get(i))? {
        Some(RnaRef::Record(h)) => Ok(Some(h)),
        None => Ok(None),
        _ => Err(ShimError::value("expected a record")),
    }
}
fn dispatch(args: Vec<HostValue>) -> Host {
    step("GreasePencil", |run| {
        let op = text(&args, 0)?;
        let handle = run.refs.record(number(&args, 1)?)?;
        let j = |i| args.get(i).map_or(Ok(Value::Null), to_json);
        let read = |v: Value| Ok(HostValue::from_json(&v));
        let write = |run: &mut Run<'_>| {
            run.touched = true;
            Ok(HostValue::Undefined)
        };
        match op.as_str() {
            "get" => read(run.engine.gp_get(handle, &text(&args, 2)?)?),
            "set" => {
                run.engine.gp_set(handle, &text(&args, 2)?, &j(3)?)?;
                write(run)
            }
            "ptr" => Ok(run
                .engine
                .gp_ptr_get(handle, &text(&args, 2)?)?
                .map_or(HostValue::Null, |h| wrap_record(run, h))),
            "ptr_set" => {
                let h = optional_record(run, &args, 3)?;
                run.engine.gp_ptr_set(handle, &text(&args, 2)?, h)?;
                write(run)
            }
            "effects" => Ok(HostValue::array(
                run.engine
                    .gp_effects(handle)?
                    .into_iter()
                    .map(|h| wrap_record(run, h)),
            )),
            "effect_new" => {
                let fx = run
                    .engine
                    .gp_add_effect(handle, &text(&args, 2)?, &text(&args, 3)?)?;
                run.touched = true;
                Ok(wrap_record(run, fx))
            }
            "effect_remove" => {
                let fx = record_of(run, args.get(2))?;
                run.engine.gp_remove_effect(handle, fx)?;
                write(run)
            }
            "effect_clear" => {
                run.engine.gp_clear_effects(handle)?;
                write(run)
            }
            "material_init" => {
                run.engine.gp_material_init(handle)?;
                write(run)
            }
            "material_remove" => {
                run.engine.gp_material_remove(handle)?;
                write(run)
            }
            "materials" => Ok(HostValue::array(
                run.engine
                    .gp_materials(handle)?
                    .into_iter()
                    .map(|h| h.map_or(HostValue::Null, |h| wrap_record(run, h))),
            )),
            "material_edit" => {
                let mat = optional_record(run, &args, 3)?;
                let i = if let Some(HostValue::Number(_)) = args.get(4) {
                    index(&args, 4)?
                } else {
                    0
                };
                run.engine
                    .gp_edit_material(handle, &text(&args, 2)?, mat, i as usize)?;
                write(run)
            }
            "nodes" => {
                let nodes = run.engine.gp_nodes(
                    handle,
                    optional_record(run, &args, 3)?,
                    &text(&args, 2)?,
                )?;
                Ok(HostValue::array(
                    nodes.into_iter().map(|h| wrap_record(run, h)),
                ))
            }
            "active" => Ok(run
                .engine
                .gp_active_node(handle, flag(&args, 2))?
                .map_or(HostValue::Null, |h| wrap_record(run, h))),
            "set_active" => {
                let node = optional_record(run, &args, 2)?;
                run.engine.gp_set_active(handle, node)?;
                write(run)
            }
            "node_new" => {
                let parent = optional_record(run, &args, 4)?;
                let h = run.engine.gp_add_node(
                    handle,
                    &text(&args, 2)?,
                    flag(&args, 3),
                    parent,
                    flag(&args, 5),
                )?;
                run.touched = true;
                Ok(wrap_record(run, h))
            }
            "node_remove" => {
                run.engine.gp_remove_node(handle, flag(&args, 2))?;
                write(run)
            }
            "node_move" => {
                let parent = optional_record(run, &args, 3)?;
                run.engine.gp_move_node(handle, &text(&args, 2)?, parent)?;
                write(run)
            }
            "owner" => {
                let id = run.engine.gp_id(handle)?;
                Ok(wrap_record(run, id))
            }
            "masks" => Ok(HostValue::array(
                run.engine
                    .gp_masks(handle)?
                    .into_iter()
                    .map(|h| wrap_record(run, h)),
            )),
            "mask_new" => {
                let target = record_of(run, args.get(2))?;
                let h = run.engine.gp_add_mask(handle, target)?;
                run.touched = true;
                Ok(wrap_record(run, h))
            }
            "mask_remove" => {
                let mask = record_of(run, args.get(2))?;
                run.engine.gp_remove_mask(handle, mask)?;
                write(run)
            }
            "frames" => read(json!(run.engine.gp_frames(handle)?)),
            "frame_at" => read(json!(run.engine.gp_frame_at(handle, index(&args, 2)?)?)),
            "drawing" => Ok(run
                .engine
                .gp_frame_drawing(handle, index(&args, 2)?)?
                .map_or(HostValue::Null, |h| wrap_record(run, h))),
            "frame_get" => read(run.engine.gp_frame_property(
                handle,
                index(&args, 2)?,
                &text(&args, 3)?,
            )?),
            "frame_set" => {
                run.engine
                    .gp_set_frame(handle, index(&args, 2)?, &text(&args, 3)?, &j(4)?)?;
                write(run)
            }
            "frame_edit" => {
                let op = text(&args, 2)?;
                let n = index(&args, 3)?;
                let other = if matches!(op.as_str(), "copy" | "move") {
                    index(&args, 4)?
                } else {
                    n
                };
                run.engine
                    .gp_edit_frame(handle, &op, n, other, flag(&args, 5))?;
                write(run)
            }
            "offsets" => read(json!(run.engine.gp_offsets(handle)?)),
            "attributes" => read(run.engine.gp_attribute_list(handle)?),
            "attribute_new" => {
                let name = run.engine.gp_attribute_new(
                    handle,
                    &text(&args, 2)?,
                    &text(&args, 3)?,
                    &text(&args, 4)?,
                )?;
                run.touched = true;
                Ok(HostValue::from(name))
            }
            "attribute_remove" => {
                run.engine.gp_attribute_remove(handle, &text(&args, 2)?)?;
                write(run)
            }
            "element" | "element_set" => {
                let domain = match index(&args, 2)? {
                    -1 => None,
                    0 => Some(0),
                    4 => Some(4),
                    _ => return Err(ShimError::value("invalid attribute domain")),
                };
                let name = text(&args, 3)?;
                let i = index(&args, 4)? as usize;
                if op == "element" {
                    read(run.engine.gp_element(handle, domain, &name, i)?)
                } else {
                    run.engine
                        .gp_set_element(handle, domain, &name, i, &j(5)?)?;
                    write(run)
                }
            }
            "strokes" => {
                let method = text(&args, 2)?;
                run.engine.gp_strokes(
                    handle,
                    &method,
                    sequence(&args, 3)?.as_deref().unwrap_or(&[]),
                    sequence(&args, 4)?.as_deref(),
                )?;
                write(run)
            }
            "set_types" => {
                run.engine.gp_set_curve_types(
                    handle,
                    &text(&args, 2)?,
                    sequence(&args, 3)?.as_deref(),
                )?;
                write(run)
            }
            _ => Err(ShimError::missing(format!("Grease Pencil RNA: {op}"))),
        }
    })
}
