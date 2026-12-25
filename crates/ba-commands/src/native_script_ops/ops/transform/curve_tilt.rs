use super::*;

pub(super) fn poll(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    mode=="EDIT" && t.active(e).is_some_and(|o|e.value(o).is_ok_and(|v|v.int("type")==2))
}

pub(super) fn run(e: &mut NativeEngine, k: &Kw, t: &Targets) -> Rna<&'static str> {
    for key in ["mirror","snap","use_proportional_edit"] {unsupported(k,key,json!(false))?;}
    let amount=scalar(k,"value",0.)?;
    let Some(o)=t.active(e) else {return CANCELLED;};
    let mut any=false;
    let mut seen=HashSet::new();
    for o in std::iter::once(o).chain(t.selected(e)?) {
        if !e.value(o).is_ok_and(|v|v.int("mode")==1 && v.int("type")==2) {continue;}
        let Some(c)=e.ptr(o,"data")? else {continue;};
        if !seen.insert(c) {continue;}
        for spline in e.collection_items(c,"splines")? {
            let bezier=e.value(spline)?.int("type")==1;
            for i in 0..e.legacy_point_count(spline,bezier)? {
                let get=|key| e.legacy_point_get(spline,bezier,i,key);
                let mut selected=false;
                let attrs=if bezier {&["select_left_handle","select_control_point","select_right_handle"][..]} else {&["select"][..]};
                for &attr in attrs {selected|=get(attr)?.as_bool()==Some(true);}
                if selected && get("hide")?.as_bool()!=Some(true) {
                    let tilt=get("tilt")?.as_f64().unwrap_or(0.);
                    if amount!=0. {e.legacy_point_set(spline,bezier,i,"tilt",json!(tilt+amount))?;}
                    any=true;
                }
            }
        }
    }
    if any {FINISHED}else{CANCELLED}
}
