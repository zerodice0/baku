use super::*;

fn list(e:&NativeEngine,h:Handle)->Rna<Vec<Handle>>{e.collection_items(h,"modifiers")}
fn find(e:&NativeEngine,mods:&[Handle],name:&str,default_active:bool)->Option<usize>{
    mods.iter().position(|&h|e.value(h).is_ok_and(|v|if name.is_empty()&&default_active {v.int("modifier.flag")&4!=0}else{v.string("modifier.name")==name}))
}
pub(super) fn menu(_: &mut NativeEngine,_:&Map<String,Value>,_:&Targets,_:&mut Vec<String>)->Rna<&'static str>{Ok("INTERFACE")}
pub(super) fn remove(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    let Some(i)=find(e,&mods,operator_string(p,"name","Name")?,false)else{return Ok(CANCELLED);};
    e.vse_modifier_remove(h,mods[i])?;Ok(FINISHED)
}
pub(super) fn move_step(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    let Some(i)=find(e,&mods,operator_string(p,"name","Name")?,false)else{return Ok(CANCELLED);};
    let up=choice(p,"direction","UP",&["UP","DOWN"])?=="UP";
    let j=if up{i.saturating_sub(1)}else{(i+1).min(mods.len()-1)};
    e.vse_modifier_reorder(h,i,j)?;Ok(FINISHED)
}
pub(super) fn move_index(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    let Some(i)=find(e,&mods,operator_string(p,"modifier","")?,false)else{return Ok(CANCELLED);};
    let j=operator_int(p,"index",0)?.max(0) as usize;
    Ok(if e.vse_modifier_reorder(h,i,j)?{FINISHED}else{CANCELLED})
}
pub(super) fn set_active(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    let selected=find(e,&mods,operator_string(p,"modifier","")?,false).map(|i|mods[i]);
    e.vse_modifier_select(h,selected)?;Ok(FINISHED)
}
pub(super) fn duplicate(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    let Some(i)=find(e,&mods,operator_string(p,"modifier","")?,true)else{return Ok(CANCELLED);};
    e.vse_modifier_clone(h,h,Some(mods[i]),false,true)?;Ok(FINISHED)
}
pub(super) fn copy(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    if mods.is_empty(){return Ok(CANCELLED);}
    let name=operator_string(p,"modifier","")?;
    let one=if name.is_empty(){None}else{let Some(i)=find(e,&mods,name,false)else{return Ok(CANCELLED);};Some(mods[i])};
    let replace=choice(p,"type","REPLACE",&["REPLACE","APPEND"])?=="REPLACE";
    let sound=e.value(h)?.int("type")==4;
    for s in strips(e,t)?.into_iter().filter(|s|s.selected()&&s.h!=h&&(s.ty==4)==sound){e.vse_modifier_clone(h,s.h,one,replace,one.is_some())?;}
    Ok(FINISHED)
}
pub(super) fn equalizer(e:&mut NativeEngine,p:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let Some(h)=active(e,t)?else{return Ok(CANCELLED);};let mods=list(e,h)?;
    let Some(i)=find(e,&mods,operator_string(p,"name","Name")?,false)else{return Ok(CANCELLED);};
    if e.value(mods[i])?.int("modifier.type")!=8{return Ok(CANCELLED);}
    let bands:&[[f32;2]]=match choice(p,"graphs","SIMPLE",&["SIMPLE","DOUBLE","TRIPLE"])?{
        "DOUBLE"=>&[[30.,2000.],[2000.1,20000.]],"TRIPLE"=>&[[30.,1000.],[1000.1,5000.],[5000.1,20000.]],_=>&[[30.,20000.]],
    };
    e.vse_modifier_equalizer(mods[i],bands)?;Ok(FINISHED)
}
