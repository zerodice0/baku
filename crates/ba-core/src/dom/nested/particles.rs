use super::{Edit, Handle, Key, Kind, NativeEngine, Result, ShimError};

fn child_count_field(e: &Edit<'_>, render: bool) -> &'static str {
    let current = if render {
        "child_render_percent"
    } else {
        "child_percent"
    };
    if super::has_field(e, "ParticleSettings", current) {
        current
    } else if render {
        "ren_child_nbr"
    } else {
        "child_nbr"
    }
}

const TEXTURE_SLOTS: usize = 18;

pub(in crate::dom) fn texture_defaults(e: &mut Edit<'_>, key: Key) -> Result<()> {
    for (field, val) in [
        ("noisesize", 0.25),
        ("turbul", 5.),
        ("bright", 1.),
        ("contrast", 1.),
        ("saturation", 1.),
        ("rfac", 1.),
        ("gfac", 1.),
        ("bfac", 1.),
        ("filtersize", 1.),
        ("mg_H", 1.),
        ("mg_lacunarity", 2.),
        ("mg_octaves", 2.),
        ("mg_offset", 1.),
        ("mg_gain", 1.),
        ("dist_amount", 1.),
        ("ns_outscale", 1.),
        ("vn_w1", 1.),
        ("vn_mexp", 2.5),
        ("cropxmax", 1.),
        ("cropymax", 1.),
        ("nabla", 0.025),
    ] {
        e.floats(key, field, &[val])?;
    }
    for (field, val) in [
        ("noisedepth", 2),
        ("imaflag", 3),
        ("flag", 1032),
        ("type", 8),
        ("xrepeat", 1),
        ("yrepeat", 1),
        ("extend", 3),
        ("iuser.framenr", 1),
        ("iuser.sfra", 1),
        ("iuser.frames", 100),
    ] {
        e.int(key, field, val)?;
    }
    Ok(())
}

fn texture_slot_defaults(e: &mut Edit<'_>, slot: Key) -> Result<()> {
    e.int(slot, "texco", 16)?;
    e.int(slot, "mapto", 1)?;
    for (i, axis) in ["projx", "projy", "projz"].into_iter().enumerate() {
        e.int(slot, axis, i as i64 + 1)?;
    }
    e.floats(slot, "size", &[1.; 3])?;
    e.floats(slot, "random_angle", &[std::f32::consts::TAU])?;
    for field in [
        "r",
        "b",
        "k",
        "def_var",
        "colfac",
        "alphafac",
        "timefac",
        "lengthfac",
        "clumpfac",
        "dampfac",
        "kinkfac",
        "kinkampfac",
        "roughfac",
        "padensfac",
        "gravityfac",
        "lifefac",
        "sizefac",
        "ivelfac",
        "fieldfac",
        "twistfac",
    ] {
        e.floats(slot, field, &[1.])?;
    }
    Ok(())
}

impl NativeEngine {
    pub fn particle_texture_slots(&self, part: Handle) -> Result<[Option<Handle>; TEXTURE_SLOTS]> {
        let record = self.value(part)?;
        if record.ty() != "ParticleSettings" {
            return Err(ShimError::invalid("expected particle settings"));
        }
        let array = record
            .field("mtex")
            .ok_or_else(|| ShimError::missing("particle texture slots"))?;
        let mut out = [None; TEXTURE_SLOTS];
        for (i, dest) in out.iter_mut().enumerate() {
            let old = array.at(i).map_or(0, |v| v.ptr(""));
            if old != 0 {
                *dest = Some(self.handle(Key::data(part.owner(), old))?);
            }
        }
        Ok(out)
    }

    pub fn particle_texture_slot_create(
        &mut self,
        part: Handle,
        index: Option<usize>,
    ) -> Result<Handle> {
        let slots = self.particle_texture_slots(part)?;
        let i = match index {
            Some(i) if i < TEXTURE_SLOTS => i,
            Some(_) => return Err(ShimError::range("particle texture slot index out of range")),
            None => slots
                .iter()
                .position(Option::is_none)
                .ok_or_else(|| ShimError::range("all particle texture slots are occupied"))?,
        };
        self.replace_particle_texture_slot(part, i, slots[i], true)?
            .ok_or_else(|| ShimError::missing("particle texture slot"))
    }

    pub fn particle_texture_slot_clear(&mut self, part: Handle, i: usize) -> Result<()> {
        let slots = self.particle_texture_slots(part)?;
        let old = *slots
            .get(i)
            .ok_or_else(|| ShimError::range("particle texture slot index out of range"))?;
        self.replace_particle_texture_slot(part, i, old, false)
            .map(|_| ())
    }

    fn replace_particle_texture_slot(
        &mut self,
        part: Handle,
        index: usize,
        old: Option<Handle>,
        create: bool,
    ) -> Result<Option<Handle>> {
        self.writable(part)?;
        let texture = old
            .map(|slot| self.value(slot).map(|v| v.ptr("tex")))
            .transpose()?
            .unwrap_or(0);
        let fresh = self.edit(|e| {
            if texture != 0 {
                let id = Key::id(texture);
                let v = e.value(id)?;
                e.int(
                    id,
                    "id.us",
                    v.int("id.us")
                        .saturating_sub(1)
                        .max(i64::from(v.int("id.flag") & 512 != 0)),
                )?;
            }
            if let Some(old) = old {
                e.delete(old.key)?;
            }
            let new = if create {
                let slot = e.add(part.owner(), "MTex", 1)?;
                texture_slot_defaults(e, slot)?;
                Some(slot)
            } else {
                None
            };
            let h = e.file.header();
            let addr = new.map_or(0, |v| v.old);
            let bytes = match h.endian {
                ba_blend::Endian::Little => addr.to_le_bytes(),
                ba_blend::Endian::Big => addr.to_be_bytes(),
            };
            let bytes = match h.endian {
                ba_blend::Endian::Little => &bytes[..h.pointer_size],
                ba_blend::Endian::Big => &bytes[8 - h.pointer_size..],
            };
            e.field(part.key, "mtex")?
                .chunks_exact_mut(h.pointer_size)
                .nth(index)
                .ok_or_else(|| ShimError::range("particle texture slot index out of range"))?
                .copy_from_slice(bytes);
            Ok(new)
        })?;
        fresh.map(|k| self.handle(k)).transpose()
    }
}

pub(in crate::dom) fn defaults(e: &mut Edit<'_>, part: Key) -> Result<()> {
    // DNA_particle_types.h. Distances, times and sizes below are in DNA units.
    for (field, value) in [
        ("flag", (1 << 7) | (1 << 8) | (1 << 15)),
        ("from", 1),
        ("phystype", 1),
        ("rotmode", 2),
        ("avemode", 1),
        ("draw_as", 10),
        ("ren_as", 1),
        ("draw_col", 1),
        ("draw_step", 2),
        ("ren_step", 3),
        ("hair_step", 5),
        ("keys_step", 5),
        ("adapt_angle", 5),
        ("adapt_pix", 3),
        ("disp", 100),
        ("omat", 1),
        ("integrator", 1),
        ("kink_axis", 2),
        ("totpart", 1000),
        ("grid_res", 10),
        (child_count_field(e, false), 10),
        (child_count_field(e, true), 100),
        ("kink_extra_steps", 4),
        ("keyed_loops", 1),
        ("shape_flag", 1),
        ("trail_count", 1),
    ] {
        e.int(part, field, value)?;
    }
    for (field, value) in [
        ("draw_size", 0.1),
        ("color_vec_max", 1.),
        ("sta", 1.),
        ("end", 200.),
        ("lifetime", 50.),
        ("timetweak", 1.),
        ("courant_target", 0.2),
        ("jitfac", 1.),
        ("normfac", 1.),
        ("mass", 1.),
        ("size", 0.05),
        ("childsize", 1.),
        ("childrad", 0.2),
        ("kink_amp", 0.2),
        ("kink_freq", 2.),
        ("kink_amp_clump", 1.),
        ("rough1_size", 1.),
        ("rough2_size", 1.),
        ("rough_end_shape", 1.),
        ("clength", 1.),
        ("path_end", 1.),
        ("clump_noise_size", 1.),
        ("rad_root", 1.),
        ("rad_scale", 0.01),
    ] {
        e.floats(part, field, &[value])?;
    }
    e.floats(part, "draw_line", &[0.5, 0.])?;
    let weights = e.add(part.old, "EffectorWeights", 1)?;
    e.floats(weights, "weight", &[1.; 14])?;
    e.floats(weights, "global_gravity", &[1.])?;
    e.ptr(part, "effector_weights", weights.old)?;
    for name in ["pd", "pd2"] {
        let field = new_field(e, part.old)?;
        e.ptr(part, name, field.old)?;
    }
    Ok(())
}

pub(super) fn attach(e: &mut Edit<'_>, object: Key, modifier: Key, name: &str) -> Result<()> {
    attach_system(e, object, modifier, name, "ParticleSettings", None)
}

pub(in crate::dom) fn fluid_channels(kind:i64)->Option<i64> {
    [1,2,4,8,16,10,6,12,14].get(kind.checked_sub(4)? as usize).copied()
}

pub(super) fn attach_fluid(e: &mut Edit<'_>, object: Key, modifier: Key, kind: i64) -> Result<()> {
    let (settings,name)=[
        ("LiquidParticleSettings","Liquid"),("SprayParticleSettings","Spray"),
        ("BubbleParticleSettings","Bubbles"),("FoamParticleSettings","Foam"),
        ("TracerParticleSettings","Tracers"),("SprayFoamParticleSettings","Spray + Foam"),
        ("SprayBubbleParticleSettings","Spray + Bubbles"),("FoamBubbleParticleSettings","Foam + Bubble Particles"),
        ("SprayFoamBubbleParticleSettings","Spray + Foam + Bubbles"),
    ][(kind-4) as usize];
    attach_system(e, object, modifier, name, settings, Some(kind))
}

fn attach_system(e: &mut Edit<'_>, object: Key, modifier: Key, name: &str, settings: &str, fluid: Option<i64>) -> Result<()> {
    let existing: Vec<_> = e
        .value(object)?
        .list("particlesystem")
        .map(|s| {
            (
                Key::data(object.owner, s.old()),
                s.int("flag"),
                s.string("name").to_owned(),
            )
        })
        .collect();
    let names: Vec<_> = existing.iter().map(|(_, _, name)| name.clone()).collect();
    let name = super::unique_child_name(name, super::MAX_TEXT, &names);
    for (key, flag, _) in existing {
        if fluid.is_none() && flag & 1 != 0 {
            e.int(key, "flag", flag & !1)?;
        }
    }
    let system = e.add(object.owner, "ParticleSystem", 1)?;
    let cache = e.add(object.owner, "PointCache", 1)?;
    for (field, value) in [
        ("startframe", 1),
        ("endframe", 250),
        ("step", 1),
        ("index", -1),
    ] {
        e.int(cache, field, value)?;
    }
    let kind = Kind::ParticleSettings;
    let name_part = super::super::unique_name(e.file, kind, settings)?;
    let part = e.add_id(kind, &name_part)?;
    defaults(e, part)?;
    e.int(part, "id.us", 1)?;
    if let Some(fluid)=fluid {
        for (field, value) in [("type", fluid), ("totpart", 0), ("phystype", 0), ("draw_col", 2)] {
            e.int(part, field, value)?;
        }
        if fluid==6 || fluid==7 {e.int(part,"draw_as",fluid-4)?;}
        e.floats(part, "draw_size", &[0.01])?;
    }
    e.string(system, "name", &name)?;
    e.int(system, "flag", i64::from(fluid.is_none()))?;
    e.ptr(system, "part", part.old)?;
    e.ptr(system, "pointcache", cache.old)?;
    e.push(system, "ptcaches", cache)?;
    e.push(object, "particlesystem", system)?;
    e.ptr(modifier, "psys", system.old)
}

pub(in crate::dom) const BOID_RULES: &[(&str, i64, &str, &str)] = &[
    ("GOAL", 1, "BoidRuleGoalAvoid", "Goal"),
    ("AVOID", 2, "BoidRuleGoalAvoid", "Avoid"),
    (
        "AVOID_COLLISION",
        3,
        "BoidRuleAvoidCollision",
        "Avoid Collision",
    ),
    ("SEPARATE", 4, "BoidRule", "Separate"),
    ("FLOCK", 5, "BoidRule", "Flock"),
    ("FOLLOW_LEADER", 6, "BoidRuleFollowLeader", "Follow Leader"),
    ("AVERAGE_SPEED", 7, "BoidRuleAverageSpeed", "Average Speed"),
    ("FIGHT", 8, "BoidRuleFight", "Fight"),
];

pub(in crate::dom) fn ensure_fluid(e: &mut Edit<'_>, part: Key) -> Result<()> {
    if e.value(part)?.ptr("fluid") != 0 {
        return Ok(());
    }
    let fluid = e.add(part.old, "SPHFluidSettings", 1)?;
    for (key, val) in [
        ("plasticity_constant", 0.1),
        ("yield_ratio", 0.1),
        ("rest_length", 1.),
        ("viscosity_omega", 2.),
        ("viscosity_beta", 0.1),
        ("stiffness_k", 1.),
        ("stiffness_knear", 1.),
        ("rest_density", 1.),
        ("radius", 1.),
    ] {
        e.floats(fluid, key, &[val])?;
    }
    e.int(fluid, "flag", 0b1111100)?;
    e.ptr(part, "fluid", fluid.old)
}

pub(in crate::dom) fn ensure_boids(e: &mut Edit<'_>, part: Key) -> Result<()> {
    if e.value(part)?.ptr("boids") != 0 {
        return Ok(());
    }
    let boids = e.add(part.old, "BoidSettings", 1)?;
    let state = e.add(part.old, "BoidState", 1)?;
    for (field, value) in [
        ("air_max_speed", 10.),
        ("air_max_acc", 0.5),
        ("air_max_ave", 0.5),
        ("air_personal_space", 1.),
        ("land_max_speed", 5.),
        ("land_max_acc", 0.5),
        ("land_max_ave", 0.5),
        ("land_personal_space", 1.),
        ("landing_smoothness", 3.),
        ("banking", 1.),
        ("pitch", 1.),
        ("height", 1.),
        ("health", 1.),
        ("accuracy", 1.),
        ("aggression", 2.),
        ("range", 1.),
        ("strength", 0.1),
    ] {
        e.floats(boids, field, &[value])?;
    }
    e.int(boids, "options", 1)?;
    e.int(boids, "last_state_id", 1)?;
    e.int(state, "flag", 1)?;
    e.int(state, "channels", -1)?;
    e.string(state, "name", "State")?;
    e.floats(state, "rule_fuzziness", &[0.5])?;
    e.floats(state, "volume", &[1.])?;
    add_boid_rule(e, state, "SEPARATE")?;
    add_boid_rule(e, state, "FLOCK")?;
    e.push(boids, "states", state)?;
    e.ptr(part, "boids", boids.old)
}

fn add_boid_rule(e: &mut Edit<'_>, state: Key, kind: &str) -> Result<Key> {
    let &(_, id, ty, name) = BOID_RULES
        .iter()
        .find(|r| r.0 == kind)
        .ok_or_else(|| super::ShimError::value("unknown boid rule"))?;
    let rule = e.add(state.owner, ty, 1)?;
    let (type_field, flag_field, name_field) = if ty == "BoidRule" {
        ("type", "flag", "name")
    } else {
        ("rule.type", "rule.flag", "rule.name")
    };
    e.int(rule, type_field, id)?;
    e.int(rule, flag_field, 12)?;
    e.string(rule, name_field, name)?;
    match id {
        3 => e.floats(rule, "look_ahead", &[2.])?,
        6 => e.floats(rule, "distance", &[1.])?,
        7 => e.floats(rule, "speed", &[0.5])?,
        8 => {
            e.floats(rule, "distance", &[100.])?;
            e.floats(rule, "flee_distance", &[100.])?;
        }
        _ => {}
    }
    e.push(state, "rules", rule)?;
    Ok(rule)
}

impl super::NativeEngine {
    pub fn active_particle_system(&self, ob: super::Handle) -> Result<Option<super::Handle>> {
        let record = self.value(ob)?;
        if record.ty() != "Object" {
            return Err(super::ShimError::invalid("expected Object"));
        }
        record
            .list("particlesystem")
            .find(|s| s.int("flag") & 1 != 0)
            .map(|s| self.handle(Key::data(ob.owner(), s.old())))
            .transpose()
    }

    pub fn remove_active_particle_system(&mut self, ob: super::Handle) -> Result<bool> {
        let Some(system) = self.active_particle_system(ob)? else {
            return Ok(false);
        };
        let modifier = self
            .modifiers(ob)?
            .into_iter()
            .find(|&m| self.value(m).is_ok_and(|m| m.ptr("psys") == system.old()))
            .ok_or_else(|| super::ShimError::missing("particle system modifier"))?;
        self.remove_modifier(ob, modifier)?;
        Ok(true)
    }

    pub fn ensure_particle_field(&mut self, object: super::Handle) -> Result<super::Handle> {
        self.writable(object)?;
        if let Some(field) = self.ptr(object, "field")? {
            return Ok(field);
        }
        let ob = object.key;
        let key = self.edit(|e| allocate_field(e, ob))?;
        self.handle(key)
    }

    pub fn set_particle_active_index(&mut self, object: super::Handle, index: usize) -> Result<()> {
        self.writable(object)?;
        let systems = self.collection_items(object, "particle_systems")?;
        if index >= systems.len() {
            return Err(super::ShimError::range("invalid particle system index"));
        }
        self.edit(|e| {
            for (i, system) in systems.into_iter().enumerate() {
                let flag = e.value(system.key)?.int("flag");
                let next = flag & !1 | i64::from(i == index);
                if flag != next {
                    e.int(system.key, "flag", next)?;
                }
            }
            Ok(())
        })
    }

    pub fn add_particle_target(&mut self, system: super::Handle) -> Result<super::Handle> {
        self.writable(system)?;
        if self.value(system)?.ty() != "ParticleSystem" {
            return Err(super::ShimError::invalid("expected particle system"));
        }
        let key = self.edit(|e| {
            let current = e.value(system.key)?.list("targets")
                .filter(|v| v.int("flag") & 1 != 0)
                .map(|v| (v.old(), v.int("flag")))
                .collect::<Vec<_>>();
            for (old, flags) in current {
                e.int(Key::data(system.owner(), old), "flag", flags & !1)?;
            }
            let target = e.add(system.owner(), "ParticleTarget", 1)?;
            e.int(target, "psys", 1)?;
            e.int(target, "flag", 1)?;
            e.push(system.key, "targets", target)?;
            Ok(target)
        })?;
        self.handle(key)
    }

    pub fn add_particle_boid_rule(
        &mut self,
        settings: super::Handle,
        name: &str,
    ) -> Result<super::Handle> {
        self.writable(settings)?;
        let boids = self
            .ptr(settings, "boids")?
            .ok_or_else(|| super::ShimError::missing("boid settings"))?;
        let states = self.collection_items(boids, "states")?;
        let state = states.iter().copied()
            .find(|&state| self.value(state).is_ok_and(|v| v.int("flag") & 1 != 0))
            .or_else(|| states.first().copied())
            .ok_or_else(|| super::ShimError::missing("boid state"))?;
        let key = self.edit(|e| {
            let rule_flag = |v: ba_blend::Value<'_>| if v.ty() == "BoidRule" { "flag" } else { "rule.flag" };
            let current = e.value(state.key)?.list("rules")
                .map(|v| (v.old(), rule_flag(v), v.int(rule_flag(v))))
                .filter(|&(_, _, flags)| flags & 1 != 0)
                .collect::<Vec<_>>();
            for (old, field, flags) in current {
                e.int(Key::data(state.owner(), old), field, flags & !1)?;
            }
            let key = add_boid_rule(e, state.key, name)?;
            e.int(key, if matches!(name, "SEPARATE" | "FLOCK") { "flag" } else { "rule.flag" }, 13)?;
            Ok(key)
        })?;
        self.handle(key)
    }
}

fn new_field(e: &mut Edit<'_>, owner: u64) -> Result<Key> {
    let field = e.add(owner, "PartDeflect", 1)?;
    e.int(field, "flag", (1 << 14) | (1 << 15) | (1 << 19))?;
    for (key, value) in [
        ("pdef_sbdamp", 0.1),
        ("pdef_sbift", 0.2),
        ("pdef_sboft", 0.02),
        ("pdef_cfrict", 5.),
        ("f_strength", 1.),
        ("f_damp", 1.),
    ] {
        e.floats(field, key, &[value])?;
    }
    Ok(field)
}

pub(super) fn allocate_field(e: &mut Edit<'_>, ob: Key) -> Result<Key> {
    let field = new_field(e, ob.owner)?;
    e.ptr(ob, "pd", field.old)?;
    Ok(field)
}

pub(super) fn detach(e: &mut Edit<'_>, object: Key, modifier: Key) -> Result<()> {
    let Some(system) = e.value(modifier)?.follow("psys") else {
        return Ok(());
    };
    let system_key = Key::data(object.owner, system.old());
    let was_active = system.int("flag") & 1 != 0;
    let part = system
        .follow("part")
        .map(|p| (Key::id(p.old()), p.int("id.us")));
    let caches: Vec<_> = system
        .list("ptcaches")
        .map(|p| Key::data(object.owner, p.old()))
        .collect();
    if let Some((part, users)) = part {
        e.int(part, "id.us", users.saturating_sub(1).max(0))?;
    }
    let next_active = e
        .value(object)?
        .list("particlesystem")
        .find(|p| p.old() != system_key.old)
        .map(|p| (p.old(), p.int("flag")));
    e.unlink(object, "particlesystem", system_key)?;
    for cache in caches {
        super::particle_cache::remove_frames(e, cache)?;
        e.delete(cache)?;
    }
    e.delete(system_key)?;
    if was_active {
        if let Some((old, flag)) = next_active {
            e.int(Key::data(object.owner, old), "flag", flag | 1)?;
        }
    }
    Ok(())
}
