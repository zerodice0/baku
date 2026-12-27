use super::{Handle, MeshAttributeDomain as Domain, MeshAttributeType as Type, MeshAttributeValues as Values, NativeEngine, Result, ShimError};
use std::collections::{HashMap, HashSet};

fn put_weight(row: &mut Vec<(u32, f32)>, group: usize, weight: f32) -> bool {
    let group = group as u32;
    if let Some(i) = row.iter().position(|&(g, _)| g == group) {
        if weight <= 0.0 { row.swap_remove(i); return true; }
        if row[i].1 != weight { row[i].1 = weight; return true; }
    } else if weight > 0.0 {
        row.push((group, weight));
        return true;
    }
    false
}

impl NativeEngine {
    fn bone_group_names(&self, object: Handle, selected: bool) -> Result<HashSet<String>> {
        let mut names = HashSet::new();
        let row = self.value(object)?;
        let mut rigs = row.list("modifiers").filter(|m| m.ty() == "ArmatureModifierData")
            .filter_map(|m| m.follow("object")).collect::<Vec<_>>();
        if let Some(parent) = row.follow("parent").filter(|p| p.int("type") == 25 && row.int("partype") & 15 == 4) {
            rigs.push(parent);
        }
        if selected { rigs.retain(|rig| rig.int("mode") == 64); }
        for rig in rigs {
            let Some(armature) = rig.follow("data") else { continue; };
            let mut bones = armature.list("bonebase").collect::<Vec<_>>();
            while let Some(bone) = bones.pop() {
                let flags = bone.int("flag");
                if if selected { flags & 1 != 0 } else { flags & (1 << 12) == 0 } {
                    names.insert(bone.string("name").to_owned());
                }
                bones.extend(bone.list("childbase"));
            }
        }
        Ok(names)
    }

    pub fn object_smooth_group_weights(&mut self, object: Handle, group: &str, factor: f32, iterations: usize, expand: f32) -> Result<bool> {
        let groups = self.collection_items(object, "vertex_groups")?;
        if groups.is_empty() { return Ok(false); }
        let armature_names = if group.starts_with("BONE_") { self.bone_group_names(object, group == "BONE_SELECT")? } else { HashSet::new() };
        let active = self.vertex_group_active_index(object)? as usize;
        let mut valid = Vec::with_capacity(groups.len());
        for (index, h) in groups.into_iter().enumerate() {
            let row = self.value(h)?;
            let included = match group {
                "ACTIVE" => index == active,
                "BONE_DEFORM_OFF" => !armature_names.contains(row.string("name")),
                "BONE_SELECT" | "BONE_DEFORM" => armature_names.contains(row.string("name")),
                _ => true,
            };
            valid.push(included && row.int("flag") & 1 == 0);
        }
        if !valid.contains(&true) { return Ok(true); }
        let row = self.value(object)?;
        let mesh = row.follow("data").ok_or_else(|| ShimError::missing("mesh data"))?;
        let use_selection = row.int("mode") == 1 || mesh.int("editflag") & ((1 << 3) | (1 << 5)) != 0;
        let mirror = mesh.int("symmetry") & 1 != 0;
        let mirror_topology = mesh.int("editflag") & (1 << 4) != 0;
        let mut geometry = self.mesh_read(object)?;
        let n = geometry.positions.len();
        if geometry.weights.is_empty() { return Ok(true); }
        let selection = if use_selection || mirror { Some(self.mesh_edit_selection(object)?) } else { None };
        let visible = |i: usize| !use_selection || selection.as_ref().is_none_or(|s| s.hidden[0][i] == 0);
        let selected = |i: usize| !use_selection || selection.as_ref().is_some_and(|s| s.flags[0][i] != 0);
        let mut offsets = vec![0usize; n + 1];
        for &[a, b] in &geometry.edges {
            if visible(b as usize) { offsets[a as usize + 1] += 1; }
            if visible(a as usize) && a != b { offsets[b as usize + 1] += 1; }
        }
        for i in 0..n { offsets[i + 1] += offsets[i]; }
        let mut neighbors = vec![0; offsets[n]];
        {
            let mut next = offsets[..n].to_vec();
            for &[a, b] in &geometry.edges {
                let (a, b) = (a as usize, b as usize);
                if visible(b) { neighbors[next[a]] = b; next[a] += 1; }
                if visible(a) && a != b { neighbors[next[b]] = a; next[b] += 1; }
            }
        }
        let smooth = (0..n).filter(|&i| selected(i) && offsets[i] != offsets[i + 1]).collect::<Vec<_>>();
        let mut previous = vec![0.0; n];
        let mut current = vec![0.0; n];
        let mut changed = false;
        let amount = expand.abs();
        let remaining = 1.0 - amount;
        for (group, _) in valid.iter().enumerate().filter(|&(_, &valid)| valid) {
            for (p, row) in previous.iter_mut().zip(&geometry.weights) {
                *p = row.iter().find_map(|&(g, w)| (g as usize == group).then_some(w)).unwrap_or(0.0);
            }
            current.copy_from_slice(&previous);
            for _ in 0..iterations {
                for &vertex in &smooth {
                    let center = previous[vertex];
                    let mut weights = 0.0;
                    let mut total = 0.0;
                    for &other in &neighbors[offsets[vertex]..offsets[vertex + 1]] {
                        let other = previous[other];
                        if expand > 0.0 && other < center || expand < 0.0 && other > center {
                            weights += (center * amount + other * remaining) * remaining;
                            total += remaining;
                        } else {
                            weights += other;
                            total += 1.0;
                        }
                    }
                    if total != 0.0 {
                        current[vertex] = (center * (1.0 - factor) + weights / total * factor).clamp(0.0, 1.0);
                    }
                }
                std::mem::swap(&mut previous, &mut current);
            }
            for (row, &weight) in geometry.weights.iter_mut().zip(&previous) {
                changed |= put_weight(row, group, weight);
            }
        }
        if mirror && let Some(selection) = selection {
            let map = if mirror_topology { mirror_topology_map(&geometry.positions, &geometry.edges) } else { spatial_mirror_map(&geometry.positions) };
            let groups = self.mirrored_vertex_groups(object)?;
            let mut selected = (0..n).map(|i| selection.flags[0][i] != 0 && selection.hidden[0][i] == 0).collect::<Vec<_>>();
            let mut scratch = Vec::new();
            for source in 0..n {
                if !selected[source] { continue; }
                let Some(target) = map[source] else { continue; };
                scratch.clear();
                for (index, &enabled) in valid.iter().enumerate() {
                    if enabled {
                        let weight = geometry.weights[source].iter().find_map(|&(g, w)| (g as usize == index).then_some(w)).unwrap_or(0.0);
                        scratch.push((groups[index] as usize, weight));
                    }
                }
                for &(group, weight) in &scratch { changed |= put_weight(&mut geometry.weights[target], group, weight); }
                selected[target] = true;
            }
        }
        if changed { self.replace_object_weights(object, &geometry.weights)?; }
        Ok(true)
    }

    pub fn object_transfer_data_layout(&mut self, source: Handle, target: Handle, mask: i64, from: [i64; 4], to: [i64; 4], delete: bool) -> Result<()> {
        if mask == 0 || source == target { return Ok(()); }
        let source_mesh = self.ptr(source, "data")?.ok_or_else(|| ShimError::missing("source mesh"))?;
        let target_mesh = self.ptr(target, "data")?.ok_or_else(|| ShimError::missing("target mesh"))?;
        if source_mesh == target_mesh { return Ok(()); }
        if mask & 1 != 0 {
            let src = self.mesh_vertex_group_names(source)?;
            let dst = self.mesh_vertex_group_names(target)?;
            let sources = if from[0] == -1 {
                let index = self.vertex_group_active_index(source)?;
                if index >= 0 { vec![index as usize] } else { Vec::new() }
            } else if from[0] >= 0 {
                ((from[0] as usize) < src.len()).then_some(from[0] as usize).into_iter().collect()
            } else if matches!(from[0], -257 | -258) {
                let selected = self.bone_group_names(source, from[0] == -257)?;
                src.iter().enumerate().filter_map(|(i, name)| selected.contains(name).then_some(i)).collect()
            } else { (0..src.len()).collect() };
            let active = self.vertex_group_active_index(target)?;
            let single = from[0] >= -1;
            let remove = match to[0] {
                _ if delete && src.is_empty() => dst.clone(),
                -2 if delete && !single => dst.iter().filter(|name| !src.contains(name)).cloned().collect(),
                -3 if delete && !single => dst.iter().skip(sources.last().map_or(0, |i| i + 1)).cloned().collect(),
                _ => Vec::new(),
            };
            if !remove.is_empty() { self.vertex_groups_remove(target, &remove, false)?; }
            match to[0] {
                -1 if single && active < 0 => {
                    if let Some(&i) = sources.first() { self.vertex_group_new(target, &src[i])?; }
                }
                -2 => {
                    for i in sources {
                        if !dst.contains(&src[i]) { self.vertex_group_new(target, &src[i])?; }
                    }
                }
                -3 if !single => {
                    for _ in dst.len()..sources.last().map_or(0, |i| i + 1) { self.vertex_group_new(target, "Group")?; }
                }
                _ => (),
            }
        }
        if mask == 1 { return Ok(()); }
        let source_row = self.evaluated_value(source_mesh)?;
        let mut source_attrs = Self::mesh_attributes_from_data(source_row)?;
        let Some(evaluated) = self.object_polygon_columns(source, true, &mut Vec::new(), None)? else { return Ok(()); };
        if !evaluated.authored {
            for a in &evaluated.mesh.float2_attributes {
                let domain = a.domain.as_str();
                if !source_attrs.iter().any(|info| info.name == a.name && info.domain == domain) {
                    source_attrs.push(super::MeshAttributeInfo { name: a.name.clone(), domain, data_type: "FLOAT2", len: a.values.len() });
                }
            }
            for a in &evaluated.mesh.colors {
                let domain = a.domain.as_str();
                if !source_attrs.iter().any(|info| info.name == a.name && info.domain == domain) {
                    source_attrs.push(super::MeshAttributeInfo { name: a.name.clone(), domain, data_type: "FLOAT_COLOR", len: a.values.len() });
                }
            }
        }
        let uv_names = [source_row.string("active_uv_map_attribute"), source_row.string("default_uv_map_attribute")].map(str::to_owned);
        let color_names = [source_row.string("active_color_attribute"), source_row.string("default_color_attribute")].map(str::to_owned);
        let destination_attrs = self.mesh_attributes(target_mesh)?;
        let kinds: &[(i64, &str, &str, &str)] = &[
            (1 << 2, "skin_modifier_radius", "POINT", "FLOAT2"), (1 << 3, "bevel_weight_vert", "POINT", "FLOAT"),
            (1 << 8, "sharp_edge", "EDGE", "BOOLEAN"), (1 << 9, "uv_seam", "EDGE", "BOOLEAN"),
            (1 << 10, "crease_edge", "EDGE", "FLOAT"), (1 << 11, "bevel_weight_edge", "EDGE", "FLOAT"),
            (1 << 12, "freestyle_edge", "EDGE", "BOOLEAN"), (1 << 25, "sharp_face", "FACE", "BOOLEAN"),
            (1 << 26, "freestyle_face", "FACE", "BOOLEAN"),
        ];
        for &(bit, name, domain, kind) in kinds {
            if mask & bit == 0 { continue; }
            let source_has = source_attrs.iter().any(|a| a.name == name && a.domain == domain && a.data_type == kind);
            let destination_has = destination_attrs.iter().any(|a| a.name == name);
            if source_has && !destination_has { self.create_layout_attribute(target_mesh, name, domain, kind)?; }
            else if delete && !source_has && destination_has { self.mesh_attribute_remove(target_mesh, name)?; }
        }
        for (bit, index, domain, kind) in [
            (1 << 16, 2, "POINT", "FLOAT_COLOR"), (1 << 27, 2, "POINT", "BYTE_COLOR"),
            (1 << 24, 1, "CORNER", "FLOAT2"), (1 << 28, 3, "CORNER", "FLOAT_COLOR"), (1 << 29, 3, "CORNER", "BYTE_COLOR"),
        ] {
            if mask & bit == 0 { continue; }
            let src = source_attrs.iter().filter(|a| a.domain == domain && a.data_type == kind).map(|a| a.name.clone()).collect::<Vec<_>>();
            let current_attrs = self.mesh_attributes(target_mesh)?;
            let dst = current_attrs.iter().filter(|a| a.domain == domain && a.data_type == kind).map(|a| a.name.clone()).collect::<Vec<_>>();
            if src.is_empty() {
                if delete && from[index] == -2 {
                    for name in dst { self.mesh_attribute_remove(target_mesh, &name)?; }
                }
                continue;
            }
            let (fields, names) = if kind == "FLOAT2" { (["active_uv_map_attribute", "default_uv_map_attribute"], &uv_names) }
                else { (["active_color_attribute", "default_color_attribute"], &color_names) };
            let dst_row = self.value(target_mesh)?;
            let was_unset = fields.map(|field| dst_row.string(field).is_empty());
            let field = fields[0];
            let source_index = src.iter().position(|name| name == &names[0]);
            let dest_name = dst_row.string(field);
            let dest_index = dst.iter().position(|name| name == dest_name).map_or(if dest_name.is_empty() { -1 } else { 0 }, |i| i as i32);
            let selected = match from[index] {
                -1 => source_index.into_iter().collect(),
                -2 => (0..src.len()).collect(),
                i if i >= 0 && (i as usize) < src.len() => vec![i as usize],
                _ => Vec::new(),
            };
            let (add, remove) = layout_names(&src, &dst, &selected, from[index], to[index], dest_index, delete);
            for name in add {
                if !current_attrs.iter().any(|a| a.name == name) { self.create_layout_attribute(target_mesh, &name, domain, kind)?; }
            }
            for name in remove { self.mesh_attribute_remove(target_mesh, &name)?; }
            if (!selected.is_empty() || from[index] == -2) && was_unset.contains(&true) {
                let applies = |a: &super::MeshAttributeInfo| if kind == "FLOAT2" {
                    a.domain == "CORNER" && a.data_type == "FLOAT2"
                } else {
                    matches!(a.domain, "CORNER" | "POINT") && matches!(a.data_type, "FLOAT_COLOR" | "BYTE_COLOR")
                };
                let attrs = self.mesh_attributes(target_mesh)?;
                for i in 0..2 {
                    let name = &names[i];
                    if was_unset[i] && source_attrs.iter().any(|a| applies(a) && &a.name == name) {
                        if let Some(a) = attrs.iter().find(|a| applies(a) && &a.name == name).or_else(|| attrs.iter().find(|a| applies(a))) {
                            self.set_str(target_mesh, fields[i], &a.name)?;
                        }
                    }
                }
            }
        }
        Ok(())
    }

    fn create_layout_attribute(&mut self, mesh: Handle, name: &str, domain: &str, ty: &str) -> Result<()> {
        let domain = Domain::from_name(domain).ok_or_else(|| ShimError::invalid("invalid layer domain"))?;
        let ty = Type::from_name(ty).ok_or_else(|| ShimError::invalid("invalid layer type"))?;
        let n = self.mesh_attribute_domain_count(mesh, domain)?;
        match ty {
            Type::Bool => self.mesh_attribute_set(mesh, name, domain, ty, Values::Ints(&vec![0; n])),
            Type::ByteColor => self.mesh_attribute_set(mesh, name, domain, ty, Values::Bytes(&[0u8, 0, 0, 255].repeat(n))),
            Type::FloatColor => self.mesh_attribute_set(mesh, name, domain, ty, Values::Floats(&[0.0, 0.0, 0.0, 1.0].repeat(n))),
            _ => self.mesh_attribute_set(mesh, name, domain, ty, Values::Floats(&vec![0.0; n * ty.width()])),
        }
    }
}

fn layout_names(src: &[String], dst: &[String], selected: &[usize], from: i64, to: i64, active_dst: i32, exact: bool) -> (Vec<String>, Vec<String>) {
    let single = from >= -1;
    let mut add = Vec::new();
    let mut remove = Vec::new();
    match to {
        -1 if single && active_dst < 0 => add.extend(selected.iter().take(1).map(|&i| src[i].clone())),
        -2 => {
            add.extend(selected.iter().rev().map(|&i| &src[i]).filter(|name| !dst.contains(name)).cloned());
            if exact && !single {
                remove.extend(dst.iter().filter(|name| selected.iter().any(|&i| &src[i] == *name)).cloned());
            }
        }
        -3 => {
            let n = selected.last().map_or(0, |i| i + 1);
            if n > dst.len() { add.extend_from_slice(&src[dst.len()..n]); }
            if exact && !single && dst.len() > n { remove.extend_from_slice(&dst[n..]); }
        }
        _ => (),
    }
    (add, remove)
}

fn spatial_mirror_map(positions: &[[f32; 3]]) -> Vec<Option<usize>> {
    const EPSILON: f32 = 0.00002;
    let cell = |point: [f32; 3]| point.map(|p| (p / EPSILON).floor() as i64);
    let mut cells = HashMap::<_, Vec<usize>>::new();
    for (i, &point) in positions.iter().enumerate() { cells.entry(cell(point)).or_default().push(i); }
    positions.iter().map(|&[x,y,z]| {
        let p = glam::Vec3::new(-x,y,z);
        let [a,b,c] = cell(p.to_array());
        let mut best = None;
        let mut distance = EPSILON * EPSILON;
        for x in -1..=1i64 { for y in -1..=1i64 { for z in -1..=1i64 {
            if let Some(indices) = cells.get(&[a.saturating_add(x), b.saturating_add(y), c.saturating_add(z)]) {
                for &i in indices {
                    let d = p.distance_squared(glam::Vec3::from_array(positions[i]));
                    if d < distance { distance = d; best = Some(i); }
                }
            }
        } } }
        best
    }).collect()
}

fn mirror_topology_map(positions: &[[f32; 3]], edges: &[[i32; 2]]) -> Vec<Option<usize>> {
    let mut groups = vec![0u64; positions.len()];
    for &[a, b] in edges { groups[a as usize] += 1; groups[b as usize] += 1; }
    let mut next = vec![0u64; positions.len()];
    loop {
        let old_count = groups.iter().copied().collect::<HashSet<_>>().len();
        next.copy_from_slice(&groups);
        for &[a,b] in edges {
            next[a as usize] = next[a as usize].wrapping_add(groups[b as usize].wrapping_mul(31));
            next[b as usize] = next[b as usize].wrapping_add(groups[a as usize].wrapping_mul(31));
        }
        let new_count = next.iter().copied().collect::<HashSet<_>>().len();
        std::mem::swap(&mut next, &mut groups);
        if new_count <= old_count { break; }
    }
    let mut classes = HashMap::<_, Vec<usize>>::new();
    for (i, group) in groups.into_iter().enumerate() { classes.entry(group).or_default().push(i); }
    let mut partners = vec![None; positions.len()];
    for vertices in classes.values() {
        match *vertices.as_slice() {
            [a] => partners[a] = Some(a),
            [a,b] => { partners[a] = Some(b); partners[b] = Some(a); },
            _ => (),
        }
    }
    partners
}
