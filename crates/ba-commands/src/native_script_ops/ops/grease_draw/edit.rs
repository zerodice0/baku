use super::*;
use std::f64::consts::{FRAC_PI_4, PI};

pub(super) fn has_material(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    active(e,t).is_ok_and(|(o,_)| e.value(o).is_ok_and(|v| v.int("totcol") > 0))
}
pub(super) fn has_breakdown(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    (|| -> Rna<bool> {
        let l = active_layer(e,t)?;
        let Some(at) = e.gp_frame_at(l,frame(e,t)?)? else { return Ok(false); };
        Ok(e.gp_frame_property(l,at,"keyframe_type")?.as_str() == Some("BREAKDOWN"))
    })().unwrap_or(false)
}
pub(super) fn delete_breakdown(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    Ok(status(e.gp_remove_breakdowns(active_layer(e,t)?,frame(e,t)?)?))
}
pub(super) fn copy_materials(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object, _) = active(e,t)?;
    Ok(status(e.gp_copy_materials(object,&t.selected(e)?,operator_bool(k,"only_active",true)?)?))
}
pub(super) fn material_flags<const N: usize>(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    let option = match N {
        0 => operator_bool(k,"invert",false)?,
        1 => operator_bool(k,"affect_visibility",false)?,
        _ => false,
    };
    Ok(status(e.gp_material_controls(object,data,t.scene(e)?,["hide","isolate","lock","unselected","unused","reveal","unlock"][N],option)?))
}
pub(super) fn stroke_material<const N: usize>(e: &mut NativeEngine,k: &Kw,t: &Targets,reports: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    let mut slot = e.value(object)?.int("actcol") as i32 - 1;
    let deselect = N == 0 && operator_bool(k,"deselect",false)?;
    if N == 2 {
        let name = operator_string(k,"material","")?;
        if !name.is_empty() {
            let Ok(m) = e.find(Kind::Material,name) else {
                reports.push(format!("Material '{name}' could not be found"));
                return Ok(CANCELLED);
            };
            slot = e.material_slots(object)?.iter().position(|&v| v == Some(m)).map_or(-1,|i| i as i32);
        }
    }
    Ok(status(e.gp_stroke_material(object,data,t.scene(e)?,["select","active","assign"][N],slot,deselect)?))
}
pub(super) fn caps(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let ty = choice(k,"type","ROUND",&["ROUND","FLAT","START","END"])?;
    let (object,data) = active(e,t)?;
    e.gp_stroke_caps(object,data,t.scene(e)?,ty)?;
    Ok(FINISHED)
}
pub(super) fn clean(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    let limit = operator_int(k,"limit",1)?.max(1) as usize;
    e.gp_stroke_cleanup(object,data,t.scene(e)?,"EDIT",Some(limit))?;
    Ok(FINISHED)
}
pub(super) fn remove_fill_guides(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    let scope = choice(k,"mode","ALL_FRAMES",&["ALL_FRAMES","ACTIVE_FRAME"])?;
    Ok(status(e.gp_stroke_cleanup(object,data,t.scene(e)?,scope,None)?))
}
pub(super) fn resolution(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    e.gp_stroke_resolution(object,data,t.scene(e)?,operator_int(k,"resolution",12)?.clamp(0,10000))?;
    Ok(FINISHED)
}
pub(super) fn reset_uvs(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    e.gp_stroke_uv_reset(object,data,t.scene(e)?)?;
    Ok(FINISHED)
}
pub(super) fn fill_type(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let ty = choice(k,"type","STROKE",&["STROKE","FILL","BOTH"])?;
    let (object,data) = active(e,t)?;
    e.gp_stroke_fill_type(object,data,t.scene(e)?,ty,true)?;
    Ok(FINISHED)
}
pub(super) fn separate_fills(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    e.gp_stroke_fill_type(object,data,t.scene(e)?,"SEPARATE",operator_bool(k,"individual",true)?)?;
    Ok(FINISHED)
}
pub(super) fn start(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    e.gp_stroke_start(object,data,t.scene(e)?)?;
    Ok(FINISHED)
}
pub(super) fn corner(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let ty = choice(k,"corner_type","SHARP",&["SHARP","FLAT","ROUND"])?;
    let angle = number(k,"miter_angle",FRAC_PI_4,0.,PI)?;
    let angle = match ty { "ROUND" => 0., "FLAT" => PI as f32, _ if angle == 0. => 1_f32.to_radians(), _ => angle };
    let handles = t.area_space(e).and_then(|(id,h)| (id==1).then(||e.value(h).ok()).flatten())
        .is_none_or(|v| v.int("overlay.handle_display") != 2);
    let (object,data) = active(e,t)?;
    e.gp_stroke_corner(object,data,t.scene(e)?,angle,handles)?;
    Ok(FINISHED)
}
pub(super) fn handles(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let ty = choice(k,"type","AUTO",&["FREE_ALIGN","AUTO","VECTOR","ALIGN","TOGGLE_FREE_ALIGN"])?;
    let kind = ["FREE_ALIGN","AUTO","VECTOR","ALIGN","TOGGLE_FREE_ALIGN"].iter().position(|n| *n == ty).unwrap() as i32;
    let (object,data) = active(e,t)?;
    e.gp_stroke_handles(object,data,t.scene(e)?,kind)?;
    Ok(FINISHED)
}
pub(super) fn snap_poll(e: &NativeEngine,t: &Targets,mode: &str) -> bool {
    editable(e,t,mode) && super::super::viewport::region(e,t).is_some()
}
pub(super) fn snap<const GRID: bool>(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (object,data) = active(e,t)?;
    let grid = if GRID { Some(super::super::viewport::grid_spacing(e,t)?) } else { None };
    e.gp_stroke_snap(object,data,t.scene(e)?,grid,operator_bool(k,"use_offset",true)?)?;
    Ok(FINISHED)
}

pub(super) fn color<const N: usize>(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let mode = choice(k,"mode","BOTH",&["STROKE","FILL","BOTH"])?;
    let (object,data) = active(e,t)?;
    let mut target = [0.;3];
    let (action, params) = match N {
        0 => ("reset",[0.;3]),
        1 => {
            let b = number(k,"brightness",0.,-1.,1.)? as f32;
            let c = number(k,"contrast",0.,-1.,1.)? as f32;
            let (gain, offset) = if c > 0. {
                let gain = 1. / (1. - c).max(f32::EPSILON);
                (gain, gain * (b - c*0.5))
            } else {
                let gain = (1. + c).max(0.);
                (gain,gain*b-c*0.5)
            };
            ("levels",[gain,offset,0.])
        }
        2 => ("hsv",[
            number(k,"h",0.5,0.,1.)? as f32,number(k,"s",1.,0.,2.)? as f32,number(k,"v",1.,0.,2.)? as f32,
        ]),
        3 => ("invert",[0.;3]),
        4 => ("levels",[number(k,"gain",1.,0.,f32::MAX.into())? as f32,number(k,"offset",0.,-1.,1.)? as f32,0.]),
        5 => {
            let paint = paint(e,t,"gp_vertexpaint").ok_or_else(|| ShimError::missing("Grease Pencil vertex paint"))?;
            let b = brush(e,t,"gp_vertexpaint").map(|h| e.value(h)).transpose()?;
            target = b.filter(|b| b.int("unified_paint_flags") & 8 == 0)
                .map_or_else(|| paint.floats("unified_paint_settings.color"),|b| b.floats("color"));
            ("set",[number(k,"factor",1.,0.,1.)? as f32,0.,0.])
        }
        _ => unreachable!(),
    };
    e.gp_vertex_color_edit(object,data,t.scene(e)?,mode,action,params,target)?;
    Ok(FINISHED)
}
pub(super) fn weight_group_poll(e: &NativeEngine,t: &Targets,mode: &str) -> bool {
    weight(e,t,mode) && active(e,t).is_ok_and(|(_,d)| e.value(d).is_ok_and(|v| v.ptr("vertex_group_names.first") != 0))
}
pub(super) fn weight_group<const N: usize>(e: &mut NativeEngine,k: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    let (_,data) = active(e,t)?;
    let factor = if N == 2 { number(k,"factor",0.5,0.,1.)? as f32 } else { 0. };
    let repeat = if N == 2 { operator_int(k,"repeat",1)?.clamp(1,10000) as usize } else { 1 };
    let lock = N == 1 && operator_bool(k,"lock_active",true)?;
    Ok(status(e.gp_edit_weights(data,t.scene(e)?,["normalize","all","smooth","invert"][N],factor,repeat,lock)?))
}
pub(super) fn merge_distance(e:&mut NativeEngine,k:&Kw,t:&Targets,_:&mut Reports)->Rna<&'static str> {
    let distance=match k.get("threshold") {
        None=>0.001,
        Some(n)=>n.as_f64().filter(|n|n.is_finite()).ok_or_else(||ShimError::rna_type("threshold must be a finite number"))?.clamp(0.,100.) as f32,
    };
    let (object,data)=active(e,t)?;
    e.gp_merge_distance(object,data,t.scene(e)?,distance,operator_bool(k,"use_unselected",false)?)?;
    Ok(FINISHED)
}
pub(super) fn weight_toggle_poll(e: &NativeEngine,t: &Targets,mode: &str) -> bool {
    weight(e,t,mode) && brush(e,t,"gp_weightpaint").is_some_and(|h| e.value(h).is_ok_and(|v| v.int("gpencil_weight_brush_type") == 0))
}
pub(super) fn weight_toggle(e: &mut NativeEngine,_: &Kw,t: &Targets,_: &mut Reports) -> Rna<&'static str> {
    e.gp_toggle_weight_direction(brush(e,t,"gp_weightpaint").ok_or_else(|| ShimError::missing("Grease Pencil weight brush"))?)?;
    Ok(FINISHED)
}
