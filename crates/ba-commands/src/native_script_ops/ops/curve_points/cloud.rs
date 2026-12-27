use super::*;
use super::super::blender_random::{BlenderRandom, seed};

fn data(e: &NativeEngine, ob: Handle, editable: bool) -> Option<Handle> {
    let ob_value = e.value(ob).ok()?;
    if ob_value.int("type") != 28 || editable && (ob_value.int("mode") & 1 == 0 || ob_value.ptr("id.lib") != 0) { return None; }
    let cloud = e.ptr(ob, "data").ok()??;
    (!editable || e.value(cloud).ok()?.ptr("id.lib") == 0).then_some(cloud)
}

pub(super) fn poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).and_then(|ob| data(e, ob, false)).is_some()
}
pub(super) fn edit_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).and_then(|ob| data(e, ob, true)).is_some()
}
pub(super) fn attribute_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.active(e).and_then(|ob| data(e, ob, true)).is_some_and(|h| e.pointcloud_active_attribute(h).is_ok_and(|p| p.is_some()))
}

fn objects(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle,Handle)>> {
    let mut seen = std::collections::HashSet::new();
    Ok(t.active(e).into_iter().chain(t.selected(e)?)
        .filter(|&ob| seen.insert(ob.old()))
        .filter_map(|ob| data(e,ob,true).map(|cloud| (ob,cloud))).collect())
}

pub(super) fn selection(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets, random: bool) -> Rna<&'static str> {
    let mut seen = std::collections::HashSet::new();
    let clouds = objects(e,t)?.into_iter().map(|(_,cloud)| cloud).filter(|h| seen.insert(h.old())).collect::<Vec<_>>();
    let mut mask = Vec::new();
    if random {
        let seed = seed(a)?;
        let prob = number(a,"probability",0.5,0.,1.)?;
        for cloud in clouds {
            let mut rng = BlenderRandom::new(seed);
            mask.clear();
            mask.extend((0..e.pointcloud_point_count(cloud)?).map(|_| rng.probability() <= prob));
            e.pointcloud_select_edit(cloud,"",Some(&mask))?;
        }
    } else {
        let action = choice(a,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?;
        let action = if action != "TOGGLE" { action } else {
            let mut any = false;
            for &cloud in &clouds { any |= e.pointcloud_any_selected(cloud)?; if any { break; } }
            if any { "DESELECT" } else { "SELECT" }
        };
        for cloud in clouds { e.pointcloud_select_edit(cloud, action, None)?; }
    }
    Ok(FINISHED)
}

pub(super) fn topology(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets, op: &str, reports:&mut Vec<String>) -> Rna<&'static str> {
    let objects = objects(e,t)?;
    let translate = a.get("TRANSFORM_OT_translate").map(|v| v.as_object()
        .ok_or_else(||ShimError::value("TRANSFORM_OT_translate expects operator properties"))).transpose()?;
    if op == "SEPARATE" {
        let mut new = std::collections::HashMap::new();
        let mut changed = false;
        for (object, cloud) in objects {
            let separated = match new.entry(cloud.old()) {
                std::collections::hash_map::Entry::Vacant(entry) => *entry.insert(e.pointcloud_separate_cloud(cloud)?),
                std::collections::hash_map::Entry::Occupied(entry) => *entry.get(),
            };
            if let Some(separated) = separated {
                e.pointcloud_separate_object(object, separated)?;
                changed = true;
            }
        }
        return Ok(done(changed));
    }
    let translate=translate.filter(|_|op=="MOVE");
    e.transaction(|e|{
        let mut seen=std::collections::HashSet::new();
        let mut changed=false;
        for (_,cloud) in objects.into_iter().filter(|(_,cloud)|seen.insert(cloud.old())) {
            changed|=e.pointcloud_topology_edit(cloud,op!="DELETE")?;
        }
        if changed && let Some(args)=translate {
            let transform=super::super::extension("transform.translate")
                .ok_or_else(||ShimError::missing("transform.translate"))?;
            (transform.run)(e,args,t,reports)?;
        }
        Ok(FINISHED)
    })
}

pub(super) fn attribute(e: &mut NativeEngine, a: &Map<String,Value>, t: &Targets) -> Rna<&'static str> {
    let Some((name, ty)) = t.active(e).and_then(|ob| data(e,ob,true)).map(|h| e.pointcloud_active_attribute(h)).transpose()?.flatten() else { return Ok(CANCELLED); };
    if t.invoked() {return Ok("INTERFACE");}
    let (prop, n, integral, default) = match ty {
        0 => ("value_bool", 1, true, 0.),
        1 | 3 => ("value_int", 1, true, 0.),
        2 | 4 => ("value_int_vector_2d", 2, true, 0.),
        5 => ("value_float", 1, false, 0.),
        6 => ("value_float_vector_2d", 2, false, 0.),
        7 => ("value_float_vector_3d", 3, false, 0.),
        9 | 10 => ("value_color", 4, false, 1.),
        13 => ("value_float_vector_4d", 4, false, 0.),
        _ => return Ok(CANCELLED),
    };
    let mut parsed = [default;4];
    let parse = |v: &Value| -> Rna<f64> {
        let found = if integral { v.as_i64().and_then(|i| i32::try_from(i).ok()).map(f64::from) }
            else { v.as_f64().and_then(|i| ((i as f32).is_finite()).then_some(i as f32 as f64)) };
        found.ok_or_else(|| ShimError::value(format!("invalid {prop}")))
    };
    if ty == 0 {
        parsed[0] = if boolean(a,prop,false)? { 1. } else { 0. };
    } else if let Some(value) = a.get(prop) {
        if n == 1 { parsed[0] = parse(value)?; }
        else {
            let list = value.as_array().filter(|a| a.len() == n).ok_or_else(|| ShimError::value(format!("{prop} expects {n} values")))?;
            for (slot, value) in parsed.iter_mut().zip(list) { *slot = parse(value)?; }
        }
    }
    let mut seen = std::collections::HashSet::new();
    for (_, cloud) in objects(e,t)?.into_iter().filter(|(_,h)| seen.insert(h.old())) {
        e.pointcloud_set_attribute(cloud, &name, ty, parsed)?;
    }
    Ok(FINISHED)
}
