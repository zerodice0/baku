//! Data edits in a Text Editor, without invoking Blender's Python runtime.

use super::data_blocks::{operator_bool, operator_int, operator_string};
use super::{Handle, Map, NativeEngine, Op, Rna, ShimError, Targets, Value, choice, json};

const FINISHED: &str = "FINISHED";
const CANCELLED: &str = "CANCELLED";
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
    Op { id: "text.indent", keys: &[], poll: editable, run: indent },
    Op { id: "text.unindent", keys: &[], poll: editable, run: unindent },
    Op { id: "text.comment_toggle", keys: &["type"], poll: editable, run: comment_toggle },
    Op { id: "text.move_lines", keys: &["direction"], poll: editable, run: move_lines },
    Op { id: "text.convert_whitespace", keys: &["type"], poll: space_editable, run: convert_whitespace },
    Op { id: "text.indent_or_autocomplete", keys: &[], poll: space_editable, run: indent_or_autocomplete },
    Op { id: "text.move", keys: &["type"], poll: space_editable, run: move_cursor::<false> },
    Op { id: "text.move_select", keys: &["type"], poll: space_editable, run: move_cursor::<true> },
    Op { id: "text.select_word", keys: &[], poll: space_editable, run: select_word },
    Op { id: "text.unlink", keys: &[], poll: space_editable, run: unlink },
    Op { id: "text.find", keys: &[], poll: space_editable, run: find },
    Op { id: "text.find_set_selected", keys: &[], poll: space_editable, run: set_selected::<false> },
    Op { id: "text.overwrite_toggle", keys: &[], poll: space_editable, run: overwrite_toggle },
    Op { id: "text.replace", keys: &["all"], poll: space_editable, run: replace },
    Op { id: "text.replace_set_selected", keys: &[], poll: space_editable, run: set_selected::<true> },
    Op { id: "text.to_3d_object", keys: &["split_lines"], poll: space_editable, run: to_3d_object },
];

fn text_editor(e:&NativeEngine,t:&Targets)->Rna<Handle>{
    space(e,t).ok_or_else(||ShimError::missing("expected a Text Editor"))
}
fn overwrite_toggle(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let sp=text_editor(e,t)?;
    let overwrite=e.value(sp)?.int("overwrite")&1!=0;
    e.set_bool(sp,"use_overwrite",!overwrite)?;
    Ok(FINISHED)
}
fn ranges<'a>(line:&'a str,needle:&'a str,case:bool)->impl Iterator<Item=(usize,usize)>+'a{
    line.char_indices().filter_map(move |(i,_)|{
        let end=i+needle.len();
        let chunk=line.get(i..end)?;
        (if case{chunk==needle}else{chunk.eq_ignore_ascii_case(needle)}).then_some((i,end))
    })
}
fn search(e:&mut NativeEngine,h:Handle,sp:Handle)->Rna<&'static str>{
    let v=e.value(sp)?;
    let term=v.string("findstr").to_owned();
    if term.is_empty(){return Ok(CANCELLED);}
    let flags=v.int("flags");
    let case=flags&256!=0;
    let across=flags&64!=0;
    let wrap=flags&32!=0 && !across;
    let cursor=e.apidata_text_positions(h)?.into_iter().max().unwrap();
    let lines=e.text_lines(h)?;
    let all=||lines.iter().enumerate().flat_map(|(row,line)|ranges(line,&term,case).map(move |(a,b)|{
        [[row as i64,line[..a].chars().count() as i64],[row as i64,line[..b].chars().count() as i64]]
    }));
    let found=all().find(|[from,_]|*from>=cursor).or_else(||wrap.then(||all().next()).flatten());
    if let Some([from,to])=found {e.apidata_text_cursor(h,from,to,false)?;}
    else if across {
        let texts=e.items(ba_core::dom::Kind::Text);
        if let Some(next)=texts.iter().position(|&text|text==h)
            .and_then(|i|texts.get(i+1)).or_else(||texts.first()).copied()
        {
            e.apidata_text_editor_set_text(sp,next)?;
            e.apidata_text_cursor(next,[0,0],[0,0],false)?;
        }
    }
    Ok(FINISHED)
}
fn find(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    search(e,text(e,t)?,text_editor(e,t)?)
}
fn set_selected<const REPLACE:bool>(e:&mut NativeEngine,_:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=text(e,t)?;
    let sp=text_editor(e,t)?;
    let selected=e.apidata_text_region(h,None,None,false)?;
    let end=selected.floor_char_boundary(selected.len().min(255));
    e.set_json(sp,if REPLACE{"replace_text"}else{"find_text"},json!(&selected[..end]))?;
    if REPLACE || selected.is_empty(){Ok(FINISHED)}else{search(e,h,sp)}
}
fn replace(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=text(e,t)?;
    let sp=text_editor(e,t)?;
    let v=e.value(sp)?;
    let flags=v.int("flags");
    let needle=v.string("findstr").to_owned();
    if needle.is_empty(){return Ok(CANCELLED);}
    let replacement=v.string("replacestr").to_owned();
    let case=flags&256!=0;
    if !operator_bool(k,"all",false)?{
        let current=e.apidata_text_region(h,None,None,false)?;
        if if case{current==needle}else{current.eq_ignore_ascii_case(&needle)}{
            e.apidata_text_region(h,None,Some(&replacement),false)?;
        }
        return search(e,h,sp);
    }
    let lines=e.text_lines(h)?;
    let mut out=Vec::with_capacity(lines.len());
    let mut end=None;
    for line in lines {
        let mut offset=0;
        let mut next=String::new();
        for (a,b) in ranges(&line,&needle,case) {
            if a<offset {continue;}
            next.push_str(&line[offset..a]);
            next.push_str(&replacement);
            offset=b;
            let (added,column)=next.split('\n').enumerate().last().unwrap_or((0,""));
            end=Some([(out.len()+added) as i64,column.chars().count() as i64]);
        }
        if offset==0 {out.push(line);}
        else {next.push_str(&line[offset..]);out.extend(next.split('\n').map(str::to_owned));}
    }
    let Some(end)=end else {return Ok(CANCELLED);};
    e.set_text_lines(h,&out)?;
    e.apidata_text_cursor(h,end,end,false)?;
    Ok(FINISHED)
}
fn to_3d_object(e:&mut NativeEngine,k:&Map<String,Value>,t:&Targets,_:&mut Vec<String>)->Rna<&'static str>{
    let h=text(e,t)?;
    let scene=t.scene(e)?;
    let y=super::viewport::Viewport::from_context(e,t).ok().map_or(glam::Vec3::Y,|viewport|viewport.inverse_view.transform_vector3(glam::Vec3::Y));
    let split=operator_bool(k,"split_lines",false)?;
    let lines=e.text_lines(h)?;
    let count=lines.len();
    let rows=if split{lines}else{vec![lines.join("\n")]};
    let master=e.ptr(scene,"master_collection")?.ok_or_else(||ShimError::missing("no scene collection"))?;
    let dest=e.ptr(e.view_layer()?,"active_layer_collection")?.map(|layer|e.ptr(layer,"collection")).transpose()?.flatten().unwrap_or(master);
    let mut last=None;
    for (i,mut row) in rows.into_iter().enumerate(){
        if split && row.is_empty() {continue;}
        let newline=split && i+1<count;
        if newline {row.push('\n');}
        let font=e.legacy_curve_new("Text","FONT")?;
        e.set_json(font,"body",json!(row))?;
        if newline {e.legacy_font_truncate(font,row.chars().count()-1)?;}
        let object=e.create_unlinked_object("Text",Some(font))?;
        e.link_object(dest,object)?;
        if i!=0 {e.set_json(object,"location",json!((y*-(i as f32)).to_array()))?;}
        last=Some(object);
    }
    if let Some(object)=last {e.select(&[object],Some(object))?;}
    Ok(FINISHED)
}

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
    let value = operator_string(kw, "text", "")?.split('\0').next().unwrap_or_default();
    let h = text(e, t)?;
    let record = e.value(h)?;
    if value.is_empty() || record.ptr("curl") == 0 { return Ok(CANCELLED); }
    let overwrite = e.value(text_editor(e, t)?)?.int("overwrite") != 0;
    let expand_tabs = value.contains('\t') && record.int("flags") & TABS_AS_SPACES != 0;
    if !overwrite && !expand_tabs {
        e.apidata_text_region(h, None, Some(value), false)?;
        return Ok(FINISHED);
    }

    let [cursor, selection] = e.apidata_text_positions(h)?;
    let cursor_byte = record.int("curc").max(0) as usize;
    let selection_byte = record.int("selc").max(0) as usize;
    let (start, mut end, mut column, tail_field, tail_byte) = if cursor <= selection {
        (cursor, selection, cursor_byte, "sell", selection_byte)
    } else {
        (selection, cursor, selection_byte, "curl", cursor_byte)
    };
    let mut remaining = 0;
    if overwrite && let Some(line) = record.follow(tail_field)
        && let Some(suffix) = line.data("line").and_then(|bytes| {
            bytes.get(tail_byte..usize::try_from(line.int("len")).ok()?)
        })
    {
        remaining = suffix.iter().filter(|&&b| b & 0xc0 != 0x80).count();
    }
    let mut expanded = expand_tabs.then(|| String::with_capacity(value.len()));
    for (index, ch) in value.chars().enumerate() {
        let selected = index == 0 && cursor != selection;
        // A newline always inserts; following characters overwrite the suffix on the new line.
        if ch == '\n' {
            column = 0;
        } else if remaining != 0 && !selected {
            remaining -= 1;
            end[1] += 1;
            column += ch.len_utf8();
        } else if ch == '\t' && expand_tabs {
            // Blender expands the first tab at the original cursor, before deleting selection.
            let width = 4 - (if selected { cursor_byte } else { column }) % 4;
            expanded.as_mut().unwrap().push_str(&"    "[..width]);
            column += width;
            continue;
        } else {
            column += ch.len_utf8();
        }
        if let Some(body) = &mut expanded { body.push(ch); }
    }
    e.apidata_text_region(h, Some([start, end]), Some(expanded.as_deref().unwrap_or(value)), false)?;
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

fn edit_line_prefix(
    e: &mut NativeEngine,
    h: Handle,
    prefix: &str,
    remove: bool,
    require_all: bool,
    toggle: bool,
) -> Rna<&'static str> {
    let [mut a, mut b] = e.apidata_text_positions(h)?;
    if a > b { std::mem::swap(&mut a, &mut b); }
    let selected = a != b;
    let mut lines = e.text_lines(h)?;
    let first = a[0] as usize;
    let last = b[0] as usize;
    let block = &mut lines[first..=last];
    let removable = !require_all || block.iter().all(|line| {
        line.starts_with(prefix) || line.bytes().all(|ch| matches!(ch, b' ' | b'\t'))
    });
    let has_prefix = block.iter().any(|line| line.starts_with(prefix));
    let remove = (remove && removable) || (toggle && removable && has_prefix);
    let add = !remove && (!require_all || toggle);
    if remove || add {
        let width = prefix.len() as i64;
        for (i, line) in block.iter_mut().enumerate() {
            if remove && line.starts_with(prefix) {
                line.drain(..prefix.len());
                if i == 0 { a[1] = (a[1] - width).max(0); }
                if i == last - first { b[1] = (b[1] - width).max(0); }
            } else if add && (!selected || !line.is_empty()) {
                line.insert_str(0, prefix);
                if i == last - first { b[1] += width; }
                if i == 0 && (!selected || a[1] != 0) { a[1] += width; }
            }
        }
    }
    e.transaction(|e| {
        e.set_text_lines(h, &lines)?;
        e.apidata_text_cursor(h, a, b, false)
    })?;
    Ok(FINISHED)
}

fn indentation(e: &NativeEngine, h: Handle) -> Rna<&'static str> {
    Ok(if e.value(h)?.int("flags") & TABS_AS_SPACES != 0 { "    " } else { "\t" })
}

fn indent(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let prefix = indentation(e, h)?;
    let [a, b] = e.apidata_text_positions(h)?;
    if a == b {
        let width = if prefix == "\t" { 1 } else {
            let lines = e.text_lines(h)?;
            let line = &lines[a[0] as usize];
            let offset = line.char_indices().nth(a[1] as usize).map_or(line.len(), |(i, _)| i);
            4 - offset % 4
        };
        e.apidata_text_region(h, None, Some(&prefix[..width]), false)?;
        return Ok(FINISHED);
    }
    edit_line_prefix(e, h, prefix, false, false, false)
}

fn unindent(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let prefix = indentation(e, h)?;
    edit_line_prefix(e, h, prefix, true, false, false)
}

fn comment_toggle(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let kind = choice(kw, "type", "TOGGLE", &["TOGGLE", "COMMENT", "UNCOMMENT"])?;
    let value = e.value(h)?;
    let name = value.string("id.name");
    let extension = name.split_once('.').map_or("", |(_, ext)| ext);
    let prefix = if ["glsl", "osl", "pov", "inc", "mcr", "mac", "ini"]
        .iter().any(|known| extension.eq_ignore_ascii_case(known))
    { "//" } else { "#" };
    let require_all = kind != "COMMENT";
    edit_line_prefix(e, h, prefix, kind == "UNCOMMENT", require_all, kind == "TOGGLE")
}

fn move_lines(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    ensure_not_live(e, t)?;
    let h = text(e, t)?;
    let dir = choice(kw, "direction", "DOWN", &["UP", "DOWN"])?;
    let [a, b] = e.apidata_text_positions(h)?;
    let [mut start, mut end] = [a.min(b), a.max(b)];
    let mut lines = e.text_lines(h)?;
    let first = start[0] as usize;
    let last = end[0] as usize;
    let offset = match dir {
        "UP" if first > 0 => { lines[first - 1..=last].rotate_left(1); -1 }
        "DOWN" if last + 1 < lines.len() => { lines[first..=last + 1].rotate_right(1); 1 }
        _ => {
            if a > b { e.apidata_text_cursor(h, start, end, false)?; }
            return Ok(FINISHED);
        }
    };
    start[0] += offset;
    end[0] += offset;
    e.transaction(|e| {
        e.set_text_lines(h, &lines)?;
        e.apidata_text_cursor(h, start, end, false)
    })?;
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
        let lines=e.text_lines(h)?;
        let other=word_step(&lines,a,direction=="NEXT_WORD");
        if a!=other {e.apidata_text_region(h,Some([a,other]),Some(""),false)?;}
        return Ok(FINISHED);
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

fn tab_width(e: &NativeEngine, t: &Targets) -> Rna<usize> {
    let space = space(e, t).ok_or_else(|| ShimError::missing("expected a Text Editor"))?;
    Ok(e.value(space)?.int("tabnumber").max(1) as usize)
}

fn advance(column: usize, ch: char, tabs: usize) -> usize {
    column + if ch == '\t' { tabs - column % tabs } else { 1 }
}

fn convert_whitespace(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    ensure_not_live(e, t)?;
    let tabs = tab_width(e, t)?;
    let to_tabs = choice(kw, "type", "SPACES", &["SPACES", "TABS"])? == "TABS";
    let h = text(e, t)?;
    let mut cursor = e.apidata_text_positions(h)?;
    let mut lines = e.text_lines(h)?;
    for (row, line) in lines.iter_mut().enumerate() {
        if !to_tabs && !line.contains('\t') { continue; }
        let mut col = 0;
        let mut output = String::with_capacity(line.len());
        let mut chars = line.chars().peekable();
        while let Some(ch) = chars.next() {
            let next = advance(col, ch, tabs);
            if to_tabs && matches!(ch, '\t' | ' ') {
                let mut end = next;
                while let Some(next) = chars.next_if(|ch| matches!(ch, ' ' | '\t')) {
                    end = advance(end, next, tabs);
                }
                while col + (tabs - col % tabs) <= end {
                    let width = tabs - col % tabs;
                    output.push(if width > 1 { '\t' } else { ' ' });
                    col += width;
                }
                output.extend(std::iter::repeat_n(' ', end - col));
                col = end;
            } else {
                if ch == '\t' { output.extend(std::iter::repeat_n(' ', next - col)); }
                else { output.push(ch); }
                col = next;
            }
        }
        if output != *line {
            for pos in cursor.iter_mut().filter(|p| p[0] == row as i64) {
                let visual = line.chars().take(pos[1] as usize).fold(0, |col, ch| advance(col, ch, tabs));
                pos[1] = character_at_column(&output, visual, tabs);
            }
            *line = output;
        }
    }
    e.set_text_lines(h, &lines)?;
    e.apidata_text_cursor(h, cursor[0], cursor[1], false)?;
    Ok(FINISHED)
}

fn character_at_column(line: &str, visual: usize, tabs: usize) -> i64 {
    let mut x = 0;
    let mut col = 0;
    for ch in line.chars() {
        if x >= visual { break; }
        x = advance(x, ch, tabs);
        col += 1;
    }
    col
}

fn indent_or_autocomplete(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, warnings: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let [a, b] = e.apidata_text_positions(h)?;
    let lines = e.text_lines(h)?;
    if a != b || lines[a[0] as usize].chars().take(a[1] as usize).all(char::is_whitespace) {
        ensure_not_live(e, t)?;
        return indent(e, kw, t, warnings);
    }
    // Completion suggestions do not edit the text in a background editor.
    Ok(FINISHED)
}

fn word_char(ch: char) -> bool {
    ch == '_' || ch.is_alphanumeric()
}

fn delimiter(ch:char)->u8 {
    match ch {
        ','|'.'|'…'|'。'|'，'|'｡'=>1,
        '{'|'}'|'['|']'|'('|')'|'【'|'】'|'（'|'）'=>2,
        '+'|'-'|'='|'~'|'%'|'/'|'<'|'>'|'^'|'*'|'&'|'|'|'—'|'《'|'》'|'／'|'～'=>3,
        '\''|'"'|'`'|'´'|'‘'|'’'|'“'|'”'=>4,
        ' '|'\t'|'\n'=>5,
        '\\'|'@'|'#'|'$'|':'|';'|'?'|'!'|'£'|'\u{80}'|'、'|'！'|'､'|'･'|'：'|'；'|'？'=>6,
        _=>0,
    }
}

fn word_step(lines:&[String],at:[i64;2],forward:bool)->[i64;2] {
    let [mut row,mut col]=at;
    let Some(line)=lines.get(row as usize) else {return at;};
    if forward && col==line.chars().count() as i64 && (row+1)<lines.len() as i64 {
        row+=1;col=0;
    } else if !forward && col==0 && row>0 {
        row-=1;col=lines[row as usize].chars().count() as i64;
    }
    let line=&lines[row as usize];
    if forward {
        let mut chars=line.chars().skip(col as usize);
        if chars.next().is_some() {
            col+=1;
            let mut rest=chars.map(delimiter).peekable();
            if let Some(&kind)=rest.peek() {col+=rest.take_while(|&d|d==kind).count() as i64;}
        }
    } else if col>0 {
        let end=line.char_indices().nth(col as usize).map_or(line.len(),|(i,_)|i);
        let mut chars=line[..end].chars().rev();
        chars.next();
        col-=1;
        let mut rest=chars.map(delimiter).peekable();
        if let Some(&kind)=rest.peek() {col-=rest.take_while(|&d|d==kind).count() as i64;}
    }
    [row,col]
}

fn move_cursor<const EXTEND: bool>(e: &mut NativeEngine, kw: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let direction = choice(kw, "type", "LINE_BEGIN", &["LINE_BEGIN", "LINE_END", "FILE_TOP", "FILE_BOTTOM", "PREVIOUS_CHARACTER", "NEXT_CHARACTER", "PREVIOUS_WORD", "NEXT_WORD", "PREVIOUS_LINE", "NEXT_LINE", "PREVIOUS_PAGE", "NEXT_PAGE"])?;
    let h = text(e, t)?;
    let [a, b] = e.apidata_text_positions(h)?;
    let [row, col] = b;
    let lines = e.text_lines(h)?;
    if lines.is_empty() { return Ok(FINISHED); }
    let last = lines.len() as i64 - 1;
    let line = &lines[row as usize];
    let len = line.chars().count() as i64;
    let move_row = |other| -> Rna<[i64; 2]> {
        let tabs = tab_width(e, t)?;
        let visual = line.chars().take(col as usize).fold(0, |x, ch| advance(x, ch, tabs));
        Ok([other, character_at_column(&lines[other as usize], visual, tabs)])
    };
    let next = match direction {
        "LINE_BEGIN" => [row, 0],
        "LINE_END" => [row, len],
        "FILE_TOP" => [0, 0],
        "FILE_BOTTOM" => [last, i64::MAX],
        "PREVIOUS_CHARACTER" if col > 0 => [row, col - 1],
        "PREVIOUS_CHARACTER" if col == 0 && row > 0 => [row - 1, i64::MAX],
        "NEXT_CHARACTER" if col < len => [row, col + 1],
        "NEXT_CHARACTER" if col == len && row < last => [row + 1, 0],
        "PREVIOUS_WORD"=>word_step(&lines,if EXTEND {b} else {a.min(b)},false),
        "NEXT_WORD"=>word_step(&lines,if EXTEND {b} else {a.max(b)},true),
        "PREVIOUS_LINE" if row > 0 => move_row(row - 1)?,
        "NEXT_LINE" if row < last => move_row(row + 1)?,
        "PREVIOUS_PAGE" | "NEXT_PAGE" => {
            let area = space(e, t).ok_or_else(|| ShimError::missing("expected a Text Editor"))?;
            let lines = e.value(area)?.int("viewlines");
            move_row((row + if direction == "NEXT_PAGE" { lines } else { -lines }).clamp(0, last))?
        }
        _ => b,
    };
    e.apidata_text_cursor(h, if EXTEND { a } else { next }, next, false)?;
    Ok(FINISHED)
}

fn select_word(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let [[row, col], _] = e.apidata_text_positions(h)?;
    let lines = e.text_lines(h)?;
    let Some(line) = lines.get(row as usize) else { return Ok(FINISHED); };
    let chars = line.chars().collect::<Vec<_>>();
    let mut start = col as usize;
    let mut end = start;
    while start > 0 && word_char(chars[start - 1]) { start -= 1; }
    while end < chars.len() && word_char(chars[end]) { end += 1; }
    e.apidata_text_cursor(h, [row, start as i64], [row, end as i64], false)?;
    Ok(FINISHED)
}

fn unlink(e: &mut NativeEngine, _: &Map<String, Value>, t: &Targets, _: &mut Vec<String>) -> Rna<&'static str> {
    let h = text(e, t)?;
    let editor = space(e, t).ok_or_else(|| ShimError::missing("expected a Text Editor"))?;
    e.apidata_text_editor_unlink(editor, h)?;
    Ok(FINISHED)
}
