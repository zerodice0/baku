use super::{Field, Handle, Key, NativeEngine, Record, Result, ShimError, Value, json, number};

pub(in crate::dom) const EFFECTORS: &[(&str, i64)] = &[
    ("NONE", 0),
    ("FORCE", 1),
    ("VORTEX", 2),
    ("MAGNET", 3),
    ("WIND", 4),
    ("GUIDE", 5),
    ("TEXTURE", 6),
    ("HARMONIC", 7),
    ("CHARGE", 8),
    ("LENNARDJ", 9),
    ("BOID", 10),
    ("TURBULENCE", 11),
    ("DRAG", 12),
    ("FLUID_FLOW", 13),
];
pub(in crate::dom) const GROUPS: &[&str] = &[
    "density",
    "velocity",
    "length",
    "clump",
    "kink",
    "roughness_1",
    "roughness_2",
    "roughness_end",
    "size",
    "tangent",
    "rotation",
    "field",
    "twist",
];
const WEIGHTS: &[&str] = &[
    "all",
    "force",
    "vortex",
    "magnetic",
    "wind",
    "curve_guide",
    "texture",
    "harmonic",
    "charge",
    "lennardjones",
    "boid",
    "turbulence",
    "drag",
    "smokeflow",
];
const EDIT_TOOLS: [(&str,i64);8] = [("NONE",-1),("COMB",0),("CUT",1),("LENGTH",2),("PUFF",3),("ADD",4),("SMOOTH",5),("WEIGHT",6)];

pub(super) fn edit_setting_get(engine:&NativeEngine, h:Handle, path:&str) -> Result<Option<Value>> {
    let Some(name)=path.strip_prefix("particle_edit.") else {return Ok(None);};
    let tool=engine.value(h)?;
    let particle=tool.field("particle").ok_or_else(||ShimError::missing("particle edit settings"))?;
    let brush=particle.field("brush").and_then(|v|usize::try_from(particle.int("brushtype")).ok().and_then(|i|v.at(i)));
    let value=match name {
        "tool" => Some(json!(EDIT_TOOLS.iter().find(|(_,id)|*id==particle.int("brushtype")).map_or("NONE",|row|row.0))),
        "is_editable" | "is_hair" => {
            let hair=engine.active_object().and_then(|ob|engine.active_particle_system(ob).ok().flatten())
                .and_then(|ps|engine.value(ps).ok()).and_then(|ps|ps.follow("part")).is_some_and(|part|part.int("type")==2);
            Some(json!(hair && (name=="is_hair" || engine.active_object().and_then(|ob|engine.value(ob).ok()).is_some_and(|ob|ob.int("mode")&32!=0))))
        }
        "brush.curve" => Some(Value::Null),
        _ if name.starts_with("brush.") => brush.and_then(|b|super::super::generated_rna::get(b,h.owner(),&name[6..])).transpose()?,
        _ => super::super::generated_rna::get(particle,h.owner(),name).transpose()?,
    };
    Ok(value)
}

pub(super) fn edit_setting_set(engine:&mut NativeEngine, h:Handle, path:&str, value:&Value) -> Result<bool> {
    let Some(name)=path.strip_prefix("particle_edit.") else {return Ok(false);};
    let tool=engine.value(h)?;
    let particle=tool.field("particle").ok_or_else(||ShimError::missing("particle edit settings"))?;
    if name=="tool" {
        let id=EDIT_TOOLS.iter().find(|(label,_)|Some(*label)==value.as_str()).map(|row|row.1)
            .ok_or_else(||ShimError::value("unknown particle brush tool"))?;
        engine.edit(|edit|edit.int(h.key,"particle.brushtype",id))?;
    } else if let Some(name)=name.strip_prefix("brush.") {
        let index=usize::try_from(particle.int("brushtype")).map_err(|_|ShimError::missing("active particle brush"))?;
        let brush=particle.field("brush").and_then(|v|v.at(index)).ok_or_else(||ShimError::missing("active particle brush"))?;
        let (field,n)=match name {
            "size" | "steps" | "count" => {
                let max=if name=="count" {1000}else{i64::from(i16::MAX)};
                let n=value.as_i64().ok_or_else(||ShimError::value("expected integer"))?.clamp(1,max) as u64;
                (if name=="steps" {"step"}else{name},n)
            }
            "strength" => ("strength",u64::from((number(value)?.clamp(0.001,1.) as f32).to_bits())),
            "length_mode" | "puff_mode" => {
                let n=match (name,value.as_str()) {
                    ("length_mode",Some("GROW")) | ("puff_mode",Some("ADD"))=>0,
                    ("length_mode",Some("SHRINK")) | ("puff_mode",Some("SUB"))=>1,
                    _=>return Err(ShimError::value("unknown particle brush direction")),
                };
                ("invert",n)
            }
            "use_puff_volume" => {
                let on=value.as_bool().ok_or_else(||ShimError::value("expected boolean"))?;
                ("flag",((brush.int("flag")&!1)|i64::from(on)) as u64)
            }
            _=>return Ok(false),
        };
        let field=brush.field(field).ok_or_else(||ShimError::missing(field))?;
        let start=field.offset()-tool.offset();
        let len=field.bytes().len();
        engine.edit(|edit| {
            let endian=edit.file.header().endian;
            super::super::edit::write_uint(endian,&mut edit.bytes_mut(h.key)?[start..start+len],n)
        })?;
    } else {
        if super::super::generated_rna::get(particle,h.owner(),name).is_none() {return Ok(false);}
        engine.edit(|edit|{
            let particle=edit.value(h.key)?.field("particle").ok_or_else(||ShimError::missing("particle edit settings"))?;
            super::super::generated_rna::write_inline(edit,h.key,"ToolSettings",0,"particle",particle,name,value)
        })?;
    }
    Ok(true)
}

const MAX: f64 = f32::MAX as f64;
const SLOT_INFLUENCES: [(&str, &str, &str, i64); 14] = [
    ("use_map_time", "time_factor", "timefac", 0),
    ("use_map_life", "life_factor", "lifefac", 1),
    ("use_map_density", "density_factor", "padensfac", 2),
    ("use_map_size", "size_factor", "sizefac", 3),
    ("use_map_length", "length_factor", "lengthfac", 4),
    ("use_map_velocity", "velocity_factor", "ivelfac", 5),
    ("use_map_field", "field_factor", "fieldfac", 6),
    ("use_map_clump", "clump_factor", "clumpfac", 7),
    ("use_map_kink_freq", "kink_freq_factor", "kinkfac", 8),
    ("use_map_rough", "rough_factor", "roughfac", 9),
    ("use_map_gravity", "gravity_factor", "gravityfac", 10),
    ("use_map_damp", "damp_factor", "dampfac", 11),
    ("use_map_kink_amp", "kink_amp_factor", "kinkampfac", 12),
    ("use_map_twist", "twist_factor", "twistfac", 13),
];
const PROJECTION: &[(&str, i64)] = &[("NONE", 0), ("X", 1), ("Y", 2), ("Z", 3)];

fn bounded(value: &Value, lower: f64, upper: f64) -> Result<f64> {
    let n = number(value)?;
    if (lower..=upper).contains(&n) {
        Ok(n)
    } else {
        Err(ShimError::range(format!("value outside {lower}..{upper}")))
    }
}

pub(super) fn mapping(record: Record<'_>, name: &str) -> Option<Field> {
    use Field::*;
    let unit = |key| Number(key, 0., 1.);
    let signed = |key| Number(key, -MAX, MAX);
    let positive = |key| Number(key, 0., MAX);
    Some(match (record.ty(), name) {
        ("ParticleSettings", "active_texture_index") => Int("texact", 0, 17),
        ("MTex", "texture_coords") => Enum(
            "texco",
            &[
                ("GLOBAL", 8),
                ("OBJECT", 32),
                ("UV", 16),
                ("ORCO", 1),
                ("STRAND", 8192),
            ],
        ),
        ("MTex", "mapping_x") => Enum("projx", PROJECTION),
        ("MTex", "mapping_y") => Enum("projy", PROJECTION),
        ("MTex", "mapping_z") => Enum("projz", PROJECTION),
        ("MTex", "mapping") => Enum(
            "mapping",
            &[("FLAT", 0), ("CUBE", 1), ("TUBE", 2), ("SPHERE", 3)],
        ),
        ("MTex", "offset") => Vector("ofs", 3),
        ("MTex", "scale") => Vector("size", 3),
        ("MTex", "uv_layer") => Text("uvname"),
        ("MTex", "color") => Color(&["r", "g", "b"]),
        ("MTex", "default_value") => signed("def_var"),
        ("MTex", "blend_type") => Enum(
            "blendtype",
            &[
                ("MIX", 0),
                ("MULTIPLY", 1),
                ("ADD", 2),
                ("SUBTRACT", 3),
                ("DIVIDE", 4),
                ("DARKEN", 5),
                ("DIFFERENCE", 6),
                ("LIGHTEN", 7),
                ("SCREEN", 8),
                ("OVERLAY", 9),
                ("HUE", 10),
                ("SATURATION", 11),
                ("VALUE", 12),
                ("COLOR", 13),
                ("SOFT_LIGHT", 15),
                ("LINEAR_LIGHT", 16),
            ],
        ),
        ("MTex", name) => SLOT_INFLUENCES
            .iter()
            .find_map(|&(flag, factor, key, bit)| {
                if name == flag {
                    Some(Bit("mapto", 1 << bit))
                } else if name == factor {
                    Some(signed(key))
                } else {
                    None
                }
            })?,
        ("Tex", "type") => Enum(
            "type",
            &[
                ("NONE", 0),
                ("CLOUDS", 1),
                ("WOOD", 2),
                ("MARBLE", 3),
                ("MAGIC", 4),
                ("BLEND", 5),
                ("STUCCI", 6),
                ("NOISE", 7),
                ("IMAGE", 8),
                ("MUSGRAVE", 11),
                ("VORONOI", 12),
                ("DISTORTED_NOISE", 13),
            ],
        ),
        ("Tex", "progression") => Enum(
            "stype",
            &[
                ("LINEAR", 0),
                ("QUADRATIC", 1),
                ("EASING", 2),
                ("DIAGONAL", 3),
                ("SPHERICAL", 4),
                ("QUADRATIC_SPHERE", 5),
                ("RADIAL", 6),
            ],
        ),
        ("Tex", "intensity") => positive("bright"),
        ("Tex", "contrast") => positive("contrast"),
        ("Tex", "saturation") => positive("saturation"),
        ("Tex", "noise_scale") => positive("noisesize"),
        ("Tex", "noise_depth") => Int("noisedepth", 0, 30),
        ("Tex", "noise_type") => Enum("noisetype", &[("SOFT_NOISE", 0), ("HARD_NOISE", 1)]),
        ("Tex", "cloud_type") => Enum("stype", &[("GRAYSCALE", 0), ("COLOR", 1)]),
        ("ParticleSettings", "type") if record.int("type")>=3 => Enum("type", &[
            ("FLUID",3),("FLIP",4),("SPRAY",5),("BUBBLE",6),("FOAM",7),("TRACER",8),
            ("SPRAYFOAM",9),("SPRAYBUBBLE",10),("FOAMBUBBLE",11),("SPRAYFOAMBUBBLE",12),
        ]),
        ("ParticleSettings", "type") => Enum("type", &[("EMITTER", 0), ("HAIR", 2)]),
        ("ParticleSettings", "count") => Int("totpart", 0, 10_000_000),
        ("ParticleSettings", "frame_start") => Number("sta", -1_048_574., 1_048_574.),
        ("ParticleSettings", "frame_end") => Number("end", -1_048_574., 1_048_574.),
        ("ParticleSettings", "lifetime") => Number("lifetime", 1., 1_048_574.),
        ("ParticleSettings", "lifetime_random") => unit("randlife"),
        ("ParticleSettings", "emit_from") => {
            Enum("from", &[("VERT", 0), ("FACE", 1), ("VOLUME", 2)])
        }
        ("ParticleSettings", "distribution") => {
            Enum("distr", &[("JIT", 0), ("RAND", 1), ("GRID", 2)])
        }
        ("ParticleSettings", "use_emit_random") => Bit("flag", 1 << 7),
        ("ParticleSettings", "use_even_distribution") => Bit("flag", 1 << 8),
        ("ParticleSettings", "use_modifier_stack") => Bit("use_modifier_stack", 1),
        ("ParticleSettings", "normal_factor") => signed("normfac"),
        ("ParticleSettings", "tangent_factor") => signed("tanfac"),
        ("ParticleSettings", "tangent_phase") => Number("tanphase", -1., 1.),
        ("ParticleSettings", "object_factor") => signed("obfac"),
        ("ParticleSettings", "object_align_factor") => Vector("ob_vel", 3),
        ("ParticleSettings", "factor_random") => positive("randfac"),
        ("ParticleSettings", "particle_factor") => signed("partfac"),
        ("ParticleSettings", "physics_type") => Enum(
            "phystype",
            &[
                ("NO", 0),
                ("NEWTON", 1),
                ("KEYED", 2),
                ("BOIDS", 3),
                ("FLUID", 4),
            ],
        ),
        ("ParticleSettings", "integrator") => Enum(
            "integrator",
            &[("EULER", 0), ("MIDPOINT", 1), ("RK4", 2), ("VERLET", 3)],
        ),
        ("ParticleSettings", "mass") => Number("mass", 1e-8, 1e5),
        ("ParticleSettings", "particle_size") => positive("size"),
        ("ParticleSettings", "size_random") => unit("randsize"),
        ("ParticleSettings", "damping") => unit("dampfac"),
        ("ParticleSettings", "drag_factor") => unit("dragfac"),
        ("ParticleSettings", "brownian_factor") => positive("brownfac"),
        ("ParticleSettings", "time_tweak") => Number("timetweak", 0., 100.),
        ("ParticleSettings", "subframes") => Int("subframes", 0, 1000),
        ("ParticleSettings", "use_adaptive_subframes") => Bit("time_flag", 1),
        ("ParticleSettings", "use_unborn") => Bit("flag", 1 << 5),
        ("ParticleSettings", "use_dead") => Bit("flag", 1 << 6),
        ("ParticleSettings", "use_rotations") => Bit("flag", 1 << 9),
        ("ParticleSettings", "use_hair_bspline") => Bit("flag", 1 << 10),
        ("ParticleSettings", "use_die_on_collision") => Bit("flag", 1 << 12),
        ("ParticleSettings", "use_size_deflect") => Bit("flag", 1 << 13),
        ("ParticleSettings", "use_dynamic_rotation") => Bit("flag", 1 << 14),
        ("ParticleSettings", "use_multiply_size_mass") => Bit("flag", 1 << 16),
        ("ParticleSettings", "rotation_mode") => Enum(
            "rotmode",
            &[
                ("NONE", 0),
                ("NOR", 1),
                ("VEL", 2),
                ("GLOB_X", 3),
                ("GLOB_Y", 4),
                ("GLOB_Z", 5),
                ("OB_X", 6),
                ("OB_Y", 7),
                ("OB_Z", 8),
                ("NOR_TAN", 9),
            ],
        ),
        ("ParticleSettings", "angular_velocity_mode") => Enum(
            "avemode",
            &[
                ("NONE", 0),
                ("VELOCITY", 1),
                ("RAND", 2),
                ("HORIZONTAL", 3),
                ("VERTICAL", 4),
                ("GLOBAL_X", 5),
                ("GLOBAL_Y", 6),
                ("GLOBAL_Z", 7),
            ],
        ),
        ("ParticleSettings", "angular_velocity_factor") => signed("avefac"),
        ("ParticleSettings", "phase_factor") => Number("phasefac", -1., 1.),
        ("ParticleSettings", "rotation_factor_random") => unit("randrotfac"),
        ("ParticleSettings", "phase_factor_random") => Number("randphasefac", 0., 2.),
        ("ParticleSettings", "render_type") => Enum(
            "ren_as",
            &[
                ("NONE", 0),
                ("HALO", 1),
                ("LINE", 5),
                ("PATH", 6),
                ("OBJECT", 7),
                ("COLLECTION", 8),
            ],
        ),
        ("ParticleSettings", "show_emitter") => InvBit("draw", 1 << 3),
        ("ParticleSettings", "use_self_effect") => Bit("flag", 1 << 22),
        ("ParticleSettings", "effector_amount") => Int("effector_amount", 0, i32::MAX as i64),
        ("ParticleSettings", "use_parent_particles") => Bit("draw", 1 << 8),
        ("ParticleSettings", "use_absolute_path_time") => Bit("draw", 1 << 5),
        ("ParticleSettings", "path_start") => positive("path_start"),
        ("ParticleSettings", "path_end") => positive("path_end"),
        ("ParticleSettings", "use_collection_pick_random") => Bit("draw", 1 << 10),
        ("ParticleSettings", "use_collection_count") => Bit("draw", 1 << 6),
        ("ParticleSettings", "use_whole_collection") => Bit("draw", 1 << 14),
        ("ParticleSettings", "use_rotation_instance") => Bit("draw", 1 << 7),
        ("ParticleSettings", "use_scale_instance") => InvBit("draw", 1 << 16),
        ("ParticleSettings", "use_global_instance") => Bit("draw", 1 << 1),
        ("ParticleSettings", "child_type") => Enum(
            "childtype",
            &[("NONE", 0), ("SIMPLE", 1), ("INTERPOLATED", 2)],
        ),
        ("ParticleSettings", "child_percent") => Int(
            if record.field("child_percent").is_some() {
                "child_percent"
            } else {
                "child_nbr"
            },
            0,
            10000,
        ),
        ("ParticleSettings", "rendered_child_count") => Int(
            if record.field("child_render_percent").is_some() {
                "child_render_percent"
            } else {
                "ren_child_nbr"
            },
            0,
            10000,
        ),
        ("ParticleSettings", "child_radius") => positive("childrad"),
        ("ParticleSettings", "child_roundness") => unit("childflat"),
        ("ParticleSettings", "child_size") => positive("childsize"),
        ("ParticleSettings", "child_size_random") => unit("childrandsize"),
        ("ParticleSettings", "child_length") => unit("clength"),
        ("ParticleSettings", "child_length_threshold") => unit("clength_thres"),
        ("ParticleSettings", "clump_factor") => Number("clumpfac", -1., 1.),
        ("ParticleSettings", "clump_shape") => Number("clumppow", -1., 1.),
        ("ParticleSettings", "kink") => Enum(
            "kink",
            &[
                ("NO", 0),
                ("CURL", 1),
                ("RADIAL", 2),
                ("WAVE", 3),
                ("BRAID", 4),
                ("SPIRAL", 5),
            ],
        ),
        ("ParticleSettings", "kink_axis") => Enum("kink_axis", &[("X", 0), ("Y", 1), ("Z", 2)]),
        ("ParticleSettings", "kink_amplitude") => signed("kink_amp"),
        ("ParticleSettings", "kink_amplitude_clump") => unit("kink_amp_clump"),
        ("ParticleSettings", "kink_amplitude_random") => unit("kink_amp_random"),
        ("ParticleSettings", "kink_frequency") => signed("kink_freq"),
        ("ParticleSettings", "kink_shape") => Number("kink_shape", -1., 1.),
        ("ParticleSettings", "kink_flat") => unit("kink_flat"),
        ("ParticleSettings", "kink_extra_steps") => Int("kink_extra_steps", 1, 50),
        ("ParticleSettings", "kink_axis_random") => unit("kink_axis_random"),
        ("ParticleSettings", "roughness_1") => positive("rough1"),
        ("ParticleSettings", "roughness_1_size") => positive("rough1_size"),
        ("ParticleSettings", "roughness_2") => positive("rough2"),
        ("ParticleSettings", "roughness_2_size") => positive("rough2_size"),
        ("ParticleSettings", "roughness_2_threshold") => unit("rough2_thres"),
        ("ParticleSettings", "roughness_endpoint") => positive("rough_end"),
        ("ParticleSettings", "roughness_end_shape") => positive("rough_end_shape"),
        ("ParticleSettings", "hair_step") => Int("hair_step", 2, 10),
        ("ParticleSettings", "display_method") => Enum(
            "draw_as",
            &[
                ("NONE", 0),
                ("DOT", 1),
                ("CIRC", 2),
                ("CROSS", 3),
                ("AXIS", 4),
                ("RENDER", 10),
            ],
        ),
        ("ParticleSettings", "display_step") => Int("draw_step", 0, 10),
        ("ParticleSettings", "render_step") => Int("ren_step", 0, 20),
        ("ParticleSettings", "root_radius") => positive("rad_root"),
        ("ParticleSettings", "tip_radius") => positive("rad_tip"),
        ("ParticleSettings", "radius_scale") => positive("rad_scale"),
        ("ParticleSettings", "shape") => Number("shape", -1., 1.),
        ("ParticleSettings", "use_close_tip") => Bit("shape_flag", 1),
        ("ParticleSettings", "material") => Int("omat", 1, 32767),
        ("ParticleSettings", "userjit") => Int("userjit", 0, 10000),
        ("ParticleSettings", "jitter_factor") => unit("jitfac"),
        ("ParticleSettings", "grid_resolution") => Int("grid_res", 1, 250),
        ("ParticleSettings", "grid_random") => unit("grid_rand"),
        ("ParticleSettings", "invert_grid") => Bit("flag", 1 << 26),
        ("ParticleSettings", "hexagonal_grid") => Bit("flag", 1 << 24),
        ("ParticleSettings", "keyed_loops") => Int("keyed_loops", 1, 10000),
        ("ParticleSystem", "seed") => Int("seed", 0, i32::MAX as i64),
        ("ParticleSystem", "child_seed") => Int("child_seed", 0, i32::MAX as i64),
        ("ParticleSystem", "use_hair_dynamics") => Bit("flag", 1 << 2),
        ("ParticleSystem", "use_keyed_timing") => Bit("flag", 1 << 3),
        ("ParticleTarget", "system") => Int("psys", 1, 32767),
        ("ParticleTarget", "time") => signed("time"),
        ("ParticleTarget", "duration") => positive("duration"),
        ("ParticleTarget", "alliance") => {
            Enum("mode", &[("NEUTRAL", 0), ("FRIEND", 1), ("ENEMY", 2)])
        }
        ("PointCache", "frame_start") => Int("startframe", 1, 1_048_574),
        ("PointCache", "frame_end") => Int("endframe", 1, 1_048_574),
        ("PointCache", "frame_step") => Int("step", 1, 20),
        ("PointCache", "is_baked") => Bit("flag", 1),
        ("EffectorWeights", "gravity") => signed("global_gravity"),
        ("PartDeflect", "type") => Enum("forcefield", EFFECTORS),
        ("PartDeflect", "shape") => Enum(
            "shape",
            &[
                ("POINT", 0),
                ("PLANE", 1),
                ("SURFACE", 2),
                ("POINTS", 3),
                ("LINE", 4),
            ],
        ),
        ("PartDeflect", "strength") => signed("f_strength"),
        ("PartDeflect", "falloff_power") => positive("f_power"),
        ("PartDeflect", "noise") => positive("f_noise"),
        ("PartDeflect", "size") => positive("f_size"),
        ("PartDeflect", "texture_mode") => {
            Enum("tex_mode", &[("RGB", 0), ("GRADIENT", 1), ("CURL", 2)])
        }
        ("PartDeflect", "texture_nabla") => positive("tex_nabla"),
        ("PartDeflect", "seed") => Int("seed", 1, 128),
        ("PartDeflect", "falloff_type") => {
            Enum("falloff", &[("SPHERE", 0), ("TUBE", 1), ("CONE", 2)])
        }
        ("PartDeflect", "z_direction") => {
            Enum("zdir", &[("BOTH", 0), ("POSITIVE", 1), ("NEGATIVE", 2)])
        }
        ("PartDeflect", "distance_min") => positive("mindist"),
        ("PartDeflect", "distance_max") => positive("maxdist"),
        ("PartDeflect", "radial_min") => positive("minrad"),
        ("PartDeflect", "radial_max") => positive("maxrad"),
        ("PartDeflect", "radial_falloff") => positive("f_power_r"),
        ("PartDeflect", "use_max_distance") => Bit("flag", 1),
        ("PartDeflect", "use_min_distance") => Bit("flag", 1 << 8),
        ("PartDeflect", "use_radial_max") => Bit("flag", 1 << 9),
        ("PartDeflect", "use_radial_min") => Bit("flag", 1 << 10),
        ("PartDeflect", "use_global_coords" | "use_object_coords") => Bit("flag", 1 << 6),
        ("PartDeflect", "use_2d_force") => Bit("flag", 1 << 7),
        ("PartDeflect", "use_absorption") => Bit("flag", 1 << 13),
        ("PartDeflect", "apply_to_location") => Bit("flag", 1 << 14),
        ("PartDeflect", "apply_to_rotation") => Bit("flag", 1 << 15),
        ("PartDeflect", "use_gravitation") => Bit("flag", 1 << 18),
        ("PartDeflect", "absorption") => unit("absorption"),
        ("PartDeflect", "harmonic_damping" | "quadratic_drag") => signed("f_damp"),
        ("PartDeflect", "linear_drag") => signed("f_strength"),
        ("PartDeflect", "inflow") => signed("f_flow"),
        ("PartDeflect", "permeability") => unit("pdef_perm"),
        ("PartDeflect", "damping_factor") => unit("pdef_damp"),
        ("PartDeflect", "damping_random") => unit("pdef_rdamp"),
        ("PartDeflect", "friction_factor") => unit("pdef_frict"),
        ("PartDeflect", "friction_random") => unit("pdef_rfrict"),
        ("PartDeflect", "stickiness") => positive("pdef_stickness"),
        ("PartDeflect", "use_particle_kill") => Bit("flag", 1 << 4),
        ("SPHFluidSettings", "solver") => Enum("solver", &[("DDR", 0), ("CLASSICAL", 1)]),
        ("SPHFluidSettings", "spring_force") => positive("spring_k"),
        ("SPHFluidSettings", "fluid_radius") => positive("radius"),
        ("SPHFluidSettings", "rest_length") => positive("rest_length"),
        ("SPHFluidSettings", "use_viscoelastic_springs") => Bit("flag", 1),
        ("SPHFluidSettings", "use_initial_rest_length") => Bit("flag", 2),
        ("SPHFluidSettings", "plasticity") => positive("plasticity_constant"),
        ("SPHFluidSettings", "yield_ratio") => unit("yield_ratio"),
        ("SPHFluidSettings", "spring_frames") => Int("spring_frames", 0, i32::MAX as i64),
        ("SPHFluidSettings", "linear_viscosity") => positive("viscosity_omega"),
        ("SPHFluidSettings", "stiff_viscosity") => positive("viscosity_beta"),
        ("SPHFluidSettings", "stiffness") => positive("stiffness_k"),
        ("SPHFluidSettings", "repulsion") => positive("stiffness_knear"),
        ("SPHFluidSettings", "rest_density") => positive("rest_density"),
        ("SPHFluidSettings", "buoyancy") => positive("buoyancy"),
        ("SPHFluidSettings", "use_factor_repulsion") => Bit("flag", 1 << 2),
        ("SPHFluidSettings", "use_factor_density") => Bit("flag", 1 << 3),
        ("SPHFluidSettings", "use_factor_radius") => Bit("flag", 1 << 4),
        ("SPHFluidSettings", "use_factor_stiff_viscosity") => Bit("flag", 1 << 5),
        ("SPHFluidSettings", "use_factor_rest_length") => Bit("flag", 1 << 6),
        ("BoidSettings", "use_flight") => Bit("options", 1),
        ("BoidSettings", "use_land") => Bit("options", 2),
        ("BoidSettings", "use_climb") => Bit("options", 4),
        ("BoidSettings", name) => positive(match name {
            "air_min_speed" => "air_min_speed",
            "air_max_speed" => "air_max_speed",
            "air_max_acc" => "air_max_acc",
            "air_max_ave" => "air_max_ave",
            "air_personal_space" => "air_personal_space",
            "land_jump_speed" => "land_jump_speed",
            "land_max_speed" => "land_max_speed",
            "land_max_acc" => "land_max_acc",
            "land_max_ave" => "land_max_ave",
            "land_personal_space" => "land_personal_space",
            "land_stick_force" => "land_stick_force",
            "landing_smoothness" => "landing_smoothness",
            "height" => "height",
            "bank" => "banking",
            "pitch" => "pitch",
            "health" => "health",
            "aggression" => "aggression",
            "strength" => "strength",
            "accuracy" => "accuracy",
            "range" => "range",
            _ => return None,
        }),
        ("BoidState", "ruleset_type") => Enum(
            "ruleset_type",
            &[("FUZZY", 0), ("RANDOM", 1), ("AVERAGE", 2)],
        ),
        ("BoidState", "rule_fuzzy") => unit("rule_fuzziness"),
        ("BoidRuleGoalAvoid", "fear_factor") => positive("fear_factor"),
        ("BoidRuleAvoidCollision", "look_ahead") => positive("look_ahead"),
        ("BoidRuleFollowLeader", "distance") => positive("distance"),
        ("BoidRuleFollowLeader", "queue_count") => Int("queue_size", 0, 100),
        ("BoidRuleAverageSpeed", "wander") => unit("wander"),
        ("BoidRuleAverageSpeed", "level") => unit("level"),
        ("BoidRuleAverageSpeed", "speed") => unit("speed"),
        ("BoidRuleFight", "distance") => positive("distance"),
        ("BoidRuleFight", "flee_distance") => positive("flee_distance"),
        ("Object", "show_instancer_for_render") => Bit("duplicator_visibility_flag", 1 << 1),
        ("Object", "show_instancer_for_viewport") => Bit("duplicator_visibility_flag", 1),
        ("Scene", "gravity") => Vector("physics_settings.gravity", 3),
        ("Scene", "use_gravity") => Bit("physics_settings.flag", 1),
        ("PartDeflect", "flow") => positive("f_flow"),
        _ => return None,
    })
}

fn particle_owner(engine: &NativeEngine, settings: u64) -> Option<Record<'_>> {
    let uses = |ob: &Record<'_>| ob.list("particlesystem").any(|s| s.ptr("part") == settings);
    engine
        .active_object()
        .and_then(|h| engine.value(h).ok())
        .filter(uses)
        .or_else(|| engine.document().ids("OB").find(uses))
}

fn material_name<'a>(
    file: &'a ba_blend::Blend<'a>,
    slot: &ba_blend::scene::MaterialSlot,
) -> &'a str {
    file.get(slot.material)
        .filter(|m| m.ty() == "Material")
        .map_or("Default Material", |m| m.id_name())
}

fn group(path: &str) -> Option<(usize, bool)> {
    let (name, invert) = path
        .strip_prefix("vertex_group_")
        .map(|s| (s, false))
        .or_else(|| path.strip_prefix("invert_vertex_group_").map(|s| (s, true)))?;
    Some((GROUPS.iter().position(|&s| s == name)?, invert))
}

pub(super) fn get(engine: &NativeEngine, h: Handle, path: &str) -> Result<Option<Value>> {
    let r = engine.value(h)?;
    let value = match (r.ty(), path) {
        ("ParticleSettings", "hair_length") => json!(r.float("normfac") * 4.),
        ("ParticleSettings", "show_emitter") => json!(particle_owner(engine, h.old()).map_or(
            r.int("draw") & (1 << 3) == 0,
            |ob| ob.int("duplicator_visibility_flag") & 2 != 0
        )),
        ("ParticleSettings", "material_slot") => {
            let file = engine.document();
            let name = particle_owner(engine, h.old())
                .and_then(|ob| file.object(ob.old()))
                .and_then(|ob| {
                    ob.material_slots
                        .get(r.int("omat").saturating_sub(1) as usize)
                        .map(|slot| material_name(file, slot))
                })
                .unwrap_or("Default Material");
            json!(name)
        }
        ("ParticleSettings", "timestep") => json!(r.float("timetweak") * 0.04),
        ("EffectorWeights", name) => {
            let Some(i) = WEIGHTS.iter().position(|&s| s == name) else {
                return Ok(None);
            };
            json!(r.floats::<14>("weight")[i])
        }
        ("ParticleSystem", name) => {
            let Some((index, invert)) = group(name) else {
                return Ok(None);
            };
            if invert {
                json!(r.int("vg_neg") & (1 << index) != 0)
            } else {
                let slot = r
                    .field("vgroup")
                    .and_then(|a| a.at(index))
                    .map_or(0, |v| v.int(""));
                let ob = engine.value(engine.handle(Key::id(h.owner()))?)?;
                let mesh = ob.follow("data");
                let groups = mesh.filter(|m| m.field("vertex_group_names").is_some());
                let name = if slot > 0 {
                    groups
                        .map_or_else(
                            || ob.list("defbase").nth(slot as usize - 1),
                            |m| m.list("vertex_group_names").nth(slot as usize - 1),
                        )
                        .map_or("", |g| g.string("name"))
                } else {
                    ""
                };
                json!(name)
            }
        }
        (ty, "type" | "name" | "use_in_air" | "use_on_land") if ty.starts_with("BoidRule") => {
            let rule = r.field("rule").unwrap_or(r);
            match path {
                "type" => json!(
                    crate::dom::nested::particles::BOID_RULES
                        .iter()
                        .find(|r| r.1 == rule.int("type"))
                        .map_or("NONE", |r| r.0)
                ),
                "name" => json!(rule.string("name")),
                "use_in_air" => json!(rule.int("flag") & 4 != 0),
                _ => json!(rule.int("flag") & 8 != 0),
            }
        }
        _ => return Ok(None),
    };
    Ok(Some(value))
}

pub(super) fn set(engine: &mut NativeEngine, h: Handle, path: &str, value: &Value) -> Result<bool> {
    let r = engine.value(h)?;
    let key = h.key;
    let mut floats = None;
    match (r.ty(), path) {
        ("ParticleSettings", "hair_length") => {
            floats = Some(("normfac", bounded(value, 0., 1000.)? as f32 * 0.25))
        }
        ("ParticleSettings", "timestep") => {
            floats = Some(("timetweak", bounded(value, 0.0001, 100.)? as f32 / 0.04))
        }
        ("ParticleSettings", "show_emitter") => {
            let Some(ob) = particle_owner(engine, h.old()) else {
                return Ok(false);
            };
            let visible = value
                .as_bool()
                .ok_or_else(|| ShimError::value("expected boolean"))?;
            let owner = engine.handle(Key::id(ob.old()))?;
            if engine.value(owner)?.ptr("id.lib") != 0 {
                return Err(ShimError::invalid("linked particle emitter is read-only"));
            }
            engine.set_bool(owner, "show_instancer_for_render", visible)?;
            return Ok(true);
        }
        ("ParticleSettings", "material_slot") => {
            let name = value
                .as_str()
                .ok_or_else(|| ShimError::value("expected a material slot name"))?;
            let file = engine.document();
            let slot = particle_owner(engine, h.old())
                .and_then(|ob| file.object(ob.old()))
                .and_then(|ob| {
                    ob.material_slots
                        .iter()
                        .position(|slot| material_name(file, slot) == name)
                })
                .ok_or_else(|| {
                    ShimError::value(format!("no material slot '{name}' on the emitter"))
                })?;
            engine.edit(|e| e.int(key, "omat", slot as i64 + 1))?;
            return Ok(true);
        }
        ("ParticleSettings", "type") => {
            if r.int("type")>=3 {return Ok(false);}
            let ty = match value.as_str() {
                Some("HAIR") => 2,
                Some("EMITTER") => 0,
                _ => return Ok(false),
            };
            if r.int("type") != ty {
                let render_as = r.int("ren_as");
                engine.edit(|e| {
                    e.int(key, "type", ty)?;
                    if ty == 2 && !matches!(render_as, 0 | 6 | 7 | 8) {
                        e.int(key, "ren_as", 6)?;
                    }
                    Ok(())
                })?;
            }
            return Ok(true);
        }
        ("ParticleSettings", "physics_type") if value.as_str() == Some("FLUID") => {
            engine.edit(|e| {
                crate::dom::nested::particles::ensure_fluid(e, key)?;
                e.int(key, "phystype", 4)
            })?;
            return Ok(true);
        }
        ("ParticleSettings", "physics_type") if value.as_str() == Some("BOIDS") => {
            engine.edit(|e| {
                crate::dom::nested::particles::ensure_boids(e, key)?;
                e.int(key, "phystype", 3)
            })?;
            return Ok(true);
        }
        ("ParticleSettings", "frame_start" | "frame_end") => {
            let val = bounded(value, -1_048_574., 1_048_574.)? as f32;
            let (key1, key2) = if path == "frame_start" {
                ("sta", "end")
            } else {
                ("end", "sta")
            };
            let other = r.float(key2);
            engine.edit(|e| {
                e.floats(key, key1, &[val])?;
                if (key1 == "sta" && val > other) || (key1 == "end" && val < other) {
                    e.floats(key, key2, &[val])?;
                }
                Ok(())
            })?;
            return Ok(true);
        }
        ("EffectorWeights", name) => {
            let Some(i) = WEIGHTS.iter().position(|&s| s == name) else {
                return Ok(false);
            };
            let mut weights = r.floats::<14>("weight");
            weights[i] = bounded(value, -200., 200.)? as f32;
            engine.edit(|e| e.floats(key, "weight", &weights))?;
            return Ok(true);
        }
        ("ParticleSystem", name) => {
            let Some((index, invert)) = group(name) else {
                return Ok(false);
            };
            if invert {
                let enabled = value
                    .as_bool()
                    .ok_or_else(|| ShimError::value("expected boolean"))?;
                let flags = r.int("vg_neg") & !(1 << index) | (i64::from(enabled) << index);
                engine.edit(|e| e.int(key, "vg_neg", flags))?;
            } else {
                let name = value
                    .as_str()
                    .ok_or_else(|| ShimError::value("expected a vertex group name"))?;
                let ob = engine.value(engine.handle(Key::id(h.owner()))?)?;
                let slot = if name.is_empty() {
                    0
                } else {
                    let mesh = ob.follow("data");
                    let data = mesh
                        .filter(|m| m.field("vertex_group_names").is_some())
                        .unwrap_or(ob);
                    let field = if data.ty() == "Object" {
                        "defbase"
                    } else {
                        "vertex_group_names"
                    };
                    data.list(field)
                        .position(|g| g.string("name") == name)
                        .map_or(0, |i| i as i64 + 1)
                };
                engine.edit(|e| {
                    let bytes = match e.file.header().endian {
                        ba_blend::Endian::Little => (slot as i16).to_le_bytes(),
                        ba_blend::Endian::Big => (slot as i16).to_be_bytes(),
                    };
                    e.field(key, "vgroup")?[2 * index..2 * index + 2].copy_from_slice(&bytes);
                    Ok(())
                })?;
            }
            return Ok(true);
        }
        _ => {}
    }
    if let Some((field, val)) = floats {
        engine.edit(|e| e.floats(key, field, &[val]))?;
        return Ok(true);
    }
    Ok(false)
}
