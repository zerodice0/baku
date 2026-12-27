//! Background armature edit operations on the document's bone tree.
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, count, number};
use glam::Vec3;
use std::collections::{HashMap, HashSet};

pub(super) const FINISHED: &str = "FINISHED";
pub(super) const CANCELLED: &str = "CANCELLED";
const BONE: i64 = 1;
const HEAD: i64 = 2;
const TAIL: i64 = 4;
const SELECT: i64 = BONE | HEAD | TAIL;
const CONNECTED: i64 = 1 << 4;
const HIDDEN: i64 = 1 << 10;
const LOCKED_SELECTION: i64 = 1 << 21;
const LOCKED_EDIT: i64 = 1 << 19;

pub(super) fn boolean(kw: &Map<String, Value>, key: &str, default: bool) -> Rna<bool> {
    match kw.get(key) {
        None => Ok(default),
        Some(Value::Bool(value)) => Ok(*value),
        Some(value) => Err(ShimError::value(format!("'{key}' expects a boolean, got {value}"))),
    }
}

pub(super) fn text<'a>(kw: &'a Map<String, Value>, key: &str, default: &'a str) -> Rna<&'a str> {
    match kw.get(key) {
        None => Ok(default),
        Some(Value::String(value)) => Ok(value),
        Some(value) => Err(ShimError::value(format!("'{key}' expects a string, got {value}"))),
    }
}

pub(super) fn nested(kw: &Map<String, Value>, key: &str) -> Rna<Map<String, Value>> {
    match kw.get(key) {
        None => Ok(Map::new()),
        Some(Value::Object(value)) => Ok(value.clone()),
        Some(value) => Err(ShimError::value(format!("'{key}' expects an object, got {value}"))),
    }
}

pub(super) fn reject_extra(kw: &Map<String, Value>, allowed: &[&str]) -> Rna<()> {
    if let Some(key) = kw.keys().find(|key| !allowed.contains(&key.as_str())) {
        Err(ShimError::rna_type(format!("Converting py args to operator properties:: keyword \"{key}\" unrecognized")))
    } else {
        Ok(())
    }
}

pub(super) fn translation(kw: &Map<String, Value>) -> Rna<Vec3> {
    let kw = nested(kw, "TRANSFORM_OT_translate")?;
    reject_extra(&kw, &["value", "orient_type"])?;
    choice(&kw, "orient_type", "GLOBAL", &["GLOBAL"])?;
    let Some(value) = super::vector3(&kw, "value")? else { return Ok(Vec3::ZERO) };
    serde_json::from_value::<[f32; 3]>(value)
        .map(Vec3::from_array)
        .map_err(|err| ShimError::value(err.to_string()))
}

pub(super) fn object_and_data(e: &NativeEngine, t: &Targets) -> Rna<(Handle, Handle)> {
    let object = t.active(e).ok_or_else(|| ShimError::invalid("no active armature"))?;
    let data = e.ptr(object, "data")?.ok_or_else(|| ShimError::invalid("object has no armature"))?;
    Ok((object, data))
}

pub(super) fn is_armature(e: &NativeEngine, t: &Targets) -> bool {
    object_and_data(e, t).is_ok_and(|(ob, data)| {
        e.value(ob).is_ok_and(|v| v.ptr("id.lib") == 0) &&
        e.value(data).is_ok_and(|v| v.ty() == "bArmature" && v.ptr("id.lib") == 0)
    })
}

fn edit_mode(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "EDIT" && is_armature(e, t)
}

fn collection_mode(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    is_armature(e, t)
}

fn assign_mode(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    matches!(mode, "EDIT" | "POSE") && is_armature(e, t)
}

struct Bone {
    id: Handle,
    name: String,
    head: Vec3,
    tail: Vec3,
    roll: f32,
    radius: [f32; 2],
    parent: Option<Handle>,
    flag: i64,
    visible: bool,
}

impl Bone {
    fn selected(&self) -> bool { self.visible && self.flag & BONE != 0 }
    fn selectable(&self) -> bool { self.visible && self.flag & LOCKED_SELECTION == 0 }
    fn connected(&self) -> bool { self.flag & CONNECTED != 0 }
}

fn bones(e: &NativeEngine, arm: Handle) -> Rna<Vec<Bone>> {
    e.bones(arm)?.into_iter().map(|id| {
        let v = e.value(id)?;
        let (head, tail, roll, _, _, parent) = e.edit_bone_info(id)?;
        let flag = v.int("flag");
        Ok(Bone {
            id, name: v.string("name").to_owned(), head: head.into(), tail: tail.into(), roll,
            radius: [v.float("rad_head"), v.float("rad_tail")], parent, flag,
            visible: flag & HIDDEN == 0 && e.bone_visible_in_collections(id)?,
        })
    }).collect()
}

fn inverse_object(e: &NativeEngine, object: Handle) -> Rna<glam::DMat4> {
    let world = super::mesh_edit::object_world_dmat4(e, object)?;
    if world.determinant() == 0.0 { return Err(ShimError::value("armature matrix is singular")) }
    Ok(world.inverse())
}

fn cursor(e: &NativeEngine, object: Handle) -> Rna<Vec3> {
    let position = Vec3::from(e.value(e.active_scene()?)?.floats::<3>("cursor.location"));
    Ok(inverse_object(e, object)?.transform_point3(position.as_dvec3()).as_vec3())
}

fn geometry(e: &mut NativeEngine, bone: Handle, head: Vec3, tail: Vec3, roll: f32) -> Rna<()> {
    e.set_edit_bone_rest_geometry(bone, head.to_array(), tail.to_array(), roll)
}

fn new_bone(e: &mut NativeEngine, arm: Handle, name: &str, head: Vec3, tail: Vec3, parent: Option<Handle>, roll: f32) -> Rna<Handle> {
    let degenerate = head == tail;
    let bone = e.create_bone_with_roll(arm, name, head.to_array(),
        if degenerate { (head + Vec3::Y).to_array() } else { tail.to_array() }, parent, roll)?;
    if degenerate { geometry(e, bone, head, tail, roll)? }
    Ok(bone)
}

fn flag(e: &mut NativeEngine, bone: Handle, mask: i64, value: i64) -> Rna<()> {
    let old = e.value(bone)?.int("flag");
    let next = (old & !mask) | value;
    if old != next { e.set_armature_bone_flags(&[(bone, next)])? }
    Ok(())
}

fn batch_flags(e: &mut NativeEngine, bones: &[Bone], f: impl Fn(&Bone) -> i64) -> Rna<()> {
    let changes: Vec<_> = bones.iter().filter_map(|b| {
        let flags = f(b);
        (flags != b.flag).then_some((b.id, flags))
    }).collect();
    e.set_armature_bone_flags(&changes)
}

fn clear_selection(e: &mut NativeEngine, bones: &[Bone]) -> Rna<()> {
    let mut changes = Vec::new();
    for b in bones {
        let bits = e.value(b.id)?.int("flag");
        if bits & SELECT != 0 { changes.push((b.id, bits & !SELECT)); }
    }
    e.set_armature_bone_flags(&changes)
}

fn roll_to_z(head: Vec3, tail: Vec3, z: Vec3) -> f32 {
    let base = glam::Mat3::from_cols_array(&NativeEngine::bone_rest_matrix((tail - head).to_array(), 0.0));
    (z.dot(base.x_axis)).atan2(z.dot(base.z_axis))
}

fn primitive(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let (ob, arm) = object_and_data(e, t)?;
    let length = number(kw, "length", 1.0, 0.0, f32::MAX.into())?;
    let name = text(kw, "name", "Bone")?;
    let deform = boolean(kw, "use_deform", true)?;
    let space = choice(kw, "space", "OBJECT", &["WORLD", "OBJECT"])?;
    let align = choice(kw, "align", "UP", &["UP", "AXES", "3D_CURSOR", "3D_VIEW"])?;
    let inverse = inverse_object(e, ob)?;
    let head = cursor(e, ob)?;
    let (direction, z) = if align == "3D_CURSOR" {
        let s = e.active_scene()?;
        let a = e.value(s)?.floats::<3>("cursor.rotation_euler");
        let q = glam::Quat::from_euler(glam::EulerRot::XYZEx, a[0], a[1], a[2]);
        (q * Vec3::Y, q * Vec3::Z)
    } else if align == "3D_VIEW" {
        let view = if t.area_space(e).is_some_and(|(kind,_)| kind == 1) {
            super::viewport::Viewport::from_context(e,t)?.inverse_view
        } else { glam::Mat4::IDENTITY };
        (view.y_axis.truncate(), view.z_axis.truncate())
    } else if align == "AXES" { (Vec3::Y, Vec3::Z) }
    else { (Vec3::Z, -Vec3::Y) };
    let (direction, z) = if space == "WORLD" || matches!(align, "3D_VIEW" | "3D_CURSOR") {
        (inverse.transform_vector3(direction.as_dvec3()).as_vec3(), inverse.transform_vector3(z.as_dvec3()).as_vec3())
    } else { (direction, z) };
    let tail = head + direction * length;
    let bone = new_bone(e, arm, name, head, tail, None, roll_to_z(head, tail, z))?;
    for b in e.bones(arm)? {
        flag(e, b, SELECT, if b == bone { TAIL } else { 0 })?;
    }
    e.edit_bone_use_deform_set(bone, deform)?;
    e.set_armature_bone_radii(bone, length * 0.1, length * 0.05)?;
    if let Some(collection) = e.active_bone_collection(arm)? {
        e.bone_collection_assign(collection, bone, true)?;
    }
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

fn copy_collections(e: &mut NativeEngine, from: Handle, to: Handle) -> Rna<()> {
    for collection in e.bone_collection_items(from, "collections")? {
        e.bone_collection_assign(collection, to, true)?;
    }
    Ok(())
}

fn copy_bone(e: &mut NativeEngine, arm: Handle, source: &Bone, name: &str, parent: Option<Handle>, head: Vec3, tail: Vec3, roll: f32) -> Rna<Handle> {
    let bone = new_bone(e, arm, name, head, tail, parent, roll)?;
    e.copy_armature_bone_settings(source.id, bone, true)?;
    copy_collections(e, source.id, bone)?;
    let connection = if source.connected() && parent.is_some() { CONNECTED } else { 0 };
    flag(e, bone, i64::MAX, (source.flag & !(SELECT | CONNECTED)) | connection)?;
    Ok(bone)
}

fn duplicate(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (ob, arm) = object_and_data(e, t)?;
    let macro_args = if op == "duplicate_move" { nested(kw, "ARMATURE_OT_duplicate")? } else { Map::new() };
    reject_extra(&macro_args, &["do_flip_names"])?;
    let flip = boolean(if op == "duplicate_move" { &macro_args } else { kw }, "do_flip_names", false)?;
    let delta = if op == "duplicate_move" {
        super::transform::translate_edit_options(e,t,ob,&nested(kw,"TRANSFORM_OT_translate")?)?.0.as_vec3()
    } else { Vec3::ZERO };
    let search = if op == "duplicate_rename" {
        let s = text(kw, "search", "")?;
        if s.is_empty() { return Err(ShimError::value("No search term defined")) }
        s
    } else { "" };
    let replace = text(kw, "replace", "")?;
    let mut bones = bones(e, arm)?;
    let selection = joint_selection(e, &bones)?;
    for (b, bits) in bones.iter_mut().zip(selection) { b.flag = bits; }
    let active = e.armature_active_bone(arm)?;
    let mut copies = HashMap::new();
    let mut used: HashSet<_> = bones.iter().map(|b| b.name.clone()).collect();
    for b in bones.iter().filter(|b| b.selected()) {
        let parent = b.parent.map(|p| copies.get(&p).copied().unwrap_or(p));
        let flipped = flip.then(|| flipped_name(&b.name, false)).filter(|name| !used.contains(name));
        let name = flipped.as_deref().unwrap_or(&b.name);
        let renamed = (!search.is_empty()).then(|| name.replace(search, replace));
        let copy = copy_bone(e, arm, b, renamed.as_deref().unwrap_or(name), parent, b.head + delta, b.tail + delta, b.roll)?;
        if b.connected() && b.parent.is_some_and(|p| !copies.contains_key(&p)) {
            flag(e, copy, CONNECTED, 0)?;
        }
        used.insert(e.value(copy)?.string("name").to_owned());
        copies.insert(b.id, copy);
        flag(e, copy, SELECT, SELECT)?;
    }
    clear_selection(e, &bones)?;
    if op == "duplicate_move" { transform_joint_radii(e, &bones)?; }
    if let Some(active) = active.and_then(|b| copies.get(&b)) { e.set_armature_bone_focus(arm, Some(*active))? }
    e.sync_armature_poses(arm)?;
    for b in &bones {
        if let Some(&copy) = copies.get(&b.id) { copy_pose_settings(e, ob, b.id, copy)?; }
    }
    e.remap_duplicated_bone_links(ob,&copies,false)?;
    Ok(FINISHED)
}

fn copy_pose_settings(e: &mut NativeEngine, object: Handle, source: Handle, destination: Handle) -> Rna<()> {
    let source = e.find_pose_bone(object, e.value(source)?.string("name"))?;
    let destination = e.find_pose_bone(object, e.value(destination)?.string("name"))?;
    e.copy_pose_channel_configuration(source,destination)
}

fn click_extrude(e:&mut NativeEngine,t:&Targets)->Rna<&'static str> {
    let (ob,arm)=object_and_data(e,t)?;
    let snapshot=bones(e,arm)?;
    let active=e.armature_active_bone(arm)?;
    let Some((source,from_tail))=snapshot.iter().find(|b|b.visible&&(b.flag&TAIL!=0||Some(b.id)==active))
        .map(|b|(b,true)).or_else(||snapshot.iter().find(|b|b.visible&&b.flag&HEAD!=0).map(|b|(b,false)))
    else{return Ok(CANCELLED)};
    let event=t.member_value("event").filter(|_|t.invoked());
    let mut target=Vec3::from(e.value(t.scene(e)?)?.floats::<3>("cursor.location"));
    if t.invoked() {
        let Some(event)=event else{return Ok("PASS_THROUGH")};
        let px=|k|event.get(k).and_then(Value::as_f64).map(|x|x as f32);
        let (Some(x),Some(y))=(px("mouse_region_x"),px("mouse_region_y"))else{return Ok("PASS_THROUGH")};
        target=super::viewport::Viewport::from_context(e,t)?.world_at(glam::Vec2::new(x,y),target);
    }
    let world=super::mesh_edit::object_world_dmat4(e,ob)?;
    let inverse=world.inverse();
    let relative=target.as_dvec3()-world.w_axis.truncate();
    let mirrored=if e.value(arm)?.int("flag")&(1<<8)!=0 {
        let name=flipped_name(&source.name,false);
        snapshot.iter().find(|b|b.name==name&&b.id!=source.id)
    }else{None};
    clear_selection(e,&snapshot)?;
    for (b,offset) in std::iter::once((source,relative)).chain(mirrored.map(|b|(b,glam::DVec3::new(-relative.x,relative.y,relative.z)))) {
        let head=if from_tail{b.tail}else{b.head};
        let parent=if from_tail{Some(b.id)}else{b.parent};
        let tail=inverse.transform_vector3(offset).as_vec3();
        let direction=(b.tail-b.head).normalize_or_zero();
        let rest=glam::Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(direction.to_array(),b.roll));
        let child=new_bone(e,arm,&b.name,head,tail,parent,roll_to_z(head,tail,rest.z_axis))?;
        copy_collections(e,b.id,child)?;
        flag(e,child,SELECT|CONNECTED,TAIL|if from_tail{CONNECTED}else{0})?;
        let length=head.distance(tail);
        let source=e.value(b.id)?;
        let widths=[source.float("xwidth"),source.float("zwidth")];
        e.set_armature_bone_radii(child,b.radius[1],length*0.05)?;
        e.set_f64(child,"envelope_distance",f64::from(length*0.25))?;
        e.set_f64(child,"bbone_x",f64::from(widths[0]))?;
        e.set_f64(child,"bbone_z",f64::from(widths[1]))?;
        e.set_armature_bone_focus(arm,Some(child))?;
    }
    e.sync_armature_poses(arm)?;
    Ok(if event.and_then(|event|event.get("value")).and_then(Value::as_str)==Some("PRESS"){"FINISHED|PASS_THROUGH"}else{FINISHED})
}

fn extrude(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (ob, arm) = object_and_data(e, t)?;
    let is_macro = matches!(op, "extrude_move" | "extrude_forked");
    let args = if is_macro { nested(kw, "ARMATURE_OT_extrude")? } else { Map::new() };
    reject_extra(&args, &["forked"])?;
    let mut forked = boolean(if is_macro { &args } else { kw }, "forked", op == "extrude_forked")?;
    let mirror=e.value(arm)?.int("flag")&(1<<8)!=0;
    let delta = if is_macro {
        super::transform::translate_edit_options(e,t,ob,&nested(kw,"TRANSFORM_OT_translate")?)?.0.as_vec3()
    } else { Vec3::ZERO };
    let bones = bones(e, arm)?;
    let mut last = None;
    let by_id:HashMap<_,_>=bones.iter().map(|b|(b.id,b)).collect();
    let by_name:HashMap<_,_>=if mirror{bones.iter().map(|b|(b.name.as_str(),b)).collect()}else{HashMap::new()};
    let mut handled=HashSet::new();
    for source in &bones {
        if !source.visible||handled.contains(&source.id){continue}
        let from_tail=source.flag&(TAIL|BONE)!=0;
        if !from_tail&&(source.flag&HEAD==0||source.parent.is_some_and(|p|by_id[&p].flag&TAIL!=0)){continue}
        let counterpart=if mirror {
            let name=flipped_name(&source.name,false);
            by_name.get(name.as_str()).copied().filter(|b|b.id!=source.id)
        }else{None};
        if counterpart.is_some(){forked=false;}
        let second=counterpart.or_else(||(mirror&&forked).then_some(source));
        for (side,b) in std::iter::once(source).chain(second).enumerate() {
            let (head,parent) = if from_tail {(b.tail,Some(b.id))} else {(b.head,b.parent)};
            let offset=if side==0{delta}else{Vec3::new(-delta.x,delta.y,delta.z)};
            let tail = head + offset;
            let roll = if tail == head { 0.0 } else {
                let direction = (b.tail-b.head).normalize_or_zero();
                let rest = glam::Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(direction.to_array(),b.roll));
                let normal=if is_macro&&direction!=Vec3::ZERO{
                    glam::Quat::from_rotation_arc(direction,offset.normalize())*rest.z_axis
                }else{rest.z_axis};
                roll_to_z(head,tail,normal)
            };
            let fork_name=second.filter(|_|forked).map(|_|format!("{}_{}",b.name,if side==0{"L"}else{"R"}));
            let child = new_bone(e,arm,fork_name.as_deref().unwrap_or(&b.name),head,tail,parent,roll)?;
            e.copy_armature_bone_settings(b.id,child,true)?;
            e.set_i32(child,"bbone_segments",1)?;
            copy_collections(e,b.id,child)?;
            let connected=from_tail||(parent.is_some()&&b.connected());
            let select=if !from_tail||side==0{TAIL}else{0};
            let relative=if from_tail{b.flag&(1<<23)}else{0};
            flag(e,child,i64::MAX,select|relative|if connected{CONNECTED}else{0})?;
            let radius=b.radius[1];
            let r=if is_macro&&tail==head{0.}else if is_macro&&from_tail{
                bones.iter().find(|c|c.connected()&&c.parent==Some(b.id)).map_or(radius,|c|c.radius[0])
            }else{radius};
            e.set_armature_bone_radii(child,r,if is_macro&&tail!=head{head.distance(tail)*0.1}else{r})?;
            if is_macro&&from_tail&&tail==head{e.set_armature_bone_radii(b.id,b.radius[0],b.radius[0])?;}
            handled.insert(b.id);
            last=Some(child);
        }
    }
    if last.is_none(){return Ok(CANCELLED);}
    clear_selection(e, &bones)?;
    if is_macro { transform_joint_radii(e, &bones)?; }
    if let Some(last) = last { e.set_armature_bone_focus(arm, Some(last))? }
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

fn delete_or_split(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, remove: bool) -> Rna<&'static str> {
    if remove { let _ = boolean(kw, "confirm", true)?; }
    let (_, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    let selected: HashSet<_> = bones.iter().filter(|b| b.selected()).map(|b| b.id).collect();
    for b in &bones {
        if b.parent.is_some_and(|p| if remove { selected.contains(&p) && !selected.contains(&b.id) } else { selected.contains(&p) != selected.contains(&b.id) }) {
            e.set_edit_bone_parent(b.id, None)?;
        }
    }
    if remove {
        for b in bones.iter().filter(|b| selected.contains(&b.id) && b.parent.is_none_or(|p| !selected.contains(&p))) {
            e.remove_bone(arm, b.id)?;
        }
    }
    e.reorder_armature_bones(arm, &bones.iter().map(|b| b.id).collect::<Vec<_>>())?;
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

fn separate(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let (object, armature) = object_and_data(e, t)?;
    let source = bones(e, armature)?;
    if !source.iter().any(Bone::selected) { return Ok(CANCELLED); }
    let action = e.bound_action(object)?;
    let on:HashSet<_>=source.iter().filter(|b|b.selected()).map(|b|b.name.as_str()).collect();
    let copy_object=e.object_copy_linked(object)?;
    let copy_armature=e.copy_id(armature)?;
    e.set_ptr(copy_object,"data",Some(copy_armature))?;
    e.set_i32(copy_object,"mode",0)?;
    if let Some((action, slot)) = action {
        let copy_action = e.copy_id(action)?;
        e.bind_action(copy_object, Some((copy_action, slot)))?;
    }
    for (id, remove_selected) in [(armature,true),(copy_armature,false)] {
        let snapshot=bones(e,id)?;
        let discard:HashSet<_>=snapshot.iter().filter(|b|on.contains(b.name.as_str())==remove_selected).map(|b|b.id).collect();
        for b in &snapshot {
            if !discard.contains(&b.id)&&b.parent.is_some_and(|p|discard.contains(&p)){
                e.set_edit_bone_parent(b.id,None)?;
            }
        }
        for b in snapshot.iter().filter(|b|discard.contains(&b.id)&&b.parent.is_none_or(|p|!discard.contains(&p))){
            e.remove_bone(id,b.id)?;
        }
        e.reorder_armature_bones(id, &snapshot.iter().map(|b| b.id).collect::<Vec<_>>())?;
        if remove_selected {
            let selected = e.bones(id)?.into_iter().filter_map(|bone| {
                let f = e.value(bone).ok()?.int("flag");
                (f & SELECT != 0).then_some((bone,f & !SELECT))
            }).collect::<Vec<_>>();
            e.set_armature_bone_flags(&selected)?;
        }
        e.sync_armature_poses(id)?;
    }
    e.remove_separated_pose_drivers(object, &on, true)?;
    e.remove_separated_pose_drivers(copy_object, &on, false)?;
    e.retarget_separated_bones(object, copy_object, &on)?;
    let mut selected=t.selected(e)?;
    if !selected.contains(&copy_object){selected.push(copy_object);}
    e.select(&selected,Some(object))?;
    Ok(FINISHED)
}

fn fill(e: &mut NativeEngine, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let (ob, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    let bits = joint_selection(e, &bones)?;
    let mut ends = Vec::new();
    for (b, bits) in bones.iter().zip(bits).filter(|(b,_)| b.selectable()) {
        if bits & HEAD != 0 && !b.connected() { ends.push((b.id,b.head,false)); }
        if bits & TAIL != 0 { ends.push((b.id,b.tail,true)); }
    }
    let mut cancel = |message: String| {
        reports.push(format!("ERROR: {message}"));
        Ok(CANCELLED)
    };
    let (head, tail, parent) = match ends.as_slice() {
        [] => return cancel("No joints selected".into()),
        &[(_, head, _)] => (head, cursor(e, ob)?, None),
        &[mut a, mut b] => {
            if a.0 == b.0 { return cancel("Same bone selected...".into()); }
            let cursor = cursor(e, ob)?;
            if a.1.distance_squared(cursor) < b.1.distance_squared(cursor) { std::mem::swap(&mut a,&mut b); }
            (a.1,b.1,a.2.then_some(a.0))
        }
        _ => return cancel(format!("Too many points selected: {}", ends.len())),
    };
    let bone = new_bone(e, arm, "Bone", head, tail, parent, 0.0)?;
    for (id, _, _) in ends { copy_collections(e, id, bone)?; }
    clear_selection(e, &bones)?;
    flag(e, bone, SELECT | CONNECTED, TAIL | if parent.is_some() { CONNECTED } else { 0 })?;
    e.set_armature_bone_radii(bone, 0.1, 0.05)?;
    e.set_armature_bone_focus(arm, Some(bone))?;
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

fn dissolve(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let (_, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    let mut child = HashMap::new();
    let mut forks = HashSet::new();
    for b in &bones {
        if let Some(parent) = b.parent.filter(|_| b.connected()) {
            if child.insert(parent, b).is_some() { forks.insert(parent); }
        }
    }
    let joint: HashMap<_,_> = bones.iter().zip(joint_selection(e, &bones)?)
        .map(|(b,bits)| (b.id,bits)).collect();
    let can_dissolve = |parent: Handle| !forks.contains(&parent) && joint[&parent] & TAIL != 0
        && child.get(&parent).is_some_and(|b| b.visible && joint[&b.id] & HEAD != 0);
    let mut changed = false;
    for root in &bones {
        if !root.visible || !can_dissolve(root.id)
            || root.connected() && root.parent.is_some_and(can_dissolve) { continue; }
        let mut tip = root.id;
        while can_dissolve(tip) {
            let next = child[&tip];
            for c in e.bone_children(next.id)? { e.set_edit_bone_parent(c, Some(root.id))?; }
            if e.armature_active_bone(arm)? == Some(next.id) { e.set_armature_bone_focus(arm, Some(root.id))?; }
            e.remove_bone(arm, next.id)?;
            tip = next.id;
        }
        let last = bones.iter().find(|b| b.id == tip).unwrap();
        geometry(e, root.id, root.head, last.tail, root.roll)?;
        flag(e, root.id, SELECT, endpoint_flags((joint[&root.id] & HEAD) | (joint[&last.id] & TAIL), None))?;
        changed = true;
    }
    if changed { e.sync_armature_poses(arm)?; }
    Ok(if changed { FINISHED } else { CANCELLED })
}

fn subdivide(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let n = count(kw, "number_cuts", 1, 1, 1000)? + 1;
    let (_, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    for b in bones.iter().filter(|b| b.selected()) {
        let children = e.bone_children(b.id)?;
        let mut parent = b.id;
        let mut head = b.head.lerp(b.tail, 1.0 / n as f32);
        let interpolate = |i: usize| b.radius[0] + (b.radius[1] - b.radius[0]) * i as f32 / n as f32;
        geometry(e, b.id, b.head, head, b.roll)?;
        e.set_armature_bone_radii(b.id, b.radius[0], interpolate(1))?;
        for i in 1..n {
            let tail = b.head.lerp(b.tail, (i + 1) as f32 / n as f32);
            let part = copy_bone(e, arm, b, &b.name, Some(parent), head, tail, b.roll)?;
            flag(e, part, SELECT | CONNECTED, (b.flag & SELECT) | CONNECTED)?;
            e.set_armature_bone_radii(part, interpolate(i), interpolate(i + 1))?;
            parent = part;
            head = tail;
        }
        for child in children { e.set_edit_bone_parent(child, Some(parent))? }
    }
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

fn parent(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, set: bool) -> Rna<&'static str> {
    let mode = if set { choice(kw, "type", "CONNECTED", &["CONNECTED", "OFFSET"])? } else { choice(kw, "type", "CLEAR", &["CLEAR", "DISCONNECT"])? };
    let (_, arm) = object_and_data(e, t)?;
    let active = e.armature_active_bone(arm)?;
    let bones = bones(e, arm)?;
    if set && active.is_none() { return Err(ShimError::value("Operation requires an active bone")); }
    if !set { sync_joints(e, &bones)?; }
    let eligible = if set { bones.iter().map(|b| b.flag).collect::<Vec<_>>() } else { joint_selection(e, &bones)? };
    if set && let Some(active) = active
        && let Some(b) = bones.iter().find(|b| b.id == active && b.selected())
        && !bones.iter().any(|b| b.id != active && b.selected() && b.flag & LOCKED_EDIT == 0)
    {
        if let Some(parent) = b.parent {
            e.set_edit_bone_use_connect(active, true)?;
            let radius = e.value(parent)?.float("rad_tail");
            e.set_armature_bone_radii(active, radius, b.radius[1])?;
        }
        return Ok(FINISHED);
    }
    for (b, _) in bones.iter().zip(eligible).filter(|(b, bits)| b.visible && bits & BONE != 0) {
        // Clearing deselects the old parent's tip even when the bones were not connected.
        if !set || b.connected() && mode == "OFFSET" && Some(b.id) != active {
            if let Some(parent) = b.parent { flag(e, parent, TAIL, 0)?; }
        }
        if set {
            let Some(active) = active.filter(|&a| a != b.id && b.flag & LOCKED_EDIT == 0) else { continue };
            let mut current = Some(active);
            while let Some(child) = current {
                current = e.ptr(child, "parent")?;
                if current == Some(b.id) {
                    e.set_edit_bone_parent(child, None)?;
                    break;
                }
            }
            e.set_edit_bone_use_connect(b.id, false)?;
            e.set_edit_bone_parent(b.id, Some(active))?;
            if mode == "CONNECTED" {
                let (_, tail, _, _, _, _) = e.edit_bone_info(active)?;
                let (old_head, old_tail, roll, _, _, _) = e.edit_bone_info(b.id)?;
                let offset = Vec3::from(tail) - Vec3::from(old_head);
                let radius = e.value(active)?.float("rad_tail");
                let mut descendants = Vec::new();
                let mut stack = e.bone_children(b.id)?;
                while let Some(child) = stack.pop() {
                    let (head, tail, roll, _, _, _) = e.edit_bone_info(child)?;
                    descendants.push((child, Vec3::from(head) + offset, Vec3::from(tail) + offset, roll));
                    stack.extend(e.bone_children(child)?);
                }
                geometry(e, b.id, tail.into(), Vec3::from(old_tail) + offset, roll)?;
                e.set_edit_bone_use_connect(b.id, true)?;
                e.set_armature_bone_radii(b.id, radius, b.radius[1])?;
                for (child, head, tail, roll) in descendants { geometry(e, child, head, tail, roll)?; }
            }
        } else if mode == "CLEAR" { e.set_edit_bone_parent(b.id, None)?; }
        else { e.set_edit_bone_use_connect(b.id, false)?; }
    }
    if !set {
        let after = self::bones(e, arm)?;
        sync_joints(e, &after)?;
    }
    e.reorder_armature_bones(arm, &bones.iter().map(|b| b.id).collect::<Vec<_>>())?;
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

fn switch_direction(e: &mut NativeEngine, t: &Targets) -> Rna<&'static str> {
    let (_, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    let selected: HashSet<_> = bones.iter().filter(|b| b.selected() && b.flag & LOCKED_EDIT == 0).map(|b| b.id).collect();
    let by_id: HashMap<_,_> = bones.iter().map(|b| (b.id, b)).collect();
    let branched: HashSet<_> = bones.iter().filter_map(|b| b.parent).collect();
    let mut seen = HashSet::new();
    let mut parents = Vec::new();
    for leaf in bones.iter().filter(|b| !branched.contains(&b.id)) {
        let mut node = Some(leaf.id);
        let mut child = None;
        while let Some(id) = node {
            if !seen.insert(id) { break }
            let b = by_id[&id];
            node = b.parent;
            if selected.contains(&id) {
                parents.push((b, child));
                child = Some(id);
            } else {
                child = None;
            }
        }
    }
    for b in &bones {
        if selected.contains(&b.id) || b.parent.is_some_and(|p| selected.contains(&p)) {
            e.set_edit_bone_parent(b.id, None)?;
        }
    }
    for (b, parent) in parents {
        geometry(e, b.id, b.tail, b.head, b.roll)?;
        if let Some(parent) = parent {
            e.set_edit_bone_parent(b.id, Some(parent))?;
            if b.tail == by_id[&parent].head { e.set_edit_bone_use_connect(b.id, true)?; }
        }
    }
    e.reorder_armature_bones(arm, &bones.iter().map(|b| b.id).collect::<Vec<_>>())?;
    e.sync_armature_poses(arm)?;
    Ok(FINISHED)
}

pub(super) fn flipped_name(name: &str, strip_numbers: bool) -> String {
    let (base, suffix) = name.rsplit_once('.').filter(|(_, n)| !n.is_empty() && n.bytes().all(|x| x.is_ascii_digit()))
        .map_or((name, ""), |(base, _)| (base, &name[base.len()..]));
    let bytes = base.as_bytes();
    let sep = |b: u8| matches!(b, b'.' | b'_' | b'-' | b' ');
    let swap = |b: u8| match b { b'L' => Some('R'), b'R' => Some('L'), b'l' => Some('r'), b'r' => Some('l'), _ => None };
    let mut flipped = None;
    if bytes.len() > 2 {
        let n = bytes.len() - 1;
        if sep(bytes[n - 1]) { flipped = swap(bytes[n]).map(|c| format!("{}{c}", &base[..n])); }
        if flipped.is_none() && sep(bytes[1]) { flipped = swap(bytes[0]).map(|c| format!("{c}{}", &base[1..])); }
    }
    if flipped.is_none() {
        let lowercase = base.to_ascii_lowercase();
        for (a, b) in [("left", "right"), ("right", "left")] {
            if let Some(i) = lowercase.find(a).filter(|&i| i == 0 || i + a.len() == base.len()) {
                let original = &base[i..i + a.len()];
                let replacement = if original.bytes().all(|c| c.is_ascii_uppercase()) { b.to_ascii_uppercase() }
                    else if original.as_bytes()[0].is_ascii_uppercase() { format!("{}{}", b[..1].to_ascii_uppercase(), &b[1..]) }
                    else { b.to_owned() };
                flipped = Some(format!("{}{replacement}{}", &base[..i], &base[i + a.len()..]));
                break;
            }
        }
    }
    match flipped {
        Some(mut result) => { if !strip_numbers { result.push_str(suffix); } result }
        None => name.to_owned(),
    }
}

fn autoside_name(name: &str, head: Vec3, tail: Vec3, axis: &str) -> Option<String> {
    let (i, pos, neg) = match axis { "YAXIS" => (1,"Bk","Fr"), "ZAXIS" => (2,"Top","Bot"), _ => (0,"L","R") };
    let sign = if head[i].abs() > 1e-6 { head[i] } else { tail[i] };
    if sign.abs() <= 1e-6 { return None; }
    let base = name.rsplit_once('.').filter(|(_, suffix)| matches!(*suffix, "L"|"R"|"l"|"r"|"Fr"|"Bk"|"Top"|"Bot"))
        .map_or(name, |(base, _)| base);
    Some(format!("{base}.{}", if sign > 0.0 { pos } else { neg }))
}

pub(super) fn rename_selected(e: &mut NativeEngine, arm: Handle, selected: &[Handle], kw: &Map<String, Value>, axis_key: Option<&str>) -> Rna<bool> {
    let axis = axis_key.map(|key| choice(kw, key, "XAXIS", &["XAXIS", "YAXIS", "ZAXIS"])).transpose()?;
    let strip = boolean(kw, "do_strip_numbers", false)?;
    let mut names = Vec::new();
    let mut eligible = axis.is_none();
    for &bone in selected {
        let value = e.value(bone)?;
        let name = value.string("name");
        let next = if let Some(axis) = axis {
            let [head,tail] = if axis_key==Some("axis") {["head","tail"]} else {["arm_head","arm_tail"]};
            let Some(next)=autoside_name(name,value.floats::<3>(head).into(),value.floats::<3>(tail).into(),axis) else {continue};
            eligible=true;
            next
        } else {
            flipped_name(name, strip)
        };
        if name != next { names.push((bone, name.to_owned(), next)); }
    }
    e.rename_armature_bones(arm, &names, axis.is_none())?;
    Ok(eligible)
}

fn selection(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (object, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    let active = e.armature_active_bone(arm)?;
    let by_handle: HashMap<_, _> = bones.iter().map(|b| (b.id, b)).collect();
    let visible_active = active.and_then(|id| by_handle.get(&id).copied()).filter(|b| b.visible);
    match op {
        "autoside_names" | "flip_names" => {
            let selected: Vec<_> = bones.iter().filter(|b| b.selected()).map(|b| b.id).collect();
            if selected.is_empty() && op == "autoside_names" { return Ok(CANCELLED) }
            if !rename_selected(e, arm, &selected, kw, (op == "autoside_names").then_some("type"))? {
                return Ok(CANCELLED);
            }
        }
        "hide" | "reveal" => {
            let reveal = op == "reveal";
            let option = boolean(kw, if reveal { "select" } else { "unselected" }, reveal)?;
            batch_flags(e, &bones, |b| {
                if reveal && b.flag & HIDDEN != 0 { (b.flag & !(HIDDEN | SELECT)) | if option { SELECT } else { 0 } }
                else if !reveal && b.visible && ((b.flag & BONE != 0) != option) { (b.flag & !SELECT) | HIDDEN }
                else { b.flag }
            })?;
            if reveal && option {
                for b in bones.iter().filter(|b| b.flag & HIDDEN != 0 && b.connected()) {
                    if let Some(parent) = b.parent { flag(e, parent, TAIL, TAIL)?; }
                }
            }
            sync_joints(e, &bones)?;
        }
        "select_all" => {
            let action = choice(kw, "action", "TOGGLE", &["TOGGLE", "SELECT", "DESELECT", "INVERT"])?;
            let turn_on = !bones.iter().any(|b| b.visible && b.flag & SELECT != 0);
            let on = |b: &Bone| match action {
                "SELECT" => true,
                "DESELECT" => false,
                "INVERT" => b.flag & BONE == 0,
                _ => turn_on,
            };
            batch_flags(e, &bones, |b| {
                if !b.selectable() { b.flag } else { (b.flag & !SELECT) | if on(b) { SELECT } else { 0 } }
            })?;
            for b in bones.iter().filter(|b| b.selectable() && b.connected() && on(b)) {
                if let Some(parent) = b.parent { flag(e, parent, TAIL, TAIL)?; }
            }
            sync_joints(e, &bones)?;
        }
        "select_mirror" => {
            let only_active = boolean(kw, "only_active", false)?;
            let extend = boolean(kw, "extend", false)?;
            let index: HashMap<_, _> = bones.iter().map(|b| (b.name.as_str(), b)).collect();
            let mirrored = |b: &Bone| {
                let name = flipped_name(&b.name, false);
                if name == b.name { None } else { index.get(name.as_str()).copied() }
            };
            batch_flags(e, &bones, |b| {
                if !b.selectable() { return b.flag }
                let other = mirrored(b).filter(|s| s.visible);
                if only_active && other.is_some_and(|s| Some(b.id) != active && Some(s.id) != active) { return b.flag }
                let bits = other.map_or(0, |s| {
                    endpoint_flags(s.flag, s.parent.filter(|_| s.connected()).and_then(|p| by_handle.get(&p)).map(|p|p.flag)) & SELECT
                });
                (if extend { b.flag } else { b.flag & !SELECT }) | bits
            })?;
            if let Some(mirror) = visible_active.and_then(mirrored).filter(|b| b.selectable()) {
                e.set_armature_bone_focus(arm, Some(mirror.id))?;
            }
            sync_joints(e, &bones)?;
        }
        "select_hierarchy" => {
            let direction = choice(kw, "direction", "PARENT", &["PARENT", "CHILD"])?;
            let extend = boolean(kw, "extend", false)?;
            let Some(a) = visible_active else { return Ok(CANCELLED) };
            let target = if direction == "PARENT" { a.parent.and_then(|p| by_handle.get(&p).copied()).filter(|b| b.selectable()) }
                else { bones.iter().find(|b| b.parent == active && b.selectable()) };
            let Some(target) = target else { return Ok(CANCELLED) };
            if !extend { flag(e, a.id, SELECT, 0)?; }
            flag(e, target.id, SELECT, SELECT)?;
            if target.connected() {
                if let Some(parent) = target.parent { flag(e, parent, TAIL, TAIL)?; }
            }
            e.set_armature_bone_focus(arm, Some(target.id))?;
            sync_joints(e, &bones)?;
        }
        "select_similar" => {
            let kind = choice(kw, "type", "LENGTH", &["LENGTH", "DIRECTION", "PREFIX", "SUFFIX", "CHILDREN", "CHILDREN_IMMEDIATE", "SIBLINGS", "BONE_COLLECTION", "COLOR", "SHAPE"])?;
            let threshold = number(kw, "threshold", 0.1, 0., 1.)?;
            let Some(a) = visible_active else { return Ok(CANCELLED) };
            let acol = if kind == "BONE_COLLECTION" { e.bone_collection_items(a.id,"collections")? } else { Vec::new() };
            let color = |e: &NativeEngine, id| -> Rna<(i64, [[u8;4];3])> {
                let value = e.value(id)?;
                let palette = value.int("color.palette_index");
                let mut colors = [[0;4];3];
                if palette < 0 {
                    for (out, field) in colors.iter_mut().zip(["solid", "select", "active"]) {
                        if let Some(color) = value.field(&format!("color.custom.{field}")) {
                            for (dest, src) in out.iter_mut().zip(color.bytes()) { *dest = *src; }
                        }
                    }
                }
                Ok((palette, colors))
            };
            let shape = |e: &NativeEngine, name| -> Rna<Option<u64>> {
                e.find_pose_bone(object, name).ok().map(|ch| e.value(ch).map(|v| v.ptr("custom"))).transpose()
            };
            let active_color = if kind == "COLOR" { Some(color(e, a.id)?) } else { None };
            let active_shape = if kind == "SHAPE" { shape(e, a.name.as_str())? } else { None };
            for b in bones.iter().filter(|b| b.selectable()) {
                let similar = match kind {
                    "LENGTH" => ((b.tail-b.head).length() - (a.tail-a.head).length()).abs() <= threshold * (a.tail-a.head).length(),
                    "DIRECTION" => (b.tail-b.head).normalize_or_zero().dot((a.tail-a.head).normalize_or_zero()) >= (threshold * std::f32::consts::PI).cos(),
                    "PREFIX" => b.name.split(['.', '_', '-']).next() == a.name.split(['.', '_', '-']).next(),
                    "SUFFIX" => b.name.rsplit(['.', '_', '-']).next() == a.name.rsplit(['.', '_', '-']).next(),
                    "SIBLINGS" => b.parent == a.parent,
                    "CHILDREN" => {
                        let mut p = b.parent;
                        while p.is_some() && p != active { p = p.and_then(|id| by_handle.get(&id)).and_then(|b| b.parent); }
                        p == active
                    }
                    "CHILDREN_IMMEDIATE" => b.parent == active,
                    "BONE_COLLECTION" => e.bone_collection_items(b.id, "collections")?.iter().any(|c| acol.contains(c)),
                    "COLOR" => Some(color(e, b.id)?) == active_color,
                    "SHAPE" => active_shape.is_some() && active_shape == shape(e, b.name.as_str())?,
                    _ => unreachable!(),
                };
                if similar { flag(e, b.id, SELECT, SELECT)?; }
            }
        }
        "select_linked" => {
            let all_forks = boolean(kw, "all_forks", false)?;
            let mut selected: HashSet<_> = bones.iter().filter(|b| b.visible && b.flag & SELECT != 0).map(|b| b.id).collect();
            let mut stack: Vec<_> = selected.iter().copied().collect();
            while let Some(id) = stack.pop() {
                let b = by_handle[&id];
                for next in b.parent.filter(|_| b.connected()).into_iter().chain(
                    bones.iter().filter(|child| child.parent == Some(id) && (child.connected() || all_forks)).map(|c| c.id)) {
                    if by_handle[&next].selectable() && selected.insert(next) { stack.push(next); }
                }
            }
            batch_flags(e, &bones, |b| b.flag | if selected.contains(&b.id) { SELECT } else { 0 })?;
        }
        "select_more" | "select_less" => {
            let more = op == "select_more";
            let effective: HashMap<_,_> = bones.iter().zip(joint_selection(e, &bones)?)
                .map(|(b, bits)| (b.id, bits)).collect();
            let mut tails = HashSet::new();
            let mut joints = HashSet::new();
            for b in bones.iter().filter(|b| b.selectable() && b.connected()) {
                let Some(parent) = b.parent else { continue };
                joints.insert(parent);
                let keep = if more { effective[&b.id] & (HEAD | TAIL) != 0 }
                    else { effective[&b.id] & effective[&parent] & BONE != 0 };
                if keep { tails.insert(parent); }
            }
            batch_flags(e, &bones, |b| {
                if !b.selectable() { return b.flag }
                let bits = effective[&b.id];
                let ends = if more && bits & (HEAD | TAIL) != 0 { HEAD | TAIL }
                    else if !more && bits & BONE != 0 { HEAD | TAIL }
                    else { 0 };
                let tail = if tails.contains(&b.id) { TAIL }
                    else if more || !joints.contains(&b.id) { ends & TAIL } else { 0 };
                (b.flag & !SELECT) | (ends & HEAD) | tail
            })?;
            sync_joints(e, &bones)?;
        }
        _ => unreachable!(),
    }
    Ok(FINISHED)
}

fn endpoint_flags(flag: i64, parent: Option<i64>) -> i64 {
    let bits = if let Some(parent) = parent {
        (flag & !HEAD) | if parent & TAIL != 0 { HEAD } else { 0 }
    } else { flag };
    (bits & !BONE) | if bits & (HEAD | TAIL) == HEAD | TAIL { BONE } else { 0 }
}

fn joint_selection(e: &mut NativeEngine, bones: &[Bone]) -> Rna<Vec<i64>> {
    bones.iter().map(|b| {
        let bits = e.value(b.id)?.int("flag");
        let parent = if b.connected() {
            b.parent.map(|p| e.value(p).map(|v| v.int("flag"))).transpose()?
        } else { None };
        Ok(endpoint_flags(bits, parent))
    }).collect()
}

fn sync_joints(e: &mut NativeEngine, bones: &[Bone]) -> Rna<()> {
    let changes: Vec<_> = bones.iter().zip(joint_selection(e, bones)?)
        .map(|(b, bits)| (b.id, bits)).collect();
    e.set_armature_bone_flags(&changes)
}

fn transform_joint_radii(e: &mut NativeEngine, bones: &[Bone]) -> Rna<()> {
    for child in bones.iter().filter(|b| b.connected()) {
        if let Some(parent) = child.parent {
            let head = e.value(parent)?.float("rad_head");
            e.set_armature_bone_radii(parent, head, child.radius[0])?;
        }
    }
    Ok(())
}

fn edit_bone_visible(e: &NativeEngine, bone: Handle) -> Rna<bool> {
    let flag = e.value(bone)?.int("flag");
    Ok(flag & HIDDEN == 0 && e.bone_visible_in_collections(bone)?)
}

fn symmetrized_bone(
    e: &NativeEngine,
    order: &[Handle],
    index: &HashMap<Handle, usize>,
    names: &HashMap<String, usize>,
    temp: &[Option<usize>],
    bone: Handle,
) -> Rna<Handle> {
    if let Some(&i) = index.get(&bone) {
        if let Some(dest) = temp[i] {
            return Ok(order[dest]);
        }
    }
    let name = e.value(bone)?.string("name").to_owned();
    let flip = flipped_name(&name, false);
    if flip != name {
        if let Some(&i) = names.get(&flip) {
            return Ok(order[i]);
        }
    }
    Ok(bone)
}

fn mirror_bone_collection_assignments(
    e: &mut NativeEngine,
    arm: Handle,
    source: Handle,
    target: Handle,
) -> Rna<()> {
    let source_collections = e.bone_collection_items(source, "collections")?;
    if source_collections.is_empty() {
        return Ok(());
    }
    let mut all = e.bone_collection_items(arm, "collections_all")?;
    let mut unassign = Vec::new();
    let mut assign = Vec::new();
    for collection in source_collections {
        let name = e.value(collection)?.string("name").to_owned();
        let flip = flipped_name(&name, false);
        if flip == name {
            continue;
        }
        let found = all
            .iter()
            .copied()
            .find(|&c| e.value(c).is_ok_and(|v| v.string("name") == flip));
        let flipped = match found {
            Some(c) => c,
            None => {
                let parent = e.bone_collection_parent(collection)?;
                let created = e.bone_collection_new(arm, &flip, parent)?;
                all.push(created);
                created
            }
        };
        unassign.push(collection);
        assign.push(flipped);
    }
    for collection in unassign {
        e.bone_collection_assign(collection, target, false)?;
    }
    for collection in assign {
        e.bone_collection_assign(collection, target, true)?;
    }
    Ok(())
}

fn symmetrize(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let direction: i64 = if choice(kw, "direction", "NEGATIVE_X", &["NEGATIVE_X", "POSITIVE_X"])? == "POSITIVE_X" { 1 } else { -1 };
    let color = boolean(kw, "copy_bone_colors", false)?;
    let (object, arm) = object_and_data(e, t)?;
    let mut order = e.bones(arm)?;
    let mut any_selected = false;
    for &id in &order {
        let bits = e.value(id)?.int("flag");
        if bits & BONE != 0 && edit_bone_visible(e, id)? {
            any_selected = true;
            break;
        }
    }
    if !any_selected {
        return Ok(CANCELLED);
    }
    let orig_len = order.len();
    let active = e.armature_active_bone(arm)?;

    // ED_armature_edit_sync_selection
    for &id in order.iter() {
        let bits = e.value(id)?.int("flag");
        if bits & LOCKED_SELECTION != 0 {
            continue;
        }
        let (_, _, _, _, connected, parent) = e.edit_bone_info(id)?;
        let parent_flag = if connected {
            parent.map(|p| e.value(p).map(|v| v.int("flag"))).transpose()?
        } else {
            None
        };
        let next = endpoint_flags(bits, parent_flag);
        if next != bits {
            flag(e, id, i64::MAX, next)?;
        }
    }

    let mut index: HashMap<Handle, usize> = order.iter().enumerate().map(|(i, &h)| (h, i)).collect();
    let mut names: HashMap<String, usize> = HashMap::with_capacity(orig_len);
    for (i, &id) in order.iter().enumerate() {
        names.insert(e.value(id)?.string("name").to_owned(), i);
    }
    let mut temp: Vec<Option<usize>> = vec![None; orig_len];

    // Pick the bones to mirror and remember their existing counterparts.
    for i in 0..orig_len {
        let id = order[i];
        let bits = e.value(id)?.int("flag");
        if !(bits & BONE != 0 && edit_bone_visible(e, id)?) {
            continue;
        }
        let name = e.value(id)?.string("name").to_owned();
        let flip = flipped_name(&name, false);
        if flip == name {
            flag(e, id, SELECT, 0)?;
            continue;
        }
        let Some(&m) = names.get(&flip) else { continue };
        let mirror = order[m];
        let mirror_flag = e.value(mirror)?.int("flag");
        if mirror_flag & BONE != 0 {
            let (head, tail, _, _, _, _) = e.edit_bone_info(id)?;
            let (mhead, mtail, _, _, _, _) = e.edit_bone_info(mirror)?;
            let mut delta = mhead[0] - head[0];
            if delta == 0.0 {
                delta = mtail[0] - tail[0];
                if delta == 0.0 {
                    flag(e, id, SELECT, 0)?;
                    flag(e, mirror, SELECT, 0)?;
                    continue;
                }
            }
            let sign = if delta < 0.0 { -1 } else { 1 };
            if sign == direction {
                flag(e, id, SELECT, 0)?;
                continue;
            }
            flag(e, mirror, SELECT, 0)?;
        }
        temp[i] = Some(m);
    }

    // Duplicate unique selected bones.
    for i in 0..orig_len {
        let id = order[i];
        let bits = e.value(id)?.int("flag");
        if temp[i].is_some() || bits & BONE == 0 || !edit_bone_visible(e, id)? {
            continue;
        }
        let name = e.value(id)?.string("name").to_owned();
        let flip = flipped_name(&name, false);
        if flip == name {
            continue;
        }
        let (head, tail, roll, _, _, parent) = e.edit_bone_info(id)?;
        let new_id = new_bone(e, arm, &flip, head.into(), tail.into(), parent, roll)?;
        e.copy_armature_bone_settings(id, new_id, true)?;
        copy_collections(e, id, new_id)?;
        flag(e, new_id, i64::MAX, bits)?;
        let actual = e.value(new_id)?.string("name").to_owned();
        let new_index = order.len();
        order.push(new_id);
        temp.push(Some(i));
        index.insert(new_id, new_index);
        names.insert(actual, new_index);
        temp[i] = Some(new_index);
    }

    let mut copies: HashMap<Handle, Handle> = HashMap::new();

    // Fix up the mirrored links for every original bone that has a counterpart.
    for i in 0..orig_len {
        let Some(dest_index) = temp[i] else { continue };
        let src = order[i];
        let dst = order[dest_index];
        let src_flag = e.value(src)?.int("flag");
        let dst_flag = e.value(dst)?.int("flag");
        copies.insert(src, dst);

        let (dst_head, _, _, _, _, _) = e.edit_bone_info(dst)?;
        let (_, _, _, _, _, src_parent) = e.edit_bone_info(src)?;
        let (parent, keep_connected) = match src_parent {
            Some(sp) => {
                let parent_sym = symmetrized_bone(e, &order, &index, &names, &temp, sp)?;
                let keep = src_flag & CONNECTED != 0;
                let keep = if parent_sym == sp && dst_head[0] != 0.0 { false } else { keep };
                (Some(parent_sym), keep)
            }
            None => (None, false),
        };
        let new_flag = (dst_flag & SELECT) | (src_flag & !SELECT);
        let final_flag = if keep_connected { new_flag } else { new_flag & !CONNECTED };
        let without_connection = final_flag & !CONNECTED;
        if e.value(dst)?.int("flag") != without_connection {
            flag(e, dst, i64::MAX, without_connection)?;
        }
        e.set_edit_bone_parent(dst, parent)?;
        if e.value(dst)?.int("flag") != final_flag {
            flag(e, dst, i64::MAX, final_flag)?;
        }
        e.copy_armature_bone_mirror_fields(src, dst, color)?;
        mirror_bone_collection_assignments(e, arm, src, dst)?;
    }

    // ED_armature_edit_transform_mirror_update
    for i in 0..order.len() {
        let id = order[i];
        let flag_bits = e.value(id)?.int("flag");
        if flag_bits & (HEAD | TAIL) == 0 || !edit_bone_visible(e, id)? {
            continue;
        }
        let name = e.value(id)?.string("name").to_owned();
        let flip = flipped_name(&name, false);
        if flip == name {
            continue;
        }
        let Some(&fi) = names.get(&flip) else { continue };
        let flip_id = order[fi];
        if flip_id == id {
            continue;
        }
        let (src_head, src_tail, src_roll, _, _, _) = e.edit_bone_info(id)?;
        let (dst_head, dst_tail, _, _, _, dst_parent) = e.edit_bone_info(flip_id)?;
        let do_tail = flag_bits & TAIL != 0;
        let do_head = flag_bits & HEAD != 0;
        let do_body = flag_bits & BONE != 0;
        let new_roll = -src_roll;
        let new_tail = if do_tail { Vec3::new(-src_tail[0], src_tail[1], src_tail[2]) } else { Vec3::from(dst_tail) };
        let new_head = if do_head { Vec3::new(-src_head[0], src_head[1], src_head[2]) } else { Vec3::from(dst_head) };
        let src_radiant_tail = e.value(id)?.float("rad_tail");
        let src_radiant_head = e.value(id)?.float("rad_head");

        let dst_flag = e.value(flip_id)?.int("flag");
        if do_head && dst_flag & CONNECTED != 0 {
            if let Some(parent) = dst_parent {
                let (phead, _, proll, _, _, _) = e.edit_bone_info(parent)?;
                e.set_edit_bone_rest_geometry(parent, phead, new_head.to_array(), proll)?;
                let prad_head = e.value(parent)?.float("rad_head");
                e.set_armature_bone_radii(parent, prad_head, src_radiant_head)?;
            }
        }
        e.set_edit_bone_rest_geometry(flip_id, new_head.to_array(), new_tail.to_array(), new_roll)?;
        let mut rad = [e.value(flip_id)?.float("rad_head"), e.value(flip_id)?.float("rad_tail")];
        let old_rad = rad;
        if do_head {
            rad[0] = src_radiant_head;
        }
        if do_tail {
            rad[1] = src_radiant_tail;
        }
        if rad != old_rad {
            e.set_armature_bone_radii(flip_id, rad[0], rad[1])?;
        }
        e.mirror_edit_bone_extra(id, flip_id, do_head, do_tail, do_body)?;
        if do_tail {
            let children = e.bone_children(flip_id)?;
            for child in children {
                let child_flag = e.value(child)?.int("flag");
                if child_flag & CONNECTED == 0 {
                    continue;
                }
                let (_, child_tail, child_roll, _, _, _) = e.edit_bone_info(child)?;
                e.set_edit_bone_rest_geometry(child, new_tail.to_array(), child_tail, child_roll)?;
                let child_rad_tail = e.value(child)?.float("rad_tail");
                e.set_armature_bone_radii(child, src_radiant_tail, child_rad_tail)?;
            }
        }
    }

    // Deselect the old bones, then select their mirrored counterparts.
    for i in 0..orig_len {
        let id = order[i];
        if edit_bone_visible(e, id)? {
            let flag_bits = e.value(id)?.int("flag");
            if flag_bits & SELECT != 0 {
                flag(e, id, SELECT, 0)?;
            }
        }
    }
    for i in 0..orig_len {
        let Some(dest_index) = temp[i] else { continue };
        let dest = order[dest_index];
        if !edit_bone_visible(e, dest)? {
            continue;
        }
        let flag_bits = e.value(dest)?.int("flag");
        if flag_bits & LOCKED_SELECTION != 0 {
            continue;
        }
        let (_, _, _, _, _, parent) = e.edit_bone_info(dest)?;
        let connected = flag_bits & CONNECTED != 0;
        if connected {
            if let Some(parent) = parent {
                let pflag = e.value(parent)?.int("flag");
                if pflag & TAIL == 0 {
                    flag(e, parent, TAIL, TAIL)?;
                }
            }
        }
        let next = (flag_bits & !SELECT) | SELECT;
        if next != flag_bits {
            flag(e, dest, i64::MAX, next)?;
        }
    }

    if let Some(act) = active {
        if let Some(&ai) = index.get(&act) {
            if let Some(dest_index) = temp[ai] {
                e.set_armature_bone_focus(arm, Some(order[dest_index]))?;
            }
        }
    }

    e.sync_armature_poses(arm)?;
    for i in 0..orig_len {
        let Some(dest_index) = temp[i] else { continue };
        let src = order[i];
        let dst = order[dest_index];
        copy_pose_settings(e, object, src, dst)?;
        let name = e.value(dst)?.string("name").to_owned();
        if let Ok(channel) = e.find_pose_bone(object, &name) {
            e.mirror_duplicated_pose_custom_shape(channel)?;
        }
    }
    e.remap_duplicated_bone_links(object, &copies, true)?;
    Ok(FINISHED)
}

fn collection(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (ob, arm) = object_and_data(e, t)?;
    let active = e.active_bone_collection(arm)?;
    if op == "collection_add" {
        let c = e.bone_collection_new(arm, "Bones", None)?;
        e.set_active_bone_collection(arm, Some(c))?;
        return Ok(FINISHED);
    }
    if op == "collection_remove" {
        let Some(active) = active else { return Ok(CANCELLED) };
        let all = e.bone_collection_items(arm, "collections_all")?;
        let index = all.iter().position(|&c| c == active).unwrap_or(0);
        e.bone_collection_remove(arm, active)?;
        let left = e.bone_collection_items(arm, "collections_all")?;
        e.set_active_bone_collection(arm, left.get(index).or_else(|| left.last()).copied())?;
        return Ok(FINISHED);
    }
    if op == "collection_move" {
        let up = choice(kw, "direction", "UP", &["UP", "DOWN"])? == "UP";
        let Some(active) = active else { return Ok(CANCELLED) };
        return Ok(if e.move_bone_collection(active, up)? { FINISHED } else { CANCELLED });
    }
    let edit = e.value(ob)?.int("mode") == 1;
    let is_new = matches!(op, "collection_create_and_assign" | "move_to_collection" | "assign_to_collection");
    let selected = if edit {
        let bones = bones(e, arm)?;
        sync_joints(e, &bones)?;
        let mut selected = Vec::new();
        for (b, bits) in bones.iter().zip(joint_selection(e, &bones)?) {
            if b.visible && bits & BONE != 0 { selected.push(b.id); }
        }
        selected
    } else {
        e.pose_bones(ob)?.into_iter().filter_map(|p| {
            let v = e.value(p).ok()?;
            (v.int("flag") & (1 << 6) != 0).then(|| e.find_bone(arm, v.string("name")).ok()).flatten()
        }).collect()
    };
    if matches!(op, "collection_select" | "collection_deselect") {
        let Some(c) = active else { return Ok(CANCELLED) };
        let on = op == "collection_select";
        for b in e.bone_collection_items(c,"bones")? {
            if edit { flag(e,b,SELECT,if on {SELECT} else {0})?; }
            else if let Ok(p) = e.find_pose_bone(ob,e.value(b)?.string("name")) { e.set_bool(p,"select",on)?; }
        }
        if edit {
            let snapshot = bones(e, arm)?;
            sync_joints(e, &snapshot)?;
        }
        return Ok(FINISHED);
    }
    let name = text(kw, if matches!(op,"move_to_collection"|"assign_to_collection") { "new_collection_name" } else { "name" }, "")?;
    let named_bone = if op == "collection_unassign_named" {
        Some(e.find_bone(arm, text(kw, "bone_name", "")?)?)
    } else { None };
    if selected.is_empty() && named_bone.is_none() { return Ok(CANCELLED) }
    let c = if is_new {
        let all = e.bone_collection_items(arm,"collections_all")?;
        if let Some(index) = kw.get("collection_index") {
            let i = index.as_i64().ok_or_else(|| ShimError::value(format!("'collection_index' expects an integer, got {index}")))?;
            if i >= 0 {
                *all.get(i as usize).ok_or_else(|| ShimError::value(format!("'collection_index' = {i} is out of range")))?
            } else {
                e.bone_collection_new(arm,name,None)?
            }
        } else { e.bone_collection_new(arm,name,None)? }
    } else if name.is_empty() {
        let Some(c) = active else { return Ok(CANCELLED) }; c
    } else {
        let Some(c) = e.bone_collection_items(arm,"collections_all")?.into_iter().find(|&c| e.value(c).is_ok_and(|v| v.string("name") == name)) else { return Ok(CANCELLED) };
        c
    };
    let assign = !matches!(op, "collection_unassign" | "collection_unassign_named");
    let mut changed = false;
    for b in named_bone.into_iter().chain(selected.into_iter().filter(|_| named_bone.is_none())) {
        if op == "move_to_collection" {
            for other in e.bone_collection_items(b,"collections")? {
                if other != c { changed |= e.bone_collection_assign(other,b,false)?; }
            }
        }
        changed |= e.bone_collection_assign(c,b,assign)?;
    }
    let created = is_new && kw.get("collection_index").and_then(Value::as_i64).is_none_or(|i| i < 0);
    if created { e.set_active_bone_collection(arm,Some(c))?; }
    if edit {
        let snapshot = bones(e, arm)?;
        sync_joints(e, &snapshot)?;
    }
    Ok(if changed || created { FINISHED } else { CANCELLED })
}

fn misc(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (ob, arm) = object_and_data(e, t)?;
    let bones = bones(e, arm)?;
    match op {
        "roll_clear" => {
            let roll = number(kw,"roll",0.,-f32::MAX as f64,f32::MAX as f64)?;
            for b in bones.iter().filter(|b| b.selected()) { geometry(e,b.id,b.head,b.tail,roll)?; }
        }
        "calculate_roll" => {
            let kind = choice(kw,"type","POS_X",&["POS_X","POS_Z","NEG_X","NEG_Z","GLOBAL_POS_X","GLOBAL_POS_Y","GLOBAL_POS_Z","GLOBAL_NEG_X","GLOBAL_NEG_Y","GLOBAL_NEG_Z","ACTIVE","VIEW","CURSOR"])?;
            let flip = boolean(kw,"axis_flip",false)?;
            let shortest = boolean(kw,"axis_only",false)?;
            let active = e.armature_active_bone(arm)?;
            let target = match kind {
                "GLOBAL_POS_X" => Some(Vec3::X), "GLOBAL_POS_Y" => Some(Vec3::Y), "GLOBAL_POS_Z" => Some(Vec3::Z),
                "GLOBAL_NEG_X" => Some(-Vec3::X), "GLOBAL_NEG_Y" => Some(-Vec3::Y), "GLOBAL_NEG_Z" => Some(-Vec3::Z),
                "VIEW" => {
                    let view = super::viewport::Viewport::from_context(e,t)?;
                    let axis = view.inverse_view.z_axis.truncate();
                    Some(inverse_object(e, ob)?.transform_vector3(axis.as_dvec3()).as_vec3())
                }
                "ACTIVE" => active.map(|id| e.api_edit_bone_matrix(id).map(|m| m.z_axis.truncate())).transpose()?,
                _ => None,
            };
            let cursor = (kind == "CURSOR").then(|| cursor(e,ob)).transpose()?;
            for b in bones.iter().filter(|b| b.selected()) {
                let y = (b.tail - b.head).normalize_or_zero();
                let axis = target.or_else(|| cursor.map(|p| p-b.head)).or_else(|| {
                    let p = bones.iter().find(|p| Some(p.id) == b.parent)?;
                    let p_axis = (p.tail-p.head).normalize_or_zero();
                    let normal = y.cross(p_axis);
                    Some(if kind.ends_with('X') { normal.cross(y) } else { normal } * if kind.starts_with("NEG") { -1. } else { 1. })
                });
                let Some(mut axis) = axis else { continue };
                if flip { axis = -axis; }
                if axis.cross(y).length_squared() <= f32::EPSILON { continue }
                let mut roll = roll_to_z(b.head,b.tail,axis);
                if shortest && roll.abs() > std::f32::consts::FRAC_PI_2 { roll -= roll.signum()*std::f32::consts::PI; }
                geometry(e,b.id,b.head,b.tail,roll)?;
            }
        }
        "align" => {
            let Some(active) = e.armature_active_bone(arm)? else { return Ok(CANCELLED) };
            let Some(a) = bones.iter().find(|b| b.id == active) else { return Ok(CANCELLED) };
            let editable = |b: &&Bone| b.selected() && b.flag & LOCKED_EDIT == 0;
            let count = bones.iter().filter(editable).count();
            for b in bones.iter().filter(|b| if count<=1 {b.id==active} else {editable(b)}) {
                let target = if count<=1 { bones.iter().find(|p| Some(p.id) == b.parent) }
                    else { (b.id != active).then_some(a) };
                if let Some(target) = target {
                    let (head, tail, _, _, _, _) = e.edit_bone_info(b.id)?;
                    let head=Vec3::from(head);
                    let tail = head + (target.tail-target.head).normalize_or_zero() * head.distance(tail.into());
                    let mut descendants = Vec::new();
                    let mut queue = e.bone_children(b.id)?;
                    while let Some(child) = queue.pop() {
                        let (h,t,roll,_,connected,_) = e.edit_bone_info(child)?;
                        if connected {
                            descendants.push((child,Vec3::from(h),Vec3::from(t),roll));
                            queue.extend(e.bone_children(child)?);
                        }
                    }
                    let offset=tail-Vec3::from(e.edit_bone_info(b.id)?.1);
                    geometry(e,b.id,head,tail,target.roll)?;
                    for (child,head,tail,roll) in descendants { geometry(e,child,head+offset,tail+offset,roll)?; }
                }
            }
        }
        _ => unreachable!(),
    }
    Ok(FINISHED)
}

macro_rules! ops {
    ($($id:literal => [$($kw:literal),*] $poll:ident $run:expr;)*) => {
        pub(super) const OPS: &[Op] = &[$(Op {
            id: concat!("armature.", $id), keys: &[$($kw),*], poll: $poll, run: $run,
        }),*];
    };
}

ops! {
    "bone_primitive_add" => ["name", "space", "align", "length", "use_deform"] edit_mode |e,k,t,_| primitive(e,k,t);
    "click_extrude" => [] edit_mode |e,_,t,_| click_extrude(e,t);
    "extrude" => ["forked"] edit_mode |e,k,t,_| extrude(e,k,t,"extrude");
    "extrude_move" => ["ARMATURE_OT_extrude", "TRANSFORM_OT_translate"] edit_mode |e,k,t,_| extrude(e,k,t,"extrude_move");
    "extrude_forked" => ["ARMATURE_OT_extrude", "TRANSFORM_OT_translate"] edit_mode |e,k,t,_| extrude(e,k,t,"extrude_forked");
    "duplicate" => ["do_flip_names"] edit_mode |e,k,t,_| duplicate(e,k,t,"duplicate");
    "duplicate_move" => ["ARMATURE_OT_duplicate", "TRANSFORM_OT_translate"] edit_mode |e,k,t,_| duplicate(e,k,t,"duplicate_move");
    "duplicate_rename" => ["do_flip_names", "search", "replace"] edit_mode |e,k,t,_| duplicate(e,k,t,"duplicate_rename");
    "delete" => ["confirm"] edit_mode |e,k,t,_| delete_or_split(e,k,t,true);
    "split" => [] edit_mode |e,k,t,_| delete_or_split(e,k,t,false);
    "fill" => [] edit_mode |e,_,t,r| fill(e,t,r);
    "dissolve" => [] edit_mode |e,_,t,_| dissolve(e,t);
    "separate" => [] edit_mode |e,_,t,_| separate(e,t);
    "subdivide" => ["number_cuts"] edit_mode |e,k,t,_| subdivide(e,k,t);
    "parent_clear" => ["type"] edit_mode |e,k,t,_| parent(e,k,t,false);
    "parent_set" => ["type"] edit_mode |e,k,t,_| parent(e,k,t,true);
    "switch_direction" => [] edit_mode |e,_,t,_| switch_direction(e,t);
    "symmetrize" => ["direction", "copy_bone_colors"] edit_mode |e,k,t,_| symmetrize(e,k,t);
    "flip_names" => ["do_strip_numbers"] edit_mode |e,k,t,_| selection(e,k,t,"flip_names");
    "autoside_names" => ["type"] edit_mode |e,k,t,_| selection(e,k,t,"autoside_names");
    "hide" => ["unselected"] edit_mode |e,k,t,_| selection(e,k,t,"hide");
    "reveal" => ["select"] edit_mode |e,k,t,_| selection(e,k,t,"reveal");
    "select_all" => ["action"] edit_mode |e,k,t,_| selection(e,k,t,"select_all");
    "select_mirror" => ["only_active", "extend"] edit_mode |e,k,t,_| selection(e,k,t,"select_mirror");
    "select_similar" => ["type", "threshold"] edit_mode |e,k,t,_| selection(e,k,t,"select_similar");
    "select_hierarchy" => ["direction", "extend"] edit_mode |e,k,t,_| selection(e,k,t,"select_hierarchy");
    "select_linked" => ["all_forks"] edit_mode |e,k,t,_| selection(e,k,t,"select_linked");
    "select_more" => [] edit_mode |e,k,t,_| selection(e,k,t,"select_more");
    "select_less" => [] edit_mode |e,k,t,_| selection(e,k,t,"select_less");
    "collection_add" => [] collection_mode |e,k,t,_| collection(e,k,t,"collection_add");
    "collection_remove" => [] collection_mode |e,k,t,_| collection(e,k,t,"collection_remove");
    "collection_move" => ["direction"] collection_mode |e,k,t,_| collection(e,k,t,"collection_move");
    "collection_create_and_assign" => ["name"] assign_mode |e,k,t,_| collection(e,k,t,"collection_create_and_assign");
    "collection_deselect" => [] assign_mode |e,k,t,_| collection(e,k,t,"collection_deselect");
    "collection_select" => [] assign_mode |e,k,t,_| collection(e,k,t,"collection_select");
    "collection_assign" => ["name"] assign_mode |e,k,t,_| collection(e,k,t,"collection_assign");
    "collection_unassign" => ["name"] assign_mode |e,k,t,_| collection(e,k,t,"collection_unassign");
    "collection_unassign_named" => ["name", "bone_name"] assign_mode |e,k,t,_| collection(e,k,t,"collection_unassign_named");
    "assign_to_collection" => ["collection_index", "new_collection_name"] assign_mode |e,k,t,_| collection(e,k,t,"assign_to_collection");
    "move_to_collection" => ["collection_index", "new_collection_name"] assign_mode |e,k,t,_| collection(e,k,t,"move_to_collection");
    "roll_clear" => ["roll"] edit_mode |e,k,t,_| misc(e,k,t,"roll_clear");
    "calculate_roll" => ["type", "axis_flip", "axis_only"] edit_mode |e,k,t,_| misc(e,k,t,"calculate_roll");
    "align" => [] edit_mode |e,k,t,_| misc(e,k,t,"align");
}
