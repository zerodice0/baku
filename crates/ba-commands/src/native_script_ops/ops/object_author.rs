use super::{Op, Placement, Rna, Targets, choice, duplicate, number, object_edit::editable_selection, vector3};
use ba_core::dom::{Handle, Kind, NativeEngine, ShimError};
use serde_json::{Map, Value, json};

const PLACEMENT: &[&str] = &["align", "location", "rotation", "scale"];
pub(super) const OPS: &[Op] = &[
    Op { id: "object.add", keys: &["radius", "type", "enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: |e, a, t, _| add(e, a, t, "") },
    Op { id: "object.add_named", keys: &["linked", "name", "session_uid", "matrix", "drop_x", "drop_y"], poll: scene, run: |e, a, t, _| add_named(e, a, t) },
    Op { id: "object.data_instance_add", keys: &["name", "session_uid", "type", "align", "location", "rotation", "scale", "drop_x", "drop_y"], poll: scene, run: |e, a, t, _| add_instance(e, a, t) },
    Op { id: "object.forcefield_toggle", keys: &[], poll: active_editable, run: |e, _, t, _| toggle_force(e, t) },
    Op { id: "object.modifier_copy", keys: &["modifier", "use_selected_objects"], poll: |e, t, _| {
        t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0))
    }, run: |e, a, t, _| copy_modifier(e, a, t) },
    Op { id: "object.track_clear", keys: &["type"], poll: active, run: |e, a, t, _| track_clear(e, a, t) },
    Op { id: "object.text_add", keys: &["size", "enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: text_add },
    Op { id: "object.empty_add", keys: &["type", "radius", "align", "location", "rotation", "scale"], poll: scene, run: empty_add },
    Op { id: "object.metaball_add", keys: &["type", "radius", "enter_editmode", "align", "location", "rotation", "scale"], poll: |e, t, _| t.scene(e).is_ok_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0)), run: metaball_add },
    Op { id: "object.speaker_add", keys: &["enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: |e, a, t, _| add(e, a, t, "SPEAKER") },
    Op { id: "object.volume_add", keys: PLACEMENT, poll: scene, run: |e, a, t, _| add(e, a, t, "VOLUME") },
    Op { id: "object.lightprobe_add", keys: &["type", "radius", "enter_editmode", "align", "location", "rotation", "scale"], poll: scene, run: |e, a, t, _| add(e, a, t, "LIGHT_PROBE") },
    Op { id: "object.editmode_toggle", keys: &[], poll: |e, t, _| t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0 && matches!(v.int("type"), 1 | 2 | 3 | 4 | 5 | 22 | 25 | 30))), run: |_, _, _, _| unreachable!("mode operators are dispatched in the script context") },
    Op { id: "object.duplicate_move", keys: &["OBJECT_OT_duplicate", "TRANSFORM_OT_translate"], poll: scene, run: |e, a, t, _| duplicate_move(e, a, t, false) },
    Op { id: "object.duplicate_move_linked", keys: &["OBJECT_OT_duplicate", "TRANSFORM_OT_translate"], poll: scene, run: |e, a, t, _| duplicate_move(e, a, t, true) },
    Op { id: "object.constraint_add", keys: &["type"], poll: constraint_object, run: |e, a, t, _| add_constraint(e, a, t, false) },
    Op { id: "object.constraint_add_with_targets", keys: &["type"], poll: constraint_object, run: |e, a, t, _| add_constraint(e, a, t, true) },
    Op { id: "object.constraints_clear", keys: &[], poll: constraint_local_object, run: |e, _, t, _| {
        for ob in editable_selection(e, t)? {
            for constraint in e.constraints(ob)? { e.remove_constraint(ob, constraint)?; }
        }
        Ok("FINISHED")
    } },
    Op { id: "object.constraints_copy", keys: &[], poll: constraint_object, run: |e, _, t, _| link_data(e, t, "CONSTRAINTS") },
    Op { id: "object.modifiers_copy_to_selected", keys: &[], poll: |e, t, _| t.active(e).is_some_and(|o| {
        e.value(o).is_ok_and(|v| v.ptr("id.lib") == 0 && matches!(v.int("type"), 1..=4 | 22 | 27..=30))
            && e.collection_items(o, "modifiers").is_ok_and(|m| !m.is_empty())
    }), run: |e, _, t, _| link_data(e, t, "MODIFIERS") },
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

fn scene(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.scene(e).is_ok_and(|scene| e.value(scene).is_ok_and(|row| row.ptr("id.lib") == 0))
}

pub(super) fn active(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "OBJECT" && t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0))
}

/// `ED_operator_object_active_editable`: any mode, a visible local active object.
pub(super) fn active_editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0 && ba_blend::scene::object_restrict_bits(v) & 1 == 0))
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

/// `editmode_exit_multi_ex`: adding an object leaves Edit Mode everywhere.
pub(super) fn exit_edit_modes(e: &mut NativeEngine) -> Rna<()> {
    for object in e.items(Kind::Object) {
        let row = e.value(object)?;
        if row.int("mode") != 1 || row.ptr("id.lib") != 0 { continue; }
        if row.int("type") == 1 {
            e.mesh_finish_edit_uv_selection(object)?;
            e.mesh_set_edit_mode(object, 0)?;
        } else {
            e.set_i32(object, "mode", 0)?;
        }
    }
    Ok(())
}

pub(super) fn current_collection(e: &NativeEngine) -> Rna<Handle> {
    let active = e.apidata_layer_collection(e.view_layer()?)?;
    if let Some(layer) = active && let Some(collection) = e.ptr(layer, "collection")? {
        return Ok(collection);
    }
    e.ptr(e.active_scene()?, "collection")?.ok_or_else(|| ShimError::missing("scene collection"))
}

pub(super) fn placement(e: &NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<Placement> {
    placement_aligned(e, a, t, false)
}

pub(super) fn placement_aligned(e: &NativeEngine, a: &Map<String, Value>, t: &Targets, force_view: bool) -> Rna<Placement> {
    let align = choice(a, "align", "WORLD", &["WORLD", "VIEW", "CURSOR"])?;
    let scene = t.scene(e)?;
    let cursor = e.value(scene)?;
    let location = vector3(a, "location")?.or_else(|| Some(json!(cursor.floats::<3>("cursor.location"))));
    let rotation = vector3(a, "rotation")?;
    let rotation = if rotation.is_some() { rotation } else {
        match if force_view { "VIEW" } else { align } {
            "CURSOR" => {
                let transform: [f32; 16] = serde_json::from_value(e.get_json(scene, "cursor.matrix")?)
                    .map_err(|err| ShimError::value(err.to_string()))?;
                let (_, q, _) = glam::Mat4::from_cols_array(&transform).to_scale_rotation_translation();
                Some(json!(q.to_euler(glam::EulerRot::XYZEx)))
            }
            "VIEW" => {
                let angles = super::viewport::region_data(e, t).map_or((0.0, 0.0, 0.0), |region| {
                    let [w, x, y, z] = region.floats("viewquat");
                    let q = glam::Quat::from_xyzw(-x, -y, -z, w);
                    if q.length_squared() == 0.0 { return (0.0, 0.0, 0.0); }
                    q.normalize().to_euler(glam::EulerRot::XYZEx)
                });
                Some(json!(angles))
            }
            _ => None,
        }
    };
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

fn text_add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut placement = placement(e, a, t)?;
    placement.scale = None;
    let size = number(a, "size", 1.0, 0.0, super::SIZE_MAX)?;
    let curve = e.legacy_curve_new("Text", "FONT")?;
    e.set_json(curve, "size", json!(size))?;
    let object = place(e, "Text", Some(curve), &placement)?;
    if placement.enter_editmode { e.set_i32(object, "mode", 1)?; }
    Ok("FINISHED")
}

fn empty_add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut placement = placement(e, a, t)?;
    placement.scale = None;
    let kind = choice(a, "type", "PLAIN_AXES", &["PLAIN_AXES", "ARROWS", "SINGLE_ARROW", "CIRCLE", "CUBE", "CONE", "SPHERE", "IMAGE"])?;
    let size = number(a, "radius", 1.0, 0.0001, 1000.0)?;
    let object = place(e, "Empty", None, &placement)?;
    e.set_str(object, "empty_display_type", kind)?;
    e.set_f64(object, "empty_display_size", f64::from(size))?;
    Ok("FINISHED")
}

fn metaball_add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    use glam::{Mat4, Vec3};
    let mut placement = placement(e, a, t)?;
    placement.scale = None;
    let kind = choice(a, "type", "BALL", &["BALL", "CAPSULE", "PLANE", "ELLIPSOID", "CUBE"])?;
    let radius = number(a, "radius", 2.0, 0.0, 5000.0)?;
    let editing = t.active(e).filter(|&object| e.value(object).is_ok_and(|v| v.int("type") == 5 && v.int("mode") == 1));
    if editing.is_none() { exit_edit_modes(e)?; }
    let (data, location) = if let Some(object) = editing {
        let data = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("Metaball data"))?;
        let global: [f32; 3] = serde_json::from_value(placement.location.take().unwrap()).map_err(|err| ShimError::value(err.to_string()))?;
        let local = Mat4::from_cols_array(&e.object_world_matrix(object)?).inverse().transform_point3(Vec3::from(global));
        for element in e.collection_items(data, "elements")? { e.set_bool(element, "select", false)?; }
        (data, local.to_array())
    } else {
        let data = e.create(Kind::MetaBall, "Mball")?;
        for prop in ["resolution", "render_resolution"] {
            let base = e.get_json(data, prop)?.as_f64().ok_or_else(|| ShimError::missing(prop))?;
            e.set_f64(data, prop, base * f64::from(radius * 0.5))?;
        }
        let object = place(e, "Mball", Some(data), &placement)?;
        if placement.enter_editmode { e.set_i32(object, "mode", 1)?; }
        (data, [0.0; 3])
    };
    let element = e.apidata_mball_element(data, kind)?;
    e.apidata_meta_vector(element,"co",Some(json!(location)))?;
    e.set_f64(element, "radius", f64::from(radius))?;
    if kind != "ELLIPSOID" {
        for prop in ["size_x", "size_y", "size_z"] { e.set_f64(element, prop, f64::from(radius * 0.5))?; }
    }
    e.set_bool(element, "select", true)?;
    Ok("FINISHED")
}

fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, requested: &str) -> Rna<&'static str> {
    let mut placement = placement(e, a, t)?;
    // Object adds take no scale.
    placement.scale = None;
    let radius = number(a, "radius", 1.0, 0.0001, super::SIZE_MAX)?;
    let object_type = if requested.is_empty() {
        choice(a, "type", "EMPTY", &["MESH", "CURVE", "SURFACE", "META", "FONT", "CURVES", "POINTCLOUD", "VOLUME", "GREASEPENCIL", "ARMATURE", "LATTICE", "EMPTY", "LIGHT", "LIGHT_PROBE", "CAMERA", "SPEAKER"])?
    } else { requested };
    let (name, kind) = match object_type {
        "MESH" => ("Mesh", Some(Kind::Mesh)),
        "CURVE" => ("Curve", Some(Kind::Curve)),
        "SURFACE" => ("Surf", Some(Kind::Curve)),
        "FONT" => ("Text", Some(Kind::Curve)),
        "META" => ("Mball", Some(Kind::MetaBall)),
        "CURVES" => ("Curves", Some(Kind::Curves)),
        "POINTCLOUD" => ("PointCloud", Some(Kind::PointCloud)),
        "VOLUME" => ("Volume", Some(Kind::Volume)),
        "GREASEPENCIL" => ("GreasePencil", Some(Kind::GreasePencil)),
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
    // A new Curves data-block stores an empty position attribute.
    if kind == Some(Kind::Curves) && let Some(data) = data {
        e.curves_add(data, &[])?;
    }
    if requested == "SPEAKER" { placement.enter_editmode = false; }
    let ob = place(e, name, data, &placement)?;
    if kind.is_none() { e.set_f64(ob, "empty_display_size", f64::from(radius))?; }
    if requested == "LIGHT_PROBE" {
        e.set_vec(ob, "scale", &[radius; 3])?;
    }
    if requested == "SPEAKER" {
        let start = e.value(t.scene(e)?)?.int("r.cfra") as f32;
        let adt = e.animation_data_create(ob)?;
        e.nla_sound_track_new(adt, start)?;
    }
    Ok("FINISHED")
}

/// `object_add_drop_xy_get` + `ED_view3d_cursor3d_position`: the point under the
/// dropped pixel at the 3D cursor's depth. `None` unless both coordinates are
/// given and the context region is a 3D view.
pub(super) fn drop_location(e: &NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<Option<[f32; 3]>> {
    use super::viewport::{Viewport, region, region_data};
    use glam::{Vec2, Vec3};
    let pixel = |key| a.get(key).map(|v| v.as_i64().and_then(|v| i32::try_from(v).ok())
        .ok_or_else(|| ShimError::value(format!("'{key}' expects an integer")))).transpose();
    let (Some(x), Some(y)) = (pixel("drop_x")?, pixel("drop_y")?) else { return Ok(None); };
    let (Some(region), Some(rv3d)) = (region(e, t), region_data(e, t)) else { return Ok(None); };
    let viewport = Viewport::from_context(e, t)?;
    let mut reference = Vec3::from_array(e.value(t.scene(e)?)?.floats("cursor.location"));
    if viewport.project_depth(reference).is_none() {
        reference = -Vec3::from_array(rv3d.floats("ofs"));
    }
    let point = Vec2::new(x as f32 - region.int("winrct.xmin") as f32, y as f32 - region.int("winrct.ymin") as f32);
    Ok(Some(viewport.world_at(point, reference).to_array()))
}

pub(super) fn session_id(e: &NativeEngine, a: &Map<String, Value>, kind: Kind) -> Rna<Option<Handle>> {
    let Some(value) = a.get("session_uid") else { return Ok(None); };
    let uid = value.as_u64().filter(|&n| n <= (1_u64 << 53) - 1)
        .ok_or_else(|| ShimError::value(format!("session_uid={value}: expected an exactly representable unsigned integer")))?;
    if uid == 0 { return Ok(None); }
    e.id_from_session_uid(kind, uid).map(Some).ok_or_else(|| ShimError::unsupported(format!(
        "session_uid={uid}: data-block is not loaded in this session"
    )))
}

fn named_id(e: &NativeEngine, a: &Map<String, Value>, kind: Kind) -> Rna<Handle> {
    if let Some(id) = session_id(e, a, kind)? { return Ok(id); }
    let name = text(a, "name", "")?;
    e.find(kind, name)
}

fn add_named(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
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
    } else if let Some(location) = drop_location(e, a, t)? {
        e.set_vec(copy, "location", &location)?;
    }
    e.select(&[copy], Some(copy))?;
    Ok("FINISHED")
}

fn add_instance(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ty = choice(a, "type", "ACTION", &[
        "ACTION", "ARMATURE", "BRUSH", "CACHEFILE", "CAMERA", "COLLECTION", "CURVE",
        "CURVES", "FONT", "GREASEPENCIL", "GREASEPENCIL_V3", "IMAGE", "KEY", "LATTICE",
        "LIBRARY", "LIGHT", "LIGHT_PROBE", "LINESTYLE", "MASK", "MATERIAL", "MESH",
        "META", "MOVIECLIP", "NODETREE", "OBJECT", "PAINTCURVE", "PALETTE", "PARTICLE",
        "POINTCLOUD", "SCENE", "SCREEN", "SOUND", "SPEAKER", "TEXT", "TEXTURE",
        "VOLUME", "WINDOWMANAGER", "WORKSPACE", "WORLD",
    ])?;
    let name = text(a, "name", "")?;
    let uid = a.get("session_uid").map(|v| {
        v.as_i64().and_then(|v| i32::try_from(v).ok()).map(|v| u64::from(v as u32))
            .or_else(|| v.as_u64().filter(|&v| v <= (1_u64 << 53) - 1))
            .ok_or_else(|| ShimError::value("'session_uid' expects an integer"))
    }).transpose()?;
    let mut place_at = placement(e, a, t)?;
    let kind = match ty {
        "ARMATURE" => Kind::Armature, "CAMERA" => Kind::Camera, "CURVE" => Kind::Curve,
        "CURVES" => Kind::Curves, "GREASEPENCIL_V3" => Kind::GreasePencil,
        "LATTICE" => Kind::Lattice, "LIGHT" => Kind::Light, "LIGHT_PROBE" => Kind::LightProbe,
        "MESH" => Kind::Mesh, "META" => Kind::MetaBall, "POINTCLOUD" => Kind::PointCloud,
        "SPEAKER" => Kind::Speaker, "VOLUME" => Kind::Volume,
        _ => return Ok("CANCELLED"),
    };
    let data = if let Some(uid) = uid { e.id_from_session_uid(kind, uid) }
        else if name.is_empty() { None } else { e.find(kind, name).ok() };
    let Some(data) = data else { return Ok("CANCELLED"); };
    place_at.scale = None;
    if !a.contains_key("location") && let Some(location) = drop_location(e, a, t)? {
        place_at.location = Some(json!(location));
    }
    let name = e.value(data)?.id_name().to_owned();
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
    let mut copied = false;
    for target in targets {
        if let Some(modifier) = e.modifier_named(target, name)? {
            e.copy_modifier_to_object(target, modifier, target)?;
            copied = true;
        }
    }
    Ok(if copied { "FINISHED" } else { "CANCELLED" })
}

fn track_clear(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let keep = choice(a, "type", "CLEAR", &["CLEAR", "CLEAR_KEEP_TRANSFORM"])? == "CLEAR_KEEP_TRANSFORM";
    let objects = editable_selection(e, t)?;
    let worlds = if keep {
        objects.iter().map(|&object| super::object_transform::matrix(e, object, "matrix_world"))
            .collect::<Rna<Vec<_>>>()?
    } else { Vec::new() };
    e.defer_edit_no_flush(|e| {
        for (index, object) in objects.into_iter().enumerate() {
            if e.value(object)?.ptr("track") != 0 { e.set_ptr(object, "track", None)?; }
            for c in e.constraints(object)? {
                if matches!(e.value(c)?.int("type"), 2 | 13 | 18) { e.remove_constraint(object, c)?; }
            }
            if let Some(world) = worlds.get(index) { e.set_vec(object, "matrix_world", &world.to_cols_array())?; }
        }
        Ok(())
    })?;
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
        "DAMPED_TRACK" => "Damped Track", "LOCKED_TRACK" => "Locked Track",
        "STRETCH_TO" => "Stretch To", "TRACK_TO" => "Track To", "ACTION" => "Action", "ARMATURE" => "Armature",
        "CHILD_OF" => "Child Of", "FLOOR" => "Floor", "FOLLOW_PATH" => "Follow Path", "PIVOT" => "Pivot",
        "SHRINKWRAP" => "Shrinkwrap", "GEOMETRY_ATTRIBUTE" => "Geometry Attribute",
        _ => return Err(ShimError::rna_type(format!("'{kind}' is not an enum item of 'type'"))),
    })
}

fn constraint_object(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|h|e.value(h).is_ok_and(|v|v.ptr("id.lib")==0))
}

fn constraint_local_object(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    constraint_object(e,t,mode) && t.active(e).is_some_and(|h|
        e.value(h).is_ok_and(|v|v.ptr("id.override_library")==0))
}

fn add_constraint(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, with_targets: bool) -> Rna<&'static str> {
    let kind = text(a, "type", "")?;
    if kind.is_empty() { return Ok("CANCELLED"); }
    let name = constraint_name(kind)?;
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
    let targets = editable_selection(e, t)?;
    if kind == "OBDATA" {
        e.link_object_data(source, &targets)?;
        return Ok("FINISHED");
    }
    if kind == "CONSTRAINTS" {
        e.replace_object_constraint_lists(source, &targets)?;
        return Ok("FINISHED");
    }
    let data = e.ptr(source, "data")?;
    if kind == "ANIMATION" {
        let mut pairs = Vec::with_capacity(targets.len());
        for target in targets {
            if target == source { continue; }
            pairs.push((source, target));
            if let Some(from) = data && let Some(to) = e.ptr(target, "data")?
                && e.value(to)?.ptr("id.lib") == 0
            {
                pairs.push((from, to));
            }
        }
        e.replace_animation_data_batch(&pairs)?;
        return Ok("FINISHED");
    }
    let source_type = e.value(source)?.int("type");
    for target in targets {
        if target == source { continue; }
        match kind {
            "MODIFIERS" => {
                if !matches!(e.value(target)?.int("type"), 1..=5 | 22 | 27..=30) { continue; }
                for modifier in e.modifiers(target)? { e.remove_modifier(target, modifier)?; }
                for modifier in e.modifiers(source)? { e.copy_modifier_to_object(source, modifier, target)?; }
            }
            "MATERIAL" => {
                let target_type = e.value(target)?.int("type");
                if matches!(source_type, 1..=5 | 27..=30) && matches!(target_type, 1..=5 | 27..=30)
                    && (source_type == 30) == (target_type == 30)
                {
                    e.link_object_material_slots(source, target)?;
                }
            }
            "FONTS" => {
                if source_type == 4 && e.value(target)?.int("type") == 4
                    && let Some(from) = data && let Some(to) = e.ptr(target, "data")?
                    && from != to && e.value(to)?.ptr("id.lib") == 0
                {
                    for field in ["font", "font_bold", "font_italic", "font_bold_italic"] {
                        e.set_ptr(to, field, e.ptr(from, field)?)?;
                    }
                }
            }
            "EFFECTS" => {
                if source_type == 30 && e.value(target)?.int("type") == 30 {
                    for effect in e.gp_effects(target)? { e.gp_remove_effect(target, effect)?; }
                    for effect in e.gp_effects(source)? { e.outliner_copy_effect(target, effect)?; }
                }
            }
            "GROUPS" => super::collection_author::copy_memberships(e, source, target)?,
            "DUPLICOLLECTION" if source_type == 0 && e.value(target)?.int("type") == 0 => {
                e.set_ptr(target, "instance_collection", e.ptr(source, "instance_collection")?)?;
                e.set_str(target, "instance_type", if e.ptr(source, "instance_collection")?.is_some() { "COLLECTION" } else { "NONE" })?;
            }
            "DUPLICOLLECTION" => continue,
            "LIGHT_LINKING" | "SHADOW_LINKING" => {
                let field = if kind == "LIGHT_LINKING" { "receiver_collection" } else { "blocker_collection" };
                e.set_ptr(target, field, e.ptr(source, field)?)?;
            }
            _ => unreachable!("validated make_links_data type"),
        }
    }
    Ok("FINISHED")
}
