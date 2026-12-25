use super::*;

fn editor(e:&NativeEngine,t:&Targets)->Option<Handle> {
    let (kind,space)=t.area_space(e)?;
    (kind==6 && e.value(space).is_ok_and(|v|v.ty()=="SpaceImage"&&v.int("mode")==3)).then_some(space)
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
            let editor=e.value(h)?;
            if editor.ptr("image")!=0 {
                return Err(ShimError::unsupported("'target=PIXELS' requires the UV editor display buffer dimensions"));
            }
            // Blender uses a 256×256 fallback grid when no image is assigned.
            let p=DVec2::from_array(editor.floats::<2>("cursor").map(f64::from));
            (p*256.).round()/256.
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
