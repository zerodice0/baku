use super::data_blocks::{operator_bool, operator_string};
use super::*;
#[path = "mask_tools.rs"]
mod tools;

macro_rules! op {
    ($id:literal,$poll:expr,$run:expr $(,$key:literal)*) => { Op{id:concat!("mask.",$id),keys:&[$($key),*],poll:$poll,run:$run} };
}

pub(super) const OPS: &[Op]=&[
    op!("new",new_poll,new_mask,"name"),
    op!("add_vertex",visible_editor,tools::add_vertex,"location"),
    op!("add_feather_vertex",has_mask,tools::curve::<0>,"location"),
    op!("add_feather_vertex_slide",has_mask,tools::add_slide::<true>,"MASK_OT_add_feather_vertex","MASK_OT_slide_point"),
    op!("add_vertex_slide",visible_editor,tools::add_slide::<false>,"MASK_OT_add_vertex","MASK_OT_slide_point"),
    op!("copy_splines",has_mask,tools::clipboard::<false>),
    op!("feather_weight_clear",tools::visible,tools::selected::<true>),
    op!("hide_view_clear",has_mask,tools::reveal,"select"),
    op!("layer_move",tools::has_layers,tools::layer_move,"direction"),
    op!("normals_make_consistent",tools::visible,tools::selected::<false>),
    op!("parent_clear",tools::visible,tools::parent::<false>),
    op!("parent_set",tools::clip_mask_poll,tools::parent::<true>),
    op!("paste_splines",tools::can_paste,tools::clipboard::<true>),
    op!("select",tools::visible,tools::select::<0>,"extend","deselect","toggle","deselect_all","select_passthrough","location"),
    op!("select_box",tools::visible,tools::select::<1>,"xmin","xmax","ymin","ymax","wait_for_input","mode"),
    op!("select_circle",tools::visible,tools::select::<2>,"x","y","radius","wait_for_input","mode"),
    op!("select_lasso",tools::visible,tools::select::<3>,"path","mode","use_smooth_stroke","smooth_stroke_factor","smooth_stroke_radius"),
    op!("select_linked_pick",tools::visible,tools::select::<4>,"deselect"),
    op!("shape_key_clear",tools::visible,tools::shape::<1>),
    op!("shape_key_feather_reset",tools::visible,tools::shape::<2>),
    op!("shape_key_insert",tools::visible,tools::shape::<0>),
    op!("shape_key_rekey",tools::visible,tools::shape::<3>,"location","feather"),
    op!("slide_point",tools::visible,tools::curve::<2>,"slide_feather","is_new_point"),
    op!("slide_spline_curvature",tools::visible,tools::curve::<4>),
    op!("cyclic_toggle",tools::visible,run::<0>),
    op!("delete",tools::visible,run::<1>,"confirm"),
    op!("duplicate",tools::visible,run::<2>),
    op!("duplicate_move",tools::visible,duplicate_move,"MASK_OT_duplicate","TRANSFORM_OT_translate"),
    op!("handle_type_set",tools::visible,run::<4>,"type"),
    op!("hide_view_set",has_mask,run::<5>,"unselected"),
    op!("layer_new",has_mask,run::<6>,"name"),
    op!("layer_remove",has_mask,run::<7>),
    op!("move_to_layer",tools::has_layers,move_to_layer,"target_layer_name","add_new_layer"),
    op!("primitive_circle_add",visible_editor,primitive::<true>,"size","location"),
    op!("primitive_square_add",visible_editor,primitive::<false>,"size","location"),
    op!("select_all",tools::visible,run::<8>,"action"),
    op!("select_less",tools::visible,run::<9>),
    op!("select_linked",tools::visible,run::<10>),
    op!("select_more",tools::visible,run::<11>),
    op!("switch_direction",tools::visible,run::<12>),
];

fn mask_space(e:&NativeEngine,t:&Targets)->Option<Handle>{
    t.member("space_data").or_else(||t.area_space(e).map(|v|v.1))
}
fn sequencer_mask(e:&NativeEngine,t:&Targets)->Option<Handle>{
    let scene=e.value(t.scene(e).ok()?).ok()?;
    let strip=scene.follow("ed")?.follow("act_strip").filter(|s|s.int("type")==7)?;
    e.find(Kind::Mask,strip.follow("mask")?.id_name()).ok()
}
fn mask_editor(e: &NativeEngine,t: &Targets,_: &str)->bool {
    mask_space(e,t).and_then(|h|e.value(h).ok()).is_some_and(|v|{
        match v.ty(){
            "SpaceClip"=>v.int("mode")==3&&v.int("view")==0&&v.ptr("clip")!=0,
            "SpaceImage"=>v.int("mode")==2,
            "SpaceSeq"=>v.int("mainb")==1&&sequencer_mask(e,t).is_some(),
            _=>false,
        }
    })
}
fn visible_editor(e:&NativeEngine,t:&Targets,m:&str)->bool {
    mask_editor(e,t,m)&&mask_space(e,t).and_then(|s|e.value(s).ok()).is_some_and(|v|{
        v.ty()=="SpaceSeq" || v.int("mask_info.draw_flag")&4!=0 && (v.ty()!="SpaceClip"||v.int("overlay.flag")&1!=0)
    })
}
fn mask(e: &NativeEngine,t: &Targets)->Rna<Handle> {
    if let Some(h)=t.member("edit_mask").or(t.mask){return Ok(h);}
    let space=mask_space(e,t).ok_or_else(||ShimError::missing("no mask editor"))?;
    let mask=if e.value(space)?.ty()=="SpaceSeq"{sequencer_mask(e,t)}else{e.ptr(space,"mask")?};
    mask.ok_or_else(||ShimError::missing("no active mask"))
}
fn button(t:&Targets)->Option<(Handle,&str)>{
    let h=t.member("button_pointer")?;
    let prop=t.member_value("button_prop")?;
    Some((h,prop.as_str().or_else(||prop.get("identifier").and_then(Value::as_str))?))
}
fn new_poll(e:&NativeEngine,t:&Targets,m:&str)->bool{mask_editor(e,t,m)||button(t).is_some()}
fn new_mask(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=e.vse_mask_new(operator_string(k,"name","")?)?;
    if let Some((target,prop))=button(t) {e.set_ptr(target,prop,Some(h))?;}
    else {
        let space=mask_space(e,t).ok_or_else(||ShimError::missing("no mask editor"))?;
        if e.value(space)?.ty()!="SpaceSeq"{e.vse_mask_editor_assign(space,h)?;}
    }
    Ok("FINISHED")
}
fn has_mask(e:&NativeEngine,t:&Targets,mode:&str)->bool { mask_editor(e,t,mode)&&mask(e,t).is_ok() }
fn active_layer(e:&NativeEngine,m:Handle)->Rna<Option<Handle>> {
    let i=e.value(m)?.int("masklay_act");
    if i<0 {return Ok(None);}
    Ok(e.collection_items(m,"layers")?.get(i as usize).copied())
}
fn choice<'a>(k:&'a Map<String,Value>,key:&str,default:&'a str,values:&[&str])->Rna<&'a str> {
    let value=operator_string(k,key,default)?;
    if values.contains(&value){Ok(value)}else{Err(ShimError::value(format!("invalid {key:?}={value:?}")))}
}
fn duplicate_move(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,warnings:&mut Vec<String>)->Rna<&'static str>{
    let translate=super::transform::OPS.iter().find(|op|op.id=="transform.translate").unwrap();
    let mut input=Map::new();
    for (id,group) in k {
        let items=group.as_object().ok_or_else(||ShimError::rna_type(format!("'{id}' expects an object")))?;
        let keys=if id=="TRANSFORM_OT_translate"{translate.keys}else{&[]};
        if let Some(prop)=items.keys().find(|prop|!keys.contains(&prop.as_str())){
            return Err(ShimError::rna_type(format!("keyword \"{prop}\" unrecognized")));
        }
        if id=="TRANSFORM_OT_translate"{input.clone_from(items);}
    }
    for prop in ["mirror","use_proportional_edit"]{
        input.entry(prop).or_insert(Value::Bool(false));
    }
    let mask=mask(e,t)?;
    e.vse_mask_batch(mask,"duplicate","")?;
    match (translate.run)(e,&input,t,warnings)? {
        "CANCELLED"|"INTERFACE"=>Ok("FINISHED"),
        status=>Ok(status),
    }
}

fn run<const N:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let m=mask(e,t)?;
    let (action,option)=match N{
        0=>("cyclic",""),
        1=>{if operator_bool(k,"confirm",true)?&&t.invoked(){return Ok("INTERFACE");}("delete","")},
        2=>("duplicate",""),
        4=>{
            if t.invoked(){return Ok("INTERFACE");}
            ("handles",choice(k,"type","AUTO",&["AUTO","VECTOR","ALIGNED","ALIGNED_DOUBLESIDE","FREE"])?)
        },
        5=>("hide",if operator_bool(k,"unselected",false)?{"UNSELECTED"}else{"SELECTED"}),
        6=>{
            e.vse_mask_child(m,operator_string(k,"name","")?)?;
            let count=e.value(m)?.int("masklay_tot");
            e.vse_mask_set_active_layer(m,count-1)?;
            return Ok("FINISHED");
        }
        7=>{
            if let Some(l)=active_layer(e,m)?{e.vse_mask_remove(m,l)?;}
            return Ok("FINISHED");
        }
        8=>("selection",choice(k,"action","TOGGLE",&["TOGGLE","SELECT","DESELECT","INVERT"])?),
        9=>("selection","LESS"),
        10=>("selection","LINKED"),
        11=>("selection","MORE"),
        _=>("reverse",""),
    };
    let changed=e.vse_mask_batch(m,action,option)?;
    Ok(if matches!(N,1|4|5|12)&&!changed{"CANCELLED"}else{"FINISHED"})
}
fn move_to_layer(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let m=mask(e,t)?;
    let name=operator_string(k,"target_layer_name","")?;
    let target=if operator_bool(k,"add_new_layer",false)?{
        if t.invoked(){return Ok("INTERFACE");}
        e.vse_mask_child(m,name)?
    }else{
        if t.invoked()&&!k.contains_key("target_layer_name"){return Ok("FINISHED");}
        let Some(l)=e.collection_items(m,"layers")?.into_iter().find(|&h|e.value(h).is_ok_and(|v|v.string("name")==name))
            else{return Ok("CANCELLED");};
        l
    };
    e.vse_mask_move_to_layer(m,target)?;
    Ok("FINISHED")
}

fn primitive<const CIRCLE:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let space=mask_space(e,t).ok_or_else(||ShimError::missing("no mask editor"))?;
    let size=k.get("size").map(|v|v.as_f64().filter(|x|x.is_finite()).ok_or_else(||ShimError::value("invalid 'size'"))).transpose()?.unwrap_or(100.);
    let mut center=[0.;2];
    if let Some(v)=k.get("location"){
        let parts=v.as_array().filter(|x|x.len()==2).ok_or_else(||ShimError::value("'location' expects two numbers"))?;
        for (a,b) in center.iter_mut().zip(parts){*a=b.as_f64().map(|v|v as f32).filter(|v|v.is_finite()).ok_or_else(||ShimError::value("invalid 'location'"))?;}
    }
    let editor=e.value(space)?;
    let image=if editor.ty()=="SpaceImage"{e.ptr(space,"image")?}else{None};
    let [w,h]=if editor.ty()=="SpaceClip"{
        super::clip_mask::view::clip_size(e,super::clip_mask::clip(e,t)?)?.map(|d|d.max(1.))
    }else if editor.ty()=="SpaceSeq"{
        let scene=e.value(t.scene(e)?)?;
        ["r.xsch","r.ysch"].map(|path|scene.int(path).max(1) as f32)
    }else if let Some(img)=image{
        if let Ok(pixels)=e.image_pixels(img){[pixels.width as f32,pixels.height as f32]}else{
            let v=e.value(img)?;
            [v.int("gen_x").max(1) as f32,v.int("gen_y").max(1) as f32]
        }
    }else{[256.,256.]};
    if t.invoked()&&editor.ty()!="SpaceSeq"{
        let [x,y]=editor.floats::<2>("cursor");
        center=[x*w,y*h];
    }
    let scale=w.max(h);
    center=[(center[0]+(scale-w)*0.5)/scale,(center[1]+(scale-h)*0.5)/scale];
    let radius=(size.clamp(0.,100000.) as i32) as f32/(2.*scale);
    let m=match mask(e,t){Ok(h)=>h,Err(_)=>{let h=e.vse_mask_new("")?;e.vse_mask_editor_assign(space,h)?;h}};
    e.vse_mask_add_primitive(m,center,radius,CIRCLE)?;
    Ok("FINISHED")
}
