use super::*;

const REGION_FILTER: i64 = 1 << 13;

pub(super) fn region_filter_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.region.and_then(|h|e.value(h).ok()).is_some_and(|r|r.int("regiontype")==4)
        && t.area_space(e).is_some_and(|(space,_)|matches!(space,1|2|6|8|9|12|13|16|20|23))
}
pub(super) fn clear_filter_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    region_filter_poll(e,t,mode)&&t.region.and_then(|h|e.value(h).ok()).is_some_and(|r|r.int("flag")&REGION_FILTER!=0)
}
pub(super) fn region_filter<const CLEAR:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(region)=t.region else {return Ok(CANCELLED);};
    let flag=e.value(region)?.int("flag");
    let next=if CLEAR {flag&!REGION_FILTER}else{flag|REGION_FILTER};
    if next!=flag {e.screen_fields(&[(region,&[Field::Int("flag",next)])])?;}
    if CLEAR {e.screen_set_region_search(region,String::new());}
    e.screen_focus_widget(region,(!CLEAR).then_some((region,"search_filter")));
    Ok(FINISHED)
}

pub(super) fn list_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.region.is_some()&&t.member("ui_list").and_then(|h|e.value(h).ok()).is_some_and(|r|r.ty()=="uiList")
}
pub(super) fn list_filter(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let (Some(region),Some(list))=(t.region,t.member("ui_list")) else {return Ok(CANCELLED);};
    let flag=e.value(list)?.int("filter_flag");
    if flag&1==0 {e.screen_fields(&[(list,&[Field::Int("filter_flag",flag|1)])])?;}
    e.screen_focus_widget(region,Some((list,"filter_name")));
    Ok(FINISHED)
}

pub(super) fn view_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {super::view_items::state(e,t).is_some()}
pub(super) fn view_filter(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some((region,view))=super::view_items::ensure(e,t)? else {return Ok("CANCELLED|PASS_THROUGH");};
    let flag=e.value(view)?.int("state.flag");
    if flag&1==0 {e.screen_fields(&[(view,&[Field::Int("state.flag",flag|1)])])?;}
    e.screen_focus_widget(region,Some((view,"state.search_string")));
    Ok(FINISHED)
}

pub(super) fn view_scroll<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    if !t.invoked() {return Ok("PASS_THROUGH");}
    let Some(event)=super::modal::event(t) else {return Ok("PASS_THROUGH");};
    let Some((_,view))=super::view_items::ensure(e,t)? else {return Ok(CANCELLED);};
    let row_count=event.get("row_count").and_then(Value::as_i64).filter(|&n|n>=0);
    let rows_visible=event.get("rows_visible").and_then(Value::as_i64).filter(|&n|n>0);
    let Some((rows,visible))=row_count.zip(rows_visible) else {return Ok("PASS_THROUGH");};
    let upper=(rows-visible).max(0).min(i64::from(i32::MAX));
    if MODE==0&&upper==0 {return Ok("PASS_THROUGH");}
    let current=e.value(view)?.int("state.scroll_offset");
    let next=match MODE {
        0=>{
            let delta=match event.get("type").and_then(Value::as_str) {
                Some("WHEELUPMOUSE")=>-1,
                Some("WHEELDOWNMOUSE")=>1,
                Some("MOUSEPAN")=>match event.get("delta_y").and_then(Value::as_f64) {Some(n) if n>0.=>-1,Some(n) if n<0.=>1,_=>0},
                _=>return Ok(CANCELLED),
            };
            let delta=if event.get("scroll_invert").and_then(Value::as_bool)==Some(true) {-delta}else{delta};
            current+delta
        }
        1=>match choice(k,"scroll_direction","UP",&["UP","DOWN","TOP","BOTTOM"])? {
            "UP"=>current.saturating_sub(visible),"DOWN"=>current.saturating_add(visible),"BOTTOM"=>upper,_=>0,
        },
        _=>{
            let Some(row)=event.get("active_row").and_then(Value::as_i64).filter(|&n|(0..rows).contains(&n)) else {return Ok(CANCELLED);};
            if row<current {row}else if row>=current.saturating_add(visible) {row-visible+1}else{current}
        }
    }.clamp(0,upper);
    if next!=current {e.screen_fields(&[(view,&[Field::Int("state.scroll_offset",next)])])?;}
    Ok(FINISHED)
}
