use super::super::data_blocks::{operator_bool, operator_string};
use super::*;
use ba_core::dom::VrmRig;

pub(super) const KEYS: &[&str] = &[
    "skip_heavy_armature_setup", "wip_with_template_mesh", "tall", "head_ratio", "head_width_ratio", "aging_ratio",
    "eye_depth", "shoulder_in_width", "shoulder_width", "arm_length_ratio", "hand_ratio", "finger_1_2_ratio",
    "finger_2_3_ratio", "nail_bone", "leg_length_ratio", "leg_width_ratio", "leg_size", "custom_property_name",
];

pub(super) fn poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.scene(e).is_ok_and(|h| e.value(h).is_ok_and(|v| v.ptr("id.lib") == 0))
}

pub(super) fn add(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let float = |key, default, min, max| {
        let value = number(a, key, default, f64::from(f32::MIN), f64::from(f32::MAX))?;
        Ok::<_, ShimError>(value.clamp(min,max))
    };
    let rig = VrmRig {
        tall: float("tall", 1.70, 0.3, f32::MAX)?,
        head_ratio: float("head_ratio", 8., 4., f32::MAX)?,
        head_width_ratio: float("head_width_ratio", 2. / 3., 0.3, 1.2)?,
        aging_ratio: float("aging_ratio", 0.5, 0., 1.)?,
        eye_depth: float("eye_depth", -0.03, -0.1, 0.)?,
        shoulder_in_width: float("shoulder_in_width", 0.05, 0.01, f32::MAX)?,
        shoulder_width: float("shoulder_width", 0.08, 0.01, f32::MAX)?,
        arm_length_ratio: float("arm_length_ratio", 1., 0.5, f32::MAX)?,
        hand_ratio: float("hand_ratio", 1., 0.5, 2.)?,
        finger_1_2_ratio: float("finger_1_2_ratio", 0.75, 0.5, 1.)?,
        finger_2_3_ratio: float("finger_2_3_ratio", 0.75, 0.5, 1.)?,
        nail_bone: operator_bool(a, "nail_bone", false)?,
        leg_length_ratio: float("leg_length_ratio", 0.5, 0.3, 0.6)?,
        leg_width_ratio: float("leg_width_ratio", 1., 0.01, f32::MAX)?,
        leg_size: float("leg_size", 0.26, 0.05, f32::MAX)?,
        skip_heavy_setup: operator_bool(a, "skip_heavy_armature_setup", false)?,
    };
    // This add-on option is declared but not read by the original generator.
    operator_bool(a, "wip_with_template_mesh", false)?;
    let custom = operator_string(a, "custom_property_name", "")?;
    let collection = t.collection.or_else(|| e.ptr(e.view_layer().ok()?, "act_collection.collection").ok().flatten());
    e.add_vrm_rig(&rig, collection, &custom)?;
    Ok("FINISHED")
}
