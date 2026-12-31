use super::{Edit, Handle, Key, NativeEngine, Result, ShimError, point_cache_disk::{self, DiskOutput}};
use crate::blend_bridge::particles::{Alive, Particle, Simulation, emitter_mesh, from_cache, from_cache_indexed};
use ba_blend::hair::particle_birth::{distribution_count, psys_frand, roots};
use serde_json::{Value, json};

const EMBEDDED_LIMIT: usize = 128 * 1024 * 1024;

#[path = "particle_hair_bake.rs"]
pub(super) mod hair_bake;

const BAKED: i64 = 1;
const OUTDATED: i64 = 2;
const VALID: i64 = 4;
const CHANNEL_SIZES: [usize; 8] = [4, 12, 12, 16, 12, 4, 12, 20];

pub enum ParticleRnaFrame {
    Rows(Value),
    Hair { parents: Vec<u8>, keys: Vec<u8> },
}

fn err(error: impl std::fmt::Display) -> ShimError {
    ShimError::unsupported(error.to_string())
}
pub(super) fn ptr_channel(e: &mut Edit<'_>, key: Key, index: usize, old: u64) -> Result<()> {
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
        let (frame, warnings) = self.particle_data(system, frame, false)?;
        let ParticleRnaFrame::Rows(frame) = frame else { unreachable!("frame data does not include RNA hair keys") };
        Ok((frame, warnings))
    }

    /// Packed rows for live emitters. The VM can read individual elements without
    /// constructing per-particle objects for everything else in the system.
    pub fn particle_rna_live_buffer(&self, system: Handle) -> Result<Option<(Vec<u8>, Vec<String>)>> {
        let ps = self.value(system)?;
        let Some(part) = ps.follow("part") else { return Ok(None); };
        if part.int("type") != 0 || part.int("phystype") == 2 || part.ptr("adt") != 0 {
            return Ok(None);
        }
        let scene = self.value(self.active_scene()?)?;
        let frame = scene.int("r.cfra") as f32 + scene.float("r.subframe");
        let dir = self.doc.path.parent().unwrap_or_else(|| std::path::Path::new("."));
        if let Some(cache) = crate::blend_bridge::particles::cache_storage(ps) {
            let file = self.document();
            let object = file.object(system.owner()).ok_or_else(|| ShimError::missing("particle emitter"))?;
            match from_cache_indexed(ps, part, cache, frame, (&object, dir)) {
                Ok(Some(cached)) => {
                    let mesh = file.mesh(object.data).map_err(err)?;
                    let rows = with_cached_emission(file, dir, &object, ps, &mesh, frame, cached);
                    let bytes = crate::blend_bridge::particles::playback::pack_rows(
                        &rows, &[], ps.int("seed"), part.int("disp") as f32 / 100.,
                    );
                    return Ok(Some((bytes, Vec::new())));
                }
                // The general RNA path reports missing authoritative caches.
                Err(_) => return Ok(None),
                // A saved, unbaked cache only owns the samples it contains.
                Ok(None) => {}
            }
        }
        let dir = dir.to_owned();
        let revision = self.authored_rev();
        let (rows, notes) = self.doc.eval_cache.particle_playback()
            .frame(revision, || self.document_arc(), dir, system.owner(), system.old(), frame)
            .map_err(err)?;
        let name = self.document().get(system.owner()).map_or("", |object| object.id_name());
        Ok(Some((rows, notes.into_iter().map(|note| format!("Object '{name}': {note}")).collect())))
    }

    /// The frame as `ParticleSystem.particles` shows it: every particle of the system, with
    /// the previous state and the display flags, and the rest keys of hair.
    pub fn particle_rna_data(
        &self,
        system: Handle,
        frame: Option<f32>,
    ) -> Result<(ParticleRnaFrame, Vec<String>)> {
        self.particle_data(system, frame, true)
    }

    /// `uv_on_emitter` or, with `color`, `mcol_on_emitter` for every particle: the corner
    /// layer over the emitter face each was born on.
    pub fn particle_emitter_values(
        &self,
        system: Handle,
        color: bool,
        layer: Option<usize>,
    ) -> Result<Vec<[f32; 3]>> {
        let ps = self.value(system)?;
        let part = ps
            .follow("part")
            .ok_or_else(|| ShimError::missing("particle settings"))?;
        let file = self.document();
        let object = file
            .object(system.owner())
            .ok_or_else(|| ShimError::missing("particle emitter"))?;
        let cage = file.mesh(object.data).map_err(err)?;
        let evaluated = object
            .modifiers
            .iter()
            .position(|m| m.kind == "PARTICLE_SYSTEM" && file.get(m.old).is_some_and(|v| v.ptr("psys") == system.old()))
            .and_then(|i| emitter_mesh(file, &object, part, &cage, i, &mut Vec::new()));
        let mesh = evaluated.as_ref().unwrap_or(&cage);
        let count = distribution_count(part)
            .ok_or_else(|| ShimError::value("particle count exceeds the evaluation limit"))?;
        let roots = roots(mesh, ps, part, count)
            .ok_or_else(|| ShimError::value("particle emission distribution is not evaluated"))?;
        let corners: Vec<[f32; 3]> = if color {
            let attribute = mesh
                .colors
                .get(layer.unwrap_or(0))
                .ok_or_else(|| ShimError::value("Mesh has no VCol data"))?;
            // Blender interpolates the legacy byte colors.
            let byte = |v: f32| (ba_blend::mesh::linear_to_srgb(v.clamp(0., 1.)) * 255.).round();
            (0..mesh.corner_verts.len())
                .map(|corner| {
                    let i = match attribute.domain {
                        ba_blend::mesh::MeshDomain::Point => mesh.corner_verts[corner] as usize,
                        _ => corner,
                    };
                    attribute.values.get(i).map_or([0.; 3], |c| [byte(c[0]), byte(c[1]), byte(c[2])])
                })
                .collect()
        } else {
            let uvs = match layer {
                Some(n) => mesh.uv_maps.get(n).map(|m| &m.values[..]),
                None => (!mesh.uvs.is_empty()).then_some(&mesh.uvs[..]),
            }
            .ok_or_else(|| ShimError::value("Mesh has no UV data"))?;
            uvs.iter().map(|&[u, v]| [u, v, 0.]).collect()
        };
        let faces = matches!(part.int("from"), 1 | 2);
        let mut values = vec![[0.; 3]; count];
        for root in roots.iter().filter(|_| faces) {
            let mut sum = [0.; 3];
            for (&corner, &weight) in root.corners.iter().zip(&root.weights) {
                if let Some(value) = corners.get(corner as usize) {
                    for (s, v) in sum.iter_mut().zip(value) {
                        *s += v * weight;
                    }
                }
            }
            if color {
                sum = sum.map(|v: f32| v.trunc() / 255.);
            }
            if let Some(slot) = values.get_mut(root.birth_index) {
                *slot = sum;
            }
        }
        Ok(values)
    }

    fn particle_data(
        &self,
        system: Handle,
        frame: Option<f32>,
        rna: bool,
    ) -> Result<(ParticleRnaFrame, Vec<String>)> {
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
        let frame = frame.unwrap_or_else(|| {
            self.active_scene()
                .ok()
                .and_then(|h| self.value(h).ok())
                .map_or(1., |s| s.float("r.subframe") + s.int("r.cfra") as f32)
        });
        if (4..=12).contains(&part.int("type")) {
            let end=self.value(self.active_scene()?)?.int("r.efra") as f32;
            let particles=self.fluid_display_particles(system,frame.floor() as i32,object.scale)?
                .into_iter().map(|p| {
                    let mut row=json!({"location":p.position,"velocity":p.velocity,"rotation":[1.,0.,0.,0.],
                        "angular_velocity":[0.,0.,0.],"birth_time":1.,"die_time":end+1.,"lifetime":end,
                        "size":p.size,"alive_state":"ALIVE","is_exist":true,"is_visible":true});
                    if rna {
                        row["prev_location"]=json!([0.,0.,0.]);
                        row["prev_velocity"]=json!([0.,0.,0.]);
                        row["prev_angular_velocity"]=json!([0.,0.,0.]);
                        row["prev_rotation"]=json!([0.,0.,0.,0.]);
                        row["particle_keys"]=json!([]);
                    }
                    row
                }).collect::<Vec<_>>();
            return Ok((ParticleRnaFrame::Rows(json!({"particles":particles})),Vec::new()));
        }
        let mesh = file.mesh(object.data).map_err(err)?;
        if part.int("type") == 2 {
            let (index, modifier) = object.modifiers.iter().enumerate()
                .filter_map(|(i,m)| ps.local_get(m.old).map(|value|(i,value)))
                .find(|(_,m)| m.ptr("psys") == system.old())
                .ok_or_else(|| ShimError::missing("particle system modifier"))?;
            let mesh=if index!=0 || file.get(object.data).is_some_and(|v|v.ptr("key")!=0) {
                crate::blend_bridge::hair_edit_emitter(file,mesh,object.old,modifier.old(),part.int("use_modifier_stack")!=0,Some(frame),dir)
                    .map_err(err)?
            } else {mesh};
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
            let revision = self.doc.local_edits.is_none().then_some(self.doc.plan_rev);
            let positions = self.doc.eval_cache.hair_positions(
                file, dir, &object, ps, part, &mesh, frame, &mut warnings, revision,
            ).map_err(err)?;
            let hair_frame = ba_blend::hair::HairFrame {
                frame,
                world_to_local: world.inverse().to_cols_array_2d(),
                positions: positions.as_deref(),
            };
            let strands = ba_blend::hair::particle_rna_strands(
                modifier,
                &mesh,
                &rotation,
                hair_frame,
                sampler,
            )
            .ok_or_else(|| {
                err(format!(
                    "Object '{}': {}",
                    object.name,
                    if ps.int("flag") & 4 != 0 {
                        "hair cloth topology or cache could not be evaluated"
                    } else {
                        "particle hair emission or path settings are not evaluated"
                    }
                ))
            })?;
            let parent_count = usize::try_from(if ps.ptr("particles") != 0 || ps.int("flag") & (1<<11) != 0 {
                ps.int("totpart")
            } else {
                part.int("totpart")
            })
            .map_err(err)?;
            if rna {
                let packed = pack_hair_rna(ps, part, &mesh, &strands, hair_frame, world, parent_count);
                return Ok((packed, warnings));
            }
            let mut positions = strands.positions;
            for point in &mut positions {
                *point = world.transform_point3((*point).into()).to_array();
            }
            let birth = part.float("sta");
            let lifetime = part.float("lifetime");
            let mut parents = Vec::with_capacity(parent_count);
            let mut indices = Vec::with_capacity(strands.dupli.len());
            for (i, info) in strands.dupli.iter().enumerate() {
                indices.push(info.particle_index);
                if info.particle_index < parent_count {
                    let last = strands.offsets[i + 1] as usize - 1;
                    parents.push(json!({
                        "location": positions[last], "velocity": [0., 0., 0.], "angular_velocity": [0., 0., 0.],
                        "rotation": [1.,0.,0.,0.], "size": info.size, "alive_state": "DEAD",
                        "birth_time": birth, "die_time": birth + lifetime, "lifetime": lifetime,
                    }));
                }
            }
            return Ok((
                ParticleRnaFrame::Rows(json!({"particles": parents, "paths": positions, "offsets": strands.offsets,
                    "path_indices":indices, "parent_count":parent_count})),
                warnings,
            ));
        }
        let mut warnings = Vec::new();
        if let Some(cache) = crate::blend_bridge::particles::cache_storage(ps) {
            match from_cache(ps, part, cache, frame, (&object, dir)) {
                Ok(Some(rows)) => {
                    let mut data = if rna {
                        rna_cached_frame(file, dir, &object, ps, part, &mesh, cache, frame)
                            .unwrap_or_else(|| rna_frame(part, ps.int("seed"), &rows, &[]))
                    } else {
                        json_frame(&rows)
                    };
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
                        ParticleRnaFrame::Rows(data),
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
        // `prev_*` is the state the last substep started from.
        let previous = match sim.substep_before(frame) {
            Some(before) if rna => sim.advance(before).map_err(err)?.to_vec(),
            _ => Vec::new(),
        };
        let rows = sim.advance(frame).map_err(err)?;
        let mut data = if rna {
            rna_frame(part, ps.int("seed"), rows, &previous)
        } else {
            json_frame(rows)
        };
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
        if rna && part.int("phystype") == 2
            && let Some(rows) = data["particles"].as_array_mut()
        {
            // Keyed tracks drive paths and instances, not Particle.state.
            sim.visit_keyed_emission(frame, |i, source| {
                rows[i]["location"] = json!(source.position.to_array());
                rows[i]["velocity"] = json!(source.velocity.to_array());
            }).map_err(err)?;
        }
        let warnings = warnings
            .into_iter()
            .chain(sim.notices)
            .chain(path_warnings)
            .map(|w| format!("Object '{}': {w}", object.name))
            .collect();
        Ok((ParticleRnaFrame::Rows(data), warnings))
    }

    pub fn bake_particle_system(
        &mut self,
        system: Handle,
        range: Option<[i64; 3]>,
        cancelled: impl FnMut() -> bool,
    ) -> Result<(usize, Vec<String>)> {
        self.write_particle_cache(system, range, true, cancelled, None)
    }

    pub fn calculate_particle_system(&mut self, system: Handle, cancelled: impl FnMut() -> bool) -> Result<(usize, Vec<String>)> {
        self.write_particle_cache(system, None, false, cancelled, None)
    }

    pub(super) fn write_particle_cache(
        &mut self,
        system: Handle,
        range: Option<[i64; 3]>,
        baked: bool,
        mut cancelled: impl FnMut() -> bool,
        mut write: Option<&mut DiskOutput<'_>>,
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
        let cfg = pc.int("flag");
        if cfg & (1 << 9) != 0 { return Ok((0, Vec::new())); }
        let disk = if cfg & (1 << 6) != 0 {
            if write.is_none() { return Err(err("particle disk bake requires an output context")); }
            Some(self.disk_point_cache(self.handle(Key::data(owner, pc.old()))?)?)
        } else { None };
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
            let clmd = ps.ptr("clmd");
            let frame_count = cloth.frames.len();
            let Some(&(last, _)) = cloth.frames.last() else { return Ok((0, Vec::new())); };
            if let (Some(disk), Some(write)) = (&disk, write.as_deref_mut()) {
                let mut buffer = Vec::new();
                for (frame, points) in &cloth.frames {
                    let channels = [0, 1, 2].map(|i| points.iter().flat_map(|p|
                        p[i].to_array().into_iter().flat_map(f32::to_le_bytes)).collect::<Vec<_>>());
                    point_cache_disk::frame(&mut buffer, 2, points.len(), 0x16, channels.iter().map(Vec::as_slice));
                    write(&disk.path(*frame), &buffer)?;
                }
            }
            self.edit(|e| {
                hair_bake::store(
                    e,
                    system.key,
                    cache,
                    clmd,
                    cfg,
                    [start, end, last, step],
                    baked,
                    disk.as_ref().map(|disk| disk.index),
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
        if disk.is_none() && (frame_count
            .saturating_mul(particle_count.max(1))
            .saturating_mul(sizes.iter().sum())
            > EMBEDDED_LIMIT
            || frame_count > 10_000)
        {
            return Err(ShimError::range(
                "particle bake exceeds embedded cache budget",
            ));
        }
        let cache = Key::data(owner, pc.old());
        let mesh = file.mesh(object.data).map_err(err)?;
        let endian = if disk.is_some() { ba_blend::Endian::Little } else { file.header().endian };
        let mut sim = Simulation::new(file, dir, &object, ps, &mesh).map_err(err)?;
        let mut frames = if disk.is_some() { Vec::new() } else { Vec::with_capacity(frame_count) };
        let mut flushed = None;
        let mut buffer = Vec::new();
        let mut written = 0;
        for frame in start..=last {
            if cancelled() { break; }
            let particles = sim.advance(frame as f32).map_err(err)?;
            if frame != last && (frame - start) % step != 0 { continue; }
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
            if let (Some(disk), Some(write)) = (&disk, write.as_deref_mut()) {
                if written == 0 && baked {
                    point_cache_disk::frame(&mut buffer, 1, particles.len(), 1 << 6, [channels[6].as_slice()]);
                    write(&disk.path(0), &buffer)?;
                }
                point_cache_disk::frame(&mut buffer, 1, particles.len(), (1 << channel_count) - 1,
                    channels.iter().map(Vec::as_slice));
                write(&disk.path(frame), &buffer)?;
                flushed = Some((frame, particles.len()));
                written += 1;
            } else {
                frames.push((frame, particles.len(), channels));
            }
        }
        let notices = sim
            .notices
            .into_iter()
            .map(|note| format!("Object '{}': {note}", object.name))
            .collect();
        if let (Some(disk), Some((last,count))) = (disk, flushed) {
            self.point_cache_stamp_disk(cache, cfg, baked, disk.index, last as i32, count)?;
            return Ok((written, notices));
        }
        let Some(&(last, _, _)) = frames.last() else { return Ok((0, notices)); };
        let frame_count = frames.len();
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
        let cache = self.handle(Key::data(system.owner(), pc.old()))?;
        self.point_cache_free(cache)
    }
}

#[cfg(test)]
#[path = "particle_tests.rs"]
mod tests;

fn self_lifetime(p: &Particle) -> f32 {
    (p.death - p.birth).max(0.)
}
/// A cache holds only the particles born by its frame (and a few before their birth); the
/// rest of the system is as emission left it.
#[allow(clippy::too_many_arguments)]
fn rna_cached_frame(
    file: &ba_blend::Blend<'_>,
    dir: &std::path::Path,
    object: &ba_blend::scene::Object,
    system: ba_blend::Value<'_>,
    part: ba_blend::Value<'_>,
    mesh: &ba_blend::mesh::Mesh,
    cache: ba_blend::Value<'_>,
    frame: f32,
) -> Option<Value> {
    let cached = from_cache_indexed(system, part, cache, frame, (object, dir)).ok().flatten()?;
    let rows = with_cached_emission(file, dir, object, system, mesh, frame, cached);
    Some(rna_frame(part, system.int("seed"), &rows, &[]))
}

fn with_cached_emission(
    file: &ba_blend::Blend<'_>,
    dir: &std::path::Path,
    object: &ba_blend::scene::Object,
    system: ba_blend::Value<'_>,
    mesh: &ba_blend::mesh::Mesh,
    frame: f32,
    cached: Vec<(usize, Particle)>,
) -> Vec<Particle> {
    let Ok(simulation) = Simulation::new(file, dir, object, system, mesh) else {
        return cached.into_iter().map(|(_, particle)| particle).collect();
    };
    let mut rows = simulation.into_rows();
    let mut cached = cached.into_iter().peekable();
    for row in &mut rows {
        let index = row.index as usize;
        while cached.next_if(|(i, _)| *i < index).is_some() {}
        if let Some((_, value)) = cached.next_if(|(i, _)| *i == index) {
            *row = value;
        } else {
            row.alive = if frame < row.birth {
                Alive::Unborn
            } else if frame >= row.death {
                Alive::Dead
            } else {
                Alive::Alive
            };
        }
    }
    rows
}

fn pack_hair_rna(
    ps: ba_blend::Value<'_>,
    part: ba_blend::Value<'_>,
    mesh: &ba_blend::mesh::Mesh,
    strands: &ba_blend::hair::StrandSet,
    frame: ba_blend::hair::HairFrame<'_>,
    world: glam::Mat4,
    parent_count: usize,
) -> ParticleRnaFrame {
    use ba_blend::hair::particle_cloth_rest::{rest_keys, root_transforms};
    use glam::{Mat4, Vec3};

    let global = ps.int("flag") & 2 != 0;
    let inverse = if global { world.inverse() } else { Mat4::IDENTITY };
    let mut rest = rest_keys(mesh, ps, part).and_then(|rest| {
        let frames = if global { Vec::new() } else { root_transforms(mesh, &rest, part.int("from")==0)? };
        let coords = ba_blend::hair::cloth_key_coordinates(ps, frame, &rest);
        let mut by_parent = vec![None; parent_count];
        let mut count = 0;
        for (i, strand) in rest.iter().enumerate() {
            if let Some(parent) = by_parent.get_mut(strand.particle) {
                *parent = Some((i, count));
                count += strand.keys.len();
            }
        }
        Some((rest, frames, coords, by_parent, count))
    });
    // Hair paths are rebuilt from the keys, but RNA reads ParticleData::state.
    // The fixed-stride array can supply those rows directly, in strand order.
    let states = ps.array("particles");
    let state_position = states.clone().next().and_then(|row| {
        row.field("state.co")?;
        row.path_layout("state.co").filter(|&(_, size, pointer)| size == 12 && !pointer)
            .map(|(offset, _, _)| offset)
    });
    let birth = part.float("sta");
    let lifetime = part.float("lifetime");
    let seed = ps.int("seed");
    let fraction = part.int("disp") as f32 / 100.;
    // The RNA host passes both buffers to JS as Float32Array columns. Count
    // halves stay exact even for files containing very long authored strands.
    let mut parents = Vec::with_capacity(12 + 28 * parent_count.min(strands.dupli.len()));
    let mut keys = Vec::with_capacity(rest.as_ref().map_or(0, |r| r.4 * 32));
    parents.extend_from_slice(bytemuck::cast_slice(&[birth, birth + lifetime, lifetime]));
    for (i, info) in strands.dupli.iter().enumerate() {
        let index = info.particle_index;
        if index >= parent_count { continue; }
        let [x, y, z] = states.clone().nth(index).map_or_else(|| {
            let last = strands.offsets[i + 1] as usize - 1;
            world.transform_point3(strands.positions[last].into()).to_array()
        }, |row| state_position.map_or_else(|| row.floats::<3>("state.co"),
            |offset| std::array::from_fn(|i| f32::from_bits(row.u32_at(offset + i * 4)))));
        let visible = if psys_frand(seed, index as u32) <= fraction { 1. } else { 0. };
        let key_count = if let Some((rest, frames, coords, by_parent, _)) = &mut rest
            && let Some((i, offset)) = by_parent[index].take()
        {
            let matrix = if global { inverse } else {
                let (axes, origin) = frames[i];
                Mat4::from_cols(Vec3::from(axes[0]).extend(0.), Vec3::from(axes[1]).extend(0.),
                    Vec3::from(axes[2]).extend(0.), Vec3::from(origin).extend(1.))
            };
            let coords = coords.as_deref().unwrap_or_default();
            for (j, key) in rest[i].keys.iter().enumerate() {
                let [x, y, z] = coords.get(offset + j).copied()
                    .unwrap_or_else(|| matrix.transform_point3(Vec3::from(key.co)).to_array());
                let [a, b, c] = key.co;
                keys.extend_from_slice(bytemuck::cast_slice(&[x, y, z, a, b, c, key.time, key.weight]));
            }
            let n = rest[i].keys.len();
            [(n & 65535) as f32, (n >> 16) as f32]
        } else {
            [-1., 0.]
        };
        parents.extend_from_slice(bytemuck::cast_slice(&[x, y, z, info.size, visible, key_count[0], key_count[1]]));
    }
    ParticleRnaFrame::Hair { parents, keys }
}

/// The members a particle has beside its simulated state.
fn rna_state(
    particle: &mut Value,
    part: ba_blend::Value<'_>,
    seed: i64,
    index: usize,
    previous: Option<&Particle>,
) {
    let shown = psys_frand(seed, index as u32) <= part.int("disp") as f32 / 100.;
    particle["is_exist"] = Value::Bool(true);
    particle["is_visible"] = Value::Bool(shown);
    let (location, velocity, angular, rotation) = previous.map_or(([0.; 3], [0.; 3], [0.; 3], [0.; 4]), |p| {
        let q = p.rotation;
        (p.position.to_array(), p.velocity.to_array(), p.angular.to_array(), [q.w, q.x, q.y, q.z])
    });
    particle["prev_location"] = json!(location);
    particle["prev_velocity"] = json!(velocity);
    particle["prev_angular_velocity"] = json!(angular);
    particle["prev_rotation"] = json!(rotation);
    particle["particle_keys"] = json!([]);
}

fn rna_frame(part: ba_blend::Value<'_>, seed: i64, rows: &[Particle], previous: &[Particle]) -> Value {
    let mut data = json_frame(rows);
    if let Some(particles) = data["particles"].as_array_mut() {
        for (i, (particle, row)) in particles.iter_mut().zip(rows).enumerate() {
            rna_state(particle, part, seed, row.index as usize, previous.get(i));
        }
    }
    data
}

fn json_frame(data: &[Particle]) -> Value {
    let particles = data.iter().map(|p| {
        let q = p.rotation;
        json!({ "location": p.position.to_array(), "velocity": p.velocity.to_array(), "rotation": [q.w,q.x,q.y,q.z], "angular_velocity": p.angular.to_array(), "birth_time": p.birth, "die_time": p.death, "lifetime": self_lifetime(p), "size": p.size, "alive_state": p.alive.name(), "is_exist": true, "is_visible": p.alive == Alive::Alive })
    }).collect::<Vec<_>>();
    json!({"particles":particles})
}
