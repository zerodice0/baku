use super::*;
use ba_sculpt::{ClothCollisions,ClothFilter,ClothFilterSettings,ColorFilter,ExpandFalloff,ExpandSettings,MeshFilter,MeshFilterSettings};
use glam::{Mat3,Vec2,Vec3};

fn sculpt_settings<'a>(e:&'a NativeEngine,t:&Targets)->Rna<Option<ba_blend::Value<'a>>> {
    Ok(e.value(t.scene(e)?)?.follow("toolsettings").and_then(|s|s.follow("sculpt")))
}

pub(super) fn event_points(t:&Targets)->Rna<Vec<Vec2>> {
    let Some(event)=t.member_value("event") else {return Ok(Vec::new());};
    if let Some(path)=event.get("path") {
        let path=path.as_array().ok_or_else(||ShimError::rna_type("event.path expects a list of pointer points"))?;
        if !path.is_empty() {
            return path.iter().map(|item|{
                let coordinate=|key|item.get(key).and_then(Value::as_f64).map(|v|v as f32)
                    .filter(|v|v.is_finite()).ok_or_else(||ShimError::value("invalid pointer point"));
                Ok(Vec2::new(coordinate("x")?,coordinate("y")?))
            }).collect();
        }
    }
    Ok(paint_curve::event_drag(t).map_or_else(Vec::new,|(start,end)|{
        if start==end {vec![start]}else{vec![start,end]}
    }))
}

pub(super) fn cloth(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let h=object(e,t)?;
    let ob=e.value(h)?;
    let m=ob.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    if ob.int("restrictflag")&1!=0 || m.follow("key").and_then(|k|k.list("block").nth((ob.int("shapenr")-1) as usize))
        .is_some_and(|key|key.int("flag")&9!=0)
    {return Ok("CANCELLED");}
    let path=event_points(t)?;
    let Some(&start)=path.first() else{return Ok("PASS_THROUGH");};
    let _=unsafe{libc::rand()};
    if path.len()==1 {return Ok("FINISHED");}
    let collisions=if operator_bool(k,"use_collisions",false)?{cloth_collisions(e,t,h)?}else{None};
    let kind=choice(k,"type","GRAVITY",&["GRAVITY","INFLATE","EXPAND","PINCH","SCALE"])?;
    let mode=match kind {
        "INFLATE"=>ClothFilter::Inflate,"EXPAND"=>ClothFilter::Expand,"PINCH"=>ClothFilter::Pinch,
        "SCALE"=>ClothFilter::Scale,_=>ClothFilter::Gravity,
    };
    let strength=number(k,"strength",1.,-10.,10.)?;
    let orientation=choice(k,"orientation","LOCAL",&["LOCAL","WORLD","VIEW"])?;
    let transform=axis_space(e,t,h,orientation)?;
    if transform.determinant()==0. {return Err(ShimError::value("singular cloth filter axis orientation"));}
    let sculpt=sculpt_settings(e,t)?;
    let lock=(sculpt.map_or(0,|s|s.int("flags"))>>3)&7;
    let unlocked=Vec3::from_array(std::array::from_fn(|i|if lock&(1<<i)==0{1.}else{0.}));
    let gravity=sculpt.map_or(Vec3::ZERO,|s| {
        let orientation=s.follow("gravity_object").map(|o|o.floats::<16>("object_to_world"));
        let vector=orientation.map_or(-Vec3::Z,|m|Vec3::new(m[8],m[9],m[10]));
        vector*s.float("gravity_factor")
    });
    let use_sets=operator_bool(k,"use_face_sets",false)?;
    let picked=if use_sets || matches!(mode,ClothFilter::Pinch) {
        let view=gesture::View::from_context(e,t,h)?;
        match view.ray(start){
            Some((a,b))=>e.sculpt_surface_elements(h,a,b,|p|!view.clips(p))?,
            None=>None,
        }
    }else{None};
    let sets=if use_sets{e.sculpt_surface_face_sets(h,mesh::face_sets(e,h)?.unwrap_or_default())?}else{Vec::new()};
    let automask=filter_automask(e,t,h,Some(start))?;
    let settings=ClothFilterSettings{
        mode,mass:number(k,"cloth_mass",1.,0.,2.)?,damping:number(k,"cloth_damping",0.,0.,1.)?,
        gravity,view_gravity:orientation=="VIEW",axis:enabled_axes(k,"force_axis")?,axis_space:transform,
        unlocked,start_vertex:picked.map(|(v,_)|v),face_set:picked.and_then(|(_,f)|sets.get(f).copied()),face_sets:&sets,
        collisions:collisions.as_ref(),automask:&automask,
    };
    let strengths:Vec<_>=path.iter().skip(1).map(|end|(end.x-start.x)*0.001*strength).collect();
    e.sculpt_apply_positions(h,|surface|surface.cloth_filter(&settings,&strengths))?;
    Ok("FINISHED")
}

pub(super) fn cloth_collisions(e:&NativeEngine,t:&Targets,target:Handle)->Rna<Option<ClothCollisions>> {
    let layer=match t.member("view_layer"){Some(layer)=>layer,None=>e.view_layer()?};
    let layer=e.value(layer)?;
    let exposed:std::collections::HashSet<_>=layer.list("object_bases")
        .filter(|b|b.int("flag")&(1<<4)!=0).map(|b|b.ptr("object")).collect();
    let mut objects=Vec::new();
    for h in e.items(Kind::Object) {
        if h==target || !exposed.contains(&h.old()){continue;}
        let ob=e.value(h)?;
        if ob.int("type")!=1 || !ob.list("modifiers").any(|m|m.ty()=="CollisionModifierData"){continue;}
        objects.push((h,super::super::mesh_edit::object_world_dmat4(e,h)?.as_mat4()));
    }
    let colliders=e.sculpt_collision_surfaces(t.scene(e)?,target,&exposed,objects)?;
    if colliders.is_empty(){return Ok(None);}
    let transform=super::super::mesh_edit::object_world_dmat4(e,target)?.as_mat4();
    if transform.determinant()==0.{return Err(ShimError::value("singular cloth collision transform"));}
    Ok(Some(ClothCollisions::new(transform,colliders)))
}

fn expand_gesture(t:&Targets)->Rna<Vec<(Option<Vec2>,Option<&str>)>>{
    let Some(event)=t.member_value("event") else{return Ok(Vec::new());};
    if let Some(path)=event.get("path"){
        let path=path.as_array().ok_or_else(||ShimError::rna_type("event.path expects a list of pointer events"))?;
        if !path.is_empty() {
            return path.iter().map(|p|{
                let key=p.get("modal_action").and_then(Value::as_str);
                let pos=if p.get("x").is_some() || p.get("y").is_some(){
                    let coord=|name|p.get(name).and_then(Value::as_f64).map(|f|f as f32)
                        .filter(|f|f.is_finite()).ok_or_else(||ShimError::value("invalid expand pointer position"));
                    Some(Vec2::new(coord("x")?,coord("y")?))
                }else{None};
                if pos.is_none() && key.is_none(){return Err(ShimError::value("expand event has no position or modal action"));}
                Ok((pos,key))
            }).collect();
        }
    }
    let mut points=event_points(t)?.into_iter().map(|p|(Some(p),None)).collect::<Vec<_>>();
    if let Some(key)=event.get("modal_action").and_then(Value::as_str){points.push((None,Some(key)));}
    Ok(points)
}

pub(super) fn expand(e:&mut NativeEngine,k:&Keywords,t:&Targets,warnings:&mut Vec<String>)->Status {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let h=object(e,t)?;
    let ob=e.value(h)?;
    let m=ob.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    if ob.int("restrictflag")&1!=0 || m.int("verts_num")==0 {return Ok("CANCELLED");}
    let target=choice(k,"target","MASK",&["MASK","FACE_SETS","COLOR"])?;
    let dyntopo=m.int("flag")&(1<<10)!=0;
    if dyntopo && target!="MASK" {return Ok("CANCELLED");}
    let multires=e.sculpt_uses_multires(h)?;
    let mesh_backend=!dyntopo && !multires;
    if multires && target=="COLOR" {return Ok("CANCELLED");}
    let mirror=m.int("symmetry") as usize&7;
    let faces=m.int("faces_num") as usize;
    let path=expand_gesture(t)?;
    let Some(start)=path.iter().find_map(|event|event.0) else{return Ok("PASS_THROUGH");};
    let view=gesture::View::from_context(e,t,h)?;
    let pick=|e:&mut NativeEngine,mouse| match view.ray(mouse) {
        Some((a,b))=>e.sculpt_surface_elements(h,a,b,|p|!view.clips(p)),
        None=>Ok(None),
    };
    let start_pick=match pick(e,start)?{Some(hit)=>Some(hit),None=>e.sculpt_last_active_element(h)?};
    let Some(start_pick)=start_pick else{return Ok("CANCELLED");};
    let stored_sets=mesh::face_sets(e,h)?;
    let set_missing=stored_sets.is_none();
    let sets=e.sculpt_surface_face_sets(h,stored_sets.unwrap_or_else(||vec![1;faces]))?;
    let modify=operator_bool(k,"use_modify_active",false)?;
    let next_set=if target=="FACE_SETS" {
        Some(if modify {sets[start_pick.1]}else{mesh::next_set(&sets)?})
    }else{None};
    let falloff=match choice(k,"falloff_type","GEODESIC",&["GEODESIC","TOPOLOGY","TOPOLOGY_DIAGONALS",
        "NORMALS","SPHERICAL","BOUNDARY_TOPOLOGY","BOUNDARY_FACE_SET","ACTIVE_FACE_SET"])? {
        "TOPOLOGY"=>ExpandFalloff::Topology,"TOPOLOGY_DIAGONALS"=>ExpandFalloff::Diagonals,
        "NORMALS"=>ExpandFalloff::Normals,"SPHERICAL"=>ExpandFalloff::Sphere,
        "BOUNDARY_TOPOLOGY"=>ExpandFalloff::Boundary,"BOUNDARY_FACE_SET"=>ExpandFalloff::FaceSetBoundary,
        "ACTIVE_FACE_SET"=>ExpandFalloff::ActiveFaceSet,_=>ExpandFalloff::Geodesic,
    };
    let supported_falloff=|mode|match mode {
        ExpandFalloff::Geodesic if !mesh_backend=>ExpandFalloff::Sphere,
        ExpandFalloff::Diagonals if !mesh_backend=>ExpandFalloff::Topology,
        _=>mode,
    };
    let mut settings=ExpandSettings{
        falloff:supported_falloff(falloff),mirror,start:start_pick,end:Some(start_pick.0),face_sets:&sets,next_set,modify_active:modify,
        invert:operator_bool(k,"invert",false)?,preserve:operator_bool(k,"use_mask_preserve",false)?,
        gradient:operator_bool(k,"use_falloff_gradient",false)?,
        gradient_curve:None,loops:1,auto_boundary:true,snap:None,recursion:None,distortion:None,track_enabled:false,
        normals_smooth:count(k,"normal_falloff_smooth",2,0,10)?,
        reposition:operator_bool(k,"use_reposition_pivot",true)?,
    };
    let mut snap=None;
    let mut recursion=None;
    let mut brush_gradient=false;
    let mut brush_falloff=None;
    let texture=std::cell::OnceCell::new();
    let mut distortion=0.;
    let mut moving=None;
    let mut origin_mouse=start;
    let mut cursor=start;
    let mut current=Some(start_pick);
    for (position,action) in path {
        if let Some(point)=position && point!=cursor{
            cursor=point;
            current=pick(e,cursor)?;
        }
        let mut mode=None;
        match action {
            Some("CANCEL")=>return Ok("FINISHED"),
            Some("CONFIRM")=>{settings.end=current.map(|(v,_)|v);break;}
            Some("INVERT")=>settings.invert=!settings.invert,
            Some("PRESERVE")=>settings.preserve=!settings.preserve,
            Some("GRADIENT")=>settings.gradient=!settings.gradient,
            Some("LOOP_COUNT_INCREASE")=>settings.loops=settings.loops.saturating_add(1),
            Some("LOOP_COUNT_DECREASE")=>settings.loops=settings.loops.saturating_sub(1).max(1),
            Some("FALLOFF_GEODESICS")=>mode=Some(ExpandFalloff::Geodesic),
            Some("FALLOFF_TOPOLOGY")=>mode=Some(ExpandFalloff::Topology),
            Some("FALLOFF_TOPOLOGY_DIAGONALS")=>mode=Some(ExpandFalloff::Diagonals),
            Some("FALLOFF_SPHERICAL")=>mode=Some(ExpandFalloff::Sphere),
            Some("MOVE_TOGGLE")=>{
                if moving.take().is_some(){
                    recursion=None;
                }else{moving=Some((cursor,origin_mouse));}
            }
            Some("BRUSH_GRADIENT_TOGGLE")=>{
                if let Some(brush)=brush::brush(e,t)?{
                    let b=e.value(brush)?;
                    let preset=b.int("curve_distance_falloff_preset");
                    let curve=b.follow("curve_distance_falloff").and_then(ba_blend::hair::curve::read);
                    brush_falloff=Some(move|f|curve.as_ref().filter(|_|preset==0)
                        .map_or_else(||ba_sculpt::preset_falloff(preset,f),|curve|curve.eval(f)));
                    brush_gradient=!brush_gradient;
                    settings.gradient|=brush_gradient;
                }
            }
            Some("SNAP_TOGGLE")=>{
                if snap.take().is_none(){
                    let mut preview=ExpandSettings{
                        invert:false,reposition:false,next_set:None,track_enabled:true,
                        recursion:recursion.as_ref().map(|(rows,geodesic):&(Vec<bool>,bool)|(rows.as_slice(),*geodesic)),
                        ..settings
                    };
                    preview.gradient=false;
                    let (_,mut selected)=e.sculpt_expand_preview(h,&preview,mesh_backend)?;
                    if let Some((_,f))=current{selected.insert(sets[f]);}
                    snap=Some(selected);
                }
            }
            Some(kind @ ("RECURSION_STEP_GEODESIC"|"RECURSION_STEP_TOPOLOGY")) if mesh_backend=>{
                let preview=ExpandSettings{
                    invert:settings.end.is_none() && settings.invert,reposition:false,next_set:None,track_enabled:true,
                    snap:snap.as_ref(),recursion:recursion.as_ref().map(|(rows,geodesic)|(rows.as_slice(),*geodesic)),
                    ..settings
                };
                let (enabled,_)=e.sculpt_expand_preview(h,&preview,false)?;
                recursion=Some((enabled,kind=="RECURSION_STEP_GEODESIC"));
                distortion=0.;
            }
            Some("RECURSION_STEP_GEODESIC"|"RECURSION_STEP_TOPOLOGY")|None=>{}
            Some("TEXTURE_DISTORTION_DECREASE")=>distortion=(distortion-0.01_f32).max(0.),
            Some("TEXTURE_DISTORTION_INCREASE")=>{
                if texture.get().is_none() && let Some(b)=brush::brush(e,t)? {
                    let non_3d=e.value(b)?.int("mtex.brush_map_mode")!=2;
                    let sampler=e.sculpt_brush_texture(t.scene(e)?,b)?;
                    let _=texture.set((sampler,non_3d));
                }
                match texture.get() {
                    Some((Some(_),non_3d))=>{
                        if distortion==0. && *non_3d {
                            warnings.push("Texture mapping not set to 3D, results may be unpredictable".into());
                        }
                        distortion+=0.01;
                    }
                    Some((None,_))=>warnings.push("Active brush does not contain any texture to distort the expand boundary".into()),
                    None=>{}
                }
            }
            Some(action)=>return Err(ShimError::value(format!("unknown sculpt expand modal action '{action}'"))),
        }
        if let Some(mode)=mode {
            settings.falloff=supported_falloff(mode);
            settings.auto_boundary=false;
            recursion=None;
        }
        if let Some((initial,origin))=moving{
            let now=origin+cursor-initial;
            if let Some(hit)=pick(e,now)?{
                settings.start=hit;
                settings.auto_boundary=false;
                origin_mouse=now;
                recursion=None;
            }
        }
        if let Some(selected)=&mut snap && let Some((_,face))=current{selected.insert(sets[face]);}
        settings.end=current.map(|(v,_)|v);
        settings.distortion=texture.get().filter(|_|distortion>0.)
            .and_then(|(tex,_)|tex.as_ref())
            .map(|tex|(tex as &dyn Fn(Vec3)->f32,distortion));
    }
    settings.gradient_curve=brush_falloff.as_ref().filter(|_|brush_gradient).map(|curve|curve as &dyn Fn(f32)->f32);
    settings.snap=snap.as_ref();
    settings.recursion=recursion.as_ref().map(|(rows,geodesic)|(rows.as_slice(),*geodesic));
    let mut output=e.sculpt_expand(h,&settings)?;
    if let Some(updated)=output.face_sets {
        e.sculpt_surface_replace_sets(h,&sets,&updated)?;
    }else{
        if set_missing {mesh::write_sets(e,h,&vec![1;faces])?;}
        let mut mask=e.sculpt_surface_mask(h)?;
        if target=="COLOR" {
            let scene=t.scene(e)?;
            let (fill,mode)=if let Some(b)=brush::brush(e,t)? {
                let b=e.value(b)?;
                let color=if b.int("unified_paint_flags")&8!=0 {
                    e.value(scene)?.follow("toolsettings").and_then(|s|s.follow("sculpt"))
                        .and_then(|s|s.field("paint.unified_paint_settings")).map_or([0.;3],|u|u.floats("color"))
                }else{b.floats("color")};
                (color,b.int("blend"))
            }else{([1.;3],0)};
            for (factor,mask) in output.factors.iter_mut().zip(mask) {
                *factor=1.-(*factor*(1.-mask)).clamp(0.,1.);
            }
            e.sculpt_filter_colors(h,ColorFilter::BrushFill{color:fill,mode},&[1.],Some(&output.factors))?;
        }else{
            if operator_bool(k,"use_auto_mask",false)? && mask.iter().any(|&m|m!=0.) {mask.fill(1.);}
            for ((dst,&f),affected) in mask.iter_mut().zip(&output.factors).zip(output.affected) {
                if !affected{continue;}
                let f=f.clamp(0.,1.);
                *dst=if !settings.preserve {f}else if settings.invert {dst.min(f)}else{dst.max(f)};
            }
            if let Some((1,space))=t.area_space(e) {e.sculpt_mask_viewport(space,false,warnings)?;}
            e.sculpt_surface_replace_mask(h,&mask)?;
        }
    }
    Ok("FINISHED")
}

fn enabled_axes(k:&Keywords,name:&str)->Rna<Vec3> {
    let Some(v)=k.get(name) else{return Ok(Vec3::ONE);};
    let mut result=Vec3::ZERO;
    let list=v.as_array().ok_or_else(||ShimError::rna_type(format!("'{name}' expects a set of axis names")))?;
    for v in list {
        let i=match v.as_str() {
            Some("X")=>0,Some("Y")=>1,Some("Z")=>2,
            _=>return Err(ShimError::value(format!("invalid axis in '{name}'"))),
        };
        result[i]=1.;
    }
    Ok(result)
}

fn axis_space(e:&NativeEngine,t:&Targets,h:Handle,orientation:&str)->Rna<Mat3> {
    Ok(match orientation {
        "WORLD"=>Mat3::from_mat4(super::super::mesh_edit::object_world_dmat4(e,h)?.as_mat4()),
        "VIEW"=>{
            let view=gesture::View::from_context(e,t,h)?;
            Mat3::from_mat4(view.inverse_view.inverse()*view.world)
        }
        _=>Mat3::IDENTITY,
    })
}

pub(super) fn mesh(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    let ob=e.value(h)?;
    let m=ob.follow("data").ok_or_else(||ShimError::missing("mesh data"))?;
    if ob.int("restrictflag")&1!=0 {return Ok("CANCELLED");}
    if let Some(key)=m.follow("key").and_then(|k|k.list("block").nth((ob.int("shapenr")-1) as usize))
        && key.int("flag")&9!=0
    {return Ok("CANCELLED");}
    let kind=choice(k,"type","INFLATE",&["SMOOTH","SCALE","INFLATE","SPHERE","RANDOM","RELAX",
        "RELAX_FACE_SETS","SURFACE_SMOOTH","SHARPEN","ENHANCE_DETAILS","ERASE_DISPLACEMENT"])?;
    let axes=enabled_axes(k,"deform_axis")?;
    let multires=e.sculpt_uses_multires(h)?;
    if axes==Vec3::ZERO || (kind=="ERASE_DISPLACEMENT" && !multires) {return Ok("CANCELLED");}
    let seed=unsafe{libc::rand()} as u32;
    let kind=match kind {
        "SMOOTH"=>MeshFilter::Smooth,"SCALE"=>MeshFilter::Scale,"INFLATE"=>MeshFilter::Inflate,
        "SPHERE"=>MeshFilter::Sphere,"RANDOM"=>MeshFilter::Random(seed),
        "RELAX"=>MeshFilter::Relax,"RELAX_FACE_SETS"=>MeshFilter::RelaxFaceSets,
        "SURFACE_SMOOTH"=>MeshFilter::SurfaceSmooth{
            alpha:number(k,"surface_smooth_shape_preservation",0.5,0.,1.)?,
            beta:number(k,"surface_smooth_current_vertex",0.5,0.,1.)?,
        },
        "SHARPEN"=>MeshFilter::Sharpen{
            smooth:number(k,"sharpen_smooth_ratio",0.35,0.,1.)?,
            detail:number(k,"sharpen_intensify_detail_strength",0.,0.,10.)?,
            iterations:count(k,"sharpen_curvature_smooth_iterations",0,0,10)?,
        },
        "ENHANCE_DETAILS"=>MeshFilter::EnhanceDetails,
        "ERASE_DISPLACEMENT"=>MeshFilter::EraseDisplacement,
        _=>unreachable!(),
    };
    let strength=number(k,"strength",1.,-10.,10.)?;
    let repeat=count(k,"iteration_count",1,1,10_000)?;
    let orientation=choice(k,"orientation","LOCAL",&["LOCAL","WORLD","VIEW"])?;
    let transforms=if axes==Vec3::ONE{Mat3::IDENTITY}else{axis_space(e,t,h,orientation)?};
    if transforms.determinant()==0. {return Err(ShimError::value("singular mesh filter axis orientation"));}
    let locked=(sculpt_settings(e,t)?.map_or(0,|s|s.int("flags"))>>3)&7;
    let unlocked=Vec3::from_array(std::array::from_fn(|i|if locked&(1<<i)==0{1.}else{0.}));
    let sets=if matches!(kind,MeshFilter::RelaxFaceSets) {
        e.sculpt_surface_face_sets(h,mesh::face_sets(e,h)?.unwrap_or_default())?
    }else{Vec::new()};
    let path=if t.invoked(){event_points(t)?}else{Vec::new()};
    let continuous=matches!(kind,MeshFilter::Smooth|MeshFilter::Relax|MeshFilter::RelaxFaceSets|MeshFilter::Sharpen{..});
    let mut pass=Vec::new();
    if let Some(history)=k.get("event_history") {
        let history=history.as_array().ok_or_else(||ShimError::rna_type("'event_history' expects a collection"))?;
        let mut values=history.iter().map(|e|e.get("mouse_event").and_then(Value::as_array)
            .and_then(|a|a.first()).and_then(Value::as_f64).unwrap_or(0.) as f32);
        if let Some(start)=values.next(){pass.extend(values.map(|x|(x-start)*0.001*strength));}
        if !history.is_empty() && pass.is_empty() {return Ok("FINISHED");}
    }else if t.invoked() {
        let Some(&start)=path.first() else{return Ok("PASS_THROUGH");};
        if path.len()==1 {return Ok("FINISHED");}
        if continuous {
            pass.extend(path.iter().skip(1).map(|sample|(sample.x-start.x)*0.001*strength));
        }else{
            pass.push((path.last().unwrap().x-start.x)*0.001*strength);
        }
    }
    if pass.is_empty(){pass.push(strength);}
    let strengths:Vec<_>=pass.iter().copied().cycle().take(pass.len().saturating_mul(repeat)).collect();
    let origin=path.first().copied().or_else(||{
        let point=k.get("event_history")?.as_array()?.first()?.get("mouse_event")?.as_array()?;
        Some(Vec2::new(point.first()?.as_f64()? as f32,point.get(1)?.as_f64()? as f32))
    }).or_else(||filter_start(k));
    let automask=filter_automask(e,t,h,origin)?;
    let limit_positions=if matches!(kind,MeshFilter::EraseDisplacement){e.sculpt_multires_limit(h)?}else{Vec::new()};
    let settings=MeshFilterSettings{kind,axis_space:transforms,axis:axes,unlocked,face_sets:&sets,automask:&automask,limit_positions:&limit_positions};
    e.sculpt_apply_positions(h,|surface|surface.filter_positions(&settings,&strengths))?;
    Ok("FINISHED")
}

fn filter_start(k:&Keywords)->Option<Vec2> {
    let p=k.get("start_mouse")?.as_array()?;
    Some(Vec2::new(p.first()?.as_f64()? as f32,p.get(1)?.as_f64()? as f32))
}

fn filter_automask(e:&mut NativeEngine,t:&Targets,h:Handle,origin:Option<Vec2>)->Rna<Vec<f32>> {
    let mut settings=stroke::read_automask(e,h,None,sculpt_settings(e,t)?)?;
    if settings.flags==0 {return Ok(Vec::new());}
    let view=if settings.flags&771!=0 {Some(gesture::View::from_context(e,t,h)?)}else{None};
    let hit=if settings.flags&259!=0 {
        match view.as_ref().and_then(|view|origin.and_then(|p|view.ray(p))) {
            Some((a,b))=>e.sculpt_surface_elements(h,a,b,|p|!view.as_ref().unwrap().clips(p))?,
            None=>None,
        }
    }else{None};
    settings.view_eye=view.as_ref().and_then(gesture::View::eye);
    let direction=view.map_or(Vec3::ZERO,|v|v.world_to_local.transform_vector3(v.view_dir()).normalize_or_zero());
    e.sculpt_filter_automask(h,&settings,hit,direction)
}

fn color_fill(e:&NativeEngine,k:&Keywords,t:&Targets)->Rna<[f32;3]> {
    if let Some(a)=k.get("fill_color") {
        let a=a.as_array().filter(|a|a.len()==3).ok_or_else(||ShimError::rna_type("'fill_color' expects three numbers"))?;
        let mut color=[0.;3];
        for (out,v) in color.iter_mut().zip(a) {
            *out=v.as_f64().ok_or_else(||ShimError::rna_type("'fill_color' expects three numbers"))?.clamp(0.,f64::from(f32::MAX)) as f32;
        }
        return Ok(color);
    }
    let secondary=operator_bool(k,"use_secondary_color",false)?;
    let prop=if secondary{"secondary_color"}else{"color"};
    let use_brush=t.area_space(e).is_some_and(|(ty,_)|ty==1) && t.member("workspace")
        .and_then(|w|e.value(w).ok()).is_some_and(|w|w.list("tools").any(|tr|
            tr.int("space_type")==1 && tr.string("idname")=="builtin.brush"));
    if use_brush && let Some(brush)=brush::brush(e,t)? {
        let b=e.value(brush)?;
        if b.int("unified_paint_flags")&8==0 {return Ok(b.floats(prop));}
    }
    Ok(sculpt_settings(e,t)?.and_then(|s|s.field("paint.unified_paint_settings"))
        .map_or([if secondary{1.}else{0.};3],|u|u.floats(prop)))
}

pub(super) fn color(e:&mut NativeEngine,k:&Keywords,t:&Targets,_:&mut Vec<String>)->Status {
    let h=object(e,t)?;
    let ob=e.value(h)?;
    if ob.int("restrictflag")&1!=0 || ob.follow("data").is_some_and(|m|m.int("flag")&(1<<10)!=0)
        || e.sculpt_uses_multires(h)?
    {return Ok("CANCELLED");}
    let _=unsafe{libc::rand()};
    let kind=choice(k,"type","FILL",&["FILL","HUE","SATURATION","VALUE","BRIGHTNESS","CONTRAST",
        "RED","GREEN","BLUE","SMOOTH"])?;
    let mode=match kind {
        "FILL"=>ColorFilter::Fill(color_fill(e,k,t)?),
        "HUE"=>ColorFilter::Hue, "SATURATION"=>ColorFilter::Saturation,"VALUE"=>ColorFilter::Value,
        "BRIGHTNESS"=>ColorFilter::Brightness,"CONTRAST"=>ColorFilter::Contrast,
        "RED"=>ColorFilter::Channel(0),"GREEN"=>ColorFilter::Channel(1),"BLUE"=>ColorFilter::Channel(2),
        _=>ColorFilter::Smooth,
    };
    let strength=number(k,"strength",1.,-10.,10.)?;
    let immediate=operator_bool(k,"use_immediate",false)?;
    let path=if t.invoked(){event_points(t)?}else{Vec::new()};
    let strengths=if !t.invoked(){vec![strength]}
        else if immediate{vec![1.]}
        else {
            let Some(&start)=path.first() else {return Ok("PASS_THROUGH");};
            let first_drag=path.iter().position(|&p|{
                let delta=(p-start).abs();
                delta.x+delta.y>3.
            });
            match first_drag {
                Some(i) if matches!(mode,ColorFilter::Smooth)=>path[i..].iter()
                    .map(|p|(p.x-start.x)*strength*0.001).collect(),
                Some(_)=>vec![(path.last().unwrap().x-start.x)*strength*0.001],
                None if matches!(mode,ColorFilter::Fill(_))=>vec![strength],
                None=>Vec::new(),
            }
        };
    let automask=filter_automask(e,t,h,path.first().copied().or_else(||filter_start(k)))?;
    let effective_mask=if automask.is_empty(){None}else{
        let masks=mesh::mask_data(e,h)?.unwrap_or_default();
        Some(automask.into_iter().enumerate().map(|(v,f)|1.-f*(1.-masks.get(v).copied().unwrap_or(0.))).collect::<Vec<_>>())
    };
    e.sculpt_filter_colors(h,mode,&strengths,effective_mask.as_deref())?;
    Ok("FINISHED")
}
