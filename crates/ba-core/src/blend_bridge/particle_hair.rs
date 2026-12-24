//! Particle PATH hair systems are separate Cycles Hair geometries. The emitter
//! mesh keeps its evaluated modifier stack; each hair system is attached to
//! the emitter entity by asset.
#![allow(clippy::needless_range_loop)]
use super::geometry::color_bytes;
use crate::blend_bridge::{ObjectType, key};
use anyhow::Result;
use ba_blend::{Blend, mesh::MeshDomain};
use ba_scene_graph::{Scene, wire};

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

pub(in crate::blend_bridge) fn stage(
    file: &Blend<'_>,
    scene: &mut Scene,
    objects: &[ba_blend::scene::Object],
    namespace: ba_scene_graph::Id,
    frame: f32,
    remaining: &mut usize,
    nodes: &super::nodes_mesh::NodesContext,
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
                std::collections::hash_map::Entry::Vacant(e) => {
                    let loaded = file.mesh(o.data).ok().map(|mut m_src| {
                        if data.ptr("key") != 0
                            && !nodes.skins.contains_key(&o.old)
                            && let Ok(pos) =
                                crate::blend_bridge::shapes::positions(file, &m_src, frame)
                        {
                            m_src.positions = pos;
                            m_src.normals.clear();
                            m_src.custom_normals = None;
                        }
                        m_src
                    });
                    e.insert(loaded)
                }
            };
            let Some(rest_mesh) = rest_entry.as_ref() else {
                warn(warnings, "emitter mesh could not be read");
                continue;
            };
            let use_mod_stack = part.int("use_modifier_stack") != 0;
            let Ok((emit_mesh, deformed_only)) = super::hair_emitter_pair(
                file,
                rest_mesh,
                o,
                m.old,
                use_mod_stack,
                remaining,
                nodes,
            ) else {
                warn(warnings, "emitter modifier stack could not be evaluated");
                continue;
            };
            let mesh = &emit_mesh;
            let mut mapping_warnings=Vec::new();
            let mapping=super::particles::influences::Influences::new(part,mesh,&mut mapping_warnings);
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
            let sampler_fn=|face,weights:&[f32;4],length|mapping.hair(mesh,ow,face,weights,length);
            let sampler_opt:Option<ba_blend::hair::HairTexSampler<'_>>=mapping.has_hair().then_some(&sampler_fn);
            let Some(strands) = ba_blend::hair::particle_strands_with_sampler(
                raw,
                mesh,
                rest_mesh,
                deformed_only,
                simplify_child,
                use_simplify,
                &obmat_rot,
                sampler_opt,
                dynamic.then(||ba_blend::hair::HairFrame {frame,world_to_local:ow.inverse().to_cols_array_2d()}),
            ) else {
                warn(warnings, if dynamic {"hair dynamics require an embedded cloth bake"}else{"emission or path settings could not be evaluated"});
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
            let curves = strands.offsets.len().saturating_sub(1);
            let keys = strands.positions.len();
            if curves == 0 || keys > i32::MAX as usize || curves > keys / 2 {
                continue;
            }
            let mut data = b"BAPHAR01".to_vec();
            data.extend(entity);
            data.extend(material);
            let vis_byte = 0x80u8 | ((crate::blend_bridge::visibility(o) as u8) & 0x3f);
            data.extend([shape, vis_byte, 0, 0]);
            data.extend((curves as u32).to_le_bytes());
            data.extend((keys as u32).to_le_bytes());
            for (p, r) in strands.positions.iter().zip(&strands.radii) {
                for v in [p[0], p[1], p[2], *r] {
                    data.extend(color_bytes(v));
                }
            }
            for &off in &strands.offsets {
                data.extend(off.to_le_bytes());
            }
            let lut: [f32; 256] = std::array::from_fn(|i| srgb_to_linear(i as u8));
            let colors: Vec<_> = mesh
                .colors
                .iter()
                .filter(|c| {
                    c.domain == MeshDomain::Corner && c.values.len() >= mesh.corner_verts.len()
                })
                .collect();
            data.extend((colors.len() as u32).to_le_bytes());
            for attr in colors {
                data.extend((attr.name.len() as u32).to_le_bytes());
                data.extend(attr.name.as_bytes());
                for &(face, fuv) in &strands.emission {
                    let start = mesh.face_offsets[face] as usize;
                    let n = (mesh.face_offsets[face + 1] - mesh.face_offsets[face]) as usize;
                    let mut rgba = [1f32; 4];
                    for j in 0..3 {
                        let mut acc = 0f32;
                        for k in 0..n.min(4) {
                            let c = attr.values[start + k][j];
                            let byte = color_byte(c, &lut)
                                .unwrap_or_else(|| (c.clamp(0., 1.) * 255.) as u8);
                            acc += fuv[k] * f32::from(byte);
                        }
                        let byte = (acc as i32).clamp(0, 255) as u8;
                        rgba[j] = cycles_srgb_to_linear(f32::from(byte) / 255.);
                    }
                    for v in rgba {
                        data.extend(color_bytes(v));
                    }
                }
            }
            // Hair generated coordinates follow Cycles' mesh_texture_space on the rest cage.
            let id = file.get(o.data).unwrap();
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
            let inv = size.map(|s| if s != 0. { 0.5 / s } else { s });
            let gloc = std::array::from_fn::<f32, 3, _>(|i| loc[i] * inv[i] - 0.5);
            let same_rest = rest_mesh.face_offsets == mesh.face_offsets
                && rest_mesh.corner_verts.len() == mesh.corner_verts.len();
            for curve in 0..curves {
                let (face, fuv) = strands.emission[curve];
                let co = if same_rest && let Some(verts) = rest_mesh.face_verts(face) {
                    let mut p = [0.0f32; 3];
                    for (k, &vi) in verts.iter().take(4).enumerate() {
                        if let Some(rp) = rest_mesh.positions.get(vi as usize) {
                            p[0] += fuv[k] * rp[0];
                            p[1] += fuv[k] * rp[1];
                            p[2] += fuv[k] * rp[2];
                        }
                    }
                    p
                } else {
                    strands.positions[strands.offsets[curve] as usize]
                };
                for i in 0..3 {
                    data.extend(color_bytes(co[i] * inv[i] - gloc[i]));
                }
            }
            let interp_uv = |uv_values: &[[f32; 2]], face: usize, fuv: &[f32; 4]| -> [f32; 2] {
                let start = mesh.face_offsets.get(face).copied().unwrap_or(0) as usize;
                let end = mesh.face_offsets.get(face + 1).copied().unwrap_or(0) as usize;
                let n = end.saturating_sub(start).min(4);
                let mut uv = [0.0f32; 2];
                for k in 0..n {
                    if let Some(&cuv) = uv_values.get(start + k) {
                        uv[0] += fuv[k] * cuv[0];
                        uv[1] += fuv[k] * cuv[1];
                    }
                }
                uv
            };
            let has_active_uv = !mesh.uvs.is_empty() && mesh.uvs.len() >= mesh.corner_verts.len();
            data.extend(u32::from(has_active_uv).to_le_bytes());
            if has_active_uv {
                for &(face, fuv) in &strands.emission {
                    let [u, v] = interp_uv(&mesh.uvs, face, &fuv);
                    data.extend(color_bytes(u));
                    data.extend(color_bytes(v));
                }
            }
            let uv_layers: Vec<_> = mesh
                .uv_maps
                .iter()
                .filter(|l| {
                    l.domain == MeshDomain::Corner
                        && l.values.len() >= mesh.corner_verts.len()
                        && !l.name.is_empty()
                })
                .collect();
            data.extend((uv_layers.len() as u32).to_le_bytes());
            for layer in uv_layers {
                data.extend((layer.name.len() as u32).to_le_bytes());
                data.extend(layer.name.as_bytes());
                for &(face, fuv) in &strands.emission {
                    let [u, v] = interp_uv(&layer.values, face, &fuv);
                    data.extend(color_bytes(u));
                    data.extend(color_bytes(v));
                }
            }
            let hash = wire::slab_hash(13, 1, 1, data.len() as u64, &data);
            scene
                .assets
                .0
                .entry(hash[..16].try_into().unwrap())
                .or_insert(data);
        }
    }
    Ok(())
}
