//! Object modifiers and their settings.

use super::{Field, Handle, Key, Kind, NativeEngine, Record, Result, ShimError, Value, json};

pub(super) fn mapping(record: Record<'_>, name: &str) -> Option<Field> {
    use Field::*;
    const MAX: f64 = f32::MAX as f64;
    Some(match (record.ty(), name) {
        (ty, "show_render") if ty.ends_with("ModifierData") => Bit(
            if ty == "ModifierData" {
                "mode"
            } else {
                "modifier.mode"
            },
            2,
        ),
        (ty, "show_viewport") if ty.ends_with("ModifierData") => Bit(
            if ty == "ModifierData" {
                "mode"
            } else {
                "modifier.mode"
            },
            1,
        ),
        ("SubsurfModifierData", "levels") => Int("levels", 0, 11),
        ("SubsurfModifierData", "use_creases") => Bit("flags", 16),
        ("SubsurfModifierData", "uv_smooth") => Enum(
            "uv_smooth",
            &[
                ("NONE", 0),
                ("PRESERVE_CORNERS", 1),
                ("PRESERVE_CORNERS_AND_JUNCTIONS", 2),
                ("PRESERVE_CORNERS_JUNCTIONS_AND_CONCAVE", 3),
                ("PRESERVE_BOUNDARIES", 4),
                ("ALL", 5),
            ],
        ),
        ("SubsurfModifierData", "boundary_smooth") => {
            Enum("boundary_smooth", &[("ALL", 0), ("PRESERVE_CORNERS", 1)])
        }
        ("BooleanModifierData", "operation") => Enum(
            "operation",
            &[("INTERSECT", 0), ("UNION", 1), ("DIFFERENCE", 2)],
        ),
        ("BooleanModifierData", "solver") => {
            Enum("solver", &[("FLOAT", 0), ("EXACT", 1), ("MANIFOLD", 2)])
        }
        ("BooleanModifierData", "operand_type") => {
            MaskedEnum("flag", 6, &[("OBJECT", 2), ("COLLECTION", 4)])
        }
        ("BooleanModifierData", "use_self") => Bit("flag", 1),
        ("BooleanModifierData", "use_hole_tolerant") => Bit("flag", 8),
        ("BooleanModifierData", "material_mode") => {
            Enum("material_mode", &[("INDEX", 0), ("TRANSFER", 1)])
        }
        ("BooleanModifierData", "double_threshold") => Number("double_threshold", 0., 1.),
        ("SubsurfModifierData", "render_levels") => Int("renderLevels", 0, 11),
        ("MultiresModifierData", "levels") => Int("lvl", 0, 11),
        ("MultiresModifierData", "render_levels") => Int("renderlvl", 0, 11),
        ("MultiresModifierData", "sculpt_levels") => Int("sculptlvl", 0, 11),
        ("BuildModifierData", "frame_start") => Number("start", -1048574., 1048574.),
        ("BuildModifierData", "frame_duration") => Number("length", 1., 1048574.),
        ("BuildModifierData", "use_random_order") => Bit("flag", 1),
        ("BuildModifierData", "use_reverse") => Bit("flag", 2),
        ("BuildModifierData", "seed") => Int("seed", 1, 1048574),
        ("HookModifierData", "strength") => Number("force", 0., 1.),
        ("HookModifierData", "falloff_radius") => Number("falloff", 0., MAX),
        ("HookModifierData", "center") => Vector("cent", 3),
        ("HookModifierData", "subtarget") => Text("subtarget"),
        ("HookModifierData", "vertex_group") => Text("name"),
        ("HookModifierData", "use_falloff_uniform") => Bit("flag", 1),
        ("HookModifierData", "invert_vertex_group") => Bit("flag", 2),
        ("HookModifierData", "falloff_type") => Enum(
            "falloff_type",
            &[
                ("NONE", 0),
                ("CURVE", 1),
                ("SHARP", 2),
                ("SMOOTH", 3),
                ("ROOT", 4),
                ("LINEAR", 5),
                ("CONSTANT", 6),
                ("SPHERE", 7),
                ("INVERSE_SQUARE", 8),
            ],
        ),
        ("WeldModifierData", "mode") => Enum("mode", &[("ALL", 0), ("CONNECTED", 1)]),
        ("WeldModifierData", "merge_threshold") => Number("merge_dist", 0., MAX),
        ("WeldModifierData", "vertex_group") => Text("defgrp_name"),
        ("WeldModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("WeldModifierData", "loose_edges") => Bit("flag", 2),
        ("ScrewModifierData", "axis") => Enum("axis", &[("X", 0), ("Y", 1), ("Z", 2)]),
        ("ScrewModifierData", "steps") => Int("steps", 1, 10000),
        ("ScrewModifierData", "render_steps") => Int("render_steps", 1, 10000),
        ("ScrewModifierData", "iterations") => Int("iter", 1, 10000),
        ("ScrewModifierData", "angle") => Number("angle", -MAX, MAX),
        ("ScrewModifierData", "screw_offset") => Number("screw_ofs", -MAX, MAX),
        ("ScrewModifierData", "merge_threshold") => Number("merge_dist", 0., MAX),
        ("ScrewModifierData", "use_normal_flip") => Bit("flag", 1),
        ("ScrewModifierData", "use_normal_calculate") => Bit("flag", 2),
        ("ScrewModifierData", "use_object_screw_offset") => Bit("flag", 4),
        ("ScrewModifierData", "use_smooth_shade") => Bit("flag", 32),
        ("ScrewModifierData", "use_stretch_u") => Bit("flag", 64),
        ("ScrewModifierData", "use_stretch_v") => Bit("flag", 128),
        ("ScrewModifierData", "use_merge_vertices") => Bit("flag", 256),
        ("WireframeModifierData", "thickness") => Number("offset", -MAX, MAX),
        ("WireframeModifierData", "thickness_vertex_group") => Number("offset_fac_vg", 0., 1.),
        ("WireframeModifierData", "offset") => Number("offset_fac", -MAX, MAX),
        ("WireframeModifierData", "vertex_group") => Text("defgrp_name"),
        ("WireframeModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("WireframeModifierData", "use_replace") => Bit("flag", 2),
        ("WireframeModifierData", "use_boundary") => Bit("flag", 4),
        ("WireframeModifierData", "use_even_offset") => Bit("flag", 8),
        ("WireframeModifierData", "use_relative_offset") => Bit("flag", 16),
        ("WireframeModifierData", "use_crease") => Bit("flag", 32),
        ("WireframeModifierData", "crease_weight") => Number("crease_weight", -MAX, MAX),
        ("WireframeModifierData", "material_offset") => Int("mat_ofs", -32768, 32767),
        ("DecimateModifierData", "decimate_type") => {
            Enum("mode", &[("COLLAPSE", 0), ("UNSUBDIV", 1), ("DISSOLVE", 2)])
        }
        ("DecimateModifierData", "ratio") => Number("percent", 0., 1.),
        ("DecimateModifierData", "iterations") => Int("iter", 0, 32767),
        ("DecimateModifierData", "angle_limit") => Number("angle", 0., std::f64::consts::PI),
        ("DecimateModifierData", "vertex_group") => Text("defgrp_name"),
        ("DecimateModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("DecimateModifierData", "use_collapse_triangulate") => Bit("flag", 2),
        ("DecimateModifierData", "use_dissolve_boundaries") => Bit("flag", 4),
        ("DecimateModifierData", "use_symmetry") => Bit("flag", 8),
        ("DecimateModifierData", "symmetry_axis") => {
            Enum("symmetry_axis", &[("X", 0), ("Y", 1), ("Z", 2)])
        }
        ("DecimateModifierData", "vertex_group_factor") => Number("defgrp_factor", 0., 1000.),
        ("DecimateModifierData", "delimit") => FlagSet(
            "delimit",
            &[
                ("NORMAL", 1),
                ("MATERIAL", 2),
                ("SEAM", 4),
                ("SHARP", 8),
                ("UV", 16),
            ],
        ),
        ("RemeshModifierData", "mode") => Enum(
            "mode",
            &[("BLOCKS", 0), ("SMOOTH", 1), ("SHARP", 2), ("VOXEL", 3)],
        ),
        ("RemeshModifierData", "scale") => Number("scale", 0., 0.99),
        ("RemeshModifierData", "threshold") => Number("threshold", 0., 1.),
        ("RemeshModifierData", "octree_depth") => Int("depth", 1, 24),
        ("RemeshModifierData", "sharpness") => Number("hermite_num", -MAX, MAX),
        ("RemeshModifierData", "voxel_size") => Number("voxel_size", 0., MAX),
        ("RemeshModifierData", "adaptivity") => Number("adaptivity", 0., 1.),
        ("RemeshModifierData", "use_remove_disconnected") => Bit("flag", 1),
        ("RemeshModifierData", "use_smooth_shade") => Bit("flag", 2),
        ("EdgeSplitModifierData", "split_angle") => Number("split_angle", 0., std::f64::consts::PI),
        ("EdgeSplitModifierData", "use_edge_angle") => Bit("flags", 2),
        ("EdgeSplitModifierData", "use_edge_sharp") => Bit("flags", 4),
        ("TriangulateModifierData", "quad_method") => Enum(
            "quad_method",
            &[
                ("BEAUTY", 0),
                ("FIXED", 1),
                ("FIXED_ALTERNATE", 2),
                ("SHORTEST_DIAGONAL", 3),
                ("LONGEST_DIAGONAL", 4),
            ],
        ),
        ("TriangulateModifierData", "ngon_method") => {
            Enum("ngon_method", &[("BEAUTY", 0), ("CLIP", 1)])
        }
        ("TriangulateModifierData", "min_vertices") => Int("min_vertices", 4, i32::MAX as i64),
        ("TriangulateModifierData", "keep_custom_normals") => Bit("flag", 2),
        ("NormalEditModifierData", "mode") => Enum("mode", &[("RADIAL", 0), ("DIRECTIONAL", 1)]),
        ("NormalEditModifierData", "mix_mode") => Enum(
            "mix_mode",
            &[("COPY", 0), ("ADD", 1), ("SUB", 2), ("MUL", 3)],
        ),
        ("NormalEditModifierData", "mix_factor") => Number("mix_factor", 0., 1.),
        ("NormalEditModifierData", "mix_limit") => Number("mix_limit", 0., std::f64::consts::PI),
        ("NormalEditModifierData", "offset") => Vector("offset", 3),
        ("NormalEditModifierData", "vertex_group") => Text("defgrp_name"),
        ("NormalEditModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("NormalEditModifierData", "use_direction_parallel") => Bit("flag", 2),
        ("NormalEditModifierData", "no_polynors_fix") => Bit("flag", 4),
        ("UVWarpModifierData", "axis_u") => Enum("axis_u", &[("X", 0), ("Y", 1), ("Z", 2)]),
        ("UVWarpModifierData", "axis_v") => Enum("axis_v", &[("X", 0), ("Y", 1), ("Z", 2)]),
        ("UVWarpModifierData", "center") => Vector("center", 2),
        ("UVWarpModifierData", "offset") => Vector("offset", 2),
        ("UVWarpModifierData", "scale") => Vector("scale", 2),
        ("UVWarpModifierData", "rotation") => Number("rotation", -MAX, MAX),
        ("UVWarpModifierData", "vertex_group") => Text("vgroup_name"),
        ("UVWarpModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("UVWarpModifierData", "bone_from") => Text("bone_src"),
        ("UVWarpModifierData", "bone_to") => Text("bone_dst"),
        ("UVProjectModifierData" | "UVWarpModifierData", "uv_layer") => Text("uvlayer_name"),
        ("UVProjectModifierData", "projector_count") => {
            Int(NativeEngine::uv_projector_count_field(record), 1, 10)
        }
        ("UVProjectModifierData", "aspect_x") => Number("aspectx", 1., MAX),
        ("UVProjectModifierData", "aspect_y") => Number("aspecty", 1., MAX),
        ("UVProjectModifierData", "scale_x") => Number("scalex", 0., MAX),
        ("UVProjectModifierData", "scale_y") => Number("scaley", 0., MAX),
        ("WeightVGEditModifierData" | "WeightVGProximityModifierData", "vertex_group") => {
            Text("defgrp_name")
        }
        (
            "WeightVGEditModifierData"
            | "WeightVGProximityModifierData"
            | "WeightVGMixModifierData",
            "mask_vertex_group",
        ) => Text("mask_defgrp_name"),
        (
            "WeightVGEditModifierData"
            | "WeightVGProximityModifierData"
            | "WeightVGMixModifierData",
            "mask_constant",
        ) => Number("mask_constant", 0., 1.),
        ("WeightVGMixModifierData", "vertex_group_a") => Text("defgrp_name_a"),
        ("WeightVGMixModifierData", "vertex_group_b") => Text("defgrp_name_b"),
        ("WeightVGMixModifierData", "default_weight_a") => Number("default_weight_a", 0., 1.),
        ("WeightVGMixModifierData", "default_weight_b") => Number("default_weight_b", 0., 1.),
        ("WeightVGMixModifierData", "mix_mode") => Enum(
            "mix_mode",
            &[
                ("SET", 1),
                ("ADD", 2),
                ("SUB", 3),
                ("MUL", 4),
                ("DIV", 5),
                ("DIF", 6),
                ("AVG", 7),
                ("MIN", 8),
                ("MAX", 9),
            ],
        ),
        ("WeightVGMixModifierData", "mix_set") => Enum(
            "mix_set",
            &[("ALL", 1), ("A", 2), ("B", 3), ("OR", 4), ("AND", 5)],
        ),
        ("WeightVGMixModifierData", "invert_mask_vertex_group") => Bit("flag", 1),
        ("WeightVGMixModifierData", "normalize") => Bit("flag", 2),
        ("WeightVGMixModifierData", "invert_vertex_group_a") => Bit("flag", 4),
        ("WeightVGMixModifierData", "invert_vertex_group_b") => Bit("flag", 8),
        ("WeightVGEditModifierData" | "WeightVGProximityModifierData", "falloff_type") => Enum(
            "falloff_type",
            &[
                ("LINEAR", 0),
                ("CURVE", 1),
                ("SHARP", 2),
                ("SMOOTH", 3),
                ("ROOT", 4),
                ("ICON_SPHERECURVE", 7),
                ("RANDOM", 8),
                ("STEP", 9),
            ],
        ),
        ("WeightVGEditModifierData", "default_weight") => Number("default_weight", 0., 1.),
        ("WeightVGEditModifierData", "add_threshold") => Number("add_threshold", 0., 1.),
        ("WeightVGEditModifierData", "remove_threshold") => Number("rem_threshold", 0., 1.),
        ("WeightVGEditModifierData", "normalize") => Bit("edit_flags", 1),
        ("WeightVGEditModifierData", "invert_falloff") => Bit("edit_flags", 2),
        ("WeightVGEditModifierData", "invert_mask_vertex_group") => Bit("edit_flags", 4),
        ("WeightVGEditModifierData", "use_add") => Bit("edit_flags", 8),
        ("WeightVGEditModifierData", "use_remove") => Bit("edit_flags", 16),
        ("WeightVGProximityModifierData", "proximity_mode") => {
            Enum("proximity_mode", &[("OBJECT", 1), ("GEOMETRY", 2)])
        }
        ("WeightVGProximityModifierData", "proximity_geometry") => FlagSet(
            "proximity_flags",
            &[("VERTEX", 1), ("EDGE", 2), ("FACE", 4)],
        ),
        ("WeightVGProximityModifierData", "invert_mask_vertex_group") => Bit("proximity_flags", 8),
        ("WeightVGProximityModifierData", "invert_falloff") => Bit("proximity_flags", 16),
        ("WeightVGProximityModifierData", "normalize") => Bit("proximity_flags", 32),
        ("WeightVGProximityModifierData", "min_dist") => Number("min_dist", 0., MAX),
        ("WeightVGProximityModifierData", "max_dist") => Number("max_dist", 0., MAX),
        ("SubsurfModifierData", "subdivision_type") => {
            Enum("subdivType", &[("CATMULL_CLARK", 0), ("SIMPLE", 1)])
        }
        ("SolidifyModifierData", "thickness") => Number("offset", -MAX, MAX),
        ("SolidifyModifierData", "offset") => Number("offset_fac", -MAX, MAX),
        ("SolidifyModifierData", "use_rim") => Bit("flag", 1 << 0),
        ("SolidifyModifierData", "use_even_offset") => Bit("flag", 1 << 1),
        ("SolidifyModifierData", "use_quality_normals") => Bit("flag", 1 << 2),
        ("SolidifyModifierData", "invert_vertex_group") => Bit("flag", 1 << 3),
        ("SolidifyModifierData", "use_flat_faces") => Bit("flag", 1 << 8),
        ("SolidifyModifierData", "use_flip_normals") => Bit("flag", 1 << 5),
        ("SolidifyModifierData", "use_rim_only") => Bit("flag", 1 << 6),
        ("SolidifyModifierData", "material_offset") => Int("mat_ofs", -32768, 32767),
        ("SolidifyModifierData", "material_offset_rim") => Int("mat_ofs_rim", -32768, 32767),
        ("ArrayModifierData", "count") => Int("count", 1, i64::from(i32::MAX)),
        ("ArrayModifierData", "fit_type") => Enum(
            "fit_type",
            &[("FIXED_COUNT", 0), ("FIT_LENGTH", 1), ("FIT_CURVE", 2)],
        ),
        ("ArrayModifierData", "fit_length") => Number("length", 0., MAX),
        ("ArrayModifierData", "use_constant_offset") => Bit("offset_type", 1 << 0),
        ("ArrayModifierData", "use_relative_offset") => Bit("offset_type", 1 << 1),
        ("ArrayModifierData", "use_object_offset") => Bit("offset_type", 1 << 2),
        ("ArrayModifierData", "constant_offset_displace") => Vector("offset", 3),
        ("ArrayModifierData", "relative_offset_displace") => Vector("scale", 3),
        ("ArrayModifierData", "use_merge_vertices") => Bit("flags", 1 << 0),
        ("ArrayModifierData", "use_merge_vertices_cap") => Bit("flags", 1 << 1),
        ("ArrayModifierData", "merge_threshold") => Number("merge_dist", 0., MAX),
        ("BevelModifierData", "width" | "width_pct") => Number("value", 0., MAX),
        ("BevelModifierData", "segments") => Int("res", 1, 1000),
        ("BevelModifierData", "profile") => Number("profile", 0., 1.),
        ("BevelModifierData", "angle_limit") => Number("bevel_angle", 0., std::f64::consts::PI),
        ("BevelModifierData", "affect") => Enum("affect_type", &[("VERTICES", 0), ("EDGES", 1)]),
        ("BevelModifierData", "offset_type") => Enum(
            "val_flags",
            &[
                ("OFFSET", 0),
                ("WIDTH", 1),
                ("DEPTH", 2),
                ("PERCENT", 3),
                ("ABSOLUTE", 4),
            ],
        ),
        ("BevelModifierData", "limit_method") => Enum(
            "lim_flags",
            &[("NONE", 0), ("VGROUP", 4), ("ANGLE", 8), ("WEIGHT", 16)],
        ),
        ("BevelModifierData", "invert_vertex_group") => Bit("flags", 1 << 2),
        ("BevelModifierData", "use_clamp_overlap") => InvBit("flags", 1 << 13),
        ("BevelModifierData", "loop_slide") => InvBit("flags", 1 << 14),
        ("BevelModifierData", "harden_normals") => Bit("flags", -32768),
        ("BevelModifierData", "material") => Int("mat", -1, 32767),
        ("MirrorModifierData", "use_clip") => Bit("flag", 1 << 0),
        ("MirrorModifierData", "use_mirror_u") => Bit("flag", 1 << 1),
        ("MirrorModifierData", "use_mirror_v") => Bit("flag", 1 << 2),
        ("MirrorModifierData", "use_axis") => BoolBits("flag", &[1 << 3, 1 << 4, 1 << 5]),
        ("MirrorModifierData", "use_mirror_vertex_groups") => Bit("flag", 1 << 6),
        ("MirrorModifierData", "use_mirror_merge") => InvBit("flag", 1 << 7),
        ("MirrorModifierData", "use_bisect_axis") => BoolBits("flag", &[1 << 8, 1 << 9, 1 << 10]),
        ("MirrorModifierData", "use_bisect_flip_axis") => {
            BoolBits("flag", &[1 << 11, 1 << 12, 1 << 13])
        }
        ("MirrorModifierData", "merge_threshold") => Number("tolerance", 0., MAX),
        ("MirrorModifierData", "bisect_threshold") => Number("bisect_threshold", 0., MAX),
        ("MeshSeqCacheModifierData", "object_path") => Text("object_path"),
        ("MeshSeqCacheModifierData", "read_data") => FlagSet(
            "read_flag",
            &[
                ("VERT", 1),
                ("POLY", 2),
                ("UV", 4),
                ("COLOR", 8),
                ("ATTRIBUTES", 32),
            ],
        ),
        ("MeshSeqCacheModifierData", "use_vertex_interpolation") => Bit("read_flag", 1 << 4),
        ("MeshSeqCacheModifierData", "velocity_scale") => Number("velocity_scale", -MAX, MAX),
        ("DisplaceModifierData", "strength") => Number("strength", -MAX, MAX),
        ("DisplaceModifierData", "mid_level") => Number("midlevel", -MAX, MAX),
        ("DisplaceModifierData", "direction") => Enum(
            "direction",
            &[
                ("X", 0),
                ("Y", 1),
                ("Z", 2),
                ("NORMAL", 3),
                ("RGB_TO_XYZ", 4),
                ("CUSTOM_NORMAL", 5),
            ],
        ),
        ("DisplaceModifierData", "space") => Enum("space", &[("LOCAL", 0), ("GLOBAL", 1)]),
        ("DisplaceModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("SimpleDeformModifierData", "deform_method") => Enum(
            "mode",
            &[("TWIST", 1), ("BEND", 2), ("TAPER", 3), ("STRETCH", 4)],
        ),
        ("SimpleDeformModifierData", "deform_axis") => {
            Enum("deform_axis", &[("X", 0), ("Y", 1), ("Z", 2)])
        }
        ("SimpleDeformModifierData", "factor" | "angle") => Number("factor", -MAX, MAX),
        ("SimpleDeformModifierData", "limits") => Vector("limit", 2),
        ("SimpleDeformModifierData", "vertex_group") => Text("vgroup_name"),
        ("SimpleDeformModifierData", "invert_vertex_group") => Bit("flag", 1),
        ("ArmatureModifierData", "use_vertex_groups") => Bit("deformflag", 1 << 0),
        ("ArmatureModifierData", "use_bone_envelopes") => Bit("deformflag", 1 << 1),
        ("ArmatureModifierData", "use_deform_preserve_volume") => Bit("deformflag", 1 << 2),
        ("ArmatureModifierData", "use_multi_modifier") => Bit("multi", 1),
        ("ArmatureModifierData", "invert_vertex_group") => Bit("deformflag", 1 << 4),
        ("OceanModifierData", "geometry_mode") => {
            Enum("geometry_mode", &[("GENERATE", 0), ("DISPLACE", 1)])
        }
        ("OceanModifierData", "resolution") => Int("resolution", 1, 1024),
        ("OceanModifierData", "viewport_resolution") => Int("viewport_resolution", 1, 1024),
        ("OceanModifierData", "spatial_size") => Int("spatial_size", 1, 10000),
        ("OceanModifierData", "wind_velocity") => Number("wind_velocity", -MAX, MAX),
        ("OceanModifierData", "damping") => Number("damp", 0., 1.),
        ("OceanModifierData", "wave_scale_min") => Number("smallest_wave", 0., MAX),
        ("OceanModifierData", "depth") => Number("depth", 0., MAX),
        ("OceanModifierData", "wave_alignment") => Number("wave_alignment", 0., 1.),
        ("OceanModifierData", "wave_direction") => Number("wave_direction", -MAX, MAX),
        ("OceanModifierData", "wave_scale") => Number("wave_scale", 0., MAX),
        ("OceanModifierData", "choppiness") => Number("chop_amount", 0., MAX),
        ("OceanModifierData", "time") => Number("time", -MAX, MAX),
        ("OceanModifierData", "repeat_x") => Int("repeat_x", 1, 1024),
        ("OceanModifierData", "repeat_y") => Int("repeat_y", 1, 1024),
        ("OceanModifierData", "random_seed") => Int("seed", 0, i32::MAX as i64),
        ("OceanModifierData", "size") => Number("size", 0., MAX),
        ("OceanModifierData", "use_foam") => Bit("flag", 1 << 0),
        ("OceanModifierData", "use_normals") => Bit("flag", 1 << 1),
        ("OceanModifierData", "foam_layer_name") => Text("foamlayername"),
        ("DataTransferModifierData", "use_object_transform") => Bit("flags", 1 << 0),
        ("DataTransferModifierData", "use_max_distance") => Bit("flags", 1 << 1),
        ("DataTransferModifierData", "invert_vertex_group") => Bit("flags", 1 << 2),
        ("DataTransferModifierData", "max_distance") => Number("map_max_distance", 0., MAX),
        ("DataTransferModifierData", "ray_radius") => Number("map_ray_radius", 0., MAX),
        ("DataTransferModifierData", "islands_precision") => Number("islands_precision", 0., 1.),
        ("DataTransferModifierData", "mix_factor") => Number("mix_factor", 0., 1.),
        ("DataTransferModifierData", "mix_mode") => Enum(
            "mix_mode",
            &[
                ("REPLACE", 0),
                ("ABOVE_THRESHOLD", 1),
                ("BELOW_THRESHOLD", 2),
                ("MIX", 16),
                ("ADD", 17),
                ("SUB", 18),
                ("MUL", 19),
            ],
        ),
        ("DataTransferModifierData", "vert_mapping") => Enum(
            "vmap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("NEAREST", 0x0100_0110),
                ("EDGE_NEAREST", 0x0100_0120),
                ("EDGEINTERP_NEAREST", 0x0100_0520),
                ("POLY_NEAREST", 0x0100_0180),
                ("POLYINTERP_NEAREST", 0x0100_0580),
                ("POLYINTERP_VNORPROJ", 0x0100_0680),
                ("PROJECTED_FACE_INTERPOLATED", 0x0100_0680),
            ],
        ),
        ("DataTransferModifierData", "edge_mapping") => Enum(
            "emap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("VERT_NEAREST", 0x0200_0110),
                ("NEAREST", 0x0200_0120),
                ("POLY_NEAREST", 0x0200_0180),
                ("EDGEINTERP_VNORPROJ", 0x0200_0610),
            ],
        ),
        ("DataTransferModifierData", "loop_mapping") => Enum(
            "lmap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("NEAREST_NORMAL", 0x0400_0950),
                ("NEAREST_POLYNOR", 0x0400_0990),
                ("NEAREST_POLY", 0x0400_0180),
                ("POLYINTERP_NEAREST", 0x0400_0580),
                ("POLYINTERP_LNORPROJ", 0x0400_0680),
                ("PROJECTED_FACE_INTERPOLATED", 0x0400_0680),
            ],
        ),
        ("DataTransferModifierData", "poly_mapping") => Enum(
            "pmap_mode",
            &[
                ("TOPOLOGY", 0x0F00_0000),
                ("NEAREST", 0x0800_0180),
                ("NORMAL", 0x0800_0880),
                ("POLYINTERP_PNORPROJ", 0x0800_0680),
                ("PROJECTED_FACE_INTERPOLATED", 0x0800_0680),
            ],
        ),
        (ty, "vertex_group")
            if ty.ends_with("ModifierData") && record.field("defgrp_name").is_some() =>
        {
            Text("defgrp_name")
        }
        ("WarpModifierData", "invert_vertex_group") => Bit("flag", 1 << 1),
        (ty, "invert_vertex_group")
            if record.field("flag").is_some()
                && matches!(ty, "MaskModifierData" | "WaveModifierData") =>
        {
            Bit("flag", 1)
        }
        _ => return None,
    })
}

pub(super) fn get(e: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let v = e.value(h)?;
    if (v.ty(), path) == ("DecimateModifierData", "face_count") {
        if v.int("modifier.mode") & 1 == 0 {
            return Ok(Some(json!(v.int("face_count"))));
        }
        return crate::blend_bridge::decimate_face_count(e.document(), h.owner(), h.old())
            .map(|count| Some(json!(count)))
            .map_err(|err| ShimError::value(format!("Decimate face_count: {err:#}")));
    }
    if v.ty() == "HookModifierData" {
        return Ok(match path {
            "matrix_inverse" => Some(json!(v.floats::<16>("parentinv").as_chunks::<4>().0)),
            "vertex_indices" => {
                let endian = v.header().endian;
                let count = v.int(hook_index_count(v)).max(0) as usize;
                let indices = v
                    .data("indexar")
                    .unwrap_or_default()
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .take(count)
                    .map(|b| endian.u32(*b))
                    .collect::<Vec<_>>();
                Some(json!(indices))
            }
            _ => None,
        });
    }
    if v.ty() != "DataTransferModifierData" {
        return Ok(None);
    }
    const USE_VERT: u32 = 1 << 28;
    const USE_EDGE: u32 = 1 << 29;
    const USE_LOOP: u32 = 1 << 30;
    const USE_POLY: u32 = 1 << 31;
    let flags = v.int("flags") as i32 as u32;
    let dt = v.int("data_types") as i32 as u32;
    let out = match path {
        "object" | "ob_source" => {
            let src_old = v.ptr("ob_source");
            if src_old == 0 {
                Value::Null
            } else if let Some(src) = e.document().get(src_old) {
                json!(src.id_name())
            } else {
                Value::Null
            }
        }
        "use_vert_data" => json!(flags & USE_VERT != 0),
        "use_edge_data" => json!(flags & USE_EDGE != 0),
        "use_loop_data" => json!(flags & USE_LOOP != 0),
        "use_poly_data" => json!(flags & USE_POLY != 0),
        "data_types_verts" => {
            let mut items = Vec::new();
            if dt & (1 << 0) != 0 {
                items.push("VGROUP_WEIGHTS");
            }
            if dt & (1 << 3) != 0 {
                items.push("BEVEL_WEIGHT_VERT");
            }
            if dt & ((1 << 16) | (1 << 27)) != 0 {
                items.push("COLOR_VERTEX");
            }
            json!(items)
        }
        "data_types_edges" => {
            let mut items = Vec::new();
            if dt & (1 << 8) != 0 {
                items.push("SHARP_EDGE");
            }
            if dt & (1 << 9) != 0 {
                items.push("SEAM");
            }
            if dt & (1 << 10) != 0 {
                items.push("CREASE");
            }
            if dt & (1 << 11) != 0 {
                items.push("BEVEL_WEIGHT_EDGE");
            }
            if dt & (1 << 12) != 0 {
                items.push("FREESTYLE_EDGE");
            }
            json!(items)
        }
        "data_types_loops" => {
            let mut items = Vec::new();
            if dt & (1 << 17) != 0 {
                items.push("CUSTOM_NORMAL");
            }
            if dt & ((1 << 28) | (1 << 29)) != 0 {
                items.push("COLOR_CORNER");
            }
            if dt & (1 << 24) != 0 {
                items.push("UV");
            }
            json!(items)
        }
        "data_types_polys" => {
            let mut items = Vec::new();
            if dt & (1 << 25) != 0 {
                items.push("SMOOTH");
            }
            if dt & (1 << 26) != 0 {
                items.push("FREESTYLE_FACE");
            }
            if dt & (1 << 30) != 0 {
                items.push("MATERIAL");
            }
            json!(items)
        }
        "layers_vgroup_select_src"
        | "layers_vcol_loop_select_src"
        | "layers_uv_select_src"
        | "layers_vcol_vert_select_src" => {
            let slot = match path {
                "layers_vgroup_select_src" => 0,
                "layers_vcol_loop_select_src" => 2,
                "layers_uv_select_src" => 3,
                _ => 4,
            };
            let code = v
                .field("layers_select_src")
                .and_then(|f| f.at(slot))
                .map_or(-2, |e| e.int("") as i32);
            match code {
                -1 => json!("ACTIVE"),
                -2 => json!("ALL"),
                -257 => json!("BONE_SELECT"),
                -258 => json!("BONE_DEFORM"),
                idx if idx >= 0 => {
                    let resolved = e.dt_layer_name(v.ptr("ob_source"), slot, idx as usize);
                    resolved.map_or_else(|| json!(idx), |name| json!(name))
                }
                other => json!(other),
            }
        }
        "layers_vgroup_select_dst"
        | "layers_vcol_loop_select_dst"
        | "layers_uv_select_dst"
        | "layers_vcol_vert_select_dst" => {
            let slot = match path {
                "layers_vgroup_select_dst" => 0,
                "layers_vcol_loop_select_dst" => 2,
                "layers_uv_select_dst" => 3,
                _ => 4,
            };
            let code = v
                .field("layers_select_dst")
                .and_then(|f| f.at(slot))
                .map_or(-2, |e| e.int("") as i32);
            match code {
                -1 => json!("ACTIVE"),
                -2 => json!("NAME"),
                -3 => json!("INDEX"),
                idx if idx >= 0 => {
                    let resolved = e.dt_layer_name(h.owner(), slot, idx as usize);
                    resolved.map_or_else(|| json!(idx), |name| json!(name))
                }
                other => json!(other),
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(out))
}

pub(super) fn set(e: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let v = e.value(h)?;
    if (v.ty(), path) == ("FluidModifierData", "fluid_type") {
        let kind = value
            .as_str()
            .ok_or_else(|| ShimError::value("fluid_type expects an enum identifier"))?;
        e.set_fluid_modifier_type(h, kind)?;
        return Ok(true);
    }
    if (v.ty(), path) == ("UVProjectModifierData", "projector_count") {
        let count = value
            .as_i64()
            .ok_or_else(|| ShimError::value("projector_count expects an integer"))?
            .clamp(1, 10);
        let field = NativeEngine::uv_projector_count_field(v);
        e.edit(|edit| {
            let width = edit.file.header().pointer_size;
            edit.int(h.key, field, count)?;
            edit.field(h.key, "projectors")?
                .get_mut(count as usize * width..)
                .ok_or_else(|| ShimError::range("projector count exceeds array"))?
                .fill(0);
            Ok(())
        })?;
        return Ok(true);
    }
    if (v.ty(), path) == ("WeightVGProximityModifierData", "proximity_geometry") {
        let mut flags = v.int("proximity_flags") & !7;
        for item in value
            .as_array()
            .ok_or_else(|| ShimError::value("proximity_geometry expects an array of enum flags"))?
        {
            flags |= match item.as_str() {
                Some("VERTEX") => 1,
                Some("EDGE") => 2,
                Some("FACE") => 4,
                _ => return Err(ShimError::value("invalid proximity_geometry flag")),
            };
        }
        e.edit(|edit| edit.int(h.key, "proximity_flags", flags))?;
        return Ok(true);
    }
    if v.ty() == "HookModifierData" {
        match path {
            "vertex_indices" => {
                return Err(ShimError::read_only("use HookModifier.vertex_indices_set"));
            }
            "subtarget" => {
                let name = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("subtarget expects a bone name"))?;
                let target = v.ptr("object");
                let bind = (target != 0)
                    .then(|| e.hook_bind(h, target, name))
                    .transpose()?;
                e.edit(|edit| {
                    edit.string(h.key, "subtarget", name)?;
                    if let Some(bind) = bind {
                        edit.floats(h.key, "parentinv", &bind)?;
                    }
                    Ok(())
                })?;
                return Ok(true);
            }
            "matrix_inverse" => {
                let rows = value
                    .as_array()
                    .ok_or_else(|| ShimError::value("matrix_inverse expects a 4x4 matrix"))?;
                let mut values = [0.; 16];
                if rows.len() != 4 {
                    return Err(ShimError::value("matrix_inverse expects a 4x4 matrix"));
                }
                for (row, out) in rows.iter().zip(values.chunks_exact_mut(4)) {
                    let cols = row
                        .as_array()
                        .filter(|c| c.len() == 4)
                        .ok_or_else(|| ShimError::value("matrix_inverse expects a 4x4 matrix"))?;
                    for (v, out) in cols.iter().zip(out) {
                        *out = v
                            .as_f64()
                            .ok_or_else(|| ShimError::value("invalid matrix_inverse element"))?
                            as f32;
                    }
                }
                e.edit(|edit| edit.floats(h.key, "parentinv", &values))?;
                return Ok(true);
            }
            _ => {}
        }
    }
    if v.ty() != "DataTransferModifierData" {
        return Ok(false);
    }
    const USE_VERT: u32 = 1 << 28;
    const USE_EDGE: u32 = 1 << 29;
    const USE_LOOP: u32 = 1 << 30;
    const USE_POLY: u32 = 1 << 31;
    const VERT_ALL: u32 = (1 << 0) | (1 << 2) | (1 << 3) | (1 << 16) | (1 << 27);
    const EDGE_ALL: u32 = (1 << 8) | (1 << 9) | (1 << 10) | (1 << 11) | (1 << 12);
    const LOOP_ALL: u32 = (1 << 17) | (1 << 24) | (1 << 28) | (1 << 29);
    const POLY_ALL: u32 = (1 << 25) | (1 << 26) | (1 << 30);

    let key = h.key;
    match path {
        "object" | "ob_source" => {
            if value.is_null() {
                e.set_data_transfer_object(h, None)?;
            } else if let Some(name) = value.as_str() {
                if name.is_empty() {
                    e.set_data_transfer_object(h, None)?;
                } else {
                    let target = e.find(Kind::Object, name)?;
                    e.set_data_transfer_object(h, Some(target))?;
                }
            } else {
                return Err(ShimError::value(
                    "DataTransferModifier.object expects an Object name or null",
                ));
            }
        }
        "use_vert_data" | "use_edge_data" | "use_loop_data" | "use_poly_data" => {
            let enabled = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected boolean"))?;
            let (use_bit, clear_mask) = match path {
                "use_vert_data" => (USE_VERT, VERT_ALL),
                "use_edge_data" => (USE_EDGE, EDGE_ALL),
                "use_loop_data" => (USE_LOOP, LOOP_ALL),
                _ => (USE_POLY, POLY_ALL),
            };
            let mut flags = v.int("flags") as i32 as u32;
            let mut dt = v.int("data_types") as i32 as u32;
            if enabled {
                flags |= use_bit;
            } else {
                flags &= !use_bit;
                dt &= !clear_mask;
            }
            let next_flags = i64::from(flags as i32);
            let next_dt = i64::from(dt as i32);
            e.edit(move |e| {
                e.int(key, "flags", next_flags)?;
                e.int(key, "data_types", next_dt)
            })?;
        }
        "data_types_verts" | "data_types_edges" | "data_types_loops" | "data_types_polys" => {
            let names: Vec<&str> = if let Some(s) = value.as_str() {
                vec![s]
            } else if let Some(arr) = value.as_array() {
                let mut list = Vec::with_capacity(arr.len());
                for item in arr {
                    list.push(
                        item.as_str()
                            .ok_or_else(|| ShimError::value("expected enum flag string"))?,
                    );
                }
                list
            } else {
                return Err(ShimError::value(
                    "expected an array of enum flag strings or a single flag string",
                ));
            };
            let (domain_mask, use_bit, table): (u32, u32, &[(&str, u32)]) = match path {
                "data_types_verts" => (
                    VERT_ALL,
                    USE_VERT,
                    &[
                        ("VGROUP_WEIGHTS", 1 << 0),
                        ("BEVEL_WEIGHT_VERT", 1 << 3),
                        ("COLOR_VERTEX", (1 << 16) | (1 << 27)),
                    ],
                ),
                "data_types_edges" => (
                    EDGE_ALL,
                    USE_EDGE,
                    &[
                        ("SHARP_EDGE", 1 << 8),
                        ("SEAM", 1 << 9),
                        ("CREASE", 1 << 10),
                        ("BEVEL_WEIGHT_EDGE", 1 << 11),
                        ("FREESTYLE_EDGE", 1 << 12),
                    ],
                ),
                "data_types_loops" => (
                    LOOP_ALL,
                    USE_LOOP,
                    &[
                        ("CUSTOM_NORMAL", 1 << 17),
                        ("COLOR_CORNER", (1 << 28) | (1 << 29)),
                        ("UV", 1 << 24),
                    ],
                ),
                _ => (
                    POLY_ALL,
                    USE_POLY,
                    &[
                        ("SMOOTH", 1 << 25),
                        ("POLY_SMOOTH", 1 << 25),
                        ("FREESTYLE_FACE", 1 << 26),
                        ("MATERIAL", 1 << 30),
                    ],
                ),
            };
            let mut bits = 0u32;
            for label in names {
                let found = table
                    .iter()
                    .find(|(item, _)| *item == label)
                    .ok_or_else(|| ShimError::value(path))?
                    .1;
                bits |= found;
            }
            let mut dt = (v.int("data_types") as i32 as u32 & !domain_mask) | bits;
            let mut flags = v.int("flags") as i32 as u32;
            if bits != 0 {
                flags |= use_bit;
            }
            // Keep UI flags consistent with remaining active bits.
            if dt & VERT_ALL != 0 {
                flags |= USE_VERT;
            }
            if dt & EDGE_ALL != 0 {
                flags |= USE_EDGE;
            }
            if dt & LOOP_ALL != 0 {
                flags |= USE_LOOP;
            }
            if dt & POLY_ALL != 0 {
                flags |= USE_POLY;
            }
            let _ = &mut dt;
            let next_dt = i64::from(dt as i32);
            let next_flags = i64::from(flags as i32);
            e.edit(move |e| {
                e.int(key, "data_types", next_dt)?;
                e.int(key, "flags", next_flags)
            })?;
        }
        "layers_vgroup_select_src"
        | "layers_vcol_loop_select_src"
        | "layers_uv_select_src"
        | "layers_vcol_vert_select_src" => {
            let slot = match path {
                "layers_vgroup_select_src" => 0usize,
                "layers_vcol_loop_select_src" => 2,
                "layers_uv_select_src" => 3,
                _ => 4,
            };
            let code: i32 = if let Some(n) = value.as_i64() {
                let idx = i32::try_from(n).map_err(|_| ShimError::range(path))?;
                if idx < 0 && !matches!(idx, -1 | -2 | -257 | -258) {
                    return Err(ShimError::range(path));
                }
                idx
            } else if let Some(s) = value.as_str() {
                match s {
                    "ACTIVE" => -1,
                    "ALL" => -2,
                    "BONE_SELECT" => -257,
                    "BONE_DEFORM" => -258,
                    name => {
                        let names = e.dt_layer_names(v.ptr("ob_source"), slot);
                        let idx = names
                            .iter()
                            .position(|n| n == name)
                            .ok_or_else(|| ShimError::value(path))?;
                        i32::try_from(idx).map_err(|_| ShimError::range(path))?
                    }
                }
            } else {
                return Err(ShimError::value(path));
            };
            e.write_dt_layer_slot(key, "layers_select_src", slot, code)?;
        }
        "layers_vgroup_select_dst"
        | "layers_vcol_loop_select_dst"
        | "layers_uv_select_dst"
        | "layers_vcol_vert_select_dst" => {
            let slot = match path {
                "layers_vgroup_select_dst" => 0usize,
                "layers_vcol_loop_select_dst" => 2,
                "layers_uv_select_dst" => 3,
                _ => 4,
            };
            let code: i32 = if let Some(n) = value.as_i64() {
                let idx = i32::try_from(n).map_err(|_| ShimError::range(path))?;
                if idx < 0 && !(-3..=-1).contains(&idx) {
                    return Err(ShimError::range(path));
                }
                idx
            } else if let Some(s) = value.as_str() {
                match s {
                    "ACTIVE" => -1,
                    "NAME" => -2,
                    "INDEX" => -3,
                    name => {
                        let names = e.dt_layer_names(h.owner(), slot);
                        let idx = names
                            .iter()
                            .position(|n| n == name)
                            .ok_or_else(|| ShimError::value(path))?;
                        i32::try_from(idx).map_err(|_| ShimError::range(path))?
                    }
                }
            } else {
                return Err(ShimError::value(path));
            };
            e.write_dt_layer_slot(key, "layers_select_dst", slot, code)?;
        }
        _ => return Ok(false),
    }
    Ok(true)
}

fn hook_index_count(v: ba_blend::Value<'_>) -> &'static str {
    if v.field("indexar_num").is_some() {
        "indexar_num"
    } else {
        "totindex"
    }
}

impl NativeEngine {
    /// Assign the authored vertex indices selected by a Hook modifier.
    pub fn set_hook_vertex_indices(&mut self, h: Handle, indices: &[i32]) -> Result<()> {
        self.writable(h)?;
        let v = self.value(h)?;
        if v.ty() != "HookModifierData" {
            return Err(ShimError::invalid("expected HookModifierData"));
        }
        if indices.len() > i32::MAX as usize || indices.iter().any(|&i| i < 0) {
            return Err(ShimError::range("invalid Hook vertex indices"));
        }
        let mut sorted = indices.to_vec();
        sorted.sort_unstable();
        if sorted.windows(2).any(|pair| pair[0] == pair[1]) {
            return Err(ShimError::value("duplicate Hook vertex index"));
        }
        let old = v.ptr("indexar");
        let count = hook_index_count(v);
        let endian = v.header().endian;
        let mut bytes = Vec::with_capacity(sorted.len() * 4);
        for i in sorted {
            bytes.extend_from_slice(&match endian {
                ba_blend::Endian::Little => i.to_le_bytes(),
                ba_blend::Endian::Big => i.to_be_bytes(),
            });
        }
        self.edit(|e| {
            let data = if bytes.is_empty() {
                0
            } else {
                e.raw(h.owner(), &bytes)?.old
            };
            e.ptr(h.key, "indexar", data)?;
            e.int(h.key, count, indices.len() as i64)?;
            if old != 0 {
                e.delete(Key::data(h.owner(), old))?;
            }
            Ok(())
        })
    }

    pub fn reset_hook_bind(&mut self, hook: Handle) -> Result<()> {
        self.writable(hook)?;
        let data = self.value(hook)?;
        let target = data.ptr("object");
        if target == 0 { return Ok(()); }
        let transform = self.hook_bind(hook, target, data.string("subtarget"))?;
        self.edit(|e| e.floats(hook.key, "parentinv", &transform))
    }

    /// Capture the evaluated input cage (or discard it if already bound).
    pub fn toggle_corrective_smooth_bind(&mut self, object: Handle, modifier: Handle) -> Result<()> {
        self.writable(modifier)?;
        let md = self.value(modifier)?;
        let old = md.ptr("bind_coords");
        if md.int("modifier.mode") & 1 == 0 {
            return Err(ShimError::value("Modifier is disabled"));
        }
        let (count, bytes) = if old != 0 {
            (0, Vec::new())
        } else {
            if md.int("rest_source") != 1 {
                return Err(ShimError::unsupported("rest_source=ORCO: binding needs rest_source=BIND"));
            }
            let mesh = crate::blend_bridge::mesh_before_modifier(self.document(), object.old(), modifier.old())
                .map_err(|e| ShimError::unsupported(format!("could not evaluate the mesh before the modifier: {e:#}")))?;
            let mut bytes = Vec::with_capacity(mesh.positions.len() * 12);
            let endian = md.header().endian;
            for &value in mesh.positions.as_flattened() {
                bytes.extend_from_slice(&match endian {
                    ba_blend::Endian::Little => value.to_le_bytes(),
                    ba_blend::Endian::Big => value.to_be_bytes(),
                });
            }
            (mesh.positions.len(), bytes)
        };
        self.edit(|e| {
            let address = if bytes.is_empty() { 0 } else { e.raw(object.old(), &bytes)?.old };
            e.ptr(modifier.key, "bind_coords", address)?;
            if e.value(modifier.key)?.field("bind_coords_sharing_info").is_some() {
                e.ptr(modifier.key, "bind_coords_sharing_info", 0)?;
            }
            e.int(modifier.key, "bind_coords_num", count as i64)?;
            if old != 0 { e.delete(Key::data(object.old(), old))?; }
            Ok(())
        })
    }

    /// Assign or clear the source mesh object on a `DataTransferModifierData` record.
    pub fn set_data_transfer_object(
        &mut self,
        modifier: Handle,
        source: Option<Handle>,
    ) -> Result<()> {
        self.writable(modifier)?;
        self.check_driven(modifier, "object")?;
        if self.value(modifier)?.ty() != "DataTransferModifierData" {
            return Err(ShimError::invalid("expected DataTransferModifierData"));
        }
        let target_old = match source {
            None => 0,
            Some(target) => {
                let tv = self.value(target)?;
                if tv.ty() != "Object" || tv.int("type") != 1 {
                    return Err(ShimError::value(
                        "DataTransferModifier.object expects a mesh Object",
                    ));
                }
                if target.old() == modifier.owner() {
                    return Err(ShimError::value(
                        "DataTransferModifier.object cannot point at its own owner",
                    ));
                }
                target.old()
            }
        };
        let key = modifier.key;
        self.edit(move |e| e.ptr(key, "ob_source", target_old))
    }

    fn dt_layer_names(&self, obj_old: u64, slot: usize) -> Vec<String> {
        if obj_old == 0 {
            return Vec::new();
        }
        let Some(obj) = self.document().get(obj_old) else {
            return Vec::new();
        };
        let mesh_old = obj.ptr("data");
        if mesh_old == 0 {
            return Vec::new();
        }
        let Ok(mesh) = self.document().mesh(mesh_old) else {
            return Vec::new();
        };
        match slot {
            0 => {
                if !mesh.vertex_groups.is_empty() {
                    mesh.vertex_groups
                } else {
                    obj.list("defbase")
                        .map(|g| g.string("name").to_owned())
                        .collect()
                }
            }
            3 => mesh.uv_maps.into_iter().map(|u| u.name).collect(),
            _ => Vec::new(),
        }
    }

    fn dt_layer_name(&self, obj_old: u64, slot: usize, idx: usize) -> Option<String> {
        self.dt_layer_names(obj_old, slot).into_iter().nth(idx)
    }

    fn write_dt_layer_slot(
        &mut self,
        key: Key,
        field: &'static str,
        slot: usize,
        code: i32,
    ) -> Result<()> {
        self.edit(move |e| {
            let endian = e.file.header().endian;
            let dst = e.field(key, field)?;
            let start = slot * 4;
            let slice = dst
                .get_mut(start..start + 4)
                .ok_or_else(|| ShimError::range(field))?;
            match endian {
                ba_blend::Endian::Little => slice.copy_from_slice(&code.to_le_bytes()),
                ba_blend::Endian::Big => slice.copy_from_slice(&code.to_be_bytes()),
            }
            Ok(())
        })
    }
}
