//! Child cache paths following baked or keyed emitter parents.
use super::math::{
    add, dot, interp4, interp4_scalar, len, madd, mul_qt_qtqt, mul_qt_v3, normalize, project, sub,
    unit_qt,
};
use super::{
    Child, HairTexSampler, Key, Mesh, ParentData, V3, VG_DENSITY, VG_LENGTH, Value,
    apply_child_modifiers, child_offset, child_settings, face_mat, face_point, faces,
    finish_parent_rotations, group_weights, interpolated_children, modifier_parameters,
    particle_birth, simple_children, texspace,
};
use std::collections::BTreeMap;

pub struct Paths<'a> {
    pub positions: &'a [[f32; 3]],
    pub offsets: &'a [usize],
    pub ids: &'a [usize],
    pub parent_count: usize,
    pub max_points: usize,
    pub render: bool,
}

pub struct ChildPath {
    pub index: usize,
    pub points: Vec<V3>,
    pub face: usize,
    pub weights: [f32; 4],
    pub corners: [u32; 4],
}

pub fn evaluated(
    system: Value<'_>,
    part: Value<'_>,
    file: &crate::Blend<'_>,
    mesh: &Mesh,
    world: [[f32; 4]; 4],
    paths: Paths<'_>,
    sampler: Option<HairTexSampler<'_>>,
) -> Option<Vec<ChildPath>> {
    let s = child_settings(part, 1., false)?;
    let authored = !paths.render && system.ptr("child") != 0;
    let count_field = if paths.render {
        if part.field("ren_child_nbr").is_some() { "ren_child_nbr" } else { "child_render_percent" }
    } else if part.field("child_percent").is_some() {
        "child_percent"
    } else {
        "child_nbr"
    };
    let count = usize::try_from(part.int(count_field)).ok()?;
    let raw_count = if authored {
        usize::try_from(system.int("totchild")).ok()?
    } else {
        paths.parent_count.checked_mul(count)?
    };
    let path_len = paths.offsets.get(1).copied().unwrap_or(0);
    if raw_count == 0 || path_len < 2 {
        return Some(Vec::new());
    }
    let display = if paths.render { 100 } else { part.int("disp").clamp(0, 100) as usize };
    let limit = raw_count.checked_mul(display)? / 100;
    if raw_count > 4_000_000 || limit.checked_mul(path_len + s.kink_extra_steps)? > paths.max_points
    {
        return None;
    }
    let faces = faces(mesh)?;
    let to_world = |p: V3| {
        std::array::from_fn(|i| (0..3).map(|j| world[j][i] * p[j]).sum::<f32>() + world[3][i])
    };
    let axes_world = |axes: [V3; 3]| {
        axes.map(|p| std::array::from_fn(|i| (0..3).map(|j| world[j][i] * p[j]).sum()))
    };
    let object_axes = std::array::from_fn(|i| std::array::from_fn(|j| world[i][j]));
    let identity = [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    let stored = system.ptr("particles") != 0;
    let parent = |face, fuv, flag| ParentData {
        face,
        fuv,
        flag,
        keys: Vec::new(),
        size: 0.,
    };
    let parents: Vec<_> = if stored {
        system
            .array("particles")
            .take(paths.parent_count)
            .map(|p| {
                let dm = p.int("num_dmcache");
                let face = if dm < 0 { p.int("num") } else { dm };
                parent(
                    usize::try_from(face)
                        .ok()
                        .filter(|&i| i < faces.len())
                        .unwrap_or(0),
                    p.floats::<4>("fuv"),
                    p.int("flag"),
                )
            })
            .collect()
    } else {
        particle_birth::roots(
            mesh,
            system,
            part,
            particle_birth::distribution_count(part)?,
        )?
        .into_iter()
        .take(paths.parent_count)
        .map(|r| parent(r.element, r.weights, 0))
        .collect()
    };
    if parents.len() != paths.parent_count {
        return None;
    }
    let mut vg = BTreeMap::new();
    for i in [VG_DENSITY, VG_LENGTH] {
        if let Some(w) = group_weights(mesh, system, i, system.int("vg_neg")) {
            vg.insert(i, w);
        }
    }
    let mut child_offsets = Vec::new();
    let children = if authored {
        system
            .array("child")
            .take(limit)
            .map(|c| {
                child_offsets.push(c.float("foffset"));
                Child {
                    parent: usize::try_from(c.int("parent")).unwrap_or(usize::MAX),
                    num: usize::try_from(c.int("num")).unwrap_or(usize::MAX),
                    pa: std::array::from_fn(|i| {
                        c.field("pa")
                            .and_then(|v| v.at(i))
                            .map_or(-1, |v| v.int("") as i32)
                    }),
                    w: c.floats("w"),
                    fuv: c.floats("fuv"),
                }
            })
            .collect()
    } else if s.childtype == 1 {
        simple_children(system, paths.parent_count, count)?
    } else {
        if part.int("from") != 1 {
            return None;
        }
        let rest = &mesh.positions;
        let space = texspace(mesh.old, file).unwrap_or(([0.; 3], [1.; 3]));
        interpolated_children(
            system,
            rest,
            &faces,
            &parents,
            false,
            count,
            &s,
            vg.get(&VG_DENSITY).map(Vec::as_slice),
            space,
        )?
    };
    let mut parent_paths = vec![Vec::new(); paths.parent_count];
    for (curve, &id) in paths.ids.iter().enumerate() {
        let points = paths
            .positions
            .get(paths.offsets[curve]..paths.offsets[curve + 1])?;
        let p = parents.get(id)?;
        let axes = faces
            .get(p.face)
            .map_or(identity, |face| face_mat(&mesh.positions, face).0);
        let path = parent_paths.get_mut(id)?;
        path.extend(points.iter().map(|&co| Key {
            co,
            time: 0.,
            vel: [0.; 3],
            rot: unit_qt(),
        }));
        finish_parent_rotations(path, &axes_world(axes));
    }
    let seed = system.int("seed");
    let child_seed = system.int("child_seed");
    let mut result = Vec::with_capacity(limit);
    for (index, child) in children.into_iter().take(limit).enumerate() {
        let Some(parent) = parents.get(child.parent) else {
            continue;
        };
        let base = &parent_paths[child.parent];
        if base.len() != path_len {
            continue;
        }
        let parent_face = faces.get(parent.face);
        let par_orco =
            parent_face.map_or(base[0].co, |f| face_point(&mesh.positions, f, &parent.fuv));
        let axes = parent_face.map_or(identity, |face| face_mat(&mesh.positions, face).0);
        let mut keys = Vec::with_capacity(path_len + s.kink_extra_steps);
        let (face_i, fuv, orco) = if s.childtype == 1 {
            for (k, p) in base.iter().enumerate() {
                let rot = if k == 0 {
                    base[0].rot
                } else {
                    mul_qt_qtqt(p.rot, base[0].rot)
                };
                let mut key = child_offset(&child.fuv, p, rot, s.childflat, s.childrad);
                key.time = p.time;
                keys.push(key);
            }
            (parent.face, parent.fuv, par_orco)
        } else {
            let Some(face) = faces.get(child.num) else {
                continue;
            };
            let orco = face_point(&mesh.positions, face, &child.fuv);
            let offset = child_offsets.get(index).copied().unwrap_or(0.);
            let root = to_world(madd(orco, face_mat(&mesh.positions, face).0[2], offset));
            if !interpolate(&mut keys, &parent_paths, &child, root, &s, part, base) {
                continue;
            }
            (child.num, child.fuv, orco)
        };
        let texture = if let Some(face) = faces.get(face_i) {
            let Some(texture) =
                modifier_parameters(&s, seed, index, face, &fuv, &vg, sampler)
            else {
                continue;
            };
            texture
        } else {
            super::HairTexture::new(1.)
        };
        let end = apply_child_modifiers(
            &s,
            seed,
            child_seed,
            index,
            &object_axes,
            &mut keys,
            base,
            &axes_world(axes),
            orco,
            par_orco,
            texture,
        );
        if end > 0 {
            let attachment = faces.get(face_i);
            result.push(ChildPath {
                index,
                points: keys.into_iter().take(end + 1).map(|k| k.co).collect(),
                face: attachment.map_or(usize::MAX, |face| face.poly),
                weights: fuv,
                corners: attachment.map_or([u32::MAX; 4], |face| face.corners),
            });
        }
    }
    Some(result)
}

fn interpolate(
    keys: &mut Vec<Key>,
    parents: &[Vec<Key>],
    child: &Child,
    root: V3,
    s: &super::Settings,
    part: Value<'_>,
    base: &[Key],
) -> bool {
    let n = base.len();
    let mut tracks = [base; 4];
    for (w, &id) in child.pa.iter().enumerate() {
        if child.w[w] == 0. {
            continue;
        }
        let Some(track) = usize::try_from(id)
            .ok()
            .and_then(|i| parents.get(i))
            .filter(|p| p.len() == n)
        else {
            return false;
        };
        tracks[w] = track;
    }
    let dirs = tracks.map(|p| normalize(sub(p[n - 1].co, p[0].co)));
    let mut weight = child.w;
    if s.parting_fac > 0. && part.float("parents") == 0. {
        for w in 1..4 {
            let d = if s.long_hair {
                let roots = len(sub(tracks[0][0].co, tracks[w][0].co));
                if roots > 0. {
                    len(sub(tracks[0][n - 1].co, tracks[w][n - 1].co)) / roots - 1.
                } else {
                    10000.
                }
            } else {
                dot(dirs[0], dirs[w]).clamp(-1., 1.).acos().to_degrees()
            };
            let cutoff = if s.parting_max > s.parting_min {
                ((d - s.parting_min) / (s.parting_max - s.parting_min)).clamp(0., 1.)
            } else if d > s.parting_min {
                1.
            } else {
                0.
            };
            weight[w] *= 1. - cutoff;
        }
        let total = weight.iter().sum::<f32>();
        if total > 0. {
            weight = interp4_scalar(child.w, weight.map(|w| w / total), s.parting_fac);
        }
    }
    let offsets = tracks.map(|t| sub(root, t[0].co));
    for k in 0..n {
        let t = k as f32 / (n - 1) as f32;
        let blended = std::array::from_fn::<_, 4, _>(|w| {
            let p = &tracks[w][k];
            let mut off = offsets[w];
            if s.long_hair {
                if k > 0 {
                    off = mul_qt_v3(p.rot, off);
                }
                off = madd(off, project(off, p.vel), -t);
            }
            add(p.co, off)
        });
        let velocity = tracks.map(|p| p[k].vel);
        keys.push(Key {
            co: interp4(blended[0], blended[1], blended[2], blended[3], weight),
            time: t,
            vel: interp4(velocity[0], velocity[1], velocity[2], velocity[3], weight),
            rot: tracks[0][k].rot,
        });
    }
    true
}
