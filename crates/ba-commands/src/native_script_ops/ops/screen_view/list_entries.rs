use super::*;
use super::super::data_blocks::operator_string;
use ba_core::dom::{ListEntryEdit,RegisteredProperty};
use std::borrow::Cow;

fn root(e:&NativeEngine,t:&Targets,name:&str)->Rna<Handle> {
    if let Some(h)=t.member(name) {return Ok(h);}
    match name {
        "scene"=>t.scene(e),
        "object"|"active_object"=>t.active(e).ok_or_else(||ShimError::missing("active object")),
        "window"=>super::layout::window(e,t).ok_or_else(||ShimError::missing("window")),
        "screen"=>super::layout::screen(e,t).ok_or_else(||ShimError::missing("screen")),
        "view_layer"=>super::selection::layer(e,t),
        "area"=>t.area.ok_or_else(||ShimError::missing("area")),
        "region"=>t.region.ok_or_else(||ShimError::missing("region")),
        "space_data"=>t.area_space(e).map(|(_,h)|h).ok_or_else(||ShimError::missing("space data")),
        _=>e.resolve(name),
    }
}

fn property<'a>(e:&NativeEngine,t:&Targets,path:&'a str,explicit:&str)->Rna<(Handle,Cow<'a,str>,bool)> {
    let invalid=||ShimError::value("expected a collection or index RNA path in context");
    let (owner,name,custom)=if let Some(split)=path.rfind("[\"").filter(|_|path.ends_with("\"]")) {
        let name:String=serde_json::from_str(&path[split+1..path.len()-1]).map_err(|_|invalid())?;
        (&path[..split],Cow::Owned(name),true)
    }else if let Some((owner,name))=path.rsplit_once('.') {(owner,Cow::Borrowed(name),false)}else{
        if let Some(owner)=t.member(explicit) {return Ok((owner,Cow::Borrowed(path),false));}
        return Err(invalid());
    };
    if name.is_empty() {return Err(invalid());}
    let at=owner.find(['.','[']).unwrap_or(owner.len());
    let base=root(e,t,&owner[..at])?;
    let handle=if at==owner.len() {base}else{
        let suffix=owner[at..].strip_prefix('.').unwrap_or(&owner[at..]);
        if let Some(h)=e.operator_path_pointer(base,suffix).ok().flatten().or_else(||e.resolve(owner).ok()) {h}
        else {
            suffix.split('.').try_fold(base,|group,field|e.ui_list_group(group,field)?.ok_or_else(invalid))?
        }
    };
    Ok((handle,name,custom))
}

pub(super) fn list_entry<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let list_path=operator_string(k,"list_path","")?;
    let index_path=operator_string(k,"active_index_path","")?;
    if list_path.is_empty()||index_path.is_empty() {return Ok(CANCELLED);}
    let (owner,list,_)=property(e,t,list_path,"ui_list_owner")?;
    let (index_owner,index,custom)=property(e,t,index_path,"ui_list_index_owner")?;
    let nested=e.ui_list_group_index(index_owner,&index)?;
    let sys=if custom||nested.is_some() {None}else{e.system_idprop_get(index_owner,&index)?};
    let active=if let Some(n)=nested {Some(n)}
        else if let Some(v)=&sys {v.as_i64()}
        else if custom {e.idprop_get(index_owner,&index).ok().and_then(|v|v.as_i64())}
        else {e.operator_path_get(index_owner,&index).ok().and_then(|v|v.as_i64())};
    let Some(active)=active else {return Err(ShimError::value("active index path must name an integer RNA property"));};
    let len=e.ui_list_property_len(owner,&list)?;
    let initialize=len.is_none()&&MODE==0&&t.member("ui_list_owner")==Some(owner);
    let Some(len)=len.or(initialize.then_some(0)) else {return Ok(CANCELLED);};
    let (op,next)=match MODE {
        0=>{
            let to=active.saturating_add(1).clamp(0,len as i64) as usize;
            (ListEntryEdit::Insert(to),to as i64)
        }
        _=>{
            let Some(from)=usize::try_from(active).ok().filter(|&i|i<len) else {return Ok(CANCELLED);};
            if MODE==1 {
                (ListEntryEdit::Remove(from),active.min(len as i64-2))
            }else{
                let delta=if choice(k,"direction","UP",&["UP","DOWN"])?=="UP" {-1}else{1};
                let next=(active+delta).rem_euclid(len as i64);
                (ListEntryEdit::Move {from,to:next as usize},next)
            }
        }
    };
    e.transaction(|e|{
        e.ui_list_edit_property(owner,&list,op,initialize)?;
        if nested.is_some() {
            e.ui_list_set_group_index(index_owner,&index,next)?;
        }else if sys.is_some() {
            let next=i32::try_from(next).map_err(|_|ShimError::range("active list index"))?;
            e.system_idprops_set(index_owner,&[(&index,RegisteredProperty::Int(next))])?;
        }else if custom {e.idprop_set(index_owner,&index,json!(next))?;}
        else {e.operator_path_set(index_owner,&index,json!(next))?;}
        Ok(FINISHED)
    })
}
