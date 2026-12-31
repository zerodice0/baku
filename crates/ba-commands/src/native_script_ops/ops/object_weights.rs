use super::{Op, Rna, Targets, choice, count, number, object_author::{flag, require_active, text}, object_edit::editable_selection};
use ba_core::dom::{Handle, NativeEngine, ShimError, spatial_mirror_vertices, topology_mirror_vertices};
use serde_json::{Map, Value};

macro_rules! group {
    ($id:literal, $keys:expr, $poll:ident, $run:expr) => {
        Op { id: concat!("object.vertex_group_", $id), keys: $keys, poll: $poll, run: $run }
    };
}

pub(super) const OPS: &[Op] = &[
    group!("add", &[], groups_supported, |e, _, t, _| {
        e.vertex_group_new(require_active(e, t)?, "Group")?;
        Ok("FINISHED")
    }),
    group!("assign", &[], group_edit, |e, _, t, _| assign(e, t, false)),
    group!("assign_new", &[], points_edit, |e, _, t, _| assign(e, t, true)),
    group!("copy", &[], has_group, |e, _, t, _| copy(e, t)),
    group!("copy_to_selected", &[], has_group, |e, _, t, _| copy_to_selected(e, t)),
    group!("clean", &["group_select_mode", "limit", "keep_single"], has_group, |e, a, t, _| filter_weights(e, a, t, "CLEAN")),
    group!("levels", &["group_select_mode", "offset", "gain"], has_group, |e, a, t, _| filter_weights(e, a, t, "LEVELS")),
    group!("limit_total", &["group_select_mode", "limit"], has_group, |e, a, t, _| filter_weights(e, a, t, "LIMIT")),
    group!("quantize", &["group_select_mode", "steps"], has_group, |e, a, t, _| filter_weights(e, a, t, "QUANTIZE")),
    group!("move", &["direction"], has_group, |e, a, t, _| move_group(e, a, t)),
    group!("set_active", &["group"], has_group, |e, a, t, _| set_active_group(e, a, t)),
    group!("deselect", &[], points_edit, |e, _, t, _| select(e, t, false)),
    group!("select", &[], points_edit, |e, _, t, _| select(e, t, true)),
    group!("invert", &["group_select_mode", "auto_assign", "auto_remove"], has_group, |e, a, t, _| transform(e, a, t, "INVERT")),
    group!("lock", &["action", "mask"], has_group, |e, a, t, _| lock(e, a, t)),
    group!("mirror", &["mirror_weights", "flip_group_names", "all_groups", "use_topology"], has_group, |e, a, t, _| mirror(e, a, t)),
    group!("normalize", &[], has_group, |e, a, t, _| transform(e, a, t, "NORMALIZE")),
    group!("normalize_all", &["group_select_mode", "lock_active"], has_group, |e, a, t, _| transform(e, a, t, "NORMALIZE_ALL")),
    group!("smooth", &["group_select_mode", "factor", "repeat", "expand"], smooth_poll, |e, a, t, _| smooth(e, a, t)),
    group!("remove", &["all", "all_unlocked"], has_group, |e, a, t, _| remove(e, a, t)),
    group!("remove_from", &["use_all_groups", "use_all_verts"], remove_from_poll, |e, a, t, _| remove_from(e, a, t)),
    group!("sort", &["sort_type"], has_group, |e, a, t, _| sort(e, a, t)),
    Op { id: "object.vertex_weight_copy", keys: &[], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Copy) },
    Op { id: "object.vertex_weight_delete", keys: &["weight_group"], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Delete) },
    Op { id: "object.vertex_weight_normalize_active_vertex", keys: &[], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Normalize) },
    Op { id: "object.vertex_weight_paste", keys: &["weight_group"], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Paste) },
    Op { id: "object.vertex_weight_set_active", keys: &["weight_group"], poll: vertex_mask, run: |e, a, t, _| edit_weights(e, a, t, WeightEdit::Active) },
];

fn mesh(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| v.int("type") == 1 && v.ptr("id.lib") == 0))
}
fn mesh_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool { mode == "EDIT" && mesh(e, t, mode) }
fn has_group(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && t.active(e).is_some_and(|ob| e.vertex_group_active_index(ob).is_ok_and(|i| i >= 0))
}
fn group_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool { mode == "EDIT" && has_group(e, t, mode) }
fn groups_supported(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| matches!(v.int("type"), 1 | 22 | 30) && v.ptr("id.lib") == 0))
}
/// Meshes and lattices in edit mode, with or without vertex groups.
fn points_edit(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && t.active(e).is_some_and(|ob| e.value(ob).is_ok_and(|v| matches!(v.int("type"), 1 | 22) && v.ptr("id.lib") == 0))
}

fn remove_from_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let Some(object)=t.active(e) else{return false;};
    let Ok(v)=e.value(object) else{return false;};
    if v.ptr("id.lib")!=0||v.ptr("id.override_library")!=0||!matches!(v.int("type"),1|22|30) {return false;}
    let Some(data)=v.follow("data")else{return false;};
    if data.ptr("id.lib")!=0||data.ptr("id.override_library")!=0{return false;}
    let mode=v.int("mode");
    if mode&1==0 && !(mode&8!=0 && v.int("type")==1 && data.int("editflag")&40==32)
    {
        return false;
    }
    active_group(e,object).ok().is_none_or(|(_,g)|e.value(g).is_ok_and(|v|v.int("flag")&1==0))
}

fn remove_from(e:&mut NativeEngine,a:&Map<String,Value>,t:&Targets)->Rna<&'static str>{
    let object=require_active(e,t)?;
    let all=flag(a,"use_all_groups",false)?;
    let selected_only=all||!flag(a,"use_all_verts",false)?;
    let groups=e.collection_items(object,"vertex_groups")?;
    let active=e.vertex_group_active_index(object)?.try_into().ok().filter(|&i:&usize|i<groups.len());
    if !all&&active.is_none(){return Ok("CANCELLED");}
    let object_value=e.value(object)?;
    if object_value.int("type")==30 {
        let data=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("Grease Pencil data"))?;
        let names=groups.into_iter().enumerate().filter(|(i,_)|all||Some(*i)==active)
            .map(|(_,g)|e.value(g).map(|value|value.string("name").to_owned())).collect::<Rna<Vec<_>>>()?;
        e.gp_clear_vertex_weights(data,t.scene(e)?,&names,selected_only)?;
        return Ok("FINISHED");
    }
    if object_value.int("type")==22 {
        let data=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("lattice data"))?;
        return Ok(if !groups.is_empty()&&e.lattice_clear_vertex_weights(data,active.filter(|_|!all),selected_only)? {
            "FINISHED"
        } else {"CANCELLED"});
    }
    let selection=if selected_only {
        if object_value.int("mode")==1 {let [points,..]=e.mesh_edit_selection(object)?.flags;Some(points)}
        else{Some(e.mesh_stored_point_selection(object)?)}
    }else{None};
    let mesh=e.mesh_read(object)?;
    let mut rows = mesh.weights.to_rows();
    let mut visited=false;
    for (i,row) in rows.iter_mut().enumerate() {
        if row.is_empty()||selection.as_ref().is_some_and(|s|s[i]==0){continue;}
        visited=true;
        if all{row.clear();}else{row.retain(|(g,_)|Some(*g as usize)!=active);}
    }
    if !visited{return Ok("CANCELLED");}
    e.replace_object_weights(object,&rows)?;
    Ok("FINISHED")
}

fn vertex_mask(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mesh(e, t, mode) && (mode == "EDIT" || mode == "WEIGHT_PAINT" && t.active(e).is_some_and(|ob| {
        e.value(ob).is_ok_and(|v| v.follow("data").is_some_and(|m| m.int("editflag") & (1 << 5) != 0))
    }))
}

fn smooth_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "EDIT" | "WEIGHT_PAINT") && mesh(e, t, mode)
}

enum WeightEdit { Copy, Delete, Normalize, Paste, Active }

fn edit_weights(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: WeightEdit) -> Rna<&'static str> {
    let object = require_active(e, t)?;
    let groups = e.collection_items(object, "vertex_groups")?;
    let index = a.get("weight_group").map_or(Ok(-1), |v| v.as_i64().filter(|i| (-1..=i32::MAX as i64).contains(i))
        .ok_or_else(|| ShimError::value(format!("weight_group={v}: expected an integer from -1 to {}", i32::MAX))))?;
    if matches!(op, WeightEdit::Active) {
        if (0..groups.len() as i64).contains(&index) {
            e.set_vertex_group_active_index(object, index as i32)?;
        }
        return Ok("FINISHED");
    }
    if matches!(op, WeightEdit::Delete | WeightEdit::Paste) {
        let group = groups.get(index as usize).ok_or_else(|| ShimError::value("Invalid vertex group index"))?;
        if e.value(*group)?.int("flag") & 1 != 0 { return Err(ShimError::value("Vertex group is locked")); }
    }
    let select = e.mesh_edit_selection(object)?;
    let Some(&[0, vertex]) = select.history.last() else {
        return Ok(if matches!(op, WeightEdit::Normalize) { "CANCELLED" } else { "FINISHED" });
    };
    let data = e.value(object)?.follow("data").ok_or_else(|| ShimError::missing("mesh data"))?;
    let mirror = data.int("symmetry") & 1 != 0 && !matches!(op, WeightEdit::Delete);
    let topology = data.int("editflag") & 16 != 0;
    let mesh = e.mesh_read(object)?;
    let mut rows = mesh.weights.to_rows();
    if rows.is_empty() {
        return Ok(if matches!(op, WeightEdit::Normalize) { "CANCELLED" } else { "FINISHED" });
    }
    let subset = if matches!(op, WeightEdit::Copy | WeightEdit::Normalize) {
        let raw = e.value(t.scene(e)?)?.follow("toolsettings").map_or(0, |s| s.int("vgroupsubset"));
        let mode = match raw {1=>"ACTIVE",2=>"BONE_SELECT",3=>"BONE_DEFORM",4=>"BONE_DEFORM_OFF",_=>"ALL"};
        Some(group_subset(e,object,mode)?)
    } else { None };
    let includes = |g: u32| subset.as_ref().is_none_or(|subset| subset.get(g as usize).copied().unwrap_or(false));
    let locked = if mirror||matches!(op,WeightEdit::Normalize) {
        groups.iter().map(|&group|Ok(e.value(group)?.int("flag")&1!=0)).collect::<Rna<Vec<_>>>()?
    }else{Vec::new()};
    let mirrors=if mirror{
        let vertices=if topology{topology_mirror_vertices(&mesh)}else{spatial_mirror_vertices(&mesh.positions)};
        let mirror=e.mirrored_vertex_groups(object)?;
        let mut mapped:Vec<_>=(0..mirror.len() as u32).collect();
        for (i,&j) in mirror.iter().enumerate(){
            if !locked[i] {mapped[i]=j; mapped[j as usize]=i as u32;}
        }
        Some((vertices,mapped))
    }else{None};
    let mirror_row=|weights:&mut [Vec<(u32,f32)>],source:usize|{
        let Some((verts,groups))=&mirrors else{return};
        let Some(dest)=verts[source].filter(|&i|i!=source) else{return};
        let (first,second)=weights.split_at_mut(source.max(dest));
        let (from,to)=if source<dest {(&first[source],&mut second[0])}
            else{(&second[0],&mut first[dest])};
        if to.is_empty(){return}
        for &(g,w) in from{
            let Some(&target)=groups.get(g as usize)else{continue};
            if let Some((_,weight))=to.iter_mut().find(|(g,_)|*g==target){*weight=w;}
            else {to.push((target,w));}
        }
    };
    if matches!(op, WeightEdit::Delete) {
        if let Some(i) = rows[vertex].iter().position(|&(g, _)| g == index as u32) { rows[vertex].swap_remove(i); }
    } else if matches!(op, WeightEdit::Normalize) {
        let weights = &mut rows[vertex];
        if let [(group, weight)] = weights.as_mut_slice() {
            if includes(*group) && !locked[*group as usize] { *weight = 1.0; }
        } else {
            let mut fixed = 0.0f32;
            let mut total = 0.0f32;
            for &(g, w) in weights.iter() {
                if includes(g) {
                    if locked[g as usize] { fixed += w; } else { total += w; }
                }
            }
            if total > 0.0 {
                let scale = (1.0 - fixed).max(0.0) / total;
                for (g, w) in weights {
                    if includes(*g) && !locked[*g as usize] { *w = (*w * scale).min(1.0); }
                }
            }
        }
        mirror_row(&mut rows,vertex);
    } else {
        let paste=matches!(op,WeightEdit::Paste);
        for id in select.domain_ids(0).filter(|&i| i != vertex) {
            let (first,second)=rows.split_at_mut(id.max(vertex));
            let (src,out)=if vertex<id {(&first[vertex],&mut second[0])}
                else{(&second[0],&mut first[id])};
            for group in 0..groups.len() as u32 {
                if !(if paste { group == index as u32 } else { includes(group) }) { continue; }
                let weight = src.iter().find_map(|&(g,w)| (g == group).then_some(w));
                if let Some((_, w)) = out.iter_mut().find(|(g,_)| *g == group) { *w = weight.unwrap_or(0.0); }
                else if let Some(w) = weight { out.push((group,w)); }
            }
            mirror_row(&mut rows,id);
        }
        if paste {mirror_row(&mut rows,vertex);}
    }
    e.replace_object_weights(object, &rows)?;
    Ok("FINISHED")
}

fn active_group(e: &NativeEngine, ob: Handle) -> Rna<(usize, Handle)> {
    let index = e.vertex_group_active_index(ob)? as usize;
    e.collection_items(ob, "vertex_groups")?.get(index).copied().map(|h| (index, h))
        .ok_or_else(|| ShimError::missing("active vertex group"))
}

fn assign(e: &mut NativeEngine, t: &Targets, new: bool) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    if e.value(ob)?.int("type") == 22 {
        let data = e.ptr(ob, "data")?.ok_or_else(|| ShimError::missing("lattice data"))?;
        let (index, group) = if new {
            let group = e.vertex_group_new(ob, "Group")?;
            (e.collection_items(ob, "vertex_groups")?.len() - 1, group)
        } else { active_group(e, ob)? };
        if e.value(group)?.int("flag") & 1 == 0 {
            let weight = e.value(e.active_scene()?)?.follow("toolsettings").map_or(1.0, |tools| tools.float("vgroup_weight"));
            e.lattice_assign_selected_weights(data, index as u32, weight)?;
        }
        return Ok("FINISHED");
    }
    let selected: Vec<i32> = e.mesh_edit_selection(ob)?.domain_ids(0).map(|i| i as i32).collect();
    let group = if new { e.vertex_group_new(ob, "Group")? } else { active_group(e, ob)?.1 };
    if e.value(group)?.int("flag") & 1 == 0 && !selected.is_empty() {
        let name = e.value(group)?.string("name").to_owned();
        let scene = e.value(e.active_scene()?)?;
        let weight = scene.follow("toolsettings").map_or(1.0, |tools| tools.float("vgroup_weight"));
        e.vertex_group_assign(ob, &name, &selected, &[weight], 0)?;
    }
    Ok("FINISHED")
}

fn copy(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let (group, handle) = active_group(e, ob)?;
    let record = e.value(handle)?;
    let name = format!("{}_copy", record.string("name"));
    let lock = record.int("flag") & 1 != 0;
    let index = e.collection_items(ob, "vertex_groups")?.len() as u32;
    let mut weights = e.mesh_read(ob)?.weights.to_rows();
    let copy = e.vertex_group_new(ob, &name)?;
    e.set_bool(copy, "lock_weight", lock)?;
    for entries in &mut weights {
        if let Some((_, w)) = entries.iter().find(|(id, _)| *id as usize == group).copied() { entries.push((index, w)); }
    }
    e.replace_object_weights(ob, &weights)?;
    Ok("FINISHED")
}

fn copy_to_selected(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let source = require_active(e, t)?;
    let mesh = e.mesh_read(source)?;
    let groups = e.collection_items(source, "vertex_groups")?.into_iter().map(|g| {
        let value = e.value(g)?;
        Ok((value.string("name").to_owned(), value.int("flag") & 1 != 0))
    }).collect::<Rna<Vec<_>>>()?;
    let active = e.vertex_group_active_index(source)?;
    let source_data = e.ptr(source, "data")?;
    let mut copies = 0;
    let mut failed = 0;
    for ob in editable_selection(e, t)? {
        if ob == source || e.value(ob)?.int("type") != 1 || e.ptr(ob, "data")? == source_data { continue; }
        let target = e.mesh_read(ob)?;
        if target.positions.len() != mesh.positions.len() {
            failed += 1;
            continue;
        }
        e.vertex_groups_remove(ob, &[], true)?;
        for (name, locked) in &groups {
            let group = e.vertex_group_new(ob, name)?;
            if *locked { e.set_bool(group, "lock_weight", true)?; }
        }
        e.replace_object_weights(ob, &mesh.weights.to_rows())?;
        e.set_vertex_group_active_index(ob, active)?;
        copies += 1;
    }
    if copies == 0 || failed != 0 {
        return Err(ShimError::value(format!("Copy vertex groups to selected: {copies} done, {failed} failed (object data must support vertex groups and have matching indices)")));
    }
    Ok("FINISHED")
}

fn set_active_group(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let name = text(a, "group", "")?;
    let index = if name.is_empty() { 0 } else {
        e.mesh_vertex_group_names(ob)?.iter().position(|g| g == name)
            .ok_or_else(|| ShimError::value(format!("group={name:?}: no such vertex group")))?
    };
    e.set_vertex_group_active_index(ob, index as i32)?;
    e.clear_weight_group_menu();
    Ok("FINISHED")
}

fn move_group(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let direction = choice(a, "direction", "UP", &["UP", "DOWN"])?;
    let active = active_group(e, ob)?.0;
    let count = e.collection_items(ob, "vertex_groups")?.len();
    let neighbor = if direction == "UP" { active.checked_sub(1) } else { active.checked_add(1).filter(|&i| i < count) };
    let Some(neighbor) = neighbor else { return Ok("FINISHED"); };
    let mut order: Vec<_> = (0..count).collect();
    order.swap(active, neighbor);
    e.reorder_mesh_vertex_groups(ob, &order)?;
    Ok("FINISHED")
}

const SUBSETS: &[&str] = &["ALL", "ACTIVE", "BONE_SELECT", "BONE_DEFORM", "BONE_DEFORM_OFF"];

fn deform_rig(e: &NativeEngine, ob: Handle) -> Rna<Option<Handle>> {
    for modifier in e.modifiers(ob)? {
        let m = e.value(modifier)?;
        if m.ty() == "ArmatureModifierData" && m.int("modifier.mode") & 1 != 0
            && let Some(target) = e.ptr(modifier, "object")?
            && e.value(target)?.int("type") == 25
        {
            return Ok(Some(target));
        }
    }
    Ok(None)
}

pub(super) fn group_subset(e: &NativeEngine, ob: Handle, mode: &str) -> Rna<Vec<bool>> {
    let names = e.mesh_vertex_group_names(ob)?;
    if mode == "ALL" { return Ok(vec![true; names.len()]); }
    if mode == "ACTIVE" {
        let active = e.vertex_group_active_index(ob)? as usize;
        return Ok((0..names.len()).map(|i| i == active).collect());
    }
    let mut matched = std::collections::HashSet::new();
    if mode=="BONE_SELECT" {
        if let Some(rig)=e.api_find_armature(ob,None)?{
            let pose=e.value(rig)?.follow("pose");
            matched.extend(pose.into_iter().flat_map(|p|p.list("chanbase"))
                .filter(|c|c.int("flag")&64!=0).map(|c|c.string("name")));
        }
    }else{
        let o=e.value(ob)?;
        let virtual_rig=(o.int("partype")&15==4).then(||o.follow("parent")).flatten();
        let rigs=o.list("modifiers")
            .filter(|m|matches!(m.ty(),"ArmatureModifierData"|"GreasePencilArmatureModifierData")
                && m.int("modifier.mode")&1!=0)
            .filter_map(|m|m.follow("object")).chain(virtual_rig);
        for rig in rigs.filter(|r|r.int("type")==25) {
            let name=rig.id_name();
            let Some(arm)=e.find(ba_core::dom::Kind::Object,name).ok().and_then(|r|e.ptr(r,"data").ok().flatten()) else{continue;};
            for bone in e.bones(arm)? {
                let v=e.value(bone)?;
                if v.int("flag")&(1<<12)==0 {matched.insert(v.string("name"));}
            }
        }
    }
    Ok(names.iter().map(|name| matched.contains(name.as_str()) != (mode == "BONE_DEFORM_OFF")).collect())
}

fn smooth(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let mode = choice(a, "group_select_mode", "ACTIVE", SUBSETS)?;
    let factor = number(a, "factor", 0.5, 0.0, 1.0)?;
    let repeat = count(a, "repeat", 1, 1, 10000)?;
    let expand = number(a, "expand", 0.0, -1.0, 1.0)?;
    let groups = e.collection_items(ob, "vertex_groups")?;
    if groups.is_empty() { return Ok("CANCELLED"); }
    let subset = group_subset(e, ob, mode)?;
    let mesh = e.mesh_read(ob)?;
    let mut rows = mesh.weights.to_rows();
    let n = mesh.positions.len();
    let selection = domain(e, ob, false)?;
    let visible = |i| selection.as_ref().is_none_or(|s| s.hidden[0][i] == 0);
    let selected = |i| selection.as_ref().is_none_or(|s| s.flags[0][i] != 0);
    let mut neighbors = vec![Vec::new(); n];
    for &[x,y] in &mesh.edges {
        let (x,y) = (x as usize, y as usize);
        if visible(y) { neighbors[x].push(y); }
        if visible(x) { neighbors[y].push(x); }
    }
    let work: Vec<_> = (0..n).filter(|&i| selected(i) && !neighbors[i].is_empty()).collect();
    let mut current = vec![0.; n];
    let mut next = vec![0.; n];
    rows.resize_with(n, Vec::new);
    for (group, &handle) in groups.iter().enumerate() {
        if !subset[group] || e.value(handle)?.int("flag") & 1 != 0 { continue }
        let group = group as u32;
        for (row, weight) in rows.iter().zip(&mut current) {
            *weight = row.iter().find(|&&(g,_)| g == group).map_or(0., |&(_,w)| w);
        }
        next.copy_from_slice(&current);
        for _ in 0..repeat {
            for &i in &work {
                let (mut sum, mut count) = (0., 0.);
                for &j in &neighbors[i] {
                    let adjust = (expand > 0. && current[j] < current[i]) || (expand < 0. && current[j] > current[i]);
                    let importance = if adjust { 1. - expand.abs() } else { 1. };
                    let weight = if adjust { current[i] * expand.abs() + current[j] * importance } else { current[j] };
                    sum += importance * weight;
                    count += importance;
                }
                if count != 0. {
                    next[i] = (current[i] * (1. - factor) + (sum / count) * factor).clamp(0., 1.);
                }
            }
            std::mem::swap(&mut current, &mut next);
        }
        for (entries, weight) in rows.iter_mut().zip(current.iter().copied()) {
            if let Some(index) = entries.iter().position(|&(g,_)| g == group) {
                if weight == 0. { entries.swap_remove(index); } else { entries[index].1 = weight; }
            } else if weight > 0. { entries.push((group, weight)); }
        }
    }
    e.replace_object_weights(ob, &rows)?;
    Ok("FINISHED")
}

fn filter_weights(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let default = if op == "LIMIT" { "ALL" } else { "ACTIVE" };
    let mode = choice(a, "group_select_mode", default, SUBSETS)?;
    let subset = group_subset(e, ob, mode)?;
    let locked: Vec<_> = e.collection_items(ob, "vertex_groups")?.into_iter()
        .map(|group| e.value(group).map(|v| v.int("flag") & 1 != 0)).collect::<Rna<_>>()?;
    let applies = |g: u32| subset.get(g as usize).copied().unwrap_or(false)
        && (matches!(op,"LEVELS"|"QUANTIZE")||!locked[g as usize]);
    let threshold = if op == "CLEAN" { number(a, "limit", 0.0, 0.0, 1.0)? } else { 0.0 };
    let keep_single = op == "CLEAN" && flag(a, "keep_single", false)?;
    let limit = if op == "LIMIT" { count(a, "limit", 4, 1, 32)? } else { 0 };
    let steps = if op == "QUANTIZE" { count(a, "steps", 4, 1, 1000)? as f32 } else { 1.0 };
    let gain = if op == "LEVELS" { number(a, "gain", 1.0, 0.0, f32::MAX as f64)? } else { 1.0 };
    let offset = if op == "LEVELS" { number(a, "offset", 0.0, -1.0, 1.0)? } else { 0.0 };
    let mesh = e.mesh_read(ob)?;
    let mut rows = mesh.weights.to_rows();
    let value=e.value(ob)?;
    let masked=value.int("mode")==1||value.follow("data").is_some_and(|m|m.int("editflag")&40!=0);
    let mut selection=if masked {
        Some(if value.int("mode")==1{let [points,..]=e.mesh_edit_selection(ob)?.flags;points}
        else{e.mesh_stored_point_selection(ob)?})
    }else{None};
    let mirror=masked && value.follow("data").is_some_and(|m|m.int("symmetry")&1!=0);
    let paired=if mirror&&matches!(op,"LEVELS"|"QUANTIZE") {
        if value.follow("data").is_some_and(|m|m.int("editflag")&16!=0){topology_mirror_vertices(&mesh)}
        else{spatial_mirror_vertices(&mesh.positions)}
    }else{Vec::new()};
    if op=="QUANTIZE"&&let Some(selection)=selection.as_mut() {
        for (i,&other) in paired.iter().enumerate(){
            if selection[i]!=0&&let Some(other)=other { selection[other]=1; }
        }
    }
    let mut ranked = Vec::new();
    for (i, entries) in rows.iter_mut().enumerate() {
        if selection.as_ref().is_some_and(|s|s[i]==0) { continue; }
        match op {
            "CLEAN" => {
                let keep = (keep_single && entries.iter().all(|&(g,w)| applies(g) && w <= threshold))
                    .then(|| entries.first().map(|&(g,_)| g)).flatten();
                entries.retain(|&(g,w)| !applies(g) || w > threshold || keep == Some(g));
            }
            "LEVELS" => for (g,w) in entries { if applies(*g) { *w = ((*w + offset) * gain).clamp(0.0, 1.0); } },
            "QUANTIZE" => for (g,w) in entries { if applies(*g) { *w = (*w * steps).round() / steps; } },
            "LIMIT" if entries.len() > limit => {
                ranked.clear();
                ranked.extend(entries.iter().copied().filter(|&(g,_)| applies(g)));
                if ranked.len() <= limit { continue; }
                ranked.sort_by(|a,b| b.1.total_cmp(&a.1));
                ranked.truncate(limit);
                entries.retain(|&(g,_)| !applies(g) || ranked.iter().any(|&(kept,_)| g == kept));
            }
            _ => {}
        }
    }
    if op=="LEVELS" && let Some(selection)=selection.as_mut() && !paired.is_empty(){
        let flip=e.mirrored_vertex_groups(ob)?;
        let mut updates=Vec::new();
        for (i,&other) in paired.iter().enumerate() {
            let Some(j)=other else{continue;};
            if selection[i]==0||i>=rows.len()||j>=rows.len(){continue;}
            updates.clear();
            for (g,&included) in subset.iter().enumerate() {
                let dst=flip[g];
                if included&&(i!=j||dst!=g as u32) {
                    let weight=rows[i].iter().find(|(index,_)|*index==g as u32).map(|&(_,w)|w);
                    updates.push((dst,weight));
                }
            }
            for &(g,w) in &updates {
                if let Some((_,previous))=rows[j].iter_mut().find(|(index,_)|*index==g){*previous=w.unwrap_or(0.);}
                else if let Some(w)=w {rows[j].push((g,w));}
            }
            selection[j]=1;
        }
    }
    e.replace_object_weights(ob, &rows)?;
    Ok("FINISHED")
}

fn select(e: &mut NativeEngine, t: &Targets, on: bool) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let Ok((index, _)) = active_group(e, ob) else { return Ok("FINISHED"); };
    if e.value(ob)?.int("type") == 22 {
        let data = e.ptr(ob, "data")?.ok_or_else(|| ShimError::missing("lattice data"))?;
        e.lattice_select_group(data, index, on)?;
        return Ok("FINISHED");
    }
    let group = index as u32;
    let mesh = e.mesh_read(ob)?;
    let topology = ba_core::dom::apimesh::comparison_mesh(&mesh);
    let mut state = e.mesh_edit_selection(ob)?;
    for (i, entries) in mesh.weights.iter().enumerate() {
        if state.hidden[0][i] == 0 && entries.iter().any(|&(index, _)| index == group) {
            state.flags[0][i] = i32::from(on);
        }
    }
    // Blender flushes from vertices: selecting only adds edges and faces whose vertices are all
    // selected, deselecting only removes those that lost one; vertex flags stay as set.
    let vertex = &state.flags[0];
    let edges: Vec<bool> = topology.edges.iter().map(|edge| edge.iter().all(|&v| vertex[v] != 0)).collect();
    let faces: Vec<bool> = topology.faces.iter().map(|face| face.corners.iter().all(|c| vertex[c.vertex] != 0)).collect();
    for (domain, full) in [(1, edges), (2, faces)] {
        for (i, full) in full.into_iter().enumerate() {
            if state.hidden[domain][i] == 0 && full == on { state.flags[domain][i] = i32::from(on); }
        }
    }
    state.validate_history();
    e.mesh_write_edit_selection(ob, &state)?;
    Ok("FINISHED")
}

fn domain(e: &NativeEngine, ob: Handle, all: bool) -> Rna<Option<ba_core::bmesh::EditSelection>> {
    let v = e.value(ob)?;
    let mode = v.int("mode");
    let masked = mode == 1 || v.follow("data").is_some_and(|m| m.int("editflag") & ((1 << 3) | (1 << 5)) != 0);
    if masked && !all { Ok(Some(e.mesh_edit_selection(ob)?)) } else { Ok(None) }
}

fn transform(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let groups = e.collection_items(ob, "vertex_groups")?;
    let active = active_group(e, ob)?.0;
    let locked: Vec<_> = groups.iter().map(|&g| Ok(e.value(g)?.int("flag") & 1 != 0)).collect::<Rna<_>>()?;
    let subset = if op == "NORMALIZE_ALL" {
        let deform = group_subset(e, ob, "BONE_DEFORM")?;
        if deform.iter().any(|&v| v) { deform } else { vec![true; groups.len()] }
    } else {
        group_subset(e, ob, choice(a, "group_select_mode", "ACTIVE", SUBSETS)?)?
    };
    let auto_assign = flag(a, "auto_assign", true)?;
    let auto_remove = flag(a, "auto_remove", true)?;
    let lock_active = flag(a, "lock_active", true)?;
    let mesh = e.mesh_read(ob)?;
    let mut rows = mesh.weights.to_rows();
    rows.resize_with(mesh.positions.len(), Vec::new);
    let selection = domain(e, ob, false)?;
    let considered = |i: usize| selection.as_ref().is_none_or(|s| s.flags[0][i] != 0 && s.hidden[0][i] == 0);
    let active = active as u32;
    if locked[active as usize] && op == "NORMALIZE" { return Ok("FINISHED"); }
    if op == "NORMALIZE_ALL" && locked.iter().enumerate().all(|(g, &lock)| lock || (lock_active && g == active as usize)) {
        return Err(ShimError::value("All groups are locked"));
    }
    let max = if op == "NORMALIZE" {
        rows.iter().enumerate().filter(|(i, _)| considered(*i)).flat_map(|(_, w)| w.iter())
            .filter_map(|&(i, w)| (i == active).then_some(w)).fold(0.0f32, f32::max)
    } else { 0.0 };
    for (i, entries) in rows.iter_mut().enumerate() {
        if !considered(i) { continue; }
        match op {
            "INVERT" => {
                for group in (0..groups.len() as u32).filter(|&g| subset[g as usize] && !locked[g as usize]) {
                    if let Some(j) = entries.iter().position(|&(g, _)| g == group) {
                        entries[j].1 = 1.0 - entries[j].1;
                        if auto_remove && entries[j].1 <= 0.0 { entries.remove(j); }
                    } else if auto_assign { entries.push((group, 1.0)); }
                }
            }
            "NORMALIZE" if max > 0.0 => {
                if let Some(entry) = entries.iter_mut().find(|(g, _)| *g == active) { entry.1 /= max; }
            }
            "NORMALIZE_ALL" => {
                let in_subset = |g: u32| subset.get(g as usize).copied().unwrap_or(false);
                let apply = |g: u32| in_subset(g) && !locked[g as usize] && !(lock_active && g == active);
                if let [(g,w)] = entries.as_mut_slice() {
                    if apply(*g) { *w = 1.; }
                    continue;
                }
                let (locked_weight, mut available) = entries.iter().filter(|&&(g, _)| in_subset(g))
                    .fold((0.0f32, 0.0f32), |(locked, available), &(g, w)| {
                        if apply(g) { (locked, available + w) } else { (locked + w, available) }
                    });
                if available > 0.0 {
                    available = (1.0 - locked_weight).max(0.0) / available;
                    for (g, w) in entries { if apply(*g) { *w = (*w * available).min(1.0); } }
                }
            }
            _ => {}
        }
    }
    e.replace_object_weights(ob, &rows)?;
    Ok("FINISHED")
}

fn lock(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let action = choice(a, "action", "TOGGLE", &["TOGGLE", "LOCK", "UNLOCK", "INVERT"])?;
    let mask = choice(a, "mask", "ALL", &["ALL", "SELECTED", "UNSELECTED", "INVERT_UNSELECTED"])?;
    let ob = require_active(e, t)?;
    let active = active_group(e, ob)?.0;
    let items = e.collection_items(ob, "vertex_groups")?;
    let participates = |i| match mask { "SELECTED" => i == active, "UNSELECTED" => i != active, _ => true };
    let any = items.iter().enumerate().any(|(i, &g)| participates(i) && e.value(g).is_ok_and(|v| v.int("flag") & 1 != 0));
    for (i, group) in items.into_iter().enumerate() {
        if !participates(i) { continue; }
        let locked = e.value(group)?.int("flag") & 1 != 0;
        let mut lock = match action { "TOGGLE" => !any, "LOCK" => true, "UNLOCK" => false, _ => !locked };
        if mask == "INVERT_UNSELECTED" && i != active { lock = !lock; }
        if lock != locked { e.set_bool(group, "lock_weight", lock)?; }
    }
    Ok("FINISHED")
}

fn remove(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let ob = require_active(e, t)?;
    let all = flag(a, "all", false)?;
    let unlocked = flag(a, "all_unlocked", false)?;
    let names = if all { Vec::new() } else if unlocked {
        e.collection_items(ob, "vertex_groups")?.into_iter().filter_map(|g| e.value(g).ok())
            .filter(|v| v.int("flag") & 1 == 0).map(|v| v.string("name").to_owned()).collect()
    } else { vec![e.value(active_group(e, ob)?.1)?.string("name").to_owned()] };
    e.vertex_groups_remove(ob, &names, all)?;
    Ok("FINISHED")
}

fn sort(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let sort = choice(a, "sort_type", "NAME", &["NAME", "BONE_HIERARCHY"])?;
    let ob = require_active(e, t)?;
    let names = e.mesh_vertex_group_names(ob)?;
    let mut order: Vec<_> = (0..names.len()).collect();
    if sort == "BONE_HIERARCHY" {
        if let Some(rig) = deform_rig(e, ob)?
            && let Some(armature) = e.ptr(rig, "data")?
        {
            let ranks = e.bones(armature)?.into_iter().enumerate().map(|(i,b)|
                e.value(b).map(|v| (v.string("name"),i))
            ).collect::<Rna<std::collections::HashMap<_,_>>>()?;
            order.sort_by_key(|&i| ranks.get(names[i].as_str()).copied().unwrap_or(usize::MAX));
        }
    } else {
        order.sort_by(|&a, &b| natural_cmp(&names[a], &names[b]));
    }
    e.reorder_mesh_vertex_groups(ob, &order)?;
    Ok("FINISHED")
}

pub(super) fn natural_cmp(a: &str, b: &str) -> std::cmp::Ordering {
    use std::cmp::Ordering;
    let mut a = a.bytes().peekable();
    let mut b = b.bytes().peekable();
    loop {
        match (a.next(), b.next()) {
            (Some(x), Some(y)) if x.is_ascii_digit() && y.is_ascii_digit() => {
                let digits = |first, rest: &mut std::iter::Peekable<std::str::Bytes<'_>>| {
                    std::iter::once(first).chain(std::iter::from_fn(|| rest.next_if(u8::is_ascii_digit))).collect::<Vec<u8>>()
                };
                let (xs, ys) = (digits(x, &mut a), digits(y, &mut b));
                let xs = &xs[xs.iter().take_while(|&&d| d == b'0').count()..];
                let ys = &ys[ys.iter().take_while(|&&d| d == b'0').count()..];
                let order = xs.len().cmp(&ys.len()).then_with(|| xs.cmp(ys));
                if order != Ordering::Equal { return order; }
            }
            (Some(x), Some(y)) => {
                let order = x.to_ascii_lowercase().cmp(&y.to_ascii_lowercase());
                if order != Ordering::Equal { return order; }
            }
            (x, y) => return x.cmp(&y),
        }
    }
}

fn mirror(e: &mut NativeEngine, a: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let copy = flag(a, "mirror_weights", true)?;
    let flip = flag(a, "flip_group_names", true)?;
    let all = flag(a, "all_groups", false)?;
    let topology = flag(a, "use_topology", false)?;
    if !copy && !flip { return Ok("FINISHED"); }
    let ob = require_active(e, t)?;
    let active = active_group(e, ob)?.0 as u32;
    let mesh = e.mesh_read(ob)?;
    let mut rows = mesh.weights.to_rows();
    if rows.is_empty(){return Ok("FINISHED");}
    let value=e.value(ob)?;
    let selection=if value.int("mode")==1 {
        let [points,..]=e.mesh_edit_selection(ob)?.flags;
        Some(points)
    } else if value.follow("data").is_some_and(|data|data.int("editflag")&40!=0) {
        Some(e.mesh_stored_point_selection(ob)?)
    } else {None};
    let selected=|i:usize|selection.as_ref().is_none_or(|s|s[i]!=0);
    let mirrored=if flip{e.mirrored_vertex_groups(ob)?}else{Vec::new()};
    let rename=|row:&mut [(u32,f32)]|{
        if !flip{return;}
        let to=mirrored[active as usize];
        for (group,_) in row {
            if all{*group=mirrored[*group as usize];}
            else if *group==active{*group=to;}
            else if *group==to{*group=active;}
        }
    };
    let mut vertices=if topology{topology_mirror_vertices(&mesh)}else{spatial_mirror_vertices(&mesh.positions)};
    if value.int("mode") == 1 {
        // EditMesh exposes the temporary mirror cache for the duration of edit mode.
        let mut indices = vec![-1; vertices.len()];
        for (i, mate) in vertices.into_iter().enumerate() {
            if let Some(j) = mate {
                indices[i] = j as i32;
                indices[j] = i as i32;
            } else {
                indices[i] = -1;
            }
        }
        use ba_core::dom::{MeshAttributeDomain, MeshAttributeType, MeshAttributeValues};
        e.mesh_attribute_set(ob, "__mirror_index", MeshAttributeDomain::Point, MeshAttributeType::Int, MeshAttributeValues::Ints(&indices))?;
        vertices = indices.into_iter().map(|i| usize::try_from(i).ok()).collect();
    }
    let mut visited=vec![false;vertices.len()];
    let mut changed=false;
    for (i,mate) in vertices.into_iter().enumerate(){
        let Some(j)=mate.filter(|&j|j!=i&&!visited[i]&&!visited[j]) else{continue;};
        visited[i]=true;
        visited[j]=true;
        let (a,b)=match i.cmp(&j){
            std::cmp::Ordering::Less=>{
                let (left,right)=rows.split_at_mut(j);
                (&mut left[i],&mut right[0])
            }
            _=>{
                let (left,right)=rows.split_at_mut(i);
                (&mut right[0],&mut left[j])
            }
        };
        match (selected(i),selected(j)){
            (true,true)=>{
                if copy {
                    if all{std::mem::swap(a,b);}
                    else {
                        let ia=a.iter().position(|(g,_)|*g==active);
                        let ib=b.iter().position(|(g,_)|*g==active);
                        match (ia,ib){
                            (Some(i),Some(j))=>std::mem::swap(&mut a[i].1,&mut b[j].1),
                            (Some(i),None)=>b.push(a.swap_remove(i)),
                            (None,Some(j))=>a.push(b.swap_remove(j)),
                            _=>{}
                        }
                    }
                }
                rename(a);
                rename(b);
            }
            (true,false)|(false,true)=>{
                let (target,source)=if selected(i){(a,b)}else{(b,a)};
                if copy {
                    if all {target.clone_from(source);}
                    else{
                        let weight=source.iter().find(|(g,_)|*g==active).map(|&(_,w)|w);
                        if let Some((_,previous))=target.iter_mut().find(|(g,_)|*g==active){
                            *previous=weight.unwrap_or(0.);
                        }else if let Some(w)=weight{target.push((active,w));}
                    }
                }
                rename(target);
            }
            _=>continue,
        }
        changed=true;
    }
    if changed{e.replace_object_weights(ob,&rows)?;}
    Ok("FINISHED")
}
