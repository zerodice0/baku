use super::*;

pub(super) fn scene_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.area_space(e).is_some_and(|(kind,_)|kind==1)
}
pub(super) fn create_poll(_: &NativeEngine,t:&Targets,_:&str)->bool {t.area.is_some()}
pub(super) fn delete_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.area.is_some() && t.scene(e).and_then(|scene|e.can_delete_transform_orientation(scene)).unwrap_or(false)
}

fn name<'a>(k:&'a Kw,key:&str,default:&'a str)->Rna<&'a str> {
    k.get(key).map_or(Ok(default),|v|v.as_str().ok_or_else(||ShimError::value(format!("'{key}={v}' expects an orientation name"))))
}

pub(super) fn create(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    unsupported(k,"use_view",json!(false))?;
    let use_after=flag(k,"use")?;
    if use_after && !scene_poll(e,t,"") {
        return Err(ShimError::unsupported("'use=true' requires a 3D View area"));
    }
    let Some(object)=t.active(e) else {return CANCELLED;};
    let mode=e.value(object)?.int("mode");
    if mode!=0 {return Err(ShimError::unsupported(format!("'use_view=false' for object mode flags {mode} requires a selection-derived frame")));}
    let fixed=name(k,"name","")?;
    let fixed=if fixed.is_empty(){
        std::borrow::Cow::Owned(e.value(object)?.string("id.name").get(2..).unwrap_or("Space").to_owned())
    }else{std::borrow::Cow::Borrowed(fixed)};
    if ["GLOBAL","LOCAL","NORMAL","VIEW","GIMBAL","CURSOR","PARENT","DEFAULT"].contains(&fixed.as_ref()) {
        return Err(ShimError::unsupported(format!("'name={fixed}' conflicts with a built-in orientation")));
    }
    let scene=t.scene(e)?;
    let mat=object_frame(e,object)?.to_cols_array().map(|v|v as f32);
    e.create_transform_orientation(scene,&fixed,&mat,flag(k,"overwrite")?,use_after)?;
    FINISHED
}

pub(super) fn select(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let orientation=name(k,"orientation","GLOBAL")?;
    e.apidata_orientation(t.scene(e)?,0,Some(orientation)).map_err(|err|{
        if err.message=="unknown transform orientation" {ShimError::value(format!("unknown 'orientation={orientation}'"))}else{err}
    })?;
    FINISHED
}

pub(super) fn delete(e:&mut NativeEngine,t:&Targets)->Rna<&'static str> {
    e.delete_transform_orientation(t.scene(e)?)?;
    FINISHED
}
