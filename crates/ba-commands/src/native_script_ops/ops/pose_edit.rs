//! Background pose tools using the same pose records and evaluator as RNA.
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, number};
use super::armature_edit::{CANCELLED, FINISHED, boolean, flipped_name, is_armature, object_and_data, rename_selected, text};
use glam::{EulerRot, Mat3, Mat4, Quat, Vec3, Vec4};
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

fn keying_path_bone(path: &str) -> Option<String> {
    let path = path.strip_prefix("pose.bones[")?;
    let end = path.char_indices().skip(1).scan(false, |escape, (i, ch)| {
        let quote = !*escape && ch == '"';
        *escape = !*escape && ch == '\\';
        Some((i, quote))
    }).find_map(|(i, quote)| quote.then_some(i))?;
    serde_json::from_str(&path[..=end]).ok()
}

fn select_keyed_bones(
    e: &mut NativeEngine, t: &Targets, object: Handle, arm: Handle,
    active_pose: Vec<PoseBone>, extend: bool,
) -> Rna<&'static str> {
    let scene=t.scene(e)?;
    let index=e.value(scene)?.int("active_keyingset");
    let mut paths=HashSet::new();
    let builtin=if index<0 {
        Some(super::super::rna::apidata::builtin_keying_set((index.unsigned_abs()-1) as usize)
            .ok_or_else(||ShimError::value("No active Keying Set to use"))?)
    }else{
        let set=e.apidata_active_keying_set(scene)?
            .ok_or_else(||ShimError::value("No active Keying Set to use"))?;
        let record=e.value(set)?;
        if record.ptr("paths.first")==0 {
            return Err(ShimError::value("Keying Set does not contain any paths"));
        }
        paths.extend(record.list("paths").filter_map(|p|
            Some((p.ptr("id"),keying_path_bone(p.string("rna_path"))?))));
        None
    };
    let mut rigs=vec![(object,arm,active_pose)];
    let others=if let Some(objects)=t.member_list("objects_in_mode"){objects.to_vec()}
    else{
        let layer=t.member("view_layer").map_or_else(||e.view_layer(),Ok)?;
        let mut bases=e.value(layer)?.list("object_bases");
        e.collection_items(layer,"objects")?.into_iter().filter(|owner|
            bases.find(|base|base.ptr("object")==owner.old())
                .is_some_and(|base|base.int("flag")&((1<<4)|(1<<8))==1<<4)).collect()
    };
    for owner in others {
        if owner==object {continue;}
        let value=e.value(owner)?;
        if value.int("type")==25&&value.int("mode")&64!=0
            &&let Some(data)=e.ptr(owner,"data")? {
            rigs.push((owner,data,pose(e,owner,data)?));
        }
    }
    let selected=|b:&PoseBone|t.member_list("selected_pose_bones")
        .map_or(b.visible&&b.selected,|bones|bones.contains(&b.channel));
    match builtin {
        Some("BUILTIN_KSI_DeltaLocation"|"BUILTIN_KSI_DeltaRotation"|"BUILTIN_KSI_DeltaScale")|None=>{}
        Some("Available")=>{
            for (owner,_,bones) in &rigs {
                let Some(adt)=e.value(*owner)?.follow("adt")else{continue;};
                let Some(action)=adt.follow("action").and_then(ba_blend::rig::action)else{continue;};
                let selection:HashSet<_>=bones.iter().filter(|b|selected(b)).map(|b|b.name.as_str()).collect();
                let slot=adt.int("slot_handle") as i32;
                paths.extend(action.channelbags().filter(|bag|bag.slot_handle==slot)
                    .flat_map(|bag|&bag.fcurves).filter_map(|curve|keying_path_bone(&curve.rna_path))
                    .filter(|name|selection.contains(name.as_str())).map(|name|(owner.old(),name)));
            }
        }
        Some(name@("WholeCharacter"|"WholeCharacterSelected"))=>{
            let bones=&rigs[0].2;
            let selected=|b:&PoseBone|t.member_list("selected_pose_bones_from_active_object")
                .map_or(b.visible&&b.selected,|bones|bones.contains(&b.channel));
            let filter_selection=name=="WholeCharacterSelected"&&bones.iter().any(selected);
            for bone in bones {
                if filter_selection&&!selected(bone)
                    || ["DEF","GEO","MCH","ORG","COR","VIS"].iter().any(|p|bone.name.starts_with(p)) {
                    continue;
                }
                let channel=e.value(bone.channel)?;
                let raw=e.value(bone.bone)?;
                let locks=channel.int("protectflag");
                let rotation=locks&56;
                let can_rotate=if channel.int("rotmode")>0{rotation!=56}
                    else if locks&1024!=0{locks&512==0||rotation!=56}
                    else{rotation==0};
                if can_rotate||locks&448!=448||raw.int("flag")&16==0&&locks&7!=7
                    ||raw.int("segments")>1
                    ||channel.follow("prop").is_some_and(|root|root.list("data.group")
                        .any(|p|matches!(p.int("type"),1|2|8|10))) {
                    paths.insert((object.old(),bone.name.clone()));
                }
            }
        }
        Some(_)=>{
            for (owner,_,bones) in &rigs {
                paths.extend(bones.iter().filter(|b|selected(b)).map(|b|(owner.old(),b.name.clone())));
            }
        }
    }
    if builtin.is_some()&&paths.is_empty(){
        return Err(ShimError::value("Use another Keying Set, as the active one depends on the currently selected items or cannot find any targets due to unsuitable context"));
    }
    let mut owners=HashSet::new();
    let mut matched=false;
    for (owner,data,bones) in rigs {
        let select=owners.insert(data);
        for bone in bones {
            if e.value(bone.bone)?.int("flag")&(1<<21)!=0{continue;}
            let keyed=select&&bone.visible&&paths.contains(&(owner.old(),bone.name));
            let visible=t.member_list("visible_pose_bones").map_or(bone.visible,|bones|bones.contains(&bone.channel));
            matched|=keyed;
            if keyed&&!bone.selected||!extend&&visible&&bone.selected&&!keyed {
                e.set_bool(bone.channel,"select",keyed)?;
            }
        }
    }
    Ok(if matched||!extend{FINISHED}else{CANCELLED})
}

fn euler_order(mode: i64) -> EulerRot {
    match mode { 2 => EulerRot::XZYEx, 3 => EulerRot::YXZEx, 4 => EulerRot::YZXEx, 5 => EulerRot::ZXYEx, 6 => EulerRot::ZYXEx, _ => EulerRot::XYZEx }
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
        let channels=bones.iter().filter(|b|selected(b)).map(|b|b.channel).collect::<Vec<_>>();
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
        changes.push((bone.channel,mode,position,scale,rotation,source.bendy));
    }
    if factor==0. {return Ok(FINISHED);}
    for (channel,mode,location,scale,rotation,bendy) in changes {
        e.set_vec(channel,"location",&location.to_array())?;
        e.set_vec(channel,"scale",&scale.to_array())?;
        e.pose_blend_bendy_clipboard(channel,bendy,factor,flipped)?;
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
        let (x,y,z) = old.to_euler(EulerRot::XYZEx);
        let next = Quat::from_euler(EulerRot::XYZEx,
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
    if op == "user_transforms_clear" {
        let channels = if only_selected { selected } else { pose.iter().map(|b| b.channel).collect() };
        if !e.restore_pose_channels_from_animation(object, &channels)? {
            for channel in channels { clear(e, channel, 7, false)?; }
        }
        return Ok(FINISHED);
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
                if mode > 0 && to > 0 {
                    e.set_str(b.channel, "rotation_mode", r)?;
                    continue;
                }
                let v = e.value(b.channel)?;
                let q = stored_rotation(match mode {
                    0 => v.floats("quat"),
                    -1 => {
                        let [x,y,z] = v.floats("rotAxis");
                        [v.float("rotAngle"),x,y,z]
                    }
                    _ => {
                        let [x,y,z] = v.floats("eul");
                        [x,y,z,0.]
                    }
                }, mode);
                e.set_str(b.channel,"rotation_mode",r)?;
                if to == 0 { e.set_vec(b.channel,"rotation_quaternion",&[q.w,q.x,q.y,q.z])?; }
                else if to == -1 { let (axis,a) = q.to_axis_angle(); e.set_vec(b.channel,"rotation_axis_angle",&[a,axis.x,axis.y,axis.z])?; }
                else {
                    let (x,y,z) = q.to_euler(euler_order(to));
                    let mut angles = [0.; 3];
                    for (axis, angle) in euler_axes(to).into_iter().zip([x,y,z]) { angles[axis] = angle; }
                    e.set_vec(b.channel,"rotation_euler",&angles)?;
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
    let pose = pose(e,object,arm)?;
    let selected=|b:&PoseBone|t.member_list("selected_pose_bones")
        .map_or(b.visible&&b.selected,|bones|bones.contains(&b.channel));
    if only_selected&&!pose.iter().any(selected){return Ok(CANCELLED);}
    let mut children=Vec::new();
    for other in e.items(super::Kind::Object) {
        let v=e.value(other)?;
        if v.ptr("id.lib")==0&&v.ptr("parent")==object.old()&&v.int("partype")&15==7 {
            children.push((other,e.object_world_matrix(other)?));
        }
    }
    let eval = e.evaluated_bone_matrices(object)?;
    let matrices: HashMap<_,_> = eval.bones.iter().map(|b| (b.name.as_str(),b.matrix)).collect();
    let rig=e.document().armatures().find(|data|data.old==arm.old())
        .ok_or_else(||ShimError::missing("armature data"))?;
    let channels:HashMap<_,_>=pose.iter().map(|b|(b.name.as_str(),b)).collect();
    let mut inherited:Vec<Option<(Mat4,Mat4)>>=Vec::with_capacity(rig.bones.len());
    let mut edits=Vec::with_capacity(rig.bones.len());
    for bone in &rig.bones {
        let b=channels.get(bone.name.as_str()).copied().ok_or_else(||ShimError::missing("pose bone"))?;
        let current=*matrices.get(bone.name.as_str()).ok_or_else(||ShimError::missing("evaluated pose bone"))?;
        let apply=!only_selected||selected(b);
        let parent=bone.parent.and_then(|i|inherited[i]);
        if !apply&&parent.is_none() {
            inherited.push(None);
            continue;
        }
        let rest=Mat4::from_cols_array_2d(&bone.rest);
        let matrix=if only_selected&&let Some(pi)=bone.parent {
            let pb=&rig.bones[pi];
            let parent_rest=Mat4::from_cols_array_2d(&pb.rest);
            let next=parent.map_or(parent_rest,|(pose,_)|pose);
            let convert=|m,p,invert|ba_anim::armature::convert_bone_space(bone,m,rest,Some((p,parent_rest)),invert)
                .map_err(ShimError::value);
            let basis=if apply{
                let parent=*matrices.get(pb.name.as_str()).ok_or_else(||ShimError::missing("evaluated parent bone"))?;
                convert(current,parent,true)?
            }else{Mat4::IDENTITY};
            convert(basis,next,false)?
        }else{current};
        let head=matrix.w_axis.truncate();
        let tail=matrix.transform_point3(Vec3::Y*bone.length);
        if !head.is_finite()||!tail.is_finite()||head==tail {
            return Err(ShimError::value("evaluated bone has zero or non-finite length"));
        }
        let axis=tail-head;
        let zero=Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(axis.to_array(),0.));
        let z=matrix.z_axis.truncate();
        let roll=if z.length_squared()>0.{z.dot(zero.x_axis).atan2(z.dot(zero.z_axis))}else{bone.arm_roll};
        let rest_basis=Mat3::from_cols_array(&NativeEngine::bone_rest_matrix(axis.to_array(),roll));
        let new_rest=Mat4::from_cols(rest_basis.x_axis.extend(0.),rest_basis.y_axis.extend(0.),
            rest_basis.z_axis.extend(0.),head.extend(1.));
        let mut location=None;
        if !apply&&bone.flag&(1<<4)==0
            &&let (Some(pi),Some((parent_scaled,parent_new_rest)))=(bone.parent,parent) {
            let authored=Vec3::from_array(e.evaluated_value(b.channel)?.floats("loc"));
            if authored!=Vec3::ZERO{
                let parent_rest=Mat4::from_cols_array_2d(&rig.bones[pi].rest);
                let moved=ba_anim::armature::convert_bone_space(bone,Mat4::from_translation(authored),rest,
                    Some((parent_scaled,parent_rest)),false).map_err(ShimError::value)?;
                location=Some(ba_anim::armature::convert_bone_space(bone,Mat4::from_cols(Vec4::X,Vec4::Y,Vec4::Z,moved.w_axis),
                    new_rest,Some((parent_new_rest,parent_new_rest)),true).map_err(ShimError::value)?.w_axis.truncate());
            }
        }
        let bendy=if apply{e.evaluated_bendy_bone_rest_delta(b.bone,b.channel)?}else{None};
        inherited.push(Some((matrix,new_rest)));
        edits.push((b,head,tail,roll,apply,bendy,location));
    }
    e.set_armature_rest_geometries(arm,edits.iter().map(|(b,head,tail,roll,..)|
        (b.bone,head.to_array(),tail.to_array(),*roll)))?;
    for (b,_,_,_,apply,bendy,location) in edits {
        if apply {e.apply_pose_channel_rest_properties(b.bone,b.channel,bendy.as_ref())?;}
        else if let Some(location)=location {e.set_vec(b.channel,"location",&location.to_array())?;}
    }
    e.restore_rest_pose_child_worlds(object,arm,&children)?;
    for b in pose.iter().filter(|b|!only_selected||selected(b)) {
        for c in e.constraints(b.channel)? {
            if e.value(c)?.follow("data").is_some_and(|c|c.ty()=="bStretchToConstraint") {
                e.set_f64(c,"rest_length",0.)?;
            }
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
    if with_target && (e.constraint_accepts_target(c)? || kind == "ARMATURE") {
        let required_type = match kind {
            "CLAMP_TO" | "FOLLOW_PATH" | "SPLINE_IK" => Some(2),
            "SHRINKWRAP" => Some(1),
            "ARMATURE" => Some(25),
            _ => None,
        };
        let accepts_bone = matches!(required_type, None | Some(25));
        let target_bone = accepts_bone.then(|| pose.iter().find(|b|
            b.visible && b.selected && b.bone != bone.bone
        )).flatten();
        let mut chosen = target_bone.map(|target| (object,target.name.clone()));
        if chosen.is_none() {
            for candidate in t.selected(e)? {
                if candidate==object {continue}
                let raw=e.value(candidate)?;
                let kind=raw.int("type");
                if kind==25&&raw.int("mode")&64!=0&&accepts_bone {
                    if let Some(armature)=e.ptr(candidate,"data")? {
                        let active=e.armature_active_bone(armature)?;
                        let candidates=self::pose(e,candidate,armature)?;
                        if let Some(target)=candidates.iter().find(|b|b.visible&&b.selected&&Some(b.bone)==active)
                            .or_else(||candidates.iter().find(|b|b.visible&&b.selected))
                        {
                            chosen=Some((candidate,target.name.clone()));
                        }
                    }
                    break;
                }
                if required_type.is_none_or(|ty|kind==ty){
                    if required_type==Some(2){e.enable_curve_parent_path(candidate,false)?;}
                    chosen=Some((candidate,String::new()));
                    break;
                }
            }
        }
        let (target, subtarget) = if let Some(target) = chosen {
            target
        } else if required_type.is_none() {
            let matrices = e.evaluated_bone_matrices(object)?;
            let b = matrices.bones.iter().find(|b| b.name == bone.name)
                .ok_or_else(|| ShimError::missing("evaluated bone"))?;
            let point = if kind == "IK" { Vec3::Y * e.value(bone.bone)?.float("length") } else { Vec3::ZERO };
            let location = (matrices.world * b.matrix).transform_point3(point);
            let empty = e.create_object("Empty",None)?;
            e.set_vec(empty,"location",&location.to_array())?;
            (empty, String::new())
        } else {
            return Ok(FINISHED);
        };
        let subtarget_supported = e.value(c)?.follow("data").is_some_and(|d| d.field("subtarget").is_some());
        let row = if kind == "ARMATURE" { e.create_constraint_target(c)? } else { c };
        e.set_ptr(row,"target",Some(target))?;
        if !subtarget.is_empty() && (subtarget_supported || kind == "ARMATURE") {
            e.set_str(row,"subtarget",&subtarget)?;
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
                let Some(from) = pose.iter().find(|p| p.name == mirror && p.bone != b.bone) else { continue };
                if e.value(b.bone)?.int("flag") & (1 << 21) != 0 { continue }
                if Some(from.bone) == active { new_active = Some(b.bone); }
                if only && Some(from.bone) != active && Some(b.bone) != active { continue }
                let on = (extend && b.selected) || (from.visible && from.selected);
                e.set_bool(b.channel,"select",on)?;
            }
        }
        "select_hierarchy" => {
            let direction = choice(kw,"direction","PARENT",&["PARENT","CHILD"])?;
            let extend = boolean(kw,"extend",false)?;
            let is_parent = direction == "PARENT";
            let mut wanted = HashSet::new();
            for source in pose.iter().filter(selected) {
                if is_parent {
                    if let Some(parent) = source.parent { wanted.insert(parent); }
                } else {
                    wanted.extend(pose.iter().filter(|b| b.parent == Some(source.channel)).map(|b| b.channel));
                }
            }
            if wanted.is_empty() { return Ok(CANCELLED) }
            let mut changed = false;
            for b in pose.iter().filter(|b| b.visible) {
                let select = wanted.contains(&b.channel) && e.value(b.bone)?.int("flag") & (1 << 21) == 0;
                changed |= select;
                if select || (!extend && b.selected) { e.set_bool(b.channel, "select", select)?; }
            }
            if !changed { return Ok(CANCELLED) }
            if let Some(source) = pose.iter().find(|b| b.visible && b.selected && Some(b.bone) == active) {
                let target = if is_parent {
                    pose.iter().find(|b| Some(b.channel) == source.parent)
                } else {
                    let mut children = pose.iter().filter(|b| b.parent == Some(source.channel));
                    let first = children.next();
                    first.filter(|b| e.value(b.bone).is_ok_and(|v| v.int("flag") & 16 != 0))
                        .or_else(|| children.find(|b| e.value(b.bone).is_ok_and(|v| v.int("flag") & 16 != 0)))
                        .or(first)
                };
                new_active = target.filter(|b| b.visible && e.value(b.bone).is_ok_and(|v| v.int("flag") & (1 << 21) == 0))
                    .map(|b| b.bone);
            }
        }
        "select_parent" => {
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
            if kind=="KEYINGSET" {return select_keyed_bones(e,t,object,arm,pose,extend);}
            let active_bone = pose.iter().find(|b| Some(b.bone) == active && b.visible);
            if matches!(kind, "COLLECTION" | "COLOR") && active_bone.is_none() { return Ok(CANCELLED) }
            let memberships = if kind == "COLLECTION" {
                e.bone_collection_items(active_bone.unwrap().bone,"collections")?
            } else { Vec::new() };
            let color = |e: &NativeEngine, b: &PoseBone| -> Rna<i64> {
                let palette = e.value(b.channel)?.int("color.palette_index");
                if palette == 0 { Ok(e.value(b.bone)?.int("color.palette_index")) } else { Ok(palette) }
            };
            let wanted_color = if kind == "COLOR" { Some(color(e,active_bone.unwrap())?) } else { None };
            let mut changed = false;
            for b in pose.iter().filter(|b|b.visible) {
                let matched=match kind {
                    "COLLECTION"=>e.bone_collection_items(b.bone,"collections")?.iter().any(|c|memberships.contains(c)),
                    "COLOR"=>Some(color(e,b)?) == wanted_color,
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
                    "SIBLINGS"=>b.parent.is_some() && pose.iter().filter(selected).any(|x|x.parent==b.parent),
                    _=>unreachable!(),
                };
                let selectable = e.value(b.bone)?.int("flag") & (1 << 21) == 0;
                let on = (matched && selectable) || (extend && b.selected);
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
