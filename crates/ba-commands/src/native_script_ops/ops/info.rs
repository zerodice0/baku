use super::*;
use super::data_blocks::{operator_bool, operator_int, operator_string};
use ba_core::dom::screen_session::{InfoReport, ScreenEditorRequest, ScreenEditorRequestKind};

fn always(_: &NativeEngine, _: &Targets, _: &str) -> bool { true }

fn selection_action<'a>(k: &'a Map<String, Value>, key: &str, choices: &[&'a str]) -> Rna<&'a str> {
    let action = operator_string(k, key, choices[0])?;
    if choices.contains(&action) { Ok(action) } else { Err(ShimError::value(format!("invalid {key}: {action}"))) }
}
pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("info.report_copy", &[], active, copy),
    RunOp::new("info.report_delete", &[], active, delete),
    RunOp::new("info.report_replay", &[], active, replay),
    RunOp::new("info.reports_display_update", &[], always, banner),
    RunOp::new("info.select_all", &["action"], active, select_all),
    RunOp::new("info.select_box", &["xmin", "xmax", "ymin", "ymax", "wait_for_input", "mode"], region, select_box),
    RunOp::new("info.select_pick", &["report_index", "extend"], region, select_pick),
];

fn active(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    t.member("space_data").or_else(|| t.area.and_then(|a| e.ptr(a, "spacedata.first").ok().flatten()))
        .is_some_and(|space| e.value(space).is_ok_and(|v| v.ty() == "SpaceInfo"))
}

fn region(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    active(e, t, mode) && t.region.is_some_and(|r| e.value(r).is_ok_and(|v| v.int("regiontype") == 0))
}

fn copy(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let text = {
        let state = run.engine.info_reports();
        let mut text = String::new();
        for report in state.reports.iter().filter(|r| r.selected) {
            text.push_str(&report.text);
            text.push('\n');
        }
        text
    };
    if let Some(buffer) = run.commands.clipboard() { buffer.clone_from(&text); }
    run.engine.request_screen_editor(ScreenEditorRequest {
        kind: ScreenEditorRequestKind::Editor, name: "info.report_copy:".to_owned() + &text,
        position: None, area: t.area, options: Default::default(),
    });
    Ok("FINISHED")
}

fn delete(run: &mut Run<'_>, _: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut state = run.engine.info_reports();
    let before = state.reports.len();
    state.reports.retain(|r| !r.selected);
    if before != state.reports.len() { state.revision = state.revision.wrapping_add(1); }
    if !state.reports.iter().any(|r| r.level != "OPERATOR") {
        state.banner = None;
        state.banner_progress = None;
    }
    Ok("FINISHED")
}

fn replay(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, w: &mut Vec<String>) -> Rna<&'static str> {
    let calls: Vec<_> = run.engine.info_reports().reports.iter().filter(|r| r.selected).filter_map(|r| r.operator.clone()).collect();
    let mut count = 0;
    for (id, args) in calls {
        if !redo_eligible(&id) || run.policy.operator_arguments_refusal(&id, &args).is_some() { continue; }
        let op = extension(&id);
        if op.is_some_and(|op| !extension_poll(op, run, t)) { continue; }
        let status = if let Some(entry) = run_operator(&id) {
            (entry.body)(run, &args, t, w)?
        } else {
            run.engine.transaction(|e| execute(e, &id, op, &args, t, w))?
        };
        count += usize::from(status.split('|').any(|s| s == "FINISHED"));
    }
    Ok(if count == 0 { "CANCELLED" } else { "FINISHED" })
}

fn banner(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("CANCELLED"); }
    let timer = t.member_value("event").and_then(|e| e.get("type")).and_then(Value::as_str);
    if !timer.is_some_and(|s| s.starts_with("TIMER")) { return Ok("PASS_THROUGH"); }
    run.engine.session_jobs_poll()?;
    let mut state = run.engine.info_reports();
    let Some((start, error)) = state.banner else { return Ok("PASS_THROUGH"); };
    let elapsed = start.elapsed().as_secs_f32();
    let timeout = if error { 10.0 } else { 5.0 };
    if elapsed > timeout {
        state.banner = None;
        state.banner_progress = None;
        return Ok("FINISHED");
    }
    let progress = (elapsed / timeout).powi(2) * timeout;
    let width = ((timeout - progress) / 0.25).min(1.0);
    state.banner_progress = Some((width, elapsed.powi(2).min(1.0)));
    Ok("FINISHED|PASS_THROUGH")
}

fn select_all(run: &mut Run<'_>, k: &Map<String, Value>, _: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let action = selection_action(k, "action", &["SELECT", "DESELECT", "INVERT", "TOGGLE"])?;
    let mut state = run.engine.info_reports();
    let select = action == "SELECT" || action == "TOGGLE" && !state.reports.iter().any(|r| r.selected);
    let mut changed = false;
    for report in &mut state.reports {
        let next = if action == "INVERT" { !report.selected } else { select };
        changed |= next != report.selected;
        report.selected = next;
    }
    if changed { state.revision = state.revision.wrapping_add(1); }
    Ok("FINISHED")
}

fn event_y(t: &Targets, key: &str) -> Option<i64> {
    t.member_value("event")?.get(key)?.as_i64()
}

fn index_at(e: &NativeEngine, t: &Targets, reports: &[InfoReport], y: i64) -> Option<usize> {
    let region = e.value(t.region?).ok()?;
    let scale = f64::from(e.with_user_preferences(|u| Ok(u.float(u.root(), "ui_scale").unwrap_or(1.0))).ok()?.max(0.1));
    let y = y as f64 + f64::from(region.float("v2d.cur.ymin")) - 9.0 * scale;
    if y < 0.0 { return None; }
    let mut height = 0.0;
    for (i, report) in reports.iter().enumerate().rev() {
        height += (1.8 + report.text.bytes().filter(|&c| c == b'\n').count() as f64) * 17.0 * scale;
        if y < height { return Some(i); }
    }
    None
}

fn select_pick(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut state = run.engine.info_reports();
    let index = if let Some(y) = event_y(t, "mouse_region_y").filter(|_| t.invoked()) {
        index_at(run.engine, t, &state.reports, y)
    } else {
        usize::try_from(operator_int(k, "report_index", 0)?).ok()
    };
    let Some(i) = index.filter(|&i| i < state.reports.len()) else { return Ok("CANCELLED"); };
    if !operator_bool(k, "extend", false)? { for report in &mut state.reports { report.selected = false; } }
    state.reports[i].selected ^= true;
    state.revision = state.revision.wrapping_add(1);
    Ok("FINISHED")
}

fn select_box(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let [y1, y2] = if t.invoked() && !k.contains_key("ymin") && !k.contains_key("ymax") {
        let Some(y1) = event_y(t, "mouse_region_y") else { return Ok("CANCELLED"); };
        let Some(y2) = event_y(t, "end_mouse_region_y") else { return Ok("RUNNING_MODAL"); };
        [y1, y2]
    } else {
        [i64::from(operator_int(k, "ymin", 0)?), i64::from(operator_int(k, "ymax", 0)?)]
    };
    let action = selection_action(k, "mode", &["SET", "ADD", "SUB"])?;
    let mut state = run.engine.info_reports();
    if state.reports.is_empty() { return Ok("CANCELLED"); }
    let lo = index_at(run.engine, t, &state.reports, y1.max(y2)).unwrap_or(0);
    let hi = index_at(run.engine, t, &state.reports, y1.min(y2)).unwrap_or(state.reports.len() - 1);
    if action == "SET" { for report in &mut state.reports { report.selected = false; } }
    if let Some(reports) = state.reports.get_mut(lo..=hi) { for report in reports { report.selected = action != "SUB"; } }
    state.revision = state.revision.wrapping_add(1);
    Ok("FINISHED")
}
