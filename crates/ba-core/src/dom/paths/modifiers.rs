//! Object modifiers and their settings.

use super::{Handle, NativeEngine, Result, TargetCheck, Value};
use super::{Kind, NODE_TREE_KINDS, OBJECT_KINDS, is_pointer_field};

pub(super) fn pointer_field(v: Value<'_>, key: &str) -> Option<String> {
    let field = match key {
        "mirror_object" => "mirror_ob",
        "offset_object" => "offset_ob",
        "curve_object" => "curve_ob",
        "texture_coords_object" => "map_object",
        "object" if v.ty() == "ScrewModifierData" => "ob_axis",
        "object_from" if v.ty() == "UVWarpModifierData" => "object_src",
        "object_to" if v.ty() == "UVWarpModifierData" => "object_dst",
        "target" if v.ty() == "WeightVGProximityModifierData" => "proximity_ob_target",
        "falloff_curve" if v.ty() == "HookModifierData" => "curfalloff",
        "map_curve"
            if matches!(
                v.ty(),
                "WeightVGEditModifierData" | "WeightVGProximityModifierData"
            ) =>
        {
            "cmap_curve"
        }
        _ => return None,
    };
    is_pointer_field(v, field).then(|| field.to_owned())
}

pub(super) fn pointer_check(ty: &str, key: &str) -> Option<(TargetCheck, bool)> {
    if !ty.ends_with("ModifierData") {
        return None;
    }
    let kinds = match key {
        "object"
        | "target"
        | "mirror_object"
        | "mirror_ob"
        | "offset_object"
        | "offset_ob"
        | "start_cap"
        | "end_cap"
        | "curve_object"
        | "curve_ob"
        | "cage_object"
        | "ob_axis"
        | "object_src"
        | "object_dst"
        | "object_from"
        | "object_to"
        | "proximity_ob_target" => OBJECT_KINDS,
        "node_group" if ty != "NodesModifierData" => NODE_TREE_KINDS,
        "collection" if ty == "BooleanModifierData" => &[Kind::Collection],
        "texture"
            if matches!(
                ty,
                "DisplaceModifierData"
                    | "WarpModifierData"
                    | "WaveModifierData"
                    | "VolumeDisplaceModifierData"
            ) =>
        {
            &[Kind::Texture]
        }
        "mask_texture"
            if matches!(
                ty,
                "WeightVGEditModifierData"
                    | "WeightVGMixModifierData"
                    | "WeightVGProximityModifierData"
            ) =>
        {
            &[Kind::Texture]
        }
        "mask_tex_map_object"
            if matches!(
                ty,
                "WeightVGEditModifierData"
                    | "WeightVGMixModifierData"
                    | "WeightVGProximityModifierData"
            ) =>
        {
            OBJECT_KINDS
        }
        "map_object" | "texture_coords_object"
            if matches!(
                ty,
                "DisplaceModifierData" | "WarpModifierData" | "WaveModifierData"
            ) =>
        {
            OBJECT_KINDS
        }
        "texture_map_object" if ty == "VolumeDisplaceModifierData" => OBJECT_KINDS,
        "cache_file" => &[Kind::CacheFile],
        _ => return None,
    };
    Some((TargetCheck::Kinds(kinds), false))
}

pub(super) fn items(e: &NativeEngine, h: Handle, key: &str) -> Result<Option<Vec<Handle>>> {
    if key != "modifiers" || e.value(h)?.ty() != "Object" {
        return Ok(None);
    }
    e.paths_list_handles(h, "modifiers").map(Some)
}

impl NativeEngine {
    pub(in crate::dom) fn uv_projector_count_field(v: Value<'_>) -> &'static str {
        if v.field("projectors_num").is_some() {
            "projectors_num"
        } else {
            "num_projectors"
        }
    }
    /// Read the object stored in a visible UV Project projector slot.
    pub fn uv_projector(&self, h: Handle, index: usize) -> Result<Option<Handle>> {
        let v = self.value(h)?;
        if v.ty() != "UVProjectModifierData" {
            return Err(super::ShimError::invalid("expected UVProjectModifierData"));
        }
        if index >= v.int(Self::uv_projector_count_field(v)).clamp(1, 10) as usize {
            return Err(super::ShimError::range("UV projector index out of range"));
        }
        let address = v
            .field("projectors")
            .and_then(|v| v.at(index))
            .ok_or_else(|| super::ShimError::missing("missing UV projector slot"))?
            .ptr("");
        (address != 0)
            .then(|| self.paths_pointer_target_handle(h.owner(), address))
            .transpose()
    }

    /// Assign or clear an object in the UV Project pointer array.
    pub fn set_uv_projector(
        &mut self,
        h: Handle,
        index: usize,
        target: Option<Handle>,
    ) -> Result<()> {
        self.writable(h)?;
        self.uv_projector(h, index)?;
        if let Some(target) = target {
            self.paths_validate_pointer_target(h, target, TargetCheck::Kinds(OBJECT_KINDS))?;
            if target.old() == h.owner() {
                return Err(super::ShimError::value("UV projector cannot be its owner"));
            }
        }
        let address = target.map_or(0, Handle::old);
        self.edit(|e| {
            let header = e.file.header();
            let width = header.pointer_size;
            let raw = match header.endian {
                ba_blend::Endian::Little => address.to_le_bytes(),
                ba_blend::Endian::Big => address.to_be_bytes(),
            };
            let bytes = e.field(h.key, "projectors")?;
            let dest = bytes
                .get_mut(index * width..(index + 1) * width)
                .ok_or_else(|| super::ShimError::range("UV projector slot outside block"))?;
            match header.endian {
                ba_blend::Endian::Little => dest.copy_from_slice(&raw[..width]),
                ba_blend::Endian::Big => dest.copy_from_slice(&raw[8 - width..]),
            }
            Ok(())
        })
    }

    pub(in crate::dom) fn hook_bind(
        &self,
        h: Handle,
        target: u64,
        bone: &str,
    ) -> Result<[f32; 16]> {
        use glam::Mat4;
        let file = self.document();
        let world = |old| {
            file.object_world(old)
                .map(|w| Mat4::from_cols_array_2d(&w))
                .ok_or_else(|| super::ShimError::missing("missing Hook object transform"))
        };
        let mut transform = world(target)?;
        if !bone.is_empty()
            && let Some(channel) = file
                .get(target)
                .and_then(|o| o.follow("pose"))
                .and_then(|pose| pose.list("chanbase").find(|c| c.string("name") == bone))
        {
            transform *= Mat4::from_cols_array(&channel.floats("pose_mat"));
        }
        let bind = transform.inverse() * world(h.owner())?;
        if !bind.is_finite() {
            return Err(super::ShimError::value("singular Hook bind transform"));
        }
        Ok(bind.to_cols_array())
    }
}
