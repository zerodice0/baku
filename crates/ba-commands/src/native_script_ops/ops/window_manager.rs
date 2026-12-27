use super::data_blocks::{operator_bool as flag, operator_int as int, operator_string as text};
use super::*;
use ba_core::dom::screen_session::{OperatorFormField, ScreenEditorOptions, ScreenEditorRequest, ScreenEditorRequestKind as Request, ScreenModal, ScreenModalData, ScreenRadial};
use std::sync::LazyLock;

mod xr;

const DONE: &str = "FINISHED";
const CANCEL: &str = "CANCELLED";
const MODAL: &str = "RUNNING_MODAL";
const PASS: &str = "PASS_THROUGH";

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("wm.context_modal_mouse", &["data_path_iter","data_path_item","header_text","input_scale","invert","initial_x"], any, modal_mouse),
    RunOp::new("wm.radial_control", &["data_path_primary","data_path_secondary","use_secondary","rotation_path","color_path","fill_color_path","fill_color_override_path","fill_color_override_test_path","zoom_path","image_id","secondary_tex","release_confirm"], window, radial),
    RunOp::new("wm.redraw_timer", &["type","iterations","time_limit"], window, redraw),
    RunOp::new("wm.debug_menu", &["debug_value"], window, debug),
    RunOp::new("wm.doc_view_manual", &["doc_id"], any, manual::<false>),
    RunOp::new("wm.doc_view_manual_ui_context", &[], any, manual::<true>),
    RunOp::new("wm.memory_statistics", &[], any, memory),
    RunOp::new("wm.operator_cheat_sheet", &[], any, cheat_sheet),
    RunOp::new("wm.operator_defaults", &[], any, defaults),
    RunOp::new("wm.operator_pie_enum", &["data_path","prop_string"], any, pie_enum),
    RunOp::new("wm.operator_presets_cleanup", &["operator","properties"], any, files_presets::presets::cleanup),
    RunOp::new("wm.owner_disable", &["owner_id"], any, owner::<false>),
    RunOp::new("wm.owner_enable", &["owner_id"], any, owner::<true>),
    RunOp::new("wm.properties_context_change", &["context"], any, properties),
    RunOp::new("wm.sysinfo", &["filepath"], any, sysinfo),
    RunOp::new("wm.set_stereo_3d", &["display_mode","anaglyph_type","interlace_type","use_interlace_swap","use_sidebyside_crosseyed"], window, stereo),
    RunOp::new("wm.set_working_color_space", &["convert_colors","working_space"], any, working_space),
    RunOp::new("wm.window_close", &["action"], window, windows::<0>),
    RunOp::new("wm.quit_blender", &["action"], window, windows::<4>),
    RunOp::new("wm.window_fullscreen_toggle", &[], window, windows::<1>),
    RunOp::new("wm.window_new", &[], window, windows::<2>),
    RunOp::new("wm.window_new_main", &[], window, windows::<3>),
    RunOp::new("wm.tool_set_by_brush_type", &["brush_type","space_type"], any, tool::<0>),
    RunOp::new("wm.tool_set_by_id", &["name","cycle","as_fallback","space_type"], any, tool::<1>),
    RunOp::new("wm.tool_set_by_id_hold", &["name","space_type"], any, tool::<2>),
    RunOp::new("wm.tool_set_by_index", &["index","cycle","expand","as_fallback","space_type"], any, tool::<3>),
    RunOp::new("wm.toolbar", &[], window, toolbar::<0>),
    RunOp::new("wm.toolbar_fallback_pie", &[], space_poll, toolbar::<1>),
    RunOp::new("wm.toolbar_prompt", &[], window, toolbar::<2>),
    RunOp::new("wm.xr_navigation_fly", &["mode","snap_turn_threshold","lock_location_z","lock_direction","speed_frame_based","turn_speed_factor","fly_speed_factor","speed_interpolation0","speed_interpolation1","alt_mode","alt_lock_location_z","alt_lock_direction"], xr::poll_session, xr::fly),
    RunOp::new("wm.xr_navigation_grab", &["lock_location","lock_location_z","lock_rotation","lock_rotation_z","lock_scale"], xr::poll_session, xr::grab),
    RunOp::new("wm.xr_navigation_reset", &["location","rotation","scale"], xr::poll_session, xr::reset),
    RunOp::new("wm.xr_navigation_swap_hands", &[], xr::poll_session, xr::swap),
    RunOp::new("wm.xr_navigation_teleport", &["selectable_only","force","range","ray_line_width","destination_indicator_width","hit_color","miss_color","fallback_color"], xr::poll_session, xr::teleport),
    RunOp::new("wm.xr_session_toggle", &[], view3d, xr::toggle),
];

fn any(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn view3d(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.area_space(e).is_some_and(|(kind, _)| kind == 1) }
fn space_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.area_space(e).is_some() }
fn window(e: &NativeEngine, t: &Targets, _: &str) -> bool { window_handle(e,t).is_some() }
pub(super) fn window_handle(e: &NativeEngine, t: &Targets) -> Option<Handle> { t.member("window").or_else(|| e.screen_window()) }
fn workspace(e: &NativeEngine, t: &Targets) -> Option<Handle> { t.member("workspace").or_else(|| e.screen_workspace(window_handle(e,t))) }

pub(super) fn request(e: &mut NativeEngine, t: &Targets, kind: Request, name: String) -> bool {
    let position = t.member_value("event").and_then(|event| {
        Some([i32::try_from(event.get("x")?.as_i64()?).ok()?, i32::try_from(event.get("y")?.as_i64()?).ok()?])
    });
    e.request_screen_editor(ScreenEditorRequest { kind, name, position, area: t.area, options: Default::default() })
}
fn dialog(e: &mut NativeEngine, t: &Targets, kind: Request, name: String) -> &'static str {
    if request(e,t,kind,name) { "INTERFACE" } else { CANCEL }
}
fn windows<const MODE: u8>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let Some(window) = window_handle(run.engine,t).filter(|_| run.engine.screen_editor_attached()) else { return Ok(CANCEL); };
    if MODE == 0 || MODE == 4 {
        let action = text(k,"action","")?;
        if action == "CANCEL" { return Ok(CANCEL); }
        if !matches!(action,""|"SAVE"|"DISCARD") { return Err(ShimError::value("expected SAVE, DISCARD or CANCEL")); }
        if MODE == 0 && run.engine.screen_close_window(window)? { return Ok(DONE); }
        if action == "SAVE" {
            let save = Map::from_iter([("exit".into(),json!(true))]);
            return files_presets::session::save_before_exit(run,&save,t,warnings);
        }
        if action.is_empty() && run.is_dirty() {
            let name = if MODE == 4 { "wm.quit_blender_confirm" } else { "wm.window_close_confirm" };
            return Ok(dialog(run.engine,t,Request::Editor,name.into()));
        }
        files_presets::session::recover_on_quit(run,warnings)?;
        let name = if MODE == 4 { "wm.quit_blender" } else { "wm.window_close" };
        return Ok(if request(run.engine,t,Request::Editor,name.into()) { DONE } else { CANCEL });
    }
    match MODE {
        1 => { run.engine.screen_fullscreen_toggle(window)?; },
        _ => { run.engine.screen_open_window(window,None,MODE == 3)?; },
    }
    Ok(DONE)
}
fn owner<const ENABLE: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(ws) = workspace(run.engine,t) else { return Ok(CANCEL); };
    let name = text(k,"owner_id","")?;
    Ok(if run.engine.screen_workspace_owner(ws,name,ENABLE)? { DONE } else { CANCEL })
}
fn debug(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let old = run.engine.screen_debug_value();
    if t.invoked() { return Ok(dialog(run.engine,t,Request::Editor,format!("wm.debug_menu:{old}"))); }
    run.engine.screen_set_debug_value(int(k,"debug_value",0)?.clamp(i16::MIN.into(),i16::MAX.into()));
    request(run.engine,t,Request::Editor,"wm.redraw".into());
    Ok(DONE)
}
fn document_size(doc: &ba_blend::Blend<'_>) -> usize {
    doc.blocks().last().map_or(doc.header().len_bytes(), |b| b.start + b.len)
}

fn memory(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let doc = run.engine.document();
    w.push(format!("Baku document: {} bytes, {} blocks; evaluation cache: {:?}",document_size(doc),doc.blocks().len(),run.engine.eval_cache_stats()));
    Ok(DONE)
}
fn defaults(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let Some(last) = run.redo_operator.as_mut().filter(|v| v.current(run.engine)) else {
        w.push("No operator in context".into());
        return Ok(CANCEL);
    };
    std::sync::Arc::make_mut(last).arguments.clear();
    Ok(DONE)
}
fn cheat_sheet(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    use std::fmt::Write;
    let mut ids = NATIVE.iter().map(|(id,_)| *id).chain(super::RUN_OPS.iter().copied().flatten().map(|e| e.op.id)).collect::<Vec<_>>();
    ids.sort_unstable();
    ids.dedup();
    let mut body = format!("# {} Operators\n\n",ids.len());
    for id in ids {
        let keys = spec(id).map_or(&[][..], |(keys,_)| keys);
        writeln!(body,"bpy.ops.{id}({})",keys.join(", ")).unwrap();
    }
    let id = run.engine.create_text("OperatorList.txt", &body)?;
    w.push(format!("See {} text block",run.engine.value(id)?.id_name()));
    Ok(DONE)
}

const TABS: &[(&str,i64)] = &[("TOOL",14),("RENDER",0),("OUTPUT",16),("SCENE",1),("VIEW_LAYER",13),("COMPOSITOR",20),("WORLD",2),("COLLECTION",17),("OBJECT",3),("CONSTRAINT",11),("MODIFIER",10),("SHADERFX",15),("PARTICLES",7),("PHYSICS",8),("DATA",4),("BONE",9),("BONE_CONSTRAINT",12),("MATERIAL",5),("TEXTURE",6),("STRIP",18),("STRIP_MODIFIER",19)];
pub(super) fn properties_cycle(e: &mut NativeEngine, t: &Targets, prev: bool) -> Rna<bool> {
    let Some((4,space)) = t.area_space(e) else { return Ok(false); };
    let v = e.value(space)?;
    let old = v.int("mainb");
    let mask = v.int("pathflag");
    let is_available = |id:i64| if mask != 0 { mask & (1 << id) != 0 } else { id < 3 || [13,14,16,17,20].contains(&id) || id == 3 && t.active(e).is_some() };
    let tabs: Vec<_> = TABS.iter().copied().filter(|(_,id)| is_available(*id)).collect();
    if tabs.is_empty() { return Ok(false); }
    let old = tabs.iter().position(|(_,id)| *id == old).unwrap_or(0);
    let next = if prev { (old + tabs.len() - 1) % tabs.len() } else { (old + 1) % tabs.len() };
    write_context(e,space,tabs[next].1)
}
fn write_context(e: &mut NativeEngine, space: Handle, tab: i64) -> Rna<bool> {
    e.apidata_raw(space,"mainb",Some(json!(tab)))?;
    e.apidata_raw(space,"mainbuser",Some(json!(tab)))?;
    Ok(true)
}
fn properties(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((4,space)) = t.area_space(run.engine) else { return Ok(CANCEL); };
    let context = text(k,"context","")?;
    let Some(&(_,id)) = TABS.iter().find(|(name,_)| *name == context) else { return Err(ShimError::value("invalid Properties context")); };
    write_context(run.engine,space,id)?;
    Ok(DONE)
}

fn f64_arg(k: &Map<String, Value>, key: &str, default: f64) -> Rna<f64> {
    k.get(key).map_or(Ok(default),|v| v.as_f64().filter(|v| v.is_finite()).ok_or_else(|| ShimError::value(format!("{key} requires a number"))))
}
fn event_number(t: &Targets, names: &[&str]) -> Option<f64> {
    let event = t.member_value("event")?;
    names.iter().find_map(|name| event.get(*name).and_then(Value::as_f64)).filter(|n| n.is_finite())
}
fn cancelled(t: &Targets) -> bool {
    t.member_value("event").and_then(|e| e.get("type")).and_then(Value::as_str).is_some_and(|s| matches!(s,"ESC"|"RIGHTMOUSE"))
}
fn modal_mouse(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() || cancelled(t) { return Ok(CANCEL); }
    let iter = text(k,"data_path_iter","")?;
    let path = text(k,"data_path_item","")?;
    let handles = match iter {
        "selected_objects" | "selected_editable_objects" => t.selected(run.engine)?,
        _ => match wm_context::target(run.engine,t,iter)? {
            Some((owner,prop)) => run.engine.collection_items(owner,prop)?,
            None => return Ok(CANCEL),
        },
    };
    let edits: Vec<_> = handles.into_iter().filter_map(|h| {
        let v = run.engine.operator_path_get(h,path).ok()?;
        v.is_number().then_some((h,v))
    }).collect();
    if edits.is_empty() { return Ok(CANCEL); }
    let Some(start) = event_number(t,&["x","mouse_x","mouse_region_x"]).or_else(|| k.get("initial_x").and_then(Value::as_f64)) else { return Ok(CANCEL); };
    let Some(end) = event_number(t,&["end_x","end_mouse_x","end_mouse_region_x"]) else { return Ok(MODAL); };
    let precision = if t.member_value("event").is_some_and(|e| e.get("shift").and_then(Value::as_bool)==Some(true)) { 0.05 } else { 1.0 };
    let delta = (end-start)*f64_arg(k,"input_scale",0.01)? * if flag(k,"invert",false)? { -precision } else { precision };
    let mut changed = false;
    for (h,old) in edits {
        let value = old.as_f64().unwrap_or_default()+delta;
        let value = if old.is_i64() { json!(value.round_ties_even() as i64) } else { json!(value) };
        changed |= run.engine.operator_path_set(h,path,value).unwrap_or(false);
    }
    Ok(if changed { DONE } else { CANCEL })
}
const RADIAL: &str = "wm.radial_control";
const DISTANCE: u8 = 0;
const DIAMETER: u8 = 1;
const FACTOR: u8 = 2;
const PERCENT: u8 = 3;
const ANGLE: u8 = 4;

fn radial_write(e: &mut NativeEngine, r: &ScreenRadial, v: f64) -> Rna<()> {
    let v = v.clamp(r.range[0],r.range[1]);
    e.operator_path_set(r.target,&r.path,if r.initial.is_i64() { json!(v as i64) } else { json!(v) })?;
    Ok(())
}

fn radial_pointer(r: &mut ScreenRadial, xy: [f64; 2], shifting: bool, snap: bool) -> f64 {
    if !shifting { r.precision_anchor=None; }
    let point = |p: [f64; 2]| [(p[0]-r.center[0])/r.zoom[0],(p[1]-r.center[1])/r.zoom[1]];
    let at=point(xy);
    let anchor=if shifting { Some(*r.precision_anchor.get_or_insert(r.previous)) } else { None };
    r.previous=xy;
    let (dist,angle)=if let Some(anchor)=anchor {
        let a=point(anchor);
        let angle=a[1].atan2(a[0]);
        let relative=(at[1].atan2(at[0])-angle+std::f64::consts::PI)
            .rem_euclid(std::f64::consts::TAU)-std::f64::consts::PI;
        (a[0].abs()+(at[0]-a[0])*0.1,angle+relative*0.1)
    } else { (at[0].max(0.0),at[1].atan2(at[0])) };
    let size=200.0*r.scale;
    let step=165.0*r.scale;
    let min=35.0*r.scale;
    let quantize=|v: f64, n: f64| if snap { (v/n).round()*n } else { v };
    match r.subtype {
        ANGLE => quantize(angle.rem_euclid(std::f64::consts::TAU),10f64.to_radians()),
        FACTOR => {
            let v=(size-dist)/step;
            1.0-if snap { (v*10.0).ceil()*0.1 } else { v }
        }
        PERCENT => quantize((dist-min)/step*100.0,5.0),
        DIAMETER => quantize(dist*2.0,10.0),
        _ => quantize(dist,10.0),
    }
}

fn radial(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok(CANCEL); }
    let slot=t.region.or(t.area).or_else(||window_handle(run.engine,t));
    let Some(slot)=slot else { return Ok(CANCEL); };
    let event=t.member_value("event");
    let et=event.and_then(|e|e.get("type")).and_then(Value::as_str).unwrap_or("");
    let released=event.and_then(|e|e.get("value")).and_then(Value::as_str)==Some("RELEASE");
    let modifier=|key|event.and_then(|e|e.get(key)).and_then(Value::as_bool);
    let explicit=event_number(t,&["value","number"]);
    let position=event_number(t,&["x","mouse_region_x"]).zip(event_number(t,&["y","mouse_region_y"])).map(|(x,y)|[x,y]);
    if let Some(mut modal)=run.engine.screen_modal(slot).filter(|v|v.operator==RADIAL).cloned()
        && let ScreenModalData::Radial(r)=&mut modal.data
    {
        if cancelled(t) && r.initial_event!="RIGHTMOUSE" {
            run.engine.operator_path_set(r.target,&r.path,r.initial.clone())?;
            run.engine.screen_set_modal(slot,None);
            return Ok(CANCEL);
        }
        let confirm=matches!(et,"LEFTMOUSE"|"RET"|"ENTER"|"NUMPAD_ENTER")
            || released && r.release_confirm && r.initial_event==et;
        if matches!(et,"LEFT_SHIFT"|"RIGHT_SHIFT"|"LEFTSHIFT"|"RIGHTSHIFT") {
            r.shifting=!released;
            r.precision_anchor=(!released).then_some(position.unwrap_or(r.previous));
        }
        if matches!(et,"LEFT_CTRL"|"RIGHT_CTRL"|"LEFTCTRL"|"RIGHTCTRL") {r.snapping=!released;}
        let key=et.strip_prefix("NUMPAD_").unwrap_or(et);
        let digit=match key {
            "ZERO"=>Some('0'),"ONE"=>Some('1'),"TWO"=>Some('2'),"THREE"=>Some('3'),"FOUR"=>Some('4'),
            "FIVE"=>Some('5'),"SIX"=>Some('6'),"SEVEN"=>Some('7'),"EIGHT"=>Some('8'),"NINE"=>Some('9'),
            _ if key.len()==1=>key.chars().next().filter(char::is_ascii_digit),
            _=>None,
        };
        let numeric_event=if released {false} else if matches!(et,"BACK_SPACE"|"BACKSPACE") {
            r.numeric.pop();
            true
        } else if let Some(digit)=digit {
            if r.numeric.len()<24 {r.numeric.push(digit);}
            true
        } else if matches!(key,"PERIOD"|"DECIMAL") && !r.numeric.contains('.') {
            r.numeric.push('.');
            true
        } else if matches!(key,"MINUS"|"SUBTRACT") {
            if r.numeric.starts_with('-') {r.numeric.remove(0);} else {r.numeric.insert(0,'-');}
            true
        } else {false};
        let next=explicit.or_else(|| {
            if numeric_event {
                r.numeric.parse::<f64>().ok().map(|value|if r.subtype==ANGLE { value.to_radians() } else { value })
            } else if et=="MOUSEMOVE" && r.numeric.is_empty() {
                let shift=modifier("shift").unwrap_or(r.shifting);
                let snap=modifier("ctrl").unwrap_or(r.snapping);
                position.filter(|p|*p!=r.previous).map(|point|radial_pointer(r,point,shift,snap))
            } else { None }
        });
        if let Some(next)=next.filter(|v|v.is_finite()) {
            r.current=(if r.subtype==ANGLE {next.rem_euclid(std::f64::consts::TAU)} else {next}).clamp(r.range[0],r.range[1]);
            radial_write(run.engine,r,r.current)?;
        }
        run.engine.screen_set_modal(slot,(!confirm).then_some(modal));
        return Ok(if confirm { DONE } else { MODAL });
    }
    if cancelled(t) || run.engine.screen_modal(slot).is_some() { return Ok(CANCEL); }
    let check = text(k,"use_secondary","")?;
    let second = if let Some((h,p)) = wm_context::target(run.engine,t,check)? { run.engine.operator_path_get(h,p)?.as_bool().unwrap_or(false) } else { false };
    let qualified = text(k,if second { "data_path_secondary" } else { "data_path_primary" },"")?;
    let Some((target,path)) = wm_context::target(run.engine,t,qualified)? else { return Ok(CANCEL); };
    let initial = run.engine.operator_path_get(target,path)?;
    let Some(current)=initial.as_f64() else { return Ok(CANCEL); };
    let prop=path.rsplit('.').next().unwrap_or(path);
    let subtype=match prop {
        "size"|"unprojected_radius"|"radius_px" => DIAMETER,
        "strength"|"weight"|"factor"|"opacity" => FACTOR,
        "percentage"|"render_percentage" => PERCENT,
        "angle"|"texture_angle"|"random_angle"|"mask_texture_angle" => ANGLE,
        _ => DISTANCE,
    };
    let range=if let Some((min,max))=run.engine.operator_path_int_bounds(target,path)? {
        [min as f64,max as f64]
    } else if let Some((min,max))=run.engine.operator_path_float_bounds(target,path)? {
        [min,max]
    } else {
        [0.0,match subtype { FACTOR=>1.0,PERCENT=>100.0,ANGLE=>std::f64::consts::TAU,_=>f64::from(f32::MAX) }]
    };
    let scale=f64::from(run.engine.with_user_preferences(|u|Ok(u.float(u.root(),"ui_scale").unwrap_or(1.0)))?.max(0.1));
    let mut zoom=[1.0,1.0];
    if let Some((h,p))=wm_context::target(run.engine,t,text(k,"zoom_path","")?)?
        && let Ok(Value::Array(v))=run.engine.operator_path_get(h,p)
    {
        for (z,val) in zoom.iter_mut().zip(v) {
            if let Some(val)=val.as_f64().filter(|v| v.is_finite()&&v.abs()>1e-6) { *z=val; }
        }
    }
    let xy=position.unwrap_or([0.0,0.0]);
    let offset=match subtype {
        DIAMETER=>[current*0.5,0.0],
        PERCENT=>[(current*1.65+35.0)*scale,0.0],
        FACTOR=>[(current*165.0+35.0)*scale,0.0],
        ANGLE=>[200.0*scale*current.cos(),200.0*scale*current.sin()],
        _=>[current,0.0],
    };
    let state=ScreenRadial { target,path:path.to_owned(),initial,current,center:[xy[0]-offset[0]*zoom[0],xy[1]-offset[1]*zoom[1]],
        previous:xy,precision_anchor:None,zoom,scale,range:[range[0].min(current),range[1].max(current)],subtype,
        initial_event:et.to_owned(),release_confirm:flag(k,"release_confirm",false)?,
        shifting:modifier("shift").unwrap_or(false),snapping:modifier("ctrl").unwrap_or(false),numeric:String::new() };
    if let Some(value)=explicit {
        radial_write(run.engine,&state,value)?;
        return Ok(DONE);
    }
    let mut appearance=Map::new();
    for (key,output,width) in [("rotation_path","rotation",0),("color_path","color",4),
        ("fill_color_path","fill_color",3),("fill_color_override_path","fill_color_override",3),
        ("fill_color_override_test_path","fill_color_override_active",0)] {
        let source=text(k,key,"")?;
        if source.is_empty() {continue;}
        let Some((owner,property))=wm_context::target(run.engine,t,source)? else {return Ok(CANCEL);};
        let value=run.engine.operator_path_get(owner,property)?;
        let valid=match width {
            0 if output=="rotation"=>value.is_number(),
            0=>value.is_boolean(),
            n=>value.as_array().is_some_and(|a|a.len()==n && a.iter().all(Value::is_number)),
        };
        if !valid {return Ok(CANCEL);}
        appearance.insert(output.into(),value);
    }
    let detail=json!({"properties":k,"value":current,"path":qualified,"center":state.center,"subtype":subtype,
        "range":state.range,"appearance":appearance});
    if !request(run.engine,t,Request::Editor,format!("{RADIAL}:{detail}")) { return Ok(CANCEL); }
    let pixel=xy.map(|p|p as f32);
    run.engine.screen_set_modal(slot,Some(ScreenModal{operator:RADIAL,initial_pixel:pixel,pixel,data:ScreenModalData::Radial(state)}));
    Ok(MODAL)
}
fn redraw(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !run.engine.screen_editor_attached(){return Ok(CANCEL);}
    let kind=text(k,"type","DRAW")?;
    if !matches!(kind,"DRAW"|"DRAW_SWAP"|"DRAW_WIN"|"DRAW_WIN_SWAP"|"ANIM_STEP"|"ANIM_PLAY"|"UNDO"){
        return Err(ShimError::value("unknown redraw timer type"));
    }
    let iterations=int(k,"iterations",10)?.max(1);
    let time_limit=k.get("time_limit").and_then(Value::as_f64).unwrap_or(0.0).clamp(0.,f64::from(f32::MAX));
    let region=t.region.and_then(|region|run.engine.value(region).ok()).map_or(0,|region|region.int("regiontype"));
    if !t.invoked() && matches!(kind,"DRAW"|"DRAW_SWAP") && !matches!(region,0|1){
        return Err(ShimError::unsupported("Studio can time the main editor region or header"));
    }
    let data=json!({"configure":t.invoked(),"type":kind,"iterations":iterations,"time_limit":time_limit,"region":region});
    Ok(dialog(run.engine,t,Request::Editor,format!("wm.redraw_timer:{data}")))
}
fn pie_enum(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let root = text(k,"data_path","")?;
    let prop = text(k,"prop_string","")?;
    let path = format!("{root}.{prop}");
    let Some((h,p)) = wm_context::target(run.engine,t,&path)? else { return Ok(CANCEL); };
    let items = run.engine.operator_path_enum(h,p)?;
    if items.is_empty() { return Ok(CANCEL); }
    Ok(dialog(run.engine,t,Request::MenuPie,format!("wm.operator_pie_enum:{}",json!([path,items]))))
}

type ManualMap = Vec<(String,Vec<(String,String)>)>;
static MANUAL: LazyLock<ManualMap> = LazyLock::new(|| serde_json::from_str(include_str!("files_presets/manual_reference.json")).expect("manual reference"));
fn manual<const UI: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let doc_id = if UI { t.member_value("button_prop").and_then(|v| v.get("doc_id")).and_then(Value::as_str).unwrap_or("") } else { text(k,"doc_id","")? };
    if doc_id.is_empty() { return Ok(CANCEL); }
    let raw = doc_id.to_ascii_lowercase();
    let key = if doc_id.split('.').next().is_some_and(|s| s.chars().next().is_some_and(char::is_uppercase)) { format!("bpy.types.{raw}") }
        else if raw.starts_with("bpy.") { raw } else { format!("bpy.ops.{raw}") };
    for (prefix,mapping) in MANUAL.iter() {
        if let Some((_,suffix)) = mapping.iter().find(|(glob,_)| files_presets::browser::glob_match(glob.as_bytes(),key.as_bytes(),false)) {
            return Ok(if request(run.engine,t,Request::Url,format!("{prefix}{suffix}")) { DONE } else { CANCEL });
        }
    }
    w.push(format!("No manual reference for {doc_id}"));
    Ok(CANCEL)
}
fn sysinfo(run: &mut Run<'_>, k: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let path = text(k,"filepath","")?;
    if path.is_empty() { return Ok(CANCEL); }
    let dest = files_presets::checked_path(run,"sysinfo",path,true)?;
    let doc = run.engine.document();
    let content = format!("Baku {}\nPlatform: {} {}\nBlend version: {}\nDocument size: {} bytes\n",env!("CARGO_PKG_VERSION"),std::env::consts::OS,std::env::consts::ARCH,doc.header().version,document_size(doc));
    let journal = run.commands.files();
    let mut key = None;
    let saved = run.jail.write("sysinfo",&dest.to_string_lossy(),content.as_bytes(),&mut |p| { key = journal.before_write(p)?; Ok(()) })
        .map_err(|e| ShimError::value(e.message))?;
    if let Some(key) = key { journal.after_write(&key); }
    run.files.push(saved.to_string_lossy().into_owned());
    Ok(DONE)
}
fn stereo(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    const MODES:&[&str]=&["ANAGLYPH","INTERLACE","TIMESEQUENTIAL","SIDEBYSIDE","TOPBOTTOM"];
    const ANAGLYPH:&[&str]=&["RED_CYAN","GREEN_MAGENTA","YELLOW_BLUE"];
    const INTERLACE:&[&str]=&["ROW_INTERLEAVED","COLUMN_INTERLEAVED","CHECKERBOARD"];
    let Some(w) = window_handle(run.engine,t).filter(|_|run.engine.screen_editor_attached()) else { return Ok(CANCEL); };
    let Some(format) = run.engine.ptr(w,"stereo3d_format")? else { return Ok(CANCEL); };
    if t.invoked() {
        let format=run.engine.value(format)?;
        let entry=|v: &[&'static str],key|v.get(format.int(key) as usize).copied().unwrap_or(v[0]);
        let flags=format.int("flag");
        let settings=json!({"display_mode":entry(MODES,"display_mode"),"anaglyph_type":entry(ANAGLYPH,"anaglyph_type"),
            "interlace_type":entry(INTERLACE,"interlace_type"),"use_interlace_swap":flags&1!=0,"use_sidebyside_crosseyed":flags&2!=0});
        return Ok(dialog(run.engine,t,Request::Editor,format!("wm.set_stereo_3d:{settings}")));
    }
    let choice = |key, strings: &[&str]| -> Rna<Option<i64>> {
        if !k.contains_key(key) { return Ok(None); }
        let value = text(k,key,"")?;
        strings.iter().position(|&s|s==value).map(|n|Some(n as i64)).ok_or_else(|| ShimError::value(format!("invalid {key}")))
    };
    let mode = choice("display_mode",MODES)?;
    for (field, val) in [("display_mode",mode),("anaglyph_type",choice("anaglyph_type",ANAGLYPH)?),
        ("interlace_type",choice("interlace_type",INTERLACE)?)] {
        if let Some(val) = val { run.engine.apidata_raw(format,field,Some(json!(val)))?; }
    }
    let flag_old = run.engine.value(format)?.int("flag");
    let mut next = flag_old;
    for (key, mask) in [("use_interlace_swap",1),("use_sidebyside_crosseyed",2)] {
        if k.contains_key(key) { next = (next & !mask) | if flag(k,key,false)? { mask } else { 0 }; }
    }
    if next != flag_old { run.engine.apidata_raw(format,"flag",Some(json!(next)))?; }
    Ok(DONE)
}

fn working_space(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if run.engine.session_jobs().next().is_some() {
        w.push("Can't change working space while jobs are running".into());
        return Ok(CANCEL);
    }
    if run.engine.has_dirty_images() {
        w.push("Can't change working space with modified images, save them first".into());
        return Ok(CANCEL);
    }
    let choices=run.engine.ocio_scene_linear_spaces()?;
    let default=choices.iter().find(|(_,interop)|interop=="lin_rec709_scene")
        .or_else(||choices.first()).map(|(name,_)|name.as_str()).unwrap_or("");
    let space = text(k,"working_space",if t.invoked() {default} else {""})?;
    if space.is_empty() || run.engine.apidata_global("colorspace.working_space").as_str() == Some(space) {
        return Ok(CANCEL);
    }
    let convert = flag(k,"convert_colors",true)?;
    if t.invoked() {
        let properties=Map::from_iter([("working_space".into(),json!(space)),("convert_colors".into(),json!(convert))]);
        let choices=choices.into_iter().filter(|(_,id)|matches!(id.as_str(),"lin_rec709_scene"|"lin_rec2020_scene"|"lin_ap1_scene"))
            .map(|(name,_)|(name.clone(),name)).collect();
        run.engine.request_screen_editor(ScreenEditorRequest{
            kind:Request::Editor,name:"wm.set_working_color_space".into(),position:None,area:t.area,
            options:ScreenEditorOptions::OperatorForm {
                title:"Set Working Color Space",submit:"Apply",properties,region:t.region,target:None,
                fields:vec![
                    OperatorFormField{key:"working_space",label:"Working Space",choices,multiline:false},
                    OperatorFormField{key:"convert_colors",label:"Convert Colors",choices:Vec::new(),multiline:false},
                ],
            },
        });
        return Ok("INTERFACE");
    }
    if !run.engine.set_working_color_space(space,convert)? { return Ok(CANCEL); }
    crate::render_executor::reset();
    request(run.engine,t,Request::Editor,"wm.redraw".into());
    Ok(DONE)
}

static TOOLS: LazyLock<Value> = LazyLock::new(|| serde_json::from_str(include_str!("files_presets/toolbar_defaults.json")).expect("toolbar reference"));
const OBJECT_MODES: &[&str] = &["EDIT_MESH","EDIT_CURVE","EDIT_SURFACE","EDIT_TEXT","EDIT_ARMATURE","EDIT_METABALL","EDIT_LATTICE","EDIT_CURVES","EDIT_GREASE_PENCIL","EDIT_POINTCLOUD","POSE","SCULPT","PAINT_WEIGHT","PAINT_VERTEX","PAINT_TEXTURE","PARTICLE","OBJECT","","","","","","SCULPT_CURVES","PAINT_GREASE_PENCIL","SCULPT_GREASE_PENCIL","WEIGHT_GREASE_PENCIL","VERTEX_GREASE_PENCIL"];
fn tool_group(v: &Value) -> bool { v.get(0).is_some_and(Value::is_array) }
/// `WorkSpace.tools.from_space_*`: the tool of a space and mode, `[idname, idname_fallback,
/// use_brushes, use_paint_canvas, brush_type]`. A mode without a chosen tool has the
/// toolbar's default: its brush, or box select.
pub(in super::super) fn workspace_tool_state(e: &NativeEngine, ws: Handle, space: i64, mode: i64) -> Rna<Value> {
    let index = usize::try_from(mode).ok();
    let (space_name, mode_name) = match space {
        1 => ("VIEW_3D", index.and_then(|i| OBJECT_MODES.get(i).copied())),
        6 => ("IMAGE_EDITOR", index.and_then(|i| ["VIEW", "PAINT", "MASK", "UV"].get(i).copied())),
        8 => ("SEQUENCE_EDITOR", index.and_then(|i| i.checked_sub(1))
            .and_then(|i| ["SEQUENCER", "PREVIEW", "SEQUENCER_PREVIEW"].get(i).copied())),
        16 => ("NODE_EDITOR", Some("")),
        _ => return Ok(Value::Null),
    };
    let Some(mode_name) = mode_name else { return Ok(Value::Null); };
    let mut slots: Vec<&Value> = TOOLS[space_name][""].as_array().into_iter().flatten().collect();
    if !mode_name.is_empty() { slots.extend(TOOLS[space_name][mode_name].as_array().into_iter().flatten()); }
    let mut tools = slots.iter().flat_map(|&v| if tool_group(v) { v.as_array().map_or(&[][..], Vec::as_slice) } else { std::slice::from_ref(v) });
    let chosen = e.screen_workspace_tool(ws, space, mode, false)?.filter(|id| !id.is_empty());
    let fallback = e.screen_workspace_tool(ws, space, mode, true)?.unwrap_or("");
    let idname = chosen.unwrap_or_else(|| {
        if tools.clone().any(|v| v[0].as_str() == Some("builtin.brush")) { "builtin.brush" } else { "builtin.select_box" }
    });
    let definition = tools.find(|v| v[0].as_str() == Some(idname));
    let option = |name: &str| definition.is_some_and(|v| v[3].as_array().is_some_and(|options| options.iter().any(|o| o == name)));
    let brush_type = definition.and_then(|v| v[2].as_str()).unwrap_or("ANY");
    Ok(json!([idname, fallback, option("USE_BRUSHES"), option("USE_PAINT_CANVAS"), brush_type]))
}
fn tools<'a>(run: &Run<'_>, t: &Targets, k: &'a Map<String, Value>) -> Rna<Option<(i64,i64,Vec<&'static Value>)>> {
    let current = t.area_space(run.engine);
    let name = text(k,"space_type","")?;
    let inferred = current.map(|(ty,_)| ty).unwrap_or(0);
    let ty = match name { "" => inferred, "VIEW_3D" => 1, "IMAGE_EDITOR" => 6, "NODE_EDITOR" => 16, "SEQUENCE_EDITOR" => 8, _ => return Ok(None) };
    let raw = current.and_then(|(kind,h)| (kind==ty).then(||run.engine.value(h).ok()).flatten());
    let (space,mode,mode_name) = match ty {
        1 => {
            let active = t.active(run.engine);
            let mode = active.map_or("OBJECT",|h|run.object_mode(h));
            let name = if mode == "EDIT" {
                match active.and_then(|h|run.engine.value(h).ok()).map_or(0,|v|v.int("type")) {
                    1=>"EDIT_MESH",2=>"EDIT_CURVE",3=>"EDIT_SURFACE",4=>"EDIT_TEXT",5=>"EDIT_METABALL",22=>"EDIT_LATTICE",25=>"EDIT_ARMATURE",27=>"EDIT_CURVES",28=>"EDIT_POINTCLOUD",30=>"EDIT_GREASE_PENCIL",_=>"OBJECT",
                }
            } else { match mode { "WEIGHT_PAINT"=>"PAINT_WEIGHT","VERTEX_PAINT"=>"PAINT_VERTEX","TEXTURE_PAINT"=>"PAINT_TEXTURE","PARTICLE_EDIT"=>"PARTICLE",other=>other } };
            ("VIEW_3D",OBJECT_MODES.iter().position(|&n|n==name).unwrap_or(16) as i64,name)
        }
        6 => { let m = raw.map_or(0,|v|v.int("mode")).clamp(0,3); ("IMAGE_EDITOR",m,["VIEW","PAINT","MASK","UV"][m as usize]) }
        8 => { let m = raw.map_or(1,|v|v.int("view")).clamp(1,3); ("SEQUENCE_EDITOR",m,["SEQUENCER","PREVIEW","SEQUENCER_PREVIEW"][m as usize-1]) }
        16 => ("NODE_EDITOR",0,""),
        _ => return Ok(None),
    };
    let mut slots: Vec<_> = TOOLS[space][""].as_array().into_iter().flatten().collect();
    if !mode_name.is_empty() { slots.extend(TOOLS[space][mode_name].as_array().into_iter().flatten()); }
    Ok(Some((ty,mode,slots)))
}
fn tool<const MODE: u8>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some((ty,mode,slots)) = tools(run,t,k)? else { return Ok(CANCEL); };
    let Some(ws) = workspace(run.engine,t) else { return Ok(CANCEL); };
    let fallback = flag(k,"as_fallback",false)?;
    let active = run.engine.screen_workspace_tool(ws,ty,mode,fallback)?;
    let mut flat = slots.iter().flat_map(|&v| {
        if tool_group(v) { v.as_array().unwrap().as_slice() } else { std::slice::from_ref(v) }
    });
    let chosen = match MODE {
        0 => {
            let ty = text(k,"brush_type","")?;
            flat.find(|v| v[2].as_str()==Some(ty) && v[3].as_array().is_some_and(|opts|opts.iter().any(|o|o=="USE_BRUSHES"))
                && !matches!(v[0].as_str(),Some("builtin.arc"|"builtin.curve"|"builtin.line"|"builtin.box"|"builtin.circle"|"builtin.polyline")))
                .or_else(|| slots.iter().find(|v|v[0].as_str()==Some("builtin.brush")).copied())
        }
        3 => {
            let Ok(i) = usize::try_from(int(k,"index",0)?) else { return Ok(CANCEL); };
            if flag(k,"expand",true)? { flat.nth(i) } else { slots.get(i).copied().map(|v| if tool_group(v) { v.as_array().unwrap().iter().find(|v|v[0].as_str()==active).unwrap_or(&v[0]) } else { v }) }
        }
        _ => { let id = text(k,"name","")?; flat.find(|v|v[0].as_str()==Some(id)) }
    };
    let Some(mut id) = chosen.and_then(|v|v[0].as_str()) else { return Ok(CANCEL); };
    if flag(k,"cycle",false)? && let Some(group) = slots.iter().filter(|v|tool_group(v)).filter_map(|v|v.as_array())
        .find(|group|group.iter().any(|v|v[0].as_str()==Some(id)))
        && let Some(i) = group.iter().position(|v|v[0].as_str()==active)
    {
        id = group[(i + 1) % group.len()][0].as_str().unwrap_or(id);
    }
    if MODE == 2 && t.invoked() && !cancelled(t) {
        if event_number(t,&["duration"]).is_none() { return Ok(MODAL); }
    }
    if MODE == 2 && cancelled(t) { return Ok(CANCEL); }
    run.engine.screen_set_workspace_tool(ws,ty,mode,id,fallback)?;
    Ok(DONE)
}
fn toolbar<const MODE: u8>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok(CANCEL); }
    let Some((ty,mode,slots)) = tools(run,t,k)? else { return Ok(PASS); };
    let id = ["wm.toolbar","wm.toolbar_fallback_pie","wm.toolbar_prompt"][MODE as usize];
    if MODE==1 {
        let Some(group)=slots.iter().copied().filter(|entry|tool_group(entry)).filter_map(Value::as_array)
            .find(|group|group.iter().any(|entry|entry[0]=="builtin.select")) else{return Ok(PASS);};
        let Some(workspace)=workspace(run.engine,t) else{return Ok(PASS);};
        let active=run.engine.screen_workspace_tool(workspace,ty,mode,false)?;
        let as_fallback=!group.iter().any(|entry|entry[0].as_str()==active);
        let data=json!({"items":group,"as_fallback":as_fallback});
        return Ok(if request(run.engine,t,Request::MenuPie,format!("{id}:{data}")){DONE}else{CANCEL});
    }
    Ok(if request(run.engine,t,Request::Editor,format!("{id}:{}",json!(slots))) { MODAL } else { CANCEL })
}
