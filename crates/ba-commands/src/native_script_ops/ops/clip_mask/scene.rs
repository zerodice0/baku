use super::*;
use ba_core::blend_bridge::motion_tracking;
use ba_track::{Intrinsics,Observation,Reconstruction,Refine,SolveOptions};
use glam::{Mat3,Mat4,Vec3};

pub(super) fn lens(e:&NativeEngine,c:Handle)->Rna<Intrinsics>{
    motion_tracking::lens(e.value(c)?).ok_or_else(||ShimError::missing("tracking camera"))
}
fn solve_stamp(e:&NativeEngine,c:Handle,o:Handle)->Rna<Vec<u64>>{
    let clip=e.value(c)?;
    let object=e.value(o)?;
    let mut stamp=vec![object.int("keyframe1") as u64,object.int("keyframe2") as u64,
        clip.int("tracking.settings.motion_flag") as u64,clip.int("tracking.settings.reconstruction_flag") as u64,
        clip.int("tracking.settings.refine_camera_intrinsics") as u64];
    let lens=lens(e,c)?;
    stamp.extend([lens.focal,lens.aspect].into_iter().chain(lens.principal).chain(lens.radial).chain(lens.tangential).map(f64::to_bits));
    stamp.extend(lens.image_size.map(|n| n as u64));
    stamp.push(clip.int("tracking.camera.distortion_model") as u64);
    for track in object.list("tracks"){
        stamp.extend([track.old(),track.ptr("markers"),track.int("markersnr") as u64,u64::from(track.float("weight").to_bits())]);
        stamp.extend(track.floats::<2>("offset").map(|n|u64::from(n.to_bits())));
    }
    Ok(stamp)
}
pub(super) fn solve(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    const ID:&str="clip.solve_camera";
    if let Some(status)=job_event(run,t,ID,warnings){return Ok(status);}
    if run.engine.session_job_running(ID)||run.cancelled(){return Ok(CANCELLED);}
    let e=&mut *run.engine;
    let c=clip(e,t)?;let o=active(e,c)?;let settings=e.value(c)?;
    let object=e.value(o)?;let is_camera=object.int("flag")&1!=0;
    let camera=lens(e,c)?;
    if camera.focal<=0.||camera.image_size.contains(&0){warnings.push("Camera reconstruction requires a valid focal length and clip size".into());return Ok(CANCELLED);}
    let tripod=settings.int("tracking.settings.motion_flag")&1!=0;
    let auto=settings.int("tracking.settings.reconstruction_flag")&2!=0;
    let refine=if is_camera{settings.int("tracking.settings.refine_camera_intrinsics")}else{0};
    let keyframes=(!tripod).then(||[object.int("keyframe1") as i32,object.int("keyframe2") as i32]);
    let (radial,tangent)=motion_tracking::coefficients(camera.distortion);
    let opts=SolveOptions{keyframes,select_keyframes:auto,tripod,refine:Refine{focal:refine&1!=0,principal:refine&2!=0,
        radial:std::array::from_fn(|i|refine&4!=0&&i<radial.len()),
        tangential:std::array::from_fn(|i|refine&8!=0&&i<tangent.len())},..Default::default()};
    let mut observations=Vec::new();
    let num=object.list("tracks").count();
    let [w,h]=view::clip_size(e,c)?.map(f64::from);
    let extent=[w,h/f64::from(settings.float("tracking.camera.pixel_aspect")).max(1e-6)];
    let mut common=0;
    for (track,v) in object.list("tracks").enumerate(){
        let pos=v.floats::<2>("offset");let weight=f64::from(v.float("weight"));
        let mut keyed=[false;2];
        for p in v.array("markers").map(Marker::read).filter(|m|m.flags&1==0){
            if let Some(fr)=keyframes{for i in 0..2{keyed[i]|=p.frame==fr[i];}}
            observations.push(Observation{frame:p.frame,track,weight,pixel:std::array::from_fn(|i|f64::from(p.position[i]+pos[i])*extent[i])});
        }
        common+=usize::from(keyed==[true;2]);
    }
    if !auto && keyframes.is_some() && common<8{
        warnings.push("At least 8 common tracks on both keyframes are needed for reconstruction".into());return Ok(CANCELLED);
    }
    if observations.is_empty(){return Ok(CANCELLED);}
    if t.invoked(){
        let stamp=solve_stamp(e,c,o)?;
        let started=start_job(e,ID,move |progress|{
            let result=ba_track::solve_with_progress(&observations,camera,&opts,progress)
                .ok_or_else(||ShimError::invalid("camera motion could not be reconstructed from the enabled markers"))?;
            Ok(Box::new(move |engine|{
                if solve_stamp(engine,c,o)?!=stamp{return Err(ShimError::invalid("tracking input changed during camera solve"));}
                publish_solution(engine,c,o,is_camera,num,result)
            }))
        })?;
        return Ok(if started{"RUNNING_MODAL"}else{CANCELLED});
    }
    let Some(result)=ba_track::solve_with_progress(&observations,camera,&opts,|_|!run.cancelled()) else{
        if !run.cancelled(){warnings.push("Camera motion could not be reconstructed from the enabled markers".into());}
        return Ok(CANCELLED);
    };
    publish_solution(run.engine,c,o,is_camera,num,result)?;
    Ok(FINISHED)
}
fn publish_solution(e:&mut NativeEngine,c:Handle,o:Handle,is_camera:bool,num:usize,result:Reconstruction)->Rna<()> {
    let base=result.poses[0].1;
    // Relative camera-to-world poses. Image +Y is already up; reverse the optical Z axis.
    let basis=glam::DMat3::from_diagonal(glam::DVec3::new(1.,1.,-1.));
    let cameras=result.poses.iter().zip(&result.frame_errors).map(|(&(f,p),&err)|{
        let r=basis*glam::DMat3::from_quat(base.rotation*p.rotation.conjugate())*basis;
        let t=basis*base.transform(p.center());
        (f,err as f32,glam::DMat4::from_cols(r.x_axis.extend(0.),r.y_axis.extend(0.),r.z_axis.extend(0.),t.extend(1.)).as_mat4().to_cols_array())
    }).collect::<Vec<_>>();
    let points=(0..num).map(|i|{
        let p=result.points.get(i).copied().flatten().map(|p|(basis*base.transform(glam::DVec3::from_array(p))).as_vec3().to_array());
        (p,result.track_errors.get(i).copied().unwrap_or(0.) as f32)
    }).collect::<Vec<_>>();
    let camera=result.intrinsics;
    let (radial,tangent)=motion_tracking::coefficients(camera.distortion);
    let coeff=radial.iter().zip(camera.radial).chain(tangent.iter().zip(camera.tangential)).map(|(&k,v)|(k,v as f32)).collect::<Vec<_>>();
    let principal=std::array::from_fn(|i|(2.*camera.principal[i]/camera.image_size[i] as f64-1.) as f32);
    e.tracking_publish_solution(c,o,&cameras,&points,result.error as f32,is_camera.then_some((camera.focal as f32,principal,coeff.as_slice())),result.keyframes)
}
pub(super) fn clear_solution(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;e.tracking_clear_solution(c,active(e,c)?)?;Ok(FINISHED)
}
fn camera(e:&NativeEngine,t:&Targets,c:Handle)->Rna<Option<Handle>>{
    let s=t.scene(e)?;let v=e.value(s)?;
    let clip=v.ptr("clip");
    for h in e.collection_items(s,"objects")?{
        let ob=e.value(h)?;if ob.int("type")!=11{continue;}
        if ob.list("constraints").any(|v|v.int("type")==27&&v.follow("data").is_some_and(|d|if d.int("flag")&1!=0{clip==c.old()}else{d.ptr("clip")==c.old()})){return Ok(Some(h));}
    }
    e.ptr(s,"camera")
}
fn destination(e:&NativeEngine,t:&Targets,c:Handle,o:Handle)->Rna<Option<Handle>>{
    let h=if e.value(o)?.int("flag")&1!=0{camera(e,t,c)?}else{t.active(e)};
    h.map(|h|Ok(e.ptr(h,"parent")?.unwrap_or(h))).transpose()
}
pub(super) fn orientation_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{
    loaded(e,t,m)&&clip(e,t).and_then(|c|destination(e,t,c,active(e,c)?)).is_ok_and(|v|v.is_some())
}
pub(super) fn active_track_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{
    tracking(e,t,m)&&clip(e,t).and_then(|c|e.ptr(active(e,c)?,"tracks.active")).is_ok_and(|v|v.is_some())
}
pub(super) fn object_solution(e:&NativeEngine,t:&Targets,m:&str)->bool{
    loaded(e,t,m)&&clip(e,t).and_then(|c|e.value(active(e,c)?)).is_ok_and(|v|v.int("flag")&1==0)
}
pub(super) fn camera_solution(e:&NativeEngine,t:&Targets,m:&str)->bool{loaded(e,t,m)&&!object_solution(e,t,m)}
fn bundle_tracks(e:&NativeEngine,t:&Targets,c:Handle)->Rna<Vec<Handle>>{
    Ok(markers::selected(e,t,c)?.into_iter().filter(|&h|e.value(h).is_ok_and(|v|v.int("flag")&2!=0)).collect())
}
fn cam_orientation(e:&NativeEngine,t:&Targets,c:Handle)->Rna<Mat4>{
    if let Some(h)=camera(e,t,c)?{return Ok(Mat4::from_cols_array(&e.object_world_matrix(h)?));}
    Ok(Mat4::IDENTITY)
}
fn object_solver_transform(e:&NativeEngine,t:&Targets,h:Handle)->Rna<Mat4>{
    let mut mat=None;
    for con in e.constraints(h)?{
        let v=e.value(con)?;
        if v.int("type")!=28{continue;}
        let Some(d)=v.follow("data")else{continue;};
        let base=match mat{Some(m)=>m,None=>{
            if let Some(camera)=e.ptr(con,"camera")?.or(e.ptr(t.scene(e)?,"camera")?){
                Mat4::from_cols_array(&e.object_world_matrix(camera)?)
            }else{Mat4::IDENTITY}
        }};
        mat=Some(base*Mat4::from_cols_array(&d.floats("invmat")));
    }
    Ok(mat.map_or(Mat4::IDENTITY,|m|m.inverse()))
}
fn mat_json(m:Mat4)->Value{json!(m.transpose().to_cols_array_2d())}

pub(super) fn has_scene(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.scene(e).is_ok()
}

pub(super) fn constraint_to_fcurve(
    e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>,
) -> Rna<&'static str> {
    let scene = t.scene(e)?;
    let frame = e.value(scene)?.int("r.cfra") as i32;
    let subframe = e.value(scene)?.float("r.subframe");
    let set_frame = |e: &mut NativeEngine, f, sub| {
        if scene == e.active_scene()? { e.frame_set_subframe(f, sub) }
        else { e.set_i32(scene, "frame_current", f) }
    };
    for ob in t.selected(e)? {
        let constraints = e.collection_items(ob, "constraints")?;
        let Some(con) = constraints.into_iter().rev()
            .find(|&h| e.value(h).is_ok_and(|r| matches!(r.int("type"), 26..=28)))
        else {
            return Err(ShimError::value("Motion Tracking constraint to be converted not found"));
        };
        let raw = e.value(con)?;
        let ty = raw.int("type");
        let Some(data) = raw.follow("data") else { continue; };
        let clip = if data.int("flag") & 1 != 0 { e.value(scene)?.follow("clip") } else { data.follow("clip") };
        let Some(clip) = clip else {
            return Err(ShimError::value("Movie clip to use tracking data from isn't set"));
        };
        if ty == 26 && data.int("flag") & 2 != 0 {
            let world = e.object_world_matrix(ob)?;
            e.remove_constraint(ob, con)?;
            e.set_json(ob, "matrix_world", mat_json(Mat4::from_cols_array(&world)))?;
            continue;
        }
        let name = if ty == 27 { "" } else { data.string("object") };
        let Some(object) = clip.list("tracking.objects").find(|o| {
            if name.is_empty() { o.int("flag") & 1 != 0 } else { o.string("name") == name }
        }) else {
            return Err(ShimError::value("Motion Tracking object not found"));
        };
        let mut range: Option<(i32, i32)> = None;
        for marker in object.list("tracks").flat_map(|r| r.array("markers")) {
            let f = marker.int("framenr") as i32;
            range = Some(range.map_or((f, f), |(a,b)| (a.min(f), b.max(f))));
        }
        let Some((a,b)) = range else { continue; };
        let mut worlds = Vec::new();
        for f in a..=b {
            set_frame(e, f, 0.)?;
            worlds.push(e.object_world_matrix(ob)?);
        }
        let rotation = if e.value(ob)?.int("rotmode") == 0 { "rotation_quaternion" } else { "rotation_euler" };
        for (f, world) in (a..=b).zip(worlds) {
            set_frame(e, f, 0.)?;
            e.set_json(ob, "matrix_world", mat_json(Mat4::from_cols_array(&world)))?;
            e.keyframe_insert(ob, "location", -1, None)?;
            e.keyframe_insert(ob, rotation, -1, None)?;
        }
        e.remove_constraint(ob, con)?;
        set_frame(e, frame, subframe)?;
    }
    Ok(FINISHED)
}
pub(super) fn orient<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;let is_camera=e.value(o)?.int("flag")&1!=0;
    let Some(h)=destination(e,t,c,o)?else{return Ok(CANCELLED);};
    let tracks=bundle_tracks(e,t,c)?;
    let expected=match MODE{0=>1,1=>3,_=>1};
    if tracks.len()<expected||MODE!=0&&tracks.len()!=expected{
        return if MODE==0{Ok(CANCELLED)}else{Err(ShimError::value(if MODE==1{
            "Three tracks with bundles are needed to orient the floor"
        }else{"Single track with bundle should be selected to define axis"}))};
    }
    let cam=cam_orientation(e,t,c)?;let inv=if is_camera{Mat4::IDENTITY}else{object_solver_transform(e,t,h)?};
    let points=tracks.iter().map(|&t|e.value(t).map(|v|(inv*cam).transform_point3(Vec3::from_array(v.floats("bundle_pos"))))).collect::<ba_core::dom::Result<Vec<_>>>()?;
    let v=e.value(h)?;let loc=Vec3::from_array(v.floats("loc"));
    if MODE==0{
        let _=operator_bool(k,"use_median",false)?;
        let mean=points.iter().copied().sum::<Vec3>()/points.len() as f32;
        e.set_json(h,"location",json!((if is_camera{loc-mean}else{mean}).to_array()))?;
    }else{
        let old=Mat4::from_cols_array(&e.object_world_matrix(h)?);
        let rot=if MODE==1{
            let wall=en(k,"plane",&["FLOOR","WALL"])?==1;
            let (a,b)=(points[1]-points[0],points[2]-points[0]);
            let Some(mut n)=a.cross(b).try_normalize()else{return Ok(CANCELLED);};
            if n.z<0.{n=-n;}
            let track=points.iter().copied().min_by(|a,b|a.length_squared().total_cmp(&b.length_squared())).unwrap();
            let x=(track-n*track.dot(n)).try_normalize().or_else(||a.try_normalize()).unwrap();
            let y=n.cross(x).normalize();
            let basis=if wall{Mat3::from_cols(x,n,-y)}else{Mat3::from_cols(x,y,n)};
            Mat4::from_mat3(basis.transpose())
        }else{
            let is_y=en(k,"axis",&["X","Y"])?==1;
            let v=if is_camera{points[0]}else{points[0]-loc};
            if v.truncate().length_squared()<1e-6{return Ok(FINISHED);}
            let angle=if is_y{std::f32::consts::FRAC_PI_2-v.y.atan2(v.x)}else{-v.y.atan2(v.x)};
            Mat4::from_rotation_z(angle)
        };
        e.set_json(h,"matrix_world",mat_json(if is_camera{rot*old}else{old*rot.inverse()}))?;
    }
    Ok(FINISHED)
}
pub(super) fn scale<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;let tracks=bundle_tracks(e,t,c)?;
    if tracks.len()!=2{return Err(ShimError::value("Two tracks with bundles should be selected to set scale"));}
    let endpoints=tracks.iter().map(|&h|e.value(h).map(|v|Vec3::from_array(v.floats("bundle_pos")))).collect::<ba_core::dom::Result<Vec<_>>>()?;
    let len=cam_orientation(e,t,c)?.transform_vector3(endpoints[0]-endpoints[1]).length();
    if len<=1e-5{return Ok(FINISHED);}
    let clip_settings=e.value(c)?;
    let dist=number(k,"distance",if t.invoked(){f64::from(clip_settings.float(if MODE==1{"tracking.settings.object_distance"}else{"tracking.settings.dist"}))}else{0.})? as f32;
    let factor=dist/len;
    match MODE{
        1=>e.tracking_editor_update(o,&[],&[("scale",&[factor])])?,
        2=>e.tracking_scale_solution(c,o,factor)?,
        _=>{
            let Some(h)=destination(e,t,c,o)?else{return Ok(CANCELLED);};
            let v=e.value(h)?;
            let (scale,location)=if e.value(o)?.int("flag")&1!=0{
                (Vec3::from_array(v.floats("scale"))*factor,Some(Vec3::from_array(v.floats("loc"))*factor))
            }else{
                let mut s=Vec3::splat(1./factor);
                for constraint in e.constraints(h)?{if e.constraint_kind(constraint)?=="OBJECT_SOLVER"{
                    if let Some(cam)=e.ptr(constraint,"camera")?.or(e.ptr(t.scene(e)?,"camera")?){s/=Vec3::from_array(e.value(cam)?.floats("scale"));}break;
                }} (s,None)
            };
            e.set_json(h,"scale",json!(scale.to_array()))?;
            if let Some(l)=location{e.set_json(h,"location",json!(l.to_array()))?;}
        }
    }
    Ok(FINISHED)
}
fn activate(e:&mut NativeEngine,t:&Targets,h:Handle)->Rna<()> {
    if let Some(col)=t.collection{
        let scene=t.scene(e)?;
        if let Some(master)=e.ptr(scene,"collection")? && col!=master{e.link_object(col,h)?;e.unlink_object(master,h)?;}
    }
    e.set_object_selected(h,true)?;
    let layer=t.member("view_layer").map_or_else(||e.view_layer(),Ok)?;
    e.set_view_layer_active_object(layer,Some(h))?;
    Ok(())
}
pub(super) fn bundles(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;
    let mut points=Vec::new();
    for v in e.value(o)?.list("tracks").filter(|v|v.int("flag")&3==3){points.push(v.floats::<3>("bundle_pos"));}
    if points.is_empty(){warnings.push("No usable tracks selected".into());return Ok(FINISHED);}
    let s=t.scene(e)?;
    let mut matrix=Mat4::IDENTITY;
    if let Some(h)=e.ptr(s,"camera")?{
        matrix=Mat4::from_cols_array(&e.object_world_matrix(h)?);
        let f=e.value(s)?.int("r.cfra")-e.value(c)?.int("start_frame")+1;
        if let Some(m)=e.tracking_reconstruction_matrix(o,f as f32)?{matrix*=Mat4::from_cols_array(&m).inverse();}
    }
    let data=e.create(Kind::Mesh,"Tracks")?;
    e.mesh_replace_from_pydata(data,&ba_core::dom::mesh::MeshGeometry{positions:points,face_offsets:vec![0],..Default::default()})?;
    let h=e.create_object("Tracks",Some(data))?;e.set_json(h,"matrix_world",mat_json(matrix))?;
    activate(e,t,h)?;Ok(FINISHED)
}
pub(super) fn track_to_empty(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let o=active(e,c)?;let name=e.value(o)?.string("name").to_owned();let camera=camera(e,t,c)?;
    for tr in markers::selected(e,t,c)?{
        let label=e.value(tr)?.string("name").to_owned();
        let h=e.create_object(&label,None)?;activate(e,t,h)?;
        let con=e.create_constraint(h,"FOLLOW_TRACK","Follow Track")?;
        e.set_json(con,"use_active_clip",json!(false))?;e.set_ptr(con,"clip",Some(c))?;
        e.set_json(con,"track",json!(label))?;e.set_json(con,"object",json!(name))?;e.set_ptr(con,"camera",camera)?;
    }
    Ok(FINISHED)
}
pub(super) fn viewport_background(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let sc=space(e,t)?;let s=t.scene(e)?;
    let Some(h)=e.ptr(s,"camera")?else{return Ok(FINISHED);};
    let Some(data)=e.ptr(h,"data")?else{return Ok(FINISHED);};
    if e.value(data)?.ty()!="Camera"{return Ok(FINISHED);}
    e.tracking_camera_background(data,c,sc)?;Ok(FINISHED)
}
pub(super) fn setup_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{
    loaded(e,t,m)&&clip(e,t).and_then(|c|e.value(active(e,c)?)).is_ok_and(|v|v.int("reconstruction.flag")&1!=0)
}
fn connect(e:&mut NativeEngine,tree:Handle,a:Handle,output:&str,b:Handle,input:&str)->Rna<()> {
    let from=e.outputs(a)?.into_iter().find(|&s|e.value(s).is_ok_and(|v|v.string("name")==output)).ok_or_else(||ShimError::missing(output))?;
    let to=e.inputs(b)?.into_iter().find(|&s|e.value(s).is_ok_and(|v|v.string("name")==input)).ok_or_else(||ShimError::missing(input))?;
    e.create_link(tree,a,from,b,to)?;Ok(())
}
fn collection_in_scene(e: &NativeEngine, master: Handle, needle: Handle) -> Rna<bool> {
    let mut stack = e.collection_items(master, "children")?;
    let mut seen = std::collections::HashSet::new();
    while let Some(collection) = stack.pop() {
        if collection == needle { return Ok(true); }
        if seen.insert(collection) {
            stack.extend(e.collection_items(collection, "children")?);
        }
    }
    Ok(false)
}

fn set_layer_collection(
    e: &mut NativeEngine, layer: Handle, collection: Handle, prop: &str,
) -> Rna<()> {
    let mut stack = Vec::from_iter(e.ptr(layer, "layer_collection")?);
    while let Some(item) = stack.pop() {
        if e.ptr(item, "collection")? == Some(collection) {
            return e.set_bool(item, prop, true);
        }
        stack.extend(e.collection_items(item, "children")?);
    }
    Ok(())
}

fn setup_view_layers(e: &mut NativeEngine, s: Handle) -> Rna<[Handle;2]> {
    let layers = e.collection_items(s, "view_layers")?;
    let named = |e: &NativeEngine, name| layers.iter().copied()
        .find(|&h| e.value(h).is_ok_and(|v| v.string("name") == name));
    let fg = if let Some(fg) = named(e, "Foreground") { fg } else {
        let fg = if let [layer] = layers.as_slice() {
            e.tracking_view_layer_rename(*layer, "Foreground")?;
            *layer
        } else {
            e.new_view_layer(s, "Foreground")?
        };
        e.set_bool(fg, "use_sky", true)?;
        fg
    };
    let bg = if let Some(bg) = named(e, "Background") { bg } else { e.new_view_layer(s,"Background")? };
    Ok([fg,bg])
}

fn setup_collections(e: &mut NativeEngine, master: Handle, [fg,bg]: [Handle;2]) -> Rna<[Handle;2]> {
    if let [only] = e.collection_items(master, "children")?.as_slice()
        && e.value(*only)?.ptr("id.lib") == 0
    {
        e.set_str(*only, "name", "foreground")?;
    }
    let mut collections = [master;2];
    for (slot, name) in collections.iter_mut().zip(["foreground", "background"]) {
        *slot = match e.find(Kind::Collection, name) {
            Ok(existing) if e.value(existing)?.ptr("id.lib") == 0 => existing,
            _ => e.create(Kind::Collection, name)?,
        };
        if !collection_in_scene(e, master, *slot)? { e.link_child(master, *slot)?; }
    }
    set_layer_collection(e, fg, collections[1], "holdout")?;
    set_layer_collection(e, bg, collections[0], "indirect_only")?;
    Ok(collections)
}

fn sample_mesh(e: &mut NativeEngine, name: &str, collection: Handle, ground: bool) -> Rna<Handle> {
    let plane = |r: f32,z: f32| [[-r,-r,z],[r,-r,z],[r,r,z],[-r,r,z]];
    let (positions,face_offsets,corner_verts) = if ground {
        (plane(4_f32,0.).to_vec(),vec![0,4],vec![0,1,2,3])
    } else {
        let positions = plane(1.,-1.).into_iter().chain(plane(1.,1.)).collect();
        (positions,vec![0,4,8,12,16,20,24],vec![0,1,2,3,4,7,6,5,0,4,5,1,1,5,6,2,2,6,7,3,3,7,4,0])
    };
    let mesh = e.create(Kind::Mesh, name)?;
    e.mesh_replace_from_pydata(mesh, &ba_core::dom::mesh::MeshGeometry {
        positions, face_offsets, corner_verts, ..Default::default()
    })?;
    let object = e.create_unlinked_object(name, Some(mesh))?;
    if ground { e.idprop_set(object, "is_ground", json!(true))?; }
    e.link_object(collection, object)?;
    Ok(object)
}

fn setup_objects(e: &mut NativeEngine, scene: Handle, [fg,bg]:[Handle;2], cycles: bool) -> Rna<()> {
    let (mut has_light,mut has_mesh,mut has_ground) = (false,false,false);
    for object in e.collection_items(scene, "objects")? {
        match e.value(object)?.int("type") {
            10 => has_light = true,
            1 if e.idprop_keys(object)?.iter().any(|key| key=="is_ground") => has_ground = true,
            1 => has_mesh = true,
            _ => (),
        }
    }
    if !has_light {
        let data = e.create(Kind::Light, "Light")?;
        let light = e.create_unlinked_object("Light", Some(data))?;
        e.set_vec(light, "location", &[4.076,1.005,5.904])?;
        e.link_object(fg, light)?;
        e.link_object(bg, light)?;
    }
    if !has_mesh { sample_mesh(e, "Cube", fg, false)?; }
    if !has_ground { sample_mesh(e, "Ground", bg, true)?; }
    if cycles {
        for object in e.collection_items(bg, "all_objects")? {
            e.set_bool(object, "is_shadow_catcher", true)?;
        }
    }
    Ok(())
}

fn enable_backdrops(e: &mut NativeEngine) -> Rna<()> {
    for screen in e.items(Kind::Screen) {
        for area in e.collection_items(screen, "areas")? {
            if !e.ptr(area,"spacedata.first")?.is_some_and(|space| e.value(space).is_ok_and(|v|v.ty()=="SpaceNode")) { continue; }
            for space in e.collection_items(area,"spaces")? {
                if e.value(space)?.ty()=="SpaceNode" { e.set_bool(space,"show_backdrop",true)?; }
            }
        }
    }
    Ok(())
}

pub(super) fn setup(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,w:&mut Vec<String>)->Rna<&'static str>{
    let c=clip(e,t)?;let s=t.scene(e)?;
    e.set_ptr(s,"active_clip",Some(c))?;
    e.set_json(s,"render.use_motion_blur",json!(true))?;
    let master=e.ptr(s,"collection")?.ok_or_else(||ShimError::missing("scene collection"))?;
    let cycles=e.get_json(s,"cycles.samples").is_ok();
    let world=if let Some(world)=e.ptr(s,"world")?{world}else{
        let world=e.create(Kind::World,"World")?;e.set_ptr(s,"world",Some(world))?;world
    };
    e.tracking_setup_world(world,cycles)?;
    let cam=if let Some(h)=e.ptr(s,"camera")?{h}else{
        let d=e.create(Kind::Camera,"Camera")?;let h=e.create_unlinked_object("Camera",Some(d))?;
        e.link_object(master,h)?;
        e.set_ptr(s,"camera",Some(h))?;e.set_json(h,"location",json!([7.481,-6.508,5.344]))?;
        e.set_json(h,"rotation_euler",json!([1.109,0.011,0.815]))?;h
    };
    for con in e.constraints(cam)?{e.remove_constraint(cam,con)?;}
    let con=e.create_constraint(cam,"CAMERA_SOLVER","Camera Solver")?;e.set_json(con,"use_active_clip",json!(true))?;
    if let Some(data)=e.ptr(cam,"data")?{
        let intr=e.value(c)?;let width=view::clip_size(e,c)?;let sensor=intr.float("tracking.camera.sensor_width");
        let focal=intr.float("tracking.camera.focal");let p=intr.floats::<2>("tracking.camera.principal_point");
        e.set_json(data,"sensor_width",json!(sensor))?;e.set_json(data,"sensor_fit",json!("HORIZONTAL"))?;
        if width[0]>0.{
            e.set_json(data,"lens",json!(focal*sensor/width[0]))?;
            e.set_json(data,"shift_x",json!(-p[0]*0.5))?;
            e.set_json(data,"shift_y",json!(-p[1]*0.5*width[1]/width[0]))?;
        }
    }
    viewport_background(e,k,t,w)?;
    let layers=setup_view_layers(e,s)?;
    let collections=setup_collections(e,master,layers)?;
    enable_backdrops(e)?;
    if let Some(tree)=e.ptr(s,"compositing_node_group")?{e.set_json(tree,"use_fake_user",json!(true))?;}
    let tree=e.create_node_group("Tracking Setup","CompositorNodeTree")?;
    e.set_ptr(s,"compositing_node_group",Some(tree))?;
    e.tree_interface_new_socket(tree,"Image","OUTPUT","NodeSocketColor","")?;
    let mut new=|id,name,p|{
        let h=e.create_node_at(tree,id,name,p)?;
        if id=="NodeGroupOutput"{e.sync_group_node_sockets(h,Some(tree))?;}
        else{super::super::super::rna::render::sockets(e,tree,h,id)?;}
        Ok::<Handle,ShimError>(h)
    };
    let movie=new("CompositorNodeMovieClip","Movie Clip",[-300.,350.])?;
    let distort=new("CompositorNodeMovieDistortion","Movie Distortion",[-100.,350.])?;
    let scale=new("CompositorNodeScale","Scale",[100.,350.])?;
    let bg=new("CompositorNodeRLayers","Render Layers",[-300.,0.])?;
    let fg=new("CompositorNodeRLayers","Render Layers",[-300.,-500.])?;
    let shadow=new("CompositorNodeAlphaOver","Alpha Over",[350.,350.])?;
    let over=new("CompositorNodeAlphaOver","Alpha Over",[600.,100.])?;
    let out=new("NodeGroupOutput","Group Output",[900.,200.])?;
    let view=new("CompositorNodeViewer","Viewer",[900.,0.])?;
    for h in [movie,distort]{e.set_ptr(h,"clip",Some(c))?;}
    for (n,name) in [(bg,"Background"),(fg,"Foreground")]{e.set_ptr(n,"scene",Some(s))?;e.set_json(n,"layer",json!(name))?;}
    e.set_json(e.find_socket(distort,"Type")?,"default_value",json!("Undistort"))?;
    e.set_json(e.find_socket(scale,"Type")?,"default_value",json!("Render Size"))?;
    for (a,b,name) in [(movie,distort,"Image"),(distort,scale,"Image"),(scale,shadow,"Background"),
        (bg,shadow,"Foreground"),(fg,over,"Foreground"),(shadow,over,"Background"),(over,out,"Image"),(over,view,"Image")]{
        connect(e,tree,a,"Image",b,name)?;
    }
    setup_objects(e,s,collections,cycles)?;
    Ok(FINISHED)
}
