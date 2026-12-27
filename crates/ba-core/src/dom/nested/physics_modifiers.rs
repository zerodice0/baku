//! Authored settings for Blender physics modifiers. Solvers and their runtime state are separate.

use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, floats_if, int_if, ptr_if};
use ba_blend::{Blend, Endian, Value};
use std::collections::HashSet;

mod cache;
mod paint;

pub(super) fn weights(e: &mut Edit<'_>, owner: u64) -> Result<Key> {
    let key = e.add(owner, "EffectorWeights", 1)?;
    e.floats(key, "weight", &[1.; 14])?;
    e.floats(key, "global_gravity", &[1.])?;
    Ok(key)
}

fn point_cache(e: &mut Edit<'_>, owner: u64, flags: i64) -> Result<Key> {
    let key = e.add(owner, "PointCache", 1)?;
    ints(
        e,
        key,
        &[
            ("step", 1),
            ("startframe", 1),
            ("endframe", 250),
            ("index", -1),
            ("flag", flags),
        ],
    )?;
    Ok(key)
}

fn ints(e: &mut Edit<'_>, key: Key, values: &[(&str, i64)]) -> Result<()> {
    for &(field, value) in values {
        e.int(key, field, value)?;
    }
    Ok(())
}

fn scalars(e: &mut Edit<'_>, key: Key, values: &[(&str, f32)]) -> Result<()> {
    for &(field, value) in values {
        e.floats(key, field, &[value])?;
    }
    Ok(())
}

// MOD_cloth::init_data and DNA defaults. Hair overrides only the particle-specific fields.
pub(super) fn cloth(e: &mut Edit<'_>, modifier: Key, particle_cache: Option<Key>) -> Result<()> {
    let sim = e.add(modifier.owner, "ClothSimSettings", 1)?;
    let coll = e.add(modifier.owner, "ClothCollSettings", 1)?;
    let weights = weights(e, modifier.owner)?;
    let cache = match particle_cache {
        Some(cache) => cache,
        None => point_cache(e, modifier.owner, 0)?,
    };
    for (field, value) in [
        ("bending_model", 1),
        ("stepsPerFrame", 5),
        ("flags", 1 << 9),
        ("presets", 2),
        ("maxspringlen", 10),
    ] {
        int_if(e, sim, "ClothSimSettings", field, value)?;
    }
    for (field, value) in [
        ("Cvi", 1.0),
        ("mass", 0.3),
        ("shear", 5.0),
        ("bending", 0.5),
        ("max_bend", 0.5),
        ("max_shear", 5.0),
        ("timescale", 1.0),
        ("time_scale", 1.0),
        ("maxgoal", 1.0),
        ("goalspring", 1.0),
        ("eff_force_scale", 1000.0),
        ("eff_wind_scale", 250.0),
        ("pressure_factor", 1.0),
        ("voxel_cell_size", 0.1),
        ("bending_damping", 0.5),
        ("tension", 15.0),
        ("compression", 15.0),
        ("max_tension", 15.0),
        ("max_compression", 15.0),
        ("tension_damp", 5.0),
        ("compression_damp", 5.0),
        ("shear_damp", 5.0),
        ("internal_spring_max_diversion", std::f32::consts::FRAC_PI_4),
        ("internal_tension", 15.0),
        ("internal_compression", 15.0),
        ("max_internal_tension", 15.0),
        ("max_internal_compression", 15.0),
    ] {
        floats_if(e, sim, "ClothSimSettings", field, &[value])?;
    }
    floats_if(e, sim, "ClothSimSettings", "gravity", &[0., 0., -9.81])?;
    e.ptr(sim, "effector_weights", weights.old)?;
    ints(e, coll, &[("flags", 2), ("loop_count", 2)])?;
    scalars(
        e,
        coll,
        &[
            ("epsilon", 0.015),
            ("selfepsilon", 0.015),
            ("friction", 5.),
            ("self_friction", 5.),
        ],
    )?;
    e.ptr(modifier, "sim_parms", sim.old)?;
    e.ptr(modifier, "coll_parms", coll.old)?;
    e.ptr(modifier, "point_cache", cache.old)?;
    if particle_cache.is_some() {
        // The cache is a member of the particle system's ListBase, not the cloth modifier's.
        e.int(sim, "flags", (1 << 9) | (1 << 13))?;
        e.int(sim, "vgroup_mass", 1)?;
    } else {
        e.push(modifier, "ptcaches", cache)?;
    }
    Ok(())
}

pub(super) fn soft_body(e: &mut Edit<'_>, object: Key) -> Result<Key> {
    let ob = e.value(object)?;
    if let Some(soft) = ob.follow("soft") {
        return Ok(Key::data(object.owner, soft.old()));
    }
    let flags = ob.int("softflag") | 6;
    let sb = e.add(object.owner, "SoftBody", 1)?;
    scalars(
        e,
        sb,
        &[
            ("nodemass", 1.),
            ("grav", 9.8),
            ("mediafrict", 0.5),
            ("rklimit", 0.1),
            ("physics_speed", 1.),
            ("goalspring", 0.5),
            ("maxgoal", 1.),
            ("defgoal", 0.7),
            ("inspring", 0.5),
            ("infrict", 0.5),
            ("inpush", 0.5),
            ("shearstiff", 1.),
            ("colball", 0.49),
            ("balldamp", 0.5),
            ("ballstiff", 1.),
        ],
    )?;
    ints(
        e,
        sb,
        &[
            ("fuzzyness", 1),
            ("solverflags", 2),
            ("sbc_mode", 1),
            ("minloops", 10),
            ("maxloops", 300),
            ("choke", 3),
            ("last_frame", 0),
        ],
    )?;
    let cache = point_cache(e, object.owner, 0)?;
    ptr_if(e, sb, "SoftBody", "pointcache", cache.old)?;
    if e.file.dna().find("SoftBody_Shared").is_some() {
        let shared = e.add(object.owner, "SoftBody_Shared", 1)?;
        e.ptr(shared, "pointcache", cache.old)?;
        e.push(shared, "ptcaches", cache)?;
        e.ptr(sb, "shared", shared.old)?;
        ptr_if(e, sb, "SoftBody", "ptcaches.first", cache.old)?;
        ptr_if(e, sb, "SoftBody", "ptcaches.last", cache.old)?;
    } else {
        e.push(sb, "ptcaches", cache)?;
    }
    let weights = weights(e, object.owner)?;
    e.ptr(sb, "effector_weights", weights.old)?;
    e.ptr(object, "soft", sb.old)?;
    e.int(object, "softflag", flags)?;
    Ok(sb)
}

// Fluid domain stores a two-element pointer array and a two-element ListBase array.
fn domain_cache(e: &mut Edit<'_>, domain: Key) -> Result<()> {
    let cache = point_cache(e, domain.owner, 1 << 6)?;
    let h = e.file.header();
    for (field, count) in [("point_cache", 1), ("ptcaches", 2)] {
        let bytes = e.field(domain, field)?;
        for word in bytes.chunks_exact_mut(h.pointer_size).take(count) {
            super::super::edit::write_uint(h.endian, word, cache.old)?;
        }
    }
    Ok(())
}

fn fluid_domain(e: &mut Edit<'_>, key: Key, name: &str) -> Result<()> {
    ints(
        e,
        key,
        &[
            ("adapt_margin", 4),
            ("boundary_width", 1),
            ("cache_data_format", 2),
            ("cache_frame_end", 250),
            ("cache_frame_start", 1),
            ("cache_mesh_format", 16),
            ("cache_noise_format", 2),
            ("cache_particle_format", 2),
            ("diss_speed", 5),
            ("flags", 776),
            ("guiding_beta", 5),
            ("highres_sampling", 2),
            ("maxres", 32),
            ("mesh_scale", 2),
            ("mesh_smoothen_neg", 1),
            ("mesh_smoothen_pos", 1),
            ("noise_scale", 2),
            ("particle_maximum", 16),
            ("particle_minimum", 8),
            ("particle_number", 2),
            ("particle_scale", 1),
            ("simulation_method", 1),
            ("sndparticle_k_ta", 40),
            ("sndparticle_k_wc", 200),
            ("sndparticle_potential_radius", 2),
            ("sndparticle_update_radius", 2),
            ("solver_res", 3),
            ("timesteps_maximum", 4),
            ("timesteps_minimum", 1),
            ("vector_draw_mac_components", 7),
            ("vector_scale_with_magnitude", 1),
            ("viscosity_exponent", 6),
        ],
    )?;
    scalars(
        e,
        key,
        &[
            ("adapt_threshold", 0.002),
            ("alpha", 1.),
            ("beta", 1.),
            ("burning_rate", 0.75),
            ("cfl_condition", 2.),
            ("clipping", 1e-6),
            ("display_thickness", 1.),
            ("flame_ignition", 1.5),
            ("flame_max_temp", 3.),
            ("flame_smoke", 1.),
            ("flame_vorticity", 0.5),
            ("flip_ratio", 0.97),
            ("fractions_distance", 0.5),
            ("fractions_threshold", 0.05),
            ("grid_scale", 1.),
            ("gridlines_upper_bound", 1.),
            ("guiding_alpha", 2.),
            ("guiding_vel_factor", 2.),
            ("mesh_concave_lower", 0.4),
            ("mesh_concave_upper", 3.5),
            ("mesh_particle_radius", 2.),
            ("noise_pos_scale", 2.),
            ("noise_strength", 1.),
            ("noise_time_anim", 0.1),
            ("particle_band_width", 3.),
            ("particle_radius", 1.),
            ("particle_randomness", 0.1),
            ("slice_depth", 0.5),
            ("slice_per_voxel", 5.),
            ("sndparticle_k_b", 0.5),
            ("sndparticle_k_d", 0.6),
            ("sndparticle_l_max", 25.),
            ("sndparticle_l_min", 10.),
            ("sndparticle_tau_max_k", 5.),
            ("sndparticle_tau_max_ta", 20.),
            ("sndparticle_tau_max_wc", 8.),
            ("sndparticle_tau_min_k", 1.),
            ("sndparticle_tau_min_ta", 5.),
            ("sndparticle_tau_min_wc", 2.),
            ("time_scale", 1.),
            ("vector_scale", 1.),
            ("velocity_scale", 1.),
            ("viscosity_base", 1.),
            ("viscosity_value", 0.05),
        ],
    )?;
    e.floats(key, "gravity", &[0., 0., -9.81])?;
    e.floats(key, "flame_smoke_color", &[0.7; 3])?;
    e.floats(key, "gridlines_range_color", &[1., 0., 0., 1.])?;
    for field in ["fluidmat", "fluidmat_wt", "imat", "obmat"] {
        e.floats(key, field, &glam::Mat4::IDENTITY.to_cols_array())?;
    }
    e.string(key, "cache_directory", name)?;
    let weights = weights(e, key.owner)?;
    e.ptr(key, "effector_weights", weights.old)?;
    domain_cache(e, key)
}

fn fluid_flow(e: &mut Edit<'_>, key: Key) -> Result<()> {
    ints(
        e,
        key,
        &[("behavior", 2), ("flags", 50), ("source", 1), ("type", 1)],
    )?;
    scalars(
        e,
        key,
        &[
            ("density", 1.),
            ("fuel_amount", 1.),
            ("particle_size", 1.),
            ("surface_distance", 1.),
            ("temperature", 1.),
            ("texture_size", 1.),
            ("vel_multi", 1.),
        ],
    )?;
    e.floats(key, "color", &[0.7; 3])
}

fn ramp(e: &mut Edit<'_>, owner: u64, falloff: bool) -> Result<Key> {
    let ramp = e.add(owner, "ColorBand", 1)?;
    e.int(ramp, "tot", 2)?;
    let dna = e.file.dna();
    let ty = dna
        .find("CBData")
        .ok_or_else(|| ShimError::missing("CBData"))?;
    let stride = dna.structure(ty).unwrap().size;
    let offsets = ["r", "g", "b", "a", "pos"].map(|name| dna.field(ty, name).map(|f| f.offset));
    let unit = match e.file.header().endian {
        Endian::Little => 1f32.to_le_bytes(),
        Endian::Big => 1f32.to_be_bytes(),
    };
    let bytes = e.field(ramp, "data")?;
    for (i, off) in offsets.into_iter().enumerate() {
        let off = off.ok_or_else(|| ShimError::missing("CBData component"))?;
        if falloff && i < 4 {
            bytes[off..off + 4].copy_from_slice(&unit);
        }
        if !falloff || i != 3 {
            bytes[stride + off..stride + off + 4].copy_from_slice(&unit);
        }
    }
    Ok(ramp)
}

fn paint_brush(e: &mut Edit<'_>, brush: Key) -> Result<()> {
    ints(
        e,
        brush,
        &[("flags", 20), ("proximity_falloff", 1), ("wave_type", 3)],
    )?;
    scalars(
        e,
        brush,
        &[
            ("r", 0.15),
            ("g", 0.4),
            ("b", 0.8),
            ("alpha", 1.),
            ("wetness", 1.),
            ("paint_distance", 1.),
            ("particle_radius", 0.2),
            ("particle_smooth", 0.05),
            ("wave_factor", 1.),
            ("smudge_strength", 0.3),
            ("max_velocity", 1.),
        ],
    )?;
    for (field, falloff) in [("paint_ramp", true), ("vel_ramp", false)] {
        let value = ramp(e, brush.owner, falloff)?;
        e.ptr(brush, field, value.old)?;
    }
    Ok(())
}

fn paint_canvas(e: &mut Edit<'_>, canvas: Key, range: [i64; 2], path: &str) -> Result<()> {
    let surface = e.add(canvas.owner, "DynamicPaintSurface", 1)?;
    let cache = point_cache(e, canvas.owner, 1 << 6)?;
    let weights = weights(e, canvas.owner)?;
    e.ptr(surface, "canvas", canvas.old)?;
    e.ptr(surface, "pointcache", cache.old)?;
    e.push(surface, "ptcaches", cache)?;
    e.ptr(surface, "effector_weights", weights.old)?;
    ints(
        e,
        surface,
        &[
            ("flags", 1593),
            ("format", 1),
            ("effect_ui", 1),
            ("diss_speed", 250),
            ("dry_speed", 500),
            ("image_resolution", 256),
            ("start_frame", range[0]),
            ("end_frame", range[1]),
        ],
    )?;
    scalars(
        e,
        surface,
        &[
            ("color_dry_threshold", 1.),
            ("disp_factor", 1.),
            ("influence_scale", 1.),
            ("radius_scale", 1.),
            ("spread_speed", 1.),
            ("color_spread_speed", 1.),
            ("shrink_speed", 1.),
            ("wave_damping", 0.04),
            ("wave_speed", 1.),
            ("wave_timescale", 1.),
            ("wave_spring", 0.20),
            ("wave_smoothness", 1.),
        ],
    )?;
    e.floats(surface, "init_color", &[1.; 4])?;
    let canvas_data = e.value(canvas).ok();
    let names = canvas_data.into_iter().flat_map(|v| v.list("surfaces")).map(|v| v.string("name")).collect();
    let name = super::super::ids::view_layers::unique_name(&names, "Surface");
    let outputs = paint::output_names(canvas_data, surface.old, 0, 1);
    for (field, value) in [
        ("name", name.as_ref()),
        ("output_name", outputs[0].as_str()),
        ("output_name2", outputs[1].as_str()),
        ("image_output_path", path),
    ] {
        e.string(surface, field, value)?;
    }
    e.push(canvas, "surfaces", surface)
}

fn ptrs(file: &Blend<'_>, ty: usize, data: &[u8], visit: &mut impl FnMut(u64)) {
    let dna = file.dna();
    let head = file.header();
    let Some(layout) = dna.structure(ty) else {
        return;
    };
    for field in &layout.fields {
        let Some(bytes) = data.get(field.offset..field.offset + field.size) else {
            continue;
        };
        if field.pointer {
            // These point back to the containing modifier, or at a separate particle system.
            if matches!(
                dna.field_name(field).trim_start_matches('*'),
                "fmd" | "pmd" | "psys" | "canvas"
            ) {
                continue;
            }
            for word in bytes.chunks_exact(head.pointer_size) {
                visit(if head.pointer_size == 8 {
                    head.endian.u64(word.try_into().unwrap())
                } else {
                    u64::from(head.endian.u32(word.try_into().unwrap()))
                });
            }
        } else if let Some(ty) = dna.find(dna.type_name(field.ty)) {
            let stride = dna.type_size(field.ty);
            if stride != 0 {
                for row in bytes.chunks_exact(stride) {
                    ptrs(file, ty, row, visit);
                }
            }
        }
    }
}

fn delete_graph(
    e: &mut Edit<'_>,
    owner: Value<'_>,
    roots: impl IntoIterator<Item = u64>,
) -> Result<()> {
    let mut pending: Vec<_> = roots.into_iter().collect();
    let mut seen = HashSet::new();
    while let Some(address) = pending.pop() {
        if address == 0 || !seen.insert(address) {
            continue;
        }
        let Some(block) = owner.block(address) else {
            continue;
        }; // ID references are not owned.
        let file = owner.file();
        if block.sdna != 0
            && let Some(layout) = file.dna().structure(block.sdna)
            && layout.size != 0
        {
            for row in file
                .payload(block)
                .chunks_exact(layout.size)
                .take(block.count)
            {
                ptrs(file, block.sdna, row, &mut |address| pending.push(address));
            }
        }
        e.delete(Key::data(owner.old(), address))?;
    }
    Ok(())
}

const FLUID_FIELDS: [&str; 3] = ["domain", "flow", "effector"];

pub(in crate::dom) fn free(e: &mut Edit<'_>, object: Key, modifier: Key) -> Result<()> {
    let owner = e.value(object)?;
    let v = e.value(modifier)?;
    match v.ty() {
        "ClothModifierData" => delete_graph(
            e,
            owner,
            [
                v.ptr("sim_parms"),
                v.ptr("coll_parms"),
                v.ptr("point_cache"),
                v.ptr("ptcaches.first"),
            ],
        ),
        "FluidModifierData" => delete_graph(e, owner, FLUID_FIELDS.map(|name| v.ptr(name))),
        "DynamicPaintModifierData" => {
            let canvas = v.ptr("canvas");
            let brush = v.ptr("brush");
            paint::delete_canvas(e, owner, canvas)?;
            delete_graph(e, owner, [brush])
        }
        "SoftbodyModifierData" => {
            delete_graph(e, owner, [owner.ptr("soft")])?;
            e.ptr(object, "soft", 0)?;
            e.int(object, "softflag", 0)
        }
        _ => Ok(()),
    }
}

pub(in crate::dom) fn soft_flag(property: &str) -> Option<i64> {
    Some(match property {
        "use_goal" => 1 << 1,
        "use_edges" => 1 << 2,
        "use_stiff_quads" => 1 << 3,
        "use_self_collision" => 1 << 9,
        "use_face_collision" => 1 << 10,
        "use_edge_collision" => 1 << 11,
        _ => return None,
    })
}

impl NativeEngine {
    pub(in crate::dom) fn set_fluid_modifier_type(
        &mut self,
        modifier: Handle,
        kind: &str,
    ) -> Result<()> {
        let m = self.value(modifier)?;
        if m.ty() != "FluidModifierData" {
            return Err(ShimError::value("expected a Fluid modifier"));
        }
        let (kind, variant) = match kind {
            "NONE" => (0, None),
            "DOMAIN" => (1, Some(("domain", "FluidDomainSettings"))),
            "FLOW" => (2, Some(("flow", "FluidFlowSettings"))),
            "EFFECTOR" => (4, Some(("effector", "FluidEffectorSettings"))),
            _ => {
                return Err(ShimError::value(
                    "fluid_type expects NONE, DOMAIN, FLOW or EFFECTOR",
                ));
            }
        };
        self.writable(modifier)?;
        if kind == 1 && m.ptr("domain") != 0 {
            return Ok(());
        }
        let object = Key::id(modifier.owner());
        let path = if kind == 1 {
            Some(self.physics_cache_path(&format!("cache_fluid_{:08x}", modifier.old() as u32))?)
        } else {
            None
        };
        self.edit(|e| {
            free(e, object, modifier.key)?;
            for field in FLUID_FIELDS {
                e.ptr(modifier.key, field, 0)?;
            }
            e.int(modifier.key, "type", kind)?;
            if let Some((field, ty)) = variant {
                let data = e.add(object.owner, ty, 1)?;
                e.ptr(data, "fmd", modifier.old())?;
                e.ptr(modifier.key, field, data.old)?;
                match kind {
                    1 => {
                        fluid_domain(e, data, path.as_deref().unwrap())?;
                        e.int(object, "dt", 2)?;
                    }
                    2 => fluid_flow(e, data)?,
                    _ => {
                        ints(e, data, &[("flags", 2), ("guiding_mode", 2)])?;
                        e.floats(data, "vel_multi", &[1.])?;
                    }
                }
            }
            Ok(())
        })
    }

    pub fn dynamic_paint_type_toggle(&mut self, object: Handle, kind: &str) -> Result<bool> {
        self.writable(object)?;
        let (field, ty) = match kind {
            "CANVAS" => ("canvas", "DynamicPaintCanvasSettings"),
            "BRUSH" => ("brush", "DynamicPaintBrushSettings"),
            _ => return Err(ShimError::value("type expects CANVAS or BRUSH")),
        };
        let Some(modifier) = self.modifiers(object)?.into_iter().find(|&h| {
            self.value(h)
                .is_ok_and(|m| m.ty() == "DynamicPaintModifierData")
        }) else {
            return Ok(false);
        };
        let scene = self.value(self.active_scene()?)?;
        let range = [scene.int("r.sfra"), scene.int("r.efra")];
        let path = if field == "canvas" && self.value(modifier)?.ptr(field) == 0 {
            Some(self.physics_cache_path("cache_dynamicpaint")?)
        } else {
            None
        };
        self.edit(|e| {
            let old = e.value(modifier.key)?.ptr(field);
            if old != 0 {
                let object = e.value(object.key)?;
                if field == "canvas" {
                    paint::delete_canvas(e, object, old)?;
                } else {
                    delete_graph(e, object, [old])?;
                }
                e.ptr(modifier.key, field, 0)?;
            } else {
                let data = e.add(object.old(), ty, 1)?;
                e.ptr(data, "pmd", modifier.old())?;
                e.ptr(modifier.key, field, data.old)?;
                if field == "canvas" {
                    paint_canvas(e, data, range, path.as_deref().unwrap())?;
                } else {
                    paint_brush(e, data)?;
                }
            }
            Ok(true)
        })
    }

    pub(in crate::dom) fn set_fluid_settings_type(
        &mut self,
        h: Handle,
        property: &str,
        value: &str,
    ) -> Result<()> {
        let record = self.value(h)?;
        let current = record.int("type");
        if property == "flow_type" {
            let kind = match value {
                "SMOKE" => 1,
                "FIRE" => 2,
                "BOTH" => 3,
                "LIQUID" => 4,
                _ => return Err(ShimError::value("unknown fluid flow type")),
            };
            if kind == current {
                return Ok(());
            }
            return self.edit(|e| {
                e.int(h.key, "type", kind)?;
                if kind == 4 {
                    e.int(h.key, "source", 1)?;
                    e.floats(h.key, "surface_distance", &[0.])?;
                } else if current == 4 {
                    e.floats(h.key, "surface_distance", &[1.])?;
                }
                Ok(())
            });
        }
        let liquid = match value {
            "GAS" => false,
            "LIQUID" => true,
            _ => return Err(ShimError::value("unknown fluid domain type")),
        };
        let borders = record.int("border_collisions");
        let field = record.int("coba_field");
        let depth = record.int("openvdb_data_depth");
        let particle_type = record.int("particle_type");
        let object = self.handle(Key::id(h.owner()))?;
        let object_record = self.value(object)?;
        let flip_system = object_record.list("particlesystem")
            .find(|system| system.follow("part").is_some_and(|part| part.int("type") == 4));
        let flip_modifier = flip_system.and_then(|system| object_record.list("modifiers")
            .find(|modifier| modifier.ty() == "ParticleSystemModifierData" && modifier.ptr("psys") == system.old()))
            .map(|modifier| self.handle(Key::data(object.old(), modifier.old()))).transpose()?;
        let use_flip = liquid && object_record.int("type") == 1;
        self.transaction(|e| {
            if use_flip && flip_modifier.is_none() {
                let modifier = e.create_modifier_record(object, "PARTICLE_SYSTEM", "Liquid Particle System", false)?;
                e.edit(|edit| super::particles::attach_fluid(edit, object.key, modifier.key, 4))?;
            } else if !use_flip && let Some(modifier) = flip_modifier {
                e.remove_modifier(object, modifier)?;
            }
            e.edit(|e| {
                e.int(h.key, "type", i64::from(liquid))?;
                e.int(h.key, "particle_type", particle_type & !1 | i64::from(use_flip))?;
                e.int(h.key, "border_collisions", if liquid { borders | 126 } else { borders & !126 })?;
                e.int(object.key, "dt", if liquid { 3 } else { 2 })?;
                if liquid && matches!(field, 0..=2 | 4 | 8..=10) {
                    e.int(h.key, "coba_field", 14)?;
                } else if !liquid && matches!(field, 14..=17) {
                    e.int(h.key, "coba_field", 0)?;
                }
                if !liquid && depth == 2 {
                    e.int(h.key, "openvdb_data_depth", 0)?;
                }
                Ok(())
            })
        })
    }

    pub(in crate::dom) fn set_fluid_particle_system(&mut self,h:Handle,kind:i64,combined:bool)->Result<()> {
        let domain=self.value(h)?;
        let liquid=domain.int("type")==1;
        let mut enabled=domain.int("particle_type");
        let object=self.handle(Key::id(h.owner()))?;
        let raw=self.value(object)?;
        let mesh=raw.int("type")==1;
        let mut systems=[None;9];
        for m in raw.list("modifiers").filter(|m|m.ty()=="ParticleSystemModifierData") {
            if let Some(part)=m.follow("psys").and_then(|s|s.follow("part")) {
                let ty=part.int("type");
                if (4..=12).contains(&ty) {
                    systems[(ty-4) as usize]=Some(self.handle(Key::data(object.old(),m.old()))?);
                }
            }
        }
        let bits=|k|super::particles::fluid_channels(k).unwrap();
        self.transaction(|engine| {
            let create=|engine:&mut NativeEngine,k:i64| {
                let modifier=[
                    "Liquid Particle System","Spray Particle System","Bubble Particle System",
                    "Foam Particle System","Tracer Particle System","Spray + Foam Particle System",
                    "Spray + Bubble Particle System","Foam + Bubble Particle System","Spray + Foam + Bubble Particle System",
                ][(k-4) as usize];
                let m=engine.create_modifier_record(object,"PARTICLE_SYSTEM",modifier,false)?;
                engine.edit(|edit|super::particles::attach_fluid(edit,object.key,m.key,k))
            };
            if combined {
                let target=kind+8;
                if kind==0 || (mesh && systems[(target-4) as usize].is_none()) {
                    let combined_bits=if kind==0 {0}else{
                        create(engine,target)?;
                        bits(target)
                    };
                    enabled|=combined_bits;
                    for k in [5,7,6,9,10,11,12] {
                        if k==target {continue;}
                        if k>=9 || bits(k)&combined_bits!=0 {
                            if let Some(m)=systems[(k-4) as usize] {engine.remove_modifier(object,m)?;}
                        } else if mesh && enabled&bits(k)!=0 && systems[(k-4) as usize].is_none() {
                            create(engine,k)?;
                        }
                    }
                }
                engine.edit(|edit|edit.int(h.key,"sndparticle_combined_export",kind))?;
            } else if let Some(m)=systems[(kind-4) as usize] {
                engine.remove_modifier(object,m)?;
                enabled&=!bits(kind);
            } else if mesh && (kind!=4 || liquid) {
                create(engine,kind)?;
                enabled|=bits(kind);
            } else {
                enabled&=!bits(kind);
            }
            engine.edit(|edit|edit.int(h.key,"particle_type",enabled))
        })
    }

    fn physics_cache_path(&self, name: &str) -> Result<String> {
        if self.file_path().is_empty() {
            Ok(self
                .tempdir_session()?
                .join(name)
                .to_string_lossy()
                .into_owned())
        } else {
            Ok(format!("//{name}"))
        }
    }
}
