use super::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use crate::blend_bridge::particles::{Alive, Particle, Simulation, from_cache};
use serde_json::{Value, json};

const EMBEDDED_LIMIT: usize = 128 * 1024 * 1024;

#[path = "particle_hair_bake.rs"]
pub(super) mod hair_bake;

const BAKED: i64 = 1;
const OUTDATED: i64 = 2;
const VALID: i64 = 4;
const DISK_OR_EXTERNAL: i64 = (1 << 6) | (1 << 9);
const CHANNEL_SIZES: [usize; 8] = [4, 12, 12, 16, 12, 4, 12, 20];

fn err(error: impl std::fmt::Display) -> ShimError {
    ShimError::unsupported(error.to_string())
}
fn ptr_channel(e: &mut Edit<'_>, key: Key, index: usize, old: u64) -> Result<()> {
    let header = e.file.header();
    let width = header.pointer_size;
    let bytes = match header.endian {
        ba_blend::Endian::Little => old.to_le_bytes(),
        ba_blend::Endian::Big => old.to_be_bytes(),
    };
    let bytes = match header.endian {
        ba_blend::Endian::Little => &bytes[..width],
        ba_blend::Endian::Big => &bytes[8 - width..],
    };
    e.field(key, "data")?[width * index..width * (index + 1)].copy_from_slice(bytes);
    Ok(())
}

pub(super) fn remove_frames(e: &mut Edit<'_>, cache: Key) -> Result<()> {
    let entries: Vec<_> = e
        .value(cache)?
        .list("mem_cache")
        .map(|entry| {
            let channels: Vec<_> = entry
                .field("data")
                .into_iter()
                .flat_map(|list| (0..8).filter_map(move |i| list.at(i)))
                .map(|p| p.ptr(""))
                .filter(|&a| a != 0)
                .collect();
            let extra = entry
                .list("extradata")
                .map(|p| (p.old(), p.ptr("data")))
                .collect::<Vec<_>>();
            (entry.old(), channels, extra)
        })
        .collect();
    for (old, channels, extra) in entries {
        let entry = Key::data(cache.owner, old);
        for chan in channels {
            e.delete(Key::data(cache.owner, chan))?;
        }
        for (item, data) in extra {
            if data != 0 {
                e.delete(Key::data(cache.owner, data))?;
            }
            e.delete(Key::data(cache.owner, item))?;
        }
        e.unlink(cache, "mem_cache", entry)?;
        e.delete(entry)?;
    }
    Ok(())
}

impl NativeEngine {
    pub fn particle_frame_data(
        &self,
        system: Handle,
        frame: Option<f32>,
    ) -> Result<(Value, Vec<String>)> {
        self.particle_frame_data_with_keys(system, frame, false)
    }

    pub fn particle_frame_data_with_keys(
        &self,
        system: Handle,
        frame: Option<f32>,
        include_hair_keys: bool,
    ) -> Result<(Value, Vec<String>)> {
        let ps = self.value(system)?;
        if ps.ty() != "ParticleSystem" {
            return Err(ShimError::invalid("expected particle system"));
        }
        let file = self.document();
        let dir = self
            .doc
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        let object = file
            .object(system.owner())
            .ok_or_else(|| ShimError::missing("particle emitter"))?;
        let part = ps
            .follow("part")
            .ok_or_else(|| ShimError::missing("particle settings"))?;
        let mesh = file.mesh(object.data).map_err(err)?;
        let frame = frame.unwrap_or_else(|| {
            self.active_scene()
                .ok()
                .and_then(|h| self.value(h).ok())
                .map_or(1., |s| s.float("r.subframe") + s.int("r.cfra") as f32)
        });
        if part.int("type") == 2 {
            let modifier = object
                .modifiers
                .iter()
                .filter_map(|m| file.get(m.old))
                .find(|m| m.ptr("psys") == system.old())
                .ok_or_else(|| ShimError::missing("particle system modifier"))?;
            let world = glam::Mat4::from_cols_array_2d(&object.matrix_world);
            let rotation = glam::Mat3::from_mat4(world).to_cols_array_2d();
            let mut warnings = Vec::new();
            let mapping = crate::blend_bridge::particles::influences::Influences::new(
                part,
                &mesh,
                Some(dir),
                &mut warnings,
            );
            let sample = |face, corners, weights: &[f32; 4], length| {
                mapping.hair(&mesh, world, face, corners, weights, length)
            };
            let sampler: Option<ba_blend::hair::HairTexSampler<'_>> =
                mapping.has_hair().then_some(&sample);
            let strands = ba_blend::hair::particle_rna_strands(
                modifier,
                &mesh,
                &rotation,
                ba_blend::hair::HairFrame {
                    frame,
                    world_to_local: world.inverse().to_cols_array_2d(),
                },
                sampler,
            )
            .ok_or_else(|| {
                err(format!(
                    "Object '{}': {}",
                    object.name,
                    if ps.int("flag") & 4 != 0 {
                        "hair dynamics require an embedded cloth bake"
                    } else {
                        "particle hair emission or path settings are not evaluated"
                    }
                ))
            })?;
            let mut positions = strands.positions;
            for point in &mut positions {
                *point = world.transform_point3((*point).into()).to_array();
            }
            let parent_count = usize::try_from(if ps.ptr("particles") != 0 {
                ps.int("totpart")
            } else {
                part.int("totpart")
            })
            .map_err(err)?;
            let mut parents = Vec::with_capacity(parent_count);
            let rest_keys = if include_hair_keys {
                use ba_blend::hair::particle_cloth_rest::{rest_keys, root_transforms};
                let rest = rest_keys(&mesh, ps, part);
                rest.and_then(|keys| {
                    let frames = root_transforms(&mesh, &keys, part.int("from") == 0)?;
                    Some(keys.into_iter().zip(frames).map(|(strand, (axes, origin))| {
                        (strand.particle, (strand.keys, glam::Mat3::from_cols_array_2d(&axes), glam::Vec3::from(origin)))
                    }).collect::<std::collections::HashMap<_, _>>())
                })
            } else {
                None
            };
            let mut indices = Vec::with_capacity(strands.dupli.len());
            for (i, info) in strands.dupli.iter().enumerate() {
                indices.push(info.particle_index);
                if info.particle_index < parent_count {
                    let last = strands.offsets[i + 1] as usize - 1;
                    let mut particle = json!({
                        "location": positions[last], "velocity": [0., 0., 0.], "angular_velocity": [0., 0., 0.],
                        "rotation": [1.,0.,0.,0.], "size": info.size, "alive_state": "DEAD",
                        "birth_time": part.float("sta"), "die_time": part.float("sta") + part.float("lifetime"),
                        "lifetime": part.float("lifetime")
                    });
                    if let Some((keys, axes, origin)) = rest_keys.as_ref().and_then(|keys| keys.get(&info.particle_index)) {
                        particle["hair_keys"] = Value::Array(keys.iter().map(|key| json!({
                            "time": key.time, "weight": key.weight, "co_local": key.co,
                            "co": (*axes * glam::Vec3::from(key.co) + *origin).to_array(),
                        })).collect());
                    }
                    parents.push(particle);
                }
            }
            return Ok((
                json!({"particles": parents, "paths": positions, "offsets": strands.offsets,"path_indices":indices, "parent_count":parent_count}),
                warnings,
            ));
        }
        let mut warnings = Vec::new();
        if let Some(cache) = crate::blend_bridge::particles::cache_storage(ps) {
            match from_cache(ps, part, cache, frame, (&object, dir)) {
                Ok(Some(rows)) => {
                    let mut data = json_frame(&rows);
                    crate::blend_bridge::particles::paths::add_paths(
                        &mut data,
                        ps,
                        part,
                        Some(cache),
                        None,
                        &rows,
                        (&object, &mesh, frame, dir),
                        &mut warnings,
                    )
                    .map_err(err)?;
                    return Ok((
                        data,
                        warnings
                            .into_iter()
                            .map(|w| format!("Object '{}': {w}", object.name))
                            .collect(),
                    ));
                }
                Ok(None) => {}
                Err(error) => warnings.push(format!("particle cache playback unavailable ({error:#}); evaluating live")),
            }
        }
        let mut sim = Simulation::new(file, dir, &object, ps, &mesh).map_err(err)?;
        let rows = sim.advance(frame).map_err(err)?;
        let mut data = json_frame(rows);
        let mut path_warnings = Vec::new();
        if part.int("phystype") == 2 && part.int("ren_as") == 6 {
            let rows = sim.rows();
            crate::blend_bridge::particles::paths::add_paths(
                &mut data,
                ps,
                part,
                None,
                Some(&sim),
                rows,
                (&object, &mesh, frame, dir),
                &mut path_warnings,
            )
            .map_err(err)?;
        }
        let warnings = warnings
            .into_iter()
            .chain(sim.notices)
            .chain(path_warnings)
            .map(|w| format!("Object '{}': {w}", object.name))
            .collect();
        Ok((data, warnings))
    }

    pub fn bake_particle_system(
        &mut self,
        system: Handle,
        range: Option<[i64; 3]>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<(usize, Vec<String>)> {
        self.write_particle_cache(system, range, true, cancelled)
    }

    pub fn calculate_particle_system(&mut self, system: Handle) -> Result<(usize, Vec<String>)> {
        self.write_particle_cache(system, None, false, || false)
    }

    fn write_particle_cache(
        &mut self,
        system: Handle,
        range: Option<[i64; 3]>,
        baked: bool,
        mut cancelled: impl FnMut() -> bool,
    ) -> Result<(usize, Vec<String>)> {
        self.writable(system)?;
        let ps = self.value(system)?;
        if ps.ty() != "ParticleSystem" {
            return Err(ShimError::invalid("expected particle system"));
        }
        let owner = system.owner();
        let file = self.document();
        let object = file
            .object(owner)
            .ok_or_else(|| ShimError::missing("particle emitter"))?;
        let item = ps
            .follow("part")
            .ok_or_else(|| ShimError::missing("particle settings"))?;
        let pc = ps
            .follow("pointcache")
            .ok_or_else(|| ShimError::missing("particle point cache"))?;
        if pc.int("flag") & DISK_OR_EXTERNAL != 0 {
            return Err(err(
                "external particle point caches cannot be overwritten by an embedded bake",
            ));
        }
        if item.int("type") == 2 && ps.int("flag") & 4 == 0 {
            return Err(err("static hair has no simulation cache"));
        }
        let [start, end, step] = range.unwrap_or_else(|| {
            [
                pc.int("startframe"),
                pc.int("endframe"),
                pc.int("step").max(1),
            ]
        });
        if !(1..=1_048_574).contains(&start)
            || !(start..=1_048_574).contains(&end)
            || !(1..=20).contains(&step)
        {
            return Err(ShimError::range("particle bake frame range is invalid"));
        }
        if !baked && pc.int("flag") & BAKED != 0 {
            return Ok((0, Vec::new()));
        }
        let last = if baked {
            end
        } else {
            i64::from(self.frame()).clamp(start, end)
        };
        let frame_count = ((last - start) / step) as usize + 1;
        let dir = self
            .doc
            .path
            .parent()
            .unwrap_or_else(|| std::path::Path::new("."));
        if item.int("type") == 2 {
            if frame_count > 10_000 {
                return Err(ShimError::range(
                    "cloth hair bake exceeds embedded cache budget",
                ));
            }
            let mesh = file.mesh(object.data).map_err(err)?;
            let cloth = crate::blend_bridge::particles::hair_dynamics::bake(
                file,
                dir,
                &object,
                ps,
                item,
                &mesh,
                [start, last, step],
                EMBEDDED_LIMIT,
                &mut cancelled,
            )
            .map_err(err)?;
            let cache = Key::data(owner, pc.old());
            let cfg = pc.int("flag");
            let clmd = ps.ptr("clmd");
            self.edit(|e| {
                hair_bake::store(
                    e,
                    system.key,
                    cache,
                    clmd,
                    cfg,
                    [start, end, last, step],
                    baked,
                    &cloth,
                )
            })?;
            return Ok((
                frame_count,
                cloth
                    .notices
                    .into_iter()
                    .map(|w| format!("Object '{}': {w}", object.name))
                    .collect(),
            ));
        }
        let particle_count = ba_blend::hair::particle_birth::distribution_count(item)
            .ok_or_else(|| ShimError::range("particle bake count exceeds embedded cache budget"))?;
        let boids = item.follow("boids").filter(|_| item.int("phystype") == 3);
        let boid_state = boids
            .and_then(|b| b.list("states").next())
            .map_or(0, |s| s.int("id") as i16);
        let channel_count = if boids.is_some() { 8 } else { 7 };
        let sizes = &CHANNEL_SIZES[..channel_count];
        if frame_count
            .saturating_mul(particle_count.max(1))
            .saturating_mul(sizes.iter().sum())
            > EMBEDDED_LIMIT
            || frame_count > 10_000
        {
            return Err(ShimError::range(
                "particle bake exceeds embedded cache budget",
            ));
        }
        let cache = Key::data(owner, pc.old());
        let mesh = file.mesh(object.data).map_err(err)?;
        let endian = file.header().endian;
        let mut sim = Simulation::new(file, dir, &object, ps, &mesh).map_err(err)?;
        let mut frames = Vec::with_capacity(frame_count);
        for frame in (start..=last).step_by(step as usize) {
            if cancelled() {
                return Err(ShimError::invalid("particle bake cancelled"));
            }
            let particles = sim.advance(frame as f32).map_err(err)?;
            let mut channels = sizes
                .iter()
                .map(|&size| Vec::with_capacity(particles.len() * size))
                .collect::<Vec<_>>();
            for (i, p) in particles.iter().enumerate() {
                let push = |out: &mut Vec<u8>, bits: u32| {
                    out.extend(match endian {
                        ba_blend::Endian::Little => bits.to_le_bytes(),
                        ba_blend::Endian::Big => bits.to_be_bytes(),
                    })
                };
                push(&mut channels[0], i as u32);
                let q = p.rotation;
                let data: [&[f32]; 6] = [
                    p.position.as_ref(),
                    p.velocity.as_ref(),
                    &[q.w, q.x, q.y, q.z],
                    p.angular.as_ref(),
                    &[p.size],
                    &[p.birth, p.death, self_lifetime(p)],
                ];
                for (channel, data) in data.into_iter().enumerate() {
                    for v in data {
                        push(&mut channels[channel + 1], v.to_bits());
                    }
                }
                if boids.is_some() {
                    let out = &mut channels[7];
                    push(out, p.boid_health.to_bits());
                    for value in p.boid_acceleration.to_array() {
                        push(out, value.to_bits());
                    }
                    out.extend(match endian {
                        ba_blend::Endian::Little => boid_state.to_le_bytes(),
                        ba_blend::Endian::Big => boid_state.to_be_bytes(),
                    });
                    out.extend(match endian {
                        ba_blend::Endian::Little => p.boid_mode.to_le_bytes(),
                        ba_blend::Endian::Big => p.boid_mode.to_be_bytes(),
                    });
                }
            }
            frames.push((frame, particles.len(), channels));
        }
        let notices = sim
            .notices
            .into_iter()
            .map(|note| format!("Object '{}': {note}", object.name))
            .collect();
        let cfg = pc.int("flag");
        self.edit(|e| {
            remove_frames(e, cache)?;
            for (frame, count, channels) in frames {
                let mem = e.add(owner, "PTCacheMem", 1)?;
                e.int(mem, "frame", frame)?;
                e.int(mem, "totpoint", count as i64)?;
                e.int(mem, "data_types", (1 << channel_count) - 1)?;
                for (index, channel) in channels.into_iter().enumerate() {
                    if channel.is_empty() {
                        continue;
                    }
                    let data = if index == 7 {
                        let data = e.add(owner, "BoidData", count)?;
                        let dest = e.bytes_mut(data)?;
                        if dest.len() != channel.len() {
                            return Err(err("unexpected BoidData layout"));
                        }
                        dest.copy_from_slice(&channel);
                        data
                    } else {
                        e.raw(owner, &channel)?
                    };
                    ptr_channel(e, mem, index, data.old)?;
                }
                e.push(cache, "mem_cache", mem)?;
            }
            for (field, val) in [
                ("startframe", start),
                ("endframe", end),
                ("step", step),
                ("simframe", last),
                ("last_exact", last),
                ("last_valid", last),
                (
                    "flag",
                    (cfg & !(OUTDATED | BAKED)) | if baked { BAKED | VALID } else { VALID },
                ),
            ] {
                e.int(cache, field, val)?;
            }
            Ok(())
        })?;
        Ok((frame_count, notices))
    }

    pub fn free_particle_bake(&mut self, system: Handle) -> Result<bool> {
        self.writable(system)?;
        let pc = self
            .value(system)?
            .follow("pointcache")
            .ok_or_else(|| ShimError::missing("particle point cache"))?;
        let flag = pc.int("flag");
        if flag & DISK_OR_EXTERNAL != 0 {
            return Err(err("external particle caches require bake.clear"));
        }
        if flag & BAKED == 0 && pc.ptr("mem_cache.first") == 0 {
            return Ok(false);
        }
        let cache = Key::data(system.owner(), pc.old());
        self.edit(|e| {
            remove_frames(e, cache)?;
            e.int(cache, "flag", (flag & !(BAKED | VALID)) | OUTDATED)?;
            e.int(cache, "simframe", 0)?;
            e.int(cache, "last_exact", 0)?;
            e.int(cache, "last_valid", 0)
        })?;
        Ok(true)
    }
}

#[cfg(test)]
#[path = "particle_tests.rs"]
mod tests;

fn self_lifetime(p: &Particle) -> f32 {
    (p.death - p.birth).max(0.)
}
fn json_frame(data: &[Particle]) -> Value {
    let particles = data.iter().map(|p| {
        let q = p.rotation;
        json!({ "location": p.position.to_array(), "velocity": p.velocity.to_array(), "rotation": [q.w,q.x,q.y,q.z], "angular_velocity": p.angular.to_array(), "birth_time": p.birth, "die_time": p.death, "lifetime": self_lifetime(p), "size": p.size, "alive_state": p.alive.name(), "is_exist": true, "is_visible": p.alive == Alive::Alive })
    }).collect::<Vec<_>>();
    json!({"particles":particles})
}
