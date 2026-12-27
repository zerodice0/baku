use super::*;
use super::super::{pose_edit, viewport::Viewport};
use glam::{Mat4, Vec3};
use std::collections::HashSet;

const EDIT: i64 = 1;
const POSE: i64 = 1 << 6;

fn world(e: &NativeEngine, h: Handle) -> Rna<Mat4> {
    Ok(Mat4::from_cols_array(&e.object_world_matrix(h)?))
}

fn inverse(m: Mat4) -> Rna<Mat4> {
    let inv=m.inverse();
    if !inv.is_finite() { return Err(ShimError::value("snap requires an invertible object transform")); }
    Ok(inv)
}

fn mesh_center(e: &NativeEngine, active: Handle) -> Rna<Option<Vec3>> {
    let state=e.mesh_edit_selection(active)?;
    let active_face=state.active_face.filter(|&i|state.flags[2].get(i).is_some_and(|&f|f!=0));
    let Some([domain, index])=state.history.last().copied().or(active_face.map(|i|[2,i])) else {return Ok(None);};
    let mesh=e.mesh_edit_source_columns(active)?;
    let vertex=|i:usize|mesh.positions.get(i).copied().map(Vec3::from_array);
    Ok(match domain {
        0=>vertex(index),
        1=>mesh.edges.get(index).and_then(|&[a,b]|Some((vertex(a as usize)?+vertex(b as usize)?)*0.5)),
        2=>{
            let i=active_face.unwrap_or(index);
            mesh.face_offsets.get(i..i+2).and_then(|s| {
                let indices=mesh.corner_verts.get(s[0] as usize..s[1] as usize)?;
                let sum=indices.iter().try_fold(Vec3::ZERO,|sum,&v|Some(sum+vertex(v as usize)?))?;
                (!indices.is_empty()).then_some(sum/indices.len() as f32)
            })
        }
        _=>None,
    })
}

pub(in crate::native_script_ops::ops) fn set_location(e:&mut NativeEngine,h:Handle,position:Vec3)->Rna<()> {
    let value=e.value(h)?;
    let old=Vec3::from_array(value.floats("loc"));
    let locks=value.int("protectflag");
    let mut next=position;
    for i in 0..3 {if locks&(1<<i)!=0 {next[i]=old[i];}}
    if next!=old { e.set_json(h,"location",json!(next.to_array()))?; }
    Ok(())
}

fn active_key(e:&NativeEngine,object:Handle)->Rna<Option<Handle>> {
    let Some(data)=e.ptr(object,"data")? else {return Ok(None);};
    if e.value(data)?.field("key").is_none() {return Ok(None);}
    let Some(key)=e.ptr(data,"shape_keys")? else {return Ok(None);};
    let index=e.value(object)?.int("shapenr").max(1) as usize-1;
    Ok(e.collection_items(key,"key_blocks")?.get(index).copied())
}

fn mesh_shape_snap(e:&mut NativeEngine,object:Handle,key:Handle,patch:&[(usize,[f32;3])])->Rna<()> {
    if patch.is_empty() {return Ok(());}
    let owner=e.apidata_owner_handle(key)?;
    let value=e.value(owner)?;
    let basis=value.ptr("refkey")==key.old();
    let rows=if value.int("type")==1 {
        e.collection_items(owner,"key_blocks")?.into_iter().map(|h|
            Ok((h,e.value(h)?.int("relative") as usize))).collect::<Rna<Vec<_>>>()?
    }else{Vec::new()};
    let mut original=e.key_block_points(key)?;
    let deltas=patch.iter().map(|&(i,p)| original.get(i).map(|old|(i,Vec3::from_array(p)-Vec3::from_array(*old)))
        .ok_or_else(||ShimError::value("shape key does not match the edit mesh"))).collect::<Rna<Vec<_>>>()?;
    for &(i,p) in patch {original[i]=p;}
    e.key_block_set_points_flat(key,original.as_flattened())?;
    for &(h,mut parent) in &rows {
        if h==key {continue;}
        for _ in 0..rows.len() {
            let Some(&(relative,next))=rows.get(parent) else {break;};
            if relative==key {
                let mut points=e.key_block_points(h)?;
                if points.len()==original.len() {
                    for &(i,delta) in &deltas {points[i]=(Vec3::from_array(points[i])+delta).to_array();}
                    e.key_block_set_points_flat(h,points.as_flattened())?;
                }
                break;
            }
            if next==parent {break;}
            parent=next;
        }
    }
    if basis {e.mesh_patch_positions(object,patch)?;}
    Ok(())
}

pub(in crate::native_script_ops::ops) fn edit_center(e:&NativeEngine,object:Handle)->Rna<Option<Vec3>> {
    let ob=e.value(object)?;
    let Some(data)=e.ptr(object,"data")? else {return Ok(None);};
    let raw=e.value(data)?;
    Ok(match raw.ty() {
        "Mesh"=>mesh_center(e,object)?,
        "Curve"=>{
            let index=raw.int("actnu");
            let point=raw.int("actvert");
            if index<0||point<0 {return Ok(None);}
            if let Some(spline)=e.collection_items(data,"splines")?.get(index as usize) {
                e.legacy_edit_spline(*spline)?.points.get(point as usize).map(|p|p.co)
            }else{None}
        }
        "bArmature"=>raw.follow("act_edbone").map(|b|Vec3::from_array(b.floats("head"))),
        "MetaBall"=>raw.follow("lastelem").map(|p|Vec3::new(p.float("x"),p.float("y"),p.float("z"))),
        "Lattice"=>{
            let r=raw.follow("editlatt").and_then(|r|r.follow("latt")).unwrap_or(raw);
            usize::try_from(r.int("actbp")).ok()
                .and_then(|i|r.array("def").nth(i)).map(|p|Vec3::from_array(p.floats("vec")))
        }
        "GreasePencil"=>Some(inverse(world(e,object)?)?.transform_point3(Vec3::from_array(ob.floats("loc")))),
        _=>None,
    })
}

pub(in crate::native_script_ops::ops) fn edit_snap(
    e:&mut NativeEngine,scene:Handle,objects:Vec<Handle>,target:impl Fn(Vec3)->Vec3,reports:&mut Vec<String>,
)->Rna<()> {
    let mut seen=HashSet::new();
    for object in objects {
        let value=e.value(object)?;
        if value.int("mode")&EDIT==0||value.ptr("id.lib")!=0 {continue;}
        let Some(data)=value.follow("data") else {continue;};
        let ty=data.ty();
        if !matches!(ty,"Mesh"|"Curve"|"Lattice"|"MetaBall"|"bArmature"|"Curves"|"PointCloud"|"GreasePencil")
            ||data.ptr("id.lib")!=0||!seen.insert(data.old()) {continue;}
        let shape=active_key(e,object)?;
        if shape.is_some_and(|key|e.value(key).is_ok_and(|block|block.int("flag")&8!=0)) {
            reports.push(format!("The active shape key of {} is locked",value.id_name()));
            continue;
        }
        let matrix=world(e,object)?;
        let from_world=inverse(matrix)?;
        if ty=="Mesh" {
            let state=e.mesh_edit_selection(object)?;
            let mesh=e.mesh_edit_source_columns(object)?;
            let patch=state.flags[0].iter().enumerate().filter_map(|(i,&sel)| {
                if sel==0||state.hidden[0][i]!=0 {return None;}
                let p=Vec3::from_array(mesh.positions[i]);
                let q=from_world.transform_point3(target(matrix.transform_point3(p)));
                (p!=q).then_some((i,q.to_array()))
            }).collect::<Vec<_>>();
            if let Some(key)=shape {mesh_shape_snap(e,object,key,&patch)?;}
            else {e.mesh_patch_positions(object,&patch)?;}
        }else{
            for geometry in e.transform_geometry(object,scene)? {
                let to_world=matrix.as_dmat4()*geometry.local_to_object;
                let to_local=to_world.inverse();
                let positions=geometry.points.iter().map(|pnt| {
                    if !pnt.selected||pnt.hidden {return None;}
                    let from=Vec3::from_array(pnt.position);
                    let at=target(to_world.transform_point3(from.as_dvec3()).as_vec3());
                    let next=to_local.transform_point3(at.as_dvec3()).as_vec3();
                    (from!=next).then_some(next.to_array())
                }).collect::<Vec<_>>();
                e.write_transform_geometry(geometry,&positions,None)?;
            }
        }
    }
    Ok(())
}

fn pose_center(e:&NativeEngine,active:Handle)->Rna<Option<Vec3>> {
    let Some(arm)=e.ptr(active,"data")? else {return Ok(None);};
    let Some(bone)=e.armature_active_bone(arm)? else {return Ok(None);};
    if !e.bone_visible_in_collections(bone)? {return Ok(None);}
    let mut channel=e.find_pose_bone(active,e.value(bone)?.string("name"))?;
    let v=e.value(channel)?;
    if v.int("flag")&16!=0&&v.ptr("custom")!=0&&e.value(arm)?.int("flag")&(1<<10)==0 {
        if let Some(custom)=e.ptr(channel,"custom_tx")? {channel=custom;}
    }
    let head:[f32;3]=serde_json::from_value(e.api_pose_member(channel,"head")?)
        .map_err(|err|ShimError::value(err.to_string()))?;
    Ok(Some(world(e,active)?.transform_point3(Vec3::from_array(head))))
}

pub(in crate::native_script_ops::ops) struct AutoKey {
    mode:i64,
    flags:i64,
    active:i64,
    scene:Handle,
}

impl AutoKey {
    pub(in crate::native_script_ops::ops) fn new(e:&NativeEngine,scene:Handle)->Rna<Self> {
        let raw=e.value(scene)?;
        let tool=raw.follow("toolsettings");
        let mode=tool.map_or(0,|v|v.int("autokey_mode"));
        let flags=if mode&1!=0 {
            tool.map_or(0,|v|v.int("keying_flag"))|
                e.with_user_preferences(|p|Ok(p.int(p.root(),"keying_flag").unwrap_or(0)))?
        }else{0};
        Ok(Self {mode,flags,active:raw.int("active_keyingset"),scene})
    }

    pub(in crate::native_script_ops::ops) fn apply(&self,e:&mut NativeEngine,object:Handle,h:Handle)->Rna<()> {
        self.apply_paths(e,object,h,&["location"])
    }

    pub(in crate::native_script_ops::ops) fn apply_pose_transform(
        &self,e:&mut NativeEngine,object:Handle,channel:Handle,default_paths:&[&str],
    )->Rna<()> {
        self.apply_paths(e,object,channel,default_paths)
    }

    pub(in crate::native_script_ops::ops) fn insert_needed(&self)->bool { self.flags&2!=0 }

    fn apply_paths(&self,e:&mut NativeEngine,object:Handle,h:Handle,default_paths:&[&str])->Rna<()> {
        if self.mode&1==0 {return Ok(());}
        let scene=e.value(self.scene)?;
        let frame=scene.int("r.cfra") as f32+scene.float("r.subframe");
        let replace=self.mode&5==5;
        let action_frame=if replace {
            if let Some(ad)=e.ptr(object,"animation_data")? {
                e.nla_edit_time(ad)?.map_or(frame,|mapping|mapping.action(frame))
            }else{frame}
        }else{frame};
        let builtin=if self.flags&(1<<6)!=0&&self.active!=0 {
            if self.active>0 {
                if !replace {return e.native_absolute_keying_set(self.scene,"__ACTIVE__").map(|_|());}
                return self.replace_absolute(e,object,frame,action_frame);
            }
            super::super::super::rna::apidata::builtin_keying_set((self.active.unsigned_abs()-1) as usize)
                .ok_or_else(||ShimError::value("invalid active keying set"))?
        }else if self.flags&1!=0 {"Available"}else{""};
        let pose=object!=h;
        let escaped=if pose {format!("pose.bones[{}].",json!(e.value(h)?.string("name")))}else{String::new()};
        if replace||builtin=="Available" {
            let curves=e.pose_action_curves(object)?;
            let paths=if builtin.is_empty() {Vec::new()} else {auto_key_paths(e,h,builtin,pose)?};
            for curve in curves {
                let raw=e.value(curve)?;
                let path=raw.string("rna_path");
                let Some(property)=path.strip_prefix(&escaped) else {continue;};
                if builtin!="Available"&&if builtin.is_empty() {!default_paths.contains(&property)} else {!paths.iter().any(|p|p==property)} {continue;}
                if pose&&property.contains("pose.bones[") {continue;}
                if replace&&(raw.ptr("bezt")==0||!e.fcurve_keyframe_points_get_co(curve)?.chunks_exact(2)
                    .any(|p|(p[0]-action_frame).abs()<0.0001)) {continue;}
                let index=raw.int("array_index") as i32;
                let property=property.to_owned();
                e.keyframe_insert(h,&property,index,Some(frame as f64))?;
            }
        }else if builtin.is_empty() {
            for path in default_paths { e.keyframe_insert(h,path,-1,Some(f64::from(frame)))?; }
        }else{
            for path in auto_key_paths(e,h,builtin,pose)? {
                e.keyframe_insert(h,&path,-1,Some(f64::from(frame)))?;
            }
        }
        Ok(())
    }

    fn replace_absolute(&self,e:&mut NativeEngine,object:Handle,frame:f32,action_frame:f32)->Rna<()> {
        let Some(set)=e.apidata_active_keying_set(self.scene)? else {return Ok(());};
        for curve in e.pose_action_curves(object)? {
            let raw=e.value(curve)?;
            let index=raw.int("array_index") as i32;
            let path=raw.string("rna_path");
            if raw.ptr("bezt")==0||!e.value(set)?.list("paths").any(|row|row.ptr("id")==object.old()
                &&row.string("rna_path")==path&&(row.int("flag")&1!=0||row.int("array_index")==i64::from(index)))
                ||!e.fcurve_keyframe_points_get_co(curve)?.chunks_exact(2).any(|p|(p[0]-action_frame).abs()<0.0001)
            {continue;}
            let path=path.to_owned();
            e.keyframe_insert(object,&path,index,Some(f64::from(frame)))?;
        }
        Ok(())
    }
}

fn auto_key_paths(e:&NativeEngine,h:Handle,kind:&str,pose:bool)->Rna<Vec<String>> {
    let raw=e.value(h)?;
    let rotation=raw.int("rotmode");
    let rot=match rotation {0=>"rotation_quaternion",-1=>"rotation_axis_angle",_=>"rotation_euler"};
    let basic:&[&str]=match kind {
        "Location"|"BUILTIN_KSI_Location"=>&["location"],
        "Rotation"|"BUILTIN_KSI_Rotation"=>&[rot],
        "Scaling"|"BUILTIN_KSI_Scaling"=>&["scale"],
        "BUILTIN_KSI_LocRot"=>&["location",rot],
        "BUILTIN_KSI_LocScale"=>&["location","scale"],
        "BUILTIN_KSI_RotScale"=>&[rot,"scale"],
        "LocRotScale"|"BUILTIN_KSI_LocRotScale"|"LocRotScaleCProp"=>&["location",rot,"scale"],
        "BUILTIN_KSI_DeltaLocation" if !pose=>&["delta_location"],
        "BUILTIN_KSI_DeltaRotation" if !pose=>&[if rotation==0 {"delta_rotation_quaternion"}else{"delta_rotation_euler"}],
        "BUILTIN_KSI_DeltaScale" if !pose=>&["delta_scale"],
        "BUILTIN_KSI_DeltaLocation"|"BUILTIN_KSI_DeltaRotation"|"BUILTIN_KSI_DeltaScale"|"Available"=>&[],
        "BUILTIN_KSI_BendyBones" if !pose=>&[],
        "BUILTIN_KSI_BendyBones"=>&["bbone_curveinx","bbone_curveinz","bbone_curveoutx","bbone_curveoutz",
            "bbone_rollin","bbone_rollout","bbone_scalein","bbone_scaleout","bbone_easein","bbone_easeout"],
        _=>return Err(ShimError::unsupported(format!("snap auto-key set {kind}"))),
    };
    let mut paths:Vec<String>=basic.iter().map(|&p|p.to_owned()).collect();
    if kind=="LocRotScaleCProp" {
        for name in e.idprop_keys(h)? {
            if e.idprop_get(h,&name).is_ok_and(|v|v.is_number()||v.is_boolean()
                ||v.as_array().is_some_and(|v|v.iter().all(|v|v.is_number()||v.is_boolean())))
            {
                paths.push(format!("[{}]",json!(name)));
            }
        }
    }
    Ok(paths)
}

/// Selected pose bones that can move, with their head positions in world space.
pub(in crate::native_script_ops::ops) fn pose_heads(e:&NativeEngine,object:Handle)->Rna<Vec<(Handle,Vec3)>> {
    let v=e.value(object)?;
    if v.int("mode")&POSE==0||v.int("type")!=25||v.ptr("id.lib")!=0 {return Ok(Vec::new());}
    let Some(arm)=e.ptr(object,"data")? else {return Ok(Vec::new());};
    let matrix=world(e,object)?;
    let mut heads=Vec::new();
    for bone in pose_edit::pose(e,object,arm)? {
        if bone.visible&&bone.selected&&e.value(bone.bone)?.int("flag")&16==0 {
            let head:[f32;3]=serde_json::from_value(e.api_pose_member(bone.channel,"head")?)
                .map_err(|err|ShimError::value(err.to_string()))?;
            heads.push((bone.channel,matrix.transform_point3(Vec3::from_array(head))));
        }
    }
    Ok(heads)
}

/// Blender moves every selected bone to the grid, but only chain roots elsewhere.
pub(in crate::native_script_ops::ops) fn pose_snap(
    e:&mut NativeEngine,objects:Vec<Handle>,target:impl Fn(Vec3)->Vec3,skip_children:bool,autokey:&AutoKey,
)->Rna<()> {
    for object in objects {
        let heads=pose_heads(e,object)?;
        if heads.is_empty() {continue;}
        let from_world=inverse(world(e,object)?)?;
        let moving:HashSet<_>=heads.iter().map(|&(h,_)|h).collect();
        let mut plan=Vec::with_capacity(heads.len());
        for (h,head) in heads {
            let mut parent=if skip_children {e.ptr(h,"parent")?}else{None};
            let mut ancestor_moves=false;
            while let Some(p)=parent {
                if moving.contains(&p) {ancestor_moves=true;break;}
                parent=e.ptr(p,"parent")?;
            }
            if !ancestor_moves {
                plan.push((h,e.api_pose_local_location(h,from_world.transform_point3(target(head)))?));
            }
        }
        for (h,at) in plan {set_location(e,h,at)?;autokey.apply(e,object,h)?;}
    }
    Ok(())
}

pub(super) fn active(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let no_active=|reports:&mut Vec<String>|{reports.push("No active element found!".into());Ok(CANCELLED)};
    let Some(object)=t.active(e) else {return no_active(reports);};
    let value=e.value(object)?;
    let mode=value.int("mode");
    let view=Viewport::from_context(e,t)?;
    let objects=super::selection::objects(e,t,Some(&view),false)?;
    let scene=t.scene(e)?;
    if mode&EDIT!=0 {
        let Some(center)=edit_center(e,object)? else {return no_active(reports);};
        let target=world(e,object)?.transform_point3(center);
        e.transaction(|e|edit_snap(e,scene,objects,|_|target,reports))?;
        return Ok(FINISHED);
    }
    let autokey=AutoKey::new(e,scene)?;
    if mode&POSE!=0 {
        let Some(target)=pose_center(e,object)? else {return no_active(reports);};
        e.transaction(|e|pose_snap(e,objects,|_|target,true,&autokey))?;
        return Ok(FINISHED);
    }
    let flags=e.value(scene)?.follow("toolsettings").map_or(0,|v|v.int("transform_flag"));
    let selected:HashSet<_>=t.selected(e)?.into_iter().collect();
    let target=world(e,object)?.w_axis.truncate();
    let mut plan=Vec::with_capacity(selected.len());
    for h in objects {
        if !selected.contains(&h) {continue;}
        let v=e.value(h)?;
        if v.ptr("id.lib")!=0 {continue;}
        let mut depth=0;
        let mut parent=v.follow("parent");
        while let Some(p)=parent {depth+=1;parent=p.follow("parent");}
        plan.push((depth,h));
    }
    e.transaction(|e| {
        let mut origin_ids=HashSet::new();
        let mut origins=Vec::new();
        let mut children=Vec::new();
        let mut mixed_chain=Vec::new();
        let moving:HashSet<_>=plan.iter().map(|&(_,h)|h).collect();
        for &(_,h) in &plan {
            if flags&2!=0&&let Some(data)=e.ptr(h,"data")? {
                let raw=e.value(data)?;
                if raw.ptr("id.lib")==0&&origin_ids.insert(data) {
                    origins.push((h,data,world(e,h)?));
                }
            }
            if flags&4!=0 {
                let previous=world(e,h)?;
                let raw=e.value(h)?;
                if let Some(parent)=e.ptr(h,"parent")?&&!moving.contains(&parent) {
                    let mut ancestor=e.ptr(parent,"parent")?;
                    while let Some(root)=ancestor {
                        if moving.contains(&root) {
                            let matrix=Mat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(raw));
                            mixed_chain.push((root,h,world(e,root)?,world(e,parent)?,previous,matrix));
                            break;
                        }
                        ancestor=e.ptr(root,"parent")?;
                    }
                }
                for child in e.collection_items(h,"children")? {
                    if moving.contains(&child) {continue;}
                    let raw=e.value(child)?;
                    if raw.ptr("id.lib")!=0 {continue;}
                    let matrix=Mat4::from_cols_array_2d(&ba_blend::scene::read_parent_inverse(raw));
                    children.push((h,child,previous,matrix));
                }
            }
        }
        plan.sort_by_key(|(depth,_)|*depth);
        for (_,h) in plan {
            let space=world(e,h)?;
            let delta=target-space.w_axis.truncate();
            let old=Vec3::from_array(e.evaluated_value(h)?.floats("loc"));
            let loc=old+e.object_local_translation(h,space,delta)?;
            set_location(e,h,loc)?;
            autokey.apply(e,h,h)?;
        }
        let mut corrections=Vec::with_capacity(children.len()+mixed_chain.len());
        for (parent,child,previous,matrix) in children {
            let now=world(e,parent)?;
            if now!=previous {corrections.push((child,inverse(now)?*previous*matrix));}
        }
        for (root,child,root_before,parent_before,child_before,matrix) in mixed_chain {
            let now=world(e,root)?;
            if now!=root_before {
                let parent_inverted=inverse(parent_before)?;
                let previous=parent_inverted*child_before;
                let carried=parent_inverted*now*inverse(root_before)?*child_before;
                corrections.push((child,carried*inverse(previous)?*matrix));
            }
        }
        for (child,matrix) in corrections {
            e.set_vec(child,"matrix_parent_inverse",&matrix.to_cols_array())?;
        }
        for (h,data,previous) in origins {
            let now=world(e,h)?;
            if now==previous {continue;}
            let correction=inverse(now)?*previous;
            match e.value(data)?.ty() {
                "Mesh"=>e.api_mesh_transform(data,correction,true)?,
                "Curve"|"Lattice"|"MetaBall"=>e.api_legacy_transform(data,correction,true)?,
                "bArmature"=>e.api_armature_transform(data,correction)?,
                "Curves"|"PointCloud"|"GreasePencil"=>e.api_origin_attribute_transform(data,correction)?,
                _=>{},
            }
        }
        Ok(())
    })?;
    Ok(FINISHED)
}
