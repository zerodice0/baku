use super::*;
use super::navigation as nav;
use super::super::viewport::Viewport;
use ba_core::dom::screen_session::{ScreenModal, ScreenModalData as Data, ScreenNavigationCamera, ScreenRuler, ScreenViewStart,ScreenWalkTeleport};
use glam::{Mat4, Quat, Vec3};

pub(super) fn event(t:&Targets)->Option<&Value> {t.member_value("event")}
pub(super) fn phase(t:&Targets)->&str {event(t).and_then(|event|event.get("phase")).and_then(Value::as_str).unwrap_or("BEGIN")}
pub(super) fn vector<const N:usize>(event:&Value,name:&str)->Option<[f32;N]> {
    let values=event.get(name)?.as_array()?;
    if values.len()!=N {return None;}
    let mut out=[0.;N];
    for (dest,value) in out.iter_mut().zip(values) {
        let n=value.as_f64()? as f32;
        if !n.is_finite() {return None;}
        *dest=n;
    }
    Some(out)
}
fn scalar(event:&Value,name:&str,default:f32)->f32 {
    event.get(name).and_then(Value::as_f64).map(|n|n as f32).filter(|n|n.is_finite()).unwrap_or(default)
}
fn flag(event:&Value,name:&str)->bool {event.get(name).and_then(Value::as_bool).unwrap_or(false)}
fn region(e:&NativeEngine,t:&Targets)->Rna<Handle> {
    if let Some(region)=t.region {return Ok(region);}
    let area=t.area.ok_or_else(||ShimError::missing("view area"))?;
    e.editor_animation_window(area)?.ok_or_else(||ShimError::missing("window region"))
}
fn initial(e:&NativeEngine,rv:Handle)->Rna<ScreenViewStart> {
    let v=e.value(rv)?;
    Ok(ScreenViewStart {quat:v.floats("viewquat"),offset:v.floats("ofs"),dist:v.float("dist"),
        perspective:v.int("persp"),axis:v.int("view"),roll:v.int("view_axis_roll")})
}
fn put(e:&mut NativeEngine,t:&Targets,rv:Handle,v:ScreenViewStart)->Rna<&'static str> {
    nav::view_edit(e,t,rv,&[Field::Floats("viewquat",&v.quat),Field::Floats("ofs",&v.offset),Field::Float("dist",v.dist),
        Field::Int("persp",v.perspective),Field::Int("view",v.axis),Field::Int("view_axis_roll",v.roll)])
}

fn camera_controller(e:&NativeEngine, camera:Handle, view:Mat4)->Rna<ScreenNavigationCamera> {
    let mut control=camera;
    if e.value(camera)?.int("transflag")&1!=0 {
        while let Some(parent)=e.ptr(control,"parent")? {control=parent;}
    }
    let basis=e.get_json(control,"matrix_basis")?;
    let basis=serde_json::from_value(basis).map_err(|_|ShimError::invalid("camera transform basis"))?;
    Ok(ScreenNavigationCamera {camera,control,basis,previous_view:view.to_cols_array()})
}

fn camera_update(e:&mut NativeEngine,camera:&mut ScreenNavigationCamera,orientation:Quat,eye:Vec3)->Rna<(Quat,Vec3)> {
    let world=Mat4::from_cols_array(&e.object_world_matrix(camera.control)?);
    let desired=Mat4::from_rotation_translation(orientation,eye);
    let target=desired*Mat4::from_cols_array(&camera.previous_view).inverse()*world;
    let values=e.value(camera.control)?;
    let locked=values.int("protectflag");
    let loc=values.floats::<3>("loc");
    let rot=values.floats::<3>("rot");
    let quat=values.floats::<4>("quat");
    let axis=values.floats::<3>("rotAxis");
    let angle=values.float("rotAngle");
    let scale_field=if values.field("scale").is_some() {"scale"}else{"size"};
    let scale=values.floats::<3>(scale_field);
    e.set_json(camera.control,"matrix_world",json!(target.to_cols_array()))?;
    let next=e.value(camera.control)?;
    let mut next_loc=next.floats::<3>("loc");
    let mut next_rot=next.floats::<3>("rot");
    for i in 0..3 {
        if locked&(1<<i)!=0 {next_loc[i]=loc[i];}
        if locked&(8<<i)!=0 {next_rot[i]=rot[i];}
    }
    let mode=next.int("rotmode");
    let mut fields=vec![Field::Floats(scale_field,&scale)];
    if locked&7!=0 {fields.push(Field::Floats("loc",&next_loc));}
    if locked&56!=0 {
        match mode {
            0=>fields.push(Field::Floats("quat",&quat)),
            -1=>fields.extend([Field::Floats("rotAxis",&axis),Field::Float("rotAngle",angle)]),
            _=>fields.push(Field::Floats("rot",&next_rot)),
        }
    }
    e.screen_fields(&[(camera.control,&fields)])?;
    let actual=Mat4::from_cols_array(&e.object_world_matrix(camera.camera)?);
    let (_,orientation,eye)=actual.to_scale_rotation_translation();
    camera.previous_view=Mat4::from_rotation_translation(orientation,eye).to_cols_array();
    Ok((orientation,eye))
}

pub(super) fn navigate<const MODE:u8>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t) else {return Ok(CANCELLED);};
    let region=region(e,t)?;
    let (_,rv)=nav::require(e,t)?;
    let id=["view3d.fly","view3d.walk","view3d.navigate"][MODE as usize];
    let mut current=initial(e,rv)?;
    let pixel=event_point(t,false).unwrap_or_default().to_array();
    let mut state=if phase(t)=="BEGIN" {
        if e.screen_modal(region).is_some() {return Ok(CANCELLED);}
        let camera_view=current.perspective==2;
        let live=t.member_value("viewport").is_some();
        let mut start=current;
        let mut camera=None;
        if camera_view || live {
            let view=Viewport::from_context(e,t)?;
            let (_,orientation,eye)=view.inverse_view.to_scale_rotation_translation();
            current.quat=nav::components(orientation.conjugate());
            current.offset=(-(eye-orientation*Vec3::Z*current.dist)).to_array();
            if camera_view {
                let Some(cam)=view.camera else {return Ok(CANCELLED);};
                if e.value(cam)?.ptr("id.lib")!=0 {return Ok(CANCELLED);}
                camera=Some(camera_controller(e,cam,Mat4::from_rotation_translation(orientation,eye))?);
            }
            if live && !camera_view {
                start=current;
                start.perspective=i64::from(view.is_perspective);
                start.axis=0;
            }
        }
        let state=ScreenModal {operator:id,initial_pixel:pixel,pixel,
            data:Data::Navigation {from:start,vertical_speed:0.,camera,teleport:None}};
        current.perspective=if camera_view {2}else{1};
        current.axis=0;
        put(e,t,rv,current)?;
        state
    }else{
        let Some(state)=e.screen_modal(region).filter(|s|s.operator==id).cloned() else {return Ok(CANCELLED);};
        state
    };
    let Data::Navigation {from,vertical_speed,camera,teleport}=&mut state.data else {return Ok(CANCELLED);};
    if phase(t)=="CANCEL" {
        if let Some(camera)=camera {e.set_json(camera.control,"matrix_basis",json!(camera.basis))?;}
        put(e,t,rv,*from)?;
        e.screen_set_modal(region,None);
        return Ok(CANCELLED);
    }
    let walk=MODE==1 || MODE==2 && event.get("navigation_mode").and_then(Value::as_str)!=Some("FLY");
    let (settings,pref_flags)=if walk {
        e.with_user_preferences(|p| {
            let keys=["walk_navigation.mouse_speed","walk_navigation.walk_speed","walk_navigation.walk_speed_factor",
                "walk_navigation.view_height","walk_navigation.jump_height","walk_navigation.teleport_time"];
            let defaults=[1.,2.5,5.,1.6,0.4,0.2];
            let mut settings=defaults;
            for i in 0..keys.len() {
                settings[i]=p.float(p.root(),keys[i]).filter(|v|v.is_finite()&&*v>=0.).unwrap_or(defaults[i]);
            }
            Ok((settings,p.int(p.root(),"walk_navigation.flag").unwrap_or(0)))
        })?
    }else{([1.,1.,4.,1.6,0.4,0.2],0)};
    let gravity=walk&&event.get("gravity").and_then(Value::as_bool).unwrap_or(pref_flags&1!=0);
    let dt=scalar(event,"time_delta",0.).max(0.);
    let motion=Vec3::from_array(vector(event,"motion").unwrap_or_default());
    let oldq=nav::quat(current.quat);
    let before=oldq.conjugate();
    let [dx,mut dy]=vector(event,"look").unwrap_or_default();
    if pref_flags&2!=0 {dy=-dy;}
    let flags=nav::lock(e.value(rv)?);
    let sensitivity=scalar(event,"look_sensitivity",0.4_f32.to_radians()*settings[0]);
    let mut orientation=if flags&1==0 {
        (Quat::from_rotation_z(-dx*sensitivity)*before*Quat::from_rotation_x(dy*sensitivity)).normalize()
    }else{before};
    let mut eye=-Vec3::from_array(current.offset)+before*Vec3::Z*current.dist;
    let eye_before=eye;
    if flags&8==0 {
        let boost=settings[2].max(1.);
        let speed=scalar(event,"speed",settings[1]).max(0.)*
            if flag(event,"shift") {boost}else if flag(event,"alt") {1./boost}else{1.};
        let forward=orientation*(-Vec3::Z);
        let height=scalar(event,"eye_height",settings[3]).max(0.);
        if walk && (flag(event,"teleport")||event.get("action").and_then(Value::as_str)==Some("TELEPORT")) {
            let layer=super::selection::layer(e,t)?;
            let view=Viewport::from_context(e,t)?;
            let far=e.value(nav::require(e,t)?.0)?.float("clip_end").max(0.);
            if let Some(hit)=e.scene_ray_cast_layer_view(layer,view.view_visibility(),eye.to_array(),forward.to_array(),far)? {
                *vertical_speed=0.;
                let target=Vec3::from_array(hit.position)+Vec3::from_array(hit.normal).normalize_or_zero()*height;
                *teleport=Some(ScreenWalkTeleport {from:eye.to_array(),target:target.to_array(),elapsed:0.,
                    duration:scalar(event,"teleport_time",settings[5]).max(f32::MIN_POSITIVE)});
            }
        }
        let mut step=if gravity {
            let horizontal=Vec3::new(forward.x,forward.y,0.).normalize_or_zero();
            orientation*Vec3::X*motion.x+Vec3::Z*motion.y+horizontal*motion.z
        }else{orientation*Vec3::new(motion.x,motion.y,-motion.z)};
        step*=speed*dt;
        if let Some(state)=teleport.as_mut() {
            state.elapsed+=dt;
            let factor=(state.elapsed/state.duration).min(1.);
            eye=Vec3::from_array(state.from).lerp(Vec3::from_array(state.target),factor);
            if factor==1. {*teleport=None;}
        }else if gravity && dt>0. {
            let layer=super::selection::layer(e,t)?;
            let visibility=Viewport::from_context(e,t)?.view_visibility();
            if step.length_squared()>0. && let Some(hit)=e.scene_ray_cast_layer_view(layer,visibility,eye.to_array(),step.to_array(),step.length())? {
                step=(Vec3::from_array(hit.position)-eye)*0.95;
            }
            eye+=step;
            let ground=e.scene_ray_cast_layer_view(layer,visibility,eye.to_array(),[0.,0.,-1.],height+speed*dt*2.)?;
            let grounded=*vertical_speed==0.&&ground.as_ref().is_some_and(|hit|
                (eye.z-hit.position[2]-height).abs()<speed*dt*2.);
            let launch=grounded&&flag(event,"jump");
            if launch {*vertical_speed=(2.*9.81*scalar(event,"jump_height",settings[4]).max(0.)).sqrt();}
            let fall=(*vertical_speed-9.81*dt*0.5)*dt;
            let ground=if grounded {ground}else if fall<0. {
                e.scene_ray_cast_layer_view(layer,visibility,eye.to_array(),[0.,0.,-1.],height-fall)?
            }else{None};
            if !launch && let Some(hit)=ground {
                eye.z=hit.position[2]+height;
                *vertical_speed=0.;
            }else{
                eye.z+=fall;
                *vertical_speed-=9.81*dt;
            }
        }else if !gravity {
            *vertical_speed=0.;
            eye+=step;
        }
    }
    if dx!=0.||dy!=0.||eye!=eye_before {
        if let Some(camera)=camera {(orientation,eye)=camera_update(e,camera,orientation,eye)?;}
        current.quat=nav::components(orientation.conjugate());
        current.offset=(-(eye-orientation*Vec3::Z*current.dist)).to_array();
        put(e,t,rv,current)?;
    }
    if phase(t)=="CONFIRM" {
        if camera.is_some() {put(e,t,rv,*from)?;}
        e.screen_set_modal(region,None);
        return Ok(FINISHED);
    }
    state.pixel=pixel;
    e.screen_set_modal(region,Some(state));
    Ok(if MODE==2 && phase(t)=="BEGIN" {FINISHED}else{"RUNNING_MODAL"})
}

fn capture_list(e:&NativeEngine,scene:Handle)->Option<Vec<Value>> {
    let data=e.system_idprop_get(scene,"vr_captures").ok().flatten()
        .or_else(||e.idprop_get(scene,"vr_captures").ok())?;
    if let Value::Array(rows)=data {Some(rows)}else{None}
}

pub(super) fn capture_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    nav::view_poll(e,t,mode)&&t.scene(e).ok().and_then(|s|capture_list(e,s)).is_some_and(|v|!v.is_empty())
}

pub(super) fn capture_review(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let region=region(e,t)?;
    let (space,rv)=nav::require(e,t)?;
    let scene=t.scene(e)?;
    let id="view3d.vr_location_scouting_capture_review";
    let input=event(t);
    let action=input.and_then(|ev|ev.get("action")).and_then(Value::as_str);
    let prior=e.screen_modal(region).filter(|s|s.operator==id).cloned();
    let captures=capture_list(e,scene).unwrap_or_default();
    if prior.is_some()&&(phase(t)=="BEGIN"||matches!(phase(t),"CANCEL"|"CONFIRM")||action==Some("EXIT")
        ||input.is_some_and(|ev|flag(ev,"region_leave"))||captures.is_empty()) {
        let Some(ScreenModal {data:Data::CaptureReview {from,lens,lock,..},..})=prior else {return Ok(CANCELLED);};
        e.screen_fields(&[(space,&[Field::Float("lens",lens)]),(rv,&[Field::Int("viewlock",lock)])])?;
        e.screen_set_modal(region,None);
        put(e,t,rv,from)?;
        if captures.is_empty() {reports.push("No VR captures to display, exiting capture review...".into());}
        return Ok(if matches!(phase(t),"BEGIN"|"CANCEL") {CANCELLED}else{FINISHED});
    }
    if captures.is_empty() {return Ok(CANCELLED);}
    let mut state=if let Some(prior)=prior {prior}else{
        if phase(t)!="BEGIN"||e.screen_modal(region).is_some()||nav::lock(e.value(rv)?)&25!=0 {return Ok(CANCELLED);}
        ScreenModal {operator:id,initial_pixel:[0.;2],pixel:[0.;2],data:Data::CaptureReview {
            from:initial(e,rv)?,lens:e.value(space)?.float("lens"),lock:e.value(rv)?.int("viewlock"),dof:[0.;3]
        }}
    };
    let field="vr_captures_selected";
    let system=e.system_idprop_get(scene,field)?;
    let mut index=system.as_ref().and_then(Value::as_i64)
        .or_else(||e.idprop_get(scene,field).ok().and_then(|v|v.as_i64())).unwrap_or(0).clamp(0,captures.len() as i64-1);
    if matches!(action,Some("NEXT"|"PREVIOUS")) {
        index=(index+if action==Some("NEXT") {1}else{-1}).rem_euclid(captures.len() as i64);
        if system.is_some() || e.system_idprop_get(scene,"vr_captures")?.is_some() {
            e.system_idprops_set(scene,&[(field,ba_core::dom::RegisteredProperty::Int(index as i32))])?;
        }else{e.idprop_set(scene,field,json!(index))?;}
    }
    let capture=&captures[index as usize];
    let Some(location)=vector::<3>(capture,"location") else {return Ok(CANCELLED);};
    let Some(rotation)=vector::<4>(capture,"orientation") else {return Ok(CANCELLED);};
    let orientation=nav::quat(rotation);
    let lens=scalar(capture,"lens_focal",50.).max(1.);
    let dof=flag(capture,"dof_enabled");
    let distance=scalar(capture,"dof_distance",10.).max(0.);
    let fstop=scalar(capture,"dof_fstop",2.8).max(0.);
    if matches!(action,Some("ADD_CAMERA"|"ADD_MARKER")) {
        e.transaction(|e| {
            let label=capture.get("name").and_then(Value::as_str).unwrap_or("VR Capture");
            let name=format!("Camera_{label}");
            let existing=if action==Some("ADD_MARKER") {
                e.collection_items(scene,"objects")?.into_iter().find(|&h|e.value(h).is_ok_and(|r|
                    r.int("type")==11&&r.id_name()==name&&r.floats::<3>("loc")==location&&r.floats::<4>("quat")==rotation))
            }else{None};
            let object=if let Some(camera)=existing {camera}else{
                let data=e.create(Kind::Camera,&name)?;
                let object=e.create_unlinked_object(&name,Some(data))?;
                let collection=e.ptr(scene,"collection")?.ok_or_else(||ShimError::missing("scene collection"))?;
                e.link_object(collection,object)?;
                e.set_json(object,"matrix_world",json!(Mat4::from_rotation_translation(orientation,Vec3::from_array(location)).to_cols_array()))?;
                e.set_vec(object,"rotation_quaternion",&rotation)?;
                e.set_json(data,"lens",json!(lens))?;
                e.set_bool(data,"dof.use_dof",dof)?;
                e.set_json(data,"dof.focus_distance",json!(distance))?;
                e.set_json(data,"dof.aperture_fstop",json!(fstop))?;
                object
            };
            if action==Some("ADD_MARKER") {
                let frame=e.value(scene)?.int("r.cfra") as i32;
                let marker_name=e.value(object)?.id_name().to_owned();
                let marker=e.timeline_marker_new(scene,&marker_name,frame)?;
                e.set_ptr(marker,"camera",Some(object))?;
            }
            Ok(())
        })?;
    }
    let Data::CaptureReview {lock,dof:review_dof,..}=&mut state.data else {return Ok(CANCELLED);};
    *review_dof=[if dof {1.}else{0.},distance,fstop];
    e.screen_fields(&[(space,&[Field::Float("lens",lens)]),(rv,&[Field::Int("viewlock",*lock|1)])])?;
    e.screen_set_modal(region,Some(state));
    put(e,t,rv,ScreenViewStart{quat:nav::components(orientation.conjugate()),
        offset:(-Vec3::from_array(location)).to_array(),dist:0.,perspective:2,axis:0,roll:0})?;
    Ok(if phase(t)=="BEGIN" {"RUNNING_MODAL"}else{"PASS_THROUGH"})
}

pub(super) fn smooth_time(event:&Value,duration:f32,elapsed:&mut f32)->(bool,f32) {
    *elapsed=scalar(event,"elapsed",*elapsed+scalar(event,"time_delta",0.).max(0.)).max(*elapsed);
    let t=(*elapsed/duration).clamp(0.,1.);
    (t==1.,t*t*(3.-2.*t))
}

pub(super) fn smooth(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t) else {return Ok("PASS_THROUGH");};
    let region=region(e,t)?;
    let (_,rv)=nav::require(e,t)?;
    let id="view3d.smoothview";
    if let Some(target)=event.get("target_view") {
        let from=initial(e,rv)?;
        let to=ScreenViewStart {
            quat:vector(target,"quaternion").map(|rows|nav::components(nav::quat(rows))).unwrap_or(from.quat),
            offset:vector(target,"offset").unwrap_or(from.offset),
            dist:scalar(target,"distance",from.dist).max(f32::MIN_POSITIVE),
            perspective:target.get("perspective").and_then(Value::as_i64).filter(|x|(0..=2).contains(x)).unwrap_or(from.perspective),
            axis:target.get("axis").and_then(Value::as_i64).filter(|x|(0..=6).contains(x)).unwrap_or(from.axis),
            roll:target.get("roll").and_then(Value::as_i64).filter(|x|(0..=3).contains(x)).unwrap_or(from.roll),
        };
        let duration=scalar(event,"duration",0.);
        if e.screen_modal(region).is_some_and(|s|s.operator!=id) {return Ok(CANCELLED);}
        if duration<=0. {
            e.screen_set_modal(region,None);
            return put(e,t,rv,to);
        }
        e.screen_set_modal(region,Some(ScreenModal {operator:id,initial_pixel:[0.;2],pixel:[0.;2],
            data:Data::Smooth3d {from,to,duration,elapsed:0.}}));
        return Ok(FINISHED);
    }
    let Some(mut state)=e.screen_modal(region).filter(|s|s.operator==id).cloned() else {return Ok("PASS_THROUGH");};
    let Data::Smooth3d {from,to,duration,elapsed}=&mut state.data else {return Ok("PASS_THROUGH");};
    if phase(t)=="CANCEL" {
        put(e,t,rv,*from)?;
        e.screen_set_modal(region,None);
        return Ok(CANCELLED);
    }
    let confirm=phase(t)=="CONFIRM";
    if !confirm && event.get("type").and_then(Value::as_str)!=Some("TIMER1") {return Ok("PASS_THROUGH");}
    let (done,a)=smooth_time(event,*duration,elapsed);
    let next=if done||confirm {*to}else{
        ScreenViewStart {
            quat:nav::components(nav::quat(from.quat).slerp(nav::quat(to.quat),a)),
            offset:Vec3::from_array(from.offset).lerp(Vec3::from_array(to.offset),a).to_array(),
            dist:from.dist+(to.dist-from.dist)*a,
            axis:0,
            ..*from
        }
    };
    put(e,t,rv,next)?;
    e.screen_set_modal(region,(!(done||confirm)).then_some(state));
    Ok(FINISHED)
}

pub(super) fn ndof<const MODE:u8>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t).filter(|ev|ev.get("type").and_then(Value::as_str)==Some("NDOF_MOTION")) else {return Ok(CANCELLED);};
    let (space,rv)=nav::require(e,t)?;
    let progress=event.get("progress").and_then(Value::as_str);
    if matches!(progress,Some("FINISHING")) {
        return nav::view_edit(e,t,rv,&[Field::Float("ndof_rot_angle",0.)]);
    }
    let mut current=initial(e,rv)?;
    let flags=nav::lock(e.value(rv)?);
    let dt=scalar(event,"time_delta",0.).max(0.);
    let (pref,mode,translation_sensitivity,rotation_sensitivity,deadzone)=e.with_user_preferences(|p|{
        let root=p.root();
        Ok((p.int(root,"ndof_flag").unwrap_or((1<<2)|(7<<3)|(1<<16)),
            if MODE==3 {1}else{p.int(root,"ndof_navigation_mode").unwrap_or(0)},
            p.float(root,"ndof_translation_sensitivity").unwrap_or(4.),
            p.float(root,"ndof_rotation_sensitivity").unwrap_or(4.),
            p.float(root,"ndof_deadzone").unwrap_or(0.)))
    })?;
    let axes=|name,base:i64,sensitivity:f32|{
        let mut v=vector::<3>(event,name).unwrap_or_default();
        if Vec3::from_array(v).length_squared()<deadzone*deadzone {v=[0.;3];}
        let mode_sign=if mode==0 {-1.}else{1.};
        let mut sign=std::array::from_fn::<_,3,_>(|i|if pref&(1<<(base+i as i64))!=0 {-mode_sign}else{mode_sign});
        if pref&(1<<7)!=0 {v.swap(1,2);sign[1]=-sign[1];}
        let gain=if flag(event,"scaled") {1.}else{sensitivity};
        Vec3::from_array(std::array::from_fn(|i|v[i]*sign[i]*gain*dt))
    };
    let mut motion=axes("translation",12,translation_sensitivity);
    let rotate=axes("rotation",9,rotation_sensitivity);
    let q=nav::quat(current.quat);
    let camera_lock=current.perspective==2&&e.value(space)?.int("flag2")&(1<<5)!=0;
    let camera_nav=current.perspective==2&&!camera_lock&&pref&(1<<16)!=0&&MODE!=0;
    let orthographic=current.perspective==0;
    if camera_nav {
        let raw=e.value(rv)?;
        let shift=[raw.float("camdx")+motion.x*0.2,raw.float("camdy")+motion.y*0.2];
        let zoom=(raw.float("camzoom")-motion.z*30.).clamp(-30.,600.);
        return nav::view_edit(e,t,rv,&[Field::Float("camdx",shift[0]),Field::Float("camdy",shift[1]),Field::Float("camzoom",zoom)]);
    }
    let orbit=mode==0||flags&8!=0;
    let zoom=flags&16==0&&pref&(1<<4)!=0&&(orthographic||MODE!=0&&MODE!=2&&orbit);
    let pan=flags&8==0&&pref&(1<<3)!=0&&(MODE!=0||flags&1!=0);
    let rotate=if MODE!=2&&flags&1==0&&pref&(1<<5)!=0 {rotate}else{Vec3::ZERO};
    if MODE==2&&!zoom&&(!pan||motion==Vec3::ZERO) {return Ok(CANCELLED);}
    let camera=if camera_lock {
        let viewport=Viewport::from_context(e,t)?;
        viewport.camera.map(|h| {
            let (_,orientation,position)=viewport.inverse_view.to_scale_rotation_translation();
            camera_controller(e,h,Mat4::from_rotation_translation(orientation,position)).map(|s|(s,orientation,position))
        }).transpose()?
    }else{None};
    let (before,eye)=camera.as_ref().map(|(_,q,p)|(*q,*p))
        .unwrap_or_else(||(q.conjugate(),-Vec3::from_array(current.offset)+q.conjugate()*Vec3::Z*current.dist));
    let orientation=if rotate==Vec3::ZERO {before}else if pref&(1<<2)!=0||mode==2 {
        let turn_sign=if (before*Vec3::Y).z<0. {-1.}else{1.};
        (Quat::from_rotation_z(-rotate.y*turn_sign)*before*Quat::from_rotation_x(-rotate.x)).normalize()
    }else{(before*Quat::from_scaled_axis(-rotate)).normalize()};
    if rotate!=Vec3::ZERO {current.axis=0;}
    let mut target=Vec3::from_array(current.offset);
    if !orbit&&rotate!=Vec3::ZERO || camera.is_some() {target=-eye+orientation*Vec3::Z*current.dist;}
    if zoom {
        current.dist=(current.dist*(1.+motion.z)).max(f32::MIN_POSITIVE);
        motion.z=0.;
    }
    if pan {
        let mut world=orientation*motion;
        if mode==2 {
            let view_z=orientation*Vec3::Z;
            if view_z.z.abs()>0.98 {world=orientation*Vec3::new(motion.x,-motion.z,motion.y);}
            else {world=orientation*Vec3::new(motion.x,0.,motion.z);world.z=motion.y*view_z.z.signum();}
        }
        target-=world*current.dist.max(f32::MIN_POSITIVE);
    }
    let (orientation,target)=if let Some((mut camera,_,_))=camera {
        let (orientation,eye)=camera_update(e,&mut camera,orientation,-target+orientation*Vec3::Z*current.dist)?;
        (orientation,-eye+orientation*Vec3::Z*current.dist)
    }else{(orientation,target)};
    current.quat=nav::components(orientation.conjugate());
    current.offset=target.to_array();
    put(e,t,rv,current)
}

fn surface(e:&NativeEngine,t:&Targets,v:&Viewport,pixel:Vec2,reference:Vec3)->Rna<[f32;3]> {
    Ok(super::selection::ray(e,t,v,pixel)?.map_or_else(||v.world_at(pixel,reference).to_array(),|h|h.position))
}
pub(super) fn ruler(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=event(t) else {return Ok(CANCELLED);};
    let region=region(e,t)?;
    let (space,rv)=nav::require(e,t)?;
    if e.value(space)?.int("gizmo_flag")&3!=0 {return Ok(CANCELLED);}
    let scene=t.scene(e)?;
    let view=Viewport::from_context(e,t)?;
    let pixel=event_point(t,false).unwrap_or_default();
    let mut state=if phase(t)=="BEGIN" {
        if e.screen_modal(region).is_some() {return Ok(CANCELLED);}
        let frame=e.value(scene)?.int("r.cfra") as i32;
        let rulers=e.screen_frame_rulers(scene,frame);
        let index=event.get("ruler_index").and_then(Value::as_u64).and_then(|i|usize::try_from(i).ok()).filter(|&i|i<rulers.len());
        let original=index.map(|i|rulers[i]);
        let previous_active=rulers.iter().position(|r|r.active);
        let point=event.get("point_index").and_then(Value::as_u64).filter(|&n|n<=2).unwrap_or(2) as usize;
        let position=surface(e,t,&view,pixel,-Vec3::from_array(e.value(rv)?.floats("ofs")))?;
        let index=index.unwrap_or(rulers.len());
        e.screen_edit_rulers(scene,frame,|rulers|{
            for r in rulers.iter_mut() {r.active=false;}
            if let Some(r)=rulers.get_mut(index) {
                r.active=true;
                if point==1 {r.is_angle=true;}
                r.points[point]=position;
            }else{rulers.push(ScreenRuler {points:[position;3],is_angle:false,active:true});}
        });
        ScreenModal {operator:"view3d.ruler_add",initial_pixel:pixel.to_array(),pixel:pixel.to_array(),
            data:Data::Ruler {scene,frame,index,point,original,previous_active}}
    }else{
        let Some(state)=e.screen_modal(region).filter(|s|s.operator=="view3d.ruler_add").cloned() else {return Ok(CANCELLED);};
        state
    };
    let Data::Ruler {scene,frame,index,point,original,previous_active}=state.data else {return Ok(CANCELLED);};
    if phase(t)=="CANCEL" {
        e.screen_edit_rulers(scene,frame,|rulers|{
            if let Some(r)=rulers.get_mut(index) {
                if let Some(original)=original {*r=original;}else{rulers.remove(index);}
            }
            for (i,ruler) in rulers.iter_mut().enumerate() {ruler.active=previous_active==Some(i);}
        });
        e.screen_set_modal(region,None);
        return Ok(CANCELLED);
    }
    if phase(t)!="BEGIN" {
        let Some(old)=e.screen_frame_rulers(scene,frame).get(index).map(|r|Vec3::from_array(r.points[point])) else {return Ok(CANCELLED);};
        let pos=if flag(event,"snap") {surface(e,t,&view,pixel,old)?}else{view.world_at(pixel,old).to_array()};
        e.screen_edit_rulers(scene,frame,|rulers|rulers[index].points[point]=pos);
    }
    if phase(t)=="CONFIRM" {
        e.screen_save_rulers(scene,frame)?;
        e.screen_set_modal(region,None);
        return Ok(FINISHED);
    }
    state.pixel=pixel.to_array();
    state.data=Data::Ruler {scene,frame,index,point,original,previous_active};
    e.screen_set_modal(region,Some(state));
    Ok(if phase(t)=="BEGIN" {FINISHED}else{"RUNNING_MODAL"})
}

pub(super) fn ruler_remove(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let (space,_)=nav::require(e,t)?;
    if e.value(space)?.int("gizmo_flag")&3!=0 {return Ok("PASS_THROUGH");}
    let scene=t.scene(e)?;
    let frame=e.value(scene)?.int("r.cfra") as i32;
    let rulers=e.screen_frame_rulers(scene,frame);
    let hit=event(t).and_then(|ev|ev.get("ruler_index")).and_then(Value::as_u64)
        .and_then(|i|usize::try_from(i).ok()).filter(|&i|i<rulers.len());
    let Some(index)=hit.or_else(||rulers.iter().position(|r|r.active)) else {return Ok("PASS_THROUGH");};
    let angle_point=event(t).and_then(|event|event.get("point_index")).and_then(Value::as_u64)==Some(1);
    e.screen_edit_rulers(scene,frame,|rulers|{
        if rulers[index].is_angle&&angle_point {rulers[index].is_angle=false;}else{rulers.remove(index);}
    });
    e.screen_save_rulers(scene,frame)?;
    Ok(FINISHED)
}
