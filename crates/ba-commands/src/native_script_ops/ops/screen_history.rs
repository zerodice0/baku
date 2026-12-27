use super::data_blocks::{operator_int, operator_string};
use super::window_manager::{request, window_handle};
use super::*;
use ba_core::dom::screen_session::ScreenEditorRequestKind as Request;
use base64::Engine as _;

const DONE: &str = "FINISHED";
const CANCEL: &str = "CANCELLED";
const PASS: &str = "PASS_THROUGH";
const SCREENSHOT: &[&str] = &["filepath","hide_props_region","check_existing","filter_blender","filter_backup","filter_image","filter_movie","filter_python","filter_font","filter_sound","filter_text","filter_archive","filter_btx","filter_alembic","filter_usd","filter_obj","filter_volume","filter_folder","filter_blenlib","filemode","show_multiview","use_multiview","display_type","sort_method"];

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("screen.actionzone", &["modifier"], zone_poll, actionzone),
    RunOp::new("screen.area_dupli", &[], area_poll, duplicate),
    RunOp::new("screen.region_blend", &[], always, blend),
    RunOp::new("screen.screenshot", SCREENSHOT, capture_poll, screenshot::<false>),
    RunOp::new("screen.screenshot_area", SCREENSHOT, capture_poll, screenshot::<true>),
    RunOp::new("screen.redo_last", &[], screen_poll, redo),
    RunOp::new("screen.repeat_history", &["index"], screen_poll, repeat::<false>),
    RunOp::new("screen.repeat_last", &[], screen_poll, repeat::<true>),
    RunOp::new("screen.space_context_cycle", &["direction"], context_poll, context_cycle),
];

fn always(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }
fn screen_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { e.screen_active(window_handle(e,t)).is_some() }
fn area_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.area.is_some_and(|a|e.value(a).is_ok_and(|v|v.ptr("global")==0))
        && e.screen_active(window_handle(e,t)).is_some_and(|s|e.value(s).is_ok_and(|v|v.int("temp")==0))
}
fn capture_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { e.screen_editor_attached() && window_handle(e,t).is_some() }
fn context_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool { t.area_space(e).is_some_and(|(ty,_)| matches!(ty,4|19)) }
fn zone_poll(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.member_value("event").and_then(|v| v.get("action_zone")).and_then(Value::as_str).is_some() && screen_poll(e,t,"")
}
fn duplicate(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() || !run.engine.screen_editor_attached() { return Ok(CANCEL); }
    let Some(window) = window_handle(run.engine,t) else { return Ok(CANCEL); };
    run.engine.screen_open_window(window,t.area,false)?;
    Ok(DONE)
}
fn actionzone(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok(CANCEL); }
    let Some(event) = t.member_value("event") else { return Ok(PASS); };
    let zone = event.get("action_zone").and_then(Value::as_str).unwrap_or("");
    let modifier = operator_int(k,"modifier",0)?.clamp(0,2);
    if event.get("type").and_then(Value::as_str)==Some("ESC") { return Ok(CANCEL); }
    match zone {
        "REGION_SCROLL" | "" => Ok(PASS),
        "FULLSCREEN" => {
            let Some(window) = window_handle(run.engine,t) else { return Ok(CANCEL); };
            Ok(if run.engine.screen_full_area(window,t.area,0,true)? { DONE } else { CANCEL })
        }
        "REGION" => {
            let (Some(area),Some(region)) = (t.area,t.region) else { return Ok(CANCEL); };
            let raw = run.engine.value(region)?;
            let (align,flags) = (raw.int("alignment"),raw.int("flag"));
            run.engine.screen_region_geometry(area,region,align,flags^1)?;
            Ok(DONE)
        }
        "REGION_QUAD" => {
            let read = |key| event.get(key).and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok());
            let Some(area)=t.area else {return Ok(CANCEL);};
            let (Some(x),Some(y))=(read("end_x"),read("end_y")) else {return Ok("RUNNING_MODAL");};
            Ok(if run.engine.screen_quad_resize(area,[x,y],event.get("ctrl").and_then(Value::as_bool)==Some(true))? { DONE } else { CANCEL })
        }
        "AREA" => {
            if modifier == 1 { return duplicate(run,k,t,w); }
            if event.get("end_x").is_none() { return Ok("RUNNING_MODAL"); }
            let end = |key| event.get(key).and_then(Value::as_i64).and_then(|v| i32::try_from(v).ok());
            let (Some(area),Some(x),Some(y)) = (t.area,end("end_x"),end("end_y")) else { return Ok(CANCEL); };
            let Some(screen) = run.engine.screen_active(window_handle(run.engine,t)) else { return Ok(CANCEL); };
            if modifier == 2 {
                let Some(target) = run.engine.screen_area_at(screen,[x,y]).filter(|&target|target!=area) else { return Ok(CANCEL); };
                run.engine.screen_swap_areas(area,target)?;
                return Ok(DONE);
            }
            let rect = run.engine.screen_area_rect(area)?;
            if let Some(other) = run.engine.screen_area_at(screen,[x,y]).filter(|&target|target!=area) {
                return Ok(if run.engine.screen_join_areas(screen,area,other)? { DONE } else { CANCEL });
            }
            let start = [end("x").unwrap_or(x),end("y").unwrap_or(y)];
            let axis = usize::from(y.abs_diff(start[1]) > x.abs_diff(start[0]));
            let size = rect.hi[axis] - rect.lo[axis];
            if size <= 0 { return Ok(CANCEL); }
            let factor = ([x,y][axis] - rect.lo[axis]) as f32 / size as f32;
            Ok(if run.engine.screen_split_area(screen,area,axis,factor)? { DONE } else { CANCEL })
        }
        _ => Ok(PASS),
    }
}
fn blend(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok(CANCEL); }
    let Some(event) = t.member_value("event").filter(|v|v.get("type").and_then(Value::as_str)==Some("TIMERREGION")) else { return Ok(PASS); };
    let (Some(region),Some(area),Some(elapsed)) = (t.region,t.area,event.get("time_duration").and_then(Value::as_f64)) else { return Ok(PASS); };
    let raw = run.engine.value(region)?;
    let hide = event.get("hide").and_then(Value::as_bool).unwrap_or(false);
    let elapsed = elapsed.max(0.0);
    let timeout = 0.22;
    let alpha = if hide { 0.9 - 1.0/60.0 - elapsed/timeout } else { elapsed/timeout }.clamp(0.0,1.0);
    if elapsed >= timeout {
        let (align,flags) = (raw.int("alignment"),(raw.int("flag")&!1) | i64::from(hide));
        run.engine.screen_region_geometry(area,region,align,flags)?;
    }
    let _ = request(run.engine,t,Request::Editor,format!("screen.region_blend:{}",json!([region.token(),alpha*(2.0-alpha)])));
    Ok("FINISHED|PASS_THROUGH")
}

fn redo(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if t.invoked() && let Some(last) = run.redo_operator.as_ref().filter(|v|v.current(run.engine)) {
        let data = format!("screen.redo_last:{}",json!([last.id,last.arguments]));
        request(run.engine,t,Request::Panel,data);
    }
    Ok(CANCEL)
}
fn history_item(id: &str) -> bool {
    redo_eligible(id) && ba_bl_ops::find_spec(id).is_none_or(|spec| !spec.options.contains(&"DEPENDS_ON_CURSOR"))
}

fn repeat_item(report:&ba_core::dom::screen_session::InfoReport) -> bool {
    report.operator.as_ref().is_some_and(|(id,_)|report.script.is_some() || history_item(id))
}

pub(super) fn script_repeat_entry(
    run:&Run<'_>, id:&str, k:&Map<String,Value>, t:&Targets,
) -> Rna<Option<(String,std::sync::Arc<ScriptOperatorReplay>)>> {
    if !screen_poll(run.engine,t,"") || !run.operators.is_empty() || run.script_repeat.is_some() {return Ok(None);}
    if id=="screen.repeat_last" {
        let Some(last)=&run.redo_operator else {return Ok(None);};
        let RepeatTargets::Script(replay)=&last.targets else {return Ok(None);};
        return Ok(Some((last.id.clone(),replay.clone())));
    }
    if id!="screen.repeat_history" || t.invoked() {return Ok(None);}
    let index=operator_int(k,"index",0)?.max(0) as usize;
    let history=run.engine.info_reports();
    Ok(history.reports.iter().filter(|report|repeat_item(report)).nth(index)
        .and_then(|report|Some((report.operator.as_ref()?.0.clone(),report.script.as_ref()?.clone()))))
}

fn repeat<const LAST: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    if !LAST && t.invoked() {
        let mut rows: Vec<_> = run.engine.info_reports().reports.iter().filter(|v|repeat_item(v))
            .filter_map(|v|v.operator.as_ref()).enumerate().map(|(i,(op,args))|json!([i,op,args])).collect();
        rows.reverse();
        if rows.is_empty() { return Ok(CANCEL); }
        return Ok(if request(run.engine,t,Request::Menu,format!("screen.repeat_history:{}",json!(rows))) { "INTERFACE" } else { CANCEL });
    }
    let index = operator_int(k,"index",0)?.max(0) as usize;
    let call = if LAST {
        run.redo_operator.as_ref().filter(|v|v.current(run.engine)&&history_item(&v.id))
            .and_then(|v| {
                let RepeatTargets::Native(targets)=&v.targets else {return None;};
                Some((v.id.clone(),v.arguments.clone(),targets.clone()))
            })
    } else {
        run.engine.info_reports().reports.iter().filter(|v|repeat_item(v)).nth(index)
            .filter(|v|v.script.is_none()).and_then(|v|v.operator.as_ref())
            .map(|(op,args)|(op.clone(),args.clone(),t.clone()))
    };
    let Some((id,args,targets)) = call else { return Ok(if LAST { CANCEL } else { DONE }); };
    if run.policy.operator_arguments_refusal(&id,&args).is_some() { return Ok(CANCEL); }
    let op = extension(&id);
    if op.is_some_and(|p|!extension_poll(p,run,&targets)) { return Ok(CANCEL); }
    let before = run.engine.checkpoint();
    let status = if let Some(entry)=run_operator(&id) { (entry.body)(run,&args,&targets,w)? }
        else { run.engine.transaction(|e|execute(e,&id,op,&args,&targets,w))? };
    if status.split('|').any(|s| s == DONE) && run.engine.authored_changed_since(&before) {
        run.engine.record_info_report(format!("bpy.ops.{id}({})",json!(args)),"OPERATOR",Some((id.clone(),args.clone())));
        run.redo_operator = Some(std::sync::Arc::new(RedoOperator {
            id,arguments:args,targets:RepeatTargets::Native(targets),before,after:run.engine.checkpoint(),generation:run.engine.doc_generation(),
        }));
    }
    Ok(if LAST { CANCEL } else { DONE })
}

fn context_cycle(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok(CANCEL); }
    let prev = match operator_string(k,"direction","NEXT")? { "NEXT"=>false,"PREV"=>true,_=>return Err(ShimError::value("invalid direction")) };
    if t.area_space(run.engine).is_some_and(|(ty,_)|ty==4) {
        return Ok(if super::window_manager::properties_cycle(run.engine,t,prev)? { DONE } else { CANCEL });
    }
    const ORDER: [i64; 16] = [0,12,7,1,13,17,6,19,4,5,14,8,3,2,15,18];
    run.engine.edit_user_preference(|u| {
        let path = "space_data.section_active";
        let current = u.int(u.root(),path).unwrap_or(0);
        let dev = u.int(u.root(),"flag").unwrap_or(0) & (1<<10) != 0;
        let order = &ORDER[..ORDER.len()-usize::from(!dev)];
        let at = order.iter().position(|&n|n==current);
        let next = match at {
            Some(at) if prev => (at+order.len()-1)%order.len(),
            Some(at) => (at+1)%order.len(),
            None if prev => order.len()-1,
            None => 0,
        };
        u.set_int(u.root(),path,order[next])?;
        Ok(())
    })?;
    Ok(DONE)
}

fn screenshot<const AREA: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let id = if AREA { "screen.screenshot_area" } else { "screen.screenshot" };
    let path = operator_string(k,"filepath","")?;
    let Some(capture) = t.member_value("window_capture") else {
        return Ok(if request(run.engine,t,Request::Editor,format!("{id}:{}",json!(k))) { "RUNNING_MODAL" } else { CANCEL });
    };
    if path.is_empty() { return Ok(CANCEL); }
    let get = |name| capture.get(name).and_then(Value::as_u64).and_then(|n| u32::try_from(n).ok());
    let (Some(width),Some(height),Some(rgba)) = (get("width"),get("height"),capture.get("rgba").and_then(Value::as_str)) else { return Ok(CANCEL); };
    let bytes = base64::engine::general_purpose::STANDARD.decode(rgba).map_err(|e| ShimError::value(e.to_string()))?;
    let pixels = u64::from(width) * u64::from(height);
    if pixels == 0 || pixels != (bytes.len() / 4) as u64 || bytes.len() % 4 != 0 {
        return Err(ShimError::value("invalid window capture dimensions"));
    }
    let Some(image) = image::RgbaImage::from_raw(width,height,bytes) else { return Err(ShimError::value("invalid window capture dimensions")); };
    let rgba = if AREA {
        let Some(area) = t.area else { return Ok(CANCEL); };
        let bounds = run.engine.screen_area_rect(area)?;
        let win = window_handle(run.engine,t).and_then(|h|run.engine.value(h).ok());
        let wx = win.map_or(width as i64,|w|w.int("sizex")).max(1) as f64;
        let wy = win.map_or(height as i64,|w|w.int("sizey")).max(1) as f64;
        let x = |i:i32| (f64::from(i)*f64::from(width)/wx).round().clamp(0.0,f64::from(width)) as u32;
        let y = |i:i32| (f64::from(i)*f64::from(height)/wy).round().clamp(0.0,f64::from(height)) as u32;
        let (x0,x1,y0,y1) = (x(bounds.lo[0]),x(bounds.hi[0].saturating_add(1)),height-y(bounds.hi[1].saturating_add(1)),height-y(bounds.lo[1]));
        if x0>=x1 || y0>=y1 { return Ok(CANCEL); }
        image::imageops::crop_imm(&image,x0,y0,x1-x0,y1-y0).to_image()
    } else { image };
    let adjusted;
    let path = if std::path::Path::new(path).extension().is_none() {
        adjusted = format!("{path}.png");
        &adjusted
    } else { path };
    let dest = files_presets::checked_path(run,"screenshot",path,true)?;
    let format = image::ImageFormat::from_path(&dest).map_err(|e| ShimError::value(e.to_string()))?;
    let mut data = std::io::Cursor::new(Vec::new());
    let picture = image::DynamicImage::ImageRgba8(rgba);
    let picture = if format == image::ImageFormat::Jpeg { image::DynamicImage::ImageRgb8(picture.into_rgb8()) } else { picture };
    picture.write_to(&mut data,format).map_err(|e| ShimError::value(e.to_string()))?;
    let mut key = None;
    let journal = run.commands.files();
    let saved = run.jail.write("screenshot",&dest.to_string_lossy(),data.get_ref(),&mut |p| { key = journal.before_write(p)?; Ok(()) })
        .map_err(|err| ShimError::value(err.message))?;
    if let Some(key) = key { journal.after_write(&key); }
    run.files.push(saved.to_string_lossy().into_owned());
    Ok(DONE)
}
