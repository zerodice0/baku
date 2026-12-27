use super::*;
use super::data_blocks::operator_int;

pub(super) const RUN_OPS: &[RunOp] = &[
    RunOp::new("spreadsheet.add_row_filter_rule", &[], active, filter::<false>),
    RunOp::new("spreadsheet.remove_row_filter_rule", &["index"], active, filter::<true>),
    RunOp::new("spreadsheet.change_spreadsheet_data_source", &["component_type", "attribute_domain_type"], active, source),
    RunOp::new("spreadsheet.fit_column", &[], active, column::<0>),
    RunOp::new("spreadsheet.resize_column", &[], active, column::<1>),
    RunOp::new("spreadsheet.reorder_columns", &[], active, column::<2>),
    RunOp::new("spreadsheet.toggle_pin", &[], active, pin),
];

fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.member("space_data").or_else(|| t.area.and_then(|a| e.ptr(a, "spacedata.first").ok().flatten()))
        .filter(|&s| e.value(s).is_ok_and(|v| v.ty() == "SpaceSpreadsheet"))
}
fn active(e: &NativeEngine, t: &Targets, _: &str) -> bool { space(e, t).is_some() }
fn require(e: &NativeEngine, t: &Targets) -> Rna<Handle> { space(e, t).ok_or_else(|| ShimError::missing("Spreadsheet space")) }

fn filter<const REMOVE: bool>(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require(run.engine, t)?;
    let index = if REMOVE { Some(operator_int(k, "index", 0)?.max(0) as usize) } else { None };
    Ok(if run.engine.spreadsheet_filter(space, index)? { "FINISHED" } else { "CANCELLED" })
}
fn source(run: &mut Run<'_>, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("CANCELLED"); }
    let space = require(run.engine, t)?;
    let value = |key| operator_int(k, key, 0).map(|n| i64::from(n.clamp(0, 32767) as u8));
    run.engine.spreadsheet_source(space, value("component_type")?, value("attribute_domain_type")?)?;
    Ok("FINISHED")
}
fn pin(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let space = require(run.engine, t)?;
    run.engine.spreadsheet_pin(space, t.active(run.engine))?;
    Ok("FINISHED")
}

fn column<const MODE: u8>(run: &mut Run<'_>, _: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("CANCELLED"); }
    let Some(event) = t.member_value("event") else { return Ok("PASS_THROUGH"); };
    let number = |key| event.get(key).and_then(Value::as_f64).filter(|n| n.is_finite());
    let Some(x) = number("mouse_region_x") else { return Ok("PASS_THROUGH"); };
    let Some(region) = t.region.and_then(|r| run.engine.value(r).ok()) else { return Ok("CANCELLED"); };
    let space = require(run.engine, t)?;
    let scale = f64::from(run.engine.with_user_preferences(|u| Ok(u.float(u.root(), "ui_scale").unwrap_or(1.0)))?.max(0.1));
    let unit = number("column_width_unit").filter(|&n| n > 0.0).unwrap_or(20.0 * scale);
    let height = (region.int("winrct.ymax") - region.int("winrct.ymin")) as f64;
    if number("mouse_region_y").is_some_and(|y| y < height - number("header_height").unwrap_or(unit) || y > height) {
        return Ok("PASS_THROUGH");
    }
    let min = region.int("v2d.mask.xmin") as f64;
    let max = region.int("v2d.mask.xmax") as f64;
    let view_min = region.float("v2d.cur.xmin") as f64;
    let view_max = region.float("v2d.cur.xmax") as f64;
    let map = |x| if max > min && view_max > view_min { view_min + (x - min) * (view_max - view_min) / (max - min) } else { x };
    let x = map(x);
    let start = number("left_column_width").unwrap_or(2.0 * unit);
    if !run.engine.spreadsheet_prepare_mesh_columns(space,t.active(run.engine),warnings)? { return Ok("PASS_THROUGH"); }
    let columns = run.engine.spreadsheet_columns(space)?;
    let mut left = start;
    let mut found = None;
    for c in &columns {
        let right = left + f64::from(c.width) * unit;
        let edge = (x - right).abs() < 6.0 * scale;
        if MODE == 2 && edge { return Ok("PASS_THROUGH"); }
        if MODE == 2 && left < x && x <= right || MODE != 2 && edge { found = Some(c); break; }
        left = right;
    }
    let Some(c) = found else { return Ok("PASS_THROUGH"); };
    let to = if MODE == 2 {
        let Some(end) = number("end_mouse_region_x").map(map) else { return Ok("RUNNING_MODAL"); };
        let mut right = start;
        let index = columns.iter().find(|column| { right += f64::from(column.width) * unit; end <= right });
        index.or_else(|| columns.last()).map_or(c.index, |column| column.index)
    } else { c.index };
    let width = match MODE {
        0 => {
            let Some(width) = number("fit_width_px").filter(|&n| n > 0.0) else { return Ok("CANCELLED"); };
            Some((width / unit) as f32)
        }
        1 => {
            let Some(end) = number("end_mouse_region_x").map(map) else { return Ok("RUNNING_MODAL"); };
            Some((f64::from(c.width) + (end - x) / unit).max(1.0) as f32)
        }
        _ => None,
    };
    Ok(if run.engine.spreadsheet_column_edit(space, c.index, to, width)? { "FINISHED" } else { "CANCELLED" })
}
