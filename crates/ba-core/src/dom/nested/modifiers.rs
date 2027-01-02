//! Object modifiers and their settings.

use super::{Edit, Key, Result, ShimError, floats_if, has_field, int_if, normalize_kind};
use serde::Deserialize;
use std::{collections::BTreeMap, sync::LazyLock};

#[derive(Deserialize)]
struct StockModifier(i32, String, super::geometry::Fields);
static GREASE_MODIFIERS: LazyLock<BTreeMap<String, StockModifier>> = LazyLock::new(|| {
    serde_json::from_str(include_str!("grease_modifiers53.json"))
        .expect("generated Blender grease pencil modifiers")
});

#[derive(Clone, Copy)]
pub(super) struct ModifierSpec {
    name: &'static str,
    pub(super) id: i32,
    pub(super) ty: &'static str,
}

const MODIFIER_SPECS: &[ModifierSpec] = &[
    ModifierSpec {
        name: "SUBSURF",
        id: 1,
        ty: "SubsurfModifierData",
    },
    ModifierSpec {
        name: "LATTICE",
        id: 2,
        ty: "LatticeModifierData",
    },
    ModifierSpec {
        name: "CURVE",
        id: 3,
        ty: "CurveModifierData",
    },
    ModifierSpec {
        name: "BUILD",
        id: 4,
        ty: "BuildModifierData",
    },
    ModifierSpec {
        name: "MIRROR",
        id: 5,
        ty: "MirrorModifierData",
    },
    ModifierSpec {
        name: "DECIMATE",
        id: 6,
        ty: "DecimateModifierData",
    },
    ModifierSpec {
        name: "WAVE",
        id: 7,
        ty: "WaveModifierData",
    },
    ModifierSpec {
        name: "ARMATURE",
        id: 8,
        ty: "ArmatureModifierData",
    },
    ModifierSpec {
        name: "HOOK",
        id: 9,
        ty: "HookModifierData",
    },
    ModifierSpec {
        name: "SOFT_BODY",
        id: 10,
        ty: "SoftbodyModifierData",
    },
    ModifierSpec {
        name: "BOOLEAN",
        id: 11,
        ty: "BooleanModifierData",
    },
    ModifierSpec {
        name: "ARRAY",
        id: 12,
        ty: "ArrayModifierData",
    },
    ModifierSpec {
        name: "EDGE_SPLIT",
        id: 13,
        ty: "EdgeSplitModifierData",
    },
    ModifierSpec {
        name: "DISPLACE",
        id: 14,
        ty: "DisplaceModifierData",
    },
    ModifierSpec {
        name: "UV_PROJECT",
        id: 15,
        ty: "UVProjectModifierData",
    },
    ModifierSpec {
        name: "SMOOTH",
        id: 16,
        ty: "SmoothModifierData",
    },
    ModifierSpec {
        name: "CAST",
        id: 17,
        ty: "CastModifierData",
    },
    ModifierSpec {
        name: "MESH_DEFORM",
        id: 18,
        ty: "MeshDeformModifierData",
    },
    ModifierSpec {
        name: "PARTICLE_SYSTEM",
        id: 19,
        ty: "ParticleSystemModifierData",
    },
    ModifierSpec {
        name: "PARTICLE_INSTANCE",
        id: 20,
        ty: "ParticleInstanceModifierData",
    },
    ModifierSpec {
        name: "EXPLODE",
        id: 21,
        ty: "ExplodeModifierData",
    },
    ModifierSpec {
        name: "CLOTH",
        id: 22,
        ty: "ClothModifierData",
    },
    ModifierSpec {
        name: "COLLISION",
        id: 23,
        ty: "CollisionModifierData",
    },
    ModifierSpec {
        name: "BEVEL",
        id: 24,
        ty: "BevelModifierData",
    },
    ModifierSpec {
        name: "SHRINKWRAP",
        id: 25,
        ty: "ShrinkwrapModifierData",
    },
    ModifierSpec {
        name: "FLUID_SIM",
        id: 26,
        ty: "FluidsimModifierData",
    },
    ModifierSpec {
        name: "MASK",
        id: 27,
        ty: "MaskModifierData",
    },
    ModifierSpec {
        name: "SIMPLE_DEFORM",
        id: 28,
        ty: "SimpleDeformModifierData",
    },
    ModifierSpec {
        name: "MULTIRES",
        id: 29,
        ty: "MultiresModifierData",
    },
    ModifierSpec {
        name: "SURFACE",
        id: 30,
        ty: "SurfaceModifierData",
    },
    ModifierSpec {
        name: "SHAPE_KEY",
        id: 32,
        ty: "ShapeKeyModifierData",
    },
    ModifierSpec {
        name: "SOLIDIFY",
        id: 33,
        ty: "SolidifyModifierData",
    },
    ModifierSpec {
        name: "SCREW",
        id: 34,
        ty: "ScrewModifierData",
    },
    ModifierSpec {
        name: "WARP",
        id: 35,
        ty: "WarpModifierData",
    },
    ModifierSpec {
        name: "VERTEX_WEIGHT_EDIT",
        id: 36,
        ty: "WeightVGEditModifierData",
    },
    ModifierSpec {
        name: "VERTEX_WEIGHT_MIX",
        id: 37,
        ty: "WeightVGMixModifierData",
    },
    ModifierSpec {
        name: "VERTEX_WEIGHT_PROXIMITY",
        id: 38,
        ty: "WeightVGProximityModifierData",
    },
    ModifierSpec {
        name: "OCEAN",
        id: 39,
        ty: "OceanModifierData",
    },
    ModifierSpec {
        name: "DYNAMIC_PAINT",
        id: 40,
        ty: "DynamicPaintModifierData",
    },
    ModifierSpec {
        name: "REMESH",
        id: 41,
        ty: "RemeshModifierData",
    },
    ModifierSpec {
        name: "SKIN",
        id: 42,
        ty: "SkinModifierData",
    },
    ModifierSpec {
        name: "LAPLACIAN_SMOOTH",
        id: 43,
        ty: "LaplacianSmoothModifierData",
    },
    ModifierSpec {
        name: "TRIANGULATE",
        id: 44,
        ty: "TriangulateModifierData",
    },
    ModifierSpec {
        name: "UV_WARP",
        id: 45,
        ty: "UVWarpModifierData",
    },
    ModifierSpec {
        name: "MESH_CACHE",
        id: 46,
        ty: "MeshCacheModifierData",
    },
    ModifierSpec {
        name: "LAPLACIAN_DEFORM",
        id: 47,
        ty: "LaplacianDeformModifierData",
    },
    ModifierSpec {
        name: "WIREFRAME",
        id: 48,
        ty: "WireframeModifierData",
    },
    ModifierSpec {
        name: "DATA_TRANSFER",
        id: 49,
        ty: "DataTransferModifierData",
    },
    ModifierSpec {
        name: "NORMAL_EDIT",
        id: 50,
        ty: "NormalEditModifierData",
    },
    ModifierSpec {
        name: "CORRECTIVE_SMOOTH",
        id: 51,
        ty: "CorrectiveSmoothModifierData",
    },
    ModifierSpec {
        name: "MESH_SEQUENCE_CACHE",
        id: 52,
        ty: "MeshSeqCacheModifierData",
    },
    ModifierSpec {
        name: "SURFACE_DEFORM",
        id: 53,
        ty: "SurfaceDeformModifierData",
    },
    ModifierSpec {
        name: "WEIGHTED_NORMAL",
        id: 54,
        ty: "WeightedNormalModifierData",
    },
    ModifierSpec {
        name: "WELD",
        id: 55,
        ty: "WeldModifierData",
    },
    ModifierSpec {
        name: "FLUID",
        id: 56,
        ty: "FluidModifierData",
    },
    ModifierSpec {
        name: "NODES",
        id: 57,
        ty: "NodesModifierData",
    },
    ModifierSpec {
        name: "MESH_TO_VOLUME",
        id: 58,
        ty: "MeshToVolumeModifierData",
    },
    ModifierSpec {
        name: "VOLUME_DISPLACE",
        id: 59,
        ty: "VolumeDisplaceModifierData",
    },
    ModifierSpec {
        name: "VOLUME_TO_MESH",
        id: 60,
        ty: "VolumeToMeshModifierData",
    },
    ModifierSpec {
        name: "LINEART",
        id: 78,
        ty: "GreasePencilLineartModifierData",
    },
];

pub(super) fn spec(kind: &str) -> Result<ModifierSpec> {
    let key = normalize_kind(kind);
    let key = match key.as_str() {
        "WEIGHT_VG_EDIT" => "VERTEX_WEIGHT_EDIT",
        "WEIGHT_VG_MIX" => "VERTEX_WEIGHT_MIX",
        "WEIGHT_VG_PROXIMITY" => "VERTEX_WEIGHT_PROXIMITY",
        "GREASE_PENCIL_LINEART" => "LINEART",
        other => other,
    };
    MODIFIER_SPECS
        .iter()
        .find(|spec| spec.name == key)
        .copied()
        .or_else(|| {
            let (name, stock) = GREASE_MODIFIERS.get_key_value(key)?;
            Some(ModifierSpec {
                name,
                id: stock.0,
                ty: &stock.1,
            })
        })
        .ok_or_else(|| ShimError::rna_type(format!("enum {kind:?} not found")))
}

pub(super) fn free_grease_data(e: &mut Edit<'_>, key: Key) -> Result<()> {
    let modifier = e.value(key)?;
    let curve = modifier.follow("influence.custom_curve");
    let child_blocks = std::iter::once(modifier.ptr("segments_array"))
        .chain(std::iter::once(modifier.ptr("color_ramp")))
        .chain(curve.into_iter().flat_map(|curve| {
            (0..4)
                .map(move |index| {
                    curve
                        .field("cm")
                        .and_then(|field| field.at(index))
                        .map_or(0, |map| map.ptr("curve"))
                })
                .chain(std::iter::once(curve.old()))
        }))
        .filter(|&old| old != 0)
        .collect::<Vec<_>>();
    for old in child_blocks {
        e.delete(Key::data(key.owner, old))?;
    }
    Ok(())
}

pub(super) fn kind_name(id: i32) -> &'static str {
    MODIFIER_SPECS
        .iter()
        .find(|spec| spec.id == id)
        .map(|spec| spec.name)
        .or_else(|| {
            GREASE_MODIFIERS
                .iter()
                .find_map(|(name, spec)| (spec.0 == id).then_some(name.as_str()))
        })
        .unwrap_or("OTHER")
}

pub(super) fn init_falloff_curve(
    e: &mut Edit<'_>,
    modifier: Key,
    ty: &str,
    field: &str,
) -> Result<()> {
    let dna = e.file.dna();
    if !has_field(e, ty, field) || dna.find("CurveMapping").is_none() {
        return Ok(());
    }
    let points_type = dna
        .find("CurveMapPoint")
        .ok_or_else(|| ShimError::missing("CurveMapPoint SDNA"))?;
    let stride = dna
        .structure(points_type)
        .ok_or_else(|| ShimError::missing("CurveMapPoint size"))?
        .size;
    let coordinate_offsets = ["x", "y"].map(|name| dna.field(points_type, name).map(|f| f.offset));
    let [Some(x), Some(y)] = coordinate_offsets else {
        return Err(ShimError::missing("CurveMapPoint coordinates"));
    };
    let unit = match e.file.header().endian {
        ba_blend::Endian::Little => 1f32.to_le_bytes(),
        ba_blend::Endian::Big => 1f32.to_be_bytes(),
    };
    let curve = e.add(modifier.owner, "CurveMapping", 1)?;
    let points = e.add(modifier.owner, "CurveMapPoint", 2)?;
    let bytes = e.bytes_mut(points)?;
    for offset in [x, y] {
        bytes[stride + offset..stride + offset + 4].copy_from_slice(&unit);
    }
    e.int(curve, "flag", 17)?; // Clip and extrapolate.
    for bound in ["curr.xmax", "curr.ymax", "clipr.xmax", "clipr.ymax"] {
        e.floats(curve, bound, &[1.0])?;
    }
    e.floats(curve, "white", &[1.; 3])?;
    e.floats(curve, "bwmul", &[1.; 3])?;
    e.int(curve, "cm.totpoint", 2)?;
    e.ptr(curve, "cm.curve", points.old)?;
    e.ptr(modifier, field, curve.old)
}

pub(super) fn init(e: &mut Edit<'_>, key: Key, kind_id: i32) -> Result<()> {
    let ty = match MODIFIER_SPECS.iter().find(|spec| spec.id == kind_id) {
        Some(spec) => spec.ty,
        None => {
            let stock = GREASE_MODIFIERS
                .values()
                .find(|spec| spec.0 == kind_id)
                .ok_or_else(|| ShimError::rna_type(format!("unknown modifier type {kind_id}")))?;
            return super::geometry::write_fields(e, key, 0, &stock.1, &stock.2);
        }
    };
    match kind_id {
        78 => super::freestyle::lineart_defaults(e, key)?,
        2 => floats_if(e, key, ty, "strength", &[1.0])?,
        4 => {
            floats_if(e, key, ty, "start", &[1.0])?;
            floats_if(e, key, ty, "length", &[100.0])?;
        }
        6 => {
            floats_if(e, key, ty, "percent", &[1.0])?;
            floats_if(e, key, ty, "angle", &[5.0_f32.to_radians()])?;
            floats_if(e, key, ty, "defgrp_factor", &[1.0])?;
        }
        9 => {
            floats_if(e, key, ty, "force", &[1.0])?;
            floats_if(
                e,
                key,
                ty,
                "parentinv",
                &glam::Mat4::IDENTITY.to_cols_array(),
            )?;
            int_if(e, key, ty, "falloff_type", 3)?;
            init_falloff_curve(e, key, ty, "curfalloff")?;
        }
        11 => {
            int_if(e, key, ty, "operation", 2)?;
            int_if(e, key, ty, "solver", 1)?;
            int_if(e, key, ty, "flag", 2)?;
            floats_if(e, key, ty, "double_threshold", &[1e-6])?;
        }
        13 => {
            floats_if(e, key, ty, "split_angle", &[30.0_f32.to_radians()])?;
            int_if(e, key, ty, "flags", 6)?;
        }
        15 => {
            int_if(e, key, ty, "projectors_num", 1)?;
            int_if(e, key, ty, "num_projectors", 1)?;
            for field in ["aspectx", "aspecty", "scalex", "scaley"] {
                floats_if(e, key, ty, field, &[1.0])?;
            }
        }
        16 => {
            floats_if(e, key, ty, "fac", &[0.5])?;
            int_if(e, key, ty, "flag", 0b1110)?;
            int_if(e, key, ty, "repeat", 1)?;
        }
        34 => {
            int_if(e, key, ty, "axis", 2)?;
            int_if(e, key, ty, "steps", 16)?;
            int_if(e, key, ty, "render_steps", 16)?;
            int_if(e, key, ty, "iter", 1)?;
            int_if(e, key, ty, "flag", 32)?;
            floats_if(e, key, ty, "angle", &[std::f32::consts::TAU])?;
            floats_if(e, key, ty, "merge_dist", &[0.01])?;
        }
        36 => {
            floats_if(e, key, ty, "mask_constant", &[1.0])?;
            floats_if(e, key, ty, "add_threshold", &[0.01])?;
            floats_if(e, key, ty, "rem_threshold", &[0.01])?;
            init_falloff_curve(e, key, ty, "cmap_curve")?;
        }
        37 => {
            floats_if(e, key, ty, "mask_constant", &[1.0])?;
            int_if(e, key, ty, "mix_mode", 1)?;
            int_if(e, key, ty, "mix_set", 5)?;
        }
        38 => {
            int_if(e, key, ty, "proximity_mode", 1)?;
            int_if(e, key, ty, "proximity_flags", 1)?;
            floats_if(e, key, ty, "mask_constant", &[1.0])?;
            floats_if(e, key, ty, "max_dist", &[1.0])?;
            init_falloff_curve(e, key, ty, "cmap_curve")?;
        }
        41 => {
            int_if(e, key, ty, "depth", 4)?;
            int_if(e, key, ty, "flag", 1)?;
            int_if(e, key, ty, "mode", 3)?;
            floats_if(e, key, ty, "threshold", &[1.0])?;
            floats_if(e, key, ty, "scale", &[0.9])?;
            floats_if(e, key, ty, "hermite_num", &[1.0])?;
            floats_if(e, key, ty, "voxel_size", &[0.1])?;
        }
        44 => {
            int_if(e, key, ty, "quad_method", 3)?;
            int_if(e, key, ty, "min_vertices", 4)?;
        }
        45 => {
            int_if(e, key, ty, "axis_v", 1)?;
            floats_if(e, key, ty, "scale", &[1.0, 1.0])?;
            floats_if(e, key, ty, "center", &[0.5, 0.5])?;
        }
        48 => {
            int_if(e, key, ty, "flag", 10)?;
            floats_if(e, key, ty, "offset", &[0.02])?;
            floats_if(e, key, ty, "crease_weight", &[1.0])?;
        }
        50 => {
            floats_if(e, key, ty, "mix_factor", &[1.0])?;
            floats_if(e, key, ty, "mix_limit", &[std::f32::consts::PI])?;
        }
        55 => floats_if(e, key, ty, "merge_dist", &[0.001])?,
        52 => {
            int_if(e, key, ty, "read_flag", 1 | 2 | 4 | 8 | 32)?;
            floats_if(e, key, ty, "velocity_scale", &[1.0])?;
        }
        1 => {
            e.int(key, "subdivType", 0)?;
            e.int(key, "levels", 1)?;
            e.int(key, "renderLevels", 2)?;
            e.int(key, "quality", 3)?;
        }
        5 => {
            e.int(key, "axis", 1)?;
            e.int(key, "flag", 1 << 3)?;
            floats_if(e, key, ty, "tolerance", &[0.001_f32])?;
        }
        8 => {
            int_if(e, key, ty, "deformflag", 1)?;
        }
        12 => {
            e.int(key, "count", 2)?;
            int_if(e, key, ty, "offset_type", 2)?;
            floats_if(e, key, ty, "scale", &[1.0_f32, 0.0, 0.0])?;
            floats_if(e, key, ty, "length", &[1.0_f32])?;
            floats_if(e, key, ty, "merge_dist", &[0.01_f32])?;
        }

        21 => int_if(e, key, ty, "flag", (1 << 3) | (1 << 4) | (1 << 5))?,
        22 => super::physics_modifiers::cloth(e, key, None)?,
        23 => {
            e.floats(key, "time_x", &[-1000.])?;
            e.floats(key, "time_xnew", &[-1000.])?;
        }
        40 => e.int(key, "type", 1)?,
        56 => e.floats(key, "time", &[-1.])?,
        24 => {
            e.floats(key, "value", &[0.1_f32])?;
            e.int(key, "res", 1)?;
            int_if(e, key, ty, "mat", -1)?;
            int_if(e, key, ty, "affect_type", 1)?;
            int_if(e, key, ty, "lim_flags", 8)?;
            floats_if(e, key, ty, "profile", &[0.5_f32])?;
            floats_if(e, key, ty, "bevel_angle", &[std::f32::consts::FRAC_PI_6])?;
        }
        28 => {
            int_if(e, key, ty, "mode", 1)?;
            floats_if(e, key, ty, "factor", &[std::f32::consts::FRAC_PI_4])?;
            floats_if(e, key, ty, "limit", &[0.0_f32, 1.0])?;
        }
        33 => {
            floats_if(e, key, ty, "offset", &[0.01_f32])?;
            floats_if(e, key, ty, "offset_fac", &[-1.0_f32])?;
            int_if(e, key, ty, "flag", 1)?;
        }
        39 => {
            int_if(e, key, ty, "resolution", 7)?;
            int_if(e, key, ty, "viewport_resolution", 7)?;
            int_if(e, key, ty, "spatial_size", 50)?;
            floats_if(e, key, ty, "wind_velocity", &[30.0_f32])?;
            floats_if(e, key, ty, "damp", &[0.5_f32])?;
            floats_if(e, key, ty, "smallest_wave", &[0.01_f32])?;
            floats_if(e, key, ty, "depth", &[200.0_f32])?;
            floats_if(e, key, ty, "wave_scale", &[1.0_f32])?;
            floats_if(e, key, ty, "chop_amount", &[1.0_f32])?;
            floats_if(e, key, ty, "time", &[1.0_f32])?;
            floats_if(e, key, ty, "fetch_jonswap", &[120.0_f32])?;
            int_if(e, key, ty, "bakestart", 1)?;
            int_if(e, key, ty, "bakeend", 250)?;
            int_if(e, key, ty, "repeat_x", 1)?;
            int_if(e, key, ty, "repeat_y", 1)?;
            floats_if(e, key, ty, "size", &[1.0_f32])?;
            floats_if(e, key, ty, "foam_fade", &[0.98_f32])?;
        }
        49 => {
            int_if(e, key, ty, "vmap_mode", 0x0100_0110)?;
            int_if(e, key, ty, "emap_mode", 0x0200_0120)?;
            int_if(e, key, ty, "lmap_mode", 0x0400_0990)?;
            int_if(e, key, ty, "pmap_mode", 0x0800_0180)?;
            floats_if(e, key, ty, "map_max_distance", &[1.0_f32])?;
            floats_if(e, key, ty, "map_ray_radius", &[0.0_f32])?;
            floats_if(e, key, ty, "islands_precision", &[0.0_f32])?;
            ints_if(e, key, ty, "layers_select_src", &[-2_i32; 5])?;
            ints_if(e, key, ty, "layers_select_dst", &[-2_i32; 5])?;
            int_if(e, key, ty, "mix_mode", 0)?;
            floats_if(e, key, ty, "mix_factor", &[1.0_f32])?;
            int_if(e, key, ty, "flags", 1)?;
        }
        _ => {}
    }
    Ok(())
}

fn ints_if(e: &mut Edit<'_>, key: Key, ty: &str, field: &str, values: &[i32]) -> Result<()> {
    if has_field(e, ty, field) {
        let endian = e.file.header().endian;
        let dst = e.field(key, field)?;
        if dst.len() != values.len() * 4 {
            return Err(ShimError::value(format!("invalid {field} int array")));
        }
        for (chunk, &v) in dst.as_chunks_mut::<4>().0.iter_mut().zip(values) {
            match endian {
                ba_blend::Endian::Little => *chunk = v.to_le_bytes(),
                ba_blend::Endian::Big => *chunk = v.to_be_bytes(),
            }
        }
    }
    Ok(())
}
