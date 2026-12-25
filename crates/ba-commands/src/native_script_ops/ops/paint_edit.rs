use super::data_blocks::{operator_bool,operator_string};
use super::*;

pub(super) const OPS:&[Op]=&[
    Op{id:"paint.face_select_all",keys:&["action"],poll:poll::<0>,run:selection::<true,0>},
    Op{id:"paint.face_select_hide",keys:&["unselected"],poll:poll::<0>,run:selection::<true,1>},
    Op{id:"paint.vert_select_all",keys:&["action"],poll:poll::<1>,run:selection::<false,0>},
    Op{id:"paint.vert_select_hide",keys:&["unselected"],poll:poll::<1>,run:selection::<false,1>},
    Op{id:"paint.vert_select_ungrouped",keys:&["extend"],poll:poll::<1>,run:selection::<false,2>},
    Op{id:"paint.vertex_color_invert",keys:&[],poll:poll::<2>,run:color::<false>},
    Op{id:"paint.vertex_color_set",keys:&["use_alpha"],poll:poll::<2>,run:color::<true>},
    Op{id:"paint.weight_set",keys:&[],poll:poll::<3>,run:weight},
];

fn object(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    t.active(e).filter(|&h|e.value(h).is_ok_and(|v|v.int("type")==1)).ok_or_else(||ShimError::missing("no active mesh"))
}
fn poll<const N:u8>(e:&NativeEngine,t:&Targets,_:&str)->bool{
    object(e,t).and_then(|h|e.value(h)).is_ok_and(|v|{
        let mode=v.int("mode");
        let edit=v.follow("data").map_or(0,|v|v.int("editflag"));
        match N{0=>mode&28!=0&&edit&8!=0,1=>mode&12!=0&&edit&32!=0,2=>mode&4!=0,_=>mode&8!=0}
    })
}
fn selection<const FACE:bool,const N:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let (action,extend)=match N{
        0=>{
            let action=operator_string(k,"action","TOGGLE")?;
            if !matches!(action,"TOGGLE"|"SELECT"|"DESELECT"|"INVERT"){return Err(ShimError::value(format!("invalid 'action'={action:?}")));}
            (action,false)
        }
        1=>(if operator_bool(k,"unselected",false)?{"HIDE_UNSELECTED"}else{"HIDE_SELECTED"},false),
        _=>("UNGROUPED",operator_bool(k,"extend",false)?),
    };
    e.mesh_paint_selection(object(e,t)?,FACE,action,extend)?;
    Ok("FINISHED")
}
fn color<const SET:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let mut rgb=None;
    if SET {
        let scene=e.value(t.scene(e)?)?;
        let paint=scene.follow("toolsettings").and_then(|t|t.follow("vpaint")).and_then(|x|x.field("paint"));
        rgb=Some(paint.map_or([1.;3],|v|v.floats("unified_paint_settings.color")));
    }
    let alpha=operator_bool(k,"use_alpha",true)?;
    Ok(if e.mesh_paint_color(object(e,t)?,rgb,alpha)?{"FINISHED"}else{"CANCELLED"})
}
fn weight(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let scene=e.value(t.scene(e)?)?;
    let paint=scene.follow("toolsettings").and_then(|t|t.follow("wpaint")).and_then(|x|x.field("paint"));
    let weight=paint.map_or(1.,|v|{
        if v.int("unified_paint_settings.flag")&8!=0{v.float("unified_paint_settings.weight")}else{v.follow("brush").map_or(1.,|b|b.float("weight"))}
    });
    Ok(if e.mesh_paint_weight(object(e,t)?,weight)?{"FINISHED"}else{"CANCELLED"})
}
