use super::*;

fn active_mode(e: &NativeEngine, t: &Targets) -> i64 {
    t.active(e).and_then(|h|e.value(h).ok()).map_or(0, |o|o.int("mode"))
}

pub(super) fn paint_slot(e: &NativeEngine, t: &Targets) -> &'static str {
    if t.area_space(e).is_some_and(|(kind, _)| kind == 6) { return "imapaint"; }
    match active_mode(e,t) {
        2 => "sculpt",
        4 => "vpaint",
        8 => "wpaint",
        256 => "gp_paint",
        512 => "gp_sculptpaint",
        1024 => "gp_weightpaint",
        2048 => "gp_vertexpaint",
        4096 => "curves_sculpt",
        _ => "imapaint",
    }
}

pub(super) fn brush(e: &NativeEngine, t: &Targets) -> Rna<Option<Handle>> {
    if let Some(h) = t.member("brush") { return Ok(Some(h)); }
    e.paint_context_brush(t.scene(e)?, paint_slot(e,t))
}

pub(super) fn clone_poll(e: &NativeEngine,t: &Targets,_: &str) -> bool {
    let type_matches = t.area_space(e).is_some_and(|(ty,h)| ty==6 && e.value(h).is_ok_and(|sp| {
        sp.int("mode")==1 && sp.follow("image").is_none_or(|i|i.ptr("id.lib")==0 && i.ptr("id.override_library")==0)
    }));
    type_matches && t.region.and_then(|h|e.value(h).ok()).is_some_and(|r|r.int("regiontype")==0)
        && brush(e,t).ok().flatten().and_then(|h|e.value(h).ok()).is_some_and(|b|b.int("image_brush_type")==3)
        && t.scene(e).and_then(|h|e.value(h)).is_ok_and(|s|s.follow("toolsettings").is_some_and(|ts|ts.ptr("imapaint.clone")!=0))
}

pub(super) fn grab_clone(e: &mut NativeEngine,k: &Keywords,t: &Targets,_: &mut Vec<String>) -> Status {
    let mut delta=[0.;2];
    if let Some(arg)=k.get("delta") {
        let a=arg.as_array().filter(|a|a.len()==2).ok_or_else(||ShimError::rna_type("'delta' expects two numbers"))?;
        for (out,value) in delta.iter_mut().zip(a) {
            *out=value.as_f64().map(|v|v.clamp(f64::from(f32::MIN),f64::from(f32::MAX)) as f32)
                .ok_or_else(||ShimError::rna_type("'delta' expects two numbers"))?;
        }
    } else if let Some((start,end))=paint_curve::event_drag(t) {
        let region=e.value(t.region.ok_or_else(||ShimError::missing("no image region"))?)?;
        for (i,[min,max,view_min,view_max]) in [
            ["v2d.mask.xmin","v2d.mask.xmax","v2d.cur.xmin","v2d.cur.xmax"],
            ["v2d.mask.ymin","v2d.mask.ymax","v2d.cur.ymin","v2d.cur.ymax"],
        ].into_iter().enumerate() {
            let min=region.int(min);
            let bounds=region.int(max)-min;
            if bounds==0 {return Ok("CANCELLED");}
            let a=region.float(view_min);
            let size=region.float(view_max)-a;
            let to_view=|p:f32|a+size*(p-min as f32)/bounds as f32;
            delta[i]=to_view(end[i])-to_view(start[i]);
        }
    }
    e.paint_offset_clone(t.scene(e)?,delta)?;
    Ok("FINISHED")
}

pub(super) fn stencil_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let mode = active_mode(e,t);
    let image = t.area_space(e).is_some_and(|(kind,h)| kind == 6 && e.value(h).is_ok_and(|v| v.int("mode") == 1));
    (image || matches!(mode, 2 | 4 | 16)) && brush(e,t).ok().flatten().and_then(|h|e.value(h).ok())
        .is_some_and(|b| b.int("mtex.brush_map_mode") == 5 || b.int("mask_mtex.brush_map_mode") == 5)
}

pub(super) fn flip_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    let image = t.area_space(e).is_some_and(|(kind,h)| kind == 6 && e.value(h).is_ok_and(|v| v.int("mode") == 1));
    if image {
        return brush(e,t).ok().flatten().and_then(|h|e.value(h).ok())
            .is_some_and(|b|matches!(b.int("image_brush_type"), 0 | 4));
    }
    active_mode(e,t) & (2 | 4 | 16 | 256 | 2048) != 0
}

pub(super) fn scale(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let scalar = number(k, "scalar", 1., 0., 2.)?;
    if let Some(b) = brush(e,t)? { e.paint_scale_brush(t.scene(e)?, paint_slot(e,t), b, scalar)?; }
    Ok("FINISHED")
}

pub(super) fn flip(e: &mut NativeEngine, _: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let ok = e.paint_flip_brush_colors(t.scene(e)?, paint_slot(e,t), brush(e,t)?)?;
    Ok(if ok { "FINISHED" } else { "CANCELLED" })
}

pub(super) fn stencil_control(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    use glam::Vec2;
    let Some((start,end)) = paint_curve::event_drag(t) else { return Ok("CANCELLED"); };
    let mode = choice(k,"mode","TRANSLATION", &["TRANSLATION","SCALE","ROTATION"])?;
    let mask = choice(k,"texmode","PRIMARY", &["PRIMARY","SECONDARY"])? == "SECONDARY";
    let Some(h) = brush(e,t)? else { return Ok("CANCELLED"); };
    let b=e.value(h)?;
    let (p,d,m)=if mask {("mask_stencil_pos","mask_stencil_dimension","mask_mtex")}else{("stencil_pos","stencil_dimension","mtex")};
    let slot=b.field(m).ok_or_else(||ShimError::missing("stencil texture slot"))?;
    if slot.int("brush_map_mode")!=5 {return Ok("CANCELLED");}
    let position=Vec2::from(b.floats::<2>(p));
    let size=Vec2::from(b.floats::<2>(d));
    let mut write=[None;2];
    let mut angle=None;
    match mode {
        "TRANSLATION"=>{
            let region=e.value(t.region.ok_or_else(||ShimError::missing("no stencil region"))?)?;
            let area=Vec2::new(region.int("winx") as f32,region.int("winy") as f32);
            let margin=Vec2::splat(5.);
            write[0]=Some((position+end-start).max(margin-size).min(area+size-margin).to_array());
        }
        "SCALE"=>{
            let initial=start.distance(position);
            let factor=end.distance(position)/initial;
            if factor.is_nan(){return Ok("CANCELLED");}
            write[1]=Some((size*factor).clamp(Vec2::splat(5.),Vec2::splat(10_000.)).to_array());
        }
        _=>{
            let a=start-position;
            let b=end-position;
            let tau=std::f32::consts::TAU;
            let mut v=slot.float("rot")+b.y.atan2(b.x)-a.y.atan2(a.x);
            if v<0.{v+=tau;}
            if v>tau{v-=tau;}
            angle=Some(v);
        }
    }
    e.paint_set_stencil_transform(h,mask,write,angle)?;
    Ok("FINISHED")
}

pub(super) fn stencil<const RESET: bool>(e: &mut NativeEngine, k: &Keywords, t: &Targets, _: &mut Vec<String>) -> Status {
    let mask = operator_bool(k, "mask", false)?;
    let Some(b) = brush(e,t)? else { return Ok("CANCELLED"); };
    if RESET {
        e.paint_set_stencil(b, mask, [256.;2], true)?;
    } else {
        let scale = operator_bool(k, "use_scale", true)?;
        let repeat = operator_bool(k, "use_repeat", true)?;
        let Some(image) = e.paint_stencil_image(b,mask)? else { return Ok("FINISHED"); };
        let pixels = e.image_pixels(image)?;
        let image = e.value(image)?;
        let mut x = pixels.width as f32;
        let mut y = pixels.height as f32 * (image.float("aspy") / image.float("aspx"));
        let brush = e.value(b)?;
        let mtex = if mask { "mask_mtex" } else { "mtex" };
        let slot = brush.field(mtex).ok_or_else(|| ShimError::missing("stencil texture slot"))?;
        if scale {
            let size: [f32;3] = slot.floats("size");
            x *= size[0];
            y *= size[1];
        }
        if repeat && let Some(tex) = slot.follow("tex").filter(|v| v.int("extend") == 3) {
            x *= tex.int("xrepeat") as f32;
            y *= tex.int("yrepeat") as f32;
        }
        let [w,h]: [f32;2] = brush.floats(if mask { "mask_stencil_dimension" } else { "stencil_dimension" });
        let factor = ((w * h).abs() / (x * y).abs()).sqrt();
        e.paint_set_stencil(b, mask, [(factor * x).abs(), (factor * y).abs()], false)?;
    }
    Ok("FINISHED")
}
