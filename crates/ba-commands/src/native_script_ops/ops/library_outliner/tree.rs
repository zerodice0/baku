use super::*;
use ba_core::dom::outliner_tree::OutlinerTree;

const ROW_HEIGHT: f32 = 20.0;
const HIGHLIGHTED: u16 = 1 << 5;
pub(super) const TEXTBUT: u16 = 1 << 2;
const SCROLL_TO_ACTIVE: i64 = 1 << 7;

pub(super) fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).filter(|(ty, _)| *ty == 3).map(|(_, space)| space)
}

pub(super) fn region(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.region.filter(|&h| e.value(h).is_ok_and(|v| v.int("regiontype") == 0))
}

pub(super) fn outliner(e: &NativeEngine, t: &Targets, _: &str) -> bool { space(e, t).is_some() }
pub(super) fn outliner_region(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    space(e, t).is_some() && region(e, t).is_some()
}
pub(super) fn mode(e: &NativeEngine, t: &Targets) -> Option<i64> {
    Some(e.value(space(e, t)?).ok()?.int("outlinevis"))
}
/// Blender builds the tree when the region draws, so an operator called before
/// the first draw sees no elements. A saved tree store or a pointer gesture
/// shows the space has been drawn.
pub(super) fn tree(e: &NativeEngine, t: &Targets) -> Rna<OutlinerTree> {
    let space = space(e, t).ok_or_else(|| ShimError::missing("no Outliner"))?;
    let mut tree = built_tree(e, t, space)?;
    if !t.invoked() && t.member_value("event").is_none() && e.value(space)?.ptr("treestore") == 0 {
        tree.rows.clear();
    }
    Ok(tree)
}

/// The tree as a redraw would build it.
pub(super) fn built_tree(e: &NativeEngine, t: &Targets, space: Handle) -> Rna<OutlinerTree> {
    e.outliner_tree(space, t.scene(e)?, crate::native_script_ops::rna::apidata::outliner_properties)
}

fn invoke_only(t: &Targets) -> bool {
    !t.invoked() && t.member_value("event").is_none()
}

pub(super) fn view_xy(e: &NativeEngine, region: Option<Handle>, xy: [f32; 2]) -> [f32; 2] {
    let Some(v) = region.and_then(|r| e.value(r).ok()) else { return xy; };
    let axis = |p: f32, min: &str, max: &str, lo: &str, hi: &str| {
        let start = v.float(min);
        let size = v.float(max) - start;
        let mask_start = v.int(lo) as f32;
        let mask_size = v.int(hi) as f32 - mask_start;
        if mask_size > 0. && size > 0. { start + (p - mask_start) * size / mask_size } else { p }
    };
    [axis(xy[0], "v2d.cur.xmin", "v2d.cur.xmax", "v2d.mask.xmin", "v2d.mask.xmax"),
     axis(xy[1], "v2d.cur.ymin", "v2d.cur.ymax", "v2d.mask.ymin", "v2d.mask.ymax")]
}

fn ui_unit(t: &Targets) -> f32 {
    t.member_value("event").and_then(|ev| ev.get("ui_unit")).and_then(Value::as_f64)
        .filter(|unit| unit.is_finite() && *unit > 0.).map_or(ROW_HEIGHT, |unit| unit as f32)
}

fn column_offset(e: &NativeEngine, t: &Targets) -> f32 {
    space(e, t).and_then(|h| e.value(h).ok()).map_or(0., |v| {
        let mode = v.int("outlinevis");
        let mode_column = mode == 15 && v.int("flag") & 64 != 0;
        let indent = mode == 15 && v.int("filter") & ((1 << 17) | (1 << 18)) == (1 << 18);
        ROW_HEIGHT * (i32::from(mode_column) - i32::from(indent)) as f32
    })
}

fn row_xy(e: &NativeEngine, t: &Targets, xy: [f32; 2]) -> [f32; 2] {
    let region = region(e, t);
    let [x, y] = view_xy(e, region, xy);
    let top = region.and_then(|handle| e.value(handle).ok()).map_or(0., |v| v.float("v2d.tot.ymax"));
    let scale = ROW_HEIGHT / ui_unit(t);
    [x * scale - column_offset(e, t), (y - top.trunc() + 2.) * scale]
}

fn restrict_columns(e: &NativeEngine, t: &Targets, x: f32) -> bool {
    let Some(space) = space(e, t).and_then(|h| e.value(h).ok()) else { return false; };
    let Some(region) = region(e, t).and_then(|h| e.value(h).ok()) else { return false; };
    let columns = match space.int("outlinevis") {
        0 | 15 => {
            let mask = if space.int("outlinevis") == 15 { 127 } else { 30 };
            ((space.int("show_restrict_flags") & mask) as u32).count_ones()
                + u32::from(space.int("flag") & (1 << 9) != 0)
        }
        14 => 3,
        16 if space.int("lib_override_view_mode") == 1 => 1,
        _ => 0,
    };
    columns != 0 && region.float("v2d.cur.xmax") > region.float("v2d.cur.xmin")
        && (x + column_offset(e, t)) / ROW_HEIGHT > region.float("v2d.cur.xmax") / ui_unit(t) - columns as f32
}

pub(super) fn point(e: &NativeEngine, t: &Targets, end: bool) -> Option<[f32; 2]> {
    let event = t.member_value("event")?;
    let (x, y) = if end { ("end_mouse_region_x", "end_mouse_region_y") } else { ("mouse_region_x", "mouse_region_y") };
    Some(row_xy(e, t, [event.get(x)?.as_f64()? as f32, event.get(y)?.as_f64()? as f32]))
}

pub(super) fn event_row(tree: &OutlinerTree, t: &Targets, key: &str) -> Option<usize> {
    let i = usize::try_from(t.member_value("event")?.get(key)?.as_u64()?).ok()?;
    tree.visible().contains(&i).then_some(i)
}

pub(super) fn at_y(tree: &OutlinerTree, y: f32) -> Option<usize> {
    if y >= 0. || !y.is_finite() { return None; }
    let row = ((-y / ROW_HEIGHT).ceil() as usize).saturating_sub(1);
    tree.visible().get(row).copied()
}

fn toggle_column(tree: &OutlinerTree, i: usize, x: f32) -> bool {
    let left = tree.rows[i].depth() as f32 * ROW_HEIGHT;
    tree.rows[i].kind() != 40 && x > left && x < left + ROW_HEIGHT
}

fn open_close(tree: &mut OutlinerTree, i: usize, open: bool, all: bool) {
    let end = tree.subtree_end(i);
    if (i + 1 == end && !tree.rows[i].lazy_children) || tree.rows[i].kind() == 40 { return; }
    tree.rows[i].close(!open);
    if all { for row in &mut tree.rows[i + 1..end] { row.close(!open); } }
}

pub(super) fn start_filter(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let area = t.area.ok_or_else(|| ShimError::missing("no Outliner area"))?;
    let space = space(e, t).ok_or_else(|| ShimError::missing("no Outliner space"))?;
    e.outliner_focus_filter(area, space)?;
    Ok(FINISHED)
}

pub(super) fn orphans_manage(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    if t.member("window").is_none() && t.area.is_none() { return Ok(CANCELLED); }
    e.outliner_open_orphans(t.scene(e)?);
    Ok(FINISHED)
}

pub(super) fn clear(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.outliner_clear_filter(space(e, t).ok_or_else(|| ShimError::missing("no Outliner"))?)?;
    Ok(FINISHED)
}

pub(super) fn expansion<const N: u8>(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut tree = tree(e, t)?;
    match N {
        0 => {
            let open = tree.rows.iter().any(|r| r.closed());
            for row in &mut tree.rows { row.close(!open); }
        }
        1 => {
            let open = operator_bool(k, "open", true)?;
            let level = tree.rows.iter().find(|r| r.closed()).map(|r| r.depth());
            let level = if open { level } else { level.or_else(|| tree.rows.iter().map(|r| r.depth()).max()) };
            if let Some(level) = level {
                for row in &mut tree.rows {
                    if (open && row.depth() <= level) || (!open && row.depth() >= level.saturating_sub(1)) { row.close(!open); }
                }
            }
        }
        2 => {
            if invoke_only(t) { return Ok("PASS_THROUGH"); }
            let i = event_row(&tree, t, "target_row")
                .or_else(|| point(e, t, false).and_then(|[x, y]| at_y(&tree, y).filter(|&i| toggle_column(&tree, i, x))));
            let Some(i) = i else { return Ok("CANCELLED|PASS_THROUGH"); };
            let all = operator_bool(k, "all", false)?;
            let open = tree.rows[i].closed() || all && tree.rows[i + 1..tree.subtree_end(i)].iter().any(|r| r.closed());
            open_close(&mut tree, i, open, all);
            if let Some([x, y]) = point(e, t, true)
                && let Some(end) = at_y(&tree, y).filter(|&j| toggle_column(&tree, j, x))
                && tree.rows[end].depth() == tree.rows[i].depth()
            {
                let depth = tree.rows[i].depth();
                for j in i.min(end)..=i.max(end) {
                    if tree.rows[j].depth() == depth { open_close(&mut tree, j, open, false); }
                }
            }
        }
        _ => {
            let scene = t.scene(e)?;
            let mut contains_object = vec![false; tree.rows.len()];
            for i in (0..tree.rows.len()).rev() {
                if let Some(p) = tree.rows[i].parent() {
                    contains_object[p] |= contains_object[i] || tree.rows[i].target.is_some_and(|h| e.value(h).is_ok_and(|v| v.ty() == "Object"));
                }
            }
            for (row, children) in tree.rows.iter_mut().zip(contains_object) {
                let target = row.target.and_then(|h| e.value(h).ok()).map(|v| v.ty());
                match (row.kind(), target) {
                    (0, Some("Object")) => row.close(!children),
                    (0, Some("Scene")) => row.close(row.target != Some(scene)),
                    (0 | 38 | 40 | 41, _) => {},
                    _ => row.close(true),
                }
            }
        }
    }
    e.outliner_commit_tree(&tree)?;
    Ok(FINISHED)
}

pub(super) fn select_all(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut tree = tree(e, t)?;
    let action = operator_string(k, "action", "TOGGLE")?;
    let value = match action {
        "TOGGLE" => Some(tree.selected_rows().next().is_none()),
        "SELECT" => Some(true),
        "DESELECT" => Some(false),
        "INVERT" => None,
        _ => return Err(ShimError::value(format!("invalid selection action {action:?}"))),
    };
    for row in &mut tree.rows { row.select(value.unwrap_or(!row.selected())); }
    e.outliner_commit_tree(&tree)?;
    e.outliner_sync_selection(&tree)?;
    Ok(FINISHED)
}

pub(super) fn select_box(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut tree = tree(e, t)?;
    if region(e, t).is_none() { return Ok(CANCELLED); }
    let mode = operator_string(k, "mode", "SET")?;
    if !matches!(mode, "SET" | "ADD" | "SUB") { return Err(ShimError::value(format!("invalid selection mode {mode:?}"))); }
    if mode == "SET" { for row in &mut tree.rows { row.select(false); } }
    let [_, ymin] = row_xy(e, t, [0., operator_int(k, "ymin", 0)? as f32]);
    let [_, ymax] = row_xy(e, t, [0., operator_int(k, "ymax", 0)? as f32]);
    for (n, i) in tree.visible().into_iter().enumerate() {
        let y = -ROW_HEIGHT * (n + 1) as f32;
        if y <= ymax && y + ROW_HEIGHT >= ymin { tree.rows[i].select(mode != "SUB"); }
    }
    e.outliner_commit_tree(&tree)?;
    e.outliner_sync_selection(&tree)?;
    Ok(FINISHED)
}

fn set_active(tree: &mut OutlinerTree, i: usize, select: bool, extend: bool) {
    for (j, row) in tree.rows.iter_mut().enumerate() {
        row.activate(j == i);
        if j == i || !extend { row.select(j == i && select); }
    }
}

pub(super) fn select_walk(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if !t.invoked() { return Ok("PASS_THROUGH"); }
    let mut tree = tree(e, t)?;
    let visible = tree.visible();
    let Some(&first) = visible.first() else { return Ok(CANCELLED); };
    let extend = operator_bool(k, "extend", false)?;
    let all = operator_bool(k, "toggle_all", false)?;
    let direction = operator_string(k, "direction", "UP")?;
    let mut i = tree.active().unwrap_or(first);
    if let Some(pos) = visible.iter().position(|&v| v == i).filter(|_| tree.active().is_some()) {
        let from = i;
        match direction {
            "UP" => i = visible[pos.saturating_sub(1)],
            "DOWN" => i = visible.get(pos + 1).copied().unwrap_or(i),
            "LEFT" if !tree.rows[i].closed() => open_close(&mut tree, i, false, all),
            "LEFT" => if !all { i = tree.rows[i].parent().unwrap_or(i); },
            "RIGHT" if !all && !tree.rows[i].closed() && tree.subtree_end(i) > i + 1 => i += 1,
            "RIGHT" => open_close(&mut tree, i, true, all),
            _ => return Err(ShimError::value(format!("invalid walk direction {direction:?}"))),
        }
        if extend { let selected = tree.rows[i].selected(); tree.rows[from].select(!selected); }
    } else {
        while !visible.contains(&i) { i = tree.rows[i].parent().unwrap_or(first); }
    }
    set_active(&mut tree, i, true, extend);
    e.outliner_commit_tree(&tree)?;
    e.outliner_sync_selection(&tree)?;
    scroll_to(e, t, &tree, i, false)?;
    Ok(FINISHED)
}

pub(super) fn activate(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if invoke_only(t) { return Ok("PASS_THROUGH"); }
    let mut tree = tree(e, t)?;
    let point = point(e, t, false);
    let exact = event_row(&tree, t, "target_row");
    if exact.is_none() && point.is_none() { return Ok(CANCELLED); }
    let extend = operator_bool(k, "extend", false)?;
    let range = operator_bool(k, "extend_range", false)?;
    let recurse = operator_bool(k, "recurse", false)?;
    if exact.is_none() && point.is_some_and(|[x, _]| restrict_columns(e, t, x)) { return Ok(CANCELLED); }
    if let Some(i) = exact.or_else(|| point.and_then(|[_, y]| at_y(&tree, y))) {
        if exact.is_none() && point.is_some_and(|[x, _]| toggle_column(&tree, i, x)) { return Ok("CANCELLED|PASS_THROUGH"); }
        let left = ROW_HEIGHT * (tree.rows[i].depth() + 1) as f32;
        let icon = exact.map_or_else(|| point.is_some_and(|[x, _]| (left..left + ROW_HEIGHT).contains(&x)), |_| recurse);
        if recurse && !icon { return Ok("CANCELLED|PASS_THROUGH"); }
        if !recurse && (extend || range) && icon { return Ok(CANCELLED); }
        let active = tree.active();
        let select = !(extend && recurse && tree.rows[i].selected())
            && (!extend || active != Some(i) || !tree.rows[i].selected());
        set_active(&mut tree, i, select, extend);
        if range && let Some(from) = active {
            for j in tree.visible().into_iter().filter(|j| (i.min(from)..=i.max(from)).contains(j)) { tree.rows[j].select(true); }
        }
        if recurse {
            let end = tree.subtree_end(i);
            for row in &mut tree.rows[i + 1..end] { row.select(select); }
        }
    } else if operator_bool(k, "deselect_all", false)? && tree.selected_rows().next().is_some() {
        for row in &mut tree.rows { row.select(false); }
    } else { return Ok(CANCELLED); }
    e.outliner_commit_tree(&tree)?;
    e.outliner_sync_selection(&tree)?;
    Ok(FINISHED)
}

pub(super) fn highlight(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut tree = tree(e, t)?;
    let Some([_, y]) = point(e, t, false) else { return Ok("PASS_THROUGH"); };
    let row = at_y(&tree, y);
    for (i, entry) in tree.rows.iter_mut().enumerate() {
        entry.set(HIGHLIGHTED | (7 << 6) | (1 << 11), false);
        if row == Some(i) { entry.set(HIGHLIGHTED, true); }
    }
    e.outliner_commit_tree(&tree)?;
    Ok("PASS_THROUGH")
}

pub(super) fn scroll_to_active(e: &mut NativeEngine, t: &Targets, tree: &OutlinerTree, i: usize) -> Rna<()> {
    let Some(space) = space(e, t) else { return Ok(()); };
    if e.value(space)?.int("flag") & SCROLL_TO_ACTIVE == 0 { return Ok(()); }
    scroll_to(e, t, tree, i, false)
}

fn scroll_to(e: &mut NativeEngine, t: &Targets, tree: &OutlinerTree, i: usize, center: bool) -> Rna<()> {
    let Some(region) = region(e, t) else { return Ok(()); };
    let visible = tree.visible();
    let Some(row) = visible.iter().position(|&j| j == i) else { return Ok(()); };
    let v = e.value(region)?;
    let ymax = v.float("v2d.cur.ymax");
    let ymin = v.float("v2d.cur.ymin");
    let y = -ROW_HEIGHT * (row + 2) as f32;
    let delta = if center { y - (ymax + ymin) * 0.5 }
        else if y < ymin { y - ymin }
        else if y + ROW_HEIGHT > ymax { y + ROW_HEIGHT - ymax }
        else { 0. };
    e.outliner_scroll(region, visible.len(), delta)
}

pub(super) fn show_active(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let mut tree = tree(e, t)?;
    let active = t.active(e);
    let items: Vec<_> = tree.rows.iter().enumerate().filter_map(|(i, row)| (active.is_some() && row.target == active).then_some(i)).collect();
    let Some(i) = items.first().copied().or_else(|| tree.active()) else { return Ok(CANCELLED); };
    for j in items { tree.open_to(j); }
    tree.open_to(i);
    e.outliner_commit_tree(&tree)?;
    scroll_to(e, t, &tree, i, true)?;
    Ok(FINISHED)
}

pub(super) fn scroll(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let Some(region) = region(e, t) else { return Ok(CANCELLED); };
    let tree = tree(e, t)?;
    let v = e.value(region)?;
    let size = (v.int("v2d.mask.ymax") - v.int("v2d.mask.ymin") + 1) as f32;
    e.outliner_scroll(region, tree.visible().len(), if operator_bool(k, "up", false)? { size } else { -size })?;
    Ok(FINISHED)
}

pub(super) fn rename(e: &mut NativeEngine, k: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    if invoke_only(t) { return Ok("PASS_THROUGH"); }
    let mut tree = tree(e, t)?;
    let i = if operator_bool(k, "use_active", false)? { tree.active() }
        else { event_row(&tree, t, "target_row")
            .or_else(|| point(e, t, false).and_then(|[x,y]| at_y(&tree, y).filter(|&i| x > ROW_HEIGHT * (tree.rows[i].depth() + 2) as f32))) };
    let Some(i) = i else { return Ok("CANCELLED|PASS_THROUGH"); };
    let Some(id) = tree.rows[i].target else { return Ok(CANCELLED); };
    if let Some(event)=t.member_value("event") {
        let text=event.get("text").and_then(Value::as_str);
        let cancel=event.get("cancel").and_then(Value::as_bool)==Some(true);
        if cancel||text.is_some(){
            if !tree.rows[i].renaming(){return Ok(CANCELLED);}
            tree.rows[i].set(TEXTBUT,false);
            e.transaction(|e|{
                e.outliner_commit_tree(&tree)?;
                if !cancel && let Some(name)=text.filter(|value|!value.is_empty()) {
                    e.set_json(id,"name",Value::String(name.to_owned()))?;
                }
                Ok(())
            })?;
            return Ok(FINISHED);
        }
    }
    if matches!(tree.rows[i].kind(), 39 | 40) || e.value(id)?.ptr("id.lib") != 0 { return Ok(CANCELLED); }
    tree.open_to(i);
    for row in &mut tree.rows { row.set(TEXTBUT, false); }
    tree.rows[i].set(TEXTBUT, true);
    e.outliner_commit_tree(&tree)?;
    scroll_to(e, t, &tree, i, false)?;
    Ok(FINISHED)
}
