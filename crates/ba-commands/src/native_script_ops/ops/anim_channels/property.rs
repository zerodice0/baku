use super::*;
use std::collections::HashMap;
use std::fmt::Write;

pub(super) fn any(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

pub(super) fn key_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool { area_active(e, t, mode) && t.scene(e).is_ok() }

pub(super) fn button(t: &Targets) -> Option<(Handle, &str, i32)> {
    let pointer = t.member("button_pointer")?;
    let path = t.member_value("button_prop").and_then(|v| v.as_str().or_else(|| v.get("identifier").and_then(Value::as_str)))?;
    let index = t.member_value("button_prop_array_index").and_then(Value::as_i64).and_then(|i| i32::try_from(i).ok()).unwrap_or(-1);
    Some((pointer, path, index))
}

fn current(e: &NativeEngine, scene: Handle) -> Rna<f32> {
    let raw = e.value(scene)?;
    Ok(raw.int("r.cfra") as f32 + raw.float("r.subframe"))
}

fn path_text<'a>(value: ba_blend::Value<'a>, field: &str) -> Option<&'a str> {
    std::str::from_utf8(value.data(field)?.split(|&b| b == 0).next()?).ok()
}

pub(super) fn matches_button(e: &NativeEngine, owner: Handle, path: &str, index: i32) -> Rna<Vec<Handle>> {
    let curves = if e.value(owner)?.ty() == "NlaStrip" { e.collection_items(owner, "fcurves")? }
    else {
        let Some(ad) = e.ptr(owner, "animation_data")? else { return Ok(Vec::new()); };
        let Some(action) = e.action_binding_get(ad, false)? else { return Ok(Vec::new()); };
        animdata_fcurves(e, ad, action)?
    };
    let mut matched = Vec::new();
    for curve in curves {
        let raw = e.value(curve)?;
        if (index < 0 || raw.int("array_index") == i64::from(index)) && e.get_json(curve, "data_path")?.as_str() == Some(path) {
            matched.push(curve);
        }
    }
    Ok(matched)
}

pub(super) fn key_button<const MODE: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let Some((pointer, path, i)) = button(t) else { return Ok(CANCELLED_PASS); };
    let index = if operator_bool(k, "all", true)? { -1 } else { i };
    let scene = t.scene(e)?;
    let frame = current(e, scene)?;
    let (owner, full) = e.editor_button_path(pointer, path)?;
    let strip = e.value(owner)?.ty() == "NlaStrip";
    if MODE == 0 {
        let direct = if strip {
            let curve = matches_button(e, owner, &full, i.max(0))?.into_iter().next();
            let Some(curve) = curve else {
                reports.push("This property cannot be animated as it will not get updated correctly".into());
                return Ok(CANCELLED);
            };
            Some((curve, frame))
        } else {
            driver_curve(e, owner, &full, i)?
                .map(|curve| e.editor_button_driver_input(owner, curve, frame).map(|time| (curve, time)))
                .transpose()?
        };
        if let Some((curve, time)) = direct {
            let values = e.get_json(pointer, path)?;
            let at = e.value(curve)?.int("array_index") as usize;
            let value = values.as_array().and_then(|v| v.get(at)).unwrap_or(&values);
            let (number, flags) = match value {
                Value::Bool(b) => (u8::from(*b) as f32, (1 << 11) | (1 << 12)),
                Value::Number(n) => (n.as_f64().unwrap_or_default() as f32, if n.is_f64() { 0 } else { 1 << 11 }),
                _ => return Ok(CANCELLED),
            };
            let key_type = e.value(scene)?.follow("toolsettings").map_or(0, |ts| ts.int("keyframe_type") as u8);
            e.editor_animation_set_bits(curve, "flag", (1 << 11) | (1 << 12), false)?;
            if flags != 0 { e.editor_animation_set_bits(curve, "flag", flags, true)?; }
            e.fcurve_editor_insert(curve, time, number, key_type)?;
            return Ok(FINISHED);
        }
        if let Some((space_type, space)) = t.area_space(e).filter(|(ty, _)| matches!(*ty, SPACE_ACTION | SPACE_GRAPH)) {
            for curve in editor_curve_channels(e, t, space, space_type, false, false)? { e.fcurve_select_keys(curve, Some(false))?; }
        }
        return Ok(if e.editor_button_key_insert(pointer, path, index, frame)? { FINISHED } else { CANCELLED });
    }
    let mut changed = false;
    if MODE == 1 && !strip {
        changed = e.keyframe_delete(pointer, path, index, Some(f64::from(frame)))?;
    } else {
        for curve in matches_button(e, owner, &full, index)? {
            if MODE == 1 { changed |= e.editor_channel_delete_key(curve, frame, false)?; }
            else {
                let v = e.value(curve)?;
                if v.int("flag") & 8 != 0 || v.follow("grp").is_some_and(|g| g.int("flag") & 4 != 0) { continue; }
                if strip { e.editor_clear_strip_channel(owner, curve)?; }
                else { e.fcurve_remove_disposable(curve)?; }
                changed = true;
            }
        }
    }
    Ok(if changed { FINISHED } else { CANCELLED })
}

fn value_shape(value: &Value) -> bool { value.is_boolean() || value.is_number() || value.as_array().is_some_and(|rows| !rows.is_empty() && rows.iter().all(value_shape)) }

pub(super) fn driver_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some((pointer, path, index)) = button(t) else { return false; };
    if !e.get_json(pointer, path).is_ok_and(|v| value_shape(&v)) { return false; }
    let Ok((owner, full)) = e.editor_button_path(pointer, path) else { return false; };
    e.value(owner).is_ok_and(|r| r.ty() != "NlaStrip" && r.ptr("id.lib") == 0)
        && matches_button(e, owner, &full, index).is_ok_and(|c| c.is_empty())
        && driver_curve(e, owner, &full, index).ok().flatten().is_none()
}

pub(super) fn driver_curve(e: &NativeEngine, owner: Handle, path: &str, index: i32) -> Rna<Option<Handle>> {
    let Some(ad) = e.ptr(owner, "animation_data")? else { return Ok(None); };
    for curve in e.collection_items(ad, "drivers")? {
        let v = e.value(curve)?;
        if v.int("array_index") == i64::from(index.max(0)) && e.get_json(curve, "data_path")?.as_str() == Some(path) {
            return Ok(Some(curve));
        }
    }
    Ok(None)
}

pub(super) fn driver_edit(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if let Some((pointer, prop, index)) = button(t) {
        run.engine.editor_show_driver_panel(pointer, prop, index);
    }
    Ok("INTERFACE")
}

pub(super) fn driver_add(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let e = &mut *run.engine;
    let Some((pointer, path, index)) = button(t) else { return Ok(CANCELLED); };
    let values = e.get_json(pointer, path)?;
    for curve in e.driver_add(pointer, path, index)? {
        let at = e.value(curve)?.int("array_index") as usize;
        let value = values.as_array().and_then(|a| a.get(at)).unwrap_or(&values);
        let text = match value {
            Value::Bool(value) => if *value { "True" } else { "False" }.to_owned(),
            Value::Number(n) if n.is_f64() => {
                let text = format!("{:.3}", n.as_f64().unwrap_or(0.));
                let short = text.trim_end_matches('0').trim_end_matches('.');
                short.to_owned()
            }
            _ => value.to_string(),
        };
        let var = e.driver_variable_new(curve)?;
        e.driver_set_variable_type_name(var, "TRANSFORMS")?;
        e.driver_store_expression(curve, &format!("var + {text}"))?;
        e.fcurve_editor_insert(curve, 0., 0., 0)?;
        e.fcurve_editor_insert(curve, 1., 1., 0)?;
        e.editor_animation_set_bits(curve, "flag", 3, true)?;
        e.set_json(curve, "extrapolation", Value::String("LINEAR".into()))?;
    }
    e.editor_show_driver_panel(pointer, path, index);
    Ok("INTERFACE")
}

pub(super) fn driver_remove(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((pointer, path, index)) = button(t) else { return Ok(CANCELLED); };
    let index = if operator_bool(k, "all", true)? { -1 } else { index };
    Ok(if e.driver_remove(pointer, path, index)? { FINISHED } else { CANCELLED })
}

fn active_set(e: &NativeEngine, scene: Handle) -> Rna<Option<Handle>> {
    if e.value(scene)?.int("active_keyingset") <= 0 { return Ok(None); }
    e.apidata_active_keying_set(scene)
}

pub(super) fn keying_set_button<const ADD: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let Some((pointer, path, index)) = button(t) else { return Ok(CANCELLED_PASS); };
    let (owner, path) = e.editor_button_path(pointer, path)?;
    let scene = t.scene(e)?;
    let active = e.value(scene)?.int("active_keyingset");
    if active < 0 {
        reports.push("Cannot edit a built-in keying set".into());
        return Ok(CANCELLED);
    }
    if ADD {
        if !e.get_json(owner, &path).is_ok_and(|v| value_shape(&v)) { return Ok(CANCELLED); }
        let set = match active_set(e, scene)? {
            Some(set) => set,
            None => e.apidata_keying_set_new(scene, "ButtonKeyingSet", "Button Keying Set")?,
        };
        let i = if operator_bool(k, "all", true)? { -1 } else { i64::from(index.max(0)) };
        e.apidata_keying_path_new(set, owner, &path, i, "KEYINGSET", "")?;
        reports.push(format!("Property added to Keying Set: '{}'", e.value(set)?.string("name")));
    } else {
        let Some(set) = active_set(e, scene)? else { reports.push("No active Keying Set to remove property from".into()); return Ok(CANCELLED); };
        for item in e.collection_items(set, "paths")? {
            let raw = e.value(item)?;
            if raw.ptr("id") == owner.old() && raw.int("groupmode") == 2 && raw.int("array_index") == i64::from(index.max(0))
                && path_text(raw, "rna_path") == Some(&path) {
                e.apidata_keying_path_remove(set, Some(item))?;
                reports.push("Property removed from keying set".into());
                return Ok(FINISHED);
            }
        }
        return Ok(CANCELLED);
    }
    Ok(FINISHED)
}

pub(super) fn export_keying_set(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let filepath = operator_string(k, "filepath", "")?;
    if filepath.is_empty() { return Err(ShimError::value("Filepath not set")); }
    let e = &*run.engine;
    let scene = t.scene(e)?;
    let set = active_set(e, scene)?.ok_or_else(|| ShimError::missing("no active Keying Set"))?;
    let raw = e.value(set)?;
    let quote = |s: &str| serde_json::to_string(s).expect("JSON string");
    let py = |b: bool| if b { "True" } else { "False" };
    let idname = quote(raw.string("idname"));
    let label = quote(raw.string("name"));
    let description = quote(raw.string("description"));
    let keying_flags = raw.int("keyingflag");
    let needed = py(keying_flags & 1 != 0);
    let visual = py(keying_flags & 2 != 0);
    let mut out = format!("# Keying Set: {idname}\nimport bpy\n\nscene = bpy.context.scene\n\n# Keying Set Level declarations\nks = scene.keying_sets.new(idname={idname}, name={label})\nks.bl_description = {description}\n\nks.use_insertkey_needed = {needed}\nks.use_insertkey_visual = {visual}\n\n# ID's that are commonly used\n");
    let paths = e.collection_items(set, "paths")?;
    let mut aliases = HashMap::new();
    for &path in &paths {
        let Some(id) = e.ptr(path, "id")? else { continue; };
        if aliases.contains_key(&id) { continue; }
        let next = aliases.len();
        let raw = e.value(id)?;
        let mut embedded = None;
        if raw.ty() == "bNodeTree" && raw.int("id.flag") & (1 << 10) != 0 {
            let owner_id = [(Kind::Material, "node_tree"), (Kind::Light, "node_tree"), (Kind::World, "node_tree"), (Kind::Scene, "compositing_node_group")];
            for (kind, prop) in owner_id {
                if let Some(owner) = e.items(kind).into_iter().find(|&h| e.ptr(h, prop).is_ok_and(|h| h == Some(id))) {
                    embedded = Some((owner, prop));
                    break;
                }
            }
        }
        let (root, suffix) = embedded.map_or((id, String::new()), |(h, path)| (h, format!(".{path}")));
        let collection = e.data_collection_for_id(root)?;
        let name = quote(e.value(root)?.id_name());
        writeln!(out, "id_{next} = bpy.data.{collection}[{name}]{suffix}").expect("write String");
        aliases.insert(id, next);
    }
    out.push_str("\n# Path Definitions\n");
    for path in paths {
        let raw = e.value(path)?;
        let id = e.ptr(path, "id")?.and_then(|i| aliases.get(&i)).map_or_else(|| "None".to_owned(), |alias| format!("id_{alias}"));
        let path = quote(path_text(raw, "rna_path").unwrap_or(""));
        let index = if raw.int("flag") & 1 != 0 { -1 } else { raw.int("array_index") };
        write!(out, "ksp = ks.paths.add({id}, {path}, index={index}").expect("write String");
        match raw.int("groupmode") {
            0 => write!(out, ", group_method=\"NAMED\", group_name={}", quote(raw.string("group"))).expect("write String"),
            1 => out.push_str(", group_method=\"NONE\""),
            _ => {}
        }
        out.push_str(")\n");
    }
    let jail = run.jail.clone();
    let files = run.commands.files();
    let mut tracked = None;
    let result = jail.write("keying_set_export", filepath, out.as_bytes(), &mut |path| {
        tracked = files.before_write(path)?;
        Ok(())
    });
    if let Some(track) = &tracked { files.after_write(track); }
    let full = result.map_err(|err| ShimError::invalid(err.to_string()))?.to_string_lossy().into_owned();
    if !run.files.contains(&full) { run.files.push(full); }
    Ok(FINISHED)
}

fn builtin_name(index: usize) -> Option<&'static str> { super::super::super::rna::apidata::builtin_keying_set(index) }

pub(super) fn keying_set_active(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let name = operator_string(k, "type", "DEFAULT")?;
    let scene = t.scene(e)?;
    let raw = e.value(scene)?;
    let index = if matches!(name, "DEFAULT" | "__ACTIVE__") { 0 }
    else if let Some(index) = raw.list("keyingsets").position(|set| set.string("idname") == name) { index as i64 + 1 }
    else if let Some(index) = (0..).map_while(builtin_name).position(|n| n == name) { -1 - index as i64 }
    else { return Err(ShimError::value(format!("type={name:?}: keying set not found"))); };
    e.editor_set_active_keying_set(scene, index)?;
    Ok(FINISHED)
}

pub(super) fn insert_menu(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let name = operator_string(k, "type", "DEFAULT")?;
    if !matches!(name, "DEFAULT" | "__ACTIVE__") { return insert_key_by_name(e, k, t, reports); }
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let active = e.value(scene)?.int("active_keyingset");
    if t.invoked() && (operator_bool(k, "always_prompt", false)? || active == 0) { return Ok("INTERFACE"); }
    if active == 0 { return Err(ShimError::value("No active Keying Set")); }
    insert_key_by_name(e, &Map::from_iter([("type".into(), Value::String("__ACTIVE__".into()))]), t, reports)
}

pub(super) fn delete_set<const BY_NAME: bool>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let name = operator_string(k, "type", if BY_NAME { "" } else { "DEFAULT" })?;
    let use_active = name == "__ACTIVE__" || !BY_NAME && name == "DEFAULT";
    let active = if use_active { e.value(scene)?.int("active_keyingset") } else { 0 };
    if active == 0 && use_active && !BY_NAME { return Err(ShimError::value("No active Keying Set")); }
    let name = if active > 0 { "__ACTIVE__" } else if active < 0 { builtin_name(active.unsigned_abs() as usize - 1).unwrap_or("") } else { name };
    if e.native_apply_absolute_keying_set(scene, name, false)?.is_some() { return Ok(FINISHED); }
    let path_set: [bool; 3] = match name {
        "BUILTIN_KSI_Location" | "Location" => [true, false, false],
        "BUILTIN_KSI_Rotation" | "Rotation" => [false, true, false],
        "BUILTIN_KSI_Scaling" | "Scaling" => [false, false, true],
        "BUILTIN_KSI_LocRot" | "Location & Rotation" => [true, true, false],
        "BUILTIN_KSI_LocRotScale" | "LocRotScale" => [true, true, true],
        _ => return Err(ShimError::value(format!("Keying set '{name}' not found"))),
    };
    let frame = f64::from(current(e, scene)?);
    let active = t.active(e);
    let pose = active.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("mode") & (1 << 6) != 0));
    let subjects = if pose {
        e.ptr(active.unwrap(), "pose")?.map(|p| e.collection_items(p, "bones")).transpose()?.unwrap_or_default()
            .into_iter().filter(|&h| e.value(h).is_ok_and(|v| v.int("flag") & (1 << 6) != 0)).collect()
    } else { t.selected(e)? };
    for subject in subjects {
        let mode = e.value(subject)?.int("rotmode");
        let rotation = match mode { 0 => "rotation_quaternion", -1 => "rotation_axis_angle", _ => "rotation_euler" };
        for (select, path) in path_set.into_iter().zip(["location", rotation, "scale"]) {
            if select { e.keyframe_delete(subject, path, -1, Some(frame))?; }
        }
    }
    Ok(FINISHED)
}

pub(super) fn vse_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.sequencer_scene.or_else(|| t.area_space(e).filter(|(ty, _)| *ty == 8).and_then(|_| t.scene(e).ok()))
        .and_then(|sc| e.value(sc).ok()).is_some_and(|v| v.ptr("id.lib") == 0)
}

pub(super) fn vse_key<const CLEAR: bool>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.sequencer_scene.map_or_else(|| t.scene(e), Ok)?;
    let frame = current(e, scene)?;
    let selection = if let Some(items) = t.member_list("selected_strips").or_else(|| t.member_list("selected_sequences")) { items.to_vec() }
    else if let Some(editing) = e.ptr(scene, "sequence_editor")? {
        let metas = e.collection_items(editing, "meta_stack")?;
        let parent = metas.last().and_then(|&m| e.ptr(m, "parseq").ok().flatten()).unwrap_or(editing);
        e.collection_items(parent, "strips")?.into_iter().filter(|&s| e.value(s).is_ok_and(|v| v.int("flag") & 1 != 0)).collect()
    } else { Vec::new() };
    let mut strips = HashSet::new();
    for strip in selection {
        let (_, path) = e.editor_button_path(strip, "blend_alpha")?;
        if let Some((prefix, _)) = path.rsplit_once('.') { strips.insert(prefix.to_owned()); }
    }
    if strips.is_empty() { reports.push("No strips selected".into()); return Ok(CANCELLED); }
    let binding = e.ptr(scene, "animation_data")?;
    let Some((ad, action)) = binding.and_then(|ad| e.action_binding_get(ad, false).ok().flatten().map(|a| (ad, a))) else {
        return Err(ShimError::value("Scene has no animation data or active action"));
    };
    let mut changed = false;
    for curve in animdata_fcurves(e, ad, action)? {
        let data = e.get_json(curve, "data_path")?;
        let Some(path) = data.as_str() else { continue; };
        if !strips.iter().any(|p| path.starts_with(p)) { continue; }
        if CLEAR { e.fcurve_remove_disposable(curve)?; changed = true; }
        else { changed |= e.editor_channel_delete_key(curve, frame, true)?; }
    }
    Ok(if changed { FINISHED } else { CANCELLED })
}
