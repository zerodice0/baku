//! Legacy emitter trajectories shared by RNA and native Cycles curves.
use super::{
    Particle, Simulation, cache_read::{sample_history, visit_history}, history,
    influences::Influences, sample_keyed, world,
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
    let mut stored=ps.array("child").take(ps.int("totchild").max(0) as usize);
    for (i, offset) in simple_child_offsets(ps).take(total).enumerate() {
        let (parent,offset)=stored.next().filter(|c|c.ty()=="ChildParticle")
            .map_or((i%n,offset),|c|(c.int("parent") as usize,c.floats::<4>("fuv")));
        let mut p = rows[parent.min(n-1)];
        if parent>=n{p.size=f32::NAN;}
        p.index=(n+i) as u32;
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
    let paths = paths(system, part, cache, sim, rows, emitter, segments, None, false, notices)?;
    data["paths"] = json!(paths.positions);
    data["offsets"] = json!(paths.offsets);
    data["path_indices"] = json!(paths.indices);
    data["parent_count"] = json!(paths.parent_count);
    Ok(())
}

struct Paths {
    positions: Vec<[f32; 3]>,
    offsets: Vec<usize>,
    indices: Vec<usize>,
    parent_count: usize,
    emission: Vec<(usize, [f32; 4])>,
    corners: Vec<[u32; 4]>,
}

fn paths(
    system: Value<'_>,
    part: Value<'_>,
    cache: Option<Value<'_>>,
    sim: Option<&Simulation<'_>>,
    rows: &[Particle],
    emitter: (&Object, &Mesh, f32, &std::path::Path),
    segments: usize,
    live: Option<Vec<Vec<(f32, Particle)>>>,
    render: bool,
    notices: &mut Vec<String>,
) -> Result<Paths> {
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
        visit_history(system, part, cache, (emitter.0, emitter.3), |frame, id, p| {
            if let Some(states) = states.get_mut(id) {
                decoded_count += 1;
                ensure!(
                    decoded_count <= MAX_PATH_KEYS,
                    "emitter trail history exceeds the evaluation limit"
                );
                states.push((frame, p));
            }
            Ok(())
        })?;
        for track in &mut states {
            track.sort_unstable_by(|a, b| a.0.total_cmp(&b.0));
            track.dedup_by(|a, b| a.0 == b.0);
        }
        Some(states)
    } else {
        live
    };
    let mut positions = Vec::new();
    let mut offsets = vec![0];
    let mut indices = Vec::new();
    let mut emission = Vec::new();
    let mut corners = Vec::new();
    let cache_roots = if render && sim.is_none() {
        ba_blend::hair::particle_birth::distribution_count(part).and_then(|count|
            ba_blend::hair::particle_birth::roots(emitter.1, system, part, count))
    } else { None };
    let roots = sim.map(|sim| sim.roots.as_slice()).or(cache_roots.as_deref());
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
                Some(sample_history(track, frame, part.float("timetweak") * 0.04))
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
        if render {
            let root = roots.and_then(|roots| roots.get(i));
            emission.push(root.map_or((usize::MAX, [0.; 4]), |r| {
                let face = if r.corners[0] == u32::MAX { usize::MAX } else {
                    emitter.1.face_offsets.partition_point(|&c| c <= r.corners[0] as i32).saturating_sub(1)
                };
                (face, r.weights)
            }));
            corners.push(root.map_or([u32::MAX; 4], |r| r.corners));
        }
    }
    let parent_curves = indices.len();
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
        let mapping = Influences::new(part, mesh, Some(dir), notices);
        let sample =
            |face, corners, weights: &[f32; 4], length| mapping.hair(mesh, matrix, face, corners, weights, length);
        let sampler: Option<ba_blend::hair::HairTexSampler<'_>> =
            mapping.has_hair().then_some(&sample);
        if part.int("childtype") == 2 && part.float("parents") > 0. {
            notices.push("emitter child paths use physical rather than virtual parents".into());
        }
        match particle_emitter_children::evaluated(system,part,file,mesh,matrix.to_cols_array_2d(),
            particle_emitter_children::Paths {positions:&positions,offsets:&offsets,ids:&indices,parent_count,max_points:MAX_PATH_KEYS-positions.len(),render},sampler) {
            Some(children)=>for child in children {
                indices.push(parent_count + child.index);
                positions.extend(child.points);
                offsets.push(positions.len());
                if render {
                    emission.push((child.face, child.weights));
                    corners.push(child.corners);
                }
            },
            None=>notices.push("emitter child paths exceed the path budget or use unsupported emission topology or child effects".into()),
        }
    }
    if render && indices.len() > parent_curves && part.int("draw") & (1 << 8) == 0 {
        let first = offsets[parent_curves];
        positions.drain(..first);
        offsets.drain(..parent_curves);
        offsets.iter_mut().for_each(|offset| *offset -= first);
        indices.drain(..parent_curves);
        emission.drain(..parent_curves);
        corners.drain(..parent_curves);
    }
    Ok(Paths { positions, offsets, indices, parent_count, emission, corners })
}

pub(in crate::blend_bridge) fn stage(
    file: &ba_blend::Blend<'_>,
    dir: &std::path::Path,
    scene: &mut ba_scene_graph::Scene,
    owner: &Object,
    entity: ba_scene_graph::Id,
    material: ba_scene_graph::Id,
    system: Value<'_>,
    part: Value<'_>,
    warnings: &mut Vec<String>,
) -> Result<()> {
    let mesh = file.mesh(owner.data)?;
    let frame = scene.frame as f32 + scene.subframe;
    let segments = 1usize << part.int("ren_step").clamp(0, 12);
    let emitter = (owner, &mesh, frame, dir);
    let mut result = None;
    if let Some(cache) = super::cache_storage(system) {
        match super::from_cache(system, part, cache, frame, (owner, dir)) {
            Ok(Some(rows)) => result = Some(paths(system, part, Some(cache), None, &rows, emitter, segments, None, true, warnings)?),
            Ok(None) => {}
            Err(error) => warnings.push(format!("particle cache playback unavailable ({error:#}); evaluating live")),
        }
    }
    let paths = if let Some(paths) = result {
        paths
    } else {
        let mut sim = Simulation::new(file, dir, owner, system, &mesh)?;
        let mut live = None;
        if part.int("phystype") != 2 && !sim.rows().is_empty() {
            let stationary = part.int("phystype") == 0;
            let first = sim.rows().iter().map(|row| row.birth).reduce(f32::min).unwrap();
            let last = sim.rows().iter().map(|row| if stationary { row.birth } else { row.death })
                .reduce(f32::max).unwrap();
            let span = last.ceil() - first.floor();
            ensure!(span.is_finite() && (0. ..=100_000.).contains(&span)
                && (span as usize + 1).saturating_mul(sim.rows().len()) <= MAX_PATH_KEYS,
                "live emitter trail history exceeds the evaluation limit");
            let mut tracks = vec![Vec::new(); sim.rows().len()];
            sim.path_births = Some(vec![None; tracks.len()]);
            for step in 0..=span as usize {
                let frame = first.floor() + step as f32;
                sim.advance(frame)?;
                let births = sim.path_births.as_ref().unwrap();
                for (i, (track, row)) in tracks.iter_mut().zip(sim.rows()).enumerate() {
                    if frame >= row.birth && frame <= row.death.ceil() {
                        if track.is_empty() {
                            let birth = births[i].unwrap_or(sim.initial[i]);
                            track.push((row.birth, birth));
                            if stationary {
                                track.push((row.death, birth));
                            }
                        }
                        let at = frame.min(row.death);
                        if !stationary && at > track.last().unwrap().0 {
                            track.push((at, *row));
                        }
                    }
                }
            }
            live = Some(tracks);
        }
        let paths = paths(system, part, None, Some(&sim), sim.rows(), emitter, segments, live, true, warnings)?;
        warnings.append(&mut sim.notices);
        paths
    };
    let transform = scene.entities.get(&entity).map(|actor| actor.transform);
    let inverse = transform.map_or_else(
        || glam::Mat4::from_cols_array_2d(&owner.matrix_world),
        |t| glam::Mat4::from_cols_array(&[
            t[0], t[4], t[8], 0., t[1], t[5], t[9], 0., t[2], t[6], t[10], 0.,
            t[3], t[7], t[11], 1.,
        ]),
    ).inverse();
    if !inverse.is_finite() { return Ok(()); }
    let mut positions = paths.positions;
    for position in &mut positions {
        *position = inverse.transform_point3(Vec3::from(*position)).to_array();
    }
    let scale = part.field("rad_scale").map_or(0.005, |v| (v.float("") * 0.5).max(0.));
    let root = part.field("rad_root").map_or(1., |v| v.float(""));
    let tip = part.float("rad_tip");
    let shape = part.float("shape");
    let close_tip = part.field("shape_flag").is_none() || part.int("shape_flag") & 1 != 0;
    let mut radii = Vec::with_capacity(positions.len());
    for pair in paths.offsets.windows(2) {
        let n = pair[1] - pair[0];
        radii.extend((0..n).map(|i| if close_tip && i + 1 == n { 0. } else {
            ba_blend::hair::shape_radius(shape, scale * root, scale * tip, i as f32 / (n - 1) as f32).max(0.)
        }));
    }
    let offsets: Vec<_> = paths.offsets.iter().map(|&n| n as u32).collect();
    super::super::particle_hair::stage_curves_asset(
        file, scene, entity, material, owner, super::super::super::surface::hair_shape::shape(file),
        &mesh, &mesh, &positions, &radii, &offsets, &paths.emission, &paths.corners,
    );
    Ok(())
}

