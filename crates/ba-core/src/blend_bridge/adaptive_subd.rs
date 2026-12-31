use super::{Scene, geometry::color_bytes, surface::world_settings::{group, property}};
use anyhow::{Result, ensure};
use ba_blend::{Blend, Value, mesh::{self, Mesh, MeshDomain}};
use ba_scene_graph::{DicingSettings, H, Id, shader};
use std::{collections::BTreeSet, sync::Arc};

pub(super) fn camera(source: Value<'_>) -> u64 {
    group(source, "cycles")
        .and_then(|g| g.list("data.group").find(|p| p.int("type") == 7 && p.string("name") == "dicing_camera"))
        .map_or(0, |p| p.ptr("data.pointer"))
}

pub(super) fn stage_settings(scene: &mut Scene, source: Value<'_>, camera: Id, preview: bool) -> Result<()> {
    let cycles = group(source, "cycles");
    let value = |name, default| property(cycles, name).unwrap_or(default);
    scene.render.options = DicingSettings {
        camera,
        render_rate: value("dicing_rate", 1.).clamp(0.1, 1000.),
        viewport_rate: value("preview_dicing_rate", 8.).clamp(0.1, 1000.),
        offscreen_scale: value("offscreen_dicing_scale", 4.).max(1.),
        max_level: value("max_subdivisions", 12.).clamp(0., 16.) as u32,
        viewport: preview,
    }.stage(&mut scene.resources)?;
    Ok(())
}

fn word(out: &mut Vec<u8>, value: usize) -> Result<()> {
    out.extend_from_slice(&u32::try_from(value)?.to_le_bytes());
    Ok(())
}

fn floats<const N: usize>(out: &mut Vec<u8>, values: &[[f32; N]]) {
    for value in values {
        for &v in value {
            out.extend_from_slice(&color_bytes(v));
        }
    }
}

fn channel(out: &mut Vec<u8>, kind: u8, name: &str) -> Result<()> {
    out.push(kind);
    word(out, name.len())?;
    out.extend_from_slice(name.as_bytes());
    Ok(())
}

pub(super) fn stage_cage(
    file: &Blend<'_>, scene: &mut Scene, cage: &Mesh, modifier: Value<'_>, slots: &[Id],
) -> Result<H> {
    let faces = cage.face_offsets.len().saturating_sub(1);
    if faces == 0 {
        return Ok(ba_scene_graph::NULL);
    }
    let vertices = cage.positions.len();
    let corners = cage.corner_verts.len();
    let use_creases = modifier.int("flags") & (1 << 4) != 0;
    let edge_creases = cage.edges.iter().zip(&cage.crease_edges).filter(|&(_, &v)| use_creases && v != 0.);
    let vertex_creases = cage.crease_vertices.iter().enumerate().filter(|&(_, &v)| use_creases && v != 0.);
    let space = u8::from(modifier.int("adaptive_space") == 1);
    let size = if space == 0 { modifier.float("adaptive_pixel_size") } else { modifier.float("adaptive_object_edge_length") };
    let normal_storage;
    let normals: &[[f32; 3]] = if cage.normals.len() == vertices {
        &cage.normals
    } else {
        normal_storage = mesh::vertex_normals(&cage.positions, &cage.corner_verts, &cage.face_offsets, cage.custom_normals.as_ref())?;
        &normal_storage
    };
    let requested: BTreeSet<&str> = slots.iter().filter_map(|slot| scene.materials.get(slot))
        .flat_map(|graph| graph.nodes.values())
        .filter_map(|node| match node.params.get("attribute") {
            Some(shader::Value::Str(name)) => Some(name.as_str()),
            _ => None,
        })
        .collect();
    let active_uv = !cage.uvs.is_empty();
    let domain = |domain, count| match domain {
        MeshDomain::Point if count == vertices => Some(2),
        MeshDomain::Corner if count == corners => Some(3),
        MeshDomain::Face if count == faces => Some(4),
        _ => None,
    };
    let mut out = Vec::with_capacity(40 + 24 * vertices + 9 * faces + 4 * corners);
    out.extend_from_slice(b"BASUB001");
    out.extend_from_slice(&[
        if modifier.int("subdivType") == 0 { 2 } else { 1 },
        modifier.int("uv_smooth").clamp(0, 5) as u8,
        u8::from(modifier.int("boundary_smooth") == 1),
        space,
    ]);
    out.extend_from_slice(&color_bytes(size));
    for count in [vertices, faces, corners, edge_creases.clone().count(), vertex_creases.clone().count(),
        0] {
        word(&mut out, count)?;
    }
    let channel_count_at = out.len() - 4;
    let mut channel_count = 0u32;
    floats(&mut out, &cage.positions);
    floats(&mut out, normals);
    for (face, offsets) in cage.face_offsets.windows(2).enumerate() {
        let size = offsets[1] - offsets[0];
        ensure!(size >= 3, "invalid subdivision face");
        word(&mut out, size as usize)?;
        let slot = cage.material_indices.get(face).copied().unwrap_or_default().max(0) as usize;
        word(&mut out, slot.min(slots.len().saturating_sub(1)))?;
        out.push(u8::from(!cage.sharp_face.get(face).copied().unwrap_or(false)));
    }
    for &v in &cage.corner_verts {
        out.extend_from_slice(&v.to_le_bytes());
    }
    for (&[a, b], &weight) in edge_creases {
        out.extend_from_slice(&a.to_le_bytes());
        out.extend_from_slice(&b.to_le_bytes());
        out.extend_from_slice(&color_bytes(weight));
    }
    for (v, &weight) in vertex_creases {
        word(&mut out, v)?;
        out.extend_from_slice(&color_bytes(weight));
    }
    if active_uv {
        let name = cage.uv_maps.iter().find(|uv| Arc::ptr_eq(&uv.values, &cage.uvs))
            .map_or("UVMap", |uv| uv.name.as_str());
        ensure!(cage.uvs.len() == corners, "invalid subdivision UV map");
        channel(&mut out, 0, name)?;
        floats(&mut out, &cage.uvs);
        channel_count += 1;
    }
    for uv in &cage.uv_maps {
        if uv.values.len() == corners {
            channel(&mut out, 1, &uv.name)?;
            floats(&mut out, &uv.values);
            channel_count += 1;
        }
    }
    let preferred_color = file.get(cage.old).map(|id| id.string("default_color_attribute"));
    let default = requested.contains(".cycles.default_color").then(|| {
        preferred_color.and_then(|name| cage.colors.iter().position(|c| c.name == name))
            .or_else(|| cage.colors.iter().position(|c| !c.name.starts_with(".ba_")))
    }).flatten();
    for (index, color) in cage.colors.iter().enumerate() {
        let Some(kind) = domain(color.domain, color.values.len()) else { continue };
        if kind == 2 && color.name == ".ba_pv.velocity" {
            channel(&mut out, kind, &color.name)?;
            for &[x,y,z,_] in color.values.iter() {
                floats(&mut out,&[[x,y,z,2.]]);
            }
            channel_count += 1;
            continue;
        }
        for name in [requested.contains(color.name.as_str()).then_some(color.name.as_str()),
            (default == Some(index)).then_some(".cycles.default_color")].into_iter().flatten()
        {
            channel(&mut out, kind, name)?;
            floats(&mut out, &color.values);
            channel_count += 1;
        }
    }
    if requested.iter().any(|name| name.starts_with(".cycles.attr.")) {
        let authored;
        let attributes = if cage.layers.is_empty() && file.get(cage.old).is_some_and(|id| id.ty() == "Mesh") {
            authored = file.attribute_layers(cage)?;
            authored.as_slice()
        } else {
            cage.layers.as_slice()
        };
        for layer in attributes {
            let Some(kind) = domain(layer.domain, layer.len()) else { continue };
            let name = format!(".cycles.attr.{}", layer.name);
            if !requested.contains(name.as_str())
                || !matches!(layer.data_type, mesh::ATTR_FLOAT | mesh::ATTR_FLOAT3 | mesh::ATTR_BOOL | mesh::ATTR_INT32)
            {
                continue;
            }
            channel(&mut out, kind, &name)?;
            for item in layer.data.chunks_exact(layer.stride()) {
                let float = |i| f32::from_le_bytes(item[i..i + 4].try_into().unwrap());
                let rgb = match layer.data_type {
                    mesh::ATTR_FLOAT => [float(0); 3],
                    mesh::ATTR_FLOAT3 => [float(0), float(4), float(8)],
                    mesh::ATTR_BOOL => [f32::from(u8::from(item[0] != 0)); 3],
                    _ => [i32::from_le_bytes(item.try_into().unwrap()) as f32; 3],
                };
                floats(&mut out, &[[rgb[0], rgb[1], rgb[2], 1.]]);
            }
            channel_count += 1;
        }
    }
    out[channel_count_at..channel_count_at + 4].copy_from_slice(&channel_count.to_le_bytes());
    Ok(scene.resources.raw(1, out)?)
}
