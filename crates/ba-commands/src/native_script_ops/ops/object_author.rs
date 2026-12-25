use super::{Op, Placement, Rna, Targets, choice, duplicate, number, object_edit::editable_selection, vector3};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use serde_json::{Map, Value, json};

const PLACEMENT: &[&str] = &["align", "location", "rotation", "scale"];
pub(super) const OPS: &[Op] = &[
    Op { id: "object.add", keys: &["radius", "type", "enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: |e, a, _, _| add(e, a, "") },
    Op { id: "object.add_named", keys: &["linked", "name", "session_uid", "matrix", "drop_x", "drop_y"], poll: scene, run: |e, a, _, _| add_named(e, a) },
    Op { id: "object.data_instance_add", keys: &["name", "session_uid", "type", "align", "location", "rotation", "scale", "drop_x", "drop_y"], poll: scene, run: |e, a, _, _| add_instance(e, a) },
    Op { id: "object.forcefield_toggle", keys: &[], poll: active, run: |e, _, t, _| toggle_force(e, t) },
    Op { id: "object.modifier_copy", keys: &["modifier", "use_selected_objects"], poll: active, run: |e, a, t, _| copy_modifier(e, a, t) },
    Op { id: "object.track_clear", keys: &["type"], poll: active, run: |e, a, t, _| track_clear(e, a, t) },
    Op { id: "object.speaker_add", keys: &["enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: |e, a, _, _| add(e, a, "SPEAKER") },
    Op { id: "object.volume_add", keys: PLACEMENT, poll: scene, run: |e, a, _, _| add(e, a, "VOLUME") },
    Op { id: "object.lightprobe_add", keys: &["type", "radius", "enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: |e, a, _, _| add(e, a, "LIGHT_PROBE") },
    Op { id: "object.editmode_toggle", keys: &[], poll: |e, t, _| t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0 && matches!(v.int("type"), 1 | 2 | 3 | 4 | 5 | 22 | 25 | 30))), run: |_, _, _, _| unreachable!("mode operators are dispatched in the script context") },
    Op { id: "object.duplicate_move", keys: &["OBJECT_OT_duplicate", "TRANSFORM_OT_translate"], poll: scene, run: |e, a, t, _| duplicate_move(e, a, t, false) },
    Op { id: "object.duplicate_move_linked", keys: &["OBJECT_OT_duplicate", "TRANSFORM_OT_translate"], poll: scene, run: |e, a, t, _| duplicate_move(e, a, t, true) },
    Op { id: "object.constraint_add", keys: &["type"], poll: active, run: |e, a, t, _| add_constraint(e, a, t, false) },
    Op { id: "object.constraint_add_with_targets", keys: &["type"], poll: active, run: |e, a, t, _| add_constraint(e, a, t, true) },
    Op { id: "object.constraints_clear", keys: &[], poll: active, run: |e, _, t, _| {
        for ob in editable_selection(e, t)? {
            for constraint in e.constraints(ob)? { e.remove_constraint(ob, constraint)?; }
        }
        Ok("FINISHED")
    } },
    Op { id: "object.constraints_copy", keys: &[], poll: active, run: |e, _, t, _| link_data(e, t, "CONSTRAINTS") },
    Op { id: "object.modifiers_copy_to_selected", keys: &[], poll: active, run: |e, _, t, _| link_data(e, t, "MODIFIERS") },
    Op { id: "object.make_links_data", keys: &["type"], poll: active, run: |e, a, t, _| {
        let kind = choice(a, "type", "OBDATA", &["OBDATA", "MATERIAL", "ANIMATION", "GROUPS", "DUPLICOLLECTION", "FONTS", "MODIFIERS", "CONSTRAINTS", "EFFECTS", "LIGHT_LINKING", "SHADOW_LINKING"])?;
        link_data(e, t, kind)
    } },
    Op { id: "object.track_set", keys: &["type"], poll: active, run: |e, a, t, _| track(e, a, t) },
    Op { id: "object.make_single_user", keys: &["type", "object", "obdata", "material", "animation", "obdata_animation"], poll: scene, run: make_single_user },
    Op { id: "object.make_local", keys: &["type"], poll: scene, run: |e, a, t, _| {
        let kind = choice(a,"type","SELECT_OBJECT",&["SELECT_OBJECT","SELECT_OBDATA","SELECT_OBDATA_MATERIAL","ALL"])?;
        let collection = current_collection(e)?;
        e.make_object_local(&t.selected(e)?,collection,kind)?;
        Ok("FINISHED")
    } },
    Op { id: "object.reset_override_library", keys: &[], poll: override_poll, run: |e, _, t, _| {
        for object in t.selected(e)? { e.reset_object_library_override(object,false)?; }
        Ok("FINISHED")
    } },
    Op { id: "object.clear_override_library", keys: &[], poll: override_poll, run: |e, _, t, _| {
        for object in t.selected(e)?.into_iter().rev() { e.clear_object_library_override(object)?; }
        Ok("FINISHED")
    } },
];

fn override_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.active(e).is_some_and(|ob| {
        e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0 && v.ptr("id.override_library") != 0)
            && t.selected(e).is_ok_and(|selected| selected.contains(&ob))
    })
}

fn make_single_user(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    use ba_core::dom::SingleUserOptions;

    let all = choice(a, "type", "SELECTED_OBJECTS", &["SELECTED_OBJECTS", "ALL"])? == "ALL";
    let options = SingleUserOptions {
        objects: flag(a, "object", false)?,
        data: flag(a, "obdata", false)?,
        materials: flag(a, "material", false)?,
        animation: flag(a, "animation", false)?,
        data_animation: flag(a, "obdata_animation", false)?,
    };
    let scene = e.active_scene()?;
    let selected = if all { None } else { Some(t.selected(e)?) };
    e.make_single_user(scene, selected.as_deref(), options)?;
    Ok("FINISHED")
}

pub(super) fn flag(a: &Map<String, Value>, name: &str, default: bool) -> Rna<bool> {
    a.get(name).map_or(Ok(default), |v| v.as_bool().ok_or_else(|| ShimError::value(format!("'{name}' expects a boolean"))))
}

pub(super) fn text<'a>(a: &'a Map<String, Value>, name: &str, default: &'a str) -> Rna<&'a str> {
    a.get(name).map_or(Ok(default), |v| v.as_str().ok_or_else(|| ShimError::value(format!("'{name}' expects a string"))))
}

fn scene(e: &NativeEngine, _: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && e.active_scene().is_ok()
}

pub(super) fn active(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0))
}

pub(super) fn mesh_submode(value: &Value) -> Rna<u8> {
    let modes = value.as_array().ok_or_else(|| ShimError::value(format!("mesh_select_mode={value}: expected an array of VERT, EDGE and FACE")))?;
    modes.iter().try_fold(0, |mask, item| Ok(mask | match item.as_str() {
        Some("VERT") => 1,
        Some("EDGE") => 2,
        Some("FACE") => 4,
        _ => return Err(ShimError::value(format!("mesh_select_mode={value}: unknown value {item}"))),
    }))
}

pub(super) fn require_active(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    t.active(e).ok_or_else(|| ShimError::missing("active object"))
}

pub(super) fn current_collection(e: &NativeEngine) -> Rna<Handle> {
    let active = e.apidata_layer_collection(e.view_layer()?)?;
    if let Some(layer) = active && let Some(collection) = e.ptr(layer, "collection")? {
        return Ok(collection);
    }
    e.ptr(e.active_scene()?, "collection")?.ok_or_else(|| ShimError::missing("scene collection"))
}

pub(super) fn placement(e: &NativeEngine, a: &Map<String, Value>) -> Rna<Placement> {
    let align = choice(a, "align", "WORLD", &["WORLD", "VIEW", "CURSOR"])?;
    if align == "VIEW" {
        return Err(ShimError::unsupported("align=VIEW requires a 3D view"));
    }
    let cursor = e.value(e.active_scene()?)?;
    let location = vector3(a, "location")?.or_else(|| Some(json!(cursor.floats::<3>("cursor.location"))));
    let rotation = vector3(a, "rotation")?.or_else(|| (align == "CURSOR").then(|| json!(cursor.floats::<3>("cursor.rotation_euler"))));
    let scale = vector3(a, "scale")?.filter(|v| v.as_array().is_some_and(|a| a.iter().any(|x| x.as_f64() != Some(0.0))));
    Ok(Placement { location, rotation, scale, matrix: None, enter_editmode: flag(a, "enter_editmode", false)? })
}

pub(super) fn place(e: &mut NativeEngine, name: &str, data: Option<Handle>, p: &Placement) -> Rna<Handle> {
    let collection = current_collection(e)?;
    let ob = e.create_unlinked_object(name, data)?;
    e.link_object(collection, ob)?;
    for (key, value) in [("location", &p.location), ("rotation_euler", &p.rotation), ("scale", &p.scale)] {
        if let Some(value) = value { e.set_json(ob, key, value.clone())?; }
    }
    e.select(&[ob], Some(ob))?;
    if p.enter_editmode && matches!(e.value(ob)?.int("type"), 1 | 2 | 3 | 4 | 5 | 22 | 25 | 30) {
        e.set_i32(ob, "mode", 1)?;
    }
    Ok(ob)
}

fn add(e: &mut NativeEngine, a: &Map<String, Value>, requested: &str) -> Rna<&'static str> {
    let placement = placement(e, a)?;
    let radius = number(a, "radius", 1.0, 0.0001, super::SIZE_MAX)?;
    let object_type = if requested.is_empty() {
        choice(a, "type", "EMPTY", &["MESH", "CURVE", "SURFACE", "META", "FONT", "CURVES", "POINTCLOUD", "VOLUME", "GREASEPENCIL", "ARMATURE", "LATTICE", "EMPTY", "LIGHT", "LIGHT_PROBE", "CAMERA", "SPEAKER"])?
    } else { requested };
    let (name, kind) = match object_type {
        "MESH" => ("Mesh", Some(Kind::Mesh)),
        "CURVE" => ("Curve", Some(Kind::Curve)),
        "SURFACE" => ("Surface", Some(Kind::Curve)),
        "FONT" => ("Text", Some(Kind::Curve)),
        "META" => ("Mball", Some(Kind::MetaBall)),
        "CURVES" => ("Curves", Some(Kind::Curves)),
        "POINTCLOUD" => ("PointCloud", Some(Kind::PointCloud)),
        "VOLUME" => ("Volume", Some(Kind::Volume)),
        "GREASEPENCIL" => ("Grease Pencil", Some(Kind::GreasePencil)),
        "ARMATURE" => ("Armature", Some(Kind::Armature)),
        "LATTICE" => ("Lattice", Some(Kind::Lattice)),
        "LIGHT" => ("Light", Some(Kind::Light)),
        "CAMERA" => ("Camera", Some(Kind::Camera)),
        "SPEAKER" => ("Speaker", Some(Kind::Speaker)),
        "LIGHT_PROBE" if requested.is_empty() => ("LightProbe", Some(Kind::LightProbe)),
        "LIGHT_PROBE" => (match choice(a, "type", "SPHERE", &["SPHERE", "PLANE", "VOLUME"])? {
            "PLANE" => "Plane", "VOLUME" => "Volume", _ => "Sphere",
        }, Some(Kind::LightProbe)),
        _ => ("Empty", None),
    };
    let data = match kind {
        Some(Kind::Curve) => Some(e.legacy_curve_new(name, object_type)?),
        Some(kind) => Some(e.create(kind, name)?),
        None => None,
    };
    if requested == "LIGHT_PROBE" && let Some(data) = data {
        e.set_light_probe_subtype(data, name)?;
    }
    let ob = place(e, name, data, &placement)?;
    if kind.is_none() { e.set_f64(ob, "empty_display_size", f64::from(radius))?; }
    if requested == "LIGHT_PROBE" && placement.scale.is_none() {
        e.set_vec(ob, "scale", &[radius; 3])?;
    }
    Ok("FINISHED")
}

pub(super) fn reject_view_drop(a: &Map<String, Value>) -> Rna<()> {
    for key in ["drop_x", "drop_y"] {
        if let Some(value) = a.get(key) && value.as_i64() != Some(-1) {
            return Err(ShimError::unsupported(format!("{key}={value}: a viewport drop coordinate requires a 3D view")));
        }
    }
    Ok(())
}

pub(super) fn session_id(e: &NativeEngine, a: &Map<String, Value>, kind: Kind) -> Rna<Option<Handle>> {
    let Some(value) = a.get("session_uid") else { return Ok(None); };
    let uid = value.as_u64().filter(|&n| n <= (1_u64 << 53) - 1)
        .ok_or_else(|| ShimError::value(format!("session_uid={value}: expected an exactly representable unsigned integer")))?;
    if uid == 0 { return Ok(None); }
    let mut matches = e.items(kind).into_iter().filter(|id| id.session_uid() == uid);
    let id = matches.next().ok_or_else(|| ShimError::unsupported(format!(
        "session_uid={uid}: data-block is not loaded in this session"
    )))?;
    if matches.next().is_some() {
        return Err(ShimError::unsupported(format!("session_uid={uid}: more than one data-block matches")));
    }
    Ok(Some(id))
}

fn named_id(e: &NativeEngine, a: &Map<String, Value>, kind: Kind) -> Rna<Handle> {
    if let Some(id) = session_id(e, a, kind)? { return Ok(id); }
    let name = text(a, "name", "")?;
    e.find(kind, name)
}

fn add_named(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    reject_view_drop(a)?;
    let source = named_id(e, a, Kind::Object)?;
    let linked = flag(a, "linked", false)?;
    let copy = e.copy_id(source)?;
    if !linked && let Some(data) = e.ptr(copy, "data")? {
        let new_data = e.copy_id(data)?;
        e.set_ptr(copy, "data", Some(new_data))?;
    }
    let collection = current_collection(e)?;
    e.link_object(collection, copy)?;
    if let Some(matrix) = a.get("matrix") {
        let mut transform = [0.0f32; 16];
        let invalid = || ShimError::value("'matrix' expects a 4×4 array of finite numbers");
        let rows = matrix.as_array().filter(|a| a.len() == 4).ok_or_else(invalid)?;
        for (y, row) in rows.iter().enumerate() {
            let row = row.as_array().filter(|r| r.len() == 4).ok_or_else(invalid)?;
            for (x, cell) in row.iter().enumerate() {
                transform[x * 4 + y] = cell.as_f64().filter(|n| n.is_finite() && n.abs() <= f32::MAX as f64).ok_or_else(invalid)? as f32;
            }
        }
        e.set_vec(copy, "matrix_world", &transform)?;
    }
    e.select(&[copy], Some(copy))?;
    Ok("FINISHED")
}

fn add_instance(e: &mut NativeEngine, a: &Map<String, Value>) -> Rna<&'static str> {
    reject_view_drop(a)?;
    let kind = match text(a, "type", "ACTION")? {
        "ARMATURE" => Kind::Armature, "CAMERA" => Kind::Camera, "CURVE" | "FONT" => Kind::Curve,
        "CURVES" => Kind::Curves, "GREASEPENCIL" | "GREASEPENCIL_V3" => Kind::GreasePencil,
        "LATTICE" => Kind::Lattice, "LIGHT" => Kind::Light, "LIGHT_PROBE" => Kind::LightProbe,
        "MESH" => Kind::Mesh, "META" => Kind::MetaBall, "POINTCLOUD" => Kind::PointCloud,
        "SPEAKER" => Kind::Speaker, "VOLUME" => Kind::Volume,
        kind => return Err(ShimError::unsupported(format!("type={kind}: this data-block kind cannot be instanced as an object"))),
    };
    let data = named_id(e, a, kind)?;
    let name = e.value(data)?.id_name().to_owned();
    let place_at = placement(e, a)?;
    place(e, &name, Some(data), &place_at)?;
    Ok("FINISHED")
}

fn toggle_force(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    if let Some(field) = e.ptr(object, "field")? {
        let kind = if e.value(field)?.int("forcefield") == 0 { "FORCE" } else { "NONE" };
        e.set_str(field, "type", kind)?;
    } else {
        e.rigid_field_add(object, 1)?;
    }
    Ok("FINISHED")
}

fn copy_modifier(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let active = require_active(e, t)?;
    let name = text(a, "modifier", "")?;
    let selected = flag(a, "use_selected_objects", false)?;
    let targets = if selected { editable_selection(e, t)? } else { vec![active] };
    for target in targets {
        let modifier = if name.is_empty() { e.active_modifier(target)? } else { e.find_modifier(target, name).ok() };
        if let Some(modifier) = modifier {
            e.copy_modifier_to_object(target, modifier, target)?;
        }
    }
    Ok("FINISHED")
}

fn track_clear(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let keep = choice(a, "type", "CLEAR", &["CLEAR", "CLEAR_KEEP_TRANSFORM"])? == "CLEAR_KEEP_TRANSFORM";
    for object in editable_selection(e, t)? {
        let mut evaluated = None;
        for c in e.constraints(object)? {
            if !matches!(e.value(c)?.int("type"), 2 | 13 | 18) { continue; }
            if keep && evaluated.is_none() { evaluated = Some(super::object_transform::matrix(e, object, "matrix_world")?); }
            e.remove_constraint(object, c)?;
        }
        if let Some(world) = evaluated { e.set_vec(object, "matrix_world", &world.to_cols_array())?; }
    }
    Ok("FINISHED")
}

fn duplicate_move(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, default_linked: bool) -> Rna<&'static str> {
    let subset = |name| a.get(name).map(|v| v.as_object().ok_or_else(|| ShimError::value(format!("'{name}' expects an object")))).transpose();
    let dup = subset("OBJECT_OT_duplicate")?;
    let linked = if let Some(dup) = dup {
        if let Some((key, value)) = dup.iter().find(|(key, _)| *key != "linked") {
            return Err(ShimError::unsupported(format!("OBJECT_OT_duplicate.{key}={value}")));
        }
        flag(dup, "linked", default_linked)?
    } else { default_linked };
    let translation = subset("TRANSFORM_OT_translate")?.map(|args| {
        if let Some((key, value)) = args.iter().find(|(key, _)| *key != "value") {
            return Err(ShimError::unsupported(format!("TRANSFORM_OT_translate.{key}={value}")));
        }
        vector3(args, "value")
    }).transpose()?.flatten();
    let mut copies = Vec::new();
    let status = duplicate(e, linked, t, translation.as_ref().map(|_| &mut copies))?;
    if let Some(delta) = translation {
        let array = delta.as_array().unwrap();
        let delta = glam::Vec3::from_array(std::array::from_fn(|i| array[i].as_f64().unwrap() as f32));
        let mut changes = Vec::new();
        let copied: std::collections::HashSet<_> = copies.iter().copied().collect();
        for ob in copies {
            let mut parent = e.ptr(ob, "parent")?;
            let mut inherits = false;
            while let Some(ancestor) = parent {
                if copied.contains(&ancestor) { inherits = true; break; }
                parent = e.ptr(ancestor, "parent")?;
            }
            if inherits { continue; }
            let mut world = super::object_transform::matrix(e, ob, "matrix_world")?;
            world.w_axis += delta.extend(0.0);
            changes.push((ob, world));
        }
        for (ob, world) in changes { e.set_vec(ob, "matrix_world", &world.to_cols_array())?; }
    }
    Ok(status)
}

fn constraint_name(kind: &str) -> Rna<&'static str> {
    Ok(match kind {
        "CAMERA_SOLVER" => "Camera Solver", "FOLLOW_TRACK" => "Follow Track", "OBJECT_SOLVER" => "Object Solver",
        "COPY_LOCATION" => "Copy Location", "COPY_ROTATION" => "Copy Rotation", "COPY_SCALE" => "Copy Scale",
        "COPY_TRANSFORMS" => "Copy Transforms", "LIMIT_DISTANCE" => "Limit Distance", "LIMIT_LOCATION" => "Limit Location",
        "LIMIT_ROTATION" => "Limit Rotation", "LIMIT_SCALE" => "Limit Scale", "MAINTAIN_VOLUME" => "Maintain Volume",
        "TRANSFORM" => "Transformation", "TRANSFORM_CACHE" => "Transform Cache", "CLAMP_TO" => "Clamp To",
        "DAMPED_TRACK" => "Damped Track", "IK" => "IK", "LOCKED_TRACK" => "Locked Track", "SPLINE_IK" => "Spline IK",
        "STRETCH_TO" => "Stretch To", "TRACK_TO" => "Track To", "ACTION" => "Action", "ARMATURE" => "Armature",
        "CHILD_OF" => "Child Of", "FLOOR" => "Floor", "FOLLOW_PATH" => "Follow Path", "PIVOT" => "Pivot",
        "SHRINKWRAP" => "Shrinkwrap", "GEOMETRY_ATTRIBUTE" => "Geometry Attribute",
        _ => return Err(ShimError::unsupported(format!("type={kind}: unsupported object constraint"))),
    })
}

fn add_constraint(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, with_targets: bool) -> Rna<&'static str> {
    let kind = text(a, "type", "")?;
    if kind.is_empty() { return Ok("CANCELLED"); }
    let name = constraint_name(kind)?;
    if matches!(kind, "IK" | "SPLINE_IK") {
        return Err(ShimError::unsupported(format!("type={kind} requires a pose bone")));
    }
    let ob = require_active(e, t)?;
    let handle = e.create_constraint(ob, kind, name)?;
    if with_targets {
        let targets = t.selected(e)?;
        if kind == "ARMATURE" {
            for target in targets.into_iter().filter(|target| *target != ob) {
                if e.value(target)?.int("type") == 25 {
                    let item = e.create_constraint_target(handle)?;
                    e.set_ptr(item, "target", Some(target))?;
                }
            }
        } else if e.constraint_accepts_target(handle)? {
            let required = match kind { "SHRINKWRAP" => Some(1), "FOLLOW_PATH" | "CLAMP_TO" => Some(2), _ => None };
            let target = targets.into_iter().find(|&target| target != ob && required.is_none_or(|kind| e.value(target).is_ok_and(|v| v.int("type") == kind)));
            if let Some(target) = target {
                e.set_ptr(handle, "target", Some(target))?;
            } else if required.is_none() {
                let mut selection = e.selected_objects()?;
                let position = super::object_transform::matrix(e, ob, "matrix_world")?.w_axis.truncate();
                let empty = e.create_unlinked_object("Empty", None)?;
                e.link_object(current_collection(e)?, empty)?;
                e.set_vec(empty, "location", &position.to_array())?;
                selection.push(empty);
                let active = e.active_object();
                e.select(&selection, active)?;
                e.set_ptr(handle, "target", Some(empty))?;
            }
        }
    }
    e.set_active_object_constraint(ob, handle)?;
    Ok("FINISHED")
}

fn track(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let kind = match choice(a, "type", "DAMPTRACK", &["DAMPTRACK", "TRACKTO", "LOCKTRACK"])? {
        "TRACKTO" => "TRACK_TO", "LOCKTRACK" => "LOCKED_TRACK", _ => "DAMPED_TRACK",
    };
    let target = require_active(e, t)?;
    for ob in editable_selection(e, t)? {
        if ob == target { continue; }
        let handle = e.create_constraint(ob, kind, "AutoTrack")?;
        e.set_ptr(handle, "target", Some(target))?;
        e.set_active_object_constraint(ob, handle)?;
    }
    Ok("FINISHED")
}

fn link_data(e: &mut NativeEngine, t: &Targets, kind: &str) -> Rna<&'static str> {
    let source = require_active(e, t)?;
    let data = e.ptr(source, "data")?;
    let source_type = e.value(source)?.int("type");
    for target in editable_selection(e, t)? {
        if target == source { continue; }
        match kind {
            "OBDATA" => {
                if source_type == e.value(target)?.int("type") && let Some(data) = data {
                    e.set_ptr(target, "data", Some(data))?;
                }
            }
            "CONSTRAINTS" => e.replace_object_constraints(source, target)?,
            "MODIFIERS" => {
                if !matches!(e.value(target)?.int("type"), 1..=5 | 22 | 27..=30) { continue; }
                for modifier in e.modifiers(target)? { e.remove_modifier(target, modifier)?; }
                for modifier in e.modifiers(source)? { e.copy_modifier_to_object(source, modifier, target)?; }
            }
            "MATERIAL" => super::object_material::copy_slots(e, source, target)?,
            "GROUPS" => super::collection_author::copy_memberships(e, source, target)?,
            "DUPLICOLLECTION" if source_type == 0 && e.value(target)?.int("type") == 0 => {
                e.set_ptr(target, "instance_collection", e.ptr(source, "instance_collection")?)?;
                e.set_str(target, "instance_type", if e.ptr(source, "instance_collection")?.is_some() { "COLLECTION" } else { "NONE" })?;
            }
            "DUPLICOLLECTION" => continue,
            "LIGHT_LINKING" | "SHADOW_LINKING" => {
                let field = if kind == "LIGHT_LINKING" { "receiver_collection" } else { "blocker_collection" };
                let path = format!("light_linking.{field}");
                e.set_ptr(target, &path, e.ptr(source, &path)?)?;
            }
            _ => return Err(ShimError::unsupported(format!("type={kind}: linking this data is not supported"))),
        }
    }
    Ok("FINISHED")
}
