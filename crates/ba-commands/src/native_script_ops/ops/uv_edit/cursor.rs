use super::*;

fn editor(e:&NativeEngine,t:&Targets)->Option<Handle> {
    super::super::uv_image::space(e,t).filter(|&h|e.value(h).is_ok_and(|v|v.int("mode")==3))
}

pub(super) fn set_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {editor(e,t).is_some()}
pub(super) fn poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {set_poll(e,t,mode)&&edit_uv(e,t,mode)}

pub(super) fn set(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let Some(h)=editor(e,t) else {return CANCEL;};
    let p=location(k,"location")?;
    e.apidata_raw(h,"cursor_location",Some(json!(p.to_array())))?;
    Ok("FINISHED|PASS_THROUGH")
}

pub(super) fn snap(e:&mut NativeEngine,k:&Kw,t:&Targets)->Rna<&'static str> {
    let Some(h)=editor(e,t) else {return CANCEL;};
    let p=match choice(k,"target","PIXELS",&["PIXELS","SELECTED","ORIGIN"])? {
        "ORIGIN"=>DVec2::ZERO,
        "PIXELS"=>{
            let size=super::super::uv_image::image_size(e,t);
            let p=glam::Vec2::from_array(e.value(h)?.floats("cursor"));
            ((p*size).round()/size).as_dvec2()
        }
        _=>{
            let around=e.value(h)?.int("around");
            let s=Settings::read(e)?;
            let mut min=DVec2::splat(f64::INFINITY);
            let mut max=DVec2::splat(f64::NEG_INFINITY);
            let mut sum=DVec2::ZERO;
            let mut count=0;
            for m in load(e,t,s)? {
                for i in m.selected_loops(s) {
                    let p=m.coords[i];min=min.min(p);max=max.max(p);sum+=p;count+=1;
                }
            }
            if count==0 {return CANCEL;}
            if around==0{(min+max)*0.5}else{sum/count as f64}
        }
    };
    e.apidata_raw(h,"cursor_location",Some(json!(p.to_array())))?;
    OK
}
