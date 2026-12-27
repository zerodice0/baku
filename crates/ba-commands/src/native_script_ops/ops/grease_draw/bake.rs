use super::*;
use ba_blend::grease_pencil as gp;
use ba_core::dom::GpBakeSource;
use glam::{Mat4,Vec3};
use std::collections::{HashMap,HashSet};
type Record<'a> = ba_blend::Value<'a>;

pub(super) fn poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    mode=="OBJECT" && t.area_space(e).is_some() && t.active(e).is_some_and(|o|e.value(o).is_ok_and(|v|matches!(v.int("type"),0|30)))
}
fn collection_members(e:&NativeEngine,c:Record<'_>,seen:&mut HashSet<u64>,out:&mut Vec<Handle>)->Rna<()> {
    if c.int("flag")&1!=0 || !seen.insert(c.old()) {return Ok(());}
    for v in c.list("gobject").filter_map(|entry|entry.follow("ob")) {
        if v.int("visibility_flag")&1==0 {out.push(e.find(Kind::Object,v.id_name())?);}
    }
    for child in c.list("children").filter_map(|v|v.follow("collection")) {
        collection_members(e,child,seen,out)?;
    }
    Ok(())
}

fn instances(e:&NativeEngine,object:Handle,local:Option<&[Handle]>,seen:&mut HashSet<u64>,depth:usize,out:&mut Vec<Handle>)->Rna<()> {
    if depth>=8 || !seen.insert(object.old()) {return Ok(());}
    let obj=e.evaluated_value(object)?;
    if obj.int("visibility_flag")&1!=0 {return Ok(());}
    let flags=obj.int("transflag");
    if let Some(sources)=e.gp_node_instance_sources(object)? {
        for source in sources {
            if e.value(source)?.int("type")==30 {out.push(source);}
            instances(e,source,local,seen,depth+1,out)?;
        }
        return Ok(());
    }
    if flags&(1<<11)!=0 && obj.ptr("particlesystem.first")!=0 {
        for source in e.gp_particle_instance_sources(object)? {
            if e.value(source)?.int("type")==30 {out.push(source);}
            instances(e,source,local,seen,depth+1,out)?;
        }
        return Ok(());
    }
    if obj.int("type")==1 && flags&((1<<4)|(1<<9))!=0 {
        if !e.gp_legacy_instance_domain(object,flags&(1<<4)==0)? {return Ok(());}
        let scene_members;
        let members=if let Some(local)=local {local}else{
            scene_members=e.apidata_context_objects(e.view_layer()?,"depsgraph")?;
            &scene_members
        };
        for &source in members {
            let v=e.evaluated_value(source)?;
            let mut parent=v.follow("parent");
            for _ in 0..gp::MAX_RECORDS {
                let Some(p)=parent else {break;};
                if p.old()==object.old() {
                    if v.int("type")==30 {out.push(source);}
                    instances(e,source,local,seen,depth+1,out)?;
                    break;
                }
                parent=p.follow("parent");
            }
        }
    }else if flags&(1<<8)!=0 && let Some(collection)=obj.follow("instance_collection") {
        let mut members=Vec::new();
        collection_members(e,collection,&mut HashSet::new(),&mut members)?;
        for &source in &members {
            if source==object {continue;}
            if e.value(source)?.int("type")==30 {out.push(source);}
            instances(e,source,Some(&members),seen,depth+1,out)?;
        }
    }
    Ok(())
}

fn map_material(slots:&[Option<Handle>],remap:&mut[i32],materials:&mut Vec<Handle>,index:i32) {
    let i=index as usize;
    if let Some(mat)=slots.get(i).copied().flatten() && remap[i]<0 {
        remap[i]=materials.iter().position(|&h|h==mat).unwrap_or_else(|| {
            materials.push(mat);
            materials.len()-1
        }) as i32;
    }
}

pub(super) use gp::{animated_visibility,retain_layer};

pub(super) fn run(e:&mut NativeEngine,k:&Kw,t:&Targets,reports:&mut Reports)->Rna<&'static str> {
    if t.invoked() {return Ok("INTERFACE");}
    let scene=t.scene(e)?;
    let s=e.value(scene)?;
    let start=operator_int(k,"frame_start",1)?.clamp(1,100000).max(s.int("r.sfra") as i32);
    let end=operator_int(k,"frame_end",250)?.clamp(1,100000).min(s.int("r.efra") as i32);
    let step=operator_int(k,"step",1)?.clamp(1,100);
    let offset=operator_int(k,"frame_target",1)?.clamp(1,100000)-start;
    let only_selected=operator_bool(k,"only_selected",false)?;
    let mode=choice(k,"project_type","KEEP",&["KEEP","FRONT","SIDE","TOP","VIEW","CURSOR"])?;
    let origin=Vec3::from_array(s.floats("cursor.location"));
    let project=if mode=="KEEP" { None } else {
        let view=gesture::view(e,t)?;
        let camera=view.inverse_view;
        let normal=match mode {
            "FRONT"=>Vec3::Y,"SIDE"=>Vec3::X,"TOP"=>Vec3::Z,
            "CURSOR"=>super::primitive::cursor(s).z_axis.truncate(),
            _=>camera.z_axis.truncate(),
        };
        let perspective=view.is_perspective;
        Some((camera,normal,perspective))
    };
    let collection=super::super::object_author::current_collection(e)?;
    let active=t.active(e).ok_or_else(||ShimError::missing("active bake object"))?;
    let mut objects=Vec::new();
    let selected=t.selected(e)?;
    if e.value(active)?.int("type")==30 {objects.push(active);}
    if e.value(active)?.int("type")==0 || selected.iter().any(|&o|o!=active && e.value(o).is_ok_and(|v|v.int("type")==0)) {
        instances(e,active,None,&mut HashSet::new(),0,&mut objects)?;
    }
    for object in selected {
        if object!=active && e.value(object)?.int("type")==30 {objects.push(object);}
    }
    let mut unique=HashSet::new();
    objects.retain(|o|unique.insert(o.old()));
    let mut excluded=HashSet::new();
    let mut layers=Vec::new();
    let mut slots=Vec::new();
    let mut evaluated=Vec::new();
    let mut output_names=HashMap::new();
    let mut layer_indexes=Vec::new();
    for (object_i,&object) in objects.iter().enumerate() {
        let v=e.value(object)?;
        if only_selected && let Some(adt)=v.follow("adt") && let Some(raw)=adt.follow("action")
            && let Some(action)=ba_blend::rig::action(raw) {
            let mut collect=|f:&ba_blend::rig::FCurve| {
                if let Some(curve)=raw.get(f.old) {
                    for key in curve.array("bezt").take(curve.int("totvert").max(0) as usize) {
                        if key.int("f2")&1!=0 { excluded.insert(key.floats::<9>("vec")[3] as i32); }
                    }
                }
            };
            if action.layers.is_empty() { for f in &action.fcurves { collect(f); } }
            else { for f in action.slot_fcurves(adt.int("slot_handle") as i32) { collect(f); } }
        }
        let data=e.ptr(object,"data")?.ok_or_else(||ShimError::missing("Grease Pencil bake data"))?;
        let modified=e.gp_needs_evaluated_geometry(object,data)?;
        let visibility=animated_visibility(e.value(data)?);
        if modified {evaluated.push((object_i,object,data,visibility.clone()));}
        slots.push(e.material_slots(object)?);
        if e.gp_has_node_modifier(object)? {continue;}
        for layer in e.gp_nodes(data,None,gp::LAYER)? {
            let l=e.value(layer)?;
            if !retain_layer(l,&visibility) {continue;}
            let name=format!("{}_{}",v.id_name(),l.string("base.name"));
            let dest=*output_names.entry(name.clone()).or_insert_with(|| {
                let i=layers.len();
                layers.push((name,Vec::new()));
                i
            });
            if !modified {layer_indexes.push((object_i,layer,dest));}
        }
    }
    let mut materials=Vec::new();
    let mut remap:Vec<_>=slots.iter().map(|s|vec![-1;s.len()]).collect();
    let mut any_frame=false;
    let saved=e.checkpoint();
    let sample=(||->Rna<()> {
        for frame in start..=end {
            if (frame-start)%step!=0 && frame!=end || excluded.contains(&frame) { continue; }
            any_frame=true;
            e.frame_set_for_render(frame)?;
            let number=frame+offset;
            for (i,object,data,visibility) in &evaluated {
                let (i,object,data)=(*i,*object,*data);
                for d in e.gp_capture_evaluated(object,data,false,reports)? {
                    let authored=d.layer.map(|l|e.evaluated_value(l)).transpose()?;
                    if authored.is_some_and(|l|!retain_layer(l,visibility)) {continue;}
                    let (name,world)=if let Some(node)=&d.node_layer {
                        (node.name.as_str(),node.world)
                    }else{
                        let layer=d.layer.ok_or_else(||ShimError::missing("Grease Pencil layer"))?;
                        let l=authored.ok_or_else(||ShimError::missing("Grease Pencil layer"))?;
                        (l.string("base.name"),e.gp_layer_world(object,layer)?)
                    };
                    let name=format!("{}_{name}",e.value(object)?.id_name());
                    let dest=*output_names.entry(name.clone()).or_insert_with(|| {
                        let i=layers.len();
                        layers.push((name,Vec::new()));
                        i
                    });
                    let samples=&mut layers[dest].1;
                    if samples.last().is_some_and(|s:&(i32,GpBakeSource,Mat4,usize)|s.0==number)
                        || d.node_layer.as_ref().is_some_and(|n|!n.has_drawing) {continue;}
                    let map=if let Some(node)=&d.node_layer {
                        let mut map=vec![-1;node.slots.len()];
                        for m in d.materials() {map_material(&node.slots,&mut map,&mut materials,m);}
                        let index=remap.len();
                        remap.push(map);
                        index
                    }else{
                        for m in d.materials() {map_material(&slots[i],&mut remap[i],&mut materials,m);}
                        i
                    };
                    samples.push((number,GpBakeSource::Evaluated(d),Mat4::from_translation(-origin)*world,map));
                }
            }
            for &(i,layer,dest) in &layer_indexes {
                let samples=&mut layers[dest].1;
                if samples.last().is_some_and(|s:&(i32,GpBakeSource,Mat4,usize)|s.0==number) {continue;}
                let Some(key)=e.gp_frame_at(layer,frame)? else {continue;};
                let Some(drawing)=e.gp_frame_drawing(layer,key)? else {continue;};
                let matrix=Mat4::from_translation(-origin)*e.gp_layer_world(objects[i],layer)?;
                let v=e.value(drawing)?;
                let attr=gp::attr(v,gp::GEOMETRY,"material_index");
                for j in 0..v.int("geometry.curve_size").max(0) as usize {
                    map_material(&slots[i],&mut remap[i],&mut materials,attr.and_then(|a|a.int(j)).unwrap_or(0));
                }
                samples.push((number,GpBakeSource::Drawing(drawing),matrix,i));
            }
        }
        Ok(())
    })();
    e.restore(&saved)?;
    sample?;
    e.transaction(|e| {
        let name="GreasePencil";
        let data=e.create(Kind::GreasePencil,name)?;
        let object=e.create_unlinked_object(name,Some(data))?;
        e.link_object(collection,object)?;
        e.set_json(object,"location",json!(origin.to_array()))?;
        e.select(&[object],Some(object))?;
        e.gp_append_object_materials(object,data,&materials,true)?;
        if any_frame {
            let mut dest=Vec::new();
            for (name,samples) in layers {dest.push((e.gp_add_node(data,&name,false,None,true)?,samples));}
            e.gp_bake_frames(data,&dest,&remap,|p| {
                let Some((camera,n,perspective))=project else { return p; };
                let d=if perspective { p+origin-camera.w_axis.truncate() } else { -camera.z_axis.truncate() };
                let denominator=d.dot(n);
                if denominator.abs()<1e-12 { p } else { p-d*(p.dot(n)/denominator) }
            })?;
        }
        Ok(())
    })?;
    Ok(FINISHED)
}
