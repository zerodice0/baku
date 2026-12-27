use super::*;
use super::modal::{event,phase};
use super::super::data_blocks::operator_bool;
use ba_core::dom::screen_session::{ScreenModal,ScreenModalData};

pub(super) fn poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    super::navigation::view_poll(e,t,mode) && super::navigation::space(e,t)
        .and_then(|s|e.value(s).ok()).is_some_and(|v|v.int("gizmo_flag")&3==0)
}
fn identifier(t:&Targets)->Option<&str> {
    event(t)?.get("gizmo")?.as_str().filter(|id|!id.is_empty())
}
pub(super) fn select(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let (Some(region),Some(id))=(t.region,identifier(t)) else {return Ok("CANCELLED|PASS_THROUGH");};
    e.screen_select_gizmo(region,id,operator_bool(k,"extend",false)?,operator_bool(k,"deselect",false)?,operator_bool(k,"toggle",false)?);
    Ok(FINISHED)
}
pub(super) fn tweak(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let (Some(region),Some(event))=(t.region,event(t)) else {return Ok("PASS_THROUGH");};
    let pixel=event_point(t,false).unwrap_or_default().to_array();
    if phase(t)=="BEGIN" {
        let Some(id)=identifier(t) else {return Ok("PASS_THROUGH");};
        if e.screen_modal(region).is_some() {return Ok(CANCELLED);}
        let (Some(target),Some(path))=(t.member("gizmo_pointer"),event.get("property").and_then(Value::as_str)) else {
            return Ok("PASS_THROUGH");
        };
        let original=e.operator_path_get(target,path)?;
        e.editor_undo_ensure_baseline()?;
        e.screen_set_modal(region,Some(ScreenModal {operator:"gizmogroup.gizmo_tweak",initial_pixel:pixel,pixel,
            data:ScreenModalData::Gizmo {id:id.to_owned(),target,path:path.to_owned(),original,applied:false}}));
        return Ok("RUNNING_MODAL");
    }
    let Some(mut state)=e.screen_modal(region).filter(|s|s.operator=="gizmogroup.gizmo_tweak").cloned() else {return Ok(CANCELLED);};
    let ScreenModalData::Gizmo {target,path,original,applied,..}=&mut state.data else {return Ok(CANCELLED);};
    if phase(t)=="CANCEL" {
        if *applied {e.operator_path_set(*target,path,std::mem::take(original))?;}
        e.screen_set_modal(region,None);
        return Ok(CANCELLED);
    }
    if let Some(value)=event.get("value") {e.operator_path_set(*target,path,value.clone())?;*applied=true;}
    if phase(t)=="CONFIRM" {
        let result=if *applied {FINISHED}else{CANCELLED};
        let applied=*applied;
        e.screen_set_modal(region,None);
        if applied {e.editor_undo_push()?;}
        return Ok(result);
    }
    state.pixel=pixel;
    e.screen_set_modal(region,Some(state));
    Ok("RUNNING_MODAL")
}
