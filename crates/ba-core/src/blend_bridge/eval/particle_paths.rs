//! Legacy emitter paths are viewport/RNA data, not Cycles hair geometry.
use super::{
    Particle, Simulation, decode_frame, history, influences::Influences, sample_keyed, world,
};
use anyhow::{Result, ensure};
use ba_blend::{
    Value,
    hair::{curve, particle_birth::psys_frand, particle_emitter_children, simple_child_offsets},
    mesh::Mesh,
    scene::Object,
};
use glam::Vec3;
use serde_json::json;

const MAX_PATH_KEYS: usize = 4_000_000;

pub(crate) fn append_children(
    rows: &mut Vec<Particle>,
    ps: Value<'_>,
    part: Value<'_>,
    count: usize,
    frame: f32,
    notices: &mut Vec<String>,
) -> Result<usize> {
    let n = rows.len();
    if n == 0 || count == 0 || part.int("childtype") == 0 {
        return Ok(n);
    }
    if part.int("childtype") != 1 || part.int("phystype") == 2 {
        // Blender's interpolated non-keyed emitters have child records but no instance state.
        if part.int("phystype") == 2 {
            notices.push("keyed emitter child paths are not evaluated".into());
        }
        return Ok(n);
    }
    let total = n.saturating_mul(count);
    ensure!(
        total <= MAX_PATH_KEYS,
        "particle children exceed the evaluation limit"
    );
    let flag = part.int("child_flag");
    let clump = part.float("clumpfac");
    let power = part.float("clumppow");
    let curve = if flag & (1 << 1) != 0 {
        part.follow("clumpcurve").and_then(curve::read)
    } else {
        None
    };
    if part.int("kink") != 0
        || flag & 1 != 0
        || ["rough1", "rough2", "rough_end"]
            .iter()
            .any(|v| part.float(v) != 0.)
    {
        notices.push("emitter child kink, clump noise and roughness are not evaluated".into());
    }
    let scale = part.float("childrad") * Vec3::new(part.float("childflat"), 1., 1.);
    let size = part.float("childsize");
    let random = part.float("childrandsize");
    let seed = ps.int("seed");
    rows.reserve(total);
    for (i, offset) in simple_child_offsets(ps).take(total).enumerate() {
        let mut p = rows[i % n];
        let age = ((frame - p.birth) / (p.death - p.birth).max(1e-8)).clamp(0., 1.);
        let power = if power < 0. {
            1. + power
        } else {
            1. + 9. * power
        };
        let amount = if let Some(curve) = &curve {
            1. - curve.eval(age).clamp(0., 1.)
        } else if clump < 0. {
            -clump * (1. - age).powf(power)
        } else {
            clump * age.powf(power)
        };
        p.position +=
            p.rotation * (scale * Vec3::new(offset[0], offset[1], offset[2])) * (1. - amount);
        p.size *= size * (1. - random * psys_frand(seed, i as u32 + 26));
        rows.push(p);
    }
    Ok(n)
}

pub(crate) fn add_paths(
    data: &mut serde_json::Value,
    system: Value<'_>,
    part: Value<'_>,
    cache: Option<Value<'_>>,
    sim: Option<&Simulation<'_>>,
    rows: &[Particle],
    emitter: (&Object, &Mesh, f32, &std::path::Path),
    notices: &mut Vec<String>,
) -> Result<()> {
    if part.int("ren_as") != 6 || part.int("draw_as") != 10 {
        return Ok(());
    }
    let segments = 1usize << part.int("draw_step").clamp(0, 10);
    let parent_count = rows
        .len()
        .max(usize::try_from(system.int("totpart")).unwrap_or(0));
    ensure!(
        parent_count.saturating_mul(segments + 1) <= MAX_PATH_KEYS,
        "emitter path keys exceed the evaluation limit"
    );
    let states = if let Some(cache) = cache {
        let mut states = vec![Vec::new(); parent_count];
        let mut decoded_count = 0;
        for entry in cache.list("mem_cache").take(100_000) {
            let frame = entry.int("frame") as f32;
            if frame <= 0. {
                continue;
            }
            for (id, p) in decode_frame(system, part, entry, frame)? {
                if let Some(states) = states.get_mut(id) {
                    decoded_count += 1;
                    ensure!(
                        decoded_count <= MAX_PATH_KEYS,
                        "emitter trail history exceeds the evaluation limit"
                    );
                    states.push((frame, p));
                }
            }
        }
        Some(states)
    } else {
        None
    };
    let mut positions = Vec::new();
    let mut offsets = vec![0];
    let mut indices = Vec::new();
    for i in 0..parent_count {
        let state = states
            .as_ref()
            .and_then(|tracks| tracks.get(i))
            .filter(|s| !s.is_empty());
        let Some(row) = state.map(|track| track[0].1).or_else(|| {
            (sim.is_some() && part.int("phystype") == 2)
                .then(|| rows.get(i).copied())
                .flatten()
        }) else {
            continue;
        };
        let (birth, death) = state.map_or((row.birth, row.death), |track| {
            (
                row.birth.max(track[0].0),
                row.death.min(track.last().unwrap().0 + 1.),
            )
        });
        let start = part.float("path_start");
        let end = part.float("path_end");
        let (start, end) = if part.int("draw") & (1 << 5) != 0 {
            (birth.max(start), death.min(end))
        } else {
            (
                birth + (death - birth) * start,
                birth + (death - birth) * end,
            )
        };
        if start >= end {
            continue;
        }
        let offset = positions.len();
        for k in 0..=segments {
            let frame = start + (end - start) * k as f32 / segments as f32;
            let position = if let Some(track) = state {
                Some(cache_sample(track, frame, part.float("timetweak") * 0.04))
            } else {
                sim.and_then(|s| sample_keyed(&s.keyed, i, row, frame, part.int("keyed_loops")))
            };
            if let Some(position) = position {
                positions.push(position.to_array());
            } else {
                break;
            }
        }
        if positions.len() - offset != segments + 1 {
            positions.truncate(offset);
            continue;
        }
        indices.push(i);
        offsets.push(positions.len());
    }
    if !indices.is_empty() && part.int("childtype") != 0 {
        let (object, mesh, frame, dir) = emitter;
        let file = system.file();
        let moving = history::moving(file, object);
        let deform = history::deforming(file, object);
        let sample = (moving || deform)
            .then(|| history::History::new(file, dir).sample(frame, deform))
            .transpose()?;
        let modifier = object
            .modifiers
            .iter()
            .find(|m| {
                file.get(m.old)
                    .is_some_and(|v| v.ptr("psys") == system.old())
            })
            .map_or(0, |m| m.old);
        let cage = sample
            .as_ref()
            .filter(|_| deform)
            .map(|s| {
                s.cage(
                    file,
                    object.old,
                    modifier,
                    part.int("use_modifier_stack") != 0,
                )
            })
            .transpose()?;
        let mesh = cage.as_ref().unwrap_or(mesh);
        let matrix = sample
            .as_ref()
            .map_or_else(|| world(file, object.old), |s| s.world(file, object.old));
        let mapping = Influences::new(part, mesh, notices);
        let sample =
            |face, weights: &[f32; 4], length| mapping.hair(mesh, matrix, face, weights, length);
        let sampler: Option<ba_blend::hair::HairTexSampler<'_>> =
            mapping.has_hair().then_some(&sample);
        if part.int("childtype") == 2 && part.float("parents") > 0. {
            notices.push("emitter child paths use physical rather than virtual parents".into());
        }
        match particle_emitter_children::evaluated(system,part,file,mesh,matrix.to_cols_array_2d(),
            particle_emitter_children::Paths {positions:&positions,offsets:&offsets,ids:&indices,parent_count,max_points:MAX_PATH_KEYS-positions.len()},sampler) {
            Some(children)=>for (id,path) in children {
                indices.push(parent_count+id);
                positions.extend(path);
                offsets.push(positions.len());
            },
            None=>notices.push("emitter child paths exceed the path budget or use unsupported emission topology or child effects".into()),
        }
    }
    data["paths"] = json!(positions);
    data["offsets"] = json!(offsets);
    data["path_indices"] = json!(indices);
    data["parent_count"] = json!(parent_count);
    Ok(())
}

fn cache_sample(track: &[(f32, Particle)], frame: f32, timestep: f32) -> Vec3 {
    if track.len() == 1 {
        return track[0].1.position;
    }
    let hi = track
        .partition_point(|&(time, _)| time < frame)
        .clamp(1, track.len() - 1);
    let (start, a) = track[hi - 1];
    let (end, b) = track[hi];
    let t = (frame - start) / (end - start);
    let dt = (end - start) * timestep;
    let t2 = t * t;
    let t3 = t2 * t;
    a.position * (2. * t3 - 3. * t2 + 1.)
        + a.velocity * (dt * (t3 - 2. * t2 + t))
        + b.position * (-2. * t3 + 3. * t2)
        + b.velocity * (dt * (t3 - t2))
}
