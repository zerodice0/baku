use super::*;
use glam::{Vec2,Vec3};

const CONSTANT_DETAIL:i64=(1<<13)|(1<<16);
const BRUSH_DETAIL:i64=1<<14;

fn settings<'a>(e:&'a NativeEngine,t:&Targets)->Rna<Option<ba_blend::Value<'a>>> {
    Ok(e.value(t.scene(e)?)?.follow("toolsettings").and_then(|p|p.follow("sculpt")))
}

pub(super) fn dynamic(e:&NativeEngine,h:Handle)->bool {
    e.value(h).ok().and_then(|o|o.follow("data")).is_some_and(|m|m.int("flag")&(1<<10)!=0)
}

pub(super) fn visible(e:&NativeEngine,h:Handle)->bool {
    e.value(h).is_ok_and(|ob|ob.int("restrictflag")&1==0)
}

pub(super) fn dynamic_poll(e:&NativeEngine,t:&Targets,op:&str)->bool {
    sculpt(e,t,op) && object(e,t).is_ok_and(|h|dynamic(e,h))
}

pub(super) fn flood_poll(e:&NativeEngine,t:&Targets,op:&str)->bool {
    dynamic_poll(e,t,op) && settings(e,t).ok().flatten().is_some_and(|s|s.int("flags")&CONSTANT_DETAIL!=0)
}

pub(super) fn no_multires(e:&NativeEngine,t:&Targets,op:&str)->bool {
    sculpt(e,t,op) && object(e,t).is_ok_and(|h|e.sculpt_uses_multires(h).is_ok_and(|b|!b))
}

fn scale(e:&NativeEngine,h:Handle)->Rna<f32> {
    let world=super::super::mesh_edit::object_world_dmat4(e,h)?.as_mat4();
    Ok(world.transform_vector3(Vec3::splat(0.577_350_26)).length())
}

pub(super) fn toggle(e:&mut NativeEngine,_:&Keywords,t:&Targets,warnings:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    let enable=!dynamic(e,h);
    if enable && t.invoked() {
        if e.mesh_attributes(h)?.iter().any(|a|!matches!(a.name.as_str(),"position"|".edge_verts"|".corner_vert"|".corner_edge"|
            ".select_vert"|".select_edge"|".select_poly"|".hide_vert"|".hide_edge"|".hide_poly"|"sharp_face"|"sharp_edge"|
            "material_index"|".sculpt_mask"|".uv_seam")){
            warnings.push("Dyntopo will not preserve face sets, colors, UVs, or other attributes".into());
        }
        let constructive=e.value(h)?.list("modifiers").any(|modifier|modifier.int("modifier.mode")&1!=0 && matches!(modifier.ty(),
            "SubsurfModifierData"|"MultiresModifierData"|"ArrayModifierData"|"MirrorModifierData"|"SolidifyModifierData"|
            "BooleanModifierData"|"BevelModifierData"|"WeldModifierData"|"RemeshModifierData"|"SkinModifierData"|"DecimateModifierData"|
            "TriangulateModifierData"|"ScrewModifierData"|"EdgeSplitModifierData"|"WireframeModifierData"));
        if constructive {
            match t.member_value("event").and_then(|e|e.get("modal_action")).and_then(Value::as_str) {
                Some("CONFIRM")=>{},Some("CANCEL")=>return Ok("CANCELLED"),_=>return Ok("INTERFACE"),
            }
        }
    }
    e.sculpt_set_dynamic_topology(h,enable)?;
    Ok("FINISHED")
}

pub(super) fn flood(e:&mut NativeEngine,_:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    if !visible(e,h){return Ok("CANCELLED");}
    let geometry=e.mesh_read_columns(h)?;
    if geometry.face_offsets.len()<2{return Ok("CANCELLED");}
    let (lo,hi)=geometry.positions.iter().copied().map(Vec3::from).fold((Vec3::splat(f32::MAX),Vec3::splat(-f32::MAX)),
        |(a,b),p|(a.min(p),b.max(p)));
    let max_edge=1./(settings(e,t)?.map_or(3.,|s|s.float("constant_detail"))*scale(e,h)?);
    if !max_edge.is_finite(){return Ok("CANCELLED");}
    e.sculpt_dynamic_flood(h,ba_sculpt::DyntopoDab{
        center:((lo+hi)*0.5).to_array(),view:[0.,0.,1.],radius:(hi-lo).max_element(),max_edge,
        projected:false,front_only:false,subdivide:true,collapse:true,
    })?;
    Ok("FINISHED")
}

pub(super) fn sample(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let mouse=if t.invoked(){
        if t.member_value("event").and_then(|e|e.get("modal_action")).and_then(Value::as_str)==Some("CANCEL"){
            return Ok("CANCELLED");
        }
        let Some(&point)=filters::event_points(t)?.last()else{return Ok("RUNNING_MODAL");};
        Some(point)
    }else{None};
    let no_sample=if mouse.is_some(){"FINISHED"}else{"CANCELLED"};
    let h=object(e,t)?;
    if !visible(e,h){return Ok(no_sample);}
    let voxel=choice(k,"mode","DYNTOPO",&["DYNTOPO","VOXEL"])?=="VOXEL";
    if voxel==dynamic(e,h) || e.sculpt_uses_multires(h)? {return Ok(no_sample);}
    let Ok(view)=gesture::View::from_context(e,t,h)else{return Ok(no_sample);};
    let point=if let Some(point)=mouse {point}else {
        let mut location=[0.;2];
        if let Some(value)=k.get("location") {
            let coordinates=value.as_array().filter(|a|a.len()==2).ok_or_else(||ShimError::rna_type("location expects two integers"))?;
            for (axis,coordinate) in coordinates.iter().enumerate() {
                location[axis]=coordinate.as_i64().ok_or_else(||ShimError::rna_type("location expects two integers"))?.clamp(0,32767) as f32;
            }
        }
        let Some(region)=t.region.and_then(|h|e.value(h).ok())else{return Ok("CANCELLED");};
        Vec2::from(location)-Vec2::new(region.int("winrct.xmin") as f32,region.int("winrct.ymin") as f32)
    };
    if point.cmplt(Vec2::ZERO).any() || point.cmpge(view.size).any(){return Ok(no_sample);}
    if let Some((a,b))=view.ray(point) && let Some(edge)=e.sculpt_sample_edge(h,a,b,!voxel,|p|!view.clips(p))? {
        if voxel{e.sculpt_set_voxel_size(h,edge)?;}
        else if edge>0. {
            let value=1./(edge*scale(e,h)?);
            if value.is_finite(){e.sculpt_set_detail(t.scene(e)?,"constant_detail",value)?;}
        }
        return Ok("FINISHED");
    }
    Ok(if voxel && !t.invoked(){"CANCELLED"}else{"FINISHED"})
}

pub(super) fn edit_detail(e:&mut NativeEngine,_:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    if !t.invoked(){return Ok("PASS_THROUGH");}
    let h=object(e,t)?;
    let Some(s)=settings(e,t)? else{return Ok("CANCELLED");};
    let flags=s.int("flags");
    let (field,min,max,direction)=if flags&CONSTANT_DETAIL!=0{("constant_detail",1.,500.,1.)}
        else if flags&BRUSH_DETAIL!=0{("detail_percent",0.5,100.,-1.)}
        else{("detail_size",0.5,40.,-1.)};
    let initial=s.float(field);
    let Ok(view)=gesture::View::from_context(e,t,h)else{return Ok("CANCELLED");};
    let points=filters::event_points(t)?;
    let Some(&start)=points.first()else{return Ok("RUNNING_MODAL");};
    let mut current=initial;
    let mut precision=None;
    let event=t.member_value("event");
    let steps=event.and_then(|p|p.get("path")).and_then(Value::as_array);
    let pixels=if let Some(b)=brush::brush(e,t)? {
        let b=e.value(b)?;
        if b.int("unified_paint_flags")&1!=0{s.float("paint.unified_paint_settings.size")}else{b.float("size")}
    }else{0.};
    let scale=scale(e,h)?;
    for (i,point) in points.into_iter().enumerate(){
        let row=steps.and_then(|p|p.get(i)).or(event);
        match row.and_then(|r|r.get("modal_action")).and_then(Value::as_str){
            Some("CANCEL")=>return Ok("FINISHED"),Some("CONFIRM")=>break,_=>{},
        }
        let modifier=|name|row.and_then(|r|r.get(name)).and_then(Value::as_bool).unwrap_or(false);
        if modifier("ctrl") {
            if let Some((a,b))=view.ray(point) && let Some(edge)=e.sculpt_sample_edge(h,a,b,false,|p|!view.clips(p))? && edge>0. {
                let resolution=0.7/(edge*scale);
                if direction>0.{current=resolution;}
                else if pixels>0. && let Some(hit)=e.sculpt_topology_hit(h,a,b,|p|!view.clips(p),|_|None)? {
                    let radius=view.radius(hit,pixels);
                    if radius>0. {
                        current=if flags&BRUSH_DETAIL!=0 {100./(resolution*radius*scale)}
                            else{pixels/radius*0.4/(resolution*scale)};
                    }
                }
                current=current.clamp(min,max);
            }
            continue;
        }
        if modifier("shift") {
            let (x,value)=*precision.get_or_insert((point.x,current));
            current=value+(point.x-x)*0.004*direction;
        }else{
            precision=None;
            current=initial+(point.x-start.x)*0.08*direction;
        }
        current=current.clamp(min,max);
    }
    if current!=initial{e.sculpt_set_detail(t.scene(e)?,field,current)?;}
    Ok("FINISHED")
}

pub(super) fn edit_face_set(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    if dynamic(e,h) || !visible(e,h){return Ok("CANCELLED");}
    let mode=choice(k,"mode","GROW",&["GROW","SHRINK","DELETE_GEOMETRY","FAIR_POSITIONS","FAIR_TANGENCY"])?;
    if e.sculpt_uses_multires(h)? && !matches!(mode,"GROW"|"SHRINK"){return Ok("CANCELLED");}
    let sets = match mesh::face_sets(e, h)? {
        Some(sets) if !sets.is_empty() => sets,
        _ if matches!(mode, "GROW" | "SHRINK" | "DELETE_GEOMETRY") => return Ok("CANCELLED"),
        _ => {
            // Blender treats every face of a mesh without sets as set 0.
            let faces = e.foreach_get_ints(h, "polygons", "hide", 1)?.len();
            if faces == 0 { return Ok("CANCELLED"); }
            vec![0; faces]
        }
    };
    let all=operator_bool(k,"modify_hidden",false)?;
    let active=if t.invoked(){
        let Some(set)=picked_face_set(e,t,h,&sets)?else{return Ok("CANCELLED");};
        set
    }else{operator_int(k,"active_face_set",1)?.max(0)};
    match mode {
        "GROW"|"SHRINK"=>e.sculpt_edit_face_sets(h, &sets, active, mode == "GROW", all)?,
        "DELETE_GEOMETRY"=>{
            let hidden=e.foreach_get_ints(h,"polygons","hide",1)?;
            let mut visible=sets.iter().enumerate().filter_map(|(f,&set)|(all||hidden[f]==0).then_some(set));
            let Some(first)=visible.next()else{return Ok("CANCELLED");};
            if first==0 || visible.all(|set|set==first){return Ok("CANCELLED");}
            let keep:Vec<_>=sets.iter().enumerate().filter_map(|(f,&set)|(set!=active||(!all&&hidden[f]!=0)).then_some(f)).collect();
            let retained=e.bmesh_read(h)?.keep_sculpt_faces(&keep);
            save_bmesh(e,h,retained)?;
        }
        _=>{
            let lock=(settings(e,t)?.map_or(0,|s|s.int("flags"))>>3) as usize&7;
            let strength=number(k,"strength",1.,0.,1.)?;
            e.sculpt_apply_positions(h,|surface|surface.fair_face_set(&sets,active,mode=="FAIR_TANGENCY",strength,lock))?;
        }
    }
    Ok("FINISHED")
}

fn picked_face_set(e:&mut NativeEngine,t:&Targets,h:Handle,sets:&[i32])->Rna<Option<i32>> {
    let Some(&mouse)=filters::event_points(t)?.first()else{return Ok(None);};
    let Ok(view)=gesture::View::from_context(e,t,h)else{return Ok(None);};
    let Some((a,b))=view.ray(mouse)else{return Ok(None);};
    let Some((_,face))=e.sculpt_surface_elements(h,a,b,|p|!view.clips(p))? else{return Ok(None);};
    Ok(e.sculpt_surface_face_sets(h,sets.to_vec())?.get(face).copied())
}

pub(super) fn save_bmesh(e:&mut NativeEngine,h:Handle,b:ba_core::bmesh::Mesh)->Rna<()> {
    let selection=ba_core::bmesh::EditSelection::from_mesh(&b);
    e.mesh_write_edit_geometry(h,b,&selection,false)?;
    e.sculpt_rebuild_index(h)
}

pub(super) fn extract_poll(e:&NativeEngine,t:&Targets,op:&str)->bool {
    sculpt(e,t,op) && object(e,t).is_ok_and(|h|!dynamic(e,h) &&
        e.value(h).is_ok_and(|v|v.ptr("id.lib")==0 || v.ptr("id.override_library")!=0))
}

pub(super) fn extract_set(e:&mut NativeEngine,_:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    if !t.invoked(){return Ok("PASS_THROUGH");}
    let h=object(e,t)?;
    let Some(sets)=mesh::face_sets(e,h)?else{return Ok("CANCELLED");};
    let Some(set)=picked_face_set(e,t,h,&sets)? else{return Ok("CANCELLED");};
    if set==0{return Ok("CANCELLED");}
    let ids=sets.iter().enumerate().filter_map(|(f,&id)|(id==set).then_some(f)).collect::<Vec<_>>();
    extract(e,t,h,ids,0,false,true,true)
}

fn mask_faces(e:&NativeEngine,h:Handle,threshold:f32)->Rna<Option<Vec<bool>>> {
    use ba_core::dom::MeshAttributeDomain;
    let Some(mask)=e.mesh_paint_float_column(h,".sculpt_mask",MeshAttributeDomain::Point)?else{return Ok(None);};
    let geometry=e.mesh_read_columns(h)?;
    let hidden=e.foreach_get_ints(h,"polygons","hide",1)?;
    Ok(Some(geometry.face_offsets.windows(2).enumerate().map(|(f,p)|hidden[f]==0 &&
        geometry.corner_verts[p[0] as usize..p[1] as usize].iter().all(|&v|mask[v as usize]>=threshold)).collect()))
}

pub(super) fn extract_mask(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    if t.invoked(){
        match t.member_value("event").and_then(|ev|ev.get("modal_action")).and_then(Value::as_str){
            Some("CONFIRM")=>{},Some("CANCEL")=>return Ok("CANCELLED"),_=>return Ok("INTERFACE"),
        }
    }
    let h=object(e,t)?;
    let Some(masked)=mask_faces(e,h,number(k,"mask_threshold",0.5,0.,1.)?)?else{return Ok("CANCELLED");};
    extract(e,t,h,masked.iter().enumerate().filter_map(|(f,&b)|b.then_some(f)).collect(),
        operator_int(k,"smooth_iterations",4)?.max(0) as usize,
        operator_bool(k,"add_boundary_loop",true)?,operator_bool(k,"apply_shrinkwrap",true)?,operator_bool(k,"add_solidify",true)?)
}

fn spawn_mesh(e:&mut NativeEngine,t:&Targets,source:Handle,b:ba_core::bmesh::Mesh)->Rna<Handle> {
    let ob=e.value(source)?;
    let location=ob.floats::<3>("loc");
    let rotation=ob.floats::<3>("rot");
    let target=e.create(Kind::Mesh,"Mesh")?;
    let obj=e.create_object("Mesh",Some(target))?;
    e.set_json(obj,"location",serde_json::json!(location))?;
    e.set_json(obj,"rotation_euler",serde_json::json!(rotation))?;
    e.copy_material_slots(source,obj)?;
    save_bmesh(e,obj,b)?;
    for h in e.selected_objects()? {
        if h!=obj{e.set_object_selected(h,false)?;}
    }
    e.set_object_selected(obj,true)?;
    let layer=t.member("view_layer").map_or_else(||e.view_layer(),Ok)?;
    e.set_view_layer_active_object(layer,Some(obj))?;
    Ok(obj)
}

fn extract(e:&mut NativeEngine,t:&Targets,h:Handle,keep:Vec<usize>,smooth:usize,boundary:bool,project:bool,solid:bool)->Status {
    let mut b=e.bmesh_read(h)?.keep_sculpt_faces(&keep);
    let ob=e.value(h)?;
    let scale=Vec3::from(ob.floats::<3>("size"));
    let location=Vec3::from(ob.floats::<3>("loc"));
    let [x,y,z]=ob.floats::<3>("rot");
    for p in &mut b.positions{*p*=scale;}
    if boundary{b.sculpt_boundary_loop(smooth);}
    if project && !b.positions.is_empty() {
        let source=super::super::mesh_edit::object_world_dmat4(e,h)?.as_mat4();
        let output=glam::Mat4::from_rotation_translation(glam::Quat::from_euler(glam::EulerRot::ZYX,z,y,x),location);
        let to_source=source.inverse()*output;
        let to_output=to_source.inverse();
        for p in &mut b.positions{
            let q=to_source.transform_point3(*p);
            let (hit,point,_,_)=e.object_closest_point(h,q.to_array(),f32::MAX)?;
            if hit{*p=to_output.transform_point3(Vec3::from(point));}
        }
    }
    b.attrs.point_attrs.retain(|a|!matches!(a.name.as_str(),".sculpt_mask"|".select_vert"));
    b.attrs.edge_attrs.retain(|a|a.name!=".select_edge");
    b.attrs.face_attrs.retain(|a|!matches!(a.name.as_str(),".sculpt_face_set"|".select_poly"));
    b.attrs.shape_keys.clear();
    e.transaction(|e|{
        e.toggle_authored_object_mode(h,2,false)?;
        if !b.positions.is_empty() {
            let obj=spawn_mesh(e,t,h,b)?;
            if solid{e.create_modifier(obj,"SOLIDIFY","geometry_extract_solidify")?;}
        }
        Ok(())
    })?;
    Ok("FINISHED")
}

pub(super) fn slice_mask(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    let Some(masked)=mask_faces(e,h,number(k,"mask_threshold",0.5,0.,1.)?)?else{return Ok("CANCELLED");};
    let create=operator_bool(k,"new_object",true)?;
    let fill=operator_bool(k,"fill_holes",true)?;
    let keep=|inside|masked.iter().enumerate().filter_map(|(f,&marked)|(marked==inside).then_some(f)).collect::<Vec<_>>();
    let b=e.bmesh_read(h)?;
    let mut sliced=create.then(||b.clone().keep_sculpt_faces(&keep(true)));
    let mut original=b.keep_sculpt_faces(&keep(false));
    if fill {
        original.fill_sculpt_slice()?;
        if let Some(b)=&mut sliced {b.fill_sculpt_slice()?;}
    }
    e.transaction(|e|{
        if let Some(mut b)=sliced {
            b.attrs.shape_keys.clear();
            b.attrs.point_attrs.retain(|a|a.name!=".sculpt_mask");
            spawn_mesh(e,t,h,b)?;
        }
        if e.value(h)?.int("mode")==2 && let Some(a)=original.attrs.face_attrs.iter_mut().find(|a|a.name==".sculpt_face_set"){
            use ba_core::bmesh::attrs::AttrElem;
            let next=1+a.values.iter().filter_map(|v|if let AttrElem::Int(i)=v{Some(*i)}else{None}).max().unwrap_or(0);
            for v in &mut a.values{if *v==AttrElem::Int(0){*v=AttrElem::Int(next);}}
        }
        save_bmesh(e,h,original)
    })?;
    Ok("FINISHED")
}

pub(super) fn symmetrize(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    if !visible(e,h){return Ok("CANCELLED");}
    let direction=settings(e,t)?.map_or(0,|s|s.int("symmetrize_direction")).clamp(0,5) as usize;
    let directions=["NEGATIVE_X","NEGATIVE_Y","NEGATIVE_Z","POSITIVE_X","POSITIVE_Y","POSITIVE_Z"];
    e.sculpt_symmetrize(h,directions[direction],number(k,"merge_tolerance",0.0005,0.,f32::MAX.into())?)?;
    Ok("FINISHED")
}
