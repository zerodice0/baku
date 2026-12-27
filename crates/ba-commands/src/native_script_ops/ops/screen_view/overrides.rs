use super::*;
use super::super::data_blocks::operator_bool;
use ba_blend::linker::Mode;

fn path<'a>(e:&NativeEngine,t:&'a Targets)->Rna<Option<(Handle,String,i32)>> {
    let Some((h,p,index))=super::buttons::button(t) else {return Ok(None);};
    let (id,path)=e.editor_button_path(h,p)?;
    Ok(Some((id,path,index)))
}
pub(super) fn property_poll<const ADD:bool>(e:&NativeEngine,t:&Targets,_:&str)->bool {
    path(e,t).is_ok_and(|v|v.is_some_and(|(id,path,index)|e.library_override_property_status(id,&path,index)
        .is_ok_and(|(add,remove)|if ADD {add}else{remove})))
}
pub(super) fn property<const ADD:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((id,path,index))=path(e,t)? else {return Ok(CANCELLED);};
    let index=if operator_bool(k,"all",true)? {-1}else{index};
    let changed=e.transaction(|e|e.library_override_edit_property(id,&path,index,ADD))?;
    Ok(if changed {FINISHED}else{CANCELLED})
}
fn template<'a>(e:&NativeEngine,t:&'a Targets)->Rna<Option<(Handle,&'a str,Handle)>> {
    let Some((owner,p,_))=super::buttons::button(t) else {return Ok(None);};
    if !e.operator_path_is_pointer(owner,p) {return Ok(None);}
    Ok(e.operator_path_pointer(owner,p)?.map(|id|(owner,p,id)))
}
pub(super) fn template_poll<const MAKE:bool>(e:&NativeEngine,t:&Targets,_:&str)->bool {
    template(e,t).is_ok_and(|target|target.is_some_and(|(_,_,id)|e.value(id).is_ok_and(|v|
        v.ptr("id.packedfile")==0&&(v.ptr("id.override_library")!=0 || MAKE&&v.ptr("id.lib")!=0))))
}
pub(super) fn template_make(run:&mut Run<'_>,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((pointer,path,source))=template(run.engine,t)? else {return Ok(CANCELLED);};
    let jail=run.jail.clone();
    let max_array_length=run.max_array_length;
    let max_heap_bytes=run.max_heap_bytes;
    run.engine.transaction(|e| {
        let value=e.value(source)?;
        if value.ptr("id.override_library")!=0 {return e.library_override_editable(source);}
        if value.ptr("id.lib")==0 {return Err(ShimError::value("expected a linked library ID"));}
        let local=if let Some(local)=e.outliner_override_for_reference(source) {local}else{
            let mut reader=|path:&str|jail.read_bytes("read_bytes",path,0,None,max_array_length,max_heap_bytes)
                .map_err(|error|ShimError::value(error.message));
            e.library_derive(source,Mode::Override,false,false,false,&mut reader)?
        };
        e.library_override_editable(local)?;
        if e.operator_path_pointer(pointer,path)?!=Some(local) {e.operator_path_set_pointer(pointer,path,local)?;}
        if matches!(e.kind(local)?,Kind::Object|Kind::Collection) {e.library_place_override(local)?;}
        e.record_override_operations(false)?;
        Ok(())
    })?;
    Ok(FINISHED)
}
pub(super) fn template_reset<const CLEAR:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some((_,_,id))=template(e,t)? else {return Ok(CANCELLED);};
    e.transaction(|e|if CLEAR {e.clear_object_library_override(id)}else{e.reset_object_library_override(id,false)})?;
    Ok(FINISHED)
}
