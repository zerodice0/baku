use super::{Edit, Handle, Key, NativeEngine, Result, ShimError};
use super::authoring::{read_uint_slice, walk_pointer_offsets, write_uint_slice};
use ba_blend::Value;
use glam::{Mat3, Mat4, Vec3};
use rustc_hash::{FxHashMap, FxHashSet};

/// Relocate only the DATA reachable from these roots. Global ID links are kept;
/// unrelated allocations still belong to the original ID.
fn clone_owned(e: &mut Edit<'_>, from: u64, to: u64, roots: impl IntoIterator<Item=u64>) -> Result<FxHashMap<u64, Key>> {
    let file = e.file;
    let header = file.header();
    let mut pending: Vec<_> = roots.into_iter().filter(|&addr| addr != 0).collect();
    let mut copied = FxHashMap::default();
    let mut layouts = FxHashMap::<(usize, usize), Vec<(usize, bool)>>::default();
    let mut fixups = Vec::new();
    let mut arrays = FxHashSet::default();
    while let Some(old) = pending.pop() {
        if copied.contains_key(&old) { continue; }
        let Some(block) = file.local_block_meta(from, old) else { continue; };
        let payload = file.shared_local_payload(from, old).ok_or_else(|| ShimError::missing("armature DATA payload"))?;
        let dest = e.add_shared_data(to, block.sdna, block.count, payload.clone())?;
        copied.insert(old, dest);
        if block.sdna == 0 { continue; }
        let layout = layouts.entry((block.sdna, block.count)).or_insert_with(|| {
            let mut out = Vec::new();
            walk_pointer_offsets(file.dna(), block.sdna, block.count, header.pointer_size, |at, array| out.push((at,array)));
            out
        });
        for &(offset,array) in layout.iter() {
            let src = payload.get(offset..offset+header.pointer_size).ok_or_else(|| ShimError::invalid("truncated armature DATA pointer"))?;
            let pointer = read_uint_slice(header.endian, src);
            if pointer == 0 || file.local_block_meta(from, pointer).is_none() { continue; }
            pending.push(pointer);
            fixups.push((dest,offset,pointer));
            if array && let Some(block) = file.local_block_meta(from,pointer) && block.sdna == 0 && arrays.insert(pointer) {
                let bytes = file.local_payload(from,pointer).ok_or_else(|| ShimError::missing("armature pointer array"))?;
                for word in bytes.chunks_exact(header.pointer_size) {
                    let address=read_uint_slice(header.endian,word);
                    if file.local_block_meta(from,address).is_some() { pending.push(address); }
                }
            }
        }
    }
    for (dest,offset,old) in fixups {
        let Some(&new)=copied.get(&old) else {continue;};
        write_uint_slice(header.endian,&mut e.bytes_mut(dest)?[offset..offset+header.pointer_size],new.old)?;
    }
    for source in arrays {
        for word in e.bytes_mut(copied[&source])?.chunks_exact_mut(header.pointer_size) {
            if let Some(new)=copied.get(&read_uint_slice(header.endian,word)) {
                write_uint_slice(header.endian,word,new.old)?;
            }
        }
    }
    Ok(copied)
}

fn append_cloned(e:&mut Edit<'_>, owner:Key, list:&str, items:impl IntoIterator<Item=Key>) -> Result<()> {
    for item in items {
        e.ptr(item,"next",0)?;
        e.ptr(item,"prev",0)?;
        e.push(owner,list,item)?;
    }
    Ok(())
}

fn rename_path(path:&str,names:&FxHashMap<String,String>)->Option<String> {
    let (bone, suffix)=super::apimesh::animation::pose_path(path)?;
    let renamed=names.get(&bone).filter(|&new|new!=&bone)?;
    let quoted=serde_json::to_string(renamed).ok()?;
    Some(format!("pose.bones[{quoted}]{suffix}"))
}

fn inverse_ortho(m:Mat4)->Mat4 {
    let inverse=m.inverse();
    if inverse.is_finite() {return inverse;}
    let mut columns=[m.x_axis.truncate(),m.y_axis.truncate(),m.z_axis.truncate()];
    for axis in 0..3 {
        if columns[axis].length_squared()!=0. {continue;}
        let a=columns[(axis+1)%3];let b=columns[(axis+2)%3];
        columns[axis]=if a.length_squared()!=0. && b.length_squared()!=0. {a.cross(b).normalize_or_zero()}
            else if let Some(unit)=[a,b].into_iter().find_map(Vec3::try_normalize) {unit.any_orthonormal_vector()}
            else {[Vec3::X,Vec3::Y,Vec3::Z][axis]};
    }
    let inverse=Mat4::from_cols(columns[0].extend(0.),columns[1].extend(0.),columns[2].extend(0.),m.w_axis).inverse();
    if inverse.is_finite() {inverse}else{Mat4::IDENTITY}
}

impl NativeEngine {
    pub fn join_armature_objects(&mut self, active: Handle, selected: &[Handle], warnings: &mut Vec<String>) -> Result<bool> {
        let target=self.ptr(active,"data")?.ok_or_else(||ShimError::missing("active armature data"))?;
        if !selected.contains(&active) || self.value(target)?.ptr("edbo")!=0 {
            warnings.push("Active object is not a selected armature in object or pose mode".into());
            return Ok(false);
        }
        self.writable(active)?;
        self.writable(target)?;
        let (mut sources,mut objects,mut data)=(Vec::new(),FxHashSet::default(),FxHashSet::default());
        for &obj in selected {
            if !objects.insert(obj) || self.value(obj)?.int("type")!=25 || self.writable(obj).is_err() {continue;}
            let arm=self.ptr(obj,"data")?.ok_or_else(||ShimError::missing("armature data"))?;
            if !data.insert(arm) {
                warnings.push(format!("Cannot join objects that share armature data: {}",self.value(arm)?.id_name()));
                return Ok(false);
            }
            if obj!=active {self.writable(arm)?; sources.push((obj,arm));}
        }
        if sources.is_empty() {return Ok(true);}
        let inv=inverse_ortho(Mat4::from_cols_array(&self.object_world_matrix(active)?));
        let dst_pose=self.ensure_object_pose(active)?.ok_or_else(||ShimError::missing("active armature pose"))?;
        let mode=self.value(active)?.int("mode")&!64;
        self.edit(|e|e.int(active.key,"mode",mode))?;
        let mut names_taken=self.bones(target)?.into_iter().map(|h|Ok(self.value(h)?.string("name").to_owned())).collect::<Result<Vec<_>>>()?;
        let mut collections=self.bone_collection_items(target,"collections_all")?.into_iter()
            .map(|h|Ok((self.value(h)?.string("name").to_owned(),h))).collect::<Result<FxHashMap<_,_>>>()?;
        for (source,arm) in sources {
            let matrix=inv*Mat4::from_cols_array(&self.object_world_matrix(source)?);
            let src_bones=self.bones(arm)?;
            let roots=self.root_bones(arm)?;
            let mut names=FxHashMap::default();
            let mut geometry=Vec::with_capacity(src_bones.len());
            for bone in &src_bones {
                let v=self.value(*bone)?;
                let name=v.string("name");
                let new=super::nested::unique_child_name(name,63,&names_taken);
                names_taken.push(new.clone());
                names.insert(name.to_owned(),new);
                let head=Vec3::from_array(v.floats("arm_head"));
                let tail=Vec3::from_array(v.floats("arm_tail"));
                let roll=v.float("arm_roll");
                let end_head=matrix.transform_point3(head);
                let end_tail=matrix.transform_point3(tail);
                let before=Mat3::from_cols_array(&Self::bone_rest_matrix((tail-head).to_array(),roll));
                let after=Mat3::from_cols_array(&Self::bone_rest_matrix((end_tail-end_head).to_array(),roll));
                let difference=(Mat3::from_mat4(matrix)*before).inverse()*after;
                let roll=if difference.is_finite() {roll-difference.z_axis.x.atan2(difference.z_axis.z)}else{roll};
                geometry.push((end_head.to_array(),end_tail.to_array(),roll));
            }
            let copied=self.edit(|e|{
                let copied=clone_owned(e,arm.old(),target.old(),roots.first().into_iter().map(|h|h.old()))?;
                append_cloned(e,target.key,"bonebase",roots.iter().map(|h|copied[&h.old()]))?;
                for src in &src_bones {
                    let raw=e.value(src.key)?;
                    e.string(copied[&src.old()],"name",&names[raw.string("name")])?;
                }
                Ok(copied)
            })?;
            let geometry=src_bones.iter().zip(geometry).map(|(bone,(head,tail,roll))|
                Ok((self.handle(copied[&bone.old()])?,head,tail,roll))).collect::<Result<Vec<_>>>()?;
            self.set_armature_rest_geometries(target,geometry)?;
            let source_collections=self.bone_collection_items(arm,"collections_all")?;
            let mut parents=FxHashMap::default();
            for src in source_collections {
                let (name,flags,props)={let v=self.value(src)?;
                    (v.string("name").to_owned(),v.int("flags"),[v.ptr("prop"),v.ptr("system_properties")])};
                let dst=if let Some(&dst)=collections.get(&name) {dst}else{
                    let parent=self.bone_collection_parent(src)?.and_then(|p|parents.get(&p).copied());
                    let dst=self.bone_collection_new(target,&name,parent)?;
                    self.edit(|e|{
                        let copied=clone_owned(e,arm.old(),target.old(),props)?;
                        e.int(dst.key,"flags",flags)?;
                        for (field,old) in ["prop","system_properties"].into_iter().zip(props) {
                            if let Some(new)=copied.get(&old) {e.ptr(dst.key,field,new.old)?;}
                        }
                        Ok(())
                    })?;
                    collections.insert(name,dst);
                    dst
                };
                parents.insert(src,dst);
                for member in self.bone_collection_items(src,"bones")? {
                    if let Some(&key)=copied.get(&member.old()) {
                        self.bone_collection_assign(dst,self.handle(key)?,true)?;
                    }
                }
            }
            if self.ensure_object_pose(source)?.is_some() {
                let channels=self.pose_bones(source)?;
                let mut action_bindings=Vec::new();
                if names.iter().any(|(old,new)|old!=new) {
                    for &channel in &channels {
                        for constraint in self.value(channel)?.list("constraints") {
                            let Some(data)=constraint.follow("data").filter(|v|v.ty()=="bActionConstraint") else {continue;};
                            if let Some(action)=data.follow("act") {
                                action_bindings.push((data.old(),action.old(),data.int("action_slot_handle") as i32));
                            }
                        }
                    }
                }
                let mut action_copies=FxHashMap::default();
                for (_,action,slot) in &action_bindings {
                    if let std::collections::hash_map::Entry::Vacant(entry)=action_copies.entry((*action,*slot)) {
                        entry.insert(self.join_armature_action(self.handle(Key::id(*action))?,*slot,&names)?.old());
                    }
                }
                self.edit(|e|{
                    let chan=clone_owned(e,source.old(),active.old(),channels.first().into_iter().map(|h|h.old()))?;
                    for h in &channels {
                        let old=e.value(h.key)?;
                        let dst=chan[&h.old()];
                        e.string(dst,"name",&names[old.string("name")])?;
                        if old.field("bone").is_some() {
                            e.ptr(dst,"bone",copied.get(&old.ptr("bone")).map_or(0,|key|key.old))?;
                        }
                    }
                    for &(record,action,slot) in &action_bindings {
                        e.ptr(chan[&record],"act",action_copies[&(action,slot)])?;
                    }
                    append_cloned(e,dst_pose.key,"chanbase",channels.iter().map(|h|chan[&h.old()]))
                })?;
            }
            self.join_armature_retarget(source,active,&names)?;
            self.join_armature_animation(source,active,&names)?;
            self.join_armature_animation(arm,target,&names)?;
            self.remove_id_impl(source,true,false)?;
            self.empty_joined_armature(arm,&src_bones)?;
        }
        self.sync_armature_poses(target)?;
        Ok(true)
    }

    fn empty_joined_armature(&mut self,arm:Handle,bones:&[Handle])->Result<()> {
        let collections=self.bone_collection_items(arm,"collections_all")?;
        self.edit(|e|{
            for key in ["bonebase.first","bonebase.last","act_bone"] {e.ptr(arm.key,key,0)?;}
            for bone in bones {
                let raw=e.value(bone.key)?;
                for field in ["prop","system_properties"] {
                    let old=raw.ptr(field);
                    if old!=0 {super::custom::delete_property_tree(e,Key::data(arm.old(),old))?;}
                }
                e.delete(bone.key)?;
            }
            for collection in collections {
                let raw=e.value(collection.key)?;
                e.ptr(collection.key,"bones.first",0)?;
                e.ptr(collection.key,"bones.last",0)?;
                for member in raw.list("bones") {e.delete(Key::data(arm.old(),member.old()))?;}
            }
            Ok(())
        })?;
        self.sync_armature_poses(arm)
    }

    fn join_armature_retarget(&mut self, source:Handle, active:Handle, names:&FxHashMap<String,String>) -> Result<()> {
        let mut ancestors=FxHashSet::default();
        let mut cursor=Some(active);
        while let Some(h)=cursor.filter(|&h|ancestors.insert(h)) {cursor=self.ptr(h,"parent")?;}
        let ids=self.apidata_ids();
        self.edit(|e|{
            for owner in ids {
                let record=e.value(owner.key)?;
                if record.ty()=="Object" && owner!=source && record.ptr("id.lib")==0 {
                    if record.ptr("parent")==source.old() {
                        if !ancestors.contains(&owner) {e.ptr(owner.key,"parent",active.old())?;}
                        if record.int("partype")&15==7 && let Some(name)=names.get(record.string("parsubstr")) {
                            e.string(owner.key,"parsubstr",name)?;
                        }
                    }
                    let pose=record.follow("pose").into_iter().flat_map(|p|p.list("chanbase"));
                    for c in record.list("constraints").chain(pose.flat_map(|p|p.list("constraints"))) {
                        if let Some(data)=c.follow("data") {
                            for row in std::iter::once(data).chain(data.list("targets")) {
                                let key=Key::data(owner.old(),row.old());
                                for (target,subtarget) in [("tar","subtarget"),("poletar","polesubtarget"),("target","subtarget")] {
                                    if row.ptr(target)!=source.old() {continue;}
                                    let old=row.string(subtarget);
                                    if old.is_empty() {e.ptr(key,target,active.old())?;}
                                    else if let Some(name)=names.get(old) {
                                        e.ptr(key,target,active.old())?;
                                        e.string(key,subtarget,name)?;
                                    }
                                }
                            }
                        }
                    }
                }
                if record.ptr("id.lib")!=0 {continue;}
                for curve in record.follow("adt").into_iter().flat_map(|adt|adt.list("drivers")) {
                    let Some(driver)=curve.follow("driver") else {continue;};
                    let mut changed=false;
                    for variable in driver.list("variables") {
                        let Some(targets)=variable.field("targets") else {continue;};
                        let key=Key::data(owner.old(),variable.old());
                        for i in 0..variable.int("num_targets").max(0) as usize {
                            let Some(row)=targets.at(i) else {break;};
                            if row.ptr("id")!=source.old() {continue;}
                            changed=true;
                            super::drivers::write_target_id(e,key,i,active.old())?;
                            if let Some(name)=names.get(row.string("pchan_name")) {
                                super::drivers::write_target_bone(e,key,i,name)?;
                            }
                            if let Some(path)=rename_path(row.string("rna_path"),names) {
                                super::drivers::write_target_path(e,key,i,row.ptr("rna_path"),&path)?;
                            }
                        }
                    }
                    if changed {
                        e.int(Key::data(owner.old(),curve.old()),"flag",curve.int("flag")&!(1<<10))?;
                        e.int(Key::data(owner.old(),driver.old()),"flag",driver.int("flag")&!1)?;
                    }
                }
            }
            Ok(())
        })
    }

    fn join_armature_animation(&mut self, source:Handle, target:Handle, names:&FxHashMap<String,String>) -> Result<()> {
        let Some(src)=self.value(source)?.follow("adt") else {return Ok(());};
        let dst=self.value(target)?.follow("adt");
        if dst.is_some_and(|dst| (dst.int("flag")|src.int("flag"))&4!=0) {return Ok(());}
        let src_key=Key::data(source.old(),src.old());
        let dst_key=dst.map(|v|Key::data(target.old(),v.old()));
        let curve_field=super::animation::fcurve_path_field(self.document())?;
        let drivers:Vec<_>=src.list("drivers").collect();
        let tracks:Vec<_>=src.list("nla_tracks").map(Value::old).collect();
        let mut bindings=Vec::new();
        if names.iter().any(|(a,b)|a!=b) {
            if dst.is_none() {
                for (field,slot) in [("action","slot_handle"),("tmpact","tmp_slot_handle")] {
                    if let Some(action)=src.follow(field) {bindings.push((src.old(),field,action.old(),src.int(slot) as i32));}
                }
            }
            let mut strips:Vec<_>=src.list("nla_tracks").flat_map(|track|track.list("strips")).collect();
            while let Some(strip)=strips.pop() {
                if let Some(action)=strip.follow("act") {bindings.push((strip.old(),"act",action.old(),strip.int("action_slot_handle") as i32));}
                strips.extend(strip.list("strips"));
            }
        }
        let drivers:Vec<_>=drivers.into_iter().map(|v|(v.old(),rename_path(v.string(curve_field),names))).collect();
        let mut actions=FxHashMap::default();
        for (_,_,old,slot) in &bindings {
            if !actions.contains_key(&(*old,*slot)) {
                let action=self.join_armature_action(self.handle(Key::id(*old))?,*slot,names)?;
                actions.insert((*old,*slot),action.old());
            }
        }
        self.edit(|e|{
            let mut roots=Vec::new();
            if dst_key.is_none() {roots.push(src_key.old);}
            else {roots.extend(drivers.iter().map(|(old,_)|*old));roots.extend(tracks.iter().copied());}
            let copied=clone_owned(e,source.old(),target.old(),roots)?;
            if let Some(dst)=dst_key {
                let src=e.value(src_key)?;
                for field in ["slot_handle","tmp_slot_handle"] {
                    if src.field(field).is_some() {e.int(dst,field,src.int(field))?;}
                }
                for field in ["last_slot_identifier","tmp_last_slot_identifier"] {
                    if src.field(field).is_some() {e.string(dst,field,src.string(field))?;}
                }
                append_cloned(e,dst,"drivers",drivers.iter().map(|(old,_)|copied[old]))?;
                append_cloned(e,dst,"nla_tracks",tracks.iter().map(|old|copied[old]))?;
            } else {e.ptr(target.key,"adt",copied[&src_key.old].old)?;}
            for (record,field,old,slot) in bindings {e.ptr(copied[&record],field,actions[&(old,slot)])?;}
            for (old,path) in drivers {
                if let Some(path)=path {super::animation::write_text_field(e,target.old(),copied[&old],"FCurve",curve_field,&path)?;}
            }
            Ok(())
        })
    }

    fn join_armature_action(&mut self, action:Handle, slot:i32, names:&FxHashMap<String,String>) -> Result<Handle> {
        let parsed=self.document().action(action.old()).ok_or_else(||ShimError::invalid("invalid Action data"))?;
        if !parsed.fcurves.iter().chain(parsed.slot_fcurves(slot)).any(|curve|rename_path(&curve.rna_path,names).is_some()) {return Ok(action);}
        let copy=self.copy_id(action)?;
        let parsed=self.document().action(copy.old()).ok_or_else(||ShimError::invalid("invalid copied Action data"))?;
        let field=super::animation::fcurve_path_field(self.document())?;
        self.edit(|e|{
            for curve in parsed.fcurves.iter().chain(parsed.slot_fcurves(slot)) {
                if let Some(path)=rename_path(&curve.rna_path,names) {
                    super::animation::write_text_field(e,copy.old(),Key::data(copy.old(),curve.old),"FCurve",field,&path)?;
                }
            }
            Ok(())
        })?;
        Ok(copy)
    }
}
