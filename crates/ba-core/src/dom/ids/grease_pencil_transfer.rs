use super::*;
use crate::dom::render::grease_pencil::{entity_matrix, record_transform};
use glam::{Mat4, Vec3};
use std::collections::{BTreeSet, HashMap};

pub(super) fn clone_layer_drawings(
    e: &mut Edit<'_>,
    src: Value<'_>,
    dst: Key,
    mat: &[usize],
    transform: Mat4,
    indices: &BTreeSet<i32>,
    table: &mut Vec<u64>,
) -> Result<HashMap<i32, i32>> {
    let mut map = HashMap::new();
    for &i in indices {
        if table.len() >= gp::MAX_RECORDS {
            return Err(ShimError::range("Grease Pencil join drawing budget"));
        }
        let d = gp::drawing_at(src, i)
            .ok_or_else(|| ShimError::missing("Grease Pencil join drawing"))?;
        if d.ty() != gp::DRAWING {
            return Err(ShimError::unsupported(
                "Grease Pencil join drawing references",
            ));
        }
        let new = new_drawing(e, dst.owner, None)?;
        let offsets = gp::offsets(d)
            .ok_or_else(|| ShimError::range("invalid Grease Pencil join drawing offsets"))?;
        write_offsets(e, new, &offsets)?;
        let (pts, curves) =
            gp::counts(d).ok_or_else(|| ShimError::range("Grease Pencil drawing size"))?;
        let groups = grease_pencil_weights::names(d, false);
        if !groups.is_empty() {
            grease_pencil_weights::store(
                e,
                new,
                false,
                &groups,
                &grease_pencil_weights::read(d, false, pts, groups.len()),
            )?;
        }
        let material = |index: usize| mat.get(index).copied().unwrap_or(0) as i32;
        let mut copied_material = false;
        attrs::copy_map(e, d, new, gp::GEOMETRY, |a| {
            if a.name == "material_index" && !mat.is_empty() {
                copied_material = true;
                let bytes = (0..curves)
                    .flat_map(|i| material(a.int(i).unwrap_or(0).max(0) as usize).to_le_bytes())
                    .collect();
                return Ok(Some((curves, bytes)));
            }
            if transform != Mat4::IDENTITY
                && matches!(a.name, "position" | "handle_left" | "handle_right")
            {
                let mut bytes = Vec::with_capacity(pts * 12);
                for p in 0..pts {
                    let xyz = a
                        .float(p)
                        .ok_or_else(|| ShimError::range("invalid Grease Pencil join point"))?;
                    for v in transform.transform_point3(Vec3::from_array(xyz)).to_array() {
                        bytes.extend_from_slice(&v.to_le_bytes());
                    }
                }
                return Ok(Some((pts, bytes)));
            }
            Ok(None)
        })?;
        if !copied_material && material(0) != 0 {
            attrs::store(
                e,
                new,
                gp::GEOMETRY,
                "material_index",
                AttrType(3),
                4,
                curves,
                &material(0).to_le_bytes().repeat(curves),
            )?;
        }
        map.insert(i, table.len() as i32);
        table.push(new.old);
    }
    Ok(map)
}

impl NativeEngine {
    pub fn gp_join_objects(
        &mut self,
        active: Handle,
        selected: &[Handle],
        warnings: &mut Vec<String>,
    ) -> Result<bool> {
        if !selected.contains(&active) {
            return Ok(false);
        }
        let dest = self
            .ptr(active, "data")?
            .ok_or_else(|| ShimError::missing("active Grease Pencil data"))?;
        let (snapshot, side) = self.preview_snapshot_and_sidecar();
        let dst_model = entity_matrix(&side, &snapshot, active.old())
            .ok_or_else(|| ShimError::missing("Grease Pencil target transform"))?;
        let inv = dst_model.inverse();
        if !inv.is_finite() {
            return Err(ShimError::invalid(
                "singular Grease Pencil target transform",
            ));
        }
        let existing = self
            .gp_active_node(dest, false)?
            .or(self.gp_active_node(dest, true)?);
        self.transaction(|e|e.defer_evaluation(|e|{
            let mut destination_materials=e.gp_materials(dest)?;
            let mut sources=HashSet::new();
            for src in selected.iter().copied().filter(|&o|o!=active){
                if !sources.insert(src)||e.value(src)?.int("type")!=30 {continue;}
                let source=e.ptr(src,"data")?.ok_or_else(||ShimError::missing("source Grease Pencil data"))?;
                e.gp_merge_join_animation(src,active,&HashMap::new())?;
                if dest!=source {
                    let name=e.value(src)?.id_name().to_owned();
                    let source_model=entity_matrix(&side,&snapshot,src.old()).ok_or_else(||ShimError::missing("Grease Pencil source transform"))?;
                    let mut material=Vec::new();
                    for m in e.gp_materials(source)?{
                        let slot=if let Some(i)=destination_materials.iter().position(|&p|p==m){i}else{
                            let i=destination_materials.len();e.gp_edit_material(dest,"append",m,0)?;destination_materials.push(m);i
                        };
                        material.push(slot);
                    }
                    let nodes=gp::nodes(root(e.value(source)?)?).into_iter().map(|v|{
                        (v.old(),v.ptr("base.parent"),v.string("base.name").to_owned(),v.ty()==gp::GROUP)
                    }).collect::<Vec<_>>();
                    let mut targets=HashMap::new();
                    let mut ordered=Vec::new();
                    let mut source_names=HashMap::new();
                    for (old,parent,name,group) in nodes {
                        let new=e.gp_add_node(dest,&name,group,targets.get(&parent).copied(),false)?;
                        targets.insert(old,new);source_names.insert(name,new);ordered.push((old,new));
                    }
                    e.edit(|edit|{
                        let d=edit.value(dest.key)?;
                        let mut table=d.pointers("drawing_array").take(d.int("drawing_array_size").clamp(0,gp::MAX_RECORDS as i64) as usize).collect::<Vec<_>>();
                        for &(old,new) in &ordered {
                            let node=edit.file.get(old).ok_or_else(||ShimError::missing("source Grease Pencil layer"))?;
                            edit.int(new.key,"base.flag",node.int("base.flag"))?;
                            edit.floats(new.key,"base.color",&node.floats::<3>("base.color"))?;
                            if node.ty()==gp::GROUP {edit.int(new.key,"color_tag",node.int("color_tag"))?;continue;}
                            for field in ["translation","rotation","scale"]{edit.floats(new.key,field,&node.floats::<3>(field))?;}
                            edit.floats(new.key,"opacity",&[node.float("opacity")])?;
                            edit.int(new.key,"blend_mode",node.int("blend_mode"))?;
                            edit.int(new.key,"active_mask_index",node.int("active_mask_index"))?;
                            for field in ["viewlayername","parsubstr"]{
                                let text=node.string(field);
                                if !text.is_empty(){let p=cname(edit,dest.old(),text)?;edit.ptr(new.key,field,p)?;}
                            }
                            let parent=node.ptr("parent");
                            let lattice=Mat4::from_cols_array(&node.floats("parentinv"));
                            let layer=record_transform(node,"translation","rotation","scale");
                            let transform=if parent!=0&&parent!=src.old()&&parent!=active.old(){
                                edit.ptr(new.key,"parent",parent)?;edit.floats(new.key,"parentinv",&lattice.to_cols_array())?;Mat4::IDENTITY
                            }else{
                                let src_model=if parent==0{source_model}else{entity_matrix(&side,&snapshot,parent).unwrap_or(source_model)*lattice};
                                layer.inverse()*inv*src_model*layer
                            };
                            if !transform.is_finite(){return Err(ShimError::invalid("singular Grease Pencil join layer transform"));}
                            // Clone only drawings belonging to this layer; a shared drawing can
                            // have a different coordinate system in another layer.
                            let original=edit.value(source.key)?;
                            let records=gp::frames(node).collect::<Vec<_>>();
                            let uses=records.iter().filter_map(|r|(r.index>=0).then_some(r.index)).collect::<BTreeSet<_>>();
                            let remap=clone_layer_drawings(edit,original,dest.key,&material,transform,&uses,&mut table)?;
                            let frames=records.into_iter().map(|mut f|{if f.index>=0{f.index=remap[&f.index];}f}).collect::<Vec<_>>();
                            write_frames(edit,new.key,&frames)?;
                            let mut masks=Vec::new();
                            for m in node.list("masks").take(gp::MAX_RECORDS) {
                                let name=m.string("layer_name");
                                let name=source_names.get(name).map(|h|edit.value(h.key).map(|v|v.string("base.name"))).transpose()?.unwrap_or(name);
                                let key=edit.add(dest.old(),gp::MASK,1)?;
                                let text=cname(edit,dest.old(),name)?;
                                edit.ptr(key,"layer_name",text)?;edit.int(key,"flag",m.int("flag"))?;masks.push(key.old);
                            }
                            list(edit,new.key,"masks","",&masks)?;
                        }
                        let address=address_array(edit,dest.old(),&table)?;
                        edit.ptr(dest.key,"drawing_array",address)?;
                        edit.int(dest.key,"drawing_array_size",table.len() as i64)
                    })?;
                    e.gp_merge_join_animation(source,dest,&source_names)?;
                    if !e.modifiers(src)?.is_empty(){warnings.push(format!("Object '{name}': Grease Pencil join transfers original geometry, not source modifiers"));}
                }
                e.remove_object_unlinking(src)?;
            }
            e.gp_set_active(dest,existing)?;
            e.select(&[active],Some(active))?;
            Ok(true)
        }))
    }

    fn gp_layer_locked(&self, layer: Handle) -> Result<bool> {
        let mut node = Some(layer);
        while let Some(n) = node {
            if self.gp_get(n, "lock")?.as_bool() == Some(true) {
                return Ok(true);
            }
            node = self.gp_ptr_get(n, "parent_group")?;
        }
        Ok(false)
    }

    fn gp_used_material_slots(&self, data: Handle) -> Result<BTreeSet<usize>> {
        let v = self.value(data)?;
        let mut used = BTreeSet::new();
        for i in 0..v.int("drawing_array_size").max(0) as i32 {
            let Some(d) = gp::drawing_at(v, i) else {
                continue;
            };
            let Some((_, curves)) = gp::counts(d) else {
                continue;
            };
            let attr = gp::attr(d, gp::GEOMETRY, "material_index");
            used.extend((0..curves).map(|c| attr.and_then(|a| a.int(c)).unwrap_or(0).max(0) as usize));
        }
        Ok(used)
    }

    /// BKE_object_material_remove_unused for a Grease Pencil object with its own data.
    fn gp_remove_unused_slots(&mut self, object: Handle, data: Handle) -> Result<()> {
        let object_value = self.value(object)?;
        let slots = object_value.int("totcol").max(0) as usize;
        let own_table = object_value.ptr("mat") != 0;
        let active = object_value.int("actcol");
        let used = self.gp_used_material_slots(data)?;
        let keep = (0..slots).filter(|i| used.contains(i)).collect::<Vec<_>>();
        if keep.len() == slots {
            return Ok(());
        }
        let materials = self.gp_materials(data)?;
        let kept = keep.iter().map(|&i| materials.get(i).copied().flatten()).collect::<Vec<_>>();
        let v = self.value(data)?;
        let columns = (0..v.int("drawing_array_size").max(0) as i32)
            .filter_map(|i| {
                let d = gp::drawing_at(v, i)?;
                let (_, curves) = gp::counts(d)?;
                let attr = gp::attr(d, gp::GEOMETRY, "material_index")?;
                let values = (0..curves)
                    .flat_map(|c| {
                        let old = attr.int(c).unwrap_or(0).max(0) as usize;
                        (keep.iter().position(|&k| k == old).unwrap_or(0) as i32).to_le_bytes()
                    })
                    .collect::<Vec<_>>();
                Some((d.old(), curves, values))
            })
            .collect::<Vec<_>>();
        self.gp_write_materials(data, &kept)?;
        let removed = (0..active.max(0) as usize).filter(|i| !keep.contains(i)).count() as i64;
        let count = keep.len() as i64;
        self.edit(|e| {
            for (drawing, curves, values) in &columns {
                attrs::store(e, Key::data(data.owner(), *drawing), gp::GEOMETRY, "material_index", AttrType(3), 4, *curves, values)?;
            }
            if own_table {
                crate::dom::shader_slots::keep_object_slots(e, object.old(), &keep)
            } else {
                e.int(object.key, "actcol", (active - removed).clamp(count.min(1), count))
            }
        })
    }

    /// GREASE_PENCIL_OT_separate. Like Blender, every new object is a duplicate of the source,
    /// its duplicated data stays behind unused and it receives its own copy of the data.
    pub fn gp_separate_object(&mut self, object: Handle, mode: &str) -> Result<bool> {
        let source = self
            .ptr(object, "data")?
            .ok_or_else(|| ShimError::missing("Grease Pencil object data"))?;
        let frame = self.frame();
        let layers = self.gp_nodes(source, None, gp::LAYER)?;
        let slots = usize::try_from(self.value(object)?.int("totcol")).unwrap_or(0);
        if layers.is_empty() || mode == "MATERIAL" && slots <= 1 || mode == "LAYER" && layers.len() == 1 {
            return Ok(false);
        }
        let mut jobs = Vec::<(Handle, i32, i32, Vec<usize>, i32)>::new();
        {
            for (layer_index, &layer) in layers.iter().enumerate() {
                if !self.gp_layer_editable(layer)? {
                    continue;
                }
                for (key, output, d) in self.gp_editable_layer_frames(layer, frame)? {
                    let v = self.value(d)?;
                    let offsets = gp::offsets(v)
                        .ok_or_else(|| ShimError::range("Grease Pencil drawing offsets"))?;
                    let mut by_mat = BTreeMap::new();
                    let sel = gp::attr(v, gp::GEOMETRY, ".selection");
                    let mat = gp::attr(v, gp::GEOMETRY, "material_index");
                    for (c, w) in offsets.windows(2).enumerate() {
                        let m = mat.and_then(|v| v.int(c)).unwrap_or(0);
                        if mode == "MATERIAL" && m > 0 {
                            by_mat.entry(m).or_insert_with(Vec::new).push(c);
                        } else if mode == "LAYER" {
                            by_mat
                                .entry(layer_index as i32)
                                .or_insert_with(Vec::new)
                                .push(c);
                        } else if mode == "SELECTED" {
                            for p in (w[0]..w[1]).filter(|&p| gp_point_selection(sel, c, p)) {
                                by_mat.entry(0).or_insert_with(Vec::new).push(p);
                            }
                        }
                    }
                    jobs.extend(
                        by_mat
                            .into_iter()
                            .map(|(m, keep)| (layer, key, output, keep, m)),
                    );
                }
            }
        }
        let keys: BTreeSet<i32> = match mode {
            "MATERIAL" => self
                .gp_used_material_slots(source)?
                .into_iter()
                .filter(|&m| m > 0 && m < slots)
                .map(|m| m as i32)
                .collect(),
            "LAYER" => {
                let mut keys = BTreeSet::new();
                for (i, &layer) in layers.iter().enumerate() {
                    if !self.gp_layer_locked(layer)? {
                        keys.insert(i as i32);
                    }
                }
                keys
            }
            _ if jobs.is_empty() => return Ok(false),
            _ => BTreeSet::from([0]),
        };
        let collections = self.object_collections(object)?;
        let mut selected = self.selected_objects()?;
        let select_copies = selected.contains(&object);
        self.transaction(|e| {
            e.defer_evaluation(|e| {
                let mut outputs = BTreeMap::<i32, (Handle, Handle, Vec<Handle>)>::new();
                for key in keys {
                    let new = e.copy_id(object)?;
                    for &collection in &collections {
                        e.link_object(collection, new)?;
                    }
                    e.set_i32(new, "mode", 0)?;
                    e.copy_id(source)?;
                    let data = e.copy_id(source)?;
                    e.set_ptr(new, "data", Some(data))?;
                    if select_copies {
                        selected.push(new);
                    }
                    outputs.insert(key, (new, data, e.gp_nodes(data, None, gp::LAYER)?));
                }
                {
                    let mut removed = HashMap::<(Handle, i32), HashSet<usize>>::new();
                    for (key, (new, data, copies)) in outputs {
                        for (i, layer) in copies.into_iter().enumerate() {
                            let src = layers[i];
                            let matching = jobs
                                .iter()
                                .filter(|j| j.0 == src && j.4 == key)
                                .collect::<Vec<_>>();
                            // A new object per layer keeps its layer even without strokes.
                            if matching.is_empty() && !(mode == "LAYER" && i as i32 == key) {
                                e.gp_remove_node(layer, false)?;
                                continue;
                            }
                            let remove = gp::frames(e.value(layer)?)
                                .filter(|k| {
                                    k.index >= 0 && !matching.iter().any(|j| j.1 == k.number)
                                })
                                .map(|k| k.number)
                                .collect::<Vec<_>>();
                            for f in remove {
                                e.gp_edit_frame(layer, "remove", f, 0, false)?;
                            }
                            let mut frames = gp::frames(e.value(layer)?)
                                .filter(|f| f.index >= 0)
                                .collect::<Vec<_>>();
                            for &(_, number, output, ref indices, _) in matching {
                                let d = e
                                    .gp_frame_drawing(layer, number)?
                                    .ok_or_else(|| ShimError::missing("separated drawing"))?;
                                e.edit(|e| {
                                    subset(e, d.key, mode == "SELECTED", false, |i| {
                                        indices.binary_search(&i).is_ok()
                                    })
                                })?;
                                removed.entry((src, number)).or_default().extend(indices);
                                if let Some(f) = frames.iter_mut().find(|f| f.number == number) {
                                    f.number = output;
                                    f.flag = 2;
                                    f.kind = 0;
                                }
                            }
                            frames.sort_unstable_by_key(|f| f.number);
                            e.edit(|edit| write_frames(edit, layer.key, &frames))?;
                        }
                        e.gp_remove_unused_slots(new, data)?;
                    }
                    for ((layer, f), remove) in removed {
                        let d = e
                            .gp_frame_drawing(layer, f)?
                            .ok_or_else(|| ShimError::missing("source drawing"))?;
                        e.edit(|e| {
                            subset(e, d.key, mode == "SELECTED", true, |i| !remove.contains(&i))
                        })?;
                    }
                }
                if select_copies {
                    e.select(&selected, Some(object))?;
                }
                Ok(true)
            })
        })
    }
}

use std::collections::BTreeMap;

pub(super) fn subset(
    e: &mut Edit<'_>,
    id: Key,
    select_points: bool,
    split: bool,
    keep: impl Fn(usize) -> bool,
) -> Result<()> {
    let v = e.value(id)?;
    let offsets = gp::offsets(v).ok_or_else(|| ShimError::range("Grease Pencil subset offsets"))?;
    let mut points = Vec::new();
    let mut curves = Vec::new();
    let mut target = vec![0];
    let mut cycles = Vec::new();
    for (i, w) in offsets.windows(2).enumerate() {
        let cyclic = gp::attr(v, gp::GEOMETRY, "cyclic")
            .and_then(|a| a.int(i))
            .unwrap_or(0)
            != 0;
        if !select_points {
            if keep(i) {
                points.extend(w[0]..w[1]);
                curves.push(i);
                target.push(points.len());
                cycles.push(cyclic as u8);
            }
            continue;
        }
        let mut add = |p| points.push(p);
        let n = w[1] - w[0];
        let first = if split && cyclic {
            (w[0]..w[1]).find(|&p| !keep(p)).map_or(0, |p| p - w[0] + 1)
        } else {
            0
        };
        if split {
            for j in 0..n {
                let p = w[0] + (j + first) % n;
                if keep(p) {
                    points.push(p);
                } else if points.len() != *target.last().unwrap() {
                    target.push(points.len());
                    curves.push(i);
                    cycles.push(0);
                }
            }
        } else {
            for p in (w[0]..w[1]).filter(|&p| keep(p)) {
                add(p);
            }
        }
        if points.len() != *target.last().unwrap() {
            cycles.push((cyclic && points.len() - target.last().unwrap() == n) as u8);
            curves.push(i);
            target.push(points.len());
        }
    }
    for a in gp::attributes(v, gp::GEOMETRY).filter(|a| !select_points || a.name != "cyclic") {
        let map = if a.domain == 0 {
            &points
        } else if a.domain == 4 {
            &curves
        } else {
            continue;
        };
        let width = a.kind.size().filter(|&n| n > 0).ok_or_else(|| {
            ShimError::unsupported(format!("Grease Pencil attribute type {}", a.kind.name()))
        })?;
        let mut bytes = Vec::with_capacity(map.len() * width);
        for &i in map {
            bytes.extend_from_slice(
                a.element(i)
                    .ok_or_else(|| ShimError::range("truncated drawing attribute"))?,
            );
        }
        attrs::store(
            e,
            id,
            gp::GEOMETRY,
            a.name,
            a.kind,
            a.domain,
            map.len(),
            &bytes,
        )?;
    }
    let names = grease_pencil_weights::names(v, false);
    if !names.is_empty() {
        let source = grease_pencil_weights::read(v, false, *offsets.last().unwrap(), names.len());
        let dest = points
            .iter()
            .map(|&p| source[p].clone())
            .collect::<Vec<_>>();
        grease_pencil_weights::store(e, id, false, &names, &dest)?;
    }
    if select_points {
        attrs::store(
            e,
            id,
            gp::GEOMETRY,
            "cyclic",
            AttrType(0),
            4,
            cycles.len(),
            &cycles,
        )?;
    }
    write_offsets(e, id, &target)
}
