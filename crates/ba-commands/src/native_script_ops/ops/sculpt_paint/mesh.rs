use super::*;
use ba_sculpt::Faces;
use glam::Vec3;

const MASK: &str = ".sculpt_mask";
const SETS: &str = ".sculpt_face_set";

fn faces(g: &MeshGeometry) -> Faces<'_> {
    Faces { offsets: &g.face_offsets, verts: &g.corner_verts }
}

pub(super) fn mask_data(e: &NativeEngine, h: Handle) -> Rna<Option<Vec<f32>>> {
    e.mesh_paint_float_column(h, MASK, MeshAttributeDomain::Point)
}

pub(super) fn face_sets(e: &NativeEngine, h: Handle) -> Rna<Option<Vec<i32>>> {
    e.mesh_paint_int_column(h, SETS, MeshAttributeDomain::Face, false)
}

pub(super) fn write_mask(e: &mut NativeEngine, h: Handle, values: &[f32]) -> Rna<()> {
    e.mesh_attribute_set(h, MASK, MeshAttributeDomain::Point, MeshAttributeType::Float, MeshAttributeValues::Floats(values))
}

pub(super) fn write_sets(e: &mut NativeEngine, h: Handle, values: &[i32]) -> Rna<()> {
    e.mesh_attribute_set(h, SETS, MeshAttributeDomain::Face, MeshAttributeType::Int, MeshAttributeValues::Ints(values))
}

pub(super) fn mask_value(k: &Keywords, default: f64) -> Rna<(&str, f32)> {
    let mode = choice(k, "mode", "VALUE", &["VALUE", "VALUE_INVERSE", "INVERT"])?;
    let v = number(k, "value", default, 0., 1.)?;
    Ok((mode, if mode == "VALUE_INVERSE" { 1. - v } else { v }))
}

pub(super) fn mask_fill(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let (mode, value) = mask_value(k,0.)?;
    let h = object(e, t)?;
    let hidden = e.foreach_get_ints(h, "vertices", "hide", 1)?;
    let old = mask_data(e, h)?;
    if mode != "INVERT" && value == 0. && hidden.iter().all(|&h| h == 0) {
        if old.is_some() { e.mesh_attribute_remove(h, MASK)?; }
        return Ok("FINISHED");
    }
    let mut mask = old.unwrap_or_else(|| vec![0.; hidden.len()]);
    for (m, &hide) in mask.iter_mut().zip(&hidden) {
        if hide == 0 { *m = if mode == "INVERT" { 1. - *m } else { value }; }
    }
    write_mask(e, h, &mask)?;
    Ok("FINISHED")
}

pub(super) fn mask_by_color(e:&mut NativeEngine,k:&Keywords,t:&Targets,warnings:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    let ob=e.value(h)?;
    if ob.int("restrictflag")&1!=0 {return Ok("CANCELLED");}
    if ob.follow("data").is_some_and(|m|m.int("flag")&(1<<10)!=0) || e.sculpt_uses_multires(h)? {
        return Ok("CANCELLED");
    }
    let contiguous=operator_bool(k,"contiguous",false)?;
    let invert=operator_bool(k,"invert",false)?;
    let preserve=operator_bool(k,"preserve_previous_mask",false)?;
    let threshold=number(k,"threshold",0.35,0.,1.)?;
    let mouse=paint_curve::location(k,t)?.unwrap_or_default();
    let view=gesture::View::from_context(e,t,h)?;
    if let Some((1,space))=t.area_space(e) {e.sculpt_mask_viewport(space,true,warnings)?;}
    let Some((a,b))=view.ray(mouse) else{return Ok("CANCELLED");};
    let Some(seed)=e.sculpt_vertex_under_ray(h,a,b,|p|!view.clips(p))? else{return Ok("CANCELLED");};
    let g=e.mesh_geometry(h)?;
    let colors=e.sculpt_color_points(h,&g.corner_verts)?;
    let hidden=e.foreach_get_ints(h,"vertices","hide",1)?;
    let hide_face=if contiguous {e.foreach_get_ints(h,"polygons","hide",1)?}else{Vec::new()};
    let mut mask=mask_data(e,h)?.unwrap_or_else(||vec![0.;g.positions.len()]);
    ba_sculpt::color_mask(faces(&g),&colors,&hide_face,&hidden,seed,threshold,contiguous,invert,preserve,&mut mask);
    write_mask(e,h,&mask)?;
    Ok("FINISHED")
}

pub(super) fn mask_boundary(e: &mut NativeEngine, k: &Keywords, t: &Targets, warnings: &mut Vec<String>) -> Status {
    let mode = choice(k,"mix_mode","MIX",&["MIX","MULTIPLY","DIVIDE","ADD","SUBTRACT"])?;
    let factor = number(k,"mix_factor",1.,0.,5.)?;
    let source = choice(k,"settings_source","OPERATOR",&["OPERATOR","BRUSH","SCENE"])?;
    let boundary = choice(k,"boundary_mode","MESH",&["MESH","FACE_SETS"])?;
    let propagation = count(k,"propagation_steps",1,1,20)?;
    let h = object(e,t)?;
    let ob = e.value(h)?;
    if ob.int("restrictflag")&1!=0 {return Ok("CANCELLED");}
    let bmesh=ob.follow("data").is_some_and(|m|m.int("flag")&(1<<10)!=0);
    let multires=e.sculpt_uses_multires(h)?;
    let flags_and_steps = |settings:Option<ba_blend::Value<'_>>| {
        settings.map_or((0,1), |a|(a.int("flags")&12,a.int("boundary_edges_propagation_steps").max(1) as usize))
    };
    let (flags,steps) = match source {
        "OPERATOR" => (if boundary=="MESH"{4}else{8},propagation),
        "SCENE" => {
            let scene=e.value(t.scene(e)?)?;
            let settings=scene.follow("toolsettings").and_then(|v|v.follow("sculpt"))
                .and_then(|v|v.field("paint")).and_then(|v|v.follow("mesh_automasking_settings"));
            flags_and_steps(settings)
        }
        _ => {
            let Some(brush)=brush::brush(e,t)? else {
                warnings.push("No active brush".into());
                return Ok("CANCELLED");
            };
            flags_and_steps(e.value(brush)?.follow("mesh_automasking_settings"))
        }
    };
    if flags==0 {return Ok("CANCELLED");}
    let sets=if flags&8!=0{face_sets(e,h)?}else{None};
    if let Some((1,space))=t.area_space(e) {e.sculpt_mask_viewport(space,false,warnings)?;}
    if bmesh || multires {
        let sets=sets.map(|sets|e.sculpt_surface_face_sets(h,sets)).transpose()?;
        e.sculpt_apply_stroke(h,|surface,attributes|{
            attributes.masks=surface.topology_boundary_mask_rows(flags&4!=0,sets.as_deref(),steps,bmesh,mode,factor);
            Vec::new()
        })?;
        return Ok("FINISHED");
    }
    let g=e.mesh_geometry(h)?;
    let hidden_faces=e.foreach_get_ints(h,"polygons","hide",1)?;
    let hidden=e.foreach_get_ints(h,"vertices","hide",1)?;
    let edges=if flags&4!=0{e.foreach_get_ints(h,"loops","edge_index",1)?}else{Vec::new()};
    let mut boundary=vec![0.;g.positions.len()];
    ba_sculpt::boundary_mask(faces(&g),&g.edges,&edges,&hidden_faces,sets.as_deref(),flags&4!=0,steps,&mut boundary);
    mix_mask(e,h,boundary,hidden,mode,factor)
}

pub(super) fn mask_cavity(e: &mut NativeEngine, k: &Keywords, t: &Targets, warnings: &mut Vec<String>) -> Status {
    let mode=choice(k,"mix_mode","MIX",&["MIX","MULTIPLY","DIVIDE","ADD","SUBTRACT"])?;
    let mix=number(k,"mix_factor",1.,0.,5.)?;
    let source=choice(k,"settings_source","OPERATOR",&["OPERATOR","BRUSH","SCENE"])?;
    let h=object(e,t)?;
    let ob=e.value(h)?;
    if ob.int("restrictflag")&1!=0 {return Ok("CANCELLED");}
    let scene=e.value(t.scene(e)?)?;
    let scene_settings=scene.follow("toolsettings").and_then(|v|v.follow("sculpt"))
        .and_then(|v|v.field("paint")).and_then(|v|v.follow("mesh_automasking_settings"));
    let (factor,blur,invert,mapping)=if source=="OPERATOR" {
        (number(k,"factor",0.5,0.,5.)?,count(k,"blur_steps",2,0,25)?,operator_bool(k,"invert",false)?,
         if operator_bool(k,"use_curve",false)? {
             scene_settings.and_then(|v|v.follow("cavity_curve_op")).and_then(ba_blend::hair::curve::read)
         } else {None})
    } else {
        let settings=if source=="BRUSH" {
            let brush=match brush::brush(e,t)?{
                Some(brush)=>Some(e.value(brush)?),
                None=>brush_assets::default_essentials_settings(e,t).map(|(brush,_)|brush),
            };
            let Some(brush)=brush else {
                warnings.push("No active brush".into());
                return Ok("CANCELLED");
            };
            brush.follow("mesh_automasking_settings")
        } else {scene_settings};
        settings.map_or((0.5,2,false,None),|v|(
            v.float("cavity_factor"),v.int("cavity_blur_steps").max(0) as usize,v.int("flags")&32!=0,
            if v.int("flags")&64!=0 {v.follow("cavity_curve").and_then(ba_blend::hair::curve::read)}else{None}
        ))
    };
    if let Some((1,space))=t.area_space(e) {e.sculpt_mask_viewport(space,false,warnings)?;}
    e.sculpt_apply_stroke(h,|surface,attributes|{
        attributes.masks=surface.cavity_mask_rows(blur,factor,invert,
            |f|mapping.as_ref().map_or(f,|map|map.eval(f)),mode,mix);
        Vec::new()
    })?;
    Ok("FINISHED")
}

fn mix_mask(e:&mut NativeEngine,h:Handle,new_mask:Vec<f32>,hidden:Vec<i32>,mode:&str,factor:f32)->Status {
    let mut mask=mask_data(e,h)?.unwrap_or_else(||vec![0.;new_mask.len()]);
    for ((v,b),hide) in mask.iter_mut().zip(new_mask).zip(hidden) {
        if hide!=0 {continue;}
        *v=ba_sculpt::mix_mask_value(*v,b,mode,factor);
    }
    write_mask(e,h,&mask)?;
    Ok("FINISHED")
}

pub(super) fn mask_filter(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let kind = choice(k, "filter_type", "SMOOTH", &["SMOOTH", "SHARPEN", "GROW", "SHRINK", "CONTRAST_INCREASE", "CONTRAST_DECREASE"])?;
    let n = count(k, "iterations", 1, 1, 100)?;
    let auto = operator_bool(k, "auto_iteration_count", true)?;
    e.sculpt_mask_filter(object(e, t)?, kind, (!auto).then_some(n))?;
    Ok("FINISHED")
}

pub(super) fn select<const FACE: bool, const MODE: u8>(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let h = object(e, t)?;
    let g = e.mesh_geometry(h)?;
    if g.face_offsets.len() < 2 { return Ok(if MODE == 2 { "FINISHED" } else { "CANCELLED" }); }
    let corner_edges = e.foreach_get_ints(h, "loops", "edge_index", 1)?;
    let mut s = e.mesh_edit_selection(h)?;
    if MODE == 2 {
        if FACE {
            let seams = e.mesh_paint_int_column(h, "uv_seam", MeshAttributeDomain::Edge, true)?.unwrap_or_else(|| vec![0; g.edges.len()]);
            ba_sculpt::select_linked_faces(faces(&g), &corner_edges, &seams, &mut s.flags[2], &s.hidden[2]);
        } else {
            ba_sculpt::select_linked_vertices(&g.edges, &mut s.flags[0]);
        }
    } else {
        let step = operator_bool(k, "face_step", true)?;
        if FACE {
            let [vertices, _, selected] = &mut s.flags;
            ba_sculpt::select_faces_step(faces(&g), &corner_edges, &g.edges, &s.hidden[2], vertices, selected, MODE == 0, step);
        } else {
            ba_sculpt::select_vertices_step(faces(&g), &corner_edges, &g.edges, &s.hidden[1], &s.hidden[2], &mut s.flags[0], MODE == 0, step);
        }
    }
    e.mesh_paint_selection_flush(h, FACE, &mut s, &g.face_offsets, &g.corner_verts, &corner_edges, &g.edges)?;
    Ok("FINISHED")
}

pub(super) fn reveal(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let select = operator_bool(k, "select", true)?;
    let h = object(e, t)?;
    let face = !vertex_mask(e,t,"");
    let g = e.mesh_geometry(h)?;
    let corner_edges = e.foreach_get_ints(h, "loops", "edge_index", 1)?;
    let mut selection = e.mesh_edit_selection(h)?;
    let domain = if face { 2 } else { 0 };
    for (s, &hide) in selection.flags[domain].iter_mut().zip(&selection.hidden[domain]) {
        if hide != 0 && (!face || select) { *s = i32::from(select); }
    }
    e.mesh_paint_clear_visibility(h)?;
    for v in &mut selection.hidden { v.fill(0); }
    e.mesh_paint_selection_flush(h, face, &mut selection, &g.face_offsets, &g.corner_verts, &corner_edges, &g.edges)?;
    Ok("FINISHED")
}

pub(super) fn visibility<const MODE: u8>(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let h = object(e,t)?;
    let hide = match MODE {
        0 | 1 => choice(k, "action", "HIDE", &["HIDE", "SHOW"])? == "HIDE",
        3 => choice(k, "action", "GROW", &["GROW", "SHRINK"])? == "SHRINK",
        _ => false,
    };
    let mask = if MODE == 1 { mask_data(e,h)? } else { None };
    if (MODE == 0 || (MODE == 1 && mask.is_none())) && !hide {
        e.mesh_paint_clear_visibility(h)?;
        return Ok("FINISHED");
    }
    if MODE == 1 && mask.is_none() { return Ok("FINISHED"); }
    let mut hidden = visibility_columns(e,h)?;
    let g = e.mesh_geometry(h)?;
    let corner_edges = e.foreach_get_ints(h, "loops", "edge_index", 1)?;
    let from_faces = match MODE {
        0 => { hidden[0].fill(1); false }
        1 => {
            for (dest, v) in hidden[0].iter_mut().zip(mask.unwrap()) {
                if v > 0.5 { *dest = i32::from(hide); }
            }
            false
        }
        2 => { for f in &mut hidden[2] { *f = i32::from(*f == 0); } true }
        _ => {
            let n = count(k, "iterations", 1, 1, 100)?;
            let auto = operator_bool(k, "auto_iteration_count", true)?;
            let n = if auto { g.positions.len() / 50_000 + 1 } else { n };
            let [vertices, _, polys] = &mut hidden;
            ba_sculpt::filter_visibility(faces(&g), polys, vertices, !hide, n);
            false
        }
    };
    write_visibility(e,h,&g,&corner_edges,hidden,from_faces)?;
    Ok("FINISHED")
}

pub(super) fn visibility_columns(e: &NativeEngine, h: Handle) -> Rna<[Vec<i32>; 3]> {
    Ok([
        e.foreach_get_ints(h, "vertices", "hide", 1)?,
        e.foreach_get_ints(h, "edges", "hide", 1)?,
        e.foreach_get_ints(h, "polygons", "hide", 1)?,
    ])
}

pub(super) fn write_visibility(e: &mut NativeEngine, h: Handle, g: &MeshGeometry, corner_edges: &[i32], hidden: [Vec<i32>;3], from_faces: bool) -> Rna<()> {
    e.mesh_paint_write_visibility(h, hidden, from_faces, &g.face_offsets, &g.corner_verts, corner_edges, &g.edges)
}

pub(super) fn next_set(sets: &[i32]) -> Rna<i32> {
    sets.iter().copied().max().unwrap_or(1).max(1).checked_add(1).ok_or_else(|| ShimError::range("face set id overflow"))
}

pub(super) fn face_set_create(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let mode = choice(k, "mode", "MASKED", &["MASKED", "VISIBLE", "ALL", "SELECTION"])?;
    let h = object(e,t)?;
    let hidden = e.foreach_get_ints(h, "polygons", "hide", 1)?;
    let old = face_sets(e,h)?;
    if mode == "VISIBLE" && hidden.first().is_none_or(|v| hidden.iter().all(|x| x == v)) {
        if old.is_some() { e.mesh_attribute_remove(h, SETS)?; }
        return Ok("FINISHED");
    }
    let mut sets = old.unwrap_or_else(|| vec![1; hidden.len()]);
    let id = next_set(&sets)?;
    match mode {
        "ALL" => sets.fill(id),
        "VISIBLE" => {
            for (s, &hide) in sets.iter_mut().zip(&hidden) { if hide == 0 { *s = id; } }
        }
        "MASKED" => {
            let Some(mask) = mask_data(e,h)? else { return Ok("FINISHED"); };
            let g = e.mesh_geometry(h)?;
            let fs = faces(&g);
            for (i, s) in sets.iter_mut().enumerate() {
                if hidden[i] == 0 && fs.vertices(i).iter().any(|&v| mask[v as usize] > 0.5) { *s = id; }
            }
        }
        _ => {
            let selected = e.foreach_get_ints(h, "polygons", "select", 1)?;
            for (i, s) in sets.iter_mut().enumerate() {
                if hidden[i] == 0 && selected[i] != 0 { *s = id; }
            }
        }
    }
    write_sets(e,h,&sets)?;
    Ok("FINISHED")
}

pub(super) fn face_set_visibility(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let mode = choice(k,"mode","TOGGLE", &["TOGGLE","SHOW_ACTIVE","HIDE_ACTIVE"])?;
    let id = count(k, "active_face_set", 0, 0, i32::MAX as u32)? as i32;
    let h = object(e,t)?;
    let mut hidden = visibility_columns(e,h)?;
    let sets = face_sets(e,h)?;
    if (mode == "TOGGLE" && hidden[2].iter().any(|&x| x != 0)) || (mode != "HIDE_ACTIVE" && sets.is_none()) {
        e.mesh_paint_clear_visibility(h)?;
        return Ok("FINISHED");
    }
    if let Some(sets) = sets {
        for (s, hide) in sets.into_iter().zip(&mut hidden[2]) {
            if mode == "TOGGLE" || s == id { *hide = i32::from(mode == "HIDE_ACTIVE" || (mode == "TOGGLE" && s != id)); }
        }
    } else { hidden[2].fill(1); }
    let g = e.mesh_geometry(h)?;
    let ce = e.foreach_get_ints(h,"loops","edge_index",1)?;
    write_visibility(e,h,&g,&ce,hidden,true)?;
    Ok("FINISHED")
}

pub(super) fn face_set_init(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let mode = choice(k, "mode", "LOOSE_PARTS", &["LOOSE_PARTS", "MATERIALS", "NORMALS", "UV_SEAMS", "CREASES", "BEVEL_WEIGHT", "SHARP_EDGES", "FACE_SET_BOUNDARIES"])?;
    let threshold = number(k, "threshold", 0.5, 0., 1.)?;
    let h = object(e,t)?;
    let g = e.mesh_geometry(h)?;
    let fs = faces(&g);
    if fs.len() == 0 { return Ok("CANCELLED"); }
    let hidden = e.foreach_get_ints(h, "polygons", "hide", 1)?;
    let mut sets = face_sets(e,h)?.unwrap_or_else(|| vec![1; fs.len()]);
    if mode == "MATERIALS" {
        for (i, id) in sets.iter_mut().enumerate() {
            if hidden[i] == 0 { *id = g.material_indices.get(i).copied().unwrap_or(0) + 1; }
        }
    } else {
        let previous = if mode == "FACE_SET_BOUNDARIES" { sets.clone() } else { Vec::new() };
        let edge_flags = if matches!(mode, "UV_SEAMS" | "SHARP_EDGES") {
            let attr = if mode == "UV_SEAMS" { "uv_seam" } else { "sharp_edge" };
            e.mesh_paint_int_column(h, attr, MeshAttributeDomain::Edge, true)?
        } else { None };
        let edge_weight = if matches!(mode, "CREASES" | "BEVEL_WEIGHT") {
            let attr = if mode == "CREASES" { "crease_edge" } else { "bevel_weight_edge" };
            e.mesh_paint_float_column(h, attr, MeshAttributeDomain::Edge)?
        } else { None };
        let normals = if mode == "NORMALS" { (0..fs.len()).map(|f| face_normal(&g.positions, fs.vertices(f))).collect::<Vec<_>>() } else { Vec::new() };
        let ce = e.foreach_get_ints(h, "loops", "edge_index", 1)?;
        ba_sculpt::group_faces(fs, &ce, g.edges.len(), &hidden, &mut sets, |a, edge, b| match mode {
            "FACE_SET_BOUNDARIES" => previous[a] == previous[b],
            "NORMALS" => normals[a].dot(normals[b]).abs() > threshold,
            "UV_SEAMS" | "SHARP_EDGES" => edge_flags.as_ref().is_none_or(|v| v[edge] == 0),
            "CREASES" | "BEVEL_WEIGHT" => edge_weight.as_ref().map_or(0., |v| v[edge]) < threshold,
            _ => true,
        });
    }
    write_sets(e,h,&sets)?;
    Ok("FINISHED")
}

pub(super) fn face_normal(positions: &[[f32; 3]], verts: &[i32]) -> Vec3 {
    let mut n = Vec3::ZERO;
    if let Some(&last) = verts.last() {
        let mut prev = Vec3::from(positions[last as usize]);
        for &i in verts {
            let p = Vec3::from(positions[i as usize]);
            n += prev.cross(p);
            prev = p;
        }
    }
    n.try_normalize().unwrap_or(Vec3::Z)
}

pub(super) fn face_set_colors(e: &mut NativeEngine, _: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let h = object(e,t)?;
    let Some(sets) = face_sets(e,h)?.filter(|v| !v.is_empty()) else { return Ok("CANCELLED"); };
    let mesh = e.ptr(h, "data")?.ok_or_else(|| ShimError::missing("mesh data"))?;
    let seed = e.value(mesh)?.int("face_sets_color_seed") as i32;
    let fraction = ba_sculpt::hash_int(seed as u32) as f32 * (u32::MAX as f32).recip();
    let index = ((sets.len() as f32 * fraction) as usize).min(sets.len() - 1);
    e.mesh_paint_set_face_colors(h, sets[index], seed.wrapping_add(1))?;
    Ok("FINISHED")
}

pub(super) fn persistent_base(e: &mut NativeEngine, _: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let h = object(e,t)?;
    let g = e.mesh_geometry(h)?;
    let normals = ba_sculpt::vertex_normals(&g.positions, &g.face_offsets, &g.corner_verts);
    e.transaction(|e| {
        let attrs = e.mesh_attributes(h)?;
        if attrs.iter().any(|a| a.name == ".sculpt_persistent_disp") {
            e.mesh_attribute_remove(h,".sculpt_persistent_disp")?;
        }
        for (name, col) in [(".sculpt_persistent_co",g.positions.as_flattened()),(".sculpt_persistent_no",normals.as_flattened())] {
            e.mesh_attribute_set(h,name,MeshAttributeDomain::Point,MeshAttributeType::FloatVector,MeshAttributeValues::Floats(col))?;
        }
        Ok(())
    })?;
    Ok("FINISHED")
}

pub(super) fn mask_init(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let mode = choice(k,"mode","RANDOM_PER_VERTEX", &["RANDOM_PER_VERTEX","RANDOM_PER_FACE_SET","RANDOM_PER_LOOSE_PART"])?;
    let h = object(e,t)?;
    let g = e.mesh_geometry(h)?;
    let f = faces(&g);
    if f.len() == 0 { return Ok("CANCELLED"); }
    let hidden = e.foreach_get_ints(h,"vertices","hide",1)?;
    let mut masks = mask_data(e,h)?.unwrap_or_else(||vec![0.;g.positions.len()]);
    let seed = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).map_or(0, |t|t.as_secs() as u32);
    let random = |i: u32|ba_sculpt::hash_int(i.wrapping_add(seed)) as f32 * (u32::MAX as f32).recip();
    let sets = if mode == "RANDOM_PER_FACE_SET" {
        let sets = face_sets(e,h)?.unwrap_or_else(||vec![1;f.len()]);
        let mut vert_sets = vec![0;g.positions.len()];
        for (i, id) in sets.into_iter().enumerate() {
            for &v in f.vertices(i) { vert_sets[v as usize] = vert_sets[v as usize].max(id); }
        }
        vert_sets
    } else { Vec::new() };
    let islands = if mode == "RANDOM_PER_LOOSE_PART" {
        let hidden_faces = e.foreach_get_ints(h,"polygons","hide",1)?;
        ba_sculpt::visible_face_islands(f,&hidden_faces,g.positions.len())
    } else { Vec::new() };
    for (i,m) in masks.iter_mut().enumerate() {
        if hidden[i] == 0 {
            *m = random(match mode {
                "RANDOM_PER_FACE_SET" => sets[i] as u32,
                "RANDOM_PER_LOOSE_PART" => u32::from(islands[i]),
                _ => i as u32,
            });
        }
    }
    write_mask(e,h,&masks)?;
    Ok("FINISHED")
}

pub(super) fn color<const MODE: u8>(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let h = object(e,t)?;
    let (gain, offset) = match MODE {
        0 => {
            let brightness = number(k, "brightness", 0., -100., 100.)? / 100.;
            let contrast = number(k, "contrast", 0., -100., 100.)?;
            let delta = contrast / 200.;
            if contrast > 0. {
                let gain = (1. - delta * 2.).max(f32::EPSILON).recip();
                (gain, gain * (brightness - delta))
            } else {
                let gain = (1. + delta * 2.).max(0.);
                (gain, gain * brightness - delta)
            }
        }
        2 => (number(k, "gain", 1., 0., f32::MAX.into())?, number(k, "offset", 0., -1., 1.)?),
        _ => (0., 0.),
    };
    let hsv = if MODE == 1 { [number(k,"h",0.5,0.,1.)?, number(k,"s",1.,0.,2.)?, number(k,"v",1.,0.,2.)?] } else { [0.;3] };
    let ok = e.mesh_paint_color_operation(h, MODE == 3, MODE == 4, |mut rgba| {
        match MODE {
            0 => { for v in &mut rgba[..3] { *v = gain * *v + offset; } }
            1 => ba_sculpt::adjust_hsv(&mut rgba, hsv),
            2 => { for v in &mut rgba[..3] { *v = gain * (*v + offset); } }
            _ => (),
        }
        rgba
    })?;
    Ok(if ok { "FINISHED" } else { "CANCELLED" })
}
