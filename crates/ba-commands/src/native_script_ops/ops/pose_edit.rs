//! Background pose tools using the same pose records and evaluator as RNA.
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, number};
use super::armature_edit::{CANCELLED, FINISHED, boolean, flipped_name, is_armature, object_and_data, rename_selected, text};
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3};
use std::collections::{HashMap, HashSet};

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode == "POSE" && is_armature(e, t)
}

fn active_poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    poll(e, t, mode) && object_and_data(e,t).is_ok_and(|(_, arm)| {
        e.armature_active_bone(arm).ok().flatten().is_some()
    })
}

pub(super) struct PoseBone {
    pub(super) channel: Handle,
    pub(super) bone: Handle,
    parent: Option<Handle>,
    pub(super) name: String,
    pub(super) visible: bool,
    pub(super) selected: bool,
}

pub(super) fn pose(e: &NativeEngine, object: Handle, arm: Handle) -> Rna<Vec<PoseBone>> {
    let rest: HashMap<_, _> = e.bones(arm)?.into_iter().map(|h| {
        e.value(h).map(|v| (v.string("name").to_owned(), h))
    }).collect::<Rna<_>>()?;
    e.pose_bones(object)?.into_iter().map(|channel| {
        let v = e.value(channel)?;
        let name = v.string("name");
        let bone = *rest.get(name).ok_or_else(|| ShimError::missing(format!("rest bone {name:?}")))?;
        Ok(PoseBone {
            channel, bone, name: name.to_owned(), parent: e.ptr(channel,"parent")?,
            visible: v.int("drawflag") & 2 == 0 && e.bone_visible_in_collections(bone)?,
            selected: v.int("flag") & 64 != 0,
        })
    }).collect()
}

fn euler_order(mode: i64) -> EulerRot {
    match mode { 2 => EulerRot::XZY, 3 => EulerRot::YXZ, 4 => EulerRot::YZX, 5 => EulerRot::ZXY, 6 => EulerRot::ZYX, _ => EulerRot::XYZ }
}

fn euler_axes(mode: i64) -> [usize;3] {
    match mode {2=>[0,2,1],3=>[1,0,2],4=>[1,2,0],5=>[2,0,1],6=>[2,1,0],_=>[0,1,2]}
}

fn stored_rotation([a,b,c,d]:[f32;4],mode:i64)->Quat {
    match mode {
        0=>{
            let q=Quat::from_xyzw(b,c,d,a);
            if q.length_squared()>0. {q.normalize()}else{Quat::IDENTITY}
        }
        -1=>Vec3::new(b,c,d).try_normalize().map_or(Quat::IDENTITY,|axis|Quat::from_axis_angle(axis,a)),
        _=>{
            let angles=[a,b,c];
            let [x,y,z]=euler_axes(mode).map(|i|angles[i]);
            Quat::from_euler(euler_order(mode),x,y,z)
        }
    }
}

fn pose_clipboard(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,copy:bool)->Rna<&'static str> {
    let (object,arm)=object_and_data(e,t)?;
    let bones=pose(e,object,arm)?;
    let selected=|b:&PoseBone|b.visible&&b.selected;
    if copy {
        let mut channels=Vec::new();
        for bone in bones.iter().filter(|b|selected(b)) {
            if e.value(bone.bone)?.int("segments")>1 {
                return Err(ShimError::unsupported("copying B-Bone segment controls is not supported"));
            }
            channels.push(bone.channel);
        }
        e.pose_copy_to_clipboard(&channels)?;
        return Ok(FINISHED);
    }
    let flipped=boolean(k,"flipped",false)?;
    let factor=number(k,"factor",1.,0.,1.)?;
    let mask=boolean(k,"selected_mask",false)?&&bones.iter().any(selected);
    let entries=e.pose_clipboard().ok_or_else(||ShimError::missing("no copied pose in this session"))?;
    let mut changes=Vec::new();
    for bone in bones.iter().filter(|b|b.visible&&(!mask||b.selected)) {
        let mirrored=flipped.then(||flipped_name(&bone.name,false));
        let Some(source)=entries.get(mirrored.as_deref().unwrap_or(&bone.name)) else { continue };
        let value=e.value(bone.channel)?;
        if e.value(bone.bone)?.int("segments")>1 {
            return Err(ShimError::unsupported("pasting B-Bone segment controls is not supported"));
        }
        let mode=value.int("rotmode");
        let mut loc=Vec3::from(source.location);
        let mut rotation=stored_rotation(source.rotation,source.rotation_mode);
        if flipped {
            loc.x=-loc.x;
            rotation.y=-rotation.y;
            rotation.z=-rotation.z;
        }
        let previous=match mode {
            -1=>{
                let [x,y,z]=value.floats::<3>("rotAxis");
                [value.float("rotAngle"),x,y,z]
            }
            0=>value.floats::<4>("quat"),
            _=>{
                let [x,y,z]=value.floats::<3>("eul");
                [x,y,z,0.]
            }
        };
        let position=Vec3::from(value.floats::<3>("loc")).lerp(loc,factor);
        let scale=Vec3::from(value.floats::<3>(if value.field("scale").is_some(){"scale"}else{"size"}))
            .lerp(Vec3::from(source.scale),factor);
        let rotation=stored_rotation(previous,mode).slerp(rotation,factor).normalize();
        changes.push((bone.channel,mode,position,scale,rotation));
    }
    if factor==0. {return Ok(FINISHED);}
    for (channel,mode,location,scale,rotation) in changes {
        e.set_vec(channel,"location",&location.to_array())?;
        e.set_vec(channel,"scale",&scale.to_array())?;
        match mode {
            0=>e.set_vec(channel,"rotation_quaternion",&[rotation.w,rotation.x,rotation.y,rotation.z])?,
            -1=>{
                let (axis,angle)=rotation.to_axis_angle();
                e.set_vec(channel,"rotation_axis_angle",&[angle,axis.x,axis.y,axis.z])?;
            }
            _=>{
                let (a,b,c)=rotation.to_euler(euler_order(mode));
                let mut axes=[0.;3];
                for (i,angle) in euler_axes(mode).into_iter().zip([a,b,c]){axes[i]=angle;}
                e.set_vec(channel,"rotation_euler",&axes)?;
            }
        }
    }
    Ok(FINISHED)
}

fn clear(e: &mut NativeEngine, channel: Handle, components: u8, locks: bool) -> Rna<()> {
    let v = e.value(channel)?;
    let mask = if locks { v.int("protectflag") } else { 0 };
    let mode = v.int("rotmode");
    let loc = v.floats::<3>("loc");
    let scale = v.floats::<3>(if v.field("scale").is_some() { "scale" } else { "size" });
    let rot = v.floats::<3>("eul");
    let q = v.floats::<4>("quat");
    let [x,y,z] = v.floats::<3>("rotAxis");
    let axis_angle = [v.float("rotAngle"),x,y,z];
    if components & 1 != 0 {
        e.set_vec(channel,"location",&std::array::from_fn::<_, 3, _>(|i| if mask & (1 << i) != 0 { loc[i] } else { 0. }))?;
    }
    if components & 4 != 0 {
        e.set_vec(channel,"scale",&std::array::from_fn::<_, 3, _>(|i| if mask & (1 << (6+i)) != 0 { scale[i] } else { 1. }))?;
    }
    if components & 2 == 0 { return Ok(()) }
    if mode > 0 {
        e.set_vec(channel,"rotation_euler",&std::array::from_fn::<_, 3, _>(|i| if mask & (1 << (3+i)) != 0 { rot[i] } else { 0. }))?;
    } else if mask & (1 << 10) != 0 {
        let (property, old, base) = if mode == 0 {
            ("rotation_quaternion",q,[1.,0.,0.,0.])
        } else { ("rotation_axis_angle",axis_angle,[0.,0.,1.,0.]) };
        let data = std::array::from_fn::<_,4,_>(|i| if mask & (1 << if i == 0 { 9 } else { i+2 }) != 0 { old[i] } else { base[i] });
        e.set_vec(channel,property,&data)?;
    } else if mask & 56 == 0 {
        if mode == 0 { e.set_vec(channel,"rotation_quaternion",&[1.,0.,0.,0.])?; }
        else { e.set_vec(channel,"rotation_axis_angle",&[0.,0.,1.,0.])?; }
    } else {
        let old = if mode == 0 { Quat::from_xyzw(q[1],q[2],q[3],q[0]).normalize() }
            else { Quat::from_axis_angle(Vec3::new(x,y,z).normalize_or_zero(),axis_angle[0]) };
        let (x,y,z) = old.to_euler(EulerRot::XYZ);
        let next = Quat::from_euler(EulerRot::XYZ,
            if mask & 8 != 0 { x } else { 0. }, if mask & 16 != 0 { y } else { 0. }, if mask & 32 != 0 { z } else { 0. });
        if mode == 0 {
            let next = if next.dot(old) < 0. { -next } else { next };
            let magnitude = q.iter().map(|x| x*x).sum::<f32>().sqrt();
            e.set_vec(channel,"rotation_quaternion",&[next.w*magnitude,next.x*magnitude,next.y*magnitude,next.z*magnitude])?;
        } else {
            let (axis, angle) = next.to_axis_angle();
            e.set_vec(channel,"rotation_axis_angle",&[angle,axis.x,axis.y,axis.z])?;
        }
    }
    Ok(())
}

fn transform(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (object, arm) = object_and_data(e,t)?;
    let pose = pose(e,object,arm)?;
    let only_selected = boolean(kw,"only_selected",true)?;
    let selected: Vec<_> = pose.iter().filter(|b| b.visible && b.selected).map(|b| b.channel).collect();
    if op == "visual_transform_apply" {
        e.api_pose_visual_apply(object,&selected)?;
        return Ok(FINISHED);
    }
    if op == "user_transforms_clear" && e.value(object)?.ptr("adt") != 0 {
        return Err(ShimError::unsupported("restoring keyed pose channels is not supported"));
    }
    let rotation = if op == "rotation_mode_set" {
        Some(choice(kw,"type","QUATERNION",&["QUATERNION","XYZ","XZY","YXZ","YZX","ZXY","ZYX","AXIS_ANGLE"])?)
    } else { None };
    for b in pose.iter().filter(|b| b.visible && (b.selected || (op == "user_transforms_clear" && !only_selected))) {
        match op {
            "quaternions_flip" => {
                let v = e.value(b.channel)?;
                if v.int("rotmode") == 0 {
                    let q = v.floats::<4>("quat").map(|x| -x);
                    e.set_vec(b.channel,"rotation_quaternion",&q)?;
                }
            }
            "rotation_mode_set" => {
                let r = rotation.unwrap();
                let mode = e.value(b.channel)?.int("rotmode");
                let to = match r { "QUATERNION"=>0, "AXIS_ANGLE"=>-1, "XYZ"=>1,"XZY"=>2,"YXZ"=>3,"YZX"=>4,"ZXY"=>5,_=>6 };
                if mode == to { continue }
                let v = e.value(b.channel)?;
                let q = match mode {
                    0 => { let [w,x,y,z] = v.floats::<4>("quat"); Quat::from_xyzw(x,y,z,w).normalize() }
                    -1 => Quat::from_axis_angle(Vec3::from(v.floats::<3>("rotAxis")).normalize_or_zero(), v.float("rotAngle")),
                    _ => { let [x,y,z] = v.floats::<3>("eul"); let order = euler_order(mode); let xyz = [x,y,z];
                        let axes = match mode { 2=>[0,2,1],3=>[1,0,2],4=>[1,2,0],5=>[2,0,1],6=>[2,1,0],_=>[0,1,2] };
                        Quat::from_euler(order,xyz[axes[0]],xyz[axes[1]],xyz[axes[2]]) }
                };
                e.set_str(b.channel,"rotation_mode",r)?;
                if to == 0 { e.set_vec(b.channel,"rotation_quaternion",&[q.w,q.x,q.y,q.z])?; }
                else if to == -1 { let (axis,a) = q.to_axis_angle(); e.set_vec(b.channel,"rotation_axis_angle",&[a,axis.x,axis.y,axis.z])?; }
                else {
                    let (a,beta,c) = q.to_euler(euler_order(to));
                    let vec = match to {2=>[a,c,beta],3=>[beta,a,c],4=>[c,a,beta],5=>[beta,c,a],6=>[c,beta,a],_=>[a,beta,c]};
                    e.set_vec(b.channel,"rotation_euler",&vec)?;
                }
            }
            _ => clear(e,b.channel,match op { "loc_clear"=>1, "rot_clear"=>2,"scale_clear"=>4,_=>7 }, op != "user_transforms_clear")?,
        }
    }
    Ok(FINISHED)
}

fn armature_apply(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets) -> Rna<&'static str> {
    let (object,arm) = object_and_data(e,t)?;
    let only_selected = boolean(kw,"selected",false)?;
    for other in e.items(super::Kind::Object).into_iter().filter(|&h| h != object) {
        let v = e.value(other)?;
        if v.ptr("data") == arm.old() || (v.ptr("parent") == object.old() && v.int("partype") & 15 == 4) {
            return Err(ShimError::unsupported("rest pose application needs single-user armature data and no bone-parented objects"));
        }
    }
    let pose = pose(e,object,arm)?;
    let eval = e.evaluated_bone_matrices(object)?;
    let matrices: HashMap<_,_> = eval.bones.iter().map(|b| (b.name.as_str(),b.matrix)).collect();
    let rest: Vec<_> = pose.iter().map(|b| {
        let value=e.value(b.bone)?;
        Ok((e.edit_bone_info(b.bone)?,Mat4::from_cols_array(&value.floats::<16>("arm_mat")),
            [value.float("rad_head"),value.float("rad_tail")]))
    }).collect::<Rna<_>>()?;
    let mut out: HashMap<Handle,(Mat4,Mat4)> = HashMap::new();
    for (b,&((head,_,roll,len,connected,_),rest,_)) in pose.iter().zip(&rest) {
        let current = *matrices.get(b.name.as_str()).ok_or_else(|| ShimError::missing("evaluated pose bone is missing"))?;
        let apply = !only_selected || (b.visible && b.selected);
        let matrix = if apply {
            if let Some(&(parent_pose,parent_next)) = b.parent.and_then(|p| out.get(&p)) {
                if parent_pose.determinant() == 0.0 { return Err(ShimError::value("pose parent matrix is singular")) }
                if only_selected { parent_next * parent_pose.inverse() * current } else { current }
            } else { current }
        } else { rest };
        if apply {
            let mut next_head = matrix.w_axis.truncate();
            let mut next_tail = matrix.transform_point3(Vec3::Y*len);
            if connected {
                let delta = Vec3::from(head) - next_head;
                // A connected joint cannot move independently of its parent's tail.
                if only_selected && b.parent.is_some_and(|p| out.get(&p).is_some_and(|(a,n)| a != n)) {
                    next_head += delta; next_tail += delta;
                }
            }
            if !next_head.is_finite() || !next_tail.is_finite() || next_head == next_tail {
                return Err(ShimError::value("evaluated bone has zero or non-finite length"));
            }
            let zero = Mat3::from_cols_array(&NativeEngine::bone_rest_matrix((next_tail-next_head).to_array(),0.0));
            let z = matrix.z_axis.truncate();
            let next_roll = if z.length_squared() > 0. { z.dot(zero.x_axis).atan2(z.dot(zero.z_axis)) } else { roll };
            e.set_edit_bone_geometry(b.bone,next_head.to_array(),next_tail.to_array(),next_roll)?;
            clear(e,b.channel,7,false)?;
        }
        out.insert(b.channel,(current,matrix));
    }
    for (b,&(_,_,[head,tail])) in pose.iter().zip(&rest) {
        let value=e.value(b.bone)?;
        if value.float("rad_head")!=head||value.float("rad_tail")!=tail {
            e.set_armature_bone_radii(b.bone,head,tail)?;
        }
    }
    Ok(FINISHED)
}

fn constraint_name(kind: &str) -> String {
    match kind {
        "IK" => "IK".into(), "SPLINE_IK" => "Spline IK".into(), "CHILD_OF" => "Child Of".into(),
        "TRACK_TO" => "Track To".into(), "STRETCH_TO" => "Stretch To".into(),
        "LOCKED_TRACK" | "LOCK_TRACK" => "Locked Track".into(),
        "TRANSFORM" => "Transformation".into(), "MAINTAIN_VOLUME" => "Maintain Volume".into(),
        other => other.split('_').map(|s| format!("{}{}",&s[..1],s[1..].to_ascii_lowercase())).collect::<Vec<_>>().join(" "),
    }
}

fn constraint(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (object,arm)=object_and_data(e,t)?;
    let pose=pose(e,object,arm)?;
    let active=e.armature_active_bone(arm)?;
    if matches!(op,"constraints_clear"|"ik_clear"|"select_constraint_target") {
        let mut selected_target=false;
        for b in pose.iter().filter(|b| b.visible && b.selected) {
            for constraint in e.constraints(b.channel)? {
                match op {
                    "constraints_clear" => e.remove_constraint(b.channel,constraint)?,
                    "ik_clear" if e.constraint_kind(constraint)? == "IK" => e.remove_constraint(b.channel,constraint)?,
                    "select_constraint_target" => {
                        if e.ptr(constraint,"target").ok().flatten() == Some(object) {
                            let name = e.get_json(constraint,"subtarget")?;
                            if let Some(target) = pose.iter().find(|b| b.visible && Some(b.name.as_str()) == name.as_str()) {
                                e.set_bool(target.channel,"select",true)?;
                                selected_target=true;
                            }
                        }
                    }
                    _ => (),
                }
            }
        }
        return Ok(if op=="select_constraint_target"&&!selected_target {CANCELLED}else{FINISHED});
    }
    let Some(bone)=pose.iter().find(|b| Some(b.bone)==active) else { return Ok(CANCELLED) };
    let kind = if op == "ik_add" { "IK" } else { text(kw,"type","CHILD_OF")? };
    if !kind.bytes().all(|x| x.is_ascii_uppercase() || x == b'_' || x.is_ascii_digit()) || kind.is_empty() {
        return Err(ShimError::value(format!("invalid constraint 'type' = {kind:?}")));
    }
    if op == "ik_add" && e.constraints(bone.channel)?.iter().any(|&c| e.constraint_kind(c).is_ok_and(|k|k=="IK")) { return Ok(CANCELLED) }
    let with_target = if op == "ik_add" { boolean(kw,"with_targets",true)? } else { op == "constraint_add_with_targets" };
    let c=e.create_constraint(bone.channel,kind,&constraint_name(kind))?;
    if with_target {
        let data=e.value(c)?.follow("data").ok_or_else(|| ShimError::missing("constraint data"))?;
        if data.field("tar").is_some() || data.field("target").is_some() {
            if let Some(target)=pose.iter().find(|b| b.visible && b.selected && b.bone != bone.bone) {
                e.set_ptr(c,"target",Some(object))?;
                e.set_str(c,"subtarget",&target.name)?;
            } else if let Some(target)=t.selected(e)?.into_iter().find(|&b| b!=object) {
                e.set_ptr(c,"target",Some(target))?;
            } else {
                let matrix=e.evaluated_bone_matrices(object)?;
                let b=matrix.bones.iter().find(|b|b.name==bone.name).ok_or_else(||ShimError::missing("evaluated bone"))?;
                let len=e.value(bone.bone)?.float("length");
                let end=(matrix.world*b.matrix).transform_point3(Vec3::Y*len);
                let empty=e.create_object("Empty",None)?;
                e.set_vec(empty,"location",&end.to_array())?;
                e.set_ptr(c,"target",Some(empty))?;
            }
        } else if kind == "ARMATURE" {
            for target in pose.iter().filter(|b| b.visible && b.selected && b.bone!=bone.bone) {
                let row=e.create_constraint_target(c)?;
                e.set_ptr(row,"target",Some(object))?;
                e.set_str(row,"subtarget",&target.name)?;
            }
        }
    }
    Ok(FINISHED)
}

fn selection(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, op: &str) -> Rna<&'static str> {
    let (object,arm)=object_and_data(e,t)?;
    let pose=pose(e,object,arm)?;
    let active=e.armature_active_bone(arm)?;
    let selected=|b: &&PoseBone| b.visible && b.selected;
    let mut new_active=None;
    match op {
        "autoside_names"|"flip_names" => {
            let ids:Vec<_>=pose.iter().filter(selected).map(|b|b.bone).collect();
            if !rename_selected(e,arm,&ids,kw,(op=="autoside_names").then_some("axis"))?{return Ok(CANCELLED);}
        }
        "hide"|"reveal" => {
            let reveal=op=="reveal";
            let option=boolean(kw,if reveal {"select"} else {"unselected"},reveal)?;
            let mut changed=false;
            for b in &pose {
                if (!reveal && b.visible && (b.selected!=option)) || (reveal && e.value(b.channel)?.int("drawflag") & 2 != 0) {
                    e.set_bool(b.channel,"hide",!reveal)?;
                    e.set_bool(b.channel,"select",reveal && option)?;
                    changed=true;
                }
            }
            if reveal && !changed { return Ok(CANCELLED) }
        }
        "select_all" => {
            let action=choice(kw,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?;
            let toggle=!pose.iter().any(|b| selected(&b));
            for b in pose.iter().filter(|b|b.visible) {
                let value=match action {"SELECT"=>true,"DESELECT"=>false,"INVERT"=>!b.selected,_=>toggle};
                e.set_bool(b.channel,"select",value)?;
            }
        }
        "select_mirror" => {
            let only=boolean(kw,"only_active",false)?;
            let extend=boolean(kw,"extend",false)?;
            for b in pose.iter().filter(|b|b.visible) {
                let mirror=flipped_name(&b.name,false);
                let from=pose.iter().find(|p|p.visible && p.name==mirror && p.bone!=b.bone);
                if from.is_some_and(|p|Some(p.bone)==active) { new_active=Some(b.bone); }
                if only && !from.is_some_and(|p|Some(p.bone)==active) && Some(b.bone)!=active { continue }
                let on=(extend && b.selected) || from.is_some_and(|p|p.selected && (!only || Some(p.bone)==active));
                e.set_bool(b.channel,"select",on)?;
            }
        }
        "select_parent"|"select_hierarchy" => {
            let dir=choice(kw,"direction","PARENT",&["PARENT","CHILD"])?;
            let extend=boolean(kw,"extend",false)?;
            let Some(src)=pose.iter().find(|b|Some(b.bone)==active && b.visible) else {return Ok(CANCELLED)};
            let dest=if dir=="PARENT" { pose.iter().find(|b|Some(b.channel)==src.parent && b.visible) }
                else {pose.iter().find(|b|b.parent==Some(src.channel) && b.visible)};
            let Some(dest)=dest else {return Ok(CANCELLED)};
            if extend&&dest.selected {return Ok(CANCELLED);}
            if !extend && op!="select_parent" { e.set_bool(src.channel,"select",false)?; }
            e.set_bool(dest.channel,"select",true)?;
            new_active=Some(dest.bone);
        }
        "select_linked" => {
            let mut connected: HashSet<_>=pose.iter().filter(selected).map(|b|b.channel).collect();
            while {
                let mut changed=false;
                for b in pose.iter().filter(|b|b.visible) {
                    if let Some(parent)=b.parent.filter(|_|e.value(b.bone).is_ok_and(|v|v.int("flag")&16!=0)) {
                        if connected.contains(&parent) { changed|=connected.insert(b.channel); }
                        if connected.contains(&b.channel) { changed|=connected.insert(parent); }
                    }
                }
                changed
            } {}
            for b in pose.iter().filter(|b|b.visible && connected.contains(&b.channel)) {e.set_bool(b.channel,"select",true)?;}
        }
        "select_grouped" => {
            let extend=boolean(kw,"extend",false)?;
            let kind=choice(kw,"type","COLLECTION",&["COLLECTION","COLOR","KEYINGSET","CHILDREN","CHILDREN_IMMEDIATE","PARENT","SIBLINGS"])?;
            if kind=="KEYINGSET" {return Err(ShimError::unsupported("'type' = 'KEYINGSET' is not supported"))}
            let mut memberships=HashSet::new();
            let mut colors=HashSet::new();
            for b in pose.iter().filter(selected) {
                if kind=="COLLECTION" { memberships.extend(e.bone_collection_items(b.bone,"collections")?); }
                else if kind=="COLOR" { colors.insert(e.value(b.channel)?.int("color.palette_index")); }
            }
            let mut changed = false;
            for b in pose.iter().filter(|b|b.visible) {
                let matched=match kind {
                    "COLLECTION"=>e.bone_collection_items(b.bone,"collections")?.iter().any(|c|memberships.contains(c)),
                    "COLOR"=>colors.contains(&e.value(b.channel)?.int("color.palette_index")),
                    "CHILDREN"|"CHILDREN_IMMEDIATE"=>{
                        let mut parent=b.parent;
                        let mut found=false;
                        for _ in 0..pose.len(){
                            let Some(p)=parent.and_then(|h|pose.iter().find(|p|p.channel==h)) else {break};
                            if p.visible&&p.selected{found=true;break}
                            if kind=="CHILDREN_IMMEDIATE"{break}
                            parent=p.parent;
                        }
                        found
                    }
                    "PARENT"=>pose.iter().filter(selected).any(|x|x.parent==Some(b.channel)),
                    "SIBLINGS"=>pose.iter().filter(selected).any(|x|x.parent==b.parent&&x.channel!=b.channel),
                    _=>unreachable!(),
                };
                let on = matched || (extend && b.selected);
                if b.selected != on {
                    e.set_bool(b.channel,"select",on)?;
                    changed = true;
                }
            }
            if !changed { return Ok(CANCELLED); }
        }
        _=>unreachable!(),
    }
    if let Some(active)=new_active { e.set_armature_bone_focus(arm,Some(active))?; }
    Ok(FINISHED)
}

macro_rules! ops {
    ($($id:literal => [$($key:literal),*] $poll:ident $f:expr;)*) => {
        pub(super) const OPS: &[Op] = &[$(Op { id: concat!("pose.",$id), keys:&[$($key),*], poll:$poll, run:$f }),*];
    };
}

ops! {
    "loc_clear" => [] poll |e,k,t,_| transform(e,k,t,"loc_clear");
    "rot_clear" => [] poll |e,k,t,_| transform(e,k,t,"rot_clear");
    "scale_clear" => [] poll |e,k,t,_| transform(e,k,t,"scale_clear");
    "transforms_clear" => [] poll |e,k,t,_| transform(e,k,t,"transforms_clear");
    "user_transforms_clear" => ["only_selected"] poll |e,k,t,_| transform(e,k,t,"user_transforms_clear");
    "quaternions_flip" => [] poll |e,k,t,_| transform(e,k,t,"quaternions_flip");
    "rotation_mode_set" => ["type"] poll |e,k,t,_| transform(e,k,t,"rotation_mode_set");
    "visual_transform_apply" => [] poll |e,k,t,_| transform(e,k,t,"visual_transform_apply");
    "armature_apply" => ["selected"] poll |e,k,t,_| armature_apply(e,k,t);
    "copy" => [] poll |e,k,t,_| pose_clipboard(e,k,t,true);
    "paste" => ["flipped","selected_mask","factor"] poll |e,k,t,_| pose_clipboard(e,k,t,false);
    "constraint_add" => ["type"] active_poll |e,k,t,_| constraint(e,k,t,"constraint_add");
    "constraint_add_with_targets" => ["type"] active_poll |e,k,t,_| constraint(e,k,t,"constraint_add_with_targets");
    "ik_add" => ["with_targets"] active_poll |e,k,t,_| constraint(e,k,t,"ik_add");
    "constraints_clear" => [] poll |e,k,t,_| constraint(e,k,t,"constraints_clear");
    "ik_clear" => [] poll |e,k,t,_| constraint(e,k,t,"ik_clear");
    "select_constraint_target" => [] poll |e,k,t,_| constraint(e,k,t,"select_constraint_target");
    "autoside_names" => ["axis"] poll |e,k,t,_| selection(e,k,t,"autoside_names");
    "flip_names" => ["do_strip_numbers"] poll |e,k,t,_| selection(e,k,t,"flip_names");
    "hide" => ["unselected"] poll |e,k,t,_| selection(e,k,t,"hide");
    "reveal" => ["select"] poll |e,k,t,_| selection(e,k,t,"reveal");
    "select_all" => ["action"] poll |e,k,t,_| selection(e,k,t,"select_all");
    "select_mirror" => ["only_active", "extend"] poll |e,k,t,_| selection(e,k,t,"select_mirror");
    "select_hierarchy" => ["direction", "extend"] poll |e,k,t,_| selection(e,k,t,"select_hierarchy");
    "select_parent" => [] poll |e,k,t,_| selection(e,k,t,"select_parent");
    "select_linked" => [] poll |e,k,t,_| selection(e,k,t,"select_linked");
    "select_grouped" => ["type", "extend"] poll |e,k,t,_| selection(e,k,t,"select_grouped");
}
