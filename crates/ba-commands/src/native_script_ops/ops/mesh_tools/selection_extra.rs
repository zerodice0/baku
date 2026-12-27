use super::*;
use crate::native_script_ops::ops::blender_random::{BlenderRandom, seed};

fn domain(mode: u8) -> usize {
    mode.trailing_zeros() as usize
}

pub(super) fn random(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let initial_seed = seed(k)?;
    let ratio = number(k, "ratio", 0.5, 0., 1.)?;
    let on = choice(k, "action", "SELECT", &["SELECT", "DESELECT"])? == "SELECT";
    let mode = e.mesh_select_mode()?;
    let d = domain(mode);
    for (index,o) in edit_objects(e,t)?.into_iter().enumerate() {
        let seed = if index == 0 { initial_seed } else {
            let id = e.value(o)?;
            let hash = id.string("id.name").bytes().fold(5381u32, |h, byte| {
                h.wrapping_mul(33).wrapping_add((byte as i8 as i32) as u32)
            });
            initial_seed.wrapping_add(hash)
        };
        let mesh = e.bmesh_read(o)?;
        let mut state = e.mesh_edit_selection(o)?;
        let mut visible: Vec<_> = state.hidden[d].iter().enumerate().filter_map(|(i, &hidden)| (hidden == 0).then_some(i)).collect();
        let n = (ratio * visible.len() as f32) as usize;
        BlenderRandom::new(seed).shuffle(&mut visible);
        for &i in &visible[..n] {
            state.flags[d][i] = i32::from(on);
        }
        state.reconcile(&mesh, mode);
        e.mesh_write_edit_selection(o, &state)?;
        clear_uv_selection(e, o)?;
    }
    DONE
}

fn clear_uv_selection(e: &mut NativeEngine, object: Handle) -> Rna<()> {
    let h = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh"))?;
    let attrs = e.mesh_attributes(h)?;
    for name in [".uv_select_vert", ".uv_select_edge", ".uv_select_face"] {
        if attrs.iter().any(|a| a.name == name) {
            e.mesh_attribute_remove(h, name)?;
        }
    }
    Ok(())
}

fn active_bool(e: &NativeEngine, object: Handle) -> Rna<Option<(String, &'static str)>> {
    let h = e.ptr(object, "data")?.ok_or_else(|| ShimError::missing("mesh"))?;
    let index = e.value(h)?.int("attributes_active_index");
    let Some(index) = usize::try_from(index).ok() else { return Ok(None); };
    Ok(e.mesh_attributes(h)?.into_iter().nth(index).filter(|a| a.data_type == "BOOLEAN" && a.domain != "CORNER").map(|a|(a.name,a.domain)))
}

pub(super) fn attribute_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    edit_poll(e,t,mode) && t.active(e).is_some_and(|o| active_bool(e,o).is_ok_and(|a| a.is_some()))
}

pub(super) fn by_attribute(e: &mut NativeEngine, _: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    use ba_core::bmesh::attrs::AttrElem;
    let mode = e.mesh_select_mode()?;
    for o in edit_objects(e,t)? {
        let Some((name, domain)) = active_bool(e,o)? else { continue; };
        let mesh = e.bmesh_read(o)?;
        let mut s = e.mesh_edit_selection(o)?;
        let d = match domain { "POINT" => 0, "EDGE" => 1, _ => 2 };
        let mut changed = false;
        for (i, f) in s.flags[d].iter_mut().enumerate() {
            if *f != 0 || s.hidden[d][i] != 0 { continue; }
            let value = match d {
                0 => mesh.attrs.point_attrs.iter().find(|x| x.name == name).and_then(|x| x.values.get(i)),
                1 => { let [v,w] = mesh.edges[i]; mesh.attrs.edge_attrs.iter().find(|x| x.name == name).and_then(|x| x.values.get(&edge(v,w))) }
                _ => mesh.attrs.face_attrs.iter().find(|x| x.name == name).and_then(|x| x.values.get(i)),
            };
            if value == Some(&AttrElem::Bool(true)) { *f = 1; changed = true; }
        }
        if changed {
            s.reconcile(&mesh, mode | (1 << d));
            e.mesh_write_edit_selection(o, &s)?;
            clear_uv_selection(e, o)?;
        }
    }
    DONE
}

pub(super) fn linked_pick(e: &mut NativeEngine, k: &Kw, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let index = |key| -> Rna<Option<usize>> {
        let v = k.get(key).map_or(Ok(-1), |v| v.as_i64().ok_or_else(|| ShimError::value(format!("'{key}={v}' expects an integer"))))?;
        Ok(usize::try_from(v).ok())
    };
    let (Some(obj), Some(i)) = (index("object_index")?,index("index")?) else { return CANCEL; };
    let objects = edit_objects(e,t)?;
    let Some(&o) = objects.get(obj) else { return CANCEL; };
    let mode = e.mesh_select_mode()?;
    let m = e.bmesh_read(o)?;
    let mut s = e.mesh_edit_selection(o)?;
    let (d,i)=if i<m.positions.len(){(0,i)}else if i<m.positions.len()+m.edges.len(){(1,i-m.positions.len())}
        else{(2,i-m.positions.len()-m.edges.len())};
    if s.hidden[d].get(i) != Some(&0) { return CANCEL; }
    let delimit = k.get("delimit").cloned().unwrap_or_else(|| if domain(mode) == 2 { json!(["SEAM"]) } else { json!([]) });
    if !delimit.as_array().is_some_and(|row| row.iter().all(|v| matches!(v.as_str(),Some("SEAM"|"SHARP"|"MATERIAL"|"NORMAL"|"UV")))) {
        return Err(ShimError::value(format!("'delimit={delimit}' expects Blender mesh delimiters")));
    }
    let mut region = EditSelection { flags: s.flags.each_ref().map(|f|vec![0;f.len()]), hidden: s.hidden.clone(), ..Default::default() };
    region.select_element(&m,d,i,true).map_err(invalid)?;
    region.linked(&m, &json!({"delimit":delimit}), 1<<d).map_err(invalid)?;
    let on = !flag(k,"deselect",false)?;
    let affected=if d==2{2..=2}else{0..=1};
    for d in affected {
        for (dst, src) in s.flags[d].iter_mut().zip(&region.flags[d]) {
            if *src != 0 { *dst = i32::from(on); }
        }
    }
    if mode & 3 == 0 && d < 2 {
        // Redo can name a vertex or edge even in face mode. Blender keeps
        // that component's vertex/edge flags without promoting it to faces.
        s.validate_history();
    } else {
        s.reconcile(&m, mode);
    }
    e.mesh_write_edit_selection(o,&s)?;
    clear_uv_selection(e,o)?;
    DONE
}
