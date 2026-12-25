use super::{Op, Rna, Targets, choice, number, object_author::{flag, require_active}, object_edit::editable_selection};
use ba_core::dom::{MeshDataTransfer, NativeEngine, ShimError};
use serde_json::{Map, Value};

pub(super) const OPS: &[Op] = &[Op {
    id: "object.data_transfer",
    keys: &["use_reverse_transfer", "use_freeze", "data_type", "use_create", "vert_mapping", "edge_mapping", "loop_mapping", "poly_mapping", "use_auto_transform", "use_object_transform", "use_max_distance", "max_distance", "ray_radius", "islands_precision", "layers_select_src", "layers_select_dst", "mix_mode", "mix_factor"],
    poll: |e, t, mode| mode == "OBJECT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 1)),
    run: transfer,
}];

fn transfer(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let reverse = flag(a, "use_reverse_transfer", false)?;
    if flag(a, "use_freeze", false)? { return Ok("FINISHED"); }
    if flag(a, "use_auto_transform", false)? { return Err(ShimError::unsupported("use_auto_transform=true: fitting the transfer transform automatically is not supported")); }
    let data_type = choice(a, "data_type", "VGROUP_WEIGHTS", &["VGROUP_WEIGHTS", "BEVEL_WEIGHT_VERT", "COLOR_VERTEX", "SHARP_EDGE", "SEAM", "CREASE", "BEVEL_WEIGHT_EDGE", "FREESTYLE_EDGE", "CUSTOM_NORMAL", "COLOR_CORNER", "UV", "SMOOTH", "FREESTYLE_FACE"])?;
    let vert_map = choice(a, "vert_mapping", "NEAREST", &["TOPOLOGY", "NEAREST", "EDGE_NEAREST", "EDGEINTERP_NEAREST", "POLY_NEAREST", "POLYINTERP_NEAREST", "POLYINTERP_VNORPROJ"])?;
    let loop_map = choice(a, "loop_mapping", "NEAREST_POLYNOR", &["TOPOLOGY", "NEAREST_NORMAL", "NEAREST_POLYNOR", "NEAREST_POLY", "POLYINTERP_NEAREST", "POLYINTERP_LNORPROJ"])?;
    let poly_map = choice(a, "poly_mapping", "NEAREST", &["TOPOLOGY", "NEAREST", "NORMAL", "POLYINTERP_PNORPROJ"])?;
    let _ = choice(a, "edge_mapping", "NEAREST", &["TOPOLOGY", "VERT_NEAREST", "NEAREST", "POLY_NEAREST", "EDGEINTERP_VNORPROJ"])?;
    let ray_radius = number(a, "ray_radius", 0.0, 0.0, f32::MAX as f64)?;
    let islands = number(a, "islands_precision", 0.1, 0.0, 1.0)?;
    if ray_radius != 0.0 && (vert_map.ends_with("PROJ") || loop_map.ends_with("PROJ") || poly_map.ends_with("PROJ")) {
        return Err(ShimError::unsupported(format!("ray_radius={ray_radius}: nonzero-radius transfer rays are not supported")));
    }
    if data_type == "UV" && islands != 0.1 && loop_map != "TOPOLOGY" {
        return Err(ShimError::unsupported(format!("islands_precision={islands}: configurable UV island remapping is not supported")));
    }
    let options = MeshDataTransfer {
        data_type, vert_map, loop_map, poly_map,
        create_layers: flag(a, "use_create", true)?,
        world: flag(a, "use_object_transform", true)?,
        max_distance: flag(a, "use_max_distance", false)?.then(|| number(a, "max_distance", 1.0, 0.0, f32::MAX as f64)).transpose()?,
        src_layer: choice(a, "layers_select_src", "ACTIVE", &["ACTIVE", "ALL", "BONE_SELECT", "BONE_DEFORM"] )?,
        dst_layer: choice(a, "layers_select_dst", "ACTIVE", &["ACTIVE", "NAME", "INDEX"] )?,
        mix_mode: choice(a, "mix_mode", "REPLACE", &["REPLACE", "ABOVE_THRESHOLD", "BELOW_THRESHOLD", "MIX", "ADD", "SUB", "MUL"] )?,
        mix_factor: number(a, "mix_factor", 1.0, 0.0, 1.0)?,
    };
    let active = require_active(e, t)?;
    for selected in editable_selection(e, t)? {
        if selected == active || e.value(selected)?.int("type") != 1 { continue; }
        let (source, target) = if reverse { (selected, active) } else { (active, selected) };
        e.transfer_mesh_data(source, target, &options, warnings)?;
    }
    Ok("FINISHED")
}
