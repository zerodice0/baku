//! Blender Freestyle RNA aliases over the actual saved DNA records.
use super::{Field, Record};
use Field::*;

pub(crate) const EDGE_TYPES: &[(&str, i64)] = &[
    ("silhouette", 1),
    ("border", 2),
    ("crease", 4),
    ("ridge_valley", 8),
    ("suggestive_contour", 32),
    ("material_boundary", 64),
    ("contour", 128),
    ("external_contour", 256),
    ("edge_mark", 512),
];

pub(super) fn mapping(v: Record<'_>, key: &str) -> Option<Field> {
    const PI: f64 = std::f64::consts::PI;
    const MAX: f64 = f32::MAX as f64;
    const INC: &[(&str, i64)] = &[("INCLUSIVE", 0), ("EXCLUSIVE", 4)];
    Some(match (v.ty(), key) {
        ("Scene", "render.use_freestyle") => Bit("r.mode", 1 << 25),
        ("Scene", "render.line_thickness") => Number("r.unit_line_thickness", 0., 10000.),
        ("Scene", "render.line_thickness_mode") => {
            Enum("r.line_thickness_mode", &[("ABSOLUTE", 1), ("RELATIVE", 2)])
        }
        ("ViewLayer", "use_freestyle") => Bit("flag", 4),
        ("ViewLayer", "freestyle_settings.mode") => {
            Enum("freestyle_config.mode", &[("SCRIPT", 1), ("EDITOR", 2)])
        }
        ("ViewLayer", "freestyle_settings.use_suggestive_contours") => {
            Bit("freestyle_config.flags", 1)
        }
        ("ViewLayer", "freestyle_settings.use_ridges_and_valleys") => {
            Bit("freestyle_config.flags", 2)
        }
        ("ViewLayer", "freestyle_settings.use_material_boundaries") => {
            Bit("freestyle_config.flags", 4)
        }
        ("ViewLayer", "freestyle_settings.use_smoothness") => Bit("freestyle_config.flags", 8),
        ("ViewLayer", "freestyle_settings.use_culling") => Bit("freestyle_config.flags", 32),
        ("ViewLayer", "freestyle_settings.use_view_map_cache") => Bit("freestyle_config.flags", 64),
        ("ViewLayer", "freestyle_settings.as_render_pass") => Bit("freestyle_config.flags", 128),
        ("ViewLayer", "freestyle_settings.sphere_radius") => {
            Number("freestyle_config.sphere_radius", 0., 1000.)
        }
        ("ViewLayer", "freestyle_settings.kr_derivative_epsilon") => {
            Number("freestyle_config.dkr_epsilon", -1000., 1000.)
        }
        ("ViewLayer", "freestyle_settings.crease_angle") => {
            Number("freestyle_config.crease_angle", 0., PI)
        }
        ("FreestyleLineSet", "name") => Text("name"),
        ("FreestyleLineSet", "show_render") => Bit("flags", 2),
        ("FreestyleLineSet", "select_by_visibility") => Bit("selection", 1),
        ("FreestyleLineSet", "select_by_edge_types") => Bit("selection", 2),
        ("FreestyleLineSet", "select_by_collection") => Bit("selection", 4),
        ("FreestyleLineSet", "select_by_image_border") => Bit("selection", 8),
        ("FreestyleLineSet", "select_by_face_marks") => Bit("selection", 16),
        ("FreestyleLineSet", "edge_type_negation") => MaskedEnum("flags", 4, INC),
        ("FreestyleLineSet", "edge_type_combination") => {
            MaskedEnum("flags", 8, &[("OR", 0), ("AND", 8)])
        }
        ("FreestyleLineSet", "collection_negation") => {
            MaskedEnum("flags", 16, &[("INCLUSIVE", 0), ("EXCLUSIVE", 16)])
        }
        ("FreestyleLineSet", "face_mark_negation") => {
            MaskedEnum("flags", 32, &[("INCLUSIVE", 0), ("EXCLUSIVE", 32)])
        }
        ("FreestyleLineSet", "face_mark_condition") => {
            MaskedEnum("flags", 64, &[("ONE", 0), ("BOTH", 64)])
        }
        ("FreestyleLineSet", "visibility") => {
            Enum("qi", &[("VISIBLE", 1), ("HIDDEN", 2), ("RANGE", 3)])
        }
        ("FreestyleLineSet", "qi_start") => Int("qi_start", 0, i32::MAX as i64),
        ("FreestyleLineSet", "qi_end") => Int("qi_end", 0, i32::MAX as i64),
        ("FreestyleLineSet", key) => {
            let (field, suffix) = if let Some(rest) = key.strip_prefix("select_") {
                ("edge_types", rest)
            } else {
                ("exclude_edge_types", key.strip_prefix("exclude_")?)
            };
            Bit(
                field,
                EDGE_TYPES.iter().find(|(kind, _)| *kind == suffix)?.1,
            )
        }
        ("FreestyleModuleConfig", "use") => Bit("is_displayed", 1),
        ("GreasePencilLineartModifierData", "source_type") => Enum(
            "source_type",
            &[("COLLECTION", 0), ("OBJECT", 1), ("SCENE", 2)],
        ),
        ("GreasePencilLineartModifierData", "use_contour") => Bit("edge_types", 2),
        ("GreasePencilLineartModifierData", "use_crease") => Bit("edge_types", 4),
        ("GreasePencilLineartModifierData", "use_material") => Bit("edge_types", 8),
        ("GreasePencilLineartModifierData", "use_edge_mark") => Bit("edge_types", 1),
        ("GreasePencilLineartModifierData", "use_intersection") => Bit("edge_types", 16),
        ("GreasePencilLineartModifierData", "use_loose") => Bit("edge_types", 32),
        ("GreasePencilLineartModifierData", "use_light_contour") => Bit("edge_types", 64),
        ("GreasePencilLineartModifierData", "use_shadow") => Bit("edge_types", 256),
        ("GreasePencilLineartModifierData", "use_multiple_levels") => Bit("use_multiple_levels", 1),
        ("GreasePencilLineartModifierData", "level_start") => Int("level_start", 0, 128),
        ("GreasePencilLineartModifierData", "level_end") => Int("level_end", 0, 128),
        ("GreasePencilLineartModifierData", "target_layer") => Text("target_layer"),
        ("GreasePencilLineartModifierData", "radius") => Number("radius", 0., MAX),
        ("GreasePencilLineartModifierData", "opacity") => Number("opacity", 0., 1.),
        ("GreasePencilLineartModifierData", "crease_threshold") => {
            Number("crease_threshold", 0., PI)
        }
        ("GreasePencilLineartModifierData", "stroke_depth_offset") => {
            Number("stroke_depth_offset", 0., MAX)
        }
        ("GreasePencilLineartModifierData", "use_custom_camera") => {
            Bit("calculation_flags", 1 << 17)
        }
        ("GreasePencilLineartModifierData", "use_face_mark") => Bit("calculation_flags", 1 << 9),
        ("GreasePencilLineartModifierData", "overscan") => Number("overscan", 0., 1.),
        ("FreestyleLineStyle", "color") => Color(&["r", "g", "b"]),
        ("FreestyleLineStyle", "alpha") => Number("alpha", 0., 1.),
        ("FreestyleLineStyle", "thickness") => Number("thickness", 0., 10000.),
        ("FreestyleLineStyle", "thickness_position") => Enum(
            "thickness_position",
            &[
                ("CENTER", 1),
                ("INSIDE", 2),
                ("OUTSIDE", 3),
                ("RELATIVE", 4),
            ],
        ),
        ("FreestyleLineStyle", "thickness_ratio") => Number("thickness_ratio", 0., 1.),
        ("FreestyleLineStyle", "use_chaining") => InvBit("flag", 1 << 6),
        ("FreestyleLineStyle", "chaining") => Enum("chaining", &[("PLAIN", 1), ("SKETCHY", 2)]),
        ("FreestyleLineStyle", "rounds") => Int("rounds", 1, 1000),
        ("FreestyleLineStyle", "use_same_object") => Bit("flag", 2),
        ("FreestyleLineStyle", "use_split_length") => Bit("flag", 1 << 9),
        ("FreestyleLineStyle", "split_length") => Number("split_length", 0., MAX),
        ("FreestyleLineStyle", "use_angle_min") => Bit("flag", 1 << 7),
        ("FreestyleLineStyle", "use_angle_max") => Bit("flag", 1 << 8),
        ("FreestyleLineStyle", "angle_min") => Number("min_angle", 0., PI),
        ("FreestyleLineStyle", "angle_max") => Number("max_angle", 0., PI),
        ("FreestyleLineStyle", "use_length_min") => Bit("flag", 1 << 4),
        ("FreestyleLineStyle", "use_length_max") => Bit("flag", 1 << 5),
        ("FreestyleLineStyle", "length_min") => Number("min_length", 0., MAX),
        ("FreestyleLineStyle", "length_max") => Number("max_length", 0., MAX),
        ("FreestyleLineStyle", "use_chain_count") => Bit("flag", 1 << 14),
        ("FreestyleLineStyle", "chain_count") => Int("chain_count", 0, i32::MAX as i64),
        ("FreestyleLineStyle", "use_split_pattern") => Bit("flag", 1 << 10),
        ("FreestyleLineStyle", "material_boundary") => Bit("flag", 1 << 3),
        ("FreestyleLineStyle", "use_sorting") => InvBit("flag", 1 << 11),
        ("FreestyleLineStyle", "sort_key") => Enum(
            "sort_key",
            &[
                ("DISTANCE_FROM_CAMERA", 1),
                ("2D_LENGTH", 2),
                ("PROJECTED_X", 3),
                ("PROJECTED_Y", 4),
            ],
        ),
        ("FreestyleLineStyle", "sort_order") => {
            MaskedEnum("flag", 1 << 12, &[("DEFAULT", 0), ("REVERSE", 1 << 12)])
        }
        ("FreestyleLineStyle", "integration_type") => Enum(
            "integration_type",
            &[
                ("MEAN", 1),
                ("MIN", 2),
                ("MAX", 3),
                ("FIRST", 4),
                ("LAST", 5),
            ],
        ),
        ("FreestyleLineStyle", "use_dashed_line") => Bit("flag", 4),
        ("FreestyleLineStyle", "caps") => Enum("caps", &[("BUTT", 1), ("ROUND", 2), ("SQUARE", 3)]),
        ("FreestyleLineStyle", "use_texture") => Bit("flag", 1 << 13),
        ("FreestyleLineStyle", "texture_spacing") => Number("texstep", 0., MAX),
        ("FreestyleLineStyle", key) => {
            const DASH: &[&str] = &[
                "dash1",
                "gap1",
                "dash2",
                "gap2",
                "dash3",
                "gap3",
                "split_dash1",
                "split_gap1",
                "split_dash2",
                "split_gap2",
                "split_dash3",
                "split_gap3",
            ];
            Int(*DASH.iter().find(|&&name| name == key)?, 0, 65535)
        }
        (ty, key) if ty.starts_with("LineStyle") => {
            const FLOATS: &[&str] = &[
                "sampling",
                "error",
                "wavelength",
                "amplitude",
                "phase",
                "scale",
                "frequency",
                "angle",
                "backbone_length",
                "tip_length",
                "tolerance",
                "offset",
                "start",
                "end",
                "x",
                "y",
                "scale_x",
                "scale_y",
                "pivot_u",
                "pivot_x",
                "pivot_y",
                "range_min",
                "range_max",
                "value_min",
                "value_max",
                "min_thickness",
                "max_thickness",
                "orientation",
                "angle_min",
                "angle_max",
                "curvature_min",
                "curvature_max",
                "period",
            ];
            const INTS: &[&str] = &[
                "octaves",
                "seed",
                "rounds",
                "random_radius",
                "random_center",
                "random_backbone",
            ];
            match key {
                "name" => Text("modifier.name"),
                "use" => Bit("modifier.flags", 1),
                "expanded" => Bit("modifier.flags", 2),
                "influence" => Number("modifier.influence", 0., 1.),
                "blend" if ty.starts_with("LineStyleColor") => Enum(
                    "modifier.blend",
                    &[
                        ("MIX", 0),
                        ("ADD", 1),
                        ("MULTIPLY", 2),
                        ("SUBTRACT", 3),
                        ("SCREEN", 4),
                        ("DIVIDE", 5),
                        ("DIFFERENCE", 6),
                        ("DARKEN", 7),
                        ("LIGHTEN", 8),
                        ("OVERLAY", 9),
                        ("DODGE", 10),
                        ("BURN", 11),
                        ("HUE", 12),
                        ("SATURATION", 13),
                        ("VALUE", 14),
                        ("COLOR", 15),
                        ("SOFT_LIGHT", 16),
                        ("LINEAR_LIGHT", 17),
                    ],
                ),
                "blend" => Enum(
                    "modifier.blend",
                    &[
                        ("MIX", 0),
                        ("ADD", 1),
                        ("MULTIPLY", 2),
                        ("SUBTRACT", 3),
                        ("DIVIDE", 4),
                        ("DIFFERENCE", 5),
                        ("MINIMUM", 6),
                        ("MAXIMUM", 7),
                    ],
                ),
                "smooth" if ty.ends_with("SpatialNoise") => Bit("flags", 1),
                "use_pure_random" if ty.ends_with("SpatialNoise") => Bit("flags", 2),
                "shape" if ty.ends_with("Blueprint") => {
                    Enum("flags", &[("CIRCLES", 1), ("ELLIPSES", 2), ("SQUARES", 4)])
                }
                "pivot" if ty.ends_with("2DTransform") => Enum(
                    "pivot",
                    &[
                        ("CENTER", 1),
                        ("START", 2),
                        ("END", 3),
                        ("PARAM", 4),
                        ("ABSOLUTE", 5),
                    ],
                ),
                "use_ramp" if ty.ends_with("Material") && ty.starts_with("LineStyleColor") => {
                    Bit("flags", 1)
                }
                "mapping" if v.field("curve").is_some() => {
                    MaskedEnum("flags", 1, &[("LINEAR", 0), ("CURVE", 1)])
                }
                "invert" if v.field("curve").is_some() => Bit("flags", 2),
                "use_asymmetric" if ty == "LineStyleThicknessModifier_Noise" => Bit("flags", 1),
                "material_attribute" if v.field("mat_attr").is_some() => Enum(
                    "mat_attr",
                    &[
                        ("DIFF", 1),
                        ("DIFF_R", 2),
                        ("DIFF_G", 3),
                        ("DIFF_B", 4),
                        ("SPEC", 5),
                        ("SPEC_R", 6),
                        ("SPEC_G", 7),
                        ("SPEC_B", 8),
                        ("SPEC_HARDNESS", 9),
                        ("ALPHA", 10),
                        ("LINE", 11),
                        ("LINE_R", 12),
                        ("LINE_G", 13),
                        ("LINE_B", 14),
                        ("LINE_A", 15),
                    ],
                ),
                key if v.field(key).is_some() => {
                    if let Some(&field) = FLOATS.iter().find(|&&field| field == key) {
                        Number(field, -MAX, MAX)
                    } else {
                        Int(
                            *INTS.iter().find(|&&field| field == key)?,
                            i32::MIN as i64,
                            i32::MAX as i64,
                        )
                    }
                }
                _ => return None,
            }
        }
        _ => return None,
    })
}
