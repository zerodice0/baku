use super::*;
use super::super::data_blocks::{operator_bool, operator_int, operator_string};
use ba_core::dom::screen_session::ScreenPlayback;

pub(super) fn window(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("window").filter(|&h| e.value(h).is_ok_and(|v| v.ty() == "wmWindow")).or_else(|| e.screen_window())
}
pub(super) fn screen(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("screen").filter(|&h| e.kind(h).ok() == Some(Kind::Screen))
        .or_else(|| t.area.and_then(|h| e.screen_owner(h).ok()).filter(|&h| e.kind(h).ok() == Some(Kind::Screen)))
        .or_else(|| e.screen_active(window(e,t)))
}
fn workspace(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("workspace").filter(|&h| e.kind(h).ok() == Some(Kind::WorkSpace))
        .or_else(|| e.screen_workspace(window(e,t)))
}
pub(super) fn has_screen(e: &NativeEngine, t: &Targets, _: &str) -> bool { screen(e,t).is_some() }
pub(super) fn has_workspace(e: &NativeEngine, t: &Targets, _: &str) -> bool { workspace(e,t).is_some() }
pub(super) fn has_area(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.area.is_some_and(|h|e.value(h).is_ok()) }
pub(super) fn editable_screen(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    screen(e,t).and_then(|h| e.value(h).ok()).is_some_and(|v| v.int("state") == 0)
}
pub(super) fn editable_area(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    editable_screen(e,t,mode) && t.area.is_some_and(|h|e.value(h).is_ok_and(|v|v.ptr("global") == 0))
}
pub(super) fn region_editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area.is_some_and(|h| e.value(h).is_ok_and(|v| v.int("spacetype") != 21))
}
fn outcome(done: bool) -> &'static str { if done { FINISHED } else { CANCELLED } }
fn require_screen(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    screen(e,t).ok_or_else(|| ShimError::missing("active screen"))
}
pub(super) fn window_event(e: &NativeEngine, t: &Targets) -> Option<[i32;2]> {
    let v = t.member_value("event")?;
    if let (Some(x),Some(y)) = (v.get("x").and_then(Value::as_i64),v.get("y").and_then(Value::as_i64)) {
        return Some([x as i32,y as i32]);
    }
    let [x,y] = event_point(t,false)?.to_array().map(|p|p as i32);
    let region = t.region.and_then(|r|e.value(r).ok());
    Some([x + region.map_or(0,|r|r.int("winrct.xmin") as i32),y + region.map_or(0,|r|r.int("winrct.ymin") as i32)])
}

pub(super) fn split(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    let area = if let Some(area) = t.area { Some(area) } else if k.contains_key("cursor") {
        e.screen_area_at(screen,int_vector(k,"cursor",[0;2])?)
    } else { None };
    let Some(area) = area else { return Ok(CANCELLED); };
    let axis = usize::from(choice(k,"direction","HORIZONTAL",&["HORIZONTAL","VERTICAL"])? == "HORIZONTAL");
    let factor = number(k,"factor",0.5,0.,1.)?;
    let _ = e.screen_split_area(screen,area,axis,factor)?;
    Ok(FINISHED)
}
pub(super) fn join(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    if !k.contains_key("source_xy") || !k.contains_key("target_xy") { return Ok(CANCELLED); }
    let a = e.screen_area_at(screen,int_vector(k,"source_xy",[0;2])?);
    let b = e.screen_area_at(screen,int_vector(k,"target_xy",[0;2])?);
    match (a,b) {
        (Some(a),Some(b)) if a!=b => Ok(outcome(e.screen_join_areas(screen,a,b)?)),
        _ => Ok(CANCELLED),
    }
}
pub(super) fn edge_merge(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let screen=require_screen(e,t)?;
    let cursor=int_vector(k,"cursor",[0;2])?;
    Ok(outcome(e.screen_merge_edge(screen,cursor)?))
}

pub(super) fn close(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, reports: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    let Some(area) = t.area else { return Ok(CANCELLED); };
    if area.owner()!=screen.old() { reports.push("Area not found in the active screen".into()); return Ok(CANCELLED); }
    Ok(outcome(e.screen_close_area(screen,area)?))
}
pub(super) fn swap(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    let cursor = int_vector(k,"cursor",window_event(e,t).unwrap_or_default())?;
    let Some([a,b]) = e.screen_area_neighbors(screen,cursor)? else { return Ok(CANCELLED); };
    e.screen_swap_areas(a,b)?;
    Ok(FINISHED)
}
pub(super) fn move_edge(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    let point = window_event(e,t).unwrap_or_default();
    let at = [operator_int(k,"x",point[0])?,operator_int(k,"y",point[1])?];
    let delta = if k.contains_key("delta") { operator_int(k,"delta",0)? } else if let Some(d) = drag(t) {
        let Some([a,b]) = e.screen_area_neighbors(screen,at)? else { return Ok(CANCELLED); };
        let (a,b) = (e.screen_area_rect(a)?,e.screen_area_rect(b)?);
        if a.hi[0]==b.lo[0] || a.lo[0]==b.hi[0] { d.x as i32 } else { d.y as i32 }
    } else { 0 };
    Ok(outcome(e.screen_move_edge(screen,at,delta,operator_bool(k,"snap",false)?)?))
}
pub(super) fn header_menus(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(area) = t.area else { return Ok(CANCELLED); };
    let flag = e.value(area)?.int("flag") ^ 1;
    e.screen_fields(&[(area,&[Field::Int("flag",flag)])])?;
    Ok(FINISHED)
}
pub(super) fn region_toggle(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(area) = t.area else { return Ok(CANCELLED); };
    const TYPES: &[&str] = &["WINDOW","HEADER","CHANNELS","TEMPORARY","UI","TOOLS","TOOL_PROPS","PREVIEW","HUD","NAVIGATION_BAR","EXECUTE","FOOTER","TOOL_HEADER","XR","ASSET_SHELF","ASSET_SHELF_HEADER","SCRUBBING"];
    let region = if k.contains_key("region_type") {
        let ty = choice(k,"region_type","WINDOW",TYPES)?;
        e.editor_animation_region(area,TYPES.iter().position(|v|*v==ty).unwrap_or(0) as i64)?
    } else { t.region };
    if let Some(region) = region {
        let r = e.value(region)?;
        let align = r.int("alignment");
        if align != 0 { e.screen_region_geometry(area,region,align,r.int("flag") ^ 1)?; }
    }
    Ok(FINISHED)
}
pub(super) fn region_flip(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (Some(area),Some(region)) = (t.area,t.region) else { return Ok(CANCELLED); };
    let r = e.value(region)?;
    let align = r.int("alignment");
    let ty = match align & 15 { 1=>2,2=>1,3=>4,4=>3,_=>return Ok(FINISHED) };
    e.screen_region_geometry(area,region,align & !15 | ty,r.int("flag"))?;
    Ok(FINISHED)
}

pub(super) fn region_scale(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let (Some(area),Some(mut region),Some(delta))=(t.area,t.region,drag(t)) else {return Ok(CANCELLED);};
    let r=e.value(region)?;
    if r.int("alignment")&64!=0
        && let Some(previous)=r.follow("prev")
        && let Some(handle)=e.collection_items(area,"regions")?.into_iter().find(|h|h.old()==previous.old())
    {region=handle;}
    let edge=t.member_value("event").and_then(|v|v.get("edge")).and_then(Value::as_str);
    let align=e.value(region)?.int("alignment")&15;
    let motion=match edge {
        Some("LEFT")=>Some((0,-delta.x)),
        Some("RIGHT")=>Some((0,delta.x)),
        Some("BOTTOM")=>Some((1,-delta.y)),
        Some("TOP")=>Some((1,delta.y)),
        _=>match align {1=>Some((1,-delta.y)),2=>Some((1,delta.y)),3=>Some((0,delta.x)),4=>Some((0,-delta.x)),_=>None},
    };
    let Some((axis,amount))=motion else {reports.push("Can only scale regions from a region boundary".into());return Ok(CANCELLED);};
    let scale=t.member_value("event").and_then(|event|event.get("ui_scale")).and_then(Value::as_f64).filter(|v|*v>0.).unwrap_or(1.) as f32;
    Ok(outcome(e.screen_resize_region(area,region,(amount/scale) as i32,axis)?))
}
pub(super) fn cleanup_spaces(e:&mut NativeEngine,_:&Map<String,Value>,_:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let removed=e.screen_cleanup_spaces()?;
    reports.push(format!("Removed amount of editors: {removed}"));
    Ok(FINISHED)
}

pub(super) fn quad_resize(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let (Some(area),Some(region))=(t.area,t.region) else {return Ok(CANCELLED);};
    let event=t.member_value("event");
    let end=event.and_then(|v|Some([v.get("end_x")?.as_i64()? as i32,v.get("end_y")?.as_i64()? as i32]))
        .or_else(|| {
            let p=event_point(t,true)?;
            let r=e.value(region).ok()?;
            Some([p.x as i32+r.int("winrct.xmin") as i32,p.y as i32+r.int("winrct.ymin") as i32])
        });
    let Some(end)=end else {reports.push("Can only size Quad View from an action zone".into());return Ok(CANCELLED);};
    let snap=event.and_then(|v|v.get("ctrl")).and_then(Value::as_bool).unwrap_or(false);
    Ok(outcome(e.screen_quad_resize(area,end,snap)?))
}
pub(super) fn play(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    let next = if e.screen_playback(screen).is_some() { None } else {
        let scene = t.scene(e)?;
        let start_frame = e.value(scene)?.int("r.cfra") as i32;
        let sync = k.contains_key("sync").then(||operator_bool(k,"sync",false)).transpose()?;
        Some(ScreenPlayback { scene,start_frame,reverse:operator_bool(k,"reverse",false)?,sync })
    };
    e.screen_set_playback(screen,next);
    Ok(FINISHED)
}
pub(super) fn pause(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    if e.screen_playback(screen).is_none() { return Ok(CANCELLED); }
    e.screen_set_playback(screen,None);
    Ok(FINISHED)
}
pub(super) fn cancel(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let screen = require_screen(e,t)?;
    if let Some(playback) = e.screen_playback(screen) {
        if operator_bool(k,"restore_frame",true)? {
            super::super::editor_navigation::jump(e,playback.scene,playback.start_frame)?;
        }
        e.screen_set_playback(screen,None);
    }
    Ok("PASS_THROUGH")
}

pub(super) fn animation_step(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(event)=t.member_value("event").filter(|v|v.get("type").and_then(Value::as_str)==Some("TIMER0")) else {return Ok("PASS_THROUGH");};
    e.session_jobs_poll()?;
    let screen=require_screen(e,t)?;
    let Some(mut timer)=e.screen_playback(screen) else {return Ok("PASS_THROUGH");};
    let scene=e.value(timer.scene)?;
    let render_preview=scene.int("r.flag")&1!=0;
    let start=scene.int(if render_preview {"r.psfra"}else{"r.sfra"}) as i32;
    let end=scene.int(if render_preview {"r.pefra"}else{"r.efra"}) as i32;
    let count=if timer.sync.unwrap_or(scene.int("flag")&8!=0) {
        let fps=scene.int("r.frs_sec") as f64/f64::from(scene.float("r.frs_sec_base").max(f32::EPSILON));
        (event.get("time_delta").and_then(Value::as_f64).unwrap_or(0.)*fps).max(1.) as i32
    }else{1};
    let mut frame=(scene.int("r.cfra") as i32).saturating_add(if timer.reverse {-count}else{count});
    let extreme=if timer.reverse {frame<start}else{frame>end};
    let mode=scene.int("playback_loop_mode");
    let stop=extreme && matches!(mode,1..=3);
    if extreme {
        frame=match mode {
            1=>if timer.reverse {start}else{end},
            3=>timer.start_frame,
            4=>{timer.reverse=!timer.reverse;if timer.reverse {end.saturating_sub(1).max(start)}else{start.saturating_add(1).min(end)}},
            _=>if timer.reverse {end}else{start},
        };
    }
    super::super::editor_navigation::jump(e,timer.scene,frame)?;
    e.screen_set_playback(screen,(!stop).then_some(timer));
    Ok(FINISHED)
}
pub(super) fn space_type_poll(e:&NativeEngine,t:&Targets,_:&str)->bool {
    t.area.and_then(|h|e.value(h).ok()).is_some_and(|a|a.ty()=="ScrArea"&&!matches!(a.int("spacetype"),21|22))
}
pub(super) fn space_type(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(area)=t.area else {return Ok(CANCELLED);};
    let name=operator_string(k,"space_type","EMPTY")?;
    let scene=t.scene(e)?;
    Ok(outcome(e.screen_set_space(area,scene,name,false,true)?))
}

pub(super) fn full_area_poll(e:&NativeEngine,t:&Targets,mode:&str)->bool {
    let Some(s)=screen(e,t).and_then(|h|e.value(h).ok()) else {return false;};
    has_area(e,t,mode)&&s.int("temp")==0&&(s.int("state")!=0||t.area.and_then(|h|e.value(h).ok()).is_some_and(|a|a.ptr("global")==0))
}
pub(super) fn full_area<const RESTORE:bool>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,reports:&mut Vec<String>)->Rna<&'static str> {
    let Some(win)=window(e,t) else {return Ok(CANCELLED);};
    let mode=if operator_bool(k,"use_hide_panels",false)? {2}else{1};
    let changed=e.screen_full_area(win,t.area,mode,RESTORE)?;
    if RESTORE&&!changed {reports.push("No fullscreen areas were found".into());}
    Ok(outcome(changed))
}

pub(super) fn screen_action<const MODE:u8>(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str> {
    let Some(win)=window(e,t) else {return Ok(CANCELLED);};
    Ok(outcome(if MODE==0 {e.screen_new_layout(win)?}else{
        let dir=if MODE==1 {operator_int(k,"delta",1)?.clamp(-1,1)}else{1};
        e.screen_change_layout(win,dir,MODE==2)?
    }))
}

pub(super) fn cycle_workspace(e: &mut NativeEngine, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(win) = window(e,t) else { return Ok(CANCELLED); };
    let Some(current) = e.screen_workspace(Some(win)) else { return Ok(CANCELLED); };
    let target = if let Some(explicit) = t.member("workspace").filter(|&ws|ws!=current) { explicit } else {
        let mut workspaces = e.items(Kind::WorkSpace);
        workspaces.sort_by_key(|&h|e.value(h).map_or(0,|v|v.int("order")));
        let Some(index) = workspaces.iter().position(|&h|h==current) else { return Ok(CANCELLED); };
        let step = if choice(k,"direction","NEXT",&["NEXT","PREV"])? == "NEXT" { 1 } else { workspaces.len()-1 };
        workspaces[(index+step)%workspaces.len()]
    };
    e.screen_activate_workspace(win,target)?;
    Ok(FINISHED)
}
pub(super) fn pin_scene(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(ws) = workspace(e,t) else { return Ok(CANCELLED); };
    let flag = e.value(ws)?.int("flags") ^ 4;
    e.screen_fields(&[(ws,&[Field::Int("flags",flag)])])?;
    Ok(FINISHED)
}
pub(super) fn workspace_duplicate(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let (Some(ws),Some(win)) = (workspace(e,t),window(e,t)) else { return Ok(CANCELLED); };
    let copy = e.screen_duplicate_workspace(ws)?;
    e.screen_activate_workspace(win,copy)?;
    Ok(FINISHED)
}
pub(super) fn workspace_reorder<const BACK: bool>(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(ws) = workspace(e,t) else { return Ok(CANCELLED); };
    let mut order = e.items(Kind::WorkSpace);
    order.sort_by_key(|&h|e.value(h).map_or(0,|v|v.int("order")));
    order.retain(|&x|x!=ws);
    if BACK { order.push(ws); } else { order.insert(0,ws); }
    let fields: Vec<_> = order.iter().enumerate().filter_map(|(i,&h)| {
        (e.value(h).ok()?.int("order")!=i as i64).then_some((h,[Field::Int("order",i as i64)]))
    }).collect();
    let changes: Vec<_> = fields.iter().map(|(h,f)|(*h,f.as_slice())).collect();
    e.screen_fields(&changes)?;
    Ok(INTERFACE)
}
pub(super) fn workspace_delete<const OTHERS:bool>(e: &mut NativeEngine, _: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(ws) = workspace(e,t) else { return Ok(CANCELLED); };
    let mut order = e.items(Kind::WorkSpace);
    order.sort_by_key(|&h| e.value(h).map_or(0,|v|v.int("order")));
    if order.len()<2 { return Ok(FINISHED); }
    if OTHERS {
        order.retain(|&x|x!=ws);
        e.screen_remove_workspaces(&order,ws)?;
    } else {
        let Some(i) = order.iter().position(|&x|x==ws) else { return Ok(CANCELLED); };
        let fallback = order[if i==0 {1}else{i-1}];
        e.screen_remove_workspaces(&[ws],fallback)?;
    }
    Ok(FINISHED)
}

pub(super) fn workspace_append(run: &mut Run<'_>, k: &Map<String,Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let id = operator_string(k,"idname","")?;
    let filepath = operator_string(k,"filepath","")?;
    if id.is_empty() || filepath.is_empty() { return Ok(CANCELLED); }
    let Some(win) = window(run.engine,t) else { return Ok(CANCELLED); };
    let handle = if run.engine.file_path()==filepath {
        let Ok(ws) = run.engine.find(Kind::WorkSpace,id) else { return Ok(CANCELLED); };
        run.engine.screen_duplicate_workspace(ws)?
    } else {
        let payload = json!({"path":filepath,"datablocks":{"workspaces":[id]}});
        let jail = &run.jail;
        let bounds = (run.max_array_length,run.max_heap_bytes);
        let answer = run.engine.library_json_with_reader("load",&payload.to_string(),|path| {
            jail.read_bytes("workspace library",path,0,None,bounds.0,bounds.1).map_err(|e|ShimError::value(e.message))
        })?;
        let answer: Value = serde_json::from_str(&answer).map_err(|e|ShimError::invalid(e.to_string()))?;
        let Some(address) = answer.pointer("/addresses/workspaces/0").and_then(Value::as_str) else { return Ok(CANCELLED); };
        run.engine.library_id(address)?
    };
    Ok(outcome(run.engine.screen_activate_workspace(win,handle)?))
}
