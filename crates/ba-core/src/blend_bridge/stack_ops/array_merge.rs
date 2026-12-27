use super::{original_cage, repeat};
use crate::blend_bridge::eval::{charge, gn_merge, modifiers, nodes_mesh::NodesContext, target_mesh};
use anyhow::{Context, Result, ensure};
use ba_blend::{Blend, mesh::{Mesh, MeshDomain}, scene::Object};
use ba_geonodes_gpu::Array;
use glam::{Mat4, Vec3};
use std::{ops::Range, sync::Arc};

fn follow_close(positions: &[[f32; 3]], map: &[i32], source: usize, mut target: usize, limit_sq: f32) -> i32 {
    while map[target] != -1 && map[target] as usize != target {
        let next = map[target] as usize;
        if (Vec3::from(positions[source]) - Vec3::from(positions[next])).length_squared() > limit_sq {
            return -1;
        }
        target = next;
    }
    target as i32
}

fn match_chunks(
    positions: &[[f32; 3]], map: &mut [i32], source: Range<usize>, target: Range<usize>,
    distance: f32, sorted_targets: &mut Vec<(f32, usize)>, sorted_sources: &mut Vec<(f32, usize)>,
) {
    let sum = |i: usize| {
        let [x, y, z] = positions[i];
        x + y + z
    };
    let sort = |values: &mut Vec<(f32, usize)>, indices: Range<usize>| {
        values.clear();
        values.extend(indices.map(|i| (sum(i), i)));
        values.sort_unstable_by(|a, b| a.0.total_cmp(&b.0).then(a.1.cmp(&b.1)));
    };
    sort(sorted_targets, target);
    sort(sorted_sources, source);
    let margin = (3f32.sqrt() + 0.00005) * distance;
    let limit_sq = distance * distance;
    let mut start = 0;
    for &(total, i) in sorted_sources.iter() {
        if map[i] != -1 { continue; }
        let point = Vec3::from(positions[i]);
        let mut nearest = -1;
        let mut nearest_sq = limit_sq;
        while sorted_targets.get(start).is_some_and(|&(key, _)| key < total - margin) {
            start += 1;
        }
        for &(key, j) in &sorted_targets[start..] {
            if key > total + margin { break; }
            let dist_sq = (point - Vec3::from(positions[j])).length_squared();
            if dist_sq <= nearest_sq {
                nearest_sq = dist_sq;
                nearest = follow_close(positions, map, i, j, limit_sq);
            }
        }
        map[i] = nearest;
    }
}

pub(in crate::blend_bridge::eval) struct Options {
    pub caps: [u64; 2],
    pub merge_ends: bool,
    pub uv_offset: [f32; 2],
}

fn append_cap(out: &mut Mesh, cap: &Mesh, offset: Mat4, budget: &mut usize) -> Result<Range<usize>> {
    let cap = original_cage(cap)?;
    let points = out.positions.len();
    let edges = out.edges.len();
    let corners = out.corner_verts.len();
    let faces = out.face_count();
    let extra = |domain| match domain {
        MeshDomain::Point => cap.positions.len(),
        MeshDomain::Corner => cap.corner_verts.len(),
        MeshDomain::Edge => cap.edges.len(),
        MeshDomain::Face => cap.face_count(),
        MeshDomain::Other => 0,
    };
    for (before, new) in [(points, cap.positions.len()), (edges, cap.edges.len()),
        (corners, cap.corner_verts.len()), (faces, cap.face_count())]
    {
        ensure!(before.saturating_add(new) <= i32::MAX as usize, "Array cap topology index overflow");
    }
    charge(budget, cap.positions.len().max(cap.edges.len()).max(cap.corner_verts.len()))?;

    let append = |dst: &mut Vec<f32>, src: &[f32], old: usize, num: usize| {
        if !dst.is_empty() {
            dst.resize(old, 0.);
            if src.len() == num {
                dst.extend_from_slice(src);
            } else {
                dst.resize(old + num, 0.);
            }
        }
    };
    append(&mut out.crease_edges, &cap.crease_edges, edges, cap.edges.len());
    append(&mut out.crease_vertices, &cap.crease_vertices, points, cap.positions.len());
    if !out.sharp_edge.is_empty() || !cap.sharp_edge.is_empty() {
        out.sharp_edge.resize(edges, false);
        out.sharp_edge.extend((0..cap.edges.len()).map(|i| cap.sharp_edge.get(i).copied().unwrap_or(false)));
    }
    if out.weights.len() == points && !out.vertex_groups.is_empty() {
        let group_remap: Vec<_> = cap.vertex_groups.iter().map(|name| {
            out.vertex_groups.iter().position(|dst| dst == name).map(|i| i as u32)
        }).collect();
        for i in 0..cap.positions.len() {
            let row = cap.weights.get(i).map_or(&[][..], Vec::as_slice);
            out.weights.push(row.iter().filter_map(|&(group, weight)| {
                Some((group_remap.get(group as usize).copied().flatten()?, weight))
            }).collect());
        }
    }

    let merge_uv = |values: &Arc<[[f32; 2]]>, domain, src: Option<&[[f32; 2]]>| {
        let n = extra(domain);
        values.iter().copied().chain(
            src.filter(|src| src.len() == n).into_iter().flatten().copied()
                .chain(std::iter::repeat([0.; 2])).take(n),
        ).collect::<Arc<[[f32; 2]]>>()
    };
    let active = out.uv_maps.iter().position(|layer| Arc::ptr_eq(&layer.values, &out.uvs));
    for layer in &mut out.uv_maps {
        let src = cap.uv_maps.iter().find(|src| src.name == layer.name);
        layer.values = merge_uv(&layer.values, layer.domain, src.map(|src| src.values.as_ref()));
    }
    if let Some(index) = active {
        out.uvs = out.uv_maps[index].values.clone();
    } else if !out.uvs.is_empty() {
        out.uvs = merge_uv(&out.uvs, MeshDomain::Corner, Some(cap.uvs.as_ref()));
    }
    for attr in &mut out.float2_attributes {
        if let Some(layer) = out.uv_maps.iter().find(|layer| layer.name == attr.name) {
            attr.values = layer.values.clone();
        } else {
            let src = cap.float2_attributes.iter().find(|src| src.name == attr.name && src.domain == attr.domain);
            attr.values = merge_uv(&attr.values, attr.domain, src.map(|src| src.values.as_ref()));
        }
    }
    for attr in &mut out.colors {
        let n = extra(attr.domain);
        let src = cap.colors.iter().find(|src| src.name == attr.name && src.domain == attr.domain);
        if let Some(src) = src.filter(|src| src.values.len() == n) {
            attr.values.extend_from_slice(&src.values);
        } else {
            attr.values.resize(attr.values.len() + n, [0.; 4]);
        }
    }

    for layer in &mut out.layers {
        let count = extra(layer.domain);
        let source = cap.layers.iter()
            .find(|src| src.name == layer.name && src.domain == layer.domain && src.data_type == layer.data_type)
            .filter(|src| src.len() == count);
        let mut data = layer.data.to_vec();
        match source {
            Some(source) => data.extend_from_slice(&source.data),
            None => {
                let default = layer.default_element(false);
                data.extend(std::iter::repeat_n(default.as_slice(), count).flatten());
            }
        }
        layer.data = data.into();
    }
    out.positions.extend(cap.positions.iter().map(|&point| offset.transform_point3(Vec3::from(point)).to_array()));
    out.edges.extend(cap.edges.iter().map(|pair| pair.map(|i| i + points as i32)));
    out.corner_verts.extend(cap.corner_verts.iter().map(|i| i + points as i32));
    out.corner_edges.extend(cap.corner_edges.iter().map(|i| i + edges as i32));
    if out.face_offsets.is_empty() { out.face_offsets.push(0); }
    out.face_offsets.extend(cap.face_offsets.iter().skip(1).map(|i| i + corners as i32));
    out.material_indices.resize(faces, 0);
    out.material_indices.extend((0..cap.face_count()).map(|i| cap.material_indices.get(i).copied().unwrap_or(0)));
    out.sharp_face.resize(faces, false);
    out.sharp_face.extend((0..cap.face_count()).map(|i| cap.sharp_face.get(i).copied().unwrap_or(false)));
    out.normals.clear();
    Ok(points..out.positions.len())
}

pub(in crate::blend_bridge::eval) fn apply(
    file: &Blend<'_>, object: &Object, source: &Mesh, array: Array, options: Options,
    nodes: &NodesContext<'_>, budget: &mut usize,
) -> Result<Mesh> {
    let points = source.positions.len();
    let copies = array.count.max(1) as usize;
    let mut caps = options.caps;
    for cap in &mut caps {
        if *cap == object.old { *cap = 0; }
    }
    if caps == [0; 2] && (points == 0 || copies == 1) {
        return Ok(source.clone());
    }
    let distance = array.merge;
    ensure!(distance.is_none_or(|d| d.is_finite() && d >= 0.), "invalid Array weld distance");
    let has_scale = [array.object.x_axis, array.object.y_axis, array.object.z_axis]
        .iter().any(|axis| axis.truncate().length() != 1.0);
    let cage = original_cage(source)?;
    let mut expanded = if points == 0 || copies == 1 {
        cage.into_owned()
    } else {
        repeat::array_unmerged(&cage, Array { merge: None, ..array.clone() }, options.uv_offset, budget)?
            .context("invalid Array expansion")?
    };

    let mut cap_ranges = [0..0, 0..0];
    if caps != [0; 2] {
        let bounds = if array.relative == Vec3::ZERO { Vec3::ZERO }
            else { modifiers::bounds_size(source).context("invalid Array bounds")? };
        let step = Mat4::from_translation(array.constant + array.relative * bounds) * array.object;
        for (index, cap) in caps.into_iter().enumerate().filter(|(_, cap)| *cap != 0) {
            let push_owner = !nodes.active.borrow().contains(&object.old);
            if push_owner { nodes.active.borrow_mut().push(object.old); }
            let cap_mesh = target_mesh(file, cap, budget, nodes);
            if push_owner { nodes.active.borrow_mut().pop(); }
            let mut cap_mesh = cap_mesh?;
            if !expanded.layers.is_empty() && cap_mesh.layers.is_empty()
                && file.get(cap_mesh.old).is_some_and(|v| v.ty() == "Mesh")
            {
                cap_mesh.layers = file.attribute_layers(&cap_mesh)?;
            }
            let transform = if index == 0 {
                step.inverse()
            } else {
                (0..copies).fold(Mat4::IDENTITY, |matrix, _| matrix * step)
            };
            ensure!(transform.is_finite(), "invalid Array cap transform");
            if !cap_mesh.positions.is_empty() {
                cap_ranges[index] = append_cap(&mut expanded, &cap_mesh, transform, budget)?;
            }
        }
    }
    expanded.old = source.old;
    if expanded.name.is_empty() {
        expanded.name.clone_from(&source.name);
    }
    let positions = &expanded.positions;
    ensure!(positions.iter().flatten().all(|v| v.is_finite()), "invalid Array positions");
    let Some(distance) = distance else {
        return Ok(expanded);
    };
    let mut map = vec![-1; positions.len()];
    let mut sorted_targets = Vec::with_capacity(points);
    let mut sorted_sources = Vec::with_capacity(points);
    let limit_sq = distance * distance;
    for copy in 1..copies {
        let first = copy * points;
        let previous = first - points;
        if copy >= 2 && !has_scale {
            // Rigid offsets reuse the preceding seam map when the inherited
            // target remains within tolerance.
            for i in first..first + points {
                let target = map[i - points];
                if target != -1 {
                    map[i] = follow_close(positions, &map, i, target as usize + points, limit_sq);
                }
            }
        } else {
            match_chunks(positions, &mut map, first..first + points, previous..first, distance,
                &mut sorted_targets, &mut sorted_sources);
        }
    }
    let last = (copies - 1) * points;
    if options.merge_ends && copies > 1 {
        match_chunks(positions, &mut map, 0..points, last..last + points, distance,
            &mut sorted_targets, &mut sorted_sources);
    }
    for (source, target) in cap_ranges.into_iter().zip([0..points, last..last + points]) {
        if !source.is_empty() {
            match_chunks(positions, &mut map, source, target, distance,
                &mut sorted_targets, &mut sorted_sources);
        }
    }
    let mut removed = false;
    for i in 0..map.len() {
        let mut root = i;
        while map[root] != -1 && map[root] as usize != root {
            root = map[root] as usize;
        }
        map[i] = root as i32;
        removed |= root != i;
    }
    if removed {
        // Material indices remain in the modifier owner's slot index space.
        let slots: Vec<_> = (0..object.material_slots.len() as u64).collect();
        if let Some(mut welded) = gn_merge::weld_array_targets(file, &expanded, &slots, map)? {
            welded.old = source.old;
            welded.name.clone_from(&source.name);
            return Ok(welded);
        }
    }
    Ok(expanded)
}
