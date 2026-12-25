use super::data_blocks::{operator_bool, operator_string};
use super::*;

macro_rules! op {
    ($id:literal,$poll:expr,$run:expr $(,$key:literal)*) => { Op{id:concat!("mask.",$id),keys:&[$($key),*],poll:$poll,run:$run} };
}

pub(super) const OPS: &[Op]=&[
    op!("cyclic_toggle",has_mask,run::<0>),
    op!("delete",has_mask,run::<1>,"confirm"),
    op!("duplicate",has_mask,run::<2>),
    op!("duplicate_move",has_mask,run::<3>,"MASK_OT_duplicate","TRANSFORM_OT_translate"),
    op!("handle_type_set",has_mask,run::<4>,"type"),
    op!("hide_view_set",has_mask,run::<5>,"unselected"),
    op!("layer_new",has_mask,run::<6>,"name"),
    op!("layer_remove",active_mask_layer,run::<7>),
    op!("move_to_layer",has_mask,move_to_layer,"target_layer_name","add_new_layer"),
    op!("primitive_circle_add",mask_editor,primitive::<true>,"size","location"),
    op!("primitive_square_add",mask_editor,primitive::<false>,"size","location"),
    op!("select_all",has_mask,run::<8>,"action"),
    op!("select_less",has_mask,run::<9>),
    op!("select_linked",has_mask,run::<10>),
    op!("select_more",has_mask,run::<11>),
    op!("switch_direction",has_mask,run::<12>),
];

fn mask_editor(e: &NativeEngine,t: &Targets,_: &str)->bool {
    t.area_space(e).is_some_and(|(ty,h)|matches!(ty,6|20)&&e.value(h).is_ok_and(|v|v.field("mask_info.mask").is_some()))
}
fn mask(e: &NativeEngine,t: &Targets)->Rna<Handle> {
    t.mask.or(t.area_space(e).map(|(_,h)|e.ptr(h,"mask")).transpose()?.flatten()).ok_or_else(||ShimError::missing("no active mask"))
}
fn has_mask(e:&NativeEngine,t:&Targets,mode:&str)->bool { mask_editor(e,t,mode)&&mask(e,t).is_ok() }
fn active_layer(e:&NativeEngine,m:Handle)->Rna<Option<Handle>> {
    let i=e.value(m)?.int("masklay_act");
    if i<0 {return Ok(None);}
    Ok(e.collection_items(m,"layers")?.get(i as usize).copied())
}
fn active_mask_layer(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    has_mask(e,t,mode)&&mask(e,t).and_then(|h|active_layer(e,h)).is_ok_and(|x|x.is_some())
}
fn choice<'a>(k:&'a Map<String,Value>,key:&str,default:&'a str,values:&[&str])->Rna<&'a str> {
    let value=operator_string(k,key,default)?;
    if values.contains(&value){Ok(value)}else{Err(ShimError::value(format!("invalid {key:?}={value:?}")))}
}
fn run<const N:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let m=mask(e,t)?;
    let mut delta=[0.;2];
    let (action,option)=match N{
        0=>("cyclic",""),
        1=>{operator_bool(k,"confirm",true)?;("delete","")},
        2=>("duplicate",""),
        3=>{
            for (key,group) in k {
                let Some(items)=group.as_object() else{return Err(ShimError::value(format!("'{key}' expects an object")));};
                for (prop,v) in items {
                    if key!="TRANSFORM_OT_translate"||prop!="value" {return Err(ShimError::unsupported(format!("'{key}.{prop}'={v} is not supported")));}
                    let a=v.as_array().filter(|a|a.len()==3).ok_or_else(||ShimError::value("'TRANSFORM_OT_translate.value' expects three numbers"))?;
                    for (x,n) in delta.iter_mut().zip(a){*x=n.as_f64().map(|n|n as f32).filter(|n|n.is_finite()).ok_or_else(||ShimError::value("invalid 'TRANSFORM_OT_translate.value'"))?;}
                    if a[2].as_f64()!=Some(0.){return Err(ShimError::unsupported(format!("'TRANSFORM_OT_translate.value'={v} cannot move out of the mask plane")));}
                }
            }
            ("duplicate","")
        }
        4=>("handles",choice(k,"type","AUTO",&["AUTO","VECTOR","ALIGNED","ALIGNED_DOUBLESIDE","FREE"])?),
        5=>("hide",if operator_bool(k,"unselected",false)?{"UNSELECTED"}else{"SELECTED"}),
        6=>{
            e.vse_mask_child(m,operator_string(k,"name","")?)?;
            let count=e.value(m)?.int("masklay_tot");
            e.vse_mask_set_active_layer(m,count-1)?;
            return Ok("FINISHED");
        }
        7=>{
            let l=active_layer(e,m)?.ok_or_else(||ShimError::missing("no active mask layer"))?;
            e.vse_mask_remove(m,l)?;
            return Ok("FINISHED");
        }
        8=>("selection",choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?),
        9=>("selection","LESS"),
        10=>("selection","LINKED"),
        11=>("selection","MORE"),
        _=>("reverse",""),
    };
    e.vse_mask_batch(m,action,option,delta)?;
    Ok("FINISHED")
}
fn move_to_layer(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let m=mask(e,t)?;
    let name=operator_string(k,"target_layer_name","")?;
    let target=if operator_bool(k,"add_new_layer",false)?{e.vse_mask_child(m,name)?}else{
        e.collection_items(m,"layers")?.into_iter().find(|&h|e.value(h).is_ok_and(|v|v.string("name")==name))
            .ok_or_else(||ShimError::missing(format!("'target_layer_name'={name:?} was not found")))?
    };
    e.vse_mask_move_to_layer(m,target)?;
    Ok("FINISHED")
}

fn primitive<const CIRCLE:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let (_,space)=t.area_space(e).ok_or_else(||ShimError::missing("no mask editor"))?;
    let size=k.get("size").map(|v|v.as_f64().filter(|x|x.is_finite()).ok_or_else(||ShimError::value("invalid 'size'"))).transpose()?.unwrap_or(100.);
    let mut center=[0.;2];
    if let Some(v)=k.get("location"){
        let parts=v.as_array().filter(|x|x.len()==2).ok_or_else(||ShimError::value("'location' expects two numbers"))?;
        for (a,b) in center.iter_mut().zip(parts){*a=b.as_f64().map(|v|v as f32).filter(|v|v.is_finite()).ok_or_else(||ShimError::value("invalid 'location'"))?;}
    }
    let image=e.ptr(space,"image")?;
    let [w,h]=if let Some(img)=image{
        if let Ok(pixels)=e.image_pixels(img){[pixels.width as f32,pixels.height as f32]}else{
            let v=e.value(img)?;
            [v.int("gen_x").max(1) as f32,v.int("gen_y").max(1) as f32]
        }
    }else{[256.,256.]};
    let scale=w.max(h);
    center=[(center[0]+(scale-w)*0.5)/scale,(center[1]+(scale-h)*0.5)/scale];
    let radius=(size.clamp(0.,100000.) as i32) as f32/(2.*scale);
    let m=match mask(e,t){Ok(h)=>h,Err(_)=>{let h=e.vse_mask_new("")?;e.vse_mask_editor_assign(space,h)?;h}};
    e.vse_mask_add_primitive(m,center,radius,CIRCLE)?;
    Ok("FINISHED")
}
