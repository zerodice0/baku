use super::data_blocks::operator_bool;
use super::mesh_edit::object_world_dmat4;
use super::*;
use glam::{DMat4, DVec3, Mat4, Vec3};
use super::screen_view::snap::{edit_center,edit_snap,pose_heads,pose_snap,set_location,AutoKey};

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
const VIEW_3D: i64 = 1;

pub(super) const OPS: &[Op] = &[
    Op { id: "clip.change_frame", keys: &["frame"], poll: clip_editor, run: clip_change_frame },
    Op { id: "screen.frame_jump", keys: &["end"], poll: has_scene, run: frame_jump },
    Op { id: "screen.frame_offset", keys: &["delta"], poll: has_scene, run: frame_offset },
    Op { id: "view3d.snap_cursor_to_active", keys: &[], poll: view, run: snap_cursor::<0> },
    Op { id: "view3d.snap_cursor_to_center", keys: &[], poll: view, run: snap_cursor::<1> },
    Op { id: "view3d.snap_cursor_to_grid", keys: &[], poll: view, run: snap_cursor::<2> },
    Op { id: "view3d.snap_cursor_to_selected", keys: &[], poll: view, run: snap_cursor::<3> },
    Op { id: "screen.time_jump", keys: &["backward"], poll: has_scene, run: time_jump },
    Op { id: "screen.marker_jump", keys: &["next"], poll: has_scene, run: marker_jump },
    Op { id: "screen.keyframe_jump", keys: &["next"], poll: has_scene, run: keyframe_jump },
    Op { id: "view3d.object_as_camera", keys: &[], poll: active_view, run: object_as_camera },
    Op { id: "view3d.snap_selected_to_cursor", keys: &["use_offset", "use_rotation"], poll: view, run: snap_to_cursor },
    Op { id: "view3d.snap_selected_to_grid", keys: &[], poll: view, run: snap_to_grid },
];

fn has_scene(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.scene(e).is_ok() }
fn view(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.area_space(e).is_some_and(|(ty, _)| ty == VIEW_3D) }
fn active_view(e: &NativeEngine, t: &Targets, mode: &str) -> bool { view(e, t, mode) && t.active(e).is_some() }

fn clip_editor(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area_space(e).is_some_and(|(ty, _)| ty == 20)
}
fn clip_change_frame(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    jump(e, t.scene(e)?, super::data_blocks::operator_int(k, "frame", 0)?)
}

pub(super) fn jump(e: &mut NativeEngine, scene: Handle, frame: i32) -> Rna<&'static str> {
    let frame = frame.clamp(0, 1_048_574);
    if scene == e.active_scene()? { e.frame_set(frame)?; }
    else { e.set_i32(scene, "frame_current", frame)?; }
    e.timeline_marker_switch_camera(scene, frame)?;
    Ok(FINISHED)
}

fn current(e: &NativeEngine, scene: Handle) -> Rna<i32> {
    Ok(e.value(scene)?.int("r.cfra") as i32)
}

fn frame_offset(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene=t.scene(e)?;
    let delta=super::data_blocks::operator_int(k,"delta",0)?;
    jump(e,scene,current(e,scene)?.saturating_add(delta))
}

fn snap_cursor<const MODE:u8>(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene=t.scene(e)?;
    let at=match MODE {
        1=>{
            e.set_json(scene,"cursor.rotation_quaternion",json!([1.,0.,0.,0.]))?;
            e.set_json(scene,"cursor.rotation_euler",json!([0.,0.,0.]))?;
            DVec3::ZERO
        }
        2=>{
            let grid = f64::from(super::viewport::grid_spacing(e, t)?);
            let p=DVec3::from_array(e.value(scene)?.floats::<3>("cursor.location").map(f64::from));
            p.map(|n|((n/grid)+0.5).floor()*grid)
        }
        0=>{
            let Some(active)=t.active(e) else {return Ok(CANCELLED);};
            let object=e.value(active)?;
            let world=object_world_dmat4(e,active)?;
            if object.int("mode")==0 { world.w_axis.truncate() }
            else if object.int("mode")==1 && object.int("type")==1{
                let geo=e.mesh_geometry(active)?;
                let state=e.mesh_edit_selection(active)?;
                let point=|i:usize|DVec3::from_array(geo.positions[i].map(f64::from));
                let history=state.history.last().copied().or_else(||state.active_face.map(|i|[2,i]));
                let Some([domain,i])=history else{return Ok(CANCELLED);};
                let at=match domain{
                    0=>point(i),
                    1=>{let [a,b]=geo.edges[i];(point(a as usize)+point(b as usize))*0.5},
                    2=>{
                        let vertices=&geo.corner_verts[geo.face_offsets[i] as usize..geo.face_offsets[i+1] as usize];
                        vertices.iter().map(|&i|point(i as usize)).sum::<DVec3>()/vertices.len() as f64
                    }
                    _=>return Ok(CANCELLED),
                };
                world.transform_point3(at)
            }else{return Err(ShimError::unsupported("snap cursor to active component in this object mode"));}
        }
        _=>{
            let mut sum=DVec3::ZERO;
            let mut min=DVec3::splat(f64::INFINITY);
            let mut max=DVec3::splat(f64::NEG_INFINITY);
            let mut count=0;
            let mut add=|p:DVec3|{sum+=p;min=min.min(p);max=max.max(p);count+=1;};
            for object in t.selected(e)? {
                let v=e.value(object)?;
                let world=object_world_dmat4(e,object)?;
                if v.int("mode")==0 {add(world.w_axis.truncate());}
                else if v.int("mode")==1 && v.int("type")==1 {
                    let geo=e.mesh_read_geometry(object)?;
                    let state=e.mesh_edit_selection(object)?;
                    for (p,(&sel,&hidden)) in geo.positions.iter().zip(state.flags[0].iter().zip(&state.hidden[0])){
                        if sel!=0&&hidden==0{add(world.transform_point3(DVec3::from_array(p.map(f64::from))));}
                    }
                } else {return Err(ShimError::unsupported("snap cursor to selected components in this object mode"));}
            }
            if count==0{return Ok(CANCELLED);}
            let bounds=e.ptr(scene,"tool_settings")?.is_some_and(|h|e.get_json(h,"transform_pivot_point").is_ok_and(|v|v=="BOUNDING_BOX_CENTER"));
            if bounds{(min+max)*0.5}else{sum/f64::from(count)}
        }
    };
    e.set_json(scene,"cursor.location",json!(at.to_array()))?;
    Ok(FINISHED)
}

fn frame_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let (start, end) = super::animation_editor::playback_range(e, scene)?;
    jump(e, scene, if operator_bool(k, "end", false)? { end } else { start })
}

fn time_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let fps = ba_core::dom::vse::fps(e.value(scene)?).round() as i32;
    let delta = if operator_bool(k, "backward", false)? { -fps } else { fps };
    jump(e, scene, current(e, scene)?.saturating_add(delta))
}

fn nearest(dest: &mut Option<f32>, current: f32, key: f32, next: bool) {
    if (if next { key > current } else { key < current }) && dest.is_none_or(|v| if next { key < v } else { key > v }) {
        *dest = Some(key);
    }
}

fn marker_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let next = operator_bool(k, "next", true)?;
    let at = current(e, scene)? as f32;
    let mut dest = None;
    for marker in e.collection_items(scene, "timeline_markers")? {
        nearest(&mut dest, at, e.value(marker)?.int("frame") as f32, next);
    }
    dest.map_or(Ok(CANCELLED), |frame| jump(e, scene, frame as i32))
}

fn keyframe_jump(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let next = operator_bool(k, "next", true)?;
    let frame = current(e, scene)? as f32;
    let mut nearest_key = None;
    for curve in super::animation_editor::navigation_curves(e, t)? {
        let v = e.value(curve)?;
        for key in v.array("bezt").take(v.int("totvert").max(0) as usize) {
            nearest(&mut nearest_key, frame, key.floats::<9>("vec")[3], next);
        }
    }
    nearest_key.map_or(Ok(CANCELLED), |frame| jump(e, scene, (frame + 0.5).floor() as i32))
}

fn object_as_camera(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let object = t.active(e).ok_or_else(|| ShimError::missing("no active object"))?;
    e.set_ptr(t.scene(e)?, "camera", Some(object))?;
    Ok(FINISHED)
}

fn matrices(e: &NativeEngine, t: &Targets) -> Rna<Vec<(Handle, DMat4)>> {
    let objects = t.selected(e)?;
    let mut out = Vec::with_capacity(objects.len());
    for &object in &objects {
        let record = e.value(object)?;
        if record.ptr("id.lib") != 0 { continue; }
        out.push((object, object_world_dmat4(e, object)?));
    }
    Ok(out)
}

fn snapped_location(e:&NativeEngine,object:Handle,world:DMat4,at:DVec3)->Rna<Vec3> {
    // Between frame changes only the evaluated channels hold animated values; a value
    // written since the last frame change stays in the document.
    let mut loc=Vec3::from_array(e.evaluated_value(object)?.floats("loc"));
    let authored=e.value(object)?.floats::<3>("loc");
    let sampled=e.animated_values(object,"location",3)?.unwrap_or_default();
    for (i,value) in sampled.into_iter().enumerate().take(3) {
        if e.is_animated_write_held(object,"location",i as i32) {loc[i]=authored[i];}
        else if let Some(value)=value {loc[i]=value;}
    }
    let delta=(at-world.w_axis.truncate()).as_vec3();
    Ok(loc+e.object_local_translation(object,world.as_mat4(),delta)?)
}

fn active_mode(e:&NativeEngine,t:&Targets)->i64 {
    t.active(e).and_then(|h|e.value(h).ok()).map_or(0,|object|object.int("mode"))
}

/// Component snapping acts on the active object's mode even when it is not selected.
fn mode_objects(e:&NativeEngine,t:&Targets)->Rna<Vec<Handle>> {
    let mut objects=t.selected(e)?;
    if let Some(active)=t.active(e)&&!objects.contains(&active) {objects.push(active);}
    Ok(objects)
}

fn selection_center(e:&NativeEngine,scene:Handle,objects:&[Handle])->Rna<Option<DVec3>> {
    let mut seen=std::collections::HashSet::new();
    let mut sum=DVec3::ZERO;
    let mut lo=DVec3::splat(f64::INFINITY);
    let mut hi=DVec3::splat(f64::NEG_INFINITY);
    let mut count=0;
    let mut include=|p:DVec3| {sum+=p;lo=lo.min(p);hi=hi.max(p);count+=1;};
    for &object in objects {
        for (_,head) in pose_heads(e,object)? {include(head.as_dvec3());}
        let raw=e.value(object)?;
        if raw.int("mode")&1==0||!seen.insert(raw.ptr("data")) {continue;}
        let matrix=object_world_dmat4(e,object)?;
        if raw.int("type")==1 {
            let mesh=e.mesh_edit_source_columns(object)?;
            let selected=e.mesh_edit_selection(object)?;
            for (i,p) in mesh.positions.iter().enumerate() {
                if selected.flags[0][i]!=0&&selected.hidden[0][i]==0 {
                    include(matrix.transform_point3(Vec3::from_array(*p).as_dvec3()));
                }
            }
        }else{
            for geometry in e.transform_geometry(object,scene)? {
                let matrix=matrix*geometry.local_to_object;
                for p in geometry.points.iter().filter(|p|p.selected&&!p.hidden&&p.center) {
                    include(matrix.transform_point3(Vec3::from_array(p.position).as_dvec3()));
                }
            }
        }
    }
    let bounds=e.value(scene)?.follow("toolsettings").is_some_and(|tool|tool.int("transform_pivot_point")==0);
    Ok((count>0).then(||if bounds {(lo+hi)*0.5}else{sum/f64::from(count)}))
}

fn snap_to_grid(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let scale = f64::from(super::viewport::grid_spacing(e, t)?);
    let round=|p:DVec3|p.map(|n|((n/scale)+0.5).floor()*scale);
    let scene=t.scene(e)?;
    let mode=active_mode(e,t);
    if mode&1!=0 {
        let objects=mode_objects(e,t)?;
        e.transaction(|e|edit_snap(e,scene,objects,|p|round(p.as_dvec3()).as_vec3(),reports))?;
    }else if mode&64!=0 {
        let objects=mode_objects(e,t)?;
        let autokey=AutoKey::new(e,scene)?;
        e.transaction(|e|pose_snap(e,objects,|p|round(p.as_dvec3()).as_vec3(),false,&autokey))?;
    }else{
        let autokey=AutoKey::new(e,scene)?;
        for (object,mat) in matrices(e,t)? {
            let at=round(mat.w_axis.truncate());
            let loc=snapped_location(e,object,mat,at)?;
            set_location(e,object,loc)?;
            autokey.apply(e,object,object)?;
        }
    }
    Ok(FINISHED)
}

fn snap_to_cursor(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let use_offset = operator_bool(k, "use_offset", true)?;
    let use_rotation = operator_bool(k, "use_rotation", false)?;
    let scene = t.scene(e)?;
    let cursor = e.get_json(scene, "cursor.matrix")?;
    let values: [f64; 16] = serde_json::from_value(cursor).map_err(|_| ShimError::value("invalid 3D cursor matrix"))?;
    let cursor = DMat4::from_cols_array(&values);
    let loc = cursor.w_axis.truncate();
    let mode=active_mode(e,t);
    if mode&(1|64)!=0 {
        let objects=mode_objects(e,t)?;
        let offset=if use_offset {
            let active_element=e.value(scene)?.follow("toolsettings").is_some_and(|tool|tool.int("transform_pivot_point")==4);
            let active=match t.active(e).filter(|_|active_element&&mode&1!=0) {
                Some(h)=>edit_center(e,h)?.map(|p|object_world_dmat4(e,h).map(|m|m.transform_point3(p.as_dvec3()))).transpose()?,
                None=>None,
            };
            match active {
                Some(center)=>Some((loc-center).as_vec3()),
                None=>selection_center(e,scene,&objects)?.map(|center|(loc-center).as_vec3()),
            }
        }else{None};
        if !use_offset||offset.is_some() {
            let target=|p:Vec3|offset.map_or(loc.as_vec3(),|d|p+d);
            if mode&1!=0 {
                e.transaction(|e|edit_snap(e,scene,objects,target,reports))?;
            }else{
                let autokey=AutoKey::new(e,scene)?;
                e.transaction(|e|pose_snap(e,objects,target,true,&autokey))?;
            }
        }
        return Ok(FINISHED);
    }
    let autokey=AutoKey::new(e,scene)?;
    let objects = matrices(e, t)?;
    if objects.is_empty() { return Ok(FINISHED); }
    let center = if use_offset {
        let pivot = e.ptr(scene, "tool_settings")?.map(|s| e.get_json(s, "transform_pivot_point")).transpose()?.unwrap_or(json!("MEDIAN_POINT"));
        match pivot.as_str() {
            Some("ACTIVE_ELEMENT") => objects.iter().find(|(h, _)| Some(*h) == t.active(e)).map_or(objects[0].1.w_axis.truncate(), |(_, m)| m.w_axis.truncate()),
            Some("BOUNDING_BOX_CENTER") => {
                let (lo, hi) = objects.iter().fold((DVec3::splat(f64::INFINITY), DVec3::splat(f64::NEG_INFINITY)), |(lo, hi), (_, m)| {
                    let p = m.w_axis.truncate(); (lo.min(p), hi.max(p))
                });
                (lo + hi) * 0.5
            }
            _ => objects.iter().map(|(_, m)| m.w_axis.truncate()).sum::<DVec3>() / objects.len() as f64,
        }
    } else { loc };
    let delta = loc - center;
    let rotation = use_rotation.then(|| cursor.to_scale_rotation_translation().1);
    let selected:std::collections::HashSet<_>=objects.iter().map(|(h,_)|h.old()).collect();
    for (object, mat) in objects {
        if use_offset {
            let mut parent=e.value(object)?.follow("parent");
            let mut ancestor_moves=false;
            while let Some(p)=parent {
                if selected.contains(&p.old()) {ancestor_moves=true;break;}
                parent=p.follow("parent");
            }
            if ancestor_moves {continue;}
        }
        let at=if use_offset {
            loc+rotation.map_or(mat.w_axis.truncate()+delta-loc,|r|r*(mat.w_axis.truncate()+delta-loc))
        }else{loc};
        let local=snapped_location(e,object,mat,at)?;
        if let Some(rot)=rotation {
            let raw=e.value(object)?;
            let scale=raw.field("scale").map_or_else(||raw.floats::<3>("size"),|value|value.floats::<3>(""));
            let old_location=raw.floats::<3>("loc");
            let locks=raw.int("protectflag");
            let (path,bits)=match raw.int("rotmode") {
                0=>("rotation_quaternion", [1<<9,8,16,32].as_slice()),
                -1=>("rotation_axis_angle", [1<<9,8,16,32].as_slice()),
                _=>("rotation_euler", [8,16,32].as_slice()),
            };
            let before=e.get_json(object,path)?;
            let target=Mat4::from_scale_rotation_translation(mat.to_scale_rotation_translation().0.as_vec3(),rot.as_quat(),at.as_vec3());
            e.set_json(object,"matrix_world",json!(target.to_cols_array()))?;
            if locks&56!=0||locks&(1<<9)!=0 {
                let mut after=e.get_json(object,path)?;
                if let (Some(after),Some(before))=(after.as_array_mut(),before.as_array()) {
                    for (i,&bit) in bits.iter().enumerate() {
                        if locks&bit!=0 {after[i]=before[i].clone();}
                    }
                }
                e.set_json(object,path,after)?;
            }
            e.set_vec(object,"scale",&scale)?;
            e.set_vec(object,"location",&old_location)?;
        }
        set_location(e,object,local)?;
        autokey.apply(e,object,object)?;
    }
    Ok(FINISHED)
}
