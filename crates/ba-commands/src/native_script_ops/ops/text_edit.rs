//! Data edits in a Text Editor, without invoking Blender's Python runtime.

use super::data_blocks::{operator_int, operator_string};
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice};

const FINISHED: &str = "FINISHED";
const SPACE_TEXT: i64 = 9;
const TABS_AS_SPACES: i64 = 1 << 10;

pub(super) const OPS: &[Op] = &[
    Op { id: "text.new", keys: &[], poll: |_, _, _| true, run: new_text },
    Op { id: "text.insert", keys: &["text"], poll: space_editable, run: insert },
    Op { id: "text.duplicate_line", keys: &[], poll: space_editable, run: duplicate_line },
    Op { id: "text.jump", keys: &["line"], poll: editable, run: jump },
    Op { id: "text.select_all", keys: &[], poll: editable, run: select_all },
    Op { id: "text.select_line", keys: &[], poll: editable, run: select_line },
    Op { id: "text.line_break", keys: &[], poll: space_editable, run: line_break },
    Op { id: "text.delete", keys: &["type"], poll: space_editable, run: delete },
    Op { id: "text.make_internal", keys: &[], poll: editable, run: make_internal },
];

fn space(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.area_space(e).and_then(|(ty, area)| (ty == SPACE_TEXT).then_some(area))
}

fn active_text(e: &NativeEngine, t: &Targets) -> Option<Handle> {
    t.edit_text.unwrap_or_else(|| e.ptr(space(e, t)?, "text").ok().flatten())
}

fn text(e: &NativeEngine, t: &Targets) -> Rna<Handle> {
    active_text(e, t).ok_or_else(|| ShimError::missing("context has no editable text"))
}

fn editable(e: &NativeEngine, t: &Targets, _: &str) -> bool {
    active_text(e, t).and_then(|text| e.value(text).ok()).is_some_and(|v| v.ptr("id.lib") == 0)
}

fn space_editable(e: &NativeEngine, t: &Targets, mode: &str) -> bool {
    space(e, t).is_some() && editable(e, t, mode)
}

fn ensure_not_live(e: &NativeEngine, t: &Targets) -> Rna<()> {
    if space(e, t).and_then(|space| e.value(space).ok()).is_some_and(|v| v.int("live_edit") != 0) {
        return Err(ShimError::unsupported("live editing would execute Python"));
    }
    Ok(())
}

fn new_text(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let text = e.create_text("Text", "")?;
    e.set_str(text, "indentation", "SPACES")?;
    if let Some(space) = space(e, t) { e.apidata_text_editor_set_text(space, text)?; }
    Ok(FINISHED)
}

fn insert(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let value = operator_string(kw, "text", "")?;
    if value.is_empty() { return Ok("CANCELLED"); }
    let h = text(e, t)?;
    let editor = space(e, t).ok_or_else(|| ShimError::missing("expected a Text Editor"))?;
    if e.value(editor)?.int("overwrite") != 0 {
        return Err(ShimError::unsupported("text.insert in overwrite mode is not supported"));
    }
    if value.contains('\t') && e.value(h)?.int("flags") & TABS_AS_SPACES != 0 {
        return Err(ShimError::unsupported("text.insert with tabs converted to spaces is not supported"));
    }
    e.apidata_text_region(h, None, Some(value), false)?;
    Ok(FINISHED)
}

fn jump(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let line = operator_int(kw, "line", 1)?;
    let row = [if line < 1 { 1 } else { i64::from(line - 1) }, 0];
    e.apidata_text_cursor(text(e, t)?, row, row, false)?;
    Ok(FINISHED)
}

fn select_all(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.apidata_text_cursor(text(e, t)?, [0, 0], [i64::MAX, i64::MAX], false)?;
    Ok(FINISHED)
}

fn select_line(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let [[row, _], _] = e.apidata_text_positions(h)?;
    e.apidata_text_cursor(h, [row, 0], [row, i64::MAX], false)?;
    Ok(FINISHED)
}

fn duplicate_line(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    ensure_not_live(e, t)?;
    let h = text(e, t)?;
    let [a, b] = e.apidata_text_positions(h)?;
    if a[0] == b[0] {
        let mut lines = e.text_lines(h)?;
        if let Some(line) = lines.get(a[0] as usize).cloned() {
            lines.insert(a[0] as usize + 1, line);
            e.set_text_lines(h, &lines)?;
            e.apidata_text_cursor(h, a, b, false)?;
        }
    }
    Ok(FINISHED)
}

fn line_break(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let [[row, col], _] = e.apidata_text_positions(h)?;
    let lines = e.text_lines(h)?;
    let line = lines.get(row as usize).map_or("", |line| line.as_str());
    let offset = line.char_indices().nth(col as usize).map_or(line.len(), |(i, _)| i);
    let spaces = e.value(h)?.int("flags") & TABS_AS_SPACES != 0;
    let width = if spaces {
        let editor = space(e, t).ok_or_else(|| ShimError::missing("expected a Text Editor"))?;
        e.value(editor)?.int("tabnumber").max(0) as usize
    } else { 1 };
    let indent = if spaces { ' ' } else { '\t' };
    let leading = line.bytes().take_while(|&ch| ch == indent as u8).count();
    let mut count = leading.min(offset);
    if leading < offset {
        let comment = line.find('#').unwrap_or(line.len());
        if line[..offset.min(comment)].trim_end_matches([' ', '\t']).ends_with(':') {
            count += width;
        }
        for word in ["return", "break", "continue", "pass", "yield"] {
            if line.contains(word) && line.bytes().take(comment).any(|ch| word.as_bytes().contains(&ch)) {
                count = count.saturating_sub(width);
            }
        }
    }
    let mut new = String::with_capacity(count + 1);
    new.push('\n');
    new.extend(std::iter::repeat_n(indent, count));
    e.apidata_text_region(h, None, Some(&new), false)?;
    Ok(FINISHED)
}

fn delete(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    ensure_not_live(e, t)?;
    let direction = choice(kw, "type", "NEXT_CHARACTER", &["PREVIOUS_CHARACTER", "NEXT_CHARACTER", "PREVIOUS_WORD", "NEXT_WORD"])?;
    let h = text(e, t)?;
    let [a, b] = e.apidata_text_positions(h)?;
    if a != b {
        e.apidata_text_region(h, None, Some(""), false)?;
        return Ok(FINISHED);
    }
    if direction.ends_with("WORD") {
        return Err(ShimError::unsupported("text.delete by word is not supported"));
    }
    let [row, col] = a;
    let lines = e.text_lines(h)?;
    let line = lines.get(row as usize).map_or("", |s| s.as_str());
    let len = line.chars().count() as i64;
    let spaces = e.value(h)?.int("flags") & TABS_AS_SPACES != 0;
    let leading = if spaces { line.bytes().take_while(|&ch| ch == b' ').count() as i64 } else { 0 };
    let other = if direction == "NEXT_CHARACTER" {
        if col < len {
            let width = if col < leading { (4 - col % 4).min(leading - col) } else { 1 };
            [row, col + width]
        } else if row + 1 < lines.len() as i64 { [row + 1, 0] } else { a }
    } else if col > 0 {
        let width = if col <= leading { (col - 1) % 4 + 1 } else { 1 };
        [row, col - width]
    } else if row > 0 {
        [row - 1, lines[(row - 1) as usize].chars().count() as i64]
    } else { a };
    if a != other { e.apidata_text_region(h, Some([a, other]), Some(""), false)?; }
    Ok(FINISHED)
}

fn make_internal(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    e.apidata_text_make_internal(text(e, t)?)?;
    Ok(FINISHED)
}
