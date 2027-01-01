//! Particle PATH hair systems are separate Cycles Hair geometries. The emitter
//! mesh keeps its evaluated modifier stack; each hair system is attached to
//! the emitter entity by asset.
#![allow(clippy::needless_range_loop)]
use super::geometry::color_bytes;
use crate::blend_bridge::{ObjectType, key};
use anyhow::Result;
use ba_blend::{Blend, mesh::MeshDomain};
use ba_scene_graph::{Id, MaterialGraph, Scene, wire};

fn srgb_to_linear(byte: u8) -> f32 {
    let v = f32::from(byte) / 255.;
    if v <= 0.04045 {
        v / 12.92
    } else {
        ((v + 0.055) / 1.055).powf(2.4)
    }
}

fn color_byte(value: f32, lut: &[f32; 256]) -> Option<u8> {
    let mut lo = 0usize;
    let mut hi = 255usize;
    while lo < hi {
        let mid = (lo + hi) / 2;
        if lut[mid] < value {
            lo = mid + 1;
        } else {
            hi = mid;
        }
    }
    let mut best = lo;
    if lo > 0 && (lut[lo - 1] - value).abs() < (lut[lo] - value).abs() {
        best = lo - 1;
    }
    ((lut[best] - value).abs() < 1e-6).then_some(best as u8)
}

fn cycles_srgb_to_linear(c: f32) -> f32 {
    if c < 0.04045 {
        if c < 0.0 { 0.0 } else { c * (1.0 / 12.92) }
    } else {
        ((c + 0.055) * (1.0 / 1.055)).powf(2.4)
    }
}

fn corner_indices(
    mesh: &ba_blend::mesh::Mesh,
    face: usize,
    explicit: Option<[u32; 4]>,
) -> [u32; 4] {
    if let Some(cs) = explicit
        && cs[0] != u32::MAX
    {
        return cs;
    }
    let start = mesh.face_offsets.get(face).copied().unwrap_or(0).max(0) as usize;
    let end = mesh
        .face_offsets
        .get(face.saturating_add(1))
        .copied()
        .unwrap_or(0)
        .max(0) as usize;
    let n = end.saturating_sub(start).min(4);
    let mut out = [u32::MAX; 4];
    for k in 0..n {
        if let Ok(c) = u32::try_from(start + k) {
            out[k] = c;
        }
    }
    out
}

/// Stage a native Cycles `Hair` (`BAPHAR01`) asset attached to `entity`.
/// `positions` are in the emitter's object space.
#[allow(clippy::too_many_arguments)]
pub(super) fn stage_curves_asset(
    file: &Blend<'_>,
    scene: &mut Scene,
    entity: Id,
    material: Id,
    owner: &ba_blend::scene::Object,
    shape: u8,
    mesh: &ba_blend::mesh::Mesh,
    rest_mesh: &ba_blend::mesh::Mesh,
    positions: &[[f32; 3]],
    radii: &[f32],
    offsets: &[u32],
    emission: &[(usize, [f32; 4])],
    emission_corners: &[[u32; 4]],
) {
    let curves = offsets.len().saturating_sub(1);
    let keys = positions.len();
    if curves == 0 || keys > i32::MAX as usize || curves > keys / 2 || radii.len() != keys {
        return;
    }
    scene
        .materials
        .entry(material)
        .or_insert_with(|| MaterialGraph::principled([0.8; 3]));
    let colors: Vec<_> = mesh
        .colors
        .iter()
        .filter(|c| c.domain == MeshDomain::Corner && c.values.len() >= mesh.corner_verts.len())
        .collect();
    let has_active_uv = !mesh.uvs.is_empty() && mesh.uvs.len() >= mesh.corner_verts.len();
    let uv_layers: Vec<_> = mesh
        .uv_maps
        .iter()
        .filter(|l| {
            l.domain == MeshDomain::Corner
                && l.values.len() >= mesh.corner_verts.len()
                && !l.name.is_empty()
        })
        .collect();
    let color_bytes_len: usize = colors
        .iter()
        .map(|a| 4 + a.name.len() + curves * 16)
        .sum();
    let uv_bytes_len: usize = 4
        + if has_active_uv { curves * 8 } else { 0 }
        + 4
        + uv_layers
            .iter()
            .map(|l| 4 + l.name.len() + curves * 8)
            .sum::<usize>();
    let capacity = 8
        + 32
        + 4
        + 8
        + keys * 16
        + (curves + 1) * 4
        + 4
        + color_bytes_len
        + curves * 12
        + uv_bytes_len;
    let mut data = Vec::with_capacity(capacity);
    data.extend_from_slice(b"BAPHAR01");
    data.extend_from_slice(&entity);
    data.extend_from_slice(&material);
    let vis_byte = 0x80u8 | ((crate::blend_bridge::visibility(owner) as u8) & 0x3f);
    data.extend_from_slice(&[shape, vis_byte, 0, 0]);
    data.extend_from_slice(&(curves as u32).to_le_bytes());
    data.extend_from_slice(&(keys as u32).to_le_bytes());
    for (p, r) in positions.iter().zip(radii) {
        for v in [p[0], p[1], p[2], *r] {
            data.extend_from_slice(&color_bytes(v));
        }
    }
    for &off in offsets {
        data.extend_from_slice(&off.to_le_bytes());
    }
    data.extend_from_slice(&(colors.len() as u32).to_le_bytes());
    if !colors.is_empty() {
        let lut: [f32; 256] = std::array::from_fn(|i| srgb_to_linear(i as u8));
        for attr in colors {
            data.extend_from_slice(&(attr.name.len() as u32).to_le_bytes());
            data.extend_from_slice(attr.name.as_bytes());
            for (ci, &(face, fuv)) in emission.iter().enumerate() {
                let cs = corner_indices(mesh, face, emission_corners.get(ci).copied());
                let mut rgba = [1f32; 4];
                for j in 0..3 {
                    let mut acc = 0f32;
                    for k in 0..4 {
                        if cs[k] == u32::MAX {
                            continue;
                        }
                        if let Some(cv) = attr.values.get(cs[k] as usize) {
                            let c = cv[j];
                            let byte = color_byte(c, &lut)
                                .unwrap_or_else(|| (c.clamp(0., 1.) * 255.) as u8);
                            acc += fuv[k] * f32::from(byte);
                        }
                    }
                    let byte = (acc as i32).clamp(0, 255) as u8;
                    rgba[j] = cycles_srgb_to_linear(f32::from(byte) / 255.);
                }
                for v in rgba {
                    data.extend_from_slice(&color_bytes(v));
                }
            }
        }
    }
    // Hair generated coordinates follow Cycles' mesh_texture_space on the rest cage.
    let (loc, size) = match file.get(owner.data) {
        Some(id) => {
            let loc = if id.field("texspace_location").is_some() {
                id.floats::<3>("texspace_location")
            } else {
                id.floats::<3>("loc")
            };
            let size = if id.field("texspace_size").is_some() {
                id.floats::<3>("texspace_size")
            } else {
                id.floats::<3>("size")
            };
            (loc, size)
        }
        None => ([0.; 3], [1.; 3]),
    };
    let inv = size.map(|s| if s != 0. && s.is_finite() { 0.5 / s } else { 0. });
    let gloc = std::array::from_fn::<f32, 3, _>(|i| loc[i] * inv[i] - 0.5);
    let same_rest = rest_mesh.face_offsets == mesh.face_offsets
        && rest_mesh.corner_verts.len() == mesh.corner_verts.len();
    for curve in 0..curves {
        let (face, fuv) = emission.get(curve).copied().unwrap_or((0, [0.; 4]));
        let cs = corner_indices(mesh, face, emission_corners.get(curve).copied());
        let co = if same_rest && cs[0] != u32::MAX {
            let mut p = [0.0f32; 3];
            for k in 0..4 {
                if cs[k] == u32::MAX {
                    continue;
                }
                if let Some(&vi) = rest_mesh.corner_verts.get(cs[k] as usize)
                    && let Some(rp) = rest_mesh.positions.get(vi as usize)
                {
                    p[0] += fuv[k] * rp[0];
                    p[1] += fuv[k] * rp[1];
                    p[2] += fuv[k] * rp[2];
                }
            }
            p
        } else {
            positions[offsets[curve] as usize]
        };
        for i in 0..3 {
            let g = co[i] * inv[i] - gloc[i];
            data.extend_from_slice(&color_bytes(if g.is_finite() { g } else { 0.0 }));
        }
    }
    let interp_uv =
        |uv_values: &[[f32; 2]], ci: usize, face: usize, fuv: &[f32; 4]| -> [f32; 2] {
            let cs = corner_indices(mesh, face, emission_corners.get(ci).copied());
            let mut uv = [0.0f32; 2];
            for k in 0..4 {
                if cs[k] == u32::MAX {
                    continue;
                }
                if let Some(&cuv) = uv_values.get(cs[k] as usize) {
                    uv[0] += fuv[k] * cuv[0];
                    uv[1] += fuv[k] * cuv[1];
                }
            }
            uv
        };
    data.extend_from_slice(&u32::from(has_active_uv).to_le_bytes());
    if has_active_uv {
        for (ci, &(face, fuv)) in emission.iter().enumerate() {
            let [u, v] = interp_uv(&mesh.uvs, ci, face, &fuv);
            data.extend_from_slice(&color_bytes(u));
            data.extend_from_slice(&color_bytes(v));
        }
    }
    data.extend_from_slice(&(uv_layers.len() as u32).to_le_bytes());
    for layer in uv_layers {
        data.extend_from_slice(&(layer.name.len() as u32).to_le_bytes());
        data.extend_from_slice(layer.name.as_bytes());
        for (ci, &(face, fuv)) in emission.iter().enumerate() {
            let [u, v] = interp_uv(&layer.values, ci, face, &fuv);
            data.extend_from_slice(&color_bytes(u));
            data.extend_from_slice(&color_bytes(v));
        }
    }
    let hash = wire::slab_hash(13, 1, 1, data.len() as u64, &data);
    scene
        .assets
        .0
        .entry(hash[..16].try_into().unwrap())
        .or_insert(data.into());
}

type Cages = std::collections::HashMap<u64, (u64, std::sync::Arc<ba_blend::mesh::Mesh>)>;

/// The final lowered cage is usable only for a particle system whose prefix
/// includes that entire stack. Position-only cached meshes cannot supply it.
pub(in crate::blend_bridge) fn retain_emitter_cage(
    file: &Blend<'_>,
    owner: Option<&ba_blend::scene::Object>,
    cage: Option<std::sync::Arc<ba_blend::mesh::Mesh>>,
    complete: bool,
    out: &mut Cages,
) {
    let (Some(cage), Some(owner)) = (cage, owner) else { return };
    if !complete || cage.positions.is_empty() { return; }
    let mut last_geometry = None;
    for (index, modifier) in owner.modifiers.iter().enumerate() {
        if !super::modifier_visible(file, modifier) || super::skip_in_stack(&modifier.kind) {
            continue;
        }
        // Full sequence-cache substitution uses a different cage initializer.
        if super::cache_geometry::is_cache_modifier(&modifier.kind) || modifier.kind == "ARMATURE" {
            return;
        }
        last_geometry = Some(index);
    }
    let Some(last_geometry) = last_geometry else { return; };
    if owner.modifiers[last_geometry + 1..].iter().any(|modifier| {
        modifier.kind == "PARTICLE_SYSTEM" && super::modifier_visible(file, modifier)
            && file.get(modifier.old).and_then(|m| m.follow("psys")).and_then(|p| p.follow("part"))
                .is_some_and(|p| p.int("type") == 2 && p.int("ren_as") == 6 && p.int("use_modifier_stack") != 0)
    }) {
        out.insert(owner.old, (owner.modifiers[last_geometry].old, cage));
    }
}

pub(in crate::blend_bridge) fn stage(
    file: &Blend<'_>,
    scene: &mut Scene,
    objects: &[ba_blend::scene::Object],
    namespace: ba_scene_graph::Id,
    frame: f32,
    remaining: &mut usize,
    nodes: &super::nodes_mesh::NodesContext,
    cages: &Cages,
    warnings: &mut Vec<String>,
) -> Result<()> {
    if file.evaluation() != ba_blend::scene::InstanceMode::Render {
        return Ok(());
    }
    let render = file
        .ids("GLOB")
        .next()
        .and_then(|v| v.follow("curscene"))
        .or_else(|| file.ids("SC").next())
        .and_then(|sc| sc.field("r"));
    let (use_simplify, simplify_child) = match render {
        Some(r) => (
            r.int("mode") & (1 << 24) != 0,
            if r.field("simplify_particles_render").is_some() {
                r.float("simplify_particles_render")
            } else {
                0.
            },
        ),
        None => (false, 0.),
    };
    let shape = super::super::surface::hair_shape::shape(file);
    let mut meshes = std::collections::HashMap::new();
    for o in objects {
        if o.ty != ObjectType::Mesh {
            continue;
        }
        let entity = key(namespace, b"OB", o.old);
        if !scene.entities.contains_key(&entity) {
            continue;
        }
        let Some(data) = file.get(o.data) else {
            continue;
        };
        if data.ty() != "Mesh" {
            continue;
        }
        for m in o.modifiers.iter().filter(|m| m.show_render) {
            if m.kind != "PARTICLE_SYSTEM" {
                continue;
            }
            let Some(raw) = file.get(m.old) else { continue };
            let Some(system) = raw.follow("psys") else { continue; };
            let Some(part) = system.follow("part") else { continue; };
            if part.ty() != "ParticleSettings" || part.int("type") != 2 || part.int("ren_as") != 6 {
                continue;
            }
            if system.int("flag") & ((1 << 8) | (1 << 13)) != 0 { continue; }
            let warn = |warnings: &mut Vec<String>, reason: &str| warnings.push(format!(
                "Object '{}': particle hair '{}': {reason}", o.name, system.string("name")));
            let dynamic = system.int("flag") & 4 != 0;
            if part.int("totpart") == 0 { continue; }
            let rest_entry = match meshes.entry(o.data) {
                std::collections::hash_map::Entry::Occupied(e) => e.into_mut(),
                std::collections::hash_map::Entry::Vacant(e) => e.insert(file.mesh(o.data).ok()),
            };
            let Some(rest_mesh) = rest_entry.as_ref() else {
                warn(warnings, "emitter mesh could not be read");
                continue;
            };
            let use_mod_stack = part.int("use_modifier_stack") != 0;
            let reused = cages.get(&o.old).filter(|(last, _)| {
                use_mod_stack && o.modifiers.iter().take_while(|md| md.old != m.old).any(|md| md.old == *last)
            });
            let evaluated;
            let (mesh, deformed_only) = if let Some((_, mesh)) = reused {
                (mesh.as_ref(), false)
            } else {
                let shaped = if data.ptr("key") != 0 && !nodes.skins.contains_key(&o.old) {
                    crate::blend_bridge::shapes::positions_for_object(file, o.old, rest_mesh, frame).ok().map(|positions| {
                        let mut mesh = rest_mesh.clone();
                        mesh.positions = positions.into();
                        mesh.normals.clear();
                        mesh.custom_normals = None;
                        mesh
                    })
                } else { None };
                let Ok((mesh, deformed_only)) = super::hair_emitter_pair(
                    file, shaped.as_ref().unwrap_or(rest_mesh), o, m.old, use_mod_stack, remaining, nodes,
                ) else {
                    warn(warnings, "emitter modifier stack could not be evaluated");
                    continue;
                };
                evaluated = mesh;
                (&evaluated, deformed_only)
            };
            let mut mapping_warnings=Vec::new();
            let mapping=super::particles::influences::Influences::new(part,mesh,nodes.simzone_dir,&mut mapping_warnings);
            for reason in mapping_warnings { warn(warnings,&reason); }
            let ow = nodes
                .worlds
                .get(&o.old)
                .copied()
                .unwrap_or_else(|| glam::Mat4::from_cols_array_2d(&o.matrix_world));
            let obmat_rot = [
                ow.x_axis.truncate().to_array(),
                ow.y_axis.truncate().to_array(),
                ow.z_axis.truncate().to_array(),
            ];
            let sampler_fn=|face,corners,weights:&[f32;4],length|mapping.hair(mesh,ow,face,corners,weights,length);
            let sampler_opt:Option<ba_blend::hair::HairTexSampler<'_>>=mapping.has_hair().then_some(&sampler_fn);
            let mut notices = Vec::new();
            let dir = nodes.simzone_dir.unwrap_or_else(|| std::path::Path::new("."));
            let positions = match super::particles::hair_dynamics::playback_in(
                file, dir, o, system, part, rest_mesh, frame, &mut notices, nodes.paint_programs,
            ) {
                Ok(points) => points,
                Err(error) => { warn(warnings, &format!("{error:#}")); continue; }
            };
            for notice in notices { warn(warnings, &notice); }
            let Some(strands) = ba_blend::hair::particle_strands_with_sampler(
                raw,
                mesh,
                rest_mesh,
                deformed_only,
                simplify_child,
                use_simplify,
                &obmat_rot,
                sampler_opt,
                (dynamic || system.int("flag") & 2 != 0).then(||ba_blend::hair::HairFrame {
                    frame, world_to_local: ow.inverse().to_cols_array_2d(), positions: positions.as_deref(),
                }),
            ) else {
                warn(warnings, if dynamic {"hair cloth topology or cache could not be evaluated"}else{"emission or path settings could not be evaluated"});
                continue;
            };
            let slot = if o.material_slots.is_empty() {
                0
            } else {
                strands.material_slot.min(o.material_slots.len() - 1)
            };
            let mat_old = o.material_slots.get(slot).map_or(0, |s| s.material);
            let mut material = key(namespace, b"MA", mat_old);
            if !scene.materials.contains_key(&material) {
                material = key(namespace, b"MA", 0);
                scene.materials.entry(material)
                    .or_insert_with(|| ba_scene_graph::MaterialGraph::principled([0.8; 3]));
            }
            stage_curves_asset(
                file, scene, entity, material, o, shape, mesh, rest_mesh,
                &strands.positions, &strands.radii, &strands.offsets,
                &strands.emission, &strands.emission_corners,
            );
        }
    }
    Ok(())
}
