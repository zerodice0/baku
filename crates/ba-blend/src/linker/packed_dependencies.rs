use super::{Error, LinkVisitor, Result, Value, fields, props};

pub(super) fn optional(record: Value<'_>, pointer: &str, members: &[&str], visit: &mut LinkVisitor<'_>) -> Result<()> {
    if let Some(data) = record.follow(pointer) { fields(data, members, visit)?; }
    Ok(())
}

pub(super) fn inline_array(record: Value<'_>, member: &str) -> impl Iterator<Item = u64> {
    // A BHead address always uses Blender's 64-bit little-endian layout.
    record.field(member).into_iter().flat_map(|field| field.bytes().as_chunks::<8>().0.iter().map(|bytes| u64::from_le_bytes(*bytes)))
}

pub(super) fn texture_slots(record: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    for old in inline_array(record, "mtex") {
        if let Some(slot) = record.get(old) { fields(slot, &["object", "tex"], visit)?; }
    }
    Ok(())
}

pub(super) fn modifier(data: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    let members: &[&str] = match data.ty() {
        "NodesModifierData" => {
            visit(data.ptr("node_group"))?;
            props(data, &["settings_legacy.properties"], visit, depth)?;
            for bake in data.array("bakes") {
                for block in bake.array("data_blocks") { visit(block.ptr("id"))?; }
            }
            &[]
        }
        "ClothModifierData" => {
            optional(data, "coll_parms", &["group"], visit)?;
            if let Some(simulation) = data.follow("sim_parms") { optional(simulation, "effector_weights", &["group"], visit)?; }
            &[]
        }
        "DynamicPaintModifierData" => {
            if let Some(canvas) = data.follow("canvas") {
                for surface in canvas.list("surfaces") {
                    fields(surface, &["brush_group", "init_texture"], visit)?;
                    optional(surface, "effector_weights", &["group"], visit)?;
                }
            }
            &[]
        }
        "FluidModifierData" => {
            match data.int("type") {
                1 => if let Some(domain) = data.follow("domain") {
                    fields(domain, &["effector_group", "fluid_group", "force_group"], visit)?;
                    let guide = domain.ptr("guide_parent");
                    if guide != 0 { visit(guide)?; }
                    optional(domain, "effector_weights", &["group"], visit)?;
                },
                2 => optional(data, "flow", &["noise_texture"], visit)?,
                _ => {}
            }
            &[]
        }
        "UVProjectModifierData" => { for old in inline_array(data, "projectors") { visit(old)?; } &[] }
        "ArrayModifierData" => &["start_cap", "end_cap", "curve_ob", "offset_ob"],
        "MirrorModifierData" => &["mirror_ob"],
        "BooleanModifierData" => &["collection", "object"],
        "ArmatureModifierData" | "CastModifierData" | "CurveModifierData" | "HookModifierData"
        | "LatticeModifierData" | "MeshDeformModifierData" | "VolumeToMeshModifierData" | "MeshToVolumeModifierData" => &["object"],
        "ShrinkwrapModifierData" => &["target", "auxTarget"],
        "NormalEditModifierData" | "SurfaceDeformModifierData" => &["target"],
        "SimpleDeformModifierData" => &["origin"],
        "MaskModifierData" => &["ob_arm"],
        "DisplaceModifierData" => &["texture", "map_object"],
        "WarpModifierData" => &["texture", "object_from", "object_to", "map_object"],
        "WaveModifierData" => &["texture", "objectcenter", "map_object"],
        "DataTransferModifierData" => &["ob_source"],
        "MeshSeqCacheModifierData" => &["cache_file"],
        "ParticleInstanceModifierData" => &["ob"],
        "ScrewModifierData" => &["ob_axis"],
        "UVWarpModifierData" => &["object_dst", "object_src"],
        "VolumeDisplaceModifierData" => &["texture", "texture_map_object"],
        "WeightVGEditModifierData" | "WeightVGMixModifierData" => &["mask_texture", "mask_tex_map_obj"],
        "WeightVGProximityModifierData" => &["mask_texture", "proximity_ob_target", "mask_tex_map_obj"],
        "GreasePencilArrayModifierData" | "GreasePencilMirrorModifierData" => &["object", "influence.material"],
        "GreasePencilArmatureModifierData" | "GreasePencilBuildModifierData" | "GreasePencilHookModifierData"
        | "GreasePencilLatticeModifierData" | "GreasePencilTintModifierData" | "GreasePencilWeightProximityModifierData" => &["influence.material", "object"],
        "GreasePencilOutlineModifierData" => &["influence.material", "outline_material", "object"],
        "GreasePencilShrinkwrapModifierData" => &["influence.material", "target", "aux_target"],
        "GreasePencilColorModifierData" | "GreasePencilDashModifierData" | "GreasePencilEnvelopeModifierData"
        | "GreasePencilLengthModifierData" | "GreasePencilMultiModifierData" | "GreasePencilNoiseModifierData"
        | "GreasePencilOffsetModifierData" | "GreasePencilOpacityModifierData" | "GreasePencilSimplifyModifierData"
        | "GreasePencilSmoothModifierData" | "GreasePencilSubdivModifierData" | "GreasePencilTextureModifierData"
        | "GreasePencilThickModifierData" | "GreasePencilTimeModifierData" | "GreasePencilWeightAngleModifierData" => &["influence.material"],
        "GreasePencilLineartModifierData" => &["target_material", "source_collection", "source_object", "source_camera", "light_contour_object"],
        "ModifierData" | "SubsurfModifierData" | "BevelModifierData" | "WeldModifierData" | "TriangulateModifierData"
        | "SolidifyModifierData" | "DecimateModifierData" | "WeightedNormalModifierData" | "EdgeSplitModifierData"
        | "BuildModifierData" | "SmoothModifierData" | "CollisionModifierData" | "CorrectiveSmoothModifierData"
        | "ExplodeModifierData" | "LaplacianDeformModifierData" | "LaplacianSmoothModifierData" | "MeshCacheModifierData"
        | "MultiresModifierData" | "OceanModifierData" | "ParticleSystemModifierData" | "RemeshModifierData"
        | "SkinModifierData" | "SurfaceModifierData" | "WireframeModifierData" | "GreasePencilSmoothModifierDataDeprecated" => &[],
        _ => return Err(Error::Invalid("unknown packed modifier type")),
    };
    fields(data, members, visit)
}

pub(super) fn legacy_grease(data: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    let members: &[&str] = match data.ty() {
        "GpencilModifierData" => &[],
        "NoiseGpencilModifierData" | "SubdivGpencilModifierData" | "ThickGpencilModifierData"
        | "OpacityGpencilModifierData" | "ColorGpencilModifierData" | "SimplifyGpencilModifierData"
        | "SmoothGpencilModifierData" | "OffsetGpencilModifierData" | "TimeGpencilModifierData"
        | "MultiplyGpencilModifierData" | "TextureGpencilModifierData" | "LengthGpencilModifierData"
        | "DashGpencilModifierData" | "WeightAngleGpencilModifierData" | "EnvelopeGpencilModifierData" => &["material"],
        "TintGpencilModifierData" | "ArrayGpencilModifierData" | "LatticeGpencilModifierData"
        | "HookGpencilModifierData" | "MirrorGpencilModifierData" | "WeightProxGpencilModifierData"
        | "WeightProximityGpencilModifierData" => &["material", "object"],
        "ArmatureGpencilModifierData" | "BuildGpencilModifierData" => &["object"],
        "ShrinkwrapGpencilModifierData" => &["target", "aux_target", "material"],
        "OutlineGpencilModifierData" => &["material", "outline_material", "object"],
        "LineartGpencilModifierData" => &["target_material", "source_collection", "source_object", "source_camera", "light_contour_object"],
        _ => return Err(Error::Invalid("unknown packed legacy grease-pencil modifier type")),
    };
    fields(data, members, visit)
}

pub(super) fn shader_effect(effect: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    match effect.ty() {
        "ShadowShaderFxData" | "SwirlShaderFxData" => visit(effect.ptr("object")),
        "ShaderFxData" | "BlurShaderFxData" | "ColorizeShaderFxData" | "FlipShaderFxData" | "GlowShaderFxData"
        | "PixelShaderFxData" | "RimShaderFxData" | "WaveShaderFxData" => Ok(()),
        _ => Err(Error::Invalid("unknown packed shader-effect type")),
    }
}

pub(super) fn particle_system(system: Value<'_>, visit: &mut LinkVisitor<'_>, depth: usize) -> Result<()> {
    fields(system, &["part", "target_ob", "parent"], visit)?;
    if let Some(cloth) = system.follow("clmd") { modifier(cloth, visit, depth)?; }
    for target in system.list("targets") { visit(target.ptr("ob"))?; }
    if system.follow("part").is_none_or(|settings| settings.int("phystype") == 3)
        && let Some(particle) = system.array("particles").next()
    {
        // On read Blender reconstructs per-particle pointers into this array
        // and clears the runtime-only ground reference on every BoidParticle.
        for _ in particle.array("boid").take(system.int("totpart").max(0) as usize) { visit(0)?; }
    }
    Ok(())
}

pub(super) fn particle_settings(settings: Value<'_>, visit: &mut LinkVisitor<'_>) -> Result<()> {
    fields(settings, &["instance_collection", "instance_object", "bb_ob", "collision_group"], visit)?;
    texture_slots(settings, visit)?;
    optional(settings, "effector_weights", &["group"], visit)?;
    optional(settings, "pd", &["tex", "f_source"], visit)?;
    optional(settings, "pd2", &["tex", "f_source"], visit)?;
    if let Some(boids) = settings.follow("boids") {
        for state in boids.list("states") {
            for rule in state.list("rules") {
                if matches!(rule.ty(), "BoidRuleGoalAvoid" | "BoidRuleFollowLeader") { visit(rule.ptr("ob"))?; }
            }
        }
    }
    for inst in settings.list("instance_weights") { visit(inst.ptr("ob"))?; }
    Ok(())
}
