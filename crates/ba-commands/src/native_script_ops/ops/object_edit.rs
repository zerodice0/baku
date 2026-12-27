use super::{Op, Rna, Targets, choice};
use ba_core::dom::{Handle, NativeEngine, ShimError};
use serde_json::{Map, Value};

macro_rules! clear_transform {
    ($name:literal, $component:literal) => {
        Op {
            id: concat!("object.", $name),
            keys: &["clear_delta"],
            poll: |e, _, _| e.active_scene().is_ok(),
            run: |e, args, t, _| clear(e, args, t, $component),
        }
    };
}

pub(super) const OPS: &[Op] = &[
    clear_transform!("location_clear", "location"),
    clear_transform!("rotation_clear", "rotation"),
    clear_transform!("scale_clear", "scale"),
    Op {
        id: "object.select_by_type",
        keys: &["extend", "type"],
        poll: |e, _, mode| mode == "OBJECT" && e.view_layer().is_ok(),
        run: |e, args, _, _| select_type(e, args),
    },
    Op {
        id: "object.modifiers_clear",
        keys: &[],
        poll: |e, t, _| t.active(e).is_some_and(|o| e.value(o).is_ok_and(|ob| {
            ob.ptr("id.lib") == 0 && matches!(ob.int("type"), 1..=4 | 22 | 27..=30)
        })),
        run: |e, _, t, _| {
            for object in editable_selection(e, t)? {
                for item in e.collection_items(object, "modifiers")? {
                    e.remove_modifier(object, item)?;
                }
            }
            Ok("FINISHED")
        },
    },
];

fn boolean(args: &Map<String, Value>, name: &str) -> Rna<bool> {
    args.get(name).map_or(Ok(false), |v| {
        v.as_bool().ok_or_else(|| ShimError::value(format!("{name}: expected a boolean")))
    })
}

pub(super) fn editable_selection(e: &NativeEngine, t: &Targets) -> Rna<Vec<Handle>> {
    let mut selected = t.selected(e)?;
    retain_editable_selection(e, t, &mut selected)?;
    Ok(selected)
}

pub(super) fn retain_editable_selection(e: &NativeEngine, t: &Targets, selected: &mut Vec<Handle>) -> Rna<()> {
    let layer = e.view_layer()?;
    let mut keep = 0;
    for i in 0..selected.len() {
        let object = selected[i];
        if e.value(object)?.ptr("id.lib") == 0
            && (t.explicit_selected || e.api_object_visibility_get(object, Some(layer), "visible")?)
        {
            selected[keep] = object;
            keep += 1;
        }
    }
    selected.truncate(keep);
    Ok(())
}

fn clear(e: &mut NativeEngine, args: &Map<String, Value>, t: &Targets, component: &str) -> Rna<&'static str> {
    let delta = boolean(args, "clear_delta")?;
    let selected = editable_selection(e, t)?;
    if selected.is_empty() {
        return Ok("CANCELLED");
    }
    if let Some(tools) = e.ptr(e.active_scene()?, "tool_settings")? {
        let value = e.value(tools)?;
        if value.int("transform_flag") & 6 != 0 || value.int("autokey_mode") & 1 != 0 {
            return Err(ShimError::unsupported("clearing transforms with origin-only, skip-children or auto-key is not supported"));
        }
    }
    e.clear_object_transforms(&selected, component, delta)?;
    Ok("FINISHED")
}

fn select_type(e: &mut NativeEngine, args: &Map<String, Value>) -> Rna<&'static str> {
    const KINDS: &[&str] = &["MESH", "CURVE", "SURFACE", "FONT", "META", "LIGHT", "CAMERA",
        "SPEAKER", "LIGHT_PROBE", "LATTICE", "ARMATURE", "CURVES", "POINTCLOUD", "VOLUME", "GREASEPENCIL", "EMPTY"];
    let kind = choice(args, "type", "MESH", KINDS)?;
    let code = [1, 2, 3, 4, 5, 10, 11, 12, 13, 22, 25, 27, 28, 29, 30, 0]
        [KINDS.iter().position(|&name| name == kind).unwrap()];
    let extend = boolean(args, "extend")?;
    let layer = e.view_layer()?;
    e.select_objects_by_type(layer, code, extend)?;
    Ok("FINISHED")
}
