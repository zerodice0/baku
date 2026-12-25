use super::data_blocks::{operator_bool,operator_int,operator_string};
use super::*;

pub(super) const OPS:&[Op]=&[
    Op{id:"image.tile_fill",keys:&["color","generated_type","width","height","float","alpha"],poll:tiled,run:fill},
    Op{id:"image.tile_remove",keys:&[],poll:tiled,run:remove},
];

fn image(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    let (_,space)=t.area_space(e).filter(|(ty,_)|*ty==6).ok_or_else(||ShimError::missing("no image editor"))?;
    e.ptr(space,"image")?.ok_or_else(||ShimError::missing("no active image"))
}
fn tiled(e:&NativeEngine,t:&Targets,_:&str)->bool{
    image(e,t).and_then(|h|e.apidata_tile_active(h)).is_ok_and(|h|h.is_some())
}
fn fill(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let img=image(e,t)?;
    let pattern=operator_string(k,"generated_type","BLANK")?;
    let kind=match pattern{"BLANK"=>0,"UV_GRID"=>1,"COLOR_GRID"=>2,_=>return Err(ShimError::value(format!("invalid 'generated_type'={pattern:?}")))};
    let size=[operator_int(k,"width",1024)?.clamp(1,65536),operator_int(k,"height",1024)?.clamp(1,65536)];
    let mut rgba=[0.,0.,0.,1.];
    if let Some(v)=k.get("color"){
        let parts=v.as_array().filter(|x|x.len()==4).ok_or_else(||ShimError::value("'color' expects four numbers"))?;
        for (a,b) in rgba.iter_mut().zip(parts){*a=b.as_f64().map(|v|v as f32).filter(|v|v.is_finite()).ok_or_else(||ShimError::value("invalid 'color'"))?.clamp(0.,1.);}
    }
    let float=operator_bool(k,"float",false)?;
    let alpha=operator_bool(k,"alpha",true)?;
    Ok(if e.apidata_tile_generate(img,size,kind,rgba,float,alpha)?{"FINISHED"}else{"CANCELLED"})
}
fn remove(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    Ok(if e.apidata_tile_remove_active(image(e,t)?)?{"FINISHED"}else{"CANCELLED"})
}
